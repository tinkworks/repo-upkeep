//! `labels`: compares `.github/labels.tsv` with a repository's labels, and with `--apply` creates or changes them.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use clap::Args as ClapArgs;

use crate::Exit;
use crate::github::{self, Repo};
use crate::unicode;

/// GitHub's limits on a label.
const MAX_NAME: usize = 50;
const MAX_DESCRIPTION: usize = 100;

#[derive(ClapArgs)]
pub(crate) struct Args {
    /// The repository as owner/name. Default: the `origin` remote of the current directory.
    #[arg(long, value_name = "OWNER/NAME")]
    repo: Option<String>,
    /// The file to read.
    #[arg(long, value_name = "PATH", default_value = ".github/labels.tsv")]
    file: PathBuf,
    /// Make the changes. Without it nothing is changed.
    #[arg(long)]
    apply: bool,
    /// Count a label that only GitHub has as a difference too.
    #[arg(long, conflicts_with = "apply")]
    strict: bool,
    /// Print GitHub's labels as a new file, and compare nothing.
    #[arg(long, conflicts_with_all = ["apply", "strict", "file"])]
    export: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Label {
    pub(crate) name: String,
    pub(crate) color: String,
    pub(crate) description: String,
}

/// A label of the file, and the earlier names it replaces.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    label: Label,
    aliases: Vec<String>,
}

