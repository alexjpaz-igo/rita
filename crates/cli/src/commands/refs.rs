//! `rita refs`: the things a skill plugin's rules, skills and agents name, checked against the
//! sources that own them. Prose stays prose; the names in it are data, and data is checked.
//!
//! What counts as a reference, with nothing to declare:
//! - a tool: every `mcp__…` token in a file, and every entry of a skill's `allowed-tools` or an
//!   agent's `tools` front matter. `mcp__x__<tool>` (a placeholder) is read as `mcp__x__*`;
//! - a link: every relative markdown link outside a code fence, and its `#anchor` when the target
//!   is markdown.
//!
//! Anything else is declared in the file's front matter, by kind:
//!
//! ```yaml
//! requires:
//!   tools: [Bash, "mcp__sentry__*"]
//!   sentry_project: [home_binder_ex]
//! ```
//!
//! A line with `refs: ignore` on it is skipped (for prose that names a retired tool on purpose).
//!
//! Who answers for each kind lives next to the plugin that owns it, in `refs.toml` (read only by
//! this command, so a plugin that ships one still loads on an older rita):
//!
//! ```toml
//! [provides]
//! tools = ["mcp__sentry__*"]                 # tool names this plugin's server or adapter offers
//! [resolve]
//! sentry_project = ["python3", "bin/refs.py"] # reads {"kind","values"}, prints {"ok":[..],"missing":[..]}
//! ```
//!
//! A tool is `ok` when a provider declares it or a session has called it (the audit record is the
//! learned inventory), and `missing` when neither. One the `refs` plugin saw a session look up and
//! not find is `missed` until a later session calls it. `--offline` (CI) skips the audit record,
//! the misses and every resolver.

use crate::app;
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub fn command() -> Command {
    Command::new("refs")
        .about("Check what rules, skills and agents name (tools, links, declared kinds) against their sources")
        .subcommand_required(true)
        .subcommand(
            Command::new("check")
                .about("Resolve every reference; exit 1 when one is missing")
                .arg(Arg::new("plugins").num_args(0..).help("Plugin names or directories (default: the profile's enabled skill plugins)"))
                .arg(Arg::new("offline").long("offline").action(ArgAction::SetTrue)
                    .help("Declared providers and files only: no audit record, no misses, no resolvers (for CI)"))
                .arg(Arg::new("all").long("all").action(ArgAction::SetTrue).help("List every reference, not only the ones that need a look"))
                .arg(Arg::new("json").long("json").action(ArgAction::SetTrue).help("One JSON object per reference")),
        )
        .subcommand(Command::new("index").about("Write the tool index the refs plugin reads in session (sync does this)"))
}

pub fn run(m: &ArgMatches) -> i32 {
    let home = app::home();
    match m.subcommand() {
        Some(("check", sub)) => check_cmd(&home, sub),
        Some(("index", _)) => match super::claude_code::sources(&home).and_then(|(_, src)| write_index(&home, &src)) {
            Ok(path) => {
                println!("wrote {}", path.display());
                0
            }
            Err(e) => app::fail(format!("rita refs index: {e}")),
        },
        _ => unreachable!("clap requires a subcommand"),
    }
}

fn check_cmd(home: &rita_core::util::Home, m: &ArgMatches) -> i32 {
    let named: Vec<String> = m.get_many::<String>("plugins").map(|v| v.cloned().collect()).unwrap_or_default();
    let targets = if named.is_empty() {
        match super::claude_code::sources(home) {
            Ok((_, src)) => src,
            Err(e) => return app::fail(format!("rita refs check: {e}")),
        }
    } else {
        let mut out = Vec::new();
        for arg in &named {
            match find_plugin(home, arg) {
                Some(t) => out.push(t),
                None => return app::fail(format!("no plugin {arg:?} found. Fix: give its directory, or a name on the plugin path.")),
            }
        }
        out
    };
    let offline = m.get_flag("offline");
    let world = World::load(home, &targets, offline);
    let results = check(&targets, &world);
    let bad = results.iter().filter(|r| r.failed()).count();
    let warn = results.iter().filter(|r| r.status == "warn" || (r.status == "unverified" && r.note != "offline")).count();
    if m.get_flag("json") {
        for r in &results {
            println!("{}", r.to_json());
        }
    } else {
        let rows: Vec<Vec<String>> = results
            .iter()
            // Offline, a link that needs the network is expected to be unchecked: not worth a row.
            .filter(|r| m.get_flag("all") || (r.status != "ok" && !(r.status == "unverified" && r.note == "offline")))
            .map(|r| vec![r.status.to_string(), r.kind.clone(), r.value.clone(), format!("{}:{}", r.at, r.line), r.note.clone()])
            .collect();
        if !rows.is_empty() {
            app::table(&["STATUS", "KIND", "VALUE", "WHERE", "NOTE"], &rows);
            println!();
        }
        println!(
            "{} reference(s) in {} plugin(s): {} ok, {bad} broken, {warn} to look at{}",
            results.len(),
            targets.len(),
            results.iter().filter(|r| r.status == "ok").count(),
            if offline { " (offline: no audit record, misses or resolvers)" } else { "" }
        );
    }
    if bad > 0 {
        return app::fail(format!("{bad} broken reference(s). Fix: correct the name or link in the file shown, or declare its provider in that plugin's refs.toml."));
    }
    0
}

