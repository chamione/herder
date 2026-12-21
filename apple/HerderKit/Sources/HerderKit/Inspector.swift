import Charts
import Herder
import SwiftUI

/// A session's details beside its chat: what happened, turn by turn, the agents it started with
/// their reports, and its statistics.
// screen: inspector
struct SessionInspector: View {
    let fleet: Fleet
    let key: SessionKey
    /// The agent shown open on the Agents tab.
    @Binding var agent: SessionId?
    /// Opens a child session.
    let open: (SessionKey) -> Void
    @AppStorage("inspectorTab") private var tab = InspectorTab.activity
    @AppStorage("inspectorShowAll") private var showAll = false

    var body: some View {
        let model = fleet.session(key)
        let children = model?.log.compactMap { entry -> ChildRef? in
            if case .child(let sessionId, let task) = entry { ChildRef(sessionId: sessionId, task: task) } else { nil }
        } ?? []
        // Agents only for a session that started some; another's keeps the tab it was on.
        let shown = tab == InspectorTab.agents && children.isEmpty ? InspectorTab.activity : tab
        VStack(spacing: 0) {
            Picker("Inspector", selection: Binding(get: { shown }, set: { tab = $0 })) {
                Text("Activity").tag(InspectorTab.activity)
                if !children.isEmpty { Text("Agents").tag(InspectorTab.agents) }
                Text("Details").tag(InspectorTab.details)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .padding(Space.p12)
            Rectangle().fill(Theme.stroke).frame(height: 1)
            if let model {
                switch shown {
                case InspectorTab.agents: agents(model, children)
                case InspectorTab.details: InspectorStats(fleet: fleet, key: key, model: model)
                default: events(model)
                }
            }
        }
        .layer(.pane)
    }

    private func agents(_ model: SessionModel, _ children: [ChildRef]) -> some View {
        var reports: [SessionId: [ChildReport]] = [:]
        for case .report(let report) in model.log { reports[report.sessionId, default: []].append(report) }
        return ScrollView {
            AgentReports(fleet: fleet, key: key, children: children, reports: reports, agent: $agent, open: open)
                .padding(Space.p12)
        }
    }

    @ViewBuilder
    private func events(_ model: SessionModel) -> some View {
        if model.timeline.isEmpty {
            EmptyState(symbol: "clock", title: "Nothing yet", message: "What the session does shows here.")
            Spacer(minLength: 0)
        } else {
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    HStack {
                        Text(showAll ? "\(model.timeline.count) events" : "\(model.stats.turns) \(model.stats.turns == 1 ? "turn" : "turns")")
                            .font(Theme.meta)
                            .foregroundStyle(Theme.tertiary)
                        Spacer()
                        Button(showAll ? "Show summary" : "Show all events") { showAll.toggle() }
                            .buttonStyle(.ghost)
                            .controlSize(.small)
                    }
                    .padding(.horizontal, Space.p12)
                    .padding(.vertical, Space.p8)
                    if showAll {
                        fullLog(model)
                    } else {
                        LazyVStack(alignment: .leading, spacing: Space.p20) {
                            ForEach(model.momentGroups.reversed()) { group in
                                MomentGroupView(group: group, running: group.turnId != nil && group.turnId == model.turn,
                                                fleet: fleet, key: key)
                            }
                        }
                        .padding(.horizontal, Space.p12)
                        .padding(.bottom, Space.p12)
                    }
                }
            }
        }
    }

    /// Every event, newest first, as the daemon recorded it.
    private func fullLog(_ model: SessionModel) -> some View {
        LazyVStack(alignment: .leading, spacing: 0) {
            ForEach(model.timeline.reversed()) { entry in
                HStack(alignment: .firstTextBaseline, spacing: Space.p8) {
                    Text(entry.at.formatted(date: .omitted, time: .shortened))
                        .font(Theme.meta.monospacedDigit())
                        .foregroundStyle(Theme.tertiary)
                        .frame(width: 52, alignment: .leading)
                    TranscriptText(entry.text, style: .caption, lineLimit: 3)
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, Space.p12)
                .padding(.vertical, Space.p6)
                RowDivider()
            }
        }
    }
}

