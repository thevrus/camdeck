import Foundation

/// A capture mode as (size, frame rate). Pure, so format selection is unit-testable.
public struct VideoMode: Hashable, Sendable {
    public var width: Int, height: Int, fps: Int
    /// The system video effects (Portrait, Studio Light, Background) can run in this mode. 4K modes usually can't.
    public var effects: Bool
    public init(width: Int, height: Int, fps: Int, effects: Bool = true) {
        self.width = width; self.height = height; self.fps = fps; self.effects = effects
    }
    public var id: String { "\(width)x\(height)@\(fps)" }
    public var isWidescreen: Bool { abs(Double(width) / Double(max(height, 1)) - 16.0 / 9.0) < 0.02 }

    /// "4K", "1440p", "1080p" or "720p" for those heights, else "1440×1080".
    public var resolutionName: String { Self.resolutionName(width: width, height: height) }

    static func resolutionName(width: Int, height: Int) -> String {
        switch height {
        case 2160...: "4K"
        case 1440: "1440p"
        case 1080: "1080p"
        case 720: "720p"
        default: "\(width)×\(height)"
        }
    }

    /// Words people use for each named resolution.
    public static let resolutionWords: [(name: String, words: [String])] = [
        ("4K", ["4k", "uhd", "2160p", "2160"]),
        ("1440p", ["1440p", "1440", "qhd"]),
        ("1080p", ["1080p", "1080", "full hd", "fullhd", "fhd"]),
        ("720p", ["720p", "720", "hd"]),
    ]

    /// The `resolutionName` a phrase means: "Full HD", "1080", "1920x1080" -> "1080p". Nil if it names none.
    public static func resolutionName(parsing text: String) -> String? {
        let t = text.lowercased().trimmingCharacters(in: .whitespaces)
        if let hit = resolutionWords.first(where: { $0.words.contains(t) || $0.words.contains(t.replacingOccurrences(of: " ", with: "")) }) {
            return hit.name
        }
        if let m = t.firstMatch(of: #/^(\d+)\s*[x×]\s*(\d+)$/#), let w = Int(m.1), let h = Int(m.2) {
            return resolutionName(width: w, height: h)
        }
        return nil
    }
}

public enum VideoModeChooser {
    /// Highest resolution with a >= minFPS mode; 16:9 preferred; the highest rate at that size (60 over 30).
    public static func natural(_ modes: [VideoMode], minFPS: Int) -> VideoMode? {
        let ok = modes.filter { $0.fps >= minFPS }
        let wide = ok.filter(\.isWidescreen)
        let pool = wide.isEmpty ? ok : wide
        return pool.min { a, b in
            let pa = a.width * a.height, pb = b.width * b.height
            if pa != pb { return pa > pb }
            return a.fps > b.fps
        }
    }

    /// The default mode: the natural one among modes that keep the system video effects, else among all modes.
    public static func preferred(_ modes: [VideoMode], minFPS: Int) -> VideoMode? {
        natural(modes.filter(\.effects), minFPS: minFPS) ?? natural(modes, minFPS: minFPS)
    }

    /// Rates offered for one supported range: the common rates inside it plus its max.
    public static func offeredRates(minFrameRate: Double, maxFrameRate: Double) -> [Int] {
        let common = [60, 50, 30, 25, 24, 15].filter { Double($0) >= minFrameRate - 0.01 && Double($0) <= maxFrameRate + 0.01 }
        return Array(Set(common + [Int(maxFrameRate.rounded())])).sorted(by: >)
    }
}
