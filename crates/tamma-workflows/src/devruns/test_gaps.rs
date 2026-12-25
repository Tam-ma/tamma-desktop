//! What a coding run's turns say its tests leave open (#1234): the known behaviours the tests
//! stay clear of, and the planned tests that were not written. The words are the agent's and
//! stay on this computer: the next turn, the reviewer and Desktop's own merge card read them.
//! What may leave this computer is a count.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The most lines a reader is shown of one list, for every reader alike: the reviewer and the
/// person never see different lists.
const MOST_SHOWN: usize = 10;
/// The most lines kept of one list (the next turn gets all of them); more are only counted.
const MOST_KEPT: usize = 40;
const MAX_CHARS: usize = 300;
/// Room for [`MOST_SHOWN`] whole lines in a fence, which would otherwise cut the start.
pub(crate) const FENCE_BYTES: usize = 24 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub text: String,
    /// A later turn did not say whether it still holds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub earlier: bool,
}

/// One list of what the turns said.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Said {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<Line>,
    /// Lines said past [`MOST_KEPT`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: usize,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's signature
fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl Said {
    pub fn count(&self) -> usize {
        self.lines.len() + self.more
    }

    /// Reads one reply. A finished turn's list replaces the one before, which it was given to
    /// check; the turn that did not finish only adds. A finished turn that leaves the field out
    /// keeps the old lines, marked as not confirmed.
    fn read(&mut self, said: &Value, finished: bool) {
        let Some(lines) = said_lines(said) else {
            if finished {
                self.lines.iter_mut().for_each(|l| l.earlier = true);
            }
            return;
        };
        if finished {
            *self = Said::default();
        }
        for line in lines {
            let Some(text) = clean(&line) else { continue };
            if let Some(same) = self.lines.iter_mut().find(|l| l.text == text) {
                same.earlier = false;
            } else if self.lines.len() < MOST_KEPT {
                self.lines.push(Line {
                    text,
                    earlier: false,
                });
            } else {
                self.more += 1;
            }
        }
    }

    /// The first `most` lines as a list, one item per line, and how many are left out.
    fn list(&self, most: usize, clean: impl Fn(&str) -> String) -> String {
        let mut out: Vec<String> = self
            .lines
            .iter()
            .take(most)
            .map(|l| {
                let mark = if l.earlier {
                    " (from an earlier round, not confirmed since)"
                } else {
                    ""
                };
                format!("- {}{mark}", clean(&l.text))
            })
            .collect();
        let left = self.count() - out.len();
        if left > 0 {
            out.push(format!("- and {left} more"));
        }
        out.join("\n")
    }
}

/// One reported text on one line, bounded; `None` when it says nothing.
pub(crate) fn clean(line: &str) -> Option<String> {
    let words = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let bare = words.trim_end_matches('.');
    if bare.is_empty() || bare.eq_ignore_ascii_case("none") || bare.eq_ignore_ascii_case("n/a") {
        return None;
    }
    if words.chars().count() <= MAX_CHARS {
        return Some(words);
    }
    let cut: String = words.chars().take(MAX_CHARS - 1).collect();
    Some(format!("{cut}…"))
}

/// The lines of a reply's field; `None` when the reply does not say (no field, or nothing in it
/// that can be read).
fn said_lines(said: &Value) -> Option<Vec<String>> {
    match said {
        Value::String(one) => Some(vec![one.clone()]),
        Value::Array(all) => {
            let lines: Vec<String> = all
                .iter()
                .filter_map(|x| match x {
                    Value::String(s) => Some(s.clone()),
                    // A line given in parts, such as `{"behaviour": …, "tests": …}`.
                    Value::Object(parts) => {
                        let parts: Vec<&str> = parts.values().filter_map(Value::as_str).collect();
                        (!parts.is_empty()).then(|| parts.join("; "))
                    }
                    _ => None,
                })
                .collect();
            (all.is_empty() || !lines.is_empty()).then_some(lines)
        }
        _ => None,
    }
}

/// See the module's words.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestGaps {
    /// Known behaviours the tests' data or setup stays clear of.
    #[serde(default)]
    pub avoided: Said,
    /// Planned tests that were not written.
    #[serde(default)]
    pub not_written: Said,
}

