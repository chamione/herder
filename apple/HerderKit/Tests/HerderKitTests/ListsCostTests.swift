import Foundation
import Herder
@testable import HerderKit
import Testing

/// What rebuilding the lists costs the main thread. They are rebuilt as any session streams,
/// up to ten times a second: a large fleet's rebuild held the Mac app's main thread for most
/// of every second, and the open transcript went blank. Each budget is the best of three runs.
@MainActor
struct ListsCostTests {
    /// A coordinator's agents are found without searching the session for each: a running
    /// session of 400 turns, each with an agent call, took a quarter of a second, twice a rebuild.
    @Test func aLongCoordinatorsAgentsAreListedWithinBudget() {
        var script = Script("01A", host: "h")
        let model = script.model(Self.coordinator(turns: 400))
        #expect(model.turn != nil)
        var agents: [NativeAgent] = []
        let took = Self.best { agents = NativeAgent.listed(in: model) }
        // The running turn's agent, done since it started.
        #expect(agents.map(\.id.turnId) == ["t399"])
        #expect(took < .milliseconds(60), "took \(took)")
    }

    /// 2,400 sessions, each listed by its own machine and by a hub, in task trees of eight: the
    /// lists passed every session's machine, head and state through each of their arrays by
    /// value, a retain for each of their fields, three times what they take now.
    @Test func aWideFleetsListsBuildWithinBudget() {
        var sessions: [SessionKey: SessionModel] = [:]
        var machines: [Machine] = []
        var hubbed: [SessionHead] = []
        for m in 0..<3 {
            let host = "h\(m)"
            var ids: [SessionId] = []
            for n in 0..<800 {
                let id = "01S\(m)x\(n)"
                let parent: SessionId? = n % 8 == 0 ? nil : "01S\(m)x\(n - n % 8)"
                var script = Script(id, host: host)
                sessions[script.key] = script.model([created(parent: parent), .turnStarted(turnId: "t"),
                                                     .turnCompleted(turnId: "t", usage: nil)])
                ids.append(id)
                hubbed.append(SessionHead(sessionId: id, hostId: host, headSeq: 0, status: .idle, parent: parent,
                                          parentHost: nil, task: nil, title: nil, projectId: nil, chat: false,
                                          accountId: "main", childrenNeedYou: 0, queue: [], threads: []))
            }
            machines.append(machine(host, name: host, sessions: ids))
        }
        var hub = machine("hub", name: "hub", sessions: [])
        hub.sessions = hubbed
        machines.append(hub)
        let copies = Lists.copies(machines)
        var lists = Lists()
        let took = Self.best { lists = Lists(machines: machines, sessions: sessions, copies: copies) }
        #expect(lists.projects.flatMap(\.live).count == 2400)
        #expect(took < .milliseconds(120), "took \(took)")
    }

    /// `turns` turns of prose, tool calls and an agent each; the last one still running.
    static func coordinator(turns: Int) -> [EventBody] {
        func item(_ id: String, _ turn: String, _ body: ItemBody) -> EventBody {
            .itemAdded(item: Item(agentMessage: nil, parentCallId: nil, id: id, turnId: turn, body: body))
        }
        var bodies: [EventBody] = [created()]
        for t in 0..<turns {
            let turn = "t\(t)"
            bodies.append(.turnStarted(turnId: turn))
            bodies.append(item("u", turn, .userMessage(text: "Step \(t).", attachments: [])))
            for c in 0..<4 {
                bodies.append(item("m\(c)", turn, .assistantMessage(text: "Reading the code.")))
                bodies.append(item("c\(c)", turn, .toolCall(name: "Bash", input: #"{"command":"cargo test"}"#)))
                bodies.append(item("r\(c)", turn, .toolResult(callId: "c\(c)", output: "ok", isError: false)))
            }
            bodies.append(item("a", turn, .toolCall(name: "Agent", input: #"{"description":"Audit","prompt":"Audit the code"}"#)))
            bodies.append(item("ar", turn, .toolResult(callId: "a", output: "Found it.", isError: false)))
            if t < turns - 1 { bodies.append(.turnCompleted(turnId: turn, usage: nil)) }
        }
        return bodies
    }

    /// The shortest of three runs of `work`.
    static func best(_ work: () -> Void) -> Duration {
        (0..<3).map { _ in ContinuousClock().measure(work) }.min() ?? .zero
    }
}