/// The inspector's tabs, as kept between launches.
enum InspectorTab {
    static let activity = 0
    static let details = 1
    static let agents = 2
}

/// A turn's moments under its heading, or the moments between turns, on a rail.
private struct MomentGroupView: View {
    let group: MomentGroup
    /// Whether this is the turn running now.
    let running: Bool
    let fleet: Fleet
    let key: SessionKey

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            if let turn = group.turn {
                HStack(spacing: Space.p6) {
                    Text("Turn \(turn.number)")
                        .font(Theme.caption)
                        .foregroundStyle(Theme.secondary)
                    Spacer()
                    RelativeTime(date: turn.started)
                        .font(Theme.meta)
                        .foregroundStyle(Theme.tertiary)
                }
            }
            VStack(alignment: .leading, spacing: Space.p8) {
                ForEach(group.moments) { MomentRow(moment: $0, fleet: fleet, key: key) }
                if running, let turn = group.turn {
                    TimelineView(.periodic(from: .now, by: 1)) { context in
                        MomentLine(symbol: "ellipsis", tint: Theme.running, at: turn.started) {
                            Text("Running · \(InspectorFormat.duration(context.date.timeIntervalSince(turn.started)))")
                                .foregroundStyle(Theme.running)
                        }
                    }
                }
            }
            .background(alignment: .leading) {
                Rectangle().fill(Theme.stroke).frame(width: 1).padding(.leading, 8.5).padding(.vertical, 9)
            }
        }
    }
}

/// One moment: a small coloured icon on the rail, what happened, and when.
private struct MomentRow: View {
    let moment: Moment
    let fleet: Fleet
    let key: SessionKey

