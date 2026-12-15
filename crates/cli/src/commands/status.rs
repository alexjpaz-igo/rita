//! `rita status`: one read-only snapshot of rita's state, for a status line, a slash command or a
//! panel inside an agent's session.
//!
//! It answers what `rita inspect`, `rita grant list` and `rita audit` answer between them, in one
//! call an agent may make: core policy denies an agent any `rita grant ...` command, listing
//! included, so the Claude Code plugin cannot read pending grants that way. This command writes
//! nothing, never starts the daemon, never reads the operator token, and has no way to approve.

use crate::{app, daemon};
use clap::{Arg, ArgAction, ArgMatches, Command};
use rita_core::{grants, util};
use rita_store::AuditQuery;
use serde_json::{json, Value};
use std::time::Duration;

const CONSOLE: &str = "http://127.0.0.1:7482";

pub fn command() -> Command {
    Command::new("status")
        .about("Read-only snapshot: daemon, profile, switches, pending grants, today's spend, recent denies")
        .arg(Arg::new("json").long("json").action(ArgAction::SetTrue).help("One JSON object"))
        .arg(Arg::new("line").long("line").action(ArgAction::SetTrue).help("One short line, for a status line"))
        .arg(
            Arg::new("denies")
                .long("denies")
                .default_value("5")
                .value_parser(clap::value_parser!(usize))
                .help("How many recent denies to include"),
        )
}

pub fn run(m: &ArgMatches) -> i32 {
    match snapshot(*m.get_one::<usize>("denies").expect("defaulted")) {
        Err(e) => app::fail(e),
        Ok(s) if m.get_flag("json") => {
            println!("{s}");
            0
        }
        Ok(s) if m.get_flag("line") => {
            println!("{}", line(&s));
            0
        }
        Ok(s) => {
            print_text(&s);
            0
        }
    }
}

/// What is loaded, asked of the daemon when it is up and of this process otherwise.
fn inspect(home: &rita_core::Home) -> Result<Value, String> {
    if let Some(reply) = app::ask_daemon(home, &json!({"op": "inspect"}), Duration::from_secs(5)) {
        return if reply["ok"] == true { Ok(reply["inspect"].clone()) } else { Err(reply["error"].to_string()) };
    }
    Ok(app::engine(home.clone(), false, "fallback")?.inspect())
}

