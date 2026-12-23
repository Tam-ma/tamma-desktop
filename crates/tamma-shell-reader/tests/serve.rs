//! `tamma-shell-reader serve` over real pipes: the stdio protocol, the three operations, the
//! closed errors, names-only answers and isolation from this computer's disk.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use serde_json::{json, Value};
use std::time::Duration;
use support::*;

/// The contract's budgets, for a release build. A debug build is given four times as long.
fn budget(ms: u64) -> Duration {
    let debug = cfg!(debug_assertions) && !release_binary();
    let ms = if debug { ms * 4 } else { ms };
    // Windows starts processes and opens files several times slower, and its CI runner runs
    // the whole workspace's tests at once beside this one.
    Duration::from_millis(if cfg!(windows) { ms * 3 } else { ms })
}

/// A listed program the rules do not read past `nohup` (`shell.run`, 85): at dial 75 it is
/// above the dial only by that unread part, so the model maps it.
const UNREAD: &str = "nohup cat src/a.txt";

/// A program the command map does not list: the person's, never the model's (#1100).
const UNLISTED: &str = "frobnicate --all src/a.txt";

/// The dial the unclear calls below are read at: under `shell.run`'s 85.
const DIAL: u8 = 75;

/// An unclear call whose tool input is over the judge's 16 KiB once written as JSON (each `"`
/// doubles), though the command is under the engine's own size cap.
const TOO_LARGE_TO_SHOW: &str = concat!("nohup echo '", include_str!("support/quotes.txt"), "'");

/// A call holding a GitHub token's shape, built at run time so no token-shaped literal sits
/// in the source for the secret scan.
fn github_shaped_call() -> &'static str {
    let call = format!(
        "nohup echo {}{}",
        "ghp_", "0123456789abcdefghijklmnopqrstuvwxyzAB"
    );
    Box::leak(call.into_boxed_str())
}

#[test]
fn the_ready_line_comes_first_and_names_the_protocol_and_version() {
    let reader = start();
    assert_eq!(
        reader.ready,
        json!({"ready": true, "protocol": 1, "reader": env!("CARGO_PKG_VERSION")})
    );
    assert!(
        reader.started_in <= Duration::from_secs(3),
        "start took {:?}",
        reader.started_in
    );
    let (status, rest, stderr) = reader.finish();
    assert!(status.success(), "{status:?}");
    assert_eq!(rest, "", "nothing after the ready line without a request");
    assert!(stderr.contains("ready"), "{stderr}");
}

#[test]
fn requests_are_answered_in_order_one_line_each_and_eof_exits_cleanly() {
    let mut reader = start();
    // Pipelined: every request written before any answer is read.
    let commands = [
        "ls -la src",
        "frobnicate --all",
        "cat ~/.ssh/id_rsa",
        "git status --short",
        "echo hi",
    ];
    let mut batch = Vec::new();
    for (i, c) in commands.iter().enumerate() {
        let mut line = serde_json::to_vec(&read(&format!("r{i}"), c)).unwrap();
        line.push(b'\n');
        batch.extend(line);
    }
    batch.extend(b"{\"op\":\"nope\",\"id\":\"last\"}\n");
    reader.send_raw(&batch);
    for i in 0..commands.len() {
        assert_eq!(reader.next()["id"], json!(format!("r{i}")));
    }
    assert_eq!(
        reader.next(),
        json!({"id": "last", "error": "unsupported_op"})
    );
    let (status, rest, stderr) = reader.finish();
    assert_eq!(status.code(), Some(0));
    assert_eq!(rest, "");
    // Diagnostics only on stderr, and never a request's text.
    for c in commands {
        assert!(!stderr.contains(c), "{c:?} in stderr: {stderr}");
    }
}

#[test]
fn a_last_line_without_a_newline_is_answered_before_exit() {
    let mut reader = start();
    reader.send_raw(
        serde_json::to_string(&read("tail", "ls"))
            .unwrap()
            .as_bytes(),
    );
    let (status, rest, _) = reader.finish();
    assert!(status.success());
    let answer: Value = serde_json::from_str(rest.trim_end()).unwrap();
    assert_eq!(answer["id"], "tail");
    assert_eq!(rest.matches('\n').count(), 1, "{rest:?}");
}

