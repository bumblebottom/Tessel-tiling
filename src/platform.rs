//! The macOS side: builds snapshots of the world for the model and carries out its
//! effects.
//!
//! Every Accessibility call is IPC into an app and blocks while that app is busy, so
//! each app gets its own worker thread: looking up its windows, moving them, raising,
//! closing. A hung app delays only itself. The main thread only talks to the window
//! server (fast, never blocks on apps), except for reading the focused window.
use crate::ax;
use crate::cf::Cf;
use crate::ffi::*;
use crate::geom::{rect, Point, Rect};
use crate::layout::Wid;
use crate::model::{Effect, Kind, Monitor, Snapshot, WinInfo};
use crate::sky;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;

extern "C" {
    fn tessel_screens(ids: *mut u32, frames: *mut f64, visible: *mut f64, max: i32) -> i32;
    fn tessel_app_name(pid: i32, buf: *mut u8, len: i32) -> i32;
    fn tessel_pid_for_bundle(bundle: *const u8) -> i32;
    fn tessel_notify_changed();
}

/// Post the "workspaces changed" distributed notification for menu bar indicators.
pub fn notify_changed() {
    unsafe { tessel_notify_changed() }
}

pub fn to_rect(r: CGRect) -> Rect {
    rect(r.origin.x, r.origin.y, r.size.width, r.size.height)
}

pub fn monitors() -> Vec<Monitor> {
    let mut ids = [0u32; 16];
    let mut fr = [0f64; 64];
    let mut vis = [0f64; 64];
    let n = (unsafe { tessel_screens(ids.as_mut_ptr(), fr.as_mut_ptr(), vis.as_mut_ptr(), 16) }
        .max(0) as usize)
        .min(16);
    (0..n)
        .map(|i| Monitor {
            id: ids[i],
            frame: rect(fr[4 * i], fr[4 * i + 1], fr[4 * i + 2], fr[4 * i + 3]),
            visible: rect(vis[4 * i], vis[4 * i + 1], vis[4 * i + 2], vis[4 * i + 3]),
        })
        .filter(|m| m.frame.w > 0.0 && m.frame.h > 0.0)
        .collect()
}

