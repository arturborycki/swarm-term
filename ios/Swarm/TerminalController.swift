import Foundation
import Observation
import SwiftTerm
import UIKit

/// One session's terminal: the view, and the attachment that feeds it. The view outlives
/// attachments, so after a break it continues from the last output it showed.
@MainActor @Observable
final class TerminalController {
    enum State: Equatable {
        case attaching
        case live
        case ended(String)
    }

    let id: String
    let view: SessionTerminalView
    private(set) var state: State = .attaching

    private var connection: Connection?
    private var terminal: Terminal?
    private var feed: Feed?
    private var shown: UInt64?
    private var size: (cols: UInt16, rows: UInt16)?
    private var resizing: Task<Void, Never>?

    init(id: String) {
        self.id = id
        view = SessionTerminalView(frame: .zero, font: .monospacedSystemFont(ofSize: 14, weight: .regular))
        view.terminalDelegate = self
        view.nativeBackgroundColor = .black
        view.nativeForegroundColor = UIColor(white: 0.9, alpha: 1)
        view.laidOut = { [weak self] cols, rows in self?.laidOut(cols, rows) }
    }

    func attach(to connection: Connection) {
        if case .ended = state { return }
        release()
        self.connection = connection
        attachIfReady()
    }

    /// Lets go of the attachment and remembers where it got to.
    func release() {
        if let feed { shown = feed.stop() ?? shown }
        feed = nil
        terminal?.detach()
        terminal = nil
        connection = nil
        if case .ended = state { return }
        state = .attaching
    }

    /// Attaching sets the session's size, so it waits until the view has one.
    private func attachIfReady() {
        guard let connection, let size, feed == nil else { return }
        let feed = Feed(view: view) { [weak self] feed, reason in
            guard let self, self.feed === feed else { return }
            self.finished(reason)
        }
        self.feed = feed
        Task {
            do {
                let made = try await connection.attach(
                    id: id, cols: size.cols, rows: size.rows, resumeFrom: shown, listener: feed)
                guard self.feed === feed else { return made.detach() }
                terminal = made
                state = .live
                // Laid out differently while attaching.
                if let now = self.size, now != size { made.resize(cols: now.cols, rows: now.rows) }
            } catch {
                guard self.feed === feed else { return }
                finished(.exited(error.localizedDescription))
            }
        }
    }

    private func finished(_ end: Feed.End) {
        switch end {
        case .exited(let why):
            release()
            state = .ended(why)
        case .closed:
            // The connection is gone too; the host attaches again when it's back.
            release()
        }
    }

    private func laidOut(_ cols: Int, _ rows: Int) {
        guard cols > 1, rows > 1, let cols = UInt16(exactly: cols), let rows = UInt16(exactly: rows) else { return }
        if let size, size == (cols, rows) { return }
        size = (cols, rows)
        guard terminal != nil else { return attachIfReady() }
        // The keyboard sliding in or a window being resized passes through many sizes.
        resizing?.cancel()
        resizing = Task {
            try? await Task.sleep(for: .milliseconds(80))
            if !Task.isCancelled { terminal?.resize(cols: cols, rows: rows) }
        }
    }
}

extension TerminalController: TerminalViewDelegate {
    func send(source: TerminalView, data: ArraySlice<UInt8>) {
        terminal?.input(data: Data(data))
    }

    func sizeChanged(source: TerminalView, newCols: Int, newRows: Int) {
        laidOut(newCols, newRows)
    }

    func setTerminalTitle(source: TerminalView, title: String) {}
    func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {}
    func scrolled(source: TerminalView, position: Double) {}
    func rangeChanged(source: TerminalView, startY: Int, endY: Int) {}
    /// Links, and the clipboard for programs on the host, wait until the app can ask first.
    func requestOpenLink(source: TerminalView, request: TerminalLinkRequest) {}
    func clipboardCopy(source: TerminalView, content: Data) {}
    func clipboardRead(source: TerminalView) -> Data? { nil }
}

/// Feeds an attachment's output to the view, on the attachment's thread: it waits while the view
/// parses, so a long replay neither blocks the app nor piles up.
private final class Feed: TerminalListener, @unchecked Sendable {
    enum End {
        case exited(String)
        case closed
    }

    private let view: SessionTerminalView
    private let ended: @MainActor (Feed, End) -> Void
    private let lock = NSLock()
    private var stopped = false
    private var shown: UInt64?

    @MainActor
    init(view: SessionTerminalView, ended: @escaping @MainActor (Feed, End) -> Void) {
        self.view = view
        self.ended = ended
    }

    /// Shows nothing more, and returns the end of what was shown. Waits for a chunk being parsed.
    func stop() -> UInt64? {
        lock.withLock {
            stopped = true
            return shown
        }
    }

    func onReset() {
        lock.withLock {
            if !stopped { view.show(Data("\u{1b}c".utf8), replay: true) }
        }
    }

    func onOutput(data: Data, end: UInt64, replay: Bool) {
        lock.withLock {
            guard !stopped else { return }
            view.show(data, replay: replay)
            shown = end
        }
    }

    func onExited(code: Int32?, signal: Int32?) {
        let why = if let code { "Exited with code \(code)" } else if let signal { "Ended by signal \(signal)" } else { "Ended" }
        Task { @MainActor in ended(self, .exited(why)) }
    }

    func onClosed(reason: String) {
        Task { @MainActor in ended(self, .closed) }
    }
}

/// SwiftTerm's view, without answers to questions in replayed output: the program that asked has
/// had its answer, and a second one would arrive as typing.
final class SessionTerminalView: TerminalView {
    var laidOut: ((Int, Int) -> Void)?

    private let replaying = Flag()

    override func layoutSubviews() {
        super.layoutSubviews()
        guard window != nil, bounds.width > 0, bounds.height > 0 else { return }
        let size = terminalDimensions
        laidOut?(size.cols, size.rows)
    }

    /// Parses `data` before it returns. Any thread, one at a time.
    nonisolated func show(_ data: Data, replay: Bool) {
        replaying.value = replay
        feed(byteArray: [UInt8](data)[...])
        replaying.value = false
    }

    /// The terminal's own answers (typing doesn't come this way), sent while it parses.
    nonisolated override func send(source: SwiftTerm.Terminal, data: ArraySlice<UInt8>) {
        // The session's shim answers status queries itself.
        if replaying.value || data.starts(with: Array("\u{1b}]7501;".utf8)) { return }
        super.send(source: source, data: data)
    }

    private final class Flag: @unchecked Sendable {
        private let lock = NSLock()
        private var on = false
        var value: Bool {
            get { lock.withLock { on } }
            set { lock.withLock { on = newValue } }
        }
    }
}
