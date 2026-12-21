import Herder
import SwiftUI

/// What a tab's navigation stack shows past its root, on iPhone.
enum NavRoute: Hashable {
    case session(SessionKey)
    /// A project's own screen, by its group's id.
    case project(String)
    /// An object's page (`Page`).
    case page(Page)
}

extension EnvironmentValues {
    /// The navigation path a session was pushed on, on iPhone; a child pops back to its parent.
    @Entry var sessionPath: Binding<[NavRoute]>?
}

/// Opens a session: through `open` beside the list, else by pushing it.
struct SessionButton<Label: View>: View {
    let key: SessionKey
    let open: ((SessionKey) -> Void)?
    @ViewBuilder let label: Label

    var body: some View {
        if let open {
            Button { open(key) } label: { label }.buttonStyle(.plain)
        } else {
            NavigationLink(value: NavRoute.session(key)) { label }.buttonStyle(.plain)
        }
    }
}

/// The child sessions the agent spawned, live, as T3 Code lists sub-agents: each one's provider,
/// model and state, what it does now and how long it has run. A row opens the child.
// screen: children-card
struct ChildrenCard: View {
    let children: [ChildRef]
    let fleet: Fleet
    let parent: SessionKey
    let open: ((SessionKey) -> Void)?

    private func key(_ child: ChildRef) -> SessionKey { fleet.child(child.sessionId, of: parent) }

    private var progress: [ChildProgress] { children.map { fleet.session(key($0))?.progress ?? .idle } }

    var body: some View {
        let progress = progress
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: Space.p8) {
                Text(children.count == 1 ? "Started 1 agent" : "Started \(children.count) agents")
                    .font(Theme.title).foregroundStyle(Theme.text)
                Text(ChildProgress.summary(progress))
                    .font(Theme.meta)
                    .foregroundStyle(progress.contains(.running) ? Theme.running
                                     : progress.contains(.needsYou) ? Theme.attention
                                     : progress.contains(.failed) ? Theme.failure : Theme.tertiary)
                    .lineLimit(1)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, Space.p12)
            .frame(minHeight: Theme.sectionHeight + Space.p4)
            Rectangle().fill(Theme.stroke).frame(height: 1)
            VStack(spacing: 0) {
                ForEach(children, id: \.sessionId) { child in
                    SessionButton(key: key(child), open: open) {
                        ChildRow(child: child, session: fleet.session(key(child)))
                    }
                    .accessibilityLabel("Open child session: \(fleet.session(key(child))?.title ?? child.task)")
                }
            }
            .padding(Space.p4)
        }
        .surface()
    }
}

/// One spawned child: its provider, title and model, its state and the last thing it did on
/// one line, and its run time.
private struct ChildRow: View {
    let child: ChildRef
    let session: SessionModel?
    @State private var hovering = false

    var body: some View {
        let progress = session?.progress ?? .idle
        let title = session?.title ?? child.task
        // A failed child says why; an idle one, the last thing it said.
        let activity = progress == .failed ? session?.failure.map(firstLine) ?? "" : session?.activity ?? ""
        let detail = activity == progress.label || activity == "Idle" ? "" : activity
        HStack(spacing: Space.p12) {
            ChildAvatar(session: session, size: 26)
            VStack(alignment: .leading, spacing: Space.p2) {
                HStack(alignment: .firstTextBaseline, spacing: Space.p6) {
                    Text(title).font(Theme.title).foregroundStyle(Theme.text).lineLimit(2)
                    if let session {
                        Text(ModelCatalog.name(session.model ?? "", provider: session.provider))
                            .font(Theme.meta).foregroundStyle(Theme.tertiary).lineLimit(1)
                            .layoutPriority(-1)
                    }
                }
                HStack(spacing: Space.p4) {
                    Text(progress.label).foregroundStyle(progress.color).fixedSize()
                    if !detail.isEmpty {
                        Text("·").foregroundStyle(Theme.tertiary)
                        Text(detail).foregroundStyle(progress == .failed ? Theme.failure : Theme.secondary)
                            .lineLimit(1).truncationMode(.tail)
                    }
                }
                .font(Theme.meta)
            }
            Spacer(minLength: Space.p8)
            if let session { RunTime(session: session) }
            Image(systemName: "chevron.right").font(Theme.caption).foregroundStyle(Theme.tertiary)
        }
        .padding(.horizontal, Space.p8)
        .padding(.vertical, Space.p8)
        .background(hovering ? Theme.hover : .clear, in: .rect(cornerRadius: Radius.sm))
        .contentShape(.rect)
        .onHover { hovering = $0 }
        .help(child.task)
    }
}

