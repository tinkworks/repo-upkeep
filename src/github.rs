//! Talks to GitHub by running the `gh` program as a child.
//!
//! `gh` already holds the user's login. Running it means this tool never reads, passes on or prints a token, and
//! needs no HTTP or JSON crate. The answer is cut down to tab-separated rows by `gh`'s own `--jq`.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

/// A request that failed: GitHub's status and body when an answer came, and what to print.
#[derive(Debug)]
pub(crate) struct Failure {
    status: Option<u16>,
    body: String,
    message: String,
}

impl Failure {
    fn plain(message: String) -> Self {
        Self { status: None, body: String::new(), message }
    }
}

/// Whether a request changes something on GitHub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Read,
    Write,
}

/// GitHub asks for at least this long between two requests that change something, to help avoid its secondary rate limits.
const WRITE_GAP: Duration = Duration::from_secs(1);

/// Whether this process has sent a write. One flag for the whole run, not one per repository, so the pause between two
/// writes holds whichever repositories they go to.
static WROTE: AtomicBool = AtomicBool::new(false);

/// Runs `gh api` and returns the body it printed. Every write but the first is sent one second after the one before;
/// a rate-limited request is sent again after the wait GitHub asks for.
fn gh(kind: Kind, args: &[&str]) -> Result<String, Failure> {
    let now = || SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    send(kind, args, &WROTE, run_gh, sleep, now)
}

/// Waits. A debug build given `REPO_UPKEEP_TEST_WAITS`, a file, adds a line `wait <milliseconds> ms` to it instead of
/// waiting, so `tests/cli.rs` sees the waits of the built binary without taking the time. A release build ignores it.
fn sleep(wait: Duration) {
    if cfg!(debug_assertions)
        && let Some(path) = std::env::var_os("REPO_UPKEEP_TEST_WAITS")
        && OpenOptions::new().create(true).append(true).open(path).and_then(|mut f| writeln!(f, "wait {} ms", wait.as_millis())).is_ok()
    {
        return;
    }
    #[expect(clippy::disallowed_methods, reason = "GitHub names a time to wait, and no event marks its end")]
    thread::sleep(wait);
}

/// Sends one request through `run`. A write after an earlier one (`wrote`) is first paused `WRITE_GAP`. A write sent
/// again after a rate limit is not paused once more: the rate-limit wait spaces it, and is made at least `WRITE_GAP`.
fn send(
    kind: Kind,
    args: &[&str],
    wrote: &AtomicBool,
    mut run: impl FnMut(&[&str]) -> Result<Ran, String>,
    mut sleep: impl FnMut(Duration),
    now: impl Fn() -> u64,
) -> Result<String, Failure> {
    let least = match kind {
        Kind::Read => Duration::ZERO,
        Kind::Write => {
            if wrote.swap(true, Ordering::Relaxed) {
                sleep(WRITE_GAP);
            }
            WRITE_GAP
        }
    };
    with_retries(|| run(args), sleep, now, least)
}

