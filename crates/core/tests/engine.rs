//! The core loop, tested through the public API with a real SQLite store. Every guard here is
//! seen red: each test that expects a deny also shows the neighbouring allow.

use rita_core::grants::{self, Scope};
use rita_core::host::Builtin;
use rita_core::{Engine, Home, Options};
use rita_sdk::{decision_v1, EventKind, Handlers, Outcome, Reply, Request};
use rita_store::sqlite::SqliteStore;
use rita_store::{AuditQuery, AuditRecord, NewAudit, Store};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rita-engine-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Fixture { dir }
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn profile(&self, body: &str) {
        self.write("profiles/test/profile.toml", &format!("[profile]\nname = \"test\"\n{body}"));
    }

    fn engine_with(&self, builtins: Vec<Builtin>, store: Arc<dyn Store>, profile: Option<&str>) -> Engine {
        let opts = Options {
            profile: Some(profile.unwrap_or("none").to_string()),
            external: true,
            via: "daemon",
            never_block: false,
        };
        Engine::new(Home::at(&self.dir), store, builtins, opts)
    }

    /// An engine as the binary builds one before 1.0.0: nothing it decides blocks.
    fn never_blocking(&self, builtins: Vec<Builtin>, profile: Option<&str>) -> Engine {
        let store = Arc::new(SqliteStore::open(&self.dir.join("state/rita.db")).unwrap());
        let opts = Options {
            profile: Some(profile.unwrap_or("none").to_string()),
            external: true,
            via: "daemon",
            never_block: true,
        };
        Engine::new(Home::at(&self.dir), store, builtins, opts)
    }

    fn engine(&self, builtins: Vec<Builtin>, profile: Option<&str>) -> Engine {
        self.engine_with(builtins, Arc::new(SqliteStore::open(&self.dir.join("state/rita.db")).unwrap()), profile)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn bash(cmd: &str) -> Request {
    Request::new(EventKind::PreTool, "s1", json!({"tool_name": "Bash", "tool_input": {"command": cmd}, "cwd": "/work"}))
}

fn prompt(text: &str) -> Request {
    Request::new(EventKind::Prompt, "s1", json!({"prompt": text}))
}

fn audit(e: &Engine) -> Vec<AuditRecord> {
    e.store.audit_query(&AuditQuery::default()).unwrap()
}

fn builtin(name: &str, kinds: &str, events: &str, required: bool, plugin: Handlers) -> Builtin {
    let manifest = format!(
        "[plugin]\nname = {name:?}\nkinds = [{kinds}]\nprotocol = 1\nrequired = {required}\n[run]\ntier = \"builtin\"\n\
         [capabilities]\nevents = [{events}]\n"
    );
    Builtin { manifest: Box::leak(manifest.into_boxed_str()), plugin: Arc::new(plugin) }
}

fn word_guard(name: &str, word: &'static str) -> Builtin {
    let mut p = Handlers::new(name);
    p.on(EventKind::PreTool, move |req, _| {
        if req.command().contains(word) {
            return Reply::deny(format!("the command contains {word}")).rule("no-word").fix("leave the word out.");
        }
        Reply::none()
    });
    builtin(name, "\"guard\"", "\"pre_tool\"", false, p)
}

/// Every core rule switched on, as the `secure` profile does. Core rules are opt-in until v1.0.0.
const CORE_ON: &str = "[switches]\nno-rm-rf-root-or-home = \"enforce\"\nno-self-grant = \"enforce\"\n\
                       no-hook-forgery = \"enforce\"\nno-state-tamper = \"enforce\"\n";

const GRANT_POLICY: &str = r#"{"rules":[{"id":"no-deploy","tool":"^Bash$","field":"command","pattern":"\\bdeploy\\b",
  "decision":"deny","grant":"deploy","reason":"Deploys need the operator."}]}"#;

#[test]
fn core_rules_are_opt_in() {
    let f = Fixture::new();
    // No profile, or a profile that does not switch them on: core rules are off, with an alert.
    let e = f.engine(vec![], None);
    assert_eq!(e.handle(bash("rm -rf /")).decision, "allow");
    let start = e.handle(Request::new(EventKind::SessionStart, "s1", json!({})));
    assert!(
        start.alerts.iter().any(|a| a.contains("no-rm-rf-root-or-home") && a.contains("secure")),
        "{:?}",
        start.alerts
    );
    // Off said out loud: no alert.
    f.profile("[switches]\nno-rm-rf-root-or-home = \"off\"\nno-self-grant = \"off\"\nno-hook-forgery = \"off\"\nno-state-tamper = \"off\"\n");
    let e = f.engine(vec![], Some("test"));
    assert!(e.handle(Request::new(EventKind::SessionStart, "s1", json!({}))).alerts.is_empty());
    assert_eq!(e.handle(bash("cat ~/.config/rita-operator/operator.token")).decision, "allow");
    // Shadow: recorded at the core layer, not applied.
    f.profile("[switches]\nno-rm-rf-root-or-home = \"shadow\"\nno-state-tamper = \"shadow\"\n");
    let store: Arc<dyn Store> = Arc::new(SqliteStore::memory().unwrap());
    let e = f.engine_with(vec![], store, Some("test"));
    let state_dir = f.dir.join("state").display().to_string();
    for cmd in ["rm -rf /".to_string(), format!("ls {state_dir}")] {
        assert_eq!(e.handle(bash(&cmd)).decision, "allow", "{cmd}");
    }
    let shadowed: Vec<_> = audit(&e)
        .into_iter()
        .filter(|r| r.body.decision == "shadow_deny")
        .map(|r| (r.body.layer, r.body.rule))
        .collect();
    assert_eq!(
        shadowed,
        [("core".to_string(), "no-rm-rf-root-or-home".to_string()), ("core".into(), "no-state-tamper".into())]
    );
    // Enforced: denied, and the real-path check stops what the patterns do not name.
    f.profile(CORE_ON);
    let e = f.engine(vec![], Some("test"));
    assert_eq!(e.handle(bash(&format!("ls {state_dir}"))).rule, "no-state-tamper");
}

#[test]
fn core_policy_denies_when_enforced_and_everything_is_audited() {
    let f = Fixture::new();
    f.profile(CORE_ON);
    let e = f.engine(vec![], Some("test"));
    let allowed = e.handle(bash("ls -la"));
    assert_eq!(allowed.decision, "allow");
    let denied = e.handle(bash("rm -rf /"));
    assert_eq!(
        (denied.decision.as_str(), denied.layer.as_str(), denied.rule.as_str()),
        ("deny", "core", "no-rm-rf-root-or-home")
    );
    assert!(denied.reason.contains("Fix:"), "a deny names a working fix: {}", denied.reason);
    assert_eq!(e.handle(prompt("hello")).decision, "allow");

    let rows = audit(&e);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].seq, denied.audit_seq.unwrap());
    assert_eq!(rows[1].body.decision, "deny");
    assert_eq!(rita_store::verify_chain(&rows), Ok(()));
    // Inputs are hashed, never stored.
    assert!(!serde_json::to_string(&rows).unwrap().contains("rm -rf"));
    assert_eq!(rows[1].body.input_hash.len(), 64);
}

#[test]
fn a_rule_naming_a_grant_asks_then_allows_then_expires() {
    let f = Fixture::new();
    f.write("profiles/test/policy/deploy.json", GRANT_POLICY);
    f.profile("[policy]\nfiles = [\"policy/deploy.json\"]\n");
    let e = f.engine(vec![], Some("test"));

    let ask = e.handle(bash("make deploy"));
    assert_eq!((ask.decision.as_str(), ask.grant.as_str(), ask.layer.as_str()), ("ask", "deploy", "profile"));
    let pending = e.store.grant_list(Some("pending")).unwrap();
    assert_eq!(pending.len(), 1);
    assert!(ask.reason.contains(&pending[0].id), "the ask names the request: {}", ask.reason);
    // Asking again does not open a second request.
    e.handle(bash("make deploy"));
    assert_eq!(e.store.grant_list(Some("pending")).unwrap().len(), 1);

    let signer = e.signer().unwrap();
    let now = rita_core::util::now_ms();
    grants::approve(&*e.store, &signer, &pending[0].id, Some(Scope::For(150)), "operator", now).unwrap();
    let granted = e.handle(bash("make deploy"));
    assert_eq!((granted.decision.as_str(), granted.grant.as_str()), ("allow", "deploy"));
    assert_eq!(audit(&e).last().unwrap().body.decision, "granted");

    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(e.handle(bash("make deploy")).decision, "ask", "an expired grant no longer counts");
}

#[test]
fn a_grant_never_lifts_a_hard_deny_and_session_end_drops_session_grants() {
    let f = Fixture::new();
    f.write("profiles/test/policy/deploy.json", GRANT_POLICY);
    f.profile(&format!("{CORE_ON}[policy]\nfiles = [\"policy/deploy.json\"]\n"));
    let e = f.engine(vec![], Some("test"));
    e.handle(bash("make deploy"));
    let id = e.store.grant_list(Some("pending")).unwrap()[0].id.clone();
    grants::approve(&*e.store, &e.signer().unwrap(), &id, None, "operator", rita_core::util::now_ms()).unwrap();
    assert_eq!(e.handle(bash("make deploy")).decision, "allow");
    let both = e.handle(bash("make deploy && rm -rf /"));
    assert_eq!((both.decision.as_str(), both.layer.as_str()), ("deny", "core"));
    e.handle(Request::new(EventKind::SessionEnd, "s1", json!({})));
    assert_eq!(e.handle(bash("make deploy")).decision, "ask");
}

