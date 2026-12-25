import Foundation
import Herder
import Observation

/// A session on a machine. `hostId` is the machine the app is connected to, which for a hub
/// is the hub, not the host the session runs on.
struct SessionKey: Hashable, Sendable {
    let hostId: HostId
    let sessionId: SessionId
}

/// An approval or a question waiting on someone, oldest first in its session.
struct Pending: Hashable {
    enum Kind: Hashable {
        case approval(summary: String)
        case question(text: String, choices: [String], multiSelect: Bool)
    }

    /// The approval or question id.
    let id: String
    let turnId: TurnId
    let kind: Kind
    var routedTo: Route
    var reason: EscalationReason?
    var note: String?
    /// When it was asked, or escalated to the user.
    var since: Date
    /// For an agent's `store_secret`, what to store, which an owner allows from its card.
    var secret: SecretStoreRequest?
    /// For an agent's `request_secret`, the secret an owner supplies from its card.
    var secretRequest: SecretRequest?
}

/// A session's state, observed on its own: see `Fleet.session(_:)`.
@MainActor
@Observable
final class SessionBox {
    var model: SessionModel {
        didSet {
            transcript = nil
            revision &+= 1
        }
    }
    /// Counts the changes to `model`: a fold that ran away from the main actor tells by it
    /// whether the session changed here meanwhile.
    @ObservationIgnored private(set) var revision = 0
    /// The transcript as the session view shows it, for the queue it was built with: built once
    /// per change to the session, not on each redraw of the view.
    @ObservationIgnored private var transcript: (queue: [QueuedPrompt], blocks: [TranscriptBlock])?

    init(_ model: SessionModel) {
        self.model = model
    }

    /// `Transcript.collapsed` of the session with `queue`.
    func transcript(queue: [QueuedPrompt]) -> [TranscriptBlock] {
        // Read first, so a view that asks redraws when the session changes, cached or not.
        let model = model
        if let transcript, transcript.queue == queue { return transcript.blocks }
        let blocks = Transcript.collapsed(model, queue: queue)
        transcript = (queue, blocks)
        return blocks
    }
}

/// A session's state, folded from its events as the TUI does (crates/herder-tui/src/session.rs):
/// status comes from `session_status_changed`, approvals and questions are pending until
/// resolved or answered, and a turn's questions go when the turn ends.
struct SessionModel {
    private(set) var key: SessionKey
    /// Whether the first update, with every cached event, has arrived.
    var loaded = false
    var repo: String?
    var worktree: String?
    var branch: String?
    var provider: Provider?
    var model: String?
    var accountId: AccountId?
    var mode: PermissionMode?
    var parent: SessionId?
    /// The machine its parent runs on when that is another machine; `nil` for a parent on its own.
    var parentHost: HostId?
    var task: String?
    /// The user its agents act for, as the machine picks them: whoever sent its latest prompt,
    /// or who forked it, whose history before was prompted by another machine's users.
    var actsFor: UserId?
    /// The title a user or the small model gave the session, from `title_changed`.
    var titled: String?
    var status: SessionStatus = .idle
    /// When a turn that hit its usage limit runs again, while the session waits for the reset.
    var retryAt: Date?
    var turn: TurnId?
    var approvals: [Pending] = []
    var questions: [Pending] = []
    /// How many questions were asked since none was pending, answered or not: the pinned one is
    /// number `questionRun - questions.count + 1` of them.
    var questionRun = 0
    var prs: [PullRequest] = []
    /// Why the last turn failed, until the next one starts.
    var failure: String?
    var lastMessage: String?
    /// The last tool call of the turn running now, as its activity line says it.
    var lastTool: String?
    /// How many agents the turn's last run of herder spawn calls started.
    private var spawned = 0
    var streaming: [Item] = []
    var updatedAt: Date?
    /// The transcript: completed items, events worth a line, and spawned children, in order.
    var log: [LogEntry] = []
    /// What each tool result in `log` shows on its call's line, by turn, parent call and call:
    /// read as it is folded, not on each of the transcript's builds, which come with every round
    /// a turn streams.
    var toolOutputs: [String: ToolCall.Read] = [:]
    /// What the user sent from this device, until the session takes it as a user message or
    /// the machine's queue lists it behind a running turn.
    var outbox: [Outgoing] = []
    /// The prompts journaled, users' and agents', oldest first, with the event each came in;
    /// see `untaken`.
    private var prompts: [(seq: UInt64, id: PromptId)] = []
    /// When the running turn started.
    var turnStartedAt: Date?
    /// When each turn started and ended, for how long it worked.
    var turnTimes: [TurnId: TurnTime] = [:]
    /// Every event, worded, oldest first.
    var timeline: [TimelineEntry] = []
    /// The events that matter, oldest first, with a turn's tool calls folded into one.
    var moments: [Moment] = []
    /// Where each turn's folded tool calls sit in `moments`.
    private var toolMoments: [TurnId: Int] = [:]
    var stats = SessionStats()
    /// How each ended turn ended, for the reports a child sends its parent.
    var turnEnds: [TurnId: TurnEnd] = [:]
    /// When each item was journaled, by "turn/item": how long a provider's own sub-agent ran.
    var itemTimes: [String: Date] = [:]

    init(key: SessionKey) {
        self.key = key
    }

    /// Hands what this device sent over to the machine's queue once it lists it behind a
    /// running turn: the queue tray shows it from then on. With no turn running, a listed prompt
    /// is about to start, and the machine takes it off the queue before it journals it; it stays
    /// here till then, so it does not vanish while the CLI starts.
    ///
    /// `head` is the journal's last event as the machine lists it. A fold behind it may show a
    /// turn that ended long ago, and a prompt the queue lists is then about to start: handed
    /// over, it went from the transcript as soon as the machine took it off the queue, before
    /// the fold showed it journaled. A session folded hours behind its host lost the message
    /// the user sent that way.
    mutating func settle(_ queue: [QueuedPrompt], head: UInt64) {
        guard turn != nil, lastSeq >= head else { return }
        for prompt in queue where prompt.agentMessage == nil {
            if let index = outbox.firstIndex(where: { $0.state == .delivered && $0.text == prompt.text }) {
                outbox.remove(at: index)
            }
        }
    }

    /// The prompts of the machine's queue the transcript does not show from the outbox. One
    /// still on its way shows there too: the machine listing it has it, whether or not its
    /// answer has come yet, and it showed twice, in the transcript and in the tray.
    func waiting(in queue: [QueuedPrompt]) -> [QueuedPrompt] {
        var shown = outbox.filter(\.pending).map(\.text)
        return queue.filter { prompt in
            guard prompt.agentMessage == nil, let index = shown.firstIndex(of: prompt.text) else { return true }
            shown.remove(at: index)
            return false
        }
    }

