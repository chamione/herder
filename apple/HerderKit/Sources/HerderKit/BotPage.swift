import Herder
import SwiftUI

/// A bot's page, for its machine's owners, in the settings pattern: a row per person with their
/// role, what it knows (its instructions and memory), what new threads run on, the channels with
/// a project of their own, then removing it. On a machine linked to a hub, where every message
/// goes to its sender's personal agent, it says so instead of new threads and channels, which
/// the bot then has none of. Each row opens its details in a sheet; each change applies as it
/// is made.
// screen: bot-page
struct BotPage: View {
    let fleet: Fleet
    let hostId: HostId
    let botId: BotId
    @State private var bots: MachineBots
    @State private var knowledge: BotKnowledge
    /// The machine's people, whom a bot's person can be linked to.
    @State private var users: People
    @State private var saves = Autosave()
    @State private var sheet: BotSheet?
    @State private var removal: DestructiveAction?
    @Environment(\.pages) private var pages

    init(fleet: Fleet, hostId: HostId, botId: BotId) {
        self.init(fleet: fleet, bots: MachineBots(fleet: fleet, hostId: hostId), botId: botId)
    }

    init(fleet: Fleet, bots: MachineBots, botId: BotId) {
        self.fleet = fleet
        self.hostId = bots.hostId
        self.botId = botId
        let owner = fleet.machines.first { $0.hostId == bots.hostId }?.role == .owner
        _bots = State(initialValue: bots)
        _knowledge = State(initialValue: BotKnowledge(bots: bots, botId: botId, editable: owner))
        _users = State(initialValue: People(fleet: fleet, hostId: bots.hostId))
    }

