//! `rita profile`: show a profile with its `extends` chain merged, or list what is installed.

use crate::app;
use clap::{Arg, ArgAction, ArgMatches, Command};
use rita_core::profile::Profile;
use serde_json::json;

pub fn command() -> Command {
    Command::new("profile")
        .about("Show or list profiles")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("show")
                .about("The resolved profile (the active one by default); exits 1 if it does not load")
                .arg(Arg::new("name"))
                .arg(Arg::new("json").long("json").action(ArgAction::SetTrue)),
        )
        .subcommand(Command::new("list").about("Profiles found on the search path"))
}

pub fn run(m: &ArgMatches) -> i32 {
    let home = app::home();
    match m.subcommand() {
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
