//! Every place in production code that acts on the world (spawns a process, writes the file
//! system, opens a network connection, or writes durable state) is in
//! `docs/spec/act-sites.v1.json`, which `docs/spec/ACT-SITES.md` renders.
//!
//! A site counts as instrumented when the function it sits in records an event. A new site in a
//! function that records none fails this test until it records one, or until the baseline lists
//! it as a known gap (`ACT_SITES_BLESS=1 cargo test -p tamma-store --test act_sites`, then
//! `python3 scripts/act-sites-table.py`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod source_scan;

use std::collections::BTreeMap;

use regex::Regex;
use serde_json::{json, Value};

const BASELINE: &str = "docs/spec/act-sites.v1.json";

/// What each kind of site looks like in Rust.
const KINDS: &[(&str, &str)] = &[
    (
        "spawn",
        r"\bCommand::new\(|CommandBuilder::(new|from_argv)\(|\.spawn_command\(",
    ),
    (
        "fs_write",
        r"fs::(write|create_dir|create_dir_all|remove_file|remove_dir|remove_dir_all|rename|copy|hard_link|set_permissions)\(|File::create|OpenOptions::new|\bsymlink(_file|_dir)?\(|write_atomic\(|atomic_write\(",
    ),
    (
        "network",
        r"reqwest::|TcpStream::connect|TcpListener::bind|UnixListener::bind|UnixStream::connect|connect_async|ureq::|ServerOptions::new|ClientOptions::new",
    ),
    (
        "durable_state",
        r"Connection::open|execute_batch\(|\.execute\(",
    ),
];

/// Signs that a function records an event.
const EMITS: &str = r#"NewEvent::|EventType::parse|act_emit|act_fact|act_events::|act_own::|ProviderEvent::|"[A-Z][A-Z_]+\.[A-Z][A-Z_]+\.[A-Z][A-Z_]+""#;

/// The recording helpers: every act they perform is recorded inside them, so production code
/// calls them instead of the raw API. Their own raw sites are the ones they wrap.
/// `tamma_core::process::Cmd` is `std::process::Command` that records `ACT.PROCESS.STARTED` on
/// every run; the git runner builds on it, so `Git::cmd(…)` calls are not sites.
const HELPERS: &[&str] = &["crates/tamma-core/src/process.rs"];
const HELPER: &str = "(recording helper)";
const EVENT_TYPE: &str = r#""([A-Z][A-Z_]+\.[A-Z][A-Z_]+\.[A-Z][A-Z_]+)""#;

#[derive(Debug, Default)]
struct Site {
    count: u64,
    events: Vec<String>,
}

type Sites = BTreeMap<(String, String, String), Site>;

/// (file, function, kind) → site.
fn scan() -> Sites {
    let root = source_scan::repo_root();
    let mut files = Vec::new();
    for dir in source_scan::ROOTS {
        source_scan::production_sources(&root.join(dir), &mut files);
    }
    let mut sites = BTreeMap::new();
    for file in files
        .iter()
        .filter(|f| f.extension().is_some_and(|e| e == "rs"))
    {
        let rel = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(file).unwrap_or_default();
        scan_file(&rel, &text, &mut sites);
    }
    sites
}

/// Adds the sites of one source file.
fn scan_file(rel: &str, text: &str, sites: &mut Sites) {
    let kinds: Vec<(&str, Regex)> = KINDS
        .iter()
        .map(|(k, re)| (*k, Regex::new(re).unwrap()))
        .collect();
    let emits = Regex::new(EMITS).unwrap();
    let event_type = Regex::new(EVENT_TYPE).unwrap();
    let fn_re = Regex::new(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)").unwrap();
    let helper = HELPERS.contains(&rel);
    let lines = source_scan::production_lines(text);
    for func in functions(&lines, &fn_re) {
        let body = &lines[func.start..=func.end];
        let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
        for line in body.iter().filter(|l| !l.trim_start().starts_with("//")) {
            for (kind, re) in &kinds {
                let n = re.find_iter(line).count() as u64;
                if n > 0 {
                    *counts.entry(kind).or_default() += n;
                }
            }
        }
        if counts.is_empty() {
            continue;
        }
        let joined = body.join("\n");
        let mut events: Vec<String> = event_type
            .captures_iter(&joined)
            .map(|c| c[1].to_owned())
            .collect();
        if events.is_empty() && emits.is_match(&joined) {
            events.push("(event via helper)".to_owned());
        }
        if events.is_empty() && helper {
            events.push(HELPER.to_owned());
        }
        events.sort();
        events.dedup();
        for (kind, count) in counts {
            let site: &mut Site = sites
                .entry((rel.to_owned(), func.name.clone(), kind.to_owned()))
                .or_default();
            site.count += count;
            site.events.clone_from(&events);
        }
    }
}

/// The sites that record no event and that the baseline doesn't list (the test's failures).
fn unlisted_gaps(sites: &Sites, known: &BTreeMap<(String, String, String), u64>) -> Vec<String> {
    sites
        .iter()
        .filter(|(_, s)| s.events.is_empty())
        .filter(|(key, s)| known.get(*key).copied().unwrap_or(0) < s.count)
        .map(|((file, function, kind), s)| format!("{file} {function}: {} {kind}", s.count))
        .collect()
}

struct Func {
    name: String,
    start: usize,
    end: usize,
}