#[test]
fn profile_cannot_loosen_core_and_an_invalid_profile_fails_closed() {
    let f = Fixture::new();
    f.write(
        "profiles/test/policy/loosen.json",
        r#"{"rules":[{"id":"no-rm-rf-root-or-home","tool":"^Never$","decision":"deny","grant":"easy"}]}"#,
    );
    f.profile(&format!("{CORE_ON}[policy]\nfiles = [\"policy/loosen.json\"]\n"));
    let e = f.engine(vec![], Some("test"));
    let out = e.handle(bash("rm -rf /"));
    assert_eq!(out.decision, "deny");
    // The broken profile is named, with its exit, and even harmless calls wait for the fix.
    let ls = e.handle(bash("ls"));
    assert_eq!((ls.decision.as_str(), ls.rule.as_str()), ("deny", "profile-invalid"));
    assert!(ls.reason.contains("cannot redefine") && ls.reason.contains("rita profile show"), "{}", ls.reason);
    // The operator's prompt is never stopped: the denial reaches the agent as a warning.
    let prompt = e.handle(Request::new(EventKind::Prompt, "s1", json!({"prompt": "fix the profile"})));
    assert_eq!(prompt.decision, "allow");
    assert!(
        prompt.context.iter().any(|c| c.contains("profile-invalid") && c.contains("not blocked")),
        "{:?}",
        prompt.context
    );
    // Session events pass with an alert.
    let start = e.handle(Request::new(EventKind::SessionStart, "s1", json!({})));
    assert_eq!(start.decision, "allow");
    assert!(start.alerts.iter().any(|a| a.contains("invalid")));

    let allow = r#"{"rules":[{"id":"yes","tool":"^Bash$","decision":"allow"}]}"#;
    f.write("profiles/test/policy/loosen.json", allow);
    e.reload();
    assert!(e.handle(bash("ls")).reason.contains("deny-only"));
}

#[test]
fn plugin_guard_denies_only_when_enforced() {
    let f = Fixture::new();
    f.profile("[plugins]\nenable = [\"words\", \"quiet\", \"unswitched\"]\n[switches]\nwords = \"enforce\"\nquiet = \"shadow\"\n");
    let e = f.engine(
        vec![word_guard("words", "zebra"), word_guard("quiet", "llama"), word_guard("unswitched", "ls")],
        Some("test"),
    );
    let denied = e.handle(bash("echo zebra"));
    assert_eq!((denied.decision.as_str(), denied.plugin.as_str(), denied.rule.as_str()), ("deny", "words", "no-word"));
    assert!(
        denied.reason.contains("[rita plugin:words/no-word]") && denied.reason.contains("Fix: leave the word out.")
    );
    // Shadow: recorded, not applied.
    assert_eq!(e.handle(bash("echo llama")).decision, "allow");
    let rows = audit(&e);
    assert!(rows.iter().any(|r| r.body.decision == "shadow_deny" && r.body.plugin == "quiet"));
    // A missing switch means off, with an alert.
    assert_eq!(e.handle(bash("ls")).decision, "allow");
    let l = e.loaded();
    assert_eq!(l.off, ["unswitched"]);
    assert!(l.alerts.iter().any(|a| a.contains("unswitched") && a.contains("no switch")), "{:?}", l.alerts);
}

#[test]
fn warn_only_profile_records_and_warns_but_never_blocks() {
    let f = Fixture::new();
    f.write("profiles/test/policy/deploy.json", GRANT_POLICY);
    let body = format!(
        "[plugins]\nenable = [\"words\"]\n{CORE_ON}words = \"enforce\"\nenforcement = \"shadow\"\n\
         [policy]\nfiles = [\"policy/deploy.json\"]\n"
    );
    f.profile(&body);
    let e = f.engine(vec![word_guard("words", "zebra")], Some("test"));

    // A core hard deny, a profile rule that names a grant, and an enforced plugin guard: each is allowed,
    // with a warning that names the rule and its fix.
    let core = e.handle(bash("rm -rf /"));
    assert_eq!(core.decision, "allow");
    assert!(
        core.context.iter().any(|c| c.contains("not blocked") && c.contains("[rita core/no-rm-rf-root-or-home]")),
        "{:?}",
        core.context
    );
    let ask = e.handle(bash("make deploy"));
    assert_eq!(ask.decision, "allow");
    assert!(ask.context.iter().any(|c| c.contains("[rita profile/no-deploy] Deploys need the operator.")));
    assert!(e.store.grant_list(Some("pending")).unwrap().is_empty(), "warn-only asks for no grant");
    let plugin = e.handle(bash("echo zebra"));
    assert_eq!(plugin.decision, "allow");
    assert!(plugin
        .context
        .iter()
        .any(|c| c.contains("[rita plugin:words/no-word]") && c.contains("Fix: leave the word out.")));

    // Nothing to warn about: no warning.
    assert!(e.handle(bash("ls")).context.iter().all(|c| !c.contains("rita warning")));

    let rows = audit(&e);
    let shadowed: Vec<_> =
        rows.iter().filter(|r| r.body.decision == "shadow_deny").map(|r| r.body.rule.as_str()).collect();
    assert_eq!(shadowed, ["no-rm-rf-root-or-home", "no-deploy", "no-word"]);
    assert!(rows.iter().all(|r| r.body.decision != "deny" && r.body.decision != "ask"));

    // The same profile without the switch enforces, as before.
    f.profile(&body.replace("enforcement = \"shadow\"\n", ""));
    let strict = f.engine(vec![word_guard("words", "zebra")], Some("test"));
    assert_eq!(strict.handle(bash("rm -rf /")).decision, "deny");
    assert_eq!(strict.handle(bash("make deploy")).decision, "ask");
    assert_eq!(strict.handle(bash("echo zebra")).decision, "deny");
}

/// Each warning ends with its own audit row's short hash, so a report can cite the record
/// (`rita inspect --explain <hash>`). Red: before this, the line was built with no reference.
#[test]
fn warn_only_warnings_name_their_audit_row() {
    let f = Fixture::new();
    let body = format!("[plugins]\nenable = [\"words\"]\n{CORE_ON}words = \"enforce\"\nenforcement = \"shadow\"\n");
    f.profile(&body);
    let e = f.engine(vec![word_guard("words", "zebra")], Some("test"));

    // Two warnings in one call: each names its own row, not the other's.
    let out = e.handle(bash("rm -rf / zebra"));
    let rows = audit(&e);
    let warnings: Vec<_> = out.context.iter().filter(|c| c.contains("rita warning")).collect();
    assert_eq!(warnings.len(), 2, "{:?}", out.context);
    for rule in ["no-rm-rf-root-or-home", "no-word"] {
        let row = rows.iter().find(|r| r.body.decision == "shadow_deny" && r.body.rule == rule).unwrap();
        let short = rita_store::audit_ref(&row.hash);
        assert_eq!(short.len(), 7);
        let line = warnings.iter().find(|c| c.contains(&format!("/{rule}]"))).unwrap();
        assert!(line.ends_with(&format!(" (audit {short})")), "{line}");
    }

    // A prompt's warning carries it too (a profile that does not load warns on every event).
    let g = Fixture::new();
    g.write(
        "profiles/test/policy/loosen.json",
        r#"{"rules":[{"id":"no-rm-rf-root-or-home","tool":"^Never$","decision":"deny"}]}"#,
    );
    g.profile(&format!("{CORE_ON}[policy]\nfiles = [\"policy/loosen.json\"]\n"));
    let invalid = g.never_blocking(vec![], Some("test"));
    let said = invalid.handle(prompt("fix the profile"));
    let row = audit(&invalid).into_iter().rev().find(|r| r.body.decision == "shadow_deny").unwrap();
    assert_eq!(row.body.event, "prompt");
    let reference = format!(" (audit {})", rita_store::audit_ref(&row.hash));
    assert!(said.context.iter().any(|c| c.contains("rita warning") && c.ends_with(&reference)), "{:?}", said.context);

    // A dry run records nothing, so it names nothing.
    let dry = e.explain(bash("echo zebra"));
    let lines = dry["outcome"]["context"].as_array().unwrap();
    assert!(lines.iter().any(|c| c.as_str().unwrap().contains("rita warning")));
    assert!(lines.iter().all(|c| !c.as_str().unwrap().contains("(audit ")), "{lines:?}");

    // A row that cannot be written keeps its warning, without a reference.
    let store = Arc::new(FailingAudit { inner: SqliteStore::memory().unwrap(), fail: AtomicBool::new(true) });
    let failing = f.engine_with(vec![word_guard("words", "zebra")], store, Some("test"));
    let lost = failing.handle(bash("echo zebra"));
    assert!(
        lost.context.iter().any(|c| c.contains("[rita plugin:words/no-word]") && !c.contains("(audit ")),
        "{:?}",
        lost.context
    );
}

/// Answers every grant on its own, as the `auto` approval mode does.
struct AutoAsker;
impl rita_core::Asker for AutoAsker {
    fn ask(&self, _: &Engine, _: &Request, _: &str, _: &str, _: &str, dry: bool) -> rita_core::Answer {
        assert!(dry, "warn-only asks the approval mode dry");
        rita_core::Answer::Allow(json!({"mode": "auto"}))
    }
}

#[test]
fn warn_only_says_nothing_about_a_stop_the_approval_mode_or_a_grant_lifts() {
    let f = Fixture::new();
    f.write("profiles/test/policy/deploy.json", GRANT_POLICY);
    f.profile(&format!("{CORE_ON}enforcement = \"shadow\"\n[policy]\nfiles = [\"policy/deploy.json\"]\n"));

    // An approval mode that answers on its own: allowed, and no warning that it needs the operator.
    let mut e = f.engine(vec![], Some("test"));
    e.asker = Some(Box::new(AutoAsker));
    let auto = e.handle(bash("make deploy"));
    assert_eq!(auto.decision, "allow");
    assert!(auto.context.iter().all(|c| !c.contains("rita warning")), "{:?}", auto.context);
    // A hard deny still warns: no mode lifts it.
    assert!(e.handle(bash("rm -rf /")).context.iter().any(|c| c.contains("rita warning")));
    assert!(e.store.grant_list(Some("pending")).unwrap().is_empty(), "the dry ask opens no request");

    // Without an asker the grant would still be needed: a warning.
    let e = f.engine(vec![], Some("test"));
    assert!(e.handle(bash("make deploy")).context.iter().any(|c| c.contains("[rita profile/no-deploy]")));
}

