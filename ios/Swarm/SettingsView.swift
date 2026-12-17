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
