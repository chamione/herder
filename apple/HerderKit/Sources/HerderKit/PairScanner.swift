import AVFoundation
import Foundation
import Herder
import SwiftUI
#if os(macOS)
import Vision
#endif

#if os(iOS)

/// The camera, filling Add a machine's sheet in its form's place, looking for the QR code
/// `herder claim` or `herder login` prints, or Add a Device shows; hands over the link in it.
// screen: pair-scanner
struct PairScanner: View {
    let scanned: (PairLink) -> Void
    let close: () -> Void

    var body: some View {
        QRScanner(
            hint: "Point the camera at herder’s QR code, on your other device or in a machine’s terminal.",
            rejected: "That QR code is not one of herder’s.",
            otherwise: "Paste the link instead.",
            close: close
        ) { payload in
            guard let link = pairLink(in: payload) else { return false }
            scanned(link)
            return true
        }
    }
}

#endif

/// The camera looking for a QR code `accept` takes: it says whether it took the code's text,
/// and the scanner closes once it does. Full screen on iPhone; a sheet on the Mac, with the
/// Mac's camera.
struct QRScanner: View {
    /// What to point the camera at.
    let hint: String
    /// What a code `accept` does not take is told.
    let rejected: String
    /// What to do instead without a camera, such as "Paste the link instead."
    let otherwise: String
    let close: () -> Void
    let accept: (String) -> Bool
    @State private var camera = QRCamera()

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            if camera.running {
                CameraPreview(session: camera.session).ignoresSafeArea()
                RoundedRectangle(cornerRadius: Radius.xl * 2)
                    .strokeBorder(Theme.text.opacity(0.9), lineWidth: 3)
                    .frame(width: 260, height: 260)
            }
            VStack(spacing: 0) {
                HStack {
                    Text("Scan the QR code").font(Theme.heading).foregroundStyle(Theme.text)
                    Spacer()
                    IconButton(symbol: "xmark", help: "Close", bordered: true, action: close)
                }
                .padding(Theme.margin)
                Spacer()
                Label(camera.error ?? camera.hint ?? hint,
                      systemImage: camera.error == nil ? (camera.hint == nil ? "qrcode.viewfinder" : "exclamationmark.circle")
                          : "exclamationmark.triangle")
                    .font(Theme.body)
                    .foregroundStyle(camera.error == nil ? Theme.text : Theme.failure)
                    .padding(Space.p12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .surface(radius: Radius.lg, fill: Theme.sheet.opacity(0.92))
                    .padding(Theme.margin)
            }
        }
        #if os(macOS)
        .frame(width: 560, height: 460)
        #endif
        .forcedColorScheme()
        .task {
            await camera.start(rejected: rejected, otherwise: otherwise) { payload in
                guard accept(payload) else { return false }
                close()
                return true
            }
        }
        .onDisappear { camera.stop() }
    }
}

#if os(iOS)
/// A capture session that reads QR codes until one holds what its caller takes.
@MainActor
@Observable
private final class QRCamera: NSObject, AVCaptureMetadataOutputObjectsDelegate {
    private(set) var running = false
    private(set) var error: String?
    /// Set once a code was not taken, to say so.
    private(set) var hint: String?
    @ObservationIgnored nonisolated(unsafe) let session = AVCaptureSession()
    @ObservationIgnored private var found: ((String) -> Bool)?
    @ObservationIgnored private var rejected = ""

    func start(rejected: String, otherwise: String, found: @escaping (String) -> Bool) async {
        guard await AVCaptureDevice.requestAccess(for: .video) else {
            error = "herder needs the camera to scan the code: Settings › herder › Camera. Or \(otherwise.lowercasedFirst)"
            return
        }
        guard let device = AVCaptureDevice.default(for: .video),
              let input = try? AVCaptureDeviceInput(device: device),
              session.canAddInput(input)
        else {
            error = "This device has no camera herder can use. \(otherwise)"
            return
        }
        let output = AVCaptureMetadataOutput()
        guard session.canAddOutput(output) else {
            error = "The camera cannot read QR codes. \(otherwise)"
            return
        }
        session.addInput(input)
        session.addOutput(output)
        output.setMetadataObjectsDelegate(self, queue: .main)
        output.metadataObjectTypes = [.qr]
        self.rejected = rejected
        self.found = found
        // `startRunning` blocks until the camera is up: keep it off the main thread.
        await Task.detached { self.session.startRunning() }.value
        running = true
    }

