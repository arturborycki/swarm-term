import Foundation

/// A link, path or commit on screen, with the letters that choose it.
struct Hint: Equatable {
    enum Kind { case link, path, commit }

    let kind: Kind
    let text: String
    /// Where it starts.
    let row: Int
    let column: Int
    var label = ""

    /// A row on screen: the text of each cell, empty after a wide one.
    struct Row: Equatable {
        let cells: [String]
        /// It continues the row above.
        let wrapped: Bool
    }

    private static let patterns: [(Kind, NSRegularExpression)] = ([
        (.link, #"(?<![\w])(?:https?://[^\s<>"'`│┃|]+|(?:localhost|127\.0\.0\.1):\d{2,5}(?:/[^\s<>"'`│┃|]*)?)"#),
        (.path, #"(?<![\w/.~@+-])(?:(?:~|\.\.?)?/)?\.?[\w@+][\w@+.-]*(?:/[\w@+.-]+)*/?(?::\d+(?::\d+)?)?"#),
        (.commit, #"(?<![\w.-])[0-9a-f]{7,40}(?![\w-])"#),
    ] as [(Kind, String)]).map { ($0.0, try! NSRegularExpression(pattern: $0.1)) }

    /// Everything that can be chosen in `rows`, from the top.
    static func find(in rows: [Row]) -> [Hint] {
        var found: [Hint] = []
        var i = 0
        while i < rows.count {
            // A line that goes on over several rows is one text. Each of its UTF-16 units knows its cell.
            var text = "", cells: [(Int, Int)] = []
            repeat {
                for (c, cell) in rows[i].cells.enumerated() {
                    let blank = cell.isEmpty || cell == "\0"
                    // The second half of a wide character isn't a gap.
                    if blank, c > 0, rows[i].cells[c - 1].unicodeScalars.first.map({ $0.value > 0x1100 }) == true { continue }
                    let shown = blank ? " " : cell
                    text += shown
                    cells += Array(repeating: (i, c), count: shown.utf16.count)
                }
                i += 1
            } while i < rows.count && rows[i].wrapped
            var taken = IndexSet()
            for (kind, pattern) in patterns {
                for match in pattern.matches(in: text, range: NSRange(location: 0, length: text.utf16.count)) {
                    guard !taken.intersects(integersIn: match.range.location..<match.range.upperBound),
                          let range = Range(match.range, in: text) else { continue }
                    let said = trim(String(text[range]), kind)
                    guard isOne(said, kind) else { continue }
                    taken.insert(integersIn: match.range.location..<match.range.upperBound)
                    let (row, column) = cells[match.range.location]
                    found.append(Hint(kind: kind, text: said, row: row, column: column))
                }
            }
        }
        found.sort { ($0.row, $0.column) < ($1.row, $1.column) }
        return labeled(found)
    }

    /// Without what ends the sentence around it.
    private static func trim(_ text: String, _ kind: Kind) -> String {
        var text = text
        while let last = text.last {
            let opening: Character? = switch last {
            case ")": "("
            case "]": "["
            case "}": "{"
            default: nil
            }
            if let opening {
                // Part of it if it was opened in it, as in some links.
                guard text.count(where: { $0 == last }) > text.count(where: { $0 == opening }) else { break }
            } else if !(kind == .commit ? "" : ".,;:!?").contains(last) {
                break
            }
            text.removeLast()
        }
        return text
    }

    private static func isOne(_ text: String, _ kind: Kind) -> Bool {
        switch kind {
        case .link:
            return URL(string: text) != nil
        case .commit:
            // Words and plain numbers aren't commits.
            return text.contains(where: \.isNumber) && text.contains(where: \.isLetter)
        case .path:
            let name = text.split(separator: ":", omittingEmptySubsequences: false)
            let parts = name[0].split(separator: "/")
            guard let last = parts.last, name[0].contains(where: \.isLetter) else { return false }
            if text.hasPrefix("/") || text.hasPrefix("~/") || text.hasPrefix("./") || text.hasPrefix("../") { return text.count > 2 }
            let ending = last.split(separator: ".", omittingEmptySubsequences: false).last.map(String.init) ?? ""
            let hasEnding = last.contains(".") && (1...6).contains(ending.count) && ending.contains(where: \.isLetter)
            // "and/or" isn't a path, nor is "example.com"; a file name alone needs a line number.
            return parts.count > 2 || hasEnding && (parts.count > 1 || name.count > 1)
        }
    }

    /// Letters under the fingers first; two each when one isn't enough, so none begins another.
    static func labeled(_ hints: [Hint]) -> [Hint] {
        let letters = "asdfghjklqwertyuiopzxcvbnm".map(String.init)
        let labels = hints.count <= letters.count ? letters : letters.flatMap { a in letters.map { a + $0 } }
        return zip(hints, labels).map { hint, label in
            var hint = hint
            hint.label = label
            return hint
        }
    }
}
