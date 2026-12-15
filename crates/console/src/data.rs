//! What the console shows and changes, behind one trait. The integrator backs `ConsoleData` with
//! the core's store; `MemoryData` is the in-memory implementation used by the tests and by
//! `rita-console --demo`.
//!
//! The console never signs, audits or announces anything itself: `grant_decide` and `dial_set`
//! hand the decision to the backend, which owns the receipt, the audit row and the announcement.

use serde_json::{json, Value};
use std::sync::Mutex;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActivityRecord {
    pub seq: u64,
    pub ts_ms: i64,
    pub session: String,
    pub device: String,
    pub repo: String,
    /// `session_start`, `pre_tool`, `post_tool`, `grant`, ...
    pub event: String,
    pub tool: String,
    /// `allow`, `deny`, `ask`, `granted`, `approved`, ...
    pub decision: String,
    pub rule: String,
    pub layer: String,
    pub plugin: String,
    pub grant: String,
    pub reason: String,
}

impl ActivityRecord {
    pub fn to_json(&self) -> Value {
        json!({
            "seq": self.seq, "ts_ms": self.ts_ms, "session": self.session, "device": self.device, "repo": self.repo,
            "event": self.event, "tool": self.tool, "decision": self.decision, "rule": self.rule, "layer": self.layer,
            "plugin": self.plugin, "grant": self.grant, "reason": self.reason,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct ActivityQuery {
    /// Only records with `seq` greater than this.
    pub after_seq: u64,
    pub session: Option<String>,
    pub decision: Option<String>,
    /// 0 means no limit.
    pub limit: usize,
    /// Return the newest `limit` records instead of the oldest. Results are always oldest first.
    pub newest: bool,
}

/// A grant, shaped like `rita_store::Grant` plus what the ask requested.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Grant {
    pub id: String,
    pub name: String,
    /// `Some` scopes the grant to one session; `None` covers every session until it expires.
    pub session: Option<String>,
    /// `pending`, `active`, `denied` or `revoked`. An active grant past `expires_ms` is expired.
    pub status: String,
    pub rule: String,
    pub reason: String,
    pub requested_ms: i64,
    /// What the ask wanted: `session` or `duration`. Empty reads as `session`.
    pub requested_scope: String,
    /// The duration the ask wanted, when it named one.
    pub requested_duration_ms: Option<i64>,
    pub decided_ms: Option<i64>,
    pub expires_ms: Option<i64>,
    pub decided_by: String,
    /// The signed receipt of the operator's approval. The backend fills it in.
    pub receipt: String,
}

impl Grant {
    /// The stored grant plus `state`: the status with expiry applied at `now_ms`.
    pub fn to_json(&self, now_ms: i64) -> Value {
        json!({
            "id": self.id, "name": self.name, "session": self.session, "status": self.status,
            "state": crate::grants::state(self, now_ms), "rule": self.rule, "reason": self.reason,
            "requested_ms": self.requested_ms, "requested_scope": self.requested_scope,
            "requested_duration_ms": self.requested_duration_ms, "decided_ms": self.decided_ms,
            "expires_ms": self.expires_ms, "decided_by": self.decided_by, "receipt": self.receipt,
        })
    }
}

/// What a decision was, for the backend's audit row and announcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantEvent {
    Approved,
    Denied,
    Revoked,
}

impl GrantEvent {
    pub fn kind(self) -> &'static str {
        match self {
            GrantEvent::Approved => "grant.approved",
            GrantEvent::Denied => "grant.denied",
            GrantEvent::Revoked => "grant.revoked",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RuleRow {
    pub id: String,
    /// `core`, `profile`, `plugin` or `control-plane`.
    pub layer: String,
    pub hash: String,
    pub decision: String,
    pub grant: String,
    pub plugin: String,
    pub source: String,
    /// Per device: `ok`, `differs`, `missing` or `extra`.
    pub devices: Vec<(String, String)>,
    /// The id of a rule this one overrides or conflicts with, if any.
    pub conflicts_with: String,
}

impl RuleRow {
    pub fn to_json(&self) -> Value {
        let devices: Vec<Value> = self.devices.iter().map(|(d, s)| json!({"device": d, "state": s})).collect();
        json!({
            "id": self.id, "layer": self.layer, "hash": self.hash, "decision": self.decision, "grant": self.grant,
            "plugin": self.plugin, "source": self.source, "devices": devices, "conflicts_with": self.conflicts_with,
        })
    }
}

/// Model spend for one plugin, model, purpose and day.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpendRow {
    pub day: String,
    pub plugin: String,
    pub model: String,
    pub purpose: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub usd: f64,
    /// True when `usd` is a list-price equivalent, not money actually billed.
    pub list_price: bool,
    /// Calls to a model with no price row: their cost is unknown, so `usd` leaves them out.
    pub unpriced_calls: u64,
}

/// Machine resources for one plugin and day.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResourceRow {
    pub day: String,
    pub plugin: String,
    pub calls: u64,
    /// CPU time, when the backend measures it.
    pub cpu_ms: Option<u64>,
    /// Peak memory, when the backend measures it.
    pub peak_rss_kb: Option<u64>,
    pub wall_us_total: u64,
    pub wall_us_max: u64,
    pub timeouts: u64,
    pub errors: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    pub spend: Vec<SpendRow>,
    pub resources: Vec<ResourceRow>,
}

impl Usage {
    pub fn to_json(&self) -> Value {
        let spend: Vec<Value> = self
            .spend
            .iter()
            .map(|s| {
                json!({
                    "day": s.day, "plugin": s.plugin, "model": s.model, "purpose": s.purpose,
                    "input_tokens": s.input_tokens, "output_tokens": s.output_tokens, "usd": s.usd,
                    "list_price": s.list_price, "unpriced_calls": s.unpriced_calls,
                })
            })
            .collect();
        let resources: Vec<Value> = self
            .resources
            .iter()
            .map(|r| {
                json!({
                    "day": r.day, "plugin": r.plugin, "calls": r.calls, "cpu_ms": r.cpu_ms, "peak_rss_kb": r.peak_rss_kb,
                    "wall_us_total": r.wall_us_total, "wall_us_max": r.wall_us_max, "timeouts": r.timeouts,
                    "errors": r.errors,
                })
            })
            .collect();
        json!({"spend": spend, "resources": resources})
    }
}

/// A dial: a named preset over ordinary config keys.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dial {
    /// `guardrails`, `autonomy`, `budget`, `context`, `routing`, `learning`.
    pub name: String,
    /// The settings in order, low end first.
    pub levels: Vec<String>,
    pub value: String,
    pub low: String,
    pub high: String,
    pub changes: String,
    /// The config keys the current setting stands for, as `(key, value)`.
    pub keys: Vec<(String, String)>,
    /// A dial with no named settings that takes any value of its kind (a number, a word), as a
    /// profile's `[dials]` entries do. `false` with no `levels` means it is shown and never moved.
    pub free: bool,
}

impl Dial {
    pub fn to_json(&self) -> Value {
        let keys: Vec<Value> = self.keys.iter().map(|(k, v)| json!({"key": k, "value": v})).collect();
        json!({
            "name": self.name, "levels": self.levels, "value": self.value, "low": self.low, "high": self.high,
            "changes": self.changes, "keys": keys, "free": self.free,
            "console_may_change": crate::dials::locked(self).is_none() && (self.free || !self.levels.is_empty()),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginRow {
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub kinds: Vec<String>,
    /// Declared capabilities: events, secrets, network hosts.
    pub capabilities: Vec<String>,
    /// `ok`, `degraded`, `failing` or `unknown`.
    pub health: String,
    pub health_detail: String,
    pub declared_context_tokens: u64,
    /// Measured size of what the plugin adds to a session, when the backend measures it.
    pub measured_context_tokens: Option<u64>,
}

impl PluginRow {
    pub fn over_declared(&self) -> bool {
        self.measured_context_tokens.is_some_and(|m| m > self.declared_context_tokens)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name, "version": self.version, "enabled": self.enabled, "kinds": self.kinds,
            "capabilities": self.capabilities, "health": self.health, "health_detail": self.health_detail,
            "declared_context_tokens": self.declared_context_tokens,
            "measured_context_tokens": self.measured_context_tokens, "over_declared": self.over_declared(),
        })
    }
}

/// One scenario of an eval suite, as its grader scored it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EvalScenario {
    pub id: String,
    pub passed: bool,
    /// 0 to 1.
    pub score: f64,
    /// The route the router chose, and the layer that chose it.
    pub route: String,
    pub layer: String,
    /// `answered`, `blocked`, ...
    pub outcome: String,
    pub usd: Option<f64>,
    pub failed_checks: Vec<String>,
}

/// A set of scenario scores: where they come from, with what model, and the scenarios.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EvalSuite {
    pub name: String,
    /// Where the scores were read from (a file, a plugin).
    pub source: String,
    /// What answered the scenarios: a scripted fake model, a real one.
    pub model: String,
    pub judge: bool,
    pub total: Option<f64>,
    pub usd: Option<f64>,
    /// What the numbers are and are not, in the producer's words.
    pub note: String,
    pub scenarios: Vec<EvalScenario>,
}

/// One decision of the improve loop (the learn plugin's gate): a candidate change, its score
/// before and after, and whether it was kept.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImproveStep {
    /// When, as the producer wrote it (a date).
    pub at: String,
    pub candidate: String,
    pub kind: String,
    /// `kept`, `rejected` or `forced`.
    pub verdict: String,
    pub reason: String,
    pub before: Option<f64>,
    pub after: Option<f64>,
    /// Per-scenario score changes, `(scenario, delta)`.
    pub deltas: Vec<(String, f64)>,
    pub gate_failed: Vec<String>,
}

