import Herder
import SwiftUI

/// Each provider's logins across the machines: the accounts signed in as one email, or without
/// one the accounts with one id, the machines that have it and those that do not yet, and what
/// is left of its plan's limits; those that come through a hub apart from each machine's own.
/// A hub runs no sessions, so has no accounts; a machine never connected has not said which it
/// has.
struct ProviderAccounts: Equatable {
    /// The hub a login comes through: one of its logins, or its proxy with the hub's key.
    struct Hub: Equatable {
        let hostId: HostId
        let name: String
        /// Whether this device's user owns it: only they rename or remove its logins.
        let owner: Bool
    }

    struct Place: Equatable, Identifiable {
        let hostId: HostId
        let name: String
        let connected: Bool
        let owner: Bool
        /// Whether the provider's CLI is missing there and herder can install it.
        let needsInstall: Bool
        /// Whether the login there is fallback-only: picked only once its provider's other
        /// accounts there are unavailable. Never for a machine that lacks it.
        var fallback = false
        /// The login's accounts there; none for a machine that lacks it.
        var accounts: [AccountId] = []
        /// Those of them the daemon found signed out, and when the first was.
        var signedOut: [AccountId] = []
        var signedOutSince: Date?

        var id: HostId { hostId }
    }

    struct Login: Equatable, Identifiable {
        let provider: Herder.Provider
        let email: String?
        /// The first machine's account: its id, label and config dir are suggested elsewhere.
        let account: Herder.Account
        let on: [Place]
        let missing: [Place]
        /// The plan's session window (five hours), when the provider reports one.
        var session: WindowLeft?
        /// The plan's weekly window, when the provider reports one.
        var weekly: WindowLeft?
        /// The hub it comes through, when this device knows it.
        var hub: Hub?

        var id: String { ProviderAccounts.key(account) }

        /// The API server it runs against, for an endpoint account; `nil` for a login and for
        /// one of the hub's logins, which the hub runs.
        var endpoint: String? { hubLogin == nil ? account.endpoint : nil }

        /// The hub login it runs on, by its name on the hub: its label, fallback mark and
        /// usage are the hub's.
        var hubLogin: String? { account.hubLogin }

        /// Whether an endpoint account's key is fetched from the machine's hub, rather than held.
        var keyFromHub: Bool { account.keySecret != nil }

        /// What an endpoint account runs on, under its URL.
        static func endpointNote(fromHub: Bool) -> String {
            fromHub
                ? "Runs against this API server with a key from the hub; no login. Its limits are the server’s."
                : "Runs against this API server with its client key; no login. Its limits are the server’s."
        }

        /// Whether it comes through a hub: one of the hub's logins, or an endpoint account that
        /// fetches its key from the hub, which is the hub's proxy.
        var throughHub: Bool { hubLogin != nil || keyFromHub }

        /// Whether it is the hub's proxy itself: an endpoint account on the hub's key.
        var isHubProxy: Bool { endpoint != nil && keyFromHub }

        /// What it is shown as: its email, as that is who it is, or its label without one. The
        /// hub's proxy is named for what it is, never by its URL or the label it was added as.
        var title: String { isHubProxy ? "Hub proxy" : email ?? account.label }

        /// The display label beside the email, when it says more than the email: two logins
        /// with near-alike labels read apart by their emails.
        var subtitle: String? {
            guard !isHubProxy, email != nil, account.label.caseInsensitiveCompare(title) != .orderedSame else { return nil }
            return account.label
        }

        /// Where the login is fallback-only; machines may disagree.
        var fallbackOn: [Place] { on.filter(\.fallback) }

        /// The window with the least left, and its label: how close the login is to a limit.
        var tightest: (label: String, window: WindowLeft)? {
            [("Session", session), ("Weekly", weekly)]
                .compactMap { label, window in window.map { (label: label, window: $0) } }
                .min { $0.window.percentLeft < $1.window.percentLeft }
        }

        /// Plenty until a window reports otherwise.
        var headroom: Headroom { tightest?.window.headroom ?? .plenty }

        /// The machines it is on, by name, for a cell.
        var machines: String { on.map(\.name).joined(separator: ", ") }

        /// Whether it is signed out on every machine it is on.
        var signedOutEverywhere: Bool { !on.isEmpty && on.allSatisfy { !$0.signedOut.isEmpty } }

        /// Whether the login stands out: near one of its limits, signed out or missing on a
        /// machine.
        var needsAttention: Bool { headroom != .plenty || !missing.isEmpty || on.contains { !$0.signedOut.isEmpty } }

        /// The open sessions on the login's accounts, as `machines` count them.
        func sessions(in machines: [MachineSummary]) -> Int {
            on.reduce(0) { sum, place in
                let accounts = machines.first { $0.hostId == place.hostId }?.accounts ?? []
                return sum + accounts.filter { place.accounts.contains($0.accountId) }.map(\.sessions).reduce(0, +)
            }
        }

        /// The account to log in to on a machine that lacks it, whose accounts' ids are `taken`:
        /// the same id unless taken, label, and config dir when it is in the home dir, which
        /// names the same place there.
        /// An endpoint account's draft has its URL, and needs its key typed again: no machine
        /// sends one back. One on the hub's logins is on the hub's logins there too.
        func draft(taken: [String]) -> AccountDraft {
            AccountDraft(id: taken.contains(account.accountId)
                             ? AccountDraft.nextId(provider: provider, taken: taken, name: email) : account.accountId,
                         provider: provider, label: account.label,
                         configDir: endpoint == nil ? account.configDir.flatMap { $0.hasPrefix("~/") ? $0 : nil } ?? "" : "",
                         kind: endpoint == nil ? .login : account.keySecret == AccountDraft.hubKeySecret ? .hub : .endpoint,
                         url: endpoint ?? "")
        }
    }

    struct Group: Equatable, Identifiable {
        let provider: Herder.Provider
        let logins: [Login]

        var id: Herder.Provider { provider }

        /// The logins that come through a hub, shared by its hosts.
        var throughHub: [Login] { logins.filter(\.throughHub) }

        /// Each machine's own logins.
        var own: [Login] { logins.filter { !$0.throughHub } }
    }

    let groups: [Group]

