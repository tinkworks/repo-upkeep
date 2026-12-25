//! Runs the built binary the way CI does.

use std::fs;
use std::path::Path;
use std::process::Command;

/// Where every test here starts a program. `target/` may sit inside a checkout (CI's does) or outside any
/// (`CARGO_TARGET_DIR`): git, run by the test or by what it starts, must not climb out of the scratch folders into it.
fn command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.env("GIT_CEILING_DIRECTORIES", env!("CARGO_TARGET_TMPDIR"));
    cmd
}

/// The built binary.
fn repo_upkeep() -> Command {
    command(env!("CARGO_BIN_EXE_repo-upkeep"))
}

#[test]
fn git_does_not_climb_out_of_a_scratch_folder() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ceiling");
    fs::create_dir_all(&dir).expect("mkdir");
    let out = command("git").args(["rev-parse", "--show-toplevel"]).current_dir(&dir).output().expect("git");
    assert!(!out.status.success(), "found {}", String::from_utf8_lossy(&out.stdout));
}

/// With `target/` outside a checkout, a test that forgets the ceiling passes here and fails in CI: this fails in both.
#[test]
fn every_program_is_started_through_command() {
    let starts = concat!("Command::", "new(");
    let lines: Vec<_> = include_str!("cli.rs").lines().filter(|l| l.contains(starts)).map(str::trim).collect();
    assert_eq!(lines, [format!("let mut cmd = {starts}program);")], "use crate::command or crate::repo_upkeep");
}

#[test]
fn prints_its_version() {
    let out = repo_upkeep().arg("--version").output().expect("run repo-upkeep");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), concat!("repo-upkeep ", env!("CARGO_PKG_VERSION")));
}

#[test]
fn doing_nothing_is_not_a_pass() {
    let out = repo_upkeep().output().expect("run repo-upkeep");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("nothing was done"));
}

/// `labels` against a fake `gh` that serves pages from files and logs what it is asked to change.
mod labels {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Output;

    /// Answers as `gh api --include` does: a status line and headers, then the body. Serves `page-N` as `gh --jq` would
    /// print it (`after-page-N`, if there is one, on every read of page N after the first), fails a read of page N if
    /// `read-fail-N` exists, and serves a read of one label from `label-NAME`, or 404 without it. Fails any write whose
    /// arguments contain the text of `fail-on` with 403; of `exists-on` with GitHub's 422 for a taken name; of
    /// `gone-on` with 404; of `invalid-on` with a 422 for a bad color. A call whose arguments contain the text of
    /// `limit-on` is refused `limit-times` times (default once) with the status in `limit-status` and the headers in
    /// `limit-headers`. A refused write is not recorded in `writes`. The binary adds its waits to `log` as `wait N ms`
    /// lines instead of waiting (`REPO_UPKEEP_TEST_WAITS`, which a debug build reads), between the calls it makes.
    const FAKE_GH: &str = r#"#!/bin/sh
PATH=/usr/bin:/bin
dir=$FAKE_DIR
echo "$*" >> "$dir/log"
echo "GH_HOST=${GH_HOST-unset} GH_REPO=${GH_REPO-unset}" >> "$dir/env"
status() { printf 'HTTP/2.0 %s\nContent-Type: application/json; charset=utf-8\r\n' "$1"; }
if [ -f "$dir/limit-on" ]; then
  case "$*" in *"$(cat "$dir/limit-on")"*)
    count=$(cat "$dir/limit-count" 2>/dev/null || echo 0)
    if [ "$count" -lt "$(cat "$dir/limit-times" 2>/dev/null || echo 1)" ]; then
      echo $((count + 1)) > "$dir/limit-count"
      status "$(cat "$dir/limit-status")"
      while IFS= read -r h; do printf '%s\r\n' "$h"; done < "$dir/limit-headers"
      printf '\r\n{"message":"You have exceeded a secondary rate limit."}'
      echo "gh: You have exceeded a secondary rate limit. (HTTP $(cut -d' ' -f1 "$dir/limit-status"))" >&2
      exit 1
    fi ;;
  esac
fi
n=
for a in "$@"; do
  case $a in *'&page='*) n=${a##*&page=} ;; esac
done
if [ -n "$n" ]; then
  if [ -f "$dir/read-fail-$n" ]; then status '403 Forbidden'; printf '\r\n'; cat "$dir/read-fail-$n" >&2; exit 1; fi
  status '200 OK'; printf '\r\n'
  if [ -f "$dir/read-$n" ] && [ -f "$dir/after-page-$n" ]; then cat "$dir/after-page-$n"; exit 0; fi
  touch "$dir/read-$n"
  if [ -f "$dir/page-$n" ]; then cat "$dir/page-$n"; fi
  exit 0
fi
case " $* " in *' --method '*) ;; *)
  name=
  for a in "$@"; do
    case $a in repos/*/labels/*) name=${a##*/} ;; esac
  done
  if [ -f "$dir/label-$name" ]; then status '200 OK'; printf '\r\n'; cat "$dir/label-$name"; exit 0; fi
  status '404 Not Found'; printf '\r\n{"message":"Not Found","status":"404"}'; echo "gh: Not Found (HTTP 404)" >&2; exit 1 ;;
esac
refuse() {
  [ -f "$dir/$1" ] || return 0
  case "$5" in *"$(cat "$dir/$1")"*) status "$2"; printf '\r\n%s' "$3"; echo "gh: $4" >&2; exit 1 ;; esac
}
refuse fail-on '403 Forbidden' '{"message":"Forbidden"}' 'Forbidden (HTTP 403)' "$*"
refuse exists-on '422 Unprocessable Entity' \
  '{"message":"Validation Failed","errors":[{"resource":"Label","code":"already_exists","field":"name"}],"status":"422"}' \
  'Validation Failed (HTTP 422)' "$*"
refuse gone-on '404 Not Found' '{"message":"Not Found","status":"404"}' 'Not Found (HTTP 404)' "$*"
refuse invalid-on '422 Unprocessable Entity' \
  '{"message":"Validation Failed","errors":[{"resource":"Label","code":"invalid","field":"color"}],"status":"422"}' \
  'Validation Failed (HTTP 422)' "$*"
