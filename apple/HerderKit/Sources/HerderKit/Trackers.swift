import Herder
import SwiftUI

// Basecamp and Jira, each a hub integration (docs/specs/trackers.md), as the Linux app's
// `trackers.rs`. Each has its row in Integrations, opening its page on a hub: while it is off,
// owners turn it on; while it is on, the page holds your connection, the project connection, a
// guide to the owner's OAuth app, how the hub's last check of the tracker went, and Turn off. A
// Jira project connection may use an API token instead, put on the hub as a secret first and
// then named. A project's settings open its tasks on each hub: its sources, the prompt they
// start with, At once, and the provider, model, account and permission they run with.

extension Tracker {
    /// The trackers, in Integrations' order.
    static let all: [Tracker] = [.basecamp, .jira]

    var name: String {
        switch self {
        case .basecamp: "Basecamp"
        case .jira: "Jira"
        }
    }

    /// For accessibility identifiers and the logo's file: "basecamp".
    var slug: String {
        switch self {
        case .basecamp: "basecamp"
        case .jira: "jira"
        }
    }

    /// Its tile in Integrations.
    var integration: Integration {
        switch self {
        case .basecamp: Integration(id: "com.basecamp", name: "Basecamp", logo: "basecamp", brand: 0x1D2D35, installs: nil)
        case .jira: Integration(id: "com.atlassian.jira", name: "Jira", logo: "jira", brand: 0x0052CC, installs: nil)
        }
    }
}

/// How the tracker pages say things, the same words as the Linux app's `trackers.rs`.
enum TrackerWords {
    /// The hub's secret set for what it signs in to trackers with, which no host can be granted.
    static let secretSet = "trackers"
    /// The hub secret a Jira API token is put in before `connect_tracker` names it.
    static let tokenSecret = "JIRA_API_TOKEN"
    /// The most a project's At once offers.
    static let mostAtOnce = 20

    static func method(_ method: ConnectionMethod) -> String {
        switch method {
        case .oauth: "OAuth"
        case .apiToken: "API token"
        }
    }

    /// What a connection's row says under its account's name: "Acme · OAuth · since
    /// 3 Dec 2026", or why it must be connected again; and its dot's tone.
    static func connection(_ connection: TrackerConnection) -> (text: String, tone: Tone) {
        if let error = connection.error { return ("Connect again: \(error)", .danger) }
        var parts = [connection.site, method(connection.method)]
        if let date = Timestamp.date(connection.connectedAt) {
            parts.append("since \(date.formatted(.dateTime.day().month(.abbreviated).year()))")
        }
        return (parts.joined(separator: " · "), .success)
    }

    /// The secrets the hub reads the owner's OAuth app from: its client id, then its secret.
    static func appSecrets(_ tracker: Tracker) -> (id: String, secret: String) {
        switch tracker {
        case .basecamp: ("BASECAMP_CLIENT_ID", "BASECAMP_CLIENT_SECRET")
        case .jira: ("JIRA_CLIENT_ID", "JIRA_CLIENT_SECRET")
        }
    }

    /// The address the owner's OAuth app sends people back to.
    static func callback(_ publicURL: String) -> String {
        var base = publicURL
        while base.hasSuffix("/") { base.removeLast() }
        return base + "/trackers/callback"
    }

    /// Where the owner registers the OAuth app, and what it needs beyond the callback.
    static func appStep(_ tracker: Tracker) -> String {
        switch tracker {
        case .basecamp:
            "Register an app at [launchpad.37signals.com/integrations](https://launchpad.37signals.com/integrations)."
        case .jira:
            "Create an OAuth 2.0 (3LO) app at [developer.atlassian.com/console/myapps](https://developer.atlassian.com/console/myapps/), and give it the Jira API’s read:jira-work, write:jira-work and read:jira-user scopes."
        }
    }

    /// A source as its row says it: its tracker and project, then what narrows it.
    static func source(_ source: TaskSource) -> (title: String, detail: String) {
        let detail: String = switch (source.tracker, source.filter) {
        case (.basecamp, nil): "Every to-do assigned to herder"
        case (.basecamp, let id?): "To-dos assigned to herder in \(source.filterName ?? id)"
        case (.jira, nil): defaultJiraJql()
        case (.jira, let jql?): jql
        }
        return ("\(source.tracker.name) · \(source.name)", detail)
    }

    /// The source a picked tracker project makes: narrowed to the Basecamp list `list`, or by
    /// the JQL typed, none when it is the default.
    static func source(_ tracker: Tracker, project: TrackerProject, list: TrackerList?, jql: String) -> TaskSource {
        switch tracker {
        case .basecamp:
            return TaskSource(tracker: tracker, trackerProject: project.id, name: project.name,
                              filter: list?.id, filterName: list?.name)
        case .jira:
            let typed = jql.trimmingCharacters(in: .whitespacesAndNewlines)
            let filter = typed.isEmpty || typed == defaultJiraJql() ? nil : typed
            return TaskSource(tracker: tracker, trackerProject: project.id, name: project.name,
                              filter: filter, filterName: nil)
        }
    }

    /// The template a project keeps from what was typed: none when it is the default's or blank.
    static func template(_ typed: String) -> String? {
        let trimmed = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        let standard = defaultTaskTemplate().trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty || trimmed == standard ? nil : typed
    }
}

