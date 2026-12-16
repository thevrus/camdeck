import AVFoundation
import Observation
import UVCKit
import os

/// Reframe state of the current camera. `center` is in -1...1 of the travel available at the current zoom
/// (x + = view right, y + = view down). `travel` is that travel as a fraction of the 1x frame.
struct ReframeState: Equatable {
    var center: CGPoint
    var travel: CGVector
    /// False at zoom levels with no travel (e.g. Link 2C at 1x).
    var canMove: Bool { travel.dx > 0 || travel.dy > 0 }
}

/// The USB side of the selected camera: its controls, their values, and every write to it.
/// Each attach makes a new instance, so nothing of a previous camera carries over. Without a USB handle
/// (built-in or iPhone camera, or before the attach finishes) it is empty and writes do nothing.
@MainActor @Observable
final class CameraControls {
    /// All USB traffic of the app, one request at a time, off the main thread.
    nonisolated static let io = DispatchQueue(label: "app.camdeck.uvc")
    private static let log = Logger(subsystem: "app.camdeck", category: "uvc-write")

    @ObservationIgnored let device: UVCDevice?
    @ObservationIgnored private let camera: CameraDevice?
    let states: [UVCControlState]
    private(set) var values: [String: [Int]]
    let profile: DeviceProfile
    /// Profile controls this camera supports, in profile order.
    let profileControls: [ProfileControl]
    /// Wire values of the profile controls.
    private var vendorValues: [String: Int]
    /// Nil when the camera cannot reframe.
    private(set) var reframe: ReframeState?
    /// Name, serial, firmware.
    let deviceInfo: DeviceInfo?
    /// Set when a USB 3 camera linked at USB 2 speed.
    let usbWarning: USBLinkWarning?
    /// Named presets and the settings lock of this camera; the controller sets them once attached.
    var presets: PresetStore?
    var settingsLock: SettingsLock?
    /// Watches whether another app uses the camera; ends with this instance.
    @ObservationIgnored var usage: NSKeyValueObservation?
    /// Called after each write that did not come from auto framing, with the control id ("pantilt" for reframe moves).
    @ObservationIgnored var onEdit: (String) -> Void = { _ in }

    @ObservationIgnored private var pending: [String: [Int]] = [:]
    @ObservationIgnored private var pendingVendor: [String: Int] = [:]
    @ObservationIgnored private var flushScheduled = false
    @ObservationIgnored private var rereads: [String: Task<Void, Never>] = [:]
    @ObservationIgnored private var pendingReframe: CGPoint?
    @ObservationIgnored private var lastReframeWrite = Date.distantPast
    @ObservationIgnored private var reframeFlushScheduled = false

    init() {
        device = nil; camera = nil; states = []; values = [:]; profile = .generic; profileControls = []
        vendorValues = [:]; deviceInfo = nil; usbWarning = nil
    }

    private init(_ l: Loaded) {
        device = l.device; camera = l.camera; states = l.states; profile = l.profile; profileControls = l.profileControls
        vendorValues = l.vendorValues; deviceInfo = l.deviceInfo; usbWarning = l.usbWarning
        values = Dictionary(uniqueKeysWithValues: l.states.compactMap { st in st.cur.map { (st.id, $0) } })
        if let r = l.camera.reframe {
            reframe = ReframeState(center: l.center ?? .zero, travel: r.travel.offset(atZoom: zoomFactor))
        }
    }

    private struct Loaded: @unchecked Sendable {
        var device: UVCDevice, camera: CameraDevice, states: [UVCControlState], profile: DeviceProfile
        var profileControls: [ProfileControl], vendorValues: [String: Int], deviceInfo: DeviceInfo?
        var usbWarning: USBLinkWarning?, center: CGPoint?
    }

