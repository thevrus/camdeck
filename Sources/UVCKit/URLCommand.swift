import Foundation

/// What a `camdeck://` URL (Shortcuts, Raycast, `open -g`) asks for: a camera command, a camera to select, or both.
public struct URLCommand: Equatable, Sendable {
    public var command: CameraCommand?
    /// Camera by localized name or unique ID, from `camdeck://camera/<name>` or `?camera=`.
    public var camera: String?

    public init(command: CameraCommand?, camera: String?) { self.command = command; self.camera = camera }

    /// Nil for anything unrecognized. A preset may be a name or a 1-based number.
    public static func parse(_ url: URL) -> URLCommand? {
        guard url.scheme?.lowercased() == "camdeck",
              let comps = URLComponents(url: url, resolvingAgainstBaseURL: false),
              let host = comps.host?.lowercased(), !host.isEmpty else { return nil }
        // Split the encoded path first so an encoded "%2F" stays inside one argument.
        let args = comps.percentEncodedPath.split(separator: "/", omittingEmptySubsequences: true)
            .compactMap { String($0).removingPercentEncoding }
        let camera = comps.queryItems?.first { $0.name == "camera" }?.value.flatMap { $0.isEmpty ? nil : $0 }

        func blank(_ s: String) -> Bool { s.trimmingCharacters(in: .whitespaces).isEmpty }
        switch (host, args.count) {
        case ("preset", 1) where !blank(args[0]): return URLCommand(command: .preset(args[0]), camera: camera)
        case ("reset-view", 0): return URLCommand(command: .reset(.view), camera: camera)
        case ("reset", 0): return URLCommand(command: .reset(.all), camera: camera)
        case ("reset-image", 0): return URLCommand(command: .reset(.image), camera: camera)
        case ("lock", 1) where args[0].lowercased() == "on": return URLCommand(command: .keepSettings(true), camera: camera)
        case ("lock", 1) where args[0].lowercased() == "off": return URLCommand(command: .keepSettings(false), camera: camera)
        case ("camera", 1) where !blank(args[0]): return URLCommand(command: nil, camera: args[0])
        default: return nil
        }
    }
}