/// A tracker on a hub, for its page: how it stands for the asking person, and for owners the
/// hub's public URL and whether its OAuth app is saved. Each change goes to the hub; what it
/// answers is shown.
@MainActor @Observable
final class HubTracker {
    typealias Send = @MainActor (CommandBody) async throws -> CommandResult

    let hub: HostId
    let tracker: Tracker
    private let send: Send
    private(set) var integration: Load<TrackerIntegration> = .asking
    /// The hub's public URL, where the callback starts; `.some(nil)` while web artifacts are off,
    /// `nil` until asked.
    private(set) var publicURL: String??
    /// Whether the `trackers` set holds the OAuth app's client id and secret; `nil` until asked.
    private(set) var appSaved: Bool?

    init(hub: HostId, tracker: Tracker, send: @escaping Send) {
        self.hub = hub
        self.tracker = tracker
        self.send = send
    }

    /// `tracker` on `hub`, sent through `fleet`.
    convenience init(fleet: Fleet, hub: HostId, tracker: Tracker) {
        let client = fleet.client
        self.init(hub: hub, tracker: tracker) { try await client.send(hostId: hub, command: $0) }
    }

    /// Asks the hub how the tracker stands; a failure shows only while nothing is known.
    func reload() async {
        do {
            integration = .loaded(try await answer(.getTrackerIntegration(tracker: tracker)))
        } catch {
            if case .loaded = integration { return }
            integration = .failed(describe(error))
        }
    }

    /// Asks the hub, for an owner, its public URL and whether the OAuth app is saved.
    func reloadSetup() async {
        if case .webArtifacts(let web)? = try? await send(.getWebArtifacts) {
            publicURL = .some(web.settings.enabled ? web.settings.publicUrl : nil)
        } else {
            publicURL = .some(nil)
        }
        if case .secrets(_, let secrets)? = try? await send(.listSecrets) {
            let names = TrackerWords.appSecrets(tracker)
            appSaved = [names.id, names.secret].allSatisfy { name in
                secrets.contains { $0.set == TrackerWords.secretSet && $0.name == name }
            }
        }
    }

    func setEnabled(_ enabled: Bool) async throws {
        integration = .loaded(try await answer(.setTrackerIntegration(tracker: tracker, enabled: enabled)))
    }

    /// Connects with OAuth: the address to sign in at, which the hub's callback follows.
    func authorize(_ scope: ConnectionScope) async throws -> String {
        guard case .trackerAuthorize(let url) = try await send(.connectTracker(tracker: tracker, scope: scope, auth: .oauth)) else {
            throw HerderError.Local(detail: "the hub did not say where to sign in")
        }
        return url
    }

    func disconnect(_ scope: ConnectionScope) async throws {
        integration = .loaded(try await answer(.disconnectTracker(tracker: tracker, scope: scope)))
    }

    /// Connects Jira's project connection with an API token: put on the hub as a secret, then
    /// named, so it never travels in the tracker command.
    func connectToken(site: String, email: String, token: String) async throws {
        try await putSecret(TrackerWords.tokenSecret, description: "Jira API token of \(email)", value: token)
        let auth = TrackerAuth.apiToken(site: site, email: email,
                                        secret: "\(TrackerWords.secretSet)/\(TrackerWords.tokenSecret)")
        integration = .loaded(try await answer(.connectTracker(tracker: .jira, scope: .project, auth: auth)))
    }

    /// Keeps the OAuth app's client id and secret as hub secrets.
    func saveApp(id: String, secret: String) async throws {
        let names = TrackerWords.appSecrets(tracker)
        try await putSecret(names.id, description: "\(tracker.name) OAuth app's client id", value: id)
        try await putSecret(names.secret, description: "\(tracker.name) OAuth app's client secret", value: secret)
        appSaved = true
    }

    /// Puts `value` as `name` in the hub's `trackers` set, creating the set when it lacks it.
    private func putSecret(_ name: String, description: String, value: String) async throws {
        guard case .secrets(let sets, _) = try await send(.listSecrets) else {
            throw HerderError.Local(detail: "the hub did not list its secrets")
        }
        if !sets.contains(where: { $0.name == TrackerWords.secretSet }) {
            _ = try await send(.createSecretSet(set: TrackerWords.secretSet, assertion: nil))
        }
        _ = try await send(.putSecret(set: TrackerWords.secretSet, name: name, description: description,
                                      value: value.trimmingCharacters(in: .whitespacesAndNewlines), assertion: nil))
    }

    private func answer(_ command: CommandBody) async throws -> TrackerIntegration {
        guard case .trackerIntegration(let integration) = try await send(command) else {
            throw HerderError.Local(detail: "the hub did not say how \(tracker.name) stands")
        }
        return integration
    }
}

/// How a tracker stands on a hub, for Integrations. A hub this device is not connected to can't
/// be reached, steadily, whatever was last read of it.
enum HubTrackerState: Equatable {
    case asking
    case on
    /// On, but the agent's tasks are not being found: what to do.
    case attention(String)
    case off
    case unreachable
    /// Its herder is too old for trackers: it is not listed.
    case tooOld
    case failed(String)

