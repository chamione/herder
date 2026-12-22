import Foundation
import Herder
@testable import HerderKit
import Testing

/// Integrations: one row each for Slack, Telegram and web artifacts, whatever number of bots and
/// hubs, the rest coming soon, for owners, demo or not.
@MainActor struct IntegrationsTests {
    @Test func theInstalledListIsTheFleetsBotsThenThoseNotManagedFromHere() async {
        let devbox = BotsTests.Machine()
        devbox.bots.append(BotsTests.bot("acme-ops"))
        devbox.states["acme-ops"] = .connected
        let bots = devbox.model()
        await bots.reload()
        let owned = machine("devbox", name: "devbox", sessions: [])
        let shared = machine("shared", name: "shared", sessions: [], role: .member)
        let installed = InstalledBot.all(
            owned: [owned], machines: [owned, shared], bots: ["devbox": bots],
            groups: [BotGroup(hostId: "devbox", botId: "trash-can", kind: .slack, live: [], archived: []),
                     BotGroup(hostId: "shared", botId: "team", kind: .telegram, live: [], archived: [])])
        // By name; a bot the sidebar lists from its conversations and its machine lists too is
        // listed once.
        #expect(installed.map(\.id) == ["devbox/acme-ops", "devbox/trash-can", "shared/team"])
        #expect(installed.map(\.state) == [.connected, .waitingForHub, nil])
        #expect(installed[0].detail == "devbox · 0 people")
        #expect(installed[0].reason == nil)
        #expect(installed[2].reason == "Only shared’s owners manage its bots.")
        #expect(installed[2].detail == "Only shared’s owners manage its bots.")
        #expect(InstalledBot.all(owned: [], machines: [], bots: [:], groups: []).isEmpty)
    }

    @Test func onlySlackAndTelegramInstallTheRestAreComingSoonWithNoAction() {
        let catalog = Integration.catalog
        #expect(Set(catalog.map(\.id)).count == catalog.count)
        #expect(catalog.compactMap(\.installs) == [.slack, .telegram])
        let soon = catalog.filter { $0.installs == nil }.map(\.name)
        for name in ["GitHub", "Linear", "Sentry", "Discord"] {
            #expect(soon.contains(name), "\(name)")
        }
        // Basecamp and Jira have rows of their own.
        #expect(!soon.contains("Jira") && !soon.contains("Basecamp"))
        #expect(Integration.of(.slack)?.name == "Slack")
        #expect(Integration.of(.telegram)?.name == "Telegram")
        #expect(Integration.of(.unknown) == nil)
    }

    /// Every integration draws its company's logo on its brand's colour.
    @Test func everyIntegrationHasItsLogo() {
        for integration in Integration.catalog + Tracker.all.map(\.integration) {
            #expect(IntegrationLogo.picture(integration.logo) != nil, "\(integration.name)")
        }
    }

