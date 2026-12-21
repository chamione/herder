#if os(macOS)
import AppKit
import Foundation
@testable import HerderKit
import SwiftUI
import Testing
import WebKit

/// What inline Mermaid diagrams cost in a thread: how long they take to show, how much of the
/// main thread they take meanwhile and the longest it stalls, and how many web views and web
/// content processes they run; the first time they are drawn, and again as a scroll draws them
/// anew. Prints `herder-cost mermaid` lines.
@MainActor
@Suite(.serialized)
struct MermaidCostTests {
    /// Whether each of `sources`' diagrams is kept as a picture.
    private func pictured(_ sources: [String]) -> Bool {
        sources.allSatisfy { source in
            guard case .diagram(let svg, _) = MermaidRenderer.shared.cached(source) else { return false }
            return MermaidRenderer.shared.hasPicture(of: svg)
        }
    }

    @Test func diagramsInAThread() async throws {
        let count = 6
        let sources = (0..<count).map { "flowchart LR\n  A\($0)[Build \($0)] --> B\($0){Pass?}\n  B\($0) -->|yes| C\($0)[Ship]\n  B\($0) -->|no| A\($0)" }
        for source in sources {
            guard case .diagram = await MermaidRenderer.shared.render(source) else {
                Issue.record("\(source) did not render")
                return
            }
        }
        for round in ["first", "again"] {
            let diagrams = VStack(spacing: 8) {
                ForEach(sources, id: \.self) { MermaidBlock(source: $0) }
            }
            .frame(width: 390)
            let host = NSHostingView(rootView: diagrams)
            let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 390, height: 2600), styleMask: [.titled],
                                  backing: .buffered, defer: false)
            window.contentView = host
            // WebKit paints only a window on a screen: this one goes behind every other.
            window.setFrameOrigin(NSScreen.main?.visibleFrame.origin ?? .zero)
            window.orderBack(nil)
            let start = ContinuousClock.now
            let cpu = WebViewCost.cpu()
            var stall = Duration.zero
            var tick = ContinuousClock.now
            var shown: Duration?
            var webViews = 0
            var processes = Set<Int32>()
            // Ends as soon as the diagrams show; a loaded CI runner can stall far longer than that.
            while ContinuousClock.now - start < .seconds(300) {
                host.layoutSubtreeIfNeeded()
                let webs = WebViewCost.webViews(in: host)
                webViews = max(webViews, webs.count)
                processes.formUnion(webs.compactMap { $0.value(forKey: "_webProcessIdentifier") as? Int32 }.filter { $0 > 0 })
                // Shown: each diagram's page loaded, or drawn as its picture.
                if shown == nil, webs.allSatisfy({ !$0.isLoading && $0.estimatedProgress >= 1 }) {
                    shown = ContinuousClock.now - start
                }
                // The first round runs on until every picture is taken: a loaded runner can take
                // seconds to snapshot them all.
                if shown != nil, round == "again" || pictured(sources) { break }
                try await Task.sleep(for: .milliseconds(1))
                stall = max(stall, ContinuousClock.now - tick)
                tick = .now
            }
            let main = (WebViewCost.cpu() - cpu) / 1_000_000
            print("herder-cost mermaid \(round) diagrams=\(count) shown ms=\(shown.map(WebViewCost.ms) ?? -1) "
                  + "main-thread-cpu ms=\(main) longest-stall ms=\(WebViewCost.ms(stall)) web-views=\(webViews) "
                  + "processes=\(processes.count)")
            #expect(shown != nil)
            if round == "first" { #expect(pictured(sources), "not every diagram was pictured") }
            if round == "again" {
                // Each diagram is the picture it left: no web view, no process.
                #expect(webViews == 0)
                if let dir = ProcessInfo.processInfo.environment["HERDER_SCREENSHOT_DIR"],
                   let bitmap = host.bitmapImageRepForCachingDisplay(in: host.bounds) {
                    host.cacheDisplay(in: host.bounds, to: bitmap)
                    try bitmap.representation(using: .png, properties: [:])?
                        .write(to: URL(fileURLWithPath: dir).appendingPathComponent("mermaid-pictured.png"))
                }
            }
            window.contentView = nil
            window.orderOut(nil)
        }
    }
}

enum WebViewCost {
    static func cpu() -> UInt64 { clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) }

    static func ms(_ duration: Duration) -> Int {
        Int(duration.components.seconds * 1000 + duration.components.attoseconds / 1_000_000_000_000_000)
    }

    static func webViews(in view: NSView) -> [WKWebView] {
        if let web = view as? WKWebView { return [web] }
        return view.subviews.flatMap(webViews(in:))
    }
}
#endif
