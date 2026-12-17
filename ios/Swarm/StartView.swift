import SwiftUI

/// What the hosts have ready to start: their layouts, and the actions of `init.lua`.
struct StartView: View {
    /// The session actions work on.
    let ref: SessionRef?
    @Environment(WindowModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var ready: [Host.ID: Ready] = [:]
    @State private var text = ""

    private var hosts: [HostConnection] { model.hosts.filter { $0.state == .connected && (ref == nil || $0.id == ref?.host) } }

    var body: some View {
        NavigationStack {
            List {
                ForEach(hosts) { host in
                    let found = ready[host.id]
                    let layouts = (found?.layouts ?? []).filter { matches($0) }
                    let actions = (found?.actions ?? []).filter { matches(([$0.title, $0.name, $0.category] + $0.keywords).joined(separator: " ")) }
                    Section {
                        ForEach(layouts, id: \.self) { name in
                            Button { go { Task { await model.startLayout(name, on: host) } } } label: {
                                row(name, "rectangle.3.group", "Layout")
                            }
                        }
                        ForEach(actions, id: \.name) { a in
                            Button { go { model.sheet = .action(a, host.id, ref) } } label: { row(a.title, "bolt", a.about) }
                        }
                        if found == nil { ProgressView() } else if layouts.isEmpty, actions.isEmpty {
                            Text(text.isEmpty ? "No layouts or actions" : "Nothing").foregroundStyle(.secondary)
                        }
                    } header: { Text(host.host.title) } footer: {
                        if let problem = found?.problem { Text(problem) }
                    }
                }
            }
            // Not `.primary` on the labels: in a button that's a shade of its tint.
            .foregroundStyle(Color.primary)
            .searchable(text: $text, placement: .navigationBarDrawer(displayMode: .always))
            .navigationTitle("Layouts and Actions")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { Button("Cancel") { dismiss() } }
        }
        .task {
            for host in hosts { ready[host.id] = await Ready.load(from: host, for: ref) }
        }
    }

    private func matches(_ name: String) -> Bool { text.split(separator: " ").allSatisfy { name.localizedCaseInsensitiveContains($0) } }

    private func row(_ title: String, _ symbol: String, _ about: String?) -> some View {
        Label {
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                if let about { Text(about).font(.caption).foregroundStyle(.secondary).lineLimit(2) }
            }
        } icon: { Image(systemName: symbol) }
    }

    /// An action opens a sheet, which waits for this one to go.
    private func go(_ run: @escaping () -> Void) {
        dismiss()
        Task {
            try? await Task.sleep(for: .milliseconds(450))
            run()
        }
    }
}

/// What one host has ready.
struct Ready {
    var layouts: [String] = []
    var actions: [HostAction] = []
    var problem: String?

    @MainActor static func load(from host: HostConnection, for ref: SessionRef?) async -> Ready {
        var ready = Ready()
        do { ready.layouts = try await host.call { try await $0.layouts() } } catch { ready.problem = explain(error) }
        do { ready.actions = try await host.call { try await $0.actions(id: ref?.host == host.id ? ref?.id : nil) } } catch {
            let why = explain(error)
            ready.problem = why.contains("without Lua") ? "Actions need a swarmctl with Lua, as on a Mac." : why
        }
        return ready
    }
}

/// Asks for what an action takes, then shows it at work. It runs in a session of its own on the
/// host, so it can ask things, and it goes on when this is closed.
struct ActionView: View {
    let action: HostAction
    let host: Host.ID
    let ref: SessionRef?
    @Environment(WindowModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var typed: [String: String] = [:]
    @State private var json = ""
    @State private var running: SessionRef?
    @State private var starting = false
    @State private var problem: String?

    private var asks: Bool { !action.inputs.isEmpty || action.takesJson }
    private var session: Session? { running.flatMap(model.session) }

    var body: some View {
        NavigationStack {
            Group {
                if let running, let connection = model.host(host) {
                    TerminalScreen(connection: connection, ref: running, focused: true)
                } else if asks || problem != nil {
                    form
                } else {
                    ProgressView()
                }
            }
            .navigationTitle(action.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(running == nil ? "Cancel" : "Done") { close() } }
                ToolbarItem(placement: .confirmationAction) {
                    if let running {
                        if session?.running == true {
                            Button("Open") {
                                dismiss()
                                model.open(running)
                            }
                        }
                    } else if starting { ProgressView() } else { Button("Run") { run() } }
                }
            }
        }
        .interactiveDismissDisabled()
        .onAppear { if !asks { run() } }
    }

