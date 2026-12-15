import Herder
import SwiftUI

/// Something on your machines with the one button that deals with it. A problem needs you: it
/// is a card at the top of Hub and counts in its badge. A suggestion, which is an update,
/// stops nothing: it is a quiet row under the machines, and counts nowhere.
struct HubProblem: Identifiable, Equatable {
    enum Fix: Equatable {
        /// Update herder on these machines when they are idle.
        case updateHerder([HostId])
        /// Update every CLI herder can update.
        case updateCLIs
        /// Update the app on this Mac (`AppUpdate`).
        case updateApp
        /// A signed-out account's page, where it signs in again.
        case signIn(loginId: String)
        /// Approve with your passkey on the machines that know you by an earlier setup.
        case claim
        /// Put these machines on your hub, so your other devices get them (`Fleet.linkToHub`).
        case linkToHub([HostId])
        /// Set herder's VPN up on this hub (`RemoteAccessSetupSheet`).
        case setUpRemoteAccess(HostId)
        /// Let the app run this Mac's daemon, installed from Terminal (`ThisMacAgent.switchToApp`).
        case switchToApp(HostId)
        /// Switch without waiting for this Mac's sessions, which it stops; asks first.
        case switchToAppNow(HostId)
    }

    let id: String
    var suggestion = false
    let symbol: String
    let title: String
    let detail: String
    let action: String
    let fix: Fix
}

extension [HubProblem] {
    /// What needs you: the cards, and the badge's count.
    var needingYou: [HubProblem] { filter { !$0.suggestion } }

    /// The updates, which never need you.
    var updates: [HubProblem] { filter(\.suggestion) }
}

extension HubProblem {
    /// Everything to deal with across `machines`, problems first, then suggestions: machines
    /// that know you by an earlier setup, machines not on your hub, a signed-out account, then
    /// herder and CLI updates. A new machine of yours joins every device of yours by itself,
    /// so a device off a machine is one you turned off there; one claimed before that is in
    /// `notOnHub` (`Fleet.notOnHub`). `directory` is nil until the machines list their people.
    /// `latest` is the newest herder release, when known.
    static func found(machines: [Machine], overview: ProvidersOverview, unclaimed: Bool,
                      directory: Directory?, latest: String? = nil, notOnHub: [Machine] = []) -> [HubProblem] {
        // A machine that isn't connected needs nothing from you: a laptop asleep or away is
        // expected, and the machine list already shows it offline.
        var found: [HubProblem] = []
        if unclaimed {
            found.append(HubProblem(id: "claim", symbol: "person.badge.key",
                                      title: "Some machines know you by an earlier setup",
                                      detail: "Approve once with your passkey, and they know you by it.",
                                      action: "Approve…", fix: .claim))
        }
        if let linking = linkToHub(notOnHub) { found.append(linking) }
        for signedOut in overview.signedOut where signedOut.place.owner {
            let login = signedOut.login
            let account = login.email ?? login.account.label
            found.append(HubProblem(
                id: "signed-out.\(signedOut.id)", symbol: "person.crop.circle.badge.exclamationmark",
                title: "\(ModelCatalog.providerName(login.provider)) · \(account) is signed out",
                detail: "Sessions on \(signedOut.place.name) can’t use this login until someone signs in again.",
                action: "Sign In…", fix: .signIn(loginId: login.id)))
        }
        let behind = HerderVersionsSection.behind(machines, latest: latest).filter { $0.machine.herderVersion != nil }
        if let newest = behind.first?.newest {
            let versions = Set(behind.compactMap { $0.machine.herderVersion })
            let names = Directory.list(behind.map { $0.machine.name })
            let run = behind.count == 1 ? "runs" : "run"
            found.append(HubProblem(
                id: "herder-update", suggestion: true, symbol: "arrow.up",
                title: "herder \(newest) is out",
                detail: versions.count == 1 ? "\(names) \(run) \(versions.first ?? "")." : "\(names) \(run) an older herder.",
                action: behind.count == 1 ? "Update" : "Update All \(behind.count)",
                fix: .updateHerder(behind.map { $0.machine.hostId })))
        }
        let clis = overview.updatable
        if !clis.isEmpty {
            let providers = Directory.list(Array(Set(clis.map { ModelCatalog.providerName($0.provider) })).sorted())
            let hosts = Directory.list(Array(Set(clis.map(\.machine))).sorted())
            let names = Set(clis.map(\.provider)).count
            found.append(HubProblem(
                id: "cli-updates", suggestion: true, symbol: "arrow.down.circle",
                title: "\(providers) \(clis.count == 1 ? "has an update" : names == 1 ? "has updates" : "have updates")",
                detail: "On \(hosts).", action: clis.count == 1 ? "Update" : "Update All", fix: .updateCLIs))
        }
        return found
    }