/// A child's identity: its provider's mark in a round tile, with its state as a dot.
struct ChildAvatar: View {
    let session: SessionModel?
    var size: CGFloat = 26
    var showsState = true

    var body: some View {
        let progress = session?.progress ?? .idle
        ProviderMark(provider: session?.provider ?? "", size: size * 0.54)
            .frame(width: size, height: size)
            .background(Theme.raised, in: Circle())
            .overlay(Circle().strokeBorder(Theme.stroke))
            .overlay(alignment: .bottomTrailing) {
                if showsState {
                    StateDot(progress: progress, size: max(7, size * 0.32)).offset(x: 1, y: 1)
                }
            }
            .background(.card, in: Circle().inset(by: -2))
            .accessibilityHidden(true)
    }
}

/// A child's state as a dot ringed in the background; a running child's pulses.
private struct StateDot: View {
    let progress: ChildProgress
    let size: CGFloat

    var body: some View {
        ZStack {
            if progress == .running { RunningPulse(diameter: size * 2, opacity: 0.4) }
            Circle().fill(progress == .idle ? Theme.idle : progress.color).frame(width: size, height: size)
        }
        .frame(width: size, height: size)
        .overlay(Circle().strokeBorder(.card, lineWidth: 2).padding(-2))
    }
}

/// How long a session has spent in turns, ticking while one runs.
private struct RunTime: View {
    let session: SessionModel

    var body: some View {
        Group {
            if session.turn != nil {
                TimelineView(.periodic(from: .now, by: 1)) { context in text(at: context.date) }
            } else if session.runTime(at: .now) > 0 {
                text(at: .now)
            }
        }
        .font(Theme.meta.monospacedDigit())
        .foregroundStyle(Theme.tertiary)
    }

    private func text(at now: Date) -> some View {
        Text(Elapsed.text(session.runTime(at: now)))
            .help("Time spent working")
    }
}

/// What a child reported when it ended a turn, in full in the transcript: only a report the
/// owner has to see, as a failed or interrupted turn's (`Fleet.reportStands`). Who, where the
/// child stands now, and its message as Markdown, folded to a few lines; the header opens the
/// child.
struct ChildReportCard: View {
    let report: ChildReport
    /// The block's id, which keeps the report shown in full when its row is drawn again.
    let id: String
    let fleet: Fleet
    let parent: SessionKey
    let open: ((SessionKey) -> Void)?

    var body: some View {
        let key = fleet.child(report.sessionId, of: parent)
        ReportCard(report: report, id: id, key: key, child: fleet.session(key), open: open)
    }
}

/// A run of plain reports as one quiet line, "3 agents reported ›": the transcript stays the
/// owner's conversation with the lead. A click opens the inspector on the agents, the last
/// one to report open, where each report reads in full.
// screen: agents-reported
struct AgentsReported: View {
    let reports: [ChildReport]
    let fleet: Fleet
    let parent: SessionKey
    @Environment(\.showAgents) private var showAgents

