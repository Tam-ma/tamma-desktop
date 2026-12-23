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
        let unknown = obj.keys().filter(|k| !KNOWN.contains(&k.as_str())).count();
        if unknown > 0 {
            // The model chose the keys: only how many are logged, never their text or values.
            tracing::info!(
                entry = n,
                unknown,
                "assumption keys not in the contract; left out"
            );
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
    super::stages::clip(s, FIELD_MAX)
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
    /// (the Orchestrator's note, the older one-line shape, or an unreadable kept list), which
    /// counts as one that may change it.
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
    /// requirements writer's), the Orchestrator's `note` or `change`, or [`UNREADABLE`] (a
    /// kept list that could not be read).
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

/// What the person answered, in their own spelling, when `answer` (passed on for them) is
/// theirs: the whole option they picked, by its text or (only when no option's text is what
/// they said) its number in ASCII or Arabic-Indic digits, or their whole message. `None` when
/// it is neither: an excerpt can say the opposite of what they meant ("CSV" out of "not CSV").
///
/// An option is picked only by a spelling that cannot change its meaning ([`folded`]): "C#" is
/// not "C++", "-5" is not "5", and a question ("PDF export?") picks nothing. Then only their
/// whole message is theirs, kept as they wrote it. The picked option is passed on as it
/// reads or as what they said ("2" for the second option), compared the same way. Their
/// exact text of one option picks it before any reading as a number ("1" among "2" and "1").
/// Two options of the question that read alike are no pick, and nothing of theirs, even when
/// they typed one exactly: which one they meant is not known.
pub(crate) fn persons_answer(words: &str, answer: &str, options: &[String]) -> Option<String> {
    let said = words.trim();
    if plain(answer).is_empty() || plain(said).is_empty() {
        return None;
    }
    let asks = said.contains('?') || said.contains('\u{061F}');
    let picked = if asks {
        None
    } else {
        // The one option that reads as what they said (as written or in a spelling that
        // cannot change its meaning); its number only when none does; two alike are no pick.
        let spelled: Vec<&String> = options
            .iter()
            .filter(|o| folded(o) == folded(said))
            .collect();
        match spelled.as_slice() {
            [] => by_number(said, options),
            [one] => Some(*one),
            _ => return None,
        }
    };
    if let Some(option) = picked {
        // Passed on as the option or as what they said, in a spelling that cannot change its
        // meaning: "5" passed on for their "-5" is neither (letter-and-digit matching would
        // drop the sign).
        let as_said = folded(answer);
        return (folded(option) == as_said || folded(said) == as_said).then(|| option.clone());
    }
    whole_message(said, answer).then(|| said.to_owned())
}

/// Whether the person's message `said` is the whole option `option`, as it reads or in a
/// spelling that cannot change its meaning ([`folded`]); a question is never a pick.
pub(crate) fn picks_option(said: &str, option: &str) -> bool {
    let said = said.trim();
    !said.contains('?')
        && !said.contains('\u{061F}')
        && !plain(said).is_empty()
        && folded(option) == folded(said)
}

/// The option the person picked by its number, when `said` is only a number (a trailing full
/// stop aside) and no option has a digit of its own ("2" is no pick among "2GB" and "1GB", or
/// "2 weeks" and "1 week").
fn by_number<'a>(said: &str, options: &'a [String]) -> Option<&'a String> {
    if options.iter().any(|o| o.chars().any(char::is_numeric)) {
        return None;
    }
    options.get(number(&folded(said))?.checked_sub(1)?)
}

