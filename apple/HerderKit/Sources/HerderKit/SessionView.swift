import Herder
import SwiftUI

/// A session: its transcript live, what it asks pinned above the composer, and the controls
/// to prompt, interrupt, answer and switch.
// screen: session
struct SessionView: View {
    let fleet: Fleet
    let key: SessionKey
    var drafts: PromptDrafts = .shared
    /// Opens another session (a child); `nil` pushes it.
    var open: ((SessionKey) -> Void)?

    var body: some View {
        // A session a hub replicates is listed from its host or from the hub as they
        // connect and drop. The view stays as it is, and shows the copy that has the most of
        // the session: nothing it shows goes away for a connection.
        SessionPane(fleet: fleet, key: fleet.source(for: key), opened: key, drafts: drafts, open: open)
    }
}

extension EnvironmentValues {
    /// Lets hosted view tests mark a programmatic viewport move as a reader gesture.
    @Entry var observeTranscriptScroll: (@MainActor (
        @escaping @MainActor (Bool) -> Void, @escaping @MainActor () -> Bool
    ) -> Void)? = nil
}

/// The session `opened`, shown from `key`: itself, or another copy of it; see
/// `Fleet.source(for:)`. What the view keeps (its scroll, the draft, the terminal) goes by
/// `opened`, so it stays when `key` moves to another copy.
private struct SessionPane: View {
    let fleet: Fleet
    let key: SessionKey
    let opened: SessionKey
    let drafts: PromptDrafts
    /// Opens another session (a child); `nil` pushes it.
    var open: ((SessionKey) -> Void)?
    @State private var pushedFork: SessionKey?
    @State private var showsTerminal = false
    @State private var showsPRs = false
    /// The connection card of the session's machine, opened from the status line.
    @State private var showsConnection = false
    @AppStorage("listHidden") private var listHidden = false
    @Environment(\.pages) private var pages
    @AppStorage("inspectorShown") private var inspectorShown = false
    /// The inspector as a sheet, on compact width; not kept, unlike the pane.
    @State private var inspectorSheet = false
    @AppStorage("inspectorTab") private var inspectorTab = InspectorTab.activity
    /// The agent the inspector shows open on its Agents tab.
    @State private var inspectedAgent: SessionId?
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var sizeClass
    private var compact: Bool { sizeClass == .compact }
    #else
    private let compact = false
    #endif
    private var inspector: InspectorPresentation { InspectorPresentation(compact: compact) }
    /// The block at the top of the transcript, for the checkpoint rail.
    @State private var top = TranscriptTop()
    /// The reader follows the transcript's end; see `FollowsEnd`. A jump to a block stops it.
    @State private var followsEnd = true
    /// Where the reader is up the transcript, by the rows they read; see `TranscriptPlace`.
    @State private var place = TranscriptPlace()
    @State private var find = TranscriptFind()
    /// Queue and draft content scroll within a bounded area instead of hiding the transcript.
    @State private var controlsHeight: CGFloat = 0
    /// The folded blocks shown open, by id; outside the rows, so a row drawn again keeps them.
    @State private var expanded: Set<String> = []
    /// Each artifact's page height as last measured, kept for the same reason.
    @State private var pageHeights = PageHeights()
    /// The transcript's width, for its column's insets.
    @State private var transcriptWidth: CGFloat = 0

    var body: some View {
        let model = fleet.session(key)
        let listed = fleet.listed(key)
        let summary = fleet.lists.projects.lazy.flatMap(\.sessions).first { $0.key == listed }
        let passageComments = model.flatMap { model -> PassageComments? in
            guard !showsTerminal, readOnly(model, summary) == nil else { return nil }
            return drafts.passageComments(for: PromptDrafts.key(opened))
        }
        let blocks = fleet.transcript(key)
        let matches = find.shown ? find.matches(blocks) : []
        GeometryReader { pane in
        let controlsBudget = max(1, pane.size.height / 2)
        VStack(spacing: 0) {
            let parent = model?.parent == nil ? nil : fleet.parent(of: key)
            if let parent {
                ChildBanner(fleet: fleet, parent: parent, open: open)
            }
            if let machine = fleet.machines.first(where: { $0.hostId == key.hostId }),
               let actsFor = model?.parent == nil ? model?.actsFor : parent.flatMap({ fleet.session($0)?.actsFor }) {
                ActsForBanner(fleet: fleet, machine: machine, actsFor: actsFor)
            }
            header(model, summary)
            Rectangle().fill(Theme.stroke).frame(height: 1)
            if showsTerminal {
                TerminalPane(fleet: fleet, key: opened)
            } else {
            // The transcript takes the height the header and the controls leave. Asked how tall
            // it would be, a scroll view lays its whole content out to answer, at each size the
            // stack tries: on every token a turn streams.
            Color.clear.overlay {
            ScrollViewReader { proxy in
            ScrollView {
                // Lazy, with each block under its own id: a long session draws only the rows in
                // view, and rows added or grown above the reader do not move what they read.
                // Its jumps (the rail, Find, the arrow to the end) go unanimated: an animated one lands by
                // estimated heights, and with a row resizing as it lands, on rows the stack never
                // draws, blank until the reader scrolls.
                LazyVStack(alignment: .leading, spacing: Space.p16) {
                    if fleet.loadingEarlier(key) {
                        HStack(spacing: Space.p8) {
                            ProgressView().controlSize(.small).tint(Theme.secondary)
                            Text("Loading earlier messages").font(Theme.meta).foregroundStyle(Theme.tertiary)
                        }
                        .frame(maxWidth: .infinity)
                        .accessibilityIdentifier("loadingEarlier")
                    }
                    if model?.loaded != true && blocks.isEmpty {
                        VStack(spacing: Space.p8) {
                            ProgressView().controlSize(.small).tint(Theme.secondary)
                            Text("Loading messages").font(Theme.meta).foregroundStyle(Theme.tertiary)
                        }
                        .frame(maxWidth: .infinity).padding(Space.p40)
                    } else if blocks.isEmpty && model?.status != .waitingForCapacity && !asks(model, summary) {
                        // Not while a request waits below: the session has started, it asks.
                        EmptyState(symbol: "text.bubble", title: "No messages yet",
                                   message: "Send a message below to start.")
                    }
                    ForEach(blocks) { block in
                        TranscriptBlockView(block: block, fleet: fleet, key: key, open: open)
                            .environment(\.findHighlight, find.highlight(block.id))
                            // In the content's space, which scrolling does not change: only
                            // layout does.
                            .onGeometryChange(for: CGRect.self) { $0.frame(in: .named(TranscriptPlace.space)) } action: {
                                place.laid(block.id, $0)
                            }
                            .onDisappear { place.laid(block.id, nil) }
                    }
                    // A turn waiting for its usage limit to reset says so in its failure's card.
                    if model?.loaded == true && model?.status == .waitingForCapacity && model?.retryAt == nil {
                        let resources = fleet.machines.first { $0.hostId == key.hostId }?.resources
                        WaitingForCapacityNote(load: resources.map(TurnLoad.init)) { pages.open(.machine(key.hostId)) }
                    }
                    // The bottom margin is the stack's spacing above this row.
                    Color.clear.frame(height: 1).id(TranscriptEnd.id)
                }
                .scrollTargetLayout()
                // In the session's column, so a user's message ends on the composer's right edge.
                // By padding from the measured width, not `SessionColumnLayout`: a layout that
                // sizes the lazy stack itself left the end of a long session blank on the Mac.
                .padding(.leading, SessionColumn.insets(in: transcriptWidth).leading)
                .padding(.trailing, SessionColumn.insets(in: transcriptWidth).trailing)
                .padding(.top, SessionColumn.transcriptMargin)
                .coordinateSpace(.named(TranscriptPlace.space))
            }
            .scrollDismissesKeyboard(.interactively)
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { transcriptWidth = $0 }
            .accessibilityIdentifier("transcript")
            .modifier(FollowsEnd(key: opened, blocks: blocks, top: top, place: place, proxy: proxy, follows: $followsEnd))
            .id(opened)
            .environment(\.transcriptScroll) { id, anchor in jump(to: id, anchor: anchor, proxy) }
            .onChange(of: find.current) {
                guard let id = find.current else { return }
                // A match in a turn's folded work opens it.
                if let block = blocks.first(where: { $0.id == id }) { expanded.formUnion(find.opens(block)) }
                jump(to: id, anchor: .center, proxy)
            }
            .overlay(alignment: .topTrailing) {
                if find.shown {
                    FindBar(find: $find, matches: matches).padding(Space.p12)
                }
            }
            .overlay(alignment: .leading) {
                // Hover is how the rail reads; a phone has none, and no margin to spare. Not
                // built there either: the view builds it on every round a turn streams.
                if !compact, case let checkpoints = Checkpoints(blocks), checkpoints.items.count > 1 {
                    CheckpointRail(checkpoints: checkpoints, top: top) { id in jump(to: id, anchor: .top, proxy) }
                }
            }
            }
            }
            if let model {
                #if os(macOS)
                // The requests stay outside the composer's scroll: in it, a long question's card
                // took its whole height and scrolled its top, the question, out of view. Here a
                // card short of room gives way in its own text, as on the iPhone.
                if asks(model, summary) {
                    requests(model, summary)
                        .frame(maxHeight: controlsBudget, alignment: .bottom)
                        .modifier(ControlsColumn(top: Space.p8, bottom: 0))
                }
                ScrollView {
                    composer(model, summary)
                        .modifier(ControlsColumn(top: Space.p8, bottom: Space.p12))
                        .frame(maxWidth: .infinity)
                        .fixedSize(horizontal: false, vertical: true)
                        .onGeometryChange(for: CGFloat.self, of: { ceil($0.size.height) }) { height in
                            if height.isFinite, abs(controlsHeight - height) > 0.5 { controlsHeight = height }
                        }
                }
                .frame(height: min(controlsHeight > 0 ? controlsHeight : controlsBudget, controlsBudget))
                .scrollDisabled(controlsHeight <= controlsBudget)
                .defaultScrollAnchor(.bottom)
                .accessibilityIdentifier("session-controls-viewport")
                #else
                controls(model, summary)
                #endif
            }
            }
        }
        .environment(\.prLinks, PRLinks(linkablePRs))
        .environment(\.transcriptExpanded, $expanded)
        .environment(\.showAgents) { child in
            inspectedAgent = child
            inspectorTab = InspectorTab.agents
            switch inspector {
            case .pane: inspectorShown = true
            case .sheet: inspectorSheet = true
            }
        }
        .environment(\.pageHeights, pageHeights)
        .environment(\.passageComments, passageComments)
        .background(.ground)
        .safeAreaInset(edge: .trailing, spacing: 0) {
            if inspector == .pane && inspectorShown {
                HStack(spacing: 0) {
                    Rectangle().fill(Theme.stroke).frame(width: 1)
                    SessionInspector(fleet: fleet, key: key, agent: $inspectedAgent, open: openChild).frame(width: 300)
                }
            }
        }
        .onChange(of: opened) { old, _ in
            followsEnd = true
            place.reset()
            showsTerminal = false
            find = TranscriptFind()
            expanded = []
            inspectedAgent = nil
            pageHeights = PageHeights()
            showsPRs = false
            fleet.unwatch(old)
            fleet.watch(opened)
        }
        .onAppear { fleet.watch(opened) }
        .task(id: key) { await fleet.showLatest(key) }
        .onDisappear { fleet.unwatch(opened) }
        // Its keys are the menu bar's; a fork pushed over it takes them.
        .focusedSceneValue(\.sessionCommands, pushedFork == nil ? commands(model, passageComments: passageComments) : nil)
        .navigationDestination(isPresented: Binding(
            get: { pushedFork != nil }, set: { if !$0 { pushedFork = nil } }
        )) {
            if let key = pushedFork { SessionView(fleet: fleet, key: key, drafts: drafts) }
        }
        .sheet(isPresented: $inspectorSheet) {
            SessionInspector(fleet: fleet, key: key, agent: $inspectedAgent, open: openChild)
                .presentationDetents([.medium, .large])
                .layer(.sheet)
                .presentationBackground(Theme.sheet)
        }
        #if os(iOS)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar(.hidden, for: .tabBar)
        .toolbar {
            if compact {
                ToolbarItemGroup(placement: .topBarTrailing) {
                    prChip(inToolbar: true)
                    if let model { actionsMenu(model, threads: summary?.threads ?? [], inToolbar: true) }
                }
            }
        }
        #endif
        }
    }