    var body: some View {
        let children = reports.reduce(into: [SessionId]()) { if !$0.contains($1.sessionId) { $0.append($1.sessionId) } }
        let title = children.count == 1 ? "1 agent reported" : "\(children.count) agents reported"
        let names = children.map { fleet.session(fleet.child($0, of: parent))?.title ?? "Session …\($0.suffix(6))" }
            .joined(separator: ", ")
        Button {
            if let last = reports.last { showAgents(last.sessionId) }
        } label: {
            HStack(spacing: Space.p4) {
                Text(title)
                Image(systemName: "chevron.right").font(.caption2.weight(.semibold))
            }
            .font(Theme.meta)
            .foregroundStyle(Theme.secondary)
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .help("Read the reports of \(names)")
        .accessibilityLabel("\(title): \(names)")
        .accessibilityHint("Opens the agents in the inspector")
        .accessibilityIdentifier("agents-reported")
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// The session's agents in its inspector, one `DisclosureRow` each: its name and where it
/// stands, opening on its latest report, with the earlier ones a line each under it.
// screen: agent-reports
struct AgentReports: View {
    let fleet: Fleet
    let key: SessionKey
    let children: [ChildRef]
    /// Each child's reports, oldest first.
    let reports: [SessionId: [ChildReport]]
    /// The agent shown open.
    @Binding var agent: SessionId?
    let open: (SessionKey) -> Void
    /// The earlier reports shown in full, by id.
    @State private var earlier: Set<UInt64> = []

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader("Agents", count: children.count)
            SettingsGroup {
                ForEach(Array(children.enumerated()), id: \.element.sessionId) { index, child in
                    if index > 0 { RowDivider() }
                    row(child)
                }
            }
            // A narrow pane: the name wraps whole and the state goes under it, as on a phone.
            .environment(\.touchLayout, true)
        }
    }

    private func row(_ child: ChildRef) -> some View {
        let childKey = fleet.child(child.sessionId, of: key)
        let session = fleet.session(childKey)
        let own = reports[child.sessionId] ?? []
        let status = ReportStatus(progress: session?.progress, prs: session?.prs ?? [],
                                  end: own.last.flatMap { session?.turnEnds[$0.turnId] })
        let expanded = Binding(get: { agent == child.sessionId }, set: { agent = $0 ? child.sessionId : nil })
        return DisclosureRow(title: session?.title ?? child.task, value: status.text, isExpanded: expanded) {
            ChildAvatar(session: session, size: 24)
        } content: {
            VStack(alignment: .leading, spacing: Space.p12) {
                if let latest = own.last {
                    MarkdownText(text: latest.summary)
                        .fixedSize(horizontal: false, vertical: true)
                        .messageCopy(latest.summary, inside: true)
                } else {
                    Text("No report yet").font(Theme.meta).foregroundStyle(Theme.tertiary)
                }
                ForEach(Array(own.dropLast().reversed()), id: \.id) { report in
                    let shown = earlier.contains(report.id)
                    EarlierReportLine(report: report, shown: shown) {
                        if shown { earlier.remove(report.id) } else { earlier.insert(report.id) }
                    }
                    if shown {
                        MarkdownText(text: report.summary)
                            .fixedSize(horizontal: false, vertical: true)
                            .messageCopy(report.summary, inside: true)
                    }
                }
                Button("Open session") { open(childKey) }
                    .buttonStyle(.ghost)
                    .controlSize(.small)
                    .padding(.leading, -Space.p8)
            }
        }
    }
}

/// An earlier report as one line: "Earlier report" and the report's first line, with a
/// chevron that shows it in full.
private struct EarlierReportLine: View {
    let report: ChildReport
    let shown: Bool
    let toggle: () -> Void

