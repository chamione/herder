import AuthenticationServices
import Herder
import SwiftUI

/// What is wrong on a machine that its page can fix: what it lacks to get a project's code,
/// the accounts signed out there, each with the sessions it holds up, and the provider CLIs
/// herder can update there now.
struct MachineAttention: Equatable {
    struct SignedOut: Equatable, Identifiable {
        let account: Account
        /// Its sessions there waiting for it to sign in again.
        let waiting: Int
        let since: Date?

        var id: AccountId { account.accountId }
    }

    let needs: [HostNeed]
    let signedOut: [SignedOut]
    let updates: [ProviderVersions.Cell]
    /// The machine's own accounts its hub already provides (`Account.providedByHub`): its
    /// endpoint on the hub's own proxy, and its logins of an email the hub has a login of.
    let providedByHub: [Account]

    init(machine: Machine, versions: ProviderVersions) {
        needs = machine.needs
        signedOut = machine.accounts.compactMap { account in
            guard let since = account.needsLogin else { return nil }
            let waiting = machine.sessions.filter { $0.accountId == account.accountId && $0.status == .needsLogin }.count
            return SignedOut(account: account, waiting: waiting, since: Timestamp.date(since))
        }
        updates = versions.updatable.filter { $0.hostId == machine.hostId }
        providedByHub = machine.accounts.filter { $0.providedByHub != nil }
    }

    var isEmpty: Bool { needs.isEmpty && signedOut.isEmpty && updates.isEmpty && providedByHub.isEmpty }

    /// "trash-can-01 has 3 accounts your hub already provides".
    static func providedTitle(_ count: Int, machine: String) -> String {
        let accounts = count == 1 ? "1 account" : "\(count) accounts"
        return "\(machine) has \(accounts) your hub already provides"
    }

    /// The accounts the hub provides, as the user knows them: "ops@acme.com, Hub proxy". An
    /// endpoint the hub provides is the hub's own proxy.
    var providedNames: String {
        providedByHub.map { $0.email ?? ($0.endpoint != nil ? "Hub proxy" : $0.label) }
            .joined(separator: ", ")
    }

    /// What the confirmation says of the hub's own proxy, when the machine has it as an
    /// account of its own: it is replaced by Hub, the account the machine has on that proxy.
    var replacedByHub: [String] {
        providedByHub.contains { $0.endpoint != nil } ? ["Hub proxy is replaced by Hub, the same proxy with nothing to set up."] : []
    }

    /// "2 CLI updates".
    var updatesTitle: String { updates.count == 1 ? "1 CLI update" : "\(updates.count) CLI updates" }

    /// "Claude 2.1.9 → 2.1.20 · Codex 0.44.0 → 0.46.0".
    var updatesDetail: String {
        updates.map { cell in
            [ModelCatalog.providerName(cell.provider), cell.version, cell.available.map { "→ \($0)" }]
                .compactMap(\.self).joined(separator: " ")
        }
        .joined(separator: " · ")
    }

    /// "Update", "Update both", "Update all".
    var updateTitle: String {
        switch updates.count {
        case 1: "Update"
        case 2: "Update both"
        default: "Update all"
        }
    }

    /// "2 sessions waiting · since 14m ago".
    static func detail(_ signedOut: SignedOut, now: Date) -> String {
        let waiting: String? = switch signedOut.waiting {
        case 0: nil
        case 1: "1 session waiting"
        default: "\(signedOut.waiting) sessions waiting"
        }
        let since = signedOut.since.map { "since \(Timestamp.age($0, now: now)) ago" }
        return [waiting, since].compactMap(\.self).joined(separator: " · ")
    }
}

