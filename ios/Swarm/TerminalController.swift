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

    let ref: SessionRef
    let view: SessionTerminalView
    private(set) var state: State = .attaching
    /// Only looking: the session keeps its size, and nothing is typed.
    var watching = false {
        didSet { if watching != oldValue, let connection, terminal != nil { attach(to: connection) } }
    }
    /// The search bar, and the box for writing a message, are open.
    var finding = false
    var composing = false
    /// What can be chosen on screen by its letters, while that's on.
    private(set) var hints: [Hint]?
    /// The window it's shown in. The view can be in one at a time.
    var window: UUID?
    /// Files on their way to the host.
    private(set) var uploads = 0

    // Not observed: the view's own update reads and changes these.
    @ObservationIgnored private weak var host: HostConnection?
    private let settings: Settings
    @ObservationIgnored private var connection: Connection?
    @ObservationIgnored private var terminal: Terminal?
    @ObservationIgnored private var feed: Feed?
    @ObservationIgnored private var shown: UInt64?
    @ObservationIgnored private var size: (cols: UInt16, rows: UInt16)?
    @ObservationIgnored private var resizing: Task<Void, Never>?
    @ObservationIgnored private var applied: (theme: Theme, size: Double)?
    @ObservationIgnored private var pinched = 0.0

    init(ref: SessionRef, settings: Settings, host: HostConnection) {
        self.ref = ref
        self.settings = settings
        self.host = host
        view = SessionTerminalView(frame: .zero, font: .monospacedSystemFont(ofSize: settings.fontSize, weight: .regular))
        view.terminalDelegate = self
        view.laidOut = { [weak self] cols, rows in self?.laidOut(cols, rows) }
        view.answered = { [weak self] data in self?.terminal?.input(data: data) }
        view.pastedImages = { [weak self] images in self?.send(images) }
        view.addGestureRecognizer(UIPinchGestureRecognizer(target: self, action: #selector(pinch)))
        show(theme: settings.theme, size: settings.fontSize)
    }

    /// Dresses the view as the settings say.
    func show(theme: Theme, size: Double) {
        if applied?.theme != theme { theme.apply(to: view) }
        if applied?.size != size { view.font = .monospacedSystemFont(ofSize: size, weight: .regular) }
        applied = (theme, size)
    }

    @objc private func pinch(_ gesture: UIPinchGestureRecognizer) {
        if gesture.state == .began { pinched = settings.fontSize }
        if gesture.state == .changed { settings.fontSize = pinched * gesture.scale }
    }

    // MARK: Doing things with it

    private func ask(_ question: Question) { host?.ask(ref, question) }

    func type(_ data: Data) {
        if !watching { terminal?.input(data: data) }
    }

    /// Shows the prompt before or after what's on screen. Needs a shell that marks its prompts.
    func jump(up: Bool) {
        if let row = up ? view.previousSemanticPromptRow() : view.nextSemanticPromptRow() {
            view.scrollTo(row: row)
        } else if !up {
            view.scroll(toPosition: 1)
        }
    }

    var hasPrompts: Bool { view.semanticCommandOutputRows() != nil || view.previousSemanticPromptRow() != nil }

    func copyLastOutput() {
        guard view.selectSemanticCommandOutput(), let text = view.getSelection() else {
            ask(Question(title: "Nothing to copy", text: "The shell hasn’t marked any command’s output here. Swarm’s shell integration does that."))
            return
        }
        UIPasteboard.general.string = text
        view.selectNone()
    }

    /// Puts files on the host and types their paths, as a drop on a terminal does.
    func send(_ files: [Upload]) {
        guard let host, !watching else { return }
        uploads += files.count
        Task {
            for file in files {
                do {
                    let path = try await host.call { try await $0.upload(data: file.data, ending: file.ending) }
                    view.pasteText(path.forShell + " ")
                } catch {
                    ask(Question(title: "The file wasn’t sent", text: explain(error)))
                }
                uploads -= 1
            }
        }
    }

    // MARK: Hints

    /// Finds what's on screen now: output goes on while the letters are shown.
    func showHints() {
        let rows = view.terminalContentSnapshot(region: .viewport)?.rows ?? []
        let now = Hint.find(in: rows.map { Hint.Row(cells: $0.cells.map(\.text), wrapped: $0.isWrapped) })
        if now != hints { hints = now }
    }

    func hideHints() { hints = nil }

    /// The size of a character on screen.
    var cell: CGSize {
        let (all, grid) = (view.getOptimalFrameSize(), view.terminalDimensions)
        return CGSize(width: all.width / Double(max(grid.cols, 1)), height: all.height / Double(max(grid.rows, 1)))
    }

    /// Opens a link, after asking. The files and commits are on the host, so those are copied.
    func choose(_ hint: Hint, copy: Bool) {
        hideHints()
        if hint.kind == .link, !copy { open(link: hint.text) } else { UIPasteboard.general.string = hint.text }
    }

    // MARK: Attaching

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
                    id: ref.id, cols: size.cols, rows: size.rows, resumeFrom: shown, watch: watching, listener: feed)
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
        let data = Data(data)
        type(data)
        host?.typed(ref, data)
    }

    func sizeChanged(source: TerminalView, newCols: Int, newRows: Int) {
        laidOut(newCols, newRows)
    }

    func setTerminalTitle(source: TerminalView, title: String) {}
    func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {}
    func scrolled(source: TerminalView, position: Double) {}
    func rangeChanged(source: TerminalView, startY: Int, endY: Int) {}

    /// A link's text can say one thing and lead to another, so its address is shown first.
    func requestOpenLink(source: TerminalView, request: TerminalLinkRequest) { open(link: request.link) }

    private func open(link: String) {
        var text = link
        if !text.contains("://"), text.hasPrefix("localhost:") || text.hasPrefix("127.0.0.1:") { text = "http://" + text }
        guard let url = URL(string: text), let scheme = url.scheme?.lowercased(), ["http", "https"].contains(scheme), let name = url.host() else { return }
        if ["localhost", "127.0.0.1", "0.0.0.0", "::1"].contains(name), scheme == "http" {
            // The host's own, so it opens beside the terminal.
            host?.openLocal(ref, url)
            return
        }
        ask(Question(title: "Open this link?", text: url.absoluteString, action: "Open") { UIApplication.shared.open(url) })
    }

    /// A program on the host wants to put text on the clipboard (OSC 52).
    func clipboardCopy(source: TerminalView, content: Data) {
        guard !view.isReplaying, let text = String(data: content, encoding: .utf8), !text.isEmpty else { return }
        let start = text.count > 300 ? text.prefix(300) + "…" : text[...]
        ask(Question(title: "Copy this from the session?", text: String(start), action: "Copy") { UIPasteboard.general.string = text })
    }

    /// Never given out: it may hold a password.
    func clipboardRead(source: TerminalView) -> Data? { nil }
}

