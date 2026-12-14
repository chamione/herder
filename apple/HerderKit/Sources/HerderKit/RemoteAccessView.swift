import AuthenticationServices
import Herder
import SwiftUI

/// Reads `FleetReach` through `hub` from the fleet: looks the hub's public name up, reads this
/// device's interfaces as connections change, and remembers what it saw working
/// (`RemoteSightings`). Each hub has its own remote access; a fleet with several reads each.
/// With no hub, the routes that need none.
struct RemoteAccessReader<Content: View>: View {
    let fleet: Fleet
    let hub: HostId?
    @ViewBuilder var content: (FleetReach, RemoteActions) -> Content
    @State private var resolved: [String: [String]] = [:]
    @State private var interfaces: [NetworkInterface] = []
    @State private var offer: RemoteOptions?
    @State private var tunnels: [RemoteOptions.Tunnel] = []
    /// Bumped after a change, so the hub is asked again.
    @State private var changes = 0
    @AppStorage(RemoteSightings.key) private var sightings = ""

    var body: some View {
        let machines = fleet.machines
        let hub = self.hub.flatMap { hub in machines.first { $0.hostId == hub && $0.isHub } }
        var options = offer ?? RemoteOptions()
        options.hub = hub?.hostId
        options.owner = hub?.role == .owner
        options.online = hub?.connection == .connected
        options.tunnels = tunnels
        let access = FleetReach(machines: machines, hub: self.hub, resolved: resolved, interfaces: interfaces,
                                  seen: RemoteSightings.decode(sightings), options: options)
        return content(access, actions(hub: hub?.hostId))
            // Read this device's WireGuard configs again as connections change, and after each change.
            .task(id: "\(machines.map { $0.address ?? "" }) \(changes)") {
                tunnels = fleet.wireGuardTunnels()
            }
            // Ask the hub what it offers when it connects, and after each change.
            .task(id: "\(hub?.hostId ?? "") \(hub?.connection == .connected) \(changes)") {
                guard let hub, hub.connection == .connected else { return }
                var asked = RemoteOptions()
                do {
                    asked.read(try await fleet.remoteAccess(of: hub.hostId))
                } catch {
                    asked.problem = RemoteOptions.explain(error)
                }
                offer = asked
            }
            .task(id: access.hub.lookup) {
                guard let name = access.hub.lookup, resolved[name] == nil else { return }
                resolved[name] = await HostLookup.addresses(of: name)
            }
            // Read again as connections change: a VPN coming up is one.
            .task(id: machines.map { "\($0.hostId) \($0.address ?? "")" }) {
                interfaces = NetworkInterface.current()
            }
            .task(id: access.sightings) {
                guard !access.sightings.isEmpty else { return }
                sightings = RemoteSightings.recording(access.sightings, at: .now, in: sightings)
            }
    }

    /// What the page does, through the fleet; each change to the hub asks it again.
    private func actions(hub: HostId?) -> RemoteActions {
        let fleet = fleet
        let changed = { changes += 1 }
        return RemoteActions(
            refresh: { changed() },
            setRoute: { try fleet.setRoute($0, address: $1, to: $2) },
            setAddresses: { try fleet.setAddresses($0, to: $1) },
            importConfig: { try fleet.importWireGuard(name: $0, config: $1); changed() },
            removeTunnel: { try fleet.removeWireGuard($0); changed() },
            connectThrough: { hostId, address in
                try await fleet.connect(hostId, through: address)
                changed()
            },
            useHubWireGuard: { on in
                guard let hub else { return }
                try await fleet.setHubWireGuard(hub, enabled: on)
                changed()
            },
            setSettings: { settings in
                guard let hub else { return }
                var applied = RemoteOptions()
                applied.read(try await fleet.setRemoteAccess(of: hub, to: settings))
                offer = applied
            },
            putToken: { token in
                guard let hub else { return }
                try await fleet.putCloudflareToken(token, on: hub)
            },
            signInToFrontDoor: { address, open in
                guard let hub else { return }
                try await fleet.signInToFrontDoor(hub, address: address, open: open)
            })
    }
}