/// A machine's page: what needs fixing there first, then its accounts, provider CLIs, MCP
/// servers, turn limit, backup, hub work, secrets, people, public addresses and connection, its identifiers, and forgetting it. Each section
/// is its own view below, listed once in `body`.
// screen: machine-page
struct MachinePage: View {
    let fleet: Fleet
    let hostId: HostId
    @Binding var sheet: AppSheet?
    @Environment(\.pages) private var pages
    @State private var name = ""
    @State private var newAddress = ""
    @State private var addingAccount = false
    @State private var setup: ProvidersView.Setup?
    /// The accounts its other machines have that it lacks are listed.
    @State private var showingOthers = false
    @State private var confirming: DestructiveAction?
    @State private var showingAddresses = false
    @State private var error: String?
    @State private var saves = Autosave()
    @FocusState private var editingName: Bool
    /// The address a Connect is switching to, until it answers or fails.
    @State private var connecting: String?
    /// The address the last Connect failed on, and why.
    @State private var connectFailure: AddressStatus.Failure?
    /// The tunnel address whose proxy headers a sheet sets.
    @State private var headers: HeaderTarget?
    /// The tunnel address a browser sign-in to its login proxy is under way for.
    @State private var signingIn: String?
    @Environment(\.webAuthenticationSession) private var webAuthenticationSession

    var body: some View {
        let machine = fleet.machines.first { $0.hostId == hostId }
        DetailPage(title: machine?.name ?? "Machine", chip: machine.map { Self.chip($0, among: fleet.machines) }, status: machine.map(status) ?? "") {
            if let machine {
                let runsSessions = machine.hosts.isEmpty
                if runsSessions { attention(machine) }
                if runsSessions {
                    accounts(machine).detailSection("Accounts")
                    clis(machine)
                    McpMachineSettings(fleet: fleet, machine: machine).detailSection("MCP servers")
                }
                if runsSessions, let resources = machine.resources {
                    capacity(machine, resources).detailSection("Capacity")
                }
                if runsSessions && machine.role == .owner && machine.connection == .connected {
                    BackupSection(fleet: fleet, machine: machine, sheet: $sheet).detailSection("Backup")
                    HubWorkSection(fleet: fleet, machine: machine).detailSection("Hub work")
                    SecretsSection(fleet: fleet, machine: machine).detailSection("Secrets")
                    MachineBotsSection(fleet: fleet, machine: machine).detailSection("Bots")
                } else if runsSessions && machine.role == .member {
                    SecretsSection(fleet: fleet, machine: machine).detailSection("Secrets")
                }
                if machine.connection == .connected {
                    PeopleLink(hostId: machine.hostId).detailSection("People")
                }
                if machine.role == .owner && machine.connection == .connected {
                    PublicAddressesSection(fleet: fleet, machine: machine).detailSection("Public addresses")
                }
                connection(machine).detailSection("Connection")
                if let error {
                    Callout(.danger, title: error)
                }
                if runsSessions && machine.role == .owner {
                    herder(machine).detailSection("herder")
                        #if os(macOS)
                        // A daemon installed from Terminal since the app started offers Switch.
                        .task { ThisMacAgent.shared.refresh() }
                        #endif
                }
                AboutSection {
                    DetailRow(label: "Fingerprint", value: grouped(machine.fingerprint), mono: true)
                    DetailRow(label: "Host id", value: machine.hostId, mono: true)
                    if !runsSessions {
                        DetailRow(label: "Hub of", value: machine.hosts.map(\.hostName).joined(separator: ", "))
                    }
                }
                DangerZone {
                    SettingRow(label: "Forget this machine", hint: "Pair again to get it back") {
                        DangerButton(title: "Forget…") { confirming = forgetting(machine.name) }
                    }
                }
            } else {
                Text("This machine is no longer paired with this device.").foregroundStyle(Theme.secondary)
            }
        }
        .sheet(isPresented: $addingAccount) { AddAccountSheet(fleet: fleet, hostId: hostId) }
        .sheet(item: $headers) { target in AddressHeadersSheet(fleet: fleet, target: target) }
        .sheet(item: $setup) { setup in
            AddAccountSheet(fleet: fleet, hostId: hostId, initialProvider: setup.draft.provider, initialDraft: setup.draft)
        }
        .onAppear { name = machine?.name ?? "" }
        .onChange(of: editingName) { if !editingName { rename() } }
        .destructiveConfirmation($confirming)
    }

