//! tessel: a tiling window manager for macOS, Hyprland style (dwindle layout, virtual
//! workspaces). `tessel daemon` runs it; any other arguments are a command for it.
mod ax;
mod cf;
mod config;
mod ffi;
mod geom;
mod keys;
mod layout;
mod model;
mod mouse;
mod platform;
mod setup;
mod sim;
mod sky;
mod tour;

use ffi::*;
use std::cell::RefCell;
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;

/// Pass interval while things are moving, and when all is quiet. AX notifications,
/// app launches and commands trigger a pass at once; polling is only the safety net.
const TICK_BUSY: f64 = 0.03;
const TICK_IDLE: f64 = 0.25;

pub fn log(msg: impl AsRef<str>) {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    eprintln!("[{t:.3}] {}", msg.as_ref());
}

/// An action being timed, from the key press (or command) until its windows have moved.
struct Timing {
    what: String,
    /// A workspace switch (logged when slow).
    ws: Option<usize>,
    t0: f64,
    /// key press until the main loop took it
    queued: f64,
    /// reading the screen (snapshot)
    snap: f64,
    /// the model working out what to do
    decided: f64,
}

struct Daemon {
    model: model::Model,
    plat: platform::Platform,
    busy_until: f64,
    /// The state file's contents as last written, and the login it belongs to.
    saved: String,
    session: String,
    /// What indicators show (`tessel workspaces` without window titles); the change
    /// notification is posted when it changes. `listed_buf` is reused each pass.
    listed: String,
    listed_buf: String,
    ffm_last: Option<layout::Wid>,
    /// The action being timed.
    timing: Option<Timing>,
    /// The last actions' timings, for `tessel perf`.
    perf: std::collections::VecDeque<String>,
    /// The config file as last loaded (modified time, size), a change seen but not yet
    /// loaded (reloaded once it stops changing), and when it was last checked.
    cfg_stamp: Option<(std::time::SystemTime, u64)>,
    cfg_changed: Option<(std::time::SystemTime, u64)>,
    cfg_checked: f64,
}

/// The config file's modified time and size (following a symlinked file or folder).
fn config_stamp() -> Option<(std::time::SystemTime, u64)> {
    let m = std::fs::metadata(config::path()).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// A macOS notification (config errors after an automatic reload).
fn notify(title: &str, text: &str) {
    let (title, text) = (title.to_string(), text.to_string());
    std::thread::spawn(move || {
        let _ = std::process::Command::new("/usr/bin/osascript")
            .args(["-e", "on run argv", "-e"])
            .arg("display notification (item 2 of argv) with title (item 1 of argv)")
            .args(["-e", "end run", &title, &text])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    });
}

thread_local! {
    static D: RefCell<Option<Daemon>> = const { RefCell::new(None) };
}
static TIMER: AtomicUsize = AtomicUsize::new(0);
static SOURCE: AtomicUsize = AtomicUsize::new(0);
static FFM_TIMER: AtomicUsize = AtomicUsize::new(0);
static FFM_POINT: Mutex<Option<(f64, f64)>> = Mutex::new(None);
static QUIT: AtomicBool = AtomicBool::new(false);
type Request = (String, Sender<Result<String, String>>);
static INBOX: Mutex<Vec<Request>> = Mutex::new(Vec::new());
/// Tessel commands from keyboard shortcuts (no one waits for a reply).
static KEYQ: Mutex<Vec<(String, f64)>> = Mutex::new(Vec::new());
/// Titles to refresh (AXTitleChanged), from the observer callback.
static TITLES: Mutex<Vec<layout::Wid>> = Mutex::new(Vec::new());

fn socket_path() -> String {
    // TESSEL_SOCKET: a second (test) daemon next to the real one
    std::env::var("TESSEL_SOCKET")
        .unwrap_or_else(|_| format!("/tmp/tessel_{}.sock", unsafe { getuid() }))
}

fn state_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".cache/tessel/state-v2")
}

