//! The event loop: one event in, one [`Outcome`] out.
//!
//! For each event the engine runs preflight state, the budget, every policy layer and every
//! subscribed plugin, combines the answers (the strictest wins; a rule that names a grant asks),
//! writes the audit record, and only then returns. Hints fail open; policy, grants and audit fail
//! closed.

use crate::grants;
use crate::host::{self, Builtin, Called, Ctx, Entry};
use crate::manifest::Manifest;
use crate::meter::{self, Prices};
use crate::policy::{self, Layer, Policy};
use crate::profile::{Profile, Switch};
use crate::receipts::Signer;
use crate::secrets::Secrets;
use crate::util::{now_ms, sha256_hex, Home};
use rita_sdk::{EventKind, Outcome, Request};
use rita_store::{AuditQuery, NewAudit, Store};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

pub struct Options {
    /// Use this profile instead of the configured one. `Some("none")` forces core only.
    pub profile: Option<String>,
    /// Run warm and on-demand plugins. False in the client's fallback path: without the daemon
    /// only the core, the profile's policy and the built-in plugins are evaluated.
    pub external: bool,
    /// `daemon` or `fallback`, recorded on every outcome.
    pub via: &'static str,
    /// Nothing blocks: every deny and ask is recorded as `shadow_deny` and shown as a warning, even when
    /// the profile does not load or preflight failed. The binary sets it before 1.0.0
    /// ([`crate::never_blocks`]); tests of enforcement leave it off.
    pub never_block: bool,
}

/// How the binary answers an ask: which approval modes may lift a rule that names a grant.
/// It chooses how an ask is answered, never whether a rule applies.
pub trait Asker: Send + Sync {
    /// The answer for `rule` (which names `grant`, for `reason`) when no grant is active.
    fn ask(&self, engine: &Engine, req: &Request, rule: &str, grant: &str, reason: &str, dry: bool) -> Answer;
    /// The tags of the targets `req` acts on, for rules scoped with `tags`. None known: such rules do not apply.
    fn tags(&self, _engine: &Engine, _req: &Request) -> Vec<String> {
        Vec::new()
    }
}

pub enum Answer {
    /// Wait for an approval. `how` replaces the default instruction (`{id}` is the request id);
    /// `approval` is put on the outcome and the audit detail.
    Ask { how: Option<String>, approval: Value },
    /// Let the call through and record it as granted (the `auto` mode).
    Allow(Value),
    /// No approval is possible here: deny with this sentence.
    Deny(String, Value),
}

/// Everything read from disk for the active profile. Swapped as a whole on reload.
pub struct Loaded {
    pub profile: Option<Profile>,
    pub policy: Policy,
    /// Core rules whose switch is `shadow`: evaluated and recorded, never applied.
    pub core_shadow: Policy,
    pub plugins: Vec<Entry>,
    /// Enabled plugins whose switch is off: no process, no manifest read.
    pub off: Vec<String>,
    pub alerts: Vec<String>,
    /// Set when the profile or its policy is invalid. Tool calls are denied until it is fixed.
    pub error: Option<String>,
    /// True when the files on disk were not applied and the approved policy, read from the store,
    /// was put back over them (a process that starts while a change waits; see [`Engine::apply`]).
    pub kept: bool,
    watch: Watch,
}

type Watch = Vec<(PathBuf, Option<SystemTime>)>;

impl Loaded {
    /// The effective policy below the core layer as flat facts. Each fact is a restriction, so a
    /// reload that drops or weakens one loosens the policy.
    pub fn facts(&self) -> BTreeMap<String, String> {
        let mut f = BTreeMap::new();
        for r in self.policy.rules().iter().filter(|r| r.layer != Layer::Core) {
            f.insert(format!("rule {}", r.id), format!("{} {} {}", r.layer.as_str(), r.source, r.hash));
        }
        for e in &self.plugins {
            f.insert(format!("plugin {} switch", e.manifest.name), e.switch.as_str().to_string());
            if e.required {
                f.insert(format!("plugin {} required", e.manifest.name), "yes".into());
            }
        }
        // Blocking is itself a restriction: a profile that does not switch warn-only on holds the fact
        // `enforcement`, so turning warn-only on drops it (a loosening that waits) and turning it off
        // adds it back (a tightening that applies).
        let warn_only = self.profile.as_ref().and_then(|p| p.switch("enforcement")) == Some(Switch::Shadow);
        if !warn_only {
            f.insert("enforcement".into(), "enforce".into());
        }
        let Some(p) = &self.profile else { return f };
        f.extend(
            p.switches
                .iter()
                .filter(|(k, v)| **v != Switch::Off && k.as_str() != "enforcement")
                .map(|(k, v)| (format!("switch {k}"), v.as_str().into())),
        );
        f.extend(p.dials.iter().map(|(k, v)| (format!("dial {k}"), json!(v).to_string())));
        f.extend(p.forbid_env.iter().map(|n| (format!("forbid_env {n}"), "set".into())));
        // How asks are answered is policy too. The core cannot rank the modes, so any change waits.
        f.insert("approvals".into(), json!([p.approvals, p.targets]).to_string());
        for (plugin, key, value) in p.config.iter().flat_map(|(p, t)| t.iter().map(move |(k, v)| (p, k, v))) {
            match value {
                toml::Value::Array(list) => {
                    f.extend(list.iter().map(|v| (format!("config {plugin}.{key} lists {}", json!(v)), "yes".into())));
                }
                v => drop(f.insert(format!("config {plugin}.{key}"), json!(v).to_string())),
            }
        }
        f
    }

    /// The content hash of every file this load read or watches (`-` for one that is missing). A
    /// load whose sources are byte-identical to the approved one's is the same policy as written.
    pub fn sources(&self) -> BTreeMap<String, String> {
        let hash = |p: &PathBuf| match std::fs::read(p) {
            Ok(bytes) => Some(sha256_hex(&bytes)[..16].to_string()),
            Err(_) if p.is_dir() => None,
            Err(_) => Some("-".into()),
        };
        self.watch.iter().filter_map(|(p, _)| hash(p).map(|h| (p.display().to_string(), h))).collect()
    }

    /// What is kept with the approved policy: every rule below the core as written, and the sources.
    pub fn snapshot(&self) -> Value {
        let rules: Vec<Value> = (self.policy.rules().iter().filter(|r| r.layer != Layer::Core))
            .map(|r| json!({"layer": r.layer.as_str(), "source": r.source, "rule": r.raw}))
            .collect();
        json!({"rules": rules, "sources": self.sources()})
    }
}

/// A load compared with the approved policy, before anything is written.
pub struct Judgement {
    pub facts: BTreeMap<String, String>,
    /// The approved facts as recorded; None when nothing was ever approved.
    pub approved: Option<BTreeMap<String, String>>,
    /// The approved facts with re-hashed rules moved to this release's hashes.
    pub rebased: BTreeMap<String, String>,
    /// `rule <id>: <old> -> <new>` for each rule that hashes differently in this release while it is
    /// the same rule as written (a hash an earlier release gave it, or byte-identical sources).
    pub rehashed: Vec<String>,
    /// The rebased approved policy against this load, with whether each line loosens.
    pub diff: Vec<(String, bool)>,
    pub snapshot: Value,
    pub stored: Option<Value>,
    pub pending: Option<Value>,
    /// The id a change with these facts has.
    pub id: String,
}

impl Judgement {
    pub fn loosens(&self) -> bool {
        self.diff.iter().any(|d| d.1)
    }
}

#[derive(Clone, Default)]
struct Session {
    route: Option<Value>,
    preflight: Vec<String>,
}

/// One reason to stop a call, from any layer.
struct Candidate {
    layer: Layer,
    plugin: String,
    rule: String,
    reason: String,
    fix: Option<String>,
    grant: Option<String>,
}

impl Candidate {
    fn core(rule: &str, reason: String, fix: &str) -> Candidate {
        Candidate {
            layer: Layer::Core,
            plugin: String::new(),
            rule: rule.into(),
            reason,
            fix: Some(fix.into()),
            grant: None,
        }
    }

    fn label(&self) -> String {
        match self.plugin.is_empty() {
            true => format!("[rita {}/{}]", self.layer.as_str(), self.rule),
            false => format!("[rita plugin:{}/{}]", self.plugin, self.rule),
        }
    }
}

