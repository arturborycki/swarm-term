import SwiftUI

struct MainView: View {
    @Environment(WindowModel.self) private var model
    @State var columns = NavigationSplitViewVisibility.automatic
    @State private var preferred = NavigationSplitViewColumn.detail
    @State private var wide = false

    var body: some View {
        @Bindable var model = model
        NavigationSplitView(columnVisibility: $columns, preferredCompactColumn: $preferred) {
            Sidebar()
                .navigationSplitViewColumnWidth(min: 260, ideal: 310, max: 400)
        } detail: {
            NavigationStack {
                switch model.place {
                case .agents: AgentsView()
                case .host(let id): if let host = model.host(id) { HostPage(connection: host).id(id) }
                case .session: WorkspaceView()
                }
            }
        }
        .onChange(of: model.place) { _, place in
            preferred = .detail
            // With less room, the list would leave little of the terminal.
            if place.session != nil, !wide { columns = .detailOnly }
        }
        .onGeometryChange(for: Bool.self) { $0.size.width > 1000 } action: { wide = $0 }
        .sheet(item: $model.sheet) { sheet in
            switch sheet {
            case .host(let host): HostEditor(host: host)
            case .newAgent(let host): NewAgentView(host: host)
            case .search: SearchView()
            case .settings: SettingsView()
            case .key: KeyView()
            case .split(let edge): SplitChooser(edge: edge)
            case .peek(let ref): Peek(ref: ref)
            case .start(let ref): StartView(ref: ref)
            case .action(let action, let host, let ref): ActionView(action: action, host: host, ref: ref)
            case .share(let file): ShareView(file: file)
            }
        }
        .overlay(alignment: .top) {
            if let busy = model.busy {
                Label { Text(busy) } icon: { ProgressView() }.padding(12).background(.regularMaterial, in: .capsule).padding()
            }
        }
        .alert(model.question?.title ?? "", isPresented: .init(get: { model.question != nil }, set: { if !$0 { model.answered() } }),
               presenting: model.question) { q in
            if let action = q.action {
                Button("Cancel", role: .cancel) {}
                Button(action, role: q.role, action: q.run)
            } else {
                Button("OK") {}
            }
        } message: { Text($0.text) }
        .modifier(NamePrompt(title: "Rename", field: "Name", item: $model.renaming, start: { $0.session.name }) { item, text in
            model.run("Not renamed", on: item.host) { try await $0.rename(id: item.ref.id, name: text) }
        })
        .modifier(NamePrompt(title: "New Group", field: "Group", item: $model.grouping, start: { _ in "" }) { item, text in
            model.run("Not moved", on: item.host) { try await $0.setGroup(id: item.ref.id, group: text) }
        })
    }
}

/// Asks for a name in an alert.
private struct NamePrompt: ViewModifier {
    let title: String
    let field: String
    @Binding var item: WindowModel.Item?
    let start: (WindowModel.Item) -> String
    let done: (WindowModel.Item, String) -> Void
    @State private var text = ""

    func body(content: Content) -> some View {
        content
            .onChange(of: item?.ref) { _, _ in if let item { text = start(item) } }
            .alert(title, isPresented: .init(get: { item != nil }, set: { if !$0 { item = nil } }), presenting: item) { item in
                TextField(field, text: $text)
                Button("Cancel", role: .cancel) {}
                Button("OK") { done(item, text) }
            }
    }
}

struct Sidebar: View {
    @Environment(WindowModel.self) private var model

    var body: some View {
        // Choosing the same row again has to show it, so this isn't a plain binding.
        let selection = Binding<Place?>(get: { model.place }, set: {
            // Chosen here, so shown here, also if another window has it.
            if let ref = $0?.session { model.open(ref) } else if let p = $0 { model.place = p }
        })
        List(selection: selection) {
            Label("Agents", systemImage: "square.grid.2x2")
                .badge(model.waiting == 0 ? nil : Text("\(model.waiting) waiting"))
                .tag(Place.agents)
            ForEach(model.hosts) { HostSection(connection: $0) }
        }
        .listStyle(.sidebar)
        .overlay {
            if model.hosts.isEmpty {
                ContentUnavailableView {
                    Label("No hosts", systemImage: "server.rack")
                } description: {
                    Text(model.keyError ?? "Add your Mac with Remote Login turned on, or any server you reach over SSH.")
                } actions: {
                    Button("Add Host") { model.sheet = .host(Host()) }.buttonStyle(.borderedProminent).disabled(model.key == nil)
                }
            }
        }
        .navigationTitle("Swarm")
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                Button("Go to Anything", systemImage: "magnifyingglass") { model.sheet = .search }
                Menu("Add", systemImage: "plus") {
                    ForEach(model.hosts.filter { $0.state == .connected }) { h in
                        Button("New Session on \(h.host.title)", systemImage: "terminal") { model.newSession(on: h.id) }
                    }
                    Button("New Agent…", systemImage: "sparkles") { model.sheet = .newAgent(nil) }
                        .disabled(!model.hosts.contains { $0.state == .connected })
                    Button("Layouts and Actions…", systemImage: "bolt") { model.sheet = .start(nil) }
                        .disabled(!model.hosts.contains { $0.state == .connected })
                    Button("Add Host…", systemImage: "server.rack") { model.sheet = .host(Host()) }
                }
                Button("Settings", systemImage: "gearshape") { model.sheet = .settings }
            }
        }
        .refreshable { for h in model.hosts { await h.refresh() } }
    }
}