/// The Hub tab's Remote access: the fleet's reach in a row that opens the page.
struct RemoteAccessSection: View {
    let access: FleetReach
    let open: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader("Remote access")
            SettingsGroup { RemoteAccessRow(access: access, open: open) }
        }
        .accessibilityIdentifier("hub-remote-access")
    }
}

/// The Hub tab's Remote access with several hubs: a row per hub, its name leading, each
/// opening that hub's Remote access page.
struct HubsRemoteAccessSection: View {
    let fleet: Fleet
    let hubs: [HostId]
    @Environment(\.pages) private var pages

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SectionHeader("Remote access", count: hubs.count)
            SettingsGroup {
                ForEach(Array(hubs.enumerated()), id: \.element) { index, hub in
                    if index > 0 { RowDivider() }
                    RemoteAccessReader(fleet: fleet, hub: hub) { access, _ in
                        RemoteAccessRow(access: access, named: true) { pages.open(.remoteAccess(hub)) }
                    }
                }
            }
        }
        .accessibilityIdentifier("hub-remote-access")
    }
}

/// A hub's reach in a row: where the fleet is reached from, and what carries it; with `named`,
/// the hub's name leads.
struct RemoteAccessRow: View {
    let access: FleetReach
    var named = false
    let open: () -> Void

    var body: some View {
        let title = named ? "\(access.hub.name ?? "Hub") · \(access.headline)" : access.headline
        DataRow(title: title, subtitle: access.detail, open: open) {
            RouteMark(state: access.overall)
        } accessories: {
            EmptyView()
        }
        .accessibilityIdentifier("remote-access-row")
    }
}

/// The Remote access page: how the fleet is reached now, in the header; each machine's route;
/// then every way in, one row each.
// screen: remote-access
struct RemoteAccessPage: View {
    let fleet: Fleet
    /// The hub whose remote access this is; nil with none.
    let hub: HostId?
    @Environment(\.pages) private var pages

    var body: some View {
        let title = Page.remoteAccess(hub).title(in: fleet)
        RemoteAccessReader(fleet: fleet, hub: hub) { access, actions in
            RemoteAccessView(access: access, machines: fleet.machines.map { MachineRoutes($0, among: fleet.machines) },
                             actions: actions, title: title) { pages.open(.machine($0)) }
        }
        .navigationTitle(title)
    }
}

/// A way in from outside home: a row on the Remote access page.
enum WayIn: Hashable, CaseIterable {
    /// The hub's public address: a port forward, a TCP proxy or a tunnel of the owner's.
    case publicAddress
    case tailscale
    /// A VPN app on this device that reaches home by itself.
    case vpnApp
    /// The owner's own WireGuard server, its configs imported into herder.
    case ownVpn
    /// herder's WireGuard endpoint on the hub.
    case hubWireGuard
    /// The tunnel and the relay the hub runs in the owner's Cloudflare account.
    case cloudflare
    /// A browser sign-in to a login in front of the hub's tunnel.
    case frontDoor

    /// Its one name, everywhere it is named.
    var name: String {
        switch self {
        case .publicAddress: "Public address"
        case .tailscale: "Tailscale"
        case .vpnApp: "VPN app"
        case .ownVpn: "Your WireGuard"
        case .hubWireGuard: "herder’s VPN"
        case .cloudflare: "Cloudflare"
        case .frontDoor: "Browser sign-in"
        }
    }

    func state(_ access: FleetReach) -> FleetReach.State {
        let options = access.options
        return switch self {
        case .publicAddress: access.hub.state
        case .tailscale: access.tailscaleState
        case .vpnApp: access.router.state
        case .ownVpn: options.ownVpnState
        case .hubWireGuard: options.hubWireGuardState
        case .cloudflare: options.cloudflareState
        case .frontDoor: access.frontDoorState
        }
    }

    /// The state its row's mark shows. Hub WireGuard that is on and used here reads as on, a
    /// green dot like the other ways in; the dashed ring stays for a check still running.
    func mark(_ access: FleetReach) -> FleetReach.State {
        let state = state(access)
        if self == .hubWireGuard, state == .unseen, access.options.pending == nil { return .working }
        return state
    }