/// What one event has gathered so far.
#[derive(Default)]
struct Acc {
    cands: Vec<Candidate>,
    shadow: Vec<Value>,
    failures: Vec<String>,
    plugin_us: Map<String, Value>,
    /// Enforced routers' answers to this prompt, in chain order.
    routed: Vec<Value>,
}

pub struct Engine {
    pub home: Home,
    pub store: Arc<dyn Store>,
    builtins: Vec<Builtin>,
    opts: Options,
    secrets: Secrets,
    prices: Prices,
    loaded: RwLock<Arc<Loaded>>,
    /// A reload that was not applied (invalid, or a loosening that waits): its watch list, why, and the pending change as last read.
    held: Mutex<Option<(Watch, String, Option<String>)>>,
    sessions: Mutex<HashMap<String, Session>>,
    usage: Mutex<Vec<(String, u64, bool, bool)>>,
    checked: Mutex<Instant>,
    next_id: AtomicU64,
    /// Installed by the binary after [`Engine::new`]; none means every ask waits for the operator token.
    pub asker: Option<Box<dyn Asker>>,
}

/// Store keys (namespace `core`): the facts the operator last approved, and the change that waits.
pub const APPROVED: &str = "policy.approved";
pub const PENDING: &str = "policy.pending";
/// The approved policy's rules as written and its sources' hashes ([`Loaded::snapshot`]): what a
/// process that starts while a change waits enforces, and how a re-hash is told from a change.
pub const SNAPSHOT: &str = "policy.snapshot";
/// The last re-hash applied: `{"ts_ms", "rules": [...]}`.
pub const REHASHED: &str = "policy.rehashed";

fn mtime(path: &PathBuf) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn toml_to_json(table: &toml::Table) -> Value {
    serde_json::to_value(table).unwrap_or_else(|_| json!({}))
}

impl Engine {
    pub fn new(home: Home, store: Arc<dyn Store>, builtins: Vec<Builtin>, opts: Options) -> Engine {
        let mut alerts = Vec::new();
        let prices = Prices::load(Some(&home.config.join("prices.toml"))).unwrap_or_else(|e| {
            alerts.push(format!("{e}; using the built-in price table."));
            Prices::load(None).expect("bundled prices")
        });
        if let Err(e) = prices.reprice(&*store, crate::util::day_start(crate::util::now_ms())) {
            alerts.push(format!("unpriced meter rows could not be repriced: {e}"));
        }
        let engine = Engine::build(home, store, builtins, opts, prices);
        let mut loaded = engine.load();
        loaded.alerts.extend(alerts);
        engine.apply(loaded, true);
        engine
    }

    /// The policy this binary would enforce for the active profile, judged against the approved
    /// policy in `store`: what `rita policy preflight` reports. Writes nothing to the store and
    /// starts no plugin process (plugins are found, never run), so a release not yet installed can
    /// be asked before it replaces the one in force.
    pub fn preflight_policy(home: Home, store: Arc<dyn Store>, builtins: Vec<Builtin>) -> Value {
        let opts = Options { profile: None, external: false, via: "preflight", never_block: false };
        let engine = Engine::build(home, store, builtins, opts, Prices::load(None).expect("bundled prices"));
        let fresh = engine.load();
        let j = match engine.judge(&fresh) {
            Ok(j) => j,
            Err(e) => return json!({"verdict": "invalid", "error": e}),
        };
        let pending_id = j.pending.as_ref().filter(|p| p["status"] == "pending").map(|p| p["id"].clone());
        let verdict = if fresh.error.is_some() {
            "invalid"
        } else if j.approved.is_none() {
            "first"
        } else if j.loosens() && pending_id.as_ref().is_some_and(|p| *p == j.id.as_str()) {
            "already-pending"
        } else if j.loosens() {
            "loosens"
        } else if !j.diff.is_empty() {
            "tightens"
        } else if !j.rehashed.is_empty() {
            "rehash"
        } else {
            "same"
        };
        json!({
            "verdict": verdict,
            "applies": !matches!(verdict, "invalid" | "loosens"),
            "profile": engine.profile_name(),
            "error": fresh.error,
            "diff": j.diff.iter().map(|(line, loosens)| json!({"line": line, "loosens": loosens})).collect::<Vec<_>>(),
            "rehashed": j.rehashed,
            "id": j.loosens().then_some(j.id),
            "pending": pending_id,
            "sources": fresh.sources().len(),
        })
    }

    fn build(home: Home, store: Arc<dyn Store>, builtins: Vec<Builtin>, opts: Options, prices: Prices) -> Engine {
        Engine {
            secrets: Secrets::standard(&home.config),
            prices,
            loaded: RwLock::new(Arc::new(Loaded {
                profile: None,
                policy: Policy::core(),
                core_shadow: Policy::default(),
                plugins: Vec::new(),
                off: Vec::new(),
                alerts: Vec::new(),
                error: None,
                kept: false,
                watch: Vec::new(),
            })),
            held: Mutex::new(None),
            sessions: Mutex::new(HashMap::new()),
            usage: Mutex::new(Vec::new()),
            checked: Mutex::new(Instant::now()),
            next_id: AtomicU64::new(1),
            asker: None,
            home,
            store,
            builtins,
            opts,
        }
    }