    /// The connection in the title's chip, coloured by how it is, with the last round trip
    /// while connected, "Connected · 38 ms", or the addresses tried while connecting.
    /// Behind a hub, `machines` among them, only the hub route counts: on its way through it,
    /// "Connecting through home-hub…".
    static func chip(_ machine: Machine, among machines: [Machine]) -> StatusChip {
        let throughHub = HubRoute.state(HubRoute.reach(machine, among: machines))
        let urgency: Urgency = switch machine.connection {
        case .connected: .done
        case .connecting: .running
        default: throughHub == nil ? .failing : .running
        }
        let rtt = machine.connection == .connected ? machine.quality.lastRttMs.map { "\($0) ms" } : nil
        let label = throughHub ?? machine.connection.labelCounting(addresses: machine.addresses.count)
        return StatusChip(text: [label, rtt].compactMap(\.self).joined(separator: " · "),
                          urgency: urgency)
    }

    /// "owner · 2 running": the user's role and what runs there.
    private func status(_ machine: Machine) -> String {
        let running = fleet.lists.machines.first { $0.hostId == hostId }?.running ?? 0
        let role = machine.role.map { $0 == .owner ? "Owner" : "Member" }
        return [role, running > 0 ? "\(running) running" : nil].compactMap(\.self).joined(separator: " · ")
    }

    // MARK: Needs attention

    /// What it lacks to get a project's code, first as nothing runs without it; the accounts
    /// signed out here, to sign in again; and the CLIs to update; for the owner, as only they
    /// may.
    @ViewBuilder private func attention(_ machine: Machine) -> some View {
        // The sessions waiting on a signed-out account count from the live heads, read only then,
        // so the page does not redraw on every turn the machine runs.
        let signedOut = machine.accounts.contains { $0.needsLogin != nil }
        let heads = signedOut ? fleet.liveMachines.first { $0.hostId == hostId } ?? machine : machine
        let attention = MachineAttention(machine: heads, versions: ProviderVersions(machines: fleet.machines))
        let canFix = machine.role == .owner && machine.connection == .connected
        if !attention.isEmpty {
            NeedsAttention {
                ForEach(Array(attention.needs.enumerated()), id: \.element) { index, need in
                    if index > 0 { RowDivider() }
                    AttentionRow(title: need.title(on: machine.name),
                                 detail: need.fix(on: machine.name, asked: fleet.developerToolsAsked.contains(hostId))) {
                        HostNeedFix(fleet: fleet, machine: machine, need: need)
                    }
                }
                ForEach(Array(attention.signedOut.enumerated()), id: \.element.id) { index, signedOut in
                    if index > 0 || !attention.needs.isEmpty { RowDivider() }
                    let account = signedOut.account
                    AttentionRow(title: "\(ModelCatalog.providerName(account.provider)) · \(account.label) is signed out",
                                 detail: MachineAttention.detail(signedOut, now: .now)) {
                        // One primary in the card: the first sign-in, unless Install has it.
                        Button("Sign in again") { fleet.relogin(account.accountId, on: hostId) }
                            .buttonStyle(HerderButtonStyle(index == 0 && !attention.needs.contains(.developerTools)
                                                               ? .primary : .secondary))
                            .controlSize(.small)
                            .disabled(!canFix || fleet.activity.phase(JobKey(hostId: hostId, kind: .relogin(account.accountId))) != .ended)
                    }
                }
                if !attention.updates.isEmpty {
                    if !attention.signedOut.isEmpty || !attention.needs.isEmpty { RowDivider() }
                    AttentionRow(title: attention.updatesTitle, detail: attention.updatesDetail) {
                        Button(attention.updateTitle) {
                            for cell in attention.updates { fleet.install(cell.provider, on: hostId) }
                        }
                        .buttonStyle(.secondary)
                        .controlSize(.small)
                        .disabled(attention.updates.allSatisfy {
                            fleet.activity.phase(JobKey(hostId: hostId, kind: .install($0.provider))) != .ended
                        })
                    }
                }
                if !attention.providedByHub.isEmpty {
                    if !attention.needs.isEmpty || !attention.signedOut.isEmpty || !attention.updates.isEmpty { RowDivider() }
                    AttentionRow(title: MachineAttention.providedTitle(attention.providedByHub.count, machine: machine.name),
                                 detail: attention.providedNames) {
                        Button("Use the hub’s…") { confirming = usingHub(machine.name, attention) }
                            .buttonStyle(.secondary)
                            .controlSize(.small)
                            .disabled(!canFix)
                            .help(canFix ? "" : "Only the machine’s owner can change its accounts, while it is connected.")
                    }
                }
            }
        }
    }

