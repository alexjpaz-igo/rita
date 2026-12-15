//! The Config page: what it shows, who may change it, and how. Every refusal here is seen failing
//! next to a request that passes.

mod common;
use common::*;
use rita_console::data::{secret_like, PolicyChange, PolicyState};
use rita_console::{ConsoleData, Request, Response};

fn op(f: &Fixture, req: Request) -> Response {
    f.handle(&req.with_header("X-Rita-Operator-Token", &f.token))
}

fn set(f: &Fixture, plugin: &str, key: &str, value: &str) -> Response {
    op(f, post(&format!("/api/v1/config/{plugin}/{key}"), &serde_json::json!({ "value": value }).to_string()))
}

fn value(f: &Fixture, plugin: &str, key: &str) -> Option<String> {
    let v = json(&f.handle(&get("/api/v1/config")));
    v["config"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["plugin"] == plugin && e["key"] == key)
        .map(|e| e["value"].as_str().unwrap().to_string())
}

#[test]
fn the_page_lists_each_plugin_with_where_each_value_comes_from() {
    let f = local();
    let b = f.handle(&get("/config")).body;
    for want in [
        "<h2>gitguard</h2>",
        "<h2>notify</h2>",
        "protected_branches",
        "base + team",
        "ops-alerts",
        "max_per_hour",
        "chain base → team",
        "a list or a table: edit in the file",
        "set by the parent profile base",
    ] {
        assert!(b.contains(want), "missing {want}: {b}");
    }
    // Read-only without a session: no form, a sign-in link.
    assert!(!b.contains("action=\"/config/") && b.contains("/login?next=%2Fconfig"));
    let signed = f.handle(&get("/config").with_header("Cookie", &f.sign_in())).body;
    assert!(
        signed.contains("action=\"/config/notify/max_per_hour\"")
            && signed.contains("action=\"/config/notify/channel\"")
    );
    assert!(signed.contains("action=\"/config/notify\""), "a new key can be added");
    // Seen red: a parent's value, a list and a secret-like key have no control.
    for locked in ["no_commit_on_protected", "protected_branches", "webhook_token"] {
        assert!(!signed.contains(&format!("/{locked}\"")), "{locked} has a control");
    }
    // A bool is offered as true or false, a number as a number.
    assert!(signed.contains("<option selected>false</option>") && signed.contains("inputmode=\"decimal\""));
    let v = json(&f.handle(&get("/api/v1/config")));
    assert_eq!((v["profile"].as_str(), v["chain"][0].as_str()), (Some("team"), Some("base")));
    let e = v["config"].as_array().unwrap().iter().find(|e| e["key"] == "max_per_hour").unwrap().clone();
    assert_eq!(
        (e["kind"].as_str(), e["source"].as_str(), e["console_may_change"].as_bool()),
        (Some("number"), Some("team"), Some(true))
    );
}

