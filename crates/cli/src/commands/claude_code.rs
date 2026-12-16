//! `rita claude-code`: hand the active profile's skill plugins to Claude Code, and take them back.
//!
//! A `skill` plugin ships `rules/*.md`, `skills/<name>/SKILL.md` and `agents/*.md` for an agent to read.
//! The hooks do not carry them, so `sync` builds one Claude Code plugin from every enabled skill plugin,
//! under rita's state (`<state>/claude-code/plugin`): the skills and agents as they are, and the rules
//! as session-start context. Every file it writes is listed, with its sha256, in
//! `<state>/claude-code/manifest.json`, which is what `clean` and `reset` go by.
//!
//! - `sync` writes only under `<state>/claude-code/`. With `--register` it also adds the generated
//!   plugin and rita's own `claude-code` plugin to `env.CLAUDE_CODE_PLUGIN_DIRS` in Claude Code's
//!   settings, after copying the settings file, byte for byte, to `settings.before-rita.json`.
//! - `clean` removes the generated files that still match the manifest (an edited one is kept and
//!   named, unless `--force`) and takes back only the entries `--register` added.
//! - `reset` is `clean --force`, then the settings file as it was before rita: the original bytes when
//!   nothing else in it changed since, otherwise the current file with rita's entries removed.
//! - Neither removes the plugin directory itself: `clean` and `reset` leave an empty plugin there
//!   (`.claude-plugin/plugin.json` only), so a session started with `--plugin-dir` on it, by a
//!   launcher or already running, still starts instead of failing. `reset --purge` removes
//!   `<state>/claude-code/` entirely.
//!
//! - A skill plugin may also ship `commands/<name>`: executables the operator types (`! igo-login-viewer`).
//!   `sync` links each into the commands directory (`$RITA_COMMANDS_DIR`, else `~/.local/bin`, where
//!   rita itself is installed) and lists the link in the manifest; `clean` and `reset` remove the links
//!   that still point where sync put them. A file there that rita did not link is never replaced, and
//!   one name from two plugins is refused.
//!
//! - `restart` restarts background Claude Code sessions (the calling one, named ids, or `--all`) with
//!   `claude respawn`, from a detached process so a session can restart itself: `claude_code/restart.rs`.
//!
//! Every subcommand takes `--dry-run`. The settings file is `$CLAUDE_CONFIG_DIR/settings.json`, else
//! `~/.claude/settings.json`; registering rewrites it as sorted, two-space JSON.

use crate::app;
use clap::{Arg, ArgAction, ArgMatches, Command};
use rita_core::util::{iso, now_ms, sha256_hex};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[path = "claude_code/restart.rs"]
mod restart;

const PLUGIN_NAME: &str = "rita-skills";
const DIRS_VAR: &str = "CLAUDE_CODE_PLUGIN_DIRS";

pub fn command() -> Command {
    let dry = || Arg::new("dry-run").long("dry-run").action(ArgAction::SetTrue).help("Say what would change, and change nothing");
    Command::new("claude-code")
        .about("Hand the profile's skill plugins (rules, skills, agents, commands) to Claude Code; clean up or reset")
        .subcommand_required(true)
        .subcommand(
            Command::new("sync")
                .about("Build one Claude Code plugin from the enabled skill plugins, under rita's state; link their commands onto PATH")
                .arg(Arg::new("register").long("register").action(ArgAction::SetTrue)
                    .help("Also add it, and rita's claude-code plugin, to CLAUDE_CODE_PLUGIN_DIRS in Claude Code's settings (backed up first)"))
                .arg(Arg::new("force").long("force").action(ArgAction::SetTrue).help("Replace generated files even if they were edited"))
                .arg(dry()),
        )
        .subcommand(Command::new("status").about("What sync wrote, what was edited since, and what was registered")
            .arg(Arg::new("json").long("json").action(ArgAction::SetTrue)))
        .subcommand(
            Command::new("clean")
                .about("Remove what sync wrote and linked, and take back what --register added")
                .arg(Arg::new("force").long("force").action(ArgAction::SetTrue).help("Remove generated files even if they were edited"))
                .arg(dry()),
        )
        .subcommand(
            Command::new("reset")
                .about("clean --force, then Claude Code's settings as they were before rita; an empty plugin stays for --plugin-dir")
                .arg(Arg::new("purge").long("purge").action(ArgAction::SetTrue)
                    .help("Also remove the plugin directory (a session started with --plugin-dir on it then fails at start)"))
                .arg(dry()),
        )
        .subcommand(
            Command::new("restart")
                .about("Restart background Claude Code sessions (this one by default, or --all): each keeps its name, conversation and Remote Control")
                .arg(Arg::new("id").num_args(0..).help("Short ids of background sessions (`claude agents`); default: the session this runs in"))
                .arg(Arg::new("all").long("all").action(ArgAction::SetTrue).conflicts_with("id")
                    .help("Every background session on this machine, this one last"))
                .arg(Arg::new("delay").long("delay").value_parser(clap::value_parser!(u64).range(0..=restart::DELAY_MAX))
                    .default_value("15").help("Seconds to wait before restarting, so the reply that ran it gets out first (0-600)"))
                .arg(dry()),
        )
}

