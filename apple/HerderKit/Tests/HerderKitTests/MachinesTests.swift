import Foundation
import Network
import Herder
@testable import HerderKit
import SwiftUI
import Testing

/// Three machines and the hub two of them back up to, as the Machines screen shows them:
/// `trash-can-01` has two CLIs behind and a signed-out account, `work-mbp` runs on this Mac and
/// has not reached the hub for six hours.
func sampleFleetMachines(now: Date = .now) -> [Machine] {
    func resources(_ cpu: Double) -> HostResources {
        HostResources(cpuCores: 8, cpuPercent: cpu, load1m: 1, memoryTotalBytes: 16 << 30,
                      memoryAvailableBytes: 8 << 30, pressure: nil, runningTurns: 0, maxTurns: 4, waitingTurns: 0,
                      constraint: nil)
    }
    func account(_ id: String, _ provider: String, signedOut: Bool = false) -> Account {
        Account(accountId: id, provider: provider, label: id, configDir: nil, email: nil, usage: [],
                needsLogin: signedOut ? now.addingTimeInterval(-600).ISO8601Format() : nil)
    }
    func cli(_ provider: String, _ version: String, latest: String) -> ProviderStatus {
        ProviderStatus(provider: provider, installed: true, version: version, latestVersion: latest, binary: provider,
                       canInstall: true, canUpdate: true)
    }
    func running(_ machine: inout Machine, _ count: Int) {
        for index in machine.sessions.indices where index < count { machine.sessions[index].status = .running }
    }

    var mbp = machine("h-mbp", name: "work-mbp", sessions: ["01A", "01B", "01C", "01D"],
                      accounts: ["work", "personal", "team", "ops"].map { account($0, "claude") },
                      providers: [cli("claude", "2.1.310", latest: "2.1.310")])
    mbp.address = "127.0.0.1:7447"
    mbp.quality.lastRttMs = 12
    mbp.resources = resources(40)
    running(&mbp, 3)

    var can = machine("h-can", name: "trash-can-01", sessions: ["01E", "01F"],
                      accounts: [account("work", "claude"), account("ops", "claude", signedOut: true), account("pro", "codex")],
                      providers: [cli("claude", "2.1.303", latest: "2.1.310"), cli("codex", "0.48.0", latest: "0.51.2")])
    can.address = "trash-can-01.tail.ts.net:7447"
    can.quality.lastRttMs = 38
    can.resources = resources(78)
    running(&can, 2)

    var draugelis = machine("h-dr", name: "draugelis", sessions: [], accounts: [account("main", "claude")],
                            providers: [cli("claude", "2.1.310", latest: "2.1.310")], role: .member)
    draugelis.address = "draugelis.lan:7447"
    draugelis.quality.lastRttMs = 61
    draugelis.resources = resources(8)

    let projects = [
        Project(projectId: "github.com/acme/herder", name: "herder", paths: [], defaultPermissionMode: nil,
                defaultAccount: nil, setupCommand: nil),
        Project(projectId: "github.com/acme/trip1", name: "trip1", paths: [], defaultPermissionMode: nil,
                defaultAccount: nil, setupCommand: nil),
    ]
    let stored: [(SessionId, HostId, SessionStatus, String)] = [
        ("02A", "h-mbp", .idle, "github.com/acme/herder"), ("02B", "h-mbp", .archived, "github.com/acme/herder"),
        ("02C", "h-mbp", .archived, "github.com/acme/trip1"), ("02D", "h-can", .idle, "github.com/acme/trip1"),
        ("02E", "h-can", .archived, "github.com/acme/trip1"), ("02F", "h-can", .archived, "github.com/acme/herder"),
        ("02G", "h-can", .running, "github.com/acme/trip1"),
    ]
    var hub = machine("h-hub", name: "herder-hub-0", sessions: stored.map(\.0), projects: projects, hosts: [
        FleetHost(hostId: "h-mbp", hostName: "work-mbp", online: false,
                  lastSeen: now.addingTimeInterval(-6 * 3600).ISO8601Format()),
        FleetHost(hostId: "h-can", hostName: "trash-can-01", online: true, lastSeen: now.ISO8601Format()),
    ])
    for (index, session) in stored.enumerated() {
        hub.sessions[index].hostId = session.1
        hub.sessions[index].status = session.2
        hub.sessions[index].projectId = session.3
    }
    hub.hub = HubStatus(sessions: UInt64(stored.count), events: 52_000, storageBytes: 245_000_000, hosts: [
        HostReplication(hostId: "h-mbp", sessions: 3, events: 20_000,
                        lastEventAt: now.addingTimeInterval(-6 * 3600 - 120).ISO8601Format(), lagMs: 40),
        HostReplication(hostId: "h-can", sessions: 4, events: 32_000,
                        lastEventAt: now.addingTimeInterval(-180).ISO8601Format(), lagMs: 25),
    ])
    hub.quality.lastRttMs = 20
    return [mbp, can, draugelis, hub]
}