    /// Whether the hub runs it, so it needs one and reads from the hub's answer.
    var needsHub: Bool { [.publicAddress, .hubWireGuard, .cloudflare, .frontDoor].contains(self) }

    /// Whether it is set up anywhere: its state says so, or the hub runs its WireGuard and
    /// only this device has yet to use it.
    func isSetUp(_ access: FleetReach) -> Bool {
        state(access) != .notSetUp || (self == .hubWireGuard && access.options.hubWireGuard != nil)
    }

    /// How it stands, in a few words: "Working", "Not set up", "On 2 machines".
    func value(_ access: FleetReach) -> String {
        let options = access.options
        if needsHub, access.hub.name == nil { return "Needs a hub" }
        if [.hubWireGuard, .cloudflare].contains(self), let pending = options.pending { return pending }
        let state = state(access)
        switch self {
        case .publicAddress:
            guard let host = access.hub.host else { return "Not set up" }
            return state == .wontWork ? "\(host) · doesn’t reach it" : host
        case .tailscale:
            guard !access.tailscale.isEmpty else { return "Not set up" }
            let on = access.tailscale.count == 1 ? "1 machine" : "\(access.tailscale.count) machines"
            let answering = access.tailscale.filter(\.answering).count
            return answering == 0 ? on : "\(on) · \(answering) answering"
        case .vpnApp:
            guard state == .working else { return "None seen" }
            return access.router.lastSeen.map { "Worked \(access.ago($0))" } ?? "Working"
        case .ownVpn:
            let imported = options.imported
            guard !imported.isEmpty else { return "Not set up" }
            let count = imported.count == 1 ? "1 config" : "\(imported.count) configs"
            return "\(count) · " + (state == .working ? "up now" : "idle")
        case .hubWireGuard:
            guard options.hubWireGuard != nil else { return "Off" }
            return state == .working ? "Working" : options.enrolled ? "On" : "On · not used here"
        case .cloudflare:
            guard options.tunnel != nil || options.relay != nil else { return "Not set up" }
            return switch state {
            case .working: "Working"
            case .wontWork:
                options.tunnelState == .working ? "Relay failed"
                    : options.relayState == .working ? "Tunnel failed" : "Failed"
            default: "Setting up…"
            }
        case .frontDoor:
            if access.hub.signedIn { return "Signed in" }
            return access.hub.signIn == nil ? "Not set up" : "Sign-in needed"
        }
    }

    /// What it is, in a sentence, said while it is not set up.
    var about: String {
        switch self {
        case .publicAddress: "A port forward, a TCP proxy or a tunnel of yours to the hub, its address saved on the hub’s page."
        case .tailscale: "Machines and this device on one tailnet reach each other over it, with nothing to set up here."
        case .vpnApp: "A VPN app on this device that reaches home is used by itself, with nothing to set up here."
        case .ownVpn: "herder reaches home through your WireGuard server, such as a UniFi gateway, beside any other VPN."
        case .hubWireGuard: "The hub answers WireGuard on one UDP port your router forwards; only devices you paired get an answer."
        case .cloudflare: "With a Cloudflare API token, the hub runs a tunnel on a hostname of yours, or a relay for no public IP and no domain."
        case .frontDoor: "A login such as Cloudflare Access in front of the hub’s tunnel, signed in to here with a browser."
        }
    }

    /// The ways in as the page lists them: the one that won't work first, as it needs you, then
    /// those working, set up, and not set up, each in the order of `allCases`.
    static func sorted(_ access: FleetReach) -> [WayIn] {
        let order: [FleetReach.State] = [.wontWork, .working, .unseen, .idle, .notSetUp]
        return allCases.enumerated().sorted { a, b in
            let (left, right) = (order.firstIndex(of: a.element.state(access)) ?? 0,
                                 order.firstIndex(of: b.element.state(access)) ?? 0)
            return left == right ? a.offset < b.offset : left < right
        }
        .map(\.element)
    }
}

