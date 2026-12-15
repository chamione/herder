import Foundation
import Herder

/// A machine of yours this device is not signed in to: one a hub you are on lists, or one
/// signing in from a fleet link left. Each shows on the Machines list with Sign In, and why the
/// last try failed, so no machine is left out without a word.
struct UnsignedMachine: Identifiable, Equatable {
    let machine: FleetMachine
    /// The hub that lists it, which it is reached through; nil for one a link left.
    let hub: HostId?
    var id: String { machine.fingerprint }
    var name: String { FleetJoin.name(machine) }

    /// The machines to sign in to: those a hub on this device lists, with their addresses and
    /// the route through that hub, then those a link left (`UnsignedMachines.left`), each once,
    /// without one this device has.
    static func listed(_ machines: [Machine], left: [FleetMachine]) -> [UnsignedMachine] {
        let fingerprints = Set(machines.map(\.fingerprint))
        let hostIds = Set(machines.map(\.hostId))
        var seen: Set<String> = []
        var listed: [UnsignedMachine] = []
        for hub in machines where hub.isHub {
            for host in hub.hosts {
                guard let fingerprint = host.fingerprint, !hostIds.contains(host.hostId),
                      !fingerprints.contains(fingerprint), seen.insert(fingerprint).inserted
                else { continue }
                let machine = FleetMachine(hosts: host.addresses + ["\(MachineRow.hubRoute)\(hub.hostId)"],
                                           fingerprint: fingerprint, name: host.hostName, hostId: host.hostId,
                                           pass: nil)
                listed.append(UnsignedMachine(machine: machine, hub: hub.hostId))
            }
        }
        for machine in left where !fingerprints.contains(machine.fingerprint)
            && !(machine.hostId.map(hostIds.contains) ?? false) && seen.insert(machine.fingerprint).inserted {
            listed.append(UnsignedMachine(machine: machine, hub: nil))
        }
        return listed
    }
}

/// The machines signing in from a fleet link left, kept until this device is on them, and the
/// person who shared them, whose passkeys sign in.
enum UnsignedMachines {
    static let key = "fleet.unsigned"

    /// What was left, as a fleet link; nil when nothing is.
    static func load(_ defaults: UserDefaults = .standard) -> FleetLink? {
        defaults.string(forKey: key).flatMap { try? parseFleetLink(link: $0) }
    }

    static var left: [FleetMachine] { load()?.machines ?? [] }

    /// Who signs in: the person of the link that left them, else anyone's passkey.
    static var person: FleetPerson { load()?.person ?? FleetPerson(name: "", passkeys: []) }

    /// Keeps `machines` of `person`'s link, which this device is not on yet, with those kept
    /// before but `signedIn`, the fingerprints of those it is on now.
    static func keep(_ machines: [FleetMachine], of person: FleetPerson, signedIn: Set<String>,
                     _ defaults: UserDefaults = .standard) {
        var kept = (load(defaults)?.machines ?? []).filter { !signedIn.contains($0.fingerprint) }
        for machine in machines where !kept.contains(where: { $0.fingerprint == machine.fingerprint }) {
            kept.append(machine)
        }
        kept.removeAll { signedIn.contains($0.fingerprint) }
        if kept.isEmpty {
            defaults.removeObject(forKey: key)
        } else {
            defaults.set(fleetLinkToString(link: FleetLink(person: person, machines: kept)), forKey: key)
        }
    }

    static let reasonsKey = "fleet.unsigned.reasons"

    /// Why signing in to each machine left failed, in words, by fingerprint.
    static func reasons(_ defaults: UserDefaults = .standard) -> [String: String] {
        defaults.dictionary(forKey: reasonsKey) as? [String: String] ?? [:]
    }

    /// Notes why signing in to the machines `reasons` names failed; a fingerprint mapped to
    /// nil is forgotten.
    static func note(_ reasons: [String: String?], _ defaults: UserDefaults = .standard) {
        var kept = Self.reasons(defaults)
        for (fingerprint, reason) in reasons { kept[fingerprint] = reason }
        defaults.set(kept, forKey: reasonsKey)
    }

    /// Forgets the machine with `fingerprint`, once this device is on it.
    static func signedIn(_ fingerprint: String, _ defaults: UserDefaults = .standard) {
        note([fingerprint: String?.none], defaults)
        guard let link = load(defaults) else { return }
        keep([], of: link.person, signedIn: [fingerprint], defaults)
    }
}

extension FleetJoin {
    /// The machines still to sign in to, which the Machines list shows once the sheet closes.
    var unsigned: [FleetMachine] { rows.filter(\.state.pending).map(\.machine) }

    /// The machines this device is on now, by fingerprint.
    var onDevice: Set<String> {
        Set(rows.filter { !$0.state.pending }.map(\.machine.fingerprint))
    }

    /// Keeps what is left for the Machines list.
    func keepUnsigned(_ defaults: UserDefaults = .standard) {
        UnsignedMachines.keep(unsigned, of: person, signedIn: onDevice, defaults)
    }
}
