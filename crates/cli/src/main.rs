//! `rita`: the daemon, the thin hook client and the operator's commands, in one binary.
//!
//! Subcommands live one per file in `src/commands/`; `build.rs` registers them.

mod app;
mod console_host;
mod daemon;
mod runner;
mod sandbox;
mod sessions;

mod commands {
    include!(concat!(env!("OUT_DIR"), "/commands.rs"));
}

fn main() {
    let registered = commands::all();
    let mut cli = clap::Command::new("rita")
        .version(env!("RITA_VERSION"))
        .about("rita: a control plane for agents. Route, Inspect, Trust, Audit.")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .arg(
            clap::Arg::new("profile")
                .long("profile")
                .global(true)
                .value_name("NAME")
                .help("Use this profile instead of the configured one (`none` for core only)"),
        );
    for (command, _) in &registered {
        cli = cli.subcommand(command.clone());
    }
    let matches = cli.get_matches();
    if let Some(profile) = matches.get_one::<String>("profile") {
        std::env::set_var("RITA_PROFILE", profile);
    }
    let (name, sub) = matches.subcommand().expect("a subcommand is required");
    let run = registered.iter().find(|(c, _)| c.get_name() == name).map(|(_, run)| *run).expect("registered");
    std::process::exit(run(sub));
}