    pub fn loaded(&self) -> Arc<Loaded> {
        self.loaded.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn profile_name(&self) -> Option<String> {
        match &self.opts.profile {
            Some(p) => Some(p.clone()).filter(|p| p != "none"),
            None => self.home.active_profile(),
        }
    }

    /// Read the profile, its policy and its plugins. Never fails: a problem becomes `error`
    /// (fail closed) or an alert.
    fn load(&self) -> Loaded {
        let mut l = Loaded {
            profile: None,
            policy: Policy::default(),
            core_shadow: Policy::default(),
            plugins: Vec::new(),
            off: Vec::new(),
            alerts: Vec::new(),
            error: None,
            kept: false,
            watch: vec![(self.home.config.join("config.toml"), None)],
        };
        let control = self.home.state.join("control-plane/policy.json");
        l.watch.push((control.clone(), None));
        let profile = self.profile_name().map(|name| Profile::load(&name, &self.home));
        let (core, core_shadow, unset) =
            Policy::core_switched(|sw| profile.as_ref().and_then(|p| p.as_ref().ok()).and_then(|p| p.switch(sw)));
        (l.policy, l.core_shadow) = (core, core_shadow);
        if !unset.is_empty() {
            l.alerts.push(format!(
                "core rules are off because the profile does not switch them on (opt-in until v1.0.0): {}. Fix: set \
                 each to \"enforce\" (or \"off\" to silence this) under [switches] in the profile, or use the \
                 `secure` profile.",
                unset.join(", ")
            ));
        }
        if let Some(profile) = profile {
            match profile {
                Ok(profile) => {
                    l.watch.extend(profile.files.iter().map(|f| (f.clone(), None)));
                    if let Err(e) = self.load_profile_parts(&profile, &mut l) {
                        l.error = Some(e);
                    }
                    l.profile = Some(profile);
                }
                Err(e) => {
                    // Watch every candidate so that fixing the file is picked up.
                    for dir in self.home.profile_dirs() {
                        let found = std::fs::read_dir(&dir).into_iter().flatten().flatten();
                        l.watch.extend(found.map(|d| (d.path().join("profile.toml"), None)));
                    }
                    l.error = Some(e);
                }
            }
        }
        if let Ok(text) = std::fs::read_to_string(&control) {
            let added = policy::parse(&text, Layer::ControlPlane, "control_plane").and_then(|r| l.policy.add(r));
            if let Err(e) = added {
                l.error.get_or_insert(e);
            }
        }
        for (path, time) in &mut l.watch {
            *time = mtime(path);
        }
        l
    }

    fn load_profile_parts(&self, profile: &Profile, l: &mut Loaded) -> Result<(), String> {
        for (source, file) in &profile.policy_files {
            let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
            l.policy.add(policy::parse(&text, Layer::Profile, source)?)?;
        }
        for name in &profile.enable {
            let switch = profile.switch(name).unwrap_or_else(|| {
                l.alerts.push(format!(
                    "plugin {name:?} is enabled but has no switch, so it is off. Fix: set {name} = \"shadow\" or \
                     \"enforce\" under [switches] in the profile."
                ));
                Switch::Off
            });
            let required = profile.required.contains(name);
            if switch == Switch::Off {
                if required {
                    return Err(format!(
                        "profile {:?}: plugin {name:?} is required but its switch is off. Fix: set {name} = \"enforce\" \
                         under [switches].",
                        profile.name
                    ));
                }
                l.off.push(name.clone());
                continue;
            }
            let (entry, found) = self.plugin_entry(name, switch, required, profile, l);
            // A plugin's policy files hold with or without its process (daemon and fallback agree).
            if let (Some(dir), true) = (&entry.dir, found) {
                for f in &entry.manifest.policy_files {
                    let path = dir.join(f);
                    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                    l.policy.add(policy::parse(&text, Layer::Plugin, name)?)?;
                    l.watch.push((path, None));
                }
            }
            entry.prestart(&self.home);
            l.plugins.push(entry);
        }
        Ok(())
    }

    /// An enabled plugin's entry, found but not started; and whether it was found.
    fn plugin_entry(&self, name: &str, switch: Switch, required: bool, p: &Profile, l: &mut Loaded) -> (Entry, bool) {
        let mut entry = self.find_plugin(name, l);
        let found = entry.is_missing().is_none();
        if entry.is_external() && !self.opts.external {
            entry = entry.unavailable("the daemon is down; this plugin runs only in the daemon".into());
        }
        if let Some(why) = entry.is_missing() {
            l.alerts.push(format!("plugin {name:?} is not loaded: {why}"));
        }
        entry.switch = switch;
        entry.required = required || entry.manifest.required;
        entry.config = p.config.get(name).map(toml_to_json).unwrap_or_else(|| json!({}));
        (entry, found)
    }

    fn find_plugin(&self, name: &str, l: &mut Loaded) -> Entry {
        for b in &self.builtins {
            match Manifest::parse(b.manifest) {
                Ok(m) if m.name == name => return Entry::builtin(m, b.plugin.clone()),
                _ => {}
            }
        }
        let dirs = self.home.plugin_dirs();
        let Some(dir) = dirs.iter().map(|d| d.join(name)).find(|d| d.join("plugin.toml").is_file()) else {
            let looked = dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(", ");
            return Entry::missing(name, format!("no {name}/plugin.toml in: {looked}"));
        };
        // Reload when anything in the plugin's directory changes.
        l.watch.push((dir.join("plugin.toml"), None));
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            l.watch.push((e.path(), None));
        }
        let text = std::fs::read_to_string(dir.join("plugin.toml")).unwrap_or_default();
        match Manifest::parse(&text) {
            Ok(m) if m.name != name => {
                Entry::missing(name, format!("plugin.toml says name = {:?}. Fix: make it match the directory.", m.name))
            }
            Ok(m) if m.tier == crate::manifest::Tier::Builtin => {
                Entry::missing(name, "it is a built-in plugin that this binary was not built with".into())
            }
            Ok(m) => Entry::external(m, dir),
            Err(e) => Entry::missing(name, e),
        }
    }

    /// Pick up edits to the profile, policy and plugins. Checked at most four times a second.
    pub fn reload_if_changed(&self) {
        {
            let mut checked = self.checked.lock().unwrap_or_else(|p| p.into_inner());
            if checked.elapsed() < Duration::from_millis(250) {
                return;
            }
            *checked = Instant::now();
        }
        let stale = |w: &Watch| w.iter().any(|(p, t)| mtime(p) != *t);
        let held = self.held.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let changed = match held {
            // The operator's decision on the pending change is the other thing to wait for.
            Some((watch, _, seen)) => stale(&watch) || self.kv(PENDING).unwrap_or(None) != seen,
            None => stale(&self.loaded().watch),
        };
        if changed {
            self.reload();
        }
    }

    pub fn reload(&self) {
        self.apply(self.load(), false);
    }

    /// Validate, then swap. A load that is invalid, or that loosens what the operator approved,
    /// is not applied: the last good policy stays in force. A process with none in memory (a cold
    /// start, the fallback path) puts the approved policy from the store back over the files and
    /// enforces that; only when that cannot be done (nothing approved on record, or a fact it cannot
    /// put back) does it deny everything.
    fn apply(&self, mut fresh: Loaded, cold: bool) {
        let why = fresh.error.clone().or_else(|| self.vet(&fresh));
        let keep = why.is_some() && !cold && self.loaded().error.is_none();
        let held = why.clone().map(|w| (fresh.watch.clone(), w, self.kv(PENDING).unwrap_or(None)));
        *self.held.lock().unwrap_or_else(|p| p.into_inner()) = held;
        if keep {
            return;
        }
        if let Some(why) = why {
            match self.restore(&mut fresh) {
                Ok(()) => {
                    fresh.kept = true;
                    fresh.alerts.push(format!(
                        "{why} Until then the policy the operator approved is enforced, read from the store."
                    ));
                }
                Err(_) => fresh.error = Some(why),
            }
        }
        *self.loaded.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(fresh);
    }

    fn read<T: serde::de::DeserializeOwned>(&self, key: &str) -> Result<Option<T>, String> {
        self.kv(key)?.map(|t| serde_json::from_str(&t)).transpose().map_err(|e| format!("{key}: {e}"))
    }

    /// Put the approved policy back over a load that was not applied: every approved fact this load
    /// drops or weakens is restored from the store (rules as written in [`SNAPSHOT`], the rest from
    /// the facts), and the result must hold every approved fact, or nothing is changed and the caller
    /// denies. What the load adds stays: an addition only tightens.
    fn restore(&self, l: &mut Loaded) -> Result<(), String> {
        if self.opts.profile.is_some() {
            return Err("an explicit profile has no approved policy".into());
        }
        let approved: BTreeMap<String, String> = self.read(APPROVED)?.ok_or("no approved policy on record")?;
        let snapshot: Value = self.read(SNAPSHOT)?.ok_or("no copy of the approved rules")?;
        let facts = l.facts();
        let one =
            |k: &String, v: Option<&String>| v.map(|v| BTreeMap::from([(k.clone(), v.clone())])).unwrap_or_default();
        for (k, a) in &approved {
            if policy::diff(&one(k, Some(a)), &one(k, facts.get(k))).iter().any(|d| d.1) {
                self.restore_fact(l, k, a, &approved, &snapshot).map_err(|e| format!("{k}: {e}"))?;
            }
        }
        if let Some(p) = &l.profile {
            for e in &mut l.plugins {
                e.config = p.config.get(&e.manifest.name).map(toml_to_json).unwrap_or_else(|| json!({}));
            }
        }
        let left: Vec<String> = policy::diff(&approved, &l.facts()).into_iter().filter(|d| d.1).map(|d| d.0).collect();
        if !left.is_empty() {
            return Err(format!("the approved policy cannot be put back: {}", left.join("; ")));
        }
        l.error = None;
        Ok(())
    }

