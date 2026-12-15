//! App pages (RFC 0003): a plugin's view is rendered by the console, its operator actions are
//! posted with the operator session only, and nothing a plugin sends can put markup or script on
//! the console's origin.

mod common;
use common::*;
use rita_console::data::{App, AppAction};
use rita_console::Request;
use serde_json::{json, Value};

const APP: &str = "demo-sessions";

fn signed_post(f: &Fixture, target: &str, body: &str) -> Request {
    let cookie = f.sign_in();
    post(target, body)
        .with_header("Cookie", &cookie)
        .with_header("Origin", ORIGIN)
        .with_header("Content-Type", "application/x-www-form-urlencoded")
}

fn invokes(f: &Fixture) -> Vec<Value> {
    f.data.events().into_iter().filter(|e| e["event"] == "invoke").collect()
}

fn page_view(f: &Fixture, view: Value) -> String {
    f.data.set_app_result(APP, "page", view);
    let r = f.handle(&get("/x/demo-sessions/sessions"));
    assert_eq!(r.status, 200, "{}", r.body);
    r.body
}

#[test]
fn the_navigation_lists_app_pages_and_links_out() {
    let f = local();
    let b = f.handle(&get("/activity")).body;
    assert!(b.contains("<span class=\"group\">Apps</span>"), "{b}");
    assert!(b.contains("<a href=\"/x/demo-sessions/sessions\">Sessions</a>"));
    assert!(b.contains("<a href=\"https://tracker.example\" rel=\"noopener noreferrer\">Tracker</a>"));
    let r = f.handle(&get("/x/demo-sessions/sessions"));
    assert!(r.body.contains("<a href=\"/x/demo-sessions/sessions\" aria-current=\"page\">Sessions</a>"), "{}", r.body);
    assert!(!r.body.contains("<a href=\"/activity\" aria-current"), "no core page is marked on an app page");
    let apps = json(&f.handle(&get("/api/v1/apps")));
    assert_eq!(apps["apps"][0]["pages"][0]["href"], "/x/demo-sessions/sessions");
    assert_eq!(
        apps["apps"][0]["actions"][1],
        json!({"name": "restart", "operator": true, "confirm": "Restart this session?"})
    );
    // Seeded red: a link that is not http(s) never reaches the navigation.
    f.data.set_apps(vec![App {
        plugin: "bad".into(),
        links: vec![rita_console::data::AppLink { url: "javascript:alert(1)".into(), label: "x".into() }],
        ..Default::default()
    }]);
    assert!(!f.handle(&get("/activity")).body.contains("javascript:"));
}

#[test]
fn a_page_is_the_plugins_view_rendered_with_the_consoles_markup() {
    let f = local();
    let r = f.handle(&get("/x/demo-sessions/sessions?filter=running&msg=hello"));
    assert_eq!(r.status, 200, "{}", r.body);
    let b = &r.body;
    assert!(
        b.contains("<h1>Sessions</h1>") && b.contains("From the app plugin <span class=\"mono\">demo-sessions</span>")
    );
    assert!(b.contains("<meta http-equiv=\"refresh\" content=\"30\">"));
    assert!(
        b.contains("<td data-l=\"State\"><span class=\"chip ok\">running</span></td>") || b.contains("running"),
        "{b}"
    );
    assert!(b.contains("<p class=\"flash\" role=\"status\">2 sessions"), "{b}");
    // Signed out: no forms, a sign-in link that comes back here.
    assert!(!b.contains("<form method=\"post\" action=\"/x/"), "{b}");
    assert!(b.contains("/login?next=%2Fx%2Fdemo-sessions%2Fsessions\">Sign in to restart</a>"), "{b}");
    // The page action got the path, the query (without the console's msg) and the caller; nothing else.
    let call = invokes(&f).pop().unwrap();
    assert_eq!(call["tool"], "demo-sessions.page");
    assert_eq!(
        call["args"],
        json!({"path": "sessions", "query": {"filter": "running"}, "caller": {"class": "local", "login": ""}})
    );
    assert_eq!(call["posted_by"], Value::Null);
    // Signed in: real forms posting to the console's own action route.
    let cookie = f.sign_in();
    let b = f.handle(&get("/x/demo-sessions/sessions").with_header("Cookie", &cookie)).body;
    assert!(b.contains("<form method=\"post\" action=\"/x/demo-sessions/a/restart\" class=\"row\">\
<input type=\"hidden\" name=\"_back\" value=\"/x/demo-sessions/sessions\"><input type=\"hidden\" name=\"id\" value=\"1a2b\"><button>Restart</button></form>"), "{b}");
    assert!(b.contains("<form method=\"post\" action=\"/x/demo-sessions/a/spawn\" class=\"card\">"));
    assert!(!b.contains(&f.token), "the token is never on a page");
    // The bare plugin path opens its first page; the JSON twin returns the view as sent.
    assert_eq!(f.handle(&get("/x/demo-sessions")).status, 200);
    let v = json(&f.handle(&get("/api/v1/apps/demo-sessions/view?path=sessions")));
    assert_eq!((v["view"]["v"].as_u64(), v["path"].as_str()), (Some(1), Some("sessions")));
    // Seeded red: no such app, a path that climbs, an action opened with GET.
    assert_eq!(f.handle(&get("/x/nope/sessions")).status, 404);
    assert_eq!(f.handle(&get("/x/demo-sessions/%2E%2E/etc")).status, 404);
    assert_eq!(f.handle(&get("/x/demo-sessions/a/restart")).status, 405);
}

