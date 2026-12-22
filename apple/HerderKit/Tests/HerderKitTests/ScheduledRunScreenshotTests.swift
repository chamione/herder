#if os(macOS)
import AppKit
import Foundation
import Herder
@testable import HerderKit
import SwiftUI
import Testing

/// Draws the Board while a scheduled job's runs are on devbox: last night's, done, left out, as
/// its job's run history opens it; this week's audit, waiting on an approval, listed with what it
/// asks until that is answered. The Mac window and the iPhone's width; attaches each, and with
/// `HERDER_SCREENSHOT_DIR` set also writes them there.
@MainActor @Suite(.serialized) struct ScheduledRunScreenshotTests {
    @Test func theBoardLeavesOutARunUnlessItNeedsYou() async throws {
        let fleet = try await sampleFleet()
        #expect(fleet.lists.board().map(\.lead.title).sorted() == ["Tidy the README badges", "Weekly dependency audit"])
        try await shoot(window(fleet), size: CGSize(width: 1100, height: 640), named: "scheduled-runs-mac.png")
        let board = BoardView(fleet: fleet, query: "").background(.ground)
        try await shoot(board, size: CGSize(width: 390, height: 640), named: "scheduled-runs-iphone.png")
    }

    private func window(_ fleet: Fleet) -> some View {
        DesktopShell(fleet: fleet, sheet: .constant(nil), item: .constant(.board), pages: .constant(PageStack()),
                     session: .constant(nil), draft: .constant(nil), people: FleetPeople(fleet: fleet), opened: { _ in },
                     perform: { _ in })
    }

    /// studio with a task of its own; devbox with two runs of scheduled jobs, one done and one
    /// waiting on an approval.
    private func sampleFleet() async throws -> Fleet {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CancellationError()
        }
        let api = "github.com/acme/api"
        let project = Project(projectId: api, name: "api", paths: [], defaultPermissionMode: nil, defaultAccount: nil,
                              setupCommand: nil)
        // Host, session, title, its job's run, and what it last did.
        let sessions: [(HostId, String, String, RunRef?, EventBody?)] = [
            ("studio", "01K00000000000000000000001", "Tidy the README badges", nil, nil),
            ("devbox", "01K00000000000000000000002", "Nightly herder improvements",
             RunRef(scheduleId: "01JNIGHTLY0000000000000000", runId: "01JNIGHTLYRUN0000000000000"), nil),
            ("devbox", "01K00000000000000000000003", "Weekly dependency audit",
             RunRef(scheduleId: "01JWEEKLY00000000000000000", runId: "01JWEEKLYRUN00000000000000"),
             .approvalRequested(approvalId: "a", turnId: "t", toolCallId: "i", summary: "Run pnpm audit --fix",
                                routedTo: .user, reason: nil, secret: nil, secretRequest: nil)),
        ]
        var studio = machine("studio", name: "studio", sessions: [sessions[0].1], projects: [project])
        var devbox = machine("devbox", name: "devbox", sessions: [sessions[1].1, sessions[2].1], projects: [project])
        for index in studio.sessions.indices { studio.sessions[index].projectId = api }
        for index in devbox.sessions.indices {
            devbox.sessions[index].projectId = api
            devbox.sessions[index].scheduleRun = sessions[index + 1].3
        }
        fleet.setMachinesForTesting([studio, devbox])
        for (host, id, title, _, last) in sessions {
            var script = Script(id, host: host)
            var events = [script.event(created()), script.event(.titleChanged(title: title, source: .auto))]
            if let last { events.append(script.event(last)) }
            fleet.applyForTesting(SessionUpdate(events: events, streaming: []), to: script.key)
        }
        // The lists rebuild a moment after the sessions change, once the main actor is free.
        let rebuilt = await eventually { fleet.lists.board().count == 2 && !fleet.lists.requests.isEmpty }
        try #require(rebuilt)
        return fleet
    }

    private func shoot(_ content: some View, size: CGSize, named name: String) async throws {
        let view = content
            .frame(width: size.width, height: size.height)
            .environment(\.colorScheme, .dark)
        let host = NSHostingView(rootView: view)
        host.appearance = NSAppearance(named: .darkAqua)
        host.frame = NSRect(origin: .zero, size: size)
        let window = NSWindow(contentRect: host.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        for _ in 0..<5 {
            host.layoutSubtreeIfNeeded()
            try await Task.sleep(for: .milliseconds(100))
        }
        let rep = try #require(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: rep)
        let png = try #require(rep.representation(using: .png, properties: [:]))
        Attachment.record(png, named: name)
        if let dir = ProcessInfo.processInfo.environment["HERDER_SCREENSHOT_DIR"] {
            try png.write(to: URL(fileURLWithPath: dir).appendingPathComponent(name))
        }
    }
}
#endif
