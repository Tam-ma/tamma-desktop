//! A repository's own settings start no program in Tamma's git. Each setting names a stand-in
//! that only writes a marker file; plain git shows first that the stand-in works.
#![cfg(unix)]
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_core::spawn_retry::write_executable;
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
    assert_eq!(stopped(&["merge", "HEAD"]), ["merge.own.driver"]);
    fx.set("core.sshCommand", &fx.mark("ssh"));
    fx.set("credential.helper", &format!("!{}", fx.mark("helper")));
    assert_eq!(
        stopped(&["fetch", "origin", "main"]),
        ["core.sshcommand", "credential.helper"]
    );
    fx.set("commit.gpgSign", "true");
    fx.set("gpg.program", &fx.mark("gpg"));
    assert_eq!(stopped(&["commit", "-q", "-m", "x"]), ["gpg.program"]);
    assert_eq!(fx.ran(), names(&[]));

    // What needs none of them goes on, with the person's own filter.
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
