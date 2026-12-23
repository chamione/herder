import Herder
import SwiftUI

/// An object that opens as a page (`DetailPage`): in the main area on the Mac and iPad, under a
/// back button to where it was opened from; pushed on the navigation stack on iPhone.
/// Sheets are for short create flows and confirmations only, and never open another sheet.
enum Page: Hashable {
    case machine(HostId)
    /// A login across the machines, by `ProviderAccounts.Login.id`.
    case account(loginId: String)
    /// A project's settings, by its group's id.
    case projectSettings(projectId: String)
    /// The skills screen, opened from a project's settings.
    case skills
    /// A hub, for its owners, on one of its tabs.
    case hub(HostId, tab: HubPage.Tab = .overview)
    /// A provider's own sub-agent, in its session.
    case agent(SessionKey, NativeAgent.ID)
    /// One machine's people, opened from its page.
    case people(HostId)
    /// You: your passkeys, your devices and recovery, opened from Hub.
    case you
    /// If you lose your devices: how to get back in, opened from You.
    case recovery
    /// A chat bot on a machine, for its owners.
    case bot(hostId: HostId, botId: BotId)
    /// How the fleet is reached from outside home through a hub, opened from Hub or the hub's
    /// page; each hub has its own. Nil with no hub: the routes that need none.
    case remoteAccess(HostId?)
    /// Integrations, for owners: the fleet's bots and the catalog, opened from Hub or Bots on
    /// iPhone.
    case integrations
    /// A hub's web artifacts, for its owners, opened from Integrations or Web artifacts.
    case webArtifacts(HostId)
    /// Slack's or Telegram's bots, opened from Integrations.
    case botIntegration(BotKind)
    /// The owned hubs' web artifacts, opened from Integrations with several hubs.
    case webArtifactHubs
    /// A hub's Scheduled jobs integration, opened from Integrations or Scheduled jobs.
    case jobs(HostId)
    /// The hubs' Scheduled jobs, opened from Integrations with several hubs.
    case scheduledJobsHubs
    /// One of a hub's jobs, with its runs, opened from its Jobs.
    case job(HostId, ScheduleId)
    /// Basecamp or Jira on a hub, opened from Integrations or the tracker's hubs.
    case tracker(HostId, Tracker)
    /// The hubs Basecamp or Jira may be on, opened from Integrations with several hubs.
    case trackerHubs(Tracker)
    /// A project's tasks on a hub, opened from its settings.
    case projectTasks(hub: HostId, projectId: ProjectId)
    /// The Personal agent integration on the person's hub, opened from Integrations.
    case personalAgent
    /// Tasks, filtered to a herder project when given: from the Projects tab on iPhone, or a
    /// project's count of its agent tasks.
    case tasks(projectId: ProjectId?)
}

extension Page {
    /// The page's name, in the bar over it and in the back button of a page opened over it.
    @MainActor func title(in fleet: Fleet) -> String {
        switch self {
        case .machine(let hostId), .hub(let hostId, _):
            return fleet.machines.first { $0.hostId == hostId }?.name ?? "Machine"
        case .account(let loginId):
            let login = ProviderAccounts(machines: fleet.machines).groups.flatMap(\.logins).first { $0.id == loginId }
            return login.map { "\(ModelCatalog.providerName($0.provider)) · \($0.email ?? $0.account.label)" } ?? "Account"
        case .projectSettings:
            return "Settings"
        case .skills:
            return "Skills"
        case .agent(let key, let id):
            return fleet.session(key).flatMap { NativeAgent.find(id, in: $0) }?.title ?? "Sub-agent"
        case .people:
            return "People"
        case .you:
            return "You"
        case .recovery:
            return "Recovery"
        case .bot(_, let botId):
            return botId
        case .remoteAccess(let hub):
            // With several hubs, the title says whose.
            let hubs = fleet.machines.filter(\.isHub)
            guard hubs.count > 1, let name = hubs.first(where: { $0.hostId == hub })?.name else {
                return "Remote access"
            }
            return "Remote access · \(name)"
        case .integrations:
            return "Integrations"
        case .webArtifacts(let hub):
            // With several hubs, the title says whose.
            let hubs = fleet.machines.filter(\.isHub)
            guard hubs.count > 1, let name = hubs.first(where: { $0.hostId == hub })?.name else {
                return "Web artifacts"
            }
            return "Web artifacts · \(name)"
        case .botIntegration(let kind):
            return Integration.of(kind)?.name ?? kind.label
        case .webArtifactHubs:
            return "Web artifacts"
        case .jobs(let hub):
            // With several hubs, the title says whose.
            let hubs = fleet.machines.filter(\.isHub)
            guard hubs.count > 1, let name = hubs.first(where: { $0.hostId == hub })?.name else {
                return "Scheduled jobs"
            }
            return "Scheduled jobs · \(name)"
        case .scheduledJobsHubs:
            return "Scheduled jobs"
        case .job:
            return "Job"
        case .tracker(let hub, let tracker):
            // With several hubs, the title says whose.
            let hubs = fleet.machines.filter(\.isHub)
            guard hubs.count > 1, let name = hubs.first(where: { $0.hostId == hub })?.name else {
                return tracker.name
            }
            return "\(tracker.name) · \(name)"
        case .trackerHubs(let tracker):
            return tracker.name
        case .projectTasks, .tasks:
            return "Tasks"
        case .personalAgent:
            return "Personal agent"
        }
    }