    var body: some View {
        switch moment.kind {
        case .created(let branch):
            line("sparkles", Theme.tertiary) { Text(branch.map { "Created on \($0)" } ?? "Created in the folder").foregroundStyle(Theme.secondary) }
        case .prompt(let text, let from):
            line(from == nil ? "person.fill" : "person.2.fill", from == nil ? Theme.secondary : Theme.child) {
                Text(text).foregroundStyle(Theme.text).lineLimit(3)
            }
        case .tools(let counts):
            line("wrench.and.screwdriver.fill", Theme.tertiary) {
                Text(Moment.toolLine(counts)).foregroundStyle(Theme.secondary).lineLimit(2)
            }
        case .turnEnded(let end, let duration, let error):
            switch end {
            case .completed:
                line("checkmark", Theme.success) { outcome("Completed", duration, Theme.success) }
            case .interrupted:
                line("stop.fill", Theme.waiting) { outcome("Interrupted", duration, Theme.secondary) }
            case .failed:
                line("xmark", Theme.failure) {
                    VStack(alignment: .leading, spacing: Space.p2) {
                        outcome("Failed", duration, Theme.failure)
                        if let error { Text(error).foregroundStyle(Theme.secondary).lineLimit(2) }
                    }
                }
            }
        case .handoff(let handoff):
            line("arrow.left.arrow.right", Theme.secondary) {
                let accounts = fleet.machines.first { $0.hostId == key.hostId }?.accounts ?? []
                let name = { (id: HostId?) in fleet.machineName(id, of: key) }
                HStack(spacing: Space.p6) {
                    HandoffSide(handoff: handoff, side: handoff.from, accounts: accounts, machineName: name)
                        .foregroundStyle(Theme.secondary)
                    Image(systemName: "arrow.right").foregroundStyle(Theme.tertiary)
                    HandoffSide(handoff: handoff, side: handoff.to, accounts: accounts, machineName: name)
                        .foregroundStyle(Theme.text)
                }
                .fontWeight(.medium)
                .lineLimit(1)
            }
        case .pr(let pr, let change):
            line("arrow.triangle.pull", pr.state.color) {
                Text("**#\(String(pr.number))** \(change) · \(pr.title)").foregroundStyle(Theme.text).lineLimit(2)
            }
        case .prUnlinked(let number):
            line("arrow.triangle.pull", Theme.tertiary) { Text(verbatim: "#\(number) unlinked").foregroundStyle(Theme.secondary) }
        case .approval(let summary):
            line("hand.raised.fill", Theme.attention) { Text(summary).foregroundStyle(Theme.text).lineLimit(2) }
        case .decided(let decision, let byUser):
            let by = byUser ? "" : " by the lead agent"
            switch decision {
            case .allow: line("checkmark.shield.fill", Theme.success) { Text("Allowed" + by).foregroundStyle(Theme.secondary) }
            case .deny: line("xmark.shield.fill", Theme.failure) { Text("Denied" + by).foregroundStyle(Theme.secondary) }
            case .expired: line("clock", Theme.tertiary) { Text("Approval expired").foregroundStyle(Theme.secondary) }
            }
        case .question(let text):
            line("questionmark.bubble.fill", Theme.attention) { Text(text).foregroundStyle(Theme.text).lineLimit(3) }
        case .answered(let text, let byUser):
            line("text.bubble.fill", Theme.secondary) {
                Text((byUser ? "Answered: " : "The lead agent answered: ") + text).foregroundStyle(Theme.secondary).lineLimit(2)
            }
        case .spawned(let child, let task):
            line("arrow.branch", Theme.child) {
                Text("Started **\(childName(child, task))**").foregroundStyle(Theme.text).lineLimit(2)
            }
        case .reported(let child, let summary):
            line("arrow.turn.down.left", Theme.child) {
                VStack(alignment: .leading, spacing: Space.p2) {
                    Text("\(childName(child, nil)) reported").foregroundStyle(Theme.secondary).lineLimit(2)
                    Text(ChildReport.preview(summary)).foregroundStyle(Theme.text).lineLimit(2)
                }
            }
        case .titled(let title):
            line("textformat", Theme.tertiary) { Text("Titled “\(title)”").foregroundStyle(Theme.secondary).lineLimit(2) }
        case .setting(let text):
            line("slider.horizontal.3", Theme.tertiary) { Text(text).foregroundStyle(Theme.secondary).lineLimit(2) }
        }
    }

    private func line(_ symbol: String, _ tint: Color, @ViewBuilder _ content: () -> some View) -> some View {
        MomentLine(symbol: symbol, tint: tint, at: moment.at, content: content)
    }

    private func outcome(_ word: String, _ duration: TimeInterval?, _ tint: Color) -> some View {
        Text(word).foregroundStyle(tint).fontWeight(.medium)
            + Text(duration.map { " · \(InspectorFormat.duration($0))" } ?? "").foregroundStyle(Theme.tertiary)
    }

    private func childName(_ child: SessionId, _ task: String?) -> String {
        fleet.session(fleet.child(child, of: key))?.title ?? task ?? String(child.suffix(6))
    }
}

/// The layout of a moment: icon, content, time.
private struct MomentLine<Content: View>: View {
    let symbol: String
    let tint: Color
    let at: Date
    @ViewBuilder let content: Content

    var body: some View {
        HStack(alignment: .top, spacing: Space.p8) {
            Image(systemName: symbol)
                .font(Theme.caption)
                .imageScale(.small)
                .foregroundStyle(tint)
                .frame(width: 18, height: 18)
                .background(Circle().fill(.ground))
                .overlay(Circle().strokeBorder(Theme.stroke))
            content
                .font(Theme.meta)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.top, Space.p2)
                .textSelection(.enabled)
            Text(at.formatted(date: .omitted, time: .shortened))
                .font(Theme.meta.monospacedDigit())
                .foregroundStyle(Theme.tertiary)
                .padding(.top, Space.p2)
                .help(at.formatted(date: .abbreviated, time: .standard))
        }
    }
}

enum InspectorFormat {
    /// "42s", "3m 12s", "1h 4m", "2d 5h".
    static func duration(_ seconds: TimeInterval) -> String {
        Elapsed.text(seconds)
    }
}

