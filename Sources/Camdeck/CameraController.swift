import AVFoundation
import AppKit
import Observation
import UVCKit
import os

/// What an assistant request can change, as it was before the request; `undoLook()` puts it back.
struct LookUndo {
    var settings: CameraSettings
    var framing: AutoFramingMode
    var mirrored: Bool
    var center: CGPoint?
}

/// The selected camera: which one, its capture session and mode, photo and video, auto framing, and the
/// wiring of presets and the settings lock. Its USB controls are `controls`, replaced on every attach.
@MainActor @Observable
final class CameraController {
    var cameras: [AVCaptureDevice] = []
    private(set) var selectedID: String?
    var formats: [FormatOption] = []
    var selectedFormatID: String?
    var mirrored = true {
        didSet { let capture = self.capture, m = mirrored; sessionQueue.async { capture.mirrored = m } }
    }
    var authorized: Bool? = nil
    /// USB controls, presets and lock of the selected camera; empty until it attaches, and for non-USB cameras.
    private(set) var controls = CameraControls()
    /// Overexposure mask from the live frames; off by default.
    let zebra = ZebraAnalyzer()
    /// > 0 while the lock re-asserts its snapshot: those writes are not user edits.
    @ObservationIgnored private var quietWrites = 0
    @ObservationIgnored private var activationObserver: NSObjectProtocol?

    /// Set by the inspector while the auto-exposure readout is on screen.
    var autoReadoutVisible = false { didSet { controls.readoutVisible = autoReadoutVisible } }

    /// Tells the settings lock that the user changed something (never for auto-framer or lock writes).
    private func userEdited() {
        if quietWrites == 0 { controls.settingsLock?.userDidChange() }
    }

    private func quietly<T>(_ body: () -> T) -> T {
        quietWrites += 1
        defer { quietWrites -= 1 }
        return body()
    }

    static let cameraIssueURL = URL(string: "https://github.com/thevrus/camdeck/issues/new?template=camera.yml")!

    /// Copies a Markdown report of the camera's controls and opens the "support my camera" issue form.
    func reportCamera() async {
        guard let dev = controls.device else { return }
        let version = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String
        let report = await CameraControls.onIO { CameraReport.markdown(for: dev, appVersion: version) }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(report, forType: .string)
        NSWorkspace.shared.open(Self.cameraIssueURL)
    }

    // MARK: Presets and settings lock

    func captureSettings() -> CameraSettings {
        var standard: [String: [Int]] = [:]
        for st in controls.states where st.canSet { if let v = controls.values[st.id] { standard[st.id] = v } }
        let fmt = formats.first { $0.id == selectedFormatID }.map { CameraSettings.Format(width: $0.width, height: $0.height, fps: $0.fps) }
        return CameraSettings(standard: standard, profile: controls.profileValues, format: fmt)
    }

    /// Writes only values that differ from the current state, through the throttled setters. Format last.
    /// Returns the number of writes issued.
    @discardableResult
    func apply(_ s: CameraSettings) -> Int {
        let writer = CameraSettings.Writer(
            setControl: { [controls] id, v in controls.set(id, v) },
            setProfile: { [controls] id, v in controls.setProfileValue(id, v) },
            setFormat: { [self] f in selectFormat(f.id) })
        return CameraSettings.apply(s, current: captureSettings(), writer: writer)
    }

