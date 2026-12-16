//! mask: the built-in guard over rita's one masking scheme ([`engine`]).
//!
//! - `pre_tool`: a tool input that carries a secret is denied (`secret-in-tool-input`). With
//!   `pii = "deny"` personal data is denied too (`pii-in-tool-input`); by default it is left alone.
//! - `session_start`: compiles the pattern table, so the first prompt does not wait for it.
//! - `prompt`: a prompt cannot be changed after the fact, so the guard adds one line of context
//!   naming what it saw by token and telling the agent not to repeat the values.
//! - `post_tool`: the same line when a tool's output carries a secret (and personal data with
//!   `pii = "deny"`). The output itself cannot be rewritten from a hook; see the README.
//! - actions `text` and `leaks`: mask a text, or audit it, with this instance's key, for the CLI and
//!   the console (`rita plugin invoke mask text --args '{"text": "..."}'`).
//!
//! Findings are tokens, `<AWS_KEY:1a2b3c4d>`, the same as the Python `rita_mask` gives under the same
//! key: the value never appears in a reason, a context line or the audit record.
//!
//! ```toml
//! [config.mask]
//! pii = "deny"          # default "ignore"
//! salt = "per-org"      # the key when no `mask-key` secret is set; default "rita"
//! scope = "session"     # tokens differ per session; default "key" (stable under the key)
//! emails = false        # any rita_mask setting: secrets, emails, phones, street_addresses, ips,
//! people = ["Dana Q"]   #   person_names, allow_names, allow_emails, name_cues, people
//! allow_emails = ["bot@example.com", "@example.org"]  # never personal data: an address, or a whole domain
//! ```

#[path = "engine.rs"]
pub mod engine;

use engine::{Finding, Masker};
use rita_sdk::{Api, ErrorBody, EventKind, Plugin, Reply, Request};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// The secret that holds the masking key. Optional: without it the key is the `salt` setting. The
/// guard never reveals it: the core makes the tokens (`mask.tokens`), so the key stays there.
pub const KEY_SECRET: &str = "mask-key";

#[derive(Default)]
pub struct Mask {
    /// The masker for the last config seen, so the name patterns are not rebuilt per event.
    cache: Mutex<Option<(String, Arc<Masker>)>>,
}

pub fn plugin() -> Mask {
    Mask::default()
}

/// Every string in a JSON value, one per line (scanning the serialised form would glue escapes
/// such as `\n` onto the values).
fn strings(v: &Value, out: &mut String) {
    match v {
        Value::String(s) => {
            out.push_str(s);
            out.push('\n');
        }
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Value::Object(o) => o.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}

/// Distinct tokens of one class (or all), in order, at most ten named.
fn tokens(found: &[Finding], class: Option<&str>) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for f in found.iter().filter(|f| class.is_none_or(|c| f.class == c)) {
        if !seen.contains(&f.token.as_str()) {
            seen.push(&f.token);
        }
    }
    let more = seen.len().saturating_sub(10);
    let mut text = seen[..seen.len().min(10)].join(", ");
    if more > 0 {
        text.push_str(&format!(" and {more} more"));
    }
    text
}

impl Mask {
    /// The masker for this config, keyed locally by `salt` (the tokens when the core cannot make them).
    pub fn masker(&self, config: &Value) -> Arc<Masker> {
        let salt = config["salt"].as_str().unwrap_or("rita");
        let id = config.to_string();
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        match cache.as_ref() {
            Some((cached, m)) if *cached == id => m.clone(),
            _ => {
                let m = Arc::new(Masker::new(salt.as_bytes(), config, &[]));
                *cache = Some((id, m.clone()));
                m
            }
        }
    }

    /// Every finding in a text, with tokens under this instance's key: the core makes them
    /// (`mask.tokens`, keyed by `mask-key`, else `salt`), so the key never reaches the guard. With
    /// `scope = "session"` the tokens are scoped to the session; `scope` adds one more scope.
    pub fn scan(&self, api: &dyn Api, session: &str, text: &str, scope: Option<&str>) -> Vec<Finding> {
        let config = api.call("config.get", json!({})).unwrap_or(Value::Null);
        let mut scopes: Vec<String> = Vec::new();
        if config["scope"].as_str() == Some("session") {
            scopes.push(format!("session:{session}"));
        }
        scopes.extend(scope.map(str::to_string));
        let mut masker = self.masker(&config);
        for s in &scopes {
            masker = Arc::new(masker.scoped(s));
        }
        let mut found = masker.scan(text);
        if found.is_empty() {
            return found;
        }
        let values: Vec<Value> = found.iter().map(|f| json!({"kind": f.kind, "value": f.value})).collect();
        // Outside the core (simulate, tests) the verb is missing: the local tokens under `salt` stand.
        if let Ok(v) = api.call("mask.tokens", json!({"values": values, "scope": scopes})) {
            for (f, token) in found.iter_mut().zip(v["tokens"].as_array().into_iter().flatten()) {
                if let Some(t) = token.as_str() {
                    f.token = t.to_string();
                }
            }
        }
        found
    }
}