fn with_d<R>(f: impl FnOnce(&mut Daemon) -> R) -> Option<R> {
    D.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// Run a pass very soon (coalesces bursts of notifications). Main thread only.
fn kick() {
    let t = TIMER.load(Ordering::Relaxed);
    if t != 0 {
        unsafe {
            // only ever earlier: pushing it back on every notification would starve passes
            let soon = CFAbsoluteTimeGetCurrent() + 0.002;
            if CFRunLoopTimerGetNextFireDate(t as CFRunLoopTimerRef) > soon {
                CFRunLoopTimerSetNextFireDate(t as CFRunLoopTimerRef, soon);
            }
        }
    }
}

/// Wake the main loop from any thread (worker results, IPC, signals).
pub fn wake_main() {
    let src = SOURCE.load(Ordering::Acquire);
    if src != 0 {
        unsafe {
            CFRunLoopSourceSignal(src as CFRunLoopSourceRef);
            CFRunLoopWakeUp(CFRunLoopGetMain());
        }
    }
}

/// The active shortcut mode's line of the `tessel workspaces` listing, if there is one.
fn push_mode(out: &mut String) {
    if let Some(m) = keys::mode() {
        out.push_str("mode\t");
        out.push_str(&m);
        out.push('\n');
    }
}

/// Is a saved state from another login than `session`? (One without a session line, from
/// tessel 2.2.0 or older, or an unknown session gets the benefit of the doubt.)
fn from_other_session(state: &str, session: &str) -> bool {
    let saved = state.lines().find_map(|l| l.strip_prefix("session ")).unwrap_or("");
    !saved.is_empty() && !session.is_empty() && saved != session
}

impl Daemon {
    fn pass(&mut self) {
        for w in std::mem::take(&mut *TITLES.lock().unwrap()) {
            self.plat.refresh_title(w);
        }
        let snap = self.plat.snapshot();
        let fx = self.model.reconcile(&snap);
        self.after(fx, &snap);
    }

    fn after(&mut self, fx: Vec<model::Effect>, snap: &model::Snapshot) {
        let moving = fx.iter().any(|e| matches!(e, model::Effect::Frame { .. }));
        if moving || !snap.pending.is_empty() || snap.mouse_down {
            self.busy_until = snap.now + 1.0;
        }
        for l in self.model.log.drain(..) {
            log(l);
        }
        self.plat.apply(fx);
        self.report_timing();
        self.save_state();
        self.post_changes();
        self.schedule_pass(snap.now);
    }

    /// Write the state file if anything in it changed (a restart picks up from it).
    fn save_state(&mut self) {
        let state = format!("session {}\n{}", self.session, self.model.serialize());
        if state == self.saved {
            return;
        }
        let path = state_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, &state)
            .and_then(|_| std::fs::rename(&tmp, &path))
            .is_ok()
        {
            self.saved = state;
        }
    }

    /// Tell menu bar indicators when what they show has changed.
    fn post_changes(&mut self) {
        self.model.write_signature(&mut self.listed_buf);
        push_mode(&mut self.listed_buf);
        if self.listed_buf != self.listed {
            std::mem::swap(&mut self.listed, &mut self.listed_buf);
            platform::notify_changed();
        }
    }

    /// Set the next safety-net pass, after the one whose snapshot was taken at `snap_at`.
    fn schedule_pass(&self, snap_at: f64) {
        let t = TIMER.load(Ordering::Relaxed);
        if t == 0 {
            return;
        }
        let now = ax::now(); // the run loop's clock
        let mut next = now + if snap_at < self.busy_until { TICK_BUSY } else { TICK_IDLE };
        // a window the app didn't list yet is looked up again right when it's due
        if let Some(at) = self.plat.next_retry_at(snap_at) {
            next = next.min(at.max(now + 0.002));
        }
        unsafe { CFRunLoopTimerSetNextFireDate(t as CFRunLoopTimerRef, next) };
    }

    /// Whether the config has bindings for this mode (or it's the normal one).
    fn check_mode(&self, m: &str) -> Result<(), String> {
        if m == keys::DEFAULT_MODE || self.model.cfg.binds.iter().any(|b| b.mode == m) {
            Ok(())
        } else {
            Err(format!("no mode {m:?} in the config"))
        }
    }

    fn command(&mut self, line: &str, key_at: Option<f64>) -> Result<String, String> {
        let mut args: Vec<&str> = line.split_whitespace().collect();
        let mut target = None;
        if args.first() != Some(&"bind") {
            if let Some(i) = args.iter().position(|a| *a == "--window") {
                target = Some(
                    args.get(i + 1)
                        .and_then(|v| v.parse().ok())
                        .ok_or("--window <id>")?,
                );
                args.drain(i..i + 2);
            }
        }
        match args.first().copied() {
            Some("reload") => {
                self.cfg_stamp = config_stamp();
                self.cfg_changed = None;
                let (cfg, errs) = config::Config::load();
                self.model.set_config(cfg);
                apply_mouse_settings(&self.model.cfg);
                keys::set(&self.model.cfg.binds);
                if !keys::tap_running() && keys::install(key_command) {
                    log(format!(
                        "keyboard shortcuts on ({} bindings)",
                        self.model.cfg.binds.len()
                    ));
                }
                self.pass();
                return if errs.is_empty() {
                    Ok("config reloaded\n".into())
                } else {
                    Err(errs.join("\n"))
                };
            }
            Some("keys") => return Ok(keys::listing()),
            // for `tessel tour`: how many modifier-drags have started
            Some("counters") => {
                return Ok(format!(
                    "grabs {}\n",
                    mouse::GRABS.load(std::sync::atomic::Ordering::Relaxed)
                ))
            }
            // runtime bindings (like `hyprctl keyword bind`); the config wins on reload
            Some("bind") => {
                let rest = line.trim_start().strip_prefix("bind").unwrap_or("").trim();
                let b = keys::parse_bind(rest)?;
                if let keys::Action::Mode(m) = &b.action {
                    self.check_mode(m)?;
                }
                let name = keys::combo_name(b.mods, &b.key);
                keys::upsert_bind(&mut self.model.cfg.binds, b);
                keys::set(&self.model.cfg.binds);
                return Ok(format!("bound {name}\n"));
            }
            Some("unbind") => {
                let (mods, key) = keys::parse_combo(args.get(1).ok_or("unbind <combo>")?)?;
                let before = self.model.cfg.binds.len();
                self.model.cfg.binds.retain(|b| !(b.mode.is_empty() && b.mods == mods && b.key == key));
                keys::set(&self.model.cfg.binds);
                let n = before - self.model.cfg.binds.len();
                return if n == 0 { Err("no such binding".into()) } else { Ok(format!("removed {n}\n")) };
            }
            Some("mode") => {
                let m = args.get(1).ok_or("mode <name|default>")?;
                self.check_mode(m)?;
                keys::set_mode(m);
                return Ok(String::new());
            }
            Some("workspaces" | "desktops") => {
                let mut out = self.model.listing();
                push_mode(&mut out);
                return Ok(out);
            }
            Some("perf") => {
                let mut out = String::from(
                    "recent actions (total from key press until the last window moved):\n",
                );
                for l in &self.perf {
                    out += l;
                    out.push('\n');
                }
                return Ok(out);
            }
            Some("debug") => {
                let w: layout::Wid = args
                    .get(1)
                    .and_then(|v| v.parse().ok())
                    .ok_or("debug <window id>")?;
                return Ok(self.plat.debug(w));
            }
            _ => {}
        }
        let t_main = ax::now();
        let started = key_at.unwrap_or(t_main);
        let is_ws = matches!(args.first().copied(), Some("workspace" | "desktop"));
        let timed = !matches!(args.first().copied(), Some("query" | "workspaces" | "desktops" | "reload"));
        // the focused window as of now (a hotkey right after a click must act on it)
        self.plat.focus_dirty = true;
        let snap = self.plat.snapshot();
        let t_snap = ax::now();
        let before = self.model.active_ws();
        let (res, fx) = self.model.command(&snap, &args, target);
        if timed {
            let after = self.model.active_ws();
            self.plat.landed.clear();
            self.timing = Some(Timing {
                what: args.join(" "),
                ws: (is_ws && after != before).then_some(after),
                t0: started,
                queued: t_main - started,
                snap: t_snap - t_main,
                decided: ax::now() - t_snap,
            });
        }
        self.after(fx, &snap);
        res
    }

    /// Reload the config when its file is saved (like Hyprland). Checked twice a second;
    /// loaded once the file has stopped changing, so a half-written save isn't read.
    fn watch_config(&mut self) {
        let now = ax::now();
        if now - self.cfg_checked < 0.5 {
            return;
        }
        self.cfg_checked = now;
        let stamp = config_stamp();
        if stamp.is_none() || stamp == self.cfg_stamp {
            self.cfg_changed = None;
            return;
        }
        if self.cfg_changed != stamp {
            self.cfg_changed = stamp;
            return;
        }
        match self.command("reload", None) {
            Ok(_) => log("config changed: reloaded"),
            Err(e) => {
                log(format!("config changed: reloaded with problems:\n{e}"));
                let first = e.lines().next().unwrap_or_default();
                let more = e.lines().count() - 1;
                let text = if more > 0 { format!("{first} (+{more} more: tessel reload)") } else { first.to_string() };
                notify("tessel config", &text);
            }
        }
    }

    /// Log a slow workspace switch: from the key press (or command) until the last window
    /// landed, and the slowest window.
    fn report_timing(&mut self) {
        let Some(t) = self.timing.as_ref() else {
            self.plat.landed.clear();
            return;
        };
        let now = ax::now();
        if self.plat.frames_in_flight() && now - t.t0 < 5.0 {
            return;
        }
        let t = self.timing.take().unwrap();
        let landed = std::mem::take(&mut self.plat.landed);
        let ms = |s: f64| s * 1000.0;
        let total = now - t.t0;
        let slowest = landed
            .iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(w, s, ax)| {
                let app = self.model.wins.get(w).map_or("?", |x| x.app.as_str());
                format!(", slowest {app} {:.0} ms ({:.0} in AX)", ms(*s), ms(*ax))
            })
            .unwrap_or_default();
        let line = format!(
            "{:>5.0} ms  {}: key->tessel {:.1}, look {:.1}, decide {:.1}, {} window moves{slowest}",
            ms(total),
            t.what,
            ms(t.queued),
            ms(t.snap),
            ms(t.decided),
            landed.len()
        );
        if self.perf.len() >= 40 {
            self.perf.pop_front();
        }
        self.perf.push_back(line);
        if let Some(ws) = t.ws {
            if total >= 0.25 {
                log(format!(
                    "slow workspace switch to {ws}: {:.0} ms, {} window moves{slowest}",
                    ms(total),
                    landed.len()
                ));
            }
        }
    }

    /// Focus follows mouse (debounced pointer position).
    fn pointer(&mut self, p: CGPoint) {
        if sky::popup_open() {
            return; // a menu is open: focus must not move under it
        }
        let w = sky::window_at(p);
        let managed = w.filter(|w| self.model.wins.contains_key(w));
        if managed.is_none() || managed == self.ffm_last {
            self.ffm_last = managed;
            return;
        }
        self.ffm_last = managed;
        let snap = self.plat.snapshot();
        let fx = self.model.pointer_over(&snap, managed);
        self.after(fx, &snap);
    }

    /// Modifier + click: the managed, visible window under the pointer, focused, with
    /// its AX element and frame (the tap moves it while dragging).
    fn grab(&mut self, p: CGPoint) -> Option<(cf::Cf, CGRect)> {
        let w = sky::window_at(p)?;
        let x = self.model.wins.get(&w)?;
        if x.hidden {
            return None;
        }
        let el = self.plat.wins.get(&w)?.el.clone();
        let b = sky::window_bounds(w)?;
        let pid = x.pid;
        self.plat.apply(vec![model::Effect::Focus { wid: w, pid }]);
        Some((el, b))
    }
}