/// A graded or gated run recorded by the core: a plugin action such as `review.run`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EvalRun {
    pub seq: u64,
    pub ts_ms: i64,
    pub session: String,
    /// `plugin.action`.
    pub tool: String,
    /// The audit decision: `allow`, `error`, `ask`, ...
    pub decision: String,
    pub reason: String,
}

/// What the Evals page shows. Each part is empty when nothing produces it; `missing` says which
/// parts have no producer, in words the operator can act on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Evals {
    pub suites: Vec<EvalSuite>,
    pub history: Vec<ImproveStep>,
    pub runs: Vec<EvalRun>,
    pub missing: Vec<String>,
}

impl Evals {
    pub fn to_json(&self) -> Value {
        let suites: Vec<Value> = self
            .suites
            .iter()
            .map(|s| {
                let scenarios: Vec<Value> = s
                    .scenarios
                    .iter()
                    .map(|c| {
                        json!({
                            "id": c.id, "passed": c.passed, "score": c.score, "route": c.route, "layer": c.layer,
                            "outcome": c.outcome, "usd": c.usd, "failed_checks": c.failed_checks,
                        })
                    })
                    .collect();
                json!({
                    "name": s.name, "source": s.source, "model": s.model, "judge": s.judge, "total": s.total,
                    "usd": s.usd, "note": s.note, "scenarios": scenarios,
                })
            })
            .collect();
        let history: Vec<Value> = self
            .history
            .iter()
            .map(|h| {
                let deltas: Vec<Value> = h.deltas.iter().map(|(s, d)| json!({"scenario": s, "delta": d})).collect();
                json!({
                    "at": h.at, "candidate": h.candidate, "kind": h.kind, "verdict": h.verdict, "reason": h.reason,
                    "before": h.before, "after": h.after, "deltas": deltas, "gate_failed": h.gate_failed,
                })
            })
            .collect();
        let runs: Vec<Value> = self
            .runs
            .iter()
            .map(|r| {
                json!({"seq": r.seq, "ts_ms": r.ts_ms, "session": r.session, "tool": r.tool, "decision": r.decision,
                       "reason": r.reason})
            })
            .collect();
        json!({"suites": suites, "history": history, "runs": runs, "missing": self.missing})
    }
}

