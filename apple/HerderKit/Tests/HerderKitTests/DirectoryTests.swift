import Foundation
import Herder
@testable import HerderKit
import Testing

@MainActor
struct DirectoryTests {
    private let now = Timestamp.date("2026-10-29T12:00:00Z")!

    @Test func eachPersonGetsTheMockupsRoleAndScope() {
        let directory = Directory.demo(now: now)
        let rows = directory.everyone.map { ($0.name, directory.fleetRole($0).title, directory.scope($0)) }
        #expect(rows.map(\.0) == ["Tomas", "Sam", "Kim"])
        #expect(rows.map(\.1) == ["Owner", "Member", "Custom"])
        #expect(rows.map(\.2) == ["Owner of every machine", "All machines", "Owner on draugelis · member elsewhere"])
        #expect(directory.status == "3 people · 5 machines")
    }

    @Test func aNarrowerMemberIsCustom() {
        var directory = Directory.demo(now: now)
        directory.teammates[0].roles["mac"] = nil
        #expect(directory.fleetRole(directory.teammates[0]) == .custom)
        #expect(directory.scope(directory.teammates[0]) == "Member on trash-can-01 and draugelis")
        directory.teammates[0].roles = [:]
        #expect(directory.scope(directory.teammates[0]) == "No machines yet")
    }

    @Test func gridCellsAreEachPersonsRoleOnEachMachine() {
        let directory = Directory.demo(now: now)
        let kim = directory.teammates[1]
        #expect(directory.columns.map { kim.roles[$0.id] } == [.member, .member, .owner, nil, .owner])
    }

    @Test func devicesSayWhenTheySignedIn() {
        let directory = Directory.demo(now: now)
        #expect(directory.devices.map(\.title) == ["This Mac", "iPhone", "Terminal on trash-can-01"])
        let oct27 = Timestamp.date("2026-10-27T10:00:00Z")!.formatted(.dateTime.month(.abbreviated).day())
        #expect(directory.devices.map { $0.seen(now: now) } == ["today", "2 hours ago", oct27])
    }
}

func person(_ id: String, _ name: String, _ role: Role, passkey: Bool = true, devices: [UserDevice] = []) -> PersonInfo {
    PersonInfo(personId: id, name: name, role: role,
               passkeys: passkey ? [PasskeyKey(credentialId: "cred-\(id)", publicKey: "{}")] : [], devices: devices)
}

@MainActor
struct FleetPeopleTests {
    nonisolated static let mac = FleetPeople.thisClient + "/0.17.0"
    nonisolated static let people: [HostId: [PersonInfo]] = [
        "devbox": [
            person("p-tomas", "Tomas", .owner, devices: [PeopleTests.device("d1", mac, online: true)]),
            person("p-sam", "Sam", .member, devices: [PeopleTests.device("d2", mac, online: true)]),
        ],
        "laptop": [
            person("p-pat", "Pat", .owner),
            person("p-tomas", "Tomas", .member, devices: [
                PeopleTests.device("d3", mac, online: true),
                PeopleTests.device("d4", "herder-ios/0.17.0", lastSeen: "2026-10-29T09:00:00Z"),
            ]),
        ],
    ]

    let machines = [machine("devbox", name: "devbox", sessions: [], personId: "p-tomas"),
                    machine("laptop", name: "laptop", sessions: [], role: .member, personId: "p-tomas")]

    private func model() -> (FleetPeople, () -> [CommandBody]) {
        var sent: [CommandBody] = []
        let people = FleetPeople { hostId, command in
            switch command {
            case .listPeople: return .people(people: Self.people[hostId] ?? [])
            case .passkeyChallenge:
                return .passkeyChallenge(challenge: PasskeyChallenge(rpId: "herder.sh", challenge: "c-\(hostId)",
                                                                     expiresAt: "2026-10-29T12:01:00Z"),
                                         registration: nil)
            case .invite(let role, _):
                sent.append(command)
                return .invite(invite: "tok", role: role, fingerprint: "ab12", addresses: ["devbox.lan:7447"],
                               expiresAt: "2026-10-29T12:10:00Z")
            default:
                sent.append(command)
                return .applied
            }
        }
        return (people, { sent })
    }

    /// Signs as the challenge's machine, so each command shows which challenge it carries.
    private let sign: PasskeySigner = { challenge in
        PasskeyAssertion(id: "cred", rawId: "cred", response: AssertionResponse(
            clientDataJson: challenge.challenge, authenticatorData: "", signature: "", userHandle: nil), kind: "public-key")
    }

    private func assertion(_ host: String) async throws -> PasskeyAssertion {
        try await sign(PasskeyChallenge(rpId: "herder.sh", challenge: "c-\(host)", expiresAt: ""))
    }

