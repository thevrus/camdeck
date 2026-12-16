import AppKit
import SwiftUI

/// A few words at a time, parked under the camera. Each phrase replaces the last in the same
/// spot, so the eyes stay put instead of scanning a page. Gaze warping is deliberately absent:
/// a locked stare looks fake on a long call, and it would mean a video pipeline.
///
/// Two windows, one job each: a plain document window to write the script, and a reader
/// that shows only the words. The reader's controls appear on hover, like Picture in Picture.
@Observable @MainActor
final class Prompter {
    static let shared = Prompter()

    var script: String {
        didSet { UserDefaults.standard.set(script, forKey: Keys.script) }
    }
    var wpm: Double {
        didSet { UserDefaults.standard.set(wpm, forKey: Keys.wpm) }
    }
    /// Lines wait for the reader's voice instead of a clock.
    var follow: Bool {
        didSet { UserDefaults.standard.set(follow, forKey: Keys.follow) }
    }

    private(set) var lines: [String] = []
    private(set) var index = 0
    private(set) var playing = false
    private(set) var ended = false
    private(set) var isReading = false
    private(set) var problem: ListenProblem?
    /// Microphone loudness, 0...1, while following the voice.
    private(set) var level: Float = 0

    @ObservationIgnored private var panel: KeyPanel?
    @ObservationIgnored private var editor: NSWindow?
    @ObservationIgnored private var mover: Mover?
    /// The reader's top edge. SwiftUI sets the height; the words stay put when it changes.
    @ObservationIgnored private var top: CGFloat?
    @ObservationIgnored private var timer: Timer?
    @ObservationIgnored private var accum = 0.0
    @ObservationIgnored private var lastTick: Date?
    @ObservationIgnored private var listener: SpeechListener?
    /// Script words, normalized for matching, and where each line's words begin.
    @ObservationIgnored private var spoken: [String] = []
    @ObservationIgnored private var lineStart: [Int] = []
    /// Words of the script already said. Observed: the reader dims them as they're said.
    private var cursor = 0

    private enum Keys {
        static let script = "prompterScript"
        static let wpm = "prompterWPM"
        static let follow = "prompterFollow"
        static let x = "prompterX"
        static let top = "prompterTop"
    }

    var currentLine: String { lines.indices.contains(index) ? lines[index] : "" }
    /// How many of row's words have been said, when following the voice. Nil on a timer.
    func said(inRow row: Int) -> Int? {
        guard follow, lineStart.indices.contains(row) else { return nil }
        let end = row + 1 < lineStart.count ? lineStart[row + 1] : spoken.count
        return min(max(cursor - lineStart[row], 0), end - lineStart[row])
    }

    var progress: Double { lines.isEmpty ? 0 : Double(index + 1) / Double(lines.count) }

    private init() {
        let saved = UserDefaults.standard.double(forKey: Keys.wpm)
        wpm = (60...240).contains(saved) ? saved : 140
        script = UserDefaults.standard.string(forKey: Keys.script) ?? ""
        follow = UserDefaults.standard.object(forKey: Keys.follow) as? Bool ?? true
    }

    // MARK: Actions

    /// The menu command: closes the reader if it's up, else opens the script.
    func toggle() { isReading ? close() : openEditor() }

    func openEditor() {
        let window = ensureEditor()
        NSApp.activate()
        window.makeKeyAndOrderFront(nil)
    }

    /// Reads the script from the top, in the reader under the camera.
    func start() {
        let next = Self.lines(from: script)
        guard !next.isEmpty else { return }
        lines = next
        index = 0
        ended = false
        editor?.orderOut(nil)
        showReader()
        play()
    }

    func play() {
        guard !lines.isEmpty else { return }
        if ended { index = 0 }
        ended = false
        problem = nil
        playing = true
        accum = 0
        lastTick = nil
        if follow { startListening() } else { startTimer() }
    }

    func togglePlay() { playing ? pause() : play() }