    /// What using the hub's logins in place of the machine's own, `name`'s, asks first: which
    /// accounts leave this machine alone, that sessions keep running, and that each CLI's own
    /// login stays on its disk.
    private func usingHub(_ name: String, _ attention: MachineAttention) -> DestructiveAction {
        let count = attention.providedByHub.count
        return DestructiveAction(
            verb: "Remove", object: count == 1 ? "machine’s account the hub provides" : "machine’s \(count) accounts the hub provides",
            identity: attention.providedNames, scope: .machine(name),
            consequences: attention.replacedByHub + [
                "New sessions and projects on \(name) use Hub instead, which picks one of the hub’s logins with room.",
                "Running sessions keep going; their next turn moves to Hub or the hub login of the same email.",
                "Other machines and the hub are not changed.",
            ],
            recovery: "Each CLI’s own login stays on \(name)’s disk; herder never reads or deletes it, so adding it again is instant.") {
            await fleet.useHubAccounts(on: hostId)
        }
    }

    // MARK: Accounts

    /// The machine's accounts, each with its tightest limit and opening its page; adding one;
    /// and, folded into one optional row, the logins its other machines have that it lacks,
    /// to set up here.
    private func accounts(_ machine: Machine) -> some View {
        let owner = machine.role == .owner
        let connected = machine.connection == .connected
        let logins = Dictionary(ProviderAccounts(machines: fleet.machines).groups.flatMap(\.logins).map { ($0.id, $0) },
                                uniquingKeysWith: { first, _ in first })
        let missing = SetUpGaps(ProviderAccounts(machines: fleet.machines)).gaps.compactMap { gap in
            gap.machines.first { $0.hostId == hostId }.map { (login: gap.login, place: $0) }
        }
        let running = fleet.activity.pendingIds(on: hostId).count
        return SettingsList(title: "Accounts", caption: "A session at its limit moves to another of its provider’s accounts here.") {
            // Hub is the hub's logins, listed one by one: it has no page of its own.
            let listed = machine.accounts.filter { !$0.hubProxy }
            if listed.isEmpty {
                EmptyRow(text: "No accounts yet")
            }
            ForEach(Array(listed.enumerated()), id: \.element.accountId) { index, account in
                if index > 0 { RowDivider() }
                accountRow(account, login: logins[ProviderAccounts.key(account)])
            }
            RowDivider()
            HStack(spacing: Space.p12) {
                if owner {
                    AddRow(title: "Add account…") { addingAccount = true }
                        .disabled(!connected)
                        .accessibilityLabel("Add account")
                } else {
                    Text("Only the machine’s owner can add accounts.").font(Theme.meta).foregroundStyle(Theme.tertiary)
                        .padding(.leading, Theme.cellPadding)
                        .frame(maxWidth: .infinity, minHeight: Theme.rowHeight, alignment: .leading)
                }
                if owner && running > 0 {
                    Text(running == 1 ? "1 sign-in under way" : "\(running) sign-ins under way")
                        .font(Theme.meta).foregroundStyle(Theme.secondary).fixedSize()
                }
                if machine.failover.pin {
                    Badge("Failover pinned", symbol: "pin")
                        .help("Sessions stay on their account when it hits a limit.")
                }
            }
            .padding(.trailing, Theme.cellPadding)
            // Only the owner sets one up here, and none has to be: folded into one quiet row,
            // so the list above is what this machine has.
            if owner && !missing.isEmpty {
                RowDivider()
                DisclosureRow(title: missing.count == 1 ? "1 account on your other machines"
                                  : "\(missing.count) accounts on your other machines",
                              value: "Optional", isExpanded: $showingOthers) {
                    Image(systemName: "ellipsis.circle").foregroundStyle(Theme.tertiary).frame(width: 18)
                } content: {
                    EmptyView()
                }
                .help("Set one up here too to use it on this machine")
                if showingOthers {
                    ForEach(missing, id: \.login.id) { gap in
                        RowDivider()
                        DataRow(title: Self.title(gap.login.provider, gap.login.email ?? gap.login.account.label),
                                subtitle: "On \(gap.login.on.map(\.name).joined(separator: ", "))") {
                            ProviderMark(provider: gap.login.provider, size: 16).frame(width: 18).opacity(0.6)
                        } accessories: {
                            Button(gap.place.needsInstall ? "Install & set up" : "Set up here") {
                                let taken = AccountDraft.taken(on: machine, pending: fleet.activity.pendingIds(on: hostId))
                                if gap.place.needsInstall { fleet.install(gap.login.provider, on: hostId) }
                                setup = ProvidersView.Setup(hostId: hostId, draft: gap.login.draft(taken: taken))
                            }
                            .buttonStyle(.secondary)
                            .controlSize(.small)
                            .disabled(!connected)
                        }
                    }
                }
            }
        }
    }

