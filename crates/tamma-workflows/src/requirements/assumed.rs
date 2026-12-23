//! Tamma's assumptions: the choices Tamma (the Orchestrator, or any author that is not the
//! person) made while the requirements were gathered.
//!
//! The person's answers are their own words, tied to the card they answered or to a chat
//! message of theirs the app recorded. Anything else Tamma gives at a requirements wait (an
//! answer, a round reply, a change at approval, or an entry of `assumptions`) is kept here,
//! with its author, and shown as Tamma's assumption: never as the person's answer. The app
//! decides who wrote what; a step's own label for its text is never trusted.
//!
//! A step names its assumptions beside its answers, never inside them:
//! `assumptions: [{about, chose, keeps_existing, why, ask_id?, changes?}]`. An assumption that
//! changes existing behaviour (`keeps_existing: false`) keeps the requirements approval for
//! the person, whatever the dial (see `driver::approval_on_assumptions`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Result, WorkflowError};

/// Where a requirements run's assumptions are kept ([`crate::inputs::keep`], by run).
pub(crate) const SCOPE: &str = "requirements.assumed";

/// What an assumption the requirements writer stated in the document came from.
pub const DOCUMENT: &str = "document";

/// The longest text one field of an assumption keeps.
const FIELD_MAX: usize = 2000;
/// The most assumptions one step may give.
const MAX_ENTRIES: usize = 64;
/// The keys an assumption is read by. `description` is the older shape's one line (0.1.70
/// reads only it): accepted, never shown when the structured fields are there.
const KNOWN: &[&str] = &[
    "about",
    "chose",
    "keeps_existing",
    "why",
    "ask_id",
    "changes",
    "description",
];

/// One assumption as a step gives it (the contract with the stored flows).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assumption {
    /// The question or rule the choice is about.
    pub about: String,
    /// What Tamma took.
    pub chose: String,
    /// Whether the choice keeps what the system does today.
    pub keeps_existing: bool,
    /// One line on why.
    pub why: String,
    /// The asked item or question it settles, when it settles one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_id: Option<String>,
    /// What existing behaviour changes, when the step says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<String>,
}

/// One entry of a step's `assumptions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// Given with `about`, `chose`, `keeps_existing` and `why`.
    Named(Assumption),
    /// The older shape (a plain string, or an object with only `description`): one line,
    /// with no word on whether it keeps existing behaviour, so it may change it.
    Unknown(String),
}

impl Entry {
    /// The line the requirements document states it by.
    pub fn line(&self) -> String {
        match self {
            Entry::Named(a) => {
                let mut line = format!("{}: {}", a.about, a.chose);
                if !a.keeps_existing {
                    match &a.changes {
                        Some(c) => line.push_str(&format!(" (changes existing behaviour: {c})")),
                        None => line.push_str(" (changes existing behaviour)"),
                    }
                }
                line
            }
            Entry::Unknown(text) => text.clone(),
        }
    }
}

/// Reads a step's `assumptions` (absent or `null` is none). A plain string, or an object
/// with only `description`, is an [`Entry::Unknown`]. An unknown key is left out and logged
/// by its name (never its value). Refuses what is neither: an object without `about`,
/// `chose`, `keeps_existing` (a boolean) and a non-empty `why`, and without a `description`.
pub fn parse(v: &Value) -> Result<Vec<Entry>> {
    if v.is_null() {
        return Ok(Vec::new());
    }
    let refused = |why: String| WorkflowError::invalid(format!("assumptions: {why}"));
    let list = v
        .as_array()
        .ok_or_else(|| refused("give a list of assumptions".into()))?;
    if list.len() > MAX_ENTRIES {
        return Err(refused(format!("give at most {MAX_ENTRIES}")));
    }
    let mut out = Vec::new();
    for (n, entry) in list.iter().enumerate() {
        let n = n + 1;
        if let Some(text) = entry.as_str() {
            let text = clip(text);
            if !text.is_empty() {
                out.push(Entry::Unknown(text));
            }
            continue;
        }
        let obj = entry
            .as_object()
            .ok_or_else(|| refused(format!("entry {n} is neither text nor an object")))?;
        for key in obj.keys().filter(|k| !KNOWN.contains(&k.as_str())) {
            // The model chose the key: logged clipped and escaped, never its value.
            let key: String = key.chars().take(64).collect();
            tracing::info!(entry = n, key = %key.escape_debug(), "assumption key not in the contract; left out");
        }
        let text = |k: &str| {
            obj.get(k)
                .and_then(Value::as_str)
                .map(clip)
                .filter(|s| !s.is_empty())
        };
        let named = (|| {
            Some(Assumption {
                about: text("about")?,
                chose: text("chose")?,
                keeps_existing: obj.get("keeps_existing")?.as_bool()?,
                why: text("why")?,
                ask_id: text("ask_id"),
                changes: text("changes"),
            })
        })();
        match (named, text("description")) {
            (Some(a), _) => out.push(Entry::Named(a)),
            (None, Some(d)) => out.push(Entry::Unknown(d)),
            (None, None) => {
                return Err(refused(format!(
                    "entry {n}: give `about`, `chose`, `keeps_existing` (true or false) and `why`"
                )))
            }
        }
    }
    Ok(out)
}