impl Plugin for Mask {
    fn name(&self) -> &str {
        "mask"
    }

    fn handle(&self, req: &Request, api: &dyn Api) -> Reply {
        let pii_denied = api.config("pii").as_str() == Some("deny");
        let scan = |v: &Value| {
            let mut text = String::new();
            strings(v, &mut text);
            self.scan(api, &req.session, &text, None)
        };
        match req.event {
            // Compile the table (some 30 ms, once per process) before the session's first prompt.
            EventKind::SessionStart => {
                engine::table();
                Reply::none()
            }
            EventKind::Prompt => {
                let found = self.scan(api, &req.session, req.prompt(), None);
                if found.is_empty() {
                    return Reply::none();
                }
                Reply::context(format!(
                    "rita mask: the prompt contains sensitive values ({}). Do not copy them into files, commands, commit \
                     messages or messages to other services; refer to them by these tokens.",
                    tokens(&found, None)
                ))
            }
            EventKind::PreTool => {
                let found = scan(req.tool_input());
                if found.iter().any(|f| f.class == "secret") {
                    return Reply::deny(format!("The tool input carries a secret ({}).", tokens(&found, Some("secret"))))
                        .rule("secret-in-tool-input")
                        .fix("take the value out and read it at run time from an environment variable or a secret handle.");
                }
                if pii_denied && found.iter().any(|f| f.class == "pii") {
                    return Reply::deny(format!("The tool input carries personal data ({}).", tokens(&found, Some("pii"))))
                        .rule("pii-in-tool-input")
                        .fix("use a synthetic value, or a masked token, in place of the real one.");
                }
                Reply::none()
            }
            EventKind::PostTool => {
                let found: Vec<Finding> = scan(req.input.get("tool_response").unwrap_or(&Value::Null))
                    .into_iter()
                    .filter(|f| f.class == "secret" || pii_denied)
                    .collect();
                if found.is_empty() {
                    return Reply::none();
                }
                Reply::context(format!(
                    "rita mask: the output of {} carries sensitive values ({}). Do not repeat them in answers, files, \
                     commands or commit messages; refer to them by these tokens.",
                    if req.tool_name().is_empty() { "the tool" } else { req.tool_name() },
                    tokens(&found, None)
                ))
            }
            _ => Reply::none(),
        }
    }