@MainActor struct MachineRowTests {
    @Test func aRowPerMachineWithHowItIsReached() throws {
        let machines = sampleFleetMachines()
        let lists = Lists(machines: machines, sessions: [:])
        let rows = MachineRow.rows(machines, summaries: lists.machines, localNames: ["127.0.0.1"])
        // By name; the hub is not a machine.
        #expect(rows.map(\.name) == ["draugelis", "trash-can-01", "work-mbp"])
        let draugelis = rows[0], can = rows[1], mbp = rows[2]
        #expect(mbp.local && !can.local)
        // Only being a member is said, as it is what limits you.
        #expect(draugelis.member && !mbp.member && !can.member)
        // Each connected row names the route it is reached by.
        #expect(rows.map(\.reach.label) == ["Local network", "Tailscale", "Local network"])
    }

    @Test func machinesHangUnderTheHubTheySyncTo() {
        var machines = sampleFleetMachines()
        let structure = SetupStructure(machines: machines, summaries: [], localNames: [])
        #expect(structure.hubs.map(\.name) == ["herder-hub-0 · Hub"])
        let hub = structure.hubs[0]
        #expect(hub.id == "paired.h-hub" && hub.hostId == "h-hub" && hub.connection == .connected)
        #expect(hub.machines.map(\.name) == ["trash-can-01", "work-mbp"])
        // draugelis syncs to no hub.
        #expect(structure.others.map(\.name) == ["draugelis"])
        #expect(structure.machines == 3)
        // The header counts the rows under it: the hub's and its machines'.
        #expect(structure.rows == 3)
        #expect(hub.invitation == nil)

        // A hub saved twice, as under an old host id, is one row: the connected one. A hub
        // its machines name that this device has, by any case of its fingerprint, is not
        // offered to sign in to.
        machines[3].fingerprint = "AB12"
        var old = machines[3]
        old.hostId = "h-hub-old"
        old.fingerprint = "ab12"
        old.connection = .disconnected(error: "gone")
        let unpaired = UnpairedHub(address: "hub.lan:7447", fingerprint: "ab12", hosts: ["trash-can-01"])
        let once = SetupStructure(machines: [old] + machines, summaries: [], unpaired: [unpaired], localNames: [])
        #expect(once.hubs.map(\.id) == ["paired.h-hub"])
        #expect(once.rows == 3)
    }

