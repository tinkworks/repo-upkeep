# repo-upkeep

Keeps a repository and the machines it runs on in shape: template updates, labels, worktrees, machine setup.

**Status:** nothing works yet. The command exits with 2 and says so. The plan is in [AGENTS.md](AGENTS.md).

## What it will answer

Repositories made from one template share scripts, and the copies drift apart. repo-upkeep will be one released tool
that does what those scripts do:

- take the template's newer changes, and say which ones a repository hasn't taken;
- create or update a repository's labels from a file;
- set up a fresh Linux machine to build and test;
- make one working folder per branch, each with its own build output;
- lint for another platform from any machine.

It looks after a repository and the machines it runs on. Deciding what CI runs is ci-verdict's work, checking written
rules is repo-rules', and running tests is one-unit's.

## Build

```bash
cargo build --release
```

## Exit codes

| Code | Means |
| --- | --- |
| 2 | No answer. Today, always, except for `--help` and `--version` |

## License

[FSL-1.1-ALv2](LICENSE-FSL.md)
