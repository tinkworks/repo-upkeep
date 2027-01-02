# repo-upkeep

Keeps a repository and the machines it runs on in shape: template updates, labels, worktrees, machine setup.

## Rules

- Work on a branch and open a pull request. Never push to `main`.
- A check answers in under a second. Work grows with the change or the named target, never with the
  size of the repository.
- Never report success for work that didn't happen: no match, no input or an unreadable file is an
  error with its own exit code.
- A new dependency needs a reason: `default-features = false`, only the features used, one version
  of every crate (`deny.toml`).
- No `unsafe`.
- Unit tests live in the module. `tests/cli.rs` runs the built binary. Tests write only under
  `CARGO_TARGET_TMPDIR`. In `tests/cli.rs`, `command` and `repo_upkeep` start every program: they keep git from
  climbing into a checkout around `target/`.
- A number in the README names the machine, the date and the command that reproduces it.

## Validate

```bash
cargo fmt --check && cargo lint && cargo t
```

CI also runs `cargo deny`, repo-rules (`repo-rules.toml`), lock-rules, `cargo shear`, actionlint, zizmor,
shellcheck, typos and nagz (on pull requests, for what the change adds). `ci` is the one check to require. `ci/tools.txt` and
`ci/tools.sha256` pin repo-rules, lock-rules, nagz and release-plan, released binaries that
`scripts/pinned-binary.sh` downloads and checks; they are copied from the template, so a bump is made there and
copied out, never here.

## Main is red

The run summary lists the merges it covers. Run the failed test alone at a commit in that range
until you find the one that broke it, then fix forward:

```bash
gh workflow run ci.yml -f job=rust -f ref=<full sha> -f test='test(=name)'
```

## Map

- `src/main.rs`: the command line and the exit codes (the README table lists them). It must never exit with 0
  without having done something.
- `src/labels.rs`: `labels`: reads `.github/labels.tsv`, plans, applies, reads again. `--export` prints GitHub's labels as that file.
- `.github/workflows/labels.yml`: compares this repository's labels with the file, and applies it, only on `main`.
- `src/unicode.rs`: which characters do not show (Unicode 18.0 data): what `show` escapes and a label name may not
  hold. A newer Unicode version is copied in from its `PropList.txt`, `DerivedCoreProperties.txt` and `emoji-data.txt`.
- `src/github.rs`: the only place that talks to the GitHub API, by running `gh api --include` as a child; it pauses
  one second between writes and waits out a rate limit, its waits going through a sleeper that tests replace. A debug
  build given `REPO_UPKEEP_TEST_WAITS` (a file) writes the waits there instead of waiting; `tests/cli.rs` uses it.
- `src/machine.rs`: `setup-machine`: reads the pins, then installs step by step, running the system's own tools as children.
- `src/template.rs`: `template status`: which files the template's `scaffold.py` and `releases.py` give a tool, and how
  each is compared. Mirrors those scripts; a change there is copied here.
- `src/intended.rs`: the list of intended differences (`.github/template-differences.txt`): reads it, and says why an
  entry no longer holds. An entry must not depend on `State`: a shallow clone, as in CI, can't tell `changed` from `both`.
- `src/worktree.rs`: `worktree add` and `remove`: finds a folder by its branch, never forces, never resets or deletes a
  branch. The one place that writes to the repository through `git`.
- `src/git.rs`: runs `git`: reads the repository (never writes it), and clones the template without file contents
  into a scratch folder that is removed afterwards.
- `tests/cli.rs`: runs the built binary.
- `mek/pull-request.js`: what [mek](https://github.com/tinkworks/mek) checks on a pull request, beside `ci.yml`.

## Next

The scripts it replaces are listed in tinkworks/rust-build#309, and the order of the whole move is in
tinkworks/rust-build#310. One subcommand at a time, smallest first:

1. `labels`: built (`src/labels.rs`, `src/github.rs`). Left: take `scripts/repo/labels.sh` out of the template, and
   give each copy an issue or a pull request (item 6).
2. `worktree`: one folder per branch. Built (`src/worktree.rs`). Left: a release the copies can use, then an issue or a
   pull request for each copy of `scripts/worktree.sh` (item 6).
3. `template`: `status`, then `update`. Tested on a repository that has drifted. `status` is built for tools made by
   the new-tool skill (`src/template.rs`, `src/git.rs`). Left: whole copies that record `.template.toml`, `--json`,
   then `update`.
4. `setup-machine`: built (`src/machine.rs`). Left: a release that a fresh machine can download, then switch each copy of
   `cloud-env-setup.sh` (item 6).
5. `cross-lint`, with its stand-in C compiler.
6. Each subcommand is done when the script is gone from the template and every copy has an issue or a pull request.

Undecided: whether the runner VM scripts and the benchmark and profiling scripts belong here.
