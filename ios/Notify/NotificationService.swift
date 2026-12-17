import UserNotifications
import WidgetKit

/// Puts names into a notification before it's shown. It arrives with ids only; what they're called
/// never leaves the iPad.
final class NotificationService: UNNotificationServiceExtension {
    override func didReceive(_ request: UNNotificationRequest, withContentHandler show: @escaping (UNNotificationContent) -> Void) {
        let info = request.content.userInfo
        guard let content = request.content.mutableCopy() as? UNMutableNotificationContent,
              let host = (info["host"] as? String).flatMap(UUID.init),
              let session = info["session"] as? String, let news = (info["kind"] as? String).flatMap(News.init) else { return show(request.content) }
        var board = Board.read()
        if let words = board.words(for: news, host: host, session: session) {
            (content.title, content.subtitle, content.body) = (words.title, words.subtitle, news.text)
        }
        // The widget can be as new as the notification.
        if board.hear(news, host: host, session: session) {
            board.write()
            WidgetCenter.shared.reloadAllTimelines()
        }
        show(content)
    }
}