    init(machines: [Machine], now: Date = .now) {
        let daemons = machines.filter { $0.hosts.isEmpty && $0.role != nil }
        var firsts: [String: Herder.Account] = [:]
        // Hub is no login: it picks one of the hub's logins, which are listed.
        for account in daemons.flatMap(\.accounts) where !account.hubProxy && firsts[Self.key(account)] == nil {
            firsts[Self.key(account)] = account
        }
        let logins = firsts.map { id, first in
            let all = daemons.flatMap(\.accounts).filter { Self.key($0) == id }
            // The email any machine reports: one that has not probed it yet is the same login.
            var account = first
            if account.email == nil, account.hubLogin == nil, account.endpoint == nil {
                account.email = all.compactMap(\.email).first
                    ?? Self.identity(first).map { _ in first.label.trimmingCharacters(in: .whitespaces) }
            }
            let has = { (machine: Machine) in machine.accounts.contains { Self.key($0) == id } }
            // A machine with one of the hub's logins signed in as this login's email lacks
            // nothing: setting the same person up again there would only list them twice.
            let who = account.hubLogin == nil && account.endpoint == nil ? Self.identity(account) : nil
            let covered = { (machine: Machine) in
                has(machine) || who != nil && machine.accounts.contains { other in
                    other.provider == account.provider && other.hubLogin != nil && Self.person(other) == who
                }
            }
            let place = { (machine: Machine) in
                let status = machine.providers.first { $0.provider == account.provider }
                let here = machine.accounts.filter { Self.key($0) == id }
                let signedOut = here.filter { $0.needsLogin != nil }
                return Place(hostId: machine.hostId, name: machine.name, connected: machine.connection == .connected,
                             owner: machine.role == .owner,
                             needsInstall: status?.installed == false && status?.canInstall == true,
                             fallback: !here.isEmpty && here.allSatisfy(\.fallback), accounts: here.map(\.accountId),
                             signedOut: signedOut.map(\.accountId),
                             signedOutSince: signedOut.compactMap { $0.needsLogin.flatMap(Timestamp.date) }.min())
            }
            let windows = all.flatMap(\.usage)
            let on = daemons.filter(has)
            let hub = account.hubLogin != nil || account.keySecret != nil
                ? AccountPage.hub(of: on.map(\.hostId), in: machines)
                    .map { Hub(hostId: $0.hostId, name: $0.name, owner: $0.role == .owner) }
                : nil
            return Login(provider: account.provider, email: account.email, account: account,
                         // A hub login is on every host of its hub by itself: none sets it up.
                         on: on.map(place),
                         missing: account.hubLogin == nil ? daemons.filter { !covered($0) }.map(place) : [],
                         session: Self.latest("Session", of: windows, now: now),
                         weekly: Self.latest("Weekly", of: windows, now: now), hub: hub)
        }
        groups = Dictionary(grouping: logins, by: \.provider)
            .map { Group(provider: $0.key, logins: $0.value.sorted(by: Self.attentionFirst)) }
            .sorted { $0.provider < $1.provider }
    }

    /// The logins that need attention first, then the closest to a limit, then by id.
    static func attentionFirst(_ a: Login, _ b: Login) -> Bool {
        if a.needsAttention != b.needsAttention { return a.needsAttention }
        let left = { (login: Login) in login.tightest?.window.percentLeft ?? .infinity }
        if left(a) != left(b) { return left(a) < left(b) }
        return a.id < b.id
    }

    /// What makes accounts one login: the hub login they run on, as each of the hub's logins
    /// is its own account though they share the hub's endpoint; else their provider and
    /// endpoint, as an endpoint account has no email; else their provider and email, or without
    /// one their id.
    static func key(_ account: Herder.Account) -> String {
        if let hubLogin = account.hubLogin { return hubKey(provider: account.provider, name: hubLogin) }
        if let endpoint = account.endpoint { return endpointKey(provider: account.provider, endpoint: endpoint) }
        return "\(account.provider)/\(identity(account) ?? "id:\(account.accountId)")"
    }

    /// Who an account is signed in as, the same however a machine spells it: its email, or
    /// before the machine has probed one the label it was added under when that is an email.
    static func identity(_ account: Herder.Account) -> String? {
        (account.email ?? emailLike(account.label))?.trimmingCharacters(in: .whitespaces).lowercased()
    }

    /// Who any account is signed in as, one of the hub's logins too: its identity, else the
    /// email in the hub login's name, which the hub's proxy names `<provider>-<email>.json`.
    static func person(_ account: Herder.Account) -> String? {
        identity(account) ?? account.hubLogin.flatMap { name in
            var stem = name.hasSuffix(".json") ? String(name.dropLast(5)) : name
            if stem.hasPrefix("\(account.provider)-") { stem = String(stem.dropFirst(account.provider.count + 1)) }
            return emailLike(stem)?.lowercased()
        }
    }

    /// `text` trimmed when it reads as an email.
    private static func emailLike(_ text: String) -> String? {
        let text = text.trimmingCharacters(in: .whitespaces)
        let parts = text.split(separator: "@", omittingEmptySubsequences: false)
        return parts.count == 2 && !parts[0].isEmpty && parts[1].contains(".") && !text.contains(" ") ? text : nil
    }

    /// The login of `provider`'s accounts on the hub login `name`.
    static func hubKey(provider: Herder.Provider, name: String) -> String {
        "\(provider)/hub:\(name)"
    }

    /// The login of `provider`'s accounts on `endpoint`.
    static func endpointKey(provider: Herder.Provider, endpoint: String) -> String {
        "\(provider)/endpoint:\(endpoint)"
    }

    /// Of the windows labelled `label`, the one that resets last, as the others are older
    /// reports of it; the more used one when they reset together.
    static func latest(_ label: String, of windows: [UsageWindow], now: Date) -> WindowLeft? {
        let reset = { (window: UsageWindow) in window.resetsAt.flatMap(Timestamp.date) ?? .distantPast }
        return windows.filter { Lists.usageLabel($0.window) == label }
            .max { (reset($0), $0.usedPercent) < (reset($1), $1.usedPercent) }
            .map { window in
                // A reset already past says nothing: the next report brings the new one.
                let at = window.resetsAt.flatMap(Timestamp.date).flatMap { $0 > now ? $0 : nil }
                return WindowLeft(percentUsed: window.usedPercent, resets: Timestamp.until(at, now: now), resetsAt: at)
            }
    }
}


/// The Providers page's state: its accounts and CLI versions, the CLI installs this device
/// runs, what needs the user, and the header's status sentence.
struct ProvidersOverview {
    /// An account signed out on a machine: its sessions there fail until it signs in again.
    struct SignedOut: Identifiable {
        let login: ProviderAccounts.Login
        let place: ProviderAccounts.Place
        let accountId: AccountId

        var id: String { "\(place.hostId)/\(accountId)" }
    }

    /// An install or update this device ran that failed.
    struct FailedInstall: Identifiable {
        let key: JobKey
        let provider: Provider
        let machine: String
        let message: String
        /// The installer's last lines of output, for the card's details.
        var output = ""

        var id: JobKey { key }
    }

