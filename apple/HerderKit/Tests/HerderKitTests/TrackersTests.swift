import Foundation
import Herder
@testable import HerderKit
import Testing

/// Made-up trackers on home-hub, the same as the Linux app's `trackers::fixtures`: Basecamp on
/// with both connections, Jira on with a failed check and no project connection.
enum TrackerFixtures {
    static func connection(_ account: String, _ site: String, _ method: ConnectionMethod = .oauth,
                           error: String? = nil) -> TrackerConnection {
        TrackerConnection(method: method, accountName: account, site: site, connectedBy: "p-owner",
                          connectedAt: "2026-11-30T09:00:00Z", error: error)
    }

    static func integration(_ tracker: Tracker, enabled: Bool = true) -> TrackerIntegration {
        switch tracker {
        case .basecamp:
            TrackerIntegration(tracker: tracker, enabled: enabled, projectConnection: connection("herder", "Acme"),
                               yourConnection: connection("Ada Admin", "Acme"), error: nil)
        case .jira:
            TrackerIntegration(tracker: tracker, enabled: enabled, projectConnection: nil, yourConnection: nil,
                               error: "Jira answered 503 Service Unavailable")
        }
    }

    static let website = TrackerProject(id: "2085958499", name: "Website", lists: [
        TrackerList(id: "1", name: "Bugs"), TrackerList(id: "2", name: "Launch"),
    ])
    static let web = TrackerProject(id: "WEB", name: "Web platform", lists: [])

    /// A hub that answers the tracker commands and records what it was sent.
    @MainActor final class Hub {
        var sent: [CommandBody] = []
        var integration: TrackerIntegration
        var settings = ProjectTaskSettings(projectId: "herder", sources: [], template: nil, atOnce: 2,
                                           provider: nil, model: nil, accountId: nil, permission: .fullAccess)

        init(_ tracker: Tracker) {
            integration = TrackerFixtures.integration(tracker)
        }

        func send(_ command: CommandBody) -> CommandResult {
            sent.append(command)
            switch command {
            case .getTrackerIntegration: return .trackerIntegration(integration: integration)
            case .setTrackerIntegration(_, let enabled):
                integration.enabled = enabled
                return .trackerIntegration(integration: integration)
            case .connectTracker(let tracker, _, .oauth):
                return .trackerAuthorize(url: "https://\(tracker == .jira ? "jira" : "basecamp").example.com/authorize?state=s1")
            case .connectTracker(_, .project, .apiToken(let site, _, _)):
                integration.projectConnection = TrackerFixtures.connection("herder", site, .apiToken)
                return .trackerIntegration(integration: integration)
            case .disconnectTracker(_, let scope):
                if scope == .yours { integration.yourConnection = nil } else { integration.projectConnection = nil }
                return .trackerIntegration(integration: integration)
            case .listSecrets: return .secrets(sets: [], secrets: [])
            case .listTrackerProjects(let tracker):
                return .trackerProjects(projects: tracker == .basecamp ? [TrackerFixtures.website] : [TrackerFixtures.web])
            case .getTaskSettings: return .taskSettings(settings: settings)
            case .setTaskSettings(let new):
                settings = new
                return .taskSettings(settings: new)
            default: return .applied
            }
        }

        func model() -> HubTracker {
            HubTracker(hub: "h-hub", tracker: integration.tracker) { [self] in send($0) }
        }

        func tasks() -> ProjectTasks {
            ProjectTasks(hub: "h-hub", projectId: "herder") { [self] in send($0) }
        }
    }
}

struct TrackersTests {
    @Test func aTrackerStandsByItsSwitchAndConnections() {
        #expect(HubTrackerState(TrackerFixtures.integration(.basecamp)) == .on)
        #expect(HubTrackerState(TrackerFixtures.integration(.basecamp, enabled: false)) == .off)
        #expect(HubTrackerState(TrackerFixtures.integration(.jira)).label == "On · No project connection")
        var failing = TrackerFixtures.integration(.basecamp)
        failing.error = "timed out"
        #expect(HubTrackerState(failing).label == "On · Last check failed")
        var refused = TrackerFixtures.integration(.basecamp)
        refused.projectConnection?.error = "refresh refused"
        #expect(HubTrackerState(refused).label == "On · Connect again")
        #expect(HubTrackerState(refused).tone == .warning)
    }

    @Test func integrationsSaysHowATrackerStands() {
        #expect(IntegrationStatus.tracker([]).text == "Needs a hub")
        let off = IntegrationStatus.tracker([.off])
        #expect(off.text == "Off" && off.setUp)
        #expect(IntegrationStatus.tracker([.off, .on]).text == "On")
        let two = IntegrationStatus.tracker([.on, .attention("Connect again")])
        #expect(two.text == "On for 2 hubs" && two.tone == .warning)
    }

