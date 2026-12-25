//! Runs `git`: reads the repository being checked, and fetches the template into a scratch folder.
//!
//! The repository is only read: no command here writes to it (`worktree.rs` does, through `git` and `run`), and `GIT_OPTIONAL_LOCKS=0` keeps git from refreshing its
//! index. The template is cloned without file contents (`--filter=blob:none`), and the few files needed are fetched in
//! one batch, so the work grows with those files, not with the template.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::labels::show;

/// At most this many objects are named on one command line.
const BATCH: usize = 500;

/// `git` with an environment that cannot point it at another repository, prompt for a password or take a lock.
pub(crate) fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(["-c", "core.quotePath=false"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_NAMESPACE")
        .stdin(Stdio::null());
    cmd
}

pub(crate) fn run(mut cmd: Command) -> Result<String, String> {
    text(cmd.output().map_err(|e| format!("cannot run git: {e}"))?)
}

/// What a finished `git` printed, or why it failed.
pub(crate) fn text(out: Output) -> Result<String, String> {
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said.trim();
        return Err(if said.is_empty() { format!("git {}", out.status) } else { show(&said.lines().collect::<Vec<_>>().join("; ")) });
    }
    String::from_utf8(out.stdout).map_err(|_| "git printed text that is not UTF-8".to_string())
}

/// The top folder of the work tree that holds `dir`.
pub(crate) fn top_level(dir: &Path) -> Result<PathBuf, String> {
    let mut cmd = git(dir);
    cmd.args(["rev-parse", "--show-toplevel"]);
    run(cmd).map(|s| PathBuf::from(s.trim_end_matches('\n')))
}

/// Whether the repository has only part of its history.
pub(crate) fn is_shallow(dir: &Path) -> Result<bool, String> {
    let mut cmd = git(dir);
    cmd.args(["rev-parse", "--is-shallow-repository"]);
    Ok(run(cmd)?.trim() == "true")
}

/// The subject of each commit without a parent reachable from `HEAD`: a repository made by `scaffold.py` has one.
pub(crate) fn root_subjects(dir: &Path) -> Result<Vec<String>, String> {
    let mut cmd = git(dir);
    cmd.args(["log", "--max-parents=0", "--format=%s", "HEAD"]);
    Ok(run(cmd)?.lines().map(str::to_string).collect())
}

/// A URL as it may be printed: a user part, which can hold a token, is left out.
pub(crate) fn redact(url: &str) -> String {
    let shown = match url.split_once("://") {
        Some((scheme, rest)) => {
            let end = rest.find('/').unwrap_or(rest.len());
            match rest[..end].rfind('@') {
                Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
                None => url.to_string(),
            }
        }
        None => url.to_string(),
    };
    show(&shown)
}

/// A folder of its own under the system's temporary folder, removed when dropped.
pub(crate) struct Scratch(PathBuf);

impl Scratch {
    #[expect(
        clippy::disallowed_methods,
        reason = "a clone or a download needs a scratch folder; tests set TMPDIR under CARGO_TARGET_TMPDIR"
    )]
    pub(crate) fn new() -> Result<Self, String> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let dir = std::env::temp_dir().join(format!("repo-upkeep-{}-{nanos}", std::process::id()));
        fs::create_dir(&dir).map_err(|e| format!("cannot make a scratch folder {}: {e}", dir.display()))?;
        Ok(Self(dir))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One blob of the template: a file at a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Version {
    pub(crate) commit: String,
    pub(crate) oid: String,
}

/// A file of the template at a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct File {
    pub(crate) path: String,
    pub(crate) oid: String,
    pub(crate) executable: bool,
}

/// The template, cloned without file contents into a scratch folder.
pub(crate) struct Template {
    dir: PathBuf,
    _scratch: Scratch,
}

impl Template {
    /// Clones `url` (a URL or a path, as `git clone` takes it). Its default branch is `HEAD`.
    pub(crate) fn clone(url: &str) -> Result<Self, String> {
        if url.starts_with('-') {
            return Err(format!("{} is not a repository URL", redact(url)));
        }
        let scratch = Scratch::new()?;
        let dir = scratch.0.join("template.git");
        let mut cmd = git(&scratch.0);
        // A local path ignores the filter, with a warning, and has every object already.
        cmd.args(["clone", "--quiet", "--bare", "--filter=blob:none", "--", url]).arg(&dir);
        run(cmd).map_err(|e| format!("cannot fetch the template {}: {e}", redact(url)))?;
        Ok(Self { dir, _scratch: scratch })
    }

    fn git(&self) -> Command {
        git(&self.dir)
    }

