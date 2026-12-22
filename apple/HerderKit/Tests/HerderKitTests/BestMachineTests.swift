import Foundation
import Herder
@testable import HerderKit
import Testing
#if os(macOS)
import AppKit
import SwiftUI
#endif

/// Best machine in a project's draft (P39.2): the hub that places it, a request of yours still
/// waiting, what the draft says at each state, and the draft as it waits.
@MainActor struct BestMachineTests {
    static func placement(_ state: PlacementState, person: PersonId = "p1") -> Placement {
        Placement(placementId: "pl1", personId: person, projectId: "p-api", provider: "claude", needs: [],
                  requestedAt: "2026-12-21T10:00:00Z", state: state)
    }

    /// box with the api project and a Claude account, and home-hub over it, which `placements`.
    static func machines(placements: [Placement] = [], hubConnected: Bool = true) -> [Machine] {
        let api = Project(projectId: "p-api", name: "api", paths: [], defaultPermissionMode: nil, defaultAccount: nil,
                          setupCommand: nil)
        let account = Account(accountId: "main", provider: "claude", label: "Main", configDir: nil, email: nil, usage: [])
        var hub = machine("h-hub", name: "home-hub", sessions: [],
                          hosts: [FleetHost(hostId: "box", hostName: "box", online: true, lastSeen: "2026-12-21T10:00:00Z")],
                          personId: "p1", connection: hubConnected ? .connected : .connecting)
        hub.placements = placements
        return [machine("box", name: "box", sessions: [], projects: [api], accounts: [account]), hub]
    }

    @Test func theConnectedHubPlacesIt() {
        #expect(BestMachine.hub(in: Self.machines())?.hostId == "h-hub")
        #expect(BestMachine.hub(in: Self.machines(hubConnected: false)) == nil)
        // The menu says it goes to the 24/7 machines.
        #expect(BestMachine.detail.contains("24/7"))
    }

    @Test func yourRequestStillWaitingForTheProjectIsPickedUpAgain() {
        let waiting = Self.placement(.waiting(reason: .notCloned, message: "no online machine has api cloned"))
        #expect(BestMachine.pending(for: "p-api", in: Self.machines(placements: [waiting])) == waiting)
        // Not another project's, not someone else's, and not one already placed.
        #expect(BestMachine.pending(for: "p-web", in: Self.machines(placements: [waiting])) == nil)
        let theirs = Self.placement(.waiting(reason: .noRoom, message: "full"), person: "p2")
        #expect(BestMachine.pending(for: "p-api", in: Self.machines(placements: [theirs])) == nil)
        let placed = Self.placement(.placed(hostId: "box", sessionId: "s1"))
        #expect(BestMachine.pending(for: "p-api", in: Self.machines(placements: [placed])) == nil)
    }

    @Test func theDraftSaysWhyItWaitsThenWhereItStartsThenOpensTheSession() {
        let machines = Self.machines()
        let asking = BestMachine.status(of: nil, in: machines)
        #expect(asking.text == "Finding the best machine…" && !asking.waiting)
        let waiting = Self.placement(.waiting(reason: .notCloned, message: "no online machine has api cloned"))
        let waits = BestMachine.status(of: waiting, in: machines)
        #expect(waits.text == "Waiting: no online machine has api cloned" && waits.waiting)
        let starting = BestMachine.status(of: Self.placement(.starting(hostId: "box")), in: machines)
        #expect(starting.text == "Starting a session on box…" && !starting.waiting)
        // A machine this device is not paired with goes by the name its hub lists.
        #expect(BestMachine.name(of: "box", in: [machines[1]]) == "box")
        let placed = Self.placement(.placed(hostId: "box", sessionId: "s1"))
        #expect(BestMachine.latest(waiting, in: Self.machines(placements: [placed])) == placed)
        #expect(BestMachine.session(of: placed, in: machines) == SessionKey(hostId: "box", sessionId: "s1"))
        // On a machine this device is not paired with, it opens through the hub.
        #expect(BestMachine.session(of: placed, in: [machines[1]]) == SessionKey(hostId: "h-hub", sessionId: "s1"))
        #expect(BestMachine.session(of: waiting, in: machines) == nil)
    }

    #if os(macOS)
    /// The draft with a request of yours waiting on Best machine, with why and Cancel, at the
    /// Mac's width and the iPhone's, in light and dark; with `HERDER_SCREENSHOT_DIR` set, written
    /// there as `best-machine-waiting-<device>-<scheme>.png`.
    @Test func drawsTheDraftWaitingForTheBestMachine() async throws {
        let waiting = Self.placement(.waiting(reason: .notCloned, message: "no online machine has api cloned"))
        for (device, width, height) in [("mac", 900.0, 640.0), ("iphone", 393.0, 760.0)] {
            for scheme in [ColorScheme.dark, .light] {
                guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
                    throw CancellationError()
                }
                fleet.setMachinesForTesting(Self.machines(placements: [waiting]))
                let draft = DraftSessionView(fleet: fleet, draft: Draft(hostId: "box", projectId: "p-api"),
                                             created: { _ in }, moved: { _ in })
                try await shoot(draft, width: width, height: height, scheme: scheme,
                                named: "best-machine-waiting-\(device)")
            }
        }
    }

    /// A project's draft with a hub connected, on Best machine before anything is picked; with
    /// `HERDER_SCREENSHOT_DIR` set, written there as `best-machine-default-<device>-<scheme>.png`.
    @Test func drawsTheDraftOnTheBestMachineByDefault() async throws {
        for (device, width, height) in [("mac", 900.0, 640.0), ("iphone", 393.0, 760.0)] {
            for scheme in [ColorScheme.dark, .light] {
                guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
                    throw CancellationError()
                }
                fleet.setMachinesForTesting(Self.machines())
                let draft = DraftSessionView(fleet: fleet, draft: Draft(hostId: "box", projectId: "p-api"),
                                             created: { _ in }, moved: { _ in })
                try await shoot(draft, width: width, height: height, scheme: scheme,
                                named: "best-machine-default-\(device)")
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
        let file = "\(name)-\(scheme == .dark ? "dark" : "light").png"
        Attachment.record(png, named: file)
        if let dir = ProcessInfo.processInfo.environment["HERDER_SCREENSHOT_DIR"] {
            try png.write(to: URL(fileURLWithPath: dir).appendingPathComponent(file))
        }
    }
    #endif
}
