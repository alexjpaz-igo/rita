//! Approval modes: how an ask is answered, chosen by context. `rita approvals show|set`.
//!
//! A rule that names a grant asks. Who may answer is configured, most specific first:
//! `[approvals.rules] <id>`, then `[approvals.tags] <tag>` (tags of the targets the call names),
//! then `[approvals.agents] interactive|headless`, then `default`; the built-in default is
//! `["token", "channel"]`. Layers, lowest first: the profile chain, the profile's
//! `[approvals.devices.<hostname>]`, then the operator's own file (`approvals.toml` in the operator
//! directory), which this command and `rita setup` write.
//!
//! | Mode | Who answers |
//! | --- | --- |
//! | `token` | The operator: `rita grant approve` or the console, with the operator token. Always accepted unless `deny` |
//! | `chat` | The person at the keyboard, in Claude Code's own permission prompt |
//! | `channel` | An allow-listed operator's coded reply in Slack or Discord |
//! | `auto` | Nobody: allowed and audited. For throwaway sandboxes |
//! | `deny` | Nobody: no approval is possible |
//!
//! Limits no setting lifts: a headless agent never gets `chat` or `auto` on a production-tagged
//! target; with permissions bypassed `chat` is answered by a reply code (below); modes choose how
//! an ask is answered, never whether a rule applies. Policy changes (profile edits) need `token`
//! unless the operator file says `[approvals.policy_change] modes = [...]`, which only
//! `rita approvals set policy_change ...` (operator terminal and token) writes; a profile cannot.
//!
//! With permissions bypassed (or any mode with no prompt) `chat` is answered by a reply instead:
//! the person sees a one-time code (Claude Code's `systemMessage`, which the model does not get)
//! and approves by sending exactly `approve <code>` as their next message. The code is an HMAC of
//! the request id under `<state>/keys/reply.key`, computed by the hook client when it prints the
//! notice and again when the prompt arrives; it is in no audit row and no outcome the model sees.
//! A prompt that is anything more than `approve <code>...` (a subagent's report, another session's
//! message, pasted text) approves nothing.
//!
//! A policy change that waits is offered the same way when `policy_change` accepts `chat`: the
//! first prompt of each session shows the person a code for that change (`policy/<id>` under the
//! same key), and `approve <code>` applies it as `rita policy approve <id>` would, recorded by
//! `chat:reply`. Sandbox paths that wait still need the terminal.
//!
//! `chat_phrase` (operator file only, off by default) is the development shortcut: a prompt that
//! is exactly one of [`PHRASES`] approves every waiting reply ask of the session that `chat` may
//! answer, plus the waiting policy change when `policy_change` accepts `chat`. Never in a headless
//! session, never for an ask on a production-tagged target, never for a token-only ask. It is a
//! weaker guarantee than the code: a peer session's message that is exactly the phrase counts.
//!
//! Chat answers are inferred: Claude Code does not report the prompt's answer to hooks. The call
//! running (PostToolUse) records `grant_approved` by `chat`; the same call asked again, the end of
//! the turn (Claude Code's `Stop`), the next prompt or the session's end without it having run
//! records `grant_denied` by `chat`.

use crate::app;
use clap::{Arg, ArgAction, ArgMatches, Command};
use rita_core::{grants, operator, util, Answer, Asker, Engine};
use rita_sdk::{EventKind, Request};
use rita_store::Store;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const MODES: &[&str] = &["token", "chat", "channel", "auto", "deny"];
const BUILT_IN: &[&str] = &["token", "channel"];
const OPERATOR_LAYER: &str = "operator file";
/// The store namespace of each pending request's accepted modes. Plugins cannot read it.
const NS_MODES: &str = "approval-modes";
/// Open chat asks: `<session>/<call hash>` to the request they wait on.
const NS_CHAT: &str = "chat-asks";
/// Asks answered by a reply code: `<session>/<request id>` -> the call, scope and whether it is approved.
const NS_REPLY: &str = "reply-asks";
/// Crockford base32: no I, L, O or U, so a code is not an English word.
const REPLY_ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Sessions that were shown the code for a waiting policy change: `<session>/<change id>`.
const NS_POLICY_OFFER: &str = "policy-offers";
/// With `chat_phrase` on, a prompt that is exactly one of these (any case, trailing `.` or `!`
/// allowed) approves what `chat` may answer in its session. Kept short on purpose.
pub const PHRASES: &[&str] = &[
    "approve",
    "approved",
    "i approve",
    "yes, approve",
    "approve all",
    "i approve the grant",
    "i approve the policy",
    "i approve of the grant",
    "i approve of the policy",
];

/// `approvals.toml` beside the operator token: the operator's directory, which core policy keeps
/// agents out of.
pub fn operator_file() -> PathBuf {
    operator::token_path().with_file_name("approvals.toml")
}

/// One layer of settings: the `[approvals]` table and where it came from.
pub struct Layer {
    pub name: String,
    pub table: toml::Table,
}

/// Every layer that sets approval modes, lowest first.
pub struct Config {
    pub layers: Vec<Layer>,
    pub targets: toml::Table,
    pub errors: Vec<String>,
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn read_operator_file() -> Result<toml::Table, String> {
    let path = operator_file();
    match std::fs::read_to_string(&path) {
        Err(_) => Ok(toml::Table::new()),
        Ok(text) => {
            let t: toml::Table = toml::from_str(&text).map_err(|e| format!("{}: {}", path.display(), e.message()))?;
            Ok(t.get("approvals").and_then(toml::Value::as_table).cloned().unwrap_or_default())
        }
    }
}

impl Config {
    pub fn load(profile: Option<&rita_core::profile::Profile>) -> Config {
        let mut c = Config { layers: Vec::new(), targets: toml::Table::new(), errors: Vec::new() };
        if let Some(p) = profile {
            // A child's [approvals] entries replace its parent's, one table level deep.
            let mut table = toml::Table::new();
            for (key, value) in p.approvals.iter().flatten() {
                match (table.get_mut(key), value) {
                    (Some(toml::Value::Table(have)), toml::Value::Table(more)) => have.extend(more.clone()),
                    (_, v) => {
                        table.insert(key.clone(), v.clone());
                    }
                }
            }
            let devices = table.remove("devices");
            if table.remove("policy_change").is_some() {
                c.errors.push(format!(
                    "profile {:?}: [approvals.policy_change] is ignored in a profile. Only the operator sets it, with \
                     `rita approvals set policy_change <modes>` in their own terminal.",
                    p.name
                ));
            }
            if table.remove("chat_phrase").is_some() {
                c.errors.push(format!(
                    "profile {:?}: chat_phrase is ignored in a profile. Only the operator sets it, with \
                     `rita approvals set chat_phrase on|off` in their own terminal.",
                    p.name
                ));
            }
            c.layers.push(Layer { name: format!("profile {}", p.name), table });
            let host = hostname();
            if let Some(t) = devices.as_ref().and_then(|d| d.get(&host)).and_then(toml::Value::as_table) {
                c.layers.push(Layer { name: format!("profile {}, device {host}", p.name), table: t.clone() });
            }
            c.targets = p.targets.clone();
        }
        match read_operator_file() {
            Ok(table) => c.layers.push(Layer { name: OPERATOR_LAYER.into(), table }),
            Err(e) => c.errors.push(format!("{e}. The operator file is ignored until it is fixed.")),
        }
        c
    }