fn apply_mouse_settings(cfg: &config::Config) {
    mouse::set_settings(cfg.mouse_modifier, cfg.focus_follows_mouse);
}

// ---------------------------------------------------------------- callbacks

extern "C" fn ax_callback(
    _o: AXObserverRef,
    el: AXUIElementRef,
    n: CFStringRef,
    _refcon: *mut c_void,
) {
    let name = cf::to_string(n).unwrap_or_default();
    match name.as_str() {
        "AXFocusedWindowChanged" | "AXApplicationActivated" | "AXMainWindowChanged" => {
            with_d(|d| d.plat.focus_dirty = true);
        }
        "AXWindowCreated" if !el.is_null() => {
            let mut pid = 0;
            unsafe { AXUIElementGetPid(el, &mut pid) };
            // look at the new window right away, from the element the app handed us
            with_d(|d| {
                d.busy_until = d.busy_until.max(ax::now() + 1.0);
                d.plat.inspect_element(pid, el);
            });
        }
        "AXUIElementDestroyed" | "AXWindowMiniaturized" => {
            with_d(|d| {
                if let Some(w) = d.plat.wid_for_element(el) {
                    d.plat.mark_gone(w);
                }
            });
        }
        "AXWindowDeminiaturized" => {
            with_d(|d| {
                if let Some(w) = d.plat.wid_for_element(el) {
                    d.plat.unmark_gone(w);
                }
            });
        }
        "AXTitleChanged" if !el.is_null() => {
            let mut wid = 0u32;
            if unsafe { _AXUIElementGetWindow(el, &mut wid) } == kAXErrorSuccess && wid != 0 {
                let mut titles = TITLES.lock().unwrap();
                if !titles.contains(&wid) {
                    titles.push(wid);
                }
            }
        }
        _ => {}
    }
    kick();
}

