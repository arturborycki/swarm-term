import SwiftUI

@main
struct SwarmApp: App {
    @UIApplicationDelegateAdaptor private var delegate: AppDelegate
    @Environment(\.scenePhase) private var phase

    var body: some Scene {
        WindowGroup(for: WindowID.self) { $id in
            WindowRoot(id: id)
        } defaultValue: { WindowID() }
        .commands { AppCommands() }
        .backgroundTask(.appRefresh(Notifier.task)) { await Notifier.check() }
        // All windows together.
        .onChange(of: phase) { _, now in
            switch now {
            case .background: AppModel.shared.enteredBackground()
            case .active: AppModel.shared.becameActive()
            default: break
            }
        }
    }
}

/// One window, with its own panes and place.
private struct WindowRoot: View {
    let id: WindowID
    @State private var model: WindowModel?
    @Environment(\.scenePhase) private var phase

    var body: some View {
        Group {
            if let model {
                // One made for a session starts with that alone.
                MainView(columns: id.session == nil ? .automatic : .detailOnly)
                    .environment(model)
                    .environment(model.settings)
                    .environment(model.workspace)
                    .focusedSceneValue(model)
                    .preferredColorScheme(model.settings.theme.isLight ? .light : .dark)
                    .background(SceneFinder { scene in
                        model.scene = scene
                        scene.title = model.title
                        cover()
                    })
                    .onChange(of: model.lock.locked) { _, _ in cover() }
                    // For iPadOS's list of windows.
                    .onChange(of: model.title, initial: true) { _, title in model.scene?.title = title }
                    .onChange(of: phase) { _, _ in cover() }
            } else {
                Color.clear
            }
        }
        .onAppear { if model == nil { model = AppModel.shared.window(id) } }
        .onOpenURL { url in
            if let route = Route(url) { AppModel.shared.notifier.go(to: route) }
        }
    }

    private func cover() { model?.cover.update(hidden: phase != .active, in: model?.scene) }
}

/// Tells which of the app's scenes a view is in.
private struct SceneFinder: UIViewRepresentable {
    let found: (UIWindowScene) -> Void

    final class Finder: UIView {
        var found: (UIWindowScene) -> Void = { _ in }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            if let scene = window?.windowScene { DispatchQueue.main.async { self.found(scene) } }
        }
    }

    func makeUIView(context: Context) -> Finder {
        let view = Finder()
        view.found = found
        view.isUserInteractionEnabled = false
        return view
    }

    func updateUIView(_ view: Finder, context: Context) { view.found = found }
}

/// Hides sessions in the app switcher, and until the user unlocks the app if they chose that. A
/// window of its own: above sheets too, and with the keyboard taken from the sessions below.
@MainActor
final class CoverWindow {
    private let lock: Lock
    private var window: UIWindow?

    init(lock: Lock) { self.lock = lock }

    func update(hidden: Bool, in scene: UIWindowScene?) {
        guard lock.locked || hidden else {
            guard let window else { return }
            self.window = nil
            window.isHidden = true
            window.windowScene?.windows.first { $0 !== window }?.makeKey()
            return
        }
        guard let scene else { return }
        let cover = window ?? UIWindow(windowScene: scene)
        if window == nil {
            cover.windowLevel = .alert + 1
            cover.rootViewController = UIHostingController(rootView: Cover(lock: lock))
            window = cover
        }
        if lock.locked {
            for other in scene.windows where other !== cover { other.endEditing(true) }
            cover.makeKeyAndVisible()
        } else {
            cover.isHidden = false
        }
    }
}

private struct Cover: View {
    let lock: Lock

    var body: some View {
        ZStack {
            Rectangle().fill(.background).ignoresSafeArea()
            if lock.locked {
                ContentUnavailableView {
                    Label("Swarm is locked", systemImage: "lock.fill")
                } description: {
                    if let why = lock.refused { Text(why) }
                } actions: {
                    Button("Unlock") { Task { await lock.unlock() } }.buttonStyle(.borderedProminent)
                }
            } else {
                Image(systemName: "terminal").font(.largeTitle).foregroundStyle(.secondary).accessibilityHidden(true)
            }
        }
    }
}

/// The shortcuts of a hardware keyboard. All use Cmd, which terminals don't; holding it lists them.
struct AppCommands: Commands {
    @FocusedValue(WindowModel.self) private var focused
    @Environment(\.openWindow) private var openWindow

    var body: some Commands {
        let model = focused ?? AppModel.shared.windows.first
        let space = model?.workspace
        let open = model?.place.session != nil
        CommandGroup(replacing: .newItem) {
            Button("New Session") { model?.newSession() }.keyboardShortcut("n")
            Button("New Agent…") { model?.sheet = .newAgent(nil) }.keyboardShortcut("n", modifiers: [.command, .shift])
            Button("New Window") { openWindow(value: WindowID()) }.keyboardShortcut("n", modifiers: [.command, .option])
        }
        CommandMenu("Go") {
            Button("Go to Anything…") { model?.sheet = .search }.keyboardShortcut("p")
            Button("Find in All Sessions…") { model?.sheet = .search }.keyboardShortcut("f", modifiers: [.command, .shift])
            Button("Agents") { model?.place = .agents }.keyboardShortcut("a", modifiers: [.command, .shift])
            Button("Layouts and Actions…") { model?.sheet = .start(model?.place.session) }.keyboardShortcut("r", modifiers: [.command, .shift])
            Divider()
            ForEach(Array((model?.allSessions ?? []).prefix(9).enumerated()), id: \.element.ref) { i, item in
                Button(item.session.name) { model?.open(item.ref) }.keyboardShortcut(KeyEquivalent(Character("\(i + 1)")))
            }
        }
        CommandMenu("Session") {
            Group {
                Button("Find…") { model?.focusedTerminal?.finding = true }.keyboardShortcut("f")
                Button("Open or Copy by Key") { model?.focusedTerminal?.showHints() }.keyboardShortcut("h", modifiers: [.command, .shift])
                Button("Write a Message…") { model?.focusedTerminal?.composing.toggle() }.keyboardShortcut("e")
                Button("Changes") { space?.toggleChanges() }.keyboardShortcut("g", modifiers: [.command, .shift])
                Divider()
                Button("Split Right…") { model?.sheet = .split(.right) }.keyboardShortcut("d")
                Button("Split Down…") { model?.sheet = .split(.down) }.keyboardShortcut("d", modifiers: [.command, .shift])
                Button("Next Pane") { space?.step(1) }.keyboardShortcut("]")
                Button("Previous Pane") { space?.step(-1) }.keyboardShortcut("[")
                Button("Close Pane") { model?.closePane() }.keyboardShortcut("w", modifiers: [.command, .shift])
                Divider()
                Button("Previous Prompt") { model?.focusedTerminal?.jump(up: true) }.keyboardShortcut(.upArrow)
                Button("Next Prompt") { model?.focusedTerminal?.jump(up: false) }.keyboardShortcut(.downArrow)
                Button("Copy Last Output") { model?.focusedTerminal?.copyLastOutput() }.keyboardShortcut("c", modifiers: [.command, .shift])
            }
            .disabled(!open)
        }
        CommandGroup(after: .toolbar) {
            Button("Bigger Text") { AppModel.shared.settings.fontSize += 1 }.keyboardShortcut("+")
            Button("Smaller Text") { AppModel.shared.settings.fontSize -= 1 }.keyboardShortcut("-")
            Button("Normal Text Size") { AppModel.shared.settings.fontSize = Settings.normalSize }.keyboardShortcut("0")
        }
    }
}