/// `s` with only what cannot change its meaning folded: canonical composition (NFC, so an
/// alef with its hamza or madda is one letter however it was typed), case, whitespace (around
/// it, and runs of it as one space), the Arabic harakat (U+064B to U+0652, U+0670) and the
/// tatweel, one matched pair of quotes around it and one trailing full stop. Every other mark
/// and symbol counts: "ดู" is not "ดี", "कि" is not "की", "2⁵" is not "25", and `5"` is not 5.
fn folded(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    const PAIRS: &[(char, char)] = &[
        ('"', '"'),
        ('\'', '\''),
        ('\u{201C}', '\u{201D}'),
        ('\u{2018}', '\u{2019}'),
        ('\u{00AB}', '\u{00BB}'),
    ];
    let harakat = |c: char| matches!(c, '\u{064B}'..='\u{0652}' | '\u{0670}' | '\u{0640}');
    let s: String = s
        .nfc()
        .filter(|c| !harakat(*c))
        .flat_map(char::to_lowercase)
        .collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let unquote = |s: &str| -> String {
        let mut chars = s.chars();
        match (chars.next(), chars.next_back()) {
            (Some(a), Some(b)) if PAIRS.contains(&(a, b)) => chars.as_str().trim().to_owned(),
            _ => s.to_owned(),
        }
    };
    let s = unquote(&s);
    let s = s
        .strip_suffix('.')
        .map_or(s.as_str(), str::trim_end)
        .to_owned();
    unquote(&s)
}

/// Whether `text` is the person's whole message `words` (letters and digits compared as
/// [`persons_answer`] does): an excerpt can say the opposite of what they meant ("allow
/// bookings that cross midnight" out of "Do not allow bookings that cross midnight"), so only
/// the whole message counts as theirs.
pub(crate) fn whole_message(words: &str, text: &str) -> bool {
    let text = plain(text);
    !text.is_empty() && plain(words) == text
}