    /// The prompts of `queue` the session has yet to take, where the machine listed it when its
    /// journal ended at `head`: a fold further along shows those journaled since, which are off
    /// the queue. The two come on their own, and the host's queue is all this device has of it
    /// while the session shows from its hub. A prompt is journaled under its id in the queue.
    func untaken(_ queue: [QueuedPrompt], since head: UInt64) -> [QueuedPrompt] {
        guard !queue.isEmpty, lastSeq > head else { return queue }
        let taken = Set(prompts.reversed().prefix { $0.seq > head }.map { $0.id })
        return queue.filter { !taken.contains($0.promptId) }
    }

    /// How far the journal is folded: the last event's number, 0 before any.
    var lastSeq: UInt64 { timeline.last?.seq ?? 0 }

    /// Whether it is catching up with its machine, which lists `head` as its journal's last
    /// event: loaded, with events it missed still on their way, as after a reconnect.
    func catchingUp(to head: UInt64) -> Bool { loaded && lastSeq < head }

    /// Whether it shows more of the session than `other`, another copy's fold or none: loaded
    /// where that is not, or folded further.
    func showsMore(than other: SessionModel?) -> Bool {
        guard loaded else { return false }
        guard let other, other.loaded else { return true }
        return lastSeq > other.lastSeq
    }

    /// The same state as another copy of the session: a hub's of its host's, or the reverse.
    /// Both fold the one journal.
    func keyed(_ key: SessionKey) -> SessionModel {
        var model = self
        model.key = key
        return model
    }

    /// The state the lists show of it, where its machine lists `head`: what is folded once it
    /// has reached the listing, else the listing's status, as the TUI lists a session. Its
    /// journal replays a page at a time, and nothing of it arrives before the first: half
    /// folded, an archived session reads as it ran before it was archived, and would be
    /// listed with the live ones. Archived, it has nothing open: the requests a page shows
    /// were answered or voided further on.
    func listed(as head: SessionHead) -> SessionModel {
        guard !loaded || lastSeq < head.headSeq else { return self }
        var model = self
        model.status = head.status
        if head.status == .archived {
            model.approvals = []
            model.questions = []
        }
        return model
    }

    /// Takes from `kept`, the same journal folded as far, what only this device knows: the
    /// prompts it sent that the journal has yet to show, and a failure card closed here.
    mutating func keepLocal(of kept: SessionModel) {
        outbox = kept.outbox
        if !kept.log.contains(where: { $0.openFailure != nil }) { dismissFailure() }
    }

    mutating func apply(_ update: SessionUpdate) {
        loaded = true
        apply(update.events)
        streaming = update.streaming
    }

    mutating func apply(_ event: Event) { apply([event]) }

    /// Folds `events`, wording the last tool call once they are all in: its activity line
    /// takes parsing its input, and a journal replays thousands of calls of which only the
    /// last one's line can show.
    private mutating func apply(_ events: [Event]) {
        var call: (name: String, input: Json)?
        for event in events { fold(event, lastCall: &call) }
        if let call { lastTool = toolActivity(name: call.name, input: call.input, spawned: spawned) }
    }

    /// Folds one event; `lastCall` is the running turn's last tool call among those folded
    /// with it.
    private mutating func fold(_ event: Event, lastCall: inout (name: String, input: Json)?) {
        record(event)
        let at = Timestamp.date(event.at) ?? updatedAt ?? .now
        note(event, at: at)
        count(event, at: at)
        timeline.append(TimelineEntry(seq: event.seq, at: at, line: TimelineEntry.Line(event.body), by: event.by))
        updatedAt = at
        if case .itemAdded(let item) = event.body { itemTimes["\(item.turnId)/\(item.id)"] = at }
        switch event.body {
        case .itemAdded(let item): if case .userMessage = item.body, let by = event.by { actsFor = by }
        case .sessionForked, .sessionPromoted: actsFor = event.by
        default: break
        }
        switch event.body {
        case .sessionCreated(let repo, let worktree, let branch, let provider, let accountId, let model, let mode, let parent, let parentHost, let task, _, _, _, _, _):
            self.repo = repo
            self.worktree = worktree
            self.branch = branch
            self.provider = provider
            self.accountId = accountId
            self.model = model
            self.mode = mode
            self.parent = parent
            self.parentHost = parentHost
            self.task = task
        case .branchCheckedOut(let branch):
            self.branch = branch
        case .sessionStatusChanged(let status, let retryAt):
            self.status = status
            self.retryAt = status == .waitingForCapacity ? retryAt.flatMap(Timestamp.date) : nil
        case .turnStarted(let turnId):
            turn = turnId
            turnStartedAt = at
            turnTimes[turnId] = TurnTime(started: at)
            lastTool = nil
            lastCall = nil
            spawned = 0
            failure = nil
        case .turnCompleted(let turnId, _):
            endTurn(turnId, at: at)
            turnEnds[turnId] = .completed
        case .turnInterrupted(let turnId):
            endTurn(turnId, at: at)
            turnEnds[turnId] = .interrupted
        case .turnFailed(let turnId, let error):
            endTurn(turnId, at: at)
            turnEnds[turnId] = .failed
            failure = error.message
        case .itemAdded(let item) where item.parentCallId == nil:
            switch item.body {
            case .assistantMessage(let text): lastMessage = text
            case .toolCall(let name, let input):
                spawned = name == "mcp__herder__spawn" ? spawned + 1 : 0
                lastCall = (name, input)
            default: break
            }
        case .approvalRequested(let id, let turnId, _, let summary, let routedTo, let reason, let secret, let secretRequest):
            approvals.append(Pending(
                id: id, turnId: turnId, kind: .approval(summary: summary), routedTo: routedTo,
                reason: reason, since: at, secret: secret, secretRequest: secretRequest))
        case .approvalEscalated(let id, let reason, let note):
            escalate(&approvals, id: id, reason: reason, note: note, at: at)
        case .approvalResolved(let id, _, _):
            approvals.removeAll { $0.id == id }
        case .questionAsked(let id, let turnId, let text, let choices, let multiSelect, let routedTo, let reason):
            if questions.isEmpty { questionRun = 0 }
            questionRun += 1
            questions.append(Pending(
                id: id, turnId: turnId, kind: .question(text: text, choices: choices, multiSelect: multiSelect),
                routedTo: routedTo, reason: reason, since: at))
        case .questionEscalated(let id, let reason, let note):
            escalate(&questions, id: id, reason: reason, note: note, at: at)
        case .questionAnswered(let id, _, _):
            questions.removeAll { $0.id == id }
        case .modelSwitched(let model):
            self.model = model
        case .accountSwitched(let accountId):
            self.accountId = accountId
        case .providerSwitched(let provider, let accountId, let model):
            self.provider = provider
            self.accountId = accountId
            self.model = model
        case .permissionModeChanged(let mode):
            self.mode = mode
        case .prLinked(let pr), .prUpdated(let pr):
            if let index = prs.firstIndex(where: { $0.number == pr.number }) {
                prs[index] = pr
            } else {
                prs.append(pr)
            }
        case .prUnlinked(let number):
            prs.removeAll { $0.number == number }
        case .titleChanged(let title, _):
            titled = title
        case .sessionPromoted:
            parent = nil
            parentHost = nil
        case .itemAdded, .childSpawned, .childReported, .sessionForked, .artifactPublished, .summaryChanged, .threadLinked,
             .unknown:
            break
        }
    }

