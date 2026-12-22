//! Config file: ~/.config/tessel/tesselrc. One setting per line. `#` starts a comment
//! (whole line, or after whitespace; hook commands take the rest of the line as-is).
//!
//!   gap 10                    # between windows (Hyprland gaps_in)
//!   padding 10 10 10 10       # screen edges: top bottom left right (gaps_out)
//!   split_ratio 0.5
//!   workspaces 5              # how many workspaces listings show (any number works)
//!   layout dwindle            # default layout of a workspace: dwindle | stack | float
//!   tile_workspaces 1 2 3     # only these workspaces tile by default (alias: desktops)
//!   float app ^Calculator$    # rules: app / title regex, window floats ("!" negates)
//!   float title (Settings|Preferences)$
//!   float app ^Steam$ title !^Steam$
//!   workspace 3 app ^Slack$   # new windows of matching apps open on workspace 3, and
//!   workspace 5 silent app ^Music$   # you go there with them (unless "silent")
//!   on_workspace_change <shell command>   # alias: on_space_change
//!   mouse_modifier opt        # option+drag moves, option+right-drag resizes (off to disable)
//!   focus_follows_mouse on    # focus (without raising) the window under the pointer
//!   floats_on_top off         # let tiles cover floating windows (default: on)
//!   hide_corner auto          # where hidden workspaces park windows: auto | left | right
//!   bind alt-h focus west     # keyboard shortcut (see keys.rs: exec / key / app)
//!   bind opt-r mode resize    # enter a mode; binds after `mode resize` (until
//!   mode resize               # `mode default`) work only in it
//!   bind h resize west 40
//!   mode default
use regex_lite::Regex;

pub const MOD_SHIFT: u64 = 0x0002_0000;
pub const MOD_CTRL: u64 = 0x0004_0000;
pub const MOD_ALT: u64 = 0x0008_0000;
pub const MOD_CMD: u64 = 0x0010_0000;

#[derive(Clone, Debug)]
pub struct Matcher {
    re: Regex,
    negate: bool,
}

impl std::fmt::Display for Matcher {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}{}", if self.negate { "!" } else { "" }, self.re.as_str())
    }
}

impl Matcher {
    pub fn parse(s: &str) -> Result<Matcher, String> {
        let (negate, pat) = match s.strip_prefix('!') {
            Some(p) => (true, p),
            None => (false, s),
        };
        Regex::new(pat)
            .map(|re| Matcher { re, negate })
            .map_err(|e| format!("bad regex {pat:?}: {e}"))
    }
    pub fn matches(&self, s: &str) -> bool {
        self.re.is_match(s) != self.negate
    }
}

/// `workspace <n> [silent] <rule>`: where a matching new window opens.
#[derive(Clone, Debug)]
pub struct WsRule {
    pub ws: usize,
    /// Open it there without going there.
    pub silent: bool,
    pub rule: Rule,
}

#[derive(Clone, Debug, Default)]
pub struct Rule {
    pub app: Option<Matcher>,
    pub title: Option<Matcher>,
}

impl Rule {
    pub fn matches(&self, app: &str, title: &str) -> bool {
        self.app.as_ref().is_none_or(|m| m.matches(app))
            && self.title.as_ref().is_none_or(|m| m.matches(title))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutKind {
    Dwindle,
    Stack,
    Float,
}

impl LayoutKind {
    pub fn parse(s: &str) -> Option<LayoutKind> {
        match s {
            "dwindle" | "bsp" | "tile" | "tiling" => Some(LayoutKind::Dwindle),
            "stack" | "monocle" => Some(LayoutKind::Stack),
            "float" | "floating" => Some(LayoutKind::Float),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            LayoutKind::Dwindle => "dwindle",
            LayoutKind::Stack => "stack",
            LayoutKind::Float => "float",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    Auto,
    Left,
    Right,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub gap: f64,
    pub padding: [f64; 4],
    pub split_ratio: f64,
    pub workspaces: usize,
    pub layout: LayoutKind,
    pub tile_workspaces: Option<Vec<usize>>,
    pub float_rules: Vec<Rule>,
    pub ws_rules: Vec<WsRule>,
    pub on_workspace_change: Option<String>,
    pub mouse_modifier: u64,
    pub focus_follows_mouse: bool,
    /// Floating windows stay above tiles (raised again when a tile covers one).
    pub floats_on_top: bool,
    pub hide_corner: Corner,
    /// Keyboard shortcuts (`bind`), in file order.
    pub binds: Vec<crate::keys::Bind>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            gap: 10.0,
            padding: [10.0; 4],
            split_ratio: 0.5,
            workspaces: 5,
            layout: LayoutKind::Dwindle,
            tile_workspaces: None,
            float_rules: vec![],
            ws_rules: vec![],
            on_workspace_change: None,
            mouse_modifier: 0,
            focus_follows_mouse: false,
            floats_on_top: true,
            hide_corner: Corner::Auto,
            binds: vec![],
        }
    }
}

pub fn path() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    std::path::PathBuf::from(home).join(".config/tessel/tesselrc")
}

pub fn mod_bit(s: &str) -> Option<u64> {
    Some(match s {
        "alt" | "option" | "opt" => MOD_ALT,
        "cmd" | "command" => MOD_CMD,
        "ctrl" | "control" => MOD_CTRL,
        "shift" => MOD_SHIFT,
        _ => return None,
    })
}

pub fn parse_modifier(s: &str) -> Option<u64> {
    if s == "off" || s == "none" {
        return Some(0);
    }
    s.split('+')
        .try_fold(0u64, |m, part| Some(m | mod_bit(part.trim())?))
}

impl Config {
    /// Layout a workspace starts with.
    pub fn initial_layout(&self, ws: usize) -> LayoutKind {
        match &self.tile_workspaces {
            Some(list) if !list.contains(&ws) => LayoutKind::Float,
            _ => self.layout,
        }
    }