    @MainActor init(hub: Machine, model: HubTracker?) {
        if case .disconnected = hub.connection {
            self = .unreachable
            return
        }
        switch model?.integration {
        case .none, .some(.asking): self = .asking
        case .some(.failed(let why)): self = why == HerderError.newerHerder ? .tooOld : .failed(why)
        case .some(.loaded(let integration)): self = Self(integration)
        }
    }

    /// How `integration` stands: off, on, or on with something to fix.
    init(_ integration: TrackerIntegration) {
        guard integration.enabled else {
            self = .off
            return
        }
        if let project = integration.projectConnection {
            if project.error != nil {
                self = .attention("Connect again")
            } else if integration.error != nil {
                self = .attention("Last check failed")
            } else {
                self = .on
            }
        } else {
            self = .attention("No project connection")
        }
    }

    var isOn: Bool {
        switch self {
        case .on, .attention: true
        default: false
        }
    }

    /// "On", "On · Last check failed", "Off", "Can’t reach", or why it couldn't be read.
    var label: String {
        switch self {
        case .asking: ""
        case .on: "On"
        case .attention(let what): "On · \(what)"
        case .off: "Off"
        case .unreachable: "Can’t reach"
        case .tooOld: HerderError.newerHerder
        case .failed(let why): why
        }
    }

    var tone: Tone? {
        switch self {
        case .on: .success
        case .attention, .failed: .warning
        case .unreachable: .neutral
        case .asking, .off, .tooOld: nil
        }
    }
}

extension IntegrationStatus {
    /// Basecamp's or Jira's, from how it stands on each hub: "On", "On · Last check failed",
    /// "On for 2 hubs", "Off", "Can’t reach", or "Needs a hub" with none.
    static func tracker(_ hubs: [HubTrackerState]) -> IntegrationStatus {
        guard !hubs.isEmpty else { return IntegrationStatus(text: "Needs a hub") }
        let on = hubs.filter(\.isOn)
        if on.count == 1 { return IntegrationStatus(text: on[0].label, tone: on[0].tone) }
        if on.count > 1 {
            return IntegrationStatus(text: "On for \(on.count) hubs", tone: on.allSatisfy { $0 == .on } ? .success : .warning)
        }
        if hubs.allSatisfy({ $0 == .unreachable }) { return IntegrationStatus(text: HubTrackerState.unreachable.label, tone: .neutral) }
        if hubs.contains(.asking) { return IntegrationStatus(text: "") }
        if hubs.count == 1, case .failed = hubs[0] { return IntegrationStatus(text: hubs[0].label, tone: .warning) }
        return IntegrationStatus(text: "Off", setUp: true)
    }
}

/// A hub and how a tracker stands on it.
struct TrackerHub: Identifiable, Equatable {
    var id: HostId { hub.hostId }
    let hub: Machine
    let state: HubTrackerState
}

/// A tracker on each hub, as each was last read, for Integrations and its hub list.
@MainActor @Observable
final class HubsTrackers {
    let tracker: Tracker
    private(set) var models: [HostId: HubTracker]

    init(_ tracker: Tracker, _ models: [HostId: HubTracker] = [:]) {
        self.tracker = tracker
        self.models = models
    }

    /// Each of `hubs` with how the tracker stands on it, but those whose herder is too old.
    func listed(_ hubs: [Machine]) -> [TrackerHub] {
        hubs.map { TrackerHub(hub: $0, state: HubTrackerState(hub: $0, model: models[$0.hostId])) }
            .filter { $0.state != .tooOld }
    }

