import Foundation
import Herder
@testable import HerderKit
import Testing

struct ModelCatalogTests {
    @Test func groupsFollowTheKnownProvidersWithUsedModelsAfterTheCatalogs() {
        let groups = ModelCatalog.groups(
            providers: ["zed", "codex", "claude", "codex"],
            current: .init(provider: "claude", model: "claude-opus-4-1"),
            used: ["claude": ["claude-sonnet-5-6", "claude-3-7"]],
            offersDefault: false)
        #expect(groups.map(\.provider) == ["claude", "codex", "zed"])
        #expect(groups[0].models.map(\.id) == [
            "opus", "claude-opus-5-6", "claude-sonnet-5-6", "claude-fable-5-2", "claude-haiku-5-5",
            "claude-3-7", "claude-opus-4-1",
        ])
        #expect(groups[1].models.map(\.id) == ["gpt-6.1-sol", "gpt-6-luna"])
        // No catalog for the provider: its default is the one choice.
        #expect(groups[2].models.map(\.id) == [""])
        #expect(groups[2].models[0].name == "Zed default")
    }

    @Test func aMachinesServedModelsReplaceTheBundledOnes() {
        let served = [ProviderModel(id: "claude-opus-9", name: "Claude Opus 9", detail: "Most capable")]
        let groups = ModelCatalog.groups(
            providers: ["claude", "codex"], current: nil, used: [:], offersDefault: false,
            served: ["claude": served, "codex": []])
        #expect(groups[0].models == [ModelCatalog.Model(id: "claude-opus-9", name: "Claude Opus 9", detail: "Most capable")])
        // A provider served nothing keeps the bundled catalog.
        #expect(groups[1].models.map(\.id) == ["gpt-6.1-sol", "gpt-6-luna"])
    }

    @Test func draftsOfferEachProvidersDefault() {
        let groups = ModelCatalog.groups(
            providers: ["claude", "gemini"], current: .init(provider: "claude", model: "claude-opus-5-5"),
            used: [:], offersDefault: true)
        #expect(groups.map { $0.models.last?.id } == ["", ""])
        #expect(groups[1].models.count == 1)
    }

    @Test func theFilterMatchesEveryWordAcrossNameIdAndProvider() {
        let groups = ModelCatalog.groups(
            providers: ["claude", "codex"], current: nil, used: [:], offersDefault: true)
        #expect(ModelCatalog.filter(groups, "").map(\.provider) == ["claude", "codex"])
        let opus = ModelCatalog.filter(groups, "claude OPUS")
        #expect(opus.map(\.provider) == ["claude"])
        #expect(opus[0].models.map(\.id) == ["opus", "claude-opus-5-6"])
        #expect(ModelCatalog.filter(groups, "codex").first?.models.count == 3)
        #expect(ModelCatalog.filter(groups, "gpt-6.1").flatMap(\.models).map(\.id) == ["gpt-6.1-sol"])
        #expect(ModelCatalog.filter(groups, "nothing like it").isEmpty)
    }

    @Test func namesFallBackToTheId() {
        #expect(ModelCatalog.name("gpt-6-luna", provider: "codex") == "GPT-6 Luna")
        #expect(ModelCatalog.name("custom-1", provider: "codex") == "custom-1")
        // A Claude model the catalog has dropped still reads as a name, not its id.
        #expect(ModelCatalog.name("claude-opus-4-5", provider: "claude") == "Claude Opus 4.5")
        #expect(ModelCatalog.name("claude-sonnet-4-5-20250929", provider: "claude") == "Claude Sonnet 4.5")
        #expect(ModelCatalog.name("claude-opus-4", provider: "claude") == "Claude Opus 4")
        #expect(ModelCatalog.name("claude-sonnet-4-5-20250929-preview", provider: "claude")
            == "claude-sonnet-4-5-20250929-preview")
        #expect(ModelCatalog.name("", provider: "opencode") == "OpenCode default")
        // Beside the provider's logo the composer leaves the provider's name out.
        #expect(ModelCatalog.shortName("claude-opus-5-6", provider: "claude") == "Opus 5.6")
        #expect(ModelCatalog.shortName("opus", provider: "claude") == "Opus (latest)")
        #expect(ModelCatalog.shortName("", provider: "claude") == "Default")
        #expect(ModelCatalog.shortName("gpt-6-luna", provider: "codex") == "GPT-6 Luna")
        #expect(ModelCatalog.shortName("custom-1", provider: "codex") == "custom-1")
    }

    @Test func cursorOffersNamedModelsNotOnlyTheDefault() {
        let models = ModelCatalog.models("cursor")
        #expect(models.count > 1)
        #expect(models.map(\.id).contains("composer-2.5"))
        #expect(ModelCatalog.defaultModel("cursor") == "auto")
        let opencode = ModelCatalog.models("opencode")
        #expect(opencode.count > 1)
    }

    @Test func providerLogosParseAndUnknownOnesHaveNone() {
        for provider in ["claude", "codex", "gemini", "cursor", "opencode"] {
            let logo = ProviderLogo(provider)
            #expect(logo != nil)
            let bounds = logo?.path(in: CGRect(x: 0, y: 0, width: 24, height: 24)).boundingRect ?? .null
            #expect(bounds.width > 12 && bounds.maxX <= 24.5 && bounds.maxY <= 24.5, "\(provider): \(bounds)")
        }
        #expect(ProviderLogo("grok") == nil)
        #expect(ProviderLogo.parse("M1 2L3 4C1 2 3 4 5 6Z").map(\.0) == ["M", "L", "C", "Z"])
    }
}

