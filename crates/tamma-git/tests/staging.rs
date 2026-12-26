//! [`nested::stage`] must stage exactly what `git add` does: a difference would silently change
//! what people commit. Every case runs for `--update` and `-A`, without nested repositories and
//! with two tracked ones beside it whose own filter must not run, and compares the whole index
//! (names, modes, ids, flags) with what plain `git add` makes of a copy.
#![cfg(unix)]
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use tamma_git::nested::{stage, Stage};
use tamma_git::Git;

/// The person's own settings for a case ([`Base::person`]), else none.
fn global(dir: &Path) -> PathBuf {
    dir.ancestors()
        .map(|d| d.join("person.gitconfig"))
        .find(|p| p.is_file())
        .unwrap_or_else(|| "/dev/null".into())
}

fn try_git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .current_dir(dir)
        // Git's own clean-up runs on after the command and changes files a case is copying.
        .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", global(dir))
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = try_git(dir, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {err}");
    out.stdout
}

fn write(dir: &Path, name: &str, bytes: &[u8]) {
    write_raw(dir, name.as_bytes(), bytes);
}

fn write_raw(dir: &Path, name: &[u8], bytes: &[u8]) {
    let path = dir.join(OsStr::from_bytes(name));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn mode(dir: &Path, name: &str, mode: u32) {
    std::fs::set_permissions(dir.join(name), PermissionsExt::from_mode(mode)).unwrap();
}

fn remove(dir: &Path, name: &str) {
    let path = dir.join(name);
    if path.is_dir() {
        std::fs::remove_dir_all(path).unwrap();
    } else {
        std::fs::remove_file(path).unwrap();
    }
}

fn rename(dir: &Path, from: &str, to: &str) {
    std::fs::rename(dir.join(from), dir.join(to)).unwrap();
}

/// A repository of its own at `name`, with one commit.
fn nested(dir: &Path, name: &str) -> PathBuf {
    let n = dir.join(name);
    std::fs::create_dir_all(&n).unwrap();
    git(&n, &["init", "-q"]);
    write(&n, "f", b"f");
    git(&n, &["add", "-A"]);
    git(&n, &["commit", "-q", "-m", "nested"]);
    n
}

fn move_commit(nested: &Path) {
    git(nested, &["commit", "-q", "--allow-empty", "-m", "moved"]);
}

/// The fixture a case builds on: [`Base::commit`] commits what is there, and with it the nested
/// repositories the case runs beside.
struct Base {
    dir: PathBuf,
    beside: bool,
}

impl Base {
    fn commit(&self) -> &Path {
        let d = &self.dir;
        for f in ["a", "b c", "gone", "m"] {
            if !d.join(f).exists() {
                write(d, f, f.as_bytes());
            }
        }
        if self.beside {
            nested(d, "in/same");
            nested(d, "moved :(x)*");
        }
        git(d, &["add", "-A"]);
        git(d, &["commit", "-q", "-m", "base"]);
        if self.beside {
            move_commit(&d.join("moved :(x)*"));
        }
        d
    }

    fn config(&self, key: &str, value: &str) {
        git(&self.dir, &["config", key, value]);
    }

    /// A setting of the person's own. Tamma runs no filter the repository names.
    fn person(&self, key: &str, value: &str) {
        let file = self.dir.with_file_name("person.gitconfig");
        git(
            &self.dir,
            &["config", "--file", file.to_str().unwrap(), key, value],
        );
    }
}

type Case = (&'static str, fn(&Base));

const CASES: &[Case] = &[
    ("deleted files and folders", |b| {
        write(&b.dir, "dir/x", b"x");
        let d = b.commit();
        remove(d, "gone");
        remove(d, "dir");
    }),
    ("mode changes", |b| {
        let d = b.commit();
        mode(d, "m", 0o755);
        write(d, "new", b"new");
        mode(d, "new", 0o755);
    }),
    ("mode changes with core.fileMode off", |b| {
        b.config("core.fileMode", "false");
        let d = b.commit();
        mode(d, "m", 0o755);
        write(d, "new", b"new");
        mode(d, "new", 0o755);
    }),
    ("symlinks", |b| {
        symlink("a", b.dir.join("moved-link")).unwrap();
        symlink("a", b.dir.join("link-to-file")).unwrap();
        let d = b.commit();
        remove(d, "moved-link");
        symlink("m", d.join("moved-link")).unwrap();
        remove(d, "link-to-file");
        write(d, "link-to-file", b"file");
        remove(d, "m");
        symlink("nowhere", d.join("m")).unwrap();
        symlink("/absolute", d.join("new-link")).unwrap();
    }),
    ("a folder replaced by a symlink", |b| {
        write(&b.dir, "dir/x", b"x");
        write(&b.dir, "other/x", b"x");
        let d = b.commit();
        remove(d, "dir");
        symlink("other", d.join("dir")).unwrap();
    }),
    ("a rename that differs only in case", |b| {
        write(&b.dir, "Case.txt", b"case");
        let d = b.commit();
        rename(d, "Case.txt", "case.txt");
    }),
    ("a case-only rename, edited", |b| {
        write(&b.dir, "Case.txt", b"case");
        let d = b.commit();
        rename(d, "Case.txt", "case.txt");
        write(d, "case.txt", b"edited");
    }),
    ("a case-only folder rename with a new file", |b| {
        write(&b.dir, "Dir/x", b"x");
        let d = b.commit();
        rename(d, "Dir", "between");
        rename(d, "between", "dir");
        write(d, "dir/new", b"new");
    }),
    ("a case-only rename with core.ignoreCase off", |b| {
        write(&b.dir, "Case.txt", b"case");
        let d = b.commit();
        rename(d, "Case.txt", "case.txt");
        b.config("core.ignoreCase", "false");
    }),
    ("ignored files, tracked and not", |b| {
        write(&b.dir, "t.log", b"1");
        write(&b.dir, "gone.log", b"1");
        write(&b.dir, "ignored/t", b"1");
        let d = b.commit();
        write(d, ".gitignore", b"*.log\nignored/\n");
        write(d, "t.log", b"edited");
        write(d, "ignored/t", b"edited");
        remove(d, "gone.log");
        write(d, "new.log", b"new");
        write(d, "ignored/new", b"new");
    }),
    ("odd names", |b| {
        write(&b.dir, "tracked\nname", b"1");
        let d = b.commit();
        write(d, "tracked\nname", b"edited");
        write(d, "b c", b"edited");
        let new = [
            " lead",
            "trail ",
            "q\"uo\\te",
            "tab\t",
            "*[a]?",
            ":(top)x",
            ":!a",
            "-dash",
            "new\nline",
            "\u{e9}",
            "e\u{301}x",
        ];
        for name in new {
            write(d, name, b"new");
        }
        // macOS refuses such a name.
        #[cfg(target_os = "linux")]
        {
            write_raw(d, b"latin1-\xe9", b"new");
            write_raw(d, b"dir-\xff/\xfe\n", b"new");
        }
    }),
    ("a sparse checkout (cone)", |b| sparse(b, "--cone", "in")),
    ("a sparse checkout (patterns)", |b| {
        sparse(b, "--no-cone", "/in/")
    }),
    ("a sparse checkout, edits inside it only", |b| {
        write(&b.dir, "in/x", b"1");
        write(&b.dir, "out/x", b"1");
        let d = b.commit();
        git(d, &["sparse-checkout", "set", "--cone", "in"]);
        write(d, "in/x", b"edited");
        write(d, "in/new", b"new");
    }),
    ("a nested repository outside the sparse checkout", |b| {
        nested(&b.dir, "out/n");
        write(&b.dir, "in/x", b"1");
        let d = b.commit();
        git(d, &["sparse-checkout", "set", "--cone", "in"]);
        let _ = std::fs::remove_dir_all(d.join("out"));
        move_commit(&nested(d, "out/n"));
    }),
    ("skip-worktree and assume-unchanged", |b| {
        let d = b.commit();
        git(d, &["update-index", "--skip-worktree", "a"]);
        git(d, &["update-index", "--assume-unchanged", "m"]);
        write(d, "a", b"edited");
        write(d, "m", b"edited");
        remove(d, "gone");
    }),
    ("intent to add", |b| {
        let d = b.commit();
        for f in ["i1", "i2", "i3"] {
            write(d, f, b"new");
        }
        write(d, "empty", b"");
        git(d, &["add", "-N", "i1", "i2", "empty"]);
        remove(d, "i2");
    }),
    ("a clean filter", |b| {
        write(&b.dir, ".gitattributes", b"*.up filter=up\n");
        write(&b.dir, "x.up", b"abc");
        b.person("filter.up.clean", "printf '%s:' %f; tr a-z A-Z");
        b.person("filter.up.required", "true");
        let d = b.commit();
        write(d, "x.up", b"abcd");
        write(d, "sub/n w.up", b"new");
    }),
    ("a required filter that fails", |b| {
        write(&b.dir, ".gitattributes", b"*.up filter=up\n");
        b.person("filter.up.clean", "false");
        b.person("filter.up.required", "true");
        let d = b.commit();
        write(d, "new.up", b"new");
        write(d, "a", b"edited");
    }),
    ("core.autocrlf", |b| {
        b.config("core.autocrlf", "true");
        write(&b.dir, "crlf", b"1\r\n2\r\n");
        let d = b.commit();
        write(d, "crlf", b"1\r\n3\r\n");
        write(d, "new", b"1\r\n2\r\n");
        write(d, "a", b"mixed\r\nends\n");
        write(d, "binary", b"\0\r\n");
    }),
    ("CRLF committed before core.autocrlf", |b| {
        write(&b.dir, "crlf", b"1\r\n");
        let d = b.commit();
        b.config("core.autocrlf", "input");
        write(d, "crlf", b"1\r\n2\r\n");
        write(d, "new", b"1\r\n");
    }),
    ("core.safecrlf", |b| {
        let d = b.commit();
        b.config("core.autocrlf", "input");
        b.config("core.safecrlf", "true");
        write(d, "new", b"1\r\n");
    }),
    ("text attributes", |b| {
        write(&b.dir, "crlf", b"1\r\n");
        let d = b.commit();
        write(
            d,
            ".gitattributes",
            b"* text=auto\n*.w text eol=crlf\n*.b -text\n*.i ident\n*.u text working-tree-encoding=UTF-16LE\n",
        );
        for name in ["n.w", "n.b", "crlf"] {
            write(d, name, b"1\r\n2\r\n");
        }
        write(d, "n.i", b"$Id: 1$\n");
        write(d, "n.u", b"h\0i\0\n\0");
    }),
    ("nested repositories added for the first time", |b| {
        let d = b.commit();
        nested(d, "new-nested");
        nested(d, "deep/new nested");
    }),
    ("a nested repository with no commit", |b| {
        let d = b.commit();
        std::fs::create_dir(d.join("unborn")).unwrap();
        git(&d.join("unborn"), &["init", "-q"]);
        write(d, "unborn/f", b"f");
        write(d, "a", b"edited");
    }),
    ("nested repositories removed", |b| {
        nested(&b.dir, "n1");
        nested(&b.dir, "n2");
        let d = b.commit();
        remove(d, "n1");
        remove(d, "n2");
        std::fs::create_dir(d.join("n2")).unwrap();
    }),
    ("a nested repository replaced by a file", |b| {
        nested(&b.dir, "n");
        let d = b.commit();
        remove(d, "n");
        write(d, "n", b"file");
    }),
    ("a nested repository that became a plain folder", |b| {
        nested(&b.dir, "n");
        let d = b.commit();
        remove(d, "n/.git");
    }),
    ("a file replaced by a nested repository", |b| {
        write(&b.dir, "n", b"file");
        let d = b.commit();
        remove(d, "n");
        nested(d, "n");
    }),
    ("a folder replaced by a nested repository", |b| {
        write(&b.dir, "n/f", b"file");
        let d = b.commit();
        remove(d, "n");
        nested(d, "n");
    }),
    ("a nested repository whose folder became a symlink", |b| {
        nested(&b.dir, "parent/n");
        write(&b.dir, "other/x", b"x");
        let d = b.commit();
        remove(d, "parent");
        symlink("other", d.join("parent")).unwrap();
    }),
    ("a nested repository renamed only in case", |b| {
        nested(&b.dir, "Nested");
        let d = b.commit();
        rename(d, "Nested", "nested");
    }),
    ("nested repositories with odd names", |b| {
        let names = ["a:b", "x\ny", ":(top)z", "q\\e ", "*"];
        for n in names {
            nested(&b.dir, n);
        }
        write(&b.dir, "a:bc", b"1");
        let d = b.commit();
        for n in names {
            move_commit(&d.join(n));
        }
        write(d, "a:bc", b"edited");
    }),
    ("files and folders trading places", |b| {
        write(&b.dir, "x/y/z", b"1");
        let d = b.commit();
        remove(d, "x");
        write(d, "x", b"file");
        remove(d, "a");
        write(d, "a/in/q", b"1");
    }),
    ("unmerged files", |b| {
        let d = b.commit();
        git(d, &["checkout", "-q", "-b", "other"]);
        write(d, "a", b"theirs");
        write(d, "gone", b"theirs");
        git(d, &["commit", "-q", "-m", "theirs", "--", "a", "gone"]);
        git(d, &["checkout", "-q", "main"]);
        write(d, "a", b"ours");
        remove(d, "gone");
        git(d, &["commit", "-q", "-m", "ours", "--", "a", "gone"]);
        assert!(!try_git(d, &["merge", "-q", "other"]).status.success());
    }),
    ("nothing committed yet", |b| write(&b.dir, "a", b"a")),
    ("nothing changed", |b| {
        b.commit();
    }),
];

fn sparse(b: &Base, kind: &str, pattern: &str) {
    write(&b.dir, "in/x", b"1");
    write(&b.dir, "out/x", b"1");
    let d = b.commit();
    git(d, &["sparse-checkout", "set", kind, pattern]);
    write(d, "in/x", b"edited");
    write(d, "in/new", b"new");
    write(d, "out/x", b"edited");
    write(d, "out/new", b"new");
    write(d, "a", b"edited");
}

/// Gives every nested repository below `dir` a filter of its own that leaves `ran` behind, and
/// its files a new time so a look inside has to run it. The number armed.
fn arm(dir: &Path, ran: &Path) -> usize {
    let mut armed = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name() == Some(OsStr::new(".git")) || path.is_symlink() || !path.is_dir() {
            continue;
        }
        if path.join(".git").is_dir() {
            let program = format!("touch '{}'; cat", ran.display());
            git(&path, &["config", "filter.own.clean", &program]);
            write(&path, ".git/info/attributes", b"* filter=own\n");
            let file = std::fs::File::options().write(true).open(path.join("f"));
            file.unwrap()
                .set_modified(SystemTime::now() + Duration::from_secs(3600))
                .unwrap();
            armed += 1;
        }
        armed += arm(&path, ran);
    }
    armed
}

/// The whole index: flags, modes, ids and names, and what intent-to-add entries look like.
fn index(dir: &Path) -> Vec<String> {
    let diff = [
        "diff",
        "--cached",
        "--raw",
        "-z",
        "--no-abbrev",
        "--ignore-submodules=dirty",
    ];
    [&["ls-files", "-z", "--stage", "-v"][..], &diff]
        .iter()
        .flat_map(|args| {
            let out = git(dir, args);
            let lines = out.split(|b| *b == 0);
            lines
                .map(|l| l.escape_ascii().to_string())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn check(case: &Case, beside: bool, what: Stage) {
    let (name, build) = case;
    let label = format!("{name} (nested beside: {beside}, {what:?})");
    let tmp = tempfile::tempdir().unwrap();
    let (plain, ours) = (&tmp.path().join("plain"), &tmp.path().join("ours"));
    std::fs::create_dir(plain).unwrap();
    git(plain, &["init", "-q", "-b", "main"]);
    build(&Base {
        dir: plain.clone(),
        beside,
    });
    // A copy that keeps times and modes, so both start from the same index.
    let copied = Command::new("cp").arg("-Rp").args([plain, ours]).status();
    assert!(copied.unwrap().success());

    let args: &[&str] = match what {
        Stage::Tracked => &["add", "--update"],
        Stage::All => &["add", "-A", "--", "."],
    };
    let added = try_git(plain, args);
    let ran = tmp.path().join("ran");
    let armed = arm(ours, &ran);
    assert!(
        !beside || armed >= 2 || name.contains("nothing committed"),
        "{label}"
    );
    let _ = std::fs::remove_file(&ran);
    let git_bin = Git::system()
        .unwrap()
        .with_env("GIT_CONFIG_NOSYSTEM", "1")
        .with_env("GIT_CONFIG_GLOBAL", global(ours));
    let staged = stage(&git_bin, ours, None, what);

    assert!(!ran.exists(), "{label}: a nested repository's filter ran");
    assert_eq!(
        staged.is_ok(),
        added.status.success(),
        "{label}: {staged:?}"
    );
    if added.status.success() {
        assert_eq!(index(ours), index(plain), "{label}");
    }
}

fn check_all(beside: bool, what: Stage) {
    for case in CASES {
        check(case, beside, what);
    }
}

#[test]
fn staging_tracked_files_matches_git_add_update() {
    check_all(false, Stage::Tracked);
}

#[test]
fn staging_everything_matches_git_add_all() {
    check_all(false, Stage::All);
}

#[test]
fn staging_tracked_files_beside_nested_repositories_matches_git_add_update() {
    check_all(true, Stage::Tracked);
}

#[test]
fn staging_everything_beside_nested_repositories_matches_git_add_all() {
    check_all(true, Stage::All);
}

/// Into another index file, as a turn snapshot does: the checkout's own stays as it was.
#[test]
fn staging_into_another_index_leaves_the_checkouts_own() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("repo");
    std::fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    let base = Base {
        dir: dir.clone(),
        beside: true,
    };
    base.commit();
    write(&dir, "a", b"edited");
    let before = index(&dir);
    let other = tmp.path().join("index");
    std::fs::copy(dir.join(".git/index"), &other).unwrap();

    let system = Git::system().unwrap();
    stage(&system, &dir, Some(&other), Stage::All).unwrap();
    assert_eq!(index(&dir), before);
    let tree = system.cmd(&dir).index_file(&other).arg("write-tree").run();
    git(&dir, &["add", "-A"]);
    let expected = git(&dir, &["write-tree"]);
    assert_eq!(
        tree.unwrap().text(),
        String::from_utf8(expected).unwrap().trim()
    );
}