    var body: some View {
        let machine = fleet.machines.first { $0.hostId == hostId }
        let machineName = machine?.name ?? hostId
        let bot = bots.bot(botId)
        let status = bots.statuses[botId]
        DetailPage(title: bot?.name ?? botId, chip: status.map { StatusChip(text: $0.state.label, urgency: $0.state.urgency) },
                   status: bot.map { "\($0.kind.label) bot on \(machineName) · \(Self.people($0.allow.count))" } ?? "",
                   leading: { IntegrationLogo(integration: Integration.of(bot?.kind ?? .slack), size: 36) }) {
            IconButton(symbol: "arrow.clockwise", help: "Reload") { Task { await bots.reload() } }
        } content: {
            switch bots.bots {
            case .asking:
                ProgressView().controlSize(.small).frame(maxWidth: .infinity, minHeight: 120)
            case .failed(let why):
                Callout(tone: .danger, title: "Couldn’t load the bots on \(machineName)", message: why) {
                    Button("Try again") { Task { await bots.reload() } }.buttonStyle(.secondary)
                }
            case .loaded:
                if let bot {
                    // The header's chip says the state; the row says what to do, and why.
                    if let status, let action = status.state.action {
                        NeedsAttention {
                            AttentionRow(title: action, detail: status.state.fix ?? "", urgency: status.state.urgency) { EmptyView() }
                        }
                    }
                    // The page fits a screen, so it has no section index: one column, centred.
                    people(bot)
                    BotKnowledgeRows(knowledge: knowledge) { sheet = .knowledge }
                    if let hub = bots.linkedHub {
                        personalAgents(hub: fleet.pairedHub(hub)?.name ?? hub.address)
                    } else {
                        newThreads(bot)
                        channels(bot)
                    }
                    AboutSection {
                        KeyValueList {
                            KeyValueRow("Bot id", bot.botId, mono: true, copyable: true)
                            KeyValueRow("Machine", machineName)
                            KeyValueRow("Bot token", bot.token, mono: true)
                            if let app = bot.appToken { KeyValueRow("App token", app, mono: true) }
                            if let error = status?.lastError { KeyValueRow("Last error", error.message) }
                        }
                    }
                    DangerZone {
                        SettingRow(label: "Remove bot", hint: "The \(bot.kind.label) app stays installed") {
                            DangerButton(title: "Remove…") { removal = Self.removal(of: bot, machine: machineName, remove: remove) }
                        }
                    }
                } else {
                    EmptyState(symbol: "bubble.left.and.bubble.right", title: "Bot removed",
                               message: "\(machineName) no longer runs \(botId).")
                }
            }
        }
        .task {
            await bots.reload()
            await knowledge.reload()
            await users.reload()
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(5))
                await bots.reloadStatus()
            }
        }
        .sheet(item: $sheet) { sheet in
            if let bot {
                switch sheet {
                case .person(let id): personSheet(bot, id: id, machine: machineName)
                case .addPerson: AddPersonSheet(bot: bot) { user in change(user.externalUserId) { $0.allow.append(user) } }
                case .knowledge: BotKnowledgeSheet(knowledge: knowledge, name: bot.name, machine: machineName)
                case .newThreads: newThreadsSheet(bot, machine: machine)
                case .channel(let id): channelSheet(bot, id: id, machine: machine)
                case .addChannel: AddChannelSheet(bot: bot, projects: machine?.projects ?? [], projectName: fleet.projectName) { binding in
                    change(binding.channelId) { $0.channelBindings.append(binding) }
                }
                }
            }
        }
        .destructiveConfirmation($removal)
    }

    static func people(_ count: Int) -> String {
        count == 1 ? "1 person" : "\(count) people"
    }

    /// Removes the bot from its machine; nil once done, else why not.
    private func remove() async -> String? {
        do {
            try await bots.remove(botId)
            pages.close()
            return nil
        } catch {
            return describe(error)
        }
    }

    /// Removing `bot` from `machine`, stated in full: what goes with it from the machine's
    /// config. Its tokens stay in the hub and its sessions on the machine.
    /// What removing a bot loses for good.
    static let removalLoss = "herder deletes its settings. To bring it back, add the bot again and set up its people and channels anew."

    static func removal(of bot: Bot, machine: String, remove: @escaping @MainActor () async -> String?) -> DestructiveAction {
        let channels = bot.channelBindings.count
        let settings = [
            bot.allow.isEmpty ? nil : "its \(people(bot.allow.count))",
            channels == 0 ? nil : channels == 1 ? "1 channel" : "\(channels) channels",
            bot.instructions == nil ? nil : "its instructions",
            "its defaults for new threads",
        ].compactMap(\.self)
        return DestructiveAction(
            verb: "Remove", object: "\(bot.kind.label) bot", identity: bot.name, scope: .machine(machine),
            consequences: [
                "It stops answering in \(bot.kind.label) now.",
                "Its settings: \(ListFormatter.localizedString(byJoining: settings)).",
            ],
            recovery: nil, irreversible: removalLoss, perform: remove)
    }

    /// Applies `change` to the bot, showing how it went beside `row`.
    private func change(_ row: String, _ change: @escaping (inout Bot) -> Void) {
        Task { await saves.save(row) { try await bots.update(botId, change) } }
    }

    // MARK: People

    private func people(_ bot: Bot) -> some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader(title: "People", count: bot.allow.count) {
                Button("Add…") { sheet = .addPerson }
                    .buttonStyle(.secondary)
                    .accessibilityLabel("Add person")
                    .accessibilityIdentifier("bot-add-person")
            }
            if let hint = BotRole.hint(bot.allow) {
                Callout(.warning, title: "No owner", message: hint).accessibilityIdentifier("bot-no-owner")
            }
            SettingsGroup {
                if bot.allow.isEmpty {
                    EmptyRow(text: "No one yet. The bot answers only the people listed here.")
                }
                ForEach(Array(bot.allow.enumerated()), id: \.element.externalUserId) { index, user in
                    if index > 0 { RowDivider() }
                    personRow(user)
                }
            }
        }
    }

    private func personRow(_ user: BotUser) -> some View {
        let id = user.externalUserId
        let role = BotRole(user)
        return SummaryRow(title: user.displayName, summary: role == .custom ? user.abilities : "", saved: saves[id],
                          open: { sheet = .person(id) }) {
            // A linked herder user looks as they do on Hub: their colour comes from their id.
            Avatar(name: user.displayName, id: user.userId ?? id)
        } accessory: {
            ValueMenu(title: "Role of \(user.displayName)", selection: Binding(get: { role }, set: { next in
                guard next != .custom else {
                    sheet = .person(id)
                    return
                }
                change(id) { bot in
                    if let index = bot.allow.firstIndex(where: { $0.externalUserId == id }) {
                        bot.allow[index] = next.applied(to: bot.allow[index])
                    }
                }
            }), label: role.label) {
                ForEach(BotRole.presets) { Text($0.label).tag($0) }
                Text("Custom…").tag(BotRole.custom)
            }
            .controlSize(.small)
            .help(BotRole.legend)
        }
        .accessibilityIdentifier("bot-person-\(id)")
    }

    @ViewBuilder private func personSheet(_ bot: Bot, id: String, machine: String) -> some View {
        if let user = bot.allow.first(where: { $0.externalUserId == id }) {
            let paired: [PersonInfo] = if case .loaded(let loaded) = users.people { loaded } else { [] }
            BotPersonSheet(bot: bot.name, machine: machine, user: user, users: paired, saved: saves[id]) { next in
                change(id) { bot in
                    if let index = bot.allow.firstIndex(where: { $0.externalUserId == id }) { bot.allow[index] = next }
                }
            } remove: {
                sheet = nil
                change(id) { $0.allow.removeAll { $0.externalUserId == id } }
            }
        }
    }

    // MARK: Personal agents

    /// What the bot does with a hub: each sender talks to their own personal agent, in the chat.
    private func personalAgents(hub: String) -> some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader("Messages")
            Callout(.info, title: Self.personalAgentsTitle, message: Self.personalAgents(hub: hub))
                .accessibilityIdentifier("bot-personal-agents")
        }
    }

    static let personalAgentsTitle = "Each person talks to their own personal agent"

    /// How a bot on a machine linked to `hub` works.
    static func personalAgents(hub: String) -> String {
        "Linked to \(hub). A direct message or a mention goes to the sender’s personal agent, which answers in the "
            + "thread. Reply there to answer its questions; Stop stops it. Link each person above to their herder user: "
            + "anyone not linked reaches no agent."
    }

    // MARK: New threads

    private func newThreads(_ bot: Bot) -> some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader("New threads")
            SettingsGroup {
                SummaryRow(title: "Defaults", summary: Self.newThreads(bot.defaults, projectName: fleet.projectName),
                           saved: Self.defaultsRows.lazy.compactMap { saves[$0] }.first, open: { sheet = .newThreads })
                    .accessibilityIdentifier("bot-new-threads")
            }
        }
    }

    static let defaultsRows = ["Project", "Provider", "Accounts", "Model", "Permissions"]

    /// "api · Claude Opus 5.5 · Full access": what a new thread runs on, each part left out when
    /// new sessions pick it.
    static func newThreads(_ defaults: BotDefaults, projectName: (ProjectId) -> String) -> String {
        let model = defaults.model.map { id in
            defaults.provider.flatMap { ModelCatalog.models($0).first { $0.id == id }?.name } ?? id
        } ?? defaults.provider.map(ModelCatalog.providerName)
        let parts = [defaults.projectId.map(projectName) ?? "A chat", model, defaults.permissionMode?.label].compactMap(\.self)
        return parts.joined(separator: " · ")
    }

    func newThreadsSheet(_ bot: Bot, machine: Machine?) -> some View {
        let accounts = machine?.accounts ?? []
        let providers = Array(Set(accounts.map(\.provider))).sorted()
        let provider = bot.defaults.provider
        let ofProvider = accounts.filter { $0.provider == provider }
        return DetailSheet(title: "New threads") {
            SettingsGroup {
                SettingRow(label: "Project", hint: "When the channel has none of its own", saved: saves["Project"]) {
                    ValueMenu(title: "Project", selection: Binding(get: { bot.defaults.projectId }, set: { project in
                        change("Project") { $0.defaults.projectId = project }
                    }), label: bot.defaults.projectId.map { fleet.projectName($0) } ?? "None, a chat") {
                        Text("None, a chat").tag(ProjectId?.none)
                        ForEach(machine?.projects ?? [], id: \.projectId) { Text($0.name).tag(Optional($0.projectId)) }
                    }
                }
                RowDivider()
                SettingRow(label: "Provider", saved: saves["Provider"]) {
                    ValueMenu(title: "Provider", selection: Binding(get: { provider }, set: { next in
                        change("Provider") {
                            $0.defaults.provider = next
                            $0.defaults.accountIds = []
                            $0.defaults.model = nil
                        }
                    }), label: provider.map(ModelCatalog.providerName) ?? "Default") {
                        Text("Default").tag(Provider?.none)
                        ForEach(providers, id: \.self) { Text(ModelCatalog.providerName($0)).tag(Optional($0)) }
                    }
                }
                RowDivider()
                SettingRow(label: "Accounts", hint: provider == nil ? "Pick a provider first" : "Sessions start on and rotate across these",
                           saved: saves["Accounts"]) {
                    Menu {
                        ForEach(ofProvider, id: \.accountId) { account in
                            Toggle(account.email ?? account.label, isOn: Binding(
                                get: { bot.defaults.accountIds.contains(account.accountId) },
                                set: { on in
                                    change("Accounts") { bot in
                                        bot.defaults.accountIds.removeAll { $0 == account.accountId }
                                        if on { bot.defaults.accountIds.append(account.accountId) }
                                    }
                                }))
                        }
                    } label: {
                        HStack(spacing: Space.p6) {
                            Text(Self.accounts(bot.defaults.accountIds, of: ofProvider))
                            Image(systemName: "chevron.up.chevron.down").imageScale(.small).foregroundStyle(Theme.tertiary)
                        }
                    }
                    .menuStyle(.button)
                    .buttonStyle(.secondary)
                    .menuIndicator(.hidden)
                    .fixedSize()
                    .disabled(provider == nil)
                }
                RowDivider()
                SettingRow(label: "Model", saved: saves["Model"]) {
                    ValueMenu(title: "Model", selection: Binding(get: { bot.defaults.model }, set: { model in
                        change("Model") { $0.defaults.model = model }
                    }), label: bot.defaults.model.flatMap { id in
                        provider.flatMap { ModelCatalog.models($0).first { $0.id == id }?.name } ?? id
                    } ?? "Provider’s default") {
                        Text("Provider’s default").tag(String?.none)
                        ForEach(provider.map(ModelCatalog.models) ?? [], id: \.id) { Text($0.name).tag(Optional($0.id)) }
                    }
                    .disabled(provider == nil)
                }
                RowDivider()
                SettingRow(label: "Permissions", hint: "What agents may do without asking", saved: saves["Permissions"]) {
                    ValueMenu(title: "Permissions", selection: Binding(get: { bot.defaults.permissionMode }, set: { mode in
                        change("Permissions") { $0.defaults.permissionMode = mode }
                    }), label: bot.defaults.permissionMode?.label ?? "Default") {
                        Text("Default").tag(PermissionMode?.none)
                        ForEach([PermissionMode.readOnly, .ask, .autoEdit, .fullAccess], id: \.self) {
                            Text($0.label).tag(Optional($0))
                        }
                    }
                }
            }
        }
    }

    /// "Any" with none picked, else the picked ones' labels.
    static func accounts(_ ids: [AccountId], of accounts: [Account]) -> String {
        if ids.isEmpty { return "Any" }
        return ids.map { id in accounts.first { $0.accountId == id }?.label ?? id }.joined(separator: ", ")
    }

    // MARK: Channels

    private func channels(_ bot: Bot) -> some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader(title: "Channels", count: bot.channelBindings.count) {
                Button("Add…") { sheet = .addChannel }
                    .buttonStyle(.secondary)
                    .accessibilityLabel("Add channel")
                    .accessibilityIdentifier("bot-add-channel")
            }
            SettingsGroup {
                if bot.channelBindings.isEmpty {
                    EmptyRow(text: "Every channel uses the default project")
                }
                ForEach(Array(bot.channelBindings.enumerated()), id: \.element.channelId) { index, binding in
                    if index > 0 { RowDivider() }
                    SummaryRow(title: binding.channelId, value: fleet.projectName(binding.projectId), saved: saves[binding.channelId],
                               open: { sheet = .channel(binding.channelId) })
                }
            }
        }
    }

    @ViewBuilder private func channelSheet(_ bot: Bot, id: String, machine: Machine?) -> some View {
        if let binding = bot.channelBindings.first(where: { $0.channelId == id }) {
            ChannelSheet(bot: bot, binding: binding, machine: machine?.name ?? hostId, projects: machine?.projects ?? [],
                         projectName: fleet.projectName, saved: saves[id]) { project in
                change(id) { bot in
                    if let index = bot.channelBindings.firstIndex(where: { $0.channelId == id }) {
                        bot.channelBindings[index].projectId = project
                    }
                }
            } remove: {
                sheet = nil
                change(id) { $0.channelBindings.removeAll { $0.channelId == id } }
            }
        }
    }
}

