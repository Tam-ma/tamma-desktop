use super::extract_write_destinations;

// These are argv fixtures. The classifier passes the resulting operands to classify_edit.
#[test]
fn local_output_operands_are_preserved_across_common_file_utilities() {
    for (argv, expected) in [
        ("tee -a -- summary notes", vec!["summary", "notes"]),
        ("cp --target-directory=build -- draft.txt", vec!["build"]),
        ("mv -t build -- draft.txt", vec!["build"]),
        ("install -m 600 -- draft.txt result.txt", vec!["result.txt"]),
        ("sort --output=sorted.txt input.txt", vec!["sorted.txt"]),
        ("sort -o sorted.txt input.txt", vec!["sorted.txt"]),
        (
            "uniq --skip-fields 2 -- input.txt result.txt",
            vec!["result.txt"],
        ),
        (
            "touch --reference reference.txt -- first second",
            vec!["first", "second"],
        ),
        (
            "truncate --size 32 -- first second",
            vec!["first", "second"],
        ),
        ("mkdir -m 700 -- output", vec!["output"]),
        ("rsync --include *.txt -- source/ output/", vec!["output/"]),
        ("cpio --directory=output", vec!["output"]),
        ("cpio -D output", vec!["output"]),
        ("unzip archive.zip -d output", vec!["output"]),
        ("7z x archive.7z -ooutput", vec!["output"]),
        ("zstd input.txt -o output.zst", vec!["output.zst"]),
        ("xattr -w label reviewed -- draft.txt", vec!["draft.txt"]),
        ("xattr -d label -- draft.txt", vec!["draft.txt"]),
        ("xattr -c -- first second", vec!["first", "second"]),
        (
            "chmod --reference reference.txt -- first second",
            vec!["first", "second"],
        ),
        ("chgrp staff -- first second", vec!["first", "second"]),
        ("dd if=input of=copy bs=4096", vec!["copy"]),
    ] {
        let words: Vec<_> = argv.split_whitespace().map(str::to_owned).collect();
        assert_eq!(
            extract_write_destinations(&words[0], &words),
            expected,
            "{argv}"
        );
    }
}

#[test]
fn repository_fetch_and_push_urls_are_read_into_separate_ordered_lists() {
    use std::collections::BTreeMap;
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config");
    std::fs::write(
        &config,
        concat!(
            "\u{feff}# sample repository\n",
            "[core] bare # local repository setting\n",
            "[remote \"upstream\"] url = https://example.org/one\n",
            "url = https://example.org/two ; secondary\n",
            "pushurl = \"https://example.org/push\"\n",
            "[url \"https://example.org/\"]\n",
            "insteadOf = sample:\npushInsteadOf = publish:\n"
        ),
    )
    .unwrap();
    for collect in [true, false] {
        let mut remotes = BTreeMap::new();
        let mut fetch = Vec::new();
        let mut push = Vec::new();
        let incomplete = super::parse_git_config_into(
            &config,
            collect,
            true,
            &mut remotes,
            &mut fetch,
            &mut push,
            &mut super::GitConfigIncludes::new(Vec::new(), None),
        );
        assert!(!incomplete);
        if collect {
            let (fetch_urls, push_urls) = &remotes["upstream"];
            assert_eq!(
                fetch_urls,
                &["https://example.org/one", "https://example.org/two"]
            );
            assert_eq!(push_urls, &["https://example.org/push"]);
        } else {
            assert!(remotes.is_empty());
        }
        assert_eq!(
            fetch,
            [("sample:".to_owned(), "https://example.org/".to_owned())]
        );
        assert_eq!(
            push,
            [("publish:".to_owned(), "https://example.org/".to_owned())]
        );
    }
}

#[test]
fn command_options_infer_review_visibility_and_environment_facts_unless_supplied() {
    use super::{infer_bash_facts, FactSet, MatchContext};
    for (command, key, expected) in [
        ("gh pr review --approve", "review.event", Some("approve")),
        ("gh pr review -a", "review.event", Some("approve")),
        (
            "gh pr review --request-changes",
            "review.event",
            Some("request_changes"),
        ),
        ("gh pr review -r", "review.event", Some("request_changes")),
        ("gh pr review --comment", "review.event", Some("comment")),
        ("gh pr review -c", "review.event", Some("comment")),
        ("gh pr review 1", "review.event", None),
        (
            "gh repo create sample --private",
            "repo.visibility",
            Some("private"),
        ),
        (
            "gh repo create sample --public",
            "repo.visibility",
            Some("public"),
        ),
        ("gh issue close 1", "status.terminal", Some("true")),
        ("kubectl get pods --namespace=qa", "env", Some("qa")),
        ("kubectl get pods -n PROD", "env", Some("production")),
        ("kubectl get pods --namespace other", "env", None),
    ] {
        let argv: Vec<_> = command.split_whitespace().map(str::to_owned).collect();
        let ctx =
            MatchContext::default().with_inherited_env(crate::matrix::InheritedEnv::empty_known());
        let mut inferred = FactSet::new();
        let dirs = super::CommandGitDirs::default();
        infer_bash_facts(&argv[0], &argv, &ctx, &dirs, &[], &mut inferred);
        assert_eq!(inferred.get(key), expected, "{command}");
        let mut supplied = FactSet::new().with(key, "caller");
        infer_bash_facts(&argv[0], &argv, &ctx, &dirs, &[], &mut supplied);
        assert_eq!(supplied.get(key), Some("caller"), "{command}");
    }
}

#[test]
fn literal_documents_retain_output_operands_and_the_following_command() {
    use super::strip_inert_quoted_heredocs;
    for header in [
        "cat > notes <<'END'",
        "cat > notes << \"END\"",
        "cat > notes <<\\END",
        "cat > notes <<- 'END'",
    ] {
        let closing = if header.contains("<<-") {
            "\tEND\r"
        } else {
            "END"
        };
        let input = format!("{header}\nmeeting notes\n{closing}\nwc notes");
        let cleaned = strip_inert_quoted_heredocs(&input);
        let lines: Vec<_> = cleaned.lines().map(str::trim_end).collect();
        assert_eq!(lines, ["cat > notes", "wc notes"], "{header}");
    }
    for text in [
        "cat > notes <<'END'\nunfinished",
        "cat > notes <<END\ntext\nEND",
        "tee 'notes <<draft'\ntext",
        "tee <<''\ntext",
        "tee <<'OPEN\ntext",
        "tee <<\ntext",
        "tee <<<text\nwc notes",
        "wc <<'END'\nnotes\nEND",
    ] {
        assert_eq!(strip_inert_quoted_heredocs(text), text);
    }
}

#[test]
fn case_arms_preserve_quoted_text_and_stop_at_the_matching_end() {
    use super::parse_case_block;
    for script in [
        r#"case 'in stock' in "first") echo 'first choice' ;;& 'second') echo "second choice" ;& *) echo other ;; esac"#,
        r#"case "in stock" in first) echo 'first choice' ;; second) echo "second choice" ;; *) echo other ;; esac"#,
    ] {
        let input = format!("{script}; echo finished");
        let (arms, end) = parse_case_block(&input, 0).unwrap();
        assert_eq!(
            arms,
            [
                r#"echo 'first choice'"#,
                r#"echo "second choice""#,
                "echo other"
            ]
        );
        assert_eq!(&input[end..], "; echo finished");
    }
    let nested = "case fruit in pear) case color in green) echo ripe ;; esac ;; esac";
    let (arms, end) = parse_case_block(nested, 0).unwrap();
    assert_eq!(arms, ["case color in green) echo ripe ;; esac"]);
    assert_eq!(end, nested.len());
    for incomplete in [
        "case fruit",
        "case fruit in",
        "case fruit in pear",
        "case fruit in pear) echo ripe",
    ] {
        assert_eq!(parse_case_block(incomplete, 0), None);
    }
}

#[test]
fn link_destinations_use_each_source_basename_when_a_directory_is_given() {
    use super::extract_ln_created_link_paths;
    for (command, expected) in [
        ("ln notes/one", vec!["one"]),
        ("ln notes/one copy", vec!["copy"]),
        (
            "ln -s -t copies -- notes/one text/two",
            vec!["copies/one", "copies/two"],
        ),
        (
            "ln --target-directory=copies/ notes/one",
            vec!["copies/one"],
        ),
        ("ln -stcopies notes/one", vec!["copies/one"]),
        ("ln --suffix .previous notes/one copy", vec!["copy"]),
        ("ln --target-directory copies", vec!["copies"]),
        ("ln", vec![]),
    ] {
        let argv: Vec<_> = command.split_whitespace().map(str::to_owned).collect();
        assert_eq!(extract_ln_created_link_paths(&argv), expected, "{command}");
    }
}

