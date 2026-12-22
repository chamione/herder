import Herder
import SwiftUI

/// The signed-in person's personal agent (`docs/specs/personal-agent.md`): pinned at the top of
/// the Board and the chats under its name, its hidden helpers as cards in its transcript that
/// open and promote, and on a hub's page the agent's name and, for owners, the hub's default
/// name and agent prompt.
///
/// The agent's session is the newest live one a machine lists as the person's agent
/// (`Lists.agent`). Its name and why none runs come from the hub, with `get_personal_agent`:
/// asked when the hub connects, whenever the listed agent session changes, and when its
/// settings open.
enum PersonalAgentText {
    /// The name to save from what was typed: `nil`, the hub's default, for an empty one.
    static func name(_ typed: String) -> String? {
        let trimmed = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    /// The pinned row's second line: why no agent runs, else what it is about, else what it is
    /// doing.
    static func line(agent: SessionSummary?, waiting: String?) -> String {
        guard let agent else { return waiting.map { "Waiting: \($0)" } ?? "Starting…" }
        if let summary = agent.summary, !summary.isEmpty { return summary }
        return agent.activity
    }
}

extension Fleet {
    /// The connected hub the person's agent lives on: a hub that knows this device as a person.
    var agentHub: HostId? {
        machines.first { !$0.hosts.isEmpty && $0.personId != nil && $0.connection == .connected }?.hostId
    }

    /// Whether `key` is the person's agent's session, as listed or through another copy.
    func isPersonalAgent(_ key: SessionKey) -> Bool {
        guard let agent = lists.agent?.key else { return false }
        return agent == key || agent == listed(key)
    }

    /// How a machine lists `key`'s session now.
    func head(_ key: SessionKey) -> SessionHead? {
        liveMachines.first { $0.hostId == key.hostId }?.sessions.first { $0.sessionId == key.sessionId }
    }

    /// Asks the hub for the person's agent when the hub connects and whenever the listed agent
    /// session changes; forgets it while no hub is connected.
    func askPersonalAgent() {
        guard let hub = agentHub else {
            personalAgentAsked = nil
            if personalAgent != nil { personalAgent = nil }
            return
        }
        let asked = "\(hub) \(lists.agent?.key.sessionId ?? "")"
        guard asked != personalAgentAsked else { return }
        personalAgentAsked = asked
        Task { try? await changePersonalAgent(.getPersonalAgent) }
    }

    /// Sends a personal agent command to the hub, keeping the agent it answers with.
    func changePersonalAgent(_ command: CommandBody) async throws {
        guard let hub = agentHub else { throw HerderError.Local(detail: "No hub is connected") }
        guard case .personalAgent(let agent) = try await client.send(hostId: hub, command: command) else {
            throw HerderError.Local(detail: "The hub did not answer with the agent")
        }
        personalAgent = agent
    }
}

/// The person's agent, pinned at the top of the Board and the chats: its name, and what it is
/// about or why none runs. A tap opens its session.
// screen: personal-agent-row
struct PersonalAgentRow: View {
    let fleet: Fleet
    let selection: Binding<SessionKey?>?
    @Environment(\.sessionPath) private var path

    /// Whether there is one to pin: an agent session, or the hub's word on why none runs.
    @MainActor static func shows(_ fleet: Fleet) -> Bool {
        fleet.agentHub != nil && (fleet.lists.agent != nil || fleet.personalAgent?.waiting != nil)
    }

    var body: some View {
        let agent = fleet.lists.agent
        let name = fleet.personalAgent?.name ?? "Your agent"
        let line = PersonalAgentText.line(agent: agent, waiting: fleet.personalAgent?.waiting)
        let content = HStack(alignment: .top, spacing: 10) {
            Image(systemName: "person.crop.circle.fill")
                .font(.title3)
                .foregroundStyle(Theme.link)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(name).font(Theme.title).foregroundStyle(Theme.text).lineLimit(1)
                    Spacer(minLength: 8)
                    Text("Your agent").font(Theme.meta).foregroundStyle(Theme.tertiary)
                }
                Text(line)
                    .font(Theme.body)
                    .foregroundStyle(agent == nil ? Theme.attention : Theme.tertiary)
                    .lineLimit(2)
            }
        }
        .padding(.vertical, 8)
        .contentShape(.rect)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("personal-agent")
        if let agent {
            SessionButton(key: agent.key, open: sessionOpener(selection: selection, path: path)) { content }
                .accessibilityLabel("\(name), your agent, \(line)")
        } else {
            content
        }
    }
}

/// A helper of the person's agent, a card where the agent started it: its title, state and
/// summary, Open, and Promote, which makes it a session of its own in the session list.
// screen: helper-card
struct HelperCard: View {
    let child: ChildRef
    let fleet: Fleet
    let parent: SessionKey
    let open: ((SessionKey) -> Void)?
    @State private var promoting = false

