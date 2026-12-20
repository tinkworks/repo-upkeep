//! Talks to GitHub by running the `gh` program as a child.
//!
//! `gh` already holds the user's login. Running it means this tool never reads, passes on or prints a token, and
//! needs no HTTP or JSON crate. The answer is cut down to tab-separated rows by `gh`'s own `--jq`.

use std::process::{Command, Stdio};

use crate::labels::{Label, is_color, show};

/// The one host this tool talks to. Every `gh` call names it, so `GH_HOST` or gh's configured default cannot move a write.
pub(crate) const HOST: &str = "github.com";
/// GitHub serves at most this many labels a page.
const PAGE: usize = 100;
/// A repository with more pages than this is not read: a stuck server must not make the loop endless.
const MAX_PAGES: usize = 100;

/// Owner and name of a repository, checked to be one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Repo(String);

impl Repo {
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let ok_part = |p: &str| !p.is_empty() && p != "." && p != ".." && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
        match text.split_once('/') {
            Some((owner, name)) if ok_part(owner) && ok_part(name) => Ok(Self(text.to_string())),
            _ => Err(format!("{} is not a repository: expected owner/name", show(text))),
        }
    }

    /// From a remote URL such as `https://github.com/o/r.git`, `git@github.com:o/r` or `ssh://git@github.com/o/r`.
    /// The host must be `github.com` (any letter case), checked on the host part alone: a user part, which may hold `@`,
    /// ends at the last `@` before the first `/`, and a port is allowed. A URL can carry a token, so an error never
    /// repeats it.
    pub(crate) fn from_remote_url(url: &str) -> Result<Self, String> {
        let url = url.trim();
        // git and curl end the host at these (a backslash they treat differently, but refusing it is safe), so what
        // follows must not be read as the host.
        if url.contains(['?', '#', '\\']) || url.contains(|c: char| c.is_whitespace() || c.is_control()) {
            return Err("the git remote has a character that a GitHub remote never has; use --repo".to_string());
        }
        let mut web = false;
        let mut url_form = false;
        let (authority, path) = match url.split_once("://") {
            Some((scheme, rest)) => {
                web = scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http");
                url_form = true;
                if !["https", "http", "ssh", "git"].iter().any(|s| scheme.eq_ignore_ascii_case(s)) {
                    return Err("the git remote does not use https or ssh; name the repository with --repo".to_string());
                }
                rest.split_once('/').ok_or("the git remote does not name owner/name; use --repo")?
            }
            // `user@host:path`: no slash may come before the colon.
            None => url.split_once(':').filter(|(host, _)| !host.contains('/')).ok_or("the git remote is not a URL; use --repo")?,
        };
        let (user, host_port) = authority.rsplit_once('@').map_or(("", authority), |(user, host)| (user, host));
        // git decodes `%` in an ssh or git URL before it looks for the host, and takes the host from `[..]`: a user part
        // can make git contact another host. Only http(s) keeps `%`, which passwords need.
        if !web && !user_is_plain(user, url_form) {
            return Err("the git remote has a user part with characters that a GitHub remote never has; use --repo".to_string());
        }
        if host_port.contains(['%', '[', ']']) {
            return Err(format!("the git remote is not on {HOST}; name the repository with --repo"));
        }
        let host = match host_port.split_once(':') {
            Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
            Some(_) => return Err("the git remote has a port that is not a number; use --repo".to_string()),
            None => host_port,
        };
        if !host.eq_ignore_ascii_case(HOST) {
            return Err(format!("the git remote is not on {HOST}; name the repository with --repo"));
        }
        let path = path.trim_end_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        Self::parse(path).map_err(|_| "the git remote does not name owner/name; use --repo".to_string())
    }

    /// The repository of the `origin` remote of the current directory.
    pub(crate) fn from_git() -> Result<Self, String> {
        let out = Command::new("git")
            .args(["remote", "get-url", "origin"])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run git to find the repository: {e}; use --repo"))?;
        if !out.status.success() {
            return Err("this directory has no git remote named origin; use --repo".to_string());
        }
        Self::from_remote_url(&String::from_utf8_lossy(&out.stdout))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// A user part of letters, digits, `.`, `_` and `-`; URL forms may add one `:password` of the same characters.
fn user_is_plain(user: &str, password_allowed: bool) -> bool {
    let plain = |p: &str| p.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    match user.split_once(':') {
        Some((name, password)) => password_allowed && plain(name) && plain(password),
        None => plain(user),
    }
}

/// Runs `gh api` and returns what it printed.
fn gh(args: &[&str]) -> Result<String, String> {
    let out = Command::new("gh")
        .args(["api", "--hostname", HOST])
        .args(args)
        // `GH_HOST` and `GH_REPO` would otherwise steer gh elsewhere; the explicit host and endpoint decide.
        .env_remove("GH_HOST")
        .env_remove("GH_REPO")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run gh: {e}"))?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said.trim();
        let said = if said.is_empty() { "no message".to_string() } else { show(said) };
        return Err(format!("gh {}: {said}", out.status));
    }
    String::from_utf8(out.stdout).map_err(|_| "gh printed text that is not UTF-8".to_string())
}

