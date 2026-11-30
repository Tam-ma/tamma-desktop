#if os(iOS)
import AVFoundation
import SwiftUI

struct PairingScanner: UIViewControllerRepresentable {
    @Environment(\.locale) private var locale
    var scanned: (String) -> Void
    func makeUIViewController(context: Context) -> ScannerController {
        let controller = ScannerController()
        controller.scanned = scanned
        controller.unavailableMessage = String(localized: "Camera unavailable. Allow camera access in Settings or paste the pairing link.", bundle: .module, locale: locale)
        return controller
    }
    func updateUIViewController(_ controller: ScannerController, context: Context) {}
}

// Configure once before starting. AVFoundation start/stop calls block, so serialize them off the UI thread.
private final class ScannerSession: @unchecked Sendable {
    let capture = AVCaptureSession()
    private let queue = DispatchQueue(label: "app.tamma.companion.camera")
    func setRunning(_ running: Bool) {
        queue.async { [self] in
            if running { capture.startRunning() } else { capture.stopRunning() }
        }
    }
}

final class ScannerController: UIViewController, @preconcurrency AVCaptureMetadataOutputObjectsDelegate {
    var unavailableMessage = ""
    var scanned: ((String) -> Void)?
    private let cameraSession = ScannerSession()
    private var session: AVCaptureSession { cameraSession.capture }
    private var preview: AVCaptureVideoPreviewLayer?
    override func viewDidLoad() {
        super.viewDidLoad()
        Task {
            guard await AVCaptureDevice.requestAccess(for: .video),
                  let camera = AVCaptureDevice.default(for: .video),
                  let input = try? AVCaptureDeviceInput(device: camera),
                  session.canAddInput(input) else { showUnavailable(); return }
            session.addInput(input)
            let output = AVCaptureMetadataOutput()
            guard session.canAddOutput(output) else { showUnavailable(); return }
            session.addOutput(output)
            output.setMetadataObjectsDelegate(self, queue: .main)
            guard output.availableMetadataObjectTypes.contains(.qr) else { showUnavailable(); return }
            output.metadataObjectTypes = [.qr]
            let layer = AVCaptureVideoPreviewLayer(session: session)
            layer.videoGravity = .resizeAspectFill
            view.layer.addSublayer(layer)
            layer.frame = view.bounds
            preview = layer
            if view.window != nil { cameraSession.setRunning(true) }
        }
    }
    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        if preview != nil { cameraSession.setRunning(true) }
    }
    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        cameraSession.setRunning(false)
    }
    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        preview?.frame = view.bounds
    }
    private func showUnavailable() {
        let label = UILabel(frame: view.bounds.insetBy(dx: 24, dy: 0))
        label.numberOfLines = 0
        label.textAlignment = .center
        label.text = unavailableMessage
        view.addSubview(label)
    }
    func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput objects: [AVMetadataObject], from connection: AVCaptureConnection) {
        guard let value = (objects.first as? AVMetadataMachineReadableCodeObject)?.stringValue else { return }
        scanned?(value)
        scanned = nil
    }
}
#endif