/// One `[config.<plugin>]` value of the active profile, as the policy in force reads it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConfigEntry {
    pub plugin: String,
    pub key: String,
    /// The value as text: a string as it is, anything else as JSON. A secret-like key's value is
    /// never carried: it reads `set` (see `secret_like`).
    pub value: String,
    /// `string`, `number`, `bool`, `list` or `table`.
    pub kind: String,
    /// The profile in the chain that sets it; empty when the backend cannot tell.
    pub source: String,
    /// Set as one scalar in the active profile's own file, so the console may change it.
    pub editable: bool,
    /// Why it cannot be changed here, when it cannot.
    pub why: String,
}

impl ConfigEntry {
    /// The value as it may be shown: a secret-like key's never is.
    pub fn shown(&self) -> &str {
        if secret_like(&self.key) {
            "set"
        } else {
            &self.value
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "plugin": self.plugin, "key": self.key, "value": self.shown(), "kind": self.kind, "source": self.source,
            "console_may_change": self.editable && !secret_like(&self.key), "why": self.why,
        })
    }
}

/// The active profile's plugin config: what is in force and what the console may change.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConfigView {
    pub profile: String,
    /// The `extends` chain, parent first; the active profile is last.
    pub chain: Vec<String>,
    /// Why no value of this profile can be changed here (a profile that ships with rita), if so.
    pub read_only: Option<String>,
    /// Plugins a new key may be added for.
    pub plugins: Vec<String>,
    pub entries: Vec<ConfigEntry>,
    /// What this backend cannot show, if anything.
    pub missing: Option<String>,
}

impl ConfigView {
    pub fn to_json(&self) -> Value {
        json!({
            "profile": self.profile, "chain": self.chain, "read_only": self.read_only, "plugins": self.plugins,
            "config": self.entries.iter().map(ConfigEntry::to_json).collect::<Vec<_>>(), "missing": self.missing,
        })
    }
}

/// A key whose value is never shown or changed from the console: it names a token, a secret, a
/// password or a key. Secrets are handles, not config values, so this only guards a mistake.
pub fn secret_like(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    ["token", "secret", "password", "key"].iter().any(|w| k.contains(w))
}

/// A change to the profile or policy files that would loosen the policy in force. It is not
/// applied until the operator approves it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PolicyChange {
    pub id: String,
    /// `pending` or `rejected`.
    pub status: String,
    pub opened_ms: i64,
    /// The difference in the effective policy, one line each (`removed: ...`, `changed: ...`).
    pub diff: Vec<String>,
}

/// Where the standing policy is: the change that waits, and why the last reload was not applied
/// (a file that does not load, or the change that waits).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PolicyState {
    pub held: Option<String>,
    pub change: Option<PolicyChange>,
}

impl PolicyState {
    pub fn to_json(&self) -> Value {
        let change = self
            .change
            .as_ref()
            .map(|c| json!({"id": c.id, "status": c.status, "opened_ms": c.opened_ms, "diff": c.diff}));
        json!({"held": self.held, "change": change})
    }
}

/// A page an `app` plugin adds to the navigation, served at `/x/<plugin>/<path>`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppPage {
    pub path: String,
    pub label: String,
    pub order: u32,
}

/// A link to an app the module runs itself: shown in the navigation, never framed or proxied.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppLink {
    pub url: String,
    pub label: String,
}

/// One action an `app` plugin declares, as far as the console needs to know it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppAction {
    pub name: String,
    /// `operator = true`: may be posted from a page, with the operator session.
    pub operator: bool,
    /// Asked before the action is posted.
    pub confirm: Option<String>,
}

/// A loaded plugin of kind `app`: what it adds to the console.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct App {
    pub plugin: String,
    pub pages: Vec<AppPage>,
    pub links: Vec<AppLink>,
    pub actions: Vec<AppAction>,
}

