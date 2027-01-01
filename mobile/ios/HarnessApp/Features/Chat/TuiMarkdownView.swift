import SwiftUI
import UIKit

enum TuiCalloutTone: String, Equatable, Sendable {
    case note, tip, important, warning, caution

    var label: String {
        switch self {
        case .note: "NOTE"
        case .tip: "TIP"
        case .important: "IMPORTANT"
        case .warning: "WARNING"
        case .caution: "CAUTION"
        }
    }

    func color(in palette: TuiPalette) -> Color {
        switch self {
        case .note: palette.blue
        case .tip: palette.green
        case .important: palette.magenta
        case .warning: palette.yellow
        case .caution: palette.red
        }
    }
}

enum TuiMarkdownBlock: Equatable, Sendable {
    case heading(level: Int, text: String)
    case codeBlock(lang: String, code: String)
    case table(headers: [String], rows: [[String]])
    case callout(tone: TuiCalloutTone, lines: [String])
    case blockquote(lines: [String])
    case listItem(indent: Int, bullet: String, checked: Bool?, text: String)
    case horizontalRule
    case paragraph(String)
}

enum TuiMarkdownParser {
    static func parse(_ markdown: String) -> [TuiMarkdownBlock] {
        let rawLines = markdown.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        var blocks: [TuiMarkdownBlock] = []
        var i = 0

        while i < rawLines.count {
            let line = rawLines[i]
            let trimmed = line.trimmingCharacters(in: .whitespaces)

            if trimmed.isEmpty {
                i += 1
                continue
            }

            // Fenced code block (``` or ~~~)
            if let (fenceChar, fenceLen, lang) = parseOpeningFence(trimmed) {
                var codeLines: [String] = []
                i += 1
                while i < rawLines.count {
                    let candidate = rawLines[i].trimmingCharacters(in: .whitespaces)
                    if isClosingFence(candidate, char: fenceChar, minLen: fenceLen) {
                        i += 1
                        break
                    }
                    codeLines.append(rawLines[i])
                    i += 1
                }
                blocks.append(.codeBlock(lang: lang, code: codeLines.joined(separator: "\n")))
                continue
            }

            // Markdown table
            if i + 1 < rawLines.count && isTableRow(trimmed) && isTableSeparator(rawLines[i + 1].trimmingCharacters(in: .whitespaces)) {
                let headers = splitTableRow(trimmed)
                i += 2
                var rows: [[String]] = []
                while i < rawLines.count {
                    let rowTrimmed = rawLines[i].trimmingCharacters(in: .whitespaces)
                    if rowTrimmed.isEmpty || !isTableRow(rowTrimmed) {
                        break
                    }
                    rows.append(splitTableRow(rowTrimmed))
                    i += 1
                }
                blocks.append(.table(headers: headers, rows: rows))
                continue
            }

            // ATX Heading (# .. ######)
            if let (level, text) = parseHeading(trimmed) {
                blocks.append(.heading(level: level, text: text))
                i += 1
                continue
            }

            // Horizontal rule
            if isHorizontalRule(trimmed) {
                blocks.append(.horizontalRule)
                i += 1
                continue
            }

            // Blockquote / GitHub callout
            if trimmed.hasPrefix(">") {
                var quoteLines: [String] = []
                while i < rawLines.count {
                    let qt = rawLines[i].trimmingCharacters(in: .whitespaces)
                    guard qt.hasPrefix(">") else { break }
                    var content = String(qt.dropFirst())
                    if content.hasPrefix(" ") { content = String(content.dropFirst()) }
                    quoteLines.append(content)
                    i += 1
                }
                if let first = quoteLines.first, let tone = parseCalloutTone(first) {
                    let body = Array(quoteLines.dropFirst())
                    blocks.append(.callout(tone: tone, lines: body))
                } else {
                    blocks.append(.blockquote(lines: quoteLines))
                }
                continue
            }

            // List item (bullet, checkbox, or ordered)
            if let item = parseListItem(line) {
                blocks.append(item)
                i += 1
                continue
            }

            // Paragraph (accumulate consecutive plain lines)
            var paraLines: [String] = [line]
            i += 1
            while i < rawLines.count {
                let next = rawLines[i]
                let nt = next.trimmingCharacters(in: .whitespaces)
                if nt.isEmpty
                    || parseOpeningFence(nt) != nil
                    || parseHeading(nt) != nil
                    || isHorizontalRule(nt)
                    || nt.hasPrefix(">")
                    || parseListItem(next) != nil
                    || (i + 1 < rawLines.count && isTableRow(nt) && isTableSeparator(rawLines[i + 1].trimmingCharacters(in: .whitespaces)))
                {
                    break
                }
                paraLines.append(next)
                i += 1
            }
            blocks.append(.paragraph(paraLines.joined(separator: "\n")))
        }

        return blocks
    }

