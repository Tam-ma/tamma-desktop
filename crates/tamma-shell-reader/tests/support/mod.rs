//! The real `tamma-shell-reader serve` over pipes, with the production environment (only `PATH`
//! and `LANG`), and every line each way checked against the `tamma-shell-reader/1` schema.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]
// Test code: it spawns the reader under test, not an act of Tamma's.
#![allow(clippy::disallowed_types)]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The reader under test: this build's, or the one `TAMMA_SHELL_READER_BIN` names (CI points it
/// at the release archive's static binary).
pub fn bin() -> String {
    std::env::var("TAMMA_SHELL_READER_BIN")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_tamma-shell-reader").to_owned())
}

/// Whether the reader under test is a release build named by `TAMMA_SHELL_READER_BIN`.
pub fn release_binary() -> bool {
    std::env::var_os("TAMMA_SHELL_READER_BIN").is_some()
}

/// The contract's schema, compiled once.
pub fn schema() -> &'static jsonschema::Validator {
    static SCHEMA: OnceLock<jsonschema::Validator> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        let text = include_str!("../../contract/tamma-shell-reader-1.schema.json");
        let schema: Value = serde_json::from_str(text).unwrap();
        jsonschema::validator_for(&schema).expect("the contract schema compiles")
    })
}

/// Checks `value` against the schema's `$defs/<def>`.
pub fn assert_matches(def: &str, value: &Value) {
    let text = include_str!("../../contract/tamma-shell-reader-1.schema.json");
    let mut schema: Value = serde_json::from_str(text).unwrap();
    schema["$ref"] = json!(format!("#/$defs/{def}"));
    schema.as_object_mut().unwrap().remove("oneOf");
    let validator = jsonschema::validator_for(&schema).unwrap();
    let errors = validator
        .iter_errors(value)
        .map(|e| e.to_string())
        .collect::<Vec<_>>();
    assert!(errors.is_empty(), "{value} is not a {def}: {errors:?}");
}

/// A running reader.
pub struct Reader {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    /// How long the ready line took.
    pub started_in: Duration,
    pub ready: Value,
}

/// Starts `tamma-shell-reader serve` with only `PATH` and `LANG` set, from an empty folder.
pub fn start() -> Reader {
    let cwd = std::env::temp_dir();
    let begun = Instant::now();
    let mut child = Command::new(bin())
        .arg("serve")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the reader starts");
    let stdin = child.stdin.take();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let started_in = begun.elapsed();
    let ready: Value = serde_json::from_str(&line).expect("the ready line is JSON");
    assert_matches("ready", &ready);
    schema_check(&ready);
    Reader {
        child,
        stdin,
        stdout,
        started_in,
        ready,
    }
}

fn schema_check(value: &Value) {
    let errors = schema()
        .iter_errors(value)
        .map(|e| e.to_string())
        .collect::<Vec<_>>();
    assert!(errors.is_empty(), "{value} breaks the contract: {errors:?}");
}

impl Reader {
    /// Sends raw bytes (one or more lines).
    pub fn send_raw(&mut self, bytes: &[u8]) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(bytes).unwrap();
        stdin.flush().unwrap();
    }

    /// Sends one request, checked against the schema first.
    pub fn send(&mut self, request: &Value) {
        schema_check(request);
        let mut line = serde_json::to_vec(request).unwrap();
        line.push(b'\n');
        self.send_raw(&line);
    }

    /// Reads the next answer line, checked against the schema.
    pub fn next(&mut self) -> Value {
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "the reader closed stdout");
        assert!(
            line.ends_with('\n'),
            "an answer is one whole line: {line:?}"
        );
        let value: Value = serde_json::from_str(&line).expect("each answer is JSON");
        schema_check(&value);
        assert_matches("answer", &value);
        value
    }

    /// One request and its answer, and how long the answer took.
    pub fn timed(&mut self, request: &Value) -> (Value, Duration) {
        let begun = Instant::now();
        self.send(request);
        let answer = self.next();
        (answer, begun.elapsed())
    }

    pub fn ask(&mut self, request: &Value) -> Value {
        self.timed(request).0
    }

    /// Closes stdin and waits: the exit status and everything the reader wrote after.
    pub fn finish(mut self) -> (std::process::ExitStatus, String, String) {
        drop(self.stdin.take());
        let mut rest = String::new();
        self.stdout.read_to_string(&mut rest).unwrap();
        let mut err = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut err)
            .unwrap();
        let status = self.child.wait().unwrap();
        (status, rest, err)
    }
}

/// The run's folders on the runner, which the reader never sees.
pub fn context() -> Value {
    json!({
        "run_root": "/home/runner/work/roombook",
        "cwd": "/home/runner/work/roombook",
        "scratch_root": "/home/runner/scratch",
        "home_dir": "/home/runner"
    })
}

pub fn read(id: &str, command: &str) -> Value {
    json!({"op": "read", "id": id, "tool": "Bash", "command": command, "context": context()})
}

pub fn judge_prompt(id: &str, command: &str, dial: u8) -> Value {
    json!({"op": "judge_prompt", "id": id, "tool": "Bash", "command": command, "context": context(), "dial": dial})
}

pub fn judge_reply(id: &str, command: &str, dial: u8, reply: &str) -> Value {
    json!({"op": "judge_reply", "id": id, "tool": "Bash", "command": command, "context": context(), "dial": dial, "reply": reply})
}

/// One action the model names: `(id, paths, hosts)`.
pub type Named<'a> = (&'a str, &'a [&'a str], &'a [&'a str]);

/// The model's action list: per part, its actions.
pub fn list(parts: &[&[Named<'_>]]) -> String {
    let parts = parts
        .iter()
        .enumerate()
        .map(|(i, actions)| {
            json!({
                "part": i + 1,
                "actions": actions.iter().map(|(a, p, h)| json!({"action": a, "paths": p, "hosts": h})).collect::<Vec<_>>()
            })
        })
        .collect::<Vec<_>>();
    json!({ "parts": parts }).to_string()
}

/// Every string anywhere in `value`.
pub fn strings(value: &Value) -> Vec<String> {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) => out.push(s.clone()),
            Value::Array(items) => items.iter().for_each(|x| walk(x, out)),
            Value::Object(map) => map.iter().for_each(|(k, x)| {
                out.push(k.clone());
                walk(x, out);
            }),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(value, &mut out);
    out
}

/// Asserts no string in `answer` (its echoed `id` aside) holds a path, URL or host shape, or
/// any of the `withheld` words from the request. A failure names the word by its position in
/// `withheld` only, never by its text.
pub fn assert_names_only(answer: &Value, withheld: &[&str]) {
    let mut answer = answer.clone();
    if let Some(map) = answer.as_object_mut() {
        map.remove("id");
    }
    for s in strings(&answer) {
        assert!(
            !s.contains('/') && !s.contains("://") && !s.contains('@'),
            "an answer string looks like a path or host"
        );
        if let Some(n) = withheld.iter().position(|w| s.contains(w)) {
            panic!("withheld word #{n} is repeated in the answer");
        }
    }
}
