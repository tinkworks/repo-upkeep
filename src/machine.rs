//! `setup-machine`: takes a fresh Linux machine to the versions a repository pins, so that it can build and test it.
//!
//! What to install comes from the repository: the toolchain from `rust-toolchain.toml`, every other tool from
//! `ci/tools.txt`, and the SHA-256 of each archive from `ci/tools.sha256`. All of it is read and checked before
//! anything is changed. A step that fails doesn't stop the next one, so one unreachable host doesn't leave the machine
//! with nothing; the exit code then says that not all of it was done.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use clap::Args as ClapArgs;

use crate::Exit;
use crate::git::Scratch;
use crate::labels::show;

const TOOLCHAIN: &str = "rust-toolchain.toml";
const TOOLS: &str = "ci/tools.txt";
const SUMS: &str = "ci/tools.sha256";
/// The first line of a cargo config this command wrote; it may write that file again.
const MARKER: &str = "# Written by repo-upkeep setup-machine: low-disk mode.";
/// How the config written by the script this command replaces starts.
const OLD_MARKER: &str = "# Written by scripts/cloud-env-setup.sh: low-disk mode";
/// A C compiler for crates that build C, git and curl for everything else, xz and unzip for the archives, and Python for
/// the template's scripts, which its tests run.
const PACKAGES: &[&str] = &["build-essential", "pkg-config", "git", "curl", "ca-certificates", "xz-utils", "unzip", "python3"];
/// What a desktop app made with Rune links to on Linux.
const DESKTOP_PACKAGES: &[&str] = &["libxkbcommon-dev", "libwayland-dev"];

#[derive(ClapArgs)]
pub(crate) struct Args {
    /// The top folder of the repository to set the machine up for.
    #[arg(long, value_name = "PATH", default_value = ".")]
    dir: PathBuf,
    /// Print what would be installed, at which versions. Runs nothing and changes nothing.
    #[arg(long)]
    plan: bool,
    /// Install only: don't fetch the dependencies or build the code and its tests.
    #[arg(long)]
    no_warm: bool,
    /// Also install the system libraries of a Rune desktop app.
    #[arg(long)]
    desktop: bool,
    /// Features to build the tests with, as `cargo nextest run --features` takes them.
    #[arg(long, value_name = "FEATURES", conflicts_with = "no_warm")]
    test_features: Option<String>,
    /// How the repository's low-disk variables start, such as `ERK_` for `ERK_LOW_DISK`. Default: ci-setup's, `RB_`.
    #[arg(long, value_name = "PREFIX")]
    low_disk_prefix: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arch {
    X86_64,
    Aarch64,
}

impl Arch {
    fn here() -> Option<Self> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("linux", "x86_64") => Some(Self::X86_64),
            ("linux", "aarch64") => Some(Self::Aarch64),
            _ => None,
        }
    }

    fn pick(self, x86_64: &'static str, aarch64: &'static str) -> &'static str {
        match self {
            Self::X86_64 => x86_64,
            Self::Aarch64 => aarch64,
        }
    }
}

/// One line of `ci/tools.txt`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Tool {
    name: String,
    version: String,
    /// The crate `cargo binstall` installs it from; `None` if it isn't installed that way.
    krate: Option<String>,
}

/// A name or a version: it becomes part of a URL, a path and an argument.
fn plain(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphanumeric()) && text.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
}

/// The tools of the file: name, version, and the crate if it isn't the name (`-`: not through binstall). Every broken
/// line is reported.
fn parse_tools(text: &str) -> Result<Vec<Tool>, Vec<String>> {
    let mut tools: Vec<Tool> = Vec::new();
    let mut errors = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (name, version, krate) = match fields[..] {
            [] => continue,
            [first, ..] if first.starts_with('#') => continue,
            [name, version] => (name, version, Some(name)),
            [name, version, "-"] => (name, version, None),
            [name, version, krate] => (name, version, Some(krate)),
            _ => {
                errors.push(format!("line {n}: expected a tool, its version, and at most a crate"));
                continue;
            }
        };
        if let Some(bad) = [Some(name), Some(version), krate].into_iter().flatten().find(|t| !plain(t)) {
            errors.push(format!("line {n}: {} is not a name or a version", show(bad)));
        } else if tools.iter().any(|t| t.name == name) {
            errors.push(format!("line {n}: {name} is pinned twice"));
        } else {
            tools.push(Tool { name: name.to_string(), version: version.to_string(), krate: krate.map(str::to_string) });
        }
    }
    if errors.is_empty() && tools.is_empty() {
        errors.push("the file pins no tool".to_string());
    }
    if errors.is_empty() { Ok(tools) } else { Err(errors) }
}

