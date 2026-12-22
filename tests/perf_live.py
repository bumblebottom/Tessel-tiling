#!/usr/bin/env python3
"""Compare how fast two tessel builds move real windows, without anyone at the keyboard.

Both builds must have `tessel perf`. On a spare workspace (default 8) it opens two kitty
windows and a TextEdit document, then for each round runs both builds in turn (A B, then
B A, ...) through the same actions: workspace switches, focus, swaps, resizes, layout
toggles. Each action is timed by the daemon itself (`tessel perf`: from the command until
every app has applied its move). At the end it prints median and 90th-percentile times per
action for each build, closes its windows, and runs `tessel setup` from Homebrew so the
installed tessel is running again.

It switches workspaces and moves focus: run it while nobody is using the Mac.

  tests/perf_live.py A_BINARY B_BINARY [rounds] [workspace]
"""
import os, re, statistics, subprocess, sys, tempfile, time

if len(sys.argv) < 3:
    sys.exit(__doc__)
BUILDS = {"A": os.path.abspath(sys.argv[1]), "B": os.path.abspath(sys.argv[2])}
ROUNDS = int(sys.argv[3]) if len(sys.argv) > 3 else 4
WS = int(sys.argv[4]) if len(sys.argv) > 4 else 8
LINK = os.path.expanduser("~/.local/bin/tessel")
BREW = "/opt/homebrew/opt/tessel/bin/tessel"
LABEL = "io.github.bumblebottom.tessel"
KITTY = "/Applications/kitty.app/Contents/MacOS/kitty"
LINE = re.compile(
    r"\s*(\d+) ms  (.+?): key->tessel [\d.]+, look ([\d.]+), decide [\d.]+, (\d+) window moves"
    r"(?:, slowest (.+?) (\d+) ms \((\d+) in AX\))?"
)


def tessel(*a):
    return subprocess.run([LINK, *a], capture_output=True, text=True, timeout=10).stdout


def windows():
    import json
    out = tessel("query", "--json")
    try:
        d = json.loads(out)
    except ValueError:
        return {}, None
    wins = {x["id"]: (w["workspace"], x["app"]) for w in d["workspaces"] for x in w["windows"]}
    return wins, d["active_workspace"]


def perf_lines():
    return [l for l in tessel("perf").splitlines()[1:] if l.strip()]


def use(binary):
    """Run this build as the live daemon (the launcher starts whatever the link points at)."""
    tmp = LINK + ".perf-tmp"
    if os.path.lexists(tmp):
        os.remove(tmp)
    os.symlink(binary, tmp)
    os.replace(tmp, LINK)
    subprocess.run(["launchctl", "kickstart", "-k", f"gui/{os.getuid()}/{LABEL}"], check=True)
    for _ in range(100):
        time.sleep(0.1)
        if tessel("perf").startswith("recent actions"):
            break
    else:
        raise SystemExit(f"{binary} didn't start")
    time.sleep(1.5)  # let it find every window and settle


def act(cmd):
    """Run one command and wait until the daemon has recorded its timing."""
    old = perf_lines()
    tessel(*cmd.split())
    for _ in range(60):
        time.sleep(0.05)
        if perf_lines() != old:
            break
    time.sleep(0.25)  # the apps go quiet before the next action


def run_actions(home):
    tessel("workspace", str(WS))
    time.sleep(0.5)
    tessel("layout", "dwindle")
    tessel("balance")
    time.sleep(0.5)
    before = len(perf_lines())
    for _ in range(4):
        act(f"workspace {home}")
        act(f"workspace {WS}")
    for d in ["west", "east"] * 2:
        act(f"focus {d}")
    for d in ["west", "east"] * 2:
        act(f"swap {d}")
    for px in [60, -60] * 2:
        act(f"resize east {px}")
    for _ in range(2):
        act("layout toggle-stack")
    return perf_lines()[before:]


