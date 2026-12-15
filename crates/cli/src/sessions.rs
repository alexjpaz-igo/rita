//! When a session ends, and the summary that goes with it.
//!
//! A session ends, exactly once, for the first of:
//! - `closed`: the adapter sends `session_end` (Claude Code's `SessionEnd`);
//! - `idle`: no event for the session within `[dials] session_idle_minutes` (default 30);
//! - `process_gone`: the agent process it belongs to has exited (the hook client passes its
//!   agent's pid as `input.agent_pid` at `session_start`; the daemon checks it on each sweep);
//! - `daemon_restart`: a daemon starts and finds sessions an earlier daemon had open.
//!
//! At the end the daemon records a `session_ended` audit row (rule = the reason, detail = the
//! summary), then delivers `session_end` with `input.reason` and `input.summary` to the plugins
//! that subscribe to it. The summary is built from the audit record and the meter: counts and ids
//! only, never prompt or tool-input text. Open sessions live in the store (`core:sessions`), so a
//! restart or the hook client's fallback path loses nothing. The fallback path (no daemon) records
//! an explicit end as pending; the next daemon delivers it with its reason.
//!
//! Where a session runs is kept with it for the console's Activity page: `device` (this machine's
//! host name: every event reaches this instance over its own socket) and `repo` (the name of the
//! git checkout around the event's `cwd`, never the path). Both stay in the session's record after
//! it ends.

use rita_core::util::now_ms;
use rita_core::Engine;
use rita_sdk::{EventKind, Outcome, Request};
use rita_store::{AuditQuery, NewAudit, Store};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

const OPEN: &str = "core:sessions";
const ENDED: &str = "core:sessions_ended";
/// How often an open session's last-seen time is written back: the hot path stays store-free.
const PERSIST_MS: i64 = 5_000;

pub struct Tracker {
    /// `daemon:<pid>:<started ms>` or `fallback`.
    owner: String,
    /// Session id to (last seen, last persisted), for sessions this process has seen open.
    seen: Mutex<HashMap<String, (i64, i64)>>,
}

fn dial(engine: &Engine, key: &str, default: f64) -> f64 {
    let profile = engine.loaded().profile.clone();
    let v = profile.and_then(|p| p.dials.get(key).cloned());
    v.and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64))).filter(|v| *v > 0.0).unwrap_or(default)
}

/// Milliseconds without an event before a session ends as `idle`.
pub fn idle_ms(engine: &Engine) -> i64 {
    (dial(engine, "session_idle_minutes", 30.0) * 60_000.0) as i64
}

/// How often the daemon sweeps open sessions for `idle` and `process_gone`.
pub fn sweep_every(engine: &Engine) -> std::time::Duration {
    std::time::Duration::from_secs_f64(dial(engine, "session_sweep_seconds", 5.0).clamp(0.05, 60.0))
}

/// The start time of a process (clock ticks since boot, Linux), to tell a pid from a reused one.
fn proc_start(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()
}

/// Is the process still there (and not a zombie, and not a new process under a reused pid)?
pub fn alive(pid: u32, start: Option<u64>) -> bool {
    if std::path::Path::new("/proc/self/stat").exists() {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return false };
        let fields: Vec<&str> = stat.rsplit_once(')').map(|(_, f)| f.split_whitespace().collect()).unwrap_or_default();
        let zombie = fields.first().is_some_and(|s| *s == "Z" || *s == "X");
        return !zombie && (start.is_none() || fields.get(19).and_then(|s| s.parse().ok()) == start);
    }
    let mut probe = std::process::Command::new("kill");
    probe.args(["-0", &pid.to_string()]).stderr(std::process::Stdio::null());
    probe.status().map(|s| s.success()).unwrap_or(true)
}

/// The agent process behind the hook client: its parent, skipping the shell a hook runs under.
pub fn agent_pid() -> u32 {
    let mut pid = std::os::unix::process::parent_id();
    for _ in 0..3 {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if !matches!(comm.trim(), "sh" | "bash" | "dash" | "zsh" | "fish" | "ksh") {
            break;
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        match stat.rsplit_once(')').and_then(|(_, f)| f.split_whitespace().nth(1)?.parse().ok()) {
            Some(parent) if parent > 1 => pid = parent,
            _ => break,
        }
    }
    pid
}

/// This machine's host name, read once.
fn device() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        ["/proc/sys/kernel/hostname", "/etc/hostname"]
            .iter()
            .find_map(|f| std::fs::read_to_string(f).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
            .or_else(|| std::env::var("HOSTNAME").ok().filter(|s| !s.is_empty()))
            .unwrap_or_default()
    })
    .clone()
}