    /// Asks each of `hubs` this device is connected to again, all at once.
    func reload(_ hubs: [Machine], fleet: Fleet) async {
        let asked = hubs.filter { $0.connection == .connected }.map { hub in
            let model = models[hub.hostId] ?? HubTracker(fleet: fleet, hub: hub.hostId, tracker: tracker)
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

/// Basecamp or Jira, opened from Integrations with several hubs: one row for each, with how it
/// stands there, opening that hub's page (`TrackerPage`).
// screen: tracker-hubs
struct TrackerHubsPage: View {
    let fleet: Fleet
    let tracker: Tracker
    @State private var trackers: HubsTrackers
    @Environment(\.pages) private var pages

    init(fleet: Fleet, tracker: Tracker, models: [HostId: HubTracker] = [:]) {
        self.fleet = fleet
        self.tracker = tracker
        _trackers = State(initialValue: HubsTrackers(tracker, models))
    }

    var body: some View {
        let hubs = trackers.listed(fleet.scheduledJobsHubs)
        DetailPage(title: tracker.name) {
            VStack(alignment: .leading, spacing: Space.p8) {
                Text("Pick the hub that finds and runs the tasks.").font(Theme.meta).foregroundStyle(Theme.tertiary)
                SettingsGroup {
                    if hubs.isEmpty { EmptyRow(text: "No hub") }
                    ForEach(Array(hubs.enumerated()), id: \.element.id) { index, entry in
                        if index > 0 { RowDivider() }
                        DataRow(title: entry.hub.name, subtitle: entry.state.label,
                                open: { pages.open(.tracker(entry.hub.hostId, tracker)) }) {
                            EmptyView()
                        }
                        .subtitleDot(entry.state.tone)
                        .accessibilityIdentifier("\(tracker.slug)-\(entry.hub.hostId)")
                    }
                }
            }
        }
        .task(id: fleet.scheduledJobsHubs.map { "\($0.hostId) \($0.connection == .connected)" }) {
            await trackers.reload(fleet.scheduledJobsHubs, fleet: fleet)
        }
    }
}

/// A tracker on a hub, opened from Integrations. While it is off, owners turn it on; members are
/// told it is off. While it is on: how the hub's last check went, your connection, the project
/// connection, and for owners the OAuth app's guide and Turn off.
// screen: tracker
struct TrackerPage: View {
    let fleet: Fleet
    @State private var model: HubTracker
    @State private var refusal: String?
    @State private var note: String?
    @State private var addingToken = false
    @Environment(\.openURL) private var openURL

    init(fleet: Fleet, hub: HostId, tracker: Tracker) {
        self.init(fleet: fleet, model: HubTracker(fleet: fleet, hub: hub, tracker: tracker))
    }

    /// The page over `model`, for previews and tests.
    init(fleet: Fleet, model: HubTracker) {
        self.fleet = fleet
        _model = State(initialValue: model)
    }

    var body: some View {
        let machine = fleet.machines.first { $0.hostId == model.hub }
        let name = machine?.name ?? model.hub
        let owned = machine?.role == .owner
        let tracker = model.tracker
        DetailPage(title: tracker.name, status: status(on: name)) {
            IconButton(symbol: "arrow.clockwise", help: "Reload") { Task { await reload(owned: owned) } }
        } content: {
            switch model.integration {
            case .asking:
                ProgressView().controlSize(.small).frame(maxWidth: .infinity, minHeight: 120)
            case .failed(let why):
                Callout(tone: .danger, title: "Couldn’t read \(tracker.name) on \(name)", message: why) {
                    Button("Try again") { Task { await reload(owned: owned) } }.buttonStyle(.secondary)
                }
            case .loaded(let integration) where !integration.enabled:
                setup(owned: owned, hub: name)
            case .loaded(let integration):
                on(integration, owned: owned, hub: name)
            }
        }
        .task {
            await reload(owned: owned)
            // A connection made in the browser shows with no event.
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(5))
                await model.reload()
            }
        }
        .onChange(of: connections) { note = nil }
        .sheet(isPresented: $addingToken) {
            JiraTokenSheet(model: model, hubName: name)
        }
        .accessibilityIdentifier("tracker-\(tracker.slug)")
    }

    /// Who is connected, so a connection made in the browser ends the wait for it.
    private var connections: [String] {
        guard case .loaded(let integration) = model.integration else { return [] }
        return [integration.yourConnection?.accountName ?? "", integration.projectConnection?.accountName ?? ""]
    }

    private func status(on hub: String) -> String {
        guard case .loaded(let integration) = model.integration else { return "on \(hub)" }
        guard integration.enabled else { return "Off on \(hub)" }
        return "\(HubTrackerState(integration).label) · on \(hub)"
    }

    private func reload(owned: Bool) async {
        await model.reload()
        if owned { await model.reloadSetup() }
    }

    private func attempt(_ action: @escaping () async throws -> Void) {
        Task {
            do {
                try await action()
                refusal = nil
            } catch {
                refusal = describe(error)
            }
        }
    }

    private func connect(_ scope: ConnectionScope) {
        let tracker = model.tracker
        attempt {
            let url = try await model.authorize(scope)
            note = "Sign in to \(tracker.name) in your browser. This page shows the connection once \(tracker.name) sends you back."
            if let link = URL(string: url) { openURL(link) }
        }
    }

    /// The tracker while it is off: for owners, what it does and Turn on; for members, that it is off.
    @ViewBuilder private func setup(owned: Bool, hub: String) -> some View {
        let tracker = model.tracker
        if owned {
            let what = tracker == .basecamp ? "to-dos assigned to herder" : "issues your projects’ JQL matches"
            Text("Take work from \(tracker.name). \(hub) checks it every minute and starts a session on the \(what), on one of your machines marked 24/7, then posts the pull request back. Everyone sees the tasks assigned to them and starts one with Start.")
                .font(Theme.body).foregroundStyle(Theme.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if let refusal { Callout(.danger, title: "The hub refused", message: refusal) }
            HStack {
                Spacer()
                Button("Turn on") { attempt { try await model.setEnabled(true) } }
                    .buttonStyle(.primary)
                    .accessibilityIdentifier("tracker-turn-on")
            }
        } else {
            Callout(.neutral, title: "\(tracker.name) is off on \(hub)", message: "The hub’s owners turn it on.")
        }
    }

    @ViewBuilder private func on(_ integration: TrackerIntegration, owned: Bool, hub: String) -> some View {
        let tracker = model.tracker
        if let error = integration.error {
            Callout(.warning, title: "The hub’s last check of \(tracker.name) failed",
                    message: "\(error). It tries again within a minute.")
        }
        if let note { Callout(.info, title: "Finish in your browser", message: note) }
        if let refusal { Callout(.danger, title: "The hub refused", message: refusal) }
        connection(.yours, integration.yourConnection, may: true)
        connection(.project, integration.projectConnection, may: owned)
        if owned {
            TrackerAppGuide(model: model, hub: hub)
            HStack {
                Text("Turning it off stops finding and running \(tracker.name) tasks. The connections and projects’ sources are kept.")
                    .font(Theme.meta).foregroundStyle(Theme.tertiary)
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: Space.p12)
                DangerButton(title: "Turn off") { attempt { try await model.setEnabled(false) } }
                    .accessibilityIdentifier("tracker-turn-off")
            }
        }
    }

    /// Your connection or the project connection: who it is and how it stands, with Connect or
    /// Disconnect for whoever may change it.
    private func connection(_ scope: ConnectionScope, _ connection: TrackerConnection?, may: Bool) -> some View {
        let tracker = model.tracker
        let (title, caption) = scope == .yours
            ? ("Your connection",
               "Your own \(tracker.name) account: it lists the tasks assigned to you, and posts on the tasks you start in projects with no project connection.")
            : ("Project connection",
               "A dedicated herder account, which may be a paid seat. It finds the agent’s tasks, runs them, and posts every comment on linked projects.")
        let id = scope == .yours ? "yours" : "project"
        return SettingsList(title: title, caption: caption) {
            if let connection {
                let words = TrackerWords.connection(connection)
                DataRow(title: connection.accountName, subtitle: words.text) {
                    if may {
                        HStack(spacing: Space.p8) {
                            if connection.error != nil {
                                Button("Connect again") { connect(scope) }
                                    .buttonStyle(.primary).controlSize(.small)
                            }
                            Button("Disconnect") { attempt { try await model.disconnect(scope) } }
                                .buttonStyle(.danger).controlSize(.small)
                                .accessibilityIdentifier("tracker-disconnect-\(id)")
                        }
                    }
                }
                .subtitleDot(words.tone)
            } else {
                DataRow(title: "Not connected",
                        subtitle: may ? "Sign in with \(tracker.name)" : "Only the hub’s owners connect it") {
                    if may {
                        HStack(spacing: Space.p8) {
                            if scope == .project && tracker == .jira {
                                Button("Use an API token…") { addingToken = true }
                                    .buttonStyle(.secondary).controlSize(.small)
                                    .accessibilityIdentifier("tracker-api-token")
                            }
                            Button("Connect…") { connect(scope) }
                                .buttonStyle(.primary).controlSize(.small)
                                .accessibilityIdentifier("tracker-connect-\(id)")
                        }
                    }
                }
            }
        }
    }
}

/// How the owner sets up the OAuth app both connections sign in through: where to register it,
/// its callback, and its client id and secret, kept as hub secrets.
private struct TrackerAppGuide: View {
    let model: HubTracker
    let hub: String
    @State private var editing = false
    @State private var clientId = ""
    @State private var clientSecret = ""
    @State private var problem: String?

