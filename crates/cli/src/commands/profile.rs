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
            let file = match create(name, base, &home) {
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
                    let opts = rita_core::Options { profile: Some(name), external: false, via: "fallback", never_block: false };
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
pub fn set_active(home: &rita_core::util::Home, name: &str) -> Result<(), String> {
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

/// Create `<config>/profiles/<name>/profile.toml` extending `base`. Refuses a name already on the
/// search path (it would shadow it), a base that does not load, and a name with path characters.
pub fn create(name: &str, base: &str, home: &rita_core::util::Home) -> Result<std::path::PathBuf, String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(format!("profile name {name:?}: use letters, digits, '-' and '_'."));
    }
    if let Some(d) = home.profile_dirs().iter().map(|d| d.join(name)).find(|d| d.join("profile.toml").is_file()) {
        return Err(format!("profile {name:?} already exists at {}. Fix: pick another name, or edit that one.", d.display()));
    }
    Profile::load(base, home).map_err(|e| format!("cannot create {name:?} from {base:?}: {e}"))?;
    let file = home.config.join("profiles").join(name).join("profile.toml");
    let day = rita_core::util::day(rita_core::util::now_ms());
    let text = format!(
        "# Created by rita from `{base}` on {day}. It inherits everything from `{base}`; add or tighten here.\n\
         [profile]\nname = \"{name}\"\nextends = \"{base}\"\ndescription = \"{base}, plus local changes\"\n"
    );
    std::fs::create_dir_all(file.parent().unwrap_or(&home.config))
        .and_then(|_| std::fs::write(&file, text))
        .map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(file)
}

/// The base a missing active profile is created from: `profile_auto_create` in config.toml,
/// default `minimal`; `"off"` (or `false`) keeps failing closed.
fn auto_create_base(home: &rita_core::util::Home) -> Option<String> {
    let base = match home.config_table().and_then(|t| t.get("profile_auto_create").cloned()) {
        Some(toml::Value::String(s)) => s,
        Some(toml::Value::Boolean(false)) => return None,
        _ => "minimal".to_string(),
    };
    Some(base).filter(|b| !b.is_empty() && b != "off" && b != "none")
}

/// When the active profile (config.toml or RITA_PROFILE) is found nowhere on the search path,
/// create it from the auto-create base. Returns (name, file, base) when it created one.
pub fn ensure_active(home: &rita_core::util::Home) -> Option<(String, std::path::PathBuf, String)> {
    let name = home.active_profile()?;
    if home.profile_dirs().iter().any(|d| d.join(&name).join("profile.toml").is_file()) {
        return None;
    }
    let base = auto_create_base(home).filter(|b| *b != name)?;
    match create(&name, &base, home) {
        Ok(file) => Some((name, file, base)),
        Err(e) => {
            eprintln!("rita: profile {name:?} was not found and auto-create failed: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rita_core::util::Home;

    fn home_with(config: &str) -> (Home, std::path::PathBuf) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("rita-profile-new-{}-{n}", std::process::id()));
        std::fs::create_dir_all(dir.join("profiles/base")).unwrap();
        std::fs::write(dir.join("profiles/base/profile.toml"), "[profile]\nname = \"base\"\n[plugins]\nenable = [\"gitguard\"]\n").unwrap();
        std::fs::write(dir.join("config.toml"), config).unwrap();
        (Home::at(&dir), dir)
    }

    #[test]
    fn create_extends_the_base_and_refuses_duplicates() {
        let (home, dir) = home_with("");
        let file = create("mine", "base", &home).unwrap();
        assert_eq!(file, dir.join("profiles/mine/profile.toml"));
        let p = Profile::load("mine", &home).unwrap();
        assert_eq!(p.chain, ["base", "mine"]);
        assert_eq!(p.enable, ["gitguard"], "inherits the base unchanged");
        assert!(create("mine", "base", &home).unwrap_err().contains("already exists"));
        assert!(create("other", "ghost", &home).unwrap_err().contains("not found"));
        assert!(create("../x", "base", &home).unwrap_err().contains("letters"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_active_profile_is_created_once_unless_off() {
        let (home, dir) = home_with("profile = \"fresh\"\nprofile_auto_create = \"base\"\n");
        let (name, file, base) = ensure_active(&home).unwrap();
        assert_eq!((name.as_str(), base.as_str()), ("fresh", "base"));
        assert_eq!(file, dir.join("profiles/fresh/profile.toml"));
        assert_eq!(Profile::load("fresh", &home).unwrap().chain, ["base", "fresh"]);
        assert!(ensure_active(&home).is_none(), "created once");
        std::fs::write(dir.join("config.toml"), "profile = \"other\"\nprofile_auto_create = \"off\"\n").unwrap();
        assert!(ensure_active(&home).is_none());
        assert!(!dir.join("profiles/other").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn config_toml_profile_path_is_searched() {
        let (home, dir) = home_with("");
        std::fs::create_dir_all(dir.join("module/profiles/team")).unwrap();
        std::fs::write(dir.join("module/profiles/team/profile.toml"), "[profile]\nname = \"team\"\n").unwrap();
        std::fs::write(dir.join("config.toml"), format!("profile_path = [{:?}]\n", dir.join("module/profiles"))).unwrap();
        assert_eq!(Profile::load("team", &home).unwrap().chain, ["team"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
