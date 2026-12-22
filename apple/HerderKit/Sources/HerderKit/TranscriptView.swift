import Herder
import SwiftUI

extension EnvironmentValues {
    /// The ids of the folded blocks a transcript shows open: a turn's work, a run of tool calls.
    /// Kept by the transcript's view, so a row scrolled out and back stays as it was.
    @Entry var transcriptExpanded: Binding<Set<String>> = .constant([])
    /// The heights artifact cards' pages measured, kept by the transcript's view: a card drawn
    /// again has its height at once, not a placeholder's that grows as it lands.
    @Entry var pageHeights: PageHeights?
    /// Scrolls the transcript to put a block's anchor point at the same point of the view.
    @Entry var transcriptScroll: @MainActor (String, UnitPoint) -> Void = { _, _ in }
    /// Opens the session's inspector on its agents, with the child's reports open.
    @Entry var showAgents: @MainActor (SessionId) -> Void = { _ in }
}

/// The heights artifact cards' pages measured, by attachment. A plain box, not observed: a
/// card measuring its page as it scrolls into view redraws itself, not the whole transcript.
@MainActor final class PageHeights {
    var heights: [AttachmentId: CGFloat]
    /// Each card's page as a picture, at the width it was taken: a card drawn again shows it
    /// rather than a web view of its own, which took a new web content process and a moment
    /// on the main thread to show the same page again.
    var pictures: [AttachmentId: PagePicture] = [:]

    init(_ heights: [AttachmentId: CGFloat] = [:]) { self.heights = heights }
}

/// A card's page as it showed, `width` points wide.
struct PagePicture {
    let image: CGImage
    let width: CGFloat
}

/// One block of a transcript: prose in focus, tool calls as quiet one-line rows.
struct TranscriptBlockView: View {
    let block: TranscriptBlock
    let fleet: Fleet
    let key: SessionKey
    /// Opens a child session; `nil` pushes it.
    let open: ((SessionKey) -> Void)?
    @Environment(\.prLinks) private var prLinks
    @Environment(\.findHighlight) private var find
    private var hostId: HostId { key.hostId }

