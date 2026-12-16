//! Every place in production code that acts on the world (spawns a process, writes the file
//! system, opens a network connection, or writes durable state) is in
//! `docs/spec/act-sites.v1.json`, which `docs/spec/ACT-SITES.md` renders.
//!
//! The baseline lists each site (its file, function, kind and line text) and whether it is
//! instrumented: whether the function it sits in makes a real emit call. A real emit call builds
//! an event ([`EMIT_CALLS`]) or calls, by name, a production function that does, through any
//! number of helpers. Naming an event type in a string, or importing `act_events`, is not one.
//!
//! Fails when a site records no event and the baseline does not list it as a gap: a new site, an
//! extra copy of a listed one, or an instrumented site whose function lost its event. To list a
//! gap: `ACT_SITES_BLESS=1 cargo test -p tamma-store --test act_sites`, then
//! `python3 scripts/act-sites-table.py`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod source_scan;

use std::collections::{BTreeMap, BTreeSet};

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

/// An `OpenOptions` builder, which writes only in a mode set by [`WRITE_MODE`].
const OPEN_OPTIONS: &str = r"OpenOptions::new";

/// A write mode on an `OpenOptions` builder: `write`, `append`, `create`, `create_new` or
/// `truncate` with any argument but a literal `false`.
const WRITE_MODE: &str = r"\.(write|append|create|create_new|truncate)\s*\(\s*(?:[^f\s)]|f[^a]|$)";

/// Calls that build an event: the store's own types, the act recorder, and a row in a crate's
/// event outbox (drained into the store in the same order).
const EMIT_CALLS: &str = r"(?i:\binsert\s+into\s+(event_)?outbox\s*\()|\bNewEvent::new\s*\(|\bNewEvent\s*\{|\bProviderEvent::new\s*\(|\bProviderEvent\s*\{|\bAppendRequest::[a-z_]+\s*\(|\bAppendRequest\s*\{|\bact_emit\s*\(|\bact_fact\s*\(|\bact_own::record\s*\(";

/// The recording helpers: every act they perform is recorded inside them, so production code
/// calls them instead of the raw API, and a call to one is not a site. Their own raw sites are
/// the ones they wrap. `tamma_core::process::Cmd` is std's `Command` recording
/// `ACT.PROCESS.STARTED` on every run; the git runner (`Git::cmd`) builds on it.
const HELPERS: &[&str] = &["crates/tamma-core/src/process.rs"];
const HELPER: &str = "(recording helper)";

/// A type or impl declaration, which names the event types without building one.
const DECLARATION: &str = r"^\s*(pub(\([a-z]+\))?\s+)?(struct|enum|impl|type)\b";

/// Names too common to resolve by name alone: a helper with one of them does not make every
/// call of that name an emit call.
const GENERIC_NAMES: &[&str] = &[
    "append",
    "apply",
    "as_str",
    "build",
    "call",
    "clear",
    "clone",
    "close",
    "collect",
    "commit",
    "contains",
    "default",
    "delete",
    "drop",
    "entry",
    "execute",
    "extend",
    "filter",
    "finish",
    "flush",
    "fmt",
    "from",
    "get",
    "handle",
    "insert",
    "into",
    "iter",
    "join",
    "kill",
    "len",
    "lock",
    "main",
    "map",
    "new",
    "next",
    "open",
    "parse",
    "process",
    "push",
    "read",
    "register",
    "remove",
    "replace",
    "run",
    "send",
    "set",
    "spawn",
    "start",
    "stop",
    "submit",
    "take",
    "to_string",
    "update",
    "wait",
    "with",
    "write",
    "write_all",
];

/// A function's own name and every name it calls.
const FN_NAME: &str = r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)";
const CALLED: &str = r"\b([a-z_][a-z0-9_]*)\s*(?:::<[^>]*>)?\s*\(";
const EVENT_TYPE: &str = r#""([A-Z][A-Z_]+\.[A-Z][A-Z_]+\.[A-Z][A-Z_]+)""#;

/// (file, function, kind, site line).
type Key = (String, String, String, String);

#[derive(Debug, Default, Clone, PartialEq)]
struct Site {
    count: u64,
    /// Empty when the function makes no emit call; otherwise the event types it names, or
    /// `(event via helper)`.
    events: Vec<String>,
}