/// A session's numbers: tiles for the key ones, charts for where the time and the calls went,
/// and the session's settings.
private struct InspectorStats: View {
    let fleet: Fleet
    let key: SessionKey
    let model: SessionModel

    var body: some View {
        let stats = model.stats
        ScrollView {
            VStack(alignment: .leading, spacing: Space.p24) {
                details(stats)
                TimelineView(.periodic(from: .now, by: 30)) { context in
                    tiles(stats, now: context.date)
                }
                if !stats.turnLog.isEmpty { turns(stats) }
                if stats.createdAt != nil {
                    TimelineView(.periodic(from: .now, by: 30)) { context in time(stats, now: context.date) }
                }
                if !stats.tools.isEmpty { tools(stats) }
                if stats.approvals + stats.questions > 0 { requests(stats) }
                if !stats.modelUse.isEmpty { models(stats) }
                if let usage = fleet.machines.first(where: { $0.hostId == key.hostId })?.sessionUsage[key.sessionId] {
                    section("Now on the machine") {
                        KeyValueList(keyWidth: Self.keyWidth) {
                            KeyValueRow("CPU", "\(Int(usage.cpuPercent.rounded()))%")
                            KeyValueRow("Memory", ByteCountFormatter.string(fromByteCount: Int64(usage.memoryBytes), countStyle: .memory))
                            KeyValueRow("Processes", "\(usage.processes)")
                            ForEach(usage.containers, id: \.id) { KeyValueRow($0.name, "\($0.state)") }
                        }
                    }
                }
            }
            .padding(Space.p16)
        }
    }

    private static let keyWidth: CGFloat = 92

    private func tiles(_ stats: SessionStats, now: Date) -> some View {
        HStack(spacing: 0) {
            tile("Turns", "\(stats.turns)")
            tile("Working", InspectorFormat.duration(model.runTime(at: now)))
            tile("Prompts", "\(stats.prompts)")
            tile("Tools", "\(stats.tools.values.reduce(0, +))")
        }
        .padding(.vertical, Space.p8)
        .surface(radius: Radius.md)
    }

    private func tile(_ label: String, _ value: String) -> some View {
        VStack(spacing: Space.p2) {
            Text(value)
                .font(Theme.title.monospacedDigit())
                .foregroundStyle(Theme.text)
            Text(label).font(Theme.meta).foregroundStyle(Theme.tertiary)
        }
        .lineLimit(1)
        .minimumScaleFactor(0.7)
        .frame(maxWidth: .infinity)
        .accessibilityElement(children: .combine)
    }

    /// Each turn's length, coloured by how it ended; the last 40.
    private func turns(_ stats: SessionStats) -> some View {
        let shown = stats.turnLog.suffix(40)
        return section("Turns", trailing: "\(stats.completed) done · \(stats.interrupted) stopped · \(stats.failed) failed") {
            Chart(shown) { turn in
                BarMark(x: .value("Turn", "\(turn.number)"),
                        y: .value("Minutes", (turn.duration ?? model.runTime(at: .now) - stats.busy) / 60))
                    .foregroundStyle(by: .value("Ended", Self.word(turn.end)))
                    .cornerRadius(2)
            }
            .chartForegroundStyleScale(domain: Self.ends.map(\.0), range: Self.ends.map(\.1))
            .chartLegend(.hidden)
            .chartXAxis(.hidden)
            .chartYAxis {
                AxisMarks(position: .leading, values: .automatic(desiredCount: 3)) { value in
                    AxisGridLine().foregroundStyle(Theme.stroke)
                    AxisValueLabel { if let minutes = value.as(Double.self) { Text("\(minutes, specifier: "%.0f")m") } }
                        .foregroundStyle(Theme.tertiary)
                }
            }
            .frame(height: 90)
        }
    }

    private static let ends: [(String, Color)] = [
        ("Completed", Theme.success), ("Interrupted", Theme.waiting), ("Failed", Theme.failure), ("Running", Theme.running),
    ]

