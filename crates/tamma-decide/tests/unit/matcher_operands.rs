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
    use std::{
        collections::BTreeMap,
        time::{Duration, Instant},
    };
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
            Instant::now() + Duration::from_secs(60),
            &mut super::GitConfigIncludes::new(
                Vec::new(),
                None,
                Instant::now() + Duration::from_secs(60),
            ),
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
        let ctx = MatchContext::default();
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
    let ctx = MatchContext::for_run(root.path()).with_walk_budget(Duration::from_secs(60));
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
    let ctx = MatchContext::for_run(root.path());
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
            &super::MatchContext::default(),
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
        &super::MatchContext::default().with_home_dir(dir.path()),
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
        let peeled = super::peel_git_global_options(&argv, &super::MatchContext::default());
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
        let ctx = super::MatchContext::for_run(&base);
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
    let mut ctx = MatchContext::for_run(&run);
    ctx.project_root = None;
    let readme = resolve_logical_path_for_ctx("README.md", Some(&run), &ctx);
    assert_eq!(infer_path_scope(&readme, &ctx), Some("run"));
}

#[test]
fn project_tools_find_the_same_home_configuration_when_only_userprofile_is_set() {
    use super::super::local_hosts::{curlrc_paths, wgetrc_paths};
    use std::{path::PathBuf, process::Command};

    const CASE: &str = "TAMMA_TEST_MATCHER_HOME_CONFIG";
    if let Some(root) = std::env::var_os(CASE) {
        let home = PathBuf::from(root);
        let curl = curlrc_paths(Some(&home), None);
        assert_eq!(curl.first(), Some(&home.join("curl/.curlrc")));
        let wget = wgetrc_paths(Some(&home), None, &[]);
        assert_eq!(wget.last(), Some(&home.join("wget/options")));
        let ctx = super::MatchContext::default();
        let env = [("GIT_CONFIG_NOSYSTEM".to_owned(), "true".to_owned())];
        let rules = super::load_global_git_url_rules(&env, &test_repo(), &ctx);
        assert!(!rules.failed_closed);
        assert_eq!(
            rules.instead_of,
            [("team:".into(), "https://example.invalid/team/".into())]
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let git = home.join("settings/git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(
        git.join("config"),
        "[url \"https://example.invalid/team/\"]\ninsteadOf = team:\n",
    )
    .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "matrix::matcher::matcher_operands::project_tools_find_the_same_home_configuration_when_only_userprofile_is_set"])
        .env(CASE,&home)
        .env_remove("HOME")
        .env("USERPROFILE",&home)
        .env_remove("GIT_CONFIG_GLOBAL")
        .env("CURL_HOME",home.join("curl"))
        .env("WGETRC",home.join("wget/options"))
        .env("XDG_CONFIG_HOME",home.join("settings"))
        .output().unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && report.contains("1 passed"),
        "{report}"
    );
}

#[test]
fn folder_searches_pick_up_directories_created_after_the_first_lookup() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let ctx = super::MatchContext::for_run(&base);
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
    let ctx = super::MatchContext::for_run(&alias);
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
    let ctx = super::MatchContext::default();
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
            super::shell_part_argvs(nested).unwrap(),
            std::slice::from_ref(&original)
        );
    }
}

#[test]
fn a_directory_created_since_path_lookup_is_included_in_the_recursive_search_budget() {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let docs = root.join("docs");
    let ctx = super::MatchContext::for_run(&root).with_tree_walk_entry_cap(0);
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
    assert_eq!(result.action_id, "shell.run");
}

