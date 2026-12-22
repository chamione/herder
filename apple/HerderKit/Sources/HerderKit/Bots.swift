import Foundation
import Herder
import Observation

/// A machine's chat bots, for its owners: its config's bots and how each one's connection
/// stands. Each change goes to the machine, then both are asked again.
@MainActor @Observable
final class MachineBots {
    typealias Send = @MainActor (CommandBody) async throws -> CommandResult

    let hostId: HostId
    let send: Send
    private(set) var bots: Load<[Bot]> = .asking
    private(set) var statuses: [BotId: BotStatus] = [:]
    /// Whether the machine's herder is too old to know bots.
    private(set) var outdated = false
    /// The hub the machine is linked to, whose people's messages its bots send to their personal
    /// agents; `nil` when it is linked to none, or has not said.
    private(set) var linkedHub: LinkedHub?

    init(hostId: HostId, send: @escaping Send) {
        self.hostId = hostId
        self.send = send
    }

    /// The bots of `hostId`, sent through `fleet`.
    convenience init(fleet: Fleet, hostId: HostId) {
        let client = fleet.client
        self.init(hostId: hostId) { try await client.send(hostId: hostId, command: $0) }
    }

    var list: [Bot] {
        if case .loaded(let bots) = bots { bots } else { [] }
    }

    func bot(_ botId: BotId) -> Bot? {
        list.first { $0.botId == botId }
    }

    /// Asks the machine for its bots, and how each one's connection stands.
    func reload() async {
        do {
            guard case .bots(let bots) = try await send(.listBots) else {
                throw HerderError.Local(detail: "the machine did not list its bots")
            }
            self.bots = .loaded(bots)
            outdated = false
        } catch {
            bots = .failed(describe(error))
            outdated = (error as? HerderError)?.needsNewerHerder == true
            return
        }
        await reloadStatus()
        if case .hubLink(_, let hub, _, _) = try? await send(.getHubLink) { linkedHub = hub } else { linkedHub = nil }
    }

    /// Asks only how each bot's connection stands.
    func reloadStatus() async {
        guard case .botStatus(let statuses) = try? await send(.getBotStatus) else { return }
        self.statuses = Dictionary(statuses.map { ($0.botId, $0) }, uniquingKeysWith: { $1 })
    }

    /// Adds `bot`, or replaces the one with its id.
    func put(_ bot: Bot) async throws {
        _ = try await send(.putBot(bot: bot))
        await reload()
    }

    /// Changes the bot `botId` as the machine has it now.
    func update(_ botId: BotId, _ change: (inout Bot) -> Void) async throws {
        guard var bot = bot(botId) else { throw HerderError.Local(detail: "the bot is gone") }
        change(&bot)
        try await put(bot)
    }

    func remove(_ botId: BotId) async throws {
        _ = try await send(.removeBot(botId: botId))
        await reload()
    }
}

/// What a bot knows, for its Instructions & memory sheet: its owners' instructions, kept on the
/// bot itself, and the facts it keeps in its memory, which the bot updates as it learns and
/// owners edit here. Only owners change either.
@MainActor @Observable
final class BotKnowledge {
    let botId: BotId
    let bots: MachineBots
    /// Whether this device may change them.
    let editable: Bool
    private(set) var facts: Load<[BotFact]> = .asking
    /// The instructions as they are being edited.
    var instructions = ""
    private(set) var error: String?

    init(bots: MachineBots, botId: BotId, editable: Bool) {
        self.bots = bots
        self.botId = botId
        self.editable = editable
        instructions = saved
    }

    /// The instructions the machine has.
    var saved: String { bots.bot(botId)?.instructions ?? "" }

    var changed: Bool { instructions != saved }

    /// What is wrong with the edited instructions, if anything.
    var instructionsProblem: String? {
        let limit = Int(maxBotInstructionsBytes())
        let bytes = instructions.utf8.count
        return bytes > limit ? "\(bytes - limit) bytes over the \(limit / 1024) KB limit." : nil
    }

    var list: [BotFact] {
        if case .loaded(let facts) = facts { facts } else { [] }
    }

    /// The instructions' first line, or "None", for the bot page's Instructions row.
    var instructionsSummary: String {
        saved.split(whereSeparator: \.isNewline).first.map(String.init) ?? "None"
    }

    /// "3 facts", for the bot page's Memory row; empty while it is asked.
    var memorySummary: String {
        switch facts {
        case .asking: ""
        case .failed: "Unavailable"
        case .loaded(let facts): facts.isEmpty ? "Nothing yet" : facts.count == 1 ? "1 fact" : "\(facts.count) facts"
        }
    }

