//! `rita console`: serve the console over this instance's store.
//!
//! The console crate knows nothing about the core; `StoreData` below is its view of this instance:
//! the audit record, the grant store, the meter and plugin usage from `rita_store`, and the rules,
//! plugins and dials from the engine's `inspect` report (the daemon's when one is running).
//! Decisions made in the console take the same path as `rita grant`: one compare-and-set on the
//! grant's status, a signed receipt for approvals, and an audit row.

use crate::app;
use clap::{Arg, ArgAction, ArgMatches, Command};
use rita_console::data::{
    secret_like, ActivityQuery, ActivityRecord, App, AppAction, AppLink, AppPage, ConfigEntry, ConfigView, ConsoleData, Dial, EvalRun, EvalScenario, EvalSuite, Evals, Grant, GrantEvent, ImproveStep,
    PluginRow, PolicyChange, PolicyState, ResourceRow, RuleRow, SpendRow, Usage,
};
use rita_core::{operator, receipts::Signer, util, Engine, Home};
use rita_store::{AuditQuery, NewAudit, Store};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub fn command() -> Command {
    let many = |name: &'static str, value: &'static str, help: &'static str| {
        Arg::new(name).long(name).value_name(value).action(ArgAction::Append).help(help)
    };
    Command::new("console")
        .about("Serve the console: activity, grants, rules, usage, dials, evals, plugins")
        .long_about(
            "Serve the console. It listens on 127.0.0.1 or ::1, or on this node's tailnet address as `tailscale ip` \
             reports it; any other address stops it from starting. Reading is open to this machine and to allowed \
             tailnet users. Approving, denying, revoking and moving a dial need the operator token: sign in at /login, \
             or open a link from `rita console link`. Settings come from [console] in config.toml; a flag replaces \
             its key for this run. With [console] enabled = true the daemon serves the console itself.",
        )
        .args_conflicts_with_subcommands(true)
        .arg(Arg::new("bind").long("bind").value_name("IP:PORT").help("Address to listen on (default: [console] bind, else 127.0.0.1:7482)"))
        .arg(many("allow-user", "LOGIN", "Tailnet login that may use the console from another node"))
        .arg(many("allow-tag", "TAG", "Tailnet tag that may use the console from a tagged node"))
        .arg(many("host", "NAME[:PORT]", "Extra Host name to answer to, such as the name `tailscale serve` publishes"))
        .subcommand(Command::new("link").about(
            "Print a one-time sign-in link for the console (operator terminal only; good once, for 5 minutes)",
        ))
}

pub fn run(m: &ArgMatches) -> i32 {
    if let Some(("link", _)) = m.subcommand() {
        return link();
    }
    let home = app::home();
    let settings = match crate::console_host::load(&home) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("rita: {e}");
            return 2;
        }
    };
    let addr = match m.get_one::<String>("bind") {
        Some(bind) => match bind.parse() {
            Ok(a) => a,
            Err(_) => {
                eprintln!("rita: --bind {bind:?} is not an IP address and port. Fix: use 127.0.0.1:<port> or this node's tailnet address.");
                return 2;
            }
        },
        None => match crate::console_host::resolve(&settings, rita_console::discover_tailscale().as_ref()) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("rita: {e}");
                return 2;
            }
        },
    };
    let list = |name: &str| m.get_many::<String>(name).map(|v| v.cloned().collect::<Vec<String>>());
    let mut cfg = crate::console_host::config(&settings, addr, &home);
    // One operator token for the console and `rita grant`. A flag replaces its config key.
    cfg.allow_users = list("allow-user").unwrap_or(cfg.allow_users);
    cfg.allow_tags = list("allow-tag").unwrap_or(cfg.allow_tags);
    cfg.extra_hosts = list("host").unwrap_or(cfg.extra_hosts);
    // The bind rule runs first: a refused address must not even open the store.
    if let Err(e) = rita_console::check_bind(&addr) {
        eprintln!("rita: {e}");
        return 2;
    }
    let data = match store_data(home) {
        Ok(d) => d,
        Err(e) => return app::fail(e),
    };
    match rita_console::start(cfg, data, rita_console::discover_tailscale()) {
        Ok(running) => {
            // The readiness line: printed only once the socket is listening.
            println!("rita console: listening on http://{}", running.addr);
            let _ = std::io::stdout().flush();
            running.wait();
            0
        }
        Err(e) => {
            eprintln!("rita: {e}");
            e.exit_code()
        }
    }
}

/// This instance's data for a console: the store, and the engine's report through the daemon.
pub fn store_data(home: Home) -> Result<Arc<dyn ConsoleData>, String> {
    let store = app::open_store(&home)?;
    Ok(Arc::new(StoreData::new(home, store)))
}

/// `rita console link`: the operator's terminal only, and the operator token, as for `rita grant
/// approve`. The link's record is keyed by the token, so only a console holding it redeems it.
fn link() -> i32 {
    let env = |k: &str| std::env::var(k).ok();
    if let Err(e) = rita_core::grants::ensure_operator(std::io::IsTerminal::is_terminal(&std::io::stdin()), &env) {
        return app::fail(e.replace("issues grants", "makes sign-in links"));
    }
    let token = match operator::load_or_create().and_then(|t| operator::verify(Some(&t)).map(|()| t)) {
        Ok(t) => t,
        Err(e) => return app::fail(e),
    };
    let home = app::home();
    let code = match rita_console::link::mint(&crate::console_host::links_dir(&home), &token, util::now_ms()) {
        Ok(c) => c,
        Err(e) => return app::fail(format!("the sign-in link could not be stored: {e}")),
    };
    let running = crate::commands::status::daemon_console(&home);
    let base = match running["url"].as_str() {
        Some(url) => url.to_string(),
        None => {
            eprintln!("rita: the console is not running here ({}).", crate::console_host::describe(&running));
            let settings = crate::console_host::load(&home).unwrap_or_default();
            match crate::console_host::resolve(&settings, rita_console::discover_tailscale().as_ref()) {
                Ok(a) => {
                    eprintln!("rita: the link names the configured address; it works once a console runs there.");
                    format!("http://{a}")
                }
                Err(e) => return app::fail(e),
            }
        }
    };
    println!("{base}/login/{code}");
    eprintln!("Good once, for 5 minutes. Open it on the device you sign in from; never paste it into an agent's session.");
    0
}

struct StoreData {
    home: Home,
    store: Arc<dyn Store>,
    /// Used for `inspect` only when no daemon answers.
    engine: Mutex<Option<Engine>>,
    /// Runs app plugins' actions when no daemon answers (external plugins included).
    runner: Mutex<Option<Engine>>,
    /// The app plugins, read from `inspect` at most every `APPS_TTL` (every page shows them in the navigation).
    apps: Mutex<Option<(std::time::Instant, Vec<App>)>>,
}