#[test]
fn git_config_sources_contribute_fetch_and_push_aliases_in_order() {
    use super::{load_global_git_url_rules, MatchContext};
    use std::time::Duration;
    let root = tempfile::tempdir().unwrap();
    let system = root.path().join("system.config");
    let global = root.path().join("global.config");
    std::fs::write(
        &system,
        "[url \"https://example.org/system/\"]\ninsteadOf = system:\n",
    )
    .unwrap();
    std::fs::write(
        &global,
        "[url \"https://example.org/global/\"]\npushInsteadOf = global:\n",
    )
    .unwrap();
    let ctx = MatchContext::for_run(root.path())
        .with_inherited_env(crate::matrix::InheritedEnv::empty_known())
        .with_walk_budget(Duration::from_secs(60));
    let mut vars: Vec<(String, String)> = [
        ("GIT_CONFIG_SYSTEM", system.to_str().unwrap()),
        ("GIT_CONFIG_GLOBAL", global.to_str().unwrap()),
        ("GIT_CONFIG_PARAMETERS", ""),
        ("GIT_CONFIG_COUNT", "2"),
        (
            "GIT_CONFIG_KEY_0",
            "url.https://example.org/fetch/.insteadOf",
        ),
        ("GIT_CONFIG_VALUE_0", "fetch:"),
        (
            "GIT_CONFIG_KEY_1",
            "url.https://example.org/push/.pushInsteadOf",
        ),
        ("GIT_CONFIG_VALUE_1", "push:"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    let rules = load_global_git_url_rules(&vars, &test_repo(), &ctx);
    assert!(!rules.failed_closed);
    let pairs = |entries: Vec<(String, String)>| {
        entries
            .into_iter()
            .map(|(from, to)| format!("{from} {to}"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        pairs(rules.instead_of),
        [
            "system: https://example.org/system/",
            "fetch: https://example.org/fetch/"
        ]
    );
    assert_eq!(
        pairs(rules.push_instead_of),
        [
            "global: https://example.org/global/",
            "push: https://example.org/push/"
        ]
    );
    vars.push(("GIT_CONFIG_COUNT".into(), "invalid".into()));
    assert!(load_global_git_url_rules(&vars, &test_repo(), &ctx).failed_closed);
}

#[test]
fn a_commit_tail_requires_a_nonempty_list_of_matching_git_segments() {
    use super::{is_s1_trailing_commit_or_verified_push_run, MatchContext, SegmentSep};
    let root = tempfile::tempdir().unwrap();
    let ctx = MatchContext::for_run(root.path())
        .with_inherited_env(crate::matrix::InheritedEnv::empty_known());
    let cwd = Some(root.path().to_owned());
    for (commands, expected) in [
        (vec![], false),
        (vec!["git status"], false),
        (vec!["git commit -m notes"], true),
        (vec!["git commit -m notes", "git status"], false),
        (vec!["git commit -m one", "git commit -m two"], true),
    ] {
        let trailing: Vec<_> = commands
            .iter()
            .map(|s| (s.to_string(), SegmentSep::And))
            .collect();
        assert_eq!(
            is_s1_trailing_commit_or_verified_push_run(
                crate::matrix::shipped_matrix(),
                &trailing,
                &ctx,
                std::slice::from_ref(&cwd)
            ),
            expected,
            "{commands:?}"
        );
    }
}

#[test]
fn read_tools_distinguish_a_flag_argument_or_search_pattern_from_an_input_file() {
    for (command, expected) in [
        ("rg --glob *.md notes draft", vec!["draft"]),
        ("rg --files -- docs", vec!["docs"]),
        ("grep -re notes draft", vec!["draft"]),
        ("grep -renotes draft", vec!["draft"]),
        ("grep --regexp=notes -- input", vec!["input"]),
        ("grep -f patterns input", vec!["patterns", "input"]),
        ("sed --file=filter input", vec!["filter", "input"]),
        ("jq --from-file filter input", vec!["filter", "input"]),
        ("awk -F , print input", vec!["input"]),
        ("head -n 5 -- input", vec!["input"]),
        ("tail --bytes 8 input", vec!["input"]),
        ("cut -d , -f 2 input", vec!["input"]),
        ("bat --theme plain input", vec!["input"]),
        ("sort -k 2 input", vec!["input"]),
        ("diff -U 3 first second", vec!["first", "second"]),
        ("ls --width 80 folder", vec!["folder"]),
        ("cat -n first second", vec!["first", "second"]),
        ("find src docs -name notes", vec!["src", "docs"]),
    ] {
        let argv: Vec<_> = command.split_whitespace().map(str::to_owned).collect();
        assert_eq!(
            super::extract_read_command_paths(&argv[0], &argv),
            expected,
            "{command}"
        );
    }
}

#[test]
fn platform_command_reading_preserves_a_native_folder_separator_for_the_parser() {
    let command = r"cat notes\draft.txt";
    let alternative = super::windows_literal_reading(command);
    #[cfg(windows)]
    {
        let parsed = super::parse_segment_redirects(&alternative.unwrap());
        assert_eq!(parsed.argv, ["cat", r"notes\draft.txt"]);
    }
    #[cfg(not(windows))]
    assert_eq!(alternative, None);
}

#[test]
fn file_and_git_state_changes_are_distinguished_from_queries() {
    use super::{classify_s1_segment_state_role, SegmentStateRole};
    use SegmentStateRole::*;
    for role in [None, GitAddOrCommit, Mutates] {
        let commands: &[&str] = match role {
            None => &[
                "",
                "echo notes",
                "git show HEAD",
                "git branch --list",
                "git hash-object notes",
                "git config --get core.editor",
            ],
            GitAddOrCommit => &["git add notes", "git commit -m notes"],
            Mutates => &[
                "echo notes > draft",
                "git hash-object -w notes",
                "git branch draft",
                "git config core.editor nano",
                "mkdir draft",
            ],
        };
        for command in commands {
            assert_eq!(
                classify_s1_segment_state_role(crate::matrix::shipped_matrix(), command),
                role,
                "{command}"
            );
        }
    }
}

#[test]
fn git_query_flags_are_distinguished_from_changes_with_the_same_subcommand() {
    for (arg, expected) in [
        ("reflog show", true),
        ("reflog expire", false),
        ("branch --remotes -vv", true),
        ("branch --list", true),
        ("branch draft", false),
        ("tag --list v1", true),
        ("tag v1", false),
        ("remote --verbose", true),
        ("remote show origin", true),
        ("remote rename old new", false),
    ] {
        let argv: Vec<_> = std::iter::once("git")
            .chain(arg.split_whitespace())
            .map(str::to_owned)
            .collect();
        assert_eq!(super::is_git_readonly_subcommand(&argv), expected, "{arg}");
    }
}

#[test]
fn git_outputs_keep_only_explicit_file_destinations_before_the_path_separator() {
    for sub in ["log", "archive", "format-patch", "diff"] {
        for (args, short, expected) in [
            ("--output notes", false, Some("notes")),
            ("--output=notes", false, Some("notes")),
            ("-o notes", true, Some("notes")),
            ("-onotes", true, Some("notes")),
            ("-- --output notes", false, None),
            ("--output -", false, None),
            ("--output /dev/null", false, None),
            ("--output", false, None),
        ] {
            let argv: Vec<_> = ["git", sub]
                .into_iter()
                .chain(args.split_whitespace())
                .map(str::to_owned)
                .collect();
            let paths = super::extract_git_output_paths(&argv);
            let expected = expected.filter(|_| !short || sub != "diff");
            assert!(
                paths.iter().map(String::as_str).eq(expected),
                "{argv:?}: {paths:?}"
            );
        }
    }
}

#[test]
fn stream_redirects_and_regular_file_redirects_have_distinct_effects() {
    let matrix = crate::matrix::shipped_matrix();
    for (segment, has_file, reads_no_files) in [
        ("printf notes", false, true),
        ("printf notes > /dev/stdout", false, true),
        ("printf notes > output", true, false),
        ("cat < input", true, false),
        ("cat < /dev/stdin", false, false),
    ] {
        assert_eq!(
            super::segment_has_file_redirect(segment),
            has_file,
            "{segment}"
        );
        assert_eq!(
            super::segment_reads_no_files(matrix, segment),
            reads_no_files,
            "{segment}"
        );
    }
}

#[test]
fn xargs_options_preserve_the_command_and_its_replacement_token() {
    for (opts, replacement, ambiguous) in [
        ("--replace=ITEM", Some("ITEM"), false),
        ("--replace", Some("{}"), false),
        ("-I ITEM", Some("ITEM"), false),
        ("-JITEM", Some("ITEM"), false),
        ("--max-args=2 --max-procs 3 --", None, false),
        ("-l 2", None, true),
        ("--null --no-run-if-empty --verbose", None, false),
    ] {
        let argv: Vec<_> = std::iter::once("xargs")
            .chain(opts.split_whitespace())
            .chain(["echo", "item"])
            .map(str::to_owned)
            .collect();
        let parsed = super::xargs_template(&argv).unwrap();
        assert_eq!(parsed.argv, ["echo", "item"], "{opts}");
        assert_eq!(parsed.replacement, replacement, "{opts}");
        assert_eq!(parsed.ambiguous_operand, ambiguous, "{opts}");
    }
}

#[test]
fn a_shell_comment_ends_before_the_next_line_or_at_end_of_input() {
    for (text, expected) in [
        ("# notes\nwc notes", "\nwc notes"),
        ("# notes", ""),
        ("#\r\n", "\n"),
    ] {
        assert_eq!(
            &text[super::skip_shell_comment(text.as_bytes(), 0)..],
            expected
        );
    }
}

#[test]
fn git_environment_booleans_handle_the_spellings_used_in_local_config() {
    for (v, expected) in [
        ("", false),
        ("  ", false),
        (" FALSE ", false),
        ("nO", false),
        ("off", false),
        ("0", false),
        ("1", true),
        ("yes", true),
        ("on", true),
    ] {
        assert_eq!(super::git_env_bool_is_true(v), expected, "{v:?}");
    }
}

#[test]
fn descriptor_redirects_keep_only_named_files_as_targets() {
    for (cmd, inputs, outputs) in [
        ("echo hello >&1", vec![], vec![]),
        ("echo hello >& 1", vec![], vec![]),
        ("echo hello >& out.txt", vec![], vec!["out.txt"]),
        ("echo hello >&1 3<>notes", vec!["notes"], vec!["notes"]),
        ("echo hello <&0 >notes", vec![], vec!["notes"]),
    ] {
        let parsed = super::parse_segment_redirects(cmd);
        assert_eq!(parsed.argv, ["echo", "hello"], "{cmd}");
        assert_eq!(parsed.output_targets, outputs, "{cmd}");
        assert_eq!(parsed.input_targets, inputs, "{cmd}");
    }
}

#[test]
fn worktree_metadata_resolves_a_missing_or_shared_git_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let metadata = root.join("metadata");
    std::fs::write(root.join(".git"), "gitdir: metadata\n").unwrap();
    for common in [None, Some(""), Some("../shared")] {
        if let Some(path) = common {
            std::fs::create_dir_all(&metadata).unwrap();
            std::fs::write(metadata.join("commondir"), path).unwrap();
        }
        let info = super::resolve_git_repo_for_dir(
            &root.join("future/file"),
            &super::MatchContext::default()
                .with_inherited_env(crate::matrix::InheritedEnv::empty_known()),
        )
        .unwrap();
        assert_eq!(info.git_dir, metadata);
        let expected = if common == Some("../shared") {
            root.join("shared")
        } else {
            metadata.clone()
        };
        assert_eq!(info.common_dir, expected);
    }
}

#[test]
fn interrupted_git_metadata_cache_still_reads_refs_remotes_and_the_index() {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    let dir = tempfile::tempdir().unwrap();
    let ctx = super::MatchContext::default()
        .with_inherited_env(crate::matrix::InheritedEnv::empty_known())
        .with_home_dir(dir.path())
        .with_walk_budget(std::time::Duration::from_secs(30));
    let stop = catch_unwind(AssertUnwindSafe(|| {
        let _locked = ctx.eval_state.lock().unwrap();
        panic!("interrupted metadata cache update");
    }));
    assert!(stop.is_err());
    let git_dir = dir.path().join(".git");
    std::fs::create_dir(&git_dir).unwrap();
    std::fs::write(
        git_dir.join("config"),
        "[remote \"origin\"]\nurl = https://example.invalid/sample\n",
    )
    .unwrap();
    std::fs::write(
        git_dir.join("packed-refs"),
        "1234567890123456789012345678901234567890 refs/heads/topic\n",
    )
    .unwrap();
    let info = super::resolve_git_repo_for_dir(dir.path(), &ctx).unwrap();
    let refs = super::load_repo_packed_refs(&info, &ctx).unwrap();
    assert!(refs.contains("topic") && refs.contains("refs/heads/topic"));
    let remotes = super::load_repo_git_config_remotes(&info, &ctx);
    assert_eq!(
        remotes.remotes["origin"].0,
        ["https://example.invalid/sample"]
    );
    assert_eq!(
        super::repo_index_check_sensitive(&info, &ctx),
        super::IndexCheckOutcome::Clean
    );
    let global = dir.path().join("xdg/git");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(
        global.join("config"),
        "[url \"https://example.invalid/team/\"]\ninsteadOf = team:\n",
    )
    .unwrap();
    let env = [
        ("GIT_CONFIG_NOSYSTEM".into(), "true".into()),
        (
            "XDG_CONFIG_HOME".into(),
            dir.path().join("xdg").to_string_lossy().into_owned(),
        ),
    ];
    let rules = super::load_global_git_url_rules(&env, &test_repo(), &ctx);
    assert!(!rules.failed_closed);
    assert_eq!(
        rules.instead_of,
        [("team:".into(), "https://example.invalid/team/".into())]
    );
    for context in [
        &ctx,
        &super::MatchContext::default()
            .with_inherited_env(crate::matrix::InheritedEnv::empty_known())
            .with_home_dir(dir.path()),
    ] {
        assert_eq!(
            super::evaluate_configured_remote_url_risk(&info, Some("origin"), false, &env, context),
            super::RemoteUrlRisk::SafeNetwork
        );
    }
}

#[test]
fn legacy_tar_operation_letters_and_awk_module_names_keep_their_meaning() {
    for (command, expected) in [
        ("tar tf notes.tar", true),
        ("tar cf notes.tar note", false),
        ("tar file.name", false),
        ("tar --list", true),
    ] {
        let args: Vec<_> = command.split_whitespace().map(str::to_owned).collect();
        assert_eq!(super::is_tar_list("tar", &args), expected, "{command}");
    }
    for (module, expected) in [
        ("-linplace", true),
        ("-lother", false),
        ("-linplace.awk", true),
    ] {
        assert_eq!(
            super::awk_is_in_place(&["awk".into(), module.into()]),
            expected,
            "{module}"
        );
    }
}

#[test]
fn tool_options_forward_the_named_viewer_compressor_or_comparison_program() {
    for (args, expected) in [
        (
            vec!["git", "difftool", "-xsample-diff"],
            vec!["sample-diff"],
        ),
        (
            vec!["git", "grep", "-Osample-viewer", "keyword"],
            vec!["sample-viewer"],
        ),
        (
            vec!["git", "rebase", "-xsample-check"],
            vec!["sample-check"],
        ),
        (
            vec!["git", "fetch", "-usample-transport", "-usample-transport"],
            vec!["sample-transport"],
        ),
        (vec!["git", "grep", "--", "-Osample-viewer"], vec![]),
    ] {
        let args: Vec<_> = args.into_iter().map(str::to_owned).collect();
        assert_eq!(
            super::extract_git_embedded_commands(&args),
            expected,
            "{args:?}"
        );
    }
    let archive = ["tar", "-Igzip", "-tf", "notes.tar.gz"].map(str::to_owned);
    assert_eq!(
        super::extract_archive_and_split_exec_commands("tar", &archive),
        ["gzip"]
    );
    let text = ["osascript", "-edisplay dialog \"hello\""].map(str::to_owned);
    assert!(super::extract_osascript_shell_scripts(&text).is_empty());
}

#[test]
fn shell_separator_variants_preserve_pipeline_and_background_semantics() {
    use super::SegmentSep::{self, And, Or, Pipe, Semi, Start};
    fn spellings(kind: SegmentSep) -> &'static [(&'static str, bool)] {
        match kind {
            Start => &[],
            And => &[("&&", false)],
            Or => &[("||", false)],
            Pipe => &[("|", false), ("|&", false)],
            Semi => &[(";", false), ("\n", false), ("&", true)],
        }
    }
    for kind in [Start, And, Or, Semi, Pipe] {
        for (sep, background) in spellings(kind) {
            let (parts, ran_in_background) =
                super::split_shell_segments(&format!("echo 'a;b' {sep} echo b"));
            assert_eq!(parts.len(), 2, "{sep:?}");
            assert_eq!(
                (parts[0].text.as_str(), parts[0].sep_before),
                ("echo 'a;b'", Start)
            );
            assert_eq!(
                (parts[1].text.as_str(), parts[1].sep_before),
                ("echo b", kind)
            );
            assert_eq!(parts[1].is_pipe_rhs(), kind == Pipe);
            assert_eq!(ran_in_background, *background);
        }
    }
}

#[test]
fn tar_sources_and_destination_are_independent_of_option_spelling() {
    for (command, archive, files) in [
        ("tar cf output.tar notes", Some("output.tar"), vec!["notes"]),
        (
            "tar -c --file=output.tar notes",
            Some("output.tar"),
            vec!["notes"],
        ),
        (
            "tar -cfoutput.tar -- -draft",
            Some("output.tar"),
            vec!["-draft"],
        ),
        ("tar -cf - notes", None, vec!["notes"]),
        ("tar cf /dev/null notes", None, vec!["notes"]),
        ("tar -c --file", None, vec![]),
    ] {
        let argv: Vec<_> = command.split_whitespace().map(str::to_owned).collect();
        let (output, sources) = super::parse_tar_file_and_sources(&argv);
        assert_eq!(output.as_deref(), archive, "{command}");
        assert_eq!(sources, files, "{command}");
    }
}

#[test]
fn sed_review_reports_named_inputs_and_outputs_separately() {
    for (script, allowed, inputs, outputs) in [
        ("# heading\n1,3{p; q 2;}", true, vec![], vec![]),
        ("1r appendix", false, vec!["appendix"], vec![]),
        ("2w excerpt", false, vec![], vec!["excerpt"]),
        ("p unexpected", false, vec![], vec![]),
        ("q 2 invalid", false, vec![], vec![]),
        ("}", false, vec![], vec![]),
    ] {
        let mut reads = Vec::new();
        let mut writes = Vec::new();
        assert_eq!(
            super::parse_sed_script_allowlist(script, &mut writes, &mut reads),
            allowed,
            "{script}"
        );
        assert_eq!(reads, inputs, "{script}");
        assert_eq!(writes, outputs, "{script}");
    }
}

#[test]
fn attached_and_separate_cosmetic_git_options_keep_the_same_status_request() {
    for args in [
        vec!["git", "-ccore.quotePath=false", "status", "--short"],
        vec!["git", "-c", "core.quotePath=false", "status", "--short"],
    ] {
        let argv: Vec<_> = args.into_iter().map(str::to_owned).collect();
        let peeled = super::peel_git_global_options(
            &argv,
            &super::MatchContext::default()
                .with_inherited_env(crate::matrix::InheritedEnv::empty_known()),
        );
        assert_eq!(peeled.argv, ["git", "status", "--short"]);
        assert!(!peeled.dangerous_config);
        assert!(peeled.inline_scripts.is_empty());
    }
}

#[test]
fn symbolic_link_source_operands_exclude_the_destination_folder_and_backup_suffix() {
    for (command, expected) in [
        ("ln file hardlink", vec![]),
        ("ln -s -S .bak first copy", vec!["first"]),
        (
            "ln -s --target-directory copies first second",
            vec!["first", "second"],
        ),
        ("ln -s --target-directory=copies -- -draft", vec!["-draft"]),
        ("ln -stcopies first second", vec!["first", "second"]),
        ("ln -s single", vec!["single"]),
    ] {
        let argv: Vec<_> = command.split_whitespace().map(str::to_owned).collect();
        assert_eq!(
            super::extract_ln_symlink_targets(&argv),
            expected,
            "{command}"
        );
    }
}

#[test]
fn archive_and_editor_output_paths_keep_only_the_files_or_folders_the_tool_changes() {
    for (command, expected) in [
        ("tar xf docs.tar --directory=notes", vec!["notes"]),
        ("tar xf docs.tar -C notes", vec!["notes"]),
        ("tar xf docs.tar -Cnotes", vec!["notes"]),
        ("zstd --output-dir-flat out input", vec!["out"]),
        ("unzstd --output-dir-mirror out input", vec!["out"]),
        ("wget --output-document=notes.txt", vec!["notes.txt"]),
        (
            "perl -pi -e s/x/y/ -- first second",
            vec!["first", "second"],
        ),
        (
            "sed -i --file=clean.sed -- first second",
            vec!["first", "second"],
        ),
        (
            "awk -i inplace -f clean.awk -- first second",
            vec!["first", "second"],
        ),
        ("sort -o report -- input", vec!["report"]),
        ("sort -- input -o report", vec![]),
        ("uniq -w 3 -- input -", vec![]),
    ] {
        let argv: Vec<_> = command.split_whitespace().map(str::to_owned).collect();
        assert_eq!(
            super::extract_write_destinations(&argv[0], &argv),
            expected,
            "{command}"
        );
    }
}

#[test]
fn recursive_project_globs_return_files_at_each_depth_and_preserve_unmatched_names() {
    use std::path::PathBuf;
    let root = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(root.path()).unwrap();
    let sub = base.join("sub");
    std::fs::create_dir(&sub).unwrap();
    for file in [
        base.join("intro.md"),
        sub.join("notes.md"),
        sub.join("notes.txt"),
    ] {
        std::fs::write(file, b"notes").unwrap();
    }
    for (pattern, expected) in [
        (
            "**/*.md",
            vec![
                PathBuf::from("intro.md"),
                PathBuf::from("sub").join("notes.md"),
            ],
        ),
        (
            "sub/*.missing",
            vec![PathBuf::from("sub").join("*.missing")],
        ),
        (
            "**/notes.txt",
            vec![
                PathBuf::from("notes.txt"),
                PathBuf::from("sub").join("notes.txt"),
            ],
        ),
    ] {
        let ctx = super::MatchContext::for_run(&base)
            .with_inherited_env(crate::matrix::InheritedEnv::empty_known());
        let resolved = super::ResolvedPath {
            path: base.join(pattern),
            raw_joined: base.join(pattern),
            expanded_raw: pattern.to_owned(),
            unplaceable: false,
        };
        let mut found: Vec<_> = super::expand_on_disk_glob(resolved, &ctx)
            .into_iter()
            .map(|hit| hit.path.strip_prefix(&base).unwrap().to_owned())
            .collect();
        found.sort();
        assert_eq!(found, expected, "{pattern}");
    }
}

#[test]
fn echoed_notes_keep_their_literal_words_and_grouping_strips_only_shell_tokens() {
    let matrix = crate::matrix::shipped_matrix();
    for (command, expected) in [
        ("echo -ne notes ready", Some("notes ready")),
        ("echo -E -n", None),
        ("echo -name notes", Some("-name notes")),
    ] {
        assert_eq!(
            super::extract_literal_pipe_payload(matrix, command).as_deref(),
            expected,
            "{command}"
        );
    }
    for (command, inner) in [
        ("! printf notes", "printf notes"),
        ("!notes", "!notes"),
        ("{ printf notes }", "printf notes"),
        ("{notes,plans}", "{notes,plans}"),
    ] {
        assert_eq!(super::strip_shell_group_tokens(command), inner, "{command}");
    }
}

#[test]
fn remote_listing_and_url_queries_preserve_git_refs() {
    for (cmd, preserves) in [
        ("git remote", true),
        ("git remote -v", true),
        ("git remote get-url origin", true),
        ("git remote rename origin upstream", false),
    ] {
        let words: Vec<_> = cmd.split_whitespace().map(str::to_owned).collect();
        assert_eq!(
            crate::matrix::git_write::keeps_refs(&words),
            preserves,
            "{cmd}"
        );
    }
}

#[test]
fn http_protocol_defaults_are_case_insensitive_and_keep_the_target_port() {
    for (option, classifiable) in [
        ("--proto-default HTTP", true),
        ("--proto-default=hTtPs", true),
        ("--proto-default=ftp", false),
    ] {
        let argv: Vec<_> = ["curl", "-q"]
            .into_iter()
            .chain(option.split_whitespace())
            .chain(["https://example.org/notes"])
            .map(str::to_owned)
            .collect();
        let result = crate::matrix::local_hosts::analyze_curl(&argv, &[]);
        assert_eq!(!result.unclassifiable, classifiable, "{option}");
        assert_eq!(result.urls.len(), 1);
        assert_eq!(result.urls[0].host, "example.org");
        assert_eq!(result.urls[0].port, Some(443));
    }
}

#[test]
fn stripping_a_windows_source_folder_preserves_the_relative_filename() {
    use crate::matrix::plat_path::win_strip_raw_prefix;
    for supplied in [r"C:\.\Plans\chapter.md", "c:/./Plans/chapter.md"] {
        assert_eq!(
            win_strip_raw_prefix(supplied, r"C:\plans"),
            Some("chapter.md")
        );
    }
}

#[cfg(windows)]
#[test]
fn native_windows_folder_placement_reports_the_existing_directory_and_missing_child() {
    use crate::matrix::plat_path::{is_windows_path, part_is, place};
    use std::ffi::OsStr;
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    assert!(is_windows_path(&root));
    assert!(part_is(OsStr::new("Plans"), "plans"));
    assert!(!part_is(OsStr::new("Planning"), "plans"));
    std::fs::create_dir(root.join("PLAN~1")).unwrap();
    // A missing short-looking child is a plain new name.
    let (path, stream) = place("NOTES~2", Some(&root)).unwrap();
    assert!(is_windows_path(&path));
    assert!(!stream);
    assert!(part_is(path.file_name().unwrap(), "NOTES~2"));
    // A folder whose own long name still looks like a short one can't be told apart from
    // another folder's short name: not placed (outside).
    assert_eq!(place("PLAN~1", Some(&root)), None);
}

#[test]
fn a_run_without_a_project_folder_classifies_files_relative_to_the_run() {
    use super::{infer_path_scope, resolve_logical_path_for_ctx, MatchContext};
    let tmp = tempfile::tempdir().unwrap();
    let run = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let mut ctx =
        MatchContext::for_run(&run).with_inherited_env(crate::matrix::InheritedEnv::empty_known());
    ctx.project_root = None;
    let readme = resolve_logical_path_for_ctx("README.md", Some(&run), &ctx);
    assert_eq!(infer_path_scope(&readme, &ctx), Some("run"));
}

/// With only `USERPROFILE` naming the shell's home, `CURL_HOME`, `WGETRC` and
/// `XDG_CONFIG_HOME` in the context's environment point curl, wget and git at their files. The
/// test process has none of them: a rule that read it would miss every one.
#[test]
fn project_tools_find_the_same_home_configuration_when_only_userprofile_is_set() {
    use super::super::local_hosts::{curlrc_paths, wgetrc_paths};
    let dir = tempfile::tempdir().unwrap();
    let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let git = home.join("settings/git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(
        git.join("config"),
        "[url \"https://example.invalid/team/\"]\ninsteadOf = team:\n",
    )
    .unwrap();
    let inherited = super::InheritedEnv::from_vars([
        ("USERPROFILE", home.as_os_str().to_owned()),
        ("CURL_HOME", home.join("curl").into_os_string()),
        ("WGETRC", home.join("wget/options").into_os_string()),
        ("XDG_CONFIG_HOME", home.join("settings").into_os_string()),
    ]);
    let curl = curlrc_paths(Some(&home), None, &inherited).unwrap();
    assert_eq!(curl.first(), Some(&home.join("curl/.curlrc")));
    let wget = wgetrc_paths(Some(&home), None, &[], &inherited).unwrap();
    assert_eq!(wget.last(), Some(&home.join("wget/options")));
    let ctx = super::MatchContext::default()
        .with_home_dir(&home)
        .with_inherited_env(inherited);
    let env = [("GIT_CONFIG_NOSYSTEM".to_owned(), "true".to_owned())];
    let rules = super::load_global_git_url_rules(&env, &test_repo(), &ctx);
    assert!(!rules.failed_closed);
    assert_eq!(
        rules.instead_of,
        [("team:".into(), "https://example.invalid/team/".into())]
    );
}

#[test]
fn folder_searches_pick_up_directories_created_after_the_first_lookup() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let ctx = super::MatchContext::for_run(&base)
        .with_inherited_env(crate::matrix::InheritedEnv::empty_known());
    let docs = base.join("docs");
    let notes = docs.join("notes");
    let git = base.join(".git");
    for missing in [&docs, &notes, &git] {
        assert!(ctx.cached_canonicalize(missing).is_none());
    }
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::create_dir(&git).unwrap();
    let overview = docs.join("overview.md");
    std::fs::write(&overview, b"Overview").unwrap();
    let file = notes.join("intro.md");
    std::fs::write(&file, b"Notes").unwrap();
    let resolved = super::resolve_logical_path_for_ctx("docs/**/*.md", Some(&base), &ctx);
    let matches: std::collections::BTreeSet<_> = super::expand_on_disk_glob(resolved, &ctx)
        .into_iter()
        .map(|r| r.path)
        .collect();
    assert_eq!(matches, [overview, file].into_iter().collect());
    let repo = super::resolve_git_repo_for_dir(&docs, &ctx).unwrap();
    assert_eq!(repo.git_dir, git);
    assert!(!super::git_index_may_hold_secrets(&docs, &ctx));
    assert!(
        super::scan_search_dir_for_protection(crate::matrix::shipped_matrix(), &ctx, &docs)
            .is_none()
    );
}

