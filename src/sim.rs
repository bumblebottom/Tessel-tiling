//! Simulated window server for testing the model: apps with minimum sizes, size
//! increments, slow frame changes, windows that move themselves, focus that macOS hands
//! to another window when one closes. Scenario tests and a randomized fuzz test check the
//! promises: tiles never overlap, never leave gaps, hidden workspaces stay off screen.
#![cfg(test)]
use crate::config::Config;
use crate::geom::{rect, Dir, Point, Rect};
use crate::layout::Wid;
use crate::model::*;

#[derive(Clone, Debug)]
pub struct SimWin {
    pub wid: Wid,
    pub pid: i32,
    pub app: String,
    pub title: String,
    pub frame: Rect,
    pub kind: Kind,
    pub min: (f64, f64),
    pub inc: Option<(f64, f64)>,
    /// Seconds a frame change takes to land.
    pub delay: f64,
    pub pending: Vec<(f64, Rect, bool)>,
    /// Moves itself back to this frame whenever moved (a hostile app).
    pub sticky: Option<Rect>,
    /// Ignore this many frame requests (a busy app dropping them).
    pub drop: u32,
}

pub struct Sim {
    pub now: f64,
    pub model: Model,
    pub wins: Vec<SimWin>, // front to back
    pub monitors: Vec<Monitor>,
    pub focused: Option<Wid>,
    pub mouse_down: bool,
    pub mouse: Point,
    next_wid: Wid,
    pub frames_sent: usize,
    pub hooks: usize,
    pub nothing_focused: usize,
    /// Windows in their close animation: still listed until then (focus already moved).
    pub dying: Vec<(Wid, f64)>,
}

pub fn mbp() -> Monitor {
    Monitor {
        id: 1,
        frame: rect(0.0, 0.0, 1440.0, 932.0),
        visible: rect(0.0, 33.0, 1440.0, 899.0),
    }
}

impl Sim {
    pub fn new(cfg: Config) -> Sim {
        Sim::with_monitors(cfg, vec![mbp()])
    }

    pub fn with_monitors(cfg: Config, monitors: Vec<Monitor>) -> Sim {
        Sim {
            now: 1000.0,
            model: Model::new(cfg),
            wins: vec![],
            monitors,
            focused: None,
            mouse_down: false,
            mouse: Point { x: 700.0, y: 400.0 },
            next_wid: 100,
            frames_sent: 0,
            hooks: 0,
            nothing_focused: 0,
            dying: vec![],
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            now: self.now,
            monitors: self.monitors.clone(),
            windows: self
                .wins
                .iter()
                .map(|w| WinInfo {
                    wid: w.wid,
                    pid: w.pid,
                    app: w.app.clone(),
                    title: w.title.clone(),
                    bounds: w.frame,
                    kind: w.kind,
                })
                .collect(),
            pending: vec![],
            focused: self.focused,
            mouse_down: self.mouse_down,
            mouse: self.mouse,
            native_space_changed: false,
            in_flight: self
                .wins
                .iter()
                .filter(|w| !w.pending.is_empty())
                .map(|w| w.wid)
                .collect(),
        }
    }

    fn win_mut(&mut self, w: Wid) -> Option<&mut SimWin> {
        self.wins.iter_mut().find(|x| x.wid == w)
    }

    fn raise(&mut self, w: Wid) {
        if let Some(i) = self.wins.iter().position(|x| x.wid == w) {
            let x = self.wins.remove(i);
            self.wins.insert(0, x);
        }
    }

    pub fn apply(&mut self, fx: Vec<Effect>) {
        for e in fx {
            match e {
                Effect::Frame {
                    wid, rect, resize, ..
                } => {
                    self.frames_sent += 1;
                    if std::env::var("SIMDBG")
                        .ok()
                        .and_then(|v| v.parse::<Wid>().ok())
                        == Some(wid)
                    {
                        eprintln!(
                            "t={:.2} frame {wid} {rect:?} resize={resize} ws={:?}",
                            self.now,
                            self.model.wins.get(&wid).map(|w| (w.ws, w.goal))
                        );
                    }
                    let now = self.now;
                    if let Some(x) = self.win_mut(wid) {
                        if x.drop > 0 {
                            x.drop -= 1;
                            continue;
                        }
                        let at = now + x.delay;
                        x.pending.push((at, rect, resize));
                    }
                }
                Effect::Focus { wid, .. } => {
                    self.focused = Some(wid);
                    self.raise(wid);
                }
                Effect::FocusNoRaise { wid, .. } => self.focused = Some(wid),
                Effect::Raise { wid, .. } => self.raise(wid),
                Effect::Lift { wid, back, .. } => {
                    self.raise(wid);
                    self.focused = Some(back.map_or(wid, |b| b.0));
                }
                Effect::Close { wid, .. } => self.close(wid),
                Effect::FocusNothing => {
                    self.nothing_focused += 1;
                    self.focused = None;
                }
                Effect::Hook(_) => self.hooks += 1,
            }
        }
    }

    /// Advance time, landing frame changes the way apps do (min size, increments).
    pub fn advance(&mut self, dt: f64) {
        self.now += dt;
        let now = self.now;
        for x in &mut self.wins {
            let (due, later): (Vec<_>, Vec<_>) = x.pending.drain(..).partition(|p| p.0 <= now);
            x.pending = later;
            for (_, r, resize) in due {
                let mut f = x.frame;
                f.x = r.x;
                f.y = r.y;
                if resize {
                    let mut w = r.w.max(x.min.0);
                    let mut h = r.h.max(x.min.1);
                    if let Some((iw, ih)) = x.inc {
                        // snap down to the increment (but not below the minimum)
                        w = (x.min.0 + ((w - x.min.0) / iw).floor() * iw).max(x.min.0);
                        h = (x.min.1 + ((h - x.min.1) / ih).floor() * ih).max(x.min.1);
                    }
                    f.w = w;
                    f.h = h;
                }
                x.frame = f;
            }
            if let Some(s) = x.sticky {
                x.frame = s;
            }
        }
    }

    /// One model pass after `dt` seconds.
    pub fn tick(&mut self, dt: f64) {
        self.advance(dt);
        let now = self.now;
        let done: Vec<Wid> = self
            .dying
            .iter()
            .filter(|d| d.1 <= now)
            .map(|d| d.0)
            .collect();
        self.dying.retain(|d| d.1 > now);
        for w in done {
            self.wins.retain(|x| x.wid != w);
        }
        let s = self.snapshot();
        let fx = self.model.reconcile(&s);
        self.apply(fx);
        self.debug_state();
    }

    fn debug_state(&mut self) {
        let Some(w) = std::env::var("SIMDBG")
            .ok()
            .and_then(|v| v.parse::<Wid>().ok())
        else {
            return;
        };
        let st = self.model.wins.get(&w).map(|x| {
            format!(
                "ws {} shown {} hidden {} floating {} goal {:?} at {:?}",
                x.ws,
                self.model.shown.values().any(|&s| s == x.ws),
                x.hidden,
                x.floating,
                x.goal.map(|g| (g.kind, g.rect.x, g.rect.y)),
                (x.bounds.x, x.bounds.y)
            )
        });
        thread_local!(static LAST: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) });
        LAST.with(|l| {
            if l.borrow().as_ref() != st.as_ref() {
                eprintln!("t={:.2} state {w}: {st:?}", self.now);
                *l.borrow_mut() = st;
            }
        });
    }

    /// Run passes every 20 ms for `secs`.
    pub fn run(&mut self, secs: f64) {
        let n = (secs / 0.02).ceil() as usize;
        for _ in 0..n {
            self.tick(0.02);
        }
    }

    pub fn cmd(&mut self, line: &str) -> Result<String, String> {
        let s = self.snapshot();
        let args: Vec<&str> = line.split_whitespace().collect();
        let (res, fx) = self.model.command(&s, &args, None);
        if std::env::var("SIMDBG").is_ok() {
            eprintln!("t={:.2} cmd {line} -> {res:?}", self.now);
        }
        self.apply(fx);
        self.debug_state();
        res
    }

    pub fn open(&mut self, app: &str) -> Wid {
        self.open_with(app, |_| {})
    }

    /// A new window: appears where the app wants it, focused and in front.
    pub fn open_with(&mut self, app: &str, f: impl FnOnce(&mut SimWin)) -> Wid {
        let wid = self.next_wid;
        self.next_wid += 1;
        let pid = app.bytes().map(|b| b as i32).sum::<i32>();
        let mut w = SimWin {
            wid,
            pid,
            app: app.into(),
            title: format!("{app} {wid}"),
            frame: rect(200.0, 200.0, 600.0, 400.0),
            kind: Kind::Tile,
            min: (0.0, 0.0),
            inc: None,
            delay: 0.01,
            pending: vec![],
            sticky: None,
            drop: 0,
        };
        f(&mut w);
        self.wins.insert(0, w);
        self.focused = Some(wid);
        wid
    }

    /// The window goes away; macOS focuses the app's next window (any workspace), else
    /// the next window on screen.
    pub fn close(&mut self, w: Wid) {
        let Some(i) = self.wins.iter().position(|x| x.wid == w) else {
            return;
        };
        let x = self.wins.remove(i);
        if self.focused == Some(w) {
            self.focused = self
                .wins
                .iter()
                .find(|y| y.pid == x.pid)
                .or(self.wins.first())
                .map(|y| y.wid);
        }
    }

    /// Like macOS: focus moves to another window at once, but the closed window stays
    /// listed by the window server for `linger` seconds (its close animation).
    pub fn close_animated(&mut self, w: Wid, linger: f64) {
        let Some(x) = self.wins.iter().find(|x| x.wid == w) else {
            return;
        };
        let pid = x.pid;
        if self.focused == Some(w) {
            self.focused = self
                .wins
                .iter()
                .find(|y| y.pid == pid && y.wid != w)
                .or(self.wins.iter().find(|y| y.wid != w))
                .map(|y| y.wid);
        }
        self.dying.push((w, self.now + linger));
    }

    pub fn frame(&self, w: Wid) -> Rect {
        self.wins.iter().find(|x| x.wid == w).unwrap().frame
    }

    pub fn area(&self) -> Rect {
        self.model.area(self.monitors[0].id)
    }

    // ------------------------------------------------------------ invariants

    /// Check the promises. `feasible`: the minimum sizes fit (else overlap is allowed).
    pub fn check(&self, feasible: bool) {
        let m = &self.model;
        // every window is in exactly one workspace structure
        for (&w, x) in &m.wins {
            let st = &m.wss[&x.ws];
            let n = u8::from(st.tree.contains(w)) + u8::from(st.floats.contains(&w));
            assert_eq!(
                n,
                1,
                "window {w} in {n} structures of workspace {}\n{}",
                x.ws,
                m.dump()
            );
            for (&o, ost) in &m.wss {
                if o != x.ws {
                    assert!(
                        !ost.tree.contains(w) && !ost.floats.contains(&w),
                        "window {w} also in workspace {o}"
                    );
                }
            }
        }
        for (&mon, &ws) in &m.shown {
            let area = m.area(mon);
            let st = &m.wss[&ws];
            if st.layout != crate::config::LayoutKind::Dwindle || st.zoomed.is_some() {
                continue;
            }
            let tiles: Vec<(Wid, Rect)> = st
                .tree
                .leaves()
                .into_iter()
                .map(|w| (w, self.frame(w)))
                .collect();
            for (w, r) in &tiles {
                let x = self.wins.iter().find(|s| s.wid == *w).unwrap();
                let mons = &self.monitors;
                assert!(
                    mons.iter()
                        .any(|mm| mm.frame.overlap_area(r) > 0.9 * r.w * r.h),
                    "tile {w} not on screen: {r:?} min {:?}\n{}",
                    x.min,
                    m.dump()
                );
                if x.inc.is_none() {
                    assert!(
                        r.x >= area.x - 0.5
                            && r.y >= area.y - 0.5
                            && r.max_x() <= area.max_x() + 0.5
                            && r.max_y() <= area.max_y() + 0.5
                            || !feasible,
                        "tile {w} {r:?} outside area {area:?}\n{}",
                        m.dump()
                    );
                }
            }
            if feasible {
                for (i, (a, ra)) in tiles.iter().enumerate() {
                    for (b, rb) in &tiles[i + 1..] {
                        assert!(
                            ra.overlap_area(rb) < 1.0,
                            "tiles {a} {ra:?} and {b} {rb:?} overlap\n{}\nsim: {:?}",
                            m.dump(),
                            self.wins
                                .iter()
                                .map(|w| (w.wid, w.min, w.inc, w.frame))
                                .collect::<Vec<_>>()
                        );
                    }
                }
                // no gaps: every point of the area is in a tile or within a gap of one
                // (windows with size increments may fall short of their tile)
                if tiles.iter().all(|(w, _)| {
                    self.wins
                        .iter()
                        .find(|s| s.wid == *w)
                        .unwrap()
                        .inc
                        .is_none()
                }) && !tiles.is_empty()
                {
                    let g = m.cfg.gap + 1.0;
                    let mut y = area.y + 2.0;
                    while y < area.max_y() - 2.0 {
                        let mut x = area.x + 2.0;
                        while x < area.max_x() - 2.0 {
                            let near = tiles.iter().any(|(_, r)| {
                                rect(r.x - g, r.y - g, r.w + 2.0 * g, r.h + 2.0 * g)
                                    .contains(Point { x, y })
                            });
                            assert!(near, "gap at {x},{y}\n{}", m.dump());
                            x += 37.0;
                        }
                        y += 37.0;
                    }
                }
            }
        }
        // windows of hidden workspaces are off screen; free windows of shown ones are on it
        for (&w, x) in &m.wins {
            let f = self.frame(w);
            let vis: f64 = self
                .monitors
                .iter()
                .map(|mm| f.overlap_area(&mm.frame))
                .sum();
            if m.shown.values().any(|&s| s == x.ws) {
                assert!(
                    vis > 0.5 * f.w * f.h,
                    "window {w} of a shown workspace is off screen: {f:?}\n{}",
                    m.dump()
                );
            } else {
                assert!(
                    vis <= 40.0 * 40.0,
                    "window {w} of hidden workspace {} is visible: {f:?}\n{}",
                    x.ws,
                    m.dump()
                );
            }
        }
    }
}

