import Herder
import SwiftUI

// Integrations, for the owners of a machine: one row for each of Slack, Telegram, web
// artifacts, scheduled jobs, Basecamp, Jira and the personal agent, whatever number of bots or
// hubs they have, then the rest of the catalog, named and coming soon (docs/integrations.md).

/// An integration of the catalog.
struct Integration: Identifiable, Hashable {
    /// Reverse-DNS, unique in the catalog: `sh.herder.slack`.
    let id: String
    let name: String
    /// Its logo, by its file in Resources/IntegrationLogos.
    let logo: String
    /// The colour its logo's tile fills, as `0xRRGGBB`.
    let brand: UInt32
    /// The bot it installs as; `nil` for one that is coming soon, which has no action.
    let installs: BotKind?

    static let catalog: [Integration] = [
        Integration(id: "sh.herder.slack", name: "Slack", logo: "slack", brand: 0x4A154B, installs: .slack),
        Integration(id: "sh.herder.telegram", name: "Telegram", logo: "telegram", brand: 0x26A5E4, installs: .telegram),
        Integration(id: "sh.herder.github", name: "GitHub", logo: "github", brand: 0x181717, installs: nil),
        Integration(id: "app.linear", name: "Linear", logo: "linear", brand: 0x5E6AD2, installs: nil),
        Integration(id: "io.sentry", name: "Sentry", logo: "sentry", brand: 0x362D59, installs: nil),
        Integration(id: "sh.herder.discord", name: "Discord", logo: "discord", brand: 0x5865F2, installs: nil),
        Integration(id: "com.microsoft.playwright", name: "Playwright", logo: "playwright", brand: 0x2EAD33, installs: nil),
        Integration(id: "com.figma", name: "Figma", logo: "figma", brand: 0xF24E1E, installs: nil),
        Integration(id: "org.postgresql", name: "Postgres", logo: "postgresql", brand: 0x4169E1, installs: nil),
        Integration(id: "com.pagerduty", name: "PagerDuty", logo: "pagerduty", brand: 0x06AC38, installs: nil),
    ]

    /// Basecamp's and Jira's tiles: each has its own row (`Trackers.swift`), not the catalog's.
    static let basecamp = Integration(id: "com.basecamp", name: "Basecamp", logo: "basecamp", brand: 0x1D2D35, installs: nil)
    static let jira = Integration(id: "com.atlassian.jira", name: "Jira", logo: "jira", brand: 0x0052CC, installs: nil)

    /// The integration a bot of `kind` belongs to.
    static func of(_ kind: BotKind) -> Integration? {
        catalog.first { $0.installs == kind }
    }
}

extension Fleet {
    /// Whether this device owns a machine, the only ones who see Integrations: installing one
    /// keeps its tokens on a machine.
    var showsIntegrations: Bool {
        machines.contains { $0.role == .owner }
    }

    /// The hubs whose web artifacts Integrations lists: those this device owns. One seen to be
    /// a hub stays listed through a connection's drops and retries (`knownHubs`).
    var webArtifactHubs: [Machine] {
        machines.filter { ($0.isHub || knownHubs.contains($0.hostId)) && $0.role == .owner }
    }

    /// The hubs whose Scheduled jobs Integrations lists: those this device owns or is a member
    /// of. Members see how it stands; only owners change it.
    var scheduledJobsHubs: [Machine] {
        machines.filter { ($0.isHub || knownHubs.contains($0.hostId)) && $0.role != nil }
    }
}

/// A bot as an installed integration: its kind, name and machine, how its connection stands,
/// and, for one this device can't manage, why (`UnmanagedBot`).
struct InstalledBot: Identifiable, Equatable {
    var id: String { "\(hostId)/\(botId)" }
    let hostId: HostId
    let botId: BotId
    let kind: BotKind
    let name: String
    let machine: String
    let state: BotState?
    /// How many people it answers; `nil` for one this device can't list.
    let people: Int?
    /// Why this device can't manage it; `nil` for one that opens as its page.
    let reason: String?