    /// Back or forward one line. Restarts that line's clock so it gets its full hold.
    func step(_ delta: Int) {
        guard !lines.isEmpty else { return }
        index = min(max(0, index + delta), lines.count - 1)
        accum = 0
        lastTick = nil
        ended = false
        if lineStart.indices.contains(index) { cursor = lineStart[index] }
    }

    /// Closes the reader. The script and the place in it stay.
    func close() {
        pause()
        panel?.orderOut(nil)
        isReading = false
    }

    func edit() {
        close()
        openEditor()
    }

    func useTimedPacing() {
        follow = false
        play()
    }

    /// Stops reading and shows why, in the reader.
    func fail(_ problem: ListenProblem) {
        self.problem = problem
        pause()
    }

    func pause() {
        playing = false
        stopTimer()
        listener?.stop()
        level = 0
    }

    private func finish() {
        ended = true
        pause()
    }

    // MARK: Lines

    /// Sentence end, else 5 words, else the width of the 22pt line. A blank line is not a pause.
    /// One unsplittable word may still overflow; the view scales that one down.
    static func lines(from script: String, wordsPerLine: Int = 5) -> [String] {
        let words = script.split(whereSeparator: { $0.isWhitespace }).map(String.init)
        guard !words.isEmpty, wordsPerLine > 0 else { return [] }
        var out: [String] = []
        var bucket: [String] = []
        func flush() {
            if !bucket.isEmpty { out.append(bucket.joined(separator: " ")) }
            bucket.removeAll(keepingCapacity: true)
        }
        for word in words {
            if !bucket.isEmpty {
                let candidate = (bucket + [word]).joined(separator: " ")
                if bucket.count >= wordsPerLine || !fits(candidate) { flush() }
            }
            bucket.append(word)
            if endsSentence(word) || bucket.count >= wordsPerLine { flush() }
        }
        flush()
        return out
    }

    /// Speaking time for the line, plus a short breath after a stop so it isn't a metronome.
    /// A non-number speed reads as 140. Abbreviations and "U.S." are not stops.
    static func hold(line: String, wpm: Double) -> TimeInterval {
        let rate = wpm.isFinite ? min(240, max(60, wpm)) : 140
        let words = line.split(whereSeparator: { $0.isWhitespace })
        var t = Double(max(1, words.count)) * 60 / rate
        if let last = words.last, endsSentence(String(last)) { t += 0.45 }
        return t
    }

    /// The reader's geometry, shared by the line splitter and the view so they can't drift apart.
    static let lineSize: CGFloat = 22
    static let readerWidth: CGFloat = 320
    static let readerInset: CGFloat = 22
    private static let lineFont = NSFont.systemFont(ofSize: lineSize, weight: .semibold)
    /// The text column, less a small margin so a line that measures exact never touches the edge.
    private static let maxLineWidth = readerWidth - 2 * readerInset - 6
    private static let abbreviations: Set<String> = [
        "mr", "mrs", "ms", "dr", "prof", "sr", "jr", "st", "vs", "etc", "eg", "ie", "am", "pm", "inc", "ltd"
    ]

    private static let closers: Set<Character> = ["\"", "'", "”", "’", ")", "]", "}", ">"]
    private static let stops: Set<Character> = [".", "?", "!", "…"]

    static func fits(_ line: String) -> Bool {
        (line as NSString).size(withAttributes: [.font: lineFont]).width <= maxLineWidth
    }

    /// True when the word ends a clause. Strips a closing quote. "Dr." and "U.S." do not count.
    private static func endsSentence(_ word: String) -> Bool {
        var chars = Array(word)
        while let last = chars.last, closers.contains(last) { chars.removeLast() }
        guard let last = chars.last, stops.contains(last) else { return false }
        while let last = chars.last, stops.contains(last) { chars.removeLast() }
        if chars.isEmpty { return true }
        if chars.contains(".") || chars.contains("…") { return false }
        let key = String(chars).lowercased()
        if key.count == 1 || abbreviations.contains(key) { return false }
        return true
    }