    let accounts: ProviderAccounts
    let versions: ProviderVersions
    /// The CLI installs and updates this device runs or ran, by job.
    let installs: [JobKey: JobProgress]
    let signedOut: [SignedOut]
    let failedInstalls: [FailedInstall]
    /// The failed installs Fix with AI is offered for.
    let fixable: Set<JobKey>
    let gaps: SetUpGaps

    init(accounts: ProviderAccounts, versions: ProviderVersions, installs: [JobKey: JobProgress],
         fixable: Set<JobKey> = [], outputs: [JobKey: String] = [:]) {
        self.accounts = accounts
        self.versions = versions
        self.installs = installs
        self.fixable = fixable
        signedOut = accounts.groups.flatMap(\.logins).flatMap { login in
            login.on.flatMap { place in
                place.signedOut.map { SignedOut(login: login, place: place, accountId: $0) }
            }
        }
        let machines = Dictionary(versions.rows.flatMap(\.cells).map { ($0.hostId, $0.machine) }) { first, _ in first }
        failedInstalls = installs.compactMap { key, progress in
            guard case .failed(let message) = progress, case .install(let provider) = key.kind else { return nil }
            return FailedInstall(key: key, provider: provider, machine: machines[key.hostId] ?? key.hostId, message: message,
                                 output: outputs[key] ?? "")
        }
        .sorted { ($0.machine, $0.provider) < ($1.machine, $1.provider) }
        gaps = SetUpGaps(accounts)
    }

    @MainActor init(fleet: Fleet) {
        let keys = fleet.activity.keys.filter(\.isInstall)
        let installs = keys.map { ($0, fleet.progress($0)) }
        let failed = keys.filter { fleet.progress($0).failed }
        self.init(accounts: ProviderAccounts(machines: fleet.machines), versions: ProviderVersions(machines: fleet.machines),
                  installs: Dictionary(installs) { _, last in last }, fixable: Set(failed.filter(fleet.canFix)),
                  outputs: Dictionary(failed.map { ($0, fleet.failureOutput($0)) }) { _, last in last })
    }

    /// The install job for `cell`, while this device runs or keeps one.
    func job(_ cell: ProviderVersions.Cell) -> JobProgress? {
        installs[JobKey(hostId: cell.hostId, kind: .install(cell.provider))]
    }

    /// The CLIs herder can update now that no job of this device is updating already.
    var updatable: [ProviderVersions.Cell] {
        versions.updatable.filter { job($0).map(\.finished) ?? true }
    }

    /// Whether something stops sessions until the user acts; an account missing on a machine
    /// does not, so the page notes it with the accounts instead.
    var needsAttention: Bool { !signedOut.isEmpty || !failedInstalls.isEmpty }

    /// "5 accounts · 1 needs sign-in · 3 updates"; the counts that are zero say nothing.
    var status: String {
        let logins = accounts.groups.flatMap(\.logins).count
        var parts = [logins == 1 ? "1 account" : "\(logins) accounts"]
        if !signedOut.isEmpty { parts.append(signedOut.count == 1 ? "1 needs sign-in" : "\(signedOut.count) need sign-in") }
        let updates = updatable.count
        if updates > 0 { parts.append(updates == 1 ? "1 update" : "\(updates) updates") }
        return parts.joined(separator: " · ")
    }
}

extension Fleet {
    /// Queues updating each of `cells`' CLIs on its machine.
    func update(_ cells: [ProviderVersions.Cell]) {
        for cell in cells { install(cell.provider, on: cell.hostId) }
    }
}

/// Every provider login across the machines, in one place: what needs the user first, each
/// with its fix; then the accounts, how much of each plan's limits is left and what it cost
/// over the last week; then the provider CLIs' versions on every machine, with the installs
/// running in their cells. A healthy account or a current CLI reads quietly.
// screen: providers
struct ProvidersView: View {
    let fleet: Fleet
    @Binding var sheet: AppSheet?
    @State private var presented: Presented?
    @Environment(\.pages) private var pages
    @Environment(\.pageMargin) private var margin
    @State private var showsModels = false
    /// The login being renamed from the list, and the label typed for it.
    @State private var renaming: Change?
    @State private var label = ""
    /// The removal of a login asked about from the list.
    @State private var removing: DestructiveAction?
    /// Why the last rename from the list was refused.
    @State private var changeError: String?
    /// The failed job whose Fix with AI asks before it starts.
    @State private var fixing: JobKey?
    private let period = UsagePeriod.week

    /// A login renamed from the list, and what that changes.
    struct Change: Identifiable {
        let login: ProviderAccounts.Login
        let target: LoginTarget

        var id: String { login.id }
    }

    /// An account to log in to on a machine.
    struct Setup: Identifiable {
        let hostId: HostId
        let draft: AccountDraft

        var id: HostId { hostId }
    }

    /// The one sheet the page shows: one that leads to another replaces itself with it.
    private enum Presented: Identifiable {
        case setUp
        case login(Setup)
        /// A new account of one provider, from its group's Add….
        case add(Herder.Provider)

        var id: String {
            switch self {
            case .setUp: "set-up"
            case .add(let provider): "add/\(provider)"
            case .login(let setup): "login/\(setup.hostId)/\(setup.draft.provider)"
            }
        }
    }

    var body: some View {
        let overview = ProvidersOverview(fleet: fleet)
        let answer = fleet.usageCache[period]
        let report = answer.map { UsageReport($0.machines) }
        page(overview: overview, failures: answer?.failures ?? [], report: report)
        .background(.ground)
        .navigationTitle("Providers")
        .toolbar {
            #if os(iOS)
            ActivityToolbarButton(fleet: fleet) { sheet = .activity }
            let updatable = overview.updatable
            if !updatable.isEmpty {
                Button("Update all (\(updatable.count))", systemImage: "arrow.down.circle") { fleet.update(updatable) }
            }
            Button("Add account", systemImage: "plus") { sheet = .addAccount }
            #endif
        }
        .refreshable { await fleet.refreshUsage(over: period, force: true) }
        .task(id: fleet.lists.machines.filter { $0.connected && $0.hosts.isEmpty }.map(\.hostId)) {
            await fleet.refreshUsage(over: period)
        }
        .sheet(item: $presented) { presented in
            switch presented {
            case .setUp: SetUpSheet(fleet: fleet) { self.presented = .login($0) }
            case .add(let provider): AddAccountSheet(fleet: fleet, initialProvider: provider)
            case .login(let setup):
                AddAccountSheet(fleet: fleet, hostId: setup.hostId, initialProvider: setup.draft.provider,
                                initialDraft: setup.draft)
            }
        }
        .alert("Rename \(renaming?.login.title ?? "")", isPresented: Binding(
            get: { renaming != nil }, set: { if !$0 { renaming = nil } }), presenting: renaming) { change in
            TextField(change.login.email ?? "Display label", text: $label)
                .autocorrectionDisabled()
            Button("Save") { Task { changeError = await LoginChanges(fleet: fleet).rename(change.target, to: label) } }
            Button("Cancel", role: .cancel) {}
        } message: { change in
            Text(change.target.onHub ? "On every host of the hub. Leave it empty to go back to its email."
                 : "On every machine you own.")
        }
        .destructiveConfirmation($removing)
    }

