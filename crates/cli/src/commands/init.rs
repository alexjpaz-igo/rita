//! `rita init`: check this rita install end to end and fix what it finds, one question at a time.
//!
//! Each step checks one thing, says what it found, and offers the fixes, with the recommended one
//! as the default:
//!
//! 1. install: the binary and the root it ships (`profiles/`, `plugins/`).
//! 2. profile: an active profile in `config.toml`; pick one, or create one from another.
//! 3. search path: the active profile resolves from `config.toml` alone, not only from shell
//!    variables; the directories on `RITA_PROFILE_PATH` / `RITA_PLUGIN_PATH` (from the shell or from
//!    `<config>/env.sh`) are offered for `profile_path` / `plugin_path`.
//! 4. policy: the profile loads; a held policy change is shown and can be approved or rejected here.
//! 5. daemon: running, and the same build as this binary; start or restart it.
//! 6. Claude Code: the skill plugin is synced for the active profile; sync it, and optionally register.
//! 7. approvals: how asks are answered on this machine (`rita setup`).
//!
//! `--check` only reports, and exits 1 when something needs fixing. `--yes` takes every default
//! without asking. Steps that are operator decisions (approving a policy change, choosing
//! approvals) are never taken by `--yes`; they need you at a terminal.

use crate::{app, daemon};
use clap::{Arg, ArgAction, ArgMatches, Command};
use rita_core::profile::Profile;
use rita_core::util::Home;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

pub fn command() -> Command {
    Command::new("init")
        .about("Check this install and fix it step by step: profile, search path, policy, daemon, Claude Code, approvals")
        .arg(Arg::new("check").long("check").action(ArgAction::SetTrue).help("Only report; exit 1 when something needs fixing"))
        .arg(Arg::new("yes").long("yes").short('y').action(ArgAction::SetTrue).help("Take the recommended fix at every step without asking"))
}

#[derive(PartialEq, Clone, Copy)]
enum Mode {
    Ask,
    Yes,
    Check,
}

struct Wizard {
    mode: Mode,
    operator: bool,
    problems: Vec<String>,
    changed: Vec<String>,
    step: usize,
    /// Input ended (Ctrl-D) at a question: stop, and say so.
    stopped: std::cell::Cell<bool>,
}

impl Wizard {
    fn heading(&mut self, title: &str) {
        self.step += 1;
        println!("\n[{}/7] {title}", self.step);
    }

    fn ok(&self, line: impl AsRef<str>) {
        println!("  ok    {}", line.as_ref());
    }

    fn found(&mut self, line: impl Into<String>) {
        let line = line.into();
        println!("  FIX   {line}");
        self.problems.push(line);
    }

    fn note(&self, line: impl AsRef<str>) {
        println!("        {}", line.as_ref());
    }

    fn done(&mut self, line: impl Into<String>) {
        let line = line.into();
        println!("  done  {line}");
        self.changed.push(line);
    }

    /// Offer `choices` (key, label); the first is the default. `None` under --check.
    fn choose(&self, question: &str, choices: &[(&str, &str)]) -> Option<String> {
        match self.mode {
            Mode::Check => return None,
            Mode::Yes => return Some(choices[0].0.to_string()),
            Mode::Ask => {}
        }
        println!("  {question}");
        for (i, (_, label)) in choices.iter().enumerate() {
            println!("    {}. {label}{}", i + 1, if i == 0 { "  (default)" } else { "" });
        }
        loop {
            print!("  Choose 1-{} [1]: ", choices.len());
            let _ = std::io::stdout().flush();
            let mut line = String::new();
            if std::io::stdin().lock().read_line(&mut line).ok()? == 0 {
                self.stopped.set(true);
                return None;
            }
            match line.trim() {
                "" => return Some(choices[0].0.to_string()),
                a => match a.parse::<usize>() {
                    Ok(n) if (1..=choices.len()).contains(&n) => return Some(choices[n - 1].0.to_string()),
                    _ => println!("  that is not one of the choices."),
                },
            }
        }
    }

    /// A line of free text, with a default. `None` under --check, or --yes with no default.
    fn text(&self, question: &str, default: &str) -> Option<String> {
        match self.mode {
            Mode::Check => None,
            Mode::Yes => Some(default.to_string()).filter(|d| !d.is_empty()),
            Mode::Ask => {
                print!("  {question}{}: ", if default.is_empty() { String::new() } else { format!(" [{default}]") });
                let _ = std::io::stdout().flush();
                let mut line = String::new();
                if std::io::stdin().lock().read_line(&mut line).ok()? == 0 {
                    self.stopped.set(true);
                    return None;
                }
                let a = line.trim();
                Some(if a.is_empty() { default.to_string() } else { a.to_string() }).filter(|s| !s.is_empty())
            }
        }
    }
}