#[cfg(unix)]
#[test]
fn a_project_folder_alias_and_its_physical_path_place_an_ordinary_document_in_the_same_tree() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let project = base.join("project");
    let docs = project.join("docs");
    let alias = base.join("active");
    std::fs::create_dir_all(&docs).unwrap();
    symlink(&project, &alias).unwrap();
    let file = docs.join("intro.md");
    std::fs::write(&file, b"Notes").unwrap();
    let ctx = super::MatchContext::for_run(&alias)
        .with_inherited_env(crate::matrix::InheritedEnv::empty_known());
    assert!(!super::escapes_root_via_symlink(&file, &file, &alias, &ctx));
    assert!(!super::path_climbs_above_root(
        &docs, "intro.md", &alias, &ctx
    ));
}

#[test]
fn ordinary_project_roots_can_be_read_before_and_after_their_paths_are_prepared() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let project = base.join("project");
    let docs = project.join("docs");
    let state = base.join("state");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::create_dir(&state).unwrap();
    let ctx = super::MatchContext {
        state_root: Some(state),
        read_roots: vec![project.clone()],
        ..Default::default()
    };
    for ctx in [ctx.clone(), ctx.prepare_for_classification()] {
        assert_eq!(super::read_root_for_dir(&docs, &ctx), Some(project.clone()));
        assert!(super::read_root_for_dir(&base, &ctx).is_none());
    }
}

