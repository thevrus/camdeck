import Foundation
import FoundationModels
import UVCKit

/// Runs plain-language requests against the camera: Apple's on-device model picks tools (one per CameraCommand),
/// the keyword parser is the fallback. Everything happens on this Mac.
/// Docs: developer.apple.com/documentation/foundationmodels/expanding-generation-with-tool-calling
@MainActor
enum CameraAgent {
    /// Nil when the on-device model can be used; otherwise a short reason for the UI.
    static var unavailableReason: String? {
        switch SystemLanguageModel.default.availability {
        case .available: return nil
        case .unavailable(.appleIntelligenceNotEnabled): return "Turn on Apple Intelligence in System Settings for free-form requests."
        case .unavailable(.deviceNotEligible): return "This Mac cannot run Apple Intelligence; only simple requests work."
        case .unavailable(.modelNotReady): return "Apple Intelligence is still downloading; only simple requests work for now."
        case .unavailable: return "Apple Intelligence is unavailable; only simple requests work."
        }
    }
    /// Toast when neither the model nor the parser found anything to do.
    private static let nothingDone = "Couldn't tell what to do"

    // MARK: Run

    /// Executes `text`. Model with tools first; keyword fallback when the model is unavailable, fails or did
    /// nothing. Shows a toast. Returns true when something changed; the state before the request is kept for
    /// `undoLook()`.
    @discardableResult
    static func run(_ text: String, on cam: CameraController) async -> Bool {
        let request = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !request.isEmpty else { return false }
        let id = cam.selectedID
        let before = LookUndo(settings: cam.captureSettings(), framing: cam.autoFraming, mirrored: cam.mirrored,
                              center: cam.controls.reframe?.center)
        let parsed = CameraCommand.parse(request, presets: cam.controls.presets?.items.map(\.name) ?? [], resolutions: cam.resolutionNames)
        var done: [String] = []
        var covered: Set<CameraCommand.Kind> = []
        var failure: String?
        if unavailableReason == nil {
            let w = takeSession(for: cam)
            let aboutThePicture = parsed.isEmpty || parsed.contains { $0.kind == .look }
            do {
                try await respond(w.session, to: request, on: cam, withPicture: aboutThePicture)
            } catch {
                NSLog("CameraAgent: model failed: \(error)")
                failure = explain(error)
            }
            done = await w.log.entries
            covered = await w.log.kinds
        }
        guard cam.selectedID == id else { return false }
        // The model tends to make one tool call per request. The keyword parser fills in the parts of a
        // compound request ("warmer and zoom in") it did not cover, and takes over entirely when it failed.
        // A preset is a look of its own, and a reset or preset after the model's look would wipe it.
        if covered.contains(.preset) { covered.insert(.look) }
        if covered.contains(.look) { covered.formUnion([.reset, .preset]) }
        let cmds = parsed.sorted { fillOrder($0.kind) < fillOrder($1.kind) }   // reset and preset before adjustments
        for c in cmds where !covered.contains(c.kind) { done.append(await cam.perform(c)) }
        done.removeAll(where: \.isEmpty)
        if done.isEmpty {
            cam.showToast(failure ?? nothingDone)
            return false
        }
        cam.lookUndo = before
        cam.showToast(done.joined(separator: " · "))
        return true
    }

    /// Sends the request. On macOS 27, where the on-device model can see, a look request carries the live picture
    /// so "fix my lighting" or "I look orange" is judged from the image, not just the words.
    private static func respond(_ session: LanguageModelSession, to request: String, on cam: CameraController, withPicture: Bool) async throws {
        let options = GenerationOptions(temperature: 0.2, maximumResponseTokens: 200)
        // Positions go in the prompt, not the instructions, so the prewarmed session stays valid while they drift.
        let prompt = request + "\n\n" + positions(on: cam)
        #if compiler(>=6.4)   // the macOS 27 SDK (Xcode 27); builds with Xcode 26 leave the picture out
        if #available(macOS 27, *), withPicture, SystemLanguageModel.default.capabilities.contains(.vision),
           let picture = await cam.previewSnapshot() {
            _ = try await session.respond(options: options) {
                prompt
                "The attached image is the camera picture right now. Use it to judge color and exposure."
                Attachment(picture).label("Camera picture")
            }
            return
        }
        #endif
        _ = try await session.respond(to: prompt, options: options)
    }