/// What one run of `gh api --include` gave.
struct Ran {
    ok: bool,
    exit: String,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run_gh(args: &[&str]) -> Result<Ran, String> {
    let out = Command::new("gh")
        // `--include` prints the status line and the headers before the body, also on an error and with `--silent`.
        .args(["api", "--hostname", HOST, "--include"])
        .args(args)
        // `GH_HOST` and `GH_REPO` would otherwise steer gh elsewhere; the explicit host and endpoint decide.
        .env_remove("GH_HOST")
        .env_remove("GH_REPO")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run gh: {e}"))?;
    Ok(Ran { ok: out.status.success(), exit: out.status.to_string(), stdout: out.stdout, stderr: out.stderr })
}

/// A request is sent at most this many times.
const MAX_TRIES: u32 = 4;
/// The longest one wait. GitHub asking for longer (a primary limit can reset an hour later) stops the run at once.
const MAX_WAIT: Duration = Duration::from_secs(300);
/// The wait when GitHub names none, doubled on each further try: "wait for at least one minute".
const DEFAULT_WAIT: Duration = Duration::from_secs(60);

/// Runs `run` until it succeeds, fails other than by a rate limit, or a cap is reached. Every wait goes through `sleep`,
/// and is at least `least`.
fn with_retries(
    mut run: impl FnMut() -> Result<Ran, String>,
    mut sleep: impl FnMut(Duration),
    now: impl Fn() -> u64,
    least: Duration,
) -> Result<String, Failure> {
    let mut tries = 1;
    loop {
        let ran = run().map_err(Failure::plain)?;
        let response = String::from_utf8(ran.stdout)
            .map_err(|_| "gh printed text that is not UTF-8".to_string())
            .and_then(|text| Response::parse(&text));
        if ran.ok {
            return response.map(|r| r.body).map_err(Failure::plain);
        }
        let said = String::from_utf8_lossy(&ran.stderr);
        let said = said.trim();
        let said = if said.is_empty() { "no message".to_string() } else { show(said) };
        let message = format!("gh {}: {said}", ran.exit);
        let Ok(response) = response else {
            return Err(Failure::plain(message));
        };
        let Some(wait) = response.rate_limit_wait(now(), tries) else {
            return Err(Failure { status: Some(response.status), body: response.body, message });
        };
        let status = response.status;
        if wait > MAX_WAIT {
            return Err(Failure::plain(format!(
                "{message}; GitHub limits the rate and asks for a wait of {} s, longer than the {} s this waits; run again later",
                wait.as_secs(),
                MAX_WAIT.as_secs()
            )));
        }
        if tries == MAX_TRIES {
            return Err(Failure::plain(format!("{message}; GitHub still limits the rate after {MAX_TRIES} tries; run again later")));
        }
        tries += 1;
        let wait = wait.max(least);
        eprintln!("repo-upkeep: GitHub limits the rate (HTTP {status}); waiting {} s, then try {tries} of {MAX_TRIES}", wait.as_secs());
        sleep(wait);
    }
}

/// What `gh api --include` printed: the status line, the headers, then the body.
#[derive(Debug)]
struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Response {
    fn parse(text: &str) -> Result<Self, String> {
        let mut rest = text;
        let mut head = Vec::new();
        // gh ends the status line with `\n` and each header with `\r\n`, then writes an empty line.
        loop {
            let (line, after) = rest.split_once('\n').ok_or("gh printed no response headers")?;
            rest = after;
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.is_empty() {
                break;
            }
            head.push(line);
        }
        let status = head
            .first()
            .and_then(|line| line.strip_prefix("HTTP/"))
            .and_then(|line| line.split(' ').nth(1))
            .and_then(|code| code.parse().ok())
            .ok_or("gh printed no HTTP status line")?;
        let headers = head[1..]
            .iter()
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
            .collect();
        Ok(Self { status, headers, body: rest.to_string() })
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// How long GitHub asks to wait before `tries + 1`, if this answer is a rate limit: a 429, or a 403 with
    /// `retry-after` or `x-ratelimit-remaining: 0`. Any other 403 is not one. `now` is in seconds since 1970.
    fn rate_limit_wait(&self, now: u64, tries: u32) -> Option<Duration> {
        let retry_after = self.header("retry-after");
        let exhausted = self.header("x-ratelimit-remaining") == Some("0");
        let limited = match self.status {
            429 => true,
            403 => retry_after.is_some() || exhausted,
            _ => false,
        };
        if !limited {
            return None;
        }
        if let Some(secs) = retry_after.and_then(|v| v.parse::<u64>().ok()) {
            return Some(Duration::from_secs(secs));
        }
        if let Some(reset) = self.header("x-ratelimit-reset").filter(|_| exhausted).and_then(|v| v.parse::<u64>().ok()) {
            // One second more, as the reset is a whole second and the clocks may differ by part of one.
            return Some(Duration::from_secs(reset.saturating_sub(now).saturating_add(1)));
        }
        Some(DEFAULT_WAIT.saturating_mul(2u32.saturating_pow(tries.saturating_sub(1))))
    }
}

/// All labels of the repository. Every page is read, up to the first that is not full: each is a new `gh` process and
/// connection, so an empty one more is not asked for. Any failure is an error, never a shorter list.
pub(crate) fn read_labels(repo: &Repo) -> Result<Vec<Label>, String> {
    let mut labels: Vec<Label> = Vec::new();
    for page in 1..=MAX_PAGES {
        let endpoint = format!("repos/{}/labels?per_page={PAGE}&page={page}", repo.as_str());
        let text = gh(Kind::Read, &[&endpoint, "--jq", ".[] | [.name, .color, (.description // \"\")] | @tsv"]).map_err(|f| f.message)?;
        let rows = parse_rows(&text).map_err(|e| format!("page {page}: {e}"))?;
        let last = rows.len() < PAGE;
        for row in rows {
            if labels.iter().any(|l| l.name.to_lowercase() == row.name.to_lowercase()) {
                return Err(format!("page {page}: label {} came twice", show(&row.name)));
            }
            labels.push(row);
        }
        if last {
            return Ok(labels);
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

/// The label GitHub has under `name`, in any letter case, as GitHub writes the name. `None` if it has none (404).
pub(crate) fn read_label(repo: &Repo, name: &str) -> Result<Option<Label>, String> {
    let endpoint = format!("repos/{}/labels/{}", repo.as_str(), path_segment(name));
    match gh(Kind::Read, &[&endpoint, "--jq", "[.name, .color, (.description // \"\")] | @tsv"]) {
        Ok(text) => match parse_rows(&text)?[..] {
            [ref label] => Ok(Some(label.clone())),
            _ => Err(format!("reading the label {} gave not one row: {}", show(name), show(&text))),
        },
        Err(f) if f.status == Some(404) => Ok(None),
        Err(f) => Err(f.message),
    }
}

/// A write that GitHub refused.
#[derive(Debug)]
pub(crate) enum Refused {
    /// A create or a rename: a label of that name exists (names ignore letter case).
    Exists(String),
    /// An update or a rename: no label of that name exists.
    Missing(String),
    /// Anything else.
    Other(String),
}

impl Refused {
    pub(crate) fn message(&self) -> &str {
        match self {
            Refused::Exists(m) | Refused::Missing(m) | Refused::Other(m) => m,
        }
    }
}

/// Whether GitHub refused a create or a rename because the name is taken, read as `gh label create --force` reads it: a 422 whose
/// one error is `already_exists` on `name`.
fn name_taken(failure: &Failure) -> bool {
    let body: String = failure.body.chars().filter(|c| !c.is_whitespace()).collect();
    failure.status == Some(422)
        && body.matches("\"code\":").count() == 1
        && body.contains("\"code\":\"already_exists\"")
        && body.contains("\"field\":\"name\"")
}

// The writes do not pass `--silent`: it would drop the body of an error too, and that body tells a taken name.

pub(crate) fn create(repo: &Repo, label: &Label) -> Result<(), Refused> {
    let endpoint = format!("repos/{}/labels", repo.as_str());
    gh(
        Kind::Write,
        &[
            "--method",
            "POST",
            &endpoint,
            "-f",
            &format!("name={}", label.name),
            "-f",
            &format!("color={}", label.color),
            "-f",
            &format!("description={}", label.description),
        ],
    )
    .map(drop)
    .map_err(|f| if name_taken(&f) { Refused::Exists(f.message) } else { Refused::Other(f.message) })
}

/// Changes the color and description of the label GitHub knows as `name`. The name is not changed.
pub(crate) fn update(repo: &Repo, name: &str, label: &Label) -> Result<(), Refused> {
    patch(repo, name, label, &[])
}

/// Renames the label GitHub knows as `name` to the name of `label`, with its color and description. Issues keep it.
pub(crate) fn rename(repo: &Repo, name: &str, label: &Label) -> Result<(), Refused> {
    patch(repo, name, label, &["-f", &format!("new_name={}", label.name)])
}

fn patch(repo: &Repo, name: &str, label: &Label, more: &[&str]) -> Result<(), Refused> {
    let endpoint = format!("repos/{}/labels/{}", repo.as_str(), path_segment(name));
    let (color, description) = (format!("color={}", label.color), format!("description={}", label.description));
    let args = [&["--method", "PATCH", &endpoint, "-f", &color, "-f", &description], more].concat();
    gh(Kind::Write, &args).map(drop).map_err(|f| {
        if f.status == Some(404) {
            Refused::Missing(f.message)
        } else if name_taken(&f) {
            Refused::Exists(f.message)
        } else {
            Refused::Other(f.message)
        }
    })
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

    /// An answer as `gh api --include` prints it.
    fn answer(status: &str, headers: &[&str], body: &str) -> String {
        let mut out = format!("HTTP/2.0 {status}\n");
        for h in headers {
            out.push_str(&format!("{h}\r\n"));
        }
        out.push_str(&format!("\r\n{body}"));
        out
    }

    fn wait(status: &str, headers: &[&str], tries: u32) -> Option<u64> {
        Response::parse(&answer(status, headers, "")).unwrap().rate_limit_wait(1_000, tries).map(|d| d.as_secs())
    }

    #[test]
    fn reads_the_status_headers_and_body() {
        let r = Response::parse(&answer("200 OK", &["Content-Type: a", "X-Ratelimit-Remaining: 4999"], "bug\t\r\n\r\nx\n")).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.header("x-ratelimit-remaining"), Some("4999"));
        assert_eq!(r.body, "bug\t\r\n\r\nx\n");
        assert_eq!(Response::parse("HTTP/2.0 204 No Content\n\r\n").unwrap().body, "");
        for bad in ["", "bug\td73a4a\tx\n", "HTTP/2.0 200 OK\r\nX: y\r\n", "HTTP/2.0 OK\n\r\n", "\r\n"] {
            assert!(Response::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn what_is_a_rate_limit_and_how_long_to_wait() {
        // (status, headers, tries so far, wait in seconds); the clock reads 1000.
        let cases: &[(&str, &[&str], u32, Option<u64>)] = &[
            ("429 Too Many Requests", &["Retry-After: 30"], 1, Some(30)),
            ("429 Too Many Requests", &["Retry-After: 0"], 1, Some(0)),
            ("403 Forbidden", &["Retry-After: 45"], 1, Some(45)),
            ("403 Forbidden", &["X-Ratelimit-Remaining: 0", "X-Ratelimit-Reset: 1100"], 1, Some(101)),
            // retry-after first, as GitHub says.
            ("403 Forbidden", &["Retry-After: 5", "X-Ratelimit-Remaining: 0", "X-Ratelimit-Reset: 1100"], 1, Some(5)),
            // A reset that is past: one second.
            ("429 Too Many Requests", &["X-Ratelimit-Remaining: 0", "X-Ratelimit-Reset: 10"], 1, Some(1)),
            // A reset far ahead is returned as it is; the caller refuses to wait that long.
            ("403 Forbidden", &["X-Ratelimit-Remaining: 0", "X-Ratelimit-Reset: 4600"], 1, Some(3601)),
            // No header, or one that is not a number of seconds: a minute, doubled for each further try.
            ("429 Too Many Requests", &[], 1, Some(60)),
            ("429 Too Many Requests", &[], 3, Some(240)),
            ("429 Too Many Requests", &["Retry-After: Wed, 21 Oct 2026 07:28:00 GMT"], 1, Some(60)),
            ("403 Forbidden", &["Retry-After: soon"], 2, Some(120)),
            ("403 Forbidden", &["Retry-After: -5"], 1, Some(60)),
            ("403 Forbidden", &["X-Ratelimit-Remaining: 0"], 1, Some(60)),
            ("403 Forbidden", &["X-Ratelimit-Remaining: 0", "X-Ratelimit-Reset: later"], 1, Some(60)),
            // A reset without the limit used up is not a rate limit, and 429 waits a minute.
            ("429 Too Many Requests", &["X-Ratelimit-Remaining: 7", "X-Ratelimit-Reset: 1100"], 1, Some(60)),
            // Any other 403, and other statuses, are not a rate limit.
            ("403 Forbidden", &[], 1, None),
            ("403 Forbidden", &["X-Ratelimit-Remaining: 4999", "X-Ratelimit-Reset: 1100"], 1, None),
            ("403 Forbidden", &["X-Ratelimit-Remaining: zero"], 1, None),
            ("404 Not Found", &["Retry-After: 1"], 1, None),
            ("500 Internal Server Error", &["X-Ratelimit-Remaining: 0"], 1, None),
        ];
        for (status, headers, tries, want) in cases {
            assert_eq!(wait(status, headers, *tries), *want, "{status} {headers:?} try {tries}");
        }
    }

    /// Runs `with_retries` against answers given in order, with a fake sleeper. Returns the result, the runs and the waits.
    fn retried(answers: &[(bool, String)]) -> (Result<String, String>, usize, Vec<u64>) {
        let (result, runs, waits) = retried_with_status(answers);
        (result.map_err(|f| f.message), runs, waits)
    }

    fn retried_with_status(answers: &[(bool, String)]) -> (Result<String, Failure>, usize, Vec<u64>) {
        let mut runs = 0;
        let mut waits = Vec::new();
        let result = with_retries(
            || {
                let (ok, stdout) = answers.get(runs).cloned().expect("asked more often than the test answers");
                runs += 1;
                Ok(Ran { ok, exit: "exit status: 1".into(), stdout: stdout.into_bytes(), stderr: b"gh: limited (HTTP 429)\n".to_vec() })
            },
            |d: Duration| waits.push(d.as_secs()),
            || 1_000,
            Duration::ZERO,
        );
        (result, runs, waits)
    }

    /// Sends `requests` in order through `send`, sharing one `wrote` flag and one fake sleeper, and answers each try
    /// from `answers` in order. Returns the results, what each try was sent as, and the waits in seconds.
    fn sent(requests: &[(Kind, &str)], answers: &[(bool, String)]) -> (Vec<Result<String, String>>, Vec<String>, Vec<u64>) {
        let wrote = AtomicBool::new(false);
        let mut tries = Vec::new();
        let mut waits = Vec::new();
        let mut results = Vec::new();
        for (kind, endpoint) in requests {
            let result = send(
                *kind,
                &[endpoint],
                &wrote,
                |args: &[&str]| {
                    let (ok, stdout) = answers.get(tries.len()).cloned().expect("asked more often than the test answers");
                    tries.push(args.join(" "));
                    Ok(Ran { ok, exit: "exit status: 1".into(), stdout: stdout.into_bytes(), stderr: b"gh: limited\n".to_vec() })
                },
                |d: Duration| waits.push(d.as_secs()),
                || 1_000,
            );
            results.push(result.map_err(|f| f.message));
        }
        (results, tries, waits)
    }

    fn ok() -> (bool, String) {
        (true, answer("200 OK", &[], ""))
    }

    #[test]
    fn every_write_but_the_first_is_paused_one_second_and_reads_never() {
        use Kind::{Read, Write};
        let requests = [(Read, "r1"), (Read, "r2"), (Write, "w1"), (Read, "r3"), (Read, "r4"), (Write, "w2"), (Write, "w3"), (Read, "r5")];
        let (results, tries, waits) = sent(&requests, &vec![ok(); requests.len()]);
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        assert_eq!(tries, ["r1", "r2", "w1", "r3", "r4", "w2", "w3", "r5"]);
        assert_eq!(waits, [1, 1]);
    }

    #[test]
    fn the_pause_counts_across_repositories() {
        let requests = [(Kind::Write, "repos/a/one/labels"), (Kind::Write, "repos/b/two/labels/x"), (Kind::Read, "repos/a/one/labels")];
        let (_, tries, waits) = sent(&requests, &vec![ok(); 3]);
        assert_eq!(tries, ["repos/a/one/labels", "repos/b/two/labels/x", "repos/a/one/labels"]);
        assert_eq!(waits, [1]);
    }

    #[test]
    fn a_write_sent_again_after_a_rate_limit_is_not_paused_twice() {
        // w2 is paused before its first try, then waits out the limit only: 7 s, not 7 + 1.
        let requests = [(Kind::Write, "w1"), (Kind::Write, "w2"), (Kind::Write, "w3")];
        let (results, tries, waits) = sent(&requests, &[ok(), limited("7"), ok(), ok()]);
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        assert_eq!(tries, ["w1", "w2", "w2", "w3"]);
        assert_eq!(waits, [1, 7, 1]);
    }

    #[test]
    fn a_write_is_sent_again_no_sooner_than_one_second_and_a_read_as_github_says() {
        // The first write of the run is limited: no pause before it, and `Retry-After: 0` still waits a second.
        let requests = [(Kind::Write, "w1"), (Kind::Read, "r1"), (Kind::Write, "w2")];
        let (results, tries, waits) = sent(&requests, &[limited("0"), ok(), limited("0"), ok(), ok()]);
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        assert_eq!(tries, ["w1", "w1", "r1", "r1", "w2"]);
        assert_eq!(waits, [1, 0, 1]);
    }

    #[test]
    fn a_failed_write_still_counts_as_a_write() {
        let requests = [(Kind::Write, "w1"), (Kind::Write, "w2")];
        let (results, _, waits) = sent(&requests, &[(false, answer("422 Unprocessable Entity", &[], "{}")), ok()]);
        assert!(results[0].is_err() && results[1].is_ok(), "{results:?}");
        assert_eq!(waits, [1]);
    }

    fn limited(retry_after: &str) -> (bool, String) {
        (false, answer("429 Too Many Requests", &[&format!("Retry-After: {retry_after}")], "{}"))
    }

    #[test]
    fn a_rate_limited_request_is_sent_again_after_the_wait() {
        let (result, runs, waits) = retried(&[limited("7"), limited("bad"), (true, answer("200 OK", &[], "bug\n"))]);
        assert_eq!(result, Ok("bug\n".to_string()));
        assert_eq!(runs, 3);
        assert_eq!(waits, [7, 120]);
    }

    #[test]
    fn the_tries_are_capped() {
        let (result, runs, waits) = retried(&vec![limited("1"); 10]);
        let e = result.unwrap_err();
        assert!(e.contains("HTTP 429") && e.contains("after 4 tries"), "{e}");
        assert_eq!(runs, 4);
        assert_eq!(waits, [1, 1, 1]);
    }

    #[test]
    fn a_wait_longer_than_the_cap_stops_at_once() {
        let (result, runs, waits) = retried(&[limited("301"), limited("1")]);
        let e = result.unwrap_err();
        assert!(e.contains("a wait of 301 s, longer than the 300 s"), "{e}");
        assert_eq!((runs, waits.len()), (1, 0));
        let (result, _, waits) = retried(&[limited("300"), (true, answer("200 OK", &[], ""))]);
        assert_eq!((result, waits), (Ok(String::new()), vec![300]));
    }

    #[test]
    fn any_other_failure_stops_at_once() {
        for answer in [
            answer("403 Forbidden", &["X-Ratelimit-Remaining: 12"], "{}"),
            answer("502 Bad Gateway", &["Retry-After: 1"], ""),
            // gh failed before an answer came: nothing printed.
            String::new(),
        ] {
            let (result, runs, waits) = retried(&[(false, answer.clone()), limited("1")]);
            assert_eq!(result, Err("gh exit status: 1: gh: limited (HTTP 429)".to_string()), "{answer:?}");
            assert_eq!((runs, waits.len()), (1, 0), "{answer:?}");
        }
    }

    #[test]
    fn success_without_a_status_line_is_an_error() {
        let (result, _, _) = retried(&[(true, "bug\td73a4a\tx\n".to_string())]);
        assert!(result.unwrap_err().contains("no response headers"));
    }

    /// GitHub's answer to creating a label whose name is taken, as it sends it.
    const TAKEN: &str = r#"{"message":"Validation Failed","errors":[{"resource":"Label","code":"already_exists","field":"name"}],"documentation_url":"https://docs.github.com/rest/issues/labels#create-a-label","status":"422"}"#;

    #[test]
    fn a_failure_keeps_the_status_and_body() {
        let (result, _, _) = retried_with_status(&[(false, answer("422 Unprocessable Entity", &[], TAKEN))]);
        let f = result.unwrap_err();
        assert_eq!((f.status, f.body.as_str()), (Some(422), TAKEN));
        let (result, _, _) = retried_with_status(&[(false, String::new())]);
        assert_eq!(result.unwrap_err().status, None);
    }

    #[test]
    fn a_taken_name_is_only_a_422_with_one_already_exists_error_on_the_name() {
        let failure = |status, body: &str| Failure { status: Some(status), body: body.to_string(), message: String::new() };
        assert!(name_taken(&failure(422, TAKEN)));
        assert!(name_taken(&failure(422, &TAKEN.replace(',', ", ").replace(':', ": "))));
        for (status, body) in [
            (400, TAKEN.to_string()),
            (422, TAKEN.replace("already_exists", "invalid")),
            (422, TAKEN.replace("\"field\":\"name\"", "\"field\":\"color\"")),
            (422, TAKEN.replace("}]", "},{\"resource\":\"Label\",\"code\":\"invalid\",\"field\":\"color\"}]")),
            (422, r#"{"message":"Validation Failed"}"#.to_string()),
        ] {
            assert!(!name_taken(&failure(status, &body)), "{status} {body}");
        }
    }

    #[test]
    fn encodes_a_name_as_one_path_segment() {
        assert_eq!(path_segment("good first issue"), "good%20first%20issue");
        assert_eq!(path_segment("a/b:c?d#e"), "a%2Fb%3Ac%3Fd%23e");
        assert_eq!(path_segment("área"), "%C3%A1rea");
    }
}
