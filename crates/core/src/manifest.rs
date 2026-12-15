//! `plugin.toml`: what a plugin is, how it runs, what it may do and what it costs.
//! The schema is `proto/schema/manifest.schema.json`. Errors name the field and the fix.

use rita_sdk::EventKind;
use serde::Deserialize;

/// The twelve plugin kinds. A kind is a label over one contract: it fixes which events a plugin
/// may subscribe to and what it may return.
pub const KINDS: &[&str] =
    &["adapter", "guard", "router", "loop", "review", "gate", "delegate", "infra", "channel", "skill", "learn", "app"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// Compiled into the binary; a direct function call.
    Builtin,
    /// A long-lived child process the daemon keeps running.
    Warm,
    /// Started for one call, stopped after it.
    OnDemand,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Builtin => "builtin",
            Tier::Warm => "warm",
            Tier::OnDemand => "on_demand",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    plugin: RawPlugin,
    #[serde(default)]
    run: RawRun,
    #[serde(default)]
    capabilities: RawCaps,
    #[serde(default)]
    cost: RawCost,
    #[serde(default)]
    policy: RawPolicy,
    #[serde(default)]
    actions: std::collections::BTreeMap<String, RawAction>,
    #[serde(default)]
    console: Option<RawConsole>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawConsole {
    #[serde(default)]
    nav: Vec<NavEntry>,
    #[serde(default)]
    links: Vec<LinkEntry>,
}

/// A page an `app` plugin adds to the console's navigation, served at `/x/<plugin>/<path>`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct NavEntry {
    pub path: String,
    pub label: String,
    #[serde(default = "default_order")]
    pub order: u32,
}

fn default_order() -> u32 {
    100
}

/// A link from the console to an app the module runs itself. Never framed, never proxied.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LinkEntry {
    pub url: String,
    pub label: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawAction {
    #[serde(default)]
    description: String,
    #[serde(default)]
    deadline_ms: Option<u64>,
    #[serde(default)]
    grant: Option<String>,
    #[serde(default)]
    writes: bool,
    #[serde(default)]
    operator: bool,
    #[serde(default)]
    confirm: Option<String>,
}