    /// Adds an event to the transcript, worded as the TUI words it
    /// (crates/herder-tui/src/views/transcript.rs); before `apply` changes the state, so an
    /// answer can name the choice it picked.
    private mutating func record(_ event: Event) {
        func notice(_ text: String, _ tone: Notice.Tone = .info, detail: String? = nil) {
            log.append(.notice(Notice(id: event.seq, text: text, tone: tone, detail: detail)))
        }
        func asked(_ what: String, _ text: String, _ routedTo: Route, _ reason: EscalationReason?) {
            switch (routedTo, reason) {
            case (.primary, _): notice("\(what) for the primary session: \(text)")
            case (.user, let reason?): notice("\(what) for you (\(reason.text.lowercased())): \(text)", .attention)
            case (.user, nil): notice("\(what): \(text)", .attention)
            }
        }
        func escalated(_ what: String, _ reason: EscalationReason, _ note: String?) {
            notice("\(what) escalated to you: \(reason.text.lowercased())" + (note.map { "; the primary says: \($0)" } ?? ""),
                   .attention)
        }
        switch event.body {
        case .itemAdded(let item):
            log.append(.item(item))
            if case .toolResult(let callId, let output, _) = item.body {
                toolOutputs["\(item.turnId)/\(item.parentCallId ?? "")/\(callId)"] = ToolCall.read(output)
            }
            if item.parentCallId == nil, case .userMessage(let text, _) = item.body {
                prompts.append((event.seq, item.id))
                // Only a message journaled after it was sent is it: a copy folding its journal
                // from the start passes the same words sent before.
                if item.agentMessage == nil, item.followUp == nil,
                   let index = outbox.firstIndex(where: { $0.text == text && event.seq > $0.after }) {
                    outbox.remove(at: index)
                }
            }
        case .branchCheckedOut(let branch): notice("Checked out \(branch)")
        case .turnInterrupted: notice("Turn interrupted")
        case .turnFailed(let turnId, let error): failed(turnId, error, seq: event.seq)
        case .turnStarted: resolveFailure(.retried)
        case .turnCompleted: resolveFailure(.resumed)
        case .sessionStatusChanged(let status, _) where self.status == .needsLogin && (status == .idle || status == .running):
            // The account was logged in again, and what it held runs.
            resolveFailure(.signedIn)
        case .approvalRequested(_, _, _, let summary, let routedTo, let reason, _, _):
            asked("Approval", summary, routedTo, reason)
        case .questionAsked(let id, _, let text, let choices, _, let routedTo, let reason):
            log.append(.question(AskedQuestion(
                id: id, seq: event.seq, text: text, choices: choices, routedTo: routedTo, reason: reason)))
        case .approvalEscalated(_, let reason, let note): escalated("Approval", reason, note)
        case .questionEscalated(_, let reason, let note): escalated("Question", reason, note)
        case .approvalResolved(_, let decision, let answeredBy):
            let what = switch decision {
            case .allow: "Allowed"
            case .deny: "Denied"
            case .expired: "Approval expired"
            }
            notice(answeredBy == .user ? what : "\(what) by the primary session")
        case .questionAnswered(let id, let answer, let answeredBy):
            if let index = log.lastIndex(where: { if case .question(let asked) = $0 { asked.id == id } else { false } }),
               case .question(var asked) = log[index] {
                asked.answer = answer
                asked.answeredBy = answeredBy
                log[index] = .question(asked)
            }
        case .childSpawned(let child, _, let task): log.append(.child(sessionId: child, task: task))
        case .childReported(let child, let turnId, let summary):
            log.append(.report(ChildReport(id: event.seq, sessionId: child, turnId: turnId, summary: summary)))
        case .modelSwitched, .accountSwitched, .providerSwitched, .sessionForked:
            if case .accountSwitched = event.body { resolveFailure(.switched) }
            if case .providerSwitched = event.body { resolveFailure(.switched) }
            guard let handoff = handoff(event) else { break }
            if case .handoff(let fork)? = log.last, let merged = fork.joined(handoff) {
                log[log.count - 1] = .handoff(merged)
            } else {
                log.append(.handoff(handoff))
            }
        case .artifactPublished(let title, let attachment, _, let url, let expiresAt):
            log.append(.artifact(Artifact(id: event.seq, title: title, attachment: attachment, url: url,
                                          expiresAt: expiresAt)))
        case .permissionModeChanged(let mode): notice("Permission mode set to \(mode.label.lowercased())")
        case .prLinked(let pr): notice("Pull request #\(pr.number) linked: \(pr.title)")
        case .prUnlinked(let number): notice("Pull request #\(number) unlinked")
        case .sessionCreated, .sessionStatusChanged, .prUpdated,
             .titleChanged, .summaryChanged, .sessionPromoted, .threadLinked, .unknown:
            break
        }
    }

    /// Adds a failed turn to the transcript; the same failure again, with no turn completed
    /// since, folds into it and moves it to the end, so it reads once, after the last attempt.
    private mutating func failed(_ turnId: TurnId, _ error: TurnError, seq: UInt64) {
        let prompt = log.lazy.reversed().compactMap { entry -> String? in
            guard case .item(let item) = entry, item.turnId == turnId, item.parentCallId == nil,
                  case .userMessage(let text, _) = item.body else { return nil }
            return text
        }.first
        if let index = log.lastIndex(where: { $0.openFailure != nil || $0.retriedFailure != nil }),
           case .failure(var failure) = log[index] {
            log.remove(at: index)
            failure.resolution = nil
            if failure.repeats(error) {
                failure.count += 1
                failure.turnId = turnId
                failure.prompt = prompt ?? failure.prompt
                log.append(.failure(failure))
                return
            }
            failure.resolution = .superseded
            log.insert(.failure(failure), at: index)
        }
        log.append(.failure(Failure(id: seq, turnId: turnId, error: error, prompt: prompt, provider: provider,
                                    accountId: accountId)))
    }

    /// The user closed the standing failure's card: it reads as its quiet line from here on.
    mutating func dismissFailure() { resolveFailure(.dismissed) }

