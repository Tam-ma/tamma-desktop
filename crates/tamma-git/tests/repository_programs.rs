//! A repository's own settings start no program in Tamma's git. Each setting names a stand-in
//! that only writes a marker file; plain git shows first that the stand-in works.
#![cfg(unix)]
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_core::spawn_retry::write_executable;
use tamma_git::program_answers::{keep_in, Answer, Standing, State};
use tamma_git::runner::Git;
use tamma_git::{CheckoutMode, CreateRequest, GitError, Workspace, WorkspaceConfig};

struct Fx {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    global: PathBuf,
}

const NAME: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "Test"),
    ("GIT_AUTHOR_EMAIL", "test@example.invalid"),
    ("GIT_COMMITTER_NAME", "Test"),
    ("GIT_COMMITTER_EMAIL", "test@example.invalid"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_TERMINAL_PROMPT", "0"),
];

impl Fx {
    fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let fx = Fx {
            repo: root.join("repo"),
            global: root.join("global"),
            root,
            _tmp: tmp,
        };
        std::fs::create_dir(&fx.repo).unwrap();
        std::fs::write(&fx.global, "").unwrap();
        write_executable(
            &fx.root.join("mark"),
            format!(
                "#!/bin/sh\nprintf x > '{}/ran-'\"$1\"\n[ \"$2\" = cat ] && cat\n[ \"$2\" = file ] && cat \"$3\"\nexit 0\n",
                fx.root.display()
            )
            .as_bytes(),
        )
        .unwrap();
        fx.plain(&["init", "-q", "-b", "main"]);
        std::fs::write(
            fx.repo.join(".gitattributes"),
            "*.f filter=own\n*.g filter=theirs\n*.d diff=own\n*.t diff=text\n*.m merge=own\n",
        )
        .unwrap();
        for name in ["a.f", "a.g", "a.d", "a.t", "a.m"] {
            std::fs::write(fx.repo.join(name), "one\n").unwrap();
        }
        fx.plain(&["add", "-A"]);
        fx.plain(&["commit", "-qm", "one"]);
        fx
    }

    fn plain(&self, args: &[&str]) -> bool {
        self.plain_in(&self.repo, args)
    }

    fn plain_in(&self, dir: &Path, args: &[&str]) -> bool {
        Command::new("git")
            .current_dir(dir)
            .args(args)
            .envs(NAME)
            .env("GIT_CONFIG_GLOBAL", &self.global)
            .env("GIT_ASKPASS", "")
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap()
            .status
            .success()
    }

    fn git(&self) -> Git {
        NAME.iter()
            .fold(Git::system().unwrap(), |git, (k, v)| git.with_env(k, v))
            .with_env("GIT_CONFIG_GLOBAL", &self.global)
    }

    fn mark(&self, name: &str) -> String {
        format!("{}/mark {name}", self.root.display())
    }

    fn set(&self, key: &str, value: &str) {
        assert!(self.plain(&["config", key, value]));
    }

    /// The stand-ins that ran since the last call.
    fn ran(&self) -> BTreeSet<String> {
        let mut ran = BTreeSet::new();
        for entry in std::fs::read_dir(&self.root).unwrap() {
            let entry = entry.unwrap();
            if let Some(name) = entry.file_name().to_string_lossy().strip_prefix("ran-") {
                ran.insert(name.to_owned());
                std::fs::remove_file(entry.path()).unwrap();
            }
        }
        ran
    }

    fn change(&self) {
        for name in ["a.f", "a.g", "a.d", "a.t", "a.m"] {
            std::fs::write(self.repo.join(name), "two\n").unwrap();
        }
    }

    /// `main` and `side` change the same line of `a.m`.
    fn both_change_a_m(&self) {
        for (branch, text) in [("side", "side\n"), ("main", "main\n")] {
            if branch == "side" {
                assert!(self.plain(&["checkout", "-qf", "-b", "side"]));
            } else {
                assert!(self.plain(&["checkout", "-qf", "main"]));
            }
            std::fs::write(self.repo.join("a.m"), text).unwrap();
            assert!(self.plain(&["commit", "-qm", branch, "--", "a.m"]));
        }
        self.ran();
    }

    /// Every test keeps its answers in one folder; each has a repository of its own.
    fn answers(&self) {
        static FOLDER: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
        let folder = FOLDER.get_or_init(|| tempfile::tempdir().unwrap());
        keep_in(folder.path().join("answers"));
    }

    fn standing(&self) -> Standing {
        self.git().programs_standing(&self.repo).unwrap()
    }

    fn say(&self, answer: Answer) -> Standing {
        let shown = self.standing().fingerprint.unwrap();
        let git = self.git();
        git.answer_programs(&self.repo, &shown, answer).unwrap()
    }

    fn try_git(&self, args: &[&str]) -> Result<(), GitError> {
        let out = self.git().cmd(&self.repo).args(args.to_vec()).run();
        out.map(|_| ())
    }

    fn hooks(&self) {
        let dir = self.repo.join(".git/hooks");
        std::fs::create_dir_all(&dir).unwrap();
        for hook in [
            "reference-transaction",
            "post-checkout",
            "post-index-change",
            "pre-commit",
        ] {
            write_executable(
                &dir.join(hook),
                format!("#!/bin/sh\n{}\n", self.mark(hook)).as_bytes(),
            )
            .unwrap();
        }
    }

    /// Gives the newest commit a signature, so showing it can check one.
    fn sign_head(&self) {
        let out = |args: &[&str]| {
            self.git()
                .cmd(&self.repo)
                .args(args.to_vec())
                .run()
                .unwrap()
        };
        let commit = String::from_utf8(out(&["cat-file", "commit", "HEAD"]).stdout).unwrap();
        let (head, body) = commit.split_once("\n\n").unwrap();
        let signed = format!(
            "{head}\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n iQE=\n -----END PGP SIGNATURE-----\n\n{body}"
        );
        let oid = self
            .git()
            .cmd(&self.repo)
            .args(["hash-object", "-t", "commit", "-w", "--stdin"])
            .stdin(signed.into_bytes())
            .run()
            .unwrap()
            .text();
        assert!(self.plain(&["update-ref", "HEAD", &oid]));
    }
}

