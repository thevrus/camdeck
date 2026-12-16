import Foundation
import UVCKit

/// Carries out `CameraCommand`s: the one path for the assistant, the URL scheme, Shortcuts, global hotkeys and menus.
extension CameraController {
    /// Carries out one command and shows the result as a toast.
    func run(_ c: CameraCommand) async { showToast(await perform(c)) }

    /// Carries out one command. Returns a short past-tense description, or a reason it could not.
    func perform(_ c: CameraCommand) async -> String {
        switch c {
        case .look(let adj):
            return await controls.applyLook(adj)
        case .zoom(let z):
            guard let st = controls.state("zoom"), st.canSet else { return "This camera cannot zoom." }
            let range = controls.zoomFactorRange
            let target: Double
            switch z {
            case .factor(let f): target = f
            case .widest: target = range.lowerBound
            case .closest: target = range.upperBound
            case .step(let n): target = controls.zoomFactor + Double(n) * (range.upperBound - range.lowerBound) / 8
            }
            let f = min(max(target, range.lowerBound), range.upperBound)
            controls.setZoomFactor(f)
            return "Zoom \(String(format: "%.1f", f))×"
        case .move(let dx, let dy):
            guard let r = controls.reframe else { return "This camera cannot move its view." }
            guard r.canMove else { return "Zoom in first; the view cannot move at 1×." }
            controls.setReframe(center: CGPoint(x: r.center.x + dx, y: r.center.y + dy))
            return "View moved"
        case .format(let res, let fps):
            return selectFormat(resolution: res, fps: fps)
        case .autoFraming(let mode):
            guard let m = AutoFramingMode(rawValue: mode.lowercased()) else { return "Unknown framing mode." }
            if m != .off, !controls.canAutoFrame { return "This camera cannot auto frame." }
            autoFraming = m
            return m == .off ? "Auto framing off" : "Following you (\(m.title.lowercased()))"
        case .preset(let name):
            guard let store = controls.presets else { return "No camera." }
            guard let p = store.find(name) else { return "No preset named \(name)." }
            store.apply(p.id)
            return "Applied \(p.name)"
        case .savePreset(let name):
            guard let store = controls.presets else { return "No camera." }
            return "Saved as \(store.save(name: name ?? store.defaultName).name)"
        case .reset(.view):
            controls.resetView()
            return "View reset"
        case .reset(.image):
            resetImage()
            return "Image reset"
        case .reset(.all):
            restoreDefaults()
            return "Settings reset"
        case .mirror(let on):
            mirrored = on
            return on ? "Mirror on" : "Mirror off"
        case .keepSettings(let on):
            guard let lock = controls.settingsLock else { return "No camera." }
            lock.isEnabled = on
            return on ? "Keeping your settings" : "Settings unlocked"
        }
    }

    /// Resolution names of the camera's modes, largest first, as the parser and the model use them.
    var resolutionNames: [String] {
        var seen: [String] = []
        for f in formats where !seen.contains(f.mode.resolutionName) { seen.append(f.mode.resolutionName) }
        return seen
    }

    /// Picks a mode by resolution name and/or frame rate. Without a resolution the size stays; without a
    /// rate the current one stays, else 30, else the highest.
    private func selectFormat(resolution res: String?, fps: Int?) -> String {
        let cur = formats.first { $0.id == selectedFormatID }
        let want = res.map { VideoMode.resolutionName(parsing: $0) ?? $0 }
        var candidates = formats.filter { f in
            if let want { return f.mode.resolutionName == want }
            if let cur { return f.width == cur.width && f.height == cur.height }
            return true
        }
        if candidates.isEmpty { return "No \(res ?? "") mode on this camera." }
        if let fps {
            let withFPS = candidates.filter { abs($0.fps - fps) <= 1 }
            if withFPS.isEmpty { return "No \(fps) fps mode\(res.map { " at \($0)" } ?? "")." }
            candidates = withFPS
        } else if let cur, candidates.contains(where: { $0.fps == cur.fps }) {
            candidates = candidates.filter { $0.fps == cur.fps }
        } else if candidates.contains(where: { $0.fps == 30 }) {
            candidates = candidates.filter { $0.fps == 30 }
        }
        guard let pick = candidates.max(by: { ($0.height, $0.fps) < ($1.height, $1.fps) }) else { return "No such mode." }
        selectFormat(pick.id)
        return pick.label
    }
}