    /// The failure that stands, if one does, is over.
    private mutating func resolveFailure(_ resolution: Failure.Resolution) {
        guard let index = log.lastIndex(where: { $0.openFailure != nil }), case .failure(var failure) = log[index] else { return }
        failure.resolution = resolution
        log[index] = .failure(failure)
    }

    /// The failure that stands: no turn has completed since, nor has the session moved on.
    var standingFailure: Failure? {
        log.last { $0.openFailure != nil }?.openFailure
    }

    /// What a switch or a fork moved the session from and to; before `apply` changes the state.
    private func handoff(_ event: Event) -> Handoff? {
        let side: (Handoff.Kind, Handoff.Side)
        var from: HostId?
        switch event.body {
        case .modelSwitched(let model):
            // From the provider's default to the model the CLI reports is the model resolving,
            // not a handoff.
            guard self.model?.isEmpty == false else { return nil }
            side = (.model, Handoff.Side(provider: provider, model: model, accountId: accountId))
        case .accountSwitched(let accountId):
            side = (.account, Handoff.Side(provider: provider, model: model, accountId: accountId))
        case .providerSwitched(let provider, let accountId, let model):
            side = (.provider, Handoff.Side(provider: provider, model: model, accountId: accountId))
        case .sessionForked(_, let fromHost):
            from = fromHost
            side = (.machine, Handoff.Side(provider: provider, model: model, accountId: accountId, hostId: key.hostId))
        default: return nil
        }
        return Handoff(id: event.seq, kind: side.0,
                       from: Handoff.Side(provider: provider, model: model, accountId: accountId, hostId: from), to: side.1)
    }

    /// An answer in words: the choice it picked, while the question is still pending.
    private func answerText(_ id: QuestionId, _ answer: Answer) -> String {
        switch answer {
        case .text(let text): text
        case .choice(let index): choiceText(id, index)
        case .choices(let indices): indices.map { choiceText(id, $0) }.joined(separator: ", ")
        }
    }

    /// The label of choice `index` while the question is still pending, else its number.
    private func choiceText(_ id: QuestionId, _ index: UInt32) -> String {
        questions.first { $0.id == id }.flatMap { pending -> String? in
            guard case .question(_, let choices, _) = pending.kind, Int(index) < choices.count else { return nil }
            return choices[Int(index)]
        } ?? "choice \(index + 1)"
    }

    /// Adds the events that matter to `moments`, before `apply` changes the state: a turn's tool
    /// calls fold into one moment, and status changes, replies and tool results are left out.
    private mutating func note(_ event: Event, at: Date) {
        func add(_ kind: Moment.Kind, turn: TurnId? = self.turn) {
            moments.append(Moment(id: event.seq, at: at, turn: turn, kind: kind))
        }
        switch event.body {
        case .sessionCreated(_, _, let branch, _, _, _, _, _, _, _, _, _, _, _, _): add(.created(branch: branch))
        case .branchCheckedOut(let branch): add(.setting("Checked out \(branch)"))
        case .permissionModeChanged(let mode): add(.setting("Permissions set to \(mode.label.lowercased())"))
        case .turnCompleted(let turnId, _), .turnInterrupted(let turnId), .turnFailed(let turnId, _):
            let duration = turn == turnId ? turnStartedAt.map { at.timeIntervalSince($0) } : nil
            let kind: Moment.Kind = switch event.body {
            case .turnFailed(_, let error): .turnEnded(.failed, duration: duration, error: TurnFailure.summary(error))
            case .turnInterrupted: .turnEnded(.interrupted, duration: duration, error: nil)
            default: .turnEnded(.completed, duration: duration, error: nil)
            }
            add(kind, turn: turnId)
        case .itemAdded(let item) where item.parentCallId == nil:
            switch item.body {
            case .userMessage(let text, _): add(.prompt(text, from: item.agentMessage?.senderSessionId), turn: item.turnId)
            case .toolCall(let name, _):
                if let index = toolMoments[item.turnId], case .tools(var counts) = moments[index].kind {
                    counts[name, default: 0] += 1
                    moments[index].kind = .tools(counts)
                } else {
                    toolMoments[item.turnId] = moments.count
                    add(.tools([name: 1]), turn: item.turnId)
                }
            default: break
            }
        case .approvalRequested(_, let turnId, _, let summary, _, _, _, _): add(.approval(summary), turn: turnId)
        case .approvalResolved(_, let decision, let answeredBy): add(.decided(decision, byUser: answeredBy == .user))
        case .questionAsked(_, let turnId, let text, _, _, _, _): add(.question(text), turn: turnId)
        case .questionAnswered(let id, let answer, let answeredBy):
            add(.answered(answerText(id, answer), byUser: answeredBy == .user))
        case .childSpawned(let child, _, let task): add(.spawned(child, task: task))
        case .childReported(let child, let turnId, let summary): add(.reported(child, summary: summary), turn: turnId)
        case .modelSwitched, .accountSwitched, .providerSwitched, .sessionForked:
            guard let handoff = handoff(event) else { break }
            if let last = moments.last, case .handoff(let fork) = last.kind, let merged = fork.joined(handoff) {
                moments[moments.count - 1].kind = .handoff(merged)
            } else {
                add(.handoff(handoff))
            }
        case .prLinked(let pr): add(.pr(pr, change: "linked"))
        case .prUpdated(let pr):
            // CI and review churn stays out; a merge, a close or a reopen is worth a line.
            if prs.first(where: { $0.number == pr.number })?.state != pr.state {
                add(.pr(pr, change: pr.state.word.lowercased()))
            }
        case .prUnlinked(let number): add(.prUnlinked(number))
        case .titleChanged(let title, _): add(.titled(title))
        case .sessionStatusChanged, .turnStarted, .itemAdded, .approvalEscalated, .questionEscalated, .artifactPublished,
             .summaryChanged, .sessionPromoted, .threadLinked, .unknown:
            break
        }
    }

    /// The moments in runs that share a turn, oldest first: what a turn did, between what
    /// happened outside turns.
    var momentGroups: [MomentGroup] {
        let turns = Dictionary(stats.turnLog.map { ($0.id, $0) }, uniquingKeysWith: { $1 })
        var groups: [MomentGroup] = []
        for moment in moments {
            if let last = groups.last, last.turnId == moment.turn {
                groups[groups.count - 1].moments.append(moment)
            } else {
                groups.append(MomentGroup(turnId: moment.turn, turn: moment.turn.flatMap { turns[$0] }, moments: [moment]))
            }
        }
        return groups
    }