    /// The most specific layer's value for `key`, or for `key` inside `section`.
    fn get(&self, section: Option<&str>, key: &str) -> Option<(&toml::Value, &str)> {
        self.layers.iter().rev().find_map(|l| {
            let v = match section {
                None => l.table.get(key),
                Some(s) => l.table.get(s).and_then(toml::Value::as_table).and_then(|t| t.get(key)),
            };
            v.map(|v| (v, l.name.as_str()))
        })
    }

    fn modes(&self, section: Option<&str>, key: &str) -> Option<(Vec<String>, String)> {
        let (v, from) = self.get(section, key)?;
        Some(match parse_modes(v) {
            Ok(m) => (m, from.to_string()),
            // A value that does not parse answers with the token only: never looser than the default.
            Err(e) => (vec!["token".into()], format!("{from} (invalid: {e}; using token)")),
        })
    }

    pub fn production_tags(&self) -> Vec<String> {
        match self.get(None, "production_tags").and_then(|(v, _)| v.as_array().cloned()) {
            Some(a) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            None => vec!["prod".into(), "production".into()],
        }
    }

    pub fn chat_scope(&self) -> (String, String) {
        match self.get(None, "chat_scope") {
            Some((toml::Value::String(s), from)) if s == "session" || s == "call" => (s.clone(), from.into()),
            _ => ("call".into(), "built-in".into()),
        }
    }

    /// The modes that may approve a policy change. Read from the operator file only.
    pub fn policy_change(&self) -> (Vec<String>, String) {
        let op = self.layers.iter().find(|l| l.name == OPERATOR_LAYER);
        let v = op.and_then(|l| l.table.get("policy_change")).and_then(|t| t.get("modes"));
        match v.map(parse_modes) {
            Some(Ok(m)) if !m.is_empty() => (m, OPERATOR_LAYER.into()),
            _ => (vec!["token".into()], "built-in".into()),
        }
    }

    /// Whether a plain phrase approves (`chat_phrase`). Read from the operator file only; off unless
    /// it says `true`.
    pub fn chat_phrase(&self) -> (bool, String) {
        let operator = self.layers.iter().rev().find(|l| l.name == OPERATOR_LAYER);
        match operator.and_then(|l| l.table.get("chat_phrase")) {
            Some(toml::Value::Boolean(on)) => (*on, OPERATOR_LAYER.into()),
            Some(_) => (false, format!("{OPERATOR_LAYER} (invalid: not true or false; using off)")),
            None => (false, "built-in".into()),
        }
    }

    /// The tags of every target the text names: by its name or one of its `match` strings.
    pub fn tags_for(&self, text: &str) -> Vec<String> {
        let mut tags = Vec::new();
        for (name, t) in &self.targets {
            let mut needles = vec![name.clone()];
            needles.extend(t.get("match").and_then(toml::Value::as_array).into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)));
            if needles.iter().any(|n| names(text, n)) {
                for tag in t.get("tags").and_then(toml::Value::as_array).into_iter().flatten().filter_map(toml::Value::as_str) {
                    if !tags.iter().any(|x| x == tag) {
                        tags.push(tag.to_string());
                    }
                }
            }
        }
        tags
    }

    /// The tags of a call: those of the targets its input names, and those of the `owner/repo` of
    /// the git `origin` remote around its working directory (so `gh issue create` in an
    /// InspectionGo checkout carries InspectionGo's tags without `-R`). Both count: a call that
    /// names another repository than its checkout carries the tags of both. Returns the repo too.
    pub fn tags_for_call(&self, req: &Request) -> (Vec<String>, Option<String>) {
        let text = match req.event {
            EventKind::Prompt => req.input["prompt"].as_str().unwrap_or_default().to_string(),
            _ => req.tool_input().to_string(),
        };
        let mut tags = self.tags_for(&text);
        let repo = origin_repo(req.cwd());
        for t in repo.as_deref().map(|r| self.tags_for(r)).unwrap_or_default() {
            if !tags.contains(&t) {
                tags.push(t);
            }
        }
        (tags, repo)
    }

    /// Who may answer an ask in this context, and which setting said so.
    pub fn resolve(&self, ctx: &Context) -> Resolution {
        let mut found = self.modes(Some("rules"), &ctx.rule).map(|(m, f)| (m, format!("rule {} ({f})", ctx.rule)));
        if found.is_none() {
            // Several tagged targets: only the modes every one of them accepts.
            for tag in &ctx.tags {
                if let Some((m, f)) = self.modes(Some("tags"), tag) {
                    found = Some(match found {
                        None => (m, format!("tag {tag} ({f})")),
                        Some((have, from)) => (have.into_iter().filter(|x| m.contains(x)).collect(), format!("{from}, tag {tag} ({f})")),
                    });
                }
            }
        }
        let found = found
            .or_else(|| self.modes(Some("agents"), &ctx.kind).map(|(m, f)| (m, format!("{} agents ({f})", ctx.kind))))
            .or_else(|| self.modes(None, "default").map(|(m, f)| (m, format!("default ({f})"))))
            .unwrap_or_else(|| (BUILT_IN.iter().map(|s| s.to_string()).collect(), "built-in default".into()));
        let (mut modes, source) = found;
        let mut limits = Vec::new();
        let prod = self.production_tags();
        if ctx.kind != "interactive" && ctx.tags.iter().any(|t| prod.contains(t)) && modes.iter().any(|m| m == "chat" || m == "auto") {
            modes.retain(|m| m != "chat" && m != "auto");
            limits.push("a headless agent cannot use chat or auto on a production target".to_string());
        }
        // No permission prompt in this mode: chat is answered by a reply code instead.
        let promptable = matches!(ctx.permission_mode.as_str(), "" | "default" | "acceptEdits" | "plan");
        let reply = !promptable && modes.iter().any(|m| m == "chat");
        Resolution { modes, source, limits, reply }
    }
}

/// Whether `needle` appears in `text` as a whole name (not inside a longer word).
fn names(text: &str, needle: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    !needle.is_empty()
        && text.match_indices(needle).any(|(at, _)| {
            !text[..at].chars().next_back().is_some_and(word) && !text[at + needle.len()..].chars().next().is_some_and(word)
        })
}

pub fn parse_modes(v: &toml::Value) -> Result<Vec<String>, String> {
    let list: Vec<&toml::Value> = match v {
        toml::Value::Array(a) => a.iter().collect(),
        other => vec![other],
    };
    let mut out = Vec::new();
    for m in list {
        let s = m.as_str().ok_or_else(|| format!("{m:?} is not a mode name"))?;
        if !MODES.contains(&s) {
            return Err(format!("{s:?} is not a mode. Use one of: {}", MODES.join(", ")));
        }
        if !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    }
    Ok(out)
}

/// The `owner/repo` of the git `origin` remote of the checkout around `cwd`, read from its config
/// file: no git process, no network. None outside a checkout or without an `origin`. Cached per
/// directory for the life of the process (a changed remote is seen after `rita restart`).
pub fn origin_repo(cwd: &str) -> Option<String> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    if cwd.is_empty() {
        return None;
    }
    let cache = CACHE.get_or_init(Default::default);
    if let Some(hit) = cache.lock().unwrap_or_else(|p| p.into_inner()).get(cwd) {
        return hit.clone();
    }
    let found = origin_url(Path::new(cwd)).and_then(|u| repo_of_url(&u));
    cache.lock().unwrap_or_else(|p| p.into_inner()).insert(cwd.to_string(), found.clone());
    found
}