fn cfg() -> Config {
    Config::default()
}

#[test]
fn tiles_three_windows_exactly() {
    let mut s = Sim::new(cfg());
    let a = s.open("kitty");
    s.run(0.3);
    assert_eq!(s.frame(a), s.area());
    let b = s.open("Safari");
    s.run(0.3);
    let c = s.open("Finder");
    s.run(0.3);
    s.check(true);
    let area = s.area();
    assert_eq!(s.frame(a).x, area.x);
    assert!(s.frame(b).y < s.frame(c).y, "dwindle: c below b");
    assert!(s.frames_sent < 12, "no churn: {} frames", s.frames_sent);
    let sent = s.frames_sent;
    s.run(2.0);
    assert_eq!(s.frames_sent, sent, "idle passes send nothing");
}

#[test]
fn close_leaves_no_gap() {
    let mut s = Sim::new(cfg());
    let ids: Vec<Wid> = (0..4)
        .map(|i| {
            let w = s.open(&format!("app{i}"));
            s.run(0.2);
            w
        })
        .collect();
    s.close(ids[1]);
    s.run(0.3);
    s.check(true);
    s.close(ids[3]);
    s.close(ids[0]);
    s.run(0.3);
    assert_eq!(s.frame(ids[2]), s.area());
}

#[test]
fn minimum_size_never_overlaps() {
    let mut s = Sim::new(cfg());
    let a = s.open("kitty");
    s.run(0.2);
    // an app that can't be narrower than 900 px
    let b = s.open_with("Electron", |w| w.min = (900.0, 300.0));
    s.run(0.6);
    s.check(true);
    assert!(s.frame(b).w >= 900.0);
    assert!(
        s.frame(a).max_x() + s.model.cfg.gap <= s.frame(b).x + 0.5,
        "{:?} {:?}",
        s.frame(a),
        s.frame(b)
    );
    let c = s.open_with("Slack", |w| w.min = (300.0, 500.0));
    s.run(0.8);
    s.check(true);
    let _ = c;
    // and it settles: nothing more to send
    let sent = s.frames_sent;
    s.run(2.0);
    assert_eq!(s.frames_sent, sent);
}

#[test]
fn size_increments_are_accepted_not_fought() {
    let mut s = Sim::new(cfg());
    let _a = s.open_with("Terminal", |w| w.inc = Some((7.0, 15.0)));
    s.run(0.2);
    let _b = s.open_with("Terminal", |w| w.inc = Some((7.0, 15.0)));
    s.run(0.5);
    let sent = s.frames_sent;
    s.run(3.0);
    assert_eq!(s.frames_sent, sent, "no fighting with snapped sizes");
    s.check(true);
}

#[test]
fn slow_app_frames_land_eventually() {
    let mut s = Sim::new(cfg());
    let a = s.open_with("Unreal", |w| w.delay = 0.4);
    let b = s.open_with("Unreal", |w| w.delay = 0.4);
    s.run(1.5);
    s.check(true);
    assert!(s.frame(a).w < s.area().w && s.frame(b).w < s.area().w);
}

#[test]
fn slow_or_dropped_frames_never_teach_a_false_minimum() {
    // a slow app: frames take 300 ms to land (longer than SETTLE)
    let mut s = Sim::new(cfg());
    let a = s.open_with("Slow", |w| w.delay = 0.3);
    s.run(1.0);
    let b = s.open_with("Slow", |w| w.delay = 0.3);
    s.run(1.0);
    let c = s.open_with("Slow", |w| w.delay = 0.3); // b shrinks at the same origin
    s.run(1.5);
    for w in [a, b, c] {
        assert_eq!(
            s.model.wins[&w].min,
            (0.0, 0.0),
            "false minimum on {w}\n{}",
            s.model.dump()
        );
    }
    s.check(true);
    // an app that drops the next frame request (busy): no minimum either, and it lands
    let mut s = Sim::new(cfg());
    let a = s.open("App");
    s.run(0.3);
    s.win_mut(a).unwrap().drop = 1;
    let _b = s.open("Other"); // a must shrink at the same origin; first request dropped
    s.run(1.0);
    assert_eq!(s.model.wins[&a].min, (0.0, 0.0), "{}", s.model.dump());
    s.check(true);
}

#[test]
fn hostile_window_is_left_alone_after_a_few_tries() {
    let mut s = Sim::new(cfg());
    let _a = s.open("kitty");
    let b = s.open_with("Weird", |w| w.sticky = Some(rect(50.0, 60.0, 300.0, 300.0)));
    s.run(0.5);
    let sent = s.frames_sent;
    s.run(5.0);
    let fights = s.frames_sent - sent;
    assert!(fights <= RETRY_BUDGET as usize * 2, "fought {fights} times");
    let _ = b;
}

#[test]
fn workspaces_hide_and_restore_exactly() {
    let mut c = cfg();
    c.on_workspace_change = Some("true".into());
    let mut s = Sim::new(c);
    let a = s.open("kitty");
    s.run(0.2);
    let b = s.open("Safari");
    s.run(0.3);
    let fa = s.frame(a);
    let fb = s.frame(b);
    s.cmd("workspace 2").unwrap();
    s.run(0.3);
    s.check(true);
    assert_eq!(s.nothing_focused, 1, "empty workspace: focus taken away");
    assert_eq!(s.model.focused(), None);
    let c = s.open("Finder");
    s.run(0.3);
    assert_eq!(s.frame(c), s.area());
    assert_eq!(s.model.wins[&c].ws, 2);
    s.cmd("workspace 1").unwrap();
    s.run(0.3);
    s.check(true);
    assert_eq!(s.frame(a), fa);
    assert_eq!(s.frame(b), fb);
    assert_eq!(s.focused, Some(b), "last focused window of workspace 1");
    assert!(s.hooks >= 2);
    s.cmd("workspace back").unwrap();
    s.run(0.3);
    assert_eq!(s.model.active_ws(), 2);
    assert_eq!(s.focused, Some(c));
}

#[test]
fn send_is_silent_and_follow_follows() {
    let mut s = Sim::new(cfg());
    let a = s.open("kitty");
    s.run(0.2);
    let b = s.open("Safari");
    s.run(0.3);
    s.cmd("send 3").unwrap();
    s.run(0.3);
    s.check(true);
    assert_eq!(s.model.active_ws(), 1);
    assert_eq!(s.model.wins[&b].ws, 3);
    assert_eq!(s.frame(a), s.area(), "a fills the gap b left");
    assert_eq!(s.focused, Some(a));
    s.cmd("send 3 --follow").unwrap();
    s.run(0.3);
    s.check(true);
    assert_eq!(s.model.active_ws(), 3);
    assert_eq!(s.focused, Some(a));
    assert_eq!(s.model.wss[&3].tree.len(), 2);
}

#[test]
fn cmd_tab_to_hidden_window_follows_it() {
    let mut s = Sim::new(cfg());
    let a = s.open("kitty");
    s.run(0.2);
    s.cmd("workspace 2").unwrap();
    s.run(0.2);
    let _b = s.open("Safari");
    s.run(1.0);
    // the user cmd+tabs to kitty, whose window is on workspace 1 (followed after
    // FOLLOW_DELAY, in case the focused window was closing)
    s.focused = Some(a);
    s.run(0.5);
    assert_eq!(s.model.active_ws(), 1);
    s.check(true);
}

#[test]
fn closing_a_window_does_not_jump_workspaces() {
    let mut s = Sim::new(cfg());
    let _a = s.open("kitty"); // workspace 1
    s.run(0.2);
    s.cmd("workspace 2").unwrap();
    s.run(0.2);
    let b = s.open("kitty"); // same app, workspace 2
    s.run(0.2);
    let c = s.open("Safari");
    s.run(0.2);
    s.cmd("focus west").unwrap();
    s.run(0.2);
    assert_eq!(s.focused, Some(b));
    // closing b: macOS focuses kitty's other window, on workspace 1
    s.close(b);
    s.run(0.5);
    assert_eq!(s.model.active_ws(), 2, "stayed on workspace 2");
    assert_eq!(s.focused, Some(c), "focus went to the next window here");
    s.check(true);
}

#[test]
fn animated_close_does_not_jump_workspaces() {
    for linger in [0.05, 0.15, 0.25] {
        // same app's other window on a hidden workspace gets focus while b animates out
        let mut s = Sim::new(cfg());
        let a = s.open("kitty"); // workspace 1
        s.run(0.2);
        s.cmd("workspace 2").unwrap();
        s.run(0.2);
        let b = s.open("kitty");
        s.run(0.2);
        let c = s.open("Safari");
        s.run(0.2);
        s.cmd("focus west").unwrap();
        s.run(1.5); // well past tessel's own focus changes
        assert_eq!(s.focused, Some(b));
        s.close_animated(b, linger);
        assert_eq!(s.focused, Some(a), "macOS focused the app's other window");
        s.run(1.0);
        assert_eq!(
            s.model.active_ws(),
            2,
            "stayed on workspace 2 (linger {linger})"
        );
        assert_eq!(
            s.focused,
            Some(c),
            "next window here focused (linger {linger})"
        );
        s.check(true);

        // the last window of a workspace closes: macOS activates another app's window,
        // which is on a hidden workspace; stay on the (now empty) workspace
        let mut s = Sim::new(cfg());
        let _a = s.open("kitty");
        s.run(0.2);
        s.cmd("workspace 3").unwrap();
        s.run(0.2);
        let t = s.open("TextEdit");
        s.run(1.5);
        s.close_animated(t, linger);
        s.run(1.0);
        assert_eq!(
            s.model.active_ws(),
            3,
            "stayed on the empty workspace (linger {linger})"
        );
        s.check(true);
    }
}

#[test]
fn close_button_on_unfocused_window_does_not_jump() {
    // workspace 2: kitty b (tiled) and a focused Calculator c. Closing b through its close
    // button activates kitty: a moment with nothing focused, then kitty's window a on
    // workspace 1, then b goes away.
    for (gap, linger) in [(0.0, 0.05), (0.05, 0.2), (0.15, 0.4)] {
        let mut s = Sim::new(cfg());
        let a = s.open("kitty");
        s.run(0.2);
        s.cmd("workspace 2").unwrap();
        s.run(0.2);
        let b = s.open("kitty");
        s.run(0.2);
        let c = s.open_with("Calculator", |w| w.kind = Kind::Fixed);
        s.run(1.5);
        assert_eq!(s.focused, Some(c));
        let snap = s.snapshot();
        let (res, fx) = s.model.command(&snap, &["close"], Some(b));
        assert!(res.is_ok());
        // the close lands as macOS does it, not instantly
        let fx: Vec<Effect> = fx
            .into_iter()
            .filter(|e| !matches!(e, Effect::Close { .. }))
            .collect();
        s.apply(fx);
        s.run(1.0); // the app takes its time
        s.focused = None;
        s.run(gap);
        s.focused = Some(a);
        s.close_animated(b, linger);
        s.run(1.5);
        assert_eq!(
            s.model.active_ws(),
            2,
            "stayed (gap {gap}, linger {linger})"
        );
        s.check(true);
    }
}

#[test]
fn cmd_tab_follows_even_with_a_focused_window_here() {
    // the delay before following must not stop a real cmd+tab
    let mut s = Sim::new(cfg());
    let a = s.open("kitty");
    s.run(0.2);
    s.cmd("workspace 2").unwrap();
    s.run(0.2);
    let _b = s.open("Safari");
    s.run(1.0);
    s.focused = Some(a);
    s.run(0.6);
    assert_eq!(s.model.active_ws(), 1, "followed to kitty's workspace");
    assert_eq!(s.focused, Some(a));
    s.check(true);
}

