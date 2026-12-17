import SwiftUI

struct MainView: View {
    @Environment(AppModel.self) private var model
    @State private var host: Host.ID?
    @State private var session: String?
    @State private var editing: Host?
    @State private var showKey = false
    @State private var columns = NavigationSplitViewVisibility.doubleColumn

    var body: some View {
        NavigationSplitView(columnVisibility: $columns) {
            HostList(selection: $host, editing: $editing, showKey: $showKey)
        } content: {
            if let open = model.open {
                SessionList(connection: open, selection: $session)
            } else {
                // The host list starts hidden (portrait has no room for it), so this says where to begin.
                ContentUnavailableView {
                    Label("No host open", systemImage: "server.rack")
                } actions: {
                    if !model.store.hosts.isEmpty { Button("Show Hosts") { columns = .all } }
                    Button("Add Host") { editing = Host() }
                }
            }
        } detail: {
            if let open = model.open, let session {
                TerminalScreen(connection: open, id: session)
                    .id(session)
            } else {
                ContentUnavailableView("No session open", systemImage: "terminal")
            }
        }
        .onChange(of: host) { _, id in
            session = nil
            model.select(model.store.hosts.first { $0.id == id })
            // In portrait the host list covers the sessions, and the question about a new host's key.
            if id != nil { columns = .doubleColumn }
        }
        .onChange(of: session) { _, id in
            if id != nil { columns = .detailOnly }
        }
        .sheet(item: $editing) { HostEditor(host: $0, saved: { saved in
            if saved.id == host { model.select(saved) }
        }) }
        .sheet(isPresented: $showKey) { KeyView() }
    }
}

struct HostList: View {
    @Environment(AppModel.self) private var model
    @Binding var selection: Host.ID?
    @Binding var editing: Host?
    @Binding var showKey: Bool

    var body: some View {
        List(selection: $selection) {
            ForEach(model.store.hosts) { host in
                VStack(alignment: .leading) {
                    Text(host.title)
                    Text(host.detail).font(.caption).foregroundStyle(.secondary)
                }
                .contextMenu { Button("Edit", systemImage: "pencil") { editing = host } }
                .swipeActions {
                    Button("Delete", role: .destructive) {
                        if selection == host.id { selection = nil }
                        model.store.remove(host)
                    }
                    Button("Edit") { editing = host }
                }
            }
        }
        .navigationTitle("Hosts")
        .toolbar {
            Button("Add Host", systemImage: "plus") { editing = Host() }
            Button("This iPad’s Key", systemImage: "key") { showKey = true }
        }
    }
}

struct HostEditor: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State var host: Host
    @State private var port = ""
    let saved: (Host) -> Void

    private var valid: Bool {
        !host.address.isEmpty && !host.user.isEmpty && UInt16(port) ?? 0 > 0
            && !(host.address + host.user).contains { $0.isWhitespace }
    }

    var body: some View {
        NavigationStack {
            Form {
                LabeledContent("Name") { TextField("Optional", text: $host.name) }
                Group {
                    LabeledContent("Address") { TextField("Name or IP address", text: $host.address).keyboardType(.URL) }
                    // Not the number pad: on iPad it's a popover that covers Cancel and takes the next tap.
                    LabeledContent("Port") { TextField("22", text: $port).keyboardType(.numbersAndPunctuation) }
                    LabeledContent("User") { TextField("Login on the host", text: $host.user) }
                }
                .multilineTextAlignment(.leading)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                if host.trustedKey != nil {
                    Section {
                        Button("Forget Host Key", role: .destructive) { host.trustedKey = nil }
                    } footer: {
                        Text("The next connection shows the host’s key again. Do this only if you know why it changed.")
                    }
                }
            }
            .navigationTitle("Host")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") {
                        let moved = model.store.hosts.first { $0.id == host.id }.map { ($0.address, $0.port) != (host.address, UInt16(port) ?? 22) }
                        host.port = UInt16(port) ?? 22
                        // A key belongs to an address.
                        if moved == true { host.trustedKey = nil }
                        model.store.save(host)
                        saved(host)
                        dismiss()
                    }
                    .disabled(!valid)
                }
            }
        }
        .onAppear { port = String(host.port) }
    }
}

