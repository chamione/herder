import CoreGraphics
import Foundation
import ImageIO
import Vision

/// The QR codes in a picture: a screenshot of a router's page, or a camera frame.
enum QRImage {
    /// The texts of the QR codes in the image `data` holds (PNG, JPEG, TIFF, HEIC…); none for
    /// data that is no image.
    static func payloads(in data: Data) -> [String] {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil),
              let image = CGImageSourceCreateImageAtIndex(source, 0, nil)
        else { return [] }
        return payloads(in: VNImageRequestHandler(cgImage: image))
    }

    /// The texts of the QR codes `handler`'s image holds.
    static func payloads(in handler: VNImageRequestHandler) -> [String] {
        let request = VNDetectBarcodesRequest()
        request.symbologies = [.qr]
        do {
            try handler.perform([request])
        } catch {
            return []
        }
        return (request.results ?? []).compactMap(\.payloadStringValue)
    }
}
