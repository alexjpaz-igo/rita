//! `rita service install|uninstall|status`: keep the daemon (and the console it serves with
//! `[console] enabled`) running across logout and crashes, as a user service.
//!
//! - macOS: a LaunchAgent, `~/Library/LaunchAgents/dev.rita.daemon.plist`, loaded with
//!   `launchctl bootstrap gui/<uid>`. It runs at load and is started again when it exits with a
//!   failure; `rita down` (a clean exit) leaves it stopped until the next login or `rita service install`.
//! - Linux: a systemd user unit, `~/.config/systemd/user/rita.service`, `Restart=on-failure`,
//!   enabled with `systemctl --user enable --now`.
//!
//! Both run `<this rita> up --foreground` with the installing shell's `PATH` and `RITA_*`
//! variables (where profiles and plugins are found), and log to `<state>/daemon.log`. Installing
//! needs the operator's terminal: the service's environment chooses the daemon's profile.
//!
//! For tests: `RITA_SERVICE_DIR` replaces the directory the file is written to, `RITA_SERVICE_LOADER`
//! the program run in place of `launchctl` / `systemctl` (same arguments), and `RITA_SERVICE_OS`
//! (`macos` or `linux`) the platform.

use crate::app;
use clap::{Arg, ArgAction, ArgMatches, Command};
use std::path::{Path, PathBuf};

pub const LABEL: &str = "dev.rita.daemon";
const UNIT: &str = "rita.service";

pub fn command() -> Command {
    let dry = || Arg::new("dry-run").long("dry-run").action(ArgAction::SetTrue).help("Print the file; write and load nothing");
    Command::new("service")
        .about("Run the daemon as a user service (LaunchAgent or systemd --user): install, uninstall, status")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(Command::new("install").about("Write the service file and load it (operator terminal only)").arg(dry()))
        .subcommand(Command::new("uninstall").about("Unload the service and remove its file"))
        .subcommand(Command::new("status").about("Whether the service file exists and is loaded"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    MacOs,
    Linux,
}

fn os() -> Result<Os, String> {
    match std::env::var("RITA_SERVICE_OS").ok().as_deref().filter(|v| !v.is_empty()) {
        Some("macos") => Ok(Os::MacOs),
        Some("linux") => Ok(Os::Linux),
        Some(other) => Err(format!("RITA_SERVICE_OS={other:?} is not macos or linux")),
        None if cfg!(target_os = "macos") => Ok(Os::MacOs),
        None if cfg!(target_os = "linux") => Ok(Os::Linux),
        None => Err("rita service knows launchd (macOS) and systemd (Linux) only".into()),
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// The service file's path.
pub fn file(os: Os) -> PathBuf {
    let dir = std::env::var_os("RITA_SERVICE_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| match os {
        Os::MacOs => home_dir().join("Library/LaunchAgents"),
        Os::Linux => std::env::var_os("XDG_CONFIG_HOME")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".config"))
            .join("systemd/user"),
    });
    dir.join(match os {
        Os::MacOs => format!("{LABEL}.plist"),
        Os::Linux => UNIT.to_string(),
    })
}

/// Variables the service carries from the installing shell: `PATH` and `RITA_*`, never an agent
/// marker, a test override or anything named like a secret.
pub fn carried(vars: impl Iterator<Item = (String, String)>) -> Vec<(String, String)> {
    let secret = |k: &str| ["TOKEN", "SECRET", "PASSWORD", "KEY", "CREDENTIAL"].iter().any(|w| k.contains(w));
    let mut out: Vec<(String, String)> = vars
        .filter(|(k, _)| k == "PATH" || k.starts_with("RITA_"))
        .filter(|(k, _)| !k.starts_with("RITA_SERVICE_") && !rita_core::grants::AGENT_MARKERS.contains(&k.as_str()) && !secret(k))
        .collect();
    out.sort();
    out
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The LaunchAgent property list.
pub fn plist(exe: &Path, log: &Path, env: &[(String, String)]) -> String {
    let vars: String =
        env.iter().map(|(k, v)| format!("\t\t<key>{}</key>\n\t\t<string>{}</string>\n", xml(k), xml(v))).collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n\
         \t<key>Label</key>\n\t<string>{LABEL}</string>\n\
         \t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>{exe}</string>\n\t\t<string>up</string>\n\t\t<string>--foreground</string>\n\t</array>\n\
         \t<key>RunAtLoad</key>\n\t<true/>\n\
         \t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n\
         \t<key>StandardOutPath</key>\n\t<string>{log}</string>\n\
         \t<key>StandardErrorPath</key>\n\t<string>{log}</string>\n\
         \t<key>EnvironmentVariables</key>\n\t<dict>\n{vars}\t</dict>\n\
         </dict>\n</plist>\n",
        exe = xml(&exe.display().to_string()),
        log = xml(&log.display().to_string()),
    )
}

/// One systemd word, quoted when it needs to be; `%` is systemd's specifier escape.
fn sd_quote(s: &str) -> String {
    let s = s.replace('%', "%%");
    if s.chars().any(|c| c.is_whitespace() || c == '"' || c == '\\' || c == '\'') {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        s
    }
}

/// The systemd user unit.
pub fn unit(exe: &Path, log: &Path, env: &[(String, String)]) -> String {
    let vars: String = env.iter().map(|(k, v)| format!("Environment={}\n", sd_quote(&format!("{k}={v}")))).collect();
    let log = log.display().to_string().replace('%', "%%");
    format!(
        "[Unit]\nDescription=rita daemon (and its console, with [console] enabled)\n\n\
         [Service]\nExecStart={} up --foreground\nRestart=on-failure\nRestartSec=2\n{vars}\
         StandardOutput=append:{log}\nStandardError=append:{log}\n\n\
         [Install]\nWantedBy=default.target\n",
        sd_quote(&exe.display().to_string())
    )
}

fn uid() -> u32 {
    // Declared here rather than through the `libc` crate: on macOS, using that crate links
    // libiconv and libcharset (its extern blocks carry `#[link(name = "iconv")]`), which not every
    // Mac has, and the release's check_binary refuses the binary. getuid is in libSystem/glibc.
    extern "C" {
        fn getuid() -> u32;
    }
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { getuid() }
}

/// Run the loader (`launchctl`, `systemctl`, or `RITA_SERVICE_LOADER` in tests). Prints the command.
fn load(program: &str, args: &[String], quiet_failure: bool) -> Result<bool, String> {
    let shown = format!("{program} {}", args.join(" "));
    let bin = std::env::var("RITA_SERVICE_LOADER").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| program.to_string());
    let out = std::process::Command::new(&bin).args(args).output().map_err(|e| format!("{shown}: {e}"))?;
    if !quiet_failure || out.status.success() {
        println!("ran: {shown}");
    }
    if !out.status.success() && !quiet_failure {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{shown} failed ({}): {}", out.status, err.trim()));
    }
    Ok(out.status.success())
}

