import ActivityKit
import BackgroundTasks
import SwiftUI
import UserNotifications
import WidgetKit

/// Tells the user about agents while the app isn't on screen: the widget, notifications and Live
/// Activities.
///
/// A suspended app hears nothing. With a relay (docs/IPAD.md §9), each host sends word through it.
/// Without one, the app looks now and then in the background, whenever iPadOS lets it.
@MainActor @Observable
final class Notifier: NSObject {
    nonisolated static let task = "dev.swarm.mobile.check"

    /// Why notifications don't come, as far as that's known.
    private(set) var problem: String?
    /// Hosts that can't send them, and why.
    private(set) var refused: [Host.ID: String] = [:]

    @ObservationIgnored private unowned let app: AppModel
    /// What the user knows about already, by session: when it began.
    @ObservationIgnored private var activeSince = Date.now
    @ObservationIgnored private var told: [String: Date]
    @ObservationIgnored private var written = Board()
    @ObservationIgnored private var looking: Task<Void, Never>?
    @ObservationIgnored private var activities: [Host.ID: Activity<HostActivity>] = [:]
    @ObservationIgnored private var activityTickets: [Host.ID: String] = [:]
    @ObservationIgnored private var ticket: String?
    /// What each host was told, so it isn't told again for every change of a session.
    @ObservationIgnored private var registered: [Host.ID: PushDevice] = [:]
    @ObservationIgnored private var registering: Set<Host.ID> = []
    @ObservationIgnored private let store = UserDefaults.standard

    private let relay: URL? = {
        let text = Bundle.main.object(forInfoDictionaryKey: "SwarmRelay") as? String ?? ""
        return URL(string: text).flatMap { $0.host() == nil ? nil : $0 }
    }()

    var hasRelay: Bool { relay != nil }
    var relayName: String { relay?.host() ?? "" }
    var canShowActivities: Bool { ActivityAuthorizationInfo().areActivitiesEnabled }

    init(app: AppModel) {
        self.app = app
        told = (store.dictionary(forKey: "told") as? [String: Date]) ?? [:]
        super.init()
        for activity in Activity<HostActivity>.activities { follow(activity) }
    }

    /// This iPad's name for itself with its hosts.
    private var device: String {
        if let id = store.string(forKey: "device") { return id }
        let id = UUID().uuidString
        store.set(id, forKey: "device")
        return id
    }

    private var settings: Settings { app.settings }

    // MARK: What's going on

    /// A host's sessions changed, or it's connected.
    func changed(_ host: HostConnection) {
        Task { await register(host) }
        // Several hosts and sessions often change together.
        guard looking == nil else { return }
        looking = Task {
            try? await Task.sleep(for: .milliseconds(300))
            looking = nil
            look()
        }
    }

    /// Takes stock: for the widget, and for what the user should be told now.
    func look() {
        let board = board()
        var fresh = board
        fresh.at = written.at
        if fresh != written || board.at.timeIntervalSince(written.at) > 600 {
            written = board
            board.write()
            WidgetCenter.shared.reloadAllTimelines()
        }
        tell()
        showActivities()
    }

    private func board() -> Board {
        let hides = settings.useLock
        func entry(_ item: AppModel.Item) -> Board.Agent {
            Board.Agent(host: item.ref.host, session: item.ref.id, name: hides ? "Agent" : item.session.name, hostName: hides ? "" : item.host.host.title,
                        state: item.session.boardState, since: item.session.since)
        }
        return Board(sessions: app.allSessions.map(entry), agents: app.agents.map { entry($0).id },
                     hosts: hides ? [:] : Dictionary(uniqueKeysWithValues: app.hosts.map { ($0.id, $0.host.title) }), at: .now, hidesNames: hides)
    }

    /// Notifies about what began since the user last looked, unless it's right there.
    private func tell() {
        let news = app.allSessions.filter { [.waiting, .done, .failed].contains($0.session.boardState) }
        let ids = Set(news.map { entryID($0) })
        let connected = Set(app.hosts.filter { $0.state == .connected }.map(\.id.uuidString))
        // Answered or seen: its notification goes too. A host that isn't connected knows better.
        let over = told.keys.filter { !ids.contains($0) && connected.contains(String($0.prefix(36))) }
        let center = UNUserNotificationCenter.current()
        if !over.isEmpty {
            center.removeDeliveredNotifications(withIdentifiers: over.map { String($0.dropFirst(37)) })
            for id in over { told[id] = nil }
        }
        let active = UIApplication.shared.applicationState == .active
        for item in news {
            let id = entryID(item)
            guard told[id] != item.session.since else { continue }
            told[id] = item.session.since
            let waits = item.session.boardState == .waiting
            // What was there already when the app was opened is in the list.
            guard !active || item.session.since > activeSince, !isShown(item.ref) else { continue }
            guard settings.notifies, waits || settings.notifiesDone, !pushes(item.ref.host) else { continue }
            let content = UNMutableNotificationContent()
            let says = item.session.news
            content.title = settings.useLock ? "Swarm" : item.session.name
            content.subtitle = settings.useLock ? "" : item.host.host.title
            content.body = settings.useLock ? (waits ? "An agent is waiting for you." : "An agent has ended its work.") : says.text
            content.sound = .default
            content.threadIdentifier = item.ref.host.uuidString
            content.userInfo = ["host": item.ref.host.uuidString, "session": item.ref.id, "kind": says.rawValue]
            center.add(UNNotificationRequest(identifier: item.ref.id, content: content, trigger: nil))
        }
        store.set(told, forKey: "told")
    }