    /// However the hub is exposed (a port forward, a reverse proxy, a tunnel, a VPN), Hub says
    /// how far its furthest-reaching address reaches, and names that address; a public one only
    /// as far as it was checked.
    @Test func aHubSaysHowFarItIsReachedAndAtWhichAddress() {
        var machines = sampleFleetMachines()
        machines[3].address = nil
        func reachability(_ addresses: [String], resolved: [String: [String]] = [:]) -> String {
            machines[3].addresses = addresses
            return SetupStructure(machines: machines, summaries: [], localNames: [], resolved: resolved)
                .hubs[0].reachability
        }
        #expect(reachability([]) == "Reachable on its network only")
        #expect(reachability(["10.0.0.4:7447", "hub.lan:7447", "[fe80::1]:7447"]) == "Reachable on its network only")
        #expect(reachability(["10.0.0.4:7447", "hub.tail1234.ts.net:7447"])
            == "Reachable over your VPN, at hub.tail1234.ts.net")
        #expect(reachability(["100.101.4.2:7447"]) == "Reachable over your VPN, at 100.101.4.2")
        // A forwarded port, a reverse proxy and a tunnel all read the same, unchecked.
        #expect(reachability(["10.0.0.4:7447", "203.0.113.7:7447"])
            == "Public address 203.0.113.7, not yet seen working from outside its network")
        #expect(reachability(["hub.tail1234.ts.net:7447", "hub.example.com:443"])
            == "Public address hub.example.com, not yet seen working from outside its network")
        #expect(reachability(["wss://Hub.Example.com:8443/herder", "10.0.0.4:7447"], resolved: ["hub.example.com": ["104.16.1.1"]])
            == "Public address hub.example.com, not yet seen working from outside its network")
        #expect(AddressScope("[fd7a:115c:a1e0::12]:7447") == .vpn && AddressScope("172.20.1.1:7447") == .network)
    }

    /// A public-looking name that resolves only to the LAN reads as such, and one that resolves
    /// to nothing too; one this device is connected through reads as reachable.
    @Test func aPublicAddressSaysWhatWasChecked() throws {
        var machines = sampleFleetMachines()
        machines[3].addresses = ["10.0.0.4:7447", "home.example.net:7447"]
        machines[3].connection = .connected
        machines[3].address = "10.0.0.4:7447"
        func hub(_ resolved: [String: [String]]) -> SetupStructure.Hub {
            SetupStructure(machines: machines, summaries: [], localNames: [], resolved: resolved).hubs[0]
        }
        let lan = hub(["home.example.net": ["192.168.1.10", "fd00::10"]])
        #expect(lan.check == .localOnly(["192.168.1.10", "fd00::10"]))
        #expect(lan.reachability == "home.example.net resolves only to your local network (192.168.1.10, fd00::10), so devices away from it cannot reach the hub there")
        #expect(lan.warns)
        #expect(hub(["home.example.net": []]).reachability == "home.example.net does not resolve, so no device reaches the hub there")
        #expect(hub([:]).lookup == "home.example.net")
        machines[3].address = "home.example.net:7447"
        let through = hub(["home.example.net": ["192.168.1.10"]])
        #expect(through.reachability == "Reachable from anywhere, at home.example.net: connected through it now")
        #expect(!through.warns)
        // An IP is not looked up.
        machines[3].addresses = ["203.0.113.7:7447"]
        #expect(hub([:]).lookup == nil)
        #expect(!HostLookup.needsLookup("203.0.113.7") && HostLookup.needsLookup("hub.example.com"))
    }

    /// The lookup is this device's resolver: a literal comes back as itself.
    @Test func aLookupReturnsWhatTheNameResolvesTo() async {
        #expect(await HostLookup.addresses(of: "127.0.0.1") == ["127.0.0.1"])
        #expect(await HostLookup.addresses(of: "no-such-host.invalid").isEmpty)
    }

    /// A laptop asleep is expected: it reads Offline, and On another network while its hub
    /// still hears from it.
    @Test func aMachineThisDeviceCannotReachIsElsewhereWhileItsHubHearsFromIt() {
        var machines = sampleFleetMachines()
        // The hub hears from trash-can-01, and has not heard from work-mbp for six hours.
        machines[0].connection = .disconnected(error: "refused")
        machines[1].connection = .disconnected(error: "refused")
        let rows = SetupStructure(machines: machines, summaries: [], localNames: []).hubs[0].machines
        #expect(rows.map(\.name) == ["trash-can-01", "work-mbp"])
        #expect(rows.map(\.reach) == [.elsewhere, .offline])
        #expect(rows.map(\.reach.label) == ["On another network", "Offline"])

        // A hub this device has lost says nothing current.
        machines[3].connection = .disconnected(error: "refused")
        let lost = SetupStructure(machines: machines, summaries: [], localNames: []).hubs[0]
        #expect(lost.machines.map(\.reach) == [.offline, .offline])
        #expect(MachineReach(.connecting, heardByHub: true) == .connecting)
    }

    /// With a hub, its route is the normal one: a machine whose own addresses fail reads
    /// "Through <hub>" on its way, never offline or with its addresses' errors, and is flagged
    /// only when the hub route itself fails, saying why.
    @Test func aMachineBehindItsHubIsFlaggedOnlyWhenTheHubRouteFails() {
        var machines = sampleFleetMachines()
        machines[1].addresses = ["10.0.4.2:7447", "100.64.0.9:7447", "hub://h-hub"]
        machines[1].connection = .disconnected(error: "10.0.4.2:7447: timed out; 100.64.0.9:7447: timed out")
        func reach() -> MachineReach { MachineReach(machines[1], among: machines, heardByHub: true) }
        #expect(reach() == .toward("herder-hub-0"))
        #expect(reach().label == "Through herder-hub-0")
        #expect(ConnectionSignal(machines[1], among: machines) == .connecting)
        let facts = ConnectionFacts(machine: machines[1], among: machines, log: [], now: .now)
        #expect(facts.state == "Connecting through herder-hub-0…")
        #expect(!facts.rows.contains { $0.label == "Why" })
        #expect(MachinePage.chip(machines[1], among: machines).text == "Connecting through herder-hub-0…")
        machines[1].connection = .connecting
        #expect(reach() == .toward("herder-hub-0"))

        // The hub route failing is what flags it, with the hub's reason.
        machines[1].connection = .disconnected(error: "10.0.4.2:7447: timed out; hub://h-hub: the host refused the relay")
        #expect(reach() == .hubFailed("herder-hub-0 can’t reach it: the host refused the relay"))
        #expect(ConnectionFacts(machine: machines[1], among: machines, log: [], now: .now).rows.last
            == ConnectionFacts.Row(label: "Why", value: "herder-hub-0 can’t reach it: the host refused the relay"))
        // So does the hub out of reach.
        machines[3].connection = .disconnected(error: "refused")
        #expect(reach() == .hubFailed("Can’t reach herder-hub-0"))
        machines[3].connection = .connecting
        #expect(reach() == .toward("herder-hub-0"))
        // A machine its hub does not hear from is off, as without a hub.
        machines[3].connection = .connected
        machines[0].addresses = ["10.0.4.3:7447", "hub://h-hub"]
        machines[0].connection = .disconnected(error: "10.0.4.3:7447: timed out")
        #expect(MachineReach(machines[0], among: machines, heardByHub: false) == .offline)
        // Connected, it reads the route it is on.
        machines[1].connection = .connected
        machines[1].address = "hub://h-hub"
        #expect(reach() == .through("herder-hub-0"))
    }

    @Test func aHubNotOnThisDeviceNamesItsMachinesAndOffersSignIn() {
        let machines = Array(sampleFleetMachines().prefix(3))
        let unpaired = UnpairedHub(address: "hub.lan:7447", fingerprint: "aa", hosts: ["trash-can-01"])
        let structure = SetupStructure(machines: machines, summaries: [], unpaired: [unpaired], localNames: [])
        let hub = structure.hubs[0]
        #expect(hub.id == "unpaired.aa" && hub.name == "hub.lan · Hub")
        // It has no page and no connection until this device signs in to it.
        #expect(hub.hostId == nil && hub.connection == nil && hub.unpaired == unpaired)
        #expect(hub.invitation == "trash-can-01 syncs to it. Sign in to see it here.")
        #expect(hub.machines.map(\.name) == ["trash-can-01"])
        #expect(structure.others.map(\.name) == ["draugelis", "work-mbp"])
    }

    @Test func withNoHubEveryMachineIsListedOnItsOwn() {
        let machines = Array(sampleFleetMachines().prefix(3))
        let structure = SetupStructure(machines: machines, summaries: [], localNames: [])
        #expect(structure.hubs.isEmpty)
        #expect(structure.others.map(\.name) == ["draugelis", "trash-can-01", "work-mbp"])
    }

    @Test func onlyOneMachineIsThisMacThoughSeveralListenOnLoopback() {
        var machines = sampleFleetMachines()
        machines[1].address = "127.0.0.1:7448"
        machines[2].address = "localhost:7449"
        let names: Set<String> = ["localhost", "127.0.0.1", "trash-can-01"]
        // The one named after this Mac.
        #expect(MachineRow.rows(machines, summaries: [], localNames: names).filter(\.local).map(\.name) == ["trash-can-01"])
        // Else the first paired.
        let loopback: Set<String> = ["localhost", "127.0.0.1"]
        #expect(MachineRow.rows(machines, summaries: [], localNames: loopback).filter(\.local).map(\.name) == ["work-mbp"])
        #expect(MachineRow.thisMac(machines, names: ["studio"]) == nil)
    }

    /// The machine this Mac's daemon says it is, in the profile it shares with the app, is This
    /// Mac at whatever address reaches it: its LAN address, or a route through a tunnel.
    @Test func thisMacIsTheMachineItsDaemonAnnounces() {
        var machines = sampleFleetMachines()
        machines[1].address = "192.168.1.20:7447"
        let host = machines[1].hostId
        #expect(MachineRow.thisMac(machines, names: ["studio"]) == nil)
        #expect(MachineRow.thisMac(machines, names: ["studio"], gateway: .through(hostId: host)) == host)
        #expect(MachineRow.thisMac(machines, names: ["studio"], gateway: .down(hostId: host, error: "stopped")) == host)
        // A daemon of no machine here says nothing.
        #expect(MachineRow.thisMac(machines, names: ["studio"], gateway: .through(hostId: "elsewhere")) == nil)
    }

    /// A machine reached through a hub this device is not signed in to says to sign in to the
    /// hub first, not the raw errors of every route.
    @Test func aMachineBehindAHubNotSignedInToAsksForTheHubFirst() {
        let error = "100.124.135.114:7447: no answer in 5s; hub://h-hub: this device is not signed in to the hub h-hub, "
            + "which this machine is reached through: sign in to your hub first"
        #expect(ConnectionState.disconnected(error: error).label == "Sign in to your hub first: this device reaches it through the hub.")
    }

    /// A Mac whose daemon is stopped is still This Mac, by the loopback address it was saved at.
    @Test func thisMacIsFoundOfflineByItsSavedAddresses() {
        var machines = sampleFleetMachines()
        for index in machines.indices { machines[index].address = nil }
        machines[1].addresses = ["192.168.1.20:7447", "127.0.0.1:7447"]
        #expect(MachineRow.thisMac(machines, names: MachineRow.loopback) == machines[1].hostId)
        // Connected elsewhere, it is reached where it is.
        machines[1].address = "192.168.1.20:7447"
        #expect(MachineRow.thisMac(machines, names: MachineRow.loopback) == nil)
    }

    /// Add offers This Mac, to run agents here, on a Mac none of your machines runs on.
    @Test func addOffersThisMacUntilItRunsAgents() {
        var machines = sampleFleetMachines()
        // The sample fleet's work-mbp is reached on loopback: here it runs on another Mac.
        machines[0].address = "work-mbp.tail.ts.net:7447"
        #if os(macOS)
        #expect(AddChoice.offered(machines, localNames: MachineRow.loopback) == [.device, .machine, .thisMac])
        #expect(MachineSource.allCases.last == .thisMac)
        #endif
        machines[1].address = "127.0.0.1:7447"
        #expect(AddChoice.offered(machines, localNames: MachineRow.loopback) == [.device, .machine])
    }

    /// A machine on this Mac is reached at its link's port on loopback.
    @Test func thisMacsHerderIsReachedOnLoopbackAtItsLinksPort() {
        #expect(LocalHerder.loopback(["192.168.1.30:7448", "[fd00::1]:7448"]) == "127.0.0.1:7448")
        #expect(LocalHerder.loopback([]) == "127.0.0.1:7447")
    }

    /// This Mac waits for herder to answer on its port here.
    @Test func itTellsWhetherHerderAnswersHere() async throws {
        let listener = try NWListener(using: .tcp, on: .any)
        listener.newConnectionHandler = { $0.cancel() }
        let ready = AsyncStream<UInt16>.makeStream()
        listener.stateUpdateHandler = { state in
            if case .ready = state, let port = listener.port?.rawValue { ready.continuation.yield(port) }
        }
        listener.start(queue: .global())
        defer { listener.cancel() }
        var ports = ready.stream.makeAsyncIterator()
        let port = try #require(await ports.next())
        #expect(await LocalHerder.listening(port: port))
        listener.cancel()
        try await Task.sleep(for: .milliseconds(200))
        #expect(!(await LocalHerder.listening(port: port)))
    }

    @Test func thisMacIsTheOneItsAddressNames() {
        let names: Set<String> = ["localhost", "127.0.0.1", "::1", "studio"]
        #expect(MachineRow.isLocal("127.0.0.1:7447", names: names))
        #expect(MachineRow.isLocal("[::1]:7447", names: names))
        #expect(MachineRow.isLocal("Studio:7447", names: names))
        #expect(!MachineRow.isLocal("devbox.lan:7447", names: names))
        #expect(!MachineRow.isLocal(nil, names: names))
    }

    @Test func thisMacAnswersToItsHostNameWithAndWithoutLocal() {
        let names: Set<String> = ["localhost", "127.0.0.1", "::1", "studio", "studio.local"]
        #expect(MachineRow.names(host: "Studio") == names)
        #expect(MachineRow.names(host: "studio.local") == names)
    }

    #if os(macOS)
    /// This Mac's names come from the kernel, as its daemon names its machine (`gethostname`),
    /// not from a DNS lookup, which held the main thread on each draw of the sidebar.
    @Test func thisMacGoesByTheNameItsDaemonGivesIt() throws {
        let hostname = Process()
        hostname.executableURL = URL(fileURLWithPath: "/bin/hostname")
        let out = Pipe()
        hostname.standardOutput = out
        try hostname.run()
        hostname.waitUntilExit()
        let name = String(decoding: out.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        #expect(MachineRow.localNames == MachineRow.names(host: name))
    }
    #endif
}