/// The sheet a bot's page has open: a person's, adding one, its instructions and memory, new
/// threads', a channel's, or giving a channel a project.
enum BotSheet: Identifiable, Hashable {
    case person(String)
    case addPerson
    case knowledge
    case newThreads
    case channel(String)
    case addChannel

    var id: Self { self }
}

/// A person's details: their member ID, the five switches their role stands for, each with
/// what it lets them do, and the herder user they are; removing them, which asks first, bottom
/// left.
// screen: bot-person
struct BotPersonSheet: View {
    /// The bot's name.
    let bot: String
    /// Its machine's name.
    let machine: String
    let user: BotUser
    /// The machine's people, whom they can be linked to.
    var users: [PersonInfo] = []
    var saved: SaveState?
    let set: (BotUser) -> Void
    let remove: () -> Void
    @State private var removal: DestructiveAction?

    var body: some View {
        let name = user.displayName
        DetailSheet(title: name, id: user.externalUserId, destructive: "Remove…", onDestructive: { removal = removing }) {
            SettingsGroup {
                SwitchRow(title: "Message the bot directly", detail: "\(name)’s DMs to \(bot) start sessions",
                          isOn: binding(\.dm))
                RowDivider()
                SwitchRow(title: "Mention it in channels", detail: "@\(bot) in a channel starts a thread",
                          isOn: binding(\.channels))
                RowDivider()
                SwitchRow(title: "Approve requests", detail: "May press Allow when an agent asks",
                          isOn: binding(\.approve))
                RowDivider()
                SwitchRow(title: "Get notified", detail: "A DM when a session waits for them or fails",
                          isOn: binding(\.notify))
                RowDivider()
                SwitchRow(title: "Manage the bot", detail: "May bind channels to projects and change \(bot)’s memory from chat",
                          isOn: binding(\.owner))
            }
            SettingsGroup {
                SettingRow(label: "herder user", hint: "Agents act for them with this user’s role") {
                    ValueMenu(title: "herder user", selection: Binding(get: { user.userId }, set: { userId in
                        var next = user
                        next.userId = userId
                        set(next)
                    }), label: linked) {
                        Text("None").tag(UserId?.none)
                        ForEach(users, id: \.personId) { Text($0.name).tag(Optional($0.personId)) }
                    }
                }
                .accessibilityIdentifier("bot-person-user")
            }
            HStack(spacing: Space.p6) {
                Text("Role: \(BotRole(user).label)").foregroundStyle(Theme.secondary)
                SaveMark(state: saved)
                if case .failed(let why) = saved { Text(why).foregroundStyle(Theme.failure) }
            }
            .font(Theme.meta)
        }
        .destructiveConfirmation($removal)
    }