    /// Machines of yours not on your hub: Link puts those whose herder can take it on it; the
    /// others are updated first.
    static func linkToHub(_ machines: [Machine]) -> HubProblem? {
        guard !machines.isEmpty else { return nil }
        let ready = machines.filter { Fleet.canLink($0) }
        let old = machines.filter { !Fleet.canLink($0) }
        let oldNames = Directory.list(old.map(\.name))
        let title = machines.count == 1 ? "1 machine isn’t on your hub" : "\(machines.count) machines aren’t on your hub"
        guard !ready.isEmpty else {
            return HubProblem(id: "not-on-hub", symbol: "externaldrive.badge.exclamationmark", title: title,
                              detail: "Update herder on \(oldNames) first, then link \(old.count == 1 ? "it" : "them").",
                              action: old.count == 1 ? "Update" : "Update All \(old.count)",
                              fix: .updateHerder(old.map(\.hostId)))
        }
        var detail = "Your other devices don’t get \(machines.count == 1 ? "it" : "them") on their own."
        if !old.isEmpty { detail += " Update herder on \(oldNames) first." }
        return HubProblem(id: "not-on-hub", symbol: "externaldrive.badge.exclamationmark", title: title,
                          detail: detail, action: "Link", fix: .linkToHub(ready.map(\.hostId)))
    }

    /// How the owner's devices reach home from outside: the router's VPN, one config each.
    static let routerVpn = "Away from home, herder connects through your router’s VPN. "
        + "Scan the QR code your router shows for this device."

    /// The owner's machines work only at home (`FleetReach.onlyAtHome`): Scan QR Code… imports
    /// the config the router's VPN shows for this device; herder's own VPN on the hub is one
    /// step in (`RemoteAccessSetupSheet`).
    static func onlyAtHome(_ reach: FleetReach) -> HubProblem? {
        guard reach.onlyAtHome, let hub = reach.hub.hostId else { return nil }
        return HubProblem(id: "only-at-home", symbol: "house", title: "Your machines work only at home",
                          detail: routerVpn, action: "Scan QR Code…", fix: .setUpRemoteAccess(hub))
    }

    /// The reach of the first connected hub you own, from what it last said of its remote
    /// access; nil until it said.
    @MainActor static func ownHubReach(fleet: Fleet) -> FleetReach? {
        let machines = fleet.machines
        guard let hub = machines.first(where: { $0.isHub && $0.role == .owner && $0.connection == .connected }),
              let offer = fleet.remoteOffers[hub.hostId] else { return nil }
        var options = RemoteOptions(hub: hub.hostId, owner: true, tunnels: fleet.wireGuardTunnels())
        options.read(offer)
        let seen = RemoteSightings.decode(UserDefaults.standard.string(forKey: RemoteSightings.key) ?? "")
        return FleetReach(machines: machines, hub: hub.hostId, interfaces: NetworkInterface.current(), seen: seen,
                          options: options)
    }