    /// The bots of `owned`, the machines this device lists bots of, by name; then each of
    /// `groups`, the bots the sidebar lists from their conversations, that this device can't
    /// manage, with why.
    @MainActor static func all(owned: [Machine], machines: [Machine], bots: [HostId: MachineBots],
                               groups: [BotGroup]) -> [InstalledBot] {
        let managed = owned.flatMap { machine in
            (bots[machine.hostId]?.list ?? []).map { bot in
                InstalledBot(hostId: machine.hostId, botId: bot.botId, kind: bot.kind, name: bot.name, machine: machine.name,
                             state: bots[machine.hostId]?.statuses[bot.botId]?.state, people: bot.allow.count, reason: nil)
            }
        }
        .sorted { ($0.name, $0.machine) < ($1.name, $1.machine) }
        let unmanaged = UnmanagedBot.all(groups, machines: machines, bots: bots).map { bot in
            InstalledBot(hostId: bot.hostId, botId: bot.botId, kind: bot.kind, name: bot.name, machine: bot.machine,
                         state: nil, people: nil, reason: bot.reason)
        }
        return managed + unmanaged
    }

    /// "studio · 2 people", or why this device can't manage it. Its kind's page lists it, so
    /// the kind goes unsaid.
    var detail: String {
        if let reason { return reason }
        let people = people.map { $0 == 1 ? "1 person" : "\($0) people" }
        return [machine, people].compactMap(\.self).joined(separator: " · ")
    }
}

/// A bot this device can list or not manage from its conversations, with why.
struct UnmanagedBot: Identifiable, Equatable {
    var id: String { "\(hostId)/\(botId)" }
    let hostId: HostId
    let botId: BotId
    let kind: BotKind
    /// Its name, as its machine last listed it, else its id.
    let name: String
    let machine: String
    let reason: String

    /// Each of `groups` whose bot this device does not list: its machine is offline, owned by
    /// someone else or reached only through a hub, or no longer has it. A machine still being
    /// asked, or one that said why it listed none (`BotsNote`), adds none.
    @MainActor static func all(_ groups: [BotGroup], machines: [Machine], bots: [HostId: MachineBots]) -> [UnmanagedBot] {
        groups.compactMap { group in
            let paired = machines.first { $0.hostId == group.hostId && !$0.isHub }
            let name = paired?.name
                ?? machines.lazy.flatMap(\.hosts).first { $0.hostId == group.hostId }?.hostName
                ?? group.hostId
            let reason: String
            if let paired {
                if paired.connection != .connected {
                    reason = "\(name) is offline."
                } else if paired.role != .owner {
                    reason = "Only \(name)’s owners manage its bots."
                } else if case .loaded(let list) = bots[group.hostId]?.bots {
                    guard !list.contains(where: { $0.botId == group.botId }) else { return nil }
                    reason = "\(name) no longer has this bot."
                } else {
                    return nil
                }
            } else {
                reason = "This device reaches \(name) only through a hub; add \(name) to manage its bots."
            }
            return UnmanagedBot(hostId: group.hostId, botId: group.botId, kind: group.kind,
                                name: bots[group.hostId]?.bot(group.botId)?.name ?? group.botId, machine: name, reason: reason)
        }
    }
}

/// An integration's tile: its company's logo, in white on the brand's colour, the same in light
/// and dark mode; for one herder has no logo of, its `symbol` on a plain tile.
struct IntegrationLogo: View {
    let integration: Integration?
    var symbol = "bubble.left.and.bubble.right"
    var size: CGFloat = 34

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: size * 0.26, style: .continuous)
        Group {
            if let picture = integration.flatMap({ Self.picture($0.logo) }) {
                Image(decorative: picture, scale: 1).resizable().renderingMode(.template).interpolation(.high)
                    .scaledToFit()
                    .padding(size * 0.2)
            } else {
                Image(systemName: symbol).font(.system(size: size * 0.4, weight: .semibold))
            }
        }
        // One with no logo has no brand colour: its glyph in the text's colour on a plain tile.
        .foregroundStyle(integration == nil ? Theme.text : .white)
        .frame(width: size, height: size)
        .background(integration.map { Color(light: $0.brand, dark: $0.brand) } ?? Theme.raised, in: shape)
        // An edge, so the darkest brands (GitHub's) still read as a tile on the dark canvas.
        .overlay(shape.strokeBorder(.white.opacity(0.12)))
        .accessibilityHidden(true)
    }

    /// The logo drawn once, as its SVG says, by the name of its file.
    @MainActor static func picture(_ name: String) -> CGImage? {
        if let cached = pictures[name] { return cached }
        let picture = Bundle.module.url(forResource: name, withExtension: "svg", subdirectory: "IntegrationLogos")
            .flatMap { try? Data(contentsOf: $0) }
            .flatMap(ProjectIconImage.picture)
        pictures[name] = picture
        return picture
    }

    @MainActor private static var pictures: [String: CGImage] = [:]
}


