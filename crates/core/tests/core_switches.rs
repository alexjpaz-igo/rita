//! Core rules are opt-in until v1.0.0: each one names a profile switch, `secure` enforces all of
//! them, and the other shipped profiles leave them off. Red: `secure` denies `rm -rf /`, and
//! `default` lets it through.

use rita_core::policy::Policy;
use rita_core::profile::{Profile, Switch};
use rita_core::Home;
use rita_sdk::{EventKind, Request};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn load(name: &str) -> Profile {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let home = Home { config: PathBuf::from("/nonexistent"), state: PathBuf::from("/nonexistent"), root: Some(root) };
    Profile::load(name, &home).unwrap()
}

fn switches() -> BTreeSet<String> {
    Policy::core().rules().iter().filter_map(|r| r.switch.clone()).collect()
}

fn rm_rf_root(p: &Profile) -> usize {
    let (on, _, _) = Policy::core_switched(|s| p.switch(s));
    let req =
        Request::new(EventKind::PreTool, "s", json!({"tool_name": "Bash", "tool_input": {"command": "rm -rf /"}}));
    on.evaluate(&req).len()
}

#[test]
fn every_core_rule_names_a_switch() {
    assert!(Policy::core().rules().iter().all(|r| r.switch.is_some()), "a core rule without a switch is always on");
    assert_eq!(switches().len(), 4, "{:?}", switches());
}

#[test]
fn secure_enforces_every_core_rule_and_the_others_leave_them_off() {
    let secure = load("secure");
    for s in switches() {
        assert_eq!(secure.switch(&s), Some(Switch::Enforce), "secure: {s}");
    }
    assert_eq!(rm_rf_root(&secure), 1);
    for name in ["minimal", "default", "routing"] {
        let p = load(name);
        for s in switches() {
            assert_eq!(p.switch(&s), Some(Switch::Off), "{name}: {s} is off, and says so");
        }
        assert_eq!(rm_rf_root(&p), 0, "{name}");
    }
}
