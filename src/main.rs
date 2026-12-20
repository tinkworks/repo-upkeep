//! Keeps a repository and the machines it runs on in shape: template updates, labels, worktrees, machine setup.

use std::process::ExitCode;

use clap::Parser;

/// No answer: nothing was done.
const NO_ANSWER: u8 = 2;

#[derive(Parser)]
#[command(name = "repo-upkeep", version, about)]
struct Cli {}

fn main() -> ExitCode {
    let Cli {} = Cli::parse();
    eprintln!("repo-upkeep: nothing is built yet, so nothing was done");
    ExitCode::from(NO_ANSWER)
}
