//! The resident daemon: one engine, one Unix socket, one JSON object per line each way.
//!
//! Requests: `event` and `turn_end` (through the session tracker, `sessions.rs`), `explain`, `inspect`, `invoke`, `grant`, `agent`, `ping`, `reload`, `shutdown`.
//! The daemon also owns the headless agent supervisor (`runner.rs`) and, with `[console] enabled`,
//! the console (`console_host.rs`).
//! The socket is mode 0600 and never leaves the machine.

use crate::app;
use crate::runner::Supervisor;
use crate::sessions::{self, Tracker};
use rita_core::{Engine, Home};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::time::Duration;

pub fn ping(home: &Home) -> Option<Value> {
    app::ask_daemon(home, &json!({"op": "ping"}), Duration::from_secs(2)).filter(|v| v["ok"] == true)
}

/// Run the daemon in this process until it is told to shut down.
pub fn serve(home: Home) -> Result<(), String> {
    if ping(&home).is_some() {
        return Err("a daemon is already running on this socket.".into());
    }
    std::fs::create_dir_all(&home.state).map_err(|e| format!("{}: {e}", home.state.display()))?;
    // One daemon per state directory: the lock outlives a stale socket file.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.state.join("daemon.lock"))
        .map_err(|e| e.to_string())?;
    if lock.try_lock().is_err() {
        return Err("another daemon is starting on this state directory.".into());
    }
    let socket = home.socket();
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).map_err(|e| format!("{}: {e}", socket.display()))?;
    let _ = std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600));
    let engine = Arc::new(app::engine(home.clone(), true, "daemon")?);
    let loaded = engine.loaded();
    eprintln!(
        "rita daemon: pid {} on {} (profile: {}, plugins: {})",
        std::process::id(),
        socket.display(),
        loaded.profile.as_ref().map(|p| p.name.as_str()).unwrap_or("none"),
        loaded.plugins.len()
    );
    if let Some(e) = &loaded.error {
        eprintln!("rita daemon: the profile is invalid, tool calls will be denied: {e}");
    }
    // `[console] enabled = true`: the console lives and dies with this process.
    crate::console_host::start_in_daemon(&home);
    let tracker = Arc::new(Tracker::daemon());
    {
        // Sessions an earlier daemon left open end now; then sweep for idle and exited agents.
        let (engine, tracker) = (engine.clone(), tracker.clone());
        std::thread::spawn(move || {
            tracker.startup(&engine);
            loop {
                std::thread::sleep(sessions::sweep_every(&engine));
                engine.reload_if_changed();
                tracker.sweep(&engine);
                engine.flush();
            }
        });
    }
    crate::commands::channel::watch(engine.clone());
    let agents = Supervisor::start(engine.clone(), tracker.clone());
    for stream in listener.incoming().flatten() {
        let (engine, tracker) = (engine.clone(), tracker.clone());
        let socket = socket.clone();
        let agents = agents.clone();
        std::thread::spawn(move || connection(stream, &engine, &tracker, &agents, &socket));
    }
    Ok(())
}

fn connection(
    stream: UnixStream,
    engine: &Engine,
    tracker: &Tracker,
    agents: &Arc<Supervisor>,
    socket: &std::path::Path,
) {
    let Ok(mut writer) = stream.try_clone() else { return };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        let request: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let op = request["op"].as_str().unwrap_or_default().to_string();
        let reply = handle(&op, &request, engine, tracker, agents);
        if writeln!(writer, "{reply}").and_then(|_| writer.flush()).is_err() {
            return;
        }
        // Metering is written after the reply has left, off the prompt path.
        engine.flush();
        if op == "shutdown" {
            engine.shutdown();
            let _ = std::fs::remove_file(socket);
            std::process::exit(0);
        }
    }
}

fn handle(op: &str, request: &Value, engine: &Engine, tracker: &Tracker, agents: &Arc<Supervisor>) -> Value {
    match op {
        "event" => match serde_json::from_value(request["request"].clone()) {
            Ok(req) => json!({"ok": true, "outcome": tracker.handle(engine, req)}),
            Err(e) => json!({"ok": false, "error": format!("not a protocol v1 request: {e}")}),
        },
        "turn_end" => {
            json!({"ok": true, "turn_end": tracker.turn_end(engine, request["session"].as_str().unwrap_or_default())})
        }
        "explain" => match serde_json::from_value(request["request"].clone()) {
            Ok(req) => json!({"ok": true, "explain": engine.explain(req)}),
            Err(e) => json!({"ok": false, "error": format!("not a protocol v1 request: {e}")}),
        },
        "inspect" => {
            engine.reload_if_changed();
            json!({"ok": true, "inspect": engine.inspect()})
        }
        "invoke" => {
            let (plugin, action) =
                (request["plugin"].as_str().unwrap_or_default(), request["action"].as_str().unwrap_or_default());
            let (args, session) = (request["args"].clone(), request["session"].as_str().unwrap_or_default());
            match request.get("operator") {
                None => json!({"ok": true, "invoke": engine.invoke(plugin, action, args, session)}),
                // An operator post from the console: it carries the operator token, as every write does.
                Some(op) => match rita_core::operator::verify(request["token"].as_str()) {
                    Ok(()) => json!({"ok": true, "invoke": engine.invoke_operator(
                        plugin, action, args, session, op["login"].as_str().unwrap_or("operator"))}),
                    Err(e) => json!({"ok": false, "error": e}),
                },
            }
        }
        "policy" => match crate::commands::policy::decide_request(&*engine.store, request) {
            Ok(v) => {
                engine.reload();
                json!({"ok": true, "change": v})
            }
            Err(e) => json!({"ok": false, "error": e}),
        },
        "grant" => match app::grant_write(&*engine.store, &engine.home, request) {
            Ok(v) => json!({"ok": true, "grant": v}),
            Err(e) => json!({"ok": false, "error": e}),
        },
        "agent" => agents.handle(request),
        "ping" => {
            json!({"ok": true, "pid": std::process::id(), "version": env!("CARGO_PKG_VERSION"), "build": env!("RITA_VERSION"),
                         "profile": engine.loaded().profile.as_ref().map(|p| p.name.clone()),
                         "console": crate::console_host::state()})
        }
        "reload" => {
            engine.reload();
            json!({"ok": true, "error": engine.loaded().error})
        }
        "shutdown" => json!({"ok": true}),
        other => json!({"ok": false, "error": format!("unknown op {other:?}")}),
    }
}