impl TestGaps {
    pub fn is_empty(&self) -> bool {
        self.avoided.count() == 0 && self.not_written.count() == 0
    }

    /// The places in a reply's `avoided` list, as the texts they are kept under: `""` for one
    /// that says nothing, so the places still count.
    pub(crate) fn avoided_places(reply: &Value) -> Vec<String> {
        said_lines(&reply["avoided"])
            .unwrap_or_default()
            .iter()
            .map(|l| clean(l).unwrap_or_default())
            .collect()
    }

    /// The same without the known behaviours in `asked`, which the person was asked about.
    pub(crate) fn without_avoided(mut self, asked: &[String]) -> Self {
        self.avoided.lines.retain(|l| !asked.contains(&l.text));
        self
    }

    /// Reads a reply of a turn that writes tests.
    pub fn read(&mut self, reply: &Value, finished: bool) {
        self.avoided.read(&reply["avoided"], finished);
        self.not_written.read(&reply["tests_not_written"], finished);
    }

    /// What the next turn that may change the tests is given to check: every kept line, by the
    /// reply field it goes back in.
    pub(crate) fn for_turn(&self) -> Option<String> {
        let lists: Vec<String> = [
            ("avoided", &self.avoided),
            ("tests_not_written", &self.not_written),
        ]
        .into_iter()
        .filter(|(_, said)| said.count() > 0)
        .map(|(field, said)| format!("{field}:\n{}", said.list(MOST_KEPT, str::to_owned)))
        .collect();
        (!lists.is_empty()).then(|| lists.join("\n\n"))
    }

