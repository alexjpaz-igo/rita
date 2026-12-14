//! Time, hashing and the on-disk layout.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn civil(ms: i64) -> (i64, i64, i64, i64, i64, i64) {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

/// `2026-01-31T12:00:00Z`
pub fn iso(ms: i64) -> String {
    let (y, m, d, h, mi, s) = civil(ms);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// The UTC day of a timestamp, `2026-01-31`.
pub fn day(ms: i64) -> String {
    iso(ms)[..10].to_string()
}

/// The first millisecond of the UTC day that holds `ms`.
pub fn day_start(ms: i64) -> i64 {
    ms - ms.rem_euclid(86_400_000)
}

/// `90s`, `10m`, `2h` or bare seconds, as milliseconds.
pub fn parse_duration_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let (num, unit) = match s.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => s.split_at(i),
        None => (s, "s"),
    };
    let n: i64 = num.parse().ok()?;
    let mult = match unit {
        "ms" => 1,
        "s" => 1000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    n.checked_mul(mult)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    rita_store::hex(&Sha256::digest(bytes))
}

/// HMAC-SHA256 (RFC 2104). The masking scheme's token function (`mask.tokens`).
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    match key.len() {
        n if n > 64 => k[..32].copy_from_slice(&Sha256::digest(key)),
        n => k[..n].copy_from_slice(key),
    }
    let inner = Sha256::new().chain_update(k.map(|b| b ^ 0x36)).chain_update(msg).finalize();
    Sha256::new().chain_update(k.map(|b| b ^ 0x5c)).chain_update(inner).finalize().into()
}

/// 32 random bytes from the operating system.
pub fn random_bytes() -> std::io::Result<[u8; 32]> {
    use std::io::Read;
    let mut b = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b)
}

/// Where rita keeps things. `RITA_HOME` puts everything under one directory; otherwise config is
/// in `~/.config/rita` and state in `~/.local/state/rita`.
#[derive(Debug, Clone)]
pub struct Home {
    pub config: PathBuf,
    pub state: PathBuf,
    /// The checkout or install root that ships `profiles/`, `plugins/` and `sdk/`, when found.
    pub root: Option<PathBuf>,
}

impl Home {
    pub fn from_env() -> Home {
        let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let (config, state) = match env("RITA_HOME") {
            Some(h) => (h.clone(), h.join("state")),
            None => {
                let home = env("HOME").unwrap_or_else(|| PathBuf::from("/"));
                (home.join(".config/rita"), home.join(".local/state/rita"))
            }
        };
        let root = env("RITA_ROOT").or_else(|| {
            // target/release/rita in a checkout, or <prefix>/bin/rita beside <prefix>/share/rita.
            let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
            exe.ancestors().skip(1).take(4).find_map(|d| {
                [d.to_path_buf(), d.join("share/rita")].into_iter().find(|r| r.join("proto/README.md").is_file())
            })
        });
        Home { config, state, root }
    }

    pub fn at(dir: &Path) -> Home {
        Home { config: dir.to_path_buf(), state: dir.join("state"), root: None }
    }

    pub fn db(&self) -> PathBuf {
        self.state.join("rita.db")
    }

    pub fn socket(&self) -> PathBuf {
        self.state.join("rita.sock")
    }

    pub fn receipt_key(&self) -> PathBuf {
        self.state.join("keys/receipt.key")
    }