    /// Reads everything about the USB camera `vendorID:productID`; empty if it is not there. Never writes to it.
    static func attach(vendorID: UInt16, productID: UInt16) async -> CameraControls {
        let loaded: Loaded? = await onIO {
            guard let dev = UVCDevice(vendorID: vendorID, productID: productID) else { return nil }
            let cam = DriverRegistry.standard.compose(dev)
            let states = cam.imageControls?.readStates() ?? []
            let pc = cam.profileControls
            // One read per control, no polling: the vendor app crashed under fast XU polling.
            var vendor: [String: Int] = [:]
            for c in pc?.controls ?? [] { vendor[c.id] = try? pc?.read(c) }
            let zRaw = states.first { $0.id == "zoom" }?.cur?.first
            let zf = cam.zoom.map { $0.factor(fromRaw: zRaw ?? $0.rawRange.lowerBound) } ?? 1
            return Loaded(device: dev, camera: cam, states: states, profile: pc?.profile ?? .generic,
                          profileControls: pc?.controls ?? [], vendorValues: vendor,
                          deviceInfo: try? cam.deviceInfo?.readInfo(), usbWarning: dev.usbWarning,
                          center: cam.reframe.flatMap { try? $0.read(zoomFactor: zf) })
        }
        return loaded.map(CameraControls.init) ?? CameraControls()
    }

    /// Runs `body` on the USB queue and returns its result.
    nonisolated static func onIO<T>(_ body: @escaping @Sendable () -> T) async -> T {
        await withCheckedContinuation { k in io.async { k.resume(returning: body()) } }
    }

    // MARK: Standard controls

    func state(_ id: String) -> UVCControlState? { states.first { $0.id == id } }

    func value(_ id: String) -> [Int] {
        if id == "pantilt", let v = panTiltShimValue() { return v }
        return values[id] ?? state(id)?.def ?? [0]
    }

    /// Optimistic update; the device write is coalesced to ~30 Hz.
    func set(_ id: String, _ v: [Int]) {
        guard let st = state(id) else { return }
        if id == "pantilt", panTiltRoutesToReframe, let c = panTiltShimCenter(snap(st, v)) {
            setReframe(center: c)
            return
        }
        let value = snap(st, v)
        guard values[id] != value else { return }
        values[id] = value
        pending[id] = value
        scheduleFlush()
        if Self.exposureEditIDs.contains(id) { scheduleAutoReadout() }
        if id == "zoom" { refreshReframeTravel() }
        onEdit(id)
    }

    func reset(_ id: String) { if let d = state(id)?.def { set(id, d) } }

    /// Reads the given controls from the camera (one request each); unreadable ones are missing.
    func readStandard(_ ids: [String]) async -> [String: [Int]] {
        guard let dev = device else { return [:] }
        let wanted = ids.compactMap { id in state(id).map { (id, $0.control) } }
        return await Self.onIO {
            var out: [String: [Int]] = [:]
            for (id, c) in wanted { if let v = try? dev.read(c) { out[id] = v } }
            return out
        }
    }

    private func snap(_ st: UVCControlState, _ v: [Int]) -> [Int] {
        v.enumerated().map { i, x in
            var x = x
            if let lo = st.min?[safe: i], let hi = st.max?[safe: i] {
                if let r = st.res?[safe: i], r > 1 { x = lo + Int((Double(x - lo) / Double(r)).rounded()) * r }
                x = Swift.min(Swift.max(x, lo), hi)
            }
            return x
        }
    }

    // MARK: Auto toggles

    func isAutoOn(_ toggle: String) -> Bool { value(toggle).first.map { UVCControl.isAutoOn(toggle, $0) } ?? false }

    func setAuto(_ toggle: String, _ on: Bool) {
        set(toggle, [UVCControl.autoValue(toggle, on: on, supportedModes: state(toggle)?.res?.first)])
    }

    /// True while an auto toggle sets this control, so the cached value is stale.
    func isAutoOwned(_ id: String) -> Bool { UVCControl.byID[id]?.autoGate.map(isAutoOn) ?? false }

    // MARK: Profile controls

    /// Current profile values in display units (EV in stops, toggle 0/1, picker option value).
    var profileValues: [String: Double] {
        Dictionary(uniqueKeysWithValues: profileControls.compactMap { c in vendorValues[c.id].map { (c.id, c.displayValue($0)) } })
    }

    /// Optimistic update; the write rides the same ~30 Hz coalescing as the standard controls.
    func setProfileValue(_ id: String, _ value: Double) {
        guard let c = profileControls.first(where: { $0.id == id }) else { return }
        let v = c.wire(fromDisplayValue: value)
        guard vendorValues[c.id] != v else { return }
        vendorValues[c.id] = v
        pendingVendor[c.id] = v
        scheduleFlush()
        scheduleAutoReadout()
        onEdit(id)
    }

    /// False while the control's `enabledWhen` is unmet or its value could not be read.
    func isProfileControlEnabled(_ id: String) -> Bool {
        guard let c = profileControls.first(where: { $0.id == id }) else { return false }
        return vendorValues[id] != nil && c.isEnabled(values: vendorValues)
    }