extension String {
    /// For showing keys: text layout breaks long words with hyphens that look like part of them.
    /// Zero-width spaces let it break anywhere instead, so this isn't for copying.
    var unhyphenated: String { map { String($0) }.joined(separator: "\u{200B}") }
}

/// The public key, to put on a host.
struct KeyView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                if let key = model.key, let line = try? authorizedKey(x963: key.x963, comment: DeviceKey.comment) {
                    Section {
                        Text(line.unhyphenated).font(.footnote.monospaced()).accessibilityLabel(line)
                        Button("Copy", systemImage: "doc.on.doc") { UIPasteboard.general.string = line }
                        ShareLink(item: line)
                    } header: {
                        Text("Add this line to ~/.ssh/authorized_keys on each host")
                    } footer: {
                        Text(key.inSecureEnclave
                            ? "The private key was made in this iPad’s Secure Enclave and can’t leave it."
                            : "No Secure Enclave here: the private key is in this device’s Keychain.")
                    }
                } else {
                    Text(model.keyError ?? "No key")
                }
            }
            .navigationTitle("This iPad’s Key")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { Button("Done") { dismiss() } }
        }
    }
}

struct SessionList: View {
    let connection: HostConnection
    @Binding var selection: String?

    var body: some View {
        List(selection: $selection) {
            let waiting = connection.sessions.filter(\.waits)
            if !waiting.isEmpty {
                Section("Waiting for you") { rows(waiting) }
            }
            Section(waiting.isEmpty ? "" : "Sessions") { rows(connection.sessions.filter { !$0.waits }) }
        }
        .overlay { ConnectionStatus(connection: connection) }
        .navigationTitle(connection.host.title)
        .toolbar {
            Button("New Session", systemImage: "plus") {
                Task { if let id = await connection.newSession() { selection = id } }
            }
            .disabled(connection.state != .connected)
        }
        .refreshable { await connection.refresh() }
    }

    private func rows(_ sessions: [Session]) -> some View {
        ForEach(sessions, id: \.id) { SessionRow(session: $0).tag($0.id) }
    }
}

extension Session {
    var waits: Bool { program?.state == .blocked }
}

struct SessionRow: View {
    let session: Session

    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            // A shape and a color, never color alone.
            Image(systemName: mark.0).foregroundStyle(mark.1).accessibilityLabel(mark.2)
            VStack(alignment: .leading, spacing: 2) {
                Text(session.name).lineLimit(1)
                // The end of a path says the most.
                Text(detail).font(.caption).foregroundStyle(.secondary)
                    .lineLimit(session.program == nil ? 1 : 2)
                    .truncationMode(session.program == nil ? .head : .tail)
            }
        }
    }

    private var mark: (String, Color, String) {
        if !session.running { return ("circle", .secondary, "Exited") }
        switch session.program?.state {
        case .blocked: return ("exclamationmark.circle.fill", .orange, "Waiting for you")
        case .working: return ("circle.lefthalf.filled", .blue, "Working")
        case .done: return ("checkmark.circle.fill", .green, "Done")
        case .error: return ("xmark.octagon.fill", .red, "Failed")
        case .idle, nil: return ("circle.fill", .secondary, "Running")
        }
    }

    private var detail: String {
        if !session.running { return session.exitCode.map { "exited \($0)" } ?? "ended" }
        if let program = session.program {
            let said = program.message ?? program.waitsFor ?? ""
            return [program.app, said].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: ": ")
        }
        return [session.foreground, session.cwd].compactMap { $0 }.joined(separator: " · ")
    }
}

/// Covers the list with what's wrong, or the question to answer, when not connected.
struct ConnectionStatus: View {
    let connection: HostConnection
    @State private var askPassword = false
    @State private var askInstall = false
    @State private var showKey = false
    @State private var password = ""

