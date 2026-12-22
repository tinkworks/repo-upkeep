//! `template status`: which files a tool made from the template (the new-tool skill's `scaffold.py`) no longer has in
//! the template's current form.
//!
//! What a tool shares with the template, and how each file is compared, follows rust-build's own scripts:
//! `scaffold.py` (`KEEP`, the `files/` it fills in, the pinned tools) and `releases.py` (`FILES`, `GONE`, and `check`,
//! which ignores action pins). Each file is matched against every version the template has had, so a file that is an
//! older version of the template's is told apart from one this repository changed.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use clap::{Args as ClapArgs, Subcommand};

use crate::Exit;
use crate::git::{self, Template, Version};
use crate::labels::show;

/// The template every tool is scaffolded from.
const TEMPLATE: &str = "https://github.com/tinkworks/rust-build.git";
/// `scaffold.py`'s `KEEP`: files a tool has as the template has them, after `strip.py` drops every component.
const KEEP: [&str; 5] = [".shellcheckrc", "CLAUDE.md", "LICENSE-FSL.md", "rust-toolchain.toml", "rustfmt.toml"];
/// Also kept, moved one folder up, with the edits `scaffold.py` makes for the move. The third is from `scaffold.py`
/// before rust-build 99930eb, for the template's versions that still ran `scripts/ci/tools.sh`.
const PINNED_BINARY: (&str, &str) = ("scripts/ci/pinned-binary.sh", "scripts/pinned-binary.sh");
const PINNED_BINARY_EDITS: &[(&str, &str)] = &[
    ("bin=$(scripts/ci/pinned-binary.sh owner/name)", "bin=$(scripts/pinned-binary.sh owner/name)"),
    ("cd \"$(dirname \"$0\")/../..\"", "cd \"$(dirname \"$0\")/..\""),
    (
        "version=$(scripts/ci/tools.sh version \"$name\")\n",
        "version=$(awk -v n=\"$name\" '$1 == n { print $2 }' ci/tools.txt)\n\
         [[ -n \"$version\" ]] || { echo \"$name: not in ci/tools.txt\" >&2; exit 1; }\n",
    ),
];
/// What a new tool starts with; `{{...}}` is filled in by `scaffold.py`, and `.in` is dropped from a name.
const FILES: &str = ".claude/skills/new-tool/files/";
/// Under `FILES`, what each tool rewrites as its own (the skill's steps 3 and 4): not compared.
const STARTING_POINTS: [&str; 5] = ["AGENTS.md", "Cargo.toml", "README.md", "src/", "tests/"];
/// `releases.py`'s `FILES`: what every tool releases with, compared only in a tool that has any of them.
const RELEASE: [(&str, &str); 3] = [
    (".claude/skills/new-tool/release/RELEASING.md", "RELEASING.md"),
    (".claude/skills/new-tool/release/release.yml", ".github/workflows/release.yml"),
    (".claude/skills/new-tool/release/green.yml", ".github/workflows/green.yml"),
];
/// What an older template wrote, and a tool no longer has: `releases.py`'s `GONE`, and the script that
/// `new-tool-check.sh` says ci-verdict replaced.
const GONE: [&str; 2] = ["scripts/bump-scope.py", "scripts/ci-result.sh"];
/// The pins, compared by tool and version, not as text: a tool pins only the tools it runs.
const TOOLS_TXT: &str = "ci/tools.txt";
const TOOLS_SHA256: &str = "ci/tools.sha256";
/// What `scaffold.py` names the first commit: `Scaffold from owner/name@<commit>`.
const RECORD: &str = "Scaffold from ";

#[derive(Subcommand)]
pub(crate) enum Command {
    /// List each file shared with the template that differs from the template's current form. Changes nothing.
    Status(StatusArgs),
}

#[derive(ClapArgs)]
pub(crate) struct StatusArgs {
    /// The template, as `git clone` takes it (a URL or a path). Its default branch is compared.
    #[arg(long, value_name = "URL", default_value = TEMPLATE)]
    template: String,
    /// A folder in the repository to check. Its working tree is read, never written.
    #[arg(long, value_name = "PATH", default_value = ".")]
    dir: PathBuf,
}

pub(crate) fn run(command: &Command) -> Exit {
    match command {
        Command::Status(args) => status(args),
    }
}

