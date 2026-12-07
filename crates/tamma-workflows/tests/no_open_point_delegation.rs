//! No brief or prompt Desktop owns tells an agent to decide an open requirement point: only
//! the person settles one (see `tamma_workflows::open_points`). Role prompts come from
//! Tamma-owned runtime config and are not in this repository.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

/// Words that hand an open point to an agent.
const DELEGATING: &[&str] = &[
    "decide each one",
    "decide each open",
    "decide each of",
    "decide the open",
    "decide them yourself",
    "decide it yourself",
    "decide on your own",
    "use your best judgement",
    "use your best judgment",
    "your best guess",
    "make a reasonable assumption",
    "assume a reasonable",
    "pick a sensible default",
    "choose a sensible default",
    "settle the open points yourself",
    "resolve the open points yourself",
    "fill in the open points",
];

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn desktop_owned_briefs_and_prompts_never_hand_an_open_point_to_an_agent() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    // The Tamma AI step executor adds Desktop's own text to each step's brief.
    files.push(root.join("../tammad/src/brain_exec.rs"));
    assert!(files.len() > 20);
    let mut found = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap().to_lowercase();
        for phrase in DELEGATING {
            if text.contains(phrase) {
                found.push(format!("{}: {phrase}", file.display()));
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn the_requirements_writer_keeps_unsettled_points_open() {
    use tamma_workflows::requirements::stages::{prompt, StageInputs};
    let inp = StageInputs {
        request: "Export invoices".into(),
        seeds: vec!["Which time zone do the dates use?".into()],
        assumed: true,
        assumption_reason: Some("round_cap".into()),
        ..Default::default()
    };
    let p = prompt(tamma_workflows::requirements::policy::WRITE, None, &inp);
    assert!(
        p.contains("Do not settle them: list each under openPoints"),
        "{p}"
    );
    assert!(!p.contains("state the reading you take"), "{p}");
    assert!(!p.contains("state every assumption"), "{p}");
}
