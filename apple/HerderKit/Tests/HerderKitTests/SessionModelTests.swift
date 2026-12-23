import Foundation
import Herder
@testable import HerderKit
import Testing

/// Events for one session, a second apart from 2026-01-01T00:00:00Z.
struct Script {
    var key = SessionKey(hostId: "host-a", sessionId: "01A")
    private var seq: UInt64 = 0

    init(_ sessionId: String = "01A", host: String = "host-a") {
        key = SessionKey(hostId: host, sessionId: sessionId)
    }

    mutating func event(_ body: EventBody, by: UserId? = nil) -> Event {
        seq += 1
        let at = Date(timeIntervalSince1970: 1_767_225_600 + Double(seq))
        return Event(sessionId: key.sessionId, seq: seq, at: at.ISO8601Format(), by: by, body: body)
    }

    mutating func model(_ bodies: [EventBody]) -> SessionModel {
        var model = SessionModel(key: key)
        model.apply(SessionUpdate(events: bodies.map { event($0) }, streaming: []))
        return model
    }
}

func created(task: String? = nil, parent: SessionId? = nil, parentHost: HostId? = nil, branch: String = "herder/abc",
             model: String = "opus") -> EventBody {
    .sessionCreated(
        repo: "/src/demo", worktree: "/wt/demo", branch: branch, provider: "claude", accountId: "main",
        model: model, permissionMode: .ask, parent: parent, parentHost: parentHost, task: task, failoverPin: nil, chat: false, origin: nil,
        personalAgent: nil, scheduleRun: nil)
}

