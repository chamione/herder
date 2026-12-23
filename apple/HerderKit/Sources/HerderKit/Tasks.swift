import Herder
import SwiftUI

// Tasks (docs/specs/trackers.md, "Where people see it"), as the Linux app's `tasks.rs`: the
// Basecamp to-dos and Jira issues of every hub this device is on, in two sections, Assigned to
// me and For the agent, each grouped by herder project with the tracker projects no herder
// project takes tasks from last. Each task shows its tracker, title and state, links to its
// session and pull request, opens its page, and has Start while it is not running; one of an
// unlinked tracker project asks which herder project to run it in.
//
// Nothing pushes tasks to the apps: the hubs are asked with `list_tasks` when Tasks or a
// project's list shows, on pull to refresh, every 30 seconds while either shows, and after a
// Start.

/// A task as a hub listed it.
struct HubTask: Identifiable {
    let hub: HostId
    let task: TrackerTask
    var id: String { "\(hub)/\(task.task.tracker.slug)/\(task.task.taskId)" }
}

/// A section's tasks of one herder project, or of one tracker project no herder project takes
/// tasks from.
struct TaskGroup: Identifiable {
    let id: String
    /// The herder project's name, or "Basecamp · Website".
    let title: String
    /// Whether a herder project takes its tasks: Start runs them there.
    let linked: Bool
    var tasks: [HubTask]
}

/// A section of Tasks, its groups in order.
struct TaskSectionGroups: Identifiable {
    let section: TaskSection
    let groups: [TaskGroup]
    var id: String { TaskWords.title(section) }
}

/// How Tasks says things, the same words as the Linux app's `tasks.rs`.
enum TaskWords {
    /// How often the hubs are asked again while Tasks or a project's list shows.
    static let poll = Duration.seconds(30)
    /// Tasks' symbol, in the sidebar and the buttons that open it.
    static let symbol = "checklist"

    static func title(_ section: TaskSection) -> String {
        switch section {
        case .assignedToMe: "Assigned to me"
        case .forTheAgent: "For the agent"
        }
    }

    /// What a section with no tasks says.
    static func empty(_ section: TaskSection) -> String {
        switch section {
        case .assignedToMe: "Nothing is assigned to you"
        case .forTheAgent: "No tasks for the agent"
        }
    }

    /// A state's word, and its dot's tone.
    static func state(_ state: Herder.TaskState) -> (text: String, tone: Tone) {
        switch state {
        case .new: ("New", .neutral)
        case .queued: ("Queued", .info)
        case .running: ("Running", .success)
        case .prOpen: ("PR open", .success)
        case .failed: ("Failed", .danger)
        case .closedInTracker: ("Closed in tracker", .neutral)
        }
    }

    /// Whether a task has Start: not while its run waits or goes, which the hub refuses.
    static func startable(_ state: Herder.TaskState) -> Bool {
        state != .queued && state != .running
    }

    /// What a task's row says under its title: its state, the tracker project when the group
    /// does not say it, the hub when there are several, and why it failed.
    static func status(_ task: HubTask, hub: String?) -> String {
        var parts = [Self.state(task.task.state).text]
        if task.task.projectId != nil { parts.append(task.task.trackerProjectName) }
        if let hub { parts.append("on \(hub)") }
        if task.task.state == .failed, let message = task.task.message { parts.append(message) }
        return parts.joined(separator: " · ")
    }