/// Run another rita subcommand as if typed, e.g. `["claude-code", "sync"]`.
fn sub(command: Command, run: fn(&ArgMatches) -> i32, args: &[&str]) -> i32 {
    match command.try_get_matches_from(args) {
        Ok(m) => run(&m),
        Err(e) => app::fail(e),
    }
}

pub fn run(m: &ArgMatches) -> i32 {
    let mode = if m.get_flag("check") {
        Mode::Check
    } else if m.get_flag("yes") {
        Mode::Yes
    } else {
        Mode::Ask
    };
    if mode == Mode::Ask && !std::io::stdin().is_terminal() {
        return app::fail("rita init asks questions, and stdin is not a terminal. Fix: run it in your terminal, or pass --check or --yes.");
    }
    let env = |k: &str| std::env::var(k).ok();
    let operator = rita_core::grants::ensure_operator(std::io::stdin().is_terminal(), &env).is_ok();
    let mut w = Wizard { mode, operator, problems: Vec::new(), changed: Vec::new(), step: 0, stopped: Default::default() };
    println!("rita init: {}", match mode {
        Mode::Check => "checking only; nothing changes.",
        Mode::Yes => "taking the recommended fix at each step.",
        Mode::Ask => "each step checks one thing and offers fixes. Enter takes the default.",
    });

    let home = app::home();
    if !install(&mut w, &home) {
        return finish(&w);
    }
    let Some(name) = profile(&mut w, &home) else { return finish(&w) };
    let steps: [fn(&mut Wizard, &Home, &str); 4] =
        [search_path, policy, |w, h, _| daemon_step(w, h), claude_code];
    for step in steps {
        if w.stopped.get() {
            break;
        }
        step(&mut w, &app::home(), &name);
    }
    if !w.stopped.get() {
        approvals(&mut w);
    }
    finish(&w)
}

fn finish(w: &Wizard) -> i32 {
    println!();
    if !w.changed.is_empty() {
        println!("Changed:");
        for c in &w.changed {
            println!("  - {c}");
        }
    }
    if w.stopped.get() {
        println!("Stopped: input ended at a question. Nothing after it was checked; run `rita init` again.");
        return 1;
    }
    if w.mode == Mode::Check {
        if w.problems.is_empty() {
            println!("Everything checks out.");
            return 0;
        }
        println!("{} thing(s) to fix. Run `rita init` to fix them.", w.problems.len());
        return 1;
    }
    println!("Done. Re-check any time with `rita init --check`; a running Claude Code session picks up a sync at its next start.");
    0
}

// 1. install -------------------------------------------------------------------------------------

fn install(w: &mut Wizard, home: &Home) -> bool {
    w.heading("install");
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    w.ok(format!("rita {} at {exe}", env!("RITA_VERSION")));
    match &home.root {
        Some(root) => w.ok(format!("root {} (built-in profiles and plugins)", root.display())),
        None => {
            w.found("no rita root: the built-in profiles (minimal, default, secure) and plugins are not found.");
            w.note("Fix: reinstall with the release's install.sh, or set RITA_ROOT to a checkout. Nothing else can be checked until then.");
            return false;
        }
    }
    w.ok(format!("config {}  state {}", home.config.display(), home.state.display()));
    true
}

// 2. profile -------------------------------------------------------------------------------------

fn all_profiles(home: &Home) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for dir in home.profile_dirs() {
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().join("profile.toml").is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for n in names {
            if !out.iter().any(|(m, _)| *m == n) {
                out.push((n, dir.clone()));
            }
        }
    }
    out
}

