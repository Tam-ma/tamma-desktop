//! The review probes write each test file as new: every line of it is added. Their diffs have
//! no hunk headers; this gives them one per file and reads each file at the landed commit as
//! its added lines.

use std::collections::BTreeMap;

use tamma_workflows::asked;

/// [`asked::unshown_exact`] over `diff`, whose test files are all new.
pub fn unshown_exact(given: &[(String, String)], diff: &str) -> Vec<(String, String)> {
    let mut with_hunks = String::new();
    let mut heads: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    let mut path = String::new();
    for l in diff.lines() {
        with_hunks.push_str(l);
        with_hunks.push('\n');
        if let Some(p) = l.strip_prefix("+++ ") {
            path = p.trim().trim_start_matches("b/").to_owned();
            with_hunks.push_str("@@ -0,0 +1 @@\n");
        } else if let Some(added) = l.strip_prefix('+') {
            heads.entry(path.clone()).or_default().push(added);
        }
    }
    let heads = heads
        .into_iter()
        .map(|(p, lines)| (p, lines.join("\n")))
        .collect();
    asked::unshown_exact(given, &with_hunks, &heads)
}
