//! The window manager's brain: a pure state machine. The platform hands it a snapshot of
//! the world (windows with their real frames, displays, focus, mouse); it answers with
//! effects (set this frame, focus that window). No OS calls here, so every behaviour is
//! testable against a simulated window server (see sim.rs).
//!
//! Workspaces are virtual (Hyprland / AeroSpace style): all windows live on one macOS
//! desktop, and the windows of workspaces that aren't shown are parked in a screen corner.
//!
//! Self-healing: every pass compares each window's real frame with where it should be.
//! A frame that didn't land is sent again; an app that refuses to shrink below a size
//! teaches us its minimum size, and the layout gives it that much room instead of letting
//! it overlap a neighbour.
use crate::config::{Config, Corner, LayoutKind};
use crate::geom::{neighbor, rect, Dir, Point, Rect};
use crate::layout::{Tree, Wid};
use std::collections::{BTreeMap, HashMap, HashSet};

/// After sending a frame, wait this long before judging where the window ended up.
pub const SETTLE: f64 = 0.12;
/// A window's frame must be unchanged this long before it is judged.
pub const STABLE: f64 = 0.06;
/// After tessel moves focus or switches workspace, focus changes it didn't ask for don't
/// make it follow to another workspace for this long.
pub const SUPPRESS: f64 = 0.8;
/// An app whose focus was undone in that time gets it after all for a window it opens
/// within this long.
pub const PUSHED_BACK: f64 = 2.0;
/// Focus jumped to a window of a hidden workspace while a window here had it: wait this
/// long before following. If the window that had focus is gone by then, it was closed and
/// macOS merely picked another window (maybe the app's, on another workspace): stay.
pub const FOLLOW_DELAY: f64 = 0.35;
/// Focus landing on a hidden workspace this soon after a window on a shown workspace
/// closed (or `close` was asked) is macOS picking a window, not the user: don't follow.
/// (Pressing a close button activates the window's app, which may focus its main window
/// elsewhere, sometimes after a moment with no focused window at all.)
pub const CLOSE_GRACE: f64 = 0.6;

/// `b` lies inside `t` (half a point of slack) and no side is more than `short` inside.
fn inside_within(b: &Rect, t: &Rect, short: f64) -> bool {
    b.x >= t.x - 0.5
        && b.y >= t.y - 0.5
        && b.max_x() <= t.max_x() + 0.5
        && b.max_y() <= t.max_y() + 0.5
        && b.x <= t.x + short
        && b.y <= t.y + short
        && b.max_x() >= t.max_x() - short
        && b.max_y() >= t.max_y() - short
}
/// Re-sending a frame to a window that keeps moving away: at most this many times per
/// RETRY_WINDOW, then leave it alone for GIVE_UP seconds.
pub const RETRY_BUDGET: u32 = 4;
pub const RETRY_WINDOW: f64 = 3.0;
pub const GIVE_UP: f64 = 10.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub id: u32,
    /// Whole display.
    pub frame: Rect,
    /// Without menu bar and Dock.
    pub visible: Rect,
}

/// What a window is by nature: a normal resizable window tiles, everything else floats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A resizable standard window.
    Tile,
    /// Dialogs, panels: float unless the user tiles them.
    Float,
    /// Can't be resized (Calculator, About boxes): always floats, since it could never
    /// fill a tile.
    Fixed,
}

