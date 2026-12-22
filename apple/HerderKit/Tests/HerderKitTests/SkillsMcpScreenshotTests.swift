#if os(macOS)
import AppKit
import Foundation
import Herder
@testable import HerderKit
import SwiftUI
import Testing

/// Draws the Skills page, a machine's MCP servers and the MCP sheets, and Integrations, in light
/// and dark, at the Mac window's width and a phone's. Attaches each; with `HERDER_SCREENSHOT_DIR`
/// set, also writes them there as `ds14-<screen>-<width>-<scheme>.png`.
@MainActor @Suite(.serialized) struct SkillsMcpScreenshotTests {
    nonisolated static let schemes: [ColorScheme] = [.light, .dark]

    @Test(arguments: schemes) func drawsSkillsSynced(scheme: ColorScheme) async throws {
        let fleet = try sampleFleet(hub: true)
        for width in [1100, 390] as [CGFloat] {
            try await shoot(shell(fleet, .skills), "skills", width: width, scheme: scheme)
        }
    }

    /// Long skill, machine and server names at a phone's width: nothing may wrap into another
    /// column or push a control off the row.
    @Test(arguments: schemes) func drawsLongNamesOnAPhone(scheme: ColorScheme) async throws {
        let fleet = try sampleFleet(hub: true, long: true)
        try await shoot(shell(fleet, .skills), "skills-long", width: 390, scheme: scheme)
        let lists = try await mcpLists(long: true)
        let studio = try #require(fleet.machines.first)
        let machine = McpMachineServers(fleet: fleet, lists: lists, machine: studio, sheet: .constant(nil))
            .surface()
            .padding(20)
            .frame(maxHeight: .infinity, alignment: .top)
        try await shoot(machine, "mcp-machine-long", width: 390, height: 420, scheme: scheme)
        let table = McpServersSection(fleet: fleet, lists: lists).padding(20).frame(maxHeight: .infinity, alignment: .top)
        try await shoot(table, "mcp-table-long", width: 390, height: 480, scheme: scheme)
        let library = SkillLibrary(fleet.machines)
        let skill = try #require(library.skills.first { $0.name == SkillsFixture.longSkill })
        try await shoot(DestructiveConfirmation(action: SkillsPage(fleet: fleet, sheet: .constant(nil)).deletion(skill, library)),
                        "skill-delete-long", width: 390, height: 640, scheme: scheme)
    }

    @Test(arguments: schemes) func drawsSkillsNotSynced(scheme: ColorScheme) async throws {
        let fleet = try sampleFleet(hub: false)
        try await shoot(shell(fleet, .skills), "skills-unsynced", width: 1100, scheme: scheme)
    }

    @Test(arguments: schemes) func drawsSkillsEmpty(scheme: ColorScheme) async throws {
        let fleet = try sampleFleet(hub: false, skills: false)
        try await shoot(shell(fleet, .skills), "skills-empty", width: 1100, scheme: scheme)
    }

    @Test(arguments: schemes) func drawsTheSkillEditor(scheme: ColorScheme) async throws {
        let fleet = try sampleFleet(hub: true)
        try await shoot(SkillEditorSheet(fleet: fleet, editing: .existing("review-pr", description: SkillsFixture.review)),
                        "skill-editor", width: 560, height: 640, scheme: scheme)
        try await shoot(SkillImportSheet(fleet: fleet), "skill-import", width: 560, height: 480, scheme: scheme)
    }

    @Test(arguments: schemes) func drawsAMachinesMcpServers(scheme: ColorScheme) async throws {
        let fleet = try sampleFleet(hub: false)
        let lists = try await mcpLists()
        let studio = try #require(fleet.machines.first)
        for width in [760, 390] as [CGFloat] {
            let view = McpMachineServers(fleet: fleet, lists: lists, machine: studio, sheet: .constant(nil))
                .surface()
                .padding(20)
                .frame(maxHeight: .infinity, alignment: .top)
            try await shoot(view, "mcp-machine", width: width, height: 360, scheme: scheme)
        }
    }

    @Test(arguments: schemes) func drawsTheMcpTable(scheme: ColorScheme) async throws {
        let fleet = try sampleFleet(hub: false)
        let lists = try await mcpLists()
        for width in [900, 390] as [CGFloat] {
            let view = McpServersSection(fleet: fleet, lists: lists).padding(20).frame(maxHeight: .infinity, alignment: .top)
            try await shoot(view, "mcp-table", width: width, height: 420, scheme: scheme)
        }
    }