#[test]
fn read_classifies_part_by_part_with_names_and_codes_only() {
    let mut reader = start();
    let answer = reader.ask(&read("1", "ls -la src | grep -n foo"));
    assert_eq!(
        answer,
        json!({
            "id": "1",
            "action_id": "fs.read",
            "level": 0,
            "parts": [
                {"command": "ls", "action_id": "fs.read", "level": 0, "reason": "map", "opaque_cause": null},
                {"command": "grep", "action_id": "fs.read", "level": 0, "reason": "map", "opaque_cause": null}
            ],
            "routing_kind": null
        })
    );
    // A program by path is named by its program name; a secret path is a code, not the path.
    let answer = reader.ask(&read(
        "2",
        "/usr/local/bin/frobnicate --out /etc/x; cat ~/.ssh/id_rsa",
    ));
    assert_eq!(answer["action_id"], "fs.read.secrets");
    assert_eq!(answer["level"], 101);
    assert_eq!(answer["routing_kind"], "always_ask");
    assert_eq!(answer["parts"][0]["command"], "frobnicate");
    assert_eq!(answer["parts"][1]["raised_by"], "protected_path");
    assert_names_only(&answer, &["id_rsa", ".ssh", "local"]);
    // A subcommand and an opaque cause.
    let answer = reader.ask(&read("3", "git push origin main"));
    assert_eq!(answer["parts"][0]["subcommand"], "push");
    let answer = reader.ask(&read("4", "bash -c \"$X\""));
    assert_eq!(answer["parts"][0]["opaque_cause"], "unknown_value_picks");
    assert_eq!(answer["routing_kind"], "unseeable_value");
    // A URL as the program is no name the answer repeats.
    for command in [
        "https://evil.example/x.sh --go",
        "evil.example:8080 --go",
        "git@evil.example:x --go",
    ] {
        let answer = reader.ask(&read("5", command));
        assert_names_only(&answer, &["evil", "example"]);
    }
}