    @Test func integrationsShowOutsideTheDemoForOwnersOnly() throws {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CancellationError()
        }
        #expect(!fleet.showsIntegrations)
        fleet.setMachinesForTesting([machine("shared", name: "shared", sessions: [], role: .member)])
        #expect(!fleet.showsIntegrations)
        #expect(!Sidebar.sections(fleet).map(\.title).contains("Integrations"))
        #expect(!CompactTab.shown(fleet).contains(.integrations))
        fleet.setMachinesForTesting([machine("shared", name: "shared", sessions: [], role: .member),
                                     machine("devbox", name: "devbox", sessions: [])])
        #expect(fleet.showsIntegrations)
        // Owners find it in the sidebar, after Hub.
        #expect(Sidebar.sections(fleet).map(\.title) == ["Sessions", "Tasks", "Machines", "Providers", "Hub", "Integrations", "Bots"])
        #expect(try Fleet.demo().showsIntegrations)
        #expect(Page.integrations.title(in: fleet) == "Integrations")
        // Its own tab on iPhone, for owners only.
        #expect(CompactTab(.integrations) == .integrations)
        #expect(CompactTab.shown(fleet).contains(.integrations))
    }

    /// Web artifacts are an integration: Integrations lists them for each hub this device
    /// owns, says whether they are on, and opens their settings as a page.
    @Test func integrationsListWebArtifactsOnTheHubsThisDeviceOwns() async throws {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CancellationError()
        }
        let host = FleetHost(hostId: "devbox", hostName: "devbox", online: true, lastSeen: Date.now.ISO8601Format())
        fleet.setMachinesForTesting([
            machine("devbox", name: "devbox", sessions: []),
            machine("h-hub", name: "home-hub", sessions: [], hosts: [host]),
            machine("h-team", name: "team-hub", sessions: [], hosts: [host], role: .member),
        ])
        #expect(fleet.webArtifactHubs.map(\.hostId) == ["h-hub"])
        // With two hubs, the page's title says whose.
        #expect(Page.webArtifacts("h-hub").title(in: fleet) == "Web artifacts · home-hub")

        let hub = FakeWebArtifactsHub()
        let web = hub.model()
        #expect(web.status == "")
        await web.reload()
        #expect(web.status == "On · https://artifacts.example.com")
        hub.settings.enabled = false
        await web.reload()
        #expect(web.status == "Off")
    }

    /// Several bots of a kind are one row, whose line counts them and says how they stand.
    @Test func aKindsBotsAreOneRowThatSaysHowTheyStand() {
        func bot(_ id: String, _ state: BotState?, kind: BotKind = .slack, reason: String? = nil) -> InstalledBot {
            InstalledBot(hostId: "devbox", botId: id, kind: kind, name: id, machine: "devbox", state: state,
                         people: 1, reason: reason)
        }
        let one = [bot("draugelis", .connected)]
        #expect(IntegrationStatus.bots(one, kind: .slack, asking: false, failed: false)
            == IntegrationStatus(text: "1 workspace · Connected", tone: .success))
        // None of the kind: Set up, once every machine has answered.
        #expect(IntegrationStatus.bots(one, kind: .telegram, asking: false, failed: false)
            == IntegrationStatus(text: "Not set up", setUp: true))
        #expect(IntegrationStatus.bots([], kind: .telegram, asking: true, failed: false) == IntegrationStatus(text: ""))
        #expect(IntegrationStatus.bots([], kind: .slack, asking: false, failed: true).text == "Couldn’t list the bots")
        let two = [bot("draugelis", .connected), bot("acme-ops", .tokenRejected)]
        #expect(IntegrationStatus.bots(two, kind: .slack, asking: false, failed: false)
            == IntegrationStatus(text: "2 workspaces · 1 needs attention", tone: .warning))
        let bots = [bot("a", .connected, kind: .telegram), bot("b", .waitingForHub, kind: .telegram),
                    bot("c", .unsupported, kind: .telegram)]
        #expect(IntegrationStatus.bots(bots, kind: .telegram, asking: false, failed: false).text == "3 bots · 2 need attention")
        // One this device can't manage, or whose state is not known yet, is only counted.
        let mixed = [bot("a", .connected), bot("b", nil, reason: "devbox is offline.")]
        #expect(IntegrationStatus.bots(mixed, kind: .slack, asking: false, failed: false) == IntegrationStatus(text: "2 workspaces"))
    }

    /// Web artifacts are one row whatever number of hubs: on for one, it names where; on for
    /// several, it counts them. A hub whose herder is too old to answer is not counted.
    @Test func webArtifactsAreOneRowWhateverNumberOfHubs() async {
        let serves = FakeWebArtifactsHub().model()
        await serves.reload()
        let old = tooOldWebArtifacts()
        await old.reload()
        let vault = machine("h-hub", name: "herder-vault-0", sessions: [])
        let draugelis = machine("draugelis", name: "draugelis", sessions: [])
        let web = HubsWebArtifacts(["h-hub": serves, "draugelis": old])
        let listed = web.listed([vault, draugelis])
        #expect(listed.map(\.hub.hostId) == ["h-hub"])
        #expect(listed.map(\.state) == [.on("artifacts.example.com")])
        #expect(IntegrationStatus.web(listed.map(\.state)) == IntegrationStatus(text: "On · artifacts.example.com", tone: .success))
        #expect(IntegrationStatus.web([.on("a.example.com"), .on(nil), .off]) == IntegrationStatus(text: "On for 2 hubs", tone: .success))
        // Off everywhere: there to set up.
        #expect(IntegrationStatus.web([.off, .unreachable]) == IntegrationStatus(text: "Not set up", setUp: true))
        #expect(IntegrationStatus.web([.unreachable]) == IntegrationStatus(text: "Can’t reach", tone: .neutral))
        #expect(IntegrationStatus.web([.off, .asking]) == IntegrationStatus(text: ""))
        #expect(IntegrationStatus.web([]) == IntegrationStatus(text: "Needs a hub"))
        #expect(HubWebState.host("https://herder.minvs.one") == "herder.minvs.one")
    }

    /// A hub with no hosts says it is a hub only by what a live connection sends, which goes
    /// with each drop and comes back with each reconnect. Its row stays, saying it can't be
    /// reached, rather than leave and come back as the connection retries.
    @Test func aHubThatCannotBeReachedStaysListedSteadily() throws {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CancellationError()
        }
        var connected = machine("draugelis", name: "draugelis", sessions: [])
        connected.hub = HubStatus(sessions: 0, events: 0, storageBytes: 0, hosts: [])
        let dropped = machine("draugelis", name: "draugelis", sessions: [], connection: .disconnected(error: "timed out"))
        let retrying = machine("draugelis", name: "draugelis", sessions: [], connection: .connecting)
        fleet.setMachinesForTesting([connected])
        #expect(fleet.webArtifactHubs.map(\.hostId) == ["draugelis"])
        for machines in [[dropped], [retrying], [dropped], [connected], [dropped]] {
            fleet.setMachinesForTesting(machines)
            #expect(fleet.webArtifactHubs.map(\.hostId) == ["draugelis"])
        }
        let web = HubsWebArtifacts()
        #expect(web.listed(fleet.webArtifactHubs).map(\.state) == [.unreachable])
        #expect(IntegrationStatus.web(web.listed(fleet.webArtifactHubs).map(\.state)).text == "Can’t reach")
    }

    /// A page's back button names the page under it, or the section.
    @Test func aPagesBackButtonNamesWhereItGoes() {
        #expect(PageTrail.backTitle(["Integrations", "draugelis"]) == "Integrations")
        #expect(PageTrail.backTitle(["Hub", "You", "Recovery"]) == "You")
    }
}