    /// The page's sections, a List on iPhone so each account row swipes, stacked in a scroll
    /// view on the Mac.
    @ViewBuilder private func page(overview: ProvidersOverview, failures: [String], report: UsageReport?) -> some View {
        #if os(iOS)
        List {
            Group { sections(overview: overview, failures: failures, report: report) }
                .listRowSeparator(.hidden)
                .listRowBackground(Color.clear)
                .listRowInsets(EdgeInsets(top: 0, leading: margin, bottom: 0, trailing: margin))
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        #else
        ScrollView {
            VStack(alignment: .leading, spacing: 0) {
                sections(overview: overview, failures: failures, report: report)
            }
            .pageColumn()
        }
        #endif
    }

    @ViewBuilder private func sections(overview: ProvidersOverview, failures: [String], report: UsageReport?) -> some View {
        #if os(iOS)
        Text(overview.status).font(Theme.body).foregroundStyle(Theme.secondary).padding(.bottom, Space.p20)
        #endif
        if !failures.isEmpty {
            Callout(.warning, title: failures.count == 1 ? "A machine didn’t report its usage"
                        : "\(failures.count) machines didn’t report their usage",
                    message: failures.joined(separator: "\n"))
                .padding(.bottom, Space.p12)
        }
        if let changeError {
            Callout(.danger, title: "The change didn’t go through", message: changeError)
                .padding(.bottom, Space.p12)
                .accessibilityIdentifier("providers-change-error")
        }
        ProvidersPage(overview: overview, actions: ProvidersPage.Actions(
            open: { pages.open(.account(loginId: $0.id)) },
            signIn: { fleet.relogin($0.accountId, on: $0.place.hostId) },
            retry: { fleet.retry($0) },
            fix: { fixing = $0 },
            install: { fleet.install($0.provider, on: $0.hostId) },
            setUp: { presented = .setUp },
            addAccount: { sheet = .addAccount },
            add: { presented = .add($0) },
            target: { LoginTarget($0, machines: fleet.machines) },
            rename: { login, target in
                label = login.subtitle ?? (login.email == nil ? login.account.label : "")
                renaming = Change(login: login, target: target)
            },
            remove: { login, target, row in
                removing = target.removal(of: login, row: row, through: LoginChanges(fleet: fleet))
            }))
            .fixConfirmation($fixing, fleet: fleet)
        HerderVersionsSection(fleet: fleet).padding(.top, Space.p32)
        if !fleet.mcpMachines.isEmpty { McpServersSection(fleet: fleet).padding(.top, Space.p32) }
        if let report, !report.models.isEmpty { models(report.models).padding(.top, Space.p32) }
    }

    /// The week's tokens and dollars per model, folded away until asked for.
    private func models(_ rows: [UsageReport.ModelRow]) -> some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            Button { withAnimation(Motion.standard) { showsModels.toggle() } } label: {
                HStack(spacing: Space.p6) {
                    SectionHeader("Cost by model", count: rows.count)
                    Image(systemName: "chevron.right")
                        .font(Theme.caption).foregroundStyle(Theme.tertiary)
                        .rotationEffect(.degrees(showsModels ? 90 : 0))
                }
                .frame(minHeight: Theme.sectionHeight)
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            if showsModels {
                VStack(spacing: 0) {
                    ForEach(Array(rows.enumerated()), id: \.element.id) { index, row in
                        if index > 0 { RowDivider() }
                        HStack(spacing: Space.p12) {
                            ProviderMark(provider: row.provider, size: 13).frame(width: 16)
                            Text(row.model.isEmpty ? "Default" : row.model).font(Theme.monoSmall)
                                .lineLimit(1).truncationMode(.middle)
                                .frame(maxWidth: .infinity, alignment: .leading)
                            Text(UsageReport.tokens(row.amount.tokens)).foregroundStyle(Theme.secondary)
                                .frame(width: 64, alignment: .trailing)
                            Text(UsageReport.dollars(row.amount)).frame(width: 72, alignment: .trailing)
                        }
                        .font(Theme.body.monospacedDigit())
                        .foregroundStyle(Theme.text)
                        .padding(.horizontal, Theme.cellPadding)
                        .frame(minHeight: Theme.rowHeight)
                    }
                }
                .surface()
            }
        }
    }
}

/// The Providers page's sections, from its overview and the week's usage: what needs the user,
/// the accounts by provider, those through a hub apart from each machine's own, and the CLI
/// versions matrix. Each section and each account row is its own view, so a List on iPhone
/// gives each row its swipe; the Mac stacks them.
struct ProvidersPage: View {
    /// What the page's buttons do.
    struct Actions {
        let open: (ProviderAccounts.Login) -> Void
        let signIn: (ProvidersOverview.SignedOut) -> Void
        let retry: (JobKey) -> Void
        /// Starts a session on the machine that fixes a failed install.
        let fix: (JobKey) -> Void
        let install: (ProviderVersions.Cell) -> Void
        let setUp: () -> Void
        let addAccount: () -> Void
        /// Adds an account of a provider, from its group's Add….
        var add: (Herder.Provider) -> Void = { _ in }
        /// What the user may rename and remove of a login; nil where they own none of it.
        var target: (ProviderAccounts.Login) -> LoginTarget? = { _ in nil }
        var rename: (ProviderAccounts.Login, LoginTarget) -> Void = { _, _ in }
        /// Asks before removing a login; from the given machine, when it is on several.
        var remove: (ProviderAccounts.Login, LoginTarget, AccountMachine?) -> Void = { _, _, _ in }
    }

    let overview: ProvidersOverview
    let actions: Actions
    /// The failed installs whose output is shown.
    @State private var details: Set<JobKey> = []

