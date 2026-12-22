import Foundation
import Herder
import Synchronization

/// A tool call with what came back.
struct ToolCall: Hashable, Identifiable {
    enum Kind: Hashable { case command, edit, read, search, web, other }
    enum Outcome: Hashable { case running, ok, failed, unknown }

    let id: ItemId
    let name: String
    let kind: Kind
    /// The input's telling value: the command, the path, the pattern.
    let summary: String
    var outcome: Outcome
    /// The first line of the output, and how many more there are.
    var output: String = ""
    var moreLines = 0
    var added = 0
    var removed = 0
}

/// A block of a session's transcript, as the session view shows it.
extension [TranscriptBlock] {
    /// When this device sent the newest message the transcript shows on its way: what the reader
    /// just sent, which the transcript scrolls to wherever they were.
    var lastSentAt: Date? {
        compactMap { block -> Date? in
            guard case .user(_, _, _, .some(let outgoing), _, _) = block else { return nil }
            return outgoing.sentAt
        }.max()
    }
}

enum TranscriptBlock: Hashable, Identifiable {
    /// A user message; `outgoing` while it is on its way from this device. `followUp` when herder
    /// sent it on its own.
    case user(id: String, text: String, attachments: [Attachment] = [], outgoing: Outgoing?, agentMessage: AgentMessage? = nil,
              followUp: FollowUp? = nil)
    /// The agent is working, or about to, since the date.
    case working(since: Date?, waiting: Bool)
    case assistant(id: String, text: String, streaming: Bool)
    case reasoning(id: String, text: String, streaming: Bool)
    case tools(id: String, calls: [ToolCall])
    /// What the agent published with `publish`, in its own card.
    case artifact(Artifact)
    case children(id: String, [ChildRef])
    /// A child's report in full: one the owner has to see, as a failed or interrupted turn's.
    case report(ChildReport)
    /// Plain reports next to each other, in order, as one line that opens the inspector's
    /// agents, where they read in full.
    case reports(id: String, [ChildReport])
    case agents(id: String, [NativeAgent])
    case notice(Notice)
    /// A failed turn: its card while it stands, else a line.
    case failure(Failure)
    /// A message held while the session's account needs signing in again.
    case held(id: String, text: String)
    case question(AskedQuestion)
    case handoff(Handoff)
    /// A turn's tool calls and reasoning behind one line; a finished turn's passing prose too.
    case work(TurnWork)

    var id: String {
        switch self {
        case .user(let id, _, _, _, _, _), .assistant(let id, _, _), .reasoning(let id, _, _), .tools(let id, _),
             .children(let id, _): id
        case .agents(let id, _), .reports(let id, _): id
        case .artifact(let artifact): "artifact-\(artifact.id)"
        case .working: "working"
        case .notice(let notice): "notice-\(notice.id)"
        case .failure(let failure): "failure-\(failure.id)"
        case .held(let id, _): "held-\(id)"
        case .question(let question): "question-\(question.seq)"
        case .handoff(let handoff): "handoff-\(handoff.id)"
        case .report(let report): "report-\(report.id)"
        case .work(let work): work.id
        }
    }

}

/// What a turn did on the way to its answer, in order.
struct TurnWork: Hashable, Identifiable {
    let turnId: TurnId
    /// From the turn's start to its end; `nil` when the journal lacks either.
    let duration: TimeInterval?
    let blocks: [TranscriptBlock]
    /// The turn runs now, so its work is still growing.
    var running = false

    /// The same for the running turn and once it is done, so a fold opened while it runs stays open.
    var id: String { "work-\(turnId)" }

    /// "Working" while the turn runs; then "Worked for 1m 5s", or "Worked" without a duration.
    var title: String {
        if running { return "Working" }
        // Under a second reads as no time at all: "Worked for 0s" says nothing.
        guard let duration, duration >= 1 else { return "Worked" }
        let seconds = Int(duration.rounded())
        let (hours, minutes) = (seconds / 3600, seconds % 3600 / 60)
        if hours > 0 { return "Worked for \(hours)h \(minutes)m" }
        if minutes > 0 { return "Worked for \(minutes)m \(seconds % 60)s" }
        return "Worked for \(seconds)s"
    }
}

/// A child session the agent spawned.
struct ChildRef: Hashable {
    let sessionId: SessionId
    let task: String
}