    /// One read ~300 ms after the last write, so quantization (shutter 30 -> 29) shows up. Not polling.
    private func scheduleReread(_ id: String) {
        rereads[id]?.cancel()
        guard let pc = camera?.profileControls, let c = profileControls.first(where: { $0.id == id }) else { return }
        rereads[id] = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(300))
            guard !Task.isCancelled else { return }
            let got = await Self.onIO { try? pc.read(c) }
            guard let self, !Task.isCancelled, self.pendingVendor[id] == nil, let got else { return }
            self.vendorValues[id] = got
        }
    }

    // MARK: Writes

    private func scheduleFlush() {
        guard !flushScheduled else { return }
        flushScheduled = true
        Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(33))
            self?.flush()
        }
    }

    /// Auto toggles go before the values they gate, and profile controls before the ones whose `enabledWhen`
    /// names them (EV is only honored while AE is auto).
    private func flush() {
        flushScheduled = false
        let batch = pending; pending = [:]
        let vendorBatch = pendingVendor; pendingVendor = [:]
        guard let dev = device else { return }
        let standard = batch.keys.sorted(by: UVCControl.writesBefore).compactMap { id in state(id).map { ($0.control, batch[id]!) } }
        let gates = Set(profileControls.compactMap(\.enabledWhen?.control))
        let vendor = profileControls.filter { vendorBatch[$0.id] != nil }
            .sorted { (gates.contains($0.id) ? 0 : 1) < (gates.contains($1.id) ? 0 : 1) }
            .map { ($0, vendorBatch[$0.id]!) }
        let pc = camera?.profileControls, log = Self.log
        Self.io.async {
            for (c, v) in standard {
                log.debug("write \(c.id, privacy: .public) = \(v.description, privacy: .public)")
                do { try dev.write(c, v) } catch { log.error("write \(c.id, privacy: .public) failed: \(String(describing: error), privacy: .public)") }
            }
            for (c, v) in vendor {
                log.debug("write profile \(c.id, privacy: .public) = \(v)")
                do { try pc?.write(c, wire: v) } catch { log.error("write \(c.id, privacy: .public) failed: \(String(describing: error), privacy: .public)") }
            }
        }
        for id in vendorBatch.keys { scheduleReread(id) }
    }

    // MARK: View: zoom and reframe

    /// Zoom factor, 1.0 = widest. 1.0 when the camera has no zoom.
    var zoomFactor: Double {
        guard let z = camera?.zoom else { return 1 }
        return z.factor(fromRaw: value("zoom").first ?? z.rawRange.lowerBound)
    }
    var zoomFactorRange: ClosedRange<Double> { camera?.zoom?.factorRange ?? 1 ... 1 }
    /// Auto framing needs a camera that can zoom.
    var canAutoFrame: Bool { zoomFactorRange.upperBound > 1 }
    var reframeTravel: ReframeTravel? { camera?.reframe?.travel }
    var hasViewControls: Bool { UVCControl.viewIDs.contains { state($0) != nil } }

    func setZoomFactor(_ f: Double) {
        guard let z = camera?.zoom else { return }
        set("zoom", [z.raw(fromFactor: f)])
    }

    /// Zoom by one tenth of the minimum (same step as the +/- buttons in the framing pad).
    func stepZoom(_ dir: Int) {
        guard let z = state("zoom"), let lo = z.min?.first, let hi = z.max?.first else { return }
        let cur = value("zoom").first ?? lo
        set("zoom", [min(max(cur + dir * max(lo / 10, 1), lo), hi)])
    }

    func resetView() {
        for id in UVCControl.viewIDs { reset(id) }
        if reframe != nil { setReframe(center: .zero) }
    }

    /// Moves the view; writes are coalesced and throttled to <= 10 Hz.
    func setReframe(center: CGPoint) {
        moveReframe(center.clampedToUnitSquare)
        onEdit("pantilt")
    }

    private func moveReframe(_ c: CGPoint) {
        guard var r = reframe else { return }
        r.center = c
        reframe = r
        pendingReframe = c
        guard !reframeFlushScheduled else { return }
        reframeFlushScheduled = true
        let wait = max(0, 0.1 - Date().timeIntervalSince(lastReframeWrite))
        Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(Int(wait * 1000) + 1))
            self?.flushReframe()
        }
    }

    private func flushReframe() {
        reframeFlushScheduled = false
        guard let c = pendingReframe, let cap = camera?.reframe else { return }
        pendingReframe = nil
        lastReframeWrite = Date()
        let z = zoomFactor
        Self.log.debug("write reframe \(Double(c.x)) \(Double(c.y)) @\(z)x")
        Self.io.async { do { try cap.write(c, zoomFactor: z) } catch { NSLog("reframe write failed: \(error)") } }
    }

    private func refreshReframeTravel() {
        guard var r = reframe, let cap = camera?.reframe else { return }
        r.travel = cap.travel.offset(atZoom: zoomFactor)
        if r != reframe { reframe = r }
    }

    /// Framing state in `ReframeUnits`: zoom factor x 100, reframe offset in micro-frames.
    var framingPTZ: PTZ {
        let z = zoomFactor
        var p = PTZ(zoom: Int((z * 100).rounded()), pan: 0, tilt: 0)
        if let r = reframe, let cap = camera?.reframe {
            let o = ReframeUnits.offset(center: r.center, travel: cap.travel, zoomFactor: z)
            p.pan = o.pan; p.tilt = o.tilt
        }
        return p
    }

    /// Whether auto framing has anything to move.
    var canFrame: Bool { camera?.zoom != nil || camera?.reframe != nil }

    /// Moves the view to an auto framing command. Not an edit: `onEdit` is not called.
    func applyFraming(_ cmd: PTZ) {
        let cur = framingPTZ
        let zf = Double(cmd.zoom) / 100
        if cmd.zoom != cur.zoom, let z = camera?.zoom, let st = state("zoom") {
            let v = snap(st, [z.raw(fromFactor: zf)]); values["zoom"] = v; pending["zoom"] = v
            refreshReframeTravel()
            scheduleFlush()
        }
        if (cmd.pan, cmd.tilt) != (cur.pan, cur.tilt), let cap = camera?.reframe {
            moveReframe(ReframeUnits.center(pan: cmd.pan, tilt: cmd.tilt, travel: cap.travel, zoomFactor: zf))
        }
    }

    /// Deprecated shim: on cameras whose CT pan/tilt is a no-op but which can reframe (Link 2C), the
    /// legacy "pantilt" control (FramingPad, presets) is routed to Reframe, mapped piecewise so 0 stays center.
    private var panTiltRoutesToReframe: Bool { camera?.quirks.contains(.ctPanTiltIneffective) == true && reframe != nil }

    private func panTiltRanges() -> (pan: ClosedRange<Int>, tilt: ClosedRange<Int>)? {
        guard let st = state("pantilt"), let lo = st.min, let hi = st.max, lo.count == 2, hi.count == 2,
              lo[0] <= hi[0], lo[1] <= hi[1] else { return nil }
        return (lo[0] ... hi[0], lo[1] ... hi[1])
    }

    private func panTiltShimCenter(_ v: [Int]) -> CGPoint? {
        guard v.count == 2, let r = panTiltRanges() else { return nil }
        // UVC tilt is positive up; reframe y is positive down.
        return CGPoint(x: CTPanTiltReframe.fromRaw(v[0], r.pan), y: -CTPanTiltReframe.fromRaw(v[1], r.tilt)).clampedToUnitSquare
    }

    private func panTiltShimValue() -> [Int]? {
        guard panTiltRoutesToReframe, let c = reframe?.center, let r = panTiltRanges() else { return nil }
        return [CTPanTiltReframe.toRaw(Double(c.x), r.pan), CTPanTiltReframe.toRaw(-Double(c.y), r.tilt)]
    }

    // MARK: Defaults

    /// Every settable picture control (not the view) back to its natural value: the profile's natural default,
    /// else auto on for auto toggles, the local mains frequency for anti-flicker, else GET_DEF. Then the
    /// profile's natural defaults for its own controls. `includeAutoOwned: false` leaves exposure, white
    /// balance temperature and focus as the camera has them.
    func resetToNaturalDefaults(includeAutoOwned: Bool = true) {
        let natural = profile.naturalDefaults
        for st in states where st.canSet && !UVCControl.viewIDs.contains(st.id) {
            let id = st.id
            if !includeAutoOwned, ["exposure", "wb-temp", "focus"].contains(id) { continue }
            if let v = natural?.standard?[id] { set(id, [v]) }
            else if UVCControl.autoToggles.contains(id) { setAuto(id, true) }
            else if id == "powerline" { set(id, [(st.max?.first ?? 0) >= 3 ? 3 : Self.mainsIs50Hz ? 1 : 2]) }
            else if let d = st.def { set(id, d) }
        }
        let prof = natural?.profile ?? ["aeMode": 2, "ev": 0, "hdr": 0]
        let gates = Set(profileControls.compactMap(\.enabledWhen?.control))
        for (id, v) in prof where gates.contains(id) { setProfileValue(id, v) }
        // A gated control (EV needs AE auto) is ignored if it lands in the same batch as its gate.
        Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(400))
            for (id, v) in prof where !gates.contains(id) { self?.setProfileValue(id, v) }
        }
    }

    private static var mainsIs50Hz: Bool {
        guard let c = Locale.current.region?.continent?.identifier else { return false }
        return ["150", "142", "002", "009"].contains(c) // Europe, Asia, Africa, Oceania (UN M.49)
    }

    // MARK: Look

    /// Applies a look plan. While an auto is on, the cached manual value is stale, so those controls are
    /// read from the camera first. Returns a short description of what changed, or why nothing did.
    func applyLook(_ adj: LookAdjustment) async -> String {
        var current = values
        let live = ["wb-temp", "exposure", "gain"].filter(isAutoOwned)
        if !live.isEmpty { current.merge(await readStandard(live)) { _, fresh in fresh } }
        let writes = adj.resolve(states: states, current: current)
        guard !writes.isEmpty else { return adj.isEmpty ? "Nothing to change" : "This camera can't do that" }
        for (k, v) in writes { set(k, v) }
        func wrote<V>(_ d: [String: V]) -> [String: V] { d.filter { writes[$0.key] != nil } }
        let summary = LookAdjustment(moves: wrote(adj.moves), levels: wrote(adj.levels), autos: wrote(adj.autos)).summary()
        return summary.prefix(1).uppercased() + summary.dropFirst()
    }

    // MARK: Auto-exposure readout

    /// "Auto: 1/60 s · gain 32" while auto exposure is on and the camera reports it; nil otherwise.
    private(set) var autoReadout: String?
    @ObservationIgnored private var readoutTask: Task<Void, Never>?
    private static let exposureEditIDs: Set<String> = ["ae-mode", "exposure", "gain", "backlight", "powerline"]
    /// True while the readout is on screen. No USB reads for it otherwise.
    var readoutVisible = false {
        didSet { if readoutVisible && !oldValue { Task { await refreshAutoReadout() } } }
    }

    /// Debounced (~0.5 s) one-shot refresh after an exposure-related edit. Never repeats on its own.
    private func scheduleAutoReadout() {
        readoutTask?.cancel()
        guard readoutVisible else { return }
        readoutTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(500))
            guard !Task.isCancelled else { return }
            await self?.refreshAutoReadout()
        }
    }

    /// Reads the auto shutter and gain once: standard exposure/gain, else the Insta360 profile's shutter/iso.
    func refreshAutoReadout() async {
        guard readoutVisible, device != nil else { return }
        var text: String?
        if state("exposure") != nil || state("gain") != nil {
            let r = await readStandard(["ae-mode", "exposure", "gain"])
            if let mode = r["ae-mode"]?.first, UVCControl.isAutoOn("ae-mode", mode) {
                text = ExposureFormat.readout(
                    shutter: r["exposure"]?.first.flatMap { ExposureFormat.shutter(exposure100us: $0) },
                    gainLabel: r["gain"]?.first.map { "gain \($0)" })
            }
        } else if let pc = camera?.profileControls, let ae = pc.controls.first(where: { $0.id == "aeMode" }) {
            let sh = pc.controls.first { $0.id == "shutter" }, iso = pc.controls.first { $0.id == "iso" }
            let r: [String: Int] = await Self.onIO {
                var out: [String: Int] = [:]
                for c in [ae, sh, iso].compactMap({ $0 }) { if let v = try? pc.read(c) { out[c.id] = v } }
                return out
            }
            if r["aeMode"] == 2 {
                text = ExposureFormat.readout(
                    shutter: r["shutter"].flatMap { ExposureFormat.shutter(denominator: $0) },
                    gainLabel: r["iso"].map { "ISO \($0)" })
            }
        }
        autoReadout = text
    }
}