#[test]
fn focus_and_swap_directions() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    s.run(0.2);
    let b = s.open("b");
    s.run(0.2);
    let c = s.open("c"); // a | (b / c)
    s.run(0.3);
    s.cmd("focus west").unwrap();
    s.run(0.1);
    assert_eq!(s.focused, Some(a));
    s.cmd("focus east").unwrap();
    s.run(0.1);
    assert!(s.focused == Some(b) || s.focused == Some(c));
    s.focused = Some(c);
    s.run(0.05);
    s.cmd("focus north").unwrap();
    s.run(0.1);
    assert_eq!(s.focused, Some(b));
    assert!(s.cmd("focus north").is_err());
    let fa = s.frame(a);
    s.cmd("swap west").unwrap();
    s.run(0.3);
    assert_eq!(s.frame(b), fa);
    s.check(true);
}

#[test]
fn resize_float_zoom_split_rotate_balance() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    s.run(0.2);
    let b = s.open("b");
    s.run(0.3);
    let w0 = s.frame(b).w;
    s.cmd("resize west 100").unwrap();
    s.run(0.3);
    assert_eq!(s.frame(b).w, w0 + 100.0);
    s.check(true);
    s.cmd("balance").unwrap();
    s.run(0.3);
    assert_eq!(s.frame(b).w, w0);
    s.cmd("split").unwrap();
    s.run(0.3);
    assert!(s.frame(b).y > s.frame(a).y);
    s.check(true);
    s.cmd("rotate").unwrap();
    s.run(0.3);
    s.check(true);
    s.cmd("zoom").unwrap();
    s.run(0.3);
    assert_eq!(s.frame(b), s.area());
    s.cmd("zoom").unwrap();
    s.run(0.3);
    s.check(true);
    s.cmd("float").unwrap();
    s.run(0.3);
    assert_eq!(s.frame(a), s.area(), "a alone tiles");
    let fb = s.frame(b);
    assert!(
        fb.w < s.area().w && fb.x > s.area().x,
        "b floats centred: {fb:?}"
    );
    // a floating window stays where the user puts it
    s.win_mut(b).unwrap().frame = rect(100.0, 100.0, 500.0, 300.0);
    s.run(1.0);
    assert_eq!(s.frame(b), rect(100.0, 100.0, 500.0, 300.0));
    // hidden and shown again: back to the same place
    s.cmd("workspace 2").unwrap();
    s.run(0.3);
    s.check(true);
    s.cmd("workspace 1").unwrap();
    s.run(0.3);
    assert_eq!(s.frame(b), rect(100.0, 100.0, 500.0, 300.0));
    s.focused = Some(b);
    s.run(0.05);
    s.cmd("float").unwrap();
    s.run(0.3);
    s.check(true);
    assert_eq!(s.model.wss[&1].tree.len(), 2);
}

#[test]
fn fixed_size_windows_never_tile() {
    let mut s = Sim::new(cfg());
    let a = s.open("kitty");
    s.run(0.3);
    let c = s.open_with("Calculator", |w| w.kind = Kind::Fixed);
    s.run(0.5);
    assert!(s.model.wins[&c].floating);
    assert_eq!(s.model.wss[&1].tree.leaves(), vec![a]);
    let snap = s.snapshot();
    let (res, _) = s.model.command(&snap, &["float"], Some(c));
    assert!(res.is_err(), "refused to tile a fixed-size window");
    s.run(0.5);
    assert!(s.model.wins[&c].floating);
    assert_eq!(s.frame(a), s.area());
    s.check(true);
}

#[test]
fn directional_focus_prefers_tiles() {
    let mut s = Sim::new(cfg());
    let a = s.open("kitty");
    s.run(0.2);
    let b = s.open("TextEdit"); // a | b
    s.run(0.3);
    // a small floating window just east of a's centre, nearer than b's
    let c = s.open_with("Calculator", |w| {
        w.kind = Kind::Fixed;
        w.frame = rect(500.0, 300.0, 230.0, 400.0);
    });
    s.run(0.5);
    s.cmd(&format!("show {a}")).unwrap();
    s.run(0.3);
    s.cmd("focus east").unwrap();
    s.run(0.2);
    assert_eq!(
        s.focused,
        Some(b),
        "east of a tile: the tile, not the floating window"
    );
    // from the floating window, directions consider every window
    s.cmd(&format!("show {c}")).unwrap();
    s.run(0.3);
    assert!(s.cmd("focus west").is_ok());
    s.check(true);
}

#[test]
fn float_rules_and_dialogs() {
    let mut c = cfg();
    let (parsed, _) = Config::parse("float app ^Calculator$\n");
    c.float_rules = parsed.float_rules;
    let mut s = Sim::new(c);
    let a = s.open("kitty");
    s.run(0.2);
    let calc = s.open("Calculator");
    let dlg = s.open_with("Safari", |w| w.kind = Kind::Float);
    s.run(0.3);
    assert_eq!(s.frame(a), s.area());
    assert_eq!(s.frame(calc), rect(200.0, 200.0, 600.0, 400.0));
    assert!(s.model.wins[&dlg].floating);
    s.check(true);
}

#[test]
fn layouts_stack_and_float_toggle() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    s.run(0.2);
    let b = s.open("b");
    s.run(0.3);
    s.cmd("layout toggle-stack").unwrap();
    s.run(0.3);
    assert_eq!(s.frame(a), s.area());
    assert_eq!(s.frame(b), s.area());
    s.cmd("focus east").unwrap();
    s.run(0.1);
    assert_eq!(s.focused, Some(a), "stack: east cycles (wraps)");
    s.cmd("layout toggle-stack").unwrap();
    s.run(0.3);
    s.check(true);
    let fa = s.frame(a);
    s.cmd("layout toggle-float").unwrap();
    s.run(0.3);
    assert_eq!(
        s.frame(a),
        fa,
        "turning tiling off leaves windows where they are"
    );
    s.win_mut(a).unwrap().frame = rect(10.0, 50.0, 300.0, 300.0);
    s.run(0.5);
    assert_eq!(
        s.frame(a),
        rect(10.0, 50.0, 300.0, 300.0),
        "not tiled while off"
    );
    s.cmd("layout toggle-float").unwrap();
    s.run(0.3);
    s.check(true);
}

#[test]
fn drag_swaps_and_edge_resizes() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    s.run(0.2);
    let b = s.open("b");
    s.run(0.3);
    let (fa, fb) = (s.frame(a), s.frame(b));
    // drag a by its title bar onto b
    s.mouse_down = true;
    s.run(0.1);
    s.win_mut(a).unwrap().frame = rect(fb.x + 50.0, fb.y + 20.0, fa.w, fa.h);
    s.mouse = Point {
        x: fb.x + 200.0,
        y: fb.y + 200.0,
    };
    s.run(0.3);
    s.mouse_down = false;
    s.run(0.3);
    assert_eq!(s.frame(a), fb);
    assert_eq!(s.frame(b), fa);
    // drag the shared edge: b (now left) grows by 120
    s.mouse_down = true;
    s.run(0.1);
    let f = s.frame(b);
    s.win_mut(b).unwrap().frame = rect(f.x, f.y, f.w + 120.0, f.h);
    s.run(0.2);
    s.mouse_down = false;
    s.run(0.3);
    assert!(
        (s.frame(b).w - (f.w + 120.0)).abs() <= 1.0,
        "{:?}",
        s.frame(b)
    );
    s.check(true);
    // a drag dropped on empty space snaps back
    s.mouse_down = true;
    s.run(0.1);
    let before = s.frame(a);
    s.win_mut(a).unwrap().frame = rect(before.x - 30.0, before.y + 40.0, before.w, before.h);
    s.mouse = Point {
        x: before.x - 20.0 + 5.0,
        y: 5.0,
    };
    s.run(0.1);
    s.mouse_down = false;
    s.run(0.3);
    assert_eq!(s.frame(a), before);
}

#[test]
fn restart_restores_workspaces_and_layout() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    s.run(0.2);
    let b = s.open("b");
    s.run(0.2);
    s.cmd("resize east 150").unwrap();
    s.run(0.3);
    let c = s.open("c");
    s.run(0.2);
    s.cmd("send 2").unwrap();
    s.run(0.3);
    let frames: Vec<Rect> = [a, b, c].iter().map(|&w| s.frame(w)).collect();
    let saved = s.model.serialize();
    // new daemon
    let mut m = Model::new(cfg());
    m.load(&saved);
    s.model = m;
    let sent = s.frames_sent;
    s.run(1.0);
    assert_eq!(s.frames_sent, sent, "nothing moves after a restart");
    assert_eq!(
        [a, b, c].iter().map(|&w| s.frame(w)).collect::<Vec<_>>(),
        frames
    );
    assert_eq!(s.model.wins[&c].ws, 2);
    s.check(true);
    // and garbage doesn't crash it
    let mut m = Model::new(cfg());
    m.load("ws x y\nwin 1\nshown 1 0\nws 3 dwindle - - (v a 0.5 1 1)\nactive zz\n");
    s.model = m;
    s.run(0.5);
    s.check(true);
}

#[test]
fn windows_left_in_a_corner_are_rescued() {
    let mut s = Sim::new(cfg());
    let p = s.open_with("Float", |w| {
        w.kind = Kind::Float;
        w.frame = rect(1439.0, 931.0, 400.0, 300.0);
    });
    let t = s.open_with("Tile", |w| w.frame = rect(1439.0, 931.0, 400.0, 300.0));
    s.run(0.5);
    s.check(true);
    let _ = (p, t);
    // exit: nothing left hidden
    s.cmd("send 4").unwrap_or_default();
    s.run(0.3);
    let fx = s.model.unhide_all();
    s.apply(fx);
    s.advance(0.1);
    for x in &s.wins {
        let vis = s.monitors[0].frame.overlap_area(&x.frame);
        assert!(vis > 0.5 * x.frame.w * x.frame.h, "{:?}", x.frame);
    }
}

#[test]
fn two_monitors() {
    let ext = Monitor {
        id: 2,
        frame: rect(1440.0, -200.0, 2560.0, 1440.0),
        visible: rect(1440.0, -175.0, 2560.0, 1415.0),
    };
    let mut s = Sim::with_monitors(cfg(), vec![mbp(), ext.clone()]);
    let a = s.open("a");
    s.run(0.3);
    assert_eq!(s.model.shown.len(), 2);
    let b = s.open_with("b", |w| w.frame = rect(2000.0, 200.0, 600.0, 400.0));
    s.run(0.3);
    // b was opened while a (display 1) was active: it joins the active workspace
    assert_eq!(s.model.wins[&b].ws, s.model.wins[&a].ws);
    s.cmd("swap east").unwrap(); // b is the right tile: over to display 2
    s.run(0.3);
    s.check(true);
    assert_eq!(s.model.wins[&b].ws, 2);
    assert_eq!(s.frame(b), s.model.area(2));
    assert_eq!(s.frame(a), s.model.area(1));
    s.cmd("focus west").unwrap();
    s.run(0.1);
    assert_eq!(s.focused, Some(a));
    // windows hide on the corner away from the other display (left on display 1)
    s.cmd("workspace 3").unwrap();
    s.run(0.3);
    s.check(true);
    assert!(s.frame(a).max_x() <= 1.5, "{:?}", s.frame(a));
    // workspace 2 is on the other display: going there focuses it, nothing moves
    s.cmd("workspace 2").unwrap();
    s.run(0.3);
    assert_eq!(s.focused, Some(b));
    assert_eq!(s.model.shown[&1], 3);
    // unplug the external display: workspace 2 is now hidden, its window parked
    s.monitors.truncate(1);
    s.run(0.3);
    s.check(true);
    s.cmd("workspace 2").unwrap();
    s.run(0.3);
    assert_eq!(s.frame(b), s.area());
    s.check(true);
}

#[test]
fn focus_follows_mouse() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    s.run(0.2);
    let b = s.open("b");
    s.run(0.3);
    let snap = s.snapshot();
    let fx = s.model.pointer_over(&snap, Some(a));
    assert!(fx
        .iter()
        .any(|e| matches!(e, Effect::FocusNoRaise { wid, .. } if *wid == a)));
    s.apply(fx);
    let snap = s.snapshot();
    let fx = s.model.pointer_over(&snap, Some(a));
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::FocusNoRaise { .. })),
        "no repeat"
    );
    let _ = b;
}

#[test]
fn title_rule_catches_a_late_title() {
    let mut c = cfg();
    c.float_rules = Config::parse("float title Preferences$\n").0.float_rules;
    let mut s = Sim::new(c);
    let a = s.open("kitty");
    s.run(0.2);
    let p = s.open("App");
    s.run(0.2);
    assert!(!s.model.wins[&p].floating);
    s.win_mut(p).unwrap().title = "App Preferences".into();
    s.run(0.3);
    assert!(s.model.wins[&p].floating);
    assert_eq!(s.frame(a), s.area());
    s.check(true);
}

