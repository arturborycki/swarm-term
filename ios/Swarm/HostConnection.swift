import Foundation
import Observation
import UIKit

/// A host with its connection, sessions and open terminals.
///
/// iOS suspends the app soon after it leaves the screen, and its connection with it. So the app
/// lets go by itself first, and connects again when it comes back; the sessions don't notice.
@MainActor @Observable
final class HostConnection: Identifiable {
    enum State: Equatable {
        /// The user connects to this host only when they need it.
        case off
        case connecting
        case connected
        /// Trying again by itself; why the last try failed.
        case waiting(String)
        /// Let go while the app was in the background.
        case suspended
        /// Needs the user: what went wrong.
        case failed(String)
        case askTrust(key: String, fingerprint: String)
        /// The host doesn't have this iPad's key. `password`: it would take a password to add it.
        /// `note`: why the last try to add it failed.
        case needsKey(password: Bool, note: String?)
        /// Logged in, but there's no `swarmd`. `note`: why installing it failed.
        case needsDaemon(note: String?)
        /// Doing one of those two.
        case settingUp(String)
    }

    private(set) var host: Host
    private(set) var state: State = .connecting
    private(set) var sessions: [Session] = []
    private(set) var daemon: Daemon?

    /// What the app does when a terminal wants something.
    @ObservationIgnored var ask: (SessionRef, Question) -> Void = { _, _ in }
    @ObservationIgnored var typed: (SessionRef, Data) -> Void = { _, _ in }
    /// The sessions are others, or it's connected now.
    @ObservationIgnored var changed: (HostConnection) -> Void = { _ in }
    @ObservationIgnored var openLocal: (SessionRef, URL) -> Void = { _, _ in }

    nonisolated let id: Host.ID
    private let key: DeviceKey
    private let settings: Settings
    private let trusted: (Host) -> Void
    private var connection: Connection?
    /// Filled in while a view is being drawn, so not observed.
    @ObservationIgnored private var terminals: [String: TerminalController] = [:]
    private var work: Task<Void, Never>?
    private var connectedAt: ContinuousClock.Instant?
    private var refreshing = false
    private var refreshAgain = false

    init(host: Host, key: DeviceKey, settings: Settings, trusted: @escaping (Host) -> Void) {
        id = host.id
        self.host = host
        self.key = key
        self.settings = settings
        self.trusted = trusted
        if host.keepsConnected { connect() } else { state = .off }
    }

    func renamed(_ host: Host) {
        self.host = host
    }

    /// Calls the host, or fails at once when it isn't connected.
    func call<T>(_ work: (Connection) async throws -> T) async throws -> T {
        guard let connection, state == .connected else { throw SwarmError.Failed(reason: "\(host.title) isn’t connected.") }
        return try await work(connection)
    }

    func connect() {
        work?.cancel()
        work = Task { await run() }
    }

    /// Connects again after the connection was lost; not at once if it hadn't lasted.
    private func reconnect() {
        let lasted = connectedAt.map { $0.duration(to: .now) } ?? .zero
        work?.cancel()
        work = Task {
            if lasted < .seconds(10) {
                state = .waiting("the connection was lost")
                try? await Task.sleep(for: .seconds(3))
                if Task.isCancelled { return }
            }
            await run()
        }
    }

    func trust(_ hostKey: String) {
        host.trustedKey = hostKey
        trusted(host)
        connect()
    }

    /// Connects, trying again with longer and longer pauses while the host can't be reached.
    private func run(addedKey: Bool = false) async {
        await drop()
        var pause = 1.0
        while !Task.isCancelled {
            state = .connecting
            do {
                let events = Events(self)
                let made = try await Swarm.connect(target: target, x963: key.x963, signer: key, listener: events)
                if Task.isCancelled {
                    await made.close()
                    return
                }
                connection = made
                connectedAt = .now
                events.connection = made
                daemon = made.daemon()
                // Before the state, so that nobody sees a connected host without sessions.
                if let listed = try? await made.sessions() { sessions = listed }
                if Task.isCancelled {
                    await made.close()
                    return
                }
                state = .connected
                changed(self)
                for terminal in terminals.values {
                    terminal.attach(to: made)
                }
                return
            } catch ConnectError.Unreachable(let reason) {
                if Task.isCancelled { return }
                state = .waiting(reason)
                try? await Task.sleep(for: .seconds(pause))
                pause = min(pause * 2, 30)
            } catch ConnectError.UnknownHostKey(let hostKey, let fingerprint) {
                if !Task.isCancelled { state = .askTrust(key: hostKey, fingerprint: fingerprint) }
                return
            } catch ConnectError.NotAuthorized(let password) {
                // The file was written, so it isn't where this server looks, or it won't read it.
                let note = addedKey
                    ? "The key was added to ~/.ssh/authorized_keys, but the host still refuses it. Its SSH settings may not allow "
                        + "keys of this kind, or the permissions of the home folder or ~/.ssh may be too open."
                    : nil
                if !Task.isCancelled { state = .needsKey(password: password && !addedKey, note: note) }
                return
            } catch ConnectError.DaemonMissing {
                if !Task.isCancelled { state = .needsDaemon(note: nil) }
                return
            } catch {
                // Trying again wouldn't help, and servers shut out clients that keep failing.
                if !Task.isCancelled { state = .failed(Self.explain(error)) }
                return
            }
        }
    }