private struct HostSection: View {
    let connection: HostConnection
    @Environment(WindowModel.self) private var model

    var body: some View {
        Section {
            if connection.state != .connected || connection.sessions.isEmpty {
                Label(connection.summary, systemImage: connection.symbol)
                    .foregroundStyle(connection.needsUser ? .orange : .secondary)
                    .tag(Place.host(connection.id))
            }
            let groups = Dictionary(grouping: connection.sessions) { $0.group ?? "" }
            ForEach(groups.keys.sorted(), id: \.self) { name in
                let rows = ForEach(groups[name] ?? [], id: \.id) { s in
                    SessionRow(item: .init(ref: SessionRef(host: connection.id, id: s.id), session: s, host: connection))
                }
                if name.isEmpty { rows } else { GroupRows(name: name, waits: groups[name]?.contains(where: \.waits) == true) { rows } }
            }
        } header: {
            HStack {
                Text(connection.host.title)
                Spacer()
                Button("About \(connection.host.title)", systemImage: "info.circle") { model.place = .host(connection.id) }
                    .labelStyle(.iconOnly).buttonStyle(.borderless)
            }
        }
    }
}

/// A named group, which can be folded. A folded one still shows that something in it waits.
private struct GroupRows<Rows: View>: View {
    let name: String
    let waits: Bool
    @ViewBuilder let rows: Rows
    @State private var open = true

    var body: some View {
        DisclosureGroup(isExpanded: $open) { rows } label: {
            Label(name, systemImage: waits && !open ? "exclamationmark.circle.fill" : "folder")
                .foregroundStyle(waits && !open ? .orange : .secondary)
        }
    }
}

extension Session {
    var waits: Bool { program?.state == .blocked || agent?.state == .blocked }

    /// A shape and a color, never color alone.
    var mark: (symbol: String, color: Color, text: String) {
        if !running { return ("circle", .secondary, "Exited") }
        switch agent?.state ?? program?.state {
        case .blocked: return ("exclamationmark.circle.fill", .orange, "Waiting for you")
        case .working: return ("circle.lefthalf.filled", .blue, "Working")
        case .done: return ("checkmark.circle.fill", .green, "Done")
        case .error: return ("xmark.octagon.fill", .red, "Failed")
        case .idle, nil: return ("circle.fill", .secondary, "Running")
        }
    }

    var detail: String {
        if !running { return exitCode.map { "exited \($0)" } ?? "ended" }
        if let program, let said = program.message ?? program.waitsFor, !said.isEmpty {
            return [agent?.name ?? program.app, said].compactMap { $0 }.joined(separator: ": ")
        }
        return [agent?.name ?? foreground, cwd].compactMap { $0 }.joined(separator: " · ")
    }
}

struct SessionRow: View {
    let item: WindowModel.Item
    @Environment(WindowModel.self) private var model

    var body: some View {
        let s = item.session
        HStack(alignment: .firstTextBaseline) {
            Image(systemName: s.mark.symbol).foregroundStyle(s.mark.color).accessibilityLabel(s.mark.text)
            VStack(alignment: .leading, spacing: 2) {
                HStack {
                    Text(s.name).lineLimit(1)
                    if let badge = s.badge { Badge(text: badge) }
                }
                // The end of a path says the most.
                Text(s.detail).font(.caption).foregroundStyle(.secondary)
                    .lineLimit(s.program?.message == nil ? 1 : 2)
                    .truncationMode(s.program?.message == nil ? .head : .tail)
            }
        }
        .tag(Place.session(item.ref))
        .draggable(SessionDrag(ref: item.ref))
        .contextMenu { SessionMenu(item: item) }
        .swipeActions {
            // Not `.destructive`: that takes the row out at once, before the question is answered,
            // and the list then no longer matches the sessions and crashes.
            Button(s.running ? "End" : "Remove", systemImage: "xmark.circle") { model.end(item) }.tint(.red)
        }
    }
}

