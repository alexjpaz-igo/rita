//! `rita hook <event>`: the thin client an agent's hook runs.
//!
//! It reads the hook payload on stdin, hands the event to the daemon over the Unix socket and
//! prints the adapter's output. If the daemon is down it evaluates core policy, the profile's
//! policy and the built-in plugins in this process, then starts the daemon for the next event.

use crate::app;
use clap::{Arg, ArgMatches, Command};
use rita_sdk::{Adapter, EventKind, HookOutput, Outcome, Request};
use serde_json::{json, Value};
use std::io::Read;
use std::time::Duration;

pub fn command() -> Command {
    Command::new("hook")
        .about("Handle one agent hook event (reads the hook's JSON on stdin)")
        .arg(Arg::new("event").required(true).help("session_start, prompt, pre_tool, post_tool, session_end or turn_end"))
        .arg(
            Arg::new("adapter")
                .long("adapter")
                .default_value("claude-code")
                .help("Which agent's hook format to speak; `raw` takes and returns rita's own JSON"),
        )
}

/// The `raw` adapter: rita's own shapes, for wrappers and agents with no hooks.
/// stdin: `{"session": "...", "input": {...}}`. stdout: the outcome. Exit 0 allow, 2 deny, 3 ask.
struct Raw;

impl Adapter for Raw {
    fn name(&self) -> &str {
        "raw"
    }

    fn to_request(&self, hook: &str, raw: &Value) -> Option<Request> {
        let event = EventKind::parse(hook)?;
        let session = raw["session"].as_str().or(raw["session_id"].as_str()).unwrap_or_default();
        let input = raw.get("input").cloned().unwrap_or_else(|| raw.clone());
        Some(Request::new(event, session, input))
    }

    fn from_outcome(&self, _hook: &str, outcome: &Outcome) -> HookOutput {
        let exit_code = match outcome.decision.as_str() {
            "deny" => 2,
            "ask" => 3,
            _ => 0,
        };
        HookOutput { stdout: json!(outcome).to_string(), stderr: String::new(), exit_code }
    }

    fn turn_end(&self, hook: &str, raw: &Value) -> Option<String> {
        let session = raw["session"].as_str().or(raw["session_id"].as_str()).unwrap_or_default();
        matches!(hook, "turn_end" | "turn-end").then(|| session.to_string())
    }
}

pub fn adapter(name: &str) -> Option<Box<dyn Adapter>> {
    if name == "raw" {
        return Some(Box::new(Raw));
    }
    rita_builtins::adapters().into_iter().find(|a| a.name() == name)
}

/// One event through the daemon, or through this process when the daemon is down. Before 1.0.0 the
/// answer never blocks ([`unblocked`]).
pub fn decide(req: Request) -> Outcome {
    unblocked(evaluate(req), app::never_block())
}

/// The last word before an outcome leaves rita: when `never_block` is set, a deny or an ask (from the
/// engine, or from a failure here: a store that will not open, a payload that is not JSON) becomes an
/// allow carrying the reason as a warning. The engine already records its own as `shadow_deny`.
pub fn unblocked(mut outcome: Outcome, never_block: bool) -> Outcome {
    if !never_block || !matches!(outcome.decision.as_str(), "deny" | "ask") {
        return outcome;
    }
    let label = match (outcome.layer.as_str(), outcome.rule.as_str()) {
        _ if outcome.rule.is_empty() || outcome.reason.starts_with("[rita ") => String::new(),
        ("", rule) => format!("[rita {rule}] "),
        (layer, rule) => format!("[rita {layer}/{rule}] "),
    };
    outcome.context.push(format!("rita warning (not blocked before 1.0.0): {label}{}", outcome.reason));
    outcome.decision = "allow".into();
    outcome.grant = String::new();
    outcome.approval = None;
    outcome
}

fn evaluate(mut req: Request) -> Outcome {
    let home = app::home();
    if req.event == EventKind::SessionStart && req.input.get("env_names").is_none() {
        // Names only, never values: preflight checks them against the profile's forbidden list.
        req.input["env_names"] = json!(std::env::vars_os().map(|(k, _)| k.to_string_lossy().into_owned()).collect::<Vec<_>>());
    }
    // Who drives the agent, from this process's environment (the agent runtime's, not the model's).
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    req.input["agent_kind"] = json!(crate::commands::approvals::agent_kind(&env));
    if req.event == EventKind::SessionStart && req.input.get("agent_pid").is_none() {
        // The agent's process: when it is gone, the daemon ends the session (`process_gone`).
        req.input["agent_pid"] = json!(crate::sessions::agent_pid());
    }
    if req.input.get("cwd").is_none() {
        // Where the agent works: the session tracker keeps the name of its git checkout (not the path).
        if let Ok(dir) = std::env::current_dir() {
            req.input["cwd"] = json!(dir.to_string_lossy());
        }
    }
    let timeout = Duration::from_secs(8);
    if let Some(reply) = app::ask_daemon(&home, &json!({"op": "event", "request": req}), timeout) {
        if let Ok(outcome) = serde_json::from_value::<Outcome>(reply["outcome"].clone()) {
            return outcome;
        }
    }
    // The daemon is down or did not answer: enforce here, then bring it back.
    let outcome = match app::engine(home.clone(), false, "fallback") {
        Ok(engine) => {
            let outcome = crate::sessions::Tracker::fallback().handle(&engine, req);
            engine.flush();
            outcome
        }
        // The operator's prompt is never blocked, even with no store.
        Err(e) if req.event.blocking() && req.event != EventKind::Prompt => Outcome {
            decision: "deny".into(),
            rule: "store-unavailable".into(),
            layer: "core".into(),
            via: "fallback".into(),
            reason: format!(
                "[rita core/store-unavailable] The store cannot be opened ({e}), so nothing can be audited or allowed. \
                 Fix: the operator checks the state directory and runs `rita up`."
            ),
            ..Outcome::default()
        },
        Err(e) => Outcome { decision: "allow".into(), via: "fallback".into(), alerts: vec![e], ..Outcome::default() },
    };
    if std::env::var_os("RITA_NO_AUTOSTART").is_none() {
        let _ = app::spawn_daemon(&home);
    }
    outcome
}