#[test]
fn the_repository_home_setting_is_consulted_for_a_project_without_local_hooks() {
    use std::{path::PathBuf, process::Command};
    const CASE: &str = "TAMMA_MATCHER_TEST_HOME_HOOK_SETTINGS";
    if let Some(home) = std::env::var_os(CASE) {
        let home = PathBuf::from(home);
        let project = home.join("project");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        let mut ctx = super::MatchContext::for_run(project);
        ctx.home_dir = None;
        assert!(!super::git_hooks_present(&ctx));
        std::fs::write(
            home.join(".gitconfig"),
            "[core]\n hooksPath = custom-hooks\n",
        )
        .unwrap();
        assert!(super::git_hooks_present(&ctx));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact","matrix::matcher::matcher_operands::the_repository_home_setting_is_consulted_for_a_project_without_local_hooks"])
        .env(CASE,dir.path()).env("HOME",dir.path()).env("GIT_CONFIG_NOSYSTEM","1")
        .env("GIT_CONFIG_GLOBAL","").env_remove("GIT_CONFIG_COUNT").env_remove("GIT_CONFIG_PARAMETERS")
        .env("XDG_CONFIG_HOME",dir.path().join("settings")).output().unwrap();
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && log.contains("1 passed"), "{log}");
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
    let ctx = super::MatchContext::for_run(&project).with_read_roots([docs.clone()]);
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
    let mut ctx = super::MatchContext::for_run(&base);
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

/// `gitdir:` and `onbranch:` patterns match as git's `wildmatch` with `WM_PATHNAME` does.
#[test]
fn git_wildmatch_follows_gits_pathname_rules() {
    use std::time::{Duration, Instant};
    let later = Instant::now() + Duration::from_secs(60);
    let wm = |p: &str, t: &str, icase: bool| super::git_wildmatch(p, t, icase, later);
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
    // A `*` past the walk deadline stops matching and fails closed.
    assert_eq!(
        super::git_wildmatch("/home/*/x", "/home/me/x", false, Instant::now()),
        None
    );
}

/// What `[includeIf]` conditions and include paths Tamma can't place fail closed (`None`), as
/// do a header past the walk deadline and a git dir that isn't Unicode; the rest follow git.
#[test]
fn git_include_conditions_follow_git_or_fail_closed() {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    let later = Instant::now() + Duration::from_secs(60);
    let home = PathBuf::from("/h");
    let git_dir = PathBuf::from("/h/work/repo/.git");
    let inc = super::GitConfigIncludes::new(vec![git_dir.clone()], Some(home.as_path()), later);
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

    let no_home = super::GitConfigIncludes::new(vec![git_dir.clone()], None, later);
    assert_eq!(
        super::git_config_include_condition("gitdir:~/work/", cfg, &no_home),
        None,
        "~/ with no home"
    );
    // Each header is charged to the deadline, even one with no wildcard to match.
    let late = super::GitConfigIncludes::new(vec![git_dir], Some(home.as_path()), Instant::now());
    assert_eq!(
        super::git_config_include_condition("gitdir:/h/work/repo/.git", cfg, &late),
        None
    );
}

#[cfg(unix)]
#[test]
fn a_git_dir_that_is_not_unicode_fails_closed() {
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    let dir = PathBuf::from(std::ffi::OsStr::from_bytes(b"/h/w\xff/.git"));
    assert_eq!(super::git_config_slashed(&dir), None);
    let inc =
        super::GitConfigIncludes::new(vec![dir], None, Instant::now() + Duration::from_secs(60));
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
    use std::time::{Duration, Instant};
    let later = Instant::now() + Duration::from_secs(60);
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
        let inc = super::GitConfigIncludes::new(vec![base.join(git_dir)], None, later);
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

    let ctx = super::MatchContext::for_run(base.join("real"));
    let mut inc = super::GitConfigIncludes::new(
        Vec::new(),
        None,
        std::time::Instant::now() + std::time::Duration::from_secs(60),
    );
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

/// An include met past the walk deadline counts as writable: the config fails closed.
#[test]
fn an_include_met_past_the_deadline_counts_as_writable() {
    let root = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(root.path()).unwrap();
    std::fs::create_dir_all(base.join("run")).unwrap();
    let ctx = super::MatchContext::for_run(base.join("run"));
    let later = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut inc = super::GitConfigIncludes::new(Vec::new(), None, later);
    inc.targets.push(base.join("elsewhere/x.inc"));
    assert!(!super::git_config_includes_writable(&inc, &ctx));
    inc.walk_deadline = std::time::Instant::now();
    assert!(super::git_config_includes_writable(&inc, &ctx));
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
    let ctx = super::MatchContext::for_run(&run);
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
    let ctx = super::MatchContext::for_run(&run);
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
    let base = super::MatchContext::for_run(&run);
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
    let ctx = super::MatchContext::for_run(&run);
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
    let real = super::MatchContext::for_run(&run);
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
        super::MatchContext::default(),
        super::MatchContext::for_run("/tamma-test-missing/run"),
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
    let ctx = super::MatchContext::for_run(&run);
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
    let ctx = super::MatchContext::for_run(&run);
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
