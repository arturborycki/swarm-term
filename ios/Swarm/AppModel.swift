import SwiftUI

/// Something a program or a finished action wants the user to decide or know.
struct Question: Identifiable {
    let id = UUID()
    let title: String
    let text: String
    /// `nil`: there's only something to know.
    var action: String?
    var role: ButtonRole?
    var run: () -> Void = {}
}

/// What all windows share: the device key, the hosts with their connections, and the settings.
@MainActor @Observable
final class AppModel {
    static let shared = AppModel()

    struct Item: Identifiable {
        let ref: SessionRef
        let session: Session
        let host: HostConnection
        var id: SessionRef { ref }
    }

    let store = HostStore()
    let settings = Settings()
    let lock: Lock
    private(set) var key: DeviceKey?
    private(set) var keyError: String?
    /// One for each host, in their order.
    private(set) var hosts: [HostConnection] = []
    /// The one used last comes first.
    private(set) var windows: [WindowModel] = []
    @ObservationIgnored private(set) lazy var notifier = Notifier(app: self)

    /// How long connections are kept after the app leaves the screen, for quick switches. iOS
    /// gives about 30 seconds.
    private static let grace = Duration.seconds(15)
    private var leaving: Task<Void, Never>?

    private init() {
        lock = Lock(settings: settings)
        load()
        let center = NotificationCenter.default
        center.addObserver(forName: UIWindow.didBecomeKeyNotification, object: nil, queue: .main) { [weak self] note in
            let window = note.object as? UIWindow
            MainActor.assumeIsolated { self?.used(window?.windowScene) }
        }
        center.addObserver(forName: UIScene.didDisconnectNotification, object: nil, queue: .main) { [weak self] note in
            let scene = note.object as? UIScene
            MainActor.assumeIsolated { self?.windows.removeAll { $0.scene === scene && scene != nil } }
        }
    }

    /// The key and the hosts. Neither can be read while the iPad is locked, when iPadOS may start
    /// the app for a check in the background; then this is done again once it's open.
    private func load() {
        do {
            key = try DeviceKey.load()
            keyError = nil
        } catch {
            return keyError = error.localizedDescription
        }
        if store.isUnread { store.read() }
        for host in store.hosts where self.host(host.id) == nil { add(host) }
    }

    // MARK: Windows

    /// The window `id` stands for, made if it isn't there yet.
    func window(_ id: WindowID) -> WindowModel {
        if let open = windows.first(where: { $0.id == id.id }) { return open }
        let file = WindowModel.file(for: id, first: windows.isEmpty)
        let made = WindowModel(app: self, id: id.id, workspace: Workspace(file: file))
        // Later it continues with what was in it last.
        if let ref = id.session, made.workspace.panes.isEmpty { made.open(ref) }
        windows.append(made)
        return made
    }

    private func used(_ scene: UIWindowScene?) {
        guard let scene, let i = windows.firstIndex(where: { $0.scene === scene }), i > 0 else { return }
        windows.insert(windows.remove(at: i), at: 0)
    }

    /// The window a session is on screen in. Its terminal can be in one window at a time.
    func window(showing ref: SessionRef) -> WindowModel? {
        guard let owner = host(ref.host)?.terminal(for: ref.id).window else { return nil }
        return windows.first { $0.id == owner && $0.workspace.panes.contains(ref) }
    }

    // MARK: Hosts

    private func add(_ host: Host) {
        guard let key else { return }
        let made = HostConnection(host: host, key: key, settings: settings) { [store] in store.save($0) }
        made.ask = { [weak self] ref, question in (self?.window(showing: ref) ?? self?.windows.first)?.ask(question) }
        made.typed = { [weak self] ref, data in self?.window(showing: ref)?.workspace.typed(in: ref, data) }
        made.changed = { [weak self] in self?.notifier.changed($0) }
        made.openLocal = { [weak self] ref, url in self?.window(showing: ref)?.workspace.side = .browser(ref, url) }
        hosts.append(made)
    }

    func save(_ host: Host) {
        let old = store.hosts.first { $0.id == host.id }
        store.save(host)
        if let i = hosts.firstIndex(where: { $0.id == host.id }) {
            if old == host { return }
            // Only a new name: the connection stays.
            var renamed = host
            renamed.name = old?.name ?? ""
            if renamed == old { return hosts[i].renamed(host) }
            hosts[i].close()
            hosts.remove(at: i)
            add(host)
            hosts.insert(hosts.removeLast(), at: i)
        } else {
            add(host)
        }
    }

    func remove(_ host: Host) {
        for window in windows { window.forget { $0.host == host.id } }
        for window in windows where window.place == .host(host.id) { window.place = .agents }
        if let gone = hosts.first(where: { $0.id == host.id }) {
            hosts.removeAll { $0.id == host.id }
            // It stops sending notifications, if it can still be told.
            Task {
                await notifier.forget(gone)
                gone.close()
            }
        }
        store.remove(host)
    }

    func host(_ id: Host.ID) -> HostConnection? { hosts.first { $0.id == id } }

    // MARK: Sessions

    func session(_ ref: SessionRef) -> Session? { host(ref.host)?.sessions.first { $0.id == ref.id } }

    /// Every session, host by host, as in the list.
    var allSessions: [Item] {
        hosts.flatMap { h in h.sessions.map { Item(ref: SessionRef(host: h.id, id: $0.id), session: $0, host: h) } }
    }

    /// Every agent: first those that need the user, then those that have something to show.
    var agents: [Item] {
        func rank(_ s: Session) -> Int {
            switch s.agent?.state {
            case .blocked: 0
            case .error: 1
            case .done: 2
            case .working: 3
            default: 4
            }
        }
        return allSessions.filter { $0.session.agent != nil || $0.session.waits }.sorted {
            // Those that wait longest come first; the others by age, so that cards stay in place.
            (rank($0.session), $0.session.id) < (rank($1.session), $1.session.id)
        }
    }

    var waiting: Int { allSessions.count { $0.session.waits } }

    // MARK: Background

    func enteredBackground() {
        lock.left()
        notifier.enteredBackground()
        guard leaving == nil else { return }
        var task = UIBackgroundTaskIdentifier.invalid
        let end = {
            UIApplication.shared.endBackgroundTask(task)
            task = .invalid
        }
        task = UIApplication.shared.beginBackgroundTask(withName: "Let go of sessions") { [weak self] in
            // Less time than expected: now.
            self?.leaving?.cancel()
        }
        leaving = Task {
            try? await Task.sleep(for: Self.grace)
            if UIApplication.shared.applicationState == .background {
                await withTaskGroup(of: Void.self) { group in
                    for h in hosts { group.addTask { await h.suspend() } }
                }
            }
            leaving = nil
            end()
        }
    }

    /// Connects for a moment while the app is in the background, to see who waits.
    func check() async {
        load()
        for h in hosts { await h.resume() }
        for _ in 0..<60 where hosts.contains(where: { $0.state == .connecting }) { try? await Task.sleep(for: .milliseconds(250)) }
        for h in hosts where h.state == .connected { await h.refresh() }
        notifier.look()
        guard UIApplication.shared.applicationState == .background, leaving == nil else { return }
        for h in hosts { await h.suspend() }
    }

    func becameActive() {
        if key == nil || store.isUnread { load() }
        notifier.becameActive()
        leaving?.cancel()
        for h in hosts { Task { await h.resume() } }
        Task { await lock.unlock() }
    }
}

func explain(_ error: Error) -> String {
    switch error as? SwarmError {
    case .Failed(let reason): reason
    case nil: error.localizedDescription
    }
}