/// The `channel` of `rust-toolchain.toml`.
fn parse_channel(text: &str) -> Result<String, String> {
    let value = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("channel")?.trim_start().strip_prefix('='))
        .find_map(|rest| rest.trim_start().strip_prefix('"')?.split_once('"').map(|(value, _)| value))
        .ok_or("no channel = \"...\" in it")?;
    if plain(value) { Ok(value.to_string()) } else { Err(format!("{} is not a toolchain", show(value))) }
}

/// The SHA-256 the file lists for an archive, in lowercase.
fn sum_of(sums: &str, archive: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let (sum, name) = (fields.next()?, fields.next()?);
        (name == archive && sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit())).then(|| sum.to_ascii_lowercase())
    })
}

/// A tool that comes as an archive from its own release.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Archive {
    tool: String,
    version: String,
    url: String,
    /// What `ci/tools.sha256` calls it.
    name: String,
    /// Where the program is inside it.
    member: String,
    /// How the program is asked for its version.
    ask: &'static str,
}

/// The archive of a tool, or `None` for a tool this command doesn't install that way.
fn archive(tool: &str, v: &str, arch: Arch) -> Option<Archive> {
    let cpu = arch.pick("x86_64", "aarch64");
    let (repo, tag, file, name, member, ask) = match tool {
        "cargo-binstall" => {
            let tail = format!("{cpu}-unknown-linux-musl.tgz");
            let file = format!("cargo-binstall-{tail}");
            ("cargo-bins/cargo-binstall", format!("v{v}"), file, format!("cargo-binstall-{v}-{tail}"), "cargo-binstall".to_string(), "-V")
        }
        "shellcheck" => {
            let file = format!("shellcheck-v{v}.linux.{cpu}.tar.xz");
            ("koalaman/shellcheck", format!("v{v}"), file.clone(), file, format!("shellcheck-v{v}/shellcheck"), "-V")
        }
        "actionlint" => {
            let file = format!("actionlint_{v}_linux_{}.tar.gz", arch.pick("amd64", "arm64"));
            ("rhysd/actionlint", format!("v{v}"), file.clone(), file, "actionlint".to_string(), "-version")
        }
        "bun" => {
            let dir = format!("linux-{}", arch.pick("x64", "aarch64"));
            let name = format!("bun-{v}-{dir}.zip");
            ("oven-sh/bun", format!("bun-v{v}"), format!("bun-{dir}.zip"), name, format!("bun-{dir}/bun"), "--version")
        }
        _ => return None,
    };
    let url = format!("https://github.com/{repo}/releases/download/{tag}/{file}");
    Some(Archive { tool: tool.to_string(), version: v.to_string(), url, name, member, ask })
}

/// The version a tool prints: alone on its first line, or after `version: ` (shellcheck).
fn printed_version(text: &str) -> &str {
    text.lines().find_map(|l| l.strip_prefix("version: ")).or_else(|| text.lines().next()).unwrap_or("").trim()
}

/// What the repository asks for.
#[derive(Debug)]
struct Wanted {
    channel: String,
    archives: Vec<(Archive, String)>,
    /// `crate@version`, for `cargo binstall`.
    crates: Vec<String>,
    /// Pinned tools that are not installed here.
    left_out: Vec<String>,
}