    func stop() {
        found = nil
        Task.detached { self.session.stopRunning() }
    }

    nonisolated func metadataOutput(
        _ output: AVCaptureMetadataOutput, didOutput objects: [AVMetadataObject], from connection: AVCaptureConnection
    ) {
        let payloads = objects.compactMap { ($0 as? AVMetadataMachineReadableCodeObject)?.stringValue }
        // The delegate queue is the main queue.
        MainActor.assumeIsolated { scanned(payloads) }
    }

    private func scanned(_ payloads: [String]) {
        guard let found, !payloads.isEmpty else { return }
        guard payloads.contains(where: found) else {
            hint = rejected
            return
        }
        self.found = nil
    }
}

#else
/// A capture session on the Mac's camera that reads QR codes, with Vision on its frames,
/// until one holds what its caller takes. The Mac's camera has no QR reader of its own.
@MainActor
@Observable
private final class QRCamera: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate {
    private(set) var running = false
    private(set) var error: String?
    /// Set once a code was not taken, to say so.
    private(set) var hint: String?
    @ObservationIgnored nonisolated(unsafe) let session = AVCaptureSession()
    @ObservationIgnored private var found: ((String) -> Bool)?
    @ObservationIgnored private var rejected = ""
    /// Where frames are read: one at a time, late ones dropped.
    @ObservationIgnored private let frames = DispatchQueue(label: "sh.herder.qr-camera")

    func start(rejected: String, otherwise: String, found: @escaping (String) -> Bool) async {
        guard await AVCaptureDevice.requestAccess(for: .video) else {
            error = "herder needs the camera to scan the code: System Settings › Privacy & Security › Camera. "
                + "Or \(otherwise.lowercasedFirst)"
            return
        }
        guard let device = AVCaptureDevice.default(for: .video),
              let input = try? AVCaptureDeviceInput(device: device),
              session.canAddInput(input)
        else {
            error = "This Mac has no camera herder can use. \(otherwise)"
            return
        }
        let output = AVCaptureVideoDataOutput()
        output.alwaysDiscardsLateVideoFrames = true
        guard session.canAddOutput(output) else {
            error = "The camera cannot read QR codes. \(otherwise)"
            return
        }
        session.addInput(input)
        session.addOutput(output)
        output.setSampleBufferDelegate(self, queue: frames)
        self.rejected = rejected
        self.found = found
        // `startRunning` blocks until the camera is up: keep it off the main thread.
        await Task.detached { self.session.startRunning() }.value
        running = true
    }

    func stop() {
        found = nil
        Task.detached { self.session.stopRunning() }
    }

    nonisolated func captureOutput(
        _ output: AVCaptureOutput, didOutput sampleBuffer: CMSampleBuffer, from connection: AVCaptureConnection
    ) {
        guard let pixels = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
        let payloads = QRImage.payloads(in: VNImageRequestHandler(cvPixelBuffer: pixels))
        guard !payloads.isEmpty else { return }
        Task { @MainActor in self.scanned(payloads) }
    }

    private func scanned(_ payloads: [String]) {
        guard let found, !payloads.isEmpty else { return }
        guard payloads.contains(where: found) else {
            hint = rejected
            return
        }
        self.found = nil
    }
}
#endif

private extension String {
    /// The string with its first letter lowercased, to follow "Or".
    var lowercasedFirst: String { prefix(1).lowercased() + dropFirst() }
}

#if os(iOS)
/// The camera's live picture.
private struct CameraPreview: UIViewRepresentable {
    let session: AVCaptureSession

    func makeUIView(context: Context) -> PreviewView {
        let view = PreviewView()
        view.preview.session = session
        view.preview.videoGravity = .resizeAspectFill
        return view
    }

    func updateUIView(_ view: PreviewView, context: Context) {}

    final class PreviewView: UIView {
        override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
        // `layerClass` makes the layer a preview layer.
        var preview: AVCaptureVideoPreviewLayer { layer as! AVCaptureVideoPreviewLayer }
    }
}
#else
/// The camera's live picture.
private struct CameraPreview: NSViewRepresentable {
    let session: AVCaptureSession

    func makeNSView(context: Context) -> NSView {
        let view = NSView()
        let preview = AVCaptureVideoPreviewLayer(session: session)
        preview.videoGravity = .resizeAspectFill
        view.layer = preview
        view.wantsLayer = true
        return view
    }

    func updateNSView(_ view: NSView, context: Context) {}
}
#endif