/// How the template's text becomes what a tool has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// Kept: every `strip:` marked line and block removed, then these exact edits.
    Kept(&'static [(&'static str, &'static str)]),
    /// Filled in: each `{{name}}` (not `${{`) stands for any text on its line.
    Filled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Tracked {
    /// The path in the template.
    from: String,
    /// The path in the tool.
    to: String,
    shape: Shape,
}

/// What a file of the tool must be: per line, the literal text between placeholders.
#[derive(Debug, PartialEq, Eq)]
struct Form(Vec<Vec<String>>);

impl Form {
    fn new(bytes: &[u8], shape: Shape) -> Self {
        let text = String::from_utf8_lossy(bytes);
        match shape {
            Shape::Kept(edits) => {
                let mut text = strip_markers(&text);
                for (old, new) in edits {
                    text = text.replace(old, new);
                }
                Self(text.split('\n').map(|l| vec![l.to_string()]).collect())
            }
            Shape::Filled => Self(text.split('\n').map(placeholders).collect()),
        }
    }

    fn matches(&self, have: &[u8]) -> bool {
        let Ok(have) = std::str::from_utf8(have) else { return false };
        let lines: Vec<&str> = have.split('\n').collect();
        lines.len() == self.0.len() && self.0.iter().zip(lines).all(|(parts, line)| line_matches(parts, line))
    }
}

/// The text without what `strip.py --drop <every component>` removes: a line holding `strip:<name>`, and a block
/// from `strip:<name> begin` to `strip:<name> end`, both marker lines with it. Blocks nest.
fn strip_markers(text: &str) -> String {
    let mut depth = 0usize;
    let mut out = Vec::new();
    for line in text.split('\n') {
        match marker(line) {
            Some(Marker::Begin) => depth += 1,
            Some(Marker::End) => depth = depth.saturating_sub(1),
            None if depth == 0 => out.push(line),
            Some(Marker::Line) | None => {}
        }
    }
    out.join("\n")
}

enum Marker {
    Line,
    Begin,
    End,
}

/// `strip.py`'s `MARKER`, its first match on the line.
fn marker(line: &str) -> Option<Marker> {
    let mut rest = line;
    while let Some(at) = rest.find("strip:") {
        let after = &rest[at + "strip:".len()..];
        let name_len = after.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')).unwrap_or(after.len());
        if after.starts_with(|c: char| c.is_ascii_lowercase()) {
            let tail = &after[name_len..];
            let word = tail.trim_start();
            if word.len() < tail.len() {
                for (w, kind) in [("begin", Marker::Begin), ("end", Marker::End)] {
                    if word.strip_prefix(w).is_some_and(|r| r.is_empty() || r.starts_with(char::is_whitespace)) {
                        return Some(kind);
                    }
                }
            }
            return Some(Marker::Line);
        }
        rest = after;
    }
    None
}

/// A line of a filled-in file split at its `{{name}}` placeholders, as `scaffold.py` finds them.
fn placeholders(line: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let (mut literal, mut from) = (0, 0);
    while let Some(offset) = line[from..].find("{{") {
        let at = from + offset;
        let end = line[at + 2..].find("}}").map(|n| at + 2 + n).filter(|&end| {
            let name = &line[at + 2..end];
            !line[..at].ends_with('$') && !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || "_:./-".contains(c))
        });
        if let Some(end) = end {
            parts.push(line[literal..at].to_string());
            literal = end + 2;
            from = end + 2;
        } else {
            from = at + 2;
        }
    }
    parts.push(line[literal..].to_string());
    parts
}

/// Whether `line` is the literal `parts` with any text between them.
fn line_matches(parts: &[String], line: &str) -> bool {
    let [first, middle @ .., last] = parts else { return parts.first().is_some_and(|p| p == line) };
    if line.len() < first.len() + last.len() || !line.starts_with(first.as_str()) || !line.ends_with(last.as_str()) {
        return false;
    }
    let mut rest = &line[first.len()..line.len() - last.len()];
    for part in middle {
        match rest.find(part.as_str()) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    true
}

/// The first pin of each tool in a `ci/tools.txt`: `name version [crate]`, `#` starts a comment line.
fn pins(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if let [name, version, ..] = fields[..]
            && !out.iter().any(|(n, _)| n == name)
        {
            out.push((name.to_string(), version.to_string()));
        }
    }
    out
}

