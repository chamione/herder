import Foundation
import Herder
import SwiftUI

/// How this device reaches a machine, as Hub says it: quietly, as a laptop asleep is expected.
/// With a hub, the route through it is the normal one and an address of the machine's own only
/// a shortcut when it answers: a machine is flagged only when the hub route itself fails.
enum MachineReach: Hashable {
    /// Connected, at one of the machine's addresses, over the route of that name
    /// (`MachineRoute.name`: "Tailscale", "Local network").
    case direct(String)
    /// Connected through the hub of that name, as no address of its own answered.
    case through(String)
    /// Not connected yet, through the hub of that name, which hears from it or is still
    /// connecting itself: its own addresses failing says nothing.
    case toward(String)
    case connecting
    /// Not connected here, while its hub hears from it: it is up, on a network this device is
    /// not on.
    case elsewhere
    case offline
    /// The route through its hub failed: why, as said to the user.
    case hubFailed(String)

    /// `route` is the connection's, when it has one.
    init(_ connection: ConnectionState, heardByHub: Bool, route: MachineRoute? = nil) {
        switch connection {
        case .connected:
            if case .hub(let hub) = route?.kind { self = .through(hub) } else { self = .direct(route?.name ?? "Connected") }
        case .connecting: self = .connecting
        case .disconnected: self = heardByHub ? .elsewhere : .offline
        }
    }

    /// How `machine` is reached among `machines`: through its hub, when it is linked to one,
    /// until that route fails.
    init(_ machine: Machine, among machines: [Machine], heardByHub: Bool) {
        if machine.connection != .connected, let hub = HubRoute(machine, among: machines) {
            self = hub.reach(machine)
        } else {
            self = MachineReach(machine.connection, heardByHub: heardByHub, route: MachineRoute(machine, among: machines))
        }
    }

    var label: String {
        switch self {
        case .direct(let route): route
        case .through(let hub), .toward(let hub): "Through \(hub)"
        case .connecting: "Connecting…"
        case .elsewhere: "On another network"
        case .offline: "Offline"
        case .hubFailed(let why): why
        }
    }
}

/// The route to a machine through the hub it is linked to: the `hub://<hub id>` among its
/// addresses, which client-core adds while the hub relays it.
struct HubRoute {
    let address: String
    let name: String
    /// The hub as this device has it; `nil` while this device is not signed in to it.
    let hub: Machine?

    init?(_ machine: Machine, among machines: [Machine]) {
        guard let address = machine.addresses.first(where: { $0.hasPrefix(MachineRow.hubRoute) }) else { return nil }
        let id = String(address.dropFirst(MachineRow.hubRoute.count))
        self.address = address
        hub = machines.first { $0.hostId == id }
        name = hub?.name ?? "your hub"
    }

    /// How `machine`, not connected, stands on this route: on its way while the hub hears from
    /// it or is connecting itself, offline when the hub does not hear from it, and flagged,
    /// saying why, when the hub or its route to the machine fails. How its own addresses
    /// failed is left out: they are a shortcut.
    func reach(_ machine: Machine) -> MachineReach {
        guard let hub else { return .hubFailed("Sign in to your hub first") }
        switch hub.connection {
        case .connecting: return .toward(name)
        case .disconnected: return .hubFailed("Can’t reach \(name)")
        case .connected: break
        }
        guard hub.hosts.contains(where: { $0.hostId == machine.hostId && $0.online }) else { return .offline }
        if case .disconnected(let error) = machine.connection, let why = FleetJoin.reason(of: address, in: error) {
            if why.contains("not signed in to the hub") { return .hubFailed("Sign in to \(name) first") }
            return .hubFailed("\(name) can’t reach it: \(why)")
        }
        return .toward(name)
    }

    /// How `machine` stands through its hub while it is not connected; `nil` when connected or
    /// linked to no hub.
    static func reach(_ machine: Machine, among machines: [Machine]) -> MachineReach? {
        guard machine.connection != .connected else { return nil }
        return HubRoute(machine, among: machines)?.reach(machine)
    }

