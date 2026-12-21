#!/usr/bin/env python3 -I
"""Live test against the real window server, sandboxed: a dev daemon manages only the
harness app's windows (TESSEL_SANDBOX_PID) and never moves focus, so it can run while
another window manager and the user's own windows are untouched.

  tests/live_sandbox.py            (builds nothing; run cargo build --release first)
"""
import tempfile
import os, re, subprocess, sys, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.path.join(ROOT, "target/release/tessel")
LOG = os.environ.get("TESSEL_TEST_LOG", "/tmp/tessel-sandbox.log")
fails = []

def tessel(*a, check=True):
    r = subprocess.run([BIN, *a], capture_output=True, text=True, timeout=10)
    if check and r.returncode != 0:
        raise RuntimeError(f"tessel {' '.join(a)}: {r.stderr.strip()}")
    return r.stdout

def query():
    out = tessel("query")
    wins, areas, ws_of = {}, {}, {}
    cur = None
    for line in out.splitlines():
        m = re.match(r"display (\d+) workspace (\d+) area (-?\d+),(-?\d+) (\d+)x(\d+)", line)
        if m:
            areas[int(m[2])] = tuple(int(x) for x in m.groups()[2:])
        m = re.match(r"workspace (\d+)", line)
        if m:
            cur = int(m[1])
        m = re.match(r'\s+(\d+) ".*?" ".*?"(.*?) at (-?\d+),(-?\d+) (\d+)x(\d+)', line)
        if m:
            w = int(m[1])
            wins[w] = dict(ws=cur, flags=m[2], frame=tuple(int(x) for x in m.groups()[2:6]))
    return wins, areas, out

def diag(w):
    print("   debug:", tessel("debug", str(w), check=False).strip())

def check(name, cond, detail=""):
    print(("ok   " if cond else "FAIL ") + name + ("" if cond else f"  {detail}"))
    if not cond:
        fails.append(name)

def overlap(a, b):
    w = min(a[0] + a[2], b[0] + b[2]) - max(a[0], b[0])
    h = min(a[1] + a[3], b[1] + b[3]) - max(a[1], b[1])
    return max(w, 0) * max(h, 0)

def wait_settled(timeout=4.0, quiet=0.6):
    """Wait until frames have stopped changing for `quiet` seconds."""
    last, since, t0 = None, time.time(), time.time()
    while time.time() - t0 < timeout:
        w, a, out = query()
        snap = {k: v["frame"] for k, v in w.items()}
        if snap != last:
            last, since = snap, time.time()
        elif time.time() - since >= quiet:
            return w, a, out
        time.sleep(0.1)
    return query()

def tiles_ok(wins, area, ids, name):
    fr = [wins[i]["frame"] for i in ids]
    inside = all(f[0] >= area[0] - 1 and f[1] >= area[1] - 1 and f[0] + f[2] <= area[0] + area[2] + 1 and f[1] + f[3] <= area[1] + area[3] + 1 for f in fr)
    ov = max([overlap(a, b) for i, a in enumerate(fr) for b in fr[i + 1:]] or [0])
    covered = sum(f[2] * f[3] for f in fr)
    check(f"{name}: tiles inside the area", inside, fr)
    check(f"{name}: no overlap", ov == 0, f"overlap {ov} {fr}")
    check(f"{name}: no big gaps (coverage {covered / (area[2] * area[3]):.2f})", covered >= 0.93 * area[2] * area[3], fr)