    var body: some View {
        Button(action: toggle) {
            HStack(spacing: Space.p6) {
                Text("Earlier report").foregroundStyle(Theme.secondary).fixedSize()
                Text("·").foregroundStyle(Theme.tertiary)
                Text(report.preview).foregroundStyle(Theme.tertiary).lineLimit(1).truncationMode(.tail)
                Image(systemName: "chevron.right")
                    .font(Theme.caption)
                    .foregroundStyle(Theme.tertiary)
                    .rotationEffect(.degrees(shown ? 90 : 0))
            }
            .font(Theme.meta)
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Earlier report: \(report.preview)")
        .accessibilityValue(shown ? "Expanded" : "Collapsed")
    }
}

/// A report in full: a header that opens the child, then its message, folded with Show more.
private struct ReportCard: View {
    let report: ChildReport
    /// The block's id, which keeps the report shown in full when its row is drawn again.
    let id: String
    let key: SessionKey
    let child: SessionModel?
    let open: ((SessionKey) -> Void)?
    @Environment(\.transcriptExpanded) private var opened
    @State private var height: CGFloat = 0
    @State private var hovering = false
    @Environment(\.minimumHitSize) private var hitSize
    private let folded: CGFloat = 132
    /// What Show more adds under a folded report: the stack's spacing and the small button,
    /// padded out to the platform's hit area.
    private var more: CGFloat { Space.p12 + max(ControlHeight.sm, hitSize) }

    private var moreId: String { "\(id)-more" }

    var body: some View {
        let expanded = opened.wrappedValue.contains(moreId)
        let overflows = height > folded + 24
        let title = child?.title ?? "Session …\(report.sessionId.suffix(6))"
        let status = ReportStatus(progress: child?.progress, prs: child?.prs ?? [], end: child?.turnEnds[report.turnId])
        VStack(alignment: .leading, spacing: Space.p12) {
            SessionButton(key: key, open: open) {
                HStack(spacing: Space.p8) {
                    ChildAvatar(session: child, size: 24)
                    // The status follows the title, or goes under it where a phone has no room.
                    ViewThatFits(in: .horizontal) {
                        HStack(spacing: Space.p8) {
                            titleText(title).fixedSize()
                            ReportStatusLine(status: status)
                        }
                        VStack(alignment: .leading, spacing: Space.p2) {
                            titleText(title)
                            ReportStatusLine(status: status)
                        }
                    }
                    Spacer(minLength: Space.p8)
                    Image(systemName: "chevron.right")
                        .font(Theme.caption)
                        .foregroundStyle(hovering ? Theme.secondary : Theme.tertiary)
                }
                .padding(.horizontal, Space.p6)
                .padding(.vertical, Space.p4)
                .background(hovering ? Theme.hover : .clear, in: .rect(cornerRadius: Radius.sm))
                .padding(.horizontal, -Space.p6)
                .padding(.vertical, -Space.p4)
                .contentShape(.rect)
                .onHover { hovering = $0 }
            }
            .help("Open the child session")
            .accessibilityLabel(status.text.isEmpty ? "Open child session: \(title)"
                                : "Open child session: \(title), \(status.text)")
            MarkdownText(text: report.summary)
                .fixedSize(horizontal: false, vertical: true)
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height = $0 }
                // Before it is measured, no taller than a folded report with its Show more: drawn
                // in full first and folded a moment later, each report a lazy stack drew moved
                // the rows under it by hundreds of points, as the reader scrolled up to it.
                .frame(maxHeight: expanded ? nil : overflows ? folded : height == 0 ? folded + more : nil, alignment: .top)
                .clipped()
                .mask {
                    LinearGradient(stops: [.init(color: .black, location: 0.7),
                                           .init(color: .black.opacity(overflows && !expanded ? 0 : 1), location: 1)],
                                   startPoint: .top, endPoint: .bottom)
                }
            if overflows {
                Button(expanded ? "Show less" : "Show more", systemImage: expanded ? "chevron.up" : "chevron.down") {
                    withAnimation(Motion.standard) {
                        if expanded { opened.wrappedValue.remove(moreId) } else { opened.wrappedValue.insert(moreId) }
                    }
                }
                .buttonStyle(.ghost)
                .controlSize(.small)
                .padding(.leading, -Space.p8)
            }
        }
        .padding(Space.p16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .surface()
        .messageCopy(report.summary, inside: true)
    }

