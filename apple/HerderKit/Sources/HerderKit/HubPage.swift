import Herder
import SwiftUI

/// A hub's page: how current its copy of each host is, with their sessions, and who is on it;
/// for its owners a Secrets tab (`HubSecretsTab`). A Logins tab lists the provider logins in the
/// CLIProxyAPI next to the hub, and adds and removes them; a Usage tab what each of them was
/// used for on every machine. Its web artifacts are set up from Integrations (`WebArtifactsPage`).
// screen: hub-page
struct HubPage: View {
    let fleet: Fleet
    let hub: HostId
    @Environment(\.pages) private var pages
    @State private var tab = Tab.overview
    @State private var secrets: HubSecrets
    @State private var logins: HubLogins
    @State private var usage: HubUsage
    @State private var adding: LoginAdder?
    /// The removal or deletion being asked about.
    @State private var confirming: DestructiveAction?

    enum Tab: Hashable {
        case overview, secrets, logins, usage
    }

    init(fleet: Fleet, hub: HostId, tab: Tab = .overview) {
        self.fleet = fleet
        self.hub = hub
        _tab = State(initialValue: tab)
        _secrets = State(initialValue: HubSecrets(fleet: fleet, hub: hub))
        _logins = State(initialValue: HubLogins(fleet: fleet, hub: hub))
        _usage = State(initialValue: HubUsage(fleet: fleet, hub: hub))
    }

    /// The page with `secrets`, `logins` and `usage` in place of the hub's, for previews and
    /// tests.
    init(fleet: Fleet, hub: HostId, tab: Tab, secrets: HubSecrets, logins: HubLogins, usage: HubUsage? = nil) {
        self.fleet = fleet
        self.hub = hub
        _tab = State(initialValue: tab)
        _secrets = State(initialValue: secrets)
        _logins = State(initialValue: logins)
        _usage = State(initialValue: usage ?? HubUsage(fleet: fleet, hub: hub))
    }

