import Foundation
import Herder
@testable import HerderKit
import Testing

private func item(_ id: String, _ body: ItemBody, turn: String = "t1") -> EventBody {
    .itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: id, turnId: turn, body: body))
}

struct TranscriptTests {
    /// A call's line shows its output's first line that is not blank, trimmed, and counts the
    /// others that are not, whatever ends the lines.
    @Test func aCallsOutputIsItsFirstLineThatIsNotBlank() {
        let cases: [(String, String, Int)] = [
            ("", "", 0),
            ("one", "one", 0),
            ("\n\n  \t\n  first line  \r\nsecond\r\n\r\n \u{00A0}\nthird\u{2028}fourth\n", "first line", 3),
            ("a\u{0085}b\u{000B}c\u{000C}d\re", "a", 4),
            ("\t\u{3000}indented\u{3000}\n", "indented", 0),
        ]
        for (text, output, more) in cases {
            let read = ToolCall.read(text)
            #expect(read.line == output, "\(text.debugDescription)")
            #expect(read.more == more, "\(text.debugDescription)")
            // As it was read before it was read in one pass.
            let lines = text.split(whereSeparator: \.isNewline).map { $0.trimmingCharacters(in: .whitespaces) }
                .filter { !$0.isEmpty }
            #expect(read.line == lines.first ?? "")
            #expect(read.more == max(lines.count - 1, 0))
        }
    }