/// Works out what to install, or every reason why it can't be.
fn wanted(tools: &[Tool], channel: String, sums: &str, arch: Arch, warm: bool) -> Result<Wanted, Vec<String>> {
    let mut want = Wanted { channel, archives: Vec::new(), crates: Vec::new(), left_out: Vec::new() };
    let mut errors = Vec::new();
    for t in tools {
        if let Some(a) = archive(&t.name, &t.version, arch) {
            match sum_of(sums, &a.name) {
                Some(sum) => want.archives.push((a, sum)),
                None => errors.push(format!("{SUMS}: no SHA-256 for {}", a.name)),
            }
        } else if let Some(krate) = &t.krate {
            want.crates.push(format!("{krate}@{}", t.version));
        } else {
            want.left_out.push(format!("{} {}", t.name, t.version));
        }
    }
    let pinned = |name: &str| tools.iter().any(|t| t.name == name);
    if !want.crates.is_empty() && !pinned("cargo-binstall") {
        errors.push(format!("{TOOLS}: pins crates but no cargo-binstall to install them with"));
    }
    if warm && !pinned("cargo-nextest") {
        errors.push(format!("{TOOLS}: pins no cargo-nextest, which builds the tests; pin it or pass --no-warm"));
    }
    if errors.is_empty() { Ok(want) } else { Err(errors) }
}

/// The repository's own command for the low-disk mode of a small machine.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LowDisk {
    script: &'static str,
    args: Vec<String>,
}

impl LowDisk {
    /// `ci-setup host` where ci-setup is pinned, else the script it was made from.
    fn find(root: &Path, tools: &[Tool], prefix: Option<&str>) -> Option<Self> {
        let has = |script: &str| root.join(script).is_file();
        if tools.iter().any(|t| t.name == "ci-setup") && has("scripts/ci/ci-setup.sh") {
            let prefix = prefix.map(|p| ["--prefix".to_string(), p.to_string()]);
            let args = std::iter::once("host".to_string()).chain(prefix.into_iter().flatten()).collect();
            return Some(Self { script: "scripts/ci/ci-setup.sh", args });
        }
        has("scripts/low-disk.sh").then(|| Self { script: "scripts/low-disk.sh", args: Vec::new() })
    }
}

/// `export NAME=VALUE` lines as pairs. Any other line is an error: nothing is run as shell.
fn parse_exports(text: &str) -> Result<Vec<(String, String)>, String> {
    let ok = |s: &str| s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            line.strip_prefix("export ")
                .and_then(|l| l.split_once('='))
                .filter(|(name, value)| !name.is_empty() && ok(name) && ok(value))
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .ok_or_else(|| format!("the low-disk settings have the line {}", show(line)))
        })
        .collect()
}

/// The text to add to a shell profile so that it holds `line`, or `None` if it does.
fn profile_addition(have: &str, line: &str) -> Option<String> {
    if have.lines().any(|l| l == line) {
        return None;
    }
    let gap = if have.is_empty() || have.ends_with('\n') { "" } else { "\n" };
    Some(format!("{gap}{line}\n"))
}

fn read_or_empty(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        other => other.map_err(|e| format!("{}: {e}", path.display())),
    }
}

/// Writes a file whole or not at all: a reader never sees half of it.
fn replace(path: &Path, text: &str) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, text).and_then(|()| fs::rename(&tmp, path)).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        fail(e)
    })
}

/// The machine being set up, and the repository it is set up for.
struct Machine {
    root: PathBuf,
    home: PathBuf,
    cargo_home: PathBuf,
    path: OsString,
    scratch: Scratch,
}

impl Machine {
    fn new(root: PathBuf) -> Result<Self, String> {
        let dir = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let home = dir("HOME").ok_or("HOME is not set to a folder, so there is nowhere to install to")?;
        let cargo_home = dir("CARGO_HOME").unwrap_or_else(|| home.join(".cargo"));
        let old = std::env::var_os("PATH").unwrap_or_default();
        let dirs = [cargo_home.join("bin"), home.join(".local/bin")].into_iter().chain(std::env::split_paths(&old));
        let path = std::env::join_paths(dirs).map_err(|e| format!("PATH: {e}"))?;
        Ok(Self { root, home, cargo_home, path, scratch: Scratch::new()? })
    }

    fn bin(&self) -> PathBuf {
        self.cargo_home.join("bin")
    }