    private static func parseOpeningFence(_ trimmed: String) -> (Character, Int, String)? {
        guard let first = trimmed.first, first == "`" || first == "~" else { return nil }
        let count = trimmed.prefix(while: { $0 == first }).count
        guard count >= 3 else { return nil }
        let rest = String(trimmed.dropFirst(count)).trimmingCharacters(in: .whitespaces)
        if first == "`" && rest.contains("`") { return nil }
        let lang = rest.split(separator: " ").first.map(String.init) ?? ""
        return (first, count, lang)
    }

    private static func isClosingFence(_ trimmed: String, char: Character, minLen: Int) -> Bool {
        let count = trimmed.prefix(while: { $0 == char }).count
        return count >= minLen && trimmed.dropFirst(count).trimmingCharacters(in: .whitespaces).isEmpty
    }

    private static func parseHeading(_ trimmed: String) -> (Int, String)? {
        let hashes = trimmed.prefix(while: { $0 == "#" }).count
        guard (1...6).contains(hashes) else { return nil }
        let rest = trimmed.dropFirst(hashes)
        guard rest.first == " " else { return nil }
        return (hashes, rest.trimmingCharacters(in: .whitespaces))
    }

    private static func isHorizontalRule(_ trimmed: String) -> Bool {
        let stripped = trimmed.filter { !$0.isWhitespace }
        guard stripped.count >= 3, let first = stripped.first else { return false }
        return (first == "-" || first == "*" || first == "_") && stripped.allSatisfy { $0 == first }
    }

    private static func parseCalloutTone(_ line: String) -> TuiCalloutTone? {
        let upper = line.trimmingCharacters(in: .whitespaces).uppercased()
        switch upper {
        case "[!NOTE]": return .note
        case "[!TIP]": return .tip
        case "[!IMPORTANT]": return .important
        case "[!WARNING]": return .warning
        case "[!CAUTION]": return .caution
        default: return nil
        }
    }

    private static func parseListItem(_ line: String) -> TuiMarkdownBlock? {
        let indent = line.prefix(while: { $0 == " " || $0 == "\t" }).count
        let rest = String(line.dropFirst(indent))

        if rest.hasPrefix("- ") || rest.hasPrefix("* ") || rest.hasPrefix("+ ") {
            let content = String(rest.dropFirst(2))
            if content.hasPrefix("[x] ") || content.hasPrefix("[X] ") {
                return .listItem(indent: indent / 2, bullet: "☑", checked: true, text: String(content.dropFirst(4)))
            }
            if content.hasPrefix("[ ] ") {
                return .listItem(indent: indent / 2, bullet: "☐", checked: false, text: String(content.dropFirst(4)))
            }
            return .listItem(indent: indent / 2, bullet: "•", checked: nil, text: content)
        }

        let digits = rest.prefix(while: { $0.isNumber })
        if !digits.isEmpty {
            let after = rest.dropFirst(digits.count)
            if after.hasPrefix(". ") || after.hasPrefix(") ") {
                let content = String(after.dropFirst(2))
                return .listItem(indent: indent / 2, bullet: "\(digits).", checked: nil, text: content)
            }
        }
        return nil
    }

    private static func isTableRow(_ trimmed: String) -> Bool {
        trimmed.contains("|") && trimmed.filter({ $0 == "|" }).count >= 2
    }

