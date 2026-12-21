#!/usr/bin/env python3
"""Real apps against the running tessel daemon, on a spare workspace (default 8).

Opens windows of real apps (kitty, TextEdit, Calculator), checks after each
step that tiles stay inside the area with no overlap and no gaps, cycles workspaces,
and cleans up: every window it opened is closed and you end on the workspace you
started from. It switches workspaces and moves focus: run it when the Mac is idle.

  tests/live_apps.py [workspace] [rounds]
"""
import os, subprocess, sys, time

TESSEL = os.path.expanduser("~/.local/bin/tessel")
WS = int(sys.argv[1]) if len(sys.argv) > 1 else 8
ROUNDS = int(sys.argv[2]) if len(sys.argv) > 2 else 3
fails = []


def tessel(*a):
    return subprocess.run([TESSEL, *a], capture_output=True, text=True, timeout=10).stdout


def query():
    wins, areas, active = {}, {}, None
    for line in tessel("query").splitlines():
        p = line.split()
        if line.startswith("active workspace"):
            active = int(p[2])
        elif line.startswith("display "):
            x, y = map(int, p[5].split(","))
            w, h = map(int, p[6].split("x"))
            areas[int(p[3])] = (x, y, w, h)
        elif line.startswith("  ") and " at " in line:
            wid = int(p[0])
            at = line.rsplit(" at ", 1)[1].split()
            x, y = map(int, at[0].split(","))
            w, h = map(int, at[1].split("x"))
            wins[wid] = dict(frame=(x, y, w, h), floating="floating" in line,
                             hidden="hidden" in line, app=line.split('"')[1], line=line)
    return wins, areas, active


def settle(timeout=5.0, quiet=0.7):
    last, since, t0 = None, time.time(), time.time()
    while time.time() - t0 < timeout:
        w, a, act = query()
        snap = {k: v["frame"] for k, v in w.items()}
        if snap != last:
            last, since = snap, time.time()
        elif time.time() - since >= quiet:
            return w, a, act
        time.sleep(0.1)
    return query()


def check(name, ok, detail=""):
    print(("ok   " if ok else "FAIL ") + name + ("" if ok else f"  {detail}"))
    if not ok:
        fails.append(name)


def tiles_of(ws):
    out = tessel("query")
    ids, cur = [], None
    for line in out.splitlines():
        if line.startswith("workspace "):
            cur = int(line.split()[1])
        elif line.startswith("  ") and cur == ws and "floating" not in line and "hidden" not in line:
            ids.append(int(line.split()[0]))
    return ids


def layout_ok(name):
    w, areas, act = settle()
    if act != WS:
        print(f"     (active workspace is {act}, not {WS})")
    area = areas.get(1) or next(iter(areas.values()))
    ids = [i for i in tiles_of(WS) if i in w]
    fr = [w[i]["frame"] for i in ids]
    inside = all(x >= area[0] - 1 and y >= area[1] - 1 and x + ww <= area[0] + area[2] + 1
                 and y + hh <= area[1] + area[3] + 1 for x, y, ww, hh in fr)
    over = 0
    for i in range(len(fr)):
        for j in range(i + 1, len(fr)):
            a, b = fr[i], fr[j]
            ox = min(a[0] + a[2], b[0] + b[2]) - max(a[0], b[0])
            oy = min(a[1] + a[3], b[1] + b[3]) - max(a[1], b[1])
            if ox > 1 and oy > 1:
                over += ox * oy
    cov = sum(ww * hh for _, _, ww, hh in fr) / (area[2] * area[3]) if fr else 1
    # gaps between n tiles cost about 10 px per split
    check(f"{name}: {len(fr)} tiles inside", inside, fr)
    check(f"{name}: no overlap", over == 0, fr)
    check(f"{name}: no gaps (coverage {cov:.2f})", not fr or cov > 0.9, fr)
    return w


def new_windows(before):
    w, _, _ = query()
    return [k for k in w if k not in before]