#[test]
fn a_git_commit_with_file_redirection_is_distinguished_from_one_using_standard_streams() {
    let matrix = crate::matrix::shipped_matrix();
    let ctx = super::MatchContext::default()
        .with_inherited_env(crate::matrix::InheritedEnv::empty_known());
    for (line, commit_only) in [
        ("git commit -m draft", true),
        ("git commit -m draft < input.txt", false),
        ("git commit -m draft > output.txt", false),
        ("git commit -m draft < /dev/null > /dev/stdout", true),
    ] {
        assert_eq!(
            super::is_s1_commit_or_verified_push_segment(matrix, line, &ctx, &[]),
            commit_only,
            "{line}"
        );
    }
}

#[test]
fn filters_using_their_standard_streams_are_distinguished_from_named_files() {
    let matrix = crate::matrix::shipped_matrix();
    for (stage, streams_only, redirects_file) in [
        ("cat", true, false),
        ("cat notes.txt", false, false),
        ("printf Draft > /dev/stdout", true, false),
        ("printf Draft > notes.txt", false, true),
        ("cat < notes.txt", false, true),
    ] {
        assert_eq!(
            super::segment_reads_no_files(matrix, stage),
            streams_only,
            "{stage}"
        );
        assert_eq!(
            super::segment_has_file_redirect(stage),
            redirects_file,
            "{stage}"
        );
    }
}

#[test]
fn an_interrupted_folder_walk_still_applies_the_configured_entry_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    std::fs::write(root.join("notes.txt"), b"Draft").unwrap();
    let matrix = crate::matrix::shipped_matrix();
    for (cap, expected) in [(0, Some("unknown")), (10, None)] {
        let ctx = super::MatchContext::for_run(&root)
            .with_inherited_env(crate::matrix::InheritedEnv::empty_known())
            .with_tree_walk_entry_cap(cap)
            .with_walk_budget(std::time::Duration::from_secs(5));
        let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _cache = ctx.eval_state.lock().unwrap();
            panic!("folder lookup interrupted")
        }));
        assert!(interrupted.is_err());
        let result = super::scan_search_dir_for_protection(matrix, &ctx, &root);
        assert_eq!(result.as_ref().map(|c| c.action_id.as_str()), expected);
    }
}

#[test]
fn separate_and_attached_split_string_options_keep_the_same_display_arguments() {
    let original = ["printf", "%s", "release notes"]
        .map(str::to_owned)
        .to_vec();
    for env in [
        vec!["env", "-S", "printf %s 'release notes'"],
        vec!["env", "-Sprintf %s 'release notes'"],
        vec!["env", "--split-string=printf %s 'release notes'"],
    ] {
        let stripped = super::strip_shell_wrappers(env.into_iter().map(str::to_owned).collect());
        assert!(stripped.argv.is_empty());
        let nested = stripped.nested_scripts.first().unwrap();
        assert_eq!(
            super::shell_part_argvs(nested, &super::InheritedEnv::empty_known()).unwrap(),
            std::slice::from_ref(&original)
        );
    }
}

#[test]
fn a_directory_created_since_path_lookup_is_included_in_the_recursive_search_budget() {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let docs = root.join("docs");
    let ctx = super::MatchContext::for_run(&root)
        .with_inherited_env(crate::matrix::InheritedEnv::empty_known())
        .with_tree_walk_entry_cap(0);
    assert!(ctx.cached_canonicalize(&docs).is_none());
    std::fs::create_dir(&docs).unwrap();
    let argv = ["grep", "-r", "intro", "docs"].map(str::to_owned);
    let result = super::walk_recursive_search_targets(
        crate::matrix::shipped_matrix(),
        &ctx,
        "grep",
        &argv,
        false,
        &super::ShippedLevels,
    )
    .unwrap();
    assert_eq!(result.action_id, "unknown");
    assert_eq!(result.level, crate::decision::ALWAYS_HUMAN);
}

/// With no home folder of its own, the context finds git's home settings through `HOME` in its
/// environment. The test process's `HOME` is another folder: a rule that read it would miss them.
#[test]
fn the_repository_home_setting_is_consulted_for_a_project_without_local_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let project = home.join("project");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    let mut ctx =
        super::MatchContext::for_run(project).with_inherited_env(super::InheritedEnv::from_vars([
            ("HOME", home.as_os_str().to_owned()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_CONFIG_GLOBAL", "".into()),
            ("XDG_CONFIG_HOME", home.join("settings").into_os_string()),
        ]));
    ctx.home_dir = None;
    assert!(!super::git_hooks_present(&ctx));
    std::fs::write(
        home.join(".gitconfig"),
        "[core]\n hooksPath = custom-hooks\n",
    )
    .unwrap();
    assert!(super::git_hooks_present(&ctx));
}

#[cfg(unix)]
#[test]
fn a_read_folder_alias_for_a_regular_document_keeps_the_document_readable() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let project = base.join("project");
    let docs = base.join("docs");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(&docs).unwrap();
    std::fs::write(docs.join("notes.txt"), "Draft").unwrap();
    symlink("notes.txt", docs.join("latest.txt")).unwrap();
    let ctx = super::MatchContext::for_run(&project)
        .with_inherited_env(crate::matrix::InheritedEnv::empty_known())
        .with_read_roots([docs.clone()]);
    let m = crate::matrix::shipped_matrix();
    for file in ["latest.txt", "notes.txt"] {
        let result = super::classify_call(
            m,
            &ctx,
            &super::ToolCall::Read {
                path: docs.join(file).to_str().unwrap().to_owned(),
            },
        );
        assert_eq!(result.action_id, "fs.read", "{file}");
    }
}

#[test]
fn when_only_a_run_root_is_known_the_activity_view_places_the_next_command_in_the_selected_folder()
{
    let dir = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(dir.path()).unwrap();
    std::fs::create_dir(base.join("notes")).unwrap();
    std::fs::write(base.join("notes/draft.txt"), "Draft").unwrap();
    let mut ctx = super::MatchContext::for_run(&base)
        .with_inherited_env(crate::matrix::InheritedEnv::empty_known());
    ctx.cwd = None;
    let step = super::classify_call_with_map(
        crate::matrix::shipped_matrix(),
        &ctx,
        &super::ToolCall::Bash {
            command: "cd notes && cat draft.txt".to_owned(),
        },
        super::CommandMap::builtin_ref(),
        &super::ShippedLevels,
    );
    let parts: Vec<_> = step
        .part_decisions
        .iter()
        .map(|p| (p.command.as_str(), p.action_id.as_str()))
        .collect();
    assert_eq!(parts, [("cd", "fs.read"), ("cat", "fs.read")]);
}

#[test]
fn walk_budget_override_reads_milliseconds_and_defaults_when_unset() {
    use std::env::VarError;
    use std::time::Duration;
    assert_eq!(
        super::walk_budget_from_env_value(Err(VarError::NotPresent)),
        super::MAX_WALK_DURATION
    );
    assert_eq!(
        super::walk_budget_from_env_value(Ok("0".to_owned())),
        Duration::ZERO
    );
    assert_eq!(
        super::walk_budget_from_env_value(Ok(" 2500 ".to_owned())),
        Duration::from_millis(2500)
    );
}

#[test]
#[should_panic(expected = "whole number of milliseconds")]
fn walk_budget_override_that_is_not_a_number_panics() {
    super::walk_budget_from_env_value(Ok("abc".to_owned()));
}

#[test]
#[should_panic(expected = "whole number of milliseconds")]
fn walk_budget_override_that_is_empty_panics() {
    super::walk_budget_from_env_value(Ok(String::new()));
}

#[test]
#[should_panic(expected = "not usable")]
fn walk_budget_override_that_is_not_unicode_panics() {
    super::walk_budget_from_env_value(Err(std::env::VarError::NotUnicode(
        std::ffi::OsString::from("x"),
    )));
}

#[test]
fn dev_null_names_the_empty_git_config_from_any_working_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let run = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let ctx = super::MatchContext {
        cwd: Some(run.clone()),
        run_root: Some(run.clone()),
        ..Default::default()
    };
    assert_eq!(
        super::git_config_env_file("/dev/null", Some(&run), &ctx),
        Some(std::path::PathBuf::from("/dev/null"))
    );
    // Anything else is still placed against the working folder.
    assert_eq!(
        super::git_config_env_file("cfg", Some(&run), &ctx),
        Some(run.join("cfg"))
    );
}

/// Tests put fixture paths into command lines in single quotes. Unquoted, a shell reads each
/// `\` of a Windows path as an escape, so the command names another path (`C:Users…`, which is
/// drive-relative) and a test passes or fails for that reason on Windows only.
#[test]
fn a_single_quoted_windows_path_is_read_as_written() {
    let matrix = crate::matrix::shipped_matrix();
    let fixture = r"C:\Users\RUNNER~1\AppData\Local\Temp\t-0\cfg";
    let read = |line: &str| {
        let parsed = super::parse_segment_redirects(line);
        super::strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref())
    };
    let env = read(&format!("GIT_CONFIG_GLOBAL='{fixture}' git fetch origin"));
    assert_eq!(
        env.env_assignments,
        [("GIT_CONFIG_GLOBAL".to_owned(), fixture.to_owned())]
    );
    assert_eq!(env.argv, ["git", "fetch", "origin"]);
    let key = read(&format!(
        "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0='url.{fixture}/.insteadOf' git fetch origin"
    ));
    assert_eq!(
        key.env_assignments[1].1,
        format!("url.{fixture}/.insteadOf")
    );
    let arg = read(&format!("cd '{fixture}/src'"));
    assert_eq!(arg.argv, ["cd".to_owned(), format!("{fixture}/src")]);
}