    @Test(arguments: schemes) func drawsTheConfirmations(scheme: ColorScheme) async throws {
        let fleet = try sampleFleet(hub: true)
        let library = SkillLibrary(fleet.machines)
        let skill = try #require(library.skills.first { $0.name == "review-pr" })
        let page = SkillsPage(fleet: fleet, sheet: .constant(nil))
        try await shoot(DestructiveConfirmation(action: page.deletion(skill, library)), "skill-delete",
                        width: 520, height: 560, scheme: scheme)
        let lists = try await mcpLists()
        let github = try #require(lists.servers(on: "studio")?.first)
        let owned = fleet.mcpEditable
        try await shoot(DestructiveConfirmation(action: McpChanges(fleet: fleet, lists: lists).removal(github, from: owned)),
                        "mcp-remove", width: 520, height: 560, scheme: scheme)
    }

    /// What can't be undone says what is lost, in the user's words.
    @Test func irreversibleChangesSayWhatIsLost() async throws {
        let fleet = try sampleFleet(hub: false)
        let library = SkillLibrary(fleet.machines)
        let skill = try #require(library.skills.first { $0.name == "review-pr" })
        let deletion = SkillsPage(fleet: fleet, sheet: .constant(nil)).deletion(skill, library)
        #expect(deletion.recovery == nil)
        #expect(deletion.irreversibleMessage == "Its instructions and files are gone. To use it again, you have to write it again.")
        let lists = try await mcpLists()
        let github = try #require(lists.servers(on: "studio")?.first)
        let removal = McpChanges(fleet: fleet, lists: lists).removal(github, from: fleet.mcpEditable)
        #expect(removal.irreversibleMessage.hasSuffix("To use it there again, you have to add it again."))
    }

    @Test(arguments: schemes) func drawsTheMcpSheets(scheme: ColorScheme) async throws {
        let fleet = try sampleFleet(hub: false)
        let lists = try await mcpLists()
        let targets = Set(fleet.mcpEditable.map(\.hostId))
        try await shoot(McpServerSheet(fleet: fleet, lists: lists, editing: nil, targets: targets),
                        "mcp-add", width: 600, height: 760, scheme: scheme)
        let github = try #require(lists.servers(on: "studio")?.first)
        try await shoot(McpServerSheet(fleet: fleet, lists: lists, editing: ("studio", github), targets: ["studio"]),
                        "mcp-edit", width: 600, height: 760, scheme: scheme)
        try await shoot(McpImportSheet(fleet: fleet, lists: lists, targets: targets),
                        "mcp-import", width: 600, height: 700, scheme: scheme)
    }

    @Test(arguments: schemes) func drawsIntegrations(scheme: ColorScheme) async throws {
        let fleet = try sampleFleet(hub: false)
        try await shoot(shell(fleet, .integrations), "integrations", width: 1100, scheme: scheme)
        try await shoot(IntegrationsView(fleet: fleet, sheet: .constant(nil)), "integrations", width: 390, scheme: scheme)
    }

    private func shell(_ fleet: Fleet, _ item: SidebarItem) -> some View {
        DesktopShell(fleet: fleet, sheet: .constant(nil), item: .constant(item), pages: .constant(PageStack()),
                     session: .constant(nil), draft: .constant(nil), people: FleetPeople(fleet: fleet), opened: { _ in },
                     perform: { _ in })
    }