    /// A short reason for the toast when the model could not help and the keyword parser found nothing either.
    private static func explain(_ error: Error) -> String? {
        let declined = "Apple Intelligence declined that request", language = "Apple Intelligence doesn't support this language yet"
        let tooLong = "That request is too long", downloading = "Apple Intelligence is still downloading"
        #if compiler(>=6.4)   // macOS 27 SDK error types
        if #available(macOS 27, *) {
            if error is SystemLanguageModel.Error { return downloading }
            if let e = error as? LanguageModelError {
                switch e {
                case .guardrailViolation, .refusal: return declined
                case .unsupportedLanguageOrLocale: return language
                case .contextSizeExceeded: return tooLong
                case .timeout: return "Apple Intelligence took too long; try again"
                default: return nil
                }
            }
        }
        #endif
        switch error as? LanguageModelSession.GenerationError {   // what macOS 26 throws
        case .guardrailViolation, .refusal: return declined
        case .unsupportedLanguageOrLocale: return language
        case .exceededContextWindowSize: return tooLong
        case .assetsUnavailable: return downloading
        default: return nil
        }
    }

    private static func fillOrder(_ kind: CameraCommand.Kind) -> Int { kind == .reset ? 0 : kind == .preset ? 1 : 2 }

    // MARK: Session

    /// A session with its tools' log, for one camera.
    private struct Warm {
        let camID: String?
        let session: LanguageModelSession
        let log: ToolLog
    }
    private static var warm: Warm?

    /// Builds the session for the next request and loads the model, so the first answer comes sooner.
    /// Call when the request field opens.
    static func prewarm(for cam: CameraController) {
        guard unavailableReason == nil else { return }
        let w = makeSession(for: cam)
        w.session.prewarm()
        warm = w
    }

    /// Drops the prewarmed session (and the model it holds in memory). Call when the request field closes.
    static func discardWarm() { warm = nil }

    /// The prewarmed session when it is for this camera; a fresh one otherwise. Single use.
    private static func takeSession(for cam: CameraController) -> Warm {
        defer { warm = nil }
        if let w = warm, w.camID == cam.selectedID { return w }
        return makeSession(for: cam)
    }

    private static func makeSession(for cam: CameraController) -> Warm {
        let log = ToolLog()
        return Warm(camID: cam.selectedID, session: LanguageModelSession(tools: tools(for: cam, log: log), instructions: instructions(for: cam)), log: log)
    }

    private static func instructions(for cam: CameraController) -> String {
        var lines = ["You operate a webcam app. Carry out the request with the tools, then answer in at most six words."]
        let res = cam.resolutionNames
        if !res.isEmpty {
            let fps = Set(cam.formats.map(\.fps)).sorted()
            lines.append("Resolutions: \(res.joined(separator: ", ")). Frame rates: \(fps.map(String.init).joined(separator: ", ")).")
        }
        if let names = cam.controls.presets?.items.map(\.name), !names.isEmpty { lines.append("Presets: \(names.joined(separator: ", ")).") }
        let controls = imageControls(of: cam)
        if !controls.isEmpty {
            lines.append("Image controls:")
            for st in controls { lines.append("- \(st.id)" + (LookAdjustment.describe(st.id).map { ": \($0)" } ?? "")) }
        }
        lines.append("Use only ids that exist. Do nothing if the request is not about the camera.")
        return lines.joined(separator: "\n")
    }

    private static func imageControls(of cam: CameraController) -> [UVCControlState] {
        cam.controls.states.filter { $0.canSet && LookAdjustment.imageControls.contains($0.id) }
    }

    /// "Now: brightness 40%, wb-temp auto, …": where each image control sits in its range. "auto" while the camera
    /// sets it itself (the cached value is stale then).
    private static func positions(on cam: CameraController) -> String {
        let parts = imageControls(of: cam).map { st in
            if cam.controls.isAutoOwned(st.id) { return "\(st.id) auto" }
            return LookAdjustment.level(of: st, current: cam.controls.value(st.id).first).map { "\(st.id) \(Int(($0 * 100).rounded()))%" } ?? st.id
        }
        return parts.isEmpty ? "" : "Now: " + parts.joined(separator: ", ") + "."
    }

    private static func tools(for cam: CameraController, log: ToolLog) -> [any Tool] {
        var t: [any Tool] = [AdjustImageTool(cam: cam, log: log), BlackAndWhiteTool(cam: cam, log: log), NaturalTool(cam: cam, log: log), ResetTool(cam: cam, log: log), MirrorTool(cam: cam, log: log)]
        if cam.controls.state("zoom") != nil { t.append(ZoomTool(cam: cam, log: log)) }
        if cam.controls.reframe != nil { t.append(MoveViewTool(cam: cam, log: log)) }
        if cam.formats.count > 1 { t.append(FormatTool(cam: cam, log: log)) }
        if cam.controls.canAutoFrame { t.append(AutoFramingTool(cam: cam, log: log)) }
        if cam.controls.presets != nil { t.append(PresetTool(cam: cam, log: log)); t.append(SavePresetTool(cam: cam, log: log)) }
        if cam.controls.settingsLock != nil { t.append(KeepSettingsTool(cam: cam, log: log)) }
        return t
    }

    /// What the tools did, in order, and which kinds of command they covered; the toast and the
    /// compound-request fill-in are built from it.
    actor ToolLog {
        var entries: [String] = []
        var kinds: Set<CameraCommand.Kind> = []
        func add(_ s: String, kind: CameraCommand.Kind) { entries.append(s); kinds.insert(kind) }
    }

    // MARK: Tools (thin: build a CameraCommand, run it on the main actor, report back to the model)

    private static func execute(_ c: CameraCommand, _ cam: CameraController, _ log: ToolLog) async -> String {
        let r = await cam.perform(c)
        await log.add(r, kind: c.kind)
        return r
    }

    struct AdjustImageTool: Tool {
        let cam: CameraController; let log: ToolLog
        let name = "adjustImage"
        let description = "Change brightness, contrast, saturation, sharpness, wb-temp (lower is warmer, higher cooler), exposure, gain."
        @Generable struct Arguments {
            @Guide(description: "Controls to change") var changes: [Change]
        }
        @Generable struct Change {
            @Guide(.anyOf(LookAdjustment.imageControls)) var control: String
            @Guide(description: "Change in percent of the control's range; small requests about 15, strong about 35", .range(-40 ... 40)) var percent: Int
        }
        func call(arguments a: Arguments) async throws -> String {
            var adj = LookAdjustment()
            for m in a.changes { adj.moves[m.control] = Double(m.percent) / 100 }
            return await execute(.look(adj), cam, log)
        }
    }

    struct BlackAndWhiteTool: Tool {
        let cam: CameraController; let log: ToolLog
        let name = "blackAndWhite"
        let description = "Make the picture black and white (monochrome), or bring color back."
        @Generable struct Arguments { var on: Bool }
        func call(arguments a: Arguments) async throws -> String {
            await execute(.look(a.on ? LookAdjustment(levels: ["saturation": 0]) : LookAdjustment(levels: ["saturation": 0.5])), cam, log)
        }
    }

    struct NaturalTool: Tool {
        let cam: CameraController; let log: ToolLog
        let name = "naturalColors"
        let description = "Natural, normal or automatic colors and exposure: hands white balance and exposure back to the camera."
        @Generable struct Arguments { var on: Bool }
        func call(arguments a: Arguments) async throws -> String {
            await execute(.look(LookAdjustment(autos: ["wb-auto": a.on, "ae-mode": a.on])), cam, log)
        }
    }

    struct ZoomTool: Tool {
        let cam: CameraController; let log: ToolLog
        let name = "zoom"
        let description = "Zoom in or out, go to the widest or closest view, or set an exact zoom."
        @Generable struct Arguments {
            @Guide(.anyOf(["in", "out", "widest", "closest", "exact"])) var direction: String
            @Guide(description: "Steps for in/out: 1 normal, 2 a lot") var steps: Int
            @Guide(description: "For exact only: percent, 100 = widest, 200 = twice as close") var percent: Int
        }
        func call(arguments a: Arguments) async throws -> String {
            let z: CameraCommand.Zoom
            switch a.direction {
            case "in": z = .step(max(1, min(a.steps, 3)))
            case "out": z = .step(-max(1, min(a.steps, 3)))
            case "widest": z = .widest
            case "closest": z = .closest
            default: z = .factor(Double(max(a.percent, 100)) / 100)
            }
            return await execute(.zoom(z), cam, log)
        }
    }

    struct MoveViewTool: Tool {
        let cam: CameraController; let log: ToolLog
        let name = "moveView"
        let description = "Shift the zoomed view. Percent of available travel; right and down are positive."
        @Generable struct Arguments {
            @Guide(.range(-100 ... 100)) var right: Int
            @Guide(.range(-100 ... 100)) var down: Int
        }
        func call(arguments a: Arguments) async throws -> String { await execute(.move(dx: Double(a.right) / 100, dy: Double(a.down) / 100), cam, log) }
    }

    struct FormatTool: Tool {
        let cam: CameraController; let log: ToolLog
        let name = "setVideoMode"
        let description = "Change resolution and/or frame rate. Empty string or 0 keeps the current one."
        @Generable struct Arguments {
            @Guide(description: "4K, 1080p, 720p or empty") var resolution: String
            @Guide(description: "Frames per second, or 0") var fps: Int
        }
        func call(arguments a: Arguments) async throws -> String {
            await execute(.format(resolution: a.resolution.isEmpty ? nil : a.resolution, fps: a.fps > 0 ? a.fps : nil), cam, log)
        }
    }

    struct AutoFramingTool: Tool {
        let cam: CameraController; let log: ToolLog
        let name = "setAutoFraming"
        let description = "Follow the person automatically (close, medium, wide) or turn it off."
        @Generable struct Arguments { @Guide(.anyOf(CameraCommand.framingModes)) var mode: String }
        func call(arguments a: Arguments) async throws -> String { await execute(.autoFraming(a.mode), cam, log) }
    }

    struct PresetTool: Tool {
        let cam: CameraController; let log: ToolLog
        let name = "applyPreset"
        let description = "Apply a saved preset by name."
        @Generable struct Arguments { var name: String }
        func call(arguments a: Arguments) async throws -> String { await execute(.preset(a.name), cam, log) }
    }

    struct SavePresetTool: Tool {
        let cam: CameraController; let log: ToolLog
        let name = "savePreset"
        let description = "Save the current settings as a preset. Empty name picks one."
        @Generable struct Arguments { var name: String }
        func call(arguments a: Arguments) async throws -> String { await execute(.savePreset(a.name.isEmpty ? nil : a.name), cam, log) }
    }

    struct ResetTool: Tool {
        let cam: CameraController; let log: ToolLog
        let name = "reset"
        let description = "Reset: view (zoom and position), image (color and exposure) or all."
        @Generable struct Arguments { @Guide(.anyOf(["view", "image", "all"])) var what: String }
        func call(arguments a: Arguments) async throws -> String { await execute(.reset(CameraCommand.Reset(rawValue: a.what) ?? .image), cam, log) }
    }

    struct MirrorTool: Tool {
        let cam: CameraController; let log: ToolLog
        let name = "setMirror"
        let description = "Mirror the preview on or off."
        @Generable struct Arguments { var on: Bool }
        func call(arguments a: Arguments) async throws -> String { await execute(.mirror(a.on), cam, log) }
    }

    struct KeepSettingsTool: Tool {
        let cam: CameraController; let log: ToolLog
        let name = "keepSettings"
        let description = "Lock settings so other apps cannot change them, on or off."
        @Generable struct Arguments { var on: Bool }
        func call(arguments a: Arguments) async throws -> String { await execute(.keepSettings(a.on), cam, log) }
    }
}