/// The `ci/tools.sha256` lines of one tool's release archives at one version, as `releases.py pin` copies them.
fn sums(text: &str, name: &str, version: &str) -> BTreeSet<String> {
    let suffix = format!("-v{version}.tar.gz");
    text.lines()
        .filter(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let [sha, file] = fields[..] else { return false };
            let middle = file.strip_prefix(name).and_then(|f| f.strip_prefix('-')).and_then(|f| f.strip_suffix(&suffix));
            sha.len() == 64
                && sha.bytes().all(|b| b.is_ascii_hexdigit())
                && middle.is_some_and(|m| !m.is_empty() && m.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)))
        })
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

fn version_key(version: &str) -> Option<Vec<u64>> {
    version.trim_start_matches('v').split('.').map(|p| p.parse().ok()).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// The template has it; this repository doesn't.
    Missing,
    /// It is an older version of the template's: the template changed, this repository hasn't taken it.
    Behind,
    /// This repository changed its copy; the template hasn't changed it since the copy was made.
    Changed,
    /// This repository changed its copy, and the template changed it too.
    Both,
    /// This repository changed its copy; whether the template changed it too is not recorded.
    Differs,
    /// A pin at an older version than the template's.
    Older,
    /// A file the template's tools no longer have.
    LeftOver,
}