/// NSWorkspace / screen events from the AppKit shim (main thread).
extern "C" fn app_event(kind: i32, pid: i32) {
    if kind == 9 {
        // keyboard layout changed: letters may sit on other keys now (no pass needed)
        with_d(|d| keys::set(&d.model.cfg.binds));
        return;
    }
    with_d(|d| {
        match kind {
            1 => d.plat.ensure_app(pid), // launched: observe before its first window
            2 => d.plat.forget_app(pid), // terminated
            // activated / desktop / displays / wake / hidden / shown: re-read focus (the
            // pass this kicks re-reads displays and windows anyway)
            3..=8 => d.plat.focus_dirty = true,
            _ => {}
        }
        d.busy_until = ax::now() + 2.0; // its first window may come before its observer
    });
    kick();
}

extern "C" fn tick(_t: CFRunLoopTimerRef, _info: *mut c_void) {
    with_d(|d| {
        d.watch_config();
        d.pass()
    });
}

extern "C" fn ffm_tick(_t: CFRunLoopTimerRef, _info: *mut c_void) {
    if let Some((x, y)) = FFM_POINT.lock().unwrap().take() {
        with_d(|d| d.pointer(CGPoint { x, y }));
    }
}

/// A keyboard shortcut's tessel command (from the key tap thread).
fn key_command(line: String) {
    let mut q = KEYQ.lock().unwrap();
    // a stalled main loop must not run a long backlog of held-key repeats later
    if q.len() < 16 {
        q.push((line, ax::now()));
    }
    drop(q);
    wake_main();
}