    /// The sections, Assigned to me first, of `tasks` (of the herder project `only`, when
    /// given): each by herder project in name order, then the tracker projects no herder
    /// project takes tasks from, by name. A task keeps the order its hub listed it in.
    static func sections(_ tasks: [HubTask], projectName: (ProjectId) -> String,
                         only: ProjectId?) -> [TaskSectionGroups] {
        [TaskSection.assignedToMe, .forTheAgent].map { section in
            var groups: [TaskGroup] = []
            for task in tasks where task.task.section == section && (only == nil || task.task.projectId == only) {
                let tracker = task.task.task.tracker
                let (id, title) = if let project = task.task.projectId {
                    ("project/\(project)", projectName(project))
                } else {
                    ("tracker/\(tracker.slug)/\(task.task.trackerProject)", "\(tracker.name) · \(task.task.trackerProjectName)")
                }
                if let index = groups.firstIndex(where: { $0.id == id }) {
                    groups[index].tasks.append(task)
                } else {
                    groups.append(TaskGroup(id: id, title: title, linked: task.task.projectId != nil, tasks: [task]))
                }
            }
            groups.sort { a, b in
                (a.linked ? 0 : 1, a.title.lowercased(), a.id) < (b.linked ? 0 : 1, b.title.lowercased(), b.id)
            }
            return TaskSectionGroups(section: section, groups: groups)
        }
    }

    /// How many of the agent's tasks of `projectId` are open: new, queued or running.
    static func openAgentTasks(_ tasks: [HubTask], projectId: ProjectId) -> Int {
        tasks.filter { task in
            task.task.section == .forTheAgent && task.task.projectId == projectId
                && [.new, .queued, .running].contains(task.task.state)
        }.count
    }

    /// A project's count, as its button says it: "3 agent tasks".
    static func count(_ count: Int) -> String {
        count == 1 ? "1 agent task" : "\(count) agent tasks"
    }

    /// Why a Start failed, in plain words: the hub's reason as a sentence after what failed.
    static func startError(title: String, why: String) -> String {
        var sentence = why.trimmingCharacters(in: .whitespacesAndNewlines)
        if let first = sentence.first {
            sentence = first.uppercased() + sentence.dropFirst()
        }
        if !(sentence.hasSuffix(".") || sentence.hasSuffix("!") || sentence.hasSuffix("?")) {
            sentence += "."
        }
        return "Couldn’t start “\(title)”. \(sentence)"
    }
}

/// The tasks every hub last listed, shared by Tasks and the projects' counts.
@MainActor @Observable
final class FleetTasks {
    typealias Send = @MainActor (HostId, CommandBody) async throws -> CommandResult

    static let shared = FleetTasks()

    /// What each hub last answered.
    private(set) var read: [HostId: Load<[TrackerTask]>] = [:]
    /// The tasks being started, by `HubTask.id`.
    private(set) var starting: Set<String> = []

    /// Every task `hubs` last listed, in their order.
    func tasks(hubs: [HostId]) -> [HubTask] {
        hubs.flatMap { hub -> [HubTask] in
            guard case .loaded(let tasks)? = read[hub] else { return [] }
            return tasks.map { HubTask(hub: hub, task: $0) }
        }
    }

    /// Asks each of `hubs` for its tasks. A hub too old for tasks has none; a failure to ask
    /// again keeps what it listed before.
    func refresh(hubs: [HostId], send: Send) async {
        for hub in hubs {
            do {
                guard case .tasks(let tasks) = try await send(hub, .listTasks) else {
                    throw HerderError.Local(detail: "the hub did not list its tasks")
                }
                read[hub] = .loaded(tasks)
            } catch let error as HerderError where error.needsNewerHerder {
                read[hub] = .loaded([])
            } catch {
                if case .loaded? = read[hub] { continue }
                read[hub] = .failed(describe(error))
            }
        }
    }

    /// Starts `task`, in `projectId` when its tracker project feeds none, and shows how it
    /// stands after; a refusal is thrown.
    func start(_ task: HubTask, projectId: ProjectId?, send: Send) async throws {
        starting.insert(task.id)
        defer { starting.remove(task.id) }
        let ref = task.task.task
        let answer = try await send(task.hub, .startTask(tracker: ref.tracker, taskId: ref.taskId, projectId: projectId))
        if case .task(let started) = answer, case .loaded(var tasks)? = read[task.hub],
           let index = tasks.firstIndex(where: { $0.task.tracker == ref.tracker && $0.task.taskId == ref.taskId }) {
            tasks[index] = started
            read[task.hub] = .loaded(tasks)
        }
    }
}