#[test]
fn nested_split_resize_balance_rotate_and_drag() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    s.run(0.2);
    let b = s.open("b");
    s.run(0.2);
    let c = s.open("c"); // a | (b / c)
    s.run(0.3);
    s.check(true);
    assert!(s.frame(b).y < s.frame(c).y && (s.frame(b).x - s.frame(c).x).abs() < 1.0);

    // split on c must flip the stacked (b / c) pair to side-by-side immediately
    s.cmd("split").unwrap();
    s.run(0.3);
    s.check(true);
    assert!(
        (s.frame(b).y - s.frame(c).y).abs() < 1.0 && s.frame(b).x < s.frame(c).x,
        "b={:?} c={:?}",
        s.frame(b),
        s.frame(c)
    );
    // flip back to stacked
    s.cmd("split").unwrap();
    s.run(0.3);
    assert!(s.frame(b).y < s.frame(c).y);

    // resize north on c must grow c upwards and shrink b
    let hc0 = s.frame(c).h;
    s.cmd("resize north 80").unwrap();
    s.run(0.3);
    s.check(true);
    assert!((s.frame(c).h - (hc0 + 80.0)).abs() <= 1.0, "{:?}", s.frame(c));

    // balance must keep a at ~half width (count_along(true) == 1 for stacked (b / c))
    s.cmd("balance").unwrap();
    s.run(0.3);
    s.check(true);
    let half_w = ((s.area().w - s.model.cfg.gap) / 2.0).round();
    assert!((s.frame(a).w - half_w).abs() <= 1.0, "a={:?}", s.frame(a));
    assert!((s.frame(b).h - s.frame(c).h).abs() <= 1.0);

    // horizontal edge drag on c adjusts the stacked split
    s.mouse_down = true;
    s.run(0.1);
    let fc = s.frame(c);
    s.win_mut(c).unwrap().frame = rect(fc.x, fc.y - 60.0, fc.w, fc.h + 60.0);
    s.run(0.2);
    s.mouse_down = false;
    s.run(0.3);
    s.check(true);
    assert!((s.frame(c).h - (fc.h + 60.0)).abs() <= 1.0, "{:?}", s.frame(c));

    // rotate turns a | (b / c) 90 deg clockwise: a above (c | b)
    s.cmd("rotate").unwrap();
    s.run(0.3);
    s.check(true);
    assert!(s.frame(a).y < s.frame(b).y && (s.frame(b).y - s.frame(c).y).abs() < 1.0);
}

#[test]
fn floating_resize_west_and_north_clamps_anchor() {
    let mut s = Sim::new(cfg());
    let a = s.open_with("Float", |w| {
        w.kind = Kind::Float;
        w.frame = rect(200.0, 200.0, 140.0, 100.0);
    });
    s.run(0.3);
    s.cmd("resize west -200").unwrap();
    s.run(0.3);
    assert_eq!(s.frame(a), rect(240.0, 200.0, 100.0, 100.0));
    s.cmd("resize north -200").unwrap();
    s.run(0.3);
    assert_eq!(s.frame(a), rect(240.0, 240.0, 100.0, 60.0));
}

#[test]
fn stacked_monitors_hide_avoids_lower_display() {
    let top = Monitor {
        id: 1,
        frame: rect(0.0, 0.0, 1440.0, 900.0),
        visible: rect(0.0, 25.0, 1440.0, 875.0),
    };
    let lower = Monitor {
        id: 2,
        frame: rect(0.0, 900.0, 2560.0, 1440.0),
        visible: rect(0.0, 900.0, 2560.0, 1440.0),
    };
    let mut s = Sim::with_monitors(cfg(), vec![top, lower]);
    let a = s.open("a");
    s.run(0.3);
    s.cmd("workspace 3").unwrap();
    s.run(0.3);
    s.check(true);
    // parked on left corner of top display, NOT on right where it would cover lower display
    assert!(s.frame(a).max_x() <= 1.5, "{:?}", s.frame(a));
}

#[test]
fn restore_survives_transient_empty_pending() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    s.run(0.2);
    let b = s.open("b");
    s.run(0.2);
    s.cmd("send 2").unwrap();
    s.run(0.3);
    let saved = s.model.serialize();

    // Restart where `b` is transiently missing (e.g. AX NotFound backoff) on pass 1-2
    let mut m = Model::new(cfg());
    m.load(&saved);
    s.model = m;
    let saved_b = s.wins.remove(s.wins.iter().position(|w| w.wid == b).unwrap());
    s.run(0.2);
    assert_eq!(s.model.wins[&a].ws, 1);
    // `b` appears shortly afterwards and must still be restored to workspace 2
    s.wins.push(saved_b);
    s.run(0.3);
    assert_eq!(s.model.wins[&b].ws, 2);
    s.check(true);
}

#[test]
fn load_rejects_corrupt_workspace_bounds_and_frames() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    let mut m = Model::new(cfg());
    m.load("prev 0\nshown 1 500\nws 200 dwindle - - 100\nwin 100 999999 1 -10 -10 -50 0\n");
    assert_eq!(m.prev_ws, None);
    assert!(m.shown.is_empty());
    s.model = m;
    s.run(0.3);
    assert_eq!(s.model.wins[&a].ws, 1);
    assert!(s.model.listing().lines().count() < 20);
    s.check(true);
}

#[test]
fn send_unfocused_window_does_not_steal_focus() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    s.run(0.2);
    let b = s.open("b");
    s.run(0.3);
    assert_eq!(s.focused, Some(b));
    let snap = s.snapshot();
    let (res, fx) = s.model.command(&snap, &["send", "2"], Some(a));
    assert!(res.is_ok());
    s.apply(fx);
    s.run(0.3);
    assert_eq!(s.model.wins[&a].ws, 2);
    assert_eq!(s.focused, Some(b));
    s.check(true);
}

#[test]
fn free_window_resize_before_workspace_switch_is_remembered() {
    let mut s = Sim::new(cfg());
    let a = s.open_with("Float", |w| {
        w.kind = Kind::Float;
        w.frame = rect(200.0, 200.0, 400.0, 300.0);
        w.delay = 0.2;
    });
    s.run(0.3);
    s.cmd("resize east 120").unwrap();
    // switch workspaces immediately before the resize frame finishes landing
    s.cmd("workspace 2").unwrap();
    s.run(0.5);
    s.cmd("workspace 1").unwrap();
    s.run(0.5);
    assert_eq!(s.frame(a).w, 520.0);
    s.check(true);
}

/// Small deterministic PRNG (no dependencies).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[test]
fn fuzz_random_sessions() {
    // FUZZ_FROM: start at this seed (to replay a failure)
    let from: u64 = std::env::var("FUZZ_FROM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let to: u64 = std::env::var("FUZZ_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let steps: usize = std::env::var("FUZZ_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    for seed in from..=to {
        fuzz_session(seed, steps);
    }
}

/// Sessions that once found bugs, replayed on every run.
#[test]
fn fuzz_regressions() {
    // 70220, 72380: split orientation settled from the previous pass and flipped forever
    for seed in [70220, 72380] {
        fuzz_session(seed, 150);
    }
}

fn fuzz_session(seed: u64, steps: usize) {
    let mut r = Rng(seed * 0x9E37_79B9_7F4A_7C15);
    let two = seed.is_multiple_of(4);
    let mons = if two {
        vec![
            mbp(),
            Monitor {
                id: 2,
                frame: rect(-1920.0, 0.0, 1920.0, 1080.0),
                visible: rect(-1920.0, 25.0, 1920.0, 1055.0),
            },
        ]
    } else {
        vec![mbp()]
    };
    // some sessions: app1's windows open on workspace 3, app2's quietly on 2
    let mut c = cfg();
    if seed.is_multiple_of(3) {
        c.ws_rules = Config::parse("workspace 3 app ^app1$\nworkspace 2 silent app ^app2$\n").0.ws_rules;
    }
    let mut s = Sim::with_monitors(c, mons);
    let mut feasible = true;
    let mut log = vec![];
    for _step in 0..steps {
        let op = r.below(16);
        log.push(op);
        match op {
            0..=3 => {
                if s.wins.len() < 9 {
                    let min = if r.below(5) == 0 {
                        (200.0 + r.below(300) as f64, 150.0 + r.below(200) as f64)
                    } else {
                        (0.0, 0.0)
                    };
                    let inc = (r.below(8) == 0).then_some((7.0, 15.0));
                    let delay = [0.005, 0.03, 0.2][r.below(3) as usize];
                    let kind = match r.below(12) {
                        0 => Kind::Float,
                        1 => Kind::Fixed,
                        _ => Kind::Tile,
                    };
                    let app = format!("app{}", r.below(4));
                    if min.0 > 0.0 {
                        feasible = false; // re-checked below via settle
                    }
                    s.open_with(&app, |w| {
                        w.min = min;
                        w.inc = inc;
                        w.delay = delay;
                        w.kind = kind;
                    });
                }
            }
            4 | 5 => {
                if !s.wins.is_empty() {
                    let i = r.below(s.wins.len() as u64) as usize;
                    let w = s.wins[i].wid;
                    if r.below(2) == 0 {
                        s.close(w);
                    } else if !s.dying.iter().any(|d| d.0 == w) {
                        s.close_animated(w, 0.05 * (1 + r.below(6)) as f64);
                    }
                }
            }
            6 => {
                let _ = s.cmd(&format!("workspace {}", 1 + r.below(4)));
            }
            7 => {
                let _ = s.cmd(&format!("send {}", 1 + r.below(4)));
            }
            8 => {
                let d = ["west", "east", "north", "south"][r.below(4) as usize];
                let _ = s.cmd(&format!("focus {d}"));
            }
            9 => {
                let d = ["west", "east", "north", "south"][r.below(4) as usize];
                let _ = s.cmd(&format!("swap {d}"));
            }
            10 => {
                let d = ["west", "east", "north", "south"][r.below(4) as usize];
                let _ = s.cmd(&format!("resize {d} {}", r.below(300) as i64 - 100));
            }
            11 => {
                let c = ["float", "split", "rotate", "balance", "mirror"][r.below(5) as usize];
                let _ = s.cmd(c);
            }
            12 => {
                // the user cmd+tabs to some window
                if !s.wins.is_empty() {
                    let i = r.below(s.wins.len() as u64) as usize;
                    s.focused = Some(s.wins[i].wid);
                }
            }
            13 => {
                let _ = s.cmd(&format!("send {} --follow", 1 + r.below(4)));
            }
            14 => {
                let _ = s.cmd(
                    [
                        "layout toggle-stack",
                        "layout toggle-float",
                        "zoom",
                        "workspace back",
                        "focus next",
                        "focus prev",
                    ][r.below(6) as usize],
                );
            }
            _ => s.run(0.01 * r.below(10) as f64),
        }
        s.run(0.02 * r.below(4) as f64);
    }
    // leave everything in a checkable state and let it settle
    for st in s.model.wss.values_mut() {
        st.zoomed = None;
        st.layout = crate::config::LayoutKind::Dwindle;
    }
    for w in s.model.wins.values_mut() {
        w.sent = None;
    }
    s.run(2.0);
    // minimum sizes that don't fit can't avoid overlap; check whether they fit
    let ok = feasible || {
        s.model.shown.iter().all(|(&m, &ws)| {
            let area = s.model.area(m);
            let tiles = s.model.wss[&ws].tree.leaves();
            let sum_w: f64 = tiles.iter().map(|w| s.model.wins[w].min.0).sum();
            let sum_h: f64 = tiles.iter().map(|w| s.model.wins[w].min.1).sum();
            // and the tree's own needs: every tile gets at least the layout's floor
            let wins = &s.model.wins;
            let mins = |w: Wid| wins.get(&w).map_or((0.0, 0.0), |x| x.min);
            let (need_w, need_h) = s.model.wss[&ws].tree.min_size(s.model.cfg.gap, &mins);
            sum_w + 20.0 * tiles.len() as f64 <= area.w * 0.5
                && sum_h + 20.0 * tiles.len() as f64 <= area.h * 0.5
                && need_w <= area.w
                && need_h <= area.h
        })
    };
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.check(ok)));
    if res.is_err() {
        panic!("seed {seed} failed after ops {log:?}");
    }
    // settled: nothing more to do
    let sent = s.frames_sent;
    s.run(3.0);
    let extra = s.frames_sent - sent;
    assert!(
        extra <= 2 * RETRY_BUDGET as usize,
        "seed {seed}: still sending frames ({extra})\n{}",
        s.model.dump()
    );
}

// ------------------------------------------------------------ command effects
//
// The invariants above (no overlap, no gaps, hidden off screen) hold even when a command
// silently does nothing. These tests check that every command visibly does what it says,
// for every window of several layouts (2 to 6 windows, two tree shapes).

/// `n` tiled windows. `shape` 0 always splits the newest window (a spiral); shape 1
/// splits an earlier one first, for a different tree.
fn effect_setup(n: usize, shape: usize) -> (Sim, Vec<Wid>) {
    let mut s = Sim::new(cfg());
    let mut ws: Vec<Wid> = vec![];
    for k in 0..n {
        if shape == 1 && k >= 2 {
            s.focused = Some(ws[(k * 7) % ws.len()]);
            s.run(0.1);
        }
        ws.push(s.open(&format!("app{k}")));
        s.run(0.3);
    }
    s.run(0.5);
    s.check(true);
    (s, ws)
}

fn frames_of(s: &Sim, ws: &[Wid]) -> Vec<Rect> {
    ws.iter().map(|&w| s.frame(w)).collect()
}

const DIRS: [(&str, Dir); 4] = [
    ("west", Dir::West),
    ("east", Dir::East),
    ("north", Dir::North),
    ("south", Dir::South),
];