/// `gitdir:` and `onbranch:` patterns match as git's `wildmatch` with `WM_PATHNAME` does.
#[test]
fn git_wildmatch_follows_gits_pathname_rules() {
    let plenty = std::cell::Cell::new(usize::MAX);
    let wm = |p: &str, t: &str, icase: bool| super::git_wildmatch(p, t, icase, &plenty);
    let yes = [
        ("/home/me/work/**", "/home/me/work/repo/.git", false),
        ("**/repo/.git", "/home/me/work/repo/.git", false),
        ("/home/**/.git", "/home/me/work/repo/.git", false),
        ("/home/**/.git", "/home/.git", false),
        ("/home/me/*/repo/.git", "/home/me/work/repo/.git", false),
        ("/home/me/w?rk/**", "/home/me/work/x", false),
        ("/home/me/[vw]ork/**", "/home/me/work/x", false),
        ("/home/me/[!v]ork/**", "/home/me/work/x", false),
        ("/home/me/[a-z]ork/**", "/home/me/work/x", false),
        ("/home/me/\\*/x", "/home/me/*/x", false),
        ("/HOME/ME/WORK/**", "/home/me/work/x", true),
        ("release/**", "release/1.0/hotfix", false),
        ("main", "main", false),
    ];
    for (p, t, icase) in yes {
        assert_eq!(wm(p, t, icase), Some(true), "{p:?} should match {t:?}");
    }
    let no = [
        ("/home/me/*/.git", "/home/me/work/repo/.git", false),
        ("/home/me/w?rk/**", "/home/me/w/rk/x", false),
        ("/home/me/[v]ork/**", "/home/me/work/x", false),
        ("/home/me/[!w]ork/**", "/home/me/work/x", false),
        ("/HOME/ME/WORK/**", "/home/me/work/x", false),
        ("/home/me/[work/**", "/home/me/work/x", false),
        ("release/**", "main", false),
        ("main", "main2", false),
    ];
    for (p, t, icase) in no {
        assert_eq!(wm(p, t, icase), Some(false), "{p:?} should not match {t:?}");
    }
    // What it does not handle fails closed instead of guessing.
    assert_eq!(wm("/home/[[:alpha:]]ork/**", "/home/work/x", false), None);
    assert_eq!(wm(&"a".repeat(5000), "a", false), None);
    assert_eq!(
        wm(&"*a".repeat(33), "a", false),
        None,
        "more than 32 runs of `*`"
    );
    assert_eq!(wm(&"*a".repeat(32), &"a".repeat(32), false), Some(true));
    // A `[` set that ends in a lone `\\` can't be read: refused.
    assert_eq!(wm("/x/[a\\", "/x/a", false), None);
    assert_eq!(wm("/x/[a-\\", "/x/a", false), None);
    // `gitdir/i:` folds ASCII letters only, as git's `WM_CASEFOLD` does.
    assert_eq!(wm("/x/A", "/x/a", true), Some(true));
    assert_eq!(wm("/x/a", "/x/A", true), Some(true));
    assert_eq!(wm("/x/\u{c9}", "/x/\u{e9}", true), Some(false));
    // ... and only where git folds: the text and plain pattern letters. A range also matches a
    // lowercase letter whose uppercase form it holds; set letters and escaped letters are compared
    // as written (wildmatch.c).
    assert_eq!(
        wm("[A-Z]x", "qx", true),
        Some(true),
        "`q` matches through its uppercase form"
    );
    assert_eq!(wm("[A-Z]x", "qx", false), Some(false));
    // git compares a range's low end on its own first: `[c-a]` is empty as a range, yet
    // matches `c`.
    assert_eq!(wm("[c-a]", "c", false), Some(true));
    assert_eq!(wm("[c-a]", "b", false), Some(false));
    assert_eq!(wm("[Z-a]", "z", true), Some(true), "`Z` is in `Z-a`");
    assert_eq!(wm("[Z-a]", "A", true), Some(true), "`A` folds to `a`");
    assert_eq!(wm("[Z-a]", "b", true), Some(false));
    assert_eq!(wm("[Z-a]", "z", false), Some(false));
    assert_eq!(
        wm("[A]", "a", true),
        Some(false),
        "a set letter is not folded"
    );
    assert_eq!(
        wm("\\A", "a", true),
        Some(false),
        "an escaped letter is not folded"
    );
    // `**\/` is a whole component too, but needs at least the `/`.
    assert_eq!(wm("/a/**\\/c/**", "/a/x/y/c/.git", false), Some(true));
    assert_eq!(wm("/a/**\\/c", "/a/c", false), Some(false));
    assert_eq!(wm("/a/**/c", "/a/c", false), Some(true));
    // Matching stops when its steps run out, and fails closed: `a` against `a` takes two (the
    // letter, then the end of the pattern).
    let steps = |n: usize| {
        let left = std::cell::Cell::new(n);
        (super::git_wildmatch("a", "a", false, &left), left.get())
    };
    assert_eq!(steps(2), (Some(true), 0));
    assert_eq!(steps(1), (None, 0));
    let none_left = std::cell::Cell::new(0);
    assert_eq!(
        super::git_wildmatch("/home/*/x", "/home/me/x", false, &none_left),
        None
    );
}

/// What `[includeIf]` conditions and include paths Tamma can't place fail closed (`None`), as
/// do a header past the walk deadline and a git dir that isn't Unicode; the rest follow git.
#[test]
fn git_include_conditions_follow_git_or_fail_closed() {
    use std::path::{Path, PathBuf};
    let home = PathBuf::from("/h");
    let git_dir = PathBuf::from("/h/work/repo/.git");
    let inc = super::GitConfigIncludes::new(vec![git_dir.clone()], Some(home.as_path()));
    let cfg = Path::new("/h/.gitconfig");
    let cond = |c: &str| super::git_config_include_condition(c, cfg, &inc);
    assert_eq!(cond("hasconfig:remote.*.url:https://x/**"), None);
    assert_eq!(cond("gitdir:~someone/work/"), None, "~user can't be placed");
    assert_eq!(cond("gitdir:~/work/"), Some(true));
    assert_eq!(cond("gitdir:~/other/"), Some(false));
    assert_eq!(
        cond("gitdir:work/repo/.git"),
        Some(true),
        "**/ before a relative pattern"
    );
    assert_eq!(cond("onbranch:release/"), Some(true));
    assert_eq!(cond("unknownkind:x"), None, "a kind a later git may know");
    assert_eq!(cond("gitdir/i:~/WORK/"), Some(true));
    assert_eq!(cond("gitdir:~/WORK/"), Some(false));

    let no_home = super::GitConfigIncludes::new(vec![git_dir.clone()], None);
    assert_eq!(
        super::git_config_include_condition("gitdir:~/work/", cfg, &no_home),
        None,
        "~/ with no home"
    );
    // Each header takes a matching step, even one with no wildcard to match.
    let spent = super::GitConfigIncludes::new(vec![git_dir], Some(home.as_path()));
    spent.match_steps.set(0);
    assert_eq!(
        super::git_config_include_condition("gitdir:/h/work/repo/.git", cfg, &spent),
        None
    );
}

#[cfg(unix)]
#[test]
fn a_git_dir_that_is_not_unicode_fails_closed() {
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    let dir = PathBuf::from(std::ffi::OsStr::from_bytes(b"/h/w\xff/.git"));
    assert_eq!(super::git_config_slashed(&dir), None);
    let inc = super::GitConfigIncludes::new(vec![dir], None);
    assert_eq!(
        super::git_config_include_condition("gitdir:/h/**", Path::new("/h/.gitconfig"), &inc),
        None
    );
}

#[test]
fn git_config_slashed_writes_paths_as_gitdir_sees_them() {
    use std::path::Path;
    let s = |p: &str| super::git_config_slashed(Path::new(p));
    assert_eq!(
        s(r"\\?\UNC\srv\share\r\.git").as_deref(),
        Some("//srv/share/r/.git")
    );
    assert_eq!(s(r"\\?\C:\r\.git").as_deref(), Some("C:/r/.git"));
    assert_eq!(s(r"C:\r\.git").as_deref(), Some("C:/r/.git"));
    assert_eq!(s("/r/.git").as_deref(), Some("/r/.git"));
}

/// `gitdir:./` is relative to the including file's folder, resolved through links, and that
/// folder is matched literally, as git's `include_by_gitdir` does.
#[test]
fn gitdir_dot_slash_is_relative_to_the_including_file() {
    let root = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(root.path()).unwrap();
    for dir in [
        "cfg/repo/.git",
        "c[ab]g",
        "cag/repo/.git",
        "cfg/a/b/c/d/e/f",
    ] {
        std::fs::create_dir_all(base.join(dir)).unwrap();
    }
    for file in [
        "cfg/x.gitconfig",
        "c[ab]g/x.gitconfig",
        "cfg/a/b/c/d/e/f/x.gitconfig",
    ] {
        std::fs::write(base.join(file), "").unwrap();
    }
    let at = |git_dir: &str, cfg: &str, cond: &str| {
        let inc = super::GitConfigIncludes::new(vec![base.join(git_dir)], None);
        super::git_config_include_condition(cond, &base.join(cfg), &inc)
    };
    assert_eq!(
        at("cfg/repo/.git", "cfg/x.gitconfig", "gitdir:./repo/"),
        Some(true)
    );
    assert_eq!(
        at("cfg/repo/.git", "cfg/x.gitconfig", "gitdir:./other/"),
        Some(false)
    );
    // `[ab]` in the including folder's name is literal, not a set matching `cag`.
    assert_eq!(
        at("cag/repo/.git", "c[ab]g/x.gitconfig", "gitdir:./repo/"),
        Some(false)
    );
    // A git dir shorter than the including folder can't match it.
    assert_eq!(
        at(
            "cfg/repo/.git",
            "cfg/a/b/c/d/e/f/x.gitconfig",
            "gitdir:./**"
        ),
        Some(false)
    );
    // An including file that can't be resolved fails closed.
    assert_eq!(
        at("cfg/repo/.git", "missing/x.gitconfig", "gitdir:./repo/"),
        None
    );
}

#[test]
fn git_config_include_paths_git_cannot_place_fail_closed() {
    use std::path::{Path, PathBuf};
    let inc = Path::new("/h/.gitconfig");
    let home = Path::new("/h");
    let p = |v: &str, h: Option<&Path>| super::git_config_include_path(v, inc, h);
    assert_eq!(
        p("~/x.inc", Some(home)),
        Some(PathBuf::from("/h").join("x.inc"))
    );
    assert_eq!(p("~/x.inc", None), None, "~/ with no home");
    assert_eq!(p("~someone/x.inc", Some(home)), None);
    assert_eq!(p("%(prefix)/etc/x.inc", Some(home)), None);
    assert_eq!(
        p("x.inc", Some(home)),
        Some(PathBuf::from("/h").join("x.inc"))
    );
    assert_eq!(
        super::git_config_include_path("x.inc", Path::new("/"), None),
        None,
        "no folder to resolve from"
    );
}

/// Where an include is on disk: `..` after a link resolves from the link's target, as the
/// kernel does. A path with nothing that resolves gives `None`, and counts as writable.
#[test]
fn git_config_resolved_location_follows_the_kernel() {
    use std::path::PathBuf;
    let root = tempfile::tempdir().unwrap();
    // Tamma's own spelling: on Windows `std::fs::canonicalize` gives a `\\?\` path, and the
    // resolved location is a plain one.
    let base = tamma_core::paths::canonicalize(root.path()).unwrap();
    std::fs::create_dir_all(base.join("real/sub")).unwrap();
    assert_eq!(
        super::git_config_resolved_location(&base.join("real/sub/missing/x.inc")),
        Some(base.join("real/sub/missing/x.inc"))
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(base.join("real/sub"), base.join("lnk")).unwrap();
        assert_eq!(
            super::git_config_resolved_location(&base.join("lnk/../x.inc")),
            Some(base.join("real/x.inc"))
        );
    }
    let relative = PathBuf::from("no-such-folder-tamma-test/x.inc");
    assert_eq!(super::git_config_resolved_location(&relative), None);

    let ctx = super::MatchContext::for_run(base.join("real"))
        .with_inherited_env(super::InheritedEnv::empty_known());
    let mut inc = super::GitConfigIncludes::new(Vec::new(), None);
    inc.targets.push(relative);
    assert!(super::git_config_includes_writable(&inc, &ctx));
}

/// A repo for loaders whose tests don't use `includeIf "gitdir:"`.
fn test_repo() -> super::GitRepoInfo {
    let git_dir = std::path::PathBuf::from("/tamma-test-no-repo/.git");
    super::GitRepoInfo {
        common_dir: git_dir.clone(),
        git_dir,
        written_git_dir: None,
    }
}

