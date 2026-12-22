import SwiftUI

/// Every agent on every host, those that need the user first.
struct AgentsView: View {
    @Environment(WindowModel.self) private var model

    var body: some View {
        let agents = model.agents
        ScrollView {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 340, maximum: 620), spacing: 16, alignment: .top)], spacing: 16) {
                ForEach(agents) { AgentCard(item: $0) }
            }
            .padding()
        }
        .overlay {
            if agents.isEmpty {
                ContentUnavailableView {
                    Label("No agents", systemImage: "square.grid.2x2")
                } description: {
                    Text("Coding agents on your hosts show up here: what they’re doing, and when they need you.")
                } actions: {
                    if model.hosts.isEmpty {
                        Button("Add Host…") { model.sheet = .host(Host()) }.buttonStyle(.borderedProminent)
                    } else if model.hosts.contains(where: { $0.state == .connected }) {
                        Button("New Agent…") { model.sheet = .newAgent(nil) }.buttonStyle(.borderedProminent)
                    }
                }
            }
        }
        .background(Color(.systemGroupedBackground))
        .navigationTitle("Agents")
        .toolbar {
            Button("New Agent", systemImage: "plus") { model.sheet = .newAgent(nil) }
                .disabled(!model.hosts.contains { $0.state == .connected })
        }
    }
}

struct AgentCard: View {
    let item: WindowModel.Item
    @Environment(WindowModel.self) private var model
    @State private var look: Look?
    @State private var changes: Changes?
    @State private var replying = false
    @State private var busy = false

    private var session: Session { item.session }
    private var state: ProgramState { session.agent?.state ?? session.program?.state ?? .idle }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline) {
                Image(systemName: session.mark.symbol).foregroundStyle(session.mark.color).accessibilityLabel(session.mark.text)
                Text(session.name).font(.headline).lineLimit(1)
                Text(item.host.host.title).font(.subheadline).foregroundStyle(.secondary).lineLimit(1)
                Spacer()
                if let since = session.agent?.sinceMs, state != .idle {
                    Text(Date(timeIntervalSince1970: Double(since) / 1000), format: .relative(presentation: .named, unitsStyle: .narrow))
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
            Text(status).font(.subheadline).lineLimit(3)
            if let task = session.agent?.task { Text(task).font(.caption).foregroundStyle(.secondary).lineLimit(2) }
            screen
            if let changes, changes.canFinish, state != .blocked { ChangesSummary(changes: changes) }
            if replying { ReplyBox(host: item.host, id: item.ref.id) { replying = false } } else { buttons }
        }
        .padding()
        .background(.background.secondary, in: .rect(cornerRadius: 14))
        .overlay { RoundedRectangle(cornerRadius: 14).strokeBorder(state == .blocked ? .orange : .clear, lineWidth: 1.5) }
        // What's on its screen changes without an event, so a waiting one is looked at again.
        .task(id: Trigger(since: session.agent?.sinceMs, state: state, connected: item.host.state == .connected)) {
            if session.agent?.worktree != nil { changes = try? await item.host.call { try await $0.changes(id: item.ref.id) } }
            while !Task.isCancelled {
                if let now = try? await item.host.call({ try await $0.look(id: item.ref.id) }), now != look { look = now }
                try? await Task.sleep(for: .seconds(state == .blocked || state == .working ? 2 : 15))
            }
        }
        .accessibilityElement(children: .contain)
    }

    private struct Trigger: Equatable {
        let since: UInt64?
        let state: ProgramState
        let connected: Bool
    }

    private var status: String {
        let who = session.agent?.name ?? session.program?.app ?? "The program"
        let said = session.program?.message
        return switch state {
        case .blocked: "\(who) needs \(session.program?.waitsFor == "permission" ? "your permission" : session.program?.waitsFor == "auth" ? "you to sign in" : "an answer")" + (said.map { ": \($0)" } ?? "")
        case .working: said ?? "\(who) is working"
        case .done: "\(who) is done" + (said.map { ": \($0)" } ?? "")
        case .error: "\(who) failed" + (said.map { ": \($0)" } ?? "")
        case .idle: session.running ? "\(who) is idle" : "\(who) has ended"
        }
    }

    /// The end of its screen, where the question is.
    @ViewBuilder private var screen: some View {
        if let look, !look.rows.isEmpty {
            ScrollView(.horizontal, showsIndicators: false) {
                Text(look.rows.suffix(state == .blocked ? 16 : 6).joined(separator: "\n"))
                    .font(.system(size: 11, design: .monospaced))
                    .fixedSize()
                    .padding(8)
            }
            .background(Color(model.settings.theme.uiBackground), in: .rect(cornerRadius: 8))
            .foregroundStyle(Color(model.settings.theme.uiText))
            .contentShape(.rect)
            .onTapGesture { model.open(item.ref) }
        }
    }

    @ViewBuilder private var buttons: some View {
        // For a menu on its screen: what it offers is chosen with numbers, or arrows and Return.
        if state == .blocked, session.agent?.canApprove != true || session.program?.waitsFor != "permission" {
            HStack {
                ForEach(Self.keys, id: \.0) { name, bytes in
                    Button(name) { act("Not sent") { try await $0.press(id: item.ref.id, keys: Data(bytes)) } }
                        .font(.body.monospaced()).buttonStyle(.bordered).buttonBorderShape(.roundedRectangle)
                }
            }
            .controlSize(.small)
        }
        HStack {
            if session.agent?.canApprove == true, let look {
                Button("Approve") { act("Not approved") { try await $0.approve(id: item.ref.id, seen: look) } }
                    .buttonStyle(.borderedProminent)
            }
            if state == .blocked || state == .working {
                Button("Stop") { act("Not stopped") { try await $0.stopAgent(id: item.ref.id) } }
            }
            if session.running { Button("Reply…") { replying = true } }
            if let changes, changes.canFinish, changes.files > 0 {
                Button("Review") {
                    model.open(item.ref)
                    model.workspace.side = .changes(item.ref)
                }
            }
            Button("Open") { model.open(item.ref) }
            Spacer()
            if busy { ProgressView() }
        }
        .buttonStyle(.bordered)
        .disabled(busy || item.host.state != .connected)
        .lineLimit(1)
    }

    private static let keys: [(String, [UInt8])] = [
        ("1", [0x31]), ("2", [0x32]), ("3", [0x33]), ("↑", [0x1b, 0x5b, 0x41]), ("↓", [0x1b, 0x5b, 0x42]), ("⏎", [0x0d]),
    ]

    private func act(_ failure: String, _ work: @escaping (Connection) async throws -> Void) {
        busy = true
        Task {
            do {
                try await item.host.call(work)
                // Long enough for the agent to take it, so a second tap doesn't answer the next question.
                try? await Task.sleep(for: .milliseconds(600))
            } catch {
                model.failed(failure, error)
            }
            look = try? await item.host.call { try await $0.look(id: item.ref.id) }
            busy = false
        }
    }
}

