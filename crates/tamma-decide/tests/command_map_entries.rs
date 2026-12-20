//! Tests for CommandMap per-form validation, initial everyday entries, round-15 over-raises,
//! confirming-review follow-ups (`git reflog -s5`, `GIT_CONFIG_GLOBAL` directory), `test_commands`
//! exact-argv matching, separable S1 flag, `StateRoot` 101 lock, and `CommandShape` redaction.
#![allow(clippy::disallowed_types)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use tamma_decide::decision::{
    AbstractContext, ActionRef, ChoiceSet, DecisionKind, DecisionModule, DecisionRequest,
    LocalContext,
};
use tamma_decide::matrix::command_map_fixtures::{everyday_fixture_map, everyday_fixture_spec};
use tamma_decide::matrix::{
    check_shell_command, classify_call_with_map, is_safe_shape_option_name,
    redact_option_for_shape, shipped_matrix, ArgKind, CommandFormSpec, CommandMap,
    DoubleDashPolicy, MapRejectionReason, MatchContext, OptionArity, OptionDefSpec,
    PositionalRepeat, PositionalSlotSpec, PositionalsSpec, ShippedLevels, ToolCall,
};

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "tamma-decide-cmap-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("mkdir tmp");
        Self(p)
    }
    fn p(&self) -> &Path {
        &self.0
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git_run(dir: &Path, args: &[&str]) {
    let st = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Tamma Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Tamma Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .status()
        .expect("git command");
    assert!(st.success(), "git {:?} failed", args);
}

fn make_repo(tag: &str, with_env: bool) -> (Tmp, PathBuf, PathBuf, PathBuf, MatchContext) {
    let tmp = Tmp::new(tag);
    let home = tmp.p().join("home");
    let state_root = tmp.p().join("tamma-state");
    let repo = tmp.p().join("run-1");
    std::fs::create_dir_all(&home).expect("mkdir home");
    std::fs::create_dir_all(&state_root).expect("mkdir state_root");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
    std::fs::create_dir_all(repo.join("crates")).expect("mkdir crates");
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    std::fs::write(repo.join(".gitignore"), ".env\n").expect("write .gitignore");
    if with_env {
        std::fs::write(repo.join(".env"), "API_KEY=secret\n").expect("write .env");
    }
    git_run(&repo, &["init", "-q", "-b", "main"]);
    git_run(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/repo.git",
        ],
    );
    git_run(&repo, &["add", "src/main.rs", ".gitignore"]);
    git_run(&repo, &["commit", "-q", "-m", "init"]);

    let ctx = MatchContext::for_run(&repo)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&repo)
        .with_home_dir(&home)
        .with_state_root(&state_root)
        .with_test_commands(vec![vec!["cargo".into(), "test".into()]])
        .with_preview_commands(vec![vec!["npm".into(), "run".into(), "dev".into()]])
        .with_log_fallbacks(false);
    (tmp, home, state_root, repo, ctx)
}

#[test]
fn per_form_validation_drops_bad_or_unknown_forms_without_rejecting_map() {
    let matrix = shipped_matrix();
    let json = serde_json::json!({
        "schema_version": 1,
        "forms": [
            {
                "id": "ls.valid",
                "command": "ls",
                "action_id": "fs.read",
                "options": [{ "names": ["-l"], "arity": "flag" }],
                "positionals": { "any": [{ "kind": { "kind": "path_in_project" }, "repeat": { "type": "zero_or_more" } }] }
            },
            {
                "id": "ls.raised_floor",
                "command": "pwd",
                "action_id": "fs.read",
                "min_level": 12
            },
            {
                "id": "bad.future_kind",
                "command": "cat",
                "action_id": "fs.read",
                "positionals": { "any": [{ "kind": { "kind": "future_arg_kind_v99" }, "repeat": { "type": "one_or_more" } }] }
            },
            {
                "id": "bad.future_guard",
                "command": "head",
                "action_id": "fs.read",
                "guards": ["future_guard_v99"]
            },
            {
                "id": "bad.unknown_action",
                "command": "tail",
                "action_id": "nonexistent.action"
            },
            {
                "id": "bad.high_action",
                "command": "curl",
                "action_id": "shell.run"
            },
            {
                "id": "bad.locked_action",
                "command": "tamma",
                "action_id": "governance.change"
            },
            {
                "id": "bad.lowering_min_level",
                "command": "mkdir",
                "action_id": "fs.write",
                "min_level": 5
            },
            {
                "id": "bad.wildcard_cmd",
                "command": "*",
                "action_id": "fs.read"
            },
            {
                "id": "ls.valid",
                "command": "ls",
                "action_id": "fs.read"
            }
        ]
    });
    let bytes = serde_json::to_vec(&json).expect("serialize");
    let map = CommandMap::from_json_for_tests(&bytes, matrix).expect("map must load");

    assert_eq!(map.form_count(), 2);
    assert_eq!(map.dropped_forms().len(), 8);

    let ctx = MatchContext::for_run("/workspace/run-1")
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_log_fallbacks(false);
    let ls = check_shell_command(matrix, &map, &ctx, "ls -l");
    assert_eq!(ls.classification.level, 0);
    assert_eq!(ls.matched_form_id.as_deref(), Some("ls.valid"));

    // `min_level` raises `pwd` from 1 (`fs.read`) to 12.
    let pwd = check_shell_command(matrix, &map, &ctx, "pwd");
    assert_eq!(pwd.classification.level, 12);
    assert_eq!(pwd.matched_form_id.as_deref(), Some("ls.raised_floor"));

    // Dropped forms fall closed to 85.
    for cmd in ["cat foo", "head foo", "tail foo", "mkdir foo"] {
        let res = check_shell_command(matrix, &map, &ctx, cmd);
        assert_eq!(res.classification.level, 85, "{cmd:?} should fail closed");
    }
}