    /// The state a machine page and its connection card say: "Connecting through home-hub…"
    /// while on its way through the hub; `nil` when the hub route says nothing more.
    static func state(_ reach: MachineReach?) -> String? {
        if case .toward(let hub) = reach { "Connecting through \(hub)…" } else { nil }
    }

    /// Why a machine linked to a hub is not connected, by the hub route alone; `nil` while it
    /// is on its way.
    static func why(_ reach: MachineReach?) -> String? {
        switch reach {
        case .hubFailed(let why): why
        case .offline: "Your hub doesn’t hear from it: it’s off or asleep"
        default: nil
        }
    }
}

/// A machine as a row of Hub: its name, how this device reaches it, and what limits you
/// there. What diagnoses it (address, round trip, load, CLIs, accounts) is on its page.
struct MachineRow: Hashable, Identifiable {
    var id: HostId { hostId }
    let hostId: HostId
    let name: String
    /// Whether you are a member there, not an owner.
    let member: Bool
    /// Whether the daemon runs on this Mac.
    let local: Bool
    let reach: MachineReach
    let running: Int

    /// A row per machine that runs sessions, by name; hubs are not machines. `heard` are the
    /// hosts a connected hub hears from.
    static func rows(_ machines: [Machine], summaries: [MachineSummary], heard: Set<HostId> = [],
                     localNames: Set<String> = localNames) -> [MachineRow] {
        let hosts = machines.filter { !$0.isHub }
        let local = thisMac(hosts, names: localNames)
        return hosts.map { machine in
            MachineRow(hostId: machine.hostId, name: machine.name, member: machine.role == .member,
                       local: machine.hostId == local,
                       reach: MachineReach(machine, among: machines, heardByHub: heard.contains(machine.hostId)),
                       running: summaries.first { $0.hostId == machine.hostId }?.running ?? 0)
        }
        .sorted { $0.name.lowercased() < $1.name.lowercased() }
    }

    /// The names this Mac answers to, lowercased: loopback and its host name, as the kernel has
    /// it, which is what a daemon here names its machine. Read once, and with no lookup:
    /// `ProcessInfo.hostName` resolves the name over DNS and mDNS on the calling thread, and the
    /// sidebar reads this on every draw. Where no resolver answers, as on CI's Macs, each read
    /// held the main thread for seconds, and the mDNS query asked for Local Network access.
    static let localNames: Set<String> = {
        #if os(macOS)
        var buffer = [CChar](repeating: 0, count: Int(MAXHOSTNAMELEN) + 1)
        guard gethostname(&buffer, buffer.count - 1) == 0 else { return loopback }
        return names(host: String(decoding: buffer.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }, as: UTF8.self))
        #else
        return []
        #endif
    }()

    /// Loopback and `host`, lowercased, with and without ".local".
    static func names(host: String) -> Set<String> {
        let host = host.lowercased()
        let bare = host.hasSuffix(".local") ? String(host.dropLast(".local".count)) : host
        return loopback.union([host, bare, bare + ".local"])
    }

    /// The machine whose daemon runs on this Mac: the one that daemon says it is in the profile
    /// it shares with the app (`gateway`, from `client.gateway()`), whatever route reaches it,
    /// a LAN address or a tunnel included; else, of those reached at an address that names this
    /// Mac (one not connected now, by its saved addresses, as when its daemon is stopped), the
    /// one named after it, else the first paired. Several daemons can listen on loopback (a demo
    /// fleet, a tunnel), and only one of them is this Mac's.
    static func thisMac(_ machines: [Machine], names: Set<String>, gateway: GatewayState = .direct) -> HostId? {
        if let announced = announced(gateway), machines.contains(where: { $0.hostId == announced }) {
            return announced
        }
        let local = machines.filter { machine in
            machine.address.map { isLocal($0, names: names) }
                ?? machine.addresses.contains { isLocal($0, names: names) }
        }
        return (local.first { names.contains($0.name.lowercased()) } ?? local.first)?.hostId
    }

    /// The machine whose daemon `gateway` says runs on this device, answering or not.
    static func announced(_ gateway: GatewayState) -> HostId? {
        switch gateway {
        case .direct: nil
        case .through(let hostId): hostId
        case .down(let hostId, _): hostId
        }
    }

    /// Whether `address`, "host:port" or "[v6]:port", names one of `names`.
    static func isLocal(_ address: String?, names: Set<String>) -> Bool {
        guard let address, !address.hasPrefix(hubRoute) else { return false }
        return names.contains(host(of: address).lowercased())
    }

    /// What the address of a route through a hub starts with, before the hub's host id.
    static let hubRoute = "hub://"

    /// The name of the hub `address` goes through, for "hub://<host id>", the route
    /// through a hub among `machines`: "a hub" for one this device no longer has. Nil for
    /// any other address.
    static func via(_ address: String, among machines: [Machine]) -> String? {
        guard address.hasPrefix(hubRoute) else { return nil }
        let hub = String(address.dropFirst(hubRoute.count))
        return machines.first { $0.hostId == hub }?.name ?? "a hub"
    }

    /// `address` as a person reads it: "through <hub>" for the route through a hub,
    /// else the address itself.
    static func label(_ address: String, among machines: [Machine]) -> String {
        via(address, among: machines).map { "through \($0)" } ?? address
    }

    /// The host of `address`, "host:port" or "[v6]:port", without its port.
    static func host(of address: String) -> String {
        if address.hasPrefix("["), let close = address.firstIndex(of: "]") {
            String(address[address.index(after: address.startIndex)..<close])
        } else {
            String(address.split(separator: ":").first ?? "")
        }
    }

    /// What loopback is called.
    static let loopback: Set<String> = ["localhost", "127.0.0.1", "::1"]
}

