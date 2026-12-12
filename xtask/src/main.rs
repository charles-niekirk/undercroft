//! Development tasks, run with `cargo xtask <task>`.
//!
//! - `fixtures record <scenario>|--all`: records a contract scenario's
//!   upstream responses into `fixtures/scenarios/<scenario>/` (roadmap 2.7).
//! - `fixtures list`: the scenarios and their postcodes.
//! - `smoke`: the nightly live check that upstream responses still decode.
//!
//! - `openapi [--check]`: writes the API's `openapi.json`, or checks it is up to date.

mod fixtures;
mod openapi;
mod pipeline;
mod smoke;
mod trim;

use std::process::ExitCode;

const USAGE: &str = "\
Usage: cargo xtask <task>

Tasks:
  fixtures record <scenario>   Record a scenario's fixtures from the live APIs
  fixtures record --all        Record every scenario
  fixtures list                List the scenarios and their postcodes
  smoke                        Check that the live upstreams' responses decode
  openapi                      Write openapi.json from the code
  openapi --check              Fail if openapi.json is out of date (CI)

Both `fixtures record` and `smoke` call the real upstreams. Record by hand,
never in CI; `smoke` runs nightly in the live-smoke workflow.";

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
        ["openapi"] => openapi::run(false),
        ["openapi", "--check"] => openapi::run(true),
        ["smoke"] => match smoke::run() {
            Ok(true) => Ok(()),
            Ok(false) => return ExitCode::FAILURE,
            Err(err) => Err(err),
        },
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