    private func attachPresetsAndLock(_ id: String, to ctl: CameraControls) {
        let store = PresetStore(uniqueID: id,
                                capture: { [weak self] in self?.captureSettings() ?? CameraSettings() },
                                apply: { [weak self] in self?.apply($0) })
        let lock = SettingsLock(
            uniqueID: id,
            capture: { [weak self] in self?.captureSettings() ?? CameraSettings() },
            apply: { [weak self, weak ctl] s in
                // The camera may have been switched while the lock was reading.
                guard let self, let ctl, self.controls === ctl else { return 0 }
                return self.quietly { self.apply(s) }
            },
            read: { [weak ctl] ids in await ctl?.readStandard(ids) ?? [:] },
            write: { [weak self, weak ctl] id, v in self?.quietly { ctl?.set(id, v) } },
            isAutoFramingActive: { [weak self] in self?.autoFraming != .off })
        store.onApplied = { [weak lock] in lock?.userDidChange() }
        ctl.presets = store
        ctl.settingsLock = lock
        // Another app (Zoom, Teams) started using the camera. Documented KVO-observable and excludes Camdeck's own
        // session, so this fires whether or not our preview is running. No polling.
        ctl.usage = currentDevice?.observe(\.isInUseByAnotherApplication, options: [.old, .new]) { [weak self, weak ctl, weak lock, weak store] _, change in
            guard change.newValue == true, change.oldValue != true else { return }
            Task { @MainActor in
                guard let lock else { return }
                // macOS does not say which app opened the camera: use the frontmost one if it is bound.
                guard let store, let preset = store.preset(frontmost: NSWorkspace.shared.frontmostApplication?.bundleIdentifier) else {
                    lock.cameraStartedElsewhere(); return
                }
                // Zoom/Teams write their own values right after opening; apply after they settle.
                try? await Task.sleep(for: .seconds(2))
                // The camera may have been switched meanwhile.
                guard let ctl, self?.controls === ctl else { return }
                store.apply(preset.id)   // onApplied -> lock.userDidChange() recaptures the snapshot
                lock.cameraStartedElsewhere()
            }
        }
        if lock.isEnabled { lock.attached() } else { store.applyStartup() }
    }

    /// Brief confirmation shown over the preview; clears itself.
    private(set) var toast: String?
    private var toastTask: Task<Void, Never>?
    func showToast(_ text: String) {
        toast = text
        toastTask?.cancel()
        toastTask = Task { [weak self] in
            try? await Task.sleep(for: .seconds(2))
            if !Task.isCancelled { self?.toast = nil }
        }
    }

    /// ⌘S: store the current look as a new preset.
    func quickSavePreset() {
        guard let presets = controls.presets else { return }
        let name = presets.defaultName
        _ = presets.save(name: name)
        showToast("Saved as \(name)")
    }

    /// Set by the menu and inspector; ContentView shows the confirmation.
    var confirmingReset = false

    /// Nil when there is nothing to undo.
    var lookUndo: LookUndo?

    /// Set by the toolbar button and the menu; ContentView floats the look field over the preview.
    var lookOpen = false

    /// "Reset all settings": natural format, image and exposure controls, framing and auto framing. Presets are kept.
    func restoreDefaults() {
        autoFraming = .off
        controls.resetView()
        applyNaturalDefaults(includeFormat: true, includeAutoOwned: true)
    }

    /// "Reset Image & Color": image, color and exposure back to defaults. Format, framing and presets are kept.
    func resetImage() { applyNaturalDefaults(includeFormat: false, includeAutoOwned: true) }

    /// Natural format (optionally) plus every picture control. Zoom/pan/tilt are left as they are.
    private func applyNaturalDefaults(includeFormat: Bool, includeAutoOwned: Bool) {
        if includeFormat, let f = Self.naturalFormat(formats, minFPS: 30) { selectFormat(f.id) }
        controls.resetToNaturalDefaults(includeAutoOwned: includeAutoOwned)
    }

    /// Puts everything back as it was before the last assistant request.
    func undoLook() {
        guard let u = lookUndo else { return }
        lookUndo = nil
        autoFraming = u.framing   // first: a running framer would fight the view restore
        mirrored = u.mirrored
        apply(u.settings)
        if let c = u.center, controls.reframe != nil { controls.setReframe(center: c) }
        showToast("Undone")
    }

    // MARK: Auto framing surface
    var autoFraming: AutoFramingMode = AutoFramingMode(rawValue: UserDefaults.standard.string(forKey: "autoFramingMode") ?? "") ?? .off {
        didSet {
            UserDefaults.standard.set(autoFraming.rawValue, forKey: "autoFramingMode")
            framer.configure(mode: autoFraming.framing)
            if autoFraming == .off { isSubjectDetected = false; subjectBox = nil }
            updateSessionRunning()
        }
    }

    // MARK: Session lifetime
    /// True while the main window shows the preview. The capture session runs only while it is visible or auto
    /// framing needs frames, so a closed window leaves the camera off and other apps' camera use is detectable.
    var previewVisible = false { didSet { if oldValue != previewVisible { updateSessionRunning() } } }
    private var wantsSession: Bool { previewVisible || autoFraming != .off || isRecording }