fn find_plugin(home: &rita_core::util::Home, arg: &str) -> Option<(String, PathBuf)> {
    let direct = PathBuf::from(arg);
    let dir = if direct.join("plugin.toml").is_file() {
        direct
    } else {
        let mut search = vec![PathBuf::from("plugins")];
        search.extend(home.plugin_dirs());
        search.into_iter().map(|d| d.join(arg)).find(|d| d.join("plugin.toml").is_file())?
    };
    let dir = dir.canonicalize().unwrap_or(dir);
    Some((dir.file_name()?.to_string_lossy().into_owned(), dir))
}

/// One name a file uses, where it is, and (after `check`) what became of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Ref {
    pub kind: String,
    pub value: String,
    /// `<plugin>/<path in the plugin>`.
    pub at: String,
    pub line: usize,
    pub file: PathBuf,
    pub status: &'static str,
    pub note: String,
}

impl Ref {
    fn failed(&self) -> bool {
        matches!(self.status, "missing" | "missed")
    }

    fn to_json(&self) -> Value {
        json!({"kind": self.kind, "value": self.value, "at": self.at, "line": self.line, "status": self.status, "note": self.note})
    }
}

/// The files of a skill plugin that an agent reads.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for sub in ["rules", "skills", "agents"] {
        let mut stack = vec![dir.join(sub)];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "md") {
                    out.push(p);
                }
            }
        }
    }
    out.sort();
    out
}

/// Every reference in one plugin's agent-facing files.
pub fn collect(plugin: &str, dir: &Path) -> Vec<Ref> {
    let mut out = Vec::new();
    for path in files(dir) {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let rel = path.strip_prefix(dir).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        let at = format!("{plugin}/{rel}");
        let mut push = |kind: &str, value: String, line: usize| {
            out.push(Ref { kind: kind.into(), value, at: at.clone(), line, file: path.clone(), status: "", note: String::new() });
        };
        for (kind, value, line) in parse(&text) {
            push(&kind, value, line);
        }
    }
    out
}

