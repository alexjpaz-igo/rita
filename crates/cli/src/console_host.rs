//! The console as part of the daemon: `[console]` in config.toml, read here, and the console the
//! daemon serves while it runs when `enabled = true`.
//!
//! ```toml
//! [console]
//! enabled = true                  # the daemon serves the console while it runs
//! bind = "loopback"               # "loopback" (default), "tailnet" (this node's tailnet address), or "IP:PORT"
//! port = 7482
//! allow_users = ["you@example.com"]
//! allow_tags = []
//! hosts = ["this-node.example.ts.net"]
//! session_hours = 12              # at most 24
//! ```
//!
//! The bind rule is the console's own (`rita_console::classify_bind`): an address it refuses means
//! the console does not start; the daemon keeps running and `rita status` says why.

use rita_console::tailnet::Tailscale;
use rita_core::Home;
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;

pub const DEFAULT_PORT: u16 = 7482;
const KEYS: &[&str] = &["enabled", "bind", "port", "allow_users", "allow_tags", "hosts", "session_hours"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bind {
    Loopback,
    Tailnet,
    Addr(SocketAddr),
    /// An address with no port: `port` applies.
    Ip(IpAddr),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub bind: Bind,
    pub port: u16,
    pub allow_users: Vec<String>,
    pub allow_tags: Vec<String>,
    pub hosts: Vec<String>,
    pub session_hours: i64,
    /// Keys in `[console]` this version does not know (a typo, or a newer rita's setting).
    pub unknown: Vec<String>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            enabled: false,
            bind: Bind::Loopback,
            port: DEFAULT_PORT,
            allow_users: Vec::new(),
            allow_tags: Vec::new(),
            hosts: Vec::new(),
            session_hours: 12,
            unknown: Vec::new(),
        }
    }
}

fn bad(key: &str, want: &str) -> String {
    format!("[console] {key} in config.toml must be {want}. Fix: correct it in config.toml.")
}

fn list(t: &toml::Table, key: &str) -> Result<Vec<String>, String> {
    match t.get(key) {
        None => Ok(Vec::new()),
        Some(toml::Value::Array(a)) => {
            a.iter().map(|v| v.as_str().map(str::to_string).ok_or_else(|| bad(key, "a list of strings"))).collect()
        }
        Some(_) => Err(bad(key, "a list of strings")),
    }
}

/// `bind` as written: "loopback", "tailnet", "IP:PORT" or a bare IP.
pub fn parse_bind(s: &str) -> Result<Bind, String> {
    match s.trim() {
        "loopback" => Ok(Bind::Loopback),
        "tailnet" => Ok(Bind::Tailnet),
        other => {
            other.parse().map(Bind::Addr).or_else(|_| other.parse().map(Bind::Ip)).map_err(|_| {
                bad("bind", "\"loopback\", \"tailnet\" or an IP address and port such as \"127.0.0.1:7482\"")
            })
        }
    }
}

/// The `[console]` table; a missing table is the defaults (off).
pub fn parse(table: Option<&toml::Value>) -> Result<Settings, String> {
    let mut s = Settings::default();
    let Some(v) = table else { return Ok(s) };
    let t = v.as_table().ok_or_else(|| bad("", "a table"))?;
    if let Some(e) = t.get("enabled") {
        s.enabled = e.as_bool().ok_or_else(|| bad("enabled", "true or false"))?;
    }
    if let Some(b) = t.get("bind") {
        s.bind = parse_bind(b.as_str().ok_or_else(|| bad("bind", "a string"))?)?;
    }
    if let Some(p) = t.get("port") {
        s.port = p.as_integer().and_then(|p| u16::try_from(p).ok()).ok_or_else(|| bad("port", "a port number"))?;
    }
    s.allow_users = list(t, "allow_users")?;
    s.allow_tags = list(t, "allow_tags")?;
    s.hosts = list(t, "hosts")?;
    if let Some(h) = t.get("session_hours") {
        let h = h.as_integer().ok_or_else(|| bad("session_hours", "a whole number of hours, 1 to 24"))?;
        if !(1..=24).contains(&h) {
            return Err(format!(
                "[console] session_hours = {h} in config.toml is refused: an operator session lasts 1 to 24 hours. \
                 Fix: set it to 24 or less."
            ));
        }
        s.session_hours = h;
    }
    s.unknown = t.keys().filter(|k| !KEYS.contains(&k.as_str())).cloned().collect();
    Ok(s)
}

/// `[console]` from this instance's config.toml. A file that does not parse is an error, not "off".
pub fn load(home: &Home) -> Result<Settings, String> {
    let file = home.config.join("config.toml");
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let table: toml::Table =
        text.parse().map_err(|e| format!("{} does not parse, so [console] cannot be read: {e}", file.display()))?;
    parse(table.get("console"))
}