    /// A child in the repository's folder that finds the tools installed so far.
    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(&self.root).env("PATH", &self.path).env("CARGO_HOME", &self.cargo_home).stdin(Stdio::null());
        cmd
    }

    /// As root: directly if this is root, else through sudo.
    fn as_root(&self, program: &str) -> Result<Command, String> {
        let mut id = self.command("id");
        id.arg("-u");
        if read(id)?.trim() == "0" {
            return Ok(self.command(program));
        }
        let mut cmd = self.command("sudo");
        cmd.arg(program);
        Ok(cmd)
    }

    fn system_packages(&self, want: &[&str]) -> Result<(), String> {
        let mut query = self.command("dpkg-query");
        query.args(["-W", "-f=${Package} ${Status}\\n"]).args(want);
        // It fails when one is unknown, and still prints the others.
        let have = query.output().map_or_default(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        let installed = |p: &&str| have.lines().any(|l| l.strip_prefix(*p) == Some(" install ok installed"));
        let missing: Vec<&str> = want.iter().copied().filter(|p| !installed(p)).collect();
        if missing.is_empty() {
            println!("all present");
            return Ok(());
        }
        if self.command("apt-get").arg("--version").output().is_err() {
            return Err(format!("this is not Debian or Ubuntu: install {} yourself", missing.join(" ")));
        }
        for args in [&["update", "-q"][..], &["install", "-y", "-q", "--no-install-recommends"][..]] {
            let mut cmd = self.as_root("env")?;
            cmd.args(["DEBIAN_FRONTEND=noninteractive", "apt-get"]).args(args);
            if args[0] == "install" {
                cmd.args(&missing);
            }
            run(cmd)?;
        }
        Ok(())
    }

    fn rust(&self, channel: &str) -> Result<(), String> {
        if self.command("rustup").arg("--version").output().is_err() {
            let script = self.scratch.path().join("rustup-init.sh");
            self.download("https://sh.rustup.rs", &script)?;
            // rustup adds its bin folder to PATH in the shell profiles, so a later session finds the tools.
            let mut cmd = self.command("sh");
            cmd.arg(&script).args(["-y", "--default-toolchain", "none", "--profile", "minimal"]);
            run(cmd)?;
        }
        let mut cmd = self.command("rustup");
        cmd.args(["toolchain", "install", channel, "--profile", "minimal"]);
        cmd.args(["--component", "clippy", "--component", "rustfmt", "--component", "llvm-tools-preview"]);
        run(cmd)?;
        let mut cmd = self.command("rustc");
        cmd.arg("--version");
        run(cmd)
    }

    fn download(&self, url: &str, to: &Path) -> Result<(), String> {
        let mut cmd = self.command("curl");
        cmd.args(["--proto", "=https", "--tlsv1.2", "-fsSL", "--retry", "3", "--connect-timeout", "20", "-o"]).arg(to).arg(url);
        run(cmd)
    }

    fn has(&self, a: &Archive) -> bool {
        let mut cmd = self.command(&a.tool);
        cmd.arg(a.ask);
        read(cmd).is_ok_and(|text| printed_version(&text) == a.version)
    }

    /// Installs a tool from its archive, once the archive has the SHA-256 the repository lists.
    fn unpack(&self, a: &Archive, want: &str) -> Result<(), String> {
        if !self.has(a) {
            let dir = self.scratch.path().join(&a.tool);
            fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let file = dir.join(&a.name);
            self.download(&a.url, &file)?;
            let mut cmd = self.command("sha256sum");
            cmd.arg(&file);
            let printed = read(cmd)?;
            let got = printed.split_whitespace().next().unwrap_or("");
            if got != want {
                return Err(format!("{}: SHA-256 {}, expected {want}", a.name, show(got)));
            }
            let zip = Path::new(&a.name).extension().is_some_and(|e| e == "zip");
            let mut cmd = self.command(if zip { "unzip" } else { "tar" });
            // tar works out the compression by itself.
            cmd.args(if zip { &["-q"][..] } else { &["-xf"][..] }).arg(&file).arg(if zip { "-d" } else { "-C" }).arg(&dir);
            run(cmd)?;
            let mut cmd = self.command("install");
            cmd.args(["-D", "-m", "755"]).arg(dir.join(&a.member)).arg(self.bin().join(&a.tool));
            run(cmd)?;
            if !self.has(a) {
                return Err(format!("{} was installed, but does not say it is version {}", a.tool, a.version));
            }
        }
        println!("{} {}", a.tool, a.version);
        Ok(())
    }

    fn cargo_tools(&self, crates: &[String]) -> Result<(), String> {
        let mut cmd = self.command("cargo");
        cmd.args(["binstall", "-y", "--locked", "--disable-telemetry", "--log-level", "warn"]).args(crates);
        run(cmd)?;
        println!("{}", crates.join(" "));
        Ok(())
    }

    fn host(&self, low: &LowDisk, sub: &str) -> Command {
        let mut cmd = self.command("bash");
        cmd.arg(low.script).args(&low.args).arg(sub);
        cmd
    }

    /// Switches the low-disk mode on if the repository's command says this machine needs it: for every later shell and
    /// cargo command, and in `env` for the builds of this run.
    fn low_disk(&self, low: &LowDisk, env: &mut Vec<(String, String)>) -> Result<(), String> {
        run(self.host(low, "status"))?;
        let out = output(self.host(low, "enabled"))?;
        match out.status.code() {
            Some(0) => {}
            Some(1) => return Ok(()),
            _ => return Err(failure("bash", &out)),
        }
        *env = parse_exports(&read(self.host(low, "env"))?)?;
        let (name, _) = env
            .iter()
            .find(|(name, value)| name.ends_with("LOW_DISK") && value == "1")
            .ok_or("the low-disk mode is on, but its settings don't say so")?;
        for file in [".profile", ".bashrc"] {
            let path = self.home.join(file);
            if let Some(add) = profile_addition(&read_or_empty(&path)?, &format!("export {name}=1")) {
                let open = OpenOptions::new().create(true).append(true).open(&path);
                open.and_then(|mut f| f.write_all(add.as_bytes())).map_err(|e| format!("{}: {e}", path.display()))?;
            }
        }
        let configured = self.cargo_config(&read(self.host(low, "cargo-config"))?);
        run(self.host(low, "prune"))?;
        configured
    }

    /// Writes the mode's settings where every cargo command reads them. A config somebody else wrote is left alone.
    fn cargo_config(&self, settings: &str) -> Result<(), String> {
        let path = self.cargo_home.join("config.toml");
        let have = read_or_empty(&path)?;
        let first = have.lines().next().unwrap_or("");
        if have.is_empty() || first == MARKER || first.starts_with(OLD_MARKER) {
            fs::create_dir_all(&self.cargo_home).map_err(|e| format!("{}: {e}", self.cargo_home.display()))?;
            replace(&path, &format!("{MARKER}\n{settings}"))?;
            println!("low-disk settings in {}", path.display());
            return Ok(());
        }
        if has_settings(&have, settings) {
            println!("low-disk settings already in {}", path.display());
            return Ok(());
        }
        Err(format!("{} is not this command's to change; add these to it yourself:\n{}", path.display(), settings.trim_end()))
    }

    /// Builds what is run first: `cargo check` and the tests, both on the dev profile.
    fn warm(&self, low: Option<&LowDisk>, env: &[(String, String)], features: Option<&str>) -> Result<(), String> {
        if let Some(low) = low {
            run(self.host(low, "preflight"))?;
        }
        let mut tests = vec!["nextest", "run", "--workspace", "--locked", "--no-run"];
        tests.extend(features.into_iter().flat_map(|f| ["--features", f]));
        for args in [&["fetch", "--locked"][..], &["check", "--workspace", "--all-targets", "--locked"], &tests] {
            let mut cmd = self.command("cargo");
            cmd.args(args).envs(env.iter().map(|(k, v)| (k, v)));
            run(cmd)?;
        }
        Ok(())
    }
}