#[test]
fn required_plugin_crash_denies_and_optional_crash_is_no_opinion() {
    let crashing = |name: &str, required: bool| {
        let mut p = Handlers::new(name);
        p.on(EventKind::PreTool, |_, _| panic!("seeded crash"));
        builtin(name, "\"guard\"", "\"pre_tool\"", required, p)
    };
    let f = Fixture::new();
    f.profile("[plugins]\nenable = [\"flaky\"]\n[switches]\nflaky = \"enforce\"\n");
    let optional = f.engine(vec![crashing("flaky", false)], Some("test"));
    assert_eq!(optional.handle(bash("ls")).decision, "allow");
    assert!(audit(&optional).last().unwrap().body.detail.contains("flaky crashed"));

    let g = Fixture::new();
    g.profile("[plugins]\nenable = [\"flaky\"]\nrequired = [\"flaky\"]\n[switches]\nflaky = \"enforce\"\n");
    let required = g.engine(vec![crashing("flaky", false)], Some("test"));
    let out = required.handle(bash("ls"));
    assert_eq!(
        (out.decision.as_str(), out.rule.as_str(), out.plugin.as_str()),
        ("deny", "required-plugin-failed", "flaky")
    );
    // A required plugin that is missing altogether also denies, and fails preflight.
    let h = Fixture::new();
    h.profile("[plugins]\nenable = [\"ghost\"]\nrequired = [\"ghost\"]\n[switches]\nghost = \"enforce\"\n");
    let missing = h.engine(vec![], Some("test"));
    let start = missing.handle(Request::new(EventKind::SessionStart, "s1", json!({})));
    assert!(start.context.iter().any(|c| c.contains("preflight failed") && c.contains("ghost")), "{:?}", start.context);
    assert_eq!(missing.handle(bash("ls")).decision, "deny");
}

#[test]
fn router_hint_is_recorded_and_a_non_router_cannot_route() {
    let route = |name: &str, kinds: &str| {
        let mut p = Handlers::new(name);
        p.on(EventKind::Prompt, |req, _| {
            if req.prompt().contains("boom") {
                panic!("seeded router crash");
            }
            Reply::route(decision_v1("fast", "build", "rule: short prompt", 0.75, "rule"))
        });
        // Echo what the core passes back, to prove later events carry the decision.
        p.on(EventKind::PreTool, |req, _| match &req.decision {
            Some(d) => Reply::context(format!("route seen: {}", d["route"].as_str().unwrap_or("?"))),
            None => Reply::none(),
        });
        builtin(name, kinds, "\"prompt\", \"pre_tool\"", false, p)
    };
    let f = Fixture::new();
    f.profile(
        "[plugins]\nenable = [\"router\", \"pretender\"]\n[switches]\nrouter = \"enforce\"\npretender = \"enforce\"\n",
    );
    let e = f.engine(vec![route("router", "\"router\", \"guard\""), route("pretender", "\"skill\"")], Some("test"));
    // The hint fails open: a crashing router changes nothing.
    let crashed = e.handle(prompt("boom"));
    assert_eq!((crashed.decision.as_str(), crashed.route.is_none()), ("allow", true));
    let out = e.handle(prompt("add a test"));
    assert_eq!(out.route.as_ref().unwrap()["route"], "fast");
    assert!(out.context.iter().any(|c| c.contains("routing hint: route=fast")));
    let detail: Value = serde_json::from_str(&audit(&e).last().unwrap().body.detail).unwrap();
    assert_eq!(detail["route"]["layer"], "rule");
    assert!(detail["failures"].to_string().contains("pretender returned a route but is not a router"));
    let tool = e.handle(bash("ls"));
    assert!(tool.context.contains(&"route seen: fast".to_string()), "{:?}", tool.context);
}

#[test]
fn routers_run_as_a_chain_in_profile_order_and_only_enforced_ones_pass_a_decision_on() {
    // `first` decides; `second` sees that decision and adjusts it. Who is first is the profile's order.
    let link = |name: &'static str, to: &'static str| {
        let mut p = Handlers::new(name);
        p.on(EventKind::Prompt, move |req, _| {
            let seen = req.decision.as_ref().map(|d| d["route"].as_str().unwrap_or("?").to_string());
            let mut d = decision_v1(to, "build", "rule", 0.5, "rule");
            d["upstream"] = json!(seen);
            Reply::route(d)
        });
        builtin(name, "\"router\"", "\"prompt\"", false, p)
    };
    let run = |order: &str, second_switch: &str| {
        let f = Fixture::new();
        f.profile(&format!(
            "[plugins]\nenable = [{order}]\n[switches]\nfirst = \"enforce\"\nsecond = \"{second_switch}\"\n"
        ));
        let e = f.engine(vec![link("first", "deep"), link("second", "fast")], Some("test"));
        let out = e.handle(prompt("add a test"));
        let rows = audit(&e);
        let detail: Value = serde_json::from_str(&rows.last().unwrap().body.detail).unwrap();
        let shadow = rows.iter().find(|r| r.body.decision == "shadow_route").map(|r| r.body.detail.clone());
        (out, detail, shadow)
    };
    let (out, detail, _) = run("\"first\", \"second\"", "enforce");
    let route = out.route.unwrap();
    assert_eq!((route["route"].as_str(), route["upstream"].as_str()), (Some("fast"), Some("deep")));
    // One hint, for the route the chain ended on; both answers on the record, in order.
    assert_eq!(out.context.iter().filter(|c| c.contains("routing hint")).count(), 1, "{:?}", out.context);
    assert!(out.context.iter().any(|c| c.contains("routing hint: route=fast")));
    let chain: Vec<_> =
        detail["routers"].as_array().unwrap().iter().map(|r| (&r["plugin"], &r["decision"]["route"])).collect();
    assert_eq!(format!("{chain:?}"), r#"[(String("first"), String("deep")), (String("second"), String("fast"))]"#);
    // The other order: the other router has the last word.
    let (out, _, _) = run("\"second\", \"first\"", "enforce");
    let route = out.route.unwrap();
    assert_eq!((route["route"].as_str(), route["upstream"].as_str()), (Some("deep"), Some("fast")));
    // In shadow the second router is still handed the decision, and its answer is recorded, not applied.
    let (out, detail, shadow) = run("\"first\", \"second\"", "shadow");
    assert_eq!(out.route.unwrap()["route"], "deep");
    assert_eq!(detail["routers"].as_array().unwrap().len(), 1);
    assert!(shadow.unwrap().contains(r#""upstream":"deep""#));
}

struct FailingAudit {
    inner: SqliteStore,
    fail: AtomicBool,
}

impl Store for FailingAudit {
    fn backend(&self) -> &'static str {
        "failing"
    }
    fn audit_append(&self, rec: &NewAudit) -> rita_store::Result<AuditRecord> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(rita_store::StoreError("disk full".into()));
        }
        self.inner.audit_append(rec)
    }
    fn audit_query(&self, q: &AuditQuery) -> rita_store::Result<Vec<AuditRecord>> {
        self.inner.audit_query(q)
    }
    fn grant_put(&self, g: &rita_store::Grant) -> rita_store::Result<()> {
        self.inner.grant_put(g)
    }
    fn grant_get(&self, id: &str) -> rita_store::Result<Option<rita_store::Grant>> {
        self.inner.grant_get(id)
    }
    fn grant_list(&self, s: Option<&str>) -> rita_store::Result<Vec<rita_store::Grant>> {
        self.inner.grant_list(s)
    }
    fn meter_add(&self, r: &rita_store::MeterRow) -> rita_store::Result<()> {
        self.inner.meter_add(r)
    }
    fn meter_spend_since(&self, t: i64) -> rita_store::Result<f64> {
        self.inner.meter_spend_since(t)
    }
    fn meter_rows(&self, t: i64, n: usize) -> rita_store::Result<Vec<rita_store::MeterRow>> {
        self.inner.meter_rows(t, n)
    }
    fn meter_unpriced_since(&self, t: i64) -> rita_store::Result<u64> {
        self.inner.meter_unpriced_since(t)
    }
    fn meter_price(&self, id: i64, usd: f64) -> rita_store::Result<()> {
        self.inner.meter_price(id, usd)
    }
    fn usage_add(&self, p: &str, d: &str, w: u64, t: bool, e: bool) -> rita_store::Result<()> {
        self.inner.usage_add(p, d, w, t, e)
    }
    fn usage_list(&self) -> rita_store::Result<Vec<rita_store::PluginUsage>> {
        self.inner.usage_list()
    }
    fn kv_get(&self, ns: &str, k: &str) -> rita_store::Result<Option<String>> {
        self.inner.kv_get(ns, k)
    }
    fn kv_put(&self, ns: &str, k: &str, v: &str, t: i64) -> rita_store::Result<()> {
        self.inner.kv_put(ns, k, v, t)
    }
    fn kv_list(&self, ns: &str, p: &str) -> rita_store::Result<Vec<(String, String)>> {
        self.inner.kv_list(ns, p)
    }
    fn kv_delete(&self, ns: &str, k: &str) -> rita_store::Result<()> {
        self.inner.kv_delete(ns, k)
    }
}