/// The name of the git checkout that contains `cwd` (the directory holding `.git`), or "".
pub fn repo_of(cwd: &std::path::Path) -> String {
    cwd.ancestors()
        .find(|d| d.join(".git").exists())
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `(device, repo)` recorded for a session, open or ended; empty when none was recorded.
pub fn place(store: &dyn Store, session: &str) -> (String, String) {
    let rec = [OPEN, ENDED]
        .iter()
        .find_map(|ns| store.kv_get(ns, session).ok().flatten())
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(Value::Null);
    let text = |k: &str| rec[k].as_str().unwrap_or_default().to_string();
    (text("device"), text("repo"))
}

fn bump(map: &mut BTreeMap<String, u64>, key: impl Into<String>) {
    *map.entry(key.into()).or_default() += 1;
}

/// The scrubbed summary of one session since `since_ms`: counts and ids from the audit record and
/// the meter. Nothing here is prompt, tool-input or reply text.
pub fn summary(store: &dyn Store, session: &str, since_ms: i64, now: i64, reason: &str) -> Value {
    let q = AuditQuery { session: Some(session.to_string()), ..AuditQuery::default() };
    let rows = store.audit_query(&q).unwrap_or_default();
    let mut m: [BTreeMap<String, u64>; 8] = Default::default();
    let [events, tools, denies, asks, grants, routes, errors, shadow] = &mut m;
    for r in rows.iter().map(|r| &r.body).filter(|r| r.ts_ms >= since_ms) {
        let detail: Value = serde_json::from_str(&r.detail).unwrap_or(Value::Null);
        match r.decision.as_str() {
            "allow" | "deny" | "ask" | "granted" | "error" => bump(events, &r.event),
            "shadow_deny" => bump(shadow, &r.rule),
            _ => continue,
        }
        if r.event == "pre_tool" {
            bump(tools, &r.tool);
        }
        match r.decision.as_str() {
            "deny" => bump(denies, &r.rule),
            "ask" => bump(asks, &r.grant),
            "granted" => bump(grants, &r.grant),
            "error" => bump(errors, format!("invoke:{}", r.tool)),
            _ => {}
        }
        if let Some(route) = detail["route"]["route"].as_str() {
            bump(routes, route);
        }
        for f in detail["failures"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let (plugin, what) = f.split_once(' ').unwrap_or((f, ""));
            let kind =
                ["deadline", "crashed", "not loaded", "error", "deny", "route"].iter().find(|k| what.contains(*k));
            bump(errors, format!("plugin:{plugin}:{}", kind.map(|k| k.replace(' ', "_")).unwrap_or("failure".into())));
        }
    }
    let meter: Vec<_> =
        store.meter_rows(since_ms, 0).unwrap_or_default().into_iter().filter(|m| m.session == session).collect();
    let mut models = BTreeMap::new();
    for m in &meter {
        bump(&mut models, &m.model);
    }
    // A model with no price row has an unknown cost: counted apart, never as zero.
    let usd: f64 = meter.iter().filter_map(|m| m.usd).sum();
    let unpriced = meter.iter().filter(|m| m.usd.is_none()).count();
    let obj =
        |m: &BTreeMap<String, u64>| Value::Object(m.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<Map<_, _>>());
    json!({
        "v": 1, "reason": reason, "started_ms": since_ms, "ended_ms": now,
        "seconds": ((now - since_ms).max(0) as f64 / 1000.0).round(),
        "events": obj(events), "prompts": events.get("prompt").copied().unwrap_or(0),
        "turns": events.get("turn_end").copied().unwrap_or(0),
        "tool_calls": events.get("pre_tool").copied().unwrap_or(0), "tools": obj(tools),
        "denies": obj(denies), "asks": obj(asks), "grants": obj(grants), "shadow_denies": obj(shadow),
        "routes": obj(routes), "model_calls": meter.len(), "models": obj(&models),
        "usd": (usd * 1e6).round() / 1e6, "unpriced_calls": unpriced, "errors": obj(errors),
    })
}

impl Tracker {
    pub fn daemon() -> Tracker {
        Tracker::with_owner(format!("daemon:{}:{}", std::process::id(), now_ms()))
    }

    pub fn fallback() -> Tracker {
        Tracker::with_owner("fallback".into())
    }

    fn with_owner(owner: String) -> Tracker {
        Tracker { owner, seen: Mutex::new(HashMap::new()) }
    }

    fn is_daemon(&self) -> bool {
        self.owner != "fallback"
    }

    /// One event from an adapter: track it, then let the engine decide. A prompt's route is bound
    /// to the profile's model for its alias on the way out (`app::bind_route`).
    pub fn handle(&self, engine: &Engine, req: Request) -> Outcome {
        let said = crate::commands::approvals::observe(engine, &req);
        if req.session.is_empty() {
            let mut out = engine.handle(req);
            crate::app::bind_route(engine, &mut out);
            return out;
        }
        if req.event == EventKind::SessionEnd {
            return self.end(engine, &req.session.clone(), "closed", req.input);
        }
        self.observe(&*engine.store, &req);
        let offer = matches!(req.event, EventKind::Prompt | EventKind::SessionStart);
        let (session, kind) = (req.session.clone(), req.input["agent_kind"].as_str().unwrap_or("headless").to_string());
        let mut out = engine.handle(req);
        crate::app::bind_route(engine, &mut out);
        out.context.extend(said);
        if offer && !out.is_deny() {
            crate::commands::approvals::offer_policy(engine, &session, &kind, &mut out);
        }
        out
    }

    /// The end of one turn (Claude Code's `Stop`): the session was active, and any chat ask the
    /// turn left open was not allowed, since the call never ran. One `turn_end` audit row, so a
    /// session's summary counts its turns. It decides nothing and no plugin sees it.
    pub fn turn_end(&self, engine: &Engine, session: &str) -> Value {
        if session.is_empty() {
            return json!({"settled": 0});
        }
        let settled =
            crate::commands::approvals::settle_session(engine, session, "the turn ended without the call having run");
        self.observe(&*engine.store, &Request::new(EventKind::PostTool, session, json!({})));
        let row = NewAudit {
            ts_ms: now_ms(),
            session: session.into(),
            event: "turn_end".into(),
            decision: "allow".into(),
            reason: format!("the turn ended; {settled} open chat ask(s) recorded as denied"),
            detail: json!({"settled": settled}).to_string(),
            ..NewAudit::default()
        };
        let _ = engine.store.audit_append(&row);
        json!({"settled": settled})
    }

    fn observe(&self, store: &dyn Store, req: &Request) {
        let now = now_ms();
        let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
        let start = req.event == EventKind::SessionStart;
        if let (Some((last, persisted)), false) = (seen.get_mut(&req.session), start) {
            *last = now;
            if now - *persisted < PERSIST_MS {
                return;
            }
            *persisted = now;
        }
        let found =
            store.kv_get(OPEN, &req.session).ok().flatten().and_then(|s| serde_json::from_str::<Value>(&s).ok());
        let mut rec = found.unwrap_or_else(|| {
            // A session seen again after it ended (a resumed session, or activity after an idle end)
            // is a new open period.
            let _ = store.kv_delete(ENDED, &req.session);
            json!({"started_ms": now})
        });
        if let Some(pid) = req.input["agent_pid"].as_u64().filter(|_| start) {
            rec["pid"] = json!(pid);
            rec["pid_start"] = json!(proc_start(pid as u32));
        }
        if let (None, Some(cwd)) = (rec.get("repo"), req.input["cwd"].as_str()) {
            rec["device"] = json!(device());
            rec["repo"] = json!(repo_of(std::path::Path::new(cwd)));
        }
        rec["last_ms"] = json!(now);
        rec["owner"] = json!(self.owner);
        let _ = store.kv_put(OPEN, &req.session, &rec.to_string(), now);
        seen.insert(req.session.clone(), (now, now));
    }

    /// End a session once: record the end with its reason and deliver the summary. Without a
    /// daemon the end is only marked pending, for the next daemon to deliver.
    pub fn end(&self, engine: &Engine, session: &str, reason: &str, mut input: Value) -> Outcome {
        let store = &*engine.store;
        let now = now_ms();
        let rec = {
            let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
            seen.remove(session);
            let rec = store.kv_get(OPEN, session).ok().flatten().and_then(|s| serde_json::from_str::<Value>(&s).ok());
            let ended = store.kv_get(ENDED, session).ok().flatten();
            match (rec, ended) {
                (_, Some(_)) | (None, _) if !self.is_daemon() && reason != "closed" => return Outcome::allow(),
                (None, Some(ended)) => {
                    let row = NewAudit {
                        ts_ms: now,
                        session: session.into(),
                        event: "session_end".into(),
                        decision: "allow".into(),
                        reason: format!("the session had already ended ({ended}); nothing is delivered twice"),
                        ..NewAudit::default()
                    };
                    let _ = store.audit_append(&row);
                    return Outcome::allow();
                }
                (rec, _) if !self.is_daemon() => {
                    let mut rec = rec.unwrap_or_else(|| json!({"started_ms": 0, "last_ms": now}));
                    rec["pending_end"] = json!(reason);
                    let _ = store.kv_put(OPEN, session, &rec.to_string(), now);
                    return Outcome::allow();
                }
                (rec, _) => {
                    let rec = rec.unwrap_or_else(|| json!({"started_ms": 0}));
                    let _ = store.kv_delete(OPEN, session);
                    let ended =
                        json!({"reason": reason, "ended_ms": now, "device": rec["device"], "repo": rec["repo"]});
                    let _ = store.kv_put(ENDED, session, &ended.to_string(), now);
                    rec
                }
            }
        };
        let summary = summary(store, session, rec["started_ms"].as_i64().unwrap_or(0), now, reason);
        let row = NewAudit {
            ts_ms: now,
            session: session.into(),
            event: "session_end".into(),
            decision: "session_ended".into(),
            rule: reason.into(),
            detail: summary.to_string(),
            ..NewAudit::default()
        };
        let _ = store.audit_append(&row);
        if !input.is_object() {
            input = json!({});
        }
        if let Some(agent_reason) = input.get("reason").cloned() {
            input["agent_reason"] = agent_reason;
        }
        input["reason"] = json!(reason);
        input["summary"] = summary;
        let req = Request::new(EventKind::SessionEnd, session, input);
        // An end the daemon found itself (idle, process gone) also closes the session's open chat asks.
        crate::commands::approvals::observe(engine, &req);
        engine.handle(req)
    }

    fn open(&self, store: &dyn Store) -> Vec<(String, Value)> {
        let rows = store.kv_list(OPEN, "").unwrap_or_default();
        rows.into_iter().filter_map(|(k, v)| Some((k, serde_json::from_str(&v).ok()?))).collect()
    }

    /// At daemon start: deliver ends the fallback path left pending, close what an earlier daemon
    /// had open, and forget ends older than a week.
    pub fn startup(&self, engine: &Engine) -> usize {
        let store = &*engine.store;
        let week_ago = now_ms() - 7 * 86_400_000;
        for (k, v) in store.kv_list(ENDED, "").unwrap_or_default() {
            let ended = serde_json::from_str::<Value>(&v).ok().and_then(|v| v["ended_ms"].as_i64()).unwrap_or(0);
            if ended < week_ago {
                let _ = store.kv_delete(ENDED, &k);
            }
        }
        let mut closed = 0;
        for (session, rec) in self.open(store) {
            let reason = match (rec["pending_end"].as_str(), rec["owner"].as_str()) {
                (Some(pending), _) => pending.to_string(),
                (None, Some("fallback")) => continue,
                (None, Some(owner)) if owner == self.owner => continue,
                _ => "daemon_restart".into(),
            };
            self.end(engine, &session, &reason, json!({}));
            closed += 1;
        }
        closed
    }

    /// Close sessions whose agent process is gone or that have been idle too long.
    pub fn sweep(&self, engine: &Engine) -> usize {
        let store = &*engine.store;
        let (now, idle) = (now_ms(), idle_ms(engine));
        let mut closed = 0;
        for (session, rec) in self.open(store) {
            let cached = self.seen.lock().unwrap_or_else(|p| p.into_inner()).get(&session).map(|s| s.0);
            let last = rec["last_ms"].as_i64().unwrap_or(0).max(cached.unwrap_or(0));
            let pid = rec["pid"].as_u64().map(|p| p as u32);
            let reason = match rec["pending_end"].as_str() {
                Some(pending) => pending,
                None if pid.is_some_and(|p| !alive(p, rec["pid_start"].as_u64())) => "process_gone",
                None if now - last >= idle => "idle",
                None => continue,
            };
            self.end(engine, &session, reason, json!({}));
            closed += 1;
        }
        closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rita_store::sqlite::SqliteStore;
    use rita_store::MeterRow;

    fn row(session: &str, event: &str, decision: &str, rule: &str, detail: Value) -> NewAudit {
        NewAudit {
            ts_ms: 10,
            session: session.into(),
            event: event.into(),
            tool: if event == "pre_tool" { "Bash".into() } else { String::new() },
            decision: decision.into(),
            rule: rule.into(),
            grant: if decision == "ask" { "deploy".into() } else { String::new() },
            input_hash: "h".into(),
            detail: detail.to_string(),
            ..NewAudit::default()
        }
    }

    #[test]
    fn the_summary_counts_ids_and_holds_no_text() {
        let dir = std::env::temp_dir().join(format!("rita-sessions-{}", std::process::id()));
        let store = SqliteStore::open(&dir.join("rita.db")).unwrap();
        for r in [
            row("s1", "prompt", "allow", "", json!({"route": {"v": 1, "route": "fast"}})),
            row("s1", "pre_tool", "allow", "", json!({"failures": ["slowpoke missed its deadline"]})),
            row("s1", "pre_tool", "deny", "no-rm-rf", json!({})),
            row("s1", "pre_tool", "ask", "no-deploy", json!({})),
            row("s1", "pre_tool", "secret_revealed", "k", json!({})),
            row("s2", "pre_tool", "deny", "other-session", json!({})),
        ] {
            store.audit_append(&r).unwrap();
        }
        let m = |session: &str| MeterRow {
            ts_ms: 10,
            session: session.into(),
            model: "fast".into(),
            usd: Some(0.25),
            ..MeterRow::default()
        };
        store.meter_add(&m("s1")).unwrap();
        store.meter_add(&m("s2")).unwrap();
        // A model with no price: an unknown cost, counted apart and never added as zero.
        store.meter_add(&MeterRow { model: "unpriced".into(), usd: None, ..m("s1") }).unwrap();
        let s = summary(&store, "s1", 0, 4000, "idle");
        assert_eq!(
            (s["prompts"].as_u64(), s["tool_calls"].as_u64(), s["reason"].as_str()),
            (Some(1), Some(3), Some("idle"))
        );
        assert_eq!(
            (&s["denies"], &s["asks"], &s["routes"]),
            (&json!({"no-rm-rf": 1}), &json!({"deploy": 1}), &json!({"fast": 1}))
        );
        assert_eq!(
            (s["model_calls"].as_u64(), s["usd"].as_f64(), s["unpriced_calls"].as_u64(), s["seconds"].as_f64()),
            (Some(2), Some(0.25), Some(1), Some(4.0))
        );
        assert_eq!(s["errors"], json!({"plugin:slowpoke:deadline": 1}));
        // Only what happened after the open period began.
        assert_eq!(summary(&store, "s1", 11, 20, "closed")["tool_calls"], 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Seeded red for the liveness check: this process is alive, a reaped child is not, and a
    /// live pid with the wrong start time is a reused pid.
    #[test]
    fn liveness() {
        let me = std::process::id();
        assert!(alive(me, proc_start(me)));
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!alive(pid, None));
        if proc_start(me).is_some() {
            assert!(!alive(me, Some(proc_start(me).unwrap() + 1)));
        }
    }

    #[test]
    fn the_repo_is_the_checkout_name_never_the_path() {
        let root = std::env::temp_dir().join(format!("rita-repo-of-{}", std::process::id()));
        let deep = root.join("work/app/src/deep");
        std::fs::create_dir_all(&deep).unwrap();
        assert_eq!(repo_of(&deep), "", "no checkout around it");
        std::fs::create_dir_all(root.join("work/app/.git")).unwrap();
        assert_eq!(repo_of(&deep), "app");
        let _ = std::fs::remove_dir_all(&root);
    }
}
