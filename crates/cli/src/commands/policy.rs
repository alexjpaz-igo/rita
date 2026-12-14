//! `rita policy`: the change to the standing policy that waits for the operator.
//!
//! A change to the profile or policy files that only tightens applies when the file is saved. A
//! change that loosens anything is not applied: it waits as one pending change. Listing is open.
//! Approving and rejecting need a person at a terminal (stdin is a TTY and no agent-session marker
//! is set) and the operator token. An agent can never approve.

use crate::{app, sandbox};
use clap::{Arg, ArgMatches, Command};
use rita_core::engine::{APPROVED, PENDING};
use rita_core::util::{iso, now_ms, Home};
use rita_core::{grants, operator};
use rita_store::{NewAudit, Store};
use serde_json::{json, Value};
use std::io::IsTerminal;
use std::time::Duration;

pub fn command() -> Command {
    let id = || Arg::new("id").help("The change id from `rita policy pending` (default: the one that waits)");
    Command::new("policy")
        .about("Show, approve or reject a policy change that loosens (operator terminal only)")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("pending")
                .about("The change that waits, as a diff of the effective policy")
                .arg(Arg::new("json").long("json").action(clap::ArgAction::SetTrue)),
        )
        .subcommand(Command::new("approve").about("Apply the pending change").arg(id()))
        .subcommand(Command::new("reject").about("Refuse the pending change; the policy in force stays").arg(id()))
}

/// Have the files compared with the approved policy now: by the daemon, or here when it is down.
fn refresh(home: &Home) {
    if app::ask_daemon(home, &json!({"op": "reload"}), Duration::from_secs(10)).is_none() {
        let _ = app::engine(home.clone(), false, "fallback");
    }
}

pub fn pending(store: &dyn Store) -> Result<Option<Value>, String> {
    let text = store.kv_get("core", PENDING).map_err(|e| e.to_string())?;
    text.map(|t| serde_json::from_str(&t).map_err(|e| format!("the pending change is unreadable: {e}"))).transpose()
}

/// Record the operator's decision on change `id` (the one that waits when `id` is `None`) and,
/// when it is an approval, make its facts the approved policy. The caller has already checked that
/// this is the operator. Without an audit row nothing changes.
pub fn decide(store: &dyn Store, id: Option<&str>, approve: bool, by: &str) -> Result<Value, String> {
    let Some(mut change) = pending(store)?.filter(|c| id.is_none_or(|id| c["id"] == id)) else {
        return Err(format!(
            "no policy change {}waits for a decision. Fix: `rita policy pending` shows what does.",
            id.map(|i| format!("{i} ")).unwrap_or_default()
        ));
    };
    let id = change["id"].as_str().unwrap_or_default().to_string();
    if change["status"] != "pending" {
        return Err(format!("policy change {id} was already rejected. Fix: revert the edit, or save the file again as a new change."));
    }
    let now = now_ms();
    let row = NewAudit {
        ts_ms: now,
        event: "policy".into(),
        decision: if approve { "policy_approved" } else { "policy_rejected" }.into(),
        reason: format!("policy change {id} by {by}"),
        detail: json!({"diff": change["diff"]}).to_string(),
        ..Default::default()
    };
    store.audit_append(&row).map_err(|e| format!("the audit record cannot be written ({e}); nothing was changed."))?;
    let put = |key: &str, v: &Value| store.kv_put("core", key, &v.to_string(), now).map_err(|e| e.to_string());
    if approve {
        put(APPROVED, &change["facts"])?;
        store.kv_delete("core", PENDING).map_err(|e| e.to_string())?;
    } else {
        change["status"] = json!("rejected");
        put(PENDING, &change)?;
    }
    Ok(change)
}

/// A decision that arrives as a request (`action`, `id`, `token`). The operator token is checked
/// here, on the daemon's side of the socket or in the operator's own process: a request without
/// it changes nothing.
pub fn decide_request(store: &dyn Store, req: &Value) -> Result<Value, String> {
    operator::verify(req["token"].as_str())?;
    decide(store, req["id"].as_str(), req["action"] == "approve", "operator")
}

/// The id of the sandbox paths that wait (they are not part of the core's facts).
pub const SANDBOX_ID: &str = "sandbox-paths";

/// The sandbox paths the profile on disk asks for (`[config.sandbox] read`/`write`), and those of
/// them the operator has not approved. Adding one widens the sandbox, so it waits like a loosening.
pub fn sandbox_paths(home: &Home, store: &dyn Store) -> (Vec<String>, Vec<String>) {
    let profile = home.active_profile().and_then(|name| rita_core::profile::Profile::load(&name, home).ok());
    let requested = sandbox::profile::requested(profile.as_ref().and_then(|p| p.config.get("sandbox")));
    let approved = sandbox::profile::approved(store);
    let waiting = requested.iter().filter(|r| !approved.contains(r)).cloned().collect();
    (requested, waiting)
}

