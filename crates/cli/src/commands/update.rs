//! `rita update`: replace this installed rita with the latest release of its channel.
//!
//! An installed release is `<dir>/rita/rita-<target>/bin/rita` (stable) or
//! `<dir>/rita/rita-beta-<target>/bin/rita` (beta), beside `share/rita/install.sh`, as `install.sh`
//! lays it out. `update` runs that installer (download, sha256 check, unpack, relink) for the same
//! channel and directory, then, if a daemon was running, stops it and starts the new release's
//! daemon in its place, so the plugins that run only in the daemon are back before `update` returns.
//! Waiting for the next hook is not enough: a machine with no hooked agent session would keep
//! enforcing core policy only, with nothing to say so. A rita built from a checkout is not touched.
//!
//! The repository the releases come from is the one `install.sh` recorded in `<dir>/rita/source`
//! (`repo=owner/name`), so an install from a fork updates from that fork. `--repo` switches it; an
//! install with no record (older installers) uses the default, as the installer does.
//!
//! Nothing is replaced before the new release has been asked about the policy. The installer
//! unpacks it into a staging directory beside the install; the staged binary runs
//! `rita policy preflight` against this machine's profile, paths and store (read-only). If the
//! policy it would enforce only matches or tightens the one in force, it is moved into place. If
//! it would open a loosening that waits for the operator, or the profile would not load under it,
//! `update` says exactly what would change, removes the staged copy and exits non-zero with the
//! install untouched. `--accept-policy-change` (operator terminal only) installs anyway; it approves
//! nothing: the change still waits for `rita policy approve`.

use crate::app;
use crate::commands::policy::{preflight_code, preflight_text};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde_json::{json, Value};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub fn command() -> Command {
    Command::new("update")
        .about("Update this installed rita to the latest release of its channel (or another channel or version)")
        .arg(Arg::new("channel").long("channel").value_parser(["stable", "beta"]).help("Switch channel (default: the installed one)"))
        .arg(Arg::new("version").long("version").value_name("TAG").help("A release tag such as v0.3.0; overrides the channel"))
        .arg(Arg::new("repo").long("repo").value_name("OWNER/NAME").help("Install from this repository's releases, such as a fork (default: the one installed from)"))
        .arg(Arg::new("dry-run").long("dry-run").action(ArgAction::SetTrue).help("Say what would be installed, and change nothing"))
        .arg(
            Arg::new("accept-policy-change")
                .long("accept-policy-change")
                .action(ArgAction::SetTrue)
                .help("Install even when the new release would change the policy in force (operator terminal only; it approves nothing)"),
        )
}

/// The installer's directory, the installed channel and the bundled installer, when `exe` is a
/// release laid out by `install.sh`. Anything else is None, so nothing outside an install is
/// ever replaced.
pub fn installed(exe: &Path) -> Option<(PathBuf, &'static str, PathBuf)> {
    let bin = exe.parent()?;
    let pkg = bin.parent()?;
    let base = pkg.parent()?;
    if bin.file_name()? != "bin" || base.file_name()? != "rita" || exe.file_name()? != "rita" {
        return None;
    }
    let name = pkg.file_name()?.to_str()?;
    let channel = if name.starts_with("rita-beta-") {
        "beta"
    } else if name.starts_with("rita-") {
        "stable"
    } else {
        return None;
    };
    let script = pkg.join("share/rita/install.sh");
    if !script.is_file() {
        return None;
    }
    Some((base.parent()?.to_path_buf(), channel, script))
}

/// The repository the installer uses when none is given.
pub const DEFAULT_REPO: &str = "alexjpaz/rita";

/// The repository `install.sh` recorded for the install under `dir` (`<dir>/rita/source`).
pub fn recorded_repo(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("rita/source")).ok()?;
    text.lines().find_map(|l| l.strip_prefix("repo=")).map(str::trim).filter(|r| valid_repo(r)).map(String::from)
}

/// `owner/name`, each part letters, digits, `-`, `_` or `.`: what GitHub allows, and nothing a URL could be bent with.
pub fn valid_repo(r: &str) -> bool {
    let ok = |p: &str| !p.is_empty() && p != "." && p != ".." && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    matches!(r.split_once('/'), Some((o, n)) if ok(o) && ok(n))
}