    /// Keeps the session's statistics.
    private mutating func count(_ event: Event, at: Date) {
        switch event.body {
        case .sessionCreated: stats.createdAt = at
        case .turnStarted(let turnId):
            stats.turns += 1
            stats.turnLog.append(TurnRecord(id: turnId, number: stats.turns, started: at, provider: provider, model: model))
        case .turnCompleted(let turnId, _), .turnInterrupted(let turnId), .turnFailed(let turnId, _):
            if turn == turnId, let started = turnStartedAt { stats.busy += at.timeIntervalSince(started) }
            let end: TurnEnd = switch event.body {
            case .turnCompleted: .completed
            case .turnInterrupted: .interrupted
            default: .failed
            }
            switch end {
            case .completed: stats.completed += 1
            case .interrupted: stats.interrupted += 1
            case .failed: stats.failed += 1
            }
            if let index = stats.turnLog.lastIndex(where: { $0.id == turnId }), stats.turnLog[index].end == nil {
                stats.turnLog[index].ended = at
                stats.turnLog[index].end = end
            }
        case .itemAdded(let item) where item.parentCallId == nil:
            switch item.body {
            case .userMessage: stats.prompts += 1
            case .assistantMessage: stats.replies += 1
            case .toolCall(let name, _): stats.tools[name, default: 0] += 1
            default: break
            }
        case .approvalRequested: stats.approvals += 1
        case .approvalResolved(_, let decision, _):
            switch decision {
            case .allow: stats.allowed += 1
            case .deny: stats.denied += 1
            case .expired: stats.expired += 1
            }
        case .questionAsked: stats.questions += 1
        case .modelSwitched, .accountSwitched, .providerSwitched: stats.switches += 1
        default: break
        }
    }

    /// An event as one line of the session's history.
    static func describe(_ body: EventBody) -> String {
        switch body {
        case .sessionCreated(_, _, let branch, let provider, let accountId, let model, _, _, _, _, _, _, _, _, _):
            return "Created \(branch.map { "on \($0)" } ?? "in the folder") · \(provider) \(model) · \(accountId)"
        case .branchCheckedOut(let branch): return "Checked out \(branch)"
        case .sessionStatusChanged(let status, _): return "Status: \(status)"
        case .turnStarted: return "Turn started"
        case .turnCompleted: return "Turn completed"
        case .turnInterrupted: return "Turn interrupted"
        case .turnFailed(_, let error): return "Turn failed: \(firstLine(error.message))"
        case .itemAdded(let item) where item.parentCallId == nil:
            switch item.body {
            case .userMessage(let text, _):
                if let sender = item.agentMessage?.senderSessionId {
                    return "From agent \(sender): \(firstLine(text))"
                }
                return "Prompt: \(firstLine(text))"
            case .assistantMessage(let text): return "Reply: \(firstLine(text))"
            case .reasoning: return "Thinking"
            case .toolCall(let name, let input): return "Tool: \(toolSummary(name: name, input: input))"
            case .toolResult(_, _, let isError): return isError ? "Tool failed" : "Tool finished"
            case .unknown: return "Item"
            }
        case .itemAdded: return "Sub-agent activity"
        case .approvalRequested(_, _, _, let summary, _, _, _, _): return "Approval asked: \(summary)"
        case .approvalEscalated: return "Approval escalated to you"
        case .approvalResolved(_, let decision, _): return "Approval \(decision)"
        case .questionAsked(_, _, let text, _, _, _, _): return "Question: \(firstLine(text))"
        case .questionEscalated: return "Question escalated to you"
        case .questionAnswered: return "Question answered"
        case .childSpawned(_, _, let task): return "Spawned child: \(task)"
        case .childReported(_, _, let summary): return "Child reported: \(firstLine(summary))"
        case .modelSwitched(let model): return "Model: \(model)"
        case .accountSwitched(let accountId): return "Account: \(accountId)"
        case .providerSwitched(let provider, let accountId, let model): return "Provider: \(provider) \(model) · \(accountId)"
        case .permissionModeChanged(let mode): return "Permissions: \(mode.label)"
        case .prLinked(let pr): return "PR #\(pr.number) linked"
        case .prUpdated(let pr): return "PR #\(pr.number) \(pr.state.word.lowercased()), CI \(pr.ci)"
        case .prUnlinked(let number): return "PR #\(number) unlinked"
        case .titleChanged(let title, _): return "Title: \(title)"
        case .summaryChanged(let summary): return "Summary: \(firstLine(summary))"
        case .sessionPromoted: return "Promoted to its own session"
        case .sessionForked(let fromSession, let fromHost): return "Machine: from \(fromHost) (\(fromSession))"
        case .artifactPublished(let title, _, _, _, _): return "Published: \(title)"
        case .threadLinked(let thread): return "Thread linked: \(thread.botId) in \(thread.channelId)"
        case .unknown: return "Event"
        }
    }

    private mutating func endTurn(_ turnId: TurnId, at: Date) {
        if turn == turnId { turn = nil }
        turnTimes[turnId, default: TurnTime()].ended = at
        questions.removeAll { $0.turnId == turnId }
    }

    private func escalate(
        _ list: inout [Pending], id: String, reason: EscalationReason, note: String?, at: Date
    ) {
        guard let index = list.firstIndex(where: { $0.id == id }) else { return }
        list[index].routedTo = .user
        list[index].reason = reason
        list[index].note = note
        list[index].since = at
    }

    /// Requests the user must answer; the ones routed to a primary session are its to answer.
    var forUser: [Pending] {
        (approvals + questions).filter { $0.routedTo == .user }
    }

    /// The request to answer first, as the TUI pins them: the oldest approval, else the oldest
    /// question, on any route or, `userOnly`, only those routed to the user. The questions in
    /// `held`, answered on this device and held until the last of their batch is, are passed
    /// over; with every question held, the last one held is asked again, its answer to change.
    func pinned(_ session: SessionSummary, userOnly: Bool, held: [String] = [], now: Date = .now) -> PendingRequest? {
        let approvals = approvals.filter { !userOnly || $0.routedTo == .user }
        let open = self.questions.filter { !held.contains($0.id) }
        let reasked = open.isEmpty ? held.last { id in self.questions.contains { $0.id == id } } : nil
        let questions = self.questions.filter {
            (!userOnly || $0.routedTo == .user) && (!held.contains($0.id) || $0.id == reasked)
        }
        guard let pending = approvals.first ?? questions.first else { return nil }
        let kind: PendingRequest.Kind = switch pending.kind {
        case .approval(let summary): .approval(summary: summary)
        case .question(let text, let choices, let multiSelect): .question(text: text, choices: choices, multiSelect: multiSelect)
        }
        let reason = pending.routedTo == .primary
            ? "Asked the primary session first; you can still answer"
            : pending.reason?.text
        return PendingRequest(
            requestId: pending.id, session: session, kind: kind, since: pending.since,
            age: Timestamp.age(pending.since, now: now), reason: reason, note: pending.note,
            more: approvals.count + questions.count - 1, secret: pending.secret,
            secretRequest: pending.secretRequest,
            step: approvals.isEmpty && questionRun > 1
                ? .init(number: questionRun - max(open.count, 1) + 1, of: questionRun) : nil)
    }

