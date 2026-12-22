import Foundation
import Herder
@testable import HerderKit
import Testing

@MainActor
struct BotsTests {
    static let defaults = BotDefaults(projectId: nil, provider: nil, accountIds: [], model: nil, permissionMode: nil)

    static func bot(_ id: String, allow: [BotUser] = []) -> Bot {
        Bot(botId: id, kind: .slack, name: id, token: "bot-\(id)/BOT_TOKEN", appToken: "bot-\(id)/APP_TOKEN",
            allow: allow, defaults: defaults, channelBindings: [], instructions: nil)
    }

    /// A machine that keeps the bots it is put, and says how each stands.
    @MainActor final class Machine {
        var bots: [Bot] = [BotsTests.bot("trash-can")]
        var states: [BotId: BotState] = ["trash-can": .waitingForHub]
        var sent: [CommandBody] = []

        func model() -> MachineBots {
            MachineBots(hostId: "devbox") { [self] command in
                sent.append(command)
                switch command {
                case .listBots: return .bots(bots: bots)
                case .getHubLink: return .hubLink(isHub: false, hub: nil, volume: nil, localHub: false)
                case .getBotStatus:
                    return .botStatus(bots: bots.map { BotStatus(botId: $0.botId, state: states[$0.botId] ?? .connecting, lastError: nil) })
                case .putBot(let bot):
                    bots.removeAll { $0.botId == bot.botId }
                    bots.append(bot)
                    return .applied
                case .removeBot(let botId):
                    bots.removeAll { $0.botId == botId }
                    return .applied
                default:
                    throw HerderError.Local(detail: "unexpected \(command)")
                }
            }
        }
    }

    @Test func listsTheMachinesBotsWithHowEachStands() async {
        let machine = Machine()
        let bots = machine.model()
        await bots.reload()
        #expect(bots.list.map(\.botId) == ["trash-can"])
        #expect(bots.statuses["trash-can"]?.state == .waitingForHub)

        machine.states["trash-can"] = .connected
        await bots.reloadStatus()
        #expect(bots.statuses["trash-can"]?.state == .connected)
    }

    @Test func aChangePutsTheWholeBotAndListsAgain() async throws {
        let machine = Machine()
        let bots = machine.model()
        await bots.reload()
        let before = machine.sent.count
        let person = BotUser(externalUserId: "U012AB3CD", displayName: "Sam", dm: true, channels: false, approve: true, notify: false)
        try await bots.update("trash-can") {
            $0.allow.append(person)
            $0.defaults.projectId = "github.com/acme/api"
        }
        #expect(machine.bots[0].allow == [person])
        #expect(bots.bot("trash-can")?.defaults.projectId == "github.com/acme/api")
        // The bot is put first, then listed again: listing first would show it unchanged.
        #expect(Array(machine.sent[before...].prefix(2)) == [.putBot(bot: machine.bots[0]), .listBots])

        try await bots.remove("trash-can")
        #expect(machine.bots.isEmpty)
        #expect(bots.list.isEmpty)
    }

    @Test func aRefusedListSaysWhy() async {
        let bots = MachineBots(hostId: "devbox") { _ in
            throw HerderError.Rejected(info: ErrorInfo(code: .unsupported, message: "a hub runs no bots"))
        }
        await bots.reload()
        guard case .failed(let why) = bots.bots else { Issue.record("not failed"); return }
        #expect(why.contains("a hub runs no bots"))
    }

    /// What a daemon older than a command answers it with.
    static let unknownCommand = HerderError.Rejected(info: ErrorInfo(
        code: .badRequest, message: "invalid message: unknown variant `list_bots`, expected one of `hello`, `list_sessions`"))