    fn restore_fact(
        &self,
        l: &mut Loaded,
        key: &str,
        value: &str,
        approved: &BTreeMap<String, String>,
        snapshot: &Value,
    ) -> Result<(), String> {
        let toml = |v: &str| serde_json::from_str::<toml::Value>(v).map_err(|e| e.to_string());
        if let Some(id) = key.strip_prefix("rule ") {
            let kept = snapshot["rules"].as_array().into_iter().flatten().find(|r| r["rule"]["id"] == id);
            let kept = kept.ok_or("not in the copy of the approved rules")?;
            let layer = kept["layer"].as_str().and_then(Layer::parse).ok_or("no layer")?;
            let rules = policy::parse(
                &json!({"rules": [kept["rule"]]}).to_string(),
                layer,
                kept["source"].as_str().unwrap_or(""),
            )?;
            l.policy.remove(id);
            return l.policy.add(rules);
        }
        if let Some(name) = key.strip_prefix("plugin ").and_then(|k| k.rsplit_once(' ')).map(|(n, _)| n.to_string()) {
            let switch =
                approved.get(&format!("plugin {name} switch")).and_then(|s| Switch::parse(s)).ok_or("no switch")?;
            let required = approved.contains_key(&format!("plugin {name} required"));
            if let Some(e) = l.plugins.iter_mut().find(|e| e.manifest.name == name) {
                e.switch = e.switch.max(switch);
                e.required |= required;
                return Ok(());
            }
            let profile = l.profile.clone().ok_or("no profile")?;
            l.off.retain(|n| *n != name);
            let (entry, _) = self.plugin_entry(&name, switch, required, &profile, l);
            entry.prestart(&self.home);
            l.plugins.push(entry);
            return Ok(());
        }
        let p = l.profile.as_mut().ok_or("no profile")?;
        if key == "enforcement" {
            p.switches.insert("enforcement".into(), Switch::Enforce);
        } else if let Some(k) = key.strip_prefix("switch ") {
            p.switches.insert(k.into(), Switch::parse(value).ok_or("not a switch")?);
        } else if let Some(k) = key.strip_prefix("dial ") {
            p.dials.insert(k.into(), toml(value)?);
        } else if let Some(n) = key.strip_prefix("forbid_env ") {
            p.forbid_env.push(n.into());
        } else if key == "approvals" {
            (p.approvals, p.targets) = serde_json::from_str(value).map_err(|e| e.to_string())?;
        } else if let Some((at, item)) = key.strip_prefix("config ").and_then(|k| k.split_once(" lists ")) {
            let (plugin, k) = at.split_once('.').ok_or("no key")?;
            let list = p.config.entry(plugin.into()).or_default().entry(k).or_insert(toml::Value::Array(Vec::new()));
            list.as_array_mut().ok_or("not a list")?.push(toml(item)?);
        } else if let Some(at) = key.strip_prefix("config ") {
            let (plugin, k) = at.split_once('.').ok_or("no key")?;
            p.config.entry(plugin.into()).or_default().insert(k.into(), toml(value)?);
        } else {
            return Err("this release cannot put it back".into());
        }
        Ok(())
    }

    fn kv(&self, key: &str) -> Result<Option<String>, String> {
        self.store.kv_get("core", key).map_err(|e| e.to_string())
    }

    fn note(&self, decision: &str, reason: String, detail: Value) {
        let row = NewAudit {
            ts_ms: now_ms(),
            event: "policy".into(),
            decision: decision.into(),
            reason,
            ..Default::default()
        };
        let _ = self.store.audit_append(&NewAudit { detail: detail.to_string(), ..row });
    }

    /// Compare a load with the policy the operator last approved. Writes nothing.
    ///
    /// A rule that hashes differently in this release but is the same rule as written is not a
    /// change: either its old hash is one an earlier release gave it ([`policy::Rule::legacy`]), or
    /// every source file is byte-identical to the approved policy's and only the hash moved.
    pub fn judge(&self, fresh: &Loaded) -> Result<Judgement, String> {
        let facts = fresh.facts();
        let snapshot = fresh.snapshot();
        let approved: Option<BTreeMap<String, String>> = self
            .read(APPROVED)
            .map_err(|e| format!("the approved policy cannot be read ({e}). Fix: repair the store."))?;
        let stored: Option<Value> = self.read(SNAPSHOT).unwrap_or(None);
        let pending: Option<Value> = self.read(PENDING).unwrap_or(None);
        let same_sources = stored.as_ref().is_some_and(|s| s["sources"] == snapshot["sources"]);
        let mut rebased = approved.clone().unwrap_or_default();
        let mut rehashed = Vec::new();
        for r in fresh.policy.rules().iter().filter(|r| r.layer != Layer::Core) {
            let key = format!("rule {}", r.id);
            let prefix = format!("{} {} ", r.layer.as_str(), r.source);
            let now = format!("{prefix}{}", r.hash);
            let Some(old) = rebased.get(&key).filter(|old| **old != now) else { continue };
            let earlier = r.legacy.iter().any(|h| *old == format!("{prefix}{h}"));
            if earlier || (same_sources && old.starts_with(&prefix)) {
                rehashed.push(format!("rule {}: {old} -> {now}", r.id));
                rebased.insert(key, now);
            }
        }
        let diff = if approved.is_some() { policy::diff(&rebased, &facts) } else { Vec::new() };
        let id = sha256_hex(json!(facts).to_string().as_bytes())[..12].to_string();
        Ok(Judgement { facts, approved, rebased, rehashed, diff, snapshot, stored, pending, id })
    }

    /// Compare a valid load with the policy the operator last approved. Tightening is recorded and
    /// passes; so is a re-hash (`policy_rehashed`). Loosening opens the pending change and returns
    /// why the load is not applied.
    fn vet(&self, fresh: &Loaded) -> Option<String> {
        if self.opts.profile.is_some() {
            return None;
        }
        let j = match self.judge(fresh) {
            Ok(j) => j,
            Err(e) => return Some(e),
        };
        let put = |key: &str, v: &Value| self.store.kv_put("core", key, &v.to_string(), now_ms()).is_ok();
        if j.approved.is_none() {
            put(APPROVED, &json!(j.facts));
            put(SNAPSHOT, &j.snapshot);
            return None;
        }
        if !j.rehashed.is_empty() && put(APPROVED, &json!(j.rebased)) {
            put(REHASHED, &json!({"ts_ms": now_ms(), "rules": j.rehashed}));
            self.note(
                "policy_rehashed",
                format!(
                    "{} rule(s) hash differently in this release and are unchanged as written: not a policy change",
                    j.rehashed.len()
                ),
                json!({"rules": j.rehashed}),
            );
        }
        let lines: Vec<&String> = j.diff.iter().map(|d| &d.0).collect();
        if !j.loosens() {
            if !j.diff.is_empty() && put(APPROVED, &json!(j.facts)) {
                self.note("policy_applied", "a change that only tightens was applied".into(), json!({"diff": lines}));
            }
            if j.stored.as_ref() != Some(&j.snapshot) {
                put(SNAPSHOT, &j.snapshot);
            }
            if j.pending.is_some() && self.store.kv_delete("core", PENDING).is_ok() {
                self.note("policy_withdrawn", "the pending change is no longer on disk".into(), json!({}));
            }
            return None;
        }
        let id = j.id.clone();
        let same = j.pending.filter(|p| p["id"] == id.as_str());
        if same.is_none() {
            let change = json!({"id": id, "status": "pending", "opened_ms": now_ms(), "diff": lines, "facts": j.facts,
                                "snapshot": j.snapshot});
            put(PENDING, &change);
            self.note(
                "policy_pending",
                format!("change {id} loosens the policy and waits for the operator"),
                json!({"diff": lines}),
            );
        }
        Some(match same.is_some_and(|p| p["status"] == "rejected") {
            true => {
                format!("the operator rejected policy change {id}, and the files still carry it. Fix: revert the edit.")
            }
            false => format!(
                "policy change {id} loosens the policy in force and waits for the operator. Fix: approve or \
                 reject it in the console or with `rita policy approve {id}`, or revert the edit."
            ),
        })
    }

    fn ctx<'a>(&'a self, l: &'a Loaded) -> Ctx<'a> {
        let sign_only = l.profile.as_ref().map(|p| p.sign_only.as_slice()).unwrap_or_default();
        Ctx { home: &self.home, store: &*self.store, secrets: &self.secrets, prices: &self.prices, sign_only }
    }

    /// The instance's receipt signer (its key is created on first use).
    pub fn signer(&self) -> std::io::Result<Signer> {
        Signer::load_or_create(&self.home.receipt_key())
    }

    /// Checks run once at session start. Any problem denies the session's tool calls until fixed.
    fn preflight(&self, l: &Loaded, req: &Request, now: i64) -> Vec<String> {
        let mut problems = Vec::new();
        if self.store.kv_put("core", "preflight", &now.to_string(), now).is_err() {
            problems.push("the store is not writable, so nothing could be audited".to_string());
        }
        let Some(profile) = &l.profile else { return problems };
        let present = |name: &str| match req.input.get("env_names").and_then(Value::as_array) {
            Some(names) => names.iter().any(|n| n.as_str() == Some(name)),
            None => std::env::var_os(name).is_some(),
        };
        for name in profile.forbid_env.iter().filter(|n| present(n)) {
            problems.push(format!("the production credential {name} is loaded in this environment; unset it"));
        }
        if let Some(cap) = profile.budget_usd_per_day() {
            match meter::remaining_today(&*self.store, cap, now) {
                Some(left) if left > 0.0 => {}
                Some(_) => problems.push(format!("today's budget of ${cap:.2} is spent")),
                None => problems
                    .push("today's spend is unknown (the meter cannot be read, or a call has no price)".to_string()),
            }
        }
        for e in l.plugins.iter().filter(|e| e.required && e.switch == Switch::Enforce) {
            if let Some(why) = e.is_missing() {
                problems.push(format!("the required plugin {:?} is not loaded ({why})", e.manifest.name));
            }
        }
        problems
    }