enum Transcript {
    /// The session's transcript: completed entries, streaming content, and pending or failed sends.
    /// Consecutive tool calls and their results group into one block.
    /// `queue` is the session's queue on its machine, which shows here while the account holds it.
    static func blocks(_ model: SessionModel, queue: [QueuedPrompt] = []) -> [TranscriptBlock] {
        build(model, parent: nil, queue: queue).blocks
    }

    static func blocks(_ model: SessionModel, parent: NativeAgent.ID?) -> [TranscriptBlock] {
        build(model, parent: parent, queue: []).blocks
    }

    /// The messages the session holds while its account needs signing in again, oldest first:
    /// those on the machine's queue, then those this device sent that the queue does not list yet.
    static func held(_ model: SessionModel, queue: [QueuedPrompt]) -> [TranscriptBlock] {
        guard model.status == .needsLogin else { return [] }
        return model.waiting(in: queue).map { .held(id: $0.promptId, text: $0.text) }
            + model.outbox.filter { $0.state == .delivered }.map { .held(id: $0.id.uuidString, text: $0.text) }
    }

    /// The session's transcript with each turn's work folded behind a `.work` block: what stays
    /// in view is the user's messages, each finished turn's last reply, the running turn's prose,
    /// and what needs the user.
    static func collapsed(_ model: SessionModel, queue: [QueuedPrompt] = []) -> [TranscriptBlock] {
        let (blocks, turns) = build(model, parent: nil, queue: queue)
        var hidden: [TurnId: [Int]] = [:]
        var replies: [TurnId: Int] = [:]
        for (index, block) in blocks.enumerated() {
            guard let turn = turns[index] else { continue }
            switch block {
            case .assistant where turn != model.turn:
                if let reply = replies[turn] { hidden[turn, default: []].append(reply) }
                replies[turn] = index
            case .tools, .reasoning, .agents:
                hidden[turn, default: []].append(index)
            default:
                break
            }
        }
        // The work sits above the turn's last reply, or where it starts when it follows that reply.
        // The running turn's sits where it starts, so it stays put as the turn goes on.
        var folds: [Int: TurnWork] = [:]
        for (turn, indices) in hidden {
            let indices = indices.sorted()
            guard let first = indices.first else { continue }
            let reply = replies[turn].flatMap { $0 > first ? $0 : nil }
            folds[reply ?? first] = TurnWork(turnId: turn, duration: model.turnTimes[turn]?.duration,
                                             blocks: indices.map { blocks[$0] }, running: turn == model.turn)
        }
        let folded = Set(hidden.values.joined())
        var result: [TranscriptBlock] = []
        for (index, block) in blocks.enumerated() {
            if let work = folds[index] { result.append(.work(work)) }
            if !folded.contains(index) { result.append(block) }
        }
        return result
    }

    /// The transcript as the owner's conversation with the lead: each run of plain reports as
    /// one `.reports` line where the run was, and only a report that `stands` in full. `stands`
    /// is asked of each report with whether it is its child's latest.
    static func quietingReports(_ blocks: [TranscriptBlock],
                                stands: (ChildReport, _ latest: Bool) -> Bool) -> [TranscriptBlock] {
        var latest: [SessionId: UInt64] = [:]
        for case .report(let report) in blocks { latest[report.sessionId] = report.id }
        var result: [TranscriptBlock] = []
        var run: [ChildReport] = []
        func flush() {
            if let first = run.first { result.append(.reports(id: "reports-\(first.id)", run)) }
            run = []
        }
        for block in blocks {
            if case .report(let report) = block, !stands(report, latest[report.sessionId] == report.id) {
                run.append(report)
            } else {
                flush()
                result.append(block)
            }
        }
        flush()
        return result
    }

