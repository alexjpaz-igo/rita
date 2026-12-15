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
    match app::ask_daemon(&app::home(), &json!({"op": "shutdown"}), Duration::from_secs(5)) {
        Some(_) => println!("rita is down."),
        None => println!("rita was not running."),
    }
    0
}
