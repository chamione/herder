import Foundation
import Herder
@testable import HerderKit
import Testing

private func status(hub: Bool = true, skills: [LibrarySkill] = []) -> SkillsStatus {
    SkillsStatus(hub: hub, skills: skills, reload: [ProviderReload(provider: "claude", reload: .live)])
}

private func skill(_ name: String, enabled: Bool = true, providers: [Provider] = ["claude"]) -> LibrarySkill {
    LibrarySkill(name: name, description: "Does \(name).", enabled: enabled, providers: enabled ? providers : [])
}

struct SkillLibraryTests {
    @Test func skillsMergeAcrossMachinesWithAStatePerMachine() {
        var desk = machine("desk", name: "desk", sessions: [])
        desk.skills = status(skills: [skill("review-pr"), skill("deploy", providers: ["claude", "codex"])])
        var laptop = machine("laptop", name: "laptop", sessions: [])
        laptop.skills = status(skills: [skill("review-pr", enabled: false)])
        let library = SkillLibrary([desk, laptop])

        #expect(library.skills.map(\.name) == ["deploy", "review-pr"])
        let review = library.skills[1]
        #expect(review.machines.map(\.hostId) == ["desk", "laptop"])
        #expect(review.machines.map(\.enabled) == [true, false])
        #expect(review.machines.allSatisfy { $0.changeable })
        // A disabled skill reaches no CLI on its machine; the providers are every machine's.
        #expect(review.providers == ["claude"])
        #expect(library.skills[0].providers == ["claude", "codex"])
        #expect(library.writer == "desk")
    }

    @Test func aMachineThatHasNotReportedIsNotWrittenTo() {
        var desk = machine("desk", name: "desk", sessions: [])
        desk.skills = status(hub: false)
        let silent = machine("silent", name: "silent", sessions: [])
        let library = SkillLibrary([desk, silent])
        #expect(library.checkouts.map(\.reported) == [true, false])
        #expect(library.checkouts.last?.readOnlyReason == "silent hasn't reported its skills yet")
        #expect(library.writers == ["desk"])
    }

    @Test func aMemberSeesTheSkillsButChangesNothing() {
        var shared = machine("shared", name: "shared", sessions: [])
        shared.role = .member
        shared.skills = status(skills: [skill("review-pr")])
        let library = SkillLibrary([shared])
        #expect(library.skills.map(\.name) == ["review-pr"])
        #expect(library.writer == nil)
        #expect(library.writers.isEmpty)
        #expect(library.skills[0].machines.map(\.changeable) == [false])
        // The table shows why, not a dimmed switch.
        #expect(library.checkouts.map(\.readOnlyReason) == ["Only shared's owners can turn its skills on or off"])
    }

    @Test func theHubsLibraryIsWrittenThroughOneMachineAndReachesThemAll() {
        var desk = machine("desk", name: "desk", sessions: [])
        desk.skills = status(skills: [skill("notes")])
        var laptop = machine("laptop", name: "laptop", sessions: [])
        laptop.skills = status(skills: [skill("notes")])
        var studio = machine("studio", name: "studio", sessions: [], connection: .disconnected(error: ""))
        studio.skills = status(skills: [skill("notes")])
        let library = SkillLibrary([desk, laptop, studio])
        #expect(library.hub)
        #expect(library.status == "1 in library · synced through your hub")
        #expect(library.writers == ["desk"])
        // The hub applies it on every machine linked to it, the offline one too.
        #expect(library.scope(of: "notes") == .allMachines)
    }

    @Test func withoutAHubEachMachineIsWrittenTo() {
        var desk = machine("desk", name: "desk", sessions: [])
        desk.skills = status(hub: false, skills: [skill("notes")])
        var laptop = machine("laptop", name: "laptop", sessions: [])
        laptop.skills = status(hub: false)
        let library = SkillLibrary([desk, laptop])
        #expect(!library.hub)
        #expect(library.status == "1 in library · not synced")
        #expect(library.writers == ["desk", "laptop"])

        // A machine with its own library beside the hub's is written to as well.
        desk.skills = status(skills: [skill("notes")])
        var studio = machine("studio", name: "studio", sessions: [])
        studio.skills = status(skills: [skill("notes")])
        #expect(SkillLibrary([desk, laptop, studio]).writers == ["desk", "laptop"])
    }

    @Test func eachAccountsOwnSkillsAreListedWithItsMachine() {
        var desk = machine("desk", name: "desk", sessions: [])
        let pdf = SessionSkill(name: "pdf", description: "Read PDFs.", source: .account, path: "skills/pdf")
        var skills = status(skills: [skill("notes"), skill("off", enabled: false)])
        skills.accounts = [AccountSkills(accountId: "work", skills: [pdf])]
        desk.skills = skills
        let lists = AccountSkillList.all([desk])
        #expect(lists.map(\.skills) == [[pdf]])
        #expect(lists.map(\.accountId) == ["work"])
    }