/// A `gitdir:./` pattern from a config at the root is `/<rest>`, not `//<rest>`.
#[test]
fn gitdir_dot_slash_from_the_root_has_one_slash() {
    use std::path::Path;
    assert_eq!(
        super::git_config_dot_slash_pattern(Path::new("/.gitconfig"), "work/"),
        Some(("/work/".to_owned(), 1))
    );
    assert_eq!(
        super::git_config_dot_slash_pattern(Path::new("/h/.gitconfig"), "work/"),
        Some(("/h/work/".to_owned(), 3))
    );
}

/// One read takes at most 4 MiB from disk, the file and every file it includes together: at the
/// cap it is read, one file more fails closed. No clock is involved.
#[test]
fn a_config_read_stops_at_its_byte_cap() {
    const MIB: usize = 1024 * 1024;
    let root = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(root.path()).unwrap();
    // A file of exactly 1 MiB (the per-file cap) that starts with `head`.
    let write = |name: &str, head: &str| {
        let mut text = head.to_owned();
        while text.len() < MIB {
            let line = "# padding padding padding padding padding padding padding padding\n";
            text.push_str(&line[..line.len().min(MIB - text.len())]);
        }
        text.truncate(MIB - 1);
        text.push('\n');
        std::fs::write(base.join(name), &text).unwrap();
        base.join(name)
    };
    let read = |included: usize| {
        let mut head = "[include]\n".to_owned();
        for i in 0..included {
            let inc = write(&format!("inc{i}"), "");
            head.push_str(&format!(
                "\tpath = {}\n",
                super::git_config_slashed(&inc).unwrap()
            ));
        }
        let top = write("top", &head);
        let mut includes = super::GitConfigIncludes::new(Vec::new(), None);
        let failed = super::parse_git_config_into(
            &top,
            true,
            true,
            &mut std::collections::BTreeMap::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            &mut includes,
        );
        (failed, includes.bytes_read)
    };
    assert_eq!(read(3), (false, 4 * MIB as u64), "at the cap");
    assert!(read(4).0, "one file past the cap");
}

/// A run repo with a network `origin`, and a nested repo whose `origin` is another network URL.
fn run_and_nested_repo() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let run = tamma_core::paths::canonicalize(tmp.path())
        .unwrap()
        .join("run");
    let nested = run.join("vendor/lib");
    for (dir, url) in [
        (&run, "https://example.com/run.git"),
        (&nested, "https://example.com/other.git"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
        for args in [&["init", "-q"][..], &["remote", "add", "origin", url][..]] {
            let ok = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .status()
                .unwrap();
            assert!(ok.success());
        }
    }
    (tmp, run, nested)
}

/// S1's trailing `git push <remote> tamma/…` counts only for the run's own remote: a `GIT_DIR`
/// naming another repo makes `origin` that repo's, whatever its URL.
#[test]
fn an_s1_push_to_another_repos_origin_is_not_the_runs() {
    let (_tmp, run, nested) = run_and_nested_repo();
    let matrix = crate::matrix::shipped_matrix();
    let ctx =
        super::MatchContext::for_run(&run).with_inherited_env(super::InheritedEnv::empty_known());
    let n = nested.join(".git");
    let n = n.display();
    for (line, runs_own) in [
        ("git push origin tamma/x".to_owned(), true),
        ("GIT_DIR=.git git push origin tamma/x".to_owned(), true),
        (format!("GIT_DIR='{n}' git push origin tamma/x"), false),
        (
            format!("GIT_COMMON_DIR='{n}' git push origin tamma/x"),
            false,
        ),
    ] {
        assert_eq!(
            super::is_s1_commit_or_verified_push_segment(matrix, &line, &ctx, &[None]),
            runs_own,
            "{line}"
        );
    }
}

/// `branch.owned_by_run` is inferred only for a push to the run's own remote: `--git-dir` or
/// `GIT_DIR` naming another repo makes `origin` that repo's, whatever its URL.
#[test]
fn a_push_to_another_repos_origin_is_not_owned_by_the_run() {
    let (_tmp, run, nested) = run_and_nested_repo();
    let ctx =
        super::MatchContext::for_run(&run).with_inherited_env(super::InheritedEnv::empty_known());
    let n = nested.join(".git").display().to_string();
    let owned = |words: &[&str], env: &[(String, String)]| {
        let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
        let peeled = super::peel_git_global_options(&words, &ctx);
        let dirs = super::CommandGitDirs::of(Some(&peeled), env, &ctx);
        let mut facts = crate::matrix::FactSet::new();
        super::infer_bash_facts("git", &peeled.argv, &ctx, &dirs, env, &mut facts);
        facts.get("branch.owned_by_run").map(str::to_owned)
    };
    let git_dir_env = vec![("GIT_DIR".to_owned(), n.clone())];
    let git_dir_opt = format!("--git-dir={n}");
    assert_eq!(
        owned(&["git", "push", "origin", "tamma/x"], &[]).as_deref(),
        Some("true"),
        "control: the run's origin"
    );
    assert_eq!(
        owned(&["git", "--git-dir=.git", "push", "origin", "tamma/x"], &[]).as_deref(),
        Some("true"),
        "control: the run's git dir named"
    );
    for (label, words, env) in [
        (
            "--git-dir",
            vec!["git", git_dir_opt.as_str(), "push", "origin", "tamma/x"],
            Vec::new(),
        ),
        (
            "GIT_DIR",
            vec!["git", "push", "origin", "tamma/x"],
            git_dir_env.clone(),
        ),
    ] {
        assert_eq!(owned(&words, &env), None, "{label}");
    }
}

/// A push from inside a nested repo, after `-C` or a `cd`, writes to that repo's `origin`,
/// not the run's: it is never the run's own branch, even with no git dir named.
#[test]
fn a_push_from_a_nested_repo_is_not_owned_by_the_run() {
    let (_tmp, run, nested) = run_and_nested_repo();
    let base =
        super::MatchContext::for_run(&run).with_inherited_env(super::InheritedEnv::empty_known());
    let owned = |words: &[&str], cwd: Option<&std::path::Path>| {
        let mut ctx = base.clone();
        ctx.cwd = cwd.map(std::path::Path::to_path_buf);
        let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
        let peeled = super::peel_git_global_options(&words, &ctx);
        let dirs = super::CommandGitDirs::of(Some(&peeled), &[], &ctx);
        let git_ctx = super::git_cwd_ctx(&ctx, &dirs);
        let mut facts = crate::matrix::FactSet::new();
        super::infer_bash_facts("git", &peeled.argv, &git_ctx, &dirs, &[], &mut facts);
        facts.get("branch.owned_by_run").map(str::to_owned)
    };
    let push = ["git", "push", "origin", "tamma/x"];
    let subdir = run.join("src");
    std::fs::create_dir_all(&subdir).unwrap();
    assert_eq!(owned(&push, None).as_deref(), Some("true"), "control");
    assert_eq!(
        owned(&push, Some(&subdir)).as_deref(),
        Some("true"),
        "control: a folder of the run's repo"
    );
    assert_eq!(
        owned(
            &["git", "-C", "vendor/lib", "push", "origin", "tamma/x"],
            None
        ),
        None,
        "git -C vendor/lib"
    );
    assert_eq!(owned(&push, Some(&nested)), None, "cd vendor/lib");
}

/// S1's trailing push run after `cd` into a nested repo is that repo's, not the run's.
#[test]
fn an_s1_push_after_cd_into_a_nested_repo_is_not_the_runs() {
    let (_tmp, run, nested) = run_and_nested_repo();
    let matrix = crate::matrix::shipped_matrix();
    let ctx =
        super::MatchContext::for_run(&run).with_inherited_env(super::InheritedEnv::empty_known());
    let line = "git push origin tamma/x";
    assert!(super::is_s1_commit_or_verified_push_segment(
        matrix,
        line,
        &ctx,
        &[Some(run.clone())]
    ));
    assert!(!super::is_s1_commit_or_verified_push_segment(
        matrix,
        line,
        &ctx,
        &[Some(nested.clone())]
    ));
    assert!(!super::is_s1_commit_or_verified_push_segment(
        matrix,
        line,
        &ctx,
        &[Some(run), Some(nested)]
    ));
}

/// With no run folder on disk, or git dirs the line can't read, nothing vouches for a push
/// remote: the name is not verified and the branch is not the run's.
#[test]
fn a_push_remote_with_no_run_folder_is_not_verified() {
    let (_tmp, run, _nested) = run_and_nested_repo();
    let dirs = |ctx: &super::MatchContext| super::CommandGitDirs::of(None, &[], ctx);
    let real =
        super::MatchContext::for_run(&run).with_inherited_env(super::InheritedEnv::empty_known());
    assert!(super::is_run_repo_push_remote(
        "origin",
        &real,
        &dirs(&real),
        &[]
    ));
    let mut tainted = real.clone();
    tainted.git_dirs_tainted = true;
    assert!(!super::is_run_repo_push_remote(
        "origin",
        &tainted,
        &dirs(&tainted),
        &[]
    ));
    for ctx in [
        super::MatchContext::default().with_inherited_env(super::InheritedEnv::empty_known()),
        super::MatchContext::for_run("/tamma-test-missing/run")
            .with_inherited_env(super::InheritedEnv::empty_known()),
    ] {
        let d = dirs(&ctx);
        assert!(!super::is_verified_configured_git_remote_for(
            "origin",
            true,
            &ctx,
            &d,
            &[]
        ));
        assert!(!super::is_verified_configured_git_remote_for(
            "origin",
            false,
            &ctx,
            &d,
            &[]
        ));
        assert!(!super::is_run_repo_push_remote("origin", &ctx, &d, &[]));
    }
}

/// A git dir the line names but Tamma can't place or open (`GIT_DIR=$X`, or one outside the
/// project, here a repo whose `origin` has the run's own URL) leaves the repo git uses unknown:
/// the push is never the run's own, on the per-part path or S1's. Falling back to the folder's
/// repo would read the run's.
#[test]
fn a_push_through_a_git_dir_that_cant_be_placed_is_not_the_runs() {
    let (tmp, run, _nested) = run_and_nested_repo();
    let outside = tamma_core::paths::canonicalize(tmp.path())
        .unwrap()
        .join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    for args in [
        &["init", "-q"][..],
        &["remote", "add", "origin", "https://example.com/run.git"][..],
    ] {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(&outside)
            .status()
            .unwrap();
        assert!(ok.success());
    }
    let ctx =
        super::MatchContext::for_run(&run).with_inherited_env(super::InheritedEnv::empty_known());
    let o = outside.join(".git").display().to_string();
    let owned = |words: &[&str], env: &[(String, String)]| {
        let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
        let peeled = super::peel_git_global_options(&words, &ctx);
        let dirs = super::CommandGitDirs::of(Some(&peeled), env, &ctx);
        let git_ctx = super::git_cwd_ctx(&ctx, &dirs);
        let mut facts = crate::matrix::FactSet::new();
        super::infer_bash_facts("git", &peeled.argv, &git_ctx, &dirs, env, &mut facts);
        facts.get("branch.owned_by_run").map(str::to_owned)
    };
    let env = |k: &str, v: &str| vec![(k.to_owned(), v.to_owned())];
    let push = ["git", "push", "origin", "tamma/x"];
    assert_eq!(owned(&push, &[]).as_deref(), Some("true"), "control");
    // Controls: the run's own git dir or common dir, named relative or absolute, is the run's.
    let own = run.join(".git").display().to_string();
    let own_opt = format!("--git-dir={own}");
    for (label, words, e) in [
        ("GIT_DIR=.git", push.to_vec(), env("GIT_DIR", ".git")),
        ("GIT_DIR=<run>/.git", push.to_vec(), env("GIT_DIR", &own)),
        (
            "GIT_COMMON_DIR=<run>/.git",
            push.to_vec(),
            env("GIT_COMMON_DIR", &own),
        ),
        (
            "--git-dir=<run>/.git",
            vec!["git", own_opt.as_str(), "push", "origin", "tamma/x"],
            Vec::new(),
        ),
    ] {
        assert_eq!(
            owned(&words, &e).as_deref(),
            Some("true"),
            "control: {label}"
        );
    }
    let git_dir_opt = format!("--git-dir={o}");
    for (label, words, e) in [
        ("GIT_DIR=$X", push.to_vec(), env("GIT_DIR", "$X")),
        (
            "GIT_COMMON_DIR=$X",
            push.to_vec(),
            env("GIT_COMMON_DIR", "$X"),
        ),
        ("GIT_DIR=<outside>", push.to_vec(), env("GIT_DIR", &o)),
        (
            "--git-dir=<outside>",
            vec!["git", git_dir_opt.as_str(), "push", "origin", "tamma/x"],
            Vec::new(),
        ),
    ] {
        assert_eq!(owned(&words, &e), None, "{label}");
    }
    let matrix = crate::matrix::shipped_matrix();
    let s1 = |line: &str| {
        super::is_s1_commit_or_verified_push_segment(matrix, line, &ctx, &[Some(run.clone())])
    };
    assert!(s1("git push origin tamma/x"), "control");
    for line in [
        "GIT_DIR=$X git push origin tamma/x".to_owned(),
        "GIT_COMMON_DIR=$X git push origin tamma/x".to_owned(),
        format!("GIT_DIR='{o}' git push origin tamma/x"),
        format!("git --git-dir='{o}' push origin tamma/x"),
    ] {
        assert!(!s1(&line), "{line}");
    }
}

