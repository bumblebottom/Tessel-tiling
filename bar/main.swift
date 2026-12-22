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
    guard var s = defaults.string(forKey: key)?.trimmingCharacters(in: .whitespacesAndNewlines) else { return nil }
    if s.hasPrefix("#") { s.removeFirst() }
    if s.hasPrefix("0x") || s.hasPrefix("0X") { s.removeFirst(2) }
    guard s.count == 6, let v = UInt32(s, radix: 16) else { return nil }
    return NSColor(srgbRed: CGFloat((v >> 16) & 0xff) / 255, green: CGFloat((v >> 8) & 0xff) / 255,
                   blue: CGFloat(v & 0xff) / 255, alpha: 1)
}

/// tessel's command-line tool: the user's link first (Homebrew's `tessel setup` makes it),
/// then Homebrew's own paths. Resolved dynamically so installing/moving tessel is picked up.
func tesselPath() -> String? {
    [NSHomeDirectory() + "/.local/bin/tessel", "/opt/homebrew/bin/tessel", "/usr/local/bin/tessel"]
        .first { FileManager.default.isExecutableFile(atPath: $0) }
}

/// Run tessel with arguments and a hard timeout; returns stdout if it exited cleanly with status 0.
func runTessel(_ args: [String], timeout: TimeInterval = 3.5) -> String? {
    guard let exe = tesselPath() else { return nil }
    let p = Process()
    p.executableURL = URL(fileURLWithPath: exe)
    p.arguments = args
    p.standardInput = FileHandle.nullDevice
    let out = Pipe()
    p.standardOutput = out
    p.standardError = FileHandle.nullDevice
    do {
        try p.run()
    } catch {
        try? out.fileHandleForReading.close()
        try? out.fileHandleForWriting.close()
        return nil
    }
    // Kill a hung child so a stalled daemon cannot wedge refreshes forever. Guarded by `lock`
    // before `waitUntilExit()` so we never signal a reaped/recycled PID.
    let lock = NSLock()
    var done = false
    var timedOut = false
    let pid = p.processIdentifier
    let killer = DispatchWorkItem {
        lock.lock()
        let shouldKill = !done
        if shouldKill {
            timedOut = true
            if pid > 0 { kill(pid, SIGTERM) }
        }
        lock.unlock()
        guard shouldKill, pid > 0 else { return }
        usleep(200_000)
        lock.lock()
        if !done { kill(pid, SIGKILL) }
        lock.unlock()
    }
    DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + timeout, execute: killer)
    let data = (try? out.fileHandleForReading.readToEnd()) ?? Data()
    try? out.fileHandleForReading.close()
    lock.lock()
    done = true
    let wasTimedOut = timedOut
    lock.unlock()
    killer.cancel()
    p.waitUntilExit()
    guard !wasTimedOut, p.terminationReason == .exit, p.terminationStatus == 0 else { return nil }
    return String(data: data, encoding: .utf8)
}

struct State: Equatable {
    var current = 0
    var all: [Int] = []
    var layout = "" // dwindle | stack | float of the current workspace
    var mode = "" // a shortcut mode (bind ... mode resize), shown before the numbers
}

struct Drawn: Equatable {
    var state: State?
    var installed: Bool
}

/// `tessel workspaces`: `workspace <n> <active> <shown> <layout>` lines (plus window lines).
func query() -> State? {
    guard let s = runTessel(["workspaces"]) else { return nil }
    var st = State()
    for line in s.split(separator: "\n") {
        let f = line.split(separator: "\t", omittingEmptySubsequences: false)
        if f.count == 2, f[0] == "mode" { st.mode = String(f[1]); continue }
        guard f.count >= 3, f[0] == "workspace", let n = Int(f[1]) else { continue }
        st.all.append(n)
        if f[2] == "1" {
            st.current = n
            if f.count >= 5 { st.layout = String(f[4]) }
        }
    }
    return (st.all.isEmpty || st.current == 0) ? nil : st
}