    private func updateSessionRunning() {
        let session = self.session, run = wantsSession && currentDevice != nil, cam = currentDevice, mode = self.mode
        sessionQueue.async {
            if run, !session.isRunning {
                session.startRunning()
                if let cam { mode.apply(to: cam) }
            } else if !run, session.isRunning { session.stopRunning(); mode.release() }
        }
    }
    // MARK: Center Stage (Continuity Camera / Apple cameras)
    // Apple's own framing. Apps get no zoom or image controls on an iPhone, so this is its auto framing.
    // Per-app setting; cooperative mode lets both Camdeck and Control Center change it.

    /// True when the selected camera can do Center Stage in some format.
    var centerStageSupported: Bool { currentDevice?.formats.contains { $0.isCenterStageSupported } ?? false }

    private(set) var centerStageEnabled = AVCaptureDevice.isCenterStageEnabled

    func setCenterStage(_ on: Bool) {
        if AVCaptureDevice.centerStageControlMode == .user { AVCaptureDevice.centerStageControlMode = .cooperative }
        AVCaptureDevice.isCenterStageEnabled = on
        syncCenterStage()
    }

    /// The camera has a paired Desk View camera (Continuity Camera, Macs with a Center Stage camera).
    var deskViewSupported: Bool { currentDevice?.companionDeskViewCamera != nil }

    @ObservationIgnored private var deskViewApp: AVCaptureDeskViewApplication?

    /// Opens Apple's Desk View app (or brings it to the front).
    func openDeskView() {
        guard deskViewApp == nil else { return } // a launch is already in flight
        let app = AVCaptureDeskViewApplication()
        deskViewApp = app // kept alive until the launch finishes
        app.present { [weak self] error in
            Task { @MainActor in
                self?.deskViewApp = nil
                if error != nil { self?.showToast("Couldn't open Desk View") }
            }
        }
    }

    /// Re-read after selection or activation; Control Center can change it behind our back.
    private func syncCenterStage() {
        let v = AVCaptureDevice.isCenterStageEnabled
        if v != centerStageEnabled { centerStageEnabled = v }
    }

    private(set) var isSubjectDetected = false
    /// Subject box, normalized, top-left origin, in preview coordinates (mirrored when `mirrored`).
    private(set) var subjectBox: CGRect?
    @ObservationIgnored private let framer = AutoFramer()
    @ObservationIgnored private var framerAttached = false
    @ObservationIgnored private var lastAutoWrite = Date.distantPast

    @ObservationIgnored let session = AVCaptureSession()
    @ObservationIgnored private var monitor: UVCHotplugMonitor?
    @ObservationIgnored private let sessionQueue = DispatchQueue(label: "app.camdeck.session")
    @ObservationIgnored private var refreshWork: Task<Void, Never>?
    @ObservationIgnored private var started = false

