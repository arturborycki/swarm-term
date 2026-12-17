// Tests of the app's parts that need no screen. ios/scripts/test-swift.sh builds them for this
// Mac, so they need no Simulator.
import Foundation

@MainActor func check(_ what: String, _ ok: Bool, line: Int = #line) {
    if !ok {
        print("main.swift:\(line): \(what)")
        failures += 1
    }
}
@MainActor var failures = 0

let host = UUID()
func ref(_ id: String) -> SessionRef { SessionRef(host: host, id: id) }
let (a, b, c, d, e) = (ref("a"), ref("b"), ref("c"), ref("d"), ref("e"))

@MainActor func panes() {
    let w = Workspace(file: nil)
    w.open(a)
    w.open(b)
    check("opening replaces the focused pane", w.columns == [[b]] && w.focused == b)
    w.split(with: a, .left)
    w.split(with: c, .down, at: b)
    check("splits go where they were asked", w.columns == [[a], [b, c]] && w.focused == c)
    w.open(a)
    check("an open session gets the focus where it is", w.columns == [[a], [b, c]] && w.focused == a)
    w.step(-1)
    check("stepping wraps around", w.focused == c)
    w.split(with: d, .right)
    check("a fourth pane", w.columns == [[a], [b, c], [d]] && w.isFull)
    w.split(with: e, .right)
    check("a full screen replaces instead", w.columns == [[a], [b, c], [e]] && w.focused == e)
    w.split(with: a, .up, at: e)
    check("a session that's shown already moves", w.columns == [[b, c], [a, e]])
    w.split(with: a, .up, at: a)
    check("but not beside itself", w.columns == [[b, c], [a, e]])
}

@MainActor func closing() {
    let w = Workspace(file: nil)
    w.open(a)
    w.split(with: b, .right)
    w.side = .changes(b)
    w.synchronized = true
    w.focus(a)
    check("changes follow the focus", w.side == .changes(a))
    var sent: [SessionRef] = []
    w.sendToOthers = { ref, _ in sent.append(ref) }
    w.typed(in: a, Data())
    w.typed(in: c, Data())
    check("only typing in a pane goes to the others", sent == [a])
    w.close(a)
    check("the neighbor gets the focus", w.columns == [[b]] && w.focused == b)
    check("what belonged to the pane closes with it", w.side == nil && !w.synchronized)
    w.closeAll { $0.host == host }
    check("nothing is left", w.columns.isEmpty && w.focused == nil)
}

@MainActor func layouts() {
    let w = Workspace(file: nil)
    w.open(e)
    w.arrange([(a, false), (b, true), (c, false), (d, true), (e, false)])
    check("a layout's panes go beside or below the one before, as many as fit", w.columns == [[a, b], [c, d]] && w.focused == a)
    w.arrange([])
    check("an empty layout changes nothing", w.panes.count == 4)
}

@MainActor func hints() {
    func row(_ text: String, wrapped: Bool = false) -> Hint.Row { .init(cells: text.map(String.init), wrapped: wrapped) }
    func expect(_ what: String, _ lines: [String], _ wanted: [String], line: Int = #line) {
        let found = Hint.find(in: lines.map { row($0) }).map(\.text)
        check("\(what): \(found)", found == wanted, line: line)
    }
    expect("links lose what's around them", ["see (https://a.b/x_(y)?q=1), or <http://c.d>."], ["https://a.b/x_(y)?q=1", "http://c.d"])
    expect("local servers", ["  Local: localhost:5173/app"], ["localhost:5173/app"])
    expect("paths, with lines", ["--> src/main.rs:12:5", "at ~/x/y.txt, /etc/hosts or ./run", "lib.rs:7: oops"],
           ["src/main.rs:12:5", "~/x/y.txt", "/etc/hosts", "./run", "lib.rs:7"])
    expect("hidden folders", ["in /home/me/.config/swarm and .github/a.yml"], ["/home/me/.config/swarm", ".github/a.yml"])
    expect("commits", ["commit 3f2a9bc4 by x", "1234567 deadbeef 12:30:45"], ["3f2a9bc4"])
    expect("not words, dates or versions", ["and/or 12/17/2026 v1.2.3 example.com key: value 3.14 -rw-r--r--"], [])
    let long = Hint.find(in: [row("x https://a.example/lo"), row("ng/path end", wrapped: true)])
    check("a link over two rows is one", long.map(\.text) == ["https://a.example/long/path"] && long[0].row == 0 && long[0].column == 2)
    let wide = Hint.find(in: [.init(cells: ["\u{65E5}", "", " ", "\0", "/", "e", "t", "c", "/", "a"], wrapped: false)])
    check("wide characters keep their two cells", wide.first?.column == 4 && wide.first?.text == "/etc/a")
    let many = Hint.find(in: (0..<40).map { row("/tmp/f\($0)") })
    check("no label begins another", Set(many.map(\.label)).count == 40 && many.allSatisfy { $0.label.count == 2 })
}