fn hook_grab(p: CGPoint) -> Option<(cf::Cf, CGRect)> {
    let grabbed = with_d(|d| d.grab(p)).flatten();
    if grabbed.is_some() {
        kick(); // ensure a pass observes mouse_down even during a quick drag
    }
    grabbed
}
fn hook_move(p: CGPoint) {
    *FFM_POINT.lock().unwrap() = Some((p.x, p.y));
    let t = FFM_TIMER.load(Ordering::Relaxed);
    if t != 0 {
        unsafe {
            CFRunLoopTimerSetNextFireDate(
                t as CFRunLoopTimerRef,
                CFAbsoluteTimeGetCurrent() + 0.015,
            )
        };
    }
}
fn hook_up() {
    kick();
}

/// Main-loop source: IPC requests, worker results, quit.
extern "C" fn inbox(_info: *mut c_void) {
    if QUIT.load(Ordering::SeqCst) {
        shutdown();
    }
    let jobs: Vec<_> = std::mem::take(&mut *INBOX.lock().unwrap());
    let keyed: Vec<_> = std::mem::take(&mut *KEYQ.lock().unwrap());
    if jobs.is_empty() && keyed.is_empty() {
        kick(); // worker results: a pass picks them up
        return;
    }
    with_d(|d| {
        for (line, at) in keyed {
            if let Err(e) = d.command(&line, Some(at)) {
                log(format!("key: {line}: {e}"));
            }
        }
        for (line, reply) in jobs {
            let _ = reply.send(d.command(&line, None));
        }
    });
    if platform::has_messages() {
        kick();
    }
}

/// SIGTERM/SIGINT: bring every parked window back on screen, then exit. (Restarting
/// restores the workspaces from the saved state.)
fn shutdown() {
    with_d(|d| {
        let snap = d.plat.snapshot();
        let _ = d.model.reconcile(&snap);
        let fx = d.model.unhide_all();
        log(format!(
            "exiting: bringing {} hidden window(s) back",
            fx.len()
        ));
        d.plat.apply_now(&fx);
    });
    let _ = std::fs::remove_file(socket_path());
    std::process::exit(0);
}

fn serve(listener: UnixListener) {
    for stream in listener.incoming().flatten() {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut line = String::new();
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
            let mut r = BufReader::new((&stream).take(64 * 1024));
            if r.read_line(&mut line).is_err() || line.trim().is_empty() {
                return; // a bare connect (the "already running" probe)
            }
            let (tx, rx) = channel();
            INBOX.lock().unwrap().push((line.trim().to_string(), tx));
            wake_main();
            let msg = match rx.recv_timeout(std::time::Duration::from_secs(3)) {
                Ok(Ok(s)) => format!("ok\n{s}"),
                Ok(Err(e)) => format!("err\n{e}"),
                Err(_) => "err\ntimed out".to_string(),
            };
            let _ = (&stream).write_all(msg.as_bytes());
        });
    }
}

extern "C" {
    fn tessel_app_init(cb: extern "C" fn(i32, i32));
    fn tessel_app_run();
    fn tessel_regular_apps(pids: *mut i32, max: i32) -> i32;
    fn pthread_sigmask(how: i32, set: *const u32, old: *mut u32) -> i32;
    fn sigwait(set: *const u32, sig: *mut i32) -> i32;
}