impl App {
    pub fn action(&self, name: &str) -> Option<&AppAction> {
        self.actions.iter().find(|a| a.name == name)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "plugin": self.plugin,
            "pages": self.pages.iter().map(|p| json!({"path": p.path, "label": p.label, "order": p.order,
                                                       "href": format!("/x/{}/{}", self.plugin, p.path)})).collect::<Vec<_>>(),
            "links": self.links.iter().map(|l| json!({"url": l.url, "label": l.label})).collect::<Vec<_>>(),
            "actions": self.actions.iter().map(|a| json!({"name": a.name, "operator": a.operator, "confirm": a.confirm})).collect::<Vec<_>>(),
        })
    }
}

pub trait ConsoleData: Send + Sync {
    /// Plugins of kind `app`: their pages, links and actions. A backend with none says so by default.
    fn apps(&self) -> Result<Vec<App>, String> {
        Ok(Vec::new())
    }
    /// Run an `app` plugin's action and return the engine's answer (`ok`, `result` or `error`,
    /// `decision`, `audit_seq`). The backend audits it like any invoke (event `invoke`, tool
    /// `<plugin>.<action>`). With `operator`, the console has checked the operator session and the
    /// action's `operator = true`: the backend runs it as an operator post, which adds
    /// `{"operator": {"login": ...}}` to the args and records the poster. The operator token is
    /// never part of `args`.
    fn invoke_app(&self, plugin: &str, action: &str, _args: Value, _operator: Option<&str>) -> Result<Value, String> {
        Err(format!("this backend runs no app plugins, so {plugin}.{action} did not run"))
    }
    /// The pending policy change, if any. A backend without one says so by default.
    fn policy(&self) -> Result<PolicyState, String> {
        Ok(PolicyState::default())
    }
    /// Approve or reject the pending change `id`. The backend refuses when `id` is not the change
    /// that waits, audits the decision with `by`, and on approval applies the change.
    fn policy_decide(&self, _id: &str, _approve: bool, _by: &str) -> Result<(), String> {
        Err("this backend has no policy changes".into())
    }
    fn activity(&self, q: &ActivityQuery) -> Result<Vec<ActivityRecord>, String>;
    fn grants(&self, status: Option<&str>) -> Result<Vec<Grant>, String>;
    fn grant(&self, id: &str) -> Result<Option<Grant>, String>;
    /// Store an operator's decision. `grant` is the grant as it must now read. The backend must
    /// refuse when the stored status is no longer `from_status` (someone else decided first), and
    /// on success it signs the receipt (approvals), writes the audit row, announces `event` and
    /// returns the stored grant.
    fn grant_decide(&self, grant: &Grant, from_status: &str, event: GrantEvent) -> Result<Grant, String>;
    fn rules(&self) -> Result<Vec<RuleRow>, String>;
    fn usage(&self) -> Result<Usage, String>;
    fn dials(&self) -> Result<Vec<Dial>, String>;
    /// Move a dial. The console has already applied its own limits (`crate::dials::check`) and
    /// checked the operator token. The backend audits the request with `by`, then puts it through
    /// the same path as any other policy edit: a change that only tightens applies at once; one
    /// that loosens is not applied and waits as the pending policy change (`policy`), for the
    /// operator's approval. Returns the dial as the policy in force reads it, so a value other
    /// than `value` means the change waits.
    fn dial_set(&self, name: &str, value: &str, by: &str) -> Result<Dial, String>;
    fn plugins(&self) -> Result<Vec<PluginRow>, String>;
    /// The active profile's `[config.<plugin>]` values. A backend without them says so.
    fn config(&self) -> Result<ConfigView, String> {
        Ok(ConfigView { missing: Some("this backend reads no plugin config".into()), ..ConfigView::default() })
    }
    /// Set one scalar config value. The console has checked the operator token and its own limits
    /// (`routes/config.rs`). The backend audits the request with `by` and puts it through the path
    /// of every policy edit, like `dial_set`: a new key applies at once; a replaced value waits as
    /// the pending policy change. Returns the entry as the policy in force reads it, and whether
    /// the change applied.
    fn config_set(&self, _plugin: &str, _key: &str, _value: &str, _by: &str) -> Result<(ConfigEntry, bool), String> {
        Err("this backend cannot change plugin config".into())
    }
    /// Scenario scores, the improve history and graded runs. A backend with none says so.
    fn evals(&self) -> Result<Evals, String> {
        Ok(Evals { missing: vec!["this backend reads no eval data".into()], ..Evals::default() })
    }
}

#[derive(Default)]
struct Inner {
    activity: Vec<ActivityRecord>,
    grants: Vec<Grant>,
    rules: Vec<RuleRow>,
    usage: Usage,
    dials: Vec<Dial>,
    plugins: Vec<PluginRow>,
    events: Vec<Value>,
    policy: PolicyState,
    /// The dial move that waits in `policy`, applied when the operator approves it.
    held_dial: Option<(String, String)>,
    config: ConfigView,
    /// The config change that waits in `policy`: `(plugin, key, value)`.
    held_config: Option<(String, String, String)>,
    evals: Evals,
    apps: Vec<App>,
    /// `(plugin, action)` to the result the action returns.
    app_results: Vec<((String, String), Value)>,
    down: bool,
}

/// In-memory `ConsoleData`. Decisions are recorded in `events()` the way a backend would announce
/// them (without the receipt), and get a placeholder receipt.
#[derive(Default)]
pub struct MemoryData {
    inner: Mutex<Inner>,
}

