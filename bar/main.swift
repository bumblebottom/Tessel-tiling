// TesselBar: tessel's menu bar items.
//  - workspaces: the numbers of tessel's workspaces, the current one bold with a dot;
//    click for a menu to switch.
//  - layout: an icon for the current workspace's layout (tiling, stacked or floating);
//    click to toggle tiling.
// It reads `tessel workspaces` whenever tessel posts io.github.bumblebottom.tessel.changed
// (and every few seconds, in case tessel restarted).
//
// Settings (then quit TesselBar from its menu; it starts again at login, or run
// `open -a TesselBar`):
//   defaults write io.github.bumblebottom.tessel.bar current-color 7aa2f7   # hex RGB
//   defaults write io.github.bumblebottom.tessel.bar other-color 565f89
//   defaults write io.github.bumblebottom.tessel.bar show-layout -bool false
// Colors default to the system accent color and the secondary label color.
import AppKit

let defaults = UserDefaults.standard

func hexColor(_ key: String) -> NSColor? {
    guard var s = defaults.string(forKey: key)?.trimmingCharacters(in: .whitespaces) else { return nil }
    if s.hasPrefix("#") { s.removeFirst() }
    if s.hasPrefix("0x") { s.removeFirst(2) }
    guard s.count == 6, let v = UInt32(s, radix: 16) else { return nil }
    return NSColor(srgbRed: CGFloat((v >> 16) & 0xff) / 255, green: CGFloat((v >> 8) & 0xff) / 255,
                   blue: CGFloat(v & 0xff) / 255, alpha: 1)
}

/// tessel's command-line tool: the user's link first (Homebrew's `tessel setup` makes it),
/// then Homebrew's own paths.
let tessel: String? = [NSHomeDirectory() + "/.local/bin/tessel", "/opt/homebrew/bin/tessel",
                       "/usr/local/bin/tessel"].first { FileManager.default.isExecutableFile(atPath: $0) }

/// Run tessel with arguments; its output if it succeeded.
func runTessel(_ args: [String]) -> String? {
    guard let exe = tessel else { return nil }
    let p = Process()
    p.executableURL = URL(fileURLWithPath: exe)
    p.arguments = args
    let out = Pipe()
    p.standardOutput = out
    p.standardError = FileHandle.nullDevice
    do { try p.run() } catch { return nil }
    let d = out.fileHandleForReading.readDataToEndOfFile()
    p.waitUntilExit()
    return p.terminationStatus == 0 ? String(data: d, encoding: .utf8) : nil
}

struct State: Equatable {
    var current = 0
    var all: [Int] = []
    var layout = "" // dwindle | stack | float of the current workspace
}

/// `tessel workspaces`: `workspace <n> <active> <shown> <layout>` lines (plus window lines).
func query() -> State? {
    guard let s = runTessel(["workspaces"]) else { return nil }
    var st = State()
    for line in s.split(separator: "\n") {
        let f = line.split(separator: "\t", omittingEmptySubsequences: false)
        guard f.count >= 3, f[0] == "workspace", let n = Int(f[1]) else { continue }
        st.all.append(n)
        if f[2] == "1" {
            st.current = n
            if f.count >= 5 { st.layout = String(f[4]) }
        }
    }
    return st.all.isEmpty ? nil : st
}

final class App: NSObject, NSApplicationDelegate, NSMenuDelegate {
    var spaces: NSStatusItem!
    var layout: NSStatusItem?
    let spacesMenu = NSMenu()
    let layoutLine = NSMenuItem(title: "", action: nil, keyEquivalent: "")
    var state: State?
    var drawn: State?? = .none

