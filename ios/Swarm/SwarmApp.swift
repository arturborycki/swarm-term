import SwiftUI

@main
struct SwarmApp: App {
    @State private var model = AppModel()
    @Environment(\.scenePhase) private var phase

    var body: some Scene {
        WindowGroup {
            MainView()
                .environment(model)
                .preferredColorScheme(.dark)
        }
        .onChange(of: phase) { _, now in
            switch now {
            case .background: model.enteredBackground()
            case .active: model.becameActive()
            default: break
            }
        }
    }
}

/// The app's state: the device key, the hosts, and the host that's open.
@MainActor @Observable
final class AppModel {
    let store = HostStore()
    private(set) var key: DeviceKey?
    private(set) var keyError: String?
    private(set) var open: HostConnection?

    /// How long a connection is kept after the app leaves the screen, for quick switches. iOS
    /// gives about 30 seconds.
    private static let grace = Duration.seconds(15)
    private var leaving: Task<Void, Never>?

    init() {
        do {
            key = try DeviceKey.load()
        } catch {
            keyError = error.localizedDescription
        }
    }

    func select(_ host: Host?) {
        if let host, open?.host == host { return }
        open?.close()
        open = nil
        guard let host, let key else { return }
        open = HostConnection(host: host, key: key) { [store] in store.save($0) }
    }

    func enteredBackground() {
        guard let open, leaving == nil else { return }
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
            if UIApplication.shared.applicationState == .background { await open.suspend() }
            leaving = nil
            end()
        }
    }

    func becameActive() {
        leaving?.cancel()
        guard let open else { return }
        Task { await open.resume() }
    }
}
