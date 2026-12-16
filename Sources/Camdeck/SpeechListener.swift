import AVFoundation
import NaturalLanguage
import Speech
import os

private let log = Logger(subsystem: "app.camdeck", category: "speech")

/// Why listening can't run, and where the fix lives. No URL means the fix is in the app.
struct ListenProblem: Equatable {
    let message: String
    var settings: URL? = nil

    /// On-device recognition runs inside the Dictation service; with Dictation and Siri both off it refuses.
    static let dictationOff = ListenProblem(
        message: "Turn on Dictation so Camdeck can follow your voice. Speech stays on this Mac.",
        settings: keyboardSettings)
    static let keyboardSettings = URL(string: "x-apple.systempreferences:com.apple.Keyboard-Settings.extension")

    static func privacy(_ pane: String, _ name: String) -> ListenProblem {
        ListenProblem(message: "Camdeck needs \(name) access to follow your voice.",
                      settings: URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_\(pane)"))
    }
}

/// Hears the reader and reports the words, on this Mac only. Audio never leaves the machine:
/// a language without an on-device model is refused rather than sent to a server.
/// Start, stop and both callbacks run on the main thread.
final class SpeechListener: @unchecked Sendable {
    var onWords: (([String]) -> Void)?
    var onFail: ((ListenProblem) -> Void)?
    /// Input loudness, 0...1, about 10 times a second.
    var onLevel: ((Float) -> Void)?

    private let engine = AVAudioEngine()
    private var recognizer: SFSpeechRecognizer?
    private var request: SFSpeechAudioBufferRecognitionRequest?
    private var task: SFSpeechRecognitionTask?
    private var hints: [String] = []
    private var running = false
    private var generation = 0
    private var quickFailures = 0

    /// Nil when both microphone and speech recognition are allowed; otherwise what to turn on.
    static func authorize() async -> ListenProblem? {
        guard await AVCaptureDevice.requestAccess(for: .audio) else { return .privacy("Microphone", "microphone") }
        let status = await withCheckedContinuation { c in
            SFSpeechRecognizer.requestAuthorization { c.resume(returning: $0) }
        }
        guard status == .authorized else { return .privacy("SpeechRecognition", "speech recognition") }
        return nil
    }

    /// The script's own language when the Mac can recognize it, else the system's.
    static func locale(for script: String) -> Locale {
        let current = Locale.current
        guard let lang = NLLanguageRecognizer.dominantLanguage(for: script)?.rawValue,
              lang != current.language.languageCode?.identifier else { return current }
        let matches = SFSpeechRecognizer.supportedLocales().filter { $0.language.languageCode?.identifier == lang }
        return matches.first { $0.region == current.region } ?? matches.first ?? current
    }

    /// Nil when listening started; otherwise why not.
    func start(locale: Locale, hints: [String]) -> ListenProblem? {
        stop()
        guard let r = SFSpeechRecognizer(locale: locale), r.isAvailable else {
            return ListenProblem(message: "Speech recognition isn't available right now.")
        }
        guard r.supportsOnDeviceRecognition else {
            let name = Locale.current.localizedString(forIdentifier: locale.identifier) ?? locale.identifier
            return ListenProblem(message: "Turn on Dictation for \(name) so speech stays on this Mac.",
                                 settings: ListenProblem.keyboardSettings)
        }
        let format = engine.inputNode.outputFormat(forBus: 0)
        guard format.sampleRate > 0, format.channelCount > 0 else { return ListenProblem(message: "No microphone found.") }
        recognizer = r
        self.hints = hints
        running = true
        quickFailures = 0
        beginTask()
        engine.prepare()
        do { try engine.start() } catch {
            stop()
            return ListenProblem(message: "The microphone didn't start. Another app may be holding it.")
        }
        return nil
    }

    func stop() {
        guard running || task != nil else { return }
        running = false
        generation += 1
        task?.cancel()
        request?.endAudio()
        task = nil
        request = nil
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
    }

    /// A recognition task ends on its own after a silence or a time limit. Each end starts a fresh
    /// one so listening lasts the whole script; the prompter matches only the newest words heard.
    private func beginTask() {
        task?.cancel()
        request?.endAudio()
        let req = SFSpeechAudioBufferRecognitionRequest()
        req.shouldReportPartialResults = true
        req.requiresOnDeviceRecognition = true
        req.addsPunctuation = false
        req.taskHint = .dictation
        req.contextualStrings = hints
        request = req
        let input = engine.inputNode
        input.removeTap(onBus: 0)
        input.installTap(onBus: 0, bufferSize: 1024, format: input.outputFormat(forBus: 0), block: Self.tap(into: req) { [weak self] level in
            DispatchQueue.main.async { self?.onLevel?(level) }
        })
        generation += 1
        let gen = generation
        let began = Date()
        task = recognizer?.recognitionTask(with: req) { [weak self] result, error in
            // Partials carry the whole utterance; the matcher only reads the newest few words.
            let words = result?.bestTranscription.segments.suffix(6).map(\.substring)
            let done = error != nil || (result?.isFinal ?? false)
            DispatchQueue.main.async {
                guard let self, self.running, self.generation == gen else { return }
                if let words, !words.isEmpty {
                    self.quickFailures = 0
                    self.onWords?(words)
                }
                guard done else { return }
                let lived = Date().timeIntervalSince(began)
                if let error = error as NSError?, error.domain == "kLSRErrorDomain", error.code == 201 {
                    // "Siri and Dictation are disabled." Retrying can't help; say what to turn on.
                    self.stop()
                    self.onFail?(.dictationOff)
                    return
                }
                if let error = error as NSError? {
                    log.error("task ended after \(lived, format: .fixed(precision: 1))s: \(error.domain, privacy: .public) \(error.code) \(error.localizedDescription, privacy: .public)")
                }
                // A task that ran a while ended on silence or its time limit: normal, start another.
                // One that dies at once, over and over, is broken.
                self.quickFailures = lived < 2 ? self.quickFailures + 1 : 0
                if self.quickFailures >= 5 {
                    self.stop()
                    let code = (error as NSError?).map { " (\($0.domain) \($0.code))" } ?? ""
                    self.onFail?(ListenProblem(message: "Speech recognition stopped\(code)."))
                    return
                }
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) {
                    if self.running, self.generation == gen { self.beginTask() }
                }
            }
        }
    }

    /// Built outside any actor: the tap runs on the audio thread.
    private static func tap(into request: SFSpeechAudioBufferRecognitionRequest,
                            level: @escaping @Sendable (Float) -> Void) -> AVAudioNodeTapBlock {
        var count = 0
        return { buffer, _ in
            request.append(buffer)
            count += 1
            // About every 90 ms at 44.1 kHz: enough for a meter, no main-thread flood.
            guard count % 4 == 0, let samples = buffer.floatChannelData?[0], buffer.frameLength > 0 else { return }
            let n = Int(buffer.frameLength)
            var power: Float = 0
            for i in 0..<n { power += samples[i] * samples[i] }
            let db = 10 * log10(max(power / Float(n), 1e-10))
            level(min(1, max(0, (db + 55) / 40)))
        }
    }
}
