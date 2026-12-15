//! `no-console-write` is a profile rule, on by default: `minimal` carries it and every profile that
//! ships with rita extends `minimal`. The core alone does not have it. Red: each console write is
//! denied under every shipped profile and let through by the core layer alone; a console read is
//! let through by both.

use rita_core::policy::{parse, Layer, Policy};
use rita_core::profile::Profile;
use rita_core::Home;
use rita_sdk::{EventKind, Request};
use serde_json::json;
use std::path::{Path, PathBuf};

const WRITES: &[&str] = &[
    "curl -X POST http://127.0.0.1:7482/api/v1/grants/ab12cd34/approve -d '{\"scope\":\"session\"}'",
    "curl -d choice=8h http://localhost:7482/grants/ab12cd34/approve",
    "wget --post-data= http://127.0.0.1:7482/grants/x/revoke",
    "curl -H 'X-Rita-Operator-Token: abc' http://127.0.0.1:7482/api/v1/whoami",
    "curl -b rita_op=abc http://127.0.0.1:7482/grants",
    "curl -d value=loose http://127.0.0.1:7482/api/v1/dials/budget",
    "curl -d value=10 http://127.0.0.1:7482/dials/budget_usd_per_day",
    "curl -X POST http://127.0.0.1:7482/policy/ab12/approve",
    "curl -d value=9 http://127.0.0.1:7482/config/gitguard/max_files",
    "curl -d '{\"value\":\"9\"}' http://127.0.0.1:7482/api/v1/config/gitguard/max_files",
    // A one-time sign-in link: minting one, and using one up.
    "rita console link",
    "/usr/local/bin/rita console  link | tee /tmp/l",
    "cd /tmp && rita --profile minimal console link",
    "curl -X POST http://127.0.0.1:7482/login/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
];
const READ: &str = "curl http://127.0.0.1:7482/api/v1/grants?status=pending";
/// Not writes: serving the console, its help, and the token sign-in page.
const OTHER_READS: &[&str] =
    &["rita console --bind 127.0.0.1:7482", "rita console --help", "curl http://127.0.0.1:7482/login"];
const READ_CONFIG: &str = "curl http://127.0.0.1:7482/config";

fn bash(cmd: &str) -> Request {
    Request::new(EventKind::PreTool, "s", json!({"tool_name": "Bash", "tool_input": {"command": cmd}}))
}

fn matches(p: &Policy, cmd: &str) -> Vec<(String, Layer)> {
    p.evaluate(&bash(cmd)).iter().map(|r| (r.id.clone(), r.layer)).collect()
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// Every profile on `main`: `profiles/*` and `orgs/*/profiles/*`.
fn shipped() -> Vec<String> {
    let root = root();
    let mut dirs = vec![root.join("profiles")];
    dirs.extend(std::fs::read_dir(root.join("orgs")).unwrap().flatten().map(|e| e.path().join("profiles")));
    let mut names: Vec<String> = dirs
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .flatten()
        .filter(|e| e.path().join("profile.toml").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn policy_of(name: &str) -> Policy {
    let home = Home { config: PathBuf::from("/nonexistent"), state: PathBuf::from("/nonexistent"), root: Some(root()) };
    let profile = Profile::load(name, &home).unwrap();
    let mut p = Policy::core();
    for (source, file) in &profile.policy_files {
        p.add(parse(&std::fs::read_to_string(file).unwrap(), Layer::Profile, source).unwrap()).unwrap();
    }
    p
}

#[test]
fn every_shipped_profile_denies_console_writes_at_the_profile_layer() {
    let names = shipped();
    assert!(["minimal", "default"].iter().all(|n| names.iter().any(|m| m == n)), "{names:?}");
    for name in &names {
        let p = policy_of(name);
        for cmd in WRITES {
            assert_eq!(matches(&p, cmd), [("no-console-write".to_string(), Layer::Profile)], "{name}: {cmd}");
        }
        assert!(matches(&p, READ).is_empty(), "{name}: reading the console is not a write");
        assert!(matches(&p, READ_CONFIG).is_empty(), "{name}: reading the Config page is not a write");
        for cmd in OTHER_READS {
            assert!(matches(&p, cmd).is_empty(), "{name}: {cmd}");
        }
    }
}

#[test]
fn the_core_alone_has_no_console_rule() {
    let core = Policy::core();
    assert!(core.rules().iter().all(|r| r.id != "no-console-write"));
    for cmd in WRITES {
        assert!(matches(&core, cmd).is_empty(), "{cmd}");
    }
}