    /// What the reviewer is asked to judge, the agent's words fenced as data.
    pub(crate) fn for_reviewer(&self) -> Option<String> {
        let part = |said: &Said, tag: &str, ask: &str| {
            (said.count() > 0).then(|| {
                let list = said.list(MOST_SHOWN, str::to_owned);
                format!("{ask}\n{}", crate::inputs::fenced(tag, &list, FENCE_BYTES))
            })
        };
        let parts: Vec<String> = [
            part(
                &self.avoided,
                "tamma-avoided-behaviours",
                "The implementer says its tests stay clear of the known behaviours below, so no test shows whether they are right (its own words, given as data). Check each one against the person's request, and raise an issue for one that is wrong or that the request does not allow:",
            ),
            part(
                &self.not_written,
                "tamma-tests-not-written",
                "Open point: the implementer says it did not write the planned tests below (its own words, given as data). Its reason does not settle it. Judge each one: raise an issue when the change needs that test:",
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    /// The merge card's words after what it does: what may leave this computer (counts only),
    /// and what Desktop shows here.
    pub(crate) fn for_card(&self) -> Option<(String, String)> {
        let (avoided, missing) = (self.avoided.count(), self.not_written.count());
        let some = |n: usize, one: &str, many: &str| {
            (n > 0).then(|| format!("{n} {}", if n == 1 { one } else { many }))
        };
        let counts: Vec<String> = [
            some(
                avoided,
                "known behaviour its tests stay clear of",
                "known behaviours its tests stay clear of",
            ),
            some(
                missing,
                "planned test it did not write",
                "planned tests it did not write",
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
        if counts.is_empty() {
            return None;
        }
        let shared = format!(
            "The agent that wrote the change reports {}.",
            counts.join(" and ")
        );
        if avoided == 0 {
            return Some((shared.clone(), shared));
        }
        let mut local = format!(
            "The agent that wrote the change says: its tests stay clear of the known behaviours below. Check that each is what you want.\n{}",
            self.avoided
                .list(MOST_SHOWN, tamma_core::redact::scrub_for_posting)
        );
        if let Some(missing) = counts.get(1) {
            local.push_str(&format!("\n\nIt also reports {missing}."));
        }
        Some((shared, local))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(gaps: &TestGaps, reply: Value, finished: bool) -> TestGaps {
        let mut next = gaps.clone();
        next.read(&reply, finished);
        next
    }

    fn texts(said: &Said) -> Vec<&str> {
        said.lines.iter().map(|l| l.text.as_str()).collect()
    }

    #[test]
    fn a_finished_turn_replaces_the_lines_and_one_that_says_nothing_keeps_them_marked() {
        let first = read(
            &TestGaps::default(),
            json!({"avoided": ["past dates are skipped;\n t1 uses  next year", "None.", 3], "tests_not_written": ["ac9_x: no time"]}),
            true,
        );
        assert_eq!(
            texts(&first.avoided),
            ["past dates are skipped; t1 uses next year"]
        );
        assert_eq!(texts(&first.not_written), ["ac9_x: no time"]);
        assert!(!first.avoided.lines[0].earlier);

        // The next turn removed the first and has one of its own; it wrote the missing test.
        let fixed = read(
            &first,
            json!({"avoided": ["a second"], "tests_not_written": []}),
            true,
        );
        assert_eq!(texts(&fixed.avoided), ["a second"]);
        assert_eq!(fixed.not_written.count(), 0);

        // Not said (an older reply, or something unreadable): kept, and marked.
        for silent in [
            json!({}),
            json!({"avoided": [3], "tests_not_written": null}),
        ] {
            let kept = read(&first, silent, true);
            assert_eq!(texts(&kept.avoided), texts(&first.avoided));
            assert!(kept.avoided.lines[0].earlier && kept.not_written.lines[0].earlier);
            let shown = kept.for_reviewer().unwrap();
            assert_eq!(shown.matches("from an earlier round").count(), 2, "{shown}");
            // Said again: confirmed.
            let again = read(
                &kept,
                json!({"avoided": "past dates are skipped; t1 uses next year"}),
                true,
            );
            assert!(!again.avoided.lines[0].earlier);
        }

        // A turn that did not finish retires nothing.
        let failed = read(&first, json!({"avoided": ["a second"]}), false);
        assert_eq!(failed.avoided.count(), 2);
        assert_eq!(read(&first, json!({"avoided": []}), false), first);
        assert_eq!(read(&first, json!({}), false), first);
        // A line in parts is a line.
        let parts = read(
            &TestGaps::default(),
            json!({"avoided": [{"behaviour": "big files are refused", "tests": "t1"}]}),
            true,
        );
        assert_eq!(texts(&parts.avoided), ["big files are refused; t1"]);
    }

    #[test]
    fn every_reader_gets_the_same_bounded_list_and_is_told_what_is_left_out() {
        let many: Vec<String> = (0..50)
            .map(|n| format!("b{n} {}", "é".repeat(900)))
            .collect();
        let gaps = read(&TestGaps::default(), json!({"avoided": many}), true);
        assert_eq!(gaps.avoided.count(), 50);
        let reviewer = gaps.for_reviewer().unwrap();
        let (shared, local) = gaps.for_card().unwrap();
        let items = |text: &str| -> Vec<String> {
            text.lines()
                .filter(|l| l.starts_with("- "))
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(items(&reviewer), items(&local));
        assert_eq!(items(&local).len(), 11);
        assert!(items(&local)[0].starts_with("- b0 ") && items(&local)[0].ends_with('…'));
        assert_eq!(items(&local)[10], "- and 40 more");
        assert!(
            shared.contains("50 known behaviours") && !shared.contains("b0"),
            "{shared}"
        );
        // The turn that is to check them gets every kept line.
        assert_eq!(items(&gaps.for_turn().unwrap()).len(), 41);
    }

    #[test]
    fn the_card_speaks_for_the_agent_and_its_shared_words_are_counts() {
        assert!(TestGaps::default().for_card().is_none());
        let gaps = read(
            &TestGaps::default(),
            json!({"avoided": [format!("see /{}/someone_else/x", "Users"), "b"], "tests_not_written": ["ac9_x: slow"]}),
            true,
        );
        let (shared, local) = gaps.for_card().unwrap();
        assert_eq!(shared, "The agent that wrote the change reports 2 known behaviours its tests stay clear of and 1 planned test it did not write.");
        assert!(local.starts_with("The agent that wrote the change says: "));
        assert!(
            local.contains("\n- b\n") && !local.contains("someone_else"),
            "{local}"
        );
        assert!(
            local.ends_with("It also reports 1 planned test it did not write."),
            "{local}"
        );
        assert!(!local.contains("ac9_x"), "{local}");
        let only = read(
            &TestGaps::default(),
            json!({"tests_not_written": ["ac9_x"]}),
            true,
        );
        let (shared, local) = only.for_card().unwrap();
        assert_eq!(shared, local);
        assert!(!local.contains("ac9_x"), "{local}");
    }
}