    private func shoot(_ content: some View, _ screen: String, width: CGFloat, height: CGFloat = 720,
                       scheme: ColorScheme) async throws {
        UserDefaults.standard.set(width < 600, forKey: "sidebarCollapsed")
        defer { UserDefaults.standard.removeObject(forKey: "sidebarCollapsed") }
        let host = NSHostingView(rootView: content.background(Theme.canvas).environment(\.colorScheme, scheme))
        host.appearance = NSAppearance(named: scheme == .dark ? .darkAqua : .aqua)
        host.frame = NSRect(x: 0, y: 0, width: width, height: height)
        let window = NSWindow(contentRect: host.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        for _ in 0..<5 {
            host.layoutSubtreeIfNeeded()
            try await Task.sleep(for: .milliseconds(100))
        }
        let rep = try #require(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: rep)
        let png = try #require(rep.representation(using: .png, properties: [:]))
        let name = "ds14-\(screen)-\(Int(width))-\(scheme == .dark ? "dark" : "light").png"
        Attachment.record(png, named: name)
        if let dir = ProcessInfo.processInfo.environment["HERDER_SCREENSHOT_DIR"] {
            try png.write(to: URL(fileURLWithPath: dir).appendingPathComponent(name))
        }
    }

    private func mcpLists(long: Bool = false) async throws -> McpServerLists {
        // laptop has github and linear; studio has every server.
        let all = SkillsFixture.mcp + (long ? [SkillsFixture.longServer] : [])
        let lists = McpServerLists(read: { $0 == "laptop" ? Array(all.prefix(2)) : all },
                                   write: { _, _ in })
        await lists.reload("studio")
        await lists.reload("laptop")
        return lists
    }

    /// An owned `studio` and `laptop` and a teammate's `build-box`, each with library skills, the
    /// hub's when `hub`, and two accounts with their own.
    private func sampleFleet(hub: Bool, skills: Bool = true, long: Bool = false) throws -> Fleet {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CancellationError()
        }
        let accounts = [
            Account(accountId: "work", provider: "claude", label: "Work", configDir: nil, email: nil, usage: []),
            Account(accountId: "codex", provider: "codex", label: "Codex", configDir: nil, email: nil, usage: []),
        ]
        func status(_ names: [(String, Bool)]) -> SkillsStatus {
            var status = SkillsStatus(
                hub: hub,
                skills: skills ? names.map { name, enabled in
                    LibrarySkill(name: name, description: SkillsFixture.descriptions[name] ?? "", enabled: enabled,
                                 providers: enabled ? (name == "deploy" ? ["claude", "codex"] : ["claude"]) : [])
                } : [],
                reload: [ProviderReload(provider: "claude", reload: .live)])
            if skills {
                status.accounts = [AccountSkills(accountId: "work", skills: [
                    SessionSkill(name: "pdf", description: "Read and fill PDF forms.", source: .account, path: "skills/pdf"),
                ])]
            }
            return status
        }
        var studio = machine("studio", name: "studio", sessions: [], accounts: accounts)
        studio.skills = status([("deploy", true), ("review-pr", true), ("write-changelog", true),
                                ("triage-issue", false)] + (long ? [(SkillsFixture.longSkill, true)] : []))
        var laptop = machine("laptop", name: "laptop", sessions: [], accounts: accounts)
        laptop.skills = status([("deploy", true), ("review-pr", false), ("triage-issue", true)])
        var buildBox = machine("build-box", name: long ? "build-box-in-the-basement-rack-two" : "build-box",
                               sessions: [], role: .member)
        buildBox.skills = status([("deploy", true), ("review-pr", true), ("write-changelog", true),
                                  ("triage-issue", true)])
        fleet.setMachinesForTesting([studio, laptop, buildBox])
        return fleet
    }
}

private enum SkillsFixture {
    static let review = "Review a pull request for bugs, missing tests and unclear names before it merges."
    static let descriptions = [
        "deploy": "Ship the current branch to staging, then production once the checks pass.",
        "review-pr": review,
        "write-changelog": "Draft the changelog entry from the merged pull requests since the last tag.",
        "triage-issue": "Label a new issue, find its owner and ask for what is missing.",
        longSkill: "Collect the week's deploy, incident and review numbers into a one-page summary for the leadership sync.",
    ]

    static let longSkill = "summarize-weekly-engineering-metrics-for-leadership"
    static let longServer = McpServerSettings(name: "postgres-analytics-read-only-replica", enabled: true, project: nil,
                                              transport: .http(url: "https://mcp.internal.acme-platform.example.com/postgres/analytics/readonly", headers: [:]))

    static let mcp: [McpServerSettings] = [
        McpServerSettings(name: "github", enabled: true, project: nil, transport: .stdio(
            command: "npx", args: ["-y", "@modelcontextprotocol/server-github"], env: [:], secrets: ["GITHUB_TOKEN"])),
        McpServerSettings(name: "linear", enabled: true, project: nil, transport: .http(
            url: "https://mcp.linear.app/mcp", headers: ["Authorization": "Bearer lin_api_123"])),
        McpServerSettings(name: "sentry", enabled: false, project: nil, transport: .sse(
            url: "https://mcp.sentry.dev/sse", headers: [:])),
    ]
}
#endif