/// Seeded red: a secret-like key's value is never rendered, on the page or in JSON.
#[test]
fn secret_like_keys_are_masked_and_never_changed() {
    let f = local();
    let cookie = f.sign_in();
    for body in [
        f.handle(&get("/config")).body,
        f.handle(&get("/config").with_header("Cookie", &cookie)).body,
        f.handle(&get("/api/v1/config")).body,
    ] {
        assert!(!body.contains("handle:notify-hook"), "a secret-like value leaked: {body}");
        assert!(body.contains("webhook_token"));
    }
    assert_eq!(value(&f, "notify", "webhook_token").as_deref(), Some("set"));
    for k in ["api_token", "SECRET", "db_password", "signing_key", "keyring"] {
        assert!(secret_like(k), "{k}");
    }
    assert!(!secret_like("max_per_hour") && !secret_like("channel"));
    // Changing one, or adding one, is refused with the token.
    for (path, body) in [
        ("/api/v1/config/notify/webhook_token", r#"{"value":"x"}"#),
        ("/api/v1/config/notify/new_secret", r#"{"value":"x"}"#),
    ] {
        let r = op(&f, post(path, body));
        assert_eq!(r.status, 403, "{path}: {}", r.body);
        assert!(r.body.contains("looks like a secret"));
    }
    assert!(f.data.events().is_empty());
}

#[test]
fn only_the_operator_changes_config() {
    let f = local();
    let path = "/api/v1/config/notify/max_per_hour";
    for req in [
        post(path, r#"{"value":"6"}"#),
        post(path, r#"{"value":"6"}"#).with_header("X-Rita-Operator-Token", &"0".repeat(64)),
        post("/config/notify/max_per_hour", "value=6")
            .with_header("Cookie", "rita_op=guess")
            .with_header("Origin", ORIGIN),
    ] {
        let r = f.handle(&req);
        assert_eq!(r.status, 403, "{}", r.body);
    }
    assert!(f.data.events().is_empty());
    assert_eq!(value(&f, "notify", "max_per_hour").as_deref(), Some("12"));
    let r = set(&f, "notify", "max_per_hour", "6");
    assert_eq!(r.status, 200, "{}", r.body);
}

#[test]
fn a_new_key_applies_and_a_replaced_value_waits_on_the_policy_page() {
    let f = local();
    let r = set(&f, "notify", "retries", "3");
    assert_eq!(r.status, 200, "{}", r.body);
    let v = json(&r);
    assert_eq!(
        (v["applied"].as_bool(), v["value"].as_str(), v["kind"].as_str()),
        (Some(true), Some("3"), Some("number"))
    );
    assert!(v["policy_change"].is_null());
    assert_eq!(value(&f, "notify", "retries").as_deref(), Some("3"));

    let r = set(&f, "notify", "max_per_hour", "30");
    let v = json(&r);
    assert_eq!(
        (v["applied"].as_bool(), v["value"].as_str(), v["requested"].as_str()),
        (Some(false), Some("12"), Some("30"))
    );
    assert_eq!(v["policy_change"], "config-notify.max_per_hour");
    assert_eq!(
        value(&f, "notify", "max_per_hour").as_deref(),
        Some("12"),
        "a replaced value took effect without approval"
    );
    // Every page's header now links the change that waits.
    for page in ["/activity", "/config", "/dials", "/grants"] {
        let b = f.handle(&get(page)).body;
        assert!(b.contains("href=\"/policy\">policy change config-notify.max_per_hour waits</a>"), "{page}");
    }
    // The form post says where it waits.
    let cookie = f.sign_in();
    let r = f.handle(
        &post("/config/notify/channel", "value=ops").with_header("Cookie", &cookie).with_header("Origin", ORIGIN),
    );
    assert_eq!(r.status, 303);
    let to = r.header("Location").unwrap().replace("%20", " ");
    assert!(to.starts_with("/config?msg=") && to.contains("rita policy approve"), "{to}");
    // The operator approves it: now it is in force, and the header link is gone.
    let id = f.data.policy().unwrap().change.unwrap().id;
    assert_eq!(op(&f, post(&format!("/api/v1/policy/{id}/approve"), "{}")).status, 200);
    assert_eq!(value(&f, "notify", "channel").as_deref(), Some("ops"));
    assert!(!f.handle(&get("/config")).body.contains("waits</a>"));
}

#[test]
fn a_value_keeps_its_type() {
    let f = local();
    for (key, bad, fix) in [
        ("max_per_hour", "lots", "send a number"),
        ("max_per_hour", "inf", "send a number"),
        ("quiet", "yes", "true or false"),
    ] {
        let r = set(&f, "notify", key, bad);
        assert_eq!(r.status, 400, "{key}={bad}: {}", r.body);
        assert!(r.body.contains(fix), "{}", r.body);
    }
    assert!(set(&f, "notify", "max_per_hour", "7.5").status == 200);
    assert!(set(&f, "notify", "quiet", "true").status == 200);
    let r = set(&f, "notify", "channel", "two\nlines");
    assert_eq!(r.status, 400, "{}", r.body);
}

#[test]
fn what_the_console_does_not_edit_is_refused() {
    let f = local();
    let cases = [
        ("gitguard", "no_commit_on_protected", "false", 403, "parent profile"),
        ("gitguard", "protected_branches", "main", 403, "list"),
        ("ghost", "x", "1", 404, "no plugin ghost"),
        ("notify", "bad.key", "1", 400, "plain name"),
    ];
    for (plugin, key, to, status, why) in cases {
        let r = set(&f, plugin, key, to);
        assert_eq!(r.status, status, "{plugin}.{key}: {}", r.body);
        assert!(r.body.contains(why), "{plugin}.{key}: {}", r.body);
    }
    // A profile that ships with rita: nothing is changed, and the page says why.
    let mut v = rita_console::data::demo_config();
    v.read_only = Some("the profile team ships with rita".into());
    f.data.set_config(v);
    let r = set(&f, "notify", "retries", "3");
    assert_eq!(r.status, 403, "{}", r.body);
    let page = f.handle(&get("/config").with_header("Cookie", &f.sign_in())).body;
    assert!(page.contains("ships with rita") && !page.contains("action=\"/config/"), "{page}");
    assert!(f.data.events().is_empty());
}

#[test]
fn a_store_that_does_not_answer_shows_no_header_link_and_refuses_edits() {
    let f = local();
    f.data.set_policy(PolicyState {
        held: None,
        change: Some(PolicyChange { id: "abc".into(), status: "rejected".into(), ..Default::default() }),
    });
    assert!(!f.handle(&get("/activity")).body.contains("waits</a>"), "a rejected change is not waiting");
    f.data.set_down(true);
    assert_eq!(f.handle(&get("/api/v1/config")).status, 503);
    assert_eq!(set(&f, "notify", "retries", "3").status, 503);
}