fn profile(w: &mut Wizard, home: &Home) -> Option<String> {
    w.heading("profile");
    if let Some(name) = home.active_profile() {
        let from = if std::env::var("RITA_PROFILE").is_ok_and(|v| !v.is_empty()) { "RITA_PROFILE" } else { "config.toml" };
        w.ok(format!("active profile {name:?} (from {from})"));
        if from == "RITA_PROFILE" && home.config_table().and_then(|t| t.get("profile").cloned()).is_none() {
            w.found(format!("only RITA_PROFILE names it, so another shell has no profile. Fix: `profile = {name:?}` in config.toml."));
            if w.choose("Save it to config.toml?", &[("yes", "yes"), ("no", "no")]).as_deref() == Some("yes") {
                set_profile(w, home, &name);
            }
        }
        return Some(name);
    }
    w.found("no active profile: zero plugins, and core rules are off.");
    let profiles = all_profiles(home);
    let mut choices: Vec<(String, String)> = vec![("new".into(), "create a new profile from another one".into())];
    choices.extend(profiles.iter().map(|(n, d)| (n.clone(), format!("use {n}  ({})", d.display()))));
    let refs: Vec<(&str, &str)> = choices.iter().map(|(k, l)| (k.as_str(), l.as_str())).collect();
    let pick = w.choose("Which profile should this machine use?", &refs)?;
    if pick == "new" {
        let name = w.text("Name for the new profile", &whoami())?;
        let base = pick_base(w, home)?;
        match super::profile::create(&name, &base, home) {
            Ok(file) => w.done(format!("created {} (extends {base})", file.display())),
            Err(e) => {
                w.found(e);
                return None;
            }
        }
        set_profile(w, home, &name);
        return Some(name);
    }
    set_profile(w, home, &pick);
    Some(pick)
}

fn pick_base(w: &Wizard, home: &Home) -> Option<String> {
    let names: Vec<String> = all_profiles(home).into_iter().map(|(n, _)| n).collect();
    let mut order: Vec<&str> = vec!["minimal"];
    order.extend(names.iter().map(String::as_str).filter(|n| *n != "minimal"));
    let labels: Vec<(&str, String)> = order
        .iter()
        .map(|n| {
            let d = Profile::load(n, home).map(|p| p.description).unwrap_or_default();
            (*n, if d.is_empty() { n.to_string() } else { format!("{n}: {d}") })
        })
        .collect();
    let refs: Vec<(&str, &str)> = labels.iter().map(|(k, l)| (*k, l.as_str())).collect();
    w.choose("Which profile should it extend?", &refs)
}

fn whoami() -> String {
    std::env::var("USER").map(|u| u.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect()).unwrap_or_default()
}

fn set_profile(w: &mut Wizard, home: &Home, name: &str) {
    match super::profile::set_active(home, name) {
        Ok(()) => w.done(format!("profile = {name:?} in {}", home.config.join("config.toml").display())),
        Err(e) => w.found(e),
    }
}

// 3. search path ---------------------------------------------------------------------------------

/// `export KEY=value` lines from `<config>/env.sh`, the file rita's setup writes for shells.
fn env_sh(home: &Home, key: &str) -> Vec<PathBuf> {
    let text = std::fs::read_to_string(home.config.join("env.sh")).unwrap_or_default();
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("export ")?.strip_prefix(key)?.strip_prefix('='))
        .flat_map(|v| v.trim_matches(['"', '\'']).split(':').map(PathBuf::from).collect::<Vec<_>>())
        .filter(|p| !p.as_os_str().is_empty())
        .collect()
}

/// Directories the shell knows about (env, then env.sh) that config.toml does not list yet.
fn shell_only(home: &Home, env_key: &str, config_key: &str) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> =
        std::env::var(env_key).map(|v| v.split(':').filter(|s| !s.is_empty()).map(PathBuf::from).collect()).unwrap_or_default();
    for d in env_sh(home, env_key) {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    let listed = config_list(home, config_key);
    dirs.into_iter().filter(|d| d.is_dir() && !listed.contains(d)).collect()
}

fn config_list(home: &Home, key: &str) -> Vec<PathBuf> {
    let h = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let expand = |s: &str| s.strip_prefix("~/").map_or_else(|| PathBuf::from(s), |r| h.join(r));
    match home.config_table().and_then(|t| t.get(key).cloned()) {
        Some(toml::Value::Array(a)) => a.iter().filter_map(|v| v.as_str()).map(expand).collect(),
        Some(toml::Value::String(s)) => s.split(':').filter(|s| !s.is_empty()).map(expand).collect(),
        _ => Vec::new(),
    }
}

/// Is `name` found with only config.toml (no RITA_PROFILE_PATH)?
fn resolves_from_config(home: &Home, name: &str) -> bool {
    let mut dirs = config_list(home, "profile_path");
    dirs.push(home.config.join("profiles"));
    if let Some(r) = &home.root {
        dirs.push(r.join("profiles"));
        dirs.extend(std::fs::read_dir(r.join("orgs")).into_iter().flatten().flatten().map(|e| e.path().join("profiles")));
    }
    dirs.iter().any(|d| d.join(name).join("profile.toml").is_file())
}