echo "$*" >> "$dir/writes"
status '201 Created'; printf '\r\n'
exit 0
"#;

    const FILE: &str = "# comment\nbug\td73a4a\tSomething is broken\nblocked\tb60205\tWaits\nnew-one\t111111\tNew\n";

    struct Fake {
        dir: PathBuf,
    }

    impl Fake {
        fn new(name: &str) -> Self {
            let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("labels").join(name);
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("bin")).expect("create dir");
            let gh = dir.join("bin/gh");
            fs::write(&gh, FAKE_GH).expect("write gh");
            fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).expect("chmod gh");
            fs::write(dir.join("labels.tsv"), FILE).expect("write labels.tsv");
            Self { dir }
        }

        fn set(&self, file: &str, text: &str) -> &Self {
            fs::write(self.dir.join(file), text).expect("write fixture");
            self
        }

        fn run(&self, args: &[&str]) -> Output {
            crate::repo_upkeep()
                .arg("labels")
                .args(if args.contains(&"--repo") { &[][..] } else { &["--repo", "o/r"][..] })
                .arg("--file")
                .arg(self.dir.join("labels.tsv"))
                .args(args)
                .env("PATH", self.dir.join("bin"))
                .env("FAKE_DIR", &self.dir)
                .env("REPO_UPKEEP_TEST_WAITS", self.dir.join("log"))
                .output()
                .expect("run repo-upkeep")
        }

        fn envs(&self) -> String {
            fs::read_to_string(self.dir.join("env")).unwrap_or_default()
        }

        fn log(&self) -> String {
            fs::read_to_string(self.dir.join("log")).unwrap_or_default()
        }

        fn writes(&self) -> String {
            fs::read_to_string(self.dir.join("writes")).unwrap_or_default()
        }

        /// The log in order, each call cut down to `read`, `POST <name>` or `PATCH <name>`, and each wait as `wait N ms`.
        fn timeline(&self) -> String {
            let step = |line: &str| {
                if line.starts_with("wait ") {
                    return line.to_string();
                }
                let Some(write) = line.split(" --method ").nth(1) else {
                    return "read".to_string();
                };
                let (method, rest) = write.split_once(' ').unwrap_or((write, ""));
                let name = match method {
                    "POST" => rest.split(" -f name=").nth(1).and_then(|r| r.split(' ').next()).unwrap_or(""),
                    _ => rest.split(' ').next().and_then(|e| e.rsplit('/').next()).unwrap_or(""),
                };
                format!("{method} {name}")
            };
            self.log().lines().map(step).collect::<Vec<_>>().join(", ")
        }
    }

    fn out(o: &Output) -> String {
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    fn err(o: &Output) -> String {
        String::from_utf8_lossy(&o.stderr).into_owned()
    }

    const ALL_THREE: &str = "bug\td73a4a\tSomething is broken\nblocked\tb60205\tWaits\nnew-one\t111111\tNew\n";

    #[test]
    fn every_gh_call_names_github_com_whatever_the_environment_says() {
        let f = Fake::new("host");
        f.set("page-1", "bug\td73a4a\tSomething is broken\n");
        let o = crate::repo_upkeep()
            .args(["labels", "--repo", "o/r", "--apply", "--file"])
            .arg(f.dir.join("labels.tsv"))
            .env("PATH", f.dir.join("bin"))
            .env("FAKE_DIR", &f.dir)
            .env("GH_HOST", "other.example")
            .env("GH_REPO", "x/y")
            .env("REPO_UPKEEP_TEST_WAITS", f.dir.join("waits"))
            .output()
            .expect("run");
        let stdout = out(&o);
        assert_eq!(o.status.code(), Some(6), "{stdout}{}", err(&o));
        let log = f.log();
        assert!(log.lines().count() >= 4, "{log}");
        for line in log.lines() {
            assert!(line.starts_with("api --hostname github.com --include "), "{line}");
        }
        assert!(f.writes().contains("POST"), "{}", f.writes());
        assert_eq!(fs::read_to_string(f.dir.join("waits")).unwrap_or_default(), "wait 1000 ms\n", "two creates, one pause");
        for line in f.envs().lines() {
            assert_eq!(line, "GH_HOST=unset GH_REPO=unset");
        }
        let host = stdout.find("host: github.com").expect("host printed");
        assert!(host < stdout.find("repository: o/r").expect("repository printed"), "{stdout}");
        assert!(host < stdout.find("changed:").expect("changed"), "{stdout}");
    }

    #[test]
    fn a_remote_on_another_host_is_refused_before_gh_is_asked() {
        let f = Fake::new("evil-remote");
        let work = f.dir.join("work");
        fs::create_dir_all(&work).expect("mkdir");
        let git = |args: &[&str]| assert!(crate::command("git").args(args).current_dir(&work).status().expect("git").success());
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "https://other.example/x@github.com/o/r"]);
        let o = crate::repo_upkeep()
            .args(["labels", "--file"])
            .arg(f.dir.join("labels.tsv"))
            .current_dir(&work)
            .env("PATH", format!("{}:/usr/bin:/bin", f.dir.join("bin").display()))
            .env("FAKE_DIR", &f.dir)
            .output()
            .expect("run");
        assert_eq!(o.status.code(), Some(4), "{}{}", out(&o), err(&o));
        assert_eq!(f.log(), "");
    }

    #[test]
    fn a_label_name_with_a_hash_in_the_file_reaches_github() {
        let f = Fake::new("hash");
        f.set("labels.tsv", "# c\n\"#1\"\tffffff\tx\n");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(6), "{}", err(&o));
        assert!(f.writes().contains("name=#1 "), "{}", f.writes());
    }

    #[test]
    fn a_hash_line_that_may_be_a_label_stops_before_gh_is_asked() {
        let f = Fake::new("hash-refused");
        f.set("labels.tsv", "#1\tffffff\tx\n");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(3), "{}", err(&o));
        assert!(err(&o).contains("line 1"), "{}", err(&o));
        assert_eq!(f.log(), "");
    }

    #[test]
    fn nothing_to_do() {
        let f = Fake::new("nothing");
        f.set("page-1", ALL_THREE);
        for args in [&[][..], &["--apply"][..]] {
            let o = f.run(args);
            assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
            assert!(out(&o).contains("repository: o/r"));
            assert!(out(&o).contains("no difference"));
        }
        assert_eq!(f.writes(), "");
        assert!(!f.log().contains("wait"), "{}", f.log());
    }

    #[test]
    fn shows_a_create_and_changes_nothing_without_apply() {
        let f = Fake::new("create");
        f.set("page-1", "bug\td73a4a\tSomething is broken\nblocked\tb60205\tWaits\n");
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(1), "{}", err(&o));
        assert!(out(&o).contains("create \"new-one\" color 111111 description \"New\""), "{}", out(&o));
        assert!(out(&o).contains("repository: o/r"));
        assert_eq!(f.writes(), "");
    }

    #[test]
    fn applies_a_create() {
        let f = Fake::new("apply-create");
        f.set("page-1", "bug\td73a4a\tSomething is broken\nblocked\tb60205\tWaits\n").set("after-page-1", ALL_THREE);
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        let w = f.writes();
        assert!(w.contains("--method POST repos/o/r/labels -f name=new-one -f color=111111 -f description=New"), "{w}");
        assert_eq!(w.lines().count(), 1, "only the missing label is written: {w}");
        assert_eq!(f.timeline(), "read, POST new-one, read", "one write is not paused");
        assert!(!out(&o).contains("one second apart"), "one write has no pause to announce: {}", out(&o));
        assert!(out(&o).contains("GitHub now has 3 labels"), "{}", out(&o));
    }

    #[test]
    fn applies_a_change_without_renaming() {
        let f = Fake::new("apply-change");
        f.set("page-1", "Bug\t000000\told\nblocked\tb60205\tWaits\nnew-one\t111111\tNew\n")
            .set("after-page-1", "Bug\td73a4a\tSomething is broken\nblocked\tb60205\tWaits\nnew-one\t111111\tNew\n");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        let w = f.writes();
        assert!(w.contains("--method PATCH repos/o/r/labels/Bug -f color=d73a4a -f description=Something is broken"), "{w}");
        assert!(!w.contains("new_name"), "{w}");
        assert!(out(&o).contains("note \"bug\": GitHub has it as \"Bug\""), "{}", out(&o));
    }

    #[test]
    fn create_and_change_and_a_label_only_on_github() {
        let f = Fake::new("both");
        f.set("page-1", "bug\t000000\tSomething is broken\nblocked\tb60205\tWaits\nextra\tcccccc\tq\n");
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(1));
        let s = out(&o);
        assert!(s.contains("change \"bug\": color 000000 -> d73a4a"), "{s}");
        assert!(s.contains("create \"new-one\""), "{s}");
        assert!(s.contains("only on GitHub \"extra\" (not touched)"), "{s}");
        assert!(s.contains("1 to create, 0 to rename, 1 to change, 1 already match, 1 only on GitHub"), "{s}");
        assert_eq!(f.writes(), "");
    }

    const RENAMED: &str = "type:bug\t222222\tB\tbug\nz\t333333\tC\n";

    #[test]
    fn strict_counts_a_label_only_on_github() {
        let f = Fake::new("strict");
        f.set("page-1", &format!("{ALL_THREE}extra\t000000\t\n"));
        assert_eq!(f.run(&[]).status.code(), Some(0));
        let o = f.run(&["--strict"]);
        assert_eq!(o.status.code(), Some(1), "{}{}", out(&o), err(&o));
        assert!(out(&o).contains("only on GitHub \"extra\""), "{}", out(&o));
        f.set("page-1", ALL_THREE);
        assert_eq!(f.run(&["--strict"]).status.code(), Some(0));
        assert_eq!(f.run(&["--strict", "--apply"]).status.code(), Some(2));
        assert_eq!(f.writes(), "");
    }

    #[test]
    fn an_export_is_a_file_that_matches() {
        let f = Fake::new("export");
        f.set("page-1", ALL_THREE);
        let export = || {
            crate::repo_upkeep()
                .args(["labels", "--repo", "o/r", "--export"])
                .env("PATH", f.dir.join("bin"))
                .env("FAKE_DIR", &f.dir)
                .output()
                .expect("run")
        };
        let o = export();
        assert_eq!(o.status.code(), Some(0), "{}", err(&o));
        f.set("labels.tsv", &out(&o));
        let check = f.run(&["--strict"]);
        assert_eq!(check.status.code(), Some(0), "{}{}", out(&check), err(&check));
        f.set("page-1", "");
        let o = export();
        assert_eq!((o.status.code(), out(&o).as_str()), (Some(3), ""), "{}", err(&o));
        assert_eq!(f.writes(), "");
    }

    #[test]
    fn a_rename_is_shown_and_not_made_without_apply() {
        let f = Fake::new("rename-plan");
        f.set("labels.tsv", RENAMED).set("page-1", "Bug\t000000\tB\nz\t333333\tC\n");
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(1), "{}{}", out(&o), err(&o));
        let s = out(&o);
        assert!(s.contains("rename \"Bug\" -> \"type:bug\": color 000000 -> 222222\n"), "{s}");
        assert!(s.contains("0 to create, 1 to rename, 0 to change, 1 already match, 0 only on GitHub"), "{s}");
        assert_eq!(f.writes(), "");
    }

    #[test]
    fn applies_a_rename_with_one_patch() {
        let f = Fake::new("rename");
        f.set("labels.tsv", RENAMED).set("page-1", "Bug\t000000\tB\nz\t333333\tC\n");
        f.set("after-page-1", "type:bug\t222222\tB\nz\t333333\tC\n");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert_eq!(
            f.writes(),
            "api --hostname github.com --include --method PATCH repos/o/r/labels/Bug -f color=222222 -f description=B -f new_name=type:bug\n"
        );
        assert!(out(&o).contains("changed: \"type:bug\"\n"), "{}", out(&o));
    }

    #[test]
    fn a_label_is_not_renamed_when_the_new_name_exists() {
        let f = Fake::new("rename-both");
        f.set("labels.tsv", RENAMED).set("page-1", "bug\t000000\tB\ntype:bug\t222222\tB\nz\t333333\tC\n");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert_eq!(f.writes(), "");
        let s = out(&o);
        assert!(s.contains("note \"type:bug\": its earlier name \"bug\" is a label of its own"), "{s}");
        assert!(s.contains("only on GitHub \"bug\" (not touched)"), "{s}");
    }

    #[test]
    fn a_new_name_taken_after_the_read_leaves_the_old_label() {
        let f = Fake::new("rename-race-taken");
        f.set("labels.tsv", RENAMED).set("page-1", "bug\t000000\tB\nz\t333333\tC\n").set("exists-on", "new_name=");
        f.set("label-type%3Abug", "type:bug\t000000\told\n");
        f.set("after-page-1", "bug\t000000\tB\ntype:bug\t222222\tB\nz\t333333\tC\n");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert_eq!(f.timeline(), "read, PATCH bug, read, wait 1000 ms, PATCH type%3Abug, read");
        assert!(!f.writes().contains("new_name"), "{}", f.writes());
        let s = out(&o);
        assert!(s.contains("created after the read, so changed instead: \"type:bug\"\n"), "{s}");
        assert!(s.contains("note \"type:bug\": its earlier name \"bug\" is a label of its own"), "{s}");
    }

    #[test]
    fn a_label_renamed_by_another_run_after_the_read_is_not_an_error() {
        let f = Fake::new("rename-race-done");
        f.set("labels.tsv", RENAMED).set("page-1", "bug\t222222\tB\nz\t333333\tC\n");
        f.set("gone-on", "labels/bug ").set("exists-on", "name=type:bug -f color").set("label-type%3Abug", "type:bug\t222222\tB\n");
        f.set("after-page-1", "type:bug\t222222\tB\nz\t333333\tC\n");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert_eq!(f.writes(), "");
        assert!(out(&o).contains("already as the file says, so not written: \"type:bug\"\n"), "{}", out(&o));
    }

    #[test]
    fn a_rename_that_is_refused_stops_the_run() {
        // GitHub answers 404 to a write by someone who may only read: the create after it fails too.
        let f = Fake::new("rename-no-write");
        f.set("labels.tsv", RENAMED).set("page-1", "bug\t222222\tB\n").set("gone-on", "--method ");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(5), "{}{}", out(&o), err(&o));
        let e = err(&o);
        assert!(e.contains("or the token may not write labels") && e.contains("failed: \"type:bug\""), "{e}");
        assert!(e.contains("not tried: \"z\""), "{e}");
    }

    /// `rows`, filled up with labels named after `prefix` to the 100 that GitHub serves on a full page.
    fn full_page(prefix: &str, rows: &str) -> String {
        let filler = (rows.lines().count()..100).map(|i| format!("{prefix}-{i}\tcccccc\t\n"));
        rows.to_string() + &filler.collect::<String>()
    }

    #[test]
    fn reads_every_page() {
        let f = Fake::new("pages");
        f.set("page-1", &full_page("p1", "bug\td73a4a\tSomething is broken\n"))
            .set("page-2", &full_page("p2", "blocked\tb60205\tWaits\n"))
            .set("page-3", "new-one\t111111\tNew\nextra\t222222\t\n");
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert!(out(&o).contains("199 only on GitHub"), "{}", out(&o));
        assert_eq!(f.timeline(), "read, read, read", "the page that is not full is the last: {}", f.log());
    }

    #[test]
    fn a_check_of_fewer_than_100_labels_is_one_call() {
        let f = Fake::new("one-call");
        let full = full_page("p1", ALL_THREE);
        let (short, _) = full.trim_end().rsplit_once('\n').expect("more than one row");
        f.set("page-1", short);
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert!(out(&o).contains("96 only on GitHub"), "99 labels: {}", out(&o));
        assert_eq!(f.log().lines().count(), 1, "{}", f.log());
    }

    #[test]
    fn a_full_page_may_be_the_last() {
        let f = Fake::new("exactly-100");
        f.set("page-1", &full_page("p1", ALL_THREE));
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert!(out(&o).contains("97 only on GitHub"), "{}", out(&o));
        assert_eq!(f.timeline(), "read, read", "100 labels may have more after them: {}", f.log());
    }

    #[test]
    fn a_403_is_an_error_not_no_difference() {
        let f = Fake::new("403");
        f.set("read-fail-1", "gh: Forbidden (HTTP 403)\n");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(4));
        assert!(err(&o).contains("403"), "{}", err(&o));
        assert!(!out(&o).contains("no difference"));
        assert_eq!(f.writes(), "");
    }

    #[test]
    fn a_failure_on_a_later_page_is_an_error() {
        let f = Fake::new("page-2-fails");
        f.set("page-1", &full_page("p1", ALL_THREE)).set("read-fail-2", "gh: Bad Gateway (HTTP 502)\n");
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(4));
        assert!(err(&o).contains("502"), "{}", err(&o));
    }

    #[test]
    fn an_answer_that_is_not_labels_is_an_error() {
        let f = Fake::new("not-labels");
        f.set("page-1", "<html>Server error</html>\n");
        assert_eq!(f.run(&[]).status.code(), Some(4));
    }

    #[test]
    fn says_what_was_done_when_a_change_fails_halfway() {
        let f = Fake::new("halfway");
        f.set("labels.tsv", "a\t111111\tA\nb\t222222\tB\nc\t333333\tC\n").set("page-1", "").set("fail-on", "name=b");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(5), "{}", err(&o));
        let e = err(&o);
        assert!(e.contains("done: \"a\""), "{e}");
        assert!(e.contains("failed: \"b\""), "{e}");
        assert!(e.contains("not tried: \"c\""), "{e}");
        assert!(e.contains("403"), "{e}");
        assert!(!f.writes().contains("name=c"), "{}", f.writes());
    }

    const ABC: &str = "a\t111111\tA\nb\t222222\tB\nc\t333333\tC\n";

    #[test]
    fn writes_are_one_second_apart_and_nothing_else_waits() {
        let f = Fake::new("spaced");
        f.set("labels.tsv", ABC).set("page-1", "a\t000000\told\n").set("after-page-1", ABC);
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert_eq!(f.timeline(), "read, PATCH a, wait 1000 ms, POST b, wait 1000 ms, POST c, read");
        assert!(out(&o).contains("writing 3 labels one second apart, as GitHub asks: about 2 s of pauses\n"), "{}", out(&o));
    }

    /// The calls whose arguments contain `text`.
    fn calls(f: &Fake, text: &str) -> usize {
        f.log().lines().filter(|l| l.contains(text)).count()
    }

    #[test]
    fn a_label_created_after_the_read_is_changed_instead() {
        let f = Fake::new("race-created");
        // Someone created it as "B" in the meantime: GitHub's name is kept, and the read by name finds it in any case.
        f.set("labels.tsv", ABC).set("page-1", "").set("exists-on", "name=b").set("label-b", "B\t000000\told\n");
        f.set("after-page-1", "a\t111111\tA\nB\t222222\tB\nc\t333333\tC\n");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        let w = f.writes();
        assert!(w.contains("--method PATCH repos/o/r/labels/B -f color=222222 -f description=B"), "{w}");
        assert_eq!(w.lines().count(), 3, "a and c created, B changed: {w}");
        assert_eq!(calls(&f, "--method POST repos/o/r/labels -f name=b"), 1, "{}", f.log());
        // The refused create was a write too, so the change after it is paused; the read between them is not.
        assert_eq!(f.timeline(), "read, POST a, wait 1000 ms, POST b, read, wait 1000 ms, PATCH B, wait 1000 ms, POST c, read");
        let s = out(&o);
        assert!(s.contains("changed: \"a\", \"b\", \"c\"\n"), "{s}");
        assert!(s.contains("created after the read, so changed instead: \"b\"\n"), "{s}");
        assert!(s.contains("no difference"), "{s}");
    }

    #[test]
    fn a_label_created_after_the_read_as_the_file_says_is_not_written() {
        let f = Fake::new("race-created-same");
        f.set("labels.tsv", ABC).set("page-1", "").set("exists-on", "name=b").set("label-b", "b\t222222\tB\n");
        f.set("after-page-1", ABC);
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert!(!f.log().contains("PATCH"), "{}", f.log());
        let s = out(&o);
        assert!(s.contains("changed: \"a\", \"c\"\n"), "{s}");
        assert!(s.contains("created after the read, already as the file says, so not written: \"b\"\n"), "{s}");
    }

    #[test]
    fn a_label_deleted_after_the_read_is_created_again() {
        let f = Fake::new("race-deleted");
        f.set("labels.tsv", ABC).set("page-1", "a\t111111\tA\nB\t000000\told\nc\t333333\tC\n").set("gone-on", "labels/B ");
        f.set("after-page-1", ABC);
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        // Created with the file's name: GitHub's is gone.
        assert_eq!(
            f.writes(),
            "api --hostname github.com --include --method POST repos/o/r/labels -f name=b -f color=222222 -f description=B\n"
        );
        let s = out(&o);
        assert!(s.contains("deleted after the read, so created again: \"B\"\n"), "{s}");
        assert!(s.contains("no difference"), "{s}");
    }

    #[test]
    fn each_repair_is_tried_once() {
        // Created after the read, then deleted before the change: the run stops rather than create it again.
        let f = Fake::new("race-twice-created");
        f.set("labels.tsv", ABC).set("page-1", "").set("exists-on", "name=b").set("label-b", "b\t000000\told\n");
        f.set("gone-on", "labels/b ");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(5), "{}{}", out(&o), err(&o));
        let e = err(&o);
        assert!(
            e.contains("HTTP 422") && e.contains("created after the read, and changing it failed: gh exit status: 1: gh: Not Found"),
            "{e}"
        );
        assert!(e.contains("done: \"a\"") && e.contains("failed: \"b\"") && e.contains("not tried: \"c\""), "{e}");
        assert_eq!((calls(&f, "name=b"), calls(&f, "PATCH repos/o/r/labels/b ")), (1, 1), "{}", f.log());

        // Deleted after the read, then created by someone else before the create: the run stops rather than change it.
        let f = Fake::new("race-twice-deleted");
        f.set("labels.tsv", ABC).set("page-1", "a\t111111\tA\nb\t000000\told\nc\t333333\tC\n");
        f.set("gone-on", "labels/b ").set("exists-on", "name=b").set("label-b", "b\t000000\told\n");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(5), "{}{}", out(&o), err(&o));
        let e = err(&o);
        assert!(
            e.contains("HTTP 404")
                && e.contains("the token may not write labels; creating it failed: gh exit status: 1: gh: Validation Failed"),
            "{e}"
        );
        assert_eq!((calls(&f, "name=b"), calls(&f, "PATCH")), (1, 1), "{}", f.log());
        assert_eq!(calls(&f, "--jq [.name"), 0, "the label is not read: {}", f.log());
    }

    #[test]
    fn a_label_said_to_exist_and_not_found_stops_the_run() {
        let f = Fake::new("race-not-found");
        f.set("labels.tsv", ABC).set("page-1", "").set("exists-on", "name=b");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(5), "{}{}", out(&o), err(&o));
        assert!(err(&o).contains("created after the read, and reading it found none"), "{}", err(&o));
        assert!(!f.log().contains("PATCH") && !f.log().contains("name=c"), "{}", f.log());
    }

    #[test]
    fn a_token_that_may_not_write_is_not_reported_as_a_deleted_label() {
        // GitHub answers 404, not 403, to a write by someone who may only read.
        let f = Fake::new("no-write");
        f.set("labels.tsv", ABC).set("page-1", "a\t000000\told\n").set("gone-on", "--method ");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(5), "{}{}", out(&o), err(&o));
        let e = err(&o);
        assert!(e.contains("or the token may not write labels") && e.contains("done: none"), "{e}");
        assert_eq!(f.log().matches("--method").count(), 2, "one change, one create: {}", f.log());
    }

    #[test]
    fn a_change_refused_other_than_by_404_creates_nothing() {
        let f = Fake::new("patch-403");
        f.set("labels.tsv", ABC).set("page-1", "a\t000000\told\n").set("fail-on", "--method PATCH");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(5), "{}{}", out(&o), err(&o));
        assert!(!f.log().contains("POST"), "{}", f.log());
    }

    #[test]
    fn a_label_that_appeared_with_another_description_is_changed() {
        let f = Fake::new("race-description");
        f.set("labels.tsv", ABC).set("page-1", "").set("exists-on", "name=b").set("label-b", "b\t222222\told\n");
        f.set("after-page-1", ABC);
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert!(f.writes().contains("--method PATCH repos/o/r/labels/b "), "{}", f.writes());
    }

    #[test]
    fn a_422_for_another_reason_still_stops_the_run() {
        let f = Fake::new("other-422");
        f.set("labels.tsv", ABC).set("page-1", "").set("invalid-on", "name=b");
        // a was created after the read, as the file says: the failure report names it so.
        f.set("exists-on", "name=a").set("label-a", "a\t111111\tA\n");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(5), "{}{}", out(&o), err(&o));
        let e = err(&o);
        assert!(e.contains("stopped at \"b\": gh exit status: 1: gh: Validation Failed (HTTP 422)\n"), "{e}");
        assert!(e.contains("  done: \"a\"\n  created after the read, already as the file says, so not written: \"a\"\n"), "{e}");
        assert!(e.contains("not tried: \"c\""), "{e}");
        assert_eq!(calls(&f, "labels/b"), 0, "b is not read or changed: {}", f.log());
    }

    /// Labels a, b and c to create, the write of b refused as `status` with `headers`, `times` times.
    fn limited(name: &str, status: &str, headers: &str, times: u32) -> Fake {
        let f = Fake::new(name);
        f.set("labels.tsv", ABC).set("page-1", "").set("after-page-1", ABC);
        f.set("limit-on", "name=b").set("limit-status", status).set("limit-headers", headers).set("limit-times", &times.to_string());
        f
    }

    fn tries_of_b(f: &Fake) -> usize {
        f.log().lines().filter(|l| l.contains("name=b")).count()
    }

    #[test]
    fn a_write_refused_with_429_is_sent_again_and_the_run_ends_with_0() {
        let f = limited("rate-limit-429", "429 Too Many Requests", "Retry-After: 0\n", 1);
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        // A write is sent again no sooner than a second, whatever GitHub says.
        assert!(err(&o).contains("GitHub limits the rate (HTTP 429); waiting 1 s, then try 2 of 4"), "{}", err(&o));
        assert_eq!(f.timeline(), "read, POST a, wait 1000 ms, POST b, wait 1000 ms, POST b, wait 1000 ms, POST c, read");
        assert_eq!(tries_of_b(&f), 2, "{}", f.log());
        let w = f.writes();
        assert_eq!(w.lines().count(), 3, "{w}");
        assert!(out(&o).contains("changed: \"a\", \"b\", \"c\""), "{}", out(&o));
    }

    #[test]
    fn a_write_sent_again_after_a_rate_limit_is_not_paused_twice() {
        let f = limited("rate-limit-spaced", "429 Too Many Requests", "Retry-After: 3\n", 1);
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert_eq!(f.timeline(), "read, POST a, wait 1000 ms, POST b, wait 3000 ms, POST b, wait 1000 ms, POST c, read");
    }

    #[test]
    fn a_403_that_says_the_limit_is_used_up_is_sent_again() {
        let f = limited("rate-limit-403", "403 Forbidden", "Retry-After: 0\nX-Ratelimit-Remaining: 0\n", 2);
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert_eq!(tries_of_b(&f), 3, "{}", f.log());
    }

    #[test]
    fn any_other_403_still_stops_at_once() {
        let f = limited("other-403", "403 Forbidden", "X-Ratelimit-Remaining: 4999\nX-Ratelimit-Reset: 1\n", 1);
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(5), "{}{}", out(&o), err(&o));
        assert_eq!(tries_of_b(&f), 1, "{}", f.log());
        assert!(!err(&o).contains("waiting"), "{}", err(&o));
    }

    #[test]
    fn when_the_tries_run_out_it_says_what_was_done_and_what_was_not() {
        let f = limited("rate-limit-cap", "429 Too Many Requests", "Retry-After: 0\n", 99);
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(5), "{}{}", out(&o), err(&o));
        let e = err(&o);
        assert!(e.contains("still limits the rate after 4 tries"), "{e}");
        assert!(e.contains("done: \"a\"") && e.contains("failed: \"b\"") && e.contains("not tried: \"c\""), "{e}");
        assert_eq!(tries_of_b(&f), 4, "{}", f.log());
        assert!(!f.log().contains("name=c"), "{}", f.log());
    }

    #[test]
    fn a_wait_longer_than_the_cap_stops_at_once_without_waiting() {
        let f = limited("rate-limit-long", "403 Forbidden", "X-Ratelimit-Remaining: 0\nX-Ratelimit-Reset: 99999999999\n", 1);
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(5), "{}{}", out(&o), err(&o));
        let e = err(&o);
        assert!(e.contains("longer than the 300 s this waits") && e.contains("not tried: \"c\""), "{e}");
        assert_eq!(tries_of_b(&f), 1, "{}", f.log());
    }

    #[test]
    fn a_rate_limited_read_is_sent_again() {
        let f = Fake::new("rate-limit-read");
        f.set("page-1", ALL_THREE)
            .set("limit-on", "&page=1")
            .set("limit-status", "429 Too Many Requests")
            .set("limit-headers", "Retry-After: 0\n");
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert!(out(&o).contains("no difference"), "{}", out(&o));
        assert_eq!(f.log().lines().filter(|l| l.contains("&page=1")).count(), 2, "{}", f.log());
        assert_eq!(f.timeline(), "read, wait 0 ms, read", "a read waits as GitHub says");
    }

    #[test]
    fn reports_a_difference_that_remains_after_apply() {
        let f = Fake::new("still");
        f.set("page-1", "bug\td73a4a\tSomething is broken\nblocked\tb60205\tWaits\n");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(6), "{}", out(&o));
        assert!(out(&o).contains("create \"new-one\""), "{}", out(&o));
        assert!(err(&o).contains("still differs"), "{}", err(&o));
    }

    #[test]
    fn terminal_escapes_in_a_description_are_not_printed() {
        let f = Fake::new("hostile");
        f.set("page-1", "bug\td73a4a\t\u{1b}[2J\u{1b}]0;pwned\u{7}\u{202e}\nextra\t000000\t\u{9b}31m\n");
        f.set("read-fail-1", "gh: \u{1b}[31mboom\n");
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(4));
        assert!(!err(&o).contains('\u{1b}'), "{:?}", err(&o));
        std::fs::remove_file(f.dir.join("read-fail-1")).expect("remove");
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(1));
        let s = out(&o);
        assert!(!s.chars().any(|c| c != '\n' && (c.is_control() || c == '\u{202e}')), "{s:?}");
        assert!(s.contains("\\u{1b}[2J"), "{s}");
    }

    #[test]
    fn a_broken_file_is_an_error_before_gh_is_asked_anything() {
        let cases = [
            ("bad color", "bug\td73a4\tx\n"),
            ("not hex", "bug\tgggggg\tx\n"),
            ("one field", "bug\n"),
            ("twice", "bug\td73a4a\tx\nBUG\td73a4a\ty\n"),
            ("empty", ""),
            ("only comments", "# nothing\n"),
        ];
        for (name, text) in cases {
            let f = Fake::new("broken");
            f.set("labels.tsv", text).set("page-1", ALL_THREE);
            let o = f.run(&["--apply"]);
            assert_eq!(o.status.code(), Some(3), "{name}: {}", err(&o));
            assert_eq!(f.log(), "", "{name}");
            assert_eq!(out(&o), "", "{name}");
        }
    }

    #[test]
    fn a_lookalike_name_stops_before_gh_is_asked_anything() {
        for (name, text, says) in [
            ("bom", "\u{feff}bug\td73a4a\tSomething is broken\n", "byte-order mark"),
            ("zwsp", "bug\u{200b}\td73a4a\tSomething is broken\n", "U+200B"),
        ] {
            let f = Fake::new(name);
            f.set("labels.tsv", text).set("page-1", ALL_THREE);
            let o = f.run(&["--apply"]);
            assert_eq!(o.status.code(), Some(3), "{name}: {}{}", out(&o), err(&o));
            assert!(err(&o).contains("line 1: ") && err(&o).contains(says), "{name}: {}", err(&o));
            assert_eq!(f.log(), "", "{name}");
        }
    }

    #[test]
    fn an_emoji_name_reaches_github() {
        let f = Fake::new("emoji");
        f.set("labels.tsv", "👩‍💻 dev\tffffff\tx\n");
        let o = f.run(&["--apply"]);
        assert_eq!(o.status.code(), Some(6), "{}", err(&o));
        assert!(f.writes().contains("name=👩\u{200d}💻 dev "), "{}", f.writes());
    }

    #[test]
    fn a_missing_file_is_an_error() {
        let f = Fake::new("missing");
        fs::remove_file(f.dir.join("labels.tsv")).expect("remove");
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(3));
        assert!(err(&o).contains("cannot read"), "{}", err(&o));
    }

    #[test]
    fn no_gh_is_an_error() {
        let f = Fake::new("no-gh");
        fs::remove_file(f.dir.join("bin/gh")).expect("remove");
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(4));
        assert!(err(&o).contains("cannot run gh"), "{}", err(&o));
    }

    #[test]
    fn a_repository_that_is_not_one_is_an_error() {
        let f = Fake::new("bad-repo");
        let o = f.run(&["--repo", "nonsense"]);
        assert_eq!(o.status.code(), Some(4));
        assert_eq!(f.log(), "");
    }

    #[test]
    fn takes_the_repository_from_the_git_remote() {
        let f = Fake::new("remote");
        f.set("page-1", ALL_THREE);
        let work = f.dir.join("work");
        fs::create_dir_all(&work).expect("mkdir");
        let git = |args: &[&str]| {
            assert!(crate::command("git").args(args).current_dir(&work).status().expect("git").success());
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "https://user:token@github.com/tinkworks/example.git"]);
        let o = crate::repo_upkeep()
            .args(["labels", "--file"])
            .arg(f.dir.join("labels.tsv"))
            .current_dir(&work)
            .env("PATH", format!("{}:/usr/bin:/bin", f.dir.join("bin").display()))
            .env("FAKE_DIR", &f.dir)
            .output()
            .expect("run");
        assert_eq!(o.status.code(), Some(0), "{}", err(&o));
        assert!(out(&o).contains("repository: tinkworks/example"), "{}", out(&o));
        assert!(f.log().contains("repos/tinkworks/example/labels"), "{}", f.log());
        assert!(!out(&o).contains("token") && !err(&o).contains("token"));
    }
}