extension Fleet {
    /// The hubs Tasks asks: those this device is on, connected.
    var taskHubs: [Machine] {
        machines.filter { $0.isHub && $0.role != nil && $0.connection == .connected }
    }

    /// Every task the hubs last listed.
    var trackerTasks: [HubTask] {
        FleetTasks.shared.tasks(hubs: taskHubs.map(\.hostId))
    }

    /// Asks the hubs for their tasks.
    func refreshTasks() async {
        let client = client
        await FleetTasks.shared.refresh(hubs: taskHubs.map(\.hostId)) { hub, command in
            try await client.send(hostId: hub, command: command)
        }
    }

    /// Starts `task` on its hub; a refusal is thrown.
    func startTask(_ task: HubTask, projectId: ProjectId?) async throws {
        let client = client
        try await FleetTasks.shared.start(task, projectId: projectId) { hub, command in
            try await client.send(hostId: hub, command: command)
        }
    }
}

extension View {
    /// Asks the hubs for their tasks now and every 30 seconds while this shows.
    func pollsTasks(_ fleet: Fleet) -> some View {
        task(id: fleet.taskHubs.map(\.hostId)) {
            while !Task.isCancelled {
                await fleet.refreshTasks()
                try? await Task.sleep(for: TaskWords.poll)
            }
        }
    }
}

/// Tasks: the sidebar's on the Mac and iPad, a page of the Projects tab on iPhone, and a
/// project's, filtered to it, from its count.
// screen: tasks
struct TasksView: View {
    let fleet: Fleet
    /// The herder project the list is filtered to; nil for every task.
    @State private var only: ProjectId?
    @State private var refusal: String?
    @Environment(\.openURL) private var openURL