    var body: some View {
        let key = fleet.child(child.sessionId, of: parent)
        let session = fleet.session(key)
        let progress = session?.progress ?? .idle
        let summary = fleet.head(key)?.summary
        // Promoted, it has no parent and is listed as a session of its own.
        let promoted = session != nil && session?.parent == nil
        VStack(alignment: .leading, spacing: Space.p8) {
            HStack(alignment: .firstTextBaseline, spacing: Space.p8) {
                Text(session?.title ?? child.task)
                    .font(Theme.title).foregroundStyle(Theme.text).lineLimit(2)
                Spacer(minLength: Space.p8)
                Text("Helper").font(Theme.meta).foregroundStyle(Theme.tertiary)
                Text(progress.label).font(Theme.meta).foregroundStyle(progress.color)
            }
            if let summary, !summary.isEmpty {
                Text(summary).font(Theme.body).foregroundStyle(Theme.secondary).lineLimit(3)
            }
            HStack(spacing: Space.p8) {
                if let open {
                    Button("Open") { open(key) }.buttonStyle(.secondary)
                } else {
                    NavigationLink("Open", value: NavRoute.session(key)).buttonStyle(.secondary)
                }
                if promoted {
                    Text("Promoted to a session of its own").font(Theme.meta).foregroundStyle(Theme.tertiary)
                } else {
                    Button("Promote") {
                        promoting = true
                        Task {
                            await fleet.send(.promoteSession(sessionId: key.sessionId), about: key)
                            promoting = false
                        }
                    }
                    .buttonStyle(.primary)
                    .disabled(promoting)
                    .help("Make it a session of its own, in the session list")
                }
            }
        }
        .padding(Space.p12)
        .surface()
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("helper-card")
    }
}

/// A hub's Personal agent, on its page: the person's agent's name, blank for the hub's
/// default; for owners, the hub's default name and the agent prompt every agent on it gets.
// screen: personal-agent-settings
struct PersonalAgentSection: View {
    let fleet: Fleet
    let owner: Bool
    @State private var name = ""
    @State private var defaultName = ""
    @State private var prompt = ""
    @State private var error: String?
    @State private var loaded = false

    var body: some View {
        let agent = fleet.personalAgent
        VStack(alignment: .leading, spacing: Space.p24) {
            SettingsList(title: "Personal agent", caption: "Your agent runs your work in herder.") {
                SettingRow(label: "Your agent's name", hint: "Blank goes back to the hub's default") {
                    TextField(agent?.defaultName ?? "Collie", text: $name)
                        .textFieldStyle(.plain)
                        .font(Theme.body)
                        .foregroundStyle(Theme.text)
                        .autocorrectionDisabled()
                        .onSubmit { save(.setPersonalAgentName(name: PersonalAgentText.name(name))) }
                        .padding(.horizontal, Space.p8)
                        .frame(maxWidth: 240, minHeight: ControlHeight.md)
                        .surface(radius: Radius.sm, fill: Theme.field, border: Theme.strokeStrong)
                        .accessibilityIdentifier("personal-agent-name")
                }
            }
            if owner {
                SettingsList(title: "Every agent on this hub", caption: "Only owners change these.") {
                    SettingRow(label: "Default name") {
                        TextField("Collie", text: $defaultName)
                            .textFieldStyle(.plain)
                            .font(Theme.body)
                            .foregroundStyle(Theme.text)
                            .autocorrectionDisabled()
                            .padding(.horizontal, Space.p8)
                            .frame(maxWidth: 240, minHeight: ControlHeight.md)
                            .surface(radius: Radius.sm, fill: Theme.field, border: Theme.strokeStrong)
                    }
                    RowDivider()
                    VStack(alignment: .leading, spacing: Space.p8) {
                        Text("Agent prompt").font(Theme.label).foregroundStyle(Theme.text)
                        TextEditor(text: $prompt)
                            .font(Theme.body)
                            .scrollContentBackground(.hidden)
                            .frame(minHeight: 120)
                            .padding(Space.p4)
                            .surface(radius: Radius.sm, fill: Theme.field, border: Theme.strokeStrong)
                            .accessibilityIdentifier("personal-agent-prompt")
                        HStack {
                            Spacer()
                            Button("Save") {
                                save(.setPersonalAgentDefaults(defaultName: defaultName, prompt: prompt))
                            }
                            .buttonStyle(.primary)
                        }
                    }
                    .padding(Theme.cellPadding)
                }
            }
            if let error {
                Text(error).font(Theme.meta).foregroundStyle(Theme.failure)
            }
        }
        .accessibilityIdentifier("personal-agent-settings")
        .task {
            try? await fleet.changePersonalAgent(.getPersonalAgent)
        }
        .onChange(of: agent, initial: true) { _, agent in
            guard let agent else { return }
            name = agent.named ? agent.name : ""
            defaultName = agent.defaultName
            prompt = agent.prompt
        }
    }

    private func save(_ command: CommandBody) {
        Task {
            do {
                try await fleet.changePersonalAgent(command)
                error = nil
            } catch {
                self.error = describe(error)
            }
        }
    }
}
