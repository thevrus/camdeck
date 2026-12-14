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
}

public enum VideoModeChooser {
    /// Highest resolution with a >= minFPS mode; 16:9 preferred; the highest rate at that size (60 over 30).
    public static func natural(_ modes: [VideoMode], minFPS: Int) -> VideoMode? {
        let ok = modes.filter { $0.fps >= minFPS }
        let wide = ok.filter { abs(Double($0.width) / Double(max($0.height, 1)) - 16.0 / 9.0) < 0.02 }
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