/// The `url` of `[remote "origin"]` in the git config of the checkout around `cwd`. A worktree's
/// `.git` file points at its git dir, whose `commondir` holds the shared config.
fn origin_url(cwd: &Path) -> Option<String> {
    let top = cwd.ancestors().find(|d| d.join(".git").exists())?;
    let mut git = top.join(".git");
    if git.is_file() {
        let text = std::fs::read_to_string(&git).ok()?;
        git = top.join(text.trim().strip_prefix("gitdir:")?.trim());
        if let Ok(common) = std::fs::read_to_string(git.join("commondir")) {
            git = git.join(common.trim());
        }
    }
    let config = std::fs::read_to_string(git.join("config")).ok()?;
    let mut origin = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            origin = line.split_whitespace().collect::<String>() == "[remote\"origin\"]";
        } else if let Some((k, v)) = line.split_once('=').filter(|_| origin) {
            if k.trim() == "url" {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

/// `owner/repo` from a remote URL: `git@host:owner/repo.git`, `ssh://git@host/owner/repo`,
/// `https://[user@]host/owner/repo.git`. None for a local path.
pub fn repo_of_url(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    let path = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?.1,
        None => match url.split_once(':') {
            Some((host, path)) if !host.contains('/') => path,
            _ => return None,
        },
    };
    let path = path.strip_suffix(".git").unwrap_or(path);
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        [.., owner, repo] => Some(format!("{owner}/{repo}")),
        _ => None,
    }
}

pub struct Context {
    pub rule: String,
    pub tags: Vec<String>,
    /// `interactive` or `headless`.
    pub kind: String,
    /// Claude Code's permission mode for this call, when the adapter knows it.
    pub permission_mode: String,
}

pub struct Resolution {
    pub modes: Vec<String>,
    pub source: String,
    /// The built-in limits that removed a mode, in words.
    pub limits: Vec<String>,
    /// `chat` is answered by a reply code, not Claude Code's prompt (the permission mode has none).
    pub reply: bool,
}

impl Resolution {
    pub fn denies(&self) -> bool {
        self.modes.is_empty() || self.modes.iter().any(|m| m == "deny")
    }
}

/// `interactive` when a person drives the agent, `headless` otherwise. Set by the hook client from
/// its own environment (the agent's runtime sets it; the model cannot): `RITA_AGENT_KIND`, else
/// Claude Code's entrypoint (`cli` is the interactive terminal). Unknown means headless.
pub fn agent_kind(env: &dyn Fn(&str) -> Option<String>) -> &'static str {
    match env("RITA_AGENT_KIND").as_deref() {
        Some("interactive") => "interactive",
        Some(_) => "headless",
        None if env("CLAUDE_CODE_ENTRYPOINT").as_deref() == Some("cli") => "interactive",
        None => "headless",
    }
}

/// The modes a pending request accepts, as recorded when it was asked. A request opened with no
/// record (a plugin action's grant) accepts the built-in default.
pub fn accepted(store: &dyn Store, grant_id: &str) -> Vec<String> {
    match store.kv_get(NS_MODES, grant_id).ok().flatten() {
        Some(text) => serde_json::from_str(&text).unwrap_or_else(|_| vec!["deny".into()]),
        None => BUILT_IN.iter().map(|s| s.to_string()).collect(),
    }
}

/// The mode an author answers with: the operator token, a channel, or the chat prompt.
pub fn mode_of(by: &str) -> &str {
    match by {
        "operator" => "token",
        "chat" | "chat:reply" | "chat:phrase" => "chat",
        b if b.starts_with("channel:") => "channel",
        _ => "deny",
    }
}

/// Whether `by` may approve the pending request `grant_id`. The operator token always may, unless
/// the request is `deny`; every other mode must be among the request's accepted modes.
pub fn check(store: &dyn Store, grant_id: &str, by: &str) -> Result<(), String> {
    let modes = accepted(store, grant_id);
    let mode = mode_of(by);
    let ok = !modes.iter().any(|m| m == "deny") && (mode == "token" || modes.iter().any(|m| m == mode));
    if ok {
        return Ok(());
    }
    Err(format!(
        "grant {grant_id} cannot be approved by {mode}: it accepts {}. Fix: the operator runs `rita grant approve {grant_id}` \
         in their own terminal{}.",
        if modes.is_empty() { "nothing".into() } else { modes.join(", ") },
        if modes.iter().any(|m| m == "deny") { " after changing the approval mode (`rita approvals show`)" } else { "" }
    ))
}

fn call_key(req: &Request) -> String {
    let call = json!([req.tool_name(), req.tool_input()]);
    format!("{}/{}", req.session, &util::sha256_hex(call.to_string().as_bytes())[..16])
}

fn record_mode(store: &dyn Store, grant_id: &str, modes: &[String], now: i64) {
    // Asked again in a stricter context: keep only what both accept.
    let mut keep: Vec<String> = modes.to_vec();
    if let Some(have) = store.kv_get(NS_MODES, grant_id).ok().flatten().and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok()) {
        keep.retain(|m| have.contains(m));
    }
    let _ = store.kv_put(NS_MODES, grant_id, &json!(keep).to_string(), now);
}

/// Sees each adapter event before the engine decides it (`sessions::Tracker`), to record a chat
/// answer: the call that was asked about ran, or the turn moved on without it.
/// Returns lines of context for the agent (a reply that approved something says so).
pub fn observe(engine: &Engine, req: &Request) -> Vec<String> {
    match req.event {
        EventKind::PostTool => {
            settle(engine, &call_key(req), true, "the call ran after Claude Code's permission prompt");
            close_reply(engine, req);
        }
        EventKind::PreTool => settle(engine, &call_key(req), false, "the same call was asked again without having run"),
        EventKind::Prompt => {
            settle_session(engine, &req.session, "the turn moved on without the call having run");
            return answer_reply(engine, req);
        }
        EventKind::SessionEnd => {
            settle_session(engine, &req.session, "the turn moved on without the call having run");
            for ns in [NS_REPLY, NS_POLICY_OFFER] {
                for (key, _) in engine.store.kv_list(ns, &format!("{}/", req.session)).unwrap_or_default() {
                    let _ = engine.store.kv_delete(ns, &key);
                }
            }
        }
        EventKind::SessionStart => {}
    }
    Vec::new()
}

/// The one-time code for request `id`: 6 characters (Crockford base32) of an HMAC under
/// `<state>/keys/reply.key`, made on first use and readable by the owner only.
pub fn reply_code(home: &rita_core::Home, id: &str) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let path = home.state.join("keys/reply.key");
    let key = match std::fs::read(&path) {
        Ok(k) if k.len() == 32 => k,
        _ => {
            let k = util::random_bytes().ok()?.to_vec();
            std::fs::create_dir_all(path.parent()?).ok()?;
            std::fs::write(&path, &k).ok()?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).ok()?;
            k
        }
    };
    let mac = util::hmac_sha256(&key, format!("reply/{id}").as_bytes());
    Some(mac.iter().take(6).map(|b| REPLY_ALPHABET[(*b & 31) as usize] as char).collect())
}

/// The codes in a prompt that is exactly `approve <code> [<code>...]` (any case, nothing else).
pub fn reply_codes(prompt: &str) -> Vec<String> {
    let text = prompt.trim();
    if text.len() > 80 || text.contains('\n') {
        return Vec::new();
    }
    let mut words = text.split(|c: char| c.is_whitespace() || c == ',').filter(|w| !w.is_empty());
    if !words.next().is_some_and(|w| w.eq_ignore_ascii_case("approve")) {
        return Vec::new();
    }
    let codes: Vec<String> = words.map(|w| w.to_ascii_uppercase()).collect();
    let valid = |c: &String| c.len() == 6 && c.bytes().all(|b| REPLY_ALPHABET.contains(&b));
    if codes.is_empty() || !codes.iter().all(valid) {
        return Vec::new();
    }
    codes
}