impl MemoryData {
    fn with<T>(&self, f: impl FnOnce(&mut Inner) -> T) -> Result<T, String> {
        let mut inner = self.inner.lock().unwrap();
        if inner.down {
            return Err("the store is unreachable".into());
        }
        Ok(f(&mut inner))
    }

    /// Simulate a store that cannot be reached: every call fails until set back.
    pub fn set_down(&self, down: bool) {
        self.inner.lock().unwrap().down = down;
    }

    pub fn push_activity(&self, mut r: ActivityRecord) -> u64 {
        let mut inner = self.inner.lock().unwrap();
        r.seq = inner.activity.last().map_or(1, |l| l.seq + 1);
        inner.activity.push(r);
        inner.activity.last().unwrap().seq
    }

    pub fn put_grant(&self, g: Grant) {
        let mut inner = self.inner.lock().unwrap();
        match inner.grants.iter_mut().find(|x| x.id == g.id) {
            Some(slot) => *slot = g,
            None => inner.grants.push(g),
        }
    }

    pub fn set_rules(&self, rules: Vec<RuleRow>) {
        self.inner.lock().unwrap().rules = rules;
    }

    pub fn set_usage(&self, usage: Usage) {
        self.inner.lock().unwrap().usage = usage;
    }

    pub fn set_dials(&self, dials: Vec<Dial>) {
        self.inner.lock().unwrap().dials = dials;
    }

    pub fn set_plugins(&self, plugins: Vec<PluginRow>) {
        self.inner.lock().unwrap().plugins = plugins;
    }

    pub fn set_policy(&self, policy: PolicyState) {
        self.inner.lock().unwrap().policy = policy;
    }

    pub fn set_config(&self, config: ConfigView) {
        self.inner.lock().unwrap().config = config;
    }

    pub fn set_evals(&self, evals: Evals) {
        self.inner.lock().unwrap().evals = evals;
    }

    /// Every announced decision, oldest first.
    pub fn set_apps(&self, apps: Vec<App>) {
        self.inner.lock().unwrap().apps = apps;
    }

    /// What `plugin.action` returns when invoked (a view, a redirect, or anything a test needs).
    pub fn set_app_result(&self, plugin: &str, action: &str, result: Value) {
        let mut inner = self.inner.lock().unwrap();
        inner.app_results.retain(|(k, _)| k != &(plugin.to_string(), action.to_string()));
        inner.app_results.push(((plugin.into(), action.into()), result));
    }

    pub fn events(&self) -> Vec<Value> {
        self.inner.lock().unwrap().events.clone()
    }
}

impl ConsoleData for MemoryData {
    fn apps(&self) -> Result<Vec<App>, String> {
        self.with(|i| i.apps.clone())
    }

    /// As the engine does it: an `operator = true` action only as an operator post, `args.operator`
    /// set here and nowhere else, and every run recorded in `events()` the way the audit row would be.
    fn invoke_app(&self, plugin: &str, action: &str, mut args: Value, operator: Option<&str>) -> Result<Value, String> {
        self.with(|i| {
            let refuse = |m: &str| json!({"ok": false, "error": {"code": "capability_denied", "message": m}});
            let Some(app) = i.apps.iter().find(|a| a.plugin == plugin) else {
                return json!({"ok": false, "error": {"code": "not_enabled", "message": format!("no app plugin {plugin}")}});
            };
            let Some(act) = app.action(action) else { return refuse("the action is not declared") };
            if act.operator != operator.is_some() || (operator.is_none() && args.get("operator").is_some()) {
                return refuse("operator actions run only as an operator post, and only the core sets args.operator");
            }
            if let (Some(login), Some(obj)) = (operator, args.as_object_mut()) {
                obj.insert("operator".into(), json!({"login": login}));
            }
            let seq = i.events.len() as u64 + 1;
            i.events.push(json!({"event": "invoke", "tool": format!("{plugin}.{action}"), "args": args,
                                 "posted_by": operator.map(|_| "operator")}));
            match i.app_results.iter().find(|(k, _)| k.0 == plugin && k.1 == action) {
                Some((_, result)) => json!({"ok": true, "result": result, "decision": "allow", "audit_seq": seq}),
                None => json!({"ok": false, "audit_seq": seq, "error": {"code": "plugin_failed", "message": format!("{plugin}.{action} returned nothing")}}),
            }
        })
    }

    fn policy(&self) -> Result<PolicyState, String> {
        self.with(|i| i.policy.clone())
    }

    fn policy_decide(&self, id: &str, approve: bool, by: &str) -> Result<(), String> {
        self.with(|i| match &mut i.policy.change {
            Some(c) if c.id == id && c.status == "pending" => {
                i.events.push(
                    json!({"event": if approve { "policy_approved" } else { "policy_rejected" }, "id": id, "by": by}),
                );
                match approve {
                    true => {
                        i.policy = PolicyState::default();
                        if let Some((name, value)) = i.held_dial.take() {
                            if let Some(d) = i.dials.iter_mut().find(|d| d.name == name) {
                                d.value = value;
                            }
                        }
                        if let Some((plugin, key, value)) = i.held_config.take() {
                            if let Some(e) = i.config.entries.iter_mut().find(|e| e.plugin == plugin && e.key == key) {
                                e.value = value;
                            }
                        }
                    }
                    false => c.status = "rejected".into(),
                }
                Ok(())
            }
            _ => Err(format!("policy change {id} is not waiting for a decision")),
        })?
    }

