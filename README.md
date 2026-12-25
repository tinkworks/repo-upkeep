# repo-upkeep

Keeps a repository and the machines it runs on in shape: template updates, labels, worktrees, machine setup.

**Status:** `labels`, `template status`, `setup-machine` and `worktree` work. Everything else is planned in [AGENTS.md](AGENTS.md); without a
subcommand the command exits with 2 and says nothing was done.

## What it will answer

Repositories made from one template share scripts, and the copies drift apart. repo-upkeep will be one released tool
that does what those scripts do:

- take the template's newer changes, and say which ones a repository hasn't taken;
- create or update a repository's labels from a file (`labels`, built);
- set up a fresh Linux machine to build and test (`setup-machine`, built);
- make one working folder per branch, each with its own build output (`worktree`, built);
- lint for another platform from any machine.

It looks after a repository and the machines it runs on. Deciding what CI runs is ci-verdict's work, checking written
rules is repo-rules', and running tests is one-unit's.

## Build

```bash
cargo build --release
```

## Labels

```bash
repo-upkeep labels [--repo OWNER/NAME] [--file .github/labels.tsv] [--apply | --strict]
repo-upkeep labels [--repo OWNER/NAME] --export > .github/labels.tsv
```

Compares the file (name, color, description and, if it had others, its earlier names per line, separated by tabs) with the labels of a GitHub repository.
Without `--apply` it only prints what it would create, rename or change. It never deletes a label, and renames one only from an earlier name in the file: one that is only
on GitHub is listed, and a name that differs only in case counts as the same label. The repository is shown before
anything is changed; without `--repo` it is the `origin` remote, which must be on github.com (https or ssh, any port; for ssh and git a user part
may hold only letters, digits, `.`, `_`, `-` and an optional `:password`; any other host is refused). Lines starting with `#` are comments. A label whose name starts with `#` or `"`
is written in double quotes, `"` inside doubled (`"#1 priority"`); a `#` line that looks like a label (a color in its
second field) is an error, not a comment.

`--strict` also counts a label that is only on GitHub as a difference (exit code 1), for a check that the file lists every
label. It changes nothing and can't be used with `--apply`.

`--export` prints GitHub's labels as a new file, sorted by name, and compares nothing: it is how a repository gets its
first `labels.tsv`. Only the file goes to stdout. A label the file can't hold (a name with a character that does not show, a
control character in a description) is an error with exit code 3, as is a repository without labels, and nothing is printed.

In this repository `.github/workflows/labels.yml` keeps the two the same. It checks with `--strict`, reading only, every day
and on a pull request that changes the file. There a difference is a warning, since the file is applied after the merge; the
daily check fails. `--apply` runs only on `main`: when the file changes there, or by hand. It never runs from a pull request.

To rename a label, change its name in the file and write the old one in the fourth field, `aliases`:

```text
type:bug	d73a4a	Something isn't working	bug, defect
```

If GitHub has no `type:bug` but has `bug`, that label is renamed, so every issue that has it keeps it, and it gets the
line's color and description in the same request. The plan shows it as `rename "bug" -> "type:bug"`. Earlier names are
separated by commas; one with a comma in it, or that starts with `"`, is written in double quotes, `"` inside doubled. The
description may be empty, but its tab must be there. If GitHub has more than one of the earlier names, the first in the
line is renamed. A label is never renamed to a name that GitHub already has: the old label is then left as it is and a
note says so, as its issues must be moved by hand. A note alone doesn't change the exit code. An alias that is also a label in the file, or an alias of two labels, is
an error. An alias can stay in the file: once no label has that name, it does nothing.

