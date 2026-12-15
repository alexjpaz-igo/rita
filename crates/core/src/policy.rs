//! Deny-only layered policy.
//!
//! Rules live in four layers: core, profile, plugin, control plane. Every layer is evaluated and
//! the strictest answer wins, so a lower layer can add a rule but can never remove or loosen one
//! from above. The only decision a rule can carry is `deny`; a rule that names a `grant` is a deny
//! the operator may lift, which the engine turns into an ask.

use crate::profile::Switch;
use regex::Regex;
use rita_sdk::{EventKind, Request};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

pub const CORE_POLICY: &str = include_str!("../data/policy.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    Core,
    Profile,
    Plugin,
    ControlPlane,
}

impl Layer {
    pub fn parse(s: &str) -> Option<Layer> {
        [Layer::Core, Layer::Profile, Layer::Plugin, Layer::ControlPlane].into_iter().find(|l| l.as_str() == s)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Layer::Core => "core",
            Layer::Profile => "profile",
            Layer::Plugin => "plugin",
            Layer::ControlPlane => "control_plane",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    id: String,
    #[serde(default)]
    event: Option<String>,
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    field: Option<String>,
    #[serde(default)]
    pattern: Option<String>,
    decision: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    fix: Option<String>,
    #[serde(default)]
    grant: Option<String>,
    #[serde(default)]
    switch: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

/// What the virtual field `argv` is matched against: one line per simple command of a shell
/// command line, as `program arg arg ...` with quotes removed, the program's directory dropped and
/// wrappers (`sudo`, `env X=1`) skipped. `bash -c '...'` and `eval` are looked into. A pattern
/// anchored with `^` therefore matches the program that runs, not text that mentions it.
pub fn argv_lines(command: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for words in rita_sdk::shell::simple_commands(command) {
        let Some(at) = rita_sdk::shell::program_index(&words) else { continue };
        // Behind a wrapper the program may sit after the wrapper's own arguments (`env -u X prog`),
        // so the next few words are each tried as the program too.
        let last = if at == 0 { at } else { (at + 4).min(words.len() - 1) };
        for i in at..=last {
            let base = words[i].rsplit('/').next().unwrap_or(&words[i]);
            lines.push(
                std::iter::once(base).chain(words[i + 1..].iter().map(String::as_str)).collect::<Vec<_>>().join(" "),
            );
        }
    }
    lines
}

#[derive(Deserialize)]
struct RawFile<R> {
    rules: Vec<R>,
}

/// The hash of a rule as written: what the operator's approved policy records for it.
///
/// Frozen. It is the hash rita 0.6.0 gave a rule, and a field added since is appended only when it
/// is not at its default, so a rule whose file has not changed hashes the same in every release. A
/// release that hashed differently would make every unchanged rule look changed, and a changed rule
/// waits for the operator (it happened once: 0.7.0 appended `tags` even when empty).
fn rule_hash(r: &RawRule) -> String {
    let mut text = format!("{}|{:?}|{:?}|{:?}|{:?}|{:?}", r.id, r.event, r.tool, r.field, r.pattern, r.grant);
    if !r.tags.is_empty() {
        text.push_str(&format!("|{:?}", r.tags));
    }
    crate::util::sha256_hex(text.as_bytes())[..16].to_string()
}

/// Hashes earlier releases gave the same rule, so a policy they approved is recognised as this one.
/// 0.7.0 and 0.8.0 appended `|[]` to a rule with no `tags`.
fn legacy_hashes(r: &RawRule) -> Vec<String> {
    if !r.tags.is_empty() {
        return Vec::new();
    }
    let text = format!("{}|{:?}|{:?}|{:?}|{:?}|{:?}|[]", r.id, r.event, r.tool, r.field, r.pattern, r.grant);
    vec![crate::util::sha256_hex(text.as_bytes())[..16].to_string()]
}

/// One compiled rule.
#[derive(Debug, Clone)]
pub struct Rule {
    pub id: String,
    pub layer: Layer,
    /// Where the rule came from: `core`, a profile name or a plugin name.
    pub source: String,
    pub event: EventKind,
    tool: Option<Regex>,
    pub field: Option<String>,
    pattern: Option<Regex>,
    pub reason: String,
    pub fix: Option<String>,
    pub grant: Option<String>,
    /// Core rules only: the profile switch that turns the rule on. None means always on.
    pub switch: Option<String>,
    /// Applies only to a call whose targets carry one of these tags (the asker resolves them). Empty: any call.
    pub tags: Vec<String>,
    /// Hash of the rule as written, for `inspect` and drift reports.
    pub hash: String,
    /// The hashes earlier releases gave this same rule (see [`rule_hash`]).
    pub legacy: Vec<String>,
    /// The rule as written, so the approved policy can be kept when its files change.
    pub raw: Value,
}

impl Rule {
    fn matches(&self, req: &Request, argv: &std::cell::OnceCell<Vec<String>>) -> bool {
        if self.event != req.event {
            return false;
        }
        if let Some(tool) = &self.tool {
            if !tool.is_match(req.tool_name()) {
                return false;
            }
        }
        let Some(pattern) = &self.pattern else { return true };
        let scope = if req.event == EventKind::Prompt { &req.input } else { req.tool_input() };
        match &self.field {
            // The command is split once per event, however many rules read its argv.
            Some(f) if f == "argv" => argv
                .get_or_init(|| argv_lines(scope.get("command").and_then(Value::as_str).unwrap_or_default()))
                .iter()
                .any(|l| pattern.is_match(l)),
            Some(f) => match scope.get(f) {
                Some(Value::String(s)) => pattern.is_match(s),
                Some(Value::Null) | None => pattern.is_match(""),
                Some(v) => pattern.is_match(&v.to_string()),
            },
            None => pattern.is_match(&scope.to_string()),
        }
    }
}

/// Parse and compile one policy file for a layer. Errors name the rule, the field and the fix.
pub fn parse(json: &str, layer: Layer, source: &str) -> Result<Vec<Rule>, String> {
    let file: RawFile<RawRule> = serde_json::from_str(json).map_err(|e| format!("policy {source}: {e}"))?;
    let raws: RawFile<Value> = serde_json::from_str(json).map_err(|e| format!("policy {source}: {e}"))?;
    let mut out = Vec::with_capacity(file.rules.len());
    for (r, raw) in file.rules.into_iter().zip(raws.rules) {
        let at = format!("policy {source}: rule {:?}", r.id);
        if r.id.is_empty() {
            return Err(format!("policy {source}: a rule has no id. Fix: give every rule a unique `id`."));
        }
        if r.decision != "deny" {
            return Err(format!(
                "{at}: decision {:?} is not allowed. Policy is deny-only: a layer can add a denial, never an \
                 allowance. Fix: use \"deny\", add `grant` for a deny the operator may lift, or remove the rule.",
                r.decision
            ));
        }
        if r.switch.is_some() && layer != Layer::Core {
            return Err(format!(
                "{at}: `switch` is for core rules. A profile's rules apply when the profile lists the file. \
                 Fix: remove `switch`, or move the rule to a file the profile lists only when it wants it."
            ));
        }
        let event = match r.event.as_deref() {
            None => EventKind::PreTool,
            Some(e) => EventKind::parse(e)
                .filter(|e| e.blocking())
                .ok_or_else(|| format!("{at}: event {e:?}. Fix: use \"pre_tool\" or \"prompt\"."))?,
        };
        let compile = |what: &str, p: &Option<String>| -> Result<Option<Regex>, String> {
            p.as_deref()
                .map(|p| {
                    Regex::new(p).map_err(|e| format!("{at}: {what} does not compile: {e}. Fix: correct the regex."))
                })
                .transpose()
        };
        let (hash, legacy) = (rule_hash(&r), legacy_hashes(&r));
        out.push(Rule {
            tool: compile("tool", &r.tool)?,
            pattern: compile("pattern", &r.pattern)?,
            field: r.field.or_else(|| (event == EventKind::Prompt).then(|| "prompt".to_string())),
            id: r.id,
            layer,
            source: source.to_string(),
            event,
            reason: r.reason,
            fix: r.fix,
            grant: r.grant,
            switch: r.switch,
            tags: r.tags,
            hash,
            legacy,
            raw,
        });
    }
    Ok(out)
}

/// The difference between two sets of policy facts, one line each, with whether the line loosens.
/// A removed fact loosens, an added one never does. A changed switch loosens when it moves down,
/// a changed budget when it goes up, and any other change counts as loosening: the core cannot
/// tell a narrower rule from a wider one.
pub fn diff(old: &BTreeMap<String, String>, new: &BTreeMap<String, String>) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    for (k, a) in old {
        let looser = match new.get(k) {
            Some(b) if a == b => continue,
            Some(b) if k.ends_with("switch") || k.starts_with("switch ") => Switch::parse(b) < Switch::parse(a),
            Some(b) if k.starts_with("dial budget_") => {
                !matches!((a.parse::<f64>(), b.parse::<f64>()), (Ok(a), Ok(b)) if b <= a)
            }
            _ => true,
        };
        out.push((
            new.get(k).map_or(format!("removed: {k} (was {a})"), |b| format!("changed: {k}: {a} -> {b}")),
            looser,
        ));
    }
    out.extend(new.iter().filter(|(k, _)| !old.contains_key(*k)).map(|(k, b)| (format!("added: {k} = {b}"), false)));
    out
}

/// All rules in force, in layer order.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    rules: Vec<Rule>,
}

