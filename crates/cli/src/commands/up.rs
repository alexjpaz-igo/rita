//! `rita up`: start the resident daemon.

use crate::{app, daemon};
use clap::{Arg, ArgAction, ArgMatches, Command};
use std::time::{Duration, Instant};

pub fn command() -> Command {
    Command::new("up")
        .about("Start the daemon on its Unix socket (returns once it answers)")
        .arg(Arg::new("foreground").long("foreground").action(ArgAction::SetTrue).help("Run in this terminal"))
}

pub fn run(m: &ArgMatches) -> i32 {
    let home = app::home();
    if m.get_flag("foreground") {
        return match daemon::serve(home) {
            Ok(()) => 0,
            Err(e) => app::fail(e),
        };
    }
    if let Some(p) = daemon::ping(&home) {
        println!("rita is already up: pid {} on {}", p["pid"], home.socket().display());
        print_console(&p);
        return 0;
    }
    if let Err(e) = app::spawn_daemon(&home) {
        return app::fail(format!("cannot start the daemon: {e}"));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(p) = daemon::ping(&home) {
            let profile = p["profile"].as_str().unwrap_or("none (core only)").to_string();
            println!("rita is up: pid {} on {} (profile: {profile})", p["pid"], home.socket().display());
            print_console(&p);
            return 0;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    app::fail(format!("the daemon did not answer; see {}", home.state.join("daemon.log").display()))
}

/// The daemon's console, when config.toml turns it on: its URL, or why it did not start.
fn print_console(ping: &serde_json::Value) {
    let console = &ping["console"];
    if console.is_object() && console["state"] != "off" {
        println!("console: {}", crate::console_host::describe(console));
    }
}
