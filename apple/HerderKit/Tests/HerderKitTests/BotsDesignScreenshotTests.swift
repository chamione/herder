#if os(macOS)
import AppKit
import Foundation
import Herder
@testable import HerderKit
import SwiftUI
import Testing

/// Draws every Bots screen in light and dark, at the Mac's width and at the iPhone's: a bot's
/// page, healthy, on a machine linked to a hub, and failing with no one on it, a person's sheet, the New threads sheet, the
/// Instructions & memory sheet for an owner, a member and with nothing in it, Add Bot, the
/// bots' conversations, and removing the bot. Attaches each; with `HERDER_SCREENSHOT_DIR` set, also writes them there
/// as `botsds-<screen>-<device>-<scheme>.png`.
@MainActor @Suite(.serialized) struct BotsDesignScreenshotTests {
    private static let devices: [(name: String, width: CGFloat)] = [("mac", 1040), ("iphone", 393)]
    private static let schemes: [ColorScheme] = [.dark, .light]
    private static let api = "github.com/acme/api"
    private static let web = "github.com/acme/web"

    @Test func drawsTheBotPage() async throws {
        for device in Self.devices {
            for scheme in Self.schemes {
                let (fleet, bots) = try sample()
                try await shoot(BotPage(fleet: fleet, bots: bots, botId: "trash-can"), width: device.width,
                                height: 1400, scheme: scheme, named: "botsds-page-\(device.name)")
            }
        }
    }

    /// On a machine linked to a hub, every message goes to its sender's personal agent: the page
    /// says so where new threads and channels were.
    @Test func drawsABotOnAHub() async throws {
        for device in Self.devices {
            for scheme in Self.schemes {
                let (fleet, bots) = try sample(hub: LinkedHub(address: "home.example.net:7447", fingerprint: "ab12", backup: true,
                                                              secrets: true))
                await bots.reload()
                #expect(bots.linkedHub?.address == "home.example.net:7447")
                try await shoot(BotPage(fleet: fleet, bots: bots, botId: "trash-can"), width: device.width,
                                height: 1200, scheme: scheme, named: "botsds-page-hub-\(device.name)")
            }
        }
        #expect(BotPage.personalAgents(hub: "home").hasPrefix("Linked to home. A direct message or a mention goes to"))
    }

    /// Long names, at both widths: nothing may wrap under its neighbour or lose its end.
    @Test func drawsABotWithLongNames() async throws {
        let people = [
            BotUser(externalUserId: "U04ALEXANDRIA0001", displayName: "Alexandria Montgomery-Fitzgerald", dm: true, channels: true,
                    approve: true, notify: false, owner: true),
            BotUser(externalUserId: "U04BARTHOLOMEW002", displayName: "Bartholomew Okonkwo-Vasquez", dm: true, channels: false,
                    approve: false, notify: true),
        ]
        for device in Self.devices {
            for scheme in Self.schemes {
                let (fleet, bots) = try sample(allow: people, name: "customer-support-escalations-bot",
                                               machineName: "build-server-eu-west-2")
                try await shoot(BotPage(fleet: fleet, bots: bots, botId: "customer-support-escalations-bot"), width: device.width,
                                height: 1400, scheme: scheme, named: "botsds-page-long-\(device.name)")
                await bots.reload()
                let bot = try #require(bots.bot("customer-support-escalations-bot"))
                try await shoot(DestructiveConfirmation(action: BotPage.removal(of: bot, machine: "build-server-eu-west-2") { nil }),
                                width: min(device.width, 480), height: 680, scheme: scheme,
                                named: "botsds-remove-long-\(device.name)")
                try await shoot(BotPersonSheet(bot: bot.name, machine: "build-server-eu-west-2", user: people[1], set: { _ in },
                                               remove: {}),
                                width: min(device.width, 480), height: 560, scheme: scheme,
                                named: "botsds-person-long-\(device.name)")
            }
        }
    }

    @Test func drawsAFailingBotWithNoOne() async throws {
        for device in Self.devices {
            for scheme in Self.schemes {
                let (fleet, bots) = try sample(allow: [], state: .tokenRejected)
                try await shoot(BotPage(fleet: fleet, bots: bots, botId: "trash-can"), width: device.width,
                                height: 1300, scheme: scheme, named: "botsds-page-failing-\(device.name)")
            }
        }
    }

    @Test func drawsAPersonsSheet() async throws {
        let kim = BotUser(externalUserId: "U04KIM0003", displayName: "Kim", dm: true, channels: true, approve: false,
                          notify: false)
        for device in Self.devices {
            for scheme in Self.schemes {
                try await shoot(BotPersonSheet(bot: "trash-can", machine: "studio", user: kim, set: { _ in }, remove: {}),
                                width: min(device.width, 480), height: 560, scheme: scheme,
                                named: "botsds-person-\(device.name)")
            }
        }
    }