    pub fn floats(&self, app: &str, title: &str) -> bool {
        self.float_rules.iter().any(|r| r.matches(app, title))
    }

    /// The first workspace rule a new window matches.
    pub fn ws_rule(&self, app: &str, title: &str) -> Option<&WsRule> {
        self.ws_rules.iter().find(|r| r.rule.matches(app, title))
    }

    pub fn load() -> (Config, Vec<String>) {
        Config::parse(&std::fs::read_to_string(path()).unwrap_or_default())
    }

    pub fn parse(text: &str) -> (Config, Vec<String>) {
        let mut errs = vec![];
        let mut c = Config::default();
        // the mode `bind` lines belong to ("" = the normal bindings)
        let mut mode = String::new();
        // where each mode is entered from (`mode x` actions), to check they exist
        let mut entered: Vec<(usize, String)> = vec![];
        for (n, raw) in text.lines().enumerate() {
            let mut line = raw.trim();
            if line.starts_with('#') {
                continue;
            }
            // hooks and shell bindings take the rest of the line as-is (it may hold '#')
            let is_hook = line.starts_with("on_space_change")
                || line.starts_with("on_workspace_change")
                || line
                    .strip_prefix("bind")
                    .is_some_and(|r| r.starts_with(char::is_whitespace) && crate::keys::is_exec(r));
            if !is_hook {
                // trailing comment: " # ..." or "\t# ..." (a shell command may contain '#', so not there)
                if let Some(i) = [line.find(" #"), line.find("\t#")].into_iter().flatten().min() {
                    line = line[..i].trim_end();
                }
            }
            if line.is_empty() {
                continue;
            }
            let (key, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let rest = rest.trim();
            let nums = || {
                rest.split_whitespace()
                    .map(|v| {
                        v.parse::<f64>()
                            .ok()
                            .filter(|n| n.is_finite() && *n >= 0.0 && *n < 10000.0)
                            .ok_or(())
                    })
                    .collect::<Result<Vec<_>, _>>()
            };
            let mut err = |m: String| errs.push(format!("line {}: {m}", n + 1));
            match key {
                "desktops" | "tile_workspaces" => {
                    match rest
                        .split_whitespace()
                        .map(|v| v.parse())
                        .collect::<Result<Vec<usize>, _>>()
                    {
                        Ok(v) if !v.is_empty() && v.iter().all(|&n| n >= 1) => {
                            c.tile_workspaces = Some(v)
                        }
                        _ => err(format!("{key}: one or more workspace numbers expected")),
                    }
                }
                "workspaces" => match rest.parse::<usize>() {
                    Ok(v) if (1..=32).contains(&v) => c.workspaces = v,
                    _ => err("workspaces: a number from 1 to 32".into()),
                },
                "layout" => match LayoutKind::parse(rest) {
                    Some(l) => c.layout = l,
                    None => err("layout: dwindle | stack | float".into()),
                },
                "gap" => match nums() {
                    Ok(v) if v.len() == 1 => c.gap = v[0],
                    _ => err("gap: one number expected".into()),
                },
                "padding" => match nums() {
                    Ok(v) if v.len() == 1 => c.padding = [v[0]; 4],
                    Ok(v) if v.len() == 4 => c.padding = [v[0], v[1], v[2], v[3]],
                    _ => err("padding: 1 or 4 numbers expected".into()),
                },
                "split_ratio" => match nums() {
                    Ok(v) if v.len() == 1 && v[0] > 0.05 && v[0] < 0.95 => c.split_ratio = v[0],
                    _ => err("split_ratio: number between 0.05 and 0.95".into()),
                },
                "float" => match parse_rule(rest) {
                    Ok(r) => c.float_rules.push(r),
                    Err(e) => err(e),
                },
                "workspace" => {
                    let (n, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                    let after = after.trim_start();
                    let (silent, after) = match after.strip_prefix("silent") {
                        Some(a) if a.starts_with(char::is_whitespace) => (true, a.trim_start()),
                        _ => (false, after),
                    };
                    match (n.parse::<usize>(), parse_rule(after)) {
                        (Ok(ws), Ok(rule)) if (1..=99).contains(&ws) => {
                            c.ws_rules.push(WsRule { ws, silent, rule })
                        }
                        (Ok(_), Err(e)) => err(format!("workspace: {e}")),
                        _ => err("workspace: <1-99> [silent] app <regex> [title <regex>]".into()),
                    }
                }
                "on_space_change" | "on_workspace_change" => {
                    c.on_workspace_change = (!rest.is_empty()).then(|| rest.to_string())
                }
                "mouse_modifier" => match parse_modifier(rest) {
                    Some(m) => c.mouse_modifier = m,
                    None => err("mouse_modifier: opt|cmd|ctrl|shift (joined with +) or off".into()),
                },
                "focus_follows_mouse" => match rest {
                    "on" | "autofocus" | "true" => c.focus_follows_mouse = true,
                    "off" | "false" => c.focus_follows_mouse = false,
                    _ => err("focus_follows_mouse: on|off".into()),
                },
                "floats_on_top" => match rest {
                    "on" | "true" => c.floats_on_top = true,
                    "off" | "false" => c.floats_on_top = false,
                    _ => err("floats_on_top: on|off".into()),
                },
                "mode" => match rest.split_whitespace().collect::<Vec<_>>()[..] {
                    [m] if m == crate::keys::DEFAULT_MODE || m == "end" => mode.clear(),
                    [m] if !m.contains(':') => mode = m.to_string(),
                    _ => err("mode: one name (mode default ends a mode)".into()),
                },
                "bind" => match crate::keys::parse_bind(rest) {
                    Ok(mut b) => {
                        b.mode.clone_from(&mode);
                        if let crate::keys::Action::Mode(m) = &b.action {
                            entered.push((n + 1, m.clone()));
                        }
                        let app = |x: &crate::keys::Bind| x.app.as_ref().map(|m| m.to_string());
                        if c.binds.iter().any(|o| o.mode == b.mode && o.mods == b.mods && o.key == b.key && app(o) == app(&b)) {
                            err(format!(
                                "{} is already bound above; this line never fires",
                                crate::keys::combo_name(b.mods, &b.key)
                            ));
                        }
                        c.binds.push(b)
                    }
                    Err(e) => err(e),
                },
                "hide_corner" => match rest {
                    "auto" => c.hide_corner = Corner::Auto,
                    "left" | "bottom-left" => c.hide_corner = Corner::Left,
                    "right" | "bottom-right" => c.hide_corner = Corner::Right,
                    _ => err("hide_corner: auto | left | right".into()),
                },
                _ => err(format!("unknown setting {key:?}")),
            }
        }
        for (line, m) in entered {
            if m != crate::keys::DEFAULT_MODE && !c.binds.iter().any(|b| b.mode == m) {
                errs.push(format!("line {line}: mode {m:?} has no bindings (add `mode {m}` and bind lines after it)"));
            }
        }
        (c, errs)
    }
}

fn next_rule_kw(s: &str) -> Option<usize> {
    for (i, c) in s.char_indices() {
        if !c.is_whitespace() {
            continue;
        }
        let rest = &s[i + c.len_utf8()..];
        if ["app", "title"].iter().any(|kw| {
            rest.strip_prefix(kw)
                .is_some_and(|after| after.starts_with(char::is_whitespace))
        }) {
            return Some(i);
        }
    }
    None
}

/// `app <re> [title <re>]` / `title <re>`. A regex runs to the next keyword, so it may contain spaces.
fn parse_rule(s: &str) -> Result<Rule, String> {
    let mut rule = Rule::default();
    let mut rest = s;
    while !rest.is_empty() {
        let (kw, after) = rest
            .split_once(char::is_whitespace)
            .ok_or("rule: pattern missing")?;
        let after = after.trim_start();
        let next = next_rule_kw(after).unwrap_or(after.len());
        let pat = after[..next].trim();
        if pat.is_empty() {
            return Err("rule: pattern missing".into());
        }
        match kw {
            "app" => rule.app = Some(Matcher::parse(pat)?),
            "title" => rule.title = Some(Matcher::parse(pat)?),
            _ => return Err(format!("rule: expected app/title, got {kw:?}")),
        }
        rest = after[next..].trim_start();
    }
    if rule.app.is_none() && rule.title.is_none() {
        return Err("rule: empty".into());
    }
    Ok(rule)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rules() {
        let r = parse_rule("app ^Steam$ title !^Steam$").unwrap();
        assert!(r.matches("Steam", "Friends"));
        assert!(!r.matches("Steam", "Steam"));
        let r = parse_rule("title (Settings|About This Mac|Info)$").unwrap();
        assert!(r.matches("Finder", "About This Mac"));
        assert!(!r.matches("Finder", "Documents"));
        let r = parse_rule("app ^Steam$\ttitle\t!^Steam$").unwrap();
        assert!(r.matches("Steam", "Friends"));
        assert!(!r.matches("Steam", "Steam"));
        assert!(parse_rule("app").is_err());
        assert!(parse_rule("bogus x").is_err());
    }

    #[test]
    fn workspace_rules() {
        let (c, errs) = Config::parse(
            "workspace 3 app ^Slack$\nworkspace 5 silent app ^Music$ title !Mini\nworkspace x app a\nworkspace 2\nworkspace 4 silent",
        );
        assert_eq!(errs.len(), 3, "{errs:?}");
        assert_eq!(c.ws_rules.len(), 2);
        let r = c.ws_rule("Slack", "general").unwrap();
        assert_eq!((r.ws, r.silent), (3, false));
        let r = c.ws_rule("Music", "Library").unwrap();
        assert_eq!((r.ws, r.silent), (5, true));
        assert!(c.ws_rule("Music", "Mini Player").is_none());
        assert!(c.ws_rule("kitty", "").is_none());
        // an app called "silent..." isn't the keyword
        let (c, errs) = Config::parse("workspace 2 app ^silent$");
        assert!(errs.is_empty() && !c.ws_rules[0].silent);
        // out-of-range workspace numbers and invalid mode names
        let (_, errs) = Config::parse("workspace 0 app ^A$\nworkspace 100 app ^A$\nmode bad:name\n");
        assert_eq!(errs.len(), 3, "{errs:?}");
    }

    #[test]
    fn comments_and_validation() {
        let (c2, e2) = Config::parse("bind alt-h focus west # exec later\ngap 14\t# note #2\n");
        assert!(e2.is_empty(), "{e2:?}");
        assert_eq!(c2.binds[0].action, crate::keys::Action::Tessel("focus west".into()));
        assert_eq!(c2.gap, 14.0);
        let (c, errs) = Config::parse(
            "gap 12 # between windows\nfloat app ^Calc$   # calc\non_space_change echo a#b # c\ndesktops\ngap NaN\npadding -1\nlayout stack\n",
        );
        assert_eq!(c.gap, 12.0);
        assert!(c.floats("Calc", "x") && !c.floats("Calculator", "x"));
        assert_eq!(c.on_workspace_change.as_deref(), Some("echo a#b # c"));
        assert!(c.tile_workspaces.is_none());
        assert_eq!(c.layout, LayoutKind::Stack);
        assert_eq!(errs.len(), 3, "{errs:?}"); // empty desktops, NaN gap, negative padding
    }

    #[test]
    fn example_config_parses_cleanly() {
        let (c, errs) = Config::parse(include_str!("../config/tesselrc.example"));
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(c.mouse_modifier, MOD_ALT);
        assert!(c.floats("System Settings", "General"));
        assert!(c.floats("Safari", "Settings") && !c.floats("Safari", "Apple"));
        assert!(c.binds.len() >= 40);
        let mut seen = std::collections::HashSet::new();
        for b in &c.binds {
            let app = b.app.as_ref().map(|m| m.to_string());
            assert!(
                seen.insert((b.mode.clone(), b.mods, b.key.clone(), app)),
                "duplicate {}",
                b.key
            );
        }
    }

    #[test]
    fn tile_workspaces() {
        let (c, errs) = Config::parse("desktops 2 3\n");
        assert!(errs.is_empty());
        assert_eq!(c.initial_layout(1), LayoutKind::Float);
        assert_eq!(c.initial_layout(2), LayoutKind::Dwindle);
        assert_eq!(parse_modifier("alt+shift"), Some(MOD_ALT | MOD_SHIFT));
        assert_eq!(parse_modifier("hyper"), None);
    }
}