    var body: some View {
        let tracker = model.tracker
        let saved = model.appSaved == true
        SettingsList(title: "OAuth app",
                     caption: "\(tracker.name) signs people in through your own OAuth app. herder ships none: it would need a client secret every hub shares.") {
            if saved && !editing {
                DataRow(title: "Set up on the hub", subtitle: "Its client id and secret are hub secrets") {
                    Button("Replace…") { editing = true }.buttonStyle(.secondary).controlSize(.small)
                }
            } else {
                VStack(alignment: .leading, spacing: Space.p12) {
                    step(1, TrackerWords.appStep(tracker))
                    switch model.publicURL {
                    case .some(.some(let url)):
                        step(2, "Set its callback, or redirect URL, to:")
                        HStack {
                            Text(TrackerWords.callback(url)).font(Theme.mono).foregroundStyle(Theme.text)
                                .textSelection(.enabled)
                            Spacer(minLength: Space.p8)
                            IconButton(symbol: "doc.on.doc", help: "Copy") { Clipboard.string = TrackerWords.callback(url) }
                        }
                    case .some(.none):
                        step(2, "Turn on web artifacts on \(hub) first: the app sends people back to the hub’s public address."
                             + (tracker == .jira ? " Without one, connect the project with an API token." : ""))
                    case .none:
                        step(2, "Set its callback to the hub’s public address followed by /trackers/callback.")
                    }
                    step(3, "Paste its client id and secret. They stay on the hub.")
                    FormField(label: "Client id") {
                        TextInput(placeholder: "Client id", text: $clientId, mono: true)
                    }
                    FormField(label: "Client secret") {
                        TextInput(placeholder: "Client secret", text: $clientSecret, mono: true, secure: true)
                    }
                    if let problem { Callout(.danger, title: "Couldn’t save the app", message: problem) }
                    HStack {
                        Spacer()
                        ActionButton(title: "Save", style: .primary) { await save() }
                            .frame(maxWidth: 160)
                            .accessibilityIdentifier("tracker-app-save")
                    }
                }
                .padding(Theme.cellPadding)
            }
        }
    }

    private func step(_ number: Int, _ text: String) -> some View {
        Text(LocalizedStringKey("\(number). \(text)")).font(Theme.body).foregroundStyle(Theme.secondary)
            .fixedSize(horizontal: false, vertical: true)
    }