fn snapshot(deny_limit: usize) -> Result<Value, String> {
    let home = app::home();
    let up = daemon::ping(&home);
    let report = inspect(&home)?;
    let store = app::open_store(&home)?;
    let now = util::now_ms();
    let all = store.grant_list(None).map_err(|e| e.to_string())?;
    let pending: Vec<Value> = all
        .iter()
        .filter(|g| grants::display_status(g, now) == "pending")
        .map(|g| {
            json!({"id": g.id, "name": g.name, "rule": g.rule, "session": g.session,
                   "reason": g.reason.chars().take(200).collect::<String>(), "requested_ms": g.requested_ms})
        })
        .collect();
    let active = all.iter().filter(|g| grants::display_status(g, now) == "active").count();
    let q = AuditQuery { decision: Some("deny".into()), limit: deny_limit, newest: true, ..AuditQuery::default() };
    let denies: Vec<Value> = if deny_limit == 0 {
        Vec::new()
    } else {
        store
            .audit_query(&q)
            .map_err(|e| e.to_string())?
            .iter()
            .map(|r| {
                let b = &r.body;
                json!({"seq": r.seq, "ts_ms": b.ts_ms, "session": b.session, "event": b.event, "tool": b.tool,
                       "rule": b.rule, "reason": b.reason.chars().take(200).collect::<String>()})
            })
            .collect()
    };
    let plugins: Vec<Value> = report["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| json!({"name": p["name"], "switch": p["switch"], "required": p["required"], "state": p["state"]}))
        .collect();
    let profile = &report["profile"];
    let console = crate::console_host::status(&home, up.as_ref());
    let console_url = console["url"].as_str().map(str::to_string);
    Ok(json!({
        "daemon": {"up": up.is_some(), "pid": up.as_ref().map(|p| p["pid"].clone())},
        "profile": if profile.is_null() { Value::Null } else {
            json!({"name": profile["name"], "chain": profile["chain"], "switches": profile["switches"]})
        },
        "error": report["error"],
        "policy": {
            "pending": report["pending"]["id"],
            "held": report["held"],
            "kept": report["kept"],
            "rehashed": report["rehashed"],
        },
        "plugins": plugins,
        "off": report["off"],
        "alerts": report["alerts"],
        "grants": {"pending": pending, "active": active},
        "spend": report["spend"],
        "denies": denies,
        "console": console,
        "approve": {
            "how": "The operator approves in their own terminal: `rita grant approve <id>`. An agent cannot.",
            "console": console_url.or_else(|| std::env::var("RITA_CONSOLE_URL").ok()).unwrap_or_else(|| CONSOLE.to_string()),
        },
    }))
}

/// The console as the daemon reports it, or what config.toml says when no daemon answers.
pub fn daemon_console(home: &rita_core::Home) -> Value {
    crate::console_host::status(home, daemon::ping(home).as_ref())
}

fn usd(v: &Value) -> String {
    v.as_f64().map(|x| format!("${x:.2}")).unwrap_or_else(|| "?".into())
}

/// `rita: minimal | daemon up | 1 pending | $0.42/$5.00`
fn line(s: &Value) -> String {
    let profile = s["profile"]["name"].as_str().unwrap_or("core only");
    let daemon = if s["daemon"]["up"] == true { "daemon up" } else { "daemon down" };
    let pending = s["grants"]["pending"].as_array().map_or(0, Vec::len);
    let spend = &s["spend"];
    let budget = if spend["budget_usd_per_day"].is_null() { String::new() } else { format!("/{}", usd(&spend["budget_usd_per_day"])) };
    let broken = if s["error"].is_null() { "" } else { " | PROFILE ERROR" };
    let change = if s["policy"]["pending"].is_string() { " | policy change waits" } else { "" };
    format!("rita: {profile} | {daemon} | {pending} pending | {}{budget}{broken}{change}", usd(&spend["today_usd"]))
}

fn print_text(s: &Value) {
    println!("{}", line(s));
    if s["console"]["state"] != "off" {
        println!("console: {}", crate::console_host::describe(&s["console"]));
    }
    if let Some(e) = s["error"].as_str() {
        println!("\nthe profile does not load; tool calls are denied until it is fixed:\n  {e}");
    }
    let policy = &s["policy"];
    if let Some(id) = policy["pending"].as_str() {
        let kept = if s["error"].is_null() { "the approved policy stays in force until then" } else { "tool calls are denied until then" };
        println!("\npolicy change {id} waits for the operator ({kept}): `rita policy pending` shows it; the operator runs `rita policy approve {id}`.");
    } else if let Some(why) = policy["held"].as_str() {
        println!("\nthe files on disk are not applied: {why}");
    }
    if let Some(n) = policy["rehashed"]["rules"].as_array().map(Vec::len) {
        println!(
            "\npolicy re-hashed {}: {n} rule(s) hash differently in this release and their files are unchanged; applied, not a change.",
            util::iso(policy["rehashed"]["ts_ms"].as_i64().unwrap_or(0))
        );
    }
    let plugins: Vec<Vec<String>> = s["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| vec![p["name"].as_str().unwrap_or("").into(), p["switch"].as_str().unwrap_or("-").into(), p["state"].as_str().unwrap_or("-").into()])
        .collect();
    println!("\nplugins");
    if plugins.is_empty() {
        println!("(none)");
    } else {
        app::table(&["PLUGIN", "SWITCH", "STATE"], &plugins);
    }
    let pending = s["grants"]["pending"].as_array().cloned().unwrap_or_default();
    println!("\npending grants: {}   active grants: {}", pending.len(), s["grants"]["active"]);
    for g in &pending {
        println!("  {} {} (rule {}): {}", g["id"].as_str().unwrap_or(""), g["name"].as_str().unwrap_or(""),
            g["rule"].as_str().unwrap_or(""), g["reason"].as_str().unwrap_or(""));
    }
    if !pending.is_empty() {
        println!("  {}", s["approve"]["how"].as_str().unwrap_or(""));
    }
    let denies = s["denies"].as_array().cloned().unwrap_or_default();
    println!("\nrecent denies: {}", denies.len());
    for d in &denies {
        println!("  #{} {} {} {}: {}", d["seq"], util::iso(d["ts_ms"].as_i64().unwrap_or(0)), d["tool"].as_str().unwrap_or(""),
            d["rule"].as_str().unwrap_or(""), d["reason"].as_str().unwrap_or(""));
    }
}
