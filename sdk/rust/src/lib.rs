//! Rust SDK for rita plugins.
//!
//! The wire protocol (`proto/README.md`) is the product; this crate is a thin wrapper over it:
//!
//! - the protocol v1 types ([`Request`], [`Reply`], [`Outcome`]),
//! - the [`Plugin`] trait, which the core calls directly for built-in plugins and which
//!   [`run_stdio`] serves over JSON lines for warm and on-demand plugins,
//! - [`Handlers`] (`on(event)`), [`Reply::deny`], [`Reply::context`], the [`Api`] callbacks and
//!   [`simulate`] for tests,
//! - the [`Adapter`] trait for agent adapters,
//! - [`shell`], a small command splitter guards share.
//!
//! ```
//! use rita_sdk::{simulate, EventKind, Handlers, Reply};
//! use serde_json::json;
//!
//! let mut p = Handlers::new("no-prod-db");
//! p.on(EventKind::PreTool, |req, _api| {
//!     if req.command().contains("psql prod") {
//!         return Reply::deny("Use the read replica.").rule("no-prod-db");
//!     }
//!     Reply::none()
//! });
//! let input = json!({"tool_name": "Bash", "tool_input": {"command": "psql prod"}});
//! assert!(simulate(&p, EventKind::PreTool, input).is_deny());
//! ```

pub mod shell;
mod stdio;
pub mod view;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub use stdio::{run_stdio, run_stdio_on};

/// The wire protocol version this SDK speaks.
pub const PROTOCOL: u32 = 1;

/// The five events of protocol v1.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    SessionStart,
    Prompt,
    PreTool,
    PostTool,
    SessionEnd,
}

impl EventKind {
    pub const ALL: [EventKind; 5] =
        [EventKind::SessionStart, EventKind::Prompt, EventKind::PreTool, EventKind::PostTool, EventKind::SessionEnd];

    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::SessionStart => "session_start",
            EventKind::Prompt => "prompt",
            EventKind::PreTool => "pre_tool",
            EventKind::PostTool => "post_tool",
            EventKind::SessionEnd => "session_end",
        }
    }

    /// Accepts the canonical name and the dashed form (`pre-tool`).
    pub fn parse(s: &str) -> Option<EventKind> {
        let s = s.replace('-', "_");
        EventKind::ALL.into_iter().find(|e| e.as_str() == s)
    }

    /// Events on which a deny can stop something. A deny on any other event is recorded and ignored.
    pub fn blocking(self) -> bool {
        matches!(self, EventKind::Prompt | EventKind::PreTool)
    }
}

impl std::fmt::Display for EventKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One event, as the core sends it to a plugin (`proto/schema/request.schema.json`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Request {
    pub v: u32,
    /// Opaque; the reply echoes it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub event: EventKind,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session: String,
    #[serde(default)]
    pub input: Value,
    /// The session's current `decision/v1` record, when a router produced one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Value>,
}

impl Request {
    pub fn new(event: EventKind, session: &str, input: Value) -> Request {
        Request { v: PROTOCOL, id: String::new(), event, session: session.to_string(), input, decision: None }
    }

    pub fn tool_name(&self) -> &str {
        self.input.get("tool_name").and_then(Value::as_str).unwrap_or("")
    }

    pub fn tool_input(&self) -> &Value {
        self.input.get("tool_input").unwrap_or(&Value::Null)
    }

    /// The shell command of a `Bash` tool call, or "" for anything else.
    pub fn command(&self) -> &str {
        if self.tool_name() != "Bash" {
            return "";
        }
        self.tool_input().get("command").and_then(Value::as_str).unwrap_or("")
    }

    /// The prompt text of a `prompt` event.
    pub fn prompt(&self) -> &str {
        self.input.get("prompt").and_then(Value::as_str).unwrap_or("")
    }

    pub fn cwd(&self) -> &str {
        self.input.get("cwd").and_then(Value::as_str).unwrap_or("")
    }
}

/// A request to run one of a plugin's declared actions (`proto/schema/invoke.schema.json`).
/// The answer is a [`Reply`] with `result`, or with `error`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Invoke {
    pub v: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// The action's name, as declared under `[actions]` in `plugin.toml`.
    pub invoke: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session: String,
}

/// An error a plugin reports instead of an answer. The core treats it as no opinion (deny if the
/// plugin is `required`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct ErrorBody {
    pub code: String,
    #[serde(default)]
    pub message: String,
}

/// A plugin's answer to one event (`proto/schema/reply.schema.json`). All fields absent = no opinion.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Reply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Only `"deny"`. A plugin can add a denial, never lift one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The id of the rule that fired, for the audit record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// Names a grant the operator may issue to lift this deny; the core then asks instead of denying.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<String>,
    /// What the agent should do instead. Appended to the deny message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// A `decision/v1` record (routers only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<Value>,
    /// The structured result of an `invoke`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
}