pub fn run(m: &ArgMatches) -> i32 {
    let home = app::home();
    let ws = Workspace::new(home.state.join("claude-code"), settings_path());
    let (name, sub) = m.subcommand().expect("a subcommand is required");
    let dry = sub.try_get_one::<bool>("dry-run").ok().flatten().copied().unwrap_or(false);
    let force = sub.try_get_one::<bool>("force").ok().flatten().copied().unwrap_or(false);
    let result = match name {
        "sync" => sources(&home).and_then(|(profile, src)| {
            let root = home.root.as_ref().map(|r| r.join("plugins/claude-code")).filter(|p| p.join(".claude-plugin").is_dir());
            let mut lines =
                ws.sync(&profile, &src, force, sub.get_flag("register").then_some(root).flatten().as_deref(), sub.get_flag("register"), dry)?;
            if !dry {
                // The refs plugin names the stale rule when a session misses a tool; it reads this index.
                match super::refs::write_index(&home, &src) {
                    Ok(p) => lines.push(format!("wrote the rule reference index {}", p.display())),
                    Err(e) => lines.push(format!("rita refs: could not write the index: {e}")),
                }
            }
            Ok(lines)
        }),
        "status" => ws.status().map(|v| {
            if sub.get_flag("json") { vec![v.to_string()] } else { describe(&v) }
        }),
        "clean" => ws.clean(force, dry),
        "reset" => ws.reset(dry, sub.get_flag("purge")),
        "restart" => restart_sessions(&home, sub, dry),
        _ => unreachable!("clap knows the subcommands"),
    };
    match result {
        Ok(lines) => {
            for l in lines {
                println!("{l}");
            }
            0
        }
        Err(e) => app::fail(format!("rita claude-code {name}: {e}")),
    }
}

fn restart_sessions(home: &rita_core::Home, m: &ArgMatches, dry: bool) -> Result<Vec<String>, String> {
    let claude = std::env::var("CLAUDE_BIN").ok().filter(|c| !c.is_empty()).unwrap_or_else(|| "claude".into());
    let job = std::env::var("CLAUDE_JOB_DIR").ok();
    let own = restart::own_id(job.as_deref());
    let ids: Vec<String> = m.get_many::<String>("id").map(|v| v.cloned().collect()).unwrap_or_default();
    let interactive_here = job.is_none() && std::env::var_os("CLAUDECODE").is_some();
    let plan = restart::plan(&restart::sessions(&claude)?, &ids, m.get_flag("all"), own.as_deref(), interactive_here)?;
    let delay = *m.get_one::<u64>("delay").unwrap_or(&restart::DELAY_DEFAULT);
    let log = home.state.join("claude-code/restart.log");
    if !dry {
        restart::spawn(&claude, &plan, delay, &log, std::env::vars())?;
    }
    Ok(restart::describe(&plan, own.as_deref(), delay, &log, dry))
}

/// `$CLAUDE_CONFIG_DIR/settings.json`, else `~/.claude/settings.json`.
pub fn settings_path() -> PathBuf {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    match env("CLAUDE_CONFIG_DIR") {
        Some(d) => d.join("settings.json"),
        None => env("HOME").unwrap_or_default().join(".claude/settings.json"),
    }
}

/// The active profile's name and its enabled skill plugins, as (name, directory).
pub(crate) fn sources(home: &rita_core::util::Home) -> Result<(String, Vec<(String, PathBuf)>), String> {
    let name = home.active_profile().ok_or("no active profile. Fix: `profile = \"<name>\"` in config.toml, RITA_PROFILE, or --profile <name>")?;
    if let Some((_, file, base)) = super::profile::ensure_active(home) {
        eprintln!("rita: profile {name:?} was not found; created {} from {base:?}.", file.display());
    }
    let profile = rita_core::profile::Profile::load(&name, home)?;
    let mut out = Vec::new();
    for (dir, manifest) in super::plugin::discover() {
        if let (Some(dir), Ok(m)) = (dir, manifest) {
            if m.has_kind("skill") && profile.enable.contains(&m.name) {
                out.push((m.name, dir));
            }
        }
    }
    Ok((name, out))
}

