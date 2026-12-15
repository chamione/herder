import AuthenticationServices
import CryptoKit
import Foundation
import Herder
@testable import HerderKit
import Testing

@MainActor struct FleetJoinTests {
    nonisolated static func machine(_ n: Int) -> FleetMachine {
        FleetMachine(hosts: ["10.0.4.\(n):7447"], fingerprint: String(repeating: String(format: "%02x", n), count: 32))
    }

    nonisolated static let person = FleetPerson(name: "alice", passkeys: ["Y3JlZC0x"])
    nonisolated static let link = FleetLink(person: person, machines: (1...5).map(machine))

    /// Reaches every machine but the ones in `down`.
    static func reach(down: Set<String> = []) -> FleetJoin.Check {
        { machine in
            if down.contains(machine.hosts[0]) { throw HerderError.Unreachable(detail: "\(machine.hosts[0]): timed out") }
        }
    }

    @Test func skipsTheMachinesThisDeviceHasAlready() async {
        var asked: [String] = []
        let join = FleetJoin(Self.link, known: { $0 == Self.machine(2).fingerprint ? "devbox" : nil },
                             check: Self.reach()) { machine in
            asked.append(machine.fingerprint)
            return "host-\(machine.hosts[0])"
        }
        #expect(join.rows[1].state == .added("devbox"))
        #expect(join.title(device: "iPhone") == "Sign in to your 4 machines")
        await join.check()
        await join.run()
        #expect(!asked.contains(Self.machine(2).fingerprint) && asked.count == 4)
        #expect(join.rows[1].state == .added("devbox"))
        #expect(join.rows[0].state == .signedIn("host-10.0.4.1:7447"))
        #expect(join.pending == 0 && join.step == 3)
        #expect(join.title(device: "iPhone") == "This iPhone is on all 5 machines")
        #expect(join.hint(biometry: "Face ID") == "")
    }

    @Test func namesEachMachineAsTheLinkDoesElseByItsAddress() async {
        var named = Self.machine(1)
        named.name = "alice’s hub"
        var blank = Self.machine(3)
        blank.name = ""
        let link = FleetLink(person: Self.person, machines: [named, Self.machine(2), blank, Self.machine(4)])
        let join = FleetJoin(link, known: { $0 == Self.machine(4).fingerprint ? "devbox" : nil },
                             check: Self.reach(down: ["10.0.4.1:7447"])) { machine in "host-\(machine.hosts[0])" }
        #expect(join.rows.map(\.name) == ["alice’s hub", "10.0.4.2", "10.0.4.3", "devbox"])
        await join.check()
        await join.run()
        // Signing in names it as the machine does; one it could not reach keeps the link's name.
        #expect(join.rows.map(\.name) == ["alice’s hub", "host-10.0.4.2:7447", "host-10.0.4.3:7447", "devbox"])
        #expect(FleetJoin.name(named) == "alice’s hub")
        #expect(FleetJoin.name(Self.machine(2)) == "10.0.4.2")
    }