    init(fleet: Fleet, only: ProjectId? = nil) {
        self.fleet = fleet
        _only = State(initialValue: only)
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 26) {
                content
            }
            .pageColumn(width: Theme.settingsWidth)
            .padding(.vertical, Space.p20)
        }
        .background(.ground)
        .refreshable { await fleet.refreshTasks() }
        .pollsTasks(fleet)
        .navigationTitle("Tasks")
        .accessibilityIdentifier("tasks")
    }

    @ViewBuilder private var content: some View {
        let model = FleetTasks.shared
        let hubs = fleet.taskHubs
        let several = hubs.count > 1
        let shown = TaskWords.sections(fleet.trackerTasks, projectName: fleet.projectName, only: only)
        let projects = JobSheet.projects(fleet)
        if hubs.isEmpty {
            EmptyState(symbol: TaskWords.symbol, title: "Tasks need a hub",
                       message: "Basecamp to-dos and Jira issues come through a hub with the integrations on.")
                .frame(maxWidth: .infinity, minHeight: 240)
        } else {
            if let only {
                Callout(tone: .info, title: "Only \(fleet.projectName(only))’s tasks") {
                    Button("Show all") { self.only = nil }.buttonStyle(.secondary)
                }
            }
            if let refusal {
                Callout(tone: .danger, title: refusal) {
                    Button("Dismiss") { self.refusal = nil }.buttonStyle(.secondary)
                }
            }
            ForEach(hubs, id: \.hostId) { hub in
                if case .failed(let why)? = model.read[hub.hostId] {
                    Callout(tone: .danger, title: "Couldn’t list the tasks on \(hub.name)", message: why) {
                        Button("Try again") { Task { await fleet.refreshTasks() } }.buttonStyle(.secondary)
                    }
                }
            }
            if hubs.allSatisfy({ model.read[$0.hostId] == nil }) {
                ProgressView().controlSize(.small).frame(maxWidth: .infinity, minHeight: 120)
            } else {
                ForEach(shown) { section in
                    VStack(alignment: .leading, spacing: Space.p12) {
                        Text(TaskWords.title(section.section)).font(Theme.heading).foregroundStyle(Theme.text)
                        if section.groups.isEmpty {
                            SettingsGroup { EmptyRow(text: TaskWords.empty(section.section)) }
                        }
                        ForEach(section.groups) { group in
                            SettingsList(title: group.title, caption: group.linked ? "" : "Feeds no herder project") {
                                ForEach(Array(group.tasks.enumerated()), id: \.element.id) { index, task in
                                    if index > 0 { RowDivider() }
                                    row(task, hub: several ? hubs.first { $0.hostId == task.hub }?.name : nil,
                                        going: model.starting.contains(task.id), projects: projects)
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// A task's row: its tracker's logo, title and state, its session's and pull request's
    /// links and Start; the row opens the task's page.
    private func row(_ task: HubTask, hub: String?, going: Bool,
                     projects: [(id: ProjectId, name: String)]) -> some View {
        let ref = task.task.task
        return DataRow(title: task.task.title, subtitle: TaskWords.status(task, hub: hub),
                       open: { if let url = URL(string: ref.url) { openURL(url) } }) {
            IntegrationLogo(integration: ref.tracker.integration, size: 28)
        } accessories: {
            if let host = task.task.hostId, let session = task.task.sessionId {
                Button("Session") { open(host: host, session: session) }
                    .buttonStyle(.secondary)
                    .help("Open its session in herder")
            }
            if let pr = task.task.prUrl, let url = URL(string: pr) {
                Button("Pull request") { openURL(url) }
                    .buttonStyle(.secondary)
                    .help(pr)
            }
            if TaskWords.startable(task.task.state) {
                StartTaskButton(task: task, projects: projects, going: going) { projectId in
                    start(task, projectId: projectId)
                }
            }
        }
        .subtitleDot(TaskWords.state(task.task.state).tone)
        .help("Open in \(ref.tracker.name)")
        .accessibilityIdentifier("task-\(ref.taskId)")
    }

    private func start(_ task: HubTask, projectId: ProjectId?) {
        Task {
            do {
                try await fleet.startTask(task, projectId: projectId)
                refusal = nil
            } catch {
                refusal = TaskWords.startError(title: task.task.title, why: describe(error))
            }
            await fleet.refreshTasks()
        }
    }

    /// Opens a run's session: on its machine, or the hub's copy of it when this device does
    /// not reach that machine.
    private func open(host: HostId, session: SessionId) {
        let lists = fleet.machines.filter { $0.sessions.contains { $0.sessionId == session } }
        let machine = lists.first { $0.hostId == host } ?? lists.first
        let key = SessionKey(hostId: machine?.hostId ?? host, sessionId: session)
        if let url = URL(string: ShortcutActions.link(key)) { openURL(url) }
    }
}

/// Start: a button for a task whose tracker project feeds a herder project; for one that feeds
/// none, a menu of the herder projects to run it in.
// screen: task-start
struct StartTaskButton: View {
    let task: HubTask
    let projects: [(id: ProjectId, name: String)]
    let going: Bool
    let start: (ProjectId?) -> Void

    var body: some View {
        if task.task.projectId != nil {
            Button("Start") { start(nil) }
                .buttonStyle(.secondary)
                .disabled(going)
                .accessibilityIdentifier("task-start-\(task.task.task.taskId)")
        } else {
            Menu("Start") {
                Section("Run it in") {
                    ForEach(projects, id: \.id) { project in
                        Button(project.name) { start(project.id) }
                    }
                }
                if projects.isEmpty { Text("No herder projects yet") }
            }
            .fixedSize()
            .disabled(going)
            .help("Pick the herder project to run it in")
            .accessibilityIdentifier("task-start-\(task.task.task.taskId)")
        }
    }
}

/// A project's count of its open agent tasks, in its header: it opens Tasks filtered to the
/// project. Nothing while it has none.
// screen: project-task-count
struct ProjectTaskCount: View {
    let fleet: Fleet
    let projectId: ProjectId
    @Environment(\.pages) private var pages

    var body: some View {
        let count = TaskWords.openAgentTasks(fleet.trackerTasks, projectId: projectId)
        if count > 0 {
            PaneButton(title: TaskWords.count(count), symbol: TaskWords.symbol) {
                pages.open(.tasks(projectId: projectId))
            }
            .help("Show the project’s tasks")
            .accessibilityIdentifier("project-task-count")
        }
    }
}
