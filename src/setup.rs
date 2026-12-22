//! `tessel setup` / `tessel uninstall`: finish (or undo) a Homebrew install.
//!
//! Homebrew can't write to /Applications or start login agents, so the formula installs
//! the binary plus `share/tessel/` (the launcher app, the LaunchAgent and the example
//! config) and this puts them in place, like `./install.sh` does for a source checkout.
//!
//! The launcher app always starts `~/.local/bin/tessel`, which becomes a symlink to
//! Homebrew's stable `opt` path: `brew upgrade` updates tessel without touching the app,
//! so the Accessibility permission (tied to the app's signature) survives upgrades. The
//! app is only replaced, and re-signed, when the launcher itself changed.

use std::path::{Path, PathBuf};
use std::process::Command;

const LABEL: &str = "io.github.bumblebottom.tessel";
const APP: &str = "/Applications/Tessel.app";
const BAR_LABEL: &str = "io.github.bumblebottom.tessel.bar";
const BAR_APP: &str = "/Applications/TesselBar.app";

struct Ctx {
    dry: bool,
    home: PathBuf,
}

impl Ctx {
    fn step(&self, what: &str) {
        println!("{}{what}", if self.dry { "would: " } else { "" });
    }

    /// Run a command (unless dry); true if it succeeded.
    fn run(&self, what: &str, prog: &str, args: &[&str]) -> bool {
        self.step(what);
        self.dry
            || Command::new(prog)
                .args(args)
                .status()
                .is_ok_and(|s| s.success())
    }

    fn agent_plist(&self, label: &str) -> PathBuf {
        self.home.join(format!("Library/LaunchAgents/{label}.plist"))
    }

    /// Install a login agent from share and (re)start it.
    fn start_agent(&self, share: &Path, label: &str, what: &str) -> bool {
        let plist = self.agent_plist(label);
        self.step(&format!("install the login agent {}", plist.display()));
        self.step(&format!("(re)start {what}"));
        if self.dry {
            return true;
        }
        let _ = std::fs::create_dir_all(plist.parent().unwrap());
        if let Err(e) = std::fs::copy(share.join(format!("{label}.plist")), &plist) {
            eprintln!("tessel: couldn't write {}: {e}", plist.display());
            return false;
        }
        let uid = self.uid();
        let (target, domain) = (format!("gui/{uid}/{label}"), format!("gui/{uid}"));
        let p = plist.to_string_lossy().to_string();
        let quiet = |args: &[&str]| {
            Command::new("/bin/launchctl")
                .args(args)
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        quiet(&["enable", &target]);
        quiet(&["bootout", &target]);
        // bootout returns before the job is fully gone: retry briefly
        let started = (0..10).any(|_| {
            quiet(&["bootstrap", &domain, &p]) || {
                std::thread::sleep(std::time::Duration::from_millis(500));
                false
            }
        });
        if !started {
            eprintln!("tessel: couldn't start {label} (try: launchctl bootstrap {domain} {p})");
        }
        started
    }

    fn uid(&self) -> String {
        Command::new("/usr/bin/id")
            .arg("-u")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| "501".into())
    }
}

/// Where this binary was installed from: (share/tessel, the path to link to). For a
/// Homebrew keg (`<prefix>/Cellar/tessel/<version>/bin/tessel`) the link goes to the
/// version-independent `<prefix>/opt/tessel/bin`.
fn locate() -> Result<(PathBuf, PathBuf), String> {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| format!("can't find the tessel binary: {e}"))?;
    let bin = exe.parent().ok_or("no parent directory")?;
    let share = bin.join("../share/tessel");
    if !share.join("Tessel.app").is_dir() {
        return Err(format!(
            "no {} next to this binary.\n`tessel setup` finishes a Homebrew install; from a source checkout run ./install.sh",
            share.join("Tessel.app").display()
        ));
    }
    let s = exe.to_string_lossy();
    let stable = match s.find("/Cellar/tessel/") {
        Some(i) => PathBuf::from(format!("{}/opt/tessel/bin", &s[..i])),
        None => bin.to_path_buf(),
    };
    Ok((share.canonicalize().unwrap_or(share), stable))
}

