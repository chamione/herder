import CoreImage
import CoreImage.CIFilterBuiltins
import Foundation
@testable import HerderKit
import ImageIO
import Testing
import UniformTypeIdentifiers

struct QRImageTests {
    #if targetEnvironment(simulator)
    static let simulator = true
    #else
    static let simulator = false
    #endif

    /// A PNG of the QR code of `text`, as a screenshot of a router's page holds it.
    static func png(_ text: String) throws -> Data {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(text.utf8)
        let code = try #require(filter.outputImage).transformed(by: CGAffineTransform(scaleX: 8, y: 8))
        let image = try #require(CIContext().createCGImage(code, from: code.extent))
        let data = NSMutableData()
        let destination = try #require(CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil))
        CGImageDestinationAddImage(destination, image, nil)
        #expect(CGImageDestinationFinalize(destination))
        return data as Data
    }

    /// The WireGuard config a UniFi gateway's QR code holds is read back from a screenshot.
    @Test(.disabled(if: simulator, "Vision's barcode reader may not run in the simulator"))
    func readsAWireGuardConfigFromAScreenshotOfItsCode() throws {
        let config = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\nAddress = 192.168.3.2/32\n\n"
            + "[Peer]\nPublicKey = HIgo9xNzJMWLKASShiTqIybxZ0U3wGLiUeJ1PKf8ykw=\nAllowedIPs = 192.168.1.0/24\n"
            + "Endpoint = home.example.net:51820\n"
        let payloads = QRImage.payloads(in: try Self.png(config))
        #expect(payloads == [config])
        #expect(payloads.allSatisfy(isWireGuardConfig))
        #expect(QRImage.payloads(in: Data("not an image".utf8)).isEmpty)
    }
}