/// Is there a tile on that side of `r` (tiles cover the area, so: not at its edge)?
fn has_side(r: Rect, a: Rect, d: Dir) -> bool {
    match d {
        Dir::West => r.x > a.x + 1.0,
        Dir::East => r.max_x() < a.max_x() - 1.0,
        Dir::North => r.y > a.y + 1.0,
        Dir::South => r.max_y() < a.max_y() - 1.0,
    }
}

/// `b` lies on side `d` of `r`.
fn on_side(r: Rect, b: Rect, d: Dir) -> bool {
    match d {
        Dir::West => b.max_x() <= r.x + 1.0,
        Dir::East => b.x >= r.max_x() - 1.0,
        Dir::North => b.max_y() <= r.y + 1.0,
        Dir::South => b.y >= r.max_y() - 1.0,
    }
}

fn layouts() -> Vec<(usize, usize)> {
    (2..=6).flat_map(|n| [(n, 0), (n, 1)]).collect()
}

#[test]
fn effect_focus_moves_to_that_side() {
    for (n, shape) in layouts() {
        for i in 0..n {
            for (name, d) in DIRS {
                let (mut s, ws) = effect_setup(n, shape);
                let f = ws[i];
                s.focused = Some(f);
                s.run(0.1);
                let (r, a) = (s.frame(f), s.area());
                let _ = s.cmd(&format!("focus {name}"));
                s.run(0.2);
                let now = s.focused.expect("something focused");
                let ctx = format!("{n} windows shape {shape}, window {i}, focus {name}");
                if has_side(r, a, d) {
                    assert_ne!(now, f, "{ctx}: focus didn't move");
                    assert!(on_side(r, s.frame(now), d), "{ctx}: went the wrong way");
                } else {
                    assert_eq!(now, f, "{ctx}: moved at the screen edge");
                }
            }
        }
    }
}

#[test]
fn effect_swap_moves_the_window_that_way() {
    for (n, shape) in layouts() {
        for i in 0..n {
            for (name, d) in DIRS {
                let (mut s, ws) = effect_setup(n, shape);
                let f = ws[i];
                s.focused = Some(f);
                s.run(0.1);
                let (r, a) = (s.frame(f), s.area());
                let res = s.cmd(&format!("swap {name}"));
                s.run(0.5);
                s.check(true);
                let ctx = format!("{n} windows shape {shape}, window {i}, swap {name}");
                if has_side(r, a, d) {
                    assert!(res.is_ok(), "{ctx}: {res:?}");
                    let b = s.frame(f);
                    let moved = match d {
                        Dir::West => b.x < r.x - 1.0,
                        Dir::East => b.x > r.x + 1.0,
                        Dir::North => b.y < r.y - 1.0,
                        Dir::South => b.y > r.y + 1.0,
                    };
                    assert!(moved, "{ctx}: {r:?} -> {b:?}");
                    assert_eq!(s.focused, Some(f), "{ctx}: focus should stay on the window");
                } else {
                    assert_eq!(s.frame(f), r, "{ctx}: moved at the screen edge");
                }
            }
        }
    }
}

#[test]
fn effect_resize_moves_the_boundary_exactly() {
    const PX: f64 = 60.0;
    for (n, shape) in layouts() {
        for i in 0..n {
            for (name, d) in DIRS {
                let (mut s, ws) = effect_setup(n, shape);
                let f = ws[i];
                s.focused = Some(f);
                s.run(0.1);
                let (r, a) = (s.frame(f), s.area());
                let res = s.cmd(&format!("resize {name} {PX}"));
                s.run(0.5);
                s.check(true);
                let b = s.frame(f);
                let ctx = format!("{n} windows shape {shape}, window {i}, resize {name}: {r:?} -> {b:?}");
                let horizontal = matches!(d, Dir::West | Dir::East);
                // the boundary on side d moves outwards; with none there, the opposite
                // one moves in the same direction (the tile shrinks)
                let (edge, other) = (has_side(r, a, d), has_side(r, a, d.opposite()));
                if !edge && !other {
                    assert!(res.is_err(), "{ctx}: should say there is nothing to resize");
                    assert_eq!(b, r, "{ctx}");
                    continue;
                }
                assert!(res.is_ok(), "{ctx}: {res:?}");
                let close = |x: f64, y: f64| (x - y).abs() <= 1.0;
                let sign = if matches!(d, Dir::East | Dir::South) { 1.0 } else { -1.0 };
                let (lo0, hi0, lo1, hi1) = if horizontal {
                    (r.x, r.max_x(), b.x, b.max_x())
                } else {
                    (r.y, r.max_y(), b.y, b.max_y())
                };
                let moving_hi = (edge && sign > 0.0) || (!edge && sign < 0.0);
                // the requested boundary moves exactly PX; the tile's other edge may move
                // too when it sits inside a nested split (splits keep their ratios)
                if moving_hi {
                    assert!(close(hi1, hi0 + sign * PX), "{ctx}");
                } else {
                    assert!(close(lo1, lo0 + sign * PX), "{ctx}");
                }
                let _ = (lo1, hi1);
            }
        }
    }
}

#[test]
fn effect_split_changes_the_windows_shape() {
    for (n, shape) in layouts() {
        for i in 0..n {
            let (mut s, ws) = effect_setup(n, shape);
            let f = ws[i];
            s.focused = Some(f);
            s.run(0.1);
            let r = s.frame(f);
            s.cmd("split").unwrap();
            s.run(0.5);
            s.check(true);
            assert_ne!(s.frame(f), r, "{n} windows shape {shape}, window {i}: split did nothing");
        }
    }
}

#[test]
fn effect_zoom_float_stack_and_send() {
    for (n, shape) in layouts() {
        for i in 0..n {
            let (mut s, ws) = effect_setup(n, shape);
            let f = ws[i];
            s.focused = Some(f);
            s.run(0.1);
            let before = frames_of(&s, &ws);
            let ctx = format!("{n} windows shape {shape}, window {i}");

            s.cmd("zoom").unwrap();
            s.run(0.5);
            assert_eq!(s.frame(f), s.area(), "{ctx}: zoom");
            s.cmd("zoom").unwrap();
            s.run(0.5);
            assert_eq!(frames_of(&s, &ws), before, "{ctx}: zoom back");

            s.cmd("float").unwrap();
            s.run(0.5);
            s.check(true);
            assert_ne!(s.frame(f), before[i], "{ctx}: float");
            s.focused = Some(f);
            s.cmd("float").unwrap();
            s.run(0.5);
            s.check(true);
            assert!(s.frame(f).overlap_area(&s.frame(ws[(i + 1) % n])) < 1.0, "{ctx}: tiled again");

            s.cmd("layout toggle-stack").unwrap();
            s.run(0.5);
            for &w in &ws {
                assert_eq!(s.frame(w), s.area(), "{ctx}: stack");
            }
            s.cmd("layout toggle-stack").unwrap();
            s.run(0.5);
            s.check(true);

            s.focused = Some(f);
            s.cmd("send 2").unwrap();
            s.run(0.5);
            s.check(true);
            assert!(s.frame(f).overlap_area(&s.area()) < 1.0, "{ctx}: send left it on screen");
        }
    }
}

#[test]
fn effect_rotate_mirror_balance_change_the_layout() {
    for (n, shape) in layouts() {
        let ctx = format!("{n} windows shape {shape}");
        for cmd in ["rotate", "mirror", "mirror y"] {
            let (mut s, ws) = effect_setup(n, shape);
            let before = frames_of(&s, &ws);
            // mirroring top-bottom only changes something if windows are stacked, and
            // left-right only if they are side by side
            let stacked = before.iter().any(|r| (r.y - before[0].y).abs() > 1.0);
            let beside = before.iter().any(|r| (r.x - before[0].x).abs() > 1.0);
            if (cmd == "mirror y" && !stacked) || (cmd == "mirror" && !beside) {
                continue;
            }
            s.cmd(cmd).unwrap();
            s.run(0.5);
            s.check(true);
            assert_ne!(frames_of(&s, &ws), before, "{ctx}: {cmd} did nothing");
        }
        let (mut s, ws) = effect_setup(n, shape);
        let before = frames_of(&s, &ws);
        s.focused = Some(ws[0]);
        s.cmd("resize east 80").or_else(|_| s.cmd("resize south 80")).unwrap();
        s.run(0.5);
        let resized = frames_of(&s, &ws);
        assert_ne!(resized, before, "{ctx}: resize did nothing");
        s.cmd("balance").unwrap();
        s.run(0.5);
        s.check(true);
        assert_ne!(frames_of(&s, &ws), resized, "{ctx}: balance did nothing");
    }
}

// ------------------------------------------------------------ floating windows on top

/// Two tiles and a floating window over them; then the user clicks a tile (macOS
/// focuses and raises it, covering the floating window).
fn float_over_tiles(c: Config) -> (Sim, Wid, Wid) {
    let mut s = Sim::new(c);
    let a = s.open("a");
    s.run(0.3);
    let _b = s.open("b");
    s.run(0.3);
    let f = s.open("f");
    s.run(0.3);
    s.cmd("float").unwrap();
    s.run(1.0);
    s.check(true);
    assert!(s.model.wins[&f].floating);
    // the click: a comes to the front and takes focus
    s.focused = Some(a);
    s.raise(a);
    (s, a, f)
}

#[test]
fn floating_window_comes_back_above_a_clicked_tile() {
    let (mut s, a, f) = float_over_tiles(cfg());
    assert_eq!(s.wins[0].wid, a);
    s.run(0.5);
    assert_eq!(s.wins[0].wid, f, "floating window should be in front again");
    assert_eq!(s.focused, Some(a), "the clicked tile keeps focus");
    // and it stays put: no more raises once it's on top
    let order: Vec<Wid> = s.wins.iter().map(|w| w.wid).collect();
    s.run(2.0);
    assert_eq!(s.wins.iter().map(|w| w.wid).collect::<Vec<_>>(), order);
}

#[test]
fn floats_on_top_off_lets_tiles_cover_them() {
    let c = Config { floats_on_top: false, ..cfg() };
    let (mut s, a, _f) = float_over_tiles(c);
    s.run(1.0);
    assert_eq!(s.wins[0].wid, a);
}

#[test]
fn floats_on_top_gives_up_on_a_window_that_keeps_getting_covered() {
    let (mut s, a, f) = float_over_tiles(cfg());
    // something keeps bringing the tile back to the front
    let mut raised_back = 0;
    for _ in 0..600 {
        s.tick(0.02);
        if s.wins[0].wid == f {
            raised_back += 1;
            s.raise(a);
        }
    }
    // one lift a second would be 12; it gives up after a handful
    assert!(raised_back <= 6, "kept fighting: {raised_back} lifts in 12 s");
    assert!(s.model.log.iter().any(|l| l.contains("won't stay above")), "{:?}", s.model.log);
}

#[test]
fn floating_window_off_to_the_side_is_left_alone() {
    let (mut s, a, f) = float_over_tiles(cfg());
    // move the floating window so no tile overlaps it... none can: tiles fill the
    // screen. Instead hide it on another workspace: nothing to raise there.
    s.focused = Some(f);
    s.cmd("send 2").unwrap();
    s.run(0.5);
    s.focused = Some(a);
    s.raise(a);
    s.run(1.0);
    assert_eq!(s.wins[0].wid, a);
}

#[test]
fn floats_on_top_does_not_steal_focus_when_unmanaged_or_hidden_focused() {
    // Unmanaged app / Spotlight / Desktop focused (`focused == None`): never steal focus.
    let (mut s, a, _f) = float_over_tiles(cfg());
    s.focused = None;
    s.run(0.5);
    assert_eq!(s.wins[0].wid, a);
    assert_eq!(s.focused, None);

    // Hidden workspace window focused (during FOLLOW_DELAY): never lift and restore focus
    // to a hidden window.
    let (mut s, a, _f) = float_over_tiles(cfg());
    let h = s.open("HiddenApp");
    s.run(0.3);
    s.cmd("send 2").unwrap();
    s.run(1.0);
    s.raise(a);
    s.focused = Some(h);
    let snap = s.snapshot();
    let fx = s.model.reconcile(&snap);
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::Lift { .. })),
        "must not lift while hidden window has focus: {fx:?}"
    );
}

#[test]
fn floats_on_top_preserves_order_of_multiple_floats() {
    let mut s = Sim::new(cfg());
    let a = s.open("TileApp");
    s.run(0.3);
    let f2 = s.open_with("FloatBack", |w| {
        w.kind = Kind::Float;
        w.frame = rect(300.0, 200.0, 400.0, 300.0);
    });
    s.run(0.3);
    let f1 = s.open_with("FloatFront", |w| {
        w.kind = Kind::Float;
        w.frame = rect(350.0, 250.0, 400.0, 300.0);
    });
    s.run(1.0);
    // f1 is in front of f2; click tile a so it covers both
    s.focused = Some(a);
    s.raise(a);
    // First pass lifts at most one float (the back-most covered one: f2)
    let snap = s.snapshot();
    let fx = s.model.reconcile(&snap);
    let lifts: Vec<_> = fx
        .iter()
        .filter(|e| matches!(e, Effect::Lift { .. }))
        .collect();
    assert_eq!(lifts.len(), 1, "at most one lift per pass: {lifts:?}");
    assert!(matches!(
        lifts[0],
        Effect::Lift { wid, over, back: Some((bw, _)), .. } if *wid == f2 && *over == a && *bw == a
    ));
    s.apply(fx);
    // Next pass lifts f1 above a (and above f2), preserving f1 > f2 > a and focus on a
    s.run(0.5);
    let order: Vec<Wid> = s.wins.iter().map(|w| w.wid).collect();
    let p_f1 = order.iter().position(|&w| w == f1).unwrap();
    let p_f2 = order.iter().position(|&w| w == f2).unwrap();
    let p_a = order.iter().position(|&w| w == a).unwrap();
    assert!(p_f1 < p_f2 && p_f2 < p_a, "expected f1 < f2 < a, got {order:?}");
    assert_eq!(s.focused, Some(a));
}

