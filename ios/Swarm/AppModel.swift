import SwiftUI

/// A session on one of the hosts.
struct SessionRef: Hashable, Codable {
    let host: Host.ID
    let id: String
}

/// What the app shows beside the list.
enum Place: Hashable, Codable {
    case agents
    case host(Host.ID)
    case session(SessionRef)

    var session: SessionRef? {
        if case .session(let ref) = self { ref } else { nil }
    }
}

enum Sheet: Identifiable, Hashable {
    case host(Host)
    case newAgent(Host.ID?)
    case search
    case settings
    case key
    case split(Workspace.Edge)

    var id: Self { self }
}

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

/// The app's state: the device key, the hosts with their connections, and what's on screen.
@MainActor @Observable
final class AppModel {
    struct Item: Identifiable {
        let ref: SessionRef
        let session: Session
        let host: HostConnection
        var id: SessionRef { ref }
    }

    let store = HostStore()
    let settings = Settings()
    let workspace = Workspace()
    let lock: Lock
    private(set) var key: DeviceKey?
    private(set) var keyError: String?
    /// One for each host, in their order.
    private(set) var hosts: [HostConnection] = []
    var place: Place = .agents { didSet { placeChanged() } }
    var sheet: Sheet?
    /// The session whose name or new group is being typed.
    var renaming: Item?
    var grouping: Item?
    private(set) var question: Question?
    private var waitingQuestions: [Question] = []

    /// How long connections are kept after the app leaves the screen, for quick switches. iOS
    /// gives about 30 seconds.
    private static let grace = Duration.seconds(15)
    private var leaving: Task<Void, Never>?

    init() {
        lock = Lock(settings: settings)
        do {
            key = try DeviceKey.load()
        } catch {
            keyError = error.localizedDescription
        }
        for host in store.hosts { add(host) }
        workspace.sendToOthers = { [weak self] ref, data in self?.send(data, toAllBut: ref) }
        // Where the user was. The sessions may be gone; then their panes say so.
        if let last = workspace.focused, hosts.contains(where: { $0.id == last.host }) {
            place = .session(last)
        } else if hosts.count == 1 {
            place = .host(hosts[0].id)
        }
    }

    // MARK: Hosts

    private func add(_ host: Host) {
        guard let key else { return }
        let made = HostConnection(host: host, key: key, settings: settings) { [store] in store.save($0) }
        made.ask = { [weak self] in self?.ask($0) }
        made.typed = { [weak self] ref, data in self?.workspace.typed(in: ref, data) }
        made.openLocal = { [weak self] ref, url in self?.workspace.side = .browser(ref, url) }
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
        place = .host(host.id)
    }

    func remove(_ host: Host) {
        workspace.closeAll { $0.host == host.id }
        if place == .host(host.id) || place.session?.host == host.id { place = .agents }
        hosts.first { $0.id == host.id }?.close()
        hosts.removeAll { $0.id == host.id }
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

    func open(_ ref: SessionRef) {
        workspace.open(ref)
        place = .session(ref)
    }

    func split(with ref: SessionRef, _ edge: Workspace.Edge) {
        workspace.split(with: ref, edge)
        place = .session(ref)
    }

    func closePane() {
        guard let ref = workspace.focused else { return }
        workspace.close(ref)
        if let next = workspace.focused { place = .session(next) } else { place = .agents }
    }

    private func placeChanged() {
        guard case .session(let ref) = place else { return }
        if workspace.focused != ref { workspace.open(ref) }
        // It's been seen now.
        if let s = session(ref), s.program?.state == .done || s.program?.state == .error, let h = host(ref.host) {
            Task { try? await h.call { try await $0.seen(id: ref.id) } }
        }
    }

    var focusedTerminal: TerminalController? {
        guard let ref = place.session else { return nil }
        return host(ref.host)?.terminal(for: ref.id)
    }

    /// In the folder of the session on screen, or on the host that is, or on the first one.
    func newSession(on id: Host.ID? = nil, then use: ((SessionRef) -> Void)? = nil) {
        let current = place.session.flatMap { r in id == nil || id == r.host ? session(r) : nil }
        let shown: Host.ID? = switch place {
        case .host(let id): id
        case .session(let ref): ref.host
        case .agents: nil
        }
        guard let h = (id ?? shown).flatMap(host) ?? hosts.first(where: { $0.state == .connected }) else { return }
        Task {
            do {
                let made = try await h.call { try await $0.createShell(cols: 80, rows: 24, cwd: current?.cwd, group: current?.group) }
                await h.refresh()
                let ref = SessionRef(host: h.id, id: made.id)
                if let use { use(ref) } else { open(ref) }
            } catch {
                failed("No new session", error)
            }
        }
    }

    /// Ends a session, after asking: its program and output are gone for good.
    func end(_ item: Item) {
        let does = item.session.running
            ? "This ends \(item.session.foreground ?? "its program") on \(item.host.host.title) and deletes its output."
            : "Its output is deleted."
        ask(Question(title: item.session.running ? "End “\(item.session.name)”?" : "Remove “\(item.session.name)”?", text: does,
                     action: item.session.running ? "End" : "Remove", role: .destructive) { [self] in
            run("Not ended", on: item.host) { try await $0.remove(id: item.ref.id) }
            workspace.close(item.ref)
            if place == .session(item.ref) { place = workspace.focused.map(Place.session) ?? .agents }
        })
    }

    /// Runs something on a host, and says so if it fails.
    func run(_ title: String, on host: HostConnection, _ work: @escaping (Connection) async throws -> Void) {
        Task {
            do {
                try await host.call(work)
                await host.refresh()
            } catch {
                failed(title, error)
            }
        }
    }

    /// Typing goes to every pane while inputs are synchronized.
    private func send(_ data: Data, toAllBut ref: SessionRef) {
        for other in workspace.panes where other != ref {
            host(other.host)?.terminal(for: other.id).type(data)
        }
    }

    // MARK: Questions

    /// Shows `q`, after those already there.
    func ask(_ q: Question) {
        // A program that asks over and over gets no pile of questions.
        guard waitingQuestions.count < 3 else { return }
        if question == nil { question = q } else { waitingQuestions.append(q) }
    }

    func failed(_ title: String, _ error: Error) {
        if error is CancellationError { return }
        ask(Question(title: title, text: explain(error)))
    }

    func answered() {
        question = nil
        guard !waitingQuestions.isEmpty else { return }
        let next = waitingQuestions.removeFirst()
        // An alert can't follow another at once.
        Task {
            try? await Task.sleep(for: .milliseconds(400))
            question = next
        }
    }

    // MARK: Background

    func enteredBackground() {
        lock.left()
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

    func becameActive() {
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
