import Herder
import SwiftUI

/// Where a machine backs its sessions up, as it answers `get_hub_link`.
enum BackupLink: Equatable {
    /// It is a hub, which machines back up to.
    case hub
    /// It backs up to this hub.
    case linked(LinkedHub)
    /// It backs up nowhere; `localHub` when a hub is installed on its machine, to claim
    /// and link.
    case nowhere(localHub: Bool)
}

extension Fleet {
    /// Longest host name a hub takes as a user name.
    static let maxHubHostName = 64

    /// The paired hubs `hostId` can back up to: connected, and owned by this device's user,
    /// since only an owner may mint a hub's host codes.
    func backupHubs(for hostId: HostId) -> [Machine] {
        let hubs = Set(hubs.map(\.hostId))
        return machines.filter {
            $0.hostId != hostId && hubs.contains($0.hostId) && $0.role == .owner && $0.connection == .connected
        }
    }

    /// The paired hub `link` names, by its fingerprint.
    func pairedHub(_ link: LinkedHub) -> Machine? {
        machines.first { $0.fingerprint.caseInsensitiveCompare(link.fingerprint) == .orderedSame }
    }

    /// Asks `hostId` where it backs up, and keeps the answer in `backupLinks`.
    @discardableResult
    func backupLink(of hostId: HostId) async throws -> BackupLink {
        let client = client
        let answer = try await answered(within: Self.hubLinkTimeout, or: "did not say where it backs up") {
            try await client.send(hostId: hostId, command: .getHubLink)
        }
        guard case .hubLink(let isHub, let hub, _, let localHub) = answer else {
            throw HerderError.Local(detail: "the machine did not say where it backs up")
        }
        let link: BackupLink = isHub ? .hub : hub.map(BackupLink.linked) ?? .nowhere(localHub: localHub)
        backupLinks[hostId] = link
        return link
    }

    /// Links `host` to `hub` from now on, backing it up there or not and fetching secrets from
    /// it or not: a host-only code from the hub, named after the host, handed to the host with
    /// the hub's addresses.
    func link(_ host: Machine, to hub: Machine, backup: Bool, secrets: Bool) async throws {
        let name = String(host.name.trimmingCharacters(in: .whitespaces).prefix(Self.maxHubHostName))
        guard case .hostPairing(let code, _) = try await client.send(
            hostId: hub.hostId, command: .pairHubHost(hostName: name))
        else { throw HerderError.Local(detail: "the hub did not mint a code") }
        _ = try await client.send(
            hostId: host.hostId,
            command: .linkHub(
                addresses: hub.addresses, fingerprint: hub.fingerprint, pairingCode: code,
                backup: backup, secrets: secrets))
    }

    /// The first herder whose machines trust devices with one Face ID for all
    /// (`trust_device` over a batch of challenges); an older one can't join the others.
    nonisolated static let linksWithOneFaceID = "0.29.5"

    /// The machines you own that back up to no hub while a hub of yours is connected, as each
    /// last said (`backupLinks`): claimed before a claim linked them, so your other devices
    /// never get them. Not the hubs.
    var notOnHub: [Machine] {
        machines.filter { machine in
            guard machine.role == .owner, machine.connection == .connected, !machine.isHub,
                  case .nowhere = backupLinks[machine.hostId]
            else { return false }
            return !backupHubs(for: machine.hostId).isEmpty
        }
    }

    /// Whether `machine` runs a herder that takes `linkToHub`.
    nonisolated static func canLink(_ machine: Machine) -> Bool {
        machine.herderVersion.map { !ProviderVersions.version(linksWithOneFaceID, isNewerThan: $0) } ?? false
    }