struct SettingsMenuTests {
    @Test func accountsCarryTheirProviderAndBusiestWindow() {
        let accounts = [
            Account(accountId: "main", provider: "claude", label: "Main", configDir: nil, email: nil, usage: [
                UsageWindow(window: "five_hour", usedPercent: 12.4, resetsAt: nil),
                UsageWindow(window: "seven_day", usedPercent: 61.6, resetsAt: nil),
            ]),
            Account(accountId: "gpt", provider: "codex", label: "GPT", configDir: nil, email: nil, usage: []),
            Account(accountId: "work", provider: "claude", label: "Work", configDir: nil, email: nil, usage: []),
        ]
        let options = SettingsOption.accounts(accounts, current: "work")
        // Grouped by provider, in the order each first comes.
        #expect(options.map(\.id) == ["main", "work", "gpt"])
        #expect(options.map(\.provider) == ["claude", "claude", "codex"])
        #expect(options[0].detail == "Weekly 38% left")
        #expect(options[0].usage == 61.6)
        #expect(options.map(\.current) == [false, true, false])
        // No usage reported: no detail and no meter.
        #expect(options[1].detail == nil && options[1].usage == nil)
    }

    @Test func accountsOfOneLoginAreOneOption() {
        let account = { (id: AccountId, provider: Provider, email: String?) in
            Account(accountId: id, provider: provider, label: id.capitalized, configDir: nil, email: email, usage: [])
        }
        let accounts = [
            account("main", "claude", "dev@example.com"),
            account("security", "claude", "dev@example.com"),
            account("gpt", "codex", "dev@example.com"),
            account("other", "claude", nil),
            account("again", "claude", nil),
        ]
        // The first of a login stands for it, or the current one; accounts without an email
        // are each their own.
        let first = SettingsOption.accounts(accounts, current: nil)
        #expect(first.map(\.id) == ["main", "other", "again", "gpt"])
        // Named by the email, else the label.
        #expect(first.map(\.title) == ["dev@example.com", "Other", "Again", "dev@example.com"])
        let current = SettingsOption.accounts(accounts, current: "security")
        #expect(current.map(\.id) == ["security", "other", "again", "gpt"])
        #expect(current.map(\.current) == [true, false, false, false])
    }