#[derive(Clone, Debug)]
pub struct WinInfo {
    pub wid: Wid,
    pub pid: i32,
    pub app: String,
    pub title: String,
    pub bounds: Rect,
    pub kind: Kind,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub now: f64,
    /// First one is the main display.
    pub monitors: Vec<Monitor>,
    /// Resolved windows on the active macOS desktop(s), front to back.
    pub windows: Vec<WinInfo>,
    /// Windows on screen whose details are still being looked up: not gone.
    pub pending: Vec<Wid>,
    /// Focused window of the frontmost app.
    pub focused: Option<Wid>,
    /// A mouse button is held (or a modifier drag is in progress).
    pub mouse_down: bool,
    pub mouse: Point,
    /// The active macOS desktop changed since the last snapshot.
    pub native_space_changed: bool,
    /// Windows with a frame change still queued or being applied (judged once it lands).
    pub in_flight: Vec<Wid>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Move (and with `resize`, size) a window.
    Frame {
        wid: Wid,
        pid: i32,
        rect: Rect,
        resize: bool,
    },
    /// Make the window key, its app frontmost, and raise it.
    Focus {
        wid: Wid,
        pid: i32,
    },
    /// Focus follows mouse: key window without raising.
    FocusNoRaise {
        wid: Wid,
        pid: i32,
    },
    Raise {
        wid: Wid,
        pid: i32,
    },
    /// Bring a window of another app in front of `over` (a raise alone only reorders an
    /// app's own windows), then give keyboard focus back to `back` without raising it.
    Lift {
        wid: Wid,
        pid: i32,
        over: Wid,
        back: Option<(Wid, i32)>,
    },
    Close {
        wid: Wid,
        pid: i32,
    },
    /// Empty workspace shown: move keyboard focus away from the hidden windows.
    FocusNothing,
    /// Run a shell command (workspace change hook).
    Hook(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalKind {
    /// Its tile on a shown workspace.
    Tile,
    /// Parked in a corner (workspace not shown). Only the position matters.
    Hide,
    /// One-off placement of a free window (shown again, floated, resized); dropped once
    /// it landed, so the user can move the window freely afterwards.
    Restore,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Goal {
    pub kind: GoalKind,
    pub rect: Rect,
}

#[derive(Clone, Debug)]
pub struct Win {
    pub pid: i32,
    pub app: String,
    pub title: String,
    pub kind: Kind,
    pub ws: usize,
    pub floating: bool,
    /// Frame of a free window while it was shown (restored when its workspace comes back).
    pub float_frame: Option<Rect>,
    /// Frame before `zoom` maximised a floating window.
    pub unzoomed: Option<Rect>,
    /// Parked in a corner (or about to be).
    pub hidden: bool,
    /// Learned minimum size (the app refused to go smaller).
    pub min: (f64, f64),
    pub bounds: Rect,
    pub first_seen: f64,
    pub goal: Option<Goal>,
    /// Last frame sent and when (or when it finished landing, if that was later).
    pub sent: Option<(Rect, f64)>,
    /// Frame before that send.
    pub pre_send: Rect,
    /// Where it settled for the current goal when that wasn't exactly the goal
    /// (size increments, clamping): not fought.
    pub accepted: Option<Rect>,
    pub last_bounds: Rect,
    pub stable_since: f64,
    pub retries: u32,
    pub retry_since: f64,
    pub gave_up_until: f64,
}

#[derive(Clone, Debug)]
pub struct Workspace {
    pub tree: Tree,
    pub floats: Vec<Wid>,
    pub layout: LayoutKind,
    pub zoomed: Option<Wid>,
    /// Most recently focused first.
    pub mru: Vec<Wid>,
    /// Display it was last shown on.
    pub monitor: Option<u32>,
}

impl Workspace {
    fn new(layout: LayoutKind) -> Workspace {
        Workspace {
            tree: Tree::default(),
            floats: vec![],
            layout,
            zoomed: None,
            mru: vec![],
            monitor: None,
        }
    }
    fn forget(&mut self, w: Wid) {
        self.tree.remove(w);
        self.floats.retain(|&x| x != w);
        self.mru.retain(|&x| x != w);
        if self.zoomed == Some(w) {
            self.zoomed = None;
        }
    }
}

/// Saved per window across restarts: workspace, floating, floating frame.
#[derive(Clone, Debug)]
struct Restore {
    ws: usize,
    floating: bool,
    frame: Option<Rect>,
}

pub struct Model {
    pub cfg: Config,
    pub wins: HashMap<Wid, Win>,
    pub wss: BTreeMap<usize, Workspace>,
    /// Display id -> workspace shown on it.
    pub shown: BTreeMap<u32, usize>,
    pub active_mon: u32,
    pub monitors: Vec<Monitor>,
    pub observed_focus: Option<Wid>,
    pub suppress_until: f64,
    /// Focus re-asserted during the current suppression (only once, never a loop).
    reasserted: bool,
    /// An app whose focus was just undone that way, and until when a new window of it
    /// still gets focus: opening that window is why the app came to the front.
    pushed_back: Option<(i32, f64)>,
    /// Window tessel last focused on purpose (or None for "nothing").
    pub intended_focus: Option<Wid>,
    /// Deferred follow (see FOLLOW_DELAY): (window focused on a hidden workspace, the
    /// window that had focus before, its workspace, decide by).
    follow: Option<(Wid, Option<Wid>, usize, f64)>,
    /// When a window on a shown workspace last closed (or was asked to).
    last_close: f64,
    /// New windows not yet matched by a workspace rule: the workspace they opened on
    /// (a title set just after opening still gets the rule).
    fresh: HashMap<Wid, usize>,
    /// Windows a `silent` workspace rule sent away (until when): their app taking focus
    /// doesn't take you to them.
    quiet: HashMap<Wid, f64>,
    /// New window a (not silent) workspace rule placed this pass: you go to it after.
    follow_rule: Option<Wid>,
    /// Windows already open on the first snapshot while their details were still pending:
    /// adopted as existing windows, not treated as newly opened for workspace rules.
    adopting: HashSet<Wid>,
    /// `close` asked of these windows (when): a follow decision waits until they're gone.
    closing: HashMap<Wid, f64>,
    /// `float` toggles: true = float, false = tile (beats rules and window kind).
    pub float_override: HashMap<Wid, bool>,
    /// Windows that left with a macOS desktop switch: their workspace, for when they return.
    departed: HashMap<Wid, usize>,
    restore: HashMap<Wid, Restore>,
    restore_until: Option<f64>,
    mouse_was_down: bool,
    pub prev_ws: Option<usize>,
    effects: Vec<Effect>,
    focus_effect: Option<Effect>,
    /// Windows front to back, from the last snapshot.
    zorder: Vec<Wid>,
    /// Floating windows raised back above tiles: (last raise, raises in a row). An app
    /// that won't stay raised is left alone for a while instead of being fought.
    float_raises: HashMap<Wid, (f64, u32)>,
    pub now: f64,
    started: bool,
    last_active_ws: Option<usize>,
    /// Lines for the log (the platform prints them).
    pub log: Vec<String>,
}

/// `r`'s size (at most the area's), centred in `area`.
fn min_size(wins: &HashMap<Wid, Win>, w: Wid) -> (f64, f64) {
    wins.get(&w).map_or((0.0, 0.0), |x| x.min)
}

fn centred(r: Rect, area: Rect) -> Rect {
    let (w, h) = (r.w.min(area.w), r.h.min(area.h));
    rect(
        (area.x + (area.w - w) / 2.0).round(),
        (area.y + (area.h - h) / 2.0).round(),
        w,
        h,
    )
}

fn mostly_offscreen(b: &Rect, monitors: &[Monitor]) -> bool {
    let area = b.w.max(1.0) * b.h.max(1.0);
    let seen: f64 = monitors.iter().map(|m| b.overlap_area(&m.frame)).sum();
    seen < area * 0.1 || seen < 40.0 * 40.0
}

impl Model {
    pub fn new(cfg: Config) -> Model {
        Model {
            cfg,
            wins: HashMap::new(),
            wss: BTreeMap::new(),
            shown: BTreeMap::new(),
            active_mon: 0,
            monitors: vec![],
            observed_focus: None,
            suppress_until: 0.0,
            reasserted: false,
            pushed_back: None,
            intended_focus: None,
            follow: None,
            fresh: HashMap::new(),
            quiet: HashMap::new(),
            follow_rule: None,
            adopting: HashSet::new(),
            last_close: f64::MIN,
            closing: HashMap::new(),
            float_override: HashMap::new(),
            departed: HashMap::new(),
            restore: HashMap::new(),
            restore_until: None,
            mouse_was_down: false,
            prev_ws: None,
            effects: vec![],
            focus_effect: None,
            zorder: vec![],
            float_raises: HashMap::new(),
            now: 0.0,
            started: false,
            last_active_ws: None,
            log: vec![],
        }
    }

    // ------------------------------------------------------------------ helpers

    fn ws_mut(&mut self, n: usize) -> &mut Workspace {
        let layout = self.cfg.initial_layout(n);
        self.wss.entry(n).or_insert_with(|| Workspace::new(layout))
    }

    pub fn active_ws(&self) -> usize {
        self.shown
            .get(&self.active_mon)
            .copied()
            .or_else(|| self.shown.values().next().copied())
            .unwrap_or(1)
    }

    fn monitor_showing(&self, ws: usize) -> Option<u32> {
        self.shown.iter().find(|(_, &w)| w == ws).map(|(&m, _)| m)
    }

    fn monitor(&self, id: u32) -> Option<&Monitor> {
        self.monitors.iter().find(|m| m.id == id)
    }

    fn main_monitor(&self) -> Monitor {
        self.monitors.first().cloned().unwrap_or(Monitor {
            id: 0,
            frame: rect(0.0, 0.0, 1440.0, 900.0),
            visible: rect(0.0, 25.0, 1440.0, 875.0),
        })
    }

    /// Tiling area of a display: visible frame minus padding.
    pub fn area(&self, mon: u32) -> Rect {
        let m = self
            .monitor(mon)
            .cloned()
            .unwrap_or_else(|| self.main_monitor());
        let [t, b, l, r] = self.cfg.padding;
        m.visible.inset(t, b, l, r)
    }

    fn monitor_at(&self, p: Point) -> Option<u32> {
        self.monitors
            .iter()
            .find(|m| m.frame.contains(p))
            .map(|m| m.id)
    }

    /// Display whose frame is nearest to the rect's centre.
    fn nearest_monitor(&self, r: &Rect) -> u32 {
        let c = r.center();
        self.monitors
            .iter()
            .min_by(|a, b| {
                let d = |m: &Monitor| {
                    let dx = (m.frame.x - c.x).max(c.x - m.frame.max_x()).max(0.0);
                    let dy = (m.frame.y - c.y).max(c.y - m.frame.max_y()).max(0.0);
                    dx * dx + dy * dy
                };
                d(a).total_cmp(&d(b))
            })
            .map(|m| m.id)
            .unwrap_or(self.active_mon)
    }

    fn touch_mru(&mut self, ws: usize, w: Wid) {
        let st = self.ws_mut(ws);
        st.mru.retain(|&x| x != w);
        st.mru.insert(0, w);
        st.mru.truncate(64);
    }

    /// Is the window positioned by the layout (tiled, on a dwindle/stack workspace)?
    fn is_laid_out(&self, w: Wid) -> bool {
        let Some(win) = self.wins.get(&w) else {
            return false;
        };
        !win.floating
            && self
                .wss
                .get(&win.ws)
                .is_some_and(|s| s.layout != LayoutKind::Float)
    }

    /// The window commands act on: the focused one, if it is on a shown workspace.
    pub fn focused(&self) -> Option<Wid> {
        let w = self.observed_focus?;
        let win = self.wins.get(&w)?;
        self.monitor_showing(win.ws).map(|_| w)
    }

    /// Most recently focused window of a workspace that still exists.
    fn ws_focus_candidate(&self, ws: usize) -> Option<Wid> {
        let st = self.wss.get(&ws)?;
        st.mru
            .iter()
            .copied()
            .find(|w| self.wins.get(w).is_some_and(|x| x.ws == ws))
            .or_else(|| {
                st.tree
                    .leaves()
                    .into_iter()
                    .find(|w| self.wins.contains_key(w))
            })
            .or_else(|| {
                st.floats
                    .iter()
                    .copied()
                    .find(|w| self.wins.contains_key(w))
            })
    }

    fn focus_window(&mut self, w: Wid) {
        let Some(win) = self.wins.get(&w) else { return };
        self.focus_effect = Some(Effect::Focus {
            wid: w,
            pid: win.pid,
        });
        self.intended_focus = Some(w);
        self.suppress_until = self.now + SUPPRESS;
        self.reasserted = false;
        let ws = win.ws;
        if let Some(m) = self.monitor_showing(ws) {
            self.active_mon = m;
        }
        self.touch_mru(ws, w);
    }

    /// Focus the best window of the active workspace, or nothing if it is empty.
    fn focus_active_ws(&mut self) {
        match self.ws_focus_candidate(self.active_ws()) {
            Some(w) => self.focus_window(w),
            None => {
                self.focus_effect = Some(Effect::FocusNothing);
                self.intended_focus = None;
                self.suppress_until = self.now + SUPPRESS;
                self.reasserted = false;
            }
        }
    }

    // ------------------------------------------------------------------ displays

    fn sync_monitors(&mut self, monitors: &[Monitor]) {
        if monitors.is_empty() {
            return; // transient (display reconfiguring): keep what we had
        }
        self.monitors = monitors.to_vec();
        let ids: HashSet<u32> = monitors.iter().map(|m| m.id).collect();
        self.shown.retain(|m, _| ids.contains(m));
        for m in monitors {
            if self.shown.contains_key(&m.id) {
                continue;
            }
            // the workspace last shown here, else the lowest one not shown anywhere
            let taken: HashSet<usize> = self.shown.values().copied().collect();
            let prefer = self
                .wss
                .iter()
                .find(|(n, s)| s.monitor == Some(m.id) && !taken.contains(n))
                .map(|(&n, _)| n);
            let ws = prefer.unwrap_or_else(|| (1..).find(|n| !taken.contains(n)).unwrap());
            self.shown.insert(m.id, ws);
            self.ws_mut(ws).monitor = Some(m.id);
        }
        if !ids.contains(&self.active_mon) {
            self.active_mon = monitors[0].id;
        }
    }

    // ------------------------------------------------------------------ windows

    fn add_window(&mut self, info: &WinInfo) {
        let restored = self.restore.remove(&info.wid);
        let adopting = self.adopting.remove(&info.wid);
        let is_new = self.started && restored.is_none() && !adopting;
        let mut ruled: Option<(usize, bool)> = None;
        let mut rule_matched = false;
        let ws = if let Some(r) = &restored {
            r.ws
        } else if let Some(ws) = self.departed.remove(&info.wid) {
            ws
        } else if !self.started || adopting {
            // adopting existing windows: the workspace shown where the window is
            let m = self.nearest_monitor(&info.bounds);
            self.shown
                .get(&m)
                .copied()
                .unwrap_or_else(|| self.active_ws())
        } else {
            let active = self.active_ws();
            if let Some(r) = self.cfg.ws_rule(&info.app, &info.title) {
                rule_matched = true;
                if r.ws != active {
                    ruled = Some((r.ws, r.silent));
                }
                r.ws
            } else {
                self.fresh.insert(info.wid, active);
                active
            }
        };
        let floating = info.kind == Kind::Fixed
            || match self.float_override.get(&info.wid) {
                Some(&f) => f,
                None => match &restored {
                    Some(r) => r.floating,
                    None => info.kind != Kind::Tile || self.cfg.floats(&info.app, &info.title),
                },
            };
        let offscreen = mostly_offscreen(&info.bounds, &self.monitors);
        let float_frame = restored
            .as_ref()
            .and_then(|r| r.frame)
            .or((!offscreen).then_some(info.bounds));
        let win = Win {
            pid: info.pid,
            app: info.app.clone(),
            title: info.title.clone(),
            kind: info.kind,
            ws,
            floating,
            float_frame,
            unzoomed: None,
            // a window in a corner (left there by an earlier run) is brought back
            hidden: offscreen,
            min: (0.0, 0.0),
            bounds: info.bounds,
            first_seen: self.now,
            goal: None,
            sent: None,
            pre_send: info.bounds,
            accepted: None,
            last_bounds: info.bounds,
            stable_since: self.now,
            retries: 0,
            retry_since: self.now,
            gave_up_until: 0.0,
        };
        self.wins.insert(info.wid, win);
        self.place(info.wid);
        if rule_matched {
            self.place_free_on_shown_monitor(info.wid, ws);
        }
        if let Some((target_ws, silent)) = ruled {
            self.log.push(format!(
                "window {} ({}): workspace rule, to workspace {target_ws}",
                info.wid, info.app
            ));
            let was_focused =
                self.observed_focus == Some(info.wid) || self.intended_focus == Some(info.wid);
            if !silent {
                // taking you there waits until every window opening now is placed: the
                // others belong where you were (see ingest)
                self.follow_rule = Some(info.wid);
            } else if was_focused {
                self.focus_active_ws();
            } else {
                self.quiet.insert(info.wid, self.now + 3.0);
            }
        } else if is_new {
            if self.observed_focus == Some(info.wid) {
                // focus was reported before the window was known: handle_focus won't see a
                // change any more, so note here that it's the last one used
                self.touch_mru(ws, info.wid);
            } else if self
                .pushed_back
                .is_some_and(|(pid, until)| pid == info.pid && self.now < until)
                && self.monitor_showing(ws).is_some()
            {
                self.pushed_back = None;
                self.focus_window(info.wid);
            }
        }
    }

    /// `workspace <n> [silent] app/title`: a new window that matches goes to workspace n,
    /// and you with it unless the rule is silent. Once per window, while it's new.
    fn apply_ws_rule(&mut self, w: Wid) {
        let Some(&opened_on) = self.fresh.get(&w) else {
            return;
        };
        let Some(win) = self.wins.get(&w) else {
            self.fresh.remove(&w);
            return;
        };
        if win.ws != opened_on || self.now - win.first_seen > 3.0 {
            self.fresh.remove(&w); // moved by hand meanwhile, or not new any more
            return;
        }
        let Some((ws, silent)) = self
            .cfg
            .ws_rule(&win.app, &win.title)
            .map(|r| (r.ws, r.silent))
        else {
            return;
        };
        self.fresh.remove(&w);
        if ws == win.ws {
            return;
        }
        self.log.push(format!("window {w} ({}): workspace rule, to workspace {ws}", win.app));
        let was_focused = self.observed_focus == Some(w) || self.intended_focus == Some(w);
        if silent && !was_focused {
            self.quiet.insert(w, self.now + 3.0);
        }
        self.cmd_send(w, ws, !silent);
    }

    /// Put a known window into its workspace's structures (tree or floats).
    fn place(&mut self, w: Wid) {
        let (ws, floating) = {
            let win = &self.wins[&w];
            (win.ws, win.floating)
        };
        let ratio = self.cfg.split_ratio;
        let anchor = self.ws_focus_candidate_tiled(ws, w);
        let st = self.ws_mut(ws);
        if floating {
            st.tree.remove(w);
            if !st.floats.contains(&w) {
                st.floats.push(w);
            }
        } else {
            st.floats.retain(|&x| x != w);
            if !st.tree.contains(w) {
                st.tree.insert(w, anchor, ratio);
                st.zoomed = None; // a new tile un-fullscreens, like Hyprland
            }
        }
    }

    /// Tile a new window should split: the workspace's most recently focused tile.
    fn ws_focus_candidate_tiled(&self, ws: usize, except: Wid) -> Option<Wid> {
        let st = self.wss.get(&ws)?;
        st.mru
            .iter()
            .copied()
            .find(|&w| w != except && st.tree.contains(w) && self.wins.contains_key(&w))
    }

    fn remove_window(&mut self, w: Wid, native_space_changed: bool) {
        let Some(win) = self.wins.remove(&w) else {
            return;
        };
        if let Some(st) = self.wss.get_mut(&win.ws) {
            st.forget(w);
        }
        if !native_space_changed && self.monitor_showing(win.ws).is_some() {
            self.last_close = self.now;
        }
        if native_space_changed {
            self.departed.insert(w, win.ws);
        } else {
            self.float_override.remove(&w);
        }
        if self.observed_focus == Some(w) || self.intended_focus == Some(w) {
            // macOS will focus some other window of the app, maybe on a hidden workspace:
            // don't follow it there; focus this workspace's next window instead (Hyprland)
            if self.observed_focus == Some(w) {
                self.observed_focus = None;
            }
            if self.intended_focus == Some(w) {
                self.intended_focus = None;
            }
            if !native_space_changed {
                if let Some(mon) = self.monitor_showing(win.ws) {
                    self.active_mon = mon;
                    self.focus_active_ws();
                }
            }
        }
    }

    // ------------------------------------------------------------------ passes

    /// Take in a snapshot: windows that came and went, focus, drops.
    fn ingest(&mut self, s: &Snapshot) {
        self.now = s.now;
        self.zorder.clear();
        self.zorder.extend(s.windows.iter().map(|w| w.wid));
        self.sync_monitors(&s.monitors);
        let present: HashSet<Wid> = s.windows.iter().map(|w| w.wid).collect();
        let pending: HashSet<Wid> = s.pending.iter().copied().collect();
        let gone: Vec<Wid> = self
            .wins
            .keys()
            .copied()
            .filter(|w| !present.contains(w) && !pending.contains(w))
            .collect();
        for w in gone {
            self.remove_window(w, s.native_space_changed);
        }
        let mut late_titles = vec![];
        // back to front: the oldest window becomes the first tile when adopting
        for info in s.windows.iter().rev() {
            match self.wins.get_mut(&info.wid) {
                Some(win) => {
                    win.bounds = info.bounds;
                    win.app.clone_from(&info.app);
                    if win.title != info.title {
                        win.title.clone_from(&info.title);
                        if self.fresh.contains_key(&info.wid) {
                            late_titles.push(info.wid);
                        }
                        // apps often set the real title just after opening the window: title
                        // rules get a few seconds to catch it
                        let young = self.now - win.first_seen < 3.0;
                        if young
                            && !self.float_override.contains_key(&info.wid)
                            && win.kind == Kind::Tile
                        {
                            let f = self.cfg.floats(&info.app, &info.title);
                            if f != win.floating {
                                win.floating = f;
                                self.place(info.wid);
                            }
                        }
                    }
                }
                None => self.add_window(info),
            }
        }
        // a rule that takes you along, once every new window is in place
        if let Some(w) = self.follow_rule.take() {
            if let Some(ws) = self.wins.get(&w).map(|x| x.ws) {
                self.go_to_ws(ws);
                self.place_free_on_shown_monitor(w, ws);
                self.focus_window(w);
            }
        }
        for w in late_titles {
            self.apply_ws_rule(w);
        }
        let (now, wins) = (self.now, &self.wins);
        self.fresh
            .retain(|w, _| wins.get(w).is_some_and(|x| now - x.first_seen <= 3.0));
        self.quiet.retain(|w, until| now < *until && wins.contains_key(w));
        // tree leaves must be known tiled windows of that workspace (a restored tree can
        // name windows that are gone or float now); pending ones keep their place
        let wins = &self.wins;
        for (&n, st) in self.wss.iter_mut() {
            for leaf in st.tree.leaves() {
                let ok = wins.get(&leaf).is_some_and(|w| w.ws == n && !w.floating);
                if !ok && !pending.contains(&leaf) {
                    st.tree.remove(leaf);
                }
            }
            st.floats
                .retain(|w| wins.get(w).is_some_and(|x| x.ws == n && x.floating));
            st.mru
                .retain(|w| wins.get(w).is_some_and(|x| x.ws == n) || pending.contains(w));
            if st.zoomed.is_some_and(|z| !st.tree.contains(z)) {
                st.zoomed = None;
            }
        }
        if !self.started {
            self.adopting.extend(s.pending.iter().copied());
        }
        // drop restore/adopting entries for windows that never showed up (after a grace period,
        // so transient NotFound backoffs during startup don't wipe saved workspaces or trigger rules)
        if (!self.restore.is_empty() || !self.adopting.is_empty()) && self.now > 0.0 {
            let until = *self.restore_until.get_or_insert(self.now + 10.0);
            if self.started && self.now >= until && s.pending.is_empty() {
                self.restore.clear();
                self.adopting.clear();
                let (wins, departed) = (&self.wins, &self.departed);
                self.float_override
                    .retain(|w, _| wins.contains_key(w) || departed.contains_key(w));
            }
        }
        self.started = true;
        // a frame still being applied: its settle time counts from when it lands
        for w in &s.in_flight {
            if let Some(win) = self.wins.get_mut(w) {
                if let Some((r, _)) = win.sent {
                    win.sent = Some((r, self.now));
                }
            }
        }
        self.handle_focus(s.focused);
        self.decide_follow();
        let released = self.mouse_was_down && !s.mouse_down;
        self.mouse_was_down = s.mouse_down;
        if released {
            self.handle_drop(s.mouse);
        }
        if !s.mouse_down {
            self.track_free_windows();
        }
    }

    fn handle_focus(&mut self, f: Option<Wid>) {
        if f == self.observed_focus {
            return;
        }
        let prev = self.observed_focus;
        self.observed_focus = f;
        self.follow = None;
        let Some(w) = f else { return };
        let Some(ws) = self.wins.get(&w).map(|x| x.ws) else {
            return;
        };
        if self.quiet.remove(&w).is_some() {
            // a silent workspace rule sent it away: its app activating doesn't take you
            if self.focus_effect.is_some() {
                return;
            }
            match prev.filter(|p| {
                self.wins
                    .get(p)
                    .is_some_and(|x| self.monitor_showing(x.ws).is_some())
            }) {
                Some(p) => self.focus_window(p),
                None => self.focus_active_ws(),
            }
            return;
        }
        if let Some(m) = self.monitor_showing(ws) {
            self.active_mon = m;
            self.touch_mru(ws, w);
            return;
        }
        // focus landed on a window of a hidden workspace
        if self.now < self.suppress_until && self.intended_focus != Some(w) {
            // a side effect of our own switch/close (macOS picked some window of the
            // app): put focus back where it belongs, once
            if !self.reasserted {
                self.reasserted = true;
                self.pushed_back = Some((self.wins[&w].pid, self.now + PUSHED_BACK));
                match self.intended_focus.filter(|i| self.wins.contains_key(i)) {
                    Some(i) => {
                        let pid = self.wins[&i].pid;
                        self.focus_effect = Some(Effect::Focus { wid: i, pid });
                    }
                    None => self.focus_effect = Some(Effect::FocusNothing),
                }
            }
            return;
        }
        // maybe a side effect of a window closing here: decide shortly
        let here = prev
            .and_then(|p| self.wins.get(&p))
            .filter(|pw| !pw.hidden && self.monitor_showing(pw.ws).is_some())
            .map(|pw| pw.ws)
            .unwrap_or_else(|| self.active_ws());
        let prev = prev.filter(|p| self.wins.contains_key(p));
        self.follow = Some((w, prev, here, self.now + FOLLOW_DELAY));
    }

    /// Settle a deferred follow (each pass, after windows that went away are removed).
    fn decide_follow(&mut self) {
        let now = self.now;
        self.closing
            .retain(|c, t| now - *t < 2.0 && self.wins.contains_key(c));
        let Some((w, p, p_ws, by)) = self.follow else {
            return;
        };
        if !self.closing.is_empty() && self.observed_focus == Some(w) {
            // a window we were asked to close is still going: its app may be the one
            // moving focus around. Decide once it's gone (or the request is stale).
            return;
        }
        if self.observed_focus != Some(w) || !self.wins.contains_key(&w) {
            self.follow = None;
        } else if p.is_some_and(|p| !self.wins.contains_key(&p))
            || (self.now >= by && self.now - self.last_close < CLOSE_GRACE + FOLLOW_DELAY)
        {
            // a window closed here: macOS's pick doesn't count. Focus the next window
            // where the user is (Hyprland), or nothing on an emptied workspace.
            self.follow = None;
            self.log.push(format!(
                "focus went to {w} on workspace {} as a window closed: staying",
                self.wins[&w].ws
            ));
            if let Some(m) = self.monitor_showing(p_ws) {
                self.active_mon = m;
            }
            self.focus_active_ws();
        } else if self.now >= by {
            self.follow = None;
            self.log.push(format!(
                "focus went to {w} on workspace {}: following",
                self.wins[&w].ws
            ));
            self.follow_focus(w);
        }
    }

    /// The user went to a window of a hidden workspace (cmd+tab, Dock, a link opening a
    /// window): show its workspace, like Hyprland's focus_on_activate / AeroSpace.
    fn follow_focus(&mut self, w: Wid) {
        let Some(ws) = self.wins.get(&w).map(|x| x.ws) else {
            return;
        };
        let mon = self.active_mon;
        self.show_ws(ws, mon);
        self.touch_mru(ws, w);
        self.intended_focus = Some(w);
        self.suppress_until = self.now + SUPPRESS;
        self.reasserted = false;
    }

    /// Show workspace `ws` on display `mon` (without touching focus).
    fn show_ws(&mut self, ws: usize, mon: u32) {
        if self.shown.get(&mon) == Some(&ws) {
            self.active_mon = mon;
            return;
        }
        if let Some(other) = self.monitor_showing(ws) {
            // shown on another display: swap the two (Hyprland's swapactiveworkspaces
            // feel; keeps every display showing something)
            let mine = self.shown.get(&mon).copied();
            if let Some(mine) = mine {
                self.shown.insert(other, mine);
                self.ws_mut(mine).monitor = Some(other);
            }
        }
        if let Some(prev) = self.shown.get(&mon).copied() {
            self.prev_ws = Some(prev);
        }
        self.shown.insert(mon, ws);
        self.ws_mut(ws).monitor = Some(mon);
        self.active_mon = mon;
    }

    /// Make `ws` the active workspace: on the display showing it, else on the active one
    /// (without touching focus).
    fn go_to_ws(&mut self, ws: usize) {
        let mon = self.monitor_showing(ws).unwrap_or(self.active_mon);
        self.show_ws(ws, mon);
    }

    /// Free windows (floating, or on a float-layout workspace) on shown workspaces:
    /// remember where they are; one dragged onto another display joins its workspace.
    fn track_free_windows(&mut self) {
        let ids: Vec<Wid> = self.wins.keys().copied().collect();
        for w in ids {
            let (ws, b, hidden, has_goal) = {
                let x = &self.wins[&w];
                (x.ws, x.bounds, x.hidden, x.goal.is_some())
            };
            if self.is_laid_out(w) || hidden || has_goal || self.monitor_showing(ws).is_none() {
                continue;
            }
            if mostly_offscreen(&b, &self.monitors) {
                continue;
            }
            self.wins.get_mut(&w).unwrap().float_frame = Some(b);
            let Some(m) = self.monitor_at(b.center()) else {
                continue;
            };
            if let Some(&target) = self.shown.get(&m) {
                if target != ws {
                    self.move_to_ws(w, target);
                }
            }
        }
    }

    /// Mouse released: a tile the user dragged by its title bar is swapped with the tile
    /// under the pointer (or moved to that display's workspace); a tile resized by its
    /// edge resizes its split. Anything else snaps back.
    fn handle_drop(&mut self, mouse: Point) {
        let mut cands: Vec<(Wid, Rect, Rect)> = vec![];
        for (&w, win) in &self.wins {
            let Some(g) = win.goal else { continue };
            if g.kind != GoalKind::Tile {
                continue;
            }
            if let Some((_, t)) = win.sent {
                if self.now - t < SETTLE {
                    continue; // our own move in flight
                }
            }
            let reference = win.accepted.unwrap_or(g.rect);
            if win.bounds.close(&reference, 4.0) || win.bounds.close(&g.rect, 4.0) {
                continue;
            }
            cands.push((w, win.bounds, reference));
        }
        // the one under the pointer if several moved (e.g. one app moving two windows)
        cands.sort_by_key(|(_, b, _)| !b.contains(mouse));
        let Some(&(w, b, reference)) = cands.first() else {
            return;
        };
        let ws = self.wins[&w].ws;
        let gap = self.cfg.gap;
        let resized = !b.same_size(&reference, 4.0);
        let mon = self.monitor_showing(ws).unwrap_or(self.active_mon);
        let area = self.area(mon);
        if resized {
            if self.wss[&ws].layout == LayoutKind::Dwindle {
                self.settle_ws(ws);
                let wins = &self.wins;
                let mins = |w: Wid| min_size(wins, w);
                let st = self.wss.get_mut(&ws).unwrap();
                if (b.x - reference.x).abs() > 4.0 {
                    st.tree
                        .resize(w, Dir::West, reference.x - b.x, area, gap, &mins);
                }
                if (b.max_x() - reference.max_x()).abs() > 4.0 {
                    st.tree.resize(
                        w,
                        Dir::East,
                        b.max_x() - reference.max_x(),
                        area,
                        gap,
                        &mins,
                    );
                }
                if (b.y - reference.y).abs() > 4.0 {
                    st.tree
                        .resize(w, Dir::North, reference.y - b.y, area, gap, &mins);
                }
                if (b.max_y() - reference.max_y()).abs() > 4.0 {
                    st.tree.resize(
                        w,
                        Dir::South,
                        b.max_y() - reference.max_y(),
                        area,
                        gap,
                        &mins,
                    );
                }
            }
        } else {
            // a tile under the pointer, on any shown workspace
            let target = self
                .wins
                .iter()
                .filter(|(&o, x)| {
                    o != w
                        && x.goal
                            .is_some_and(|g| g.kind == GoalKind::Tile && g.rect.contains(mouse))
                })
                .map(|(&o, x)| (o, x.ws))
                .next();
            match target {
                Some((o, ows)) if ows == ws => {
                    if self.wss[&ws].layout == LayoutKind::Dwindle {
                        self.wss.get_mut(&ws).unwrap().tree.swap(w, o);
                    }
                }
                Some((o, ows)) => {
                    self.move_to_ws(w, ows);
                    let st = self.wss.get_mut(&ows).unwrap();
                    st.tree.remove(w);
                    st.tree.insert(w, Some(o), self.cfg.split_ratio);
                }
                None => {
                    // dropped on another display without tiles there: join its workspace
                    if let Some(m) = self.monitor_at(mouse) {
                        if let Some(&ows) = self.shown.get(&m) {
                            if ows != ws {
                                self.move_to_ws(w, ows);
                            }
                        }
                    }
                }
            }
        }
        let win = self.wins.get_mut(&w).unwrap();
        win.sent = None;
        win.accepted = None;
        win.retries = 0;
        win.gave_up_until = 0.0;
    }

    /// Ensure `ws`'s dwindle tree has settled auto orientations matching its current area.
    fn settle_ws(&mut self, ws: usize) {
        let Some(st) = self.wss.get(&ws) else { return };
        if st.layout != LayoutKind::Dwindle
            || st.tree.leaves().iter().any(|l| !self.wins.contains_key(l))
        {
            return;
        }
        let mon = self.monitor_showing(ws).unwrap_or(self.active_mon);
        let area = self.area(mon);
        let gap = self.cfg.gap;
        let wins = &self.wins;
        let mins = |w: Wid| min_size(wins, w);
        if let Some(st) = self.wss.get_mut(&ws) {
            st.tree.settle(area, gap, &mins);
        }
    }

    /// Move a window to another workspace (keeps its floating state).
    fn move_to_ws(&mut self, w: Wid, ws: usize) {
        let Some(old) = self.wins.get(&w).map(|x| x.ws) else {
            return;
        };
        if old == ws {
            return;
        }
        self.fresh.remove(&w);
        if let Some(st) = self.wss.get_mut(&old) {
            st.forget(w);
        }
        let win = self.wins.get_mut(&w).unwrap();
        win.ws = ws;
        win.sent = None;
        win.accepted = None;
        self.place(w);
        self.place_free_on_shown_monitor(w, ws);
    }

    /// If free window `w` is on a workspace shown on another display than its current
    /// frame, move it onto that display so `track_free_windows` won't snap it right back.
    fn place_free_on_shown_monitor(&mut self, w: Wid, ws: usize) {
        if self.is_laid_out(w) {
            return;
        }
        let Some(mon) = self.monitor_showing(ws) else {
            return;
        };
        let (hidden, bounds, float_frame) = {
            let x = &self.wins[&w];
            (x.hidden, x.bounds, x.float_frame)
        };
        let area = self.area(mon);
        if hidden {
            let cur = float_frame.unwrap_or(bounds);
            if self.monitor_at(cur.center()) != Some(mon) {
                self.wins.get_mut(&w).unwrap().float_frame = Some(centred(cur, area));
            }
        } else if self.monitor_at(bounds.center()) != Some(mon) {
            let r = centred(bounds, area);
            let win = self.wins.get_mut(&w).unwrap();
            win.float_frame = Some(r);
            win.goal = Some(Goal {
                kind: GoalKind::Restore,
                rect: r,
            });
            win.sent = None;
            win.accepted = None;
        }
    }

    /// Where windows of a hidden workspace park, for display `mon` and a window of
    /// width `w`: a bottom corner with one pixel left on screen, on a side without a
    /// neighbouring display.
    fn hide_point(&self, mon: u32, w: f64) -> Point {
        let m = self
            .monitor(mon)
            .cloned()
            .unwrap_or_else(|| self.main_monitor());
        let f = m.frame;
        let blocked = |right: bool| {
            self.monitors.iter().any(|o| {
                if o.id == m.id {
                    return false;
                }
                let g = o.frame;
                let beside = if right {
                    g.x >= f.max_x() - 1.0
                } else {
                    g.max_x() <= f.x + 1.0
                };
                let below = g.y >= f.max_y() - 1.0
                    && g.y < f.max_y() + 4000.0
                    && (if right {
                        g.max_x() > f.max_x() + 1.0 && g.x < f.max_x() + w
                    } else {
                        g.x < f.x - 1.0 && g.max_x() > f.x - w
                    });
                (beside && g.max_y() > f.y && g.y < f.max_y() + 4000.0) || below
            })
        };
        let right = match self.cfg.hide_corner {
            Corner::Right => true,
            Corner::Left => false,
            Corner::Auto => !blocked(true) || blocked(false),
        };
        if right {
            Point {
                x: f.max_x() - 1.0,
                y: f.max_y() - 1.0,
            }
        } else {
            Point {
                x: f.x - w + 1.0,
                y: f.max_y() - 1.0,
            }
        }
    }

    /// Where every window should be now.
    fn compute_goals(&mut self) {
        let mut goals: HashMap<Wid, Option<Goal>> = HashMap::new();
        let shown: Vec<(u32, usize)> = self.shown.iter().map(|(&m, &w)| (m, w)).collect();
        let shown_ws: HashSet<usize> = shown.iter().map(|x| x.1).collect();
        let gap = self.cfg.gap;
        for &(mon, ws) in &shown {
            let area = self.area(mon);
            let (layout, zoomed, has_pending) = {
                let Some(st) = self.wss.get(&ws) else {
                    continue;
                };
                (
                    st.layout,
                    st.zoomed,
                    st.tree.leaves().iter().any(|l| !self.wins.contains_key(l)),
                )
            };
            let wins = &self.wins;
            let mins = |w: Wid| min_size(wins, w);
            let tiles = if has_pending {
                // the tree without leaves that are still being looked up (no tile, no gap)
                let mut tree = self.wss[&ws].tree.clone();
                for leaf in tree.leaves() {
                    if !wins.contains_key(&leaf) {
                        tree.remove(leaf);
                    }
                }
                match layout {
                    LayoutKind::Dwindle => tree.layout(area, gap, &mins),
                    LayoutKind::Stack => tree.leaves().into_iter().map(|w| (w, area)).collect(),
                    LayoutKind::Float => vec![],
                }
            } else {
                // settle in place so split/resize/balance/rotate see the true orientations
                let st = self.wss.get_mut(&ws).unwrap();
                match layout {
                    LayoutKind::Dwindle => st.tree.layout(area, gap, &mins),
                    LayoutKind::Stack => st.tree.leaves().into_iter().map(|w| (w, area)).collect(),
                    LayoutKind::Float => vec![],
                }
            };
            for (w, mut r) in tiles {
                if zoomed == Some(w) {
                    r = area;
                }
                // only when minimum sizes can't all fit: a window larger than its tile
                // at least stays on screen
                let (mw, mh) = min_size(&self.wins, w);
                if mw > r.w {
                    r.x = r.x.min(area.max_x() - mw).max(area.x);
                }
                if mh > r.h {
                    r.y = r.y.min(area.max_y() - mh).max(area.y);
                }
                goals.insert(
                    w,
                    Some(Goal {
                        kind: GoalKind::Tile,
                        rect: r,
                    }),
                );
            }
            // free windows: back to where they were when the workspace was last shown
            let free: Vec<Wid> = self
                .wins
                .iter()
                .filter(|(w, x)| x.ws == ws && !goals.contains_key(w))
                .map(|(&w, _)| w)
                .collect();
            for w in free {
                let x = &self.wins[&w];
                // on a shown workspace but off screen (an app moved it, a hide that landed
                // late): bring it back too
                let stray = x.goal.is_none()
                    && mostly_offscreen(&x.bounds, &self.monitors)
                    && x.sent.is_none_or(|(_, t)| self.now - t >= SETTLE);
                let g = if x.hidden || stray {
                    let r = x
                        .float_frame
                        .filter(|f| !mostly_offscreen(f, &self.monitors))
                        .unwrap_or_else(|| centred(x.bounds, area));
                    Some(Goal {
                        kind: GoalKind::Restore,
                        rect: r,
                    })
                } else {
                    x.goal.filter(|g| g.kind == GoalKind::Restore)
                };
                // a window of a shown workspace is never sent off screen
                let g = g.map(|mut g| {
                    if mostly_offscreen(&g.rect, &self.monitors) {
                        g.rect = centred(g.rect, area);
                    }
                    g
                });
                goals.insert(w, g);
            }
        }
        for (&w, x) in &self.wins {
            if shown_ws.contains(&x.ws) {
                continue;
            }
            let mon = self
                .wss
                .get(&x.ws)
                .and_then(|s| s.monitor)
                .filter(|m| self.monitor(*m).is_some());
            let p = self.hide_point(mon.unwrap_or_else(|| self.main_monitor().id), x.bounds.w);
            goals.insert(
                w,
                Some(Goal {
                    kind: GoalKind::Hide,
                    rect: rect(p.x, p.y, x.bounds.w, x.bounds.h),
                }),
            );
        }
        for (w, g) in goals {
            let laid_out = self.is_laid_out(w);
            let monitors = &self.monitors;
            let win = self.wins.get_mut(&w).unwrap();
            let was_hide = win.goal.is_some_and(|g| g.kind == GoalKind::Hide);
            if let Some(g) = g {
                if g.kind == GoalKind::Hide && !win.hidden {
                    // about to leave the screen: remember a free window's place
                    if !laid_out {
                        let place = match win.goal {
                            Some(cur)
                                if cur.kind == GoalKind::Restore
                                    && !mostly_offscreen(&cur.rect, monitors) =>
                            {
                                Some(cur.rect)
                            }
                            _ if !mostly_offscreen(&win.bounds, monitors) => Some(win.bounds),
                            _ => None,
                        };
                        if let Some(r) = place {
                            win.float_frame = Some(r);
                        }
                    }
                    win.hidden = true;
                } else if g.kind != GoalKind::Hide {
                    win.hidden = false;
                }
            } else if was_hide {
                win.hidden = false;
            }
            // a hide target follows the window's width (left corner): don't re-send for that
            if let (Some(new), Some(old)) = (g, win.goal) {
                if new.kind == GoalKind::Hide
                    && old.kind == GoalKind::Hide
                    && new.rect.same_origin(&old.rect, 0.5)
                {
                    continue;
                }
            }
            win.goal = g;
        }
    }

    /// Compare goals with real frames; send what is needed. Returns true if a minimum
    /// size was learned (the layout must be computed again).
    fn evaluate(&mut self, mouse_down: bool) -> bool {
        let now = self.now;
        let mut learned = false;
        let caps: HashMap<usize, (f64, f64)> = self
            .shown
            .iter()
            .map(|(&m, &ws)| {
                let a = self.area(m);
                (ws, (a.w * 0.95, a.h * 0.95))
            })
            .collect();
        let shown_ws: HashSet<usize> = self.shown.values().copied().collect();
        let mut sends: Vec<(Wid, Rect, bool)> = vec![];
        let mut log = vec![];
        let mut ids: Vec<Wid> = self.wins.keys().copied().collect();
        // shown windows first, then hidden ones: a workspace switch brings the new
        // windows in before the old ones leave (no flash of an empty desktop)
        ids.sort_by_key(|w| {
            (
                self.wins[w].goal.is_some_and(|g| g.kind == GoalKind::Hide),
                *w,
            )
        });
        for w in ids {
            let win = self.wins.get_mut(&w).unwrap();
            let b = win.bounds;
            if !b.close(&win.last_bounds, 0.5) {
                win.last_bounds = b;
                win.stable_since = now;
            }
            let Some(goal) = win.goal else { continue };
            let hide = goal.kind == GoalKind::Hide;
            let target = goal.rect;
            let at_target = match goal.kind {
                GoalKind::Hide => b.same_origin(&target, 1.0),
                // inside its tile, at most a point short on any side (a wider gap is fine;
                // sticking out would overlap a neighbour)
                GoalKind::Tile => inside_within(&b, &target, 1.0),
                GoalKind::Restore => b.close(&target, 1.0),
            };
            // a different frame still on its way would land after this check: send ours
            // so it lands last
            let is_target = |r: &Rect| {
                if hide {
                    r.same_origin(&target, 0.5)
                } else {
                    r.close(&target, 0.5)
                }
            };
            let other_in_flight = win
                .sent
                .is_some_and(|(r, t)| now - t < SETTLE && !is_target(&r));
            if at_target && other_in_flight {
                sends.push((w, target, !hide));
                continue;
            }
            if at_target {
                win.accepted = None;
                win.retries = 0;
                if goal.kind == GoalKind::Restore {
                    win.goal = None;
                }
                continue;
            }
            let Some((_, t_sent)) = win.sent.filter(|(r, _)| is_target(r)) else {
                sends.push((w, target, !hide));
                continue;
            };
            if now - t_sent < SETTLE || now - win.stable_since < STABLE {
                continue; // in flight, or still moving
            }
            if let Some(acc) = win.accepted {
                if b.close(&acc, 1.0) {
                    continue;
                }
            }
            if mouse_down && shown_ws.contains(&win.ws) {
                continue; // maybe the user is dragging it: the drop decides
            }
            let bigger = goal.kind == GoalKind::Tile
                && b.same_origin(&target, 2.0)
                && (b.w > target.w + 0.5 || b.h > target.h + 0.5);
            // (tile sizes are whole points, so even 1 point more is the app refusing)
            // bigger, but exactly as before we sent: maybe our frame never got there.
            // Send it once more before believing the app has a minimum size.
            let unproven = bigger && win.retries == 0 && b.same_size(&win.pre_send, 1.0);
            if bigger && !unproven {
                // the app refuses to be this small: that's its minimum size
                let cap = caps.get(&win.ws).copied().unwrap_or((f64::MAX, f64::MAX));
                let mut changed = false;
                if b.w > target.w + 0.5 && b.w.min(cap.0) > win.min.0 + 0.5 {
                    win.min.0 = b.w.min(cap.0);
                    changed = true;
                }
                if b.h > target.h + 0.5 && b.h.min(cap.1) > win.min.1 + 0.5 {
                    win.min.1 = b.h.min(cap.1);
                    changed = true;
                }
                if changed {
                    log.push(format!(
                        "window {w} ({}) minimum size {:.0}x{:.0}",
                        win.app, win.min.0, win.min.1
                    ));
                    learned = true;
                    continue;
                }
            }
            if win.accepted.is_none() && !unproven {
                // first look after it settled: did the app just round or clamp our frame?
                let explained = match goal.kind {
                    // rounded down (size increments), or held at its known minimum
                    GoalKind::Tile => {
                        b.same_origin(&target, 0.5)
                            && b.w <= target.w.max(win.min.0) + 0.5
                            && b.h <= target.h.max(win.min.1) + 0.5
                    }
                    GoalKind::Restore => b.same_origin(&target, 2.0) || b.same_size(&target, 2.0),
                    GoalKind::Hide => mostly_offscreen(&b, &self.monitors),
                };
                if explained {
                    win.accepted = Some(b);
                    if goal.kind == GoalKind::Restore {
                        win.goal = None;
                    }
                    continue;
                }
            }
            // moved or resized by someone else since: put it back, within a budget
            if now < win.gave_up_until {
                continue;
            }
            if now - win.retry_since > RETRY_WINDOW {
                win.retry_since = now;
                win.retries = 0;
            }
            if win.retries >= RETRY_BUDGET {
                win.gave_up_until = now + GIVE_UP;
                win.accepted = Some(b);
                log.push(format!(
                    "window {w} ({}) keeps moving away; leaving it for {GIVE_UP:.0} s",
                    win.app
                ));
                if goal.kind == GoalKind::Restore {
                    win.goal = None;
                }
                continue;
            }
            win.retries += 1;
            sends.push((w, target, !hide));
        }
        for (w, r, resize) in sends {
            let win = self.wins.get_mut(&w).unwrap();
            let pid = win.pid;
            // a zoomed tile goes above the others when its frame is first applied
            if win.sent.is_none() && self.wss.get(&win.ws).is_some_and(|st| st.zoomed == Some(w)) {
                self.effects.push(Effect::Raise { wid: w, pid });
            }
            win.sent = Some((r, now));
            win.pre_send = win.bounds;
            win.accepted = None;
            self.effects.push(Effect::Frame {
                wid: w,
                pid,
                rect: r,
                resize,
            });
        }
        self.log.extend(log);
        learned
    }

    fn finish(&mut self, mouse_down: bool) -> Vec<Effect> {
        for _ in 0..4 {
            self.compute_goals();
            if !self.evaluate(mouse_down) {
                break;
            }
        }
        let active = self.active_ws();
        if self.last_active_ws.is_some_and(|a| a != active) {
            if let Some(cmd) = &self.cfg.on_workspace_change {
                self.effects.push(Effect::Hook(cmd.clone()));
            }
        }
        self.last_active_ws = Some(active);
        if self.focus_effect.is_none() && !mouse_down {
            self.keep_floats_on_top();
        }
        if let Some(f) = self.focus_effect.take() {
            self.effects.push(f);
        }
        std::mem::take(&mut self.effects)
    }

    /// Floating windows stay above tiles (Hyprland). macOS has no "always on top" for
    /// other apps' windows, so a floating window a tile came in front of (a click,
    /// Cmd-Tab, a focus command) is raised again: without focusing it, so the tile
    /// keeps the keyboard.
    fn keep_floats_on_top(&mut self) {
        if !self.cfg.floats_on_top || self.follow.is_some() {
            return;
        }
        // Only lift while a managed window on a shown workspace has focus: activating a
        // floating app when Spotlight, a menu, or the Desktop is focused would steal focus,
        // and restoring focus to a hidden-workspace window would be wrong.
        let Some(bw) = self.focused() else {
            return;
        };
        let back = (bw, self.wins[&bw].pid);
        let now = self.now;
        self.float_raises
            .retain(|w, (t, _)| now - *t < 60.0 && self.wins.contains_key(w));
        let visible = |m: &Model, w: Wid| {
            m.wins.get(&w).is_some_and(|x| {
                !x.hidden
                    && x.goal.is_none_or(|g| g.kind == GoalKind::Tile)
                    && x.sent.is_none_or(|(_, t)| now - t > 0.3)
                    && m.monitor_showing(x.ws).is_some()
            })
        };
        // Back to front, at most one lift per pass: preserves relative order among floating
        // windows and avoids racing concurrent focus/lift calls on separate app workers.
        for (i, &f) in self.zorder.iter().enumerate().rev() {
            if self.is_laid_out(f) || !visible(self, f) || !self.wins[&f].floating {
                continue;
            }
            let fb = self.wins[&f].bounds;
            let pid = self.wins[&f].pid;
            let mut over: Option<Wid> = None;
            let mut other_app = false;
            for &t in &self.zorder[..i] {
                if self.is_laid_out(t)
                    && visible(self, t)
                    && self.wins[&t].bounds.overlap_area(&fb) > 100.0
                {
                    if over.is_none() {
                        over = Some(t);
                    }
                    if self.wins[&t].pid != pid {
                        other_app = true;
                    }
                }
            }
            let Some(over) = over else {
                continue;
            };
            let (last, n) = self.float_raises.get(&f).copied().unwrap_or((f64::MIN, 0));
            if now - last < 1.0 {
                continue; // the last lift may not have shown up yet (it takes ~0.3 s)
            }
            // raised again and again within seconds: the app (or the user) keeps
            // putting it back; leave it for a minute
            let n = if now - last < 4.0 { n + 1 } else { 1 };
            if n > 5 {
                if n == 6 {
                    self.log.push(format!(
                        "window {f} ({}) won't stay above the tiles; leaving it for a minute",
                        self.wins[&f].app
                    ));
                    self.float_raises.insert(f, (now + 57.0, n));
                }
                continue;
            }
            self.float_raises.insert(f, (now, n));
            if other_app {
                self.effects.push(Effect::Lift {
                    wid: f,
                    pid,
                    over,
                    back: Some(back),
                });
            } else {
                // Only covered by tiles of the same app: AXRaise reorders without touching focus.
                self.effects.push(Effect::Raise { wid: f, pid });
            }
            break;
        }
    }

    /// One pass: take in the snapshot and say what to do.
    pub fn reconcile(&mut self, s: &Snapshot) -> Vec<Effect> {
        self.ingest(s);
        self.finish(s.mouse_down)
    }

    /// Focus follows mouse: the pointer is over window `w` (or nothing managed).
    pub fn pointer_over(&mut self, s: &Snapshot, w: Option<Wid>) -> Vec<Effect> {
        self.ingest(s);
        if let Some(w) = w {
            let ok = self
                .wins
                .get(&w)
                .is_some_and(|x| self.monitor_showing(x.ws).is_some() && !x.hidden);
            if ok && self.focused() != Some(w) && !s.mouse_down {
                let (pid, ws) = (self.wins[&w].pid, self.wins[&w].ws);
                self.effects.push(Effect::FocusNoRaise { wid: w, pid });
                self.observed_focus = Some(w);
                self.intended_focus = Some(w);
                if let Some(m) = self.monitor_showing(ws) {
                    self.active_mon = m;
                }
                self.touch_mru(ws, w);
            }
        } else if let Some(m) = self.monitor_at(s.mouse) {
            // pointer over an empty display: it becomes the active one
            if self.focused().is_none() {
                self.active_mon = m;
            }
        }
        self.finish(s.mouse_down)
    }

    /// Before exiting: bring every parked window back on screen.
    pub fn unhide_all(&mut self) -> Vec<Effect> {
        let main = self.main_monitor();
        let area = self.area(main.id);
        let mut out = vec![];
        let mut i = 0.0;
        for (&w, x) in &self.wins {
            if !x.hidden && !mostly_offscreen(&x.bounds, &self.monitors) {
                continue;
            }
            let r = x
                .float_frame
                .filter(|f| !mostly_offscreen(f, &self.monitors))
                .unwrap_or_else(|| {
                    let (fw, fh) = (x.bounds.w.min(area.w * 0.8), x.bounds.h.min(area.h * 0.8));
                    rect(area.x + 30.0 * i, area.y + 30.0 * i, fw, fh)
                });
            i = (i + 1.0) % 10.0;
            out.push(Effect::Frame {
                wid: w,
                pid: x.pid,
                rect: r,
                resize: true,
            });
        }
        out
    }

    // ------------------------------------------------------------------ commands

    /// Run a command. `target` overrides the focused window (`--window <id>`).
    pub fn command(
        &mut self,
        s: &Snapshot,
        args: &[&str],
        target: Option<Wid>,
    ) -> (Result<String, String>, Vec<Effect>) {
        self.ingest(s);
        let res = self.run(args, target);
        let fx = self.finish(s.mouse_down);
        (res, fx)
    }

    fn run(&mut self, args: &[&str], target: Option<Wid>) -> Result<String, String> {
        let Some(&cmd) = args.first() else {
            return Err("empty command".into());
        };
        let dir = || {
            args.get(1)
                .and_then(|d| Dir::parse(d))
                .ok_or_else(|| format!("{cmd}: direction west|east|north|south"))
        };
        let focused = match target {
            Some(t) if self.wins.contains_key(&t) => Some(t),
            Some(t) => return Err(format!("no window {t}")),
            None => self.focused(),
        };
        let need = || focused.ok_or_else(|| "no focused window".to_string());
        match cmd {
            "focus" if matches!(args.get(1).copied(), Some("next" | "prev")) => {
                self.cmd_cycle(focused, args[1] == "next");
                Ok(String::new())
            }
            "focus" => self.cmd_focus(focused, dir()?),
            "swap" | "move" => self.cmd_swap(need()?, dir()?),
            "resize" => {
                let d = dir()?;
                let px: f64 = match args.get(2) {
                    None => 40.0,
                    Some(v) => v
                        .parse()
                        .ok()
                        .filter(|p: &f64| p.is_finite() && p.abs() < 10000.0)
                        .ok_or("resize: pixels must be a number")?,
                };
                self.cmd_resize(need()?, d, px)
            }
            "float" => self.cmd_float(need()?),
            "zoom" | "fullscreen" => self.cmd_zoom(need()?),
            "split" => {
                let w = need()?;
                let ws = self.wins[&w].ws;
                self.settle_ws(ws);
                self.ws_mut(ws).tree.toggle_split(w);
                Ok(String::new())
            }
            "balance" | "rotate" | "mirror" => {
                let ws = self.active_ws();
                self.settle_ws(ws);
                let st = self.ws_mut(ws);
                match cmd {
                    "balance" => st.tree.balance(),
                    "rotate" => st.tree.rotate(),
                    _ => st.tree.mirror(args.get(1) != Some(&"y")),
                }
                Ok(String::new())
            }
            "layout" => {
                let ws = self.active_ws();
                let cur = self.ws_mut(ws).layout;
                let new = match args.get(1).copied() {
                    Some("toggle-float") | Some("toggle") => {
                        if cur == LayoutKind::Dwindle {
                            LayoutKind::Float
                        } else {
                            LayoutKind::Dwindle
                        }
                    }
                    Some("toggle-stack") => {
                        if cur == LayoutKind::Stack {
                            LayoutKind::Dwindle
                        } else {
                            LayoutKind::Stack
                        }
                    }
                    Some(l) => LayoutKind::parse(l)
                        .ok_or("layout: dwindle|stack|float|toggle-float|toggle-stack")?,
                    None => return Ok(format!("{}\n", cur.name())),
                };
                self.set_layout(ws, new);
                Ok(String::new())
            }
            "workspace" | "desktop" => {
                let a = args.get(1).copied().ok_or("workspace <n|next|prev|back>")?;
                let ws = self.parse_ws(a)?;
                self.cmd_workspace(ws);
                Ok(String::new())
            }
            "send" | "movetoworkspace" | "movetoworkspacesilent" => {
                let a = args.get(1).copied().ok_or("send <n> [--follow]")?;
                let ws = self.parse_ws(a)?;
                let follow = cmd == "movetoworkspace" || args.contains(&"--follow");
                self.cmd_send(need()?, ws, follow);
                Ok(String::new())
            }
            "close" => {
                let w = need()?;
                let pid = self.wins[&w].pid;
                self.effects.push(Effect::Close { wid: w, pid });
                self.last_close = self.now;
                self.closing.insert(w, self.now);
                Ok(String::new())
            }
            "show" => {
                let w: Wid = args
                    .get(1)
                    .and_then(|v| v.parse().ok())
                    .ok_or("show <window id>")?;
                let ws = self.wins.get(&w).map(|x| x.ws).ok_or("no such window")?;
                self.go_to_ws(ws);
                self.focus_window(w);
                Ok(String::new())
            }
            "query" => match &args[1..] {
                [] => Ok(self.dump()),
                ["--json"] => Ok(self.json()),
                _ => Err("query: unknown argument (expected --json)".into()),
            },
            "workspaces" | "desktops" => Ok(self.listing()),
            _ => Err(format!("unknown command {cmd:?}")),
        }
    }

    fn parse_ws(&self, a: &str) -> Result<usize, String> {
        let cur = self.active_ws();
        let max = self.listed_max();
        match a {
            "next" | "e+1" | "+1" => Ok(if cur >= max { 1 } else { cur + 1 }),
            "prev" | "e-1" | "-1" => Ok(if cur <= 1 { max } else { cur - 1 }),
            "back" | "previous" => self.prev_ws.ok_or_else(|| "no previous workspace".into()),
            _ => a
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=99).contains(n))
                .ok_or_else(|| format!("bad workspace {a:?}")),
        }
    }

    fn set_layout(&mut self, ws: usize, new: LayoutKind) {
        let st = self.ws_mut(ws);
        if st.layout == new {
            return;
        }
        st.layout = new;
        // windows that become free stay where they are now
        let ids: Vec<Wid> = self
            .wins
            .iter()
            .filter(|(_, x)| x.ws == ws)
            .map(|(&w, _)| w)
            .collect();
        for w in ids {
            let laid = self.is_laid_out(w);
            let win = self.wins.get_mut(&w).unwrap();
            if !laid && win.goal.is_some_and(|g| g.kind == GoalKind::Tile) {
                win.goal = None;
                win.float_frame = Some(win.bounds);
            }
            win.sent = None;
            win.accepted = None;
        }
    }

    fn cmd_workspace(&mut self, ws: usize) {
        let mon = self.active_mon;
        if self.shown.get(&mon) == Some(&ws) {
            return;
        }
        if let Some(m) = self.monitor_showing(ws) {
            // already on another display: go there (Hyprland focuses that monitor)
            if let Some(prev) = self.shown.get(&mon).copied() {
                self.prev_ws = Some(prev);
            }
            self.active_mon = m;
        } else {
            self.show_ws(ws, mon);
        }
        self.focus_active_ws();
    }

    fn cmd_send(&mut self, w: Wid, ws: usize, follow: bool) {
        let from = self.wins[&w].ws;
        if from == ws {
            return;
        }
        let was_focused = self.observed_focus == Some(w) || self.intended_focus == Some(w);
        self.move_to_ws(w, ws);
        if follow {
            self.go_to_ws(ws);
            self.place_free_on_shown_monitor(w, ws);
            self.focus_window(w);
        } else if was_focused {
            if let Some(mon) = self.monitor_showing(from) {
                // the window left: focus the next one here (Hyprland's movetoworkspacesilent)
                self.active_mon = mon;
                self.focus_active_ws();
            }
        }
    }

    fn rect_of(&self, w: Wid) -> Option<Rect> {
        let x = self.wins.get(&w)?;
        Some(match x.goal {
            Some(g) if g.kind != GoalKind::Hide => g.rect,
            _ => x.bounds,
        })
    }

    /// Where a free window is, or is going (a restore in flight), never a hiding corner.
    fn free_rect(&self, w: Wid, area: Rect) -> Rect {
        let x = &self.wins[&w];
        let r = match x.goal {
            Some(g) if g.kind == GoalKind::Restore => g.rect,
            _ => x.bounds,
        };
        if mostly_offscreen(&r, &self.monitors) {
            x.float_frame
                .filter(|f| !mostly_offscreen(f, &self.monitors))
                .unwrap_or_else(|| centred(r, area))
        } else {
            r
        }
    }

    fn monitor_in_dir(&self, d: Dir) -> Option<u32> {
        let from = self.monitor(self.active_mon)?.frame;
        let rs: Vec<(u32, Rect)> = self
            .monitors
            .iter()
            .filter(|m| m.id != self.active_mon)
            .map(|m| (m.id, m.frame))
            .collect();
        neighbor(from, d, &rs)
    }

    /// `focus next|prev`: the workspace's windows in tile order, then floating ones
    /// (Hyprland's cyclenext), wrapping around.
    fn cmd_cycle(&mut self, focused: Option<Wid>, forward: bool) {
        let ws = focused
            .and_then(|f| self.wins.get(&f))
            .map(|x| x.ws)
            .filter(|&ws| self.monitor_showing(ws).is_some())
            .unwrap_or_else(|| self.active_ws());
        let Some(st) = self.wss.get(&ws) else { return };
        let ok = |w: &Wid| self.wins.get(w).is_some_and(|x| x.ws == ws && !x.hidden);
        let mut order: Vec<Wid> = st.tree.leaves().into_iter().filter(ok).collect();
        order.extend(st.floats.iter().copied().filter(ok));
        if order.is_empty() {
            return;
        }
        let n = order.len();
        let next = match focused.and_then(|f| order.iter().position(|&x| x == f)) {
            Some(i) if forward => order[(i + 1) % n],
            Some(i) => order[(i + n - 1) % n],
            None => order[0],
        };
        if Some(next) != focused {
            self.focus_window(next); // focusing raises it too
        }
    }

    fn cmd_focus(&mut self, focused: Option<Wid>, d: Dir) -> Result<String, String> {
        let ws = focused
            .map(|f| self.wins[&f].ws)
            .unwrap_or_else(|| self.active_ws());
        let st = self
            .wss
            .get(&ws)
            .cloned()
            .unwrap_or_else(|| Workspace::new(self.cfg.layout));
        // stack layout: west/north = previous, east/south = next (wraps)
        if st.layout == LayoutKind::Stack {
            if let Some(f) = focused.filter(|f| st.tree.contains(*f)) {
                let leaves: Vec<Wid> = st
                    .tree
                    .leaves()
                    .into_iter()
                    .filter(|w| self.wins.contains_key(w))
                    .collect();
                if leaves.len() > 1 {
                    let i = leaves.iter().position(|&x| x == f).unwrap_or(0);
                    let n = leaves.len();
                    let j = if matches!(d, Dir::East | Dir::South) {
                        (i + 1) % n
                    } else {
                        (i + n - 1) % n
                    };
                    self.focus_window(leaves[j]);
                    return Ok(String::new());
                }
            }
        }
        let mut cands: Vec<(Wid, Rect)> = self
            .wins
            .iter()
            .filter(|(&w, x)| x.ws == ws && Some(w) != focused && !x.hidden)
            .filter_map(|(&w, _)| self.rect_of(w).map(|r| (w, r)))
            .collect();
        cands.sort_by_key(|(w, _)| *w);
        // from a tile, tiles first (like yabai); floating windows only if no tile is that way
        let from_tile = focused.is_some_and(|f| self.is_laid_out(f));
        let tiles: Vec<(Wid, Rect)> = cands
            .iter()
            .copied()
            .filter(|(w, _)| self.is_laid_out(*w))
            .collect();
        let pick = match focused.and_then(|f| self.rect_of(f)) {
            Some(r) if from_tile => neighbor(r, d, &tiles).or_else(|| neighbor(r, d, &cands)),
            Some(r) => neighbor(r, d, &cands),
            None => self.ws_focus_candidate(ws),
        };
        if let Some(w) = pick {
            self.focus_window(w);
            return Ok(String::new());
        }
        // nothing that way here: the display in that direction
        let m = self
            .monitor_in_dir(d)
            .ok_or("no window in that direction")?;
        self.active_mon = m;
        let tws = self.shown[&m];
        // the window on that display nearest to where we come from
        let from = focused.and_then(|f| self.rect_of(f));
        let mut theirs: Vec<(Wid, Rect)> = self
            .wins
            .iter()
            .filter(|(_, x)| x.ws == tws)
            .filter_map(|(&w, _)| self.rect_of(w).map(|r| (w, r)))
            .collect();
        theirs.sort_by_key(|(w, _)| *w);
        match from.and_then(|r| neighbor(r, d, &theirs)) {
            Some(w) => self.focus_window(w),
            None => self.focus_active_ws(),
        }
        Ok(String::new())
    }

    fn cmd_swap(&mut self, f: Wid, d: Dir) -> Result<String, String> {
        if !self.is_laid_out(f) {
            return Err("focused window is not tiled".into());
        }
        let ws = self.wins[&f].ws;
        let from = self.rect_of(f).ok_or("no frame")?;
        let others: Vec<(Wid, Rect)> = self
            .wss
            .get(&ws)
            .map(|st| st.tree.leaves())
            .unwrap_or_default()
            .into_iter()
            .filter(|&w| w != f)
            .filter_map(|w| self.rect_of(w).map(|r| (w, r)))
            .collect();
        if let Some(o) = neighbor(from, d, &others) {
            self.ws_mut(ws).tree.swap(f, o);
            return Ok(String::new());
        }
        // the edge of the screen: over to the display in that direction (Hyprland)
        let m = self
            .monitor_in_dir(d)
            .ok_or("no window in that direction")?;
        let tws = self.shown[&m];
        self.move_to_ws(f, tws);
        self.active_mon = m;
        self.focus_window(f);
        Ok(String::new())
    }

    fn cmd_resize(&mut self, f: Wid, d: Dir, px: f64) -> Result<String, String> {
        let ws = self.wins[&f].ws;
        let mon = self.monitor_showing(ws).unwrap_or(self.active_mon);
        let area = self.area(mon);
        let gap = self.cfg.gap;
        if self.is_laid_out(f) {
            if self.wss[&ws].layout != LayoutKind::Dwindle {
                return Err("nothing to resize in this layout".into());
            }
            self.settle_ws(ws);
            let wins = &self.wins;
            let m = |w: Wid| min_size(wins, w);
            let st = self.wss.get_mut(&ws).unwrap();
            // move the edge on side d outwards; with no edge there, pull the opposite one in
            if !st.tree.resize(f, d, px, area, gap, &m)
                && !st.tree.resize(f, d.opposite(), -px, area, gap, &m)
            {
                return Err("nothing to resize".into());
            }
            return Ok(String::new());
        }
        let mut r = self.free_rect(f, area);
        match d {
            Dir::West => {
                let max_x = r.max_x();
                r.w = (r.w + px).max(100.0);
                r.x = max_x - r.w;
            }
            Dir::East => r.w = (r.w + px).max(100.0),
            Dir::North => {
                let max_y = r.max_y();
                r.h = (r.h + px).max(60.0);
                r.y = max_y - r.h;
            }
            Dir::South => r.h = (r.h + px).max(60.0),
        }
        let win = self.wins.get_mut(&f).unwrap();
        win.goal = Some(Goal {
            kind: GoalKind::Restore,
            rect: r,
        });
        win.sent = None;
        Ok(String::new())
    }

    fn cmd_float(&mut self, f: Wid) -> Result<String, String> {
        let ws = self.wins[&f].ws;
        let mon = self.monitor_showing(ws).unwrap_or(self.active_mon);
        let area = self.area(mon);
        let floating = !self.wins[&f].floating;
        if !floating && self.wins[&f].kind == Kind::Fixed {
            return Err("this window can't be resized, so it stays floating".into());
        }
        self.float_override.insert(f, floating);
        let win = self.wins.get_mut(&f).unwrap();
        win.floating = floating;
        win.unzoomed = None;
        win.sent = None;
        win.accepted = None;
        if floating {
            // centred at half the screen (yabai's --grid 4:4:1:1:2:2)
            let r = rect(
                area.x + area.w / 4.0,
                area.y + area.h / 4.0,
                (area.w / 2.0).round(),
                (area.h / 2.0).round(),
            );
            win.goal = Some(Goal {
                kind: GoalKind::Restore,
                rect: r,
            });
            let pid = win.pid;
            self.effects.push(Effect::Raise { wid: f, pid });
        } else {
            win.goal = None;
        }
        self.place(f);
        Ok(String::new())
    }

    fn cmd_zoom(&mut self, f: Wid) -> Result<String, String> {
        let ws = self.wins[&f].ws;
        let pid = self.wins[&f].pid;
        if self.is_laid_out(f) {
            let st = self.ws_mut(ws);
            st.zoomed = if st.zoomed == Some(f) { None } else { Some(f) };
            self.effects.push(Effect::Raise { wid: f, pid });
            return Ok(String::new());
        }
        // free window: toggle between the whole tiling area and where it was
        let mon = self.monitor_showing(ws).unwrap_or(self.active_mon);
        let area = self.area(mon);
        let cur = self.free_rect(f, area);
        let win = self.wins.get_mut(&f).unwrap();
        let r = match win.unzoomed.take() {
            Some(prev) => prev,
            None => {
                win.unzoomed = Some(cur);
                area
            }
        };
        win.goal = Some(Goal {
            kind: GoalKind::Restore,
            rect: r,
        });
        win.sent = None;
        self.effects.push(Effect::Raise { wid: f, pid });
        Ok(String::new())
    }

    // ------------------------------------------------------------------ reporting

    pub fn dump(&self) -> String {
        let mut out = format!(
            "active workspace {} on display {}; focused {:?}\n",
            self.active_ws(),
            self.active_mon,
            self.focused()
        );
        for (&m, &ws) in &self.shown {
            let a = self.area(m);
            out += &format!(
                "display {m} workspace {ws} area {:.0},{:.0} {:.0}x{:.0}\n",
                a.x, a.y, a.w, a.h
            );
        }
        for (&n, st) in &self.wss {
            let shown = self
                .monitor_showing(n)
                .map(|m| format!(" shown on {m}"))
                .unwrap_or_default();
            if st.tree.is_empty() && st.floats.is_empty() && shown.is_empty() {
                continue;
            }
            out += &format!(
                "workspace {n} {}{shown} tree {}\n",
                st.layout.name(),
                st.tree.serialize()
            );
            let mut ids: Vec<&Wid> = self
                .wins
                .iter()
                .filter(|(_, x)| x.ws == n)
                .map(|(w, _)| w)
                .collect();
            ids.sort();
            for w in ids {
                let x = &self.wins[w];
                let b = x.bounds;
                out += &format!(
                    "  {w} {:?} {:?}{}{} at {:.0},{:.0} {:.0}x{:.0}{}\n",
                    x.app,
                    x.title,
                    if x.floating { " floating" } else { "" },
                    if x.hidden { " hidden" } else { "" },
                    b.x,
                    b.y,
                    b.w,
                    b.h,
                    if x.min != (0.0, 0.0) {
                        format!(" min {:.0}x{:.0}", x.min.0, x.min.1)
                    } else {
                        String::new()
                    }
                );
            }
        }
        out
    }

    /// Tab-separated, for menu bar plugins: `workspace <n> <1 if active> <1 if shown> <layout>`
    /// followed by `window <id> <app> <title>` lines.
    pub fn listing(&self) -> String {
        self.listing_with(true)
    }

    /// What menu bar indicators show, without window titles: tessel posts its change
    /// notification when this changes (a title changing, e.g. a browser tab, isn't one).
    /// Writes into `out` so the daemon's main loop can reuse its buffer.
    pub fn write_signature(&self, out: &mut String) {
        self.write_listing(false, out);
    }

    #[cfg(test)]
    pub fn signature(&self) -> String {
        let mut out = String::new();
        self.write_signature(&mut out);
        out
    }

    /// The highest workspace number to list: the configured count, or more if one with
    /// windows (or a shown one) is higher.
    fn listed_max(&self) -> usize {
        self.cfg
            .workspaces
            .max(self.shown.values().copied().max().unwrap_or(1))
            .max(self.wins.values().map(|w| w.ws).max().unwrap_or(1))
    }

    fn write_clean(out: &mut String, s: &str) {
        if !s.contains(['\t', '\n', '\r']) {
            out.push_str(s);
            return;
        }
        for c in s.chars() {
            out.push(match c {
                '\t' | '\n' | '\r' => ' ',
                _ => c,
            });
        }
    }

    pub fn write_listing(&self, titles: bool, out: &mut String) {
        use std::fmt::Write;
        out.clear();
        let max = self.listed_max();
        let active = self.active_ws();
        let mut by_ws: Vec<(usize, Wid)> = self.wins.iter().map(|(&w, x)| (x.ws, w)).collect();
        by_ws.sort_unstable();
        let mut i = 0;
        for n in 1..=max {
            let layout = self
                .wss
                .get(&n)
                .map_or(self.cfg.initial_layout(n), |w| w.layout)
                .name();
            let _ = writeln!(
                out,
                "workspace\t{n}\t{}\t{}\t{layout}",
                u8::from(n == active),
                u8::from(self.monitor_showing(n).is_some()),
            );
            while i < by_ws.len() && by_ws[i].0 < n {
                i += 1;
            }
            while i < by_ws.len() && by_ws[i].0 == n {
                let w = by_ws[i].1;
                let x = &self.wins[&w];
                let _ = write!(out, "window\t{w}\t");
                Self::write_clean(out, &x.app);
                out.push('\t');
                if titles {
                    Self::write_clean(out, &x.title);
                }
                out.push('\n');
                i += 1;
            }
        }
    }

    pub fn listing_with(&self, titles: bool) -> String {
        let mut out = String::new();
        self.write_listing(titles, &mut out);
        out
    }

    /// `tessel query --json`: displays, workspaces and windows, for scripts.
    pub fn json(&self) -> String {
        fn s(v: &str) -> String {
            let mut o = String::with_capacity(v.len() + 2);
            o.push('"');
            for c in v.chars() {
                match c {
                    '"' => o.push_str("\\\""),
                    '\\' => o.push_str("\\\\"),
                    '\n' => o.push_str("\\n"),
                    '\r' => o.push_str("\\r"),
                    '\t' => o.push_str("\\t"),
                    c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
                    c => o.push(c),
                }
            }
            o.push('"');
            o
        }
        // JSON has no NaN or infinity: an app reporting one gets 0; also avoid "-0"
        let num = |v: f64| {
            let v = if v.is_finite() { v.round_ties_even() } else { 0.0 };
            if v == 0.0 { 0.0 } else { v }
        };
        let rect = |r: Rect| {
            format!(
                r#"{{"x":{:.0},"y":{:.0},"w":{:.0},"h":{:.0}}}"#,
                num(r.x),
                num(r.y),
                num(r.w),
                num(r.h)
            )
        };
        let opt = |v: Option<String>| v.unwrap_or_else(|| "null".into());
        let active = self.active_ws();
        let displays: Vec<String> = self
            .monitors
            .iter()
            .map(|m| {
                format!(
                    r#"{{"id":{},"workspace":{},"frame":{},"area":{}}}"#,
                    m.id,
                    opt(self.shown.get(&m.id).map(|w| w.to_string())),
                    rect(m.frame),
                    rect(self.area(m.id))
                )
            })
            .collect();
        let mut workspaces = vec![];
        for n in 1..=self.listed_max() {
            let mut ids: Vec<&Wid> = self.wins.iter().filter(|(_, x)| x.ws == n).map(|(w, _)| w).collect();
            ids.sort();
            let windows: Vec<String> = ids
                .into_iter()
                .map(|w| {
                    let x = &self.wins[w];
                    format!(
                        r#"{{"id":{w},"pid":{},"app":{},"title":{},"floating":{},"hidden":{},"frame":{}}}"#,
                        x.pid,
                        s(&x.app),
                        s(&x.title),
                        x.floating || !self.is_laid_out(*w),
                        x.hidden,
                        rect(x.bounds)
                    )
                })
                .collect();
            workspaces.push(format!(
                r#"{{"workspace":{n},"active":{},"display":{},"layout":{},"windows":[{}]}}"#,
                n == active,
                opt(self.monitor_showing(n).map(|m| m.to_string())),
                s(self.wss.get(&n).map_or(self.cfg.initial_layout(n), |w| w.layout).name()),
                windows.join(",")
            ));
        }
        format!(
            "{{\"active_workspace\":{active},\"focused\":{},\"displays\":[{}],\"workspaces\":[{}]}}\n",
            opt(self.focused().map(|w| w.to_string())),
            displays.join(","),
            workspaces.join(",")
        )
    }

    // ------------------------------------------------------------------ persistence

    pub fn serialize(&self) -> String {
        let mut out = format!("active {}\n", self.active_mon);
        for (m, ws) in &self.shown {
            out += &format!("shown {m} {ws}\n");
        }
        if let Some(p) = self.prev_ws {
            out += &format!("prev {p}\n");
        }
        for (n, st) in &self.wss {
            let z = st
                .zoomed
                .map(|z| z.to_string())
                .unwrap_or_else(|| "-".into());
            let m = st
                .monitor
                .map(|m| m.to_string())
                .unwrap_or_else(|| "-".into());
            out += &format!(
                "ws {n} {} {z} {m} {}\n",
                st.layout.name(),
                st.tree.serialize()
            );
        }
        let mut ids: Vec<&Wid> = self.wins.keys().collect();
        ids.sort();
        for w in ids {
            let x = &self.wins[w];
            let f = x
                .float_frame
                .map(|r| format!("{} {} {} {}", r.x, r.y, r.w, r.h))
                .unwrap_or_else(|| "-".into());
            out += &format!("win {w} {} {} {f}\n", x.ws, u8::from(x.floating));
        }
        let mut ov: Vec<(&Wid, &bool)> = self.float_override.iter().collect();
        ov.sort();
        for (w, f) in ov {
            out += &format!("override {w} {}\n", u8::from(*f));
        }
        out
    }

    /// Restore a saved state (before the first snapshot). Bad lines are skipped.
    pub fn load(&mut self, text: &str) {
        for line in text.lines() {
            let p: Vec<&str> = line.split_whitespace().collect();
            match p.as_slice() {
                ["active", m] => {
                    if let Ok(m) = m.parse() {
                        self.active_mon = m;
                    }
                }
                ["shown", m, ws] => {
                    if let (Ok(m), Ok(ws)) = (m.parse(), ws.parse::<usize>()) {
                        if (1..=99).contains(&ws) && !self.shown.values().any(|&x| x == ws) {
                            self.shown.insert(m, ws);
                        }
                    }
                }
                ["prev", n] => {
                    self.prev_ws = n.parse().ok().filter(|n| (1..=99).contains(n));
                }
                ["ws", n, layout, z, m, tree @ ..] => {
                    let (Ok(n), Some(layout)) = (n.parse::<usize>(), LayoutKind::parse(layout))
                    else {
                        continue;
                    };
                    if !(1..=99).contains(&n) {
                        continue;
                    }
                    let Some(tree) = Tree::deserialize(&tree.join(" ")) else {
                        continue;
                    };
                    let st = self.ws_mut(n);
                    st.layout = layout;
                    st.zoomed = z.parse().ok();
                    st.monitor = m.parse().ok();
                    st.tree = tree;
                }
                ["win", w, ws, fl, rest @ ..] => {
                    let (Ok(w), Ok(ws)) = (w.parse::<Wid>(), ws.parse::<usize>()) else {
                        continue;
                    };
                    let nums: Vec<f64> = rest
                        .iter()
                        .filter_map(|v| v.parse().ok())
                        .filter(|v: &f64| v.is_finite())
                        .collect();
                    let frame = (nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0)
                        .then(|| rect(nums[0], nums[1], nums[2], nums[3]));
                    if (1..=99).contains(&ws) {
                        self.restore.insert(
                            w,
                            Restore {
                                ws,
                                floating: *fl == "1",
                                frame,
                            },
                        );
                    }
                }
                ["override", w, f] => {
                    if let Ok(w) = w.parse() {
                        self.float_override.insert(w, *f == "1");
                    }
                }
                _ => {}
            }
        }
        // a tree leaf belongs to exactly one workspace
        let mut seen = HashSet::new();
        for st in self.wss.values_mut() {
            for leaf in st.tree.leaves() {
                if !seen.insert(leaf) {
                    st.tree.remove(leaf);
                }
            }
        }
    }

    /// After `load`: the state is from an earlier login. macOS numbers windows from the
    /// start again, so its window ids mean nothing now: keep only the workspaces' layouts
    /// and which ones were shown.
    pub fn forget_windows(&mut self) {
        self.restore.clear();
        self.float_override.clear();
        for st in self.wss.values_mut() {
            st.tree = Tree::default();
            st.zoomed = None;
        }
    }

    pub fn set_config(&mut self, cfg: Config) {
        self.cfg = cfg;
        for w in self.wins.values_mut() {
            w.sent = None;
            w.accepted = None;
        }
    }
}