    var body: some View {
        switch block {
        case .user(let id, let text, _, _, _, .some(let followUp)):
            FollowUpEvent(id: id, followUp: followUp, text: text)
        case .user(_, let text, let attachments, let outgoing, let agentMessage, _):
            VStack(alignment: .trailing, spacing: Space.p8) {
                let pictures = MessagePicture.of(attachments: attachments, outgoing: outgoing, in: fleet)
                // Images the text names by marker show as chips in it; others, above it.
                let inline = MessageText.refers(text, to: pictures)
                if let agentMessage {
                    AgentMessageSource(message: agentMessage, fleet: fleet, hostId: hostId, open: open)
                }
                let images = attachments.filter { !$0.isFile }
                if !inline && !images.isEmpty {
                    MessageImages(fleet: fleet, key: key, attachments: images)
                }
                if !inline, let outgoing, !outgoing.images.isEmpty {
                    HStack(spacing: Space.p8) {
                        ForEach(Array(outgoing.images.enumerated()), id: \.offset) { _, image in Picture(data: image.data, height: 140) }
                    }
                }
                let files = outgoing.map { $0.files.map { (name: $0.name, size: Int64($0.data.count)) } }
                    ?? attachments.compactMap { attachment in attachment.name.map { (name: $0, size: Int64(attachment.size)) } }
                if !files.isEmpty {
                    MessageFiles(files: files)
                }
                // Where it is goes right under its bubble, above the copy actions' row: below
                // them it read as the next message's.
                VStack(alignment: .trailing, spacing: Space.p8) {
                    Group {
                        if inline {
                            MessageText(text: text, pictures: pictures) { await fleet.fetchAttachment($0, of: key) }
                        } else {
                            TranscriptText(string: MarkdownText.inline(text, ground: Theme.onBubbleCode, prs: prLinks, find: find),
                                           color: Theme.onBubble)
                        }
                    }
                        .tint(Theme.link)
                        .bubble(dimmed: outgoing != nil)
                    if let outgoing {
                        DeliveryLine(outgoing: outgoing, fleet: fleet, hostId: hostId) {
                            fleet.discard(outgoing, from: key)
                            Task { await fleet.submit(outgoing.text, to: key) }
                        }
                    }
                }
                .messageCopy(text, alignment: .trailing)
            }
            .frame(maxWidth: .infinity, alignment: .trailing)
            .padding(.leading, Space.p48)
        case .working(let since, let waiting):
            WorkingLine(since: since, waiting: waiting)
        case .assistant(let id, let text, let streaming):
            MarkdownText(text: text, streaming: streaming)
                .messageCopy(text)
                .environment(\.commentMessage, id)
        case .reasoning(_, let text, let streaming):
            HStack(alignment: .firstTextBaseline, spacing: Space.p8) {
                Image(systemName: "brain").foregroundStyle(Theme.tertiary)
                TranscriptText(string: MarkdownText.decorated(AttributedString(text + (streaming ? " ▍" : "")), prs: prLinks, find: find),
                               style: .footnote, color: Theme.secondary, lineLimit: streaming ? nil : 3)
            }
            .font(Theme.meta)
            .frame(maxWidth: .infinity, alignment: .leading)
        case .tools(_, let calls):
            ToolGroup(calls: calls)
        case .artifact(let artifact):
            ArtifactBlock(artifact: artifact, fleet: fleet, key: key)
        case .agents(_, let agents):
            NativeAgentGroup(agents: agents, fleet: fleet, key: key)
        case .children(_, let children) where fleet.isPersonalAgent(key):
            // The person's agent's children are its helpers, a card each.
            VStack(spacing: Space.p8) {
                ForEach(children, id: \.sessionId) { HelperCard(child: $0, fleet: fleet, parent: key, open: open) }
            }
        case .children(_, let children):
            ChildrenCard(children: children, fleet: fleet, parent: key, open: open)
        case .report(let report):
            ChildReportCard(report: report, id: block.id, fleet: fleet, parent: key, open: open)
        case .reports(_, let reports):
            AgentsReported(reports: reports, fleet: fleet, parent: key)
        case .notice(let notice):
            NoticeLine(notice: notice)
        case .failure(let failure):
            FailureBlock(failure: failure, fleet: fleet, key: key)
        case .held(_, let text):
            HeldMessage(text: text)
        case .question(let question):
            QuestionRecord(question: question)
        case .work(let work):
            TurnWorkView(work: work, fleet: fleet, key: key, open: open)
        case .handoff(let handoff):
            HandoffDivider(handoff: handoff, accounts: fleet.machines.first { $0.hostId == hostId }?.accounts ?? [],
                           machineName: { fleet.machineName($0, of: key) })
        }
    }
}

