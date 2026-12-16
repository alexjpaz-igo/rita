//! `rita inspect`: what is loaded, what it blocks and what it costs.
//!
//! - `rita inspect` prints the profile, the policy layers, each plugin's switch, declared cost and
//!   measured time, and the alerts.
//! - `rita inspect --explain <seq>` explains a recorded decision; `--explain <hash>` takes the
//!   `(audit d791bbb)` reference a warning ends with (7 or more hex characters of the record's hash).
//! - `rita inspect --explain -` reads an event (`{"event": "pre_tool", "input": {...}}`) on stdin
//!   and traces how it would be decided, without recording anything.
//! - `rita inspect --explain` answers: which rules never fire, which are always granted, and which
//!   plugins cost something without being used.

use crate::app;
use clap::{Arg, ArgAction, ArgMatches, Command};
use rita_store::AuditQuery;
use serde_json::{json, Value};
use std::io::Read;
use std::time::Duration;

pub fn command() -> Command {
    Command::new("inspect")
        .about("Show what is loaded, what it blocks and what it costs")
        .arg(Arg::new("json").long("json").action(ArgAction::SetTrue))
        .arg(
            Arg::new("explain")
                .long("explain")
                .num_args(0..=1)
                .default_missing_value("self")
                .value_name("SEQ|HASH|-")
                .help("Explain a recorded decision (its number, or the hash a warning names), an event on stdin (-), or the configuration itself"),
        )
}

/// Ask the daemon; with no daemon, answer from this process (external plugins then show as not loaded).
fn from_engine(op: &str, extra: Value, key: &str) -> Result<Value, String> {
    let home = app::home();
    let mut request = extra;
    request["op"] = json!(op);
    if let Some(reply) = app::ask_daemon(&home, &request, Duration::from_secs(10)) {
        return if reply["ok"] == true { Ok(reply[key].clone()) } else { Err(reply["error"].to_string()) };
    }
    let engine = app::engine(home, false, "fallback")?;
    Ok(match op {
        "inspect" => engine.inspect(),
        _ => engine.explain(serde_json::from_value(request["request"].clone()).map_err(|e| e.to_string())?),
    })
}

pub fn run(m: &ArgMatches) -> i32 {
    let report = match from_engine("inspect", json!({}), "inspect") {
        Ok(r) => r,
        Err(e) => return app::fail(e),
    };
    match m.get_one::<String>("explain").map(String::as_str) {
        None => {
            if m.get_flag("json") {
                println!("{report}");
            } else {
                print_report(&report);
            }
            0
        }
        Some("self") => explain_self(&report, m.get_flag("json")),
        Some("-") => explain_event(m.get_flag("json")),
        Some(given) => match record_seq(given) {
            Ok(seq) => explain_record(seq, &report, m.get_flag("json")),
            Err(e) => app::fail(e),
        },
    }
}

fn s(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "-".into(),
        Value::Array(a) => a.iter().map(s).collect::<Vec<_>>().join(","),
        other => other.to_string(),
    }
}

fn print_report(r: &Value) {
    match r["profile"].as_object() {
        Some(p) => println!("profile: {} (chain: {})", s(&p["name"]), s(&p["chain"]).replace(',', " -> ")),
        None => println!("profile: none (core only, zero plugins)"),
    }
    println!("store: {}   answered by: {}", s(&r["store"]), s(&r["via"]));
    if !r["error"].is_null() {
        println!("\nERROR: the profile does not load; tool calls are denied until it is fixed:\n  {}", s(&r["error"]));
    }
    if !r["held"].is_null() && r["error"].is_null() {
        println!("\nNOT APPLIED: the last reload was held back and the last good policy is still enforced:\n  {}", s(&r["held"]));
    }
    if let Some(lines) = r["pending"]["diff"].as_array() {
        println!("\npending policy change {} ({})", s(&r["pending"]["id"]), s(&r["pending"]["status"]));
        lines.iter().for_each(|l| println!("  {}", s(l)));
    }
    println!("\npolicy layers");
    let layers: Vec<Vec<String>> =
        r["layers"].as_array().into_iter().flatten().map(|l| vec![s(&l["layer"]), s(&l["rules"]), s(&l["hash"])]).collect();
    app::table(&["LAYER", "RULES", "HASH"], &layers);
    println!("\nrules");
    let rules: Vec<Vec<String>> = r["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| vec![s(&x["id"]), s(&x["layer"]), s(&x["source"]), s(&x["event"]), s(&x["grant"]), s(&x["fired"])])
        .collect();
    app::table(&["RULE", "LAYER", "SOURCE", "EVENT", "GRANT", "FIRED"], &rules);
    println!("\nplugins");
    let mut plugins: Vec<Vec<String>> = r["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let m = &p["measured"];
            vec![
                s(&p["name"]),
                s(&p["kinds"]),
                s(&p["tier"]),
                s(&p["switch"]),
                if p["required"] == true { "yes".into() } else { "no".into() },
                s(&p["events"]),
                s(&p["declared"]["context_tokens"]),
                s(&m["calls"]),
                format!("{:.3}", m["wall_ms_avg"].as_f64().unwrap_or(0.0)),
                format!("{:.3}", m["wall_ms_max"].as_f64().unwrap_or(0.0)),
                format!("{}/{}", s(&m["timeouts"]), s(&m["errors"])),
                s(&p["state"]),
            ]
        })
        .collect();
    for off in r["off"].as_array().into_iter().flatten() {
        let mut row = vec![s(off), "-".into(), "-".into(), "off".into()];
        row.resize(12, "-".into());
        plugins.push(row);
    }
    if plugins.is_empty() {
        println!("(none)");
    } else {
        app::table(
            &["PLUGIN", "KINDS", "TIER", "SWITCH", "REQ", "EVENTS", "CTX_TOK", "CALLS", "AVG_MS", "MAX_MS", "TIMEOUT/ERR", "STATE"],
            &plugins,
        );
    }
    println!("\ncontext tokens added per session (declared): {}", s(&r["context_tokens"]));
    println!("spend today: ${:.4}   budget per day: {}", r["spend"]["today_usd"].as_f64().unwrap_or(0.0), s(&r["spend"]["budget_usd_per_day"]));
    let alerts = r["alerts"].as_array().cloned().unwrap_or_default();
    if !alerts.is_empty() {
        println!("\nalerts");
        alerts.iter().for_each(|a| println!("  - {}", s(a)));
    }
}

