import AppKit
import Foundation
import Herder
@testable import HerderKit
import Observation
import OSLog
import Synchronization
import SwiftUI
import Testing
import WebKit

/// A long session as `fake_daemon --busy` has it: `turns` turns of `rounds` rounds, each a
/// Markdown message with a code block, a command and its output.
func longSession(_ script: inout Script, turns: Int = 100, rounds: Int = 7) -> [Event] {
    func item(_ id: String, _ turn: String, _ body: ItemBody) -> Event {
        script.event(.itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: id, turnId: turn, body: body)))
    }
    var events = [script.event(created())]
    for turn in 0..<turns {
        let id = "t\(turn)"
        events.append(script.event(.turnStarted(turnId: id)))
        events.append(item("u", id, .userMessage(text: "Next step \(turn).", attachments: [])))
        for round in 0..<rounds {
            events.append(item("m\(round)", id, .assistantMessage(text: """
                Round \(round): the retry worker reads `max_attempts` from the queue config.

                - `src/jobs/retry.rs` backs off exponentially, with jitter

                ```rust
                let delay = base * 2u32.pow(attempt.min(8)) + jitter();
                ```
                """)))
            events.append(item("c\(round)", id, .toolCall(name: "Bash", input: #"{"command":"cargo test"}"#)))
            events.append(item("r\(round)", id, .toolResult(callId: "c\(round)", output: "running 24 tests\nok", isError: false)))
        }
        events.append(script.event(.turnCompleted(turnId: id, usage: nil)))
    }
    return events
}

/// A long-running lead session as the owner's "Wrapping incident management with policy
/// compliance" is: `turns` turns of prose and tool calls, 19 children spawned and reporting, and
/// an HTML mockup published every fourth turn, the page in `pages` under its attachment id.
func leadSession(_ script: inout Script, turns: Int = 40, page: Data, pages: inout [AttachmentId: Data]) -> [Event] {
    func item(_ id: String, _ turn: String, _ body: ItemBody) -> Event {
        script.event(.itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: id, turnId: turn, body: body)))
    }
    var events = [script.event(created())]
    for turn in 0..<turns {
        let id = "t\(turn)"
        events.append(script.event(.turnStarted(turnId: id)))
        events.append(item("u", id, .userMessage(text: "Step \(turn): wrap incident management with policy compliance.",
                                                 attachments: [])))
        for round in 0..<4 {
            let words = 20 + (turn * 7 + round * 13) % 60
            events.append(item("m\(round)", id, .assistantMessage(
                text: String(repeating: "The policy check wraps the incident flow. ", count: words))))
            events.append(item("c\(round)", id, .toolCall(name: "Bash", input: #"{"command":"cargo test"}"#)))
            events.append(item("r\(round)", id, .toolResult(callId: "c\(round)", output: "ok", isError: false)))
        }
        if turn < 38, turn % 2 == 0 {
            events.append(script.event(.childSpawned(childSessionId: "01C\(turn)", hostId: nil,
                                                     task: "Audit policy \(turn) of the incident flow")))
        } else if turn < 38 {
            events.append(script.event(.childReported(childSessionId: "01C\(turn - 1)", turnId: "c1", summary: "## Policy \(turn)\n\n"
                + String(repeating: "- Checked a compliance rule and wrapped it.\n", count: 12))))
        }
        if turn % 4 == 3 {
            let attachment = Attachment(attachmentId: "01PAGE\(turn)", mediaType: "application/octet-stream",
                                        size: UInt64(page.count), name: "mockup-\(turn).html")
            events.append(script.event(.artifactPublished(title: "Mockup \(turn)", attachment: attachment, version: nil,
                                                          url: "https://krowk.com/a/mockup-\(turn)", expiresAt: nil)))
            pages[attachment.attachmentId] = page
        }
        events.append(script.event(.turnCompleted(turnId: id, usage: nil)))
    }
    return events
}

/// A lead as the owner's coordinator was: `turns` turns of prose and commands, then one that
/// spawned `children` agents into one card, then a report from each, answered in a turn of
/// its own, as an agent's message. Each answer says "Noted child N's report".
func coordinatorSession(_ script: inout Script, turns: Int = 12, children: Int = 20) -> [Event] {
    func item(_ id: String, _ turn: String, _ body: ItemBody) -> Event {
        script.event(.itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: id, turnId: turn, body: body)))
    }
    var events = Array(longSession(&script, turns: turns, rounds: 3))
    events.append(script.event(.turnStarted(turnId: "spawn")))
    events.append(item("u", "spawn", .userMessage(text: "Split the audit across agents.", attachments: [])))
    events.append(item("m", "spawn", .assistantMessage(text: "Spawning an agent per policy.")))
    for child in 0..<children {
        events.append(script.event(.childSpawned(childSessionId: "01C\(child)", hostId: nil, task: "Audit policy \(child)")))
    }
    events.append(script.event(.turnCompleted(turnId: "spawn", usage: nil)))
    for child in 0..<children {
        events += childReport(&script, child: child, pass: 1)
    }
    return events
}

/// Child `child`'s report of its `pass`, and the lead's turn answering it.
func childReport(_ script: inout Script, child: Int, pass: Int, lines: Int = 8) -> [Event] {
    let turn = "r\(child)-\(pass)"
    let message = AgentMessage(senderSessionId: "01C\(child)", messageId: "m\(child)-\(pass)", hopCount: 1, permissionCeiling: .ask)
    return [
        script.event(.childReported(childSessionId: "01C\(child)", turnId: "c\(pass)", summary: "## Policy \(child), pass \(pass)\n\n"
            + String(repeating: "- Checked a compliance rule and wrapped it.\n", count: lines))),
        script.event(.turnStarted(turnId: turn)),
        script.event(.itemAdded(item: Item(agentMessage: message, parentCallId: nil, id: "u", turnId: turn,
                                           body: .userMessage(text: "Pass \(pass) of policy \(child) is done.", attachments: [])))),
        script.event(.itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: "m", turnId: turn,
                                           body: .assistantMessage(text: "Noted child \(child)'s report of pass \(pass); sending it the next part.")))),
        script.event(.turnCompleted(turnId: turn, usage: nil)),
    ]
}