    /// Asks the machine what the bot remembers, and starts the instructions afresh from its.
    func reload() async {
        instructions = saved
        do {
            facts = .loaded(try await memory(.getBotMemory(botId: botId)))
        } catch {
            facts = .failed(describe(error))
        }
    }

    /// Saves the edited instructions on the bot; empty ones are none.
    func saveInstructions() async {
        guard editable, instructionsProblem == nil else { return }
        let text = instructions.trimmingCharacters(in: .whitespacesAndNewlines)
        await run { try await bots.update(botId) { $0.instructions = text.isEmpty ? nil : text } }
        instructions = saved
    }

    /// Adds a fact, or changes `factId` in its place; whether the machine kept it.
    @discardableResult
    func setFact(_ factId: FactId?, _ text: String) async -> Bool {
        await run { facts = .loaded(try await memory(.setBotFact(botId: botId, factId: factId, text: text))) }
    }

    func delete(_ factId: FactId) async {
        await run { facts = .loaded(try await memory(.deleteBotFact(botId: botId, factId: factId))) }
    }

    func clear() async {
        await run { facts = .loaded(try await memory(.clearBotMemory(botId: botId))) }
    }

    private func memory(_ command: CommandBody) async throws -> [BotFact] {
        guard case .botMemory(_, let memory) = try await bots.send(command) else {
            throw HerderError.Local(detail: "the machine did not say what the bot remembers")
        }
        return memory.facts
    }

    private func run(_ change: () async throws -> Void) async -> Bool {
        guard editable else { return false }
        error = nil
        do {
            try await change()
            return true
        } catch {
            self.error = describe(error)
            return false
        }
    }

    /// What clearing a bot's memory loses for good.
    static let clearingLoss = "herder keeps no copy. The bot knows these facts again only if someone tells it."

    /// Where and when a fact was learned: "Learned from Ada in #general, 3 days ago".
    static func learned(_ fact: BotFact, now: Date = .now) -> String {
        let when = Timestamp.date(fact.learnedAt).map { RelativeTime.text($0, now: now) } ?? ""
        let place = switch fact.place {
        case .channel(let name): "in #\(name)"
        case .direct: "in a direct message"
        case nil, .unknown: ""
        }
        let what = fact.thread == nil && fact.by == nil
            ? "Added by an owner"
            : ["Learned", fact.by.map { "from \($0)" }, place.isEmpty ? nil : place].compactMap(\.self).joined(separator: " ")
        return when.isEmpty ? what : "\(what), \(when)"
    }
}

/// Every owned machine's bots, kept while the app runs so Integrations and Bots share
/// them.
@MainActor @Observable
final class FleetBots {
    private(set) var lists: [HostId: MachineBots] = [:]

    /// Keeps a list for each of `hostIds` and none other, making those it lacks with `make`.
    func keep(_ hostIds: [HostId], make: (HostId) -> MachineBots) {
        lists = Dictionary(uniqueKeysWithValues: hostIds.map { ($0, lists[$0] ?? make($0)) })
    }

    func reload() async {
        for list in lists.values { await list.reload() }
    }

    func reloadStatus() async {
        for list in lists.values { await list.reloadStatus() }
    }
}

/// The herder release that runs bots.
let botsRelease = "0.12.0"

/// A machine as the place to add a bot to, with why it can't be, when it can't.
struct BotTarget: Identifiable, Equatable {
    var id: HostId { hostId }
    let hostId: HostId
    let name: String
    var problem: String?

    /// Every daemon this device is paired with, those it can't add a bot to now with why.
    static func all(_ machines: [Machine]) -> [BotTarget] {
        machines.filter { $0.hosts.isEmpty && $0.hub == nil }.map { machine in
            BotTarget(hostId: machine.hostId, name: machine.name, problem:
                machine.role != .owner ? "Only its owners add bots."
                : machine.connection != .connected ? "Not connected."
                : nil)
        }
    }
}

extension Fleet {
    /// The machines whose bots this device can list: connected daemons it owns, not hubs.
    var botMachines: [Machine] {
        machines.filter { $0.role == .owner && $0.connection == .connected && $0.hosts.isEmpty }
    }

