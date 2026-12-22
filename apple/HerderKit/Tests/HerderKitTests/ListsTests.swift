import Foundation
import Herder
@testable import HerderKit
import Testing

func machine(
    _ hostId: HostId, name: String, sessions: [SessionId], projects: [Project] = [], hosts: [FleetHost] = [],
    accounts: [Account] = [], providers: [ProviderStatus] = [], role: Role? = .owner, personId: PersonId? = nil,
    connection: ConnectionState = .connected
) -> Machine {
    Machine(
        hostId: hostId, name: name, addresses: [], fingerprint: "", connection: connection,
        quality: ConnectionQuality(connectedSince: nil, reconnects: 0, lastRttMs: nil, averageRttMs: nil, minRttMs: nil,
                                   maxRttMs: nil, missedPongs: 0),
        role: role, personId: personId,
        sessions: sessions.map {
            SessionHead(sessionId: $0, hostId: nil, headSeq: 0, status: .idle, parent: nil, parentHost: nil, task: nil,
                        title: nil, projectId: nil, chat: false, accountId: "main", childrenNeedYou: 0, queue: [],
                        threads: [])
        },
        hosts: hosts, projects: projects, accounts: accounts, failover: FailoverSettings(pin: false),
        providers: providers, terminals: [], resources: nil, sessionUsage: [:], hub: nil)
}

struct ListsTests {
    @Test func requestsAreNewestFirst() {
        var older = Script("01A")
        var newer = Script("01B")
        // `newer` asks later: its events are stamped after two of `older`'s.
        _ = newer.event(.turnStarted(turnId: "x"))
        _ = newer.event(.turnStarted(turnId: "x"))
        let sessions = [
            older.key: older.model([
                created(), .approvalRequested(approvalId: "a", turnId: "t", toolCallId: "i", summary: "old", routedTo: .user, reason: nil, secret: nil, secretRequest: nil),
            ]),
            newer.key: newer.model([
                created(), .approvalRequested(approvalId: "b", turnId: "t", toolCallId: "i", summary: "new", routedTo: .user, reason: nil, secret: nil, secretRequest: nil),
            ]),
        ]
        let lists = Lists(machines: [machine("host-a", name: "a", sessions: ["01A", "01B"])], sessions: sessions)
        #expect(lists.requests.map(\.requestId) == ["b", "a"])
    }

    @Test func questionsAskedTogetherAreOneRequest() {
        var script = Script("01A")
        func ask(_ id: String) -> EventBody {
            .questionAsked(questionId: id, turnId: "t1", text: "Which?", choices: ["Red", "Blue"], multiSelect: false, routedTo: .user, reason: nil)
        }
        let model = script.model([
            created(), .turnStarted(turnId: "t1"), ask("q1"), ask("q2"), ask("q3"),
            .questionAnswered(questionId: "q1", answer: .choice(index: 0), answeredBy: .user),
        ])
        let lists = Lists(machines: [machine("host-a", name: "a", sessions: ["01A"])], sessions: [script.key: model])
        #expect(lists.requests.map(\.requestId) == ["q2"])
        #expect(lists.requests.first?.step == .init(number: 2, of: 3))
        #expect(lists.requests.first?.more == 1)
    }

    @Test func usedModelsAreEachMachinesNewestFirstAndChildrenByParent() {
        var old = Script("01A", host: "h")
        var new = Script("01B", host: "h")
        // `new`'s events are stamped after `old`'s.
        _ = new.event(.turnStarted(turnId: "x"))
        let sessions = [
            old.key: old.model([created(model: "sonnet")]),
            new.key: new.model([created(parent: "01A", model: "opus")]),
        ]
        let lists = Lists(machines: [machine("h", name: "h", sessions: ["01A", "01B"])], sessions: sessions)
        #expect(lists.usedModels["h"]?["claude"] == ["opus", "sonnet"])
        #expect(lists.children[old.key] == [new.key])
    }