    @MainActor static func found(fleet: Fleet, directory: Directory?) -> [HubProblem] {
        var problems = Self.found(machines: fleet.machines, overview: ProvidersOverview(fleet: fleet),
                                  unclaimed: fleet.hasUnclaimed, directory: directory,
                                  latest: HerderRelease.shared.newest(), notOnHub: fleet.notOnHub)
        if let reach = ownHubReach(fleet: fleet), let problem = onlyAtHome(reach) { problems.insert(problem, at: 0) }
        if let app = AppUpdate.shared?.found { problems.append(appUpdate(app)) }
        #if os(macOS)
        if let terminal = terminalInstall(fleet: fleet) { problems.append(terminal) }
        #endif
        return problems
    }

    #if os(macOS)
    /// This Mac's daemon installed from Terminal, which the app's updates don't reach, in the
    /// direct-download app: Switch lets the app run it. The herder update row still updates it
    /// where it is.
    @MainActor static func terminalInstall(fleet: Fleet) -> HubProblem? {
        guard ThisMacAgent.bundled, ThisMacAgent.shared.terminalInstall,
              let host = MachineRow.thisMac(fleet.machines.filter { !$0.isHub }, names: MachineRow.localNames,
                                            gateway: fleet.client.gateway())
        else { return nil }
        let version = fleet.machines.first { $0.hostId == host }?.herderVersion
        if ThisMacAgent.shared.waiting {
            return HubProblem(id: "herder-this-mac", suggestion: true, symbol: "desktopcomputer",
                              title: "herder on this Mac", detail: SwitchToAppRow.waitingHint,
                              action: "Switch Now…", fix: .switchToAppNow(host))
        }
        return HubProblem(id: "herder-this-mac", suggestion: true, symbol: "desktopcomputer",
                          title: "herder on this Mac", detail: SwitchToAppRow.question(version),
                          action: "Switch", fix: .switchToApp(host))
    }
    #endif

    /// A newer herder app for this Mac, which the direct download updates itself to. Said as
    /// the app on this Mac, as "herder 0.21.0 is out" is herder on the machines.
    static func appUpdate(_ app: AppUpdate.Found) -> HubProblem {
        let current = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        let detail = app.ready ? "Downloaded. The app restarts to finish."
            : current.map { "The app on this Mac is \($0)." } ?? "The app on this Mac."
        return HubProblem(id: "app-update", suggestion: true, symbol: "desktopcomputer",
                          title: "herder \(app.version) for this Mac", detail: detail,
                          action: app.ready ? "Restart to Update" : "Update", fix: .updateApp)
    }

    /// The Hub header's line: "2 need you", or "Everything is set up" with nothing to fix.
    static func status(_ problems: [HubProblem]) -> String {
        switch problems.needingYou.count {
        case 0: "Everything is set up"
        case 1: "1 needs you"
        case let count: "\(count) need you"
        }
    }
}

/// Hub's pane on the Mac and iPad: its header, with what needs you counted in its line and
/// its one Add, over the page. A view of its own, so only it draws again as
/// the machines change.
struct HubPane: View {
    let fleet: Fleet
    let people: FleetPeople
    @Binding var sheet: AppSheet?
    let switcher: Switcher
    @Environment(\.pages) private var pages

    var body: some View {
        let machines = fleet.machines
        let directory = people.directory(machines)
        let problems = HubProblem.found(fleet: fleet, directory: directory)
        Pane(fleet: fleet, title: "Hub", status: HubProblem.status(problems), switcher: switcher) {
            HubView(fleet: fleet, people: people, sheet: $sheet)
                #if os(macOS)
                // A daemon installed from Terminal since the app started offers Switch.
                .task { ThisMacAgent.shared.refresh() }
                #endif
        } actions: {
            // Skills has no row in the sidebar: the library is the workspace's, set up here.
            HeaderButton(symbol: "book.closed") { pages.open(.skills) }
                .help("Skills")
                .accessibilityLabel("Skills")
                .accessibilityIdentifier("skills-link")
            AddMenu(canShare: fleet.canShare, choices: AddChoice.offered(fleet.machines), inHeader: true) { sheet = $0 }
        }
    }
}

