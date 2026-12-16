#if os(macOS)
import AppKit
import Foundation
import Herder
@testable import HerderKit
import SwiftUI
import Testing

/// What a keystroke in the composer costs the main thread, in a long session with skills:
/// typed into the prompt's text view, through SwiftUI's update and layout. Prints
/// `herder-cost composer` lines.
@MainActor
@Suite(.serialized)
struct ComposerCostTests {
    static func cpu() -> UInt64 { clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) }

    @Test func keystrokesInALongSession() async throws {
        let directory = temporaryProfile()
        defer { try? FileManager.default.removeItem(at: directory) }
        guard case .opened(let fleet) = Profile.open(at: directory, client: "test") else {
            throw CancellationError()
        }
        var script = Script(UUID().uuidString, host: "worker")
        let key = script.key
        var worker = machine("worker", name: "Worker", sessions: [key.sessionId])
        worker.sessionSkills = [key.sessionId: (0..<40).map {
            SessionSkill(name: "skill-\($0)", description: "Does thing \($0)", source: .library, path: nil)
        }]
        fleet.setMachinesForTesting([worker])
        fleet.applyForTesting(SessionUpdate(events: longSession(&script, turns: 60, rounds: 3), streaming: []), to: key)
        let drafts = PromptDrafts(directory: directory.appendingPathComponent("drafts"))
        let host = NSHostingView(rootView: NavigationStack { SessionView(fleet: fleet, key: key, drafts: drafts) })
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 700),
                              styleMask: [.titled, .resizable], backing: .buffered, defer: false)
        window.contentView = host
        window.makeKeyAndOrderFront(nil)
        defer { window.orderOut(nil); window.contentView = nil }
        func views<T: NSView>(_ type: T.Type, in view: NSView) -> [T] {
            ((view as? T).map { [$0] } ?? []) + view.subviews.flatMap { views(type, in: $0) }
        }
        #expect(await eventually(within: 10) { views(NSTextView.self, in: host).contains { $0.isEditable && !$0.isFieldEditor } })
        let editor = try #require(views(NSTextView.self, in: host).first { $0.isEditable && !$0.isFieldEditor })
        window.makeFirstResponder(editor)
        // Settled before measuring.
        for _ in 0..<20 { host.layoutSubtreeIfNeeded(); try await Task.sleep(for: .milliseconds(5)) }
        let long = String(repeating: "Refactor the retry worker so that it uses $skill-3 and keeps the queue. ", count: 30)
        for (label, prefix) in [("empty", ""), ("long", long)] {
            editor.string = ""
            editor.insertText(prefix, replacementRange: editor.selectedRange())
            for _ in 0..<20 { host.layoutSubtreeIfNeeded(); try await Task.sleep(for: .milliseconds(5)) }
            // `HERDER_COMPOSER_ROUNDS` types it more times over, for a profiler to sample.
            let rounds = Int(ProcessInfo.processInfo.environment["HERDER_COMPOSER_ROUNDS"] ?? "") ?? 1
            let typed = String(repeating: "Please also check the tests $skill-1 then publish", count: rounds)
            var costs: [UInt64] = []
            for character in typed {
                let start = Self.cpu()
                editor.insertText(String(character), replacementRange: editor.selectedRange())
                // SwiftUI applies the change on the run loop's next turn, then lays out.
                try await Task.sleep(for: .milliseconds(1))
                host.layoutSubtreeIfNeeded()
                try await Task.sleep(for: .milliseconds(1))
                host.layoutSubtreeIfNeeded()
                costs.append(Self.cpu() - start)
            }
            costs.sort()
            let median = costs[costs.count / 2] / 1000
            let p90 = costs[costs.count * 9 / 10] / 1000
            print("herder-cost composer \(label) prompt-chars=\(editor.string.count) keystrokes=\(costs.count) "
                  + "median µs=\(median) p90 µs=\(p90)")
            #expect(editor.string.hasSuffix(typed))
            // On main a keystroke into a long prompt took 63-67 ms here (Debug): the session's
            // composer ran its whole body each time, and the prompt was laid out again for
            // each measuring. 16-18 ms now.
            if label == "long" { #expect(median < 40_000, "a keystroke takes \(median) µs") }
        }
    }
}
#endif