/// Signals go to a thread that tells the main loop (no work in a signal handler).
fn catch_signals() {
    // SIGHUP 1, SIGINT 2, SIGTERM 15 (macOS sigset_t is a 32-bit mask)
    let bit = |sig: u32| 1u32 << (sig - 1);
    let set: u32 = bit(1) | bit(2) | bit(15);
    unsafe {
        pthread_sigmask(1 /* SIG_BLOCK */, &set, ptr::null_mut())
    };
    std::thread::spawn(move || loop {
        let mut sig = 0;
        if unsafe { sigwait(&set, &mut sig) } == 0 {
            QUIT.store(true, Ordering::SeqCst);
            wake_main();
        }
    });
}

fn wait_for_permission() {
    if ax::trusted(false) {
        return;
    }
    let marker = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".cache/tessel/prompted");
    if !marker.exists() {
        let _ = std::fs::create_dir_all(marker.parent().unwrap());
        let _ = std::fs::write(&marker, "");
        ax::trusted(true);
    }
    log("waiting for Accessibility permission (System Settings > Privacy & Security > Accessibility > Tessel)");
    for _ in 0..10 {
        if QUIT.load(Ordering::SeqCst) {
            std::process::exit(0);
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
        if ax::trusted(false) {
            log("permission granted");
            return;
        }
    }
    std::process::exit(1); // launchd starts a fresh process, which re-checks
}