/// `template status` against a made-up template and tool, both git repositories in a scratch folder: no network.
mod template {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Output;

    const SUM: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const ACTIONLINT_SUM: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const PIN: &str = "0123456789abcdef0123456789abcdef01234567";
    /// The template's CI, with each kind of placeholder `scaffold.py` fills in.
    const CI: &str = "- uses: {{action:actions/checkout}}\n\
                      - uses: {{action:tinkworks/ci-setup}}\n  with:\n    tool: {{tool:cargo-nextest}}\n\
                      - run: curl v{{version:actionlint}}/actionlint_{{version:actionlint}}_linux_amd64.tar.gz\n\
                      - run: echo \"{{actionlint-sha256}}  actionlint.tar.gz\" | sha256sum --check\n";

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = crate::command("git")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
            .args(["-c", "init.defaultBranch=main"])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit<P: AsRef<str>, T: AsRef<str>>(dir: &Path, files: &[(P, T)], message: &str) -> String {
        for (path, text) in files {
            let path = dir.join(path.as_ref());
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(&path, text.as_ref()).expect("write");
            if path.extension().is_some_and(|e| e == "sh") {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
            }
        }
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-qm", message]);
        git(dir, &["rev-parse", "HEAD"])
    }

    fn tools(lock_rules: &str) -> String {
        format!("# pins\nlock-rules {lock_rules} -\nrepo-rules 0.5.1 -\ncargo-nextest 0.9.152\nactionlint 1.7.12 -\n")
    }