    @Test func drawsTheBotsRemoval() async throws {
        for device in Self.devices {
            for scheme in Self.schemes {
                let (_, bots) = try sample()
                await bots.reload()
                let bot = try #require(bots.bot("trash-can"))
                try await shoot(DestructiveConfirmation(action: BotPage.removal(of: bot, machine: "studio") { nil }),
                                width: min(device.width, 480), height: 620, scheme: scheme,
                                named: "botsds-remove-\(device.name)")
            }
        }
    }

    @Test func drawsTheNewThreadsSheet() async throws {
        for device in Self.devices {
            for scheme in Self.schemes {
                let (fleet, bots) = try sample()
                await bots.reload()
                let page = BotPage(fleet: fleet, bots: bots, botId: "trash-can")
                let bot = try #require(bots.bot("trash-can"))
                try await shoot(page.newThreadsSheet(bot, machine: fleet.machines.first),
                                width: min(device.width, 480), height: 560, scheme: scheme,
                                named: "botsds-new-threads-\(device.name)")
            }
        }
    }

    @Test(arguments: [("owner", true, true), ("member", false, true), ("empty", true, false)])
    func drawsTheKnowledgeSheet(named: String, editable: Bool, filled: Bool) async throws {
        for device in Self.devices {
            for scheme in Self.schemes {
                let machine = BotKnowledgeTests.Machine()
                if filled {
                    machine.bot.instructions = """
                    Answer in British English, briefly.
                    Payments questions go to the **payments** project; anything about deploys to **infra**.
                    """
                    let now = Date.now
                    func ago(_ days: Double) -> String { (now - days * 86400).ISO8601Format() }
                    machine.facts = [
                        BotFact(id: "f1", text: "Staging deploys go through make deploy-staging", learnedAt: ago(0.01),
                                thread: BotKnowledgeTests.thread, place: .channel(name: "infra"), by: "Ada"),
                        BotFact(id: "f2", text: "Ada leads payments; refunds questions go to her", learnedAt: ago(3),
                                thread: BotKnowledgeTests.thread, place: .direct, by: "Sam"),
                        BotFact(id: "f3", text: "Release notes are written in the CHANGELOG, never in the PR body",
                                learnedAt: ago(9), thread: nil, place: nil, by: nil),
                    ]
                }
                let knowledge = await machine.knowledge(editable: editable)
                try await shoot(BotKnowledgeSheet(knowledge: knowledge, name: "trash-can", machine: "studio"),
                                width: min(device.width, 560), height: 680, scheme: scheme,
                                named: "botsds-knowledge-\(named)-\(device.name)")
            }
        }
    }

    @Test(arguments: ["slack", "telegram"])
    func drawsAddBot(named: String) async throws {
        let kind: BotKind = named == "slack" ? .slack : .telegram
        for device in Self.devices {
            for scheme in Self.schemes {
                let setup = BotSetup(hostId: nil, send: { _, _ in .bots(bots: []) }, hubOf: { _ in "hub" })
                setup.kind = kind
                await setup.check([BotTarget(hostId: "studio", name: "studio"),
                                   BotTarget(hostId: "laptop", name: "laptop", problem: "Not connected.")])
                let form = SheetScaffold(title: "Add bot", height: 600, hint: "Tokens go straight to the hub; herder never shows them again.") {
                    AddBotForm(setup: setup)
                } footer: {
                    Spacer()
                    ActionButton(title: setup.actionTitle, style: .primary) {}.frame(width: 220)
                }
                try await shoot(form, width: min(device.width, 560), height: 760, scheme: scheme,
                                named: "botsds-add-\(named)-\(device.name)")
            }
        }
    }

    @Test func drawsTheBotsConversations() async throws {
        for device in Self.devices {
            for scheme in Self.schemes {
                let fleet = try await conversations()
                try await shoot(BotSessions(fleet: fleet, groups: fleet.lists.bots, query: ""), width: min(device.width, 600),
                                height: 640, scheme: scheme, named: "botsds-conversations-\(device.name)")
            }
        }
    }

