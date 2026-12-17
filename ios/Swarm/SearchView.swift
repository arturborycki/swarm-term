import SwiftUI

/// One field for everything: sessions, hosts, ports and actions by name, and text in every
/// session's output.
struct SearchView: View {
    @Environment(WindowModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var text = ""
    @State private var found: [(host: HostConnection, hit: Found)] = []
    @State private var ports: [(host: HostConnection, port: PortInfo)] = []
    @State private var ready: [(host: HostConnection, ready: Ready)] = []
    @State private var searching = false
    @FocusState private var focused: Bool

    var body: some View {
        NavigationStack {
            List {
                if !sessions.isEmpty {
                    Section("Sessions") {
                        ForEach(sessions) { item in
                            row(item.session.name, item.session.mark.symbol, "\(item.host.host.title) · \(item.session.detail)") { model.open(item.ref) }
                        }
                    }
                }
                let servers = ports.filter { matches("\($0.port.port) \($0.port.program) \($0.host.host.title)") }
                if !servers.isEmpty {
                    Section("Servers") {
                        ForEach(servers, id: \.port) { host, p in
                            row("\(String(p.port)) \(p.program)", "globe", host.host.title) {
                                let ref = SessionRef(host: host.id, id: p.session)
                                model.open(ref)
                                model.workspace.side = .browser(ref, URL(string: "http://localhost:\(p.port)/"))
                            }
                        }
                    }
                }
                if !actions.isEmpty {
                    Section("Do") {
                        ForEach(actions, id: \.title) { a in row(a.title, a.symbol, nil, a.run) }
                    }
                }
                if text.count >= 2 {
                    Section {
                        ForEach(Array(found.enumerated()), id: \.offset) { _, f in
                            row(nil, "text.magnifyingglass", "\(name(f)) · \(f.host.host.title)", line: f.hit) { show(f) }
                        }
                        if found.isEmpty, !searching { Text("Nothing").foregroundStyle(.secondary) }
                    } header: {
                        HStack { Text("In output"); if searching { ProgressView().controlSize(.mini) } }
                    }
                }
            }
            .safeAreaInset(edge: .top) {
                TextField("Sessions, hosts, ports, or text in their output", text: $text)
                    .textFieldStyle(.roundedBorder).textInputAutocapitalization(.never).autocorrectionDisabled()
                    .focused($focused).submitLabel(.go)
                    .onSubmit { if let first = sessions.first { go { model.open(first.ref) } } }
                    .padding().background(.bar)
            }
            .navigationTitle("Go to Anything")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { Button("Cancel") { dismiss() } }
        }
        .onAppear { focused = true }
        .task {
            for h in model.hosts where h.state == .connected {
                ports += ((try? await h.call { try await $0.ports() }) ?? []).map { (h, $0) }
            }
            for h in model.hosts where h.state == .connected {
                ready.append((h, await Ready.load(from: h, for: model.place.session)))
            }
        }
        .task(id: text) { await search() }
    }

    private func matches(_ name: String) -> Bool {
        text.split(separator: " ").allSatisfy { name.localizedCaseInsensitiveContains($0) }
    }

    private var sessions: [WindowModel.Item] {
        model.allSessions.filter { matches("\($0.session.name) \($0.host.host.title) \($0.session.detail) \($0.session.group ?? "")") }
    }

    private struct Action {
        let title: String
        let symbol: String
        let run: () -> Void
    }

    private var actions: [Action] {
        var all = [Action(title: "Agents", symbol: "square.grid.2x2") { model.place = .agents }]
        for h in model.hosts {
            if h.state == .connected { all.append(Action(title: "New Session on \(h.host.title)", symbol: "plus") { model.newSession(on: h.id) }) }
            all.append(Action(title: "About \(h.host.title)", symbol: "server.rack") { model.place = .host(h.id) })
        }
        all.append(Action(title: "New Agent…", symbol: "sparkles") { model.sheet = .newAgent(nil) })
        // Actions work on the session on screen, so only its host's.
        let current = model.place.session
        for (h, has) in ready {
            for name in has.layouts {
                all.append(Action(title: "Start Layout \(name) on \(h.host.title)", symbol: "rectangle.3.group") { Task { await model.startLayout(name, on: h) } })
            }
            for a in has.actions where current == nil || current?.host == h.id {
                all.append(Action(title: "\(a.title) on \(h.host.title)", symbol: "bolt") { model.sheet = .action(a, h.id, current) })
            }
        }
        all.append(Action(title: "Settings", symbol: "gearshape") { model.sheet = .settings })
        return all.filter { matches($0.title) }
    }

    private func name(_ f: (host: HostConnection, hit: Found)) -> String {
        f.host.sessions.first { $0.id == f.hit.session }?.name ?? "session"
    }

    private func row(_ title: String?, _ symbol: String, _ detail: String?, line: Found? = nil, _ run: @escaping () -> Void) -> some View {
        Button { go(run) } label: {
            Label {
                VStack(alignment: .leading, spacing: 2) {
                    if let title { Text(title) }
                    if let line { Text(line.marked).font(.callout.monospaced()).lineLimit(2) }
                    if let detail { Text(detail).font(.caption).foregroundStyle(.secondary).lineLimit(1).truncationMode(.head) }
                }
            } icon: { Image(systemName: symbol) }
        }
        .foregroundStyle(.primary)
    }

    /// What's chosen may open a sheet, which waits for this one to go.
    private func go(_ run: @escaping () -> Void) {
        dismiss()
        Task {
            try? await Task.sleep(for: .milliseconds(450))
            run()
        }
    }

    private func show(_ f: (host: HostConnection, hit: Found)) {
        model.open(SessionRef(host: f.host.id, id: f.hit.session))
        let terminal = f.host.terminal(for: f.hit.session)
        let line = f.hit.line.trimmingCharacters(in: .whitespaces)
        Task {
            // Its output may have to arrive first.
            for _ in 0..<20 {
                if terminal.state == .live, terminal.view.findPrevious(line) || terminal.view.findPrevious(f.hit.match) { return }
                try? await Task.sleep(for: .milliseconds(250))
            }
        }
    }

    private func search() async {
        guard text.count >= 2 else {
            found = []
            return
        }
        // Not for every letter.
        try? await Task.sleep(for: .milliseconds(300))
        if Task.isCancelled { return }
        searching = true
        defer { if !Task.isCancelled { searching = false } }
        let wanted = text
        var all: [(HostConnection, Found)] = []
        for h in model.hosts where h.state == .connected {
            let hits = (try? await h.call { try await $0.search(text: wanted) }) ?? []
            if Task.isCancelled { return }
            all += hits.map { (h, $0) }
            found = all
        }
        found = all
    }
}

extension Found {
    private var range: Range<String.Index> {
        let start = line.index(line.startIndex, offsetBy: Int(start), limitedBy: line.endIndex) ?? line.endIndex
        return start..<(line.index(start, offsetBy: Int(length), limitedBy: line.endIndex) ?? line.endIndex)
    }

    var match: String { String(line[range]) }

    var marked: AttributedString {
        var found = AttributedString(line[range])
        found.foregroundColor = .orange
        found.font = .callout.monospaced().bold()
        return AttributedString(line[..<range.lowerBound]) + found + AttributedString(line[range.upperBound...])
    }
}