/// The repository's production Rust files: `(path, text)`.
fn repo_files() -> Vec<(String, String)> {
    let root = source_scan::repo_root();
    let mut files = Vec::new();
    for dir in source_scan::ROOTS {
        source_scan::production_sources(&root.join(dir), &mut files);
    }
    files
        .iter()
        .filter(|f| f.extension().is_some_and(|e| e == "rs"))
        .map(|f| {
            let rel = f
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            (rel, std::fs::read_to_string(f).unwrap_or_default())
        })
        .collect()
}

/// One function's production lines, across every slice of it.
struct Body {
    file: String,
    name: String,
    lines: Vec<String>,
    /// The same lines with strings and comments blanked: where calls are looked for, so SQL such
    /// as `CREATE TABLE x (` is not a call of `x`.
    code: Vec<String>,
}

/// Every site in `files`.
fn scan(files: &[(String, String)]) -> BTreeMap<Key, Site> {
    let fn_re = Regex::new(FN_NAME).unwrap();
    let mut bodies: BTreeMap<(String, String), Body> = BTreeMap::new();
    for (path, text) in files {
        let lines = source_scan::production_lines(text);
        let mut lexer = source_scan::Lexer::default();
        let code: Vec<String> = lines.iter().map(|l| lexer.code(l)).collect();
        for func in functions(&lines, &fn_re) {
            let body = bodies
                .entry((path.clone(), func.name.clone()))
                .or_insert_with(|| Body {
                    file: path.clone(),
                    name: func.name.clone(),
                    lines: Vec::new(),
                    code: Vec::new(),
                });
            let span = func.start..=func.end;
            for (line, code) in lines[span.clone()].iter().zip(&code[span]) {
                if !line.trim_start().starts_with("//") {
                    body.lines.push(line.clone());
                    body.code.push(code.clone());
                }
            }
        }
    }
    let emitting = emitting(&bodies);
    let kinds: Vec<(&str, Regex)> = KINDS
        .iter()
        .map(|(k, re)| (*k, Regex::new(re).unwrap()))
        .collect();
    let event_type = Regex::new(EVENT_TYPE).unwrap();
    let (open_options, write_mode) = (
        Regex::new(OPEN_OPTIONS).unwrap(),
        Regex::new(WRITE_MODE).unwrap(),
    );
    let opened = Regex::new(r"\.open\s*\(").unwrap();
    let space = Regex::new(r"\s+").unwrap();
    let mut sites: BTreeMap<Key, Site> = BTreeMap::new();
    for (key, body) in &bodies {
        let events = if HELPERS.contains(&body.file.as_str()) {
            vec![HELPER.to_owned()]
        } else if emitting.contains(key) {
            let joined = body.lines.join("\n");
            let mut named: Vec<String> = event_type
                .captures_iter(&joined)
                .map(|c| c[1].to_owned())
                .collect();
            if named.is_empty() {
                named.push("(event via helper)".to_owned());
            }
            named.sort();
            named.dedup();
            named
        } else {
            Vec::new()
        };
        // An `OpenOptions` the function opens itself, in no write mode, only reads. One that
        // leaves the function unopened may be given a mode elsewhere, so it still counts.
        let read_only = body.code.iter().any(|l| opened.is_match(l))
            && !body.code.iter().any(|l| write_mode.is_match(l));
        for line in &body.lines {
            for (kind, re) in &kinds {
                let mut n = re.find_iter(line).count() as u64;
                if *kind == "fs_write" && read_only {
                    n -= open_options.find_iter(line).count() as u64;
                }
                if n == 0 {
                    continue;
                }
                let text: String = space
                    .replace_all(line.trim(), " ")
                    .chars()
                    .take(160)
                    .collect();
                let site = sites
                    .entry((
                        body.file.clone(),
                        body.name.clone(),
                        (*kind).to_owned(),
                        text,
                    ))
                    .or_default();
                site.count += n;
                site.events.clone_from(&events);
            }
        }
    }
    sites
}

/// The crate a file belongs to: its path up to `/src/`.
fn crate_of(file: &str) -> &str {
    file.find("/src/").map_or(file, |i| &file[..i])
}