/// Hub: how your herder is put together. In order: what needs you, each with its fix
/// (hidden when nothing does); the hub and the machines that sync to it, then the other
/// machines; how they are reached from outside home; updates, when there are any; your devices; and the people. On iPhone, the
/// way to Skills, Providers and Integrations comes before the machines.
// screen: hub
struct HubView: View {
    let fleet: Fleet
    let people: FleetPeople
    @Binding var sheet: AppSheet?
    /// Leads to Skills and Providers, where they have no section of their own,
    /// and says at the top that everything is set up, when it is.
    var showsSections = false
    @Environment(\.pages) private var pages
    @Environment(\.signPasskey) private var sign
    @State private var linking = false
    @State private var linkError: String?
    /// The hub whose herder's VPN Needs you's “Or run herder’s own VPN on the hub…” sets up, or whose router's VPN it imports.
    @State private var settingUp: HostId?
    /// Switch Now's confirmation (`ThisMacAgent.switchingNow`).
    @State private var switchingNow: DestructiveAction?

    var body: some View {
        let machines = fleet.machines
        let directory = people.directory(machines)
        let problems = HubProblem.found(fleet: fleet, directory: directory)
        ScrollView {
            VStack(alignment: .leading, spacing: Space.p32) {
                // Needs you says its own count; only "Everything is set up" is worth a line.
                if showsSections, problems.needingYou.isEmpty {
                    Text(HubProblem.status(problems))
                        .font(Theme.body).foregroundStyle(Theme.secondary)
                }
                // A device with no machines shows Welcome instead.
                if !problems.needingYou.isEmpty {
                    NeedsYouSection(problems: problems.needingYou, fix: fix)
                }
                if let linkError {
                    Callout(.danger, title: "Couldn’t put every machine on your hub", message: linkError)
                }
                // Skills, Providers and Integrations come first: on iPhone they have no tab.
                if showsSections {
                    VStack(alignment: .leading, spacing: Space.p8) {
                        SectionHeader("Workspace")
                        WorkspaceLinks(fleet: fleet, sheet: $sheet)
                    }
                }
                MachinesView(fleet: fleet, sheet: $sheet)
                // Each hub has its own remote access: one hub's as before, several a line each.
                let hubs = machines.filter(\.isHub).map(\.hostId)
                if hubs.count > 1 {
                    HubsRemoteAccessSection(fleet: fleet, hubs: hubs)
                } else {
                    let hub = hubs.first
                    RemoteAccessReader(fleet: fleet, hub: hub) { access, _ in
                        RemoteAccessSection(access: access) { pages.open(.remoteAccess(hub)) }
                    }
                }
                if !problems.updates.isEmpty {
                    UpdatesSection(updates: problems.updates, fix: fix)
                }
                if let directory {
                    if !directory.devices.isEmpty {
                        DevicesSection(devices: directory.devices) { pages.open(.you) }
                    }
                    PeopleSection(fleet: fleet, people: people, directory: directory, sheet: $sheet)
                } else if !people.failures.isEmpty {
                    Callout(.warning, title: "Couldn’t list your devices and people",
                            message: people.failures.values.sorted().joined(separator: "\n"))
                }
            }
            .pageColumn(width: .infinity)
        }
        .background(.ground)
        .refreshable {
            fleet.wake()
            await people.reload(fleet.machines)
        }
        // Where each machine of yours backs up, for the machines not on your hub.
        .task(id: Self.linkable(machines)) { await fleet.refreshHubLogins(on: Self.linkable(machines)) }
        .sheet(isPresented: Binding(get: { settingUp != nil }, set: { if !$0 { settingUp = nil } })) {
            if let settingUp { RemoteAccessSetupSheet(fleet: fleet, hub: settingUp) }
        }
        .destructiveConfirmation($switchingNow)
        .navigationTitle("Hub")
        .toolbar {
            #if os(iOS)
            ActivityToolbarButton(fleet: fleet) { sheet = .activity }
            AddMenu(canShare: fleet.canShare, choices: AddChoice.offered(fleet.machines)) { sheet = $0 }
            #endif
        }
    }