/// Where an address can be reached from, by what it names: nothing here knows how it is
/// exposed (a port forward, a reverse proxy, a tunnel, a VPN), only how far it reaches.
enum AddressScope: Comparable, Hashable {
    /// Loopback, a private range, or a name only a local network resolves.
    case network
    /// A VPN's range or name: Tailscale's 100.64.0.0/10, fd7a:115c:a1e0::/48 and `*.ts.net`.
    case vpn
    /// A public name or address.
    case anywhere

    /// The host of `address` without its scheme, port and path: `host:port`, `[v6]:port`, or
    /// a `wss://host[:port][/path]` URL.
    static func host(of address: String) -> String {
        var rest = Substring(address)
        if let scheme = rest.range(of: "://") { rest = rest[scheme.upperBound...] }
        return MachineRow.host(of: String(rest.prefix { $0 != "/" })).lowercased()
    }

    /// The ends of names only a local network resolves.
    private static let localSuffixes = [".local", ".lan", ".home", ".internal", ".home.arpa"]

    init(_ address: String) {
        let host = Self.host(of: address)
        let octets = host.split(separator: ".", omittingEmptySubsequences: false).map { UInt8($0) }
        if octets.count == 4, let first = octets[0], let second = octets[1], !octets.contains(nil) {
            switch (first, second) {
            case (10, _), (127, _), (192, 168), (169, 254), (172, 16...31): self = .network
            case (100, 64...127): self = .vpn
            default: self = .anywhere
            }
        } else if host.contains(":") {
            // An IPv6 address: Tailscale's range, then loopback, unique local and link local.
            if host.hasPrefix("fd7a:115c:a1e0:") {
                self = .vpn
            } else if host == "::1" || host.hasPrefix("fc") || host.hasPrefix("fd") || host.hasPrefix("fe80:") {
                self = .network
            } else {
                self = .anywhere
            }
        } else if host.hasSuffix(".ts.net") {
            self = .vpn
        } else if !host.contains(".") || Self.localSuffixes.contains(where: { host.hasSuffix($0) }) {
            self = .network
        } else {
            self = .anywhere
        }
    }
}

