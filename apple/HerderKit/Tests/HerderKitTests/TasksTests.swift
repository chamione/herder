import Foundation
import Herder
@testable import HerderKit
import Testing

/// Made-up tasks, the same as the Linux app's `tasks::fixtures`.
enum TaskFixtures {
    static func task(_ tracker: Tracker, _ id: String, _ title: String, _ section: TaskSection,
                     project: ProjectId?, _ state: Herder.TaskState) -> TrackerTask {
        let (trackerProject, name, url) = switch tracker {
        case .basecamp: ("2085958499", "Website", "https://3.basecamp.com/1/buckets/2085958499/todos/\(id)")
        case .jira: ("WEB", "WEB", "https://acme.atlassian.net/browse/\(id)")
        }
        let ran = state != .new
        return TrackerTask(task: TaskRef(tracker: tracker, taskId: id, url: url), title: title,
                           trackerProject: trackerProject, trackerProjectName: name, section: section,
                           projectId: project, state: state, hostId: ran ? "devbox" : nil,
                           sessionId: ran && state != .queued ? "s-r5" : nil,
                           prUrl: state == .prOpen ? "https://github.com/herder-sh/herder/pull/1400" : nil,
                           message: state == .failed ? "the run ended without a pull request" : nil)
    }

    /// One in every state, assigned to the person and the agent's, linked to `project` or not.
    static func tasks(_ project: ProjectId) -> [TrackerTask] {
        [
            task(.jira, "WEB-12", "Fix the login redirect", .assignedToMe, project: project, .new),
            task(.jira, "WEB-31", "Cache the avatars", .assignedToMe, project: nil, .prOpen),
            task(.basecamp, "7001", "Add a dark mode toggle", .forTheAgent, project: project, .running),
            task(.basecamp, "7002", "Translate the settings page", .forTheAgent, project: project, .queued),
            task(.basecamp, "7003", "Update the pricing table", .forTheAgent, project: project, .prOpen),
            task(.basecamp, "7004", "Retire the old API keys", .forTheAgent, project: project, .failed),
            task(.basecamp, "7005", "Move the blog to the new host", .forTheAgent, project: project, .closedInTracker),
            task(.jira, "WEB-40", "Index the search page", .forTheAgent, project: project, .new),
        ]
    }

    static func on(_ tasks: [TrackerTask], hub: HostId = "h-hub") -> [HubTask] {
        tasks.map { HubTask(hub: hub, task: $0) }
    }
}

struct TasksTests {
    private func named(_ id: ProjectId) -> String {
        ["p-site": "Website", "p-app": "app"][id] ?? id
    }

    @Test func tasksAreGroupedByHerderProjectWithUnlinkedTrackerProjectsLast() {
        let tasks = TaskFixtures.on([
            TaskFixtures.task(.jira, "WEB-1", "unlinked", .assignedToMe, project: nil, .new),
            TaskFixtures.task(.jira, "WEB-2", "site", .assignedToMe, project: "p-site", .new),
            TaskFixtures.task(.basecamp, "3", "app", .assignedToMe, project: "p-app", .new),
            TaskFixtures.task(.basecamp, "4", "agent", .forTheAgent, project: "p-app", .running),
            TaskFixtures.task(.basecamp, "5", "app again", .assignedToMe, project: "p-app", .new),
        ])
        let shown = TaskWords.sections(tasks, projectName: named, only: nil)
        #expect(shown.map(\.section) == [.assignedToMe, .forTheAgent])
        #expect(shown[0].groups.map(\.title) == ["app", "Website", "Jira · WEB"])
        #expect(shown[0].groups.map(\.linked) == [true, true, false])
        #expect(shown[0].groups[0].tasks.map(\.task.title) == ["app", "app again"])
        #expect(shown[1].groups.map { $0.tasks.map(\.task.title) } == [["agent"]])
    }

    @Test func aProjectFiltersTasksToItsOwnAndCountsItsOpenAgentTasks() {
        let tasks = TaskFixtures.on(TaskFixtures.tasks("p-app"))
        let shown = TaskWords.sections(tasks, projectName: named, only: "p-app")
        let all = shown.flatMap(\.groups).flatMap(\.tasks)
        #expect(all.count == 7)
        #expect(all.allSatisfy { $0.task.projectId == "p-app" })
        // Running, queued and new; not the PR open, failed, closed or assigned ones.
        #expect(TaskWords.openAgentTasks(tasks, projectId: "p-app") == 3)
        #expect(TaskWords.openAgentTasks(tasks, projectId: "p-site") == 0)
        #expect(TaskWords.count(1) == "1 agent task")
        #expect(TaskWords.count(3) == "3 agent tasks")
    }

