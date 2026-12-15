//! `rita test <plugin>`: run one plugin's own tests and scenarios. No agent, no model, no network.
//!
//! Three layers, each run when the plugin has it:
//! 1. Rust unit tests (`cargo test`), for built-in plugins and plugins with a `rust/` crate;
//! 2. Python unit tests in `tests/test_*.py`, with the SDK on `PYTHONPATH`;
//! 3. `scenarios/*.json`: one event or one invoke through the real engine and plugin host, with
//!    only this plugin enabled, checked against `expect`.

use crate::app;
use clap::{Arg, ArgAction, ArgMatches, Command};
use rita_core::manifest::{Manifest, Tier};
use rita_core::{Engine, Home, Options};
use rita_sdk::EventKind;
use rita_store::sqlite::SqliteStore;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn command() -> Command {
    Command::new("test")
        .about("Run a plugin's unit tests and scenarios")
        .arg(Arg::new("plugin").help("Plugin name or directory").required_unless_present("all"))
        .arg(Arg::new("all").long("all").action(ArgAction::SetTrue).help("Every plugin under ./plugins"))
        .arg(Arg::new("no-cargo").long("no-cargo").action(ArgAction::SetTrue).help("Skip Rust unit tests (CI runs them once for the workspace)"))
}

pub fn run(m: &ArgMatches) -> i32 {
    let home = app::home();
    let dirs: Vec<PathBuf> = if m.get_flag("all") {
        let root = home.root.clone().unwrap_or_else(|| PathBuf::from(".")).join("plugins");
        let mut found: Vec<PathBuf> =
            std::fs::read_dir(&root).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.join("plugin.toml").is_file()).collect();
        found.sort();
        found
    } else {
        let arg = m.get_one::<String>("plugin").expect("required");
        let direct = PathBuf::from(arg);
        let found = if direct.join("plugin.toml").is_file() {
            Some(direct)
        } else {
            let mut search = vec![PathBuf::from("plugins")];
            search.extend(home.plugin_dirs());
            search.into_iter().map(|d| d.join(arg)).find(|d| d.join("plugin.toml").is_file())
        };
        match found {
            Some(d) => vec![d],
            None => return app::fail(format!("no plugin {arg:?} found. Fix: give its directory, or run from the checkout root.")),
        }
    };
    let mut failed = 0;
    for dir in &dirs {
        let dir = dir.canonicalize().unwrap_or_else(|_| dir.clone());
        match test_plugin(&dir, &home, !m.get_flag("no-cargo")) {
            Ok(summary) => println!("ok    {:<20} {summary}", name_of(&dir)),
            Err(e) => {
                println!("FAIL  {:<20} {e}", name_of(&dir));
                failed += 1;
            }
        }
    }
    if failed > 0 {
        return app::fail(format!("{failed} plugin(s) failed."));
    }
    0
}