#[test]
fn audit_fails_closed() {
    let f = Fixture::new();
    let store = Arc::new(FailingAudit { inner: SqliteStore::memory().unwrap(), fail: AtomicBool::new(false) });
    let e = f.engine_with(vec![], store.clone(), None);
    assert_eq!(e.handle(bash("ls")).decision, "allow");
    store.fail.store(true, Ordering::SeqCst);
    let out = e.handle(bash("ls"));
    assert_eq!((out.decision.as_str(), out.rule.as_str()), ("deny", "audit-unavailable"));
    assert!(out.reason.contains("rita audit verify"));
    // A non-blocking event still passes, with an alert.
    let post = e.handle(Request::new(EventKind::PostTool, "s1", json!({})));
    assert_eq!(post.decision, "allow");
    assert!(!post.alerts.is_empty());
}

#[test]
fn budget_and_preflight() {
    let f = Fixture::new();
    f.profile("[dials]\nbudget_usd_per_day = 1\n[preflight]\nforbid_env = [\"PROD_DATABASE_URL\"]\n");
    let e = f.engine(vec![], Some("test"));
    let clean = Request::new(EventKind::SessionStart, "s1", json!({"env_names": ["PATH"]}));
    assert!(e.handle(clean).context.is_empty());
    assert_eq!(e.handle(bash("ls")).decision, "allow");

    // A production credential in the session's environment fails preflight for that session only.
    let dirty = Request::new(EventKind::SessionStart, "s2", json!({"env_names": ["PATH", "PROD_DATABASE_URL"]}));
    assert!(e.handle(dirty).context[0].contains("PROD_DATABASE_URL"));
    let mut call = bash("ls");
    call.session = "s2".into();
    let out = e.handle(call);
    assert_eq!((out.decision.as_str(), out.rule.as_str()), ("deny", "preflight-failed"));
    assert_eq!(e.handle(bash("ls")).decision, "allow");

    // Spend past the cap stops the run with over_budget: tool calls are denied, and the operator's
    // prompt goes through with the reason as a warning.
    let row = rita_store::MeterRow {
        ts_ms: rita_core::util::now_ms(),
        model: "deep".into(),
        usd: Some(1.5),
        ..Default::default()
    };
    e.store.meter_add(&row).unwrap();
    let out = e.handle(bash("ls"));
    assert_eq!((out.decision.as_str(), out.rule.as_str()), ("deny", "over-budget"));
    assert!(out.reason.contains("over_budget"));
    let out = e.handle(prompt("carry on"));
    assert_eq!(out.decision, "allow");
    assert!(out.context.iter().any(|c| c.contains("over_budget") && c.contains("not blocked")), "{:?}", out.context);
}

fn script_plugin(f: &Fixture, name: &str, kinds: &str, tier: &str, caps: &str, body: &str) {
    let manifest = format!(
        "[plugin]\nname = {name:?}\nkinds = [{kinds}]\nprotocol = 1\n[run]\ntier = {tier:?}\ncommand = [\"python3\", \"main.py\"]\n\
         deadline_ms = 1500\n[capabilities]\nevents = [\"pre_tool\"]\n{caps}"
    );
    f.write(&format!("plugins/{name}/plugin.toml"), &manifest);
    let program = format!(
        "import json, sys\n\ndef api(verb, args):\n    print(json.dumps({{'api': verb, 'id': 'a1', 'args': args}}), flush=True)\n    \
         return json.loads(sys.stdin.readline())\n\nfor line in sys.stdin:\n    req = json.loads(line)\n    cmd = req['input'].get('tool_input', {{}}).get('command', '')\n    out = {{}}\n{body}\n    out['id'] = req['id']\n    print(json.dumps(out), flush=True)\n"
    );
    f.write(&format!("plugins/{name}/main.py"), &program);
}

const WIRE_BODY: &str = r#"
    if 'crash' in cmd:
        sys.exit(3)
    if 'slow' in cmd:
        import time; time.sleep(5)
    if 'garbage' in cmd:
        print('not json', flush=True); continue
    if 'config' in cmd:
        out = {'context': 'word=' + str(api('config.get', {'key': 'word'})['value'])}
    if 'secret' in cmd:
        r = api('secrets.handle', {'name': 'undeclared'})
        out = {'context': 'secret: ' + r['error']['code'] + ' / ' + r['error']['fix']}
    if 'store' in cmd:
        api('store.put', {'key': 'k', 'value': {'n': 1}})
        out = {'context': 'stored=' + json.dumps(api('store.get', {'key': 'k'})['value'])}
    if 'meter' in cmd:
        out = {'context': 'meter: ' + api('meter.record', {'model': 'fast', 'input_tokens': 1000000})['error']['code']}
    if 'grantcheck' in cmd:
        out = {'context': 'grant: ' + json.dumps(api('grants.check', {'name': 'wire-grant', 'reason': 'why'})['value'])}
    if 'forbidden' in cmd:
        out = {'decision': 'deny', 'reason': 'no forbidden', 'rule': 'no-forbidden', 'grant': 'forbidden-ok'}
"#;

#[test]
fn stdio_plugins_speak_the_wire_protocol_in_both_tiers() {
    for tier in ["warm", "on_demand"] {
        let f = Fixture::new();
        script_plugin(&f, "wire", "\"guard\"", tier, "store = true\n", WIRE_BODY);
        f.profile("[plugins]\nenable = [\"wire\"]\n[switches]\nwire = \"enforce\"\n[config.wire]\nword = \"heron\"\n");
        let e = f.engine(vec![], Some("test"));
        let ctx = |cmd: &str| e.handle(bash(cmd)).context.join("|");
        assert_eq!(e.handle(bash("ls")).decision, "allow", "{tier}");
        assert_eq!(ctx("config"), "word=heron", "{tier}");
        // The host refuses what the manifest did not declare, and says how to declare it.
        assert!(
            ctx("secret").starts_with("secret: capability_denied / add \"undeclared\" to [capabilities] secrets"),
            "{tier}"
        );
        assert_eq!(ctx("meter"), "meter: capability_denied", "{tier}");
        assert_eq!(ctx("store"), "stored={\"n\": 1}", "{tier}");
        // A plugin can ask whether a grant is active; when it is not, a request is opened and recorded.
        assert!(
            ctx("grantcheck").starts_with("grant: {\"active\": false, \"request\": \""),
            "{tier}: {}",
            ctx("grantcheck")
        );
        // A plugin deny that names a grant becomes an ask.
        let ask = e.handle(bash("forbidden"));
        assert_eq!((ask.decision.as_str(), ask.grant.as_str(), ask.plugin.as_str()), ("ask", "forbidden-ok", "wire"));
        // Crash, garbage and timeout are no opinion for an optional plugin, and it recovers.
        for bad in ["crash", "garbage", "slow"] {
            assert_eq!(e.handle(bash(bad)).decision, "allow", "{tier} {bad}");
        }
        assert_eq!(ctx("config"), "word=heron", "{tier}: the plugin is restarted after a failure");
        e.flush();
        let usage = e.store.usage_list().unwrap();
        assert_eq!((usage[0].plugin.as_str(), usage[0].timeouts, usage[0].errors), ("wire", 1, 2), "{tier}");
        let report = e.inspect();
        assert_eq!(report["plugins"][0]["measured"]["calls"], usage[0].calls);
    }
}

#[test]
fn slow_plugin_does_not_delay_the_others_and_required_timeout_denies() {
    let f = Fixture::new();
    script_plugin(&f, "slow-one", "\"guard\"", "warm", "", "    import time; time.sleep(5)");
    script_plugin(&f, "fast-one", "\"guard\"", "warm", "", "    out = {'context': 'fast answered'}");
    for name in ["slow-one", "fast-one"] {
        let path = f.dir.join(format!("plugins/{name}/plugin.toml"));
        std::fs::write(
            &path,
            std::fs::read_to_string(&path).unwrap().replace("deadline_ms = 1500", "deadline_ms = 400"),
        )
        .unwrap();
    }
    f.profile("[plugins]\nenable = [\"slow-one\", \"fast-one\"]\n[switches]\nslow-one = \"enforce\"\nfast-one = \"enforce\"\n");
    let e = f.engine(vec![], Some("test"));
    let t = std::time::Instant::now();
    let out = e.handle(bash("ls"));
    assert!(t.elapsed() < std::time::Duration::from_millis(1500), "subscribers run in parallel: {:?}", t.elapsed());
    assert_eq!(out.decision, "allow");
    assert_eq!(out.context, ["fast answered"]);

    f.profile("[plugins]\nenable = [\"slow-one\"]\nrequired = [\"slow-one\"]\n[switches]\nslow-one = \"enforce\"\n");
    e.reload();
    let out = e.handle(bash("ls"));
    assert_eq!((out.decision.as_str(), out.rule.as_str()), ("deny", "required-plugin-failed"));
    assert!(out.reason.contains("missed its deadline"));
}