    private func titleText(_ title: String) -> some View {
        Text(title).fontWeight(.semibold).foregroundStyle(Theme.text).lineLimit(2)
    }
}

/// A report's status after the child's title: a badge when the turn failed or was interrupted,
/// the child's state, then its PR.
private struct ReportStatusLine: View {
    let status: ReportStatus

    var body: some View {
        HStack(spacing: Space.p4) {
            if let ending = status.ending {
                Badge(ending == .failed ? "Failed" : "Interrupted", tone: ending == .failed ? .danger : .neutral)
            }
            if let word = status.stateWord, let progress = status.progress {
                Text(word).foregroundStyle(progress == .idle || progress == .done ? Theme.secondary : progress.color)
            }
            if let text = status.prText, let pr = status.pr {
                if status.stateWord != nil { Text("·").foregroundStyle(Theme.tertiary) }
                Text(text).foregroundStyle(status.prAlarm ? Theme.failure : pr.state.color)
            }
        }
        .font(Theme.meta)
        .lineLimit(1)
        .fixedSize()
    }
}

/// Where a reporting child stands now, rather than how its turn ended: its state and its most
/// pressing PR, as "Idle · #1922 draft", "Working" or "Idle · #1921 CI running". How the
/// reported turn ended shows only when it failed or was interrupted.
struct ReportStatus: Equatable {
    /// How the reported turn ended, when it did not complete.
    let ending: TurnEnd?
    /// The child's state; `nil` for a child this device does not know.
    let progress: ChildProgress?
    /// The child's most pressing PR: open, then draft, merged and closed, newest first.
    let pr: PullRequest?
    /// How many more PRs the child has.
    let more: Int

    init(progress: ChildProgress?, prs: [PullRequest], end: TurnEnd?) {
        ending = end == .failed || end == .interrupted ? end : nil
        self.progress = progress
        let prs = prs.sorted(by: PRRollup.order)
        pr = prs.first
        more = max(prs.count - 1, 0)
    }

    /// The child's state in a word; a failed child's is left out next to its failed turn.
    var stateWord: String? {
        switch progress {
        case nil: nil
        case .running: "Working"
        case .waiting: "Waiting"
        case .needsYou: "Needs you"
        case .idle, .done: "Idle"
        case .failed: ending == .failed ? nil : "Failed"
        case .archived: "Archived"
        case .moved: "Moved"
        }
    }

    /// The PR's number and what holds it up, or where it ended: "#1921 CI failing", "#1922 draft".
    var prText: String? {
        guard let pr else { return nil }
        let state: String = switch pr.state {
        case .draft: "draft"
        case .merged: "merged"
        case .closed: "closed"
        case .open:
            if pr.ci == .failing { "CI failing" }
            else if pr.mergeable == .conflicting { "conflicts" }
            else if pr.review == .changesRequested { "changes requested" }
            else if pr.ci == .pending { "CI running" }
            else if pr.review == .approved { "approved" }
            else { "open" }
        }
        return "#\(pr.number) \(state)" + (more > 0 ? " +\(more)" : "")
    }

    /// Whether the PR is held up by something that needs fixing.
    var prAlarm: Bool {
        guard let pr, pr.state == .open else { return false }
        return pr.ci == .failing || pr.mergeable == .conflicting || pr.review == .changesRequested
    }

    /// All of it on one line, as accessibility reads it.
    var text: String {
        [ending.map { $0 == .failed ? "Failed" : "Interrupted" }, stateWord, prText].compactMap { $0 }
            .joined(separator: " · ")
    }
}

extension ChildReport {
    /// What stands for an earlier report in the inspector, and for a report in its activity: its first line past any headings, which name a
    /// section rather than say anything; a heading's own text when there is nothing else.
    var preview: String { Self.preview(summary) }

