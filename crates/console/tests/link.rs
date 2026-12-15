//! One-time sign-in links: good once, for five minutes, and on a tailnet bound to the login that
//! opened them. Every check is seen failing.

mod common;
use common::*;
use rita_console::tailnet::{NoTailscale, Tailscale};
use rita_console::{data, link, Config, Request, StartError, State};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

const TAILNET_HOST: &str = "100.64.0.10:7482";
const TAILNET_ORIGIN: &str = "http://100.64.0.10:7482";

fn with_links(mut cfg: Config, ts: Arc<dyn Tailscale>, dir: std::path::PathBuf) -> Fixture {
    cfg.links_dir = Some(dir.join("links"));
    cfg.session_ms = 3 * 3_600_000;
    let data = Arc::new(data::demo(T0));
    data.put_grant(pending("g1"));
    let mut st = State::new(cfg.clone(), data.clone(), ts).expect("state");
    let clock = Arc::new(AtomicI64::new(T0));
    let c = clock.clone();
    st.clock = Box::new(move || c.load(Ordering::SeqCst));
    let token = std::fs::read_to_string(&cfg.token_path).unwrap();
    Fixture { st, data, token, clock, dir }
}

fn local_links() -> Fixture {
    let dir = tmp("link-local");
    with_links(config(HOST, &dir), Arc::new(NoTailscale), dir)
}

fn tailnet_links() -> Fixture {
    let dir = tmp("link-tailnet");
    let mut cfg = config(TAILNET_HOST, &dir);
    cfg.allow_users = vec!["alice@example.com".into()];
    cfg.allow_tags = vec!["tag:ops".into()];
    with_links(cfg, stub_cli(), dir)
}

fn mint(f: &Fixture) -> String {
    link::mint(f.st.cfg.links_dir.as_deref().unwrap(), &f.token, f.clock.load(Ordering::SeqCst)).unwrap()
}

fn open(code: &str) -> Request {
    post(&format!("/login/{code}"), "").with_header("Origin", ORIGIN)
}

fn cookie_of(r: &rita_console::Response) -> String {
    r.header("Set-Cookie").expect("a session cookie").split(';').next().unwrap().to_string()
}

fn signed_in(f: &Fixture, req: Request, cookie: &str) -> bool {
    let r = rita_console::handle(&f.st, &req.with_header("Cookie", cookie));
    serde_json::from_str::<serde_json::Value>(&r.body).map(|v| v["operator"] == true).unwrap_or(false)
}

#[test]
fn a_link_signs_in_once() {
    let f = local_links();
    let code = mint(&f);
    // Opening the link shows a button and spends nothing.
    for _ in 0..2 {
        let page = f.handle(&get(&format!("/login/{code}")));
        assert_eq!(page.status, 200, "{}", page.body);
        assert!(page.body.contains(&format!("action=\"/login/{code}\"")), "{}", page.body);
    }
    let r = f.handle(&open(&code));
    assert_eq!(r.status, 303, "{}", r.body);
    let set = r.header("Set-Cookie").unwrap();
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Strict") && set.contains("Max-Age=10800"), "{set}");
    assert!(!set.contains("Secure"), "plain http on loopback: {set}");
    let cookie = cookie_of(&r);
    assert!(signed_in(&f, get("/api/v1/whoami"), &cookie));
    // The session is the operator's: a write goes through.
    let w = f.handle(&post("/grants/g1/deny", "").with_header("Origin", ORIGIN).with_header("Cookie", &cookie));
    assert_eq!(w.status, 303, "{}", w.body);
    assert_eq!(f.grant("g1").status, "denied");
    // Seeded red: the second use is refused, and so is the page for it.
    let again = f.handle(&open(&code));
    assert_eq!(again.status, 403);
    assert!(again.header("Set-Cookie").is_none());
    assert!(again.body.contains("rita console link"), "the refusal names the fix: {}", again.body);
    assert_eq!(f.handle(&get(&format!("/login/{code}"))).status, 403);
}

#[test]
fn an_expired_or_unknown_link_is_refused() {
    let f = local_links();
    let code = mint(&f);
    f.advance(link::VALID_MS - 1);
    let fresh = mint(&f);
    f.advance(1);
    let r = f.handle(&open(&code));
    assert_eq!(r.status, 403, "five minutes and it is gone");
    assert!(r.header("Set-Cookie").is_none());
    assert_eq!(f.handle(&open(&fresh)).status, 303, "a newer link still works");
    for bad in ["0".repeat(64), "abc".into(), "../../operator/operator.token".into(), code.to_uppercase()] {
        assert_ne!(f.handle(&open(&bad)).status, 303, "{bad}");
    }
    // A link from another site's page is refused before it is looked at, and stays good.
    let third = mint(&f);
    let cross = post(&format!("/login/{third}"), "").with_header("Origin", "http://evil.example");
    assert_eq!(f.handle(&cross).status, 403);
    assert_eq!(f.handle(&open(&third)).status, 303);
}

#[test]
fn a_console_without_a_links_directory_takes_no_links() {
    let f = local();
    let r = f.handle(&open(&"a".repeat(64)));
    assert_eq!(r.status, 403);
    assert!(r.body.contains("/login"), "{}", r.body);
}

#[test]
fn the_cookie_is_secure_over_https() {
    let f = local_links();
    let r = f.handle(&open(&mint(&f)).with_header("X-Forwarded-Proto", "https"));
    assert_eq!(r.status, 303);
    assert!(r.header("Set-Cookie").unwrap().contains("; Secure"));
}

/// On a tailnet the session belongs to the login that opened the link.
#[test]
fn a_tailnet_session_is_bound_to_its_login() {
    let f = tailnet_links();
    let alice = |req: Request| from(req, "100.64.0.11", TAILNET_HOST);
    let r = f.handle(&alice(post(&format!("/login/{}", mint(&f)), "")).with_header("Origin", TAILNET_ORIGIN));
    assert_eq!(r.status, 303, "{}", r.body);
    let cookie = cookie_of(&r);
    assert!(signed_in(&f, alice(get("/api/v1/whoami")), &cookie));
    // Seeded red: the same cookie from an allowed tagged node, or from this machine, is not a session.
    assert!(!signed_in(&f, from(get("/api/v1/whoami"), "100.64.0.13", TAILNET_HOST), &cookie));
    assert!(!signed_in(&f, from(get("/api/v1/whoami"), "127.0.0.1", "127.0.0.1:7482"), &cookie));
    let write = |peer: &str| {
        let req = from(post("/grants/g1/deny", ""), peer, TAILNET_HOST);
        f.handle(&req.with_header("Origin", TAILNET_ORIGIN).with_header("Cookie", &cookie)).status
    };
    assert_eq!(write("100.64.0.13"), 403);
    assert_eq!(f.grant("g1").status, "pending");
    assert_eq!(write("100.64.0.11"), 303);
    assert_eq!(f.grant("g1").status, "denied");
}

#[test]
fn a_session_longer_than_a_day_does_not_start() {
    let dir = tmp("link-long");
    let mut cfg = config(HOST, &dir);
    cfg.session_ms = 24 * 3_600_000 + 1;
    let e =
        State::new(cfg.clone(), Arc::new(rita_console::MemoryData::default()), Arc::new(NoTailscale)).err().unwrap();
    assert!(matches!(&e, StartError::Other(m) if m.contains("at most 24")), "{e}");
    cfg.session_ms = 24 * 3_600_000;
    assert!(State::new(cfg, Arc::new(rita_console::MemoryData::default()), Arc::new(NoTailscale)).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}