    @Test func aHubKeepsNoLibrary() {
        let hub = machine("hub", name: "hub", sessions: [],
                            hosts: [FleetHost(hostId: "desk", hostName: "desk", online: true, lastSeen: "")])
        #expect(SkillLibrary([hub]).checkouts.isEmpty)
    }

    @Test func projectSkillsAreEachProjectsOnce() {
        var desk = machine("desk", name: "desk", sessions: ["a", "b", "c"],
                           projects: [Project(projectId: "web", name: "Web", paths: [], defaultPermissionMode: nil,
                                              defaultAccount: nil, setupCommand: nil)])
        desk.sessions[0].projectId = "web"
        desk.sessions[1].projectId = "web"
        let deploy = SessionSkill(name: "deploy", description: "Deploy.", source: .project,
                                  path: ".claude/skills/deploy")
        let library = SessionSkill(name: "review-pr", description: "Review.", source: .library, path: nil)
        desk.sessionSkills = ["a": [library, deploy], "b": [deploy], "c": [library]]
        #expect(ProjectSkills.all([desk]) == [ProjectSkills(projectId: "web", name: "Web", skills: [deploy])])
    }
}

struct SkillFolderTests {
    @Test func aFolderIsReadWithItsFilesButNotTheHiddenOnes() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("My Skill_\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: folder) }
        try FileManager.default.createDirectory(at: folder.appendingPathComponent("scripts"), withIntermediateDirectories: true)
        try Data("---\nname: x\n---\n".utf8).write(to: folder.appendingPathComponent("SKILL.md"))
        let script = folder.appendingPathComponent("scripts/run.sh")
        try Data("echo hi\n".utf8).write(to: script)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)
        try Data().write(to: folder.appendingPathComponent(".DS_Store"))

        let files = try SkillFolder.files(at: folder)
        #expect(files.map(\.path) == ["SKILL.md", "scripts/run.sh"])
        #expect(files.map(\.executable) == [false, true])
        #expect(files[1].data == Data("echo hi\n".utf8))
    }

    @Test func aFolderWithoutASkillMdIsRefused() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: folder) }
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        #expect(throws: SkillFolder.Unreadable.self) { try SkillFolder.files(at: folder) }
    }

    @Test func aFolderNamesAValidSkill() {
        #expect(SkillFolder.name(of: "My Skill_v2") == "my-skill-v2")
        #expect(SkillFolder.name(of: "--Review  PR!") == "review-pr")
        #expect(SkillDocument.isValidName(SkillFolder.name(of: "Déjà vu")))
    }
}

struct SkillDocumentTests {
    @Test func namesFollowTheAgentSkillsFormat() {
        #expect(SkillDocument.isValidName("review-pr"))
        #expect(SkillDocument.isValidName("v2"))
        for bad in ["", "Review", "-pr", "pr-", "re--view", "re view", "rév", String(repeating: "a", count: 65)] {
            #expect(!SkillDocument.isValidName(bad), "\(bad)")
        }
    }

    @Test func theSkillMdHasFrontMatterThenTheBody() {
        let document = SkillDocument(name: "review-pr", description: "Review a PR.\nCarefully.",
                                     body: "\n1. Read the diff.\n")
        #expect(document.markdown == "---\nname: review-pr\ndescription: Review a PR. Carefully.\n---\n\n1. Read the diff.\n")
        #expect(document.files == [SkillFile(path: "SKILL.md", data: Data(document.markdown.utf8), executable: false)])
    }

    @Test func aDescriptionYamlWouldMisreadIsQuoted() {
        #expect(SkillDocument.yamlScalar("Use it: always") == "\"Use it: always\"")
        #expect(SkillDocument.yamlScalar("- a list") == "\"- a list\"")
        #expect(SkillDocument.yamlScalar("Say \"hi\": twice") == "'Say \"hi\": twice'")
        #expect(SkillDocument.yamlScalar("Plain words") == "Plain words")
    }
}

/// The Skills screen against fake daemons, each with its own demo library
/// (`crates/herder-ffi/tests/support`) and no hub, so the app writes to each.
@MainActor
struct SkillsFleetTests {
    private static let demo = ["release-notes", "review-pr"]