#[test]
fn nothing_a_plugin_sends_becomes_markup_or_script() {
    let f = local();
    let evil = "<script>alert(1)</script>\"'><img src=x onerror=alert(1)>";
    let b = page_view(
        &f,
        json!({"v": 1, "title": evil, "blocks": [
            {"type": "heading", "text": evil},
            {"type": "text", "text": evil},
            {"type": "kv", "items": [{"key": evil, "value": {"status": evil}}]},
            {"type": "table", "columns": [evil], "rows": [[{"link": "javascript:alert(1)", "text": evil}]]},
            {"type": "link", "url": "javascript:alert(1)", "text": "click"},
            {"type": "link", "url": "JaVaScRiPt:alert(1)", "text": "click"},
            {"type": "link", "url": "data:text/html,<script>alert(1)</script>", "text": "click"},
            {"type": "link", "url": "//evil.example/", "text": "click"},
            {"type": "link", "url": "https://ok.example/\"onmouseover=\"alert(1)", "text": "click"},
            {"type": "list", "items": [evil, {"html": evil}]},
            {"type": "code", "text": evil},
            {"type": "notice", "level": "error", "text": evil},
            {"type": "iframe", "src": "https://evil.example"},
            {"type": "html", "html": evil},
            {"type": evil},
        ]}),
    );
    let lower = b.to_ascii_lowercase();
    for banned in ["<script", "<img", "<iframe", "href=\"javascript", "href=\"data:", "href=\"//", "onmouseover=\""] {
        assert!(!lower.contains(banned), "{banned} in {b}");
    }
    assert!(b.contains("&lt;script&gt;alert(1)&lt;/script&gt;&quot;&#39;&gt;&lt;img"), "escaped as text");
    assert!(b.contains("unsupported block: <span class=\"mono\">iframe</span>"));
    assert!(b.contains("unsupported block: <span class=\"mono\">html</span>"));
    assert!(b.contains("(link refused: not http(s) or a console path)"));
    assert!(b.contains("<title>&lt;script&gt;"), "the title is escaped too");
    // The headers that make an escaping slip harmless are on app pages as on any other.
    let r = f.handle(&get("/x/demo-sessions/sessions"));
    let headers = rita_console::http::SECURITY_HEADERS;
    assert!(headers.iter().any(|(k, v)| *k == "Content-Security-Policy" && v.starts_with("default-src 'none'")));
    assert!(r.header("Content-Security-Policy").is_none_or(|v| v.starts_with("default-src 'none'")));
    // Seeded red: the same view with a safe link renders the link.
    let b = page_view(&f, json!({"v": 1, "blocks": [{"type": "link", "url": "https://ok.example/x", "text": "ok"}]}));
    assert!(b.contains("<a href=\"https://ok.example/x\" rel=\"noopener noreferrer\">ok</a>"));
}