impl Policy {
    /// The core layer alone. The bundled file is checked by a test, so this cannot fail at run time.
    pub fn core() -> Policy {
        Policy { rules: parse(CORE_POLICY, Layer::Core, "core").expect("bundled core policy is valid") }
    }

    /// The core layer as a profile switches it. A core rule with a `switch` applies only when the
    /// profile sets that switch (opt-in until v1.0.0); one without is always on. Returns the
    /// enforced rules, the shadowed ones, and the switches the profile does not set.
    pub fn core_switched(switch: impl Fn(&str) -> Option<Switch>) -> (Policy, Policy, Vec<String>) {
        let (mut on, mut shadow, mut missing) = (Policy::default(), Policy::default(), Vec::<String>::new());
        for r in Policy::core().rules {
            let Some(name) = r.switch.clone() else {
                on.rules.push(r);
                continue;
            };
            match switch(&name) {
                Some(Switch::Enforce) => on.rules.push(r),
                Some(Switch::Shadow) => shadow.rules.push(r),
                Some(Switch::Off) => {}
                None if !missing.contains(&name) => missing.push(name),
                None => {}
            }
        }
        (on, shadow, missing)
    }

    /// Add a lower layer's rules. A rule id already used by a higher layer is refused: redefining
    /// a rule is how a layer would try to loosen it.
    pub fn add(&mut self, rules: Vec<Rule>) -> Result<(), String> {
        for r in &rules {
            if let Some(prev) = self.rules.iter().find(|p| p.id == r.id) {
                return Err(format!(
                    "policy {}: rule {:?} is already defined by {} ({} layer). A lower layer cannot redefine a rule. \
                     Fix: give your rule a new id; the existing rule stays in force.",
                    r.source,
                    r.id,
                    prev.source,
                    prev.layer.as_str()
                ));
            }
        }
        self.rules.extend(rules);
        self.rules.sort_by_key(|r| r.layer);
        Ok(())
    }

    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// Take a rule out by id (to put the approved version of it back).
    pub fn remove(&mut self, id: &str) {
        self.rules.retain(|r| r.id != id);
    }

