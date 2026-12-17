import GameController
import SwiftUI
import UniformTypeIdentifiers

/// The terminals on screen, with the changes or a browser beside them.
struct WorkspaceView: View {
    @Environment(AppModel.self) private var model
    @Environment(Workspace.self) private var workspace
    @Environment(\.horizontalSizeClass) private var width

    var body: some View {
        @Bindable var workspace = workspace
        Group {
            if width == .compact, let focused = workspace.focused {
                // No room for more than one.
                PaneView(ref: focused, alone: true)
            } else {
                panes
            }
        }
        .inspector(isPresented: .init(get: { workspace.side != nil }, set: { if !$0 { workspace.side = nil } })) {
            Group {
                switch workspace.side {
                case .changes(let ref): ChangesView(ref: ref).id(ref)
                case .browser(let ref, let url): BrowserPane(ref: ref, url: url).id(ref)
                case nil: EmptyView()
                }
            }
            .inspectorColumnWidth(min: 320, ideal: 460, max: 800)
        }
        .onChange(of: workspace.side) { _, side in
            // The keyboard on the screen would cover half of what was opened.
            if side != nil, GCKeyboard.coalesced == nil { _ = model.focusedTerminal?.view.resignFirstResponder() }
        }
        .navigationTitle(session?.name ?? "Session")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { toolbar }
        .toolbarTitleMenu { if let item { SessionMenu(item: item) } }
    }

    private var session: Session? { workspace.focused.flatMap(model.session) }

    private var item: AppModel.Item? {
        guard let ref = workspace.focused, let session, let host = model.host(ref.host) else { return nil }
        return .init(ref: ref, session: session, host: host)
    }

    private var panes: some View {
        GeometryReader { geo in
            let columns = workspace.columns
            let weights = columns.indices.map { workspace.widths[$0] ?? 1 }
            let room = geo.size.width - Splitter.size * Double(max(0, columns.count - 1))
            HStack(spacing: 0) {
                ForEach(Array(columns.enumerated()), id: \.offset) { c, column in
                    if c > 0 {
                        Splitter(vertical: true) { moved in
                            workspace.widths.merge(Splitter.share(weights, c, moved / room)) { $1 }
                        }
                    }
                    self.column(column, height: geo.size.height)
                        .frame(width: max(0, room * weights[c] / weights.reduce(0, +)))
                }
            }
        }
        .background(Color(model.settings.theme.uiBackground))
    }

    private func column(_ refs: [SessionRef], height: Double) -> some View {
        let weights = refs.map { workspace.heights[$0] ?? 1 }
        let room = height - Splitter.size * Double(max(0, refs.count - 1))
        return VStack(spacing: 0) {
            ForEach(Array(refs.enumerated()), id: \.element) { r, ref in
                if r > 0 {
                    Splitter(vertical: false) { moved in
                        for (i, w) in Splitter.share(weights, r, moved / room) { workspace.heights[refs[i]] = w }
                    }
                }
                PaneView(ref: ref, alone: workspace.panes.count == 1)
                    .frame(height: max(0, room * weights[r] / weights.reduce(0, +)))
            }
        }
    }

    @ToolbarContentBuilder private var toolbar: some ToolbarContent {
        ToolbarItemGroup(placement: .topBarTrailing) {
            if model.waiting > 0 {
                // The list is hidden here, so this says it instead.
                Button { model.place = .agents } label: {
                    Label("\(model.waiting) waiting", systemImage: "exclamationmark.circle.fill").labelStyle(.titleAndIcon)
                }
                .tint(.orange)
            }
            if let terminal = model.focusedTerminal {
                if terminal.uploads > 0 { ProgressView() }
                AttachMenu(send: terminal.send)
                Button("Write a Message", systemImage: "square.and.pencil") { terminal.composing.toggle() }
            }
            Button("Changes", systemImage: "plus.forwardslash.minus") { workspace.toggleChanges() }
            if let ref = workspace.focused {
                Button("Browser", systemImage: "globe") {
                    if case .browser = workspace.side { workspace.side = nil } else { workspace.side = .browser(ref, nil) }
                }
            }
            menu
        }
    }

    private var menu: some View {
        Menu("More", systemImage: "ellipsis.circle") {
            if let item {
                Section {
                    Button("Split Right…", systemImage: "rectangle.split.2x1") { model.sheet = .split(.right) }.disabled(workspace.isFull)
                    Button("Split Down…", systemImage: "rectangle.split.1x2") { model.sheet = .split(.down) }.disabled(workspace.isFull)
                    if workspace.panes.count > 1 {
                        @Bindable var workspace = workspace
                        Toggle("Type in All Panes", systemImage: "keyboard", isOn: $workspace.synchronized)
                    }
                }
                if let terminal = model.focusedTerminal {
                    @Bindable var terminal = terminal
                    Section {
                        Button("Find…", systemImage: "magnifyingglass") { terminal.finding = true }
                        Button("Previous Prompt", systemImage: "chevron.up") { terminal.jump(up: true) }
                        Button("Next Prompt", systemImage: "chevron.down") { terminal.jump(up: false) }
                        Button("Copy Last Output", systemImage: "doc.on.doc") { terminal.copyLastOutput() }
                        Toggle("Only Watch", systemImage: "eye", isOn: $terminal.watching)
                    }
                }
                Section { SessionMenu(item: item) }
            }
        }
    }
}