    private static func word(_ end: TurnEnd?) -> String {
        switch end {
        case .completed: "Completed"
        case .interrupted: "Interrupted"
        case .failed: "Failed"
        case nil: "Running"
        }
    }

    /// The session's life split into time in turns and time between them.
    private func time(_ stats: SessionStats, now: Date) -> some View {
        let working = model.runTime(at: now)
        let life = max(working, now.timeIntervalSince(stats.createdAt ?? now))
        let idle = life - working
        return section("Time", trailing: life > 0 ? "\(Int((working / life * 100).rounded()))% working" : nil) {
            VStack(alignment: .leading, spacing: Space.p6) {
                GeometryReader { proxy in
                    HStack(spacing: Space.p2) {
                        RoundedRectangle(cornerRadius: Radius.xs).fill(Theme.success)
                            .frame(width: life > 0 ? max(3, proxy.size.width * working / life) : 0)
                        RoundedRectangle(cornerRadius: Radius.xs).fill(Theme.idle)
                    }
                }
                .frame(height: 10)
                HStack(spacing: Space.p12) {
                    legend("Working", InspectorFormat.duration(working), Theme.success)
                    legend("Idle", InspectorFormat.duration(idle), Theme.idle)
                }
            }
        }
    }

    /// The most used tools, longest bar first.
    private func tools(_ stats: SessionStats) -> some View {
        let ranked = stats.toolRanking
        let shown = Array(ranked.prefix(8))
        return section("Tools", trailing: ranked.count > shown.count ? "top 8 of \(ranked.count)" : nil) {
            HStack(spacing: Space.p8) {
                VStack(alignment: .trailing, spacing: 0) {
                    ForEach(shown, id: \.name) { tool in
                        Text(tool.name).frame(height: 20).lineLimit(1).truncationMode(.middle)
                    }
                }
                .font(Theme.meta)
                .foregroundStyle(Theme.secondary)
                .frame(maxWidth: 90, alignment: .trailing)
                .fixedSize(horizontal: true, vertical: false)
                Chart(shown, id: \.name) { tool in
                    BarMark(x: .value("Calls", tool.count), y: .value("Tool", tool.name), height: .fixed(10))
                        .foregroundStyle(ToolKind(tool.name).color)
                        .cornerRadius(3)
                        .annotation(position: .trailing, spacing: 4) {
                            Text("\(tool.count)").font(Theme.meta.monospacedDigit()).foregroundStyle(Theme.tertiary)
                        }
                }
                .chartXAxis(.hidden)
                .chartYAxis(.hidden)
                .chartXScale(range: .plotDimension(endPadding: 24))
                .frame(height: CGFloat(shown.count) * 20)
            }
        }
    }

    /// Approvals by decision, and questions.
    private func requests(_ stats: SessionStats) -> some View {
        let parts: [(String, Int, Color)] = [
            ("Allowed", stats.allowed, Theme.success), ("Denied", stats.denied, Theme.failure),
            ("Expired", stats.expired, Theme.idle),
            ("Pending", max(0, stats.approvals - stats.allowed - stats.denied - stats.expired), Theme.attention),
        ].filter { $0.1 > 0 }
        return section("Requests", trailing: stats.questions > 0 ? "\(stats.questions) \(stats.questions == 1 ? "question" : "questions")" : nil) {
            VStack(alignment: .leading, spacing: Space.p6) {
                if stats.approvals > 0 {
                    GeometryReader { proxy in
                        HStack(spacing: Space.p2) {
                            ForEach(parts, id: \.0) { part in
                                RoundedRectangle(cornerRadius: Radius.xs).fill(part.2)
                                    .frame(width: max(3, (proxy.size.width - CGFloat(parts.count - 1) * 2) * CGFloat(part.1) / CGFloat(stats.approvals)))
                            }
                        }
                    }
                    .frame(height: 10)
                }
                HStack(spacing: Space.p12) {
                    legend("Approvals", "\(stats.approvals)", Theme.tertiary)
                    ForEach(parts, id: \.0) { legend($0.0, "\($0.1)", $0.2) }
                }
            }
        }
    }