/// (kind, value, line) for one file's text.
pub fn parse(text: &str) -> Vec<(String, String, usize)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut body_from = 0;
    if lines.first().is_some_and(|l| l.trim() == "---") {
        if let Some(end) = lines.iter().skip(1).position(|l| l.trim() == "---") {
            body_from = end + 2;
            out.extend(front_matter(&lines[1..=end]));
        }
    }
    let mut fence = false;
    for (i, line) in lines.iter().enumerate().skip(body_from) {
        let n = i + 1;
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            fence = !fence;
            continue;
        }
        if line.contains("refs: ignore") {
            continue;
        }
        for t in mcp_tokens(line) {
            out.push(("tool".into(), t, n));
        }
        if !fence {
            for l in links(line) {
                out.push(("link".into(), l, n));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The front matter keys this command reads: `requires`, `allowed-tools`, `tools`.
fn front_matter(lines: &[&str]) -> Vec<(String, String, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let n = i + 2; // line 1 is the opening `---`
        let top = !line.starts_with(' ') && !line.starts_with('\t');
        if top && (line.starts_with("allowed-tools:") || line.starts_with("tools:")) {
            let rest = line.split_once(':').map(|x| x.1).unwrap_or_default();
            let (vals, used) = values(rest, &lines[i + 1..]);
            for v in vals {
                if let Some(t) = tool_entry(&v) {
                    out.push(("tool".into(), t, n));
                }
            }
            i += 1 + used;
            continue;
        }
        if top && line.trim_end() == "requires:" {
            i += 1;
            while i < lines.len() && (lines[i].starts_with(' ') || lines[i].starts_with('\t') || lines[i].trim().is_empty()) {
                let l = lines[i];
                let n = i + 2;
                if let Some((key, rest)) = l.trim().split_once(':').filter(|_| !l.trim().starts_with('-')) {
                    let kind = match key.trim() {
                        "tools" => "tool",
                        "links" => "link",
                        k => k,
                    }
                    .to_string();
                    let (vals, used) = values(rest, &lines[i + 1..]);
                    for v in vals {
                        let v = if kind == "tool" { tool_entry(&v) } else { Some(v) };
                        if let Some(v) = v {
                            out.push((kind.clone(), v, n));
                        }
                    }
                    i += 1 + used;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        i += 1;
    }
    out
}

/// A YAML-ish value: `[a, "b"]`, `a, b`, `a b` on the key's line, or `- a` items below it.
/// Returns the values and how many following lines were list items.
fn values(rest: &str, after: &[&str]) -> (Vec<String>, usize) {
    let unq = |s: &str| s.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
    let rest = rest.trim();
    if !rest.is_empty() {
        let inner = rest.strip_prefix('[').and_then(|r| r.strip_suffix(']')).unwrap_or(rest);
        let sep = if inner.contains(',') { ',' } else { ' ' };
        return (split_top(inner, sep).iter().map(|s| unq(s)).filter(|s| !s.is_empty()).collect(), 0);
    }
    let mut vals = Vec::new();
    let mut used = 0;
    for l in after {
        match l.trim().strip_prefix("- ") {
            Some(v) if l.starts_with(' ') || l.starts_with('\t') || l.starts_with('-') => {
                vals.push(unq(v));
                used += 1;
            }
            _ => break,
        }
    }
    (vals, used)
}

/// Split on `sep` outside parentheses, so `Bash(git log:*), Read` is two entries.
fn split_top(s: &str, sep: char) -> Vec<String> {
    let (mut out, mut cur, mut depth) = (Vec::new(), String::new(), 0i32);
    for c in s.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if c == sep && depth == 0 {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

/// `Bash(git:*)` is the tool `Bash`.
fn tool_entry(v: &str) -> Option<String> {
    let name = v.split('(').next().unwrap_or(v).trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// `mcp__…` tokens in a line. A token cut short by a `<placeholder>` becomes a `*` pattern.
fn mcp_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(i) = rest.find("mcp__") {
        let before_ok = i == 0 || !rest[..i].chars().last().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let tail = &rest[i..];
        let len = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '*')).unwrap_or(tail.len());
        let mut tok = tail[..len].to_string();
        let next = tail[len..].chars().next();
        rest = &tail[len.max(5)..];
        if !before_ok {
            continue;
        }
        if next == Some('<') || next == Some('{') {
            tok.push('*');
        }
        let tok = tok.trim_end_matches(['-']).to_string();
        // `mcp__` alone, or a prefix that ends mid-name with nothing after it, is prose about the scheme.
        if tok.len() <= 5 || (tok.ends_with('_') && !tok.ends_with('*')) {
            continue;
        }
        out.push(tok);
    }
    out
}

/// Relative markdown link targets in a line: `[text](target)`, never a URL or a bare `#anchor`.
fn links(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(i) = rest.find("](") {
        let tail = &rest[i + 2..];
        let Some(end) = tail.find(')') else { break };
        let target = tail[..end].split_whitespace().next().unwrap_or_default().trim_matches(|c| c == '<' || c == '>');
        rest = &tail[end..];
        let github = target.starts_with("https://github.com/") && target.contains("/blob/");
        if target.is_empty() || target.starts_with('#') || target.starts_with('/') || (target.contains("://") && !github) || target.starts_with("mailto:") {
            continue;
        }
        // Inline code that happens to contain `](` is not a link.
        if line[..line.len() - rest.len()].matches('`').count() % 2 == 1 {
            continue;
        }
        out.push(target.to_string());
    }
    out
}

/// What the references are checked against.
pub struct World {
    /// (pattern, plugin) from every `refs.toml` on the plugin path and in the targets.
    pub provides: Vec<(String, String)>,
    /// kind -> (plugin directory, argv).
    pub resolvers: BTreeMap<String, (PathBuf, Vec<String>)>,
    /// Tool name -> the last time a session called it (ms). Empty offline.
    pub seen: BTreeMap<String, i64>,
    /// Tool name -> the last time a session looked it up and did not find it (ms). Empty offline.
    pub missed: BTreeMap<String, i64>,
    /// MCP servers Claude Code is configured with: (tool prefix `mcp__<server>__*`, where). Empty offline.
    pub servers: Vec<(String, Server)>,
    /// (name or `prefix*`, what replaced it, plugin) from `[retired]`: names of tools that are gone.
    pub retired: Vec<(String, String, String)>,
    /// plugin -> how to set up what its refs.toml declares (`[provides] setup`).
    pub setup: BTreeMap<String, String>,
    /// `owner/repo@ref` -> the paths in that tree, or why it could not be listed.
    pub github: std::cell::RefCell<BTreeMap<String, Result<BTreeSet<String>, String>>>,
    pub offline: bool,
}

/// Where a configured MCP server comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum Server {
    /// User scope, or a plugin Claude Code loads: every session has it.
    Everywhere(String),
    /// Project scope: only sessions started in this directory have it.
    Project(String),
}

impl World {
    pub fn load(home: &rita_core::util::Home, targets: &[(String, PathBuf)], offline: bool) -> World {
        let mut dirs: Vec<(String, PathBuf)> = targets.to_vec();
        for (dir, manifest) in super::plugin::discover() {
            if let (Some(dir), Ok(m)) = (dir, manifest) {
                dirs.push((m.name, dir));
            }
        }
        if let Some(root) = &home.root {
            for e in std::fs::read_dir(root.join("plugins")).into_iter().flatten().flatten() {
                dirs.push((e.file_name().to_string_lossy().into_owned(), e.path()));
            }
        }
        let mut w = World {
            provides: Vec::new(),
            resolvers: BTreeMap::new(),
            seen: BTreeMap::new(),
            missed: BTreeMap::new(),
            servers: Vec::new(),
            retired: Vec::new(),
            setup: BTreeMap::new(),
            github: Default::default(),
            offline,
        };
        let mut done = BTreeSet::new();
        for (name, dir) in dirs {
            let key = dir.canonicalize().unwrap_or(dir.clone());
            if !done.insert(key) {
                continue;
            }
            w.add_provider(&name, &dir);
        }
        if !offline {
            w.seen = seen_tools(home);
            w.missed = missed_tools(home);
            w.servers = claude_code_servers();
        }
        w
    }

    fn add_provider(&mut self, name: &str, dir: &Path) {
        let Ok(text) = std::fs::read_to_string(dir.join("refs.toml")) else { return };
        let Ok(doc) = text.parse::<toml::Table>() else {
            eprintln!("rita refs: {}/refs.toml does not parse; ignored", dir.display());
            return;
        };
        if let Some(tools) = doc.get("provides").and_then(|p| p.get("tools")).and_then(|t| t.as_array()) {
            for t in tools.iter().filter_map(|t| t.as_str()) {
                self.provides.push((t.to_string(), name.to_string()));
            }
        }
        if let Some(how) = doc.get("provides").and_then(|p| p.get("setup")).and_then(|t| t.as_str()) {
            self.setup.insert(name.to_string(), how.to_string());
        }
        if let Some(r) = doc.get("retired").and_then(|r| r.as_table()) {
            for (pattern, instead) in r {
                self.retired.push((pattern.clone(), instead.as_str().unwrap_or_default().to_string(), name.to_string()));
            }
        }
        if let Some(r) = doc.get("resolve").and_then(|r| r.as_table()) {
            for (kind, argv) in r {
                let argv: Vec<String> = argv.as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_string)).collect();
                if !argv.is_empty() {
                    self.resolvers.insert(kind.clone(), (dir.to_path_buf(), argv));
                }
            }
        }
    }

    fn provider_of(&self, tool: &str) -> Option<&str> {
        self.provides.iter().find(|(p, _)| overlaps(p, tool)).map(|(_, n)| n.as_str())
    }
}

/// Whether two names, either of which may end in `*`, can name the same tool.
pub fn overlaps(a: &str, b: &str) -> bool {
    match (a.strip_suffix('*'), b.strip_suffix('*')) {
        (Some(pa), Some(pb)) => pa.starts_with(pb) || pb.starts_with(pa),
        (Some(pa), None) => b.starts_with(pa),
        (None, Some(pb)) => a.starts_with(pb),
        (None, None) => a == b,
    }
}

/// The MCP servers Claude Code would start, read from its own config: user and project scope in
/// `~/.claude.json`, the working directory's `.mcp.json`, and the `.mcp.json` of every plugin it
/// loads (`CLAUDE_CODE_PLUGIN_DIRS` and the enabled marketplace plugins). A plugin's server `s`
/// has tools named `mcp__plugin_<plugin>_<s>__*`. claude.ai connectors are not in any file.
pub fn claude_code_servers() -> Vec<(String, Server)> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = env("HOME").unwrap_or_default();
    let config_dir = env("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude"));
    let read = |p: &Path| std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let names = |v: &Value| v.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap_or_default();
    let mut out = Vec::new();
    let global = env("CLAUDE_CONFIG_DIR").map(|d| d.join(".claude.json")).unwrap_or_else(|| home.join(".claude.json"));
    if let Some(doc) = read(&global) {
        for s in names(&doc["mcpServers"]) {
            out.push((format!("mcp__{s}__*"), Server::Everywhere("user scope".into())));
        }
        for (dir, p) in doc["projects"].as_object().into_iter().flatten() {
            for s in names(&p["mcpServers"]) {
                out.push((format!("mcp__{s}__*"), Server::Project(dir.clone())));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        for s in read(&cwd.join(".mcp.json")).map(|d| names(&d["mcpServers"])).unwrap_or_default() {
            out.push((format!("mcp__{s}__*"), Server::Project(cwd.display().to_string())));
        }
    }
    let mut plugin_dirs: Vec<PathBuf> =
        std::env::var("CLAUDE_CODE_PLUGIN_DIRS").unwrap_or_default().split(':').filter(|s| !s.is_empty()).map(PathBuf::from).collect();
    let enabled = read(&config_dir.join("settings.json")).map(|s| s["enabledPlugins"].clone()).unwrap_or(Value::Null);
    let installed = read(&config_dir.join("plugins/installed_plugins.json")).unwrap_or(Value::Null);
    for (id, on) in enabled.as_object().into_iter().flatten() {
        if on != true {
            continue;
        }
        let entry = &installed["plugins"][id];
        let entry = if entry.is_array() { &entry[0] } else { entry };
        if let Some(p) = entry["installPath"].as_str() {
            plugin_dirs.push(PathBuf::from(p));
        }
    }
    for dir in plugin_dirs {
        let Some(mcp) = read(&dir.join(".mcp.json")) else { continue };
        let plugin = read(&dir.join(".claude-plugin/plugin.json"))
            .and_then(|p| p["name"].as_str().map(str::to_string))
            .unwrap_or_else(|| dir.file_name().unwrap_or_default().to_string_lossy().into_owned());
        let servers = if mcp["mcpServers"].is_object() { names(&mcp["mcpServers"]) } else { names(&mcp) };
        for s in servers {
            out.push((format!("mcp__plugin_{plugin}_{s}__*"), Server::Everywhere(format!("plugin {plugin}"))));
        }
    }
    out
}

fn seen_tools(home: &rita_core::util::Home) -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    let Ok(store) = app::open_store(home) else { return out };
    let Ok(rows) = store.audit_query(&rita_store::AuditQuery::default()) else { return out };
    for r in rows {
        if r.body.event == "post_tool" && !r.body.tool.is_empty() {
            let t = out.entry(r.body.tool.clone()).or_insert(0);
            *t = (*t).max(r.body.ts_ms);
        }
    }
    out
}

