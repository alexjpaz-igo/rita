//! Microbenchmarks for the hot path: policy evaluation, one audit write, plugin dispatch.
//!
//! `cargo bench -p rita-core` prints one JSON object (microseconds per operation). Each number is
//! the best of several batches, which is the stable statistic on a shared machine: noise only ever
//! adds time. `tests/perf/run.py` runs this and compares it with the committed baseline.

use rita_core::host::Builtin;
use rita_core::policy::{self, Layer, Policy};
use rita_core::{Engine, Home, Options};
use rita_sdk::{EventKind, Handlers, Reply, Request};
use rita_store::sqlite::SqliteStore;
use rita_store::{NewAudit, Store};
use serde_json::json;
use std::hint::black_box;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

/// Best batch mean, in microseconds per call.
fn best(batches: usize, per_batch: usize, mut f: impl FnMut()) -> f64 {
    (0..per_batch.min(50)).for_each(|_| f());
    let mut best = f64::MAX;
    for _ in 0..batches {
        let started = Instant::now();
        (0..per_batch).for_each(|_| f());
        best = best.min(started.elapsed().as_secs_f64() * 1e6 / per_batch as f64);
    }
    (best * 1000.0).round() / 1000.0
}

fn bash(cmd: &str) -> Request {
    Request::new(
        EventKind::PreTool,
        "bench",
        json!({"tool_name": "Bash", "tool_input": {"command": cmd}, "cwd": "/work"}),
    )
}

/// The core layer plus 200 rules spread over the three lower layers. None of them matches.
fn big_policy() -> Policy {
    let mut p = Policy::core();
    for (layer, name) in [(Layer::Profile, "profile"), (Layer::Plugin, "plugin"), (Layer::ControlPlane, "control")] {
        let rules: Vec<_> = (0..67)
            .map(|i| {
                json!({"id": format!("{name}-{i}"), "tool": "^Bash$", "field": "command", "decision": "deny",
                       "pattern": format!("\\bforbidden-{name}-{i}\\b\\s+--now"), "reason": "bench"})
            })
            .collect();
        p.add(policy::parse(&json!({"rules": rules}).to_string(), layer, name).expect("valid rules"))
            .expect("distinct ids");
    }
    p
}

fn engine(dir: &Path, builtins: Vec<Builtin>, profile: &str) -> Engine {
    let store = Arc::new(SqliteStore::open(&dir.join("state/rita.db")).expect("store"));
    Engine::new(
        Home::at(dir),
        store,
        builtins,
        Options { profile: Some(profile.into()), external: true, via: "daemon", never_block: false },
    )
}

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn main() {
    let dir = std::env::temp_dir().join(format!("rita-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let mut out = serde_json::Map::new();

    // 0. A fixed piece of CPU work, so numbers from different machines can be compared.
    let block = vec![7u8; 64 * 1024];
    out.insert(
        "calibration_us".into(),
        json!(best(7, 200, || {
            black_box(rita_core::util::sha256_hex(black_box(&block)));
        })),
    );

    // 1. Policy evaluation: 204 rules, four layers, a typical command.
    let policy = big_policy();
    let req = bash("cargo test --workspace -- --nocapture && git status --short");
    out.insert(
        "policy_eval_us".into(),
        json!(best(7, 2000, || {
            black_box(policy.evaluate(black_box(&req)));
        })),
    );
    out.insert("policy_rules".into(), json!(policy.rules().len()));

    // 2. One audit row, hash-chained, on disk.
    let store = SqliteStore::open(&dir.join("audit/rita.db")).expect("store");
    let row = NewAudit {
        ts_ms: 1,
        session: "bench".into(),
        event: "pre_tool".into(),
        tool: "Bash".into(),
        decision: "allow".into(),
        input_hash: "0".repeat(64),
        detail: "{\"us\":100,\"via\":\"daemon\"}".into(),
        ..Default::default()
    };
    out.insert(
        "audit_write_us".into(),
        json!(best(7, 500, || {
            black_box(store.audit_append(&row).expect("append"));
        })),
    );

    // 3. The whole core loop for one event (policy, grants, audit), with no plugin.
    let core = engine(&dir.join("core"), Vec::new(), "none");
    let handle_core = best(7, 500, || {
        black_box(core.handle(req.clone()));
    });
    out.insert("handle_core_us".into(), json!(handle_core));

    // 4. The same with one built-in guard subscribed: the difference is built-in dispatch.
    let mut guard = Handlers::new("bench-guard");
    guard.on(
        EventKind::PreTool,
        |req, _| if req.command().contains("never-there") { Reply::deny("no") } else { Reply::none() },
    );
    let manifest = "[plugin]\nname = \"bench-guard\"\nkinds = [\"guard\"]\nprotocol = 1\n[run]\ntier = \"builtin\"\n[capabilities]\nevents = [\"pre_tool\"]\n";
    let home = dir.join("builtin");
    write(
        &home,
        "profiles/bench/profile.toml",
        "[profile]\nname = \"bench\"\n[plugins]\nenable = [\"bench-guard\"]\n[switches]\nbench-guard = \"enforce\"\n",
    );
    let with_builtin = engine(&home, vec![Builtin { manifest, plugin: Arc::new(guard) }], "bench");
    let handle_builtin = best(7, 500, || {
        black_box(with_builtin.handle(req.clone()));
    });
    out.insert("handle_builtin_plugin_us".into(), json!(handle_builtin));
    out.insert(
        "dispatch_builtin_us".into(),
        json!(((handle_builtin - handle_core).max(0.0) * 1000.0).round() / 1000.0),
    );

    // 5. One warm plugin (a resident Python process) answering a prompt: the round trip over stdio.
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/python");
    if sdk.is_dir() && std::process::Command::new("python3").arg("--version").output().is_ok() {
        std::env::set_var("RITA_SDK_PATH", &sdk);
        let home = dir.join("warm");
        write(&home, "profiles/bench/profile.toml", "[profile]\nname = \"bench\"\n[plugins]\nenable = [\"bench-router\"]\n[switches]\nbench-router = \"enforce\"\n");
        write(&home, "plugins/bench-router/plugin.toml",
            "[plugin]\nname = \"bench-router\"\nkinds = [\"router\"]\nprotocol = 1\n[run]\ntier = \"warm\"\ncommand = [\"python3\", \"main.py\"]\ndeadline_ms = 300\n[capabilities]\nevents = [\"prompt\"]\n");
        write(&home, "plugins/bench-router/main.py",
            "import rita_sdk as rita\n\n@rita.on(\"prompt\")\ndef decide(event):\n    return rita.route(\"fast\", kind=\"build\", reason=\"bench\", confidence=0.5, layer=\"rule\", ms=0.1)\n\nrita.run()\n");
        let warm = engine(&home, Vec::new(), "bench");
        let prompt = Request::new(EventKind::Prompt, "bench", json!({"prompt": "rename this variable"}));
        let first = warm.handle(prompt.clone());
        if first.route.is_some() {
            let handle_warm = best(7, 300, || {
                black_box(warm.handle(prompt.clone()));
            });
            out.insert("handle_warm_plugin_us".into(), json!(handle_warm));
            out.insert(
                "dispatch_warm_us".into(),
                json!(((handle_warm - handle_core).max(0.0) * 1000.0).round() / 1000.0),
            );
        } else {
            eprintln!("micro: the warm plugin did not answer; warm dispatch not measured");
        }
        warm.shutdown();
    }

    let _ = std::fs::remove_dir_all(&dir);
    println!("{}", serde_json::Value::Object(out));
}
