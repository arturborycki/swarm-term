import AppIntents
import SwiftUI

// What Shortcuts and Siri can do. All of it opens the app, so it waits for the lock like the user
// does, and shows what it did. Approving isn't here: that takes seeing what's asked.

enum IntentProblem: Error, CustomLocalizedStringResourceConvertible {
    case noHost, notConnected(String), locked, failed(String)

    var localizedStringResource: LocalizedStringResource {
        switch self {
        case .noHost: "That host isn’t in Swarm any more."
        case .notConnected(let name): "\(name) isn’t connected."
        case .locked: "Swarm is locked."
        case .failed(let why): "\(why)"
        }
    }
}

extension AppModel {
    /// Waits until the app is open and unlocked, with a window.
    func ready() async throws -> WindowModel {
        for _ in 0..<240 {
            if let window = windows.first, window.scene != nil, !lock.locked { return window }
            try await Task.sleep(for: .milliseconds(250))
        }
        throw IntentProblem.locked
    }

    /// Waits a while for a host to be connected; one that's off is connected for this.
    func connected(_ id: Host.ID) async throws -> HostConnection {
        guard let host = host(id) else { throw IntentProblem.noHost }
        if host.state == .off { host.connect() }
        for _ in 0..<80 {
            switch host.state {
            case .connected: return host
            case .failed, .askTrust, .needsKey, .needsDaemon: throw IntentProblem.notConnected(host.host.title)
            default: try await Task.sleep(for: .milliseconds(250))
            }
        }
        throw IntentProblem.notConnected(host.host.title)
    }
}

struct HostEntity: AppEntity {
    static let typeDisplayRepresentation: TypeDisplayRepresentation = "Host"
    static let defaultQuery = HostQuery()
    let id: UUID
    let name: String
    var displayRepresentation: DisplayRepresentation { DisplayRepresentation(title: "\(name)") }
}

struct HostQuery: EntityQuery {
    @MainActor func entities(for ids: [UUID]) async throws -> [HostEntity] { all().filter { ids.contains($0.id) } }
    @MainActor func suggestedEntities() async throws -> [HostEntity] { all() }
    @MainActor private func all() -> [HostEntity] { AppModel.shared.store.hosts.map { HostEntity(id: $0.id, name: $0.title) } }
}

struct SessionEntity: AppEntity {
    static let typeDisplayRepresentation: TypeDisplayRepresentation = "Session"
    static let defaultQuery = SessionQuery()
    /// The host and the session on it.
    let id: String
    let name: String
    let host: String
    var displayRepresentation: DisplayRepresentation { DisplayRepresentation(title: "\(name)", subtitle: "\(host)") }

    @MainActor init(_ item: AppModel.Item) {
        id = "\(item.ref.host)/\(item.ref.id)"
        name = item.session.name
        host = item.host.host.title
    }

    var ref: SessionRef? {
        let parts = id.split(separator: "/", maxSplits: 1)
        guard parts.count == 2, let host = UUID(uuidString: String(parts[0])) else { return nil }
        return SessionRef(host: host, id: String(parts[1]))
    }
}

struct SessionQuery: EntityStringQuery {
    @MainActor func entities(for ids: [String]) async throws -> [SessionEntity] { await all().filter { ids.contains($0.id) } }
    @MainActor func entities(matching text: String) async throws -> [SessionEntity] { await all().filter { $0.name.localizedCaseInsensitiveContains(text) } }
    @MainActor func suggestedEntities() async throws -> [SessionEntity] { await all() }

    @MainActor private func all() async -> [SessionEntity] {
        let model = AppModel.shared
        // Names tell something too, so a locked app gives none.
        if model.lock.locked { return [] }
        for _ in 0..<12 where model.hosts.contains(where: { $0.state == .connecting }) { try? await Task.sleep(for: .milliseconds(250)) }
        return model.allSessions.map(SessionEntity.init)
    }
}

struct StartAgentIntent: AppIntent {
    static let title: LocalizedStringResource = "Start an Agent"
    static let description = IntentDescription("Starts a coding agent on a task, in a worktree of its own, on one of your hosts.")
    static let openAppWhenRun = true