    private var form: some View {
        Form {
            if let about = action.about { Text(about).foregroundStyle(.secondary) }
            // Those it needs come first.
            ForEach(action.inputs.filter { !$0.optional } + action.inputs.filter(\.optional), id: \.name) { input in
                let value = Binding(get: { typed[input.name] ?? "" }, set: { typed[input.name] = $0 })
                if input.kind == "boolean" {
                    Picker(input.name, selection: value) {
                        Text("Yes").tag("true")
                        Text("No").tag("false")
                        if input.optional { Text("Not set").tag("") }
                    }
                    .onAppear { if !input.optional, value.wrappedValue.isEmpty { value.wrappedValue = "false" } }
                } else {
                    let number = ["number", "integer"].contains(input.kind), json = ["object", "array"].contains(input.kind)
                    LabeledContent(input.name) {
                        TextField(input.name, text: value, prompt: Text([input.optional ? "Optional" : nil, number ? "number" : json ? "JSON" : nil].compactMap { $0 }.joined(separator: ", ")),
                                  axis: number ? .horizontal : .vertical)
                            .multilineTextAlignment(.trailing)
                            .keyboardType(number ? .numbersAndPunctuation : .default)
                            .textInputAutocapitalization(.never).autocorrectionDisabled()
                    }
                }
            }
            if action.takesJson {
                Section("Arguments") {
                    TextField("{\"name\": \"value\"}", text: $json, axis: .vertical).lineLimit(3...10).font(.body.monospaced())
                        .textInputAutocapitalization(.never).autocorrectionDisabled()
                }
            }
            if let problem { Text(problem).foregroundStyle(.red) }
        }
    }

    private func run() {
        guard let connection = model.host(host), !starting else { return }
        starting = true
        problem = nil
        Task {
            do {
                let id = try await connection.call {
                    try await $0.runAction(action: action, id: ref?.id, typed: typed.mapValues(\.asTyped), more: json.asTyped, cols: 90, rows: 30)
                }
                await connection.refresh()
                running = SessionRef(host: host, id: id)
            } catch {
                problem = explain(error)
            }
            starting = false
        }
    }

    /// One that has ended was read here; one that still runs stays in the list.
    private func close() {
        dismiss()
        guard let running, let connection = model.host(host), session?.running != true else { return }
        model.run("Not removed", on: connection) { try await $0.remove(id: running.id) }
    }
}

/// A file made to be handed to another app.
enum SharedFile {
    private static let folder = URL.temporaryDirectory.appending(path: "shared")

    static func write(_ data: Data, name: String, ending: String) throws -> URL {
        // Only the last one is kept.
        clear()
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let plain = name.map { $0.isLetter || $0.isNumber || " -_.".contains($0) ? $0 : "-" }.prefix(60)
        let safe = String(plain).trimmingCharacters(in: CharacterSet(charactersIn: ". "))
        let file = folder.appending(path: "\(safe.isEmpty ? "session" : safe).\(ending)")
        try data.write(to: file, options: [.atomic, .completeFileProtection])
        return file
    }

    static func clear() { try? FileManager.default.removeItem(at: folder) }
}

struct ShareView: UIViewControllerRepresentable {
    let file: URL
    @Environment(\.dismiss) private var dismiss

    func makeUIViewController(context: Context) -> UIActivityViewController {
        let view = UIActivityViewController(activityItems: [file], applicationActivities: nil)
        view.completionWithItemsHandler = { _, _, _, _ in
            SharedFile.clear()
            dismiss()
        }
        return view
    }

    func updateUIViewController(_ view: UIActivityViewController, context: Context) {}
}