    /// Whether the user can see it in one of the app's windows. With several windows on an iPad's
    /// screen, the app being active doesn't say that.
    func isShown(_ ref: SessionRef) -> Bool {
        app.windows.contains { $0.scene?.activationState == .foregroundActive && ($0.place == .agents || $0.place.session == ref) }
    }

    private func entryID(_ item: AppModel.Item) -> String { "\(item.ref.host)/\(item.ref.id)" }

    // MARK: On and off

    func turn(on: Bool) async {
        guard on else {
            settings.notifies = false
            return settingsChanged()
        }
        let allowed = (try? await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound])) ?? false
        settings.notifies = allowed
        problem = allowed ? nil : "Notifications are off for Swarm in the iPad’s Settings."
        settingsChanged()
    }

    func settingsChanged() {
        if hasRelay, settings.notifies || settings.showsActivity { UIApplication.shared.registerForRemoteNotifications() }
        if !settings.showsActivity { for activity in activities.values { end(activity) } }
        look()
        for host in app.hosts { Task { await register(host) } }
    }

    func becameActive() {
        activeSince = .now
        UNUserNotificationCenter.current().removeAllDeliveredNotifications()
        // The token can change at any start.
        if hasRelay, settings.notifies || settings.showsActivity { UIApplication.shared.registerForRemoteNotifications() }
        look()
    }

    func enteredBackground() {
        look()
        guard settings.notifies else { return }
        let next = BGAppRefreshTaskRequest(identifier: Self.task)
        next.earliestBeginDate = .now + 15 * 60
        try? BGTaskScheduler.shared.submit(next)
    }

    /// iPadOS gives the app a moment in the background.
    nonisolated static func check() async {
        await MainActor.run { AppModel.shared.notifier.enteredBackground() }
        await AppModel.shared.check()
    }

    /// Shows where a widget or notification leads.
    func go(to route: Route) {
        Task {
            guard let window = try? await app.ready() else { return }
            window.sheet = nil
            switch route {
            case .agents: window.place = .agents
            case .session(let host, let id): if app.host(host) != nil { window.open(SessionRef(host: host, id: id)) }
            }
        }
    }

    // MARK: Live Activities

    private func showActivities() {
        guard settings.showsActivity, canShowActivities else { return }
        for host in app.hosts where host.state == .connected {
            let states = host.sessions.map(\.boardState)
            let count = { (s: Set<Board.Agent.State>) in states.count { s.contains($0) } }
            let now = HostActivity.ContentState(waiting: count([.waiting]), working: count([.working]), done: count([.done, .failed]))
            let busy = now.waiting + now.working > 0
            if let activity = activities[host.id] {
                if !busy { end(activity, as: now) } else if activity.content.state != now { Task { await activity.update(Self.content(now)) } }
            } else if busy, UIApplication.shared.applicationState == .active {
                let what = HostActivity(host: host.id, name: settings.useLock ? "Swarm" : host.host.title)
                if let made = try? Activity.request(attributes: what, content: Self.content(now), pushType: hasRelay ? .token : nil) { follow(made) }
            }
        }
        for (id, activity) in activities where app.host(id) == nil { end(activity) }
    }

    private static func content(_ state: HostActivity.ContentState) -> ActivityContent<HostActivity.ContentState> {
        ActivityContent(state: state, staleDate: .now + 15 * 60)
    }

    private func follow(_ activity: Activity<HostActivity>) {
        let host = activity.attributes.host
        activities[host] = activity
        Task {
            for await state in activity.activityStateUpdates where state == .ended || state == .dismissed {
                if activities[host]?.id == activity.id { activities[host] = nil }
                activityTickets[host] = nil
            }
        }
        guard hasRelay else { return }
        Task {
            for await token in activity.pushTokenUpdates {
                activityTickets[host] = try? await ticket(for: token, "activity")
                if let h = app.host(host) { await register(h) }
            }
        }
    }

    private func end(_ activity: Activity<HostActivity>, as state: HostActivity.ContentState? = nil) {
        activities[activity.attributes.host] = nil
        activityTickets[activity.attributes.host] = nil
        Task { await activity.end(state.map(Self.content), dismissalPolicy: state == nil ? .immediate : .default) }
    }

    // MARK: Through the relay

    func gotToken(_ token: Data) async {
        do {
            ticket = try await ticket(for: token, "alerts")
            problem = nil
        } catch {
            problem = "The notification service can’t be reached: \(error.localizedDescription)"
        }
        for host in app.hosts { await register(host) }
    }

    func noToken(_ error: Error) { problem = "iPadOS refused notifications: \(error.localizedDescription)" }

    /// Trades a push token for what hosts can send with, which tells them nothing.
    private func ticket(for token: Data, _ purpose: String) async throws -> String {
        struct Answer: Decodable { let ticket: String }
        guard let relay else { throw URLError(.badURL) }
        var request = URLRequest(url: relay.appending(path: "v1/ticket"))
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "content-type")
        #if DEBUG
        let sandbox = true
        #else
        let sandbox = false
        #endif
        request.httpBody = try JSONSerialization.data(withJSONObject: [
            "token": token.map { String(format: "%02x", $0) }.joined(), "purpose": purpose, "sandbox": sandbox,
        ])
        let (data, response) = try await URLSession.shared.data(for: request)
        guard (response as? HTTPURLResponse)?.statusCode == 200 else { throw URLError(.badServerResponse) }
        return try JSONDecoder().decode(Answer.self, from: data).ticket
    }

    /// Tells a host how to reach this iPad, or not to any more.
    private func register(_ host: HostConnection) async {
        guard let relay, host.state == .connected, registering.insert(host.id).inserted else { return }
        defer { registering.remove(host.id) }
        let wants = settings.notifies || settings.showsActivity && activityTickets[host.id] != nil
        let known = pushHosts
        do {
            if wants, let ticket {
                let device = PushDevice(id: device, relay: relay.absoluteString, ticket: ticket, host: host.id.uuidString,
                                        waits: settings.notifies, done: settings.notifiesDone, activity: settings.showsActivity ? activityTickets[host.id] : nil)
                guard registered[host.id] != device else { return }
                try await host.call { try await $0.pushAdd(device: device) }
                registered[host.id] = device
                store.set(Array(Set(known + [host.id.uuidString])), forKey: "pushHosts")
            } else if !wants, known.contains(host.id.uuidString) {
                try await host.call { try await $0.pushRemove(device: device) }
                registered[host.id] = nil
                store.set(known.filter { $0 != host.id.uuidString }, forKey: "pushHosts")
            }
            refused[host.id] = nil
        } catch {
            refused[host.id] = explain(error)
        }
    }

    /// Hosts that were told how to reach this iPad. They remember it, so it's remembered here.
    private var pushHosts: [String] { store.stringArray(forKey: "pushHosts") ?? [] }
    func pushes(_ host: Host.ID) -> Bool { hasRelay && pushHosts.contains(host.uuidString) }

    func test(_ host: HostConnection) async throws {
        try await host.call { [device] in try await $0.pushTest(device: device) }
    }

    /// The host is being removed from the app.
    func forget(_ host: HostConnection) async {
        if pushes(host.id) {
            try? await host.call { [device] in try await $0.pushRemove(device: device) }
        }
        registered[host.id] = nil
        store.set(pushHosts.filter { $0 != host.id.uuidString }, forKey: "pushHosts")
        if let activity = activities[host.id] { end(activity) }
        look()
    }
}

