//! How container commands are decided: one Tamma reads in full like any other command, any other
//! as the riskiest container action (`container.run.host`), with no model call. The judge here
//! is a fake port that names `container.run` for everything; no container program is ever
//! started.
use super::judged_tests::{ask_at, FakeJudge};
use super::*;

/// The model's list: `container.run` for the call, and every project file a command here names.
const RUNS_A_CONTAINER: &str = r#"{"parts":[{"part":1,"actions":[{"action":"container.run","paths":["compose.yaml","src","./src","src/a.txt","."]}]}]}"#;

const DIALS: [u8; 4] = [75, 94, 95, 100];

/// How one command was answered.
#[derive(Debug, PartialEq, Eq)]
struct Answer {
    allowed: bool,
    model_calls: usize,
    /// The card's reason, when a card went up.
    card: Option<String>,
}

fn answer(command: &str, edits: bool, dial: u8) -> (Answer, Value) {
    let run = Run::new();
    std::fs::write(
        run.root_path().join("compose.yaml"),
        "services:\n  web:\n    image: x\n",
    )
    .unwrap();
    let judge = FakeJudge::new(RUNS_A_CONTAINER);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    let stage = if edits { "implement" } else { "verify" };
    let (_, decision, audit) = ask_at(&run, "wf-c", stage, edits, &bash("c", command), dial);
    let card = run
        .stored
        .lock()
        .unwrap()
        .iter()
        .find(|e| e.event_type == ev::APPROVAL_REQUESTED)
        .map(|e| e.payload["reasonCode"].as_str().unwrap_or("").to_owned());
    let answer = Answer {
        allowed: decision.is_allow(),
        model_calls: judge.calls(),
        card,
    };
    (answer, audit)
}

/// `{d}` is `docker` or `podman`.
const UNREAD: &[&str] = &[
    // An option Tamma does not know, or reads only in another form.
    "{d} run --frob x",
    "{d} run --privileged=true x",
    "{d} run --cgroupns=host x",
    "{d} run --cgroupns host x",
    "{d} run --env-file vars x",
    "{d} run -itv ./src:/app x",
    "{d} run -e NAME x",
    "{d} run --env NAME x",
    "{d} build --build-arg NAME .",
    "{d} -v run --rm x",
    "{d} --version run --rm x",
    "{d} --help run --privileged x",
    "{d} run --network container:web x",
    "{d} run --mount type=volume,source=v,target=/v,volume-driver=x y",
    // Other ways to make a container, and one that exists already.
    "{d} create x",
    "{d} create --privileged x",
    "{d} create --pid=host x",
    "{d} container run x",
    "{d} container create x",
    "{d} start web",
    "{d} restart web",
    // Files, engines and settings.
    "{d} cp web:/a src/a.txt",
    "{d} volume create --opt type=none v",
    "{d} context use c",
    "{d} --context c run --rm x",
    "{d} -c c run --rm x",
    "{d} -H tcp://h:1 run --rm x",
    "{d} --host=tcp://h:1 run --rm x",
    "DOCKER_HOST=tcp://h:1 {d} run --rm x",
    "export CONTAINER_HOST=tcp://h:1; {d} run --rm x",
    "env A=1 {d} run --rm x",
    // Every compose command.
    "{d} compose up",
    "{d} compose up -d",
    "{d} compose -f compose.yaml up",
    "{d} compose run web",
    "{d} compose down",
    "{d} compose logs",
    "{d}-compose up",
    "{d}-compose -f compose.yaml up -d",
    "{d}-compose ps",
    "{d} compose down --remove-orphans",
    // Another name for the program, and other container programs.
    "{d}.cmd run --rm x",
    "{d}.lima run --rm x",
    "com.docker.cli run --rm x",
    "buildah run x",
    "container run x",
    "crictl run x",
    "ctr run x y",
    "finch run --rm x",
    "nerdctl run --rm x",
    "runc run x",
    "{d}.exe run --rm x",
    "{D} create x",
    // The same behind something else.
    "cd src && {d} create x",
    "cd - && {d} compose up",
    "sh -c '{d} create x'",
    "bash -lc \"cd src; {d} compose up\"",
    "env A=1 {d} create x",
    "nohup {d} create x",
    "timeout 60 {d} compose up",
    "time {d} create x",
    "for i in 1 2; do {d} create x; done",
    "if true; then {d} compose up; fi",
    "({d} create x)",
    "{ {d} create x; }",
    "true && {d} run --rm x && {d} compose up",
    "{d} ps | {d} create x",
    "echo $({d} create x)",
    "echo $(env A=1 {d} create x)",
    "sh <<'EOF'\n{d} create x\nEOF",
    "{d} \\\n create x",
    "eval {d} create x",
    "eval '{d} compose up'",
    "find src -exec {d} create x ;",
    "stdbuf -oL {d} create x",
    "awk 'BEGIN { system(\"{d} create x\") }'",
    "coproc {d} create x",
];