const APPS_TTL: Duration = Duration::from_secs(10);

/// What the console asks an app plugin with: one session name for every console invoke.
const CONSOLE_SESSION: &str = "console";

fn s(v: &Value) -> String {
    v.as_str().map(str::to_string).unwrap_or_default()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect()
}

fn from_store(g: rita_store::Grant) -> Grant {
    Grant {
        id: g.id,
        name: g.name,
        session: g.session,
        status: g.status,
        rule: g.rule,
        reason: g.reason,
        requested_ms: g.requested_ms,
        requested_scope: g.requested_scope,
        requested_duration_ms: g.requested_duration_ms,
        decided_ms: g.decided_ms,
        expires_ms: g.expires_ms,
        decided_by: g.decided_by,
        receipt: g.receipt,
    }
}

fn to_store(g: &Grant) -> rita_store::Grant {
    rita_store::Grant {
        id: g.id.clone(),
        name: g.name.clone(),
        session: g.session.clone(),
        status: g.status.clone(),
        rule: g.rule.clone(),
        reason: g.reason.clone(),
        requested_ms: g.requested_ms,
        decided_ms: g.decided_ms,
        expires_ms: g.expires_ms,
        decided_by: g.decided_by.clone(),
        receipt: g.receipt.clone(),
        requested_scope: g.requested_scope.clone(),
        requested_duration_ms: g.requested_duration_ms,
    }
}

impl StoreData {
    fn new(home: Home, store: Arc<dyn Store>) -> StoreData {
        StoreData { home, store, engine: Mutex::new(None), runner: Mutex::new(None), apps: Mutex::new(None) }
    }

    /// The engine's report: the daemon's when it answers, else from an engine in this process
    /// (external plugins then show as not loaded, as `rita inspect` does).
    fn inspect(&self) -> Result<Value, String> {
        if let Some(reply) = app::ask_daemon(&self.home, &json!({"op": "inspect"}), Duration::from_secs(10)) {
            return if reply["ok"] == true { Ok(reply["inspect"].clone()) } else { Err(reply["error"].to_string()) };
        }
        let mut slot = self.engine.lock().unwrap_or_else(|p| p.into_inner());
        if slot.is_none() {
            *slot = Some(app::engine(self.home.clone(), false, "console")?);
        }
        let engine = slot.as_ref().expect("just set");
        engine.reload_if_changed();
        Ok(engine.inspect())
    }

    /// Have the files compared with the approved policy now: by the daemon, or by this process's
    /// engine when no daemon answers.
    fn reload(&self) {
        if app::ask_daemon(&self.home, &json!({"op": "reload"}), Duration::from_secs(10)).is_none() {
            if let Some(engine) = self.engine.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
                engine.reload();
            }
        }
    }

    /// Which profiles of `chain` set `[config.<plugin>] <key>` in their own file, parent first.
    fn config_sources(&self, chain: &[String]) -> BTreeMap<(String, String), Vec<String>> {
        let mut out: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
        let dirs = self.home.profile_dirs();
        for name in chain {
            let Some(file) = dirs.iter().map(|d| d.join(name).join("profile.toml")).find(|f| f.is_file()) else { continue };
            let Some(t) = std::fs::read_to_string(&file).ok().and_then(|s| s.parse::<toml::Table>().ok()) else { continue };
            for (plugin, table) in t.get("config").and_then(toml::Value::as_table).into_iter().flatten() {
                for key in table.as_table().into_iter().flat_map(|t| t.keys()) {
                    out.entry((plugin.clone(), key.clone())).or_default().push(name.clone());
                }
            }
        }
        out
    }

    /// The active profile's own `profile.toml`, found as the core finds it. A profile that ships
    /// with rita is not edited from the console.
    fn profile_file(&self, name: &str) -> Result<PathBuf, String> {
        let dirs = self.home.profile_dirs();
        let dir = dirs.iter().map(|d| d.join(name)).find(|d| d.join("profile.toml").is_file()).ok_or(format!(
            "the profile {name} was not found, so it cannot be edited here. Fix: check `rita profile show`."
        ))?;
        if self.home.root.as_ref().is_some_and(|root| dir.starts_with(root)) {
            return Err(format!(
                "the profile {name} ships with rita ({}), and the console does not edit shipped files. Fix: copy that \
                 directory to {} (it is found first) and make the change there.",
                dir.display(),
                self.home.config.join("profiles").join(name).display()
            ));
        }
        Ok(dir.join("profile.toml"))
    }
}

/// Plugin actions whose runs are graded or gated, for the Evals page.
const GRADED: &[&str] = &["review.run", "gate.evaluate", "scout.eval"];

fn dial_of(name: &str, value: &Value) -> Dial {
    let shown = value.as_str().map(str::to_string).unwrap_or_else(|| value.to_string());
    let free = value.is_string() || value.is_number() || value.is_boolean();
    let changes = if name.starts_with("budget_") {
        "From the profile's [dials]. Lowering it tightens and applies at once; the console never raises it."
    } else if free {
        "From the profile's [dials]. The core cannot rank this value, so any change counts as loosening and waits \
         for the operator's approval on the Policy page."
    } else {
        "From the profile's [dials]. A list or a table: changed in the profile, not here."
    };
    Dial {
        name: name.to_string(),
        keys: vec![(format!("dials.{name}"), shown.clone())],
        value: shown,
        changes: changes.into(),
        free,
        ..Dial::default()
    }
}

/// `value` as the TOML type the dial has now: a number stays a number.
fn typed(name: &str, current: &Value, value: &str) -> Result<toml::Value, String> {
    let bad = |kind: &str| format!("{name} is {kind} and {value:?} is not. Fix: send {kind}.");
    Ok(match current {
        Value::Number(n) if n.is_i64() || n.is_u64() => match value.parse::<i64>() {
            Ok(i) => toml::Value::Integer(i),
            Err(_) => toml::Value::Float(value.parse::<f64>().ok().filter(|f| f.is_finite()).ok_or_else(|| bad("a number"))?),
        },
        Value::Number(_) => toml::Value::Float(value.parse::<f64>().ok().filter(|f| f.is_finite()).ok_or_else(|| bad("a number"))?),
        Value::Bool(_) => toml::Value::Boolean(value.parse().map_err(|_| bad("true or false"))?),
        Value::String(_) => toml::Value::String(value.to_string()),
        _ => return Err(format!("{name} is a list or a table. Fix: edit it in the profile, in the operator's terminal.")),
    })
}