def parse(lines):
    out = []
    for l in lines:
        m = LINE.match(l)
        if m:
            what = m.group(2).split()[0]
            out.append(dict(what=what, total=int(m.group(1)), look=float(m.group(3)),
                            moves=int(m.group(4)), app=m.group(5),
                            app_ms=int(m.group(6) or 0), ax_ms=int(m.group(7) or 0)))
    return out


def summary(rows, key):
    v = sorted(r[key] for r in rows)
    if not v:
        return "-"
    p90 = v[min(len(v) - 1, int(round(0.9 * (len(v) - 1))))]
    return f"{statistics.median(v):5.0f} / {p90:4.0f}"


def main():
    for b in BUILDS.values():
        if not os.access(b, os.X_OK):
            sys.exit(f"not a program: {b}")
    original = os.path.realpath(LINK)
    results = {"A": [], "B": []}
    opened = []
    _, home = windows()
    if home is None:
        sys.exit("tessel isn't running")
    if home == WS:
        sys.exit(f"you are on workspace {WS}: start from another one")
    try:
        use(BUILDS["A"])
        before, _ = windows()
        if any(ws == WS for ws, _ in before.values()):
            sys.exit(f"workspace {WS} isn't empty: pick another (last argument)")
        tessel("workspace", str(WS))
        time.sleep(0.5)
        doc = os.path.join(tempfile.mkdtemp(prefix="tessel-perf-"), "perf test.txt")
        open(doc, "w").close()
        subprocess.run([KITTY, "--single-instance", "-d", "/tmp"], start_new_session=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(1.0)
        subprocess.run(["open", "-a", "TextEdit", doc])
        time.sleep(1.5)
        subprocess.run([KITTY, "--single-instance", "-d", "/tmp"], start_new_session=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(1.5)
        now, _ = windows()
        opened = [w for w in now if w not in before]
        mine = [w for w in opened if now[w][0] == WS]
        print(f"test windows on workspace {WS}: {', '.join(now[w][1] for w in mine)}")
        if len(mine) < 3:
            raise SystemExit("couldn't open 3 test windows")
        for r in range(ROUNDS):
            order = ["A", "B"] if r % 2 == 0 else ["B", "A"]
            for name in order:
                if r > 0 or name != "A":
                    use(BUILDS[name])
                rows = parse(run_actions(home))
                results[name] += rows
                print(f"round {r + 1}, build {name}: {len(rows)} actions,"
                      f" median {statistics.median([x['total'] for x in rows]) if rows else 0:.0f} ms")
    finally:
        tessel("workspace", str(WS))
        time.sleep(0.3)
        for w in opened:
            tessel("close", "--window", str(w))
            time.sleep(0.3)
        tessel("workspace", str(home))
        # back to the installed tessel
        if os.path.exists(BREW):
            subprocess.run([BREW, "setup"], stdout=subprocess.DEVNULL)
        elif original != os.path.realpath(LINK):
            use(original)
    print()
    print(f"A = {BUILDS['A']}\nB = {BUILDS['B']}")
    print("milliseconds, median / 90th percentile; 'app' = the slowest app's time on its moves")
    print(f"{'action':<11} {'n':>3}   {'A total':>11}  {'B total':>11}   {'A app':>11}  {'B app':>11}"
          f"   {'A look':>11}  {'B look':>11}")
    kinds = sorted({r["what"] for r in results["A"] + results["B"]})
    for k in kinds + ["all"]:
        a = [r for r in results["A"] if k in ("all", r["what"])]
        b = [r for r in results["B"] if k in ("all", r["what"])]
        am = [r for r in a if r["moves"]]
        bm = [r for r in b if r["moves"]]
        print(f"{k:<11} {len(a):>3}   {summary(a, 'total'):>11}  {summary(b, 'total'):>11}"
              f"   {summary(am, 'app_ms'):>11}  {summary(bm, 'app_ms'):>11}"
              f"   {summary(a, 'look'):>11}  {summary(b, 'look'):>11}")


if __name__ == "__main__":
    main()