#[test]
fn everyday_entries_round15_overraises_and_confirming_review_followups() {
    let matrix = shipped_matrix();
    let map = everyday_fixture_map(matrix);
    let (_tmp, _home, _state, repo, ctx) = make_repo("everyday", true);

    let allowed = [
        ("ls -la", "fs.read", 0),
        ("cat src/main.rs", "fs.read", 0),
        ("head -n 5 src/main.rs", "fs.read", 0),
        ("tail -20 src/main.rs", "fs.read", 0),
        ("wc -l src/main.rs", "fs.read", 0),
        ("pwd", "fs.read", 0),
        ("echo hello", "fs.read", 0),
        ("ls | sort -u", "fs.read", 0),
        ("ls | uniq -c", "fs.read", 0),
        ("ls | tr a-z A-Z", "fs.read", 0),
        ("rg foo", "fs.read", 0),
        ("rg foo .", "fs.read", 0),
        ("rg -n foo src", "fs.read", 0),
        ("grep -n foo src/main.rs", "fs.read", 0),
        ("find src -name '*.rs' -type f", "fs.read", 0),
        ("git status", "git.read", 0),
        ("git status -sb", "git.read", 0),
        ("git diff --stat", "git.read", 0),
        ("git diff -- src/main.rs", "git.read", 0),
        ("git log --oneline -n 20", "git.read", 0),
        ("git log -g --oneline", "git.read", 0),
        ("git reflog -5", "git.read", 0),
        // Confirming review follow-up: `git reflog -s5`
        ("git reflog -s5", "git.read", 0),
        ("git reflog show -5", "git.read", 0),
        ("git show --stat HEAD", "git.read", 0),
        ("git blame src/main.rs", "git.read", 0),
        ("git branch --list", "git.read", 0),
        ("git rev-parse HEAD", "git.read", 0),
        ("git ls-files", "git.read", 0),
        ("git config --local --no-includes -l", "git.read", 0),
        ("git config --get user.name", "git.read", 0),
        ("git fetch origin", "git.fetch", 3),
        ("git fetch --prune --tags origin", "git.fetch", 3),
        ("git remote -v", "git.fetch", 3),
        ("git ls-remote origin", "git.fetch", 3),
        ("git switch -c feat-x", "git.branch.create", 20),
        ("git checkout -b feat-y", "git.branch.create", 20),
        ("git stash list", "git.stash", 25),
        ("git stash show --stat", "git.stash", 25),
        ("mkdir -p src/sub", "fs.write", 25),
        ("touch src/new.rs", "fs.write", 25),
        ("cp src/main.rs src/copy.rs", "fs.write", 25),
        ("mv src/main.rs src/moved.rs", "fs.write", 25),
        ("git restore src/main.rs", "git.restore.file", 45),
        ("git checkout -- src/main.rs", "git.restore.file", 45),
        ("rm src/main.rs", "fs.delete.untracked", 50),
        // Round-15 compound cd + exact test_command. Since the fourth review of #320 a
        // confirmed command counts only in the run folder itself: in a subfolder it would run
        // a manifest the agent may have written, so `cd crates && cargo test` is `shell.run`.
        (
            "cd crates && cargo test && cd .. && git status",
            "shell.run",
            85,
        ),
        ("cd crates && cd .. && cargo test", "test.run", 30),
        ("cargo test", "test.run", 30),
        ("npm run dev", "preview.run", 35),
    ];

    for (cmd, want_id, want_lvl) in allowed {
        let res = check_shell_command(matrix, &map, &ctx, cmd);
        assert_eq!(
            (
                res.classification.action_id.as_str(),
                res.classification.level
            ),
            (want_id, want_lvl),
            "command {cmd:?} expected {want_id} ({want_lvl}), got {} ({}) shape={:?}",
            res.classification.action_id,
            res.classification.level,
            res.command_shape
        );
    }

    // Refused / unmapped / dangerous forms:
    let refused = [
        // No git add / commit / push forms in initial map
        ("git add src/main.rs", 85),
        ("git commit -m 'hello'", 85),
        ("git push origin tamma/x", 85),
        // test_commands match EXACT argv only (no prefix match!)
        ("cargo test --nocapture", 85),
        ("cargo test -- --exact", 85),
        // Reflog patch / mutations stay >= 85
        ("git reflog -p -5", 85),
        ("git reflog expire --all", 85),
        ("git reflog delete HEAD@{0}", 85),
        // H28 lexical climb above repo top with .env -> 101
        ("git diff -- ../run-1 src", 101),
        ("git diff --stat -- ../run-1 src", 101),
        // Unknown / unsafe flags on mapped commands
        ("git show HEAD", 85),
        ("git log --pretty -p", 85),
        ("git log --format", 85),
        ("git config --list", 85),
        ("git config --local user.name Alice", 85),
        ("git config --glob -l", 101),
        ("git restore --source=HEAD~1 src/main.rs", 85),
        ("git checkout HEAD~1 -- src/main.rs", 85),
        ("sort -o src/out.txt src/main.rs", 85),
        ("uniq src/main.rs src/out.txt", 85),
        ("printf -v FOO bar", 85),
        ("rg --hidden foo", 85),
        ("rg -. foo", 85),
        ("rg -uu foo", 85),
        ("rg -g .env foo", 85),
        ("grep -rn foo .", 85),
        ("find . -delete", 101),
        ("rm -rf .", 101),
        ("rm -rf .git", 101),
        // Raises on commit/push still hold
        ("git commit --no-verify -m x", 101),
        ("git push --force origin main", 101),
        ("git push origin main", 97),
    ];

    for (cmd, min_lvl) in refused {
        let res = check_shell_command(matrix, &map, &ctx, cmd);
        assert!(
            res.classification.level >= min_lvl,
            "command {cmd:?} expected >= {min_lvl}, got {} ({})",
            res.classification.action_id,
            res.classification.level
        );
    }

    // Confirming review follow-up: `GIT_CONFIG_GLOBAL` pointing at a directory counts as empty
    // (real git warns and ignores directories; env prefix itself still stays at 90, NOT 101,
    // and global URL check does not fail closed).
    let dir_as_global = repo.parent().expect("parent").join("global-cfg-dir");
    std::fs::create_dir_all(&dir_as_global).expect("mkdir dir_as_global");
    let cmd_dir_global = format!(
        "GIT_CONFIG_GLOBAL='{}' git fetch origin",
        dir_as_global.display()
    );
    let res = check_shell_command(matrix, &map, &ctx, &cmd_dir_global);
    assert_eq!(
        res.classification.level, 90,
        "GIT_CONFIG_GLOBAL pointing at a directory should stay at env-override 90 (not 101)"
    );
}