    private func startListening() {
        indexWords()
        cursor = lineStart.indices.contains(index) ? lineStart[index] : 0
        let locale = SpeechListener.locale(for: script)
        let hints = Self.hints(from: spoken)
        Task { @MainActor in
            if let problem = await SpeechListener.authorize() { return fail(problem) }
            guard playing, follow else { return }
            let l = listener ?? SpeechListener()
            listener = l
            l.onWords = { [weak self] words in MainActor.assumeIsolated { self?.heard(words) } }
            l.onFail = { [weak self] problem in MainActor.assumeIsolated { self?.fail(problem) } }
            l.onLevel = { [weak self] level in
                MainActor.assumeIsolated {
                    guard let self, self.playing else { return }
                    self.level = level
                }
            }
            if let problem = l.start(locale: locale, hints: hints) { fail(problem) }
        }
    }

    private func indexWords() {
        spoken = []; lineStart = []
        for line in lines {
            lineStart.append(spoken.count)
            for word in line.split(whereSeparator: { $0.isWhitespace }) {
                let n = Self.normalize(String(word))
                if !n.isEmpty { spoken.append(n) }
            }
        }
    }

    private func heard(_ words: [String]) {
        guard playing, follow else { return }
        let next = Self.follow(cursor: cursor, script: spoken, heard: words.map(Self.normalize).filter { !$0.isEmpty })
        guard next != cursor else { return }
        cursor = next
        if cursor >= spoken.count {
            index = lines.count - 1
            finish()
        } else {
            index = max(index, Self.line(for: cursor, current: index, lineStart: lineStart))
        }
    }

    /// The line to show once `cursor` words are said. It turns as the line's last word comes up rather
    /// than after it's recognized, which lags the voice by half a second or more. That last word stays
    /// readable on the row above. Short lines wait for their end, so a turn never outruns the reader.
    static func line(for cursor: Int, current: Int, lineStart: [Int]) -> Int {
        var line = current
        while line + 1 < lineStart.count, lineStart[line + 1] <= cursor { line += 1 }
        if line + 1 < lineStart.count {
            let end = lineStart[line + 1]
            if end - cursor <= 1, end - lineStart[line] >= 3 { line += 1 }
        }
        return line
    }

    /// Lowercase letters and digits only, so "Don't," and "dont" match.
    static func normalize(_ word: String) -> String {
        String(word.lowercased().filter { $0.isLetter || $0.isNumber })
    }

    /// Where the reader is after hearing `heard` (the newest recognized words), as a count of script
    /// words said. Only moves forward. One matching word moves at most to the next word, so a
    /// stray "the" can't skip ahead; two or more in a row can jump up to `lookahead` words,
    /// which covers ad-libs and skipped phrases.
    static func follow(cursor: Int, script: [String], heard: [String], lookahead: Int = 24) -> Int {
        let tail = Array(heard.suffix(4))
        guard !tail.isEmpty, cursor < script.count else { return cursor }
        var best = -1, bestScore = 0
        for end in max(0, cursor - 1)..<min(script.count, cursor + lookahead) {
            guard similar(tail[tail.count - 1], script[end]) else { continue }
            var score = 1
            for k in 1..<tail.count {
                let j = end - k
                if j < 0 { break }
                if similar(tail[tail.count - 1 - k], script[j]) { score += 1 }
            }
            guard score >= 2 || end <= cursor else { continue }
            if score > bestScore { best = end; bestScore = score }
        }
        return best < 0 ? cursor : max(cursor, best + 1)
    }

    /// Same word, or close enough for a recognizer slip on a longer word ("colour" / "color").
    static func similar(_ a: String, _ b: String) -> Bool {
        if a == b { return true }
        guard min(a.count, b.count) >= 4, abs(a.count - b.count) <= 2 else { return false }
        return distance(a, b) <= (max(a.count, b.count) >= 8 ? 2 : 1)
    }

    private static func distance(_ a: String, _ b: String) -> Int {
        let a = Array(a), b = Array(b)
        var row = Array(0...b.count)
        for i in 1...a.count {
            var prev = row[0]
            row[0] = i
            for j in 1...b.count {
                let cur = row[j]
                row[j] = min(row[j] + 1, row[j - 1] + 1, prev + (a[i - 1] == b[j - 1] ? 0 : 1))
                prev = cur
            }
        }
        return row[b.count]
    }

