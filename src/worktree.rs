//! `worktree`: one folder per branch, each with its own `target/`, all under one root beside the main checkout.
//!
//! Replaces `scripts/worktree.sh`. A folder is found by the branch checked out in it, not by its name: after `--reuse`
//! the two differ. No branch is ever reset or deleted, and `git worktree remove` runs without `--force`.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::Exit;
use crate::git::{git, run as output, text, top_level};
use crate::labels::show;

#[derive(clap::Subcommand)]
pub(crate) enum Command {
    /// Make a folder for a new branch, or switch a finished folder to it with `--reuse`.
    Add(Add),
    /// Remove a branch's folder and its build output. The branch is kept.
    Remove(Remove),
}

#[derive(clap::Args)]
pub(crate) struct Add {
    /// The new branch. Letters, digits, `.`, `_`, `/` and `-`.
    branch: String,
    /// What the branch starts from. `origin/NAME` is fetched first.
    #[arg(long, value_name = "REV", default_value = "origin/main")]
    base: String,
    /// The folder that holds the worktrees [default: <main checkout>.worktrees].
    #[arg(long, value_name = "DIR", conflicts_with = "reuse")]
    root: Option<PathBuf>,
    /// Switch the folder of this finished branch to the new one, keeping its path and its warm `target/`.
    #[arg(long, value_name = "OLD_BRANCH")]
    reuse: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct Remove {
    /// The branch whose folder to remove.
    branch: String,
}

/// Why nothing more is done, and what to exit with.
type Stop = (Exit, String);

pub(crate) fn run(command: &Command) -> Exit {
    let done = match command {
        Command::Add(args) => add(args),
        Command::Remove(args) => remove(&args.branch),
    };
    match done {
        Ok(()) => Exit::Ok,
        Err((exit, why)) => {
            eprintln!("repo-upkeep: {why}");
            exit
        }
    }
}

/// One entry of `git worktree list`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Worktree {
    dir: PathBuf,
    /// The branch checked out, without `refs/heads/`; none if `HEAD` is detached.
    branch: Option<String>,
    locked: bool,
}

/// Reads `git worktree list --porcelain -z`: fields end in NUL, and an empty one ends an entry. The main one is first.
fn parse_list(text: &str) -> Vec<Worktree> {
    let mut all: Vec<Worktree> = Vec::new();
    for field in text.split('\0') {
        let (key, value) = field.split_once(' ').unwrap_or((field, ""));
        if key == "worktree" {
            all.push(Worktree { dir: PathBuf::from(value), ..Worktree::default() });
        } else if let Some(last) = all.last_mut() {
            match key {
                "branch" => last.branch = Some(value.strip_prefix("refs/heads/").unwrap_or(value).to_string()),
                "locked" => last.locked = true,
                _ => {}
            }
        }
    }
    all
}

/// The main checkout, and the folders linked to it.
struct Repo {
    main: Worktree,
    linked: Vec<Worktree>,
}

impl Repo {
    fn read() -> Result<Self, Stop> {
        let mut cmd = git(Path::new("."));
        cmd.args(["worktree", "list", "--porcelain", "-z"]);
        let out = cmd.output().map_err(|e| (Exit::CannotRead, format!("cannot run git: {e}")))?;
        let mut all = parse_list(&text(out).map_err(|e| (Exit::BadInput, format!("cannot list the worktrees here: {e}")))?);
        if all.is_empty() {
            return Err((Exit::BadInput, "git lists no worktree here".to_string()));
        }
        let main = all.remove(0);
        Ok(Self { main, linked: all })
    }

    /// The linked folder that has `branch` checked out.
    fn folder_of(&self, branch: &str) -> Result<&Worktree, Stop> {
        let has = |w: &&Worktree| w.branch.as_deref() == Some(branch);
        if has(&&self.main) {
            let dir = path(&self.main.dir);
            return Err((Exit::Refused, format!("{} is checked out in the main checkout, {dir}; nothing was changed", show(branch))));
        }
        self.linked
            .iter()
            .find(has)
            .ok_or_else(|| (Exit::BadInput, format!("no worktree has the branch {} checked out; nothing was changed", show(branch))))
    }

    fn git(&self, args: &[&str]) -> Result<String, String> {
        let mut cmd = git(&self.main.dir);
        cmd.args(args);
        output(cmd)
    }
}

/// The script's rule: what it allows is safe in a path, a shell and a git command line. Git judges the rest.
fn plain(name: &str) -> bool {
    !name.starts_with('-')
        && !name.contains("..")
        && !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
}

fn path(dir: &Path) -> String {
    show(&dir.to_string_lossy())
}

/// `<main checkout>.worktrees`, beside it.
fn default_root(main: &Path) -> PathBuf {
    let mut name = OsString::from(main);
    name.push(".worktrees");
    PathBuf::from(name)
}