    func start() {
        guard !started else { return }
        started = true
        monitor = UVCHotplugMonitor { [weak self] in
            Task { @MainActor in self?.scheduleRefresh() }
        }
        for n in [AVCaptureDevice.wasConnectedNotification, AVCaptureDevice.wasDisconnectedNotification] {
            NotificationCenter.default.addObserver(forName: n, object: nil, queue: .main) { [weak self] _ in
                Task { @MainActor in self?.scheduleRefresh() }
            }
        }
        activationObserver = NotificationCenter.default.addObserver(forName: NSApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in
                self?.syncCenterStage()
                await self?.controls.settingsLock?.appDidBecomeActive()
                await self?.controls.refreshAutoReadout()
            }
        }
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized: authorized = true; refresh()
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .video) { ok in
                Task { @MainActor in self.authorized = ok; self.refresh() }
            }
        default: authorized = false
        }
    }

    // MARK: Cameras

    private func scheduleRefresh() {
        refreshWork?.cancel()
        refreshWork = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(400))
            guard !Task.isCancelled else { return }
            self?.refresh()
        }
    }

    func refresh() {
        guard authorized == true else { return }
        let types: [AVCaptureDevice.DeviceType] = [.builtInWideAngleCamera, .external, .continuityCamera]
        cameras = AVCaptureDevice.DiscoverySession(deviceTypes: types, mediaType: .video, position: .unspecified).devices
        if selectedID == nil || !cameras.contains(where: { $0.uniqueID == selectedID }) {
            if selectedID == nil, let first = cameras.first { select(first.uniqueID) }
            return
        }
        // Same camera, possibly re-enumerated: rebuild the USB handle and restore the stream.
        // select() attaches the USB handle itself, so attach here only when it will not run.
        if !session.isRunning || session.inputs.isEmpty { select(selectedID!) }
        else {
            attachUVC()
            if let cam = currentDevice { formats = FormatOption.options(for: cam) }
        }
    }

    var currentDevice: AVCaptureDevice? { cameras.first { $0.uniqueID == selectedID } }

    // MARK: Photo and video

    @ObservationIgnored let capture = MediaCapture()
    /// True while a movie records; keeps the session running even if the window closes.
    private(set) var isRecording = false { didSet { updateSessionRunning() } }
    @ObservationIgnored private var startPending = false
    /// When frames started reaching the file, for the elapsed time in the toolbar. Nil while starting.
    private(set) var recordingStarted: Date?

    /// Saves a still of the live picture to ~/Pictures/Camdeck, mirrored like the preview.
    func takePhoto() {
        guard let device = currentDevice else { return }
        let session = self.session, capture = self.capture
        sessionQueue.async {
            guard session.isRunning else { Task { @MainActor in self.showToast("The camera is off") }; return }
            capture.takePhoto(from: device) { [weak self] result in
                switch result {
                case .success: self?.showToast("Photo saved to Pictures")
                case .failure(let e): NSLog("photo failed: \(e)"); self?.showToast("Couldn't take the photo")
                }
            }
        }
    }

    /// Starts or stops a movie in ~/Movies/Camdeck. Sound comes from the default microphone when access is granted.
    func toggleRecording() {
        if isRecording { stopMovie(); return }
        guard currentDevice != nil, !startPending else { return }
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: startRecording(withAudio: true)
        case .notDetermined:
            startPending = true   // the permission prompt is up; a second press must not start a second movie
            AVCaptureDevice.requestAccess(for: .audio) { ok in
                Task { @MainActor in self.startPending = false; self.startRecording(withAudio: ok) }
            }
        default: startRecording(withAudio: false)
        }
    }

    private func stopMovie() { let capture = self.capture; sessionQueue.async { capture.stopRecording() } }

    /// Shared by the toolbar and the Camera menu.
    var canTakePhoto: Bool { currentDevice != nil }
    var canToggleRecording: Bool { currentDevice != nil || isRecording }

    private func startRecording(withAudio: Bool) {
        isRecording = true   // first: keeps the session running
        if !withAudio { showToast("Recording without sound: microphone access is off") }
        let session = self.session, capture = self.capture
        sessionQueue.async {
            do { try capture.startRecording(on: session, withAudio: withAudio) } catch {
                Task { @MainActor in self.movieFinished(.failure(error)) }
            }
        }
    }

    private func movieFinished(_ result: Result<URL, Error>) {
        isRecording = false
        recordingStarted = nil
        let session = self.session, capture = self.capture
        sessionQueue.async { capture.detachAudio(from: session) }
        switch result {
        case .success: showToast("Video saved to Movies")
        case .failure(let e as NSError) where e.code == AVError.noDataCaptured.rawValue: showToast("Nothing recorded")
        case .failure(let e): NSLog("recording failed: \(e)"); showToast("Couldn't save the video")
        }
    }

    /// The live picture, downscaled, for the language model. Nil when the preview is not running.
    func previewSnapshot() async -> CGImage? {
        guard wantsSession, currentDevice != nil else { return nil }
        return await framer.snapshot()
    }

    func select(_ id: String) {
        guard let cam = cameras.first(where: { $0.uniqueID == id }) else { return }
        selectedID = id
        let session = self.session
        let framer = self.framer, attachOutput = framerAttached, mode = autoFraming.framing, run = wantsSession
        framerAttached = true
        let capture = self.capture, keeper = self.mode
        if !attachOutput {
            capture.onMovieStarted = { [weak self] in if self?.isRecording == true { self?.recordingStarted = Date() } }
            capture.onMovieFinished = { [weak self] result in self?.movieFinished(result) }
            framer.zebra = zebra
            framer.onStep = { [weak self] box, cmd in self?.autoFramerStep(box, cmd) }
            zebra.onEnabledChange = { [sessionQueue, weak framer] in sessionQueue.async { framer?.updateConnection() } }
        }
        if isRecording { stopMovie() }   // the movie belongs to the old camera
        formats = FormatOption.options(for: cam)
        // The camera's own mode before the session starts says nothing about what it will run: the session puts
        // it on its preset. So the mode is always chosen: the last one picked for this camera, else the largest.
        let saved = UserDefaults.standard.string(forKey: Self.formatKey(cam))
        let pick = formats.first { $0.id == saved } ?? Self.naturalFormat(formats, minFPS: 30)
        selectedFormatID = pick?.id
        let frame = pick.flatMap { Self.frameDuration(fps: $0.fps, in: $0.format) }
        sessionQueue.async {
            if let pick { keeper.choose(pick.format, frame: frame, for: cam) }
            session.beginConfiguration()
            // Video inputs only: a recording's microphone is MediaCapture's to remove.
            for case let i as AVCaptureDeviceInput in session.inputs where i.device.hasMediaType(.video) { session.removeInput(i) }
            if let input = try? AVCaptureDeviceInput(device: cam), session.canAddInput(input) { session.addInput(input) }
            if !attachOutput {
                if session.canAddOutput(framer.output) { session.addOutput(framer.output) }
                capture.attach(to: session)
            }
            capture.applyMirroring()
            framer.configure(mode: mode)
            session.commitConfiguration()
            if run, !session.isRunning { session.startRunning() }
            if session.isRunning { keeper.apply(to: cam) } else { keeper.release() }
        }
        syncCenterStage()
        attachUVC()
    }

    func selectFormat(_ id: String) {
        guard let opt = formats.first(where: { $0.id == id }), let cam = currentDevice else { return }
        selectedFormatID = id
        UserDefaults.standard.set(id, forKey: Self.formatKey(cam))
        userEdited()
        let format = opt.format, mode = self.mode, session = self.session
        let t = Self.frameDuration(fps: opt.fps, in: format)
        // On the session queue, so it lands after any pending (re)configuration instead of being reset by it.
        sessionQueue.async {
            mode.choose(format, frame: t, for: cam)
            if session.isRunning { mode.apply(to: cam) }   // else on the next start
        }
    }

    /// The best mode with system video effects, when the current mode has none (e.g. 4K). Nil if effects already work
    /// or no mode supports them.
    var effectsFormat: FormatOption? {
        guard let cur = formats.first(where: { $0.id == selectedFormatID }), !cur.mode.effects else { return nil }
        let pick = VideoModeChooser.natural(formats.map(\.mode).filter(\.effects), minFPS: 30)
        return formats.first { $0.id == pick?.id }
    }

    @ObservationIgnored private let mode = ModeKeeper()
    private static func formatKey(_ cam: AVCaptureDevice) -> String { "format." + cam.uniqueID }

    /// A frame duration AVFoundation accepts for `fps` in `format`. Discrete ranges must use the device's own
    /// CMTime: the Link 2C's "30 fps" is not exactly 1/30 s, and setting 1/30 throws an uncatchable ObjC exception.
    static func frameDuration(fps: Int, in format: AVCaptureDevice.Format) -> CMTime? {
        let f = Double(fps)
        guard let r = format.videoSupportedFrameRateRanges.first(where: { f >= $0.minFrameRate - 0.5 && f <= $0.maxFrameRate + 0.5 })
        else { return nil }
        if abs(r.maxFrameRate - f) < 0.5 { return r.minFrameDuration }
        if abs(r.minFrameRate - f) < 0.5 { return r.maxFrameDuration }
        let t = CMTime(value: 1, timescale: CMTimeScale(fps))
        return CMTimeClampToRange(t, range: CMTimeRange(start: r.minFrameDuration, end: r.maxFrameDuration))
    }

    // MARK: USB

    /// Match AVCaptureDevice to USB: uniqueID ends with VID+PID hex (e.g. 0x1000002e1a4c03).
    private static func usbIDs(_ uniqueID: String) -> (UInt16, UInt16)? {
        guard uniqueID.hasPrefix("0x"), uniqueID.count >= 10 else { return nil }
        let t = uniqueID.suffix(8)
        guard let v = UInt16(t.prefix(4), radix: 16), let p = UInt16(t.suffix(4), radix: 16) else { return nil }
        return (v, p)
    }

    /// A camera is selected and it isn't USB (built-in, iPhone, virtual). Judged from the uniqueID,
    /// so it is known before the USB handle attaches.
    var isNonUSBCamera: Bool { currentDevice != nil && selectedID.flatMap(Self.usbIDs) == nil }

    private func attachUVC() {
        controls = CameraControls()
        lookUndo = nil
        guard let id = selectedID, let (v, p) = Self.usbIDs(id) else { return }
        Task {
            let ctl = await CameraControls.attach(vendorID: v, productID: p)
            guard selectedID == id else { return }
            ctl.onEdit = { [weak self] id in self?.controlEdited(id) }
            ctl.readoutVisible = autoReadoutVisible
            controls = ctl
            framer.configureGeometry(travel: ctl.reframeTravel)
            syncFramer()
            applyNaturalDefaultsOnFirstAttach(id)
            attachPresetsAndLock(id, to: ctl)
        }
    }

    /// A user edit of `id` (not auto framing): manual framing pauses auto framing, and the lock recaptures.
    private func controlEdited(_ id: String) {
        if UVCControl.viewIDs.contains(id) { framer.noteManualInput(); syncFramer() }
        userEdited()
    }

    // MARK: Auto framing

    private func syncFramer() {
        let r: PTZRanges? = controls.canFrame ? ReframeUnits.ranges(maxZoomFactor: controls.zoomFactorRange.upperBound) : nil
        framer.update(ptz: controls.framingPTZ, ranges: r)
    }

    /// One processed frame. Writes zoom/pan/tilt at <= 10 Hz without counting as manual input.
    private func autoFramerStep(_ box: CGRect?, _ cmd: PTZ) {
        guard autoFraming != .off, controls.canFrame else { return }
        let detected = box != nil
        let newBox = box.map { b in mirrored ? CGRect(x: 1 - b.maxX, y: b.minY, width: b.width, height: b.height) : b }
        if detected != isSubjectDetected { isSubjectDetected = detected }
        if newBox != subjectBox { subjectBox = newBox }
        guard cmd != controls.framingPTZ, Date().timeIntervalSince(lastAutoWrite) >= 0.1 else { return }
        lastAutoWrite = Date()
        controls.applyFraming(cmd)
        syncFramer()
    }

    // MARK: Natural defaults

    /// Applied once per camera uniqueID on first attach; the IDs persist across launches.
    private func applyNaturalDefaultsOnFirstAttach(_ id: String) {
        let key = "naturalDefaultsApplied"
        var seen = UserDefaults.standard.stringArray(forKey: key) ?? []
        guard !seen.contains(id) else { return }
        seen.append(id)
        UserDefaults.standard.set(seen, forKey: key)
        applyNaturalDefaults(includeFormat: true, includeAutoOwned: false)
    }

    /// The mode a camera starts in: the largest that keeps the system video effects, else the largest.
    static func naturalFormat(_ formats: [FormatOption], minFPS: Int) -> FormatOption? {
        let pick = VideoModeChooser.preferred(formats.map(\.mode), minFPS: minFPS)
        return formats.first { $0.id == pick?.id }
    }
}