    /// The blocks, each with the turn of the items it shows, if any.
    private static func build(
        _ model: SessionModel, parent: NativeAgent.ID?, queue: [QueuedPrompt]
    ) -> (blocks: [TranscriptBlock], turns: [TurnId?]) {
        var blocks: [TranscriptBlock] = []
        var turns: [TurnId?] = []
        func append(_ block: TranscriptBlock, turn: TurnId? = nil) {
            blocks.append(block)
            turns.append(turn)
        }
        var calls: [ToolCall] = []
        var callsTurn = ""
        var children: [ChildRef] = []
        var agents: [NativeAgent] = []

        func flushCalls() {
            if let first = calls.first {
                append(.tools(id: "tools-\(callsTurn)/\(first.id)", calls: calls), turn: callsTurn)
            }
            calls = []
        }
        func flushChildren() {
            if let first = children.first { append(.children(id: "children-\(first.sessionId)", children)) }
            children = []
        }
        func flushAgents() {
            if let first = agents.first {
                append(.agents(id: "agents-\(first.id.turnId)-\(first.id.callId)", agents), turn: first.id.turnId)
            }
            agents = []
        }
        let agentItems = AgentItems(model)
        let items = agentItems.items
        // Looked up for each tool call: searching the items for each made a long session's
        // transcript quadratic, rebuilt on every token a turn streams.
        var results: [String: Item] = [:]
        var parents: Set<String> = []
        for item in items {
            if case .toolResult(let callId, _, _) = item.body {
                results["\(item.turnId)/\(item.parentCallId ?? "")/\(callId)"] = item
            }
            if let parent = item.parentCallId { parents.insert("\(item.turnId)/\(parent)") }
        }
        func belongs(_ item: Item) -> Bool {
            if let parent { return item.turnId == parent.turnId && item.parentCallId == parent.callId }
            return item.parentCallId == nil
        }
        func add(_ item: Item, streaming: Bool) {
            guard belongs(item) else { return }
            // Adapters number items per turn, so an item id alone repeats across turns.
            let id = "\(item.turnId)/\(item.id)"
            switch item.body {
            case .toolCall(let name, let input):
                flushChildren()
                if NativeAgent.isAgent(name) || parents.contains("\(item.turnId)/\(item.id)") {
                    flushCalls()
                    agents.append(NativeAgent(item: item, in: agentItems, runningTurn: model.turn,
                                              working: model.status == .running, times: model.itemTimes))
                } else {
                    flushAgents()
                    if callsTurn != item.turnId { flushCalls() }
                    if calls.isEmpty { callsTurn = item.turnId }
                    var call = toolCall(id: item.id, name: name, input: input, running: streaming || model.turn == item.turnId)
                    // Results can arrive after intervening prose or another agent's output.
                    let resultKey = "\(item.turnId)/\(item.parentCallId ?? "")/\(item.id)"
                    if let result = results[resultKey], case .toolResult(_, let output, let isError) = result.body {
                        // A result in the journal was read as it was folded.
                        let streaming = model.streaming.contains(result)
                        call.attach(streaming ? ToolCall.read(output) : model.toolOutputs[resultKey] ?? ToolCall.read(output),
                                    isError: isError, streaming: streaming)
                    }
                    calls.append(call)
                }
            case .toolResult:
                // Its call took it from `results` already, wherever it arrived.
                break
            case .userMessage(let text, let attachments):
                flushCalls(); flushChildren(); flushAgents()
                append(.user(id: id, text: text, attachments: attachments, outgoing: nil, agentMessage: item.agentMessage,
                             followUp: item.followUp), turn: item.turnId)
            case .assistantMessage(let text):
                flushCalls(); flushChildren(); flushAgents()
                append(.assistant(id: id, text: text, streaming: streaming), turn: item.turnId)
            case .reasoning(let text):
                flushCalls(); flushChildren(); flushAgents()
                append(.reasoning(id: id, text: text, streaming: streaming), turn: item.turnId)
            case .unknown:
                break
            }
        }

        for entry in model.log {
            switch entry {
            case .item(let item): add(item, streaming: false)
            case .notice(let notice):
                guard parent == nil else { continue }
                flushCalls(); flushChildren(); flushAgents()
                append(.notice(notice))
            case .failure(let failure):
                // The failure that stands goes last, below what it holds.
                guard parent == nil, failure.resolution != nil else { continue }
                flushCalls(); flushChildren(); flushAgents()
                append(.failure(failure))
            case .question(let question):
                guard parent == nil else { continue }
                flushCalls(); flushChildren(); flushAgents()
                append(.question(question))
            case .handoff(let handoff):
                guard parent == nil else { continue }
                flushCalls(); flushChildren(); flushAgents()
                append(.handoff(handoff))
            case .report(let report):
                guard parent == nil else { continue }
                flushCalls(); flushChildren(); flushAgents()
                append(.report(report))
            case .artifact(let artifact):
                guard parent == nil else { continue }
                flushCalls(); flushChildren(); flushAgents()
                append(.artifact(artifact))
            case .child(let sessionId, let task):
                guard parent == nil else { continue }
                flushCalls(); flushAgents()
                children.append(ChildRef(sessionId: sessionId, task: task))
            }
        }
        for item in model.streaming { add(item, streaming: true) }
        flushCalls()
        flushChildren()
        flushAgents()
        if parent != nil { return (blocks, turns) }
        // The turn running now, then what waits behind it; or, idle, what was sent and the wait
        // for the agent to take it.
        // Streaming reasoning folds into the turn's work, so only a streaming reply shows it going.
        let streamingVisible = model.streaming.contains {
            guard $0.parentCallId == nil, case .assistantMessage(let text) = $0.body else { return false }
            return !text.isEmpty
        }
        if model.turn != nil && !streamingVisible {
            append(.working(since: model.turnStartedAt, waiting: false))
        }
        // What the machine queued shows above the composer, from its queue, not here; while the
        // account needs signing in again, here, held.
        let held = held(model, queue: queue)
        for outgoing in model.outbox where held.isEmpty || outgoing.state != .delivered {
            append(.user(id: outgoing.id.uuidString, text: outgoing.text, outgoing: outgoing))
        }
        for block in held { append(block) }
        if model.turn == nil && held.isEmpty && model.outbox.contains(where: { $0.state == .delivered }) {
            append(.working(since: nil, waiting: true))
        }
        if let failure = model.standingFailure { append(.failure(failure)) }
        return (blocks, turns)
    }