/// Web artifacts on a hub whose herder is older than this app: it refuses the command.
@MainActor func tooOldWebArtifacts(hub: HostId = "draugelis") -> HubWebArtifacts {
    HubWebArtifacts(hub: hub) { _ in
        throw HerderError.Rejected(info: ErrorInfo(code: .badRequest, message: "unknown variant `get_web_artifacts`"))
    }
}

#if os(macOS)
import AppKit
import SwiftUI

/// Draws Integrations on the demo fleet, whose devbox runs the Slack bots `trash-can` and
/// `acme-ops`: the catalog in the Mac window with the sidebar open and in a narrow one, and
/// `trash-can`'s page opened from it. Attaches each; with `HERDER_SCREENSHOT_DIR` set, also
/// writes them there as `integrations-*.png`.
@MainActor @Suite(.serialized) struct IntegrationsScreenshotTests {
    @Test func drawsTheCatalog() async throws {
        try await shoot(window(), size: CGSize(width: 1432, height: 900), named: "integrations-mac.png")
    }

    @Test func drawsTheCatalogInLightMode() async throws {
        try await shoot(window(), scheme: .light, size: CGSize(width: 1432, height: 900),
                        named: "integrations-mac-light.png")
    }

    @Test func drawsTheCatalogInANarrowWindow() async throws {
        try await shoot(window(), collapsed: true, size: CGSize(width: 900, height: 900),
                        named: "integrations-mac-narrow.png")
    }

    @Test func drawsASlackBotsPage() async throws {
        try await shoot(window(page: .bot(hostId: "devbox", botId: "trash-can")), size: CGSize(width: 1432, height: 1100),
                        named: "integrations-slack-bot-mac.png")
    }