/// A `--git-dir` or `--work-tree` whose path can't be resolved because the classification's
/// path budget ran out is outside, as a `-C` there is: the git dir is unknown, so a push through
/// it is not the run's own and its remotes are unknown.
#[test]
fn a_git_dir_past_the_path_budget_is_outside() {
    let (_tmp, run, _nested) = run_and_nested_repo();
    let ctx =
        super::MatchContext::for_run(&run).with_inherited_env(super::InheritedEnv::empty_known());
    let words = |w: &[&str]| w.iter().map(|x| (*x).to_owned()).collect::<Vec<String>>();
    let control = super::peel_git_global_options(
        &words(&["git", "--git-dir=.git", "push", "origin", "tamma/x"]),
        &ctx,
    );
    assert!(!control.git_dir_outside, "control: within the budget");
    ctx.eval_state.lock().unwrap().budget_exceeded = true;
    let peeled = super::peel_git_global_options(
        &words(&["git", "--git-dir=.git", "push", "origin", "tamma/x"]),
        &ctx,
    );
    assert!(peeled.git_dir_outside && peeled.explicit_dir_outside);
    let dirs = super::CommandGitDirs::of(Some(&peeled), &[], &ctx);
    assert!(dirs.unusable);
    assert!(super::git_remotes_unknown(&dirs, &ctx));
    assert!(!super::is_run_repo_push_remote("origin", &ctx, &dirs, &[]));
    let work_tree = super::peel_git_global_options(
        &words(&["git", "--work-tree=src", "push", "origin", "tamma/x"]),
        &ctx,
    );
    assert!(work_tree.explicit_dir_outside, "--work-tree");
}