    var body: some View {
        if overview.needsAttention { attention.padding(.bottom, Space.p32) }
        let groups = overview.accounts.groups
        if groups.isEmpty {
            empty
        } else {
            VStack(alignment: .leading, spacing: Space.p20) {
                Text("herder moves a session to the next account when one runs out. A hub login works on every machine of its hub; a machine login only on its own machine.")
                    .font(Theme.body).foregroundStyle(Theme.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                ForEach(groups) { group in
                    VStack(alignment: .leading, spacing: Space.p8) {
                        SectionHeader(title: ModelCatalog.providerName(group.provider), count: group.logins.count) {
                            Button("Add…") { actions.add(group.provider) }.buttonStyle(.secondary)
                                .accessibilityLabel("Add a \(ModelCatalog.providerName(group.provider)) account")
                        }
                        SettingsGroup {
                            // The hub's logins first, then each machine's own.
                            let logins = group.throughHub + group.own
                            ForEach(Array(logins.enumerated()), id: \.element.id) { index, login in
                                if index > 0 { RowDivider() }
                                row(login)
                            }
                        }
                    }
                }
                if !overview.gaps.isEmpty { gaps }
            }
        }
        if !overview.versions.rows.isEmpty {
            ProvidersSection(title: "CLI versions") {
                VersionMatrix(overview: overview, act: actions.install, retry: actions.retry, fix: actions.fix)
            }
            .padding(.top, Space.p32)
        }
    }

    private func row(_ login: ProviderAccounts.Login) -> some View {
        var rename: (() -> Void)?
        var removals: [ProviderAccountRow.Removal] = []
        if let target = actions.target(login) {
            removals = ProviderAccountRow.removals(target) { actions.remove(login, target, $0) }
            if LoginTarget.renamable(login) { rename = { actions.rename(login, target) } }
        }
        return ProviderAccountRow(login: login, open: { actions.open(login) }, rename: rename, removals: removals)
    }

    // MARK: Needs you

    /// Signed-out accounts and failed installs, each a callout with its fix beside it.
    private var attention: some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader("Needs you", count: overview.signedOut.count + overview.failedInstalls.count,
                          tint: Theme.attention)
                .frame(minHeight: Theme.sectionHeight)
            ForEach(overview.signedOut) { signedOut in
                Callout(tone: .warning,
                        title: "\(ModelCatalog.providerName(signedOut.login.provider)) · \(signedOut.login.title) is signed out on \(signedOut.place.name)",
                        message: Self.signedOutDetail(signedOut.place.signedOutSince)) {
                    Button("Sign In Again") { actions.signIn(signedOut) }
                        .buttonStyle(.secondary)
                        .disabled(!signedOut.place.owner || !signedOut.place.connected)
                        .help(!signedOut.place.owner ? "Only the machine’s owner can sign in on it."
                              : signedOut.place.connected ? "" : "\(signedOut.place.name) is not connected.")
                }
            }
            ForEach(overview.failedInstalls) { failed in
                Callout(tone: .danger,
                        title: "\(ModelCatalog.providerName(failed.provider)) failed to install on \(failed.machine)",
                        message: failed.message) {
                    Button("Retry") { actions.retry(failed.key) }.buttonStyle(.secondary)
                    if overview.fixable.contains(failed.key) {
                        Button("Fix with AI…", systemImage: "sparkles") { actions.fix(failed.key) }.buttonStyle(.secondary)
                    }
                    if !failed.output.isEmpty {
                        Button(details.contains(failed.key) ? "Hide Output" : "Show Output") {
                            if details.contains(failed.key) { details.remove(failed.key) } else { details.insert(failed.key) }
                        }
                        .buttonStyle(.ghost)
                    }
                }
                if details.contains(failed.key) { FailureOutput(text: failed.output) }
            }
        }
    }

    /// "Sessions there fail until it signs in again · signed out 14 min ago".
    nonisolated static func signedOutDetail(_ since: Date?) -> String {
        let fails = "Sessions there fail until it signs in again"
        guard let since else { return fails }
        return "\(fails) · signed out \(since.formatted(.relative(presentation: .named, unitsStyle: .abbreviated)))"
    }

    /// The accounts some machines lack: one quiet line, worth setting up, not urgent; which
    /// machines, on hover.
    private var gaps: some View {
        HStack(spacing: Space.p6) {
            Image(systemName: "info.circle")
            Text(overview.gaps.title).lineLimit(1)
            Button("Set Up…") { actions.setUp() }
                .buttonStyle(.ghost)
                .controlSize(.small)
                .accessibilityIdentifier("providers-set-up")
        }
        .font(Theme.meta)
        .foregroundStyle(Theme.tertiary)
        .help(overview.gaps.detail)
    }

    private var empty: some View {
        EmptyState(symbol: "person.crop.circle.badge.plus", title: "No accounts yet",
                   message: "Add a Claude, Codex, Cursor or OpenCode login to run sessions on your machines.") {
            Button("Add account") { actions.addAccount() }.buttonStyle(.primary)
        }
    }
}

/// A login in the Providers list, as a group's row: its email (or label), a line saying what
/// kind of login it is and where it works, so a hub login and a machine login of one email
/// never read alike; what is left of its tightest limit window and its state. The row opens
/// the login's page; its ⋯ menu, and a right-click, rename and remove it where the user owns
/// it.
struct ProviderAccountRow: View {
    let login: ProviderAccounts.Login
    let open: () -> Void
    var rename: (() -> Void)?
    /// What its menu removes, each named for where from: one of the hub's logins from the hub,
    /// a machine's login from one machine.
    var removals: [Removal] = []
    @Environment(\.touchLayout) private var touch
    @State private var hovered = false

    struct Removal {
        let title: String
        let action: () -> Void
    }

    /// The removals `target` offers, each asking first through `ask` with the machine it is from:
    /// "Delete Hub Login…", or "Remove from trash-can-01…" for each machine.
    static func removals(_ target: LoginTarget, ask: @escaping (AccountMachine?) -> Void) -> [Removal] {
        switch target {
        case .hubLogin: [Removal(title: "Delete Hub Login…") { ask(nil) }]
        case .accounts(let rows): rows.map { row in Removal(title: "Remove from \(row.place.name)…") { ask(row) } }
        }
    }

