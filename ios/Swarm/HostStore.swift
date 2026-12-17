import Foundation
import Observation

struct Host: Codable, Identifiable, Hashable {
    var id = UUID()
    var name = ""
    var address = ""
    var port: UInt16 = 22
    var user = ""
    /// The key the user trusted, as an OpenSSH public key line.
    var trustedKey: String?
    /// Connect whenever the app is open. Missing in files from before there was a choice.
    var connects: Bool?

    var keepsConnected: Bool {
        get { connects ?? true }
        set { connects = newValue }
    }
    var title: String { name.isEmpty ? address : name }
    var detail: String { "\(user)@\(address)" + (port == 22 ? "" : ":\(port)") }
}

/// The hosts, in a file in the app's own folder. No secrets: the device key is in the Keychain.
@MainActor @Observable
final class HostStore {
    private(set) var hosts: [Host] = []

    private let file = URL.applicationSupportDirectory.appending(path: "hosts.json")
    /// There are hosts, but they couldn't be read: iPadOS may start the app while the iPad is locked.
    private(set) var isUnread = false

    init() { read() }

    func read() {
        isUnread = false
        guard FileManager.default.fileExists(atPath: file.path) else { return }
        guard let data = try? Data(contentsOf: file) else { return isUnread = true }
        if let saved = try? JSONDecoder().decode([Host].self, from: data) { hosts = saved }
    }

    func save(_ host: Host) {
        if isUnread { read() }
        if let i = hosts.firstIndex(where: { $0.id == host.id }) {
            hosts[i] = host
        } else {
            hosts.append(host)
        }
        write()
    }

    func remove(_ host: Host) {
        hosts.removeAll { $0.id == host.id }
        write()
    }

    private func write() {
        // Not over hosts that can't be read now.
        if isUnread { return }
        try? FileManager.default.createDirectory(at: .applicationSupportDirectory, withIntermediateDirectories: true)
        try? JSONEncoder().encode(hosts).write(to: file, options: [.atomic, .completeFileProtection])
    }
}