    static func toolCall(id: ItemId, name: String, input: Json, running: Bool) -> ToolCall {
        let read = readInput(input)
        var call = ToolCall(id: id, name: name, kind: kind(name), summary: read.summary,
                            outcome: running ? .running : .unknown)
        call.added = read.added
        call.removed = read.removed
        return call
    }

    /// What a call's line shows of its input, by the input. The transcript is built again on
    /// every round a turn streams, and parsing every call's JSON each time took most of it.
    private static func readInput(_ input: Json) -> (summary: String, added: Int, removed: Int) {
        if let read = inputs.withLock({ $0[input] }) { return read }
        let object = (try? JSONSerialization.jsonObject(with: Data(input.utf8))) as? [String: Any] ?? [:]
        let keys = ["command", "file_path", "path", "pattern", "url", "query", "description", "prompt"]
        let summary = keys.lazy.compactMap { object[$0] as? String }.first.map(firstLine) ?? ""
        var read = (summary: summary, added: 0, removed: 0)
        if let new = object["new_string"] as? String {
            read.added = lineCount(new)
            read.removed = lineCount(object["old_string"] as? String ?? "")
        } else if let content = object["content"] as? String {
            read.added = lineCount(content)
        }
        inputs.withLock { inputs in
            // Bounded: a long-running app reads many sessions' calls.
            if inputs.count >= 8192 { inputs.removeAll(keepingCapacity: true) }
            inputs[input] = read
        }
        return read
    }

    private static let inputs = Mutex<[Json: (summary: String, added: Int, removed: Int)]>([:])

    /// A run of tool calls in a line, by kind in the order they first ran: "Ran 4 commands,
    /// edited 2 files". Edits and reads count the files they touched.
    static func summary(_ calls: [ToolCall]) -> String {
        var kinds: [ToolCall.Kind] = []
        for call in calls where !kinds.contains(call.kind) { kinds.append(call.kind) }
        let parts = kinds.map { kind -> String in
            let of = calls.filter { $0.kind == kind }
            let files = Set(of.map(\.summary)).count
            func counted(_ count: Int, _ one: String, _ many: String) -> String { "\(count) \(count == 1 ? one : many)" }
            return switch kind {
            case .command: "ran " + counted(of.count, "command", "commands")
            case .edit: "edited " + counted(files, "file", "files")
            case .read: "read " + counted(files, "file", "files")
            case .search: "searched " + counted(of.count, "time", "times")
            case .web: "fetched " + counted(of.count, "page", "pages")
            case .other: "used " + counted(of.count, "tool", "tools")
            }
        }
        let line = parts.joined(separator: ", ")
        return line.prefix(1).uppercased() + line.dropFirst()
    }

