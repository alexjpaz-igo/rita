//! `rita profile`: show a profile with its `extends` chain merged, or list what is installed.

use crate::app;
use clap::{Arg, ArgAction, ArgMatches, Command};
use rita_core::profile::Profile;
use serde_json::json;

pub fn command() -> Command {
    Command::new("profile")
        .about("Show, list or create profiles")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("show")
                .about("The resolved profile (the active one by default); exits 1 if it does not load")
                .arg(Arg::new("name"))
                .arg(Arg::new("json").long("json").action(ArgAction::SetTrue)),
        )
        .subcommand(Command::new("list").about("Profiles found on the search path"))
        .subcommand(
            Command::new("new")
                .about("Create <config>/profiles/<name>/profile.toml extending another profile (default: minimal)")
                .arg(Arg::new("name").required(true))
                .arg(Arg::new("from").long("from").default_value("minimal").help("The profile it extends"))
                .arg(Arg::new("use").long("use").action(ArgAction::SetTrue).help("Also make it the active profile in config.toml")),
        )
}

pub fn run(m: &ArgMatches) -> i32 {
    let home = app::home();
    match m.subcommand() {
        Some(("new", sub)) => {
            let name = sub.get_one::<String>("name").expect("required");
            let base = sub.get_one::<String>("from").expect("defaulted");
            let file = match Profile::create(name, base, &home) {
                Ok(f) => f,
                Err(e) => return app::fail(e),
            };
            println!("created {} (extends {base})", file.display());
            if sub.get_flag("use") {
                if let Err(e) = set_active(&home, name) {
                    return app::fail(e);
                }
                println!("active profile is now {name} ({})", home.config.join("config.toml").display());
            }
            0
        }
        Some(("list", _)) => {
            let active = home.active_profile();
            let mut seen = Vec::new();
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
                    if seen.contains(&n) {
                        continue;
                    }
                    println!("{} {n}  ({})", if active.as_deref() == Some(n.as_str()) { "*" } else { " " }, dir.display());
                    seen.push(n);
                }
            }
            if active.is_none() {
                println!("* none  (core rules off until a profile switches them on; set RITA_PROFILE or `profile = \"...\"` in {})", home.config.join("config.toml").display());
            }
            0
        }
        Some(("show", sub)) => {
            let Some(name) = sub.get_one::<String>("name").cloned().or_else(|| home.active_profile()) else {
                println!("no profile is active: zero plugins, and core rules are off (opt-in until v1.0.0; the `secure` profile enforces them).");
                return 0;
            };
            let p = match Profile::load(&name, &home) {
                Ok(p) => p,
                Err(e) => return app::fail(e),
            };
            let switches: serde_json::Map<String, serde_json::Value> =
                p.switches.iter().map(|(k, v)| (k.clone(), json!(v.as_str()))).collect();
            let v = json!({
                "name": p.name, "description": p.description, "chain": p.chain, "enable": p.enable, "required": p.required,
                "switches": switches, "config": p.config, "dials": p.dials, "forbid_env": p.forbid_env, "aliases": p.aliases,
                "policy_files": p.policy_files.iter().map(|(src, f)| json!({"profile": src, "file": f})).collect::<Vec<_>>(),
            });
            if sub.get_flag("json") {
                println!("{v}");
            } else {
                println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            }
            // Loading the engine also checks the policy files and the plugins.
            match app::open_store(&home) {
                Ok(store) => {
                    let opts = rita_core::Options { profile: Some(name), external: false, via: "fallback" };
                    let engine = rita_core::Engine::new(home, store, app::builtins(), opts);
                    match &engine.loaded().error {
                        Some(e) => app::fail(e),
                        None => 0,
                    }
                }
                Err(e) => app::fail(e),
            }
        }
        _ => unreachable!("clap checks the subcommand"),
    }
}

/// Set `profile = "<name>"` in config.toml: replace the top-level line, else add one at the top.
/// Edits the text so comments and other keys stay as they are.
fn set_active(home: &rita_core::util::Home, name: &str) -> Result<(), String> {
    let path = home.config.join("config.toml");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let line = format!("profile = \"{name}\"");
    let mut done = false;
    let mut in_table = false;
    let mut out: Vec<String> = text
        .lines()
        .map(|l| {
            let t = l.trim_start();
            in_table |= t.starts_with('[');
            let key = t.split('=').next().unwrap_or("").trim();
            if !done && !in_table && key == "profile" && t.contains('=') {
                done = true;
                return line.clone();
            }
            l.to_string()
        })
        .collect();
    if !done {
        out.insert(0, line);
    }
    std::fs::create_dir_all(&home.config).map_err(|e| format!("{}: {e}", home.config.display()))?;
    std::fs::write(&path, out.join("\n") + "\n").map_err(|e| format!("{}: {e}", path.display()))
}