    /// The script's longer words, so names and jargon are recognized as written.
    private static func hints(from words: [String]) -> [String] {
        var seen = Set<String>()
        return Array(words.filter { $0.count >= 6 && seen.insert($0).inserted }.prefix(100))
    }

    private func tick() {
        guard playing, !follow, lines.indices.contains(index) else { stopTimer(); return }
        let now = Date()
        let dt = lastTick.map { now.timeIntervalSince($0) } ?? 0
        lastTick = now
        accum += dt
        let need = Self.hold(line: lines[index], wpm: wpm)
        guard accum >= need else { return }
        // Keep the leftover so 0.1s ticks don't drift. A stall still moves one line, not the rest of the script.
        accum -= need
        if accum > need { accum = 0 }
        if index + 1 < lines.count {
            index += 1
        } else {
            finish()
        }
    }

    private func startTimer() {
        stopTimer()
        timer = Timer.scheduledTimer(withTimeInterval: 0.1, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.tick() }
        }
    }

    private func stopTimer() {
        timer?.invalidate()
        timer = nil
    }

    // MARK: Windows

    private func ensureEditor() -> NSWindow {
        if let editor { return editor }
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 620, height: 400),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = "Prompter"
        window.isReleasedWhenClosed = false
        let host = NSHostingView(rootView: ScriptEditor(model: self))
        host.sizingOptions = [.minSize]
        window.contentView = host
        if !window.setFrameUsingName("PrompterEditor") { window.center() }
        window.setFrameAutosaveName("PrompterEditor")
        editor = window
        return window
    }

    private func showReader() {
        let panel = ensurePanel()
        if !isReading {
            if let host = panel.contentView { panel.setContentSize(host.fittingSize) }
            let size = panel.frame.size
            if let corner = savedTopLeft(), onScreen(corner, size: size) {
                pin(corner)
            } else if let screen = NSScreen.main ?? NSScreen.screens.first {
                // Top center, where a built-in or clipped-on camera sits.
                let visible = screen.visibleFrame
                pin(NSPoint(x: visible.midX - size.width / 2, y: visible.maxY - 6))
            }
        }
        panel.orderFrontRegardless()
        panel.makeKey()
        isReading = true
    }

    private func ensurePanel() -> KeyPanel {
        if let panel { return panel }
        let panel = KeyPanel(
            contentRect: NSRect(x: 0, y: 0, width: Self.readerWidth, height: 90),
            styleMask: [.borderless, .nonactivatingPanel, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        panel.level = .floating
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary]
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.hidesOnDeactivate = false
        panel.isMovableByWindowBackground = true
        panel.becomesKeyOnlyIfNeeded = true
        panel.isReleasedWhenClosed = false
        panel.appearance = NSAppearance(named: .darkAqua)
        // Left out of screen capture, so a shared screen doesn't show the words.
        panel.sharingType = .none
        // Min and max both pinned to the view's ideal size, so the window follows SwiftUI's layout.
        let host = NSHostingView(rootView: PrompterReader(model: self))
        host.sizingOptions = [.minSize, .intrinsicContentSize, .maxSize]
        panel.contentView = host
        let mover = Mover()
        mover.moved = { [weak self] in self?.moved() }
        mover.resized = { [weak self] in self?.keepTop() }
        mover.closed = { [weak self] in self?.close() }
        panel.delegate = mover
        self.mover = mover
        self.panel = panel
        return panel
    }

    private func pin(_ corner: NSPoint) {
        top = corner.y
        panel?.setFrameTopLeftPoint(corner)
    }

    /// A resize keeps the window's bottom edge by default; put the top edge back where it was.
    private func keepTop() {
        guard let panel, let top, panel.frame.maxY != top else { return }
        panel.setFrameTopLeftPoint(NSPoint(x: panel.frame.minX, y: top))
    }

    /// A drag sets the new top edge. Saved as the top-left corner, which holds for every height.
    private func moved() {
        guard let panel, isReading else { return }
        top = panel.frame.maxY
        UserDefaults.standard.set(panel.frame.minX, forKey: Keys.x)
        UserDefaults.standard.set(panel.frame.maxY, forKey: Keys.top)
    }

    private func savedTopLeft() -> NSPoint? {
        guard UserDefaults.standard.object(forKey: Keys.top) != nil else { return nil }
        return NSPoint(x: UserDefaults.standard.double(forKey: Keys.x), y: UserDefaults.standard.double(forKey: Keys.top))
    }

    private func onScreen(_ corner: NSPoint, size: NSSize) -> Bool {
        let rect = NSRect(x: corner.x, y: corner.y - size.height, width: size.width, height: size.height).insetBy(dx: -40, dy: -40)
        return NSScreen.screens.contains { $0.visibleFrame.intersects(rect) }
    }

    /// Borderless panels refuse key status by default, which leaves the script box deaf to typing.
    /// Non-activating, so Zoom stays the front app while the keys still land here.
    final class KeyPanel: NSPanel {
        override var canBecomeKey: Bool { true }
        override var canBecomeMain: Bool { false }
    }

    private final class Mover: NSObject, NSWindowDelegate {
        var moved: (@MainActor () -> Void)?
        var resized: (@MainActor () -> Void)?
        var closed: (@MainActor () -> Void)?
        func windowDidMove(_ notification: Notification) { MainActor.assumeIsolated { moved?() } }
        func windowDidResize(_ notification: Notification) { MainActor.assumeIsolated { resized?() } }
        func windowWillClose(_ notification: Notification) { MainActor.assumeIsolated { closed?() } }
    }
}

