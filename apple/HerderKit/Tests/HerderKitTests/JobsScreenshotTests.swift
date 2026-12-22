#if os(macOS)
import AppKit
import Foundation
import Herder
@testable import HerderKit
import SwiftUI
import Testing

/// Draws a hub's Jobs, a job's page with its runs, the New job sheet, and Jobs as a member
/// sees them, at the Mac's width and at the iPhone's, in light and dark. Attaches each; with
/// `HERDER_SCREENSHOT_DIR` set, also writes them there as `jobs-<screen>-<device>-<scheme>.png`.
@MainActor @Suite(.serialized) struct JobsScreenshotTests {
    private static let devices: [(name: String, width: CGFloat)] = [("mac", 1040), ("iphone", 393)]
    private static let schemes: [ColorScheme] = [.dark, .light]

    private func fleet(member: Bool = false) throws -> Fleet {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CancellationError()
        }
        fleet.setMachinesForTesting(hubLoginFleetMachines(member: member))
        return fleet
    }

    @Test func drawsTheJobs() async throws {
        for device in Self.devices {
            for scheme in Self.schemes {
                let jobs = JobFixtures.Hub().model()
                await jobs.reloadIntegration()
                await jobs.reload()
                // trash-can-01 is marked 24/7, work-mbp is not.
                let alwaysOn = AlwaysOnMachines { host in
                    .hubWork(settings: HubWorkSettings(maxPermission: .fullAccess, alwaysOn: host == "trash-can-01"))
                }
                try await shoot(JobsPage(fleet: try fleet(), jobs: jobs, alwaysOn: alwaysOn), width: device.width,
                                height: device.width > 500 ? 1000 : 1500,
                                scheme: scheme, named: "jobs-list-\(device.name)")
                await jobs.reload("j-nightly")
                try await shoot(JobPage(fleet: try fleet(), jobs: jobs, id: "j-nightly"), width: device.width,
                                height: device.width > 500 ? 1100 : 1800, scheme: scheme, named: "jobs-job-\(device.name)")
            }
        }
    }

    @Test func drawsTheJobsAsAMember() async throws {
        let jobs = JobFixtures.Hub().model()
        await jobs.reloadIntegration()
        await jobs.reload()
        try await shoot(JobsPage(fleet: try fleet(member: true), jobs: jobs), width: 1040, height: 820, scheme: .dark,
                        named: "jobs-member-mac")
    }

    /// Scheduled jobs while off: what it does, and Turn on.
    @Test func drawsTurningScheduledJobsOn() async throws {
        for device in Self.devices {
            for scheme in Self.schemes {
                let jobs = JobFixtures.Hub(enabled: false).model()
                await jobs.reloadIntegration()
                try await shoot(JobsPage(fleet: try fleet(), jobs: jobs), width: device.width, height: device.width > 500 ? 520 : 800,
                                scheme: scheme, named: "jobs-setup-\(device.name)")
            }
        }
    }

    /// Integrations with its Scheduled jobs row, on for the home hub.
    @Test func drawsScheduledJobsInIntegrations() async throws {
        let model = JobFixtures.Hub().model()
        await model.reloadIntegration()
        for device in Self.devices {
            for scheme in Self.schemes {
                let view = IntegrationsView(fleet: try fleet(), sheet: .constant(nil), jobs: ["h-hub": model])
                try await shoot(view, width: device.width, height: 600, scheme: scheme, named: "jobs-integrations-\(device.name)")
            }
        }
    }

    @Test func drawsTheNewJobSheet() async throws {
        for scheme in Self.schemes {
            let jobs = JobFixtures.Hub().model()
            var form = JobForm(project: "herder")
            form.timezone = "Europe/Vilnius"
            let sheet = JobSheet(fleet: try fleet(), jobs: jobs, hubName: "home-hub",
                                 editing: JobEditing(scheduleId: nil, form: form))
            try await shoot(sheet, width: 560, height: 900, scheme: scheme, named: "jobs-new-mac")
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
        for _ in 0..<5 {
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
}
#endif