    @Test func hubComesFirstWithTheHubsLoginsUnderASpecificAccount() {
        let login = { (id: AccountId, email: String, used: Double) in
            Account(accountId: id, provider: "claude", label: email, configDir: nil, email: email,
                    usage: [UsageWindow(window: "five_hour", usedPercent: used, resetsAt: nil)],
                    endpoint: "http://127.0.0.1:1/\(id)", hubLogin: "\(id).json")
        }
        let accounts = [
            Account(accountId: "main", provider: "claude", label: "Main", configDir: nil, email: "me@example.com", usage: []),
            login("vault-claude-ada", "ada@example.com", 20),
            login("vault-claude-bo", "bo@example.com", 90),
            Account(accountId: "hub-claude", provider: "claude", label: "Hub", configDir: nil, email: nil, usage: [],
                    endpoint: "http://127.0.0.1:1/_", hubProxy: true),
        ]
        let options = SettingsOption.accounts(accounts, current: "hub-claude")
        #expect(options.map(\.title) == ["Hub", "Use a specific account", "me@example.com"])
        #expect(options[0].subtitle == "2 accounts · picks one with room")
        #expect(options[0].current && options[0].children.isEmpty)
        // The hub's logins, with their usage, to pin one.
        #expect(options[1].children.map(\.id) == ["vault-claude-ada", "vault-claude-bo"])
        #expect(options[1].children.map(\.usage) == [20, 90])
        // Pinned to a login: the disclosure names it, and its row is checked.
        let pinned = SettingsOption.accounts(accounts, current: "vault-claude-bo")
        #expect(pinned[1].subtitle == "bo@example.com")
        #expect(pinned[1].children.map(\.current) == [false, true])
        // Picking a login picks it.
        var chosen: [String] = []
        let section = SettingsSection.accounts(accounts, current: "hub-claude") { chosen.append($0) }
        section.perform(.child(.account, options[1].id, "vault-claude-ada"))
        section.perform(.option(.account, options[1].id))
        #expect(chosen == ["vault-claude-ada"])
    }

    @Test func machinesPutTheCurrentFirstAndSayWhyOthersCannotBePicked() {
        let machines = [machine("a", name: "Studio", sessions: []), machine("b", name: "Laptop", sessions: []),
                        machine("c", name: "Server", sessions: [])]
        let options = SettingsOption.machines(machines, current: "b") { $0.hostId == "c" ? "Offline" : nil }
        #expect(options.map(\.title) == ["Laptop", "Studio", "Server"])
        #expect(options.map(\.current) == [true, false, false])
        #expect(options.map(\.unavailable) == [nil, nil, "Offline"])
        #expect(options[2].detail == "Offline")
        // The current machine is never unavailable, whatever the rule says of it.
        #expect(SettingsOption.machines(machines, current: "c") { _ in "Offline" }.first?.unavailable == nil)
    }

    @Test func pickingTheCurrentOptionChangesNothing() {
        var chosen: [String] = []
        var ran = 0
        let section = SettingsSection(
            kind: .machine,
            options: [SettingsOption(id: "a", title: "A", current: true), SettingsOption(id: "b", title: "B")],
            action: .init(title: "Fork session", symbol: "arrow.triangle.branch") { ran += 1 }
        ) { chosen.append($0) }
        section.perform(.option(.machine, "a"))
        section.perform(.option(.machine, "b"))
        section.perform(.action(.machine))
        #expect(chosen == ["b"])
        #expect(ran == 1)
        #expect(ModelMenu.Entry.option(.account, "x").section == .account)
        #expect(ModelMenu.Entry.other.section == nil)
    }
}

@MainActor
struct ProjectIconTests {
    @Test func theTintIsStableAndSpreadsAcrossThePalette() {
        // FNV-1a, not Swift's per-launch hash: these hold on every run and device.
        #expect(ProjectIcon.tintIndex("github.com/acme/demo") == ProjectIcon.tintIndex("github.com/acme/demo"))
        let offsetBasis: UInt64 = 0xcbf2_9ce4_8422_2325
        #expect(ProjectIcon.tintIndex("") == Int(offsetBasis % UInt64(ProjectIcon.tints.count)))
        let indices = Set((0..<50).map { ProjectIcon.tintIndex("github.com/acme/project-\($0)") })
        #expect(indices.count == ProjectIcon.tints.count)
    }

    @Test func theInitialComesFromTheLastPathComponent() {
        #expect(ProjectIcon.initial("github.com/acme/demo") == "D")
        #expect(ProjectIcon.initial("host:/src/.herder") == "H")
        #expect(ProjectIcon.initial("2048") == "2")
        #expect(ProjectIcon.initial("---") == "#")
    }
}

@MainActor
struct DraftModelTests {
    private func makeFleet(_ hosts: [Machine]) -> Fleet? {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else { return nil }
        fleet.setMachinesForTesting(hosts)
        return fleet
    }