/// Each line that isn't blank or a table's header, with the header it is under (empty above the first).
fn lines_by_table(config: &str) -> Vec<(&str, &str)> {
    let mut table = "";
    let mut lines = Vec::new();
    for line in config.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.starts_with('[') {
            table = line;
        } else {
            lines.push((table, line));
        }
    }
    lines
}

/// Whether a cargo config holds every one of the settings, each in the table it belongs to.
fn has_settings(config: &str, settings: &str) -> bool {
    let have = lines_by_table(config);
    lines_by_table(settings).iter().all(|l| have.contains(l))
}

fn name_of(cmd: &Command) -> String {
    let first = cmd.get_args().next().map_or_default(|a| format!(" {}", a.to_string_lossy()));
    show(&format!("{}{first}", cmd.get_program().to_string_lossy()))
}

/// Runs a child whose output is the user's to read.
fn run(mut cmd: Command) -> Result<(), String> {
    let name = name_of(&cmd);
    let status = cmd.status().map_err(|e| format!("cannot run {name}: {e}"))?;
    if status.success() { Ok(()) } else { Err(format!("{name}: {status}")) }
}

fn output(mut cmd: Command) -> Result<Output, String> {
    let name = name_of(&cmd);
    cmd.output().map_err(|e| format!("cannot run {name}: {e}"))
}