/// The video mode the user picked. On macOS the session puts the camera back on its preset's format (1080p for
/// `.high`) as soon as the device lock is released; there is no input-priority preset. So the lock is held while
/// the session runs with a chosen mode, and released when the session stops or the camera changes, so other apps
/// get the camera back unrestricted. Holding it longer than needed degrades other apps (AVCaptureDevice.h).
/// Session queue only.
private final class ModeKeeper: @unchecked Sendable {
    private var deviceID: String?
    private var format: AVCaptureDevice.Format?
    private var frame: CMTime?
    private var locked: AVCaptureDevice?

    func choose(_ format: AVCaptureDevice.Format, frame: CMTime?, for cam: AVCaptureDevice) {
        deviceID = cam.uniqueID; self.format = format; self.frame = frame
    }

    /// Puts `cam` in the chosen mode and keeps it there. Call after the session starts or the camera is attached.
    func apply(to cam: AVCaptureDevice) {
        guard cam.uniqueID == deviceID, let format else { return release() }
        if locked !== cam {
            release()
            do { try cam.lockForConfiguration() } catch { NSLog("Camdeck: format lock failed: \(error)"); return }
            locked = cam
        }
        if cam.activeFormat != format { cam.activeFormat = format }
        if let frame, cam.activeVideoMinFrameDuration != frame {
            cam.activeVideoMinFrameDuration = frame
            cam.activeVideoMaxFrameDuration = frame
        }
    }

    /// Lets the session (and other apps) change the camera's format again.
    func release() {
        locked?.unlockForConfiguration()
        locked = nil
    }
}