pub(crate) fn is_color(text: &str) -> bool {
    text.len() == 6 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Text from outside, made safe to print: a character that does not show (`unicode::hidden`: control characters,
/// invisible ones, spaces other than U+0020) becomes `\u{..}`.
pub(crate) fn show(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (i, &c) in chars.iter().enumerate() {
        if unicode::hidden(&chars, i) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// The characters of `text` that `show` escapes, each once, as `U+200B`.
fn hidden_codes(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut codes: Vec<String> = Vec::new();
    for (i, &c) in chars.iter().enumerate() {
        let code = format!("U+{:04X}", u32::from(c));
        if unicode::hidden(&chars, i) && !codes.contains(&code) {
            codes.push(code);
        }
    }
    codes
}

/// The name field as the file writes it. A name that starts with `#` (a comment otherwise) or `"` is written in double
/// quotes, with `"` inside doubled. Any other name is written as it is.
fn unquote_name(field: &str) -> Result<String, String> {
    let Some(inner) = field.strip_prefix('"') else {
        return Ok(field.to_string());
    };
    let Some(inner) = inner.strip_suffix('"') else {
        return Err("a name that starts with a double quote must end with one".to_string());
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '"' && chars.next() != Some('"') {
            return Err("a double quote inside a quoted name must be doubled".to_string());
        }
        out.push(c);
    }
    Ok(out)
}

/// The earlier names in the fourth field: separated by commas, spaces around each ignored. A name with a comma in it, or
/// that starts with `"`, is written in double quotes as in the first field.
fn split_aliases(field: &str) -> Result<Vec<String>, String> {
    if field.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut parts = Vec::new();
    let (mut start, mut quoted) = (0, false);
    for (i, c) in field.char_indices() {
        match c {
            // Only a quote that opens the name quotes; the doubled ones inside close and open again.
            '"' if quoted || field[start..i].trim().is_empty() || field[start..].trim_start().starts_with('"') => quoted = !quoted,
            ',' if !quoted => {
                parts.push(&field[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&field[start..]);
    parts.into_iter().map(|part| unquote_name(part.trim_matches(' '))).collect()
}

/// The earlier names in the fourth field, each checked as a name is; or all that is wrong with them.
fn parse_aliases(field: &str) -> Result<Vec<String>, Vec<String>> {
    let aliases = split_aliases(field).map_err(|e| vec![format!("in the aliases: {e}")])?;
    let mut errors = Vec::new();
    for alias in &aliases {
        if let Some(e) = name_error("an alias", alias) {
            errors.push(e);
        } else if show(alias) != *alias {
            errors.push(format!("the alias {} has a character that does not show ({})", q(alias), hidden_codes(alias).join(", ")));
        }
    }
    if errors.is_empty() { Ok(aliases) } else { Err(errors) }
}

/// Aliases that are a label of the file, or an alias twice: such a one has no single label to become. `lines` has the
/// line of each row, and `names` the line of each name in lower case.
fn alias_clashes(rows: &[Row], lines: &[usize], names: &HashMap<String, usize>) -> Vec<String> {
    let mut errors = Vec::new();
    let mut claimed: HashMap<String, usize> = HashMap::new();
    for (row, &n) in rows.iter().zip(lines) {
        for alias in &row.aliases {
            let key = alias.to_lowercase();
            if let Some(line) = names.get(&key) {
                errors.push(format!("line {n}: the alias {} is the name of the label on line {line} (names ignore case)", q(alias)));
            } else if let Some(line) = claimed.insert(key, n) {
                errors.push(format!("line {n}: the alias {} is already an alias on line {line} (names ignore case)", q(alias)));
            }
        }
    }
    errors
}

/// What is wrong with a label's name, if anything. `what` is how the message calls it.
fn name_error(what: &str, name: &str) -> Option<String> {
    if name.is_empty() || name.trim() != name {
        Some(format!("{what} is empty or has spaces around it"))
    } else if name.chars().count() > MAX_NAME {
        Some(format!("{what} is longer than {MAX_NAME} characters"))
    } else {
        None
    }
}

/// One line of the file for a label, the way `parse_file` reads it back. A name it cannot write is an error.
fn file_line(label: &Label) -> Result<String, String> {
    let name = &label.name;
    if name.is_empty() || name.trim() != name || name.chars().count() > MAX_NAME || show(name) != *name {
        return Err(format!("the name {} cannot be written in the file", show(name)));
    }
    let name = if name.starts_with(['#', '"']) { format!("\"{}\"", name.replace('"', "\"\"")) } else { name.clone() };
    Ok(format!("{name}\t{}\t{}\n", label.color, label.description))
}

/// The file for GitHub's labels, sorted by name in lower case. It must read back as the same labels: what the file
/// cannot hold (a tab in a description, no label at all) is an error, never left out.
fn file_text(have: &[Label]) -> Result<String, Vec<String>> {
    let mut labels: Vec<&Label> = have.iter().collect();
    labels.sort_by_key(|l| l.name.to_lowercase());
    let mut errors = Vec::new();
    let mut text = String::from("# name, color (hex, no #), description, earlier names; separated by tabs\n");
    for label in &labels {
        match file_line(label) {
            Ok(line) => text.push_str(&line),
            Err(e) => errors.push(e),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let back = parse_file(&text)?;
    if back.iter().map(|row| &row.label).eq(labels) {
        Ok(text)
    } else {
        Err(vec!["the file would not read back as the same labels".to_string()])
    }
}

/// The labels of the file. Every broken line is reported, so one run shows them all.
fn parse_file(text: &str) -> Result<Vec<Row>, Vec<String>> {
    let mut rows: Vec<Row> = Vec::new();
    let mut lines: Vec<usize> = Vec::new();
    let mut errors = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    // Refused, not stripped: it would become part of the first name, and the editor that wrote it can leave it out.
    let text = text.strip_prefix('\u{feff}').map_or(text, |rest| {
        errors.push("line 1: the file starts with a byte-order mark (U+FEFF); save it as UTF-8 without one".to_string());
        rest
    });
    for (i, line) in text.split('\n').enumerate() {
        let n = i + 1;
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if line.starts_with('#') {
            // A comment, unless it reads as a label whose name starts with `#`: that is refused, never skipped.
            if fields.get(1).is_some_and(|color| is_color(color)) {
                errors.push(format!(
                    "line {n}: looks like a label whose name starts with #, which is a comment; write the name in double quotes"
                ));
            }
            continue;
        }
        let (name, color, description, aliases) = match fields[..] {
            [name, color] => (name, color, "", ""),
            [name, color, description] => (name, color, description, ""),
            [name, color, description, aliases] => (name, color, description, aliases),
            _ => {
                errors.push(format!("line {n}: expected name, color, description and aliases separated by tabs"));
                continue;
            }
        };
        let before = errors.len();
        let name = match unquote_name(name) {
            Ok(name) => name,
            Err(e) => {
                errors.push(format!("line {n}: {e}"));
                continue;
            }
        };
        let name = name.as_str();
        if let Some(e) = name_error("the name", name) {
            errors.push(format!("line {n}: {e}"));
        }
        if !is_color(color) {
            errors.push(format!("line {n}: the color {} is not six hex digits, without #", show(color)));
        }
        if description.chars().count() > MAX_DESCRIPTION {
            errors.push(format!("line {n}: the description is longer than {MAX_DESCRIPTION} characters"));
        }
        if [name, description, aliases].iter().any(|t| t.chars().any(char::is_control)) {
            errors.push(format!("line {n}: a control character (is it a CRLF line ending?)"));
        } else if show(name) != name {
            // A second label that looks like the first; `show` and this check are the same rule.
            errors.push(format!(
                "line {n}: the name {} has a character that does not show ({}); delete it, and if GitHub has a label of this name, rename that first",
                q(name),
                hidden_codes(name).join(", ")
            ));
        }
        // A control character is reported above; what it breaks in the aliases is not said twice.
        let aliases = if aliases.chars().any(char::is_control) { Ok(Vec::new()) } else { parse_aliases(aliases) };
        let aliases = aliases.unwrap_or_else(|found| {
            errors.extend(found.iter().map(|e| format!("line {n}: {e}")));
            Vec::new()
        });
        if errors.len() > before {
            continue;
        }
        if let Some(first) = seen.insert(name.to_lowercase(), n) {
            errors.push(format!("line {n}: the name {} is already on line {first} (names ignore case)", show(name)));
            continue;
        }
        let label = Label { name: name.to_string(), color: color.to_ascii_lowercase(), description: description.to_string() };
        rows.push(Row { label, aliases });
        lines.push(n);
    }
    errors.extend(alias_clashes(&rows, &lines, &seen));
    if errors.is_empty() && rows.is_empty() {
        errors.push("the file has no labels".to_string());
    }
    if errors.is_empty() { Ok(rows) } else { Err(errors) }
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Create(Label),
    /// GitHub's label, and what the file wants. The name stays as GitHub has it.
    Update(Label, Label),
    /// GitHub's label under an earlier name, and what the file wants, with its new name.
    Rename(Label, Label),
}

impl Change {
    fn name(&self) -> &str {
        match self {
            Change::Create(want) | Change::Rename(_, want) => &want.name,
            Change::Update(have, _) => &have.name,
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    changes: Vec<Change>,
    /// Labels already as the file says.
    same: usize,
    /// Same label, name in another case: GitHub's is kept.
    case_differs: Vec<(String, String)>,
    /// The file's name, and GitHub's label under an earlier name that is not renamed, as the name is taken: by a label
    /// GitHub already has, or by another earlier name renamed to it.
    left_over: Vec<(String, String)>,
    /// Labels GitHub has and the file does not. Never touched.
    only_on_github: Vec<String>,
}

fn plan(want: &[Row], have: &[Label]) -> Plan {
    let by_name: HashMap<String, &Label> = have.iter().map(|l| (l.name.to_lowercase(), l)).collect();
    let mut plan = Plan::default();
    let mut renamed: Vec<&str> = Vec::new();
    for Row { label: w, aliases } in want {
        let mut earlier = aliases.iter().filter_map(|a| by_name.get(&a.to_lowercase()).copied());
        match by_name.get(&w.name.to_lowercase()) {
            None => match earlier.next() {
                None => plan.changes.push(Change::Create(w.clone())),
                Some(h) => {
                    renamed.push(&h.name);
                    plan.changes.push(Change::Rename(h.clone(), w.clone()));
                }
            },
            Some(h) => {
                if h.name != w.name {
                    plan.case_differs.push((w.name.clone(), h.name.clone()));
                }
                if h.color == w.color && h.description == w.description {
                    plan.same += 1;
                } else {
                    plan.changes.push(Change::Update((*h).clone(), w.clone()));
                }
            }
        }
        plan.left_over.extend(earlier.map(|h| (w.name.clone(), h.name.clone())));
    }
    let wanted: Vec<String> = want.iter().map(|r| r.label.name.to_lowercase()).collect();
    plan.only_on_github = have
        .iter()
        .filter(|l| !wanted.contains(&l.name.to_lowercase()) && !renamed.contains(&l.name.as_str()))
        .map(|l| l.name.clone())
        .collect();
    plan
}

/// What differs in color and description, for a line of the plan.
fn differences(have: &Label, want: &Label) -> Vec<String> {
    let mut parts = Vec::new();
    if have.color != want.color {
        parts.push(format!("color {} -> {}", have.color, want.color));
    }
    if have.description != want.description {
        parts.push(format!("description {} -> {}", q(&have.description), q(&want.description)));
    }
    parts
}

/// One line for each label left under an earlier name.
fn left_over(plan: &Plan) -> String {
    let mut out = String::new();
    for (name, earlier) in &plan.left_over {
        let _ = writeln!(
            out,
            "note {}: its earlier name {} is a label of its own on GitHub and is not renamed, as the new name is taken; move its issues by hand",
            q(name),
            q(earlier)
        );
    }
    out
}

fn describe(plan: &Plan) -> String {
    let mut out = String::new();
    for change in &plan.changes {
        match change {
            Change::Create(l) => {
                let _ = writeln!(out, "create {} color {} description {}", q(&l.name), l.color, q(&l.description));
            }
            Change::Update(have, want) => {
                let _ = writeln!(out, "change {}: {}", q(&have.name), differences(have, want).join(", "));
            }
            Change::Rename(have, want) => {
                let parts = differences(have, want);
                let more = if parts.is_empty() { String::new() } else { format!(": {}", parts.join(", ")) };
                let _ = writeln!(out, "rename {} -> {}{more}", q(&have.name), q(&want.name));
            }
        }
    }
    for (file, github) in &plan.case_differs {
        let _ = writeln!(out, "note {}: GitHub has it as {}; the name is not renamed", q(file), q(github));
    }
    out.push_str(&left_over(plan));
    for name in &plan.only_on_github {
        let _ = writeln!(out, "only on GitHub {} (not touched)", q(name));
    }
    let creates = plan.changes.iter().filter(|c| matches!(c, Change::Create(_))).count();
    let renames = plan.changes.iter().filter(|c| matches!(c, Change::Rename(..))).count();
    let _ = writeln!(
        out,
        "{creates} to create, {renames} to rename, {} to change, {} already match, {} only on GitHub",
        plan.changes.len() - creates - renames,
        plan.same,
        plan.only_on_github.len()
    );
    out
}

fn q(text: &str) -> String {
    format!("\"{}\"", show(text))
}

fn fail(exit: Exit, message: &str) -> Exit {
    eprintln!("repo-upkeep: {message}");
    exit
}

/// Prints the file for the labels GitHub has. Only the file goes to stdout, so it can be redirected.
fn export(args: &Args) -> Exit {
    let repo = match args.repo.as_deref().map_or_else(Repo::from_git, Repo::parse) {
        Ok(repo) => repo,
        Err(e) => return fail(Exit::CannotRead, &e),
    };
    let have = match github::read_labels(&repo) {
        Ok(have) => have,
        Err(e) => return fail(Exit::CannotRead, &format!("cannot read the labels of {}: {e}", repo.as_str())),
    };
    match file_text(&have) {
        Ok(text) => {
            print!("{text}");
            eprintln!("{} labels of {} on {}", have.len(), repo.as_str(), github::HOST);
            Exit::Ok
        }
        Err(errors) => {
            for e in &errors {
                eprintln!("{}: {e}", repo.as_str());
            }
            fail(Exit::BadInput, &format!("the labels of {} cannot be written as a file; nothing was printed", repo.as_str()))
        }
    }
}

pub(crate) fn run(args: &Args) -> Exit {
    if args.export {
        return export(args);
    }
    let text = match fs::read(&args.file) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => return fail(Exit::BadInput, &format!("{} is not UTF-8", args.file.display())),
        },
        Err(e) => return fail(Exit::BadInput, &format!("cannot read {}: {e}", args.file.display())),
    };
    let want = match parse_file(&text) {
        Ok(labels) => labels,
        Err(errors) => {
            for e in &errors {
                eprintln!("{}: {e}", args.file.display());
            }
            return fail(Exit::BadInput, &format!("{} is not usable; nothing was changed", args.file.display()));
        }
    };
    let repo = match args.repo.as_deref().map_or_else(Repo::from_git, Repo::parse) {
        Ok(repo) => repo,
        Err(e) => return fail(Exit::CannotRead, &e),
    };
    println!("host: {}", github::HOST);
    println!("repository: {}", repo.as_str());
    let have = match github::read_labels(&repo) {
        Ok(have) => have,
        Err(e) => return fail(Exit::CannotRead, &format!("cannot read the labels of {}: {e}", repo.as_str())),
    };
    let plan = plan(&want, &have);
    print!("{}", describe(&plan));
    if args.strict && !plan.only_on_github.is_empty() {
        println!(
            "{} labels are only on GitHub: add each to {}, or delete it on GitHub; nothing was changed",
            plan.only_on_github.len(),
            args.file.display()
        );
        return Exit::Differs;
    }
    if plan.changes.is_empty() {
        println!("no difference: every label in {} is on GitHub as written", args.file.display());
        return Exit::Ok;
    }
    if !args.apply {
        println!("nothing was changed; run again with --apply to make the changes");
        return Exit::Differs;
    }
    apply(&repo, &want, &plan)
}

/// What became of one planned change.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Done {
    /// Written as planned.
    Written,
    /// To create or rename to, but created after the read: changed to the file's color and description.
    AppearedChanged,
    /// To create or rename to, but created after the read, already as the file says: nothing written.
    AppearedSame,
    /// To change or rename, but deleted after the read: created.
    Recreated,
}

/// Creates a label. If GitHub has one of that name by now, that one is read and changed if it differs: once, so two
/// runs that undo each other cannot loop. GitHub's name is kept, as for any change.
fn create(repo: &Repo, want: &Label) -> Result<Done, String> {
    let taken = match github::create(repo, want) {
        Ok(()) => return Ok(Done::Written),
        Err(github::Refused::Exists(e)) => e,
        Err(other) => return Err(other.message().to_string()),
    };
    appeared(repo, want, &taken)
}

/// The label `want` names was created after the read (`taken` is GitHub's refusal): changes it if it differs.
fn appeared(repo: &Repo, want: &Label, taken: &str) -> Result<Done, String> {
    let have = match github::read_label(repo, &want.name) {
        Ok(Some(have)) => have,
        Ok(None) => return Err(format!("{taken}; it was created after the read, and reading it found none")),
        Err(e) => return Err(format!("{taken}; it was created after the read, and reading it failed: {e}")),
    };
    if have.color == want.color && have.description == want.description {
        return Ok(Done::AppearedSame);
    }
    match github::update(repo, &have.name, want) {
        Ok(()) => Ok(Done::AppearedChanged),
        Err(e) => Err(format!("{taken}; it was created after the read, and changing it failed: {}", e.message())),
    }
}

/// Changes the label GitHub has as `have`. If it is gone by now, it is created with the file's name: once.
fn update(repo: &Repo, have: &Label, want: &Label) -> Result<Done, String> {
    let missing = match github::update(repo, &have.name, want) {
        Ok(()) => return Ok(Done::Written),
        Err(github::Refused::Missing(e)) => e,
        Err(other) => return Err(other.message().to_string()),
    };
    match github::create(repo, want) {
        Ok(()) => Ok(Done::Recreated),
        Err(e) => {
            Err(format!("{missing}; it was deleted after the read, or the token may not write labels; creating it failed: {}", e.message()))
        }
    }
}

/// Renames the label GitHub has as `have`, so its issues keep it. If the new name is taken by now, that label is
/// changed and `have` is left. If `have` is gone by now, another run may have renamed it: the new name is created, or
/// changed if it exists.
fn rename(repo: &Repo, have: &Label, want: &Label) -> Result<Done, String> {
    match github::rename(repo, &have.name, want) {
        Ok(()) => Ok(Done::Written),
        Err(github::Refused::Exists(taken)) => appeared(repo, want, &taken),
        Err(github::Refused::Missing(missing)) => match create(repo, want) {
            Ok(Done::Written) => Ok(Done::Recreated),
            Ok(done) => Ok(done),
            Err(e) => Err(format!(
                "{missing}; {} was deleted or renamed after the read, or the token may not write labels; creating {} failed: {e}",
                q(&have.name),
                q(&want.name)
            )),
        },
        Err(other) => Err(other.message().to_string()),
    }
}

/// One line for each kind of change that found GitHub other than read, naming its labels.
fn races(done: &[(String, Done)]) -> Vec<String> {
    [
        (Done::AppearedChanged, "created after the read, so changed instead"),
        (Done::AppearedSame, "created after the read, already as the file says, so not written"),
        (Done::Recreated, "deleted after the read, so created again"),
    ]
    .iter()
    .filter_map(|(kind, what)| {
        let names: Vec<String> = done.iter().filter(|(_, d)| d == kind).map(|(name, _)| name.clone()).collect();
        (!names.is_empty()).then(|| format!("{what}: {}", names.join(", ")))
    })
    .collect()
}

fn apply(repo: &Repo, want: &[Row], plan: &Plan) -> Exit {
    if plan.changes.len() > 1 {
        // `github` pauses a second before every write but the first; a label repaired after a race writes twice.
        println!("writing {} labels one second apart, as GitHub asks: about {} s of pauses", plan.changes.len(), plan.changes.len() - 1);
    }
    let mut done: Vec<(String, Done)> = Vec::new();
    for (i, change) in plan.changes.iter().enumerate() {
        let result = match change {
            Change::Create(label) => create(repo, label),
            Change::Update(have, label) => update(repo, have, label),
            Change::Rename(have, label) => rename(repo, have, label),
        };
        match result {
            Ok(d) => done.push((q(change.name()), d)),
            Err(e) => {
                let left: Vec<String> = plan.changes[i + 1..].iter().map(|c| q(c.name())).collect();
                let names: Vec<String> = done.iter().map(|(name, _)| name.clone()).collect();
                eprintln!("repo-upkeep: stopped at {}: {e}", q(change.name()));
                eprintln!("  done: {}", list(&names));
                for line in races(&done) {
                    eprintln!("  {line}");
                }
                eprintln!("  failed: {}", q(change.name()));
                eprintln!("  not tried: {}", list(&left));
                return Exit::ApplyFailed;
            }
        }
    }
    let written: Vec<String> = done.iter().filter(|(_, d)| *d != Done::AppearedSame).map(|(name, _)| name.clone()).collect();
    println!("changed: {}", list(&written));
    for line in races(&done) {
        println!("{line}");
    }
    let have = match github::read_labels(repo) {
        Ok(have) => have,
        Err(e) => {
            return fail(Exit::CannotRead, &format!("the changes were made, but reading {} again failed: {e}", repo.as_str()));
        }
    };
    println!("GitHub now has {} labels; the ones planned:", have.len());
    for change in &plan.changes {
        let key = change.name().to_lowercase();
        match have.iter().find(|l| l.name.to_lowercase() == key) {
            Some(l) => println!("  {} color {} description {}", q(&l.name), l.color, q(&l.description)),
            None => println!("  {} is missing", q(change.name())),
        }
    }
    let after = self::plan(want, &have);
    if after.changes.is_empty() {
        print!("{}", left_over(&after));
        println!("no difference: every label in the file is on GitHub as written");
        Exit::Ok
    } else {
        print!("{}", describe(&after));
        fail(Exit::StillDiffers, "GitHub still differs from the file after the changes")
    }
}

fn list(items: &[String]) -> String {
    if items.is_empty() { "none".to_string() } else { items.join(", ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(name: &str, color: &str, description: &str) -> Label {
        Label { name: name.into(), color: color.into(), description: description.into() }
    }

    /// A row for each label, without earlier names.
    fn rows(labels: &[Label]) -> Vec<Row> {
        labels.iter().map(|l| Row { label: l.clone(), aliases: Vec::new() }).collect()
    }

    fn row(label: Label, aliases: &[&str]) -> Row {
        Row { label, aliases: aliases.iter().map(ToString::to_string).collect() }
    }

    #[test]
    fn reads_a_file_with_comments() {
        let got = parse_file("# c\n\nbug\tD73A4A\tBroken\nno-desc\t000000\nlast\t111111\t\n").unwrap();
        assert_eq!(got, rows(&[label("bug", "d73a4a", "Broken"), label("no-desc", "000000", ""), label("last", "111111", "")]));
    }

    #[test]
    fn every_broken_line_is_reported() {
        let errors =
            parse_file("a\tzzzzzz\tx\nb\n\tffffff\tx\nok\tffffff\tx\nOK\tffffff\ty\nc\tffffff\tx\ty\tz\nd\t#ffffff\n").unwrap_err();
        assert_eq!(errors.len(), 6, "{errors:?}");
        assert!(errors[3].contains("already on line 4"), "{errors:?}");
    }

    #[test]
    fn an_empty_file_is_an_error() {
        for text in ["", "\n\n", "# only a comment\n"] {
            assert!(parse_file(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn limits_and_control_characters_are_errors() {
        assert!(parse_file(&format!("{}\tffffff\tx\n", "n".repeat(51))).is_err());
        assert!(parse_file(&format!("n\tffffff\t{}\n", "d".repeat(101))).is_err());
        assert!(parse_file("n\tffffff\tx\r\n").is_err());
        assert!(parse_file("n\tffffff\t\u{1b}[2J\n").is_err());
        assert!(parse_file(&format!("{}\tffffff\tx\n", "é".repeat(50))).is_ok());
    }

    #[test]
    fn a_byte_order_mark_is_refused_with_its_own_message() {
        let errors = parse_file("\u{feff}bug\tffffff\tx\n").unwrap_err();
        assert_eq!(errors, ["line 1: the file starts with a byte-order mark (U+FEFF); save it as UTF-8 without one"]);
        // The rest of the file is still checked.
        let errors = parse_file("\u{feff}bug\tffffff\tx\nok\tzzzzzz\n").unwrap_err();
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[1].starts_with("line 2: the color"), "{errors:?}");
    }

    #[test]
    fn a_name_with_a_character_that_does_not_show_is_refused_with_its_line() {
        for c in ['\u{200b}', '\u{feff}', '\u{200d}', '\u{200e}', '\u{202e}', '\u{2060}', '\u{ad}', '\u{a0}', '\u{fe0f}'] {
            let errors = parse_file(&format!("ok\tffffff\nb{c}ug\tffffff\tx\n")).unwrap_err();
            let code = format!("U+{:04X}", u32::from(c));
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert!(errors[0].starts_with("line 2: the name \"b\\u{") && errors[0].contains(&code), "{errors:?}");
        }
        // In the description it is printed escaped, not refused: it cannot make a second label.
        assert!(parse_file("bug\tffffff\ta\u{200b}b\n").is_ok());
    }

    #[test]
    fn emoji_names_are_kept() {
        let names = ["🐛 bug", "⚠️ breaking", "1️⃣ first", "👩‍💻 dev", "🏳️‍🌈", "🧑🏽‍🚀 launch", "👁️‍🗨️", "❤️‍🔥 hot"];
        let text: String = names.iter().map(|n| format!("{n}\tffffff")).collect::<Vec<_>>().join("\n");
        let got: Vec<String> = parse_file(&text).unwrap().into_iter().map(|r| r.label.name).collect();
        assert_eq!(got, names);
        for name in names {
            assert_eq!(show(name), name);
        }
    }

    #[test]
    fn a_name_starting_with_a_hash_is_written_in_quotes() {
        let got = parse_file("# comment\n\"#1 priority\"\tffffff\tx\n\"a\"\"b\"\t000000\n").unwrap();
        assert_eq!(got, rows(&[label("#1 priority", "ffffff", "x"), label("a\"b", "000000", "")]));
    }

    #[test]
    fn a_line_that_may_be_a_label_with_a_hash_is_refused_not_skipped() {
        for text in ["#bug\tffffff\tx\n", "#bug\tffffff\n", "#bug\tffffff\tx\ty\n"] {
            let errors = parse_file(text).unwrap_err();
            assert!(errors.iter().any(|e| e.contains("line 1") && e.contains("double quotes")), "{errors:?}");
        }
        // Still a comment: no color field.
        assert!(parse_file("#just words\tand more words here\tz\nok\tffffff\n").is_ok());
        assert!(parse_file("# a\tb\nok\tffffff\n").is_ok());
    }

    #[test]
    fn unreadable_quotes_are_errors() {
        for bad in ["\"open\tffffff\tx", "\"a\"b\"\tffffff\tx", "\"x\tffffff\tx", "\"bare\tffffff"] {
            assert!(parse_file(&format!("{bad}\n")).is_err(), "{bad:?}");
        }
        assert!(parse_file("bare\"quote\tffffff\n").is_ok());
        assert!(parse_file("\"\"\tffffff\n").is_err(), "empty name");
    }

    #[test]
    fn what_is_written_reads_back_the_same() {
        let labels = [
            label("#1", "ffffff", "x"),
            label("#", "000000", ""),
            label("\"quoted\"", "abcdef", "d"),
            label("\"", "123456", "q"),
            label("##\"\"", "123456", "q"),
            label("a#b", "123456", "# not a comment"),
            label("good first issue", "7057ff", "tab-free"),
            label("área", "00ff00", "é"),
            label("👩‍💻 dev", "00ff00", "❤️"),
        ];
        let text: String = labels.iter().map(|l| file_line(l).unwrap()).collect();
        assert_eq!(parse_file(&text).unwrap(), rows(&labels));
        assert!(file_line(&label(" x", "ffffff", "")).is_err());
        assert!(file_line(&label("a\tb", "ffffff", "")).is_err());
        assert!(file_line(&label("b\u{200b}ug", "ffffff", "")).is_err());
    }

    #[test]
    fn an_export_is_sorted_and_reads_back_or_is_an_error() {
        let have = [label("b", "ffffff", ""), label("#1", "000000", "x"), label("A", "111111", "y")];
        let text = file_text(&have).unwrap();
        let names: Vec<String> = parse_file(&text).unwrap().into_iter().map(|r| r.label.name).collect();
        assert_eq!(names, ["#1", "A", "b"]);
        // Each would be lost, or break the file, if it were written.
        for bad in [label("a\u{200b}", "ffffff", ""), label("a", "ffffff", "x\ty"), label("a", "ffffff", "x\ny")] {
            assert!(file_text(&[have[0].clone(), bad.clone()]).is_err(), "{bad:?}");
        }
        assert!(file_text(&[]).is_err(), "no labels");
    }

    #[test]
    fn plans_create_change_same_and_extra() {
        let want = [label("new", "111111", "n"), label("old", "222222", "o"), label("same", "333333", "s")];
        let have = [label("Old", "999999", "o"), label("same", "333333", "s"), label("extra", "444444", "")];
        let p = plan(&rows(&want), &have);
        assert_eq!(p.changes, vec![Change::Create(want[0].clone()), Change::Update(have[0].clone(), want[1].clone())]);
        assert_eq!(p.same, 1);
        assert_eq!(p.case_differs, vec![("old".to_string(), "Old".to_string())]);
        assert_eq!(p.only_on_github, vec!["extra".to_string()]);
    }

    #[test]
    fn a_case_only_difference_is_not_a_change() {
        let p = plan(&rows(&[label("bug", "111111", "x")]), &[label("Bug", "111111", "x")]);
        assert_eq!(p.changes.len(), 0);
        assert_eq!(p.same, 1);
    }

    #[test]
    fn reads_aliases() {
        let cases: [(&str, &[&str]); 7] = [
            ("", &[]),
            ("bug", &["bug"]),
            ("bug, Defect ,old name", &["bug", "Defect", "old name"]),
            ("\"a, b\",c", &["a, b", "c"]),
            ("\"say \"\"hi, you\"\"\", c", &["say \"hi, you\"", "c"]),
            ("#1,5\" disk", &["#1", "5\" disk"]),
            ("\"#1\"", &["#1"]),
        ];
        for (field, want) in cases {
            let got = parse_file(&format!("n\tffffff\tx\t{field}\n")).unwrap();
            assert_eq!(got, [row(label("n", "ffffff", "x"), want)], "{field:?}");
        }
        assert_eq!(parse_file("n\tffffff\t\tbug\n").unwrap(), [row(label("n", "ffffff", ""), &["bug"])], "no description");
    }

    #[test]
    fn broken_aliases_are_errors() {
        for (field, says) in [
            ("a,,b", "an alias is empty"),
            ("a,", "an alias is empty"),
            ("\"a", "must end with one"),
            ("\"a\"b", "must end with one"),
            ("a\u{200b}", "U+200B"),
            ("a\r", "control character"),
            ("n", "is the name of the label on line 1"),
            ("LATER", "is the name of the label on line 2"),
            ("a,A", "is already an alias on line 1"),
            ("taken", "is already an alias on line 1"),
        ] {
            let errors = parse_file(&format!("n\tffffff\tx\t{field}\nlater\tffffff\tx\tTaken\n")).unwrap_err();
            assert_eq!(errors.len(), 1, "{field:?}: {errors:?}");
            assert!(errors[0].contains(says), "{field:?}: {errors:?}");
        }
        assert!(parse_file(&format!("n\tffffff\tx\t{}\n", "a".repeat(51))).is_err());
    }

    #[test]
    fn a_label_under_an_earlier_name_is_renamed() {
        let want = [row(label("type:bug", "111111", "x"), &["defect", "bug"])];
        let have = [label("Bug", "111111", "x"), label("extra", "444444", "")];
        let p = plan(&want, &have);
        assert_eq!(p.changes, [Change::Rename(have[0].clone(), want[0].label.clone())]);
        assert_eq!(p.only_on_github, ["extra"], "a renamed label is not only on GitHub");
        assert_eq!(p.left_over.len(), 0);
        assert!(describe(&p).starts_with("rename \"Bug\" -> \"type:bug\"\n"), "{}", describe(&p));
    }

    #[test]
    fn a_label_is_not_renamed_to_a_name_that_exists() {
        let want = [row(label("type:bug", "111111", "x"), &["bug"])];
        let p = plan(&want, &[label("bug", "111111", "x"), label("Type:Bug", "111111", "x")]);
        assert_eq!(p.changes, []);
        assert_eq!(p.left_over, [("type:bug".to_string(), "bug".to_string())]);
        assert_eq!(p.only_on_github, ["bug"]);
    }

    #[test]
    fn of_two_earlier_names_the_first_in_the_file_is_renamed() {
        let want = [row(label("type:bug", "111111", "x"), &["defect", "bug"])];
        let have = [label("bug", "111111", "x"), label("defect", "222222", "x")];
        let p = plan(&want, &have);
        assert_eq!(p.changes, [Change::Rename(have[1].clone(), want[0].label.clone())]);
        assert_eq!(p.left_over, [("type:bug".to_string(), "bug".to_string())]);
        assert_eq!(p.only_on_github, ["bug"]);
    }

    #[test]
    fn terminal_escapes_are_not_printed() {
        let hostile = label("a\u{1b}[31m", "111111", "\u{1b}]0;title\u{7}\u{202e}x\u{85}");
        let out = describe(&plan(&rows(std::slice::from_ref(&hostile)), &[label("b\u{9b}", "000000", "")]));
        assert!(!out.chars().any(|c| c != '\n' && (c.is_control() || c == '\u{202e}')), "{out:?}");
        assert!(out.contains("\\u{1b}[31m") && out.contains("\\u{202e}"), "{out}");
    }
}