    fn sums(lock_rules: &str) -> String {
        format!(
            "{SUM}  lock-rules-x86_64-v{lock_rules}.tar.gz\n{SUM}  repo-rules-x86_64-v0.5.1.tar.gz\n\
             {ACTIONLINT_SUM}  actionlint_1.7.12_linux_amd64.tar.gz\n"
        )
    }

    /// What `scaffold.py` fills each placeholder with, from the template's pins.
    fn fill(text: &str) -> String {
        [
            ("{{action:actions/checkout}}", format!("actions/checkout@{PIN} # v4")),
            ("{{action:tinkworks/ci-setup}}", format!("tinkworks/ci-setup@{PIN} # 0.3.11")),
            ("{{tool:cargo-nextest}}", "cargo-nextest@0.9.152".into()),
            ("{{version:actionlint}}", "1.7.12".into()),
            ("{{actionlint-sha256}}", ACTIONLINT_SUM.into()),
            ("{{msrv}}", "1.100".into()),
        ]
        .iter()
        .fold(text.to_string(), |text, (from, to)| text.replace(from, to))
    }

    /// The template as it was when the tool was made, and as it is now.
    fn template_then() -> Vec<(&'static str, String)> {
        vec![
            (".shellcheckrc", "disable=SC1091\n".into()),
            ("CLAUDE.md", "See AGENTS.md.\n".into()),
            ("rust-toolchain.toml", "[toolchain]\n# desktop # strip:desktop\nchannel = \"1.100.1\"\n".into()),
            ("scripts/ci/pinned-binary.sh", "cd \"$(dirname \"$0\")/../..\"\n".into()),
            ("Cargo.toml", "[workspace.package]\nrust-version = \"1.100\"\n".into()),
            (".claude/skills/new-tool/files/deny.toml", "allow = []\n".into()),
            (".claude/skills/new-tool/files/clippy.toml", "msrv = \"{{msrv}}\"\n".into()),
            (".claude/skills/new-tool/files/README.md", "# {{bin}}\n".into()),
            (".claude/skills/new-tool/files/.github/workflows/ci.yml", CI.into()),
            (".claude/skills/new-tool/release/RELEASING.md", "Release by hand.\n".into()),
            ("ci/tools.txt", tools("0.2.0")),
            ("ci/tools.sha256", sums("0.2.0")),
            ("src/lib.rs", "// not shared\n".into()),
        ]
    }

    fn template_now() -> Vec<(&'static str, String)> {
        let mut files = template_then();
        for (path, text) in &mut files {
            match *path {
                ".claude/skills/new-tool/files/deny.toml" => *text = "allow = [\"MIT\"]\n".into(),
                ".claude/skills/new-tool/files/.github/workflows/ci.yml" => *text = format!("{CI}- run: cargo t\n"),
                ".claude/skills/new-tool/release/RELEASING.md" => *text = "Release from green.\n".into(),
                "ci/tools.txt" => *text = tools("0.5.1"),
                "ci/tools.sha256" => *text = sums("0.5.1"),
                _ => {}
            }
        }
        files.push((".claude/skills/new-tool/release/release.yml", "on: workflow_dispatch\n".into()));
        files
    }