/// What an Integrations row says of every instance of its integration, in one line, and
/// whether there is none yet: then the row offers Set up rather than opening.
struct IntegrationStatus: Equatable {
    var text: String
    /// The tone of the dot before the text; `nil` for none.
    var tone: Tone?
    var setUp = false

    /// Slack's or Telegram's, from the fleet's `bots` of every kind: "Not set up",
    /// "1 workspace · Connected", "2 bots · 1 needs attention". Empty while machines are still
    /// asked and none is known yet; `failed` when a machine could not list its bots.
    static func bots(_ bots: [InstalledBot], kind: BotKind, asking: Bool, failed: Bool) -> IntegrationStatus {
        let listed = bots.filter { $0.kind == kind }
        guard !listed.isEmpty else {
            if asking { return IntegrationStatus(text: "") }
            if failed { return IntegrationStatus(text: "Couldn’t list the bots", tone: .warning) }
            return IntegrationStatus(text: "Not set up", setUp: true)
        }
        let noun = kind == .slack ? "workspace" : "bot"
        let count = listed.count == 1 ? "1 \(noun)" : "\(listed.count) \(noun)s"
        let attention = listed.filter { $0.state?.action != nil }.count
        if attention > 0 {
            return IntegrationStatus(text: "\(count) · \(attention) \(attention == 1 ? "needs" : "need") attention", tone: .warning)
        }
        let states = listed.compactMap(\.state)
        if states.count == listed.count, let state = states.first, states.allSatisfy({ $0 == state }) {
            return IntegrationStatus(text: "\(count) · \(state.label)", tone: state.urgency.tone)
        }
        return IntegrationStatus(text: count)
    }

    /// Web artifacts', from how each owned hub's stand: "On · herder.example.com",
    /// "On for 2 hubs", "Not set up", "Can’t reach", or "Needs a hub" with none.
    static func web(_ hubs: [HubWebState]) -> IntegrationStatus {
        guard !hubs.isEmpty else { return IntegrationStatus(text: "Needs a hub") }
        let on = hubs.filter(\.isOn)
        if on.count == 1 { return IntegrationStatus(text: on[0].label, tone: .success) }
        if on.count > 1 { return IntegrationStatus(text: "On for \(on.count) hubs", tone: .success) }
        if hubs.allSatisfy({ $0 == .unreachable }) { return IntegrationStatus(text: HubWebState.unreachable.label, tone: .neutral) }
        if hubs.contains(.asking) { return IntegrationStatus(text: "") }
        if hubs.count == 1, case .failed = hubs[0] { return IntegrationStatus(text: hubs[0].label, tone: .warning) }
        return IntegrationStatus(text: "Not set up", setUp: true)
    }
}

extension IntegrationStatus {
    /// Scheduled jobs', from how it stands on each hub: "On", "On for 2 hubs",
    /// "Off", "Can’t reach", or "Needs a hub" with none.
    static func jobs(_ hubs: [HubJobsState]) -> IntegrationStatus {
        guard !hubs.isEmpty else { return IntegrationStatus(text: "Needs a hub") }
        let on = hubs.filter(\.isOn)
        if on.count == 1 { return IntegrationStatus(text: on[0].label, tone: .success) }
        if on.count > 1 { return IntegrationStatus(text: "On for \(on.count) hubs", tone: .success) }
        if hubs.allSatisfy({ $0 == .unreachable }) { return IntegrationStatus(text: HubJobsState.unreachable.label, tone: .neutral) }
        if hubs.contains(.asking) { return IntegrationStatus(text: "") }
        if hubs.count == 1, case .failed = hubs[0] { return IntegrationStatus(text: hubs[0].label, tone: .warning) }
        return IntegrationStatus(text: "Off", setUp: true)
    }
}