/// Whether a prompt is exactly one of [`PHRASES`]: any case, spaces collapsed, one trailing `.`
/// or `!` (or several) allowed, nothing else.
pub fn approve_phrase(prompt: &str) -> bool {
    let text = prompt.trim();
    if text.len() > 40 || text.contains('\n') {
        return false;
    }
    let text = text.trim_end_matches(['.', '!']).to_ascii_lowercase();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    PHRASES.contains(&text.as_str())
}

/// Whether a phrase may answer an ask: `chat_phrase` is on, a person drives the session
/// (`interactive`), the ask names no production-tagged target and `chat` is among its modes.
pub fn phrase_may_answer(on: bool, kind: &str, prod: bool, modes: &[String]) -> bool {
    on && kind == "interactive" && !prod && !modes.iter().any(|m| m == "deny") && modes.iter().any(|m| m == "chat")
}

/// The code that approves the waiting policy change `id` by reply.
pub fn policy_code(home: &rita_core::Home, id: &str) -> Option<String> {
    reply_code(home, &format!("policy/{id}"))
}

/// The policy change that waits for a decision, when `policy_change` lets `chat` answer it.
fn chat_policy_change(engine: &Engine, config: &Config) -> Option<Value> {
    if !config.policy_change().0.iter().any(|m| m == "chat") {
        return None;
    }
    crate::commands::policy::pending(&*engine.store).ok().flatten().filter(|c| c["status"] == "pending")
}

/// A prompt that is `approve <code>`: approve the session's waiting asks (and the waiting policy
/// change) whose code it names. With `chat_phrase` on, a prompt that is exactly a phrase approves
/// every waiting ask the phrase may answer, and the waiting policy change.
fn answer_reply(engine: &Engine, req: &Request) -> Vec<String> {
    let prompt = req.input["prompt"].as_str().unwrap_or_default();
    let codes = reply_codes(prompt);
    let phrase = codes.is_empty() && approve_phrase(prompt);
    if codes.is_empty() && !phrase {
        return Vec::new();
    }
    let config = Config::load(engine.loaded().profile.as_ref());
    let kind = req.input["agent_kind"].as_str().unwrap_or("headless");
    let phrase_on = config.chat_phrase().0;
    if phrase && !(phrase_on && kind == "interactive") {
        return Vec::new();
    }
    let store = &*engine.store;
    let mut out = Vec::new();
    if let Some(change) = chat_policy_change(engine, &config) {
        let id = change["id"].as_str().unwrap_or_default().to_string();
        // Only in a session the change was offered to: the person there saw the code.
        let offered = store.kv_get(NS_POLICY_OFFER, &format!("{}/{id}", req.session)).ok().flatten().is_some();
        let by_code = policy_code(&engine.home, &id).is_some_and(|c| codes.contains(&c));
        if offered && (by_code || phrase) {
            let by = if phrase { "chat:phrase" } else { "chat:reply" };
            match crate::commands::policy::decide(store, Some(&id), true, by) {
                Ok(_) => {
                    engine.reload();
                    out.push(format!("rita: the operator approved policy change {id} by {}; it is in force.", by.replace(':', " ")));
                }
                Err(e) => out.push(format!("rita: the reply did not approve policy change {id}: {e}")),
            }
        }
    }
    for (key, text) in store.kv_list(NS_REPLY, &format!("{}/", req.session)).unwrap_or_default() {
        let Some(mut open) = serde_json::from_str::<Value>(&text).ok().filter(|o| o["approved"] == false) else { continue };
        let id = key.rsplit('/').next().unwrap_or_default().to_string();
        let matched = if phrase {
            phrase_may_answer(phrase_on, kind, open["prod"] != false, &accepted(store, &id))
        } else {
            reply_code(&engine.home, &id).is_some_and(|c| codes.contains(&c))
        };
        if !matched {
            continue;
        }
        let by = if phrase { "chat:phrase" } else { "chat:reply" };
        let extra = json!({"via": "chat", "reply": true, "phrase": phrase, "scope": open["scope"]});
        match app::grant_apply(store, &engine.home, &json!({"action": "approve", "id": id}), by, extra) {
            Ok(_) => {
                open["approved"] = json!(true);
                let _ = store.kv_put(NS_REPLY, &key, &open.to_string(), util::now_ms());
                let lasts = if open["scope"] == "session" { "for the rest of this session" } else { "for one run of that call" };
                out.push(format!("rita: the operator approved grant request {id} by reply, {lasts}. Retry the call that was waiting."));
            }
            Err(e) => out.push(format!("rita: the reply did not approve {id}: {e}")),
        }
    }
    out
}

/// After an approved reply's call ran: a one-call approval is closed.
fn close_reply(engine: &Engine, req: &Request) {
    let store = &*engine.store;
    let call = call_key(req);
    for (key, text) in store.kv_list(NS_REPLY, &format!("{}/", req.session)).unwrap_or_default() {
        let Ok(open) = serde_json::from_str::<Value>(&text) else { continue };
        if open["approved"] != true || open["call"] != call.as_str() {
            continue;
        }
        let _ = store.kv_delete(NS_REPLY, &key);
        if open["scope"] != "session" {
            let id = key.rsplit('/').next().unwrap_or_default();
            let close = json!({"action": "revoke", "id": id});
            let _ = app::grant_apply(store, &engine.home, &close, "chat:once", json!({"via": "chat", "scope": "call"}));
        }
    }
}

/// On a session's first prompt (or its start), offer the policy change that waits, when `chat` may
/// approve it: marks the outcome so the hook client shows the person its code (`systemMessage`),
/// after the decision is recorded. Once per session and change.
pub fn offer_policy(engine: &Engine, session: &str, kind: &str, out: &mut rita_sdk::Outcome) {
    if session.is_empty() || out.approval.is_some() {
        return;
    }
    let config = Config::load(engine.loaded().profile.as_ref());
    let Some(change) = chat_policy_change(engine, &config) else { return };
    let id = change["id"].as_str().unwrap_or_default();
    let key = format!("{session}/{id}");
    let store = &*engine.store;
    if store.kv_get(NS_POLICY_OFFER, &key).ok().flatten().is_some() {
        return;
    }
    let _ = store.kv_put(NS_POLICY_OFFER, &key, "1", util::now_ms());
    let diff: Vec<Value> = change["diff"].as_array().into_iter().flatten().take(3).cloned().collect();
    let more = change["diff"].as_array().map_or(0, |d| d.len().saturating_sub(3));
    let phrase = config.chat_phrase().0 && kind == "interactive";
    out.approval = Some(json!({"mode": "policy_reply", "change": id, "diff": diff, "more": more, "phrase": phrase}));
}

/// Record every open chat ask of a session as denied: the turn moved on, or ended (`turn_end`),
/// without the call having run. Returns how many were settled.
pub fn settle_session(engine: &Engine, session: &str, why: &str) -> usize {
    let open = engine.store.kv_list(NS_CHAT, &format!("{session}/")).unwrap_or_default();
    for (key, _) in &open {
        settle(engine, key, false, why);
    }
    open.len()
}

/// The binary's [`Asker`]: resolves the modes for each ask.
pub struct Modes;