fn explain_self(r: &Value, as_json: bool) -> i32 {
    let rules = r["rules"].as_array().cloned().unwrap_or_default();
    let never: Vec<String> = rules.iter().filter(|x| x["fired"].is_null()).map(|x| s(&x["id"])).collect();
    let always_granted: Vec<String> = rules
        .iter()
        .filter(|x| {
            let f = &x["fired"];
            f["granted"].as_u64().unwrap_or(0) > 0 && f["deny"].is_null() && f["ask"].as_u64().unwrap_or(0) <= f["granted"].as_u64().unwrap_or(0)
        })
        .map(|x| s(&x["id"]))
        .collect();
    let plugins = r["plugins"].as_array().cloned().unwrap_or_default();
    let idle: Vec<String> = plugins
        .iter()
        .filter(|p| p["measured"]["calls"].as_u64() == Some(0) && p["declared"]["context_tokens"].as_u64().unwrap_or(0) > 0)
        .map(|p| s(&p["name"]))
        .collect();
    let slow: Vec<String> = plugins.iter().filter(|p| p["measured"]["over_deadline"] == true).map(|p| s(&p["name"])).collect();
    if as_json {
        println!("{}", json!({"never_fired": never, "always_granted": always_granted, "idle_but_costly": idle, "over_deadline": slow}));
        return 0;
    }
    let show = |title: &str, hint: &str, items: &[String]| {
        println!("{title}: {}", if items.is_empty() { "none".to_string() } else { items.join(", ") });
        if !items.is_empty() {
            println!("  -> {hint}");
        }
    };
    show("rules that have never fired", "candidates to remove, once the record covers enough sessions", &never);
    show("rules that fire and are always granted", "candidates to relax or turn into a script", &always_granted);
    show("plugins that add context tokens but were never called", "candidates to switch off", &idle);
    show("plugins that ran past their declared deadline", "raise the declaration or fix the plugin", &slow);
    0
}

fn explain_event(as_json: bool) -> i32 {
    let mut text = String::new();
    let _ = std::io::stdin().read_to_string(&mut text);
    let mut v: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return app::fail(format!("stdin is not JSON ({e}). Give {{\"event\": \"pre_tool\", \"input\": {{...}}}}.")),
    };
    v["v"] = json!(rita_sdk::PROTOCOL);
    if v.get("session").is_none() {
        v["session"] = json!("explain");
    }
    let trace = match from_engine("explain", json!({"request": v}), "explain") {
        Ok(t) => t,
        Err(e) => return app::fail(e),
    };
    if as_json {
        println!("{trace}");
        return 0;
    }
    for step in trace["steps"].as_array().into_iter().flatten() {
        match s(&step["step"]).as_str() {
            "policy" => println!("policy   {}/{} matched{}", s(&step["layer"]), s(&step["rule"]),
                step["grant"].as_str().map(|g| format!(" (lifted by grant {g:?})")).unwrap_or_default()),
            "plugin" => match step["failure"].as_str() {
                Some(f) => println!("plugin   {} {f}{}", s(&step["plugin"]), if step["required"] == true { " (required: denies)" } else { " (no opinion)" }),
                None => println!("plugin   {} [{}] answered {} in {} us", s(&step["plugin"]), s(&step["switch"]), step["reply"], s(&step["us"])),
            },
            "preflight" => println!("preflight problems: {}", s(&step["problems"])),
            "approval" => {
                let a = &step["approval"];
                let modes: Vec<&str> = a["modes"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let mode = a["mode"].as_str().map(|m| format!(" -> {m}")).unwrap_or_default();
                println!("approval modes {} (from {}){mode}", if modes.is_empty() { "token".into() } else { modes.join(", ") }, s(&a["source"]));
            }
            _ => println!("decision {}", s(&step["decision"])),
        }
    }
    let reason = s(&trace["outcome"]["reason"]);
    if reason != "-" {
        println!("\n{reason}");
    }
    println!("\n(nothing was recorded)");
    0
}