The file is checked first: a broken line, a wrong color, a name twice or no label at all is an error before GitHub is
asked anything. So is a byte-order mark at the start of the file, and a name with a character that does not show, since
GitHub would take it as a second label that looks like the first. A character does not show if it is a control
character, white space other than the ordinary space (U+00A0 NO-BREAK SPACE, U+3000 IDEOGRAPHIC SPACE and the
others in Unicode's `White_Space`), or in Unicode's `Default_Ignorable_Code_Point` (U+200B ZERO WIDTH SPACE, direction
marks, U+00AD SOFT HYPHEN, U+FEFF, variation selectors, tag characters and the rest), as of Unicode 18.0. Emoji still
work: U+FE0F after an emoji (`⚠️`) or in a keycap (`1️⃣`), and U+200D between two emoji (`👩‍💻`, `🏳️‍🌈`, `🧑🏽‍🚀`),
are part of what is shown. A flag of a region such as England is refused, as its tag characters do not show. So is a word that needs U+200C or U+200D, as some in Persian and
Sinhala do. The same
rule decides what is printed escaped as `\u{..}`. All pages of labels are read (one with fewer than 100 is the last), and a failed read is an error, never "no difference". After `--apply` the
labels are read again and what GitHub now has is printed; a failure halfway says what was done, what failed and what
was not tried.

A label can appear or go between the read and the write (Dependabot creates `dependencies` when it opens its first pull
request, and two runs can overlap). A create that GitHub refuses because the name is taken (a 422 whose one error is
`already_exists` on `name`, as `gh label create --force` reads it) reads that label by name, which GitHub matches in
any letter case, and changes it if it differs, keeping GitHub's name. A change that gets 404 creates the label with the
file's name, and so does a rename that gets 404, which also takes a label of the new name if there is one by now (another
run may have renamed it). A rename refused because the new name is taken changes the label of that name and leaves the old one. GitHub also answers 404 when the token may not write labels, and then the create fails too and the run stops. Each repair is tried once for a label: if it fails too, the run stops, so two runs that undo each other
cannot loop. A 422 for any other reason stops the run. The summary names the labels handled this way.