#[test]
fn floats_on_top_same_app_uses_raise_not_lift() {
    let mut s = Sim::new(cfg());
    let a = s.open("Terminal");
    s.run(0.3);
    let f = s.open_with("Terminal", |w| {
        w.kind = Kind::Float;
        w.frame = rect(300.0, 200.0, 400.0, 300.0);
    });
    s.run(1.0);
    s.focused = Some(a);
    s.raise(a);
    let snap = s.snapshot();
    let fx = s.model.reconcile(&snap);
    assert!(
        fx.iter().any(|e| matches!(e, Effect::Raise { wid, .. } if *wid == f)),
        "expected Raise for same-app float, got {fx:?}"
    );
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::Lift { .. })),
        "should not Lift when only covered by same app: {fx:?}"
    );
}

#[test]
fn listing_includes_active_empty_workspace_past_config_limit() {
    let mut c = cfg();
    c.workspaces = 5;
    let mut s = Sim::new(c);
    let _a = s.open("kitty");
    s.run(0.3);
    s.cmd("workspace 7").unwrap();
    s.run(0.3);
    let listing = s.model.listing();
    assert!(
        listing.lines().any(|l| l.starts_with("workspace\t7\t1\t1\t")),
        "active empty workspace 7 missing from listing:\n{listing}"
    );
}

// ------------------------------------------------------------ change notification, JSON

#[test]
fn signature_ignores_titles_but_not_moves() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    s.run(0.3);
    let _b = s.open("b");
    s.run(0.5);
    let sig = s.model.signature();
    // a browser tab or terminal changing its window title: no notification
    s.win_mut(a).unwrap().title = "something else".into();
    s.run(0.3);
    assert_eq!(s.model.wins[&a].title, "something else");
    assert_eq!(s.model.signature(), sig);
    assert_ne!(s.model.listing(), s.model.listing_with(false));
    // a window moving to another workspace: notification
    s.focused = Some(a);
    s.cmd("send 3").unwrap();
    s.run(0.5);
    assert_ne!(s.model.signature(), sig);
    // a layout change: notification
    let sig = s.model.signature();
    s.cmd("layout toggle-stack").unwrap();
    s.run(0.3);
    assert_ne!(s.model.signature(), sig);
}

#[test]
fn query_json_escapes_titles() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    s.win_mut(a).unwrap().title = "say \"hi\" \\ to\ttab\nline\u{1}".into();
    s.run(0.5);
    let j = s.cmd("query --json").unwrap();
    assert!(j.contains(r#""title":"say \"hi\" \\ to\ttab\nline\u0001""#), "{j}");
    assert!(j.starts_with(r#"{"active_workspace":1,"focused":"#), "{j}");
    assert!(j.contains(r#""layout":"dwindle""#), "{j}");
    // a window reporting a nonsense frame still gives valid JSON
    s.model.wins.get_mut(&a).unwrap().bounds = rect(f64::NAN, f64::INFINITY, 10.0, 10.0);
    let j2 = s.model.json();
    assert!(!j2.contains("NaN") && !j2.contains("inf"), "{j2}");
    // balanced, and no raw control characters
    let depth = j.chars().fold(0i32, |d, c| d + match c { '{' | '[' => 1, '}' | ']' => -1, _ => 0 });
    assert_eq!(depth, 0);
    assert!(!j.trim_end().chars().any(|c| (c as u32) < 0x20));
    assert_valid_json(&j);
    assert_valid_json(&j2);
}

/// Strict RFC 8259 JSON syntax validator for tests (no external crate needed).
fn assert_valid_json(input: &str) {
    struct P<'a> {
        b: &'a [u8],
        i: usize,
    }
    impl<'a> P<'a> {
        fn ws(&mut self) {
            while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
                self.i += 1;
            }
        }
        fn peek(&self) -> Option<u8> {
            self.b.get(self.i).copied()
        }
        fn val(&mut self) -> Result<(), String> {
            self.ws();
            match self.peek() {
                Some(b'{') => self.obj(),
                Some(b'[') => self.arr(),
                Some(b'"') => self.str(),
                Some(b't') => self.lit(b"true"),
                Some(b'f') => self.lit(b"false"),
                Some(b'n') => self.lit(b"null"),
                Some(b'-' | b'0'..=b'9') => self.num(),
                other => Err(format!("unexpected {other:?} at {}", self.i)),
            }
        }
        fn lit(&mut self, s: &[u8]) -> Result<(), String> {
            if self.b[self.i..].starts_with(s) {
                self.i += s.len();
                Ok(())
            } else {
                Err(format!("expected {:?} at {}", std::str::from_utf8(s), self.i))
            }
        }
        fn str(&mut self) -> Result<(), String> {
            self.i += 1; // '"'
            while self.i < self.b.len() {
                match self.b[self.i] {
                    b'"' => {
                        self.i += 1;
                        return Ok(());
                    }
                    b'\\' => {
                        self.i += 1;
                        match self.peek() {
                            Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {
                                self.i += 1;
                            }
                            Some(b'u') => {
                                self.i += 1;
                                for _ in 0..4 {
                                    match self.peek() {
                                        Some(c) if c.is_ascii_hexdigit() => self.i += 1,
                                        _ => return Err(format!("bad \\u escape at {}", self.i)),
                                    }
                                }
                            }
                            _ => return Err(format!("bad escape at {}", self.i)),
                        }
                    }
                    c if c < 0x20 => return Err(format!("raw control byte {c:#x} at {}", self.i)),
                    _ => self.i += 1,
                }
            }
            Err("unterminated string".into())
        }
        fn num(&mut self) -> Result<(), String> {
            if self.peek() == Some(b'-') {
                self.i += 1;
            }
            match self.peek() {
                Some(b'0') => self.i += 1,
                Some(b'1'..=b'9') => {
                    while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                        self.i += 1;
                    }
                }
                _ => return Err(format!("bad number at {}", self.i)),
            }
            if self.peek() == Some(b'.') {
                self.i += 1;
                if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    return Err(format!("missing fraction digits at {}", self.i));
                }
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.i += 1;
                }
            }
            if matches!(self.peek(), Some(b'e' | b'E')) {
                self.i += 1;
                if matches!(self.peek(), Some(b'+' | b'-')) {
                    self.i += 1;
                }
                if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    return Err(format!("missing exponent digits at {}", self.i));
                }
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.i += 1;
                }
            }
            Ok(())
        }
        fn arr(&mut self) -> Result<(), String> {
            self.i += 1; // '['
            self.ws();
            if self.peek() == Some(b']') {
                self.i += 1;
                return Ok(());
            }
            loop {
                self.val()?;
                self.ws();
                match self.peek() {
                    Some(b',') => self.i += 1,
                    Some(b']') => {
                        self.i += 1;
                        return Ok(());
                    }
                    other => return Err(format!("expected ',' or ']', got {other:?} at {}", self.i)),
                }
            }
        }
        fn obj(&mut self) -> Result<(), String> {
            self.i += 1; // '{'
            self.ws();
            if self.peek() == Some(b'}') {
                self.i += 1;
                return Ok(());
            }
            loop {
                self.ws();
                if self.peek() != Some(b'"') {
                    return Err(format!("expected key string at {}", self.i));
                }
                self.str()?;
                self.ws();
                if self.peek() != Some(b':') {
                    return Err(format!("expected ':' at {}", self.i));
                }
                self.i += 1;
                self.val()?;
                self.ws();
                match self.peek() {
                    Some(b',') => self.i += 1,
                    Some(b'}') => {
                        self.i += 1;
                        return Ok(());
                    }
                    other => return Err(format!("expected ',' or '}}', got {other:?} at {}", self.i)),
                }
            }
        }
    }
    let mut p = P { b: input.as_bytes(), i: 0 };
    if let Err(e) = p.val() {
        panic!("invalid JSON ({e}):\n{input}");
    }
    p.ws();
    assert_eq!(p.i, p.b.len(), "trailing bytes at {}:\n{input}", p.i);
}

#[test]
fn signature_covers_displays_workspaces_above_limit_and_reuse() {
    let mut c = cfg();
    c.workspaces = 5;
    let mut s = Sim::new(c);
    let a = s.open("Term\tApp\nName");
    s.run(0.3);

    // reusable buffer matches signature() and cleans app tabs/newlines identically to listing()
    let mut buf = String::from("stale");
    s.model.write_signature(&mut buf);
    assert_eq!(buf, s.model.signature());
    assert!(buf.contains("window\t100\tTerm App Name\t\n"), "{buf}");
    assert!(s.model.listing().contains("window\t100\tTerm App Name\t"), "{}", s.model.listing());

    // workspace above configured count: switching to empty 7 and back both change signature
    let before = s.model.signature();
    s.cmd("workspace 7").unwrap();
    s.run(0.2);
    let on_7 = s.model.signature();
    assert_ne!(on_7, before);
    assert!(on_7.contains("workspace\t7\t1\t1\t"), "{on_7}");
    s.cmd("workspace 1").unwrap();
    s.run(0.2);
    assert_eq!(s.model.signature(), before);

    // sending a window silently past the configured count changes signature; closing drops it back
    s.focused = Some(a);
    s.cmd("send 7").unwrap();
    s.run(0.3);
    let sent_7 = s.model.signature();
    assert_ne!(sent_7, before);
    assert!(sent_7.contains("workspace\t7\t0\t0\t"), "{sent_7}");
    s.close(a);
    s.run(0.3);
    assert!(!s.model.signature().contains("workspace\t7\t"));

    // second display added, focused, and removed all change signature
    let one_mon = s.model.signature();
    let ext = Monitor {
        id: 2,
        frame: rect(1440.0, 0.0, 1920.0, 1080.0),
        visible: rect(1440.0, 25.0, 1920.0, 1055.0),
    };
    s.monitors.push(ext);
    s.run(0.2);
    let two_mon = s.model.signature();
    assert_ne!(two_mon, one_mon);
    assert!(two_mon.contains("workspace\t2\t0\t1\t"), "{two_mon}");
    s.cmd("workspace 2").unwrap();
    s.run(0.2);
    let active_ext = s.model.signature();
    assert_ne!(active_ext, two_mon);
    assert!(active_ext.contains("workspace\t2\t1\t1\t"), "{active_ext}");
    s.monitors.pop();
    s.run(0.2);
    let back_one = s.model.signature();
    assert_ne!(back_one, active_ext);
    assert!(back_one.contains("workspace\t2\t0\t0\t"), "{back_one}");
}

