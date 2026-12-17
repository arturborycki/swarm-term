import SwiftUI

extension HostConnection {
    /// How it is, in a few words.
    var summary: String {
        switch state {
        case .off: "Not connected"
        case .connecting, .suspended: "Connecting…"
        case .connected: "No sessions"
        case .waiting: "Can’t reach it"
        case .failed: "Can’t connect"
        case .askTrust: "New host: check its key"
        case .needsKey: "Set up this host"
        case .needsDaemon: "Install swarmd"
        case .settingUp: "Setting up…"
        }
    }

    var symbol: String {
        switch state {
        case .off, .connected: "circle"
        case .connecting, .suspended, .settingUp: "ellipsis.circle"
        case .waiting: "wifi.exclamationmark"
        case .failed: "exclamationmark.triangle"
        case .askTrust: "lock.shield"
        case .needsKey: "key"
        case .needsDaemon: "square.and.arrow.down"
        }
    }

    var needsUser: Bool {
        switch state {
        case .askTrust, .needsKey, .needsDaemon, .failed: true
        default: false
        }
    }
}

/// A host: how it's connected, and what can be changed there.
struct HostPage: View {
    let connection: HostConnection
    @Environment(WindowModel.self) private var model
    @State private var info: HostInfo?
    @State private var ports: [PortInfo] = []
    @State private var working: String?

    var body: some View {
        Group {
            if connection.state == .connected { page } else { ConnectionStatus(connection: connection) }
        }
        .navigationTitle(connection.host.title)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                Button("New Session", systemImage: "plus") { model.newSession(on: connection.id) }.disabled(connection.state != .connected)
                Menu("More", systemImage: "ellipsis.circle") {
                    Button("Edit…", systemImage: "pencil") { model.sheet = .host(connection.host) }
                    if connection.state != .off { Button("Disconnect", systemImage: "xmark.circle") { connection.close() } }
                    Button("Remove Host…", systemImage: "trash", role: .destructive) {
                        model.ask(Question(title: "Remove \(connection.host.title)?", text: "Its sessions keep running. This iPad’s key stays in "
                            + "~/.ssh/authorized_keys there until you remove it.", action: "Remove", role: .destructive) { model.remove(connection.host) })
                    }
                }
            }
        }
    }

    private var page: some View {
        Form {
            Section {
                LabeledContent("Address", value: connection.host.detail)
                if let d = connection.daemon {
                    LabeledContent("Name", value: d.hostname)
                    LabeledContent("swarmd", value: d.version.split(separator: "+").first.map(String.init) ?? d.version)
                }
                if let info {
                    LabeledContent("System", value: info.system)
                    LabeledContent("Uptime", value: info.uptime)
                }
                LabeledContent("Sessions", value: "\(connection.sessions.count)")
            }
            if let info {
                Section {
                    if let on = info.atLogin { toggle("Start swarmd at login", on) { .atLogin(on: $0) } }
                    if let on = info.restore { toggle("Bring sessions back after a reboot", on) { .restore(on: $0) } }
                }
                if !info.agents.isEmpty {
                    Section {
                        ForEach(info.agents, id: \.self) { Text($0) }
                        Button("Have Them Report to Swarm") { change("Changing the agents’ settings…", .agentHooks) }
                    } header: { Text("Coding agents") } footer: {
                        Text("Agents that report show when they’re working, waiting or done. This adds hooks to their settings on the host.")
                    }
                }
            } else {
                Section { HStack { ProgressView(); Text("Asking the host…").foregroundStyle(.secondary) } }
            }
            if !ports.isEmpty {
                Section("Servers") {
                    ForEach(ports, id: \.self) { p in
                        Button("\(String(p.port))  \(p.program)", systemImage: "globe") {
                            let ref = SessionRef(host: connection.id, id: p.session)
                            model.open(ref)
                            model.workspace.side = .browser(ref, URL(string: "http://localhost:\(p.port)/"))
                        }
                    }
                }
            }
            let notifier = model.app.notifier
            if let why = notifier.refused[connection.id] {
                Section("Notifications") { Text(why).foregroundStyle(.secondary) }
            } else if notifier.pushes(connection.id), model.settings.notifies {
                Section("Notifications") {
                    Button("Send a Test") { Task { do { try await notifier.test(connection) } catch { model.failed("No notification", error) } } }
                }
            }
            Section {
                if let version = info?.update {
                    Button("Update swarmd to \(version)…") {
                        model.ask(Question(title: "Update swarmd on \(connection.host.title)?", text: "The host downloads \(version) from Swarm’s releases on "
                            + "GitHub, checks it and restarts swarmd. Sessions keep running.", action: "Update") {
                            leave("Updating swarmd…") { try await $0.updateDaemon() }
                        })
                    }
                }
                Button("Restart swarmd…") {
                    model.ask(Question(title: "Restart swarmd on \(connection.host.title)?", text: "Every app connected to it, here and elsewhere, reconnects. "
                        + "Sessions keep running.", action: "Restart") { leave("Restarting swarmd…") { try await $0.restartDaemon() } })
                }
            }
            if let working { Section { HStack { ProgressView(); Text(working) } } }
        }
        .disabled(working != nil)
        .task { await load() }
        .refreshable { await load() }
    }

    private func load() async {
        ports = (try? await connection.call { try await $0.ports() }) ?? []
        do { info = try await connection.call { try await $0.hostInfo() } } catch { model.failed("The host didn’t say how it is", error) }
    }

    private func toggle(_ title: String, _ on: Bool, _ what: @escaping (Bool) -> HostChange) -> some View {
        Toggle(title, isOn: .init(get: { on }, set: { change("Changing it…", what($0)) }))
    }

    private func change(_ doing: String, _ what: HostChange) {
        working = doing
        Task {
            do { try await connection.call { try await $0.changeHost(change: what) } } catch { model.failed("Not changed", error) }
            await load()
            working = nil
        }
    }

    /// For what ends the connection: it comes back by itself.
    private func leave(_ doing: String, _ work: @escaping (Connection) async throws -> Void) {
        working = doing
        Task {
            do { try await connection.call(work) } catch { model.failed("Not done", error) }
            working = nil
        }
    }
}

struct HostEditor: View {
    @Environment(WindowModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State var host: Host
    @State private var port = ""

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
                Section {
                    Toggle("Keep connected", isOn: $host.keepsConnected)
                } footer: {
                    Text("Connects whenever Swarm is open, so its agents can reach you. Otherwise, connect from the host’s page.")
                }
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
                        let moved = model.app.store.hosts.first { $0.id == host.id }.map { ($0.address, $0.port) != (host.address, UInt16(port) ?? 22) }
                        host.port = UInt16(port) ?? 22
                        // A key belongs to an address.
                        if moved == true { host.trustedKey = nil }
                        model.save(host)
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
    @Environment(WindowModel.self) private var model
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

/// What's wrong, or the question to answer, when not connected.
struct ConnectionStatus: View {
    let connection: HostConnection
    @State private var askPassword = false
    @State private var askInstall = false
    @State private var showKey = false
    @State private var password = ""

    var body: some View {
        switch connection.state {
        case .connected:
            EmptyView()
        case .off:
            message("Not connected", "server.rack", connection.host.detail) {
                Button("Connect") { connection.connect() }.buttonStyle(.borderedProminent)
            }
        case .connecting, .suspended:
            ProgressView("Connecting…").frame(maxWidth: .infinity, maxHeight: .infinity)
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