/// A finished turn's work as one quiet line, "Worked for 48s ›"; a click lays out its tool
/// calls, reasoning and passing prose in order, ending in a line that folds it again from below.
private struct TurnWorkView: View {
    let work: TurnWork
    let fleet: Fleet
    let key: SessionKey
    let open: ((SessionKey) -> Void)?
    @Environment(\.transcriptExpanded) private var expanded
    @Environment(\.transcriptScroll) private var scroll
    /// Where the bottom line sits in the transcript's view, read only when it is clicked; a
    /// plain box, so scrolling does not redraw the turn.
    @State private var bottom = FoldSpot()

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p16) {
            Disclosure(title: work.title, id: work.id)
                .accessibilityIdentifier("turn-work")
            if expanded.wrappedValue.contains(work.id) {
                ForEach(work.blocks) { block in
                    if case .tools(let id, let calls) = block, calls.count > 1 {
                        VStack(alignment: .leading, spacing: Space.p8) {
                            Disclosure(title: Transcript.summary(calls), id: id)
                            if expanded.wrappedValue.contains(id) { ToolGroup(calls: calls) }
                        }
                    } else {
                        TranscriptBlockView(block: block, fleet: fleet, key: key, open: open)
                    }
                }
                hide
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// "Hide work ˄", right above the turn's reply. The folded line takes its place on screen,
    /// so the reply stays where it was read rather than the view landing pages above.
    private var hide: some View {
        Button {
            expanded.wrappedValue.remove(work.id)
            scroll(work.id, bottom.anchor)
        } label: {
            HStack(spacing: Space.p4) {
                Text("Hide work")
                Image(systemName: "chevron.up").font(.caption2.weight(.semibold))
            }
            .font(Theme.meta)
            .foregroundStyle(Theme.secondary)
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .onGeometryChange(for: UnitPoint.self) { proxy in
            // Both in the line's own space: the view's bounds, converted to it, move as it scrolls.
            FoldSpot.anchor(of: proxy.frame(in: .local), in: proxy.bounds(of: .scrollView) ?? .zero)
        } action: { bottom.anchor = $0 }
        .accessibilityLabel("Hide work for this turn")
        .accessibilityIdentifier("turn-work-hide")
    }
}

/// Where a fold's closing line sits in the transcript's view, as the anchor that puts the
/// folded line in its place.
final class FoldSpot {
    var anchor = UnitPoint.bottom

    /// The point of `viewport` at the middle of `frame`, kept inside the view: a line scrolled
    /// out of sight lands at the view's edge.
    static func anchor(of frame: CGRect, in viewport: CGRect) -> UnitPoint {
        guard viewport.height > 0 else { return .bottom }
        let y = (frame.midY - viewport.minY) / viewport.height
        return UnitPoint(x: 0, y: min(max(y, 0), 1))
    }
}

/// A line in secondary text with a chevron that opens what it folds, kept by id.
private struct Disclosure: View {
    let title: String
    let id: String
    @Environment(\.transcriptExpanded) private var expanded

    var body: some View {
        let open = expanded.wrappedValue.contains(id)
        Button {
            if open { expanded.wrappedValue.remove(id) } else { expanded.wrappedValue.insert(id) }
        } label: {
            HStack(spacing: Space.p4) {
                Text(title)
                Image(systemName: "chevron.right")
                    .font(.caption2.weight(.semibold))
                    .rotationEffect(.degrees(open ? 90 : 0))
            }
            .font(Theme.meta)
            .foregroundStyle(Theme.secondary)
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityValue(open ? "Expanded" : "Collapsed")
    }
}

/// An event between messages as one quiet line, a problem with its glyph; one with more to it
/// shows the rest on hover, and in full on a click.
struct NoticeLine: View {
    let notice: Notice
    @State private var expanded = false

    var body: some View {
        // Its text selects; its chevron, not a click on the text, shows the rest.
        HStack(alignment: .firstTextBaseline, spacing: Space.p6) {
            if let symbol {
                Image(systemName: symbol).foregroundStyle(tint)
            }
            // The glyph carries the colour; a problem's words read a step stronger than an event's.
            TranscriptText(string: AttributedString(expanded ? notice.detail ?? notice.text : notice.text),
                           style: .footnote, color: notice.tone == .info ? Theme.tertiary : Theme.secondary)
                .help(notice.detail ?? "")
            if notice.detail != nil {
                Button { expanded.toggle() } label: {
                    Image(systemName: "chevron.right")
                        .font(.caption2.weight(.semibold))
                        .rotationEffect(.degrees(expanded ? 90 : 0))
                        .foregroundStyle(Theme.tertiary)
                        .frame(width: Space.p16, height: Space.p16)
                        .hitOutset()
                }
                .buttonStyle(.plain)
                .accessibilityLabel(expanded ? "Show less" : "Show more")
            }
        }
        .font(Theme.meta)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// Never colour alone: a problem carries its glyph too.
    private var symbol: String? {
        switch notice.tone {
        case .info: nil
        case .attention: "exclamationmark.circle"
        case .error: "exclamationmark.triangle"
        }
    }

    private var tint: Color {
        notice.tone == .error ? Theme.failure : Theme.attention
    }
}

extension Fleet {
    /// What to call a machine: its name, else the name a hub lists it under, else its short id.
    /// Through a hub, the session `key` runs on the host the hub lists it under.
    func machineName(_ id: HostId?, of key: SessionKey) -> String {
        guard var id else { return "?" }
        if id == key.hostId, let runsOn = liveMachines.first(where: { $0.hostId == id })?
            .sessions.first(where: { $0.sessionId == key.sessionId })?.hostId {
            id = runsOn
        }
        if let machine = machines.first(where: { $0.hostId == id }) { return machine.name }
        if let host = machines.lazy.flatMap(\.hosts).first(where: { $0.hostId == id }) { return host.hostName }
        return String(id.suffix(6))
    }
}

/// A handoff, as one line across the transcript: what the session ran on, then what it runs on
/// from here, whatever moved it.
struct HandoffDivider: View {
    let handoff: Handoff
    let accounts: [Account]
    /// Names a machine of a move between machines.
    let machineName: (HostId?) -> String

    var body: some View {
        // A rule across the transcript: from here on the session runs elsewhere. Too long for a
        // line, as accounts named by long emails are, its sides go one under the other, each
        // whole where it fits and broken only after an "@" or a "." where it does not.
        ViewThatFits(in: .horizontal) {
            HStack(spacing: Space.p12) {
                Rectangle().fill(Theme.stroke).frame(height: 1)
                HStack(spacing: Space.p8) {
                    title
                    side(handoff.from).foregroundStyle(Theme.tertiary)
                    Image(systemName: "arrow.right").foregroundStyle(Theme.tertiary)
                    side(handoff.to).foregroundStyle(Theme.text)
                }
                .fixedSize()
                Rectangle().fill(Theme.stroke).frame(height: 1)
            }
            VStack(alignment: .leading, spacing: Space.p4) {
                title
                side(handoff.from).foregroundStyle(Theme.tertiary)
                HStack(alignment: .firstTextBaseline, spacing: Space.p4) {
                    Image(systemName: "arrow.right").foregroundStyle(Theme.tertiary)
                    side(handoff.to).foregroundStyle(Theme.text)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .font(Theme.caption)
        .padding(.vertical, Space.p4)
    }

    private var title: some View {
        Label("Handoff", systemImage: "arrow.left.arrow.right").foregroundStyle(Theme.tertiary)
    }

    private func side(_ side: Handoff.Side) -> some View {
        HandoffSide(handoff: handoff, side: side, accounts: accounts, machineName: machineName)
            .fixedSize(horizontal: false, vertical: true)
    }
}

/// A side of a handoff: a move between machines names the machines, and the accounts when it
/// changed them; an account switch, the accounts; the others, the models.
struct HandoffSide: View {
    let handoff: Handoff
    let side: Handoff.Side
    let accounts: [Account]
    let machineName: (HostId?) -> String

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: Space.p4) {
            if handoff.kind == .machine {
                Image(systemName: "desktopcomputer")
                Text(machineName(side.hostId).unbroken)
                if handoff.from.accountId != handoff.to.accountId {
                    Text("·")
                    Text(account(side.accountId).unbroken)
                }
            } else if handoff.kind == .account {
                Image(systemName: "person.crop.circle")
                Text(account(side.accountId).unbroken)
            } else {
                if let provider = side.provider { ProviderMark(provider: provider, size: 12) }
                Text(ModelCatalog.name(side.model ?? "", provider: side.provider))
            }
        }
        // Where it has one line, as in the inspector, an email is cut in the middle, so both
        // ends still tell accounts apart.
        .truncationMode(.middle)
    }

    private func account(_ id: AccountId?) -> String {
        guard let id else { return "?" }
        return accounts.first { $0.accountId == id }?.label ?? id
    }
}

/// Assistant prose: inline Markdown, headings, bullets, quotes, tables and fenced code.
struct MarkdownText: View {
    let text: String
    var streaming = false
    @Environment(\.prLinks) var prLinks
    @Environment(\.findHighlight) var find

    var body: some View {
        let blocks = Self.blocks(parts)
        VStack(alignment: .leading, spacing: Self.blockSpace) {
            ForEach(Array(blocks.enumerated()), id: \.offset) { index, block in
                Group {
                    switch block.first {
                    case .code(let code, let language):
                        CodeBlock(code: code, language: language)
                    case .diagram(let source):
                        MermaidBlock(source: source)
                    case .table(let table):
                        MarkdownTableView(table: table)
                    case .line, .gap, nil:
                        let lines = Self.proseLines(block)
                        TranscriptText(string: prose(lines, last: index == blocks.count - 1), lineSpacing: 3)
                            .frame(maxWidth: Self.readingWidth, alignment: .leading)
                            // A section after a code block or a table keeps its space above.
                            .padding(.top, index > 0 && lines.first?.section == true
                                     ? Self.sectionSpace - Self.blockSpace : 0)
                    }
                }
                .environment(\.commentSegment, String(index))
            }
        }
        // A table's cells and a diagram's source can be copied too.
        .textSelection(.enabled)
        // The app's tint is the text colour, which would hide links in prose.
        .tint(Theme.link)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// The widest prose runs, for lines short enough to read. Code, tables and diagrams take the
    /// full width, as their lines don't wrap.
    static let readingWidth: CGFloat = 680

    /// Between prose and a code block, a table or a diagram: the space between paragraphs.
    static let blockSpace = paragraphSpace

    static func codeText(_ code: String, language: String) -> some View {
        SidewaysScroll {
            TranscriptText(string: CodeHighlight.attributed(code, language: language), style: .footnote, monospaced: true)
                .padding(.horizontal, Space.p12)
                .padding(.vertical, Space.p8)
        }
    }

    /// Each run of prose lines as one block, everything else as a block of its own. A selection
    /// can't leave the text it starts in, so a run drawn as one text copies across lines.
    static func blocks(_ parts: [Part]) -> [[Part]] {
        var blocks: [[Part]] = []
        for part in parts {
            switch (part, blocks.last?.last) {
            case (.line, .line?), (.line, .gap?), (.gap, .line?):
                blocks[blocks.count - 1].append(part)
            case (.gap, _):
                continue
            default:
                blocks.append([part])
            }
        }
        return blocks
    }

    /// `text`'s inline Markdown, its code spans set on `ground` if given.
    static func inline(_ text: String, ground: Color? = nil, prs: PRLinks = PRLinks(), find: FindHighlight? = nil) -> AttributedString {
        var string = markdown(text)
        if let ground {
            for run in string.runs where run.inlinePresentationIntent?.contains(.code) == true {
                string[run.range].backgroundColor = ground
            }
        }
        return decorated(string, prs: prs, find: find)
    }

    static func markdown(_ text: String) -> AttributedString {
        (try? AttributedString(markdown: text, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)))
            ?? AttributedString(text)
    }

    /// Links bare URLs and `#123` pull request references, underlines every link, and marks
    /// what the transcript's find matches.
    static func decorated(_ string: AttributedString, prs: PRLinks, find: FindHighlight?) -> AttributedString {
        var string = string
        autolink(&string)
        linkPullRequests(&string, prs: prs)
        for run in string.runs where run.link != nil { string[run.range].underlineStyle = .single }
        if let find { find.mark(&string) }
        return string
    }

    /// Links `#123` to that pull request, outside code spans, links and words like `a#1`.
    static func linkPullRequests(_ string: inout AttributedString, prs: PRLinks) {
        guard !prs.isEmpty else { return }
        let plain = String(string.characters)
        for match in plain.matches(of: /(?:^|[^\w&\/#])(?<ref>#(?<number>\d{1,7}))\b/) {
            guard let number = UInt64(match.output.number), let url = prs.url(number) else { continue }
            let ref = match.output.ref
            link(&string, plain: plain, range: ref.startIndex..<ref.endIndex, to: url)
        }
    }

    /// Links `range` of `plain`, the characters of `string`, unless it is code or a link elsewhere
    /// already; `shown` in its place, if given.
    private static func link(_ string: inout AttributedString, plain: String, range: Range<String.Index>, to url: URL,
                             shown: String? = nil) {
        let start = string.characters.index(string.startIndex, offsetBy: plain.distance(from: plain.startIndex, to: range.lowerBound))
        let end = string.characters.index(start, offsetBy: plain.distance(from: range.lowerBound, to: range.upperBound))
        let linked = string[start..<end].runs.contains {
            ($0.link != nil && $0.link != url) || $0.inlinePresentationIntent?.contains(.code) == true
        }
        guard !linked else { return }
        if let shown, let attributes = string[start..<end].runs.first?.attributes {
            var replacement = AttributedString(shown, attributes: attributes)
            replacement.link = url
            string.replaceSubrange(start..<end, with: replacement)
        } else {
            string[start..<end].link = url
        }
    }

    /// Made once: making one took a tenth of drawing a transcript. A detector is immutable, so
    /// sharing it across threads is safe.
    nonisolated(unsafe) private static let linkDetector =
        try? NSDataDetector(types: NSTextCheckingResult.CheckingType.link.rawValue)

    /// Links bare `http(s)://` URLs outside code spans and links, each shown as `display(_:)` puts
    /// it; Markdown links some of them already. Scheme-less matches stay text: file names like
    /// `main.rs` would read as domains.
    static func autolink(_ string: inout AttributedString) {
        let plain = String(string.characters)
        guard let detector = linkDetector else { return }
        // From the end, so a shortened URL leaves the ranges before it where they were.
        for match in detector.matches(in: plain, range: NSRange(plain.startIndex..., in: plain)).reversed() {
            guard let url = match.url, let range = Range(match.range, in: plain),
                  ["http://", "https://"].contains(where: plain[range].lowercased().hasPrefix) else { continue }
            link(&string, plain: plain, range: range, to: url, shown: display(url))
        }
    }

    /// The longest path a bare URL shows.
    static let displayPath = 32

    /// A bare URL as it reads: its host and the start of its path, an ellipsis for the rest and
    /// any query, `auth.planetscale.com/oauth/device…`.
    static func display(_ url: URL) -> String {
        guard let host = url.host(percentEncoded: false) else { return url.absoluteString }
        var shown = host.hasPrefix("www.") ? String(host.dropFirst(4)) : host
        if let port = url.port { shown += ":\(port)" }
        var cut = url.query() != nil || url.fragment() != nil
        var path = ""
        for component in url.path(percentEncoded: false).split(separator: "/") {
            guard path.count + component.count + 1 <= displayPath else {
                cut = true
                break
            }
            path += "/" + component
        }
        return shown + path + (cut ? "…" : "")
    }

    enum Part: Equatable {
        case line(String), gap, code(String, language: String), diagram(String), table(MarkdownTable)
    }

    /// Fenced code blocks, pipe tables, and the lines between them, a blank one after a line as
    /// a gap. A ```mermaid fence becomes a diagram once it's closed, so a streaming one stays
    /// source until then.
    private var parts: [Part] { Self.parse(text, streaming: streaming) }

    static func parse(_ text: String, streaming: Bool = false) -> [Part] {
        var language = ""
        var parts: [Part] = []
        var code: [Substring]?
        var table: MarkdownTable?
        // The line before this one, since a table's separator must follow its header directly.
        var previous: String?
        for line in text.split(separator: "\n", omittingEmptySubsequences: false) {
            defer { previous = String(line) }
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            if code == nil, table != nil, trimmed.contains("|"), !trimmed.hasPrefix("```") {
                table?.append(String(line))
                continue
            }
            if let open = table {
                parts.append(.table(open))
                table = nil
            }
            if trimmed.hasPrefix("```") {
                if let lines = code {
                    let block = lines.joined(separator: "\n")
                    let diagram = language.lowercased() == "mermaid" && !block.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                    parts.append(diagram ? .diagram(block) : .code(block, language: language))
                    code = nil
                } else {
                    language = String(line.trimmingCharacters(in: .whitespaces).dropFirst(3))
                        .split(whereSeparator: \.isWhitespace).first.map(String.init) ?? ""
                    code = []
                }
            } else if code != nil {
                code?.append(line)
            } else if case .line(let header)? = parts.last, header == previous,
                      let start = MarkdownTable(header: header, separator: trimmed) {
                parts.removeLast()
                table = start
            } else if !trimmed.isEmpty {
                parts.append(.line(String(line)))
            } else if case .line? = parts.last {
                parts.append(.gap)
            }
        }
        if parts.last == .gap { parts.removeLast() }
        if let open = table { parts.append(.table(open)) }
        if let lines = code { parts.append(.code(lines.joined(separator: "\n"), language: language)) }
        if parts.isEmpty && streaming { parts.append(.line("")) }
        return parts
    }
}

/// A fenced code block: its language, if it names one, and a copy button over the code.
private struct CodeBlock: View {
    let code: String
    let language: String

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: Space.p4) {
                if !language.isEmpty {
                    Text(language).font(Theme.monoSmall).foregroundStyle(Theme.tertiary)
                }
                Spacer()
                CopyButton(text: code).controlSize(.small)
            }
            .padding(.leading, Space.p12).padding(.trailing, Space.p4).padding(.top, Space.p4)
            MarkdownText.codeText(code, language: language)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.raised, in: .rect(cornerRadius: Radius.lg))
    }
}

/// A run of tool calls as one quiet block.
private struct ToolGroup: View {
    let calls: [ToolCall]

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(Array(calls.enumerated()), id: \.element.id) { index, call in
                // Under the rows' text, past their icons.
                if index > 0 {
                    Rectangle().fill(Theme.stroke).frame(height: 1).padding(.leading, Space.p12 + Space.p16 + Space.p8)
                }
                ToolRow(call: call)
            }
        }
        .surface()
    }
}

private struct ToolRow: View {
    let call: ToolCall
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p2) {
            HStack(spacing: Space.p8) {
                Image(systemName: symbol)
                    .font(Theme.meta.weight(.medium))
                    .foregroundStyle(Theme.tertiary)
                    .frame(width: Space.p16)
                Text(call.name).font(Theme.caption).foregroundStyle(Theme.secondary)
                Text(call.summary)
                    .font(Theme.mono)
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                    .truncationMode(.middle)
                Spacer(minLength: Space.p8)
                if call.added + call.removed > 0 {
                    Text("+\(call.added)").foregroundStyle(Theme.success)
                    Text("−\(call.removed)").foregroundStyle(Theme.failure)
                }
                switch call.outcome {
                case .running: ProgressView().controlSize(.mini).tint(Theme.running)
                case .ok: Image(systemName: "checkmark").foregroundStyle(Theme.tertiary)
                case .failed: Image(systemName: "xmark").foregroundStyle(Theme.failure)
                case .unknown: EmptyView()
                }
            }
            .font(Theme.caption.monospacedDigit())
            if !call.output.isEmpty {
                Text(call.output + (call.moreLines > 0 ? "  +\(call.moreLines) lines" : ""))
                    .font(Theme.monoSmall)
                    .foregroundStyle(call.outcome == .failed ? Theme.secondary : Theme.tertiary)
                    .lineLimit(1)
                    .padding(.leading, Space.p16 + Space.p8)
            }
        }
        .padding(.horizontal, Space.p12)
        .padding(.vertical, Space.p8)
        .frame(minHeight: Space.p40)
    }

    private var symbol: String {
        switch call.kind {
        case .command: "terminal"
        case .edit: "pencil"
        case .read: "doc.text"
        case .search: "magnifyingglass"
        case .web: "globe"
        case .other: "gearshape"
        }
    }
}

