import SwiftUI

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
    case peek(SessionRef)
    /// Layouts and the hosts' own actions, for a session if there is one.
    case start(SessionRef?)
    case action(HostAction, Host.ID, SessionRef?)
    case share(URL)

    var id: Self { self }
}

/// Which window it is. iPadOS gives it back when it restores the window.
struct WindowID: Codable, Hashable {
    var id = UUID()
    /// What it was opened for.
    var session: SessionRef?
}

/// One window: what's on screen in it, and what it asks.
@MainActor @Observable
final class WindowModel {
    typealias Item = AppModel.Item

    let app: AppModel
    nonisolated let id: UUID
    let workspace: Workspace
    @ObservationIgnored let cover: CoverWindow
    @ObservationIgnored weak var scene: UIWindowScene?
    var place: Place = .agents { didSet { placeChanged() } }
    var sheet: Sheet?
    /// The session whose name or new group is being typed.
    var renaming: Item?
    var grouping: Item?
    /// What takes a while, to show that it's happening.
    private(set) var busy: String?
    private(set) var question: Question?
    private var waitingQuestions: [Question] = []

    init(app: AppModel, id: UUID, workspace: Workspace) {
        self.app = app
        self.id = id
        self.workspace = workspace
        cover = CoverWindow(lock: app.lock)
        workspace.sendToOthers = { [weak self] ref, data in self?.send(data, toAllBut: ref) }
        // Where the user was. The sessions may be gone; then their panes say so.
        if let last = workspace.focused, hosts.contains(where: { $0.id == last.host }) {
            place = .session(last)
        } else if hosts.count == 1 {
            place = .host(hosts[0].id)
        }
    }

    /// Where a window's panes are saved. The first window of an app that was closed, not only left,
    /// is a new one to iPadOS; it continues with the panes used last.
    static func file(for id: WindowID, first: Bool) -> URL {
        let folder = URL.applicationSupportDirectory.appending(path: "windows")
        let file = folder.appending(path: "\(id.id).json")
        let files = FileManager.default
        func changed(_ url: URL) -> Date { (try? url.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast }
        let saved = ((try? files.contentsOfDirectory(at: folder, includingPropertiesForKeys: [.contentModificationDateKey])) ?? [])
            .sorted { changed($0) > changed($1) }
        if first, id.session == nil, let last = saved.first, !saved.contains(where: { $0.lastPathComponent == file.lastPathComponent }) {
            try? files.moveItem(at: last, to: file)
        }
        // Those of windows closed long ago.
        for old in saved.dropFirst(12) { try? files.removeItem(at: old) }
        return file
    }

    // What all windows share.
    var settings: Settings { app.settings }
    var lock: Lock { app.lock }
    var key: DeviceKey? { app.key }
    var keyError: String? { app.keyError }
    var hosts: [HostConnection] { app.hosts }
    var allSessions: [Item] { app.allSessions }
    var agents: [Item] { app.agents }
    var waiting: Int { app.waiting }
    func host(_ id: Host.ID) -> HostConnection? { app.host(id) }
    func session(_ ref: SessionRef) -> Session? { app.session(ref) }

    func save(_ host: Host) {
        app.save(host)
        place = .host(host.id)
    }

    func remove(_ host: Host) { app.remove(host) }

    var title: String {
        switch place {
        case .agents: "Agents"
        case .host(let id): host(id)?.host.title ?? "Host"
        case .session(let ref): session(ref)?.name ?? "Session"
        }
    }

    // MARK: Sessions

    func open(_ ref: SessionRef) {
        claim(ref)
        workspace.open(ref)
        place = .session(ref)
    }

    func split(with ref: SessionRef, _ edge: Workspace.Edge, at: SessionRef? = nil) {
        claim(ref)
        workspace.split(with: ref, edge, at: at)
        place = .session(ref)
    }

    /// Takes the session's terminal from the window that had it.
    func claim(_ ref: SessionRef) { host(ref.host)?.terminal(for: ref.id).window = id }

    func isElsewhere(_ ref: SessionRef) -> Bool {
        guard let window = app.window(showing: ref) else { return false }
        return window !== self
    }

    func closePane(_ ref: SessionRef? = nil) {
        guard let ref = ref ?? workspace.focused else { return }
        workspace.close(ref)
        if place.session != nil { place = workspace.focused.map(Place.session) ?? .agents }
    }

    /// Takes sessions that are going off the screen.
    func forget(where test: (SessionRef) -> Bool) {
        workspace.closeAll(where: test)
        if let ref = place.session, test(ref) { place = workspace.focused.map(Place.session) ?? .agents }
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
        guard let ref = place.session, !isElsewhere(ref) else { return nil }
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
            for window in app.windows { window.forget { $0 == item.ref } }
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
        for other in workspace.panes where other != ref && !isElsewhere(other) {
            host(other.host)?.terminal(for: other.id).type(data)
        }
    }

    // MARK: Layouts and export

    /// Starts a layout's sessions and shows its first tab. The others are in the list, in a group.
    func startLayout(_ name: String, on host: HostConnection) async {
        busy = "Starting \(name)…"
        defer { busy = nil }
        do {
            let started = try await host.call { try await $0.startLayout(name: name) }
            await host.refresh()
            let first = started.panes.filter { $0.tab == started.panes.first?.tab }
            let refs = first.map { (ref: SessionRef(host: host.id, id: $0.session), down: $0.down) }
            for pane in refs { claim(pane.ref) }
            workspace.arrange(refs)
            if let focused = workspace.focused, !refs.isEmpty { place = .session(focused) }
            if started.elsewhere > 0 {
                ask(Question(title: "Some sessions are elsewhere", text: "“\(name)” also started \(started.elsewhere) on other hosts. "
                        + "They show up here if you’ve added those hosts."))
            }
        } catch {
            await host.refresh()
            failed("“\(name)” didn’t start", error)
        }
    }

    /// Gets a session's whole output and offers it to other apps.
    func export(_ item: Item, as kind: ExportKind) {
        guard busy == nil else { return }
        busy = "Getting the output…"
        Task {
            defer { busy = nil }
            do {
                let data = try await item.host.call { try await $0.exportOutput(id: item.ref.id, kind: kind) }
                sheet = .share(try SharedFile.write(data, name: item.session.name, ending: kind == .page ? "html" : "txt"))
            } catch {
                failed("Not exported", error)
            }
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
}
