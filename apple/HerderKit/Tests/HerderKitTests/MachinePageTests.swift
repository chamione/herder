import Foundation
import Herder
@testable import HerderKit
import Testing

struct MachineAttentionTests {
    private func account(_ id: String, needsLogin: String? = nil) -> Account {
        Account(accountId: id, provider: "claude", label: id.capitalized, configDir: nil, email: nil, usage: [],
                needsLogin: needsLogin)
    }

    private func status(_ provider: Provider, _ version: String, latest: String? = nil) -> ProviderStatus {
        ProviderStatus(provider: provider, installed: true, version: version, latestVersion: latest, binary: nil,
                       canInstall: true, canUpdate: true)
    }

    @Test func listsSignedOutAccountsWithTheSessionsTheyHoldUp() throws {
        var devbox = machine("a", name: "devbox", sessions: ["01A", "01B", "01C"],
                             accounts: [account("work"), account("ops", needsLogin: "2026-10-26T10:00:00Z")])
        devbox.sessions[0].accountId = "ops"
        devbox.sessions[0].status = .needsLogin
        devbox.sessions[1].accountId = "ops"
        devbox.sessions[1].status = .needsLogin
        devbox.sessions[2].accountId = "work"
        let attention = MachineAttention(machine: devbox, versions: ProviderVersions(machines: [devbox]))
        #expect(attention.signedOut.map(\.id) == ["ops"])
        #expect(attention.signedOut[0].waiting == 2)
        let now = try #require(Timestamp.date("2026-10-26T10:14:00Z"))
        #expect(MachineAttention.detail(attention.signedOut[0], now: now) == "2 sessions waiting · since 14m ago")
        #expect(!attention.isEmpty)
    }

    @Test func listsTheUpdatesHerderCanRunOnThisMachineOnly() {
        let devbox = machine("a", name: "devbox", sessions: [], providers: [
            status("claude", "2.1.9 (Claude Code)", latest: "2.1.20"),
            status("codex", "codex-cli 0.44.0"),
        ])
        let studio = machine("b", name: "studio", sessions: [], providers: [
            status("claude", "2.1.20 (Claude Code)"),
            status("codex", "codex-cli 0.46.0"),
        ])
        let versions = ProviderVersions(machines: [devbox, studio])
        let attention = MachineAttention(machine: devbox, versions: versions)
        #expect(attention.updates.map(\.provider) == ["claude", "codex"])
        #expect(attention.updatesTitle == "2 CLI updates")
        #expect(attention.updatesDetail == "Claude 2.1.9 → 2.1.20 · Codex 0.44.0 → 0.46.0")
        #expect(attention.updateTitle == "Update both")
        #expect(MachineAttention(machine: studio, versions: versions).isEmpty)
    }