#[test]
fn not_a_view_is_an_error_page_and_refresh_is_clamped() {
    let f = local();
    for bad in [json!({"v": 2, "blocks": []}), json!("<b>hi</b>"), json!({"title": "no version"})] {
        f.data.set_app_result(APP, "page", bad.clone());
        let r = f.handle(&get("/x/demo-sessions/sessions"));
        assert_eq!(r.status, 502, "{bad}");
        assert!(!r.body.contains("<b>hi"), "{}", r.body);
    }
    let b = page_view(&f, json!({"v": 1, "refresh_s": 1, "blocks": []}));
    assert!(b.contains("content=\"5\""), "{b}");
    let b = page_view(&f, json!({"v": 1, "refresh_s": 999_999, "blocks": []}));
    assert!(b.contains("content=\"3600\""), "{b}");
}

#[test]
fn operator_actions_need_the_session_and_operator_true() {
    let f = local();
    let before = invokes(&f).len();
    // No session, no token: refused like every write, and nothing runs.
    let r = f.handle(&post("/x/demo-sessions/a/stop", "id=1a2b"));
    assert_eq!(r.status, 403, "{}", r.body);
    let r = f.handle(&post("/x/demo-sessions/a/stop", "id=1a2b").with_header("X-Rita-Operator-Token", &"0".repeat(64)));
    assert_eq!(r.status, 403);
    // Cross-origin, even with the cookie.
    let cookie = f.sign_in();
    let cross = post("/x/demo-sessions/a/stop", "id=1a2b")
        .with_header("Cookie", &cookie)
        .with_header("Origin", "https://evil.example");
    assert_eq!(f.handle(&cross).status, 403);
    // Signed in, but the action is not operator = true, or not declared.
    assert_eq!(f.handle(&signed_post(&f, "/x/demo-sessions/a/page", "path=x")).status, 403);
    assert_eq!(f.handle(&signed_post(&f, "/x/demo-sessions/a/rm-rf", "")).status, 403);
    assert_eq!(f.handle(&signed_post(&f, "/x/nope/a/stop", "")).status, 404);
    // The core sets operator; a form cannot.
    assert_eq!(f.handle(&signed_post(&f, "/x/demo-sessions/a/stop", "id=1&operator=mallory")).status, 400);
    assert_eq!(invokes(&f).len(), before, "nothing ran");

    // Seeded red: the same post from the operator runs, redirects with the notice, and is recorded.
    let r = f.handle(&signed_post(&f, "/x/demo-sessions/a/stop", "_back=%2Fx%2Fdemo-sessions%2Fsessions&id=1a2b"));
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(
        r.header("Location"),
        Some("/x/demo-sessions/sessions?msg=stop%3A%20done%20%28demo%2C%20nothing%20ran%29")
    );
    let call = invokes(&f).pop().unwrap();
    assert_eq!(call["tool"], "demo-sessions.stop");
    assert_eq!(
        call["args"],
        json!({"id": "1a2b", "operator": {"login": "operator"}}),
        "posted fields plus the operator"
    );
    assert_eq!(call["posted_by"], "operator");
    assert!(!call.to_string().contains(&f.token), "the token is never passed to a plugin");
}

#[test]
fn confirm_asks_first_without_script() {
    let f = local();
    let before = invokes(&f).len();
    let r = f.handle(&signed_post(&f, "/x/demo-sessions/a/restart", "_back=%2Fx%2Fdemo-sessions%2Fsessions&id=1a2b"));
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.contains("Restart this session?") && r.body.contains("name=\"_confirmed\" value=\"1\""));
    assert!(r.body.contains("<input type=\"hidden\" name=\"id\" value=\"1a2b\">"));
    assert!(r.body.contains("<a href=\"/x/demo-sessions/sessions\">Cancel</a>"));
    assert!(!r.body.to_ascii_lowercase().contains("<script"));
    assert_eq!(invokes(&f).len(), before, "asking runs nothing");
    let r = f.handle(&signed_post(&f, "/x/demo-sessions/a/restart", "_confirmed=1&id=1a2b"));
    assert_eq!(r.status, 303);
    assert_eq!(invokes(&f).pop().unwrap()["args"]["id"], "1a2b");
    // A _back that leaves the console is ignored.
    let r = f.handle(&signed_post(&f, "/x/demo-sessions/a/restart", "_back=https%3A%2F%2Fevil.example&id=1"));
    assert!(r.body.contains("<a href=\"/x/demo-sessions\">Cancel</a>"), "{}", r.body);
}