/// A fixed layout for the rules that read the shell's environment: a home with no settings of
/// its own, a git checkout, and the files each variable may point a program at.
/// A rule's name, the variables it is read with, and the one that changes it.
type EnvRule = (&'static str, Vec<(String, String)>, (String, String));

struct EnvRulesLayout {
    home: std::path::PathBuf,
    project: std::path::PathBuf,
    /// Each rule: its name, the variables it is read with, and the one that changes it.
    rules: Vec<EnvRule>,
}

fn env_rules_layout(dir: &std::path::Path) -> EnvRulesLayout {
    let dir = tamma_core::paths::canonicalize(dir).unwrap();
    let home = dir.join("home");
    let project = dir.join("project");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::create_dir_all(project.join("sub")).unwrap();
    std::fs::write(project.join("README.md"), "x\n").unwrap();
    std::fs::write(
        dir.join("global.cfg"),
        "[url \"https://example.invalid/team/\"]\npushInsteadOf = team:\n[core]\nhooksPath = h\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("xdg/git")).unwrap();
    std::fs::write(
        dir.join("xdg/git/config"),
        "[url \"https://example.invalid/xdg/\"]\ninsteadOf = xdg:\n",
    )
    .unwrap();
    std::fs::write(dir.join("rgrc"), "--hidden\n").unwrap();
    // A `sub` that `CDPATH` reaches before the project's own.
    std::fs::create_dir_all(dir.join("away/sub")).unwrap();
    std::fs::create_dir_all(dir.join("curl")).unwrap();
    std::fs::write(dir.join("curl/.curlrc"), "proxy = http://127.0.0.1:9/\n").unwrap();
    std::fs::write(dir.join("wgetrc"), "http_proxy = http://127.0.0.1:9/\n").unwrap();
    let s = |p: std::path::PathBuf| p.to_str().unwrap().to_owned();
    let var = |k: &str, v: String| (k.to_owned(), v);
    let home_var = || {
        vec![
            var("HOME", s(home.clone())),
            var("GIT_CONFIG_NOSYSTEM", "1".into()),
        ]
    };
    let rules = vec![
        (
            "git url rules",
            home_var(),
            var("GIT_CONFIG_GLOBAL", s(dir.join("global.cfg"))),
        ),
        (
            "git config parameters",
            home_var(),
            var("GIT_CONFIG_PARAMETERS", "'a.b=c'".into()),
        ),
        (
            "xdg git config",
            home_var(),
            var("XDG_CONFIG_HOME", s(dir.join("xdg"))),
        ),
        (
            "git hooks",
            home_var(),
            var("GIT_CONFIG_GLOBAL", s(dir.join("global.cfg"))),
        ),
        (
            "rg config",
            home_var(),
            var("RIPGREP_CONFIG_PATH", s(dir.join("rgrc"))),
        ),
        (
            "rg dotfiles guard",
            home_var(),
            var("RIPGREP_CONFIG_PATH", s(dir.join("rgrc"))),
        ),
        (
            "curl home",
            home_var(),
            var("CURL_HOME", s(dir.join("curl"))),
        ),
        ("wgetrc", home_var(), var("WGETRC", s(dir.join("wgetrc")))),
        ("cdpath", home_var(), var("CDPATH", s(dir.join("away")))),
        ("short name", home_var(), var("T", "/etc".into())),
    ];
    EnvRulesLayout {
        home,
        project,
        rules,
    }
}

/// What rule `name` decides with `env` as the shell's environment.
fn env_rule_decision(l: &EnvRulesLayout, name: &str, env: super::InheritedEnv) -> String {
    use super::super::local_hosts::{
        curlrc_paths, rc_paths_have_dangerous_directives, wgetrc_paths,
    };
    let ctx = super::MatchContext::for_run(&l.project)
        .with_project_root(&l.project)
        .with_home_dir(&l.home)
        .with_log_fallbacks(false)
        .with_inherited_env(env.clone());
    let bash = |command: &str| {
        let c = super::classify_call_with_map(
            crate::matrix::shipped_matrix(),
            &ctx,
            &super::ToolCall::Bash {
                command: command.to_owned(),
            },
            super::CommandMap::builtin_ref(),
            &super::ShippedLevels,
        );
        format!("{} {}", c.action_id, c.level)
    };
    let no_system = [("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned())];
    match name {
        "git url rules" | "xdg git config" => {
            let r = super::load_global_git_url_rules(&no_system, &test_repo(), &ctx);
            format!("{:?} {:?}", r.instead_of, r.push_instead_of)
        }
        "git config parameters" => super::load_global_git_url_rules(&no_system, &test_repo(), &ctx)
            .failed_closed
            .to_string(),
        "git hooks" => super::git_hooks_present(&ctx).to_string(),
        "rg config" => {
            let argv = ["rg", "x", l.home.to_str().unwrap()].map(str::to_owned);
            super::walk_recursive_search_targets(
                crate::matrix::shipped_matrix(),
                &ctx,
                "rg",
                &argv,
                false,
                &super::ShippedLevels,
            )
            .map(|c| c.action_id)
            .unwrap_or_default()
        }
        "rg dotfiles guard" => bash("rg x"),
        "curl home" => rc_paths_have_dangerous_directives(
            &curlrc_paths(Some(&l.home), None, &env).unwrap(),
            super::super::local_hosts::curlrc_text_is_dangerous,
        )
        .to_string(),
        "wgetrc" => rc_paths_have_dangerous_directives(
            &wgetrc_paths(Some(&l.home), None, &[], &env).unwrap(),
            super::super::local_hosts::wgetrc_text_is_dangerous,
        )
        .to_string(),
        "cdpath" => bash("cd sub && cat README.md"),
        "short name" => bash("T=README.md; cat \"$T\""),
        other => panic!("{other}"),
    }
}

/// Each rule that reads the shell's environment reads the context's: its variable there changes
/// the decision. The test runs again in a child with every variable set in its own process
/// environment, where the decisions must still differ: a rule that read the process would see
/// its variable either way.
#[test]
fn each_environment_rule_reads_the_context_and_never_the_process() {
    use std::process::Command;
    const NAME: &str =
        "matrix::matcher::matcher_operands::each_environment_rule_reads_the_context_and_never_the_process";
    const CHILD: &str = "TAMMA_TEST_ENV_RULES_DIR";
    let parent_dir;
    let dir = match std::env::var_os(CHILD) {
        Some(d) => std::path::PathBuf::from(d),
        None => {
            parent_dir = tempfile::tempdir().unwrap();
            parent_dir.path().to_path_buf()
        }
    };
    let l = env_rules_layout(&dir);
    for (name, base, (k, v)) in &l.rules {
        let without = super::InheritedEnv::from_vars(base.clone());
        let mut vars = base.clone();
        vars.push((k.clone(), v.clone()));
        let with = super::InheritedEnv::from_vars(vars);
        let (a, b) = (
            env_rule_decision(&l, name, without),
            env_rule_decision(&l, name, with),
        );
        assert_ne!(a, b, "{name}: {k} in the context changes nothing");
    }
    if std::env::var_os(CHILD).is_some() {
        return;
    }
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", NAME, "--test-threads", "1"])
        .env(CHILD, &dir);
    for (_, base, (k, v)) in &l.rules {
        child.envs(base.iter().cloned()).env(k, v);
    }
    let out = child.output().unwrap();
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && log.contains("1 passed"),
        "{log}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// An inherited `CDPATH` is looked up only for a bare relative folder: `cd .`, `cd ./sub` and
/// `cd ../project/sub` go where they say, as the normalizer reads them, so they aren't pinned
/// outside.
#[test]
fn an_inherited_cdpath_leaves_dot_folders_where_they_are() {
    let dir = tempfile::tempdir().unwrap();
    let l = env_rules_layout(dir.path());
    let away = l.project.parent().unwrap().join("away");
    let base = vec![("HOME".to_owned(), l.home.to_str().unwrap().to_owned())];
    let mut vars = base.clone();
    vars.push(("CDPATH".to_owned(), away.to_str().unwrap().to_owned()));
    let decide = |env: super::InheritedEnv, command: &str| {
        let ctx = super::MatchContext::for_run(&l.project)
            .with_project_root(&l.project)
            .with_home_dir(&l.home)
            .with_log_fallbacks(false)
            .with_inherited_env(env);
        let c = super::classify_call_with_map(
            crate::matrix::shipped_matrix(),
            &ctx,
            &super::ToolCall::Bash {
                command: command.to_owned(),
            },
            super::CommandMap::builtin_ref(),
            &super::ShippedLevels,
        );
        format!("{} {}", c.action_id, c.level)
    };
    let without = || super::InheritedEnv::from_vars(base.clone());
    let with = || super::InheritedEnv::from_vars(vars.clone());
    for command in [
        "cd . && rm -f x",
        "cd ./sub && rm -f x",
        "cd ../project/sub && rm -f x",
        "cd .. && rm -f x",
    ] {
        assert_eq!(
            decide(without(), command),
            decide(with(), command),
            "{command}"
        );
    }
    // A bare folder is looked up in `CDPATH` first: it may be `away/sub`. A name that only
    // starts with dots (`..x`) is a bare folder too.
    std::fs::create_dir_all(l.project.join("..x")).unwrap();
    for command in ["cd sub && rm -f x", "cd ..x && rm -f x"] {
        assert_ne!(
            decide(without(), command),
            decide(with(), command),
            "{command}"
        );
    }
}

/// The desktop's case (a shepherd ruling): the desktop has `GIT_CONFIG_GLOBAL` pointing at an
/// empty config (`/dev/null` there), the agent's launch environment lacks it, so the shell may
/// read `~/.gitconfig` after all and its `pushInsteadOf` rewrite counts. The empty config is a
/// file the test makes: `/dev/null` names no file on Windows, and a path Tamma can't place
/// fails closed there.
#[test]
fn a_value_only_the_desktop_has_is_weighed_with_its_absence() {
    let dir = tempfile::tempdir().unwrap();
    let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
    std::fs::write(
        home.join(".gitconfig"),
        "[url \"https://example.invalid/team/\"]\npushInsteadOf = team:\n",
    )
    .unwrap();
    let empty = home.join("empty.cfg");
    std::fs::write(&empty, "").unwrap();
    let no_system = [("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned())];
    let rules = |env| {
        let ctx = super::MatchContext::for_run(&home)
            .with_home_dir(&home)
            .with_inherited_env(env);
        super::load_global_git_url_rules(&no_system, &test_repo(), &ctx).push_instead_of
    };
    let rewrite = [(
        "team:".to_owned(),
        "https://example.invalid/team/".to_owned(),
    )];
    assert_eq!(
        rules(super::InheritedEnv::launched(
            [("HOME", home.as_os_str())],
            [("GIT_CONFIG_GLOBAL", empty.as_os_str())],
        )),
        rewrite
    );
    assert_eq!(
        rules(super::InheritedEnv::from_vars([(
            std::ffi::OsStr::new("GIT_CONFIG_GLOBAL"),
            empty.as_os_str()
        )])),
        []
    );
}

/// A context its builder never told the environment of knows nothing: a name may be inherited
/// and no value can be relied on, so each rule fails closed.
#[test]
fn a_context_without_an_environment_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let l = env_rules_layout(dir.path());
    let mut ctx = super::MatchContext::for_run(&l.project)
        .with_project_root(&l.project)
        .with_home_dir(&l.home)
        .with_log_fallbacks(false);
    assert_eq!(ctx.inherited_env.candidates("HOME"), None);
    assert!(super::load_global_git_url_rules(&[], &test_repo(), &ctx).failed_closed);
    assert!(super::git_hooks_present(&ctx));
    assert!(super::super::local_hosts::curlrc_has_dangerous_directives(
        Some(&l.home),
        None,
        &ctx.inherited_env
    ));
    let classify = |ctx: &super::MatchContext, command: &str| {
        let c = super::classify_call_with_map(
            crate::matrix::shipped_matrix(),
            ctx,
            &super::ToolCall::Bash {
                command: command.to_owned(),
            },
            super::CommandMap::builtin_ref(),
            &super::ShippedLevels,
        );
        (c.action_id, c.level)
    };
    let unknown = classify(&ctx, "T=README.md; cat \"$T\"");
    ctx = ctx.with_inherited_env(super::InheritedEnv::empty_known());
    let local = classify(&ctx, "T=README.md; cat \"$T\"");
    assert_eq!(local, ("fs.read".to_owned(), 0));
    assert_ne!(unknown, local);
}

/// A value the shell may see that is not UTF-8 cannot be read as text; git reads it as bytes,
/// so it fails closed rather than reading as unset.
#[cfg(unix)]
#[test]
fn a_git_setting_that_is_not_utf8_fails_closed() {
    use std::os::unix::ffi::OsStringExt;
    let dir = tempfile::tempdir().unwrap();
    let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
    for name in [
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_COUNT",
    ] {
        let ctx = super::MatchContext::for_run(&home)
            .with_home_dir(&home)
            .with_inherited_env(super::InheritedEnv::from_vars([(
                std::ffi::OsString::from(name),
                std::ffi::OsString::from_vec(vec![0xff]),
            )]));
        assert!(
            super::load_global_git_url_rules(&[], &test_repo(), &ctx).failed_closed,
            "{name}"
        );
        // The command's own prefix sets it as text: that value is the one git reads.
        let own = [
            (name.to_owned(), String::new()),
            ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
        ];
        assert!(
            !super::load_global_git_url_rules(&own, &test_repo(), &ctx).failed_closed,
            "{name}"
        );
    }
}

/// `env -i` and `env -u NAME` on the line: the command does not inherit what they remove, so a
/// rule that reads the variable reads what the command sees. A `NAME=val` the line gives after
/// them is read again; one it gave before `env -i` is gone. (The whole line's level cannot show
/// it: any `env` option on a git command that reaches a remote is already 101.)
#[test]
fn a_variable_env_removes_is_not_read_for_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let config = base.join("global.cfg");
    std::fs::write(
        &config,
        "[url \"https://example.invalid/team/\"]\ninsteadOf = team:\n",
    )
    .unwrap();
    // Quoted for the shell: unquoted, a Windows path's `\` would be read as escapes, as the
    // shell reads them.
    let quoted = shlex::try_quote(config.to_str().unwrap())
        .unwrap()
        .into_owned();
    let config = config.to_str().unwrap().to_owned();
    let shell = super::InheritedEnv::from_vars([
        ("GIT_CONFIG_GLOBAL", config.as_str()),
        ("GIT_CONFIG_NOSYSTEM", "1"),
    ]);
    let rules = |line: &str| {
        let argv = shlex::split(line).unwrap();
        let stripped = super::strip_wrappers_argv(crate::matrix::shipped_matrix(), argv, None);
        assert_eq!(stripped.argv[0], "git", "{line}");
        let env = super::command_inherited_env(&stripped, &shell).unwrap_or_else(|| shell.clone());
        let ctx = super::MatchContext::for_run(&base)
            .with_home_dir(&base)
            .with_inherited_env(env);
        let mut cmd_env = stripped.env_assignments.clone();
        cmd_env.push(("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()));
        !super::load_global_git_url_rules(&cmd_env, &test_repo(), &ctx)
            .instead_of
            .is_empty()
    };
    assert!(rules("git fetch team:x"));
    assert!(rules("env -u OTHER git fetch team:x"));
    for line in [
        "env -u GIT_CONFIG_GLOBAL git fetch team:x",
        "env --unset GIT_CONFIG_GLOBAL git fetch team:x",
        "env --unset=GIT_CONFIG_GLOBAL git fetch team:x",
        "env -uGIT_CONFIG_GLOBAL git fetch team:x",
        "env -i git fetch team:x",
        "env - git fetch team:x",
        "env --ignore-environment git fetch team:x",
        "env -0iv git fetch team:x",
        "env -iu GIT_CONFIG_GLOBAL git fetch team:x",
        &format!("GIT_CONFIG_GLOBAL={quoted} env -i git fetch team:x"),
        &format!("GIT_CONFIG_GLOBAL={quoted} env -u GIT_CONFIG_GLOBAL git fetch team:x"),
    ] {
        assert!(!rules(line), "{line}");
    }
    for line in [
        format!("env -i GIT_CONFIG_GLOBAL={quoted} git fetch team:x"),
        format!("env -u GIT_CONFIG_GLOBAL GIT_CONFIG_GLOBAL={quoted} git fetch team:x"),
    ] {
        assert!(rules(&line), "{line}");
    }
}

/// A value the line gives in the name's own spelling is what the program sees. On Windows,
/// where `git_config_global` and `GIT_CONFIG_GLOBAL` are one variable, another spelling may be
/// what it sees, or the inherited value may: both are weighed. Elsewhere it is another variable.
#[test]
fn a_line_value_overrides_by_the_platforms_spelling_rule() {
    let env = super::InheritedEnv::from_vars([("GIT_CONFIG_GLOBAL", "/inherited")]);
    let pairs = |p: &[(&str, &str)]| {
        p.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<Vec<_>>()
    };
    let values =
        |line: &[(&str, &str)]| super::env_override_values(&pairs(line), "GIT_CONFIG_GLOBAL", &env);
    let some = |v: &str| Some(v.to_owned());
    assert_eq!(
        values(&[("GIT_CONFIG_GLOBAL", "/x")]),
        Some(vec![some("/x")])
    );
    assert_eq!(
        values(&[("git_config_global", "/x"), ("GIT_CONFIG_GLOBAL", "/y")]),
        Some(vec![some("/y")])
    );
    let other_spelling = values(&[("git_config_global", "/x")]);
    if cfg!(windows) {
        assert_eq!(other_spelling, Some(vec![some("/x"), some("/inherited")]));
    } else {
        assert_eq!(other_spelling, Some(vec![some("/inherited")]));
    }
}

/// R6-P2-7: An incomplete sensitive-file walk (entry or time budget exhausted) MUST fail closed
/// at ALWAYS_HUMAN (101) / `unknown`, NEVER lowering a 101 secret-bearing archive or search down
/// to level 85 or 90.
#[test]
fn incomplete_sensitive_file_walk_never_lowers_level_below_always_human() {
    const COMMANDS: [&str; 3] = ["tar -cf out.tar .", "rg --hidden KEY .", "grep -r KEY ."];
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
    for d in 0..30 {
        let sub = root.join(format!("pkg-{d:02}"));
        std::fs::create_dir_all(&sub).unwrap();
        for f in 0..100 {
            std::fs::write(sub.join(format!("f_{f:02}.txt")), "x\n").unwrap();
        }
    }
    let matrix = crate::matrix::shipped_matrix();
    let map = super::CommandMap::builtin_ref();
    // Nothing is inherited: an unknown environment alone could hold these commands at 101.
    let known_env = crate::matrix::InheritedEnv::empty_known;

    // Without the secret file, a finished walk leaves every one of these below 101, so the 101s
    // below are the walk's.
    for cmd in COMMANDS {
        let ctx = super::MatchContext::for_run(&root)
            .with_inherited_env(known_env())
            .with_walk_budget(std::time::Duration::from_secs(30));
        let cls = super::classify_call_with_map(
            matrix,
            &ctx,
            &super::ToolCall::Bash {
                command: cmd.to_owned(),
            },
            map,
            &super::ShippedLevels,
        );
        assert!(
            cls.level < crate::decision::ALWAYS_HUMAN,
            "`{cmd}` with no secret file and a finished walk: {cls:?}"
        );
    }

    // Secret file placed late in the tree (after 3,000 normal files).
    std::fs::write(root.join("pkg-29/.env"), "API_KEY=secret\n").unwrap();

    // Generous budget finds `.env` in `tar` -> `fs.read.secrets` (101).
    let generous_ctx = super::MatchContext::for_run(&root)
        .with_inherited_env(known_env())
        .with_walk_budget(std::time::Duration::from_secs(30));
    let tar_full = super::classify_call_with_map(
        matrix,
        &generous_ctx,
        &super::ToolCall::Bash {
            command: "tar -cf out.tar .".to_owned(),
        },
        map,
        &super::ShippedLevels,
    );
    assert_eq!(
        tar_full.level,
        crate::decision::ALWAYS_HUMAN,
        "generous tar walk should hit fs.read.secrets (101): {tar_full:?}"
    );

    // Exhausted walk (tiny entry cap or 1 ms walk cap) MUST STILL return ALWAYS_HUMAN (101),
    // never lowering to shell.run (85) or 90.
    for cmd in COMMANDS {
        let tight_ctx = super::MatchContext::for_run(&root)
            .with_inherited_env(known_env())
            .with_tree_walk_entry_cap(50)
            .with_walk_cap(std::time::Duration::from_millis(1));
        let cls = super::classify_call_with_map(
            matrix,
            &tight_ctx,
            &super::ToolCall::Bash {
                command: cmd.to_owned(),
            },
            map,
            &super::ShippedLevels,
        );
        assert_eq!(
            cls.level,
            crate::decision::ALWAYS_HUMAN,
            "incomplete walk for `{cmd}` must fail closed at ALWAYS_HUMAN (101), got {} ({})",
            cls.action_id,
            cls.level
        );
    }
}

/// With no home folder of its own, the hook check reads an include's `~/` as each home the
/// shell may have: a file only one of them holds may set `core.hooksPath`.
#[test]
fn an_include_in_any_home_the_shell_may_have_can_set_a_hook() {
    let dir = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let project = base.join("project");
    let (launch, desktop) = (base.join("launch"), base.join("desktop"));
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::create_dir_all(&launch).unwrap();
    std::fs::create_dir_all(&desktop).unwrap();
    let global = base.join("global.cfg");
    std::fs::write(&global, "[include]\n\tpath = ~/h.inc\n").unwrap();
    let hooks = |homes: (&std::path::Path, &std::path::Path)| {
        let mut ctx = super::MatchContext::for_run(&project).with_inherited_env(
            super::InheritedEnv::launched(
                [
                    ("HOME", homes.0.as_os_str()),
                    ("GIT_CONFIG_GLOBAL", global.as_os_str()),
                    ("GIT_CONFIG_NOSYSTEM", std::ffi::OsStr::new("1")),
                ],
                [("HOME", homes.1.as_os_str())],
            ),
        );
        ctx.home_dir = None;
        super::git_hooks_present(&ctx)
    };
    assert!(!hooks((&launch, &desktop)), "control: neither has the file");
    std::fs::write(desktop.join("h.inc"), "[core]\n\thooksPath = h\n").unwrap();
    assert!(!hooks((&launch, &launch)), "control: not a home here");
    assert!(hooks((&launch, &desktop)));
    assert!(hooks((&desktop, &launch)));
}