/// All labels of the repository. Every page is read; any failure is an error, never a shorter list.
pub(crate) fn read_labels(repo: &Repo) -> Result<Vec<Label>, String> {
    let mut labels: Vec<Label> = Vec::new();
    for page in 1..=MAX_PAGES {
        let endpoint = format!("repos/{}/labels?per_page={PAGE}&page={page}", repo.as_str());
        let text = gh(&[&endpoint, "--jq", ".[] | [.name, .color, (.description // \"\")] | @tsv"])?;
        let rows = parse_rows(&text).map_err(|e| format!("page {page}: {e}"))?;
        if rows.is_empty() {
            return Ok(labels);
        }
        for row in rows {
            if labels.iter().any(|l| l.name.to_lowercase() == row.name.to_lowercase()) {
                return Err(format!("page {page}: label {} came twice", show(&row.name)));
            }
            labels.push(row);
        }
    }
    Err(format!("more than {MAX_PAGES} pages of labels; not reading on"))
}

/// Rows of `name<TAB>color<TAB>description` as `@tsv` writes them: tab, newline, return and backslash escaped.
fn parse_rows(text: &str) -> Result<Vec<Label>, String> {
    let mut rows = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [name, color, description] = fields[..] else {
            return Err(format!("row {} does not have three fields: {}", i + 1, show(line)));
        };
        if name.is_empty() || !is_color(color) {
            return Err(format!("row {} is not a label: {}", i + 1, show(line)));
        }
        rows.push(Label { name: unescape(name), color: color.to_ascii_lowercase(), description: unescape(description) });
    }
    Ok(rows)
}

fn unescape(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('\\') | None => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    out
}

