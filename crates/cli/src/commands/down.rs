//! `rita down`: stop the daemon, and the console it serves. Hooks keep enforcing core policy
//! in-process until it is back.

use crate::app;
use clap::{ArgMatches, Command};
use serde_json::json;
use std::time::Duration;

pub fn command() -> Command {
    Command::new("down").about("Stop the daemon and its console (hooks then enforce core policy in-process)")
}

pub fn run(_m: &ArgMatches) -> i32 {
    let home = app::home();
    if app::ask_daemon(&home, &json!({"op": "shutdown"}), Duration::from_secs(5)).is_none() {
        println!("rita was not running.");
        return 0;
    }
    // The daemon answers the shutdown before it has stopped; return once it no longer answers, so the
    // next command (`rita status`, `rita up`) sees it gone, and its console with it.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if crate::daemon::ping(&home).is_none() {
            println!("rita is down.");
            return 0;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!("rita: the daemon was asked to stop but still answers after 5 s. Fix: run `rita down` again, or stop its process.");
    1
}