def main():
    start_ws = query()[2]
    before = set(query()[0])
    tessel("workspace", str(WS))
    time.sleep(0.4)
    started = [a for a in ("Calculator",) if subprocess.run(["pgrep", "-xq", a]).returncode != 0]
    docs = []
    try:
        for rnd in range(ROUNDS):
            print(f"-- round {rnd + 1}")
            subprocess.run(["/Applications/kitty.app/Contents/MacOS/kitty", "--single-instance", "-d", "/tmp"],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            time.sleep(1.0)
            layout_ok("kitty")
            # plain `open` (Apple events to other apps would need an Automation grant)
            for i in range(2):
                doc = f"/tmp/tessel-test-{os.getpid()}-{rnd}-{i}.txt"
                open(doc, "w").write("tessel test\n")
                docs.append(doc)
                subprocess.run(["open", "-a", "TextEdit", doc])
                time.sleep(1.2)
                layout_ok(f"+ TextEdit {i + 1}")
            subprocess.run(["/Applications/kitty.app/Contents/MacOS/kitty", "--single-instance", "-d", "/tmp"],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            time.sleep(1.0)
            layout_ok("+ kitty 2")
            subprocess.run(["open", "-a", "Calculator"])
            time.sleep(1.2)
            w, _, _ = settle()
            calc = [k for k, v in w.items() if v["app"] == "Calculator" and k not in before]
            check("Calculator floats", bool(calc) and all(w[k]["floating"] for k in calc), [w[k]["line"] for k in calc])
            layout_ok("+ Calculator")
            mine = new_windows(before)
            # commands
            # Calculator can't be resized: tiling it is refused
            if calc:
                r = subprocess.run([TESSEL, "float", "--window", str(calc[0])], capture_output=True, text=True)
                check("tiling fixed-size Calculator is refused", r.returncode != 0, r.stdout + r.stderr)
            # window commands act on a tile
            tessel("show", str(tiles_of(WS)[0]))
            time.sleep(0.3)
            zoomed = False
            for cmd in (["rotate"], ["balance"], ["split"], ["resize", "east", "120"], ["swap", "west"],
                        ["focus", "east"], ["layout", "toggle-stack"], ["layout", "dwindle"], ["zoom"], ["zoom"],
                        ["float"], ["float"], ["mirror"]):
                r = subprocess.run([TESSEL, *cmd], capture_output=True, text=True)
                print(f"     {' '.join(cmd)} -> {r.returncode} {r.stderr.strip()} | {tessel('query').splitlines()[0]}")
                name = " ".join(cmd)
                if cmd == ["zoom"]:
                    zoomed = not zoomed
                if cmd == ["layout", "toggle-stack"] or (cmd == ["zoom"] and zoomed):
                    # every window (stack) / the focused one (zoom) covers the whole area
                    w, areas, _ = settle()
                    area = areas.get(1) or next(iter(areas.values()))
                    full = [i for i in tiles_of(WS) if i in w and w[i]["frame"] == area]
                    want = len(tiles_of(WS)) if cmd != ["zoom"] else 1
                    check(f"{name}: {want} window(s) fill the area", len(full) >= want, [w[i]["line"] for i in tiles_of(WS) if i in w])
                else:
                    layout_ok(name)
            # workspace round trips: everything comes back where it was
            w1, _, _ = settle()
            for _ in range(3):
                tessel("workspace", str(start_ws))
                time.sleep(0.3)
                tessel("workspace", str(WS))
                time.sleep(0.3)
            w2, _, _ = settle()
            moved = [k for k in mine if k in w1 and k in w2 and w1[k]["frame"] != w2[k]["frame"]]
            check("workspace round trips restore frames", not moved, [(w1[k]["line"], w2[k]["line"]) for k in moved])
            # send one away and back
            tiles = tiles_of(WS)
            if tiles:
                tessel("send", "9", "--window", str(tiles[0]))
                layout_ok("after send to 9")
                tessel("workspace", "9")
                time.sleep(0.4)
                tessel("send", str(WS), "--window", str(tiles[0]), "--follow")
                layout_ok("after send back --follow")
            # close everything we opened, one by one
            for k in new_windows(before):
                tessel("close", "--window", str(k))
                time.sleep(0.5)
                # TextEdit asks to save an edited document; ours are empty, so no sheet
                layout_ok(f"after closing {k}")
            left = new_windows(before)
            check("all test windows closed", not left, left)
    finally:
        for k in new_windows(before):
            tessel("close", "--window", str(k))
        time.sleep(0.5)
        for a in started:
            subprocess.run(["pkill", "-x", a])
        for d in docs:
            try:
                os.remove(d)
            except OSError:
                pass
        tessel("workspace", str(start_ws))
    print("ALL PASS" if not fails else f"{len(fails)} FAILED: {fails}")
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