/// The address to listen on. "tailnet" is this node's address as `tailscale ip` reports it: the
/// first IPv4 address, else the first IPv6 one. The bind rule still runs on the result.
pub fn resolve(s: &Settings, ts: &dyn Tailscale) -> Result<SocketAddr, String> {
    match &s.bind {
        Bind::Loopback => Ok(SocketAddr::from(([127, 0, 0, 1], s.port))),
        Bind::Addr(a) => Ok(*a),
        Bind::Ip(ip) => Ok(SocketAddr::new(*ip, s.port)),
        Bind::Tailnet => {
            let ips = ts.own_ips().ok_or(
                "[console] bind = \"tailnet\", but `tailscale ip` gave no address (no tailscale binary, not logged in, \
                 or no answer). Fix: start Tailscale and log in, or set bind = \"loopback\".",
            )?;
            let pick = ips.iter().find(|ip| ip.is_ipv4()).or_else(|| ips.first()).copied();
            pick.map(|ip| SocketAddr::new(ip, s.port)).ok_or_else(|| "`tailscale ip` listed no address".to_string())
        }
    }
}

/// The console's configuration for this instance: the shared operator token, the links directory
/// and the session lifetime.
pub fn config(s: &Settings, addr: SocketAddr, home: &Home) -> rita_console::Config {
    let mut cfg = rita_console::Config::new(addr);
    cfg.allow_users = s.allow_users.clone();
    cfg.allow_tags = s.allow_tags.clone();
    cfg.extra_hosts = s.hosts.clone();
    cfg.token_path = rita_core::operator::token_path();
    cfg.links_dir = Some(links_dir(home));
    cfg.session_ms = s.session_hours * 3_600_000;
    cfg
}

/// Where one-time sign-in links wait to be used.
pub fn links_dir(home: &Home) -> std::path::PathBuf {
    home.state.join("console-links")
}

struct Hosted {
    state: Value,
    _running: Option<rita_console::Running>,
}

static HOSTED: Mutex<Option<Hosted>> = Mutex::new(None);

fn state_of(state: &str, reason: &str) -> Value {
    json!({"state": state, "reason": reason})
}

fn try_start(home: &Home) -> (Value, Option<rita_console::Running>) {
    let settings = match load(home) {
        Ok(s) => s,
        Err(e) => return (state_of("failed", &e), None),
    };
    if !settings.enabled {
        return (state_of("off", "[console] enabled is not true in config.toml"), None);
    }
    let ts = rita_console::discover_tailscale();
    let addr = match resolve(&settings, ts.as_ref()) {
        Ok(a) => a,
        Err(e) => return (state_of("refused", &e), None),
    };
    let data = match crate::commands::console::store_data(home.clone()) {
        Ok(d) => d,
        Err(e) => return (state_of("failed", &e), None),
    };
    match rita_console::start(config(&settings, addr, home), data, ts) {
        Ok(running) => {
            let mut v = json!({"state": "running", "url": format!("http://{}", running.addr)});
            if !settings.unknown.is_empty() {
                v["warning"] = json!(format!(
                    "[console] in config.toml has keys this rita does not know, ignored: {}",
                    settings.unknown.join(", ")
                ));
            }
            (v, Some(running))
        }
        Err(rita_console::StartError::Bind(e)) => (
            state_of("refused", &format!("{e} In config.toml that is [console] bind = \"loopback\" or \"tailnet\".")),
            None,
        ),
        Err(rita_console::StartError::Other(e)) => (state_of("failed", &e), None),
    }
}

/// Start the console in the daemon's process when config.toml asks for it. Never fails the
/// daemon: a console that cannot start is recorded, logged and shown by `rita status`.
pub fn start_in_daemon(home: &Home) {
    let (state, running) = try_start(home);
    match (state["url"].as_str(), state["reason"].as_str()) {
        (Some(url), _) => eprintln!("rita console: listening on {url}"),
        (None, Some(why)) if state["state"] != "off" => eprintln!("rita console: not started: {why}"),
        _ => {}
    }
    if let Some(w) = state["warning"].as_str() {
        eprintln!("rita console: {w}");
    }
    *HOSTED.lock().unwrap_or_else(|p| p.into_inner()) = Some(Hosted { state, _running: running });
}

/// The daemon's console, for its `ping` answer.
pub fn state() -> Value {
    HOSTED.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map_or(Value::Null, |h| h.state.clone())
}

/// What `rita status` shows: the daemon's own answer when it is up, else what config.toml says.
pub fn status(home: &Home, ping: Option<&Value>) -> Value {
    if let Some(p) = ping {
        if p["console"].is_object() {
            return p["console"].clone();
        }
        return state_of("unknown", "the daemon running is older than this rita and does not report its console. Fix: `rita down` and `rita up`.");
    }
    match load(home) {
        Err(e) => state_of("failed", &e),
        Ok(s) if s.enabled => {
            state_of("down", "the daemon is not running. Fix: `rita up`, or `rita service install` to keep it running.")
        }
        Ok(_) => state_of("off", "[console] enabled is not true in config.toml"),
    }
}