/// How Scheduled jobs stands on a hub, for Integrations. A hub this device is not connected to
/// can't be reached, steadily, whatever was last read of it.
enum HubJobsState: Equatable {
    case asking
    case on
    case off
    case unreachable
    case failed(String)

    @MainActor init(hub: Machine, jobs: HubJobs?) {
        if case .disconnected = hub.connection {
            self = .unreachable
            return
        }
        switch jobs?.integration {
        case .none, .some(.asking): self = .asking
        case .some(.failed(let why)): self = .failed(why)
        case .some(.loaded(let integration)):
            self = integration.enabled ? .on : .off
        }
    }

    var isOn: Bool { self == .on }

    /// "On", "Off", "Can’t reach", or why it couldn't be read.
    var label: String {
        switch self {
        case .asking: ""
        case .on: "On"
        case .off: "Off"
        case .unreachable: "Can’t reach"
        case .failed(let why): why
        }
    }

    var tone: Tone? {
        switch self {
        case .on: .success
        case .unreachable: .neutral
        case .failed: .warning
        case .asking, .off: nil
        }
    }
}

/// A hub and how Scheduled jobs stands on it.
struct ScheduledJobsHub: Identifiable, Equatable {
    var id: HostId { hub.hostId }
    let hub: Machine
    let state: HubJobsState
}

/// Scheduled jobs on each hub, as each was last read, for Integrations and its hub list.
@MainActor @Observable
final class HubsScheduledJobs {
    private(set) var models: [HostId: HubJobs]

    init(_ models: [HostId: HubJobs] = [:]) {
        self.models = models
    }

    func listed(_ hubs: [Machine]) -> [ScheduledJobsHub] {
        hubs.map { ScheduledJobsHub(hub: $0, state: HubJobsState(hub: $0, jobs: models[$0.hostId])) }
    }

    /// Asks each of `hubs` this device is connected to again, all at once.
    func reload(_ hubs: [Machine], fleet: Fleet) async {
        let asked = hubs.filter { $0.connection == .connected }.map { hub in
            let model = models[hub.hostId] ?? HubJobs(fleet: fleet, hub: hub.hostId)
            models[hub.hostId] = model
            return model
        }
        await withTaskGroup(of: Void.self) { group in
            for model in asked {
                group.addTask { await model.reloadIntegration() }
            }
        }
    }
}

/// How an owned hub's web artifacts stand, for Integrations. A hub this device is not connected
/// to can't be reached, steadily, whatever was last read of it.
enum HubWebState: Equatable {
    case asking
    /// On, with the public URL's host.
    case on(String?)
    case off
    case unreachable
    /// Its herder is too old to serve them: it is not listed.
    case tooOld
    case failed(String)

    @MainActor init(hub: Machine, web: HubWebArtifacts?) {
        if case .disconnected = hub.connection {
            self = .unreachable
            return
        }
        switch web?.web {
        case .none, .some(.asking):
            self = .asking
        case .some(.failed(let why)):
            self = why == HerderError.newerHerder ? .tooOld : .failed(why)
        case .some(.loaded(let web)):
            self = web.settings.enabled ? .on(web.settings.publicUrl.map(Self.host)) : .off
        }
    }

    var isOn: Bool {
        if case .on = self { true } else { false }
    }

    /// "On · herder.example.com", "Off", "Can’t reach", or why they couldn't be read.
    var label: String {
        switch self {
        case .asking: ""
        case .on(let host): host.map { "On · \($0)" } ?? "On"
        case .off: "Off"
        case .unreachable: "Can’t reach"
        case .tooOld: HerderError.newerHerder
        case .failed(let why): why
        }
    }

    var tone: Tone? {
        switch self {
        case .on: .success
        case .unreachable: .neutral
        case .failed: .warning
        case .asking, .off, .tooOld: nil
        }
    }

    /// A public URL's host, "herder.example.com", or the URL as written when it has none.
    static func host(_ url: String) -> String {
        URL(string: url)?.host() ?? url
    }
}