/// Each innermost function's own lines; lines outside any function belong to `<module>`.
/// A nested function's lines count toward the nested function, not the outer one.
fn functions(lines: &[String], fn_re: &Regex) -> Vec<Func> {
    // Stack of (name, depth before the fn, start line, opened).
    let mut stack: Vec<(String, i64, usize, bool)> = Vec::new();
    let mut owner: Vec<Option<String>> = vec![None; lines.len()];
    let mut depth: i64 = 0;
    let mut lexer = source_scan::Lexer::default();
    for (i, line) in lines.iter().enumerate() {
        let code = line.trim_start();
        if lexer.is_code() && !code.starts_with("//") {
            if let Some(c) = fn_re.captures(line) {
                stack.push((c[1].to_owned(), depth, i, false));
            }
        }
        owner[i] = stack.last().map(|f| f.0.clone());
        let delta = lexer.braces(line);
        depth += delta;
        if let Some(top) = stack.last_mut() {
            if depth > top.1 {
                top.3 = true;
            }
        }
        while let Some(top) = stack.last() {
            let ended_decl = !top.3 && code.ends_with(';');
            if (top.3 && depth <= top.1) || ended_decl {
                stack.pop();
            } else {
                break;
            }
        }
    }
    // Each run of consecutive lines with the same owner is one slice of that function.
    let mut out: Vec<Func> = Vec::new();
    for (i, o) in owner.into_iter().enumerate() {
        let name = o.unwrap_or_else(|| "<module>".to_owned());
        match out.last_mut() {
            Some(f) if f.name == name && f.end + 1 == i => f.end = i,
            _ => out.push(Func {
                name,
                start: i,
                end: i,
            }),
        }
    }
    out
}

fn to_json(sites: &Sites) -> Value {
    let rows: Vec<Value> = sites
        .iter()
        .map(|((file, function, kind), s)| {
            json!({"file": file, "function": function, "kind": kind, "count": s.count, "events": s.events})
        })
        .collect();
    json!({"version": 1, "sites": rows})
}

#[test]
fn every_site_that_acts_records_an_event_or_is_a_listed_gap() {
    let sites = scan();
    assert!(
        sites
            .keys()
            .any(|(f, _, k)| f == HELPERS[0] && k == "spawn"),
        "the scan finds the spawn the recording helper wraps"
    );
    let path = source_scan::repo_root().join(BASELINE);
    if std::env::var_os("ACT_SITES_BLESS").is_some() {
        let text = serde_json::to_string_pretty(&to_json(&sites)).unwrap() + "\n";
        std::fs::write(&path, text).unwrap();
        return;
    }
    let baseline: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let known: BTreeMap<(String, String, String), u64> = baseline["sites"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let s = |k: &str| r[k].as_str().unwrap().to_owned();
            (
                (s("file"), s("function"), s("kind")),
                r["count"].as_u64().unwrap(),
            )
        })
        .collect();
    let new = unlisted_gaps(&sites, &known);
    assert!(
        new.is_empty(),
        "new {} site(s) that record no event. Record an ACT event (docs/spec/ACT-EVENTS.md) in \
         the same function, or list the gap with ACT_SITES_BLESS=1:\n{}",
        new.len(),
        new.join("\n")
    );
}

#[test]
fn the_scan_attributes_sites_to_their_function() {
    let lines: Vec<String> = [
        "fn outer() {",
        "    std::fs::write(a, b);",
        "    fn inner() {",
        "        Command::new(\"git\");",
        "    }",
        "    let s = \"}\"; let c = '\\''; let r = r#\"{\"#;",
        "    std::fs::remove_file(c);",
        "}",
        "#[cfg(test)]",
        "mod tests {",
        "    fn t() { std::fs::write(x, y); }",
        "}",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let lines = source_scan::production_lines(&lines.join("\n"));
    let fn_re = Regex::new(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)").unwrap();
    let funcs = functions(&lines, &fn_re);
    let span = |name: &str| -> Vec<(usize, usize)> {
        funcs
            .iter()
            .filter(|f| f.name == name)
            .map(|f| (f.start, f.end))
            .collect()
    };
    assert_eq!(span("inner"), vec![(2, 4)]);
    assert_eq!(span("outer"), vec![(0, 1), (5, 7)]);
    assert!(span("t").is_empty(), "test code is not production code");
}

#[test]
fn a_new_uninstrumented_spawn_fails_and_a_recorded_one_passes() {
    let source = [
        "fn starts_a_tool() {",
        "    let out = std::process::Command::new(\"rg\").output();",
        "}",
        "fn starts_it_recorded() {",
        "    let out = tamma_core::process::Cmd::new(\"rg\").output();",
        "}",
        "fn runs_git(git: &Git) {",
        "    git.cmd(dir).args([\"status\"]).run();",
        "}",
        "fn records_by_hand() {",
        "    let child = pty.spawn_command(builder);",
        "    tamma_core::act_own::record(act);",
        "}",
    ]
    .join("\n");
    let mut sites = Sites::new();
    scan_file("crates/x/src/lib.rs", &source, &mut sites);
    assert_eq!(
        unlisted_gaps(&sites, &BTreeMap::new()),
        vec!["crates/x/src/lib.rs starts_a_tool: 1 spawn".to_owned()],
        "only the raw spawn is a gap: Cmd and the git runner record every run"
    );
    // The recording helper's own raw site is the one it wraps.
    let mut helper = Sites::new();
    scan_file(
        HELPERS[0],
        "pub fn new(p: &str) -> Cmd {\n    Cmd { inner: Command::new(p) }\n}",
        &mut helper,
    );
    assert!(unlisted_gaps(&helper, &BTreeMap::new()).is_empty());
}
