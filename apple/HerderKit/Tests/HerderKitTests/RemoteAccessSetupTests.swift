import Foundation
import Herder
@testable import HerderKit
import Testing

/// `remoteFleet` with no way in from outside: the hub at home only, no Tailscale anywhere.
func homeOnlyFleet(now: Date = .now) -> [Machine] {
    var machines = remoteFleet(now: now)
    machines[3].addresses = ["172.20.40.200:7448"]
    for index in machines.indices {
        let onTailscale = machines[index].address.map { AddressScope($0) == .vpn } ?? false
        machines[index].addresses.removeAll { AddressScope($0) == .vpn }
        if onTailscale {
            machines[index].address = nil
            machines[index].connection = .disconnected(error: "away")
        }
    }
    return machines
}

/// What a hub that runs nothing for outside says of its remote access.
func nothingOffered() -> Herder.RemoteAccess {
    Herder.RemoteAccess(settings: RemoteAccessSettings(wireguard: nil, cloudflare: nil), wireguard: nil, relay: nil,
                        tunnel: nil)
}

@MainActor struct RemoteAccessSetupTests {
    private let now = Date(timeIntervalSince1970: 1_800_000_000)

    private func reach(_ offer: Herder.RemoteAccess?, machines: [Machine]? = nil, owner: Bool = true) -> FleetReach {
        var options = RemoteOptions(hub: "h-hub", owner: owner)
        if let offer { options.read(offer) }
        return FleetReach(machines: machines ?? homeOnlyFleet(now: now), hub: "h-hub", options: options, now: now)
    }

    /// An owner whose hub runs no way in, and whom nothing else reaches from outside, is told
    /// their machines work only at home, with Scan QR Code… for the router's VPN; not before the hub said, not a member,
    /// and not once a way in is on.
    @Test func anOwnerWhoseMachinesWorkOnlyAtHomeIsOfferedTheRoutersVPN() throws {
        let home = reach(nothingOffered())
        #expect(home.onlyAtHome)
        #expect(home.headline == "Works only at home" && home.summary == "Works only at home")
        let problem = try #require(HubProblem.onlyAtHome(home))
        #expect(problem.title == "Your machines work only at home")
        #expect(problem.detail == "Away from home, herder connects through your router’s VPN. "
            + "Scan the QR code your router shows for this device.")
        #expect(problem.action == "Scan QR Code…" && problem.fix == .setUpRemoteAccess("h-hub") && !problem.suggestion)

        // Once this device has the router's VPN, the card goes, and that VPN is what carries them.
        var router = home
        router.options.tunnels = [homeTunnel(up: true)]
        #expect(!router.onlyAtHome && HubProblem.onlyAtHome(router) == nil)
        #expect(router.headline == "Works from anywhere through your router’s VPN")

        #expect(!reach(nil).onlyAtHome)
        #expect(!reach(nothingOffered(), owner: false).onlyAtHome)
        // Tailscale carrying the fleet, or a public address on the hub, is a way in already.
        #expect(!reach(nothingOffered(), machines: remoteFleet(now: now)).onlyAtHome)
        var vpnOn = nothingOffered()
        vpnOn.wireguard = WireGuardOffer(endpoint: "home.example.net:51900", enrolled: true)
        #expect(!reach(vpnOn).onlyAtHome && HubProblem.onlyAtHome(reach(vpnOn)) == nil)
    }

    /// Each state says where the machines work in one plain sentence.
    @Test func theReachIsOnePlainSentence() {
        var vpnOn = nothingOffered()
        vpnOn.wireguard = WireGuardOffer(endpoint: "home.example.net:51900", enrolled: true)
        let enrolled = reach(vpnOn)
        #expect(enrolled.headline == "Set to work from anywhere through herder’s VPN")
        #expect(enrolled.detail == "Shows as working once this device uses it away from home")
        vpnOn.wireguard?.enrolled = false
        #expect(reach(vpnOn).detail == "This device joins it on its next connection")
        // In use from outside, it works.
        var options = RemoteOptions(hub: "h-hub", owner: true, tunnels: [
            RemoteOptions.Tunnel(id: "hub", name: "herder-hub-0", endpoint: "home.example.net:51900",
                                 allowedIps: ["10.247.0.1/32"], up: true, hub: "h-hub"),
        ])
        options.read(vpnOn)
        let working = FleetReach(machines: homeOnlyFleet(now: now), hub: "h-hub", options: options, now: now)
        #expect(working.summary == "Works from anywhere through herder’s VPN")
        // Tailscale listed but never seen answering says what would make it work.
        var tailnet = homeOnlyFleet(now: now)
        tailnet[1].addresses.append("100.101.4.2:7447")
        let unseen = reach(nothingOffered(), machines: tailnet)
        #expect(unseen.headline == "Works only at home")
        #expect(unseen.detail == "Your machines have Tailscale addresses: with Tailscale on this device, they work from anywhere")
    }

    /// The address typed for home becomes the endpoint on the hub's port, unless it is one
    /// the provider shares (CGNAT) or one inside the home.
    @Test func theHomeAddressIsCheckedAsTyped() {
        #expect(HomeAddress("", port: 51900) == .empty)
        #expect(HomeAddress(" home.example.net ", port: 51900).endpoint == "home.example.net:51900")
        #expect(HomeAddress("203.0.113.7:1234", port: 51900).endpoint == "203.0.113.7:51900")
        #expect(HomeAddress("100.72.1.9", port: 51900) == .sharedByProvider)
        #expect(HomeAddress("100.72.1.9", port: 51900).problem?.message.contains("Cloudflare") == true)
        #expect(HomeAddress("192.168.1.1", port: 51900) == .insideHome)
        #expect(HomeAddress("203.0.113.7", port: 51900).problem == nil)
    }

    /// The port forward names the hub's port and its home address.
    @Test func thePortForwardHasTheHubsValues() throws {
        let hub = homeOnlyFleet(now: now)[3]
        let lan = try #require(HomeAddress.lan(of: hub))
        #expect(lan == "172.20.40.200")
        #expect(RemoteAccessSetup.forward(port: 51900, to: lan, hubName: hub.name)
            == "On your router, forward UDP port `51900` to `172.20.40.200`, herder-hub-0’s home address. "
            + "A hub in Kubernetes takes it on its Service.")
        #expect(RemoteAccessSetup.forward(port: 51900, to: nil, hubName: "herder-hub-0").contains("to herder-hub-0."))
    }
}