#if os(macOS)
import AppKit

/// Draws Hub's hub with its machines under it, and the hub's page, and attaches them;
/// with `HERDER_SCREENSHOT_DIR` set, also writes them there as `machines.png` and
/// `hub-page.png`, each with a `-light` twin.
@MainActor struct MachinesScreenshotTests {
    private func fleet() throws -> Fleet {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CancellationError()
        }
        fleet.setMachinesForTesting(sampleFleetMachines())
        return fleet
    }

    @Test func drawsTheHubAndItsMachines() async throws {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CancellationError()
        }
        // The hub still hears from trash-can-01, which this Mac cannot reach.
        var machines = sampleFleetMachines()
        machines[1].connection = .disconnected(error: "no answer in 10s")
        fleet.setMachinesForTesting(machines)
        let view = MachinesView(fleet: fleet, sheet: .constant(nil)).padding(20)
            .frame(width: 1100, height: 420, alignment: .top)
        try await shoot(view, named: "machines.png", height: 420)
    }

    /// The list at an iPhone's width, and with no machine yet.
    @Test func drawsTheListNarrowAndEmpty() async throws {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CancellationError()
        }
        // Long names at iPhone width: each row's title and line truncate on one line, and no
        // badge or button wraps under them.
        let long = "build-server-in-the-basement-rack-02"
        fleet.setMachinesForTesting(sampleFleetMachines().map { machine in
            var machine = machine
            if machine.hostId == "h-can" { machine.name = long }
            if machine.hostId == "h-hub" {
                machine.name = "herder-hub-for-the-whole-company-eu-west"
                machine.hosts = machine.hosts.map { host in
                    var host = host
                    if host.hostId == "h-can" { host.hostName = long }
                    return host
                }
            }
            return machine
        })
        // As the iPhone lays it out (DESIGN.md): its width and its touch layout.
        try await shoot(MachinesView(fleet: fleet, sheet: .constant(nil)).padding(16)
            .environment(\.touchLayout, true)
            .frame(width: 393, height: 520, alignment: .top), named: "machines-narrow.png", height: 520, width: 393)
        let empty = try self.fleet()
        empty.setMachinesForTesting([])
        try await shoot(MachinesView(fleet: empty, sheet: .constant(nil)).padding(20)
            .frame(width: 1100, height: 320, alignment: .top), named: "machines-empty.png", height: 320)
    }

    @Test func drawsTheHubPage() async throws {
        let fleet = try fleet()
        try await shoot(HubPage(fleet: fleet, hub: "h-hub"), named: "hub-page.png", height: 460)
    }

    /// Draws `view` in the dark appearance as `name` and in the light one with `-light` before
    /// its extension.
    private func shoot(_ view: some View, named name: String, height: CGFloat, width: CGFloat = 1100) async throws {
        try await shoot(view, scheme: .dark, named: name, height: height, width: width)
        try await shoot(view, scheme: .light, named: name.replacingOccurrences(of: ".png", with: "-light.png"),
                        height: height, width: width)
    }

    private func shoot(_ view: some View, scheme: ColorScheme, named name: String, height: CGFloat,
                       width: CGFloat) async throws {
        let host = NSHostingView(rootView: view.environment(\.colorScheme, scheme).background(Theme.canvas))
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
        #expect(rep.pixelsWide >= Int(width))
        let png = try #require(rep.representation(using: .png, properties: [:]))
        Attachment.record(png, named: name)
        if let dir = ProcessInfo.processInfo.environment["HERDER_SCREENSHOT_DIR"] {
            try png.write(to: URL(fileURLWithPath: dir).appendingPathComponent(name))
        }
    }
}
#endif