/// What `RemoteAccessPage` draws. `openMachine` opens a machine's page, where its public
/// addresses and proxy headers are set.
struct RemoteAccessView: View {
    let access: FleetReach
    /// Each machine's routes, for the route in use and the user's ranking.
    var machines: [MachineRoutes] = []
    var actions = RemoteActions()
    /// "Remote access", or with several hubs "Remote access · draugelis".
    var title = "Remote access"
    let openMachine: (HostId) -> Void
    @State private var open: WayIn?
    @State private var importing: Bool

    init(access: FleetReach, machines: [MachineRoutes] = [], actions: RemoteActions = RemoteActions(),
         title: String = "Remote access", open: WayIn? = nil, importing: Bool = false,
         openMachine: @escaping (HostId) -> Void) {
        self.access = access
        self.machines = machines
        self.actions = actions
        self.title = title
        self.openMachine = openMachine
        _open = State(initialValue: open)
        _importing = State(initialValue: importing)
    }

    var body: some View {
        DetailPage(title: title, status: access.summary) {
            // No way in is set up: the one thing to do is bring one.
            if !WayIn.allCases.contains(where: { $0.isSetUp(access) }) && !importing {
                Button("Import WireGuard config…") {
                    withAnimation(Motion.standard) {
                        open = .ownVpn
                        importing = true
                    }
                }
                .buttonStyle(.primary)
                .accessibilityIdentifier("remote-access-import-primary")
            }
        } content: {
            if let problem = access.options.problem {
                Callout(tone: .warning, title: "Couldn’t read what \(access.hub.name ?? "the hub") sets up",
                        message: problem) {
                    Button("Try Again") { actions.refresh() }.buttonStyle(.secondary)
                }
            }
            if !machines.isEmpty {
                VStack(alignment: .leading, spacing: Space.p8) {
                    SectionHeader("Machines", count: machines.count)
                    SettingsGroup { MachineRoutesList(machines: machines, actions: actions) }
                }
            }
            VStack(alignment: .leading, spacing: Space.p8) {
                SectionHeader("Ways in")
                SettingsGroup {
                    ForEach(Array(WayIn.sorted(access).enumerated()), id: \.element) { index, way in
                        if index > 0 { RowDivider() }
                        DisclosureRow(title: way.name, value: way.value(access),
                                      isExpanded: Binding(get: { open == way }, set: { open = $0 ? way : nil })) {
                            RouteMark(state: way.mark(access))
                        } content: {
                            WayInDetail(way: way, access: access, actions: actions, importing: $importing,
                                        openMachine: openMachine)
                        }
                        .accessibilityIdentifier("remote-access-\(way)")
                    }
                }
            }
        }
    }
}

/// A way in, opened: what it is while not set up, its facts and controls, and how to set it
/// up behind a disclosure.
private struct WayInDetail: View {
    let way: WayIn
    let access: FleetReach
    let actions: RemoteActions
    @Binding var importing: Bool
    let openMachine: (HostId) -> Void

