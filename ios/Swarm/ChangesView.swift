import SwiftUI

/// What an agent did, or what isn't committed in a session's folder, with what to do about it.
struct ChangesView: View {
    let ref: SessionRef
    @Environment(WindowModel.self) private var model
    @State private var changes: Changes?
    @State private var diff: Diff?
    @State private var problem: String?
    @State private var working: String?
    @State private var folded: Set<String> = []

    private var host: HostConnection? { model.host(ref.host) }
    private var session: Session? { model.session(ref) }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider()
            content
            if let changes, changes.canFinish { footer(changes) }
        }
        .task(id: session?.agent?.sinceMs) { await load() }
    }

    private var header: some View {
        HStack(alignment: .top) {
            VStack(alignment: .leading, spacing: 4) {
                Text("Changes").font(.headline)
                if let changes {
                    Text(changes.base.map { "\(changes.branch) against \($0)" } ?? "Since the last commit on \(changes.branch)")
                        .font(.caption).foregroundStyle(.secondary).lineLimit(2)
                    ChangesSummary(changes: changes)
                }
            }
            Spacer()
            Button("Refresh", systemImage: "arrow.clockwise") { Task { await load() } }
            Button("Close", systemImage: "xmark") { model.workspace.side = nil }
        }
        .labelStyle(.iconOnly)
        .padding()
    }

    @ViewBuilder private var content: some View {
        if let problem {
            ContentUnavailableView("Can’t show the changes", systemImage: "exclamationmark.triangle", description: Text(problem))
        } else if let diff {
            if diff.files.isEmpty {
                ContentUnavailableView("No changes", systemImage: "checkmark.circle")
            } else {
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 0, pinnedViews: .sectionHeaders) {
                        ForEach(diff.files, id: \.path) { file in
                            Section {
                                if !folded.contains(file.path) { FileLines(file: file) }
                            } header: {
                                FileHeader(file: file, folded: folded.contains(file.path)) {
                                    if folded.remove(file.path) == nil { folded.insert(file.path) }
                                }
                            }
                        }
                        if diff.cut { Text("There’s more than can be shown here.").font(.callout).foregroundStyle(.secondary).padding() }
                    }
                }
            }
        } else {
            ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func footer(_ changes: Changes) -> some View {
        let busy = session?.running == true && (session?.agent?.state == .working || session?.agent?.state == .blocked)
        return VStack(alignment: .leading, spacing: 8) {
            Divider()
            if let working {
                HStack { ProgressView(); Text(working) }
            } else {
                if busy {
                    Text("The agent is still working.").font(.caption).foregroundStyle(.secondary)
                } else if changes.uncommitted > 0 {
                    Text("Only commits can be merged.").font(.caption).foregroundStyle(.secondary)
                }
                HStack {
                    Button("Discard…", role: .destructive) { askDiscard(changes) }
                    Spacer()
                    if changes.uncommitted > 0, session?.running == true {
                        Button("Ask to Commit") {
                            model.run("Not sent", on: host!) { try await $0.reply(id: ref.id, text: "Commit your changes.") }
                        }
                        .disabled(busy)
                    }
                    Button("Merge…") { askMerge(changes) }
                        .buttonStyle(.borderedProminent)
                        .disabled(busy || changes.uncommitted > 0 || changes.commits == 0 || diff == nil)
                }
                .buttonStyle(.bordered)
            }
        }
        .padding([.horizontal, .bottom])
    }

    private func load() async {
        guard let host else { return }
        do {
            let found = try await host.call { try await $0.changes(id: ref.id) }
            let text = try await host.call { try await $0.diff(id: ref.id) }
            // Together, so that what can be merged is what's shown.
            (changes, diff, problem) = (found, text, nil)
            // A lockfile's thousands of lines shouldn't come first.
            if folded.isEmpty { folded = Set(text.files.filter { $0.lines.count > 600 }.map(\.path)) }
        } catch is CancellationError {
        } catch {
            problem = explain(error)
        }
    }

    private func askMerge(_ changes: Changes) {
        let base = changes.base ?? "the base"
        let commits = changes.commits == 1 ? "1 commit" : "\(changes.commits) commits"
        model.ask(Question(title: "Merge into \(base)?", text: "This merges \(commits) from \(changes.branch) into \(base) in the repository on "
            + "\(host?.host.title ?? "the host"). Then the session ends and its worktree is removed. Nothing is pushed.", action: "Merge") {
            finish("Merging…", "Not merged") {
                let done = try await $0.merge(id: ref.id, head: changes.head)
                return Question(title: "Merged into \(done.into)", text: done.left.map { "Something is left: \($0)" } ?? "\(commits), and the worktree is gone.")
            }
        })
    }

    private func askDiscard(_ changes: Changes) {
        let lost = changes.files == 0 ? "It changed nothing." : "Lost: changes in \(changes.files == 1 ? "1 file" : "\(changes.files) files")"
            + (changes.commits > 0 ? ", \(changes.commits == 1 ? "1 commit" : "\(changes.commits) commits")." : ".")
        model.ask(Question(title: "Discard this agent’s work?", text: "The session ends, and its worktree and branch \(changes.branch) are deleted for good. \(lost)",
                           action: "Discard", role: .destructive) {
            finish("Discarding…", "Not all of it was discarded") {
                try await $0.discard(id: ref.id)
                return nil
            }
        })
    }

    private func finish(_ doing: String, _ failure: String, _ work: @escaping (Connection) async throws -> Question?) {
        guard let host else { return }
        working = doing
        Task {
            do {
                let said = try await host.call(work)
                await host.refresh()
                model.workspace.close(ref)
                model.place = model.workspace.focused.map(Place.session) ?? .agents
                if let said { model.ask(said) }
            } catch {
                model.failed(failure, error)
                await host.refresh()
                await load()
            }
            working = nil
        }
    }
}