impl Asker for Modes {
    fn ask(&self, engine: &Engine, req: &Request, rule: &str, grant: &str, reason: &str, dry: bool) -> Answer {
        let loaded = engine.loaded();
        let config = Config::load(loaded.profile.as_ref());
        let (tags, repo) = config.tags_for_call(req);
        let ctx = Context {
            rule: rule.into(),
            tags,
            kind: req.input["agent_kind"].as_str().unwrap_or("headless").into(),
            permission_mode: req.input["permission_mode"].as_str().unwrap_or_default().into(),
        };
        let r = config.resolve(&ctx);
        let (scope, _) = config.chat_scope();
        let mut approval = json!({"modes": r.modes, "source": r.source, "tags": ctx.tags, "agent": ctx.kind});
        if let Some(repo) = repo {
            approval["repo"] = json!(repo);
        }
        if !r.limits.is_empty() {
            approval["limits"] = json!(r.limits);
        }
        if r.denies() {
            approval["mode"] = json!("deny");
            let why = if r.limits.is_empty() { String::new() } else { format!(" ({})", r.limits.join("; ")) };
            return Answer::Deny(
                format!(
                    "No approval is possible here: the approval mode is deny, from {}{why}. Fix: do this another way, or \
                     the operator changes the mode (`rita approvals show`).",
                    r.source
                ),
                approval,
            );
        }
        if r.modes.iter().any(|m| m == "auto") {
            approval["mode"] = json!("auto");
            return Answer::Allow(approval);
        }
        let chat = r.modes.iter().any(|m| m == "chat");
        if chat && r.reply {
            approval["mode"] = json!("reply");
            approval["scope"] = json!(scope);
            let prod = config.production_tags().iter().any(|t| ctx.tags.contains(t));
            approval["phrase"] = json!(phrase_may_answer(config.chat_phrase().0, &ctx.kind, prod, &r.modes));
            if !dry {
                let now = util::now_ms();
                let store = &*engine.store;
                if let Ok(g) = grants::request(store, grant, &req.session, rule, reason, now) {
                    record_mode(store, &g.id, &r.modes, now);
                    approval["request"] = json!(g.id);
                    let open = json!({"call": call_key(req), "scope": scope, "ms": now, "approved": false, "prod": prod});
                    let _ = store.kv_put(NS_REPLY, &format!("{}/{}", req.session, g.id), &open.to_string(), now);
                }
            }
            return Answer::Ask {
                how: Some(format!(
                    "This needs the grant {grant:?}. Claude Code has no permission prompt in this mode, so rita showed \
                     the operator a one-time code outside this conversation (you do not see it). Tell them the call \
                     is waiting for their approval; when they reply with the code, retry the call once. Or the \
                     operator runs `rita grant approve {{id}}` in their own terminal."
                )),
                approval,
            };
        }
        let mut how = Vec::new();
        if chat {
            approval["scope"] = json!(scope);
            let lasts = if scope == "session" { "for the rest of this session" } else { "for this call" };
            how.push(format!(
                "This needs the grant {grant:?}. Claude Code asks you now: allow to approve it {lasts} (recorded as \
                 approved via chat), or deny."
            ));
        }
        let lead = if chat { "Or" } else { "This needs the grant" };
        let lead = if chat { lead.to_string() } else { format!("{lead} {grant:?}, which only the operator can issue:") };
        how.push(format!("{lead} the operator runs `rita grant approve {{id}}` in their own terminal"));
        if r.modes.iter().any(|m| m == "channel") {
            how.push("or answers the ask in a channel".into());
        }
        let mut how = how.join(" ");
        how.push_str(if chat { "." } else { "; then retry the call." });
        if !dry {
            let now = util::now_ms();
            let store = &*engine.store;
            if let Ok(g) = grants::request(store, grant, &req.session, rule, reason, now) {
                record_mode(store, &g.id, &r.modes, now);
                if chat {
                    let open = json!({"grant": g.id, "scope": scope, "ms": now});
                    let _ = store.kv_put(NS_CHAT, &call_key(req), &open.to_string(), now);
                }
            }
        }
        Answer::Ask { how: Some(how), approval }
    }

    fn tags(&self, engine: &Engine, req: &Request) -> Vec<String> {
        Config::load(engine.loaded().profile.as_ref()).tags_for_call(req).0
    }
}

/// Record the answer to an open chat ask, if there is one for this key.
fn settle(engine: &Engine, key: &str, allowed: bool, evidence: &str) {
    let store = &*engine.store;
    let Some(open) = store.kv_get(NS_CHAT, key).ok().flatten().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
        return;
    };
    let _ = store.kv_delete(NS_CHAT, key);
    let id = open["grant"].as_str().unwrap_or_default();
    let extra = json!({"via": "chat", "inferred": evidence, "scope": open["scope"]});
    let action = if allowed { "approve" } else { "deny" };
    let applied = app::grant_apply(store, &engine.home, &json!({"action": action, "id": id}), "chat", extra);
    if let Err(e) = &applied {
        eprintln!("rita: the chat answer for grant {id} was not recorded: {e}");
    }
    // A one-call approval is closed as soon as it is recorded: the call it was for has run.
    if allowed && applied.is_ok() && open["scope"] != "session" {
        let close = json!({"action": "revoke", "id": id});
        let _ = app::grant_apply(store, &engine.home, &close, "chat:once", json!({"via": "chat", "scope": "call"}));
    }
}

// --- the command ---------------------------------------------------------------------------------

pub fn command() -> Command {
    Command::new("approvals")
        .about("How asks are answered (token, chat, channel, auto, deny), by context")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(Command::new("show").about("The effective mode for each context").arg(Arg::new("json").long("json").action(ArgAction::SetTrue)))
        .subcommand(
            Command::new("set")
                .about("Set a mode in the operator's own file (operator terminal and token)")
                .arg(Arg::new("context").required(true).help("default, rule:<id>, tag:<tag>, agent:interactive|headless, chat_scope, chat_phrase or policy_change"))
                .arg(Arg::new("modes").required(true).num_args(1..).help("One or more of token, chat, channel, auto, deny (or call|session for chat_scope, on|off for chat_phrase); `unset` removes it")),
        )
}

pub fn run(m: &ArgMatches) -> i32 {
    match m.subcommand() {
        Some(("show", sub)) => show(sub.get_flag("json")),
        Some(("set", sub)) => {
            let context = sub.get_one::<String>("context").expect("required");
            let values: Vec<String> = sub.get_many::<String>("modes").expect("required").cloned().collect();
            match operator_write(|t| set(t, context, &values)) {
                Ok(()) => {
                    println!("{context} = {} (in {}). See `rita approvals show`.", values.join(", "), operator_file().display());
                    0
                }
                Err(e) => app::fail(e),
            }
        }
        _ => unreachable!("clap checks the subcommand"),
    }
}

/// A write to the operator's approvals file: a person at a terminal, with the operator token.
pub fn operator_write(change: impl FnOnce(&mut toml::Table) -> Result<(), String>) -> Result<(), String> {
    let env = |k: &str| std::env::var(k).ok();
    grants::ensure_operator(std::io::stdin().is_terminal(), &env)?;
    operator::verify(Some(&operator::load_or_create()?))?;
    let mut table = read_operator_file()?;
    change(&mut table)?;
    write_operator_file(&table)
}

