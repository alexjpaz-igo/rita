//! Every page renders, on a phone and in dark mode, with no script and nothing unescaped.

mod common;
use common::*;
use rita_console::data::{
    Dial, EvalRun, EvalScenario, EvalSuite, Evals, Grant, ImproveStep, PluginRow, ResourceRow, RuleRow, SpendRow, Usage,
};

const PAGES: &[(&str, &str)] = &[
    ("/activity", "Activity"),
    ("/grants", "Grants"),
    ("/rules", "Rules"),
    ("/usage", "Usage"),
    ("/dials", "Dials"),
    ("/config", "Config"),
    ("/evals", "Evals"),
    ("/plugins", "Plugins"),
    ("/login", "Sign in"),
];

#[test]
fn each_page_renders_with_the_shared_frame() {
    let f = local();
    for (path, title) in PAGES {
        let r = f.handle(&get(path));
        assert_eq!(r.status, 200, "{path}");
        assert_eq!(r.content_type, "text/html; charset=utf-8");
        let b = &r.body;
        assert!(b.starts_with("<!doctype html><html lang=\"en\">"), "{path}");
        assert!(b.contains(&format!("<title>{title} · rita</title>")), "{path}");
        assert!(b.contains(&format!("<h1>{title}</h1>")), "{path}");
        // Usable on a phone: a viewport, and tables that fold into labelled cards when narrow.
        assert!(b.contains("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">"), "{path}");
        assert!(b.contains("@media (max-width:40rem)") && b.contains("content:attr(data-l)"), "{path}");
        // Dark mode follows the device.
        assert!(b.contains("<meta name=\"color-scheme\" content=\"light dark\">"), "{path}");
        assert!(b.contains("@media (prefers-color-scheme:dark)"), "{path}");
        // No script, no outside resource.
        let lower = b.to_ascii_lowercase();
        for banned in ["<script", "javascript:", " onclick", " onload", "src=\"http", "@import", "url("] {
            assert!(!lower.contains(banned), "{path} contains {banned}");
        }
        // The only links out are the ones app plugins declare, and they carry no referrer or opener.
        for (i, _) in lower.match_indices("href=\"http") {
            let tag = &lower[i..lower[i..].find('>').map_or(lower.len(), |e| i + e)];
            assert!(tag.contains("rel=\"noopener noreferrer\""), "{path}: {tag}");
        }
        for (href, label) in rita_console::pages::NAV {
            assert!(b.contains(&format!("<a href=\"{href}\"")) && b.contains(label), "{path} nav {href}");
        }
    }
    let r = f.handle(&get("/"));
    assert_eq!((r.status, r.header("Location")), (303, Some("/activity")));
    let r = f.handle(&get("/nope"));
    assert_eq!(r.status, 404);
    assert!(r.body.contains("<h1>Not Found</h1>"));
    assert_eq!(f.handle(&get("/api/v1/nope")).content_type, "application/json");
}

#[test]
fn activity_shows_sessions_decisions_and_what_needs_the_operator() {
    let f = local();
    let b = f.handle(&get("/activity")).body;
    assert!(b.contains("Needs you:") && b.contains("2 pending grants"), "the pending strip");
    assert!(b.contains("http-equiv=\"refresh\""), "it keeps itself current");
    for want in [
        "s-demo-1",
        "s-demo-2",
        "laptop",
        "example/app",
        "no-force-push",
        "gitguard",
        "op-cli",
        ">deny<",
        ">ask<",
        ">allow<",
    ] {
        assert!(b.contains(want), "missing {want}");
    }
    assert!(b.contains("2026-12-12 16:59:05Z"), "times are shown in UTC");
    let only = f.handle(&get("/activity?session=s-demo-2&decision=ask")).body;
    assert!(only.contains("no-op-cli") && !only.contains("no-force-push"));
    let empty = f.handle(&get("/activity?decision=granted")).body;
    assert!(empty.contains("Nothing recorded yet."));
}

#[test]
fn grants_shows_each_pending_ask_and_the_buttons_only_to_the_operator() {
    let f = local();
    let b = f.handle(&get("/grants")).body;
    for want in ["op-cli", "no-op-cli", "Bash ran op whoami", "s-1", "Requested", "30m, 2m ago", "this session", "g1"] {
        assert!(b.contains(want), "missing {want}");
    }
    assert!(!b.contains("<form method=\"post\" action=\"/grants/"), "no buttons when read-only");
    assert!(b.contains("Sign in with the operator token"));
    assert!(b.contains("read-only"));
    let cookie = f.sign_in();
    let b = f.handle(&get("/grants").with_header("Cookie", &cookie)).body;
    assert!(b.contains("action=\"/grants/g1/approve\"") && b.contains("action=\"/grants/g1/deny\""));
    assert!(b.contains("<option value=\"30m\" selected>"), "the requested duration is preselected");
    assert!(b.contains("<option value=\"8h\">8 hours (the most)</option>"));
    assert!(!b.contains("24h"), "nothing longer than the cap is offered");
    assert!(!b.contains("http-equiv=\"refresh\""), "a form is not reloaded under the operator");
    f.handle(&post("/grants/g1/approve", "choice=30m").with_header("Cookie", &cookie).with_header("Origin", ORIGIN));
    let b = f.handle(&get("/grants?msg=Grant%20op-cli%20approved.").with_header("Cookie", &cookie)).body;
    assert!(b.contains("role=\"status\">Grant op-cli approved.</p>"));
    assert!(b.contains("action=\"/grants/g1/revoke\"") && b.contains("in 30m") && b.contains("every session"));
}

#[test]
fn rules_usage_dials_and_plugins_show_their_data() {
    let f = local();
    f.data.set_rules(vec![RuleRow {
        id: "cp-no-foo".into(),
        layer: "control-plane".into(),
        hash: "abc123".into(),
        decision: "deny".into(),
        devices: vec![("laptop".into(), "ok".into()), ("desktop".into(), "missing".into())],
        conflicts_with: "profile-foo".into(),
        ..Default::default()
    }]);
    let b = f.handle(&get("/rules")).body;
    for want in ["cp-no-foo", "control-plane", "abc123", ">missing<", "Drift:", "profile-foo"] {
        assert!(b.contains(want), "rules: missing {want}");
    }
    f.data.set_usage(Usage {
        spend: vec![
            SpendRow {
                day: "2026-01-02".into(),
                plugin: "router".into(),
                model: "model-a".into(),
                purpose: "review".into(),
                input_tokens: 1_200_000,
                output_tokens: 3400,
                usd: 1.25,
                list_price: false,
                unpriced_calls: 0,
            },
            SpendRow {
                day: "2026-01-02".into(),
                plugin: "learn".into(),
                model: "model-b".into(),
                purpose: "improve".into(),
                input_tokens: 10,
                output_tokens: 5,
                usd: 0.5,
                list_price: true,
                unpriced_calls: 0,
            },
        ],
        resources: vec![ResourceRow {
            day: "2026-01-02".into(),
            plugin: "router".into(),
            calls: 7,
            cpu_ms: Some(1500),
            peak_rss_kb: Some(20_480),
            timeouts: 2,
            errors: 1,
            ..Default::default()
        }],
    });
    let b = f.handle(&get("/usage")).body;
    for want in [
        "$1.75",
        "1,200,010",
        "model-a",
        "review",
        "improve",
        "list price",
        "1.5 s",
        "20.0 MB",
        "2 timeouts",
        "1 errors",
        "2026-01-02",
    ] {
        assert!(b.contains(want), "usage: missing {want}");
    }
    let b = f.handle(&get("/dials")).body;
    for want in [
        "guardrails",
        "autonomy",
        "budget",
        "context",
        "routing",
        "learning",
        "Preflight once, then run",
        "budget.per_day_usd",
        "cannot be changed from the console",
    ] {
        assert!(b.contains(want), "dials: missing {want}");
    }
    assert!(!b.contains("action=\"/dials/"), "no controls when read-only");
    let cookie = f.sign_in();
    let b = f.handle(&get("/dials").with_header("Cookie", &cookie)).body;
    assert!(b.contains("action=\"/dials/autonomy\"") && b.contains("action=\"/dials/budget\""));
    assert!(!b.contains("action=\"/dials/guardrails\""), "the guardrails dial has no control");
    assert!(b.contains("value=\"loose\" disabled"), "raising the budget is not offered");
    assert!(b.contains("value=\"tight\" required"), "lowering it is");
    f.data.set_plugins(vec![PluginRow {
        name: "scout".into(),
        version: "1.2.3".into(),
        enabled: false,
        kinds: vec!["skill".into()],
        capabilities: vec!["network: example.com".into()],
        health: "failing".into(),
        health_detail: "exit 3".into(),
        declared_context_tokens: 1800,
        measured_context_tokens: Some(2400),
    }]);
    let b = f.handle(&get("/plugins")).body;
    for want in [
        "scout",
        "1.2.3",
        ">disabled<",
        "network: example.com",
        ">failing<",
        "exit 3",
        "2,400 measured / 1,800 declared",
        ">over<",
    ] {
        assert!(b.contains(want), "plugins: missing {want}");
    }
    assert_eq!(json(&f.handle(&get("/api/v1/plugins")))["plugins"][0]["over_declared"], true);
}

/// Seeded red: markup in any stored value is shown as text on every page.
#[test]
fn stored_values_never_become_markup() {
    let f = local();
    let x = "<script>alert(1)</script>\"'><img src=x onerror=alert(2)>";
    let mut rec = record("deny", x);
    (rec.session, rec.device, rec.repo, rec.tool, rec.rule, rec.plugin, rec.grant, rec.layer, rec.event) =
        (x.into(), x.into(), x.into(), x.into(), x.into(), x.into(), x.into(), x.into(), x.into());
    f.data.push_activity(rec);
    f.data.put_grant(Grant {
        id: x.into(),
        name: x.into(),
        rule: x.into(),
        reason: x.into(),
        session: Some(x.into()),
        status: "pending".into(),
        ..Default::default()
    });
    f.data.put_grant(Grant {
        id: "a".into(),
        name: x.into(),
        rule: x.into(),
        decided_by: x.into(),
        status: "active".into(),
        expires_ms: Some(T0 + 1000),
        ..Default::default()
    });
    f.data.put_grant(Grant {
        id: "d".into(),
        name: x.into(),
        rule: x.into(),
        decided_by: x.into(),
        status: "denied".into(),
        ..Default::default()
    });
    f.data.set_rules(vec![RuleRow {
        id: x.into(),
        layer: x.into(),
        hash: x.into(),
        decision: x.into(),
        grant: x.into(),
        plugin: x.into(),
        source: x.into(),
        devices: vec![(x.into(), x.into())],
        conflicts_with: x.into(),
    }]);
    f.data.set_usage(Usage {
        spend: vec![SpendRow {
            day: x.into(),
            plugin: x.into(),
            model: x.into(),
            purpose: x.into(),
            ..Default::default()
        }],
        resources: vec![ResourceRow { day: x.into(), plugin: x.into(), ..Default::default() }],
    });
    f.data.set_dials(vec![Dial {
        name: x.into(),
        levels: vec![x.into(), "b".into()],
        value: x.into(),
        low: x.into(),
        high: x.into(),
        changes: x.into(),
        keys: vec![(x.into(), x.into())],
        free: false,
    }]);
    f.data.set_evals(Evals {
        suites: vec![EvalSuite {
            name: x.into(),
            source: x.into(),
            model: x.into(),
            note: x.into(),
            scenarios: vec![EvalScenario {
                id: x.into(),
                route: x.into(),
                layer: x.into(),
                outcome: x.into(),
                failed_checks: vec![x.into()],
                ..Default::default()
            }],
            ..Default::default()
        }],
        history: vec![ImproveStep {
            at: x.into(),
            candidate: x.into(),
            kind: x.into(),
            verdict: x.into(),
            reason: x.into(),
            deltas: vec![(x.into(), 0.1)],
            gate_failed: vec![x.into()],
            ..Default::default()
        }],
        runs: vec![EvalRun {
            session: x.into(),
            tool: x.into(),
            decision: x.into(),
            reason: x.into(),
            ..Default::default()
        }],
        missing: vec![x.into()],
    });
    f.data.set_plugins(vec![PluginRow {
        name: x.into(),
        version: x.into(),
        kinds: vec![x.into()],
        capabilities: vec![x.into()],
        health: x.into(),
        health_detail: x.into(),
        ..Default::default()
    }]);
    let cookie = f.sign_in();
    let enc = rita_console::http::percent_encode(x);
    for path in ["/activity", "/grants", "/rules", "/usage", "/dials", "/evals", "/plugins", "/login", "/nope"] {
        for target in [path.to_string(), format!("{path}?msg={enc}&session={enc}&decision={enc}&next={enc}")] {
            for req in [get(&target), get(&target).with_header("Cookie", &cookie)] {
                let b = f.handle(&req).body.to_ascii_lowercase();
                assert!(!b.contains("<script"), "{target}: a script tag got through");
                assert!(!b.contains("<img"), "{target}: an img tag got through");
                assert!(!b.contains("\"'>"), "{target}: a quote broke out of an attribute");
            }
        }
    }
    assert!(f.handle(&get("/grants")).body.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    // A failed sign-in does not echo markup either, and an off-site next is dropped.
    let r = f.handle(&post("/login", &format!("token={enc}&next={enc}")));
    assert_eq!(r.status, 403);
    assert!(!r.body.contains("<script") && r.body.contains("name=\"next\" value=\"/activity\""));
}

#[test]
fn an_unreachable_store_is_shown_as_unavailable() {
    let f = local();
    f.data.set_down(true);
    for (path, _) in &PAGES[..6] {
        let r = f.handle(&get(path));
        assert_eq!(r.status, 503, "{path}");
        assert!(r.body.contains("the store did not answer"), "{path}");
    }
    assert_eq!(f.handle(&get("/healthz")).status, 200, "the console itself is up");
    assert_eq!(f.handle(&get("/login")).status, 200);
}
