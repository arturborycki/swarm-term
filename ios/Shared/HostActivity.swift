import ActivityKit
import Foundation

/// A Live Activity: how a host's agents are doing. The host keeps it up to date through the relay
/// while the app is suspended, with these numbers and nothing else.
struct HostActivity: ActivityAttributes {
    struct ContentState: Codable, Hashable {
        var waiting: Int
        var working: Int
        var done: Int
    }

    let host: UUID
    let name: String
}
