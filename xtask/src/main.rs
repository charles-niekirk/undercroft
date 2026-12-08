//! Development tasks, run with `cargo xtask <task>`.
//!
//! - `fixtures record <scenario>|--all`: records a contract scenario's
//!   upstream responses into `fixtures/scenarios/<scenario>/` (roadmap 2.7).
//! - `fixtures list`: the scenarios and their postcodes.
//!
//! `openapi` arrives in roadmap PR 5.4.

mod fixtures;
mod trim;

use std::process::ExitCode;

const USAGE: &str = "\
Usage: cargo xtask <task>

Tasks:
  fixtures record <scenario>   Record a scenario's fixtures from the live APIs
  fixtures record --all        Record every scenario
  fixtures list                List the scenarios and their postcodes

Recording calls the real upstreams. Run it by hand, never in CI.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        [] | ["-h" | "--help" | "help"] => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        ["fixtures", "list"] => {
            fixtures::list();
            Ok(())
        }
        ["fixtures", "record", "--all"] => fixtures::record_all(),
        ["fixtures", "record", name] => fixtures::record(name),
        _ => {
            eprintln!("unknown task `{}`\n\n{USAGE}", args.join(" "));
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}