fn install(dry_run: bool) -> Result<(), String> {
    let os = os()?;
    if !dry_run {
        let env = |k: &str| std::env::var(k).ok();
        rita_core::grants::ensure_operator(std::io::IsTerminal::is_terminal(&std::io::stdin()), &env)
            .map_err(|e| e.replace("Only the operator issues grants", "Only the operator installs the service"))?;
    }
    let home = app::home();
    let exe = std::env::current_exe().and_then(|e| e.canonicalize()).map_err(|e| format!("cannot find this rita binary: {e}"))?;
    let log = home.state.join("daemon.log");
    let env = carried(std::env::vars());
    let text = match os {
        Os::MacOs => plist(&exe, &log, &env),
        Os::Linux => unit(&exe, &log, &env),
    };
    let path = file(os);
    if dry_run {
        println!("# {} (not written)", path.display());
        print!("{text}");
        return Ok(());
    }
    std::fs::create_dir_all(&home.state).map_err(|e| format!("{}: {e}", home.state.display()))?;
    let dir = path.parent().ok_or("the service path has no directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::write(&path, &text).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("wrote {}", path.display());
    let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
    println!("environment carried: {}", if names.is_empty() { "(none)".into() } else { names.join(", ") });
    if let Some(p) = crate::daemon::ping(&home) {
        println!(
            "note: a daemon is already running (pid {}), not under the service. The service starts its own once that one \
             stops: run `rita down`.",
            p["pid"]
        );
    }
    match os {
        Os::MacOs => {
            let domain = format!("gui/{}", uid());
            // Loading twice is an error: take an older copy out first.
            load("launchctl", &["bootout".into(), format!("{domain}/{LABEL}")], true)?;
            load("launchctl", &["bootstrap".into(), domain, path.display().to_string()], false)?;
        }
        Os::Linux => {
            load("systemctl", &["--user".into(), "daemon-reload".into()], false)?;
            load("systemctl", &["--user".into(), "enable".into(), "--now".into(), UNIT.into()], false)?;
        }
    }
    println!("the daemon now runs as a user service; logs: {}", log.display());
    Ok(())
}

fn uninstall() -> Result<(), String> {
    let os = os()?;
    let path = file(os);
    match os {
        Os::MacOs => {
            load("launchctl", &["bootout".into(), format!("gui/{}/{LABEL}", uid())], true)?;
        }
        Os::Linux => {
            load("systemctl", &["--user".into(), "disable".into(), "--now".into(), UNIT.into()], true)?;
        }
    }
    match std::fs::remove_file(&path) {
        Ok(()) => println!("removed {}", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => println!("no service file at {}", path.display()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    if os == Os::Linux {
        load("systemctl", &["--user".into(), "daemon-reload".into()], true)?;
    }
    Ok(())
}

fn status() -> Result<(), String> {
    let os = os()?;
    let path = file(os);
    println!("file: {} ({})", path.display(), if path.is_file() { "present" } else { "missing" });
    let loaded = match os {
        Os::MacOs => load("launchctl", &["print".into(), format!("gui/{}/{LABEL}", uid())], true)?,
        Os::Linux => load("systemctl", &["--user".into(), "is-active".into(), "--quiet".into(), UNIT.into()], true)?,
    };
    println!("loaded: {}", if loaded { "yes" } else { "no" });
    let home = app::home();
    match crate::daemon::ping(&home) {
        Some(p) => println!("daemon: up, pid {}", p["pid"]),
        None => println!("daemon: down"),
    }
    Ok(())
}

pub fn run(m: &ArgMatches) -> i32 {
    let result = match m.subcommand() {
        Some(("install", sub)) => install(sub.get_flag("dry-run")),
        Some(("uninstall", _)) => uninstall(),
        Some(("status", _)) => status(),
        _ => unreachable!("a subcommand is required"),
    };
    match result {
        Ok(()) => 0,
        Err(e) => app::fail(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Vec<(String, String)> {
        carried(
            [
                ("PATH", "/usr/bin:/bin"),
                ("RITA_PROFILE_PATH", "/opt/profiles"),
                ("RITA_PLUGIN_PATH", "/opt/plugins & more"),
                ("RITA_AGENT_SESSION", "1"),
                ("RITA_SERVICE_DIR", "/tmp/x"),
                ("RITA_SLACK_TOKEN", "x"),
                ("HOME", "/home/me"),
                ("CLAUDECODE", "1"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string())),
        )
    }

    /// Red: an agent marker, a test override and a secret-named variable are never carried.
    #[test]
    fn only_path_and_rita_settings_are_carried() {
        let names: Vec<String> = env().into_iter().map(|(k, _)| k).collect();
        assert_eq!(names, ["PATH", "RITA_PLUGIN_PATH", "RITA_PROFILE_PATH"]);
    }

    #[test]
    fn the_launch_agent_runs_up_in_the_foreground_and_restarts_on_failure() {
        let p = plist(Path::new("/opt/rita/bin/rita"), Path::new("/s/daemon.log"), &env());
        assert!(p.contains("<string>dev.rita.daemon</string>"));
        assert!(p.contains("<string>/opt/rita/bin/rita</string>\n\t\t<string>up</string>\n\t\t<string>--foreground</string>"));
        assert!(p.contains("<key>RunAtLoad</key>\n\t<true/>"));
        assert!(p.contains("<key>SuccessfulExit</key>\n\t\t<false/>"));
        assert!(p.contains("<key>StandardErrorPath</key>\n\t<string>/s/daemon.log</string>"));
        assert!(p.contains("<string>/opt/plugins &amp; more</string>"), "values are escaped");
        assert!(!p.contains("RITA_AGENT_SESSION"));
    }

    #[test]
    fn the_systemd_unit_restarts_on_failure_and_quotes_what_needs_it() {
        let u = unit(Path::new("/opt/my rita/rita"), Path::new("/s/daemon.log"), &env());
        assert!(u.contains("ExecStart=\"/opt/my rita/rita\" up --foreground\n"));
        assert!(u.contains("Restart=on-failure\n"));
        assert!(u.contains("Environment=\"RITA_PLUGIN_PATH=/opt/plugins & more\"\n"));
        assert!(u.contains("Environment=PATH=/usr/bin:/bin\n"));
        assert!(u.contains("StandardOutput=append:/s/daemon.log\n") && u.contains("WantedBy=default.target"));
        assert_eq!(sd_quote("100%"), "100%%");
    }
}