    /// Slack's page, opened from Integrations: the demo's two workspaces and Add.
    @Test func drawsSlacksPage() async throws {
        for scheme in [ColorScheme.dark, .light] {
            try await shoot(window(page: .botIntegration(.slack)), scheme: scheme, size: CGSize(width: 1432, height: 900),
                            named: "integrations-slack-mac\(scheme == .light ? "-light" : "").png")
            try await shoot(BotIntegrationPage(fleet: Fleet.demo(), kind: .slack, sheet: .constant(nil))
                                .environment(\.touchLayout, true),
                            scheme: scheme, size: CGSize(width: 390, height: 700),
                            named: "integrations-slack-iphone\(scheme == .light ? "-light" : "").png")
        }
    }

    /// Web artifacts with two hubs of the user's: on for one, the other out of reach. One row in
    /// Integrations, then one for each hub on its page.
    @Test func drawsWebArtifactsWithTwoHubs() async throws {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CancellationError()
        }
        let host = FleetHost(hostId: "devbox", hostName: "devbox", online: true, lastSeen: Date.now.ISO8601Format())
        fleet.setMachinesForTesting(hubLoginFleetMachines().filter(\.isHub)
            + [machine("draugelis", name: "draugelis", sessions: [], hosts: [host], connection: .disconnected(error: "timed out"))])
        let web = FakeWebArtifactsHub().model()
        await web.reload()
        for scheme in [ColorScheme.dark, .light] {
            let suffix = scheme == .light ? "-light" : ""
            try await shoot(IntegrationsView(fleet: fleet, sheet: .constant(nil), web: ["h-hub": web]),
                            scheme: scheme, size: CGSize(width: 900, height: 420),
                            named: "integrations-web-artifacts-mac\(suffix).png")
            try await shoot(WebArtifactHubsPage(fleet: fleet, web: ["h-hub": web]),
                            scheme: scheme, size: CGSize(width: 900, height: 420),
                            named: "integrations-web-hubs-mac\(suffix).png")
            try await shoot(IntegrationsView(fleet: fleet, sheet: .constant(nil), web: ["h-hub": web])
                                .environment(\.touchLayout, true),
                            scheme: scheme, size: CGSize(width: 390, height: 700),
                            named: "integrations-iphone\(suffix).png")
            try await shoot(WebArtifactHubsPage(fleet: fleet, web: ["h-hub": web]).environment(\.touchLayout, true),
                            scheme: scheme, size: CGSize(width: 390, height: 700),
                            named: "integrations-web-hubs-iphone\(suffix).png")
        }
    }

    private func window(page: Page? = nil) throws -> some View {
        let fleet = try Fleet.demo()
        var pages = PageStack()
        if let page { pages.open(page) }
        return DesktopShell(fleet: fleet, sheet: .constant(nil), item: .constant(.integrations), pages: .constant(pages),
                            session: .constant(nil), draft: .constant(nil), people: FleetPeople(fleet: fleet),
                            opened: { _ in }, perform: { _ in })
    }

    private func shoot(_ content: some View, collapsed: Bool = false, scheme: ColorScheme = .dark, size: CGSize,
                       named name: String) async throws {
        UserDefaults.standard.set(collapsed, forKey: "sidebarCollapsed")
        defer { UserDefaults.standard.removeObject(forKey: "sidebarCollapsed") }
        let view = content
            .frame(width: size.width, height: size.height)
            .background(Theme.canvas)
            .environment(\.colorScheme, scheme)
        let host = NSHostingView(rootView: view)
        host.appearance = NSAppearance(named: scheme == .dark ? .darkAqua : .aqua)
        host.frame = NSRect(origin: .zero, size: size)
        let window = NSWindow(contentRect: host.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        // The machines list their bots, then a page shows its index once it has read its sections.
        for _ in 0..<10 {
            host.layoutSubtreeIfNeeded()
            try await Task.sleep(for: .milliseconds(100))
        }
        let rep = try #require(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: rep)
        let png = try #require(rep.representation(using: .png, properties: [:]))
        Attachment.record(png, named: name)
        if let dir = ProcessInfo.processInfo.environment["HERDER_SCREENSHOT_DIR"] {
            try png.write(to: URL(fileURLWithPath: dir).appendingPathComponent(name))
        }
    }
}
#endif