/// The owner's coordinator that went blank on their iPhone: some 300 events of prose and
/// commands, 20 agents spawned, then `reports` tall reports, each a line in its transcript and
/// answered in a turn of its own.
func tallCoordinator(_ script: inout Script, reports: Int = 25) -> [Event] {
    var events = coordinatorSession(&script, turns: 25, children: 20)
    for report in 0..<reports {
        events += childReport(&script, child: report % 20, pass: 2 + report / 20, lines: 40)
    }
    return events
}

/// The session view on a long session, in a window, scrolled as a mouse wheel scrolls it. Each
/// step waits for what it expects rather than for a set time, so a busy Mac only slows it; one
/// at a time, as their windows share the main loop.
@MainActor @Suite(.serialized)
final class TranscriptScrollTests {
    let fleet: Fleet
    var script = Script("01A", host: "h")
    /// The coordinator's children, for `coordinatorSession`.
    var children = (0..<20).map { Script("01C\($0)", host: "h") }
    let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 700), styleMask: [.titled],
                          backing: .buffered, defer: false)
    let started = Date()
    private let transcriptScroll = TranscriptScrollProbe()

    init() throws {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CocoaError(.fileReadUnknown)
        }
        self.fleet = fleet
    }

    @Test func aLongSessionOpensAtItsEndAndFollowsWhatComes() async throws {
        load()
        let scroll = try await open()
        #expect(scroll.atEnd, "\(scroll.position)\n\(transcriptLog())")
        #expect(scroll.top > 10_000)
        await reply(turn: "n1", words: 200)
        #expect(scroll.atEnd, "\(scroll.position)\n\(transcriptLog())")
    }

    @Test func aSessionOpenedAsItsHistoryLoadsStaysAtItsEnd() async throws {
        show()
        load()
        let scroll = try await open()
        #expect(scroll.top > 10_000)
        #expect(scroll.atEnd, "\(scroll.position)\n\(transcriptLog())")
    }

    @Test func scrolledUpTheReaderKeepsTheirPlaceAsOutputComes() async throws {
        load()
        let scroll = try await open()
        // By the view's top: the rows the move brings into view are drawn as it moves, so the
        // transcript's height, and with it the distance from the end, settles only after.
        let start = scroll.top
        try await transcriptScroll.moveUp(scroll, by: 600)
        await Self.settle(scroll)
        let top = scroll.top
        try #require(abs(start - top - 600) <= 1, "\(scroll.position)\n\(transcriptLog())")
        await reply(turn: "n1", words: 200)
        #expect(scroll.top == top)
        for words in stride(from: 0, to: 400, by: 40) {
            await stream(turn: "n2", words: words)
        }
        #expect(scroll.top == top)
    }

    /// A wheel's first tick moves the view before its scroll phase says so: a moment after the
    /// transcript went to its end, as it does with each block a session streams, that move was
    /// taken as the jump landing, and the view went back to the end.
    @Test func aWheelUpJustAfterTheTranscriptWentToItsEndMovesAsFarAsScrolled() async throws {
        load()
        let scroll = try await open()
        let height = scroll.height
        fleet.applyForTesting(SessionUpdate(events: [
            script.event(.turnStarted(turnId: "n1")),
            script.event(.itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: "m", turnId: "n1",
                                               body: .assistantMessage(text: String(repeating: "word ", count: 200))))),
        ], streaming: []), to: script.key)
        await Self.wait { scroll.height > height && scroll.atEnd }
        // By the view's top: the turn still running grows below as the view moves.
        let top = scroll.top
        await Self.wheel(scroll, 600)
        #expect(abs(top - scroll.top - 600) <= 1, "\(scroll.position)\n\(transcriptLog())")
    }

    /// Drawing a page more each time the reader neared the top of what was drawn put them back
    /// at the top of it, which drew another: one scroll up went all the way to the start.
    @Test func scrollingUpMovesAsFarAsScrolled() async throws {
        load()
        let scroll = try await open()
        let top = scroll.top
        await Self.wheel(scroll, 3000)
        #expect(abs(scroll.top - (top - 3000)) < 1)
    }

    /// The owner's session went blank on the Mac: rows resizing as they appear (a page's card
    /// measured after it loads) under a jump left the lazy stack over rows it never drew.
    @Test func aLongSessionKeepsItsRowsOnScreenWhereverItIsScrolled() async throws {
        var pages: [AttachmentId: Data] = [:]
        let events = leadSession(&script, page: try Self.mockup(), pages: &pages)
        fleet.applyForTesting(SessionUpdate(events: events, streaming: []), to: script.key)
        for (id, page) in pages { fleet.setAttachmentForTesting(id, page) }
        let scroll = try await open()
        await expectDrawn(scroll, "opened")
        // To the top a wheel at a time, and back.
        while scroll.top > 0 {
            await Self.wheel(scroll, 1000)
            await expectDrawn(scroll, "wheeling up")
        }
        while scroll.fromEnd > 1 {
            await Self.wheel(scroll, -1000)
            await expectDrawn(scroll, "wheeling down")
        }
        // Dragged on the scroller, to anywhere.
        for fraction in [0.0, 0.9, 0.1, 0.5, 1.0, 0.3, 0.05, 0.99, 0.0, 0.7] {
            scroll.contentView.scroll(to: NSPoint(x: 0, y: fraction * max(scroll.height - scroll.contentView.bounds.height, 0)))
            scroll.reflectScrolledClipView(scroll.contentView)
            await Self.settle(scroll)
            await expectDrawn(scroll, "dragged to \(fraction)")
        }
        // Resized.
        for width in [600.0, 1300, 900] {
            window.setContentSize(NSSize(width: width, height: 700))
            await Self.settle(scroll)
            await expectDrawn(scroll, "at \(width) wide")
        }
    }

    /// The owner's session went blank on the Mac as a trackpad flicked it up from its end: the
    /// view jumped to the middle of the transcript, over rows it never drew.
    @Test(arguments: [false, true])
    func aTrackpadFlickUpFromTheEndMovesAsFarAsFlickedAndStaysDrawn(lead: Bool) async throws {
        if lead {
            var pages: [AttachmentId: Data] = [:]
            let events = leadSession(&script, turns: 120, page: try Self.mockup(), pages: &pages)
            fleet.applyForTesting(SessionUpdate(events: events, streaming: []), to: script.key)
            for (id, page) in pages { fleet.setAttachmentForTesting(id, page) }
        } else {
            load()
        }
        let scroll = try await open()
        #expect(scroll.atEnd, "\(scroll.position)\n\(transcriptLog())")
        for flick in 0..<8 {
            let before = scroll.top
            let moved = await Self.flick(scroll, up: true) { await expectDrawn(scroll, "mid-flick \(flick) up, \($0)") }
            #expect(drawn(scroll), "blank after flick \(flick) at \(scroll.top) of \(scroll.height)")
            // Rows above measured as they land shift the offset a point or so; the jump the owner
            // saw went thousands of points, into the middle of the transcript.
            #expect(abs((before - scroll.top) - moved) < 20 || scroll.top < 1,
                    "flick \(flick) of \(moved) moved \(before - scroll.top), to \(scroll.top) of \(scroll.height)")
        }
        while scroll.fromEnd > 1 {
            let before = scroll.top
            await Self.flick(scroll, up: false) { await expectDrawn(scroll, "mid-flick down, \($0)") }
            #expect(drawn(scroll), "blank flicking down at \(scroll.top) of \(scroll.height)")
            if scroll.top <= before { break }
        }
    }

    /// The owner, scrolled up a coordinator on their iPhone, was taken away from what they read
    /// as its 20 agents worked: each child's state changing in the card, each new report folding
    /// the child's last one, each answer to one coming at the end.
    @Test func scrolledUpACoordinatorKeepsTheReadersPlaceAsItsChildrenWork() async throws {
        loadCoordinator()
        let scroll = try await open()
        let read = try await scrollUp(scroll, to: "Noted child 12's report")
        let spot = try #require(textSpot(scroll, read))
        for child in 0..<20 {
            fleet.applyForTesting(SessionUpdate(events: [
                children[child].event(.itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: "w", turnId: "c1",
                                                            body: .assistantMessage(text: "Working on part two of policy \(child).")))),
            ], streaming: []), to: children[child].key)
        }
        await Self.settle(scroll)
        #expect(textSpot(scroll, read) == spot, "children working: \(scroll.position)")
        for child in 0..<12 {
            fleet.applyForTesting(SessionUpdate(events: [children[child].event(.turnCompleted(turnId: "c1", usage: nil))],
                                                streaming: []), to: children[child].key)
            fleet.applyForTesting(SessionUpdate(events: childReport(&script, child: child, pass: 2), streaming: []), to: script.key)
            await Self.settle(scroll)
            #expect(textSpot(scroll, read) == spot, "child \(child) reported again: \(scroll.position)\n\(transcriptLog())")
        }
    }

    /// The latest of a long session shows while its history loads; the reader scrolled up to the
    /// top of it stays at what they read as the history comes in above, not at the start of it.
    @Test func aHistoryThatLoadsAboveTheReaderKeepsTheirPlace() async throws {
        let events = coordinatorSession(&script)
        fleet.applyForTesting(SessionUpdate(events: Array(events.prefix(1)), streaming: []), to: script.key)
        fleet.showLatest(Array(events.suffix(40)), of: script.key)
        let scroll = try await open()
        #expect(fleet.loadingEarlier(script.key))
        while scroll.top > 0 { await Self.wheel(scroll, 1000) }
        let (read, spot) = try #require(Self.texts(in: scroll).first { $0.1 > 0 }, "\(scroll.position)")
        fleet.applyForTesting(SessionUpdate(events: Array(events.dropFirst()), streaming: []), to: script.key)
        fleet.observe(script.key, before: .idle, wasLoaded: true)
        #expect(!fleet.loadingEarlier(script.key))
        await Self.settle(scroll)
        #expect(scroll.top > 5000, "back at the start: \(scroll.position)")
        #expect(textSpot(scroll, read) == spot, "\(scroll.position)\n\(transcriptLog())")
    }

    /// The owner's iPhone showed a long coordinator of tall reports blank from its header to its
    /// composer, with only the arrow to the end: read up a wheel at a time at a phone's width as
    /// its agents work and report, and back down, it shows rows at every step.
    @Test func aCoordinatorOfTallReportsStaysDrawnAsItIsReadAndUpdates() async throws {
        fleet.applyForTesting(SessionUpdate(events: tallCoordinator(&script), streaming: []), to: script.key)
        for child in 0..<20 {
            fleet.applyForTesting(SessionUpdate(events: [
                children[child].event(created(task: "Audit policy \(child)", parent: script.key.sessionId)),
                children[child].event(.turnStarted(turnId: "c1")),
            ], streaming: []), to: children[child].key)
        }
        window.setContentSize(NSSize(width: 420, height: 800))
        let scroll = try await open()
        #expect(drawn(scroll), "blank when opened at \(scroll.top) of \(scroll.height)")
        var step = 0
        while scroll.top > 0 && step < 200 {
            await Self.wheel(scroll, 700)
            step += 1
            if step % 3 == 0 {
                let child = step % 20
                fleet.applyForTesting(SessionUpdate(events: [
                    children[child].event(.itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: "w\(step)", turnId: "c1",
                                                                body: .assistantMessage(text: "Step \(step) of policy \(child).")))),
                ], streaming: []), to: children[child].key)
                fleet.applyForTesting(SessionUpdate(events: childReport(&script, child: child, pass: 10 + step, lines: 40),
                                                    streaming: []), to: script.key)
                await Self.settle(scroll)
            }
            await expectDrawn(scroll, "reading up, step \(step)")
        }
        #expect(scroll.top < 1, "never reached the top: \(scroll.position)")
        while scroll.fromEnd > 1 {
            let before = scroll.top
            await Self.flick(scroll, up: false) { await expectDrawn(scroll, "flicking down, \($0)") }
            await expectDrawn(scroll, "after a flick down")
            if scroll.top <= before { break }
        }
    }

    /// Opened from the coordinator's card and back, on iPhone a push and a pop: the coordinator
    /// is where the reader left it, though its children worked meanwhile.
    @Test func backFromAChildTheParentIsWhereTheReaderLeftIt() async throws {
        loadCoordinator()
        let nav = NavPath()
        window.contentView = NSHostingView(rootView: PushingStack(fleet: fleet, root: script.key, nav: nav))
        window.orderFront(nil)
        let scroll = try await open()
        let read = try await scrollUp(scroll, to: "Noted child 12's report")
        let spot = try #require(textSpot(scroll, read))
        nav.path.append(.session(children[3].key))
        await Self.spin(1)
        fleet.applyForTesting(SessionUpdate(events: [children[3].event(.turnCompleted(turnId: "c1", usage: nil))],
                                            streaming: []), to: children[3].key)
        fleet.applyForTesting(SessionUpdate(events: childReport(&script, child: 3, pass: 2), streaming: []), to: script.key)
        await Self.spin(1)
        nav.path.removeLast()
        let back = try await open()
        #expect(textSpot(back, read) == spot, "\(back.position)\n\(transcriptLog())")
    }

    /// A long report is folded from its first layout: drawn in full and folded a moment later,
    /// each one a lazy stack drew as the reader scrolled up to it moved the rows under it.
    @Test func aLongReportIsFoldedFromItsFirstLayout() async throws {
        let host = NSHostingView(rootView: reportCard(lines: 30))
        let first = host.fittingSize.height
        window.contentView = host
        window.setContentSize(NSSize(width: 600, height: 700))
        window.orderFront(nil)
        await Self.spin(0.5)
        let settled = host.fittingSize.height
        #expect(settled < 300, "not folded: \(settled)")
        #expect(abs(first - settled) < 6, "first laid out \(first) tall, then \(settled)")
    }

    /// A report card draws down to its bottom: the room kept under it for the copy buttons a
    /// hover shows put twice the transcript's spacing between one card and the next.
    @Test func aReportCardKeepsNoRoomUnderIt() async throws {
        let card = reportCard(lines: 2)
        let height = NSHostingView(rootView: card).fittingSize.height
        let host = NSHostingView(rootView: VStack(spacing: 0) { card; Spacer(minLength: 0) })
        window.contentView = host
        window.setContentSize(NSSize(width: 600, height: height + 100))
        window.orderFront(nil)
        await Self.spin(0.5)
        let ink = try #require(inkHeight(), "nothing drawn")
        #expect(abs(ink - height) <= 2, "the card draws \(ink) of the \(height) it takes")
    }

    /// A report of `lines` lines, 600 points wide.
    private func reportCard(lines: Int) -> some View {
        let report = ChildReport(id: 1, sessionId: "01C0", turnId: "c1", summary: "## Policy 0\n\n"
            + String(repeating: "- Checked a compliance rule and wrapped it.\n", count: lines))
        return ChildReportCard(report: report, id: "report-1", fleet: fleet, parent: SessionKey(hostId: "h", sessionId: "01P0"), open: { _ in })
            .frame(width: 600)
    }

    /// How tall what the window draws is: from the first row that differs from the ground,
    /// a corner's colour, to the last.
    private func inkHeight() -> CGFloat? {
        guard let root = window.contentView, let layer = root.layer else { return nil }
        let (width, height) = (Int(root.bounds.width), Int(root.bounds.height))
        guard let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
                                      space: CGColorSpaceCreateDeviceRGB(),
                                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue),
              let data = context.data else { return nil }
        layer.render(in: context)
        let pixels = data.bindMemory(to: UInt8.self, capacity: width * height * 4)
        func light(_ x: Int, _ y: Int) -> Int {
            let i = (y * width + x) * 4
            return Int(pixels[i]) + Int(pixels[i + 1]) + Int(pixels[i + 2]) + Int(pixels[i + 3])
        }
        // A corner is ground whichever way up the bitmap runs: the card's corners are round.
        let ground = light(0, 0)
        let rows = (0..<height).filter { y in (0..<width).contains { abs(light($0, y) - ground) > 6 } }
        guard let first = rows.first, let last = rows.last else { return nil }
        return CGFloat(last - first + 1)
    }

    /// A page's card scrolled out of the lazy stack and back is drawn again at the height its
    /// page measured, not at the placeholder's, which grew as it landed.
    @Test func aPagesCardDrawnAgainKeepsItsMeasuredHeight() throws {
        let page = Attachment(attachmentId: "01PAGE", mediaType: "application/octet-stream", size: 1, name: "page.html")
        fleet.applyForTesting(SessionUpdate(events: [
            script.event(created()),
            script.event(.artifactPublished(title: "Mockup", attachment: page, version: nil, url: nil, expiresAt: nil)),
        ], streaming: []), to: script.key)
        fleet.setAttachmentForTesting("01PAGE", try Self.mockup())
        let artifact = try #require(fleet.artifacts(of: script.key).first)
        let card = ArtifactBlock(artifact: artifact, fleet: fleet, key: script.key)
            .environment(\.pageHeights, PageHeights(["01PAGE": 300]))
            .frame(width: 600)
        let plain = ArtifactBlock(artifact: artifact, fleet: fleet, key: script.key).frame(width: 600)
        let kept = NSHostingView(rootView: card).fittingSize.height
        let placeholder = NSHostingView(rootView: plain).fittingSize.height
        #expect(abs(kept - placeholder - (300 - 160)) < 0.5, "\(kept) against \(placeholder)")
    }

    /// Expects the transcript to show rows; when it shows none, says whether it draws them a
    /// tenth of a second later, and what its layers hold around what it shows.
    private func expectDrawn(_ scroll: NSScrollView, _ when: String) async {
        guard !drawn(scroll) else { return }
        let state = layers(scroll)
        await Self.spin(0.1)
        #expect(Bool(false), """
            blank \(when) at \(scroll.top) of \(scroll.height); drawn a tenth later: \(drawn(scroll)); \(state)
            """)
    }

    /// What the transcript's layers hold around what it shows, in the document's points (its
    /// layers' own space runs the same way): each layer within 300 points of the visible rect,
    /// with its class, span, whether it shows and whether it has contents; and which 24-point
    /// bands of the visible rect have ink.
    private func layers(_ scroll: NSScrollView) -> String {
        guard let document = scroll.documentView, let root = document.layer else { return "no document layer" }
        let visible = scroll.documentVisibleRect
        let near = visible.minY - 300...visible.maxY + 300
        var lines: [String] = []
        var total = 0
        func walk(_ layer: CALayer, depth: Int) {
            for sub in layer.sublayers ?? [] {
                total += 1
                let frame = sub.convert(sub.bounds, to: root)
                if frame.height > 0, (frame.minY...frame.maxY).overlaps(near), lines.count < 40 {
                    lines.append("\(String(repeating: " ", count: depth))\(type(of: sub)) \(Int(frame.minY))+\(Int(frame.height)) "
                        + "x\(Int(frame.minX))+\(Int(frame.width))\(sub.isHidden ? " hidden" : "")"
                        + "\(sub.opacity < 1 ? " opacity \(sub.opacity)" : "")\(sub.contents == nil ? "" : " contents")")
                }
                if depth < 10 { walk(sub, depth: depth + 1) }
            }
        }
        walk(root, depth: 0)
        return """
            visible \(Int(visible.minY))...\(Int(visible.maxY)), document \(Int(document.frame.height)), \
            \(total) layers, ink by band from the top: \(inkBands(scroll))
              \(lines.joined(separator: "\n  "))
            """
    }

    /// How many of the visible rect's sampled pixels have ink, per 24 points from its top.
    private func inkBands(_ scroll: NSScrollView) -> String {
        guard let root = window.contentView, let layer = root.layer else { return "none" }
        let frame = scroll.convert(scroll.bounds, to: root)
        let (width, height) = (Int(frame.width), Int(frame.height))
        guard let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
                                      space: CGColorSpaceCreateDeviceRGB(),
                                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue),
              let data = context.data else { return "none" }
        context.translateBy(x: -frame.minX, y: -(root.isFlipped ? root.bounds.height - frame.maxY : frame.minY))
        layer.render(in: context)
        let pixels = data.bindMemory(to: UInt8.self, capacity: width * height * 4)
        func light(_ x: Int, _ y: Int) -> Int {
            let i = (y * width + x) * 4
            return Int(pixels[i]) + Int(pixels[i + 1]) + Int(pixels[i + 2])
        }
        let ground = light(width - 2, height / 2)
        // The bitmap's memory runs from its top row.
        return stride(from: 0, to: height, by: 24).map { top in
            var ink = 0
            for y in stride(from: top, to: min(top + 24, height), by: 2) {
                for x in stride(from: 60, to: width, by: 4) where abs(light(x, y) - ground) > 90 { ink += 1 }
            }
            return "\(ink)"
        }.joined(separator: " ")
    }

    /// Whether the transcript shows rows: what its layers draw, without laying anything out, has
    /// ink beyond the checkpoint rail at its left edge, or a page's web view is in view. A page
    /// draws out of process, so the window's layers hold none of it: a card's page filling most
    /// of the view, under a reply's last lines, read as blank.
    private func drawn(_ scroll: NSScrollView) -> Bool {
        if let document = scroll.documentView,
           Self.webViews(in: document).contains(where: { $0.convert($0.bounds, to: document).intersects(scroll.documentVisibleRect) }) {
            return true
        }
        guard let root = window.contentView, let layer = root.layer else { return false }
        let frame = scroll.convert(scroll.bounds, to: root)
        let (width, height) = (Int(frame.width), Int(frame.height))
        guard let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
                                      space: CGColorSpaceCreateDeviceRGB(),
                                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue),
              let data = context.data else { return false }
        context.translateBy(x: -frame.minX, y: -(root.isFlipped ? root.bounds.height - frame.maxY : frame.minY))
        layer.render(in: context)
        let pixels = data.bindMemory(to: UInt8.self, capacity: width * height * 4)
        func light(_ x: Int, _ y: Int) -> Int {
            let i = (y * width + x) * 4
            return Int(pixels[i]) + Int(pixels[i + 1]) + Int(pixels[i + 2])
        }
        let ground = light(width - 2, height / 2)
        var ink = 0
        for y in stride(from: 0, to: height, by: 4) {
            for x in stride(from: 60, to: width, by: 4) where abs(light(x, y) - ground) > 90 { ink += 1 }
        }
        // A blank transcript has none; a reply's last two lines over a page, under a hundred.
        return ink > 20
    }

    /// The web views under `view`: the pages of artifact cards.
    private static func webViews(in view: NSView) -> [WKWebView] {
        view.subviews.flatMap { ($0 as? WKWebView).map { [$0] } ?? webViews(in: $0) }
    }

    /// The demo's wide HTML mockup.
    private static func mockup() throws -> Data {
        let page = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("crates/herder-ffi/fixtures/demo/invoices-mockup.html")
        return try Data(contentsOf: page)
    }

    /// The coordinator, its 20 children each running a turn.
    private func loadCoordinator() {
        fleet.applyForTesting(SessionUpdate(events: coordinatorSession(&script), streaming: []), to: script.key)
        for child in 0..<20 {
            fleet.applyForTesting(SessionUpdate(events: [
                children[child].event(created(task: "Audit policy \(child)", parent: script.key.sessionId)),
                children[child].event(.turnStarted(turnId: "c1")),
            ], streaming: []), to: children[child].key)
        }
    }

    /// Wheels up the transcript until a text that starts with `prefix` is in view, in its top
    /// half; returns the text.
    private func scrollUp(_ scroll: NSScrollView, to prefix: String) async throws -> String {
        while scroll.top > 0 {
            if case let (text, y)? = Self.texts(in: scroll).first(where: { $0.0.hasPrefix(prefix) }),
               y > 0, y < scroll.contentView.bounds.height / 2 {
                return text
            }
            await Self.wheel(scroll, 100)
        }
        throw CocoaError(.fileNoSuchFile)
    }

    /// Where the text `text` is drawn, from the top of the transcript's view; `nil` out of view.
    private func textSpot(_ scroll: NSScrollView, _ text: String) -> CGFloat? {
        Self.texts(in: scroll).first { $0.0 == text }.map { $0.1 }
    }

    /// The texts the transcript draws in view, each with how far from the view's top it is.
    private static func texts(in scroll: NSScrollView) -> [(String, CGFloat)] {
        guard let document = scroll.documentView else { return [] }
        let visible = scroll.documentVisibleRect
        func walk(_ view: NSView) -> [NSTextView] {
            view.subviews.flatMap { ($0 as? NSTextView).map { [$0] } ?? walk($0) }
        }
        return walk(document).compactMap { text in
            let frame = text.convert(text.bounds, to: document)
            guard frame.intersects(visible), !text.string.isEmpty else { return nil }
            return (text.string, (frame.minY - visible.minY).rounded())
        }
    }

    private func load() {
        fleet.applyForTesting(SessionUpdate(events: longSession(&script), streaming: []), to: script.key)
    }

    private func show() {
        guard window.contentView?.subviews.isEmpty != false else { return }
        window.contentView = NSHostingView(rootView: NavigationStack { SessionView(fleet: fleet, key: script.key) }
            .environment(\.observeTranscriptScroll) { [weak transcriptScroll] gesture, isAwayFromEnd in
                transcriptScroll?.gesture = gesture
                transcriptScroll?.isAwayFromEnd = isAwayFromEnd
            })
        window.orderFront(nil)
    }

    /// Shows the session, if it isn't, and waits for its transcript to be laid out at its end.
    private func open() async throws -> NSScrollView {
        show()
        var found: NSScrollView?
        await Self.wait { found = Self.transcript(in: self.window.contentView); return found != nil }
        guard let scroll = found else { throw CocoaError(.fileNoSuchFile) }
        await Self.settle(scroll)
        return scroll
    }

    private func reply(turn: String, words: Int) async {
        let text = String(repeating: "word ", count: words)
        fleet.applyForTesting(SessionUpdate(events: [
            script.event(.turnStarted(turnId: turn)),
            script.event(.itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: "m", turnId: turn,
                                               body: .assistantMessage(text: text)))),
            script.event(.turnCompleted(turnId: turn, usage: nil)),
        ], streaming: []), to: script.key)
        if let scroll = Self.transcript(in: window.contentView) { await Self.settle(scroll) }
    }

    private func stream(turn: String, words: Int) async {
        fleet.applyForTesting(SessionUpdate(events: [], streaming: [
            Item(agentMessage: nil, parentCallId: nil, id: "s", turnId: turn,
                 body: .assistantMessage(text: String(repeating: "word ", count: words))),
        ]), to: script.key)
        if let scroll = Self.transcript(in: window.contentView) { await Self.settle(scroll) }
    }

    /// The window's scroll view taller than itself: the transcript.
    private static func transcript(in view: NSView?) -> NSScrollView? {
        guard let view else { return nil }
        if let scroll = view as? NSScrollView, scroll.height > 2 * scroll.frame.height {
            return scroll
        }
        return view.subviews.lazy.compactMap(transcript(in:)).first
    }

    /// Scrolls as a mouse wheel does, 50 points at a time: positive `points` towards the top.
    private static func wheel(_ scroll: NSScrollView, _ points: Int) async {
        for _ in 0..<abs(points) / 50 {
            let event = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1,
                                wheel1: Int32(points.signum() * 50), wheel2: 0, wheel3: 0)
            if let event = event.flatMap(NSEvent.init(cgEvent:)) { deliver(event, to: scroll) }
            await spin(0.016)
        }
        await settle(scroll)
    }

    /// Sends a scroll-wheel event to the view as the app gets it: through the scroll monitor
    /// the app sees each wheel by, which an event sent straight to the view skips.
    private static func deliver(_ event: NSEvent, to scroll: NSScrollView) {
        Fleet.scrolled(up: event.scrollingDeltaY > 0)
        scroll.scrollWheel(with: event)
    }

    /// Flicks as a trackpad does, a frame at a time: fingers moving 60 points a frame, then slowing
    /// as momentum does. Calls `frame` between frames with which frame it was; returns the points
    /// moved. The slowing is sent as the gesture's own: a scroll view ignores momentum events a
    /// test sends.
    @discardableResult
    private static func flick(_ scroll: NSScrollView, up: Bool, frame: (String) async -> Void = { _ in }) async -> CGFloat {
        var sent: CGFloat = 0
        var count = 0
        func send(_ delta: Int, _ phase: CGScrollPhase) async {
            guard let event = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1,
                                      wheel1: Int32(up ? delta : -delta), wheel2: 0, wheel3: 0) else { return }
            event.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
            event.setIntegerValueField(.scrollWheelEventScrollPhase, value: Int64(phase.rawValue))
            guard let ns = NSEvent(cgEvent: event) else { return }
            deliver(ns, to: scroll)
            sent += CGFloat(delta)
            await spin(0.008)
            count += 1
            await frame("frame \(count), \(phase == .began ? "began" : phase == .ended ? "ended" : "moved \(delta)")")
        }
        await send(0, .began)
        for _ in 0..<10 { await send(60, .changed) }
        var speed = 60.0
        while speed >= 1 {
            await send(Int(speed), .changed)
            speed *= 0.95
        }
        await send(0, .ended)
        await settle(scroll)
        return sent
    }

    /// The transcript's log lines since this test began, its last 80: what the view did, for a
    /// failure to tell. Other tests' transcripts log in the same process; theirs show too.
    private func transcriptLog() -> String {
        guard let store = try? OSLogStore(scope: .currentProcessIdentifier),
              let entries = try? store.getEntries(at: store.position(date: started)) else { return "no transcript log" }
        let lines = entries.compactMap { $0 as? OSLogEntryLog }
            .filter { $0.subsystem == "sh.herder.Herder" && $0.category == "transcript" }
            .map { "\($0.date.timeIntervalSince(started).formatted(.number.precision(.fractionLength(3)))) \($0.composedMessage)" }
        return "transcript log:\n" + lines.suffix(80).joined(separator: "\n")
    }

    /// Runs the main loop until `done`, for up to 10 seconds.
    private static func wait(_ done: () -> Bool) async {
        let deadline = Date().addingTimeInterval(10)
        while !done() && Date() < deadline { await spin(0.02) }
    }

    /// Runs the main loop until the transcript's size and position hold for a few frames.
    private static func settle(_ scroll: NSScrollView) async {
        var last = (scroll.height, scroll.top)
        var still = 0
        await wait {
            let now = (scroll.height, scroll.top)
            still = now == last ? still + 1 : 0
            last = now
            return still >= 5
        }
    }

    /// Runs the main loop for `seconds`, then lets the main actor's other work run: a test held
    /// in the loop the whole time stalled every other main-actor test until it ended.
    private static func spin(_ seconds: Double) async {
        runLoop(seconds)
        await Task.yield()
    }

    /// Runs the main loop for `seconds`, so the window lays out and draws. Async code may not
    /// run a loop itself; this does, from the main actor, for a slice short enough to let the
    /// actor's other work through between slices.
    private static func runLoop(_ seconds: Double) {
        RunLoop.main.run(until: Date().addingTimeInterval(seconds))
    }
}

@MainActor final class TranscriptScrollProbe {
    var gesture: (@MainActor (Bool) -> Void)?
    var isAwayFromEnd: (@MainActor () -> Bool)?

    /// Establishes the reading position without relying on synthetic wheel delivery.
    func moveUp(_ scroll: NSScrollView, by points: CGFloat) async throws {
        let setScrolling = try #require(gesture)
        let isAwayFromEnd = try #require(isAwayFromEnd)
        setScrolling(true)
        defer { setScrolling(false) }
        let clip = scroll.contentView
        let start = clip.bounds.minY
        let target = NSPoint(x: clip.bounds.minX, y: start - points)
        // An in-progress layout can still apply the old bottom anchor on the first move.
        try #require(await eventually(within: 30) {
            if isAwayFromEnd() && clip.bounds.minY < start { return true }
            clip.scroll(to: target)
            scroll.reflectScrolledClipView(clip)
            return false
        })
    }
}

/// The path of `PushingStack`, as the iPhone's tabs keep theirs.
@MainActor @Observable final class NavPath {
    var path: [NavRoute] = []
}

/// A session at the root of a navigation stack that pushes the sessions it opens, as on iPhone.
private struct PushingStack: View {
    let fleet: Fleet
    let root: SessionKey
    @Bindable var nav: NavPath

    var body: some View {
        NavigationStack(path: $nav.path) {
            SessionView(fleet: fleet, key: root)
                .navigationDestination(for: NavRoute.self) { route in
                    if case .session(let key) = route { SessionView(fleet: fleet, key: key) }
                }
        }
        .environment(\.sessionPath, $nav.path)
    }
}

private extension NSScrollView {
    var height: CGFloat { documentView?.frame.height ?? 0 }
    /// Where the view is scrolled, from the transcript's top, and how far it is from the end.
    var top: CGFloat { documentVisibleRect.minY }
    var fromEnd: CGFloat { height - documentVisibleRect.maxY }
    /// At the transcript's end, to the point. The app's geometry, in whole points, can say the
    /// view is exactly at the end while this reads 1.0: with the lazy stack's content a
    /// fraction of a point tall, at scale 1 the document's frame rounds up to the pixel and the
    /// deepest offset the scroll view allows down (content 24475, offset 24013 in a 462 pt view,
    /// on #783). A view short by more is short.
    var atEnd: Bool { fromEnd <= 1 }
    var position: String { "height=\(height) top=\(top) fromEnd=\(fromEnd)" }
}

@MainActor
struct TranscriptCacheTests {
    /// A 2,000-item session's transcript is built on every update a running turn streams: it
    /// was quadratic, at 0.3 s a build.
    @Test func aLongSessionsTranscriptBuildsWithinBudget() throws {
        var script = Script()
        var model = SessionModel(key: script.key)
        model.apply(SessionUpdate(events: longSession(&script), streaming: []))
        #expect(model.log.count >= 2000)
        let start = ContinuousClock.now
        let blocks = Transcript.collapsed(model)
        #expect(ContinuousClock.now - start < .milliseconds(100))
        #expect(blocks.count == 300)
    }

    /// The view asks for the transcript on each redraw: it is built once per change to the
    /// session, and a view that read it redraws when the session changes.
    @Test func theTranscriptIsBuiltOncePerChange() throws {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            Issue.record("cannot open a fresh profile")
            return
        }
        var script = Script("01A", host: "h")
        fleet.applyForTesting(SessionUpdate(events: [script.event(created())], streaming: []), to: script.key)
        let first = fleet.transcript(script.key)
        #expect(first.isEmpty)

        let invalidated = Mutex(false)
        withObservationTracking { _ = fleet.transcript(script.key) } onChange: { invalidated.withLock { $0 = true } }
        fleet.applyForTesting(SessionUpdate(events: [], streaming: [
            Item(agentMessage: nil, parentCallId: nil, id: "s", turnId: "t", body: .assistantMessage(text: "Hel")),
        ]), to: script.key)
        #expect(invalidated.withLock { $0 })
        let blocks = fleet.transcript(script.key)
        guard case .assistant(_, let text, let streaming) = blocks.first else {
            Issue.record("the transcript was not built again: \(blocks)")
            return
        }
        #expect(text == "Hel" && streaming)
    }
}

struct FoldSpotTests {
    let viewport = CGRect(x: 0, y: -600, width: 400, height: 800)

    @Test func theFoldedLineTakesTheClosingLinesPlaceOnScreen() {
        // A line 3/4 down the view, in its own space with the view's bounds converted to it.
        let line = CGRect(x: 0, y: -10, width: 80, height: 20)
        #expect(FoldSpot.anchor(of: line, in: viewport) == UnitPoint(x: 0, y: 0.75))
    }

    @Test func aLineOutOfSightLandsAtTheViewsEdge() {
        #expect(FoldSpot.anchor(of: CGRect(x: 0, y: 900, width: 80, height: 20), in: viewport).y == 1)
        #expect(FoldSpot.anchor(of: CGRect(x: 0, y: -2000, width: 80, height: 20), in: viewport).y == 0)
        #expect(FoldSpot.anchor(of: .zero, in: .zero) == .bottom)
    }
}
