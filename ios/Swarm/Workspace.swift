import Foundation
import Observation

/// A session on one of the hosts.
struct SessionRef: Hashable, Codable {
    let host: Host.ID
    let id: String
}

/// The terminals on screen: columns of panes, and what's beside them.
@MainActor @Observable
final class Workspace {
    enum Edge: Hashable { case left, right, up, down }

    enum Side: Hashable {
        case changes(SessionRef)
        /// A page of a development server on the session's host.
        case browser(SessionRef, URL?)

        var ref: SessionRef {
            switch self {
            case .changes(let ref), .browser(let ref, _): ref
            }
        }
    }

    static let most = 4

    private(set) var columns: [[SessionRef]] = [] { didSet { save() } }
    private(set) var focused: SessionRef? { didSet { save() } }
    /// Each column's and each pane's share of the space.
    var widths: [Int: Double] = [:]
    var heights: [SessionRef: Double] = [:]
    var side: Side?
    /// What's typed in one pane goes to all of them.
    var synchronized = false
    var sendToOthers: (SessionRef, Data) -> Void = { _, _ in }

    private let file: URL?

    private struct Saved: Codable {
        var columns: [[SessionRef]]
        var focused: SessionRef?
    }

    init(file: URL? = .applicationSupportDirectory.appending(path: "workspace.json")) {
        self.file = file
        if let file, let data = try? Data(contentsOf: file), let saved = try? JSONDecoder().decode(Saved.self, from: data) {
            columns = saved.columns
            focused = saved.focused.flatMap { f in saved.columns.joined().contains(f) ? f : nil } ?? saved.columns.first?.first
        }
    }

    private func save() {
        guard let file else { return }
        try? FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? JSONEncoder().encode(Saved(columns: columns, focused: focused)).write(to: file, options: [.atomic, .completeFileProtection])
    }

    var panes: [SessionRef] { columns.flatMap { $0 } }
    var isFull: Bool { panes.count >= Self.most }

    /// Shows `ref`: where it already is, or else in place of the focused pane.
    func open(_ ref: SessionRef) {
        if !panes.contains(ref) {
            if let focused, let (c, r) = find(focused) { columns[c][r] = ref } else { columns = [[ref]] }
        }
        focus(ref)
    }

    func focus(_ ref: SessionRef) {
        guard focused != ref else { return }
        focused = ref
        // What's beside the terminal belongs to the session that has the focus.
        if case .changes = side { side = .changes(ref) }
    }

    /// Shows `ref` beside the focused pane, or beside `at`.
    func split(with ref: SessionRef, _ edge: Edge, at: SessionRef? = nil) {
        if panes.contains(ref) {
            // Moved, unless it would be beside itself.
            if ref == at ?? focused { return }
            close(ref)
        }
        guard !isFull, let target = at ?? focused, let (c, r) = find(target) else { return open(ref) }
        switch edge {
        case .left: columns.insert([ref], at: c)
        case .right: columns.insert([ref], at: c + 1)
        case .up: columns[c].insert(ref, at: r)
        case .down: columns[c].insert(ref, at: r + 1)
        }
        widths = [:]
        focus(ref)
    }

    /// Shows these instead of what's there: each one beside or below the one before it.
    func arrange(_ sessions: [(ref: SessionRef, down: Bool)]) {
        guard let first = sessions.first else { return }
        var new = [[first.ref]], last = 0
        for (ref, down) in sessions.dropFirst().prefix(Self.most - 1) {
            if down { new[last].append(ref) } else {
                last += 1
                new.insert([ref], at: last)
            }
        }
        (widths, heights, side, synchronized) = ([:], [:], nil, false)
        columns = new
        focused = first.ref
    }

    func close(_ ref: SessionRef) {
        guard let (c, r) = find(ref) else { return }
        let near = panes.firstIndex(of: ref) ?? 0
        columns[c].remove(at: r)
        if columns[c].isEmpty {
            columns.remove(at: c)
            widths = [:]
        }
        if side?.ref == ref { side = nil }
        if panes.count < 2 { synchronized = false }
        if focused == ref { focused = panes.isEmpty ? nil : panes[min(near, panes.count - 1)] }
    }

    func closeAll(where test: (SessionRef) -> Bool) {
        for ref in panes where test(ref) { close(ref) }
    }

    func step(_ by: Int) {
        guard let focused, let i = panes.firstIndex(of: focused) else { return }
        focus(panes[(i + by + panes.count) % panes.count])
    }

    func toggleChanges() {
        guard let focused else { return }
        if case .changes = side { side = nil } else { side = .changes(focused) }
    }

    func typed(in ref: SessionRef, _ data: Data) {
        if synchronized, panes.contains(ref) { sendToOthers(ref, data) }
    }

    private func find(_ ref: SessionRef) -> (Int, Int)? {
        for (c, column) in columns.enumerated() {
            if let r = column.firstIndex(of: ref) { return (c, r) }
        }
        return nil
    }
}
