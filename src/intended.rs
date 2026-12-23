//! The differences from the template that a repository makes on purpose, one per line with a reason, in `FILE`.
//!
//! An entry holds for one difference exactly as `template status` found it: which file, what differs, and both sides,
//! the repository's and the template's. When either side moves, the entry matches nothing: that is an error, and the
//! difference is reported again as one that is not listed.

use std::fmt;

use crate::labels::show;
use crate::unicode::hidden;

/// Where a repository lists them.
pub(crate) const FILE: &str = ".github/template-differences.txt";

/// What differs in a file, and what each side has: `msrv 1.99, template 1.100`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Difference {
    pub(crate) what: String,
    pub(crate) here: String,
    pub(crate) template: String,
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}, template {}", self.what, self.here, self.template)
    }
}

impl Difference {
    fn parse(text: &str) -> Option<Self> {
        let (left, template) = text.split_once(", template ")?;
        let (what, here) = left.rsplit_once(' ')?;
        let (what, here, template) = (what.to_string(), here.to_string(), template.to_string());
        (![&what, &here, &template].iter().any(|t| t.is_empty())).then_some(Self { what, here, template })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) line: usize,
    pub(crate) path: String,
    pub(crate) difference: Difference,
    pub(crate) reason: String,
}

impl Entry {
    /// Why the entry holds for none of the differences found; `now` is what differs in its file and is not listed.
    pub(crate) fn stale<'a>(&self, now: impl IntoIterator<Item = &'a Difference>) -> String {
        let was = &self.difference;
        let moved = now.into_iter().find(|d| d.what == was.what).map(|d| {
            let mut sides = Vec::new();
            if d.here != was.here {
                sides.push(format!("this repository now has {}", d.here));
            }
            if d.template != was.template {
                sides.push(format!("the template now has {}", d.template));
            }
            sides.join(", and ")
        });
        let why = moved.unwrap_or_else(|| "there is no such difference; delete the entry or correct it".to_string());
        format!("{FILE} line {}: {}: {} no longer holds: {why}", self.line, show(&self.path), show(&was.to_string()))
    }
}

/// The entries of the file: `file: difference: reason`, with `#` for a comment line. Every broken line is reported.
pub(crate) fn parse(text: &str) -> Result<Vec<Entry>, Vec<String>> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut errors = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let (n, line) = (i + 1, line.trim());
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.splitn(3, ": ");
        let (path, difference, reason) = (fields.next().unwrap_or(""), fields.next(), fields.next().unwrap_or("").trim());
        // The colon that ends an entry without a reason has lost its space to `trim`.
        let Some(difference) = difference.and_then(|d| Difference::parse(d.strip_suffix(':').unwrap_or(d))) else {
            errors.push(format!(
                "line {n}: expected `file: difference: reason`, with the difference as `template status --entries` prints it"
            ));
            continue;
        };
        let chars: Vec<char> = reason.chars().collect();
        if !(0..chars.len()).any(|i| chars[i] != ' ' && !hidden(&chars, i)) {
            errors.push(format!("line {n}: no reason why {} differs; write it after the last colon", show(path)));
            continue;
        }
        if let Some(first) = entries.iter().find(|e| e.path == path && e.difference == difference) {
            errors.push(format!("line {n}: the same difference is already on line {}", first.line));
            continue;
        }
        entries.push(Entry { line: n, path: path.to_string(), difference, reason: reason.to_string() });
    }
    if errors.is_empty() { Ok(entries) } else { Err(errors) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn difference(what: &str, here: &str, template: &str) -> Difference {
        Difference { what: what.into(), here: here.into(), template: template.into() }
    }

    #[test]
    fn reads_entries_and_comments() {
        let text = "# mine\r\n\r\nclippy.toml: msrv 1.99, template 1.100: Linked by others: stays on 1.99\r\n\
                    ci/tools.sha256: sums of a 1.0 none, template ab: Built here";
        let got = parse(text).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].line, 3);
        assert_eq!((got[0].path.as_str(), &got[0].difference), ("clippy.toml", &difference("msrv", "1.99", "1.100")));
        assert_eq!(got[0].reason, "Linked by others: stays on 1.99");
        assert_eq!(got[1].difference, difference("sums of a 1.0", "none", "ab"));
        for e in &got {
            assert_eq!(Difference::parse(&e.difference.to_string()).as_ref(), Some(&e.difference), "reads back the same");
        }
        assert_eq!(parse("# only a comment\n"), Ok(vec![]));
    }

    #[test]
    fn an_entry_without_a_reason_is_an_error() {
        for reason in ["", ":", ": ", ":   ", ": \u{200b}", ": \u{a0}"] {
            let got = parse(&format!("clippy.toml: msrv 1.99, template 1.100{reason}\n")).unwrap_err();
            assert_eq!(got, vec!["line 1: no reason why clippy.toml differs; write it after the last colon"], "{reason:?}");
        }
    }

    #[test]
    fn every_broken_line_is_reported() {
        let text = "clippy.toml\nclippy.toml: differs: Mine\nclippy.toml: 1.99, template 1.100: Mine\n\
                    a: b c, template d: One\na: b c, template d: Two\n";
        let got = parse(text).unwrap_err();
        assert_eq!(got.len(), 4, "{got:?}");
        for (error, line) in got.iter().zip(["line 1: expected", "line 2: expected", "line 3: expected", "line 5: the same"]) {
            assert!(error.starts_with(line), "{error}");
        }
    }

    #[test]
    fn a_stale_entry_says_which_side_moved() {
        let entry = &parse("f: content a, template b: Mine\n").unwrap()[0];
        let why = |now: &[Difference]| entry.stale(now).split_once("no longer holds: ").unwrap().1.to_string();
        assert_eq!(why(&[difference("executable", "no", "yes"), difference("content", "a", "c")]), "the template now has c");
        assert_eq!(why(&[difference("content", "x", "b")]), "this repository now has x");
        assert_eq!(why(&[difference("content", "x", "y")]), "this repository now has x, and the template now has y");
        assert_eq!(why(&[difference("executable", "no", "yes")]), "there is no such difference; delete the entry or correct it");
    }
}