/// The functions that make a real emit call: those that build an event, then, until nothing
/// changes, those that call one of them (`helper(`, `x.helper(`, `events::helper(`). A helper is
/// resolved by name only within its own crate, only when no other function in that crate has the
/// name, and never by a name common enough to be some other type's method ([`GENERIC_NAMES`]).
fn emitting(bodies: &BTreeMap<(String, String), Body>) -> BTreeSet<(String, String)> {
    let emit = Regex::new(EMIT_CALLS).unwrap();
    let declaration = Regex::new(DECLARATION).unwrap();
    let called = Regex::new(CALLED).unwrap();
    let mut defined: BTreeMap<(&str, &str), u32> = BTreeMap::new();
    for (file, name) in bodies.keys() {
        *defined.entry((crate_of(file), name.as_str())).or_default() += 1;
    }
    let mut out: BTreeSet<(String, String)> = bodies
        .iter()
        .filter(|(_, b)| {
            b.lines
                .iter()
                .any(|l| !declaration.is_match(l) && emit.is_match(l))
        })
        .map(|(k, _)| k.clone())
        .collect();
    let calls: BTreeMap<&(String, String), BTreeSet<String>> = bodies
        .iter()
        .map(|(k, b)| {
            let names = b
                .code
                .iter()
                .flat_map(|l| called.captures_iter(l).map(|c| c[1].to_owned()))
                .filter(|n| *n != b.name)
                .collect();
            (k, names)
        })
        .collect();
    loop {
        let helpers: BTreeSet<(&str, &str)> = out
            .iter()
            .map(|(file, name)| (crate_of(file), name.as_str()))
            .filter(|(krate, n)| {
                *n != "<module>" && !GENERIC_NAMES.contains(n) && defined[&(*krate, *n)] == 1
            })
            .collect();
        let more: Vec<(String, String)> = calls
            .iter()
            .filter(|(k, _)| !out.contains(**k))
            .filter(|(k, names)| {
                let krate = crate_of(&k.0);
                names.iter().any(|n| helpers.contains(&(krate, n.as_str())))
            })
            .map(|(k, _)| (*k).clone())
            .collect();
        if more.is_empty() {
            return out;
        }
        out.extend(more);
    }
}

/// Why each site fails against the baseline: `known` maps a site to its listed count and whether
/// it was instrumented. A site with no event may appear only as often as the baseline lists it as
/// a gap; an instrumented baseline site allows no gap at all.
fn failures(sites: &BTreeMap<Key, Site>, known: &BTreeMap<Key, (u64, bool)>) -> Vec<String> {
    sites
        .iter()
        .filter(|(_, s)| s.events.is_empty())
        .filter_map(|(key, s)| {
            let (file, function, kind, line) = key;
            match known.get(key) {
                Some((_, true)) => Some(format!(
                    "{file} {function}: {kind} `{line}` lost its event (the baseline has it instrumented)"
                )),
                Some((listed, false)) if *listed >= s.count => None,
                Some((listed, false)) => Some(format!(
                    "{file} {function}: {kind} `{line}` appears {} time(s), {listed} listed",
                    s.count
                )),
                None => Some(format!("{file} {function}: new {kind} `{line}`")),
            }
        })
        .collect()
}

fn read_baseline(value: &Value) -> BTreeMap<Key, (u64, bool)> {
    value["sites"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let s = |k: &str| r[k].as_str().unwrap().to_owned();
            let instrumented = !r["events"].as_array().unwrap().is_empty();
            (
                (s("file"), s("function"), s("kind"), s("site")),
                (r["count"].as_u64().unwrap(), instrumented),
            )
        })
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

fn to_json(sites: &BTreeMap<Key, Site>) -> Value {
    let rows: Vec<Value> = sites
        .iter()
        .map(|((file, function, kind, site), s)| {
            json!({"file": file, "function": function, "kind": kind, "site": site,
                   "count": s.count, "events": s.events})
        })
        .collect();
    json!({"version": 2, "sites": rows})
}