/// `s` as a whole number written in ASCII or Arabic-Indic digits (`2`, `٢`, `۲`).
fn number(s: &str) -> Option<usize> {
    if s.chars().count() > 3 {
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

/// A run's kept assumptions, as [`crate::inputs::kept_strict`] gave them. Fails closed: a
/// kept value that is not JSON, or does not read as the list, is one [`UNREADABLE`]
/// assumption.
pub(crate) fn read_kept<E>(v: Option<std::result::Result<Value, E>>) -> Vec<Assumed> {
    let unreadable = || {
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
    };
    match v {
        None => Vec::new(),
        Some(Ok(v)) => serde_json::from_value(v).unwrap_or_else(|_| unreadable()),
        Some(Err(_)) => unreadable(),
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
    /// Kept before the author was: not known to be the person's, so taken as Tamma's (it may
    /// change existing behaviour, and the approval stays with the person).
    Legacy(String),
    Authored {
        text: String,
        /// `person`, or who on Tamma's side made it (`orchestrator`, …). `None` (kept before
        /// changes named their author) is not known to be the person's.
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

    /// Whether the person asked for it: only an explicit `person`.
    pub(crate) fn by_person(&self) -> bool {
        match self {
            KeptChange::Legacy(_) => false,
            KeptChange::Authored { by, .. } => by.as_deref() == Some(crate::orc::asks::PERSON),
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
        let theirs = |w: &str, a: &str| persons_answer(w, a, &[]);
        // Free text: only their whole message, in their spelling.
        assert_eq!(
            theirs("CSV please", "csv please").as_deref(),
            Some("CSV please")
        );
        assert_eq!(theirs("CSV please", "csv"), None);
        assert_eq!(theirs("not CSV", "CSV"), None);
        assert_eq!(theirs(" -5 ", "5").as_deref(), Some("-5"));
        // Arabic: the same message, with or without harakat and tatweel.
        assert_eq!(
            theirs("المسؤولُون فقط", "المسـؤولون فقط").as_deref(),
            Some("المسؤولُون فقط")
        );
        assert_eq!(theirs("المسؤولون فقط، من فضلك", "المسؤولون فقط"), None);
        assert_eq!(theirs("المسؤولون فقط", "الجميع"), None);
        // Text with no letters or digits never matches, in any script.
        assert_eq!(theirs("المسؤولون فقط", "؟"), None);
        assert_eq!(theirs("؟", "؟"), None);
        assert_eq!(theirs("", ""), None);
    }

    #[test]
    fn a_picked_option_is_the_persons_answer_only_as_a_whole() {
        let options = vec!["CSV export".to_owned(), "PDF export".to_owned()];
        let pick = |w: &str, a: &str| persons_answer(w, a, &options);
        // The whole option, by its text or its number in ASCII or Arabic-Indic digits, kept
        // as the option reads.
        assert_eq!(
            pick("csv export", "CSV export").as_deref(),
            Some("CSV export")
        );
        assert_eq!(pick("2", "PDF export").as_deref(), Some("PDF export"));
        assert_eq!(pick("٢", "pdf export").as_deref(), Some("PDF export"));
        assert_eq!(pick("۲", "PDF export").as_deref(), Some("PDF export"));
        assert_eq!(pick("2", "CSV export"), None);
        // Their whole message passed on is the option it picked, as the option reads.
        assert_eq!(pick("2", "2").as_deref(), Some("PDF export"));
        assert_eq!(pick("٢", "٢").as_deref(), Some("PDF export"));
        assert_eq!(pick("1.", "1.").as_deref(), Some("CSV export"));
        assert_eq!(pick("3", "PDF export"), None);
        // Containing an option, or part of one, is not picking it.
        assert_eq!(pick("not CSV", "CSV"), None);
        assert_eq!(pick("not CSV", "CSV export"), None);
        assert_eq!(pick("CSV export please", "CSV export"), None);
        // An option they did not pick is not theirs.
        assert_eq!(pick("CSV export", "PDF export"), None);
        let arabic = vec!["المسؤولون".to_owned(), "الجميع".to_owned()];
        assert_eq!(
            persons_answer("١", "المسؤولون", &arabic).as_deref(),
            Some("المسؤولون")
        );
        assert_eq!(
            persons_answer("الجميع", "الجميع", &arabic).as_deref(),
            Some("الجميع")
        );
        assert_eq!(persons_answer("ليس الجميع", "الجميع", &arabic), None);
    }

    #[test]
    fn an_option_that_is_a_number_is_picked_by_its_text_first() {
        let options = vec!["2".to_owned(), "1".to_owned()];
        // "1" is the option "1", not the first option.
        assert_eq!(persons_answer("1", "1", &options).as_deref(), Some("1"));
        assert_eq!(persons_answer("1", "2", &options), None);
        // Signs count: the option they picked is passed on as it reads, or not at all.
        let signed = vec!["-5".to_owned(), "5".to_owned()];
        assert_eq!(persons_answer("-5", "-5", &signed).as_deref(), Some("-5"));
        assert_eq!(persons_answer("-5", "5", &signed), None);
        assert_eq!(persons_answer("5", "-5", &signed), None);
        // Neither option exactly: their own words are kept, as they wrote them.
        assert_eq!(persons_answer("+5", "5", &signed).as_deref(), Some("+5"));
        // A number that is also a word of another option picks nothing.
        let weeks = vec!["2 weeks".to_owned(), "1 week".to_owned()];
        assert_eq!(persons_answer("2", "1 week", &weeks), None);
        assert_eq!(persons_answer("2", "2 weeks", &weeks), None);
        assert_eq!(persons_answer("1", "2 weeks", &weeks), None);
        // A number with a sign or a question is no pick either.
        let formats = vec!["CSV".to_owned(), "PDF".to_owned()];
        assert_eq!(persons_answer("2?", "PDF", &formats), None);
        assert_eq!(persons_answer("-2", "PDF", &formats), None);
        assert_eq!(
            persons_answer("2.", "PDF", &formats).as_deref(),
            Some("PDF")
        );
    }

    #[test]
    fn two_options_that_read_alike_are_no_pick_and_nothing_of_theirs() {
        let options = vec!["PDF".to_owned(), "pdf".to_owned(), "CSV".to_owned()];
        for said in ["PDF", "pdf", "Pdf", "«PDF»"] {
            for answer in ["PDF", "pdf", said] {
                assert_eq!(
                    persons_answer(said, answer, &options),
                    None,
                    "{said} {answer}"
                );
            }
            assert!(options[..2].iter().all(|o| picks_option(said, o)));
        }
        assert_eq!(
            persons_answer("csv", "CSV", &options).as_deref(),
            Some("CSV")
        );
    }

    #[test]
    fn a_number_picks_nothing_when_an_option_has_digits_of_its_own() {
        for options in [
            &["2GB", "1GB"][..],
            &["2x", "1x"],
            &["24h", "12h", "2h"],
            &["H2", "H1"],
            &["2 weeks", "1 week"],
        ] {
            let options: Vec<String> = options.iter().map(|o| (*o).to_owned()).collect();
            for answer in &options {
                assert_eq!(persons_answer("2", answer, &options), None, "{options:?}");
            }
        }
    }

    #[test]
    fn only_arabic_harakat_tatweel_case_spacing_paired_quotes_and_a_full_stop_fold() {
        // Other scripts' marks, superscripts and a lone quote all count.
        for (a, b) in [
            ("ดู", "ดี"),
            ("कि", "की"),
            ("2⁵", "25"),
            ("5\"", "5"),
            ("5'", "5"),
        ] {
            assert_ne!(folded(a), folded(b), "{a} {b}");
        }
        // An alef with its madda, typed whole or as alef plus madda, is one letter.
        assert_eq!(folded("\u{0627}\u{0653}"), folded("\u{0622}"));
        assert_eq!(folded("«PDF»"), "pdf");
        assert_eq!(folded("«PDF\""), "«pdf\"");
    }

    #[test]
    fn a_question_picks_no_option_even_one_that_is_a_question() {
        let options = vec!["Why not?".to_owned(), "No".to_owned()];
        // Not the option: their own words are kept.
        assert_eq!(
            persons_answer("why not?", "Why not?", &options).as_deref(),
            Some("why not?")
        );
        assert_eq!(
            persons_answer("why not\u{061F}", "Why not?", &options).as_deref(),
            Some("why not\u{061F}")
        );
        assert_eq!(persons_answer("No", "No", &options).as_deref(), Some("No"));
    }

    #[test]
    fn another_spelling_picks_an_option_only_when_no_symbol_differs() {
        // Each is not the option: their own words are what is kept.
        for (said, option, other) in [
            ("PDF export?", "PDF export", "CSV export"),
            ("C#", "C++", "Java"),
            ("-5", "5", "10"),
            ("1-5 hours", "1.5 hours", "3 hours"),
            ("!admin", "admin", "user"),
        ] {
            let options = vec![option.to_owned(), other.to_owned()];
            assert_eq!(
                persons_answer(said, option, &options).as_deref(),
                Some(said),
                "{said} picked {option}"
            );
        }
        // Case, spacing, harakat, tatweel, quotes and a trailing full stop are folded.
        let options = vec!["PDF export".to_owned(), "CSV export".to_owned()];
        for said in [
            "pdf  export",
            " \"PDF export\" ",
            "PDF export.",
            "\u{201C}PDF export.\u{201D}",
        ] {
            assert_eq!(
                persons_answer(said, "PDF export", &options).as_deref(),
                Some("PDF export"),
                "{said}"
            );
        }
        let arabic = vec!["المسؤولون".to_owned(), "الجميع".to_owned()];
        assert_eq!(
            persons_answer("المسـؤولُون", "المسؤولون", &arabic).as_deref(),
            Some("المسؤولون")
        );
    }

    #[test]
    fn an_unreadable_kept_list_waits_for_the_person() {
        assert!(read_kept::<()>(None).is_empty());
        let bad = read_kept::<()>(Some(Ok(json!({"not": "a list"}))));
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].from, UNREADABLE);
        assert!(hold_for_person(&bad, false));
        // Kept text that is not JSON at all is no less unreadable.
        let not_json = read_kept(Some(serde_json::from_str::<Value>("not json")));
        assert_eq!(not_json.len(), 1);
        assert_eq!(not_json[0].from, UNREADABLE);
        let good = read_kept::<()>(Some(Ok(
            json!([{"chose": "Keep", "keeps_existing": true, "by": "orchestrator", "from": "assumptions"}]),
        )));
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
    fn a_change_is_the_persons_only_when_it_says_so() {
        // Kept before changes named their author: not known to be the person's.
        let old: Vec<KeptChange> = serde_json::from_value(json!(["Also export as PDF."])).unwrap();
        assert_eq!(old[0], KeptChange::Legacy("Also export as PDF.".into()));
        assert!(!old[0].by_person());
        assert_eq!(old[0].text(), "Also export as PDF.");
        let new: Vec<KeptChange> = serde_json::from_value(json!([
            {"text": "Mine.", "by": "person"}, {"text": "Tamma's.", "by": "orchestrator"},
            {"text": "Nobody said."}
        ]))
        .unwrap();
        assert!(new[0].by_person());
        assert!(!new[1].by_person());
        assert!(!new[2].by_person());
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