    @Test func aConnectionSaysWhereAndHowOrWhyToConnectAgain() {
        let words = TrackerWords.connection(TrackerFixtures.connection("herder", "acme.atlassian.net", .apiToken))
        #expect(words.text.hasPrefix("acme.atlassian.net · API token · since "))
        #expect(words.tone == .success)
        let broken = TrackerWords.connection(TrackerFixtures.connection("herder", "Acme", error: "the token was revoked"))
        #expect(broken.text == "Connect again: the token was revoked" && broken.tone == .danger)
        #expect(TrackerWords.callback("https://hub.example.com/") == "https://hub.example.com/trackers/callback")
    }

    @Test func aSourceKeepsAListOrAJqlOtherThanTheDefault() {
        let whole = TrackerWords.source(.basecamp, project: TrackerFixtures.website, list: nil, jql: "")
        #expect(whole.filter == nil && whole.filterName == nil)
        let bugs = TrackerWords.source(.basecamp, project: TrackerFixtures.website,
                                       list: TrackerFixtures.website.lists.first, jql: "")
        #expect(bugs.filter == "1")
        let said = TrackerWords.source(bugs)
        #expect(said.title == "Basecamp · Website")
        #expect(said.detail == "To-dos assigned to herder in Bugs")
        let standard = TrackerWords.source(.jira, project: TrackerFixtures.web, list: nil, jql: defaultJiraJql())
        #expect(standard.filter == nil)
        #expect(TrackerWords.source(standard).detail == defaultJiraJql())
        #expect(TrackerWords.source(.jira, project: TrackerFixtures.web, list: nil, jql: " labels = agent ").filter == "labels = agent")
    }

    @Test func theDefaultTemplateIsKeptAsNone() {
        #expect(defaultTaskTemplate().contains("{url}"))
        #expect(TrackerWords.template(defaultTaskTemplate()) == nil)
        #expect(TrackerWords.template("  ") == nil)
        #expect(TrackerWords.template("Do {title}") == "Do {title}")
    }

    @MainActor @Test func anOwnerTurnsATrackerOnAndConnects() async throws {
        let hub = TrackerFixtures.Hub(.jira)
        let model = hub.model()
        await model.reload()
        try await model.setEnabled(false)
        #expect(hub.sent.last == .setTrackerIntegration(tracker: .jira, enabled: false))
        let url = try await model.authorize(.yours)
        #expect(url == "https://jira.example.com/authorize?state=s1")
        #expect(hub.sent.last == .connectTracker(tracker: .jira, scope: .yours, auth: .oauth))
    }

    @MainActor @Test func aJiraApiTokenGoesToTheHubAsASecretThenIsNamed() async throws {
        let hub = TrackerFixtures.Hub(.jira)
        let model = hub.model()
        try await model.connectToken(site: "acme.atlassian.net", email: "herder@acme.example", token: "ATATT-secret")
        let put = hub.sent.firstIndex(of: .putSecret(set: "trackers", name: "JIRA_API_TOKEN",
                                                    description: "Jira API token of herder@acme.example",
                                                    value: "ATATT-secret", assertion: nil))
        let named = hub.sent.firstIndex(of: .connectTracker(
            tracker: .jira, scope: .project,
            auth: .apiToken(site: "acme.atlassian.net", email: "herder@acme.example", secret: "trackers/JIRA_API_TOKEN")))
        #expect(put != nil && named != nil && put! < named!)
        #expect(hub.sent.contains(.createSecretSet(set: "trackers", assertion: nil)))
        guard case .loaded(let integration) = model.integration else { Issue.record("not read"); return }
        #expect(integration.projectConnection?.method == .apiToken)
    }

    @MainActor @Test func aProjectsTasksGoToTheHub() async throws {
        let hub = TrackerFixtures.Hub(.basecamp)
        let tasks = hub.tasks()
        await tasks.reload()
        guard case .loaded(var settings) = tasks.settings else { Issue.record("not read"); return }
        settings.atOnce = 4
        settings.sources.append(TrackerWords.source(.basecamp, project: TrackerFixtures.website, list: nil, jql: ""))
        try await tasks.apply(settings)
        #expect(hub.settings.atOnce == 4 && hub.settings.sources.count == 1)
        await tasks.listProjects(.jira)
        guard case .loaded(let projects)? = tasks.projects[.jira] else { Issue.record("not listed"); return }
        #expect(projects.map(\.id) == ["WEB"])
    }
}