    @Test func pickingAnotherProvidersModelStartsTheSessionOnItsAccount() throws {
        var host = machine("h", name: "h", sessions: [],
                           projects: [Project(projectId: "p", name: "p", paths: [], defaultPermissionMode: nil,
                                              defaultAccount: "main", setupCommand: nil)])
        host.accounts = [
            Account(accountId: "main", provider: "claude", label: "main", configDir: nil, email: nil, usage: []),
            Account(accountId: "gpt", provider: "codex", label: "gpt", configDir: nil, email: nil, usage: []),
        ]
        let fleet = try #require(makeFleet([host]))
        #expect(fleet.draftChoice(on: "h", projectId: "p") == .init(provider: "claude", model: "claude-opus-5-6"))
        #expect(Set(fleet.providers(on: "h")) == ["claude", "codex"])
        let groups = fleet.modelGroups(on: "h", providers: fleet.providers(on: "h"),
                                       current: fleet.draftChoice(on: "h", projectId: "p"), offersDefault: true)
        #expect(groups.map(\.provider) == ["claude", "codex"])
        // The menu picks a Codex model: the session goes to the Codex account, not the project's.
        let picked = ModelCatalog.Choice(provider: "codex", model: groups[1].models[0].id)
        #expect(fleet.defaultAccount(on: "h", projectId: "p", provider: picked.provider)?.accountId == "gpt")
    }

    @Test func aProjectOpensOnTheMachineItWasLastStartedOnNotAnotherProjects() throws {
        let one = "draft-machine-\(UUID())", two = "draft-machine-\(UUID())"
        defer { [one, two].forEach { UserDefaults.standard.removeObject(forKey: "machine." + $0) } }
        let projects = [one, two].map {
            Project(projectId: $0, name: $0, paths: [], defaultPermissionMode: nil, defaultAccount: nil, setupCommand: nil)
        }
        let fleet = try #require(makeFleet([machine("a", name: "a", sessions: [], projects: projects),
                                            machine("b", name: "b", sessions: [], projects: projects)]))
        #expect(Draft.inProject(one, fleet: fleet)?.hostId == "a")
        MachinePreference.remember("b", for: one)
        #expect(Draft.inProject(one, fleet: fleet)?.hostId == "b")
        #expect(Draft.inProject(two, fleet: fleet)?.hostId == "a")
        // A remembered machine that no longer has the project gives way to one that does.
        MachinePreference.remember("gone", for: two)
        #expect(Draft.inProject(two, fleet: fleet)?.hostId == "a")
    }

    @Test func movingToAMachineWithoutTheProviderFallsBackToItsDefault() throws {
        var both = machine("a", name: "a", sessions: [])
        both.accounts = [
            Account(accountId: "main", provider: "claude", label: "main", configDir: nil, email: nil, usage: []),
            Account(accountId: "gpt", provider: "codex", label: "gpt", configDir: nil, email: nil, usage: []),
        ]
        var claudeOnly = machine("b", name: "b", sessions: [])
        claudeOnly.accounts = [Account(accountId: "other", provider: "claude", label: "other", configDir: nil, email: nil, usage: [])]
        let fleet = try #require(makeFleet([both, claudeOnly]))
        let codex = ModelCatalog.Choice(provider: "codex", model: "gpt-6-luna")
        #expect(fleet.draftChoice(codex, movedTo: "a", projectId: nil) == codex)
        #expect(fleet.draftChoice(codex, movedTo: "b", projectId: nil) == .init(provider: "claude", model: "claude-opus-5-6"))
        let sonnet = ModelCatalog.Choice(provider: "claude", model: "claude-sonnet-5-5")
        #expect(fleet.draftChoice(sonnet, movedTo: "b", projectId: nil) == sonnet)
    }

    @Test func aMachineWhoseHubLoginsComeLaterStartsOnThem() throws {
        // Just set up, the machine has no accounts until it fetches its hub's logins.
        let fleet = try #require(makeFleet([machine("air", name: "MacBookAir", sessions: [])]))
        let empty = fleet.draftChoice(on: "air", projectId: nil)
        #expect(empty.provider.isEmpty)
        #expect(Fleet.noAccount(on: "MacBookAir", provider: empty.provider) == "MacBookAir has no accounts yet.")
        var air = machine("air", name: "MacBookAir", sessions: [])
        air.accounts = [hubLoginAccount("work", name: "claude-ada@example.com.json", label: "Work", email: "ada@example.com")]
        fleet.setMachinesForTesting([air])
        // What the draft does as the machine's providers change.
        let choice = fleet.draftChoice(empty, movedTo: "air", projectId: nil)
        #expect(choice == .init(provider: "claude", model: "claude-opus-5-6"))
        #expect(fleet.defaultAccount(on: "air", projectId: nil, provider: choice.provider)?.accountId == "vault-work")
        #expect(Fleet.noAccount(on: "MacBookAir", provider: "codex") == "MacBookAir has no Codex account.")
    }
}