    /// A switch on You › Devices turns a device off on one machine: it is signed out there
    /// alone, with that machine's own challenge.
    @Test func turningAMachineOffSignsTheDeviceOutThereOnly() async throws {
        let (people, sent) = model()
        let phone = Directory.Device(id: "herder-ios", kind: .phone, paired: ["devbox": ["d4"], "laptop": ["d5", "d6"]])
        try await people.signOut(phone, of: ["laptop"], machines: machines, sign: sign)
        #expect(sent() == [.revokeDevice(deviceId: "d5", assertion: try await assertion("laptop")),
                           .revokeDevice(deviceId: "d6", assertion: try await assertion("laptop"))])
    }

    /// Your devices are told apart by the name their app gives them: two Macs are two rows,
    /// each with its own machines, and this one is the one named as this device.
    @Test func eachOfYourMacsIsItsOwnDevice() {
        let studio = FleetPeople.thisClient + "/0.29.0 (Studio)"
        let laptop = FleetPeople.thisClient + "/0.29.0 (Tomas’s MacBook Pro)"
        let people: [HostId: [PersonInfo]] = [
            "devbox": [person("p-tomas", "Tomas", .owner, devices: [PeopleTests.device("d1", studio),
                                                                     PeopleTests.device("d2", laptop)])],
            "laptop": [person("p-tomas", "Tomas", .owner, devices: [PeopleTests.device("d3", laptop)])],
        ]
        let columns = ["devbox", "laptop"].map { Directory.Column(id: $0, name: $0) }
        let directory = Directory.merging(people, columns: columns, me: "p-tomas", thisClient: FleetPeople.thisClient + "/",
                                          thisName: "Tomas’s MacBook Pro")
        #expect(directory.devices.map(\.name) == ["Studio", "Tomas’s MacBook Pro"])
        #expect(directory.devices.map(\.current) == [false, true])
        #expect(directory.devices.map(\.title) == ["Studio", "This Mac"])
        #expect(directory.devices[0].paired == ["devbox": ["d1"]])
        #expect(directory.devices[1].paired == ["devbox": ["d2"], "laptop": ["d3"]])

        // A Mac that connected only before apps named their devices is still this one.
        let unnamed = Directory.merging(["devbox": [person("p-tomas", "Tomas", .owner, devices: [PeopleTests.device("d1", Self.mac)])]],
                                        columns: [columns[0]], me: "p-tomas", thisClient: FleetPeople.thisClient + "/",
                                        thisName: "Tomas’s MacBook Pro")
        #expect(unnamed.devices.map(\.current) == [true])
    }

    @Test func anAppsClientNamesItsDevice() {
        #expect(Directory.clientName("herder-macos/0.29.0", device: "Tomas’s MacBook Pro (2)") == "herder-macos/0.29.0 (Tomas’s MacBook Pro 2)")
        #expect(Directory.deviceName(of: "herder-macos/0.29.0 (Tomas’s MacBook Pro 2)") == "Tomas’s MacBook Pro 2")
        #expect(Directory.deviceName(of: "herder-ios/0.17.0") == nil)
        #expect(Directory.clientName("herder-ios/0.29.0", device: " ") == "herder-ios/0.29.0")
    }

    @Test func youAreThePersonTheMachinesSayThisDeviceActsFor() {
        #expect(FleetPeople.me(machines) == "p-tomas")
        // Sam's Mac is online on devbox as this app's client too; only the machine knows who is who.
        let sam = [machine("devbox", name: "devbox", sessions: [], role: .member, personId: "p-sam"),
                   machine("old", name: "old", sessions: [], personId: nil)]
        #expect(FleetPeople.me(sam) == "p-sam")
        #expect(FleetPeople.me([machine("old", name: "old", sessions: [])]) == nil)
    }

    @Test func theDirectoryHasOnePersonPerPersonIdAndAColumnPerMachine() async throws {
        let (people, _) = model()
        await people.reload(machines)
        let directory = try #require(people.directory(machines, localNames: []))
        #expect(directory.columns.map(\.name) == ["devbox", "laptop"])
        #expect(directory.me.name == "Tomas")
        #expect(directory.me.roles == ["devbox": .owner, "laptop": .member])
        #expect(directory.passkey == .stored(in: nil))
        #expect(directory.teammates.map(\.name) == ["Sam", "Pat"])
        #expect(directory.devices.map(\.title) == ["This Mac", "iPhone"])
        #expect(directory.devices[0].paired == ["devbox": ["d1"], "laptop": ["d3"]])
        #expect(directory.only("devbox").teammates.map(\.name) == ["Sam"])
    }

    @Test func hubColumnsAreNamedApartFromTheirMachines() async throws {
        let box = [FleetHost(hostId: "trash", hostName: "trash-can-01", online: true, lastSeen: "")]
        var mac = machine("mac", name: "tomas-mbp", sessions: [], personId: "p-tomas")
        mac.address = "127.0.0.1:7447"
        let fleet = [mac,
                     machine("trash", name: "trash-can-01", sessions: [], personId: "p-tomas"),
                     machine("draugelis", name: "draugelis", sessions: [], personId: "p-tomas"),
                     machine("hub-0", name: "herder-hub-0", sessions: [], hosts: box, personId: "p-tomas"),
                     machine("draugelis-hub", name: "draugelis", sessions: [], hosts: box, personId: "p-tomas")]
        let people = FleetPeople { _, _ in .people(people: [person("p-tomas", "Tomas", .owner)]) }
        await people.reload(fleet)
        let names = try #require(people.directory(fleet, localNames: ["127.0.0.1"])).columns.map(\.name)
        #expect(names == ["this Mac", "trash-can-01", "draugelis", "herder-hub-0 · Hub", "draugelis · Hub"])
        #expect(Set(names).count == 5, "no two columns share a name")
    }

    @Test func aRoleChangeCarriesEachMachinesOwnChallengeAndIntroducesNewcomers() async throws {
        let (people, sent) = model()
        await people.reload(machines)
        let directory = try #require(people.directory(machines, localNames: []))
        let sam = directory.teammates[0]
        try await people.setRole(.member, of: sam, on: directory.columns, machines: machines, sign: sign)
        let card = PersonCard(name: "Sam", passkeys: [PasskeyKey(credentialId: "cred-p-sam", publicKey: "{}")])
        // devbox has Sam as a member already; laptop learns who Sam is.
        #expect(sent() == [.setPersonRole(personId: "p-sam", role: .member, person: card, assertion: try await assertion("laptop"))])
        try await people.setRole(nil, of: sam, on: directory.columns, machines: machines, sign: sign)
        #expect(sent().last == .revokePerson(personId: "p-sam", assertion: try await assertion("devbox")))
    }

    @Test func anInviteNamesTheMachineAndItsToken() async throws {
        let (people, _) = model()
        let invite = try await people.invite(.owner, on: "devbox", name: "devbox", sign: sign)
        #expect(invite.role == .owner)
        #expect(invite.machine == InviteLink.Machine(hosts: ["devbox.lan:7447"], fingerprint: "ab12", invite: "tok", name: "devbox"))
        #expect(invite.expiresAt == Timestamp.date("2026-10-29T12:10:00Z"))
    }

    @Test func itsMeFoldsADuplicateWithOneAssertionByItsPasskeyOnEveryMachineYouOwn() async throws {
        // "Mobile User", the iPhone's own passkey, is a second owner of devbox and of hub.
        let duplicate = person("p-mobile", "Mobile User", .owner)
        let listed: [HostId: [PersonInfo]] = [
            "devbox": Self.people["devbox"]! + [duplicate],
            "laptop": Self.people["laptop"]!,
            "hub": [person("p-tomas", "Tomas", .owner), duplicate],
        ]
        let fleet = machines + [machine("hub", name: "hub", sessions: [], personId: "p-tomas")]
        var sent: [(HostId, CommandBody)] = []
        let people = FleetPeople { hostId, command in
            switch command {
            case .listPeople: return .people(people: listed[hostId] ?? [])
            case .passkeyChallenge:
                let challenge = Data(hostId.utf8).base64URLEncodedString()
                return .passkeyChallenge(challenge: PasskeyChallenge(rpId: "herder.sh", challenge: challenge,
                                                                     expiresAt: "2026-10-29T12:01:00Z"),
                                         registration: nil)
            default:
                sent.append((hostId, command))
                return .applied
            }
        }
        await people.reload(fleet)
        let directory = try #require(people.directory(fleet, localNames: []))
        let mobile = try #require(directory.teammates.first { $0.id == "p-mobile" })
        var signed: [String] = []
        let byTheirs: PasskeySigner = { challenge in
            signed.append(challenge.challenge)
            return PasskeyAssertion(id: "cred-p-mobile", rawId: "cred-p-mobile", response: AssertionResponse(
                clientDataJson: challenge.challenge, authenticatorData: "", signature: "", userHandle: nil),
                kind: "public-key")
        }

        // Your own passkey proves nothing about them: nothing is sent.
        await #expect(throws: HerderError.self) {
            try await people.itsMe(mobile, me: directory.me.id, machines: fleet, sign: sign)
        }
        #expect(sent.isEmpty)

        try await people.itsMe(mobile, me: directory.me.id, machines: fleet, sign: byTheirs)
        // One Face ID over devbox's and hub's challenges, one after the other.
        #expect(signed.last == Data("devboxhub".utf8).base64URLEncodedString())
        #expect(sent.map(\.0) == ["devbox", "hub"])
        #expect(sent.allSatisfy {
            if case .mergePerson(let from, let assertion) = $0.1 {
                from == "p-mobile" && assertion.id == "cred-p-mobile"
            } else {
                false
            }
        })
        // Pat owns only laptop, which does not know Sam.
        let sam = directory.teammates[0]
        await #expect(throws: HerderError.self) {
            try await people.itsMe(sam, me: "p-pat", machines: fleet, sign: byTheirs)
        }
    }

    @Test func withoutAPasskeyNothingIsSent() async throws {
        let (people, sent) = model()
        await people.reload(machines)
        let directory = try #require(people.directory(machines, localNames: []))
        await #expect(throws: HerderError.self) {
            try await people.setRole(.owner, of: directory.teammates[0], on: directory.columns, machines: machines,
                                     sign: { _ in throw HerderError.Local(detail: "no passkey") })
        }
        #expect(sent().isEmpty)
    }
}