fn clip(s: &str) -> String {
    s.trim().chars().take(FIELD_MAX).collect()
}

/// One kept assumption: what Tamma chose, who chose it and what it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assumed {
    /// The question or rule it is about (empty for a change at approval, which the card
    /// names in its own words).
    #[serde(default)]
    pub about: String,
    pub chose: String,
    /// `Some(false)` when it changes existing behaviour; `None` when its author did not say
    /// (a plain answer the Orchestrator gave without naming its assumptions, or the older
    /// one-line shape), which counts as one that may change it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keeps_existing: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<String>,
    /// Who chose it (`orchestrator`, …): never the person.
    pub by: String,
    /// What it came from: `assumptions` (named by the Orchestrator), `document` (the
    /// requirements writer's), or an Orchestrator's `answer`, `note` or `change`.
    pub from: String,
}

impl Assumed {
    /// A step's entry, made by `by`, from `from` (`assumptions` for the Orchestrator's,
    /// `document` for the requirements writer's).
    pub fn of_entry(e: Entry, by: &str, from: &str) -> Self {
        let (about, chose, keeps_existing, why, ask_id, changes) = match e {
            Entry::Named(a) => (
                a.about,
                a.chose,
                Some(a.keeps_existing),
                Some(a.why),
                a.ask_id,
                a.changes,
            ),
            Entry::Unknown(text) => (String::new(), text, None, None, None, None),
        };
        Assumed {
            about,
            chose,
            keeps_existing,
            why,
            ask_id,
            changes,
            by: by.to_owned(),
            from: from.to_owned(),
        }
    }

    /// Whether it may change what the system does today (it changes it, or its author did
    /// not say): then the person approves the requirements.
    pub fn may_change_existing(&self) -> bool {
        self.keeps_existing != Some(true)
    }
}

/// Whether `answer`, passed on as the person's answer to a question with `options`, is what
/// their message `words` says: its letters and digits appear in their words, in order (any
/// script, case ignored, combining marks such as Arabic harakat left out; nothing is folded to
/// ASCII), or the person picked the option it names, by its text or its number.
pub(crate) fn persons_words(words: &str, answer: &str, options: &[String]) -> bool {
    let answer = plain(answer);
    if answer.is_empty() {
        return false;
    }
    let said = plain(words);
    // An answer that is one of the options is theirs only when they gave that whole option
    // ("not CSV" does not pick "CSV"), by its text or its number.
    if let Some(n) = options.iter().position(|o| plain(o) == answer) {
        return said == answer || number(&said) == Some(n + 1);
    }
    format!(" {said} ").contains(&format!(" {answer} "))
}

/// Whether `text` is the person's whole message `words` (letters and digits compared as
/// [`persons_words`] does): an excerpt can say the opposite of what they meant ("allow
/// bookings that cross midnight" out of "Do not allow bookings that cross midnight"), so only
/// the whole message counts as theirs.
pub(crate) fn whole_message(words: &str, text: &str) -> bool {
    let text = plain(text);
    !text.is_empty() && plain(words) == text
}