fn search_path(w: &mut Wizard, home: &Home, name: &str) {
    w.heading("search path");
    let shell_profiles = shell_only(home, "RITA_PROFILE_PATH", "profile_path");
    let shell_plugins = shell_only(home, "RITA_PLUGIN_PATH", "plugin_path");
    let found_anywhere = home.profile_dirs().iter().any(|d| d.join(name).join("profile.toml").is_file());
    let from_config = resolves_from_config(home, name);
    if from_config && shell_plugins.is_empty() {
        w.ok(format!("{name:?} resolves from config.toml alone, so every shell finds it"));
        return;
    }
    if from_config {
        w.ok(format!("{name:?} resolves from config.toml alone"));
    } else if found_anywhere {
        w.found(format!("{name:?} is found only through RITA_PROFILE_PATH, so a shell without it fails (`profile not found`)."));
    } else {
        w.found(format!("{name:?} is not found on any search path."));
    }
    for d in shell_profiles.iter().chain(&shell_plugins) {
        w.note(format!("shell-only directory: {}", d.display()));
    }
    let mut choices: Vec<(&str, &str)> = Vec::new();
    if !shell_profiles.is_empty() || !shell_plugins.is_empty() {
        choices.push(("save", "save the shell's directories to profile_path / plugin_path in config.toml"));
    }
    choices.push(("dir", "add a directory that holds the profile (a module checkout's profiles/)"));
    if !found_anywhere {
        choices.push(("create", "create it in ~/.config/rita/profiles from another profile"));
    }
    choices.push(("skip", "leave it"));
    match w.choose("How should rita find it?", &choices).as_deref() {
        Some("save") => {
            save_paths(w, home, "profile_path", &shell_profiles);
            save_paths(w, home, "plugin_path", &shell_plugins);
        }
        Some("dir") => {
            if let Some(d) = w.text("Directory (holds <name>/profile.toml)", "") {
                let d = PathBuf::from(shellexpand(&d));
                if d.join(name).join("profile.toml").is_file() {
                    save_paths(w, home, "profile_path", std::slice::from_ref(&d));
                    let skills = d.parent().map(|p| p.join("skills")).filter(|p| p.is_dir());
                    if let Some(s) = skills {
                        if w.choose(&format!("Also add {} to plugin_path?", s.display()), &[("yes", "yes"), ("no", "no")]).as_deref() == Some("yes") {
                            save_paths(w, home, "plugin_path", &[s]);
                        }
                    }
                } else {
                    w.found(format!("{} has no {name}/profile.toml; nothing saved.", d.display()));
                }
            }
        }
        Some("create") => {
            if let Some(base) = pick_base(w, home) {
                match super::profile::create(name, &base, home) {
                    Ok(f) => w.done(format!("created {} (extends {base})", f.display())),
                    Err(e) => w.found(e),
                }
            }
        }
        _ => {}
    }
}

fn shellexpand(s: &str) -> String {
    match (s.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(h)) => format!("{h}/{rest}"),
        _ => s.to_string(),
    }
}

/// Add `dirs` to the `key` list in config.toml, written as `~/`-relative where possible.
fn save_paths(w: &mut Wizard, home: &Home, key: &str, dirs: &[PathBuf]) {
    if dirs.is_empty() {
        return;
    }
    let mut list = config_list(home, key);
    for d in dirs {
        if !list.contains(d) {
            list.push(d.clone());
        }
    }
    let h = std::env::var("HOME").unwrap_or_default();
    let shown: Vec<String> = list
        .iter()
        .map(|p| {
            let s = p.display().to_string();
            match s.strip_prefix(&format!("{h}/")) {
                Some(rest) if !h.is_empty() => format!("{:?}", format!("~/{rest}")),
                _ => format!("{s:?}"),
            }
        })
        .collect();
    match set_key(&home.config.join("config.toml"), key, &format!("[{}]", shown.join(", "))) {
        Ok(()) => w.done(format!("{key} = [{}] in config.toml", shown.join(", "))),
        Err(e) => w.found(e),
    }
}