    private var target: Target {
        Target(host: host.address, port: host.port, user: host.user, trustedHostKey: host.trustedKey)
    }

    // MARK: Setting up a host

    /// Adds this iPad's key to the host, logging in with `password` this once, then connects.
    /// The password isn't kept.
    func addKey(password: String) {
        state = .settingUp("Adding this iPad’s key…")
        work?.cancel()
        work = Task {
            do {
                try await Swarm.addKey(target: target, password: password, x963: key.x963, comment: DeviceKey.comment)
            } catch {
                if Task.isCancelled { return }
                state = switch error as? ConnectError {
                case .WrongPassword: .needsKey(password: true, note: "The host didn’t accept that user and password.")
                case .NotAuthorized: .needsKey(password: false, note: nil)
                case .HostKeyChanged, .UnknownHostKey: .failed(Self.explain(error))
                default: .needsKey(password: true, note: Self.explain(error))
                }
                return
            }
            if !Task.isCancelled { await run(addedKey: true) }
        }
    }

    /// Has the host download and install `swarmd`, then connects.
    func installDaemon() {
        state = .settingUp("Installing swarmd on the host…")
        work?.cancel()
        work = Task {
            do {
                try await Swarm.installDaemon(target: target, x963: key.x963, signer: key)
            } catch {
                if !Task.isCancelled { state = .needsDaemon(note: Self.explain(error)) }
                return
            }
            if !Task.isCancelled { await run() }
        }
    }

    private static func explain(_ error: Error) -> String {
        switch error as? ConnectError {
        case .HostKeyChanged(let fingerprint):
            "This host's key isn't the one you trusted (now \(fingerprint.unhyphenated)). Someone may be intercepting the "
                + "connection, or the host was reinstalled. If you know it was, forget the old key in the host's settings."
        case .NoDaemon(let reason):
            "swarmd didn't start on the host.\n\(reason)"
        case .Unreachable(let reason), .SetupFailed(let reason):
            reason
        case .BadKey(let reason):
            "This iPad's key can't be used: \(reason)"
        default:
            error.localizedDescription
        }
    }

    private func drop() async {
        for terminal in terminals.values {
            terminal.release()
        }
        let old = connection
        connection = nil
        await old?.close()
    }

    /// Ends the connection until the user asks for it again. The sessions keep running.
    func close() {
        work?.cancel()
        state = .off
        sessions = []
        work = Task { await drop() }
    }

    // MARK: Background

    /// Lets go before iOS cuts the connection, so the host knows at once.
    func suspend() async {
        guard state == .connected || state == .connecting || isWaiting else { return }
        work?.cancel()
        state = .suspended
        await drop()
    }

    /// Back on screen: connects again unless the connection survived.
    func resume() async {
        switch state {
        case .suspended:
            connect()
        case .connected:
            if let connection, await !connection.isAlive(), self.connection === connection { connect() }
        case .waiting:
            connect()
        default:
            break
        }
    }

    private var isWaiting: Bool {
        if case .waiting = state { true } else { false }
    }

    // MARK: Sessions

    /// Lists the sessions again. Calls while one is running become a single one after it.
    func refresh() async {
        guard !refreshing else {
            refreshAgain = true
            return
        }
        refreshing = true
        defer { refreshing = false }
        repeat {
            refreshAgain = false
            guard let connection, let listed = try? await connection.sessions() else { return }
            if listed != sessions {
                sessions = listed
                changed(self)
            }
            // Terminals of sessions that are gone, unless one still shows how it ended.
            for (id, terminal) in terminals where !listed.contains(where: { $0.id == id }) && terminal.view.window == nil {
                terminal.release()
                terminals[id] = nil
            }
        } while refreshAgain
    }

    /// The terminal for a session, kept so that coming back to it is instant.
    func terminal(for id: String) -> TerminalController {
        if let open = terminals[id] { return open }
        let made = TerminalController(ref: SessionRef(host: host.id, id: id), settings: settings, host: self)
        terminals[id] = made
        if let connection { made.attach(to: connection) }
        return made
    }

    fileprivate func changed(_ from: Connection?) {
        guard from != nil, from === connection else { return }
        Task { await refresh() }
    }

    fileprivate func closed(_ from: Connection?) {
        // Closed by the app itself, or an older connection.
        guard from != nil, from === connection else { return }
        reconnect()
    }

    /// Carries the connection's calls to the main actor.
    private final class Events: ConnectionListener, @unchecked Sendable {
        private weak var owner: HostConnection?
        @MainActor weak var connection: Connection?

        init(_ owner: HostConnection) { self.owner = owner }

        func onChange() {
            Task { @MainActor in owner?.changed(connection) }
        }

        func onClosed() {
            Task { @MainActor in owner?.closed(connection) }
        }
    }
}