/// Apply `rita approvals set <context> <values>` to an `[approvals]` table.
pub fn set(t: &mut toml::Table, context: &str, values: &[String]) -> Result<(), String> {
    let unset = values == ["unset"];
    let list = || -> Result<toml::Value, String> {
        let v = toml::Value::Array(values.iter().map(|s| toml::Value::String(s.clone())).collect());
        parse_modes(&v)?;
        Ok(v)
    };
    let (section, key) = match context.split_once(':') {
        Some(("rule", id)) => (Some("rules"), id),
        Some(("tag", tag)) => (Some("tags"), tag),
        Some(("agent", kind @ ("interactive" | "headless"))) => (Some("agents"), kind),
        None if context == "default" => (None, "default"),
        None if context == "policy_change" => (Some("policy_change"), "modes"),
        None if context == "chat_phrase" => {
            match values {
                [v] if v == "on" || v == "off" => t.insert("chat_phrase".into(), toml::Value::Boolean(v == "on")),
                _ if unset => t.remove("chat_phrase"),
                _ => return Err("chat_phrase is `on` or `off`.".into()),
            };
            return Ok(());
        }
        None if context == "chat_scope" => {
            match values {
                [v] if v == "call" || v == "session" => t.insert("chat_scope".into(), toml::Value::String(v.clone())),
                _ if unset => t.remove("chat_scope"),
                _ => return Err("chat_scope is `call` or `session`.".into()),
            };
            return Ok(());
        }
        _ => {
            return Err(format!(
                "{context:?} is not a context. Fix: use default, rule:<id>, tag:<tag>, agent:interactive, agent:headless, \
                 chat_scope, chat_phrase or policy_change."
            ))
        }
    };
    let value = if unset { None } else { Some(list()?) };
    match section {
        None => match value {
            Some(v) => {
                t.insert(key.into(), v);
            }
            None => {
                t.remove(key);
            }
        },
        Some(s) => {
            let entry = t.entry(s).or_insert_with(|| toml::Value::Table(toml::Table::new()));
            let table = entry.as_table_mut().ok_or_else(|| format!("[approvals] {s} is not a table in the operator file."))?;
            match value {
                Some(v) => {
                    table.insert(key.into(), v);
                }
                None => {
                    table.remove(key);
                }
            }
        }
    }
    Ok(())
}

fn quote(s: &str) -> String {
    json!(s).to_string()
}

fn render_value(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => quote(s),
        toml::Value::Array(a) => format!("[{}]", a.iter().map(render_value).collect::<Vec<_>>().join(", ")),
        toml::Value::Boolean(b) => b.to_string(),
        toml::Value::Integer(i) => i.to_string(),
        other => quote(&format!("{other:?}")),
    }
}

/// The operator file, written by rita. Values are strings and lists of strings.
pub fn render(t: &toml::Table) -> String {
    let mut out = String::from(
        "# How rita's asks are answered on this machine. Written by `rita setup` and `rita approvals set`.\n\
         # Modes: token, chat, channel, auto, deny. See `rita approvals show`.\n[approvals]\n",
    );
    for (k, v) in t.iter().filter(|(_, v)| !v.is_table()) {
        out += &format!("{k} = {}\n", render_value(v));
    }
    for (k, v) in t.iter().filter_map(|(k, v)| v.as_table().map(|v| (k, v))) {
        out += &format!("\n[approvals.{k}]\n");
        for (kk, vv) in v {
            let name = if kk.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') { kk.clone() } else { quote(kk) };
            out += &format!("{name} = {}\n", render_value(vv));
        }
    }
    out
}

fn write_operator_file(t: &toml::Table) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = operator_file();
    let tmp = path.with_extension("toml.tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::io::Write::write_all(&mut f, render(t).as_bytes()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Every context and its effective modes, as `rita approvals show` prints them.
pub fn report(config: &Config) -> Value {
    let mut rows = Vec::new();
    let mut row = |context: String, r: Resolution| {
        rows.push(json!({"context": context, "modes": r.modes, "from": r.source, "limits": r.limits}));
    };
    let ctx = |rule: &str, tags: &[String], kind: &str| Context {
        rule: rule.into(),
        tags: tags.to_vec(),
        kind: kind.into(),
        permission_mode: String::new(),
    };
    for kind in ["interactive", "headless"] {
        row(format!("any ask, {kind} agent"), config.resolve(&ctx("", &[], kind)));
    }
    let keys = |section: &str| -> Vec<String> {
        let mut k: Vec<String> = config
            .layers
            .iter()
            .filter_map(|l| l.table.get(section).and_then(toml::Value::as_table))
            .flat_map(|t| t.keys().cloned())
            .collect();
        k.sort();
        k.dedup();
        k
    };
    let rules = keys("rules");
    let mut tags = keys("tags");
    for t in config.production_tags() {
        if !tags.contains(&t) {
            tags.push(t);
        }
    }
    for rule in rules {
        row(format!("rule {rule}"), config.resolve(&ctx(&rule, &[], "interactive")));
    }
    for tag in tags {
        for kind in ["interactive", "headless"] {
            row(format!("tag {tag}, {kind} agent"), config.resolve(&ctx("", std::slice::from_ref(&tag), kind)));
        }
    }
    let (pc, from) = config.policy_change();
    rows.push(json!({"context": "policy change (loosening a profile)", "modes": pc, "from": from, "limits": []}));
    let (scope, from) = config.chat_scope();
    let (phrase, phrase_from) = config.chat_phrase();
    json!({"rows": rows, "chat_scope": scope, "chat_scope_from": from, "chat_phrase": phrase, "chat_phrase_from": phrase_from,
           "phrases": PHRASES, "file": operator_file(), "errors": config.errors})
}

fn show(as_json: bool) -> i32 {
    let home = app::home();
    let profile = rita_core::profile::Profile::load(&profile_name(&home), &home).ok();
    let report = report(&Config::load(profile.as_ref()));
    if as_json {
        println!("{report}");
        return 0;
    }
    let rows: Vec<Vec<String>> = report["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let modes: Vec<&str> = r["modes"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let limits: Vec<&str> = r["limits"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let from = if limits.is_empty() { r["from"].as_str().unwrap_or("").to_string() } else { format!("{}; limited: {}", r["from"].as_str().unwrap_or(""), limits.join("; ")) };
            vec![r["context"].as_str().unwrap_or("").to_string(), if modes.is_empty() { "deny".into() } else { modes.join(", ") }, from]
        })
        .collect();
    app::table(&["CONTEXT", "MODES", "FROM"], &rows);
    println!(
        "\nchat approvals last: {} ({}). The operator token always works unless the mode is deny.",
        report["chat_scope"].as_str().unwrap_or("call"),
        report["chat_scope_from"].as_str().unwrap_or("")
    );
    println!(
        "chat_phrase: {} ({}). When on, an interactive session's prompt that is exactly \"approve\" (or another phrase) \
         approves what chat may answer there, never production.",
        if report["chat_phrase"] == true { "on" } else { "off" },
        report["chat_phrase_from"].as_str().unwrap_or("")
    );
    println!("operator file: {}", report["file"].as_str().unwrap_or(""));
    println!(
        "change: rita approvals set default chat token   (or rule:<id>, tag:<tag>, agent:headless, chat_scope, chat_phrase, policy_change)"
    );
    for e in report["errors"].as_array().into_iter().flatten() {
        println!("warning: {}", e.as_str().unwrap_or(""));
    }
    0
}