    private func fix(_ fix: HubProblem.Fix) {
        switch fix {
        case .updateHerder(let hosts): for host in hosts { fleet.updateHerder(on: host, when: .idle) }
        case .updateCLIs: fleet.update(ProvidersOverview(fleet: fleet).updatable)
        case .updateApp: AppUpdate.shared?.update()
        case .signIn(let loginId): pages.open(.account(loginId: loginId))
        case .claim: fleet.offerClaim(in: $sheet)
        case .linkToHub(let hosts): link(hosts)
        case .setUpRemoteAccess(let hub): settingUp = hub
        case .switchToApp(let host):
            // This Mac's page shows the switch going, and then offers the herder command.
            pages.open(.machine(host))
            #if os(macOS)
            ThisMacAgent.shared.switchWhenIdle(fleet: fleet, host: host)
            #endif
        case .switchToAppNow(let host):
            #if os(macOS)
            switchingNow = ThisMacAgent.shared.switchingNow(fleet: fleet, host: host)
            #else
            _ = host
            #endif
        }
    }

    /// The machines of yours that could be off your hub: connected and not hubs.
    private static func linkable(_ machines: [Machine]) -> [HostId] {
        machines.filter { $0.role == .owner && $0.connection == .connected && !$0.isHub }.map(\.hostId)
    }

    /// Puts `hosts` on your hub, with your passkey once for all.
    private func link(_ hosts: [HostId]) {
        guard !linking else { return }
        let (fleet, people, sign) = (fleet, people, sign)
        let devices = people.directory(fleet.machines)?.devices ?? []
        linking = true
        linkError = nil
        Task {
            do {
                try await fleet.linkToHub(hosts, devices: devices, people: people, sign: sign)
            } catch is CancellationError {
            } catch {
                linkError = describe(error)
            }
            linking = false
        }
    }
}

/// What Hub's one Add adds, asked in plain words: a device of yours, which signs in as you to
/// every machine, or a machine that runs agents; on a Mac that runs none yet, this Mac.
enum AddChoice: CaseIterable {
    case device, machine, thisMac

    var title: String {
        switch self {
        case .device: "A device of yours"
        case .machine: "A machine"
        case .thisMac: "This Mac"
        }
    }

    var detail: String {
        switch self {
        case .device: "iPhone, iPad or Mac: signs in as you to every machine"
        case .machine: "A computer or server that runs agents"
        case .thisMac: "Run agents on this Mac too"
        }
    }

    var symbol: String {
        switch self {
        case .device: "laptopcomputer.and.iphone"
        case .machine: "server.rack"
        case .thisMac: "desktopcomputer"
        }
    }

    /// The sheet it opens: waiting for the new device, or Add a machine, on This Mac for this one.
    var sheet: AppSheet {
        switch self {
        case .device: .addDevice
        case .machine: .addMachine()
        case .thisMac: .addMachine(.thisMac)
        }
    }

    var identifier: String {
        switch self {
        case .device: "add-device"
        case .machine: "add-machine"
        case .thisMac: "add-this-mac"
        }
    }

    /// What Add offers: This Mac only on a Mac none of `machines` runs on.
    static func offered(_ machines: [Machine], localNames: Set<String> = MachineRow.localNames) -> [AddChoice] {
        #if os(macOS)
        MachineRow.thisMac(machines, names: localNames) == nil ? allCases : [.device, .machine]
        #else
        [.device, .machine]
        #endif
    }
}