    /// An account: who it is, then signed out or what is left of its tightest limit; it opens
    /// the account's page.
    private func accountRow(_ account: Account, login: ProviderAccounts.Login?) -> some View {
        DataRow(title: Self.title(account.provider, account.label),
                subtitle: account.email ?? "",
                open: { pages.open(.account(loginId: ProviderAccounts.key(account))) }) {
            ProviderMark(provider: account.provider, size: 16).frame(width: 18)
        } accessories: {
            if account.fallback { Badge("Fallback") }
            if account.needsLogin != nil {
                Badge("Signed out", symbol: "exclamationmark.circle", tone: .warning)
            } else if let tightest = login?.tightest {
                HeadroomMeter(window: tightest.window).frame(width: 72)
                Text("\(Int(tightest.window.percentLeft.rounded()))% \(tightest.label.lowercased()) left")
                    .font(Theme.meta.monospacedDigit())
                    .foregroundStyle(tightest.window.headroom == .plenty ? Theme.secondary : tightest.window.headroom.color)
            }
        }
        .accessibilityIdentifier("machine-account-\(account.accountId)")
    }

    /// "Claude · work"; the provider alone when the label is its name ("Cursor", not
    /// "Cursor · Cursor").
    static func title(_ provider: Provider, _ label: String) -> String {
        let name = ModelCatalog.providerName(provider)
        return label.caseInsensitiveCompare(name) == .orderedSame ? name : "\(name) · \(label)"
    }

    // MARK: Provider CLIs

    /// The provider CLIs here: each one's version, with the newer one your machines have, and
    /// its install or update.
    @ViewBuilder private func clis(_ machine: Machine) -> some View {
        let rows = ProviderVersions(machines: fleet.machines).rows
        if !rows.isEmpty {
            SettingsList(title: "Provider CLIs") {
                ForEach(Array(rows.enumerated()), id: \.element.id) { index, row in
                    if index > 0 { RowDivider() }
                    if let cell = row.cells.first(where: { $0.hostId == hostId }) {
                        DataRow(title: ModelCatalog.providerName(row.provider)) {
                            ProviderMark(provider: row.provider, size: 16).frame(width: 18)
                        } accessories: {
                            VersionCell(cell: cell) { cell in fleet.install(cell.provider, on: cell.hostId) }
                        }
                    }
                }
            }
            .detailSection("Provider CLIs")
        }
    }