    func applicationDidFinishLaunching(_ n: Notification) {
        // created right to left: the layout icon sits left of the numbers
        spaces = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        spacesMenu.delegate = self
        spaces.menu = spacesMenu
        if defaults.object(forKey: "show-layout") as? Bool ?? true {
            let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
            let menu = NSMenu()
            layoutLine.isEnabled = false
            menu.addItem(layoutLine)
            menu.addItem(.separator())
            menu.addItem(withTitle: "Toggle Tiling", action: #selector(toggleTiling), keyEquivalent: "").target = self
            menu.addItem(withTitle: "Toggle Stacked", action: #selector(toggleStack), keyEquivalent: "").target = self
            menu.addItem(.separator())
            menu.addItem(withTitle: "Quit TesselBar", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "")
            item.menu = menu
            layout = item
        }
        DistributedNotificationCenter.default().addObserver(
            self, selector: #selector(refresh), name: NSNotification.Name("io.github.bumblebottom.tessel.changed"),
            object: nil, suspensionBehavior: .deliverImmediately)
        NSWorkspace.shared.notificationCenter.addObserver(
            self, selector: #selector(refresh), name: NSWorkspace.didWakeNotification, object: nil)
        // in case a notification is missed (tessel restarting)
        Timer.scheduledTimer(withTimeInterval: 3.0, repeats: true) { [weak self] _ in self?.refresh() }
        refresh()
    }

    @objc func refresh() {
        state = query()
        if drawn == .some(state) { return }
        drawn = .some(state)
        drawSpaces()
        drawLayout()
    }

    func drawSpaces() {
        guard let button = spaces.button else { return }
        let size: CGFloat = 15
        let font = NSFont.monospacedDigitSystemFont(ofSize: size, weight: .regular)
        let bold = NSFont.monospacedDigitSystemFont(ofSize: size, weight: .bold)
        let cur = hexColor("current-color") ?? .controlAccentColor
        let other = hexColor("other-color") ?? .secondaryLabelColor

        // (text, is current, gap before)
        var segs: [(NSAttributedString, Bool, CGFloat)] = []
        if let st = state {
            for (k, n) in st.all.enumerated() {
                let c = n == st.current
                segs.append((NSAttributedString(string: "\(n)", attributes: [.font: c ? bold : font,
                             .foregroundColor: c ? cur : other]), c, k == 0 ? 0 : size * 0.55))
            }
        } else {
            segs.append((NSAttributedString(string: "◇ ?", attributes: [.font: font, .foregroundColor: other]), false, 0))
        }
        let sizes = segs.map { $0.0.size() }
        let pad: CGFloat = 2, dot: CGFloat = 3.5, baseline: CGFloat = 7
        let width = zip(segs, sizes).reduce(pad * 2) { $0 + $1.0.2 + $1.1.width }
        let img = NSImage(size: NSSize(width: ceil(width), height: 22), flipped: false) { _ in
            guard let ctx = NSGraphicsContext.current?.cgContext else { return false }
            ctx.textMatrix = .identity
            var x = pad
            for (k, (str, c, before)) in segs.enumerated() {
                x += before
                // Core Text draws at an exact baseline, so the bold and regular digits line up
                ctx.textPosition = CGPoint(x: x, y: baseline)
                CTLineDraw(CTLineCreateWithAttributedString(str), ctx)
                if c {
                    cur.setFill()
                    // a "1" reads off-centre (the eye follows its stem): nudge the dot right
                    let nudge: CGFloat = str.string == "1" ? 1 : 0
                    NSBezierPath(ovalIn: NSRect(x: x + sizes[k].width / 2 - dot / 2 + nudge, y: 0.5,
                                                width: dot, height: dot)).fill()
                }
                x += sizes[k].width
            }
            return true
        }
        img.isTemplate = false
        button.attributedTitle = NSAttributedString(string: "")
        button.image = img
        button.imagePosition = .imageOnly
        button.toolTip = state.map { "Workspace \($0.current)" } ?? "tessel is not running"
    }

    func drawLayout() {
        guard let item = layout else { return }
        let symbol: String, text: String
        switch state?.layout {
        case "dwindle": (symbol, text) = ("rectangle.split.2x2", "Tiling")
        case "stack": (symbol, text) = ("rectangle.stack", "Stacked")
        case "float": (symbol, text) = ("macwindow", "Floating")
        default: (symbol, text) = ("exclamationmark.triangle", "tessel is not running")
        }
        let img = NSImage(systemSymbolName: symbol, accessibilityDescription: text)
        img?.isTemplate = true
        item.button?.image = img
        item.button?.toolTip = text
        layoutLine.title = state == nil ? text : "\(text) (workspace \(state!.current))"
    }

    // the workspaces menu, rebuilt each time it opens
    func menuNeedsUpdate(_ menu: NSMenu) {
        refresh()
        menu.removeAllItems()
        if let st = state {
            for n in st.all {
                let mi = NSMenuItem(title: "Workspace \(n)", action: #selector(go(_:)), keyEquivalent: n <= 9 ? "\(n)" : "")
                mi.keyEquivalentModifierMask = []
                mi.target = self
                mi.tag = n
                mi.state = n == st.current ? .on : .off
                menu.addItem(mi)
            }
        } else {
            let mi = NSMenuItem(title: tessel == nil ? "tessel is not installed" : "tessel is not running",
                                action: nil, keyEquivalent: "")
            mi.isEnabled = false
            menu.addItem(mi)
        }
        menu.addItem(.separator())
        menu.addItem(NSMenuItem(title: "Quit TesselBar", action: #selector(NSApplication.terminate(_:)), keyEquivalent: ""))
    }

    @objc func go(_ sender: NSMenuItem) {
        _ = runTessel(["workspace", "\(sender.tag)"])
        refresh()
    }

    @objc func toggleTiling() {
        _ = runTessel(["layout", "toggle-float"])
        refresh()
    }

    @objc func toggleStack() {
        _ = runTessel(["layout", "toggle-stack"])
        refresh()
    }
}

let app = NSApplication.shared
let delegate = App()
app.delegate = delegate
app.setActivationPolicy(.accessory)
app.run()