/// One TOML scalar as it is written in a file. Strings use JSON's escapes, which TOML shares.
fn scalar(v: &toml::Value) -> String {
    match v {
        toml::Value::Integer(i) => i.to_string(),
        toml::Value::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{f:.1}"),
        toml::Value::Float(f) => f.to_string(),
        toml::Value::Boolean(b) => b.to_string(),
        toml::Value::String(s) => Value::String(s.clone()).to_string(),
        other => format!("{other:?}"),
    }
}

/// Set `key` in the `[dials]` table of a profile's text, keeping every other line as it is.
fn set_dial(text: &str, key: &str, value: &toml::Value) -> Result<String, String> {
    set_in(text, &["dials"], key, value)
}

/// Set `key` in the table `path` (`["dials"]`, `["config", "<plugin>"]`) of a profile's text,
/// keeping every other line as it is. The result is parsed back and must differ from the original
/// in that one value only.
fn set_in(text: &str, path: &[&str], key: &str, value: &toml::Value) -> Result<String, String> {
    let table = path.join(".");
    let refuse =
        |why: &str| format!("the profile could not be edited safely ({why}). Fix: edit [{table}] in the profile by hand.");
    let bare = |k: &str| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !bare(key) || !path.iter().all(|p| bare(p)) {
        return Err(refuse("the name is not a bare key"));
    }
    let line = format!("{key} = {}\n", scalar(value));
    let mut out: Vec<String> = text.split_inclusive('\n').map(str::to_string).collect();
    if out.last().is_some_and(|l| !l.ends_with('\n')) {
        out.last_mut().expect("checked").push('\n');
    }
    let (mut section, mut header, mut found) = (String::new(), None, false);
    for (i, l) in out.iter_mut().enumerate() {
        let trimmed = l.trim();
        if trimmed.starts_with('[') {
            section = trimmed.trim_start_matches('[').split(']').next().unwrap_or_default().trim().to_string();
            if section == table && header.is_none() {
                header = Some(i);
            }
            continue;
        }
        let names_key = trimmed.strip_prefix(key).is_some_and(|rest| rest.trim_start().starts_with('='));
        if section == table && names_key && !found {
            *l = line.clone();
            found = true;
        }
    }
    match (found, header) {
        (true, _) => {}
        (false, Some(h)) => out.insert(h + 1, line),
        (false, None) => out.push(format!("\n[{table}]\n{line}")),
    }
    let after = out.concat();
    let parse = |s: &str| s.parse::<toml::Table>().map_err(|e| refuse(&e.to_string()));
    let mut want = parse(text)?;
    let mut at = &mut want;
    for p in path {
        let next = at.entry(p.to_string()).or_insert_with(|| toml::Value::Table(toml::Table::new()));
        at = next.as_table_mut().ok_or_else(|| refuse(&format!("{p} is not a table")))?;
    }
    at.insert(key.into(), value.clone());
    if parse(&after)? != want {
        return Err(refuse("the edit would change more than the one value"));
    }
    Ok(after)
}

/// A new config key's TOML type, read from the text: true or false, a whole number, a number,
/// else a string.
fn inferred(value: &str) -> toml::Value {
    match value {
        "true" => toml::Value::Boolean(true),
        "false" => toml::Value::Boolean(false),
        v => v
            .parse::<i64>()
            .map(toml::Value::Integer)
            .or_else(|_| v.parse::<f64>().map_err(|_| ()).and_then(|f| f.is_finite().then_some(f).ok_or(())).map(toml::Value::Float))
            .unwrap_or_else(|()| toml::Value::String(v.to_string())),
    }
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::String(_) => "string",
        Value::Number(_) => "number",
        Value::Bool(_) => "bool",
        Value::Array(_) => "list",
        _ => "table",
    }
}

/// One config value as the console shows it. A secret-like key's value is never carried.
fn config_entry(plugin: &str, key: &str, value: &Value, source: &[String], active: &str, read_only: bool) -> ConfigEntry {
    let shown = match value {
        _ if secret_like(key) => "set".to_string(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    let kind = kind(value);
    let scalar = !matches!(kind, "list" | "table");
    let own = source.len() == 1 && source[0] == active;
    let why = if secret_like(key) {
        "a secret-like key: never shown or changed here".to_string()
    } else if !scalar {
        "a list or a table: edit it in the profile file".to_string()
    } else if !own && !source.is_empty() {
        format!("set by the profile {}: the active profile cannot replace it", source.join(" + "))
    } else if source.is_empty() {
        "not found in any profile file of the chain".to_string()
    } else if read_only {
        "the active profile ships with rita".to_string()
    } else {
        String::new()
    };
    ConfigEntry {
        plugin: plugin.into(),
        key: key.into(),
        value: shown,
        kind: kind.into(),
        source: source.join(" + "),
        editable: why.is_empty(),
        why,
    }
}

/// Replace a file in one step, so the engine never reads half of it.
fn save(file: &Path, text: &str) -> Result<(), String> {
    let tmp = file.with_extension("toml.console-tmp");
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, file)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{} could not be written ({e}); nothing was changed. Fix: check the file's permissions.", file.display())
    })
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64()
}

fn suite(plugin: &str, file: &Path) -> Result<EvalSuite, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{} is not JSON: {e}", file.display()))?;
    let scenarios = v["scenarios"].as_object().cloned().unwrap_or_default();
    Ok(EvalSuite {
        name: format!("{plugin} scenario rig"),
        source: file.display().to_string(),
        model: s(&v["model"]),
        judge: v["judge"] == true,
        total: num(&v["total"]),
        usd: num(&v["usd"]),
        note: [s(&v["what"]), s(&v["not_measured"])].into_iter().filter(|n| !n.is_empty()).collect::<Vec<_>>().join(" "),
        scenarios: scenarios
            .iter()
            .map(|(id, c)| EvalScenario {
                id: id.clone(),
                passed: c["passed"] == true,
                score: num(&c["score"]).unwrap_or(0.0),
                route: s(&c["route"]),
                layer: s(&c["layer"]),
                outcome: s(&c["outcome"]),
                usd: num(&c["usd"]),
                failed_checks: strings(&c["failed_checks"]),
            })
            .collect(),
    })
}

fn step(d: &Value) -> ImproveStep {
    let deltas = d["deltas"].as_object().cloned().unwrap_or_default();
    ImproveStep {
        at: s(&d["at"]),
        candidate: s(&d["candidate"]),
        kind: s(&d["kind"]),
        verdict: s(&d["verdict"]),
        reason: s(&d["reason"]),
        before: num(&d["before"]),
        after: num(&d["after"]),
        deltas: deltas.iter().map(|(k, v)| (k.clone(), num(v).unwrap_or(0.0))).collect(),
        gate_failed: strings(&d["gate_scenarios_failed"]),
    }
}