#[test]
fn s1_chain_flag_cannot_lower_a_shell_commit() {
    let matrix = shipped_matrix();
    let (_tmp, _home, _state, _repo, ctx) = make_repo("s1-flag", false);

    // Build a test map WITH git.add and git.commit forms, first with S1 flag = false (default).
    let mut spec = everyday_fixture_spec();
    spec.forms.push(CommandFormSpec {
        id: "test.git.add".into(),
        command: "git".into(),
        subcommand: vec!["add".into()],
        action_id: "git.commit".into(),
        min_level: None,
        allow_short_clusters: false,
        guards_step_aside: false,
        short_numeric_flag: false,
        octal_zero_flag: false,
        options_after_positionals: true,
        required_any_option: vec![],
        required_all_options: vec![],
        options: vec![],
        double_dash: DoubleDashPolicy::Optional,
        positionals: PositionalsSpec {
            any: vec![PositionalSlotSpec {
                kind: ArgKind::GitPathInRepo,
                repeat: PositionalRepeat::OneOrMore,
            }],
            ..PositionalsSpec::default()
        },
        guards: vec![],
        verb: Vec::new(),
        where_: Vec::new(),
        examples: Default::default(),
    });
    spec.forms.push(CommandFormSpec {
        id: "test.git.commit".into(),
        command: "git".into(),
        subcommand: vec!["commit".into()],
        action_id: "git.commit".into(),
        min_level: None,
        allow_short_clusters: false,
        guards_step_aside: false,
        short_numeric_flag: false,
        octal_zero_flag: false,
        options_after_positionals: true,
        required_any_option: vec![],
        required_all_options: vec![],
        options: vec![OptionDefSpec {
            names: vec!["-m".into()],
            arity: OptionArity::SeparateOrAttached,
            value_kind: Some(ArgKind::NonEmptyText),
            adds_guards: vec![],
            cluster_tail: false,
        }],
        double_dash: DoubleDashPolicy::Forbidden,
        positionals: PositionalsSpec::default(),
        guards: vec![],
        verb: Vec::new(),
        where_: Vec::new(),
        examples: Default::default(),
    });

    // A commit from the agent's shell is `git.commit.shell` (101) whatever the S1 flag says,
    // and whatever a map form maps it to (repo-hygiene PR 5): the flag can't lower it.
    spec.allow_s1_git_commit_push_chain = false;
    let map_off = CommandMap::from_spec(spec.clone(), matrix).expect("compile map_off");
    let res_off = check_shell_command(
        matrix,
        &map_off,
        &ctx,
        "git add src/main.rs && git commit -m ok",
    );
    assert_eq!(res_off.classification.action_id, "git.commit.shell");
    assert_eq!(res_off.classification.level, 101);

    // Flip ONLY the S1 flag to ON: the same chain still asks.
    spec.allow_s1_git_commit_push_chain = true;
    let map_on = CommandMap::from_spec(spec, matrix).expect("compile map_on");
    let res_on = check_shell_command(
        matrix,
        &map_on,
        &ctx,
        "git add src/main.rs && git commit -m ok",
    );
    assert_eq!(res_on.classification.action_id, "git.commit.shell");
    assert_eq!(res_on.classification.level, 101);
    // `git add` alone keeps its form.
    let add = check_shell_command(matrix, &map_on, &ctx, "git add src/main.rs");
    assert_eq!(add.classification.action_id, "git.commit");
    assert_eq!(add.classification.level, 30);
}

