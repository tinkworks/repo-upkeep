//! Keeps a repository and the machines it runs on in shape: template updates, labels, worktrees, machine setup.

mod git;
mod github;
mod intended;
mod labels;
mod machine;
mod template;
mod unicode;
mod worktree;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// What the process exits with. The README lists them in one table; keep it in step.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Exit {
    /// The work is done, or there was nothing to do.
    Ok = 0,
    /// A check found differences and changed nothing.
    Differs = 1,
    /// No answer: no subcommand was given, the command line is wrong, or this machine can't be set up.
    NoAnswer = 2,
    /// An input file is missing, unreadable, empty or broken, or nothing matches what was named.
    BadInput = 3,
    /// GitHub or the template could not be read, or the repository could not be named.
    CannotRead = 4,
    /// A change failed partway; some were made.
    ApplyFailed = 5,
    /// The changes were made, and GitHub still differs when read again.
    StillDiffers = 6,
    /// The change could lose work or take what is in use, so nothing was changed.
    Refused = 7,
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> Self {
        ExitCode::from(exit as u8)
    }
}

#[derive(Parser)]
#[command(name = "repo-upkeep", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Compare `.github/labels.tsv` with a repository's labels; create or change them with `--apply`.
    ///
    /// Never deletes a label, and renames one only from an earlier name that the file gives. A label that exists only on
    /// GitHub is listed.
    Labels(labels::Args),
    /// Compare a repository with the template it was made from.
    #[command(subcommand)]
    Template(template::Command),
    /// Set up a fresh Linux machine to build and test a repository, at the versions the repository pins.
    ///
    /// Safe to run again: what is in place is left as it is.
    SetupMachine(machine::Args),
    /// Make or remove the folder of a branch, each with its own build output.
    #[command(subcommand)]
    Worktree(worktree::Command),
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Some(Command::Labels(args)) => labels::run(&args).into(),
        Some(Command::Template(command)) => template::run(&command).into(),
        Some(Command::SetupMachine(args)) => machine::run_command(&args).into(),
        Some(Command::Worktree(command)) => worktree::run(&command).into(),
        None => {
            eprintln!("repo-upkeep: no subcommand given, so nothing was done (try --help)");
            Exit::NoAnswer.into()
        }
    }
}