/// The app plugins in an `inspect` report: kind `app`, with their console pages, links and actions.
fn apps_of(report: &Value) -> Vec<App> {
    report["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| strings(&p["kinds"]).iter().any(|k| k == "app"))
        .map(|p| App {
            plugin: s(&p["name"]),
            pages: p["console"]["nav"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|n| AppPage { path: s(&n["path"]), label: s(&n["label"]), order: n["order"].as_u64().unwrap_or(100) as u32 })
                .collect(),
            links: p["console"]["links"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|l| AppLink { url: s(&l["url"]), label: s(&l["label"]) })
                .collect(),
            actions: p["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| AppAction { name: s(&a["name"]), operator: a["operator"] == true, confirm: a["confirm"].as_str().map(str::to_string) })
                .collect(),
        })
        .collect()
}

impl ConsoleData for StoreData {
    fn apps(&self) -> Result<Vec<App>, String> {
        let mut cache = self.apps.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, apps)) = cache.as_ref().filter(|(at, _)| at.elapsed() < APPS_TTL) {
            return Ok(apps.clone());
        }
        let apps = apps_of(&self.inspect()?);
        *cache = Some((std::time::Instant::now(), apps.clone()));
        Ok(apps)
    }

    /// Through the engine's invoke, the daemon's when it answers: audited (event `invoke`, tool
    /// `<plugin>.<action>`), with grants and deadlines applied. An operator post carries the operator
    /// token to the daemon, which checks it before it runs the action as the operator's; the token
    /// goes no further than that check, and never into the plugin's args.
    fn invoke_app(&self, plugin: &str, action: &str, args: Value, operator: Option<&str>) -> Result<Value, String> {
        let mut request = json!({"op": "invoke", "plugin": plugin, "action": action, "args": args, "session": CONSOLE_SESSION});
        let token = match operator {
            Some(login) => {
                let token = operator::load_or_create()?;
                request["operator"] = json!({"login": login});
                request["token"] = json!(token);
                Some(token)
            }
            None => None,
        };
        if let Some(reply) = app::ask_daemon(&self.home, &request, Duration::from_secs(3600)) {
            return if reply["ok"] == true {
                Ok(reply["invoke"].clone())
            } else {
                Err(reply["error"].as_str().unwrap_or("the daemon refused the invoke").to_string())
            };
        }
        let mut slot = self.runner.lock().unwrap_or_else(|p| p.into_inner());
        if slot.is_none() {
            *slot = Some(app::engine(self.home.clone(), true, "console")?);
        }
        let engine = slot.as_ref().expect("just set");
        engine.reload_if_changed();
        let out = match (operator, token) {
            (Some(login), Some(token)) => {
                operator::verify(Some(&token))?;
                engine.invoke_operator(plugin, action, request["args"].take(), CONSOLE_SESSION, login)
            }
            _ => engine.invoke(plugin, action, request["args"].take(), CONSOLE_SESSION),
        };
        engine.flush();
        Ok(out)
    }

    fn activity(&self, q: &ActivityQuery) -> Result<Vec<ActivityRecord>, String> {
        let query = AuditQuery {
            after_seq: q.after_seq,
            session: q.session.clone(),
            decision: q.decision.clone(),
            limit: q.limit,
            newest: q.newest,
        };
        let rows = self.store.audit_query(&query).map_err(|e| e.to_string())?;
        let mut places: BTreeMap<String, (String, String)> = BTreeMap::new();
        for r in &rows {
            if !r.body.session.is_empty() && !places.contains_key(&r.body.session) {
                places.insert(r.body.session.clone(), crate::sessions::place(&*self.store, &r.body.session));
            }
        }
        Ok(rows
            .into_iter()
            .map(|r| ActivityRecord {
                device: places.get(&r.body.session).map(|p| p.0.clone()).unwrap_or_default(),
                repo: places.get(&r.body.session).map(|p| p.1.clone()).unwrap_or_default(),
                seq: r.seq,
                ts_ms: r.body.ts_ms,
                session: r.body.session,
                event: r.body.event,
                tool: r.body.tool,
                decision: r.body.decision,
                rule: r.body.rule,
                layer: r.body.layer,
                plugin: r.body.plugin,
                grant: r.body.grant,
                reason: r.body.reason,
            })
            .collect())
    }

    fn grants(&self, status: Option<&str>) -> Result<Vec<Grant>, String> {
        Ok(self.store.grant_list(status).map_err(|e| e.to_string())?.into_iter().map(from_store).collect())
    }

    fn grant(&self, id: &str) -> Result<Option<Grant>, String> {
        Ok(self.store.grant_get(id).map_err(|e| e.to_string())?.map(from_store))
    }

    fn grant_decide(&self, grant: &Grant, from_status: &str, event: GrantEvent) -> Result<Grant, String> {
        let now = util::now_ms();
        let before = self.store.grant_get(&grant.id).map_err(|e| e.to_string())?.ok_or("the grant is gone")?;
        let mut g = to_store(grant);
        if event == GrantEvent::Approved {
            let signer = Signer::load_or_create(&self.home.receipt_key()).map_err(|e| e.to_string())?;
            let body = json!({"id": g.id, "name": g.name, "session": g.session, "expires_ms": g.expires_ms, "by": g.decided_by});
            let receipt = signer.sign("grant_approved", g.id.as_bytes(), body, now);
            g.receipt = serde_json::to_string(&receipt).map_err(|e| e.to_string())?;
        }
        if !self.store.grant_decide(&g, from_status).map_err(|e| e.to_string())? {
            return Err(format!("grant {} is no longer {from_status}: it was decided elsewhere first", g.id));
        }
        let decision = match event {
            GrantEvent::Approved => "grant_approved",
            GrantEvent::Denied => "grant_denied",
            GrantEvent::Revoked => "grant_revoked",
        };
        let row = NewAudit {
            ts_ms: now,
            session: g.session.clone().unwrap_or_default(),
            event: "grant".into(),
            decision: decision.into(),
            rule: g.rule.clone(),
            grant: g.name.clone(),
            reason: format!("grant {} by {} in the console", g.id, g.decided_by),
            detail: json!({"expires_ms": g.expires_ms, "via": "console"}).to_string(),
            ..Default::default()
        };
        if let Err(e) = self.store.audit_append(&row) {
            // No record, no decision: put the grant back as it was.
            let undone = self.store.grant_decide(&before, &g.status).unwrap_or(false);
            let state = if undone { "the decision was undone" } else { "the decision could NOT be undone; run `rita grant revoke`" };
            return Err(format!("the audit record cannot be written ({e}); {state}"));
        }
        Ok(from_store(g))
    }

    fn policy(&self) -> Result<PolicyState, String> {
        let report = self.inspect()?;
        let change = report["pending"].as_object().map(|c| PolicyChange {
            id: s(&c["id"]),
            status: s(&c["status"]),
            opened_ms: c["opened_ms"].as_i64().unwrap_or(0),
            diff: c["diff"].as_array().into_iter().flatten().map(s).collect(),
        });
        Ok(PolicyState { held: report["held"].as_str().map(str::to_string), change })
    }

    /// The console has checked the operator token; the change is recorded and applied as
    /// `rita policy approve` does it.
    fn policy_decide(&self, id: &str, approve: bool, by: &str) -> Result<(), String> {
        super::policy::decide(&*self.store, Some(id), approve, &format!("{by} in the console"))?;
        let _ = app::ask_daemon(&self.home, &json!({"op": "reload"}), Duration::from_secs(10));
        if let Some(engine) = self.engine.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            engine.reload();
        }
        Ok(())
    }

    fn rules(&self) -> Result<Vec<RuleRow>, String> {
        let report = self.inspect()?;
        Ok(report["rules"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                let (layer, source, grant) = (s(&r["layer"]), s(&r["source"]), s(&r["grant"]));
                RuleRow {
                    id: s(&r["id"]),
                    hash: s(&r["hash"]),
                    // A rule that names a grant asks; every other rule denies.
                    decision: if grant.is_empty() { "deny".into() } else { "ask".into() },
                    plugin: if layer == "plugin" { source.clone() } else { String::new() },
                    layer,
                    source,
                    grant,
                    // One device: there is no fleet to compare hashes across yet.
                    ..RuleRow::default()
                }
            })
            .collect())
    }

    fn usage(&self) -> Result<Usage, String> {
        let mut spend: BTreeMap<(String, String, String, String), SpendRow> = BTreeMap::new();
        for m in self.store.meter_rows(0, 20_000).map_err(|e| e.to_string())? {
            let day = util::day(m.ts_ms);
            let row = spend.entry((day.clone(), m.plugin.clone(), m.model.clone(), m.purpose.clone())).or_insert_with(|| SpendRow {
                day,
                plugin: m.plugin.clone(),
                model: m.model.clone(),
                purpose: m.purpose.clone(),
                list_price: true,
                ..SpendRow::default()
            });
            row.input_tokens += m.input_tokens;
            row.output_tokens += m.output_tokens;
            match m.usd {
                Some(usd) => row.usd += usd,
                None => row.unpriced_calls += 1,
            }
            row.list_price &= m.list_price;
        }
        let resources = self
            .store
            .usage_list()
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|u| ResourceRow {
                day: u.day,
                plugin: u.plugin,
                calls: u.calls,
                wall_us_total: u.wall_us_total,
                wall_us_max: u.wall_us_max,
                timeouts: u.timeouts,
                errors: u.errors,
                // The core measures wall time per plugin call; CPU and memory are not measured yet.
                cpu_ms: None,
                peak_rss_kb: None,
            })
            .collect();
        Ok(Usage { spend: spend.into_values().collect(), resources })
    }

    fn dials(&self) -> Result<Vec<Dial>, String> {
        let report = self.inspect()?;
        let dials = report["profile"]["dials"].as_object().cloned().unwrap_or_default();
        Ok(dials.iter().map(|(name, value)| dial_of(name, value)).collect())
    }

    /// A dial move is a profile edit: audited here, saved to the active profile's own file, then
    /// judged by the engine's policy check like any saved edit. Tightening applies at once;
    /// loosening is held as the pending change until the operator approves it.
    fn dial_set(&self, name: &str, value: &str, by: &str) -> Result<Dial, String> {
        let report = self.inspect()?;
        let profile = report["profile"]["name"].as_str().ok_or(
            "no profile is active, so there is no [dials] table to change. Fix: activate a profile with `rita profile use`.",
        )?;
        let current = report["profile"]["dials"].get(name).cloned().ok_or(format!(
            "the active profile {profile} has no dial {name}. Fix: add it to [dials] in the profile, in the operator's terminal."
        ))?;
        let new = typed(name, &current, value)?;
        let file = self.profile_file(profile)?;
        let before = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let after = set_dial(&before, name, &new)?;
        let row = NewAudit {
            ts_ms: util::now_ms(),
            event: "policy".into(),
            decision: "dial_requested".into(),
            rule: format!("dial {name}"),
            reason: format!("dial {name}: {current} -> {} by {by} in the console; the policy check applies it or holds it", scalar(&new)),
            detail: json!({"dial": name, "from": current, "to": value, "profile": profile, "via": "console"}).to_string(),
            ..Default::default()
        };
        self.store.audit_append(&row).map_err(|e| format!("the audit record cannot be written ({e}); nothing was changed"))?;
        save(&file, &after)?;
        self.reload();
        let report = self.inspect()?;
        let waits = report["pending"]["diff"]
            .as_array()
            .is_some_and(|d| d.iter().any(|l| l.as_str().is_some_and(|l| l.contains(&format!("dial {name}:")))));
        if let (Some(why), false) = (report["held"].as_str(), waits) {
            // Not a loosening that waits: the profile no longer loads. Put the file back.
            save(&file, &before)?;
            self.reload();
            return Err(format!("with {name} = {} the profile does not load ({why}), so the edit was undone. Fix: choose another value.", scalar(&new)));
        }
        let now = report["profile"]["dials"].get(name).cloned().unwrap_or(current);
        Ok(dial_of(name, &now))
    }

    fn config(&self) -> Result<ConfigView, String> {
        let report = self.inspect()?;
        let Some(profile) = report["profile"]["name"].as_str() else {
            return Ok(ConfigView {
                missing: Some("no profile is active, so no plugin config is in force. Fix: `rita profile use <name>`.".into()),
                ..ConfigView::default()
            });
        };
        let chain = strings(&report["profile"]["chain"]);
        let read_only = self.profile_file(profile).err();
        let sources = self.config_sources(&chain);
        let config = report["profile"]["config"].as_object();
        let mut entries = Vec::new();
        for (plugin, table) in config.into_iter().flatten() {
            for (key, value) in table.as_object().into_iter().flatten() {
                let source = sources.get(&(plugin.clone(), key.clone())).cloned().unwrap_or_default();
                entries.push(config_entry(plugin, key, value, &source, profile, read_only.is_some()));
            }
        }
        let mut plugins: Vec<String> = report["plugins"].as_array().into_iter().flatten().map(|p| s(&p["name"])).collect();
        plugins.extend(config.into_iter().flat_map(|c| c.keys().cloned()));
        plugins.sort();
        plugins.dedup();
        Ok(ConfigView {
            profile: profile.into(),
            chain,
            read_only,
            plugins,
            entries,
            missing: config.is_none().then(|| "the engine's report has no plugin config (a daemon older than this binary?). Fix: restart the daemon.".into()),
        })
    }

    /// A config edit is a profile edit, exactly as a dial move is: audited here
    /// (`config_requested`), one line saved to the active profile's own file, then judged by the
    /// engine. A new key applies at once; a replaced value is held as the pending change.
    fn config_set(&self, plugin: &str, key: &str, value: &str, by: &str) -> Result<(ConfigEntry, bool), String> {
        if secret_like(key) {
            return Err(format!("{plugin}.{key} looks like a secret and is not changed from the console."));
        }
        let report = self.inspect()?;
        let profile = report["profile"]["name"].as_str().ok_or(
            "no profile is active, so there is no config to change. Fix: activate a profile with `rita profile use`.",
        )?;
        let file = self.profile_file(profile)?;
        let chain = strings(&report["profile"]["chain"]);
        let id = (plugin.to_string(), key.to_string());
        let current = report["profile"]["config"][plugin].get(key).cloned();
        let source = self.config_sources(&chain).get(&id).cloned().unwrap_or_default();
        let new = match &current {
            Some(cur) => {
                let entry = config_entry(plugin, key, cur, &source, profile, false);
                if !entry.editable {
                    return Err(format!("{plugin}.{key} is not changed from the console: {}. Fix: edit the profile file.", entry.why));
                }
                typed(&format!("{plugin}.{key}"), cur, value)?
            }
            None => inferred(value),
        };
        let before = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let after = set_in(&before, &["config", plugin], key, &new)?;
        let from = current.clone().unwrap_or(Value::Null);
        let row = NewAudit {
            ts_ms: util::now_ms(),
            event: "policy".into(),
            decision: "config_requested".into(),
            rule: format!("config {plugin}.{key}"),
            reason: format!(
                "config {plugin}.{key}: {} -> {} by {by} in the console; the policy check applies it or holds it",
                if current.is_some() { from.to_string() } else { "(not set)".into() },
                scalar(&new)
            ),
            detail: json!({"plugin": plugin, "key": key, "from": from, "to": value, "profile": profile, "via": "console"}).to_string(),
            ..Default::default()
        };
        self.store.audit_append(&row).map_err(|e| format!("the audit record cannot be written ({e}); nothing was changed"))?;
        save(&file, &after)?;
        self.reload();
        let report = self.inspect()?;
        let fact = format!("config {plugin}.{key}");
        let waits = report["pending"]["diff"].as_array().is_some_and(|d| {
            d.iter().any(|l| l.as_str().is_some_and(|l| l.contains(&format!("{fact}:")) || l.contains(&format!("{fact} "))))
        });
        if let (Some(why), false) = (report["held"].as_str(), waits) {
            // Not a loosening that waits: the profile no longer loads. Put the file back.
            save(&file, &before)?;
            self.reload();
            return Err(format!(
                "with {plugin}.{key} = {} the profile does not load ({why}), so the edit was undone. Fix: choose another value.",
                scalar(&new)
            ));
        }
        let now = report["profile"]["config"][plugin].get(key).cloned();
        let source = self.config_sources(&chain).get(&id).cloned().unwrap_or_default();
        let entry = match &now {
            Some(v) => config_entry(plugin, key, v, &source, profile, false),
            // A new key that waits: nothing is in force yet.
            None => ConfigEntry { plugin: plugin.into(), key: key.into(), kind: "unset".into(), ..ConfigEntry::default() },
        };
        Ok((entry, !waits))
    }

    fn evals(&self) -> Result<Evals, String> {
        let mut e = Evals::default();
        let mut seen = std::collections::BTreeSet::new();
        for dir in self.home.plugin_dirs() {
            let mut found: Vec<PathBuf> = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|d| d.path()).collect();
            found.sort();
            for plugin in found {
                let file = plugin.join("evalrig/baseline.json");
                let name = plugin.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if file.is_file() && seen.insert(name.clone()) {
                    e.suites.push(suite(&name, &file)?);
                }
            }
        }
        let learn_dir = self.home.state.join("plugins");
        let mut found: Vec<PathBuf> = std::fs::read_dir(&learn_dir).into_iter().flatten().flatten().map(|d| d.path()).collect();
        found.sort();
        for file in found.iter().map(|d| d.join("decisions.jsonl")).filter(|f| f.is_file()) {
            let text = std::fs::read_to_string(&file).map_err(|err| format!("{}: {err}", file.display()))?;
            let rows = text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok());
            e.history.extend(rows.filter(|d| d["schema"] == "learn.decision/v1").map(|d| step(&d)));
        }
        let q = AuditQuery { limit: 20_000, newest: true, ..AuditQuery::default() };
        let rows = self.store.audit_query(&q).map_err(|err| err.to_string())?;
        let graded = rows.into_iter().filter(|r| r.body.event == "invoke" && GRADED.contains(&r.body.tool.as_str()));
        e.runs = graded
            .map(|r| EvalRun {
                seq: r.seq,
                ts_ms: r.body.ts_ms,
                session: r.body.session,
                tool: r.body.tool,
                decision: r.body.decision,
                reason: r.body.reason,
            })
            .collect();
        e.runs.drain(..e.runs.len().saturating_sub(200));
        if e.suites.is_empty() {
            e.missing.push("No installed plugin ships scenario scores (`<plugin>/evalrig/baseline.json`).".into());
        } else {
            e.missing.push(
                "Scenario scores are each rig's committed baseline, not a live run: a `scout.eval` run returns its scores \
                 to the caller and stores none. Run the rig with `rita test scout`."
                    .into(),
            );
        }
        if e.history.is_empty() {
            e.missing.push(
                "No improve history: the learn plugin has scored no candidate here. It scores only when it is enabled \
                 and [config.learn] scorer_command names a scenario runner."
                    .into(),
            );
        }
        e.missing.push(
            "Graded runs show that a review, gate or rig run happened and how the core decided it, not its verdict or \
             score: those are returned to the caller (a review's signed receipt) and not stored."
                .into(),
        );
        Ok(e)
    }

    fn plugins(&self) -> Result<Vec<PluginRow>, String> {
        let report = self.inspect()?;
        let mut rows: Vec<PluginRow> = report["plugins"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| {
                let (state, m, caps) = (s(&p["state"]), &p["measured"], &p["capabilities"]);
                let (timeouts, errors) = (m["timeouts"].as_u64().unwrap_or(0), m["errors"].as_u64().unwrap_or(0));
                let mut capabilities = vec![format!("events: {}", strings(&p["events"]).join(", "))];
                for key in ["secrets", "network", "writes"] {
                    let items = strings(&caps[key]);
                    if !items.is_empty() {
                        capabilities.push(format!("{key}: {}", items.join(", ")));
                    }
                }
                for key in ["store", "meter"] {
                    if caps[key] == true {
                        capabilities.push(key.to_string());
                    }
                }
                let (health, health_detail) = if state != "loaded" {
                    ("failing".to_string(), state)
                } else if timeouts + errors > 0 || m["over_deadline"] == true {
                    ("degraded".to_string(), format!("{timeouts} timeouts, {errors} errors"))
                } else {
                    ("ok".to_string(), format!("{} calls", m["calls"].as_u64().unwrap_or(0)))
                };
                PluginRow {
                    name: s(&p["name"]),
                    version: s(&p["version"]),
                    enabled: p["switch"] != "off",
                    kinds: strings(&p["kinds"]).into_iter().chain([format!("{} ({})", s(&p["tier"]), s(&p["switch"]))]).collect(),
                    capabilities,
                    health,
                    health_detail,
                    declared_context_tokens: p["declared"]["context_tokens"].as_u64().unwrap_or(0),
                    // The core records the declared size only.
                    measured_context_tokens: None,
                }
            })
            .collect();
        rows.extend(strings(&report["off"]).into_iter().map(|name| PluginRow {
            name,
            health: "unknown".into(),
            health_detail: "switched off".into(),
            ..PluginRow::default()
        }));
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILE: &str = "# my profile\n[profile]\nname = \"me\"\n\n[dials]\nbudget_usd_per_day = 20 # a cap\nsession_idle_minutes = 30\n\n[switches]\ngitguard = \"enforce\"\n";

    #[test]
    fn a_dial_is_set_in_place_and_nothing_else_moves() {
        let out = set_dial(PROFILE, "budget_usd_per_day", &toml::Value::Integer(10)).unwrap();
        assert!(out.contains("budget_usd_per_day = 10\n") && out.contains("# my profile") && out.contains("gitguard"));
        assert_eq!(out.lines().count(), PROFILE.lines().count());
        // A key in another table with the same name is not touched; a missing key is added to [dials].
        let text = "[config.x]\nsession_idle_minutes = 1\n[dials]\nother = 1\n";
        let out = set_dial(text, "session_idle_minutes", &toml::Value::Integer(5)).unwrap();
        let t: toml::Table = out.parse().unwrap();
        assert_eq!((t["config"]["x"]["session_idle_minutes"].as_integer(), t["dials"]["session_idle_minutes"].as_integer()), (Some(1), Some(5)));
        // No [dials] table yet: one is added at the end.
        let out = set_dial("[profile]\nname = \"me\"", "theme", &toml::Value::String("a \"b\"".into())).unwrap();
        assert_eq!(out.parse::<toml::Table>().unwrap()["dials"]["theme"].as_str(), Some("a \"b\""));
    }

    /// Red: an edit that cannot be shown to change only the one value is refused, not written.
    #[test]
    fn an_unsafe_edit_is_refused() {
        assert!(set_dial(PROFILE, "bad key", &toml::Value::Integer(1)).is_err());
        assert!(set_dial(PROFILE, "x\n[switches]\ngitguard", &toml::Value::Integer(1)).is_err());
        // A multi-line string that hides a fake [dials] header: the parse-back check catches it.
        let tricky = "[profile]\nname = \"me\"\ndescription = \"\"\"\n[dials]\nbudget_usd_per_day = 20\n\"\"\"\n[dials]\nbudget_usd_per_day = 20\n";
        assert!(set_dial(tricky, "budget_usd_per_day", &toml::Value::Integer(5)).is_err());
    }

    #[test]
    fn a_value_keeps_the_dial_kind() {
        assert_eq!(typed("b", &json!(20), "7.5").unwrap(), toml::Value::Float(7.5));
        assert_eq!(typed("b", &json!(20), "7").unwrap(), toml::Value::Integer(7));
        assert!(typed("b", &json!(20), "lots").unwrap_err().contains("Fix: send a number"));
        assert!(typed("b", &json!(true), "yes").is_err());
        assert!(typed("l", &json!(["k"]), "x").is_err());
        assert_eq!(scalar(&toml::Value::Float(10.0)), "10.0");
        assert!(dial_of("sign_only_secrets", &json!(["k"])).free.eq(&false));
        assert!(dial_of("session_idle_minutes", &json!(30)).free);
    }

    /// A temp instance: `me` extends `base`, and is active. `shipped` puts both under the root, as
    /// profiles that ship with rita.
    /// `None` (the test is skipped) when the environment names profiles of its own: the engine
    /// would load the operator's real profile, and an edit could land in it.
    fn instance(shipped: bool) -> Option<(StoreData, PathBuf)> {
        if ["RITA_PROFILE", "RITA_PROFILE_PATH", "RITA_HOME"].iter().any(|k| std::env::var_os(k).is_some()) {
            eprintln!("console config test: SKIPPED (RITA_PROFILE, RITA_PROFILE_PATH or RITA_HOME is set)");
            return None;
        }
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("rita-console-config-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let profiles = if shipped { dir.join("root/profiles") } else { dir.join("profiles") };
        std::fs::create_dir_all(profiles.join("base/policy")).unwrap();
        std::fs::create_dir_all(profiles.join("me")).unwrap();
        std::fs::write(profiles.join("base/policy/base.json"), r#"{"rules": []}"#).unwrap();
        std::fs::write(
            profiles.join("base/profile.toml"),
            "[profile]\nname = \"base\"\n[policy]\nfiles = [\"policy/base.json\"]\n[config.demo]\nstrict = true\n",
        )
        .unwrap();
        std::fs::write(
            profiles.join("me/profile.toml"),
            "# mine\n[profile]\nname = \"me\"\nextends = \"base\"\n\n[config.demo]\nlabel = \"a b\" # kept\nlimit = 5\nratio = 0.5\napi_token = \"handle:demo\"\nitems = [\"x\"]\n",
        )
        .unwrap();
        std::fs::write(dir.join("config.toml"), "profile = \"me\"\nprofile_auto_create = \"off\"\n").unwrap();
        let mut home = Home::at(&dir);
        if shipped {
            home.root = Some(dir.join("root"));
        }
        let store = app::open_store(&home).unwrap();
        Some((StoreData::new(home, store), dir))
    }

    fn file(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("profiles/me/profile.toml")).unwrap()
    }

    fn in_force(d: &StoreData, key: &str) -> Value {
        d.inspect().unwrap()["profile"]["config"]["demo"][key].clone()
    }

    #[test]
    fn the_config_view_says_where_each_value_comes_from_and_masks_secrets() {
        let Some((d, dir)) = instance(false) else { return };
        let v = d.config().unwrap();
        assert_eq!((v.profile.as_str(), v.chain.clone(), v.read_only.clone()), ("me", vec!["base".to_string(), "me".into()], None));
        let e = |k: &str| v.entries.iter().find(|e| e.key == k).unwrap().clone();
        assert_eq!((e("label").value.as_str(), e("label").kind.as_str(), e("label").source.as_str(), e("label").editable), ("a b", "string", "me", true));
        assert_eq!((e("limit").kind.as_str(), e("ratio").kind.as_str()), ("number", "number"));
        assert!(!e("strict").editable && e("strict").source == "base" && e("strict").why.contains("base"));
        assert!(!e("items").editable && e("items").kind == "list");
        // Seeded red: a secret-like key's value never leaves the backend.
        assert_eq!((e("api_token").value.as_str(), e("api_token").editable), ("set", false));
        assert!(!format!("{v:?}").contains("handle:demo"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_new_key_applies_at_once_and_keeps_its_type() {
        let Some((d, dir)) = instance(false) else { return };
        let (e, applied) = d.config_set("demo", "retries", "3", "operator").unwrap();
        assert!(applied, "a new key counts as tightening");
        assert_eq!((e.value.as_str(), e.kind.as_str()), ("3", "number"));
        assert_eq!(in_force(&d, "retries"), json!(3));
        let text = file(&dir);
        assert!(text.contains("[config.demo]\nretries = 3\n") && text.contains("# kept") && text.contains("# mine"), "{text}");
        assert!(d.inspect().unwrap()["pending"].is_null());
        let rows = d.store.audit_query(&AuditQuery { limit: 100, ..AuditQuery::default() }).unwrap();
        let asked: Vec<_> = rows.iter().filter(|r| r.body.decision == "config_requested").collect();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].body.rule == "config demo.retries" && asked[0].body.reason.contains("by operator in the console"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn replacing_a_value_waits_as_the_pending_policy_change() {
        let Some((d, dir)) = instance(false) else { return };
        assert_eq!(in_force(&d, "limit"), json!(5));
        let (e, applied) = d.config_set("demo", "limit", "9", "operator").unwrap();
        assert!(!applied, "a replaced value loosens");
        assert_eq!(e.value, "5", "the value in force stays");
        assert_eq!(in_force(&d, "limit"), json!(5));
        let report = d.inspect().unwrap();
        let diff: Vec<String> = strings(&report["pending"]["diff"]);
        assert!(diff.contains(&"changed: config demo.limit: 5 -> 9".to_string()), "{diff:?}");
        // The file holds a number, not the text "9".
        assert!(file(&dir).contains("\nlimit = 9\n"));
        assert!(d.policy().unwrap().change.is_some_and(|c| c.status == "pending"));
        // A bool stays a bool, a number a number; a parent's value, a list and a secret are refused.
        assert!(d.config_set("demo", "ratio", "lots", "operator").unwrap_err().contains("Fix: send a number"));
        assert!(d.config_set("demo", "strict", "false", "operator").unwrap_err().contains("base"));
        assert!(d.config_set("demo", "items", "y", "operator").unwrap_err().contains("list"));
        assert!(d.config_set("demo", "api_token", "x", "operator").unwrap_err().contains("secret"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_profile_that_ships_with_rita_is_not_edited() {
        let Some((d, dir)) = instance(true) else { return };
        assert!(d.config().unwrap().read_only.is_some_and(|w| w.contains("ships with rita")));
        let before = std::fs::read_to_string(dir.join("root/profiles/me/profile.toml")).unwrap();
        assert!(d.config_set("demo", "retries", "3", "operator").unwrap_err().contains("ships with rita"));
        assert_eq!(std::fs::read_to_string(dir.join("root/profiles/me/profile.toml")).unwrap(), before);
        let rows = d.store.audit_query(&AuditQuery { limit: 100, ..AuditQuery::default() }).unwrap();
        assert!(!rows.iter().any(|r| r.body.decision == "config_requested"), "refused before it is audited");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Red: an edit after which the profile no longer loads is put back.
    #[test]
    fn an_edit_the_profile_cannot_load_is_put_back() {
        let Some((d, dir)) = instance(false) else { return };
        assert_eq!(in_force(&d, "limit"), json!(5));
        let before = file(&dir);
        // The parent's policy file disappears, so the next reload of the chain fails.
        std::fs::remove_file(dir.join("profiles/base/policy/base.json")).unwrap();
        let err = d.config_set("demo", "retries", "3", "operator").unwrap_err();
        assert!(err.contains("does not load") && err.contains("undone"), "{err}");
        assert_eq!(file(&dir), before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_config_value_is_set_in_its_own_table() {
        let text = "[dials]\nlimit = 1\n[config.demo]\nlimit = 5\n[config.other]\nlimit = 7\n";
        let out = set_in(text, &["config", "demo"], "limit", &toml::Value::Integer(6)).unwrap();
        let t: toml::Table = out.parse().unwrap();
        assert_eq!(
            (t["dials"]["limit"].as_integer(), t["config"]["demo"]["limit"].as_integer(), t["config"]["other"]["limit"].as_integer()),
            (Some(1), Some(6), Some(7))
        );
        // No table yet: one is added. A table written as dotted keys cannot be edited safely.
        let out = set_in("[profile]\nname = \"me\"\n", &["config", "new"], "on", &toml::Value::Boolean(true)).unwrap();
        assert_eq!(out.parse::<toml::Table>().unwrap()["config"]["new"]["on"].as_bool(), Some(true));
        assert!(set_in("[config]\ndemo.limit = 5\n", &["config", "demo"], "limit", &toml::Value::Integer(6)).is_err());
        assert!(set_in(text, &["config", "de mo"], "limit", &toml::Value::Integer(6)).is_err());
        assert_eq!(inferred("true"), toml::Value::Boolean(true));
        assert_eq!(inferred("4"), toml::Value::Integer(4));
        assert_eq!(inferred("4.5"), toml::Value::Float(4.5));
        assert_eq!(inferred("four"), toml::Value::String("four".into()));
        assert_eq!(inferred("inf"), toml::Value::String("inf".into()));
    }

    #[test]
    fn app_plugins_come_from_the_inspect_report() {
        let report = json!({"plugins": [
            {"name": "sessions", "kinds": ["app"], "console": {"nav": [{"path": "list", "label": "Sessions", "order": 60}],
                                                                "links": [{"url": "https://t.example", "label": "T"}]},
             "actions": [{"name": "page", "operator": false, "confirm": null}, {"name": "restart", "operator": true, "confirm": "Sure?"}]},
            {"name": "gitguard", "kinds": ["guard"], "console": {"nav": [], "links": []}, "actions": []},
        ]});
        let apps = apps_of(&report);
        assert_eq!(apps.len(), 1, "only kind app");
        assert_eq!((apps[0].pages[0].path.as_str(), apps[0].pages[0].order), ("list", 60));
        assert_eq!(apps[0].links[0].url, "https://t.example");
        let restart = apps[0].action("restart").unwrap();
        assert!(restart.operator && restart.confirm.as_deref() == Some("Sure?"));
        assert!(!apps[0].action("page").unwrap().operator);
    }
}
