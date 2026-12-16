import AppKit
import OSLog
import UVCKit

/// Runs `camdeck://` commands against the camera controller, without needing the window.
@MainActor
final class URLCommandHandler {
    static let shared = URLCommandHandler()
    /// Set once by CamdeckApp.
    var cam: CameraController?
    private static let log = Logger(subsystem: "app.camdeck", category: "url")

    /// Commands run one at a time, in arrival order, so a camera switch finishes before the next command.
    private var queue: Task<Void, Never>?

    func handle(_ urls: [URL]) {
        for url in urls {
            guard let parsed = URLCommand.parse(url) else {
                Self.log.error("Ignoring unrecognized URL: \(url.absoluteString, privacy: .public)")
                continue
            }
            enqueue(parsed)
        }
    }

    /// Entry point for URLs, Shortcuts actions and global hotkeys alike.
    func enqueue(_ command: URLCommand) {
        let previous = queue
        queue = Task { await previous?.value; await run(command) }
    }

    private func run(_ parsed: URLCommand) async {
        guard let cam else { return }
        cam.start() // idempotent; the window may never have appeared
        if let target = parsed.camera, !(await selectCamera(target, on: cam)) {
            return fail(cam, "Camera not found: \(target)")
        }
        guard await waitForCamera(cam), let store = cam.controls.presets else { return fail(cam, "No camera available") }
        switch parsed.command {
        case nil:
            cam.showToast(cam.currentDevice?.localizedName ?? "Camera selected")
        case .reset(.view):
            cam.controls.resetView()
            cam.showToast("View reset")
        case .keepSettings(let on):
            guard let lock = cam.controls.settingsLock else { return fail(cam, "No camera available") }
            lock.isEnabled = on
            cam.showToast(on ? "Settings locked" : "Settings unlocked")
        case .preset(let name):
            guard let preset = store.find(name, fuzzy: false) else { return fail(cam, "No preset named \(name)") }
            store.apply(preset.id)
            cam.showToast("Applied \(preset.name)")
        default:
            if let command = parsed.command { cam.showToast(await cam.perform(command)) }
        }
    }

    private func selectCamera(_ query: String, on cam: CameraController) async -> Bool {
        // Cameras may not be enumerated yet right after launch.
        let deadline = ContinuousClock.now + .seconds(3)
        while true {
            let list = cam.cameras
            let found = list.first { $0.localizedName.caseInsensitiveCompare(query) == .orderedSame }
                ?? list.first { $0.uniqueID == query }
            if let found {
                if cam.selectedID != found.uniqueID { cam.select(found.uniqueID) }
                return await waitForCamera(cam)
            }
            if ContinuousClock.now >= deadline { return false }
            try? await Task.sleep(for: .milliseconds(100))
        }
    }

    /// Waits up to ~3 s for the selected camera to attach (presets and lock exist once it has).
    private func waitForCamera(_ cam: CameraController) async -> Bool {
        let deadline = ContinuousClock.now + .seconds(3)
        while cam.currentDevice == nil || cam.controls.presets == nil {
            if ContinuousClock.now >= deadline { return false }
            try? await Task.sleep(for: .milliseconds(100))
        }
        return true
    }

    private func fail(_ cam: CameraController, _ message: String) {
        Self.log.error("\(message, privacy: .public)")
        cam.showToast(message)
    }
}