    /// With a hub, the sheet shows the hub alone, with one button that says so. Once on it,
    /// every other machine is signed in to through it, in the background, at once, with one
    /// Face ID; one that fails is kept for the Machines list, never shown here.
    @Test func withAHubOnlyTheHubSignsInAndTheRestFollowThroughIt() async throws {
        var hub = Self.machine(1)
        hub.pass = SignInPass(wireguard: nil, relay: RelayGrant(url: "https://relay.example.workers.dev", token: "t",
                                                                expiresAt: "2096-10-02T07:06:40Z"))
        var behind = Self.machine(2)
        behind.hosts.append("hub://hub-1")
        let down = Self.machine(3)
        var checked: [String] = []
        var batches: [[String]] = []
        let join = FleetJoin(FleetLink(person: Self.person, machines: [hub, behind, down]), known: { _ in nil },
                             check: { checked.append($0.hosts[0]) },
                             signAll: { machines in
                                 batches.append(machines.map { $0.hosts[0] })
                                 return machines.map { machine in
                                     machine.hosts[0] == "10.0.4.3:7447"
                                         ? .failure(HerderError.Unreachable(detail: "10.0.4.3:7447: timed out"))
                                         : .success("host-\(machine.hosts[0])")
                                 }
                             }) { machine in "host-\(machine.hosts[0])" }
        let defaults = try #require(UserDefaults(suiteName: "FleetJoinTests.hubFirst"))
        defaults.removePersistentDomain(forName: "FleetJoinTests.hubFirst")
        join.defaults = defaults
        #expect(join.hubFirst)
        #expect(join.shown.map(\.machine.fingerprint) == [hub.fingerprint])
        #expect(join.title(device: "Mac") == "Sign in to your hub")
        // It says how many Touch ID prompts are coming: the hub's, then one for the rest.
        #expect(join.prompts == 2)
        #expect(join.signInTitle(biometry: "Touch ID")
            == "Sign in to your hub (Touch ID twice: your hub, then 2 machines through it)")
        await join.check()
        // Only the hub is reached first: the rest are reached through it.
        #expect(checked == ["10.0.4.1:7447"])
        await join.run()
        while join.addingBehindHub { await Task.yield() }
        #expect(batches == [["10.0.4.2:7447", "10.0.4.3:7447"]])
        #expect(join.rows.map(\.state) == [.signedIn("host-10.0.4.1:7447"), .signedIn("host-10.0.4.2:7447"), .unreachable])
        #expect(join.title(device: "Mac") == "This Mac is on your hub")
        #expect(join.pending == 0 && join.step == 3)
        #expect(join.unsigned == [down])
        // It shows on the Machines list, with why.
        #expect(UnsignedMachines.load(defaults)?.machines == [down])
    }


    /// A link whose hub gives no pass names no hub: a machine reached only through the hub
    /// can't be reached at first, and is tried again, through the hub, once this device is on
    /// it, so signing in leaves no machine behind it out.
    @Test func aMachineBehindAHubWithNoPassIsTriedAgainOnceOnTheHub() async {
        var behind = Self.machine(2)
        behind.hosts = ["10.9.0.2:7447", "hub://hub-1"]
        var onHub = false
        let join = FleetJoin(FleetLink(person: Self.person, machines: [Self.machine(1), behind]), known: { _ in nil },
                             check: { machine in
                                 if machine.hosts[0] != "10.0.4.1:7447" && !onHub {
                                     throw HerderError.Unreachable(detail: "10.9.0.2:7447: timed out; hub://hub-1: this device is not signed in to the hub hub-1")
                                 }
                             }) { machine in
            if machine.hosts[0] == "10.0.4.1:7447" { onHub = true }
            return "host-\(machine.hosts[0])"
        }
        await join.check()
        #expect(join.rows.map(\.state) == [.ready, .throughHub])
        await join.run()
        #expect(join.rows.map(\.state) == [.signedIn("host-10.0.4.1:7447"), .signedIn("host-10.9.0.2:7447")])
        #expect(join.unsigned.isEmpty)
    }

    /// A machine that can't be signed in to has its own Try Again, which signs in to it alone
    /// once it answers; one only its owners can fix has none.
    @Test func eachMachineLeftHasItsOwnTryAgain() async {
        var down: Set<String> = ["10.0.4.2:7447"]
        let join = FleetJoin(FleetLink(person: Self.person, machines: [Self.machine(1), Self.machine(2)]), known: { _ in nil },
                             check: { machine in
                                 if down.contains(machine.hosts[0]) { throw HerderError.Unreachable(detail: "\(machine.hosts[0]): timed out") }
                             }) { machine in "host-\(machine.hosts[0])" }
        await join.check()
        await join.run()
        #expect(join.action(for: join.rows[0]) == nil)
        #expect(join.action(for: join.rows[1]) == "Try Again")
        #expect(join.unsigned == [Self.machine(2)])
        down = []
        await join.signIn(join.rows[1].id)
        #expect(join.rows[1].state == .signedIn("host-10.0.4.2:7447"))
        #expect(join.action(for: join.rows[1]) == nil)
        #expect(join.pending == 0)
        #expect(join.action(for: FleetJoin.Row(machine: Self.machine(3), state: .unknownPerson(owners: ["bob"]))) == nil)
    }

    /// What signing in left stays, for the Machines list, until this device is on it.
    @Test func whatIsLeftIsKeptUntilSignedIn() throws {
        let defaults = try #require(UserDefaults(suiteName: "FleetJoinTests.kept"))
        defaults.removePersistentDomain(forName: "FleetJoinTests.kept")
        UnsignedMachines.keep([Self.machine(2), Self.machine(3)], of: Self.person, signedIn: [Self.machine(1).fingerprint],
                              defaults)
        #expect(UnsignedMachines.load(defaults)?.machines == [Self.machine(2), Self.machine(3)])
        #expect(UnsignedMachines.load(defaults)?.person == Self.person)
        UnsignedMachines.keep([Self.machine(4)], of: Self.person, signedIn: [Self.machine(2).fingerprint], defaults)
        #expect(UnsignedMachines.load(defaults)?.machines == [Self.machine(3), Self.machine(4)])
        UnsignedMachines.signedIn(Self.machine(3).fingerprint, defaults)
        UnsignedMachines.signedIn(Self.machine(4).fingerprint, defaults)
        #expect(UnsignedMachines.load(defaults) == nil)
    }

    /// The Machines list shows each machine a hub lists that this device is not on, reached
    /// through that hub, and each a link left, once.
    @Test func theMachinesListShowsEveryMachineThisDeviceIsNotOn() {
        var hub = machine("hub-1", name: "home · Hub", sessions: [])
        hub.hosts = [
            FleetHost(hostId: "coingate", hostName: "coingate", online: true, lastSeen: "",
                      fingerprint: String(repeating: "0c", count: 32), addresses: ["10.9.0.2:7447"]),
            FleetHost(hostId: "devbox", hostName: "devbox", online: true, lastSeen: "",
                      fingerprint: String(repeating: "0d", count: 32), addresses: ["10.0.4.3:7447"]),
            // A host that has not said its certificate yet can't be signed in to.
            FleetHost(hostId: "new", hostName: "new", online: true, lastSeen: ""),
        ]
        var devbox = machine("devbox", name: "devbox", sessions: [])
        devbox.fingerprint = String(repeating: "0d", count: 32)
        let coingate = FleetMachine(hosts: ["10.9.0.2:7447"], fingerprint: String(repeating: "0c", count: 32))
        let listed = UnsignedMachine.listed([hub, devbox], left: [coingate, Self.machine(5)])
        #expect(listed.map(\.name) == ["coingate", "10.0.4.5"])
        #expect(listed[0].hub == "hub-1")
        #expect(listed[0].machine.hosts == ["10.9.0.2:7447", "hub://hub-1"])
        #expect(listed[0].machine.hostId == "coingate")
        #expect(listed[1].hub == nil)
    }

    /// Reachability is known before Face ID: the machine that cannot be reached says so, with
    /// its cause, while the rest wait ready, and signing in asks only for those.
    @Test func reachesEachMachineBeforeFaceID() async {
        var asked: [String] = []
        let tailnet = FleetMachine(hosts: ["100.71.3.22:7447"], fingerprint: String(repeating: "aa", count: 32), name: "mini-k8s")
        let join = FleetJoin(FleetLink(person: Self.person, machines: [Self.machine(1), tailnet, Self.machine(3)]), known: { _ in nil },
                             check: Self.reach(down: ["100.71.3.22:7447"])) { machine in
            asked.append(machine.hosts[0])
            return "ok"
        }
        #expect(join.rows.map(\.state) == [.checking, .checking, .checking])
        #expect(join.hint(biometry: "Face ID") == "Reaching each machine first…")
        await join.check()
        #expect(asked.isEmpty)
        #expect(join.rows.map(\.state) == [.ready, .unreachable, .ready])
        // Why, as its route failed: never a guess from the address.
        #expect(join.rows[1].status(device: "iPhone", biometry: "Face ID") == "Can’t reach it: timed out")
        #expect(join.rows[1].fix(biometry: "Face ID") == "Its only addresses are Tailscale’s: check Tailscale is on, then try again.")
        #expect(join.rows[0].status(device: "iPhone", biometry: "Face ID") == "Waiting for you to sign in")
        #expect(join.hint(biometry: "Face ID") == "Face ID asks once for each machine it can reach.")
        await join.run()
        #expect(asked == ["10.0.4.1:7447", "10.0.4.3:7447"])
        #expect(join.title(device: "iPhone") == "Signed in to 2 of 3")
        #expect(join.subtitle == "One needs you. Fix it here, or later from your Machines list.")
        #expect(join.hint(biometry: "Face ID") == "Left to do: mini-k8s. Each stays on your Machines list to sign in to.")
        #expect(join.step == 1)
    }

    @Test func saysWhyEachMachineDidNotSignIn() async {
        let join = FleetJoin(Self.link, known: { _ in nil }, check: Self.reach(down: ["10.0.4.2:7447"])) { machine in
            switch machine.hosts[0] {
            case "10.0.4.3:7447":
                throw HerderError.SignInRefused(refusal: .unknownPerson(owners: ["Tomas"]), detail: "not on this daemon")
            case "10.0.4.4:7447": throw HerderError.Rejected(info: ErrorInfo(code: .badRequest, message: "this device is paired already"))
            default: return "ok"
            }
        }
        await join.check()
        await join.run()
        #expect(join.rows.map(\.state) == [
            .signedIn("ok"), .unreachable, .unknownPerson(owners: ["Tomas"]), .failed("this device is paired already"),
            .signedIn("ok"),
        ])
        #expect(join.title(device: "iPhone") == "Signed in to 2 of 5")
        #expect(join.subtitle == "Three need you. Fix them here, or later from your Machines list.")
        #expect(join.hint(biometry: "Face ID") == "Left to do: 10.0.4.2, 10.0.4.3 and 10.0.4.4. Each stays on your Machines list to sign in to.")
        #expect(join.rows[1].status(device: "iPhone", biometry: "Face ID") == "Can’t reach it: timed out")
        #expect(join.rows[1].fix(biometry: "Face ID") == "Join the Wi-Fi it’s on, or import your router’s WireGuard config, then try again.")
        #expect(join.unreachable(device: "iPhone") == nil, "the others answered")
        #expect(join.rows[2].status(device: "iPhone", biometry: "Face ID") == "Ask Tomas to add you")
        #expect(join.rows[3].status(device: "iPhone", biometry: "Face ID") == "Couldn’t sign in: this device is paired already")
    }

    /// Each reason a machine gives for refusing the passkey reads as what to do about it.
    @Test func saysWhyAMachineRefusedThePasskey() {
        func row(_ refusal: SignInRefusal) -> FleetJoin.Row {
            FleetJoin.Row(machine: Self.machine(1),
                          state: FleetJoin.state(of: HerderError.SignInRefused(refusal: refusal, detail: "refused")))
        }
        func status(_ row: FleetJoin.Row, _ biometry: String = "Face ID") -> String {
            row.status(device: "iPhone", biometry: biometry)
        }
        let other = row(.otherPasskey(passkeys: [
            RefusedPasskey(label: "Tomas", aaguid: "bada5566-a7aa-401f-bd96-45619a55120d"),
            RefusedPasskey(label: "Tomas", aaguid: "BADA5566-A7AA-401F-BD96-45619A55120D"),
            RefusedPasskey(label: "Tomas", aaguid: nil),
        ]))
        #expect(other.state == .otherPasskey("Tomas in 1Password"))
        #expect(status(other) == "Knows you by another passkey: Tomas in 1Password")
        #expect(FleetJoin.passkeyPlaces([RefusedPasskey(label: "Tomas", aaguid: nil)]) == "Tomas")
        #expect(FleetJoin.passkeyPlaces([]) == "another passkey")

        let stranger = row(.unknownPerson(owners: ["Tomas", "Ada"]))
        #expect(status(stranger) == "Ask Tomas to add you")
        #expect(stranger.fix(biometry: "Face ID") == "Its other owners: Ada.", "the status names Tomas already")
        #expect(stranger.state.waitsOnSomeoneElse, "trying again cannot help until an owner adds you")
        #expect(row(.unknownPerson(owners: ["Tomas"])).fix(biometry: "Face ID").isEmpty)
        let nobody = row(.unknownPerson(owners: []))
        #expect(status(nobody) == "Ask its owner to add you")
        #expect(nobody.fix(biometry: "Face ID").contains("herder claim"))

        let skipped = row(.userNotVerified)
        #expect(skipped.state == .notVerified)
        #expect(status(skipped) == "Face ID was skipped, try again")
        #expect(status(skipped, "Touch ID") == "Touch ID was skipped, try again")
        #expect([other, stranger, skipped].allSatisfy { $0.state.pending && $0.state.needsYou })

        // Any other refusal says what the machine said.
        let forbidden = HerderError.Rejected(info: ErrorInfo(code: .forbidden, message: "the passkey's signature does not verify"))
        #expect(FleetJoin.state(of: forbidden) == .failed("the passkey's signature does not verify"))
        #expect(passkeyStore(aaguid: "00000000-0000-0000-0000-000000000000") == nil)
    }

    /// One Try Again reaches every machine that needs you again and, once signing in has
    /// started, signs in to those that answer.
    @Test func tryAgainTriesEveryMachineThatNeedsYou() async {
        var down: Set<String> = ["10.0.4.2:7447", "10.0.4.3:7447"]
        var asked: [String] = []
        let join = FleetJoin(FleetLink(person: Self.person, machines: (1...3).map(Self.machine)), known: { _ in nil }, check: { machine in
            if down.contains(machine.hosts[0]) { throw HerderError.Unreachable(detail: "down") }
        }) { machine in
            asked.append(machine.hosts[0])
            return "ok"
        }
        await join.check()
        #expect(join.canRetry)
        // Before signing in, Try Again only reaches them.
        down = ["10.0.4.3:7447"]
        await join.retry()
        #expect(join.rows.map(\.state) == [.ready, .ready, .unreachable] && asked.isEmpty)
        await join.run()
        #expect(asked == ["10.0.4.1:7447", "10.0.4.2:7447"])
        #expect(join.rows.map(\.state) == [.signedIn("ok"), .signedIn("ok"), .unreachable])

        down = []
        await join.retry()
        #expect(asked == ["10.0.4.1:7447", "10.0.4.2:7447", "10.0.4.3:7447"])
        #expect(join.pending == 0 && !join.canRetry)
    }

    /// When no machine answers, one line over the list says why for all of them, the hub
    /// first, and each row says only that it can't be reached.
    @Test func oneLineSaysWhyWhenNoMachineAnswers() async {
        let tailnet = FleetMachine(hosts: ["100.124.135.114:7447"], fingerprint: String(repeating: "aa", count: 32), name: "box")
        let join = FleetJoin(FleetLink(person: Self.person, machines: [Self.machine(1), Self.machine(2), tailnet]),
                             known: { _ in nil },
                             check: { _ in throw HerderError.Unreachable(detail: "down") }) { _ in "ok" }
        await join.check()
        #expect(join.noneAnswered)
        #expect(join.unreachable(device: "Mac") == "This Mac can’t reach your machines. Join the Wi-Fi they’re on, or import your router’s WireGuard config.")
        #expect(join.rows[2].status(device: "Mac", biometry: "Touch ID", briefly: true) == "Can’t reach it")
        #expect(join.rows[2].fix(biometry: "Touch ID", briefly: true).isEmpty)
        // Alone, each says why by the address it shows.
        #expect(join.rows[2].status(device: "Mac", biometry: "Touch ID") == "Can’t reach it: down")
        #expect(join.rows[1].status(device: "Mac", biometry: "Touch ID") == "Can’t reach it: down")

        // With a hub, only the hub is shown, and the line says it is the hub.
        var hub = Self.machine(2)
        hub.pass = SignInPass(wireguard: nil, relay: nil)
        let onHub = FleetJoin(FleetLink(person: Self.person, machines: [Self.machine(1), hub]), known: { _ in nil },
                              check: { _ in throw HerderError.Unreachable(detail: "down") }) { _ in "ok" }
        await onHub.check()
        #expect(onHub.unreachable(device: "Mac") == "This Mac can’t reach your hub. Join the Wi-Fi it’s on, or import your router’s WireGuard config.")
    }

    /// Tailscale is named only where it is the only way to every machine.
    @Test func onlyTailscaleMachinesAskForTailscale() async {
        let tailnet = { (n: Int) in
            FleetMachine(hosts: ["100.124.135.\(n):7447"], fingerprint: String(repeating: "a\(n)", count: 32), name: "box\(n)")
        }
        let join = FleetJoin(FleetLink(person: Self.person, machines: [tailnet(1), tailnet(2)]), known: { _ in nil },
                             check: { _ in throw HerderError.Unreachable(detail: "down") }) { _ in "ok" }
        await join.check()
        #expect(join.unreachable(device: "Mac") == "This Mac can’t reach your machines. Turn on Tailscale.")
    }

    /// A machine linked to the hub, away from home, is reached through the hub: when that
    /// fails it says so, with the hub's reason, and never blames Tailscale for an address of
    /// its own it shows first.
    @Test func aMachineBehindTheHubSaysWhyTheHubCouldNotReachIt() async {
        // A hub that gave no pass: the link names no hub, so each machine shows.
        let hub = Self.machine(2)
        let box = FleetMachine(hosts: ["100.124.135.114:7447", "hub://h-hub"], fingerprint: String(repeating: "aa", count: 32),
                               name: "box")
        let join = FleetJoin(FleetLink(person: Self.person, machines: [hub, box]), known: { _ in nil },
                             check: { machine in
                                 if machine.fingerprint == box.fingerprint {
                                     throw HerderError.Unreachable(
                                         detail: "100.124.135.114:7447: no answer in 5s; hub://h-hub: box is not connected to the hub")
                                 }
                             }) { machine in
            guard machine.fingerprint == box.fingerprint else { return "hub" }
            throw HerderError.Unreachable(
                detail: "100.124.135.114:7447: no answer in 5s; hub://h-hub: box is not connected to the hub")
        }
        await join.check()
        await join.run()
        #expect(join.rows[1].state == .unreachable)
        #expect(join.rows[1].status(device: "Mac", biometry: "Touch ID")
            == "Can’t reach it through your hub: box is not connected to the hub")
        #expect(join.rows[1].fix(biometry: "Touch ID") == "Check that it’s on and linked to your hub, then try again.")

        // The hub itself not answering is said as such.
        let away = FleetJoin.Row(machine: box, state: .unreachable, reason: "100.124.135.114:7447: timed out; hub://h-hub: no answer",
                                 hubDown: true)
        #expect(away.status(device: "Mac", biometry: "Touch ID") == "Can’t reach it through your hub: the hub itself can’t be reached")
        #expect(FleetJoin.cause(box, reason: "hub://h-hub: this device is not signed in to the hub h-hub", hubDown: false)
            == .signInToHub)
        #expect(FleetJoin.reason(of: "hub://h-hub", in: "10.0.4.1:7447: refused; hub://h-hub: offline: try later; wg://home/10.0.4.1:7447: no handshake")
            == "offline: try later")
    }

    /// Away from home, a WireGuard config imported on the sign-in step tries every machine
    /// that could not be reached again at once, through it.
    @Test func aWireGuardConfigImportedThenTriesTheMachinesAgain() async throws {
        var tunnel = false
        var imported: [String] = []
        let join = FleetJoin(FleetLink(person: Self.person, machines: (1...2).map(Self.machine)), known: { _ in nil },
                             check: { _ in if !tunnel { throw HerderError.Unreachable(detail: "away") } }) { _ in "ok" }
        join.wireGuard.importConfig = { name, _ in
            imported.append(name)
            tunnel = true
        }
        #expect(!join.offersWireGuard)
        await join.check()
        #expect(join.offersWireGuard)
        try await join.importWireGuard(name: "Home router", config: "[Interface]").value
        #expect(imported == ["Home router"])
        #expect(join.rows.map(\.state) == [.ready, .ready])
        #expect(!join.offersWireGuard)
    }

    /// A machine listed twice is one row, and this Mac's old self, a machine by this Mac's name
    /// that it does not have, is left out.
    @Test func showsEachMachineOnceAndLeavesOutThisDevicesOldSelf() {
        var draugelis = Self.machine(1)
        draugelis.name = "draugelis"
        var again = Self.machine(2)
        again.name = "draugelis"
        again.hostId = "h-draugelis"
        var sameHost = Self.machine(3)
        sameHost.hostId = "h-draugelis"
        var oldSelf = Self.machine(4)
        oldSelf.name = "MacBookAir"
        var current = Self.machine(5)
        current.name = "MacBookAir"
        let machines = FleetJoin.machines([draugelis, draugelis, again, sameHost, oldSelf, current],
                                          known: { $0 == current.fingerprint ? "MacBookAir" : nil },
                                          here: MachineRow.names(host: "MacBookAir.local"))
        #expect(machines.map(\.fingerprint) == [draugelis, again, current].map(\.fingerprint))
    }

    /// An older sharer lists a machine set up again twice, under two certificates and no host
    /// id: the one it added later stays. This Mac's old self goes by a name the Mac writes
    /// otherwise ("MacBook-Air.local", "Tomas’s MacBook Air").
    @Test func leavesOutAMachineListedAgainAtItsAddressAndTheOldSelfByAnyOfItsNames() {
        let old = FleetMachine(hosts: ["192.168.1.147:7447"], fingerprint: String(repeating: "01", count: 32), name: "draugelis")
        let new = FleetMachine(hosts: ["192.168.1.147:7447"], fingerprint: String(repeating: "02", count: 32), name: "Draugelis")
        let vault = FleetMachine(hosts: ["172.20.40.200:7447"], fingerprint: String(repeating: "03", count: 32), name: "herder-vault-0")
        let oldSelf = FleetMachine(hosts: ["172.20.10.138:7447"], fingerprint: String(repeating: "04", count: 32), name: "MacBookAir")
        let machines = FleetJoin.machines([vault, old, oldSelf, new], known: { _ in nil },
                                          here: MachineRow.names(host: "MacBook-Air.local"))
        #expect(machines.map(\.fingerprint) == [vault, new].map(\.fingerprint))
        let byComputerName = FleetJoin.machines([oldSelf], known: { _ in nil },
                                                here: ["Tomas’s MacBook Air", "MacBook Air"])
        #expect(byComputerName.isEmpty)
        #expect(FleetJoin.plainName("MacBook-Air.local") == "macbookair")
    }

    /// With a WireGuard config imported, the line over the list says how the tunnel does, not
    /// which Wi-Fi to join.
    @Test func withWireGuardTheLineSaysHowTheTunnelDoes() async throws {
        var tunnels: [RemoteOptions.Tunnel] = []
        let join = FleetJoin(FleetLink(person: Self.person, machines: (1...2).map(Self.machine)), known: { _ in nil },
                             check: { _ in throw HerderError.Unreachable(detail: "away") }) { _ in "ok" }
        join.wireGuard.tunnels = { tunnels }
        join.wireGuard.importConfig = { _, _ in
            tunnels = [RemoteOptions.Tunnel(id: "wireguard", name: "WireGuard", endpoint: "88.135.27.77:51820",
                                            allowedIps: ["0.0.0.0/0", "::/0"], up: true)]
        }
        await join.check()
        #expect(join.topLine(device: "Mac")?.text == "This Mac can’t reach your machines. Join the Wi-Fi they’re on, or import your router’s WireGuard config.")
        let retrying = try join.importWireGuard(name: "WireGuard", config: "[Interface]")
        #expect(join.tunnelled)
        await retrying.value
        #expect(join.unreachable(device: "Mac") == nil)
        #expect(join.topLine(device: "Mac")?.text == "WireGuard is on but your router didn’t answer: check the VPN on your router.")
        #expect(join.topLine(device: "Mac")?.tone == .warning)
    }

    /// A machine whose sign-in fails, or whose Face ID was closed, says so on its own row with
    /// Try Again, and signing in goes on to the rest: none is left waiting behind it.
    @Test func aFailedMachineDoesNotStopTheRest() async {
        var cancel = true
        var asked: [String] = []
        let join = FleetJoin(Self.link, known: { _ in nil }, check: Self.reach(down: ["10.0.4.1:7447"])) { machine in
            asked.append(machine.hosts[0])
            if machine.hosts[0] == "10.0.4.3:7447", cancel { throw ASAuthorizationError(.canceled) }
            if machine.hosts[0] == "10.0.4.4:7447", cancel {
                throw HerderError.Rejected(info: ErrorInfo(code: .badRequest, message: "busy"))
            }
            return "ok"
        }
        await join.check()
        await join.run()
        #expect(asked == ["10.0.4.2:7447", "10.0.4.3:7447", "10.0.4.4:7447", "10.0.4.5:7447"])
        #expect(join.rows.map(\.state) == [.unreachable, .signedIn("ok"), .cancelled, .failed("busy"), .signedIn("ok")])
        #expect(join.rows[2].status(device: "Mac", biometry: "Touch ID") == "Touch ID was closed")
        #expect(join.rows[3].status(device: "Mac", biometry: "Touch ID") == "Couldn’t sign in: busy")
        #expect(join.action(for: join.rows[2]) == "Try Again" && join.action(for: join.rows[3]) == "Try Again")

        cancel = false
        asked = []
        await join.signIn(join.rows[2].id)
        await join.signIn(join.rows[3].id)
        #expect(asked == ["10.0.4.3:7447", "10.0.4.4:7447"])
        #expect(join.rows.map(\.state) == [.unreachable, .signedIn("ok"), .signedIn("ok"), .signedIn("ok"), .signedIn("ok")])
    }

    /// Why a machine can't be reached goes by the address it shows, not a route through a hub.
    @Test func saysWhyByHowItsRoutesFailed() {
        func cause(_ hosts: String...) -> FleetJoin.Cause {
            FleetJoin.cause(FleetMachine(hosts: hosts, fingerprint: ""), reason: nil, hubDown: false)
        }
        #expect(cause("100.64.0.1:7447") == .tailscale && cause("box.tail1234.ts.net:7447") == .tailscale)
        #expect(cause("192.168.1.147:7447", "100.71.3.22:7447") == .network, "Tailscale is not its only way")
        #expect(cause("devbox.local") == .network && cause("100.128.0.1:7447") == .anywhere)
        let row = FleetJoin.Row(machine: FleetMachine(hosts: ["10.0.4.2:7447", "hub://h"], fingerprint: ""), state: .unreachable,
                                reason: "10.0.4.2:7447: refused; hub://h: offline")
        #expect(row.why == "refused")
        #expect(FleetJoin.list(["a", "b", "c"]) == "a, b and c")
    }

    /// A fresh device takes the link of a device on four machines: one it gets into, one that
    /// does not know the passkey, one that is down, and one it has already. It gets in where
    /// it can, says why not elsewhere, and leaves the one it has alone.
    @Test(.enabled(if: FakeDaemon.path != nil, "needs HERDER_FAKE_DAEMON"))
    func signsInToTheMachinesThatKnowThePasskey() async throws {
        let mine = try FakeDaemon(name: "devbox")
        let theirs = try FakeDaemon(name: "their-box")
        let added = try FakeDaemon(name: "laptop")
        let passkey = try #require(RecordedPasskey(mine.passkey))
        let profile = temporaryProfile()
        let fleet = Fleet(client: try Client.open(configDir: profile.path, client: "phone"),
                          doneFile: profile.appendingPathComponent("done.json"))
        try await fleet.signIn(to: added)

        // Every fake daemon knows the same recorded passkey: their-box gets one nobody has,
        // which the sharing person's link lists too.
        let strangerId = Data((0..<16).map { _ in UInt8.random(in: 0...255) })
        let stranger = try #require(RecordedPasskey([
            strangerId, P256.Signing.PrivateKey().derRepresentation, Data((0..<16).map { _ in UInt8.random(in: 0...255) }),
        ].map { $0.base64URLEncodedString() }.joined(separator: ".")))
        let owner = try parseFleetLink(link: mine.link).person
        let person = FleetPerson(name: owner.name, passkeys: owner.passkeys + [strangerId.base64URLEncodedString()])
        let down = FleetMachine(hosts: ["127.0.0.1:1"], fingerprint: String(repeating: "ef", count: 32))
        let link = FleetLink(person: person, machines: [
            try parseFleetLink(link: mine.link).machines[0],
            try parseFleetLink(link: theirs.link).machines[0],
            down,
            try parseFleetLink(link: added.link).machines[0],
        ])
        let shared = try #require(pairLink(in: fleetLinkToString(link: link)))
        guard case .fleet(let parsed) = shared else { Issue.record("not a fleet link"); return }
        #expect(parsed.person == person)

        let theirFingerprint = try parseFleetLink(link: theirs.link).machines[0].fingerprint
        let signer = AllowedPasskeys()
        let join = FleetJoin(parsed, known: { fleet.machine(fingerprint: $0)?.name },
                             check: { try await fleet.reach($0) }) {
            signer.passkey = $0.fingerprint == theirFingerprint ? stranger : passkey
            return try await fleet.join($0, as: parsed.person, with: signer)
        }
        #expect(join.person == person)
        #expect(join.title(device: "iPhone") == "Sign in to your 3 machines")
        await join.check()
        // Reached before any passkey is asked; checking saves nothing.
        #expect(join.rows.map(\.state) == [.ready, .ready, .unreachable, .added("laptop")])
        #expect(fleet.client.machines().map(\.name) == ["laptop"])
        await join.run()
        #expect(join.rows[0].state == .signedIn("devbox"))
        guard case .unknownPerson(let owners) = join.rows[1].state else {
            Issue.record("expected their-box not to know the passkey, got \(join.rows[1].state)")
            return
        }
        #expect(!owners.isEmpty)
        #expect(join.rows[2...].map(\.state) == [.unreachable, .added("laptop")])
        #expect(Set(fleet.client.machines().map(\.name)) == ["devbox", "laptop"])
        // Each machine's challenge allowed only the person's passkeys.
        let allowed = person.passkeys.compactMap { Data(base64URL: $0) }
        #expect(signer.allowed == [allowed, allowed])
    }

    /// A link that does not list this device's passkey signs in nowhere: the passkey is not
    /// offered, as Face ID offers none of the person's then.
    @Test(.enabled(if: FakeDaemon.path != nil, "needs HERDER_FAKE_DAEMON"))
    func signsInOnlyWithThePasskeysOfTheLinksPerson() async throws {
        let mine = try FakeDaemon(name: "devbox")
        let passkey = try #require(RecordedPasskey(mine.passkey))
        let profile = temporaryProfile()
        let fleet = Fleet(client: try Client.open(configDir: profile.path, client: "phone"),
                          doneFile: profile.appendingPathComponent("done.json"))
        let link = FleetLink(person: FleetPerson(name: "bob", passkeys: ["Ym9i"]),
                             machines: try parseFleetLink(link: mine.link).machines)
        let join = FleetJoin(link, known: { _ in nil }, check: { try await fleet.reach($0) }) {
            try await fleet.join($0, as: link.person, with: passkey)
        }
        await join.check()
        await join.run()
        #expect(join.rows.map(\.state) == [.failed("this passkey is not one the link allows")])
        #expect(fleet.client.machines().isEmpty)
    }
}

/// Signs with `passkey`, recording the passkeys each assertion allowed.
@MainActor private final class AllowedPasskeys: Authenticator {
    var passkey: Authenticator?
    private(set) var allowed: [[Data]] = []

    func register(name: String, userId: Data, challenge: Data) async throws -> PasskeyRegistration {
        throw HerderError.Local(detail: "not in these tests")
    }

    func assert(challenge: Data, allowing credentials: [Data]) async throws -> PasskeyAssertion {
        allowed.append(credentials)
        guard let passkey else { throw HerderError.Local(detail: "no passkey") }
        return try await passkey.assert(challenge: challenge, allowing: credentials)
    }
}