    /// Taking them off the bot, stated in full.
    private var removing: DestructiveAction {
        let remove = remove
        return DestructiveAction(
            verb: "Remove", object: "person", identity: user.displayName, detail: user.externalUserId,
            scope: .bot(bot, machine: machine),
            consequences: ["\(user.displayName) can no longer start sessions or approve requests through \(bot)."],
            recovery: "Add them again with member ID \(user.externalUserId).") {
            remove()
            return nil
        }
    }

    /// The user they are linked to, by name; their id when the machine no longer has them.
    private var linked: String {
        guard let userId = user.userId else { return "None" }
        return users.first { $0.personId == userId }?.name ?? userId
    }

    private func binding(_ key: WritableKeyPath<BotUser, Bool>) -> Binding<Bool> {
        Binding(get: { user[keyPath: key] }, set: { on in
            var next = user
            next[keyPath: key] = on
            set(next)
        })
    }
}

/// A channel with a project of its own: the project, and taking it back to the default, which
/// asks first.
private struct ChannelSheet: View {
    let bot: Bot
    let binding: ChannelBinding
    /// The bot's machine's name.
    let machine: String
    let projects: [Project]
    let projectName: (ProjectId) -> String
    let saved: SaveState?
    let pick: (ProjectId) -> Void
    let remove: () -> Void
    @State private var removal: DestructiveAction?