/// Where a message from this device is: nothing for its first second, then on its way, waiting
/// for its machine to connect, not delivered for longer than it should take, with the daemon,
/// or refused. A tap opens its machine's connection card.
private struct DeliveryLine: View {
    let outgoing: Outgoing
    /// Where the message goes: its machine's connection is read only while it is on its way.
    let fleet: Fleet
    let hostId: HostId
    let retry: () -> Void
    @State private var showsConnection = false
    @Environment(\.pages) private var pages

    var body: some View {
        HStack(spacing: Space.p8) {
            Button { showsConnection = true } label: {
                HStack(spacing: Space.p6) {
                    switch outgoing.state {
                    case .sending:
                        // Drawn again once the quiet second is up and once the message is
                        // overdue, whether or not the machine changed.
                        TimelineView(.explicit([outgoing.sentAt.addingTimeInterval(Outgoing.quiet),
                                                outgoing.sentAt.addingTimeInterval(Outgoing.overdue)])) { _ in
                            sending
                        }
                    case .delivered:
                        Image(systemName: "checkmark")
                        Text("Delivered")
                    case .failed(let reason):
                        Image(systemName: "exclamationmark.triangle").foregroundStyle(Theme.failure)
                        Text("Not sent: \(reason)").foregroundStyle(Theme.secondary).lineLimit(2)
                    }
                }
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .help("How this device reaches the machine")
            .accessibilityIdentifier("delivery-line")
            .connectionCard(isPresented: $showsConnection, fleet: fleet, hostId: hostId, pages: pages)
            if case .failed = outgoing.state {
                Button("Retry", action: retry)
                    .buttonStyle(.secondary)
                    .controlSize(.small)
            }
        }
        .font(Theme.meta)
        .foregroundStyle(Theme.tertiary)
    }

    /// The line of a message on its way: nothing in its quiet second while its machine is
    /// connected.
    private var sending: some View {
        let machine = fleet.machines.first { $0.hostId == hostId }
        let now = Date.now
        let age = now.timeIntervalSince(outgoing.sentAt)
        return HStack(spacing: Space.p6) {
            if let waiting = outgoing.waiting(at: now, for: machine) {
                if age >= Outgoing.overdue {
                    Image(systemName: "exclamationmark.triangle").foregroundStyle(Theme.failure)
                } else if machine?.connection == .connecting {
                    ReachMark(reach: .connecting)
                } else {
                    ReachMark(reach: .offline)
                }
                // Short: the session's own banner says why, and a click opens the connection.
                Text(age >= Outgoing.overdue ? "Not delivered yet" : "Waiting to send")
                    .foregroundStyle(age >= Outgoing.overdue ? Theme.secondary : Theme.tertiary)
                    .help(waiting)
            } else if age >= Outgoing.quiet {
                ProgressView().controlSize(.mini).tint(Theme.tertiary)
                Text("Sending…")
            }
        }
    }
}

/// A message the session holds while its account needs signing in again: its bubble, dimmed,
/// with what it waits for under it.
struct HeldMessage: View {
    let text: String
    @Environment(\.prLinks) private var prLinks
    @Environment(\.findHighlight) private var find

