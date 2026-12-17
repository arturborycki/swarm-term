import GameController
import SwiftUI

/// The letters over what can be chosen on screen. Typing them, or a tap, chooses it.
struct HintLayer: View {
    let terminal: TerminalController
    let hints: [Hint]
    @State private var typed = ""
    /// Fingers have no Shift.
    @State private var copying = false

    var body: some View {
        let cell = terminal.cell
        ZStack(alignment: .topLeading) {
            Color.black.opacity(0.35).contentShape(.rect).onTapGesture { terminal.hideHints() }.accessibilityHidden(true)
            ForEach(hints, id: \.label) { hint in
                if hint.label.hasPrefix(typed) {
                    Button { terminal.choose(hint, copy: copying) } label: {
                        Text(hint.label).font(.system(size: max(10, cell.height * 0.72), weight: .bold, design: .monospaced))
                            .foregroundStyle(.black)
                            .padding(.horizontal, 4)
                            .background(hint.kind == .link ? .yellow : .cyan, in: .rect(cornerRadius: 4))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(hint.text)
                    .offset(x: Double(hint.column) * cell.width, y: Double(hint.row) * cell.height)
                }
            }
            HStack(spacing: 12) {
                if hints.isEmpty { Text("No links, paths or commits here") } else {
                    Toggle("Copy Links", isOn: $copying).toggleStyle(.button)
                }
                Button("Done", systemImage: "xmark") { terminal.hideHints() }.labelStyle(.iconOnly)
            }
            // Small: a pane can be, too.
            .font(.caption).controlSize(.small).padding(6).background(.regularMaterial, in: .capsule).padding(6)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomTrailing)
        }
        .background { if GCKeyboard.coalesced != nil { KeyCatcher(pressed: pressed) } }
        .clipped()
        // The keyboard on the screen types into the session, not here.
        .onAppear { if GCKeyboard.coalesced == nil { _ = terminal.view.resignFirstResponder() } }
        .task {
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(400))
                if !Task.isCancelled { terminal.showHints() }
            }
        }
    }

    /// `nil`: Escape.
    private func pressed(_ key: String?, shift: Bool) {
        guard let key else { return terminal.hideHints() }
        typed += key.lowercased()
        let left = hints.filter { $0.label.hasPrefix(typed) }
        if let chosen = left.first, chosen.label == typed { terminal.choose(chosen, copy: shift || copying) }
        if left.isEmpty { typed = "" }
    }
}

/// Takes the keys of a hardware keyboard, and no keyboard on the screen.
private struct KeyCatcher: UIViewRepresentable {
    let pressed: (String?, Bool) -> Void

    final class Catcher: UIView {
        var pressed: (String?, Bool) -> Void = { _, _ in }
        override var canBecomeFirstResponder: Bool { true }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            if window != nil { DispatchQueue.main.async { self.becomeFirstResponder() } }
        }

        override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
            for key in presses.compactMap(\.key) {
                if key.keyCode == .keyboardEscape { return pressed(nil, false) }
                let text = key.charactersIgnoringModifiers
                guard key.modifierFlags.isDisjoint(with: [.command, .control, .alternate]), text.count == 1, text.first?.isLetter == true else { continue }
                return pressed(text, key.modifierFlags.contains(.shift))
            }
            super.pressesBegan(presses, with: event)
        }
    }

    func makeUIView(context: Context) -> Catcher { Catcher() }
    func updateUIView(_ view: Catcher, context: Context) { view.pressed = pressed }
}