    /// Puts each of `hosts` on your hub as a claim does now: trusting each device of yours the
    /// hub knows and it does not, then linked to the hub, backing up there and fetching
    /// secrets from it as "Back up here" does, so the hub lists it and those devices join it.
    /// One Face ID signs every trust, first, so a cancelled one changes nothing; the trusts go
    /// before the links, while the challenges are fresh.
    func linkToHub(_ hosts: [HostId], devices: [Directory.Device], people: FleetPeople,
                   sign: PasskeySigner) async throws {
        let hosts = machines.filter { hosts.contains($0.hostId) }
        let trusts = hosts.flatMap { host in
            devices.filter { !$0.current && $0.card != nil && $0.paired[host.hostId] == nil }
                .map { (device: $0, hostId: host.hostId) }
        }
        var failures: [String] = []
        if let assertion = try await people.trustAssertion(for: trusts, sign: sign) {
            failures += await people.trust(trusts, with: assertion, machines: machines)
        }
        for host in hosts {
            do {
                guard let hub = backupHubs(for: host.hostId).first else {
                    throw HerderError.Local(detail: "no hub of yours is connected")
                }
                try await link(host, to: hub, backup: true, secrets: true)
            } catch {
                failures.append("\(host.name): \(describe(error))")
            }
            _ = try? await backupLink(of: host.hostId)
        }
        if !failures.isEmpty { throw HerderError.Local(detail: failures.joined(separator: "\n")) }
    }

    /// Sets whether `hostId` backs up to the hub it is linked to, and fetches secrets from
    /// it, keeping the link.
    func setHubLink(_ hostId: HostId, backup: Bool, secrets: Bool) async throws {
        _ = try await client.send(hostId: hostId, command: .setHubLink(backup: backup, secrets: secrets))
    }

    /// Stops `hostId` backing up to `link`, and unpairs it from that hub when it is paired
    /// here, so the host's key no longer opens it. What the hub holds stays there.
    func stopBackingUp(_ hostId: HostId, from link: LinkedHub) async throws {
        _ = try await client.send(hostId: hostId, command: .unlinkHub)
        if let hub = pairedHub(link), hub.role == .owner {
            _ = try await client.send(hostId: hub.hostId, command: .revokeHubHost(hostId: hostId))
        }
    }

    /// Last batch lag describes the past. Only the live hub can report this link.
    nonisolated static func backupStatus(online: Bool?, enabled: Bool, pending: Int,
                                          replication: HostReplication?, now: Date) -> String {
        guard let online else { return "Hub status unavailable" }
        let link = online ? "Connected to hub" : "Disconnected from hub"
        guard enabled else { return "\(link) · Backup off" }
        if pending == 1 { return "\(link) · 1 session awaiting backup" }
        if pending > 1 { return "\(link) · \(pending) sessions awaiting backup" }
        guard let replication else { return "\(link) · Backup status unavailable" }
        guard let last = replication.lastEventAt.flatMap(Timestamp.date) else {
            return "\(link) · Nothing backed up yet"
        }
        let age = "\(Timestamp.age(last, now: now)) ago"
        let delayed = (replication.lagMs ?? 0) > 60_000 ? " · Last batch delayed" : ""
        return "\(link) · Latest backed-up change \(age)\(delayed)"
    }
}

/// A machine's Backup section: the hub it is linked to and how far that got, its Back up
/// switch, and unlinking; or the ways to get a hub to back up to.
/// It shows where the machine last said it backs up while it asks again.
// screen: backup
struct BackupSection: View {
    let fleet: Fleet
    let machine: Machine
    @Binding var sheet: AppSheet?
    @State private var working = false
    @State private var removal: DestructiveAction?
    @State private var error: String?

    var body: some View {
        let link = fleet.backupLinks[machine.hostId]
        VStack(alignment: .leading, spacing: Space.p8) {
            // A state with nothing to do about it is the group's caption, not a row.
            SettingsList(title: "Backup", caption: link.map(caption) ?? "") {
                switch link {
                case nil:
                    SettingRow(label: "Backup") { ProgressView().controlSize(.small) }
                case .hub:
                    EmptyRow(text: "Other machines back up to this hub")
                case .linked(let hub):
                    linked(hub)
                case .nowhere:
                    HubChoices(fleet: fleet, machine: machine, sheet: $sheet, use: "Back up here", working: working) { hub in
                        run { try await fleet.link(machine, to: hub, backup: true, secrets: true) }
                    }
                }
            }
            if let error { Callout(.danger, title: "Couldn’t change the backup", message: error) }
        }
        .task(id: machine.hostId) { await refresh() }
        .destructiveConfirmation($removal)
    }