    var body: some View {
        VStack(alignment: .trailing, spacing: Space.p8) {
            TranscriptText(string: MarkdownText.inline(text, ground: Theme.onBubbleCode, prs: prLinks, find: find),
                           color: Theme.onBubble)
                .tint(Theme.link)
                .bubble()
                .opacity(0.6)
            Label("Held until sign-in", systemImage: "pause.circle")
                .font(Theme.meta)
                .foregroundStyle(Theme.tertiary)
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
        .padding(.leading, Space.p48)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("held-message")
    }
}

/// The agent at work, with how long the turn has run, or the wait for it to take a message.
private struct WorkingLine: View {
    let since: Date?
    let waiting: Bool

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1)) { context in
            HStack(spacing: Space.p8) {
                StatusGlyph(state: waiting ? .waiting : .running, size: 7)
                Text(waiting ? "Waiting for the agent to take it…" : "Working…")
                    .foregroundStyle(Theme.secondary)
                if let since {
                    Text(Elapsed.clock(context.date.timeIntervalSince(since)))
                        .monospacedDigit()
                        .foregroundStyle(Theme.tertiary)
                }
            }
            .font(Theme.meta)
        }
    }
}

extension View {
    /// A user's message in its bubble, the bubble fainter while the message is on its way.
    func bubble(dimmed: Bool = false) -> some View {
        padding(.horizontal, Space.p12)
            .padding(.vertical, Space.p8)
            .background(Theme.bubble.opacity(dimmed ? 0.6 : 1), in: .rect(cornerRadius: Radius.xl))
    }
}