#[test]
fn every_site_that_acts_records_an_event_or_is_a_listed_gap() {
    let sites = scan(&repo_files());
    assert!(
        sites
            .keys()
            .any(|(f, _, k, _)| f == HELPERS[0] && k == "spawn"),
        "the scan finds the spawn the recording helper wraps"
    );
    let path = source_scan::repo_root().join(BASELINE);
    if std::env::var_os("ACT_SITES_BLESS").is_some() {
        let text = serde_json::to_string_pretty(&to_json(&sites)).unwrap() + "\n";
        std::fs::write(&path, text).unwrap();
        return;
    }
    let baseline: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let found = failures(&sites, &read_baseline(&baseline));
    assert!(
        found.is_empty(),
        "{} site(s) that record no event. Record an ACT event (docs/spec/ACT-EVENTS.md) in the \
         same function, or list the gap with ACT_SITES_BLESS=1:\n{}",
        found.len(),
        found.join("\n")
    );
}

/// A synthetic file, scanned and checked against a baseline made from `before`.
fn check(before: &str, after: &str) -> Vec<String> {
    let file = |text: &str| vec![("crates/x/src/lib.rs".to_owned(), text.to_owned())];
    let baseline = to_json(&scan(&file(before)));
    failures(&scan(&file(after)), &read_baseline(&baseline))
}

#[test]
fn an_instrumented_site_that_loses_its_event_fails() {
    let before = "fn run_git() {\n    Command::new(\"git\");\n    act_emit(&mut st, \"ACT.TOOL.STARTED\", p);\n}\n";
    assert!(check(before, before).is_empty());
    let lost = check(before, "fn run_git() {\n    Command::new(\"git\");\n}\n");
    assert_eq!(lost.len(), 1, "{lost:?}");
    assert!(lost[0].contains("lost its event"), "{lost:?}");

    // An event reached through helpers counts; cut the chain and it is lost.
    let helpers = "fn record(s: &S) { s.store.append(AppendRequest::events(vec![e])); }\n\
                   fn note_spawn(s: &S) { record(s); }\n\
                   fn run_git(s: &S) {\n    Command::new(\"git\");\n    note_spawn(s);\n}\n";
    assert!(check(helpers, helpers).is_empty());
    let cut = helpers.replace(
        "fn record(s: &S) { s.store.append(AppendRequest::events(vec![e])); }",
        "fn record(s: &S) {}",
    );
    let lost = check(helpers, &cut);
    assert_eq!(lost.len(), 1, "{lost:?}");

    // A helper's name in a string (SQL, a message) is not a call of it.
    let in_sql = helpers.replace(
        "    note_spawn(s);",
        "    db.execute(\"CREATE TABLE note_spawn (id)\");",
    );
    let found = check("", &in_sql);
    assert!(found.iter().any(|f| f.contains("new spawn")), "{found:?}");
}

#[test]
fn a_helper_named_like_a_common_method_does_not_credit_its_namesakes() {
    // An emitting helper called `write_all` (as the docs writer once was) must not make every
    // `file.write_all(..)` count as recorded.
    let text = "fn write_all(s: &S) { s.store.append(AppendRequest::events(vec![e])); }\n\
                fn save(p: &Path) {\n    let mut f = std::fs::File::create(p).unwrap();\n    f.write_all(b\"x\").unwrap();\n}\n";
    let found = check("", text);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("save: new fs_write"), "{found:?}");
}

#[test]
fn naming_an_event_is_not_recording_one() {
    for body in [
        "    if t == \"ACT.TOOL.STARTED\" { return; }",
        "    use tamma_core::act_events::TOOL_STARTED;",
        "    let _ = EventType::parse(\"ACT.TOOL.STARTED\");",
        "    emit(&app, \"ACT.TOOL.STARTED\");",
    ] {
        let text = format!("fn run_git() {{\n    Command::new(\"git\");\n{body}\n}}\n");
        let found = check("", &text);
        assert_eq!(found.len(), 1, "{body}: {found:?}");
        assert!(found[0].contains("new spawn"), "{found:?}");
    }
}

