//! Development tasks, run with `cargo xtask <task>`.
//!
//! No tasks exist yet. `fixtures record` arrives in roadmap PR 2.7 and `openapi`
//! in PR 5.4.

use std::process::ExitCode;

const USAGE: &str = "Usage: cargo xtask <task>\n\nNo tasks are defined yet.";

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        None | Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(task) => {
            eprintln!("unknown task `{task}`\n\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}