A rate limit (a 429, or a 403 with `retry-after` or `x-ratelimit-remaining: 0`) on a read or a write is waited out and
the same request is sent again, as [GitHub asks](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api#exceeding-the-rate-limit):
the wait is `retry-after` seconds, else until `x-ratelimit-reset` (one second more), else one minute, doubled on each
further try; a write waits at least one second, as below. A refused request changed nothing, so sending it again is safe. A request is sent at most 4 times, and one
wait is at most 300 seconds: a longer wait stops the run at once, without waiting. Every rate-limit wait is printed. Any other 403
stops at once.

`--apply` pauses one second between two writes (a create, a rename or a change, also one GitHub refuses), as GitHub's
[best practices](https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api#pause-between-mutative-requests)
ask of an integration that makes many: there is no pause before the first write or after the last, and reads are never
paused. This costs about a second per label written: n writes take n - 1 seconds of pauses, on top of the time GitHub
takes to answer, and a label repaired after a race takes two writes. Before writing more than one label the run prints
about how long the pauses take. A write sent again after a rate limit is not paused a second time: the wait spaces it, and is
made at least one second. The pause is a full second whatever came between the two writes, and holds across the whole run, whichever
repository each write goes to.

GitHub is reached by running `gh api --hostname github.com` as a child process, with `GH_HOST` and `GH_REPO` removed from
its environment, so neither can move a write; the host is printed with the repository. `gh` already holds the login, so repo-upkeep never reads,
passes on or prints a token, and no HTTP or JSON crate is added. Text that comes back is printed with control
characters escaped.

## Template status

```bash
repo-upkeep template status [--template URL] [--dir PATH] [--entries]
```

Says which files a tool made from the template ([tinkworks/rust-build](https://github.com/tinkworks/rust-build), with
its new-tool skill) no longer has in the template's current form, one line per difference, and changes nothing. A line starts
with what is wrong:

| Word | Means |
| --- | --- |
| `missing` | The template has the file; this repository doesn't |
| `behind` | The file is an older version of the template's: the template changed it, and this repository hasn't taken it |
| `changed` | This repository changed its copy; the template hasn't changed it since the copy was made |
| `both` | This repository changed its copy, and the template changed it too |
| `differs` | This repository changed its copy; whether the template changed it too is not recorded. Also: a file filled in with a value the template doesn't pin, a file that can or can't be run where the template's is the other way, no pins, or a pin without the sums of its archives |
| `older` | A tool or the Rust version is pinned at an older version than the template's, in `ci/tools.txt` or in a filled-in file |
| `left-over` | A file the template's tools no longer have (`scripts/bump-scope.py`, `scripts/ci-result.sh`) |

The files are the ones the template's `scaffold.py` and `releases.py` give a tool: those it keeps as they are
(`.shellcheckrc`, `CLAUDE.md`, `LICENSE-FSL.md`, `rust-toolchain.toml`, `rustfmt.toml`, `scripts/pinned-binary.sh`),
those it fills in from the skill's `files/`, and the release files when the repository has any of them. The skill's
`AGENTS.md`, `README.md`, `Cargo.toml`, `src/` and `tests/` are where a tool starts, so they are not compared. The pins
in `ci/tools.txt` and `ci/tools.sha256` are compared by tool and version, for the tools the repository pins; there must
be at least one, each with the sums of its archives, as `releases.py pinned` copies them.

In a filled-in file, each `{{...}}` matches only what `scaffold.py` fills it with:

| Placeholder | Matches | Then compared with the template's |
| --- | --- | --- |
| `action:NAME` | `NAME@`, 40 lowercase hex digits, ` # ` and a version, with or without `v` | no: Dependabot raises action pins in each tool |
| `tool:NAME` | `NAME@` and a version | the version, against `ci/tools.txt` |
| `version:NAME` | a version | against `ci/tools.txt` |
| `msrv` | a version | against `workspace.package.rust-version` in `Cargo.toml` |
| `actionlint-sha256` | 64 lowercase hex digits | against `ci/tools.sha256`, for the actionlint version the same file uses |
| `repo`, `bin`, `about` | any text on the line | no |

Any other placeholder matches nothing. A value the template has nothing to compare with is named in a `note:` line.
Line endings are the checkout's, so CRLF reads as LF. Whether a file can be run is compared on Unix.

Each file is matched against every version the template has had, so `behind` needs no record. Telling `changed` from
`both` needs the template commit the copy was made from: `scaffold.py` names it in the first commit,
`Scaffold from owner/name@<commit>`, where words may follow the commit after a comma or white space. A shallow clone has no first commit, and says so.

The template is cloned without file contents (`--filter=blob:none`) into a folder under `TMPDIR`, and the files
compared are fetched in one request; the folder is removed afterwards. The repository's working tree is read, and git
is run there only to read (`GIT_OPTIONAL_LOCKS=0`). A whole copy of the template, made with `init.py` and recording
`.template.toml`, is refused: the template's `scripts/template/update.sh` answers for it.

### Intended differences

A repository lists the differences it means to keep in `.github/template-differences.txt`, one per line, with a reason:

```text
# file: difference: reason
rust-toolchain.toml: content 57ef39fe93d7c441, template 0f18d26495c7ffcd: Others link this library: it stays on Rust 1.99
clippy.toml: msrv 1.99, template 1.100: Others link this library: it stays on Rust 1.99
```

A listed difference is still shown, with `; intended:` and its reason at the end of its line. With every difference
listed the exit code is 0. `--entries` prints, after the report, the line for each difference not listed yet. Write the
reason after its last colon: a line without a reason is an error, so the output can't be taken over as it is. An empty
line, or one that starts with `#`, is skipped.

An entry holds for one difference as it is now, on both sides, and stops holding when either side moves:

- `content` is the file, by the start of its hash (git's, of its text with LF line endings). The commit and version of
  a pinned action in a `uses:` line are left out, so Dependabot's updates don't end an entry. The template's side is its
  file with the versions it pins now filled in: when the template raises a tool that the file names, the entry ends.
- A tool or `msrv` is the version here and the version the template pins. `executable` is whether the file can be run:
  an entry for a file's `content` doesn't cover it.

An entry that matches no difference is an error. If the difference is still there in another form, the message says which
side moved, the difference is reported as not listed, and the exit code is 1. If every difference that is left is listed,
it is 3. The sums of a tool pinned at another version than the template's are only checked to be there, listed or not.

## Setup machine

```bash
repo-upkeep setup-machine [--dir PATH] [--plan] [--no-warm] [--desktop] [--test-features FEATURES] [--low-disk-prefix PREFIX]
```

Takes a fresh Linux machine (a cloud agent's VM, a container; x86_64 or aarch64) to the versions the repository in
`--dir` pins, then builds its code and tests once so that the first `cargo t` doesn't start cold. In order:

1. System packages with `apt-get`, through `sudo` when not root: a C compiler, `pkg-config`, `git`, `curl`, `xz`,
   `unzip` and `python3`, which the template's tests run. `--desktop` adds what a Rune
   desktop app links to. On another distribution this step fails and names the packages that are missing.
2. `rustup` if there is none, and the channel in `rust-toolchain.toml` with clippy, rustfmt and llvm-tools.
3. The tools in `ci/tools.txt`. cargo-binstall, shellcheck, actionlint and bun, each if pinned, come from their
   releases and must have the SHA-256 in `ci/tools.sha256`. Any other tool goes through `cargo binstall`, unless its
   third column is `-`: those are named, not installed. Everything goes in `$CARGO_HOME/bin`.
4. Low-disk mode, if the repository has a command for it (`scripts/ci/ci-setup.sh host` with ci-setup pinned, else
   `scripts/low-disk.sh`) and that says this machine needs it: the variable goes in `~/.profile` and `~/.bashrc`, and the
   settings in `$CARGO_HOME/config.toml`. A config somebody else wrote is left alone, and the step fails with the lines to
   add. `--low-disk-prefix ERK_` is for a repository whose variables start with `ERK_`, not with ci-setup's `RB_`.
5. `cargo fetch`, `cargo check --all-targets` and `cargo nextest run --no-run`, with `--test-features` for the last one.
   `--no-warm` leaves this step out.

The three files are read first: a broken line, or a tool without its SHA-256, is an error before anything is changed.
After that a step that fails doesn't stop the next one, and the exit code is 5 with the failed steps named. A setup hook
that must go on regardless adds `|| true`. Running it again skips what is in place. `--plan` prints the versions, on any
system, and runs nothing.

## Worktrees

```bash
repo-upkeep worktree add <branch> [--base REV] [--root DIR]
repo-upkeep worktree add <branch> --reuse <old-branch> [--base REV]
repo-upkeep worktree remove <branch>
```

`add` makes the new branch and a folder for it, `<main checkout>.worktrees/<branch>`, so each branch builds into its own
`target/`. `--root` puts the folder somewhere else. The branch starts from `origin/main`, or from `--base`; a base
`origin/NAME` is fetched first, and a failed fetch is an error. `--base HEAD` is the commit of the folder the command
runs in. The branch doesn't track its base. A branch or a folder that exists already is refused, and so is a folder
inside another linked worktree. If `CARGO_TARGET_DIR` is set to one place for all, `add` warns that the builds are not
apart.

`--reuse` switches the folder of a finished branch to the new one instead, so the next build is warm. The folder keeps
its path, and the old branch is kept.

`remove` removes the folder that has the branch checked out, whatever the folder is called, with its build output. The
branch and its commits are kept. Files that git ignores go with the folder, a `.env` too.

`--reuse` and `remove` refuse a folder with uncommitted changes or untracked files, and the main checkout; `remove` also
refuses a locked one. Nothing is forced. Both name the branch, where `scripts/worktree.sh --reuse` named the folder.

## Exit codes

| Code | Means |
| --- | --- |
| 0 | Done, or nothing to do: the labels match (also after `--apply`, once read again), or `--export` printed them; for `setup-machine`, every step passed, or `--plan` was printed; for `template status`, no difference, or every one is listed as intended; for `worktree`, the folder is made or removed |
| 1 | `labels` or `template status` found differences and changed nothing (with `labels --strict`, also a label that is only on GitHub); for `template status`, at least one is not listed as intended |
| 2 | No answer: no subcommand, or a wrong command line; for `setup-machine`, not Linux on x86_64 or aarch64, or no `HOME`; for `worktree add`, a name that can't be a branch |
| 3 | An input file is missing, unreadable, empty or broken; for `labels --export`, GitHub has no label, or one the file can't hold; for `template status`, the folder is not in a git repository, nothing in it came from the template, it is a whole copy (`.template.toml`), the template has no new-tool skill, or every difference is listed but an entry of the list matches none; for `worktree`, not in a git repository, no folder has the branch, its folder has lost its `.git` file, or the base is no commit |
| 4 | GitHub or the template could not be read (no network, no such repository, still rate-limited), `gh` or `git` could not be run, or the repository is not named; for `worktree add`, the base could not be fetched |
| 5 | `labels --apply` failed partway, also when still rate-limited; the message lists what was done. A step of `setup-machine` failed; the message names it. For `worktree`, git failed while making, switching or removing the folder; the message says if a new branch was left behind |
| 6 | `labels --apply` made its changes and GitHub still differs when read again |
| 7 | `worktree` refused and changed nothing: the branch or the folder exists, the folder would be inside another worktree, has uncommitted changes or is locked, or it is the main checkout |

## License

[FSL-1.1-ALv2](LICENSE-FSL.md)