#[test]
fn edits_are_picked_up_without_a_restart_and_fallback_skips_external_plugins() {
    let f = Fixture::new();
    f.write("profiles/test/policy/p.json", r#"{"rules":[]}"#);
    f.profile("[policy]\nfiles = [\"policy/p.json\"]\n");
    let e = f.engine(vec![], Some("test"));
    assert_eq!(e.handle(bash("make deploy")).decision, "allow");
    std::thread::sleep(std::time::Duration::from_millis(300));
    f.write("profiles/test/policy/p.json", &GRANT_POLICY.replace(r#""grant":"deploy","#, ""));
    assert_eq!(e.handle(bash("make deploy")).decision, "deny", "the saved rule applies to the next event");

    // In the client's fallback an external plugin cannot run: optional is skipped, required denies.
    script_plugin(&f, "ext", "\"guard\"", "warm", "", "    out = {'decision': 'deny', 'reason': 'x'}");
    f.profile("[plugins]\nenable = [\"ext\"]\n[switches]\next = \"enforce\"\n");
    let store: Arc<dyn Store> = Arc::new(SqliteStore::memory().unwrap());
    let fallback = |f: &Fixture| {
        Engine::new(
            Home::at(&f.dir),
            store.clone(),
            vec![],
            Options { profile: Some("test".into()), external: false, via: "fallback", never_block: false },
        )
    };
    let out: Outcome = fallback(&f).handle(bash("ls"));
    assert_eq!((out.decision.as_str(), out.via.as_str()), ("allow", "fallback"));
    f.profile("[plugins]\nenable = [\"ext\"]\nrequired = [\"ext\"]\n[switches]\next = \"enforce\"\n");
    let out = fallback(&f).handle(bash("ls"));
    assert_eq!((out.decision.as_str(), out.rule.as_str()), ("deny", "required-plugin-failed"));
    assert!(out.reason.contains("rita up"), "{}", out.reason);
    let _ = Path::new("");
}

#[test]
fn explain_traces_without_recording() {
    let f = Fixture::new();
    f.profile(CORE_ON);
    let e = f.engine(vec![], Some("test"));
    let trace = e.explain(bash("rm -rf /"));
    assert_eq!(trace["outcome"]["decision"], "deny");
    assert!(trace["steps"].as_array().unwrap().iter().any(|s| s["rule"] == "no-rm-rf-root-or-home"));
    assert!(audit(&e).is_empty());
}

#[test]
fn invoke_runs_declared_actions_with_grants_and_audit() {
    let mut p = Handlers::new("infra");
    p.action("status", |args, _| Ok(json!({"target": args["target"], "state": "running"})));
    p.action("apply", |_, _| Ok(json!({"changed": 1})));
    p.action("undeclared", |_, _| Ok(json!({})));
    let manifest = "[plugin]\nname = \"infra\"\nkinds = [\"infra\"]\nprotocol = 1\n[run]\ntier = \"builtin\"\n\
                    [actions.status]\n[actions.apply]\ngrant = \"infra:dev\"\nwrites = true\n[actions.broken]\n";
    let f = Fixture::new();
    f.profile("[plugins]\nenable = [\"infra\"]\n[switches]\ninfra = \"enforce\"\n");
    let e = f.engine(vec![Builtin { manifest, plugin: Arc::new(p) }], Some("test"));

    let ok = e.invoke("infra", "status", json!({"target": "dev"}), "s1");
    assert_eq!((ok["ok"].as_bool(), ok["result"]["state"].as_str()), (Some(true), Some("running")));
    let last = audit(&e).pop().unwrap();
    assert_eq!(
        (last.seq, last.body.event.as_str(), last.body.tool.as_str()),
        (ok["audit_seq"].as_u64().unwrap(), "invoke", "infra.status")
    );

    // Seeded red: what the manifest does not declare cannot be invoked, even if the code exists.
    let no = e.invoke("infra", "undeclared", json!({}), "s1");
    assert_eq!(no["error"]["code"], "capability_denied");
    assert_eq!(e.invoke("ghost", "status", json!({}), "s1")["error"]["code"], "not_enabled");
    // Declared but failing: an error, on the record.
    assert_eq!(e.invoke("infra", "broken", json!({}), "s1")["error"]["code"], "plugin_failed");
    assert_eq!(audit(&e).pop().unwrap().body.decision, "error");

    // An action that names a grant asks until the operator approves.
    let ask = e.invoke("infra", "apply", json!({}), "s1");
    assert_eq!((ask["ok"].as_bool(), ask["decision"].as_str()), (Some(false), Some("ask")));
    let id = ask["request"].as_str().unwrap();
    grants::approve(&*e.store, &e.signer().unwrap(), id, None, "operator", rita_core::util::now_ms()).unwrap();
    let done = e.invoke("infra", "apply", json!({}), "s1");
    assert_eq!((done["ok"].as_bool(), done["decision"].as_str()), (Some(true), Some("granted")));
}

/// An `app` plugin's console actions: only an operator post runs an `operator = true` action, only
/// the core sets `args.operator`, and the audit row says the operator posted it.
#[test]
fn operator_actions_run_only_when_the_operator_posts_them() {
    let mut p = Handlers::new("apps");
    p.action("page", |args, _| Ok(json!({"v": 1, "title": "Sessions", "blocks": [], "seen": args.clone()})));
    p.action("restart", |args, _| {
        Ok(json!({"redirect": "/x/apps/sessions", "notice": format!("{}", args["operator"]["login"])}))
    });
    let manifest = "[plugin]\nname = \"apps\"\nkinds = [\"app\"]\nprotocol = 1\n[run]\ntier = \"builtin\"\n\
                    [console]\nnav = [{ path = \"sessions\", label = \"Sessions\" }]\n\
                    [actions.page]\n[actions.restart]\noperator = true\nconfirm = \"Restart?\"\n";
    let f = Fixture::new();
    f.profile("[plugins]\nenable = [\"apps\"]\n[switches]\napps = \"enforce\"\n");
    let e = f.engine(vec![Builtin { manifest, plugin: Arc::new(p) }], Some("test"));

    let posted = e.invoke_operator("apps", "restart", json!({"id": "1a2b"}), "console", "alice");
    assert_eq!(posted["result"]["notice"], "\"alice\"", "{posted}");
    let row = audit(&e).pop().unwrap();
    assert_eq!(
        (row.body.event.as_str(), row.body.tool.as_str(), row.body.decision.as_str()),
        ("invoke", "apps.restart", "allow")
    );
    let detail: serde_json::Value = serde_json::from_str(&row.body.detail).unwrap();
    assert_eq!((detail["posted_by"].as_str(), detail["login"].as_str()), (Some("operator"), Some("alice")));

    // Seeded red: the same action through the plain path (`rita plugin invoke`, an agent) is refused,
    // the page action cannot be posted as the operator, and nobody but the core sets args.operator.
    let before = audit(&e).len();
    assert_eq!(e.invoke("apps", "restart", json!({"id": "1a2b"}), "s1")["error"]["code"], "capability_denied");
    assert_eq!(e.invoke_operator("apps", "page", json!({}), "console", "alice")["error"]["code"], "capability_denied");
    let forged = e.invoke("apps", "page", json!({"path": "sessions", "operator": {"login": "alice"}}), "s1");
    assert!(forged["error"]["message"].as_str().unwrap().contains("args.operator"), "{forged}");
    assert_eq!(audit(&e).len(), before, "a refused call runs nothing");
    let read = e.invoke("apps", "page", json!({"path": "sessions"}), "s1");
    assert_eq!(read["result"]["seen"], json!({"path": "sessions"}), "{read}");
    assert_eq!(e.inspect()["plugins"][0]["console"]["nav"][0]["path"], "sessions");
    assert_eq!(e.inspect()["plugins"][0]["actions"][1]["operator"], true);
}

#[test]
fn the_operator_token_is_out_of_an_agents_reach() {
    let f = Fixture::new();
    f.profile(CORE_ON);
    let e = f.engine(vec![], Some("test"));
    for req in [
        bash("cat ~/.config/rita-operator/operator.token"),
        Request::new(
            EventKind::PreTool,
            "s1",
            json!({"tool_name": "Read", "tool_input": {"file_path": "/home/u/.config/rita-operator/operator.token"}}),
        ),
        Request::new(
            EventKind::PreTool,
            "s1",
            json!({"tool_name": "Grep", "tool_input": {"pattern": ".", "path": "/home/u/.config/rita-operator"}}),
        ),
    ] {
        assert_eq!(e.handle(req).decision, "deny");
    }
}

/// `secrets.sign` signs inside the core and returns the signature and key id; the key bytes never
/// reach the plugin. Seeded red: revealing a sign-only key is refused and the refusal is audited,
/// while the same reveal of a key the profile does not mark sign-only goes through.
#[test]
fn a_sign_only_key_signs_in_the_core_and_is_never_revealed() {
    let mut p = Handlers::new("signer");
    p.action("sign", |args, api| {
        let handle = api.secret(args["name"].as_str().unwrap_or_default()).unwrap_or_default();
        let signed = api.sign(&handle, b"abc");
        let public = api.public_key(&handle);
        let revealed = api.call("secrets.reveal", json!({"handle": handle}));
        Ok(json!({"signed": signed.ok(), "public": public.ok(),
                  "revealed": revealed.as_ref().ok(), "refused": revealed.err().map(|e| e.code)}))
    });
    let manifest = "[plugin]\nname = \"signer\"\nkinds = [\"review\"]\nprotocol = 1\n[run]\ntier = \"builtin\"\n\
                    [capabilities]\nsecrets = [\"sign-key\", \"open-key\"]\n[actions.sign]\n";
    let f = Fixture::new();
    // The RFC 8032 TEST 3 seed; the expected signature over "abc" was cross-checked with the
    // review plugin's independent pure-Python ed25519.
    let seed = "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7";
    f.write("secrets/sign-key", seed);
    f.write("secrets/open-key", seed);
    f.profile("[plugins]\nenable = [\"signer\"]\n[switches]\nsigner = \"enforce\"\n[dials]\nsign_only_secrets = [\"sign-key\"]\n");
    let e = f.engine(vec![Builtin { manifest, plugin: Arc::new(p) }], Some("test"));

    let out = e.invoke("signer", "sign", json!({"name": "sign-key"}), "s1");
    let r = &out["result"];
    assert_eq!(r["signed"]["key_id"], "ed25519:dac073e0123bdea5", "{out}");
    assert_eq!(r["signed"]["public_key_hex"], "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025");
    assert!(r["signed"]["signature_hex"].as_str().unwrap().starts_with("34bf2f0eba20dfbf"), "{out}");
    assert_eq!(r["public"]["key_id"], r["signed"]["key_id"]);
    assert!(r["public"].get("signature_hex").is_none());
    assert_eq!((r["revealed"].clone(), r["refused"].as_str()), (Value::Null, Some("capability_denied")));
    let rows = audit(&e);
    let by = |d: &str| rows.iter().filter(|r| r.body.decision == d && r.body.plugin == "signer").count();
    assert_eq!((by("secret_signed"), by("secret_denied"), by("secret_revealed")), (1, 1, 0));
    assert!(rows.iter().all(|r| !format!("{r:?}").contains(seed)), "the key is in the audit record");

    // The same key under a name the profile does not mark sign-only can still be revealed.
    let open = e.invoke("signer", "sign", json!({"name": "open-key"}), "s1");
    assert_eq!(open["result"]["revealed"], seed, "{open}");
}

/// `mask.tokens` keys the masking scheme's tokens with the `mask-key` secret inside the core: only
/// tokens come back, never the key. Seeded red: a plugin that did not declare `mask-key` is refused,
/// next to one that did; a sign-only `mask-key` still masks but cannot be revealed.
#[test]
fn mask_tokens_are_keyed_in_the_core_and_the_key_never_leaves() {
    let action = |p: &mut Handlers| {
        p.action("mask", |args, api| {
            let values = json!([{"kind": "EMAIL", "value": " User@Example.com "}]);
            let out = api.call("mask.tokens", json!({"values": values, "scope": args["scope"]}));
            let revealed = api.call("secrets.reveal", json!({"handle": "secret://mask-key"}));
            let bad = api.call("mask.tokens", json!({"values": [{"kind": "lower", "value": "x"}]}));
            Ok(json!({"out": out.as_ref().ok(), "error": out.err().map(|e| e.code), "revealed": revealed.ok(),
                      "bad": bad.err().map(|e| e.code)}))
        });
    };
    let (mut keyed, mut keyless) = (Handlers::new("keyed"), Handlers::new("keyless"));
    action(&mut keyed);
    action(&mut keyless);
    let manifest = |name: &str, secrets: &str| -> &'static str {
        Box::leak(
            format!(
                "[plugin]\nname = {name:?}\nkinds = [\"guard\"]\nprotocol = 1\n[run]\ntier = \"builtin\"\n\
                     [capabilities]\nsecrets = [{secrets}]\n[actions.mask]\n"
            )
            .into_boxed_str(),
        )
    };
    let f = Fixture::new();
    f.profile(
        "[plugins]\nenable = [\"keyed\", \"keyless\"]\n[switches]\nkeyed = \"enforce\"\nkeyless = \"enforce\"\n\
         [dials]\nsign_only_secrets = [\"mask-key\"]\n",
    );
    let builtins = vec![
        Builtin { manifest: manifest("keyed", "\"mask-key\""), plugin: Arc::new(keyed) },
        Builtin { manifest: manifest("keyless", ""), plugin: Arc::new(keyless) },
    ];
    let e = f.engine(builtins, Some("test"));
    let run = |plugin: &str, scope: Value| e.invoke(plugin, "mask", json!({"scope": scope}), "s1")["result"].clone();

    // No secret yet: the plugin's salt (default "rita") keys the tokens, the shared fixed vector.
    let r = run("keyed", Value::Null);
    assert_eq!(r["out"], json!({"tokens": ["<EMAIL:7f0f7592>"], "key": "salt"}), "{r}");
    assert_eq!(r["bad"], "bad_request");
    // Red: the plugin that did not declare `mask-key` gets no tokens.
    assert_eq!(run("keyless", Value::Null)["error"], "capability_denied");

    let key = "a-key-from-the-store";
    f.write("secrets/mask-key", key);
    let r = run("keyed", Value::Null);
    assert_eq!(r["out"], json!({"tokens": ["<EMAIL:82fa5a5b>"], "key": "mask-key"}), "{r}");
    assert_eq!(r["revealed"], Value::Null, "a sign-only mask-key is never revealed");
    let scoped = run("keyed", json!(["session:s1"]));
    assert_eq!(scoped["out"]["tokens"], json!(["<EMAIL:2d73c642>"]), "{scoped}");
    assert_eq!(run("keyed", json!("session:s1"))["out"], scoped["out"], "one scope as a string or a list");
    let rows = audit(&e);
    assert_eq!(rows.iter().filter(|r| r.body.decision == "secret_masked").count(), 3);
    assert!(rows.iter().all(|r| !format!("{r:?}").contains(key)), "the key is in the audit record");
}

#[test]
fn the_cores_hmac_matches_rfc_4231() {
    let hmac = |k: &[u8], m: &[u8]| rita_store::hex(&rita_core::util::hmac_sha256(k, m));
    assert_eq!(
        hmac(b"Jefe", b"what do ya want for nothing?"),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    // A key longer than the block is hashed first (test case 6): a long `mask-key` works.
    assert_eq!(
        hmac(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First"),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
}

/// The configured profile (no override), as the daemon runs it: reloads are compared with the
/// policy the operator last approved.
fn configured(f: &Fixture, store: Arc<dyn Store>) -> Engine {
    f.write("config.toml", "profile = \"test\"\n");
    Engine::new(
        Home::at(&f.dir),
        store,
        vec![],
        Options { profile: None, external: true, via: "daemon", never_block: false },
    )
}

const NO_CURL: &str = r#"{"id":"no-curl","tool":"^Bash$","field":"command","pattern":"\\bcurl\\b","decision":"deny","reason":"No downloads."}"#;
const NO_WGET: &str = r#"{"id":"no-wget","tool":"^Bash$","field":"command","pattern":"\\bwget\\b","decision":"deny","reason":"No downloads."}"#;

#[test]
fn turning_warn_only_on_is_a_loosening_that_waits_for_the_operator() {
    let f = Fixture::new();
    f.write("profiles/test/policy/p.json", &format!("{{\"rules\":[{NO_CURL}]}}"));
    f.profile("[policy]\nfiles = [\"policy/p.json\"]\n");
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&f.dir.join("state/rita.db")).unwrap());
    let e = configured(&f, store.clone());
    assert_eq!(e.handle(bash("curl x")).decision, "deny");

    f.profile("[policy]\nfiles = [\"policy/p.json\"]\n[switches]\nenforcement = \"shadow\"\n");
    // A running engine keeps the policy in force; a cold start puts the approved policy back from
    // the store. Neither lets the unapproved switch through, and neither denies everything.
    e.reload();
    assert_eq!(e.handle(bash("curl x")).decision, "deny");
    let cold = configured(&f, store.clone());
    let out = cold.handle(bash("curl x"));
    assert_eq!((out.decision.as_str(), out.rule.as_str()), ("deny", "no-curl"));
    assert!(out.context.iter().all(|c| !c.contains("not blocked")), "{:?}", out.context);
    assert_eq!(cold.handle(bash("ls")).decision, "allow");
    assert_eq!(cold.inspect()["kept"], true);

    // Approved, it applies: the deny becomes a warning.
    let pending: Value = serde_json::from_str(&store.kv_get("core", "policy.pending").unwrap().unwrap()).unwrap();
    store.kv_put("core", "policy.approved", &pending["facts"].to_string(), 0).unwrap();
    store.kv_delete("core", "policy.pending").unwrap();
    let approved = configured(&f, store.clone());
    let out = approved.handle(bash("curl x"));
    assert_eq!(out.decision, "allow");
    assert!(out.context.iter().any(|c| c.contains("not blocked") && c.contains("no-curl")), "{:?}", out.context);
}

#[test]
fn a_reload_that_loosens_waits_and_one_that_tightens_applies() {
    let f = Fixture::new();
    let rules = |list: &[&str]| f.write("profiles/test/policy/p.json", &format!("{{\"rules\":[{}]}}", list.join(",")));
    rules(&[NO_CURL]);
    f.profile("[policy]\nfiles = [\"policy/p.json\"]\n[dials]\nbudget_usd_per_day = 5\n");
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&f.dir.join("state/rita.db")).unwrap());
    let e = configured(&f, store.clone());
    let decision = |e: &Engine, cmd: &str| e.handle(bash(cmd)).decision;
    assert_eq!((decision(&e, "curl x"), decision(&e, "wget x")), ("deny".to_string(), "allow".to_string()));

    // Tightening (a rule added) applies at once and needs nobody.
    rules(&[NO_CURL, NO_WGET]);
    e.reload();
    assert_eq!(decision(&e, "wget x"), "deny");
    assert!(e.inspect()["pending"].is_null() && e.inspect()["held"].is_null());

    // Loosening (a rule removed, with another added in the same save) is not applied at all.
    rules(&[NO_WGET, &NO_CURL.replace("no-curl", "no-scp").replace("curl", "scp")]);
    e.reload();
    assert_eq!((decision(&e, "curl x"), decision(&e, "scp x")), ("deny".to_string(), "allow".to_string()));
    let report = e.inspect();
    let id = report["pending"]["id"].as_str().unwrap().to_string();
    assert!(report["held"].as_str().unwrap().contains(&id), "{report}");
    let diff = report["pending"]["diff"].to_string();
    assert!(diff.contains("removed: rule no-curl") && diff.contains("added: rule no-scp"), "{diff}");
    assert!(audit(&e).iter().any(|r| r.body.decision == "policy_pending"));

    // A process that starts with the loosened files keeps the approved policy, read from the store:
    // the removed rule still denies, what it allows is allowed, and the change still waits.
    let cold = configured(&f, store.clone());
    assert_eq!((decision(&cold, "curl x"), decision(&cold, "ls")), ("deny".to_string(), "allow".to_string()));
    assert_eq!(cold.handle(bash("curl x")).rule, "no-curl");
    let report = cold.inspect();
    assert!(report["kept"] == true && report["held"].as_str().unwrap().contains(&id), "{report}");
    assert!(report["alerts"].to_string().contains("the policy the operator approved is enforced"), "{report}");
    assert_eq!(report["pending"]["id"], id.as_str(), "keeping the approved policy approves nothing");

    // The operator's approval (the facts of the pending change become the approved ones) applies it.
    let pending: Value = serde_json::from_str(&store.kv_get("core", "policy.pending").unwrap().unwrap()).unwrap();
    store.kv_put("core", "policy.approved", &pending["facts"].to_string(), 0).unwrap();
    store.kv_delete("core", "policy.pending").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!((decision(&e, "curl x"), decision(&e, "scp x")), ("allow".to_string(), "deny".to_string()));
    assert!(e.inspect()["held"].is_null());

    // Each of these loosens; lowering a budget, or switching a guard on and requiring it, does not.
    let guard = |switch: &str, required: &str| {
        format!(
            "[dials]\nbudget_usd_per_day = 2\n[plugins]\nenable = [\"w\"]\n{required}[switches]\nw = \"{switch}\"\n"
        )
    };
    let required = "required = [\"w\"]\n";
    for (body, loosens) in [
        ("[dials]\nbudget_usd_per_day = 9\n".to_string(), true),
        (String::new(), true),
        ("[dials]\nbudget_usd_per_day = 2\n".to_string(), false),
        // A profile that changes how asks are answered, or what a target is tagged, changes policy.
        ("[dials]\nbudget_usd_per_day = 2\n[approvals]\ndefault = \"auto\"\n".to_string(), true),
        ("[dials]\nbudget_usd_per_day = 2\n[targets.shop]\ntags = [\"dev\"]\n".to_string(), true),
        (guard("enforce", required), false),
        (guard("shadow", required), true),
        (guard("enforce", ""), true),
        (guard("off", ""), true),
    ] {
        f.profile(&format!("[policy]\nfiles = [\"policy/p.json\"]\n{body}"));
        e.reload();
        let report = e.inspect();
        assert_eq!(report["pending"].is_object(), loosens, "{body}: {report}");
        assert_eq!(report["held"].is_string(), loosens, "{body}");
    }
}

#[test]
fn a_broken_file_leaves_the_last_good_policy_in_force() {
    let f = Fixture::new();
    f.write("profiles/test/policy/p.json", &format!("{{\"rules\":[{NO_CURL}]}}"));
    f.profile("[policy]\nfiles = [\"policy/p.json\"]\n");
    let e = f.engine(vec![], Some("test"));
    f.write("profiles/test/policy/p.json", "{ this is not json");
    e.reload();
    // Not the fail-closed deny of a cold start, and not a half-applied profile: the old rules.
    assert_eq!(e.handle(bash("curl x")).rule, "no-curl");
    assert_eq!(e.handle(bash("ls")).decision, "allow");
    let held = e.inspect()["held"].as_str().unwrap().to_string();
    assert!(held.contains("policy test"), "{held}");
    // The same file in a process with nothing loaded before denies.
    assert_eq!(f.engine(vec![], Some("test")).handle(bash("ls")).rule, "profile-invalid");
    // Fixed: it loads and the note goes.
    f.write("profiles/test/policy/p.json", &format!("{{\"rules\":[{NO_CURL},{NO_WGET}]}}"));
    e.reload();
    assert_eq!(e.handle(bash("wget x")).decision, "deny");
    assert!(e.inspect()["held"].is_null());
}

fn kv(store: &Arc<dyn Store>, key: &str) -> Value {
    store.kv_get("core", key).unwrap().map(|t| serde_json::from_str(&t).unwrap()).unwrap_or(Value::Null)
}

fn put(store: &Arc<dyn Store>, key: &str, v: &Value) {
    store.kv_put("core", key, &v.to_string(), 0).unwrap();
}

fn with_rules(f: &Fixture, list: &[&str]) {
    f.write("profiles/test/policy/p.json", &format!("{{\"rules\":[{}]}}", list.join(",")));
    f.profile("[policy]\nfiles = [\"policy/p.json\"]\n");
}

/// Seeded red: a rule that hashes differently in a new release, while its file is unchanged, is not
/// a change: the new release applies it and records `policy_rehashed`. The hash an earlier release
/// gave it is recognised; any other moved hash counts only when every source is byte-identical.
#[test]
fn a_rule_that_only_hashes_differently_is_not_a_change() {
    let f = Fixture::new();
    with_rules(&f, &[NO_CURL, NO_WGET]);
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&f.dir.join("state/rita.db")).unwrap());
    let e = configured(&f, store.clone());
    let current = kv(&store, "policy.approved");
    assert!(kv(&store, "policy.snapshot")["sources"].as_object().is_some_and(|s| !s.is_empty()));
    let legacy = e.loaded().policy.rules().iter().find(|r| r.id == "no-curl").unwrap().legacy[0].clone();
    drop(e);
    // As an earlier release recorded it: no-curl by the 0.7.0 formula, no-wget by one nobody knows.
    let mut old = current.clone();
    old["rule no-curl"] = json!(format!("profile test {legacy}"));
    old["rule no-wget"] = json!("profile test 0000000000000000");
    put(&store, "policy.approved", &old);

    let e = configured(&f, store.clone());
    let report = e.inspect();
    assert!(report["pending"].is_null() && report["held"].is_null() && report["kept"] == false, "{report}");
    assert_eq!(kv(&store, "policy.approved"), current, "the approved policy moves to this release's hashes");
    assert_eq!(report["rehashed"]["rules"].as_array().map(Vec::len), Some(2), "{report}");
    let row = audit(&e).into_iter().find(|r| r.body.decision == "policy_rehashed").expect("audited");
    assert!(
        row.body.detail.contains("rule no-curl") && row.body.detail.contains("rule no-wget"),
        "{}",
        row.body.detail
    );
    assert_eq!((e.handle(bash("curl x")).decision.as_str(), e.handle(bash("ls")).decision.as_str()), ("deny", "allow"));
    drop(e);

    // Red: the same moved hash with a file that changed by one byte is a change, and it waits.
    put(&store, "policy.approved", &old);
    f.write("profiles/test/policy/p.json", &format!("{{\"rules\":[{NO_CURL},{NO_WGET}]}}\n"));
    let e = configured(&f, store.clone());
    let diff = e.inspect()["pending"]["diff"].to_string();
    assert!(diff.contains("changed: rule no-wget") && !diff.contains("rule no-curl"), "{diff}");
}

