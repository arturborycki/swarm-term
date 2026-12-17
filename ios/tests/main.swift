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
    hosts()
    print(failures == 0 ? "ok" : "\(failures) failed")
    exit(failures == 0 ? 0 : 1)
}