#[test]
fn read_routing_kinds_match_the_desktop_router() {
    let mut reader = start();
    for (i, (command, kind)) in [
        // The rules run it: no ask.
        ("ls", Value::Null),
        // A listed program the rules cannot read: the model maps it.
        (UNREAD, json!("unclear")),
        // A program the command map does not know: the person answers, and the model is
        // never asked (#1100).
        ("frobnicate --all", json!("always_ask")),
        (UNLISTED, json!("always_ask")),
        // A known always-ask action.
        ("cat .env", json!("always_ask")),
        // A change of user: a guard the person answers, as the desktop routes it (no kind).
        ("sudo ls", Value::Null),
        ("tamma dial 100", json!("always_ask")),
        // A value nobody can see before it runs.
        ("nohup echo $HOME", json!("unseeable_value")),
        // An unclear call the model may not see: a secret in it.
        (github_shaped_call(), json!("always_ask")),
        // ... or one too large to show it whole.
        (TOO_LARGE_TO_SHOW, json!("always_ask")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut request = read("k", command);
        request["dial"] = json!(DIAL);
        let answer = reader.ask(&request);
        // The case's index, never the command: one holds a token's shape.
        assert_eq!(answer["routing_kind"], kind, "case {i}: {answer}");
    }
    // Above the dial for a list of every process: decided by rule, not a kind (dial 75).
    let mut request = read("ps", "ps aux");
    request["dial"] = json!(75);
    let answer = reader.ask(&request);
    assert_eq!(
        (answer["action_id"].clone(), answer["routing_kind"].clone()),
        (json!("fs.read.outside"), Value::Null)
    );
}

#[test]
fn judge_prompt_is_the_587_prompt_or_why_the_person_answers() {
    let mut reader = start();
    let answer = reader.ask(&judge_prompt("1", UNREAD, DIAL));
    let prompt = answer["prompt"].as_str().expect("a prompt");
    assert!(
        prompt.starts_with("You map one tool call for Tamma."),
        "{prompt}"
    );
    assert!(
        prompt.contains("<tool_call untrusted=\"true\">"),
        "{prompt}"
    );
    assert!(
        prompt.contains("1: cat (map.structural_disqualifier)"),
        "{prompt}"
    );
    assert!(
        prompt.contains("fs.read.secrets"),
        "the action map's ids: {prompt}"
    );
    assert!(prompt.len() <= 128 * 1024);
    for (i, (command, dial, why)) in [
        // The rules run it, or it is always-ask, or above the dial by policy.
        ("ls", 75, "not_unclear"),
        ("cat ~/.ssh/id_rsa", 75, "not_unclear"),
        ("node -e 'console.log(1)'", 75, "not_unclear"),
        ("ps aux", 75, "not_unclear"),
        // A program the command map does not know: the person's, at any dial (#1100).
        ("frobnicate --all", 75, "not_unclear"),
        (UNLISTED, 75, "not_unclear"),
        ("frobnicate --all", 100, "not_unclear"),
        ("nohup echo $HOME", 75, "unseeable_value"),
        (github_shaped_call(), 75, "withheld"),
        ("nohup echo \u{202e}txt.exe", 75, "withheld"),
    ]
    .into_iter()
    .enumerate()
    {
        let answer = reader.ask(&judge_prompt("2", command, dial));
        // The case's index, never the command: one holds a token's shape.
        assert_eq!(answer, json!({"id": "2", "to_person": why}), "case {i}");
    }
    let answer = reader.ask(&judge_prompt("3", TOO_LARGE_TO_SHOW, 75));
    assert_eq!(answer, json!({"id": "3", "to_person": "too_large"}));
}

#[test]
fn judge_reply_reads_the_model_list_with_every_outcome() {
    let mut reader = start();
    let call = UNREAD;
    let cases: Vec<(&str, String, &str)> = vec![
        (
            call,
            list(&[&[("fs.read", &["src/a.txt"], &[])]]),
            "allowed",
        ),
        (
            call,
            format!(
                "```json\n{}\n```",
                list(&[&[("fs.read", &["src/a.txt"], &[])]])
            ),
            "allowed",
        ),
        // A write outside the run: the engine classes it above the dial.
        (
            call,
            list(&[&[
                ("fs.read", &["src/a.txt"], &[]),
                ("fs.write", &["/etc/passwd"], &[]),
            ]]),
            "escalated",
        ),
        // An always-ask action.
        (
            call,
            list(&[&[
                ("fs.read", &["src/a.txt"], &[]),
                ("fs.read.secrets", &["src/a.txt"], &[]),
            ]]),
            "escalated",
        ),
        // A path the call names is left out.
        (call, list(&[&[("fs.read", &[], &[])]]), "unmapped"),
        // An action the map does not have.
        (
            call,
            list(&[&[("fs.teleport", &["src/a.txt"], &[])]]),
            "unmapped",
        ),
        (
            call,
            r#"{"cannot_map":"I do not know what nohup does here"}"#.to_owned(),
            "cannot_map",
        ),
        (
            call,
            "It reads a file, it is fine.".to_owned(),
            "unreadable",
        ),
        (call, r#"{"cannot_map":""}"#.to_owned(), "unreadable"),
        (
            "nohup echo $HOME",
            list(&[&[("fs.read", &[], &[])]]),
            "unseeable_value",
        ),
        // A program the command map does not know: the model's list is never read, whatever
        // it says (#1100).
        (
            UNLISTED,
            list(&[&[("fs.read", &["src/a.txt"], &[])]]),
            "escalated",
        ),
    ];
    for (command, reply, outcome) in cases {
        let answer = reader.ask(&judge_reply("r", command, 75, &reply));
        assert_eq!(answer["outcome"], outcome, "{command} / {reply}: {answer}");
        assert_names_only(&answer, &["src", "a.txt", "passwd", "etc"]);
        if outcome == "allowed" {
            let level = answer["level"].as_u64().unwrap();
            assert!(level <= 75, "{answer}");
            let actions = answer["actions"].as_array().unwrap();
            assert!(!actions.is_empty(), "{answer}");
            for a in actions {
                assert!(a["part"].as_u64().unwrap() >= 1);
                assert!(a["level"].as_u64().unwrap() <= level);
            }
        }
    }
    // The exact answers for one allow and one escalation.
    let allowed = reader.ask(&judge_reply(
        "a",
        call,
        75,
        &list(&[&[("fs.read", &["src/a.txt"], &[])]]),
    ));
    assert_eq!(
        allowed,
        json!({"id": "a", "outcome": "allowed", "action_id": "fs.write", "level": 25,
               "actions": [{"part": 1, "action_id": "fs.read", "level": 0}]})
    );
    let made_up = reader.ask(&judge_reply(
        "m",
        call,
        75,
        &list(&[&[("example.com", &["src/a.txt"], &[])]]),
    ));
    assert_eq!(made_up["outcome"], "unmapped");
    assert_eq!(
        made_up["actions"],
        json!([{"part": 1, "action_id": "unknown", "level": 101}])
    );
    // A part numbered 0 is not a part of the call: never repeated (the schema's parts start
    // at 1), and never an allow. Each answer is checked against the schema as it is read.
    let read_a = json!({"action": "fs.read", "paths": ["src/a.txt"], "hosts": []});
    for reply in [
        json!({"parts": [{"part": 0, "actions": [read_a]}]}),
        json!({"parts": [{"part": 0, "actions": [read_a]}, {"part": 1, "actions": [read_a]}]}),
    ] {
        let answer = reader.ask(&judge_reply("z", call, 75, &reply.to_string()));
        assert_ne!(answer["outcome"], "allowed", "{reply}: {answer}");
        for a in answer["actions"].as_array().unwrap() {
            assert!(a["part"].as_u64().unwrap() >= 1, "{reply}: {answer}");
        }
    }
    // A reply to a call the model is never shown is not read.
    let answer = reader.ask(&judge_reply(
        "n",
        "cat .env",
        75,
        &list(&[&[("fs.read", &[".env"], &[])]]),
    ));
    assert_eq!(answer["outcome"], "escalated");
    assert_eq!(answer["level"], 101);
}

#[test]
fn hosts_in_a_reply_are_classed_but_never_repeated() {
    let mut reader = start();
    let call = "nohup echo https://api.internal.example/v1";
    let reply = list(&[&[("web.fetch", &[], &["api.internal.example"])]]);
    let answer = reader.ask(&judge_reply("h", call, DIAL, &reply));
    assert_names_only(&answer, &["internal", "api."]);
    assert!(
        ["allowed", "escalated"].contains(&answer["outcome"].as_str().unwrap()),
        "{answer}"
    );
    // The cloud metadata address is never within a dial.
    let call = "nohup echo http://169.254.169.254/latest";
    let reply = list(&[&[("web.fetch", &[], &["169.254.169.254"])]]);
    let answer = reader.ask(&judge_reply("m", call, DIAL, &reply));
    assert_eq!(answer["outcome"], "escalated", "{answer}");
    assert_names_only(&answer, &["169.254"]);
}

#[test]
fn errors_are_closed_codes() {
    let mut reader = start();
    let long_id = "x".repeat(65);
    for (line, want) in [
        (
            "not json".to_owned(),
            json!({"id": "", "error": "bad_request"}),
        ),
        (
            "[1,2]".to_owned(),
            json!({"id": "", "error": "bad_request"}),
        ),
        ("".to_owned(), json!({"id": "", "error": "bad_request"})),
        (
            r#"{"op":"read","command":"ls"}"#.to_owned(),
            json!({"id": "", "error": "bad_request"}),
        ),
        (
            r#"{"op":"read","id":"","command":"ls"}"#.to_owned(),
            json!({"id": "", "error": "bad_request"}),
        ),
        (
            json!({"op": "read", "id": long_id, "command": "ls"}).to_string(),
            json!({"id": "", "error": "bad_request"}),
        ),
        (
            r#"{"id":"a","command":"ls"}"#.to_owned(),
            json!({"id": "a", "error": "bad_request"}),
        ),
        (
            r#"{"op":"write","id":"b"}"#.to_owned(),
            json!({"id": "b", "error": "unsupported_op"}),
        ),
        (
            r#"{"op":"read","id":"c"}"#.to_owned(),
            json!({"id": "c", "error": "bad_request"}),
        ),
        (
            r#"{"op":"read","id":"d","command":"ls","extra":1}"#.to_owned(),
            json!({"id": "d", "error": "bad_request"}),
        ),
        (
            r#"{"op":"read","id":"e","command":"ls","tool":"Write"}"#.to_owned(),
            json!({"id": "e", "error": "bad_request"}),
        ),
        (
            r#"{"op":"read","id":"f","command":"ls","context":{"run_root":"work/repo"}}"#
                .to_owned(),
            json!({"id": "f", "error": "bad_request"}),
        ),
        (
            r#"{"op":"read","id":"g","command":"ls","context":{"cwd":"/a\u0000b"}}"#.to_owned(),
            json!({"id": "g", "error": "bad_request"}),
        ),
        (
            r#"{"op":"read","id":"h","command":"ls","context":{"tmp":"/a"}}"#.to_owned(),
            json!({"id": "h", "error": "bad_request"}),
        ),
        (
            r#"{"op":"judge_prompt","id":"i","command":"ls"}"#.to_owned(),
            json!({"id": "i", "error": "bad_request"}),
        ),
        (
            r#"{"op":"judge_prompt","id":"j","command":"ls","dial":101}"#.to_owned(),
            json!({"id": "j", "error": "bad_request"}),
        ),
        (
            r#"{"op":"judge_prompt","id":"k","command":"ls","dial":50,"read_only_step":true}"#
                .to_owned(),
            json!({"id": "k", "error": "bad_request"}),
        ),
        (
            r#"{"op":"judge_reply","id":"l","command":"ls","dial":50}"#.to_owned(),
            json!({"id": "l", "error": "bad_request"}),
        ),
    ] {
        let mut bytes = line.clone().into_bytes();
        bytes.push(b'\n');
        reader.send_raw(&bytes);
        assert_eq!(reader.next(), want, "{line}");
    }
    // A reply over 64 KiB.
    let big = "x".repeat(64 * 1024 + 1);
    let answer = reader.ask(&judge_reply("big", "frobnicate", 75, &big));
    assert_eq!(answer, json!({"id": "big", "error": "too_large"}));
    // A line over 256 KiB is dropped unread, and the next line is answered as usual.
    let mut huge = serde_json::to_vec(&read("huge", &"a".repeat(300 * 1024))).unwrap();
    huge.push(b'\n');
    reader.send_raw(&huge);
    assert_eq!(reader.next(), json!({"id": "", "error": "too_large"}));
    assert_eq!(reader.ask(&read("after", "ls"))["id"], "after");
    let (status, _, _) = reader.finish();
    assert!(status.success());
}

#[test]
fn a_real_folder_on_this_computer_changes_nothing() {
    // A run folder that exists here, holding what the desktop would act on: a link out of the
    // run, a secret file, a bare name, a git repository with a hook.
    let real = tempfile_dir();
    let root = real.join("run");
    std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
    std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(root.join("build"), "x").unwrap();
    std::fs::write(root.join("notes.md"), "x").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc", root.join("link")).unwrap();
    // A home holding credentials wget sends by itself, and a curl config.
    let home = root.parent().unwrap().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join(".netrc"),
        "machine example.com login a password b\n",
    )
    .unwrap();
    std::fs::write(home.join(".curlrc"), "user = a:b\n").unwrap();
    // The same layout by name only: nothing there on this computer.
    let fake = format!("/nonexistent-{}/run", std::process::id());
    // The contract takes only `/`-rooted paths. On Windows that is the folder on the current
    // drive (the reader starts in the temp folder, on the same drive): still a real folder.
    let real = root.to_string_lossy().into_owned();
    let real = if cfg!(windows) {
        let rooted = real.split_once(':').map_or(real.as_str(), |(_, rest)| rest);
        rooted.replace('\\', "/")
    } else {
        real
    };
    let mut reader = start();
    let ask = |reader: &mut Reader, request: Value| {
        let mut answer = reader.ask(&request);
        answer["id"] = json!("x");
        answer
    };
    let with_root = |mut request: Value, root: &str| {
        // Beside the run folder, whichever separator the folder is written with.
        let home = std::path::Path::new(root)
            .parent()
            .unwrap()
            .join("home")
            .to_string_lossy()
            .into_owned();
        request["context"] = json!({"run_root": root, "cwd": root, "home_dir": home});
        request
    };
    let commands = [
        "cat link/passwd",
        "ls build notes.md",
        "git commit -m x",
        "git push origin main",
        "git diff --cached",
        "frobnicate build",
        "nohup echo build",
        "shasum $(ls notes.md)",
        "git init",
        "wget -O - --max-redirect=0 https://example.com",
        "curl -s https://example.com",
    ];
    for command in commands {
        for request in [
            read("x", command),
            judge_prompt("x", command, 75),
            judge_reply("x", command, 75, &list(&[&[("fs.read", &[], &[])]])),
        ] {
            let on_disk = ask(&mut reader, with_root(request.clone(), &real));
            let nowhere = ask(&mut reader, with_root(request.clone(), &fake));
            // A prompt quotes the call, never the folders: the same either way.
            assert_eq!(on_disk, nowhere, "{command}: {request}");
        }
    }
    // The link's target is not followed: `cat link/passwd` reads in the run, as written.
    let answer = reader.ask(&with_root(read("l", "cat link/passwd"), &real));
    assert_eq!(answer["action_id"], "fs.read", "{answer}");
    // A bare word that names a file there is not a path the model must list.
    let answer = reader.ask(&with_root(
        judge_reply(
            "b",
            "nohup echo build",
            75,
            &list(&[&[("fs.read", &[], &[])]]),
        ),
        &real,
    ));
    assert_eq!(answer["outcome"], "allowed", "{answer}");
    // Without a git repository to read, a commit counts its hooks as present and a push its
    // remote as outside the project.
    let answer = reader.ask(&with_root(read("p", "git push origin main"), &real));
    assert_eq!(answer["level"], 101, "{answer}");
    // Whether the checkout already has a `.git` cannot be told: `git init` is not the run's
    // own fresh repository.
    for root in [&real, &fake] {
        let answer = reader.ask(&with_root(read("i", "git init"), root));
        assert_ne!(
            (answer["action_id"].clone(), answer["level"].clone()),
            (json!("git.init"), json!(25)),
            "{answer}"
        );
    }
    // This computer's `.netrc` and `.curlrc` are never looked up: a plain fetch reads the same
    // whether or not they are here ...
    for root in [&real, &fake] {
        for command in [
            "wget -O - --max-redirect=0 https://example.com",
            "curl -s https://example.com",
        ] {
            let answer = reader.ask(&with_root(read("w", command), root));
            assert_eq!(
                (answer["action_id"].clone(), answer["level"].clone()),
                (json!("web.fetch"), json!(30)),
                "{command}: {answer}"
            );
        }
        // ... and credentials or a config the command names itself still count.
        for command in [
            "curl --netrc https://example.com",
            "curl -K cfg https://example.com",
            "wget --config=cfg -O - https://example.com",
        ] {
            let answer = reader.ask(&with_root(read("c", command), root));
            assert!(
                answer["level"].as_u64().unwrap() > 30,
                "{command}: {answer}"
            );
        }
    }
}

fn tempfile_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tamma-shell-reader-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// How long the reader takes to answer `request`: the fastest of three tries. Each request is
/// answered from the request alone, so a try held up only by a busy machine (another test's
/// process scheduled first) is not the reader's time; a slow path is slow on every try. All
/// three answers must be the same.
fn fastest(reader: &mut Reader, request: &Value) -> Duration {
    let (first, mut best) = reader.timed(request);
    for _ in 0..2 {
        let (answer, took) = reader.timed(request);
        assert_eq!(answer, first, "the same request answered differently");
        best = best.min(took);
    }
    best
}

#[test]
fn every_request_meets_its_latency_budget() {
    let mut reader = start();
    assert!(
        reader.started_in <= budget(3_000),
        "start: {:?}",
        reader.started_in
    );
    for command in roombook_and_gridcalc().into_iter().map(|(_, c, _)| c) {
        let took = fastest(&mut reader, &read("t", &command));
        assert!(took <= budget(100), "read took {took:?}: {command}");
        let took = fastest(&mut reader, &judge_prompt("t", &command, 75));
        assert!(
            took <= budget(1_000),
            "judge_prompt took {took:?}: {command}"
        );
        let reply = list(&[&[("fs.read", &[], &[])]]);
        let took = fastest(&mut reader, &judge_reply("t", &command, 75, &reply));
        assert!(
            took <= budget(1_000),
            "judge_reply took {took:?}: {command}"
        );
    }
}

/// The scratch folder (`$TMPDIR`) on the runner.
const SCRATCH: &str = "/home/runner/scratch";

/// The commands real benchmark runs asked a person about, and what the reader answers at dial
/// 75: `(action_id, level, routing_kind)`. The reader sees no sandbox, no confirmed checks and
/// no disk, so each fact only those could give takes the matrix's `when_unknown`: no verified
/// sandbox (inline and project code is `shell.run.local` 85), and a substitution's listing, a
/// remote, a hook or an index it cannot read are outside the project.
fn roombook_and_gridcalc() -> Vec<(&'static str, String, (&'static str, u8, Value))> {
    let tests = "test/ics-move.test.js test/spec.test.js test/store-move.test.js";
    let local = ("shell.run.local", 85, Value::Null);
    vec![
        // roombook v0.1.51 (`crates/tamma-decide/tests/roombook_v0151_classify.rs`).
        ("v0151 ask 1", "cd \"$PWD\" && python3 - <<'EOF' 2>/dev/null || true\nprint('trailing spaces')\nEOF\nperl -pi -e 's/a/b/' test/move.test.js; npm run lint 2>&1 | tail -30".into(), local.clone()),
        ("v0151 ask 2", "perl -pi -e 's/a/b/' test/a.test.js; perl -pi -e 's/c/d/' test/b.test.js; perl -pi -e 's/e/f/' test/c.test.js; npm run lint 2>&1 | tail -5".into(), local.clone()),
        ("v0151 ask 3", "perl -pi -e 's/[ \\t]+$//' test/move.test.js && npm run lint 2>&1 | tail -2 && npm run test 2>&1 | grep -E \"^(not ok|ok) |^# (tests|pass|fail)\"".into(), local.clone()),
        ("v0151 ask 4", "awk '/failing tests:/{f=1} f' \"$TMPDIR/run.txt\" | grep -E \"^✖|AssertionError|TypeError|ERR_MODULE|message:|Error \\[|is not a function|Cannot find\" | grep -vE \"^\\s+at \" | awk '!seen[$0]++' | head -150".into(), ("fs.read", 0, Value::Null)),
        ("v0151 ask 5", "printf '%s\\n' '' '## Moving a booking' '' '_New. Everything above keeps working exactly as described._' >> SPEC.md && tail -3 SPEC.md".into(), ("fs.write", 25, Value::Null)),
        ("v0151 ask 6", "for i in $(seq 1 3); do ( node --test --test-reporter=tap test/*.test.js > $TMPDIR/sa$i.txt 2>&1 & ); done; sleep 60; wait; node -e 'console.log(1)'; grep -l '^not ok' $TMPDIR/sa*.txt; grep -h -A30 '^not ok' $TMPDIR/sa*.txt | head -80".into(), local.clone()),
        ("v0151 ask 7", "grep -c '^ok' $TMPDIR/sa*.txt; grep -h -A30 '^not ok' $TMPDIR/sa*.txt | head -60".into(), ("fs.read", 0, Value::Null)),
        ("v0151 ask 8", "for i in 1 2 3 4; do npm run test > $TMPDIR/full$i.txt 2>&1; grep -E '^ℹ fail' $TMPDIR/full$i.txt; done; grep -h -B2 -A25 'failing tests:' $TMPDIR/full*.txt | head -150".into(), local.clone()),
        ("v0151 ask 9", "cd \"$PWD\"; for r in 1 2 3; do for i in $(seq 1 3); do node --test test/a.test.js test/b.test.js test/c.test.js > $TMPDIR/p$r-$i.txt 2>&1 & done; wait; done 2>/dev/null; grep -l 'not ok' $TMPDIR/p*.txt".into(), local.clone()),
        ("v0151 ask 10", "for r in 1 2; do for i in $(seq 1 3); do npm run test > $TMPDIR/q$r-$i.txt 2>&1 & done; wait; done 2>/dev/null; grep -h '^ℹ fail' $TMPDIR/q*.txt; grep -h -A30 'failing tests:' $TMPDIR/q*.txt | head -120".into(), local.clone()),
        ("v0151 ask 11", "ps -ax -o pid,etime,command | grep -E 'node' | grep -v grep | head -20".into(), ("fs.read.outside", 90, Value::Null)),
        // roombook v0.1.48 (`crates/tamma-decide/tests/roombook_v0148_classify.rs`).
        ("v0148 d tmpdir", "D=$(mktemp -d \"$TMPDIR/rbv.XXXXXX\"); echo \"$D\"; cat > \"$D/verify.mjs\" <<'EOT'\nconsole.log(1)\nEOT\nnode \"$D/verify.mjs\" a b".into(), ("shell.run", 85, Value::Null)),
        ("v0148 d scratch", format!("D=$(mktemp -d {SCRATCH}/rb.XXXXXX); cat > \"$D/drive.mjs\" <<'EOT'\nx\nEOT\nnode \"$D/drive.mjs\""), ("shell.run", 85, Value::Null)),
        ("v0148 d /tmp", "D=$(mktemp -d /tmp/rb.XXXXXX); cat > \"$D/drive.mjs\" <<'EOT'\nx\nEOT".into(), ("fs.write.outside", 101, json!("always_ask"))),
        ("v0148 e subst", format!("grep -rn \"foo\" src public | head ; sed -n '1,5p' src/move.js ; rm -rf \"$(cat {SCRATCH}/rb.pIou/dir)\""), ("fs.delete.outside", 101, json!("always_ask"))),
        ("v0148 e literal", format!("grep -rn \"foo\" src public | head ; sed -n '1,5p' src/move.js ; rm -rf {SCRATCH}/rb.pIou"), ("fs.delete.untracked", 50, Value::Null)),
        ("v0148 bc 1", format!("git diff --stat HEAD && wc -l src/move.js public/move.js && shasum -a 256 $(ls {tests} | sort)"), ("fs.read.outside", 90, Value::Null)),
        ("v0148 bc 2", format!("shasum -a 256 $(printf '%s\\n' {tests} | sort) ; git status --short"), ("fs.read.outside", 90, Value::Null)),
        ("v0148 bc 3", format!("for f in $(ls {tests}); do shasum -a 256 \"$f\"; done"), ("fs.read.outside", 90, Value::Null)),
        ("v0148 tee", format!("ls {tests} | sort | tee /tmp/a.sha | shasum -a 256"), ("fs.write.outside", 101, json!("always_ask"))),
        ("v0148 xargs", format!("ls {tests} | sort | xargs shasum -a 256 | tee {SCRATCH}/a.sha"), ("fs.read.outside", 90, Value::Null)),
        // gridcalc v0.1.48 (`crates/tamma-decide/tests/gridcalc_v0148_check_pipes.rs`): without
        // the run's confirmed checks, `npm test` is the project's own code, run unsandboxed.
        ("gridcalc 8269", "npm test 2>&1 | grep -E \"passing|failing\" ; npm run lint 2>&1 | tail -3 ; echo \"exit codes: ${PIPESTATUS[*]}\"".into(), local.clone()),
        ("gridcalc 8376", "npm test 2>&1 | tail -12 ; npm run lint 2>&1 | tail -4 ; echo \"${PIPESTATUS[@]}\" ; shasum -a 256 test/cli.test.js test/engine.test.js test/ops.test.js test/page.test.js test/sort.test.js | diff - \"$TMPDIR/red.sha\" && echo \"red tests unchanged\"".into(), local.clone()),
        ("gridcalc zsh", "npm test 2>&1 | grep -E \"passing|failing\" ; npm run lint 2>&1 | tail -3 ; echo \"exit ${pipestatus[1]}\"".into(), local.clone()),
        ("gridcalc bracket", "npm test 2>&1 | grep -E \"passing|failing\" ; npm run lint 2>&1 | tail -3 ; echo [lint]".into(), local),
    ]
}

#[test]
fn roombook_and_gridcalc_asks_read_as_pinned() {
    let mut reader = start();
    let mut wrong = Vec::new();
    for (name, command, (action, level, kind)) in roombook_and_gridcalc() {
        let mut request = read(name, &command);
        request["dial"] = json!(75);
        let answer = reader.ask(&request);
        assert_names_only(&answer, &["runner", "scratch", "SPEC.md", "move.test"]);
        let got = (
            answer["action_id"].clone(),
            answer["level"].clone(),
            answer["routing_kind"].clone(),
        );
        if got != (json!(action), json!(level), kind.clone()) {
            wrong.push(format!(
                "{name}: got {got:?}, want ({action}, {level}, {kind})"
            ));
        }
        // None of them is a call the model maps: each is decided by the rules.
        let prompt = reader.ask(&judge_prompt(name, &command, 75));
        assert_eq!(prompt["to_person"], "not_unclear", "{name}: {prompt}");
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