class Harness:
    def __init__(self):
        self.p = subprocess.Popen([os.path.join(ROOT, "harness/harness"), "1", "--focusable"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
    def cmd(self, line, expect="opened|closed|hid|shown|minimized|restored|framed"):
        self.p.stdin.write(line + "\n"); self.p.stdin.flush()
        while True:
            l = self.p.stdout.readline()
            if not l:
                raise RuntimeError(f"harness exited during {line!r}")
            l = l.strip()
            m = re.match(rf"({expect}) (\d+)", l)
            if m:
                return int(m[2])
            if l and not l.startswith("settled"):
                raise RuntimeError(f"harness: {line!r} -> {l!r}")
    def quit(self):
        try:
            self.p.stdin.write("quit\n"); self.p.stdin.flush()
        except Exception:
            pass
        self.p.wait(timeout=5)

def build_harness():
    src, exe = os.path.join(ROOT, "harness/main.swift"), os.path.join(ROOT, "harness/harness")
    if not os.path.exists(exe) or os.path.getmtime(exe) < os.path.getmtime(src):
        subprocess.run(["swiftc", "-O", "-F", "/System/Library/PrivateFrameworks", "-framework", "SkyLight",
                        src, "-o", exe], check=True)

def main():
    # the real daemon would manage the harness's windows too, and the two would fight
    if subprocess.run([BIN, "query"], capture_output=True,
                      env={k: v for k, v in os.environ.items() if k != "TESSEL_SOCKET"}).returncode == 0:
        sys.exit("the real tessel daemon is running: stop it first with\n"
                 "  launchctl bootout gui/$(id -u)/io.github.bumblebottom.tessel   (start again: ./install.sh)")
    build_harness()
    h = Harness()
    time.sleep(1.0)  # accessory by then
    # own socket and HOME: runs next to the real daemon without touching its socket,
    # config (mouse / focus-follows-mouse) or saved state
    home = os.environ.get("TESSEL_TEST_HOME") or tempfile.mkdtemp(prefix="tessel-home-")
    os.makedirs(os.path.join(home, ".config/tessel"), exist_ok=True)
    rc = os.path.join(home, ".config/tessel/tesselrc")
    if not os.path.exists(rc):
        open(rc, "w").write("gap 10\npadding 10 10 10 10\n")
    os.environ["TESSEL_SOCKET"] = os.path.join(home, "tessel.sock")
    env = dict(os.environ, TESSEL_DEBUG="1", TESSEL_SANDBOX_PID=str(h.p.pid), HOME=home)
    d = subprocess.Popen([BIN, "daemon"], stderr=open(LOG, "w"), stdout=subprocess.DEVNULL, env=env)
    try:
        for _ in range(50):
            if subprocess.run([BIN, "query"], capture_output=True).returncode == 0:
                break
            time.sleep(0.1)
        run(h)
    finally:
        d.terminate()
        d.wait(timeout=10)
        h.quit()
    print("ALL PASS" if not fails else f"{len(fails)} FAILED: {fails}")
    sys.exit(1 if fails else 0)

def run(h):
    t0 = time.time()
    a = h.cmd("openhere")
    # latency: new window tiled
    while time.time() - t0 < 3:
        w, areas, _ = query()
        if a in w and areas and w[a]["frame"] == areas[w[a]["ws"]]:
            break
        time.sleep(0.01)
    if a not in w:
        diag(a)
    check(f"first window fills the area ({(time.time() - t0) * 1000:.0f} ms)", a in w and w[a]["frame"] == areas[w[a]["ws"]], (w.get(a), areas))
    ws = w[a]["ws"]
    area = areas[ws]
    b = h.cmd("openhere")
    c = h.cmd("openhere")
    w, areas, out = wait_settled()
    tiles_ok(w, area, [a, b, c], "three windows")

    # minimum size: a window that can't be narrower than 900
    m = h.cmd("openhere 900 300")
    w, _, out = wait_settled(4)
    check("min-size window got at least its minimum", w[m]["frame"][2] >= 900, w[m])
    tiles_ok(w, area, [a, b, c, m], "four windows incl. min size")
    check("learned the minimum", "min 900" in out, out)

    # close two: the rest fill the space
    h.cmd(f"close {m}"); h.cmd(f"close {c}")
    w, _, _ = wait_settled()
    tiles_ok(w, area, [a, b], "after closing two")

    # the app moves its window away: put back
    before = w[b]["frame"]
    h.cmd(f"frame {b} 50 80 300 200")
    time.sleep(0.6)
    w, _, _ = wait_settled()
    check("window moved by its app is put back", w[b]["frame"] == before, (w[b]["frame"], before))

    # size increments (like a terminal): accepted, not fought
    i = h.cmd("openhere 0 0 inc")
    w, _, _ = wait_settled(4)
    fr = w[i]["frame"]
    time.sleep(1.0)
    w2, _, _ = wait_settled()
    check("size-increment window settles (no fight)", w2[i]["frame"] == fr, (fr, w2[i]["frame"]))
    ov = max(overlap(w2[x]["frame"], w2[y]["frame"]) for x, y in [(a, b), (a, i), (b, i)])
    check("size-increment window doesn't overlap", ov == 0, ov)
    h.cmd(f"close {i}")
    wait_settled()

    # workspaces: switch away hides, back restores exactly
    w, _, _ = wait_settled()
    fa, fb = w[a]["frame"], w[b]["frame"]
    t1 = time.time()
    tessel("workspace", "7")
    w, _, _ = wait_settled()
    dt = time.time() - t1
    screen_w = area[0] + area[2]
    hid = all("hidden" in w[x]["flags"] and w[x]["frame"][0] >= screen_w - 2 for x in (a, b))
    check(f"workspace 7: windows parked off screen ({dt * 1000:.0f} ms incl. settle)", hid, {x: w[x] for x in (a, b)})
    n = h.cmd("openhere")
    w, _, _ = wait_settled()
    check("new window opens on the active workspace, fills it", w[n]["ws"] == 7 and w[n]["frame"] == area, w[n])
    tessel("workspace", "back")
    w, _, _ = wait_settled()
    check("back: frames restored exactly", w[a]["frame"] == fa and w[b]["frame"] == fb, (w[a]["frame"], fa, w[b]["frame"], fb))
    check("back: workspace 7 window parked", "hidden" in w[n]["flags"], w[n])

    # send silently, then follow
    tessel("send", "7", "--window", str(b))
    w, _, _ = wait_settled()
    check("send: window moved to 7 and parked", w[b]["ws"] == 7 and "hidden" in w[b]["flags"], w[b])
    check("send: remaining window fills the area", w[a]["frame"] == area, w[a])
    tessel("workspace", "7")
    w, _, _ = wait_settled()
    tiles_ok(w, area, [n, b], "workspace 7 with two")
    tessel("workspace", str(ws))
    wait_settled()

    # float, zoom, resize, split
    tessel("float", "--window", str(a))
    w, _, _ = wait_settled()
    f = w[a]["frame"]
    check("float: centred at half size", abs(f[2] - area[2] / 2) <= 2 and abs(f[0] - (area[0] + area[2] / 4)) <= 2, f)
    tessel("float", "--window", str(a))
    tessel("send", str(ws), "--window", str(b))
    w, _, _ = wait_settled()
    tiles_ok(w, area, [a, b], "after unfloat")
    w0 = w[b]["frame"][2]
    tessel("resize", "west", "100", "--window", str(b))
    w, _, _ = wait_settled()
    check("resize west 100", abs(w[b]["frame"][2] - (w0 + 100)) <= 1, (w0, w[b]["frame"]))
    tessel("zoom", "--window", str(b))
    w, _, _ = wait_settled()
    check("zoom: fills the area", w[b]["frame"] == area, w[b])
    tessel("zoom", "--window", str(b))
    tessel("balance")
    w, _, _ = wait_settled()
    tiles_ok(w, area, [a, b], "after zoom off + balance")
    check("balance: equal halves", abs(w[a]["frame"][2] - w[b]["frame"][2]) <= 1, (w[a], w[b]))

    # stack and float layouts
    tessel("layout", "toggle-stack")
    w, _, _ = wait_settled()
    check("stack: both fill the area", w[a]["frame"] == area and w[b]["frame"] == area, (w[a], w[b]))
    tessel("layout", "dwindle")
    w, _, _ = wait_settled()
    tiles_ok(w, area, [a, b], "back to dwindle")

    # a burst: 6 windows at once, then all closed but one
    burst = [h.cmd("openhere") for _ in range(6)]
    w, _, _ = wait_settled(5)
    tiles_ok(w, area, [a, b] + burst, "burst of 6")
    for x in burst:
        h.cmd(f"close {x}")
    w, _, _ = wait_settled()
    tiles_ok(w, area, [a, b], "after closing the burst")

    # minimize / hide (close to tray) and back
    h.cmd(f"hide {b}")
    w, _, _ = wait_settled()
    check("hidden-to-tray window leaves no gap", w[a]["frame"] == area, w[a])
    h.cmd("show")
    w, _, _ = wait_settled()
    tiles_ok(w, area, [a, b], "window back from the tray")
    h.cmd(f"mini {b}")
    time.sleep(1.0)
    w, _, _ = wait_settled()
    check("minimized window leaves no gap", w[a]["frame"] == area, w.get(a))
    time.sleep(1.5)  # past the gone-mark expiry: still no tile for it
    w, _, _ = wait_settled()
    check("minimized window stays out", b not in w and w[a]["frame"] == area, (w.get(a), w.get(b)))
    h.cmd("unmini")
    w, _, _ = wait_settled()
    tiles_ok(w, area, [a, b], "window back from the Dock")
    tessel("workspace", "7")
    w, _, _ = wait_settled()
    h.cmd(f"close {n}")
    tessel("workspace", str(ws))
    w, _, _ = wait_settled()
    tiles_ok(w, area, [a, b], "final")

if __name__ == "__main__":
    main()