final class App: NSObject, NSApplicationDelegate, NSMenuDelegate, NSMenuItemValidation {
    var spaces: NSStatusItem!
    var layout: NSStatusItem?
    let spacesMenu = NSMenu()
    let layoutLine = NSMenuItem(title: "", action: nil, keyEquivalent: "")
    let worker = DispatchQueue(label: "io.github.bumblebottom.tessel.bar.worker", qos: .utility)
    var state: State?
    var drawn: Drawn?
    var refreshInFlight = false
    var refreshPending = false

    func applicationDidFinishLaunching(_ n: Notification) {
        // Replace any older instance (e.g. opened via `open -a TesselBar` before an upgrade)
        // with a clean exit (0) so launchd does not respawn it.
        if let bid = Bundle.main.bundleIdentifier {
            let me = ProcessInfo.processInfo.processIdentifier
            for other in NSRunningApplication.runningApplications(withBundleIdentifier: bid)
                where other.processIdentifier != me {
                other.terminate()
            }
        }
        // created right to left: the layout icon sits left of the numbers
        spaces = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        spacesMenu.delegate = self
        spaces.menu = spacesMenu
        let showLayout = defaults.object(forKey: "show-layout") == nil ? true : defaults.bool(forKey: "show-layout")
        if showLayout {
            let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
            let menu = NSMenu()
            menu.delegate = self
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
            self, selector: #selector(handleNotification(_:)),
            name: NSNotification.Name("io.github.bumblebottom.tessel.changed"),
            object: nil, suspensionBehavior: .deliverImmediately)
        NSWorkspace.shared.notificationCenter.addObserver(
            self, selector: #selector(handleNotification(_:)),
            name: NSWorkspace.didWakeNotification, object: nil)
        NotificationCenter.default.addObserver(
            self, selector: #selector(handleAppearanceChange(_:)),
            name: NSColor.systemColorsDidChangeNotification, object: nil)
        NSWorkspace.shared.notificationCenter.addObserver(
            self, selector: #selector(handleAppearanceChange(_:)),
            name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
        // in case a notification is missed (tessel restarting)
        let timer = Timer.scheduledTimer(withTimeInterval: 3.0, repeats: true) { [weak self] _ in self?.refresh() }
        timer.tolerance = 0.5
        refresh()
    }

    @objc func handleNotification(_ n: Notification) {
        refresh()
    }

    @objc func handleAppearanceChange(_ n: Notification) {
        drawSpaces()
    }

    func refresh() {
        if refreshInFlight {
            refreshPending = true
            return
        }
        refreshInFlight = true
        worker.async { [weak self] in
            let result: (State?, Bool) = autoreleasepool {
                let installed = tesselPath() != nil
                return (installed ? query() : nil, installed)
            }
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.refreshInFlight = false
                self.apply(state: result.0, installed: result.1)
                if self.refreshPending {
                    self.refreshPending = false
                    self.refresh()
                }
            }
        }
    }

    func apply(state newState: State?, installed: Bool) {
        state = newState
        let next = Drawn(state: newState, installed: installed)
        if drawn == next { return }
        drawn = next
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

        // (text, highlighted, gap before, dot under it)
        var segs: [(String, Bool, CGFloat, Bool)] = []
        if let st = state {
            if !st.mode.isEmpty {
                segs.append((st.mode, true, 0, false))
            }
            for n in st.all {
                segs.append(("\(n)", n == st.current, segs.isEmpty ? 0 : size * 0.55, n == st.current))
            }
        } else {
            segs.append(("◇ ?", false, 0, false))
        }
        let sizes = segs.map { (text, c, _, _) in
            NSAttributedString(string: text, attributes: [.font: c ? bold : font]).size()
        }
        let pad: CGFloat = 2, dot: CGFloat = 3.5, baseline: CGFloat = 7
        let width = zip(segs, sizes).reduce(pad * 2) { $0 + $1.0.2 + $1.1.width }
        let fontKey = NSAttributedString.Key(kCTFontAttributeName as String)
        let fgKey = NSAttributedString.Key(kCTForegroundColorAttributeName as String)
        let img = NSImage(size: NSSize(width: ceil(width), height: 22), flipped: false) { _ in
            guard let ctx = NSGraphicsContext.current?.cgContext else { return false }
            ctx.textMatrix = .identity
            // Resolve dynamic NSColors inside the drawing handler so they follow the menu bar's
            // current appearance (light/dark mode, wallpaper, and per-display menu bars).
            let curCG = cur.cgColor
            let otherCG = other.cgColor
            var x = pad
            for (k, (text, c, before, dotted)) in segs.enumerated() {
                x += before
                let str = NSAttributedString(
                    string: text,
                    attributes: [fontKey: c ? bold : font, fgKey: c ? curCG : otherCG])
                // Core Text draws at an exact baseline, so the bold and regular digits line up
                ctx.textPosition = CGPoint(x: x, y: baseline)
                CTLineDraw(CTLineCreateWithAttributedString(str), ctx)
                if dotted {
                    ctx.setFillColor(curCG)
                    // a "1" reads off-centre (the eye follows its stem): nudge the dot right
                    let nudge: CGFloat = text == "1" ? 1 : 0
                    ctx.fillEllipse(in: CGRect(x: x + sizes[k].width / 2 - dot / 2 + nudge, y: 0.5,
                                               width: dot, height: dot))
                }
                x += sizes[k].width
            }
            return true
        }
        img.isTemplate = false
        button.attributedTitle = NSAttributedString(string: "")
        button.image = img
        button.imagePosition = .imageOnly
        let offline = drawn?.installed == false ? "tessel is not installed" : "tessel is not running"
        button.toolTip = state.map { $0.mode.isEmpty ? "Workspace \($0.current)" : "Workspace \($0.current), \($0.mode) mode (Escape leaves it)" } ?? offline
    }