    var body: some View {
        // DataRow's anatomy, with a scope line it can't draw: the scope's glyph, and every name
        // in it whole, wrapping rather than cut, as this line is what tells two logins of one
        // email apart.
        HStack(spacing: Space.p12) {
            Button(action: open) { main }.buttonStyle(.plain)
            MoreMenu(help: "Actions for \(login.title)") { menuItems }.controlSize(.small)
        }
        .padding(.horizontal, Theme.cellPadding)
        .padding(.vertical, Space.p8)
        .frame(minHeight: Theme.tallRowHeight)
        .background(hovered ? Theme.hover : .clear)
        .onHover { hovered = $0 }
        .animation(Motion.quick, value: hovered)
        .contextMenu { menuItems }
        #if os(iOS)
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            // No destructive role: the row stays until the user confirms and the machines drop it.
            // On several machines, its page asks which.
            if let removal = removals.first {
                Button(login.hubLogin != nil ? "Delete" : "Remove", systemImage: "trash",
                       action: removals.count == 1 ? removal.action : open)
                    .tint(Theme.danger)
            }
            if let rename { Button("Rename", systemImage: "pencil", action: rename).tint(Theme.secondary) }
        }
        #endif
        .accessibilityIdentifier("providers.accounts.\(login.id)")
    }

    private var main: some View {
        HStack(spacing: Space.p12) {
            ProviderMark(provider: login.provider, size: 15)
                .frame(width: 28, height: 28)
                .background(Theme.raised, in: .circle)
            VStack(alignment: .leading, spacing: Space.p2) {
                NameText(text: login.title, font: Theme.label, lineLimit: 2).truncationMode(.middle)
                HStack(alignment: .firstTextBaseline, spacing: Space.p4) {
                    Image(systemName: Self.scope(login).symbol).imageScale(.small)
                    NameText(text: Self.subtitle(login), font: Theme.meta, color: Theme.secondary)
                }
                .foregroundStyle(Theme.secondary)
                // On iPhone the state takes its own line, so the scope line has the row's width.
                if touch { HStack(spacing: Space.p8) { accessories }.padding(.top, Space.p2) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .layoutPriority(1)
            if !touch { HStack(spacing: Space.p6) { accessories }.fixedSize() }
        }
        .contentShape(.rect)
    }

    /// What is left of its tightest window, and its state.
    @ViewBuilder private var accessories: some View {
        if !login.signedOutEverywhere, let tightest = login.tightest {
            HStack(spacing: Space.p6) {
                HeadroomMeter(window: tightest.window, height: 4).frame(width: 44)
                Text("\(Int(tightest.window.percentLeft.rounded()))%").font(Theme.meta.monospacedDigit())
                    .foregroundStyle(tightest.window.headroom == .plenty ? Theme.secondary : tightest.window.headroom.color)
                    .frame(width: 32, alignment: touch ? .leading : .trailing)
            }
            .help("\(tightest.label) window: \(Int(tightest.window.percentLeft.rounded()))% left")
        }
        let state = Self.state(login)
        Badge(state.text, tone: state.tone, dot: true).frame(minWidth: touch ? nil : 72, alignment: .leading)
    }

    /// Where it works, as the removal's Where row draws it: a hub's glyph or a machine's.
    nonisolated static func scope(_ login: ProviderAccounts.Login) -> Scope {
        login.throughHub ? .hub(login.hub?.name ?? "") : .machine(login.on.first?.name ?? "")
    }

    @ViewBuilder private var menuItems: some View {
        Button("Open", systemImage: "arrow.right.circle", action: open)
        if let email = login.email {
            Button("Copy Email", systemImage: "doc.on.doc") { Clipboard.string = email }
        }
        if let rename { Button("Rename…", systemImage: "pencil", action: rename) }
        if !removals.isEmpty { Divider() }
        ForEach(removals, id: \.title) { removal in
            Button(removal.title, systemImage: "trash", role: .destructive, action: removal.action)
        }
    }

    /// "Hub login · all machines on home-hub", "Machine login · Work · studio-mac, trash-can-01":
    /// what kind of login it is, its label when it says more than its email, and where it works.
    nonisolated static func subtitle(_ login: ProviderAccounts.Login) -> String {
        let hub = login.hub.map { "all machines on \($0.name)" } ?? "all machines on its hub"
        let parts: [String?] = if login.isHubProxy {
            ["Hub", hub]
        } else if login.hubLogin != nil {
            ["Hub login", login.subtitle, hub]
        } else if login.endpoint != nil {
            ["Endpoint", login.machines]
        } else {
            ["Machine login", login.subtitle, login.machines]
        }
        return parts.compactMap(\.self).filter { !$0.isEmpty }.joined(separator: " · ")
    }

    /// The login's state as a dot and a word: signed out somewhere, fallback-only, else ready.
    nonisolated static func state(_ login: ProviderAccounts.Login) -> (text: String, tone: Tone) {
        if login.on.contains(where: { !$0.signedOut.isEmpty }) { return ("Signed out", .warning) }
        if !login.fallbackOn.isEmpty { return ("Fallback", .neutral) }
        return ("Ready", .success)
    }
}

/// The column widths the Providers page's tables share, so their columns line up down the page:
/// a flexible first column, then the account table's four.
enum ProvidersColumns {
    static let machines: CGFloat = 110
    static let wide: CGFloat = 190
    static let narrow: CGFloat = 130
    static let last: CGFloat = 72
    /// What a limit's bar takes in a cell, and a narrow table's limit column: bar and percent.
    static let bar: CGFloat = 80
    static let narrowLimit: CGFloat = 124
    /// The tables' gap between columns: the layout grid's.
    static let spacing = Theme.cellPadding
    /// The room the four take after the first column, gaps between them included.
    static let trailing = machines + wide + narrow + last + 3 * spacing
    /// The narrowest a table with all of them takes: below it, a table keeps fewer columns.
    static let wideTable = 200 + spacing + trailing

    /// The width of each of `count` even columns in that room; never under the machines column.
    static func even(_ count: Int) -> CGFloat {
        guard count > 0 else { return trailing }
        return max(machines, (trailing - CGFloat(count - 1) * spacing) / CGFloat(count))
    }
}

/// A section of the Providers page: its heading, a quiet note beside it, its actions on the
/// right, then its content.
struct ProvidersSection<Actions: View, Content: View>: View {
    let title: String
    var count: Int?
    var note: String?
    @ViewBuilder var actions: Actions
    @ViewBuilder var content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            HStack(alignment: .center, spacing: Space.p8) {
                // The heading keeps its line; the note goes where the actions leave no room for it.
                ViewThatFits(in: .horizontal) {
                    HStack(alignment: .firstTextBaseline, spacing: Space.p8) {
                        SectionHeader(title, count: count).fixedSize()
                        if let note { Text(note).font(Theme.meta).foregroundStyle(Theme.tertiary).fixedSize() }
                    }
                    SectionHeader(title, count: count).fixedSize()
                }
                Spacer(minLength: Space.p8)
                actions
            }
            .frame(minHeight: Theme.sectionHeight)
            content
        }
    }
}

extension ProvidersSection where Actions == EmptyView {
    init(title: String, count: Int? = nil, note: String? = nil, @ViewBuilder content: () -> Content) {
        self.init(title: title, count: count, note: note, actions: { EmptyView() }, content: content)
    }
}