/// Hub's Add, in its header on the Mac and iPad and its toolbar on iPhone: a menu of the two
/// `AddChoice`s. A device of yours is greyed while this device has no machine to share.
struct AddMenu: View {
    let canShare: Bool
    /// What it offers (`AddChoice.offered`).
    var choices: [AddChoice] = [.device, .machine]
    /// In a pane's header, as its prominent button; else the toolbar's own look.
    var inHeader = false
    let add: (AppSheet) -> Void
    @Environment(\.compactActions) private var compact

    var body: some View {
        Menu {
            ForEach(choices, id: \.self) { choice in
                Button { add(choice.sheet) } label: {
                    Label {
                        Text(choice.title)
                        Text(choice.detail)
                    } icon: {
                        Image(systemName: choice.symbol)
                    }
                }
                .disabled(choice == .device && !canShare)
                .accessibilityIdentifier(choice.identifier)
            }
        } label: {
            if inHeader && compact {
                HeaderLabel(symbol: "plus")
            } else {
                Label("Add", systemImage: "plus")
            }
        }
        .modifier(AddMenuStyle(inHeader: inHeader, compact: compact))
        .help("Add a device of yours or a machine")
        .accessibilityIdentifier("add")
    }
}

/// A pane header's Add: a primary button that opens the menu, as `PaneButton` draws one; in a
/// narrow header, its glyph alone.
private struct AddMenuStyle: ViewModifier {
    let inHeader: Bool
    let compact: Bool

    func body(content: Content) -> some View {
        if inHeader && compact {
            content.modifier(HeaderMenuStyle())
        } else if inHeader {
            content
                .menuStyle(.button)
                .buttonStyle(HerderButtonStyle(.primary))
                .menuIndicator(.hidden)
                .fixedSize()
        } else {
            content
        }
    }
}

/// The top of Hub: each thing that needs you, a row with the button that fixes it.
// screen: needs-you
struct NeedsYouSection: View {
    let problems: [HubProblem]
    let fix: (HubProblem.Fix) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader("Needs you", count: problems.count)
            SettingsGroup {
                ForEach(Array(problems.enumerated()), id: \.element.id) { index, problem in
                    if index > 0 { RowDivider() }
                    NeedsYouCard(problem: problem) { fix(problem.fix) }
                }
            }
        }
        .accessibilityIdentifier("setup-needs-you")
    }
}

/// One thing that needs you: its glyph in the attention colour, what happened and what to do,
/// and its fix, beside it where there is room and under it where there is not.
struct NeedsYouCard: View {
    let problem: HubProblem
    let action: () -> Void

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(alignment: .center, spacing: Space.p12) {
                mark
                text
                Spacer(minLength: Space.p12)
                button
            }
            HStack(alignment: .top, spacing: Space.p12) {
                mark
                VStack(alignment: .leading, spacing: Space.p8) {
                    text
                    button
                }
                Spacer(minLength: 0)
            }
        }
        .padding(.horizontal, Theme.cellPadding)
        .padding(.vertical, Space.p12)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("needs-you-\(problem.id)")
    }

    /// Its glyph, in the attention colour: the one mark of colour on the row.
    private var mark: some View {
        Image(systemName: problem.symbol)
            .font(.callout.weight(.semibold))
            .foregroundStyle(Theme.attention)
            .frame(width: 20)
    }

    private var text: some View {
        VStack(alignment: .leading, spacing: Space.p2) {
            // Names such as "trash-can-01" stay whole when the line wraps.
            Text(problem.title.unbroken).font(Theme.label).foregroundStyle(Theme.text)
                .fixedSize(horizontal: false, vertical: true)
            Text(problem.detail.unbroken).font(Theme.meta).foregroundStyle(Theme.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private var button: some View {
        Button(problem.action, action: action)
            .buttonStyle(.secondary)
            .controlSize(.small)
            .fixedSize()
    }
}

/// The updates that are out, a quiet row each with its button: a newer herder, newer provider
/// CLIs, and in the direct-download Mac app a newer app for this Mac. Nothing here needs you.
// screen: updates
struct UpdatesSection: View {
    let updates: [HubProblem]
    let fix: (HubProblem.Fix) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader("Updates", count: updates.count)
            SettingsGroup {
                ForEach(Array(updates.enumerated()), id: \.element.id) { index, update in
                    if index > 0 { RowDivider() }
                    DataRow(title: update.title, subtitle: update.detail) {
                        Button(update.action) { fix(update.fix) }
                            .buttonStyle(.secondary)
                            .controlSize(.small)
                    }
                    .accessibilityElement(children: .contain)
                    .accessibilityIdentifier("update-\(update.id)")
                }
            }
        }
        .accessibilityIdentifier("setup-updates")
    }
}