    private func save() async {
        let id = clientId.trimmingCharacters(in: .whitespacesAndNewlines)
        let secret = clientSecret.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !id.isEmpty, !secret.isEmpty else {
            problem = "Paste both the client id and secret."
            return
        }
        clientSecret = ""
        do {
            try await model.saveApp(id: id, secret: secret)
            problem = nil
            editing = false
        } catch {
            problem = describe(error)
        }
    }
}

/// Connects Jira's project connection with an API token: put on the hub as a secret first, then
/// named, so it never travels in the tracker command.
// screen: tracker-api-token
struct JiraTokenSheet: View {
    let model: HubTracker
    let hubName: String
    @State private var site = ""
    @State private var email = ""
    @State private var token = ""
    @State private var problem = ""
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        SheetScaffold(title: "Connect with an API token", subtitle: "Jira · on \(hubName)", height: 520,
                      hint: "It goes to the hub as a secret, never shown again.") {
            Text("Make a token at id.atlassian.com, under Security, signed in as the herder account. It doesn’t expire.")
                .font(Theme.body).foregroundStyle(Theme.secondary)
                .fixedSize(horizontal: false, vertical: true)
            FormField(label: "Site", help: "Such as example.atlassian.net.") {
                TextInput(placeholder: "example.atlassian.net", text: $site, mono: true)
                    .accessibilityIdentifier("jira-site")
            }
            FormField(label: "Email", help: "The herder account’s.") {
                TextInput(placeholder: "herder@example.com", text: $email)
                    .accessibilityIdentifier("jira-email")
            }
            FormField(label: "API token") {
                TextInput(placeholder: "API token", text: $token, mono: true, secure: true)
                    .accessibilityIdentifier("jira-token")
            }
            if !problem.isEmpty { Callout(.danger, title: "Couldn’t connect", message: problem) }
        } footer: {
            Spacer()
            ActionButton(title: "Connect", style: .primary) { await connect() }
                .frame(maxWidth: 160)
                .keyboardShortcut(.defaultAction)
                .accessibilityIdentifier("jira-token-connect")
        }
    }

    private func connect() async {
        let site = site.trimmingCharacters(in: .whitespacesAndNewlines)
        let email = email.trimmingCharacters(in: .whitespacesAndNewlines)
        let value = token.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !site.isEmpty, !email.isEmpty, !value.isEmpty else {
            problem = "Give the site, the email and the token."
            return
        }
        // The token leaves the form before anything is sent.
        token = ""
        do {
            try await model.connectToken(site: site, email: email, token: value)
            dismiss()
        } catch {
            problem = describe(error)
        }
    }
}

/// A project's tasks on a hub: where it takes them from and how they run. Owners change them;
/// each change goes to the hub at once, and back to the hub's on a refusal.
@MainActor @Observable
final class ProjectTasks {
    typealias Send = @MainActor (CommandBody) async throws -> CommandResult

    let hub: HostId
    let projectId: ProjectId
    private let send: Send
    private(set) var settings: Load<ProjectTaskSettings> = .asking
    /// Each tracker's projects the project connection sees, for the source picker.
    private(set) var projects: [Tracker: Load<[TrackerProject]>] = [:]

    init(hub: HostId, projectId: ProjectId, send: @escaping Send) {
        self.hub = hub
        self.projectId = projectId
        self.send = send
    }

    convenience init(fleet: Fleet, hub: HostId, projectId: ProjectId) {
        let client = fleet.client
        self.init(hub: hub, projectId: projectId) { try await client.send(hostId: hub, command: $0) }
    }

    func reload() async {
        do {
            guard case .taskSettings(let settings) = try await send(.getTaskSettings(projectId: projectId)) else {
                throw HerderError.Local(detail: "the hub did not send the project’s tasks")
            }
            self.settings = .loaded(settings)
        } catch {
            if case .loaded = settings { return }
            settings = .failed(describe(error))
        }
    }

    /// Has the hub take `new`, showing it at once; on a refusal, back to what the hub has.
    func apply(_ new: ProjectTaskSettings) async throws {
        settings = .loaded(new)
        do {
            guard case .taskSettings(let kept) = try await send(.setTaskSettings(settings: new)) else {
                throw HerderError.Local(detail: "the hub did not send the project’s tasks")
            }
            settings = .loaded(kept)
        } catch {
            await reload()
            throw error
        }
    }

    func listProjects(_ tracker: Tracker) async {
        projects[tracker] = .asking
        do {
            guard case .trackerProjects(let listed) = try await send(.listTrackerProjects(tracker: tracker)) else {
                throw HerderError.Local(detail: "the hub listed no projects")
            }
            projects[tracker] = .loaded(listed)
        } catch {
            projects[tracker] = .failed(describe(error))
        }
    }
}

/// A project's tasks on a hub, opened from its settings: its sources, prompt, At once, provider,
/// model, account and permission.
// screen: project-tasks
struct ProjectTasksPage: View {
    let fleet: Fleet
    @State private var model: ProjectTasks
    @State private var refusal: String?
    @State private var adding = false
    @State private var template = ""
    @State private var modelText = ""

    init(fleet: Fleet, hub: HostId, projectId: ProjectId) {
        self.init(fleet: fleet, model: ProjectTasks(fleet: fleet, hub: hub, projectId: projectId))
    }

    /// The page over `model`, for previews and tests.
    init(fleet: Fleet, model: ProjectTasks) {
        self.fleet = fleet
        _model = State(initialValue: model)
    }