    @Test func eachStateHasItsWordAndStartWaitsForARunToEnd() {
        let states: [Herder.TaskState] = [.new, .queued, .running, .prOpen, .failed, .closedInTracker]
        #expect(states.map { TaskWords.state($0).text } == ["New", "Queued", "Running", "PR open", "Failed", "Closed in tracker"])
        #expect(states.filter(TaskWords.startable) == [.new, .prOpen, .failed, .closedInTracker])
        let failed = HubTask(hub: "h-hub", task: TaskFixtures.task(.basecamp, "9", "t", .forTheAgent, project: "p-app", .failed))
        #expect(TaskWords.status(failed, hub: "home-hub") == "Failed · Website · on home-hub · the run ended without a pull request")
        let unlinked = HubTask(hub: "h-hub", task: TaskFixtures.task(.jira, "WEB-1", "t", .assignedToMe, project: nil, .new))
        #expect(TaskWords.status(unlinked, hub: nil) == "New")
    }

    @Test func aRefusedStartSaysWhyInASentence() {
        #expect(TaskWords.startError(title: "Fix it", why: "Jira task WEB-1 is already running")
            == "Couldn’t start “Fix it”. Jira task WEB-1 is already running.")
        #expect(TaskWords.startError(title: "Fix it", why: "connect your own Jira account to start its tasks")
            == "Couldn’t start “Fix it”. Connect your own Jira account to start its tasks.")
        #expect(TaskWords.startError(title: "Fix it", why: HerderError.newerHerder)
            == "Couldn’t start “Fix it”. \(HerderError.newerHerder)")
    }

    /// Hubs that answer the task commands and record what they were sent: `h-hub` lists the
    /// fixtures, `old-hub` is too old for tasks, `down-hub` fails.
    @MainActor final class Hubs {
        var sent: [(HostId, CommandBody)] = []
        var listed = TaskFixtures.tasks("p-app")

        func send(_ hub: HostId, _ command: CommandBody) throws -> CommandResult {
            sent.append((hub, command))
            switch command {
            case .listTasks:
                if hub == "old-hub" {
                    throw HerderError.Rejected(info: ErrorInfo(code: .badRequest, message: "unknown variant `list_tasks`, expected one of `send`"))
                }
                if hub == "down-hub" {
                    throw HerderError.Rejected(info: ErrorInfo(code: .internal, message: "the hub is restarting"))
                }
                return .tasks(tasks: listed)
            case .startTask(_, let taskId, let projectId):
                if taskId == "7004" {
                    throw HerderError.Rejected(info: ErrorInfo(code: .conflict, message: "Basecamp task 7004 is already running"))
                }
                guard let index = listed.firstIndex(where: { $0.task.taskId == taskId }) else {
                    throw HerderError.Rejected(info: ErrorInfo(code: .notFound, message: "no task \(taskId)"))
                }
                listed[index].state = .queued
                listed[index].projectId = listed[index].projectId ?? projectId
                return .task(task: listed[index])
            default:
                return .applied
            }
        }
    }

    @MainActor @Test func theHubsAreAskedAndAStartGoesToTheTasksHub() async throws {
        let hubs = Hubs()
        let send: FleetTasks.Send = { try hubs.send($0, $1) }
        let model = FleetTasks()
        await model.refresh(hubs: ["h-hub", "old-hub", "down-hub"], send: send)
        #expect(model.tasks(hubs: ["h-hub", "old-hub", "down-hub"]).count == 8)
        // A hub too old for tasks has none; one that fails says why.
        if case .loaded(let none)? = model.read["old-hub"] {
            #expect(none.isEmpty)
        } else {
            Issue.record("the old hub's tasks")
        }
        if case .failed(let why)? = model.read["down-hub"] {
            #expect(why == "the hub is restarting")
        } else {
            Issue.record("the down hub's failure")
        }

        // An unlinked task starts in the project picked, on its hub.
        let unlinked = try #require(model.tasks(hubs: ["h-hub"]).first { $0.task.task.taskId == "WEB-31" })
        try await model.start(unlinked, projectId: "p-app", send: send)
        let last = try #require(hubs.sent.last)
        #expect(last.0 == "h-hub")
        if case .startTask(let tracker, let taskId, let projectId) = last.1 {
            #expect(tracker == .jira)
            #expect(taskId == "WEB-31")
            #expect(projectId == "p-app")
        } else {
            Issue.record("Start sent \(last.1)")
        }
        let started = try #require(model.tasks(hubs: ["h-hub"]).first { $0.task.task.taskId == "WEB-31" })
        #expect(started.task.state == .queued)
        #expect(model.starting.isEmpty)

        // A refusal is thrown, for Tasks to say in plain words.
        let failed = try #require(model.tasks(hubs: ["h-hub"]).first { $0.task.task.taskId == "7004" })
        await #expect(throws: HerderError.self) { try await model.start(failed, projectId: nil, send: send) }
        #expect(model.starting.isEmpty)
    }
}