/// Set a top-level `key = <value>` in a TOML file as text: replace the line, or add it before the
/// first table. Comments and other keys stay as they are.
pub fn set_key(path: &Path, key: &str, value: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let line = format!("{key} = {value}");
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let first_table = lines.iter().position(|l| l.trim_start().starts_with('[')).unwrap_or(lines.len());
    match lines[..first_table].iter().position(|l| l.split('=').next().is_some_and(|k| k.trim() == key) && l.contains('=')) {
        Some(i) => lines[i] = line,
        None => lines.insert(first_table, line),
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(path, lines.join("\n") + "\n").map_err(|e| format!("{}: {e}", path.display()))
}

// 4. policy --------------------------------------------------------------------------------------

fn policy(w: &mut Wizard, home: &Home, name: &str) {
    w.heading("policy");
    if let Err(e) = Profile::load(name, home) {
        w.found(e);
        return;
    }
    let store = match app::open_store(home) {
        Ok(s) => s,
        Err(e) => return w.found(e),
    };
    let engine = rita_core::Engine::new(home.clone(), store.clone(), app::builtins(), rita_core::Options { profile: None, external: false, via: "fallback", never_block: false });
    let waiting = super::policy::pending_all(home, &*store).ok().flatten();
    match (&engine.loaded().error, &waiting) {
        (None, None) => {
            w.ok(format!("{name:?} loads, and no policy change waits"));
            // "the daemon is down" alerts belong to the daemon step.
            for a in engine.loaded().alerts.iter().filter(|a| !a.contains("the daemon is down")) {
                w.note(format!("alert: {a}"));
            }
            return;
        }
        (Some(e), None) => {
            w.found(e.clone());
            w.note("Fix the profile file (`rita profile show` names the problem); it reloads on save.");
            return;
        }
        _ => {}
    }
    let c = waiting.expect("checked above");
    let id = c["id"].as_str().unwrap_or_default().to_string();
    w.found(format!("policy change {id} loosens the policy in force and waits for you; until then the profile does not load."));
    // Long values (a whole table) are cut; `rita policy pending` shows them in full.
    for line in c["diff"].as_array().into_iter().flatten().filter_map(|l| l.as_str()) {
        let cut: String = line.chars().take(140).collect();
        w.note(if cut.len() < line.len() { format!("{cut}...") } else { cut });
    }
    w.note("Full diff: rita policy pending");
    if !w.operator {
        w.note(format!("Only the operator decides it: run `rita policy approve {id}` (or reject) in your own terminal."));
        return;
    }
    if w.mode == Mode::Yes {
        w.note(format!("--yes never approves a policy change. Run `rita init` or `rita policy approve {id}`."));
        return;
    }
    let choices = [("skip", "decide later"), ("approve", "approve and apply it"), ("reject", "reject it; the policy in force stays")];
    if let Some(action @ ("approve" | "reject")) = w.choose("Approve it?", &choices).as_deref() {
        if sub(super::policy::command(), super::policy::run, &["policy", action, &id]) == 0 {
            w.done(format!("policy change {id} {action}d"));
        }
    }
}

// 5. daemon --------------------------------------------------------------------------------------

fn daemon_step(w: &mut Wizard, home: &Home) {
    w.heading("daemon");
    let this = env!("RITA_VERSION");
    match daemon::ping(home) {
        None => {
            w.found("the daemon is not running (hooks still enforce core policy in-process, more slowly).");
            if w.choose("Start it?", &[("yes", "start it"), ("no", "leave it")]).as_deref() == Some("yes")
                && sub(super::up::command(), super::up::run, &["up"]) == 0
            {
                w.done("started the daemon");
            }
        }
        Some(p) => {
            let build = p["build"].as_str().unwrap_or("an older build");
            if build == this {
                w.ok(format!("running, pid {}, same build", p["pid"]));
                return;
            }
            w.found(format!("the daemon (pid {}) runs {build}, this binary is {this}.", p["pid"]));
            if w.choose("Restart it on this build?", &[("yes", "restart it"), ("no", "leave it")]).as_deref() == Some("yes") {
                sub(super::down::command(), super::down::run, &["down"]);
                // `down` returns before the old daemon lets go of the socket; wait for it.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while daemon::ping(home).is_some() && std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                if sub(super::up::command(), super::up::run, &["up"]) == 0 {
                    w.done("restarted the daemon");
                }
            }
        }
    }
}

// 6. Claude Code ---------------------------------------------------------------------------------

