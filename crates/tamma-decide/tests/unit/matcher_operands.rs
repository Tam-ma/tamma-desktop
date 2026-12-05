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
        infer_bash_facts(&argv[0], &argv, &ctx, &mut inferred);
        assert_eq!(inferred.get(key), expected, "{command}");
        let mut supplied = FactSet::new().with(key, "caller");
        infer_bash_facts(&argv[0], &argv, &ctx, &mut supplied);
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
    let rules = load_global_git_url_rules(&vars, &ctx);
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
    assert!(load_global_git_url_rules(&vars, &ctx).failed_closed);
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