    @Test func aCommandTheMachineDoesNotKnowAsksForANewerHerder() {
        #expect(describe(Self.unknownCommand) == "The herder on that machine is too old for this. Update it, then try again.")
        let other = HerderError.Rejected(info: ErrorInfo(code: .badRequest, message: "invalid message: missing field `name`"))
        #expect(!other.needsNewerHerder)
        #expect(describe(other) == "invalid message: missing field `name`")
    }

    @Test func aMachineTooOldForBotsSaysSoInOneLine() async throws {
        let bots = MachineBots(hostId: "draugelis") { _ in throw Self.unknownCommand }
        await bots.reload()
        #expect(bots.outdated)
        let note = try #require(BotsNote.line(machine: "draugelis", bots: bots))
        #expect(note.outdated)
        #expect(note.text == "draugelis runs an older herder; bots need 0.12.0.")
    }

    @Test func everyBotTheSidebarListsIsManagedOrSaysWhyItIsNot() async {
        func group(_ hostId: HostId, _ botId: BotId) -> BotGroup {
            BotGroup(hostId: hostId, botId: botId, kind: .slack, live: [], archived: [])
        }
        let devbox = Machine().model()
        await devbox.reload()
        let machines = [
            machine("devbox", name: "devbox", sessions: []),
            machine("off", name: "trash-can-01", sessions: [], connection: .disconnected(error: "offline")),
            machine("shared", name: "shared", sessions: [], role: .member),
            machine("asking", name: "asking", sessions: []),
            // A hub that keeps the sessions of a machine this device has no pairing with.
            machine("hub", name: "draugelis", sessions: [],
                    hosts: [FleetHost(hostId: "behind", hostName: "draugelis", online: false, lastSeen: "")]),
        ]
        let unmanaged = UnmanagedBot.all(
            [group("devbox", "trash-can"), group("devbox", "gone"), group("off", "a"), group("shared", "b"),
             group("asking", "c"), group("behind", "draugelis")],
            machines: machines, bots: ["devbox": devbox])
        // devbox's trash-can is managed; asking's list has not come back yet.
        #expect(unmanaged.map(\.id) == ["devbox/gone", "off/a", "shared/b", "behind/draugelis"])
        #expect(unmanaged.map(\.reason) == [
            "devbox no longer has this bot.",
            "trash-can-01 is offline.",
            "Only shared’s owners manage its bots.",
            "This device reaches draugelis only through a hub; add draugelis to manage its bots.",
        ])
        #expect(unmanaged.last?.machine == "draugelis")
        #expect(unmanaged.last?.name == "draugelis")
    }

    @Test func addBotOffersOnlyMachinesThatCanRunABotAndSaysWhyNot() async {
        let targets = BotTarget.all([
            machine("member", name: "member", sessions: [], role: .member),
            machine("off", name: "off", sessions: [], connection: .disconnected(error: "offline")),
            machine("old", name: "draugelis", sessions: []),
            machine("nohub", name: "laptop", sessions: []),
            machine("devbox", name: "devbox", sessions: []),
        ])
        let setup = BotSetup(hostId: nil, send: { host, _ in
            if host == "old" { throw Self.unknownCommand }
            return .bots(bots: [])
        }, hubOf: { host in
            if host == "nohub" { throw HerderError.Local(detail: "The machine is linked to no hub.") }
            return "hub"
        })
        await setup.check(targets)
        #expect(setup.targets.map(\.problem) == [
            "Only its owners add bots.", "Not connected.", "Runs an older herder; bots need 0.12.0.",
            "The machine is linked to no hub.", nil,
        ])
        #expect(setup.hostId == "devbox")
        setup.hostId = "old"
        #expect(setup.problem == "Runs an older herder; bots need 0.12.0.")
    }

    @Test func removingABotSaysItsSettingsAreLostForGood() {
        var bot = Self.bot("bot-01", allow: [
            BotUser(externalUserId: "U04SAM0001", displayName: "Sam", dm: true, channels: true, approve: true, notify: false),
        ])
        bot.name = "trash-can"
        bot.channelBindings = [ChannelBinding(channelId: "C04WEB0001", projectId: "web")]
        let removal = BotPage.removal(of: bot, machine: "studio") { nil }
        #expect(removal.title == "Remove this Slack bot?")
        #expect(removal.needsTyping)
        #expect(removal.irreversibleMessage == BotPage.removalLoss)
        // Its id is internal: the dialog names it by name alone.
        #expect(removal.detail == "")
        #expect(removal.consequences[1] == "Its settings: its 1 person, 1 channel, and its defaults for new threads.")
    }

    @Test func thePrimaryButtonNamesTheBot() {
        let setup = Sent().setup()
        #expect(setup.actionTitle == "Add bot")
        setup.name = " trash-can "
        #expect(setup.actionTitle == "Add trash-can bot")
    }

    @Test func withNoNameTypedTheBotIsNamedAfterItsMachine() async {
        let sent = Sent()
        let setup = sent.setup()
        await setup.check(BotTarget.all([
            machine("devbox", name: "devbox", sessions: []), machine("old", name: "draugelis", sessions: []),
        ]))
        #expect(setup.machineName == "devbox")
        #expect(setup.actionTitle == "Add devbox bot")
        setup.hostId = "old"
        #expect(setup.botName == "draugelis")
        #expect(setup.actionTitle == "Add draugelis bot")
        #expect(setup.secretSet == "bot-draugelis")
        setup.botToken.text = "xoxb-1"
        setup.appToken.text = "xapp-2"
        #expect(await setup.save())
        guard case .putSecret(_, _, let description, _, _) = sent.commands.first(where: {
            if case .putSecret = $0.1 { true } else { false }
        })?.1 else { Issue.record("no bot token"); return }
        #expect(description == "Slack bot token of the bot draugelis")
        guard case .putBot(let bot) = sent.commands.last?.1 else { Issue.record("no bot"); return }
        #expect([bot.botId, bot.name] == ["draugelis", "draugelis"])
        setup.name = " trash-can "
        #expect(setup.botName == "trash-can")
    }

    /// Records what Add Bot sends to the hub and the machine.
    @MainActor final class Sent {
        var commands: [(HostId, CommandBody)] = []
        var sets: [SecretSet] = []

        func setup() -> BotSetup {
            BotSetup(hostId: "devbox", send: { [self] host, command in
                commands.append((host, command))
                if case .listSecrets = command { return .secrets(sets: sets, secrets: []) }
                return .applied
            }, hubOf: { _ in "hub" })
        }
    }

    @Test func addingABotKeepsItsTokensInTheHubAndPutsTheBotOnItsMachine() async {
        let sent = Sent()
        let setup = sent.setup()
        setup.name = "Trash Can"
        setup.botToken.text = "xoxb-1"
        setup.appToken.text = "xapp-2"
        #expect(await setup.save())
        #expect(setup.botToken.isEmpty && setup.appToken.isEmpty)
        let commands = sent.commands
        #expect(commands.map(\.0) == ["hub", "hub", "hub", "hub", "hub", "devbox"])
        #expect(commands[1].1 == .createSecretSet(set: "bot-trash-can", assertion: nil))
        guard case .putSecret(let set, let name, _, let value, _) = commands[2].1 else { Issue.record("no bot token"); return }
        #expect([set, name, value] == ["bot-trash-can", "BOT_TOKEN", "xoxb-1"])
        guard case .putSecret(_, let app, _, let appValue, _) = commands[3].1 else { Issue.record("no app token"); return }
        #expect([app, appValue] == ["APP_TOKEN", "xapp-2"])
        #expect(commands[4].1 == .grantSecretSet(set: "bot-trash-can", hostId: "devbox", hostUse: true, assertion: nil))
        #expect(commands[5].1 == .putBot(bot: Bot(
            botId: "trash-can", kind: .slack, name: "Trash Can", token: "bot-trash-can/BOT_TOKEN",
            appToken: "bot-trash-can/APP_TOKEN", allow: [], defaults: Self.defaults, channelBindings: [], instructions: nil)))
    }

    @Test func addingABotAgainReusesItsSet() async {
        let sent = Sent()
        sent.sets = [SecretSet(name: "bot-trash-can", hosts: [], hostUse: ["devbox"])]
        let setup = sent.setup()
        setup.name = "trash-can"
        setup.botToken.text = "xoxb-1"
        setup.appToken.text = "xapp-2"
        #expect(await setup.save())
        #expect(!sent.commands.contains { $0.1 == .createSecretSet(set: "bot-trash-can", assertion: nil) })
    }

    @Test func aSlackBotNeedsBothTokensAndSendsNothingWithout() async {
        let sent = Sent()
        let setup = sent.setup()
        setup.name = "trash-can"
        setup.botToken.text = "xapp-wrong"
        #expect(!(await setup.save()))
        #expect(setup.error == "The bot token starts with xoxb-.")
        setup.botToken.text = "xoxb-1"
        #expect(setup.problem == "The app-level token starts with xapp-.")
        setup.kind = .telegram
        #expect(setup.problem == nil)
        #expect(sent.commands.isEmpty)
    }

    @Test func aHubThatCannotBeReachedKeepsTheBotOffTheMachine() async {
        let setup = BotSetup(hostId: "devbox", send: { _, _ in .applied }, hubOf: { _ in
            throw HerderError.Local(detail: "The machine is linked to no hub")
        })
        setup.name = "trash-can"
        setup.botToken.text = "xoxb-1"
        setup.appToken.text = "xapp-2"
        #expect(!(await setup.save()))
        #expect(setup.error?.contains("linked to no hub") == true)
        #expect(setup.botToken.isEmpty)
    }

    @Test func theBotsIdAndSetComeFromItsName() {
        #expect(BotSetup.slug("Trash Can!") == "trash-can")
        #expect(BotSetup.slug("  trip1 -- team ") == "trip1-team")
        #expect(HubSecrets.setNameProblem("bot-" + BotSetup.slug("Trip1 Team")) == nil)
    }

    @Test func theManifestRunsOverSocketModeWithTheScopesTheDaemonUses() {
        let manifest = BotSetup.slackManifest(name: "trash-can")
        #expect(manifest.contains("display_name: trash-can"))
        #expect(manifest.contains("socket_mode_enabled: true"))
        for needed in ["app_mentions:read", "chat:write", "files:read", "files:write", "im:history", "channels:history", "groups:history", "mpim:history", "users:read", "- app_mention", "- message.im",
                       "agent_view:", "assistant:write", "- agent_session_stopped"] {
            #expect(manifest.contains(needed), "\(needed)")
        }
    }

    @Test func aPersonIsAddedByMemberIdOnce() throws {
        var draft = BotPersonDraft(memberId: " u012ab3cd ", name: "Sam")
        let sam = try #require(try draft.person(among: []))
        #expect(sam.externalUserId == "U012AB3CD")
        #expect(sam.dm && sam.channels && sam.approve && !sam.notify)
        #expect(throws: (any Error).self) { try draft.person(among: [sam]) }
        draft.memberId = "U01-2"
        #expect(throws: (any Error).self) { try draft.person(among: []) }
        draft.name = ""
        #expect(try draft.person(among: []) == nil)
    }

    @Test func eachRolePresetSetsTheFiveSwitchesAndReadsBack() {
        let blank = BotUser(externalUserId: "U1", displayName: "Kim", dm: false, channels: false, approve: false, notify: false)
        let driver = BotRole.driver.applied(to: blank)
        #expect(driver.dm && driver.channels && !driver.approve && !driver.notify)
        let approver = BotRole.approver.applied(to: blank)
        #expect(approver.dm && approver.channels && approver.approve && !approver.notify)
        let watcher = BotRole.watcher.applied(to: blank)
        #expect(!watcher.dm && !watcher.channels && !watcher.approve && watcher.notify)
        let owner = BotRole.owner.applied(to: blank)
        #expect(owner.dm && owner.channels && owner.approve && !owner.notify && owner.owner)
        #expect(!driver.owner && !approver.owner && !watcher.owner)
        #expect(BotRole.approver.applied(to: owner) == approver)
        for role in BotRole.presets {
            #expect(BotRole(role.applied(to: blank)) == role)
            #expect(BotRole(role.applied(to: watcher)) == role)
            #expect(BotRole(role.applied(to: owner)) == role)
        }
        #expect(driver.externalUserId == "U1" && driver.displayName == "Kim")
    }

    @Test func anyOtherMixIsCustomAndKeepsItsSwitches() throws {
        let alex = BotUser(externalUserId: "U2", displayName: "Alex", dm: true, channels: false, approve: false, notify: false)
        #expect(BotRole(alex) == .custom)
        #expect(BotRole.custom.applied(to: alex) == alex)
        #expect(alex.abilities == "DMs only")
        let everything = BotUser(externalUserId: "U3", displayName: "Sam", dm: true, channels: true, approve: true, notify: true)
        #expect(BotRole(everything) == .custom)
        #expect(everything.abilities == "DMs, channels, approves, notified")
        let managing = BotUser(externalUserId: "U4", displayName: "Kim", dm: false, channels: false, approve: false, notify: true, owner: true)
        #expect(BotRole(managing) == .custom)
        #expect(managing.abilities == "Notified, manages")
        // A bot's first person starts as its owner, everyone after as an approver.
        let sam = try #require(try BotPersonDraft(memberId: "U012AB3CD", name: "Sam").person(among: []))
        #expect(BotRole(sam) == .owner)
        let kim = try? BotPersonDraft(memberId: "U012AB3CE", name: "Kim").person(among: [sam])
        #expect(kim.map(BotRole.init) == .approver)
    }

    @Test func peopleWithNoOwnerAreWarned() {
        let approver = BotUser(externalUserId: "U1", displayName: "Kim", dm: true, channels: true, approve: true, notify: false)
        #expect(BotRole.hint([]) == nil)
        #expect(BotRole.hint([approver])?.hasSuffix("Make someone an owner.") == true)
        #expect(BotRole.hint([approver, BotRole.owner.applied(to: approver)]) == nil)
    }

    @Test func newThreadsSumUpWhatTheyRunOn() {
        var defaults = BotDefaults(projectId: "github.com/acme/api", provider: "claude", accountIds: [],
                                   model: "claude-opus-5-6", permissionMode: .fullAccess)
        #expect(BotPage.newThreads(defaults) { _ in "api" } == "api · Claude Opus 5.6 · Full access")
        // A model the catalog no longer offers still reads as its name, not its id.
        defaults.model = "claude-opus-5-5"
        #expect(BotPage.newThreads(defaults) { _ in "api" } == "api · Claude Opus 5.5 · Full access")
        defaults = BotDefaults(projectId: nil, provider: nil, accountIds: [], model: nil, permissionMode: nil)
        #expect(BotPage.newThreads(defaults) { _ in "api" } == "A chat")
    }

    @Test func aLinkedSessionCarriesItsThreadsToItsRow() {
        var script = Script("01A")
        var host = machine("host-a", name: "a", sessions: ["01A"])
        let link = ThreadLink(kind: .slack, botId: "trash-can", channelId: "D1", threadId: "1.2",
                              url: "https://acme.slack.com/archives/D1/p12")
        host.sessions[0].threads = [link]
        let lists = Lists(machines: [host], sessions: [script.key: script.model([created()])])
        let summary = (lists.projects.flatMap(\.sessions) + lists.chats).first { $0.key == script.key }
        #expect(summary?.threads == [link])
    }
}
