import XCTest
@testable import Camdeck

@MainActor
final class PrompterTests: XCTestCase {
    private func words(in lines: [String]) -> [String] {
        lines.flatMap { $0.split(whereSeparator: { $0.isWhitespace }).map(String.init) }
    }

    /// A line you can say in one glance: not an abbreviation flash, not a clipped row, and the words all survive.
    func testLinesStaySpeakable() {
        let script = "Dr. Smith went home. U.S. sales grew today and again. e.g. the camera stays put. He said \"go.\" Wait... anthropomorphic extraordinarily incomprehensible misunderstanding."
        let lines = Prompter.lines(from: script)
        XCTAssertEqual(words(in: lines), words(in: [script]))
        XCTAssertFalse(lines.contains("Dr."))
        XCTAssertFalse(lines.contains("U.S."))
        XCTAssertFalse(lines.contains("e.g."))
        XCTAssertTrue(lines.allSatisfy { $0.split(whereSeparator: { $0.isWhitespace }).count <= 5 })
        for line in lines where line.contains(" ") {
            XCTAssertTrue(Prompter.fits(line), line)
        }

        XCTAssertEqual(Prompter.lines(from: "   \n\t  "), [])
        XCTAssertEqual(Prompter.lines(from: ""), [])

        let many = Array(repeating: "alpha", count: 20_000).joined(separator: " ")
        let packed = Prompter.lines(from: many)
        XCTAssertEqual(words(in: packed).count, 20_000)
        XCTAssertTrue(packed.allSatisfy { $0.split(separator: " ").count <= 5 })
    }

    /// Hold tracks the words, breathes after a real stop, and stays finite when the speed is garbage.
    func testHoldStaysFiniteAndBreathes() {
        let plain = Prompter.hold(line: "four words live here", wpm: 120)
        XCTAssertEqual(plain, 4 * 60 / 120, accuracy: 0.001)
        let stop = Prompter.hold(line: "four words live here.", wpm: 120)
        XCTAssertEqual(stop - plain, 0.45, accuracy: 0.001)
        let quoted = Prompter.hold(line: "go.\"", wpm: 140)
        XCTAssertGreaterThan(quoted, Prompter.hold(line: "go", wpm: 140))
        XCTAssertEqual(Prompter.hold(line: "Dr. Smith", wpm: 140), Prompter.hold(line: "Dr Smith", wpm: 140), accuracy: 0.001)

        for bad in [Double.nan, .infinity, -.infinity, 0, -40, 10_000] {
            let t = Prompter.hold(line: "Hello.", wpm: bad)
            XCTAssertTrue(t.isFinite && t > 0, "\(bad) -> \(t)")
        }
    }

    /// The script box only takes typing if the borderless panel can become key.
    func testPanelTakesKeys() {
        let panel = Prompter.KeyPanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: true)
        XCTAssertTrue(panel.canBecomeKey)
        XCTAssertFalse(panel.canBecomeMain)
    }

    /// The line follows the voice: forward only, no skip on a stray common word, recovers from ad-libs.
    func testFollowTracksTheVoice() {
        let script = "the quick brown fox jumps over the lazy dog".split(separator: " ").map(String.init)
        XCTAssertEqual(Prompter.follow(cursor: 0, script: script, heard: ["the", "quick"]), 2)
        XCTAssertEqual(Prompter.follow(cursor: 0, script: script, heard: ["the"]), 1)
        XCTAssertEqual(Prompter.follow(cursor: 2, script: script, heard: ["the"]), 2, "a stray 'the' must not skip ahead")
        XCTAssertEqual(Prompter.follow(cursor: 0, script: script, heard: ["um", "lazy", "dog"]), 9, "skipped words")
        XCTAssertEqual(Prompter.follow(cursor: 5, script: script, heard: ["quick", "brown"]), 5, "never back")
        XCTAssertEqual(Prompter.follow(cursor: 1, script: script, heard: ["the", "quik", "brown"]), 3, "recognizer slip")
        XCTAssertEqual(Prompter.follow(cursor: 3, script: script, heard: ["so", "anyway"]), 3, "ad-lib holds the line")
        XCTAssertEqual(Prompter.follow(cursor: 9, script: script, heard: ["dog"]), 9)
        XCTAssertEqual(Prompter.follow(cursor: 0, script: [], heard: ["dog"]), 0)

        let loop = "go now go now go now".split(separator: " ").map(String.init)
        XCTAssertEqual(Prompter.follow(cursor: 2, script: loop, heard: ["go", "now", "go", "now"]), 4, "repeat lands on the next copy")
        XCTAssertEqual(Prompter.follow(cursor: 4, script: loop, heard: ["go", "now", "go", "now"]), 4, "stale words don't push on")

        XCTAssertEqual(Prompter.normalize("Don't,"), "dont")
        XCTAssertEqual(Prompter.normalize("—"), "")
    }

    /// The reader opens under the camera, follows SwiftUI's height, and keeps its top edge when a problem grows it.
    func testReaderKeepsTopWhenContentGrows() throws {
        _ = NSApplication.shared
        let model = Prompter.shared
        model.follow = false
        model.script = "Hello there. This is a test of the prompter window."
        model.start()
        defer { model.close() }
        let panel = try XCTUnwrap(NSApp.windows.first { $0 is Prompter.KeyPanel })
        func settle() {
            RunLoop.main.run(until: Date().addingTimeInterval(0.2))
            panel.layoutIfNeeded()
        }
        settle()
        XCTAssertTrue(model.isReading)
        XCTAssertTrue(model.playing)
        let reading = panel.frame
        XCTAssertEqual(reading.width, 320, accuracy: 0.5)

        model.pause()
        settle()
        XCTAssertEqual(panel.frame.height, reading.height, accuracy: 0.5, "pausing doesn't resize")

        model.fail(ListenProblem(message: String(repeating: "The microphone is off. ", count: 6)))
        settle()
        XCTAssertFalse(model.playing)
        XCTAssertGreaterThan(panel.frame.height, reading.height)
        XCTAssertEqual(panel.frame.maxY, reading.maxY, accuracy: 0.5, "top edge holds")

        model.close()
        XCTAssertFalse(panel.isVisible)
        XCTAssertFalse(model.isReading)
    }

    /// The line turns as its last word comes up, so recognition lag doesn't stall the reader.
    func testLineTurnsOnTheLastWord() {
        // Lines of 4, 2 and 3 words.
        let starts = [0, 4, 6]
        XCTAssertEqual(Prompter.line(for: 2, current: 0, lineStart: starts), 0)
        XCTAssertEqual(Prompter.line(for: 3, current: 0, lineStart: starts), 1, "one word left: turn now")
        XCTAssertEqual(Prompter.line(for: 5, current: 1, lineStart: starts), 1, "a 2-word line waits for its end")
        XCTAssertEqual(Prompter.line(for: 6, current: 1, lineStart: starts), 2)
        XCTAssertEqual(Prompter.line(for: 8, current: 2, lineStart: starts), 2, "the last line has nowhere to go")
        XCTAssertEqual(Prompter.line(for: 7, current: 0, lineStart: starts), 2, "a skipped phrase jumps ahead")
    }
}