extension String {
    /// A path as a shell takes it.
    var forShell: String {
        let plain = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "/._-+@:,=%"))
        return unicodeScalars.allSatisfy { plain.contains($0) } ? self : "'" + replacingOccurrences(of: "'", with: "'\\''") + "'"
    }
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
    /// The terminal's own answer to a program, which isn't typing.
    var answered: (@MainActor (Data) -> Void)?
    var pastedImages: (([Upload]) -> Void)?

    private let replaying = Flag()

    override func layoutSubviews() {
        super.layoutSubviews()
        guard window != nil, bounds.width > 0, bounds.height > 0 else { return }
        let size = terminalDimensions
        laidOut?(size.cols, size.rows)
    }

    /// Parses `data` before it returns. Any thread but the main one, one at a time.
    nonisolated func show(_ data: Data, replay: Bool) {
        replaying.value = replay
        // Requests reach the main queue in order, so those of a replay arrive between these two.
        if replay { DispatchQueue.main.async { self.replaysOnMain += 1 } }
        feed(byteArray: [UInt8](data)[...])
        if replay { DispatchQueue.main.async { self.replaysOnMain -= 1 } }
        replaying.value = false
    }

    /// Whether what the delegate is told now comes from history: it was asked or done long ago.
    var isReplaying: Bool { replaysOnMain > 0 }
    private var replaysOnMain = 0

    nonisolated override func bell(source: SwiftTerm.Terminal) {
        if !replaying.value { super.bell(source: source) }
    }

    nonisolated override func send(source: SwiftTerm.Terminal, data: ArraySlice<UInt8>) {
        // Pasted text comes this way too, on the main thread; answers are given while parsing.
        if Thread.isMainThread { return super.send(source: source, data: data) }
        // The session's shim answers status queries itself.
        if replaying.value || data.starts(with: Array("\u{1b}]7501;".utf8)) { return }
        let data = Data(data)
        Task { @MainActor in answered?(data) }
    }

    override func paste(_ sender: Any?) {
        // Text first: a copied web page often has both.
        if !UIPasteboard.general.hasStrings, let images = UIPasteboard.general.images, !images.isEmpty {
            pastedImages?(images.compactMap(Upload.init(image:)))
        } else {
            super.paste(sender)
        }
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