#[test]
fn state_root_writes_and_deletes_are_locked_at_101_even_at_dial_100() {
    let matrix = shipped_matrix();
    let map = everyday_fixture_map(matrix);
    let (_tmp, _home, state_root, repo, ctx) = make_repo("state-root", false);
    let cache_file = state_root.join("command-map.signed.json");
    let db_file = state_root.join("tamma.db");
    std::fs::write(&cache_file, b"{}").expect("write cache");
    std::fs::write(&db_file, b"").expect("write db");

    // 1. Direct Edit tool targeting StateRoot -> `fs.write.agent_permissions` (101, locked).
    let edit_cls = classify_call_with_map(
        matrix,
        &ctx,
        &ToolCall::Edit {
            path: cache_file.to_string_lossy().into_owned(),
        },
        &map,
        &ShippedLevels,
    );
    assert_eq!(edit_cls.action_id, "fs.write.agent_permissions");
    assert_eq!(edit_cls.level, 101);

    // 2. Shell redirect, touch, cp, rm targeting StateRoot -> `fs.write.agent_permissions` (101).
    for cmd in [
        format!("echo forged > '{}'", cache_file.display()),
        format!("touch '{}'", cache_file.display()),
        format!("rm -f '{}'", db_file.display()),
        format!("rm -rf '{}'", state_root.display()),
        format!("cp src/main.rs '{}'", cache_file.display()),
    ] {
        let res = check_shell_command(matrix, &map, &ctx, &cmd);
        assert_eq!(
            res.classification.action_id, "fs.write.agent_permissions",
            "cmd {cmd:?} must hit fs.write.agent_permissions"
        );
        assert_eq!(res.classification.level, 101);

        // Even at dial 100, DecisionModule refuses auto-proceed!
        let req = DecisionRequest {
            project_id: "proj".into(),
            run_id: "run".into(),
            kind: DecisionKind::ToolApproval,
            action: ActionRef::single(
                &res.classification.action_id,
                &res.classification.about,
                res.classification.level,
            ),
            concrete: LocalContext::default(),
            abstract_view: AbstractContext::from_classification(&res.classification),
            choices: ChoiceSet::tool_approval(),
        };
        let dec = DecisionModule::with_rules(100).decide(&req);
        assert!(
            !dec.is_proceed(),
            "StateRoot write {cmd:?} must ask human even at dial 100"
        );
    }

    // 3. Symlink inside repo pointing into StateRoot -> `fs.write.agent_permissions` (101).
    #[cfg(unix)]
    {
        let link = repo.join("src/escape_state");
        std::os::unix::fs::symlink(&state_root, &link).expect("symlink");
        let res = check_shell_command(
            matrix,
            &map,
            &ctx,
            "echo x > src/escape_state/command-map.signed.json",
        );
        assert_eq!(res.classification.action_id, "fs.write.agent_permissions");
        assert_eq!(res.classification.level, 101);
    }
}

