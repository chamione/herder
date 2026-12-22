#if os(macOS)
import AppKit
#endif
import Foundation
import Herder
@testable import HerderKit
import SwiftUI
import Testing

/// The person `p1`'s agent `01A` with its helper `01B`, and their own session `01C` with a
/// summary, all on `box`.
private func agentMachine(person: PersonId? = "p1") -> Machine {
    var box = machine("box", name: "box", sessions: ["01A", "01B", "01C"], personId: person)
    box.sessions[0].chat = true
    box.sessions[0].personalAgent = "p1"
    box.sessions[0].summary = "Runs your work."
    box.sessions[1].parent = "01A"
    box.sessions[2].summary = "Adds a dark theme."
    return box
}

/// The machines a test's `AlwaysOnMachines` asked.
@MainActor final class AskedHosts {
    var hosts: [HostId] = []
}

@MainActor struct PersonalAgentTests {
    @Test func theAgentIsPinnedAndItsHelpersLeaveTheLists() {
        let lists = Lists(machines: [agentMachine()], sessions: [:])
        #expect(lists.agent?.key == SessionKey(hostId: "box", sessionId: "01A"))
        #expect(lists.agent?.summary == "Runs your work.")
        let listed = (lists.chats + lists.projects.flatMap(\.sessions)).map(\.key.sessionId)
        #expect(!listed.contains("01A"))
        #expect(!listed.contains("01B"))
        #expect(listed.contains("01C"))
        #expect(lists.projects.flatMap(\.sessions).first { $0.key.sessionId == "01C" }?.summary == "Adds a dark theme.")
    }

    @Test func anotherPersonsAgentIsAnOrdinaryChat() {
        let lists = Lists(machines: [agentMachine(person: "p2")], sessions: [:])
        #expect(lists.agent == nil)
        #expect(lists.chats.map(\.key.sessionId).contains("01A"))
    }