/// The provider CLIs as a table, a row per provider with the latest version beside its name
/// and an even column per machine, lined up under the accounts table's; where that does not
/// fit, a list per provider. `act` installs or updates one, `retry` runs a failed install again.
struct VersionMatrix: View {
    let overview: ProvidersOverview
    let act: (ProviderVersions.Cell) -> Void
    let retry: (JobKey) -> Void
    let fix: (JobKey) -> Void

    var body: some View {
        let machines = overview.versions.rows.first?.cells ?? []
        ViewThatFits(in: .horizontal) {
            SortableTable("providers.versions", rows: overview.versions.rows, sortedBy: TableSort(column: "CLI"),
                          columns: columns(machines))
                .frame(minWidth: 160 + CGFloat(machines.count) * (ProvidersColumns.even(machines.count) + ProvidersColumns.spacing))
            list
        }
    }

    private func columns(_ machines: [ProviderVersions.Cell]) -> [SortableColumn<ProviderVersions.Row>] {
        let width = ProvidersColumns.even(machines.count)
        return [SortableColumn("CLI") { provider($0) }]
            + machines.indices.map { index in
                SortableColumn<ProviderVersions.Row>(machines[index].machine, width: width) { row in
                    if row.cells.indices.contains(index) {
                        let cell = row.cells[index]
                        MatrixCell(cell: cell, job: overview.job(cell), act: act, retry: retry, fix: fixer(cell))
                    }
                }
            }
    }

    private var list: some View {
        VStack(spacing: 0) {
            ForEach(overview.versions.rows) { row in
                VStack(alignment: .leading, spacing: Space.p8) {
                    provider(row)
                    ForEach(row.cells) { cell in
                        HStack(spacing: Space.p8) {
                            NameText(text: cell.machine, color: Theme.secondary)
                            Spacer(minLength: Space.p8)
                            MatrixCell(cell: cell, job: overview.job(cell), act: act, retry: retry, fix: fixer(cell))
                        }
                        .frame(minHeight: ControlHeight.sm)
                    }
                }
                .padding(.vertical, Space.p12)
                .overlay(alignment: .top) { Rectangle().fill(Theme.stroke).frame(height: 1) }
            }
        }
    }

    /// Fix with AI for the cell's failed install, where it is offered.
    private func fixer(_ cell: ProviderVersions.Cell) -> ((JobKey) -> Void)? {
        overview.fixable.contains(JobKey(hostId: cell.hostId, kind: .install(cell.provider))) ? fix : nil
    }

    private func provider(_ row: ProviderVersions.Row) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: Space.p8) {
            ProviderMark(provider: row.provider, size: 14).alignmentGuide(.firstTextBaseline) { $0[.bottom] - 2 }
            Text(ModelCatalog.providerName(row.provider)).font(Theme.title).foregroundStyle(Theme.text)
            if let latest = row.latest {
                Text("latest \(latest)").font(Theme.monoSmall).foregroundStyle(Theme.tertiary)
                    .help("The newest release any machine or its vendor reports")
            }
        }
        .lineLimit(1)
    }
}

/// One CLI on one machine in the matrix: its version, with a check when current; when outdated
/// an up arrow and Update; when missing, Install; while this device installs it, the job's
/// progress; when that failed, Retry, and Fix with AI where it is offered.
struct MatrixCell: View {
    let cell: ProviderVersions.Cell
    let job: JobProgress?
    let act: (ProviderVersions.Cell) -> Void
    let retry: (JobKey) -> Void
    /// Fix with AI for a failed install; nil where it is not offered.
    var fix: ((JobKey) -> Void)?

    var body: some View {
        HStack(spacing: Space.p6) {
            switch job {
            case .queued?:
                Badge("Queued")
            case .starting?, .installing?:
                Image(systemName: "arrow.triangle.2.circlepath").font(Theme.caption)
                    .foregroundStyle(Theme.running)
                    .symbolEffect(.rotate, options: .repeating)
                Text(cell.state == .missing ? "Installing…" : "Updating…").font(Theme.meta)
                    .foregroundStyle(Theme.secondary)
            case .failed(let message)?:
                let key = JobKey(hostId: cell.hostId, kind: .install(cell.provider))
                Badge("Failed", tone: .danger).help(message)
                Button("Retry") { retry(key) }.buttonStyle(.secondary).controlSize(.small)
                if let fix { IconButton(symbol: "sparkles", help: "Fix with AI…") { fix(key) }.controlSize(.small) }
            case .installed?, .updated?, .upToDate?:
                check
                Text(cell.version ?? "").font(Theme.monoSmall).foregroundStyle(Theme.tertiary)
                Text("just now").font(Theme.meta).foregroundStyle(Theme.tertiary)
            default:
                version
            }
        }
        .lineLimit(1)
        .accessibilityElement(children: .combine)
    }

    @ViewBuilder private var version: some View {
        switch cell.state {
        case .current:
            check
            Text(cell.version ?? "").font(Theme.monoSmall).foregroundStyle(Theme.tertiary)
        case .unknown:
            Text(cell.version ?? "Installed").font(Theme.monoSmall).foregroundStyle(Theme.secondary)
        case .outdated:
            Image(systemName: "arrow.up.circle.fill").font(Theme.caption).foregroundStyle(Theme.attention)
                .help(cell.available.map { "\($0) is out" } ?? "An update is out")
                .accessibilityLabel("Outdated")
            Text(cell.version ?? "").font(Theme.monoSmall).foregroundStyle(Theme.text)
            action
        case .missing:
            Text("Not installed").font(Theme.meta).foregroundStyle(Theme.tertiary)
            action
        }
    }

    private var check: some View {
        Image(systemName: "checkmark").font(Theme.caption).foregroundStyle(Theme.success)
            .accessibilityLabel("Current")
    }

    @ViewBuilder private var action: some View {
        if cell.action != nil { CellAction(cell: cell, act: act) }
    }
}

/// The logins missing on machines whose owner this device is: what the one set-up banner
/// counts, and the set-up sheet lists.
struct SetUpGaps: Equatable {
    struct Gap: Equatable, Identifiable {
        let login: ProviderAccounts.Login
        let machines: [ProviderAccounts.Place]

        var id: String { login.id }
    }

    let gaps: [Gap]

    init(_ accounts: ProviderAccounts) {
        gaps = accounts.groups.flatMap(\.logins).compactMap { login in
            let machines = login.missing.filter(\.owner)
            return machines.isEmpty ? nil : Gap(login: login, machines: machines)
        }
    }

    var isEmpty: Bool { gaps.isEmpty }

    var title: String {
        gaps.count == 1 ? "1 account isn’t on every machine" : "\(gaps.count) accounts aren’t on every machine"
    }