fn written(command: &str, program: &str) -> String {
    command
        .replace("{d}", program)
        .replace("{D}", &program.to_ascii_uppercase())
}

/// A container program inside shell Tamma cannot take apart, or behind a program it does not
/// know: the container is not the only thing it did not read.
const HIDDEN: &[&str] = &[
    "f() { {d} \"$@\"; }; f create x",
    "echo '{d} create x' | sh",
    "$'{d}' create x",
    "xargs {d} create < src/a.txt",
    "frobnicate {d} create x",
    "find src -name a.txt -exec {d} create {} +",
    "npx {d} create x",
    "watch {d} compose up",
    "script -q /dev/null {d} create x",
    "trap '{d} create x' EXIT",
    "alias k={d}; k create x",
    "$(which {d}) create x",
    "{d} run $OPTS x",
    "{d} run --rm $IMG",
    "{d} exec web $X",
    "nohup frobnicate {d} create x",
    "env A=1 frobnicate {d} create x",
    // Something else it did not read, beside the container.
    "nohup frobnicate; {d} compose up",
    "env A=1 frobnicate; {d} compose up",
    "{d} compose up && timeout 5 frobnicate",
    "{d} compose up | nohup frobnicate",
    "frobnicate; {d} compose up",
    "cat $(ls src); {d} compose up",
    "docker() { frobnicate; }; nohup docker create x",
    "PATH=bin {d} create x",
    "export PATH=bin; {d} create x",
    "alias {d}=frobnicate; {d} create x",
    // A path is any program.
    "./{d} run --rm x",
    "bin/{d} create x",
    "/usr/local/bin/{d} run --rm x",
    "/usr/local/bin/{d} run --privileged x",
    "~/bin/{d} ps",
    "nohup ./{d} create x",
    "bin/{d}.exe create x",
    "bin/{d}-compose up",
    "bin/container deploy",
    "find src -exec ./{d} create x ;",
    "PATH=bin find src -exec {d} create x ;",
    "export PATH=bin; find src -exec {d} create x ;",
    "eval \"$X\"; {d} compose up",
];