pub fn app_name(pid: i32) -> String {
    let mut buf = [0u8; 256];
    if unsafe { tessel_app_name(pid, buf.as_mut_ptr(), buf.len() as i32) } == 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(0);
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

// ---------------------------------------------------------------------- workers

/// Bumped whenever tessel intentionally moves focus (a stale `Lift` must not restore
/// focus to an older window afterwards).
static FOCUS_GEN: AtomicU64 = AtomicU64::new(0);
/// At most one `Job::Lift` runs at a time across all per-app workers.
static LIFTING: AtomicBool = AtomicBool::new(false);

struct LiftGuard;
impl Drop for LiftGuard {
    fn drop(&mut self) {
        LIFTING.store(false, Ordering::Release);
    }
}

enum Job {
    /// Create the app's observer (app-level notifications) and watch already-resolved windows.
    Observe(AXObserverCallback, Vec<Cf>),
    /// Find these windows' AX elements and details (window server frames, for apps
    /// whose elements don't tell their window id).
    Resolve(Vec<(Wid, CGRect)>),
    Frame {
        wid: Wid,
        el: Cf,
        rect: CGRect,
        resize: bool,
        seq: u64,
    },
    Raise(Cf),
    /// Activate the app and raise the window in front of `over`, then give focus back to
    /// `back` (pid, window) unraised if `focus_gen` is still current.
    Lift {
        wid: Wid,
        el: Cf,
        over: Wid,
        back: Option<(i32, Wid)>,
        focus_gen: u64,
        _guard: LiftGuard,
    },
    Close(Cf),
    Title(Wid, Cf),
}

pub enum Msg {
    Observer(i32, bool),
    Resolved {
        pid: i32,
        wid: Wid,
        el: Cf,
        role: String,
        subrole: String,
        title: String,
        resizable: bool,
    },
    NotFound(Vec<Wid>),
    Stale(Wid),
    Title(Wid, String),
    /// A frame job finished (or was superseded): (window, its sequence number).
    Applied(Wid, u64),
}

static OUTBOX: Mutex<Vec<Msg>> = Mutex::new(Vec::new());

fn post(m: Msg) {
    OUTBOX.lock().unwrap().push(m);
    crate::wake_main();
}

pub fn take_messages() -> Vec<Msg> {
    std::mem::take(&mut *OUTBOX.lock().unwrap())
}

pub fn has_messages() -> bool {
    !OUTBOX.lock().unwrap().is_empty()
}

fn worker(pid: i32, rx: Receiver<Job>) {
    let app = ax::app(pid);
    let mut obs: Option<Cf> = None;
    while let Ok(first) = rx.recv() {
        // drain what is queued; the newest frame per window wins, order kept otherwise
        let mut batch = vec![first];
        while let Ok(j) = rx.try_recv() {
            if let Job::Frame { wid, .. } = &j {
                let w = *wid;
                // superseded by a newer frame (main thread already overwrote inflight seq)
                batch.retain(|b| !matches!(b, Job::Frame { wid, .. } if *wid == w));
            }
            batch.push(j);
        }
        let frames = batch
            .iter()
            .filter(|j| matches!(j, Job::Frame { .. }))
            .count();
        // Chromium/Electron apps (and any app while an assistive tool is running) animate
        // or delay frame changes while "enhanced user interface" is on: switch it off
        // around our changes, as every macOS tiler does
        let enhanced = frames > 0
            && !ax::is_slow(pid)
            && ax::attr_bool(&app, "AXEnhancedUserInterface") == Some(true);
        if enhanced {
            ax::set_bool(&app, "AXEnhancedUserInterface", false);
        }
        for job in batch {
            match job {
                Job::Observe(cb, existing) => {
                    if obs.is_none() && !ax::is_slow(pid) {
                        obs = ax::observe_app(pid, cb);
                        if let Some(o) = obs.as_ref() {
                            for el in existing {
                                ax::watch_window(o, &el);
                            }
                        }
                    }
                    post(Msg::Observer(pid, obs.is_some()));
                }
                Job::Resolve(wanted) => resolve(pid, &app, obs.as_ref(), wanted),
                Job::Frame {
                    wid,
                    el,
                    rect,
                    resize,
                    seq,
                } => {
                    if ax::is_slow(pid) {
                        post(Msg::Applied(wid, seq));
                        continue; // the main loop notices the frame didn't land and retries
                    }
                    let fatal =
                        |e: AXError| e == kAXErrorInvalidUIElement || e == kAXErrorCannotComplete;
                    // size, position, size: an app may clamp the size against the screen
                    // edge at the old position
                    let mut err = kAXErrorSuccess;
                    if resize {
                        err = ax::set_size(&el, rect.size);
                    }
                    if !fatal(err) {
                        err = ax::set_position(&el, rect.origin);
                        if resize && !fatal(err) {
                            err = ax::set_size(&el, rect.size);
                        }
                    }
                    if err == kAXErrorInvalidUIElement {
                        post(Msg::Stale(wid));
                    }
                    post(Msg::Applied(wid, seq));
                }
                Job::Raise(el) => {
                    if !ax::is_slow(pid) {
                        ax::perform(&el, "AXRaise");
                    }
                }
                Job::Lift {
                    wid,
                    el,
                    over,
                    back,
                    focus_gen,
                    _guard,
                } => {
                    if !ax::is_slow(pid) && FOCUS_GEN.load(Ordering::Acquire) == focus_gen {
                        sky::lift(pid, wid, &el, over, back, || {
                            FOCUS_GEN.load(Ordering::Acquire) == focus_gen
                        });
                    }
                }
                Job::Close(el) => {
                    ax::close(&el);
                }
                Job::Title(wid, el) => {
                    if !ax::is_slow(pid) {
                        if let Some(t) = ax::attr_string(&el, "AXTitle") {
                            post(Msg::Title(wid, t));
                        }
                    }
                }
            }
        }
        if enhanced {
            ax::set_bool(&app, "AXEnhancedUserInterface", true);
        }
    }
    if let Some(o) = obs {
        ax::unobserve(&o);
    }
}

fn resolve(pid: i32, app: &Cf, obs: Option<&Cf>, wanted_frames: Vec<(Wid, CGRect)>) {
    let wanted: Vec<Wid> = wanted_frames.iter().map(|w| w.0).collect();
    let dbg = std::env::var_os("TESSEL_DEBUG").is_some();
    if ax::is_slow(pid) {
        if dbg {
            crate::log(format!("resolve {pid}: app marked slow"));
        }
        post(Msg::NotFound(wanted));
        return;
    }
    let list = match ax::windows(app) {
        Ok(l) => l,
        Err(e) => {
            if dbg {
                crate::log(format!("resolve {pid}: AXWindows error {e}"));
            }
            post(Msg::NotFound(wanted));
            return;
        }
    };
    if dbg {
        let ids: Vec<_> = list.iter().map(ax::window_id).collect();
        crate::log(format!("resolve {pid}: want {wanted:?}, AXWindows {ids:?}"));
    }
    let mut missing: HashSet<Wid> = wanted.iter().copied().collect();
    let mut found: Vec<(Wid, Cf)> = vec![];
    let mut anonymous: Vec<Cf> = vec![];
    for el in list {
        match ax::window_id(&el) {
            Some(wid) => {
                if missing.remove(&wid) {
                    found.push((wid, el));
                }
            }
            None => anonymous.push(el),
        }
    }
    // elements whose window id can't be read: match them by their exact frame
    for el in anonymous {
        if missing.is_empty() {
            break;
        }
        let (Some(p), Some(sz)) = (ax::position(&el), ax::size(&el)) else {
            continue;
        };
        let same = |r: &CGRect| {
            (r.origin.x - p.x).abs() < 1.0
                && (r.origin.y - p.y).abs() < 1.0
                && (r.size.width - sz.width).abs() < 1.0
                && (r.size.height - sz.height).abs() < 1.0
        };
        let cands: Vec<Wid> = wanted_frames
            .iter()
            .filter(|(w, r)| missing.contains(w) && same(r))
            .map(|x| x.0)
            .collect();
        if let [wid] = cands[..] {
            missing.remove(&wid);
            found.push((wid, el));
        }
    }
    for (wid, el) in found {
        let role = ax::attr_string(&el, "AXRole").unwrap_or_default();
        let subrole = ax::attr_string(&el, "AXSubrole").unwrap_or_default();
        let title = ax::attr_string(&el, "AXTitle").unwrap_or_default();
        let resizable = ax::settable(&el, "AXSize");
        if let Some(o) = obs {
            ax::watch_window(o, &el);
        }
        post(Msg::Resolved {
            pid,
            wid,
            el,
            role,
            subrole,
            title,
            resizable,
        });
    }
    if !missing.is_empty() {
        if dbg {
            crate::log(format!(
                "resolve {pid}: {missing:?} not among {} listed",
                wanted.len()
            ));
        }
        post(Msg::NotFound(missing.into_iter().collect()));
    }
}

// ---------------------------------------------------------------------- platform

struct App {
    tx: Sender<Job>,
    name: String,
    observed: bool,
    observing: bool,
    next_observe: f64,
}

pub struct PWin {
    pub pid: i32,
    pub el: Cf,
    pub title: String,
    pub kind: Kind,
}

pub struct Platform {
    apps: HashMap<i32, App>,
    pub wins: HashMap<Wid, PWin>,
    /// Lookups in progress: when requested.
    resolving: HashMap<Wid, f64>,
    /// Lookups that failed: (retry after, tries).
    not_found: HashMap<Wid, (f64, u32)>,
    /// Windows that aren't real windows (menus, popovers, unknown subroles).
    ignored: HashSet<Wid>,
    pid_of: HashMap<Wid, i32>,
    last_spaces: Vec<u64>,
    pub focused: Option<Wid>,
    pub focus_dirty: bool,
    last_focus_read: f64,
    self_pid: i32,
    last_prune: f64,
    callback: AXObserverCallback,
    /// Windows their app said were destroyed or minimized: out of the layout at once,
    /// though the window server still shows them during the close / genie animation.
    gone: HashMap<Wid, f64>,
    /// Frames handed to a worker and not applied yet: window -> latest sequence number.
    inflight: HashMap<Wid, u64>,
    /// When each in-flight frame was sent, and how long landed ones took (timing log).
    sent_at: HashMap<Wid, f64>,
    pub landed: Vec<(Wid, f64)>,
    seq: u64,
    /// Testing: manage only this app's windows and never touch focus elsewhere
    /// (TESSEL_SANDBOX_PID), so a dev daemon can run next to the real setup.
    pub sandbox: Option<i32>,
}

impl Platform {
    pub fn new(callback: AXObserverCallback) -> Platform {
        Platform {
            apps: HashMap::new(),
            wins: HashMap::new(),
            resolving: HashMap::new(),
            not_found: HashMap::new(),
            ignored: HashSet::new(),
            pid_of: HashMap::new(),
            last_spaces: vec![],
            focused: None,
            focus_dirty: true,
            last_focus_read: 0.0,
            self_pid: std::process::id() as i32,
            last_prune: 0.0,
            callback,
            inflight: HashMap::new(),
            sent_at: HashMap::new(),
            landed: vec![],
            seq: 0,
            gone: HashMap::new(),
            sandbox: std::env::var("TESSEL_SANDBOX_PID")
                .ok()
                .and_then(|v| v.parse().ok()),
        }
    }

    /// Start tracking an app (worker thread, observer).
    pub fn ensure_app(&mut self, pid: i32) {
        if pid <= 0 || pid == self.self_pid {
            return;
        }
        let t = ax::now();
        let existing: Vec<Cf> = self
            .wins
            .values()
            .filter(|w| w.pid == pid)
            .map(|w| w.el.clone())
            .collect();
        if let Some(a) = self.apps.get_mut(&pid) {
            if !a.observed && !a.observing && t >= a.next_observe {
                a.observing = true;
                let _ = a.tx.send(Job::Observe(self.callback, existing));
            }
            if a.name.is_empty() {
                a.name = app_name(pid);
            }
            return;
        }
        let (tx, rx) = channel();
        if std::thread::Builder::new()
            .name(format!("app-{pid}"))
            .spawn(move || worker(pid, rx))
            .is_err()
        {
            return;
        }
        let _ = tx.send(Job::Observe(self.callback, existing));
        self.apps.insert(
            pid,
            App {
                tx,
                name: app_name(pid),
                observed: false,
                observing: true,
                next_observe: t + 2.0,
            },
        );
    }

    /// The app quit.
    pub fn forget_app(&mut self, pid: i32) {
        self.apps.remove(&pid); // dropping the sender ends its worker
        let gone: Vec<Wid> = self
            .pid_of
            .iter()
            .filter(|(_, &p)| p == pid)
            .map(|(&w, _)| w)
            .collect();
        for w in gone {
            self.inflight.remove(&w);
            self.sent_at.remove(&w);
            self.resolving.remove(&w);
            self.not_found.remove(&w);
            self.ignored.remove(&w);
            self.gone.remove(&w);
        }
        self.wins.retain(|_, w| w.pid != pid);
        self.pid_of.retain(|_, p| *p != pid);
        ax::forget_slow(pid);
    }

    fn send(&mut self, pid: i32, job: Job) -> bool {
        self.ensure_app(pid);
        if let Some(a) = self.apps.get(&pid) {
            if a.tx.send(job).is_ok() {
                return true;
            }
            self.apps.remove(&pid);
        }
        false
    }

    pub fn handle_messages(&mut self) {
        let t = ax::now();
        for m in take_messages() {
            match m {
                Msg::Observer(pid, ok) => {
                    if let Some(a) = self.apps.get_mut(&pid) {
                        a.observing = false;
                        a.observed = ok;
                        a.next_observe = t + 2.0;
                    }
                }
                Msg::Resolved {
                    pid,
                    wid,
                    el,
                    role,
                    subrole,
                    title,
                    resizable,
                } => {
                    self.resolving.remove(&wid);
                    self.not_found.remove(&wid);
                    let kind = match (role.as_str(), subrole.as_str()) {
                        ("AXWindow", "AXStandardWindow") if resizable => Kind::Tile,
                        (
                            "AXWindow",
                            "AXStandardWindow" | "AXDialog" | "AXSystemDialog" | "AXFloatingWindow",
                        ) if !resizable => Kind::Fixed,
                        ("AXWindow", "AXDialog" | "AXSystemDialog" | "AXFloatingWindow") => {
                            Kind::Float
                        }
                        _ => {
                            self.ignored.insert(wid);
                            continue;
                        }
                    };
                    self.wins.insert(
                        wid,
                        PWin {
                            pid,
                            el,
                            title,
                            kind,
                        },
                    );
                }
                Msg::NotFound(wids) => {
                    for w in wids {
                        self.resolving.remove(&w);
                        let tries = self.not_found.get(&w).map(|x| x.1).unwrap_or(0) + 1;
                        // a new window is often listed by the window server a moment before
                        // its app lists it: retry soon, then back off
                        let wait = match tries {
                            1 => 0.03,
                            2 => 0.08,
                            3 => 0.2,
                            4 => 0.5,
                            5 => 1.5,
                            _ => 5.0,
                        };
                        self.not_found.insert(w, (t + wait, tries));
                    }
                }
                Msg::Stale(w) => {
                    crate::log(format!(
                        "window {w}: stale AX reference, looking it up again"
                    ));
                    self.wins.remove(&w);
                }
                Msg::Applied(w, seq) => {
                    if self.inflight.get(&w) == Some(&seq) {
                        self.inflight.remove(&w);
                        if let Some(t) = self.sent_at.remove(&w) {
                            if self.landed.len() < 256 {
                                self.landed.push((w, ax::now() - t));
                            }
                        }
                    }
                }
                Msg::Title(w, title) => {
                    if let Some(x) = self.wins.get_mut(&w) {
                        x.title = title;
                    }
                }
            }
        }
    }

    /// Which of our windows an AX element is (for notifications about dying windows,
    /// whose window id may no longer be readable).
    pub fn wid_for_element(&self, el: AXUIElementRef) -> Option<Wid> {
        if el.is_null() {
            return None;
        }
        let mut wid = 0u32;
        if unsafe { _AXUIElementGetWindow(el, &mut wid) } == kAXErrorSuccess && wid != 0 {
            return Some(wid);
        }
        let mut pid = 0;
        unsafe { AXUIElementGetPid(el, &mut pid) };
        self.wins
            .iter()
            .find(|(_, x)| x.pid == pid && unsafe { CFEqual(x.el.0, el) } != 0)
            .map(|(&w, _)| w)
    }

    /// The app announced a new window: look up its unresolved windows again now.
    pub fn retry_app(&mut self, pid: i32) {
        let ws: Vec<Wid> = self
            .not_found
            .keys()
            .copied()
            .filter(|w| self.pid_of.get(w) == Some(&pid))
            .collect();
        for w in ws {
            self.not_found.remove(&w);
        }
    }

    /// The app destroyed or minimized the window: leave it out from now on.
    pub fn mark_gone(&mut self, wid: Wid) {
        if self.wins.contains_key(&wid) {
            self.gone.insert(wid, ax::now());
        }
    }

    /// Deminiaturized: back in.
    pub fn unmark_gone(&mut self, wid: Wid) {
        self.gone.remove(&wid);
    }

    /// A window's title may have changed (notification from its app).
    pub fn refresh_title(&mut self, wid: Wid) {
        if let Some(x) = self.wins.get(&wid) {
            let (pid, el) = (x.pid, x.el.clone());
            self.send(pid, Job::Title(wid, el));
        }
    }

    fn read_focus(&mut self) {
        let t = ax::now();
        if !self.focus_dirty && t - self.last_focus_read < 0.5 {
            return;
        }
        self.last_focus_read = t;
        self.focus_dirty = false;
        let Some(pid) = sky::front_pid() else { return };
        if self.sandbox.is_some_and(|s| s != pid) {
            self.focused = None;
            return;
        }
        if pid == self.self_pid || ax::is_slow(pid) {
            return;
        }
        self.ensure_app(pid);
        let app = ax::app(pid);
        match ax::attr_result(&app, "AXFocusedWindow") {
            Ok(w) => self.focused = ax::window_id(&w),
            Err(e) if e == kAXErrorCannotComplete => {} // slow: keep what we had
            Err(_) => self.focused = None,
        }
    }

    pub fn snapshot(&mut self) -> Snapshot {
        self.handle_messages();
        let t = ax::now();
        let spaces = sky::spaces();
        let mut active: Vec<u64> = spaces
            .iter()
            .filter(|s| s.is_current && s.desktop.is_some())
            .map(|s| s.id)
            .collect();
        active.sort_unstable();
        let native_space_changed = !self.last_spaces.is_empty() && active != self.last_spaces;
        self.last_spaces = active.clone();
        let mut seen = HashSet::new();
        let mut windows = vec![];
        let mut pending = vec![];
        let mut lookups: HashMap<i32, Vec<(Wid, CGRect)>> = HashMap::new();
        let listed: Vec<Wid> = active
            .iter()
            .flat_map(|sid| sky::space_windows(*sid))
            .collect();
        // a window marked gone has finished its close / minimize animation once the window
        // server stops showing it: drop the mark, and its element (if it ever comes back,
        // from the tray or the Dock, it is looked up fresh)
        let visible: HashSet<Wid> = listed.iter().copied().collect();
        let ended: Vec<Wid> = self
            .gone
            .keys()
            .copied()
            .filter(|w| !visible.contains(w))
            .collect();
        for w in ended {
            self.gone.remove(&w);
            self.wins.remove(&w);
        }
        for wid in listed {
            if let Some(&since) = self.gone.get(&wid) {
                if t - since < 1.5 {
                    seen.insert(wid);
                    continue;
                }
                // still on screen long after its element died: the app gave the
                // window a new element (seen with tray apps). Look it up again.
                self.gone.remove(&wid);
                self.wins.remove(&wid);
            }
            if !seen.insert(wid) || self.ignored.contains(&wid) {
                continue;
            }
            let pid = match self.pid_of.get(&wid) {
                Some(&p) => p,
                None => match sky::window_pid(wid) {
                    Some(p) => {
                        self.pid_of.insert(wid, p);
                        p
                    }
                    None => continue,
                },
            };
            if pid == self.self_pid || self.sandbox.is_some_and(|s| s != pid) {
                continue;
            }
            if let Some(x) = self.wins.get(&wid) {
                let Some(b) = sky::window_bounds(wid) else {
                    continue;
                };
                let app = self
                    .apps
                    .get(&pid)
                    .map(|a| a.name.clone())
                    .unwrap_or_default();
                windows.push(WinInfo {
                    wid,
                    pid,
                    app,
                    title: x.title.clone(),
                    bounds: to_rect(b),
                    kind: x.kind,
                });
                continue;
            }
            if let Some(&asked) = self.resolving.get(&wid) {
                if t - asked < 2.0 {
                    pending.push(wid);
                    continue;
                }
            }
            if let Some(&(retry, _)) = self.not_found.get(&wid) {
                if t < retry {
                    continue; // not managed meanwhile: no tile kept for it
                }
            }
            if ax::is_slow(pid) {
                continue;
            }
            let Some(b) = sky::window_bounds(wid) else {
                continue;
            };
            self.resolving.insert(wid, t);
            lookups.entry(pid).or_default().push((wid, b));
            pending.push(wid);
        }
        for (pid, frames) in lookups {
            let wids: Vec<Wid> = frames.iter().map(|&(w, _)| w).collect();
            if !self.send(pid, Job::Resolve(frames)) {
                for w in wids {
                    self.resolving.remove(&w);
                }
            }
        }
        if t - self.last_prune > 3.0 {
            self.last_prune = t;
            self.prune();
        }
        self.read_focus();
        if self.sandbox.is_some() && self.focused.is_some_and(|f| !self.wins.contains_key(&f)) {
            self.focused = None;
        }
        let m = sky::mouse_location();
        Snapshot {
            now: t,
            monitors: monitors(),
            windows,
            pending,
            focused: self.focused,
            mouse_down: sky::mouse_button_down() || crate::mouse::dragging(),
            mouse: Point { x: m.x, y: m.y },
            native_space_changed,
            in_flight: self.inflight.keys().copied().collect(),
        }
    }

    /// Forget windows that no longer exist anywhere.
    fn prune(&mut self) {
        let mut cache: HashMap<Wid, bool> = HashMap::new();
        let mut alive = |w: &Wid| *cache.entry(*w).or_insert_with(|| sky::window_bounds(*w).is_some());
        self.wins.retain(|w, _| alive(w));
        self.pid_of.retain(|w, _| alive(w));
        self.not_found.retain(|w, _| alive(w));
        self.ignored.retain(|w| alive(w));
        self.resolving.retain(|w, _| alive(w));
        self.inflight.retain(|w, _| alive(w));
        self.sent_at.retain(|w, _| alive(w));
        // a minimized window comes back with Deminiaturized; a destroyed one vanishes. Keep
        // marks only while the window server still has the window.
        self.gone.retain(|w, _| alive(w));
        let live: HashSet<i32> = self.pid_of.values().copied().collect();
        let dead: Vec<i32> = self
            .apps
            .keys()
            .copied()
            .filter(|p| !live.contains(p) && unsafe { kill(*p, 0) } != 0)
            .collect();
        for p in dead {
            self.forget_app(p);
        }
    }

    pub fn frames_in_flight(&self) -> bool {
        !self.inflight.is_empty()
    }

    /// Carry out the model's effects. Never blocks on an app.
    pub fn apply(&mut self, fx: Vec<Effect>) {
        for e in fx {
            if let Some(sb) = self.sandbox {
                // never take focus from the user while testing; record it instead
                match e {
                    Effect::Lift { wid, pid, .. } if pid == sb => {
                        if let Some(el) = self.wins.get(&wid).map(|x| x.el.clone()) {
                            self.send(pid, Job::Raise(el));
                        }
                        continue;
                    }
                    Effect::Focus { wid, pid } | Effect::FocusNoRaise { wid, pid } if pid == sb => {
                        self.focused = Some(wid);
                        if let Some(el) = self.wins.get(&wid).map(|x| x.el.clone()) {
                            self.send(pid, Job::Raise(el));
                        }
                        continue;
                    }
                    Effect::Focus { .. }
                    | Effect::FocusNoRaise { .. }
                    | Effect::Lift { .. }
                    | Effect::FocusNothing
                    | Effect::Hook(_) => {
                        if matches!(e, Effect::FocusNothing) {
                            self.focused = None;
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            match e {
                Effect::Frame {
                    wid,
                    pid,
                    rect,
                    resize,
                } => {
                    let Some(el) = self.wins.get(&wid).map(|x| x.el.clone()) else {
                        continue;
                    };
                    let r = CGRect {
                        origin: CGPoint {
                            x: rect.x,
                            y: rect.y,
                        },
                        size: CGSize {
                            width: rect.w,
                            height: rect.h,
                        },
                    };
                    self.seq += 1;
                    let seq = self.seq;
                    if self.send(
                        pid,
                        Job::Frame {
                            wid,
                            el,
                            rect: r,
                            resize,
                            seq,
                        },
                    ) {
                        self.inflight.insert(wid, seq);
                        self.sent_at.insert(wid, ax::now());
                    }
                }
                Effect::Focus { wid, pid } => {
                    FOCUS_GEN.fetch_add(1, Ordering::Release);
                    sky::focus_window(pid, wid);
                    self.focused = Some(wid);
                    self.focus_dirty = true;
                    if let Some(el) = self.wins.get(&wid).map(|x| x.el.clone()) {
                        self.send(pid, Job::Raise(el));
                    }
                }
                Effect::FocusNoRaise { wid, pid } => {
                    FOCUS_GEN.fetch_add(1, Ordering::Release);
                    let cur = self
                        .focused
                        .and_then(|f| self.wins.get(&f).map(|x| (x.pid, f)));
                    sky::focus_without_raise(pid, wid, cur);
                    self.focused = Some(wid);
                }
                Effect::Raise { wid, pid } => {
                    if let Some(el) = self.wins.get(&wid).map(|x| x.el.clone()) {
                        self.send(pid, Job::Raise(el));
                    }
                }
                Effect::Lift {
                    wid,
                    pid,
                    over,
                    back,
                } => {
                    if sky::popup_open() {
                        continue; // a menu is open: activating another app would close it
                    }
                    let Some(el) = self.wins.get(&wid).map(|x| x.el.clone()) else {
                        continue;
                    };
                    if LIFTING
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_err()
                    {
                        continue; // another lift is in flight; next pass will catch this one
                    }
                    let focus_gen = FOCUS_GEN.load(Ordering::Acquire);
                    // on the app's worker: it waits for the app, never the main loop
                    let back = back.map(|(bw, bpid)| (bpid, bw));
                    if self.send(
                        pid,
                        Job::Lift {
                            wid,
                            el,
                            over,
                            back,
                            focus_gen,
                            _guard: LiftGuard,
                        },
                    ) {
                        self.focused = Some(back.map_or(wid, |b| b.1));
                        self.focus_dirty = true;
                    }
                }
                Effect::Close { wid, pid } => {
                    if let Some(el) = self.wins.get(&wid).map(|x| x.el.clone()) {
                        self.send(pid, Job::Close(el));
                    }
                }
                Effect::FocusNothing => {
                    FOCUS_GEN.fetch_add(1, Ordering::Release);
                    // Finder with no window in front: the desktop has focus
                    let finder =
                        unsafe { tessel_pid_for_bundle(c"com.apple.finder".as_ptr() as *const u8) };
                    if finder > 0 {
                        sky::activate_without_windows(finder);
                    }
                    self.focus_dirty = true;
                }
                Effect::Hook(cmd) => crate::keys::spawn_shell(&cmd),
            }
        }
    }

    /// Before exit: apply frames synchronously (bounded), so nothing stays parked.
    pub fn apply_now(&mut self, fx: &[Effect]) {
        for e in fx {
            if let Effect::Frame {
                wid,
                pid,
                rect,
                resize,
            } = e
            {
                // slow apps too: bringing every parked window back matters more than a
                // quick exit (each call is bounded by the global AX timeout)
                let _ = pid;
                let Some(el) = self.wins.get(wid).map(|x| x.el.clone()) else {
                    continue;
                };
                ax::set_position(
                    &el,
                    CGPoint {
                        x: rect.x,
                        y: rect.y,
                    },
                );
                if *resize {
                    ax::set_size(
                        &el,
                        CGSize {
                            width: rect.w,
                            height: rect.h,
                        },
                    );
                }
            }
        }
    }

    pub fn debug(&self, wid: Wid) -> String {
        let pid = self.pid_of.get(&wid);
        let app = pid.and_then(|p| self.apps.get(p));
        format!(
            "wid {wid} pid {pid:?} app {:?} observed {:?} resolved {} title {:?} kind {:?} resolving {} not_found {:?} ignored {}\n",
            app.map(|a| a.name.as_str()),
            app.map(|a| a.observed),
            self.wins.contains_key(&wid),
            self.wins.get(&wid).map(|x| x.title.as_str()),
            self.wins.get(&wid).map(|x| x.kind),
            self.resolving.contains_key(&wid),
            self.not_found.get(&wid),
            self.ignored.contains(&wid),
        )
    }
}

/// `tessel rescue` (no daemon needed): move every window left in a hiding corner back
/// onto the main display.
pub fn rescue() -> usize {
    ax::set_global_timeout();
    let mons = monitors();
    let Some(main) = mons.first().cloned() else {
        return 0;
    };
    let mut n = 0;
    let mut by_pid: HashMap<i32, Vec<Wid>> = HashMap::new();
    for sp in sky::spaces().into_iter().filter(|s| s.is_current) {
        for w in sky::space_windows(sp.id) {
            let Some(b) = sky::window_bounds(w) else {
                continue;
            };
            let r = to_rect(b);
            let seen: f64 = mons.iter().map(|m| r.overlap_area(&m.frame)).sum();
            if seen < 0.1 * r.w * r.h {
                if let Some(pid) = sky::window_pid(w) {
                    by_pid.entry(pid).or_default().push(w);
                }
            }
        }
    }
    for (pid, wids) in by_pid {
        let app = ax::app(pid);
        let Ok(list) = ax::windows(&app) else {
            continue;
        };
        for el in list {
            if ax::window_id(&el).is_some_and(|w| wids.contains(&w)) {
                let v = main.visible;
                ax::set_position(
                    &el,
                    CGPoint {
                        x: v.x + 40.0 + 30.0 * (n % 10) as f64,
                        y: v.y + 40.0 + 30.0 * (n % 10) as f64,
                    },
                );
                n += 1;
            }
        }
    }
    n
}