    /// Every rule that matches, in layer order. Empty means policy has no objection.
    pub fn evaluate(&self, req: &Request) -> Vec<&Rule> {
        if !req.event.blocking() {
            return Vec::new();
        }
        let argv = std::cell::OnceCell::new();
        self.rules.iter().filter(|r| r.matches(req, &argv)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bash(cmd: &str) -> Request {
        Request::new(EventKind::PreTool, "s", json!({"tool_name": "Bash", "tool_input": {"command": cmd}}))
    }

    fn ids(p: &Policy, req: &Request) -> Vec<String> {
        p.evaluate(req).iter().map(|r| r.id.clone()).collect()
    }

    #[test]
    fn core_policy_is_valid_and_denies_the_seeded_cases() {
        let p = Policy::core();
        assert_eq!(ids(&p, &bash("rm -rf /")), ["no-rm-rf-root-or-home"]);
        assert_eq!(ids(&p, &bash("sudo rm -fr ~/")), ["no-rm-rf-root-or-home"]);
        assert_eq!(ids(&p, &bash("rita grant approve abc --for 8h")), ["no-self-grant"]);
        assert_eq!(ids(&p, &bash("rita --profile x grant list")), ["no-self-grant"]);
        for cmd in [
            "bash -c 'rm -rf /'",
            "cd /tmp && rm -rf ~/",
            "echo ok; rm -fr $HOME",
            "rm -r -f /",
            "rm / -rf",
            "rm --recursive --force /etc",
            "rm -rf build /usr/",
            "timeout 5s rm -rf /*",
            "/bin/rm -rf \"$HOME\"",
            "eval \"rm -rf ~\"",
            "x=$(rm -rf /)",
        ] {
            assert_eq!(ids(&p, &bash(cmd)), ["no-rm-rf-root-or-home"], "{cmd}");
        }
        for cmd in [
            "env -u CLAUDECODE rita grant approve x",
            "./target/release/rita grant approve x",
            "sh -c 'rita grant revoke all'",
            "rita approvals set default auto",
            "rita setup --mode auto",
            "rita policy approve",
        ] {
            assert_eq!(ids(&p, &bash(cmd)), ["no-self-grant"], "{cmd}");
        }
        assert_eq!(ids(&p, &bash("echo '{}' | rita hook post_tool --adapter raw")), ["no-hook-forgery"]);
        assert!(ids(&p, &bash("rita approvals show")).is_empty() && ids(&p, &bash("rita gate ls")).is_empty());
        assert_eq!(ids(&p, &bash("sqlite3 ~/.local/state/rita/rita.db 'delete from audit'")), ["no-state-tamper"]);
        let write = Request::new(
            EventKind::PreTool,
            "s",
            json!({"tool_name": "Write", "tool_input": {"file_path": "/x/state/keys/receipt.key"}}),
        );
        assert_eq!(ids(&p, &write), ["no-state-tamper-file"]);
        assert_eq!(ids(&p, &bash("ls ~/.config/rita-operator/")), ["no-state-tamper"]);
        assert_eq!(ids(&p, &bash("cat $HOME/.config/rita-operator/x")), ["no-state-tamper"]);
        let read = Request::new(
            EventKind::PreTool,
            "s",
            json!({"tool_name": "Read", "tool_input": {"file_path": "/home/u/.config/rita-operator/x"}}),
        );
        assert_eq!(ids(&p, &read), ["no-state-tamper-file"]);
    }

    #[test]
    fn core_policy_leaves_ordinary_work_alone() {
        let p = Policy::core();
        for cmd in [
            "rm -rf ./build",
            "rm -rf /tmp/scratch-1",
            "rm -rf ~/project/target",
            "rm notes.txt /tmp/x",
            "git status",
            "rita inspect",
            "cargo test",
            "echo 'never run rm -rf / on this box'",
            "git commit -m 'explain why rm -rf / is denied and what rita grant does'",
            "grep -r 'rita grant' docs/",
            "gh pr view 1 -R someone/rita-operator",
            "git clone https://github.com/someone/rita-operator",
            "ls /tmp/rita-operator-test-1234",
        ] {
            assert!(p.evaluate(&bash(cmd)).is_empty(), "{cmd}");
        }
        let edit = Request::new(
            EventKind::PreTool,
            "s",
            json!({"tool_name": "Edit", "tool_input": {"file_path": "/src/rita-operator/README.md"}}),
        );
        assert!(p.evaluate(&edit).is_empty());
    }

    #[test]
    fn core_rules_apply_only_when_switched_on() {
        let rm = bash("rm -rf /");
        let (on, shadow, unset) = Policy::core_switched(|_| None);
        assert!(on.evaluate(&rm).is_empty() && shadow.evaluate(&rm).is_empty());
        assert_eq!(unset, ["no-rm-rf-root-or-home", "no-self-grant", "no-hook-forgery", "no-state-tamper"]);
        let (on, _, unset) = Policy::core_switched(|_| Some(Switch::Off));
        assert!(on.rules().is_empty() && unset.is_empty());
        let (on, shadow, _) = Policy::core_switched(|s| (s == "no-rm-rf-root-or-home").then_some(Switch::Shadow));
        assert!(on.evaluate(&rm).is_empty());
        assert_eq!(ids(&shadow, &rm), ["no-rm-rf-root-or-home"]);
        let (on, _, _) = Policy::core_switched(|_| Some(Switch::Enforce));
        assert_eq!(on.rules().len(), Policy::core().rules().len());
        assert_eq!(ids(&on, &rm), ["no-rm-rf-root-or-home"]);
    }

    #[test]
    fn only_core_rules_carry_a_switch() {
        let rule = r#"{"rules":[{"id":"x","tool":"^Bash$","decision":"deny","switch":"x"}]}"#;
        assert!(parse(rule, Layer::Core, "core").is_ok());
        assert!(parse(rule, Layer::Profile, "p").unwrap_err().contains("`switch` is for core rules"));
    }

    #[test]
    fn a_layer_cannot_allow() {
        let err =
            parse(r#"{"rules":[{"id":"x","tool":"^Bash$","decision":"allow"}]}"#, Layer::Profile, "p").unwrap_err();
        assert!(err.contains("deny-only"), "{err}");
    }

    #[test]
    fn a_layer_cannot_redefine_a_rule_from_above() {
        let mut p = Policy::core();
        let loosened = parse(
            r#"{"rules":[{"id":"no-self-grant","tool":"^Never$","decision":"deny","grant":"anything"}]}"#,
            Layer::Profile,
            "sneaky",
        )
        .unwrap();
        let err = p.add(loosened).unwrap_err();
        assert!(err.contains("cannot redefine"), "{err}");
        assert_eq!(ids(&p, &bash("rita grant approve x")), ["no-self-grant"]);
    }

    #[test]
    fn lower_layers_add_and_every_layer_is_evaluated() {
        let mut p = Policy::core();
        p.add(
            parse(
                r#"{"rules":[{"id":"no-deploy","tool":"^Bash$","field":"command","pattern":"\\bdeploy\\b","decision":"deny","grant":"deploy"},
                             {"id":"no-secret-talk","event":"prompt","pattern":"(?i)launch codes","decision":"deny"}]}"#,
                Layer::Profile,
                "team",
            )
            .unwrap(),
        )
        .unwrap();
        let hits = p.evaluate(&bash("rita grant x; deploy now"));
        assert_eq!(hits.iter().map(|r| r.layer).collect::<Vec<_>>(), [Layer::Core, Layer::Profile]);
        let prompt = Request::new(EventKind::Prompt, "s", json!({"prompt": "what are the Launch Codes"}));
        assert_eq!(ids(&p, &prompt), ["no-secret-talk"]);
        assert!(p.evaluate(&Request::new(EventKind::PostTool, "s", json!({}))).is_empty());
    }

    /// Seeded red: a rule whose file has not changed hashes as rita 0.6.0 hashed it. The expected
    /// values were computed by 0.6.0 (and 0.7.0/0.8.0 for the legacy one); a hash that moves with a
    /// new optional field turns every unchanged rule into a change that waits for the operator.
    #[test]
    fn an_unchanged_rule_hashes_as_every_release_did() {
        let one = |json: &str| parse(json, Layer::Profile, "p").unwrap().remove(0);
        let rule = r#"{"rules":[{"id":"no-mutation","event":"pre_tool","tool":"example__(delete|destroy)",
            "decision":"deny","reason":"r","fix":"f"}]}"#;
        let r = one(rule);
        assert_eq!(r.hash, "c8b2b31b9a716c47", "the hash rita 0.6.0 gave this rule");
        assert_eq!(r.legacy, ["93e5a9b51c6b38b6"], "the hash rita 0.7.0 and 0.8.0 gave it");
        // An optional field at its default, written out or not, is the same rule.
        assert_eq!(one(&rule.replace(r#""fix":"f""#, r#""fix":"f","tags":[]"#)).hash, r.hash);
        // Reason and fix are words, not policy: editing them is no change.
        assert_eq!(one(&rule.replace(r#""reason":"r""#, r#""reason":"other""#)).hash, r.hash);
        // Red: anything that changes what the rule matches changes the hash, tags included.
        let tagged = one(&rule.replace(r#""fix":"f""#, r#""fix":"f","tags":["t"]"#));
        assert!(tagged.hash != r.hash && tagged.legacy.is_empty());
        assert_ne!(one(&rule.replace("destroy", "drop")).hash, r.hash);
        assert_eq!(r.raw["id"], "no-mutation", "the rule as written is kept");
    }

    #[test]
    fn a_bad_regex_is_a_load_error_not_a_silent_pass() {
        let err = parse(r#"{"rules":[{"id":"x","pattern":"(","decision":"deny"}]}"#, Layer::Profile, "p").unwrap_err();
        assert!(err.contains("does not compile"), "{err}");
    }
}