/// A fingerprint of the launcher app as shipped (to tell whether /Applications has it).
fn app_fingerprint(app: &Path) -> Option<String> {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a
    for f in ["Contents/Info.plist", "Contents/MacOS/tessel"] {
        for b in std::fs::read(app.join(f)).ok()? {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    Some(format!("{h:016x}"))
}

fn link(ctx: &Ctx, name: &str, target: &Path) {
    let dir = ctx.home.join(".local/bin");
    let at = dir.join(name);
    if std::fs::read_link(&at).ok().as_deref() == Some(target) {
        println!("ok: {} -> {}", at.display(), target.display());
        return;
    }
    let replacing = at.symlink_metadata().is_ok();
    ctx.step(&format!(
        "{} {} -> {}",
        if replacing { "replace" } else { "link" },
        at.display(),
        target.display()
    ));
    if !ctx.dry {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::remove_file(&at);
        if let Err(e) = std::os::unix::fs::symlink(target, &at) {
            eprintln!("tessel: couldn't link {}: {e}", at.display());
        }
    }
}

/// Other window managers (and hotkey daemons) that fight tessel over windows and keys:
/// (process name, what it is, how to stop it).
const RIVALS: &[(&str, &str, &str)] = &[
    ("yabai", "yabai (a tiling window manager)", "yabai --stop-service"),
    ("skhd", "skhd (its shortcuts would fire as well as tessel's)", "skhd --stop-service"),
    ("AeroSpace", "AeroSpace (a tiling window manager)", "quit it, and turn off its start-at-login setting"),
    ("Amethyst", "Amethyst (a tiling window manager)", "quit it, and turn off its \"Start Amethyst on login\""),
    ("chunkwm", "chunkwm (a tiling window manager)", "brew services stop chunkwm"),
];

/// Running rivals: (what, how to stop it).
pub fn rivals() -> Vec<(&'static str, &'static str)> {
    let uid = unsafe { crate::ffi::getuid() }.to_string();
    RIVALS
        .iter()
        .filter(|(name, ..)| {
            std::process::Command::new("/usr/bin/pgrep")
                .args(["-u", &uid, "-x", name])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
        .map(|&(_, what, stop)| (what, stop))
        .collect()
}

fn warn_rivals() {
    let found = rivals();
    if found.is_empty() {
        return;
    }
    eprintln!();
    eprintln!("warning: another window manager or hotkey tool is running. They fight tessel over");
    eprintln!("windows and keys, and tessel will look broken until it's stopped:");
    for (what, stop) in found {
        eprintln!("  {what}: {stop}");
    }
    eprintln!();
}

pub fn setup(dry: bool) -> i32 {
    warn_rivals();
    let ctx = Ctx {
        dry,
        home: PathBuf::from(std::env::var("HOME").unwrap_or_default()),
    };
    let (share, stable) = match locate() {
        Ok(x) => x,
        Err(e) => {
            eprintln!("tessel: {e}");
            return 1;
        }
    };

    // 1. the binaries the launcher and key bindings use
    link(&ctx, "tessel", &stable.join("tessel"));
    link(&ctx, "lockscreen", &stable.join("lockscreen"));

    // 2. the launcher app (holds the Accessibility permission): only when it changed
    let shipped = share.join("Tessel.app");
    let marker = ctx.home.join(".cache/tessel/app-fingerprint");
    let want = app_fingerprint(&shipped);
    let have = std::fs::read_to_string(&marker).ok();
    let mut new_app = false;
    if want.is_some() && have.as_deref().map(str::trim) == want.as_deref() && Path::new(APP).is_dir() {
        println!("ok: {APP} is up to date (your Accessibility permission stays)");
    } else {
        new_app = true;
        if Path::new(APP).exists() && !ctx.run(&format!("remove the old {APP}"), "/bin/rm", &["-rf", APP]) {
            eprintln!("tessel: couldn't remove {APP}");
            return 1;
        }
        let src = shipped.to_string_lossy().to_string();
        if !ctx.run(&format!("install {APP}"), "/usr/bin/ditto", &[&src, APP]) {
            eprintln!("tessel: couldn't write {APP}");
            return 1;
        }
        let sign = std::env::var("TESSEL_SIGN_IDENTITY").unwrap_or_else(|_| "-".into());
        if !ctx.run(
            &format!("sign {APP} ({})", if sign == "-" { "ad hoc" } else { &sign }),
            "/usr/bin/codesign",
            &["-f", "-s", &sign, "-i", LABEL, APP],
        ) {
            eprintln!("tessel: couldn't sign {APP}");
            return 1;
        }
        if let (Some(w), false) = (&want, ctx.dry) {
            let _ = std::fs::create_dir_all(marker.parent().unwrap());
            let _ = std::fs::write(&marker, w);
        }
    }

    // 3. a config to start from
    let cfg = crate::config::path();
    if cfg.exists() {
        println!("ok: {} (kept)", cfg.display());
    } else {
        ctx.step(&format!("write {} from the example", cfg.display()));
        if !dry {
            let _ = std::fs::create_dir_all(cfg.parent().unwrap());
            let _ = std::fs::copy(share.join("tesselrc.example"), &cfg);
        }
    }

    // 4. start at login, and now (restarting a running tessel picks up an upgrade)
    if !ctx.start_agent(&share, LABEL, "tessel") {
        return 1;
    }

    // 5. TesselBar (menu bar items): no permissions, so simply refreshed every time
    let bar = share.join("TesselBar.app");
    if bar.is_dir() {
        let removed = !Path::new(BAR_APP).exists()
            || ctx.run(&format!("remove the old {BAR_APP}"), "/bin/rm", &["-rf", BAR_APP]);
        let src = bar.to_string_lossy().to_string();
        if !removed {
            eprintln!("tessel: couldn't remove {BAR_APP}");
        } else if !ctx.run(&format!("install {BAR_APP}"), "/usr/bin/ditto", &[&src, BAR_APP]) {
            eprintln!("tessel: couldn't write {BAR_APP}");
        } else if !ctx.run(
            &format!("sign {BAR_APP} (ad hoc)"),
            "/usr/bin/codesign",
            &["-f", "-s", "-", BAR_APP],
        ) {
            eprintln!("tessel: couldn't sign {BAR_APP}");
        } else {
            ctx.start_agent(&share, BAR_LABEL, "TesselBar (workspaces in the menu bar)");
        }
    }

    println!();
    if new_app {
        println!("Next: allow Tessel in System Settings > Privacy & Security > Accessibility");
        println!("(and Input Monitoring if asked). tessel starts by itself once allowed.");
    }
    println!("Then run `tessel tour` for a walk-through, and `tessel edit` to change settings.");
    println!("Optional window borders: `brew install felixkratz/formulae/borders`, then `brew services start borders`.");
    println!("After `brew upgrade tessel`, run `tessel setup` again to restart the new version.");
    0
}

pub fn uninstall(dry: bool) -> i32 {
    let ctx = Ctx {
        dry,
        home: PathBuf::from(std::env::var("HOME").unwrap_or_default()),
    };
    let uid = ctx.uid();
    // stopping tessel brings every parked window back on screen
    ctx.run(
        "stop tessel (hidden windows come back)",
        "/bin/launchctl",
        &["bootout", &format!("gui/{uid}/{LABEL}")],
    );
    ctx.run("stop TesselBar", "/bin/launchctl", &["bootout", &format!("gui/{uid}/{BAR_LABEL}")]);
    // Also stop a standalone instance started via `open -a TesselBar` outside launchd.
    if !dry {
        let _ = Command::new("/usr/bin/pkill")
            .args(["-f", "^/Applications/TesselBar\\.app/Contents/MacOS/TesselBar([[:space:]]|$)"])
            .status();
    }
    for label in [LABEL, BAR_LABEL] {
        let plist = ctx.agent_plist(label);
        if plist.exists() {
            ctx.step(&format!("remove {}", plist.display()));
            if !dry {
                let _ = std::fs::remove_file(&plist);
            }
        }
    }
    for app in [APP, BAR_APP] {
        if Path::new(app).exists() {
            ctx.run(&format!("remove {app}"), "/bin/rm", &["-rf", app]);
        }
    }
    for name in ["tessel", "lockscreen"] {
        let at = ctx.home.join(".local/bin").join(name);
        // only links setup made: a binary from ./install.sh is left alone
        if at.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
            ctx.step(&format!("remove the link {}", at.display()));
            if !dry {
                let _ = std::fs::remove_file(&at);
            }
        }
    }
    if !dry {
        let _ = std::fs::remove_file(ctx.home.join(".cache/tessel/app-fingerprint"));
    }
    println!();
    println!("Your config ({}) is kept.", crate::config::path().display());
    println!("Remove Tessel from System Settings > Privacy & Security > Accessibility,");
    println!("then `brew uninstall tessel` to remove the program.");
    0
}