    /// `preview`, of a report's `summary`.
    static func preview(_ summary: String) -> String {
        let lines = summary.split(whereSeparator: \.isNewline).map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
        return lines.first { Self.heading($0) == nil } ?? lines.first.map { Self.heading($0) ?? $0 } ?? ""
    }

    /// A Markdown heading's text: one to six `#`s, then a space; `#1922` is not one.
    private static func heading(_ line: String) -> String? {
        let marks = line.prefix { $0 == "#" }.count
        guard (1...6).contains(marks), line.dropFirst(marks).first == " " else { return nil }
        return line.dropFirst(marks).trimmingCharacters(in: .whitespaces)
    }
}

/// What marks a child session, above its header and so in view however far it scrolls: whose
/// agent it is, in the child tint, and the way back to the parent.
struct ChildBanner: View {
    let fleet: Fleet
    let parent: SessionKey
    let open: ((SessionKey) -> Void)?
    @Environment(\.sessionPath) private var path

    /// How the parent's machine lists it; `nil` while it is not listed.
    private var head: SessionHead? {
        fleet.liveMachines.first { $0.hostId == parent.hostId }?.sessions.first { $0.sessionId == parent.sessionId }
    }

    var body: some View {
        let head = head
        let listed = head != nil
        let name = fleet.session(parent)?.titled ?? head?.title ?? fleet.session(parent)?.title
            ?? "Session …\(parent.sessionId.suffix(6))"
        // In the session's column, so Back sits over the header's title.
        SessionColumnLayout {
            HStack(spacing: Space.p8) {
                if listed {
                    Group {
                        if let open {
                            Button { open(parent) } label: { back }
                                .keyboardShortcut(.back)
                        } else if let path, path.wrappedValue.dropLast().last == .session(parent) {
                            // Pushed from the parent: back pops to it, where it was left.
                            Button { path.wrappedValue.removeLast() } label: { back }
                        } else {
                            NavigationLink(value: NavRoute.session(parent)) { back }
                        }
                    }
                    .buttonStyle(.plain)
                    .help("Back to \(name)", shortcut: .back)
                    .accessibilityLabel("Back to parent session \(name)")
                }
                HStack(alignment: .firstTextBaseline, spacing: Space.p4) {
                    Text("Agent of").foregroundStyle(Theme.tertiary)
                    Text(name).foregroundStyle(Theme.secondary).lineLimit(2)
                }
                .accessibilityElement(children: .combine)
                Spacer(minLength: 0)
            }
            .frame(minHeight: Theme.sectionHeight + Space.p8)
        }
        .font(Theme.meta)
        .overlay(alignment: .bottom) { Rectangle().fill(Theme.stroke).frame(height: 1) }
    }

    private var back: some View {
        Label("Back", systemImage: "chevron.left")
            .labelStyle(.titleAndIcon)
            .font(Theme.label)
            .foregroundStyle(Theme.text)
            .padding(.horizontal, Space.p8)
            .frame(height: ControlHeight.sm)
            .surface(radius: Radius.sm, fill: Theme.raised)
            .hitOutset()
    }
}

extension ChildProgress {
    /// The states of a set of children, most urgent first: "1 needs you · 2 running · 1 done".
    static func summary(_ states: [ChildProgress]) -> String {
        let order: [ChildProgress] = [.needsYou, .running, .waiting, .failed, .done, .idle, .archived, .moved]
        return order.compactMap { state in
            let count = states.filter { $0 == state }.count
            guard count > 0 else { return nil }
            return "\(count) \(state == .waiting ? "waiting" : state.label.lowercased())"
        }
        .joined(separator: " · ")
    }

    var color: Color {
        switch self {
        case .running: Theme.running
        case .needsYou: Theme.attention
        case .done: Theme.success
        case .failed: Theme.failure
        case .waiting, .idle, .archived, .moved: Theme.secondary
        }
    }
}