    static func kind(_ name: String) -> ToolCall.Kind {
        let name = name.lowercased()
        if ["bash", "shell", "exec", "command", "terminal"].contains(where: name.contains) { return .command }
        if ["edit", "write", "patch"].contains(where: name.contains) { return .edit }
        if ["read", "view", "cat"].contains(where: name.contains) { return .read }
        if ["grep", "glob", "search", "find", "ls"].contains(where: name.contains) { return .search }
        if ["web", "fetch", "url"].contains(where: name.contains) { return .web }
        return .other
    }

    private static func lineCount(_ text: String) -> Int {
        text.isEmpty ? 0 : text.split(separator: "\n", omittingEmptySubsequences: false).count
    }
}

extension ToolCall {
    mutating func attach(_ read: Read, isError: Bool, streaming: Bool) {
        (output, moreLines) = (read.line, read.more)
        outcome = streaming ? .running : isError ? .failed : .ok
    }

    /// What a call's line shows of its output.
    struct Read: Hashable {
        let line: String
        let more: Int
    }

    /// `text`'s first line that is not blank, trimmed, and how many more such lines follow,
    /// lines ending as `Character.isNewline` says and blank as `CharacterSet.whitespaces` does:
    /// in one pass over the bytes that copies no line but the first, as an output runs to
    /// thousands of lines.
    static func read(_ text: String) -> Read {
        var text = text
        var lines = 0
        let line = text.withUTF8 { bytes in
            let (first, count) = Self.lines(bytes)
            lines = count
            return first.map { String(decoding: UnsafeBufferPointer(rebasing: bytes[$0]), as: UTF8.self) } ?? ""
        }.trimmingCharacters(in: .whitespaces)
        return Read(line: line, more: max(lines - 1, 0))
    }

    /// The byte range of the first line of `bytes` that is not blank, and how many are not.
    private static func lines(_ bytes: UnsafeBufferPointer<UInt8>) -> (first: Range<Int>?, count: Int) {
        var first: Range<Int>?
        var count = 0
        var start = 0
        var blank = true
        var index = 0
        while index < bytes.count {
            let byte = bytes[index]
            let length = byte < 0x80 ? 1 : byte < 0xE0 ? 2 : byte < 0xF0 ? 3 : 4
            let next = min(index + length, bytes.count)
            switch kind(bytes, at: index, length: next - index) {
            case .newline:
                if !blank {
                    count += 1
                    if first == nil { first = start..<index }
                }
                start = next
                blank = true
            case .space:
                break
            case .other:
                blank = false
            }
            index = next
        }
        if !blank {
            count += 1
            if first == nil { first = start..<bytes.count }
        }
        return (first, count)
    }

    private enum ByteKind { case newline, space, other }

    /// What the scalar of `length` bytes at `index` is: one `Character.isNewline` holds for
    /// (U+000A to U+000D, U+0085, U+2028, U+2029), one of `CharacterSet.whitespaces` (tab and
    /// the space separators), or another.
    private static func kind(_ bytes: UnsafeBufferPointer<UInt8>, at index: Int, length: Int) -> ByteKind {
        let lead = bytes[index]
        switch length {
        case 1:
            if (0x0A...0x0D).contains(lead) { return .newline }
            return lead == 0x09 || lead == 0x20 ? .space : .other
        case 2 where lead == 0xC2:
            // U+0085, U+00A0
            return bytes[index + 1] == 0x85 ? .newline : bytes[index + 1] == 0xA0 ? .space : .other
        case 3:
            let (second, third) = (bytes[index + 1], bytes[index + 2])
            switch (lead, second) {
            // U+2028, U+2029; U+2000 to U+200A, U+202F
            case (0xE2, 0x80):
                if third == 0xA8 || third == 0xA9 { return .newline }
                return (0x80...0x8A).contains(third) || third == 0xAF ? .space : .other
            // U+205F
            case (0xE2, 0x81): return third == 0x9F ? .space : .other
            // U+1680
            case (0xE1, 0x9A): return third == 0x80 ? .space : .other
            // U+3000
            case (0xE3, 0x80): return third == 0x80 ? .space : .other
            default: return .other
            }
        default:
            return .other
        }
    }
}