    /// The paired hub `hostId` keeps its machine-level secrets in, which this device owns.
    func secretsHub(of hostId: HostId) async throws -> HostId {
        switch try await backupLink(of: hostId) {
        case .hub:
            throw HerderError.Local(detail: "A hub runs no bots.")
        case .nowhere:
            throw HerderError.Local(detail: "The machine is linked to no hub, which keeps the bot’s tokens. Link it to one under Backup on its page.")
        case .linked(let link):
            guard link.secrets else {
                throw HerderError.Local(detail: "The machine fetches no secrets from its hub. Turn on Secrets under Backup on its page.")
            }
            guard let hub = pairedHub(link), hub.role == .owner else {
                throw HerderError.Local(detail: "Pair this device with the machine’s hub as its owner.")
            }
            return hub.hostId
        }
    }
}

extension BotKind {
    var label: String {
        switch self {
        case .slack: "Slack"
        case .telegram: "Telegram"
        case .unknown: "Chat"
        }
    }
}

extension BotState {
    var label: String {
        switch self {
        case .connecting: "Connecting"
        case .connected: "Connected"
        case .waitingForHub: "Waiting for the hub"
        case .tokenRejected: "Token rejected"
        case .unsupported: "Not supported here"
        case .unknown: "Unknown"
        }
    }

    /// The machine retries while it waits for the hub, so that is not the user's to act on.
    var urgency: Urgency {
        switch self {
        case .connected: .done
        case .connecting: .running
        case .waitingForHub, .unknown: .quiet
        case .tokenRejected, .unsupported: .failing
        }
    }

    /// What to do about it, in a few words, when anything; `fix` says why.
    var action: String? {
        switch self {
        case .waitingForHub: "Check the hub"
        case .tokenRejected: "Add the bot again with new tokens"
        case .unsupported: "Update herder on this machine"
        case .connecting, .connected, .unknown: nil
        }
    }

    /// What to do about it, when anything.
    var fix: String? {
        switch self {
        case .waitingForHub: "The machine cannot read the bot’s tokens from its hub. It retries; check the hub is up and its set is granted to the machine."
        case .tokenRejected: "The chat refused the bot’s tokens. Add the bot again with new ones."
        case .unsupported: "This machine’s herder cannot run bots of this kind yet."
        case .connecting, .connected, .unknown: nil
        }
    }
}

/// Adding a bot to a machine: its machine, kind and name, then its tokens. Saving puts the
/// tokens into the machine's hub as machine-level secrets, in a set of the bot's own granted
/// to the machine for its own use, then the bot on the machine. The tokens leave the form before
/// anything is sent, so they are never kept nor shown again.
@MainActor @Observable
final class BotSetup {
    typealias Send = @MainActor (HostId, CommandBody) async throws -> CommandResult

    private let send: Send
    /// The hub that keeps a machine's secrets.
    private let hubOf: @MainActor (HostId) async throws -> HostId
    var hostId: HostId?
    /// The machines it may go on, each with why it can't, once asked.
    private(set) var targets: [BotTarget] = []
    var kind = BotKind.slack
    var name = ""
    /// Slack's bot token (`xoxb-`), or Telegram's.
    var botToken = SecretInput()
    /// Slack's app-level token (`xapp-`).
    var appToken = SecretInput()
    private(set) var error: String?
    private(set) var sending = false

    static let botTokenName = "BOT_TOKEN"
    static let appTokenName = "APP_TOKEN"

    init(hostId: HostId?, send: @escaping Send, hubOf: @escaping @MainActor (HostId) async throws -> HostId) {
        self.hostId = hostId
        self.send = send
        self.hubOf = hubOf
    }

    convenience init(fleet: Fleet) {
        let client = fleet.client
        self.init(hostId: nil,
                  send: { try await client.send(hostId: $0, command: $1) },
                  hubOf: { try await fleet.secretsHub(of: $0) })
    }

    /// Asks each of `targets` that may run a bot whether its herder knows bots and its hub
    /// can keep the tokens, then picks the first that can when none is picked.
    func check(_ targets: [BotTarget]) async {
        var checked = targets
        for index in checked.indices where checked[index].problem == nil {
            let hostId = checked[index].hostId
            do {
                _ = try await send(hostId, .listBots)
                _ = try await hubOf(hostId)
            } catch {
                checked[index].problem = (error as? HerderError)?.needsNewerHerder == true
                    ? "Runs an older herder; bots need \(botsRelease)." : describe(error)
            }
        }
        self.targets = checked
        if !checked.contains(where: { $0.hostId == hostId && $0.problem == nil }) {
            hostId = checked.first { $0.problem == nil }?.hostId
        }
    }

    /// The name of the machine picked to run the bot.
    var machineName: String? { targets.first { $0.hostId == hostId }?.name }