/// What a container program does besides running containers, wherever its options stand, with the
/// matrix's own action for it.
const WORSE: &[(&str, &str)] = &[
    ("{d} push x", "pkg.publish.public"),
    ("{d} --context c push x", "pkg.publish.public"),
    ("{d} -D push x", "pkg.publish.public"),
    ("{d} --context run push x", "pkg.publish.public"),
    ("{d} image push x", "pkg.publish.public"),
    ("{d} manifest push x", "pkg.publish.public"),
    ("{d} compose push", "pkg.publish.public"),
    ("{d} compose -f compose.yaml push web", "pkg.publish.public"),
    ("{d}-compose push", "pkg.publish.public"),
    ("{d} compose build --push", "pkg.publish.public"),
    ("{d} build --push -t x .", "pkg.publish.public"),
    ("{d} buildx build --push .", "pkg.publish.public"),
    (
        "{d} buildx build --output type=registry .",
        "pkg.publish.public",
    ),
    (
        "{d} buildx build -o type=image,push=true .",
        "pkg.publish.public",
    ),
    ("{d} buildx bake --push", "pkg.publish.public"),
    (
        "{d} buildx bake --set *.output=type=registry",
        "pkg.publish.public",
    ),
    (
        "{d} buildx build -o type=image,push=1 .",
        "pkg.publish.public",
    ),
    (
        "{d} buildx build -o type=image,push=True .",
        "pkg.publish.public",
    ),
    (
        "{d} buildx build --output type=image,push=TRUE .",
        "pkg.publish.public",
    ),
    (
        "{d} buildx build --output=type=image,name=x,push .",
        "pkg.publish.public",
    ),
    (
        "{d} buildx build --output=push=t,type=image .",
        "pkg.publish.public",
    ),
    ("{d} build --push=1 .", "pkg.publish.public"),
    ("{d} trust sign x", "pkg.publish.public"),
    ("{d} farm build -t x .", "pkg.publish.public"),
    ("sh -c '{d} image push x'", "pkg.publish.public"),
    ("find src -exec {d} image push x ;", "pkg.publish.public"),
    ("find src -exec d\\ocker push x ;", "pkg.publish.public"),
    ("find src -exec p\\odman push x ;", "pkg.publish.public"),
    (
        "awk 'BEGIN { system(\"d\\\\ocker push x\") }'",
        "pkg.publish.public",
    ),
    (
        "awk 'BEGIN { system(\"p\\\\odman push x\") }'",
        "pkg.publish.public",
    ),
    ("buildah push x", "pkg.publish.public"),
    ("{d} login", "account.credentials.change"),
    ("{d} --config d login", "account.credentials.change"),
    ("{d} compose down -v", "container.prune.global"),
    ("{d} compose down -t5 -v", "container.prune.global"),
    ("{d} compose down --volumes", "container.prune.global"),
    ("{d} compose down --rmi all", "container.prune.global"),
    (
        "{d} compose -f compose.yaml down -v",
        "container.prune.global",
    ),
    ("{d}-compose down -v", "container.prune.global"),
    ("{d} compose rm -fsv", "container.prune.global"),
    ("{d} volume rm v", "container.prune.global"),
    ("{d} volume prune", "container.prune.global"),
    ("{d} --context c volume rm v", "container.prune.global"),
    ("{d} system prune -a", "container.prune.global"),
    ("{d} image prune -af", "container.prune.global"),
    ("{d} container prune", "container.prune.global"),
    ("{d} system reset", "container.prune.global"),
    ("{d} exec web ls", "shell.opaque"),
    ("{d} exec -it web sh", "shell.opaque"),
    ("{d} exec --privileged web ls", "shell.opaque"),
    ("{d} --context c exec web ls", "shell.opaque"),
    ("{d} container exec web ls", "shell.opaque"),
    ("{d} compose exec web ls", "shell.opaque"),
    ("{d} compose -f compose.yaml exec -T web ls", "shell.opaque"),
    ("{d}-compose exec web ls", "shell.opaque"),
    ("env A=1 {d} exec web ls", "shell.opaque"),
    ("env A=1 {d} container exec web ls", "shell.opaque"),
    ("sh -c '{d} exec web ls'", "shell.opaque"),
    ("sh -c '{d} compose exec web ls'", "shell.opaque"),
    ("find src -exec {d} exec web ls ;", "shell.opaque"),
    ("find src -exec {d} container exec web ls ;", "shell.opaque"),
    ("find src -exec {d} compose exec web ls ;", "shell.opaque"),
    ("nohup {d} exec web ls", "shell.opaque"),
    ("{d} ps && {d} exec web ls", "shell.opaque"),
    ("{d} machine rm", "container.prune.global"),
];