    /// The full name of a commit, or `None` if the template has no such commit.
    pub(crate) fn commit(&self, rev: &str) -> Option<String> {
        if rev.starts_with('-') {
            return None;
        }
        let mut cmd = self.git();
        cmd.args(["rev-parse", "--verify", "--quiet", "--end-of-options", &format!("{rev}^{{commit}}")]);
        run(cmd).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    /// The files under `paths` at `commit`, each with its blob and mode.
    pub(crate) fn files(&self, commit: &str, paths: &[&str]) -> Result<Vec<File>, String> {
        let mut cmd = self.git();
        cmd.args(["ls-tree", "-r", "-z", "--full-tree", commit, "--"]).args(paths);
        let text = run(cmd)?;
        let mut files = Vec::new();
        for entry in text.split('\0').filter(|e| !e.is_empty()) {
            let (meta, path) = entry.split_once('\t').ok_or_else(|| format!("git ls-tree printed {}", show(entry)))?;
            let fields: Vec<&str> = meta.split(' ').collect();
            if let [mode @ ("100644" | "100755"), "blob", oid] = fields[..] {
                files.push(File { path: path.to_string(), oid: oid.to_string(), executable: mode == "100755" });
            }
        }
        Ok(files)
    }

    /// Every version of each file under `paths` that a commit up to `head` wrote, newest first, by path.
    pub(crate) fn history(&self, head: &str, paths: &[&str]) -> Result<Vec<(String, Version)>, String> {
        let mut cmd = self.git();
        cmd.args(["log", "--no-renames", "--diff-merges=first-parent", "--raw", "--no-abbrev", "--format=commit\t%H", head, "--"])
            .args(paths);
        let text = run(cmd)?;
        let mut out = Vec::new();
        let mut commit = "";
        for line in text.lines() {
            if let Some(c) = line.strip_prefix("commit\t") {
                commit = c;
            } else if let Some(raw) = line.strip_prefix(':') {
                let Some((meta, path)) = raw.split_once('\t') else { continue };
                let fields: Vec<&str> = meta.split(' ').collect();
                if let [_, "100644" | "100755", _, oid, _] = fields[..] {
                    out.push((path.to_string(), Version { commit: commit.to_string(), oid: oid.to_string() }));
                }
            }
        }
        Ok(out)
    }

    /// The contents of the blobs, fetched first in batches: one request each, not one per file.
    pub(crate) fn read(&self, oids: &BTreeSet<String>) -> Result<Vec<(String, Vec<u8>)>, String> {
        let oids: Vec<&String> = oids.iter().collect();
        for batch in oids.chunks(BATCH) {
            let mut cmd = self.git();
            cmd.args(["fetch", "--quiet", "--no-tags", "--no-write-fetch-head", "origin"]).args(batch.iter().map(|s| s.as_str()));
            run(cmd).map_err(|e| format!("cannot fetch the template's files: {e}"))?;
        }
        let mut out = Vec::new();
        for batch in oids.chunks(BATCH) {
            out.extend(self.cat_batch(batch)?);
        }
        Ok(out)
    }

    /// What git calls a blob with these bytes. Nothing is stored.
    pub(crate) fn hash(&self, bytes: &[u8]) -> Result<String, String> {
        let mut cmd = self.git();
        cmd.args(["hash-object", "--stdin"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("cannot run git: {e}"))?;
        // git prints nothing before it has read all of its input, so writing first cannot block.
        let written = child.stdin.take().ok_or("git hash-object has no input")?.write_all(bytes);
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if written.is_err() || !out.status.success() || !hex_name(&name) {
            return Err(format!("git hash-object {}: {}", out.status, show(String::from_utf8_lossy(&out.stderr).trim())));
        }
        Ok(name)
    }

    fn cat_batch(&self, oids: &[&String]) -> Result<Vec<(String, Vec<u8>)>, String> {
        let mut cmd = self.git();
        cmd.args(["cat-file", "--batch"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("cannot run git: {e}"))?;
        let input: String = oids.iter().flat_map(|o| [o.as_str(), "\n"]).collect();
        // A batch's names fit in a pipe's buffer, so writing all of them before reading cannot block.
        let mut stdin = child.stdin.take().ok_or("git cat-file has no input")?;
        stdin.write_all(input.as_bytes()).map_err(|e| format!("cannot write to git cat-file: {e}"))?;
        drop(stdin);
        let mut bytes = Vec::new();
        child.stdout.take().ok_or("git cat-file has no output")?.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        let status = child.wait().map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!("git cat-file {status}"));
        }
        parse_batch(&bytes)
    }
}

fn hex_name(name: &str) -> bool {
    name.len() >= 40 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `git cat-file --batch` output: `<oid> blob <size>\n<contents>\n` for each object.
fn parse_batch(mut bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let end = bytes.iter().position(|&b| b == b'\n').ok_or("git cat-file: a header without an end")?;
        let header = String::from_utf8_lossy(&bytes[..end]).into_owned();
        let fields: Vec<&str> = header.split(' ').collect();
        let [oid, "blob", size] = fields[..] else {
            return Err(format!("git cat-file: {}", show(&header)));
        };
        let size: usize = size.parse().map_err(|_| format!("git cat-file: {}", show(&header)))?;
        let rest = &bytes[end + 1..];
        if rest.len() < size + 1 {
            return Err("git cat-file: the output ended early".to_string());
        }
        out.push((oid.to_string(), rest[..size].to_vec()));
        bytes = &rest[size + 1..];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_printed_url_has_no_user_part() {
        assert_eq!(redact("https://user:secret@github.com/o/r.git"), "https://github.com/o/r.git");
        assert_eq!(redact("https://github.com/o/r@x"), "https://github.com/o/r@x");
        assert_eq!(redact("/some/path"), "/some/path");
    }

    #[test]
    fn reads_cat_file_batch_output() {
        let got = parse_batch(b"aa blob 3\nx\ny\nbb blob 0\n\n").unwrap();
        assert_eq!(got, vec![("aa".to_string(), b"x\ny".to_vec()), ("bb".to_string(), Vec::new())]);
        assert!(parse_batch(b"aa missing\n").is_err());
        assert!(parse_batch(b"aa blob 9\nshort\n").is_err());
    }
}
