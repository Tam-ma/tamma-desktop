//! A refusal is verified before it stands (Tam-ma/tamma#875, steps 1 and 2).
//!
//! Before Tamma refuses a step for editing the red tests, the hashes' word is checked against
//! the files themselves: each guarded file now, against red's snapshot of it (or, for a file
//! red's snapshot does not name, the file before the run), compared by what the hash reads of
//! it. When no file differs, the refusal would be Tamma's fault (two file lists, one record
//! older than the other): the local policy goes on and spends no attempt, and the fault is
//! recorded with names and hashes only. When files differ, the refusal names each one, how it
//! differs, and what settles it. Whenever the check cannot be sure (a file it cannot read, a
//! symlink, a file whose state before the run is unknown), it says nothing and the refusal
//! stands.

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
pub const SETTLE: &str = "To settle it, put those files back as red wrote them, or, when an acceptance criterion needs the change, give `red_change_reason` naming it: the change then goes to review.";

/// The most files a refusal names one by one (a display floor: the rest are counted).
const NAMED: usize = 10;

/// The guarded files that differ from what was there before, in `now`'s order. `expected` holds
/// each file's bytes as red's snapshot kept it, or as it was before the run for a file the
/// snapshot does not name (`None`: missing then); `now` each file's bytes now (`None`:
/// missing). `part` is what the red tests' hash reads of a file's bytes: files are compared by
/// it and nothing else. `None` when a file in `now` has no expected state: its change cannot be
/// told, so nothing is said of any.
pub fn differences(
    expected: &BTreeMap<String, Option<Vec<u8>>>,
    now: &[(String, Option<Vec<u8>>)],
    part: impl Fn(&str, Option<&[u8]>) -> Option<Vec<u8>>,
) -> Option<Vec<FileDifference>> {
    let mut out = Vec::new();
    for (path, bytes) in now {
        let before = part(path, expected.get(path)?.as_deref());
        let after = part(path, bytes.as_deref());
        if before == after {
            continue;
        }
        let change = match (before.is_some(), after.is_some()) {
            (false, _) => FileChange::Added,
            (_, false) => FileChange::Removed,
            _ => FileChange::Changed,
        };
        out.push(FileDifference {
            path: path.clone(),
            change,
        });
    }
    Some(out)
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

    fn bytes(fs: &[(&str, Option<&str>)]) -> Vec<(String, Option<Vec<u8>>)> {
        fs.iter()
            .map(|(p, o)| ((*p).to_owned(), o.map(|t| t.as_bytes().to_vec())))
            .collect()
    }

    fn expected(fs: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<Vec<u8>>> {
        bytes(fs).into_iter().collect()
    }

    /// The bytes as they are.
    fn whole(_: &str, b: Option<&[u8]>) -> Option<Vec<u8>> {
        b.map(<[u8]>::to_vec)
    }

    /// The 0.1.70 benchmark's layout (`cod-01a2a395`): red's record names the test files, the
    /// guarded list adds the data file base discovery found, and no file's content changed.
    #[test]
    fn a_wider_list_with_the_same_content_differs_in_no_file() {
        let before = expected(&[
            ("data/rooms.json", Some("d1")),
            ("test/a.test.js", Some("a1")),
            ("test/b.test.js", Some("b1")),
        ]);
        let now = bytes(&[
            ("data/rooms.json", Some("d1")),
            ("test/a.test.js", Some("a1")),
            ("test/b.test.js", Some("b1")),
        ]);
        assert_eq!(differences(&before, &now, whole), Some(Vec::new()));
    }

    #[test]
    fn each_file_says_how_it_differs() {
        let before = expected(&[
            ("data/rooms.json", Some("d1")),
            ("test/a.test.js", Some("a1")),
            ("test/gone.test.js", Some("g1")),
            ("test/new.test.js", None),
            ("test/never.test.js", None),
        ]);
        let now = bytes(&[
            ("data/rooms.json", Some("d2")),
            ("test/a.test.js", Some("a2")),
            ("test/gone.test.js", None),
            ("test/new.test.js", Some("n1")),
            ("test/never.test.js", None),
        ]);
        let diffs = differences(&before, &now, whole).unwrap();
        let got: Vec<(&str, FileChange)> =
            diffs.iter().map(|d| (d.path.as_str(), d.change)).collect();
        assert_eq!(
            got,
            [
                ("data/rooms.json", FileChange::Changed),
                ("test/a.test.js", FileChange::Changed),
                ("test/gone.test.js", FileChange::Removed),
                ("test/new.test.js", FileChange::Added),
            ]
        );
    }

    /// A file whose state before the run Tamma cannot tell: its change, a deletion included,
    /// cannot be told, so the check says nothing and the refusal stands.
    #[test]
    fn a_file_with_no_known_state_before_leaves_nothing_said() {
        let before = expected(&[("test/a.test.js", Some("a1"))]);
        let now = bytes(&[("test/a.test.js", Some("a1")), ("test/dirty.test.js", None)]);
        assert_eq!(differences(&before, &now, whole), None);
    }

    /// Files are compared by what the hash reads of them: line ends alone are no change.
    #[test]
    fn files_are_compared_by_what_the_hash_reads() {
        let lf = |_: &str, b: Option<&[u8]>| {
            b.map(|b| {
                String::from_utf8_lossy(b)
                    .replace("\r\n", "\n")
                    .into_bytes()
            })
        };
        let before = expected(&[("test/a.test.js", Some("x\ny\n"))]);
        let now = bytes(&[("test/a.test.js", Some("x\r\ny\r\n"))]);
        assert_eq!(differences(&before, &now, lf), Some(Vec::new()));
        assert_eq!(differences(&before, &now, whole).unwrap().len(), 1);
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
        assert!(
            !SETTLE.contains("restore"),
            "Tamma does not restore every file"
        );
        let many: Vec<FileDifference> = (0..12)
            .map(|i| FileDifference {
                path: format!("t{i}.js"),
                change: FileChange::Removed,
            })
            .collect();
        assert!(describe(&many).ends_with("and 2 more"));
    }
}