fn daemon() {
    catch_signals(); // before any thread exists, so every thread inherits the mask
    wait_for_permission();
    let path = socket_path();
    if UnixStream::connect(&path).is_ok() {
        log("already running");
        std::process::exit(1);
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap_or_else(|e| {
        log(format!("cannot bind {path}: {e}"));
        std::process::exit(1)
    });
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    ax::set_global_timeout();
    let (cfg, errs) = config::Config::load();
    for e in errs {
        log(format!("config: {e}"));
    }
    apply_mouse_settings(&cfg);
    let mut m = model::Model::new(cfg);
    let session = platform::login_session();
    if let Ok(text) = std::fs::read_to_string(state_path()) {
        m.load(&text);
        if from_other_session(&text, &session) {
            log("new login: keeping the workspaces' layouts, not which windows were on them");
            m.forget_windows();
        }
    }
    let mut plat = platform::Platform::new(ax_callback);
    unsafe { tessel_app_init(app_event) };
    let mut pids = [0i32; 512];
    let n = (unsafe { tessel_regular_apps(pids.as_mut_ptr(), 512) }.max(0) as usize).min(512);
    for &pid in &pids[..n] {
        plat.ensure_app(pid);
    }
    log(format!(
        "tessel {} starting; {} apps",
        env!("CARGO_PKG_VERSION"),
        n
    ));
    D.with(|c| {
        *c.borrow_mut() = Some(Daemon {
            model: m,
            plat,
            busy_until: ax::now() + 3.0,
            saved: String::new(),
            session,
            listed: String::new(),
            listed_buf: String::new(),
            ffm_last: None,
            timing: None,
            perf: std::collections::VecDeque::new(),
            cfg_stamp: config_stamp(),
            cfg_changed: None,
            cfg_checked: 0.0,
        })
    });
    // Set up main-loop source and timers before starting taps / IPC server so no early wakeup is lost.
    unsafe {
        let mut sctx = CFRunLoopSourceContext {
            version: 0,
            info: ptr::null_mut(),
            retain: ptr::null(),
            release: ptr::null(),
            copy_description: ptr::null(),
            equal: ptr::null(),
            hash: ptr::null(),
            schedule: ptr::null(),
            cancel: ptr::null(),
            perform: inbox,
        };
        let src = CFRunLoopSourceCreate(ptr::null(), 0, &mut sctx);
        CFRunLoopAddSource(CFRunLoopGetMain(), src, kCFRunLoopCommonModes);
        SOURCE.store(src as usize, Ordering::Release);
        let mut tctx = CFRunLoopTimerContext {
            version: 0,
            info: ptr::null_mut(),
            retain: ptr::null(),
            release: ptr::null(),
            copy_description: ptr::null(),
        };
        // the interval is only a fallback: every pass sets the next fire date itself
        let timer = CFRunLoopTimerCreate(
            ptr::null(),
            CFAbsoluteTimeGetCurrent() + 0.3,
            1.0,
            0,
            0,
            tick,
            &mut tctx,
        );
        CFRunLoopAddTimer(CFRunLoopGetMain(), timer, kCFRunLoopCommonModes);
        TIMER.store(timer as usize, Ordering::Relaxed);
        let ffm = CFRunLoopTimerCreate(
            ptr::null(),
            CFAbsoluteTimeGetCurrent() + 1e9,
            1e9,
            0,
            0,
            ffm_tick,
            &mut tctx,
        );
        CFRunLoopAddTimer(CFRunLoopGetMain(), ffm, kCFRunLoopCommonModes);
        FFM_TIMER.store(ffm as usize, Ordering::Relaxed);
    }
    if !mouse::install(mouse::Hooks {
        grab: hook_grab,
        on_move: hook_move,
        on_up: hook_up,
    }) {
        log("could not create the mouse event tap; mouse features disabled");
    }
    with_d(|d| keys::set(&d.model.cfg.binds));
    if !keys::input_monitoring(true) {
        log("keyboard shortcuts need Input Monitoring: System Settings > Privacy & Security > Input Monitoring > Tessel");
    }
    // a mode change: the next pass posts the change notification (menu bars show it)
    keys::on_mode_change(wake_main);
    if keys::install(key_command) {
        log(format!("keyboard shortcuts on ({} bindings)", with_d(|d| d.model.cfg.binds.len()).unwrap_or(0)));
    } else {
        log("could not create the keyboard event tap; shortcuts disabled");
    }
    // another tiling window manager fighting over the same windows looks like tessel
    // misbehaving: say so (off the main thread: it runs pgrep)
    std::thread::spawn(|| {
        let found = setup::rivals();
        for (what, stop) in &found {
            log(format!("another window manager is running: {what}; to stop it: {stop}"));
        }
        if let Some((what, stop)) = found.first() {
            let more = if found.len() > 1 {
                format!(" (+{} more; see /tmp/tessel.log)", found.len() - 1)
            } else {
                String::new()
            };
            notify("tessel", &format!("{what} is also running: stop it ({stop}){more}"));
        }
    });
    std::thread::spawn(move || serve(listener));
    if QUIT.load(Ordering::SeqCst) {
        shutdown();
    }
    unsafe { tessel_app_run() };
}

/// One request to the daemon: Ok(reply) or Err(message). None: the daemon isn't running.
pub fn request(line: &str) -> Option<Result<String, String>> {
    let mut s = UnixStream::connect(socket_path()).ok()?;
    // the daemon answers within 3 s (or says it timed out): never hang on a stuck one
    let _ = s.set_write_timeout(Some(std::time::Duration::from_secs(2)));
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let _ = writeln!(s, "{line}");
    let mut out = String::new();
    let _ = std::io::Read::read_to_string(&mut s, &mut out);
    if out.is_empty() {
        return Some(Err("tessel didn't answer (see /tmp/tessel.log)".into()));
    }
    let (status, body) = out.split_once('\n').unwrap_or((out.as_str(), ""));
    Some(if status == "ok" { Ok(body.to_string()) } else { Err(body.to_string()) })
}

/// `tessel edit`: open the config in the user's editor. A terminal editor ($VISUAL or
/// $EDITOR) runs here and the result is reloaded when it exits, with any problems shown;
/// otherwise the default text editor opens and the daemon reloads on each save.
fn edit_config() -> i32 {
    use std::io::IsTerminal;
    let path = config::path();
    if !path.exists() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(
            &path,
            "# tessel config: every setting is described in config/tesselrc.example\n\n",
        );
    }
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .ok()
        .filter(|e| !e.trim().is_empty());
    match editor {
        Some(ed) if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() => {
            // through the shell: EDITOR may carry arguments ("code --wait")
            let ok = std::process::Command::new("/bin/sh")
                .args(["-c", &format!("{ed} \"$1\""), "sh"])
                .arg(&path)
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                eprintln!("tessel: the editor ({ed}) failed");
                return 1;
            }
            match request("reload") {
                None => {
                    println!("saved; tessel isn't running, so it will be used next time it starts");
                    0
                }
                Some(Ok(_)) => {
                    println!("config reloaded");
                    0
                }
                Some(Err(e)) => {
                    eprintln!("config reloaded with problems:\n{e}");
                    1
                }
            }
        }
        _ => {
            let ok = std::process::Command::new("/usr/bin/open")
                .arg("-t")
                .arg(&path)
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                eprintln!("tessel: couldn't open {}", path.display());
                return 1;
            }
            println!(
                "opened {} in your text editor.\ntessel applies it each time you save; problems show as a notification (or run: tessel reload).",
                path.display()
            );
            0
        }
    }
}

