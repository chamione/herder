import Herder
import SwiftUI

/// Which of a hub's machines are marked 24/7 (`docs/specs/personal-agent.md`, Decided in
/// P39.14). A machine tells only its owners how it takes hub work (`get_hub_work`), so this
/// asks each machine of the hub that this device owns and is connected to; the others go
/// unsaid.
@MainActor @Observable
final class AlwaysOnMachines {
    typealias Ask = @MainActor (HostId) async throws -> CommandResult

    private let ask: Ask
    /// Whether each machine asked is marked; one that didn't answer is left out.
    private(set) var marked: [HostId: Bool] = [:]
    /// Whether every machine was asked once.
    private(set) var asked = false

    init(ask: @escaping Ask) {
        self.ask = ask
    }

    /// Asks through `fleet`.
    convenience init(fleet: Fleet) {
        let client = fleet.client
        self.init { try await client.send(hostId: $0, command: .getHubWork) }
    }

    /// The machines of `hub` this device can ask: its own, connected, that the hub lists.
    static func askable(_ hub: Machine, in machines: [Machine]) -> [Machine] {
        machines.filter { machine in
            machine.role == .owner && machine.connection == .connected && !machine.isHub
                && hub.hosts.contains { $0.hostId == machine.hostId }
        }
    }

    /// Asks each of `hosts` again, one after the other: a hub has few machines.
    func reload(_ hosts: [HostId]) async {
        var found: [HostId: Bool] = [:]
        for host in hosts {
            if case .hubWork(let settings)? = try? await ask(host) {
                found[host] = settings.alwaysOn
            }
        }
        marked = found
        asked = true
    }
}

/// A hub's machines marked 24/7, each opening its page: where the hub runs personal agents and
/// scheduled jobs. Shown on the Personal agent and Scheduled jobs pages; a machine is marked on
/// its own page, in Hub work.
// screen: always-on-machines
struct AlwaysOnSection: View {
    let fleet: Fleet
    let hub: Machine
    let caption: String
    @State private var machines: AlwaysOnMachines
    @Environment(\.pages) private var pages

    init(fleet: Fleet, hub: Machine, caption: String) {
        self.init(fleet: fleet, hub: hub, caption: caption, machines: AlwaysOnMachines(fleet: fleet))
    }

    /// The section over `machines`, for tests.
    init(fleet: Fleet, hub: Machine, caption: String, machines: AlwaysOnMachines) {
        self.fleet = fleet
        self.hub = hub
        self.caption = caption
        _machines = State(initialValue: machines)
    }

    static let title = "24/7 machines"
    static let membersOnly = "Only a machine’s owners see whether it is marked 24/7."
    static let noneMarked = "No machine of yours is marked 24/7. Mark one in Hub work, on its page."

    var body: some View {
        let askable = AlwaysOnMachines.askable(hub, in: fleet.machines)
        let marked = askable.filter { machines.marked[$0.hostId] == true }
        SettingsList(title: Self.title, caption: caption) {
            if askable.isEmpty {
                EmptyRow(text: Self.membersOnly)
            } else if !machines.asked {
                ProgressView().controlSize(.small).frame(maxWidth: .infinity, minHeight: Theme.rowHeight)
            } else if marked.isEmpty {
                EmptyRow(text: Self.noneMarked)
            }
            ForEach(Array(marked.enumerated()), id: \.element.hostId) { index, machine in
                if index > 0 { RowDivider() }
                let online = hub.hosts.first { $0.hostId == machine.hostId }?.online ?? false
                DataRow(title: machine.name, subtitle: online ? "Online" : "Offline",
                        open: { pages.open(.machine(machine.hostId)) }) {
                    EmptyView()
                }
                .subtitleDot(online ? .success : .neutral)
                .accessibilityIdentifier("always-on-\(machine.hostId)")
            }
        }
        .task(id: askable.map(\.hostId)) { await machines.reload(askable.map(\.hostId)) }
    }
}
