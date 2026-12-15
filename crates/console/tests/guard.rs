//! Host, Origin, the operator token and the tailnet allowlist. Every check here is seen failing.

mod common;
use common::*;
use rita_console::tailnet::{CliTailscale, NoTailscale};
use rita_console::{BindClass, ConsoleData, MemoryData, StartError, State};
use std::sync::Arc;
use std::time::Duration;

const WRITES: &[(&str, &str)] = &[
    ("/grants/g1/approve", "choice=30m"),
    ("/grants/g1/deny", ""),
    ("/grants/g1/revoke", ""),
    ("/dials/autonomy", "value=preflight"),
    ("/config/notify/max_per_hour", "value=6"),
    ("/config/notify", "key=retries&value=3"),
    ("/api/v1/grants/g1/approve", r#"{"scope":"duration","duration_ms":1800000}"#),
    ("/api/v1/grants/g1/deny", "{}"),
    ("/api/v1/grants/g1/revoke", "{}"),
    ("/api/v1/dials/autonomy", r#"{"value":"preflight"}"#),
    ("/api/v1/config/notify/max_per_hour", r#"{"value":"6"}"#),
];

fn untouched(f: &Fixture) {
    assert_eq!(f.grant("g1").status, "pending");
    assert_eq!(f.data.dials().unwrap().iter().find(|d| d.name == "autonomy").unwrap().value, "ask-each");
    assert!(f.data.events().is_empty(), "{:?}", f.data.events());
}

#[test]
fn a_foreign_or_missing_host_is_misdirected() {
    let f = local();
    for path in ["/activity", "/healthz", "/api/v1/grants", "/login"] {
        assert_eq!(f.handle(&get(path)).status, 200, "{path}");
        let evil = from(get(path), "127.0.0.1", "evil.example");
        assert_eq!(f.handle(&evil).status, 421, "{path}");
        let rebind = from(get(path), "127.0.0.1", "evil.example:7482");
        assert_eq!(f.handle(&rebind).status, 421, "{path}");
        let wrong_port = from(get(path), "127.0.0.1", "127.0.0.1:9999");
        assert_eq!(f.handle(&wrong_port).status, 421, "{path}");
        let mut none = get(path);
        none.headers.clear();
        assert_eq!(f.handle(&none).status, 421, "{path}");
        let twice = get(path).with_header("Host", "evil.example");
        assert_eq!(f.handle(&twice).status, 421, "{path}");
    }
    assert_eq!(f.handle(&from(get("/activity"), "127.0.0.1", "localhost:7482")).status, 200);
    assert_eq!(f.handle(&from(get("/activity"), "::1", "[::1]:7482")).status, 200);
}

#[test]
fn an_extra_host_is_answered_only_when_configured() {
    let dir = tmp("hosts");
    let mut cfg = config(HOST, &dir);
    assert_eq!(
        rita_console::handle(
            &State::new(cfg.clone(), Arc::new(MemoryData::default()), Arc::new(NoTailscale)).unwrap(),
            &from(get("/activity"), "127.0.0.1", "box.tail0000.ts.net")
        )
        .status,
        421
    );
    cfg.extra_hosts = vec!["box.tail0000.ts.net".into()];
    let st = State::new(cfg, Arc::new(MemoryData::default()), Arc::new(NoTailscale)).unwrap();
    assert_eq!(rita_console::handle(&st, &from(get("/activity"), "127.0.0.1", "box.tail0000.ts.net")).status, 200);
    let _ = std::fs::remove_dir_all(dir);
}

/// Seeded red: a write from another site's page is refused even with the right token.
#[test]
fn a_foreign_origin_cannot_write() {
    let f = local();
    let cookie = f.sign_in();
    for (path, body) in WRITES {
        for origin in ["http://evil.example", "https://evil.example:7482", "null", "http://127.0.0.1:9999", ""] {
            let r = f
                .handle(&post(path, body).with_header("Origin", origin).with_header("X-Rita-Operator-Token", &f.token));
            assert_eq!(r.status, 403, "{path} from {origin:?}: {}", r.body);
            let r = f.handle(&post(path, body).with_header("Origin", origin).with_header("Cookie", &cookie));
            assert_eq!(r.status, 403, "{path} from {origin:?} with the cookie");
        }
        let r = f.handle(
            &post(path, body)
                .with_header("Sec-Fetch-Site", "cross-site")
                .with_header("X-Rita-Operator-Token", &f.token),
        );
        assert_eq!(r.status, 403, "{path} cross-site");
    }
    untouched(&f);
    // The same write from this site goes through.
    let r = f.handle(&post("/grants/g1/deny", "").with_header("Origin", ORIGIN).with_header("Cookie", &cookie));
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(f.grant("g1").status, "denied");
}

/// Seeded red: loopback alone never authorises a write. No token, no change.
#[test]
fn a_write_without_the_operator_token_fails() {
    let f = local();
    for (path, body) in WRITES {
        let r = f.handle(&post(path, body));
        assert_eq!(r.status, 403, "{path} with nothing: {}", r.body);
        assert!(r.body.contains("operator token"), "{path}: {}", r.body);
        let r = f.handle(&post(path, body).with_header("Origin", ORIGIN));
        assert_eq!(r.status, 403, "{path} with a good Origin only");
        for wrong in ["", "0", &"0".repeat(64), &f.token[..63]] {
            let r = f.handle(&post(path, body).with_header("X-Rita-Operator-Token", wrong));
            assert_eq!(r.status, 403, "{path} with a wrong token {wrong:?}");
            let r = f.handle(&post(path, body).with_header("Authorization", &format!("Bearer {wrong}")));
            assert_eq!(r.status, 403, "{path} with a wrong bearer {wrong:?}");
        }
        let r = f.handle(&post(path, body).with_header("Cookie", "rita_op=guess").with_header("Origin", ORIGIN));
        assert_eq!(r.status, 403, "{path} with a made-up cookie");
        // Headers a local process can forge buy nothing.
        let forged = post(path, body)
            .with_header("Tailscale-User-Login", "alice@example.com")
            .with_header("X-Forwarded-For", "100.64.0.11")
            .with_header("Origin", ORIGIN);
        assert_eq!(f.handle(&forged).status, 403, "{path} with forged identity headers");
    }
    untouched(&f);
}

#[test]
fn the_token_in_a_header_or_the_login_cookie_authorises_a_write() {
    let f = local();
    let r = f
        .handle(&post("/api/v1/dials/autonomy", r#"{"value":"batch"}"#).with_header("X-Rita-Operator-Token", &f.token));
    assert_eq!(r.status, 200, "{}", r.body);
    // Authorised: the request is taken. (A move up loosens, so it waits for approval; see grants.rs.)
    assert_eq!(json(&r)["requested"], "batch");
    let r = f.handle(
        &post("/api/v1/dials/autonomy", r#"{"value":"preflight"}"#)
            .with_header("Authorization", &format!("Bearer {}", f.token)),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let cookie = f.sign_in();
    // Seeded red: the cookie without an Origin is not enough.
    let r = f.handle(&post("/grants/g1/approve", "choice=30m").with_header("Cookie", &cookie));
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(f.grant("g1").status, "pending");
    let r = f
        .handle(&post("/grants/g1/approve", "choice=30m").with_header("Cookie", &cookie).with_header("Origin", ORIGIN));
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(f.grant("g1").status, "active");
}

#[test]
fn signing_in_needs_the_token_and_the_session_ends() {
    let f = local();
    for wrong in ["", "nope", &"0".repeat(64)] {
        let r = f.handle(&post("/login", &format!("token={wrong}")));
        assert_eq!(r.status, 403, "{wrong:?}");
        assert!(r.header("Set-Cookie").is_none());
    }
    let r = f.handle(&post("/login", &format!("token={}&next=//evil.example/x", f.token)));
    assert_eq!(r.status, 303);
    assert_eq!(r.header("Location"), Some("/activity"), "an off-site next is ignored");
    let set = r.header("Set-Cookie").unwrap();
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Strict") && set.contains("Path=/"), "{set}");
    assert!(!set.contains(&f.token), "the cookie is a session id, not the token");
    let cookie = set.split(';').next().unwrap().to_string();
    let write = |f: &Fixture| {
        f.handle(
            &post("/api/v1/dials/context", r#"{"value":"mixed"}"#)
                .with_header("Cookie", &cookie)
                .with_header("Origin", ORIGIN),
        )
        .status
    };
    assert_eq!(write(&f), 200);
    // Twelve hours later the session is over.
    f.advance(12 * 3_600_000);
    assert_eq!(write(&f), 403);
    // Signing out ends a live session at once.
    let cookie2 = f.sign_in();
    let out = f.handle(&post("/logout", "").with_header("Cookie", &cookie2).with_header("Origin", ORIGIN));
    assert_eq!(out.status, 303);
    let r = f.handle(&post("/grants/g1/deny", "").with_header("Cookie", &cookie2).with_header("Origin", ORIGIN));
    assert_eq!(r.status, 403);
}

#[test]
fn reads_are_open_on_loopback_and_a_get_never_changes_anything() {
    let f = local();
    for path in [
        "/activity",
        "/grants",
        "/rules",
        "/usage",
        "/dials",
        "/config",
        "/plugins",
        "/api/v1/activity",
        "/api/v1/grants",
        "/api/v1/grants/g1",
        "/api/v1/rules",
        "/api/v1/usage",
        "/api/v1/dials",
        "/api/v1/config",
        "/api/v1/plugins",
        "/api/v1/whoami",
    ] {
        assert_eq!(f.handle(&get(path)).status, 200, "{path}");
    }
    for (path, _) in WRITES {
        let r = f.handle(&get(path).with_header("X-Rita-Operator-Token", &f.token));
        assert_eq!(r.status, 404, "GET {path}");
    }
    for method in ["PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"] {
        let mut r = post("/api/v1/grants/g1/approve", "{}").with_header("X-Rita-Operator-Token", &f.token);
        r.method = method.into();
        assert_eq!(f.handle(&r).status, 405, "{method}");
    }
    untouched(&f);
    let who = json(&f.handle(&get("/api/v1/whoami")));
    assert_eq!((who["class"].as_str(), who["operator"].as_bool()), (Some("local"), Some(false)));
}

#[test]
fn a_peer_outside_loopback_and_tailnet_is_refused() {
    let f = local();
    for peer in ["192.168.1.5", "10.0.0.9", "203.0.113.7", "2001:db8::1", "100.128.0.1"] {
        assert_eq!(f.handle(&from(get("/activity"), peer, HOST)).status, 403, "{peer}");
    }
    // With no tailscale, a tailnet-range peer cannot be resolved, so it is refused too.
    assert_eq!(f.handle(&from(get("/activity"), "100.64.0.11", HOST)).status, 403);
}

const TS_HOST: &str = "100.64.0.10:7482";

#[test]
fn tailnet_callers_are_resolved_with_whois_against_the_allowlist() {
    let f = tailnet(&[]);
    assert_eq!(f.st.class, BindClass::Tailnet);
    let ask = |peer: &str| f.handle(&from(get("/api/v1/whoami"), peer, TS_HOST));
    let alice = ask("100.64.0.11");
    assert_eq!(alice.status, 200, "{}", alice.body);
    let who = json(&alice);
    assert_eq!(
        (who["class"].as_str(), who["login"].as_str(), who["node"].as_str()),
        (Some("tailnet"), Some("alice@example.com"), Some("laptop"))
    );
    assert_eq!(f.handle(&from(get("/grants"), "100.64.0.11", TS_HOST)).status, 200);
    // Seeded red: a user who is not listed, a peer whois does not know, an unreadable answer and
    // a tagged node with no allowed tag are all refused.
    for (peer, why) in [
        ("100.64.0.12", "mallory is not on the allowlist"),
        ("100.64.0.99", "whois exits 1"),
        ("100.64.0.14", "whois output is not JSON"),
        ("100.64.0.13", "tagged node, no tag allowed"),
    ] {
        let r = ask(peer);
        assert_eq!(r.status, 403, "{peer}: {why}");
        assert_eq!(f.handle(&from(get("/grants"), peer, TS_HOST)).status, 403, "{peer} page");
    }
    assert!(ask("100.64.0.12").body.contains("allowlist"));
    // This machine's own tailnet address is local, like loopback: it can read.
    assert_eq!(json(&ask("100.64.0.10"))["class"], "local");
    // The mapped form of an address is the same address.
    assert_eq!(ask("::ffff:100.64.0.11").status, 200);
    assert_eq!(ask("::ffff:100.64.0.12").status, 403);
}

#[test]
fn a_tagged_node_is_allowed_only_by_an_allowed_tag() {
    let f = tailnet(&["tag:ops"]);
    let r = f.handle(&from(get("/api/v1/whoami"), "100.64.0.13", TS_HOST));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json(&r)["node"], "ops-box");
    assert_eq!(f.handle(&from(get("/api/v1/whoami"), "100.64.0.12", TS_HOST)).status, 403);
}

#[test]
fn a_whois_that_never_answers_is_a_refusal() {
    let dir = tmp("hang");
    let mut cfg = config("100.64.0.10:7482", &dir);
    cfg.allow_users = vec!["alice@example.com".into()];
    let ts = Arc::new(CliTailscale { cmd: stub(), timeout: Duration::from_millis(1500) });
    let mut st = State::new(cfg, Arc::new(MemoryData::default()), ts).unwrap();
    st.tailscale = Arc::new(CliTailscale { cmd: stub(), timeout: Duration::from_millis(200) });
    let started = std::time::Instant::now();
    assert_eq!(rita_console::handle(&st, &from(get("/activity"), "100.64.0.15", TS_HOST)).status, 403);
    assert!(started.elapsed() < Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(dir);
}

/// Seeded red: being on the allowlist lets a tailnet user read. Writing still needs the token.
#[test]
fn a_tailnet_user_still_needs_the_token_to_write() {
    let f = tailnet(&[]);
    let origin = "http://100.64.0.10:7482";
    let r = f.handle(
        &from(post("/api/v1/grants/g1/approve", r#"{"scope":"session"}"#), "100.64.0.11", TS_HOST)
            .with_header("Origin", origin),
    );
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(f.grant("g1").status, "pending");
    // The token does not help a caller who is not on the allowlist.
    let r = f.handle(
        &from(post("/api/v1/grants/g1/approve", r#"{"scope":"session"}"#), "100.64.0.12", TS_HOST)
            .with_header("X-Rita-Operator-Token", &f.token),
    );
    assert_eq!(r.status, 403);
    assert_eq!(f.grant("g1").status, "pending");
    let r = f.handle(
        &from(post("/api/v1/grants/g1/approve", r#"{"scope":"session"}"#), "100.64.0.11", TS_HOST)
            .with_header("X-Rita-Operator-Token", &f.token)
            .with_header("Origin", origin),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(f.grant("g1").decided_by, "alice@example.com");
}

#[test]
fn a_forwarded_login_can_only_narrow_what_loopback_may_read() {
    let dir = tmp("serve");
    let mut cfg = config(HOST, &dir);
    cfg.allow_users = vec!["alice@example.com".into()];
    let st = State::new(cfg, Arc::new(MemoryData::default()), Arc::new(NoTailscale)).unwrap();
    let as_user =
        |login: &str| rita_console::handle(&st, &get("/activity").with_header("Tailscale-User-Login", login)).status;
    assert_eq!(as_user("alice@example.com"), 200);
    assert_eq!(as_user("mallory@example.com"), 403);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_tailnet_bind_needs_a_confirmed_address_and_an_allowlist() {
    let dir = tmp("start");
    let data = || Arc::new(MemoryData::default());
    let mut cfg = config("100.64.0.10:7482", &dir);
    // Seeded red: an empty allowlist never means everybody.
    let err = State::new(cfg.clone(), data(), stub_cli()).err().unwrap();
    assert!(matches!(&err, StartError::Other(m) if m.contains("empty allowlist")), "{err}");
    cfg.allow_users = vec!["alice@example.com".into()];
    assert!(State::new(cfg.clone(), data(), stub_cli()).is_ok());
    // Seeded red: with no tailscale to confirm it, the same address is refused.
    let err = State::new(cfg.clone(), data(), Arc::new(NoTailscale)).err().unwrap();
    assert!(matches!(&err, StartError::Bind(m) if m.contains("could not confirm")), "{err}");
    assert_eq!(err.exit_code(), 2);
    // Seeded red: another node's tailnet address is refused.
    cfg.bind = "100.64.0.11:7482".parse().unwrap();
    let err = State::new(cfg.clone(), data(), stub_cli()).err().unwrap();
    assert!(matches!(&err, StartError::Bind(m) if m.contains("does not list it")), "{err}");
    std::fs::remove_dir_all(dir.join("operator")).unwrap();
    for addr in ["0.0.0.0:7482", "192.168.1.10:7482", "10.0.0.5:7482", "8.8.8.8:80", "[::]:7482", "203.0.113.7:443"] {
        cfg.bind = addr.parse().unwrap();
        let err = State::new(cfg.clone(), data(), stub_cli()).err().unwrap();
        assert_eq!(err.exit_code(), 2, "{addr}");
        assert!(rita_console::start(cfg.clone(), data(), stub_cli()).is_err(), "{addr}");
    }
    assert!(!dir.join("operator").exists(), "a refused bind creates nothing");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn over_a_real_socket_the_guard_and_the_security_headers_hold() {
    let dir = tmp("socket");
    let mut running =
        rita_console::start(config("127.0.0.1:0", &dir), Arc::new(rita_console::data::demo(T0)), Arc::new(NoTailscale))
            .unwrap();
    let addr = running.addr;
    let host = addr.to_string();
    let (status, head, body) = http_get(addr, "/healthz", &host);
    assert_eq!(status, 200, "{head}");
    assert!(body.contains("\"ok\":true"));
    for h in [
        "Content-Security-Policy: default-src 'none'",
        "X-Content-Type-Options: nosniff",
        "Cache-Control: no-store",
        "Referrer-Policy: same-origin",
    ] {
        assert!(head.contains(h), "missing {h} in {head}");
    }
    assert_eq!(http_get(addr, "/activity", &host).0, 200);
    assert_eq!(http_get(addr, "/activity", "evil.example").0, 421);
    assert_eq!(http_get(addr, "/activity", &format!("localhost:{}", addr.port())).0, 200);
    assert_eq!(http_post(addr, "/grants/g-demo-1/deny", &host, &[], "").0, 403);
    assert_eq!(http_post(addr, "/grants/g-demo-1/deny", &host, &[("Origin", "http://evil.example")], "").0, 403);
    assert_eq!(http(addr, &format!("GET / HTTP/1.1\r\nHost: {host}\r\nX: {}\r\n\r\n", "a".repeat(9000))).0, 431);
    assert_eq!(http(addr, "nonsense\r\n\r\n").0, 400);
    let token = std::fs::read_to_string(dir.join("operator/operator.token")).unwrap();
    let (status, _, body) =
        http_post(addr, "/api/v1/grants/g-demo-1/deny", &host, &[("X-Rita-Operator-Token", &token)], "");
    assert_eq!(status, 200, "{body}");
    running.stop();
    // Another test forking a child can hold a copy of the listening socket for an instant, so allow a moment.
    let closed = (0..40).any(|_| {
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_err() || {
            std::thread::sleep(Duration::from_millis(50));
            false
        }
    });
    assert!(closed, "the console stopped listening");
    let _ = std::fs::remove_dir_all(dir);
}