    var body: some View {
        let state = way.state(access)
        VStack(alignment: .leading, spacing: Space.p12) {
            if !way.isSetUp(access) && !(way == .ownVpn && importing) {
                Text(way.about).font(Theme.body).foregroundStyle(Theme.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            facts
            if state != .working, !(way == .ownVpn && importing) {
                SetupSteps(options: SetupOption.steps(way, access))
            }
        }
        // Under the row's title, past its mark: one leading edge for all it holds.
        .padding(.leading, RouteMark.width + Space.p12)
    }

    @ViewBuilder private var facts: some View {
        let hub = access.hub
        let hubName = hub.name ?? "the hub"
        switch way {
        case .publicAddress:
            if let hostId = hub.hostId, let name = hub.name {
                if let address = hub.address {
                    KeyValueList(keyWidth: 110) {
                        KeyValueRow("Address", address, mono: true, copyable: true)
                        KeyValueRow("Check", access.checked)
                        if AddressHeaders.takesHeaders(address) {
                            KeyValueRow("Proxy headers", (AddressHeaders.summary(hub.frontDoor) ?? "None").unbroken)
                        }
                    }
                }
                Button("Open \(name)") { openMachine(hostId) }
                    .buttonStyle(.secondary).controlSize(.small)
                    .accessibilityIdentifier("remote-access-open-hub")
            }
        case .tailscale:
            if !access.tailscale.isEmpty {
                KeyValueList(keyWidth: 110) {
                    ForEach(access.tailscale) { machine in
                        KeyValueRow(key: machine.name) {
                            HStack(spacing: Space.p6) {
                                RouteMark(state: machine.answering || machine.lastSeen != nil ? .working : .unseen)
                                Text(access.label(machine)).font(Theme.body).foregroundStyle(Theme.text)
                            }
                        }
                    }
                }
            }
        case .vpnApp:
            if access.router.state == .working {
                KeyValueList(keyWidth: 110) {
                    KeyValueRow("Home subnets", access.router.subnets.joined(separator: ", "), mono: true)
                }
            }
        case .ownVpn:
            OwnVpnFacts(access: access, actions: actions, importing: $importing)
        case .hubWireGuard:
            if access.options.hub != nil {
                HubWireGuardFacts(options: access.options, hubName: hubName, actions: actions)
            }
        case .cloudflare:
            if access.options.hub != nil {
                CloudflareFacts(options: access.options, hubName: hubName, actions: actions)
            }
        case .frontDoor:
            FrontDoorFacts(hub: hub, actions: actions)
        }
    }
}

/// The browser sign-in's facts: **Sign In…** while the login in front of the hub's tunnel asks
/// for one, opening it in a browser sheet that closes once the hub has the token.
struct FrontDoorFacts: View {
    let hub: FleetReach.Hub
    let actions: RemoteActions
    @State private var signingIn = false
    @State private var error: String?
    @Environment(\.webAuthenticationSession) private var webAuthenticationSession

    var body: some View {
        if let title = hub.signIn, let address = hub.address {
            HStack(spacing: Space.p12) {
                Button(title) { signIn(address) }
                    .buttonStyle(.primary).controlSize(.small)
                    .disabled(signingIn)
                    .accessibilityIdentifier("remote-access-front-door-sign-in")
                if signingIn {
                    Text("Waiting for you to sign in in the browser…").font(Theme.meta).foregroundStyle(Theme.secondary)
                }
            }
        }
        if let error {
            Callout(.danger, title: error)
        }
    }

    private func signIn(_ address: String) {
        signingIn = true
        error = nil
        let session = webAuthenticationSession
        Task {
            do {
                try await actions.signInToFrontDoor(address) { url in
                    // The proxy sends the browser back to the tunnel, never to herder, so the
                    // session ends when the sign-in does, cancelled.
                    _ = try? await session.authenticate(using: url, callbackURLScheme: "herder",
                                                        preferredBrowserSession: .ephemeral)
                }
            } catch {
                self.error = describe(error)
            }
            signingIn = false
        }
    }
}

/// One way to set a route up: its name and a few numbered steps, in Markdown.
struct SetupOption: Hashable, Identifiable {
    var id: String { title }
    let title: String
    let steps: [String]

    static let hub = SetupOption(title: "First, a hub", steps: [
        "Add one with **Add a Machine › Kubernetes**, or turn a machine that is always on into one.",
    ])

    /// How to set `way` up, a hub first when it needs one and there is none.
    static func steps(_ way: WayIn, _ access: FleetReach) -> [SetupOption] {
        let options: [SetupOption] = switch way {
        case .publicAddress: direct(access)
        case .tailscale: tailscale
        case .vpnApp: []
        case .ownVpn: ownVpn(access)
        case .hubWireGuard: hubWireGuard(access)
        case .cloudflare: cloudflare(access)
        case .frontDoor: frontDoor(access)
        }
        return way.needsHub && access.hub.name == nil ? [hub] + options : options
    }

    /// "**Public addresses** on herder-hub-0’s page".
    private static func addresses(_ access: FleetReach) -> String {
        "**Public addresses** on \(access.hub.name ?? "the hub")’s page"
    }

    /// Your own WireGuard server's config, imported once.
    static func ownVpn(_ access: FleetReach) -> [SetupOption] {
        let subnets = access.homeSubnets.isEmpty ? "" : " (`\(access.homeSubnets.joined(separator: ", "))`)"
        // The button as it reads above the steps.
        let importLabel = access.options.imported.isEmpty ? "Import WireGuard config…" : "Import Another…"
        #if os(iOS)
        let bring = "Tap **\(importLabel)**, then **Scan QR Code…** and point it at the code your server shows, or choose its `.conf` file."
        #else
        let bring = "Click **\(importLabel)**, then **Choose File…** for its `.conf`, or paste the config’s text."
        #endif
        return [
            SetupOption(title: "Import your WireGuard server’s config", steps: [
                "On your WireGuard server, add a client for this device: on a UniFi gateway, **Settings › VPN › VPN Server**; on any other, the peer config it exports.",
                bring,
                "That’s all: when your machines’ home addresses\(subnets) don’t answer directly, herder reaches them through it. Only herder’s connections use it, so another VPN here stays on.",
            ]),
        ]
    }

    /// herder's WireGuard on the hub: one UDP port forwarded, then a switch per device.
    static func hubWireGuard(_ access: FleetReach) -> [SetupOption] {
        let name = access.hub.name ?? "the hub"
        let port = access.options.wireGuardPort ?? RemoteOptions.defaultPort
        return [
            SetupOption(title: "Turn it on", steps: [
                "An owner enters your router’s public name or IP (a dynamic DNS name is fine) and the port, then **Turn On**.",
                "On your router, forward UDP port `\(port)` to \(name). A hub in Kubernetes has it on its Service already.",
                "On each device, turn on **Use on this device**.",
            ]),
        ]
    }

    /// What the hub needs to set the relay or the tunnel up.
    static func cloudflare(_ access: FleetReach) -> [SetupOption] {
        [
            SetupOption(title: "Set up by the hub", steps: [
                "In Cloudflare, **My Profile › API Tokens**, create a token with Workers Scripts, Cloudflare Tunnel and DNS edit.",
                "**Set Up…** above with your account ID and the token. Give a hostname on your zone for a tunnel, or turn on **Relay** for no public IP and no domain.",
                "Every device picks the new address up when it next connects.",
            ]),
        ]
    }

    /// A login such as Cloudflare Access in front of the hub's tunnel.
    static func frontDoor(_ access: FleetReach) -> [SetupOption] {
        let host = access.hub.host.flatMap { AddressHeaders.takesHeaders(access.hub.address ?? "") ? $0 : nil }
            ?? "hub.example.com"
        return [
            SetupOption(title: "Cloudflare Access", steps: [
                "In Zero Trust, **Access › Applications › Add an application › Self-hosted**, for `\(host)`.",
                "Add a policy that **Allow**s the people who may sign in: their emails, a domain or a group.",
                "On each device, **Sign In…** shows here once the login asks for it.",
            ]),
        ]
    }

    static let tailscale = [
        SetupOption(title: "Tailscale", steps: [
            "Install Tailscale on each machine and on this device, signed in to the same tailnet.",
            "A machine that listens on every interface lists its Tailscale address by itself. Otherwise add `name.tailnet.ts.net:7447` under its addresses.",
        ]),
    ]

    /// A port forward, a reverse proxy or a Cloudflare Tunnel of the owner's to the hub, then
    /// its address once.
    static func direct(_ access: FleetReach) -> [SetupOption] {
        let name = access.hub.name ?? "the hub"
        return [
            SetupOption(title: "Port forward", steps: [
                "On your router, forward a TCP port to \(name)’s port: 7448 for a hub `herder hub install` set up.",
                "Give it a fixed public IP or a dynamic DNS name, and add it as `home.example.net:7448` under \(addresses(access)).",
            ]),
            SetupOption(title: "Reverse proxy", steps: [
                "Pass TCP through to \(name) without ending TLS (an nginx `stream` block, HAProxy in `mode tcp`, a LoadBalancer Service).",
                "Add the proxy’s `host:port` under \(addresses(access)).",
            ]),
            SetupOption(title: "Your own Cloudflare Tunnel", steps: [
                "Give \(name) a tunnel listener: `tunnel = \"127.0.0.1:7448\"` in its `daemon.toml`, then restart it.",
                "Run `cloudflared tunnel create hub` and `cloudflared tunnel route dns hub hub.example.com`, its ingress pointed at `http://127.0.0.1:7448`.",
                "Add `https://hub.example.com` under \(addresses(access)).",
            ]),
        ]
    }
}

/// How to set a way in up, folded under a quiet link until asked for: each option's name and
/// its numbered steps, commands in monospace.
struct SetupSteps: View {
    let options: [SetupOption]
    @State private var shown = false

    var body: some View {
        if !options.isEmpty {
            VStack(alignment: .leading, spacing: Space.p12) {
                Button {
                    withAnimation(Motion.standard) { shown.toggle() }
                } label: {
                    HStack(spacing: Space.p4) {
                        Text("How to set it up")
                        Image(systemName: "chevron.down").imageScale(.small)
                            .rotationEffect(.degrees(shown ? 180 : 0))
                    }
                    .font(Theme.label)
                    .foregroundStyle(Theme.secondary)
                    .contentShape(.rect)
                }
                .buttonStyle(.plain)
                .hitTarget()
                .accessibilityIdentifier("setup-steps-toggle")
                if shown {
                    VStack(alignment: .leading, spacing: Space.p16) {
                        ForEach(options) { option in
                            VStack(alignment: .leading, spacing: Space.p6) {
                                Text(option.title).font(Theme.title).foregroundStyle(Theme.text)
                                ForEach(Array(option.steps.enumerated()), id: \.offset) { index, step in
                                    HStack(alignment: .firstTextBaseline, spacing: Space.p8) {
                                        Text("\(index + 1).").font(Theme.meta.monospacedDigit())
                                            .foregroundStyle(Theme.tertiary)
                                            .frame(width: 16, alignment: .trailing)
                                        Text(LocalizedStringKey(Self.unbrokenCode(step))).font(Theme.body).foregroundStyle(Theme.secondary)
                                            .fixedSize(horizontal: false, vertical: true)
                                    }
                                }
                            }
                        }
                    }
                    .textSelection(.enabled)
                }
            }
        }
    }
}

extension SetupSteps {
    /// `step` with each `code` span unbroken, so a command or a path wraps only at its spaces
    /// and after its "/" or ".", never at a hyphen inside it.
    static func unbrokenCode(_ step: String) -> String {
        let parts = step.split(separator: "`", omittingEmptySubsequences: false)
        return parts.enumerated().map { index, part in index.isMultiple(of: 2) ? String(part) : String(part).unbroken }
            .joined(separator: "`")
    }
}

/// A route's state as a small mark, always beside the word that says it: a green dot when it
/// works, a dashed ring when set up and unseen, a ring when not set up, a grey dot when idle,
/// an amber triangle only when it cannot work. Never red: a route not set up is a choice.
struct RouteMark: View {
    let state: FleetReach.State

    var body: some View {
        Group {
            switch state {
            case .working:
                Circle().fill(Theme.success)
            case .unseen:
                Circle().strokeBorder(Theme.tertiary, style: StrokeStyle(lineWidth: 1.5, dash: [2, 2]))
            case .notSetUp:
                Circle().strokeBorder(Theme.idle, lineWidth: 1.5)
            case .idle:
                Circle().fill(Theme.tertiary)
            case .wontWork:
                Image(systemName: "exclamationmark.triangle.fill").resizable().scaledToFit()
                    .foregroundStyle(Theme.attention)
            }
        }
        .frame(width: 8, height: 8)
        .frame(width: Self.width)
        .accessibilityHidden(true)
    }

    /// The width the mark takes in a row.
    static let width: CGFloat = 12
}