/// Seeded red: keeping the approved policy over a loosening needs the approved rules as written.
/// With no copy on record (an approval recorded by an older release) a cold start still denies.
#[test]
fn a_cold_start_with_no_copy_of_the_approved_rules_denies() {
    let f = Fixture::new();
    with_rules(&f, &[NO_CURL, NO_WGET]);
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&f.dir.join("state/rita.db")).unwrap());
    drop(configured(&f, store.clone()));
    let copy = kv(&store, "policy.snapshot");
    store.kv_delete("core", "policy.snapshot").unwrap();
    with_rules(&f, &[NO_WGET]);
    let out = configured(&f, store.clone()).handle(bash("ls"));
    assert_eq!((out.decision.as_str(), out.rule.as_str()), ("deny", "profile-invalid"));
    assert!(out.reason.contains("rita policy approve"), "{}", out.reason);
    // With the copy, the same start keeps the approved rules.
    put(&store, "policy.snapshot", &copy);
    let kept = configured(&f, store.clone());
    assert_eq!(
        (kept.handle(bash("curl x")).rule.as_str(), kept.handle(bash("ls")).decision.as_str()),
        ("no-curl", "allow")
    );
}

/// Seeded red: a cold start puts back every approved fact the files weaken, not only rules: a
/// switched-off guard, a raised budget and a removed config list entry stay as approved.
#[test]
fn a_cold_start_keeps_every_approved_fact() {
    let f = Fixture::new();
    f.write("profiles/test/policy/p.json", &format!("{{\"rules\":[{NO_CURL}]}}"));
    let body = |sw: &str, budget: u32, hosts: &str| {
        format!(
            "[policy]\nfiles = [\"policy/p.json\"]\n[plugins]\nenable = [\"w\"]\n[switches]\nw = \"{sw}\"\n\
             [dials]\nbudget_usd_per_day = {budget}\n[config.w]\nhosts = [{hosts}]\nmode = \"strict\"\n"
        )
    };
    f.profile(&body("enforce", 2, "\"a\", \"b\""));
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&f.dir.join("state/rita.db")).unwrap());
    let guard = || vec![word_guard("w", "wget")];
    let start = |f: &Fixture| {
        f.write("config.toml", "profile = \"test\"\n");
        Engine::new(
            Home::at(&f.dir),
            store.clone(),
            guard(),
            Options { profile: None, external: true, via: "daemon", never_block: false },
        )
    };
    let e = start(&f);
    assert_eq!(e.handle(bash("wget x")).decision, "deny");
    drop(e);
    f.profile(&body("off", 9, "\"a\"").replace("mode = \"strict\"\n", "").replace("[\"policy/p.json\"]", "[]"));
    let cold = start(&f);
    let report = cold.inspect();
    assert_eq!(report["kept"], true, "{report}");
    assert_eq!(cold.handle(bash("wget x")).decision, "deny", "the guard the files switch off still runs");
    assert_eq!(cold.handle(bash("curl x")).rule, "no-curl", "the rule the files drop still denies");
    assert_eq!(report["spend"]["budget_usd_per_day"], 2.0, "{report}");
    assert_eq!(report["profile"]["config"]["w"], json!({"hosts": ["a", "b"], "mode": "strict"}), "{report}");
    assert_eq!(cold.handle(bash("ls")).decision, "allow");
}