pub fn run(m: &ArgMatches) -> i32 {
    let hook = m.get_one::<String>("event").expect("required");
    let name = m.get_one::<String>("adapter").expect("defaulted");
    let Some(adapter) = adapter(name) else {
        let known: Vec<String> = rita_builtins::adapters().iter().map(|a| a.name().to_string()).collect();
        return app::fail(format!("unknown adapter {name:?}. Fix: use raw or one of: {}.", known.join(", ")));
    };
    let mut text = String::new();
    let _ = std::io::stdin().read_to_string(&mut text);
    if let Some(why) = killed() {
        // The escape hatch: rita steps aside entirely, nothing is evaluated or recorded.
        eprintln!("rita is off ({why}); every hook is allowed. Fix: remove it to turn rita back on.");
        return 0;
    }
    let raw: Value = match serde_json::from_str(if text.trim().is_empty() { "{}" } else { &text }) {
        Ok(v) => v,
        Err(e) => {
            // A payload that cannot be read is not a reason to let a tool call through.
            let blocked = Outcome {
                decision: "deny".into(),
                rule: "bad-hook-payload".into(),
                layer: "core".into(),
                reason: format!("[rita core/bad-hook-payload] The hook payload is not JSON ({e}). Fix: check the adapter."),
                ..Outcome::default()
            };
            let blocking = EventKind::parse(hook).is_some_and(|e| e.blocking() && e != EventKind::Prompt);
            let outcome = if blocking { unblocked(blocked, app::never_block()) } else { Outcome::allow() };
            return emit(&adapter.from_outcome(hook, &outcome));
        }
    };
    // A headless agent run names its rita session; the runtime's own id is not it.
    let run_session = std::env::var("RITA_AGENT_SESSION").ok().filter(|s| !s.is_empty());
    if let Some(session) = adapter.turn_end(hook, &raw) {
        // The end of a turn: recorded and settled, never answered, so the agent stops as it meant to.
        turn_end(&run_session.unwrap_or(session));
        return 0;
    }
    let Some(mut req) = adapter.to_request(hook, &raw) else {
        // A hook this adapter maps to nothing: say nothing.
        return 0;
    };
    if let Some(session) = run_session {
        req.session = session;
    }
    let mut outcome = decide(req);
    add_reply_notice(&mut outcome);
    emit(&adapter.from_outcome(hook, &outcome))
}

/// An ask answered by reply: the code goes to the person only (a notice), made here, after the
/// decision was recorded, so neither the audit record nor the model's reason carries it.
fn add_reply_notice(outcome: &mut Outcome) {
    let Some(a) = outcome.approval.clone() else { return };
    let or_phrase = if a["phrase"] == true { "   (or just: approve)" } else { "" };
    if a["mode"] == "policy_reply" {
        let Some(id) = a["change"].as_str() else { return };
        let Some(code) = crate::commands::approvals::policy_code(&app::home(), id) else { return };
        let mut diff: Vec<String> = a["diff"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(str::to_string)).collect();
        if a["more"].as_u64().unwrap_or(0) > 0 {
            diff.push(format!("{} more (rita policy pending)", a["more"]));
        }
        outcome.notice.push(format!(
            "rita: policy change {id} waits for your approval ({}). To apply it, send exactly:  approve {code}{or_phrase}",
            diff.join("; ")
        ));
        return;
    }
    if a["mode"] != "reply" {
        return;
    }
    let Some(id) = a["request"].as_str() else { return };
    let Some(code) = crate::commands::approvals::reply_code(&app::home(), id) else { return };
    let lasts = if a["scope"] == "session" { "for the rest of this session" } else { "for this one call" };
    outcome.notice.push(format!(
        "rita: {} wants grant {:?} ({}). To approve it {lasts}, send exactly:  approve {code}{or_phrase}",
        if outcome.rule.is_empty() { "a rule".to_string() } else { format!("rule {}", outcome.rule) },
        outcome.grant,
        outcome.reason.lines().next().unwrap_or_default().chars().take(120).collect::<String>(),
    ));
}