    /// What the group's rows leave unsaid: that a machine linked to no hub is not backed up.
    private func caption(_ link: BackupLink) -> String {
        if case .nowhere = link { return "Not backed up: its sessions live only on \(machine.name)." }
        return ""
    }

    /// The hub, how far it got with this machine, Unlink, and the Back up switch. The paired
    /// hub reports how far it got; one not paired here, nothing.
    @ViewBuilder private func linked(_ hub: LinkedHub) -> some View {
        let paired = fleet.pairedHub(hub)
        // How far it got moves with every event the hub takes in: `liveMachines`.
        let live = fleet.liveMachines.first { $0.hostId == paired?.hostId && $0.connection == .connected }
        let online = live?.hosts.first { $0.hostId == machine.hostId }?.online
        let replication = live?.hub?.hosts.first { $0.hostId == machine.hostId }
        // Archived sessions may have expired and moved sessions belong to another machine.
        let held = Set(live?.sessions.filter { $0.hostId == machine.hostId }.map(\.sessionId) ?? [])
        let pending = machine.sessions.filter {
            $0.status != .archived && $0.status != .moved && !held.contains($0.sessionId)
        }.count
        let status = Fleet.backupStatus(online: online, enabled: hub.backup, pending: pending,
                                        replication: replication, now: .now)
        SettingRow(label: paired.map { "Linked to \($0.name)" } ?? "Linked to a hub",
                   hint: paired == nil ? "That hub isn’t on this device" : status) {
            Button("Unlink…") { removal = unlinking(from: hub, named: paired?.name) }
                .buttonStyle(.danger)
                .controlSize(.small)
                .disabled(working)
                .accessibilityIdentifier("hub-unlink")
        }
        RowDivider()
        HubLinkSwitch(fleet: fleet, hostId: machine.hostId, hub: hub, key: \.backup, label: "Back up sessions",
                      hint: "Copies every session to the hub")
            .disabled(working)
    }

    /// Unlinking the machine from `hub`: it stops backing up there and fetching secrets from it.
    func unlinking(from hub: LinkedHub, named name: String?) -> DestructiveAction {
        let hubName = name ?? "its hub"
        var lost: [String] = []
        if hub.backup { lost.append("\(machine.name) stops backing up its sessions to \(hubName).") }
        if hub.secrets { lost.append("Sessions on \(machine.name) stop getting secrets from \(hubName).") }
        return DestructiveAction(
            verb: "Unlink", object: "hub", identity: hubName, scope: .machine(machine.name),
            consequences: lost,
            recovery: "Link it again here. What \(hubName) already holds stays there.") {
            do {
                try await fleet.stopBackingUp(machine.hostId, from: hub)
                await refresh()
                return nil
            } catch {
                return describe(error)
            }
        }
    }

    /// Asks the machine again; a failure shows only while there is nothing known to show.
    private func refresh() async {
        do {
            try await fleet.backupLink(of: machine.hostId)
        } catch where fleet.backupLinks[machine.hostId] == nil {
            self.error = describe(error)
        } catch {}
    }

    private func run(_ action: @escaping () async throws -> Void) {
        working = true
        error = nil
        Task {
            do {
                try await action()
                await refresh()
            } catch {
                self.error = describe(error)
            }
            working = false
        }
    }
}

/// One of a linked machine's switches, Back up or Secrets, set on the machine when flipped;
/// back as the machine has it if that fails.
struct HubLinkSwitch: View {
    let fleet: Fleet
    let hostId: HostId
    let hub: LinkedHub
    let key: WritableKeyPath<LinkedHub, Bool>
    let label: String
    let hint: String
    @State private var saves = Autosave()

    var body: some View {
        SettingRow(label: label, hint: hint, saved: saves["switch"]) {
            Toggle(label, isOn: Binding(get: { hub[keyPath: key] }, set: { flip($0) })).labelsHidden().toggleStyle(.settings)
        }
    }