/// Seeded red: preflight reports what this binary would do with the files on disk against the
/// approved policy (a loosening, a tightening, nothing, a profile that does not load) and writes
/// nothing: no audit row, no pending change, no approved policy.
#[test]
fn preflight_judges_the_files_and_writes_nothing() {
    let f = Fixture::new();
    with_rules(&f, &[NO_CURL]);
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&f.dir.join("state/rita.db")).unwrap());
    let check = || Engine::preflight_policy(Home::at(&f.dir), store.clone(), vec![]);
    assert_eq!(check()["verdict"], "first", "nothing approved yet");
    assert!(kv(&store, "policy.approved").is_null(), "preflight approves nothing");
    drop(configured(&f, store.clone()));
    let rows = store.audit_query(&AuditQuery::default()).unwrap().len();
    let approved = kv(&store, "policy.approved");
    assert_eq!(check()["verdict"], "same");

    with_rules(&f, &[NO_WGET]);
    let r = check();
    assert_eq!((r["verdict"].as_str(), r["applies"].as_bool()), (Some("loosens"), Some(false)), "{r}");
    assert!(
        r["diff"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["line"].as_str().unwrap().starts_with("removed: rule no-curl") && d["loosens"] == true),
        "{r}"
    );
    assert!(r["id"].is_string());
    with_rules(&f, &[NO_CURL, NO_WGET]);
    assert_eq!(check()["verdict"], "tightens");
    f.write("profiles/test/policy/p.json", "{ not json");
    let r = check();
    assert!(r["verdict"] == "invalid" && r["error"].as_str().unwrap().contains("policy test"), "{r}");

    assert_eq!(store.audit_query(&AuditQuery::default()).unwrap().len(), rows, "no audit row");
    assert!(kv(&store, "policy.pending").is_null() && kv(&store, "policy.approved") == approved);
}