    /// Scrolls the transcript to the block `id`. The reader no longer follows the end, unless
    /// the block is at it: the rows the jump lays out, resizing the content as it lands, would
    /// take them back there.
    private func jump(to id: String, anchor: UnitPoint, _ proxy: ScrollViewProxy) {
        followsEnd = false
        place.letGo()
        proxy.scrollTo(id, anchor: anchor)
    }

    // MARK: Header

    /// The header, between the transcript's left edge and the composer's right one: the title,
    /// the status and the branch, then a row of header buttons centred on the title's first
    /// line. On a phone the navigation bar holds the buttons, and the title gets the whole width.
    private func header(_ model: SessionModel?, _ summary: SessionSummary?) -> some View {
        SessionColumnLayout {
            if compact {
                heading(model, summary)
            } else {
                HStack(alignment: .titleLine, spacing: Space.p16) {
                    heading(model, summary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    buttons(model, summary)
                }
            }
        }
        // 12 points over the 28 point title line centre it in `Theme.headerHeight`, on the line
        // of the list pane's title and the sidebar's top bar.
        .padding(.vertical, compact ? Space.p4 : Space.p12)
        .frame(minHeight: compact ? nil : Theme.headerHeight)
    }

    /// The title, at most two lines on a Mac and whole on a phone, and the status line under it,
    /// never beside it. The branch shows under the composer,
    /// the rest of the session's detail in the inspector.
    private func heading(_ model: SessionModel?, _ summary: SessionSummary?) -> some View {
        VStack(alignment: .leading, spacing: Space.p4) {
            Text(summary?.title ?? model?.title ?? "Session")
                .font(Theme.page).foregroundStyle(Theme.text).lineLimit(compact ? nil : 2)
                .fixedSize(horizontal: false, vertical: true)
                .titleLine()
                .accessibilityAddTraits(.isHeader)
            // One line, so a narrow header truncates where it runs on rather than wrapping
            // its parts beside each other. A button: it opens the machine's connection card.
            Button { showsConnection = true } label: {
                HStack(spacing: Space.p6) {
                    StatusGlyph(state: model?.state ?? .idle, size: 7)
                    let detail = SessionHeading.detail(project: summary?.project, machine: summary?.machine,
                                                       archiving: fleet.archiving.contains(key))
                    if model?.status == .needsLogin {
                        NeedsSignInChip()
                        if !detail.isEmpty { Text(detail).foregroundStyle(Theme.tertiary).lineLimit(1) }
                    } else {
                        // Whole, else without the machine, else the state alone: never cut, so
                        // "Catching up…" beside it is the line's only ellipsis.
                        ViewThatFits(in: .horizontal) {
                            stateLine(model, detail)
                            if let project = summary?.project, !project.isEmpty, detail != project {
                                stateLine(model, project)
                            }
                            stateLine(model, "")
                        }
                    }
                    if let machine = fleet.machines.first(where: { $0.hostId == key.hostId }) {
                        SignalLabel(signal: ConnectionSignal(machine, among: fleet.machines))
                    }
                    CatchingUpMark(catchingUp: fleet.catchingUp(key), labelled: true)
                }
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .font(Theme.meta)
            .help("How this device reaches the machine")
            .accessibilityIdentifier("session-connection")
            .connectionCard(isPresented: $showsConnection, fleet: fleet, hostId: key.hostId, pages: pages)
        }
    }

    /// The session's state, then `detail` after a dot.
    private func stateLine(_ model: SessionModel?, _ detail: String) -> some View {
        (Text(model?.stateLabel ?? "")
            .foregroundStyle(model?.state == .needsYou ? Theme.attention : Theme.secondary)
         + Text(detail.isEmpty ? "" : " · " + detail).foregroundStyle(Theme.tertiary))
            .lineLimit(1)
    }

    /// The header's buttons, icons with their tooltips: the PRs, the terminal, find, the
    /// inspector, the list (on the Mac) and the session's menu, which holds the linked thread. They keep
    /// their size; the title, status and branch take what is left.
    private func buttons(_ model: SessionModel?, _ summary: SessionSummary?) -> some View {
        HStack(spacing: HeaderControl.spacing) {
            prChip(inToolbar: false)
            if ownsTerminal, model?.state != .archived {
                HeaderButton(symbol: showsTerminal ? "text.bubble" : "terminal", selected: showsTerminal) {
                    showsTerminal.toggle()
                }
                    .accessibilityLabel(showsTerminal ? "Chat" : "Terminal")
                    .help(showsTerminal ? "Back to the chat" : "A shell in this session's worktree", shortcut: .terminal)
            }
            if !showsTerminal {
                HeaderButton(symbol: "magnifyingglass", selected: find.shown) { toggleFind() }
                    .accessibilityLabel("Find in transcript")
                    .help("Find in the transcript", shortcut: .find)
            }
            HeaderButton(symbol: "info.circle", selected: inspector == .pane && inspectorShown) {
                showInspector()
            }
                .accessibilityLabel("Inspector")
                .help("Activity and details", shortcut: .inspector)
            #if os(macOS)
            HeaderButton(symbol: listHidden ? "sidebar.squares.left" : "rectangle.expand.vertical") {
                listHidden.toggle()
            }
                .accessibilityLabel(listHidden ? "Show the session list" : "Hide the session list")
                .help(listHidden ? "Show the session list" : "Give the session the whole width", shortcut: .sessionList)
            #endif
            if let model {
                actionsMenu(model, threads: summary?.threads ?? [], inToolbar: false)
            }
        }
        .fixedSize()
    }

    private var ownsTerminal: Bool {
        fleet.machines.first(where: { $0.hostId == opened.hostId })?.role == .owner
    }

    private func toggleFind() { find.shown.toggle() }

    /// The header buttons' actions, for the menu bar (`HerderCommands`), which holds their keys.
    private func commands(_ model: SessionModel?, passageComments: PassageComments?) -> SessionCommands {
        #if os(macOS)
        let list: (() -> Void)? = { listHidden.toggle() }
        #else
        let list: (() -> Void)? = nil
        #endif
        return SessionCommands(
            passageComments: passageComments,
            terminal: ownsTerminal && model?.state != .archived ? { showsTerminal.toggle() } : nil,
            showsTerminal: showsTerminal,
            find: showsTerminal ? nil : { toggleFind() },
            inspector: { showInspector() },
            list: list,
            listHidden: listHidden)
    }

    /// The pull requests `#123` in the transcript can name: the session tree's, then the
    /// project's, whose repository the rest are in.
    private var linkablePRs: [PullRequest] {
        let tree = PRRollup(of: key, session: fleet.session, children: fleet.lists.children).all
        let project = fleet.lists.projects.first { $0.sessions.contains { $0.key == key } }?
            .sessions.flatMap(\.prs) ?? []
        return tree + project
    }

    /// Opens a child from the inspector: beside the list, else pushed, closing the sheet.
    private func openChild(_ child: SessionKey) {
        inspectorSheet = false
        if let open { open(child) } else { pushedFork = child }
    }

    private func showInspector() {
        switch inspector {
        case .pane: inspectorShown.toggle()
        case .sheet: inspectorSheet = true
        }
    }

    /// The session tree's pull requests and their count, tinted by their state, opening their
    /// list.
    @ViewBuilder
    private func prChip(inToolbar: Bool) -> some View {
        let rollup = PRRollup(of: key, session: fleet.session, children: fleet.lists.children)
        if !rollup.all.isEmpty {
            Group {
                if inToolbar {
                    Button { showsPRs.toggle() } label: {
                        Label(rollup.chip, systemImage: "arrow.triangle.pull")
                            .labelStyle(.titleAndIcon)
                            .font(Theme.title.monospacedDigit())
                            .foregroundStyle(rollup.urgency.color)
                    }
                } else {
                    HeaderButton(symbol: "arrow.triangle.pull", title: rollup.chip, tint: rollup.urgency.color,
                                 selected: showsPRs) { showsPRs.toggle() }
                }
            }
            .help(rollup.summary)
            .accessibilityLabel(rollup.summary)
            .accessibilityIdentifier("pr-chip")
            // On compact width the popover adapts to a sheet, which PRList then frames.
            .popover(isPresented: $showsPRs, arrowEdge: .bottom) {
                PRList(fleet: fleet, key: key, rollup: rollup, presentation: PRListPresentation(compact: compact)) { child in
                    showsPRs = false
                    if let open { open(child) } else { pushedFork = child }
                }
                .presentationCompactAdaptation(.sheet)
            }
        }
    }

    /// The session's actions. In the phone's toolbar it also holds what the wide header shows
    /// as buttons and lines: the terminal, the inspector, the branch and the fork origin.
    private func actionsMenu(_ model: SessionModel, threads: [ThreadLink], inToolbar: Bool) -> some View {
        Menu {
            if inToolbar {
                Section {
                    if ownsTerminal, model.state != .archived {
                        Button(showsTerminal ? "Chat" : "Terminal",
                               systemImage: showsTerminal ? "text.bubble" : "terminal") { showsTerminal.toggle() }
                    }
                    Button("Inspector", systemImage: "info.circle") { showInspector() }
                    if !showsTerminal {
                        Button("Find in transcript", systemImage: "magnifyingglass") { toggleFind() }
                    }
                }
            }
            if let thread = threads.last(where: { $0.url != nil }), let url = thread.url.flatMap(URL.init) {
                Link(destination: url) {
                    Label("Open \(thread.kind.label) thread", systemImage: "bubble.left.and.text.bubble.right")
                }
                Divider()
            }
            if model.state != .archived {
                if model.turn != nil {
                    Button("Interrupt", systemImage: "stop.circle") { Task { await fleet.interrupt(key) } }
                }
                if model.state.renamable {
                    Button("Rename…", systemImage: "pencil") { fleet.renaming = key }
                }
                Divider()
                Button("Archive", systemImage: "archivebox") { Task { await fleet.archive(key) } }
                    .disabled(fleet.archiving.contains(key))
            }
        } label: {
            if inToolbar {
                Label("Session actions", systemImage: "ellipsis")
            } else {
                HeaderLabel(symbol: "ellipsis")
            }
        }
        .modifier(HeaderMenuStyle(applies: !inToolbar))
        .help("More actions")
        .accessibilityLabel("Session actions")
    }

    // MARK: Controls

    private func controls(_ model: SessionModel, _ summary: SessionSummary?) -> some View {
        VStack(spacing: Space.p8) {
            requests(model, summary)
            composer(model, summary)
        }
        .modifier(ControlsColumn(top: Space.p8, bottom: Space.p12))
    }

    /// What the session and its agents ask the user, over the composer.
    private func requests(_ model: SessionModel, _ summary: SessionSummary?) -> some View {
        VStack(spacing: Space.p8) {
            ChildRequests(fleet: fleet, key: key, open: open)
            if let request = pinned(model, summary) {
                // The composer takes the user's own answer, as it would with the card gone; each
                // answer brings in the next question, and Back the one before.
                RequestCard(request: request, fleet: fleet, showsSession: false,
                            answersInComposer: readOnly(model, summary) == nil)
                    .id(request.requestId)
                    .transition(.asymmetric(insertion: .move(edge: .trailing).combined(with: .opacity),
                                            removal: .opacity))
            }
        }
        .animation(.smooth(duration: 0.25), value: pinned(model, summary)?.requestId)
    }

    /// The composer, or why there is none.
    private func composer(_ model: SessionModel, _ summary: SessionSummary?) -> some View {
        VStack(spacing: Space.p8) {
            if let readOnly = readOnly(model, summary) {
                ComposerNote(text: readOnly, symbol: "lock")
                    .frame(minHeight: Theme.rowHeight)
                    .padding(.horizontal, Space.p12)
                    .surface(radius: Radius.lg)
            } else {
                if let away = Fleet.away(machine: summary?.machine, offline: summary?.machineOffline == true,
                                         reached: fleet.reachesHost(of: key)) {
                    ComposerNote(text: away, symbol: "wifi.slash")
                }
                Composer(fleet: fleet, key: key, draft: opened, model: model, drafts: drafts) { host, account in
                    Task {
                        guard let fork = await fleet.handOff(key, to: host, account: account) else { return }
                        if let open { open(fork) } else { pushedFork = fork }
                    }
                }
                // Its own box per session: switching sessions keeps what each had typed.
                .id(opened)
            }
        }
    }

    /// The oldest approval, else the oldest question, on any route, as the TUI pins them.
    /// Whether a request, the session's own or one of its agents', waits above the composer.
    private func asks(_ model: SessionModel?, _ summary: SessionSummary?) -> Bool {
        model.flatMap { pinned($0, summary) } != nil || !fleet.lists.requests(under: key).isEmpty
    }

    private func pinned(_ model: SessionModel, _ summary: SessionSummary?) -> PendingRequest? {
        let held = fleet.heldAnswers(key).map(\.questionId)
        return summary.flatMap { model.pinned($0, userOnly: false, held: held) }
    }

    /// Why the session cannot be driven from here, if it cannot. A host out of reach is not
    /// one: what is typed waits in the outbox and goes once the host is back.
    private func readOnly(_ model: SessionModel, _ summary: SessionSummary?) -> String? {
        if model.state == .moved { return "Moved to another machine. Read-only here." }
        if !fleet.drivable(key) { return "\(summary?.machine ?? "The machine") is reached only through its hub. Read-only here." }
        return nil
    }
}

/// The session's controls in the composer's column, on the ground.
private struct ControlsColumn: ViewModifier {
    let top: CGFloat
    let bottom: CGFloat

    func body(content: Content) -> some View {
        content
            .frame(maxWidth: SessionColumn.composer)
            .frame(maxWidth: .infinity)
            .padding(.horizontal, SessionColumn.composerMargin)
            .padding(.top, top)
            .padding(.bottom, bottom)
            .background(.ground)
    }
}

/// Keeps the transcript at its end while the reader is there, following what comes, the
/// session's history included as it loads. Scrolled up, nothing moves what they read, but for
/// a message they send, which it scrolls to; a round arrow takes them back to the end.
/// Tells `top` the block at the top of the view.
///
/// Scrolled up, the reader's place is the rows they read (`place`): whatever moves those rows
/// while the view stays, the view moves with them.
///
/// Whether the reader follows the end is theirs: only their own scrolling (or a jump to a
/// block) changes it, never content that grows or shrinks; scrolled up, by any amount, they
/// no longer follow it, until they scroll back to it, send or press the arrow. Going to the end scrolls to
/// `TranscriptEnd`, a row the lazy stack lays out where it lands, rather than to the end of
/// the content as the stack guesses its height: landed by a guess, rows measured smaller left
/// the view past the content's end, blank until the reader scrolled.
private struct FollowsEnd: ViewModifier {
    let key: SessionKey
    let blocks: [TranscriptBlock]
    let top: TranscriptTop
    let place: TranscriptPlace
    let proxy: ScrollViewProxy
    @Binding var follows: Bool
    @Environment(\.observeTranscriptScroll) private var observeTranscriptScroll
    /// The reader is scrolling: nothing moves the view under their hand.
    @State private var scrolling = false
    /// The view moves, by the reader's hand or a scroll of its own (to the top, from the
    /// status bar): its place is where it goes. Not observed.
    @State private var moving = Moving()
    /// When the reader's hand last moved the transcript: see `handJustMoved`.
    @State private var handAt: ContinuousClock.Instant?
    /// When the transcript last moved itself, to the end or back from past it.
    @State private var movedAt: ContinuousClock.Instant?
    /// The last geometry, for `toEnd` to check where it landed. Not observed.
    @State private var latest = LatestScrollState()
    /// Not observed: logging the scroll state redraws nothing.
    @State private var log = TranscriptLog()
    /// Set only to take the view back to the content's end from past it, and cleared once the
    /// view has moved: held, the scroll view took the view back to that offset as content came.
    @State private var position = ScrollPosition()

    /// The reader's hand moved the transcript a moment ago. On the Mac a wheel's scroll phase
    /// can end before the view has moved, or as it moves with a block that comes: the move
    /// short of the end that follows is still theirs, and going back to the end would undo it.
    private var handJustMoved: Bool {
        handAt.map { ContinuousClock.now - $0 < .milliseconds(500) } ?? false
    }

    /// Back to the content's end from past it, at the offset the geometry gives: the lazy stack
    /// had just measured rows smaller, or folded a turn's rounds away, and a jump to the end
    /// row then, mid-update, left it drawing nothing where it said the rows were.
    private func clamp(to state: TranscriptScrollState) {
        movedAt = .now
        position.scrollTo(y: state.endOffset)
    }

    /// To the end row; and if that lands short of the end, as it can on the stack's guess of
    /// where the row is, with nothing resizing after to say so, to the end's offset a moment
    /// later. A session opened 692 pt short of its end and stayed there.
    private func toEnd() {
        movedAt = .now
        proxy.scrollTo(TranscriptEnd.id, anchor: .bottom)
        // Short by any amount: a jump to the end row also lands a point short, and the exact
        // move the geometry asks for then can be lost to the next layout.
        // Not once the reader's hand or wheel has moved it: the geometry kept is from before
        // their move, which SwiftUI reports later, and going to its end took back a wheel's
        // first tick up.
        onMainRunLoop(after: 0.15) {
            guard follows, !scrolling, !wheeled, !handJustMoved, let state = latest.state, !state.fits,
                  state.shortOfEnd else { return }
            clamp(to: state)
        }
    }

    /// Jumps to the end row again every 150 ms while the transcript follows its end and draws
    /// nothing, `tries` times at most. One jump can land in the middle of the update that left
    /// it blank and do nothing, and then nothing moved it until the next resize: a queued
    /// prompt's send on CI stayed blank 11 s. A jump that lands mid-update again is followed by
    /// the next.
    ///
    /// Up the transcript it goes back to the last block the reader saw: a long coordinator of
    /// tall reports, each laid out in full and folded once measured, left an iPhone blank from
    /// the header to the composer, with only the arrow to the end, and nothing moved it. The
    /// reader's own scroll keeps that block the one nearest where they are.
    private func mendBlank(tries: Int = 20) {
        onMainRunLoop(after: 0.15) {
            guard tries > 0, !scrolling, latest.blank else { return }
            if follows {
                toEnd()
            } else if !moving.now && !handJustMoved && !wheeled {
                // Not while the view still moves: rows flicked past can show none for a frame,
                // and going back then took the flick back by hundreds of points.
                backToSeen()
            }
            mendBlank(tries: tries - 1)
        }
    }

    /// To the last block the reader saw, at the top of the view.
    private func backToSeen() {
        guard let seen = latest.seen else { return }
        log.kept(drift: nil, key: key)
        place.letGo()
        proxy.scrollTo(seen, anchor: .top)
    }

    /// A mouse's wheel moved a view a moment ago: one with no scroll phase, on the Mac, is the
    /// reader's hand all the same, and the view's place is where it takes it.
    private var wheeled: Bool {
        #if os(macOS)
        Fleet.scrolling
        #else
        false
        #endif
    }

    /// The last wheel event of the scroll that just ended went up the transcript. Its own
    /// events only: one from before the scroll began is another's.
    private var wheeledUp: Bool {
        #if os(macOS)
        Fleet.lastScrollUp && Fleet.lastScroll.timeIntervalSince(moving.began) > -Fleet.scrollSettles
        #else
        false
        #endif
    }

    /// Checks the reader's place once the layout under way is done: the rows and the view
    /// report their moves one at a time, the view's before or after its rows'.
    private func checkPlaceSoon() {
        guard !place.checking else { return }
        place.checking = true
        onMainRunLoop(after: 0) {
            place.checking = false
            checkPlace()
        }
    }

    /// Up the transcript, takes the view to what the reader read where the rows moved from
    /// under it; else takes where they are as their place.
    private func checkPlace() {
        guard let state = latest.state else { return }
        let readerMoves = scrolling || moving.now || handJustMoved || wheeled
        guard !follows, !readerMoves || place.cameAbove else {
            place.hold(state.visible)
            return
        }
        switch place.place(in: state.visible) {
        case .kept:
            place.hold(state.visible)
        case .moved(let drift):
            log.kept(drift: drift, key: key)
            position.scrollTo(y: state.offsetY + drift)
        case .outOfLayout(let id):
            log.kept(drift: nil, key: key)
            proxy.scrollTo(id, anchor: .top)
        }
    }

    private func scrollPhaseChanged(_ phase: ScrollPhase, state: TranscriptScrollState?) {
        // Not `tracking`, a finger resting on it before any scroll: a long press to
        // select text is not the reader leaving the end, and the arrow it showed came up
        // under the edit menu.
        let byReader = [ScrollPhase.interacting, .decelerating].contains(phase)
        if phase != .idle && !moving.now { moving.began = .now }
        moving.now = phase != .idle
        if byReader || scrolling { handAt = .now }
        log.phase(String(describing: phase), key: key)
        if byReader && !scrolling { follows = false }
        if !byReader && scrolling {
            // A wheel's phase can end before its upward tick moves the view. Keep the
            // end anchor off until the tick lands instead of anchoring at the old offset.
            if !wheeledUp, let state { follows = state.atEnd(within: TranscriptScrollState.endSlack) }
            // Let go over rows never drawn: nothing else would tell of it again.
            if latest.blank { mendBlank() }
        }
        scrolling = byReader
    }

    func body(content: Content) -> some View {
        content
            .scrollPosition($position)
            .defaultScrollAnchor(.bottom, for: .initialOffset)
            .defaultScrollAnchor(.bottom, for: .alignment)
            // Anchored at the bottom, growth anywhere pushes what is read up; unanchored, the
            // view keeps its offset, and a lazy stack keeps the rows in view where they are.
            .defaultScrollAnchor(follows ? .bottom : nil, for: .sizeChanges)
            .onScrollTargetVisibilityChange(idType: String.self, threshold: 0.01) { ids in
                let ids = ids.filter { $0 != TranscriptEnd.id }
                top.id = ids.first
                if let first = ids.first { latest.seen = first }
                log.visible(ids, blocks: blocks.count, key: key)
                latest.blank = TranscriptScrollState.blank(visible: ids.count, blocks: blocks.count)
                // Blank at the end: the lazy stack guessed its content taller (as the composer
                // grew a line, or a turn folded) and the bottom anchor took the view to where no
                // row was laid out, for seconds, until the reader scrolled. The end row is laid
                // out where a jump to it lands; after this update, not in the middle of it.
                if follows && latest.blank {
                    Task { @MainActor in toEnd() }
                    mendBlank()
                } else if latest.blank && !scrolling {
                    mendBlank()
                }
            }
            // The reader's hand on the transcript lets go of the end at once: anchored at the
            // bottom, each block that came as they dragged up the first points took them back
            // down, and a session that streams never let them leave. They follow it again if
            // they let go at the end.
            .onScrollPhaseChange { _, phase, context in
                scrollPhaseChanged(phase, state: TranscriptScrollState(context.geometry))
            }
            .onScrollGeometryChange(for: TranscriptScrollState.self, of: { TranscriptScrollState($0) }) { old, state in
                log.geometry(state, blocks: blocks.count, key: key)
                latest.state = state
                // A clamp has moved the view: let go of its offset.
                if position.y != nil { position = ScrollPosition() }
                checkPlaceSoon()
                guard !scrolling else { return }
                #if os(macOS)
                // A lazy stack can report the resize before it reports the upward offset.
                let readerScrolled = wheeled || handJustMoved
                #else
                // A tap on the status bar scrolls to the top without a drag.
                let readerScrolled = handJustMoved || state.endOffset == old.endOffset
                #endif
                var next = state.follow(from: old, follows: follows, readerScrolled: readerScrolled)
                // A move up and away from the end, a moment after the transcript moved itself, is
                // that move landing on the stack's guess of its height, not the reader leaving:
                // taken as theirs, a session opened short of its end and stayed there. Unless a
                // wheel moved it: its first tick moves the view before its phase says so, and
                // was undone whenever the view had just gone to the end, as it does while a
                // session streams.
                if follows && !next.follows, !wheeled, let movedAt, ContinuousClock.now - movedAt < .milliseconds(500) {
                    next = TranscriptScrollState.Follow(follows: true, move: .toEnd)
                }
                follows = next.follows
                switch next.move {
                case .none: break
                case .toEnd where handJustMoved:
                    follows = false
                case .toEnd: toEnd()
                case .exact: clamp(to: state)
                case .clamp:
                    // Past the content's end, blank: what the owner's transcript did. Told, then
                    // mended.
                    log.pastEnd(state, shrank: state.shrankFromUnder(old), blocks: blocks.count, key: key)
                    clamp(to: state)
                }
            }
            .onChange(of: follows) { _, follows in
                log.atEnd(follows, blocks: blocks.count, key: key)
            }
            .onAppear {
                log.appeared(key, blocks: blocks.count)
                place.rowsMoved = { checkPlaceSoon() }
                observeTranscriptScroll?({ active in
                    scrollPhaseChanged(active ? .interacting : .idle, state: latest.state)
                }, {
                    latest.state?.atEnd(within: TranscriptScrollState.endSlack) == false
                })
            }
            .onChange(of: blocks.count) { old, new in
                log.blocks(from: old, to: new, key: key)
            }
            .onChange(of: blocks.first?.id) { old, _ in
                if old != nil { place.cameAbove = true }
            }
            // A message the reader sends shows where they look for it, at the end, even when
            // they had scrolled up: out of view it looks lost.
            .onChange(of: blocks.lastSentAt) { old, sent in
                guard let sent, sent > old ?? .distantPast else { return }
                follows = true
                toEnd()
            }
            .overlay(alignment: .bottom) {
                // One small round arrow while the reader is up the transcript, as in Messages.
                if !follows {
                    IconButton(symbol: "arrow.down", help: "Jump to latest", bordered: true) {
                        follows = true
                        toEnd()
                    }
                    .floating()
                    .padding(.bottom, Space.p12)
                    .transition(.opacity)
                    .accessibilityIdentifier("transcript-new")
                }
            }
    }
}

/// Runs `body` on the main run loop `delay` seconds from now. Not a main-actor `Task`, which
/// waits behind every job queued on the main actor: in HerderKit's tests, whose windows lay out
/// in a run loop each test runs, the check after a jump to the end came 20 s late, after the
/// test had found the view still and short of its end.
@MainActor private func onMainRunLoop(after delay: TimeInterval, _ body: @escaping @MainActor () -> Void) {
    let timer = Timer(timeInterval: delay, repeats: false) { _ in MainActor.assumeIsolated { body() } }
    RunLoop.main.add(timer, forMode: .common)
}

/// Whether the transcript's view moves now, kept where setting it redraws nothing.
@MainActor private final class Moving {
    var now = false
    /// When the view last began to move.
    var began = Date.distantPast
}

/// The transcript's last geometry, kept where reading it redraws nothing.
@MainActor private final class LatestScrollState {
    var state: TranscriptScrollState?
    /// Whether the last blocks in view were none, though the transcript has some.
    var blank = false
    /// The block last at the top of the view: where the reader was, should it go blank.
    var seen: String?
}

/// The transcript's last row: its bottom margin, under the last block by the stack's spacing.
/// Following the end scrolls to it.
private enum TranscriptEnd {
    static let id = "transcript-end"
}

/// The prompt box of a session: model and permissions in the box, where it runs and on which
/// account under it; with a question pending it answers it.
private struct Composer: View {
    let fleet: Fleet
    let key: SessionKey
    /// The session as it was opened, which its draft is kept by: `key` may be another copy.
    let draft: SessionKey
    let model: SessionModel
    let drafts: PromptDrafts
    /// Hands the session off to a machine, on an account or the machine's default.
    let handOff: (HostId, AccountId?) -> Void
    @Environment(\.passageComments) private var passageComments
    @State private var text = ""
    @State private var images: [Herder.Image] = []
    @State private var files: [PromptFile] = []

    var body: some View {
        let _ = ComposerRuns.bodies[draft, default: 0] += 1
        let machine = fleet.machines.first { $0.hostId == key.hostId }
        let accounts = machine?.accounts ?? []
        let account = accounts.first { $0.accountId == model.accountId }
        // The provider is the session's; its account menu moves it to another provider's account.
        let current = ModelCatalog.Choice(provider: model.provider ?? "", model: model.model ?? "")
        VStack(alignment: .leading, spacing: Space.p6) {
            if model.state == .archived {
                ComposerNote(text: "Archived. Sending a message brings it back.", symbol: "archivebox")
                    .padding(.horizontal, Space.p16)
            }
            // Held messages show in the transcript, above the failure that holds them.
            let queue = model.status == .needsLogin ? [] : model.waiting(in: fleet.queue(of: key))
            if !queue.isEmpty {
                QueueTray(fleet: fleet, key: key, queue: queue, running: model.turn != nil)
            }
            ComposerBox(
                text: $text,
                images: $images,
                files: $files,
                placeholder: placeholder,
                tint: model.parent != nil ? Theme.child : nil,
                models: fleet.modelGroups(on: key.hostId, providers: model.provider.map { [$0] } ?? [],
                                          current: current, offersDefault: false),
                current: current,
                mode: model.mode,
                running: model.turn != nil,
                choose: { choice in
                    guard let account else { return }
                    Task { await fleet.switchSession(key, to: account, model: choice.model) }
                },
                settings: [accountSection(accounts), machineSection],
                skills: fleet.skills(of: key),
                setMode: { mode in Task { await fleet.setMode(mode, of: key) } },
                send: send,
                stop: { Task { await fleet.interrupt(key) } }
            ) {
                FooterMenu(section: machineSection, text: handoffText ?? machine?.name ?? "Machine",
                           help: "Where it runs; pick another machine to hand it off there",
                           busy: handoffText != nil)
                FooterMenu(section: accountSection(accounts), text: account.map(SettingsOption.title(of:)) ?? model.accountId ?? "")
                Spacer()
                if let branch = model.branch {
                    // Whole or not at all: the inspector's details name it too.
                    ViewThatFits(in: .horizontal) {
                        Label(branch, systemImage: "arrow.triangle.branch").lineLimit(1).fixedSize()
                        // An EmptyView contributes no candidate for ViewThatFits to select.
                        Color.clear.frame(width: 0, height: 0).accessibilityHidden(true)
                    }
                    .layoutPriority(-1)
                }
            }
            if let refusal = fleet.refusals[key] {
                Text(refusal).font(Theme.meta).foregroundStyle(Theme.failure).padding(.horizontal, Space.p16)
            }
        }
        .onAppear {
            if let kept = drafts.load(PromptDrafts.key(draft)) {
                text = kept.text
                images = kept.herderImages
                files = kept.promptFiles
            }
        }
        // Not read here: a keystroke then runs only what shows the text, not this body.
        .background {
            DraftKeeper(text: $text, images: $images, files: $files, comments: passageComments, drafts: drafts,
                        key: PromptDrafts.key(draft))
        }
    }

    /// The machine's accounts, the session's provider's first; picking one moves the session to
    /// it, onto another provider's default model when it is another provider's, as the model
    /// button then shows.
    private func accountSection(_ accounts: [Account]) -> SettingsSection {
        let ordered = accounts.filter { $0.provider == model.provider } + accounts.filter { $0.provider != model.provider }
        return SettingsSection.accounts(ordered, current: model.accountId) { id in
            guard let other = accounts.first(where: { $0.accountId == id }) else { return }
            Task { await fleet.switchSession(key, to: other, model: "") }
        }
    }

    /// The machines; picking another hands the session off to it.
    private var machineSection: SettingsSection {
        fleet.machineSection(for: key, provider: model.provider, forkable: forkable, handOff: handOff)
    }

    /// "Handing off to …" while the session is being handed off.
    private var handoffText: String? {
        guard let target = fleet.handoffs[key] else { return nil }
        if target == key.hostId { return "Forking…" }
        return "Handing off to \(fleet.machines.first { $0.hostId == target }?.name ?? target)…"
    }

    /// A child session stays with its parent; a session forks once it has loaded.
    private var forkable: Bool { model.loaded && model.parent == nil }

    private var placeholder: String {
        if case .question(_, let choices, _) = model.questions.first?.kind {
            return choices.isEmpty ? "Type an answer…" : "Type your own answer…"
        }
        if model.status == .needsLogin { return "Messages you send now wait with the others" }
        if model.parent != nil {
            return model.turn != nil ? "Queue a message for this child session…" : "Message this child session…"
        }
        return model.turn != nil ? "Queue a follow-up…" : "Ask for changes or send a follow-up"
    }

    private func send() {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let (images, files) = (images, files)
        guard !text.isEmpty || !images.isEmpty || !files.isEmpty else { return }
        self.text = ""
        self.images = []
        self.files = []
        drafts.save(PromptDrafts.Content(text: "", images: []), for: PromptDrafts.key(draft))
        if model.state == .archived {
            Task { await fleet.unarchiveAndSubmit(text, images: images, files: files, to: key) }
        } else {
            Task { await fleet.submit(text, images: images, files: files, to: key) }
        }
    }
}

/// How often each session's composer ran its body: what a keystroke costs, counted, so a test
/// holds it down on any machine.
@MainActor enum ComposerRuns {
    static var bodies: [SessionKey: Int] = [:]
}

/// Keeps the composer's draft a moment after the last keystroke, and at once on leaving.
private struct DraftKeeper: View {
    @Binding var text: String
    @Binding var images: [Herder.Image]
    @Binding var files: [PromptFile]
    let comments: PassageComments?
    let drafts: PromptDrafts
    let key: String

    var body: some View {
        Color.clear
            .task(id: content) {
                guard (try? await Task.sleep(for: .milliseconds(300))) != nil else { return }
                drafts.save(content, for: key)
            }
            .onDisappear { drafts.save(content, for: key) }
    }

    private var content: PromptDrafts.Content {
        PromptDrafts.Content(text: text, images: images, files: files, comments: comments?.items ?? [])
    }
}

/// The amber "Needs sign-in" chip on the status line of a session whose account is signed out.
struct NeedsSignInChip: View {
    var body: some View {
        Badge("Needs sign-in", symbol: "exclamationmark.circle.fill", tone: .warning)
            .accessibilityIdentifier("needs-sign-in")
    }
}

/// A line above the composer saying why it is held or limited: archived, out of reach,
/// read-only.
private struct ComposerNote: View {
    let text: String
    let symbol: String

    var body: some View {
        Label(text, systemImage: symbol)
            .font(Theme.meta)
            .foregroundStyle(Theme.secondary)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// A new session's empty chat: what it asks, the prompt box with the model and permissions
/// preselected, and where it runs under it; the first message creates the session. With a
/// connected hub, a project's draft runs on Best machine (`BestMachine`) unless another machine is
/// picked: it then says why
/// its request waits, with Cancel, or where it starts, and opens the session once placed.
// screen: draft-session
struct DraftSessionView: View {
    let fleet: Fleet
    let draft: Draft
    let created: (SessionKey) -> Void
    /// Moves the draft to another project, picked from its heading.
    let moved: (Draft) -> Void
    /// Where the prompt goes as it is typed, for the draft's card in the list beside it.
    var typed: Binding<String>?
    @State private var hostId: HostId = ""
    /// The provider and model it starts on; picking another provider's model switches to it.
    @State private var choice = ModelCatalog.Choice(provider: "", model: "")
    /// The account picked in the menu; while it is not the provider's on this machine, the
    /// default account starts the session.
    @State private var accountId: AccountId?
    @State private var mode: PermissionMode = .fullAccess
    @State private var text = ""
    @State private var images: [Herder.Image] = []
    @State private var files: [PromptFile] = []
    @State private var error: String?
    /// What the machine lacks that the start failed on, said plainly in place of `error`, with
    /// the machine's own words behind Details.
    @State private var need: (what: HostNeed, words: String)?
    @State private var details: Toast?
    /// The first message while the session is being created.
    @State private var starting: String?
    /// The fleet's start of the session, followed while this view is open.
    @State private var sent: Task<Result<SessionKey, any Error>, Never>?
    @State private var picking = false
    /// The hub picks the machine, the default for a project's draft while a hub is connected;
    /// `hostId` still sets the menus' defaults.
    @State private var best = true
    /// On the best machine, the request once the hub took it, as its `placements` last said.
    @State private var placement: Placement?
    /// A request for the best machine is on its way to the hub, or waits there.
    @State private var placing = false
    /// The heading's sizes, which follow the reader's text size.
    @ScaledMetric(relativeTo: .title) private var headingSize: CGFloat = 24
    @ScaledMetric(relativeTo: .title) private var wideHeadingSize: CGFloat = 30
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var sizeClass
    /// A phone's width: the chat sits closer to the edges and the footer says less.
    private var compact: Bool { sizeClass == .compact }
    #else
    private let compact = false
    #endif

    private var machine: Machine? { fleet.machines.first { $0.hostId == hostId } }
    /// The hub that would place it on the best machine: a project's draft only.
    private var hub: Machine? { draft.projectId == nil ? nil : BestMachine.hub(in: fleet.machines) }
    private var onBest: Bool { best && hub != nil }
    /// Machines the draft can run on: every connected one that is not a hub. One without the
    /// project clones it on start (`Fleet.start`), so a machine just added runs it right away;
    /// `blocker` says when it cannot.
    private var machines: [Machine] {
        fleet.machines.filter { $0.connection == .connected && $0.hosts.isEmpty }
    }
    /// Why the draft cannot start on `machine`, which lacks its project: only a project with a
    /// remote is cloned, and only by the machine's owners. A path or a chat starts anywhere.
    private func blocker(_ machine: Machine) -> String? {
        guard let projectId = draft.projectId, !machine.projects.contains(where: { $0.projectId == projectId })
        else { return nil }
        if ProjectReach(projectId: projectId, machines: fleet.machines).remote == nil { return "No clone" }
        return machine.role == .owner ? nil : "Owner only"
    }
    /// The account the session starts on.
    private var account: Account? {
        machine?.accounts.first { $0.accountId == accountId && $0.provider == choice.provider }
            ?? fleet.defaultAccount(on: hostId, projectId: draft.projectId, provider: choice.provider)
    }
    private var place: String {
        fleet.machines.lazy.flatMap(\.projects).first { $0.projectId == draft.projectId }?.name
            ?? draft.repo.map { URL(fileURLWithPath: $0).lastPathComponent } ?? ""
    }

    var body: some View {
        VStack(spacing: 28) {
            Spacer()
            if let starting {
                VStack(alignment: .trailing, spacing: 10) {
                    if !starting.isEmpty {
                        Text(starting)
                            .foregroundStyle(Theme.onBubble)
                            .padding(.horizontal, 14).padding(.vertical, 10)
                            .background(Theme.bubble, in: .rect(cornerRadius: 18))
                    }
                    if placing {
                        placementStatus
                    } else {
                        HStack(spacing: 8) {
                            ProgressView().controlSize(.small).tint(Theme.secondary)
                            Text("Starting a session on \(machine?.name ?? "the machine")…").foregroundStyle(Theme.secondary)
                        }
                        .font(.footnote)
                    }
                }
                .frame(maxWidth: 760, alignment: .trailing)
                .frame(maxWidth: .infinity, alignment: .trailing)
                .transition(.asymmetric(
                    insertion: .offset(y: 40).combined(with: .opacity).animation(.smooth(duration: 0.35).delay(0.25)),
                    removal: .opacity
                ))
            } else {
                heading.transition(.opacity)
            }
            // Always present, so on send it slides down to where the session's composer sits.
            ComposerBox(
                text: $text,
                images: $images,
                files: $files,
                placeholder: draft.isChat ? "Ask anything" : "Ask for changes, or describe what to build",
                models: fleet.modelGroups(on: hostId, providers: fleet.providers(on: hostId), current: choice,
                                          offersDefault: true),
                current: choice,
                mode: mode,
                running: false,
                choose: { choice = $0 },
                settings: [accountSection, machineSection],
                skills: fleet.draftSkills(on: hostId, account: account?.accountId),
                setMode: { mode = $0 },
                send: start,
                stop: {},
                draftKey: draft.key
            ) {
                FooterMenu(section: machineSection, text: onBest ? "Best machine" : machine?.name ?? "", help: "Where it runs")
                FooterMenu(section: accountSection,
                           text: onBest ? "Any \(ModelCatalog.providerName(choice.provider)) account"
                               : account.map(SettingsOption.title(of:)) ?? "No account",
                           help: onBest ? "The machine picked starts it on one of its accounts" : "The account it signs in with")
                // A chat works in a folder of its own, with nothing to branch from.
                if !draft.isChat {
                    Label("New worktree", systemImage: "folder.badge.plus").lineLimit(1).fixedSize()
                }
                Spacer()
                // Where it branches from goes without saying on a phone, which has no room for it.
                if !compact && !draft.isChat {
                    Label("From the default branch", systemImage: "arrow.triangle.branch").lineLimit(1)
                }
            }
            .frame(maxWidth: 760)
            .disabled(starting != nil)
            if let need, let machine {
                let title = need.what.title(on: machine.name, project: true)
                Callout(tone: .warning, title: title,
                        message: need.what.fix(on: machine.name, asked: fleet.developerToolsAsked.contains(machine.hostId))) {
                    HostNeedFix(fleet: fleet, machine: machine, need: need.what)
                    Button("Details") { details = Toast(text: title, detail: need.words, failed: true) }
                        .buttonStyle(.secondary)
                }
                .frame(maxWidth: 760)
            } else if let error {
                Text(error).font(.footnote).foregroundStyle(Theme.failure)
            }
            if starting == nil {
                Spacer()
            }
        }
        .padding(.horizontal, compact ? 12 : 24)
        .padding(.bottom, starting == nil ? 0 : 10)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(.ground)
        .sheet(item: $details) { ToastDetails(toast: $0) }
        // The need was the machine's the start failed on.
        .onChange(of: hostId) { need = nil }
        .onAppear {
            hostId = draft.hostId
            choice = fleet.draftChoice(on: hostId, projectId: draft.projectId)
            mode = fleet.machines.first { $0.hostId == draft.hostId }?.projects
                .first { $0.projectId == draft.projectId }?.defaultPermissionMode ?? ModePreference.mode(for: draft)
            if let kept = PromptDrafts.shared.load(draft.key) {
                text = kept.text
                images = kept.herderImages
                files = kept.promptFiles
            }
            // A request of yours still waiting for the project is picked up again.
            if let pending = BestMachine.pending(for: draft.projectId, in: fleet.machines) {
                best = true
                placement = pending
                placing = true
                starting = ""
            }
        }
        // The hub's placements carry the request on, to the session once placed.
        .onChange(of: hub?.placements ?? []) { follow() }
        // Kept a moment after the last keystroke, and at once on leaving; not while the
        // session is starting, so a sent prompt is not kept again.
        .task(id: draftContent) {
            guard starting == nil, (try? await Task.sleep(for: .milliseconds(300))) != nil else { return }
            PromptDrafts.shared.save(draftContent, for: draft.key)
        }
        .onChange(of: text, initial: true) { typed?.wrappedValue = text }
        // A machine's accounts can come after the draft opens: a hub's logins do once the
        // machine has fetched them from its hub, so a machine just set up has none at first.
        // A draft with no provider yet, or one the machine has no account of now, takes the
        // machine's default as they come.
        .onChange(of: fleet.providers(on: hostId)) {
            if !hostId.isEmpty { choice = fleet.draftChoice(choice, movedTo: hostId, projectId: draft.projectId) }
        }
        // Cancelled on leaving: the session then starts without pulling you back to it.
        .task(id: sent) {
            if let sent { await follow(sent) }
        }
        .onDisappear {
            if starting == nil { PromptDrafts.shared.save(draftContent, for: draft.key) }
        }
        // A phone shows the draft full screen; the picker pushes there rather than open over it.
        .sheet(isPresented: Binding(get: { picking && !compact }, set: { picking = $0 })) {
            ProjectPicker(fleet: fleet, newProject: false, picked: move(to:))
        }
        #if os(iOS)
        .navigationDestination(isPresented: Binding(get: { picking && compact }, set: { picking = $0 })) {
            ProjectPicker(fleet: fleet, newProject: false, picked: move(to:))
        }
        #endif
    }

    /// What it asks, with where it runs as a button that picks another project; a chat just
    /// asks, as it runs in no project.
    @ViewBuilder private var heading: some View {
        let font = Font.system(size: compact ? headingSize : wideHeadingSize, weight: .medium)
        if draft.isChat {
            Text("Ask anything").font(font).foregroundStyle(Theme.text)
        } else {
            projectHeading(font)
        }
    }

    private func projectHeading(_ font: Font) -> some View {
        let project = Button { picking = true } label: {
            HStack(spacing: 8) {
                ProjectIcon(projectId: draft.projectId ?? draft.repo, name: place,
                            image: fleet.projectIcon(draft.projectId), size: compact ? headingSize : wideHeadingSize)
                Text(onBest ? place : "\(machine?.name ?? "")/\(place)").lineLimit(1).truncationMode(.middle)
                SwiftUI.Image(systemName: "chevron.down").font(.system(size: (compact ? headingSize : wideHeadingSize) / 2, weight: .bold))
                    .foregroundStyle(Theme.secondary)
            }
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .help("Start in another project")
        .accessibilityIdentifier("draft-project")
        return ViewThatFits(in: .horizontal) {
            HStack(spacing: 10) {
                Text("What should we build in")
                HStack(spacing: 2) { project; Text("?") }
            }
            VStack(spacing: 6) {
                Text("What should we build in")
                HStack(spacing: 2) { project; Text("?") }
            }
        }
        .font(font)
        .foregroundStyle(Theme.text)
    }

    /// Moves to the picked project, taking the prompt along; the draft left behind is forgotten.
    private func move(to picked: Draft) {
        guard picked.key != draft.key else { return }
        PromptDrafts.shared.move(PromptDrafts.Content(text: text, images: images, draft: picked), from: draft.key, to: picked.key)
        // Emptied, so leaving this draft does not keep the prompt here again.
        text = ""
        images = []
        moved(picked)
    }

    private var draftContent: PromptDrafts.Content {
        PromptDrafts.Content(text: text, images: images, files: files, draft: target)
    }

    /// The draft on the machine picked, for its card in the lists.
    private var target: Draft { Draft(hostId: hostId, projectId: draft.projectId, repo: draft.repo) }

    /// Every account on the machine, of each provider; picking another provider's account
    /// switches to that provider's default model.
    private var accountSection: SettingsSection {
        let accounts = machine?.accounts ?? []
        return SettingsSection.accounts(accounts, current: account?.accountId) { id in
            guard let picked = accounts.first(where: { $0.accountId == id }) else { return }
            accountId = id
            if picked.provider != choice.provider {
                choice = .init(provider: picked.provider, model: ModelCatalog.defaultModel(picked.provider))
            }
        }
    }

    /// The machines it can start on; picking one moves the draft there.
    private var machineSection: SettingsSection {
        let machineOptions = SettingsOption.machines(machines, current: onBest ? "" : hostId, unavailable: blocker).map { option in
            guard option.unavailable == nil, let projectId = draft.projectId,
                  let machine = machines.first(where: { $0.hostId == option.id }),
                  !machine.projects.contains(where: { $0.projectId == projectId }) else { return option }
            var option = option
            option.detail = "Clones it first"
            return option
        }
        // A project's session can leave the machine to its hub.
        let options = (hub.map { hub in
            [SettingsOption(id: BestMachine.optionId, title: "Best machine", detail: BestMachine.detail, current: onBest)]
        } ?? []) + machineOptions
        return SettingsSection(kind: .machine, options: options) { id in
            guard id != BestMachine.optionId else {
                best = true
                return
            }
            best = false
            hostId = id
            if draft.projectId != nil || draft.isChat { MachinePreference.remember(id, for: draft.key) }
            choice = fleet.draftChoice(choice, movedTo: id, projectId: draft.projectId)
        }
    }

    /// Hands the prompt to the fleet, which starts the session in the background; this view
    /// shows it starting while it stays open, and any other can be opened meanwhile.
    private func start() {
        let prompt = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !prompt.isEmpty || !images.isEmpty || !files.isEmpty else { return }
        if onBest, let hub {
            return place(prompt, on: hub.hostId)
        }
        guard let account else {
            need = nil
            error = Fleet.noAccount(on: machine?.name ?? "This machine", provider: choice.provider)
            return
        }
        ModePreference.remember(mode, for: draft)
        if draft.projectId != nil || draft.isChat { MachinePreference.remember(hostId, for: draft.key) }
        PromptDrafts.shared.save(PromptDrafts.Content(text: "", images: []), for: draft.key)
        sent = fleet.start(target, accountId: account.accountId, model: choice.model, mode: mode, prompt: prompt,
                           images: images, files: files)
        withAnimation(.smooth(duration: 0.4)) {
            starting = prompt
            error = nil
            need = nil
            text = ""
            images = []
            files = []
        }
    }

    /// Why the request for the best machine waits, with Cancel, or where it starts.
    private var placementStatus: some View {
        let status = BestMachine.status(of: placement, in: fleet.machines)
        return HStack(spacing: 8) {
            if !status.waiting {
                ProgressView().controlSize(.small).tint(Theme.secondary)
            }
            Text(status.text).foregroundStyle(Theme.secondary).multilineTextAlignment(.trailing)
            if status.waiting {
                Button("Cancel") { Task { await cancelPlacement() } }
                    .buttonStyle(.secondary)
                    .accessibilityIdentifier("cancel-placement")
            }
        }
        .font(.footnote)
    }

    /// Asks the hub for the session on the best machine, with `prompt` as its first message;
    /// a refusal puts the prompt back and says why.
    private func place(_ prompt: String, on hub: HostId) {
        guard images.isEmpty, files.isEmpty else {
            error = "Best machine sends text only: remove the attachments, or pick a machine."
            return
        }
        guard !prompt.isEmpty, let projectId = draft.projectId else { return }
        ModePreference.remember(mode, for: draft)
        let spec = PlacementSpec(projectId: projectId, provider: choice.provider,
                                 model: choice.model.isEmpty ? nil : choice.model,
                                 permissionMode: mode, needs: [], prompt: prompt)
        PromptDrafts.shared.save(PromptDrafts.Content(text: "", images: []), for: draft.key)
        withAnimation(.smooth(duration: 0.4)) {
            placing = true
            placement = nil
            starting = prompt
            error = nil
            need = nil
            text = ""
        }
        Task {
            do {
                placement = try await fleet.place(spec, on: hub)
                follow()
            } catch {
                withAnimation(.smooth(duration: 0.4)) {
                    placing = false
                    starting = nil
                    text = prompt
                    self.error = describe(error)
                }
            }
        }
    }

    /// Takes in where the request stands from the hub's `placements`; once placed, opens the
    /// session.
    private func follow() {
        guard let asked = placement else { return }
        let latest = BestMachine.latest(asked, in: fleet.machines)
        if latest != asked { placement = latest }
        if let key = BestMachine.session(of: latest, in: fleet.machines) {
            placement = nil
            placing = false
            created(key)
        }
    }

    /// Stops waiting for a machine: the prompt comes back to send again.
    private func cancelPlacement() async {
        guard let asked = placement, let hub else { return }
        do {
            try await fleet.cancelPlacement(asked.placementId, on: hub.hostId)
            withAnimation(.smooth(duration: 0.4)) {
                text = starting ?? ""
                starting = nil
                placement = nil
                placing = false
                error = nil
            }
        } catch {
            self.error = describe(error)
        }
    }

    /// Opens the session once created, or takes the prompt back to send again, while this view
    /// is still open; once left, the fleet has the prompt put back and says why.
    private func follow(_ sent: Task<Result<SessionKey, any Error>, Never>) async {
        let result = await sent.value
        guard !Task.isCancelled else { return }
        switch result {
        case .success(let key):
            created(key)
        case .failure(let failure):
            let kept = PromptDrafts.shared.load(draft.key)
            withAnimation(.smooth(duration: 0.4)) {
                starting = nil
                text = kept?.text ?? ""
                images = kept?.herderImages ?? []
                files = kept?.promptFiles ?? []
                need = HostNeed.of(failure, on: machine).map { (what: $0, words: describe(failure)) }
                error = describe(failure)
            }
        }
    }
}

/// The machine last picked for a new session in a project, or last started one in it on,
/// remembered per project on this device, and for chats by `Draft.chatKey`, so one project's machine does not carry over to
/// another; its new sessions start there while it has the project.
enum MachinePreference {
    private static func key(_ projectId: String) -> String { "machine." + projectId }

    static func last(for projectId: String) -> HostId? {
        UserDefaults.standard.string(forKey: key(projectId))
    }

    static func remember(_ hostId: HostId, for projectId: String) {
        UserDefaults.standard.set(hostId, forKey: key(projectId))
    }
}

/// The permission mode new sessions of a project start in, remembered on this device; full
/// access until changed.
enum ModePreference {
    private static func key(_ draft: Draft) -> String { "mode." + draft.key }

    static func mode(for draft: Draft) -> PermissionMode {
        switch UserDefaults.standard.string(forKey: key(draft)) {
        case "read_only": .readOnly
        case "ask": .ask
        case "auto_edit": .autoEdit
        default: .fullAccess
        }
    }

    static func remember(_ mode: PermissionMode, for draft: Draft) {
        let value = switch mode {
        case .readOnly: "read_only"
        case .ask: "ask"
        case .autoEdit: "auto_edit"
        case .fullAccess: "full_access"
        }
        UserDefaults.standard.set(value, forKey: key(draft))
    }
}

/// The header's status line after the session's state: its project and machine, or that it
/// is being archived.
enum SessionHeading {
    static func detail(project: String?, machine: String?, archiving: Bool) -> String {
        let parts = archiving ? ["Archiving…"] : [project, machine].compactMap { $0 }
        return parts.filter { !$0.isEmpty }.joined(separator: " · ")
    }
}

/// The session's column: its content between the transcript's left edge and the composer's
/// right one, at every width, so the header and a child's banner line up with both.
enum SessionColumn {
    /// The transcript's widest column, and its margin in a narrower pane: a list pane's.
    static let transcript: CGFloat = 760
    static let transcriptMargin = Theme.paneMargin
    /// The composer's widest column, and its margin in a narrower pane.
    static let composer: CGFloat = 784
    static let composerMargin: CGFloat = 12

    /// How far in from a pane `width` wide the column's edges sit.
    static func insets(in width: CGFloat) -> (leading: CGFloat, trailing: CGFloat) {
        (max(transcriptMargin, (width - transcript) / 2), max(composerMargin, (width - composer) / 2))
    }
}

/// Lays its content out in the `SessionColumn` of the width it is offered.
struct SessionColumnLayout: Layout {
    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        guard let content = subviews.first else { return .zero }
        guard let width = proposal.width, width.isFinite else {
            let ideal = content.sizeThatFits(.unspecified)
            return CGSize(width: ideal.width + SessionColumn.transcriptMargin + SessionColumn.composerMargin,
                          height: ideal.height)
        }
        let insets = SessionColumn.insets(in: width)
        let height = content.sizeThatFits(ProposedViewSize(width: width - insets.leading - insets.trailing,
                                                           height: proposal.height)).height
        return CGSize(width: width, height: height)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let insets = SessionColumn.insets(in: bounds.width)
        subviews.first?.place(at: CGPoint(x: bounds.minX + insets.leading, y: bounds.minY), anchor: .topLeading,
                              proposal: ProposedViewSize(width: bounds.width - insets.leading - insets.trailing,
                                                         height: bounds.height))
    }
}

/// How a session's inspector shows: a pane beside the chat where there is room for both, else
/// a sheet over it, as a 300 point pane leaves a compact-width chat no room.
enum InspectorPresentation: Equatable {
    case pane, sheet

    init(compact: Bool) {
        self = compact ? .sheet : .pane
    }
}

/// What the session's agents wait on the user for, a compact card each above its own: an agent
/// it spawned asks the user, not it, and no one opens a child to find out it waits. Each card
/// names the agent and opens it, and answers in place. Many scroll, so the composer stays.
private struct ChildRequests: View {
    let fleet: Fleet
    let key: SessionKey
    let open: ((SessionKey) -> Void)?

    var body: some View {
        let requests = fleet.lists.requests(under: key)
        if !requests.isEmpty {
            ViewThatFits(in: .vertical) {
                cards(requests)
                ScrollView { cards(requests) }.frame(maxHeight: 420)
            }
        }
    }

    private func cards(_ requests: [PendingRequest]) -> some View {
        VStack(spacing: 8) {
            ForEach(requests) { request in
                RequestCard(request: request, fleet: fleet, open: open, compact: true)
                    .accessibilityIdentifier("child-request")
            }
        }
    }
}