    /// What `scaffold.py` makes of the template's files: what each tool has, with its own README and pins filled in.
    fn scaffolded(template: &[(&'static str, String)]) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (path, text) in template {
            let (to, text) = match *path {
                "rust-toolchain.toml" => (*path, text.replace("# desktop # strip:desktop\n", "")),
                "scripts/ci/pinned-binary.sh" => ("scripts/pinned-binary.sh", text.replace("/../..", "/..")),
                ".claude/skills/new-tool/files/README.md" => ("README.md", "# my-tool\n".into()),
                ".claude/skills/new-tool/release/RELEASING.md" => ("RELEASING.md", text.clone()),
                ".claude/skills/new-tool/release/release.yml" => (".github/workflows/release.yml", text.clone()),
                "src/lib.rs" | "Cargo.toml" => continue,
                // `releases.py pinned`: only the tools a tool runs, with their sums.
                "ci/tools.txt" | "ci/tools.sha256" => {
                    (*path, text.lines().filter(|l| !l.contains("nextest") && !l.contains("actionlint")).flat_map(|l| [l, "\n"]).collect())
                }
                _ => match path.strip_prefix(".claude/skills/new-tool/files/") {
                    Some(rel) => (rel, fill(text)),
                    None => (*path, text.clone()),
                },
            };
            out.push((to.to_string(), text));
        }
        out
    }

    struct Case {
        dir: PathBuf,
        template: PathBuf,
        tool: PathBuf,
        base: String,
    }

    impl Case {
        /// A template with two commits, and a tool made from the first.
        fn new(name: &str) -> Self {
            let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("template").join(name);
            let _ = fs::remove_dir_all(&dir);
            let (template, tool) = (dir.join("template"), dir.join("tool"));
            for d in [&template, &tool, &dir.join("tmp")] {
                fs::create_dir_all(d).expect("mkdir");
            }
            git(&template, &["init", "-q"]);
            let base = commit(&template, &template_then(), "template then");
            commit(&template, &template_now(), "template now");
            git(&tool, &["init", "-q"]);
            commit(&tool, &scaffolded(&template_then()), &format!("Scaffold from example/template@{}", &base[..12]));
            Self { dir, template, tool, base }
        }

        fn run_in(&self, dir: &Path, args: &[&str]) -> Output {
            let mut cmd = crate::repo_upkeep();
            cmd.args(["template", "status"]);
            if !args.contains(&"--template") {
                cmd.arg("--template").arg(&self.template);
            }
            cmd.args(args).current_dir(dir).env("TMPDIR", self.dir.join("tmp")).output().expect("run repo-upkeep")
        }

        fn run(&self) -> Output {
            self.run_in(&self.tool, &[])
        }

        /// What git says of the tool: its refs, its status and its index.
        fn state(&self) -> String {
            let index = fs::read(self.tool.join(".git/index")).expect("index");
            format!("{}\n{}\n{}", git(&self.tool, &["for-each-ref"]), git(&self.tool, &["status", "--porcelain"]), index.len())
        }
    }

    fn out(o: &Output) -> String {
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    fn err(o: &Output) -> String {
        String::from_utf8_lossy(&o.stderr).into_owned()
    }

    #[test]
    fn a_tool_that_has_drifted_gets_one_line_per_file_and_exit_1() {
        let c = Case::new("drifted");
        commit(
            &c.tool,
            &[
                ("CLAUDE.md", "See AGENTS.md, and mine.\n"),
                (".github/workflows/ci.yml", "- uses: actions/checkout@0123abcd # v4\n- run: make\n"),
                ("scripts/bump-scope.py", "# old\n"),
            ],
            "Own changes",
        );
        fs::remove_file(c.tool.join(".shellcheckrc")).expect("rm");
        let before = c.state();
        let o = c.run();
        assert_eq!(o.status.code(), Some(1), "{}{}", out(&o), err(&o));
        let base = &c.base[..12];
        let want = [
            "missing   .shellcheckrc: the template has it".to_string(),
            format!("changed   CLAUDE.md: changed here; the template has not changed it since {base}"),
            format!("both      .github/workflows/ci.yml: changed here, and the template changed it after {base}"),
            format!("behind    deny.toml: the template's version of {base}; the template has changed it since"),
            format!("behind    RELEASING.md: the template's version of {base}; the template has changed it since"),
            format!("missing   .github/workflows/release.yml: the template added it after {base}"),
            "older     ci/tools.txt: lock-rules 0.2.0; the template pins 0.5.1".to_string(),
            "left-over scripts/bump-scope.py: the template's tools no longer have it".to_string(),
        ];
        let s = out(&o);
        let lines: Vec<&str> = s.lines().filter(|l| !l.starts_with("template:") && !l.starts_with("copied from:")).collect();
        assert_eq!(lines.len(), want.len() + 1, "{s}");
        for (line, want) in lines.iter().zip(&want) {
            assert!(line.starts_with(want.as_str()), "{line}\nwant {want}");
        }
        assert!(s.contains(&format!("copied from: {base} (named by the first commit)")), "{s}");
        assert!(s.contains("8 differ from the template at"), "{s}");
        // Only read: the tool is as it was, and the scratch clone is gone.
        assert_eq!(c.state(), before);
        assert_eq!(fs::read_dir(c.dir.join("tmp")).expect("tmp").count(), 0);
    }

    #[test]
    fn a_tool_in_step_with_the_template_exits_0() {
        let c = Case::new("in-step");
        commit(&c.tool, &scaffolded(&template_now()), "Take the template");
        let o = c.run();
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert!(out(&o).contains("no difference"), "{}", out(&o));
        // Its README is its own: a starting point, never compared.
        assert!(fs::read_to_string(c.tool.join("README.md")).expect("readme").contains("my-tool"));
    }

    #[test]
    fn without_release_files_they_are_not_compared() {
        let c = Case::new("no-release");
        commit(&c.tool, &scaffolded(&template_now()), "Take the template");
        git(&c.tool, &["rm", "-q", "RELEASING.md", ".github/workflows/release.yml"]);
        let o = c.run();
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert!(out(&o).contains("note: no release files here"), "{}", out(&o));
    }

    #[test]
    fn a_shallow_clone_still_tells_an_older_version_but_not_where_it_came_from() {
        let c = Case::new("shallow");
        commit(&c.tool, &[("CLAUDE.md", "mine\n")], "Own change");
        let url = format!("file://{}", c.tool.display());
        git(&c.dir, &["clone", "-q", "--depth", "1", &url, "shallow"]);
        let o = c.run_in(&c.dir.join("shallow"), &[]);
        assert_eq!(o.status.code(), Some(1), "{}{}", out(&o), err(&o));
        let s = out(&o);
        assert!(s.contains("copied from: not known: a shallow clone"), "{s}");
        assert!(s.contains("behind    deny.toml"), "{s}");
        assert!(s.contains("differs   CLAUDE.md: changed here; not recorded whether the template changed it too"), "{s}");
    }

    #[test]
    fn no_such_template_is_an_error_of_its_own() {
        let c = Case::new("no-template");
        let missing = c.dir.join("nowhere");
        let o = c.run_in(&c.tool, &["--template", missing.to_str().expect("utf-8")]);
        assert_eq!(o.status.code(), Some(4), "{}{}", out(&o), err(&o));
        assert!(err(&o).contains("cannot fetch the template"), "{}", err(&o));
        assert!(!out(&o).contains("no difference"));
        assert_eq!(fs::read_dir(c.dir.join("tmp")).expect("tmp").count(), 0);
    }

    #[test]
    fn a_folder_that_is_not_a_repository_is_an_error() {
        let c = Case::new("not-a-repo");
        let plain = c.dir.join("plain");
        fs::create_dir_all(&plain).expect("mkdir");
        let o = c.run_in(&c.tool, &["--dir", plain.to_str().expect("utf-8")]);
        assert_eq!(o.status.code(), Some(3), "{}{}", out(&o), err(&o));
        assert!(err(&o).contains("not in a git repository"), "{}", err(&o));
    }

    #[test]
    fn a_repository_that_did_not_come_from_the_template_is_an_error() {
        let c = Case::new("unrelated");
        let other = c.dir.join("other");
        fs::create_dir_all(&other).expect("mkdir");
        git(&other, &["init", "-q"]);
        commit(&other, &[("README.md", "# other\n")], "First");
        let o = c.run_in(&other, &[]);
        assert_eq!(o.status.code(), Some(3), "{}{}", out(&o), err(&o));
        assert!(err(&o).contains("nothing here came from the template"), "{}", err(&o));
    }

    #[test]
    fn a_whole_copy_of_the_template_is_refused_not_passed() {
        let c = Case::new("whole-copy");
        commit(&c.tool, &[(".template.toml", "template = \"example/template\"\n")], "init.py");
        let o = c.run();
        assert_eq!(o.status.code(), Some(3), "{}{}", out(&o), err(&o));
        assert!(err(&o).contains("update.sh"), "{}", err(&o));
        assert_eq!(out(&o), "");
    }

    #[test]
    fn a_template_that_is_not_the_template_is_an_error() {
        let c = Case::new("wrong-template");
        let other = c.dir.join("other");
        fs::create_dir_all(&other).expect("mkdir");
        git(&other, &["init", "-q"]);
        commit(&other, &[("README.md", "# other\n")], "First");
        let o = c.run_in(&c.tool, &["--template", other.to_str().expect("utf-8")]);
        assert_eq!(o.status.code(), Some(3), "{}{}", out(&o), err(&o));
        assert!(err(&o).contains("is it the template?"), "{}", err(&o));
    }

    /// A tool in step with the template, its files as `scaffold.py` filled them in.
    fn in_step(name: &str) -> Case {
        let c = Case::new(name);
        commit(&c.tool, &scaffolded(&template_now()), "Take the template");
        let o = c.run();
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        c
    }

    #[test]
    fn a_placeholder_matches_only_what_scaffold_fills_it_with() {
        let c = in_step("filled-in");
        let ci = ".github/workflows/ci.yml";
        let checkout = format!("actions/checkout@{PIN} # v4");
        let ci_setup = format!("tinkworks/ci-setup@{PIN} # 0.3.11");
        let changed = "both      .github/workflows/ci.yml: changed here";
        // (file, text in it, what replaces the text or the whole file if the text is empty, a line of the output)
        let cases: &[(&str, &str, &str, &str)] = &[
            (ci, &checkout, "actions/checkout@main", changed),
            (ci, &checkout, "someone-else/checkout@v1", changed),
            (ci, &ci_setup, "./evil", changed),
            // Dependabot raises action pins in each tool: not a difference.
            (ci, &checkout, &format!("actions/checkout@{} # v5.0.1", "f".repeat(40)), "no difference"),
            (
                ci,
                ACTIONLINT_SUM,
                &"0".repeat(64),
                "differs   .github/workflows/ci.yml: actionlint-sha256 is not the template's sum of actionlint_1.7.12_linux_amd64.tar.gz",
            ),
            (
                ci,
                "cargo-nextest@0.9.152",
                "cargo-nextest@0.9.1",
                "older     .github/workflows/ci.yml: cargo-nextest 0.9.1; the template pins 0.9.152",
            ),
            (
                ci,
                "1.7.12",
                "1.7.11",
                "note: .github/workflows/ci.yml: actionlint-sha256 not compared: the template has no sum of actionlint_1.7.11",
            ),
            ("clippy.toml", "1.100", "1.10", "older     clippy.toml: msrv 1.10; the template pins 1.100"),
            ("ci/tools.txt", "", "", "differs   ci/tools.txt: pins no tool"),
            ("ci/tools.sha256", "", "", "differs   ci/tools.sha256: no sums for lock-rules 0.5.1"),
        ];
        for (path, from, to, want) in cases {
            let file = c.tool.join(path);
            let before = fs::read_to_string(&file).expect("read");
            let after = if from.is_empty() { (*to).to_string() } else { before.replace(from, to) };
            assert!(from.is_empty() || before.contains(from), "{path} has no {from}");
            fs::write(&file, &after).expect("write");
            let o = c.run();
            fs::write(&file, &before).expect("restore");
            let code = i32::from(*want != "no difference");
            assert_eq!(o.status.code(), Some(code), "{path}: {from} -> {to}\n{}{}", out(&o), err(&o));
            assert!(out(&o).lines().any(|l| l.starts_with(want)), "{path}: {from} -> {to}: want {want}\n{}", out(&o));
        }
    }

    #[test]
    fn a_script_that_cannot_run_differs() {
        let c = in_step("mode");
        let script = c.tool.join("scripts/pinned-binary.sh");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).expect("chmod");
        let o = c.run();
        assert_eq!(o.status.code(), Some(1), "{}{}", out(&o), err(&o));
        assert!(out(&o).contains("differs   scripts/pinned-binary.sh: executable in the template, not here\n"), "{}", out(&o));
        fs::set_permissions(c.tool.join("CLAUDE.md"), fs::Permissions::from_mode(0o755)).expect("chmod");
        assert!(out(&c.run()).contains("differs   CLAUDE.md: executable here, not in the template\n"));
    }

    const LIST: &str = ".github/template-differences.txt";

    /// The lines `--entries` prints for the differences not listed.
    fn entries(c: &Case) -> Vec<String> {
        let o = c.run_in(&c.tool, &["--entries"]);
        let s = out(&o);
        s.lines().skip_while(|l| !l.starts_with("to list a difference")).skip(1).map(str::to_string).collect()
    }

    fn list(c: &Case, lines: &[String]) {
        fs::create_dir_all(c.tool.join(".github")).expect("mkdir");
        fs::write(c.tool.join(LIST), lines.join("\n")).expect("write the list");
    }

    /// Like a library that others link: on an older Rust than the template, on purpose.
    fn on_rust_1_99(name: &str) -> Case {
        let c = in_step(name);
        fs::write(c.tool.join("rust-toolchain.toml"), "[toolchain]\nchannel = \"1.99.1\"\n").expect("write");
        fs::write(c.tool.join("clippy.toml"), "msrv = \"1.99\"\n").expect("write");
        c
    }

    fn with_reason(entries: &[String]) -> Vec<String> {
        entries.iter().map(|l| format!("{l}Others link it: stays on Rust 1.99")).collect()
    }

    /// Runs, and checks the exit code and that each text is in what was printed.
    fn expect(c: &Case, code: i32, want: &[&str]) -> String {
        let o = c.run();
        let s = format!("{}{}", out(&o), err(&o));
        assert_eq!(o.status.code(), Some(code), "{s}");
        for w in want {
            assert!(s.contains(w), "want {w}\n{s}");
        }
        s
    }

    #[test]
    fn listed_differences_are_shown_and_exit_0() {
        let c = on_rust_1_99("listed");
        let s = expect(&c, 1, &["changed   rust-toolchain.toml", "older     clippy.toml: msrv 1.99; the template pins 1.100\n"]);
        assert!(!s.contains("; intended: "), "{s}");
        let lines = entries(&c);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("rust-toolchain.toml: content ") && lines[0].contains(", template "), "{lines:?}");
        assert_eq!(lines[1], "clippy.toml: msrv 1.99, template 1.100: ");

        // As printed, without a reason, a line is an error, not a listed difference.
        list(&c, &lines);
        let s = expect(&c, 3, &[LIST, "line 1: no reason why rust-toolchain.toml differs", "line 2: no reason why clippy.toml differs"]);
        assert!(!s.contains("differ from the template"), "{s}");

        // One of two: the other still decides.
        let listed = with_reason(&lines);
        list(&c, &listed[..1]);
        expect(&c, 1, &["; intended: Others link it: stays on Rust 1.99\nolder", "2 differ from the template at", ", 1 of them intended"]);
        assert_eq!(entries(&c), lines[1..], "only what is not listed yet");

        list(&c, &listed);
        let before = c.state();
        let s = expect(&c, 0, &["changed   rust-toolchain.toml", "older     clippy.toml: msrv 1.99", ", 2 of them intended"]);
        assert_eq!(s.matches("; intended: ").count(), 2, "{s}");
        assert_eq!(entries(&c), Vec::<String>::new());
        assert_eq!(c.state(), before);

        // A shallow clone, as CI has, can't tell what changed since the copy was made; the entries hold there too.
        commit(&c.tool, &[] as &[(&str, &str)], "Own Rust version");
        git(&c.dir, &["clone", "-q", "--depth", "1", &format!("file://{}", c.tool.display()), "shallow"]);
        let o = c.run_in(&c.dir.join("shallow"), &[]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert!(out(&o).contains("differs   rust-toolchain.toml"), "{}", out(&o));
    }

    #[test]
    fn an_entry_holds_only_while_both_sides_stay() {
        let c = on_rust_1_99("moved");
        list(&c, &with_reason(&entries(&c)));
        expect(&c, 0, &[]);
        let toolchain = c.tool.join("rust-toolchain.toml");
        let ours = fs::read_to_string(&toolchain).expect("read");

        // This repository changes the file in another way.
        fs::write(&toolchain, format!("{ours}profile = \"minimal\"\n")).expect("write");
        let s = expect(&c, 1, &["line 1: rust-toolchain.toml: content ", "no longer holds: this repository now has "]);
        assert!(!s.contains("the template now has"), "{s}");
        // Whether it can be run is another difference than its content.
        fs::write(&toolchain, &ours).expect("restore");
        fs::set_permissions(&toolchain, fs::Permissions::from_mode(0o755)).expect("chmod");
        expect(&c, 1, &["differs   rust-toolchain.toml: executable here, not in the template\n", ", 2 of them intended"]);
        assert_eq!(entries(&c), ["rust-toolchain.toml: executable yes, template no: "]);
        fs::set_permissions(&toolchain, fs::Permissions::from_mode(0o644)).expect("chmod");
        // It is gone.
        fs::remove_file(&toolchain).expect("rm");
        expect(&c, 1, &["missing   rust-toolchain.toml", "no longer holds: this repository now has missing"]);
        fs::write(&toolchain, &ours).expect("restore");
        expect(&c, 0, &[]);

        // The template moves on, in the file and in the pin.
        let next = "[toolchain]\n# desktop # strip:desktop\nchannel = \"1.101.0\"\n";
        commit(&c.template, &[("rust-toolchain.toml", next), ("Cargo.toml", "[workspace.package]\nrust-version = \"1.101\"\n")], "1.101");
        let s = expect(
            &c,
            1,
            &["line 1: rust-toolchain.toml", "line 2: clippy.toml: msrv 1.99, template 1.100 no longer holds: the template now has 1.101"],
        );
        assert!(!s.contains("this repository now has") && !s.contains("; intended: "), "{s}");
    }

    #[test]
    fn an_entry_that_matches_no_difference_is_an_error() {
        let c = on_rust_1_99("stale");
        let mut lines = with_reason(&entries(&c));
        lines.push("no/such.file: content 0123, template 4567: Never was".into());
        list(&c, &lines);
        expect(&c, 3, &["line 3: no/such.file", "there is no such difference", ", 2 of them intended"]);
        // The repository takes the template's version, and the list stays behind.
        lines.pop();
        list(&c, &lines);
        fs::write(c.tool.join("clippy.toml"), "msrv = \"1.100\"\n").expect("write");
        expect(&c, 3, &["line 2: clippy.toml: msrv 1.99, template 1.100 no longer holds: there is no such difference"]);
        commit(&c.tool, &scaffolded(&template_now()), "Take the template");
        expect(&c, 3, &["no difference: every file", "line 1: rust-toolchain.toml"]);
    }

    #[test]
    fn a_list_that_cannot_be_read_is_an_error() {
        let c = on_rust_1_99("unreadable-list");
        fs::create_dir_all(c.tool.join(LIST)).expect("a folder in its place");
        expect(&c, 3, &["cannot read .github/template-differences.txt"]);
        fs::remove_dir(c.tool.join(LIST)).expect("rmdir");
        fs::write(c.tool.join(LIST), [0xff]).expect("write");
        expect(&c, 3, &["not UTF-8"]);
    }

    #[test]
    fn a_listed_workflow_takes_new_action_pins_but_not_the_templates_new_tools() {
        let c = in_step("listed-ci");
        let ci = c.tool.join(".github/workflows/ci.yml");
        let own = format!("{}- run: make\n", fs::read_to_string(&ci).expect("read"));
        fs::write(&ci, &own).expect("write");
        list(&c, &with_reason(&entries(&c)));
        expect(&c, 0, &[]);
        fs::write(&ci, own.replace(&format!("actions/checkout@{PIN} # v4"), &format!("actions/checkout@{} # v5", "f".repeat(40))))
            .expect("write");
        expect(&c, 0, &[]);
        fs::write(&ci, own.replace("actions/checkout@", "someone-else/checkout@")).expect("write");
        expect(&c, 1, &["no longer holds: this repository now has"]);
        fs::write(&ci, &own).expect("restore");
        let bumped = tools("0.5.1").replace("cargo-nextest 0.9.152", "cargo-nextest 0.9.153");
        commit(&c.template, &[("ci/tools.txt", bumped)], "nextest");
        expect(&c, 1, &["line 1: .github/workflows/ci.yml", "no longer holds: the template now has"]);
    }

    #[test]
    fn every_kind_of_difference_can_be_listed() {
        let c = Case::new("every-kind");
        let old =
            [("CLAUDE.md", "Mine.\n"), ("scripts/bump-scope.py", "# old\n"), ("ci/tools.sha256", ""), ("clippy.toml", "msrv = \"1.99\"\n")];
        commit(&c.tool, &old, "Own changes");
        fs::write(c.tool.join("ci/tools.txt"), "lock-rules 0.2.0 -\nmine 1.0 -\n").expect("write");
        fs::remove_file(c.tool.join(".shellcheckrc")).expect("rm");
        fs::set_permissions(c.tool.join("CLAUDE.md"), fs::Permissions::from_mode(0o755)).expect("chmod");
        let lines = entries(&c);
        for want in [
            ".shellcheckrc: content missing, template ",
            "CLAUDE.md: executable yes, template no: ",
            "ci/tools.txt: lock-rules 0.2.0, template 0.5.1: ",
            "ci/tools.txt: mine 1.0, template none: ",
            "ci/tools.sha256: sums of mine 1.0 none, template none: ",
            "scripts/bump-scope.py: content ",
        ] {
            assert!(lines.iter().any(|l| l.starts_with(want)), "want {want}\n{lines:#?}");
        }
        list(&c, &with_reason(&lines));
        expect(&c, 0, &[&format!("{0} differ from the template at", lines.len()), &format!(", {} of them intended", lines.len())]);
        fs::write(c.tool.join("ci/tools.txt"), "").expect("write");
        assert!(entries(&c).contains(&"ci/tools.txt: pins none, template some: ".to_string()));
    }

    #[test]
    fn a_checkout_with_crlf_line_endings_is_no_difference() {
        let c = in_step("crlf");
        for path in [".github/workflows/ci.yml", "CLAUDE.md", "clippy.toml", "ci/tools.txt", "ci/tools.sha256", "scripts/pinned-binary.sh"]
        {
            let file = c.tool.join(path);
            let text = fs::read_to_string(&file).expect("read");
            fs::write(&file, text.replace('\n', "\r\n")).expect("write");
        }
        let o = c.run();
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
    }

    #[test]
    fn a_version_made_by_a_merge_is_the_templates() {
        let c = Case::new("merge");
        let deny = ".claude/skills/new-tool/files/deny.toml";
        git(&c.template, &["checkout", "-q", "-b", "side"]);
        commit(&c.template, &[(deny, "allow = [\"side\"]\n")], "side");
        git(&c.template, &["checkout", "-q", "main"]);
        commit(&c.template, &[(deny, "allow = [\"main\"]\n")], "main");
        // A merge that writes a version neither side had: only its diff against the first parent shows it.
        git(&c.template, &["merge", "-q", "-s", "ours", "--no-commit", "side"]);
        let merge = commit(&c.template, &[(deny, "allow = [\"merged\"]\n")], "merge");
        commit(&c.template, &[(deny, "allow = [\"last\"]\n")], "last");
        commit(&c.tool, &[("deny.toml", "allow = [\"merged\"]\n")], "Take the merge");
        let o = c.run();
        assert_eq!(o.status.code(), Some(1), "{}{}", out(&o), err(&o));
        let want = format!("behind    deny.toml: the template's version of {}; the template has changed it since", &merge[..12]);
        assert!(out(&o).contains(&want), "want {want}\n{}", out(&o));
    }
}

/// `setup-machine` in a home folder of its own. The system's package tools, curl, rustup and cargo are fakes that log
/// what they are asked; the archives, their sums, tar and install are real.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod setup_machine {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    const CPU: &str = std::env::consts::ARCH;