impl Reply {
    /// No opinion.
    pub fn none() -> Reply {
        Reply::default()
    }

    pub fn deny(reason: impl Into<String>) -> Reply {
        Reply { decision: Some("deny".into()), reason: Some(reason.into()), ..Reply::default() }
    }

    pub fn context(text: impl Into<String>) -> Reply {
        Reply { context: Some(text.into()), ..Reply::default() }
    }

    /// A router's answer: a `decision/v1` record.
    pub fn route(decision: Value) -> Reply {
        Reply { route: Some(decision), ..Reply::default() }
    }

    pub fn error(code: &str, message: impl Into<String>) -> Reply {
        Reply { error: Some(ErrorBody { code: code.into(), message: message.into() }), ..Reply::default() }
    }

    pub fn rule(mut self, id: impl Into<String>) -> Reply {
        self.rule = Some(id.into());
        self
    }

    pub fn grant(mut self, name: impl Into<String>) -> Reply {
        self.grant = Some(name.into());
        self
    }

    pub fn fix(mut self, text: impl Into<String>) -> Reply {
        self.fix = Some(text.into());
        self
    }

    pub fn is_deny(&self) -> bool {
        self.decision.as_deref() == Some("deny")
    }

    pub fn is_none(&self) -> bool {
        self.decision.is_none()
            && self.context.is_none()
            && self.route.is_none()
            && self.error.is_none()
            && self.result.is_none()
    }
}

/// Build a `decision/v1` record (`proto/schema/decision.v1.schema.json`).
pub fn decision_v1(route: &str, kind: &str, reason: &str, confidence: f64, layer: &str) -> Value {
    json!({"v": 1, "route": route, "kind": kind, "reason": reason, "confidence": confidence, "layer": layer})
}

/// An error from an `api` callback. `fix` says what to change.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct ApiError {
    pub code: String,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