    fn invoke(&self, action: &str, args: &Value, api: &dyn Api) -> Result<Value, ErrorBody> {
        let Some(text) = args["text"].as_str() else {
            return Err(ErrorBody { code: "bad_request".into(), message: "args.text must be the text, as a string".into() });
        };
        match action {
            "text" => {
                let found = self.scan(api, "", text, args["scope"].as_str());
                let masked = engine::replace(text, &found);
                let found: Vec<Value> =
                    found.iter().map(|f| json!({"kind": f.kind, "class": f.class, "token": f.token})).collect();
                Ok(json!({"masked": masked, "findings": found}))
            }
            "leaks" => Ok(json!({"kinds": engine::leaks(text, args["strict"].as_bool().unwrap_or(false))})),
            other => Err(ErrorBody { code: "unknown_action".into(), message: format!("mask has no action {other:?}: use text or leaks") }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rita_sdk::{simulate, simulate_with, ApiError, MockApi};

    // Synthetic fixtures, assembled at run time so no scanner mistakes this file for a leak.
    fn aws() -> String {
        format!("AKIA{}", "ABCDEFGHIJKLMNOP")
    }

    fn write(content: &str) -> Value {
        json!({"tool_name": "Write", "tool_input": {"file_path": "config.env", "content": content}})
    }

    /// A [`MockApi`] standing in for the core's `mask.tokens` under a `mask-key` it holds; it
    /// records every verb the guard calls, so a reveal would show.
    struct Keyed(MockApi, Mutex<Vec<String>>);

    impl Api for Keyed {
        fn call(&self, verb: &str, args: Value) -> Result<Value, ApiError> {
            self.1.lock().unwrap().push(verb.to_string());
            if verb != "mask.tokens" {
                return self.0.call(verb, args);
            }
            let mut m = Masker::new(b"a-key-from-the-store", &Value::Null, &[]);
            for scope in args["scope"].as_array().into_iter().flatten() {
                m = m.scoped(scope.as_str().unwrap());
            }
            let values = args["values"].as_array().unwrap();
            let tokens: Vec<String> =
                values.iter().map(|v| m.token(v["kind"].as_str().unwrap(), v["value"].as_str().unwrap())).collect();
            Ok(json!({"tokens": tokens, "key": "mask-key"}))
        }
    }

    /// Seeded red: each kind of secret is seen denied, and the value never appears in the reply.
    #[test]
    fn denies_secrets_in_tool_input_without_repeating_them() {
        let cases = [
            ("AWS_KEY", aws()),
            ("PRIVATE_KEY", format!("-----BEGIN {} KEY-----", "RSA PRIVATE")),
            ("GH_TOKEN", format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3")),
            ("SLACK_TOKEN", format!("xoxb-{}", "1234567890-abcdefghij")),
            ("SECRET", format!("Authorization: Bearer {}", "abcdef0123456789abcdef")),
            ("SECRET", format!("https://app:{}@db.example.test/x", "hunter2hunter2")),
            ("CONN_STRING", format!("postgres://app:{}@db.example.test/x", "hunter2hunter2")),
            ("SECRET", format!("API_KEY={}", "q1w2e3r4t5y6u7i8o9p0")),
        ];
        for (kind, value) in cases {
            let r = simulate(&plugin(), EventKind::PreTool, write(&format!("line one\n{value}\n")));
            assert_eq!(r.rule.as_deref(), Some("secret-in-tool-input"), "{kind}");
            let reason = r.reason.unwrap();
            assert!(reason.contains(&format!("<{kind}:")), "{kind}: {reason}");
            let secret_part = value.rsplit([' ', '=', ':']).next().unwrap();
            assert!(!reason.contains(secret_part), "{kind}: the reason leaks the value");
            assert!(r.fix.unwrap().contains("secret handle"), "the deny names the fix");
        }
        let bash = json!({"tool_name": "Bash", "tool_input": {"command": format!("export AWS_KEY={}", aws())}});
        assert!(simulate(&plugin(), EventKind::PreTool, bash).is_deny());
    }

    #[test]
    fn leaves_ordinary_input_and_references_alone() {
        for content in [
            "API_KEY=${API_KEY}",
            "token = secret://deploy-token",
            "password: ****************",
            "the build took 1234567890123 ns",
            "see commit 0123456789abcdef0123456789abcdef01234567",
            "contact someone@example.test",
            "the token authentication-required is prose",
        ] {
            assert!(simulate(&plugin(), EventKind::PreTool, write(content)).is_none(), "{content}");
        }
    }

    #[test]
    fn pii_is_denied_only_when_the_profile_says_so() {
        let strict = MockApi::with_config(&[("pii", json!("deny"))]);
        for content in ["mail jane.doe@example.test", "ssn 078-05-1120", "card 4111 1111 1111 1111", "call 415 555-0101"] {
            assert!(simulate(&plugin(), EventKind::PreTool, write(content)).is_none(), "{content}");
            let r = simulate_with(&plugin(), EventKind::PreTool, write(content), &strict);
            assert_eq!(r.rule.as_deref(), Some("pii-in-tool-input"), "{content}");
        }
        // An address the profile allows is not personal data; another address in the same input still is.
        let allowing = MockApi::with_config(&[("pii", json!("deny")), ("allow_emails", json!(["bot@example.com", "@example.org"]))]);
        for content in ["Co-Authored-By: Bot <Bot@Example.com>", "from ops@example.org"] {
            assert!(simulate_with(&plugin(), EventKind::PreTool, write(content), &allowing).is_none(), "{content}");
        }
        let r = simulate_with(&plugin(), EventKind::PreTool, write("bot@example.com and jane.doe@example.test"), &allowing);
        assert_eq!(r.rule.as_deref(), Some("pii-in-tool-input"));
        // A number that fails the Luhn check is not a card.
        assert!(simulate_with(&plugin(), EventKind::PreTool, write("id 4111 1111 1111 1112"), &strict).is_none());
    }

    #[test]
    fn prompt_gets_a_warning_with_tokens_and_no_values() {
        let text = format!("use {} and mail jane.doe@example.test, then {} again", aws(), aws());
        let r = simulate(&plugin(), EventKind::Prompt, json!({"prompt": text}));
        let context = r.context.unwrap();
        assert!(context.contains("<AWS_KEY:") && context.contains("<EMAIL:"), "{context}");
        assert_eq!(context.matches("<AWS_KEY:").count(), 1, "one token per value");
        assert!(!context.contains(&aws()) && !context.contains("jane.doe"));
        assert!(simulate(&plugin(), EventKind::Prompt, json!({"prompt": "add a unit test"})).is_none());
    }

    /// Seeded red: a secret in a tool's output gets a warning line; ordinary output gets nothing.
    #[test]
    fn tool_output_with_a_secret_gets_a_warning() {
        let out = |response: Value| json!({"tool_name": "Read", "tool_input": {"file_path": "x"}, "tool_response": response});
        let r = simulate(&plugin(), EventKind::PostTool, out(json!({"content": format!("KEY={}", aws())})));
        let context = r.context.unwrap();
        assert!(context.contains("output of Read") && context.contains("<AWS_KEY:") && !context.contains(&aws()), "{context}");
        assert!(simulate(&plugin(), EventKind::PostTool, out(json!("fn main() {}"))).is_none());
        // Personal data in output is only named when the profile denies it.
        assert!(simulate(&plugin(), EventKind::PostTool, out(json!("jane@example.com"))).is_none());
        let strict = MockApi::with_config(&[("pii", json!("deny"))]);
        assert!(simulate_with(&plugin(), EventKind::PostTool, out(json!("jane@example.com")), &strict).context.is_some());
    }

    #[test]
    fn tokens_are_the_shared_scheme_keyed_and_scoped() {
        let mask = plugin();
        let token = |api: &dyn Api, session: &str| mask.scan(api, session, "mail User@Example.com", None)[0].token.clone();
        assert_eq!(token(&MockApi::default(), "s1"), "<EMAIL:7f0f7592>", "the default key is \"rita\"");
        let salted = token(&MockApi::with_config(&[("salt", json!("per-org"))]), "s1");
        assert_ne!(salted, "<EMAIL:7f0f7592>");

        // The core's tokens under `mask-key` win over the salt, and the guard never asks for the key.
        let keyed = Keyed(MockApi::with_config(&[("salt", json!("per-org"))]), Mutex::new(vec![]));
        let k1 = token(&keyed, "s1");
        assert_eq!(k1, Masker::new(b"a-key-from-the-store", &Value::Null, &[]).token("EMAIL", "User@Example.com"));
        assert_ne!(k1, salted);
        let calls = keyed.1.lock().unwrap().clone();
        assert!(calls.contains(&"mask.tokens".to_string()), "{calls:?}");
        assert!(!calls.iter().any(|v| v.starts_with("secrets.")), "the guard asked for the key: {calls:?}");

        // scope = "session": stable inside a session, different across sessions; the core scopes it too.
        let per_session = MockApi::with_config(&[("scope", json!("session"))]);
        let a = token(&per_session, "s1");
        assert_eq!(a, token(&per_session, "s1"));
        assert_ne!(a, token(&per_session, "s2"));
        let keyed_session = Keyed(MockApi::with_config(&[("scope", json!("session"))]), Mutex::new(vec![]));
        let scoped = Masker::new(b"a-key-from-the-store", &Value::Null, &[]).scoped("session:s1");
        assert_eq!(token(&keyed_session, "s1"), scoped.token("EMAIL", "User@Example.com"));

        // A text with nothing to mask costs no call to the core.
        let quiet = Keyed(MockApi::default(), Mutex::new(vec![]));
        assert!(mask.scan(&quiet, "s1", "add a unit test", None).is_empty());
        assert!(!quiet.1.lock().unwrap().contains(&"mask.tokens".to_string()));
    }

    #[test]
    fn actions_mask_and_audit_text() {
        let text = format!("key {} for jane@example.com", aws());
        let out = plugin().invoke("text", &json!({"text": text}), &MockApi::default()).unwrap();
        let masked = out["masked"].as_str().unwrap();
        assert!(!masked.contains(&aws()) && masked.contains("<AWS_KEY:") && masked.contains("<EMAIL:"), "{masked}");
        assert_eq!(out["findings"].as_array().unwrap().len(), 2);
        let leaks = plugin().invoke("leaks", &json!({"text": text}), &MockApi::default()).unwrap();
        assert_eq!(leaks["kinds"], json!(["aws_key", "email"]));
        let clean = plugin().invoke("leaks", &json!({"text": masked}), &MockApi::default()).unwrap();
        assert_eq!(clean["kinds"], json!([]));
        assert_eq!(plugin().invoke("text", &json!({}), &MockApi::default()).unwrap_err().code, "bad_request");
        assert_eq!(plugin().invoke("reveal", &json!({"text": "x"}), &MockApi::default()).unwrap_err().code, "unknown_action");
    }
}
