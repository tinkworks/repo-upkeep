# repo-upkeep

Keeps a repository and the machines it runs on in shape: template updates, labels, worktrees, machine setup.

**Status:** `labels` works. Everything else is planned in [AGENTS.md](AGENTS.md); without a subcommand the command
exits with 2 and says nothing was done.

## What it will answer

Repositories made from one template share scripts, and the copies drift apart. repo-upkeep will be one released tool
that does what those scripts do:

- take the template's newer changes, and say which ones a repository hasn't taken;
- create or update a repository's labels from a file (`labels`, built);
- set up a fresh Linux machine to build and test;
- make one working folder per branch, each with its own build output;
- lint for another platform from any machine.

It looks after a repository and the machines it runs on. Deciding what CI runs is ci-verdict's work, checking written
rules is repo-rules', and running tests is one-unit's.

## Build

```bash
cargo build --release
```

## Labels

```bash
repo-upkeep labels [--repo OWNER/NAME] [--file .github/labels.tsv] [--apply]
```

Compares the file (name, color and description per line, separated by tabs) with the labels of a GitHub repository.
Without `--apply` it only prints what it would create or change. It never deletes or renames a label: one that is only
on GitHub is listed, and a name that differs only in case counts as the same label. The repository is shown before
anything is changed; without `--repo` it is the `origin` remote, which must be on github.com (https or ssh, any port; for ssh and git a user part
may hold only letters, digits, `.`, `_`, `-` and an optional `:password`; any other host is refused). Lines starting with `#` are comments. A label whose name starts with `#` or `"`
is written in double quotes, `"` inside doubled (`"#1 priority"`); a `#` line that looks like a label (a color in its
second field) is an error, not a comment.

The file is checked first: a broken line, a wrong color, a name twice or no label at all is an error before GitHub is
asked anything. All pages of labels are read, and a failed read is an error, never "no difference". After `--apply` the
labels are read again and what GitHub now has is printed; a failure halfway says what was done, what failed and what
was not tried.

GitHub is reached by running `gh api --hostname github.com` as a child process, with `GH_HOST` and `GH_REPO` removed from
its environment, so neither can move a write; the host is printed with the repository. `gh` already holds the login, so repo-upkeep never reads,
passes on or prints a token, and no HTTP or JSON crate is added. Text that comes back is printed with control
characters escaped.

## Exit codes

| Code | Means |
| --- | --- |
| 0 | Done, or nothing to do: the labels match (also after `--apply`, once read again) |
| 1 | `labels` found differences and changed nothing |
| 2 | No answer: no subcommand, or a wrong command line |
| 3 | An input file is missing, unreadable, empty or broken |
| 4 | GitHub could not be read, `gh` could not be run, or the repository is not named |
| 5 | `labels --apply` failed partway; the message lists what was done |
| 6 | `labels --apply` made its changes and GitHub still differs when read again |

## License

[FSL-1.1-ALv2](LICENSE-FSL.md)