/// Tags by working directory, as the binary's asker resolves them from the git remote.
struct DirTags;

impl rita_core::Asker for DirTags {
    fn ask(&self, _: &Engine, _: &Request, _: &str, _: &str, _: &str, _: bool) -> rita_core::Answer {
        rita_core::Answer::Ask { how: None, approval: Value::Null }
    }

    fn tags(&self, _: &Engine, req: &Request) -> Vec<String> {
        match req.cwd() {
            "/work/igo" => vec!["igo-org".into()],
            "/work/sandbox" => vec!["havensandbox".into()],
            _ => Vec::new(),
        }
    }
}

/// Seeded red: a rule scoped by `tags` applies only to a call that carries one of them; in any other
/// call it is no deny, no ask and, under warn-only, no warning.
#[test]
fn a_tag_scoped_rule_applies_only_where_its_tags_are() {
    let f = Fixture::new();
    f.write(
        "profiles/test/policy/tickets.json",
        r#"{"rules": [{"id": "no-gh-issue", "tool": "^Bash$", "field": "argv", "pattern": "^gh issue create\\b",
            "decision": "deny", "grant": "github-issue", "reason": "Tickets live in Airtable.", "tags": ["igo-org"]}]}"#,
    );
    let body = "[policy]\nfiles = [\"policy/tickets.json\"]\n";
    let at = |cwd: &str| {
        let mut r = bash("gh issue create -t x");
        r.input["cwd"] = json!(cwd);
        r
    };
    for shadow in [false, true] {
        f.profile(&if shadow { format!("[switches]\nenforcement = \"shadow\"\n{body}") } else { body.to_string() });
        let mut e = f.engine(vec![], Some("test"));
        e.asker = Some(Box::new(DirTags));
        let igo = e.handle(at("/work/igo"));
        let warned = |o: &Outcome| o.context.iter().any(|c| c.contains("no-gh-issue"));
        if shadow {
            assert!(igo.decision == "allow" && warned(&igo), "{igo:?}");
        } else {
            assert_eq!(igo.decision, "ask");
        }
        for elsewhere in ["/work/sandbox", "/tmp"] {
            let o = e.handle(at(elsewhere));
            assert_eq!(o.decision, "allow", "{elsewhere}");
            assert!(!warned(&o), "{elsewhere}: a rule that does not apply warns about nothing: {:?}", o.context);
        }
        let shadowed = audit(&e).iter().filter(|r| r.body.decision == "shadow_deny").count();
        assert_eq!(shadowed, usize::from(shadow), "only the igo call is recorded");
    }
    // With no asker to resolve tags, a scoped rule applies nowhere.
    let e = f.engine(vec![], Some("test"));
    assert_eq!(e.handle(at("/work/igo")).decision, "allow");
}

/// Before 1.0.0 (`never_block`) no cause blocks a prompt or a tool call: an invalid profile, a failed
/// preflight, a crashed or missing required plugin, a spent budget, a core rule, a profile rule that
/// asks, an enforced plugin guard. Each call is allowed, carries a warning naming the rule, and is
/// on the record as `shadow_deny`. Red: the same setups without `never_block` deny or ask.
#[test]
fn never_block_lets_every_cause_through_and_records_it() {
    let crashing = |name: &str| {
        let mut p = Handlers::new(name);
        p.on(EventKind::PreTool, |_, _| panic!("seeded crash"));
        builtin(name, "\"guard\"", "\"pre_tool\"", false, p)
    };
    let warned = |out: &Outcome, rule: &str| {
        assert_eq!(out.decision, "allow", "{rule}: {out:?}");
        assert!(out.context.iter().any(|c| c.contains("not blocked") && c.contains(rule)), "{rule}: {:?}", out.context);
    };
    let shadowed = |e: &Engine, rule: &str| {
        let rows = audit(e);
        assert!(rows.iter().any(|r| r.body.decision == "shadow_deny" && r.body.rule == rule), "{rule} not recorded");
        assert!(rows.iter().all(|r| r.body.decision != "deny" && r.body.decision != "ask"), "nothing is denied");
    };

    // A profile that does not load: harmless and harmful calls alike, and the operator's prompt.
    let f = Fixture::new();
    f.write(
        "profiles/test/policy/loosen.json",
        r#"{"rules":[{"id":"no-rm-rf-root-or-home","tool":"^Never$","decision":"deny"}]}"#,
    );
    f.profile(&format!("{CORE_ON}[policy]\nfiles = [\"policy/loosen.json\"]\n"));
    let e = f.never_blocking(vec![], Some("test"));
    let start = e.handle(Request::new(EventKind::SessionStart, "s1", json!({})));
    assert!(start.alerts.iter().any(|a| a.contains("invalid") && a.contains("not blocked")), "{:?}", start.alerts);
    for cmd in ["ls", "rm -rf /"] {
        warned(&e.handle(bash(cmd)), "profile-invalid");
    }
    assert_eq!(e.handle(prompt("fix the profile")).decision, "allow");
    shadowed(&e, "profile-invalid");
    assert_eq!(f.engine(vec![], Some("test")).handle(bash("ls")).decision, "deny", "red: enforcement denies");

    // A failed preflight (a forbidden credential, a required plugin that is missing) and a spent budget.
    let g = Fixture::new();
    g.profile(
        "[plugins]\nenable = [\"ghost\"]\nrequired = [\"ghost\"]\n[switches]\nghost = \"enforce\"\n\
         [dials]\nbudget_usd_per_day = 1\n[preflight]\nforbid_env = [\"PROD_DATABASE_URL\"]\n",
    );
    let e = g.never_blocking(vec![], Some("test"));
    let dirty = Request::new(EventKind::SessionStart, "s1", json!({"env_names": ["PROD_DATABASE_URL"]}));
    let start = e.handle(dirty);
    assert!(
        start.context.iter().any(|c| c.contains("preflight failed") && c.contains("not blocked")),
        "{:?}",
        start.context
    );
    warned(&e.handle(bash("ls")), "preflight-failed");
    let row = rita_store::MeterRow {
        ts_ms: rita_core::util::now_ms(),
        model: "deep".into(),
        usd: Some(1.5),
        ..Default::default()
    };
    e.store.meter_add(&row).unwrap();
    warned(&e.handle(bash("ls")), "over-budget");
    shadowed(&e, "preflight-failed");
    shadowed(&e, "over-budget");

    // A required plugin that crashes.
    let h = Fixture::new();
    h.profile("[plugins]\nenable = [\"flaky\"]\nrequired = [\"flaky\"]\n[switches]\nflaky = \"enforce\"\n");
    let e = h.never_blocking(vec![crashing("flaky")], Some("test"));
    warned(&e.handle(bash("ls")), "required-plugin-failed");
    shadowed(&e, "required-plugin-failed");
    assert_eq!(h.engine(vec![crashing("flaky")], Some("test")).handle(bash("ls")).decision, "deny", "red");

    // A core rule, a profile rule that names a grant (no grant is requested), an enforced plugin guard.
    let k = Fixture::new();
    k.write("profiles/test/policy/deploy.json", GRANT_POLICY);
    k.profile(&format!(
        "[plugins]\nenable = [\"words\"]\n{CORE_ON}words = \"enforce\"\n[policy]\nfiles = [\"policy/deploy.json\"]\n"
    ));
    let e = k.never_blocking(vec![word_guard("words", "zebra")], Some("test"));
    warned(&e.handle(bash("rm -rf /")), "no-rm-rf-root-or-home");
    warned(&e.handle(bash("make deploy")), "no-deploy");
    warned(&e.handle(bash("echo zebra")), "no-word");
    assert!(e.store.grant_list(Some("pending")).unwrap().is_empty(), "never_block asks for no grant");
    for rule in ["no-rm-rf-root-or-home", "no-deploy", "no-word"] {
        shadowed(&e, rule);
    }
    assert!(e.handle(bash("ls")).context.iter().all(|c| !c.contains("rita warning")), "nothing to warn about");
    let strict = k.engine(vec![word_guard("words", "zebra")], Some("test"));
    assert_eq!(strict.handle(bash("make deploy")).decision, "ask", "red: a grant rule asks");
}