    var body: some View {
        DetailSheet(title: "Channel", id: binding.channelId, destructive: "Remove…", onDestructive: { removal = removing }) {
            SettingsGroup {
                SettingRow(label: "Project", hint: "New threads here work on it", saved: saved) {
                    ValueMenu(title: "Project", selection: Binding(get: { binding.projectId }, set: pick),
                              label: projectName(binding.projectId)) {
                        ForEach(projects, id: \.projectId) { Text($0.name).tag($0.projectId) }
                    }
                }
            }
        }
        .destructiveConfirmation($removal)
    }

    private var removing: DestructiveAction {
        let remove = remove
        let fallback = bot.defaults.projectId.map(projectName) ?? "a chat"
        return DestructiveAction(
            verb: "Remove", object: "channel", identity: binding.channelId, scope: .bot(bot.name, machine: machine),
            consequences: ["Its own project: new threads in it start on the default, \(fallback), instead of \(projectName(binding.projectId))."],
            recovery: "Add the channel again under Channels.") {
            remove()
            return nil
        }
    }
}

/// Adds a person to a bot: their member ID, which the chat does not list for the bot, and name.
/// They start as an approver.
private struct AddPersonSheet: View {
    let bot: Bot
    let add: (BotUser) -> Void
    @State private var person = BotPersonDraft()
    @State private var error = ""
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        DetailSheet(title: "Add person", primary: "Add", onPrimary: save,
                    primaryDisabled: person.memberId.trimmingCharacters(in: .whitespaces).isEmpty
                        || person.name.trimmingCharacters(in: .whitespaces).isEmpty) {
            FormField(label: "Member ID", help: "In Slack, open their profile, then ⋯ › Copy member ID.", error: error) {
                TextInput(placeholder: "U012AB3CD", text: $person.memberId, mono: true)
                    .accessibilityIdentifier("bot-person-id")
            }
            FormField(label: "Name", help: "How herder names their actions: “via \(bot.name), Sam”.") {
                TextInput(placeholder: "Sam", text: $person.name)
                    .accessibilityIdentifier("bot-person-name")
            }
        }
    }

    private func save() {
        do {
            guard let user = try person.person(among: bot.allow) else { return }
            add(user)
            dismiss()
        } catch {
            self.error = describe(error)
        }
    }
}