/// A line between panes that can be dragged.
private struct Splitter: View {
    static let size = 8.0
    let vertical: Bool
    let moved: (Double) -> Void
    @State private var last = 0.0

    var body: some View {
        ZStack {
            Rectangle().fill(.clear)
            Capsule().fill(.tertiary).frame(width: vertical ? 3 : 36, height: vertical ? 36 : 3)
        }
        .frame(width: vertical ? Self.size : nil, height: vertical ? nil : Self.size)
        .contentShape(.rect.inset(by: -6))
        .gesture(DragGesture(minimumDistance: 1, coordinateSpace: .global).onChanged { g in
            let now = vertical ? g.translation.width : g.translation.height
            moved(now - last)
            last = now
        }.onEnded { _ in last = 0 })
        .accessibilityHidden(true)
    }

    /// The new shares when the line before `i` moves by `part` of the whole; none gets too small.
    static func share(_ weights: [Double], _ i: Int, _ part: Double) -> [Int: Double] {
        let all = weights.reduce(0, +)
        let by = part * all, least = all * 0.12
        guard weights[i - 1] + by >= least, weights[i] - by >= least else { return [:] }
        var new = Dictionary(uniqueKeysWithValues: weights.enumerated().map { ($0.offset, $0.element) })
        new[i - 1]! += by
        new[i]! -= by
        return new
    }
}

/// One terminal, with its name when there are several.
struct PaneView: View {
    let ref: SessionRef
    let alone: Bool
    @Environment(AppModel.self) private var model
    @Environment(Workspace.self) private var workspace

    var body: some View {
        let focused = workspace.focused == ref
        VStack(spacing: 0) {
            let session = model.session(ref)
            if !alone || session?.segments.isEmpty == false || session?.badge != nil {
                HStack(spacing: 8) {
                    if let session { Image(systemName: session.mark.symbol).foregroundStyle(session.mark.color) }
                    if !alone {
                        Text(session?.name ?? "Session").fontWeight(focused ? .semibold : .regular)
                        if model.hosts.count > 1, let host = model.host(ref.host) { Text(host.host.title).foregroundStyle(.secondary) }
                    }
                    if let badge = session?.badge { Badge(text: badge) }
                    Spacer()
                    ForEach(session?.segments ?? [], id: \.self) { Text($0).foregroundStyle(.secondary) }
                    if workspace.synchronized { Image(systemName: "keyboard").foregroundStyle(.orange).accessibilityLabel("Typing goes to all panes") }
                    if !alone {
                        Button("Close Pane", systemImage: "xmark") {
                            workspace.close(ref)
                            if let next = workspace.focused { model.place = .session(next) }
                        }
                        .labelStyle(.iconOnly)
                    }
                }
                .font(.caption).lineLimit(1)
                .padding(.horizontal, 10).padding(.vertical, 5)
                .background(focused && !alone ? AnyShapeStyle(.tint.opacity(0.18)) : AnyShapeStyle(.bar), ignoresSafeAreaEdges: [])
                .contentShape(.rect)
                .onTapGesture { model.place = .session(ref) }
            }
            if let host = model.host(ref.host) {
                TerminalScreen(connection: host, ref: ref)
            } else {
                ContentUnavailableView("This session’s host was removed", systemImage: "server.rack")
            }
        }
        .onDrop(of: [.json, .image, .fileURL], delegate: PaneDrop(ref: ref, model: model))
    }
}

/// A session dropped on an edge opens there; a picture or file goes to the host.
private struct PaneDrop: DropDelegate {
    let ref: SessionRef
    let model: AppModel

    func dropUpdated(info: DropInfo) -> DropProposal? { DropProposal(operation: .copy) }

    func performDrop(info: DropInfo) -> Bool {
        if let session = info.itemProviders(for: [.json]).first {
            let size = model.host(ref.host)?.terminal(for: ref.id).view.bounds.size ?? .zero
            let (x, y) = (info.location.x / max(size.width, 1) - 0.5, info.location.y / max(size.height, 1) - 0.5)
            let edge: Workspace.Edge = abs(x) > abs(y) ? (x < 0 ? .left : .right) : (y < 0 ? .up : .down)
            _ = session.loadDataRepresentation(for: .json) { data, _ in
                guard let data, let drag = try? JSONDecoder().decode(SessionDrag.self, from: data) else { return }
                Task { @MainActor in
                    model.workspace.split(with: drag.ref, edge, at: ref)
                    model.place = .session(drag.ref)
                }
            }
            return true
        }
        let items = info.itemProviders(for: [.image, .fileURL])
        for item in items {
            if item.canLoadObject(ofClass: UIImage.self) {
                _ = item.loadObject(ofClass: UIImage.self) { image, _ in
                    guard let upload = (image as? UIImage).flatMap(Upload.init(image:)) else { return }
                    Task { @MainActor in send(upload) }
                }
            } else {
                _ = item.loadFileRepresentation(for: .item) { url, _, _ in
                    guard let upload = url.flatMap(Upload.init(file:)) else { return }
                    Task { @MainActor in send(upload) }
                }
            }
        }
        return !items.isEmpty
    }