fn describe(v: &Value) -> Vec<String> {
    if v.is_null() {
        return vec!["nothing synced: `rita claude-code sync` builds the plugin".into()];
    }
    let mut out = vec![format!("profile {} at {}, {} file(s) in {}", v["profile"].as_str().unwrap_or("?"),
                               v["generated_at"].as_str().unwrap_or("?"), v["files"], v["plugin_dir"].as_str().unwrap_or("?"))];
    for k in ["edited", "missing"] {
        for f in v[k].as_array().into_iter().flatten() {
            out.push(format!("  {k}: {}", f.as_str().unwrap_or("?")));
        }
    }
    match v["registered"].as_array() {
        Some(dirs) if !dirs.is_empty() => out.push(format!("registered in {}: {}", v["settings"].as_str().unwrap_or("?"),
                                                           dirs.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(":"))),
        _ => out.push("not registered: load it with `claude --plugin-dir <plugin_dir>`, or sync --register".into()),
    }
    if let Some(c) = v["commands"].as_array().filter(|c| !c.is_empty()) {
        out.push(format!("{} command(s) linked in {}: {}", c.len(), v["commands_dir"].as_str().unwrap_or("?"),
                         c.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")));
    }
    out
}

/// What `sync` builds and what `clean` and `reset` undo, rooted at `<state>/claude-code`.
pub struct Workspace {
    pub dir: PathBuf,
    pub settings: PathBuf,
    /// Where `sync` links the skill plugins' `commands/`: `$RITA_COMMANDS_DIR`, else `~/.local/bin`.
    pub commands_dir: PathBuf,
}

/// `$RITA_COMMANDS_DIR`, else `~/.local/bin`.
pub fn commands_dir() -> PathBuf {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    env("RITA_COMMANDS_DIR").unwrap_or_else(|| env("HOME").unwrap_or_default().join(".local/bin"))
}

impl Workspace {
    pub fn new(dir: PathBuf, settings: PathBuf) -> Workspace {
        Workspace { dir, settings, commands_dir: commands_dir() }
    }
    fn plugin(&self) -> PathBuf {
        self.dir.join("plugin")
    }
    fn manifest_path(&self) -> PathBuf {
        self.dir.join("manifest.json")
    }
    fn backup(&self) -> PathBuf {
        self.dir.join("settings.before-rita.json")
    }
    fn manifest(&self) -> Result<Option<Value>, String> {
        match fs::read_to_string(self.manifest_path()) {
            Ok(t) => serde_json::from_str(&t).map(Some).map_err(|e| format!("{}: {e}", self.manifest_path().display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", self.manifest_path().display())),
        }
    }

    /// The generated files, relative to the plugin directory, with their contents and where each came from.
    fn build(&self, profile: &str, sources: &[(String, PathBuf)]) -> Result<BTreeMap<String, (Vec<u8>, String)>, String> {
        let mut files: BTreeMap<String, (Vec<u8>, String)> = BTreeMap::new();
        let mut put = |rel: String, bytes: Vec<u8>, from: String| -> Result<(), String> {
            if let Some((_, other)) = files.get(&rel) {
                return Err(format!("{rel} comes from both {other} and {from}. Fix: rename one, or switch one plugin off in the profile"));
            }
            files.insert(rel, (bytes, from));
            Ok(())
        };
        let mut context = format!(
            "# Rules from rita profile `{profile}`\n\nGenerated by `rita claude-code sync`; `rita claude-code clean` removes it. Each section names its plugin and file.\n"
        );
        for (name, dir) in sources {
            for sub in ["skills", "agents"] {
                for path in walk(&dir.join(sub)) {
                    let rel = path.strip_prefix(dir).expect("under dir").to_string_lossy().replace('\\', "/");
                    let bytes = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                    put(rel.clone(), bytes, format!("{name}/{rel}"))?;
                }
            }
            for path in walk(&dir.join("rules")).into_iter().filter(|p| p.extension().is_some_and(|e| e == "md")) {
                let rel = path.strip_prefix(dir).expect("under dir").to_string_lossy().replace('\\', "/");
                let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                context.push_str(&format!("\n<!-- {name}/{rel} -->\n{}\n", text.trim_end()));
            }
        }
        let names: Vec<&str> = sources.iter().map(|(n, _)| n.as_str()).collect();
        let plugin_json = json!({"name": PLUGIN_NAME, "version": env!("RITA_VERSION").split(' ').next().unwrap_or("0.0.0"),
            "description": format!("Generated by `rita claude-code sync` from rita profile `{profile}` ({}). `rita claude-code clean` removes it.", names.join(", "))});
        put(".claude-plugin/plugin.json".into(), pretty(&plugin_json).into_bytes(), "rita".into())?;
        put("context.md".into(), context.into_bytes(), "rita: every enabled skill plugin's rules/".into())?;
        let hooks = json!({"description": "The profile's rules, as context at session start (and after a compaction).",
            "hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "cat \"${CLAUDE_PLUGIN_ROOT}/context.md\"", "timeout": 5}]}]}});
        put("hooks/hooks.json".into(), pretty(&hooks).into_bytes(), "rita".into())?;
        Ok(files)
    }

    pub fn sync(&self, profile: &str, sources: &[(String, PathBuf)], force: bool, rita_plugin: Option<&Path>, register: bool,
                dry: bool) -> Result<Vec<String>, String> {
        let files = self.build(profile, sources)?;
        let commands = plugin_commands(sources)?;
        let previous = self.manifest()?;
        let edited = previous.as_ref().map(|m| self.edited(m)).unwrap_or_default();
        if !edited.is_empty() && !force {
            return Err(format!("generated files were edited since the last sync: {}. Fix: move your edits into the source plugin, then sync --force",
                               edited.join(", ")));
        }
        let mut out = vec![format!("{} {} file(s) from {} skill plugin(s) of profile `{profile}` into {}",
                                   if dry { "would write" } else { "wrote" }, files.len(), sources.len(), self.plugin().display())];
        let mut registered = previous.as_ref().map(|m| m["registered"].clone()).unwrap_or(Value::Null);
        if register {
            let mut want = vec![self.plugin()];
            want.extend(rita_plugin.map(Path::to_path_buf));
            let (record, lines) = self.register(&want, &registered, dry)?;
            registered = record;
            out.extend(lines);
        }
        let (linked, lines) = self.link_commands(&commands, previous.as_ref(), dry)?;
        out.extend(lines);
        if dry {
            return Ok(out);
        }
        if let Some(m) = &previous {
            self.remove_files(m, true)?;
        }
        let mut listed = Map::new();
        for (rel, (bytes, from)) in &files {
            let path = self.plugin().join(rel);
            fs::create_dir_all(path.parent().expect("a parent")).map_err(|e| format!("{}: {e}", path.display()))?;
            fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
            listed.insert(rel.clone(), json!({"sha256": sha256_hex(bytes), "from": from}));
        }
        let manifest = json!({"version": 1, "profile": profile, "rita": env!("RITA_VERSION"), "generated_at": iso(now_ms()),
                              "plugin_dir": self.plugin(), "files": listed, "registered": registered,
                              "commands_dir": self.commands_dir, "commands": linked});
        fs::write(self.manifest_path(), pretty(&manifest)).map_err(|e| format!("{}: {e}", self.manifest_path().display()))?;
        if registered.is_null() {
            out.push(format!("load it with: claude --plugin-dir {}  (or sync --register)", self.plugin().display()));
        }
        Ok(out)
    }

    /// Add `want` to CLAUDE_CODE_PLUGIN_DIRS; the record lists only what this added, the backup is taken once.
    fn register(&self, want: &[PathBuf], before: &Value, dry: bool) -> Result<(Value, Vec<String>), String> {
        let original = read_opt(&self.settings)?;
        let mut doc: Value = match &original {
            Some(b) => serde_json::from_slice(b).map_err(|e| format!("{} is not JSON ({e}); nothing was changed", self.settings.display()))?,
            None => json!({}),
        };
        let obj = doc.as_object_mut().ok_or_else(|| format!("{} is not a JSON object; nothing was changed", self.settings.display()))?;
        let env = obj.entry("env").or_insert_with(|| json!({}));
        let env = env.as_object_mut().ok_or("settings `env` is not an object; nothing was changed")?;
        let mut dirs: Vec<String> = env.get(DIRS_VAR).and_then(Value::as_str).unwrap_or("").split(':').filter(|s| !s.is_empty()).map(String::from).collect();
        let mut added: Vec<String> = before["added"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
        let mut lines = Vec::new();
        for w in want {
            let w = w.display().to_string();
            if !dirs.contains(&w) {
                dirs.push(w.clone());
                if !added.contains(&w) {
                    added.push(w.clone());
                }
                lines.push(format!("{} {w} to {DIRS_VAR} in {}", if dry { "would add" } else { "added" }, self.settings.display()));
            }
        }
        let record = if before.is_null() {
            json!({"settings": self.settings, "added": added, "file_existed": original.is_some()})
        } else {
            let mut r = before.clone();
            r["added"] = json!(added);
            r
        };
        if lines.is_empty() {
            return Ok((record, vec![format!("already registered in {}", self.settings.display())]));
        }
        if !dry {
            fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
            if !self.backup().exists() {
                if let Some(b) = &original {
                    fs::write(self.backup(), b).map_err(|e| format!("{}: {e}", self.backup().display()))?;
                    lines.push(format!("kept your settings as they were in {}", self.backup().display()));
                }
            }
            env.insert(DIRS_VAR.into(), json!(dirs.join(":")));
            write_settings(&self.settings, &doc)?;
        }
        Ok((record, lines))
    }

    /// Generated files whose contents no longer match the manifest.
    fn edited(&self, m: &Value) -> Vec<String> {
        let mut out = Vec::new();
        for (rel, f) in m["files"].as_object().into_iter().flatten() {
            if let Ok(b) = fs::read(self.plugin().join(rel)) {
                if f["sha256"].as_str() != Some(sha256_hex(&b).as_str()) {
                    out.push(rel.clone());
                }
            }
        }
        out
    }

    /// Remove the manifest's files (an edited one only with `force`); returns what was kept.
    fn remove_files(&self, m: &Value, force: bool) -> Result<Vec<String>, String> {
        let edited = self.edited(m);
        let mut kept = Vec::new();
        for rel in m["files"].as_object().into_iter().flatten().map(|(k, _)| k) {
            if edited.contains(rel) && !force {
                kept.push(rel.clone());
                continue;
            }
            let path = self.plugin().join(rel);
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
        prune(&self.plugin());
        Ok(kept)
    }

    pub fn status(&self) -> Result<Value, String> {
        let Some(m) = self.manifest()? else { return Ok(Value::Null) };
        let missing: Vec<String> = m["files"].as_object().into_iter().flatten().map(|(k, _)| k.clone())
            .filter(|rel| !self.plugin().join(rel).exists()).collect();
        Ok(json!({"profile": m["profile"], "generated_at": m["generated_at"], "plugin_dir": m["plugin_dir"],
                  "files": m["files"].as_object().map(|f| f.len()).unwrap_or(0), "edited": self.edited(&m), "missing": missing,
                  "settings": m["registered"]["settings"], "registered": m["registered"]["added"],
                  "commands_dir": m["commands_dir"], "commands": m["commands"].as_object().map(|c| c.keys().cloned().collect::<Vec<_>>()).unwrap_or_default()}))
    }

    pub fn clean(&self, force: bool, dry: bool) -> Result<Vec<String>, String> {
        let Some(m) = self.manifest()? else { return Ok(vec!["nothing to clean: no manifest".into()]) };
        let edited = self.edited(&m);
        let files = m["files"].as_object().map(|f| f.len()).unwrap_or(0);
        let mut out = Vec::new();
        let keep: Vec<&String> = edited.iter().filter(|_| !force).collect();
        out.push(format!("{} {} generated file(s) from {}", if dry { "would remove" } else { "removed" }, files - keep.len(), self.plugin().display()));
        for k in &keep {
            out.push(format!("kept {k}: edited since sync (--force removes it)"));
        }
        out.extend(self.unregister(&m["registered"], dry)?);
        out.extend(self.unlink_commands(&m, None, dry)?);
        if dry {
            return Ok(out);
        }
        let kept = self.remove_files(&m, force)?;
        out.extend(self.leave_placeholder()?);
        if kept.is_empty() {
            let _ = fs::remove_file(self.manifest_path());
        } else {
            let mut m = m.clone();
            m["registered"] = Value::Null;
            m["commands"] = json!({});
            m["files"] = json!(m["files"].as_object().into_iter().flatten().filter(|(k, _)| kept.contains(k))
                               .map(|(k, v)| (k.clone(), v.clone())).collect::<Map<_, _>>());
            fs::write(self.manifest_path(), pretty(&m)).map_err(|e| e.to_string())?;
        }
        Ok(out)
    }

    /// Take back exactly the CLAUDE_CODE_PLUGIN_DIRS entries `register` added; anything else stays.
    fn unregister(&self, record: &Value, dry: bool) -> Result<Vec<String>, String> {
        let added: Vec<&str> = record["added"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if added.is_empty() {
            return Ok(vec![]);
        }
        let Some(bytes) = read_opt(&self.settings)? else { return Ok(vec![format!("{} is gone: nothing to take back", self.settings.display())]) };
        let mut doc: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{} is not JSON ({e}); take back by hand: {}", self.settings.display(), added.join(":")))?;
        let Some(env) = doc.get_mut("env").and_then(Value::as_object_mut) else { return Ok(vec![]) };
        let dirs: Vec<String> = env.get(DIRS_VAR).and_then(Value::as_str).unwrap_or("").split(':')
            .filter(|s| !s.is_empty() && !added.contains(s)).map(String::from).collect();
        if dirs.is_empty() {
            env.remove(DIRS_VAR);
        } else {
            env.insert(DIRS_VAR.into(), json!(dirs.join(":")));
        }
        if env.is_empty() {
            doc.as_object_mut().expect("an object").remove("env");
        }
        if !dry {
            write_settings(&self.settings, &doc)?;
        }
        Ok(vec![format!("{} {} from {DIRS_VAR} in {}", if dry { "would take back" } else { "took back" }, added.join(":"), self.settings.display())])
    }

    pub fn reset(&self, dry: bool, purge: bool) -> Result<Vec<String>, String> {
        let had_plugin = self.plugin().is_dir();
        let m = self.manifest()?;
        let record = m.as_ref().map(|m| m["registered"].clone()).unwrap_or(Value::Null);
        let mut out = Vec::new();
        if m.is_some() {
            out.extend(self.clean(true, dry)?);
        }
        let backup = read_opt(&self.backup())?;
        let current = read_opt(&self.settings)?;
        let same = |a: &[u8], b: &[u8]| serde_json::from_slice::<Value>(a).ok().zip(serde_json::from_slice::<Value>(b).ok()).is_some_and(|(x, y)| x == y);
        match (&backup, &current) {
            // Nothing else changed since rita's backup: the original bytes, formatting and key order included.
            (Some(b), Some(c)) if same(b, c) && b != c => {
                if !dry {
                    fs::write(&self.settings, b).map_err(|e| format!("{}: {e}", self.settings.display()))?;
                }
                out.push(format!("{} {} byte for byte from {}", if dry { "would restore" } else { "restored" }, self.settings.display(), self.backup().display()));
            }
            (Some(_), Some(_)) => out.push(format!("kept {}: it changed after rita's backup in other ways; rita's entries are out of it", self.settings.display())),
            (None, Some(c)) if record["file_existed"] == json!(false) && serde_json::from_slice::<Value>(c).ok() == Some(json!({})) => {
                if !dry {
                    fs::remove_file(&self.settings).map_err(|e| format!("{}: {e}", self.settings.display()))?;
                }
                out.push(format!("{} {}: rita created it and it holds nothing else", if dry { "would remove" } else { "removed" }, self.settings.display()));
            }
            _ => {}
        }
        if purge || !had_plugin {
            if !dry && self.dir.exists() {
                fs::remove_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
            }
            out.push(format!("{} {}", if dry { "would remove" } else { "removed" }, self.dir.display()));
            return Ok(out);
        }
        // Everything but the plugin directory; the placeholder stays for `--plugin-dir`.
        for e in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if e.file_name() == "plugin" || dry {
                continue;
            }
            let path = e.path();
            let gone = if path.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
            gone.map_err(|e| format!("{}: {e}", path.display()))?;
        }
        out.push(format!("{} the rest of {}", if dry { "would remove" } else { "removed" }, self.dir.display()));
        if !dry {
            out.extend(self.leave_placeholder()?);
        }
        Ok(out)
    }

    /// An empty plugin where the generated one was, so a session that loads it with `--plugin-dir`
    /// (a launcher, or a session already running) still starts. Not in the manifest: `sync`
    /// overwrites it, and `edited` never sees it.
    fn leave_placeholder(&self) -> Result<Vec<String>, String> {
        let file = self.plugin().join(".claude-plugin/plugin.json");
        if file.is_file() {
            return Ok(vec![]);
        }
        let body = json!({"name": PLUGIN_NAME, "version": env!("RITA_VERSION").split(' ').next().unwrap_or("0.0.0"),
            "description": "Emptied by `rita claude-code clean` or `reset`: no skills. `rita claude-code sync` fills it again."});
        fs::create_dir_all(file.parent().expect("a parent")).map_err(|e| format!("{}: {e}", file.display()))?;
        fs::write(&file, pretty(&body)).map_err(|e| format!("{}: {e}", file.display()))?;
        Ok(vec![format!("left an empty plugin at {} so sessions that load it still start (`reset --purge` removes it)", self.plugin().display())])
    }

    /// Link `commands` into the commands directory. A link the previous sync made is replaced or, when its
    /// command is gone, removed; anything else already at a name is left alone and named. Returns the
    /// manifest's `commands` record (only what is rita's link now) and what changed.
    fn link_commands(&self, commands: &BTreeMap<String, (PathBuf, String)>, previous: Option<&Value>, dry: bool)
                     -> Result<(Map<String, Value>, Vec<String>), String> {
        let prev = previous.map(|m| m["commands"].clone()).unwrap_or(Value::Null);
        let ours_before = |name: &str, link: &Path| prev[name]["target"].as_str().is_some_and(|t| is_link_to(link, t));
        let (mut record, mut linked, mut out) = (Map::new(), Vec::new(), Vec::new());
        for (name, (target, from)) in commands {
            let link = self.commands_dir.join(name);
            let t = target.display().to_string();
            let present = fs::symlink_metadata(&link).is_ok();
            if present && !is_link_to(&link, &t) && !ours_before(name, &link) {
                out.push(format!("skipped command {name}: {} is already there and rita did not link it", link.display()));
                continue;
            }
            if !is_link_to(&link, &t) {
                if !dry {
                    fs::create_dir_all(&self.commands_dir).map_err(|e| format!("{}: {e}", self.commands_dir.display()))?;
                    if present {
                        fs::remove_file(&link).map_err(|e| format!("{}: {e}", link.display()))?;
                    }
                    symlink(target, &link).map_err(|e| format!("{}: {e}", link.display()))?;
                }
                linked.push(name.clone());
            }
            record.insert(name.clone(), json!({"link": link, "target": t, "from": from}));
        }
        if !linked.is_empty() {
            out.push(format!("{} {} command(s) into {}: {}", if dry { "would link" } else { "linked" }, linked.len(),
                             self.commands_dir.display(), linked.join(", ")));
        }
        if let Some(m) = previous {
            out.extend(self.unlink_commands(m, Some(commands), dry)?);
        }
        if !record.is_empty() && !on_path(&self.commands_dir) {
            out.push(format!("{} is not on PATH: add it in your shell rc to run these commands", self.commands_dir.display()));
        }
        Ok((record, out))
    }

    /// Remove the manifest's command links that still point where sync put them, except names in `keep`.
    fn unlink_commands(&self, m: &Value, keep: Option<&BTreeMap<String, (PathBuf, String)>>, dry: bool) -> Result<Vec<String>, String> {
        let mut gone = Vec::new();
        let mut out = Vec::new();
        for (name, c) in m["commands"].as_object().into_iter().flatten() {
            if keep.is_some_and(|k| k.contains_key(name)) {
                continue;
            }
            let link = PathBuf::from(c["link"].as_str().unwrap_or_default());
            if is_link_to(&link, c["target"].as_str().unwrap_or_default()) {
                if !dry {
                    fs::remove_file(&link).map_err(|e| format!("{}: {e}", link.display()))?;
                }
                gone.push(name.clone());
            } else if fs::symlink_metadata(&link).is_ok() {
                out.push(format!("kept {}: it changed since sync, so it is not rita's link any more", link.display()));
            }
        }
        if !gone.is_empty() {
            let dir = m["commands_dir"].as_str().map(String::from).unwrap_or_else(|| self.commands_dir.display().to_string());
            out.insert(0, format!("{} {} command link(s) from {dir}: {}", if dry { "would remove" } else { "removed" }, gone.len(), gone.join(", ")));
        }
        Ok(out)
    }
}

/// Every enabled skill plugin's `commands/<name>` that is executable, as name -> (absolute path, plugin).
/// Hidden files, `*.md` and `*.test.*` are not commands. One name from two plugins is refused.
fn plugin_commands(sources: &[(String, PathBuf)]) -> Result<BTreeMap<String, (PathBuf, String)>, String> {
    let mut out: BTreeMap<String, (PathBuf, String)> = BTreeMap::new();
    for (plugin, dir) in sources {
        let Ok(cdir) = fs::canonicalize(dir.join("commands")) else { continue };
        let mut names: Vec<String> = fs::read_dir(&cdir).into_iter().flatten().flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        for name in names {
            if name.starts_with('.') || name.ends_with(".md") || name.contains(".test.") {
                continue;
            }
            let path = cdir.join(&name);
            if !executable(&path) {
                continue;
            }
            if let Some((_, other)) = out.get(&name) {
                return Err(format!("command {name} comes from both {other} and {plugin}. Fix: rename one, or switch one plugin off in the profile"));
            }
            out.insert(name, (path, plugin.clone()));
        }
    }
    Ok(out)
}

/// A regular file (through any symlink) with an execute bit.
fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// `link` is a symlink whose target is exactly `target`.
fn is_link_to(link: &Path, target: &str) -> bool {
    !target.is_empty()
        && fs::symlink_metadata(link).is_ok_and(|m| m.file_type().is_symlink())
        && fs::read_link(link).is_ok_and(|t| t.as_os_str() == std::ffi::OsStr::new(target))
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}
#[cfg(not(unix))]
fn symlink(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "commands are linked on Unix only"))
}

