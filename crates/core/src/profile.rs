//! Profiles: a directory with a `profile.toml` that says which plugins load, which policy files
//! apply and how each feature's switch is set. A profile can extend another; the child can add
//! and tighten, never remove or loosen. Errors name the field and the fix.

use crate::util::Home;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// The one switch every feature has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Switch {
    Off,
    /// Runs and is recorded, but its answer is not applied.
    Shadow,
    Enforce,
}

impl Switch {
    pub fn parse(s: &str) -> Option<Switch> {
        match s {
            "off" => Some(Switch::Off),
            "shadow" => Some(Switch::Shadow),
            "enforce" => Some(Switch::Enforce),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Switch::Off => "off",
            Switch::Shadow => "shadow",
            Switch::Enforce => "enforce",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    profile: RawHead,
    #[serde(default)]
    plugins: RawPlugins,
    #[serde(default)]
    switches: BTreeMap<String, String>,
    #[serde(default)]
    policy: RawPolicy,
    #[serde(default)]
    config: BTreeMap<String, toml::Table>,
    #[serde(default)]
    dials: toml::Table,
    #[serde(default)]
    preflight: RawPreflight,
    #[serde(default)]
    aliases: BTreeMap<String, String>,
    #[serde(default)]
    targets: toml::Table,
    #[serde(default)]
    approvals: toml::Table,
    // Read by later phases (per-device overrides); accepted so profiles can carry them.
    #[serde(default)]
    #[allow(dead_code)]
    overrides: toml::Table,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHead {
    name: String,
    #[serde(default)]
    extends: Option<String>,
    #[serde(default)]
    description: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawPlugins {
    #[serde(default)]
    enable: Vec<String>,
    #[serde(default)]
    required: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawPolicy {
    #[serde(default)]
    files: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawPreflight {
    #[serde(default)]
    forbid_env: Vec<String>,
}

/// A profile with its `extends` chain merged in.
#[derive(Debug, Clone, Default)]
pub struct Profile {
    pub name: String,
    pub description: String,
    /// Root first, this profile last.
    pub chain: Vec<String>,
    pub enable: Vec<String>,
    pub required: Vec<String>,
    pub switches: BTreeMap<String, Switch>,
    /// `(profile name, file)` for every policy file in the chain.
    pub policy_files: Vec<(String, PathBuf)>,
    /// Per-plugin settings, returned to that plugin by `config.get`.
    pub config: BTreeMap<String, toml::Table>,
    pub dials: toml::Table,
    /// Environment variables that must not be set when a session starts (production credentials).
    pub forbid_env: Vec<String>,
    pub aliases: BTreeMap<String, String>,
    /// Named targets (`[targets.<name>] tags = [...]`), read by the binary's approval modes.
    pub targets: toml::Table,
    /// Each `[approvals]` table of the chain, parent first: how an ask is answered. Read by the binary.
    pub approvals: Vec<toml::Table>,
    /// `[dials] sign_only_secrets`: keys a plugin may sign with (`secrets.sign`) but never reveal.
    pub sign_only: Vec<String>,
    /// Every file the profile was read from, for reload-on-save.
    pub files: Vec<PathBuf>,
}

impl Profile {
    /// The switch for a feature. A missing switch means off; the caller raises the alert.
    pub fn switch(&self, feature: &str) -> Option<Switch> {
        self.switches.get(feature).copied()
    }

    pub fn budget_usd_per_day(&self) -> Option<f64> {
        let v = self.dials.get("budget_usd_per_day")?;
        v.as_float().or_else(|| v.as_integer().map(|i| i as f64))
    }

    /// Create `<config>/profiles/<name>/profile.toml`, a profile that extends `base` and adds nothing.
    /// Refuses a name that already resolves on the search path, and a base that does not load.
    pub fn create(name: &str, base: &str, home: &Home) -> Result<PathBuf, String> {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(format!("profile name {name:?}: use letters, digits, '-' and '_'."));
        }
        if let Some(found) = home.profile_dirs().iter().map(|d| d.join(name)).find(|d| d.join("profile.toml").is_file())
        {
            return Err(format!(
                "profile {name:?} already exists at {}. Fix: pick another name, or edit that one.",
                found.display()
            ));
        }
        Self::load(base, home).map_err(|e| format!("cannot create {name:?} from {base:?}: {e}"))?;
        let dir = home.config.join("profiles").join(name);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let file = dir.join("profile.toml");
        let text = format!(
            "# Created by rita from `{base}` on {day}. It inherits everything from `{base}`; add or tighten here.\n\
             [profile]\nname = \"{name}\"\nextends = \"{base}\"\ndescription = \"{base}, plus local changes\"\n",
            day = crate::util::day(crate::util::now_ms()),
        );
        std::fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))?;
        Ok(file)
    }

    /// Load the active profile. When it is found nowhere on the search path and `profile_auto_create`
    /// allows it (default `minimal`), create it from that base first. Returns the file it created.
    pub fn load_active(name: &str, home: &Home) -> Result<(Profile, Option<PathBuf>), String> {
        match Self::load(name, home) {
            Ok(p) => Ok((p, None)),
            Err(e) if e.contains(&format!("profile {name:?} not found")) => {
                let Some(base) = home.profile_auto_create().filter(|b| b != name) else { return Err(e) };
                let file = Self::create(name, &base, home).map_err(|c| format!("{e} Auto-create failed: {c}"))?;
                Ok((Self::load(name, home)?, Some(file)))
            }
            Err(e) => Err(e),
        }
    }

    /// Find `<name>/profile.toml` and merge its `extends` chain.
    pub fn load(name: &str, home: &Home) -> Result<Profile, String> {
        let mut out = Profile::default();
        Self::load_into(name, home, &mut out, 0)?;
        out.name = name.to_string();
        Ok(out)
    }

    fn load_into(name: &str, home: &Home, out: &mut Profile, depth: usize) -> Result<(), String> {
        if depth > 8 {
            return Err(format!("profile {name:?}: the extends chain is too deep or loops. Fix: break the cycle."));
        }
        let dirs = home.profile_dirs();
        let dir = dirs.iter().map(|d| d.join(name)).find(|d| d.join("profile.toml").is_file()).ok_or_else(|| {
            format!(
                "profile {name:?} not found. Looked in: {}. Fix: create <dir>/{name}/profile.toml or set RITA_PROFILE.",
                dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(", ")
            )
        })?;
        let file = dir.join("profile.toml");
        let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let raw: Raw = toml::from_str(&text).map_err(|e| format!("{}: {}", file.display(), e.message()))?;
        if raw.profile.name != name {
            return Err(format!(
                "{}: [profile] name is {:?} but the directory is {name:?}. Fix: make them match.",
                file.display(),
                raw.profile.name
            ));
        }
        if let Some(parent) = &raw.profile.extends {
            Self::load_into(parent, home, out, depth + 1)?;
        }
        out.files.push(file.clone());
        out.merge(raw, &dir, &file.display().to_string())
    }

    /// Merge a child over what the chain has so far. Everything here only adds or tightens.
    fn merge(&mut self, raw: Raw, dir: &std::path::Path, at: &str) -> Result<(), String> {
        self.chain.push(raw.profile.name.clone());
        self.description = raw.profile.description;
        for p in raw.plugins.enable {
            if !self.enable.contains(&p) {
                self.enable.push(p);
            }
        }
        for p in raw.plugins.required {
            if !self.enable.contains(&p) {
                return Err(format!(
                    "{at}: [plugins] required: {p:?} is not enabled. Fix: add it to [plugins] enable."
                ));
            }
            if !self.required.contains(&p) {
                self.required.push(p);
            }
        }
        for (feature, value) in raw.switches {
            let sw = Switch::parse(&value).ok_or_else(|| {
                format!("{at}: [switches] {feature} = {value:?}. Fix: use \"off\", \"shadow\" or \"enforce\".")
            })?;
            if let Some(parent) = self.switches.get(&feature) {
                if sw < *parent {
                    return Err(format!(
                        "{at}: [switches] {feature} = {value:?} loosens the parent profile's {:?}. A child profile \
                         can only tighten. Fix: remove the line, or change the parent.",
                        parent.as_str()
                    ));
                }
            }
            self.switches.insert(feature, sw);
        }
        for f in raw.policy.files {
            let path = dir.join(&f);
            if !path.is_file() {
                return Err(format!("{at}: [policy] files: {f:?} does not exist. Fix: create it or remove the entry."));
            }
            self.files.push(path.clone());
            self.policy_files.push((raw.profile.name.clone(), path));
        }
        for (plugin, table) in raw.config {
            let merged = self.config.entry(plugin.clone()).or_default();
            for (key, value) in table {
                match (merged.get_mut(&key), value) {
                    (None, v) => {
                        merged.insert(key, v);
                    }
                    // Lists grow: a child adds entries (more protected branches), never removes them.
                    (Some(toml::Value::Array(have)), toml::Value::Array(more)) => {
                        for v in more {
                            if !have.contains(&v) {
                                have.push(v);
                            }
                        }
                    }
                    (Some(have), v) if *have == v => {}
                    (Some(_), _) => {
                        return Err(format!(
                            "{at}: [config.{plugin}] {key} is already set by a parent profile. A child profile can \
                             extend a list or add a key, not replace a value. Fix: remove the line, or change the parent."
                        ));
                    }
                }
            }
        }
        for (key, value) in raw.dials {
            if key == "sign_only_secrets" {
                // A list that only grows: a child cannot make a sign-only key revealable again.
                let names = value
                    .as_array()
                    .ok_or_else(|| format!("{at}: [dials] sign_only_secrets must be a list of names."))?;
                for name in names.iter().filter_map(|v| v.as_str()).map(String::from) {
                    if !self.sign_only.contains(&name) {
                        self.sign_only.push(name);
                    }
                }
                continue;
            }
            if let (true, Some(parent)) = (key.starts_with("budget_"), self.dials.get(&key)) {
                let num = |v: &toml::Value| v.as_float().or_else(|| v.as_integer().map(|i| i as f64));
                if num(&value) > num(parent) || num(&value).is_none() {
                    return Err(format!(
                        "{at}: [dials] {key} raises the parent profile's budget. Fix: use a value at or below {}.",
                        num(parent).unwrap_or(0.0)
                    ));
                }
            }
            self.dials.insert(key, value);
        }
        for v in raw.preflight.forbid_env {
            if !self.forbid_env.contains(&v) {
                self.forbid_env.push(v);
            }
        }
        self.aliases.extend(raw.aliases);
        self.targets.extend(raw.targets);
        self.approvals.extend(Some(raw.approvals).filter(|t| !t.is_empty()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home_with(profiles: &[(&str, &str)]) -> (Home, PathBuf) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("rita-profile-test-{}-{n}", std::process::id()));
        for (name, text) in profiles {
            let d = dir.join("profiles").join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("profile.toml"), text).unwrap();
        }
        (Home::at(&dir), dir)
    }

    const BASE: &str = r#"
[profile]
name = "base"
[plugins]
enable = ["gitguard"]
required = ["gitguard"]
[switches]
gitguard = "enforce"
[config.gitguard]
protected_branches = ["main"]
no_commit_on_protected = true
[dials]
budget_usd_per_day = 20
sign_only_secrets = ["release-key"]
"#;

    #[test]
    fn child_adds_and_tightens() {
        let child = r#"
[profile]
name = "team"
extends = "base"
[plugins]
enable = ["mask"]
[switches]
mask = "shadow"
[config.gitguard]
protected_branches = ["release"]
[dials]
budget_usd_per_day = 5
sign_only_secrets = ["review-key"]
"#;
        let (home, dir) = home_with(&[("base", BASE), ("team", child)]);
        let p = Profile::load("team", &home).unwrap();
        assert_eq!(p.chain, ["base", "team"]);
        assert_eq!(p.enable, ["gitguard", "mask"]);
        assert_eq!(p.required, ["gitguard"]);
        assert_eq!(p.switch("mask"), Some(Switch::Shadow));
        assert_eq!(p.switch("unknown"), None);
        assert_eq!(p.config["gitguard"]["protected_branches"].as_array().unwrap().len(), 2);
        assert_eq!(p.budget_usd_per_day(), Some(5.0));
        assert_eq!(p.sign_only, ["release-key", "review-key"], "a child adds sign-only keys and drops none");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Seeded red: each way a child could loosen its parent is refused.
    #[test]
    fn child_cannot_loosen() {
        for (extra, want) in [
            ("[switches]\ngitguard = \"shadow\"", "loosens"),
            ("[config.gitguard]\nno_commit_on_protected = false", "already set by a parent"),
            ("[dials]\nbudget_usd_per_day = 50", "raises the parent"),
            ("[plugins]\nrequired = [\"ghost\"]", "is not enabled"),
            ("[switches]\nmask = \"maybe\"", "\"off\", \"shadow\" or \"enforce\""),
            ("[surprise]\nx = 1", "unknown field"),
            ("[dials]\nsign_only_secrets = \"release-key\"", "must be a list"),
        ] {
            let child = format!("[profile]\nname = \"team\"\nextends = \"base\"\n{extra}\n");
            let (home, dir) = home_with(&[("base", BASE), ("team", &child)]);
            let err = Profile::load("team", &home).unwrap_err();
            assert!(err.contains(want), "{want}: {err}");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn create_extends_the_base_and_refuses_duplicates() {
        let (home, dir) = home_with(&[("base", BASE)]);
        let file = Profile::create("mine", "base", &home).unwrap();
        assert_eq!(file, dir.join("profiles/mine/profile.toml"));
        let p = Profile::load("mine", &home).unwrap();
        assert_eq!(p.chain, ["base", "mine"]);
        assert_eq!(p.enable, ["gitguard"], "inherits the base unchanged");
        assert!(Profile::create("mine", "base", &home).unwrap_err().contains("already exists"));
        assert!(Profile::create("other", "ghost", &home).unwrap_err().contains("not found"));
        assert!(Profile::create("../x", "base", &home).unwrap_err().contains("letters"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_active_profile_is_created_from_the_configured_base() {
        let (home, dir) = home_with(&[("base", BASE)]);
        std::fs::write(dir.join("config.toml"), "profile_auto_create = \"base\"\n").unwrap();
        let (p, made) = Profile::load_active("fresh", &home).unwrap();
        assert_eq!(made, Some(dir.join("profiles/fresh/profile.toml")));
        assert_eq!(p.chain, ["base", "fresh"]);
        let (_, again) = Profile::load_active("fresh", &home).unwrap();
        assert_eq!(again, None, "created once");
        std::fs::write(dir.join("config.toml"), "profile_auto_create = \"off\"\n").unwrap();
        assert!(Profile::load_active("other", &home).unwrap_err().contains("not found"));
        assert!(!dir.join("profiles/other").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn config_toml_profile_path_is_searched() {
        let (home, dir) = home_with(&[]);
        let extra = dir.join("module/profiles/team");
        std::fs::create_dir_all(&extra).unwrap();
        std::fs::write(extra.join("profile.toml"), "[profile]\nname = \"team\"\n").unwrap();
        std::fs::write(dir.join("config.toml"), format!("profile_path = [{:?}]\n", dir.join("module/profiles")))
            .unwrap();
        assert_eq!(Profile::load("team", &home).unwrap().chain, ["team"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_profile_and_loops_are_errors() {
        let (home, dir) = home_with(&[("a", "[profile]\nname = \"a\"\nextends = \"a\"\n")]);
        assert!(Profile::load("nope", &home).unwrap_err().contains("not found"));
        assert!(Profile::load("a", &home).unwrap_err().contains("loops"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