    var body: some View {
        let hub = fleet.machines.first { $0.hostId == model.hub }
        let owned = hub?.role == .owner
        let projectName = fleet.projectName(model.projectId)
        DetailPage(title: "Tasks", status: "\(projectName) · Basecamp and Jira, on \(hub?.name ?? model.hub)") {
            switch model.settings {
            case .asking:
                ProgressView().controlSize(.small).frame(maxWidth: .infinity, minHeight: 120)
            case .failed(let why):
                Callout(tone: .danger, title: "Couldn’t read the project’s tasks", message: why) {
                    Button("Try again") { Task { await model.reload() } }.buttonStyle(.secondary)
                }
            case .loaded(let settings):
                if !owned { Callout(.info, title: "Only the hub’s owners change these settings") }
                if let refusal { Callout(.danger, title: "That didn’t save", message: refusal) }
                sources(settings, owned: owned)
                runs(settings).disabled(!owned)
                prompt(settings, owned: owned)
            }
        }
        .task {
            await model.reload()
            if case .loaded(let settings) = model.settings {
                template = settings.template ?? defaultTaskTemplate()
                modelText = settings.model ?? ""
            }
        }
        .sheet(isPresented: $adding) {
            if case .loaded(let settings) = model.settings {
                TaskSourceSheet(model: model, settings: settings, projectName: projectName)
            }
        }
        .accessibilityIdentifier("project-tasks")
    }

    private func apply(_ new: ProjectTaskSettings) {
        Task {
            do {
                try await model.apply(new)
                refusal = nil
            } catch {
                refusal = describe(error)
            }
        }
    }

    private func sources(_ settings: ProjectTaskSettings, owned: Bool) -> some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SettingsList(title: "Sources",
                         caption: "The tracker projects this project takes the agent’s tasks from. A tracker project feeds one herder project only.") {
                if settings.sources.isEmpty { EmptyRow(text: "No sources yet") }
                ForEach(Array(settings.sources.enumerated()), id: \.offset) { index, source in
                    if index > 0 { RowDivider() }
                    let words = TrackerWords.source(source)
                    DataRow(title: words.title, subtitle: words.detail) {
                        IntegrationLogo(integration: source.tracker.integration, size: 28)
                    } accessories: {
                        if owned {
                            IconButton(symbol: "trash", help: "Remove") {
                                var changed = settings
                                changed.sources.remove(at: index)
                                apply(changed)
                            }
                        }
                    }
                    .accessibilityIdentifier("task-source-\(source.trackerProject)")
                }
            }
            if owned {
                HStack {
                    Spacer()
                    Button("Add source…") { adding = true }
                        .buttonStyle(.secondary)
                        .accessibilityIdentifier("task-source-add")
                }
            }
        }
    }

    private func runs(_ settings: ProjectTaskSettings) -> some View {
        let accounts = Self.accounts(fleet.machines, provider: settings.provider)
        return SettingsList(title: "How tasks run",
                            caption: "On one of the hub’s owners’ machines marked 24/7. Tasks started by hand don’t count toward At once.") {
            SettingRow(label: "At once", hint: "Further tasks wait as queued") {
                Stepper(value: Binding(get: { Int(settings.atOnce) }, set: { value in
                    var changed = settings
                    changed.atOnce = UInt32(max(1, min(TrackerWords.mostAtOnce, value)))
                    apply(changed)
                }), in: 1...TrackerWords.mostAtOnce) {
                    Text("\(settings.atOnce)").font(Theme.body).monospacedDigit()
                }
                .fixedSize()
                .accessibilityIdentifier("task-at-once")
            }
            RowDivider()
            SettingRow(label: "Provider") {
                ValueMenu(title: "Provider", selection: Binding(get: { settings.provider }, set: { provider in
                    var changed = settings
                    changed.provider = provider
                    changed.accountId = nil
                    apply(changed)
                }), label: settings.provider.map { ModelCatalog.providerName($0) } ?? "The project’s") {
                    Text("The project’s").tag(Provider?.none)
                    ForEach(JobWords.providers, id: \.self) { Text(ModelCatalog.providerName($0)).tag(Optional($0)) }
                }
            }
            RowDivider()
            SettingRow(label: "Model", hint: "The provider’s default when blank") {
                TextField("Default", text: $modelText)
                    .textFieldStyle(.plain)
                    .font(Theme.mono)
                    .autocorrectionDisabled()
                    .onSubmit {
                        var changed = settings
                        let typed = modelText.trimmingCharacters(in: .whitespaces)
                        changed.model = typed.isEmpty ? nil : typed
                        apply(changed)
                    }
                    .padding(.horizontal, Space.p8)
                    .frame(maxWidth: 200, minHeight: ControlHeight.md)
                    .surface(radius: Radius.sm, fill: Theme.field, border: Theme.strokeStrong)
            }
            RowDivider()
            SettingRow(label: "Account", hint: "Rotates to another when it runs out") {
                ValueMenu(title: "Account", selection: Binding(get: { settings.accountId }, set: { account in
                    var changed = settings
                    changed.accountId = account
                    apply(changed)
                }), label: accounts.first { $0.id == settings.accountId }?.label ?? "Most room left") {
                    Text("Most room left").tag(AccountId?.none)
                    ForEach(accounts, id: \.id) { Text($0.label).tag(Optional($0.id)) }
                }
            }
            RowDivider()
            SettingRow(label: "Permission", hint: "No more than each machine allows for hub work") {
                ValueMenu(title: "Permission", selection: Binding(get: { settings.permission }, set: { mode in
                    var changed = settings
                    changed.permission = mode
                    apply(changed)
                }), label: settings.permission.label) {
                    ForEach(HubWorkSection.modes, id: \.self) { Text($0.label).tag($0) }
                }
            }
        }
    }

    private func prompt(_ settings: ProjectTaskSettings, owned: Bool) -> some View {
        SettingsList(title: "Prompt",
                     caption: "The first prompt of each task’s session. {title}, {url}, {description}, {comments}, {attachments} and {tracker} are filled in from the task.") {
            VStack(alignment: .leading, spacing: Space.p8) {
                TextInput(placeholder: "Prompt", text: $template, mono: true, lines: 8...24)
                    .disabled(!owned)
                    .accessibilityIdentifier("task-template")
                if owned {
                    HStack {
                        if settings.template != nil {
                            Button("Use the default") {
                                template = defaultTaskTemplate()
                                var changed = settings
                                changed.template = nil
                                apply(changed)
                            }
                            .buttonStyle(.secondary)
                        }
                        Spacer()
                        Button("Save") {
                            var changed = settings
                            changed.template = TrackerWords.template(template)
                            apply(changed)
                        }
                        .buttonStyle(.primary)
                        .accessibilityIdentifier("task-template-save")
                    }
                }
            }
            .padding(Theme.cellPadding)
        }
    }

    /// The accounts of `provider`, or of every provider when none is picked, that the machines
    /// list, each once.
    static func accounts(_ machines: [Machine], provider: Provider?) -> [(id: AccountId, label: String)] {
        var seen = Set<AccountId>()
        return machines.flatMap(\.accounts)
            .filter { account in (provider == nil || account.provider == provider) && seen.insert(account.accountId).inserted }
            .map { ($0.accountId, "\($0.label) · \(ModelCatalog.providerName($0.provider))") }
    }
}