fn on_path(dir: &Path) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d == dir))
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).expect("a Value serialises") + "\n"
}

fn read_opt(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Write through a temporary file in the same directory, so a crash never leaves half a settings file.
fn write_settings(path: &Path, doc: &Value) -> Result<(), String> {
    let dir = path.parent().ok_or("settings path has no directory")?;
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".settings.json.rita-{}", std::process::id()));
    fs::write(&tmp, pretty(doc)).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Every file under `dir`, sorted; nothing when it is missing. Symlinks are not followed.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => out.push(e.path()),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

/// Remove empty directories under (and including) `dir`, deepest first.
fn prune(dir: &Path) {
    let mut dirs = vec![dir.to_path_buf()];
    let mut i = 0;
    while i < dirs.len() {
        for e in fs::read_dir(&dirs[i]).into_iter().flatten().flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(e.path());
            }
        }
        i += 1;
    }
    for d in dirs.iter().rev() {
        let _ = fs::remove_dir(d);
    }
}

#[cfg(test)]
mod tests {
    use super::{walk, Workspace, PLUGIN_NAME};
    use serde_json::{json, Value};
    use std::fs;
    use std::path::{Path, PathBuf};

    struct T(PathBuf);
    impl Drop for T {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn tmp() -> T {
        // A counter as well as the clock: macOS clocks tick in microseconds, and the tests run in parallel.
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!("rita-cc-test-{}-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        fs::create_dir_all(&p).unwrap();
        T(p)
    }
    fn skill_plugin(root: &Path, name: &str, skill: &str) -> (String, PathBuf) {
        let d = root.join("plugins").join(name);
        fs::create_dir_all(d.join("rules")).unwrap();
        fs::create_dir_all(d.join(format!("skills/{skill}"))).unwrap();
        fs::create_dir_all(d.join("agents")).unwrap();
        fs::write(d.join("rules/db.md"), format!("- {name}: read the database through bin/db-readonly.sh.\n")).unwrap();
        fs::write(d.join(format!("skills/{skill}/SKILL.md")), format!("---\nname: {skill}\ndescription: d\n---\nbody\n")).unwrap();
        fs::write(d.join("agents/helper.md"), "---\nname: helper\n---\n").unwrap();
        (name.to_string(), d)
    }
    fn ws(t: &T) -> Workspace {
        let mut w = Workspace::new(t.0.join("state/claude-code"), t.0.join("claude/settings.json"));
        w.commands_dir = t.0.join("bin");
        w
    }
    #[cfg(unix)]
    fn command(plugin: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(plugin.join("commands")).unwrap();
        let p = plugin.join("commands").join(name);
        fs::write(&p, "#!/bin/sh\necho hi\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn sync_builds_a_plugin_and_lists_every_file() {
        let t = tmp();
        let src = vec![skill_plugin(&t.0, "demo", "hello")];
        let w = ws(&t);
        w.sync("p", &src, false, None, false, false).unwrap();
        let plugin = w.dir.join("plugin");
        for f in [".claude-plugin/plugin.json", "skills/hello/SKILL.md", "agents/helper.md", "hooks/hooks.json", "context.md"] {
            assert!(plugin.join(f).is_file(), "{f}");
        }
        assert!(fs::read_to_string(plugin.join("context.md")).unwrap().contains("<!-- demo/rules/db.md -->"));
        let m: Value = serde_json::from_str(&fs::read_to_string(w.dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(m["files"].as_object().unwrap().len(), 5);
        assert!(!w.settings.exists(), "no --register: Claude Code's settings untouched");
    }

    #[test]
    fn seeded_red_two_plugins_with_one_skill_name_refuse() {
        let t = tmp();
        let src = vec![skill_plugin(&t.0, "a", "same"), skill_plugin(&t.0, "b", "same")];
        let e = ws(&t).sync("p", &src, false, None, false, false).unwrap_err();
        assert!(e.contains("comes from both") && e.contains("a/") && e.contains("b/"), "{e}");
    }

    #[test]
    fn clean_keeps_an_edited_file_unless_forced() {
        let t = tmp();
        let src = vec![skill_plugin(&t.0, "demo", "hello")];
        let w = ws(&t);
        w.sync("p", &src, false, None, false, false).unwrap();
        let edited = w.dir.join("plugin/skills/hello/SKILL.md");
        fs::write(&edited, "my edit\n").unwrap();
        let out = w.clean(false, false).unwrap().join("\n");
        assert!(out.contains("kept skills/hello/SKILL.md"), "{out}");
        assert_eq!(fs::read_to_string(&edited).unwrap(), "my edit\n");
        assert!(!w.dir.join("plugin/context.md").exists());
        assert!(w.sync("p", &src, false, None, false, false).unwrap_err().contains("edited since the last sync"));
        w.clean(true, false).unwrap();
        assert_eq!(files_under(&w.dir.join("plugin")), [".claude-plugin/plugin.json"], "forced: only the empty plugin is left");
    }

    #[test]
    fn dry_run_changes_nothing() {
        let t = tmp();
        let src = vec![skill_plugin(&t.0, "demo", "hello")];
        let w = ws(&t);
        fs::create_dir_all(w.settings.parent().unwrap()).unwrap();
        fs::write(&w.settings, "{\"theme\": \"dark\"}\n").unwrap();
        let out = w.sync("p", &src, false, Some(Path::new("/opt/rita/plugins/claude-code")), true, true).unwrap().join("\n");
        assert!(out.contains("would write") && out.contains("would add"), "{out}");
        assert!(!w.dir.exists());
        assert_eq!(fs::read_to_string(&w.settings).unwrap(), "{\"theme\": \"dark\"}\n");
    }

    #[test]
    fn register_then_reset_restores_settings_byte_for_byte() {
        let t = tmp();
        let src = vec![skill_plugin(&t.0, "demo", "hello")];
        let w = ws(&t);
        let original = "{\n    \"theme\": \"auto\",\n    \"env\": {\"CLAUDE_CODE_PLUGIN_DIRS\": \"/mine/plugin\", \"KEEP\": \"1\"}\n}\n";
        fs::create_dir_all(w.settings.parent().unwrap()).unwrap();
        fs::write(&w.settings, original).unwrap();
        w.sync("p", &src, false, Some(Path::new("/opt/rita/plugins/claude-code")), true, false).unwrap();
        let s: Value = serde_json::from_str(&fs::read_to_string(&w.settings).unwrap()).unwrap();
        let dirs = s["env"]["CLAUDE_CODE_PLUGIN_DIRS"].as_str().unwrap();
        assert!(dirs.starts_with("/mine/plugin:") && dirs.contains("claude-code/plugin") && dirs.ends_with("/opt/rita/plugins/claude-code"), "{dirs}");
        w.sync("p", &src, false, Some(Path::new("/opt/rita/plugins/claude-code")), true, false).unwrap();
        let again: Value = serde_json::from_str(&fs::read_to_string(&w.settings).unwrap()).unwrap();
        assert_eq!(again, s, "a second sync --register adds nothing");
        let out = w.reset(false, false).unwrap().join("\n");
        assert!(out.contains("byte for byte"), "{out}");
        assert_eq!(fs::read_to_string(&w.settings).unwrap(), original);
        assert_eq!(files_under(&w.dir), ["plugin/.claude-plugin/plugin.json"], "only the empty plugin stays");
        w.reset(false, true).unwrap();
        assert!(!w.dir.exists(), "--purge removes it all");
    }

    #[test]
    fn a_plugin_dir_emptied_by_reset_still_loads_and_sync_fills_it() {
        let t = tmp();
        let src = vec![skill_plugin(&t.0, "demo", "hello")];
        let w = ws(&t);
        w.sync("p", &src, false, None, false, false).unwrap();
        let out = w.reset(false, false).unwrap().join("\n");
        assert!(out.contains("left an empty plugin"), "{out}");
        let placeholder: Value = serde_json::from_str(&fs::read_to_string(w.dir.join("plugin/.claude-plugin/plugin.json")).unwrap()).unwrap();
        assert_eq!(placeholder["name"], PLUGIN_NAME);
        assert!(w.status().unwrap().is_null(), "no manifest: nothing synced");
        w.sync("p", &src, false, None, false, false).unwrap();
        assert!(w.dir.join("plugin/skills/hello/SKILL.md").is_file());
        assert!(w.status().unwrap()["edited"].as_array().unwrap().is_empty(), "the placeholder is not an edit");
    }

    fn files_under(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = walk(dir).iter().map(|p| p.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/")).collect();
        v.sort();
        v
    }

    #[test]
    fn clean_takes_back_only_what_it_added() {
        let t = tmp();
        let src = vec![skill_plugin(&t.0, "demo", "hello")];
        let w = ws(&t);
        fs::create_dir_all(w.settings.parent().unwrap()).unwrap();
        fs::write(&w.settings, "{\"env\": {\"CLAUDE_CODE_PLUGIN_DIRS\": \"/mine/plugin\"}}").unwrap();
        w.sync("p", &src, false, None, true, false).unwrap();
        // The operator adds a setting of their own after registering: reset must keep it.
        let mut s: Value = serde_json::from_str(&fs::read_to_string(&w.settings).unwrap()).unwrap();
        s["theme"] = json!("dark");
        fs::write(&w.settings, serde_json::to_string(&s).unwrap()).unwrap();
        let out = w.reset(false, false).unwrap().join("\n");
        assert!(out.contains("changed after rita's backup"), "{out}");
        let after: Value = serde_json::from_str(&fs::read_to_string(&w.settings).unwrap()).unwrap();
        assert_eq!(after, json!({"env": {"CLAUDE_CODE_PLUGIN_DIRS": "/mine/plugin"}, "theme": "dark"}));
    }

    #[test]
    fn reset_removes_a_settings_file_rita_created() {
        let t = tmp();
        let src = vec![skill_plugin(&t.0, "demo", "hello")];
        let w = ws(&t);
        w.sync("p", &src, false, None, true, false).unwrap();
        assert!(w.settings.is_file());
        w.reset(false, false).unwrap();
        assert!(!w.settings.exists(), "it did not exist before rita");
    }

    #[cfg(unix)]
    #[test]
    fn sync_links_commands_and_clean_removes_only_its_links() {
        let t = tmp();
        let (name, dir) = skill_plugin(&t.0, "demo", "hello");
        command(&dir, "demo-login");
        command(&dir, "demo-other");
        fs::write(dir.join("commands/README.md"), "not a command\n").unwrap();
        fs::write(dir.join("commands/not-executable"), "x\n").unwrap();
        let src = vec![(name, dir.clone())];
        let w = ws(&t);
        let out = w.sync("p", &src, false, None, false, false).unwrap().join("\n");
        assert!(out.contains("linked 2 command(s)"), "{out}");
        let link = w.commands_dir.join("demo-login");
        assert_eq!(fs::read_link(&link).unwrap(), fs::canonicalize(dir.join("commands/demo-login")).unwrap());
        assert!(!w.commands_dir.join("README.md").exists() && !w.commands_dir.join("not-executable").exists());
        assert_eq!(w.status().unwrap()["commands"], json!(["demo-login", "demo-other"]));
        let again = w.sync("p", &src, false, None, false, false).unwrap().join("\n");
        assert!(!again.contains("linked"), "a second sync changes no link: {again}");

        // A command the plugin drops is unlinked at the next sync.
        fs::remove_file(dir.join("commands/demo-other")).unwrap();
        let out = w.sync("p", &src, false, None, false, false).unwrap().join("\n");
        assert!(out.contains("removed 1 command link(s)") && !w.commands_dir.join("demo-other").exists(), "{out}");

        // The operator puts their own file where a link was: clean leaves it.
        fs::remove_file(&link).unwrap();
        fs::write(&link, "mine\n").unwrap();
        let out = w.clean(false, false).unwrap().join("\n");
        assert!(out.contains("kept") && out.contains("demo-login"), "{out}");
        assert_eq!(fs::read_to_string(&link).unwrap(), "mine\n");
    }

    #[cfg(unix)]
    #[test]
    fn sync_never_replaces_a_file_it_did_not_link_and_reset_unlinks() {
        let t = tmp();
        let (name, dir) = skill_plugin(&t.0, "demo", "hello");
        command(&dir, "taken");
        command(&dir, "free");
        let w = ws(&t);
        fs::create_dir_all(&w.commands_dir).unwrap();
        fs::write(w.commands_dir.join("taken"), "the operator's own\n").unwrap();
        let out = w.sync("p", &[(name, dir)], false, None, false, false).unwrap().join("\n");
        assert!(out.contains("skipped command taken") && out.contains("linked 1 command(s)"), "{out}");
        assert_eq!(fs::read_to_string(w.commands_dir.join("taken")).unwrap(), "the operator's own\n");
        let dry = w.reset(true, false).unwrap().join("\n");
        assert!(dry.contains("would remove 1 command link(s)") && w.commands_dir.join("free").exists(), "{dry}");
        w.reset(false, false).unwrap();
        assert!(fs::symlink_metadata(w.commands_dir.join("free")).is_err(), "reset unlinks it");
        assert!(w.commands_dir.join("taken").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn seeded_red_two_plugins_with_one_command_name_refuse() {
        let t = tmp();
        let a = skill_plugin(&t.0, "a", "one");
        let b = skill_plugin(&t.0, "b", "two");
        fs::remove_file(b.1.join("agents/helper.md")).unwrap();
        command(&a.1, "same");
        command(&b.1, "same");
        let e = ws(&t).sync("p", &[a, b], false, None, false, false).unwrap_err();
        assert!(e.contains("command same comes from both a and b"), "{e}");
    }

    #[test]
    fn reset_with_nothing_synced_is_harmless() {
        let t = tmp();
        let out = ws(&t).reset(false, false).unwrap();
        assert_eq!(out.len(), 1, "{out:?}");
    }
}