/// Gives a channel a project of its own: its ID and the project.
private struct AddChannelSheet: View {
    let bot: Bot
    let projects: [Project]
    let projectName: (ProjectId) -> String
    let bind: (ChannelBinding) -> Void
    @State private var channel = ""
    @State private var project: ProjectId?
    @State private var error = ""
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        DetailSheet(title: "Add channel", primary: "Add", onPrimary: save,
                    primaryDisabled: channel.trimmingCharacters(in: .whitespaces).isEmpty || project == nil) {
            FormField(label: "Channel ID", help: "Slack shows it at the bottom of the channel’s details.", error: error) {
                TextInput(placeholder: "C012AB3CD", text: $channel, mono: true)
                    .accessibilityIdentifier("bot-channel-id")
            }
            FormField(label: "Project", help: "New threads in the channel work on it. “@\(bot.name) use ‹project›” in the channel does the same.") {
                ValueMenu(title: "Project", selection: $project, label: project.map(projectName) ?? "Pick a project") {
                    ForEach(projects, id: \.projectId) { Text($0.name).tag(Optional($0.projectId)) }
                }
            }
        }
    }

    private func save() {
        let id = channel.trimmingCharacters(in: .whitespaces).uppercased()
        guard let project else { return }
        if bot.channelBindings.contains(where: { $0.channelId == id }) {
            error = "\(id) has a project already; change it in its row."
            return
        }
        bind(ChannelBinding(channelId: id, projectId: project))
        dismiss()
    }
}