impl State {
    fn word(self) -> &'static str {
        match self {
            State::Missing => "missing",
            State::Behind => "behind",
            State::Changed => "changed",
            State::Both => "both",
            State::Differs => "differs",
            State::Older => "older",
            State::LeftOver => "left-over",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Finding {
    state: State,
    path: String,
    detail: String,
}

/// The file in the template commit the copy was made from.
#[derive(Clone, Copy)]
enum Then<'a> {
    /// Which commit that was is not known.
    Unknown,
    /// The template had no such file then.
    Absent,
    Was(&'a Form),
}

/// What the template had of one file: now, at every commit that wrote it (newest first), and when the copy was made.
struct Versions<'a> {
    now: &'a Form,
    history: Vec<(&'a str, &'a Form)>,
    then: Then<'a>,
    base: &'a str,
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// The one line for a file, or `None` when it is as the template has it now.
fn compare(path: &str, have: Option<&[u8]>, v: &Versions) -> Option<Finding> {
    let found = |state: State, detail: String| Some(Finding { state, path: path.to_string(), detail });
    let Some(have) = have else {
        let detail = match v.then {
            Then::Absent => format!("the template added it after {}", short(v.base)),
            _ => "the template has it".to_string(),
        };
        return found(State::Missing, detail);
    };
    if v.now.matches(have) {
        return None;
    }
    if let Some((commit, _)) = v.history.iter().find(|(_, form)| *form != v.now && form.matches(have)) {
        return found(State::Behind, format!("the template's version of {}; the template has changed it since", short(commit)));
    }
    match v.then {
        Then::Was(then) if then == v.now => {
            found(State::Changed, format!("changed here; the template has not changed it since {}", short(v.base)))
        }
        Then::Was(_) => found(State::Both, format!("changed here, and the template changed it after {}", short(v.base))),
        Then::Absent => found(State::Differs, format!("changed here; the template had no such file at {}", short(v.base))),
        Then::Unknown => found(State::Differs, "changed here; not recorded whether the template changed it too".to_string()),
    }
}

/// The pins of `ci/tools.txt` and `ci/tools.sha256` against the template's.
fn compare_pins(have_txt: &str, have_sums: &str, want_txt: &str, want_sums: &str) -> Vec<Finding> {
    let want = pins(want_txt);
    let mut out = Vec::new();
    for (name, have) in pins(have_txt) {
        let finding = |state, detail| Finding { state, path: TOOLS_TXT.to_string(), detail };
        let Some((_, want)) = want.iter().find(|(n, _)| *n == name) else {
            out.push(finding(State::Differs, format!("{} {}; the template pins no {}", show(&name), show(&have), show(&name))));
            continue;
        };
        if have != *want {
            let older = matches!((version_key(&have), version_key(want)), (Some(h), Some(w)) if h < w);
            let state = if older { State::Older } else { State::Differs };
            out.push(finding(state, format!("{} {}; the template pins {want}", show(&name), show(&have))));
        } else if sums(have_sums, &name, &have) != sums(want_sums, &name, want) {
            out.push(Finding {
                state: State::Differs,
                path: TOOLS_SHA256.to_string(),
                detail: format!("the sums for {} {have} are not the template's", show(&name)),
            });
        }
    }
    out
}

/// The template commit the repository was copied from, as its first commit names it.
enum Record {
    Commit(String),
    Unknown(String),
}

fn record(subjects: &[String]) -> Record {
    let found: BTreeSet<&str> = subjects
        .iter()
        .filter_map(|s| s.strip_prefix(RECORD))
        .filter_map(|s| s.rsplit_once('@'))
        .map(|(_, commit)| commit.trim())
        .filter(|c| (7..=40).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect();
    match found.len() {
        1 => Record::Commit(found.into_iter().collect()),
        0 => Record::Unknown(format!("no first commit is named \"{RECORD}owner/name@<commit>\"")),
        _ => Record::Unknown("more than one first commit names a template commit".to_string()),
    }
}

fn fail(exit: Exit, message: &str) -> Exit {
    eprintln!("repo-upkeep: {message}");
    exit
}

/// A file of the repository, or `None` if it has none.
fn read_here(root: &Path, path: &str) -> Result<Option<Vec<u8>>, String> {
    match fs::read(root.join(path)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {path}: {e}")),
    }
}

fn status(args: &StatusArgs) -> Exit {
    let root = match git::top_level(&args.dir) {
        Ok(root) => root,
        Err(e) => return fail(Exit::BadInput, &format!("{} is not in a git repository: {e}", args.dir.display())),
    };
    if root.join(".template.toml").exists() {
        return fail(
            Exit::BadInput,
            "this repository is a whole copy of the template (it has .template.toml); status compares only tools made by \
             the new-tool skill so far, and the template's scripts/template/update.sh answers for a whole copy",
        );
    }
    let record = match git::is_shallow(&root) {
        Ok(true) => Record::Unknown("a shallow clone has no first commit to read".to_string()),
        Ok(false) => match git::root_subjects(&root) {
            Ok(subjects) => record(&subjects),
            Err(e) => return fail(Exit::BadInput, &format!("cannot read the history of {}: {e}", root.display())),
        },
        Err(e) => return fail(Exit::BadInput, &format!("cannot read {}: {e}", root.display())),
    };
    if matches!(record, Record::Unknown(_)) && !KEEP.iter().any(|p| root.join(p).exists()) {
        return fail(
            Exit::BadInput,
            "nothing here came from the template: no first commit names it, and none of the files a tool keeps is here",
        );
    }
    let template = match Template::clone(&args.template) {
        Ok(t) => t,
        Err(e) => return fail(Exit::CannotRead, &e),
    };
    let Some(head) = template.commit("HEAD") else {
        return fail(Exit::CannotRead, &format!("the template {} has no default branch", git::redact(&args.template)));
    };
    println!("template: {} at {}", git::redact(&args.template), short(&head));
    let base = match &record {
        Record::Commit(c) => {
            let full = template.commit(c);
            match &full {
                Some(full) => println!("copied from: {} (named by the first commit)", short(full)),
                None => println!("copied from: not known: the first commit names {c}, which the template does not have"),
            }
            full
        }
        Record::Unknown(why) => {
            println!("copied from: not known: {why}");
            None
        }
    };
    match compare_all(&template, &head, base.as_deref(), &root) {
        Ok(findings) => report(&findings, &head),
        Err((exit, e)) => fail(exit, &e),
    }
}

fn report(findings: &[Finding], head: &str) -> Exit {
    for f in findings {
        println!("{:<9} {}: {}", f.state.word(), show(&f.path), f.detail);
    }
    if findings.is_empty() {
        println!("no difference: every file shared with the template is as the template has it at {}", short(head));
        Exit::Ok
    } else {
        println!("{} differ from the template at {}; nothing was changed", findings.len(), short(head));
        Exit::Differs
    }
}

/// Which files are compared: the kept ones, the filled-in ones the template has now, and the release files if this
/// repository releases (it has any of them).
fn tracked(files_now: &[(String, String)], releases: bool) -> Vec<Tracked> {
    let mut out: Vec<Tracked> =
        KEEP.iter().map(|p| Tracked { from: (*p).to_string(), to: (*p).to_string(), shape: Shape::Kept(&[]) }).collect();
    out.push(Tracked { from: PINNED_BINARY.0.to_string(), to: PINNED_BINARY.1.to_string(), shape: Shape::Kept(PINNED_BINARY_EDITS) });
    for (path, _) in files_now {
        let Some(rel) = path.strip_prefix(FILES) else { continue };
        let rel = rel.strip_suffix(".in").unwrap_or(rel);
        if STARTING_POINTS.iter().any(|s| if s.ends_with('/') { rel.starts_with(s) } else { rel == *s }) {
            continue;
        }
        out.push(Tracked { from: path.clone(), to: rel.to_string(), shape: Shape::Filled });
    }
    if releases {
        out.extend(RELEASE.iter().map(|(from, to)| Tracked { from: (*from).to_string(), to: (*to).to_string(), shape: Shape::Filled }));
    }
    out
}

fn compare_all(template: &Template, head: &str, base: Option<&str>, root: &Path) -> Result<Vec<Finding>, (Exit, String)> {
    let cannot = |e: String| (Exit::CannotRead, format!("cannot read the template: {e}"));
    let mut wanted: Vec<&str> = KEEP.to_vec();
    wanted.extend([PINNED_BINARY.0, FILES, TOOLS_TXT, TOOLS_SHA256]);
    wanted.extend(RELEASE.iter().map(|(from, _)| *from));
    let now = template.files(head, &wanted).map_err(cannot)?;
    if !now.iter().any(|(p, _)| p.starts_with(FILES)) {
        return Err((Exit::BadInput, "the template has no new-tool skill files; is it the template?".to_string()));
    }
    let then = match base {
        Some(base) => template.files(base, &wanted).map_err(cannot)?,
        None => Vec::new(),
    };
    let history = template.history(head, &wanted).map_err(cannot)?;
    let oids: BTreeSet<String> =
        now.iter().chain(&then).map(|(_, o)| o.clone()).chain(history.iter().map(|(_, v)| v.oid.clone())).collect();
    let blobs: HashMap<String, Vec<u8>> = template.read(&oids).map_err(cannot)?.into_iter().collect();
    let blob = |oid: &str| blobs.get(oid).ok_or_else(|| (Exit::CannotRead, format!("the template's object {oid} was not fetched")));
    let here = |path: &str| read_here(root, path).map_err(|e| (Exit::BadInput, e));

    let releases = RELEASE.iter().map(|(_, to)| here(to).map(|b| b.is_some())).collect::<Result<Vec<_>, _>>()?.contains(&true);
    if !releases {
        println!("note: no release files here, so RELEASING.md and the release workflows are not compared");
    }
    let mut findings = Vec::new();
    for t in tracked(&now, releases) {
        let Some((_, now_oid)) = now.iter().find(|(p, _)| *p == t.from) else { continue };
        let now_form = Form::new(blob(now_oid)?, t.shape);
        let then_form = match then.iter().find(|(p, _)| *p == t.from) {
            Some((_, oid)) => Some(Form::new(blob(oid)?, t.shape)),
            None => None,
        };
        let mut past = Vec::new();
        for (path, Version { commit, oid }) in &history {
            if *path == t.from {
                past.push((commit.as_str(), Form::new(blob(oid)?, t.shape)));
            }
        }
        let versions = Versions {
            now: &now_form,
            history: past.iter().map(|(c, f)| (*c, f)).collect(),
            then: match (base, &then_form) {
                (None, _) => Then::Unknown,
                (Some(_), None) => Then::Absent,
                (Some(_), Some(form)) => Then::Was(form),
            },
            base: base.unwrap_or_default(),
        };
        findings.extend(compare(&t.to, here(&t.to)?.as_deref(), &versions));
    }
    let text = |path: &str| -> Result<String, (Exit, String)> {
        match now.iter().find(|(p, _)| p == path) {
            Some((_, oid)) => Ok(String::from_utf8_lossy(blob(oid)?).into_owned()),
            None => Ok(String::new()),
        }
    };
    match here(TOOLS_TXT)? {
        Some(have) => {
            let have_sums = here(TOOLS_SHA256)?.unwrap_or_default();
            findings.extend(compare_pins(
                &String::from_utf8_lossy(&have),
                &String::from_utf8_lossy(&have_sums),
                &text(TOOLS_TXT)?,
                &text(TOOLS_SHA256)?,
            ));
        }
        None => findings.push(Finding { state: State::Missing, path: TOOLS_TXT.to_string(), detail: "the template has it".to_string() }),
    }
    for path in GONE {
        if here(path)?.is_some() {
            findings.push(Finding {
                state: State::LeftOver,
                path: path.to_string(),
                detail: "the template's tools no longer have it".to_string(),
            });
        }
    }
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(text: &str) -> Form {
        Form::new(text.as_bytes(), Shape::Kept(&[]))
    }

    fn filled(text: &str) -> Form {
        Form::new(text.as_bytes(), Shape::Filled)
    }

    #[test]
    fn strips_marked_lines_and_nested_blocks() {
        let text = "a\nb # strip:web\n# strip:fuzz begin\nc\n<!-- strip:x begin -->\nd\n<!-- strip:x end -->\n# strip:fuzz end\ne\n";
        assert_eq!(strip_markers(text), "a\ne\n");
        // `end-to-end` is a word of the text, not the block's end: a line marker.
        assert_eq!(strip_markers("a\n# strip:web end-to-end tests\nb"), "a\nb");
        assert_eq!(strip_markers("strip: not a marker\nstrip:Upper\n"), "strip: not a marker\nstrip:Upper\n");
    }

    #[test]
    fn a_kept_file_is_compared_after_the_strip_and_the_edits() {
        let form = Form::new(b"x # strip:desktop\ncd \"$(dirname \"$0\")/../..\"\n", Shape::Kept(PINNED_BINARY_EDITS));
        assert!(form.matches(b"cd \"$(dirname \"$0\")/..\"\n"));
        assert!(!form.matches(b"cd \"$(dirname \"$0\")/../..\"\n"));
        assert!(kept("a {{b}}\n").matches(b"a {{b}}\n"));
        assert!(!kept("a {{b}}\n").matches(b"a b\n"));
    }

    #[test]
    fn a_placeholder_stands_for_any_text_on_its_line() {
        let form = filled("uses: {{action:actions/checkout}}\nname = \"{{bin}}\" # {{about}}.\nrun: ${{ github.sha }}\n");
        assert!(form.matches(b"uses: actions/checkout@0123 # v4\nname = \"tool\" # Answers.\nrun: ${{ github.sha }}\n"));
        assert!(!form.matches(b"uses: actions/checkout@0123 # v4\nname = \"tool\" # Answers\nrun: ${{ github.sha }}\n"));
        assert!(!form.matches(b"uses: x\nname = \"tool\" # Answers.\nrun: ${{ other }}\n"));
        assert!(!form.matches(b"uses: x\nname = \"tool\" # Answers.\n"), "a line fewer");
        assert!(filled("{{a}}{{b}}").matches(b""));
        assert!(!filled("xy{{x}}yx").matches(b"xyx"), "the two ends cannot overlap");
        assert!(!filled("a").matches(&[0xff]), "not UTF-8");
    }

    #[test]
    fn placeholders_are_the_ones_scaffold_fills() {
        assert_eq!(placeholders("a {{tool:x}} b"), vec!["a ", " b"]);
        assert_eq!(placeholders("${{ x }} {{ y }}"), vec!["${{ x }} {{ y }}"]);
        assert_eq!(placeholders("{{open"), vec!["{{open"]);
    }

    fn versions<'a>(now: &'a Form, history: &[(&'a str, &'a Form)], then: Then<'a>) -> Versions<'a> {
        Versions { now, history: history.to_vec(), then, base: "b0b0b0b0b0b0b0b0" }
    }

    #[test]
    fn tells_behind_from_changed_from_both() {
        let (old, new) = (kept("old\n"), kept("new\n"));
        let history = [("c2c2c2c2c2c2c2", &new), ("c1c1c1c1c1c1c1", &old)];
        let state = |have: Option<&[u8]>, then| compare("f", have, &versions(&new, &history, then)).map(|f| f.state);
        assert_eq!(state(Some(b"new\n"), Then::Was(&old)), None);
        assert_eq!(state(Some(b"old\n"), Then::Was(&old)), Some(State::Behind));
        assert_eq!(state(Some(b"old\n"), Then::Unknown), Some(State::Behind), "an older version needs no record");
        assert_eq!(state(Some(b"mine\n"), Then::Was(&old)), Some(State::Both));
        assert_eq!(state(Some(b"mine\n"), Then::Was(&new)), Some(State::Changed));
        assert_eq!(state(Some(b"mine\n"), Then::Unknown), Some(State::Differs));
        assert_eq!(state(Some(b"mine\n"), Then::Absent), Some(State::Differs));
        assert_eq!(state(None, Then::Was(&old)), Some(State::Missing));
        let added = compare("f", None, &versions(&new, &history, Then::Absent)).unwrap();
        assert_eq!(added.detail, "the template added it after b0b0b0b0b0b0");
        let behind = compare("f", Some(b"old\n"), &versions(&new, &history, Then::Unknown)).unwrap();
        assert!(behind.detail.contains("c1c1c1c1c1c1"), "{behind:?}");
    }

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn pins_older_newer_unknown_and_sums() {
        let want = "# c\nlock-rules 0.5.1 -\nrepo-rules 0.5.1 -\nrepo-rules 9.9.9 -\nzz 1.0.0 -\n";
        let want_sums =
            format!("# c\n{SHA_A}  lock-rules-x86_64-unknown-linux-gnu-v0.5.1.tar.gz\n{SHA_A}  repo-rules-x86_64-v0.5.1.tar.gz\n");
        let have = "# mine\nlock-rules 0.2.0 -\nrepo-rules 0.5.1 -\nzz 1.1.0\nother 1.0.0 -\n";
        let have_sums = format!("{SHA_B}  repo-rules-x86_64-v0.5.1.tar.gz\n");
        let got = compare_pins(have, &have_sums, want, &want_sums);
        let lines: Vec<(State, &str, &str)> = got.iter().map(|f| (f.state, f.path.as_str(), f.detail.as_str())).collect();
        assert_eq!(
            lines,
            vec![
                (State::Older, "ci/tools.txt", "lock-rules 0.2.0; the template pins 0.5.1"),
                (State::Differs, "ci/tools.sha256", "the sums for repo-rules 0.5.1 are not the template's"),
                (State::Differs, "ci/tools.txt", "zz 1.1.0; the template pins 1.0.0"),
                (State::Differs, "ci/tools.txt", "other 1.0.0; the template pins no other"),
            ]
        );
        assert_eq!(compare_pins(want, &want_sums, want, &want_sums), vec![]);
        assert!(compare_pins("v 0.10.0\n", "", "v 0.9.0\n", "").iter().all(|f| f.state == State::Differs), "numbers, not text");
    }

    #[test]
    fn the_first_commit_names_the_template_commit() {
        let subjects = |s: &[&str]| s.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        assert!(matches!(record(&subjects(&["Scaffold from kaeawc/rust-build@d578df60b492"])), Record::Commit(c) if c == "d578df60b492"));
        for unknown in [&["First"][..], &["Scaffold from x@nothex"], &["Scaffold from a@1234567", "Scaffold from a@7654321"]] {
            assert!(matches!(record(&subjects(unknown)), Record::Unknown(_)), "{unknown:?}");
        }
    }

    #[test]
    fn starting_points_are_not_compared() {
        let files: Vec<(String, String)> =
            ["AGENTS.md.in", "Cargo.toml", "README.md", "src/main.rs", "tests/cli.rs", "deny.toml", ".github/workflows/ci.yml"]
                .iter()
                .map(|p| (format!("{FILES}{p}"), String::new()))
                .collect();
        let to: Vec<String> = tracked(&files, false).into_iter().filter(|t| t.shape == Shape::Filled).map(|t| t.to).collect();
        assert_eq!(to, vec!["deny.toml", ".github/workflows/ci.yml"]);
        assert_eq!(tracked(&[], true).len(), KEEP.len() + 1 + RELEASE.len());
    }
}