    func drawLayout() {
        guard let item = layout else { return }
        let symbol: String, text: String
        if let st = state {
            switch st.layout {
            case "dwindle": (symbol, text) = ("rectangle.split.2x2", "Tiling")
            case "stack": (symbol, text) = ("rectangle.stack", "Stacked")
            case "float": (symbol, text) = ("macwindow", "Floating")
            default: (symbol, text) = ("questionmark.square", st.layout.isEmpty ? "Unknown layout" : st.layout)
            }
            layoutLine.title = "\(text) (workspace \(st.current))"
        } else {
            symbol = "exclamationmark.triangle"
            text = drawn?.installed == false ? "tessel is not installed" : "tessel is not running"
            layoutLine.title = text
        }
        let img = NSImage(systemSymbolName: symbol, accessibilityDescription: text)
        img?.isTemplate = true
        item.button?.image = img
        item.button?.toolTip = text
    }

    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        switch item.action {
        case #selector(toggleTiling), #selector(toggleStack), #selector(go(_:)):
            return state != nil
        default:
            return true
        }
    }

    // the workspaces menu, rebuilt each time it opens
    func menuNeedsUpdate(_ menu: NSMenu) {
        refresh()
        guard menu === spacesMenu else { return }
        menu.removeAllItems()
        if let st = state {
            for n in st.all {
                let mi = NSMenuItem(title: "Workspace \(n)", action: #selector(go(_:)),
                                    keyEquivalent: (1...9).contains(n) ? "\(n)" : "")
                mi.keyEquivalentModifierMask = []
                mi.target = self
                mi.tag = n
                mi.state = n == st.current ? .on : .off
                menu.addItem(mi)
            }
        } else {
            let mi = NSMenuItem(title: tesselPath() == nil ? "tessel is not installed" : "tessel is not running",
                                action: nil, keyEquivalent: "")
            mi.isEnabled = false
            menu.addItem(mi)
        }
        menu.addItem(.separator())
        menu.addItem(NSMenuItem(title: "Quit TesselBar", action: #selector(NSApplication.terminate(_:)), keyEquivalent: ""))
    }

    func runAction(_ args: [String]) {
        worker.async { [weak self] in
            autoreleasepool { _ = runTessel(args) }
            DispatchQueue.main.async { [weak self] in
                self?.refresh()
            }
        }
    }

    @objc func go(_ sender: NSMenuItem) {
        runAction(["workspace", "\(sender.tag)"])
    }

    @objc func toggleTiling() {
        runAction(["layout", "toggle-float"])
    }

    @objc func toggleStack() {
        runAction(["layout", "toggle-stack"])
    }
}

let app = NSApplication.shared
let delegate = App()
app.delegate = delegate
app.setActivationPolicy(.accessory)
app.run()