fn claude_code(w: &mut Wizard, home: &Home, name: &str) {
    w.heading("Claude Code");
    let settings = super::claude_code::settings_path();
    let ws = super::claude_code::Workspace::new(home.state.join("claude-code"), settings.clone());
    let status = ws.status().unwrap_or(serde_json::Value::Null);
    let plugin = home.state.join("claude-code/plugin");
    let mut needs_sync = None;
    if status.is_null() || !plugin.is_dir() {
        needs_sync = Some(format!("the skill plugin is not built ({} is missing); Claude Code sessions that load it fail at start.", plugin.display()));
    } else if status["profile"].as_str() != Some(name) {
        needs_sync = Some(format!("the skill plugin was built for {}, not {name:?}.", status["profile"]));
    } else if status["missing"].as_array().is_some_and(|m| !m.is_empty()) {
        needs_sync = Some(format!("{} generated file(s) are missing.", status["missing"].as_array().map(Vec::len).unwrap_or(0)));
    }
    match needs_sync {
        None => w.ok(format!("skill plugin built for {name:?}: {} file(s), generated {}", status["files"], status["generated_at"].as_str().unwrap_or("?"))),
        Some(why) => {
            w.found(why);
            if w.choose("Sync it now?", &[("yes", "sync"), ("no", "leave it")]).as_deref() == Some("yes")
                && sub(super::claude_code::command(), super::claude_code::run, &["claude-code", "sync"]) == 0
            {
                w.done("synced the skill plugin");
            }
        }
    }
    let registered = std::fs::read_to_string(&settings).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
    let dirs = registered.as_ref().and_then(|v| v["env"]["CLAUDE_CODE_PLUGIN_DIRS"].as_str().map(str::to_string)).unwrap_or_default();
    if dirs.split(':').any(|d| Path::new(d) == plugin) {
        w.ok(format!("registered in {}", settings.display()));
    } else {
        w.note(format!("not registered in {}: Claude Code loads it only from `--plugin-dir` (a launcher may pass it) or CLAUDE_CODE_PLUGIN_DIRS.", settings.display()));
        if w.mode == Mode::Ask
            && w.choose("Register it (and rita's hooks plugin) in Claude Code's settings?", &[("no", "no, my launcher passes --plugin-dir"), ("yes", "yes, register (the settings file is backed up first)")]).as_deref()
                == Some("yes")
            && sub(super::claude_code::command(), super::claude_code::run, &["claude-code", "sync", "--register"]) == 0
        {
            w.done(format!("registered in {}", settings.display()));
        }
    }
}

// 7. approvals -----------------------------------------------------------------------------------

fn approvals(w: &mut Wizard) {
    w.heading("approvals");
    let file = super::approvals::operator_file();
    let set = std::fs::read_to_string(&file).ok().and_then(|t| t.parse::<toml::Table>().ok()).is_some_and(|t| {
        t.contains_key("default") || t.get("approvals").and_then(toml::Value::as_table).is_some_and(|a| a.contains_key("default"))
    });
    if set {
        w.ok(format!("how asks are answered is set in {} (`rita approvals show`)", file.display()));
        return;
    }
    w.found("no approval mode is chosen for this machine.");
    if !w.operator || w.mode == Mode::Yes {
        w.note("Run `rita setup` in your own terminal to choose one.");
        return;
    }
    if w.choose("Choose one now (rita setup)?", &[("yes", "yes"), ("no", "later")]).as_deref() == Some("yes")
        && sub(super::setup::command(), super::setup::run, &["setup"]) == 0
    {
        w.done("chose an approval mode");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_key_replaces_or_adds_before_the_first_table() {
        let dir = std::env::temp_dir().join(format!("rita-init-{}", std::process::id()));
        let path = dir.join("config.toml");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "# keep me\nprofile = \"a\"\n[table]\nprofile_path = \"not top level\"\n").unwrap();
        set_key(&path, "profile_path", "[\"~/x\"]").unwrap();
        set_key(&path, "profile", "\"b\"").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "# keep me\nprofile = \"b\"\nprofile_path = [\"~/x\"]\n[table]\nprofile_path = \"not top level\"\n");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn env_sh_exports_are_read() {
        let dir = std::env::temp_dir().join(format!("rita-init-env-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("env.sh"), "# c\nexport RITA_PROFILE_PATH=/a/profiles:/b/profiles\nexport RITA_PROFILE=x\n").unwrap();
        let home = Home::at(&dir);
        assert_eq!(env_sh(&home, "RITA_PROFILE_PATH"), [PathBuf::from("/a/profiles"), PathBuf::from("/b/profiles")]);
        assert!(env_sh(&home, "RITA_PLUGIN_PATH").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