    // MARK: herder

    /// The herder the machine runs, and its Update.
    private func herder(_ machine: Machine) -> some View {
        SettingsList(title: "herder") {
            SettingRow(label: "Version",
                       hint: machine.herderVersion ?? "Too old to update from here: run herder update on it once") {
                HerderUpdateButton(fleet: fleet, hostId: hostId)
            }
            #if os(macOS)
            let thisMac = MachineRow.thisMac(fleet.machines.filter { !$0.isHub }, names: MachineRow.localNames,
                                             gateway: fleet.client.gateway()) == hostId
            // The direct-download app's own daemon: the switch that turns it on or off, as after
            // a Terminal install was removed. Switch takes its place while it shows.
            if ThisMacAgent.bundled && thisMac && !ThisMacAgent.shared.offersSwitch {
                RowDivider()
                RunAgentsHereRow()
            }
            // A daemon installed from Terminal, which the app offers to run instead.
            if ThisMacAgent.bundled && ThisMacAgent.shared.offersSwitch && thisMac {
                RowDivider()
                SwitchToAppRow(fleet: fleet, hostId: hostId, version: machine.herderVersion)
            }
            #endif
        }
    }

    // MARK: Capacity

    private func capacity(_ machine: Machine, _ resources: HostResources) -> some View {
        SettingsList(title: "Capacity") {
            TurnLimitRow(fleet: fleet, hostId: hostId, resources: resources,
                         canChange: machine.role == .owner && machine.connection == .connected)
        }
    }

    // MARK: Connection