fn names(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

const READS: &[&[&str]] = &[
    &["status", "--porcelain"],
    &["diff"],
    &["show", "HEAD"],
    &["log", "-p", "-2"],
    &["log", "-1", "--format=%G?"],
];

#[test]
fn reads_start_no_program_of_the_repository() {
    let fx = Fx::new();
    fx.sign_head();
    fx.set("filter.own.clean", &fx.mark("clean cat"));
    fx.set("diff.own.command", &fx.mark("command"));
    fx.set("diff.text.textconv", &fx.mark("textconv file"));
    fx.set("gpg.program", &format!("{}/gpg", fx.root.display()));
    write_executable(
        &fx.root.join("gpg"),
        format!("#!/bin/sh\n{}\n", fx.mark("gpg")).as_bytes(),
    )
    .unwrap();
    fx.set("log.showSignature", "true");
    fx.set("core.fsmonitor", &fx.mark("fsmonitor"));
    fx.set("hook.a.command", &fx.mark("named-hook"));
    fx.set("hook.a.event", "post-index-change");
    fx.hooks();
    // Its own file for this checkout, and one a condition brings.
    fx.set("core.repositoryformatversion", "1");
    fx.set("extensions.worktreeConfig", "true");
    fx.plain(&[
        "config",
        "--worktree",
        "filter.tree.clean",
        &fx.mark("tree cat"),
    ]);
    std::fs::write(
        fx.repo.join(".git/more"),
        format!("[filter \"cond\"]\n\tclean = {}\n", fx.mark("cond cat")),
    )
    .unwrap();
    fx.set("includeIf.gitdir:**.path", "more");
    std::fs::write(
        fx.repo.join(".git/info/attributes"),
        "a.m filter=tree\na.t filter=cond\n",
    )
    .unwrap();
    fx.change();
    fx.ran();

    for args in READS {
        fx.plain(args);
    }
    fx.plain(&["update-index", "--refresh"]);
    assert!(
        fx.ran().is_superset(&names(&[
            "clean",
            "command",
            "cond",
            "fsmonitor",
            "gpg",
            "post-index-change",
            "textconv",
            "tree",
        ])),
        "the stand-ins work"
    );

    for args in READS {
        let out = fx.git().cmd(&fx.repo).args(args.to_vec()).run().unwrap();
        assert!(!out.stdout.is_empty(), "{args:?}");
        assert_eq!(fx.ran(), names(&[]), "{args:?}");
    }
    let diff = fx.git().cmd(&fx.repo).arg("diff").run().unwrap().text();
    assert_eq!(diff.matches("+two").count(), 5, "{diff}");
}

#[test]
fn hooks_run_only_for_a_command_that_runs_them_on_purpose() {
    let fx = Fx::new();
    fx.hooks();
    fx.set("hook.a.command", &fx.mark("named"));
    fx.set("hook.a.event", "pre-commit");
    let commit = ["commit", "-q", "--allow-empty", "-m", "two"];
    fx.plain(&commit);
    assert!(fx
        .ran()
        .is_superset(&names(&["pre-commit", "reference-transaction"])));

    for args in [
        &commit[..],
        &["update-ref", "refs/heads/b", "HEAD"],
        &["worktree", "add", "-q", "../w"],
    ] {
        fx.git().cmd(&fx.repo).args(args.to_vec()).run().unwrap();
        assert_eq!(fx.ran(), names(&[]), "{args:?}");
    }
    // The person's own folder of hooks still runs, unless the repository names another.
    let theirs = fx.root.join("hooks");
    std::fs::create_dir(&theirs).unwrap();
    write_executable(
        &theirs.join("pre-commit"),
        format!("#!/bin/sh\n{}\n", fx.mark("theirs")).as_bytes(),
    )
    .unwrap();
    std::fs::write(
        &fx.global,
        format!("[core]\n\thooksPath = {}\n", theirs.display()),
    )
    .unwrap();
    fx.set("core.hooksPath", ".git/hooks");
    fx.git().cmd(&fx.repo).args(commit).run().unwrap();
    assert_eq!(fx.ran(), names(&["theirs"]));

    fx.git()
        .cmd(&fx.repo)
        .args(commit)
        .hook_env(tamma_git::runner::HookEnv::Commit)
        .run()
        .unwrap();
    assert!(fx.ran().contains("pre-commit"));
}

#[test]
fn a_step_that_needs_the_repositorys_program_is_not_started() {
    let fx = Fx::new();
    std::fs::write(
        &fx.global,
        format!(
            "[filter \"theirs\"]\n\tclean = {0}\n\tsmudge = {0}\n",
            fx.mark("person cat")
        ),
    )
    .unwrap();
    fx.set("remote.origin.url", "ssh://git@example.invalid/a.git");
    // Not in effect here, but it would be in the new checkout.
    std::fs::write(
        fx.repo.join(".git/more"),
        format!("[filter \"own\"]\n\tsmudge = {}\n", fx.mark("smudge cat")),
    )
    .unwrap();
    fx.set("includeIf.gitdir:**/worktrees/**.path", "more");
    assert!(fx.plain(&["worktree", "add", "-q", "../plain"]));
    assert_eq!(fx.ran(), names(&["person", "smudge"]), "the stand-ins work");

    let stopped = |args: &[&str]| match fx.git().cmd(&fx.repo).args(args.to_vec()).run() {
        Err(GitError::RepositoryPrograms(names)) => names,
        other => panic!("{args:?}: {other:?}"),
    };
    assert_eq!(
        stopped(&["worktree", "add", "-q", "../w"]),
        ["filter.own.smudge"]
    );
    assert!(!fx.root.join("w").exists());
    fx.change();
    assert_eq!(stopped(&["add", "-A"]), ["filter.own.smudge"]);
    fx.plain(&["config", "--unset", "includeIf.gitdir:**/worktrees/**.path"]);

    fx.set("merge.own.driver", &fx.mark("merge"));
    fx.both_change_a_m();
    assert!(fx.plain(&["checkout", "-q", "--detach", "main"]));
    fx.plain(&["merge", "-q", "side"]);
    // Whether the filter of the unchanged files runs too depends on their times.
    assert!(fx.ran().contains("merge"), "the stand-in works");
    assert!(fx.plain(&["reset", "-q", "--hard", "main"]));
    fx.ran();
    assert_eq!(stopped(&["merge", "side"]), ["merge.own.driver"]);
    fx.set("core.sshCommand", &fx.mark("ssh"));
    fx.set("credential.helper", &format!("!{}", fx.mark("helper")));
    assert_eq!(
        stopped(&["fetch", "origin", "main"]),
        ["core.sshcommand", "credential.helper"]
    );
    fx.set("commit.gpgSign", "true");
    write_executable(
        &fx.root.join("gpg"),
        format!("#!/bin/sh\n{}\n", fx.mark("gpg")).as_bytes(),
    )
    .unwrap();
    fx.set("gpg.program", &format!("{}/gpg", fx.root.display()));
    fx.plain(&["commit", "-q", "--allow-empty", "-m", "x"]);
    assert!(fx.ran().contains("gpg"), "the stand-in works");
    assert_eq!(stopped(&["commit", "-q", "-m", "x"]), ["gpg.program"]);
    assert_eq!(fx.ran(), names(&[]));

    // What needs none of them goes on, with the person's own filter.
    std::fs::write(fx.repo.join("a.g"), "three\n").unwrap();
    fx.git()
        .cmd(&fx.repo)
        .args(["add", "--", "a.g"])
        .run()
        .unwrap();
    assert_eq!(fx.ran(), names(&["person"]));
}

#[test]
fn the_persons_own_settings_stay() {
    let fx = Fx::new();
    let ssh = fx.mark("person-ssh");
    std::fs::write(
        &fx.global,
        format!(
            "[core]\n\tsshCommand = {ssh}\n[filter \"theirs\"]\n\tclean = {}\n[diff \"text\"]\n\ttextconv = {}\n",
            fx.mark("person-clean cat"),
            fx.mark("person-textconv file")
        ),
    )
    .unwrap();
    fx.set("remote.origin.url", "ssh://git@example.invalid/a.git");
    // The same text in the repository is still the person's.
    fx.set("core.sshCommand", &ssh);
    fx.change();
    let run = |args: &[&str]| {
        fx.git()
            .cmd(&fx.repo)
            .args(args.to_vec())
            .run_allow_fail()
            .unwrap()
    };
    let diff = run(&["diff"]);
    assert!(diff.success(), "{diff:?}");
    run(&["add", "-A"]);
    run(&["fetch", "origin", "main"]);
    assert_eq!(
        fx.ran(),
        names(&["person-clean", "person-ssh", "person-textconv"])
    );
}

/// The whole way: a working copy for an agent, its snapshots and the refresh from the remote.
#[test]
fn a_working_copy_starts_nothing_and_saves_nothing_wrong() {
    let fx = Fx::new();
    let ws = Workspace::open(WorkspaceConfig::new(fx.root.join("state"))).unwrap();
    let create = |name: &str| {
        ws.create(&CreateRequest {
            repo_path: fx.repo.clone(),
            workflow_id: name.into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
    };
    fx.hooks();
    let record = create("one").unwrap();
    assert_eq!(fx.ran(), names(&[]));

    fx.set("filter.own.clean", &fx.mark("clean cat"));
    std::fs::write(record.worktree_path.join("a.f"), "two\n").unwrap();
    let captured = ws.capture_failed(&record.worktree_id);
    assert!(
        matches!(
            captured,
            Err(GitError::RepositoryPrograms(_) | GitError::Conflict(_))
        ),
        "{captured:?}"
    );
    assert!(matches!(
        create("two"),
        Err(GitError::RepositoryPrograms(_))
    ));
    assert_eq!(fx.ran(), names(&[]));
}

fn is_stopped(result: Result<(), GitError>) -> bool {
    matches!(result, Err(GitError::RepositoryPrograms(_)))
}

#[test]
fn a_yes_counts_for_exactly_the_programs_shown() {
    let fx = Fx::new();
    fx.answers();
    assert_eq!(fx.standing().state, State::None);
    let own = fx.mark("own cat");
    fx.set("filter.own.clean", &own);
    fx.set("filter.own.required", "true");
    fx.hooks();
    fx.change();

    assert!(is_stopped(fx.try_git(&["add", "-A"])));
    let shown = fx.standing();
    assert_eq!((shown.state, shown.waiting), (State::Asked, true));
    let question = shown.question.unwrap();
    let program = question.programs.first().unwrap();
    assert_eq!(
        (&*program.setting, &*program.value),
        ("filter.own.clean", &*own)
    );
    assert!(question.named_in.iter().any(|f| f.ends_with(".git/config")));

    // Before any work starts it is the same answer.
    assert!(is_stopped(fx.git().programs_ready(&fx.repo)));
    // "Stop" keeps it stopped, and it can still be changed.
    assert_eq!(fx.say(Answer::Stop).state, State::Stopped);
    assert!(is_stopped(fx.try_git(&["add", "-A"])));
    assert_eq!(fx.standing().state, State::Stopped);
    assert_eq!(fx.ran(), names(&[]));

    assert_eq!(fx.say(Answer::Use).state, State::Used);
    fx.git().programs_ready(&fx.repo).unwrap();
    fx.try_git(&["add", "-A"]).unwrap();
    assert_eq!(fx.ran(), names(&["own"]), "the program, and no hook");

    // Another value is another question, which says what is new.
    fx.set("filter.own.clean", &fx.mark("other cat"));
    fx.change();
    assert!(is_stopped(fx.try_git(&["add", "-A"])));
    let shown = fx.standing();
    assert_eq!(shown.state, State::Asked);
    assert_eq!(shown.changed, ["filter.own.clean"]);
    // So is one more setting.
    fx.set("filter.own.clean", &own);
    fx.try_git(&["add", "-A"]).unwrap();
    fx.set("core.sshCommand", &fx.mark("ssh"));
    assert!(is_stopped(fx.try_git(&["add", "-A"])));
    assert_eq!(fx.standing().changed, ["core.sshcommand"]);
    assert_eq!(fx.ran(), names(&["own"]));

    // An answer to what was shown before says nothing about what is there now.
    let old = fx.standing().fingerprint.unwrap();
    fx.set("core.sshCommand", &fx.mark("ssh2"));
    let git = fx.git();
    assert!(git.answer_programs(&fx.repo, &old, Answer::Use).is_err());
    assert!(is_stopped(fx.try_git(&["add", "-A"])));
}

#[test]
fn a_yes_covers_the_projects_own_scripts_until_they_change() {
    let fx = Fx::new();
    fx.answers();
    let tools = fx.repo.join("tools");
    std::fs::create_dir(&tools).unwrap();
    let write = |name: &str, text: &str| {
        write_executable(&tools.join(name), text.as_bytes()).unwrap();
    };
    let lib = format!("ran() {{ {}; }}\n", fx.mark("script"));
    write(
        "clean.sh",
        "#!/bin/sh\n. \"$(dirname \"$0\")/lib\"\nran\ncat\n",
    );
    write("lib.sh", &lib);
    write("lib", ". ./tools/lib.sh\n");
    fx.set("filter.own.clean", "./tools/clean.sh");
    fx.change();
    let add = || fx.try_git(&["add", "--", "a.f"]);

    assert!(is_stopped(add()));
    let files = fx.standing().question.unwrap().files;
    assert_eq!(
        files.keys().collect::<Vec<_>>(),
        ["tools/clean.sh", "tools/lib", "tools/lib.sh"]
    );
    fx.say(Answer::Use);
    add().unwrap();
    assert_eq!(fx.ran(), names(&["script"]));

    // A script that is only named by another one counts as well.
    write("lib.sh", &format!("{lib}# new\n"));
    fx.change();
    assert!(is_stopped(add()));
    assert_eq!(fx.standing().changed, ["tools/lib.sh"]);
    assert_eq!(fx.ran(), names(&[]));
    write("lib.sh", &lib);
    add().unwrap();
    fx.ran();
    // A link to the same content is a change too.
    std::fs::rename(tools.join("lib"), tools.join("lib2")).unwrap();
    std::os::unix::fs::symlink("lib2", tools.join("lib")).unwrap();
    assert!(is_stopped(add()));
    assert_eq!(fx.ran(), names(&[]));
}

/// The same file by another spelling: through a link to the project, or its git folder.
#[test]
fn a_script_named_by_its_whole_path_is_covered_too() {
    let fx = Fx::new();
    fx.answers();
    std::os::unix::fs::symlink(&fx.repo, fx.root.join("other")).unwrap();
    let script = fx.repo.join(".git/clean.sh");
    let write = |text: &str| write_executable(&script, text.as_bytes()).unwrap();
    for value in [
        script.to_string_lossy().into_owned(),
        format!("sh {}/other/.git/clean.sh", fx.root.display()),
        "sh \"$(git rev-parse --git-common-dir)/clean.sh\"".to_owned(),
    ] {
        write("cat\n");
        fx.set("filter.own.clean", &value);
        fx.say(Answer::Use);
        fx.change();
        fx.try_git(&["add", "-A"]).unwrap();
        write("cat; :\n");
        assert!(is_stopped(fx.try_git(&["add", "-A"])), "{value}");
        assert_eq!(fx.standing().changed, [".git/clean.sh"], "{value}");
    }
}

#[test]
fn another_versions_script_is_asked_about_before_it_is_written() {
    let fx = Fx::new();
    fx.answers();
    let script = fx.repo.join("filter.sh");
    let write = |mark: &str| {
        let text = format!("#!/bin/sh\n{}\n", fx.mark(mark));
        write_executable(&script, text.as_bytes()).unwrap();
    };
    write("first cat");
    std::fs::write(fx.repo.join("z.m"), "one\n").unwrap();
    assert!(fx.plain(&["add", "-A"]));
    assert!(fx.plain(&["commit", "-qm", "script"]));
    assert!(fx.plain(&["checkout", "-q", "-b", "side"]));
    write("second cat");
    std::fs::write(fx.repo.join("z.m"), "side\n").unwrap();
    assert!(fx.plain(&["commit", "-qam", "side"]));
    assert!(fx.plain(&["checkout", "-q", "main"]));
    // Writes the script first, then every file through it.
    fx.set("filter.own.smudge", "./filter.sh");
    fx.set("filter.own.clean", "cat");
    std::fs::write(fx.repo.join(".git/info/attributes"), "z.m filter=own\n").unwrap();
    assert!(fx.plain(&["checkout", "-q", "side"]));
    let plain = fx.ran();
    assert!(!plain.is_empty(), "the stand-ins work");
    assert!(fx.plain(&["checkout", "-q", "main"]));
    fx.ran();

    fx.say(Answer::Use);
    fx.try_git(&["worktree", "add", "-q", "../w"]).unwrap();
    assert_eq!(fx.ran(), names(&["first"]));

    for args in [
        &["worktree", "add", "-q", "../side", "side"][..],
        &["checkout", "-q", "side"],
        &["reset", "-q", "--hard", "side"],
        &["merge", "-q", "side"],
    ] {
        assert!(is_stopped(fx.try_git(args)), "{args:?}");
        let shown = fx.standing();
        assert_eq!(shown.changed, ["filter.sh"]);
        // The person is told where the other content is.
        let elsewhere = shown.question.unwrap().elsewhere;
        assert_eq!(elsewhere["filter.sh"], BTreeSet::from(["side".to_owned()]));
    }
    assert_eq!(fx.ran(), names(&[]));
    // The yes to it doesn't take back the one to the first.
    fx.say(Answer::Use);
    fx.try_git(&["worktree", "add", "-q", "../side", "side"])
        .unwrap();
    fx.try_git(&["checkout", "-q", "--detach", "side"]).unwrap();
    fx.try_git(&["checkout", "-q", "main"]).unwrap();
}

#[test]
fn a_read_uses_them_after_a_yes_and_not_before() {
    let fx = Fx::new();
    fx.answers();
    std::fs::write(fx.repo.join("z.m"), "one\n").unwrap();
    std::fs::write(fx.repo.join(".git/info/attributes"), "z.m filter=own\n").unwrap();
    assert!(fx.plain(&["add", "-A"]));
    assert!(fx.plain(&["commit", "-qm", "z"]));
    fx.set("filter.own.clean", &fx.mark("clean cat"));
    std::fs::write(fx.repo.join("z.m"), "two\n").unwrap();
    fx.plain(&["diff", "--quiet"]);
    assert_eq!(fx.ran(), names(&["clean"]), "the stand-in works");

    fx.try_git(&["diff"]).unwrap();
    assert_eq!(fx.ran(), names(&[]));
    fx.say(Answer::Use);
    fx.try_git(&["diff"]).unwrap();
    assert_eq!(fx.ran(), names(&["clean"]));
    fx.say(Answer::Stop);
    fx.try_git(&["diff"]).unwrap();
    assert_eq!(fx.ran(), names(&[]));
}

#[test]
fn what_cannot_be_read_cannot_be_said_yes_to() {
    let fx = Fx::new();
    fx.answers();
    fx.set("includeIf.gitdir:**.path", "%(prefix)/settings");
    assert!(is_stopped(fx.try_git(&["status"])));
    let shown = fx.standing();
    assert_eq!((shown.state, shown.answerable), (State::Asked, false));
    let fingerprint = shown.fingerprint.unwrap();
    let git = fx.git();
    assert!(git
        .answer_programs(&fx.repo, &fingerprint, Answer::Use)
        .is_err());
    fx.say(Answer::Stop);
    assert!(is_stopped(fx.try_git(&["status"])));
}

/// A yes is for the programs shown. One that no command needed then, and so wasn't shown,
/// stays off.
#[test]
fn a_yes_leaves_a_program_that_was_not_shown_off() {
    let fx = Fx::new();
    fx.answers();
    let gpg = fx.root.join("gpg");
    write_executable(&gpg, format!("#!/bin/sh\n{}\n", fx.mark("gpg")).as_bytes()).unwrap();
    let git = fx.git();
    // A commit with a signature at the top.
    let commit = git.cmd(&fx.repo).args(["cat-file", "commit", "HEAD"]);
    let commit = commit.run().unwrap().text();
    let signature = "gpgsig -----BEGIN PGP SIGNATURE-----\n \n iQEz\n -----END PGP SIGNATURE-----";
    let signed = commit.replacen("\n\n", &format!("\n{signature}\n\n"), 1);
    let store = ["hash-object", "-t", "commit", "-w", "--stdin"];
    let store = git.cmd(&fx.repo).args(store).stdin(signed.into_bytes());
    let oid = store.run().unwrap().text();
    assert!(fx.plain(&["update-ref", "HEAD", oid.trim()]));
    fx.set("log.showSignature", "true");
    fx.set("gpg.program", &gpg.display().to_string());
    fx.set("filter.own.clean", "cat");
    fx.plain(&["log", "-1"]);
    assert_eq!(fx.ran(), names(&["gpg"]), "the stand-in works");

    let shown = fx.standing().question.unwrap();
    let shown: Vec<_> = shown.programs.iter().map(|p| p.setting.as_str()).collect();
    assert_eq!(shown, ["filter.own.clean"]);
    fx.say(Answer::Use);
    fx.try_git(&["log", "-1"]).unwrap();
    assert_eq!(fx.ran(), names(&[]));
}

#[test]
fn links_without_an_end_count_as_unread_until_the_start_after() {
    let fx = Fx::new();
    fx.answers();
    let link = |to: &str| {
        let _ = std::fs::remove_file(fx.repo.join("filter.sh"));
        std::os::unix::fs::symlink(to, fx.repo.join("filter.sh")).unwrap();
    };
    link("next.sh");
    std::os::unix::fs::symlink("filter.sh", fx.repo.join("next.sh")).unwrap();
    fx.set("filter.own.clean", "./filter.sh");
    fx.change();
    assert!(is_stopped(fx.try_git(&["add", "--", "a.f"])));
    assert!(!fx.standing().answerable);
    // Mended, the question an earlier step left is cleared when the work is started again.
    std::fs::write(fx.repo.join("real.sh"), "cat\n").unwrap();
    link("real.sh");
    assert!(!fx.standing().answerable);
    assert!(is_stopped(fx.git().programs_ready(&fx.repo)));
    assert!(fx.standing().answerable);
    fx.say(Answer::Use);
    fx.git().programs_ready(&fx.repo).unwrap();
}

#[test]
fn a_file_too_big_to_check_is_named() {
    let fx = Fx::new();
    fx.answers();
    let big = std::fs::File::create(fx.repo.join("filter.sh")).unwrap();
    big.set_len(33 * 1024 * 1024).unwrap();
    std::fs::write(fx.repo.join("other.sh"), "cat\n").unwrap();
    fx.set("filter.own.clean", "./other.sh");
    fx.set("filter.own.smudge", "./filter.sh");
    fx.change();
    assert!(is_stopped(fx.try_git(&["add", "--", "a.f"])));
    let shown = fx.standing();
    assert!(!shown.answerable);
    assert_eq!(shown.question.unwrap().unread(), ["filter.sh"]);
}

#[test]
fn a_yes_covers_the_remote_a_merge_and_a_signature() {
    let fx = Fx::new();
    fx.answers();
    write_executable(
        &fx.root.join("gpg"),
        format!("#!/bin/sh\n{}\n", fx.mark("gpg")).as_bytes(),
    )
    .unwrap();
    fx.set("remote.origin.url", "ssh://git@example.invalid/a.git");
    fx.set("core.sshCommand", &fx.mark("ssh"));
    fx.set("merge.own.driver", &fx.mark("merge"));
    fx.set("commit.gpgSign", "true");
    fx.set("gpg.program", &format!("{}/gpg", fx.root.display()));
    fx.set("commit.gpgSign", "false");
    fx.both_change_a_m();
    fx.set("commit.gpgSign", "true");

    assert!(is_stopped(fx.try_git(&["fetch", "origin", "main"])));
    fx.say(Answer::Use);
    let run = |args: &[&str], want: &str| {
        let _ = fx.try_git(args);
        assert!(fx.ran().contains(want), "{args:?}");
    };
    run(&["fetch", "origin", "main"], "ssh");
    run(&["merge", "-q", "side"], "merge");
    run(&["commit", "-q", "--allow-empty", "-m", "x"], "gpg");
}