extension Session {
    var boardState: Board.Agent.State {
        if waits { return .waiting }
        return switch agent?.state ?? program?.state {
        case .blocked: .waiting
        case .working: .working
        case .done: .done
        case .error: .failed
        case .idle, nil: .idle
        }
    }

    /// When it began to be like that.
    var since: Date { Date(timeIntervalSince1970: Double(agent?.sinceMs ?? 0) / 1000) }

    var news: News {
        switch boardState {
        case .waiting: program?.waitsFor.flatMap(News.init) ?? .waiting
        case .failed: .failed
        default: .done
        }
    }
}

final class AppDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    func application(_ application: UIApplication, didFinishLaunchingWithOptions options: [UIApplication.LaunchOptionsKey: Any]?) -> Bool {
        UNUserNotificationCenter.current().delegate = self
        return true
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken token: Data) {
        Task { await AppModel.shared.notifier.gotToken(token) }
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) {
        AppModel.shared.notifier.noToken(error)
    }

    /// Nothing on top of what shows the same.
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification) async -> UNNotificationPresentationOptions {
        let info = notification.request.content.userInfo
        guard let host = (info["host"] as? String).flatMap(UUID.init), let session = info["session"] as? String else { return [.banner, .sound] }
        return await MainActor.run { AppModel.shared.notifier.isShown(SessionRef(host: host, id: session)) } ? [] : [.banner, .list, .sound]
    }

    /// Something that waits leads to its card, with the prompt. Nothing is approved from a notification.
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse) async {
        let info = response.notification.request.content.userInfo
        let news = (info["kind"] as? String).flatMap(News.init)
        let host = (info["host"] as? String).flatMap(UUID.init), session = info["session"] as? String
        await MainActor.run {
            if let news, !news.waits, news != .test, let host, let session {
                AppModel.shared.notifier.go(to: .session(host: host, id: session))
            } else {
                AppModel.shared.notifier.go(to: .agents)
            }
        }
    }
}