    private func send(_ upload: Upload) { model.host(ref.host)?.terminal(for: ref.id).send([upload]) }
}

struct TerminalScreen: View {
    let connection: HostConnection
    let ref: SessionRef
    @Environment(AppModel.self) private var model
    @Environment(Settings.self) private var settings

    var body: some View {
        let terminal = connection.terminal(for: ref.id)
        VStack(spacing: 0) {
            if terminal.finding { FindBar(terminal: terminal) }
            TerminalHost(terminal: terminal, theme: settings.theme, size: settings.fontSize, focused: model.place.session == ref && !terminal.composing && !terminal.finding && !model.lock.locked) {
                if model.place != .session(ref) { model.place = .session(ref) }
            }
            .padding(.horizontal, 6)
            .overlay(alignment: .top) {
                if let note = note(terminal) {
                    Text(note).font(.callout).padding(8).background(.thinMaterial, in: .capsule).padding()
                }
            }
            if terminal.composing {
                ReplyBox(host: connection, id: ref.id) { terminal.composing = false }.padding(10).background(.bar)
            }
        }
        .background(Color(settings.theme.uiBackground))
    }

    private func note(_ terminal: TerminalController) -> String? {
        if case .ended(let why) = terminal.state { return why }
        switch connection.state {
        case .connected: return terminal.state == .attaching ? "Opening…" : terminal.watching ? "Only watching" : nil
        case .connecting, .suspended: return "Reconnecting…"
        case .waiting(let reason): return "Reconnecting… (\(reason))"
        case .off, .failed, .askTrust, .needsKey, .needsDaemon, .settingUp: return "Not connected"
        }
    }
}

struct FindBar: View {
    let terminal: TerminalController
    @State private var text = ""
    @State private var found = true
    @FocusState private var focused: Bool

    var body: some View {
        HStack {
            TextField("Find in this session", text: $text)
                .textFieldStyle(.roundedBorder).textInputAutocapitalization(.never).autocorrectionDisabled()
                .focused($focused)
                .onSubmit { find(up: true) }
                .onChange(of: text) { _, _ in find(up: true) }
            if !found { Text("Not found").font(.caption).foregroundStyle(.secondary) }
            Button("Previous", systemImage: "chevron.up") { find(up: true) }
            Button("Next", systemImage: "chevron.down") { find(up: false) }
            Button("Done") {
                terminal.view.clearSearch()
                terminal.finding = false
            }
            .keyboardShortcut(.cancelAction)
        }
        .labelStyle(.iconOnly)
        .padding(8)
        .background(.bar)
        .onAppear { focused = true }
    }

    private func find(up: Bool) {
        guard !text.isEmpty else {
            terminal.view.clearSearch()
            return found = true
        }
        // The newest output is at the end, so that's where a search starts.
        found = up ? terminal.view.findPrevious(text) : terminal.view.findNext(text)
    }
}

/// Puts the terminal's view on screen. The view moves between panes, so it's inside another one.
struct TerminalHost: UIViewRepresentable {
    let terminal: TerminalController
    let theme: Theme
    let size: Double
    let focused: Bool
    let touched: () -> Void
    @Environment(Workspace.self) private var workspace

    final class Holder: UIView {
        var typing = false
        var touched: () -> Void = {}

        override func layoutSubviews() {
            super.layoutSubviews()
            subviews.first?.frame = bounds
        }

        override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
            let hit = super.hitTest(point, with: event)
            // Any touch in a pane gives it the focus.
            if hit != nil, event?.type == .touches { DispatchQueue.main.async { self.touched() } }
            return hit
        }
    }

    func makeUIView(context: Context) -> Holder { Holder() }

    func updateUIView(_ holder: Holder, context: Context) {
        let view = terminal.view
        if view.superview !== holder {
            holder.subviews.forEach { $0.removeFromSuperview() }
            holder.addSubview(view)
            holder.setNeedsLayout()
            holder.typing = false
        }
        holder.touched = touched
        terminal.show(theme: theme, size: size)
        if focused, !holder.typing, workspace.side == nil || GCKeyboard.coalesced != nil { Task { @MainActor in _ = view.becomeFirstResponder() } }
        holder.typing = focused
    }
}