fn name_of(dir: &Path) -> String {
    dir.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn sh(program: &str, args: &[&str], cwd: &Path, env: &[(&str, String)]) -> Result<(), String> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args).current_dir(cwd);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().map_err(|e| format!("cannot run {program}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let tail: Vec<&str> = text.lines().rev().take(25).collect();
    Err(format!("`{program} {}` failed:\n{}", args.join(" "), tail.into_iter().rev().collect::<Vec<_>>().join("\n")))
}

fn test_plugin(dir: &Path, home: &Home, cargo: bool) -> Result<String, String> {
    let name = name_of(dir);
    let text = std::fs::read_to_string(dir.join("plugin.toml")).map_err(|e| e.to_string())?;
    let manifest = Manifest::parse(&text)?;
    if manifest.name != name {
        return Err(format!("plugin.toml says name = {:?} but the directory is {name:?}.", manifest.name));
    }
    if !dir.join("README.md").is_file() {
        return Err("README.md is missing: every plugin says what it is for, its events and one example.".into());
    }
    let mut ran = Vec::new();
    let root = home.root.clone();
    if cargo && manifest.tier == Tier::Builtin {
        let root = root.clone().ok_or("built-in plugins are tested from a checkout (set RITA_ROOT).")?;
        let filter = format!("{}::", name.replace('-', "_"));
        sh("cargo", &["test", "-q", "-p", "rita-builtins", &filter], &root, &[])?;
        ran.push("rust unit tests".to_string());
    }
    if dir.join("rust/Cargo.toml").is_file() {
        if cargo {
            sh("cargo", &["test", "-q"], &dir.join("rust"), &[])?;
            ran.push("rust unit tests".to_string());
        }
        sh("cargo", &["build", "-q", "--release"], &dir.join("rust"), &[])?;
    }
    let has_py = std::fs::read_dir(dir.join("tests")).into_iter().flatten().flatten().any(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        n.starts_with("test_") && n.ends_with(".py")
    });
    if has_py {
        let sdk = home.sdk_python().ok_or("the Python SDK was not found. Fix: set RITA_SDK_PATH to sdk/python.")?;
        let env = [("PYTHONPATH", sdk.display().to_string()), ("PYTHONDONTWRITEBYTECODE", "1".to_string())];
        sh("python3", &["-m", "unittest", "discover", "-s", "tests", "-p", "test_*.py"], dir, &env)?;
        ran.push("python unit tests".to_string());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir.join("scenarios"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    if manifest.has_kind("adapter") {
        files.clear();
    }
    for file in &files {
        let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
        let sc: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
        scenario(dir, &name, &sc, home).map_err(|e| format!("scenario {}: {e}", file.file_name().unwrap_or_default().to_string_lossy()))?;
    }
    if !files.is_empty() {
        ran.push(format!("{} scenario(s)", files.len()));
    }
    if manifest.has_kind("skill") {
        // What its rules, skills and agents name must exist: `rita refs check --offline` for this plugin.
        let n = crate::commands::refs::test_plugin(home, &name, dir)?;
        if n > 0 {
            ran.push(format!("{n} reference(s)"));
        }
    }
    if ran.is_empty() && !cargo && manifest.tier == Tier::Builtin {
        ran.push("Rust unit tests run by `cargo test`".into());
    }
    if ran.is_empty() {
        return Err("it has no tests and no scenarios. Fix: add scenarios/*.json (see docs/plugins.md).".into());
    }
    Ok(ran.join(", "))
}

/// Minimal TOML for a scenario's `config` object (strings, numbers, booleans and arrays of them).
fn toml_value(v: &Value) -> String {
    match v {
        Value::Array(a) => format!("[{}]", a.iter().map(toml_value).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!("{{ {} }}", o.iter().map(|(k, v)| format!("{k} = {}", toml_value(v))).collect::<Vec<_>>().join(", ")),
        other => other.to_string(),
    }
}

fn scenario(dir: &Path, name: &str, sc: &Value, home: &Home) -> Result<(), String> {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let tmp = std::env::temp_dir().join(format!("rita-test-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let profile_dir = tmp.join("profiles/scenario");
    std::fs::create_dir_all(&profile_dir).map_err(|e| e.to_string())?;
    let mut profile = format!("[profile]\nname = \"scenario\"\n[plugins]\nenable = [\"{name}\"]\n[switches]\n{name} = \"enforce\"\n");
    if let Some(config) = sc["config"].as_object() {
        profile += &format!("[config.{name}]\n");
        for (k, v) in config {
            profile += &format!("{k} = {}\n", toml_value(v));
        }
    }
    std::fs::write(profile_dir.join("profile.toml"), profile).map_err(|e| e.to_string())?;
    std::env::set_var("RITA_PLUGIN_PATH", dir.parent().unwrap_or(dir));
    let scenario_home = Home { config: tmp.clone(), state: tmp.join("state"), root: home.root.clone() };
    let store = Arc::new(SqliteStore::open(&scenario_home.db()).map_err(|e| e.to_string())?);
    let engine = Engine::new(scenario_home, store, app::builtins(), Options { profile: Some("scenario".into()), external: true, via: "test", never_block: false });
    let result = check(&engine, name, sc);
    engine.shutdown();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

fn check(engine: &Engine, name: &str, sc: &Value) -> Result<(), String> {
    let loaded = engine.loaded();
    if let Some(e) = &loaded.error {
        return Err(e.clone());
    }
    if let Some(why) = loaded.plugins.first().and_then(|p| p.is_missing()) {
        return Err(format!("the plugin does not load: {why}"));
    }
    let expect = &sc["expect"];
    let contains = |got: &str, key: &str| match expect[key].as_str() {
        Some(want) if !got.contains(want) => Err(format!("expected {key} {want:?}, got {got:?}")),
        _ => Ok(()),
    };
    let equals = |got: &Value, key: &str| match expect.get(key) {
        Some(want) if want != got => Err(format!("expected {key} = {want}, got {got}")),
        _ => Ok(()),
    };
    if let Some(action) = sc["invoke"].as_str() {
        let out = engine.invoke(name, action, sc["args"].clone(), "scenario");
        equals(&out["ok"], "ok")?;
        if let Some(want) = expect.get("result") {
            if *want != out["result"] {
                return Err(format!("expected result {want}, got {}", out["result"]));
            }
        }
        return contains(out["error"]["message"].as_str().unwrap_or_default(), "error_contains");
    }
    let event = sc["event"].as_str().and_then(EventKind::parse).ok_or("the scenario needs \"event\" or \"invoke\".")?;
    let out = engine.handle(rita_sdk::Request::new(event, "scenario", sc["input"].clone()));
    equals(&json!(out.decision), "decision")?;
    equals(&json!(out.rule), "rule")?;
    equals(&json!(out.grant), "grant")?;
    contains(&out.reason, "reason_contains")?;
    contains(&out.context.join("\n"), "context_contains")?;
    if let Some(want) = expect.get("route") {
        let got = out.route.as_ref().map(|r| r["route"].clone()).unwrap_or(Value::Null);
        if *want != got {
            return Err(format!("expected route {want}, got {got}"));
        }
    }
    Ok(())
}