#[test]
fn an_open_options_that_only_reads_is_not_a_write() {
    let read = "fn meta(p: &Path) {\n    let mut o = std::fs::OpenOptions::new();\n    o.read(true);\n    o.custom_flags(NOFOLLOW);\n    let f = o.open(p);\n}\n";
    assert!(check("", read).is_empty(), "{:?}", check("", read));
    let off = "fn meta(p: &Path) {\n    OpenOptions::new().read(true).write(false).create( false ).open(p);\n}\n";
    assert!(check("", off).is_empty(), "{:?}", check("", off));
    for mode in [
        ".write(true)",
        ".append(true)",
        ".create(true)",
        ".create_new(true)",
        ".truncate(true)",
        ".write(wants_write)",
        ".create(\n        true)",
    ] {
        let text =
            format!("fn log(p: &Path) {{\n    OpenOptions::new().read(true){mode}.open(p);\n}}\n");
        let found = check("", &text);
        assert_eq!(found.len(), 1, "{mode}: {found:?}");
        assert!(found[0].contains("new fs_write"), "{found:?}");
    }
    // A builder handed out unopened may get a write mode elsewhere.
    let escapes = "fn options() -> OpenOptions {\n    let mut o = OpenOptions::new();\n    o.read(true);\n    o\n}\n";
    assert_eq!(check("", escapes).len(), 1);
    // Another write in the same function is still one.
    let both = "fn meta(p: &Path) {\n    OpenOptions::new().read(true).open(p);\n    std::fs::write(p, b);\n}\n";
    assert_eq!(check("", both).len(), 1);
}

#[test]
fn listed_gaps_may_not_grow_or_be_copied() {
    let one = "fn f() {\n    std::fs::write(a, b);\n}\n";
    let two = "fn f() {\n    std::fs::write(a, b);\n    std::fs::write(a, b);\n}\n";
    assert!(check(one, one).is_empty());
    assert!(check(two, one).is_empty(), "a gap that shrinks passes");
    assert_eq!(check(one, two).len(), 1, "a copy of a listed gap fails");
    let other = "fn f() {\n    std::fs::write(a, b);\n    std::fs::remove_file(a);\n}\n";
    assert_eq!(
        check(one, other).len(),
        1,
        "a new site beside a listed one fails"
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
    let text = [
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
    let found = check("", &text);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("starts_a_tool: new spawn"),
        "only the raw spawn is a gap: Cmd and the git runner record every run: {found:?}"
    );
    // The recording helper's own raw site is the one it wraps.
    let helper = vec![(
        HELPERS[0].to_owned(),
        "pub fn new(p: &str) -> Cmd {\n    Cmd { inner: Command::new(p) }\n}\n".to_owned(),
    )];
    assert!(failures(&scan(&helper), &BTreeMap::new()).is_empty());
}

/// Every action id a call site names for its program runs (`Cmd::act_as`) is an id in the
/// shipped matrix: a typo would record an act no level or policy knows.
#[test]
fn every_act_as_id_is_in_the_shipped_matrix() {
    let root = source_scan::repo_root();
    let matrix =
        std::fs::read_to_string(root.join("crates/tamma-decide/src/matrix/action-matrix-v2.toml"))
            .unwrap();
    let act_as = Regex::new(r#"\.act_as\(\s*"([^"]+)"\s*\)"#).unwrap();
    let mut ids = BTreeSet::new();
    for (file, text) in repo_files() {
        for c in act_as.captures_iter(&text) {
            ids.insert((c[1].to_owned(), file.clone()));
        }
    }
    assert!(ids.len() >= 5, "the scan finds the act_as calls: {ids:?}");
    let unknown: Vec<_> = ids
        .iter()
        .filter(|(id, _)| !matrix.contains(&format!("id       = \"{id}\"")))
        .collect();
    assert!(unknown.is_empty(), "not action ids: {unknown:?}");
}

/// R7-4: a merge with main must not eat main's own text. The coverage table sits under its
/// "Every action id" heading, and the sentence that ends the paragraph above it (about a
/// terminal the person opens) ends with its closing words; both are main's, neither is the
/// Juice budget's.
#[test]
fn r7_the_coverage_doc_keeps_its_heading_and_the_end_of_its_paragraph() {
    let doc =
        std::fs::read_to_string(source_scan::repo_root().join("docs/spec/ACT-EVENTS-COVERAGE.md"))
            .unwrap();
    assert!(
        doc.contains("(plumbing, off the dial, so not in this table).\n\n## Every action id\n\n| action id |"),
        "the paragraph's last line and the table's heading are gone from docs/spec/ACT-EVENTS-COVERAGE.md"
    );
}
