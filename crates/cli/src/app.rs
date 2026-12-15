//! What the subcommands share: opening the store, building the engine, and talking to the daemon.

use rita_core::grants::{self, Scope};
use rita_core::{operator, Builtin, Engine, Home, Options};
use rita_store::sqlite::SqliteStore;
use rita_store::Store;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

pub fn home() -> Home {
    Home::from_env()
}

pub fn open_store(home: &Home) -> Result<Arc<dyn Store>, String> {
    use std::os::unix::fs::PermissionsExt;
    let store = SqliteStore::open(&home.db()).map_err(|e| format!("{}: {e}", home.db().display()))?;
    // The state directory holds the audit record and the receipt key: the owner only.
    let _ = std::fs::set_permissions(&home.state, std::fs::Permissions::from_mode(0o700));
    Ok(Arc::new(store))
}

pub fn builtins() -> Vec<Builtin> {
    rita_builtins::plugins().into_iter().map(|b| Builtin { manifest: b.manifest, plugin: b.plugin }).collect()
}

/// An engine in this process. `external` is true only for the daemon and for tests of one plugin.
pub fn engine(home: Home, external: bool, via: &'static str) -> Result<Engine, String> {
    if let Some((name, file, base)) = crate::commands::profile::ensure_active(&home) {
        eprintln!("rita: profile {name:?} was not found, so rita created {} from {base:?}. Fix: edit it, or add the directory that holds the real one to `profile_path` in config.toml.", file.display());
    }
    let store = open_store(&home)?;
    let mut engine =
        Engine::new(home, store, builtins(), Options { profile: None, external, via, never_block: never_block() });
    engine.asker = Some(Box::new(crate::commands::approvals::Modes));
    Ok(engine)
}

/// True when nothing this binary decides may block a prompt or a tool call: every release before
/// 1.0.0 ([`rita_core::never_blocks`]). A build with the `test-enforce` feature (the test suites',
/// never a release) blocks again when `RITA_TEST_ENFORCE=1`, so enforcement stays tested for 1.0.0.
pub fn never_block() -> bool {
    rita_core::never_blocks(rita_core::VERSION) && !test_enforce()
}

#[cfg(feature = "test-enforce")]
fn test_enforce() -> bool {
    std::env::var("RITA_TEST_ENFORCE").is_ok_and(|v| v == "1")
}

#[cfg(not(feature = "test-enforce"))]
fn test_enforce() -> bool {
    false
}

/// The model an alias (`fast`, or `alias:fast` as agent definitions write it) is bound to in the
/// profile's `[aliases]`. Plugins, routes and the price table speak in aliases; this is the one
/// place a concrete model id is looked up. Unbound is an error that says where to bind it.
pub fn bind_model(profile: Option<&rita_core::profile::Profile>, alias: &str) -> Result<String, String> {
    let name = alias.strip_prefix("alias:").unwrap_or(alias).trim();
    let bound = profile.and_then(|p| p.aliases.get(name)).map(|m| m.trim()).filter(|m| !m.is_empty());
    bound.map(str::to_string).ok_or_else(|| {
        let at = profile.map_or("no profile is active".to_string(), |p| format!("profile {:?}", p.name));
        format!("the model alias {name:?} is not bound ({at}). Fix: add {name} = \"<model id>\" under [aliases] in the profile.")
    })
}

/// Bind the route a prompt's outcome carries to a model: `route.model` and a context line when the
/// alias is bound, a context line naming the fix when it is not. A route stays a hint either way.
pub fn bind_route(engine: &Engine, out: &mut rita_sdk::Outcome) {
    let Some(route) = out.route.as_mut() else { return };
    let alias = route["route"].as_str().unwrap_or_default().to_string();
    match bind_model(engine.loaded().profile.as_ref(), &alias) {
        Ok(model) => {
            out.context.push(format!("rita model binding: route={alias} -> model={model} (profile [aliases])"));
            route["model"] = json!(model);
        }
        Err(e) => out.context.push(format!("rita model binding: route={alias}: {e}")),
    }
}

/// Send one request to the daemon and read its answer. `None` when no daemon answers.
pub fn ask_daemon(home: &Home, request: &Value, timeout: Duration) -> Option<Value> {
    let mut stream = UnixStream::connect(home.socket()).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
    writeln!(stream, "{request}").ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// Start the daemon in the background and return at once. Its output goes to `state/daemon.log`.
pub fn spawn_daemon(home: &Home) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    std::fs::create_dir_all(&home.state)?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(home.state.join("daemon.log"))?;
    std::process::Command::new(std::env::current_exe()?)
        .args(["up", "--foreground"])
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn()
        .map(|_| ())
}

/// A write to the grant store. The operator token is checked here, on the daemon's side of the
/// socket or in the operator's own process: a request without it changes nothing.
pub fn grant_write(store: &dyn Store, home: &Home, req: &Value) -> Result<Value, String> {
    operator::verify(req["token"].as_str())?;
    grant_apply(store, home, req, "operator", json!({"via": "token"}))
}