/// The core's pending change and the sandbox paths that wait, as one change to show.
pub fn pending_all(home: &Home, store: &dyn Store) -> Result<Option<Value>, String> {
    let core = pending(store)?;
    let (_, waiting) = sandbox_paths(home, store);
    if waiting.is_empty() {
        return Ok(core);
    }
    let lines: Vec<Value> = waiting.iter().map(|w| json!(format!("added: sandbox {}", w.replacen(':', " ", 1)))).collect();
    let mut change = core.unwrap_or_else(|| json!({"id": SANDBOX_ID, "status": "pending", "diff": []}));
    if let Some(diff) = change["diff"].as_array_mut() {
        diff.extend(lines);
    }
    change["sandbox"] = json!(waiting);
    Ok(Some(change))
}

/// Approve or reject the sandbox paths that wait. The caller has the operator's token.
fn decide_sandbox(home: &Home, store: &dyn Store, token: &str, approve: bool) -> Result<(), String> {
    operator::verify(Some(token))?;
    let (requested, waiting) = sandbox_paths(home, store);
    let row = NewAudit {
        ts_ms: now_ms(),
        event: "policy".into(),
        decision: if approve { "policy_approved" } else { "policy_rejected" }.into(),
        rule: "sandbox".into(),
        reason: format!("sandbox paths {waiting:?} by operator"),
        detail: json!({"sandbox": waiting}).to_string(),
        ..Default::default()
    };
    store.audit_append(&row).map_err(|e| format!("the audit record cannot be written ({e}); nothing was changed."))?;
    if approve {
        sandbox::profile::approve(store, &requested)?;
    }
    Ok(())
}

fn write(id: Option<&String>, approve: bool) -> i32 {
    let env = |k: &str| std::env::var(k).ok();
    if let Err(e) = grants::ensure_operator(std::io::stdin().is_terminal(), &env) {
        return app::fail(e);
    }
    let home = app::home();
    refresh(&home);
    let done = app::open_store(&home).and_then(|store| {
        let sandbox_waits = !sandbox_paths(&home, &*store).1.is_empty() && id.is_none_or(|i| i == SANDBOX_ID);
        let core_waits = pending(&*store)?.is_some() && id.is_none_or(|i| i != SANDBOX_ID);
        // Nothing to decide: say so before the operator token is read or created.
        if !core_waits && !sandbox_waits {
            return Err("no policy change is waiting.".to_string());
        }
        let token = operator::load_or_create()?;
        if sandbox_waits {
            decide_sandbox(&home, &*store, &token, approve)?;
            if !core_waits {
                return Ok(json!({"id": SANDBOX_ID}));
            }
        }
        let request = json!({"op": "policy", "action": if approve { "approve" } else { "reject" }, "id": id, "token": token});
        // The daemon checks the token and applies the change; with no daemon the same check runs here.
        match app::ask_daemon(&home, &request, Duration::from_secs(10)) {
            Some(reply) if reply["ok"] == true => Ok(reply["change"].clone()),
            Some(reply) => Err(reply["error"].as_str().unwrap_or("refused").to_string()),
            None => decide_request(&*store, &request),
        }
    });
    match done {
        Err(e) => app::fail(e),
        Ok(c) => {
            let what = if approve { "approved and applied" } else { "rejected; the policy in force stays" };
            println!("policy change {} {what}.", c["id"].as_str().unwrap_or_default());
            0
        }
    }
}

pub fn run(m: &ArgMatches) -> i32 {
    let (name, sub) = m.subcommand().expect("required");
    match name {
        "approve" => write(sub.get_one::<String>("id"), true),
        "reject" => write(sub.get_one::<String>("id"), false),
        _ => {
            let home = app::home();
            refresh(&home);
            match app::open_store(&home).and_then(|s| pending_all(&home, &*s)) {
                Err(e) => app::fail(e),
                Ok(c) if sub.get_flag("json") => {
                    println!("{}", c.unwrap_or(Value::Null));
                    0
                }
                Ok(None) => {
                    println!("no policy change is waiting.");
                    0
                }
                Ok(Some(c)) => {
                    let opened = c["opened_ms"].as_i64().map(iso).unwrap_or_default();
                    println!("policy change {} ({}), opened {opened}. Not applied.", c["id"].as_str().unwrap_or_default(), c["status"].as_str().unwrap_or_default());
                    for line in c["diff"].as_array().into_iter().flatten() {
                        println!("  {}", line.as_str().unwrap_or_default());
                    }
                    println!("Approve: rita policy approve {0}   Reject: rita policy reject {0}", c["id"].as_str().unwrap_or_default());
                    0
                }
            }
        }
    }
}