    fn activity(&self, q: &ActivityQuery) -> Result<Vec<ActivityRecord>, String> {
        self.with(|i| {
            let mut out: Vec<ActivityRecord> = i
                .activity
                .iter()
                .filter(|r| r.seq > q.after_seq)
                .filter(|r| q.session.as_ref().is_none_or(|s| &r.session == s))
                .filter(|r| q.decision.as_ref().is_none_or(|d| &r.decision == d))
                .cloned()
                .collect();
            if q.limit > 0 && out.len() > q.limit {
                if q.newest {
                    out.drain(..out.len() - q.limit);
                } else {
                    out.truncate(q.limit);
                }
            }
            out
        })
    }

    fn grants(&self, status: Option<&str>) -> Result<Vec<Grant>, String> {
        self.with(|i| i.grants.iter().filter(|g| status.is_none_or(|s| g.status == s)).cloned().collect())
    }

    fn grant(&self, id: &str) -> Result<Option<Grant>, String> {
        self.with(|i| i.grants.iter().find(|g| g.id == id).cloned())
    }

    fn grant_decide(&self, grant: &Grant, from_status: &str, event: GrantEvent) -> Result<Grant, String> {
        self.with(|i| {
            let slot = i.grants.iter_mut().find(|g| g.id == grant.id).ok_or("no such grant")?;
            if slot.status != from_status {
                return Err(format!("grant {} is {} now, not {from_status}", slot.id, slot.status));
            }
            let mut stored = grant.clone();
            if event == GrantEvent::Approved {
                stored.receipt = format!("memory-receipt:{}:{}", stored.id, stored.expires_ms.unwrap_or(0));
            }
            *slot = stored.clone();
            let mut announced = stored.to_json(stored.decided_ms.unwrap_or(0));
            announced.as_object_mut().unwrap().remove("receipt");
            i.events.push(json!({"kind": event.kind(), "by": stored.decided_by, "grant": announced}));
            Ok(stored)
        })?
    }

    fn rules(&self) -> Result<Vec<RuleRow>, String> {
        self.with(|i| i.rules.clone())
    }

    fn usage(&self) -> Result<Usage, String> {
        self.with(|i| i.usage.clone())
    }

    fn dials(&self) -> Result<Vec<Dial>, String> {
        self.with(|i| i.dials.clone())
    }

    /// Settings run low end first, and the low end is the tighter one (guardrails, the exception,
    /// never reaches here: the console refuses to move it). Down applies at once; up waits as the
    /// pending policy change, the way the core treats a loosening edit.
    fn dial_set(&self, name: &str, value: &str, by: &str) -> Result<Dial, String> {
        self.with(|i| {
            let dial = i.dials.iter_mut().find(|d| d.name == name).ok_or("no such dial")?;
            let pos = |v: &str| dial.levels.iter().position(|l| l == v);
            let looser = dial.free || pos(value).is_none_or(|to| pos(&dial.value).is_none_or(|from| to > from));
            if !looser {
                let from = std::mem::replace(&mut dial.value, value.to_string());
                let dial = dial.clone();
                i.events.push(json!({"kind": "dial.changed", "by": by, "dial": name, "from": from, "to": value}));
                return Ok(dial);
            }
            let (dial, id) = (dial.clone(), format!("dial-{name}"));
            let line = format!("changed: dial {name}: {} -> {value}", dial.value);
            i.events.push(
                json!({"kind": "dial.held", "by": by, "dial": name, "from": dial.value, "to": value, "policy": id}),
            );
            let change = PolicyChange { id: id.clone(), status: "pending".into(), opened_ms: 0, diff: vec![line] };
            i.policy = PolicyState {
                held: Some(format!("policy change {id} loosens the policy in force")),
                change: Some(change),
            };
            i.held_dial = Some((name.to_string(), value.to_string()));
            Ok(dial)
        })?
    }

    fn config(&self) -> Result<ConfigView, String> {
        self.with(|i| i.config.clone())
    }

    /// A new key applies at once; a replaced value waits as the pending policy change, the way
    /// the core treats a config edit.
    fn config_set(&self, plugin: &str, key: &str, value: &str, by: &str) -> Result<(ConfigEntry, bool), String> {
        self.with(|i| {
            let Some(e) = i.config.entries.iter().find(|e| e.plugin == plugin && e.key == key).cloned() else {
                let kind = match value {
                    "true" | "false" => "bool",
                    v if v.parse::<f64>().is_ok_and(f64::is_finite) => "number",
                    _ => "string",
                };
                let source = i.config.profile.clone();
                let e = ConfigEntry {
                    plugin: plugin.into(),
                    key: key.into(),
                    value: value.into(),
                    kind: kind.into(),
                    source,
                    editable: true,
                    why: String::new(),
                };
                i.config.entries.push(e.clone());
                i.events.push(json!({"kind": "config.added", "by": by, "plugin": plugin, "key": key, "to": value}));
                return (e, true);
            };
            let id = format!("config-{plugin}.{key}");
            i.events.push(json!({"kind": "config.held", "by": by, "plugin": plugin, "key": key, "from": e.value, "to": value, "policy": id}));
            let line = format!("changed: config {plugin}.{key}: {} -> {value}", e.value);
            let change = PolicyChange { id: id.clone(), status: "pending".into(), opened_ms: 0, diff: vec![line] };
            i.policy = PolicyState {
                held: Some(format!("policy change {id} loosens the policy in force")),
                change: Some(change),
            };
            i.held_config = Some((plugin.into(), key.into(), value.into()));
            (e, false)
        })
    }