/// The active profile's name, as the daemon would choose it.
fn profile_name(home: &rita_core::Home) -> String {
    if let Ok(p) = std::env::var("RITA_PROFILE") {
        return p;
    }
    std::fs::read_to_string(home.config.join("config.toml"))
        .ok()
        .and_then(|t| t.parse::<toml::Table>().ok())
        .and_then(|t| t.get("profile").and_then(|v| v.as_str().map(str::to_string)))
        .unwrap_or_else(|| "none".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str, targets: &str) -> Config {
        let t: toml::Table = toml::from_str(text).unwrap();
        Config {
            layers: vec![Layer { name: "profile p".into(), table: t }],
            targets: toml::from_str(targets).unwrap(),
            errors: vec![],
        }
    }

    fn ctx(rule: &str, tags: &[&str], kind: &str) -> Context {
        Context { rule: rule.into(), tags: tags.iter().map(|s| s.to_string()).collect(), kind: kind.into(), permission_mode: String::new() }
    }

    #[test]
    fn most_specific_wins() {
        let c = config(
            r#"default = "chat"
               [rules]
               no-sudo = ["token"]
               [tags]
               prod = "token"
               [agents]
               headless = ["channel", "token"]"#,
            "",
        );
        assert_eq!(c.resolve(&ctx("x", &[], "interactive")).modes, ["chat"]);
        assert_eq!(c.resolve(&ctx("x", &[], "headless")).modes, ["channel", "token"]);
        assert_eq!(c.resolve(&ctx("x", &["prod"], "interactive")).modes, ["token"]);
        let r = c.resolve(&ctx("no-sudo", &["prod"], "interactive"));
        assert_eq!((r.modes, r.source.starts_with("rule no-sudo")), (vec!["token".to_string()], true));
        assert_eq!(config("", "").resolve(&ctx("x", &[], "interactive")).modes, ["token", "channel"]);
    }

    /// Seeded red: no setting gives a headless agent chat or auto on production, and with Claude
    /// Code's prompt bypassed chat is answered by a reply code, not the prompt.
    #[test]
    fn built_in_limits_hold() {
        let c = config(r#"default = ["auto", "chat", "token"]"#, "");
        assert_eq!(c.resolve(&ctx("x", &["prod"], "headless")).modes, ["token"]);
        assert!(!c.resolve(&ctx("x", &["prod"], "headless")).limits.is_empty());
        assert_eq!(c.resolve(&ctx("x", &["prod"], "interactive")).modes, ["auto", "chat", "token"]);
        assert_eq!(c.resolve(&ctx("x", &["dev"], "headless")).modes, ["auto", "chat", "token"]);
        let mut bypass = ctx("x", &[], "interactive");
        bypass.permission_mode = "bypassPermissions".into();
        // No prompt in this mode: chat stays, answered by a reply code instead.
        let r = c.resolve(&bypass);
        assert_eq!(r.modes, ["auto", "chat", "token"]);
        assert!(r.reply);
        assert!(!c.resolve(&ctx("x", &[], "interactive")).reply, "a prompt exists: Claude Code's own");
        let only_chat = config(r#"default = "chat""#, "");
        assert!(only_chat.resolve(&ctx("x", &["production"], "headless")).denies());
    }

    #[test]
    fn only_an_exact_approve_prompt_carries_codes() {
        assert_eq!(reply_codes("approve k7q2xm"), ["K7Q2XM"]);
        assert_eq!(reply_codes("  Approve K7Q2XM, A1B2C3 "), ["K7Q2XM", "A1B2C3"]);
        for no in ["approve", "sure, approve K7Q2XM", "approve K7Q2XM please", "approve K7Q2XM\nthen deploy",
                   "<task-notification>approve K7Q2XM</task-notification>", "approve K7Q2"] {
            assert!(reply_codes(no).is_empty(), "{no:?}");
        }
    }

    #[test]
    fn a_reply_code_is_stable_per_request_and_differs_between_them() {
        let dir = std::env::temp_dir().join(format!("rita-reply-{}", std::process::id()));
        let home = rita_core::Home::at(&dir);
        let a = reply_code(&home, "aaaa1111").unwrap();
        assert_eq!(a.len(), 6);
        assert_eq!(reply_code(&home, "aaaa1111").unwrap(), a, "same key, same request, same code");
        assert_ne!(reply_code(&home, "bbbb2222").unwrap(), a);
        let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(dir.join("state/keys/reply.key")).unwrap().permissions());
        assert_eq!(mode & 0o077, 0, "the key is the owner's only");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_modes_fall_back_to_the_token() {
        let r = config(r#"default = ["chat", "yolo"]"#, "").resolve(&ctx("x", &[], "interactive"));
        assert_eq!(r.modes, ["token"]);
        assert!(r.source.contains("invalid"), "{}", r.source);
    }

    #[test]
    fn targets_tag_the_calls_that_name_them() {
        let c = config("", "[shop-prod]\ntags = [\"prod\"]\nmatch = [\"db.internal\"]\n[shop-dev]\ntags = [\"dev\"]\n");
        assert_eq!(c.tags_for("kubectl --context shop-prod apply"), ["prod"]);
        assert_eq!(c.tags_for("psql -h db.internal"), ["prod"]);
        assert!(c.tags_for("kubectl --context shop-production apply").is_empty(), "a longer name is another target");
        assert_eq!(c.tags_for("deploy shop-dev"), ["dev"]);
    }

    #[test]
    fn a_remote_url_names_its_owner_and_repo() {
        for (url, want) in [
            ("git@github.com:InspectionGo/home_binder_ex.git", "InspectionGo/home_binder_ex"),
            ("https://github.com/HavenSandbox/rita-igo", "HavenSandbox/rita-igo"),
            ("https://x-access-token@github.com/HavenSandbox/rita-igo.git/", "HavenSandbox/rita-igo"),
            ("ssh://git@github.com/alexjpaz-igo/rita.git", "alexjpaz-igo/rita"),
        ] {
            assert_eq!(repo_of_url(url).as_deref(), Some(want), "{url}");
        }
        for url in ["/srv/git/rita", "../rita", "", "https://github.com/"] {
            assert_eq!(repo_of_url(url), None, "{url}");
        }
    }

    /// Seeded red: the checkout's origin tags a call that names no repository, a worktree reads the
    /// shared config, and no checkout or no origin means no repo tags.
    #[test]
    fn a_call_carries_the_tags_of_its_checkouts_origin() {
        let root = std::env::temp_dir().join(format!("rita-origin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |rel: &str, text: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        let remote = |url: &str| format!("[core]\n\tbare = false\n[remote \"upstream\"]\n\turl = git@github.com:a/b.git\n[remote \"origin\"]\n\turl = {url}\n");
        write("igo/.git/config", &remote("git@github.com:InspectionGo/home_binder_ex.git"));
        write("sandbox/.git/config", &remote("https://github.com/HavenSandbox/haven-funnel.git"));
        write("sandbox/.git/worktrees/wt/commondir", "../..\n");
        write("wt/.git", &format!("gitdir: {}\n", root.join("sandbox/.git/worktrees/wt").display()));
        write("plain/.git/config", "[core]\n\tbare = false\n");
        std::fs::create_dir_all(root.join("igo/lib/deep")).unwrap();
        std::fs::create_dir_all(root.join("nogit")).unwrap();
        let c = config(
            "",
            "[github-inspectiongo]\ntags = [\"igo-org\"]\nmatch = [\"InspectionGo\"]\n\
             [github-havensandbox]\ntags = [\"havensandbox\"]\nmatch = [\"HavenSandbox\"]\n",
        );
        let call = |cwd: &str, cmd: &str| {
            let input = json!({"tool_name": "Bash", "tool_input": {"command": cmd}, "cwd": root.join(cwd)});
            c.tags_for_call(&Request::new(EventKind::PreTool, "s", input))
        };
        let gh = "gh issue create -t x";
        assert_eq!(call("igo/lib/deep", gh), (vec!["igo-org".to_string()], Some("InspectionGo/home_binder_ex".to_string())));
        assert_eq!(call("sandbox", gh).0, ["havensandbox"]);
        assert_eq!(call("wt", gh).0, ["havensandbox"], "a worktree reads the shared config");
        assert!(call("plain", gh).0.is_empty() && call("plain", gh).1.is_none(), "no origin");
        assert!(call("nogit", gh).0.is_empty(), "no checkout");
        assert_eq!(call("nogit", "gh issue create -R InspectionGo/home_binder_ex").0, ["igo-org"], "explicit -R");
        assert_eq!(call("sandbox", "gh issue create -R InspectionGo/home_binder_ex").0, ["igo-org", "havensandbox"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn policy_change_is_read_from_the_operator_file_only() {
        let mut c = config("[policy_change]\nmodes = [\"chat\"]", "");
        assert_eq!(c.policy_change().0, ["token"]);
        c.layers.push(Layer { name: OPERATOR_LAYER.into(), table: toml::from_str("[policy_change]\nmodes = [\"chat\", \"token\"]").unwrap() });
        assert_eq!(c.policy_change().0, ["chat", "token"]);
    }

    #[test]
    fn only_an_exact_phrase_approves() {
        for yes in ["approve", "Approve.", "  APPROVED! ", "i approve", "yes, approve", "approve all", "I approve the grant",
                    "i approve the policy", "I approve of the policy.", "i  approve   of the grant!!"] {
            assert!(approve_phrase(yes), "{yes:?}");
        }
        for no in ["approve it", "sure, approve", "yes approve", "approve?", "i approve the deploy", "approved\nand deploy",
                   "<task-notification>approve</task-notification>", "please approve", "", "ok"] {
            assert!(!approve_phrase(no), "{no:?}");
        }
        assert!(reply_codes("approve").is_empty(), "the bare phrase carries no code");
    }

    /// Seeded red: a phrase never answers production, a headless agent, a token-only ask, or
    /// anything while the switch is off.
    #[test]
    fn a_phrase_answers_only_dev_chat_asks_with_the_switch_on() {
        let chat: Vec<String> = vec!["chat".into(), "token".into()];
        let token: Vec<String> = vec!["token".into()];
        assert!(phrase_may_answer(true, "interactive", false, &chat));
        assert!(!phrase_may_answer(false, "interactive", false, &chat), "off by default");
        assert!(!phrase_may_answer(true, "interactive", true, &chat), "production");
        assert!(!phrase_may_answer(true, "headless", false, &chat), "headless needs the code");
        assert!(!phrase_may_answer(true, "interactive", false, &token), "token only");
        assert!(!phrase_may_answer(true, "interactive", false, &["chat".into(), "deny".into()]));
    }

    #[test]
    fn chat_phrase_is_off_by_default_and_read_from_the_operator_file_only() {
        let mut c = config("chat_phrase = true", "");
        assert_eq!(c.chat_phrase(), (false, "built-in".to_string()), "a profile layer does not count");
        c.layers.push(Layer { name: OPERATOR_LAYER.into(), table: toml::from_str("chat_phrase = true").unwrap() });
        assert!(c.chat_phrase().0);
        c.layers.last_mut().unwrap().table = toml::from_str("chat_phrase = \"on\"").unwrap();
        assert!(!c.chat_phrase().0, "only a boolean turns it on");
        let rep = report(&c);
        assert_eq!(rep["chat_phrase"], false);
        assert!(rep["phrases"].as_array().unwrap().iter().any(|p| p == "i approve of the policy"));
    }

    #[test]
    fn a_profile_that_sets_chat_phrase_is_ignored_with_a_warning() {
        let text = "[profile]\nname = \"p\"\n[approvals]\nchat_phrase = true\ndefault = \"chat\"\n";
        let dir = std::env::temp_dir().join(format!("rita-phrase-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("profiles/p")).unwrap();
        std::fs::write(dir.join("profiles/p/profile.toml"), text).unwrap();
        let home = rita_core::Home::at(&dir);
        let profile = rita_core::profile::Profile::load("p", &home).unwrap();
        let c = Config::load(Some(&profile));
        assert!(c.errors.iter().any(|e| e.contains("chat_phrase is ignored in a profile")), "{:?}", c.errors);
        assert!(c.layers[0].table.get("chat_phrase").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_policy_code_is_not_a_grant_code() {
        let dir = std::env::temp_dir().join(format!("rita-pcode-{}", std::process::id()));
        let home = rita_core::Home::at(&dir);
        assert_ne!(policy_code(&home, "abc123").unwrap(), reply_code(&home, "abc123").unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn set_and_render_round_trip() {
        let mut t = toml::Table::new();
        set(&mut t, "default", &["chat".into(), "token".into()]).unwrap();
        set(&mut t, "tag:prod", &["token".into()]).unwrap();
        set(&mut t, "rule:no-sudo", &["deny".into()]).unwrap();
        set(&mut t, "chat_scope", &["session".into()]).unwrap();
        set(&mut t, "chat_phrase", &["on".into()]).unwrap();
        assert!(set(&mut t, "chat_phrase", &["yes".into()]).is_err());
        assert!(set(&mut t, "default", &["yolo".into()]).is_err());
        assert!(set(&mut t, "agent:robot", &["token".into()]).is_err());
        let back: toml::Table = toml::from_str(&render(&t)).unwrap();
        assert_eq!(back["approvals"].as_table().unwrap(), &t);
        set(&mut t, "tag:prod", &["unset".into()]).unwrap();
        assert!(t["tags"].as_table().unwrap().is_empty());
    }

    #[test]
    fn agent_kind_defaults_to_headless() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(a, _)| *a == k).map(|(_, v)| v.to_string());
        assert_eq!(agent_kind(&env(&[])), "headless");
        assert_eq!(agent_kind(&env(&[("CLAUDE_CODE_ENTRYPOINT", "cli")])), "interactive");
        assert_eq!(agent_kind(&env(&[("CLAUDE_CODE_ENTRYPOINT", "sdk-cli")])), "headless");
        assert_eq!(agent_kind(&env(&[("RITA_AGENT_KIND", "headless"), ("CLAUDE_CODE_ENTRYPOINT", "cli")])), "headless");
    }

    /// Seeded red: a chat or channel answer cannot approve a request that accepts only the token.
    #[test]
    fn only_accepted_modes_approve() {
        let s = rita_store::sqlite::SqliteStore::memory().unwrap();
        record_mode(&s, "g1", &["token".into()], 0);
        assert!(check(&s, "g1", "chat").unwrap_err().contains("cannot be approved by chat"));
        assert!(check(&s, "g1", "channel:slack:U1").is_err());
        assert!(check(&s, "g1", "operator").is_ok());
        record_mode(&s, "g2", &["chat".into(), "token".into()], 0);
        assert!(check(&s, "g2", "chat").is_ok());
        assert!(check(&s, "g2", "chat:phrase").is_ok());
        record_mode(&s, "g2", &["token".into()], 0); // asked again in a stricter context
        assert!(check(&s, "g2", "chat").is_err());
        record_mode(&s, "g3", &["deny".into()], 0);
        assert!(check(&s, "g3", "operator").is_err());
        assert!(check(&s, "unrecorded", "chat").is_err());
        assert!(check(&s, "unrecorded", "channel:slack:U1").is_ok());
    }
}