    var body: some View {
        switch connection.state {
        case .connected:
            if connection.sessions.isEmpty { ContentUnavailableView("No sessions", systemImage: "terminal") }
        case .connecting, .suspended:
            if connection.sessions.isEmpty { ProgressView("Connecting…") }
        case .settingUp(let what):
            ProgressView(what).frame(maxWidth: .infinity, maxHeight: .infinity).background(.background)
        case .needsKey(let canUsePassword, let note):
            let how: String? = canUsePassword
                ? "\(connection.host.title) doesn’t know this iPad yet. Enter \(connection.host.user)’s password there once, and Swarm "
                    + "adds this iPad’s key. The password isn’t saved."
                : note != nil ? nil : "\(connection.host.title) doesn’t know this iPad yet, and takes no passwords. Add this iPad’s key to "
                    + "~/.ssh/authorized_keys there from a computer that can log in."
            message("Set up this host", "key", [note, how].compactMap { $0 }.joined(separator: "\n\n")) {
                if canUsePassword {
                    Button("Enter Password…") { askPassword = true }.buttonStyle(.borderedProminent)
                }
                Button("Show This iPad’s Key") { showKey = true }
                Button("Try Again") { connection.connect() }
            }
            .alert("Password for \(connection.host.user) on \(connection.host.title)", isPresented: $askPassword) {
                SecureField("Password", text: $password).textContentType(.password)
                Button("Cancel", role: .cancel) { password = "" }
                Button("Add Key") {
                    let typed = password
                    password = ""
                    if !typed.isEmpty { connection.addKey(password: typed) }
                }
            } message: {
                Text("Used once, to add this iPad’s key.")
            }
            .sheet(isPresented: $showKey) { KeyView() }
        case .needsDaemon(let note):
            let what = "You’re logged in, but swarmd, which keeps your sessions running, isn’t installed on \(connection.host.title)."
            message("Install swarmd?", "square.and.arrow.down", [note, what].compactMap { $0 }.joined(separator: "\n\n")) {
                Button("Install…") { askInstall = true }.buttonStyle(.borderedProminent)
                Button("Try Again") { connection.connect() }
            }
            .alert("Install swarmd on \(connection.host.title)?", isPresented: $askInstall) {
                Button("Cancel", role: .cancel) {}
                Button("Install") { connection.installDaemon() }
            } message: {
                Text("The host downloads it from Swarm’s releases on GitHub and checks it, then puts it in ~/.local/share/swarm for "
                    + "\(connection.host.user) only. It needs no administrator rights.")
            }
        case .waiting(let reason):
            message("Can’t reach the host", "wifi.exclamationmark", reason) {
                Button("Try Now") { connection.connect() }
            }
        case .failed(let reason):
            message("Can’t connect", "exclamationmark.triangle", reason) {
                Button("Try Again") { connection.connect() }
            }
        case .askTrust(let key, let fingerprint):
            message("New host", "lock.shield", "This host’s key is\n\(fingerprint.unhyphenated)\nTrust it only if that’s what the host itself shows.") {
                Button("Trust This Host") { connection.trust(key) }.buttonStyle(.borderedProminent)
            }
        }
    }

    private func message(_ title: String, _ image: String, _ text: String, @ViewBuilder action: () -> some View) -> some View {
        ContentUnavailableView {
            Label(title, systemImage: image)
        } description: {
            // Not with the spaces that `unhyphenated` adds.
            if text.contains("\u{200B}") { Text(text) } else { Text(text).textSelection(.enabled) }
        } actions: {
            action()
        }
        .background(.background)
    }
}

struct TerminalScreen: View {
    let connection: HostConnection
    let id: String

    var body: some View {
        let terminal = connection.terminal(for: id)
        TerminalHost(view: terminal.view)
            .padding(.horizontal, 6)
            .background(.black)
            .overlay(alignment: .top) {
                if let note = note(terminal) {
                    Text(note).font(.callout).padding(8).background(.thinMaterial, in: .capsule).padding()
                }
            }
            .navigationTitle(connection.sessions.first { $0.id == id }?.name ?? "Session")
            .navigationBarTitleDisplayMode(.inline)
    }

    private func note(_ terminal: TerminalController) -> String? {
        if case .ended(let why) = terminal.state { return why }
        switch connection.state {
        case .connected: return terminal.state == .attaching ? "Opening…" : nil
        case .connecting, .suspended: return "Reconnecting…"
        case .waiting(let reason): return "Reconnecting… (\(reason))"
        case .failed, .askTrust, .needsKey, .needsDaemon, .settingUp: return "Not connected"
        }
    }
}

struct TerminalHost: UIViewRepresentable {
    let view: SessionTerminalView

    func makeUIView(context: Context) -> SessionTerminalView {
        Task { @MainActor in _ = view.becomeFirstResponder() }
        return view
    }

    func updateUIView(_ view: SessionTerminalView, context: Context) {}
}
