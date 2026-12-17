import SwiftUI

@main
struct SwarmApp: App {
    @State private var model = AppModel()
    @Environment(\.scenePhase) private var phase

    var body: some Scene {
        WindowGroup {
            MainView()
                .environment(model)
                .environment(model.settings)
                .environment(model.workspace)
                .preferredColorScheme(model.settings.theme.isLight ? .light : .dark)
                .onAppear { model.cover.update(hidden: phase != .active) }
                .onChange(of: model.lock.locked) { _, _ in model.cover.update(hidden: phase != .active) }
        }
        .commands { AppCommands(model: model) }
        .onChange(of: phase) { _, now in
            model.cover.update(hidden: now != .active)
            switch now {
            case .background: model.enteredBackground()
            case .active: model.becameActive()
            default: break
            }
        }
    }
}

/// Hides sessions in the app switcher, and until the user unlocks the app if they chose that. A
/// window of its own: above sheets too, and with the keyboard taken from the sessions below.
@MainActor
final class CoverWindow {
    private let lock: Lock
    private var window: UIWindow?

    init(lock: Lock) { self.lock = lock }

    func update(hidden: Bool) {
        guard lock.locked || hidden else {
            guard let window else { return }
            self.window = nil
            window.isHidden = true
            window.windowScene?.windows.first { $0 !== window }?.makeKey()
            return
        }
        guard let scene = UIApplication.shared.connectedScenes.compactMap({ $0 as? UIWindowScene }).first else { return }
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
    let model: AppModel

    var body: some Commands {
        let space = model.workspace
        let open = model.place.session != nil
        CommandGroup(replacing: .newItem) {
            Button("New Session") { model.newSession() }.keyboardShortcut("n")
            Button("New Agent…") { model.sheet = .newAgent(nil) }.keyboardShortcut("n", modifiers: [.command, .shift])
        }
        CommandMenu("Go") {
            Button("Go to Anything…") { model.sheet = .search }.keyboardShortcut("p")
            Button("Find in All Sessions…") { model.sheet = .search }.keyboardShortcut("f", modifiers: [.command, .shift])
            Button("Agents") { model.place = .agents }.keyboardShortcut("a", modifiers: [.command, .shift])
            Divider()
            ForEach(Array(model.allSessions.prefix(9).enumerated()), id: \.element.ref) { i, item in
                Button(item.session.name) { model.open(item.ref) }.keyboardShortcut(KeyEquivalent(Character("\(i + 1)")))
            }
        }
        CommandMenu("Session") {
            Group {
                Button("Find…") { model.focusedTerminal?.finding = true }.keyboardShortcut("f")
                Button("Write a Message…") { model.focusedTerminal?.composing.toggle() }.keyboardShortcut("e")
                Button("Changes") { space.toggleChanges() }.keyboardShortcut("g", modifiers: [.command, .shift])
                Divider()
                Button("Split Right…") { model.sheet = .split(.right) }.keyboardShortcut("d")
                Button("Split Down…") { model.sheet = .split(.down) }.keyboardShortcut("d", modifiers: [.command, .shift])
                Button("Next Pane") { space.step(1) }.keyboardShortcut("]")
                Button("Previous Pane") { space.step(-1) }.keyboardShortcut("[")
                Button("Close Pane") { model.closePane() }.keyboardShortcut("w")
                Divider()
                Button("Previous Prompt") { model.focusedTerminal?.jump(up: true) }.keyboardShortcut(.upArrow)
                Button("Next Prompt") { model.focusedTerminal?.jump(up: false) }.keyboardShortcut(.downArrow)
                Button("Copy Last Output") { model.focusedTerminal?.copyLastOutput() }.keyboardShortcut("c", modifiers: [.command, .shift])
            }
            .disabled(!open)
        }
        CommandGroup(after: .toolbar) {
            Button("Bigger Text") { model.settings.fontSize += 1 }.keyboardShortcut("+")
            Button("Smaller Text") { model.settings.fontSize -= 1 }.keyboardShortcut("-")
            Button("Normal Text Size") { model.settings.fontSize = Settings.normalSize }.keyboardShortcut("0")
        }
    }
}