    var needsUser: Bool {
        status == .needsYou || status == .needsLogin || !forUser.isEmpty
    }

    /// The state in words, as the header says it: "Needs sign-in" while the account is signed out.
    var stateLabel: String {
        status == .needsLogin && forUser.isEmpty ? "Needs sign-in" : state.label
    }

    var state: SessionState {
        if !forUser.isEmpty { return .needsYou }
        switch status {
        case .running: return .running
        case .waitingForCapacity: return .waiting
        // A signed-out account needs the user to log it in again; its prompts wait meanwhile.
        case .needsYou, .needsLogin: return .needsYou
        case .error: return .error
        case .archived: return .archived
        case .moved: return .moved
        case .idle, .unknown: return .idle
        }
    }

    /// The session's title, else its task label, else its branch, as the TUI names a session
    /// in a project; `nil` until the session's creation is known.
    var title: String? {
        titled ?? task ?? branch
    }

    /// What the session is doing now, or the last thing it said.
    var activity: String {
        if let request = forUser.first {
            switch request.kind {
            case .approval(let summary): return summary
            case .question(let text, _, _): return text
            }
        }
        switch state {
        case .running:
            if let item = streaming.last(where: { $0.parentCallId == nil }), let text = item.body.text, !text.isEmpty {
                return firstLine(text)
            }
            return lastTool ?? "Working…"
        case .waiting: return "Waiting for a free slot"
        case .error: return failure.map { "Turn failed: \(firstLine($0))" } ?? "Error"
        case .archived: return "Archived"
        case .moved: return "Moved to another machine"
        case .needsYou where status == .needsLogin:
            return "\(provider.map(ModelCatalog.providerName) ?? "The") account needs sign-in"
        case .needsYou: return "Needs you"
        // A prompt sent here waits for the CLI to start, or for the machine to take it.
        case .idle where outbox.contains(where: \.pending): return "Starting…"
        case .idle, .done: return lastMessage.map(firstLine) ?? (loaded ? "Idle" : "")
        }
    }

    /// Where the session stands as a child of another: an idle child is done once a turn
    /// completed, and failed while its last turn's failure stands.
    var progress: ChildProgress {
        switch state {
        case .running: .running
        case .waiting: .waiting
        case .needsYou: .needsYou
        case .error: .failed
        case .archived: .archived
        case .moved: .moved
        case .idle, .done: failure != nil ? .failed : stats.completed > 0 ? .done : .idle
        }
    }

    /// Time spent in turns, the running one included.
    func runTime(at now: Date) -> TimeInterval {
        stats.busy + (turn != nil ? turnStartedAt.map { max(0, now.timeIntervalSince($0)) } ?? 0 : 0)
    }
}

/// How a turn ended.
enum TurnEnd: Hashable { case completed, interrupted, failed }

/// A child session's progress, as its parent shows it.
enum ChildProgress: Hashable {
    case running, waiting, needsYou, idle, done, failed, archived, moved

    var label: String {
        switch self {
        case .running: "Running"
        case .waiting: "Waiting for a free slot"
        case .needsYou: "Needs you"
        case .idle: "Idle"
        case .done: "Done"
        case .failed: "Failed"
        case .archived: "Archived"
        case .moved: "Moved"
        }
    }

    /// The status mark that stands for it.
    var state: SessionState {
        switch self {
        case .running: .running
        case .waiting: .waiting
        case .needsYou: .needsYou
        case .idle, .done: .idle
        case .failed: .error
        case .archived: .archived
        case .moved: .moved
        }
    }
}

extension ItemBody {
    /// The text of a message, reasoning or tool output.
    var text: String? {
        switch self {
        case .userMessage(let text, _), .assistantMessage(let text), .reasoning(let text): text
        case .toolResult(_, let output, _): output
        case .toolCall, .unknown: nil
        }
    }
}

/// A tool call as one line: its name and the first telling string of its input, as the TUI
/// shows it (crates/herder-tui/src/views/transcript.rs).
func toolSummary(name: String, input: Json) -> String {
    let keys = ["command", "file_path", "path", "pattern", "url", "query", "description", "prompt"]
    let object = (try? JSONSerialization.jsonObject(with: Data(input.utf8))) as? [String: Any]
    if let value = keys.lazy.compactMap({ object?[$0] as? String }).first {
        return "\(name) \(firstLine(value))"
    }
    return name
}

/// A tool call as a session's activity line says it, in words rather than the tool's
/// identifier: "Reading Board.swift", "Running cargo", "Starting 3 agents". `spawned` is how
/// many agents a run of herder spawn calls has started so far.
func toolActivity(name: String, input: Json, spawned: Int = 1) -> String {
    let object = (try? JSONSerialization.jsonObject(with: Data(input.utf8))) as? [String: Any] ?? [:]
    func text(_ key: String) -> String? { (object[key] as? String).map(firstLine).flatMap { $0.isEmpty ? nil : $0 } }
    // An MCP tool is called `mcp__<server>__<tool>`.
    let parts = name.components(separatedBy: "__")
    if parts.count >= 3, parts[0] == "mcp" {
        let (server, tool) = (parts[1], parts[2...].joined(separator: "__"))
        if server == "herder" {
            switch tool {
            case "spawn": return spawned > 1 ? "Starting \(spawned) agents" : "Starting an agent"
            case "wait_for": return "Waiting for agents"
            case "status": return "Checking on agents"
            case "send", "send_session": return "Messaging an agent"
            case "answer": return "Answering an agent"
            case "escalate": return "Passing a request to you"
            case "publish": return "Publishing an artifact"
            case "overview": return "Looking over herder"
            case "command": return "Running a herder command"
            case "secrets": return "Checking its secrets"
            default: break
            }
        }
        return "Using \(tool.replacingOccurrences(of: "_", with: " ")) on \(server.replacingOccurrences(of: "_", with: " "))"
    }
    if name == "TodoWrite" { return "Updating its plan" }
    if NativeAgent.isAgent(name) { return text("description").map { "Starting an agent: \($0)" } ?? "Starting an agent" }
    let file = (text("file_path") ?? text("path")).map { URL(fileURLWithPath: $0).lastPathComponent }
    switch Transcript.kind(name) {
    case .command:
        let word = text("command")?.split(separator: " ").first.map(String.init)
        return word.map { "Running \($0)" } ?? "Running a command"
    case .edit: return file.map { "Editing \($0)" } ?? "Editing files"
    case .read: return file.map { "Reading \($0)" } ?? "Reading files"
    case .search: return text("pattern").map { "Searching for \($0)" } ?? "Searching the code"
    case .web:
        let host = text("url").flatMap { URL(string: $0)?.host() }
        return host.map { "Fetching \($0)" } ?? text("query").map { "Searching the web for \($0)" } ?? "Searching the web"
    case .other: return name.contains("_") ? "Using \(name.replacingOccurrences(of: "_", with: " "))" : "Using \(name)"
    }
}

