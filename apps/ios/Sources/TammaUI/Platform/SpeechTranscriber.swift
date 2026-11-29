#if os(iOS) && canImport(Speech)
import AVFoundation
import Speech

/// Push-to-talk dictation with Apple Speech, forced on-device
/// (`requiresOnDeviceRecognition`) — audio never leaves the phone. The transcript only fills
/// the editable draft; it is never sent automatically.
@MainActor
public final class OnDeviceSpeechTranscriber {
    private let recognizer: SFSpeechRecognizer?
    private let engine = AVAudioEngine()
    private var request: SFSpeechAudioBufferRecognitionRequest?
    private var task: SFSpeechRecognitionTask?

    public init(locale: Locale) {
        recognizer = SFSpeechRecognizer(locale: locale)
    }

    public var isAvailable: Bool { recognizer?.supportsOnDeviceRecognition == true }

    public func start(onText: @escaping @MainActor (String) -> Void) throws {
        guard let recognizer, recognizer.supportsOnDeviceRecognition else { return }
        let req = SFSpeechAudioBufferRecognitionRequest()
        req.requiresOnDeviceRecognition = true
        req.shouldReportPartialResults = true
        request = req
        let input = engine.inputNode
        input.installTap(onBus: 0, bufferSize: 1024, format: input.outputFormat(forBus: 0)) { buffer, _ in req.append(buffer) }
        engine.prepare()
        try engine.start()
        task = recognizer.recognitionTask(with: req) { result, _ in
            guard let text = result?.bestTranscription.formattedString else { return }
            Task { @MainActor in onText(text) }
        }
    }

    public func stop() {
        engine.stop()
        engine.inputNode.removeTap(onBus: 0)
        request?.endAudio()
        task?.cancel()
        request = nil
        task = nil
    }
}
#endif