    @Test func childrenFollowTheirParentOldestFirst() {
        var parent = Script("01A")
        var older = Script("01B")
        var younger = Script("01C")
        var other = Script("01D")
        let sessions = [
            parent.key: parent.model([created(task: "Lead")]),
            older.key: older.model([created(task: "First", parent: "01A")]),
            younger.key: younger.model([
                created(task: "Second", parent: "01A"),
                .approvalRequested(approvalId: "a", turnId: "t", toolCallId: "i", summary: "s", routedTo: .user, reason: nil, secret: nil, secretRequest: nil),
            ]),
            other.key: other.model([created(task: "Solo")]),
        ]
        let lists = Lists(
            machines: [machine("host-a", name: "a", sessions: ["01A", "01B", "01C", "01D"])], sessions: sessions)
        let rows = lists.projects.flatMap(\.sessions)
        #expect(rows.map(\.title) == ["Solo", "Lead", "First", "Second"])
        #expect(rows.map(\.depth) == [0, 0, 1, 1])
        #expect(rows[1].children == 2)
        #expect(rows[1].childrenNeedYou == 1)
    }

    @Test func projectsAreNamedByTheirMachineAndSpanMachines() {
        var onA = Script("01A", host: "host-a")
        var onB = Script("01B", host: "host-b")
        let project = Project(projectId: "github.com/acme/demo", name: "Demo", paths: [], defaultPermissionMode: nil, defaultAccount: nil, setupCommand: nil)
        let machines = [
            machine("host-a", name: "alpha", sessions: ["01A"], projects: [project]),
            machine("host-b", name: "beta", sessions: ["01B"]),
        ]
        var withProject = machines
        withProject[0].sessions[0].projectId = "github.com/acme/demo"
        withProject[1].sessions[0].projectId = "github.com/acme/demo"
        let lists = Lists(machines: withProject, sessions: [
            onA.key: onA.model([created()]), onB.key: onB.model([created()]),
        ])
        #expect(lists.projects.map(\.name) == ["Demo"])
        // Its sessions run on both machines, so its rows name theirs.
        #expect(ProjectSessions.spansMachines(lists.projects[0].sessions))
        // Rows carry the project's id, so they can show its icon.
        #expect(lists.projects[0].sessions.map(\.projectId) == ["github.com/acme/demo", "github.com/acme/demo"])
    }