/// The first line of `text` that is not empty, without the space around it. It reads no
/// further than that line, and by scalars, which need no grouping into characters: a reply
/// runs to megabytes, and folding a journal asks for the first line of every one.
func firstLine(_ text: String) -> String {
    // The scalars `Character.isNewline` holds for; none of them joins a character but CR LF.
    let isNewline = { (scalar: Unicode.Scalar) in
        switch scalar.value {
        case 0x0A...0x0D, 0x85, 0x2028, 0x2029: true
        default: false
        }
    }
    let line = text.unicodeScalars.drop(while: isNewline).prefix { !isNewline($0) }
    return String(Substring(line)).trimmingCharacters(in: .whitespaces)
}

enum Timestamp {
    /// Foundation's own parsers: `ISO8601DateFormatter` goes through ICU, and folding a
    /// session's events parsed a date per event: most of the time it took.
    private static let fractional = Date.ISO8601FormatStyle(includingFractionalSeconds: true)
    private static let whole = Date.ISO8601FormatStyle()

    /// Parses an RFC 3339 timestamp, with or without fractional seconds.
    static func date(_ text: String) -> Date? {
        (try? fractional.parse(text)) ?? (try? whole.parse(text))
    }

    /// How long ago, compactly: "now", "5m", "2h", "3d".
    static func age(_ date: Date?, now: Date) -> String {
        guard let date else { return "" }
        let seconds = Int(now.timeIntervalSince(date))
        switch seconds {
        case ..<60: return "now"
        case ..<3600: return "\(seconds / 60)m"
        case ..<86400: return "\(seconds / 3600)h"
        default: return "\(seconds / 86400)d"
        }
    }

    /// How long until, as the TUI writes it: "5d 3h", "2h 13m", "40m".
    static func until(_ date: Date?, now: Date) -> String {
        guard let date else { return "" }
        let minutes = max(0, Int(date.timeIntervalSince(now)) / 60)
        let (days, hours) = (minutes / 1440, minutes % 1440 / 60)
        if days > 0 { return "\(days)d \(hours)h" }
        if hours > 0 { return "\(hours)h \(minutes % 60)m" }
        return "\(minutes)m"
    }
}

/// When a turn started and ended, either missing when the journal lacks its event.
struct TurnTime: Hashable {
    var started: Date?
    var ended: Date?

    var duration: TimeInterval? {
        guard let started, let ended else { return nil }
        return max(0, ended.timeIntervalSince(started))
    }
}

/// One line of a session's transcript.
enum LogEntry: Hashable {
    case item(Item)
    case notice(Notice)
    case failure(Failure)
    case handoff(Handoff)
    case child(sessionId: SessionId, task: String)
    case report(ChildReport)
    case question(AskedQuestion)
    case artifact(Artifact)
}

/// A question the agent asked, with its answer once it has one.
struct AskedQuestion: Hashable {
    let id: QuestionId
    let seq: UInt64
    let text: String
    let choices: [String]
    let routedTo: Route
    let reason: EscalationReason?
    var answer: Answer?
    var answeredBy: Answerer?

    /// The indices of the choices the answer picked; empty unanswered or answered in words.
    var picked: Set<Int> {
        let indices: [UInt32] = switch answer {
        case .choice(let index)?: [index]
        case .choices(let indices)?: indices
        case .text?, nil: []
        }
        return Set(indices.map(Int.init).filter { $0 < choices.count })
    }
}

extension LogEntry {
    /// The failure this line is, while it stands.
    /// A failure a later turn is retrying: it folds back in if that turn fails the same way.
    var retriedFailure: Failure? {
        if case .failure(let failure) = self, failure.resolution == .retried { failure } else { nil }
    }

    var openFailure: Failure? {
        if case .failure(let failure) = self, failure.resolution == nil { failure } else { nil }
    }
}

/// A child session ended a turn and reported back to this one.
struct ChildReport: Hashable {
    let id: UInt64
    let sessionId: SessionId
    /// The child's turn that ended.
    let turnId: TurnId
    /// The child's last message of the turn, or why it failed.
    let summary: String
}

/// An event shown as a line of the transcript.
struct Notice: Hashable {
    enum Tone: Hashable { case info, attention, error }
    let id: UInt64
    let text: String
    let tone: Tone
    /// The whole of what `text` shortens, shown on hover or a click.
    var detail: String?
}

/// A failed turn's error, in a line: what went wrong, without the provider's advice. The whole
/// message stays for the line's detail.
enum TurnFailure {
    static func summary(_ error: TurnError) -> String {
        let parts = error.message.components(separatedBy: " · ").map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
        switch error.class {
        case .limitReached:
            // "… your session limit resets 11:20pm (Europe/Vilnius)" → "resets 11:20pm (…)"
            let reset = parts.lazy.compactMap { part in
                part.range(of: "resets ", options: .caseInsensitive).map { String(part[$0.lowerBound...]) }
            }.first
            return ["usage limit reached", reset].compactMap { $0 }.joined(separator: " · ")
        case .auth:
            return "the account needs signing in again"
        case .unreachable:
            return "the account's endpoint could not be reached"
        case .transient, .fatal:
            let first = parts.first ?? error.message
            let sentence = first.split(separator: "\n").first.map(String.init) ?? first
            return sentence.count > 100 ? String(sentence.prefix(99)) + "…" : sentence
        }
    }
}

/// The session moved to another model, account, provider or machine: what it ran on, and what
/// it runs on from here. A fork is a move to the machine it was forked onto.
struct Handoff: Hashable {
    enum Kind: Hashable { case model, account, provider, machine }
    /// A side of the switch; `nil` where the session had not said yet.
    struct Side: Hashable {
        let provider: Provider?
        let model: String?
        let accountId: AccountId?
        /// The machine, for a move between machines: the host forked from, or the machine the
        /// app reaches the fork through.
        var hostId: HostId? = nil
    }
    let id: UInt64
    let kind: Kind
    let from: Side
    let to: Side

    /// A move between machines with the switch that came right after it, as a fork moves to an
    /// account of its new machine: one handoff, from where the session ran to where it runs now.
    func joined(_ next: Handoff) -> Handoff? {
        guard kind == .machine, next.kind != .machine else { return nil }
        return Handoff(id: id, kind: kind, from: from, to: Side(
            provider: next.to.provider, model: next.to.model, accountId: next.to.accountId, hostId: to.hostId))
    }
}