impl ApiError {
    pub fn new(code: &str, message: impl Into<String>) -> ApiError {
        ApiError { code: code.into(), message: message.into(), fix: None }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// Callbacks into the core. Plugins never read config or secrets themselves.
///
/// Verbs (protocol v1): `config.get`, `paths.get`, `secrets.handle`, `secrets.reveal`,
/// `secrets.sign`, `secrets.public_key`, `mask.tokens`, `meter.record`, `store.get`, `store.put`, `store.list`.
pub trait Api {
    fn call(&self, verb: &str, args: Value) -> Result<Value, ApiError>;

    /// One key of this plugin's own config section in the profile; `Value::Null` when unset.
    fn config(&self, key: &str) -> Value {
        self.call("config.get", json!({"key": key})).unwrap_or(Value::Null)
    }

    /// A well-known path: `state`, `plugin` or `cwd`.
    fn path(&self, name: &str) -> Result<String, ApiError> {
        let v = self.call("paths.get", json!({"name": name}))?;
        Ok(v.as_str().unwrap_or_default().to_string())
    }

    /// A handle for a declared secret (`secret://name`). The value stays in the core.
    fn secret(&self, name: &str) -> Result<String, ApiError> {
        let v = self.call("secrets.handle", json!({"name": name}))?;
        Ok(v["handle"].as_str().unwrap_or_default().to_string())
    }

    /// Sign bytes with a declared ed25519 key; the core signs and the key never leaves it.
    /// Returns `{"key_id", "public_key_hex", "signature_hex"}`.
    fn sign(&self, handle: &str, data: &[u8]) -> Result<Value, ApiError> {
        let data_hex: String = data.iter().map(|b| format!("{b:02x}")).collect();
        self.call("secrets.sign", json!({"handle": handle, "data_hex": data_hex}))
    }

    /// The public half of a declared signing key, for verifiers: `{"key_id", "public_key_hex"}`.
    fn public_key(&self, handle: &str) -> Result<Value, ApiError> {
        self.call("secrets.public_key", json!({"handle": handle}))
    }

    /// Tokens of the masking scheme for `(kind, value)` pairs, made in the core under the `mask-key`
    /// secret (else this plugin's `salt` setting), within each of `scope` in turn. Needs `mask-key`
    /// under `[capabilities] secrets`; the key never leaves the core.
    fn mask_tokens(&self, values: &[(&str, &str)], scope: &[&str]) -> Result<Vec<String>, ApiError> {
        let values: Vec<Value> = values.iter().map(|(k, v)| json!({"kind": k, "value": v})).collect();
        let v = self.call("mask.tokens", json!({"values": values, "scope": scope}))?;
        Ok(v["tokens"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect())
    }

    fn meter(&self, model: &str, input_tokens: u64, output_tokens: u64, purpose: &str) -> Result<Value, ApiError> {
        self.call(
            "meter.record",
            json!({"model": model, "input_tokens": input_tokens, "output_tokens": output_tokens, "purpose": purpose}),
        )
    }

    fn store_get(&self, key: &str) -> Result<Value, ApiError> {
        self.call("store.get", json!({"key": key}))
    }

    fn store_put(&self, key: &str, value: Value) -> Result<(), ApiError> {
        self.call("store.put", json!({"key": key, "value": value})).map(|_| ())
    }
}

/// An [`Api`] for tests: answers `config.get` from a map (no key: the whole map), keeps `store.*` in memory, and refuses the rest.
#[derive(Default)]
pub struct MockApi {
    pub config: BTreeMap<String, Value>,
    pub store: std::sync::Mutex<BTreeMap<String, Value>>,
}

impl MockApi {
    pub fn with_config(pairs: &[(&str, Value)]) -> MockApi {
        MockApi { config: pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(), store: Default::default() }
    }
}

impl Api for MockApi {
    fn call(&self, verb: &str, args: Value) -> Result<Value, ApiError> {
        let key = args["key"].as_str().unwrap_or_default().to_string();
        match verb {
            "config.get" if args["key"].is_null() => Ok(json!(self.config)),
            "config.get" => Ok(self.config.get(&key).cloned().unwrap_or(Value::Null)),
            "store.get" => Ok(self.store.lock().unwrap().get(&key).cloned().unwrap_or(Value::Null)),
            "store.put" => {
                self.store.lock().unwrap().insert(key, args["value"].clone());
                Ok(Value::Null)
            }
            "paths.get" => Ok(Value::String(String::new())),
            _ => Err(ApiError::new("unavailable", format!("{verb} is not available in simulate"))),
        }
    }
}

/// The plugin contract. Built-in plugins are called through it directly; [`run_stdio`] serves it
/// over the wire for warm and on-demand plugins.
pub trait Plugin: Send + Sync {
    fn name(&self) -> &str;
    /// Answer one event. Return [`Reply::none`] for no opinion.
    fn handle(&self, req: &Request, api: &dyn Api) -> Reply;
    /// Run one declared action and return its structured result.
    fn invoke(&self, action: &str, _args: &Value, _api: &dyn Api) -> Result<Value, ErrorBody> {
        Err(ErrorBody { code: "unknown_action".into(), message: format!("this plugin has no action {action:?}") })
    }
}

type Handler = Box<dyn Fn(&Request, &dyn Api) -> Reply + Send + Sync>;
type Action = Box<dyn Fn(&Value, &dyn Api) -> Result<Value, ErrorBody> + Send + Sync>;

/// A [`Plugin`] assembled from per-event handlers. The first handler with an answer wins.
pub struct Handlers {
    name: String,
    handlers: Vec<(EventKind, Handler)>,
    actions: Vec<(String, Action)>,
}

impl Handlers {
    pub fn new(name: &str) -> Handlers {
        Handlers { name: name.to_string(), handlers: Vec::new(), actions: Vec::new() }
    }

    /// Register a handler for one event.
    pub fn on<F>(&mut self, event: EventKind, f: F) -> &mut Handlers
    where
        F: Fn(&Request, &dyn Api) -> Reply + Send + Sync + 'static,
    {
        self.handlers.push((event, Box::new(f)));
        self
    }
}

impl Handlers {
    /// Register an action the core or the CLI can invoke by name.
    pub fn action<F>(&mut self, name: &str, f: F) -> &mut Handlers
    where
        F: Fn(&Value, &dyn Api) -> Result<Value, ErrorBody> + Send + Sync + 'static,
    {
        self.actions.push((name.to_string(), Box::new(f)));
        self
    }
}

impl Plugin for Handlers {
    fn name(&self) -> &str {
        &self.name
    }

    fn handle(&self, req: &Request, api: &dyn Api) -> Reply {
        for (event, f) in &self.handlers {
            if *event == req.event {
                let r = f(req, api);
                if !r.is_none() {
                    return r;
                }
            }
        }
        Reply::none()
    }

    fn invoke(&self, action: &str, args: &Value, api: &dyn Api) -> Result<Value, ErrorBody> {
        match self.actions.iter().find(|(name, _)| name == action) {
            Some((_, f)) => f(args, api),
            None => Err(ErrorBody {
                code: "unknown_action".into(),
                message: format!("this plugin has no action {action:?}"),
            }),
        }
    }
}

/// Run a plugin on one event as the core would, with no process and no daemon.
pub fn simulate(plugin: &dyn Plugin, event: EventKind, input: Value) -> Reply {
    simulate_with(plugin, event, input, &MockApi::default())
}

/// [`simulate`] with a caller-supplied [`Api`] (usually a [`MockApi`] with config).
pub fn simulate_with(plugin: &dyn Plugin, event: EventKind, input: Value, api: &dyn Api) -> Reply {
    plugin.handle(&Request::new(event, "simulate", input), api)
}

/// The core's final answer for one event, after policy, grants and plugins.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Outcome {
    /// `allow`, `deny` or `ask`.
    pub decision: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rule: String,
    /// The layer that decided: `core`, `profile`, `plugin` or `control_plane`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub layer: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plugin: String,
    /// The grant that would lift (ask) or did lift (allow) the rule.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub grant: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<String>,
    /// The `decision/v1` record in force for the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<Value>,
    /// The audit sequence number of this decision. Written before the reply is sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alerts: Vec<String>,
    /// `daemon` or `fallback` (the client evaluated in-process because the daemon was down).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub via: String,
    /// For an ask: who may answer it and how (`modes`, `mode`, `scope`, `source`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<Value>,
    /// Shown to the person only, never to the model (Claude Code: `systemMessage`). The hook
    /// client adds it after the decision is recorded, so no audit row carries it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notice: Vec<String>,
}

impl Outcome {
    pub fn allow() -> Outcome {
        Outcome { decision: "allow".into(), ..Outcome::default() }
    }

    pub fn is_deny(&self) -> bool {
        self.decision == "deny"
    }

    pub fn is_ask(&self) -> bool {
        self.decision == "ask"
    }
}

/// What an adapter hands back to its agent's hook runner.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct HookOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

/// Translates one agent's hook format into core events and back. This is the only place that
/// knows that agent's hook JSON.
pub trait Adapter: Send + Sync {
    fn name(&self) -> &str;
    /// The core event for one hook invocation, or `None` when the hook maps to nothing.
    fn to_request(&self, hook: &str, raw: &Value) -> Option<Request>;
    /// The hook output for the core's answer.
    #[allow(clippy::wrong_self_convention)]
    fn from_outcome(&self, hook: &str, outcome: &Outcome) -> HookOutput;
    /// The session whose turn just ended, when this hook is the agent's end-of-turn signal
    /// (`turn_end`). It is not a protocol event: no plugin sees it and it cannot deny; the binary
    /// records it and settles what the turn left open. `None` for every other hook.
    fn turn_end(&self, _hook: &str, _raw: &Value) -> Option<String> {
        None
    }
}

/// Run one of a plugin's actions as the core would, with no process and no daemon.
pub fn simulate_invoke(plugin: &dyn Plugin, action: &str, args: Value) -> Result<Value, ErrorBody> {
    plugin.invoke(action, &args, &MockApi::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin() -> Handlers {
        let mut p = Handlers::new("t");
        p.on(EventKind::PreTool, |req, api| {
            if req.command() == "boom" {
                panic!("seeded");
            }
            match api.config("word").as_str() {
                Some(w) if req.command().contains(w) => Reply::deny("no").rule("r"),
                _ => Reply::none(),
            }
        });
        p.action("status", |args, _| Ok(json!({"target": args["target"], "ok": true})));
        p
    }

    fn serve(input: &str) -> Vec<Value> {
        let mut out = Vec::new();
        run_stdio_on(&plugin(), &mut input.as_bytes(), &mut out);
        String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[test]
    fn stdio_round_trip_with_an_api_call() {
        let lines = serve(concat!(
            r#"{"v":1,"id":"1","event":"pre_tool","input":{"tool_name":"Bash","tool_input":{"command":"say zebra"}}}"#,
            "\n",
            r#"{"api_reply":"a1","ok":true,"value":"zebra"}"#,
            "\n"
        ));
        assert_eq!(lines[0], json!({"api": "config.get", "id": "a1", "args": {"key": "word"}}));
        assert_eq!(lines[1], json!({"id": "1", "decision": "deny", "reason": "no", "rule": "r"}));
    }

    #[test]
    fn errors_are_replies_not_crashes() {
        let lines = serve(concat!(
            "not json\n",
            r#"{"v":2,"id":"2","event":"prompt"}"#,
            "\n",
            r#"{"v":1,"id":"3","event":"pre_tool","input":{"tool_name":"Bash","tool_input":{"command":"boom"}}}"#,
            "\n",
            r#"{"v":1,"id":"4","invoke":"status","args":{"target":"dev"}}"#,
            "\n",
            r#"{"v":1,"id":"5","invoke":"destroy"}"#,
            "\n"
        ));
        assert_eq!(lines[0]["error"]["code"], "bad_request");
        assert_eq!(
            (lines[1]["id"].as_str(), lines[1]["error"]["code"].as_str()),
            (Some("2"), Some("unsupported_version"))
        );
        assert_eq!(lines[2]["error"]["code"], "handler_error");
        assert_eq!(lines[3], json!({"id": "4", "result": {"target": "dev", "ok": true}}));
        assert_eq!(lines[4]["error"]["code"], "unknown_action");
    }
}
