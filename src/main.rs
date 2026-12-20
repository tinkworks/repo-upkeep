//! Keeps a repository and the machines it runs on in shape: template updates, labels, worktrees, machine setup.

use std::process::ExitCode;

use clap::Parser;

#[derive(Parser)]
#[command(name = "repo-upkeep", version, about)]
struct Cli {}

fn main() -> ExitCode {
    let Cli {} = Cli::parse();
    ExitCode::SUCCESS
}
