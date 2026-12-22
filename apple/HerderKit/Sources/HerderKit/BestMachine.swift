import Foundation
import Herder

/// A new session on the best machine (`docs/specs/personal-agent.md`, It runs on the best
/// machine): a project's draft leaves the machine to its hub, by default while one is connected.
/// The hub picks one of your machines marked 24/7, or any of yours while none is, with the
/// project cloned and an account of the provider with room, and creates the session there as you.
/// The draft follows the request in the hub's `placements`, which the client keeps on the
/// hub's `Machine`, until it is placed.
enum BestMachine {
    /// The machine menu's option for it; no host id is ever this.
    static let optionId = "herder.best-machine"
    /// What the machine menu says under it: where the hub puts it.
    static let detail = "On your 24/7 machines"

    /// The connected hub that places sessions; the first, with several.
    static func hub(in machines: [Machine]) -> Machine? {
        machines.first { !$0.hosts.isEmpty && $0.connection == .connected }
    }

    /// Your own request for a session in `projectId`, still waiting or starting, as your hub
    /// lists it: the draft shows it again when it opens.
    static func pending(for projectId: String?, in machines: [Machine]) -> Placement? {
        guard let projectId, let hub = hub(in: machines) else { return nil }
        return hub.placements.first { placement in
            guard placement.projectId == projectId, placement.personId == hub.personId else { return false }
            if case .placed = placement.state { return false }
            return true
        }
    }

    /// `placement` as the hub's `placements` last said, else as it was.
    static func latest(_ placement: Placement, in machines: [Machine]) -> Placement {
        hub(in: machines)?.placements.first { $0.placementId == placement.placementId } ?? placement
    }

    /// The session, once placed: on its machine when this device is paired with it, else
    /// through the hub, which lists every host's sessions.
    static func session(of placement: Placement, in machines: [Machine]) -> SessionKey? {
        guard case .placed(let hostId, let sessionId) = placement.state else { return nil }
        let through = machines.contains { $0.hostId == hostId } ? hostId : hub(in: machines)?.hostId ?? hostId
        return SessionKey(hostId: through, sessionId: sessionId)
    }

    /// What the draft says while it waits for its session, and whether it can still be
    /// cancelled: only a request still waiting can.
    static func status(of placement: Placement?, in machines: [Machine]) -> (text: String, waiting: Bool) {
        switch placement?.state {
        case nil: ("Finding the best machine…", false)
        case .waiting(_, let message): ("Waiting: \(message)", true)
        case .starting(let hostId), .placed(let hostId, _):
            ("Starting a session on \(name(of: hostId, in: machines))…", false)
        }
    }

    /// A machine's name: a paired one's, else as a hub lists it, else its id.
    static func name(of hostId: HostId, in machines: [Machine]) -> String {
        machines.first { $0.hostId == hostId }?.name
            ?? machines.lazy.flatMap(\.hosts).first { $0.hostId == hostId }?.hostName
            ?? hostId
    }
}

extension Fleet {
    /// Asks `hub` for a session on the best machine; the request as it stands at once.
    func place(_ spec: PlacementSpec, on hub: HostId) async throws -> Placement {
        guard case .placement(let placement) = try await client.send(hostId: hub, command: .placeSession(spec: spec)) else {
            throw HerderError.Local(detail: "the hub did not take the request")
        }
        return placement
    }

    /// Stops `hub` waiting for a machine for the request `id`.
    func cancelPlacement(_ id: PlacementId, on hub: HostId) async throws {
        _ = try await client.send(hostId: hub, command: .cancelPlacement(placementId: id))
    }
}