    fn script(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().expect("a folder")).expect("create dir");
        fs::write(path, format!("#!/bin/sh\n{text}")).expect("write script");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    fn sh(dir: &Path, command: &str) -> String {
        let o = crate::command("sh").args(["-ec", command]).current_dir(dir).output().expect("run sh");
        assert!(o.status.success(), "{command}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    struct Case {
        dir: PathBuf,
    }

    impl Case {
        /// A repository that pins cargo-binstall, nextest and shellcheck, whose low-disk mode is on.
        fn new(name: &str) -> Self {
            let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("setup-machine").join(name);
            let _ = fs::remove_dir_all(&dir);
            for sub in ["repo/ci", "home", "web", "tmp"] {
                fs::create_dir_all(dir.join(sub)).expect("create dir");
            }
            let log = r#"echo "$(basename "$0") $*" >> "$FAKE_DIR/log"; "#;
            let fake = |name: &str, body: &str| script(&dir.join("bin").join(name), &format!("{log}{body}\n"));
            fake("id", "echo 0");
            fake("dpkg-query", r#"cat "$FAKE_DIR/packages" 2>/dev/null; exit 1"#);
            fake("apt-get", "");
            fake("rustup", "");
            fake("rustc", "echo rustc 9.9.9");
            fake("cargo", r#"echo "jobs=${CARGO_BUILD_JOBS-unset}" >> "$FAKE_DIR/log"; case "$1" in "$FAKE_FAIL") exit 7 ;; esac"#);
            // The file is the argument after -o, the address the last one.
            fake(
                "curl",
                r#"while [ $# -gt 1 ]; do [ "$1" = -o ] && to=$2; shift; done; cp "$FAKE_DIR/web/$(basename "$1")" "$to" || exit 22"#,
            );
            let host = r#"case "$1" in
status) echo "low-disk mode" ;;
enabled) exit "$(cat "$FAKE_DIR/enabled")" ;;
env) printf 'export T_LOW_DISK=1\nexport CARGO_BUILD_JOBS=2\n' ;;
cargo-config) printf '[build]\njobs = 2\n' ;;
esac"#;
            script(&dir.join("repo/scripts/low-disk.sh"), &format!("{log}{host}\n"));
            let c = Self { dir };
            c.set("enabled", "1");
            c.set("repo/rust-toolchain.toml", "[toolchain]\nchannel = \"9.9.9\"\n");
            c.set("repo/ci/tools.txt", "cargo-binstall 9.9.1\ncargo-nextest 9.9.2\nshellcheck 9.9.3 -\ntla2tools 9.9.4 -\n");
            script(&c.dir.join("web/cargo-binstall"), "echo 9.9.1\n");
            script(&c.dir.join("web/shellcheck-v9.9.3/shellcheck"), "printf 'ShellCheck\\nversion: 9.9.3\\n'\n");
            let binstall = format!("cargo-binstall-{CPU}-unknown-linux-musl.tgz");
            let shellcheck = format!("shellcheck-v9.9.3.linux.{CPU}.tar.xz");
            let web = c.dir.join("web");
            // Its name says xz; tar goes by the contents, and the machine that runs the tests may have no xz.
            sh(&web, &format!("tar -czf {binstall} cargo-binstall; tar -czf {shellcheck} shellcheck-v9.9.3"));
            let sum = |file: &str| sh(&web, &format!("sha256sum {file}"))[..64].to_string();
            let listed = format!("cargo-binstall-9.9.1-{CPU}-unknown-linux-musl.tgz");
            c.set("repo/ci/tools.sha256", &format!("{}  {listed}\n{}  {shellcheck}\n", sum(&binstall), sum(&shellcheck)));
            c
        }