/// An owned hub and how its web artifacts stand.
struct WebArtifactHub: Identifiable, Equatable {
    var id: HostId { hub.hostId }
    let hub: Machine
    let state: HubWebState
}

/// The owned hubs' web artifacts, as each was last read, for Integrations and its Web artifacts
/// page.
@MainActor @Observable
final class HubsWebArtifacts {
    private(set) var models: [HostId: HubWebArtifacts]

    init(_ models: [HostId: HubWebArtifacts] = [:]) {
        self.models = models
    }

    /// Each of `hubs` with how its web artifacts stand, but those whose herder is too old to
    /// serve them: Integrations lists what the fleet can use, not each machine that can't.
    func listed(_ hubs: [Machine]) -> [WebArtifactHub] {
        hubs.map { WebArtifactHub(hub: $0, state: HubWebState(hub: $0, web: models[$0.hostId])) }
            .filter { $0.state != .tooOld }
    }

    /// Asks each of `hubs` this device is connected to again, all at once: one that does not
    /// answer holds up none of the others.
    func reload(_ hubs: [Machine], fleet: Fleet) async {
        let asked = hubs.filter { $0.connection == .connected }.map { hub in
            let model = models[hub.hostId] ?? HubWebArtifacts(fleet: fleet, hub: hub.hostId)
            models[hub.hostId] = model
            return model
        }
        await withTaskGroup(of: Void.self) { group in
            for model in asked {
                group.addTask { await model.reload() }
            }
        }
    }
}

extension View {
    /// Lists the bots of the machines this device owns while it shows, and asks again how each
    /// stands every 5 s: that changes with no event.
    @MainActor func listsBots(_ fleet: Fleet) -> some View {
        let machines = fleet.botMachines.map(\.hostId)
        return task(id: machines) {
            fleet.bots.keep(machines) { MachineBots(fleet: fleet, hostId: $0) }
            await fleet.bots.reload()
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(5))
                await fleet.bots.reloadStatus()
            }
        }
    }
}

/// The fleet's bots and what this device can tell of them, for Integrations and a kind's page.
@MainActor struct KnownBots {
    let installed: [InstalledBot]
    /// Whether a machine is still being asked for its bots.
    let asking: Bool
    let notes: [BotsNote]

    init(_ fleet: Fleet) {
        let machines = fleet.botMachines
        let bots = fleet.bots.lists
        installed = InstalledBot.all(owned: machines, machines: fleet.machines, bots: bots, groups: fleet.lists.bots)
        asking = machines.contains { bots[$0.hostId].map { if case .asking = $0.bots { true } else { false } } ?? true }
        notes = machines.compactMap { machine in bots[machine.hostId].flatMap { BotsNote(fleet: fleet, machine: machine, bots: $0) } }
    }
}

/// Integrations: Slack, Telegram, web artifacts, scheduled jobs and the personal agent, each
/// once, with one line on every instance of it, then the rest of the catalog, coming soon. A row
/// with none yet offers Set up; else it opens its page: the kind's bots (`BotIntegrationPage`),
/// the owned hubs' web artifacts (`WebArtifactHubsPage`) or the settings of the one hub when
/// there is one, the hub's jobs, or the person's hub's Personal agent (`PersonalAgentPage`).
// screen: integrations
struct IntegrationsView: View {
    let fleet: Fleet
    @Binding var sheet: AppSheet?
    @State private var web: HubsWebArtifacts
    @State private var jobs: HubsScheduledJobs
    @State private var basecamp: HubsTrackers
    @State private var jira: HubsTrackers
    @Environment(\.pages) private var pages

    /// Integrations, with `web`, `jobs` and `trackers` in place of the hubs' for tests.
    init(fleet: Fleet, sheet: Binding<AppSheet?>, web: [HostId: HubWebArtifacts] = [:],
         jobs: [HostId: HubJobs] = [:], trackers: [Tracker: [HostId: HubTracker]] = [:]) {
        self.fleet = fleet
        _sheet = sheet
        _web = State(initialValue: HubsWebArtifacts(web))
        _jobs = State(initialValue: HubsScheduledJobs(jobs))
        _basecamp = State(initialValue: HubsTrackers(.basecamp, trackers[.basecamp] ?? [:]))
        _jira = State(initialValue: HubsTrackers(.jira, trackers[.jira] ?? [:]))
    }

