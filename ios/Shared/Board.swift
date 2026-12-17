import Foundation

/// The agents as the app saw them last, for its widget and its notifications. It's in the folder
/// they share with the app, and nowhere else.
struct Board: Codable, Equatable {
    struct Agent: Codable, Equatable, Identifiable {
        enum State: String, Codable { case waiting, failed, done, working, idle }

        let host: UUID
        let session: String
        var name: String
        var hostName: String
        var state: State
        var since: Date
        var id: String { "\(host)/\(session)" }
    }

    /// Every session, agent or not: a notification may be about any.
    var sessions: [Agent] = []
    /// Those to show as agents, the ones that need the user first.
    var agents: [String] = []
    var hosts: [UUID: String] = [:]
    var at = Date.distantPast
    /// The user locks the app, so there are no names here, only what they're called instead.
    var hidesNames = false

    var shown: [Agent] { agents.compactMap { id in sessions.first { $0.id == id } } }
    func count(_ state: Agent.State) -> Int { shown.count { $0.state == state } }

    // MARK: Notifications

    /// What a notification calls a session. `nil`: what it says already is all there is to say.
    func words(for news: News, host: UUID, session: String) -> (title: String, subtitle: String)? {
        guard !hidesNames, let hostName = hosts[host] else { return nil }
        // One started since the app last looked has no name here.
        guard let known = sessions.first(where: { $0.host == host && $0.session == session }) else { return (hostName, "") }
        return (known.name, hostName)
    }

    /// Takes in what a notification says. Whether that changed anything.
    mutating func hear(_ news: News, host: UUID, session: String) -> Bool {
        guard news != .test, let i = sessions.firstIndex(where: { $0.host == host && $0.session == session }) else { return false }
        sessions[i].state = news.waits ? .waiting : news == .failed ? .failed : .done
        sessions[i].since = .now
        let id = sessions[i].id
        agents.removeAll { $0 == id }
        agents.insert(id, at: 0)
        at = .now
        return true
    }

    // MARK: Where it is

    /// The group of the app and its extensions. Missing from a build without that entitlement.
    private static var file: URL? {
        guard let group = Bundle.main.object(forInfoDictionaryKey: "SwarmGroup") as? String else { return nil }
        return FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: group)?.appending(path: "board.json")
    }

    static func read() -> Board {
        guard let file, let data = try? Data(contentsOf: file), let board = try? JSONDecoder().decode(Board.self, from: data) else { return Board() }
        return board
    }

    func write() {
        guard let file = Self.file else { return }
        // A widget and a notification are drawn while the iPad is locked.
        try? JSONEncoder().encode(self).write(to: file, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
    }
}

/// Where a widget, a Live Activity or a notification leads. It only shows something.
enum Route: Equatable {
    case agents
    case session(host: UUID, id: String)

    var url: URL {
        switch self {
        case .agents: URL(string: "swarm://agents")!
        case .session(let host, let id): URL(string: "swarm://session/\(host)/\(id)")!
        }
    }

    init?(_ url: URL) {
        guard url.scheme == "swarm" else { return nil }
        let parts = url.pathComponents.filter { $0 != "/" }
        switch url.host() {
        case "agents" where parts.isEmpty: self = .agents
        case "session" where parts.count == 2:
            guard let host = UUID(uuidString: parts[0]), parts[1].allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber) }) else { return nil }
            self = .session(host: host, id: parts[1])
        default: return nil
        }
    }
}

/// What a notification says about a session.
enum News: String {
    case permission, question, auth, waiting, done, failed, test

    /// Whether the user has something to decide.
    var waits: Bool { [.permission, .question, .auth, .waiting].contains(self) }

    var text: String {
        switch self {
        case .permission: "Needs your permission."
        case .question: "Has a question for you."
        case .auth: "Needs you to sign in."
        case .waiting: "Is waiting for you."
        case .done: "Is done."
        case .failed: "Has failed."
        case .test: "Notifications work."
        }
    }
}