struct ChangesSummary: View {
    let changes: Changes

    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: "arrow.triangle.branch").foregroundStyle(.secondary)
            if changes.files == 0 {
                Text("No changes yet").foregroundStyle(.secondary)
            } else {
                Text("^[\(changes.files) file](inflect: true)")
                Text("+\(changes.added)").foregroundStyle(.green)
                Text("−\(changes.removed)").foregroundStyle(.red)
                if changes.uncommitted > 0 { Text("\(changes.uncommitted) not committed").foregroundStyle(.secondary) }
            }
        }
        .font(.caption)
    }
}

/// A message to a session: several lines, with autocorrection or dictation, and pictures.
struct ReplyBox: View {
    let host: HostConnection
    let id: String
    let done: () -> Void
    @Environment(WindowModel.self) private var model
    @State private var text = ""
    @State private var sending = false
    @FocusState private var focused: Bool

    var body: some View {
        VStack(spacing: 8) {
            TextField("Message", text: $text, axis: .vertical)
                .lineLimit(2...8)
                .focused($focused)
                .padding(8)
                .background(.background, in: .rect(cornerRadius: 8))
            HStack {
                AttachMenu(send: attach).labelStyle(.iconOnly)
                Spacer()
                if sending { ProgressView() }
                Button("Cancel") { done() }
                Button("Send") { send() }
                    .buttonStyle(.borderedProminent)
                    .keyboardShortcut(.return, modifiers: .command)
                    .disabled(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
            .disabled(sending)
        }
        .onAppear { focused = true }
    }

    private func send() {
        sending = true
        // A shell needs what was typed, not what iPadOS makes of it.
        let isAgent = host.sessions.first { $0.id == id }?.agent != nil
        let message = isAgent ? text : text.asTyped
        Task {
            do {
                try await host.call { try await $0.reply(id: id, text: message) }
                done()
            } catch {
                model.failed("Not sent", error)
            }
            sending = false
        }
    }

    /// The host gets the files now; the message gets their paths.
    private func attach(_ files: [Upload]) {
        sending = true
        Task {
            for file in files {
                do {
                    let path = try await host.call { try await $0.upload(data: file.data, ending: file.ending) }
                    text += (text.isEmpty || text.hasSuffix(" ") || text.hasSuffix("\n") ? "" : " ") + path.forShell + " "
                } catch {
                    model.failed("The file wasn’t sent", error)
                }
            }
            sending = false
        }
    }
}

/// Starts an agent on a task, on any connected host.
struct NewAgentView: View {
    @Environment(WindowModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State var host: Host.ID?
    @State private var repositories: [Repository]?
    @State private var installed: [String] = []
    @State private var folder = ""
    @State private var otherPath = ""
    @State private var agent = UserDefaults.standard.string(forKey: "agent") ?? "claude"
    @State private var task = ""
    @State private var name = ""
    @State private var worktree = true
    @State private var starting = false
    @State private var problem: String?

    private static let known = ["claude", "codex", "opencode", "pi", "gemini", "cursor-agent", "copilot", "amp", "aider", "goose"]
    private var connected: [HostConnection] { model.hosts.filter { $0.state == .connected } }

    var body: some View {
        NavigationStack {
            Form {
                Section("Task") {
                    TextField("What should it do?", text: $task, axis: .vertical).lineLimit(4...12)
                }
                Section {
                    Picker("Host", selection: $host) {
                        ForEach(connected) { Text($0.host.title).tag(Host.ID?.some($0.id)) }
                    }
                    if let repositories {
                        Picker("Repository", selection: $folder) {
                            ForEach(repositories, id: \.path) { r in
                                Text(r.branch.isEmpty ? r.path.shortPath : "\(r.path.shortPath) (\(r.branch))").tag(r.path)
                            }
                            Text("Other folder…").tag("")
                        }
                        if folder.isEmpty {
                            TextField("/path/on/the/host", text: $otherPath)
                                .textInputAutocapitalization(.never).autocorrectionDisabled().font(.body.monospaced())
                        }
                    } else {
                        LabeledContent("Repository") { ProgressView() }
                    }
                    Picker("Agent", selection: $agent) {
                        ForEach(installed.isEmpty ? Self.known : installed, id: \.self) { Text($0) }
                    }
                }
                Section {
                    Toggle("In a worktree of its own", isOn: $worktree)
                    TextField("Name (made from the task)", text: $name).textInputAutocapitalization(.never).autocorrectionDisabled()
                } footer: {
                    Text(worktree
                        ? "It works on a new branch in a folder beside the repository. You review and merge its work when it’s done."
                        : "It works in the repository’s own folder, on the branch that’s checked out.")
                }
                if let problem { Text(problem).foregroundStyle(.red) }
            }
            .navigationTitle("New Agent")
            .navigationBarTitleDisplayMode(.inline)
            .interactiveDismissDisabled(!task.isEmpty)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    if starting { ProgressView() } else {
                        Button("Start") { start() }.disabled(path.isEmpty || task.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                }
            }
        }
        .onAppear { if host == nil { host = model.place.session?.host ?? connected.first?.id } }
        .task(id: host) { await load() }
    }

    private var path: String { folder.isEmpty ? otherPath.trimmingCharacters(in: .whitespaces) : folder }

    private func load() async {
        repositories = nil
        installed = []
        guard let host, let h = model.host(host) else { return }
        async let agents = try? h.call { try await $0.installedAgents() }
        var found: [Repository] = []
        problem = nil
        do { found = try await h.call { try await $0.repositories() } } catch { if !Task.isCancelled { problem = explain(error) } }
        if Task.isCancelled { return }
        repositories = found
        // The one the user was looking at, if it's one of them.
        let cwd = model.place.session.flatMap { $0.host == host ? model.session($0)?.cwd : nil } ?? ""
        folder = found.first { cwd == $0.path || cwd.hasPrefix($0.path + "/") }?.path ?? found.first?.path ?? ""
        let names = await agents ?? []
        if Task.isCancelled { return }
        installed = names
        if !names.isEmpty, !names.contains(agent) { agent = names[0] }
    }

    private func start() {
        guard let host, let h = model.host(host) else { return }
        starting = true
        problem = nil
        UserDefaults.standard.set(agent, forKey: "agent")
        let new = NewAgent(folder: path, agent: agent, task: task, name: name.isEmpty ? nil : name, worktree: worktree)
        Task {
            do {
                let id = try await h.call { try await $0.startAgent(new: new) }
                await h.refresh()
                dismiss()
                model.open(SessionRef(host: host, id: id))
            } catch {
                problem = explain(error)
            }
            starting = false
        }
    }
}

extension String {
    /// With the quotes, dashes and dots that were typed, where iPadOS put nicer ones.
    var asTyped: String {
        [("‘", "'"), ("’", "'"), ("“", "\""), ("”", "\""), ("—", "--"), ("…", "...")].reduce(self) { $0.replacingOccurrences(of: $1.0, with: $1.1) }
    }

    /// The last two parts of a path, which say the most.
    var shortPath: String {
        let parts = split(separator: "/")
        return parts.count > 2 ? "…/" + parts.suffix(2).joined(separator: "/") : self
    }
}
