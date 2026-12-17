#if os(macOS)
import AppKit
import Foundation
import Herder
@testable import HerderKit
import SwiftUI
import Testing
import WebKit

/// What artifact pages cost as cards in a thread: how long the cards take to show their pages,
/// how much of the main thread they take meanwhile and the longest it stalls, and how many web
/// views and web content processes they run; the first time they are drawn, and again as a
/// scroll draws them anew. Prints `herder-cost web` lines.
@MainActor
@Suite(.serialized)
struct WebViewCostTests {
    /// The daemon's rendering of a React artifact, as a card's page is.
    static let page: Data = {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("crates/herder-ffi/fixtures/demo/deploy-card-preview.html")
        return (try? Data(contentsOf: url)) ?? Data()
    }()

    static func cpu() -> UInt64 { clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) }

    static func ms(_ duration: Duration) -> Int {
        Int(duration.components.seconds * 1000 + duration.components.attoseconds / 1_000_000_000_000_000)
    }

    /// A session that published `count` React artifacts, each a page of its own.
    static func fleet(count: Int) throws -> (Fleet, SessionKey) {
        guard case .opened(let fleet) = Profile.open(at: temporaryProfile(), client: "test") else {
            throw CancellationError()
        }
        var script = Script("01WEB", host: "studio")
        var events = [script.event(created())]
        for index in 0..<count {
            let attachment = Attachment(attachmentId: "01TSX\(index)", mediaType: "application/octet-stream", size: 1800,
                                        name: "card-\(index).tsx")
            events.append(script.event(.artifactPublished(title: "Card \(index)", attachment: attachment, version: nil,
                                                          url: nil, expiresAt: nil)))
            fleet.setAttachmentForTesting(attachment.attachmentId, Data("export default () => null".utf8))
            fleet.setPreviewForTesting(attachment.attachmentId, page + Data("<!-- \(index) -->".utf8))
        }
        fleet.applyForTesting(SessionUpdate(events: events, streaming: []), to: script.key)
        return (fleet, script.key)
    }

    @Test func cardsInAThread() async throws {
        let count = 6
        let (fleet, key) = try Self.fleet(count: count)
        let artifacts = fleet.artifacts(of: key)
        #expect(artifacts.count == count)
        // Kept by the transcript across its rows, as `SessionView` keeps it.
        let kept = PageHeights()
        for round in ["first", "again"] {
            let cards = VStack(spacing: 8) {
                ForEach(artifacts, id: \.id) { ArtifactBlock(artifact: $0, fleet: fleet, key: key) }
            }
            .environment(\.pageHeights, kept)
            .frame(width: 390)
            let host = NSHostingView(rootView: cards)
            let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 390, height: 2600), styleMask: [.titled],
                                  backing: .buffered, defer: false)
            window.contentView = host
            // WebKit paints only a window on a screen: this one goes behind every other.
            window.setFrameOrigin(NSScreen.main?.visibleFrame.origin ?? .zero)
            window.orderBack(nil)
            let start = ContinuousClock.now
            let cpu = Self.cpu()
            // The longest the main thread went without coming back to this loop: a hang's length.
            var stall = Duration.zero
            var tick = ContinuousClock.now
            var shown: Duration?
            var webViews = 0
            var processes = Set<Int32>()
            // Ends as soon as the pages show, in seconds; CI's runner, under the whole suite,
            // stalled the main thread for 72 s before WebKit had loaded them.
            while ContinuousClock.now - start < .seconds(300) {
                host.layoutSubtreeIfNeeded()
                let webs = Self.webViews(in: host)
                webViews = max(webViews, webs.count)
                processes.formUnion(webs.compactMap { $0.value(forKey: "_webProcessIdentifier") as? Int32 }.filter { $0 > 0 })
                // Shown: each card measured, and each page loaded or drawn as its picture.
                if shown == nil, artifacts.allSatisfy({ kept.heights[$0.attachment.attachmentId] != nil }),
                   webs.allSatisfy({ !$0.isLoading && $0.estimatedProgress >= 1 }) {
                    shown = ContinuousClock.now - start
                }
                // The first round runs on until each page has its picture: on CI's loaded runner
                // they came more than 3 s after the pages showed.
                if let shown, round == "again" || kept.pictures.count == count
                    || ContinuousClock.now - start > shown + .seconds(60) { break }
                try await Task.sleep(for: .milliseconds(1))
                stall = max(stall, ContinuousClock.now - tick)
                tick = .now
            }
            let main = (Self.cpu() - cpu) / 1_000_000
            print("herder-cost web \(round) cards=\(count) shown ms=\(shown.map(Self.ms) ?? -1) main-thread-cpu ms=\(main) "
                  + "longest-stall ms=\(Self.ms(stall)) web-views=\(webViews) processes=\(processes.count)")
            #expect(shown != nil)
            if round == "again" {
                // Each card is the picture its page left: no web view, no process.
                #expect(webViews == 0)
                if let dir = ProcessInfo.processInfo.environment["HERDER_SCREENSHOT_DIR"],
                   let bitmap = host.bitmapImageRepForCachingDisplay(in: host.bounds) {
                    host.cacheDisplay(in: host.bounds, to: bitmap)
                    try bitmap.representation(using: .png, properties: [:])?
                        .write(to: URL(fileURLWithPath: dir).appendingPathComponent("artifact-cards-pictured.png"))
                }
            }
            window.contentView = nil
            window.orderOut(nil)
        }
        #expect(kept.pictures.count == count, "each card's page has its picture")
        if let dir = ProcessInfo.processInfo.environment["HERDER_SCREENSHOT_DIR"],
           let picture = artifacts.first.flatMap({ kept.pictures[$0.attachment.attachmentId] }) {
            try NSBitmapImageRep(cgImage: picture.image).representation(using: .png, properties: [:])?
                .write(to: URL(fileURLWithPath: dir).appendingPathComponent("artifact-card-page.png"))
        }
    }

    /// What a card's body costs the main thread each time it runs: its page as text.
    @Test func cardBody() {
        let rounds = 50
        let start = Self.cpu()
        for _ in 0..<rounds { _ = String(decoding: Self.page, as: UTF8.self) }
        print("herder-cost web card-body bytes=\(Self.page.count) decode µs=\((Self.cpu() - start) / UInt64(rounds) / 1000)")
    }

    static func webViews(in view: NSView) -> [WKWebView] {
        if let web = view as? WKWebView { return [web] }
        return view.subviews.flatMap(webViews(in:))
    }
}
#endif
