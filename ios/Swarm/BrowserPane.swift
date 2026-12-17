import SwiftUI
import WebKit

/// Pages of development servers on the session's host, through the SSH connection. The port is
/// reachable on this iPad's own address only, while this is open.
struct BrowserPane: View {
    let ref: SessionRef
    let url: URL?
    @Environment(WindowModel.self) private var model
    @State private var ports: [PortInfo]?
    @State private var forward: Forward?
    @State private var remote: UInt16 = 0
    @State private var path = "/"
    @State private var page = Page()
    @State private var problem: String?
    @State private var typedPort = ""

    private var host: HostConnection? { model.host(ref.host) }

    var body: some View {
        VStack(spacing: 0) {
            bar
            Divider()
            if let problem {
                ContentUnavailableView("Can’t open the page", systemImage: "exclamationmark.triangle", description: Text(problem))
            } else if forward != nil {
                WebView(page: page)
            } else {
                chooser
            }
        }
        // A new connection needs a new way through.
        .task(id: host?.state == .connected) { await start() }
        .onChange(of: url) { _, _ in Task { await start() } }
        .onDisappear { forward?.close() }
    }

    private var bar: some View {
        HStack(spacing: 14) {
            Button("Back", systemImage: "chevron.left") { page.view.goBack() }.disabled(!page.canGoBack)
            Button("Forward", systemImage: "chevron.right") { page.view.goForward() }.disabled(!page.canGoForward)
            Button("Reload", systemImage: "arrow.clockwise") { page.view.reload() }.disabled(forward == nil)
            if forward != nil {
                HStack(spacing: 0) {
                    Text(verbatim: ":\(remote)").foregroundStyle(.secondary)
                    TextField("/", text: $path).textInputAutocapitalization(.never).autocorrectionDisabled().keyboardType(.URL)
                        .onSubmit { load() }
                }
                .font(.callout.monospaced())
                .padding(6).background(.quaternary, in: .rect(cornerRadius: 8))
                Menu("Ports", systemImage: "list.bullet") {
                    ForEach(ports ?? [], id: \.self) { p in Button("\(String(p.port)) \(p.program)") { Task { await open(p.port, "/") } } }
                    Button("Other Port…") { close() }
                }
            } else {
                Text("Browser").font(.headline)
                Spacer()
            }
            Button("Close", systemImage: "xmark") { model.workspace.side = nil }
        }
        .labelStyle(.iconOnly)
        .padding()
        .onChange(of: page.path) { _, new in path = new }
    }

    private var chooser: some View {
        List {
            Section {
                if let ports {
                    ForEach(ports, id: \.self) { p in
                        Button { Task { await open(p.port, "/") } } label: {
                            LabeledContent { Text(model.host(ref.host)?.sessions.first { $0.id == p.session }?.name ?? "") } label: {
                                Label("\(String(p.port))  \(p.program)", systemImage: "network")
                            }
                        }
                    }
                    if ports.isEmpty { Text("Nothing in a session listens on a port.").foregroundStyle(.secondary) }
                } else {
                    ProgressView()
                }
            } header: { Text("Servers on \(host?.host.title ?? "the host")") }
            Section {
                HStack {
                    TextField("Port", text: $typedPort).keyboardType(.numbersAndPunctuation).onSubmit(openTyped)
                    Button("Open", action: openTyped).disabled(UInt16(typedPort) ?? 0 == 0)
                }
            }
        }
        .refreshable { await list() }
    }

    private func openTyped() {
        if let p = UInt16(typedPort), p > 0 { Task { await open(p, "/") } }
    }

    private func list() async { ports = (try? await host?.call { try await $0.ports() }) ?? [] }

    private func start() async {
        guard host?.state == .connected else { return }
        await list()
        if remote != 0, forward != nil {
            await open(remote, path)
        } else if let url {
            let rest = url.path().isEmpty ? "/" : url.path()
            await open(UInt16(url.port ?? 80), rest + (url.query().map { "?\($0)" } ?? ""))
        }
    }

    private func open(_ port: UInt16, _ path: String) async {
        forward?.close()
        do {
            forward = try await host?.call { try await $0.forward(port: port) }
            (remote, self.path, problem) = (port, path, nil)
            load()
        } catch {
            problem = explain(error)
        }
    }

    private func load() {
        guard let forward, let url = URL(string: "http://localhost:\(forward.localPort())" + (path.hasPrefix("/") ? path : "/" + path)) else { return }
        page.port = Int(forward.localPort())
        page.outside = { url in
            model.ask(Question(title: "Open this link in your browser?", text: url.absoluteString, action: "Open") { UIApplication.shared.open(url) })
        }
        page.view.load(URLRequest(url: url))
    }

    private func close() {
        forward?.close()
        forward = nil
        remote = 0
        Task { await list() }
    }
}

/// The web view, which keeps nothing: cookies and caches go with it.
@MainActor @Observable
private final class Page: NSObject, WKNavigationDelegate, WKUIDelegate {
    @ObservationIgnored let view: WKWebView
    var port = 0
    var outside: (URL) -> Void = { _ in }
    private(set) var canGoBack = false
    private(set) var canGoForward = false
    private(set) var path = "/"

    override init() {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        view = WKWebView(frame: .zero, configuration: config)
        view.isInspectable = true
        super.init()
        view.navigationDelegate = self
        view.uiDelegate = self
    }

    private func isOurs(_ url: URL) -> Bool {
        ["localhost", "127.0.0.1"].contains(url.host() ?? "") && url.port == port || ["about", "blob", "data"].contains(url.scheme)
    }

    func webView(_: WKWebView, decidePolicyFor action: WKNavigationAction) async -> WKNavigationActionPolicy {
        guard let url = action.request.url, action.targetFrame?.isMainFrame != false, !isOurs(url) else { return .allow }
        if ["http", "https"].contains(url.scheme) { outside(url) }
        return .cancel
    }

    func webView(_ view: WKWebView, createWebViewWith _: WKWebViewConfiguration, for action: WKNavigationAction, windowFeatures _: WKWindowFeatures) -> WKWebView? {
        if let url = action.request.url, isOurs(url) { view.load(action.request) }
        return nil
    }

    func webView(_ view: WKWebView, didCommit _: WKNavigation!) { update() }
    func webView(_ view: WKWebView, didFinish _: WKNavigation!) { update() }

    func webView(_ view: WKWebView, didFailProvisionalNavigation _: WKNavigation!, withError error: Error) {
        if (error as NSError).code == NSURLErrorCancelled { return }
        let why = error.localizedDescription.replacingOccurrences(of: "&", with: "&amp;").replacingOccurrences(of: "<", with: "&lt;")
        view.loadHTMLString("<meta name=viewport content='width=device-width'><body style='font:17px -apple-system;padding:2em;color:gray'>\(why)", baseURL: nil)
    }

    private func update() {
        (canGoBack, canGoForward) = (view.canGoBack, view.canGoForward)
        if let url = view.url, isOurs(url), url.scheme == "http" { path = (url.path().isEmpty ? "/" : url.path()) + (url.query().map { "?\($0)" } ?? "") }
    }
}

private struct WebView: UIViewRepresentable {
    let page: Page
    func makeUIView(context: Context) -> WKWebView { page.view }
    func updateUIView(_: WKWebView, context: Context) {}
}