    @MainActor @ViewBuilder func view(fleet: Fleet, sheet: Binding<AppSheet?>) -> some View {
        switch self {
        case .machine(let hostId): MachinePage(fleet: fleet, hostId: hostId, sheet: sheet)
        case .account(let loginId): AccountPage(fleet: fleet, loginId: loginId)
        case .projectSettings(let projectId): ProjectSettingsPage(fleet: fleet, projectId: projectId)
        case .skills: SkillsView(fleet: fleet, sheet: sheet)
        case .hub(let hostId, let tab): HubPage(fleet: fleet, hub: hostId, tab: tab)
        case .agent(let key, let id): NativeAgentPage(reference: id, fleet: fleet, key: key)
        case .people(let hostId): PeoplePage(fleet: fleet, hostId: hostId, sheet: sheet)
        case .you: YouPage(fleet: fleet, sheet: sheet)
        case .recovery: RecoveryPage(fleet: fleet)
        case .bot(let hostId, let botId): BotPage(fleet: fleet, hostId: hostId, botId: botId)
        case .remoteAccess(let hub): RemoteAccessPage(fleet: fleet, hub: hub)
        case .integrations: IntegrationsView(fleet: fleet, sheet: sheet)
        case .webArtifacts(let hub): WebArtifactsPage(fleet: fleet, hub: hub)
        case .botIntegration(let kind): BotIntegrationPage(fleet: fleet, kind: kind, sheet: sheet)
        case .webArtifactHubs: WebArtifactHubsPage(fleet: fleet)
        case .jobs(let hub): JobsPage(fleet: fleet, hub: hub)
        case .scheduledJobsHubs: ScheduledJobsHubsPage(fleet: fleet)
        case .job(let hub, let id): JobPage(fleet: fleet, hub: hub, id: id)
        case .tracker(let hub, let tracker): TrackerPage(fleet: fleet, hub: hub, tracker: tracker)
        case .trackerHubs(let tracker): TrackerHubsPage(fleet: fleet, tracker: tracker)
        case .projectTasks(let hub, let projectId): ProjectTasksPage(fleet: fleet, hub: hub, projectId: projectId)
        case .personalAgent: PersonalAgentPage(fleet: fleet)
        case .tasks(let projectId): TasksView(fleet: fleet, only: projectId)
        }
    }
}

/// Opens a page over the one shown, and closes the one on top; `DesktopShell` and the iPhone's
/// tabs each set it for their own navigation.
///
/// Two are equal when they navigate the same `scope`: one remade there opens and closes the same
/// pages as the last, and its closures, never equal, would draw every view that reads it again.
struct PageNavigator: Equatable {
    var scope = ""
    var open: @MainActor (Page) -> Void = { _ in }
    var close: @MainActor () -> Void = {}

    static func == (a: Self, b: Self) -> Bool { a.scope == b.scope }
}

extension EnvironmentValues {
    @Entry var pages = PageNavigator()
}

/// The pages open over a section on the Mac and iPad, on top of each other.
struct PageStack: Equatable {
    private(set) var pages: [Page] = []

    var top: Page? { pages.last }

    /// Opens `page`; one open already below becomes the top again, rather than opening twice.
    mutating func open(_ page: Page) {
        if let index = pages.firstIndex(of: page) {
            pages.removeSubrange((index + 1)...)
        } else {
            pages.append(page)
        }
    }

    /// Back one page.
    mutating func close() {
        _ = pages.popLast()
    }

    /// Back to the `depth`th page, 0 being the section itself.
    mutating func back(to depth: Int) {
        pages.removeSubrange(min(depth, pages.count)...)
    }
}

/// The bar over a page on the Mac and iPad, where System Settings has its toolbar: a back button
/// at the top-left that names where it goes ("‹ Integrations", ⌘[), then the page's name. A
/// faint chevron and grey breadcrumb read as no way back at all.
struct PageTrail: View {
    /// The section first, then the pages.
    let crumbs: [String]
    let back: (Int) -> Void

    /// What the back button says: the page under this one, or the section.
    static func backTitle(_ crumbs: [String]) -> String {
        crumbs.dropLast().last ?? ""
    }

    var body: some View {
        let parent = Self.backTitle(crumbs)
        HStack(spacing: Space.p12) {
            Button { back(crumbs.count - 2) } label: {
                HStack(spacing: Space.p2) {
                    Image(systemName: "chevron.left").fontWeight(.semibold)
                    Text(parent).lineLimit(1)
                }
            }
            .buttonStyle(.secondary)
            .controlSize(.small)
            .fixedSize()
            .keyboardShortcut(.back)
            .accessibilityLabel("Back to \(parent)")
            .accessibilityIdentifier("page-back")
            if let title = crumbs.last {
                NameText(text: title, font: Theme.title, lineLimit: 1)
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, Space.p12)
        .frame(height: ControlHeight.lg + Space.p8)
    }
}