    @Test func toolCallsGroupWithTheirResults() {
        var script = Script()
        let model = script.model([
            created(), .turnStarted(turnId: "t1"),
            item("u", .userMessage(text: "Fix it", attachments: [])),
            item("c1", .toolCall(name: "Bash", input: #"{"command":"cargo test"}"#)),
            item("r1", .toolResult(callId: "c1", output: "running 3 tests\nok\n", isError: false)),
            item("c2", .toolCall(name: "Edit", input: #"{"file_path":"a.rs","old_string":"x","new_string":"y\nz"}"#)),
            item("r2", .toolResult(callId: "c2", output: "no such file", isError: true)),
            item("a", .assistantMessage(text: "Done.")),
            .turnCompleted(turnId: "t1", usage: nil),
        ])
        let blocks = Transcript.blocks(model)
        guard blocks.count == 3, case .tools(_, let calls) = blocks[1] else {
            Issue.record("unexpected blocks: \(blocks)")
            return
        }
        #expect(calls.map(\.summary) == ["cargo test", "a.rs"])
        #expect(calls.map(\.outcome) == [.ok, .failed])
        #expect(calls[0].output == "running 3 tests")
        #expect(calls[0].moreLines == 1)
        #expect((calls[1].added, calls[1].removed) == (2, 1))
        #expect(calls[1].kind == .edit)
    }

    @Test func toolGroupsStaySeparateAcrossTurnsWithReusedIds() {
        var script = Script()
        let model = script.model([
            created(), .turnStarted(turnId: "t1"),
            item("c1", .toolCall(name: "Bash", input: "{}")),
            item("r1", .toolResult(callId: "c1", output: "first", isError: false)),
            .turnCompleted(turnId: "t1", usage: nil), .turnStarted(turnId: "t2"),
            item("c1", .toolCall(name: "Bash", input: "{}"), turn: "t2"),
            item("r1", .toolResult(callId: "c1", output: "second", isError: false), turn: "t2"),
            .turnCompleted(turnId: "t2", usage: nil),
        ])
        let groups = Transcript.blocks(model).compactMap { block -> [ToolCall]? in
            if case .tools(_, let calls) = block { return calls }
            return nil
        }
        #expect(groups.count == 2)
        #expect(groups.map { $0.map(\.output) } == [["first"], ["second"]])
    }

    @Test func resultsAttachAcrossApprovalNoticesAndProseDuringStreamingAndReplay() {
        var script = Script()
        var model = script.model([
            created(), .turnStarted(turnId: "t1"),
            item("c1", .toolCall(name: "Bash", input: "{}")),
            .approvalRequested(approvalId: "a1", turnId: "t1", toolCallId: "c1", summary: "Run command?", routedTo: .user, reason: nil, secret: nil, secretRequest: nil),
            .approvalResolved(approvalId: "a1", decision: .allow, answeredBy: .user),
            item("a", .assistantMessage(text: "Waiting for the command.")),
        ])
        let result = Item(agentMessage: nil, parentCallId: nil, id: "r1", turnId: "t1", body: .toolResult(callId: "c1", output: "partial", isError: false))
        model.apply(SessionUpdate(events: [], streaming: [result]))
        guard case .tools(_, let streamingCalls) = Transcript.blocks(model)[0] else {
            Issue.record("missing tool group")
            return
        }
        #expect(streamingCalls[0].output == "partial")
        #expect(streamingCalls[0].outcome == .running)
        model.apply(SessionUpdate(events: [
            script.event(item("r1", .toolResult(callId: "c1", output: "failed", isError: true))),
            script.event(.turnCompleted(turnId: "t1", usage: nil)),
            script.event(.turnStarted(turnId: "t2")),
            script.event(item("c1", .toolCall(name: "Bash", input: "{}"), turn: "t2")),
            script.event(item("r1", .toolResult(callId: "c1", output: "second", isError: false), turn: "t2")),
            script.event(.turnCompleted(turnId: "t2", usage: nil)),
        ], streaming: []))
        let groups = Transcript.blocks(model).compactMap { block -> [ToolCall]? in
            if case .tools(_, let calls) = block { return calls }
            return nil
        }
        #expect(groups.map { $0.map(\.output) } == [["failed"], ["second"]])
        #expect(groups.map { $0.map(\.outcome) } == [[.failed], [.ok]])
    }

    @Test func eventsBecomeNoticesWordedAsInTheTUI() {
        var script = Script()
        let model = script.model([
            created(), .turnStarted(turnId: "t1"),
            .questionAsked(questionId: "q", turnId: "t1", text: "Which?", choices: ["Red", "Blue"], multiSelect: false, routedTo: .user, reason: nil),
            .questionAnswered(questionId: "q", answer: .choice(index: 1), answeredBy: .user),
            .modelSwitched(model: "haiku"),
            .turnFailed(turnId: "t1", error: TurnError(class: .fatal, message: "boom")),
        ])
        let notices = Transcript.blocks(model).compactMap { block -> String? in
            switch block {
            case .notice(let notice): notice.text
            case .failure(let failure): failure.line
            default: nil
            }
        }
        #expect(notices == ["Turn failed: boom"])
    }

    @Test func aQuestionIsOneBlockItsAnswerFillsIn() {
        var script = Script()
        let asked: [EventBody] = [
            created(), .turnStarted(turnId: "t1"),
            .questionAsked(questionId: "q", turnId: "t1", text: "Which?\n\n- **Red**: warm", choices: ["Red", "Blue"],
                           multiSelect: false, routedTo: .user, reason: nil),
        ]
        let waiting = Transcript.blocks(script.model(asked)).compactMap { block -> AskedQuestion? in
            if case .question(let question) = block { question } else { nil }
        }
        #expect(waiting.map(\.answer) == [nil])

        script = Script()
        let answered = Transcript.blocks(script.model(asked + [
            .questionAnswered(questionId: "q", answer: .choice(index: 1), answeredBy: .user),
        ])).compactMap { block -> AskedQuestion? in
            if case .question(let question) = block { question } else { nil }
        }
        #expect(answered.map(\.picked) == [[1]])
        #expect(answered.map(\.answeredBy) == [.user])
    }

    @Test func aMultiSelectAnswerPicksEveryChoiceItNames() {
        var script = Script()
        let model = script.model([
            created(), .turnStarted(turnId: "t1"),
            .questionAsked(questionId: "q", turnId: "t1", text: "Which checks?", choices: ["Lint", "Tests", "Docs"],
                           multiSelect: true, routedTo: .user, reason: nil),
            .questionAnswered(questionId: "q", answer: .choices(indices: [0, 2]), answeredBy: .user),
        ])
        let answered = Transcript.blocks(model).compactMap { block -> AskedQuestion? in
            if case .question(let question) = block { question } else { nil }
        }
        #expect(answered.map(\.picked) == [[0, 2]])
    }

    @Test func switchesBecomeHandoffsFromWhatTheSessionRanOn() {
        var script = Script()
        var model = script.model([created()])
        model.apply(SessionUpdate(events: [
            script.event(.modelSwitched(model: "haiku"), by: "tomas"),
            script.event(.accountSwitched(accountId: "work"), by: "tomas"),
            // The daemon's own switch is a handoff like any other.
            script.event(.providerSwitched(provider: "codex", accountId: "gpt", model: "gpt-6.1-sol")),
        ], streaming: []))
        let handoffs = Transcript.blocks(model).compactMap { block -> Handoff? in
            if case .handoff(let handoff) = block { handoff } else { nil }
        }
        let claude = { (model: String, account: AccountId) in Handoff.Side(provider: "claude", model: model, accountId: account) }
        #expect(handoffs.map(\.kind) == [.model, .account, .provider])
        #expect(handoffs.map(\.from) == [claude("opus", "main"), claude("haiku", "main"), claude("haiku", "work")])
        #expect(handoffs.map(\.to) == [claude("haiku", "main"), claude("haiku", "work"), Handoff.Side(provider: "codex", model: "gpt-6.1-sol", accountId: "gpt")])
    }

    @Test func theProviderDefaultResolvingToAModelIsNoHandoff() {
        var script = Script()
        var model = script.model([created(model: "")])
        model.apply(SessionUpdate(events: [
            // The CLI reports the model "" stood for: no handoff, just the model it runs.
            script.event(.modelSwitched(model: "claude-opus-5-5")),
            script.event(.modelSwitched(model: "claude-sonnet-5-5"), by: "tomas"),
        ], streaming: []))
        let handoffs = Transcript.blocks(model).compactMap { block -> Handoff? in
            if case .handoff(let handoff) = block { handoff } else { nil }
        }
        #expect(model.model == "claude-sonnet-5-5")
        #expect(handoffs.map(\.kind) == [.model])
        #expect(handoffs.map(\.from.model) == ["claude-opus-5-5"])
        #expect(handoffs.map(\.to.model) == ["claude-sonnet-5-5"])
    }

    @Test func aForkIsAHandoffBetweenMachines() {
        var script = Script("01B", host: "host-b")
        var model = script.model([created()])
        model.apply(SessionUpdate(events: [
            script.event(.sessionForked(fromSession: "01A", fromHost: "host-a"), by: "tomas"),
            script.event(.accountSwitched(accountId: "work"), by: "tomas"),
        ], streaming: []))
        let handoffs = Transcript.blocks(model).compactMap { block -> Handoff? in
            if case .handoff(let handoff) = block { handoff } else { nil }
        }
        // The fork's move to an account of its new machine is part of the same handoff.
        #expect(handoffs.map(\.kind) == [.machine])
        #expect(handoffs[0].from == Handoff.Side(provider: "claude", model: "opus", accountId: "main", hostId: "host-a"))
        #expect(handoffs[0].to == Handoff.Side(provider: "claude", model: "opus", accountId: "work", hostId: "host-b"))
        let moments = model.moments.compactMap { moment -> Handoff? in
            if case .handoff(let handoff) = moment.kind { handoff } else { nil }
        }
        #expect(moments == handoffs)
    }

    /// The transcript scrolls to what the reader sends: the newest of their messages on its way.
    @Test func theLastSentIsTheNewestMessageOnItsWay() {
        var script = Script()
        var model = script.model([created()])
        #expect(Transcript.blocks(model).lastSentAt == nil)
        let first = Outgoing(text: "first", state: .delivered, sentAt: Date(timeIntervalSince1970: 100))
        let next = Outgoing(text: "next", state: .sending, sentAt: Date(timeIntervalSince1970: 200))
        model.outbox = [first, next]
        #expect(Transcript.blocks(model).lastSentAt == next.sentAt)
        // The session took the newest: what is left on its way is older, not newly sent.
        model.outbox = [first]
        #expect(Transcript.blocks(model).lastSentAt == first.sentAt)
    }

    @Test func aSentPromptShowsUntilTheQueueOrTheSessionTakesIt() {
        var script = Script()
        var model = script.model([created(), .turnStarted(turnId: "t1")])
        let outgoing = Outgoing(text: "next", state: .delivered)
        model.outbox = [outgoing]
        // Running: the message shows until the machine's queue lists it; the tray has it then.
        #expect(Transcript.blocks(model).last == .user(id: outgoing.id.uuidString, text: "next", outgoing: outgoing))
        model.settle([QueuedPrompt(promptId: "p1", text: "next", images: 0, by: "sample", agentMessage: nil)], head: model.lastSeq)
        #expect(model.outbox.isEmpty)
        #expect(Transcript.blocks(model).last == .working(since: model.turnStartedAt, waiting: false))
        // Idle: the message, then the wait for the agent to take it, until it does.
        model.apply(script.event(.turnCompleted(turnId: "t1", usage: nil)))
        model.outbox = [outgoing]
        #expect(Transcript.blocks(model).last == .working(since: nil, waiting: true))
        model.apply(script.event(item("u2", .userMessage(text: "next", attachments: []), turn: "t2")))
        #expect(model.outbox.isEmpty)
    }

    @Test func aPromptAboutToStartStaysInTheTranscriptNotTheTray() {
        var script = Script()
        var model = script.model([created()])
        let outgoing = Outgoing(text: "first", state: .delivered)
        model.outbox = [outgoing]
        // No turn runs: the machine lists the prompt only until it takes it to start the CLI.
        let queue = [QueuedPrompt(promptId: "p1", text: "first", images: 0, by: "sample", agentMessage: nil)]
        model.settle(queue, head: model.lastSeq)
        #expect(model.outbox == [outgoing])
        #expect(model.waiting(in: queue).isEmpty)
        model.settle([], head: model.lastSeq)
        #expect(Transcript.blocks(model).contains(.user(id: outgoing.id.uuidString, text: "first", outgoing: outgoing)))
    }

    /// A fold hours behind its machine still shows a turn the machine ended long ago. The
    /// prompt its queue lists is about to start, not waiting behind that turn: it stays in the
    /// transcript, through the machine taking it off the queue, until the journal shows it.
    @Test func aSentPromptStaysWhileTheFoldIsBehindItsMachine() {
        var script = Script()
        var model = script.model([created(), .turnStarted(turnId: "t1")])
        let outgoing = Outgoing(text: "next", state: .delivered)
        model.outbox = [outgoing]
        let queue = [QueuedPrompt(promptId: "p1", text: "next", images: 0, by: "sample", agentMessage: nil)]
        model.settle(queue, head: model.lastSeq + 40)
        #expect(model.outbox == [outgoing])
        #expect(model.waiting(in: queue).isEmpty)
        model.settle([], head: model.lastSeq + 42)
        #expect(Transcript.blocks(model).contains(.user(id: outgoing.id.uuidString, text: "next", outgoing: outgoing)))
    }

    /// A prompt whose answer has yet to come that the machine's queue already lists shows once,
    /// in the transcript, not in the tray as well.
    @Test func aPromptOnItsWayThatTheQueueListsShowsOnce() {
        var script = Script()
        var model = script.model([created()])
        let outgoing = Outgoing(text: "next", state: .sending)
        model.outbox = [outgoing]
        let queue = [QueuedPrompt(promptId: "p1", text: "next", images: 0, by: "sample", agentMessage: nil)]
        #expect(model.waiting(in: queue).isEmpty)
        #expect(Transcript.blocks(model, queue: queue).contains(.user(id: outgoing.id.uuidString, text: "next", outgoing: outgoing)))
        model.outbox = [Outgoing(text: "next", state: .failed("refused"))]
        #expect(model.waiting(in: queue) == queue)
    }

    /// A copy folding its journal from the start passes messages sent before with the same
    /// words: only the one journaled after it was sent takes what this device sent.
    @Test func onlyAMessageJournaledAfterTheSendTakesIt() {
        var script = Script()
        let history = [
            created(), .turnStarted(turnId: "t1"), item("u1", .userMessage(text: "yes", attachments: []), turn: "t1"),
            .turnCompleted(turnId: "t1", usage: nil),
        ].map { script.event($0) }
        var model = SessionModel(key: script.key)
        model.apply(SessionUpdate(events: history, streaming: []))
        var outgoing = Outgoing(text: "yes", state: .delivered)
        outgoing.after = model.lastSeq
        var replay = SessionModel(key: script.key)
        replay.outbox = [outgoing]
        replay.apply(SessionUpdate(events: history, streaming: []))
        #expect(replay.outbox == [outgoing])
        model.outbox = [outgoing]
        model.apply(script.event(.turnStarted(turnId: "t2")))
        model.apply(script.event(item("u2", .userMessage(text: "yes", attachments: []), turn: "t2")))
        #expect(model.outbox.isEmpty)
    }

    @Test func claudeSessionsStartOnOpus() {
        #expect(ModelCatalog.defaultModel("claude") == "claude-opus-5-6")
        #expect(ModelCatalog.name("claude-opus-5-6", provider: "claude") == "Claude Opus 5.6")
        #expect(ModelCatalog.defaultModel("codex") == "")
    }

    @Test func streamingItemsFollowTheLog() {
        var script = Script()
        var model = script.model([created(), .turnStarted(turnId: "t1")])
        model.apply(SessionUpdate(events: [], streaming: [Item(agentMessage: nil, parentCallId: nil, id: "s", turnId: "t1", body: .assistantMessage(text: "Hel"))]))
        #expect(Transcript.blocks(model).last == .assistant(id: "t1/s", text: "Hel", streaming: true))
    }
}

@MainActor
struct DefaultAccountTests {
    private func account(_ id: String, _ provider: String, used: Double, fallback: Bool = false) -> Account {
        Account(accountId: id, provider: provider, label: id, configDir: nil, email: nil, usage: [UsageWindow(window: "five_hour", usedPercent: used, resetsAt: nil)], fallback: fallback)
    }

    @Test func theProjectsAccountWinsElseTheLeastUsed() throws {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            Issue.record("cannot open a fresh profile")
            return
        }
        var host = machine("h", name: "h", sessions: [],
                           projects: [Project(projectId: "p", name: "p", paths: [], defaultPermissionMode: nil, defaultAccount: "busy", setupCommand: nil)])
        host.accounts = [account("busy", "claude", used: 90), account("idle", "claude", used: 10), account("gpt", "codex", used: 0)]
        fleet.setMachinesForTesting([host])
        #expect(fleet.defaultAccount(on: "h", projectId: "p", provider: "claude")?.accountId == "busy")
        #expect(fleet.defaultAccount(on: "h", projectId: nil, provider: "claude")?.accountId == "idle")
        #expect(fleet.defaultAccount(on: "h", projectId: "p", provider: "codex")?.accountId == "gpt")
    }

    @Test func aFallbackAccountIsPickedOnlyOnceEveryOtherIsUsedUp() throws {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            Issue.record("cannot open a fresh profile")
            return
        }
        var host = machine("h", name: "h", sessions: [],
                           projects: [Project(projectId: "p", name: "p", paths: [], defaultPermissionMode: nil, defaultAccount: "spare", setupCommand: nil)])
        host.accounts = [account("main", "claude", used: 90), account("spare", "claude", used: 0, fallback: true)]
        fleet.setMachinesForTesting([host])
        #expect(fleet.defaultAccount(on: "h", projectId: nil, provider: "claude")?.accountId == "main")
        // A project naming it still uses it.
        #expect(fleet.defaultAccount(on: "h", projectId: "p", provider: "claude")?.accountId == "spare")
        host.accounts[0] = account("main", "claude", used: 100)
        fleet.setMachinesForTesting([host])
        #expect(fleet.defaultAccount(on: "h", projectId: nil, provider: "claude")?.accountId == "spare")
    }

    @Test func repliesOfDifferentTurnsKeepApartWhenTheAdapterReusesItemIds() {
        var script = Script()
        let model = script.model([
            created(),
            .turnStarted(turnId: "t1"),
            item("u1", .userMessage(text: "asd", attachments: []), turn: "t1"),
            item("item-2", .assistantMessage(text: "First."), turn: "t1"),
            .turnCompleted(turnId: "t1", usage: nil),
            .turnStarted(turnId: "t2"),
            item("u2", .userMessage(text: "asd", attachments: []), turn: "t2"),
            item("item-2", .assistantMessage(text: "Second."), turn: "t2"),
            .turnCompleted(turnId: "t2", usage: nil),
        ])
        let blocks = Transcript.blocks(model)
        #expect(Set(blocks.map(\.id)).count == blocks.count)
        #expect(blocks.compactMap { if case .assistant(_, let text, _) = $0 { text } else { nil } } == ["First.", "Second."])
    }

    @Test func aFinishedTurnFoldsItsWorkAboveItsLastReply() {
        var script = Script()
        let model = script.model([
            created(), .turnStarted(turnId: "t1"),
            item("u", .userMessage(text: "Fix it", attachments: [])),
            item("th", .reasoning(text: "Where is it?")),
            item("a1", .assistantMessage(text: "Looking.")),
            item("c1", .toolCall(name: "Bash", input: #"{"command":"cargo test"}"#)),
            item("r1", .toolResult(callId: "c1", output: "ok", isError: false)),
            item("c2", .toolCall(name: "Edit", input: #"{"file_path":"a.rs"}"#)),
            item("a2", .assistantMessage(text: "Done.")),
            .turnCompleted(turnId: "t1", usage: nil),
        ])
        let blocks = Transcript.collapsed(model)
        guard blocks.count == 3, case .user = blocks[0], case .work(let work) = blocks[1],
              case .assistant(_, "Done.", _) = blocks[2] else {
            Issue.record("unexpected blocks: \(blocks)")
            return
        }
        #expect(work.id == "work-t1")
        #expect(work.blocks.map(\.id) == ["t1/th", "t1/a1", "tools-t1/c1"])
        // From turn_started, the second event, to turn_completed, the tenth, a second apart.
        #expect(work.duration == 8)
        #expect(work.title == "Worked for 8s")
    }

    @Test func aReplyBeforeTheToolsStaysInViewAboveTheWork() {
        var script = Script()
        let model = script.model([
            created(), .turnStarted(turnId: "t1"),
            item("u", .userMessage(text: "Fix it", attachments: [])),
            item("a", .assistantMessage(text: "On it.")),
            item("c1", .toolCall(name: "Bash", input: "{}")),
            item("r1", .toolResult(callId: "c1", output: "ok", isError: false)),
            .turnFailed(turnId: "t1", error: TurnError(class: .fatal, message: "boom")),
        ])
        let blocks = Transcript.collapsed(model)
        guard blocks.count == 4, case .assistant(_, "On it.", _) = blocks[1], case .work(let work) = blocks[2],
              case .failure(let failure) = blocks[3] else {
            Issue.record("unexpected blocks: \(blocks)")
            return
        }
        #expect(work.blocks.map(\.id) == ["tools-t1/c1"])
        #expect(failure.line == "Turn failed: boom")
    }

    @Test func theRunningTurnFoldsItsToolCallsUnderWorkingAndKeepsItsProse() {
        var script = Script()
        let model = script.model([
            created(), .turnStarted(turnId: "t1"),
            item("u", .userMessage(text: "Fix it", attachments: [])),
            item("a", .assistantMessage(text: "Done.")),
            .turnCompleted(turnId: "t1", usage: nil), .turnStarted(turnId: "t2"),
            item("u", .userMessage(text: "Again", attachments: []), turn: "t2"),
            item("c1", .toolCall(name: "Bash", input: #"{"command":"ls"}"#), turn: "t2"),
            item("r1", .toolResult(callId: "c1", output: "a.rs", isError: false), turn: "t2"),
            item("c2", .toolCall(name: "Bash", input: #"{"command":"pwd"}"#), turn: "t2"),
            item("a", .assistantMessage(text: "Found it."), turn: "t2"),
            item("th", .reasoning(text: "Now the logs."), turn: "t2"),
            item("c3", .toolCall(name: "Bash", input: #"{"command":"tail log"}"#), turn: "t2"),
        ])
        let blocks = Transcript.collapsed(model)
        // A turn with only its reply has no work to fold; the running one folds all of its work
        // where it starts, around its prose, and stays at work below.
        guard blocks.count == 6, case .assistant(_, "Done.", _) = blocks[1], case .user(_, "Again", _, _, _, _) = blocks[2],
              case .work(let work) = blocks[3], case .assistant(_, "Found it.", _) = blocks[4],
              case .working = blocks[5] else {
            Issue.record("unexpected blocks: \(blocks)")
            return
        }
        #expect(work.id == "work-t2")
        #expect(work.title == "Working")
        #expect(work.blocks.map(\.id) == ["tools-t2/c1", "t2/th", "tools-t2/c3"])
        guard case .tools(_, let calls) = work.blocks[0] else { return }
        #expect(calls.map(\.output) == ["a.rs", ""])
    }

    @Test func theRunningTurnStaysAtWorkWhileItsReasoningStreams() {
        var script = Script()
        var model = script.model([
            created(), .turnStarted(turnId: "t1"),
            item("u", .userMessage(text: "Fix it", attachments: [])),
        ])
        model.streaming = [Item(agentMessage: nil, parentCallId: nil, id: "th", turnId: "t1", body: .reasoning(text: "Hmm"))]
        guard case .working = Transcript.collapsed(model).last else {
            Issue.record("no working line: \(Transcript.collapsed(model))")
            return
        }
        model.streaming = [Item(agentMessage: nil, parentCallId: nil, id: "a", turnId: "t1", body: .assistantMessage(text: "On it"))]
        guard case .assistant = Transcript.collapsed(model).last else {
            Issue.record("the streaming reply is not last: \(Transcript.collapsed(model))")
            return
        }
    }

    @Test func eachTurnKeepsHowLongItRan() {
        var script = Script()
        let model = script.model([
            created(), .turnStarted(turnId: "t1"), .turnCompleted(turnId: "t1", usage: nil),
            .turnStarted(turnId: "t2"), item("c1", .toolCall(name: "Bash", input: "{}"), turn: "t2"),
            .turnInterrupted(turnId: "t2"), .turnStarted(turnId: "t3"),
        ])
        #expect(model.turnTimes["t1"]?.duration == 1)
        #expect(model.turnTimes["t2"]?.duration == 2)
        #expect(model.turnTimes["t3"]?.started != nil)
        #expect(model.turnTimes["t3"]?.duration == nil)
    }

    @Test func workReadsAsHowLongItTook() {
        func title(_ duration: TimeInterval?) -> String { TurnWork(turnId: "t", duration: duration, blocks: []).title }
        #expect(title(48) == "Worked for 48s")
        #expect(title(125) == "Worked for 2m 5s")
        #expect(title(3720) == "Worked for 1h 2m")
        #expect(title(nil) == "Worked")
        #expect(title(0) == "Worked")
        #expect(title(0.4) == "Worked")
    }

    @Test func aRunOfToolCallsSumsUpByKind() {
        func calls(_ name: String, _ inputs: [String]) -> [ToolCall] {
            inputs.map { Transcript.toolCall(id: "\(name)-\($0)", name: name, input: #"{"file_path":"\#($0)","command":"\#($0)","pattern":"\#($0)"}"#, running: false) }
        }
        let run = calls("Bash", ["a", "b", "c", "d"]) + calls("Edit", ["x.rs", "y.rs", "x.rs"]) + calls("Read", ["1", "2", "3"])
            + calls("Grep", ["p", "q"])
        #expect(Transcript.summary(run) == "Ran 4 commands, edited 2 files, read 3 files, searched 2 times")
        #expect(Transcript.summary(calls("WebFetch", ["u"])) == "Fetched 1 page")
    }

    /// Of two queued messages with the same words, the one journaled is off the queue.
    @Test func aQueuedMessageIsTakenByItsIdNotItsWords() {
        var script = Script()
        var model = script.model([.turnStarted(turnId: "t1")])
        let queue = ["p1", "p2"].map {
            QueuedPrompt(promptId: $0, text: "continue", images: 0, by: "sample", agentMessage: nil)
        }
        let head = model.lastSeq
        #expect(model.untaken(queue, since: head) == queue)
        model.apply(SessionUpdate(events: [script.event(.itemAdded(item: Item(
            agentMessage: nil, parentCallId: nil, id: "p2", turnId: "t2",
            body: .userMessage(text: "continue", attachments: []))))], streaming: []))
        #expect(model.untaken(queue, since: head).map(\.promptId) == ["p1"])
        #expect(model.untaken(queue, since: model.lastSeq) == queue)
    }

    @Test func onlyTheQueuedCopyOfADeliveredMessageSettlesIt() {
        var model = SessionModel(key: SessionKey(hostId: "h", sessionId: "s"))
        model.turn = "t1"
        let typing = Outgoing(text: "next", images: [], state: .sending)
        let failed = Outgoing(text: "next", images: [], state: .failed("refused"))
        let delivered = Outgoing(text: "next", images: [], state: .delivered)
        model.outbox = [typing, failed, delivered]
        let agent = AgentMessage(senderSessionId: "other", messageId: "m1", hopCount: 1, permissionCeiling: .ask)
        model.settle([QueuedPrompt(promptId: "p1", text: "next", images: 0, by: nil, agentMessage: agent)], head: model.lastSeq)
        #expect(model.outbox == [typing, failed, delivered])
        model.settle([QueuedPrompt(promptId: "p2", text: "next", images: 0, by: "sample", agentMessage: nil)], head: model.lastSeq)
        #expect(model.outbox == [typing, failed])
    }

    /// A message its machine has not taken in time says it was not delivered, even while the
    /// machine reads connected, as a phone showed one whose connection was long gone.
    @Test func aMessageNotTakenInTimeSaysItWasNotDelivered() {
        let sent = Date(timeIntervalSince1970: 1_000_000)
        let outgoing = Outgoing(text: "next", state: .sending, sentAt: sent)
        let connected = machine("devbox", name: "devbox", sessions: [])
        let offline = machine("devbox", name: "devbox", sessions: [], connection: .disconnected(error: "unreachable"))
        let soon = sent.addingTimeInterval(3)
        let late = sent.addingTimeInterval(Outgoing.overdue)

        #expect(outgoing.waiting(at: soon, for: connected) == nil)
        #expect(outgoing.waiting(at: late, for: connected)
            == "Not delivered yet. devbox is not answering; it gets the message once it does.")
        #expect(outgoing.waiting(at: soon, for: offline) == "Waiting for devbox: offline · sends when it is back")
        #expect(outgoing.waiting(at: late, for: offline)
            == "Not delivered yet. Waiting for devbox: offline · sends when it is back")
        // Once the machine has it, or refused it, the line says so instead.
        for state: Outgoing.State in [.delivered, .failed("refused")] {
            #expect(Outgoing(text: "next", state: state, sentAt: sent).waiting(at: late, for: connected) == nil)
        }
    }
}

struct TurnFailureTests {
    @Test func aLimitSaysSoAndWhenItResets() {
        let error = TurnError(class: .limitReached, message: "You've hit your individual spend limit · run /usage-credits to raise it, or visit claude.ai/admin-settings/usage · your session limit resets 11:20pm (Europe/Vilnius)")
        #expect(TurnFailure.summary(error) == "usage limit reached · resets 11:20pm (Europe/Vilnius)")
    }

    @Test func otherErrorsKeepTheirFirstClause() {
        #expect(TurnFailure.summary(TurnError(class: .fatal, message: "boom")) == "boom")
        #expect(TurnFailure.summary(TurnError(class: .transient, message: "overloaded · try again\nlater")) == "overloaded")
    }

    @Test func aShortenedFailureKeepsTheWholeMessage() {
        var script = Script()
        let message = "spend limit · your session limit resets 9pm"
        let model = script.model([created(), .turnStarted(turnId: "t1"), .turnFailed(turnId: "t1", error: TurnError(class: .limitReached, message: message))])
        let failure = Transcript.blocks(model).compactMap { block -> Failure? in
            if case .failure(let failure) = block { failure } else { nil }
        }.last
        #expect(failure?.line == "Turn failed: usage limit reached · resets 9pm")
        #expect(failure?.error.message == message)
    }
}