    @Test func archivedSessionsLeaveTheirTreeUnlessTheyLeadALiveOne() {
        let archive = EventBody.sessionStatusChanged(status: .archived, retryAt: nil)
        var scripts = ["01A", "01B", "01C", "01D", "01E", "01F", "01G"].map { Script($0) }
        let sessions = [
            scripts[0].model([created(task: "Live lead")]),
            scripts[1].model([created(task: "Archived child of a live lead", parent: "01A"), archive]),
            scripts[2].model([created(task: "Live child", parent: "01A")]),
            scripts[3].model([created(task: "Archived lead"), archive]),
            scripts[4].model([created(task: "Its archived child", parent: "01D"), archive]),
            scripts[5].model([created(task: "Archived lead of a live child"), archive]),
            scripts[6].model([created(task: "Live child of an archived lead", parent: "01F")]),
        ]
        var host = machine("host-a", name: "a", sessions: scripts.map(\.key.sessionId))
        for index in host.sessions.indices { host.sessions[index].projectId = "github.com/acme/app" }
        let lists = Lists(machines: [host], sessions: Dictionary(uniqueKeysWithValues: sessions.map { ($0.key, $0) }))
        let project = lists.projects[0]
        // An archived lead still leads its live child; an archived child leaves its live lead.
        #expect(project.live.map(\.title) == [
            "Archived lead of a live child", "Live child of an archived lead", "Live lead", "Live child",
        ])
        #expect(project.live.map(\.depth) == [0, 1, 0, 1])
        // Archived holds the tree archived whole, then the live lead's archived child, top-level.
        #expect(project.archived.map(\.title) == ["Archived lead", "Its archived child", "Archived child of a live lead"])
        #expect(project.archived.map(\.depth) == [0, 1, 0])
        #expect(project.sessions.map(\.key) == (project.live + project.archived).map(\.key))
        // A lead counts all its children, archived or not.
        #expect(project.live[2].children == 2)
    }

    /// A journal replays a page at a time, nothing of it before the first page: an archived
    /// session stays in Archived while it does, as its machine lists it, though the page
    /// folded so far shows it running and asking. Once folded as far as listed, the journal
    /// says where it stands.
    @Test func archivedSessionsStayArchivedWhileTheirJournalReplays() {
        let unloaded = Script("01A")
        var paged = Script("01B")
        var caughtUp = Script("01C")
        let ask = EventBody.questionAsked(questionId: "q", turnId: "t1", text: "Which?", choices: [], multiSelect: false,
                                          routedTo: .user, reason: nil)
        let sessions = [
            paged.key: paged.model([
                created(task: "First page"), .sessionStatusChanged(status: .running, retryAt: nil),
                .turnStarted(turnId: "t1"), ask,
            ]),
            // Unarchived since it was listed: what is folded is newer than the listing.
            caughtUp.key: caughtUp.model([created(task: "Brought back"), .sessionStatusChanged(status: .idle, retryAt: nil)]),
        ]
        var host = machine("host-a", name: "a", sessions: [unloaded.key.sessionId, paged.key.sessionId, caughtUp.key.sessionId])
        for index in host.sessions.indices {
            host.sessions[index].projectId = "github.com/acme/app"
            host.sessions[index].status = .archived
            host.sessions[index].headSeq = 20
        }
        host.sessions[2].headSeq = 1
        let lists = Lists(machines: [host], sessions: sessions)
        let project = lists.projects[0]
        #expect(project.live.map(\.key) == [caughtUp.key])
        #expect(Set(project.archived.map(\.key)) == [unloaded.key, paged.key])
        #expect(project.archived.allSatisfy { $0.state == .archived })
        // The question the first page asks was answered or voided further on.
        #expect(lists.requests.isEmpty)
    }

    @Test func archivingAParentKeepsItsChildrenUnderIt() {
        var parent = Script("01A")
        var child = Script("01B")
        var host = machine("host-a", name: "a", sessions: ["01A", "01B"])
        for index in host.sessions.indices { host.sessions[index].projectId = "github.com/acme/app" }
        let lists = Lists(machines: [host], sessions: [
            parent.key: parent.model([created()]),
            child.key: child.model([created(parent: "01A"), .sessionStatusChanged(status: .running, retryAt: nil)]),
        ], archiving: [parent.key])
        #expect(lists.projects[0].live.map(\.key) == [parent.key, child.key])
        #expect(lists.projects[0].live.map(\.depth) == [0, 1])
        #expect(lists.projects[0].archived.isEmpty)
    }

    @Test func archivingAChildMovesItAndItsArchivedChildrenToArchived() {
        var parent = Script("01A")
        var child = Script("01B")
        var grandchild = Script("01C")
        var host = machine("host-a", name: "a", sessions: ["01A", "01B", "01C"])
        for index in host.sessions.indices { host.sessions[index].projectId = "github.com/acme/app" }
        let lists = Lists(machines: [host], sessions: [
            parent.key: parent.model([created()]), child.key: child.model([created(parent: "01A")]),
            grandchild.key: grandchild.model([
                created(parent: "01B"), .sessionStatusChanged(status: .archived, retryAt: nil),
            ]),
        ], archiving: [child.key])
        #expect(lists.projects[0].live.map(\.key) == [parent.key])
        #expect(lists.projects[0].live[0].children == 1)
        #expect(lists.projects[0].archived.map(\.key) == [child.key, grandchild.key])
        #expect(lists.projects[0].archived.map(\.depth) == [0, 1])
    }

    @Test func aChildIsNestedByTheListsParentBeforeItsEventsLoad() {
        var parent = Script("01A")
        var host = machine("host-a", name: "a", sessions: ["01A", "01B"])
        host.sessions[1].parent = "01A"
        let lists = Lists(machines: [host], sessions: [parent.key: parent.model([created()])])
        #expect(lists.projects[0].sessions.map(\.key.sessionId) == ["01A", "01B"])
        #expect(lists.projects[0].sessions.map(\.depth) == [0, 1])
    }

    /// `trash-can` runs the parent; it spawned its child on `mac`.
    @Test func aChildOnAnotherMachineIsNestedUnderItsParent() {
        var parent = Script("01A", host: "trash-can")
        var child = Script("01B", host: "mac")
        var trash = machine("trash-can", name: "trash-can", sessions: ["01A"])
        var mac = machine("mac", name: "mac", sessions: ["01B"])
        trash.sessions[0].projectId = "github.com/acme/app"
        mac.sessions[0].projectId = "github.com/acme/app"
        mac.sessions[0].parent = "01A"
        mac.sessions[0].parentHost = "trash-can"
        let sessions = [
            parent.key: parent.model([created()]),
            child.key: child.model([created(parent: "01A", parentHost: "trash-can")]),
        ]
        let lists = Lists(machines: [trash, mac], sessions: sessions)
        #expect(lists.projects[0].live.map(\.key) == [parent.key, child.key])
        #expect(lists.projects[0].live.map(\.depth) == [0, 1])
        #expect(lists.projects[0].live[0].children == 1)
        #expect(lists.children[parent.key] == [child.key])
        #expect(lists.board().map(\.lead.key) == [parent.key])

        // Before the child's events load, the list's parent stands in.
        let listedOnly = Lists(machines: [trash, mac], sessions: [parent.key: parent.model([created()])])
        #expect(listedOnly.projects[0].live.map(\.depth) == [0, 1])
    }

    /// Only a hub reaches both machines: its copies are keyed by the hub, the parent found by
    /// the host it runs on.
    @Test func aChildOnAnotherMachineIsNestedUnderItsParentThroughAHub() {
        var hub = machine("hub", name: "hub", sessions: ["01A", "01B"], hosts: [
            FleetHost(hostId: "trash-can", hostName: "trash-can", online: true, lastSeen: ""),
            FleetHost(hostId: "mac", hostName: "mac", online: true, lastSeen: ""),
        ])
        for (index, host) in ["trash-can", "mac"].enumerated() {
            hub.sessions[index].hostId = host
            hub.sessions[index].projectId = "github.com/acme/app"
        }
        hub.sessions[1].parent = "01A"
        hub.sessions[1].parentHost = "trash-can"
        let lists = Lists(machines: [hub], sessions: [:])
        #expect(lists.projects[0].live.map(\.key.sessionId) == ["01A", "01B"])
        #expect(lists.projects[0].live.map(\.depth) == [0, 1])
    }

    @Test func aSessionBeingArchivedIsListedArchivedAlready() {
        var archiving = Script("01A")
        var live = Script("01B")
        var host = machine("host-a", name: "a", sessions: ["01A", "01B"])
        for index in host.sessions.indices { host.sessions[index].projectId = "github.com/acme/app" }
        let lists = Lists(machines: [host], sessions: [
            archiving.key: archiving.model([created()]), live.key: live.model([created()]),
        ], archiving: [archiving.key])
        #expect(lists.projects[0].live.map(\.key) == [live.key])
        #expect(lists.projects[0].archived.map(\.key) == [archiving.key])
    }

    @Test func aRemovedProjectLeavesTheListWithItsArchivedSessions() {
        // The machine lists neither the project nor a project for its sessions: it was removed.
        var archived = Script("01A")
        var live = Script("01B")
        let lists = Lists(machines: [machine("host-a", name: "a", sessions: ["01A", "01B"])], sessions: [
            archived.key: archived.model([created(), .sessionStatusChanged(status: .archived, retryAt: nil)]),
            live.key: live.model([created()]),
        ])
        // The live session waits for a project; the archived one keeps none in the list.
        #expect(lists.projects.map(\.projectId) == [nil])
        #expect(lists.projects[0].sessions.map(\.key) == [live.key])

        let withoutLive = Lists(machines: [machine("host-a", name: "a", sessions: ["01A"])], sessions: [
            archived.key: archived.model([created(), .sessionStatusChanged(status: .archived, retryAt: nil)]),
        ])
        #expect(withoutLive.projects.isEmpty)
    }

    @Test func aScheduledRunIsListedOnlyWhileItsTreeNeedsTheUser() {
        var own = Script("01A")
        var run = Script("01B")
        var child = Script("01C")
        var host = machine("host-a", name: "a", sessions: ["01A", "01B", "01C"])
        host.sessions[1].scheduleRun = RunRef(scheduleId: "nightly", runId: "run-1")
        let ask = EventBody.approvalRequested(approvalId: "a", turnId: "t", toolCallId: "i", summary: "Push it",
                                              routedTo: .user, reason: nil, secret: nil, secretRequest: nil)
        let base: [EventBody] = [created(task: "Look into it", parent: "01B")]
        func lists(child events: [EventBody]) -> Lists {
            Lists(machines: [host], sessions: [
                own.key: own.model([created(task: "My own work")]),
                run.key: run.model([created(task: "Nightly herder improvements")]),
                child.key: child.model(events),
            ])
        }
        // Working on its own, the run is reached from its job, and its child with it.
        let quiet = lists(child: base)
        #expect(quiet.projects.flatMap(\.sessions).map(\.title) == ["My own work"])
        #expect(quiet.board().map(\.lead.title) == ["My own work"])
        // Its child asks the user: the run is listed, with the child under it, until answered.
        let asking = lists(child: base + [ask])
        #expect(asking.projects.flatMap(\.sessions).map(\.title).sorted()
            == ["Look into it", "My own work", "Nightly herder improvements"])
        #expect(asking.board().map(\.lead.title).sorted() == ["My own work", "Nightly herder improvements"])
        #expect(asking.requests.map(\.requestId) == ["a"])
    }

    @Test func chatsAreListedApartFromProjectsAndTheBoard() {
        let archive = EventBody.sessionStatusChanged(status: .archived, retryAt: nil)
        var project = Script("01A")
        var chat = Script("01B")
        var archivedChat = Script("01C")
        var chatChild = Script("01D")
        var host = machine("host-a", name: "a", sessions: ["01A", "01B", "01C", "01D"])
        for index in 1...3 { host.sessions[index].chat = true }
        let lists = Lists(machines: [host], sessions: [
            project.key: project.model([created(task: "Not in a project yet")]),
            chat.key: chat.model([created(task: "What is a monad?")]),
            archivedChat.key: archivedChat.model([created(task: "Old question"), archive]),
            chatChild.key: chatChild.model([created(task: "Look it up", parent: "01B")]),
        ])
        // Only the session waiting for its project is in "No project yet".
        #expect(lists.projects.map(\.name) == ["No project yet"])
        #expect(lists.projects[0].sessions.map(\.title) == ["Not in a project yet"])
        #expect(lists.chats.map(\.title) == ["What is a monad?", "Look it up"])
        #expect(lists.chats.map(\.depth) == [0, 1])
        #expect(lists.archivedChats.map(\.title) == ["Old question"])
        #expect(lists.board().map(\.lead.title) == ["Not in a project yet"])
    }

    @Test func aChatDraftIsKeptApartFromProjectsAndPaths() {
        let chat = Draft(hostId: "host-a")
        #expect(chat.isChat)
        #expect(chat.key == Draft.chatKey)
        #expect(chat.createArguments.repo == nil && chat.createArguments.projectId == nil)
        #expect(!Draft(hostId: "host-a", projectId: "github.com/acme/app").isChat)
        #expect(!Draft(hostId: "host-a", repo: "/src/app").isChat)
    }

    @Test func anOfflineMachineCountsTheWorkLeftOpenOnIt() {
        var running = Script("01A")
        var asking = Script("01B")
        var idle = Script("01C")
        let devbox = machine("host-a", name: "devbox", sessions: ["01A", "01B", "01C"],
                             connection: .disconnected(error: "gone"))
        let lists = Lists(machines: [devbox], sessions: [
            running.key: running.model([created(), .sessionStatusChanged(status: .running, retryAt: nil)]),
            asking.key: asking.model([
                created(), .approvalRequested(approvalId: "a", turnId: "t", toolCallId: "i", summary: "s", routedTo: .user,
                                              reason: nil, secret: nil, secretRequest: nil),
            ]),
            idle.key: idle.model([created()]),
        ])
        #expect(lists.machines.first?.openWork == 2)
        #expect(StalledWork.line(lists.machines) == "devbox is offline · 2 sessions wait on it")
    }

    @Test func aHubSessionShowsItsHostAndWhetherItIsOffline() {
        var script = Script("01A", host: "hub")
        var hub = machine("hub", name: "hub", sessions: ["01A"], hosts: [
            FleetHost(hostId: "h1", hostName: "builder", online: false, lastSeen: "2026-01-01T00:00:00Z"),
        ])
        hub.sessions[0].hostId = "h1"
        let lists = Lists(machines: [hub], sessions: [script.key: script.model([created()])])
        let row = lists.projects.flatMap(\.sessions).first
        #expect(row?.machine == "builder")
        #expect(row?.machineOffline == true)
        #expect(lists.machines.first?.hosts.map(\.sessions) == [1])
    }

    /// Three projects on one machine: "Alpha" active first, "Beta" active last, "Idle" with no
    /// sessions, and a session no project holds yet.
    private func threeProjects() -> Lists {
        var alpha = Script("01A")
        var beta = Script("01B")
        var loose = Script("01C")
        var other = Script("01D")
        let projects = [
            Project(projectId: "github.com/acme/alpha", name: "Alpha", paths: ["/src/alpha"], defaultPermissionMode: nil,
                    defaultAccount: nil, setupCommand: nil),
            Project(projectId: "github.com/acme/beta", name: "Beta", paths: ["/src/beta-repo"], defaultPermissionMode: nil,
                    defaultAccount: nil, setupCommand: nil),
            Project(projectId: "github.com/acme/idle", name: "Idle", paths: ["/src/idle"], defaultPermissionMode: nil,
                    defaultAccount: nil, setupCommand: nil),
        ]
        var host = machine("host-a", name: "a", sessions: ["01A", "01B", "01C", "01D"], projects: projects)
        host.sessions[0].projectId = "github.com/acme/alpha"
        host.sessions[1].projectId = "github.com/acme/beta"
        host.sessions[3].projectId = "github.com/acme/alpha"
        // Beta's session has the latest event of all.
        return Lists(machines: [host], sessions: [
            alpha.key: alpha.model([created(task: "Fix the login page")]),
            beta.key: beta.model([created(task: "Tidy"), .turnStarted(turnId: "t"), .turnStarted(turnId: "u")]),
            loose.key: loose.model([created(task: "Waiting")]),
            other.key: other.model([created(task: "Write docs")]),
        ])
    }

    @Test func projectsListMostRecentlyActiveFirstWithTheUnassignedLast() {
        let lists = threeProjects()
        // The sidebar keeps its alphabetical order.
        #expect(lists.projects.map(\.name) == ["Alpha", "Beta", "Idle", "No project yet"])
        #expect(ProjectGroup.found(lists.projects, query: "").map(\.name) == ["Beta", "Alpha", "Idle", "No project yet"])
        #expect(lists.projects.first { $0.name == "Idle" }?.age == "")
        #expect(lists.projects.first { $0.name == "Beta" }?.paths == ["/src/beta-repo"])
    }

    @Test func theProjectPickerListsTheMostRecentlyUsedProjectFirst() {
        let groups = threeProjects().projects
        let rows: [ProjectPicker.Row] = [
            ("github.com/acme/alpha", "Alpha", []), ("github.com/acme/idle", "Idle", []),
            ("github.com/acme/new", "New", []), ("github.com/acme/beta", "Beta", []),
        ]
        #expect(ProjectPicker.ranked(rows, by: groups).map(\.name) == ["Beta", "Alpha", "Idle", "New"])
    }

    @Test func aSearchFindsProjectsByNameOrPathAndByTheirSessions() {
        let projects = threeProjects().projects
        func found(_ query: String) -> [String] { ProjectGroup.found(projects, query: query).map(\.name) }
        #expect(found("ALPHA") == ["Alpha"])
        #expect(found("  beta-repo ") == ["Beta"])
        #expect(found("acme/idle") == ["Idle"])
        #expect(found("nothing like it").isEmpty)
        // A project found by its name keeps all its sessions.
        #expect(ProjectGroup.found(projects, query: "alpha").first?.live.map(\.title) == ["Write docs", "Fix the login page"])
        // One found through a session keeps just the sessions that match.
        let login = ProjectGroup.found(projects, query: "login")
        #expect(login.map(\.name) == ["Alpha"])
        #expect(login.first?.live.map(\.title) == ["Fix the login page"])
        #expect(login.first?.matches("login") == false)
    }

    @Test func manySessionsBuildInLinearTime() {
        // The lists are rebuilt as sessions stream; finding children over every session for
        // each one took seconds with a few thousand and froze the app on launch. Comparing
        // sizes rather than timing one keeps this independent of the machine's speed: 4x the
        // sessions takes about 4x as long when linear, 16x when quadratic.
        func fleet(_ count: Int) -> ([Machine], [SessionKey: SessionModel]) {
            let ids = (0..<count).map { String(format: "01%05d", $0) }
            var sessions: [SessionKey: SessionModel] = [:]
            for id in ids {
                var script = Script(id)
                sessions[script.key] = script.model([created(task: id, parent: id == ids[0] ? nil : ids[0])])
            }
            return ([machine("host-a", name: "a", sessions: ids)], sessions)
        }
        let small = fleet(500)
        let large = fleet(2000)
        // The CPU time this thread spends, not wall-clock time, so other work on the machine
        // does not count; the fastest of runs taken in turn, after one to warm up.
        func cpuTime(_ build: () -> Lists) -> UInt64 {
            let start = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID)
            _ = build()
            return clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) - start
        }
        _ = Lists(machines: small.0, sessions: small.1)
        var fastest = (small: UInt64.max, large: UInt64.max)
        for _ in 0..<5 {
            fastest.small = min(fastest.small, cpuTime { Lists(machines: small.0, sessions: small.1) })
            fastest.large = min(fastest.large, cpuTime { Lists(machines: large.0, sessions: large.1) })
        }
        #expect(fastest.large < fastest.small * 8)
        let lists = Lists(machines: large.0, sessions: large.1)
        #expect(lists.projects[0].live.first?.children == 1999)
        #expect(lists.projects.flatMap(\.sessions).count == 2000)
    }

    @Test func usageWindowsAreLabelledAsInTheTUI() {
        #expect(Lists.usageLabel("five_hour") == "Session")
        #expect(Lists.usageLabel("seven_day") == "Weekly")
        #expect(Lists.usageLabel("seven_day_opus") == "Weekly · Opus")
        #expect(Lists.usageLabel("monthly_spend") == "Monthly spend")
    }
}