        fn set(&self, file: &str, text: &str) {
            fs::write(self.dir.join(file), text).expect("write fixture");
        }

        fn get(&self, file: &str) -> String {
            fs::read_to_string(self.dir.join(file)).unwrap_or_default()
        }

        fn command(&self, args: &[&str]) -> Command {
            let mut cmd = crate::repo_upkeep();
            cmd.arg("setup-machine")
                .arg("--dir")
                .arg(self.dir.join("repo"))
                .args(args)
                .env("PATH", format!("{}:/usr/bin:/bin", self.dir.join("bin").display()))
                .env("HOME", self.dir.join("home"))
                .env("TMPDIR", self.dir.join("tmp"))
                .env("FAKE_DIR", &self.dir)
                .env_remove("CARGO_HOME")
                .env_remove("CARGO_BUILD_JOBS");
            cmd
        }

        fn run(&self, args: &[&str]) -> Output {
            self.command(args).output().expect("run repo-upkeep")
        }

        /// The logged calls of one program.
        fn calls(&self, program: &str) -> Vec<String> {
            self.get("log").lines().filter_map(|l| l.strip_prefix(&format!("{program} "))).map(str::to_string).collect()
        }
    }

    fn code(o: &Output, want: i32) {
        assert_eq!(o.status.code(), Some(want), "{}{}", out(o), err(o));
    }

    fn out(o: &Output) -> String {
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    fn err(o: &Output) -> String {
        String::from_utf8_lossy(&o.stderr).into_owned()
    }

    #[test]
    fn installs_the_pinned_versions_then_builds() {
        let c = Case::new("installs");
        c.set("packages", "git install ok installed\ncurl install ok installed\nunzip deinstall ok config-files\n");
        let o = c.run(&["--test-features", "x/postgres"]);
        code(&o, 0);
        let apt = c.calls("apt-get");
        assert_eq!(
            apt[1..],
            ["update -q", "install -y -q --no-install-recommends build-essential pkg-config ca-certificates xz-utils unzip python3"]
        );
        assert!(c.calls("rustup").iter().any(|l| l.starts_with("toolchain install 9.9.9 ")), "{}", c.get("log"));
        let bin = c.dir.join("home/.cargo/bin");
        assert_eq!(sh(&bin, "./cargo-binstall; ./shellcheck"), "9.9.1\nShellCheck\nversion: 9.9.3\n");
        assert_eq!(
            c.calls("cargo"),
            [
                "binstall -y --locked --disable-telemetry --log-level warn cargo-nextest@9.9.2",
                "fetch --locked",
                "check --workspace --all-targets --locked",
                "nextest run --workspace --locked --no-run --features x/postgres",
            ]
        );
        assert_eq!(c.calls("low-disk.sh"), ["status", "enabled", "preflight"]);
        assert!(!c.dir.join("home/.cargo/config.toml").exists() && !c.dir.join("home/.profile").exists());
        assert!(out(&o).contains("not installed by this command: tla2tools 9.9.4"), "{}", out(&o));
        assert_eq!(fs::read_dir(c.dir.join("tmp")).expect("read tmp").count(), 0, "the scratch folder is left behind");
    }

    #[test]
    fn a_second_run_downloads_nothing() {
        let c = Case::new("second-run");
        code(&c.run(&["--no-warm"]), 0);
        assert_eq!(c.calls("curl").len(), 2);
        code(&c.run(&["--no-warm"]), 0);
        assert_eq!(c.calls("curl").len(), 2, "{}", c.get("log"));
        assert!(!c.get("log").contains("fetch --locked"));
    }

    #[test]
    fn a_wrong_sum_installs_nothing_and_the_other_steps_still_run() {
        let c = Case::new("wrong-sum");
        let sums = c.get("repo/ci/tools.sha256");
        let (first, rest) = sums.split_once('\n').expect("two sums");
        c.set("repo/ci/tools.sha256", &format!("{}{}\n{rest}", "0".repeat(64), &first[64..]));
        let o = c.run(&[]);
        code(&o, 5);
        assert!(err(&o).contains("expected 0000"), "{}", err(&o));
        assert!(err(&o).contains("failed: cargo-binstall."), "{}", err(&o));
        assert!(!c.dir.join("home/.cargo/bin/cargo-binstall").exists());
        assert!(c.dir.join("home/.cargo/bin/shellcheck").exists());
    }

    #[test]
    fn a_build_that_fails_is_not_a_pass() {
        let c = Case::new("build-fails");
        let o = c.command(&[]).env("FAKE_FAIL", "check").output().expect("run repo-upkeep");
        code(&o, 5);
        assert!(err(&o).contains("failed: warm caches."), "{}", err(&o));
    }

    #[test]
    fn low_disk_mode_is_kept_for_later_shells_and_used_for_the_build() {
        let c = Case::new("low-disk");
        c.set("enabled", "0");
        c.set("home/.bashrc", "alias x=y");
        code(&c.run(&[]), 0);
        code(&c.run(&[]), 0);
        assert_eq!(c.get("home/.bashrc"), "alias x=y\nexport T_LOW_DISK=1\n");
        assert_eq!(c.get("home/.profile"), "export T_LOW_DISK=1\n");
        assert!(c.get("home/.cargo/config.toml").ends_with("\n[build]\njobs = 2\n"));
        assert!(c.get("log").contains("cargo fetch --locked\njobs=2\n"), "{}", c.get("log"));
        assert!(c.calls("low-disk.sh").contains(&"prune".to_string()));
    }

    #[test]
    fn low_disk_mode_takes_over_the_scripts_config_and_leaves_anyone_elses() {
        let c = Case::new("config");
        c.set("enabled", "0");
        fs::create_dir_all(c.dir.join("home/.cargo")).expect("create dir");
        c.set(
            "home/.cargo/config.toml",
            "# Written by scripts/cloud-env-setup.sh: low-disk mode (scripts/low-disk.sh).\n[build]\njobs = 9\n",
        );
        code(&c.run(&["--no-warm"]), 0);
        assert!(!c.get("home/.cargo/config.toml").contains("jobs = 9"));
        let own = "[net]\noffline = false\n";
        c.set("home/.cargo/config.toml", own);
        let o = c.run(&["--no-warm"]);
        code(&o, 5);
        assert_eq!(c.get("home/.cargo/config.toml"), own);
        assert!(err(&o).contains("jobs = 2"), "{}", err(&o));
        // The same line in another table sets something else.
        c.set("home/.cargo/config.toml", "[build]\nincremental = false\n[term]\njobs = 2\n");
        let o = c.run(&["--no-warm"]);
        code(&o, 5);
        assert!(err(&o).contains("failed: low-disk mode."), "{}", err(&o));
        // Once they are added by hand, the run passes.
        c.set("home/.cargo/config.toml", &format!("{own}[build]\njobs = 2\n"));
        code(&c.run(&["--no-warm"]), 0);
    }

    #[test]
    fn a_low_disk_command_that_breaks_is_not_read_as_off() {
        let c = Case::new("low-disk-breaks");
        c.set("enabled", "2");
        let o = c.run(&["--no-warm"]);
        code(&o, 5);
        assert!(err(&o).contains("failed: low-disk mode."), "{}", err(&o));
    }

    #[test]
    fn the_prefix_goes_to_ci_setup() {
        let c = Case::new("prefix");
        let o = c.run(&["--low-disk-prefix", "T_"]);
        code(&o, 2);
        assert_eq!(c.get("log"), "", "no ci-setup here, so nothing may run");
        c.set("repo/ci/tools.txt", &format!("{}ci-setup 9.9.5 -\n", c.get("repo/ci/tools.txt")));
        script(&c.dir.join("repo/scripts/ci/ci-setup.sh"), "echo \"ci-setup $*\" >> \"$FAKE_DIR/log\"; [ \"$4\" != enabled ]\n");
        code(&c.run(&["--no-warm", "--low-disk-prefix", "T_"]), 0);
        assert_eq!(c.calls("ci-setup"), ["host --prefix T_ status", "host --prefix T_ enabled"]);
    }

    #[test]
    fn plan_runs_nothing() {
        let c = Case::new("plan");
        let o = c.run(&["--plan", "--desktop"]);
        code(&o, 0);
        for want in ["libwayland-dev", "rust 9.9.9", "cargo-binstall 9.9.1", "cargo-nextest 9.9.2 (cargo binstall)", "shellcheck 9.9.3"] {
            assert!(out(&o).contains(want), "{want}: {}", out(&o));
        }
        assert_eq!(c.get("log"), "");
        assert_eq!(fs::read_dir(c.dir.join("home")).expect("read home").count(), 0);
    }

    #[test]
    fn a_missing_file_or_sum_stops_before_anything_changes() {
        let c = Case::new("bad-input");
        c.set("repo/ci/tools.sha256", "");
        let o = c.run(&[]);
        code(&o, 3);
        assert!(err(&o).contains("no SHA-256 for cargo-binstall-9.9.1") && err(&o).contains("nothing was changed"), "{}", err(&o));
        fs::remove_file(c.dir.join("repo/ci/tools.txt")).expect("remove tools.txt");
        code(&c.run(&["--plan"]), 3);
        assert_eq!(c.get("log"), "");
    }
}

/// `worktree` on real repositories: an `origin` and a clone of it.
mod worktree {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = crate::command("git")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
            .args(["-c", "init.defaultBranch=main"])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    struct Case {
        dir: PathBuf,
    }