    /// The machines that lack one, by name.
    var detail: String {
        let names = gaps.flatMap { $0.machines.map(\.name) }.reduce(into: [String]()) { names, name in
            if !names.contains(name) { names.append(name) }
        }
        let list = names.count <= 1 ? names.joined()
            : names.dropLast().joined(separator: ", ") + " and " + names[names.count - 1]
        return "Set them up on \(list), so sessions there can use them and fail over to them."
    }
}

/// Every login missing on a machine, each with a way to set it up there: the provider's own
/// login on that machine, after its installer when the CLI is missing. Setting one up hands
/// it to `open`, which shows its login in this sheet's place.
// screen: provider-setup
struct SetUpSheet: View {
    let fleet: Fleet
    let open: (ProvidersView.Setup) -> Void

    var body: some View {
        let gaps = SetUpGaps(ProviderAccounts(machines: fleet.machines))
        SheetScaffold(title: "Set Up on Other Machines", hint: "herder runs the provider’s own login on each machine.") {
            if gaps.isEmpty {
                EmptyState(symbol: "checkmark.circle", title: "Every account is on every machine")
            }
            ForEach(gaps.gaps) { gap in
                SettingsList(title: ModelCatalog.providerName(gap.login.provider)) {
                    HStack(spacing: Space.p12) {
                        ProviderMark(provider: gap.login.provider, size: 16)
                        VStack(alignment: .leading, spacing: Space.p2) {
                            Text(gap.login.title).font(Theme.title).foregroundStyle(Theme.text)
                                .lineLimit(1).truncationMode(.middle)
                            Text("On \(gap.login.on.map(\.name).joined(separator: ", "))").font(Theme.meta)
                                .foregroundStyle(Theme.tertiary).lineLimit(1)
                        }
                        Spacer(minLength: Space.p8)
                    }
                    .padding(.horizontal, Theme.cellPadding)
                    .frame(minHeight: Theme.tallRowHeight)
                    ForEach(gap.machines) { place in
                        RowDivider()
                        SetUpRow(fleet: fleet, login: gap.login, place: place, open: open)
                    }
                }
            }
        } footer: {
            Spacer()
        }
    }
}

/// A machine that lacks a login, and the button that sets it up there.
struct SetUpRow: View {
    let fleet: Fleet
    let login: ProviderAccounts.Login
    let place: ProviderAccounts.Place
    let open: (ProvidersView.Setup) -> Void

    var body: some View {
        HStack(spacing: Space.p12) {
            Image(systemName: Scope.machine(place.name).symbol).foregroundStyle(Theme.tertiary).frame(width: 16)
            Text(place.name).font(Theme.body).foregroundStyle(Theme.text).lineLimit(1)
            Spacer(minLength: Space.p8)
            if !place.connected {
                Text("Not connected").font(Theme.meta).foregroundStyle(Theme.tertiary)
            }
            Button(place.needsInstall ? "Install & Set Up" : "Set Up") {
                let taken = AccountDraft.taken(on: fleet.machines.first { $0.hostId == place.hostId },
                                               pending: fleet.activity.pendingIds(on: place.hostId))
                if place.needsInstall { fleet.install(login.provider, on: place.hostId) }
                open(ProvidersView.Setup(hostId: place.hostId, draft: login.draft(taken: taken)))
            }
            .buttonStyle(.secondary)
            .controlSize(.small)
            .disabled(!place.connected || !place.owner)
        }
        .padding(.horizontal, Theme.cellPadding)
        .frame(minHeight: Theme.rowHeight)
    }
}

/// One CLI on one machine: its version, quiet when current, and the install or update herder
/// can run; why not, on hover, when it cannot.
struct VersionCell: View {
    let cell: ProviderVersions.Cell
    /// Whether to show the version an update brings; off where the row says it.
    var showsAvailable = true
    let act: (ProviderVersions.Cell) -> Void

    var body: some View {
        HStack(spacing: Space.p6) {
            switch cell.state {
            case .missing:
                Text("Not installed").font(Theme.meta).foregroundStyle(Theme.tertiary)
            case .outdated:
                Image(systemName: "arrow.up.circle.fill").font(Theme.caption).foregroundStyle(Theme.attention)
                Text(cell.version ?? "").font(Theme.monoSmall).foregroundStyle(Theme.text)
                if showsAvailable, let available = cell.available {
                    Text("→ \(available)").font(Theme.monoSmall).foregroundStyle(Theme.attention)
                        .help("Update available → \(available)")
                }
            case .current, .unknown:
                Text(cell.version ?? "Installed").font(Theme.monoSmall).foregroundStyle(Theme.secondary)
            }
            if cell.action != nil { CellAction(cell: cell, act: act) }
        }
        .lineLimit(1)
        .accessibilityElement(children: .combine)
    }
}

/// A CLI's Install or Update, as a small button; dimmed, with why on hover, only when it
/// cannot run.
struct CellAction: View {
    let cell: ProviderVersions.Cell
    let act: (ProviderVersions.Cell) -> Void

    var body: some View {
        if let action = cell.action {
            Button(action.title) { act(cell) }
                .buttonStyle(.secondary)
                .controlSize(.small)
                .disabled(cell.blocked != nil)
                .help(cell.blocked ?? "\(action.title) \(ModelCatalog.providerName(cell.provider)) on \(cell.machine)")
        }
    }
}

extension Headroom {
    /// Quiet with room to spare, as most windows have; the warning colour once low, the
    /// failure colour nearly out, so only a window that needs a look takes colour.
    var color: Color {
        switch self {
        case .plenty: Theme.secondary
        case .low: Theme.attention
        case .nearlyOut: Theme.failure
        }
    }
}

/// What is left of a limit window: a short track filled with what is left, in its headroom's
/// colour, so it shrinks as the window is used and reads the same way as its "% left". Every
/// limit in the Providers area and on a machine's page draws with it.
struct HeadroomMeter: View {
    let window: WindowLeft
    var height: CGFloat = 6

    var body: some View {
        GeometryReader { geometry in
            ZStack(alignment: .leading) {
                Capsule().fill(Theme.raised)
                Capsule().fill(window.headroom.color)
                    .frame(width: geometry.size.width * min(window.percentLeft, 100) / 100)
            }
        }
        .frame(height: height)
        .accessibilityHidden(true)
    }
}

/// A failed job's last lines of output, as its card's details show them.
struct FailureOutput: View {
    let text: String

    var body: some View {
        ScrollView {
            TranscriptText(text, style: .caption, monospaced: true, color: Theme.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(Space.p12)
        }
        .defaultScrollAnchor(.bottom)
        .frame(maxHeight: 220)
        .background(.card, in: .rect(cornerRadius: Radius.lg))
    }
}