/// Percent-encodes everything but the unreserved characters, so a name stays one path segment.
fn path_segment(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(crate) fn create(repo: &Repo, label: &Label) -> Result<(), String> {
    let endpoint = format!("repos/{}/labels", repo.as_str());
    gh(&[
        "--method",
        "POST",
        "--silent",
        &endpoint,
        "-f",
        &format!("name={}", label.name),
        "-f",
        &format!("color={}", label.color),
        "-f",
        &format!("description={}", label.description),
    ])
    .map(drop)
}

/// Changes the color and description of the label GitHub knows as `name`. The name is not changed.
pub(crate) fn update(repo: &Repo, name: &str, label: &Label) -> Result<(), String> {
    let endpoint = format!("repos/{}/labels/{}", repo.as_str(), path_segment(name));
    gh(&[
        "--method",
        "PATCH",
        "--silent",
        &endpoint,
        "-f",
        &format!("color={}", label.color),
        "-f",
        &format!("description={}", label.description),
    ])
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_urls_as_a_table() {
        let ok = "tinkworks/repo-upkeep";
        for (url, want) in [
            ("https://github.com/tinkworks/repo-upkeep", Some(ok)),
            ("https://github.com/tinkworks/repo-upkeep.git\n", Some(ok)),
            ("https://github.com/tinkworks/repo-upkeep/", Some(ok)),
            ("https://github.com/tinkworks/repo-upkeep.git/", Some(ok)),
            ("https://user@github.com/tinkworks/repo-upkeep", Some(ok)),
            ("https://user:secret@github.com/tinkworks/repo-upkeep.git/", Some(ok)),
            ("https://us@er:se@cret@github.com/tinkworks/repo-upkeep", Some(ok)),
            ("https://github.com:443/tinkworks/repo-upkeep", Some(ok)),
            ("https://user:pw@github.com:8443/tinkworks/repo-upkeep", Some(ok)),
            ("ssh://git@github.com/tinkworks/repo-upkeep.git", Some(ok)),
            ("ssh://git@github.com:22/tinkworks/repo-upkeep", Some(ok)),
            ("git@github.com:tinkworks/repo-upkeep", Some(ok)),
            ("git@github.com:tinkworks/repo-upkeep.git", Some(ok)),
            ("github.com:tinkworks/repo-upkeep", Some(ok)),
            ("HTTPS://GitHub.COM/tinkworks/repo-upkeep", Some(ok)),
            ("git@GITHUB.com:tinkworks/repo-upkeep", Some(ok)),
            ("https://other.example/x@github.com/o/r", None),
            ("https://other.example/x@github.com/o/r.git", None),
            ("https://github.com.evil.example/o/r", None),
            ("https://evil.example/github.com/o/r", None),
            ("https://notgithub.com/o/r", None),
            ("https://github.com@evil.example/o/r", None),
            ("https://github.com:evil/o/r", None),
            ("https://evil.example?@github.com/o/r", None),
            ("https://evil.example#@github.com/o/r", None),
            ("https://evil.example\\@github.com/o/r", None),
            ("https://evil.example\t@github.com/o/r", None),
            ("https://github.com/o/r?x=1", None),
            ("git@github.com.evil.example:o/r", None),
            ("git@evil.example:github.com/o/r", None),
            ("ftp://github.com/o/r", None),
            ("https://github.com/o/r/extra", None),
            ("https://github.com/o/r/extra/more.git", None),
            ("git@github.com:o/r/extra", None),
            ("https://github.com/only-owner", None),
            ("https://github.com/", None),
            ("https://github.com", None),
            ("/some/local/path/github.com:o/r", None),
            ("", None),
            ("ssh://evil.example%2F@github.com/o/r", None),
            ("ssh://evil.example%2Fx@github.com/o/r", None),
            ("ssh://git@evil.example%2Fx@github.com/o/r", None),
            ("ssh://%3A22%2Fx@github.com/o/r", None),
            ("ssh://[evil.example]@github.com/o/r", None),
            ("ssh://[evil.example]:22@github.com/o/r", None),
            ("ssh://@[evil.example]@github.com/o/r", None),
            ("ssh://x@[evil.example]:22@github.com/o/r", None),
            ("[evil.example]@github.com:o/r", None),
            ("x@[evil.example]@github.com:o/r", None),
            ("git://evil.example%2F@github.com/o/r", None),
            ("git@github.com:/o/r", None),
            ("git+ssh://git@github.com/o/r", None),
            ("ssh+git://git@github.com/o/r", None),
            ("ssh://evil.example%5B@github.com/o/r", None),
            ("https://github.com%2eevil.example/o/r", None),
            ("ssh://git@github.com%2eevil.example/o/r", None),
            ("ssh://git@[github.com]/o/r", None),
            ("https://github.com/o/r", Some("o/r")),
            ("https://github.com/o/r.git", Some("o/r")),
            ("https://user:tok@github.com/o/r", Some("o/r")),
            ("https://github.com:443/o/r", Some("o/r")),
            ("ssh://git@github.com/o/r", Some("o/r")),
            ("ssh://git@github.com:22/o/r", Some("o/r")),
            ("git@github.com:o/r", Some("o/r")),
            ("github.com:o/r", Some("o/r")),
            ("https://evil.example%2F@github.com/o/r", Some("o/r")),
            ("https://evil.example%3F@github.com/o/r", Some("o/r")),
            ("https://evil.example;@github.com/o/r", Some("o/r")),
            ("https://evil.example:80@github.com/o/r", Some("o/r")),
            ("https://[evil.example]@github.com/o/r", Some("o/r")),
            ("ssh://evil.example:22@github.com/o/r", Some("o/r")),
            ("evil.example@github.com:o/r", Some("o/r")),
        ] {
            let got = Repo::from_remote_url(url);
            match want {
                Some(want) => assert_eq!(got.as_ref().map(Repo::as_str), Ok(want), "{url}"),
                None => assert!(got.is_err(), "{url} gave {got:?}"),
            }
        }
    }

    #[test]
    fn refuses_other_remotes_without_repeating_the_url() {
        for url in ["https://user:secret@example.com/a/b", "https://user:secret@github.com/a/b/c", "https://user:secret@github.com:x/a/b"] {
            let err = Repo::from_remote_url(url).unwrap_err();
            assert!(!err.contains("secret") && !err.contains("user"), "{err}");
        }
    }

    #[test]
    fn a_repository_is_owner_slash_name() {
        assert!(Repo::parse("a/b").is_ok());
        for bad in ["", "a", "a/", "/b", "a/b/c", "a/..", "a b/c", "a/b?x=1", "a/\u{1b}[2J"] {
            assert!(Repo::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn reads_tsv_rows_with_escapes() {
        let rows = parse_rows("bug\tD73A4A\ta\\tb\\nc\\\\d\nempty\t000000\t\n").unwrap();
        assert_eq!(rows[0], Label { name: "bug".into(), color: "d73a4a".into(), description: "a\tb\nc\\d".into() });
        assert_eq!(rows[1].description, "");
        assert_eq!(parse_rows("").unwrap().len(), 0);
    }

    #[test]
    fn a_row_that_is_not_a_label_is_an_error() {
        for bad in ["bug\td73a4a", "bug\td73a4a\tx\ty", "bug\tnothex\tx", "\td73a4a\tx", "<html>"] {
            assert!(parse_rows(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn encodes_a_name_as_one_path_segment() {
        assert_eq!(path_segment("good first issue"), "good%20first%20issue");
        assert_eq!(path_segment("a/b:c?d#e"), "a%2Fb%3Ac%3Fd%23e");
        assert_eq!(path_segment("área"), "%C3%A1rea");
    }
}