    @Test func listsWhatTheMachineLacksToGetProjects() {
        var air = machine("a", name: "MacBookAir", sessions: [])
        #expect(MachineAttention(machine: air, versions: ProviderVersions(machines: [air])).isEmpty)
        air.needs = [.developerTools]
        let attention = MachineAttention(machine: air, versions: ProviderVersions(machines: [air]))
        #expect(attention.needs == [.developerTools])
        #expect(!attention.isEmpty)
        #expect(HostNeed.developerTools.title(on: air.name) == "MacBookAir needs Apple’s developer tools to get projects")
        #expect(HostNeed.developerTools.fix(on: air.name, asked: true)
            == "Finish the installer on MacBookAir, then try again.")
    }

    @Test func aRefusedCloneSaysWhatTheMachineLacks() {
        var air = machine("a", name: "MacBookAir", sessions: [])
        let refused = { (code: ErrorCode) in HerderError.Rejected(info: ErrorInfo(code: code, message: "xcode-select: note: …")) }
        #expect(HostNeed.of(refused(.needsDeveloperTools), on: air) == .developerTools)
        #expect(HostNeed.of(refused(.needsGithub), on: air) == .github)
        #expect(HostNeed.of(refused(.badRequest), on: air) == nil)
        air.needs = [.git]
        #expect(HostNeed.of(refused(.needsDeveloperTools), on: air) == .git)
        #expect(HostNeed.github.title(on: air.name, project: true) == "MacBookAir can’t reach GitHub with SSH")
    }

    @Test func listsTheAccountsTheHubProvidesAsOneCard() {
        let mine = Account(accountId: "claude-main", provider: "claude", label: "Main", configDir: nil,
                           email: "ada@example.com", usage: [], providedByHub: "vault-ada")
        let proxy = Account(accountId: "vault", provider: "claude", label: "Vault", configDir: "~/.herder/accounts/vault",
                            email: nil, usage: [], endpoint: "http://172.20.40.200:8317", providedByHub: "hub-claude")
        let codex = Account(accountId: "codex-main", provider: "codex", label: "ChatGPT", configDir: nil, email: nil, usage: [])
        let devbox = machine("a", name: "trash-can-01", sessions: [], accounts: [mine, codex, proxy])
        let attention = MachineAttention(machine: devbox, versions: ProviderVersions(machines: [devbox]))
        #expect(attention.providedByHub.map(\.accountId) == ["claude-main", "vault"])
        #expect(MachineAttention.providedTitle(2, machine: "trash-can-01")
                    == "trash-can-01 has 2 accounts your hub already provides")
        #expect(MachineAttention.providedTitle(1, machine: "trash-can-01")
                    == "trash-can-01 has 1 account your hub already provides")
        // The word Vault is never shown: the hub's proxy is the Hub proxy.
        #expect(attention.providedNames == "ada@example.com, Hub proxy")
        // The confirmation says the proxy is replaced by Hub.
        #expect(attention.replacedByHub == ["Hub proxy is replaced by Hub, the same proxy with nothing to set up."])
        #expect(!attention.isEmpty)
    }

    @Test func aMemberHasNoUpdatesToRun() {
        let devbox = machine("a", name: "devbox", sessions: [],
                             providers: [status("claude", "2.1.9 (Claude Code)", latest: "2.1.20")], role: .member)
        #expect(MachineAttention(machine: devbox, versions: ProviderVersions(machines: [devbox])).isEmpty)
    }
}

struct CapacityTests {
    @Test func fitsACoreAndTwoGigabytesPerTurn() {
        // 8 cores keep 2 for the rest; 16 GB would fit 8.
        #expect(TurnLoad.fit(cores: 8, memoryBytes: 16 << 30) == 6)
        // 32 cores would fit 24; 36 GB fits 18.
        #expect(TurnLoad.fit(cores: 32, memoryBytes: 36 << 30) == 18)
        #expect(TurnLoad.fit(cores: 1, memoryBytes: 1 << 30) == 1)
    }

    @Test func hintsAtTheMachineAndWhatFits() {
        let resources = HostResources(cpuCores: 8, cpuPercent: 0, load1m: 0, memoryTotalBytes: 16 << 30,
                                      memoryAvailableBytes: 8 << 30, pressure: nil, runningTurns: 2, maxTurns: 4,
                                      waitingTurns: 0, constraint: nil)
        #expect(TurnLoad.fitHint(resources) == "16 GB, 8 cores · about 6 fit")
    }
}

struct BackupFreshnessTests {
    private func replication(last: String?, lagMs: UInt64?) -> HostReplication {
        HostReplication(hostId: "a", sessions: 1, events: 10, lastEventAt: last, lagMs: lagMs)
    }

    @Test func saysHowFarTheHubGot() throws {
        let now = try #require(Timestamp.date("2026-10-26T10:03:00Z"))
        func status(_ online: Bool?, _ sample: HostReplication?, enabled: Bool = true, pending: Int = 0) -> String {
            Fleet.backupStatus(online: online, enabled: enabled, pending: pending, replication: sample, now: now)
        }
        let recent = replication(last: "2026-10-26T10:00:00Z", lagMs: 400)
        #expect(status(true, recent, pending: 2) == "Connected to hub · 2 sessions awaiting backup")
        #expect(status(nil, recent) == "Hub status unavailable")
        #expect(status(true, nil) == "Connected to hub · Backup status unavailable")
        #expect(status(true, recent, enabled: false) == "Connected to hub · Backup off")
        #expect(status(true, replication(last: nil, lagMs: nil)) == "Connected to hub · Nothing backed up yet")
        #expect(status(false, recent) == "Disconnected from hub · Latest backed-up change 3m ago")
        #expect(status(true, replication(last: "2026-10-26T10:00:00Z", lagMs: 600_000))
            == "Connected to hub · Latest backed-up change 3m ago · Last batch delayed")
    }
}

struct MachinePageTitleTests {
    @Test func anAccountNamedForItsProviderSaysTheProviderOnce() {
        #expect(MachinePage.title("cursor", "Cursor") == "Cursor")
        #expect(MachinePage.title("claude", "work") == "Claude · work")
    }
}