/// `<state>/plugins/refs/misses.jsonl`, written by the refs plugin: `{"tool", "ts_ms"}` per line.
pub fn misses_path(home: &rita_core::util::Home) -> PathBuf {
    home.state.join("plugins/refs/misses.jsonl")
}

fn missed_tools(home: &rita_core::util::Home) -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    for line in std::fs::read_to_string(misses_path(home)).unwrap_or_default().lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if let (Some(t), Some(ts)) = (v["tool"].as_str(), v["ts_ms"].as_i64()) {
            let e = out.entry(t.to_string()).or_insert(0);
            *e = (*e).max(ts);
        }
    }
    out
}

/// Resolve every reference of every target.
pub fn check(targets: &[(String, PathBuf)], world: &World) -> Vec<Ref> {
    let mut refs: Vec<Ref> = targets.iter().flat_map(|(n, d)| collect(n, d)).collect();
    if !world.retired.is_empty() {
        refs.extend(retired_uses(targets, world));
    }
    let mut by_kind: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for r in refs.iter_mut() {
        match r.kind.as_str() {
            "tool" if !r.status.is_empty() => {}
            "tool" => tool_status(r, world),
            "link" => link_status(r, world),
            k => {
                by_kind.entry(k.to_string()).or_default().insert(r.value.clone());
            }
        }
    }
    let mut answers: BTreeMap<(String, String), (&'static str, String)> = BTreeMap::new();
    for (kind, values) in &by_kind {
        let values: Vec<String> = values.iter().cloned().collect();
        let got = match world.resolvers.get(kind) {
            None => Err(format!("no plugin's refs.toml resolves kind {kind:?}")),
            Some(_) if world.offline => Err("offline".into()),
            Some((dir, argv)) => resolve(dir, argv, kind, &values),
        };
        for v in &values {
            let a = match &got {
                Ok((ok, _)) if ok.contains(v) => ("ok", String::new()),
                Ok((_, missing)) if missing.contains(v) => ("missing", format!("the {kind} resolver does not know it")),
                Ok(_) => ("unverified", format!("the {kind} resolver did not answer for it")),
                Err(e) if e == "offline" => ("unverified", "offline".into()),
                Err(e) => ("warn", e.clone()),
            };
            answers.insert((kind.clone(), v.clone()), a);
        }
    }
    for r in refs.iter_mut().filter(|r| r.status.is_empty()) {
        if let Some((s, note)) = answers.get(&(r.kind.clone(), r.value.clone())) {
            r.status = s;
            r.note = note.clone();
        }
    }
    refs
}

/// Code spans that start with a retired tool name (`aws_search_logs(...)`): the names of a server
/// that is gone, which carry no `mcp__` prefix to find them by.
fn retired_uses(targets: &[(String, PathBuf)], w: &World) -> Vec<Ref> {
    let mut out = Vec::new();
    for (plugin, dir) in targets {
        for path in files(dir) {
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let rel = path.strip_prefix(dir).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            for (i, line) in text.lines().enumerate() {
                if line.contains("refs: ignore") {
                    continue;
                }
                for span in line.split('`').skip(1).step_by(2) {
                    let name: String = span.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                    if let Some((_, instead, by)) = w.retired.iter().find(|(p, _, _)| !name.is_empty() && overlaps(p, &name)) {
                        out.push(Ref {
                            kind: "tool".into(),
                            value: name,
                            at: format!("{plugin}/{rel}"),
                            line: i + 1,
                            file: path.clone(),
                            status: "missing",
                            note: format!("retired (per {by}): {instead}"),
                        });
                    }
                }
            }
        }
    }
    out
}

fn tool_status(r: &mut Ref, w: &World) {
    let last_seen = w.seen.iter().filter(|(t, _)| overlaps(&r.value, t)).map(|(_, ts)| *ts).max();
    // A miss is one tool name; it fails a reference to that name, not a server pattern that covers it.
    let last_missed = w.missed.iter().filter(|(t, _)| !r.value.ends_with('*') && *t == &r.value).map(|(_, ts)| *ts).max();
    let provider = w.provider_of(&r.value);
    let (status, note): (&'static str, String) = if let Some(miss) = last_missed.filter(|m| last_seen.is_none_or(|s| s < *m)) {
        ("missed", format!("a session looked it up and it did not exist ({}); none has called it since", iso_day(miss)))
    } else if w.offline {
        match provider {
            Some(p) => ("ok", format!("declared by {p}")),
            None => ("missing", "no refs.toml provides it (offline: config and audit record not read)".into()),
        }
    } else if last_seen.is_some() {
        ("ok", "seen in use".into())
    } else if !r.value.starts_with("mcp__") {
        match provider {
            Some(p) => ("ok", format!("declared by {p}")),
            None => ("missing", "no refs.toml provides it and no session has called it".into()),
        }
    } else {
        let servers: Vec<&Server> = w.servers.iter().filter(|(p, _)| overlaps(p, &r.value)).map(|(_, s)| s).collect();
        let here = std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default();
        if let Some(Server::Everywhere(how)) = servers.iter().find(|s| matches!(s, Server::Everywhere(_))) {
            ("ok", format!("server configured ({how})"))
        } else if let Some(Server::Project(dir)) = servers.iter().find(|s| matches!(s, Server::Project(d) if *d == here)) {
            ("warn", format!("server configured only for this project ({dir}); sessions elsewhere do not have it"))
        } else if let Some(Server::Project(dir)) = servers.first() {
            ("warn", format!("server configured only for project {dir}"))
        } else if r.value.starts_with("mcp__claude_ai_") {
            ("unverified", "a claude.ai connector: not in any config file, and no session has called it yet".into())
        } else {
            let fix = provider.and_then(|p| w.setup.get(p)).map(|h| format!(". Fix: {h}")).unwrap_or_default();
            match provider {
                Some(p) => ("missing", format!("declared by {p}, but Claude Code has no such MCP server configured{fix}")),
                None => ("missing", "no MCP server for it is configured, no refs.toml provides it, and no session has called it".into()),
            }
        }
    };
    r.status = status;
    r.note = note;
}

fn link_status(r: &mut Ref, w: &World) {
    if r.value.starts_with("https://") {
        return github_status(r, w);
    }
    let (path, anchor) = match r.value.split_once('#') {
        Some((p, a)) => (p, Some(a)),
        None => (r.value.as_str(), None),
    };
    let base = r.file.parent().unwrap_or(Path::new("."));
    let target = if path.is_empty() { r.file.clone() } else { base.join(path) };
    if !target.exists() {
        r.status = "missing";
        r.note = "no such file".into();
        return;
    }
    r.status = "ok";
    if let Some(a) = anchor.filter(|_| target.extension().is_some_and(|x| x == "md")) {
        let text = std::fs::read_to_string(&target).unwrap_or_default();
        if !text.lines().filter(|l| l.starts_with('#')).any(|h| slug(h.trim_start_matches('#')) == a.to_lowercase()) {
            r.status = "warn";
            r.note = format!("no heading for #{a}");
        }
    }
}

/// `https://github.com/<owner>/<repo>/blob/<ref>/<path>`: the path must be in that tree. One
/// `gh api` call per repo and ref; offline, or without `gh`, the link is unverified.
fn github_status(r: &mut Ref, w: &World) {
    let rest = r.value.trim_start_matches("https://github.com/");
    let rest = rest.split('#').next().unwrap_or(rest).split('?').next().unwrap_or(rest);
    let parts: Vec<&str> = rest.splitn(5, '/').collect();
    let [owner, repo, "blob", git_ref, path] = parts[..] else {
        r.status = "warn";
        r.note = "not a github.com/<owner>/<repo>/blob/<ref>/<path> link".into();
        return;
    };
    if w.offline {
        r.status = "unverified";
        r.note = "offline".into();
        return;
    }
    let key = format!("{owner}/{repo}@{git_ref}");
    let mut cache = w.github.borrow_mut();
    let tree = cache.entry(key.clone()).or_insert_with(|| {
        let out = std::process::Command::new("gh")
            .args(["api", &format!("repos/{owner}/{repo}/git/trees/{git_ref}?recursive=1"), "--jq", ".tree[].path"])
            .output()
            .map_err(|e| format!("cannot run gh: {e}"))?;
        if !out.status.success() {
            return Err(format!("gh could not list {key}: {}", String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("")));
        }
        Ok(String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect())
    });
    let path = path.trim_end_matches('/');
    match tree {
        Ok(paths) if paths.contains(path) => r.status = "ok",
        Ok(_) => {
            r.status = "missing";
            r.note = format!("not in {key}");
        }
        Err(e) => {
            r.status = "unverified";
            r.note = e.clone();
        }
    }
}

/// GitHub's heading anchor: lowercase, spaces to dashes, punctuation dropped.
pub fn slug(heading: &str) -> String {
    heading
        .trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

type Resolved = (BTreeSet<String>, BTreeSet<String>);

fn resolve(dir: &Path, argv: &[String], kind: &str, values: &[String]) -> Result<Resolved, String> {
    use std::io::Write;
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run the {kind} resolver {:?}: {e}", argv[0]))?;
    let input = json!({"kind": kind, "values": values}).to_string();
    child.stdin.take().map(|mut s| s.write_all(input.as_bytes()));
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(format!("the {kind} resolver failed: {}", why.lines().next().unwrap_or("no message")));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("the {kind} resolver printed no JSON: {e}"))?;
    let set = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect::<BTreeSet<_>>();
    Ok((set("ok"), set("missing")))
}

/// `<state>/plugins/refs/index.json`: tool name or pattern -> the files that cite it, for the
/// `refs` plugin to name the stale rule when a session misses a tool.
pub fn write_index(home: &rita_core::util::Home, sources: &[(String, PathBuf)]) -> Result<PathBuf, String> {
    let mut tools: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut repos: BTreeMap<String, String> = BTreeMap::new();
    for (name, dir) in sources {
        for r in collect(name, dir).into_iter().filter(|r| r.kind == "tool") {
            tools.entry(r.value).or_default().insert(format!("{}:{}", r.at, r.line));
        }
        repos.insert(name.clone(), dir.display().to_string());
    }
    let path = home.state.join("plugins/refs/index.json");
    std::fs::create_dir_all(path.parent().expect("a parent")).map_err(|e| e.to_string())?;
    let doc = json!({"v": 1, "tools": tools, "plugins": repos});
    std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap_or_default()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// For `rita test`: a skill plugin's references, offline. Err lists the broken ones.
pub fn test_plugin(home: &rita_core::util::Home, name: &str, dir: &Path) -> Result<usize, String> {
    let targets = vec![(name.to_string(), dir.to_path_buf())];
    let world = World::load(home, &targets, true);
    let results = check(&targets, &world);
    let bad: Vec<String> =
        results.iter().filter(|r| r.failed()).map(|r| format!("{}:{} {} {:?}: {}", r.at, r.line, r.kind, r.value, r.note)).collect();
    if bad.is_empty() {
        Ok(results.len())
    } else {
        Err(format!("{} broken reference(s):\n{}", bad.len(), bad.join("\n")))
    }
}

fn iso_day(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct T(PathBuf);
    impl Drop for T {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn tmp(tag: &str) -> T {
        let d = std::env::temp_dir().join(format!("rita-refs-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        T(d)
    }
    fn world(provides: &[&str]) -> World {
        World {
            provides: provides.iter().map(|p| (p.to_string(), "p".to_string())).collect(),
            resolvers: BTreeMap::new(),
            seen: BTreeMap::new(),
            missed: BTreeMap::new(),
            servers: Vec::new(),
            retired: Vec::new(),
            setup: BTreeMap::new(),
            github: Default::default(),
            offline: true,
        }
    }

    #[test]
    fn finds_tools_links_and_declared_kinds() {
        let text = "---\npaths:\n  - \"x/**\"\nallowed-tools: Read, Bash(git log:*), mcp__sentry__*\nrequires:\n  sentry_project: [home_binder_ex]\n  tools:\n    - Grep\n---\n\
                    Call `mcp__sentry__search_issues` then [the hub](../docs/hub.md#sentry).\n\
                    Template: `mcp__plugin_igo_<name>__<tool>`; prose about `mcp__` names.\n\
                    ```\n[not a link](nope.md) mcp__in_fence__tool\n```\n\
                    Old name `mcp__gone__x` refs: ignore\nSee [web](https://x.y/z) and [here](#local).\n";
        let got = parse(text);
        let has = |k: &str, v: &str| got.iter().any(|(gk, gv, _)| gk == k && gv == v);
        assert!(has("tool", "Read") && has("tool", "Bash") && has("tool", "mcp__sentry__*") && has("tool", "Grep"));
        assert!(has("sentry_project", "home_binder_ex"));
        assert!(has("tool", "mcp__sentry__search_issues"));
        assert!(has("tool", "mcp__plugin_igo_*"), "a placeholder becomes a pattern: {got:?}");
        assert!(has("tool", "mcp__in_fence__tool"), "tool names in code are still names");
        assert!(has("link", "../docs/hub.md#sentry"));
        assert!(!has("link", "nope.md"), "links in a fence are code");
        assert!(!got.iter().any(|(_, v, _)| v.contains("gone")), "refs: ignore skips the line");
        assert!(!got.iter().any(|(k, v, _)| k == "link" && (v.contains("://") || v.starts_with('#'))));
        assert!(!has("tool", "mcp__"));
    }

    #[test]
    fn patterns_overlap_both_ways() {
        assert!(overlaps("mcp__sentry__*", "mcp__sentry__search_issues"));
        assert!(overlaps("mcp__sentry__search_issues", "mcp__sentry__*"));
        assert!(overlaps("mcp__plugin_igo_*", "mcp__plugin_igo_airtable__*"));
        assert!(!overlaps("mcp__plugin_igo_igo-sentry__*", "mcp__sentry__*"));
        assert!(!overlaps("Read", "ReadMcp"));
    }

    // Seeded red: the case that started this, the old local Sentry server's prefix and a dead hub link.
    #[test]
    fn seeded_red_a_retired_tool_prefix_and_a_dead_link_fail() {
        let t = tmp("red");
        let p = t.0.join("obs");
        fs::create_dir_all(p.join("rules")).unwrap();
        fs::create_dir_all(p.join("docs")).unwrap();
        fs::write(p.join("docs/real.md"), "# Real\n## Sentry\n").unwrap();
        fs::write(
            p.join("rules/obs.md"),
            "Read [the hub](../docs/gone.md), [real](../docs/real.md#sentry), [anchor](../docs/real.md#nope).\n\
             Triage with `mcp__plugin_igo_igo-sentry__sentry_list_issues`, or `mcp__sentry__search_issues`.\n",
        )
        .unwrap();
        let results = check(&[("obs".into(), p.clone())], &world(&["mcp__sentry__*"]));
        let st = |v: &str| results.iter().find(|r| r.value == v).map(|r| r.status).unwrap_or("absent");
        assert_eq!(st("../docs/gone.md"), "missing");
        assert_eq!(st("../docs/real.md#sentry"), "ok");
        assert_eq!(st("../docs/real.md#nope"), "warn");
        assert_eq!(st("mcp__plugin_igo_igo-sentry__sentry_list_issues"), "missing");
        assert_eq!(st("mcp__sentry__search_issues"), "ok");
    }

    #[test]
    fn a_miss_fails_until_a_later_session_calls_the_tool() {
        let t = tmp("miss");
        let p = t.0.join("obs");
        fs::create_dir_all(p.join("rules")).unwrap();
        fs::write(p.join("rules/obs.md"), "Use `mcp__sentry__sentry_list_issues`.\n").unwrap();
        let targets = [("obs".to_string(), p.clone())];
        let mut w = world(&["mcp__sentry__*"]);
        w.offline = false;
        w.missed.insert("mcp__sentry__sentry_list_issues".into(), 2_000);
        assert_eq!(check(&targets, &w)[0].status, "missed", "declared by a pattern, but a session found it absent");
        w.seen.insert("mcp__sentry__sentry_list_issues".into(), 3_000);
        assert_eq!(check(&targets, &w)[0].status, "ok", "called after the miss: the miss was transient");
        fs::write(p.join("rules/obs.md"), "Use the `mcp__sentry__*` server.\n").unwrap();
        w.seen.clear();
        w.servers.push(("mcp__sentry__*".into(), Server::Everywhere("user scope".into())));
        assert_eq!(check(&targets, &w)[0].status, "ok", "one missed tool does not fail the server pattern");
    }

    #[test]
    fn seen_in_use_counts_when_no_provider_declares_it() {
        let t = tmp("seen");
        let p = t.0.join("obs");
        fs::create_dir_all(p.join("rules")).unwrap();
        fs::write(p.join("rules/obs.md"), "Use `mcp__honeycomb__run_query`.\n").unwrap();
        let mut w = world(&[]);
        w.offline = false;
        let targets = [("obs".to_string(), p)];
        assert_eq!(check(&targets, &w)[0].status, "missing");
        w.seen.insert("mcp__honeycomb__run_query".into(), 1);
        assert_eq!(check(&targets, &w)[0].status, "ok");
    }

    #[test]
    fn online_a_declared_server_must_be_configured() {
        let t = tmp("srv");
        let p = t.0.join("obs");
        fs::create_dir_all(p.join("rules")).unwrap();
        fs::write(p.join("rules/obs.md"), "Use `mcp__airtable__list_records` and `mcp__honeycomb__run_query`; `mcp__claude_ai_Slack__send`.\n").unwrap();
        let mut w = world(&["mcp__airtable__*", "mcp__honeycomb__*"]);
        w.setup.insert("p".into(), "claude mcp add airtable ...".into());
        let targets = [("obs".to_string(), p)];
        let st = |w: &World, v: &str| {
            let r = check(&targets, w).into_iter().find(|r| r.value == v).unwrap();
            (r.status, r.note)
        };
        assert_eq!(st(&w, "mcp__airtable__list_records").0, "ok", "offline, the declaration is the contract");
        w.offline = false;
        w.servers.push(("mcp__honeycomb__*".into(), Server::Everywhere("user scope".into())));
        let (s, note) = st(&w, "mcp__airtable__list_records");
        assert_eq!(s, "missing", "online, declared but not configured is broken here");
        assert!(note.contains("claude mcp add airtable"), "the plugin's setup line is the fix: {note}");
        assert_eq!(st(&w, "mcp__honeycomb__run_query").0, "ok");
        assert_eq!(st(&w, "mcp__claude_ai_Slack__send").0, "unverified");
        w.servers.push(("mcp__airtable__*".into(), Server::Project("/somewhere/else".into())));
        assert_eq!(st(&w, "mcp__airtable__list_records").0, "warn", "project scope only");
    }

    #[test]
    fn github_links_are_collected_and_unverified_offline() {
        let got = parse("See [doc](https://github.com/o/r/blob/main/docs/a.md#x) and [site](https://example.com/a).\n");
        assert!(got.iter().any(|(k, v, _)| k == "link" && v.starts_with("https://github.com/o/r/blob/")));
        assert!(!got.iter().any(|(_, v, _)| v.contains("example.com")));
        let t = tmp("gh");
        let p = t.0.join("obs");
        fs::create_dir_all(p.join("rules")).unwrap();
        fs::write(p.join("rules/obs.md"), "[doc](https://github.com/o/r/blob/main/docs/a.md)\n").unwrap();
        let mut w = world(&[]);
        let targets = [("obs".to_string(), p)];
        assert_eq!(check(&targets, &w)[0].status, "unverified");
        w.offline = false;
        w.github.borrow_mut().insert("o/r@main".into(), Ok(["docs/b.md".to_string()].into_iter().collect()));
        assert_eq!(check(&targets, &w)[0].status, "missing");
        w.github.borrow_mut().insert("o/r@main".into(), Ok(["docs/a.md".to_string()].into_iter().collect()));
        assert_eq!(check(&targets, &w)[0].status, "ok");
    }

    #[test]
    fn a_resolver_answers_for_its_kind() {
        let t = tmp("res");
        let p = t.0.join("obs");
        fs::create_dir_all(p.join("rules")).unwrap();
        fs::write(p.join("rules/obs.md"), "---\nrequires:\n  sentry_project: [home_binder_ex, gone_project]\n---\nbody\n").unwrap();
        fs::write(p.join("resolve.sh"), "cat >/dev/null; echo '{\"ok\":[\"home_binder_ex\"],\"missing\":[\"gone_project\"]}'\n").unwrap();
        let mut w = world(&[]);
        w.resolvers.insert("sentry_project".into(), (p.clone(), vec!["sh".into(), "resolve.sh".into()]));
        let targets = [("obs".to_string(), p.clone())];
        let st = |w: &World, v: &str| check(&targets, w).into_iter().find(|r| r.value == v).map(|r| r.status).unwrap();
        assert_eq!(st(&w, "home_binder_ex"), "unverified", "offline never runs a resolver");
        w.offline = false;
        assert_eq!(st(&w, "home_binder_ex"), "ok");
        assert_eq!(st(&w, "gone_project"), "missing");
        w.resolvers.clear();
        assert_eq!(st(&w, "home_binder_ex"), "warn", "a kind nobody resolves is worth a look, not a failure");
    }

    #[test]
    fn refs_toml_is_read_for_providers_and_resolvers() {
        let t = tmp("toml");
        fs::write(t.0.join("refs.toml"), "[provides]\ntools = [\"mcp__sentry__*\"]\n[resolve]\nsentry_project = [\"python3\", \"bin/refs.py\"]\n").unwrap();
        let mut w = world(&[]);
        w.add_provider("igo-mcp-sentry", &t.0);
        assert_eq!(w.provider_of("mcp__sentry__find_alert_rules"), Some("igo-mcp-sentry"));
        assert_eq!(w.resolvers["sentry_project"].1, vec!["python3", "bin/refs.py"]);
    }

    #[test]
    fn retired_names_in_code_spans_fail_with_their_replacement() {
        let t = tmp("retired");
        let p = t.0.join("obs");
        fs::create_dir_all(p.join("skills/x")).unwrap();
        fs::write(
            p.join("skills/x/SKILL.md"),
            "Call `aws_search_logs(log_group=...)` then `sentry_list_issues`.\nTerraform `aws_db_instance` is fine. `aws_search_logs` refs: ignore\n",
        )
        .unwrap();
        let mut w = world(&[]);
        w.retired.push(("aws_search_logs".into(), "bin/aws-shell.sh -- aws logs filter-log-events".into(), "igo-obs".into()));
        w.retired.push(("sentry_*".into(), "mcp__sentry__*".into(), "igo-obs".into()));
        let got = check(&[("obs".into(), p)], &w);
        let names: Vec<(&str, &str, usize)> = got.iter().map(|r| (r.value.as_str(), r.status, r.line)).collect();
        assert_eq!(names, vec![("aws_search_logs", "missing", 1), ("sentry_list_issues", "missing", 1)], "{got:?}");
        assert!(got[0].note.contains("filter-log-events"));
    }

    #[test]
    fn iso_day_is_a_civil_date() {
        assert_eq!(iso_day(0), "1970-01-01");
        assert_eq!(iso_day(1_765_756_800_000), "2025-12-15");
    }
}