/// One action a plugin offers to `invoke`: an infra verb, a review run, a gate evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub name: String,
    pub description: String,
    pub deadline_ms: u64,
    /// The grant the operator must have issued before this action runs; without it the core asks.
    pub grant: Option<String>,
    /// True when the action changes something outside the plugin. Reported by `inspect`.
    pub writes: bool,
    /// May be posted from a console page, and only so: it runs with the operator's attested login.
    pub operator: bool,
    /// The question the console asks before it posts the action.
    pub confirm: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPlugin {
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    kinds: Vec<String>,
    protocol: u32,
    #[serde(default)]
    required: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawRun {
    #[serde(default)]
    tier: Option<String>,
    #[serde(default)]
    command: Vec<String>,
    #[serde(default)]
    transport: Option<String>,
    #[serde(default)]
    deadline_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawCaps {
    #[serde(default)]
    events: Vec<String>,
    #[serde(default)]
    secrets: Vec<String>,
    #[serde(default)]
    network: Vec<String>,
    #[serde(default)]
    writes: Vec<String>,
    #[serde(default)]
    store: bool,
    #[serde(default)]
    meter: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawCost {
    #[serde(default)]
    context_tokens: u64,
    #[serde(default)]
    model_calls: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawPolicy {
    #[serde(default)]
    files: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub description: String,
    pub kinds: Vec<String>,
    /// The manifest's own default; a profile can also mark a plugin required, never un-mark it.
    pub required: bool,
    pub tier: Tier,
    pub command: Vec<String>,
    pub deadline_ms: u64,
    pub events: Vec<EventKind>,
    pub secrets: Vec<String>,
    /// Declared and reported. Not yet enforced by a sandbox (docs/status.md).
    pub network: Vec<String>,
    pub writes: Vec<String>,
    pub store: bool,
    pub meter: bool,
    pub context_tokens: u64,
    pub model_calls: String,
    pub policy_files: Vec<String>,
    pub actions: Vec<Action>,
    /// `[console] nav`: pages of an `app` plugin.
    pub console_nav: Vec<NavEntry>,
    /// `[console] links`: http(s) links to apps the module runs itself.
    pub console_links: Vec<LinkEntry>,
}

/// A console label: short, printable, one line.
fn label_ok(s: &str) -> bool {
    let n = s.chars().count();
    (1..=32).contains(&n) && !s.chars().any(char::is_control) && s.trim() == s
}

/// A page path: `[a-z0-9-/]`, no empty segment, and not `a/...` (the console posts actions there).
fn nav_path_ok(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 64
        && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '/')
        && p.split('/').all(|seg| !seg.is_empty())
        && p != "a"
        && !p.starts_with("a/")
}

/// An http(s) link with a host and nothing that could break out of an attribute.
fn link_ok(u: &str) -> bool {
    let rest = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://"));
    rest.is_some_and(|r| !r.is_empty() && !r.starts_with('/'))
        && u.len() <= 512
        && !u.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '<' | '>' | '\\' | '`'))
}

impl Manifest {
    pub fn has_kind(&self, kind: &str) -> bool {
        self.kinds.iter().any(|k| k == kind)
    }

    /// Only guards and gates can deny. Anything else that returns a deny is ignored and flagged.
    pub fn may_deny(&self) -> bool {
        self.has_kind("guard") || self.has_kind("gate")
    }

    pub fn may_route(&self) -> bool {
        self.has_kind("router")
    }

    pub fn parse(text: &str) -> Result<Manifest, String> {
        let raw: Raw = toml::from_str(text).map_err(|e| format!("plugin.toml: {}", e.message()))?;
        let name = raw.plugin.name;
        let bad = |field: &str, problem: String, fix: &str| {
            format!("plugin.toml of {name:?}: {field}: {problem}. Fix: {fix}")
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            return Err(bad(
                "[plugin] name",
                "must be lowercase letters, digits and dashes".into(),
                "rename the plugin.",
            ));
        }
        if raw.plugin.protocol != rita_sdk::PROTOCOL {
            return Err(bad(
                "[plugin] protocol",
                format!("{} is not supported", raw.plugin.protocol),
                &format!("set protocol = {}.", rita_sdk::PROTOCOL),
            ));
        }
        if raw.plugin.kinds.is_empty() {
            return Err(bad(
                "[plugin] kinds",
                "is empty".into(),
                &format!("list at least one of: {}.", KINDS.join(", ")),
            ));
        }
        for k in &raw.plugin.kinds {
            if !KINDS.contains(&k.as_str()) {
                return Err(bad(
                    "[plugin] kinds",
                    format!("unknown kind {k:?}"),
                    &format!("use one of: {}.", KINDS.join(", ")),
                ));
            }
        }
        let tier = match raw.run.tier.as_deref() {
            Some("builtin") => Tier::Builtin,
            Some("warm") => Tier::Warm,
            Some("on_demand") | None => Tier::OnDemand,
            Some(t) => return Err(bad("[run] tier", format!("unknown tier {t:?}"), "use builtin, warm or on_demand.")),
        };
        match raw.run.transport.as_deref() {
            None | Some("stdio") => {}
            Some("http") => {
                return Err(bad("[run] transport", "http is reserved and not implemented yet".into(), "use \"stdio\"."))
            }
            Some(t) => return Err(bad("[run] transport", format!("unknown transport {t:?}"), "use \"stdio\".")),
        }
        let mut events = Vec::new();
        for e in &raw.capabilities.events {
            let ev = EventKind::parse(e).ok_or_else(|| {
                bad(
                    "[capabilities] events",
                    format!("unknown event {e:?}"),
                    "use session_start, prompt, pre_tool, post_tool or session_end.",
                )
            })?;
            events.push(ev);
        }
        let only_router = raw.plugin.kinds.iter().all(|k| k == "router");
        if only_router && events.iter().any(|e| matches!(e, EventKind::PreTool | EventKind::PostTool)) {
            return Err(bad(
                "[capabilities] events",
                "a router may not subscribe to tool events".into(),
                "subscribe to prompt, or add the guard kind if it must see tool calls.",
            ));
        }
        let mut actions = Vec::new();
        for (action, a) in raw.actions {
            let deadline_ms = a.deadline_ms.unwrap_or(30_000);
            if deadline_ms == 0 || deadline_ms > 3_600_000 {
                return Err(bad(
                    &format!("[actions.{action}] deadline_ms"),
                    format!("{deadline_ms} is out of range"),
                    "use 1 to 3600000.",
                ));
            }
            if let Some(q) = &a.confirm {
                if !a.operator || q.trim().is_empty() || q.chars().count() > 200 || q.chars().any(char::is_control) {
                    return Err(bad(
                        &format!("[actions.{action}] confirm"),
                        "needs operator = true and one line of at most 200 characters".into(),
                        "set operator = true, or shorten the question.",
                    ));
                }
            }
            if a.operator && action == "page" {
                return Err(bad(
                    "[actions.page] operator",
                    "the page action is read on every visit and cannot be an operator action".into(),
                    "drop operator = true from [actions.page] and give writes their own action.",
                ));
            }
            actions.push(Action {
                name: action,
                description: a.description,
                deadline_ms,
                grant: a.grant,
                writes: a.writes,
                operator: a.operator,
                confirm: a.confirm,
            });
        }
        let console = raw.console.unwrap_or_default();
        let is_app = raw.plugin.kinds.iter().any(|k| k == "app");
        if !is_app && (!console.nav.is_empty() || !console.links.is_empty() || actions.iter().any(|a| a.operator)) {
            return Err(bad(
                "[console]",
                "only a plugin of kind app adds console pages, links or operator actions".into(),
                "add \"app\" to [plugin] kinds, or remove [console] and operator = true.",
            ));
        }
        if console.nav.len() > 16 || console.links.len() > 16 {
            return Err(bad("[console]", "more than 16 nav entries or links".into(), "keep the menu short."));
        }
        for n in &console.nav {
            if !nav_path_ok(&n.path) || !label_ok(&n.label) || n.order > 1000 {
                return Err(bad(
                    "[console] nav",
                    format!("{:?} / {:?} / {}", n.path, n.label, n.order),
                    "a path is [a-z0-9-/] (not a/...), a label 1 to 32 printable characters, an order 0 to 1000.",
                ));
            }
        }
        if !console.nav.is_empty() && !actions.iter().any(|a| a.name == "page") {
            return Err(bad(
                "[console] nav",
                "pages are served by the page action, which is not declared".into(),
                "add [actions.page]; it returns a view for {\"path\", \"query\"}.",
            ));
        }
        for l in &console.links {
            if !link_ok(&l.url) || !label_ok(&l.label) {
                return Err(bad(
                    "[console] links",
                    format!("{:?} / {:?}", l.url, l.label),
                    "a link is an http:// or https:// URL with a host, a label 1 to 32 printable characters.",
                ));
            }
        }
        if tier != Tier::Builtin && !(events.is_empty() && actions.is_empty()) && raw.run.command.is_empty() {
            return Err(bad(
                "[run] command",
                "is empty".into(),
                "give the program to start, relative to the plugin directory.",
            ));
        }
        let deadline_ms = raw.run.deadline_ms.unwrap_or(if tier == Tier::OnDemand { 2000 } else { 250 });
        if deadline_ms == 0 || deadline_ms > 60_000 {
            return Err(bad("[run] deadline_ms", format!("{deadline_ms} is out of range"), "use 1 to 60000."));
        }
        Ok(Manifest {
            name,
            version: raw.plugin.version,
            description: raw.plugin.description,
            kinds: raw.plugin.kinds,
            required: raw.plugin.required,
            tier,
            command: raw.run.command,
            deadline_ms,
            events,
            secrets: raw.capabilities.secrets,
            network: raw.capabilities.network,
            writes: raw.capabilities.writes,
            store: raw.capabilities.store,
            meter: raw.capabilities.meter,
            context_tokens: raw.cost.context_tokens,
            model_calls: raw.cost.model_calls.unwrap_or_else(|| "none".into()),
            policy_files: raw.policy.files,
            actions,
            console_nav: console.nav,
            console_links: console.links,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
[plugin]
name = "k3s"
version = "0.1.0"
kinds = ["infra", "skill"]
protocol = 1

[run]
command = ["bin/k3s-plugin"]
transport = "stdio"

[capabilities]
events = ["pre_tool", "session_start"]
secrets = ["kubeconfig:lab"]
network = ["tailnet"]
writes = ["cluster:lab"]

[cost]
context_tokens = 1800
model_calls = "none"
"#;

    #[test]
    fn parses_the_spec_example() {
        let m = Manifest::parse(GOOD).unwrap();
        assert_eq!((m.name.as_str(), m.tier, m.deadline_ms, m.context_tokens), ("k3s", Tier::OnDemand, 2000, 1800));
        assert_eq!(m.events, [EventKind::PreTool, EventKind::SessionStart]);
        assert!(!m.may_deny() && !m.may_route());
    }

    #[test]
    fn parses_actions() {
        let text = format!("{GOOD}\n[actions.status]\ndescription = \"Read state\"\n[actions.apply]\ngrant = \"infra:lab\"\nwrites = true\ndeadline_ms = 120000\n");
        let m = Manifest::parse(&text).unwrap();
        assert_eq!(m.actions.len(), 2);
        assert_eq!(
            (m.actions[0].name.as_str(), m.actions[0].grant.as_deref(), m.actions[0].deadline_ms),
            ("apply", Some("infra:lab"), 120_000)
        );
        assert_eq!((m.actions[1].deadline_ms, m.actions[1].writes), (30_000, false));
        assert!(Manifest::parse(&format!("{GOOD}\n[actions.x]\ndeadline_ms = 0\n"))
            .unwrap_err()
            .contains("[actions.x] deadline_ms"));
    }

    #[test]
    fn errors_name_the_field_and_the_fix() {
        for (from, to, want) in [
            ("protocol = 1", "protocol = 9", "[plugin] protocol"),
            ("\"infra\", \"skill\"", "\"wizard\"", "unknown kind"),
            ("\"pre_tool\", ", "\"keypress\", ", "unknown event"),
            ("transport = \"stdio\"", "transport = \"http\"", "reserved"),
            ("command = [\"bin/k3s-plugin\"]", "command = []", "[run] command"),
            ("[cost]", "[cost]\nsurprise = 1", "unknown field"),
        ] {
            let err = Manifest::parse(&GOOD.replace(from, to)).unwrap_err();
            assert!(err.contains(want), "{want}: {err}");
        }
        let err = Manifest::parse(&GOOD.replace("\"infra\", \"skill\"", "\"router\"")).unwrap_err();
        assert!(err.contains("router may not subscribe to tool events") && err.contains("Fix:"), "{err}");
    }

    const APP: &str = r#"
[plugin]
name = "sessions"
kinds = ["app"]
protocol = 1

[run]
command = ["python3", "main.py"]

[console]
nav = [{ path = "sessions", label = "Sessions", order = 60 }, { path = "sessions/old", label = "Old" }]
links = [{ url = "https://tracker.example", label = "Tracker" }]

[actions.page]
deadline_ms = 3000
[actions.restart]
operator = true
confirm = "Restart this session?"
"#;

    #[test]
    fn parses_console_pages_links_and_operator_actions() {
        let m = Manifest::parse(APP).unwrap();
        assert_eq!(m.console_nav.len(), 2);
        assert_eq!(
            (m.console_nav[0].path.as_str(), m.console_nav[0].order, m.console_nav[1].order),
            ("sessions", 60, 100)
        );
        assert_eq!(m.console_links[0].url, "https://tracker.example");
        let restart = m.actions.iter().find(|a| a.name == "restart").unwrap();
        assert!(restart.operator && restart.confirm.as_deref() == Some("Restart this session?"));
        assert!(!m.actions.iter().find(|a| a.name == "page").unwrap().operator);
    }

    #[test]
    fn console_entries_are_refused_when_unsafe_or_not_an_app() {
        for (from, to, want) in [
            ("kinds = [\"app\"]", "kinds = [\"skill\"]", "only a plugin of kind app"),
            ("path = \"sessions\",", "path = \"../etc\",", "[console] nav"),
            ("path = \"sessions\",", "path = \"Sessions\",", "[console] nav"),
            ("path = \"sessions\",", "path = \"a/restart\",", "[console] nav"),
            ("path = \"sessions\",", "path = \"x//y\",", "[console] nav"),
            ("label = \"Sessions\"", "label = \"a label that is far too long for a menu\"", "[console] nav"),
            ("https://tracker.example", "javascript:alert(1)", "[console] links"),
            ("https://tracker.example", "https://x.example/\\\"onmouseover=", "[console] links"),
            ("https://tracker.example", "//tracker.example", "[console] links"),
            ("[actions.page]\n", "[actions.view]\n", "page action"),
            ("[actions.page]\n", "[actions.page]\noperator = true\n", "[actions.page] operator"),
            ("operator = true\nconfirm", "confirm", "[actions.restart] confirm"),
            ("[console]", "[console]\nsurprise = 1", "unknown field"),
        ] {
            let text = APP.replace(from, to);
            assert_ne!(text, APP, "{from}");
            let err = Manifest::parse(&text).unwrap_err();
            assert!(err.contains(want) && (err.contains("Fix:") || want == "unknown field"), "{want}: {err}");
        }
        // Without [console] or operator actions, any kind still parses.
        assert!(Manifest::parse(GOOD).is_ok());
    }
}
