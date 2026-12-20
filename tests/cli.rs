//! Runs the built binary the way CI does.

use std::process::Command;

#[test]
fn prints_its_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_repo-upkeep")).arg("--version").output().expect("run repo-upkeep");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), concat!("repo-upkeep ", env!("CARGO_PKG_VERSION")));
}

#[test]
fn doing_nothing_is_not_a_pass() {
    let out = Command::new(env!("CARGO_BIN_EXE_repo-upkeep")).output().expect("run repo-upkeep");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("nothing was done"));
}

/// `labels` against a fake `gh` that serves pages from files and logs what it is asked to change.
mod labels {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    /// Serves `page-N` as `gh --jq` would print it (`after-page-N` once a write was made), fails a read of page N if
    /// `read-fail-N` exists, and fails any write whose arguments contain the text of `fail-on`.
    const FAKE_GH: &str = r#"#!/bin/sh
PATH=/usr/bin:/bin
dir=$FAKE_DIR
echo "$*" >> "$dir/log"
echo "GH_HOST=${GH_HOST-unset} GH_REPO=${GH_REPO-unset}" >> "$dir/env"
n=
for a in "$@"; do
  case $a in *'&page='*) n=${a##*&page=} ;; esac
done
if [ -n "$n" ]; then
  if [ -f "$dir/read-fail-$n" ]; then cat "$dir/read-fail-$n" >&2; exit 1; fi
  if [ -f "$dir/writes" ] && [ -f "$dir/after-page-$n" ]; then cat "$dir/after-page-$n"; exit 0; fi
  if [ -f "$dir/page-$n" ]; then cat "$dir/page-$n"; fi
  exit 0
fi
echo "$*" >> "$dir/writes"
if [ -f "$dir/fail-on" ]; then
  case "$*" in *"$(cat "$dir/fail-on")"*) echo "gh: Forbidden (HTTP 403)" >&2; exit 1 ;; esac
fi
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
            Command::new(env!("CARGO_BIN_EXE_repo-upkeep"))
                .arg("labels")
                .args(if args.contains(&"--repo") { &[][..] } else { &["--repo", "o/r"][..] })
                .arg("--file")
                .arg(self.dir.join("labels.tsv"))
                .args(args)
                .env("PATH", self.dir.join("bin"))
                .env("FAKE_DIR", &self.dir)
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
        let o = Command::new(env!("CARGO_BIN_EXE_repo-upkeep"))
            .args(["labels", "--repo", "o/r", "--apply", "--file"])
            .arg(f.dir.join("labels.tsv"))
            .env("PATH", f.dir.join("bin"))
            .env("FAKE_DIR", &f.dir)
            .env("GH_HOST", "other.example")
            .env("GH_REPO", "x/y")
            .output()
            .expect("run");
        let stdout = out(&o);
        assert_eq!(o.status.code(), Some(6), "{stdout}{}", err(&o));
        let log = f.log();
        assert!(log.lines().count() >= 4, "{log}");
        for line in log.lines() {
            assert!(line.starts_with("api --hostname github.com "), "{line}");
        }
        assert!(f.writes().contains("POST"), "{}", f.writes());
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
        let git = |args: &[&str]| assert!(Command::new("git").args(args).current_dir(&work).status().expect("git").success());
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "https://other.example/x@github.com/o/r"]);
        let o = Command::new(env!("CARGO_BIN_EXE_repo-upkeep"))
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
        assert!(w.contains("--method POST --silent repos/o/r/labels -f name=new-one -f color=111111 -f description=New"), "{w}");
        assert_eq!(w.lines().count(), 1, "only the missing label is written: {w}");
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
        assert!(w.contains("--method PATCH --silent repos/o/r/labels/Bug -f color=d73a4a -f description=Something is broken"), "{w}");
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
        assert!(s.contains("1 to create, 1 to change, 1 already match, 1 only on GitHub"), "{s}");
        assert_eq!(f.writes(), "");
    }

    #[test]
    fn reads_every_page() {
        let f = Fake::new("pages");
        f.set("page-1", "bug\td73a4a\tSomething is broken\n")
            .set("page-2", "blocked\tb60205\tWaits\n")
            .set("page-3", "new-one\t111111\tNew\nextra\t222222\t\n");
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
        assert!(out(&o).contains("1 only on GitHub"), "{}", out(&o));
        assert!(f.log().contains("page=4"), "reads until an empty page: {}", f.log());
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
        f.set("page-1", ALL_THREE).set("read-fail-2", "gh: Bad Gateway (HTTP 502)\n");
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
        f.set("read-fail-2", "gh: \u{1b}[31mboom\n");
        let o = f.run(&[]);
        assert_eq!(o.status.code(), Some(4));
        assert!(!err(&o).contains('\u{1b}'), "{:?}", err(&o));
        std::fs::remove_file(f.dir.join("read-fail-2")).expect("remove");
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
            assert!(Command::new("git").args(args).current_dir(&work).status().expect("git").success());
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "https://user:token@github.com/tinkworks/example.git"]);
        let o = Command::new(env!("CARGO_BIN_EXE_repo-upkeep"))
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
