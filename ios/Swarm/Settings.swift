import LocalAuthentication
import SwiftTerm
import SwiftUI

/// A terminal's colors.
struct Theme: Identifiable, Equatable {
    let name: String
    let isLight: Bool
    let background: UInt32
    let text: UInt32
    /// Black, red, green, yellow, blue, magenta, cyan, white; then the bright ones.
    let ansi: [UInt32]
    var id: String { name }

    static let all = [
        Theme(name: "Night", isLight: false, background: 0x12151D, text: 0xD7DCE8, ansi: [
            0x2A2F3C, 0xE8707A, 0x8CC98A, 0xE2C07A, 0x7AA5F2, 0xC08BE0, 0x6CC5C9, 0xC5CBD9,
            0x5A6275, 0xF58D95, 0xA6DDA3, 0xF2D596, 0x9BBDFF, 0xD6A9F2, 0x8ADEE1, 0xF2F5FB]),
        Theme(name: "Black", isLight: false, background: 0x000000, text: 0xE6E6E6, ansi: [
            0x1C1C1C, 0xFF6B6B, 0x7BD88F, 0xF5CF6C, 0x6FA8FF, 0xD292F0, 0x63D4D9, 0xD0D0D0,
            0x6A6A6A, 0xFF9191, 0x9FEAAE, 0xFFE08F, 0x98C1FF, 0xE4B5FA, 0x8DE9ED, 0xFFFFFF]),
        Theme(name: "Dusk", isLight: false, background: 0x2B2530, text: 0xE9DFE6, ansi: [
            0x3D3543, 0xF07C82, 0xA5C98A, 0xE9BE7F, 0x8FA9E8, 0xD494CF, 0x86C5BD, 0xD6CAD2,
            0x73687A, 0xFF9DA1, 0xC0DFA6, 0xFBD59E, 0xAEC3FA, 0xE9B3E4, 0xA5DDD6, 0xFBF4F8]),
        Theme(name: "Day", isLight: true, background: 0xFFFFFF, text: 0x23272F, ansi: [
            0x23272F, 0xC0303B, 0x2E7D36, 0x8F6200, 0x2459C2, 0x8A3BAF, 0x0F7480, 0x6B7280,
            0x4B5260, 0xD6404B, 0x38923F, 0xA67300, 0x3469D8, 0x9D4CC3, 0x16828F, 0x858C99]),
        Theme(name: "Paper", isLight: true, background: 0xF7F2E7, text: 0x38332A, ansi: [
            0x38332A, 0xB23A36, 0x4E7A2C, 0x8C6100, 0x2F5FA8, 0x8B4590, 0x23737A, 0x756E60,
            0x5C5547, 0xC84B46, 0x5C8C36, 0xA07208, 0x3E70BD, 0x9D55A2, 0x2D848C, 0x8C8575]),
    ]

    var uiBackground: UIColor { UIColor(hex: background) }
    var uiText: UIColor { UIColor(hex: text) }

    func apply(to view: TerminalView) {
        view.installColors(ansi.map { SwiftTerm.Color(red8: UInt16($0 >> 16 & 255), green8: UInt16($0 >> 8 & 255), blue8: UInt16($0 & 255)) })
        // Not `backgroundColor`: UIKit then draws the view as opaque, and cells without a color black.
        view.nativeBackgroundColor = uiBackground
        view.nativeForegroundColor = uiText
        view.caretColor = UIColor(hex: ansi[4])
        view.selectedTextBackgroundColor = UIColor(hex: ansi[4]).withAlphaComponent(0.35)
        view.selectedTextForegroundColor = uiText
        view.keyboardAppearance = isLight ? .light : .dark
    }
}

extension UIColor {
    convenience init(hex: UInt32) {
        self.init(red: CGFloat(hex >> 16 & 255) / 255, green: CGFloat(hex >> 8 & 255) / 255, blue: CGFloat(hex & 255) / 255, alpha: 1)
    }
}

@MainActor @Observable
final class Settings {
    static let normalSize = 14.0
    private let store: UserDefaults

    var fontSize: Double {
        didSet {
            let fits = min(max(fontSize.rounded(), 8), 32)
            if fits != fontSize { fontSize = fits } else { store.set(fits, forKey: "fontSize") }
        }
    }
    var theme: Theme { didSet { store.set(theme.name, forKey: "theme") } }
    var useLock: Bool { didSet { store.set(useLock, forKey: "lock") } }
    /// Notifications when an agent waits, and when one is done or has failed.
    var notifies: Bool { didSet { store.set(notifies, forKey: "notifies") } }
    var notifiesDone: Bool { didSet { store.set(notifiesDone, forKey: "notifiesDone") } }
    var showsActivity: Bool { didSet { store.set(showsActivity, forKey: "showsActivity") } }

    init(store: UserDefaults = .standard) {
        self.store = store
        let size = store.double(forKey: "fontSize")
        fontSize = size == 0 ? Self.normalSize : size
        theme = Theme.all.first { $0.name == store.string(forKey: "theme") } ?? Theme.all[0]
        useLock = store.bool(forKey: "lock")
        notifies = store.bool(forKey: "notifies")
        notifiesDone = store.bool(forKey: "notifiesDone")
        showsActivity = store.bool(forKey: "showsActivity")
    }
}

/// Asks for Face ID, Touch ID or the passcode when the app opens, if the user chose that.
@MainActor @Observable
final class Lock {
    private(set) var locked: Bool
    private(set) var refused: String?
    private let settings: Settings
    private var asking = false

    init(settings: Settings) {
        self.settings = settings
        locked = settings.useLock
    }

    /// Whether this device has a passcode to ask for.
    static var isPossible: Bool { LAContext().canEvaluatePolicy(.deviceOwnerAuthentication, error: nil) }

    func left() {
        if settings.useLock { locked = true }
    }

    func unlock() async {
        guard locked, !asking else { return }
        asking = true
        defer { asking = false }
        do {
            if try await LAContext().evaluatePolicy(.deviceOwnerAuthentication, localizedReason: "Open your sessions") {
                locked = false
                refused = nil
            }
        } catch {
            // Without a passcode there's nothing to ask for; hosts must stay reachable.
            if (error as? LAError)?.code == .passcodeNotSet {
                settings.useLock = false
                locked = false
            } else {
                refused = (error as? LAError)?.code == .userCancel ? nil : error.localizedDescription
            }
        }
    }
}