pub fn run(m: &ArgMatches) -> i32 {
    let exe = std::env::current_exe().and_then(|p| p.canonicalize());
    let Some((dir, current, script)) = exe.as_deref().ok().and_then(installed) else {
        eprintln!(
            "rita update: this rita was not installed from a release ({}). Fix: in a checkout, `git pull && make build`; \
             otherwise install with the one-line installer in the README.",
            exe.map(|p| p.display().to_string()).unwrap_or_else(|e| e.to_string())
        );
        return 1;
    };
    let version = m.get_one::<String>("version").cloned().unwrap_or_default();
    let channel = m.get_one::<String>("channel").map(String::as_str).unwrap_or(current);
    let repo = match m.get_one::<String>("repo") {
        Some(r) if valid_repo(r) => r.clone(),
        Some(r) => {
            eprintln!("rita update: --repo {r:?} is not owner/name. Fix: e.g. --repo {DEFAULT_REPO}");
            return 1;
        }
        None => recorded_repo(&dir).unwrap_or_else(|| DEFAULT_REPO.to_string()),
    };
    let what = if version.is_empty() { format!("the latest {channel} release") } else { version.clone() };
    println!("rita update: {} -> {what} of {repo}, into {}", env!("RITA_VERSION"), dir.join("rita").display());
    if m.get_flag("dry-run") {
        return 0;
    }
    let accept = m.get_flag("accept-policy-change");
    if accept {
        let env = |k: &str| std::env::var(k).ok();
        if let Err(e) = rita_core::grants::ensure_operator(std::io::stdin().is_terminal(), &env) {
            eprintln!("rita update: --accept-policy-change is the operator's, from their own terminal: {e}");
            return 1;
        }
    }
    // Unpack into a staging directory beside the install (the same filesystem, so the move is a rename).
    let staging = dir.join(format!(".rita-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    let code = stage_and_install(&dir, &staging, &script, channel, &version, &repo, accept);
    let _ = std::fs::remove_dir_all(&staging);
    if code != 0 {
        return code;
    }
    let home = app::home();
    if app::ask_daemon(&home, &json!({"op": "shutdown"}), Duration::from_secs(5)).is_none() {
        return 0;
    }
    println!("rita update: stopped the old daemon.");
    restart(&home, &dir);
    0
}

fn stage_and_install(dir: &Path, staging: &Path, script: &Path, channel: &str, version: &str, repo: &str, accept: bool) -> i32 {
    // The installer replaces the directory it came from: run a copy of it.
    let copy = std::env::temp_dir().join(format!("rita-install-{}.sh", std::process::id()));
    if let Err(e) = std::fs::copy(script, &copy) {
        eprintln!("rita update: could not copy {}: {e}", script.display());
        return 1;
    }
    let status = std::process::Command::new("bash")
        .arg(&copy)
        .env("CHANNEL", channel)
        .env("VERSION", version)
        .env("REPO", repo)
        .env("INSTALL_DIR", staging)
        .env("BIN_DIR", staging.join("bin"))
        .env_remove("GITHUB_PATH")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .output();
    let _ = std::fs::remove_file(&copy);
    let status = status.map(|out| {
        // The installer's link and PATH advice are about the staging directory: only its other lines are news.
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines().filter(|l| !l.contains(&staging.display().to_string())).for_each(|l| println!("{l}"));
        out.status
    });
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => {
            eprintln!("rita update: the installer failed ({s}); nothing was replaced. Fix: rerun `rita update`.");
            return 1;
        }
        Err(e) => {
            eprintln!("rita update: could not run bash: {e}. Fix: install bash, or use the README's installer.");
            return 1;
        }
    }
    let Some(staged) = new_binary(staging) else {
        eprintln!("rita update: the installer left no rita under {}; nothing was replaced.", staging.display());
        return 1;
    };
    match preflight(&staged) {
        Ok(report) if preflight_code(&report) == 0 => {
            println!("rita update: policy preflight: {}.", report["verdict"].as_str().unwrap_or("ok"));
        }
        outcome => {
            match &outcome {
                Ok(report) => eprint!("{}", preflight_text(report)),
                Err(why) => eprintln!("rita update: the new release could not check the policy: {why}"),
            }
            if !accept {
                eprintln!(
                    "rita update: not installed; the rita in force is unchanged. Fix: approve the change after installing \
                     (`rita update --accept-policy-change` from the operator's terminal, then `rita policy approve`), or \
                     fix the profile first and rerun `rita update`."
                );
                return 1;
            }
            eprintln!("rita update: installing anyway (--accept-policy-change). This approves nothing: a change that loosens still waits for `rita policy approve`.");
        }
    }
    if let Err(e) = swap(dir, staging) {
        eprintln!("rita update: could not move the new release into place: {e}. Fix: rerun `rita update`.");
        return 1;
    }
    if let Some(new) = new_binary(dir) {
        relink(&new);
    }
    0
}

/// `<staged rita> policy preflight --json`, with this process's environment (the same home,
/// profile and paths). Err when it cannot answer: a release older than preflight, or one that fails.
fn preflight(staged: &Path) -> Result<Value, String> {
    let out = std::process::Command::new(staged)
        .args(["policy", "preflight", "--json"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", staged.display()))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let report = stdout.lines().rev().find_map(|l| serde_json::from_str::<Value>(l).ok().filter(|v| v["verdict"].is_string()));
    report.ok_or_else(|| {
        format!(
            "it exited {} without a report ({}); a release older than `rita policy preflight` cannot be checked",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )
    })
}

/// Replace `<dir>/rita` with the staged one: the old one is moved aside first and put back if the move fails.
fn swap(dir: &Path, staging: &Path) -> std::io::Result<()> {
    let (live, new, old) = (dir.join("rita"), staging.join("rita"), staging.join("old"));
    if live.exists() {
        std::fs::rename(&live, &old)?;
    }
    std::fs::rename(&new, &live).inspect_err(|_| {
        let _ = std::fs::rename(&old, &live);
    })
}

/// Link the binary where a login shell looks, as `install.sh` does (`$BIN_DIR`, default `~/.local/bin`).
fn relink(bin: &Path) {
    let dir = std::env::var_os("BIN_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/bin"));
    let link = dir.join("rita");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::remove_file(&link);
    match std::os::unix::fs::symlink(bin, &link) {
        Ok(()) => println!("rita update: linked {}", link.display()),
        Err(e) => eprintln!("rita update: could not link {}: {e}. Fix: ln -sfn {} {}", link.display(), bin.display(), link.display()),
    }
}

/// Start the new release's daemon once the old one has let go of the socket. A failure here is
/// not the update's: the new rita is installed and hooks enforce core policy in-process, so it
/// is said, with the fix, and `update` still succeeds.
fn restart(home: &rita_core::Home, dir: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while crate::daemon::ping(home).is_some() {
        if Instant::now() > deadline {
            eprintln!("rita update: the old daemon is still answering after 10s. Fix: `rita down && rita up`.");
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let Some(new) = new_binary(dir) else {
        eprintln!("rita update: the new rita is not under {}. Fix: `rita up`.", dir.join("rita").display());
        return;
    };
    match std::process::Command::new(&new).arg("up").status() {
        Ok(s) if s.success() => {}
        _ => eprintln!("rita update: the new daemon did not start; hooks enforce core policy until it does. Fix: `rita up`."),
    }
}

/// The binary the installer just unpacked: it leaves one `rita-*/bin/rita` under `<dir>/rita`.
pub fn new_binary(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir.join("rita"))
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("rita-")))
        .map(|e| e.path().join("bin/rita"))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::{installed, new_binary, preflight, recorded_repo, swap, valid_repo};
    use crate::commands::policy::{preflight_code, preflight_text};
    use serde_json::json;
    use std::fs;

    /// Seeded red: only a report that applies lets the install go on; a loosening, a profile that does
    /// not load and a release that cannot answer (older than preflight) each stop it.
    #[test]
    fn only_a_preflight_that_applies_installs() {
        for (verdict, code) in [("same", 0), ("rehash", 0), ("tightens", 0), ("first", 0), ("already-pending", 0), ("loosens", 3), ("invalid", 4)] {
            assert_eq!(preflight_code(&json!({"verdict": verdict})), code, "{verdict}");
        }
        let report = json!({"verdict": "loosens", "id": "abc", "version": "9.9.9", "profile": "p",
                            "diff": [{"line": "removed: rule no-x (was profile p 1)", "loosens": true}]});
        let text = preflight_text(&report);
        assert!(text.contains("removed: rule no-x") && text.contains("[loosens]") && text.contains("rita policy approve"), "{text}");
        let d = tempdir::Dir::new();
        let old = d.0.join("rita");
        fs::write(&old, "#!/bin/sh\necho 'error: unrecognized subcommand' >&2\nexit 2\n").unwrap();
        fs::set_permissions(&old, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let err = preflight(&old).unwrap_err();
        assert!(err.contains("cannot be checked") && err.contains("unrecognized"), "{err}");
        let new = d.0.join("new");
        fs::write(&new, "#!/bin/sh\necho 'noise'\necho '{\"verdict\":\"same\"}'\n").unwrap();
        fs::set_permissions(&new, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        assert_eq!(preflight(&new).unwrap()["verdict"], "same");
    }

    #[test]
    fn the_staged_release_replaces_the_install_in_one_move() {
        let d = tempdir::Dir::new();
        let (dir, staging) = (d.0.join("opt"), d.0.join("opt/.rita-update-1"));
        fs::create_dir_all(dir.join("rita/rita-x/bin")).unwrap();
        fs::write(dir.join("rita/rita-x/bin/rita"), "old").unwrap();
        // Nothing staged: the move fails and the install is put back as it was.
        fs::create_dir_all(&staging).unwrap();
        assert!(swap(&dir, &staging).is_err());
        assert_eq!(fs::read_to_string(dir.join("rita/rita-x/bin/rita")).unwrap(), "old");
        fs::create_dir_all(staging.join("rita/rita-x/bin")).unwrap();
        fs::write(staging.join("rita/rita-x/bin/rita"), "new").unwrap();
        swap(&dir, &staging).unwrap();
        assert_eq!(fs::read_to_string(dir.join("rita/rita-x/bin/rita")).unwrap(), "new");
    }

    fn layout(name: &str) -> (tempdir::Dir, std::path::PathBuf) {
        let d = tempdir::Dir::new();
        let pkg = d.0.join("opt/rita").join(name);
        fs::create_dir_all(pkg.join("bin")).unwrap();
        fs::create_dir_all(pkg.join("share/rita")).unwrap();
        fs::write(pkg.join("share/rita/install.sh"), "#!/bin/sh\n").unwrap();
        fs::write(pkg.join("bin/rita"), "").unwrap();
        let exe = pkg.join("bin/rita");
        (d, exe)
    }

    #[test]
    fn a_release_install_is_found_with_its_channel() {
        let (d, exe) = layout("rita-beta-x86_64-unknown-linux-gnu");
        let (dir, channel, _) = installed(&exe).expect("an install");
        assert_eq!((dir, channel), (d.0.join("opt"), "beta"));
        let (_d, exe) = layout("rita-aarch64-apple-darwin");
        assert_eq!(installed(&exe).map(|i| i.1), Some("stable"));
    }

    #[test]
    fn a_checkout_build_is_never_replaced() {
        // target/release/rita in a checkout: not <dir>/rita/<name>/bin/rita.
        let d = tempdir::Dir::new();
        let exe = d.0.join("target/release/rita");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, "").unwrap();
        assert!(installed(&exe).is_none());
        // The right shape but no bundled installer: not an install either.
        let (_d, exe) = layout("rita-beta-x86_64-unknown-linux-gnu");
        fs::remove_file(exe.parent().unwrap().parent().unwrap().join("share/rita/install.sh")).unwrap();
        assert!(installed(&exe).is_none());
    }

    #[test]
    fn the_recorded_repository_is_used_and_checked() {
        let d = tempdir::Dir::new();
        assert_eq!(recorded_repo(&d.0), None, "no record: the caller falls back to the default");
        fs::create_dir_all(d.0.join("rita")).unwrap();
        fs::write(d.0.join("rita/source"), "repo=some-org/rita\n").unwrap();
        assert_eq!(recorded_repo(&d.0).as_deref(), Some("some-org/rita"));
        fs::write(d.0.join("rita/source"), "repo=x/../../evil\n").unwrap();
        assert_eq!(recorded_repo(&d.0), None, "a record that is not owner/name is ignored");
    }

    #[test]
    fn the_new_binary_is_the_one_the_installer_unpacked() {
        let d = tempdir::Dir::new();
        assert_eq!(new_binary(&d.0), None, "nothing installed");
        fs::create_dir_all(d.0.join("rita")).unwrap();
        fs::write(d.0.join("rita/source"), "repo=alexjpaz/rita\n").unwrap();
        assert_eq!(new_binary(&d.0), None, "only the record: no binary");
        let bin = d.0.join("rita/rita-aarch64-apple-darwin/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("rita"), "").unwrap();
        assert_eq!(new_binary(&d.0), Some(bin.join("rita")));
    }

    #[test]
    fn only_owner_slash_name_is_a_repository() {
        for ok in ["alexjpaz/rita", "some-org/rita.fork", "a_b/c-d"] {
            assert!(valid_repo(ok), "{ok}");
        }
        for bad in ["rita", "a/b/c", "/rita", "a/", "a/..", "a b/c", "a/c?x=1", "https://x/y"] {
            assert!(!valid_repo(bad), "{bad}");
        }
    }

    mod tempdir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Dir {
                let p = std::env::temp_dir().join(format!("rita-update-test-{}-{}", std::process::id(), rand()));
                std::fs::create_dir_all(&p).unwrap();
                Dir(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        /// Unique per test in this process: tests run in parallel and the clock alone can repeat.
        fn rand() -> String {
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            format!("{t}-{n}")
        }
    }
}
