//! Where Tamma looked for a provider's program, and what it found there: written to the log
//! only, never shown in the app. The daemon and the desktop write the same entry
//! (`provider lookup`), once for each change of what a check found, so a check repeated each
//! time Settings opens doesn't fill the log with the same lines.
//!
//! An entry holds the driver, the outcome, and each place tried (the program's name or the
//! path the person chose, the folder or file, and what was there). Nothing else from the
//! environment: no variable's value, no account, nothing read from a file.

use std::collections::hash_map::DefaultHasher;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;

use serde::Serialize;
use serde_json::{json, Value};

/// The entry's message, which the log is searched by.
pub const MESSAGE: &str = "provider lookup";

/// One place a program was looked for during a check, and what was there.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct LookupStep {
    /// The program's name, or the path the person chose.
    pub program: String,
    /// The folder looked in, or the file found.
    pub path: String,
    /// `found`, `not found`, `folder missing`, `skipped: …` (why), or why a file found there
    /// isn't usable.
    pub result: String,
}

/// Most checks remembered by [`first_or_changed`] (drivers and accounts): past this, all are
/// forgotten and the next check of each is logged again.
const REMEMBERED: usize = 256;

/// What [`first_or_changed`] tells checks apart by: the driver, what sets one account apart
/// (`account`: its own folder, a program set by hand), and the folders searched and the home
/// folder (`PATH`, `HOME`, `USERPROFILE` in `env`). A digest, not the values, which are never
/// logged. Two accounts, or the check of a tool and of an account, are then never mistaken
/// for one check whose result keeps changing.
pub fn check_key(driver: &str, account: &[&str], env: &[(String, String)]) -> String {
    let mut hasher = DefaultHasher::new();
    account.hash(&mut hasher);
    for name in ["PATH", "HOME", "USERPROFILE"] {
        env.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .hash(&mut hasher);
    }
    format!("{driver}|{:016x}", hasher.finish())
}

/// Whether this check of `key` ([`check_key`]) found something other than the last one logged
/// for it, remembering it when so. The first check of each is logged.
pub fn first_or_changed(key: &str, outcome: &str, steps: &[LookupStep]) -> bool {
    static LAST: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());
    changed_in(&LAST, key, outcome, steps)
}

fn changed_in(
    last: &Mutex<BTreeMap<String, u64>>,
    key: &str,
    outcome: &str,
    steps: &[LookupStep],
) -> bool {
    let mut hasher = DefaultHasher::new();
    (outcome, steps).hash(&mut hasher);
    let digest = hasher.finish();
    let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
    if last.get(key) == Some(&digest) {
        return false;
    }
    if last.len() >= REMEMBERED && !last.contains_key(key) {
        last.clear();
    }
    last.insert(key.to_owned(), digest);
    true
}

/// The places tried, as the `tried` field holds them: a JSON array of [`LookupStep`]s.
pub fn tried(steps: &[LookupStep]) -> Value {
    serde_json::to_value(steps).unwrap_or(Value::Array(Vec::new()))
}

/// A whole entry in the shape of the daemon's JSON log lines, for a process that writes its
/// log itself (the desktop): `WARN` unless the program was found and its version read.
pub fn entry(target: &str, driver: &str, outcome: &str, ok: bool, steps: &[LookupStep]) -> Value {
    json!({
        "timestamp": crate::now_rfc3339(),
        "level": if ok { "INFO" } else { "WARN" },
        "fields": {
            "message": MESSAGE,
            "driver": driver,
            "outcome": outcome,
            "tried": tried(steps),
        },
        "target": target,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(path: &str, result: &str) -> LookupStep {
        LookupStep {
            program: "claude".into(),
            path: path.into(),
            result: result.into(),
        }
    }

    #[test]
    fn a_check_is_logged_first_and_again_only_when_what_it_found_changes() {
        let last = Mutex::new(BTreeMap::new());
        let missing = [step("/usr/bin", "not found")];
        let found = [step("/usr/bin/claude", "found")];
        assert!(changed_in(&last, "claudeAgent", "not found", &missing));
        assert!(!changed_in(&last, "claudeAgent", "not found", &missing));
        // Another driver or account is its own.
        assert!(changed_in(&last, "codex", "not found", &missing));
        assert!(changed_in(
            &last,
            "claudeAgent",
            "found; version 2.1.0",
            &found
        ));
        assert!(!changed_in(
            &last,
            "claudeAgent",
            "found; version 2.1.0",
            &found
        ));
        // The same places with another outcome (a new version) is a change.
        assert!(changed_in(
            &last,
            "claudeAgent",
            "found; version 2.2.0",
            &found
        ));
    }

    #[test]
    fn checks_in_other_environments_or_accounts_are_told_apart() {
        let env = |path: &str| {
            vec![
                ("PATH".to_owned(), path.to_owned()),
                ("HOME".to_owned(), "/h".to_owned()),
            ]
        };
        let a = check_key("claudeAgent", &[], &env("/usr/bin"));
        assert_eq!(a, check_key("claudeAgent", &[], &env("/usr/bin")));
        assert_ne!(a, check_key("claudeAgent", &[], &env("/opt/bin")));
        assert_ne!(
            a,
            check_key("claudeAgent", &["/h/.claude-work"], &env("/usr/bin"))
        );
        assert_ne!(a, check_key("codex", &[], &env("/usr/bin")));
        assert!(a.starts_with("claudeAgent|"));
        assert!(!a.contains("/usr/bin"));
    }

    #[test]
    fn past_the_limit_every_check_is_logged_again() {
        let last = Mutex::new(BTreeMap::new());
        let steps = [step("/usr/bin", "not found")];
        for i in 0..REMEMBERED {
            assert!(changed_in(&last, &format!("k{i}"), "not found", &steps));
        }
        assert!(changed_in(&last, "one more", "not found", &steps));
        assert_eq!(last.lock().unwrap().len(), 1);
        assert!(changed_in(&last, "k0", "not found", &steps));
    }

    #[test]
    fn the_entry_holds_the_places_tried_as_an_array() {
        let e = entry(
            "tamma_desktop",
            "claudeAgent",
            "not found",
            false,
            &[step("/usr/bin", "not found")],
        );
        assert_eq!(e["level"], "WARN");
        assert_eq!(e["fields"]["message"], MESSAGE);
        assert_eq!(e["fields"]["driver"], "claudeAgent");
        assert_eq!(e["fields"]["tried"][0]["path"], "/usr/bin");
        assert_eq!(e["fields"]["tried"][0]["result"], "not found");
        assert_eq!(e["fields"]["tried"][0]["program"], "claude");
    }
}