@MainActor func routes() {
    let there = Route.session(host: host, id: "01ABC")
    check("a route survives being a link", Route(there.url) == there && Route(Route.agents.url) == .agents)
    for bad in ["https://agents", "swarm://agents/x", "swarm://session/nobody/01", "swarm://session/\(host)/a%20b", "swarm://session/\(host)", "swarm://approve"] {
        check("not a route: \(bad)", Route(URL(string: bad)!) == nil)
    }
    let seen = Board.Agent(host: host, session: "s", name: "n", hostName: "h", state: .waiting, since: .now)
    let board = Board(sessions: [seen], agents: [seen.id, "gone"], hosts: [host: "h"], at: .now)
    check("what's gone isn't shown", board.shown == [seen] && board.count(.waiting) == 1)
    let again = try? JSONDecoder().decode(Board.self, from: JSONEncoder().encode(board))
    check("a board is read as it was written", again?.shown.map(\.id) == [seen.id] && again?.hosts == board.hosts)
}

@MainActor func notifications() {
    var board = Board(sessions: [.init(host: host, session: "s", name: "parser", hostName: "devbox", state: .working, since: .distantPast)],
                      agents: [], hosts: [host: "devbox"], at: .distantPast)
    let known = board.words(for: .permission, host: host, session: "s")
    check("a notification gets its names on the iPad", known?.title == "parser" && known?.subtitle == "devbox")
    check("a new session has at least its host", board.words(for: .done, host: host, session: "new")?.title == "devbox")
    check("a host that was removed has no name", board.words(for: .done, host: UUID(), session: "s") == nil)
    check("the widget hears it too", board.hear(.permission, host: host, session: "s") && board.count(.waiting) == 1 && board.at > .distantPast)
    check("but not a test", !board.hear(.test, host: host, session: "s"))
    board.hidesNames = true
    check("a locked app gives no names", board.words(for: .permission, host: host, session: "s") == nil)
}

@MainActor func reopening() {
    let file = FileManager.default.temporaryDirectory.appending(path: "swarm-\(UUID()).json")
    defer { try? FileManager.default.removeItem(at: file) }
    let w = Workspace(file: file)
    w.open(a)
    w.split(with: b, .down)
    w.focus(a)
    let again = Workspace(file: file)
    check("the layout returns", again.columns == [[a, b]] && again.focused == a)
    try? Data("{}".utf8).write(to: file)
    check("a broken file is an empty screen", Workspace(file: file).columns.isEmpty)
}

@MainActor func hosts() {
    let old = #"[{"id":"\#(host)","name":"","address":"h","port":22,"user":"u"}]"#
    let read = try? JSONDecoder().decode([Host].self, from: Data(old.utf8))
    check("hosts saved before there was a choice stay connected", read?.first?.keepsConnected == true && read?.first?.title == "h")
}

MainActor.assumeIsolated {
    panes()
    closing()
    reopening()
    layouts()
    hints()
    routes()
    notifications()
    hosts()
    print(failures == 0 ? "ok" : "\(failures) failed")
    exit(failures == 0 ? 0 : 1)
}