    private func shoot(_ content: some View, width: CGFloat, height: CGFloat, scheme: ColorScheme,
                       named name: String) async throws {
        let root = content.frame(width: width, height: height, alignment: .topLeading)
            .layer(.canvas)
            .environment(\.colorScheme, scheme)
            // The iPhone's width draws the iPhone's layout: no page index, sheets at full width.
            .environment(\.touchLayout, width < 400)
        let host = NSHostingView(rootView: root)
        host.appearance = NSAppearance(named: scheme == .dark ? .darkAqua : .aqua)
        host.frame = NSRect(x: 0, y: 0, width: width, height: height)
        let window = NSWindow(contentRect: host.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        // The page asks for its bots, then for what the bot remembers.
        for _ in 0..<8 {
            host.layoutSubtreeIfNeeded()
            try await Task.sleep(for: .milliseconds(100))
        }
        let rep = try #require(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: rep)
        let png = try #require(rep.representation(using: .png, properties: [:]))
        let file = "\(name)-\(scheme == .dark ? "dark" : "light").png"
        Attachment.record(png, named: file)
        if let dir = ProcessInfo.processInfo.environment["HERDER_SCREENSHOT_DIR"] {
            try png.write(to: URL(fileURLWithPath: dir).appendingPathComponent(file))
        }
    }

    /// `studio` with the projects `api` and `web` and a Claude account, running the bot `name`, `trash-can` unless said:
    /// by default Sam approves, Kim drives, Alex only DMs it, and `#web` works on `web`.
    private func sample(allow: [BotUser]? = nil, state: BotState = .connected, name: String = "trash-can",
                        machineName: String = "studio", hub: LinkedHub? = nil) throws -> (Fleet, MachineBots) {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CancellationError()
        }
        let studio = machine("studio", name: machineName, sessions: [], projects: [
            Project(projectId: Self.api, name: "api", paths: [], defaultPermissionMode: nil, defaultAccount: nil, setupCommand: nil),
            Project(projectId: Self.web, name: "web", paths: [], defaultPermissionMode: nil, defaultAccount: nil, setupCommand: nil),
        ], accounts: [
            Account(accountId: "claude", provider: "claude", label: "claude", configDir: nil, email: "sam@acme.dev",
                    usage: [], fallback: false, needsLogin: nil),
        ])
        fleet.setMachinesForTesting([studio])
        let bot = Bot(
            botId: name, kind: .slack, name: name,
            token: "bot-\(name)/BOT_TOKEN", appToken: "bot-\(name)/APP_TOKEN",
            allow: allow ?? [
                BotUser(externalUserId: "U04SAM0001", displayName: "Sam", dm: true, channels: true, approve: true, notify: false,
                        owner: true),
                BotUser(externalUserId: "U04KIM0003", displayName: "Kim", dm: true, channels: true, approve: false, notify: false),
                BotUser(externalUserId: "U04ALEX002", displayName: "Alex", dm: true, channels: false, approve: false, notify: false),
            ],
            defaults: BotDefaults(projectId: Self.api, provider: "claude", accountIds: ["claude"], model: "claude-opus-5-5",
                                  permissionMode: .fullAccess),
            channelBindings: [ChannelBinding(channelId: "C04WEB0001", projectId: Self.web)], instructions: nil)
        let lastError = state == .tokenRejected ? BotError(at: "2026-12-06T08:00:00Z", message: "invalid_auth") : nil
        let bots = MachineBots(hostId: "studio") { command in
            switch command {
            case .listBots: .bots(bots: [bot])
            case .getBotStatus: .botStatus(bots: [BotStatus(botId: bot.botId, state: state, lastError: lastError)])
            case .getBotMemory: .botMemory(botId: bot.botId, memory: BotMemory(facts: []))
            case .getHubLink where hub != nil: .hubLink(isHub: false, hub: hub, volume: nil, localHub: false)
            default: .applied
            }
        }
        return (fleet, bots)
    }

    /// A fleet whose bots `trash-can` and `acme-ops` started conversations for people in Slack,
    /// one waiting on an approval.
    private func conversations() async throws -> Fleet {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CancellationError()
        }
        let sessions: [(String, String?, SessionOrigin, Bool)] = [
            ("Why invoice exports time out", Self.api,
             SessionOrigin(botId: "trash-can", kind: .slack, by: "Sam", place: .direct), false),
            ("Pricing page shows USD in the EU", Self.web,
             SessionOrigin(botId: "trash-can", kind: .slack, by: "Kim", place: .channel(name: "web")), false),
            ("Partial refunds in the refund policy", nil,
             SessionOrigin(botId: "trash-can", kind: .slack, by: "Alex", place: .direct), false),
            ("Roll back the staging deploy", Self.api,
             SessionOrigin(botId: "acme-ops", kind: .slack, by: "Sam", place: .direct), true),
        ]
        let ids = sessions.indices.map { String(format: "01K%023d", $0) }
        var studio = machine("studio", name: "studio", sessions: ids, projects: [
            Project(projectId: Self.api, name: "api", paths: [], defaultPermissionMode: nil, defaultAccount: nil, setupCommand: nil),
            Project(projectId: Self.web, name: "web", paths: [], defaultPermissionMode: nil, defaultAccount: nil, setupCommand: nil),
        ])
        for (index, session) in sessions.enumerated() {
            studio.sessions[index].projectId = session.1
            studio.sessions[index].chat = session.1 == nil
            studio.sessions[index].origin = session.2
        }
        fleet.setMachinesForTesting([studio])
        for (index, session) in sessions.enumerated() {
            var script = Script(ids[index], host: "studio")
            var events = [script.event(created()), script.event(.titleChanged(title: session.0, source: .auto))]
            if session.3 {
                events.append(script.event(.approvalRequested(approvalId: "a", turnId: "t", toolCallId: "i",
                                                              summary: "Run kubectl", routedTo: .user, reason: nil,
                                                              secret: nil, secretRequest: nil)))
            }
            fleet.applyForTesting(SessionUpdate(events: events, streaming: []), to: script.key)
        }
        // The lists rebuild a moment after the sessions change.
        try await Task.sleep(for: .milliseconds(300))
        return fleet
    }
}
#endif