    /// The bot's name: the one typed, else its machine's.
    var botName: String {
        let name = name.trimmingCharacters(in: .whitespaces)
        return name.isEmpty ? machineName ?? "" : name
    }

    /// What the primary button does: "Add trash-can bot".
    var actionTitle: String { botName.isEmpty ? "Add bot" : "Add \(botName) bot" }

    /// The bot's id, from its name: lowercase letters, digits and single hyphens.
    var botId: String { Self.slug(botName) }

    /// The hub set that keeps its tokens.
    var secretSet: String { "bot-\(botId)" }

    var problem: String? {
        guard let hostId else { return "Pick the machine that runs the bot." }
        if let problem = targets.first(where: { $0.hostId == hostId })?.problem { return problem }
        if botId.isEmpty { return "Name the bot, as the chat shows it, such as trash-can." }
        if kind == .slack {
            if !botToken.text.hasPrefix("xoxb-") { return "The bot token starts with xoxb-." }
            if !appToken.text.hasPrefix("xapp-") { return "The app-level token starts with xapp-." }
        } else if botToken.isEmpty {
            return "Enter the bot’s token."
        }
        return nil
    }

    /// Saves the tokens and the bot; whether the machine kept it. The tokens are cleared
    /// first either way.
    func save() async -> Bool {
        if let problem {
            error = problem
            return false
        }
        guard let hostId else { return false }
        let tokens = [(Self.botTokenName, botToken.text)] + (kind == .slack ? [(Self.appTokenName, appToken.text)] : [])
        botToken = SecretInput()
        appToken = SecretInput()
        error = nil
        sending = true
        defer { sending = false }
        let name = botName
        let set = secretSet
        do {
            let hub = try await hubOf(hostId)
            guard case .secrets(let sets, _) = try await send(hub, .listSecrets) else {
                throw HerderError.Local(detail: "the hub did not list its secrets")
            }
            if !sets.contains(where: { $0.name == set }) {
                _ = try await send(hub, .createSecretSet(set: set, assertion: nil))
            }
            for (secret, value) in tokens {
                _ = try await send(hub, .putSecret(
                    set: set, name: secret, description: "\(kind.label) \(secret == Self.botTokenName ? "bot" : "app-level") token of the bot \(name)",
                    value: value, assertion: nil))
            }
            _ = try await send(hub, .grantSecretSet(set: set, hostId: hostId, hostUse: true, assertion: nil))
            _ = try await send(hostId, .putBot(bot: Bot(
                botId: botId, kind: kind, name: name,
                token: "\(set)/\(Self.botTokenName)",
                appToken: kind == .slack ? "\(set)/\(Self.appTokenName)" : nil,
                allow: [], defaults: BotDefaults(projectId: nil, provider: nil, accountIds: [], model: nil, permissionMode: nil),
                channelBindings: [], instructions: nil)))
            return true
        } catch {
            self.error = describe(error)
            return false
        }
    }

    /// Where Slack creates an app from a manifest.
    nonisolated static let slackAppsURL = URL(string: "https://api.slack.com/apps?new_app=1")
    /// Telegram's bot that makes bots.
    nonisolated static let botFatherURL = URL(string: "https://t.me/BotFather")

    /// Lowercase letters and digits of `name`, with single hyphens for whatever is between them.
    nonisolated static func slug(_ name: String) -> String {
        let words = name.lowercased().split { !(("a"..."z").contains($0) || ("0"..."9").contains($0)) }
        return String(words.joined(separator: "-").prefix(48))
    }

    /// The Slack app manifest to create the bot's app from: its bot user, the scopes and events
    /// the daemon uses, interactivity for its buttons, and Socket Mode, so the machine needs no
    /// public address. Its agent view makes it one of Slack's agents: listed under Agents, with
    /// Slack's own working indicator, Stop, and steps for each turn, and prompts that ask for
    /// the bot's commands.
    nonisolated static func slackManifest(name: String) -> String {
        let name = name.trimmingCharacters(in: .whitespaces).isEmpty ? "herder" : name.trimmingCharacters(in: .whitespaces)
        return """
        display_information:
          name: \(name)
          description: Drives herder sessions from Slack
        features:
          app_home:
            messages_tab_enabled: true
            messages_tab_read_only_enabled: false
          bot_user:
            display_name: \(name)
            always_online: true
          agent_view:
            agent_description: Runs your herder coding agents. Ask for a change in a direct message or a thread, watch its steps, and approve its tools.
            suggested_prompts:
              - title: What's running?
                message: status
              - title: Recent sessions
                message: sessions
              - title: What can you do?
                message: help
        oauth_config:
          scopes:
            bot:
              - app_mentions:read
              - assistant:write
              - channels:history
              - chat:write
              - files:read
              - files:write
              - groups:history
              - im:history
              - im:write
              - mpim:history
              - users:read
        settings:
          event_subscriptions:
            bot_events:
              - agent_session_stopped
              - app_mention
              - message.im
          interactivity:
            is_enabled: true
          socket_mode_enabled: true
        """
    }
}

