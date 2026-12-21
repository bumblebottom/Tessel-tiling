// Test harness: makes real titled windows directly on another desktop (moving its
// own windows is allowed without the scripting addition), then takes commands on
// stdin: open N | close | hide | show | mini | quit. Prints window ids.
import AppKit

@_silgen_name("SLSMainConnectionID") func SLSMainConnectionID() -> Int32
@_silgen_name("SLSMoveWindowsToManagedSpace") func SLSMoveWindowsToManagedSpace(_ cid: Int32, _ wids: CFArray, _ sid: UInt64)
@_silgen_name("SLSCopySpacesForWindows") func SLSCopySpacesForWindows(_ cid: Int32, _ mask: Int32, _ wids: CFArray) -> CFArray
@_silgen_name("SLSCopyManagedDisplaySpaces") func SLSCopyManagedDisplaySpaces(_ cid: Int32) -> CFArray

func spaceID(desktop: Int) -> UInt64? {
    var n = 0
    for d in SLSCopyManagedDisplaySpaces(SLSMainConnectionID()) as! [[String: Any]] {
        for s in d["Spaces"] as! [[String: Any]] where (s["type"] as? Int ?? 0) == 0 {
            n += 1
            if n == desktop { return (s["ManagedSpaceID"] as! NSNumber).uint64Value }
        }
    }
    return nil
}

let desktop = Int(CommandLine.arguments.dropFirst().first ?? "2") ?? 2
let app = NSApplication.shared
// .prohibited at launch so starting the harness never steals focus; with --focusable it
// becomes an accessory app afterwards, so focus tests can focus its windows.
app.setActivationPolicy(.prohibited)
if CommandLine.arguments.contains("--focusable") {
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { app.setActivationPolicy(.accessory) }
}
var windows: [NSWindow] = []

func open(_ count: Int, increments: Bool = false) {
    guard let sid = spaceID(desktop: desktop) else { print("no desktop \(desktop)"); return }
    for _ in 0..<count {
        let w = NSWindow(contentRect: NSRect(x: 100, y: 100, width: 500, height: 400),
                         styleMask: [.titled, .closable, .miniaturizable, .resizable],
                         backing: .buffered, defer: false)
        w.title = "tessel-test \(windows.count + 1)"
        w.isReleasedWhenClosed = false
        if increments { w.contentResizeIncrements = NSSize(width: 37, height: 23) }  // like a terminal
        w.backgroundColor = NSColor(calibratedHue: CGFloat(windows.count % 7) / 7, saturation: 0.5, brightness: 0.8, alpha: 1)
        // invisible and on all desktops for a moment, so the WM can grab its AX element
        // (apps only vend elements for windows on the active space)
        w.alphaValue = 0
        w.ignoresMouseEvents = true
        w.collectionBehavior = [.canJoinAllSpaces]
        w.orderFront(nil)
        windows.append(w)
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.6) {
            w.collectionBehavior = []
            settle(w, sid, tries: 50)
        }
    }
}

func spaces(of w: NSWindow) -> [UInt64] {
    (SLSCopySpacesForWindows(SLSMainConnectionID(), 0x7, [w.windowNumber] as CFArray) as? [NSNumber] ?? []).map { $0.uint64Value }
}

/// Move until the window server reports it on `sid` (and only there); show it only then,
/// so a test window never becomes visible on the desktop the user is looking at.
func settle(_ w: NSWindow, _ sid: UInt64, tries: Int) {
    if spaces(of: w) == [sid] {
        w.alphaValue = 1
        w.ignoresMouseEvents = false
        print("opened \(w.windowNumber)"); fflush(stdout)
        return
    }
    if tries == 0 { print("failed \(w.windowNumber)"); fflush(stdout); w.close(); return }
    SLSMoveWindowsToManagedSpace(SLSMainConnectionID(), [w.windowNumber] as CFArray, sid)
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.02) { settle(w, sid, tries: tries - 1) }
}

func handle(_ line: String) {
    let p = line.split(separator: " ").map(String.init)
    guard let cmd = p.first else { return }
    let idx = p.count > 1 ? Int(p[1]) : nil
    func target() -> NSWindow? { idx.flatMap { i in windows.first { $0.windowNumber == i } } ?? windows.last { $0.isVisible } }
    switch cmd {
    case "open": open(idx ?? 1)
    case "openinc": open(idx ?? 1, increments: true)
    case "opennative":  // plain window on the active desktop, made key like a real new window
        let w = NSWindow(contentRect: NSRect(x: 200, y: 200, width: 500, height: 400),
                         styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        w.title = "tessel-native \(windows.count + 1)"
        w.isReleasedWhenClosed = false
        windows.append(w)
        NSApp.activate(ignoringOtherApps: true)
        w.makeKeyAndOrderFront(nil)
        print("opened \(w.windowNumber)")
    case "openhere":  // titled window on the active desktop, not activated; optional min size
        let w = NSWindow(contentRect: NSRect(x: 300 + 40 * windows.count, y: 300, width: 500, height: 400),
                         styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        w.title = "tessel-test \(windows.count + 1)"
        w.isReleasedWhenClosed = false
        if p.count > 2, let mw = Double(p[1]), let mh = Double(p[2]) { w.minSize = NSSize(width: mw, height: mh) }
        if p.count > 3 && p[3] == "inc" { w.contentResizeIncrements = NSSize(width: 37, height: 23) }
        w.backgroundColor = NSColor(calibratedHue: CGFloat(windows.count % 7) / 7, saturation: 0.5, brightness: 0.8, alpha: 1)
        windows.append(w)
        w.orderFront(nil)
        print("opened \(w.windowNumber)")
    case "frame":  // the app moving its own window: frame <id> x y w h (top-left coords)
        if p.count == 6, let i = Int(p[1]), let w = windows.first(where: { $0.windowNumber == i }),
           let x = Double(p[2]), let y = Double(p[3]), let ww = Double(p[4]), let hh = Double(p[5]) {
            let ph = NSScreen.screens[0].frame.height
            w.setFrame(NSRect(x: x, y: ph - y - hh, width: ww, height: hh), display: true)
            print("framed \(i)")
        }
    case "hang": print("hanging"); fflush(stdout); Thread.sleep(forTimeInterval: Double(idx ?? 3)); print("unhung")
    case "close": if let w = target() { w.close(); windows.removeAll { $0 === w }; print("closed \(w.windowNumber)") }
    case "hide": if let w = target() { w.orderOut(nil); print("hid \(w.windowNumber)") }   // close-to-tray
    case "show": if let w = windows.first(where: { !$0.isVisible }) {
        if let sid = spaceID(desktop: desktop) { SLSMoveWindowsToManagedSpace(SLSMainConnectionID(), [w.windowNumber] as CFArray, sid) }
        w.orderFront(nil); print("shown \(w.windowNumber)") }
    case "mini": if let w = target() { w.miniaturize(nil); print("minimized \(w.windowNumber)") }
    case "unmini":  // always answers, so a caller waiting for the reply never hangs
        if let w = windows.first(where: { $0.isMiniaturized || !$0.isVisible }) { w.deminiaturize(nil); w.orderFront(nil); print("restored \(w.windowNumber)") }
        else { print("nothing minimized") }
    case "quit": exit(0)
    default: print("?")
    }
    fflush(stdout)
}

DispatchQueue.global().async {
    while let line = readLine() { DispatchQueue.main.async { handle(line) } }
    DispatchQueue.main.async { exit(0) }
}
app.run()