private struct FileHeader: View {
    let file: DiffFile
    let folded: Bool
    let toggle: () -> Void

    var body: some View {
        Button(action: toggle) {
            HStack(spacing: 8) {
                Image(systemName: folded ? "chevron.right" : "chevron.down").font(.caption).foregroundStyle(.secondary)
                Image(systemName: mark.0).foregroundStyle(mark.1).accessibilityLabel(mark.2)
                Text(file.oldPath.map { "\($0) → \(file.path)" } ?? file.path).font(.callout.monospaced()).lineLimit(1).truncationMode(.head)
                Spacer()
                if file.added > 0 { Text("+\(file.added)").foregroundStyle(.green) }
                if file.removed > 0 { Text("−\(file.removed)").foregroundStyle(.red) }
            }
            .font(.caption)
            .padding(.horizontal).padding(.vertical, 8)
            .background(.bar)
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
    }

    private var mark: (String, Color, String) {
        switch file.change {
        case .added: ("plus.square", .green, "New")
        case .deleted: ("minus.square", .red, "Deleted")
        case .renamed: ("arrow.right.square", .blue, "Renamed")
        case .modified: ("dot.square", .orange, "Changed")
        }
    }
}

private struct FileLines: View {
    let file: DiffFile

    var body: some View {
        if file.binary {
            Text("Not text").font(.caption).foregroundStyle(.secondary).padding()
        } else {
            ForEach(Array(file.lines.enumerated()), id: \.offset) { _, line in DiffRow(line: line) }
            if file.cut { Text("The rest is left out.").font(.caption).foregroundStyle(.secondary).padding(8) }
        }
    }
}

private struct DiffRow: View {
    let line: DiffLine

    var body: some View {
        if line.kind == .hunk {
            Text(line.text.isEmpty ? "⋯" : "⋯ \(line.text)")
                .font(.caption2.monospaced()).foregroundStyle(.secondary).lineLimit(1)
                .padding(.horizontal).padding(.vertical, 4)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.quaternary.opacity(0.5))
        } else {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text((line.new ?? line.old).map(String.init) ?? "").foregroundStyle(.tertiary).frame(width: 34, alignment: .trailing)
                Text(sign.0).foregroundStyle(sign.1)
                Text(line.text.isEmpty ? " " : line.text).frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
            }
            .font(.system(size: 12, design: .monospaced))
            .padding(.horizontal, 6).padding(.vertical, 1)
            .background(sign.1.opacity(line.kind == .same ? 0 : 0.14))
            .accessibilityElement(children: .combine)
            .accessibilityLabel("\(line.kind == .added ? "Added" : line.kind == .removed ? "Removed" : ""): \(line.text)")
        }
    }

    private var sign: (String, Color) {
        switch line.kind {
        case .added: ("+", .green)
        case .removed: ("−", .red)
        default: (" ", .clear)
        }
    }
}