    private func flip(_ on: Bool) {
        var switched = hub
        switched[keyPath: key] = on
        fleet.backupLinks[hostId] = .linked(switched)
        Task {
            await saves.save("switch") {
                try await fleet.setHubLink(hostId, backup: switched.backup, secrets: switched.secrets)
            }
            if case .failed = saves["switch"] { _ = try? await fleet.backupLink(of: hostId) }
        }
    }
}

/// The ways to give a machine linked to no hub one: each connected hub this device owns,
/// with `use` linking to it, adding a hub you have, and running one on the machine itself
/// with `herder hub install`. The first hub you own is the primary action; with none,
/// running one.
struct HubChoices: View {
    let fleet: Fleet
    let machine: Machine
    @Binding var sheet: AppSheet?
    let use: String
    let working: Bool
    let link: (Machine) -> Void

    static let installCommand = "herder hub install"

    var body: some View {
        let hubs = fleet.backupHubs(for: machine.hostId)
        // Hairlines go between rows only: the group draws its own edges.
        ForEach(Array(hubs.enumerated()), id: \.element.hostId) { index, hub in
            if index > 0 { RowDivider() }
            SettingRow(label: hub.name, hint: "A hub you own") {
                Button(use) { link(hub) }
                    .buttonStyle(HerderButtonStyle(index == 0 ? .primary : .secondary))
                    .controlSize(.small)
                    .disabled(working)
            }
        }
        if hubs.isEmpty {
            SettingRow(label: "Use a hub you have", hint: "Add it to your fleet as its owner") {
                addHub
            }
        }
        RowDivider()
        runHub(primary: hubs.isEmpty)
    }

    private var addHub: some View {
        Button("Add hub…") { sheet = .addMachine(.hasHerder) }.buttonStyle(.secondary).controlSize(.small)
    }

    /// Running a hub on the machine as an Activity job: its step while it runs; the command
    /// to run there by hand when its herder cannot do it. One installed there by hand is
    /// claimed with `herder claim` there, then used as any hub you own.
    @ViewBuilder private func runHub(primary: Bool) -> some View {
        let key = JobKey(hostId: machine.hostId, kind: .hub)
        let progress = fleet.activity[key] == nil ? nil : fleet.progress(key)
        if fleet.backupLinks[machine.hostId] == .nowhere(localHub: true) && progress == nil {
            SettingRow(label: "A hub is installed on \(machine.name)",
                       hint: "Run \(MachineSource.claimCommand) there to own it, then add it") {
                addHub
            }
        } else {
            SettingRow(label: "Run a hub on \(machine.name)",
                       hint: progress.map { $0.detail(machine: machine.name, before: nil) }
                           ?? "It runs beside herder there, and you own it") {
                if let progress, !progress.finished {
                    JobBadge(progress: progress)
                } else {
                    Button("Run hub here") { fleet.setUpHub(on: machine.hostId) }
                        .buttonStyle(HerderButtonStyle(primary ? .primary : .secondary))
                        .controlSize(.small)
                        .disabled(working)
                        .accessibilityIdentifier("run-hub")
                }
            }
        }
        if progress == .needsNewerHerder {
            HubInstallCommand()
                .padding(.horizontal, Theme.cellPadding)
                .padding(.bottom, Space.p12)
            RowDivider()
            SettingRow(label: "Then add the hub to your fleet", hint: "With the link it prints") {
                addHub
            }
        }
    }
}

/// `herder hub install`, to copy and run on a machine whose herder cannot install a hub
/// from here; it prints the link that makes you its owner.
struct HubInstallCommand: View {
    var body: some View {
        HStack(spacing: Space.p8) {
            Text(HubChoices.installCommand).font(Theme.mono).foregroundStyle(Theme.text)
                .textSelection(.enabled)
                .lineLimit(1)
            Spacer(minLength: 0)
            IconButton(symbol: "doc.on.doc", help: "Copy") { Clipboard.string = HubChoices.installCommand }
                .controlSize(.small)
        }
        .padding(.leading, Space.p12)
        .padding(.trailing, Space.p4)
        .frame(minHeight: ControlHeight.md)
        .surface(radius: Radius.md, fill: Theme.raised)
    }
}
