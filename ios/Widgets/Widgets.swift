import ActivityKit
import SwiftUI
import WidgetKit

@main
struct SwarmWidgets: WidgetBundle {
    var body: some Widget {
        AgentsWidget()
        HostActivityWidget()
    }
}

struct AgentsWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: "agents", provider: Provider()) { entry in
            AgentsView(board: entry.board, date: entry.date).containerBackground(.background, for: .widget)
        }
        .configurationDisplayName("Agents")
        .description("Which coding agents wait for you, and what the others do.")
        .supportedFamilies([.systemSmall, .systemMedium, .systemLarge, .accessoryCircular, .accessoryRectangular, .accessoryInline])
    }

    struct Entry: TimelineEntry {
        let date: Date
        let board: Board
    }

    /// The app draws it again whenever something changes. On its own it only gets older.
    struct Provider: TimelineProvider {
        func placeholder(in context: Context) -> Entry { Entry(date: .now, board: .example) }

        func getSnapshot(in context: Context, completion: @escaping (Entry) -> Void) {
            let board = Board.read()
            completion(Entry(date: .now, board: context.isPreview && board.agents.isEmpty ? .example : board))
        }

        func getTimeline(in context: Context, completion: @escaping (Timeline<Entry>) -> Void) {
            let board = Board.read()
            completion(Timeline(entries: [Entry(date: .now, board: board), Entry(date: .now + AgentsView.old, board: board)], policy: .never))
        }
    }
}

extension Board {
    static let example: Board = {
        let host = UUID()
        let agents = [("parser", Agent.State.waiting), ("docs", .working), ("api", .done)].map {
            Agent(host: host, session: $0.0, name: $0.0, hostName: "devbox", state: $0.1, since: .now)
        }
        return Board(sessions: agents, agents: agents.map(\.id), hosts: [host: "devbox"], at: .now)
    }()
}

extension Board.Agent.State {
    /// A shape and a color, never color alone; as in the app.
    var mark: (symbol: String, color: Color, text: String) {
        switch self {
        case .waiting: ("exclamationmark.circle.fill", .orange, "Waiting for you")
        case .working: ("circle.lefthalf.filled", .blue, "Working")
        case .done: ("checkmark.circle.fill", .green, "Done")
        case .failed: ("xmark.octagon.fill", .red, "Failed")
        case .idle: ("circle.fill", .secondary, "Idle")
        }
    }
}

struct AgentsView: View {
    /// After this long, what it shows may well be over.
    static let old = 30.0 * 60

    let board: Board
    let date: Date
    @Environment(\.widgetFamily) private var family

    private var waiting: Int { board.count(.waiting) }
    private var working: Int { board.count(.working) }
    private var summary: String { waiting > 0 ? "\(waiting) waiting" : working > 0 ? "\(working) working" : "No agent waits" }
    private var isOld: Bool { date.timeIntervalSince(board.at) >= Self.old - 1 }

    var body: some View {
        switch family {
        case .accessoryInline:
            Label(summary, systemImage: waiting > 0 ? "exclamationmark.circle.fill" : "terminal").widgetURL(Route.agents.url)
        case .accessoryCircular:
            VStack(spacing: 0) {
                Image(systemName: waiting > 0 ? "exclamationmark.circle.fill" : "terminal")
                Text("\(waiting > 0 ? waiting : working)").font(.title2.bold())
            }
            .accessibilityElement(children: .ignore).accessibilityLabel(summary)
            .widgetURL(Route.agents.url)
        case .accessoryRectangular:
            VStack(alignment: .leading) {
                Label(summary, systemImage: waiting > 0 ? "exclamationmark.circle.fill" : "terminal").font(.headline)
                ForEach(board.shown.prefix(2)) { Text($0.name).privacySensitive().lineLimit(1) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .widgetURL(Route.agents.url)
        default: home
        }
    }

    private var home: some View {
        let rows = family == .systemLarge ? 8 : 3
        return VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline) {
                Text("\(waiting)").font(.system(size: 34, weight: .bold, design: .rounded)).foregroundStyle(waiting > 0 ? .orange : .secondary)
                Text("waiting").font(.subheadline)
                Spacer(minLength: 0)
                if family != .systemSmall, working > 0 { Text("\(working) working").font(.subheadline).foregroundStyle(.secondary) }
            }
            if board.agents.isEmpty { Text("No agents").font(.footnote).foregroundStyle(.secondary) }
            ForEach(board.shown.prefix(rows)) { agent in
                Link(destination: Route.session(host: agent.host, id: agent.session).url) {
                    HStack(spacing: 5) {
                        Image(systemName: agent.state.mark.symbol).foregroundStyle(agent.state.mark.color).accessibilityLabel(agent.state.mark.text)
                        Text(agent.name).lineLimit(1)
                        if family != .systemSmall {
                            Spacer(minLength: 4)
                            Text(agent.hostName).foregroundStyle(.secondary).lineLimit(1)
                        }
                    }
                    .font(.footnote).privacySensitive()
                }
            }
            Spacer(minLength: 0)
            if isOld, board.at > .distantPast {
                Text("As of \(board.at, format: .dateTime.hour().minute())").font(.caption2).foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .widgetURL(Route.agents.url)
    }
}

struct HostActivityWidget: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: HostActivity.self) { context in
            HStack(spacing: 16) {
                Image(systemName: context.state.waiting > 0 ? "exclamationmark.circle.fill" : "terminal").font(.title)
                    .foregroundStyle(context.state.waiting > 0 ? .orange : .secondary).accessibilityHidden(true)
                VStack(alignment: .leading) {
                    Text(context.state.headline).font(.headline)
                    Text(context.isStale ? "\(context.attributes.name) · not up to date" : context.attributes.name)
                        .font(.subheadline).foregroundStyle(.secondary).privacySensitive()
                }
                Spacer()
                Numbers(state: context.state)
            }
            .padding()
            .widgetURL(Route.agents.url)
        } dynamicIsland: { context in
            // For an iPhone version; iPads have none.
            DynamicIsland {
                DynamicIslandExpandedRegion(.leading) { Text(context.attributes.name) }
                DynamicIslandExpandedRegion(.trailing) { Numbers(state: context.state) }
                DynamicIslandExpandedRegion(.bottom) { Text(context.state.headline) }
            } compactLeading: {
                Image(systemName: "terminal")
            } compactTrailing: {
                Text("\(context.state.waiting > 0 ? context.state.waiting : context.state.working)").foregroundStyle(context.state.waiting > 0 ? .orange : .primary)
            } minimal: {
                Text("\(context.state.waiting)")
            }
            .widgetURL(Route.agents.url)
        }
    }

    private struct Numbers: View {
        let state: HostActivity.ContentState
        var body: some View {
            HStack(spacing: 10) {
                part(state.waiting, .waiting)
                part(state.working, .working)
                part(state.done, .done)
            }
            .font(.headline)
        }

        @ViewBuilder private func part(_ count: Int, _ kind: Board.Agent.State) -> some View {
            if count > 0 {
                Label("\(count)", systemImage: kind.mark.symbol).foregroundStyle(kind.mark.color).labelStyle(.titleAndIcon)
                    .accessibilityLabel("\(kind.mark.text): \(count)")
            }
        }
    }
}

private extension HostActivity.ContentState {
    var headline: String {
        waiting > 0 ? (waiting == 1 ? "An agent is waiting for you" : "\(waiting) agents are waiting for you")
            : working > 0 ? (working == 1 ? "An agent is working" : "\(working) agents are working") : "The agents are done"
    }
}