    impl Case {
        fn new(name: &str) -> Self {
            let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("worktree").join(name);
            let _ = fs::remove_dir_all(&dir);
            let origin = dir.join("origin");
            fs::create_dir_all(&origin).expect("mkdir");
            git(&origin, &["init", "-q"]);
            fs::write(origin.join(".gitignore"), "target/\n").expect("write");
            git(&origin, &["add", "-A"]);
            git(&origin, &["commit", "-qm", "first"]);
            git(&dir, &["clone", "-q", "origin", "tool"]);
            // Newer than the clone: only a fetch sees it.
            git(&origin, &["commit", "-q", "--allow-empty", "-m", "second"]);
            Self { dir }
        }

        fn tool(&self) -> PathBuf {
            self.dir.join("tool")
        }

        fn folder(&self, name: &str) -> PathBuf {
            self.dir.join("tool.worktrees").join(name)
        }

        fn head(&self) -> String {
            git(&self.dir.join("origin"), &["rev-parse", "HEAD"])
        }

        fn command(&self, args: &[&str]) -> Command {
            let mut cmd = crate::repo_upkeep();
            cmd.arg("worktree").args(args).current_dir(self.tool()).env_remove("CARGO_TARGET_DIR").env_remove("CARGO_BUILD_TARGET_DIR");
            cmd
        }

        /// Runs `worktree`, checks what it exits with, and gives what it printed.
        fn run(&self, code: i32, args: &[&str]) -> String {
            exits(code, &self.command(args).output().expect("run repo-upkeep"))
        }

        /// The folders git knows and the branches there are: what a refusal must leave alone.
        fn state(&self) -> String {
            git(&self.tool(), &["worktree", "list", "--porcelain"]) + &git(&self.tool(), &["branch", "-v"])
        }

        fn refused(&self, code: i32, args: &[&str], why: &str) {
            let before = self.state();
            let said = self.run(code, args);
            assert!(said.contains(why), "{said}");
            assert_eq!(self.state(), before);
        }
    }

    fn exits(code: i32, out: &Output) -> String {
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.status.code(), Some(code), "{said}");
        said
    }

    #[test]
    fn add_makes_a_folder_on_a_new_branch_from_the_fetched_base() {
        let c = Case::new("add");
        let said = c.run(0, &["add", "work/8"]);
        let dir = c.folder("work/8");
        assert!(said.contains(&format!("worktree: {}\n", dir.display())), "{said}");
        assert!(!said.contains("warning"), "{said}");
        if cfg!(target_os = "macos") {
            assert!(said.contains(&format!("hint: add {} to System Settings", c.dir.join("tool.worktrees").display())), "{said}");
        }
        assert_eq!(git(&dir, &["branch", "--show-current"]), "work/8");
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]), c.head());
        assert_eq!(git(&dir, &["for-each-ref", "--format=%(upstream)", "refs/heads/work/8"]), "", "tracks its base");
    }

    #[test]
    fn from_inside_a_worktree_the_next_folder_is_beside_it() {
        let c = Case::new("inside");
        c.run(0, &["add", "one"]);
        exits(0, &c.command(&["add", "two"]).current_dir(c.folder("one")).output().expect("run"));
        assert!(c.folder("two").is_dir());
    }

    #[test]
    fn root_and_base_are_taken_from_the_command_line() {
        let c = Case::new("root");
        let first = git(&c.tool(), &["rev-parse", "HEAD"]);
        c.run(0, &["add", "x", "--root", "../elsewhere", "--base", "main"]);
        assert_eq!(git(&c.dir.join("elsewhere/x"), &["rev-parse", "HEAD"]), first);
    }

    #[test]
    fn a_shared_target_folder_is_warned_about() {
        let c = Case::new("shared-target");
        let said = exits(0, &c.command(&["add", "x"]).env("CARGO_TARGET_DIR", c.dir.join("t")).output().expect("run"));
        assert!(said.contains("warning: CARGO_TARGET_DIR is set"), "{said}");
    }

    #[test]
    fn add_refuses_what_exists_and_what_it_cannot_name() {
        let c = Case::new("add-refused");
        git(&c.tool(), &["branch", "taken"]);
        c.refused(7, &["add", "taken"], "already exists");
        fs::create_dir_all(c.folder("there")).expect("mkdir");
        c.refused(7, &["add", "there"], "already exists");
        for name in ["../out", "a b", "a.lock", "/abs", "a//b"] {
            c.refused(2, &["add", name], "can't be a branch name");
        }
        c.refused(3, &["add", "x", "--base", "no-such"], "no commit no-such");
        c.refused(4, &["add", "x", "--base", "origin/no-such"], "cannot fetch origin/no-such");
        assert!(!c.folder("x").exists());
    }

    #[test]
    fn outside_a_repository_is_an_error() {
        let c = Case::new("outside");
        for args in [["add", "x"], ["remove", "x"]] {
            let mut cmd = c.command(&args);
            cmd.current_dir(&c.dir);
            let said = exits(3, &cmd.output().expect("run"));
            assert!(said.contains("not a git repository"), "{said}");
        }
    }

    #[test]
    fn reuse_keeps_the_folder_its_build_output_and_the_old_branch() {
        let c = Case::new("reuse");
        c.run(0, &["add", "old"]);
        let dir = c.folder("old");
        git(&dir, &["commit", "-q", "--allow-empty", "-m", "not merged"]);
        let old = git(&dir, &["rev-parse", "HEAD"]);
        fs::create_dir(dir.join("target")).expect("mkdir");
        fs::write(dir.join("target/warm"), "").expect("write");
        let said = c.run(0, &["add", "new", "--reuse", "old"]);
        assert!(said.contains(&format!("worktree: {}\n", dir.display())), "{said}");
        assert_eq!(git(&dir, &["branch", "--show-current"]), "new");
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]), c.head());
        assert!(dir.join("target/warm").exists());
        assert_eq!(git(&c.tool(), &["rev-parse", "old"]), old);

        // The folder is now called `old` and holds `new`: only the branch finds it, and nothing goes inside it.
        git(&c.tool(), &["branch", "-qD", "old"]);
        c.refused(7, &["add", "old/deeper"], "inside the worktree");
        c.refused(3, &["remove", "old"], "no worktree has the branch old");
        c.run(0, &["remove", "new"]);
        assert!(!dir.exists());
    }

    #[test]
    fn reuse_refuses_a_folder_with_changes_and_a_branch_that_exists() {
        let c = Case::new("reuse-refused");
        c.run(0, &["add", "old"]);
        git(&c.tool(), &["branch", "taken"]);
        c.refused(7, &["add", "taken", "--reuse", "old"], "already exists");
        c.refused(3, &["add", "new", "--reuse", "no-such"], "no worktree has the branch no-such");
        c.refused(7, &["add", "new", "--reuse", "main"], "main checkout");
        fs::write(c.folder("old").join("note"), "x").expect("write");
        c.refused(7, &["add", "new", "--reuse", "old"], "uncommitted changes");
    }

    #[test]
    fn remove_takes_the_folder_and_keeps_the_branch() {
        let c = Case::new("remove");
        c.run(0, &["add", "work/8"]);
        c.run(0, &["add", "work/9"]);
        fs::create_dir(c.folder("work/8/target")).expect("mkdir");
        let said = c.run(0, &["remove", "work/8"]);
        assert!(said.contains("kept: the branch work/8"), "{said}");
        assert!(!c.folder("work/8").exists());
        assert!(c.folder("work/9").is_dir());
        git(&c.tool(), &["rev-parse", "--verify", "work/8"]);
        c.run(0, &["remove", "work/9"]);
        assert!(!c.folder("work").exists(), "an empty folder is left behind");
        assert!(c.folder("").is_dir());
    }

    #[test]
    fn remove_refuses_what_would_lose_work() {
        let c = Case::new("remove-refused");
        c.refused(3, &["remove", "no-such"], "no worktree has the branch no-such");
        c.refused(7, &["remove", "main"], "main checkout");
        c.run(0, &["add", "x"]);
        git(&c.tool(), &["worktree", "lock", "../tool.worktrees/x"]);
        c.refused(7, &["remove", "x"], "is locked");
        git(&c.tool(), &["worktree", "unlock", "../tool.worktrees/x"]);
        // Untracked files count, also for a user who hides them.
        git(&c.tool(), &["config", "status.showUntrackedFiles", "no"]);
        fs::write(c.folder("x").join("note"), "x").expect("write");
        c.refused(7, &["remove", "x"], "uncommitted changes");
        assert!(c.folder("x").join("note").exists());
    }

    #[test]
    fn remove_forgets_a_folder_deleted_by_hand() {
        let c = Case::new("remove-gone");
        c.run(0, &["add", "x"]);
        fs::remove_dir_all(c.folder("x")).expect("rm");
        c.run(0, &["remove", "x"]);
        assert!(!c.state().contains("tool.worktrees/x"));
    }

    #[test]
    fn head_as_the_base_is_the_folder_the_command_runs_in() {
        let c = Case::new("base-head");
        c.run(0, &["add", "one"]);
        c.run(0, &["add", "old"]);
        let one = c.folder("one");
        git(&one, &["commit", "-q", "--allow-empty", "-m", "own"]);
        let own = git(&one, &["rev-parse", "HEAD"]);
        for args in [&["add", "two", "--base", "HEAD"][..], &["add", "three", "--reuse", "old", "--base", "HEAD"]] {
            exits(0, &c.command(args).current_dir(&one).output().expect("run"));
            assert_eq!(git(&c.tool(), &["rev-parse", args[1]]), own);
        }
    }

    #[test]
    fn a_failed_add_says_which_branch_it_left_and_how_to_clear_it() {
        let c = Case::new("add-failed");
        fs::write(c.dir.join("file"), "").expect("write");
        let said = c.run(5, &["add", "x", "--root", "../file"]);
        assert!(said.contains("git branch -D x"), "{said}");
        git(&c.tool(), &["branch", "-D", "x"]);
        c.run(0, &["add", "x"]);
    }

    #[test]
    fn a_failing_hook_leaves_a_folder_that_is_named() {
        use std::os::unix::fs::PermissionsExt;
        let c = Case::new("hook-failed");
        let hook = c.tool().join(".git/hooks/post-checkout");
        fs::create_dir_all(hook.parent().expect("parent")).expect("mkdir");
        fs::write(&hook, "#!/bin/sh\nexit 1\n").expect("write");
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("chmod");
        let said = c.run(5, &["add", "x"]);
        assert!(said.contains("the branch x was made and is checked out in"), "{said}");
    }

    #[test]
    fn a_root_inside_a_worktree_is_refused() {
        let c = Case::new("root-inside");
        c.run(0, &["add", "one"]);
        for root in ["../tool.worktrees/one", "../tool.worktrees/one/deeper"] {
            c.refused(7, &["add", "x", "--root", root], "inside the worktree");
        }
        c.run(0, &["add", "x", "--root", "inside-main"]);
    }

    #[test]
    fn a_folder_that_lost_its_git_file_never_stands_for_the_main_checkout() {
        let c = Case::new("lost-git-file");
        c.run(0, &["add", "old", "--root", "trees"]);
        let dir = c.tool().join("trees/old");
        // Deleted by hand, then made again by a build. From here git finds the main checkout, which is clean.
        fs::remove_dir_all(&dir).expect("rm");
        fs::create_dir_all(dir.join("target")).expect("mkdir");
        fs::write(dir.join("target/warm"), "").expect("write");
        assert_eq!(git(&dir, &["status", "--porcelain"]), "");
        c.refused(3, &["add", "new", "--reuse", "old"], "is not a worktree any more");
        c.refused(3, &["remove", "old"], "is not a worktree any more");
        assert_eq!(git(&c.tool(), &["branch", "--show-current"]), "main");
        assert!(dir.join("target/warm").exists());
    }

    #[test]
    fn head_is_not_a_branch_name() {
        Case::new("named-head").refused(2, &["add", "HEAD"], "can't be a branch name");
    }

    #[test]
    fn without_git_nothing_can_be_read() {
        let c = Case::new("no-git");
        let said = exits(4, &c.command(&["add", "x"]).env("PATH", c.dir.join("empty")).output().expect("run"));
        assert!(said.contains("cannot run git"), "{said}");
    }
}