extension Machine {
    /// Whether it is a hub, which keeps its machines' sessions rather than running any.
    var isHub: Bool { !hosts.isEmpty || hub != nil }
}

/// Hub's structure: each hub with the machines that sync to it, then the machines that sync
/// to none.
struct SetupStructure: Equatable {
    struct Hub: Hashable, Identifiable {
        /// "paired.h-hub", or "unpaired." and its fingerprint.
        let id: String
        let name: String
        /// Its page; nil for a hub this device has not signed in to.
        var hostId: HostId?
        /// What Sign In adds, for a hub this device has not signed in to.
        var unpaired: UnpairedHub?
        /// This device's connection to it; nil when it has none to have.
        var connection: ConnectionState?
        /// How far its furthest-reaching address reaches, and that address's host.
        var scope = AddressScope.network
        var address: String?
        /// Whether that address, a public one, was seen to reach the hub from outside.
        var check = PublicCheck.unchecked
        let machines: [MachineRow]

        /// "Reachable from anywhere, at hub.example.com": how far it reaches and through which
        /// address, however that address is exposed.
        /// A public address says so only as far as it was checked: through it now, a name
        /// that resolves to the LAN alone or to nothing, or not checked from outside yet.
        var reachability: String {
            switch (scope, address, check) {
            case (.anywhere, let address?, .connected):
                "Reachable from anywhere, at \(address): connected through it now"
            case (.anywhere, let address?, .localOnly(let found)):
                "\(address) resolves only to your local network (\(found.joined(separator: ", "))), so devices away from it cannot reach the hub there"
            case (.anywhere, let address?, .unresolved):
                "\(address) does not resolve, so no device reaches the hub there"
            case (.anywhere, let address?, .unchecked):
                "Public address \(address), not yet seen working from outside its network"
            case (.vpn, let address?, _): "Reachable over your VPN, at \(address)"
            default: "Reachable on its network only"
            }
        }

        /// Whether its public address was seen not to work, which `reachability` says how.
        var warns: Bool {
            switch (scope, check) {
            case (.anywhere, .localOnly), (.anywhere, .unresolved): true
            default: false
            }
        }

        /// The name of its public address, to look up; nil when it has none or it is an IP.
        var lookup: String? {
            guard scope == .anywhere, let address, HostLookup.needsLookup(address) else { return nil }
            return address
        }

        /// "work-mbp and trash-can-01 sync to it. Sign in to see it here.", for a hub this
        /// device has not signed in to.
        var invitation: String? {
            guard let unpaired else { return nil }
            let sync = unpaired.hosts.count == 1 ? "syncs" : "sync"
            return "\(Directory.list(unpaired.hosts)) \(sync) to it. Sign in to see it here."
        }
    }

    let hubs: [Hub]
    /// The machines that sync to no hub.
    let others: [MachineRow]

    var machines: Int { hubs.reduce(others.count) { $0 + $1.machines.count } }

    /// The rows under the first header: each hub's and its machines', or, with no hub, the
    /// machines'. The other machines count under their own.
    var rows: Int { hubs.isEmpty ? others.count : hubs.reduce(hubs.count) { $0 + $1.machines.count } }