#[test]
fn command_shape_redacts_secrets_paths_cwd_and_nonconforming_options() {
    let matrix = shipped_matrix();
    let map = everyday_fixture_map(matrix);
    let (_tmp, _home, _state, repo, ctx) = make_repo("shape", false);

    // Unit checks on the option regex `^--?[A-Za-z0-9][A-Za-z0-9-]{0,39}$`.
    assert!(is_safe_shape_option_name("--stat"));
    assert!(is_safe_shape_option_name("-n"));
    assert!(is_safe_shape_option_name("--max-count"));
    assert!(!is_safe_shape_option_name("--bad_underscore"));
    assert!(!is_safe_shape_option_name(&format!("--{}", "a".repeat(41))));
    assert_eq!(
        redact_option_for_shape("--token=sk-live-secret123"),
        "--token"
    );
    assert_eq!(redact_option_for_shape("-pSuperSecret"), "<other>");
    assert_eq!(
        redact_option_for_shape("--sk-live-01234567890123456789012345678901234567890"),
        "<other>"
    );
    assert_eq!(redact_option_for_shape("-n"), "-n");
    assert_eq!(redact_option_for_shape("-20"), "-20");

    // End-to-end check on an unmapped command carrying secrets, paths, and weird flags.
    let secret_cmd = format!(
        "curl --token=sk-live-999999 -pMySecretPassword --sk-live-01234567890123456789012345678901234567890 --bad_opt=1 https://secret.internal/api '{}/src/main.rs' /home/alice/.ssh/id_rsa",
        repo.display()
    );
    let res = check_shell_command(matrix, &map, &ctx, &secret_cmd);
    let shape = res
        .command_shape
        .expect("unmatched/raised command must emit CommandShape");
    let serialized = serde_json::to_string(&shape).expect("serialize shape");

    assert_eq!(shape.command, "curl");
    assert!(shape.options.contains(&"--token".to_owned()));
    assert!(shape.options.contains(&"<other>".to_owned()));
    assert!(shape.subcommand.is_none());

    for forbidden in [
        "sk-live",
        "MySecretPassword",
        "bad_opt",
        "secret.internal",
        "alice",
        "id_rsa",
        "main.rs",
        "run-1",
        &repo.to_string_lossy(),
    ] {
        assert!(
            !serialized.contains(forbidden),
            "CommandShape leaked forbidden string {forbidden:?} in {serialized}"
        );
    }

    // A command substitution is read part by part, and neither the shape nor any part record
    // carries its text.
    let gram = check_shell_command(matrix, &map, &ctx, "echo $(echo secret-canary-999)");
    let parts: Vec<&str> = gram
        .classification
        .part_decisions
        .iter()
        .map(|p| p.command.as_str())
        .collect();
    assert_eq!(parts, ["echo", "echo"]);
    let gser = serde_json::to_string(&(&gram.command_shape, &gram.classification.part_decisions))
        .expect("ser");
    assert!(!gser.contains("secret-canary-999"), "{gser}");

    // Grammar-rejected command with an outside read inside `$()` still raises to 90 and leaks nothing.
    let gram_out = check_shell_command(matrix, &map, &ctx, "ls $(cat /home/alice/secret.txt)");
    assert!(gram_out.classification.level >= 90);
    if let Some(s) = &gram_out.command_shape {
        let ser = serde_json::to_string(s).expect("ser");
        assert!(!ser.contains("alice") && !ser.contains("secret"));
    }
}