/// The root a folder was made under: the default one, or as near as its path tells, since `--root` is not recorded.
fn root_of(main: &Path, dir: &Path) -> PathBuf {
    let root = default_root(main);
    if dir.starts_with(&root) { root } else { dir.parent().unwrap_or(dir).to_path_buf() }
}

/// Refuses a folder with changes that are not committed, untracked files included whatever the user's settings say.
fn clean(dir: &Path) -> Result<(), Stop> {
    let unreadable = |e: String| (Exit::BadInput, format!("cannot read the state of {}: {e}", path(dir)));
    // A folder made again without its `.git` file is still listed, and from inside it git finds the repository above:
    // the main checkout, if the root is in there.
    let top = top_level(dir).map_err(unreadable)?;
    let real = |d: &Path| d.canonicalize().map_err(|e| unreadable(e.to_string()));
    if real(&top)? != real(dir)? {
        let why = format!("{} is not a worktree any more: its `.git` file is gone; nothing was changed", path(dir));
        return Err((Exit::BadInput, why));
    }
    let mut cmd = git(dir);
    cmd.args(["status", "--porcelain", "--untracked-files=normal", "--ignore-submodules=none"]);
    let changes = output(cmd).map_err(unreadable)?;
    if changes.is_empty() {
        return Ok(());
    }
    Err((Exit::Refused, format!("{} has uncommitted changes; commit or stash them first. Nothing was changed", path(dir))))
}

/// The commit `base` names, after fetching it if it is a branch of `origin`.
fn start(repo: &Repo, base: &str) -> Result<String, Stop> {
    if base.starts_with('-') {
        return Err((Exit::NoAnswer, format!("{} is not a commit to start from; nothing was changed", show(base))));
    }
    if let Some(name) = base.strip_prefix("origin/") {
        if !plain(name) {
            return Err((Exit::NoAnswer, format!("{} is not a branch of origin; nothing was changed", show(base))));
        }
        // Spelled out, since a clone of one branch doesn't map the others.
        let map = format!("+refs/heads/{name}:refs/remotes/origin/{name}");
        repo.git(&["fetch", "--quiet", "origin", &map])
            .map_err(|e| (Exit::CannotRead, format!("cannot fetch {base}, so no worktree was made: {e}")))?;
    }
    // Here, not in the main checkout: `HEAD` is the one of the folder the command runs in.
    let mut cmd = git(Path::new("."));
    cmd.args(["rev-parse", "--verify", "--quiet", "--end-of-options", &format!("{base}^{{commit}}")]);
    let commit = output(cmd).map_err(|_| (Exit::BadInput, format!("there is no commit {}; nothing was changed", show(base))))?;
    Ok(commit.trim().to_string())
}

fn add(args: &Add) -> Result<(), Stop> {
    let branch = args.branch.as_str();
    let bad_name = || (Exit::NoAnswer, format!("{} can't be a branch name here; nothing was changed", show(branch)));
    if !plain(branch) {
        return Err(bad_name());
    }
    let repo = Repo::read()?;
    let full = format!("refs/heads/{branch}");
    repo.git(&["check-ref-format", "--branch", branch]).map_err(|_| bad_name())?;
    if repo.git(&["show-ref", "--verify", "--quiet", &full]).is_ok() {
        return Err((Exit::Refused, format!("the branch {branch} already exists; nothing was changed")));
    }
    let (dir, root) = if let Some(old) = &args.reuse {
        let dir = repo.folder_of(old)?.dir.clone();
        clean(&dir)?;
        let commit = start(&repo, &args.base)?;
        let mut cmd = git(&dir);
        cmd.args(["checkout", "--quiet", "--no-track", "-b", branch, &commit, "--"]);
        output(cmd)
            .map_err(|e| (Exit::ApplyFailed, format!("could not switch {} to {branch}: {e}{}", path(&dir), left(branch, &commit))))?;
        let root = root_of(&repo.main.dir, &dir);
        (dir, root)
    } else {
        let root = args.root.clone().unwrap_or_else(|| default_root(&repo.main.dir));
        let root = std::path::absolute(&root).map_err(|e| (Exit::NoAnswer, format!("cannot use --root {}: {e}", path(&root))))?;
        let dir = root.join(branch);
        free(&repo, &dir)?;
        let commit = start(&repo, &args.base)?;
        let mut cmd = git(&repo.main.dir);
        // Not tracking the base: a plain `git push` must not aim at it.
        cmd.args(["worktree", "add", "--quiet", "--no-track", "-b", branch, "--"]).arg(&dir).arg(&commit);
        output(cmd)
            .map_err(|e| (Exit::ApplyFailed, format!("could not make the worktree {}: {e}{}", path(&dir), left(branch, &commit))))?;
        (dir, root)
    };
    println!("worktree: {}", path(&dir));
    println!("branch: {branch} from {}", show(&args.base));
    hints(&root);
    Ok(())
}