    @Parameter(title: "Task", inputOptions: .init(multiline: true), requestValueDialog: "What should it do?") var task: String
    @Parameter(title: "Host") var host: HostEntity
    @Parameter(title: "Folder", description: "The repository on the host.", inputOptions: .init(capitalizationType: String.IntentInputOptions.CapitalizationType.none, autocorrect: false)) var folder: String
    @Parameter(title: "Agent", default: "claude", inputOptions: .init(capitalizationType: String.IntentInputOptions.CapitalizationType.none, autocorrect: false)) var agent: String
    @Parameter(title: "Worktree of Its Own", default: true) var worktree: Bool

    static var parameterSummary: some ParameterSummary {
        Summary("Start \(\.$agent) on \(\.$host) in \(\.$folder): \(\.$task)") { \.$worktree }
    }

    @MainActor func perform() async throws -> some IntentResult & ReturnsValue<SessionEntity?> {
        let window = try await AppModel.shared.ready()
        let connection = try await AppModel.shared.connected(host.id)
        let new = NewAgent(folder: folder, agent: agent, task: task, name: nil, worktree: worktree)
        do {
            let id = try await connection.call { try await $0.startAgent(new: new) }
            await connection.refresh()
            let ref = SessionRef(host: host.id, id: id)
            window.open(ref)
            return .result(value: AppModel.shared.allSessions.first { $0.ref == ref }.map(SessionEntity.init))
        } catch { throw IntentProblem.failed(explain(error)) }
    }
}

struct StartLayoutIntent: AppIntent {
    static let title: LocalizedStringResource = "Start a Layout"
    static let description = IntentDescription("Starts the sessions of a layout saved on one of your hosts.")
    static let openAppWhenRun = true

    @Parameter(title: "Layout", inputOptions: .init(capitalizationType: String.IntentInputOptions.CapitalizationType.none, autocorrect: false)) var name: String
    @Parameter(title: "Host") var host: HostEntity

    static var parameterSummary: some ParameterSummary { Summary("Start the layout \(\.$name) on \(\.$host)") }

    @MainActor func perform() async throws -> some IntentResult {
        let window = try await AppModel.shared.ready()
        await window.startLayout(name, on: try await AppModel.shared.connected(host.id))
        return .result()
    }
}

struct OpenSessionIntent: OpenIntent {
    static let title: LocalizedStringResource = "Open a Session"
    static let description = IntentDescription("Shows a session in Swarm.")

    @Parameter(title: "Session") var target: SessionEntity

    @MainActor func perform() async throws -> some IntentResult {
        let window = try await AppModel.shared.ready()
        if let ref = target.ref { window.open(ref) }
        return .result()
    }
}

struct WaitingAgentsIntent: AppIntent {
    static let title: LocalizedStringResource = "Show Waiting Agents"
    static let description = IntentDescription("Opens the agents in Swarm, and returns those that wait for you.")
    static let openAppWhenRun = true

    @MainActor func perform() async throws -> some IntentResult & ReturnsValue<[SessionEntity]> & ProvidesDialog {
        let app = AppModel.shared
        let window = try await app.ready()
        window.place = .agents
        for _ in 0..<40 where app.hosts.contains(where: { $0.state == .connecting }) { try await Task.sleep(for: .milliseconds(250)) }
        let waiting = app.agents.filter(\.session.waits)
        let names = waiting.map(\.session.name).formatted()
        return .result(value: waiting.map(SessionEntity.init), dialog: waiting.isEmpty ? "No agent is waiting for you." : "Waiting for you: \(names).")
    }
}

struct SwarmShortcuts: AppShortcutsProvider {
    static var appShortcuts: [AppShortcut] {
        AppShortcut(intent: StartAgentIntent(), phrases: ["Start an agent in \(.applicationName)", "Start an agent with \(.applicationName)"],
                    shortTitle: "Start an Agent", systemImageName: "sparkles")
        AppShortcut(intent: WaitingAgentsIntent(), phrases: ["Which agents are waiting in \(.applicationName)", "Show agents in \(.applicationName)"],
                    shortTitle: "Waiting Agents", systemImageName: "exclamationmark.circle")
        AppShortcut(intent: OpenSessionIntent(), phrases: ["Open a session in \(.applicationName)"],
                    shortTitle: "Open a Session", systemImageName: "terminal")
    }
}