/// The record a `--explain` argument names: a number shorter than a reference is a `seq`; 7 or more hex
/// characters are a hash prefix (an all-digit one that matches no hash is read as a `seq`).
fn record_seq(given: &str) -> Result<u64, String> {
    let hint = "give a record number from `rita audit`, the hash a warning names (`audit d791bbb`), or - for an event on stdin.";
    let hex = given.len() >= rita_store::AUDIT_REF_LEN && given.chars().all(|c| c.is_ascii_hexdigit());
    if !hex {
        return given.parse::<u64>().map_err(|_| format!("--explain {given:?}: {hint}"));
    }
    let store = app::open_store(&app::home())?;
    let found = matching_hashes(&*store, &given.to_ascii_lowercase()).map_err(|e| e.to_string())?;
    match (found.as_slice(), given.parse::<u64>()) {
        ([one], _) => Ok(*one),
        ([], Ok(seq)) => Ok(seq),
        ([], Err(_)) => Err(format!("--explain {given}: no audit record has a hash starting so. {hint}")),
        (many, _) => Err(format!(
            "--explain {given}: {} records have a hash starting so ({}); give more characters.",
            many.len(),
            many.iter().map(u64::to_string).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// Every record whose chain hash starts with `prefix`, read a page at a time.
fn matching_hashes(store: &dyn rita_store::Store, prefix: &str) -> rita_store::Result<Vec<u64>> {
    const PAGE: usize = 5000;
    let (mut after, mut out) = (0u64, Vec::new());
    loop {
        let page = store.audit_query(&AuditQuery { after_seq: after, limit: PAGE, ..AuditQuery::default() })?;
        out.extend(page.iter().filter(|r| r.hash.starts_with(prefix)).map(|r| r.seq));
        match page.last() {
            Some(r) if page.len() == PAGE => after = r.seq,
            _ => return Ok(out),
        }
    }
}

fn explain_record(seq: u64, report: &Value, as_json: bool) -> i32 {
    let store = match app::open_store(&app::home()) {
        Ok(st) => st,
        Err(e) => return app::fail(e),
    };
    let found = store.audit_query(&AuditQuery { after_seq: seq.saturating_sub(1), limit: 1, ..AuditQuery::default() });
    let Some(r) = found.ok().and_then(|mut v| v.pop()).filter(|r| r.seq == seq) else {
        return app::fail(format!("no audit record {seq}."));
    };
    if as_json {
        println!("{}", json!(r));
        return 0;
    }
    let b = &r.body;
    println!("record {seq} at {}: {} on {}{}", rita_core::util::iso(b.ts_ms), b.decision, b.event,
        if b.tool.is_empty() { String::new() } else { format!(" ({})", b.tool) });
    let by = match (b.plugin.is_empty(), b.layer.is_empty()) {
        (false, _) => format!("the plugin {:?}", b.plugin),
        (true, false) => format!("the {} policy layer", b.layer),
        (true, true) => "nothing objected".to_string(),
    };
    println!("decided by: {by}{}", if b.rule.is_empty() { String::new() } else { format!(", rule {:?}", b.rule) });
    if !b.reason.is_empty() {
        println!("because: {}", b.reason);
    }
    if let Some(a) = serde_json::from_str::<Value>(&b.detail).ok().map(|d| d["approval"].clone()).filter(|a| !a.is_null()) {
        let modes: Vec<&str> = a["modes"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        println!("approval: {} may answer (from {}){}", modes.join(", "), s(&a["source"]),
            a["mode"].as_str().map(|m| format!("; answered by {m}")).unwrap_or_default());
    }
    match b.decision.as_str() {
        "ask" => println!("exit: the operator runs `rita grant list` and approves the grant {:?}.", b.grant),
        "granted" => println!("the rule matched and the active grant {:?} let the call through.", b.grant),
        _ => {}
    }
    if let Some(rule) = report["rules"].as_array().into_iter().flatten().find(|x| x["id"] == b.rule.as_str()) {
        println!("rule today: layer {}, source {}, hash {}", s(&rule["layer"]), s(&rule["source"]), s(&rule["hash"]));
    }
    println!("input hash: {}   session: {}   detail: {}", b.input_hash, b.session, b.detail);
    0
}