    /// Opens a profile, follows it, and pairs it with `daemons`.
    private func follow(pairing daemons: [FakeDaemon], member: Bool = false) async throws -> (Fleet, Task<Void, Never>) {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CocoaError(.fileWriteUnknown)
        }
        let following = Task { await fleet.follow() }
        for daemon in daemons {
            let machine = try await fleet.signIn(to: daemon, member: member)
            try await fleet.client.synced(hostId: machine.hostId)
        }
        return (fleet, following)
    }

    /// Whether every machine has reported its library, each with exactly `skills`.
    private func inSync(_ fleet: Fleet, skills: [String]) -> Bool {
        let library = SkillLibrary(fleet.machines)
        return library.checkouts.allSatisfy(\.reported) && library.skills.map(\.name) == skills
            && library.skills.allSatisfy { $0.machines.count == library.checkouts.count }
    }

    @Test(.enabled(if: FakeDaemon.path != nil, "needs HERDER_FAKE_DAEMON"))
    func addEditDeleteAndImportReachEveryMachine() async throws {
        let a = try FakeDaemon(name: "skills-a")
        let b = try FakeDaemon(name: "skills-b")
        let (fleet, following) = try await follow(pairing: [a, b])
        defer { following.cancel() }
        #expect(await eventually { inSync(fleet, skills: Self.demo) })
        let library = SkillLibrary(fleet.machines)
        #expect(library.checkouts.count == 2)
        #expect(!library.hub)
        #expect(library.writers.count == 2)

        // Add: written to each machine.
        var document = SkillDocument(name: "triage", description: "Sort new issues by area.", body: "Label each issue.")
        try await fleet.putSkill(document.name, files: document.files)
        #expect(await eventually { inSync(fleet, skills: ["release-notes", "review-pr", "triage"]) })

        // Edit: the new description reaches both.
        document.description = "Sort new issues by area and urgency."
        try await fleet.putSkill(document.name, files: document.files)
        #expect(await eventually {
            let skill = SkillLibrary(fleet.machines).skills.first { $0.name == "triage" }
            return inSync(fleet, skills: ["release-notes", "review-pr", "triage"])
                && skill?.description == "Sort new issues by area and urgency."
        })

        // Delete.
        try await fleet.deleteSkill("triage")
        #expect(await eventually { inSync(fleet, skills: Self.demo) })

        // Import from another repository, named after its folder.
        try await fleet.importSkill(gitURL: a.skillSource, path: "changelog")
        #expect(await eventually { inSync(fleet, skills: ["changelog", "release-notes", "review-pr"]) })
        #expect(SkillLibrary(fleet.machines).skills.first?.description == "Keep CHANGELOG.md up to date.")
    }

    @Test(.enabled(if: FakeDaemon.path != nil, "needs HERDER_FAKE_DAEMON"))
    func aSkillIsEnabledPerMachine() async throws {
        let a = try FakeDaemon(name: "skills-on")
        let b = try FakeDaemon(name: "skills-off")
        let (fleet, following) = try await follow(pairing: [a, b])
        defer { following.cancel() }
        #expect(await eventually { inSync(fleet, skills: Self.demo) })

        try await fleet.setSkillEnabled("review-pr", false, on: "skills-off")
        #expect(await eventually {
            let review = SkillLibrary(fleet.machines).skills.first { $0.name == "review-pr" }
            return review?.machines.map(\.enabled) == [true, false]
        })
    }

    @Test(.enabled(if: FakeDaemon.path != nil, "needs HERDER_FAKE_DAEMON"))
    func aMemberSeesTheLibraryButCannotChangeIt() async throws {
        let daemon = try FakeDaemon(name: "skills-shared")
        let (member, following) = try await follow(pairing: [daemon], member: true)
        defer { following.cancel() }
        #expect(await eventually { SkillLibrary(member.machines).skills.map(\.name) == Self.demo })
        let library = SkillLibrary(member.machines)
        #expect(member.machines.first?.role == .member)
        #expect(library.writer == nil)
        #expect(library.skills.allSatisfy { $0.machines.allSatisfy { !$0.changeable } })
    }

    @Test(.enabled(if: FakeDaemon.path != nil, "needs HERDER_FAKE_DAEMON"))
    func aSessionListsTheProjectSkillsOfItsRepository() async throws {
        let daemon = try FakeDaemon(name: "skills-project")
        let (fleet, following) = try await follow(pairing: [daemon])
        defer { following.cancel() }
        _ = try await fleet.createSession(
            on: "skills-project", repo: daemon.repo, projectId: nil, accountId: daemon.account, model: "demo-model",
            mode: .ask, prompt: "Say hello.")
        #expect(await eventually { !ProjectSkills.all(fleet.machines).isEmpty })
        let skills = ProjectSkills.all(fleet.machines).first?.skills ?? []
        #expect(skills == [SessionSkill(name: "deploy", description: "Deploy the app to staging.", source: .project,
                                        path: ".claude/skills/deploy")])
    }
}