struct SessionModelTests {
    @Test func agentsActForTheLatestPromptsSenderAndAForkForWhoForkedIt() {
        var script = Script()
        let prompt = { (id: String) in
            EventBody.itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: id, turnId: "t1",
                                           body: .userMessage(text: "Go.", attachments: [])))
        }
        var model = SessionModel(key: script.key)
        model.apply(script.event(created(), by: "a-user"))
        model.apply(script.event(prompt("i1"), by: "a-user"))
        #expect(model.actsFor == "a-user")
        // Forked here: the history before was prompted on another machine, by its users.
        model.apply(script.event(.sessionForked(fromSession: "original", fromHost: "host-a"), by: "b-user"))
        #expect(model.actsFor == "b-user")
        // An agent's message prompts for no one.
        model.apply(script.event(prompt("i2")))
        #expect(model.actsFor == "b-user")
        model.apply(script.event(prompt("i3"), by: "carol"))
        #expect(model.actsFor == "carol")
    }

    @Test func aGeneratedTitleNamesTheSessionOverItsBranch() {
        var script = Script()
        var model = script.model([created()])
        #expect(model.title == "herder/abc")
        model.apply(script.event(.titleChanged(title: "Start iOS App Development", source: .auto)))
        #expect(model.title == "Start iOS App Development")
    }

    @Test func anIdleSessionWithAPromptOnItsWaySaysItIsStarting() {
        var script = Script()
        var model = script.model([created()])
        #expect(model.activity == "Idle")
        model.outbox = [Outgoing(text: "Say hello.", state: .delivered)]
        #expect(model.activity == "Starting…")
        model.outbox = [Outgoing(text: "Say hello.", state: .failed("offline"))]
        #expect(model.activity == "Idle")
    }

    @Test func statusComesFromStatusEvents() {
        var script = Script()
        let model = script.model([created(), .sessionStatusChanged(status: .running, retryAt: nil), .turnStarted(turnId: "t1")])
        #expect(model.state == .running)
        #expect(model.title == "herder/abc")
        #expect(model.turn == "t1")
    }

    @Test func anApprovalForTheUserNeedsThemUntilResolved() {
        var script = Script()
        var model = script.model([
            created(), .sessionStatusChanged(status: .running, retryAt: nil), .turnStarted(turnId: "t1"),
            .approvalRequested(approvalId: "a1", turnId: "t1", toolCallId: "i1", summary: "Bash: ls", routedTo: .user, reason: nil, secret: nil, secretRequest: nil),
        ])
        #expect(model.state == .needsYou)
        #expect(model.activity == "Bash: ls")
        model.apply(script.event(.approvalResolved(approvalId: "a1", decision: .allow, answeredBy: .user)))
        #expect(model.state == .running)
    }

    @Test func aStoreSecretApprovalCarriesWhatToStoreToItsCard() {
        let secret = SecretStoreRequest(
            path: "~/Downloads/AuthKey_X.p8", bytes: 257, fingerprint: "2bb80d53", set: "personal",
            name: "ASC_PRIVATE_KEY", description: "", deleteFileAfter: false)
        var script = Script()
        let model = script.model([
            created(), .turnStarted(turnId: "t1"),
            .approvalRequested(
                approvalId: "secret-1", turnId: "t1", toolCallId: "i1", summary: "Store", routedTo: .user,
                reason: nil, secret: secret, secretRequest: nil),
        ])
        #expect(model.forUser.first?.secret == secret)
    }

    @Test func aRequestSecretApprovalCarriesTheSecretToItsCard() {
        let secret = SecretRequest(set: "coingate", name: "GITHUB_SIEM_PAT", description: "", replaces: false)
        var script = Script()
        var model = script.model([
            created(), .turnStarted(turnId: "t1"),
            .approvalRequested(
                approvalId: "secret-1", turnId: "t1", toolCallId: "i1", summary: "Supply the secret GITHUB_SIEM_PAT in coingate",
                routedTo: .user, reason: nil, secret: nil, secretRequest: secret),
        ])
        #expect(model.needsUser)
        #expect(model.forUser.first?.secretRequest == secret)
        #expect(model.forUser.first?.secret == nil)
        model.apply(script.event(.approvalResolved(approvalId: "secret-1", decision: .allow, answeredBy: .user)))
        #expect(model.forUser.isEmpty)
    }

    @Test func aRequestForThePrimaryNeedsTheUserOnlyOnceEscalated() {
        var script = Script()
        var model = script.model([
            created(task: "Write tests", parent: "01P"), .sessionStatusChanged(status: .running, retryAt: nil),
            .turnStarted(turnId: "t1"),
            .questionAsked(questionId: "q1", turnId: "t1", text: "Which?", choices: ["A", "B"], multiSelect: false, routedTo: .primary, reason: nil),
        ])
        #expect(!model.needsUser)
        model.apply(script.event(.questionEscalated(questionId: "q1", reason: .timeout, note: "no idea")))
        #expect(model.needsUser)
        #expect(model.forUser.first?.note == "no idea")
        #expect(model.title == "Write tests")
    }

    @Test func aSessionWhoseAccountNeedsLoginNeedsTheUser() {
        var script = Script()
        let model = script.model([
            created(), .sessionStatusChanged(status: .running, retryAt: nil), .turnStarted(turnId: "t1"),
            .turnFailed(turnId: "t1", error: TurnError(class: .auth, message: "Not logged in")),
            .sessionStatusChanged(status: .needsLogin, retryAt: nil),
        ])
        #expect(model.needsUser)
        #expect(model.state == .needsYou)
    }

    @Test func aTurnsQuestionsGoWhenItEnds() {
        var script = Script()
        let model = script.model([
            created(), .turnStarted(turnId: "t1"),
            .questionAsked(questionId: "q1", turnId: "t1", text: "Which?", choices: [], multiSelect: false, routedTo: .user, reason: nil),
            .turnInterrupted(turnId: "t1"), .sessionStatusChanged(status: .idle, retryAt: nil),
        ])
        #expect(model.questions.isEmpty)
        #expect(model.turn == nil)
        #expect(model.state == .idle)
    }

    @Test func aFailedTurnSaysWhy() {
        var script = Script()
        let model = script.model([
            created(), .turnStarted(turnId: "t1"),
            .turnFailed(turnId: "t1", error: TurnError(class: .limitReached, message: "usage limit reached\nretry later")),
            .sessionStatusChanged(status: .error, retryAt: nil),
        ])
        #expect(model.activity == "Turn failed: usage limit reached")
    }

    @Test func questionsAskedTogetherCountTheAnsweredOnes() {
        var script = Script()
        func ask(_ id: String) -> EventBody {
            .questionAsked(questionId: id, turnId: "t1", text: "Which?", choices: ["Red", "Blue"], multiSelect: false, routedTo: .user, reason: nil)
        }
        func answer(_ id: String) -> EventBody {
            .questionAnswered(questionId: id, answer: .choice(index: 0), answeredBy: .user)
        }
        var model = script.model([created(), .turnStarted(turnId: "t1"), ask("q1"), ask("q2"), ask("q3"), answer("q1")])
        #expect(model.questionRun == 3 && model.questions.count == 2)
        model.apply(script.event(answer("q2")))
        model.apply(script.event(answer("q3")))
        model.apply(script.event(ask("q4")))
        #expect(model.questionRun == 1)
    }

    /// Answers held on this device until the last of a batch: the card asks the next question,
    /// numbered after them, and with all held, the last held again, for its answer to change.
    @Test func heldAnswersPassTheirQuestionsOver() throws {
        var script = Script()
        func ask(_ id: String) -> EventBody {
            .questionAsked(questionId: id, turnId: "t1", text: id, choices: ["Red", "Blue"], multiSelect: false, routedTo: .user, reason: nil)
        }
        let model = script.model([created(), .turnStarted(turnId: "t1"), ask("q1"), ask("q2"), ask("q3")])
        let summary = SessionSummary(
            key: SessionKey(hostId: "h1", sessionId: "s1"), title: "CI", project: "", branch: "", machine: "box",
            state: model.state, activity: model.activity, age: "now")
        let first = try #require(model.pinned(summary, userOnly: false))
        #expect(first.requestId == "q1" && first.step == .init(number: 1, of: 3))
        let next = try #require(model.pinned(summary, userOnly: false, held: ["q1", "gone"]))
        #expect(next.requestId == "q2" && next.step == .init(number: 2, of: 3))
        let last = try #require(model.pinned(summary, userOnly: false, held: ["q1", "q2", "q3"]))
        #expect(last.requestId == "q3" && last.step == .init(number: 3, of: 3))
    }

    @Test func aMultiSelectQuestionIsPinnedAsOne() throws {
        var script = Script()
        let model = script.model([
            created(), .turnStarted(turnId: "t1"),
            .questionAsked(questionId: "q1", turnId: "t1", text: "Which checks?", choices: ["Lint", "Tests"],
                           multiSelect: true, routedTo: .user, reason: nil),
        ])
        let summary = SessionSummary(
            key: SessionKey(hostId: "h1", sessionId: "s1"), title: "CI", project: "", branch: "", machine: "box",
            state: model.state, activity: model.activity, age: "now")
        let pinned = try #require(model.pinned(summary, userOnly: true))
        #expect(pinned.kind == .question(text: "Which checks?", choices: ["Lint", "Tests"], multiSelect: true))
    }

    /// The card's ticks: each tap ticks or unticks a choice, and Submit sends them in order.
    @Test func ticksOnAMultiSelectCardSubmitTogether() {
        var picks = Picks()
        #expect(picks.answer == nil)
        for index in [2, 0, 1, 1] { picks.toggle(index) }
        #expect(picks.answer == .choices(indices: [0, 2]))
        picks.toggle(0)
        picks.toggle(2)
        #expect(picks.answer == nil)
    }

    @Test func pullRequestsAreUpsertedByNumber() {
        var script = Script()
        func pr(_ state: PrState) -> PullRequest {
            PullRequest(number: 7, url: "https://example.com/7", title: "Fix", headBranch: "fix", state: state,
                        ci: .pending, review: .none, mergeable: .unknown)
        }
        var model = script.model([created(), .prLinked(pr: pr(.open)), .prUpdated(pr: pr(.merged))])
        #expect(model.prs.map(\.state) == [.merged])
        model.apply(script.event(.prUnlinked(number: 7)))
        #expect(model.prs.isEmpty)
    }

    @Test func theLastReplyIsWhatAnIdleSessionShows() {
        var script = Script()
        let model = script.model([
            created(), .turnStarted(turnId: "t1"),
            .itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: "i1", turnId: "t1", body: .toolCall(name: "Bash", input: #"{"command":"ls -la"}"#))),
            .itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: "i2", turnId: "t1", body: .assistantMessage(text: "Done.\nMore detail."))),
            .turnCompleted(turnId: "t1", usage: nil), .sessionStatusChanged(status: .idle, retryAt: nil),
        ])
        #expect(model.lastTool == "Running ls")
        #expect(model.activity == "Done.")
    }

    /// A launch folds every session's journal, hundreds of thousands of events, and a file
    /// written or quoted runs to a megabyte: the fold reads of an event what its line shows, the
    /// first line of a reply and the last tool call's input, not each one through. It parsed
    /// every call's input twice and split every reply into its lines, most of a fold's time.
    @Test func foldingAJournalReadsNoMoreOfAnEventThanItsLineShows() throws {
        var script = Script()
        let file = String(repeating: "let delay = base * 2u32.pow(attempt.min(8)) + jitter();\n", count: 20_000)
        let input = String(
            decoding: try JSONSerialization.data(withJSONObject: ["file_path": "src/jobs/retry.rs", "content": file]),
            as: UTF8.self)
        func item(_ id: String, _ body: ItemBody) -> Event {
            script.event(.itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: id, turnId: "t1", body: body)))
        }
        var events = [script.event(created()), script.event(.turnStarted(turnId: "t1"))]
        for round in 0..<100 {
            events.append(item("c\(round)", .toolCall(name: "Write", input: input)))
            events.append(item("m\(round)", .assistantMessage(text: "Wrote the retry worker:\n\n\(file)")))
        }
        var model = SessionModel(key: script.key)
        let start = ContinuousClock.now
        model.apply(SessionUpdate(events: events, streaming: []))
        // Read through, these take seconds.
        #expect(ContinuousClock.now - start < .seconds(1))
        // What it shows is what it showed.
        #expect(model.lastTool == "Editing retry.rs")
        #expect(model.timeline.suffix(2).map(\.text) == ["Tool: Write src/jobs/retry.rs", "Reply: Wrote the retry worker:"])
    }

    @Test func theFirstLineIsTheFirstThatIsNotEmpty() {
        #expect(firstLine("Done.\nMore detail.") == "Done.")
        #expect(firstLine("\n\r\n  Done.  \r\nMore detail.") == "Done.")
        #expect(firstLine("Done.\u{2028}More detail.") == "Done.")
        #expect(firstLine("Fait\u{301}.\nMore detail.") == "Fait\u{301}.")
        #expect(firstLine("  \nDone.") == "")
        #expect(firstLine("\n\n") == "")
        #expect(firstLine("") == "")
    }

    @Test func aToolCallsActivityIsWordsNotItsIdentifier() {
        #expect(toolActivity(name: "Bash", input: #"{"command":"cargo test --workspace"}"#) == "Running cargo")
        #expect(toolActivity(name: "Bash", input: "{}") == "Running a command")
        #expect(toolActivity(name: "Read", input: #"{"file_path":"/repo/apple/Board.swift"}"#) == "Reading Board.swift")
        #expect(toolActivity(name: "Edit", input: #"{"file_path":"src/lib.rs"}"#) == "Editing lib.rs")
        #expect(toolActivity(name: "Grep", input: #"{"pattern":"TaskListRow"}"#) == "Searching for TaskListRow")
        #expect(toolActivity(name: "WebFetch", input: #"{"url":"https://docs.rs/serde"}"#) == "Fetching docs.rs")
        #expect(toolActivity(name: "Task", input: #"{"description":"Review the diff"}"#) == "Starting an agent: Review the diff")
        #expect(toolActivity(name: "mcp__herder__spawn", input: #"{"task":"Helm"}"#) == "Starting an agent")
        #expect(toolActivity(name: "mcp__herder__spawn", input: "{}", spawned: 3) == "Starting 3 agents")
        #expect(toolActivity(name: "mcp__herder__wait_for", input: "{}") == "Waiting for agents")
        #expect(toolActivity(name: "mcp__linear__create_issue", input: "{}") == "Using create issue on linear")
        #expect(toolActivity(name: "TodoWrite", input: "{}") == "Updating its plan")
        #expect(toolActivity(name: "exit_plan_mode", input: "{}") == "Using exit plan mode")
    }

    @Test func aRunOfSpawnsSaysHowManyAgentsItStarted() {
        var script = Script()
        func spawn(_ id: String) -> EventBody {
            .itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: id, turnId: "t1",
                                  body: .toolCall(name: "mcp__herder__spawn", input: #"{"task":"x"}"#)))
        }
        var model = script.model([created(), .turnStarted(turnId: "t1"), spawn("i1"), spawn("i2"), spawn("i3")])
        #expect(model.lastTool == "Starting 3 agents")
        model.apply(script.event(.itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: "i4", turnId: "t1",
                                                       body: .toolCall(name: "mcp__herder__wait_for", input: "{}")))))
        #expect(model.lastTool == "Waiting for agents")
    }
}
