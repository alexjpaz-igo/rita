//! `rita claude-code restart`: restart background Claude Code sessions, the calling one included.
//!
//! `claude respawn <id>` brings a background session back with its name, conversation and Remote
//! Control, on the current Claude binary, and re-runs its SessionStart hooks, so new rules, skills,
//! plugins and MCP servers load. It refuses to run inside the session it restarts, which it tells from
//! `CLAUDE_JOB_DIR`. So this checks the ids against `claude agents --json`, then hands them to a
//! detached `sh` in its own process group, with every `CLAUDE*` variable removed: it waits `--delay`
//! seconds (so the reply that ran it gets out first) and runs `claude respawn` for each, the calling
//! session last. Each result is a line in `<state>/claude-code/restart.log`.
//!
//! Interactive sessions run in a terminal and cannot be respawned; `--all` counts them and says how.
//! The claude CLI is `$CLAUDE_BIN`, else `claude` on PATH.

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

pub const DELAY_DEFAULT: u64 = 15;
pub const DELAY_MAX: u64 = 600;

/// Waits, then respawns each id in turn and logs the result. `$1` delay, `$2` claude, then the ids.
const CHILD: &str = r#"trap '' HUP
stamp() { date -u +%Y-%m-%dT%H:%M:%SZ; }
d=$1; c=$2; shift 2
echo "$(stamp) restart in ${d}s: $*"
sleep "$d"
for id in "$@"; do
  out=$("$c" respawn "$id" 2>&1); rc=$?
  echo "$(stamp) claude respawn $id exited $rc: $out"
done
"#;

#[derive(Debug)]
pub struct Session {
    pub id: String,
    pub name: String,
}

#[derive(Debug)]
pub struct Plan {
    /// In the order they are respawned: the calling session, if it is one, last.
    pub targets: Vec<Session>,
    /// Interactive sessions left alone (counted for `--all`).
    pub interactive: usize,
}