// MARK: - Script window

struct ScriptEditor: View {
    @Bindable var model: Prompter

    /// Reading time: what you actually plan around. The word count is in the tooltip.
    private func summary(_ n: Int) -> String {
        guard n > 0 else { return "" }
        let minutes = Double(n) / (model.follow ? 140 : model.wpm)
        return minutes < 1 ? "Under 1 min" : "About \(Int(minutes.rounded())) min"
    }

    var body: some View {
        let wordCount = model.script.split(whereSeparator: { $0.isWhitespace }).count
        VStack(spacing: 0) {
            TextEditor(text: $model.script)
                .font(.system(size: 15))
                .lineSpacing(3)
                .scrollContentBackground(.hidden)
                .padding(.horizontal, 16)
                .padding(.vertical, 14)
                .overlay(alignment: .topLeading) {
                    if model.script.isEmpty {
                        Text("Paste or type your script.\nWhen you start, it appears a few words at a time just under your camera.")
                            .font(.system(size: 15))
                            .lineSpacing(3)
                            .foregroundStyle(.tertiary)
                            .padding(.horizontal, 21)
                            .padding(.vertical, 14)
                            .allowsHitTesting(false)
                    }
                }
            Divider()
            HStack(spacing: 12) {
                Picker("Pacing", selection: $model.follow) {
                    Text("Follow Voice").tag(true)
                    Text("Timed").tag(false)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
                .help("Follow Voice turns each line as you say it, recognized on this Mac. Timed turns lines at a steady speed.")
                if !model.follow {
                    Slider(value: $model.wpm, in: 90...200, step: 5)
                        .controlSize(.small)
                        .frame(width: 100)
                        .accessibilityLabel("Speed")
                    Text("\(Int(model.wpm)) wpm")
                        .font(.callout.monospacedDigit())
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 8)
                Text(summary(wordCount))
                    .font(.callout.monospacedDigit())
                    .foregroundStyle(.secondary)
                    .fixedSize()
                    .help("\(wordCount) words")
                Button("Start") { model.start() }
                    .keyboardShortcut(.return, modifiers: .command)
                    .buttonStyle(.borderedProminent)
                    .disabled(wordCount == 0)
                    .help("Start reading (⌘↩)")
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
        }
        .frame(minWidth: 600, minHeight: 260)
    }
}

// MARK: - Reader

struct PrompterReader: View {
    @Bindable var model: Prompter
    @State private var hovering = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        Group {
            if let problem = model.problem { trouble(problem) } else { reading }
        }
        .frame(width: Prompter.readerWidth)
        .fixedSize(horizontal: false, vertical: true)
        .background(HUDMaterial())
        .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
        .onHover { inside in
            withAnimation(.easeOut(duration: 0.15)) { hovering = inside }
        }
        .focusable()
        .focusEffectDisabled()
        .onKeyPress(.space) { model.togglePlay(); return .handled }
        .onKeyPress(.leftArrow) { model.step(-1); return .handled }
        .onKeyPress(.rightArrow) { model.step(1); return .handled }
        .onKeyPress(.escape) { model.close(); return .handled }
    }

    private static let rowHeight: CGFloat = 30
    /// Three whole rows: the one just read, the current one, the next. Rows beyond slide in and out of view.
    private static let currentRow: CGFloat = 1

    // The script is one column that slides up a row at a time, so nothing swaps, blinks or
    // hides. Left-aligned, so every line starts where the eye already is. A fixed height, so
    // the panel never resizes mid-read.
    private var reading: some View {
        ZStack(alignment: .topLeading) {
            if model.ended {
                VStack(spacing: 3) {
                    Text("End of script")
                        .font(.system(size: Prompter.lineSize, weight: .semibold))
                        .foregroundStyle(.white.opacity(0.7))
                    Text("Click to start over")
                        .font(.system(size: 15, weight: .medium))
                        .foregroundStyle(.white.opacity(0.42))
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ForEach(visibleRows, id: \.self) { i in
                    Text(attributed(row: i))
                        .font(.system(size: Prompter.lineSize, weight: .semibold))
                        .lineLimit(1)
                        .minimumScaleFactor(0.55)
                        .frame(maxWidth: .infinity, minHeight: Self.rowHeight, maxHeight: Self.rowHeight, alignment: .leading)
                        .offset(y: (CGFloat(i - model.index) + Self.currentRow) * Self.rowHeight)
                }
            }
        }
        .frame(height: Self.rowHeight * 3, alignment: .topLeading)
        .clipped()
        .mask(edgeFade)
        .animation(reduceMotion ? nil : .spring(response: 0.35, dampingFraction: 1), value: model.index)
        .padding(.horizontal, Prompter.readerInset)
        .padding(.top, 8)
        .padding(.bottom, 16)
        // Paused reads as paused without hovering.
        .opacity(model.playing || model.ended ? 1 : 0.5)
        .overlay(alignment: .bottom) { progressLine }
        .overlay(alignment: .topTrailing) { MicLevel(model: model) }
        .contentShape(.rect)
        .onTapGesture { model.togglePlay() }
        .overlay { if hovering { controls.transition(.opacity) } }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(model.ended ? "End of script" : model.currentLine)
        .accessibilityAddTraits(.isButton)
        .accessibilityHint(model.playing ? "Pauses" : "Plays")
    }

    /// Two rows past each edge stay laid out, so rows entering and leaving do it out of sight.
    private var visibleRows: [Int] {
        guard !model.lines.isEmpty else { return [] }
        return Array(max(0, model.index - 2)...min(model.lines.count - 1, model.index + 3))
    }

    private var edgeFade: some View {
        LinearGradient(stops: [
            .init(color: .clear, location: 0),
            .init(color: .black, location: 0.06),
            .init(color: .black, location: 0.94),
            .init(color: .clear, location: 1),
        ], startPoint: .top, endPoint: .bottom)
    }

    /// The words still to say are the brightest thing in the panel. Said words dim, on the current row
    /// and on the row above (whose last word can still be unsaid after an early turn).
    private func attributed(row i: Int) -> AttributedString {
        let line = model.lines[i]
        let rest: Double = i == model.index ? 1 : (i < model.index ? 0.8 : (i == model.index + 1 ? 0.5 : 0.25))
        guard i <= model.index, let said = model.said(inRow: i) else {
            var plain = AttributedString(line)
            plain.foregroundColor = .white.opacity(i < model.index ? 0.22 : rest)
            return plain
        }
        var out = AttributedString()
        var counted = 0
        for (k, word) in line.split(separator: " ").enumerated() {
            let done = counted < said
            if !Prompter.normalize(String(word)).isEmpty { counted += 1 }
            var piece = AttributedString((k > 0 ? " " : "") + word)
            piece.foregroundColor = .white.opacity(done ? 0.22 : rest)
            out += piece
        }
        return out
    }

    private var progressLine: some View {
        GeometryReader { geo in
            Capsule()
                .fill(.white.opacity(0.12))
                .overlay(alignment: .leading) {
                    Capsule()
                        .fill(.white.opacity(0.55))
                        .frame(width: max(2, geo.size.width * model.progress))
                }
        }
        .frame(height: 2)
        .padding(.horizontal, Prompter.readerInset)
        .padding(.bottom, 8)
        .animation(reduceMotion ? nil : .easeOut(duration: 0.25), value: model.progress)
        .accessibilityHidden(true)
    }

    private var controls: some View {
        ZStack {
            Color.black.opacity(0.55)
            HStack(spacing: 26) {
                glyph("backward.end.fill", size: 13, help: "Previous Line (←)") { model.step(-1) }
                glyph(model.playing ? "pause.fill" : "play.fill", size: 22,
                      help: model.playing ? "Pause (Space)" : "Play (Space)") { model.togglePlay() }
                glyph("forward.end.fill", size: 13, help: "Next Line (→)") { model.step(1) }
            }
        }
        .overlay(alignment: .topLeading) {
            glyph("xmark", size: 10, help: "Close (Esc)") { model.close() }.padding(9)
        }
        .overlay(alignment: .topTrailing) {
            glyph("text.alignleft", size: 11, help: "Edit Script") { model.edit() }.padding(9)
        }
    }

    private func trouble(_ problem: ListenProblem) -> some View {
        VStack(spacing: 10) {
            Text(problem.message)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(.white.opacity(0.9))
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
            if let url = problem.settings {
                Button("Open System Settings") { NSWorkspace.shared.open(url) }
                    .controlSize(.small)
            } else {
                Button("Use Timed Pacing") { model.useTimedPacing() }
                    .controlSize(.small)
            }
        }
        .padding(.horizontal, 26)
        .padding(.top, 16)
        .padding(.bottom, 14)
        .frame(maxWidth: .infinity)
        .overlay(alignment: .topLeading) {
            glyph("xmark", size: 10, help: "Close (Esc)") { model.close() }
                .padding(9)
                .opacity(hovering ? 1 : 0)
        }
    }

    private func glyph(_ name: String, size: CGFloat, help: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: name)
                .font(.system(size: size, weight: .semibold))
                .foregroundStyle(.white.opacity(0.92))
                .frame(width: size + 14, height: size + 14)
                .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .help(help)
        .accessibilityLabel(help)
    }
}

/// Its own view, so the ~10 Hz level only re-renders the glyph, not the script rows.
private struct MicLevel: View {
    let model: Prompter

    var body: some View {
        if model.follow && model.playing {
            Image(systemName: "mic.fill")
                .font(.system(size: 9, weight: .semibold))
                .foregroundStyle(.white.opacity(0.3 + 0.7 * Double(model.level)))
                .padding(9)
                .animation(.linear(duration: 0.08), value: model.level)
                .accessibilityLabel("Listening")
        }
    }
}

/// The system HUD material: dark, translucent, and solid when Reduce Transparency is on.
private struct HUDMaterial: NSViewRepresentable {
    func makeNSView(context: Context) -> NSVisualEffectView {
        let view = NSVisualEffectView()
        view.material = .hudWindow
        view.blendingMode = .behindWindow
        view.state = .active
        return view
    }

    func updateNSView(_ view: NSVisualEffectView, context: Context) {}
}
