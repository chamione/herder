import Herder
import SwiftUI

/// A machine's hub work, for its owners: whether it is marked 24/7, so its hub runs scheduled
/// jobs and personal agents on it, and the most that work may do there. A change goes to the
/// machine, which writes it to its config and tells its hub at once; on a refusal, this goes
/// back to what the machine has.
@MainActor @Observable
final class MachineHubWork {
    typealias Send = @MainActor (CommandBody) async throws -> CommandResult

    private let send: Send
    private(set) var settings: Load<HubWorkSettings> = .asking

    init(send: @escaping Send) {
        self.send = send
    }

    /// The hub work of `hostId`, sent through `fleet`.
    convenience init(fleet: Fleet, hostId: HostId) {
        let client = fleet.client
        self.init { try await client.send(hostId: hostId, command: $0) }
    }

    /// Asks the machine how it takes hub work; a failure shows only while nothing is known.
    func reload() async {
        do {
            settings = .loaded(try await answer(.getHubWork))
        } catch {
            if case .loaded = settings { return }
            settings = .failed(describe(error))
        }
    }

    /// Has the machine take `new`, showing it at once; on a refusal, back to what it has.
    func apply(_ new: HubWorkSettings) async throws {
        let before = settings
        settings = .loaded(new)
        do {
            settings = .loaded(try await answer(.setHubWork(settings: new)))
        } catch {
            settings = before
            await reload()
            throw error
        }
    }

    private func answer(_ command: CommandBody) async throws -> HubWorkSettings {
        guard case .hubWork(let settings) = try await send(command) else {
            throw HerderError.Local(detail: "the machine did not say how it takes hub work")
        }
        return settings
    }
}

/// A machine's Hub work: its 24/7 mark and the highest permission for it, each set on the
/// machine when changed. Owners only: a machine tells only its owners how it takes hub work.
// screen: machine-hub-work
struct HubWorkSection: View {
    let machine: Machine
    @State private var work: MachineHubWork
    @State private var saves = Autosave()

    static let caption = "Scheduled jobs and agents’ work your hub sends to this machine."
    static let alwaysOnHint = "On around the clock: runs scheduled jobs and personal agents"
    static let modes: [PermissionMode] = [.readOnly, .ask, .autoEdit, .fullAccess]

    init(fleet: Fleet, machine: Machine) {
        self.init(machine: machine, work: MachineHubWork(fleet: fleet, hostId: machine.hostId))
    }

    init(machine: Machine, work: MachineHubWork) {
        self.machine = machine
        _work = State(initialValue: work)
    }

    var body: some View {
        SettingsList(title: "Hub work", caption: Self.caption) {
            switch work.settings {
            case .asking:
                SettingRow(label: "24/7") { ProgressView().controlSize(.small) }
            case .failed(let message):
                Callout(.danger, title: "Couldn’t read the hub work", message: message)
            case .loaded(let settings):
                SettingRow(label: "24/7", hint: Self.alwaysOnHint, saved: saves["always-on"]) {
                    Toggle("24/7", isOn: Binding(get: { settings.alwaysOn }, set: { on in
                        var changed = settings
                        changed.alwaysOn = on
                        apply(changed, row: "always-on")
                    }))
                    .labelsHidden().toggleStyle(.settings)
                }
                .accessibilityIdentifier("hub-work-always-on")
                RowDivider()
                SettingRow(label: "Highest permission for hub work", hint: "Hub work never runs with more",
                           saved: saves["permission"]) {
                    ValueMenu(title: "Highest permission for hub work", selection: Binding(get: { settings.maxPermission }, set: { mode in
                        var changed = settings
                        changed.maxPermission = mode
                        apply(changed, row: "permission")
                    }), label: settings.maxPermission.label) {
                        ForEach(Self.modes, id: \.self) { Text($0.label).tag($0) }
                    }
                }
                .accessibilityIdentifier("hub-work-permission")
            }
        }
        .task(id: machine.hostId) { await work.reload() }
    }

    private func apply(_ settings: HubWorkSettings, row: String) {
        Task { await saves.save(row) { try await work.apply(settings) } }
    }
}