/// Adds a source to a project's tasks: a tracker, one of its projects the project connection
/// sees, and for Basecamp a to-do list, for Jira the JQL its issues match.
// screen: task-source
struct TaskSourceSheet: View {
    let model: ProjectTasks
    let settings: ProjectTaskSettings
    let projectName: String
    @State private var tracker = Tracker.basecamp
    @State private var projectId: String?
    @State private var listId: String?
    @State private var jql = defaultJiraJql()
    @State private var problem = ""
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let choices = offered
        let project = choices.first { $0.id == projectId }
        SheetScaffold(title: "Add source", subtitle: projectName, height: 560,
                      hint: "Basecamp tasks are to-dos assigned to herder; Jira tasks are the issues the JQL matches.") {
            FormField(label: "Tracker") {
                Picker("Tracker", selection: $tracker) {
                    ForEach(Tracker.all, id: \.self) { Text($0.name).tag($0) }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
            }
            FormField(label: "Project", help: "The projects the project connection sees.") {
                switch model.projects[tracker] ?? .asking {
                case .asking:
                    ProgressView().controlSize(.small)
                case .failed(let why):
                    Text(why).font(Theme.meta).foregroundStyle(Theme.danger)
                        .fixedSize(horizontal: false, vertical: true)
                case .loaded where choices.isEmpty:
                    Text("The project connection sees no other project.").font(Theme.meta).foregroundStyle(Theme.tertiary)
                case .loaded:
                    Picker("Project", selection: $projectId) {
                        ForEach(choices, id: \.id) { Text($0.name).tag(Optional($0.id)) }
                    }
                    .labelsHidden()
                    .fixedSize()
                }
            }
            if tracker == .basecamp, let project {
                FormField(label: "To-do list") {
                    Picker("To-do list", selection: $listId) {
                        Text("The whole project").tag(String?.none)
                        ForEach(project.lists, id: \.id) { Text($0.name).tag(Optional($0.id)) }
                    }
                    .labelsHidden()
                    .fixedSize()
                }
            }
            if tracker == .jira {
                FormField(label: "JQL", help: "Issues it matches start on their own.") {
                    TextInput(placeholder: defaultJiraJql(), text: $jql, mono: true)
                }
            }
            if !problem.isEmpty { Callout(.danger, title: "Can’t add the source", message: problem) }
        } footer: {
            Spacer()
            ActionButton(title: "Add", style: .primary) { await add(project) }
                .frame(maxWidth: 160)
                .keyboardShortcut(.defaultAction)
                .disabled(project == nil)
                .accessibilityIdentifier("task-source-save")
        }
        .task(id: tracker) {
            listId = nil
            await model.listProjects(tracker)
            projectId = offered.first?.id
        }
        .onChange(of: projectId) { listId = nil }
    }

    /// The tracker's projects, but those the project takes tasks from already.
    private var offered: [TrackerProject] {
        guard case .loaded(let projects)? = model.projects[tracker] else { return [] }
        return projects.filter { project in
            !settings.sources.contains { $0.tracker == tracker && $0.trackerProject == project.id }
        }
    }

    private func add(_ project: TrackerProject?) async {
        guard let project else { return }
        let list = project.lists.first { $0.id == listId }
        var changed = settings
        changed.sources.append(TrackerWords.source(tracker, project: project, list: list, jql: jql))
        do {
            try await model.apply(changed)
            dismiss()
        } catch {
            problem = describe(error)
        }
    }
}