@MainActor
struct FleetListsTests {
    /// Whether `change` makes the fleet publish new lists.
    private func publishes(_ fleet: Fleet, _ change: () -> Void) -> Bool {
        let published = Published()
        withObservationTracking { _ = fleet.lists.all } onChange: { published.value = true }
        change()
        return published.value
    }

    private final class Published: @unchecked Sendable { var value = false }

    @Test func listsArePublishedOnlyWhenTheyChange() throws {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            Issue.record("the profile did not open")
            return
        }
        let machines = [machine("host-a", name: "a", sessions: ["01A"])]
        #expect(publishes(fleet) { fleet.setMachinesForTesting(machines) })
        #expect(!publishes(fleet) { fleet.setMachinesForTesting(machines) })
        #expect(fleet.lists.projects.flatMap(\.sessions).map(\.key.sessionId) == ["01A"])
    }

    /// A session moving on changes the projects' list, not the machines': a view that shows
    /// the machines does not redraw for it.
    @Test func aSessionMovingOnRedrawsOnlyTheListsItIsIn() throws {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            Issue.record("the profile did not open")
            return
        }
        let machines = [machine("host-a", name: "a", sessions: ["01A"])]
        fleet.setMachinesForTesting(machines)
        let (projects, others) = (Published(), Published())
        withObservationTracking { _ = fleet.lists.projects } onChange: { projects.value = true }
        withObservationTracking { _ = fleet.lists.machines; _ = fleet.lists.requests } onChange: { others.value = true }
        var script = Script("01A")
        fleet.applyForTesting(SessionUpdate(events: [script.event(created(task: "Tidy the README"))], streaming: []),
                              to: script.key)
        // The same machines again rebuild the lists at once, the session's change with them.
        fleet.setMachinesForTesting(machines)
        #expect(projects.value)
        #expect(!others.value)
    }

    /// `devbox` runs `01A` and `01B`; the hub replicates both, and `01C` of a host not paired here.
    @Test func aSessionAHubReplicatesIsListedOnceFromItsLiveHost() {
        var devbox = machine("devbox", name: "devbox", sessions: ["01A", "01B"])
        var hub = machine("hub", name: "hub", sessions: ["01A", "01B", "01C"], hosts: [
            FleetHost(hostId: "devbox", hostName: "devbox", online: true, lastSeen: ""),
            FleetHost(hostId: "laptop", hostName: "laptop", online: true, lastSeen: ""),
        ])
        for (index, host) in ["devbox", "devbox", "laptop"].enumerated() { hub.sessions[index].hostId = host }
        func listed() -> [String] {
            Lists(machines: [devbox, hub], sessions: [:]).projects.flatMap(\.sessions).map { "\($0.key.hostId)/\($0.key.sessionId)" }.sorted()
        }

        // The live copies, and the hub's copy of what only the hub reaches.
        #expect(Lists.shadowed([devbox, hub]) == [SessionKey(hostId: "hub", sessionId: "01A"),
                                                     SessionKey(hostId: "hub", sessionId: "01B")])
        #expect(listed() == ["devbox/01A", "devbox/01B", "hub/01C"])

        // devbox drops: the hub's read-only copies stand in for its sessions.
        devbox.connection = .disconnected(error: "gone")
        #expect(listed() == ["hub/01A", "hub/01B", "hub/01C"])
    }
}
