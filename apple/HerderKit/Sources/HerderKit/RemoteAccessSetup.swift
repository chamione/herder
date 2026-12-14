import Herder
import SwiftUI

/// What the address typed for home, in herder's VPN's setup, says.
enum HomeAddress: Equatable {
    case empty
    /// A public name or IP, as devices send to it: "home.example.net:51900".
    case reachable(String)
    /// An address in 100.64.0.0/10, which a provider shares among its customers behind CGNAT:
    /// nothing from outside reaches the router at it.
    case sharedByProvider
    /// An address inside a home network, not the one the router has on the internet.
    case insideHome

    /// What `typed` ("home.example.net", "203.0.113.7", either with a port) says, the hub's
    /// WireGuard on `port`.
    init(_ typed: String, port: UInt16) {
        let text = typed.trimmingCharacters(in: .whitespaces)
        let host = AddressScope.host(of: text)
        guard !host.isEmpty else {
            self = .empty
            return
        }
        if let ip = IPv4.parse(host) {
            if IPv4.isTailscale(ip) {
                self = .sharedByProvider
                return
            }
            if IPv4.isHome(ip) || host.hasPrefix("127.") {
                self = .insideHome
                return
            }
        }
        self = .reachable("\(host):\(port)")
    }

    /// The endpoint devices send to; nil while there is none to use.
    var endpoint: String? {
        if case .reachable(let endpoint) = self { return endpoint }
        return nil
    }

    /// Why it can't be used, in a callout's title and message; nil when it can.
    var problem: (title: String, message: String)? {
        switch self {
        case .empty, .reachable: nil
        case .sharedByProvider:
            ("Your internet provider shares this address",
             "It’s behind CGNAT, so nothing from outside reaches your router. Use Cloudflare instead: "
                + "**Hub › Remote access › Cloudflare**.")
        case .insideHome:
            ("That address is inside your home",
             "Use the one your router has on the internet: its status page shows it.")
        }
    }

    /// The home address of `hub` its router forwards to: "172.20.40.200"; nil when it lists none.
    static func lan(of hub: Machine) -> String? {
        hub.addresses.map(AddressScope.host(of:)).first { IPv4.parse($0).map(IPv4.isHome) ?? false }
    }
}

/// Hub › Needs you's **Scan QR Code…** for an owner whose machines work only at home: the
/// router's VPN first (`RouterVpnSetup`); herder's own VPN on the hub one link in, in three
/// plain steps (`RemoteAccessSetup`).
// screen: remote-access-setup
struct RemoteAccessSetupSheet: View {
    let fleet: Fleet
    let hub: HostId
    @State private var herdersOwn = false

    var body: some View {
        RemoteAccessReader(fleet: fleet, hub: hub) { access, actions in
            let machine = fleet.machines.first { $0.hostId == hub }
            if herdersOwn || access.options.hubWireGuard != nil {
                RemoteAccessSetup(options: access.options, hubName: machine?.name ?? "the hub",
                                  lan: machine.flatMap(HomeAddress.lan(of:)), actions: actions)
            } else {
                RouterVpnSetup(access: access, actions: actions) { herdersOwn = true }
            }
        }
    }
}

/// Away from home through the router's VPN (a UniFi gateway's WireGuard, one client config per
/// device): its QR code scanned, or its file or text, imported here (`OwnVpnFacts`). herder's
/// own VPN on the hub is the link under it.
struct RouterVpnSetup: View {
    let access: FleetReach
    let actions: RemoteActions
    let herdersOwn: () -> Void
    @State private var importing = false
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        SheetScaffold(title: "Reach your machines from anywhere", subtitle: HubProblem.routerVpn, height: 600) {
            OwnVpnFacts(access: access, actions: actions, importing: $importing, scanFirst: true)
            Button("Or run herder’s own VPN on the hub…", action: herdersOwn)
                .buttonStyle(.ghost).controlSize(.small)
                .accessibilityIdentifier("remote-setup-herders-own")
        } footer: {
            Spacer()
            Button("Done") { dismiss() }
                .buttonStyle(HerderButtonStyle(access.options.imported.isEmpty ? .secondary : .primary))
                .keyboardShortcut(.defaultAction)
        }
    }
}

/// What `RemoteAccessSetupSheet` draws.
struct RemoteAccessSetup: View {
    let options: RemoteOptions
    let hubName: String
    /// The hub's home address, "172.20.40.200".
    let lan: String?
    var actions = RemoteActions()
    @State private var address = ""
    @State private var turning = false
    @State private var error = ""
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let port = options.wireGuardPort ?? RemoteOptions.defaultPort
        let home = HomeAddress(address, port: port)
        let on = options.hubWireGuard != nil
        SheetScaffold(title: "Reach your machines from anywhere",
                      subtitle: "herder’s VPN lets your devices reach \(hubName), and every machine through it, away from home.",
                      height: 600, busy: turning) {
            if on {
                Callout(.success, title: "herder’s VPN is on",
                        message: "It shows as working once a device uses it away from home. Your devices join it "
                            + "on their own, each on its next connection.")
            } else {
                NumberedStep(number: 1, title: "Your home’s public address") {
                    FormField(label: "Public IP or name",
                              help: "Your router’s status page shows it. A dynamic DNS name is fine.") {
                        TextInput(placeholder: "203.0.113.7 or home.example.net", text: $address, mono: true)
                            .accessibilityIdentifier("remote-setup-address")
                    }
                    if let problem = home.problem {
                        Callout(.warning, title: problem.title, message: problem.message)
                    }
                }
                NumberedStep(number: 2, title: "Forward one port on your router") {
                    Text(LocalizedStringKey(Self.forward(port: port, to: lan, hubName: hubName)))
                        .font(Theme.body).foregroundStyle(Theme.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                }
                NumberedStep(number: 3, title: "Turn it on") {
                    Text("Only your paired devices get an answer; to anyone else the port looks closed.")
                        .font(Theme.body).foregroundStyle(Theme.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            if !error.isEmpty {
                Callout(.danger, title: "Couldn’t turn it on", message: error)
            }
        } footer: {
            Spacer()
            if on {
                Button("Done") { dismiss() }
                    .buttonStyle(.primary)
                    .keyboardShortcut(.defaultAction)
            } else {
                Button("Turn On") {
                    if let endpoint = home.endpoint { turnOn(endpoint, port: port) }
                }
                .buttonStyle(.primary)
                .keyboardShortcut(.defaultAction)
                .disabled(turning || !options.answered || home.endpoint == nil)
                .accessibilityIdentifier("remote-setup-turn-on")
            }
        }
        .onAppear {
            if address.isEmpty { address = AddressScope.host(of: options.wireGuardEndpoint) }
        }
    }

    /// The port forward, with the hub's values: "On your router, forward UDP port `51900` to
    /// `172.20.40.200`, herder-hub's home address."
    static func forward(port: UInt16, to lan: String?, hubName: String) -> String {
        let target = lan.map { "`\($0)`, \(hubName)’s home address" } ?? hubName
        return "On your router, forward UDP port `\(port)` to \(target). A hub in Kubernetes takes it on its Service."
    }

    /// Turns herder's VPN on at `endpoint` on the hub; this device joins it on its own.
    private func turnOn(_ endpoint: String, port: UInt16) {
        turning = true
        error = ""
        let (actions, settings) = (actions, options.settings(wireGuard: WireGuardSettings(port: port, endpoint: endpoint)))
        Task {
            do {
                try await actions.setSettings(settings)
            } catch {
                self.error = describe(error)
            }
            turning = false
        }
    }
}
