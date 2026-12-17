import SwiftUI

struct SettingsView: View {
    @Environment(WindowModel.self) private var model
    @Environment(Settings.self) private var settings
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        @Bindable var settings = settings
        NavigationStack {
            Form {
                Section("Terminal") {
                    Stepper("Text size: \(Int(settings.fontSize))", value: $settings.fontSize, in: 8...32)
                    ForEach(Theme.all) { theme in
                        Button { settings.theme = theme } label: {
                            HStack {
                                Sample(theme: theme)
                                Text(theme.name)
                                Spacer()
                                if theme == settings.theme { Image(systemName: "checkmark").foregroundStyle(.tint) }
                            }
                        }
                        .foregroundStyle(.primary)
                        .accessibilityAddTraits(theme == settings.theme ? .isSelected : [])
                    }
                }
                NotificationSettings(notifier: model.app.notifier)
                Section {
                    Toggle("Lock when leaving Swarm", isOn: $settings.useLock).disabled(!Lock.isPossible)
                    Button("This iPad’s Key", systemImage: "key") { model.sheet = .key }
                } header: { Text("Security") } footer: {
                    Text((Lock.isPossible ? "A locked app opens with Face ID, Touch ID or the passcode." : "Locking needs a passcode on this iPad.")
                        + " Sessions are always hidden in the app switcher.")
                }
                Section("About") {
                    LabeledContent("Version", value: Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "")
                    NavigationLink("Privacy Policy") { PrivacyPolicy() }
                    NavigationLink("Licenses") { Licenses() }
                }
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { Button("Done") { dismiss() } }
        }
    }

    private struct Sample: View {
        let theme: Theme
        var body: some View {
            HStack(spacing: 2) {
                ForEach(1..<7) { i in Circle().fill(Color(UIColor(hex: theme.ansi[i]))).frame(width: 9, height: 9) }
            }
            .padding(6).background(Color(theme.uiBackground), in: .rect(cornerRadius: 6))
            .overlay { RoundedRectangle(cornerRadius: 6).strokeBorder(.quaternary) }
            .accessibilityHidden(true)
        }
    }
}

private struct NotificationSettings: View {
    let notifier: Notifier
    @Environment(Settings.self) private var settings

    var body: some View {
        @Bindable var settings = settings
        Section {
            Toggle("When an agent waits for you", isOn: .init(get: { settings.notifies }, set: { on in Task { await notifier.turn(on: on) } }))
            if settings.notifies { Toggle("Also when one is done or fails", isOn: $settings.notifiesDone) }
            Toggle("Live Activity on the Lock Screen", isOn: $settings.showsActivity).disabled(!notifier.canShowActivities)
        } header: { Text("Notifications") } footer: {
            VStack(alignment: .leading, spacing: 4) {
                if let problem = notifier.problem { Text(problem).foregroundStyle(.red) }
                Text(notifier.hasRelay
                    ? "Your hosts send them through \(notifier.relayName). It learns which session, by a number, and that it waits: no names and no output."
                    : "Swarm looks for waiting agents now and then while it’s closed, when iPadOS lets it and this iPad is unlocked. That can take a while.")
            }
        }
        .onChange(of: settings.notifiesDone) { _, _ in notifier.settingsChanged() }
        .onChange(of: settings.showsActivity) { _, _ in notifier.settingsChanged() }
        .onChange(of: settings.useLock) { _, _ in notifier.settingsChanged() }
    }
}

/// The text of ios/Privacy.txt, which is also on the website: parts are two empty lines apart and
/// begin with their title.
private struct PrivacyPolicy: View {
    private let parts: [(title: String, text: AttributedString)] = {
        let file = Bundle.main.url(forResource: "Privacy", withExtension: "txt").flatMap { try? String(contentsOf: $0, encoding: .utf8) }
        return (file ?? "Privacy\n\nhttps://swarm-term.com/privacy/ipad/").components(separatedBy: "\n\n\n").map { part in
            let lines = part.trimmingCharacters(in: .newlines).split(separator: "\n", maxSplits: 1)
            let text = lines.count > 1 ? lines[1].trimmingCharacters(in: .newlines).replacingOccurrences(of: "  - ", with: "• ") : ""
            return (lines.first.map(String.init) ?? "", linked(text))
        }
    }()

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                ForEach(parts, id: \.title) { part in
                    Text(part.title).font(.headline).padding(.top, 10).accessibilityAddTraits(.isHeader)
                    Text(part.text).font(.subheadline).foregroundStyle(.secondary).textSelection(.enabled)
                }
            }
            .padding()
            .frame(maxWidth: 700, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .navigationTitle("Privacy Policy")
    }

    /// Addresses in it can be opened.
    private static func linked(_ text: String) -> AttributedString {
        var out = AttributedString(text)
        let found = (try? NSDataDetector(types: NSTextCheckingResult.CheckingType.link.rawValue))?.matches(in: text, range: NSRange(text.startIndex..., in: text))
        for match in found ?? [] {
            if let range = Range(match.range, in: text), let at = Range(range, in: out), let url = match.url { out[at].link = url }
        }
        return out
    }
}

/// The notices of the software in the app. ios/scripts/licenses.py writes the file.
private struct Licenses: View {
    @State private var parts: [String] = []

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 16) {
                ForEach(Array(parts.enumerated()), id: \.offset) { Text($0.element).font(.caption.monospaced()) }
            }
            .padding()
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .navigationTitle("Licenses")
        .task {
            let text = Bundle.main.url(forResource: "Licenses", withExtension: "txt").flatMap { try? String(contentsOf: $0, encoding: .utf8) }
            parts = (text ?? "The notices are missing from this build.").components(separatedBy: "\n\u{0C}\n")
        }
    }
}