/// `s` as a whole number written in ASCII or Arabic-Indic digits (`2`, `٢`, `۲`).
fn number(s: &str) -> Option<usize> {
    if s.is_empty() || s.chars().count() > 3 {
        return None;
    }
    s.chars().try_fold(0usize, |n, c| {
        let d = match c {
            '0'..='9' => c as u32 - '0' as u32,
            '\u{0660}'..='\u{0669}' => c as u32 - 0x0660,
            '\u{06F0}'..='\u{06F9}' => c as u32 - 0x06F0,
            _ => return None,
        };
        Some(n * 10 + d as usize)
    })
}

/// `s` as words of letters and digits: NFKC, lower case, combining marks and the Arabic
/// tatweel left out, anything else a space.
fn plain(s: &str) -> String {
    use unicode_normalization::char::is_combining_mark;
    use unicode_normalization::UnicodeNormalization;
    let mut out = String::new();
    for c in s.nfkc() {
        if is_combining_mark(c) || c == '\u{0640}' {
            continue;
        }
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What an unreadable kept list is read as: one assumption nobody can say keeps existing
/// behaviour, so the approval waits for the person (never an empty list).
pub const UNREADABLE: &str = "unreadable";

/// A run's kept assumptions, as [`crate::inputs::kept`] gave them. Fails closed: a value that
/// does not read as the list is one [`UNREADABLE`] assumption.
pub(crate) fn read_kept(v: Option<Value>) -> Vec<Assumed> {
    match v {
        None => Vec::new(),
        Some(v) => serde_json::from_value(v).unwrap_or_else(|_| {
            vec![Assumed {
                about: String::new(),
                chose: String::new(),
                keeps_existing: None,
                why: None,
                ask_id: None,
                changes: None,
                by: "tamma".into(),
                from: UNREADABLE.into(),
            }]
        }),
    }
}

/// What of Tamma's assumptions is left once the person asks for a change of their own at
/// approval: the writer's (the rewrite replaces them with its own) and every one that may
/// change existing behaviour, which stays until the person approves it (the unreadable marker
/// among them). Only those that keep existing behaviour are settled by the person's change.
pub(crate) fn after_persons_change(assumed: &mut Vec<Assumed>) {
    assumed.retain(|a| a.from == DOCUMENT || a.may_change_existing());
}

/// Whether Tamma's assumptions keep a requirements approval with the person, whatever the
/// dial and however the questions were settled: one may change existing behaviour, or the
/// document states assumptions and none of them was kept (a run written before they were).
pub(crate) fn hold_for_person(assumed: &[Assumed], document_states_assumptions: bool) -> bool {
    assumed.iter().any(Assumed::may_change_existing)
        || (document_states_assumptions && !assumed.iter().any(|a| a.from == DOCUMENT))
}

/// A change asked for at approval, with who asked for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum KeptChange {
    /// Kept before the author was: the person's (only the person's changes were kept then
    /// as theirs, and so they stay).
    Legacy(String),
    Authored {
        text: String,
        /// `None` is the person; otherwise who made it (`orchestrator`, …).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
}

impl KeptChange {
    pub(crate) fn text(&self) -> &str {
        match self {
            KeptChange::Legacy(t) | KeptChange::Authored { text: t, .. } => t,
        }
    }

    pub(crate) fn by_person(&self) -> bool {
        match self {
            KeptChange::Legacy(_) => true,
            KeptChange::Authored { by, .. } => by.is_none(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn named(v: Value) -> Assumption {
        match parse(&json!([v])).unwrap().remove(0) {
            Entry::Named(a) => a,
            Entry::Unknown(t) => panic!("read as unknown: {t}"),
        }
    }

    #[test]
    fn a_full_entry_is_read_and_optional_keys_may_be_left_out() {
        let a = named(json!({"about": "Midnight bookings", "chose": "Allow them",
            "keeps_existing": false, "why": "The ticket is silent", "ask_id": "r1q2",
            "changes": "Bookings may cross midnight"}));
        assert!(!a.keeps_existing);
        assert_eq!(a.changes.as_deref(), Some("Bookings may cross midnight"));
        let b = named(
            json!({"about": "Rooms", "chose": "Keep", "keeps_existing": true, "why": "Not asked"}),
        );
        assert_eq!((b.ask_id, b.changes), (None, None));
        assert!(parse(&Value::Null).unwrap().is_empty());
    }

    #[test]
    fn keeps_existing_false_without_changes_is_read_and_goes_to_the_person() {
        let a = named(json!({"about": "a", "chose": "b", "keeps_existing": false, "why": "c"}));
        assert_eq!(a.changes, None);
        let kept = Assumed::of_entry(Entry::Named(a), "orchestrator", "assumptions");
        assert!(kept.may_change_existing());
    }

    #[test]
    fn an_unknown_key_is_left_out_and_the_entry_kept() {
        let a = named(
            json!({"about": "a", "chose": "b", "keeps_existing": true, "why": "c", "by": "person"}),
        );
        assert_eq!(a.about, "a");
        assert!(
            !Assumed::of_entry(Entry::Named(a), "orchestrator", "assumptions")
                .may_change_existing()
        );
    }

    #[test]
    fn description_beside_the_structured_fields_is_accepted_and_not_shown() {
        let a = named(
            json!({"about": "Rooms", "chose": "Keep", "keeps_existing": true, "why": "w",
            "description": "Rooms: keep"}),
        );
        assert_eq!(Entry::Named(a).line(), "Rooms: Keep");
    }

    #[test]
    fn a_plain_string_or_only_a_description_is_an_assumption_that_may_change_behaviour() {
        let got = parse(&json!(["Totals round half up.", {"description": "Midnight is allowed."}]))
            .unwrap();
        assert_eq!(
            got,
            vec![
                Entry::Unknown("Totals round half up.".into()),
                Entry::Unknown("Midnight is allowed.".into())
            ]
        );
        for e in got {
            assert!(Assumed::of_entry(e, "tamma", "document").may_change_existing());
        }
    }

    #[test]
    fn the_persons_words_match_in_any_script_and_never_fold_to_nothing() {
        assert!(persons_words("CSV please", "csv", &[]));
        assert!(!persons_words("CSV please", "CSV only", &[]));
        // Arabic: the same answer, with or without harakat and tatweel.
        assert!(persons_words(
            "المسؤولون فقط، من فضلك",
            "المسؤولون فقط",
            &[]
        ));
        assert!(persons_words("المسؤولُون فقط", "المسـؤولون فقط", &[]));
        // A different Arabic answer is not the person's.
        assert!(!persons_words("المسؤولون فقط", "الجميع", &[]));
        assert!(!persons_words("المسؤولون فقط", "المسؤولون والمحاسبون", &[]));
        // Text with no letters or digits never matches, in any script.
        assert!(!persons_words("المسؤولون فقط", "؟", &[]));
        assert!(!persons_words("", "", &[]));
    }

    #[test]
    fn a_picked_option_is_the_persons_answer_only_as_a_whole() {
        let options = vec!["CSV".to_owned(), "PDF".to_owned()];
        // The whole option, by its text or its number in ASCII or Arabic-Indic digits.
        assert!(persons_words("CSV", "CSV", &options));
        assert!(persons_words("2", "PDF", &options));
        assert!(persons_words("٢", "PDF", &options));
        assert!(persons_words("۲", "PDF", &options));
        assert!(!persons_words("2", "CSV", &options));
        assert!(!persons_words("3", "PDF", &options));
        // Containing an option is not picking it.
        assert!(!persons_words("not CSV", "CSV", &options));
        assert!(!persons_words("CSV please", "CSV", &options));
        // An option they did not pick is not theirs.
        assert!(!persons_words("CSV", "PDF", &options));
        let arabic = vec!["المسؤولون".to_owned(), "الجميع".to_owned()];
        assert!(persons_words("١", "المسؤولون", &arabic));
        assert!(persons_words("الجميع", "الجميع", &arabic));
        assert!(!persons_words("ليس الجميع", "الجميع", &arabic));
    }

    #[test]
    fn an_unreadable_kept_list_waits_for_the_person() {
        assert!(read_kept(None).is_empty());
        let bad = read_kept(Some(json!({"not": "a list"})));
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].from, UNREADABLE);
        assert!(hold_for_person(&bad, false));
        let good = read_kept(Some(
            json!([{"chose": "Keep", "keeps_existing": true, "by": "orchestrator", "from": "assumptions"}]),
        ));
        assert!(!hold_for_person(&good, false));
    }

    #[test]
    fn a_document_stating_assumptions_none_of_which_was_kept_waits_for_the_person() {
        // Written before the assumptions were kept: nothing says they keep existing behaviour.
        assert!(hold_for_person(&[], true));
        assert!(!hold_for_person(&[], false));
        let kept = Assumed::of_entry(
            Entry::Named(Assumption {
                about: "a".into(),
                chose: "b".into(),
                keeps_existing: true,
                why: "c".into(),
                ask_id: None,
                changes: None,
            }),
            "tamma",
            DOCUMENT,
        );
        assert!(!hold_for_person(std::slice::from_ref(&kept), true));
        // An Orchestrator entry alone does not say what the document's assumptions keep.
        let orc = Assumed {
            from: "assumptions".into(),
            ..kept
        };
        assert!(hold_for_person(&[orc], true));
    }

    #[test]
    fn only_the_whole_message_is_the_persons() {
        let words = "Do not allow bookings that cross midnight.";
        assert!(whole_message(
            words,
            "do not allow bookings that cross midnight"
        ));
        assert!(!whole_message(words, "allow bookings that cross midnight"));
        assert!(!whole_message(words, ""));
        assert!(whole_message(
            "لا تسمح بالحجز بعد منتصف الليل",
            "لا تسمح بالحجز بعد منتصف الليل."
        ));
        assert!(!whole_message(
            "لا تسمح بالحجز بعد منتصف الليل",
            "تسمح بالحجز بعد منتصف الليل"
        ));
    }

    #[test]
    fn the_persons_change_settles_only_what_keeps_existing_behaviour() {
        let entry = |from: &str, keeps: Option<bool>| Assumed {
            about: String::new(),
            chose: format!("{from} {keeps:?}"),
            keeps_existing: keeps,
            why: None,
            ask_id: None,
            changes: None,
            by: "orchestrator".into(),
            from: from.into(),
        };
        let mut assumed = vec![
            entry("assumptions", Some(true)),
            entry("assumptions", Some(false)),
            entry("change", Some(false)),
            entry("note", None),
            entry(UNREADABLE, None),
            entry(DOCUMENT, Some(true)),
        ];
        after_persons_change(&mut assumed);
        let left: Vec<(&str, Option<bool>)> = assumed
            .iter()
            .map(|a| (a.from.as_str(), a.keeps_existing))
            .collect();
        assert_eq!(
            left,
            [
                ("assumptions", Some(false)),
                ("change", Some(false)),
                ("note", None),
                (UNREADABLE, None),
                (DOCUMENT, Some(true)),
            ]
        );
    }

    #[test]
    fn a_change_kept_before_its_author_was_is_the_persons() {
        let old: Vec<KeptChange> = serde_json::from_value(json!(["Also export as PDF."])).unwrap();
        assert_eq!(old[0], KeptChange::Legacy("Also export as PDF.".into()));
        assert!(old[0].by_person());
        assert_eq!(old[0].text(), "Also export as PDF.");
        let new: Vec<KeptChange> = serde_json::from_value(json!([
            {"text": "Mine."}, {"text": "Tamma's.", "by": "orchestrator"}
        ]))
        .unwrap();
        assert!(new[0].by_person());
        assert!(!new[1].by_person());
    }

    #[test]
    fn a_line_says_it_changes_existing_behaviour_even_without_what() {
        let line = |changes: Option<&str>| {
            Entry::Named(Assumption {
                about: "Midnight".into(),
                chose: "Allowed".into(),
                keeps_existing: false,
                why: "w".into(),
                ask_id: None,
                changes: changes.map(str::to_owned),
            })
            .line()
        };
        assert_eq!(line(None), "Midnight: Allowed (changes existing behaviour)");
        assert_eq!(
            line(Some("Ends at 00:00")),
            "Midnight: Allowed (changes existing behaviour: Ends at 00:00)"
        );
    }

    #[test]
    fn an_entry_without_the_core_fields_or_a_description_is_refused() {
        for bad in [
            json!([{"about": "a", "chose": "b", "keeps_existing": true}]),
            json!([{"about": "a", "chose": "b", "why": "c"}]),
            json!([{"about": " ", "chose": "b", "keeps_existing": true, "why": "c"}]),
            json!([{"about": "a", "chose": "b", "keeps_existing": "no", "why": "c"}]),
            json!([7]),
            json!({"about": "a"}),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }
}