fn client(args: &[String]) -> i32 {
    match request(&args.join(" ")) {
        None => {
            eprintln!("tessel: daemon not running (start it with ./install.sh, or see /tmp/tessel.log)");
            2
        }
        Some(Ok(body)) => {
            print!("{body}");
            0
        }
        Some(Err(body)) => {
            if !body.is_empty() {
                eprintln!("tessel: {body}");
            }
            1
        }
    }
}

const HELP: &str = "\
usage: tessel <command> [--window <id>]

window (the focused one, or --window <id>):
  focus <west|east|north|south>   move focus (crosses to the next display at the edge)
  focus next|prev                 cycle the workspace's windows (tiles, then floating ones)
  swap <dir>                      swap with the neighbouring tile (or move to that display)
  resize <dir> [px]               move the edge on that side (default 40px)
  float                           toggle floating
  zoom                            toggle full screen (tiled or floating)
  split                           toggle the split direction of its pair
  close                           close it
  send <n> [--follow]             move it to workspace n (silently, or follow it)

workspace:
  workspace <n|next|prev|back>    show workspace n (alias: desktop)
  layout <dwindle|stack|float|toggle-float|toggle-stack>
  balance | rotate | mirror [x|y]
  show <window id>                go to that window's workspace and focus it

config (~/.config/tessel/tesselrc; tessel reloads it whenever it's saved):
  edit                            open it in your editor ($VISUAL/$EDITOR, or TextEdit)
  reload                          re-read it now and show any problems

daemon:
  query [--json]                  workspaces, trees, windows (--json: for scripts)
  workspaces                      tab-separated listing for menu bar plugins
  keys                            keyboard shortcuts (bind lines) and how often each fired
  mode <name|default>             switch shortcut mode (bind ... mode <name>; Escape leaves)
  perf                            how long the last actions took, and which app was slowest
  bind <combo> [app <re>] <action> add a shortcut until the next reload (see tesselrc)
  unbind <combo>                  remove a combo's shortcuts until the next reload
  debug <window id>

getting started:
  tour                            interactive walk-through of every feature
  setup [--dry-run]               after `brew install`: install Tessel.app, start at login
  uninstall [--dry-run]           undo setup (keeps your config)

local (no daemon needed):
  daemon                          run the window manager
  rescue                          bring windows left in a hiding corner back on screen
  permission                      ask for Accessibility (run via Tessel.app)";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("daemon") => daemon(),
        Some("rescue") => {
            if !ax::trusted(false) {
                eprintln!("tessel rescue needs Accessibility permission for this terminal");
                std::process::exit(1);
            }
            println!("moved {} window(s) back on screen", platform::rescue());
        }
        Some("permission") => {
            // run through Tessel.app (open -n /Applications/Tessel.app --args permission):
            // asks for Accessibility for Tessel without managing any window, and records
            // the answer in ~/.cache/tessel/permission for scripts
            let ok = ax::trusted(args.get(1).map(String::as_str) != Some("--check"));
            let path = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
                .join(".cache/tessel/permission");
            let _ = std::fs::create_dir_all(path.parent().unwrap());
            let _ = std::fs::write(&path, if ok { "granted\n" } else { "denied\n" });
            println!("{}", if ok { "granted" } else { "denied" });
            std::process::exit(if ok { 0 } else { 1 });
        }
        Some("tour") => tour::run(),
        Some("edit") => std::process::exit(edit_config()),
        Some("setup") => std::process::exit(setup::setup(args.iter().any(|a| a == "--dry-run"))),
        Some("uninstall") => std::process::exit(setup::uninstall(args.iter().any(|a| a == "--dry-run"))),
        Some("--version") => println!("tessel {}", env!("CARGO_PKG_VERSION")),
        None | Some("-h") | Some("--help") | Some("help") => println!("{HELP}"),
        _ => std::process::exit(client(&args)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_state_belongs_to_one_login() {
        let s = platform::login_session();
        assert!(s.contains('/'), "{s:?}");
        assert_eq!(s, platform::login_session());
        assert!(!from_other_session("session A/1\nactive 1\n", "A/1"));
        assert!(from_other_session("session A/1\nactive 1\n", "A/2"));
        assert!(!from_other_session("active 1\n", "A/2"), "saved by 2.2.0");
        assert!(!from_other_session("session \nactive 1\n", "A/2"));
    }
}