    private static func isTableSeparator(_ trimmed: String) -> Bool {
        guard trimmed.contains("|") else { return false }
        let cells = splitTableRow(trimmed)
        guard !cells.isEmpty else { return false }
        return cells.allSatisfy { cell in
            let s = cell.trimmingCharacters(in: .whitespaces)
            return s.count >= 3 && s.allSatisfy { $0 == "-" || $0 == ":" }
        }
    }

    private static func splitTableRow(_ trimmed: String) -> [String] {
        var s = trimmed
        if s.hasPrefix("|") { s.removeFirst() }
        if s.hasSuffix("|") { s.removeLast() }
        return s.split(separator: "|", omittingEmptySubsequences: false)
            .map { $0.trimmingCharacters(in: .whitespaces) }
    }
}

struct TuiMarkdownView: View {
    let text: String
    let palette: TuiPalette

    var body: some View {
        let blocks = TuiMarkdownParser.parse(text)
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(blocks.enumerated()), id: \.offset) { _, block in
                blockView(block)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder
    private func blockView(_ block: TuiMarkdownBlock) -> some View {
        switch block {
        case .heading(let level, let title):
            HStack(spacing: 6) {
                Text(String(repeating: "#", count: level))
                    .font(.system(.caption, design: .monospaced).bold())
                    .foregroundStyle(palette.headingForeground(level: level).opacity(0.7))
                inlineMarkdownText(title)
                    .font(.system(level <= 2 ? .subheadline : .footnote, design: .monospaced).bold())
                    .foregroundStyle(palette.headingForeground(level: level))
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .background(palette.headingBackground(level: level))
            .clipShape(RoundedRectangle(cornerRadius: 4))

        case .codeBlock(let lang, let code):
            TuiCodeBlockView(lang: lang, code: code, palette: palette)

        case .table(let headers, let rows):
            TuiTableView(headers: headers, rows: rows, palette: palette)

        case .callout(let tone, let lines):
            let toneColor = tone.color(in: palette)
            HStack(alignment: .top, spacing: 8) {
                Rectangle()
                    .fill(toneColor)
                    .frame(width: 3)
                VStack(alignment: .leading, spacing: 4) {
                    Text(tone.label)
                        .font(.system(.caption2, design: .monospaced).bold())
                        .foregroundStyle(toneColor)
                    if !lines.isEmpty {
                        inlineMarkdownText(lines.joined(separator: "\n"))
                            .font(.system(.footnote, design: .monospaced))
                    }
                }
                .padding(.vertical, 4)
            }
            .padding(.horizontal, 8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(toneColor.opacity(0.08))
            .clipShape(RoundedRectangle(cornerRadius: 4))

        case .blockquote(let lines):
            HStack(alignment: .top, spacing: 8) {
                Rectangle()
                    .fill(palette.mutedFg.opacity(0.5))
                    .frame(width: 2)
                inlineMarkdownText(lines.joined(separator: "\n"))
                    .font(.system(.footnote, design: .monospaced))
                    .foregroundStyle(palette.mutedFg)
            }
            .padding(.leading, 4)

        case .listItem(let indent, let bullet, let checked, let content):
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(bullet)
                    .font(.system(.footnote, design: .monospaced).bold())
                    .foregroundStyle(checked == true ? palette.green : palette.cyan)
                inlineMarkdownText(content)
                    .font(.system(.footnote, design: .monospaced))
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .padding(.leading, CGFloat(indent) * 14)

        case .horizontalRule:
            Rectangle()
                .fill(palette.borderColor)
                .frame(height: 1)
                .padding(.vertical, 4)

        case .paragraph(let body):
            inlineMarkdownText(body)
                .font(.system(.footnote, design: .monospaced))
                .textSelection(.enabled)
        }
    }

    private func inlineMarkdownText(_ raw: String) -> Text {
        if let attr = try? AttributedString(
            markdown: raw,
            options: AttributedString.MarkdownParsingOptions(
                interpretedSyntax: .inlineOnlyPreservingWhitespace
            )
        ) {
            return Text(attr)
        }
        return Text(raw)
    }
}

private struct TuiCodeBlockView: View {
    let lang: String
    let code: String
    let palette: TuiPalette
    @State private var copied = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text(lang.isEmpty ? "code" : lang)
                    .font(.system(.caption2, design: .monospaced).bold())
                    .foregroundStyle(palette.cyan)
                Spacer()
                Button {
                    UIPasteboard.general.string = code
                    copied = true
                    Task {
                        try? await Task.sleep(nanoseconds: 1_500_000_000)
                        copied = false
                    }
                } label: {
                    Label(copied ? "Copied" : "Copy", systemImage: copied ? "checkmark" : "doc.on.doc")
                        .font(.system(.caption2, design: .monospaced))
                        .foregroundStyle(copied ? palette.green : palette.mutedFg)
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .background(palette.inlineCodeBg)

            ScrollView(.horizontal, showsIndicators: false) {
                if lang.lowercased() == "diff" {
                    VStack(alignment: .leading, spacing: 1) {
                        ForEach(Array(code.split(separator: "\n", omittingEmptySubsequences: false).enumerated()), id: \.offset) { _, line in
                            let s = String(line)
                            Text(s.isEmpty ? " " : s)
                                .font(.system(.caption, design: .monospaced))
                                .foregroundStyle(diffColor(for: s))
                                .textSelection(.enabled)
                        }
                    }
                    .padding(10)
                } else {
                    Text(code)
                        .font(.system(.caption, design: .monospaced))
                        .textSelection(.enabled)
                        .padding(10)
                }
            }
        }
        .background(palette.codeBg)
        .clipShape(RoundedRectangle(cornerRadius: 6))
        .overlay(
            RoundedRectangle(cornerRadius: 6)
                .stroke(palette.borderColor, lineWidth: 1)
        )
    }

    private func diffColor(for line: String) -> Color {
        if line.hasPrefix("+++") || line.hasPrefix("---") {
            return palette.mutedFg
        }
        if line.hasPrefix("+") {
            return palette.green
        }
        if line.hasPrefix("-") {
            return palette.red
        }
        if line.hasPrefix("@@") {
            return palette.cyan
        }
        return .primary
    }
}

private struct TuiTableView: View {
    let headers: [String]
    let rows: [[String]]
    let palette: TuiPalette

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            VStack(alignment: .leading, spacing: 0) {
                HStack(spacing: 0) {
                    ForEach(Array(headers.enumerated()), id: \.offset) { idx, h in
                        Text(h)
                            .font(.system(.caption, design: .monospaced).bold())
                            .foregroundStyle(palette.cyan)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 6)
                            .frame(minWidth: 80, alignment: .leading)
                        if idx + 1 < headers.count {
                            Rectangle().fill(palette.borderColor).frame(width: 1)
                        }
                    }
                }
                .background(palette.inlineCodeBg)

                Rectangle().fill(palette.borderColor).frame(height: 1)

                ForEach(Array(rows.enumerated()), id: \.offset) { rIdx, row in
                    HStack(spacing: 0) {
                        ForEach(Array(headers.indices), id: \.self) { cIdx in
                            let val = cIdx < row.count ? row[cIdx] : ""
                            Text(val)
                                .font(.system(.caption, design: .monospaced))
                                .padding(.horizontal, 8)
                                .padding(.vertical, 5)
                                .frame(minWidth: 80, alignment: .leading)
                            if cIdx + 1 < headers.count {
                                Rectangle().fill(palette.borderColor).frame(width: 1)
                            }
                        }
                    }
                    .background(rIdx.isMultiple(of: 2) ? palette.codeBg : palette.codeBg.opacity(0.6))
                    if rIdx + 1 < rows.count {
                        Rectangle().fill(palette.borderColor.opacity(0.5)).frame(height: 1)
                    }
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: 6))
            .overlay(
                RoundedRectangle(cornerRadius: 6)
                    .stroke(palette.borderColor, lineWidth: 1)
            )
        }
    }
}