    /// Time in turns by model.
    private func models(_ stats: SessionStats) -> some View {
        let uses = stats.modelUse
        let longest = uses.first?.time ?? 1
        return section("Models") {
            VStack(alignment: .leading, spacing: Space.p6) {
                ForEach(uses, id: \.self) { use in
                    VStack(alignment: .leading, spacing: Space.p4) {
                        HStack(spacing: Space.p4) {
                            if let provider = use.provider { ProviderMark(provider: provider, size: 11) }
                            Text(ModelCatalog.name(use.model ?? "", provider: use.provider)).lineLimit(1)
                            Spacer()
                            Text("\(use.turns) \(use.turns == 1 ? "turn" : "turns") · \(InspectorFormat.duration(use.time))")
                                .foregroundStyle(Theme.tertiary).monospacedDigit()
                        }
                        .font(Theme.meta)
                        .foregroundStyle(Theme.secondary)
                        GeometryReader { proxy in
                            RoundedRectangle(cornerRadius: Radius.xs).fill(Theme.secondary.opacity(0.55))
                                .frame(width: max(3, proxy.size.width * use.time / max(longest, 1)))
                        }
                        .frame(height: 4)
                    }
                }
            }
        }
    }

    /// What the session runs on and where, the header's detail: model, account, branch and
    /// the folder it works in.
    private func details(_ stats: SessionStats) -> some View {
        KeyValueList(keyWidth: Self.keyWidth) {
            KeyValueRow("Model", ModelCatalog.name(model.model ?? "", provider: model.provider))
            KeyValueRow("Account", model.accountId ?? "")
            KeyValueRow("Permissions", model.mode?.label ?? "")
            KeyValueRow("Branch", model.branch ?? "", mono: true)
            KeyValueRow("Worktree", model.worktree.map { ($0 as NSString).abbreviatingWithTildeInPath } ?? "", mono: true)
            if let origin = fleet.forkOrigins[key] {
                KeyValueRow("Forked from", "\(fleet.machineName(origin.hostId, of: key)) · …\(origin.sessionId.suffix(6))")
            }
            KeyValueRow("Created", stats.createdAt?.formatted(date: .abbreviated, time: .shortened) ?? "")
        }
        .padding(Space.p12)
        .surface()
    }

    private func section(_ title: String, trailing: String? = nil, @ViewBuilder _ content: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader(title: title) {
                if let trailing { Text(trailing).font(Theme.meta).foregroundStyle(Theme.tertiary).lineLimit(1) }
            }
            content()
        }
    }

    private func legend(_ label: String, _ value: String, _ tint: Color) -> some View {
        HStack(spacing: Space.p4) {
            Circle().fill(tint).frame(width: 6, height: 6)
            Text(label).foregroundStyle(Theme.tertiary)
            Text(value).foregroundStyle(Theme.secondary).monospacedDigit()
        }
        .font(Theme.meta)
        .lineLimit(1)
    }
}

/// What a tool does, by its name across providers, for its colour in the Tools chart.
enum ToolKind: Hashable {
    case shell, edit, read, search, web, agent, other

    init(_ name: String) {
        let name = name.lowercased()
        func any(_ words: [String]) -> Bool { words.contains { name.contains($0) } }
        self = if any(["bash", "shell", "exec", "command"]) { .shell }
            else if any(["edit", "write", "patch"]) { .edit }
            else if any(["web", "fetch", "browse"]) { .web }
            else if any(["grep", "glob", "search", "find", "list", "ls"]) { .search }
            else if any(["read", "view", "open"]) { .read }
            else if any(["task", "agent", "spawn"]) { .agent }
            else { .other }
    }

    var color: Color {
        switch self {
        case .shell: Theme.attention
        case .edit: Theme.success
        case .read: Theme.running
        case .search: Theme.limit
        case .web: Theme.merged
        case .agent: Theme.child
        case .other: Theme.idle
        }
    }
}
