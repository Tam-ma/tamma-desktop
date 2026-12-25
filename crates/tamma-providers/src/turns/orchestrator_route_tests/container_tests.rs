//! Container commands Tamma can't fully read ask the person, whatever the model answers.
//! The judge here is a fake port that names `container.run` for everything; no container
//! program is ever started.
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
    "{d} exec web ls",
    "{d} exec -it web ls",
    "{d} exec --privileged web ls",
    "{d} container exec web ls",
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
    "{d} compose exec web ls",
    "{d} compose down",
    "{d} compose logs",
    "{d}-compose up",
    "{d}-compose -f compose.yaml up -d",
    "{d}-compose ps",
    // Another name for the program.
    "/usr/local/bin/{d} run --rm x",
    "./{d} run --rm x",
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
    "f() { {d} \"$@\"; }; f create x",
    "echo $({d} create x)",
    "echo $(env A=1 {d} create x)",
    "echo '{d} create x' | sh",
    "sh <<'EOF'\n{d} create x\nEOF",
    "$'{d}' create x",
    "{d} \\\n create x",
    "eval {d} create x",
    "eval '{d} compose up'",
    "xargs {d} create < src/a.txt",
    "frobnicate {d} create x",
    "env A=1 frobnicate {d} create x",
    "nohup frobnicate {d} create x",
    "find src -exec {d} create x ;",
    "find src -name a.txt -exec {d} create {} +",
    "npx {d} create x",
    "watch {d} compose up",
    "script -q /dev/null {d} create x",
    "stdbuf -oL {d} create x",
    "awk 'BEGIN { system(\"{d} create x\") }'",
    "coproc {d} create x",
    "trap '{d} create x' EXIT",
    "alias k={d}; k create x",
    "$(which {d}) create x",
    "{d} run $OPTS x",
    "{d} run --rm $IMG",
];

fn written(command: &str, program: &str) -> String {
    command
        .replace("{d}", program)
        .replace("{D}", &program.to_ascii_uppercase())
}

/// Each asks the person at every dial, in a step that may edit and in a read-only one, and the
/// model is never asked. The card says Tamma did not check what the containers could reach.
fn unread_asks_the_person(program: &str) {
    let mut wrong = Vec::new();
    for command in UNREAD {
        let command = written(command, program);
        for dial in DIALS {
            let (got, audit) = answer(&command, true, dial);
            let expected = Answer {
                allowed: false,
                model_calls: 0,
                card: Some("container_unread".into()),
            };
            if got != expected || audit["routing"]["to"] != "person" {
                wrong.push(format!("{dial} {command}: {got:?}"));
            }
        }
        let (got, _) = answer(&command, false, 75);
        if got.allowed || got.model_calls > 0 {
            wrong.push(format!("read-only {command}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{} {wrong:#?}", wrong.len());
}

#[test]
fn a_docker_command_tamma_cannot_fully_read_asks_the_person() {
    unread_asks_the_person("docker");
}

#[test]
fn a_podman_command_tamma_cannot_fully_read_asks_the_person() {
    unread_asks_the_person("podman");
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
