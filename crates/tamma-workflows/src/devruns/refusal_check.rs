//! A refusal is verified before it stands (Tam-ma/tamma#875, steps 1 and 2).
//!
//! Before Tamma refuses a step for editing the red tests, the hashes' word is checked against
//! the files themselves: each guarded file's blob now, against red's snapshot of it (or, for a
//! file red's snapshot does not name, its blob before the run). When no file differs, the
//! refusal would be Tamma's fault (two file lists, one record older than the other): there is
//! none, the step goes on and spends no attempt, and the fault is recorded with names and
//! hashes only. When files differ, the refusal names each one, how it differs, and what settles
//! it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Secrets and local paths out, as the driver redacts what reaches the card.
fn redacted(text: &str) -> String {
    let t = tamma_core::redact::redact(text);
    tamma_core::redact::redact_local_paths(&t).into_owned()
}

/// How one guarded file differs from red's record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
    /// There now, missing from red's record (or not in it, and not as it was before the run).
    Added,
    /// In red's record, missing now.
    Removed,
    /// There in both, with other content.
    Changed,
}

impl FileChange {
    fn word(self) -> &'static str {
        match self {
            FileChange::Added => "added",
            FileChange::Removed => "removed",
            FileChange::Changed => "changed",
        }
    }
}

/// One guarded file that differs from red's record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDifference {
    pub path: String,
    pub change: FileChange,
}

/// What settles a refused edit of the red tests, as the refusal says it.
pub const SETTLE: &str = "To settle it, put those files back as red wrote them (Tamma restores red's copy before the next attempt), or, when an acceptance criterion needs the change, give `red_change_reason` naming it: the change then goes to review.";

/// The most files a refusal names one by one.
const NAMED: usize = 10;

/// The guarded files that differ from red's record, in `now`'s order.
///
/// `red` is red's snapshot (each file's blob; `None`: missing at red). `base` holds, for a file
/// red's snapshot does not name, its blob before the run (`None`: missing then); a file in
/// neither cannot be told, and counts as added when it is there now. `now` is every file to
/// compare (red's and the guarded ones) with its blob now.
pub fn differences(
    red: &[(String, Option<String>)],
    base: &BTreeMap<String, Option<String>>,
    now: &[(String, Option<String>)],
) -> Vec<FileDifference> {
    let red: BTreeMap<&str, Option<&str>> = red
        .iter()
        .map(|(p, o)| (p.as_str(), o.as_deref()))
        .collect();
    now.iter()
        .filter_map(|(path, blob)| {
            let expected = red
                .get(path.as_str())
                .copied()
                .or_else(|| base.get(path).map(Option::as_deref));
            let change = match (expected, blob.as_deref()) {
                (Some(Some(e)), Some(n)) if e == n => return None,
                (None | Some(None), None) => return None,
                (Some(None) | None, Some(_)) => FileChange::Added,
                (Some(Some(_)), None) => FileChange::Removed,
                (Some(Some(_)), Some(_)) => FileChange::Changed,
            };
            Some(FileDifference {
                path: path.clone(),
                change,
            })
        })
        .collect()
}

/// The files that differ, in words: "`a.test.js` changed, `b.test.js` added". Paths are
/// redacted and their backticks replaced (the text reaches the agent, the card and the run's
/// data); past [`NAMED`] files, the rest are counted.
pub fn describe(diffs: &[FileDifference]) -> String {
    let mut parts: Vec<String> = diffs
        .iter()
        .take(NAMED)
        .map(|d| {
            format!(
                "`{}` {}",
                redacted(&d.path).replace('`', "'"),
                d.change.word()
            )
        })
        .collect();
    if diffs.len() > NAMED {
        parts.push(format!("and {} more", diffs.len() - NAMED));
    }
    parts.join(", ")
}

/// The refusal's words for the files that differ: which, how, and what settles it.
pub fn refusal_text(diffs: &[FileDifference]) -> String {
    format!(
        "Tamma compared the guarded test files themselves with red's record: {}. {SETTLE}",
        describe(diffs)
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn files(fs: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
        fs.iter()
            .map(|(p, o)| ((*p).to_owned(), o.map(str::to_owned)))
            .collect()
    }

    /// The 0.1.70 benchmark's layout (`cod-01a2a395`): red's record names eight files, the
    /// guarded list nine (the data file base discovery added), and no file's content changed.
    /// No file differs, so there is nothing to refuse.
    #[test]
    fn a_wider_list_with_the_same_content_differs_in_no_file() {
        let red = files(&[
            ("test/a.test.js", Some("a1")),
            ("test/b.test.js", Some("b1")),
        ]);
        let base: BTreeMap<String, Option<String>> =
            [("data/rooms.json".to_owned(), Some("d1".to_owned()))].into();
        let now = files(&[
            ("data/rooms.json", Some("d1")),
            ("test/a.test.js", Some("a1")),
            ("test/b.test.js", Some("b1")),
        ]);
        assert!(differences(&red, &base, &now).is_empty());
    }

    #[test]
    fn each_file_says_how_it_differs() {
        let red = files(&[
            ("test/a.test.js", Some("a1")),
            ("test/gone.test.js", Some("g1")),
            ("test/new.test.js", None),
        ]);
        let base: BTreeMap<String, Option<String>> =
            [("data/rooms.json".to_owned(), Some("d1".to_owned()))].into();
        let now = files(&[
            ("data/rooms.json", Some("d2")),
            ("test/a.test.js", Some("a2")),
            ("test/gone.test.js", None),
            ("test/new.test.js", Some("n1")),
            ("test/unknown.test.js", Some("u1")),
            ("test/never.test.js", None),
        ]);
        let diffs = differences(&red, &base, &now);
        let got: Vec<(&str, FileChange)> =
            diffs.iter().map(|d| (d.path.as_str(), d.change)).collect();
        assert_eq!(
            got,
            [
                ("data/rooms.json", FileChange::Changed),
                ("test/a.test.js", FileChange::Changed),
                ("test/gone.test.js", FileChange::Removed),
                ("test/new.test.js", FileChange::Added),
                ("test/unknown.test.js", FileChange::Added),
            ]
        );
    }

    #[test]
    fn the_refusal_names_the_files_how_they_differ_and_what_settles_it() {
        let diffs = vec![
            FileDifference {
                path: "test/a`b.test.js".into(),
                change: FileChange::Changed,
            },
            FileDifference {
                path: "test/c.test.js".into(),
                change: FileChange::Added,
            },
        ];
        let text = refusal_text(&diffs);
        assert!(
            text.contains("`test/a'b.test.js` changed, `test/c.test.js` added."),
            "{text}"
        );
        assert!(text.ends_with(SETTLE), "{text}");
        let many: Vec<FileDifference> = (0..12)
            .map(|i| FileDifference {
                path: format!("t{i}.js"),
                change: FileChange::Removed,
            })
            .collect();
        assert!(describe(&many).ends_with("and 2 more"));
    }
}