/// A background session's short id: 6 to 16 lowercase hex digits, and nothing a shell would read.
pub fn is_id(s: &str) -> bool {
    (6..=16).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The calling background session's id, from `CLAUDE_JOB_DIR` (`.../jobs/<id>`).
pub fn own_id(job_dir: Option<&str>) -> Option<String> {
    let id = Path::new(job_dir?.trim_end_matches('/')).file_name()?.to_string_lossy().into_owned();
    is_id(&id).then_some(id)
}

/// `claude agents --json`: every session on this machine.
pub fn sessions(claude: &str) -> Result<Vec<Value>, String> {
    let out = Command::new(claude).args(["agents", "--json"]).stdin(Stdio::null()).output()
        .map_err(|e| format!("could not run `{claude} agents --json`: {e}. Fix: put claude on PATH, or set CLAUDE_BIN"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("`{claude} agents --json` exited {}: {}", out.status, err.trim()));
    }
    match serde_json::from_slice::<Value>(&out.stdout) {
        Ok(Value::Array(a)) => Ok(a),
        _ => Err(format!("`{claude} agents --json` did not print a JSON list")),
    }
}

/// Which sessions to restart. `own` is the calling session (from `CLAUDE_JOB_DIR`); `interactive_here`
/// is true inside an interactive session (`CLAUDECODE` set, no job dir).
pub fn plan(listed: &[Value], ids: &[String], all: bool, own: Option<&str>, interactive_here: bool) -> Result<Plan, String> {
    let bg: Vec<Session> = listed.iter()
        .filter(|a| a["kind"] == "background")
        .filter_map(|a| {
            let id = a["id"].as_str().filter(|i| is_id(i))?;
            Some(Session { id: id.into(), name: a["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(id).into() })
        })
        .collect();
    let interactive = listed.iter().filter(|a| a["kind"] != "background").count();
    let mut targets: Vec<Session> = if all {
        if bg.is_empty() {
            return Err("no background session is running on this machine".into());
        }
        bg
    } else {
        let wanted: Vec<String> = if !ids.is_empty() {
            ids.to_vec()
        } else if let Some(o) = own {
            vec![o.to_string()]
        } else if interactive_here {
            return Err("this is an interactive session, which respawn cannot restart. Fix: /exit, then `claude --continue`".into());
        } else {
            return Err("not inside a background Claude session. Fix: name the session ids (`claude agents`), or --all".into());
        };
        let mut out = Vec::new();
        for w in wanted {
            if !is_id(&w) {
                return Err(format!("{w:?} is not a background session's short id (see `claude agents`)"));
            }
            match bg.iter().find(|s| s.id == w) {
                Some(s) if !out.iter().any(|o: &Session| o.id == s.id) => out.push(Session { id: s.id.clone(), name: s.name.clone() }),
                Some(_) => {}
                None => return Err(format!("no background session {w} is running on this machine (see `claude agents`)")),
            }
        }
        out
    };
    // The calling session last: respawning it ends this turn, so the others go first.
    if let Some(o) = own {
        if let Some(i) = targets.iter().position(|s| s.id == o) {
            let me = targets.remove(i);
            targets.push(me);
        }
    }
    Ok(Plan { targets, interactive: if all { interactive } else { 0 } })
}

/// Start the detached child that restarts `plan`'s sessions after `delay` seconds. `env` is the
/// environment to start from; every `CLAUDE*` variable is left out of it.
pub fn spawn(claude: &str, plan: &Plan, delay: u64, log: &Path, env: impl IntoIterator<Item = (String, String)>) -> Result<(), String> {
    if let Some(d) = log.parent() {
        fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let f = fs::OpenOptions::new().create(true).append(true).open(log).map_err(|e| format!("{}: {e}", log.display()))?;
    let f2 = f.try_clone().map_err(|e| format!("{}: {e}", log.display()))?;
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(CHILD).arg("rita-restart").arg(delay.to_string()).arg(claude)
        .args(plan.targets.iter().map(|s| s.id.as_str()))
        .env_clear()
        .envs(env.into_iter().filter(|(k, _)| !k.starts_with("CLAUDE")))
        .stdin(Stdio::null()).stdout(f).stderr(f2);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0); // out of the session's process group, so stopping the session does not stop it
    }
    cmd.spawn().map(|_| ()).map_err(|e| format!("could not start the restart: {e}"))
}

/// What `run` prints, before (dry) or after starting the child.
pub fn describe(plan: &Plan, own: Option<&str>, delay: u64, log: &Path, dry: bool) -> Vec<String> {
    let names: Vec<String> = plan.targets.iter()
        .map(|s| format!("{} ({}){}", s.name, s.id, if own == Some(s.id.as_str()) { ", this session" } else { "" }))
        .collect();
    let mut out = vec![format!("{} {} session(s) in {delay}s: {}", if dry { "would restart" } else { "restarting" },
                               plan.targets.len(), names.join(", "))];
    if !dry {
        out.push("each comes back with its name, conversation and Remote Control".into());
    }
    if plan.interactive > 0 {
        out.push(format!("left alone: {} interactive session(s); restart each in its terminal (/exit, then `claude --continue`)",
                         plan.interactive));
    }
    out.push(format!("log: {}", log.display()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn listed() -> Vec<Value> {
        vec![
            json!({"kind": "interactive", "name": "notes", "status": "idle"}),
            json!({"kind": "background", "id": "a9099620", "name": "watcher"}),
            json!({"kind": "background", "id": "1df3252c", "name": "me"}),
            json!({"kind": "background", "id": "bad id; rm", "name": "weird"}),
            json!({"kind": "background", "id": "0f44c7a3", "name": ""}),
        ]
    }
    fn ids(p: &Plan) -> Vec<&str> {
        p.targets.iter().map(|s| s.id.as_str()).collect()
    }

    #[test]
    fn own_id_comes_from_the_job_dir() {
        assert_eq!(own_id(Some("/Users/x/.claude/jobs/1df3252c/")).as_deref(), Some("1df3252c"));
        assert_eq!(own_id(Some("/tmp/not-a-job")), None);
        assert_eq!(own_id(None), None);
    }

    #[test]
    fn ids_are_short_hex_only() {
        assert!(is_id("1df3252c"));
        for bad in ["", "abc", "1DF3252C", "1df3252c; rm", "../1df3252c", "0123456789abcdef0"] {
            assert!(!is_id(bad), "{bad}");
        }
    }

    #[test]
    fn no_ids_means_the_calling_session() {
        let p = plan(&listed(), &[], false, Some("1df3252c"), false).unwrap();
        assert_eq!(ids(&p), ["1df3252c"]);
    }

    #[test]
    fn all_takes_every_listed_background_session_and_the_caller_last() {
        let p = plan(&listed(), &[], true, Some("1df3252c"), false).unwrap();
        assert_eq!(ids(&p), ["a9099620", "0f44c7a3", "1df3252c"]); // the id a shell would read is skipped
        assert_eq!(p.interactive, 1);
        assert_eq!(p.targets[1].name, "0f44c7a3"); // no name: the id stands in
    }

    #[test]
    fn named_ids_must_be_listed_background_sessions() {
        let p = plan(&listed(), &["1df3252c".into(), "a9099620".into(), "a9099620".into()], false, Some("1df3252c"), false).unwrap();
        assert_eq!(ids(&p), ["a9099620", "1df3252c"]);
        let e = plan(&listed(), &["deadbeef".into()], false, None, false).unwrap_err();
        assert!(e.contains("no background session deadbeef"), "{e}");
        let e = plan(&listed(), &["x; rm -rf /".into()], false, None, false).unwrap_err();
        assert!(e.contains("not a background session's short id"), "{e}");
    }

    #[test]
    fn interactive_and_outside_say_what_to_do() {
        assert!(plan(&listed(), &[], false, None, true).unwrap_err().contains("claude --continue"));
        assert!(plan(&listed(), &[], false, None, false).unwrap_err().contains("--all"));
        assert!(plan(&[], &[], true, None, false).unwrap_err().contains("no background session"));
    }

    #[cfg(unix)]
    #[test]
    fn the_child_respawns_each_without_the_session_env() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("rita-restart-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let calls = d.join("calls");
        let fake = d.join("claude");
        fs::write(&fake, format!("#!/bin/sh\necho \"$* job=${{CLAUDE_JOB_DIR:-none}} code=${{CLAUDECODE:-none}}\" >> {}\necho restarted $2\n",
                                 calls.display())).unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let p = plan(&listed(), &["a9099620".into(), "1df3252c".into()], false, Some("1df3252c"), false).unwrap();
        let log: PathBuf = d.join("state/restart.log");
        let env = vec![("PATH".to_string(), std::env::var("PATH").unwrap_or_default()),
                       ("CLAUDE_JOB_DIR".to_string(), "/j/1df3252c".to_string()),
                       ("CLAUDECODE".to_string(), "1".to_string())];
        spawn(fake.to_str().unwrap(), &p, 0, &log, env).unwrap();
        let mut got = String::new();
        for _ in 0..200 {
            got = fs::read_to_string(&log).unwrap_or_default();
            if got.matches("exited").count() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(got.contains("claude respawn a9099620 exited 0: restarted a9099620"), "{got}");
        assert!(got.contains("claude respawn 1df3252c exited 0"), "{got}");
        assert_eq!(fs::read_to_string(&calls).unwrap(),
                   "respawn a9099620 job=none code=none\nrespawn 1df3252c job=none code=none\n");
        let _ = fs::remove_dir_all(&d);
    }
}