struct Badge: View {
    let text: String
    var body: some View {
        Text(text).font(.caption2).padding(.horizontal, 6).padding(.vertical, 1).background(.quaternary, in: .capsule).lineLimit(1)
    }
}

/// What can be done with a session, for its row and its title.
struct SessionMenu: View {
    let item: WindowModel.Item
    @Environment(WindowModel.self) private var model
    @Environment(Workspace.self) private var workspace
    @Environment(\.openWindow) private var openWindow
    @Environment(\.supportsMultipleWindows) private var manyWindows

    var body: some View {
        if !workspace.panes.contains(item.ref) || model.place.session == nil {
            Button("Peek", systemImage: "eye") { model.sheet = .peek(item.ref) }
        }
        if model.place.session != nil, !workspace.panes.contains(item.ref), !workspace.isFull {
            Button("Open Beside", systemImage: "rectangle.split.2x1") { model.split(with: item.ref, .right) }
        }
        if manyWindows {
            Button("Open in New Window", systemImage: "macwindow.badge.plus") { openWindow(value: WindowID(session: item.ref)) }
        }
        Button("Rename…", systemImage: "pencil") { model.renaming = item }
        Menu("Group", systemImage: "folder") {
            let groups = Set(item.host.sessions.compactMap(\.group)).sorted()
            ForEach(groups, id: \.self) { name in
                Button(name, systemImage: name == item.session.group ? "checkmark" : "folder") { set(name) }
            }
            Button("New Group…", systemImage: "folder.badge.plus") { model.grouping = item }
            if item.session.group != nil { Button("No Group") { set(nil) } }
        }
        Menu("Export Output", systemImage: "square.and.arrow.up") {
            Button("As a Web Page…", systemImage: "doc.richtext") { model.export(item, as: .page) }
            Button("As Text…", systemImage: "doc.plaintext") { model.export(item, as: .text) }
        }
        Button(item.session.running ? "End…" : "Remove…", systemImage: "xmark.circle", role: .destructive) { model.end(item) }
    }

    private func set(_ group: String?) {
        model.run("Not moved", on: item.host) { try await $0.setGroup(id: item.ref.id, group: group) }
    }
}

/// The session's screen as it is now. Nothing is attached, so nothing is resized.
struct Peek: View {
    let ref: SessionRef
    @Environment(WindowModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var look: Look?

    var body: some View {
        let theme = model.settings.theme
        NavigationStack {
            GeometryReader { geo in
                // As wide as the sheet, whatever the session's own width.
                let size = min(15, geo.size.width / (Double(max(look?.cols ?? 80, 20)) + 4) / 0.605)
                ScrollView {
                    Text(look?.rows.joined(separator: "\n") ?? "")
                        .font(.system(size: size, design: .monospaced))
                        .foregroundStyle(Color(theme.uiText))
                        .fixedSize()
                        .padding(size)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            .background(Color(theme.uiBackground))
            .overlay { if look == nil { ProgressView() } }
            .navigationTitle(model.session(ref)?.name ?? "Session")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Done") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Open") {
                        dismiss()
                        model.open(ref)
                    }
                }
            }
        }
        .presentationSizing(wide: true)
        .task {
            while !Task.isCancelled {
                if let now = try? await model.host(ref.host)?.call({ try await $0.look(id: ref.id) }) { look = now }
                try? await Task.sleep(for: .seconds(1))
            }
        }
    }
}

private extension View {
    /// A page instead of a card, where iOS can.
    @ViewBuilder func presentationSizing(wide: Bool) -> some View {
        if #available(iOS 18, *) { presentationSizing(.page) } else { self }
    }
}

/// A session dragged from the list onto a terminal.
struct SessionDrag: Codable, Transferable {
    let ref: SessionRef
    static var transferRepresentation: some TransferRepresentation {
        CodableRepresentation(contentType: .json)
    }
}

/// Chooses what a new pane shows.
struct SplitChooser: View {
    let edge: Workspace.Edge
    @Environment(WindowModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List {
                Section("New session") {
                    ForEach(model.hosts.filter { $0.state == .connected }) { h in
                        Button(h.host.title, systemImage: "plus") {
                            dismiss()
                            model.newSession(on: h.id) { model.split(with: $0, edge) }
                        }
                    }
                }
                Section("Open") {
                    ForEach(model.allSessions.filter { $0.session.running && !model.workspace.panes.contains($0.ref) }) { item in
                        Button {
                            dismiss()
                            model.split(with: item.ref, edge)
                        } label: {
                            LabeledContent { Text(item.host.host.title) } label: { Label(item.session.name, systemImage: item.session.mark.symbol) }
                        }
                    }
                }
            }
            .navigationTitle(edge == .down ? "Split Down" : "Split Right")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { Button("Cancel") { dismiss() } }
        }
        .presentationDetents([.medium, .large])
    }
}