#[test]
fn query_json_edge_cases_and_consistency() {
    // 1. Fresh model with no displays and no windows: valid JSON, empty lists, no panic
    let empty = Model::new(cfg());
    let j_empty = empty.json();
    assert_valid_json(&j_empty);
    assert!(j_empty.contains(r#""active_workspace":1,"focused":null,"displays":[]"#), "{j_empty}");
    assert!(j_empty.contains(r#""workspace":1,"active":true,"display":null,"layout":"dwindle","windows":[]"#), "{j_empty}");

    // 2. Two displays (one at negative x), special chars in app & title, -0.0 / -0.4 / -inf / NaN
    let left = Monitor {
        id: 2,
        frame: rect(-1440.0, 0.0, 1440.0, 900.0),
        visible: rect(-1440.0, 25.0, 1440.0, 875.0),
    };
    let mut s = Sim::with_monitors(cfg(), vec![mbp(), left]);
    let a = s.open("App\"\\\x08\x0c\u{0}🚀");
    s.win_mut(a).unwrap().title = "日本語\x1f\x7f\r\n\t\"\\".into();
    s.run(0.4);
    let b = s.open("FloatApp");
    s.run(0.4);
    s.focused = Some(b);
    s.cmd("float").unwrap();
    s.cmd("send 7").unwrap();
    s.run(0.4);

    // nonsense and negative-zero coordinates
    s.model.wins.get_mut(&a).unwrap().bounds = rect(-0.0, -0.4, f64::NEG_INFINITY, f64::NAN);
    let j = s.model.json();
    assert_valid_json(&j);
    assert!(!j.contains("-0"), "unexpected negative zero in JSON:\n{j}");
    assert!(!j.contains("NaN") && !j.contains("inf"), "{j}");
    assert!(j.contains(r#""x":0,"y":0,"w":0,"h":0"#), "{j}");
    assert!(j.contains(r#""x":-1440"#), "{j}");
    assert!(j.contains(r#""app":"App\"\\\u0008\u000c\u0000🚀""#), "{j}");
    assert!(j.contains(r#""workspace":7,"active":false,"display":null"#), "{j}");
    assert!(j.contains(r#""floating":true,"hidden":true"#), "{j}");
    assert!(j.contains(&format!(r#""focused":{a}"#)), "{j}");

    // 3. Invalid arguments to `query` return an error instead of silently dumping text
    assert!(s.cmd("query -j").is_err());
    assert!(s.cmd("query --jsno").is_err());
    assert!(s.cmd("query --json extra").is_err());
    assert_valid_json(&s.cmd("query --json").unwrap());
}

// ------------------------------------------------------------ workspace rules

fn ruled(rules: &str) -> Sim {
    let mut c = cfg();
    let (p, errs) = Config::parse(rules);
    assert!(errs.is_empty(), "{errs:?}");
    c.ws_rules = p.ws_rules;
    Sim::new(c)
}

#[test]
fn workspace_rule_sends_a_new_window_and_follows_it() {
    let mut s = ruled("workspace 3 app ^Slack$\n");
    let k = s.open("kitty");
    s.run(0.3);
    let sl = s.open("Slack");
    s.run(1.0);
    assert_eq!(s.model.wins[&sl].ws, 3);
    assert_eq!(s.model.active_ws(), 3, "not taken there");
    assert_eq!(s.focused, Some(sl));
    assert_eq!(s.frame(sl), s.area(), "tiled alone on 3");
    assert!(s.model.wins[&k].hidden);
    // moved back by hand: the rule doesn't fight it
    s.cmd("send 1 --follow").unwrap();
    s.run(1.0);
    assert_eq!(s.model.wins[&sl].ws, 1);
    assert_eq!(s.model.active_ws(), 1);
    s.check(true);
}

#[test]
fn silent_workspace_rule_keeps_you_where_you_are() {
    let mut s = ruled("workspace 4 silent app ^Music$\n");
    let k = s.open("kitty");
    s.run(0.3);
    let m = s.open("Music"); // the app takes focus, as a launching app does
    s.run(1.5);
    assert_eq!(s.model.wins[&m].ws, 4);
    assert_eq!(s.model.active_ws(), 1, "followed a silent rule");
    assert_eq!(s.focused, Some(k), "focus not given back");
    assert!(s.model.wins[&m].hidden);
    assert_eq!(s.frame(k), s.area());
    // later, going to it by hand (cmd-tab) still works as usual
    s.focused = Some(m);
    s.run(1.0);
    assert_eq!(s.model.active_ws(), 4);
    s.check(true);
}

#[test]
fn workspace_rule_catches_a_late_title_and_leaves_other_windows() {
    let mut s = ruled("workspace 2 silent title Settings$\n");
    let a = s.open("App");
    s.run(0.3);
    let b = s.open("App");
    s.run(0.3);
    assert_eq!(s.model.wins[&b].ws, 1);
    s.win_mut(b).unwrap().title = "App Settings".into();
    s.run(1.0);
    assert_eq!(s.model.wins[&b].ws, 2);
    assert_eq!(s.model.wins[&a].ws, 1);
    assert_eq!(s.model.active_ws(), 1);
    // an old window getting a matching title later is left alone
    s.run(4.0);
    s.win_mut(a).unwrap().title = "Old Settings".into();
    s.run(0.5);
    assert_eq!(s.model.wins[&a].ws, 1);
    s.check(true);
}

#[test]
fn focus_next_and_prev_cycle_tiles_then_floats() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    s.run(0.3);
    let b = s.open("b");
    s.run(0.3);
    let c = s.open("c");
    s.run(0.3);
    s.cmd("float").unwrap(); // c floats
    s.run(0.3);
    s.focused = Some(a);
    s.run(0.3);
    let mut seen = vec![];
    for _ in 0..4 {
        s.cmd("focus next").unwrap();
        s.run(0.3);
        seen.push(s.focused.unwrap());
    }
    assert_eq!(seen, vec![b, c, a, b], "tile order, then the float, wrapping");
    s.cmd("focus prev").unwrap();
    s.run(0.3);
    assert_eq!(s.focused, Some(a));
    s.cmd("focus prev").unwrap();
    s.run(0.3);
    assert_eq!(s.focused, Some(c), "wraps backwards to the float");
    // windows of other workspaces are never picked
    s.cmd("send 2").unwrap();
    s.run(0.5);
    for _ in 0..3 {
        s.cmd("focus next").unwrap();
        s.run(0.3);
        assert_ne!(s.focused, Some(c));
    }
    s.check(true);
}

#[test]
fn workspace_rule_ignores_already_open_pending_startup_windows() {
    let mut s = ruled("workspace 3 app ^Slack$\n");
    // Pass 1 of a fresh startup: existing windows are still resolving (`pending`), `windows` empty.
    let mut snap1 = s.snapshot();
    snap1.pending.push(100);
    let fx = s.model.reconcile(&snap1);
    s.apply(fx);
    // Pass 2: the already-open Slack window finishes resolving (wid 100).
    let existing = s.open("Slack");
    assert_eq!(existing, 100);
    s.run(0.5);
    assert_eq!(s.model.wins[&existing].ws, 1, "already-open window moved by rule");
    assert_eq!(s.model.active_ws(), 1);
    // A genuinely new Slack window opened after startup DOES follow the rule.
    let fresh_sl = s.open("Slack");
    s.run(0.5);
    assert_eq!(s.model.wins[&fresh_sl].ws, 3);
    assert_eq!(s.model.active_ws(), 3);
    s.check(true);
}

#[test]
fn workspace_rule_does_not_unzoom_current_workspace() {
    let mut s = ruled("workspace 4 silent app ^Music$\n");
    let a = s.open("a");
    s.run(0.3);
    let _b = s.open("b");
    s.run(0.3);
    s.focused = Some(a);
    s.run(0.1);
    s.cmd("zoom").unwrap();
    s.run(0.3);
    assert_eq!(s.model.wss[&1].zoomed, Some(a));
    assert_eq!(s.frame(a), s.area());
    // A silent rule opens Music on workspace 4: workspace 1 must stay zoomed.
    let m = s.open("Music");
    s.run(1.0);
    assert_eq!(s.model.wins[&m].ws, 4);
    assert_eq!(s.model.active_ws(), 1);
    assert_eq!(s.focused, Some(a));
    assert_eq!(s.model.wss[&1].zoomed, Some(a), "silent rule un-zoomed current workspace");
    assert_eq!(s.frame(a), s.area());
    s.check(true);
}

#[test]
fn silent_workspace_rule_targeting_other_display_keeps_focus() {
    let ext = Monitor {
        id: 2,
        frame: rect(1440.0, 0.0, 1920.0, 1080.0),
        visible: rect(1440.0, 25.0, 1920.0, 1055.0),
    };
    let mut c = cfg();
    c.ws_rules = Config::parse("workspace 2 silent app ^Music$\n").0.ws_rules;
    let mut s = Sim::with_monitors(c, vec![mbp(), ext]);
    let a = s.open("a");
    s.run(0.3);
    assert_eq!(s.model.shown[&1], 1);
    assert_eq!(s.model.shown[&2], 2);
    // Music opens and takes focus; its silent rule targets workspace 2 (shown on display 2).
    let m = s.open("Music");
    s.run(1.0);
    assert_eq!(s.model.wins[&m].ws, 2);
    assert_eq!(s.model.active_mon, 1, "silent rule stole active monitor");
    assert_eq!(s.model.active_ws(), 1);
    assert_eq!(s.focused, Some(a), "silent rule stole focus to display 2");
    assert_eq!(s.frame(m), s.model.area(2), "Music tiled on display 2");
    // Later clicking Music on display 2 focuses it normally.
    s.focused = Some(m);
    s.run(0.3);
    assert_eq!(s.model.active_mon, 2);
    assert_eq!(s.focused, Some(m));
    s.check(true);
}

#[test]
fn workspace_rule_on_fixed_window_targeting_other_display() {
    let ext = Monitor {
        id: 2,
        frame: rect(1440.0, 0.0, 1920.0, 1080.0),
        visible: rect(1440.0, 25.0, 1920.0, 1055.0),
    };
    let mut c = cfg();
    c.ws_rules = Config::parse("workspace 2 app ^Calculator$\n").0.ws_rules;
    let mut s = Sim::with_monitors(c, vec![mbp(), ext.clone()]);
    let _a = s.open("a");
    s.run(0.3);
    let calc = s.open_with("Calculator", |w| {
        w.kind = Kind::Fixed;
        w.frame = rect(200.0, 200.0, 300.0, 400.0); // opened on display 1
    });
    s.run(0.6);
    assert_eq!(s.model.wins[&calc].ws, 2, "track_free_windows snapped it back to ws 1");
    assert!(s.model.wins[&calc].floating);
    assert!(ext.frame.contains(s.frame(calc).center()), "moved onto display 2: {:?}", s.frame(calc));
    s.check(true);
}

#[test]
fn silent_workspace_rule_focused_while_pending_allows_later_cmd_tab() {
    let mut s = ruled("workspace 4 silent app ^Music$\n");
    let k = s.open("kitty");
    s.run(0.3);
    // Pass 1: Music is still pending while macOS already reports it as focused.
    let mut snap = s.snapshot();
    snap.pending.push(101);
    snap.focused = Some(101);
    let fx = s.model.reconcile(&snap);
    s.apply(fx);
    // Pass 2: Music resolves (wid 101) while still focused.
    let m = s.open("Music");
    assert_eq!(m, 101);
    s.run(1.0);
    assert_eq!(s.model.wins[&m].ws, 4);
    assert_eq!(s.model.active_ws(), 1);
    assert_eq!(s.focused, Some(k));
    // Deliberate Cmd-Tab 1s later must not be blocked by a stale `quiet` entry.
    s.focused = Some(m);
    s.run(1.0);
    assert_eq!(s.model.active_ws(), 4);
    s.check(true);
}

#[test]
fn workspace_rule_rapid_windows_immediate_close_and_manual_roundtrip() {
    let mut s = ruled(
        "workspace 4 silent app ^Music$\n\
         workspace 2 silent title Settings$\n",
    );
    let k = s.open("kitty");
    s.run(0.3);
    // Two matching silent windows open rapidly in the same tick.
    let m1 = s.open("Music");
    let m2 = s.open("Music");
    s.run(1.0);
    assert_eq!(s.model.wins[&m1].ws, 4);
    assert_eq!(s.model.wins[&m2].ws, 4);
    assert_eq!(s.model.active_ws(), 1);
    assert_eq!(s.focused, Some(k));
    // Immediate close of a matching window leaves no crash or stuck focus.
    let m3 = s.open("Music");
    s.tick(0.02);
    s.close(m3);
    s.run(0.5);
    assert_eq!(s.model.active_ws(), 1);
    assert_eq!(s.focused, Some(k));
    // A window moved away and back by hand within 3s must not match a late-title rule.
    let a = s.open("App");
    s.run(0.2);
    s.cmd("send 3 --follow").unwrap();
    s.run(0.2);
    s.cmd("send 1 --follow").unwrap();
    s.run(0.2);
    s.win_mut(a).unwrap().title = "App Settings".into();
    s.run(0.5);
    assert_eq!(s.model.wins[&a].ws, 1, "moved window hijacked by late-title rule");
    s.check(true);
}

#[test]
fn focus_next_prev_edge_cases() {
    // Empty workspace
    let mut s = Sim::new(cfg());
    s.run(0.1);
    s.cmd("focus next").unwrap();
    s.cmd("focus prev").unwrap();
    assert_eq!(s.focused, None);

    // Single window: unfocused -> focuses it; focused -> no-op
    let a = s.open("a");
    s.run(0.3);
    s.focused = None;
    s.run(0.1);
    s.cmd("focus next").unwrap();
    s.run(0.1);
    assert_eq!(s.focused, Some(a));
    s.cmd("focus prev").unwrap();
    s.run(0.1);
    assert_eq!(s.focused, Some(a));

    // Stack layout with tiled + floating windows
    let b = s.open("b");
    s.run(0.2);
    let f = s.open("f");
    s.run(0.2);
    s.cmd("float").unwrap();
    s.run(0.2);
    s.cmd("layout stack").unwrap();
    s.run(0.2);
    s.focused = Some(a);
    s.run(0.1);
    s.cmd("focus next").unwrap();
    s.run(0.1);
    assert_eq!(s.focused, Some(b));
    s.cmd("focus next").unwrap();
    s.run(0.1);
    assert_eq!(s.focused, Some(f));
    s.cmd("focus next").unwrap();
    s.run(0.1);
    assert_eq!(s.focused, Some(a));
    s.cmd("focus prev").unwrap();
    s.run(0.1);
    assert_eq!(s.focused, Some(f));
    s.check(true);

    // Two displays: cycles only windows on the focused display's workspace
    let ext = Monitor {
        id: 2,
        frame: rect(1440.0, 0.0, 1920.0, 1080.0),
        visible: rect(1440.0, 25.0, 1920.0, 1055.0),
    };
    let mut s = Sim::with_monitors(cfg(), vec![mbp(), ext]);
    let w1 = s.open("w1");
    s.run(0.2);
    let w2 = s.open("w2");
    s.run(0.2);
    let w3 = s.open("w3");
    s.run(0.2);
    s.cmd("send 2").unwrap(); // w3 on display 2
    s.run(0.3);
    s.focused = Some(w1);
    s.run(0.1);
    for _ in 0..4 {
        s.cmd("focus next").unwrap();
        s.run(0.1);
        assert_ne!(s.focused, Some(w3), "jumped to other display");
    }
    assert!(s.focused == Some(w1) || s.focused == Some(w2));
    s.check(true);
}

#[test]
fn workspace_rule_leaves_windows_opening_at_the_same_time() {
    let mut s = ruled("workspace 3 app ^Slack$\nworkspace 4 silent app ^Music$\n");
    let a = s.open("kitty");
    s.run(0.3);
    // several apps opening at once (login): each window where it belongs
    let sl = s.open("Slack");
    let k = s.open("kitty");
    let m = s.open("Music");
    s.run(1.5);
    assert_eq!(s.model.wins[&sl].ws, 3);
    assert_eq!(s.model.wins[&m].ws, 4);
    assert_eq!(s.model.wins[&k].ws, 1, "taken along by Slack's rule");
    assert_eq!(s.model.wins[&a].ws, 1);
    assert_eq!(s.model.active_ws(), 3);
    s.check(true);
}

#[test]
fn workspace_rule_fixed_window_hidden_active_and_send_follow_on_other_display() {
    let ext = Monitor {
        id: 2,
        frame: rect(1440.0, 0.0, 1920.0, 1080.0),
        visible: rect(1440.0, 25.0, 1920.0, 1055.0),
    };
    let mut c = cfg();
    c.ws_rules = Config::parse(
        "workspace 3 app ^CalcHidden$\n\
         workspace 2 app ^CalcActive$\n",
    )
    .0
    .ws_rules;
    let mut s = Sim::with_monitors(c, vec![mbp(), ext.clone()]);
    let _a = s.open("a");
    s.run(0.3);
    let b = s.open("b");
    s.run(0.3);
    s.cmd("send 2 --follow").unwrap(); // active_mon = 2, showing ws 2
    s.run(0.3);
    assert_eq!(s.model.active_mon, 2);
    assert_eq!(s.model.active_ws(), 2);

    // 1. Non-silent rule targeting a hidden workspace (ws 3) while active_mon is 2:
    // Fixed window opens on display 1, must move onto display 2 (not snap back to ws 1).
    let c1 = s.open_with("CalcHidden", |w| {
        w.kind = Kind::Fixed;
        w.frame = rect(200.0, 200.0, 300.0, 400.0);
    });
    s.run(0.6);
    assert_eq!(s.model.wins[&c1].ws, 3, "snapped back to display 1's workspace");
    assert_eq!(s.model.shown[&2], 3);
    assert!(ext.frame.contains(s.frame(c1).center()), "not moved onto display 2: {:?}", s.frame(c1));

    // Switch display 2 back to ws 2.
    s.cmd("workspace 2").unwrap();
    s.run(0.3);
    assert_eq!(s.model.active_mon, 2);
    assert_eq!(s.model.active_ws(), 2);

    // 2. Rule targeting the currently active workspace (ws 2 on display 2):
    // Fixed window opens on display 1, must still move onto display 2.
    let c2 = s.open_with("CalcActive", |w| {
        w.kind = Kind::Fixed;
        w.frame = rect(200.0, 200.0, 300.0, 400.0);
    });
    s.run(0.6);
    assert_eq!(s.model.wins[&c2].ws, 2, "snapped to ws 1 despite rule targeting ws 2");
    assert!(ext.frame.contains(s.frame(c2).center()), "not moved onto display 2: {:?}", s.frame(c2));

    // 3. `send <hidden ws> --follow` on a free window currently on display 1 while active_mon is 2.
    let c3 = s.open_with("PlainCalc", |w| {
        w.kind = Kind::Fixed;
        w.frame = rect(200.0, 200.0, 300.0, 400.0);
    });
    s.run(0.5);
    assert_eq!(s.model.wins[&c3].ws, 1); // no rule -> track_free_windows keeps it on display 1
    s.focused = Some(b);
    s.run(0.2);
    assert_eq!(s.model.active_mon, 2);
    let fx = s.model.command(&s.snapshot(), &["send", "4", "--follow"], Some(c3));
    assert!(fx.0.is_ok());
    s.apply(fx.1);
    s.run(0.6);
    assert_eq!(s.model.wins[&c3].ws, 4, "send --follow free window snapped back to ws 1");
    assert!(ext.frame.contains(s.frame(c3).center()), "not moved onto display 2: {:?}", s.frame(c3));
    s.check(true);
}

#[test]
fn workspace_rule_multiple_following_rules_preserve_prev_ws_and_other_display() {
    // Single display: two following rules in one pass must keep prev_ws as the workspace you left.
    let mut s = ruled("workspace 3 app ^Slack$\nworkspace 5 app ^Discord$\n");
    let _k = s.open("kitty");
    s.run(0.3);
    let sl = s.open("Slack");
    let dc = s.open("Discord");
    s.run(1.0);
    assert_eq!(s.model.wins[&sl].ws, 3);
    assert_eq!(s.model.wins[&dc].ws, 5);
    assert_eq!(s.model.active_ws(), 5);
    assert_eq!(s.model.prev_ws, Some(1), "intermediate follow_rule corrupted prev_ws");
    s.cmd("workspace back").unwrap();
    s.run(0.5);
    assert_eq!(s.model.active_ws(), 1);
    s.check(true);

    // Two displays: display 1 shows ws 1 (active), display 2 shows ws 3.
    // Opening Slack (ws 3) and Discord (ws 5) together must not replace ws 3 on display 2 with ws 5.
    let ext = Monitor {
        id: 2,
        frame: rect(1440.0, 0.0, 1920.0, 1080.0),
        visible: rect(1440.0, 25.0, 1920.0, 1055.0),
    };
    let mut c = cfg();
    c.ws_rules = Config::parse("workspace 3 app ^Slack$\nworkspace 5 app ^Discord$\n").0.ws_rules;
    let mut s = Sim::with_monitors(c, vec![mbp(), ext]);
    let a = s.open("a");
    s.run(0.3);
    s.cmd("workspace 2").unwrap(); // active_mon = 2
    s.cmd("workspace 3").unwrap(); // display 2 now shows ws 3
    s.run(0.3);
    s.focused = Some(a);
    s.run(0.2);
    assert_eq!(s.model.active_mon, 1);
    assert_eq!(s.model.shown[&1], 1);
    assert_eq!(s.model.shown[&2], 3);

    let sl = s.open("Slack");
    let dc = s.open("Discord");
    s.run(1.0);
    assert_eq!(s.model.wins[&sl].ws, 3);
    assert_eq!(s.model.wins[&dc].ws, 5);
    assert_eq!(s.model.shown[&2], 3, "display 2's ws 3 was clobbered by Discord's rule");
    assert_eq!(s.model.shown[&1], 5, "Discord should show on active display 1");
    assert_eq!(s.focused, Some(dc));
    s.check(true);
}

#[test]
fn workspace_rule_silent_and_following_same_pass_on_two_displays() {
    let ext = Monitor {
        id: 2,
        frame: rect(1440.0, 0.0, 1920.0, 1080.0),
        visible: rect(1440.0, 25.0, 1920.0, 1055.0),
    };
    let mut c = cfg();
    c.ws_rules = Config::parse(
        "workspace 2 app ^Slack$\n\
         workspace 4 silent app ^Music$\n",
    )
    .0
    .ws_rules;
    let mut s = Sim::with_monitors(c, vec![mbp(), ext]);
    let a = s.open("a");
    s.run(0.3);
    assert_eq!(s.model.active_mon, 1);
    assert_eq!(s.model.shown[&1], 1);
    assert_eq!(s.model.shown[&2], 2);

    // Same pass: Slack (following -> ws 2 on display 2) and Music (silent -> ws 4),
    // with macOS focusing Music last. Music's quiet handling must not clobber Slack's focus.
    let sl = s.open("Slack");
    let m = s.open("Music");
    assert_eq!(s.focused, Some(m));
    s.run(1.0);
    assert_eq!(s.model.wins[&sl].ws, 2);
    assert_eq!(s.model.wins[&m].ws, 4);
    assert_eq!(s.model.active_mon, 2, "silent rule pulled active_mon back to display 1");
    assert_eq!(s.focused, Some(sl), "silent rule clobbered following rule's focus");
    assert_ne!(s.focused, Some(a));
    s.check(true);
}

/// A zoomed window already in place is raised when it's zoomed, not on every pass: after a
/// config reload or a restart nothing needs sending, so nothing needs raising either.
#[test]
fn zoomed_window_in_place_is_not_raised_again_and_again() {
    let raises = |s: &mut Sim, w: Wid| {
        (0..50)
            .map(|_| {
                s.advance(0.02);
                let snap = s.snapshot();
                let fx = s.model.reconcile(&snap);
                let n = fx
                    .iter()
                    .filter(|e| matches!(e, Effect::Raise { wid, .. } if *wid == w))
                    .count();
                s.apply(fx);
                n
            })
            .sum::<usize>()
    };
    let mut s = Sim::new(Config::default());
    s.open("kitty");
    let b = s.open("Safari");
    s.run(0.5);
    s.cmd("zoom").unwrap();
    s.run(1.0);
    assert_eq!(raises(&mut s, b), 0, "settled");
    // the config is saved
    s.model.set_config(Config::default());
    assert_eq!(raises(&mut s, b), 0, "after a reload");
    // tessel restarts
    let saved = s.model.serialize();
    s.model = Model::new(Config::default());
    s.model.load(&saved);
    assert_eq!(raises(&mut s, b), 0, "after a restart");
    assert_eq!(s.frame(b), s.area(), "still zoomed");
}

/// After a reboot macOS hands out the same window ids to other windows: they must not
/// inherit the old ones' workspaces. Layouts and the workspace shown are kept.
#[test]
fn window_ids_from_another_login_mean_nothing() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    let b = s.open("b");
    s.run(0.3);
    s.cmd("float").unwrap();
    s.cmd("send 3").unwrap();
    s.cmd("workspace 2").unwrap();
    s.cmd("layout stack").unwrap();
    s.run(0.5);
    let saved = s.model.serialize();
    // the same ids, all other windows
    for w in &mut s.wins {
        w.frame = rect(200.0, 200.0, 600.0, 400.0);
    }
    s.model = Model::new(cfg());
    s.model.load(&saved);
    s.model.forget_windows();
    s.run(1.0);
    assert_eq!(s.model.active_ws(), 2);
    assert_eq!(s.model.wss[&2].layout.name(), "stack");
    for w in [a, b] {
        assert_eq!(s.model.wins[&w].ws, 2, "opens where you are");
        assert!(!s.model.wins[&w].floating);
    }
    assert!(s.model.float_override.is_empty());
    s.check(true);
}

/// macOS often reports a new window as focused a moment before the window itself can be
/// looked up. It still counts as the last one used: the next window splits it.
#[test]
fn window_focused_before_it_is_known_is_split_next() {
    let mut s = Sim::new(cfg());
    let a = s.open("a");
    s.run(0.2);
    let b = s.open("b");
    // focus is seen first, the window a few passes later
    let hidden = s.wins.remove(0);
    s.run(0.06);
    s.wins.insert(0, hidden);
    s.run(0.2);
    let c = s.open("c");
    s.run(0.5);
    let area = s.area();
    assert!(s.frame(a).h > area.h * 0.9, "a keeps its half");
    assert_eq!(s.frame(b).x, s.frame(c).x, "c shares b's half");
    s.check(true);
}

/// Opening an app right after a workspace switch: macOS first focuses the app's window on
/// a hidden workspace, which tessel undoes. The new window must get focus all the same.
#[test]
fn window_opened_right_after_a_switch_is_focused() {
    for other_window_here in [false, true] {
        let mut s = Sim::new(cfg());
        let old = s.open("TextEdit"); // workspace 1
        s.run(0.2);
        s.cmd("workspace 2").unwrap();
        s.run(1.0);
        if other_window_here {
            s.open("kitty");
            s.run(1.0);
            s.cmd("workspace 1").unwrap();
            s.run(1.0);
            s.cmd("workspace 2").unwrap();
        } else {
            s.cmd("workspace 1").unwrap();
            s.run(1.0);
            s.cmd("workspace 2").unwrap();
        }
        s.run(0.3);
        s.focused = Some(old);
        s.run(0.1);
        assert_ne!(s.focused, Some(old), "the stray focus is undone");
        let undone = s.focused;
        let new = s.open("TextEdit");
        s.focused = undone; // its app is no longer in front
        s.run(0.5);
        assert_eq!(s.focused, Some(new), "other window: {other_window_here}");
        assert_eq!(s.model.active_ws(), 2);
        s.check(true);
        // much later, a window the app opens by itself doesn't take focus
        s.focused = undone;
        s.run(3.0);
        s.open("TextEdit");
        s.focused = undone;
        s.run(0.5);
        assert_eq!(s.focused, undone, "opened in the background");
    }
}