    fn evals(&self) -> Result<Evals, String> {
        self.with(|i| i.evals.clone())
    }

    fn plugins(&self) -> Result<Vec<PluginRow>, String> {
        self.with(|i| i.plugins.clone())
    }
}

/// The six dials of the RFC with neutral settings, for the demo and for tests.
pub fn default_dials() -> Vec<Dial> {
    let d =
        |name: &str, levels: &[&str], value: &str, low: &str, high: &str, changes: &str, keys: &[(&str, &str)]| Dial {
            name: name.into(),
            levels: levels.iter().map(|s| s.to_string()).collect(),
            value: value.into(),
            low: low.into(),
            high: high.into(),
            changes: changes.into(),
            keys: keys.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            free: false,
        };
    vec![
        d(
            "guardrails",
            &["open", "standard", "strict"],
            "standard",
            "open: core rules only",
            "strict: all profile guards required, asks become denies",
            "Which guard plugins load and how they fail",
            &[("guardrails.level", "standard")],
        ),
        d(
            "autonomy",
            &["ask-each", "batch", "preflight"],
            "ask-each",
            "Ask before each risky step",
            "Preflight once, then run",
            "How asks are batched",
            &[("autonomy.asks", "each")],
        ),
        d(
            "budget",
            &["tight", "normal", "loose"],
            "normal",
            "Tight caps per run and per day",
            "Loose caps, still under a hard total",
            "Hard caps; a call over the cap is refused",
            &[("budget.per_run_usd", "2"), ("budget.per_day_usd", "20")],
        ),
        d(
            "context",
            &["on-demand", "mixed", "everything"],
            "on-demand",
            "Rules and skills loaded on demand",
            "Everything loaded at start",
            "Tokens added per session",
            &[("context.load", "on-demand")],
        ),
        d(
            "routing",
            &["default-model", "hints", "cheapest-trusted"],
            "default-model",
            "Always the default model",
            "Cheapest route the router trusts",
            "Whether router hints are applied",
            &[("routing.hints", "off")],
        ),
        d(
            "learning",
            &["off", "propose", "apply-after-evals"],
            "off",
            "Off",
            "Propose and apply after evals pass",
            "What the learn plugin may change",
            &[("learning.mode", "off")],
        ),
    ]
}

/// A small synthetic data set so `rita-console --demo` shows every page with content.
pub fn demo(now_ms: i64) -> MemoryData {
    let data = MemoryData::default();
    let rec =
        |ago_s: i64, session: &str, event: &str, tool: &str, decision: &str, rule: &str, layer: &str| ActivityRecord {
            ts_ms: now_ms - ago_s * 1000,
            session: session.into(),
            device: "laptop".into(),
            repo: "example/app".into(),
            event: event.into(),
            tool: tool.into(),
            decision: decision.into(),
            rule: rule.into(),
            layer: layer.into(),
            plugin: if layer == "plugin" { "gitguard".into() } else { String::new() },
            grant: if rule == "no-op-cli" { "op-cli".into() } else { String::new() },
            reason: if decision == "allow" { String::new() } else { format!("matched {rule}") },
            ..Default::default()
        };
    data.push_activity(rec(900, "s-demo-1", "session_start", "", "allow", "", ""));
    data.push_activity(rec(600, "s-demo-1", "pre_tool", "Bash", "allow", "", ""));
    data.push_activity(rec(300, "s-demo-1", "pre_tool", "Bash", "deny", "no-force-push", "plugin"));
    data.push_activity(rec(60, "s-demo-2", "pre_tool", "Bash", "ask", "no-op-cli", "profile"));
    data.put_grant(Grant {
        id: "g-demo-1".into(),
        name: "op-cli".into(),
        session: Some("s-demo-2".into()),
        status: "pending".into(),
        rule: "no-op-cli".into(),
        reason: "Bash ran `op`; the rule names the grant op-cli".into(),
        requested_ms: now_ms - 60_000,
        requested_scope: "session".into(),
        ..Default::default()
    });
    data.set_rules(vec![
        RuleRow {
            id: "no-force-push".into(),
            layer: "plugin".into(),
            hash: "3f9a1c0d".into(),
            decision: "deny".into(),
            plugin: "gitguard".into(),
            source: "plugins/gitguard".into(),
            devices: vec![("laptop".into(), "ok".into())],
            ..Default::default()
        },
        RuleRow {
            id: "no-op-cli".into(),
            layer: "profile".into(),
            hash: "77b2e4aa".into(),
            decision: "deny".into(),
            grant: "op-cli".into(),
            source: "profile".into(),
            devices: vec![("laptop".into(), "ok".into()), ("desktop".into(), "differs".into())],
            ..Default::default()
        },
    ]);
    data.set_usage(Usage {
        spend: vec![SpendRow {
            day: "today".into(),
            plugin: "router".into(),
            model: "default".into(),
            purpose: "session".into(),
            input_tokens: 120_000,
            output_tokens: 8_000,
            usd: 0.84,
            list_price: true,
            unpriced_calls: 1,
        }],
        resources: vec![ResourceRow {
            day: "today".into(),
            plugin: "gitguard".into(),
            calls: 42,
            cpu_ms: Some(180),
            peak_rss_kb: Some(9_200),
            wall_us_total: 210_000,
            wall_us_max: 14_000,
            ..Default::default()
        }],
    });
    data.set_dials(default_dials());
    data.set_config(demo_config());
    let scenario = |id: &str, score: f64, route: &str, failed: &[&str]| EvalScenario {
        id: id.into(),
        passed: score >= 0.9,
        score,
        route: route.into(),
        layer: "class".into(),
        outcome: "answered".into(),
        usd: Some(0.02),
        failed_checks: failed.iter().map(|s| s.to_string()).collect(),
    };
    data.set_evals(Evals {
        suites: vec![EvalSuite {
            name: "demo rig".into(),
            source: "synthetic".into(),
            model: "fake".into(),
            total: Some(0.985),
            usd: Some(0.04),
            note: "Synthetic numbers for the demo.".into(),
            scenarios: vec![
                scenario("schema-question", 1.0, "fast", &[]),
                scenario("two-terms", 0.97, "balanced", &["route"]),
            ],
            ..Default::default()
        }],
        history: vec![ImproveStep {
            at: "2026-01-02".into(),
            candidate: "c1".into(),
            kind: "lesson".into(),
            verdict: "kept".into(),
            before: Some(0.97),
            after: Some(0.985),
            deltas: vec![("two-terms".into(), 0.015)],
            ..Default::default()
        }],
        ..Default::default()
    });
    data.set_plugins(vec![PluginRow {
        name: "gitguard".into(),
        version: "0.1.0".into(),
        enabled: true,
        kinds: vec!["guard".into()],
        capabilities: vec!["events: pre_tool".into()],
        health: "ok".into(),
        declared_context_tokens: 400,
        measured_context_tokens: Some(380),
        ..Default::default()
    }]);
    demo_app(&data);
    data
}