    fn search(&self, env_key: &str, sub: &str) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = std::env::var(env_key)
            .map(|v| v.split(':').filter(|s| !s.is_empty()).map(PathBuf::from).collect())
            .unwrap_or_default();
        // `profile_path` / `plugin_path` in config.toml: the same list, without depending on the shell.
        let key = if sub == "profiles" { "profile_path" } else { "plugin_path" };
        for d in self.config_paths(key) {
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }
        dirs.push(self.config.join(sub));
        if let Some(root) = &self.root {
            dirs.push(root.join(sub));
            if sub == "profiles" {
                // Organisation modules mounted under orgs/<org>/profiles.
                if let Ok(orgs) = std::fs::read_dir(root.join("orgs")) {
                    let mut extra: Vec<PathBuf> = orgs.flatten().map(|e| e.path().join("profiles")).collect();
                    extra.sort();
                    dirs.extend(extra);
                }
            }
        }
        dirs
    }

    /// `config.toml`, parsed; `None` when it is missing or does not parse.
    pub fn config_table(&self) -> Option<toml::Table> {
        std::fs::read_to_string(self.config.join("config.toml")).ok()?.parse().ok()
    }

    /// A path list from `config.toml`: a list of strings or one `:`-separated string. `~/` is the home directory.
    fn config_paths(&self, key: &str) -> Vec<PathBuf> {
        let Some(table) = self.config_table() else { return Vec::new() };
        let raw: Vec<String> = match table.get(key) {
            Some(toml::Value::String(s)) => s.split(':').map(str::to_string).collect(),
            Some(toml::Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            _ => Vec::new(),
        };
        let home = std::env::var_os("HOME").map(PathBuf::from);
        raw.into_iter()
            .filter(|s| !s.is_empty())
            .map(|s| match (s.strip_prefix("~/"), &home) {
                (Some(rest), Some(h)) => h.join(rest),
                _ => PathBuf::from(s),
            })
            .collect()
    }

    /// The base a missing active profile is created from: `profile_auto_create` in `config.toml`,
    /// default `minimal`; `"off"` turns it off.
    pub fn profile_auto_create(&self) -> Option<String> {
        let base = match self.config_table().and_then(|t| t.get("profile_auto_create").cloned()) {
            Some(toml::Value::String(s)) => s,
            Some(toml::Value::Boolean(false)) => return None,
            _ => "minimal".to_string(),
        };
        Some(base).filter(|b| !b.is_empty() && b != "off" && b != "none")
    }

    /// Directories searched for `<name>/profile.toml`: `RITA_PROFILE_PATH`, `profile_path` in
    /// `config.toml`, the config directory, the root.
    pub fn profile_dirs(&self) -> Vec<PathBuf> {
        self.search("RITA_PROFILE_PATH", "profiles")
    }

    /// Directories searched for `<name>/plugin.toml`: `RITA_PLUGIN_PATH`, `plugin_path` in
    /// `config.toml`, the config directory, the root.
    pub fn plugin_dirs(&self) -> Vec<PathBuf> {
        self.search("RITA_PLUGIN_PATH", "plugins")
    }

    /// Where the Python SDK lives, for plugin processes' `PYTHONPATH`.
    pub fn sdk_python(&self) -> Option<PathBuf> {
        std::env::var_os("RITA_SDK_PATH")
            .map(PathBuf::from)
            .or_else(|| self.root.as_ref().map(|r| r.join("sdk/python")))
            .filter(|p| p.is_dir())
    }

    /// The active profile name: `RITA_PROFILE`, else `profile = "..."` in `config.toml`, else none.
    pub fn active_profile(&self) -> Option<String> {
        if let Ok(p) = std::env::var("RITA_PROFILE") {
            return Some(p).filter(|p| !p.is_empty() && p != "none");
        }
        let table = self.config_table()?;
        table.get("profile")?.as_str().map(str::to_string).filter(|p| p != "none")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_time() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_797_076_800_000), "2026-12-12T12:00:00Z");
        assert_eq!(day(1_797_076_800_000), "2026-12-12");
        assert_eq!(day_start(1_797_076_800_000), 1_797_076_800_000 - 12 * 3_600_000);
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration_ms("90s"), Some(90_000));
        assert_eq!(parse_duration_ms("2h"), Some(7_200_000));
        assert_eq!(parse_duration_ms("15"), Some(15_000));
        assert_eq!(parse_duration_ms("soon"), None);
    }
}