    @Test func theRowSaysWhyNoAgentRunsElseWhatItIsAbout() {
        let lists = Lists(machines: [agentMachine()], sessions: [:])
        #expect(PersonalAgentText.line(agent: lists.agent, waiting: nil) == "Runs your work.")
        #expect(PersonalAgentText.line(agent: nil, waiting: "no online machine runs hub work")
            == "Waiting: no online machine runs hub work")
    }

    @Test func aBlankNameGoesBackToTheHubsDefault() {
        #expect(PersonalAgentText.name("  ") == nil)
        #expect(PersonalAgentText.name(" Juniper ") == "Juniper")
    }

    @Test func integrationsSaysHowThePersonalAgentStands() {
        let hub = machine("h-hub", name: "home-hub", sessions: [], personId: "p1")
        #expect(IntegrationStatus.personalAgent(hub: nil, agent: nil).text == "Needs a hub")
        #expect(IntegrationStatus.personalAgent(hub: hub, agent: nil).text == "")
        let off = IntegrationStatus.personalAgent(hub: hub, agent: PersonalAgent(name: "Collie", named: false,
                                                                                 defaultName: "Collie", prompt: ""))
        #expect(off.text == "Off" && off.setUp)
        let on = PersonalAgent(enabled: true, name: "Collie", named: false, defaultName: "Collie", prompt: "")
        #expect(IntegrationStatus.personalAgent(hub: hub, agent: on) == IntegrationStatus(text: "On", tone: .success))
        var waiting = on
        waiting.waiting = "no machine marked 24/7 that has you on it is online"
        #expect(IntegrationStatus.personalAgent(hub: hub, agent: waiting).text == "On · waiting")
    }

    /// Only the hub's machines this device owns and is connected to are asked, and those marked
    /// are listed.
    @Test func the247MachinesAreAskedOfTheirOwners() async {
        let hub = machine("h-hub", name: "home-hub", sessions: [],
                          hosts: [FleetHost(hostId: "box", hostName: "box", online: true, lastSeen: ""),
                                  FleetHost(hostId: "laptop", hostName: "laptop", online: true, lastSeen: ""),
                                  FleetHost(hostId: "theirs", hostName: "theirs", online: true, lastSeen: "")],
                          personId: "p1")
        let mine = [machine("box", name: "box", sessions: []), machine("laptop", name: "laptop", sessions: []),
                    machine("theirs", name: "theirs", sessions: [], role: .member),
                    machine("elsewhere", name: "elsewhere", sessions: [])]
        let askable = AlwaysOnMachines.askable(hub, in: mine + [hub]).map(\.hostId)
        #expect(askable == ["box", "laptop"])
        let asked = AskedHosts()
        let machines = AlwaysOnMachines { host in
            asked.hosts.append(host)
            return .hubWork(settings: HubWorkSettings(maxPermission: .fullAccess, alwaysOn: host == "box"))
        }
        await machines.reload(askable)
        #expect(asked.hosts == ["box", "laptop"])
        #expect(machines.asked)
        #expect(machines.marked == ["box": true, "laptop": false])
    }

    #if os(macOS)
    /// The Board with the agent pinned over a session and its summary, a helper card, and the
    /// hub's Personal agent as an owner, at the Mac's width and the iPhone's, in light and
    /// dark; with `HERDER_SCREENSHOT_DIR` set, written there as `personal-agent-<what>-<device>-<scheme>.png`.
    @Test func drawsThePersonalAgent() async throws {
        for (device, width, height) in [("mac", 760.0, 420.0), ("iphone", 393.0, 520.0)] {
            for scheme in [ColorScheme.dark, .light] {
                guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
                    throw CancellationError()
                }
                var hub = agentMachine()
                hub.hosts = [FleetHost(hostId: "box", hostName: "box", online: true, lastSeen: "")]
                hub.sessions[1].title = "Fix the settings padding"
                hub.sessions[1].projectId = "github.com/acme/app"
                hub.sessions[1].summary = "Fixes the settings page's padding on narrow windows."
                hub.sessions[2].title = "Dark theme for settings"
                hub.sessions[2].projectId = "github.com/acme/app"
                fleet.setMachinesForTesting([hub])
                fleet.personalAgent = PersonalAgent(
                    enabled: true, name: "Juniper", named: true, defaultName: "Collie",
                    prompt: "Merge once CI is green. Ask me before anything touches billing.")
                let tag = "\(device)-\(scheme == .dark ? "dark" : "light")"
                try await shoot(BoardView(fleet: fleet, selection: nil), width: width, height: height, scheme: scheme,
                                named: "personal-agent-board-\(tag)")
                let card = HelperCard(child: ChildRef(sessionId: "01B", task: "Fix the settings padding"), fleet: fleet,
                                      parent: SessionKey(hostId: "box", sessionId: "01A"), open: { _ in })
                    .padding(16)
                try await shoot(card, width: width, height: 200, scheme: scheme, named: "personal-agent-helper-\(tag)")
                try await shoot(PersonalAgentSection(fleet: fleet).padding(16), width: width,
                                height: 200, scheme: scheme, named: "personal-agent-settings-\(tag)")
                // The integration's page, as an owner of home-hub, with box marked 24/7 and the
                // agent waiting.
                let pageHub = machine("h-hub", name: "home-hub", sessions: [],
                                      hosts: [FleetHost(hostId: "box", hostName: "box", online: true, lastSeen: ""),
                                              FleetHost(hostId: "laptop", hostName: "laptop", online: false, lastSeen: "")],
                                      personId: "p1")
                fleet.setMachinesForTesting([pageHub, machine("box", name: "box", sessions: []),
                                             machine("laptop", name: "laptop", sessions: [])])
                fleet.personalAgent?.waiting = "no machine marked 24/7 that has you on it is online: an owner marks one 24/7 on its page in the herder app"
                let alwaysOn = AlwaysOnMachines { host in
                    .hubWork(settings: HubWorkSettings(maxPermission: .fullAccess, alwaysOn: host == "box"))
                }
                await alwaysOn.reload(["box", "laptop"])
                try await shoot(PersonalAgentPage(fleet: fleet, alwaysOn: alwaysOn), width: width,
                                height: 900, scheme: scheme, named: "personal-agent-integration-\(tag)")
            }
        }
    }

    private func shoot(_ content: some View, width: CGFloat, height: CGFloat, scheme: ColorScheme,
                       named name: String) async throws {
        let root = content.frame(width: width, height: height, alignment: .topLeading)
            .layer(.canvas)
            .environment(\.colorScheme, scheme)
            .environment(\.touchLayout, width < 500)
            .environment(\.forcedColorScheme, nil)
        let host = NSHostingView(rootView: root)
        host.appearance = NSAppearance(named: scheme == .dark ? .darkAqua : .aqua)
        host.frame = NSRect(x: 0, y: 0, width: width, height: height)
        let window = NSWindow(contentRect: host.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        for _ in 0..<8 {
            host.layoutSubtreeIfNeeded()
            try await Task.sleep(for: .milliseconds(100))
        }
        let rep = try #require(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: rep)
        let png = try #require(rep.representation(using: .png, properties: [:]))
        let file = "\(name).png"
        Attachment.record(png, named: file)
        if let dir = ProcessInfo.processInfo.environment["HERDER_SCREENSHOT_DIR"] {
            try png.write(to: URL(fileURLWithPath: dir).appendingPathComponent(file))
        }
    }
    #endif
}