/// Your devices: a row per Mac, iPhone and terminal signed in as you, this one marked, each
/// with how many machines it is on. A row opens You, where a device is signed out.
// screen: devices
struct DevicesSection: View {
    let devices: [Directory.Device]
    let open: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader("Your devices", count: devices.count)
            SettingsGroup {
                ForEach(Array(devices.enumerated()), id: \.element.id) { index, device in
                    if index > 0 { RowDivider() }
                    DataRow(title: YouSections.name(device), subtitle: Self.summary(device), open: open) {
                        Image(systemName: device.symbol).foregroundStyle(Theme.secondary).frame(width: 20)
                    } accessories: {
                        if device.current { ScopeTag(.device) }
                    }
                    .accessibilityIdentifier("setup-device-\(device.id)")
                }
            }
        }
    }

    /// "On 3 machines"; a terminal is signed in to the one it runs on.
    nonisolated static func summary(_ device: Directory.Device) -> String {
        device.kind == .terminal ? "Signed in with herder login" : device.reach
    }
}

/// Skills and Providers on iPhone, where they have no tab of their own.
private struct WorkspaceLinks: View {
    let fleet: Fleet
    @Binding var sheet: AppSheet?
    @Environment(\.pages) private var pages

    var body: some View {
        SettingsGroup {
            NavigationLink { SkillsView(fleet: fleet, sheet: $sheet) } label: {
                link("Skills", symbol: "book.closed", summary: Self.skills(SkillLibrary(fleet.machines).skills.count))
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("skills-link")
            RowDivider()
            NavigationLink { ProvidersView(fleet: fleet, sheet: $sheet) } label: {
                let gaps = SetUpGaps(ProviderAccounts(machines: fleet.machines))
                link("Providers", symbol: "person.2", summary: gaps.isEmpty ? "Accounts, plan limits, usage and CLIs" : gaps.title)
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("providers-link")
            if fleet.showsIntegrations {
                RowDivider()
                Button { pages.open(.integrations) } label: {
                    link("Integrations", symbol: Switcher.integrationsSymbol, summary: "Connected services and web artifacts")
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("integrations-link")
            }
        }
    }

    private static func skills(_ count: Int) -> String {
        count == 1 ? "1 skill in the library" : "\(count) skills in the library"
    }

    /// A link's row, as `DataRow` draws one that opens.
    private func link(_ title: String, symbol: String, summary: String) -> some View {
        HStack(spacing: Space.p12) {
            Image(systemName: symbol).foregroundStyle(Theme.secondary).frame(width: 20)
            VStack(alignment: .leading, spacing: Space.p2) {
                Text(title).font(Theme.label).foregroundStyle(Theme.text)
                Text(summary).font(Theme.meta).foregroundStyle(Theme.secondary).lineLimit(1)
            }
            Spacer(minLength: Space.p8)
            Image(systemName: "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(Theme.tertiary)
        }
        .padding(.horizontal, Theme.cellPadding)
        .padding(.vertical, Space.p8)
        .frame(minHeight: Theme.tallRowHeight)
        .contentShape(.rect)
    }
}
