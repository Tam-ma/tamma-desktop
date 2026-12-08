//! Tamma's own git runs are act events: every command the runner starts records
//! `ACT.PROCESS.STARTED` with the subcommand's action id, and never its arguments.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use tamma_core::act_events as act;
use tamma_core::act_own;
use tamma_git::Git;

#[test]
fn a_checkpoint_commit_by_tamma_is_recorded_as_git_commit_without_its_message() {
    let _l = act_own::test_lock();
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let git = Git::system().unwrap();
    let (_sink, seen) = act_own::collect();
    git.cmd(&root)
        .args(["init", "-q", "-b", "main"])
        .run()
        .unwrap();
    std::fs::write(root.join("a.txt"), "the file's secret contents\n").unwrap();
    git.cmd(&root).args(["add", "a.txt"]).run().unwrap();
    git.cmd(&root)
        .args(["commit", "-q", "-m", "a confidential message"])
        .checkpoint_identity()
        .run()
        .unwrap();
    git.cmd(&root)
        .args(["status", "--porcelain"])
        .run()
        .unwrap();
    act_own::flush();
    let seen = seen.lock().unwrap();
    let acts: Vec<(&str, &str)> = seen
        .iter()
        .filter(|e| e.event_type == act::PROCESS_STARTED)
        .map(|e| {
            (
                e.payload["subcommand"].as_str().unwrap_or(""),
                e.payload["actionId"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        acts,
        vec![
            ("init", "git.init"),
            ("add", "fs.write"),
            // The secret commit guard reads the staged names and patch before every commit.
            ("diff", "git.read"),
            ("diff", "git.read"),
            ("commit", "git.commit"),
            ("status", "git.read"),
        ]
    );
    for e in seen.iter() {
        let text = e.payload.to_string();
        assert!(act::content_keys(&e.payload).is_empty(), "{text}");
        let full = act::full(e.event_type, &e.payload);
        assert!(
            act::missing_fields(e.event_type, &full).is_empty(),
            "{text}"
        );
        for leaked in ["confidential", "secret", "a.txt", "--porcelain"] {
            assert!(!text.contains(leaked), "{leaked} leaked: {text}");
        }
        assert_eq!(full["decidedBy"], "tamma");
        if e.event_type == act::PROCESS_STARTED {
            assert_eq!(e.payload["program"], "git");
        }
    }
}