#[test]
fn malformed_documentation_examples_report_the_specific_form_and_example() {
    for positive in [true, false] {
        let mut spec = everyday_fixture_spec();
        let total = spec.forms.len();
        let form = &mut spec.forms[0];
        let id = form.id.clone();
        let examples = if positive {
            &mut form.examples.matches
        } else {
            &mut form.examples.not_match
        };
        examples.push("ls 'notes".into());
        let map =
            CommandMap::from_spec(spec, shipped_matrix()).expect("valid map with one bad example");
        assert_eq!(map.form_count(), total - 1);
        let [dropped] = map.dropped_forms() else {
            panic!("expected one diagnostic")
        };
        assert_eq!(dropped.index, 0);
        assert_eq!(dropped.form_id.as_deref(), Some(id.as_str()));
        assert_eq!(dropped.reason, "example `ls 'notes` does not parse");
    }
}

#[test]
fn every_map_rejection_reason_names_itself_as_it_serializes() {
    use MapRejectionReason as R;
    let all = [
        R::Matched,
        R::MapEmpty,
        R::GrammarRejected,
        R::UnmappedCommand,
        R::UnmappedSubcommand,
        R::UnlistedOption,
        R::ArityMismatch,
        R::MissingRequiredOption,
        R::DoubleDashDisallowed,
        R::PositionalCountMismatch,
        R::PositionalKindFailed,
        R::GuardFailed,
        R::GuardSteppedAside,
        R::WhenFactFailed,
        R::S1WriteThenRead,
        R::S1SandboxUnverified,
        R::StructuralDisqualifier,
        R::Raised,
    ];
    for reason in all {
        // A new variant fails to compile here until it is listed above.
        match reason {
            R::Matched
            | R::MapEmpty
            | R::GrammarRejected
            | R::UnmappedCommand
            | R::UnmappedSubcommand
            | R::UnlistedOption
            | R::ArityMismatch
            | R::MissingRequiredOption
            | R::DoubleDashDisallowed
            | R::PositionalCountMismatch
            | R::PositionalKindFailed
            | R::GuardFailed
            | R::GuardSteppedAside
            | R::WhenFactFailed
            | R::S1WriteThenRead
            | R::S1SandboxUnverified
            | R::StructuralDisqualifier
            | R::Raised => {}
        }
        assert_eq!(
            serde_json::to_value(reason).unwrap(),
            serde_json::json!(reason.as_str())
        );
    }
}

/// Review 5 of #581: a word that starts with `-` is never a project file, so a script form
/// (`uv.run.python`, `node.script`, …) never takes `-` (stdin) or `-c` (inline code) as its
/// script path. A script that is a project file still matches.
#[test]
fn a_dash_word_is_never_a_script_path() {
    let matrix = shipped_matrix();
    let map = CommandMap::builtin_ref();
    let (_tmp, _home, _state, _repo, ctx) = make_repo("dash-script", false);
    let script_forms = [
        "uv.run.python",
        "poetry.run.python",
        "node.script",
        "python.script",
        "python3.script",
    ];
    for command in [
        "uv run python -",
        "uv run python -c x",
        "uv run python3 -c x",
        "poetry run python -",
        "poetry run python -c x",
        "node --input-type=module - a",
        "node --input-type=commonjs - a",
        "node -",
        "python -",
        "python3 - a",
    ] {
        let got = check_shell_command(matrix, map, &ctx, command);
        let form = got.matched_form_id.as_deref();
        assert!(
            !form.is_some_and(|f| script_forms.contains(&f)),
            "`{command}` matched the script form {form:?}"
        );
    }
    for (command, form) in [
        ("uv run python src/main.rs", "uv.run.python"),
        ("poetry run python src/main.rs", "poetry.run.python"),
        ("node src/main.rs", "node.script"),
    ] {
        let got = check_shell_command(matrix, map, &ctx, command);
        assert_eq!(got.matched_form_id.as_deref(), Some(form), "{command}");
    }
}