/// One line for people: the URL, or why there is none.
pub fn describe(v: &Value) -> String {
    match (v["url"].as_str(), v["state"].as_str(), v["reason"].as_str()) {
        (Some(url), _, _) => url.to_string(),
        (None, Some(state), Some(why)) => format!("{state}: {why}"),
        _ => "unknown".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rita_console::tailnet::{Identity, NoTailscale};

    fn table(text: &str) -> toml::Table {
        text.parse().unwrap()
    }

    fn settings(text: &str) -> Result<Settings, String> {
        parse(table(text).get("console"))
    }

    #[test]
    fn a_missing_table_is_off_on_loopback() {
        let s = settings("profile = \"minimal\"\n").unwrap();
        assert_eq!(s, Settings::default());
        assert!(!s.enabled);
        assert_eq!(resolve(&s, &NoTailscale).unwrap(), "127.0.0.1:7482".parse().unwrap());
    }

    #[test]
    fn every_key_is_read() {
        let s = settings(
            "[console]\nenabled = true\nbind = \"tailnet\"\nport = 8000\nallow_users = [\"a@example.com\"]\n\
             allow_tags = [\"tag:ops\"]\nhosts = [\"this-node.example.ts.net\"]\nsession_hours = 24\n",
        )
        .unwrap();
        assert!(s.enabled && s.bind == Bind::Tailnet && s.port == 8000 && s.session_hours == 24);
        assert_eq!((s.allow_users.len(), s.allow_tags.len(), s.hosts.len(), s.unknown.len()), (1, 1, 1, 0));
        assert_eq!(
            settings("[console]\nbind = \"127.0.0.1:9\"\n").unwrap().bind,
            Bind::Addr("127.0.0.1:9".parse().unwrap())
        );
        let ip = settings("[console]\nbind = \"::1\"\nport = 9\n").unwrap();
        assert_eq!(resolve(&ip, &NoTailscale).unwrap(), "[::1]:9".parse().unwrap());
        assert_eq!(settings("[console]\nenable = true\n").unwrap().unknown, ["enable"]);
    }

    /// Red: a session longer than a day, and values of the wrong kind, are config errors.
    #[test]
    fn bad_values_are_errors_that_name_the_fix() {
        for text in [
            "[console]\nsession_hours = 25\n",
            "[console]\nsession_hours = 0\n",
            "[console]\nsession_hours = 1.5\n",
            "[console]\nenabled = \"yes\"\n",
            "[console]\nbind = \"everywhere\"\n",
            "[console]\nbind = \"localhost:7482\"\n",
            "[console]\nport = 70000\n",
            "[console]\nallow_users = \"a@example.com\"\n",
            "console = 1\n",
        ] {
            let e = settings(text).unwrap_err();
            assert!(e.contains("Fix:"), "{text}: {e}");
        }
        assert!(settings("[console]\nsession_hours = 24\n").is_ok());
    }

    struct Ips(Option<Vec<IpAddr>>);
    impl Tailscale for Ips {
        fn own_ips(&self) -> Option<Vec<IpAddr>> {
            self.0.clone()
        }
        fn whois(&self, _ip: IpAddr) -> Result<Identity, String> {
            Err("none".into())
        }
    }

    #[test]
    fn tailnet_is_this_nodes_ipv4_address_else_its_ipv6_one() {
        let s = Settings { bind: Bind::Tailnet, ..Settings::default() };
        let both = Ips(Some(vec!["fd7a:115c:a1e0::10".parse().unwrap(), "100.64.0.10".parse().unwrap()]));
        assert_eq!(resolve(&s, &both).unwrap(), "100.64.0.10:7482".parse().unwrap());
        let v6 = Ips(Some(vec!["fd7a:115c:a1e0::10".parse().unwrap()]));
        assert_eq!(resolve(&s, &v6).unwrap(), "[fd7a:115c:a1e0::10]:7482".parse().unwrap());
        assert!(resolve(&s, &Ips(None)).unwrap_err().contains("Fix:"));
    }

    #[test]
    fn the_console_config_carries_links_and_the_session_length() {
        let home = Home::at(std::path::Path::new("/nonexistent/rita"));
        let s = Settings { session_hours: 3, hosts: vec!["n.example".into()], ..Settings::default() };
        let cfg = config(&s, "127.0.0.1:0".parse().unwrap(), &home);
        assert_eq!(cfg.session_ms, 3 * 3_600_000);
        assert_eq!(cfg.links_dir.as_deref(), Some(std::path::Path::new("/nonexistent/rita/state/console-links")));
        assert_eq!(cfg.extra_hosts, ["n.example"]);
    }
}