/// A person a bot answers, being added: their Slack member ID and name.
struct BotPersonDraft: Equatable {
    var memberId = ""
    var name = ""

    /// The person, with every switch but Notify on, and Owner too when they are the bot's first;
    /// `nil` until both are filled.
    func person(among people: [BotUser]) throws -> BotUser? {
        let id = memberId.trimmingCharacters(in: .whitespaces).uppercased()
        let name = name.trimmingCharacters(in: .whitespaces)
        guard !id.isEmpty, !name.isEmpty else { return nil }
        guard id.allSatisfy({ ("A"..."Z").contains($0) || ("0"..."9").contains($0) }) else {
            throw HerderError.Local(detail: "A member ID is letters and digits, such as U012AB3CD: Slack shows it in their profile, under ⋯ › Copy member ID.")
        }
        if people.contains(where: { $0.externalUserId == id }) {
            throw HerderError.Local(detail: "\(id) is on the list already.")
        }
        return BotUser(externalUserId: id, displayName: name, dm: true, channels: true, approve: true, notify: false,
                       owner: people.isEmpty)
    }
}

/// What a person may do with a bot, as a preset of `BotUser`'s five switches; a mix no preset
/// matches is `custom`, set one switch at a time.
enum BotRole: CaseIterable, Identifiable {
    /// Starts sessions in DMs and channels.
    case driver
    /// An approver who also manages the bot from chat: binds channels, changes its memory.
    case owner
    /// A driver who may also press Allow.
    case approver
    /// Only told when a session waits or fails.
    case watcher
    case custom

    var id: Self { self }

    /// The role `user`'s switches add up to.
    init(_ user: BotUser) {
        self = Self.presets.first { $0.matches(user) } ?? .custom
    }

    static let presets: [BotRole] = [.driver, .owner, .approver, .watcher]

    var label: String {
        switch self {
        case .driver: "Driver"
        case .owner: "Owner"
        case .approver: "Approver"
        case .watcher: "Watcher"
        case .custom: "Custom"
        }
    }

    /// The preset's switches: DM, channels, approve, notify, owner; `nil` for custom.
    private var switches: (dm: Bool, channels: Bool, approve: Bool, notify: Bool, owner: Bool)? {
        switch self {
        case .driver: (true, true, false, false, false)
        case .owner: (true, true, true, false, true)
        case .approver: (true, true, true, false, false)
        case .watcher: (false, false, false, true, false)
        case .custom: nil
        }
    }

    private func matches(_ user: BotUser) -> Bool {
        guard let switches else { return false }
        return switches == (user.dm, user.channels, user.approve, user.notify, user.owner)
    }

    /// `user` with the preset's switches; custom leaves them as they are.
    func applied(to user: BotUser) -> BotUser {
        guard let switches else { return user }
        var user = user
        user.dm = switches.dm
        user.channels = switches.channels
        user.approve = switches.approve
        user.notify = switches.notify
        user.owner = switches.owner
        return user
    }

    /// What each role means, behind the People header's ⓘ.
    static let legend = "Driver: starts sessions in DMs and channels. Approver: a driver who may also press Allow. Owner: an approver who also manages the bot from chat, binding channels and changing its memory. Watcher: only gets notified. Custom: any mix of a person's switches."

    /// What the People group's "No owner" warning says while `people` has someone but no owner;
    /// `nil` otherwise.
    static func hint(_ people: [BotUser]) -> String? {
        guard !people.isEmpty, !people.contains(where: \.owner) else { return nil }
        return "Anyone driving the bot can rebind its channels and change its memory. Make someone an owner."
    }
}

extension BotUser {
    /// What they may do, in a few words: "DMs, channels, approves", "DMs only".
    var abilities: String {
        let parts = [dm ? "DMs" : nil, channels ? "channels" : nil, approve ? "approves" : nil,
                     notify ? "notified" : nil, owner ? "manages" : nil].compactMap(\.self)
        switch parts.count {
        case 0: return "Nothing yet"
        case 1 where dm: return "DMs only"
        default:
            let line = parts.joined(separator: ", ")
            return line.prefix(1).uppercased() + line.dropFirst()
        }
    }
}