    /// Handle one event and record it. This is the core loop.
    pub fn handle(&self, req: Request) -> Outcome {
        self.reload_if_changed();
        self.run(req, None)
    }

    /// Evaluate an event without recording anything, and say how the answer was reached.
    pub fn explain(&self, req: Request) -> Value {
        let mut trace = Vec::new();
        let outcome = self.run(req, Some(&mut trace));
        json!({"outcome": outcome, "steps": trace})
    }

    fn run(&self, mut req: Request, mut trace: Option<&mut Vec<Value>>) -> Outcome {
        let started = Instant::now();
        let dry = trace.is_some();
        let mut note = |step: Value| {
            if let Some(t) = trace.as_deref_mut() {
                t.push(step);
            }
        };
        let l = self.loaded();
        let now = now_ms();
        let blocking = req.event.blocking();
        if req.id.is_empty() {
            req.id = format!("e{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        }
        let mut session =
            self.sessions.lock().unwrap_or_else(|p| p.into_inner()).get(&req.session).cloned().unwrap_or_default();
        if req.event == EventKind::Prompt {
            // A route is a hint for one prompt. If no router answers this time, there is none.
            session.route = None;
        }
        req.decision = session.route.clone();

        let mut out = Outcome { decision: "allow".into(), via: self.opts.via.into(), ..Outcome::default() };
        let mut acc = Acc::default();

        match req.event {
            EventKind::SessionStart => {
                session.preflight = self.preflight(&l, &req, now);
                let denied = match self.opts.never_block {
                    true => "Tool calls are not blocked (rita never blocks before 1.0.0); each one carries a warning",
                    false => "Tool calls are denied",
                };
                if !session.preflight.is_empty() {
                    out.context.push(format!(
                        "rita preflight failed: {}. {denied} until this is fixed and a new session starts.",
                        session.preflight.join("; ")
                    ));
                }
                out.alerts = l.alerts.clone();
                if let Some(e) = &l.error {
                    out.alerts.push(match self.opts.never_block {
                        true => {
                            format!("the profile is invalid; tool calls are not blocked, each carries a warning: {e}")
                        }
                        false => format!("the profile is invalid, so tool calls are denied: {e}"),
                    });
                }
                note(json!({"step": "preflight", "problems": session.preflight}));
            }
            EventKind::SessionEnd if !dry => {
                let _ = grants::end_session(&*self.store, &req.session, now);
            }
            _ => {}
        }

        if blocking {
            if let Some(e) = &l.error {
                acc.cands.push(Candidate::core(
                    "profile-invalid",
                    match self.opts.never_block {
                        true => format!("The active profile does not load, so its rules are not applied: {e}"),
                        false => format!("The active profile does not load, so nothing is allowed: {e}"),
                    },
                    "the operator corrects the profile (`rita profile show` names the problem); it reloads on save.",
                ));
            }
            if !session.preflight.is_empty() {
                acc.cands.push(Candidate::core(
                    "preflight-failed",
                    format!("This session failed preflight: {}.", session.preflight.join("; ")),
                    "fix the cause and start a new session.",
                ));
            }
            if let Some(cap) = l.profile.as_ref().and_then(Profile::budget_usd_per_day) {
                match meter::remaining_today(&*self.store, cap, now) {
                    Some(left) if left > 0.0 => {}
                    Some(_) => acc.cands.push(Candidate::core(
                        "over-budget",
                        format!("Today's budget of ${cap:.2} is spent (outcome: over_budget)."),
                        "stop here and report what is left to do; the budget resets at 00:00 UTC or the operator raises it in the profile.",
                    )),
                    None => acc.cands.push(Candidate::core(
                        "budget-unknown",
                        "Today's spend is unknown (the meter cannot be read, or a call has no price), and missing data is never headroom.".into(),
                        "the operator adds the model to prices.toml and restarts the daemon, or checks the store (`rita inspect`).",
                    )),
                }
            }
        }

        // Core rules the profile shadows: recorded, never applied.
        for rule in l.core_shadow.evaluate(&req) {
            acc.shadow
                .push(json!({"decision": "shadow_deny", "layer": "core", "rule": rule.id, "reason": rule.reason}));
        }

        let tamper = l.profile.as_ref().and_then(|p| p.switch("no-state-tamper")).unwrap_or(Switch::Off);
        if req.event == EventKind::PreTool && tamper != Switch::Off {
            // The operator's directory and the state directory can be anywhere, so the fixed
            // file-name rules of the core layer are backed by the real paths.
            let text = req.tool_input().to_string();
            let operator_dir =
                crate::operator::token_path().parent().map(|d| d.display().to_string()).unwrap_or_default();
            let state_dir = self.home.state.display().to_string();
            let named = |dir: &str| dir.len() > 1 && text.contains(dir);
            let by_rule = |p: &Policy| p.evaluate(&req).iter().any(|r| r.id.starts_with("no-state-tamper"));
            let reason = "The audit store, the receipt key, the daemon socket and the operator token belong to the core and the operator.";
            if (named(&operator_dir) || named(&state_dir)) && !by_rule(&l.policy) && !by_rule(&l.core_shadow) {
                match tamper {
                    Switch::Shadow => acc.shadow.push(
                        json!({"decision": "shadow_deny", "layer": "core", "rule": "no-state-tamper", "reason": reason}),
                    ),
                    _ => acc.cands.push(Candidate::core(
                        "no-state-tamper",
                        reason.into(),
                        "read the record with `rita audit` or `rita inspect` instead.",
                    )),
                }
            }
        }

        let tags = std::cell::OnceCell::new();
        let tags = || tags.get_or_init(|| self.asker.as_ref().map(|a| a.tags(self, &req)).unwrap_or_default());
        for rule in l.policy.evaluate(&req) {
            // A rule scoped by tags does not apply to a call that carries none of them: no deny, ask or warning.
            if !rule.tags.is_empty() && !rule.tags.iter().any(|t| tags().contains(t)) {
                note(
                    json!({"step": "policy", "rule": rule.id, "matched": false, "tags": rule.tags, "call_tags": tags()}),
                );
                continue;
            }
            note(json!({"step": "policy", "layer": rule.layer.as_str(), "source": rule.source, "rule": rule.id,
                        "grant": rule.grant, "matched": true}));
            acc.cands.push(Candidate {
                layer: rule.layer,
                plugin: String::new(),
                rule: rule.id.clone(),
                reason: rule.reason.clone(),
                fix: rule.fix.clone(),
                grant: rule.grant.clone(),
            });
        }

        // `enforcement = "shadow"` in the profile: every deny below is recorded and shown to the agent as
        // a warning, and nothing is blocked. A missing switch means enforce, as before.
        // Only a profile that loaded cleanly can turn it on: a reload that is invalid, or a loosening
        // that waits for the operator (turning warn-only on is one), must not take effect through it.
        let warn_only =
            l.error.is_none() && l.profile.as_ref().and_then(|p| p.switch("enforcement")) == Some(Switch::Shadow);

        // The operator's prompt is never blocked: refusing it locks the operator out of the session
        // that would fix the cause. Its denials become warnings; tool calls still fail closed.
        let warn_only = warn_only || req.event == EventKind::Prompt;

        // Before 1.0.0 nothing blocks, whatever the cause: a crash, an invalid profile and a failed
        // preflight are warnings like any rule.
        let warn_only = warn_only || self.opts.never_block;

        // A hard deny is final; plugins cannot lift it, so they are not asked (in warn-only mode they
        // still are, so their warnings and context reach the agent).
        if warn_only || !acc.cands.iter().any(|c| c.grant.is_none()) {
            let subscribers: Vec<&Entry> = l
                .plugins
                .iter()
                .filter(|e| match e.is_missing() {
                    Some(_) if e.manifest.events.is_empty() => e.required && blocking,
                    _ => e.manifest.events.contains(&req.event),
                })
                .collect();
            // Routers form a chain in the order the profile enables them: each is asked after the
            // one before it and is handed that one's decision, so two routers cannot disagree.
            let chained = |e: &&Entry| req.event == EventKind::Prompt && e.manifest.may_route();
            let (routers, rest): (Vec<&Entry>, Vec<&Entry>) = subscribers.into_iter().partition(chained);
            let groups = std::iter::once(rest).chain(routers.into_iter().map(|r| vec![r]));
            for group in groups.filter(|g| !g.is_empty()) {
                req.decision = session.route.clone();
                for c in host::dispatch(&group, &req, &self.ctx(&l)) {
                    self.absorb(c, &req, &mut out, &mut acc, &mut session, &mut note);
                }
            }
            if let (EventKind::Prompt, Some(route)) = (req.event, &session.route) {
                out.context.push(format!(
                    "rita routing hint: route={} ({})",
                    route["route"].as_str().unwrap_or_default(),
                    route["reason"].as_str().unwrap_or("no reason given")
                ));
            }
        }

        let Acc { mut cands, mut shadow, failures, plugin_us, routed } = acc;
        if warn_only {
            for c in cands.drain(..) {
                // A stop that would have been lifted anyway is no warning: an active grant, or an approval
                // mode that answers on its own (`auto`). The asker runs dry, so it opens no request.
                if let Some(name) = &c.grant {
                    if matches!(grants::active(&*self.store, name, &req.session, now), Ok(Some(_))) {
                        continue;
                    }
                    if let Some(a) = &self.asker {
                        if matches!(a.ask(self, &req, &c.rule, name, &c.reason, true), Answer::Allow(_)) {
                            continue;
                        }
                    }
                }
                let mut row = json!({"decision": "shadow_deny", "layer": c.layer.as_str(), "rule": c.rule.clone(),
                                     "reason": c.reason.clone(), "label": c.label()});
                if !c.plugin.is_empty() {
                    row["plugin"] = json!(c.plugin);
                }
                if let Some(fix) = &c.fix {
                    row["fix"] = json!(fix);
                }
                if let Some(grant) = &c.grant {
                    row["grant"] = json!(grant);
                }
                shadow.push(row);
            }
        }
        // A shadowed deny is a warning for the agent: what would have been stopped, and why. Each line
        // gets its audit row's short hash once the row is written (below), so a report can cite it.
        let mut warned: Vec<(usize, usize)> = Vec::new(); // (shadow row, context line)
        if blocking {
            for (i, s) in shadow.iter().enumerate().filter(|(_, s)| s["decision"] == "shadow_deny") {
                let label = match (s["label"].as_str(), s["plugin"].as_str()) {
                    (Some(l), _) => l.to_string(),
                    (None, Some(p)) => format!("[rita plugin:{p}/{}]", s["rule"].as_str().unwrap_or_default()),
                    (None, None) => format!(
                        "[rita {}/{}]",
                        s["layer"].as_str().unwrap_or("core"),
                        s["rule"].as_str().unwrap_or_default()
                    ),
                };
                let mut text =
                    format!("rita warning (shadow, not blocked): {label} {}", s["reason"].as_str().unwrap_or_default());
                if let Some(fix) = s["fix"].as_str() {
                    text.push_str(&format!(" Fix: {fix}"));
                }
                warned.push((i, out.context.len()));
                out.context.push(text);
            }
        }
        // Decide: the strictest answer wins.
        let mut audit_decision = "allow";
        let mut decided: Option<&Candidate> = None;
        if let Some(c) = cands.iter().find(|c| c.grant.is_none()) {
            out.decision = "deny".into();
            out.reason = match &c.fix {
                Some(fix) => format!("{} {} Fix: {fix}", c.label(), c.reason),
                None => format!("{} {}", c.label(), c.reason),
            };
            audit_decision = "deny";
            decided = Some(c);
        } else {
            for c in &cands {
                let name = c.grant.as_deref().unwrap_or_default();
                match grants::active(&*self.store, name, &req.session, now) {
                    Ok(Some(_)) => {
                        audit_decision = "granted";
                        decided.get_or_insert(c);
                    }
                    Ok(None) => {
                        let answer = match &self.asker {
                            Some(a) => a.ask(self, &req, &c.rule, name, &c.reason, dry),
                            None => Answer::Ask { how: None, approval: Value::Null },
                        };
                        let (verdict, tail, approval) = match answer {
                            Answer::Allow(approval) => ("granted", String::new(), approval),
                            Answer::Deny(why, approval) => ("deny", why, approval),
                            Answer::Ask { how, approval } => {
                                let id = match dry {
                                    true => "<id>".to_string(),
                                    false => grants::request(&*self.store, name, &req.session, &c.rule, &c.reason, now)
                                        .map(|g| g.id)
                                        .unwrap_or_else(|_| name.to_string()),
                                };
                                let how = how.unwrap_or_else(|| {
                                    format!(
                                        "This needs the grant {name:?}, which only the operator can issue: they \
                                         run `rita grant approve {{id}}` in their own terminal."
                                    )
                                });
                                ("ask", how.replace("{id}", &id), approval)
                            }
                        };
                        note(json!({"step": "approval", "approval": approval}));
                        out.approval = Some(approval).filter(|a| !a.is_null());
                        audit_decision = verdict;
                        if verdict == "granted" {
                            decided.get_or_insert(c);
                            continue;
                        }
                        decided = Some(c);
                        out.decision = verdict.into();
                        out.reason = format!("{} {} {tail}", c.label(), c.reason);
                        break;
                    }
                    Err(e) => {
                        out.decision = "deny".into();
                        out.reason = format!("{} The grant store cannot be read ({e}), so the rule stands.", c.label());
                        audit_decision = "deny";
                        decided = Some(c);
                        break;
                    }
                }
            }
        }
        if let Some(c) = decided {
            out.rule = c.rule.clone();
            out.layer = c.layer.as_str().into();
            out.plugin = c.plugin.clone();
            out.grant = c.grant.clone().unwrap_or_default();
        }
        out.route = session.route.clone();
        note(
            json!({"step": "decide", "decision": out.decision, "rule": out.rule, "layer": out.layer, "plugin": out.plugin}),
        );
        if dry {
            return out;
        }

        {
            let mut sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
            match req.event {
                EventKind::SessionEnd => sessions.remove(&req.session),
                _ => sessions.insert(req.session.clone(), session),
            };
        }

        // Record before replying. Inputs are stored as a hash, never as text.
        let input_hash = sha256_hex(req.input.to_string().as_bytes());
        let base = NewAudit {
            ts_ms: now,
            session: req.session.clone(),
            event: req.event.as_str().into(),
            tool: req.tool_name().into(),
            input_hash,
            ..NewAudit::default()
        };
        for (i, s) in shadow.iter().enumerate() {
            let row = NewAudit {
                decision: s["decision"].as_str().unwrap_or("shadow").into(),
                plugin: s["plugin"].as_str().unwrap_or_default().into(),
                rule: s["rule"].as_str().unwrap_or_default().into(),
                reason: s["reason"].as_str().unwrap_or_default().into(),
                layer: s["layer"].as_str().unwrap_or("plugin").into(),
                detail: s["detail"].to_string(),
                ..base.clone()
            };
            // A row that cannot be written still leaves its warning, without a reference.
            if let Ok(rec) = self.store.audit_append(&row) {
                if let Some(&(_, line)) = warned.iter().find(|(row, _)| *row == i) {
                    if let Some(text) = out.context.get_mut(line) {
                        text.push_str(&format!(" (audit {})", rita_store::audit_ref(&rec.hash)));
                    }
                }
            }
        }
        let mut detail = json!({"us": started.elapsed().as_micros() as u64, "via": self.opts.via});
        if !plugin_us.is_empty() {
            detail["plugins_us"] = Value::Object(plugin_us);
        }
        if !failures.is_empty() {
            detail["failures"] = json!(failures);
        }
        if let Some(a) = &out.approval {
            detail["approval"] = a.clone();
        }
        if let (EventKind::Prompt, Some(route)) = (req.event, &out.route) {
            detail["route"] = route.clone();
            // Every enforced router's answer, in chain order: the last one is the route applied.
            detail["routers"] = json!(routed);
        }
        let row = NewAudit {
            decision: audit_decision.into(),
            rule: out.rule.clone(),
            layer: out.layer.clone(),
            plugin: out.plugin.clone(),
            grant: out.grant.clone(),
            reason: decided.map(|c| c.reason.clone()).unwrap_or_default(),
            detail: detail.to_string(),
            ..base
        };
        match self.store.audit_append(&row) {
            Ok(rec) => out.audit_seq = Some(rec.seq),
            Err(e) if blocking => {
                // Audit fails closed: what cannot be recorded does not happen.
                out.decision = "deny".into();
                out.rule = "audit-unavailable".into();
                out.layer = "core".into();
                out.reason = format!(
                    "[rita core/audit-unavailable] The audit record cannot be written ({e}), so nothing is allowed. \
                     Fix: the operator frees disk space or repairs the store, then `rita audit verify`."
                );
            }
            Err(e) => out.alerts.push(format!("audit record not written: {e}")),
        }
        out
    }

    /// Fold one plugin's answer into the outcome.
    fn absorb(
        &self,
        c: Called,
        req: &Request,
        out: &mut Outcome,
        acc: &mut Acc,
        session: &mut Session,
        note: &mut dyn FnMut(Value),
    ) {
        let Acc { cands, shadow, failures, plugin_us, routed } = acc;
        let name = c.entry.manifest.name.clone();
        let enforce = c.entry.switch == Switch::Enforce;
        let us = c.wall.as_micros() as u64;
        let (timeout, error) = match &c.result {
            Err(host::Failure::Timeout) => (true, false),
            Err(_) => (false, true),
            Ok(_) => (false, false),
        };
        plugin_us.insert(name.clone(), json!(us));
        self.usage.lock().unwrap_or_else(|p| p.into_inner()).push((name.clone(), us, timeout, error));
        let reply = match c.result {
            Ok(r) => r,
            Err(f) => {
                note(json!({"step": "plugin", "plugin": name, "failure": f.to_string(), "required": c.entry.required}));
                failures.push(format!("{name} {f}"));
                if c.entry.required && req.event.blocking() {
                    let reason =
                        format!("The required plugin {name:?} {f}, and a required plugin that cannot answer denies.");
                    if enforce {
                        cands.push(Candidate {
                            layer: Layer::Plugin,
                            plugin: name,
                            rule: "required-plugin-failed".into(),
                            reason,
                            fix: Some(
                                "try again in a moment; if it keeps failing the operator runs `rita inspect` and restarts \
                                 the daemon with `rita up`."
                                    .into(),
                            ),
                            grant: None,
                        });
                    } else {
                        shadow.push(json!({"decision": "shadow_deny", "plugin": name, "rule": "required-plugin-failed", "reason": reason}));
                    }
                }
                return;
            }
        };
        note(json!({"step": "plugin", "plugin": name, "switch": c.entry.switch.as_str(), "us": us, "reply": reply}));
        if reply.is_deny() {
            let rule = reply.rule.clone().unwrap_or_else(|| "deny".into());
            let reason = reply.reason.clone().unwrap_or_default();
            if !c.entry.manifest.may_deny() {
                failures.push(format!("{name} returned a deny but is not a guard or gate; ignored"));
            } else if !req.event.blocking() {
                failures.push(format!("{name} returned a deny on {}, which cannot block; ignored", req.event));
            } else if !enforce {
                shadow.push(json!({"decision": "shadow_deny", "plugin": name, "rule": rule, "reason": reason}));
            } else {
                cands.push(Candidate {
                    layer: Layer::Plugin,
                    plugin: name.clone(),
                    rule,
                    reason,
                    fix: reply.fix.clone(),
                    grant: reply.grant.clone(),
                });
            }
        }
        if let Some(text) = reply.context.filter(|_| enforce) {
            out.context.push(text);
        }
        if let Some(route) = reply.route {
            let valid = route["v"] == 1
                && route["route"].as_str().is_some_and(|r| !r.is_empty())
                && route["confidence"].as_f64().is_none_or(|c| (0.0..=1.0).contains(&c));
            if !c.entry.manifest.may_route() {
                failures.push(format!("{name} returned a route but is not a router; ignored"));
            } else if !valid {
                failures.push(format!("{name} returned a route that is not decision/v1; ignored"));
            } else if enforce {
                routed.push(json!({"plugin": name, "decision": route}));
                session.route = Some(route);
            } else {
                shadow
                    .push(json!({"decision": "shadow_route", "plugin": name, "rule": route["route"], "detail": route}));
            }
        }
    }

    /// Run a named action of an enabled plugin: capability-checked, grant-checked, bounded by the
    /// action's deadline, and audited before the result is returned.
    pub fn invoke(&self, plugin: &str, action: &str, args: Value, session: &str) -> Value {
        self.invoke_by(plugin, action, args, session, None)
    }

    /// Run an action the operator posted from a console page. The caller has checked the operator
    /// token; `login` is who signed in. Only actions marked `operator = true` run this way, and only
    /// this way: the plugin finds `{"operator": {"login": ...}}` in its args, which no other caller can
    /// set, and the audit row records who posted it.
    pub fn invoke_operator(&self, plugin: &str, action: &str, args: Value, session: &str, login: &str) -> Value {
        self.invoke_by(plugin, action, args, session, Some(login))
    }

    fn invoke_by(&self, plugin: &str, action: &str, mut args: Value, session: &str, operator: Option<&str>) -> Value {
        let l = self.loaded();
        let now = now_ms();
        let refuse = |code: &str, message: String| json!({"ok": false, "error": {"code": code, "message": message}});
        let Some(entry) = l.plugins.iter().find(|e| e.manifest.name == plugin) else {
            return refuse("not_enabled", format!(
                "plugin {plugin:?} is not enabled in the active profile. Fix: add it to [plugins] enable and set its switch."
            ));
        };
        let Some(act) = entry.manifest.actions.iter().find(|a| a.name == action) else {
            return refuse("capability_denied", format!(
                "plugin {plugin:?} does not declare the action {action:?}. Fix: add [actions.{action}] to its plugin.toml. \
                 Declared: {}.",
                entry.manifest.actions.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")
            ));
        };
        match (operator, act.operator) {
            (None, true) => {
                return refuse(
                    "capability_denied",
                    format!(
                    "{plugin}.{action} is an operator action: it runs only when the operator posts it from the console \
                     page. Fix: ask the operator to use the console."
                ),
                )
            }
            (Some(_), false) => {
                return refuse(
                    "capability_denied",
                    format!(
                    "{plugin}.{action} is not marked operator = true, so it cannot be posted from the console. Fix: \
                     add operator = true to [actions.{action}] if the operator should run it from a page."
                ),
                )
            }
            // For an app, `args.operator` means "the operator posted this"; only the core says so.
            (None, false) if entry.manifest.has_kind("app") && args.get("operator").is_some() => {
                return refuse(
                    "capability_denied",
                    format!(
                        "args.operator is set only by the core, for an action the operator posted from the console. \
                     Fix: drop the operator key from the arguments of {plugin}.{action}."
                    ),
                )
            }
            _ => {}
        }
        if let Some(login) = operator {
            if args.is_null() {
                args = json!({});
            }
            let Some(obj) = args.as_object_mut() else {
                return refuse("bad_args", format!("the arguments posted to {plugin}.{action} must be an object."));
            };
            obj.insert("operator".into(), json!({"login": login}));
        }
        let mut row = NewAudit {
            ts_ms: now,
            session: session.into(),
            event: "invoke".into(),
            tool: format!("{plugin}.{action}"),
            plugin: plugin.into(),
            input_hash: sha256_hex(args.to_string().as_bytes()),
            decision: "allow".into(),
            detail: operator
                .map(|login| json!({"posted_by": "operator", "login": login, "via": "console"}).to_string())
                .unwrap_or_default(),
            ..NewAudit::default()
        };
        if let Some(name) = &act.grant {
            row.grant = name.clone();
            match grants::active(&*self.store, name, session, now) {
                Ok(Some(_)) => row.decision = "granted".into(),
                found => {
                    let id = grants::request(
                        &*self.store,
                        name,
                        session,
                        &format!("{plugin}.{action}"),
                        &act.description,
                        now,
                    )
                    .map(|g| g.id)
                    .unwrap_or_default();
                    row.decision = if found.is_ok() { "ask" } else { "deny" }.into();
                    let seq = self.store.audit_append(&row).ok().map(|r| r.seq);
                    return json!({"ok": false, "decision": row.decision, "grant": name, "request": id, "audit_seq": seq,
                        "reason": format!("{plugin}.{action} needs the grant {name:?}, which only the operator can issue: \
                                           they run `rita grant approve {id}` in their own terminal.")});
                }
            }
        }
        let inv = rita_sdk::Invoke {
            v: rita_sdk::PROTOCOL,
            id: format!("i{}", self.next_id.fetch_add(1, Ordering::Relaxed)),
            invoke: action.into(),
            args,
            session: session.into(),
        };
        let started = Instant::now();
        let result = host::invoke(entry, &inv, act.deadline_ms, &self.ctx(&l));
        let us = started.elapsed().as_micros() as u64;
        self.usage.lock().unwrap_or_else(|p| p.into_inner()).push((
            plugin.into(),
            us,
            matches!(result, Err(host::Failure::Timeout)),
            matches!(result, Err(ref f) if *f != host::Failure::Timeout),
        ));
        row.detail = match operator {
            Some(login) => json!({"us": us, "posted_by": "operator", "login": login, "via": "console"}),
            None => json!({"us": us}),
        }
        .to_string();
        if let Err(f) = &result {
            row.decision = "error".into();
            row.reason = f.to_string();
        }
        // The record comes first: a result that cannot be audited is not returned.
        let seq = match self.store.audit_append(&row) {
            Ok(r) => r.seq,
            Err(e) => {
                return refuse(
                    "audit_unavailable",
                    format!("the audit record cannot be written ({e}); the result is withheld."),
                )
            }
        };
        match result {
            Ok(value) => json!({"ok": true, "result": value, "audit_seq": seq, "decision": row.decision}),
            Err(f) => {
                json!({"ok": false, "audit_seq": seq, "error": {"code": "plugin_failed", "message": format!("{plugin}.{action} {f}")}})
            }
        }
    }

    /// Write the per-plugin timings gathered since the last flush. Called after the reply is sent,
    /// so metering never sits on the prompt path.
    pub fn flush(&self) {
        let pending = std::mem::take(&mut *self.usage.lock().unwrap_or_else(|p| p.into_inner()));
        let day = crate::util::day(now_ms());
        for (plugin, us, timeout, error) in pending {
            let _ = self.store.usage_add(&plugin, &day, us, timeout, error);
        }
    }

    /// What is loaded, what it blocks and what it costs.
    pub fn inspect(&self) -> Value {
        self.flush();
        let l = self.loaded();
        let now = now_ms();
        let mut usage: BTreeMap<String, (u64, u64, u64, u64, u64)> = BTreeMap::new();
        for u in self.store.usage_list().unwrap_or_default() {
            let e = usage.entry(u.plugin).or_default();
            *e = (e.0 + u.calls, e.1 + u.wall_us_total, e.2.max(u.wall_us_max), e.3 + u.timeouts, e.4 + u.errors);
        }
        let plugins: Vec<Value> = l
            .plugins
            .iter()
            .map(|e| {
                let m = &e.manifest;
                let u = usage.get(&m.name).copied().unwrap_or_default();
                json!({
                    "name": m.name, "version": m.version, "kinds": m.kinds, "tier": m.tier.as_str(),
                    "switch": e.switch.as_str(), "required": e.required,
                    "state": e.is_missing().map(|w| format!("not loaded: {w}")).unwrap_or_else(|| "loaded".into()),
                    "events": m.events.iter().map(|e| e.as_str()).collect::<Vec<_>>(),
                    "deadline_ms": m.deadline_ms,
                    "actions": m.actions.iter().map(|a| json!({"name": a.name, "grant": a.grant, "writes": a.writes, "deadline_ms": a.deadline_ms,
                                                          "operator": a.operator, "confirm": a.confirm})).collect::<Vec<_>>(),
                    "console": {"nav": m.console_nav.iter().map(|n| json!({"path": n.path, "label": n.label, "order": n.order})).collect::<Vec<_>>(),
                                "links": m.console_links.iter().map(|k| json!({"url": k.url, "label": k.label})).collect::<Vec<_>>()},
                    "capabilities": {"secrets": m.secrets, "network": m.network, "writes": m.writes, "store": m.store, "meter": m.meter},
                    "declared": {"context_tokens": m.context_tokens, "model_calls": m.model_calls},
                    "measured": {"calls": u.0, "wall_ms_avg": if u.0 > 0 { u.1 as f64 / u.0 as f64 / 1000.0 } else { 0.0 },
                                 "wall_ms_max": u.2 as f64 / 1000.0, "timeouts": u.3, "errors": u.4,
                                 "over_deadline": u.2 / 1000 > m.deadline_ms},
                })
            })
            .collect();
        let mut fired: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
        let recent = self.store.audit_query(&AuditQuery { limit: 20_000, newest: true, ..AuditQuery::default() });
        for r in recent.unwrap_or_default().iter().filter(|r| !r.body.rule.is_empty()) {
            *fired.entry(r.body.rule.clone()).or_default().entry(r.body.decision.clone()).or_default() += 1;
        }
        let rules: Vec<Value> = l
            .policy
            .rules()
            .iter()
            .map(|r| {
                json!({"id": r.id, "layer": r.layer.as_str(), "source": r.source, "event": r.event.as_str(),
                       "grant": r.grant, "hash": r.hash, "fired": fired.get(&r.id)})
            })
            .collect();
        let mut layers = Vec::new();
        for layer in [Layer::Core, Layer::Profile, Layer::Plugin, Layer::ControlPlane] {
            let hashes: Vec<&str> =
                l.policy.rules().iter().filter(|r| r.layer == layer).map(|r| r.hash.as_str()).collect();
            layers.push(json!({"layer": layer.as_str(), "rules": hashes.len(), "hash": sha256_hex(hashes.join(",").as_bytes())[..16]}));
        }
        let budget = l.profile.as_ref().and_then(Profile::budget_usd_per_day);
        json!({
            "profile": l.profile.as_ref().map(|p| json!({
                "name": p.name, "chain": p.chain, "description": p.description,
                "switches": p.switches.iter().map(|(k, v)| (k.clone(), json!(v.as_str()))).collect::<Map<_, _>>(),
                "required": p.required, "dials": toml_to_json(&p.dials), "aliases": p.aliases,
                "config": p.config.iter().map(|(k, t)| (k.clone(), toml_to_json(t))).collect::<Map<_, _>>(),
            })),
            "error": l.error,
            "held": self.held.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|h| h.1.clone()),
            "pending": self.kv(PENDING).unwrap_or(None).and_then(|t| serde_json::from_str::<Value>(&t).ok()),
            "kept": l.kept,
            "rehashed": self.read::<Value>(REHASHED).unwrap_or(None),
            "alerts": l.alerts,
            "layers": layers,
            "rules": rules,
            "plugins": plugins,
            "off": l.off,
            "fired": fired,
            "context_tokens": l.plugins.iter().map(|e| e.manifest.context_tokens).sum::<u64>(),
            "spend": {"today_usd": self.store.meter_spend_since(crate::util::day_start(now)).ok(), "budget_usd_per_day": budget},
            "store": self.store.backend(),
            "via": self.opts.via,
        })
    }
}

impl Engine {
    /// Stop every plugin process. The engine keeps answering with core policy only.
    pub fn shutdown(&self) {
        let core_only = Loaded {
            profile: None,
            policy: Policy::core(),
            core_shadow: Policy::default(),
            plugins: Vec::new(),
            off: Vec::new(),
            alerts: Vec::new(),
            error: Some("the daemon is shutting down".into()),
            kept: false,
            watch: Vec::new(),
        };
        *self.loaded.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(core_only);
    }
}