    /// `unpaired` are the hubs the machines sync to that this device has not signed in to,
    /// which name their machines.
    /// `resolved` is what each public address's name resolved to here (`HostLookup`).
    init(machines: [Machine], summaries: [MachineSummary], unpaired: [UnpairedHub] = [],
         localNames: Set<String> = MachineRow.localNames, resolved: [String: [String]] = [:]) {
        // One row per hub: a hub saved twice, as under an old host id, shows once, the
        // connected one first.
        let allHubs = machines.filter(\.isHub)
        let paired = allHubs.filter { hub in
            let key = hub.fingerprint.lowercased()
            let same = allHubs.filter { !key.isEmpty && $0.fingerprint.lowercased() == key }
            guard let first = same.first else { return true }
            return hub.hostId == (same.first { $0.connection == .connected } ?? first).hostId
        }
        let fingerprints = Set(paired.map { $0.fingerprint.lowercased() })
        // Only a hub connected here says who it hears from now.
        let heard = Set(paired.filter { $0.connection == .connected }.flatMap { $0.hosts.filter(\.online).map(\.hostId) })
        var rows = MachineRow.rows(machines, summaries: summaries, heard: heard, localNames: localNames)
        /// Takes the rows that match out of `rows`: a machine hangs under one hub.
        func take(_ matches: (MachineRow) -> Bool) -> [MachineRow] {
            let taken = rows.filter(matches)
            rows.removeAll(where: matches)
            return taken
        }
        let signedIn: [Hub] = paired.map { hub in
            let hosts = Set(hub.hosts.map(\.hostId))
            // Of the addresses that reach furthest, the one preferred.
            let scope = hub.addresses.map(AddressScope.init).max() ?? .network
            let furthest = hub.addresses.first { AddressScope($0) == scope }
            let check = furthest.map { PublicCheck(address: $0, of: hub, resolved: resolved) } ?? .unchecked
            return Hub(id: "paired.\(hub.hostId)", name: UnpairedHub.name(machine: hub.name), hostId: hub.hostId,
                       connection: hub.connection,
                       scope: scope, address: furthest.map(AddressScope.host(of:)), check: check,
                       machines: take { hosts.contains($0.hostId) })
        }
        let notSignedIn: [Hub] = unpaired.filter { !fingerprints.contains($0.fingerprint.lowercased()) }.map { hub in
            Hub(id: "unpaired.\(hub.fingerprint)", name: hub.name, unpaired: hub,
                machines: take { hub.hosts.contains($0.name) })
        }
        hubs = signedIn + notSignedIn
        self.others = rows
    }
}

/// Hub's centre: each hub as a group, its row first and the machines that sync to it under it,
/// then the machines that sync to none. A row opens its page; a hub this device has not signed
/// in to offers Sign In.
struct MachinesView: View {
    let fleet: Fleet
    @Binding var sheet: AppSheet?
    @State private var unpaired: [UnpairedHub] = []
    /// What each hub's public address's name resolves to here.
    @State private var resolved: [String: [String]] = [:]
    /// The machines signing in from a link left (`UnsignedMachines`).
    @State private var left = UnsignedMachines.left
    /// How signing in to each machine not on this device went, by fingerprint.
    @State private var signing: [String: FleetJoin.Row] = [:]
    @Environment(\.pages) private var pages