fn failure(name: &str, out: &Output) -> String {
    let said = String::from_utf8_lossy(&out.stderr);
    let said = show(&said.trim().lines().collect::<Vec<_>>().join("; "));
    if said.is_empty() { format!("{name}: {}", out.status) } else { format!("{name}: {}: {said}", out.status) }
}

/// Runs a child and returns what it printed.
fn read(cmd: Command) -> Result<String, String> {
    let name = name_of(&cmd);
    let out = output(cmd)?;
    if !out.status.success() {
        return Err(failure(&name, &out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn read_input(root: &Path, file: &str) -> Result<String, String> {
    let mut text = String::new();
    fs::File::open(root.join(file)).and_then(|mut f| f.read_to_string(&mut text)).map_err(|e| format!("{file}: {e}"))?;
    Ok(text)
}

/// Reads the three files and works out what to install from them.
fn read_wanted(root: &Path, arch: Arch, warm: bool) -> Result<(Vec<Tool>, Wanted), Vec<String>> {
    let channel = read_input(root, TOOLCHAIN).and_then(|t| parse_channel(&t).map_err(|e| format!("{TOOLCHAIN}: {e}")));
    let tools = read_input(root, TOOLS)
        .map_err(|e| vec![e])
        .and_then(|t| parse_tools(&t).map_err(|es| es.into_iter().map(|e| format!("{TOOLS}: {e}")).collect()));
    let sums = read_input(root, SUMS);
    match (channel, tools, sums) {
        (Ok(channel), Ok(tools), Ok(sums)) => wanted(&tools, channel, &sums, arch, warm).map(|want| (tools, want)),
        (channel, tools, sums) => Err(channel.err().into_iter().chain(tools.err().into_iter().flatten()).chain(sums.err()).collect()),
    }
}

fn print_plan(want: &Wanted, packages: &[&str], low: Option<&LowDisk>, args: &Args) {
    println!("system packages: {}", packages.join(" "));
    println!("rust {}", want.channel);
    for (a, _) in &want.archives {
        println!("{} {}", a.tool, a.version);
    }
    for c in &want.crates {
        println!("{} (cargo binstall)", c.replacen('@', " ", 1));
    }
    match low {
        Some(low) => println!("low-disk mode: if {} {} says so", low.script, [&low.args[..], &["enabled".to_string()]].concat().join(" ")),
        None => println!("low-disk mode: no command for it in this repository"),
    }
    if args.no_warm {
        println!("warm caches: no");
    } else {
        println!("warm caches: cargo fetch, check and nextest --no-run");
    }
    if !want.left_out.is_empty() {
        println!("pinned, but not installed by this command: {}", want.left_out.join(", "));
    }
}

pub(crate) fn run_command(args: &Args) -> Exit {
    let fail = |message: &str| eprintln!("repo-upkeep: setup-machine: {message}");
    let here = Arch::here();
    let (tools, want) = match read_wanted(&args.dir, here.unwrap_or(Arch::X86_64), !args.no_warm) {
        Ok(found) => found,
        Err(errors) => {
            for e in &errors {
                fail(e);
            }
            fail("nothing was changed");
            return Exit::BadInput;
        }
    };
    let low = LowDisk::find(&args.dir, &tools, args.low_disk_prefix.as_deref());
    if args.low_disk_prefix.is_some() && low.as_ref().is_none_or(|l| l.args.is_empty()) {
        fail("--low-disk-prefix is for a repository that pins ci-setup and has scripts/ci/ci-setup.sh; nothing was changed");
        return Exit::NoAnswer;
    }
    let mut packages = PACKAGES.to_vec();
    if args.desktop {
        packages.extend(DESKTOP_PACKAGES);
    }
    if args.plan {
        print_plan(&want, &packages, low.as_ref(), args);
        return Exit::Ok;
    }
    if here.is_none() {
        fail("only Linux on x86_64 or aarch64 can be set up; nothing was changed");
        return Exit::NoAnswer;
    }
    let machine = match fs::canonicalize(&args.dir).map_err(|e| format!("{}: {e}", args.dir.display())).and_then(Machine::new) {
        Ok(machine) => machine,
        Err(e) => {
            fail(&format!("{e}; nothing was changed"));
            return Exit::NoAnswer;
        }
    };

    let mut failed: Vec<String> = Vec::new();
    let mut step = |name: &str, work: &mut dyn FnMut() -> Result<(), String>| {
        println!("== {name}");
        if let Err(e) = work() {
            eprintln!("repo-upkeep: setup-machine: {name} failed: {e}");
            failed.push(name.to_string());
        }
    };
    step("system packages", &mut || machine.system_packages(&packages));
    step(&format!("rust {}", want.channel), &mut || machine.rust(&want.channel));
    for (a, sum) in &want.archives {
        step(&a.tool, &mut || machine.unpack(a, sum));
    }
    if !want.crates.is_empty() {
        step("cargo tools", &mut || machine.cargo_tools(&want.crates));
    }
    let mut env = Vec::new();
    if let Some(low) = &low {
        step("low-disk mode", &mut || machine.low_disk(low, &mut env));
    }
    if !args.no_warm {
        step("warm caches", &mut || machine.warm(low.as_ref(), &env, args.test_features.as_deref()));
    }

    println!();
    if !want.left_out.is_empty() {
        println!("pinned, but not installed by this command: {}", want.left_out.join(", "));
    }
    if failed.is_empty() {
        println!("done. A shell started before this needs {} on its PATH.", machine.bin().display());
        return Exit::Ok;
    }
    fail(&format!("failed: {}. The other steps were done; run it again to retry, it skips what is in place", failed.join(", ")));
    Exit::ApplyFailed
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "94559b3b528995a49452f9f2404cec74f2efd7d06e0a000a8cd214b02c3666eb";

    fn tools(text: &str) -> Vec<Tool> {
        parse_tools(text).unwrap()
    }

    #[test]
    fn reads_tools_with_and_without_a_crate() {
        let got = tools("# a comment\n\ncargo-deny 0.22.2\ntypos  1.53.0   typos-cli\nbun 1.4.5 -\n");
        let of = |name: &str, version: &str, krate: Option<&str>| Tool {
            name: name.to_string(),
            version: version.to_string(),
            krate: krate.map(str::to_string),
        };
        assert_eq!(
            got,
            [of("cargo-deny", "0.22.2", Some("cargo-deny")), of("typos", "1.53.0", Some("typos-cli")), of("bun", "1.4.5", None)]
        );
    }

    #[test]
    fn every_broken_line_of_tools_is_reported() {
        let errors = parse_tools("bun\nbun 1 -\nbun 2 -\n../x 1\na 1 --root\na 1 b c\n").unwrap_err();
        let starts: Vec<&str> = errors.iter().map(|e| e.split(':').next().unwrap()).collect();
        assert_eq!(starts, ["line 1", "line 3", "line 4", "line 5", "line 6"], "{errors:?}");
        assert!(parse_tools("# nothing\n").is_err());
    }

    #[test]
    fn reads_the_channel() {
        assert_eq!(parse_channel("[toolchain]\n# channel = \"no\"\nchannel = \"1.100.1\" # why\n").unwrap(), "1.100.1");
        assert!(parse_channel("[toolchain]\npath = \"x\"\n").is_err());
        assert!(parse_channel("channel = \"--help\"\n").is_err());
    }

    #[test]
    fn archives_are_named_as_their_releases_name_them() {
        let of = |tool, v, arch| {
            let a = archive(tool, v, arch).unwrap();
            (a.url.rsplit('/').next().unwrap().to_string(), a.name, a.member)
        };
        let s = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
        assert_eq!(of("bun", "1.4.5", Arch::X86_64), s("bun-linux-x64.zip", "bun-1.4.5-linux-x64.zip", "bun-linux-x64/bun"));
        assert_eq!(of("bun", "1.4.5", Arch::Aarch64), s("bun-linux-aarch64.zip", "bun-1.4.5-linux-aarch64.zip", "bun-linux-aarch64/bun"));
        let file = "actionlint_1.7.12_linux_arm64.tar.gz";
        assert_eq!(of("actionlint", "1.7.12", Arch::Aarch64), s(file, file, "actionlint"));
        assert_eq!(
            of("cargo-binstall", "1.30.0", Arch::Aarch64),
            s("cargo-binstall-aarch64-unknown-linux-musl.tgz", "cargo-binstall-1.30.0-aarch64-unknown-linux-musl.tgz", "cargo-binstall")
        );
        let file = "shellcheck-v0.11.0.linux.x86_64.tar.xz";
        assert_eq!(of("shellcheck", "0.11.0", Arch::X86_64), s(file, file, "shellcheck-v0.11.0/shellcheck"));
        assert_eq!(archive("tla2tools", "1.7.4", Arch::X86_64), None);
    }

    #[test]
    fn reads_the_version_each_tool_prints() {
        assert_eq!(printed_version("ShellCheck - shell script analysis tool\nversion: 0.11.0\nlicense: GPL\n"), "0.11.0");
        assert_eq!(printed_version("1.7.12\ninstalled by downloading from release page\n"), "1.7.12");
        assert_eq!(printed_version(""), "");
    }

    #[test]
    fn a_pin_that_cannot_be_installed_is_an_error_before_anything_changes() {
        let pins = tools("cargo-nextest 0.9.152\nshellcheck 0.11.0 -\nkani-verifier 0.68.0 -\n");
        let errors = wanted(&pins, "1.100.1".to_string(), "", Arch::X86_64, true).unwrap_err();
        assert_eq!(errors.len(), 2, "{errors:?}");
        let pins = tools("cargo-binstall 1.30.0\ncargo-deny 0.22.2\nkani-verifier 0.68.0 -\n");
        let sums = format!("{HEX}  cargo-binstall-1.30.0-x86_64-unknown-linux-musl.tgz\n");
        assert!(wanted(&pins, String::new(), &sums, Arch::X86_64, true).is_err(), "nothing to build the tests with");
        assert!(wanted(&pins, String::new(), &sums, Arch::Aarch64, false).is_err(), "a sum for the other machine only");
        let want = wanted(&pins, String::new(), &sums, Arch::X86_64, false).unwrap();
        assert_eq!((want.crates, want.left_out), (vec!["cargo-deny@0.22.2".to_string()], vec!["kani-verifier 0.68.0".to_string()]));
    }

    #[test]
    fn low_disk_settings_are_read_not_run() {
        let got = parse_exports("export ERK_LOW_DISK=1\nexport CARGO_BUILD_JOBS=2\n").unwrap();
        assert_eq!(got[0], ("ERK_LOW_DISK".to_string(), "1".to_string()));
        assert!(parse_exports("export A=$(id)\n").is_err());
        assert!(parse_exports("rm -rf x\n").is_err());
    }

    #[test]
    fn low_disk_settings_count_only_in_their_own_table() {
        let settings = "[build]\njobs = 2\n[profile.dev]\ndebug = 0\n";
        assert!(has_settings("[profile.dev]\nopt-level = 1\n  debug = 0\n\n[build]\njobs = 2\n", settings));
        assert!(!has_settings("[build]\njobs = 2\n[profile.dev]\nopt-level = 1\n[profile.release]\ndebug = 0\n", settings));
        assert!(!has_settings("jobs = 2\n[build]\n[profile.dev]\ndebug = 0\n", settings), "above the first table");
    }

    #[test]
    fn a_profile_gets_the_line_once_and_on_its_own() {
        assert_eq!(profile_addition("", "export A=1").as_deref(), Some("export A=1\n"));
        assert_eq!(profile_addition("x", "export A=1").as_deref(), Some("\nexport A=1\n"));
        assert_eq!(profile_addition("x\nexport A=1\ny", "export A=1"), None);
    }
}