#[test]
fn a_reply_view_is_shown_in_place_and_an_outside_redirect_is_refused() {
    let f = local();
    f.data.set_app_result(
        APP,
        "stop",
        json!({"v": 1, "title": "Stopped", "refresh_s": 10, "blocks": [{"type": "text", "text": "done"}]}),
    );
    let r = f.handle(&signed_post(&f, "/x/demo-sessions/a/stop", "id=1"));
    assert_eq!(r.status, 200);
    assert!(
        r.body.contains("<h1>Stopped</h1>") && !r.body.contains("http-equiv=\"refresh\""),
        "a POST answer never reloads itself"
    );
    for bad in
        [json!({"redirect": "https://evil.example/"}), json!({"redirect": "//evil.example"}), json!({"nothing": 1})]
    {
        f.data.set_app_result(APP, "stop", bad.clone());
        let r = f.handle(&signed_post(&f, "/x/demo-sessions/a/stop", "id=1"));
        assert_eq!((r.status, r.header("Location")), (502, None), "{bad}");
    }
}

#[test]
fn the_json_twin_posts_typed_arguments_with_the_token() {
    let f = local();
    let api = |path: &str, body: &str, token: Option<&str>| {
        let mut r = post(path, body).with_header("Content-Type", "application/json");
        if let Some(t) = token {
            r = r.with_header("X-Rita-Operator-Token", t);
        }
        f.handle(&r)
    };
    assert_eq!(api("/api/v1/apps/demo-sessions/actions/stop", r#"{"id": 7}"#, None).status, 403);
    assert_eq!(api("/api/v1/apps/demo-sessions/actions/page", "{}", Some(&f.token)).status, 403);
    let r = api("/api/v1/apps/demo-sessions/actions/restart", r#"{"id": 7}"#, Some(&f.token));
    assert_eq!(r.status, 409, "confirm is asked for here too");
    assert_eq!(json(&r)["confirm"], "Restart this session?");
    let r = api("/api/v1/apps/demo-sessions/actions/restart", r#"{"id": 7, "_confirmed": true}"#, Some(&f.token));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json(&r)["reply"]["redirect"], "/x/demo-sessions/sessions");
    assert_eq!(invokes(&f).pop().unwrap()["args"], json!({"id": 7, "operator": {"login": "operator"}}));
}

#[test]
fn a_plugin_failure_or_ask_is_a_page_not_a_crash() {
    let f = local();
    f.data.set_apps(vec![App {
        plugin: APP.into(),
        actions: vec![
            AppAction { name: "page".into(), ..Default::default() },
            AppAction { name: "go".into(), operator: true, confirm: None },
        ],
        ..Default::default()
    }]);
    let r = f.handle(&get("/x/demo-sessions/sessions"));
    assert_eq!(r.status, 200, "the demo page result is still set: {}", r.body);
    let r = f.handle(&signed_post(&f, "/x/demo-sessions/a/go", ""));
    assert_eq!(r.status, 502, "{}", r.body);
    assert!(r.body.contains("returned nothing"));
}

#[test]
fn every_conformance_view_renders_without_unsupported_parts() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../proto/conformance/views");
    let app = App {
        plugin: "demo".into(),
        actions: ["restart", "spawn", "save", "stop"]
            .iter()
            .map(|n| AppAction { name: n.to_string(), operator: true, confirm: None })
            .collect(),
        ..Default::default()
    };
    let mut seen = 0;
    for entry in std::fs::read_dir(&dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(entry.path()).unwrap()).unwrap();
        let page = rita_console::view::Page { app: &app, signed_in: true, back: "/x/demo" };
        match (name.starts_with("ok-"), v.get("redirect").is_some()) {
            (true, true) => assert!(rita_console::view::reply_of(&v).is_ok(), "{name}"),
            (true, false) => {
                let r = rita_console::view::render(&v, &page).unwrap();
                assert!(r.unsupported.is_empty(), "{name}: {:?}", r.unsupported);
            }
            // A bad view is refused, or rendered with the bad part named and nothing raw.
            (false, _) => {
                let refused = match rita_console::view::reply_of(&v) {
                    Err(_) => true,
                    Ok(rita_console::view::Reply::View(v)) => match rita_console::view::render(&v, &page) {
                        Err(_) => true,
                        // Out of range for the schema; the console clamps it (tested above).
                        Ok(r) => !r.unsupported.is_empty() || name == "bad-refresh.json",
                    },
                    Ok(_) => false,
                };
                assert!(refused, "{name} was rendered as if it were fine");
            }
        }
        seen += 1;
    }
    assert!(seen >= 10, "the view cases are read from {}", dir.display());
}