/// What a failed `add` left behind: git makes the branch before the folder, and a hook can fail after both. The branch
/// is not deleted here, but the next try is refused while it exists.
fn left(branch: &str, commit: &str) -> String {
    let Ok(repo) = Repo::read() else { return String::new() };
    if let Ok(found) = repo.folder_of(branch) {
        return format!("; the branch {branch} was made and is checked out in {}", path(&found.dir));
    }
    match repo.git(&["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]) {
        Ok(at) if at.trim() == commit => {
            format!("; the branch {branch} was made: clear it with `git branch -D {branch}` before trying again")
        }
        _ => String::new(),
    }
}

/// Refuses a folder that is there already, or that would be inside another branch's folder.
fn free(repo: &Repo, dir: &Path) -> Result<(), Stop> {
    if dir.symlink_metadata().is_ok() {
        return Err((Exit::Refused, format!("{} already exists; nothing was changed", path(dir))));
    }
    // After `--reuse`, the folder `work` can hold another branch while `work/8` is a free name. `--root` can point into
    // one too. Inside the main checkout is allowed: some keep an ignored folder there.
    let near = dir.ancestors().find_map(|d| d.canonicalize().ok()).unwrap_or_default();
    match repo.linked.iter().find(|w| w.dir.canonicalize().is_ok_and(|d| near.starts_with(d))) {
        Some(outer) => {
            Err((Exit::Refused, format!("{} would be inside the worktree {}; nothing was changed", path(dir), path(&outer.dir))))
        }
        None => Ok(()),
    }
}

/// What keeps the builds apart, and what makes the next one cheaper.
fn hints(root: &Path) {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    for name in ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"] {
        if set(name).is_some_and(|v| Path::new(&v).is_absolute()) {
            println!("warning: {name} is set, so every worktree builds into that one folder; unset it here");
        }
    }
    if set("RUSTC_WRAPPER").is_none() {
        println!("hint: with sccache installed, export RUSTC_WRAPPER=sccache shares compiled dependencies across worktrees");
    }
    if cfg!(target_os = "macos") {
        println!("hint: add {} to System Settings > Spotlight > Search Privacy so it skips build output", path(root));
    }
}

fn remove(branch: &str) -> Result<(), Stop> {
    let repo = Repo::read()?;
    let found = repo.folder_of(branch)?;
    let dir = &found.dir;
    if found.locked {
        return Err((Exit::Refused, format!("{} is locked (git worktree unlock); nothing was changed", path(dir))));
    }
    // A folder somebody deleted by hand has nothing to lose: git then only forgets it.
    if dir.exists() {
        clean(dir)?;
    }
    let mut cmd = git(&repo.main.dir);
    cmd.args(["worktree", "remove", "--"]).arg(dir);
    output(cmd).map_err(|e| (Exit::ApplyFailed, format!("could not remove {}: {e}", path(dir))))?;
    // `work/8` leaves `work` behind. Only empty folders go, and only under the default root.
    let root = default_root(&repo.main.dir);
    if dir.starts_with(&root) {
        for parent in dir.ancestors().skip(1).take_while(|d| *d != root) {
            if fs::remove_dir(parent).is_err() {
                break;
            }
        }
    }
    println!("removed: {}", path(dir));
    println!("kept: the branch {}", show(branch));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_list_of_worktrees() {
        let text = "worktree /r/main\0HEAD aa\0branch refs/heads/main\0\0\
                    worktree /r/a b\nc\0HEAD bb\0branch refs/heads/work/8\0locked on a stick\0\0\
                    worktree /r/d\0HEAD cc\0detached\0\0";
        let tree = |dir: &str, branch: Option<&str>, locked| Worktree { dir: dir.into(), branch: branch.map(Into::into), locked };
        assert_eq!(
            parse_list(text),
            vec![tree("/r/main", Some("main"), false), tree("/r/a b\nc", Some("work/8"), true), tree("/r/d", None, false)]
        );
        assert_eq!(parse_list(""), vec![]);
    }

    #[test]
    fn a_name_that_could_leave_the_root_or_be_an_option_is_not_plain() {
        for name in ["work/8-auto", "v1.2_x"] {
            assert!(plain(name), "{name}");
        }
        for name in ["", "../x", "a/../b", "-f", "a b", "a\nb", "é", "a~1", "@{-1}"] {
            assert!(!plain(name), "{name}");
        }
    }

    #[test]
    fn the_default_root_is_beside_the_main_checkout() {
        assert_eq!(default_root(Path::new("/src/erk")), Path::new("/src/erk.worktrees"));
    }

    #[test]
    fn the_root_of_a_folder_is_above_a_branch_with_a_slash() {
        let root = |dir: &str| root_of(Path::new("/src/erk"), Path::new(dir));
        assert_eq!(root("/src/erk.worktrees/work/8"), Path::new("/src/erk.worktrees"));
        assert_eq!(root("/elsewhere/x"), Path::new("/elsewhere"));
    }
}