/// Asks the person: no model call, and a card with `card`'s reason.
fn asks(card: &str) -> Answer {
    Answer {
        allowed: false,
        model_calls: 0,
        card: Some(card.into()),
    }
}

const RUNS: Answer = Answer {
    allowed: true,
    model_calls: 0,
    card: None,
};

/// Each counts as `container.run.host`: it asks below 95 and runs from it, never with a model
/// call. In a read-only step it asks at every dial.
fn unread_is_the_riskiest_container_action(program: &str) {
    let mut wrong = Vec::new();
    for command in UNREAD {
        let command = written(command, program);
        for dial in DIALS {
            let (got, audit) = answer(&command, true, dial);
            // Windows takes the `//` after `=` for a network folder: a read outside the project.
            let outside = cfg!(windows) && command.contains("=tcp://h:1 run");
            let expected = if outside {
                asks("access_floor")
            } else if dial < 95 {
                asks("container_unread")
            } else {
                RUNS
            };
            let counts_as = if outside {
                audit["actionId"] == "fs.read.outside"
            } else {
                audit["actionId"] == "container.run.host" && audit["level"] == 95
            };
            if got != expected || !counts_as {
                wrong.push(format!("{dial} {command}: {got:?} {}", audit["actionId"]));
            }
        }
        for dial in [75, 100] {
            let (got, _) = answer(&command, false, dial);
            if got.allowed || got.model_calls > 0 {
                wrong.push(format!("read-only {dial} {command}: {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} {wrong:#?}", wrong.len());
}

#[test]
fn a_docker_command_tamma_cannot_fully_read_counts_as_the_riskiest() {
    unread_is_the_riskiest_container_action("docker");
}

#[test]
fn a_podman_command_tamma_cannot_fully_read_counts_as_the_riskiest() {
    unread_is_the_riskiest_container_action("podman");
}

/// Being unread never lowers what else the call is: these ask at every dial, with no model call.
#[test]
fn what_always_asks_still_does_around_a_container() {
    let mut wrong = Vec::new();
    for program in ["docker", "podman"] {
        let mut check = |command: &str, action: Option<&str>| {
            let command = written(command, program);
            for dial in DIALS {
                let (got, audit) = answer(&command, true, dial);
                let other = action.is_some_and(|a| audit["actionId"] != a || audit["level"] != 101);
                if got.allowed || got.model_calls > 0 || got.card.is_none() || other {
                    wrong.push(format!("{dial} {command}: {got:?} {}", audit["actionId"]));
                }
            }
        };
        for command in HIDDEN {
            check(command, None);
        }
        for (command, action) in WORSE {
            check(command, Some(action));
        }
        check("sudo {d} compose up", Some("shell.run.elevated"));
        check("{d} compose up; rm -rf ~/x", None);
        check("{d} compose up > ~/.zshrc", Some("fs.write.outside"));
        check(
            "cat ~/.ssh/id_rsa; {d} exec web ls",
            Some("fs.read.secrets"),
        );
    }
    assert!(wrong.is_empty(), "{} {wrong:#?}", wrong.len());
}

/// A word that is a name or the container's own command says nothing of what the program does.
#[test]
fn a_name_is_not_taken_for_what_the_program_does() {
    for command in [
        "docker compose run web npm login",
        "docker compose up push",
        "docker compose run web prune",
        "docker start login",
        "docker compose down web",
        "docker builder prune",
        "docker buildx build --cache-from type=registry,ref=x .",
        "docker buildx build -o type=image,push=false .",
        "docker buildx build --push=0 .",
        "docker compose build push",
    ] {
        let (got, audit) = answer(command, true, 95);
        assert_eq!(got, RUNS, "{command} {audit}");
    }
    // Read in full: the model names it, whatever the image is called.
    let (got, _) = answer("docker run --rm push", true, 75);
    assert_eq!((got.allowed, got.model_calls), (true, 1));
}

/// Read in full, these are decided as they were: the model names what they do, and the rules
/// decide by its level.
#[test]
fn a_container_command_tamma_reads_in_full_is_decided_as_before() {
    let mut wrong = Vec::new();
    for program in ["docker", "podman"] {
        for command in [
            "{d} run --rm x",
            "{d} run -it --rm x sh",
            "{d} run --rm --name w --network web x",
            "timeout 60 {d} run --rm x",
            "sh -c '{d} run --rm x'",
            "{d} ps",
            "{d} ps -a",
            "{d} logs web",
            "{d} images",
            "{d} stop web",
            "{d} --version",
            "{d} -v",
            "{d} system df",
            "{d} run --rm -- x",
        ] {
            let command = written(command, program);
            for dial in DIALS {
                let (got, _) = answer(&command, true, dial);
                if (got.allowed, got.model_calls, &got.card) != (true, 1, &None) {
                    wrong.push(format!("{dial} {command}: {got:?}"));
                }
            }
        }
        // A folder of the project: not marked, so its card and its answer are as before.
        for command in [
            "{d} run --rm -v ./src:/app x",
            "{d} run --rm -v $PWD:/app x",
            "{d} run --rm -v data:/d x",
            "{d} run --rm --mount type=bind,source=./src,target=/app x",
            "{d} build .",
            "{d} build -t x -f src/a.txt .",
            "{d} build . -t x",
            "{d} run -dp 3000:3000 x",
            "{d} run --rm -e A=b x",
        ] {
            let command = written(command, program);
            let (got, audit) = answer(&command, true, 75);
            if got.card.as_deref() == Some("container_unread") || audit["level"] != 85 {
                wrong.push(format!("{command}: {got:?} {audit}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Access the rules read keeps its level: 95 asks below that dial and runs from it. Its card
/// says what the container is given.
#[test]
fn access_to_the_computer_the_rules_read_keeps_its_level() {
    for program in ["docker", "podman"] {
        for command in ["{d} run --privileged x", "{d} run -v /:/h x"] {
            let command = written(command, program);
            for dial in DIALS {
                let (got, audit) = answer(&command, true, dial);
                assert_eq!(audit["actionId"], "container.run.host", "{audit}");
                assert_eq!(audit["level"], 95, "{audit}");
                let expected = Answer {
                    allowed: dial >= 95,
                    model_calls: 0,
                    card: (dial < 95).then(|| "container_host".to_owned()),
                };
                assert_eq!(got, expected, "{dial} {command}");
            }
        }
    }
}

/// A command that only holds the name in its words runs no container.
#[test]
fn a_command_that_only_names_a_container_program_is_not_held() {
    for command in [
        "grep docker src/a.txt",
        "grep -E 'docker|podman compose' src/a.txt",
        "echo 'docker compose up'",
        "ls docker",
    ] {
        let run = Run::new();
        let (turn, exec) = run.step("wf-named", "implement", true);
        let decision = exec.decide(&bash("named", command));
        assert_eq!(decision, ApprovalDecision::AllowOnce, "{command}");
        assert!(!carded(&turn, "named"), "{command}");
    }
}

/// `container.run` named by the model for a call in which the rules read no container command
/// counts as unread: 95.
#[test]
fn a_container_only_the_model_names_counts_as_the_riskiest() {
    for command in ["frobnicate up", "npx frobnicate"] {
        for dial in DIALS {
            let (got, audit) = answer(command, true, dial);
            assert_eq!(got.model_calls, 1, "{dial} {command} {audit}");
            assert_eq!(got.allowed, dial >= 95, "{dial} {command} {audit}");
            let named = &audit["routing"]["judge"]["actions"][0];
            assert_eq!(named["action"], "container.run.host", "{audit}");
            assert_eq!(named["level"], 95, "{audit}");
        }
    }
}

/// The folder a call runs in is not a command: its name holds nothing.
#[test]
fn a_folder_with_the_name_is_not_a_container_program() {
    let run = Run::new();
    let here = run.root_path().join("docker");
    std::fs::create_dir(&here).unwrap();
    let mut req = bash("f", "npx frobnicate");
    req.input["cwd"] = json!(here);
    let _ = ask_at(&run, "wf-f", "implement", true, &req, 75);
    let stored = run.stored.lock().unwrap();
    let card = stored
        .iter()
        .find(|e| e.event_type == ev::APPROVAL_REQUESTED)
        .unwrap();
    assert_eq!(card.payload["reasonCode"], "always_asks");
}

/// A workflow step's ask reaches no person, and no model is asked about it: it is held.
#[test]
fn a_workflow_step_holds_it_with_no_model_call() {
    for command in ["docker compose up", "npx docker ps", "docker image push x"] {
        let run = Run::new();
        let judge = FakeJudge::new(r#"{"decision":"deny","guidance":"no"}"#);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        let (turn, exec) = run.workflow_step("wf-s", "implement", true, true);
        let decision = exec.decide(&bash("s", command));
        assert!(!decision.is_allow(), "{command}: {decision:?}");
        assert_eq!(judge.calls(), 0, "{command}");
        assert!(!carded(&turn, "s"), "{command}");
        let audit = run.audits().pop().unwrap();
        assert_eq!(audit["routing"]["answer"], "step_held", "{audit}");
    }
}

/// Codex's shell call, as text and as words, is decided the same.
#[test]
fn a_codex_shell_call_is_decided_the_same() {
    for words in [
        json!("docker compose up"),
        json!(["docker", "compose", "up"]),
        json!(["bash", "-lc", "docker compose up"]),
    ] {
        for dial in DIALS {
            let run = Run::new();
            let judge = FakeJudge::new(RUNS_A_CONTAINER);
            run.judged_by(judge.clone(), Duration::from_secs(60));
            let req = ApprovalRequest {
                tool_name: "shell".into(),
                input: json!({"command": words, "cwd": run.root_path()}),
                tool_set: Some(crate::tool_actions::ToolSet::Codex),
                ..bash("x", "")
            };
            let (_, decision, audit) = ask_at(&run, "wf-x", "implement", true, &req, dial);
            // On Windows this shell is not a POSIX one, so any call of it asks.
            let runs = dial >= 95 && !cfg!(windows);
            assert_eq!(decision.is_allow(), runs, "{dial} {words} {audit}");
            assert_eq!(audit["level"], 95, "{audit}");
            assert_eq!(judge.calls(), 0, "{words}");
        }
    }
}

/// Asked again after an answer, it asks again; no answer is kept for it or for another one.
#[test]
fn an_answer_is_never_kept_for_the_next_one() {
    let run = Run::new();
    let judge = FakeJudge::new(RUNS_A_CONTAINER);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    for i in 0..2 {
        let req = bash(&format!("r{i}"), "docker compose up");
        let (turn, decision, _) = ask_at(&run, &format!("wf-r{i}"), "implement", true, &req, 75);
        assert!(!decision.is_allow());
        assert!(carded(&turn, &req.request_id));
    }
    assert_eq!(judge.calls(), 0);
    for edits in [true, false] {
        let policy = crate::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: edits,
            sandbox_verified: true,
            ..Default::default()
        };
        for command in [
            "docker compose up",
            "docker compose down",
            "docker start web",
            "docker run --privileged=true x",
        ] {
            let req = bash("k", command);
            let classified = policy.classify("proj", "wf-k", Some(run.root.path()), &req);
            let key = policy.memory_key(Some(run.root.path()), &req, &classified.request);
            assert!(key.is_err(), "{command}: {key:?}");
        }
    }
}