extension PermissionMode {
    var label: String {
        switch self {
        case .readOnly: "Read only"
        case .ask: "Ask"
        case .autoEdit: "Auto edit"
        case .fullAccess: "Full access"
        }
    }
}

/// A prompt sent from this device, shown until the session takes it.
struct Outgoing: Hashable, Identifiable {
    enum State: Hashable {
        case sending
        /// The daemon has it; it runs when the session is free.
        case delivered
        case failed(String)
    }

    let id = UUID()
    let text: String
    /// The images sent with it, shown until the session takes it.
    var images: [Herder.Image] = []
    /// The files sent with it, shown until the session takes it.
    var files: [PromptFile] = []
    var state: State = .sending
    var sentAt = Date.now
    /// The journal's last event as far as any copy of the session had folded it when this was
    /// sent: the user message it becomes is journaled after.
    var after: UInt64 = 0

    /// Whether it is on its way or delivered, not failed.
    var pending: Bool { if case .failed = state { false } else { true } }

    /// How long a message may be on its way before its line says it has not been delivered. The
    /// client finds a dead connection 5 s after a send and shows the machine as lost 5 s after
    /// that, so a message still on its way by then has no working path to its machine, whatever
    /// the machine's connection reads.
    static let overdue: TimeInterval = 15

    /// How long a message to a connected machine goes without a line: almost every one is
    /// delivered by then, and a line that flashes for a moment says nothing.
    static let quiet: TimeInterval = 1

    /// What the line under the message says while it is on its way to `machine`, given how long
    /// ago it was sent: `nil` while it is simply sending.
    func waiting(at now: Date, for machine: Machine?) -> String? {
        guard state == .sending else { return nil }
        let name = machine?.name ?? "The machine"
        let holdUp = machine.flatMap { $0.connection.holdUp(machine: name, addresses: $0.addresses.count) }
        guard now.timeIntervalSince(sentAt) >= Self.overdue else { return holdUp }
        return "Not delivered yet. " + (holdUp ?? "\(name) is not answering; it gets the message once it does.")
    }
}

/// One event of a session's history.
struct TimelineEntry: Hashable, Identifiable {
    var id: UInt64 { seq }
    let seq: UInt64
    let at: Date
    let line: Line
    /// Who caused it, when someone did.
    let by: UserId?

    var text: String {
        switch line {
        case .worded(let text): text
        case .toolCall(let item): SessionModel.describe(.itemAdded(item: item))
        }
    }

    /// An event's line. A tool call's is worded when it is read: it takes parsing the call's
    /// input, a journal replays thousands of calls, and only the inspector's full log reads
    /// their lines.
    enum Line: Hashable {
        case worded(String)
        indirect case toolCall(Item)

        init(_ body: EventBody) {
            if case .itemAdded(let item) = body, item.parentCallId == nil, case .toolCall = item.body {
                self = .toolCall(item)
            } else {
                self = .worded(SessionModel.describe(body))
            }
        }
    }
}

/// Counts over a session's life.
struct SessionStats: Hashable {
    var createdAt: Date?
    var turns = 0
    var completed = 0
    var failed = 0
    var interrupted = 0
    /// Time spent in turns.
    var busy: TimeInterval = 0
    var prompts = 0
    var replies = 0
    var tools: [String: Int] = [:]
    var approvals = 0
    var allowed = 0
    var denied = 0
    var expired = 0
    var questions = 0
    var switches = 0
    /// Every turn, oldest first.
    var turnLog: [TurnRecord] = []

    /// The tools by use, most used first.
    var toolRanking: [(name: String, count: Int)] { Self.rank(tools) }

    /// Counts by name, highest first, then by name.
    static func rank(_ counts: [String: Int]) -> [(name: String, count: Int)] {
        counts.map { (name: $0.key, count: $0.value) }.sorted { ($0.count, $1.name) > ($1.count, $0.name) }
    }

    /// Time in ended turns by the model they ran on, most time first.
    var modelUse: [ModelUse] {
        var uses: [ModelUse] = []
        for record in turnLog {
            guard let duration = record.duration else { continue }
            if let index = uses.firstIndex(where: { $0.provider == record.provider && $0.model == record.model }) {
                uses[index].time += duration
                uses[index].turns += 1
            } else {
                uses.append(ModelUse(provider: record.provider, model: record.model, time: duration, turns: 1))
            }
        }
        return uses.sorted { $0.time > $1.time }
    }
}

/// A turn: when it ran, how it ended, and on what model.
struct TurnRecord: Hashable, Identifiable {
    let id: TurnId
    /// Its place in the session, from 1.
    let number: Int
    let started: Date
    var ended: Date?
    var end: TurnEnd?
    let provider: Provider?
    let model: String?

    var duration: TimeInterval? { ended.map { $0.timeIntervalSince(started) } }
}

/// The time a session's turns ran on one model.
struct ModelUse: Hashable {
    let provider: Provider?
    let model: String?
    var time: TimeInterval
    var turns: Int
}

/// An event worth a line in the inspector's timeline.
struct Moment: Hashable, Identifiable {
    enum Kind: Hashable {
        /// Without a branch for a session that works in its folder itself.
        case created(branch: String?)
        /// A prompt, from an agent when it names the session that sent it.
        case prompt(String, from: SessionId?)
        /// A turn's tool calls by tool.
        case tools([String: Int])
        case turnEnded(TurnEnd, duration: TimeInterval?, error: String?)
        case handoff(Handoff)
        case pr(PullRequest, change: String)
        case prUnlinked(UInt64)
        case approval(String)
        case decided(ApprovalOutcome, byUser: Bool)
        case question(String)
        case answered(String, byUser: Bool)
        case spawned(SessionId, task: String)
        case reported(SessionId, summary: String)
        case titled(String)
        case setting(String)
    }

    let id: UInt64
    let at: Date
    /// The turn it happened in, if any.
    let turn: TurnId?
    var kind: Kind

    /// A turn's tool calls in a line: "12 tools · Bash ×8, Edit ×3, +1 more".
    static func toolLine(_ counts: [String: Int], shown: Int = 3) -> String {
        let total = counts.values.reduce(0, +)
        let ranked = SessionStats.rank(counts)
        var names = ranked.prefix(shown).map { $0.count > 1 ? "\($0.name) ×\($0.count)" : $0.name }
        if ranked.count > shown { names.append("+\(ranked.count - shown) more") }
        return "\(total) \(total == 1 ? "tool" : "tools") · " + names.joined(separator: ", ")
    }
}

/// A run of moments in one turn, or outside any.
struct MomentGroup: Hashable, Identifiable {
    var id: UInt64 { moments.first?.id ?? 0 }
    let turnId: TurnId?
    /// The turn, when its start is known.
    let turn: TurnRecord?
    var moments: [Moment]
}