    /// How the machine is reached, its name here and its addresses, which unfold to edit them,
    /// with the link's health since the app opened. The header has the state and round trip,
    /// and Addresses the one in use, so the facts leave them out.
    private func connection(_ machine: Machine) -> some View {
        let facts = ConnectionFacts(machine: machine, among: fleet.machines,
                                    log: fleet.connectionLog[hostId] ?? [], now: .now)
            .rows.filter { !["Address", "Round trip", "Connected for", "Reconnects"].contains($0.label) }
        return SettingsList(title: "Connection") {
            ForEach(facts) { row in
                SettingRow(label: row.label) {
                    Text(row.value)
                        .font(row.mono ? Theme.mono : Theme.body)
                        .foregroundStyle(Theme.secondary)
                        .multilineTextAlignment(.trailing)
                        .textSelection(.enabled)
                }
                RowDivider()
            }
            SettingRow(label: "Name on this device", hint: "Only this device shows it", saved: saves["Name"]) {
                TextField(machine.name, text: $name)
                    .textFieldStyle(.plain)
                    .foregroundStyle(Theme.text)
                    .multilineTextAlignment(.trailing)
                    .autocorrectionDisabled()
                    .focused($editingName)
                    .onSubmit { rename() }
                    .padding(.horizontal, Space.p8)
                    .frame(maxWidth: 240, minHeight: ControlHeight.md)
                    .surface(radius: Radius.md, border: Theme.strokeStrong)
                    .accessibilityIdentifier("machine-name")
            }
            RowDivider()
            Button { withAnimation(.easeInOut(duration: 0.15)) { showingAddresses.toggle() } } label: {
                SettingRow(label: "Addresses", hint: machine.address.map { "Connected through \(MachineRow.via($0, among: fleet.machines) ?? $0)" } ?? "") {
                    Text(machine.addresses.count == 1 ? "1 address" : "\(machine.addresses.count) addresses")
                        .font(Theme.body).foregroundStyle(Theme.secondary)
                    Image(systemName: "chevron.right")
                        .font(.caption.weight(.semibold)).foregroundStyle(Theme.tertiary)
                        .rotationEffect(.degrees(showingAddresses ? 90 : 0))
                }
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("machine-addresses")
            if showingAddresses {
                VStack(alignment: .leading, spacing: Space.p12) {
                    Text("Tried top to bottom; the first that answers wins. Connect moves one to the top. Port 7447 unless given.")
                        .font(Theme.meta).foregroundStyle(Theme.tertiary)
                        .fixedSize(horizontal: false, vertical: true)
                    addresses(machine)
                    link(machine)
                }
                .padding([.horizontal, .bottom], Theme.cellPadding)
            }
        }
    }

    /// Renames the machine on this device once the name is left, unless it is blank or the same.
    private func rename() {
        let trimmed = name.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty, trimmed != fleet.machines.first(where: { $0.hostId == hostId })?.name else { return }
        Task { await saves.save("Name") { try fleet.rename(hostId, to: trimmed) } }
    }

    /// The link's health since the app opened: uptime, reconnects, round trips and each change.
    private func link(_ machine: Machine) -> some View {
        let log = fleet.connectionLog[hostId] ?? []
        let health = ConnectionHealth(log: log, now: .now)
        return VStack(alignment: .leading, spacing: Space.p8) {
            HStack(spacing: Space.p16) {
                stat("Up for", health.currentUp.map(Self.duration) ?? "—")
                stat("Reconnects", "\(health.reconnects)")
                stat("Disconnected", Self.duration(health.down))
            }
            .padding(.bottom, Space.p4)
            LinkQualityView(quality: machine.quality, roundTrips: fleet.roundTrips[hostId] ?? [])
                .padding(.bottom, Space.p4)
            ForEach(Array(ConnectionHealth.runs(log, now: .now).reversed().enumerated()), id: \.offset) { _, run in
                HStack(alignment: .firstTextBaseline, spacing: Space.p8) {
                    ConnectionMark(state: run.state)
                    Text(run.at.formatted(date: .omitted, time: .standard))
                        .monospacedDigit().foregroundStyle(Theme.tertiary)
                    Text(run.state.label).foregroundStyle(Theme.text).lineLimit(2)
                    if run.times > 1 {
                        Text("×\(run.times)").font(Theme.caption).foregroundStyle(Theme.secondary)
                    }
                    Spacer()
                    Text(Self.duration(run.lasted)).monospacedDigit().foregroundStyle(Theme.tertiary)
                }
                .font(Theme.meta)
            }
        }
        .padding(Space.p12)
        .surface()
    }

    /// The machine's addresses in order, each movable, removable and one to connect through now, and
    /// a field to add one.
    private func addresses(_ machine: Machine) -> some View {
        let addresses = machine.addresses
        return VStack(alignment: .leading, spacing: Space.p8) {
            ForEach(Array(addresses.enumerated()), id: \.element) { index, address in
                AddressRow(index: index, address: MachineRow.label(address, among: fleet.machines), count: addresses.count,
                           status: AddressStatus(address: address, inUse: machine.address,
                                                 connecting: connecting, failure: connectFailure),
                           busy: connecting != nil,
                           connect: { connect(through: address) },
                           move: { move(addresses, from: index, to: $0) },
                           remove: { perform { try fleet.setAddresses(hostId, to: addresses.filter { $0 != address }) } })
                if AddressHeaders.takesHeaders(address) {
                    let names = machine.addressHeaders[address] ?? []
                    Button {
                        headers = HeaderTarget(hostId: hostId, address: address, names: names)
                    } label: {
                        Text(AddressHeaders.summary(names) ?? "Proxy headers…")
                            .font(Theme.meta).foregroundStyle(Theme.secondary)
                    }
                    .buttonStyle(.plain)
                    .padding(.leading, 17)
                    .help("Headers a proxy in front of this tunnel wants, such as a Cloudflare Access service token")
                    .accessibilityIdentifier("address-headers-open")
                    frontDoor(machine, address)
                }
            }
            HStack(spacing: Space.p8) {
                InputBox(placeholder: "Host or IP, e.g. box.tailnet.ts.net", text: $newAddress, mono: true)
                Button("Add") {
                    perform {
                        try fleet.setAddresses(hostId, to: addresses + [newAddress.trimmingCharacters(in: .whitespaces)])
                        newAddress = ""
                    }
                }
                .buttonStyle(.secondary)
                .disabled(newAddress.trimmingCharacters(in: .whitespaces).isEmpty)
            }
        }
    }

    /// What the row of `address`, a tunnel, says of the login proxy in front of it: a button
    /// to sign in with a browser, or that this device is signed in.
    @ViewBuilder
    private func frontDoor(_ machine: Machine, _ address: String) -> some View {
        if let door = FrontDoorPrompt.door(of: address, in: machine) {
            if signingIn == address {
                Text("Waiting for you to sign in in the browser…")
                    .font(Theme.meta).foregroundStyle(Theme.secondary)
                    .padding(.leading, 17)
            } else if let title = FrontDoorPrompt.action(door) {
                Button(title) { signIn(through: address) }
                    .font(Theme.meta)
                    .buttonStyle(.plain)
                    .foregroundStyle(Theme.attention)
                    .padding(.leading, 17)
                    .help("Sign in to the login proxy in front of this tunnel, such as Cloudflare Access")
                    .accessibilityIdentifier("front-door-sign-in")
            } else {
                Text("Signed in to its login proxy")
                    .font(Theme.meta).foregroundStyle(Theme.tertiary)
                    .padding(.leading, 17)
            }
        }
    }

    /// Signs in to the login proxy in front of `address` in a web authentication session,
    /// closed once the machine has the token.
    private func signIn(through address: String) {
        signingIn = address
        connectFailure = nil
        let session = webAuthenticationSession
        Task {
            do {
                try await fleet.signInToFrontDoor(hostId, address: address) { url in
                    // The proxy sends the browser back to the tunnel, never to herder, so the
                    // session ends when the sign-in does, cancelled.
                    _ = try? await session.authenticate(using: url, callbackURLScheme: "herder",
                                                        preferredBrowserSession: .ephemeral)
                }
            } catch {
                connectFailure = .init(address: address, message: describe(error))
            }
            signingIn = nil
        }
    }

    private func connect(through address: String) {
        connecting = address
        connectFailure = nil
        Task {
            do {
                try await fleet.connect(hostId, through: address)
            } catch {
                connectFailure = .init(address: address, message: describe(error))
            }
            connecting = nil
        }
    }

    private func move(_ addresses: [String], from: Int, to: Int) {
        var addresses = addresses
        addresses.swapAt(from, to)
        perform { try fleet.setAddresses(hostId, to: addresses) }
    }

    /// What forgetting the machine, `name`, on this device asks first.
    private func forgetting(_ name: String) -> DestructiveAction {
        DestructiveAction(
            verb: "Forget", object: "machine", identity: name, scope: .device, preposition: "on",
            consequences: ["The machine, its sessions and your other devices are not changed."],
            recovery: "Pair this device with it again.") {
            perform { try fleet.forget(hostId) }
            pages.close()
            return nil
        }
    }

    private func perform(_ action: () throws -> Void) {
        do {
            try action()
            error = nil
        } catch {
            self.error = describe(error)
        }
    }

    private func stat(_ label: String, _ value: String) -> some View {
        VStack(alignment: .leading, spacing: Space.p2) {
            Text(value).font(Theme.title.monospacedDigit()).foregroundStyle(Theme.text)
            Text(label).font(Theme.meta).foregroundStyle(Theme.tertiary)
        }
    }

    static func duration(_ seconds: TimeInterval) -> String {
        Elapsed.text(seconds, width: .abbreviated)
    }
}