/// The plugin config of a demo profile `team` that extends `base`, for the demo and for tests.
pub fn demo_config() -> ConfigView {
    let e = |plugin: &str, key: &str, value: &str, kind: &str, source: &str| ConfigEntry {
        plugin: plugin.into(),
        key: key.into(),
        value: value.into(),
        kind: kind.into(),
        source: source.into(),
        editable: source == "team" && !matches!(kind, "list" | "table") && !secret_like(key),
        why: match (source, kind) {
            (_, "list" | "table") => "a list or a table: edit it in the profile file".into(),
            ("team", _) if secret_like(key) => "a secret-like key: never shown or changed here".into(),
            ("team", _) => String::new(),
            (parent, _) => format!("set by the parent profile {parent}: a child cannot replace it"),
        },
    };
    ConfigView {
        profile: "team".into(),
        chain: vec!["base".into(), "team".into()],
        read_only: None,
        plugins: vec!["gitguard".into(), "notify".into()],
        entries: vec![
            e("gitguard", "protected_branches", "[\"main\",\"release\"]", "list", "base + team"),
            e("gitguard", "no_commit_on_protected", "true", "bool", "base"),
            e("notify", "channel", "ops-alerts", "string", "team"),
            e("notify", "max_per_hour", "12", "number", "team"),
            e("notify", "quiet", "false", "bool", "team"),
            e("notify", "webhook_token", "handle:notify-hook", "string", "team"),
        ],
        missing: None,
    }
}

/// An `app` plugin for the demo: a page with a table of sessions and operator actions on each row.
fn demo_app(data: &MemoryData) {
    let action = |name: &str, operator: bool, confirm: Option<&str>| AppAction {
        name: name.into(),
        operator,
        confirm: confirm.map(str::to_string),
    };
    data.set_apps(vec![App {
        plugin: "demo-sessions".into(),
        pages: vec![AppPage { path: "sessions".into(), label: "Sessions".into(), order: 60 }],
        links: vec![AppLink { url: "https://tracker.example".into(), label: "Tracker".into() }],
        actions: vec![
            action("page", false, None),
            action("restart", true, Some("Restart this session?")),
            action("stop", true, None),
            action("spawn", true, None),
        ],
    }]);
    let row = |name: &str, state: &str, repo: &str, id: &str| {
        json!({"cells": [name, {"status": state}, repo],
               "actions": [{"label": "Restart", "action": "restart", "args": {"id": id}},
                           {"label": "Stop", "action": "stop", "args": {"id": id}, "style": "stop"}]})
    };
    data.set_app_result(
        "demo-sessions",
        "page",
        json!({"v": 1, "title": "Sessions", "refresh_s": 30, "blocks": [
            {"type": "notice", "level": "info", "text": "2 sessions on this machine (synthetic data for the demo)"},
            {"type": "table", "columns": ["Name", "State", "Repo"],
             "rows": [row("scratch", "running", "example/app", "1a2b"), row("docs", "idle", "example/docs", "3c4d")]},
            {"type": "heading", "text": "Start a session"},
            {"type": "form", "action": "spawn", "submit": "Start",
             "fields": [{"name": "name", "label": "Name", "kind": "text", "required": true},
                        {"name": "repo", "label": "Repository", "kind": "select", "options": ["example/app", "example/docs"]}]},
            {"type": "link", "text": "Open the tracker", "url": "https://tracker.example"},
        ]}),
    );
    for action in ["restart", "stop", "spawn"] {
        data.set_app_result(
            "demo-sessions",
            action,
            json!({"redirect": "/x/demo-sessions/sessions", "notice": format!("{action}: done (demo, nothing ran)")}),
        );
    }
}