/// Apply a grant decision whose author is already established: the operator's token
/// ([`grant_write`]), an allow-listed operator's coded reply in a channel (`commands::channel`),
/// or the person's answer to Claude Code's prompt (`chat`, `commands::approvals`). An approval
/// counts only if the request's approval modes accept that author's mode. One path for both: same store write, same receipt, same audit row.
/// `extra` is added to the audit row's detail (the channel, the sender, the message id).
pub fn grant_apply(store: &dyn Store, home: &Home, req: &Value, by: &str, extra: Value) -> Result<Value, String> {
    let now = rita_core::util::now_ms();
    let id = req["id"].as_str().unwrap_or_default();
    let audit = |decision: &str, g: &rita_store::Grant| {
        let row = rita_store::NewAudit {
            ts_ms: now,
            session: g.session.clone().unwrap_or_default(),
            event: "grant".into(),
            decision: decision.into(),
            rule: g.rule.clone(),
            grant: g.name.clone(),
            reason: format!("grant {} by {by}", g.id),
            detail: {
                let mut detail = extra.clone();
                detail["expires_ms"] = json!(g.expires_ms);
                detail.to_string()
            },
            ..Default::default()
        };
        store.audit_append(&row).map_err(|e| format!("the audit record cannot be written ({e}); nothing was changed."))
    };
    match req["action"].as_str().unwrap_or_default() {
        "approve" => {
            crate::commands::approvals::check(store, id, by)?;
            let scope = match (req["for_ms"].as_i64(), req["session"].as_str()) {
                (Some(ms), _) => Some(Scope::For(ms)),
                (None, Some(s)) => Some(Scope::Session(s.to_string())),
                (None, None) => None,
            };
            let signer = rita_core::receipts::Signer::load_or_create(&home.receipt_key()).map_err(|e| e.to_string())?;
            let g = grants::approve(store, &signer, id, scope, by, now)?;
            audit("grant_approved", &g)?;
            Ok(json!(g))
        }
        "deny" => {
            let g = grants::deny(store, id, by, now)?;
            audit("grant_denied", &g)?;
            Ok(json!(g))
        }
        "revoke" => {
            let revoked = grants::revoke(store, id, by, now).map_err(|e| e.to_string())?;
            for g in &revoked {
                audit("grant_revoked", g)?;
            }
            Ok(json!(revoked))
        }
        other => Err(format!("unknown grant action {other:?}")),
    }
}

/// Print a table with aligned columns.
pub fn table(header: &[&str], rows: &[Vec<String>]) {
    let mut width: Vec<usize> = header.iter().map(|h| h.len()).collect();
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            width[i] = width[i].max(c.chars().count());
        }
    }
    let line = |cells: Vec<String>| {
        let padded: Vec<String> = cells.iter().enumerate().map(|(i, c)| format!("{c:<w$}", w = width[i])).collect();
        println!("{}", padded.join("  ").trim_end());
    };
    line(header.iter().map(|h| h.to_string()).collect());
    for r in rows {
        line(r.clone());
    }
}

pub fn fail(message: impl std::fmt::Display) -> i32 {
    eprintln!("rita: {message}");
    1
}

/// Run one declared action of an enabled plugin, through the daemon when it is up and in this
/// process otherwise. Returns the engine's answer (`ok`, `result` or `error`, `audit_seq`).
pub fn invoke(plugin: &str, action: &str, args: Value, session: &str) -> Result<Value, String> {
    let home = home();
    let request = json!({"op": "invoke", "plugin": plugin, "action": action, "args": args, "session": session});
    if let Some(reply) = ask_daemon(&home, &request, Duration::from_secs(3600)) {
        return Ok(reply["invoke"].clone());
    }
    let engine = engine(home, true, "cli")?;
    let v = engine.invoke(plugin, action, request["args"].clone(), session);
    engine.flush();
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(aliases: &[(&str, &str)]) -> rita_core::profile::Profile {
        rita_core::profile::Profile {
            name: "p".into(),
            aliases: aliases.iter().map(|(a, m)| (a.to_string(), m.to_string())).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn an_alias_binds_to_the_profiles_model_and_an_unbound_one_names_the_fix() {
        let p = profile(&[("fast", "model-small-1"), ("triage", " model-mid-2 "), ("deep", "")]);
        assert_eq!(bind_model(Some(&p), "fast").as_deref(), Ok("model-small-1"));
        // Agent definitions write `alias:<name>`.
        assert_eq!(bind_model(Some(&p), "alias:triage").as_deref(), Ok("model-mid-2"));
        // Seeded red: an empty binding, a missing one and no profile are all unbound, never a default.
        for (profile, alias) in [(Some(&p), "deep"), (Some(&p), "balanced"), (None, "fast")] {
            let e = bind_model(profile, alias).unwrap_err();
            assert!(e.contains("is not bound") && e.contains("Fix: add") && e.contains("[aliases]"), "{e}");
        }
    }
}