    private func trackers(_ tracker: Tracker) -> HubsTrackers {
        tracker == .basecamp ? basecamp : jira
    }

    var body: some View {
        let bots = KnownBots(fleet)
        let canAdd = !fleet.botMachines.isEmpty
        let hubs = web.listed(fleet.webArtifactHubs)
        let soon = Integration.catalog.filter { $0.installs == nil }
        // With no hub of yours there is nothing to open.
        let webOpen: (() -> Void)? = hubs.isEmpty ? nil : { openWeb(hubs) }
        let jobHubs = jobs.listed(fleet.scheduledJobsHubs)
        let jobsOpen: (() -> Void)? = jobHubs.isEmpty ? nil : { openJobs(jobHubs) }
        let agentHub = fleet.agentHubMachine
        ScrollView {
            VStack(alignment: .leading, spacing: Space.p16) {
                SettingsGroup {
                    ForEach([BotKind.slack, .telegram], id: \.self) { kind in
                        let integration = Integration.of(kind)
                        IntegrationRow(integration: integration, name: integration?.name ?? kind.label,
                                       id: integration?.logo ?? "bots",
                                       status: .bots(bots.installed, kind: kind, asking: bots.asking, failed: !bots.notes.isEmpty),
                                       canSetUp: canAdd,
                                       setUp: { sheet = .addBot(kind) },
                                       open: { pages.open(.botIntegration(kind)) })
                        RowDivider()
                    }
                    IntegrationRow(integration: nil, name: "Web artifacts", id: "web-artifacts",
                                   status: .web(hubs.map(\.state)), canSetUp: !hubs.isEmpty,
                                   setUp: { openWeb(hubs) }, open: webOpen)
                    RowDivider()
                    IntegrationRow(integration: nil, name: "Scheduled jobs", id: "scheduled-jobs", symbol: "alarm",
                                   status: .jobs(jobHubs.map(\.state)),
                                   canSetUp: jobHubs.contains { $0.hub.role == .owner },
                                   setUp: { openJobs(jobHubs) }, open: jobsOpen)
                    ForEach(Tracker.all, id: \.self) { tracker in
                        let hubs = trackers(tracker).listed(fleet.scheduledJobsHubs)
                        RowDivider()
                        IntegrationRow(integration: tracker.integration, name: tracker.name, id: tracker.slug,
                                       status: .tracker(hubs.map(\.state)),
                                       canSetUp: hubs.contains { $0.hub.role == .owner },
                                       setUp: { openTracker(tracker, hubs) },
                                       open: hubs.isEmpty ? nil : { openTracker(tracker, hubs) })
                    }
                    RowDivider()
                    IntegrationRow(integration: nil, name: "Personal agent", id: "personal-agent", symbol: "person.crop.circle",
                                   status: .personalAgent(hub: agentHub, agent: fleet.personalAgent),
                                   canSetUp: agentHub?.role == .owner,
                                   setUp: { pages.open(.personalAgent) },
                                   open: agentHub == nil ? nil : { pages.open(.personalAgent) })
                }
                if !soon.isEmpty {
                    HStack(alignment: .firstTextBaseline, spacing: Space.p6) {
                        Text("Coming soon").font(Theme.label).foregroundStyle(Theme.text)
                        Text(ListFormatter.localizedString(byJoining: soon.map(\.name)))
                            .font(Theme.body).foregroundStyle(Theme.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .padding(.top, Space.p4)
                }
            }
            .padding(.top, Space.p4)
            .padding(.bottom, Space.p32)
            .pageColumn()
        }
        .background(.ground)
        .refreshable {
            await fleet.bots.reload()
            await web.reload(fleet.webArtifactHubs, fleet: fleet)
            await jobs.reload(fleet.scheduledJobsHubs, fleet: fleet)
            await basecamp.reload(fleet.scheduledJobsHubs, fleet: fleet)
            await jira.reload(fleet.scheduledJobsHubs, fleet: fleet)
        }
        #if os(iOS)
        .navigationTitle("Integrations")
        #endif
        .listsBots(fleet)
        // Asked again as hubs come and go, and as one this device could not reach answers.
        .task(id: fleet.webArtifactHubs.map { "\($0.hostId) \($0.connection == .connected)" }) {
            await web.reload(fleet.webArtifactHubs, fleet: fleet)
        }
        .task(id: fleet.scheduledJobsHubs.map { "\($0.hostId) \($0.connection == .connected)" }) {
            await jobs.reload(fleet.scheduledJobsHubs, fleet: fleet)
            await basecamp.reload(fleet.scheduledJobsHubs, fleet: fleet)
            await jira.reload(fleet.scheduledJobsHubs, fleet: fleet)
        }
        // A bot added from here shows once Add Bot closes.
        .onChange(of: sheet) { if sheet == nil { Task { await fleet.bots.reload() } } }
        .accessibilityIdentifier("integrations")
    }

    /// Web artifacts: the one hub's settings, or the list of several.
    private func openWeb(_ hubs: [WebArtifactHub]) {
        pages.open(hubs.count == 1 ? .webArtifacts(hubs[0].hub.hostId) : .webArtifactHubs)
    }

    /// Scheduled jobs: the one hub's, or the list of several to pick from.
    private func openJobs(_ hubs: [ScheduledJobsHub]) {
        pages.open(hubs.count == 1 ? .jobs(hubs[0].hub.hostId) : .scheduledJobsHubs)
    }

    /// Basecamp or Jira: the one hub's page, or the list of several to pick from.
    private func openTracker(_ tracker: Tracker, _ hubs: [TrackerHub]) {
        pages.open(hubs.count == 1 ? .tracker(hubs[0].hub.hostId, tracker) : .trackerHubs(tracker))
    }
}

/// An integration's row: its tile, name and one line on every instance of it; Set up when it
/// has none, else a chevron, opening its page.
private struct IntegrationRow: View {
    /// `nil` for web artifacts, scheduled jobs and the personal agent, which have a glyph for a
    /// tile.
    let integration: Integration?
    let name: String
    /// For its accessibility identifiers: "slack", "web-artifacts".
    let id: String
    /// The glyph of a tile with no integration's logo.
    var symbol = "link"
    let status: IntegrationStatus
    let canSetUp: Bool
    let setUp: () -> Void
    let open: (() -> Void)?

    var body: some View {
        DataRow(title: name, subtitle: status.text, open: status.setUp ? nil : open) {
            IntegrationLogo(integration: integration, symbol: symbol, size: 28)
        } accessories: {
            if status.setUp {
                Button("Set up", action: setUp)
                    .buttonStyle(.secondary).controlSize(.small)
                    .disabled(!canSetUp)
                    // On the subtitle's line: at its full hit height it pushed the subtitle
                    // down from the name, off the row's other lines.
                    .padding(.vertical, -Space.p8)
                    .accessibilityIdentifier("set-up-\(id)")
            }
        }
        .subtitleDot(status.tone)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("integration-\(id)")
    }
}

/// Slack's or Telegram's page, opened from Integrations: each bot of the kind, how it stands,
/// opening as its page, or why this device can't manage it; and Add.
// screen: integration-bots
struct BotIntegrationPage: View {
    let fleet: Fleet
    let kind: BotKind
    @Binding var sheet: AppSheet?
    @Environment(\.pages) private var pages

    var body: some View {
        let bots = KnownBots(fleet)
        let listed = bots.installed.filter { $0.kind == kind }
        DetailPage(title: Integration.of(kind)?.name ?? kind.label) {
            PaneButton(title: "Add", symbol: "plus") { sheet = .addBot(kind) }
                .disabled(fleet.botMachines.isEmpty)
                .accessibilityIdentifier("add-bot")
        } content: {
            VStack(alignment: .leading, spacing: Space.p16) {
                SettingsGroup {
                    if listed.isEmpty {
                        if bots.asking {
                            ProgressView().controlSize(.small).frame(maxWidth: .infinity, minHeight: Theme.rowHeight)
                        } else {
                            EmptyRow(text: "None yet")
                        }
                    }
                    ForEach(Array(listed.enumerated()), id: \.element.id) { index, bot in
                        if index > 0 { RowDivider() }
                        InstalledRow(bot: bot) { pages.open(.bot(hostId: bot.hostId, botId: bot.botId)) }
                    }
                }
                ForEach(bots.notes, id: \.hostId) { $0 }
            }
        }
        .listsBots(fleet)
        .onChange(of: sheet) { if sheet == nil { Task { await fleet.bots.reload() } } }
    }
}

/// Web artifacts, opened from Integrations with several owned hubs: one row for each, with how
/// its web artifacts stand, opening its settings (`WebArtifactsPage`).
// screen: web-artifact-hubs
struct WebArtifactHubsPage: View {
    let fleet: Fleet
    @State private var web: HubsWebArtifacts
    @Environment(\.pages) private var pages

    init(fleet: Fleet, web: [HostId: HubWebArtifacts] = [:]) {
        self.fleet = fleet
        _web = State(initialValue: HubsWebArtifacts(web))
    }

    var body: some View {
        let hubs = web.listed(fleet.webArtifactHubs)
        DetailPage(title: "Web artifacts") {
            SettingsGroup {
                if hubs.isEmpty { EmptyRow(text: "No hub of yours") }
                ForEach(Array(hubs.enumerated()), id: \.element.id) { index, entry in
                    if index > 0 { RowDivider() }
                    DataRow(title: entry.hub.name, subtitle: entry.state.label,
                            open: { pages.open(.webArtifacts(entry.hub.hostId)) }) {
                        EmptyView()
                    }
                    .subtitleDot(entry.state.tone)
                    .accessibilityIdentifier("web-artifacts-\(entry.hub.hostId)")
                }
            }
        }
        .task(id: fleet.webArtifactHubs.map { "\($0.hostId) \($0.connection == .connected)" }) {
            await web.reload(fleet.webArtifactHubs, fleet: fleet)
        }
    }
}

/// Scheduled jobs, opened from Integrations with several hubs: one row for each, with how it
/// stands there, opening that hub's Scheduled jobs (`JobsPage`), where an owner turns it on.
// screen: scheduled-jobs-hubs
struct ScheduledJobsHubsPage: View {
    let fleet: Fleet
    @State private var jobs: HubsScheduledJobs
    @Environment(\.pages) private var pages

    init(fleet: Fleet, jobs: [HostId: HubJobs] = [:]) {
        self.fleet = fleet
        _jobs = State(initialValue: HubsScheduledJobs(jobs))
    }

    var body: some View {
        let hubs = jobs.listed(fleet.scheduledJobsHubs)
        DetailPage(title: "Scheduled jobs") {
            VStack(alignment: .leading, spacing: Space.p8) {
                Text("Pick the hub that keeps the jobs.").font(Theme.meta).foregroundStyle(Theme.tertiary)
                SettingsGroup {
                    if hubs.isEmpty { EmptyRow(text: "No hub") }
                    ForEach(Array(hubs.enumerated()), id: \.element.id) { index, entry in
                        if index > 0 { RowDivider() }
                        DataRow(title: entry.hub.name, subtitle: entry.state.label,
                                open: { pages.open(.jobs(entry.hub.hostId)) }) {
                            EmptyView()
                        }
                        .subtitleDot(entry.state.tone)
                        .accessibilityIdentifier("scheduled-jobs-\(entry.hub.hostId)")
                    }
                }
            }
        }
        .task(id: fleet.scheduledJobsHubs.map { "\($0.hostId) \($0.connection == .connected)" }) {
            await jobs.reload(fleet.scheduledJobsHubs, fleet: fleet)
        }
    }
}

/// A bot: its tile, name and machine (or why it can't be managed from here), and how its
/// connection stands. One this device manages opens as its page.
private struct InstalledRow: View {
    let bot: InstalledBot
    let open: () -> Void

    var body: some View {
        DataRow(title: bot.name, subtitle: bot.detail, open: bot.reason == nil ? open : nil) {
            IntegrationLogo(integration: Integration.of(bot.kind), size: 28)
        } accessories: {
            if let state = bot.state {
                Badge(state.label, tone: state.urgency.tone, dot: true)
            }
        }
        .help(bot.reason ?? "")
        .accessibilityIdentifier("bot-\(bot.botId)")
    }
}