    var body: some View {
        let structure = SetupStructure(machines: fleet.liveMachines, summaries: fleet.lists.machines, unpaired: unpaired,
                                       resolved: resolved)
        let unsigned = UnsignedMachine.listed(fleet.liveMachines, left: left)
        let unlisted = unsigned.filter { machine in !structure.hubs.contains { $0.hostId != nil && $0.hostId == machine.hub } }
        VStack(alignment: .leading, spacing: Space.p8) {
            if structure.hubs.isEmpty && structure.others.isEmpty {
                EmptyState(symbol: "desktopcomputer", title: "No machines yet",
                           message: "Install herder on a Linux box or a Mac to run sessions there.") {
                    Button("Add a Machine…") { sheet = .addMachine() }
                        .buttonStyle(.primary)
                        .accessibilityIdentifier("add-first-machine")
                }
            } else {
                SectionHeader(structure.hubs.isEmpty ? "Machines" : "Hub and machines",
                              count: structure.rows + unsigned.count - unlisted.count)
            }
            ForEach(structure.hubs) { hub in
                SettingsGroup {
                    HubLine(hub: hub, open: { if let hostId = hub.hostId { pages.open(.hub(hostId)) } },
                            signIn: { sheet = .addMachine(hub: hub.unpaired) })
                    ForEach(hub.machines) { row in
                        RowDivider()
                        MachineLine(row: row) { pages.open(.machine(row.hostId)) }
                    }
                    ForEach(unsigned.filter { $0.hub != nil && $0.hub == hub.hostId }) { machine in
                        RowDivider()
                        unsignedLine(machine)
                    }
                }
            }
            if !unlisted.isEmpty {
                SectionHeader("Not signed in", count: unlisted.count).padding(.top, Space.p16)
                SettingsGroup {
                    ForEach(Array(unlisted.enumerated()), id: \.element.id) { index, machine in
                        if index > 0 { RowDivider() }
                        unsignedLine(machine)
                    }
                }
            }
            if !structure.others.isEmpty {
                if !structure.hubs.isEmpty {
                    SectionHeader("Other machines", count: structure.others.count).padding(.top, Space.p16)
                }
                SettingsGroup {
                    ForEach(Array(structure.others.enumerated()), id: \.element.id) { index, row in
                        if index > 0 { RowDivider() }
                        MachineLine(row: row) { pages.open(.machine(row.hostId)) }
                    }
                }
                if !structure.hubs.isEmpty {
                    Text("These don’t back up to the hub. Each one’s owner turns backup on from its page.")
                        .font(Theme.meta).foregroundStyle(Theme.tertiary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            if structure.hubs.isEmpty && !structure.others.isEmpty {
                noHub.padding(.top, Space.p8)
            }
        }
        // Asked again as machines connect, and as a hub gets signed in to.
        .task(id: fleet.machines.filter { $0.connection == .connected }.map(\.hostId)) {
            left = UnsignedMachines.left
            unpaired = await fleet.unpairedHubs()
        }
        // Each hub's public name, looked up once it shows, and again when it changes.
        .task(id: structure.hubs.compactMap(\.lookup)) {
            for name in structure.hubs.compactMap(\.lookup) where resolved[name] == nil {
                resolved[name] = await HostLookup.addresses(of: name)
            }
        }
    }

    /// A machine of yours this device is not on, with why the last try failed and Sign In.
    private func unsignedLine(_ machine: UnsignedMachine) -> some View {
        let row = signing[machine.id] ?? FleetJoin.Row(machine: machine.machine, state: .ready)
        // Until it is tried here, why it failed when this device was set up.
        let earlier = signing[machine.id] == nil ? UnsignedMachines.reasons()[machine.id] : nil
        return UnsignedLine(machine: machine, row: row, earlier: earlier) { Task { await signIn(machine) } }
    }

    /// Signs this device in to `machine` with your passkey, through its hub for one a hub
    /// lists, and keeps why when it fails.
    private func signIn(_ machine: UnsignedMachine) async {
        guard signing[machine.id]?.state != .signingIn else { return }
        signing[machine.id] = FleetJoin.Row(machine: machine.machine, state: .signingIn)
        do {
            let name = try await fleet.join(machine.machine, as: UnsignedMachines.person, with: passkeyAuthenticator())
            signing[machine.id] = FleetJoin.Row(machine: machine.machine, state: .signedIn(name))
            UnsignedMachines.signedIn(machine.machine.fingerprint)
            left = UnsignedMachines.left
        } catch where isCancelled(error) {
            signing[machine.id] = nil
        } catch {
            var row = FleetJoin.Row(machine: machine.machine, state: FleetJoin.state(of: error))
            if case .Unreachable(let detail)? = error as? HerderError { row.reason = detail }
            signing[machine.id] = row
        }
    }

    /// What a hub would add, in a line, and the way to one.
    private var noHub: some View {
        HStack(alignment: .firstTextBaseline, spacing: Space.p12) {
            Text("No hub yet. A hub keeps session copies, secrets and provider logins for your machines.")
                .font(Theme.meta).foregroundStyle(Theme.tertiary)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: Space.p8)
            Button("Add a Hub…") { sheet = .addMachine(.kubernetes) }
                .buttonStyle(.secondary)
                .controlSize(.small)
                .fixedSize()
                .accessibilityIdentifier("add-hub")
        }
    }

    /// How many of the machines that run sessions are connected: "2 of 3 machines connected".
    static func connections(_ machines: [MachineSummary]) -> String {
        let hosts = machines.filter { !$0.hub }
        let connected = hosts.filter(\.connected).count
        if hosts.isEmpty { return "No machines yet" }
        if connected < hosts.count { return "\(connected) of \(hosts.count) machines connected" }
        return hosts.count == 1 ? "1 machine connected" : "All \(hosts.count) machines connected"
    }

    /// A connection's state in a word or two: "Connected", "Connecting…", "Offline".
    static func status(_ connection: ConnectionState) -> String {
        switch connection {
        case .connected: "Connected"
        case .connecting: "Connecting…"
        case .disconnected: "Offline"
        }
    }
}

/// A hub's row: its name, then that it is a hub, this device's connection and how far the hub
/// reaches. It opens the hub's page; one this device has not signed in to says who syncs to it
/// and offers Sign In.
private struct HubLine: View {
    let hub: SetupStructure.Hub
    let open: () -> Void
    let signIn: () -> Void

    var body: some View {
        DataRow(title: hub.name, subtitle: subtitle, open: hub.hostId == nil ? nil : open) {
            // A public address seen not to work marks the hub, as its subtitle says why.
            Image(systemName: hub.warns ? "exclamationmark.triangle.fill" : Scope.hub(hub.name).symbol)
                .font(Theme.body).foregroundStyle(hub.warns ? Theme.attention : Theme.secondary)
                .frame(width: Self.leadingWidth)
        } accessories: {
            if hub.hostId == nil {
                Button("Sign In", action: signIn)
                    .buttonStyle(.primary)
                    .controlSize(.small)
                    .accessibilityIdentifier("sign-in-hub")
            }
        }
        .help(subtitle)
        .accessibilityIdentifier("machines.\(hub.id)")
    }

    /// "Connected · Reachable on its network only", the name saying it is a hub; for a hub not
    /// on this device, who syncs to it.
    private var subtitle: String {
        if let invitation = hub.invitation { return invitation }
        guard let connection = hub.connection else { return hub.reachability }
        return "\(MachinesView.status(connection)) · \(hub.reachability)"
    }

    /// The leading column's width, which a machine's mark shares so names line up.
    static let leadingWidth: CGFloat = 20
}

/// A machine's row: its name, how this device reaches it with "This Mac" and "Member" where
/// they apply, and how many sessions run there, when any do. It opens the machine's page.
private struct MachineLine: View {
    let row: MachineRow
    let open: () -> Void

    var body: some View {
        DataRow(title: row.name, subtitle: subtitle, open: open) {
            ReachMark(reach: row.reach).frame(width: HubLine.leadingWidth)
        } accessories: {
            if row.running > 0 {
                Badge("\(row.running) running", tone: .custom(Theme.running), dot: true)
            }
        }
        .accessibilityIdentifier("machines.\(row.hostId)")
    }

    /// "Local network · This Mac", "On another network · Member".
    private var subtitle: String {
        let parts: [String?] = [row.reach.label, row.local ? "This Mac" : nil, row.member ? "Member" : nil]
        return parts.compactMap(\.self).joined(separator: " · ")
    }
}

/// A machine of yours this device is not signed in to: its name, that it is not, or why the
/// last try failed with its fix, and Sign In, or Try Again once a try failed.
// screen: machines-unsigned
private struct UnsignedLine: View {
    let machine: UnsignedMachine
    let row: FleetJoin.Row
    /// Why signing in to it failed when this device was set up, until it is tried again.
    let earlier: String?
    let signIn: () -> Void
    var device = FleetJoin.device
    var biometry = Biometry.name

    var body: some View {
        DataRow(title: machine.name, subtitle: subtitle) {
            Image(systemName: "person.badge.key")
                .font(Theme.body).foregroundStyle(row.state.needsYou ? Theme.attention : Theme.secondary)
                .frame(width: HubLine.leadingWidth)
        } accessories: {
            if row.state == .signingIn {
                ProgressView().controlSize(.small)
            } else if row.state.pending {
                Button(row.state.needsYou || earlier != nil ? "Try Again" : "Sign In", action: signIn)
                    .buttonStyle(.primary)
                    .controlSize(.small)
                    .accessibilityIdentifier("sign-in-machine")
            }
        }
        .help(subtitle)
        .accessibilityIdentifier("machines.unsigned.\(machine.id)")
    }

    /// "Not signed in on this Mac", how the last try went, with what to do about it.
    private var subtitle: String {
        switch row.state {
        case .ready: return earlier ?? "Not signed in on this \(device)"
        default:
            let fix = row.fix(biometry: biometry)
            let status = row.status(device: device, biometry: biometry)
            return fix.isEmpty ? status : "\(status). \(fix)"
        }
    }
}

/// How a machine is reached, as a small mark: green when direct, a dashed ring while
/// connecting, a ring when it is elsewhere or offline, an amber ring when its hub route
/// failed. Never red: a machine away is expected.
struct ReachMark: View {
    let reach: MachineReach

    var body: some View {
        Group {
            switch reach {
            case .direct, .through:
                Circle().fill(Theme.success)
            case .connecting, .toward:
                Circle().strokeBorder(Theme.waiting, style: StrokeStyle(lineWidth: 1.5, dash: [2, 2]))
            case .elsewhere, .offline:
                Circle().strokeBorder(Theme.tertiary, lineWidth: 1.5)
            case .hubFailed:
                Circle().strokeBorder(Theme.attention, lineWidth: 1.5)
            }
        }
        .frame(width: 8, height: 8)
        .accessibilityHidden(true)
    }
}

/// A machine's connection state as a mark: filled when connected, a dashed ring while
/// connecting, a crossed circle when the connection failed.
struct ConnectionMark: View {
    let state: ConnectionState

    var body: some View {
        Group {
            switch state {
            case .connected:
                Circle().fill(Theme.success).frame(width: 7, height: 7)
            case .connecting:
                Circle().strokeBorder(Theme.waiting, style: StrokeStyle(lineWidth: 1.5, dash: [2, 2]))
                    .frame(width: 9, height: 9)
            case .disconnected:
                Circle().fill(Theme.failure).frame(width: 10, height: 10)
                    .overlay(Image(systemName: "xmark").font(.system(size: 5, weight: .heavy))
                        .foregroundStyle(.ground))
            }
        }
        .accessibilityLabel(state.label)
    }
}

extension ConnectionState {
    var label: String {
        switch self {
        case .connected: "Connected"
        case .connecting: "Connecting…"
        case .disconnected(let error): Self.explain(error)
        }
    }

    /// The state, with how many addresses a connection under way tries: "Connecting… (trying
    /// 3 addresses)".
    func labelCounting(addresses: Int) -> String {
        self == .connecting && addresses > 1 ? "Connecting… (trying \(addresses) addresses)" : label
    }

    /// What a message sent to `machine` in this state waits for, as the machine takes it only
    /// once connected; `nil` while connected, when it is on its way. Why it is offline is on
    /// the connection card, a tap away.
    func holdUp(machine: String, addresses: Int) -> String? {
        switch self {
        case .connected: nil
        case .connecting:
            addresses > 1 ? "Waiting for \(machine): connecting (trying \(addresses) addresses)…" : "Waiting for \(machine): connecting…"
        case .disconnected: "Waiting for \(machine): offline · sends when it is back"
        }
    }

    /// A disconnection as the user can act on it: a daemon on another protocol version needs
    /// updating, which the raw error buries among unreachable addresses.
    static func explain(_ error: String) -> String {
        // A machine reached through a hub this device is not signed in to: the hub first.
        if error.contains("not signed in to the hub") {
            return "Sign in to your hub first: this device reaches it through the hub."
        }
        guard let theirsAt = error.range(of: "this daemon speaks "),
              let oursAt = error.range(of: "protocol version ") else { return error }
        let theirs = error[theirsAt.upperBound...].prefix { $0.isNumber }
        let ours = error[oursAt.upperBound...].prefix { $0.isNumber }
        return "Runs a different herder (protocol \(theirs); this app speaks \(ours)). Update one of them to connect."
    }
}