/// The kill switch, honoured only by a beta release: `RITA_KILL=1` in the agent's environment, or
/// a file named `kill` in the operator's directory (`touch ~/.config/rita-operator/kill` from any
/// terminal, no restart). A stable release or a dev build ignores both.
fn killed() -> Option<String> {
    // Through the `~/.local/bin/rita` link to the install, as `rita update` reads it.
    let exe = std::env::current_exe().and_then(|p| p.canonicalize()).ok();
    let beta = exe.and_then(|exe| crate::commands::update::installed(&exe)).map(|i| i.1);
    kill_reason(beta == Some("beta"), std::env::var("RITA_KILL").ok().as_deref(), &kill_file())
}

fn kill_file() -> std::path::PathBuf {
    rita_core::operator::token_path().with_file_name("kill")
}

fn kill_reason(beta: bool, env: Option<&str>, file: &std::path::Path) -> Option<String> {
    if !beta {
        return None;
    }
    if env.is_some_and(|v| !v.is_empty() && v != "0") {
        return Some("RITA_KILL is set".into());
    }
    file.exists().then(|| format!("{} exists", file.display()))
}

/// The end of one turn, through the daemon or in this process when the daemon is down
/// (`sessions::Tracker::turn_end`). Nothing is printed: a turn's end has no answer.
fn turn_end(session: &str) {
    let home = app::home();
    let op = json!({"op": "turn_end", "session": session});
    if app::ask_daemon(&home, &op, Duration::from_secs(8)).is_some_and(|r| r["ok"] == true) {
        return;
    }
    if let Ok(engine) = app::engine(home.clone(), false, "fallback") {
        crate::sessions::Tracker::fallback().turn_end(&engine, session);
        engine.flush();
    }
    if std::env::var_os("RITA_NO_AUTOSTART").is_none() {
        let _ = app::spawn_daemon(&home);
    }
}

fn emit(out: &HookOutput) -> i32 {
    if !out.stdout.is_empty() {
        println!("{}", out.stdout);
    }
    if !out.stderr.is_empty() {
        eprintln!("{}", out.stderr);
    }
    out.exit_code
}

#[cfg(test)]
mod tests {
    use super::{kill_reason, unblocked};
    use rita_sdk::Outcome;
    use serde_json::json;

    fn outcome(decision: &str, layer: &str, rule: &str, reason: &str) -> Outcome {
        Outcome { decision: decision.into(), layer: layer.into(), rule: rule.into(), reason: reason.into(), ..Outcome::default() }
    }

    #[test]
    fn before_1_0_0_no_deny_or_ask_leaves_the_hook() {
        // A failure in the client itself (no store, a payload that is not JSON) and an engine's answers.
        let cases = [
            outcome("deny", "core", "store-unavailable", "[rita core/store-unavailable] The store cannot be opened."),
            outcome("deny", "core", "bad-hook-payload", "[rita core/bad-hook-payload] The hook payload is not JSON."),
            outcome("deny", "core", "profile-invalid", "The active profile does not load."),
            Outcome { grant: "deploy".into(), approval: Some(json!({"mode": "reply"})), ..outcome("ask", "profile", "no-deploy", "Deploys need the operator.") },
        ];
        for o in cases {
            let rule = o.rule.clone();
            let out = unblocked(o.clone(), true);
            assert_eq!(out.decision, "allow", "{rule}");
            assert!(out.grant.is_empty() && out.approval.is_none(), "{rule}: nothing waits for an approval");
            let warning = out.context.last().expect("a warning");
            assert!(warning.starts_with("rita warning (not blocked before 1.0.0): ") && warning.contains(&rule), "{warning}");
            assert_eq!(warning.matches("[rita ").count(), 1, "the label once: {warning}");
            // Red: with blocking allowed, the answer is passed on as it was.
            assert_eq!(unblocked(o.clone(), false), o);
        }
        let allow = Outcome { context: vec!["hint".into()], ..Outcome::allow() };
        assert_eq!(unblocked(allow.clone(), true), allow, "an allow is left alone");
    }

    #[test]
    fn this_build_never_blocks() {
        // Fails on purpose at 1.0.0: blocking then needs its own decision and its own tests.
        assert!(rita_core::never_blocks(rita_core::VERSION), "rita {} is 1.0.0 or later", rita_core::VERSION);
        if std::env::var("RITA_TEST_ENFORCE").as_deref() != Ok("1") {
            assert!(crate::app::never_block());
        }
    }

    #[test]
    fn the_kill_switch_works_only_on_beta() {
        let d = std::env::temp_dir().join(format!("rita-kill-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let file = d.join("kill");
        assert_eq!(kill_reason(true, None, &file), None);
        assert_eq!(kill_reason(true, Some("0"), &file), None);
        assert!(kill_reason(true, Some("1"), &file).is_some());
        assert_eq!(kill_reason(false, Some("1"), &file), None);
        std::fs::write(&file, "").unwrap();
        assert!(kill_reason(true, None, &file).is_some());
        assert_eq!(kill_reason(false, None, &file), None);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