    var body: some View {
        let machine = fleet.liveMachines.first { $0.hostId == hub }
        let stats = machine.flatMap { HubStats(machine: $0, sessions: fleet.sessions) }
        let owned = stats?.owned == true
        let name = machine?.name ?? ""
        // The status sentence leads with the connection, so no chip repeats it.
        DetailPage(title: machine?.name ?? "Hub", status: stats?.status ?? "") {
            if tab == .secrets {
                IconButton(symbol: "arrow.clockwise", help: "Reload") { Task { await secrets.reload() } }
            } else if tab == .logins {
                IconButton(symbol: "arrow.clockwise", help: "Reload") { Task { await logins.reload() } }
            } else if tab == .usage {
                IconButton(symbol: "arrow.clockwise", help: "Reload") {
                    Task {
                        await logins.reload()
                        await usage.reload()
                    }
                }
            }
            IconButton(symbol: "gearshape", help: "Machine settings") { pages.open(.machine(hub)) }
        } content: {
            if owned {
                Picker("View", selection: $tab) {
                    Text("Overview").tag(Tab.overview)
                    Text("Secrets").tag(Tab.secrets)
                    Text("Logins").tag(Tab.logins)
                    Text("Usage").tag(Tab.usage)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
                .accessibilityIdentifier("hub-tabs")
            }
            if owned && tab == .logins {
                ProviderLoginsSection(logins: logins, hub: name, owner: owned,
                                      add: { adding = LoginAdder(logins: logins) },
                                      signInAgain: { adding = LoginAdder(logins: logins, again: $0) },
                                      remove: { confirming = removal(of: $0, hub: name) })
            } else if owned && tab == .usage {
                HubUsageSection(usage: usage, logins: logins, hub: name,
                                hostNames: Dictionary((machine?.hosts ?? []).map { ($0.hostId, $0.hostName) }) { a, _ in a })
            } else if owned && tab == .secrets {
                HubSecretsTab(secrets: secrets, hub: machine)
            } else if let stats {
                HubOverview(fleet: fleet, hub: stats)
                JobsLink(hub: hub)
                // This hub's own remote access: each hub of a fleet has its own.
                if owned {
                    RemoteAccessReader(fleet: fleet, hub: hub) { access, _ in
                        RemoteAccessSection(access: access) { pages.open(.remoteAccess(hub)) }
                    }
                }
                if let machine, machine.connection == .connected {
                    PeopleLink(hostId: machine.hostId)
                }
            }
        }
        .task(id: tab) {
            switch tab {
            case .secrets: await secrets.reload()
            case .logins, .usage: await logins.reload()
            case .overview: break
            }
        }
        .sheet(item: Binding(get: { adding.map(AdderItem.init) }, set: { if $0 == nil { adding = nil } })) { item in
            AddProviderLoginSheet(adder: item.adder, hub: name)
        }
        .destructiveConfirmation($confirming)
    }

    /// What deleting one of the hub's logins asks first, the same as from the Providers list,
    /// naming it as the list of `among` does, never by its file.
    static func removal(of login: ProviderLogin, among: [ProviderLogin] = [], hub: String,
                        perform: @escaping @MainActor () async -> String?) -> DestructiveAction {
        let name = HubLogins.title(login, among: among)
        return .hubLogin(login.email ?? name, label: name,
                         provider: ModelCatalog.providerName(login.provider), hub: hub, perform: perform)
    }

    /// Runs `action` for a confirmation: nil once done, else why it was refused.
    private func attempt(_ action: () async throws -> Void) async -> String? {
        do {
            try await action()
            return nil
        } catch {
            return describe(error)
        }
    }

    /// What deleting `login` from the hub named `hub` asks first.
    private func removal(of login: ProviderLogin, hub: String) -> DestructiveAction {
        Self.removal(of: login, among: logins.logins, hub: hub) { await attempt { try await logins.remove(login) } }
    }
}

/// The login being added, as a sheet item.
private struct AdderItem: Identifiable {
    let adder: LoginAdder
    var id: ObjectIdentifier { ObjectIdentifier(adder) }
}

/// A hub's overview: a row per machine that backs up to it, with how current the hub's copy
/// of it is, and the hub's sessions and size above them.
struct HubOverview: View {
    let fleet: Fleet
    let hub: HubStats
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var sizeClass
    #endif

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader(title: "Machines", count: hub.hosts.count) {
                Text(summary).font(Theme.meta.monospacedDigit()).foregroundStyle(Theme.tertiary)
                    .help(Self.breakdown(hub.byState))
            }
            if hub.hosts.isEmpty {
                EmptyState(symbol: "externaldrive", title: "No machine backs up here yet",
                           message: "Turn on Backup on a machine’s page to keep its sessions on this hub.")
                    .surface()
            } else {
                SortableTable("hub.hosts", rows: hub.hosts, sortedBy: TableSort(column: "Machine"), columns: columns)
            }
        }
    }

    /// "7 sessions · 245 MB".
    private var summary: String {
        [hub.sessions == 1 ? "1 session" : "\(hub.sessions) sessions", hub.size].compactMap(\.self).joined(separator: " · ")
    }

    private var compact: Bool {
        #if os(iOS)
        sizeClass == .compact
        #else
        false
        #endif
    }

    private var columns: [SortableColumn<HubStats.Host>] {
        let now = hub.now
        var columns: [SortableColumn<HubStats.Host>] = [
            SortableColumn("Machine", value: \.name) { host in
                HStack(spacing: Space.p8) {
                    Text(host.name).font(Theme.label).foregroundStyle(Theme.text).lineLimit(1)
                    if !host.online { Badge("Offline", tone: .neutral, dot: true) }
                }
            },
            SortableColumn("Backed up", width: compact ? nil : 220, value: { $0.freshness.behind(now: now) }) { host in
                FreshnessCell(host: host, now: now)
            },
        ]
        if !compact {
            columns.append(SortableColumn("Sessions", width: 80, alignment: .trailing, value: \.sessions) { host in
                Text("\(host.sessions)").font(Theme.body.monospacedDigit()).foregroundStyle(Theme.text)
            })
            // An empty column says nothing: it shows once a machine has a project.
            if hub.hosts.contains(where: { !$0.topProjects.isEmpty }) {
                columns.append(SortableColumn("Busiest projects") { host in
                    Text(host.topProjects.map(\.name).joined(separator: ", "))
                        .font(Theme.meta).foregroundStyle(Theme.secondary).lineLimit(1)
                })
            }
        }
        return columns
    }

    /// "3 running · 1 needs you · 49 idle": the sessions' states, on hover over their count.
    nonisolated static func breakdown(_ byState: [SessionState: Int]) -> String {
        let order: [SessionState] = [.running, .needsYou, .waiting, .idle, .done, .error, .moved, .archived]
        return order.compactMap { state in byState[state].map { "\($0) \(state.label.lowercased())" } }
            .joined(separator: " · ")
    }
}

/// How current the hub's copy of a machine is: "Caught up" with its last batch, or "6 h behind"
/// with a "Why?" that explains it.
private struct FreshnessCell: View {
    let host: HubStats.Host
    let now: Date
    @State private var explaining = false

    var body: some View {
        HStack(spacing: Space.p6) {
            if let why = host.freshness.why(host: host.name, now: now) {
                Badge(host.freshness.label(now: now), tone: .warning, dot: true)
                Button("Why?") { explaining.toggle() }
                    .buttonStyle(.ghost)
                    .controlSize(.small)
                    .accessibilityIdentifier("freshness-why-\(host.id)")
                    .popover(isPresented: $explaining) {
                        Text(why)
                            .font(Theme.body)
                            .foregroundStyle(Theme.text)
                            .fixedSize(horizontal: false, vertical: true)
                            .frame(width: 300, alignment: .leading)
                            .padding(Space.p16)
                            .presentationCompactAdaptation(.popover)
                    }
            } else {
                Badge(host.freshness.label(now: now), tone: .success, dot: true)
                if let last = host.lastBatch ?? { if case .caughtUp(let last) = host.freshness { last } else { nil } }() {
                    RelativeTime(date: last).font(Theme.meta).foregroundStyle(Theme.tertiary).lineLimit(1)
                }
            }
        }
    }
}

/// The hub's Jobs, one step in from its overview, for its owners and members alike.
struct JobsLink: View {
    let hub: HostId
    @Environment(\.pages) private var pages

    var body: some View {
        SettingsList(title: "Jobs") {
            SummaryRow(title: "Jobs", summary: "Prompts the hub runs on a schedule, on your machines") {
                pages.open(.jobs(hub))
            } leading: {
                Image(systemName: "alarm").foregroundStyle(Theme.secondary).frame(width: 20)
            } accessory: {
                EmptyView()
            }
        }
        .accessibilityIdentifier("hub-jobs")
    }
}
