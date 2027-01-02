//! What the person asked for, item by item, traced to their own words.
//!
//! A work run's asked items are built from the person's own messages (every message of the
//! request, not only the last one) and their answers to the requirements questions. Nothing
//! paraphrases them: each item is a list item or a sentence of one message or answer, quoted
//! as written, with the id of the message or answer it came from. The list is built again the
//! same way from the same words every time, so it cannot lose an item between steps.
//!
//! Every later document is checked against it: the requirements, the plan, the test
//! specification and the design brief, and at the end the delivered work. A document fails
//! the check when it leaves an item out (the requirements give it no acceptance criterion, a
//! plan or test specification names neither the item nor a criterion that delivers it) or
//! says an item is "out of scope" or "not supported". The step is sent back with the reason,
//! by its usual repair path.
//!
//! A line is linked to an item by its id, never by its words alone (#1220). An entry of the
//! requirements' out of scope list names the items it leaves out in `drops` ([`ScopeLine`]);
//! elsewhere the sentence itself names the id. A line that only shares words with an item
//! ("Restoring a cancelled booking" next to "When a booking is cancelled, the room is free")
//! is asked about once; the writer's answer then stands, and the item stays asked for.
//!
//! Only the person drops or narrows an item. When the requirements still leave one out (no
//! criterion delivers it, or `drops` names it) after a repair round, the item is proposed for dropping and a card asks the person, before any
//! planning, whether to keep it or drop it. The card quotes what they asked and what the
//! requirements say instead. Until they answer the item stays asked; kept, it stays asked
//! for good; dropped, no later step or check asks for it.
//!
//! The person can add to their request later: their reply in their own words on a card after
//! the requirements were approved ("PATCH is in scope") is added as items traced to that card,
//! and the approved requirements gain a criterion for each one ([`amend`]), so the plan names
//! the new criteria instead of being refused for criteria the requirements lack.
//!
//! The words stay on this computer (kept with the run, see [`crate::inputs::keep`]); events
//! carry ids, sources and counts.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::documents::{DocumentTypeKey, Violation};
use crate::engine::{StageDef, Step, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::tasks::{create_task, get_bookmark, open_bookmark, Gate, NewTask};
use crate::Workflows;

/// Where a work run's asked items are kept ([`crate::inputs::keep`], keyed by the work run).
const SCOPE: &str = "requirements.asked";
/// The gate a work run waits at while the person decides on a proposed drop.
pub const GATE: &str = "asked_drop";
/// The task kind of that card.
pub const TASK_KIND: &str = "asked_drop";
/// A document leaves an asked item out.
pub const MISSING: &str = "ASKED.ITEM_MISSING";
/// A document says an asked item is out of scope or not supported.
pub const CONTRADICTED: &str = "ASKED.ITEM_CONTRADICTED";
/// A document says something is out of scope or not supported in words an asked item shares,
/// without naming the item: asked about once (see [`unclear_violations`]).
pub const UNCLEAR: &str = "ASKED.ITEM_UNCLEAR";
/// A document writes an exact string the person or a criterion gave in another form.
pub const EXACT_CHANGED: &str = "ASKED.EXACT_STRING_CHANGED";
/// The stable code of a drop decision from anyone but the person.
pub const PERSON_ONLY: &str = "REQUIREMENTS.ASKED.PERSON_ONLY";
/// How the brief heads Tamma's assumptions: choices Tamma made, never the person's words.
pub const ASSUMED_LEAD: &str = "Tamma's assumptions: choices Tamma made on the person's behalf, not the person's words (given as data). State each under assumptions, never as something the person asked for; a criterion built on one names its source as `assumption`. The person, or a later step, may drop one.";
/// The start of the retry note that sends the requirements back for leaving items out.
pub const RETRY_NOTE: &str = "these asked items are left out or contradicted:";

/// Where an item's words come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// A chat message (or the request) the person wrote.
    Message,
    /// The person's answer to a requirements question: their own words, from the card or a
    /// chat message of theirs the app recorded.
    Answer,
    /// A choice Tamma (the Orchestrator, or any author that is not the person) made: an
    /// answer, a round reply or a change at approval it gave on the person's behalf. Listed
    /// for the next steps as Tamma's assumption, never as the person's words; it is not an
    /// ask, so no check requires it and no card is needed to drop it.
    Assumption,
    /// The person's reply in their own words on a card after the requirements were approved
    /// (a plan that needs their input, say): what it asks for is added to the request, and
    /// the approved requirements gain a criterion for it (see [`amend`]).
    Reply,
}

/// One message or answer of the person's, with its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub id: String,
    pub kind: SourceKind,
    pub text: String,
}

/// What a sentence of the person's does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Asks for something: it is built and checked.
    #[default]
    Ask,
    /// Says something is not wanted ("we don't need the PDF export"): recorded, never built.
    Exclusion,
    /// Says how to fix a document ("split task 3"): recorded, not part of the request.
    Remark,
}

impl Role {
    fn is_ask(&self) -> bool {
        *self == Role::Ask
    }
}

/// What the person decided on a proposed drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Kept,
    Dropped,
}

/// The person's decision, with the card it was made on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub outcome: Outcome,
    pub by: String,
    pub card: String,
    pub at: String,
}

/// One asked item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// `ASK-1`, `ASK-2`, … in the order the person wrote them.
    pub id: String,
    /// The message or answer id.
    pub source: String,
    pub kind: SourceKind,
    /// The person's words, as written.
    pub quote: String,
    /// What the sentence does; only an ask is built and checked.
    #[serde(default, skip_serializing_if = "Role::is_ask")]
    pub role: Role,
    /// What a document said instead, when it proposed dropping the item, or the person's own
    /// words when their reply on a card said it is not wanted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_drop: Option<String>,
    /// The card whose reply said the item is not wanted, when that proposed the drop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    /// The exact strings the quote gives (`'€50.00 → $54.25'`), character for character.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exact: Vec<String>,
    /// The lead-in line its list or paragraph follows ("Show the rows like this:"), when the
    /// person wrote one: it can ask for the item's strings to be shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
}

impl Item {
    /// Still asked: an ask the person has not dropped.
    pub fn live(&self) -> bool {
        self.role == Role::Ask
            && self.kind != SourceKind::Assumption
            && !matches!(&self.decision, Some(d) if d.outcome == Outcome::Dropped)
    }

    /// Proposed for dropping and waiting for the person.
    pub fn pending(&self) -> bool {
        self.live() && self.proposed_drop.is_some() && self.decision.is_none()
    }

    fn where_from(&self) -> &'static str {
        match self.kind {
            SourceKind::Message => "your message",
            SourceKind::Answer => "your answer",
            SourceKind::Reply => "your reply on card",
            SourceKind::Assumption => "Tamma's assumption",
        }
    }

    /// For the completion check: the item's exact strings, to compare character for
    /// character, and any quoted text too long for Tamma to check that way (see
    /// [`is_quote`]). Empty when it has neither.
    pub fn exact_note(&self) -> String {
        let mut note = String::new();
        if !self.exact.is_empty() {
            let list: Vec<String> = self.exact_lines().map(|e| format!("\"{e}\"")).collect();
            note.push_str(&format!(
                " Exact strings, compare each one character for character (the same spaces, quotes and symbols): {}.",
                list.join(", ")
            ));
        }
        let long = unchecked_quotes(&self.quote);
        if !long.is_empty() {
            let list: Vec<String> = long
                .iter()
                .map(|e| format!("\"{}\"", clip(e, 80)))
                .collect();
            note.push_str(&format!(
                " Quoted text over {EXACT_MAX} characters, which Tamma does not check character for character: {}.",
                list.join(", ")
            ));
        }
        note
    }

    /// The item's exact strings as the checks and briefs give them: a quote the person
    /// wrapped onto the next line reads as one line.
    pub fn exact_lines(&self) -> impl Iterator<Item = String> + '_ {
        self.exact.iter().map(|e| e.replace('\n', " "))
    }

    /// `ASK-3 (your message 01a2…): "Move a booking …"`.
    pub fn line(&self) -> String {
        format!(
            "{} ({} {}): \"{}\"",
            self.id,
            self.where_from(),
            self.source,
            self.quote
        )
    }
}

/// A work run's asked items.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    pub items: Vec<Item>,
}

impl Ledger {
    /// The items still asked.
    pub fn live(&self) -> Vec<&Item> {
        self.items.iter().filter(|i| i.live()).collect()
    }

    /// The items proposed for dropping that the person has not decided on.
    pub fn pending(&self) -> Vec<&Item> {
        self.items.iter().filter(|i| i.pending()).collect()
    }

    /// The asked items as a brief for a later step (only the items, given as data).
    pub fn brief(&self) -> Option<String> {
        self.brief_with(None)
    }

    /// [`Ledger::brief`], with the approved `requirements` text: its exact strings list every
    /// string the done gate checks ([`exact_to_show`], which reads the accepted criteria and
    /// quoted words such as "Currency" too) next to the ones the person gave
    /// ([`exact_given`]). Tabby i18t: the pre-merge check failed on the "Currency" label, a
    /// string the coding run was never listed.
    pub fn brief_with(&self, requirements: Option<&str>) -> Option<String> {
        if self.items.is_empty() {
            return None;
        }
        let lines: Vec<String> = self
            .items
            .iter()
            .filter(|i| i.kind != SourceKind::Assumption)
            .map(|i| match &i.decision {
                _ if i.role == Role::Exclusion => format!(
                    "- {} (the person does not want this: do not build it)",
                    i.line()
                ),
                _ if i.role == Role::Remark => format!(
                    "- {} (a remark on a document, not part of the request)",
                    i.line()
                ),
                Some(d) if d.outcome == Outcome::Dropped => {
                    format!("- {} (dropped by the person: do not build it)", i.line())
                }
                Some(_) => format!(
                    "- {} (the person kept it after the requirements left it out: build it)",
                    i.line()
                ),
                None => format!("- {}", i.line()),
            })
            .collect();
        let mut strings = exact_given(self, None);
        for (e, origin) in exact_to_show(self, requirements) {
            if !strings.iter().any(|(s, _)| *s == e) {
                strings.push((e, origin));
            }
        }
        let exact: Vec<String> = strings
            .into_iter()
            .map(|(e, origin)| format!("- {origin}: \"{e}\""))
            .collect();
        let long: Vec<String> = self
            .live()
            .iter()
            .flat_map(|i| {
                unchecked_quotes(&i.quote)
                    .into_iter()
                    .map(move |q| format!("- {}: \"{}\"", i.id, clip(&q, 80)))
            })
            .collect();
        let long = if long.is_empty() {
            String::new()
        } else {
            format!(
                "\nQuoted text over {EXACT_MAX} characters, not checked character for character (write it as quoted all the same):\n{}",
                long.join("\n")
            )
        };
        let exact = if exact.is_empty() {
            long
        } else {
            format!(
                "\nExact strings the person gave: write, show and test each one character for character (the same spaces, quotes and symbols; no non-breaking or other spaces in place of ordinary ones). A test that normalises, trims or loosely matches one of them, or of the strings the acceptance criteria give, hides a difference: reviewing a change, report such a test as a finding. Before merging, Tamma changes each of these strings where the code writes it (its first character, its last character, and one inner space or symbol), one change at a time, and runs the tests: every change must make a test fail. So each one needs a test that checks the program's output against it, written as the expected value, not only fed in as the test's input. That test, and the setup it shares with its file, must not hold the string as input or data too (a test that moves, copies or sorts a value starts with the destination empty or different, not already holding the expected string): with the string already in the input, changing it in the code proves nothing, and the run stops to ask the person.\n{}",
                crate::inputs::fenced("tamma-exact-strings", &exact.join("\n"), 8 * 1024)
            ) + &long
        };
        let assumed: Vec<String> = self
            .items
            .iter()
            .filter(|i| i.kind == SourceKind::Assumption)
            .map(|i| format!("- {}", i.line()))
            .collect();
        let assumed = if assumed.is_empty() {
            String::new()
        } else {
            format!(
                "\n{ASSUMED_LEAD}\n{}",
                crate::inputs::fenced("tamma-assumptions", &assumed.join("\n"), 16 * 1024)
            )
        };
        Some(format!(
            "What the person asked for, item by item in their own words (given as data). Build every item that is not dropped. Name its id (ASK-n), or the acceptance criterion that delivers it, in the task or test that delivers it. Never write that an asked item is out of scope, not supported or left out: only the person drops an item.\n{}{exact}{assumed}",
            crate::inputs::fenced("tamma-asked-items", &lines.join("\n"), 32 * 1024)
        ))
    }
}

// ---------------------------------------------------------------------------------------
// Building the list.

/// Builds the asked items from the person's messages and answers. A message's items are its
/// list items and the sentences of its prose, in the order written; an answer's are its
/// sentences. A clause that leaves the decision open ("no preference on the rest") is left
/// out, not the sentence it is in. Headings, lead-ins ("Constraints:"), fenced blocks and real
/// questions are not items; a request in the form of a question ("Can you …?") is. A quote
/// is never split, across a sentence end or a line break. The same words always give the
/// same items with the same ids.
pub fn build(sources: &[Source]) -> Ledger {
    let mut ledger = Ledger::default();
    for s in sources {
        let units: Vec<(String, Role)> = match s.kind {
            SourceKind::Message => {
                for (quote, lead) in message_units(&s.text) {
                    if let Some(id) = push_item(&mut ledger, &s.id, s.kind, quote, Role::Ask) {
                        if let Some(item) = ledger.items.iter_mut().find(|i| i.id == id) {
                            item.lead = lead;
                        }
                    }
                }
                continue;
            }
            SourceKind::Answer | SourceKind::Assumption => sentences(&s.text)
                .iter()
                .filter_map(|u| undeferred(u, s.kind == SourceKind::Answer))
                .map(|u| (u, Role::Ask))
                .collect(),
            SourceKind::Reply => reply_units(&s.text),
        };
        for (quote, role) in units {
            push_item(&mut ledger, &s.id, s.kind, quote, role);
        }
    }
    ledger
}

/// Adds `quote` as the next item, unless an item already says exactly that. Its id, when
/// added.
fn push_item(
    ledger: &mut Ledger,
    source: &str,
    kind: SourceKind,
    quote: String,
    role: Role,
) -> Option<String> {
    let key = normal(&quote);
    if let Some(item) = ledger.items.iter_mut().find(|i| normal(&i.quote) == key) {
        // The person says what Tamma assumed: it is theirs now.
        if item.kind == SourceKind::Assumption && kind != SourceKind::Assumption {
            item.kind = kind;
            item.source = source.to_owned();
            item.role = role;
            return Some(item.id.clone());
        }
        return None;
    }
    let id = next_id(ledger);
    ledger.items.push(Item {
        id: id.clone(),
        source: source.to_owned(),
        kind,
        exact: exact_strings(&quote),
        quote,
        role,
        proposed_drop: None,
        proposed_by: None,
        decision: None,
        lead: None,
    });
    Some(id)
}

/// The quote with its runs of spaces as one: two items are one only when they say the same,
/// letter for letter and symbol for symbol ("€50.00 to $54.25" is not "$50.00 to €54.25").
fn normal(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn list_item(line: &str) -> Option<&str> {
    let t = line.trim_start();
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = t.strip_prefix(marker) {
            return Some(rest.trim());
        }
    }
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 {
        if let Some(rest) = t[digits..]
            .strip_prefix(". ")
            .or_else(|| t[digits..].strip_prefix(") "))
        {
            return Some(rest.trim());
        }
    }
    None
}

/// A question that asks something, not a request in the form of one ("Can you …?",
/// "Please …?").
fn is_question(unit: &str) -> bool {
    const REQUESTS: &[&str] = &[
        "can you ",
        "could you ",
        "would you ",
        "will you ",
        "can we ",
        "could we ",
        "please ",
    ];
    let lower = unit
        .trim_start_matches(['*', '_', ' '])
        .to_lowercase()
        .replace("please, ", "please ");
    let request = REQUESTS
        .iter()
        .any(|r| lower.starts_with(r) || lower.starts_with(&format!("please {r}")));
    unit.trim_end_matches(['*', '_', ' ']).ends_with('?') && !request
}

/// Scans `chars` for quotes ('…', "…", `…`, “…”, ‘…’; an apostrophe inside a word is not
/// one, nor is an inch mark after a digit), leaving out the openers at `skip`: whether each character is inside a quote (the
/// marks count as inside), and the opener of a quote still open at the end.
fn scan_quotes(chars: &[char], skip: &BTreeSet<usize>) -> (Vec<bool>, Option<usize>) {
    let mut inside = Vec::with_capacity(chars.len());
    let mut open: Option<(usize, char)> = None;
    for (i, &c) in chars.iter().enumerate() {
        let prev_word = i > 0 && chars[i - 1].is_alphanumeric();
        let prev_digit = i > 0 && chars[i - 1].is_ascii_digit();
        let next_word = chars.get(i + 1).is_some_and(|n| n.is_alphanumeric());
        match open {
            Some((_, close)) => {
                if c == close && (close != '\'' || !next_word) {
                    open = None;
                }
                inside.push(true);
            }
            None => {
                let opens = match c {
                    // After a digit, '"' is an inch mark (13" screens), not a quote.
                    '"' if !prev_digit => Some(c),
                    '`' => Some(c),
                    '“' => Some('”'),
                    '‘' => Some('’'),
                    '\'' if !prev_word => Some('\''),
                    _ => None,
                };
                match opens.filter(|_| !skip.contains(&i)) {
                    Some(close) => {
                        open = Some((i, close));
                        inside.push(true);
                    }
                    None => inside.push(false),
                }
            }
        }
    }
    (inside, open.map(|(at, _)| at))
}

/// Whether each character of `chars` is inside a quote. A mark that opens no closed quote
/// (an apostrophe that starts a word) is not a quote.
fn in_quotes(chars: &[char]) -> Vec<bool> {
    let mut skip = BTreeSet::new();
    loop {
        match scan_quotes(chars, &skip) {
            (inside, None) => return inside,
            (_, Some(at)) => {
                skip.insert(at);
            }
        }
    }
}

/// The lines of `text` that can hold an ask, each with whether it is a list item. Headings,
/// lead-ins (a line that ends in a colon, "Constraints:") and fenced blocks are left out. A
/// line that ends inside a quote goes on with the next line, joined by the line break
/// ("…'€50.00 →" then "$54.25' …").
fn ask_lines(text: &str) -> Vec<(bool, String)> {
    ask_lines_led(text)
        .into_iter()
        .map(|(listed, body, _)| (listed, body))
        .collect()
}

/// [`ask_lines`], each with the lead-in line it follows: a list's items follow the lead-in
/// before the list, and the first paragraph line after a lead-in follows it ("…like this:"
/// then "`€50.00 → $54.25`").
fn ask_lines_led(text: &str) -> Vec<(bool, String, Option<String>)> {
    let fence = |t: &str| t.starts_with("```") || t.starts_with("~~~");
    // A heading is "#"s and a space ("## Notes"); "#42 must be fixed" is not one.
    let heading = |t: &str| {
        let rest = t.trim_start_matches('#');
        rest.len() < t.len() && rest.starts_with(' ')
    };
    let mut out = Vec::new();
    let mut lead: Option<String> = None;
    let mut listing = false;
    let mut fenced = false;
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let t = line.trim();
        if fence(t) {
            fenced = !fenced;
            continue;
        }
        if heading(t) {
            lead = None;
        }
        if fenced || t.is_empty() || heading(t) {
            continue;
        }
        let (listed, mut body) = match list_item(t) {
            Some(item) => (true, item.to_owned()),
            None => (false, t.to_owned()),
        };
        // A line of marks only ("* * *", "---") asks for nothing.
        if !body.chars().any(char::is_alphanumeric) {
            continue;
        }
        let chars: Vec<char> = body.chars().collect();
        if scan_quotes(&chars, &BTreeSet::new()).1.is_some() {
            let next = lines
                .peek()
                .map(|n| n.trim())
                .filter(|n| !n.is_empty() && !fence(n) && !heading(n) && list_item(n).is_none());
            if let Some(next) = next {
                body.push('\n');
                body.push_str(next);
                lines.next();
            }
        }
        if listed {
            listing = lead.is_some();
            out.push((listed, body, lead.clone()));
        } else if body.ends_with(':') {
            lead = Some(body);
            listing = false;
        } else {
            // The paragraph after a list under a lead-in does not follow that lead-in.
            let led = lead.take().filter(|_| !listing);
            listing = false;
            out.push((listed, body, led));
        }
    }
    out
}

/// A message's items: each list item whole, and each sentence of its prose, in the order
/// written (see [`ask_lines`]); questions, and clauses that leave things open, left out.
fn message_units(text: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for (listed, body, lead) in ask_lines_led(text) {
        if listed {
            if !is_question(&body) {
                out.extend(undeferred(&body, false).map(|u| (u, lead.clone())));
            }
        } else {
            let mut found = Vec::new();
            line_sentences(&body, &mut found);
            out.extend(
                found
                    .iter()
                    .filter_map(|u| undeferred(u, false))
                    .map(|u| (u, lead.clone())),
            );
        }
    }
    out
}

/// The sentences of `text` (see [`ask_lines`]; a list item's sentences too), questions left
/// out.
fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (_, body) in ask_lines(text) {
        line_sentences(&body, &mut out);
    }
    out
}

/// The sentences of one line, added to `out`. A sentence never ends inside a quote.
fn line_sentences(line: &str, out: &mut Vec<String>) {
    let chars: Vec<char> = line.chars().collect();
    let inside = in_quotes(&chars);
    let mut start = 0;
    for i in 0..chars.len() {
        let ends = !inside[i]
            && matches!(chars[i], '.' | '!' | '?')
            && chars.get(i + 1).is_none_or(|n| n.is_whitespace())
            && chars[i + 1..]
                .iter()
                .find(|n| !n.is_whitespace())
                .is_none_or(|n| n.is_uppercase() || matches!(n, '"' | '“' | '*' | '('));
        if ends {
            push_sentence(out, &chars[start..=i]);
            start = i + 1;
        }
    }
    if start < chars.len() {
        push_sentence(out, &chars[start..]);
    }
}

fn push_sentence(out: &mut Vec<String>, chars: &[char]) {
    let s: String = chars.iter().collect();
    let s = s.trim();
    if !s.is_empty() && !is_question(s) && s.chars().any(char::is_alphanumeric) {
        out.push(s.to_owned());
    }
}

/// The clauses of a sentence, split outside quotes at the commas, the semicolons, the dashes
/// and the words that turn to another thing: a " but " ("We don't need the PDF export but
/// please add CSV export."), or an " and " that starts a clause of its own ("… and we want
/// CSV export instead"). Each with the separator before it (`None` for the first).
fn clauses(sentence: &str) -> Vec<(Option<&'static str>, String)> {
    let chars: Vec<char> = sentence.chars().collect();
    let inside = in_quotes(&chars);
    let mut out = Vec::new();
    let mut sep = None;
    let mut current = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let at = |w: &str| {
            w.chars().enumerate().all(|(k, w)| {
                chars
                    .get(i + k)
                    .is_some_and(|c| c.to_ascii_lowercase() == w)
            })
        };
        let next = if inside[i] {
            None
        } else if c == ',' {
            Some((",", 1))
        } else if c == ';' {
            Some((";", 1))
        } else if c == '—' {
            Some(("—", 1))
        } else if c == '–' {
            Some(("–", 1))
        } else if at(" but ") {
            Some((" but", 4))
        } else if [
            " and we ",
            " and i ",
            " and you ",
            " and they ",
            " and please ",
            " and also ",
        ]
        .iter()
        .any(|w| at(w))
        {
            Some((" and", 4))
        } else {
            None
        };
        match next {
            Some((s, len)) => {
                out.push((sep, std::mem::take(&mut current)));
                sep = Some(s);
                i += len;
            }
            None => {
                current.push(c);
                i += 1;
            }
        }
    }
    out.push((sep, current));
    out
}

/// Clauses joined again as written, each but the first after its separator.
fn join_clauses(parts: &[&(Option<&'static str>, String)]) -> String {
    let mut out = String::new();
    for (sep, clause) in parts {
        match sep.filter(|_| !out.is_empty()) {
            Some(sep) => {
                out.push_str(sep);
                out.push_str(clause);
            }
            None => out.push_str(clause.trim_start()),
        }
    }
    out.trim_end_matches([',', ';', ' ']).trim().to_owned()
}

/// The sentence less its clauses that leave the decision open ("no preference on the rest");
/// `None` when every clause does. `answer`: it answers a question ([`source_is_silent`]).
fn undeferred(sentence: &str, answer: bool) -> Option<String> {
    let parts = clauses(sentence);
    let kept: Vec<&(Option<&'static str>, String)> = parts
        .iter()
        .filter(|(_, c)| !(defers(c) || (answer && source_is_silent(c))))
        .collect();
    if kept.len() == parts.len() {
        return Some(sentence.to_owned());
    }
    let out = join_clauses(&kept);
    out.chars().any(char::is_alphanumeric).then_some(out)
}

/// A clause that leaves the decision open instead of asking for something.
fn defers(sentence: &str) -> bool {
    let s = sentence.to_lowercase().replace('’', "'");
    const DEFERS: &[&str] = &[
        "i don't know",
        "i do not know",
        "don't know",
        "doesn't say",
        "does not say",
        "best judgment",
        "best judgement",
        "your judgment",
        "your judgement",
        "keep to the original request",
        "no preference",
        "up to you",
        "you decide",
        "your call",
    ];
    DEFERS.iter().any(|d| s.contains(d))
}

/// An answer's clause that says the request does not settle the question, and nothing else:
/// "the ticket doesn't specify that". The request itself is the subject ("the support ticket"
/// is something in the product) and nothing of substance follows the verb ("… so cap it at
/// 100"). When unsure it is kept as an ask: an extra ask is seen, a lost one is not. Never
/// read in a ticket or a message, where the same words report what is missing.
fn source_is_silent(clause: &str) -> bool {
    const SOURCES: &[&str] = &[
        "ticket",
        "issue",
        "request",
        "spec",
        "specification",
        "story",
        "description",
        "requirements",
    ];
    const SILENT: &[&str] = &["specify", "mention", "state", "define", "cover"];
    let lower = clause.to_lowercase().replace('’', "'");
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    let words = match words[..] {
        ["the" | "this" | "that" | "my" | "our", ..] => &words[1..],
        _ => &words[..],
    };
    let (source, verb, rest) = match words {
        [source, "doesn't" | "don't" | "didn't", verb, rest @ ..] => (source, verb, rest),
        [source, "does" | "do" | "did", "not", verb, rest @ ..] => (source, verb, rest),
        _ => return false,
    };
    SOURCES.contains(source)
        && SILENT.contains(verb)
        && matches!(rest, [] | ["that" | "it" | "this" | "anything"])
}

/// A clause that only acknowledges: every word of it thanks, agrees or praises ("OK",
/// "thanks a lot", "Awesome", "Looks great", "that works").
fn is_ack(clause: &str) -> bool {
    const ACKS: &[&str] = &[
        "ok",
        "okay",
        "thanks",
        "thank",
        "you",
        "very",
        "much",
        "a",
        "lot",
        "many",
        "again",
        "so",
        "really",
        "cheers",
        "yes",
        "yep",
        "yeah",
        "please",
        "no",
        "sure",
        "great",
        "good",
        "fine",
        "nice",
        "cool",
        "perfect",
        "awesome",
        "excellent",
        "brilliant",
        "lovely",
        "wonderful",
        "amazing",
        "fantastic",
        "all",
        "looks",
        "look",
        "sounds",
        "that",
        "this",
        "it",
        "works",
        "lgtm",
        "approved",
        "go",
        "ahead",
    ];
    clause
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .all(|w| ACKS.contains(&w.to_lowercase().as_str()))
}

/// A clause that sets what is wanted against what is not ("just CSV", "CSV only"): it says
/// something on its own, however short.
fn contrasts(clause: &str) -> bool {
    clause
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| matches!(w.to_lowercase().as_str(), "just" | "only"))
}

/// The items of a reply on a card: every sentence (less the clauses that leave things open,
/// and a sentence that only says "OK" or "Thanks"), each with what it does: asks for
/// something, says something is not wanted, or remarks on the document ("split task 3"). The
/// role is decided clause by clause: "We don't need the PDF export, but please add CSV
/// export." is a "not wanted" and an ask, each its own item. A clause too short to say
/// anything on its own ("as discussed", "thanks") goes with the one before it.
fn reply_units(text: &str) -> Vec<(String, Role)> {
    let mut out = Vec::new();
    for sentence in sentences(text) {
        let Some(sentence) = undeferred(&sentence, false) else {
            continue;
        };
        let parts = clauses(&sentence);
        if parts.iter().all(|(_, c)| is_ack(c)) {
            continue;
        }
        // A clause after " but" turns to what is wanted ("…, but CSV."): it stands alone.
        let own: Vec<Option<Role>> = parts
            .iter()
            .map(|(sep, c)| {
                let stands = terms(c).len() >= 2 || contrasts(c) || *sep == Some(" but");
                (!is_ack(c) && stands).then(|| role(c))
            })
            .collect();
        let mut last = own
            .iter()
            .flatten()
            .next()
            .copied()
            .unwrap_or_else(|| role(&sentence));
        let roles: Vec<Role> = own
            .into_iter()
            .map(|r| {
                last = r.unwrap_or(last);
                last
            })
            .collect();
        if roles.iter().all(|r| *r == roles[0]) {
            out.push((sentence, roles[0]));
            continue;
        }
        let mut i = 0;
        while i < parts.len() {
            let j = (i..parts.len())
                .find(|&j| roles[j] != roles[i])
                .unwrap_or(parts.len());
            let run: Vec<&(Option<&'static str>, String)> = parts[i..j].iter().collect();
            out.push((join_clauses(&run), roles[i]));
            i = j;
        }
    }
    out
}

/// Words that say the person does not want something, after a negation ("we don't need").
const NOT_WANTED_VERBS: &[&str] = &[
    "need",
    "want",
    "support",
    "build",
    "add",
    "implement",
    "include",
    "ship",
    "deliver",
];
/// Negations before one of [`NOT_WANTED_VERBS`].
const NEGATIONS: &[&str] = &[
    "don't",
    "dont",
    "do not",
    "doesn't",
    "does not",
    "won't",
    "will not",
    "shouldn't",
    "should not",
    "never",
];
/// Phrases that say something is not wanted.
const NOT_WANTED: &[&str] = &[
    "not in scope",
    "out of scope",
    "out-of-scope",
    "outside the scope",
    "not needed",
    "isn't needed",
    "is not needed",
    "no need for",
    "not wanted",
    "leave out",
];

/// Words after which a negated "not wanted" turns into keeping something: "don't ship
/// without the audit log", "I don't want to lose the undo button".
const REMOVES: &[&str] = &[
    "without", "lose", "losing", "drop", "dropping", "remove", "removing", "cut", "miss",
    "missing", "lack", "lacking", "skip", "skipping", "break", "breaking",
];

/// What a clause of a reply does: remarks on a document when it names a part of one
/// ("task 3", "TC-2") or edits one (split, rename, reorder), though not a part of the
/// product ("step 2 of the checkout"); says something is not wanted ("not in scope", "we
/// don't need …", "don't support …"); otherwise asks for it.
fn role(sentence: &str) -> Role {
    let lower = sentence.to_lowercase().replace('’', "'");
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    // The part word at `i` names a part of a document, unless what follows makes it a part
    // of something else: "step 2 of the checkout", "the steps in the checkout wizard".
    let of_document = |i: usize| {
        let mut j = i + 1;
        if words
            .get(j)
            .is_some_and(|w| w.chars().all(|c| c.is_ascii_digit()))
        {
            j += 1;
        }
        if !words
            .get(j)
            .is_some_and(|w| matches!(*w, "of" | "in" | "on" | "for" | "from"))
        {
            return true;
        }
        words[j + 1..]
            .iter()
            .find(|w| !matches!(**w, "the" | "a" | "an" | "this" | "our" | "your"))
            .is_none_or(|w| {
                matches!(
                    *w,
                    "plan"
                        | "spec"
                        | "requirements"
                        | "document"
                        | "doc"
                        | "list"
                        | "test"
                        | "tests"
                        | "design"
                        | "brief"
                )
            })
    };
    let names_part = words.windows(2).enumerate().any(|(i, w)| {
        matches!(w[0], "task" | "tasks" | "step" | "steps" | "case")
            && w[1].chars().all(|c| c.is_ascii_digit())
            && of_document(i)
    }) || words.iter().any(|w| {
        ["tc-", "task-", "step-"].iter().any(|p| {
            w.strip_prefix(p)
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        })
    });
    let edits = ["split", "rename", "reorder", "renumber", "merge"]
        .iter()
        .any(|v| words.contains(v))
        && words.iter().enumerate().any(|(i, w)| {
            matches!(
                *w,
                "task" | "tasks" | "plan" | "step" | "steps" | "test" | "tests"
            ) && of_document(i)
        });
    if names_part || edits {
        return Role::Remark;
    }
    let spaced = format!(" {} ", words.join(" "));
    // "Don't leave out the undo button" keeps it: a negation right before the words that
    // say "not wanted", over any adverb or "to", turns them round ("we can't leave out", "do
    // not ever leave out", "make sure not to leave out").
    let turned = |at: usize| {
        spaced[..at]
            .split_whitespace()
            .rev()
            .find(|w| !matches!(*w, "ever" | "really" | "just" | "even" | "actually" | "to"))
            .is_some_and(|w| {
                matches!(w, "not" | "no" | "never" | "cannot" | "dont") || w.ends_with("n't")
            })
    };
    // So does a word that takes something away, right after them: "don't ship without …",
    // "don't want to lose …".
    let kept = |end: usize| {
        spaced[end..]
            .split_whitespace()
            .take(3)
            .any(|w| REMOVES.contains(&w))
    };
    let found = |phrase: &str| {
        let phrase = format!(" {phrase} ");
        spaced
            .match_indices(&phrase)
            .any(|(at, _)| !turned(at) && !kept(at + phrase.len() - 1))
    };
    let negated = NEGATIONS
        .iter()
        .any(|n| NOT_WANTED_VERBS.iter().any(|v| found(&format!("{n} {v}"))));
    if negated || NOT_WANTED.iter().any(|p| found(p)) {
        Role::Exclusion
    } else {
        Role::Ask
    }
}

/// How much a reply that says something is not wanted is about `item` (see [`about`]), with
/// the words that say so left out.
fn excludes(sentence: &str, item: &Item) -> Option<(bool, usize, usize)> {
    let mut clause = format!(" {} ", sentence.to_lowercase().replace('’', "'"));
    for phrase in NOT_WANTED.iter().chain(NEGATIONS).chain(NOT_WANTED_VERBS) {
        clause = clause.replace(&format!(" {phrase} "), " ");
    }
    about(&clause, item)
}

/// Adds what the person's reply on `card` says to `ledger`, each sentence an item traced to
/// the card (see [`SourceKind::Reply`]). A sentence that says something is not wanted is
/// recorded, never built, and proposes dropping the live item it is most about: the person
/// keeps or drops that one on its card. The new item ids.
fn apply_reply(ledger: &mut Ledger, card: &str, text: &str) -> Vec<String> {
    let mut added = Vec::new();
    for (quote, role) in reply_units(text) {
        let Some(id) = push_item(ledger, card, SourceKind::Reply, quote.clone(), role) else {
            continue;
        };
        added.push(id);
        if role != Role::Exclusion {
            continue;
        }
        let scores: Vec<(String, (bool, usize, usize))> = ledger
            .live()
            .into_iter()
            .filter_map(|i| excludes(&quote, i).map(|s| (i.id.clone(), s)))
            .collect();
        let Some(best) = scores.iter().map(|(_, s)| *s).max() else {
            continue;
        };
        for (hit, _) in scores.into_iter().filter(|(_, s)| *s == best) {
            if let Some(item) = ledger
                .items
                .iter_mut()
                .find(|i| i.id == hit && i.decision.is_none())
            {
                item.proposed_drop = Some(quote.clone());
                item.proposed_by = Some(card.to_owned());
            }
        }
    }
    added
}

// ---------------------------------------------------------------------------------------
// Checking a document against the list.

const STOPWORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "with",
    "that",
    "this",
    "from",
    "into",
    "onto",
    "are",
    "was",
    "were",
    "will",
    "would",
    "should",
    "can",
    "could",
    "must",
    "not",
    "but",
    "its",
    "it's",
    "their",
    "them",
    "they",
    "there",
    "then",
    "than",
    "per",
    "via",
    "has",
    "have",
    "had",
    "been",
    "being",
    "any",
    "all",
    "each",
    "every",
    "our",
    "your",
    "you",
    "who",
    "what",
    "when",
    "which",
    "while",
    "also",
    "too",
    "only",
    "just",
    "out",
    "scope",
    "supported",
    "support",
    "change",
    "work",
    "page",
    "approved",
    "requirements",
    "requirement",
    "is",
    "be",
    "to",
    "of",
    "in",
    "on",
    "at",
    "a",
    "an",
    "or",
    "as",
    "by",
    "so",
    "no",
    "yes",
];

fn stem(word: &str) -> String {
    let mut w = word.to_owned();
    for suffix in ["ings", "ing", "ed", "es", "s"] {
        if w.len() > suffix.len() + 2 && w.ends_with(suffix) {
            w.truncate(w.len() - suffix.len());
            break;
        }
    }
    if w.len() > 3 && w.ends_with('e') {
        w.pop();
    }
    w
}

/// The words that carry meaning, stemmed.
fn terms(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| (w.len() >= 3 || w.chars().all(|c| c.is_ascii_digit())) && !w.is_empty())
        .filter(|w| !STOPWORDS.contains(&w.as_str()))
        .map(|w| stem(&w))
        .collect()
}

/// Phrases that say part of the request will not be delivered.
const LEAVES_OUT: &[&str] = &[
    "not supported",
    "unsupported",
    "isn't supported",
    "aren't supported",
    "no support for",
    "out of scope",
    "out-of-scope",
    "not in scope",
    "outside the scope",
    "outside of the scope",
    "not part of this",
    "not included",
    "left out",
    "not implemented",
    "won't implement",
    "will not implement",
    "not be built",
    "won't be built",
    "won't be supported",
    "will not be supported",
    "deferred",
];

/// Whether "unsupported" at this place describes input the program refuses ("rejects an
/// unsupported currency with 400"), not something left out: the word is followed by the
/// thing it describes and no list ("unsupported features: …" still leaves them out). Tabby
/// i29n: a test spec case "rejects USD with non-empty rate and unsupported currencies
/// (ASK-10, ASK-11, ASK-17, ASK-31)" sent the brief back for dropping those four items.
fn names_what_is_refused(after: &str, phrase: &str) -> bool {
    if phrase != "unsupported" {
        return false;
    }
    let starts_word =
        after.starts_with(' ') && after.trim_start().starts_with(|c: char| c.is_alphabetic());
    starts_word && list_after(after).is_none()
}

/// The list a left-out phrase heads: what follows a colon that comes right after the phrase
/// ("Not supported: A, B", "Out of scope, per the approved requirements: A"), within five
/// words. A colon further on
/// starts something else: "… unsupported currency … Decisions settled here: (1) …" is not a
/// list of what is left out.
fn list_after(after: &str) -> Option<&str> {
    let (lead, list) = after.split_once(':')?;
    let words = lead
        .split_whitespace()
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .count();
    (words <= 5 && !lead.contains(['(', ')', '.', ';'])).then_some(list)
}

/// The sentences of `text`, with a paragraph's wrapped lines joined first (a list item, a
/// heading, a table row or a blank line starts a new paragraph).
fn prose_sentences(text: &str) -> Vec<String> {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        let t = line.trim();
        let starts_new =
            t.is_empty() || t.starts_with('#') || t.starts_with('|') || list_item(t).is_some();
        if starts_new && !current.is_empty() {
            paragraphs.push(std::mem::take(&mut current));
        }
        if !t.is_empty() {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(t);
        }
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }
    let mut out = Vec::new();
    for p in paragraphs {
        let chars: Vec<char> = p.chars().collect();
        let mut start = 0;
        for i in 0..chars.len() {
            let ends = matches!(chars[i], '.' | ';' | '!' | '?')
                && chars.get(i + 1).is_none_or(|n| n.is_whitespace());
            if ends {
                out.push(
                    chars[start..=i]
                        .iter()
                        .collect::<String>()
                        .trim()
                        .to_owned(),
                );
                start = i + 1;
            }
        }
        if start < chars.len() {
            out.push(chars[start..].iter().collect::<String>().trim().to_owned());
        }
    }
    out.retain(|s| !s.is_empty());
    out
}

/// The clauses of `text` that say something will not be delivered, around a [`LEAVES_OUT`]
/// phrase: each entry of a list that follows the phrase after a colon; otherwise the part of
/// the sentence between colons that holds the phrase, the part after its last comma, and the
/// parenthesis it sits in. A clause is matched against the items on its own, so a narrower
/// one finds what a long sentence hides. The whole sentence comes first when it names an item
/// that no clause of it does ("Note on ASK-1: freeing the room is not supported").
fn left_out_clauses(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for sentence in prose_sentences(text) {
        let clauses = sentence_clauses(&sentence);
        if !clauses.is_empty()
            && names_an_item(&sentence)
            && !clauses.iter().any(|c| names_an_item(c))
        {
            out.push(sentence);
        }
        out.extend(clauses);
    }
    out
}

/// Whether `text` holds an asked item's id ("ASK-3").
fn names_an_item(text: &str) -> bool {
    let upper = text.to_uppercase();
    upper.match_indices("ASK-").any(|(at, id)| {
        upper[at + id.len()..].starts_with(|c: char| c.is_ascii_digit())
            && !upper[..at].ends_with(|c: char| c.is_alphanumeric() || c == '-')
    })
}

/// The clauses of one sentence for [`left_out_clauses`].
fn sentence_clauses(sentence: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = sentence.to_lowercase();
    let Some((at, phrase)) = LEAVES_OUT
        .iter()
        .flat_map(|p| lower.match_indices(p).map(|(at, _)| (at, *p)))
        .filter(|(at, p)| !names_what_is_refused(&lower[at + p.len()..], p))
        .min_by_key(|(at, _)| *at)
    else {
        return out;
    };
    // `to_lowercase` can change byte lengths, one character growing where another
    // shrinks: the offsets hold only where the sentence has the phrase at the same place.
    // Fall back to the whole sentence otherwise.
    let same_place = sentence
        .get(at..at + phrase.len())
        .is_some_and(|s| s.to_lowercase() == phrase);
    if lower.len() != sentence.len() || !same_place {
        return vec![sentence.to_owned()];
    }
    let before = &sentence[..at];
    let after = &sentence[at + phrase.len()..];
    if let Some(list) = list_after(after) {
        out.extend(
            list.split([',', ';'])
                .flat_map(|p| p.split(" and "))
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_owned),
        );
        return out;
    }
    let said = &sentence[at..at + phrase.len()];
    let head = before.rsplit_once(':').map_or(before, |(_, h)| h);
    let tail = after.split_once(':').map_or(after, |(t, _)| t);
    out.push(format!("{head}{said}{tail}").trim().to_owned());
    if let Some((_, inner)) = head.rsplit_once('(').filter(|(_, i)| !i.contains(')')) {
        let closing = tail.split(')').next().unwrap_or_default();
        out.push(format!("{inner}{said}{closing}").trim().to_owned());
    }
    if let Some((_, last)) = head.rsplit_once(',') {
        out.push(format!("{last}{said}{tail}").trim().to_owned());
    }
    out
}

/// Whether `id` appears in `text` as a whole word (`ASK-3`, not `ASK-30`).
fn cites(text: &str, id: &str) -> bool {
    let upper = text.to_uppercase();
    let id = id.to_uppercase();
    upper.match_indices(&id).any(|(at, _)| {
        let before = upper[..at].chars().next_back();
        let after = upper[at + id.len()..].chars().next();
        before.is_none_or(|c| !c.is_alphanumeric() && c != '-')
            && after.is_none_or(|c| !c.is_ascii_digit())
    })
}

/// How much `clause` is about `item`, highest first: naming the item's id beats everything;
/// otherwise the number of words they share, when most of the clause's words are the item's
/// (at least two, and at least three in five), then how much of the item those words are, in
/// thousandths. None when the clause is not about the item.
fn about(clause: &str, item: &Item) -> Option<(bool, usize, usize)> {
    if cites(clause, &item.id) {
        return Some((true, 0, 0));
    }
    // The words that say it is left out are not what it is about.
    let mut clause = clause.to_lowercase();
    for phrase in LEAVES_OUT {
        clause = clause.replace(phrase, " ");
    }
    // "Currencies other than USD, EUR and GBP" leaves out everything except what it names,
    // so the words after "other than" are what is kept, not what it is about.
    let kept = without_kept(&clause);
    // What is left after the kept part is cut is a broad kind ("editing expense fields" from
    // "Editing expense fields other than rate"): it is about an item only when it says most
    // of the item. Tabby i29n: that clause sent the requirements back for dropping "`POST
    // /api/groups/:id/expenses` takes two optional fields" over the words "expense fields".
    let broad = kept != clause;
    let c = terms(&kept);
    let own = terms(&item.quote);
    let shared = c.intersection(&own).count();
    (shared >= 2 && shared * 5 >= c.len() * 3 && (!broad || shared * 2 >= own.len()))
        .then(|| (false, shared, shared * 1000 / own.len()))
}

/// Words that introduce what a left-out clause keeps: "anything other than X", "all
/// formats except X". The rest of the clause, up to the end of its sentence, is cut.
const KEEPS: &[&str] = &[
    "other than ",
    "except for ",
    "except ",
    "apart from ",
    "besides ",
    "beyond ",
    "aside from ",
];

/// `clause` without what it says is kept (see [`KEEPS`]).
fn without_kept(clause: &str) -> String {
    let Some(at) = KEEPS.iter().filter_map(|k| clause.find(k)).min() else {
        return clause.to_owned();
    };
    let rest = &clause[at..];
    let end = rest.find(['.', ';', '\n']).map_or(clause.len(), |e| at + e);
    format!("{} {}", &clause[..at], &clause[end..])
}

/// A live item some clause of a document may leave out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut<'a> {
    pub item: &'a Item,
    pub clause: String,
    /// The clause names the item's id. Otherwise they only share words, which says nothing
    /// certain: the writer (or the completion check) is asked, and no card comes of it.
    pub by_id: bool,
}

/// Each live item a clause of `text` (or a line of `scope_lines`, the document's own out of
/// scope list) may leave out, with that clause: the first one that names the item, or else
/// every one that shares its words, so each can be asked about. A clause names one thing: it
/// counts against the item it is most about (see [`about`]), not every item that shares a
/// couple of its words.
pub fn contradictions<'a>(
    ledger: &'a Ledger,
    text: &str,
    scope_lines: &[String],
) -> Vec<LeftOut<'a>> {
    let mut clauses = left_out_clauses(text);
    for line in scope_lines {
        clauses.push(line.clone());
        clauses.extend(left_out_clauses(line));
    }
    let live = ledger.live();
    let mut hits: BTreeMap<&str, Vec<LeftOut>> = BTreeMap::new();
    for clause in clauses.iter().map(|c| c.trim()) {
        let scores: Vec<(&Item, (bool, usize, usize))> = live
            .iter()
            .filter_map(|i| about(clause, i).map(|s| (*i, s)))
            .collect();
        let Some(best) = scores.iter().map(|(_, s)| *s).max() else {
            continue;
        };
        for (item, _) in scores.into_iter().filter(|(_, s)| *s == best) {
            let found = hits.entry(item.id.as_str()).or_default();
            // A narrower or wider clause of a sentence already found is the same line.
            let seen = found
                .iter()
                .any(|f| f.clause.contains(clause) || clause.contains(&f.clause));
            if best.0 && !found.iter().any(|f| f.by_id) {
                found.clear();
            } else if seen || found.iter().any(|f| f.by_id) {
                continue;
            }
            found.push(LeftOut {
                item,
                clause: clause.to_owned(),
                by_id: best.0,
            });
        }
    }
    live.into_iter()
        .filter_map(|i| hits.remove(i.id.as_str()))
        .flatten()
        .collect()
}

/// The asked items each acceptance criterion of a requirements document delivers (its
/// `[asks ASK-1, ASK-2]` suffix).
pub fn criteria_asks(document: &str) -> BTreeMap<String, Vec<String>> {
    crate::done_gates::acceptance_criteria(document)
        .into_iter()
        .map(|c| {
            let asks = c
                .text
                .rsplit_once("[asks ")
                .map(|(_, rest)| {
                    rest.trim_end_matches(|ch: char| ch == ']' || ch == '.' || ch.is_whitespace())
                        .split(',')
                        .map(|a| a.trim().to_uppercase())
                        .filter(|a| !a.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            (c.id, asks)
        })
        .collect()
}

/// Asked item ids (`ASK-n`) cited under `## Checks a person must run` in `document` whose
/// recorded check passes [`crate::completion::is_eligible_person_check`] AND whose actual ask
/// quote in `ledger` passes [`crate::completion::is_pure_external_ask_quote`]. Fails closed on
/// misclassified repo-implementable asks and mixed repo+external asks.
pub fn eligible_person_check_asks(ledger: &Ledger, document: &str) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for check in crate::requirements::stages::parsed_person_checks(document) {
        for ask_id in check.asks {
            let Some(item) = ledger.items.iter().find(|i| i.id == ask_id && i.live()) else {
                continue;
            };
            if crate::completion::is_pure_external_ask_quote(&item.quote, &check.dependency) {
                ids.insert(ask_id);
            }
        }
    }
    ids
}

/// The live items `text` names neither directly nor through an acceptance criterion that
/// delivers them (`criteria` from [`criteria_asks`]).
pub fn uncovered<'a>(
    ledger: &'a Ledger,
    text: &str,
    criteria: &BTreeMap<String, Vec<String>>,
) -> Vec<&'a Item> {
    let via_criteria: BTreeSet<&str> = criteria
        .iter()
        .filter(|(ac, _)| cites(text, ac))
        .flat_map(|(_, asks)| asks.iter().map(String::as_str))
        .collect();
    ledger
        .live()
        .into_iter()
        .filter(|i| !cites(text, &i.id) && !via_criteria.contains(i.id.as_str()))
        .collect()
}

/// Every string in a document body, one per line, but for a list of things to avoid (a design
/// brief's `avoid`): all it names is ruled out, so none of it asks for a string in another form.
fn body_text_but_avoids(body: &Value) -> String {
    let mut body = body.clone();
    fn drop_avoids(v: &mut Value) {
        match v {
            Value::Array(a) => a.iter_mut().for_each(drop_avoids),
            Value::Object(o) => {
                o.retain(|k, _| !k.eq_ignore_ascii_case("avoid"));
                o.values_mut().for_each(drop_avoids);
            }
            _ => {}
        }
    }
    drop_avoids(&mut body);
    body_text(&body)
}

/// Every string in a document body, one per line.
pub fn body_text(body: &Value) -> String {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) => out.push(s.clone()),
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            Value::Object(o) => o.values().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(body, &mut out);
    out.join("\n")
}

fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

/// The violations of a lifecycle document: the plan must deliver every live item (by its id or
/// a criterion that lists it); the plan, the test specification and the design brief must not
/// say, naming its id, that one is out of scope or not supported (a line that only shares its
/// words is [`unclear_violations`]); the test specification and the design brief write each
/// exact string the person or a criterion gave as given (see [`exact_changes`]).
pub fn document_violations(
    ledger: &Ledger,
    document_type: DocumentTypeKey,
    body: &Value,
    requirements: Option<&str>,
) -> Vec<Violation> {
    // The plan must deliver every item (through the criteria its acceptance tests name, or by
    // id); the test specification binds cases to the plan's tasks, and the design brief shapes
    // them, so those two must only not call an item out of scope or not supported.
    let covers = document_type == DocumentTypeKey::Plan;
    if !covers
        && !matches!(
            document_type,
            DocumentTypeKey::TestSpec | DocumentTypeKey::UxSpec
        )
    {
        return Vec::new();
    }
    let text = body_text(body);
    let mut out: Vec<Violation> = contradictions(ledger, &text, &[])
        .into_iter()
        .filter(|l| l.by_id)
        .map(|LeftOut { item, clause, .. }| {
            Violation::new(
                CONTRADICTED,
                String::new(),
                format!(
                    "the document says \"{}\", but the person asked for {}. Only the person drops an asked item: deliver it, and do not call it out of scope or not supported.",
                    clip(&clause, 300),
                    item.line()
                ),
                true,
            )
        })
        .collect();
    // The design brief and the test specification write each exact string as given.
    if document_type != DocumentTypeKey::Plan {
        let given = exact_given(ledger, requirements);
        let tests = document_type == DocumentTypeKey::TestSpec;
        // Tabby i20t: the brief's `avoid` list held "Non-breaking or thin spaces around '→' in
        // the amount text", which keeps the given string; read as plain text it asked for
        // another space, and a repair round (1m39s) rewrote a brief that was right.
        let text = body_text_but_avoids(body);
        out.extend(exact_changes(&given, &text, tests).into_iter().map(|(exact, origin, said)| {
            Violation::new(
                EXACT_CHANGED,
                String::new(),
                format!(
                    "{origin} gives the exact string \"{exact}\", character for character, but the document says \"{}\". Write it exactly as given (the same spaces, quotes and symbols), and compare it exactly in tests: no normalising, trimming or loose matching.",
                    clip(&said, 300)
                ),
                true,
            )
        }));
    }
    if covers {
        let criteria = requirements.map(criteria_asks).unwrap_or_default();
        let manual = requirements
            .map(|doc| eligible_person_check_asks(ledger, doc))
            .unwrap_or_default();
        let delivered_by_criteria: BTreeSet<&str> =
            criteria.values().flatten().map(String::as_str).collect();
        out.extend(
            uncovered(ledger, &text, &criteria)
                .into_iter()
                .filter(|item| {
                    // Purely person-only external checks recorded in requirements never require a
                    // coding task in the plan.
                    !(manual.contains(item.id.as_str())
                        && !delivered_by_criteria.contains(item.id.as_str()))
                })
                .map(|item| {
                    Violation::new(
                        MISSING,
                        String::new(),
                        format!(
                            "nothing in the document delivers {}. Name {} (or an acceptance criterion that lists it) in the task or test that delivers it.",
                            item.line(),
                            item.id
                        ),
                        true,
                    )
                }),
        );
    }
    out
}

/// The lines of a plan, test specification or design brief that say something is out of scope
/// or not supported in words an asked item shares, without naming its id. These documents have
/// no out of scope list to name the item in, so the caller sends one back for them once at
/// most: the writer delivers the item or keeps the line, and that answer stands.
pub fn unclear_violations(
    ledger: &Ledger,
    document_type: DocumentTypeKey,
    body: &Value,
) -> Vec<Violation> {
    if !matches!(
        document_type,
        DocumentTypeKey::Plan | DocumentTypeKey::TestSpec | DocumentTypeKey::UxSpec
    ) {
        return Vec::new();
    }
    contradictions(ledger, &body_text(body), &[])
        .into_iter()
        .filter(|l| !l.by_id)
        .map(|LeftOut { item, clause, .. }| {
            Violation::new(
                UNCLEAR,
                String::new(),
                format!(
                    "the document says \"{}\", and the person asked for {}. If that line leaves the item out, deliver the item and remove the line: only the person drops an asked item. If the line is about something else, keep it.",
                    clip(&clause, 300),
                    item.line()
                ),
                true,
            )
        })
        .collect()
}

/// One entry of the requirements' out of scope list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeLine {
    pub text: String,
    /// The asked items the writer says this line leaves out; empty when it says none. An id in
    /// `text` counts as left out as well, whatever this says. None
    /// when the entry does not say (a plain string, as every version before 0.1.74 reads).
    pub drops: Option<Vec<String>>,
}

/// An asked item the requirements leave out, or may leave out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem<'a> {
    pub item: &'a Item,
    /// What the document says instead.
    pub says: String,
    /// No criterion delivers the item, or the document names it as left out: the person
    /// decides if a repair round does not fix it. Otherwise a line only shares its words.
    pub left_out: bool,
}

/// `document` without the `[asks ASK-1]` its criteria and person checks end with: those ids
/// name what the line delivers, not what it leaves out.
fn without_asks(document: &str) -> String {
    document
        .lines()
        .map(|l| l.rsplit_once("[asks ").map_or(l, |(said, _)| said))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a requirements document does wrong with the asked items: each live item with no
/// criterion (or eligible person check) that lists it, each one its out of scope list or a
/// sentence names as left out, and each one a line only shares words with. `document` is the
/// text without its out of scope list, which `scope` gives.
pub fn requirements_problems<'a>(
    ledger: &'a Ledger,
    document: &str,
    scope: &[ScopeLine],
) -> Vec<Problem<'a>> {
    let live = ledger.live();
    let mut problems: Vec<Problem> = Vec::new();
    for item in &live {
        let named = scope.iter().find(|l| {
            // An id in the line's own words wins over a `drops` that does not list it.
            l.drops.as_ref().is_some_and(|d| d.contains(&item.id)) || cites(&l.text, &item.id)
        });
        if let Some(line) = named {
            problems.push(Problem {
                item,
                says: line.text.clone(),
                left_out: true,
            });
        }
    }
    let unsaid: Vec<String> = scope
        .iter()
        .filter(|l| l.drops.is_none())
        .map(|l| l.text.clone())
        .collect();
    for l in contradictions(ledger, &without_asks(document), &unsaid) {
        match problems.iter_mut().find(|p| p.item.id == l.item.id) {
            Some(p) if p.left_out => {}
            // Every line it may be about, so the writer answers for all of them at once.
            Some(p) => p.says.push_str(&format!("\", \"{}", l.clause)),
            None => problems.push(Problem {
                item: l.item,
                says: l.clause,
                left_out: l.by_id,
            }),
        }
    }
    // A criterion that says something is not delivered, and lists the item it is about.
    for line in document.lines() {
        let Some((said, asks)) = line.rsplit_once("[asks ") else {
            continue;
        };
        let Some(clause) = left_out_clauses(said).into_iter().next() else {
            continue;
        };
        for item in live.iter().filter(|i| cites(asks, &i.id)) {
            if !problems.iter().any(|p| p.item.id == item.id) {
                problems.push(Problem {
                    item,
                    says: clause.clone(),
                    left_out: false,
                });
            }
        }
    }
    let criteria = criteria_asks(document);
    let manual = eligible_person_check_asks(ledger, document);
    let delivered: BTreeSet<&str> = criteria
        .values()
        .flatten()
        .map(String::as_str)
        .chain(manual.iter().map(String::as_str))
        .collect();
    for item in live {
        if delivered.contains(item.id.as_str()) {
            continue;
        }
        let nothing = "no acceptance criterion delivers it";
        match problems.iter_mut().find(|p| p.item.id == item.id) {
            Some(p) if p.left_out => {}
            // The line may be about something else, so it is quoted next to the reason.
            Some(p) => {
                p.says = format!("{nothing} (they also say \"{}\")", clip(&p.says, 300));
                p.left_out = true;
            }
            None => problems.push(Problem {
                item,
                says: nothing.to_owned(),
                left_out: true,
            }),
        }
    }
    problems.sort_by_key(|p| ledger.items.iter().position(|x| x.id == p.item.id));
    problems
}

/// The retry note for a requirements document that leaves items out, or may.
pub fn retry_note(problems: &[Problem]) -> String {
    let lines: Vec<String> = problems
        .iter()
        .map(|p| {
            let (item, says) = (p.item.line(), clip(&p.says, 400));
            if p.left_out {
                format!("{item} — the document: {says}")
            } else {
                format!("{item} — a line may leave it out: \"{says}\"")
            }
        })
        .collect();
    let mut note = format!(
        "{RETRY_NOTE} {}. Give each one at least one acceptance criterion that lists its id in \"asks\", and never put an asked item, or part of one, in outOfScope. Only the person drops an asked item; if one truly cannot be built, say why in an outOfScope entry that names it in \"drops\", and Tamma asks the person.",
        lines.join("; ")
    );
    if problems.iter().any(|p| !p.left_out) {
        note.push_str(" A line that may leave an item out: if it does, deliver the item and remove the line. If it is about something else, keep it; in outOfScope write it as {\"description\": \"the line\", \"drops\": []}, without an asked item's id in the line.");
    }
    note
}

/// Each delivered line that says, or may say, a live item is not delivered: the added lines of a diff
/// (the delivered SPEC.md, README, code comments), or a delivered document's text.
pub fn delivered_contradictions<'a>(ledger: &'a Ledger, delivered: &str) -> Vec<LeftOut<'a>> {
    let added: String = if delivered
        .lines()
        .any(|l| l.starts_with("+++ ") || l.starts_with("diff --git"))
    {
        delivered
            .lines()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
            .map(|l| &l[1..])
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        delivered.to_owned()
    };
    contradictions(ledger, &added, &[])
}

// ---------------------------------------------------------------------------------------
// Exact strings.

/// The longest quoted text taken as an exact string. A longer one is named where the person
/// and the completion check see it ([`Ledger::brief`], [`Item::exact_note`]), not checked.
pub const EXACT_MAX: usize = 200;

const QUOTE_PAIRS: &[(char, char)] =
    &[('\'', '\''), ('"', '"'), ('`', '`'), ('“', '”'), ('‘', '’')];

/// What `text` quotes in '…', "…", `…`, “…” or ‘…’ (an apostrophe inside a word is not a
/// quote) when it holds a symbol or a digit: the shape of something shown or sent
/// ("€50.00 → $54.25", "1.085"), not a word in quotes. Any length.
fn quoted(text: &str, any_shape: bool) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let opens = QUOTE_PAIRS
            .iter()
            .find(|(o, _)| *o == chars[i])
            .map(|(_, c)| *c);
        let after_word = i > 0 && chars[i - 1].is_alphanumeric();
        let Some(close) = opens.filter(|_| !after_word) else {
            i += 1;
            continue;
        };
        let end = (i + 1..chars.len())
            .find(|&j| chars[j] == close && chars.get(j + 1).is_none_or(|n| !n.is_alphanumeric()));
        let Some(end) = end else {
            i += 1;
            continue;
        };
        let inner: String = chars[i + 1..end].iter().collect();
        let shaped = inner.chars().any(|c| {
            c.is_ascii_digit()
                || (!c.is_alphanumeric()
                    && !c.is_whitespace()
                    && !matches!(c, '-' | '\'' | ',' | '.'))
        });
        // A quote wrapped onto the next line is one quote; one that runs on longer is not.
        if (shaped || any_shape)
            && !is_template(&inner)
            && inner.chars().count() >= 2
            && inner.matches('\n').count() <= 1
            && !out.contains(&inner)
        {
            out.push(inner);
        }
        i = end + 1;
    }
    out
}

/// Whether `text` is a wildcard glob pattern (`notify.*`, `/api/*`, `event:*`, `room-*`,
/// `*.csv`) rather than a literal string a program prints verbatim. Formulas (`=B2*C2`) and
/// multiplication expressions (`amount * rate`) are not globs.
fn is_wildcard_glob(text: &str) -> bool {
    let t = text.trim();
    if t.bytes().any(|b| b.is_ascii_whitespace()) {
        return false;
    }
    if let Some(ext) = t.strip_prefix("*.") {
        return !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphanumeric());
    }
    let Some(stem) = t.strip_suffix('*') else {
        return false;
    };
    // A separator right before the `*`, after a word character: `notify.*`, `/api/*`, `room-*`.
    // Require at least one ASCII alphanumeric in `stem` so punctuation-only forms like `--*`
    // are not treated as globs.
    stem.bytes().any(|b| b.is_ascii_alphanumeric())
        && match stem.as_bytes() {
            [.., prev, b'.' | b'/' | b':' | b'_' | b'-'] => {
                prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'-')
            }
            _ => false,
        }
}

/// Whether `text` is a pattern for many strings, not one: an ellipsis ("…" or "...") after a
/// symbol, a digit, a space or the start holds the place of a value ("€… → $…"), or a wildcard
/// glob (`notify.*`, `*.csv`). An ellipsis after a letter ("Saving…") is part of the text.
/// Tabby i20t: AC-29's "€… → $…" was checked as a string to show, though no page could ever
/// show it.
fn is_pattern(text: &str) -> bool {
    is_wildcard_glob(text)
        || [
            text.match_indices('…').collect::<Vec<_>>(),
            text.match_indices("...").collect(),
        ]
        .concat()
        .into_iter()
        .any(|(at, _)| !text[..at].ends_with(char::is_alphabetic))
}

/// Whether quoted text is a format with named placeholders ("<CURRENCY> <amount with two
/// decimals>"), not a string shown as written: no program prints the placeholder itself, so no
/// test can hold it. A placeholder is `<…>` around a name of letters, digits, spaces, `_` or
/// `-` that starts with a letter and has a space or `_` or no lower-case letter in it; an HTML
/// tag (`<b>`, `<br/>`, `<a href="x">`) is not one. Tabby i15t: AC-18's
/// "<CURRENCY> <amount with two decimals>" failed the exact-strings check twice (26 minutes).
fn is_template(text: &str) -> bool {
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('>') else {
            return false;
        };
        let name = &after[..close];
        let placeholder = name.chars().next().is_some_and(char::is_alphabetic)
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-'))
            && (name.contains([' ', '_']) || !name.chars().any(char::is_lowercase));
        if placeholder {
            return true;
        }
        rest = &after[close + 1..];
    }
    false
}

/// Quoted text too long to be a string to show: over [`EXACT_MAX`] characters.
fn is_quote(q: &str) -> bool {
    q.chars().count() > EXACT_MAX
}

/// The exact strings `text` gives (see [`quoted`]), up to [`EXACT_MAX`] characters each. A
/// quoted sentence counts ("No rooms free on 25 October. Try another day.").
pub fn exact_strings(text: &str) -> Vec<String> {
    quoted(text, false)
        .into_iter()
        .filter(|q| !is_quote(q) && !is_pattern(q))
        .collect()
}

/// Every string `text` quotes, up to [`EXACT_MAX`] characters, words without a digit or a
/// symbol too (`ok`, "Saved"): the strings [`exact_to_show`] looks at.
fn quoted_strings(text: &str) -> Vec<String> {
    quoted(text, true)
        .into_iter()
        .filter(|q| !is_quote(q) && !is_pattern(q))
        .collect()
}

/// The quoted text of `text` that is not checked as an exact string (see [`is_quote`]).
pub fn unchecked_quotes(text: &str) -> Vec<String> {
    quoted(text, false)
        .into_iter()
        .filter(|q| is_quote(q))
        .collect()
}

/// Whether `c` is a non-ASCII default-ignorable character: a string with one of these
/// characters is not the string without it. Keep the Unicode property in sync with the
/// regex crate's character data.
fn invisible(c: char) -> bool {
    use std::sync::LazyLock;
    static IGNORABLE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\p{Default_Ignorable_Code_Point}").expect("Unicode default ignorables")
    });
    !c.is_ascii() && IGNORABLE.is_match(c.encode_utf8(&mut [0; 4]))
}

/// What a string shows, less its spaces and invisible characters, with curly quotes as
/// straight ones and any arrow ("->", "=>", "⇒") as "→": two strings with the same skeleton
/// read the same at a glance, though they differ character for character.
#[cfg(test)]
fn skeleton(text: &str) -> Vec<char> {
    marked(text).into_iter().map(|m| m.c).collect()
}

/// One character of a [`skeleton`], with what stood between it and the one before.
#[derive(Clone, Copy)]
struct Mark {
    c: char,
    /// Spaces or invisible characters came before it.
    gap: bool,
    /// Only plain spaces came before it, between a letter and a letter or digit: a word break.
    word_break: bool,
}

/// The [`skeleton`] of `text`, each character marked with the gap before it.
fn marked(text: &str) -> Vec<Mark> {
    let mut out: Vec<Mark> = Vec::new();
    let (mut gap, mut plain) = (false, true);
    for c in text.chars() {
        if c.is_whitespace() || invisible(c) {
            gap = true;
            plain &= c == ' ';
            continue;
        }
        // A space inside a number ("1 300") still changes it.
        let word_break = gap
            && plain
            && c.is_alphanumeric()
            && out.last().is_some_and(|m| {
                m.c.is_alphanumeric() && (m.c.is_alphabetic() || c.is_alphabetic())
            });
        let mut mark = Mark { c, gap, word_break };
        mark.c = match c {
            '“' | '”' => '"',
            '‘' | '’' => '\'',
            '⇒' | '➔' | '⟶' | '⇨' | '➜' => '→',
            '>' if matches!(out.last(), Some(m) if matches!(m.c, '-' | '=')) => {
                let dash = out.pop().expect("checked above");
                mark.gap = dash.gap;
                mark.word_break = false;
                '→'
            }
            c => c,
        };
        out.push(mark);
        (gap, plain) = (false, true);
    }
    out
}

/// Whether a run of `have` reads as `want`. A plain space next to a letter, between two
/// letters or digits, where `want` has none is a word break, not the string written with a space: "a 1,300-cell
/// chain" does not write "A1" as "A 1".
fn reads_as(want: &[Mark], have: &[Mark]) -> bool {
    !want.is_empty()
        && have.len() >= want.len()
        && have.windows(want.len()).any(|w| {
            w.iter()
                .zip(want)
                .enumerate()
                .all(|(k, (h, x))| h.c == x.c && (k == 0 || !h.word_break || x.gap))
        })
}

/// A currency or unit sign written next to a number: "50.00 €" and "€50.00" are the same
/// amount with the sign on another side.
fn unit_sign(c: char) -> bool {
    matches!(c, '€' | '$' | '£' | '¥' | '₹' | '₩' | '₽' | '¢' | '%')
}

/// `text` with each currency or unit sign that follows its number moved in front of it
/// ("50.00 €" as "€50.00"). It runs on the text as written, where spaces still end a number:
/// a sign moves only from right behind a number (spaces between them allowed), only over
/// that number's own digits, points and commas, and not when a number follows it, where it
/// is that number's sign ("1. €50", "Buy 2 $50"). Nothing else moves: letters, numbers and
/// arrows keep their order, so "Sort Z→A" is not "Sort A→Z" and "$54.25 → €50.00" is not
/// "€50.00 → $54.25".
fn signs_first(text: &str) -> String {
    let gap = |c: char| c.is_whitespace() || invisible(c);
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    for (i, &c) in chars.iter().enumerate() {
        if unit_sign(c) {
            let before = out.iter().rposition(|c| !gap(*c));
            let after = chars[i + 1..].iter().find(|c| !gap(**c));
            if let Some(end) = before.filter(|e| out[*e].is_ascii_digit()) {
                if !after.is_some_and(char::is_ascii_digit) {
                    let mut start = end;
                    while start > 0
                        && (out[start - 1].is_ascii_digit() || matches!(out[start - 1], '.' | ','))
                    {
                        start -= 1;
                    }
                    while !out[start].is_ascii_digit() {
                        start += 1;
                    }
                    out.insert(start, c);
                    continue;
                }
            }
        }
        out.push(c);
    }
    out.into_iter().collect()
}

/// Whether `line` writes `exact` in another form: a run of it shows the same characters as
/// the string, in the same order but with other spaces or invisible characters, or with a
/// currency or unit sign on the other side of its number ("50.00 € → 54.25 $"). Where it is
/// written exactly it is not looked at again. A string of one visible character (" → ") is
/// told apart only by its spaces: that character alone ("no '→'", "135→1") names it or is
/// shorthand, not the string written wrong. A longer given string holding it ("€50.00 →
/// $54.25") still catches it written without the spaces.
fn changed_form(exact: &str, line: &str) -> bool {
    if marked(exact).len() < 2 {
        return false;
    }
    let line = line.replace(exact, "\u{1}");
    reads_as(&marked(exact), &marked(&line))
        || reads_as(&marked(&signs_first(exact)), &marked(&signs_first(&line)))
}

/// Words that name a symbol: a sentence about "the arrow" is about "→".
fn symbol_names(c: char) -> &'static [&'static str] {
    match c {
        '→' | '➔' | '⇒' => &["arrow"],
        '€' => &["euro"],
        '£' => &["pound"],
        '$' => &["dollar"],
        '×' => &["times", "multiplication"],
        _ => &[],
    }
}

/// Words that ask for a different space than the one an exact string has.
const OTHER_SPACE: &[&str] = &[
    "u+00a0",
    "\\u00a0",
    "\\xa0",
    "&nbsp;",
    "nbsp",
    "non-breaking",
    "no-break",
    "narrow space",
    "thin space",
    "u+202f",
    "u+2009",
];

/// Words that say a test compares a string loosely.
const LOOSENS: &[&str] = &[
    "normalis",
    "normaliz",
    "ignoring whitespace",
    "ignore whitespace",
    "ignores whitespace",
    "plain(",
    "trim(",
];

/// Words that rule out what follows them in the same clause ("no normalising", "never
/// non-breaking spaces", "ordinary spaces instead of non-breaking ones").
const RULES_OUT: &[&str] = &[
    "no",
    "not",
    "never",
    "without",
    "nor",
    "don't",
    "doesn't",
    "dont",
    "avoid",
    "avoids",
    "instead of",
    "rather than",
];

/// Explicit loose-case phrases for lines that refer to an exact string without repeating it.
/// Kept distinct from [`has_case_instruction`] so ordinary prose about the item ("covers the
/// case where the euro amount is negative", "in that case TC-5 shows the → arrow") never flags.
const EXPLICIT_LOOSE_CASE: &[&str] = &[
    "case-insensitive",
    "case insensitive",
    "ignore case",
    "ignoring case",
    "ignores case",
    "disregard case",
    "disregarding case",
    "casefold",
    "case-fold",
    "case fold",
    "caseless",
    "case-less",
    "case-blind",
    "case-agnostic",
];

/// Whether `lower` says one of `words` without ruling it out (see [`ruled_out`]).
fn says(lower: &str, words: &[&str]) -> bool {
    words
        .iter()
        .any(|w| lower.match_indices(w).any(|(at, _)| !ruled_out(lower, at)))
}

/// Whether `lower` asks for a loose comparison without ruling it out: one of [`LOOSENS`],
/// or collapsing that is about spaces ("collapses the spaces", "collapsing whitespace"; a
/// panel that "collapses to one line" compares nothing).
fn loosens(lower: &str) -> bool {
    says(lower, LOOSENS)
        || lower.match_indices("collaps").any(|(at, _)| {
            lower[at..].split_whitespace().skip(1).take(3).any(|w| {
                w.trim_matches(|c: char| !c.is_alphanumeric())
                    .contains("space")
            }) && !ruled_out(lower, at)
        })
}

/// These three ordering forms only describe how values sort. Each comma-delimited
/// group must name a type or a text ordering, never a comparison of the literal.
fn text_order_only(sentence: &str) -> bool {
    use std::sync::LazyLock;
    static GROUP: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"^(?:then )?(?:numbers(?: \([0-9]+ before [0-9]+\))?|false|true|blanks|errors",
            r"|text(?: a→z)? ignoring case|text a→z|case[- ]insensitive text|casefold text)$",
        ))
        .expect("one group of values in sort order")
    });
    if matches!(
        sentence,
        "text sorting is case insensitive" | "text sorting is case-insensitive"
    ) {
        return true;
    }
    let groups = sentence
        .strip_prefix("ascending orders ")
        .or_else(|| sentence.strip_prefix("descending orders "))
        .or_else(|| {
            sentence
                .strip_prefix("use excel's order (")?
                .strip_suffix(')')
        })
        .or_else(|| sentence.strip_prefix("order like excel: "))
        .or_else(|| sentence.strip_prefix("order "));
    groups.is_some_and(|list| {
        list.contains(',') && list.split(',').all(|group| GROUP.is_match(group.trim()))
    })
}

/// A single fixed noun can be harmless. Another stem or a word suggesting
/// that differences are acceptable rules out that reading.
fn has_case_instruction(sentence: &str) -> bool {
    use std::sync::LazyLock;
    static STEM: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"case|casing|insensitiv|ilike",
            r"|capitali[sz]|capitals\b|\bcapital\s+letters?\b|\ball\s+caps\b|\bcaps\s+(?:don't|do not|doesn't|does not)\s+matter\b",
            r"|to[_-]?(?:lower|upper)|ascii[_-]?(?:lower|upper)|\.(?:lower|upper)\s*\(",
            r"|\b(?:upper|lower)[_-]?(?:letter\w*|char\w*|text|string|form)\b",
            r"|\b(?:upper\s*(?:or|and|/)\s*lower|lower\s*(?:or|and|/)\s*upper)\b",
            r"|\b(?:convert|cast|coerce|transform|normali[sz]e|map|turn)\s+(?:\w+\s+){0,3}to\s+(?:lower|upper)(?:$|[^-\w])",
            r"|\b(?:lower|upper)\s+the\s+(?:input|text|string|formula|both|them|it)\b",
            r"|\bfold\s*\(|\bfold(?:ing|ed)?\s+(?:the\s+)?(?:case|text|string|input|output|value|both|them|it)\b",
            // A short option has a single dash. A regex needs a pattern
            // between slashes, unless the instruction names the /i flag.
            r"|(?:^|[^\w-])-[a-z]*i[a-z]*(?:$|[^\w-])",
            r"|/(?:\\.|[^/\\])+/[dgimsuvxy]*i[dgimsuvxy]*(?:$|[^\w./-]|\.(?:\w+\(|\s|$))",
            r"|/i\s+flag\b|\(\?[a-z-]*i[a-z-]*[):]|re\.i\b|_ci\b",
            r#"|stricmp|\bci[ _-]*comparison\b|locale[ _-]*compare\b.*?['"]base['"]"#,
            // Exclude micro and ohm in units. After normalization and
            // lowercasing, both spellings of each sign read as μ or ω.
            r"|\p{Latin}\w*[[\p{Cyrillic}\p{Greek}]--[μω]]",
            r"|[[\p{Cyrillic}\p{Greek}]--[μω]]\w*\p{Latin}",
        ))
        .expect("case stems and flags")
    });
    static NOUN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\b(?:test|edge|use)\s+cases?(?:$|[\s.,;:])|\bin\s+case(\P{L})")
            .expect("fixed nouns and in case followed by a non-letter")
    });
    static QUALIFIER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"ignor|accept|blind|\buse\s+case[\s\p{Dash}]+(?:agnostic|less|sensitiv)")
            .expect("words that rule out an exempt noun")
    });
    let rest = NOUN.replace(sentence, " $1");
    STEM.is_match(&rest) || (rest != sentence && QUALIFIER.is_match(sentence))
}

/// Mask literal occurrences before splitting sentences, so a label such as
/// "Showcase" never supplies its own case instruction. Only a byte-for-byte
/// copy gets the assertion marker. A folded copy is hidden from the stem scan
/// but cannot satisfy an assertion.
fn masked_case_text(line: &str, exact: &str, exacts: &[&str]) -> String {
    use std::sync::LazyLock;
    use unicode_normalization::UnicodeNormalization;
    static NONSPACING: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\p{Mn}").expect("Unicode nonspacing marks"));
    let normalize = |text: &str| {
        if text.is_ascii() {
            return text.to_ascii_lowercase();
        }
        // Decompose accented letters before removing nonspacing marks.
        // Only the instruction scan uses this form, never the exact comparison.
        text.nfkc()
            .nfd()
            .filter(|&c| {
                c.is_ascii() || !(invisible(c) || NONSPACING.is_match(c.encode_utf8(&mut [0; 4])))
            })
            .nfc()
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let quoted_at = |text: &str, at: usize, len: usize| {
        QUOTE_PAIRS
            .iter()
            .any(|&(open, close)| text[..at].ends_with(open) && text[at + len..].starts_with(close))
    };
    let mask = |text: &str, token: &str, marker: char, quoted_only: bool| {
        let mut out = String::with_capacity(text.len());
        let mut start = 0;
        for at in whole_offsets(text, token) {
            if quoted_only && !quoted_at(text, at, token.len()) {
                continue;
            }
            out.push_str(&text[start..at]);
            out.push(marker);
            start = at + token.len();
        }
        out.push_str(&text[start..]);
        out
    };
    // When the value is quoted, leave unquoted instructions visible, even
    // for a literal named "Case" followed by "Ignore case".
    let folded = normalize(exact);
    let lower = normalize(line);
    let quoted = whole_offsets(&lower, &folded).any(|at| quoted_at(&lower, at, folded.len()));
    let mut marked = mask(line, exact, '\x01', quoted);
    // Other approved values quoted on the same line are data too.
    for &other in exacts {
        if other != exact && marked.contains(other) {
            marked = mask(&marked, other, '\x03', true);
        }
    }
    mask(&normalize(&marked), &folded, '\x02', quoted)
}

/// Ordering and explicit case instructions each require all other sentences
/// to be strict assertions or instructions of the same kind.
fn loose_case_comparison(line: &str, exact: &str, exacts: &[&str]) -> bool {
    use std::sync::LazyLock;
    static STRICT_CASE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"^(?:(?:the )?(?:test|comparison|match|it) |(?:check|compare|assert|expect) \x01 (?:with )?)?",
            r"(?:(?:is |must be )?case-sensitive|(?:must not|does not) ignore case|respect case|exact case)",
            r"(?: (?:when it compares|when checking|for) \x01)?$",
        )).expect("strict case instruction")
    });
    static ASSERTION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"^(?:(?:assert|expect|check|compare|verify) )?",
            r"(?:the (?:moved )?(?:\w+-\d+ )?\w+(?: at \w+ \d+)? (?:must|is|equals) )?",
            r"(?:\x01 (?:byte for byte|exactly|(?:is )?identical)|(?:exactly(?: match| equals)?|identical to) \x01)$",
        )).expect("strict assertion with no trailing clause")
    });

    let instructions = masked_case_text(line, exact, exacts);
    let mut has_order = false;
    let mut has_strict_case = false;
    let mut has_extra_sentence = false;
    for sentence in prose_sentences(&instructions) {
        let sentence = sentence.trim_end_matches(['.', ';']);
        let has_case = has_case_instruction(sentence);
        if has_case && text_order_only(sentence) {
            has_order = true;
            continue;
        }
        let form = sentence.replace(['`', '"', '\'', '“', '”', '‘', '’'], "");
        if has_case {
            if !STRICT_CASE.is_match(&form) {
                return true;
            }
            has_strict_case = true;
        } else if !ASSERTION.is_match(&form) {
            has_extra_sentence = true;
        }
    }
    match (has_order, has_strict_case) {
        (false, false) => false,
        (true, true) => true,
        _ => has_extra_sentence || instructions.contains('\x02'),
    }
}

/// Whether what `lower` says at `at` is ruled out. A word that rules out governs only what
/// comes right after it ("no normalising", "does not normalise", "never non-breaking",
/// "without any whitespace normalisation"): at most three words before the mention, in the
/// same clause, after any "but", "if" or "and". "Does not check the title but normalises …"
/// normalises. An "or" goes on with what is ruled out ("does not normalise or collapse
/// whitespace"), and so does a list over commas that ends in "or" or "nor": "no trimming,
/// normalising or collapsing whitespace", "it does not trim, normalise or collapse …".
fn ruled_out(lower: &str, at: usize) -> bool {
    const HARD: &[&str] = &[";", ":", "(", ")", "—", ". "];
    let before = &lower[..at];
    let start = HARD
        .iter()
        .filter_map(|s| before.rfind(s).map(|i| i + s.len()))
        .max()
        .unwrap_or(0);
    let words = |s: &str| -> Vec<String> {
        s.split(|c: char| !c.is_alphanumeric() && c != '\'')
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let resets = |w: &str| {
        matches!(
            w,
            "but" | "if" | "and" | "though" | "although" | "when" | "then"
        )
    };
    // Whether a rule-out word is among the last three words of `ws`, after any reset.
    let governs = |ws: &[String]| {
        let from = ws
            .iter()
            .rposition(|t| resets(t))
            .map_or(0, |i| i + 1)
            .max(ws.len().saturating_sub(3));
        let near = format!(" {} ", ws[from..].join(" "));
        RULES_OUT.iter().any(|r| near.contains(&format!(" {r} ")))
    };
    let segments: Vec<&str> = before[start..].split(',').collect();
    let own = words(segments[segments.len() - 1]);
    if governs(&own) {
        return true;
    }
    // A list over commas: the mention is an item of it (no more than two words before it in
    // its own part, none of them a reset), and the list ends in "or" or "nor".
    let after = &lower[at..];
    let end = HARD
        .iter()
        .filter_map(|s| after.find(s))
        .min()
        .unwrap_or(after.len());
    let tail = format!(" {} ", words(&after[..end]).join(" "));
    let listed = own.iter().any(|w| w == "or" || w == "nor")
        || tail.contains(" or ")
        || tail.contains(" nor ");
    if !listed || own.len() > 2 || own.iter().any(|w| resets(w)) {
        return false;
    }
    for segment in segments[..segments.len() - 1].iter().rev() {
        let ws = words(segment);
        if governs(&ws) {
            return true;
        }
        if ws.len() > 3 {
            return false;
        }
    }
    false
}

/// The exact strings the person gave (on live items) and those the accepted criteria give,
/// each with where it comes from.
pub fn exact_given(ledger: &Ledger, requirements: Option<&str>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for item in ledger.live() {
        for e in item.exact_lines() {
            if !out.iter().any(|(s, _)| *s == e) {
                out.push((e, item.id.clone()));
            }
        }
    }
    for c in requirements
        .map(crate::done_gates::acceptance_criteria)
        .unwrap_or_default()
    {
        for e in exact_strings(&c.text) {
            if !out.iter().any(|(s, _)| *s == e) {
                out.push((e, c.id.clone()));
            }
        }
    }
    out
}

/// The strings the person asks the program to show or produce: the ones the done gate
/// `exact_strings` needs runtime evidence for ([`crate::exact_proof`]). Of every string an
/// item or accepted criterion quotes ([`quoted_strings`]), a string is asked to be shown when,
/// in its clause, an output word governs it and is not negated ("show", "returns", "prints";
/// "Don't show `X`" is not), or a word that may be output does ("put", "write", "log"):
/// unclear goes to a test. It is also asked when the person marks it exact ("exactly",
/// "verbatim", "character for character") before it in its sentence or right after it, or
/// when the lead-in line of its list or paragraph ("Show the rows like this:") has such a
/// word or mark. A string not found in its text is asked too. Commands, routes, status codes,
/// field values and quoted reports are not: the card still shows them, and the spec lines
/// are still checked for them written in another form ([`exact_changes`]).
pub fn exact_to_show(ledger: &Ledger, requirements: Option<&str>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut add = |lead: Option<&str>, text: &str, origin: &str| {
        for e in quoted_strings(text) {
            let line = e.replace('\n', " ");
            if asks_to_show(lead, text, &e) && !out.iter().any(|(s, _)| *s == line) {
                out.push((line, origin.to_owned()));
            }
        }
    };
    for item in ledger.live() {
        add(item.lead.as_deref(), &item.quote, &item.id);
    }
    let criteria = requirements
        .map(crate::done_gates::acceptance_criteria)
        .unwrap_or_default();
    for c in &criteria {
        add(None, &c.text, &c.id);
    }
    // A string a criterion says is not shown ("None carries 'public, max-age=60'") is what
    // the change takes away, whatever an asked item says of it. Tabby i20t: ASK-47 quoted the
    // header the Worker wrongly sent, and AC-35 asked that no response carry it.
    out.retain(|(s, _)| !criteria.iter().any(|c| says_not_shown(&c.text, s)));
    out
}

/// Whether `text` says `exact` is not shown: a "no", "not", "never", "none", "nothing" or
/// "without" among the three words before it, in its sentence ("the console shows no
/// 'Uncaught …' error", "None carries 'public, max-age=60'").
fn says_not_shown(text: &str, exact: &str) -> bool {
    const QUOTES: &[char] = &['\'', '"', '`', '“', '”', '‘', '’'];
    let ends = sentence_ends(text);
    text.match_indices(exact).any(|(at, _)| {
        let end = at + exact.len();
        if !(text[..at].ends_with(QUOTES) && text[end..].starts_with(QUOTES)) {
            return false;
        }
        let start = ends.iter().rev().find(|&&e| e <= at).copied().unwrap_or(0);
        let ws = lower_words(&text[start..at]);
        ws[ws.len().saturating_sub(3)..].iter().any(|w| {
            matches!(
                w.as_str(),
                "no" | "not" | "never" | "none" | "nothing" | "without"
            )
        })
    })
}

/// Whether a quoted string stands in the Given clause of a Given/When/Then sentence: `before`
/// (its sentence up to the string) has "given" and no "when" or "then" after it, and `after`
/// (the rest of its sentence) has a "when" or a "then".
fn in_given_clause(before: &str, after: &str) -> bool {
    let before = lower_words(before);
    let Some(given) = before.iter().rposition(|w| w == "given") else {
        return false;
    };
    let clause_open = !before[given..].iter().any(|w| w == "when" || w == "then");
    clause_open
        && lower_words(after)
            .iter()
            .any(|w| w == "when" || w == "then")
}

/// The words of `text`, in lower case, an apostrophe kept inside a word ("don't").
fn lower_words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '’')
        .map(|w| w.trim_matches(['\'', '’']).replace('’', "'").to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Whether `text` (under its `lead`-in line, if any) asks for `exact` to be shown or produced
/// (see [`exact_to_show`]). Only where `exact` stands quoted counts: "room 12" inside
/// "`room 12 → 14`" is not that string.
fn asks_to_show(lead: Option<&str>, text: &str, exact: &str) -> bool {
    let marked = |words: &[String], raw: &str| {
        words.iter().any(|w| marks_exact(w))
            || raw.to_lowercase().contains("character for character")
    };
    // A bare number (`200`, `1.09`) is a status code or a field value, not a display string:
    // only a mark ("exactly", "verbatim") asks for it, never an output word alone ("returns
    // `200`"). Tabby i33b: AC-5's `200`, `400` and `404` failed the exact-strings check in
    // every round, each round re-running their mutations.
    let number = is_bare_number(exact);
    if lead.is_some_and(|l| {
        let ws = lower_words(l);
        (!number && asks_output(&ws, true)) || marked(&ws, l)
    }) {
        return true;
    }
    const QUOTES: &[char] = &['\'', '"', '`', '“', '”', '‘', '’'];
    let ends = sentence_ends(text);
    let mut found = false;
    for (at, _) in text.match_indices(exact) {
        let end = at + exact.len();
        let quoted = text[..at].ends_with(QUOTES) && text[end..].starts_with(QUOTES);
        if !quoted {
            continue;
        }
        found = true;
        let start = ends.iter().rev().find(|&&e| e <= at).copied().unwrap_or(0);
        // A string given as an example ("a formula that shows text (for example ="Name")") is
        // one of many that would do: no output word makes it the one to show. So is each
        // string listed after it ("(for example "JPY" or "eur")").
        if given_as_example(before_listed(&text[start..at])) {
            continue;
        }
        let stop = ends
            .iter()
            .find(|&&e| e > end)
            .copied()
            .unwrap_or(text.len());
        // A string in a criterion's Given clause ("Given the page showing a EUR expense of
        // "10.00" at "1.085", when …, then …") is the case's setup data, not what the change
        // shows: the test puts it there. Tabby i19t: AC-26's "10.00" and "1.085" failed the
        // exact-strings check while the strings its Then clause names were all proven.
        if in_given_clause(&text[start..at], &text[end..stop]) {
            continue;
        }
        // Marked exact before it in its sentence, or right after it. A mark before a string
        // given as an example ("Tests that assert formula text compare it exactly, for example
        // "=B2*C2"") is about a kind of text: the example is not a string to show.
        let after = lower_words(&text[end..stop]);
        if (mark_reaches(&text[start..at]) && !given_as_example(&text[start..at]))
            || after.first().is_some_and(|w| marks_exact(w))
            || text[end..stop]
                .trim_start_matches(QUOTES)
                .trim_start()
                .to_lowercase()
                .starts_with("character for character")
        {
            return true;
        }
        if number {
            continue;
        }
        // The output word must govern it: it is in the string's own clause.
        let turns = clause_turns(&text[start..stop], at - start, end - start);
        let from = turns
            .iter()
            .filter(|(_, e)| *e <= at - start)
            .map(|(_, e)| start + e)
            .max()
            .unwrap_or(start);
        let to = turns
            .iter()
            .filter(|(b, _)| *b >= end - start)
            .map(|(b, _)| start + b)
            .min()
            .unwrap_or(stop);
        // A failure stated before a colon, then what the program shows ("The last half hour
        // can never be booked: the page says "…""): that string is the bug as it is now, not
        // an ask. An imperative or a modal after the colon still asks ("…: show `…`").
        // Similarly, bullets under a failure-describing lead-in ("… goes wrong …:") or
        // diagnostic observation lines/lead-ins ("What we checked: …; the logs show `…`") quote
        // current symptoms rather than asked outputs unless the string's clause asks for output
        // (an asking modal, "instead", or an imperative output verb).
        let clause_before = &text[from..at];
        let clause_after = &text[end..to];
        if reports_the_failure(&text[start..at])
            || lead.is_some_and(|l| {
                lead_reports_failure(l, &text[start..at], clause_before, clause_after)
            })
            || is_diagnostic_observation(
                lead,
                observation_scope(text, at),
                &text[start..at],
                clause_before,
                clause_after,
            )
        {
            continue;
        }
        // Commands (`npm run settle`), HTTP routes (`PATCH /api/groups/:id/expenses/:expenseId`)
        // and repository file paths (`src/observe.js`) are invocations / endpoints / locations
        // rather than program output (see `exact_to_show`'s contract):
        // do not inherit an output verb from an earlier clause, require a definite output verb
        // (not `maybe_output` like "writes"/"puts") when governed from before, and require passive
        // phrasing (`\`npm test\` is shown`) when governed from after.
        let not_output = is_command(exact) || is_http_route(exact) || is_repo_file_path(exact);
        let mut before = lower_words(&text[from..at]);
        // A clause that starts with the string ("…, `B` and `C`") reads on from the clause
        // before it: the words that govern that one govern this one.
        if !not_output
            && before
                .iter()
                .all(|w| matches!(w.as_str(), "or" | "and" | "the" | "a" | "an"))
        {
            let prev = turns
                .iter()
                .filter(|(_, e)| start + e < from)
                .map(|(_, e)| start + e)
                .max()
                .unwrap_or(start);
            before = lower_words(&text[prev..at]);
        }
        // A word that may be output ("put", "write", "log") governs only as a verb before
        // the string: after it, "log" in "their `deploy:local` log" names a thing. An output
        // word after the string that the string does ("`npm run calc` must keep showing the
        // same value") shows something else: the string is what shows it, not what is shown.
        // A command the person runs ("every line `npm run calc` prints") or an HTTP route
        // ("`PATCH /api/...` returns 200") is what acts, not what is printed, unless the output
        // word after it is passive ("`npm test` is shown").
        let after = lower_words(&text[end..to]);
        if asks_output(&before, !not_output)
            || (asks_output(&after, false)
                && !shows_another(&after)
                && (!not_output || output_is_passive(&after)))
        {
            return true;
        }
    }
    !found
}

/// Whether `exact` is a bare number: an optional `-`, digits, and at most one `.` between
/// digits ("200", "-3", "1.09"). A sign, unit, separator or letter makes it a display string
/// ("$54.25", "10%", "1,300", "3 items").
fn is_bare_number(exact: &str) -> bool {
    let digits = exact.strip_prefix('-').unwrap_or(exact);
    let mut parts = digits.split('.');
    let whole = parts.next().unwrap_or_default();
    let frac = parts.next();
    let all_digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    parts.next().is_none() && all_digits(whole) && frac.is_none_or(all_digits)
}

/// Whether `exact` is a relative repository file path (`src/observe.js`,
/// `docs/legacy-export.md`, `test/app.test.js`) rather than a literal UI/log output string.
/// Requires a relative directory separator (never leading `/`, so HTTP routes are untouched)
/// and a known source/doc/data file extension.
fn is_repo_file_path(exact: &str) -> bool {
    const EXTS: &[&str] = &[
        "js", "mjs", "cjs", "ts", "tsx", "jsx", "rs", "py", "go", "rb", "java", "kt", "swift",
        "cs", "cpp", "cc", "c", "h", "hpp", "svelte", "vue", "html", "css", "scss", "json", "toml",
        "yaml", "yml", "md", "csv", "sql", "sh", "txt", "xml", "env", "log", "lock", "ini", "cfg",
        "conf", "out", "err",
    ];
    // A leading `/`, a URL (`https://…`) or a space fails the segment check below.
    if !exact.contains('/') {
        return false;
    }
    let segments: Vec<&str> = exact.split('/').collect();
    if segments.iter().any(|seg| {
        seg.is_empty()
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@'))
    }) {
        return false;
    }
    // `split` yields at least one segment, the file name.
    let file = segments[segments.len() - 1];
    let Some((stem, ext)) = file.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

/// Whether `exact` is a command a person runs: a known runner, then at least one argument
/// ("npm run calc", "npx vitest run", "cargo test").
fn is_command(exact: &str) -> bool {
    const RUNNERS: &[&str] = &[
        "npm", "npx", "pnpm", "yarn", "node", "bun", "deno", "cargo", "python", "python3", "go",
        "make", "dotnet", "mvn", "gradle", "bundle", "rake",
    ];
    let mut words = exact.split_whitespace();
    words.next().is_some_and(|w| RUNNERS.contains(&w)) && words.next().is_some()
}

/// Whether `exact` is an HTTP method + path route (`POST /api/groups/:id/expenses`,
/// `PATCH /api/groups/:id/expenses/:expenseId`), not a display string.
fn is_http_route(exact: &str) -> bool {
    const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
    let mut parts = exact.split_whitespace();
    let Some(method) = parts.next() else {
        return false;
    };
    let Some(path) = parts.next() else {
        return false;
    };
    METHODS.contains(&method) && path.starts_with('/') && parts.next().is_none()
}

/// Whether the first output word in `after` is passive ("is shown", "gets printed").
fn output_is_passive(after: &[String]) -> bool {
    const BE: &[&str] = &[
        "is", "are", "be", "been", "being", "was", "were", "get", "gets", "got", "gotten",
    ];
    let Some(at) = after.iter().position(|w| output_word(w)) else {
        return false;
    };
    let verb = after[at].as_str();
    verb.ends_with("ed")
        || verb.ends_with("wn")
        || (!verb.ends_with("ing")
            && after[at.saturating_sub(2)..at]
                .iter()
                .any(|w| BE.contains(&w.as_str())))
}

/// `head` (a sentence up to a quoted string, ending in its opening quote) less the quoted
/// strings listed just before it: "(for example "JPY" or "" is read as "(for example "".
fn before_listed(head: &str) -> &str {
    const QUOTES: &[char] = &['\'', '"', '`', '“', '”', '‘', '’'];
    let mut h = head;
    loop {
        let t = h.trim_end_matches(QUOTES).trim_end();
        let Some(t) = [" or", " and", " nor", ","]
            .iter()
            .find_map(|sep| t.strip_suffix(sep))
            .map(str::trim_end)
        else {
            return h;
        };
        let Some(listed) = t.strip_suffix(QUOTES) else {
            return h;
        };
        let Some((open, quote)) = listed
            .char_indices()
            .rev()
            .find(|(_, c)| QUOTES.contains(c))
        else {
            return h;
        };
        // A curly quote is more than one byte: keep all of it.
        h = &listed[..open + quote.len_utf8()];
        if h.is_empty() {
            return h;
        }
    }
}

/// Whether `head` (a sentence up to a quoted string) gives the string as an example: its last
/// words are "for example", "for instance", "e.g." or "such as" ("compare it exactly, for
/// example "=B2*C2"").
fn given_as_example(head: &str) -> bool {
    let ws = lower_words(head);
    let last = |n: usize| ws[ws.len().saturating_sub(n)..].join(" ");
    matches!(
        last(2).as_str(),
        "for example" | "for instance" | "such as" | "e g"
    ) || last(1) == "eg"
}

/// Whether the words `after` a quoted string (in its clause) make the string the one that
/// shows something else: their first output word is active (not "shown", "displayed", nor
/// after "is", "be" or "gets") and has an object of its own right after it. "`npm run calc`
/// must keep showing the same value" and "`npm run calc` can show yet another number" name a
/// command that shows a value; "`Saved` is shown", "`Saved` shows when it ends" and
/// "`Saved` should show under the button" still ask for `Saved`.
fn shows_another(after: &[String]) -> bool {
    const BE: &[&str] = &[
        "is", "are", "be", "been", "being", "was", "were", "get", "gets", "got", "gotten",
    ];
    const OBJECT: &[&str] = &[
        "the",
        "a",
        "an",
        "another",
        "yet",
        "same",
        "its",
        "their",
        "his",
        "her",
        "our",
        "your",
        "this",
        "that",
        "these",
        "those",
        "every",
        "each",
        "all",
        "some",
        "any",
        "no",
        "both",
        "different",
        "other",
        "one",
        "two",
        "what",
        "whatever",
    ];
    // Right after the string, a bare output word is a noun the string names ("the `Saved`
    // message the user sees is shown"): the verb is a later one.
    const NOUNS: &[&str] = &[
        "message", "title", "label", "error", "output", "reply", "format", "read", "print",
    ];
    const EVERY: &[&str] = &["every", "each", "all", "any"];
    const TIME: &[&str] = &["time", "times", "moment", "instant", "while", "day", "week"];
    let Some(at) = after
        .iter()
        .enumerate()
        .position(|(i, w)| output_word(w) && !(i == 0 && NOUNS.contains(&w.as_str())))
    else {
        return false;
    };
    let verb = after[at].as_str();
    let participle = verb.ends_with("ed") || verb.ends_with("wn") || verb == "read";
    // "is shown" is passive; "is showing the wrong number" is active.
    let passive = participle
        || (!verb.ends_with("ing")
            && after[at.saturating_sub(2)..at]
                .iter()
                .any(|w| BE.contains(&w.as_str())));
    // "shows every time the user saves", "all the time": when, not what. Only such a phrase:
    // "prints the run time" names what it prints.
    let when = after
        .get(at + 1)
        .is_some_and(|w| EVERY.contains(&w.as_str()))
        && after
            .iter()
            .skip(at + 2)
            .take(2)
            .any(|w| TIME.contains(&w.as_str()));
    !passive
        && !when
        && after.get(at + 1).is_some_and(|w| {
            OBJECT.contains(&w.as_str()) || w.starts_with(|c: char| c.is_ascii_digit())
        })
}

/// Whether `head` (a sentence up to a quoted string) states a failure before a colon and then
/// says, with a subject and no modal, what the program shows: "X can never be booked: the
/// page says". Not when the words after the colon ask ("show", "it must say"), and not when
/// the words before it are a condition ("When a user is not found: the API returns"): that
/// states what to do in that case. Only a colon outside quotes counts.
fn reports_the_failure(head: &str) -> bool {
    const FAILURE: &[&str] = &[
        "never", "not", "can't", "cannot", "won't", "doesn't", "isn't", "fails", "failed",
        "refused", "broken",
    ];
    const ASKING: &[&str] = &[
        "must", "should", "shall", "will", "to", "needs", "need", "please", "instead", "now",
    ];
    const CONDITION: &[&str] = &["when", "if", "whenever", "unless"];
    let Some(colon) = last_colon_outside_quotes(head) else {
        return false;
    };
    let (failure, after) = (lower_words(&head[..colon]), lower_words(&head[colon + 2..]));
    if failure
        .first()
        .is_some_and(|w| CONDITION.contains(&w.as_str()))
    {
        return false;
    }
    let verb = after.iter().position(|w| output_word(w));
    failure.iter().any(|w| FAILURE.contains(&w.as_str()))
        && verb.is_some_and(|v| v > 0 && !after[..v].iter().any(|w| ASKING.contains(&w.as_str())))
}

/// Words that turn a quoted symptom into an ask ("it should say `…` instead").
const SYMPTOM_ASKING: &[&str] = &[
    "must", "should", "shall", "will", "needs", "need", "please", "instead",
];

/// Whether the string's clause asks for output rather than reporting a current symptom:
/// an asking modal/adverb in `head`, `"instead"` in the clause after the quote, or an
/// imperative output verb starting the string's own clause (`"show \"…\""`).
fn symptom_clause_asks(head: &str, clause_before: &str, clause_after: &str) -> bool {
    let head_ws = lower_words(head);
    if head_ws.iter().any(|w| SYMPTOM_ASKING.contains(&w.as_str())) {
        return true;
    }
    let after_ws = lower_words(clause_after);
    if after_ws.iter().any(|w| w == "instead") {
        return true;
    }
    let before_ws = lower_words(clause_before);
    before_ws.first().is_some_and(|w| output_word(w))
}

/// Whether `lead` introduces a list of bug symptoms ("… goes wrong a few times a week:",
/// "What breaks:", "Current failures:") rather than a conditional specification ("When
/// validation fails:", "On failure:"), and the item's clause does not ask for new output.
fn lead_reports_failure(lead: &str, head: &str, clause_before: &str, clause_after: &str) -> bool {
    const FAILURE_WORDS: &[&str] = &[
        "wrong", "broken", "breaks", "fails", "failed", "failing", "failure", "failures", "bug",
        "bugs", "symptoms",
    ];
    const CONDITION_LEADS: &[&str] = &["when", "if", "whenever", "unless", "on"];
    let lead_ws = lower_words(lead);
    if lead_ws
        .first()
        .is_some_and(|w| CONDITION_LEADS.contains(&w.as_str()))
    {
        return false;
    }
    if asks_output(&lead_ws, true) || lead_ws.iter().any(|w| SYMPTOM_ASKING.contains(&w.as_str())) {
        return false;
    }
    if !lead_ws.iter().any(|w| FAILURE_WORDS.contains(&w.as_str())) {
        return false;
    }
    !symptom_clause_asks(head, clause_before, clause_after)
}

/// Slice from the start of the period/newline-delimited sentence containing byte index `at`
/// (keeping `;` within the same observation so `"What we checked: …; the logs show …"` stays
/// in scope while a following sentence after `.` or `\n` does not).
fn observation_scope(text: &str, at: usize) -> &str {
    let mut start = 0;
    let chars: Vec<(usize, char)> = text[..at].char_indices().collect();
    for (k, &(i, c)) in chars.iter().enumerate() {
        match c {
            '\n' => start = i + 1,
            '.' | '!' | '?' => {
                let mut n = k + 1;
                while chars.get(n).is_some_and(|&(_, ch)| "\"'”’`)]".contains(ch)) {
                    n += 1;
                }
                if chars.get(n).is_some_and(|&(_, ch)| ch.is_whitespace()) {
                    start = chars[n].0;
                }
            }
            _ => {}
        }
    }
    &text[start..]
}

fn has_diagnostic_prefix(text: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "what we checked:",
        "we checked:",
        "what we saw:",
        "we saw:",
        "what we observed:",
        "we observed:",
        "observed:",
        "what happened:",
        "symptoms:",
        "diagnosis:",
    ];
    let lower = text.trim_start().to_ascii_lowercase();
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// Whether `scope` (the current period/newline sentence) or `lead` is a diagnostic
/// observation ("What we checked: …; the logs show `…`") rather than an output ask, and the
/// item's clause does not ask for output.
fn is_diagnostic_observation(
    lead: Option<&str>,
    scope: &str,
    head: &str,
    clause_before: &str,
    clause_after: &str,
) -> bool {
    if !has_diagnostic_prefix(scope) && !lead.is_some_and(has_diagnostic_prefix) {
        return false;
    }
    !symptom_clause_asks(head, clause_before, clause_after)
}

/// The byte index of the last ": " in `text` that is outside a quoted string: `"…"`, `“…”`,
/// `‘…’`, a backtick span, or `'…'` opened after a character that is not a letter or digit
/// (so "can't" opens nothing).
fn last_colon_outside_quotes(text: &str) -> Option<usize> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut close: Option<char> = None;
    let mut last = None;
    for (k, &(i, c)) in chars.iter().enumerate() {
        let prev = k.checked_sub(1).map(|j| chars[j].1);
        let next = chars.get(k + 1).map(|x| x.1);
        if let Some(q) = close {
            if c == q && !(q == '\'' && next.is_some_and(char::is_alphanumeric)) {
                close = None;
            }
            continue;
        }
        match c {
            '"' | '`' => close = Some(c),
            '“' => close = Some('”'),
            '‘' => close = Some('’'),
            '\'' if !prev.is_some_and(char::is_alphanumeric) => close = Some('\''),
            ':' if next == Some(' ') => last = Some(i),
            _ => {}
        }
    }
    last
}

/// The places in `sentence` where one clause ends and the next starts, as (start, end) byte
/// spans: ", ", ": ", or a word that starts another clause (" and ", " but ", " now ", " then ",
/// " while ", " whereas ", " so "). None inside the string at `at..end`.
fn clause_turns(sentence: &str, at: usize, end: usize) -> Vec<(usize, usize)> {
    const TURNS: &[&str] = &[
        ", ",
        ": ",
        " and ",
        " but ",
        " now ",
        " then ",
        " while ",
        " whereas ",
        " so ",
    ];
    let mut out: Vec<(usize, usize)> = TURNS
        .iter()
        .flat_map(|t| {
            sentence
                .match_indices(t)
                .map(move |(i, _)| (i, i + t.len()))
        })
        .filter(|&(b, e)| e <= at || b >= end)
        .collect();
    out.sort_unstable();
    out
}

/// Whether a mark ("exactly", "verbatim", "character for character") in `head`, the sentence
/// up to a quoted string, reaches that string. A mark reaches the first string after it, and
/// the strings listed with that one ("exactly `A`, `B` or `C`"). It does not reach past
/// another string to a later one: in "pairs the amounts exactly as in `€50.00 → $54.25` at
/// rate `"1.085"`, and they agree across the page and `npm run settle`", only the pair is
/// asked to be exact; the rate is input and the command is a name. Tabby i35a: AC-3's
/// `"1.085"` and `npm run settle` failed the exact-strings check and cost a fix round.
fn mark_reaches(head: &str) -> bool {
    const QUOTES: &[char] = &['\'', '"', '`', '“', '”', '‘', '’'];
    // Up to the first string of a list this string ends, without that string's own quote.
    let reach = before_listed(head).trim_end_matches(QUOTES);
    // ASCII lower case keeps byte offsets, so `reach[at..]` stays on the same text.
    let lower = reach.to_ascii_lowercase();
    let word_at = |m: &str| {
        lower
            .match_indices(m)
            .filter(|(i, _)| {
                let before = lower[..*i].chars().next_back();
                let after = lower[i + m.len()..].chars().next();
                !before.is_some_and(char::is_alphanumeric)
                    && !after.is_some_and(char::is_alphanumeric)
            })
            .map(|(i, _)| i)
            .last()
    };
    ["exactly", "verbatim", "character for character"]
        .into_iter()
        .filter_map(word_at)
        .max()
        .is_some_and(|at| !reach[at..].contains(QUOTES))
}

/// Whether `w` marks a string exact.
fn marks_exact(w: &str) -> bool {
    matches!(w, "exactly" | "verbatim")
}

/// Whether the words `ws` of a clause hold an output word, or with `maybe` one that may be
/// output, that no negation turns round ("don't show", "never display", "must not print").
fn asks_output(ws: &[String], maybe: bool) -> bool {
    const NEGATIONS: &[&str] = &[
        "not",
        "never",
        "no",
        "don't",
        "dont",
        "doesn't",
        "doesnt",
        "mustn't",
        "shouldn't",
        "can't",
        "cannot",
        "won't",
        "isn't",
        "aren't",
        "without",
    ];
    ws.iter().enumerate().any(|(i, w)| {
        (output_word(w) || (maybe && maybe_output(w)))
            && !ws[i.saturating_sub(3)..i]
                .iter()
                .any(|n| NEGATIONS.contains(&n.as_str()))
    })
}

/// Where the sentences of `text` end (byte offsets just past each end): after a line break or
/// ";", and after ".", "!" or "?" followed, past any closing quotes or brackets, by a space.
fn sentence_ends(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (k, &(i, c)) in chars.iter().enumerate() {
        let next = |n: usize| chars.get(n).map(|&(_, c)| c);
        match c {
            '\n' | ';' => out.push(i + 1),
            '.' | '!' | '?' => {
                let mut n = k + 1;
                while next(n).is_some_and(|c| "\"'”’`)]".contains(c)) {
                    n += 1;
                }
                if next(n).is_some_and(char::is_whitespace) {
                    out.push(chars[n].0);
                }
            }
            _ => {}
        }
    }
    out
}

/// Whether `w` (lower case) is a form of a word that asks for output: "shows", "shown",
/// "displayed", "printing", "formatted", "labelled", "titled", "replies", "returns",
/// "produces", "emits".
fn output_word(w: &str) -> bool {
    const OUTPUT: &[&str] = &[
        "show", "display", "print", "say", "read", "output", "render", "format", "label",
        "message", "title", "reply", "respond", "error", "return", "produce", "emit",
    ];
    const ENDINGS: &[&str] = &[
        "", "s", "es", "ing", "ed", "d", "n", "ted", "ting", "led", "ling",
    ];
    matches!(w, "replies" | "replied" | "producing")
        || OUTPUT.iter().any(|v| {
            w.strip_prefix(v)
                .is_some_and(|rest| ENDINGS.contains(&rest))
        })
}

/// Whether `w` (lower case) may ask for output, though it is not an output word: put, write,
/// log, send, echo, alert, notify, warn, toast, announce. Unclear goes to a test.
fn maybe_output(w: &str) -> bool {
    matches!(
        w,
        "put"
            | "puts"
            | "putting"
            | "write"
            | "writes"
            | "writing"
            | "log"
            | "logs"
            | "logged"
            | "logging"
            | "send"
            | "sends"
            | "sending"
            | "echo"
            | "echoes"
            | "echoed"
            | "alert"
            | "alerts"
            | "notify"
            | "notifies"
            | "warn"
            | "warns"
            | "toast"
            | "announce"
            | "announces"
    )
}

/// Each line of `text` that writes an exact string in another form (see [`changed_form`]),
/// or that is about it and asks for another kind of space or, in a test specification
/// (`tests`), a loose comparison, without ruling that out ("no normalising"). A line at a
/// time: the string written right in one place does not hide it written wrong in another.
/// `(string, origin, the line)`.
pub fn exact_changes(
    given: &[(String, String)],
    text: &str,
    tests: bool,
) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    // One line at a time. An instruction on the next line or split across lines
    // is not seen with the literal (TAM-103).
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    // The given strings, the longest first (see `masked` below).
    let mut exacts: Vec<&str> = given
        .iter()
        .map(|(s, _)| s.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    exacts.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for (exact, origin) in given {
        let spaced = exact.contains(' ');
        let folded = exact.to_lowercase();
        // A line about "the arrow" is about a string made of symbols and numbers, not about a
        // sentence that happens to hold a "$".
        let letters = exact.chars().filter(|c| c.is_alphabetic()).count();
        let shown = exact.chars().filter(|c| !c.is_whitespace()).count();
        let by_name = letters * 2 < shown;
        let about = |line: &str| {
            let lower = line.to_lowercase();
            exact
                .split_whitespace()
                .any(|t| t.chars().any(|c| !c.is_alphanumeric()) && whole(line, t))
                || (by_name
                    && exact.chars().flat_map(|c| symbol_names(c).iter()).any(|n| {
                        // A word of its own: "European" does not name the euro.
                        lower
                            .split(|c: char| !c.is_alphanumeric())
                            .any(|w| w == *n || w.strip_suffix('s') == Some(*n))
                    }))
        };
        // Where the string is checked, each given string that holds it in another form is
        // masked where written as given, the longest first: one given string is never another
        // given one written wrong ("€50.00→$54.25" next to "€50.00 → $54.25"). A given string
        // that does not ("€50.00") is not masked, so it cannot hide this one written wrong.
        let hiding: Vec<&str> = exacts
            .iter()
            .copied()
            .filter(|o| *o != exact.as_str() && changed_form(exact, o))
            .collect();
        for line in &lines {
            let lower = line.to_lowercase();
            let masked = hiding
                .iter()
                .fold((*line).to_owned(), |l, o| l.replace(o, "\u{1}"));
            let wrong = changed_form(exact, &masked)
                || (about(line)
                    && ((spaced && says(&lower, OTHER_SPACE))
                        || (tests
                            && (loosens(&lower)
                                || (!whole(&lower, &folded)
                                    && says(&lower, EXPLICIT_LOOSE_CASE))))))
                || (tests && whole(&lower, &folded) && loose_case_comparison(line, exact, &exacts));
            if wrong {
                out.push((exact.clone(), origin.clone(), (*line).to_owned()));
            }
        }
    }
    out
}

/// Whether `line` holds `token` not run into a longer word: "day." is not in "today.".
fn whole(line: &str, token: &str) -> bool {
    whole_offsets(line, token).next().is_some()
}

fn whole_offsets<'a>(line: &'a str, token: &'a str) -> impl Iterator<Item = usize> + 'a {
    let starts = token.starts_with(char::is_alphanumeric);
    let ends = token.ends_with(char::is_alphanumeric);
    line.match_indices(token).filter_map(move |(at, _)| {
        (!token.is_empty()
            && !(starts && line[..at].ends_with(char::is_alphanumeric))
            && !(ends && line[at + token.len()..].starts_with(char::is_alphanumeric)))
        .then_some(at)
    })
}

// ---------------------------------------------------------------------------------------
// Keeping the list.

/// The asked items of a work run, when its requirements built them.
pub(crate) fn load(conn: &Connection, workflow_id: &str) -> Result<Option<Ledger>> {
    Ok(crate::inputs::kept(conn, SCOPE, workflow_id)?.and_then(|v| serde_json::from_value(v).ok()))
}

/// Keeps a work run's asked items: built again from the same words, an item keeps the
/// person's decision on it and its proposed drop, unless `proposals` replaces that.
pub(crate) fn store(
    conn: &Connection,
    workflow_id: &str,
    run_id: &str,
    mut ledger: Ledger,
    proposals: &[(String, String)],
) -> Result<Ledger> {
    let before = load(conn, workflow_id)?.unwrap_or_default();
    for item in &mut ledger.items {
        if let Some(old) = before
            .items
            .iter()
            .find(|o| o.id == item.id && o.quote == item.quote)
        {
            item.decision.clone_from(&old.decision);
            item.proposed_drop.clone_from(&old.proposed_drop);
            item.proposed_by.clone_from(&old.proposed_by);
        }
        if let Some((_, why)) = proposals.iter().find(|(id, _)| *id == item.id) {
            if item.decision.is_none() {
                item.proposed_drop = Some(why.clone());
            }
        }
    }
    crate::inputs::keep(conn, SCOPE, workflow_id, &serde_json::to_value(&ledger)?)?;
    if ledger != before {
        let items: Vec<Value> = ledger
            .items
            .iter()
            .take(50)
            .map(|i| json!({"id": i.id, "source": i.source, "kind": i.kind, "proposedDrop": i.pending()}))
            .collect();
        ev(
            "REQUIREMENTS.ASKED.RECORDED",
            json!({
                "workflowId": workflow_id,
                "runId": run_id,
                "count": ledger.items.len(),
                "live": ledger.live().len(),
                "proposedDrops": ledger.pending().len(),
                "items": items,
            }),
        )
        .tag("workflowId", workflow_id)
        .tag("runId", run_id)
        .emit(conn)?;
    }
    Ok(ledger)
}

/// Gives work run `wf`, started again after run `from` failed, that run's asked items as they
/// stand: what the person added on cards, what they kept, and what they dropped (which stays
/// dropped). Nothing when `from` is another project's or has none.
pub(crate) fn carry(conn: &Connection, wf: &WorkflowRow, from: &str) -> Result<()> {
    let project: Option<String> = conn
        .query_row(
            "SELECT project_id FROM workflows WHERE workflow_id = ?1",
            [from],
            |r| r.get(0),
        )
        .ok();
    if project.as_deref() != Some(wf.project_id.as_str()) {
        return Ok(());
    }
    let Some(ledger) = load(conn, from)? else {
        return Ok(());
    };
    crate::inputs::keep(
        conn,
        SCOPE,
        &wf.workflow_id,
        &serde_json::to_value(&ledger)?,
    )?;
    ev(
        "REQUIREMENTS.ASKED.RECORDED",
        json!({
            "workflowId": wf.workflow_id,
            "carriedFrom": from,
            "count": ledger.items.len(),
            "live": ledger.live().len(),
            "proposedDrops": ledger.pending().len(),
            "items": ledger
                .items
                .iter()
                .take(50)
                .map(|i| json!({"id": i.id, "source": i.source, "kind": i.kind, "proposedDrop": i.pending(), "live": i.live()}))
                .collect::<Vec<_>>(),
        }),
    )
    .tag("workflowId", &wf.workflow_id)
    .emit(conn)?;
    Ok(())
}

/// The next free item id.
fn next_id(ledger: &Ledger) -> String {
    let max = ledger
        .items
        .iter()
        .filter_map(|i| i.id.strip_prefix("ASK-")?.parse::<usize>().ok())
        .max()
        .unwrap_or(0);
    format!("ASK-{}", max + 1)
}

/// Adds what the person's reply on `card` asks for to a work run's asked items, each traced
/// to the card and quoted (see [`SourceKind::Reply`]). Nothing when the requirements built
/// no list for the run. The new item ids.
pub(crate) fn add_reply(
    conn: &Connection,
    wf: &WorkflowRow,
    card: &str,
    text: &str,
) -> Result<Vec<String>> {
    let Some(mut ledger) = load(conn, &wf.workflow_id)? else {
        return Ok(Vec::new());
    };
    let added = apply_reply(&mut ledger, card, text);
    if added.is_empty() {
        return Ok(added);
    }
    let ids_with = |role: Role| -> Vec<String> {
        ledger
            .items
            .iter()
            .filter(|i| i.role == role && added.contains(&i.id))
            .map(|i| i.id.clone())
            .collect()
    };
    crate::inputs::keep(
        conn,
        SCOPE,
        &wf.workflow_id,
        &serde_json::to_value(&ledger)?,
    )?;
    ev(
        "REQUIREMENTS.ASKED.ADDED",
        json!({
            "workflowId": wf.workflow_id,
            "projectId": wf.project_id,
            "taskId": card,
            "added": added,
            "notWanted": ids_with(Role::Exclusion),
            "remarks": ids_with(Role::Remark),
            "proposedDrops": ledger
                .pending()
                .iter()
                .filter(|i| i.proposed_by.as_deref() == Some(card))
                .map(|i| i.id.clone())
                .collect::<Vec<_>>(),
            "count": ledger.items.len(),
            "live": ledger.live().len(),
        }),
    )
    .tag("workflowId", &wf.workflow_id)
    .tag("projectId", &wf.project_id)
    .emit(conn)?;
    Ok(added)
}

/// The approved requirements `document` with a criterion for each live item the person added
/// on a card after approving it that no criterion delivers yet, numbered after the document's
/// own (`AC-7: <their words> … [asks ASK-20]`). Every later step and check reads the
/// requirements through this, so a plan can name the new criteria instead of being refused
/// for criteria the requirements lack.
pub(crate) fn amend(document: &str, ledger: &Ledger) -> String {
    let criteria = criteria_asks(document);
    let delivered: BTreeSet<&str> = criteria.values().flatten().map(String::as_str).collect();
    let added: Vec<&Item> = ledger
        .live()
        .into_iter()
        .filter(|i| i.kind == SourceKind::Reply && !delivered.contains(i.id.as_str()))
        .collect();
    if added.is_empty() {
        return document.to_owned();
    }
    let mut n = criteria
        .keys()
        .filter_map(|id| {
            id.trim_start_matches(|c: char| !c.is_ascii_digit())
                .parse::<usize>()
                .ok()
        })
        .max()
        .unwrap_or(0);
    let lines: Vec<String> = added
        .iter()
        .map(|i| {
            n += 1;
            format!(
                "- AC-{n}: {} (added by the person on card {} after approval) [asks {}]",
                i.quote.replace('\n', " "),
                i.source,
                i.id
            )
        })
        .collect();
    let mut out: Vec<String> = Vec::new();
    let mut inside = false;
    let mut placed = false;
    for line in document.lines() {
        if let Some(heading) = line.trim().strip_prefix("## ") {
            if inside && !placed {
                while out.last().is_some_and(|l| l.trim().is_empty()) {
                    out.pop();
                }
                out.extend(lines.iter().cloned());
                out.push(String::new());
                placed = true;
            }
            inside = heading.trim().eq_ignore_ascii_case("acceptance criteria");
        }
        out.push(line.to_owned());
    }
    if !placed {
        if !inside {
            out.push(String::new());
            out.push("## Acceptance criteria".to_owned());
        }
        out.extend(lines);
    }
    out.join("\n")
}

fn decide(conn: &Connection, wf: &WorkflowRow, item_id: &str, decision: Decision) -> Result<()> {
    let mut ledger = load(conn, &wf.workflow_id)?.unwrap_or_default();
    let Some(item) = ledger.items.iter_mut().find(|i| i.id == item_id) else {
        return Ok(());
    };
    ev(
        "REQUIREMENTS.ASKED.DECIDED",
        json!({
            "workflowId": wf.workflow_id,
            "projectId": wf.project_id,
            "itemId": item.id,
            "source": item.source,
            "outcome": decision.outcome,
            "decidedBy": decision.by,
            "bookmarkId": decision.card,
        }),
    )
    .tag("workflowId", &wf.workflow_id)
    .tag("projectId", &wf.project_id)
    .emit(conn)?;
    item.decision = Some(decision);
    crate::inputs::keep(
        conn,
        SCOPE,
        &wf.workflow_id,
        &serde_json::to_value(&ledger)?,
    )
}

/// Whether `principal` may decide on a proposed drop: the person only.
fn may_decide(principal: &str) -> bool {
    !crate::requirements::driver::is_agent_principal(principal)
}

/// Refuses a decision on a drop card from anyone but the person.
pub(crate) fn check_answer(conn: &Connection, bookmark_id: &str, principal: &str) -> Result<()> {
    let gate = get_bookmark(conn, bookmark_id)?.map(|b| b.gate);
    if gate.as_deref() == Some(GATE) && !may_decide(principal) {
        return Err(WorkflowError::coded(
            tamma_core::ErrorCode::InvalidRequest,
            PERSON_ONLY,
            "Only the person drops part of their request.",
        ));
    }
    Ok(())
}

impl Workflows {
    /// `Some(step)` while a stage that plans or builds must wait for the person to keep or
    /// drop an asked item the requirements proposed dropping; `None` once none is waiting.
    pub(crate) fn asked_drop_hold(
        &self,
        wf: &WorkflowRow,
        stage: &StageDef,
    ) -> Result<Option<Step>> {
        if !crate::open_points::gates(stage) {
            return Ok(None);
        }
        let now = self.now();
        self.tx(|tx| loop {
            let Some(ledger) = load(tx, &wf.workflow_id)? else {
                return Ok(None);
            };
            let Some(item) = ledger.pending().first().map(|i| (*i).clone()) else {
                return Ok(None);
            };
            let gate = Gate {
                workflow_id: &wf.workflow_id,
                generation: wf.generation,
                gate: GATE,
                subject_id: &item.id,
                subject_revision: "1",
                attempt: 0,
            };
            match get_bookmark(tx, &gate.id())? {
                Some(bm) if bm.closed_at.is_none() => {
                    return Ok(Some(Step::Waiting {
                        bookmark_id: bm.bookmark_id,
                        kind: GATE.into(),
                    }))
                }
                Some(bm) => {
                    let by = bm.consumed_by.clone().unwrap_or_default();
                    let response = bm.response.clone().unwrap_or(Value::Null);
                    // Only the person's "Drop it" drops it; anything else keeps what they asked.
                    let outcome = if response["decision"] == "reject" && may_decide(&by) {
                        Outcome::Dropped
                    } else {
                        Outcome::Kept
                    };
                    decide(
                        tx,
                        wf,
                        &item.id,
                        Decision {
                            outcome,
                            by,
                            card: bm.bookmark_id,
                            at: now.clone(),
                        },
                    )?;
                }
                None => {
                    let instead = item.proposed_drop.clone().unwrap_or_default();
                    let why = match &item.proposed_by {
                        Some(card) => format!(
                            "Your reply on card {card} says: \"{}\"",
                            clip(&instead, 400)
                        ),
                        None => format!("The requirements leave it out: {}", clip(&instead, 400)),
                    };
                    let (bm, fresh) = open_bookmark(
                        tx,
                        &gate,
                        &json!({"item": item.id, "source": item.source}),
                        "asked-drop/v1",
                        &now,
                    )?;
                    if fresh {
                        create_task(
                            tx,
                            &bm.bookmark_id,
                            &NewTask {
                                kind: TASK_KIND,
                                workflow_id: wf.workflow_id.clone(),
                                issue_id: wf.issue_id.clone(),
                                project_id: wf.project_id.clone(),
                                title: "Drop part of your request?".into(),
                                summary: format!(
                                    "You asked for this ({} {}):\n\"{}\"\n\n{why}\n\nKeep it, and Tamma builds it. Drop it, and Tamma will not build it or check for it.",
                                    item.where_from(),
                                    item.source,
                                    clip(&item.quote, 600),
                                ),
                                subject: json!({"kind": "asked_item", "id": item.id, "source": item.source}),
                                action_key: DocumentTypeKey::AcceptanceCriteria.action_key(),
                                reason: "only the person drops part of their request".into(),
                                always_escalate: true,
                            },
                            &now,
                        )?;
                    }
                    return Ok(Some(Step::Waiting {
                        bookmark_id: bm.bookmark_id,
                        kind: GATE.into(),
                    }));
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: &str, text: &str) -> Source {
        Source {
            id: id.into(),
            kind: SourceKind::Message,
            text: text.into(),
        }
    }

    #[test]
    fn the_person_saying_what_tamma_assumed_makes_it_theirs() {
        let src = |id: &str, kind, text: &str| Source {
            id: id.into(),
            kind,
            text: text.into(),
        };
        let l = build(&[
            src(
                "run:change1",
                SourceKind::Assumption,
                "Bookings may cross midnight.",
            ),
            src(
                "run:change2",
                SourceKind::Answer,
                "Bookings may cross midnight.",
            ),
        ]);
        assert_eq!(l.items.len(), 1);
        assert_eq!(l.items[0].kind, SourceKind::Answer);
        assert_eq!(l.items[0].source, "run:change2");
        assert!(l.items[0].live());
        // Tamma repeating the person's words leaves them the person's.
        let l = build(&[
            src("m1", SourceKind::Message, "Bookings may cross midnight."),
            src(
                "run:change1",
                SourceKind::Assumption,
                "Bookings may cross midnight.",
            ),
        ]);
        assert_eq!(l.items[0].kind, SourceKind::Message);
        assert_eq!(l.items[0].source, "m1");
    }

    #[test]
    fn a_sign_moves_in_front_of_its_number_and_nothing_else_moves() {
        let s = |t: &str| skeleton(&signs_first(t)).into_iter().collect::<String>();
        assert_eq!(s("50.00 € → 54.25 $"), "€50.00→$54.25");
        assert_eq!(s("€50.00 → $54.25"), "€50.00→$54.25");
        assert_eq!(s("12,5 %"), "%12,5");
        assert_eq!(s("Sort Z→A"), "SortZ→A");
        assert_eq!(s("$ alone"), "$alone");
        assert_eq!(s("1. 50 €"), "1.€50");
        assert_eq!(s("note 1. € sign"), "note1.€sign");
        assert_eq!(s("row 1, $ sign"), "row1,$sign");
        assert_eq!(s("1. €50.00"), "1.€50.00");
        assert_eq!(s("Buy 2 $50"), "Buy2$50");
        assert_eq!(s("1,234.50 €"), "€1,234.50");
        assert!(changed_form("€50.00 → $54.25", "Pay 50.00 € → 54.25 $ now"));
        assert!(!changed_form("€50.00 → $54.25", "Pay $54.25 → €50.00 now"));
        assert!(!changed_form("Sort A→Z", "Click Sort Z→A"));
        assert!(!changed_form("room 12 → 14", "room 14 → 12"));
    }

    #[test]
    fn a_plain_space_between_words_is_a_word_break_not_a_changed_string() {
        // The gridcalc test plan: the article "A" before "1,300" is not the cell "A1".
        let line = "A 1,300-cell chain covering every cell in columns A to Z and rows 1 to 50.";
        assert!(!changed_form("A1", line));
        assert!(!changed_form(
            "Grandtotal",
            "the grand total is Grand total"
        ));
        // Spaces that are not plain, or around symbols, still change the string.
        assert!(changed_form("A1", "cell A\u{00A0}1"));
        assert!(changed_form("A1", "cell A\u{200B}1"));
        assert!(changed_form("Sort A→Z", "Sort A → Z"));
        assert!(changed_form("€50.00 → $54.25", "€50.00→$54.25"));
        // A space the string has, dropped or doubled, is still a change.
        assert!(changed_form("Grand total", "Grandtotal"));
        assert!(changed_form("Grand total", "Grand  total"));
        assert!(changed_form("Grand total", "Grand\u{00A0}total"));
        assert!(changed_form("room 12 → 14", "room 12 → 1 4"));
        assert!(changed_form("1300", "a 1 300-cell chain"));
    }

    #[test]
    fn a_lone_symbol_is_not_a_one_symbol_string_written_wrong() {
        // tabby-currency, local run i23t: the requirements give " → ", and the brief was sent
        // back four times for naming the arrow ("USD rows have no '→'", "with ordinary spaces
        // around →.") and for shorthand in a test note ("usd 1 (135→1)").
        let given = vec![
            (" → ".to_owned(), "ASK-35".to_owned()),
            ("€50.00 → $54.25".to_owned(), "ASK-6".to_owned()),
        ];
        let text = "USD rows have no '→'; hasRateControl false\n\
                    usd 1 (135→1); each converts to 0\n\
                    Row text: '€50.00 → $54.25' with ordinary spaces around →.";
        assert!(exact_changes(&given, text, true).is_empty());
        // The amounts run together are still the longer given string written wrong.
        let wrong = exact_changes(&given, "Row text: '€50.00→$54.25'", true);
        assert_eq!(wrong.len(), 1);
        assert_eq!(wrong[0].1, "ASK-6");
    }

    #[test]
    fn a_refused_unsupported_input_and_a_far_colon_leave_nothing_out() {
        // tabby-currency, local run i29n: the brief was sent back for twelve asked items it
        // only cited, after "unsupported currencies" (input the program refuses) and a colon
        // far after "unsupported" ("Decisions settled here: (1) …").
        let l = build(&[message(
            "m1",
            "## Goals\n- `POST /api/groups/:id/expenses` takes two optional fields:\n- `currency`: `\"USD\"`, `\"EUR\"` or `\"GBP\"`. The default is `\"USD\"`.\n- `400` for an invalid rate or a USD expense;\n- `404` for an unknown group or expense.\n",
        )]);
        let ids: Vec<String> = l.live().iter().map(|i| i.id.clone()).collect();
        assert_eq!(ids.len(), 4, "{ids:?}");
        let cited = ids.join(", ");
        let refused = format!(
            "AC-2 POST /api/groups/:id/expenses rejects USD with non-empty rate and unsupported currencies ({cited})."
        );
        assert!(contradictions(&l, &refused, &[]).is_empty());
        let far = format!(
            "Live rates are not supported, and the architecture decisions settled here: (1) 400 invalid rate or USD expense, 404 unknown group or expense; (2) {cited}."
        );
        assert!(contradictions(&l, &far, &[]).is_empty());
        // A list right after the phrase, or "unsupported" said of the items, still counts.
        let listed = "Unsupported for now: the GBP currency choice.";
        assert_eq!(contradictions(&l, listed, &[]).len(), 1);
        let said = format!("The currency field is unsupported ({}).", ids[1]);
        assert_eq!(contradictions(&l, &said, &[]).len(), 1);
    }

    #[test]
    fn a_broad_kind_left_after_the_kept_part_is_not_an_item_it_shares_two_words_with() {
        // tabby-currency, local run i29n: "Editing expense fields other than rate" was taken
        // as leaving out "`POST …/expenses` takes two optional fields" (words "expense fields").
        let l = build(&[message(
            "m1",
            "## Goals\n- `POST /api/groups/:id/expenses` takes two optional fields:\n",
        )]);
        let scope = vec![
            "Editing expense fields other than rate (such as description, amount, paidBy, currency, or split) via PATCH.".to_owned(),
        ];
        assert!(contradictions(&l, "", &scope).is_empty());
        // The same kind of clause still leaves out an item it says most of.
        let l = build(&[message(
            "m1",
            "## Goals\n- Expense fields can be edited after saving.\n",
        )]);
        assert_eq!(contradictions(&l, "", &scope).len(), 1);
    }

    #[test]
    fn leaving_out_everything_other_than_the_asked_choices_does_not_drop_them() {
        // tabby-currency, local run i11t: the requirements put "Currencies other than USD,
        // EUR and GBP" out of scope, and Tamma asked the person to drop the currency choice.
        let l = build(&[message(
            "m1",
            "## Goals\n- `currency`: `\"USD\"`, `\"EUR\"` or `\"GBP\"`. The default is `\"USD\"`.\n",
        )]);
        let kept = vec!["Currencies other than USD, EUR and GBP".to_owned()];
        assert!(contradictions(&l, "", &kept).is_empty());
        let except = vec!["Any currency except USD, EUR or GBP.".to_owned()];
        assert!(contradictions(&l, "", &except).is_empty());
        // Leaving the named choices out is still caught.
        let dropped = vec!["The EUR and GBP currency choices are out of scope.".to_owned()];
        assert_eq!(contradictions(&l, "", &dropped).len(), 1);
    }

    #[test]
    fn a_message_with_a_list_gives_its_list_items_and_prose_and_skips_questions() {
        let l = build(&[message(
            "m1",
            "# Title\n\n## Context\nProse here. More prose.\n\n## Goals\n- Do A, B or C.\n- Keep D.\n\n## Open questions\n- What about E?\n",
        )]);
        let quotes: Vec<&str> = l.items.iter().map(|i| i.quote.as_str()).collect();
        assert_eq!(
            quotes,
            vec!["Prose here.", "More prose.", "Do A, B or C.", "Keep D."]
        );
        assert_eq!(l.items[0].id, "ASK-1");
        assert_eq!(l.items[3].id, "ASK-4");
        assert_eq!(l.items[1].source, "m1");
    }

    #[test]
    fn a_message_without_a_list_gives_its_sentences_and_answers_skip_deferrals() {
        let l = build(&[
            message(
                "m1",
                "Use npm run test. Is that fine? \"This one\" moves one.",
            ),
            Source {
                id: "a1".into(),
                kind: SourceKind::Answer,
                text: "I don't know; the ticket doesn't say. It is up to you. Keep the series id."
                    .into(),
            },
        ]);
        let quotes: Vec<&str> = l.items.iter().map(|i| i.quote.as_str()).collect();
        assert_eq!(
            quotes,
            vec![
                "Use npm run test.",
                "\"This one\" moves one.",
                "Keep the series id."
            ]
        );
        assert_eq!(l.items[2].kind, SourceKind::Answer);
    }

    /// #1229: an answer that says the ticket leaves it open asks for nothing. A request in the
    /// same answer is kept, and a report that something in the product is missing is a request.
    #[test]
    fn an_answer_that_the_ticket_does_not_specify_is_not_an_ask() {
        let asks = |text: &str| -> Vec<String> {
            let answer = Source {
                id: "a1".into(),
                kind: SourceKind::Answer,
                text: text.into(),
            };
            build(&[answer])
                .items
                .into_iter()
                .map(|i| i.quote)
                .collect()
        };
        for open in [
            "No preference; the ticket doesn't specify that.",
            "No preference; the ticket doesn’t specify that…",
            "The ticket does not specify that.",
            "The requirements don't mention it.",
        ] {
            assert_eq!(asks(open), Vec::<String>::new(), "{open}");
        }
        assert_eq!(
            asks("The ticket doesn't specify that, but show the old time too"),
            ["show the old time too"]
        );
        for request in [
            "The export doesn't specify the currency.",
            "The ticket page doesn't mention the owner.",
        ] {
            assert_eq!(asks(request), [request]);
        }
        // Kept whole when anything of substance follows: an extra ask is seen, a lost one isn't.
        for (text, kept) in [
            ("The API request doesn't specify a content type.", None),
            (
                "The support ticket doesn't state the customer's name.",
                None,
            ),
            ("The error description doesn't mention the field.", None),
            ("The error description doesn't mention it.", None),
            (
                "The spec doesn't define a rate limit so cap it at 100 per minute.",
                None,
            ),
            (
                "The spec doesn't define that so cap it at 100 per minute.",
                None,
            ),
            ("The ticket doesn't cover exports: add CSV export", None),
            ("The ticket doesn't cover that: add CSV export", None),
            (
                "The ticket doesn't cover that, so add CSV export",
                Some("so add CSV export"),
            ),
        ] {
            assert_eq!(asks(text), [kept.unwrap_or(text)], "{text}");
        }
        // The list is English only: the same answer in Arabic is still read as an ask.
        assert_eq!(asks("لا تفضيل؛ التذكرة لا تحدد ذلك.").len(), 1);
    }

    /// Only an answer can say that the ticket leaves something open. In the ticket or a message
    /// the same words are part of the request.
    #[test]
    fn a_ticket_that_says_something_is_not_specified_asks_for_it() {
        for text in [
            "The API request doesn't specify a content type.",
            "The support ticket doesn't state the customer's name.",
            "The error description doesn't mention the field.",
            "The spec doesn't define a rate limit so cap it at 100 per minute.",
            "The ticket doesn't cover exports: add CSV export",
            "The ticket doesn't specify that.",
        ] {
            for written in [text.to_owned(), format!("- {text}")] {
                let l = build(&[message("m1", &written)]);
                assert_eq!(quotes(&l), [text], "{written}");
            }
            // A person's reply on a card is a message too.
            let l = build(&[Source {
                id: "r1".into(),
                kind: SourceKind::Reply,
                text: text.into(),
            }]);
            assert_eq!(quotes(&l), [text]);
        }
    }

    /// An id anywhere in the sentence is what it is about, not only next to the phrase.
    #[test]
    fn an_id_before_the_colon_names_the_item() {
        let l = build(&[message(
            "m1",
            "When a booking is cancelled, the room is free for that time again.",
        )]);
        for text in [
            "Note on ASK-1: freeing the room when a booking is cancelled is not supported.",
            "ASK-1: freeing the room is not supported.",
            "About ASK-1: this is not supported.",
            "See ASK-1, out of scope: Excel, PDF",
        ] {
            let found = contradictions(&l, text, &[]);
            assert_eq!(found.len(), 1, "{text}: {found:?}");
            assert!(found[0].by_id, "{text}: {found:?}");
            let plan = document_violations(
                &l,
                DocumentTypeKey::TestSpec,
                &serde_json::json!({"summary": text}),
                None,
            );
            assert_eq!(plan.len(), 1, "{text}: {plan:?}");
            assert_eq!(plan[0].code, CONTRADICTED);
        }
        // Another sentence's id is not this one's.
        assert!(contradictions(&l, "T1 delivers ASK-1. Excel is not supported.", &[]).is_empty());
    }

    /// The text of an out of scope entry that names an item leaves it out, whatever its `drops`
    /// says, and a real drop with no criterion is found with `drops: []` too.
    #[test]
    fn an_id_in_an_out_of_scope_entry_wins_over_its_drops() {
        let l = build(&[message(
            "m1",
            "- When a booking is cancelled, the room is free for that time again\n- Export the bookings as CSV",
        )]);
        let both = "## Acceptance criteria\n\n- AC-1: The room is free again. [asks ASK-1]\n- AC-2: CSV export. [asks ASK-2]\n";
        let left_out = |document: &str, text: &str, drops: &[&str]| -> Vec<String> {
            let line = ScopeLine {
                text: text.into(),
                drops: Some(drops.iter().map(|d| (*d).to_owned()).collect()),
            };
            requirements_problems(&l, document, &[line])
                .into_iter()
                .filter(|p| p.left_out)
                .map(|p| p.item.id.clone())
                .collect()
        };
        let named = "ASK-1: freeing the room is out of scope";
        assert_eq!(left_out(both, named, &[]), ["ASK-1"]);
        assert_eq!(left_out(both, named, &["ASK-2"]), ["ASK-1", "ASK-2"]);
        assert_eq!(
            left_out(both, "Restoring a cancelled booking", &[]),
            [""; 0]
        );
        let one = "## Acceptance criteria\n\n- AC-1: CSV export. [asks ASK-2]\n";
        assert_eq!(
            left_out(one, "Freeing the room when a booking is cancelled", &[]),
            ["ASK-1"]
        );
    }

    #[test]
    fn ids_are_whole_words() {
        assert!(cites("covers ASK-3 and AC-1", "ASK-3"));
        assert!(!cites("covers ASK-30", "ASK-3"));
        assert!(!cites("covers XASK-3", "ASK-3"));
    }

    /// A sentence whose lowercase has the same byte length but other offsets (one character
    /// grows, another shrinks) is taken whole, never sliced inside a character.
    #[test]
    fn a_sentence_whose_lowercase_moves_the_offsets_is_taken_whole() {
        let sentence = "İstanbul: moving is not supported→ẞ";
        assert_eq!(sentence.len(), sentence.to_lowercase().len());
        assert_eq!(left_out_clauses(sentence), [sentence]);
    }

    #[test]
    fn a_list_after_a_colon_is_split_into_clauses() {
        let clauses = left_out_clauses(
            "Out of scope, per the approved requirements: moving to another room, changing the title, and RRULE in the feed.",
        );
        assert_eq!(
            clauses,
            vec![
                "moving to another room",
                "changing the title",
                "RRULE in the feed."
            ]
        );
    }

    fn with_reply(text: &str) -> Ledger {
        let mut l = build(&[message("m1", "Export invoices as CSV.")]);
        apply_reply(&mut l, "task-1", text);
        l
    }

    fn roles(text: &str) -> Vec<(String, Role)> {
        reply_units(text)
    }

    fn one(quote: &str, role: Role) -> Vec<(String, Role)> {
        vec![(quote.to_owned(), role)]
    }

    /// A reply that only says how to fix the plan is recorded as remarks: it asks for
    /// nothing.
    #[test]
    fn a_reply_that_only_says_how_to_fix_the_plan_asks_for_nothing() {
        assert_eq!(
            roles("Split task 3 into two. Rename TC-2."),
            [
                ("Split task 3 into two.".to_owned(), Role::Remark),
                ("Rename TC-2.".to_owned(), Role::Remark)
            ]
        );
        let l = with_reply("Split task 3 so it should include the tests.");
        assert_eq!(l.items[1].role, Role::Remark);
        assert_eq!(l.live().len(), 1);
        assert_eq!(amend("# R", &l), "# R");
        assert!(l.brief().unwrap().contains("a remark on a document"));
    }

    /// Every sentence of a free-text reply is traced: an ask is built, a sentence that says
    /// something is not wanted is recorded and never built.
    #[test]
    fn every_free_text_card_reply_is_traced() {
        assert_eq!(
            roles("Show it like '€50.00 → $54.25'."),
            one("Show it like '€50.00 → $54.25'.", Role::Ask)
        );
        assert_eq!(
            roles("Yes, do the PATCH too."),
            one("Yes, do the PATCH too.", Role::Ask)
        );
        assert_eq!(
            roles("PDF is in scope. It answers 200. I don't know the rest. Thanks!"),
            [
                ("PDF is in scope.".to_owned(), Role::Ask),
                ("It answers 200.".to_owned(), Role::Ask)
            ]
        );
        for no in [
            "The PATCH endpoint is not in scope for this release.",
            "We don't need the PDF export.",
            "Don't support PATCH.",
        ] {
            assert_eq!(roles(no), one(no, Role::Exclusion));
        }
        // A clause too short to say anything on its own goes with the one before it.
        assert_eq!(
            roles("The PATCH endpoint is not in scope, as discussed."),
            one(
                "The PATCH endpoint is not in scope, as discussed.",
                Role::Exclusion
            )
        );
        // A constraint is an ask, though it says "don't".
        assert_eq!(
            roles("Don't change the data file format."),
            one("Don't change the data file format.", Role::Ask)
        );
        let l = with_reply("Show it like '€50.00 → $54.25'.");
        assert_eq!(l.items[1].exact, ["€50.00 → $54.25"]);
        assert!(l.items[1].live());
    }

    /// "We don't need the PDF export" is recorded and never built, and proposes dropping
    /// the PDF item the person asked for earlier: they keep or drop it on its card.
    #[test]
    fn a_reply_turns_from_what_is_not_wanted_to_what_is() {
        for text in [
            "We don't need the PDF export, PNG instead.",
            "We don't need the PDF export, PNG rather.",
        ] {
            assert_eq!(
                roles(text).last().map(|(_, r)| *r),
                Some(Role::Ask),
                "{text}"
            );
        }
        // A "no" before the negation does not turn it round.
        assert_eq!(
            roles("No we don't need the PDF export.")[0].1,
            Role::Exclusion
        );
        assert_eq!(
            roles("We really can't leave out the undo button.")[0].1,
            Role::Ask
        );
        assert_eq!(roles("We dont leave out the undo button.")[0].1, Role::Ask);
    }

    #[test]
    fn a_reply_that_says_something_is_not_wanted_proposes_dropping_it() {
        let mut l = build(&[message("m1", "Export invoices as CSV.")]);
        apply_reply(&mut l, "task-1", "Also export the feed as PDF.");
        let added = apply_reply(&mut l, "task-2", "We don't need the PDF export.");
        assert_eq!(added, ["ASK-3"]);
        assert_eq!(l.items[2].role, Role::Exclusion);
        assert!(!l.items[2].live());
        assert_eq!(
            l.live().len(),
            2,
            "the PDF item stays asked until the person drops it"
        );
        let pdf = &l.items[1];
        assert_eq!(
            pdf.proposed_drop.as_deref(),
            Some("We don't need the PDF export.")
        );
        assert_eq!(pdf.proposed_by.as_deref(), Some("task-2"));
        assert!(pdf.pending());
        assert!(l.items[0].proposed_drop.is_none());
        // Never added to the requirements.
        assert!(!amend("# R", &l).contains("We don't need"));
        assert!(l.brief().unwrap().contains(
            "\"We don't need the PDF export.\" (the person does not want this: do not build it)"
        ));
    }

    #[test]
    fn the_requirements_gain_a_criterion_for_each_added_item_where_their_criteria_are() {
        let l = with_reply("Also export as PDF.");
        let line = "- AC-3: Also export as PDF. (added by the person on card task-1 after approval) [asks ASK-2]";
        // In the middle of the document: at the end of the criteria, before the next section.
        let doc = "# R\n\n## Acceptance criteria\n- AC-1: CSV. [asks ASK-1]\n- AC-2: Fast.\n\n## Out of scope\n- Import\n";
        assert_eq!(
            amend(doc, &l),
            format!("# R\n\n## Acceptance criteria\n- AC-1: CSV. [asks ASK-1]\n- AC-2: Fast.\n{line}\n\n## Out of scope\n- Import")
        );
        // The criteria last.
        let doc = "## Acceptance criteria\n- AC-1: CSV. [asks ASK-1]\n- AC-2: Fast.";
        assert_eq!(amend(doc, &l), format!("{doc}\n{line}"));
        // No criteria section: one is added.
        assert_eq!(
            amend("# R", &l),
            "# R\n\n## Acceptance criteria\n- AC-1: Also export as PDF. (added by the person on card task-1 after approval) [asks ASK-2]"
        );
        // Once a criterion delivers it, or the person dropped it, nothing is added.
        let delivered = "## Acceptance criteria\n- AC-1: CSV and PDF. [asks ASK-1, ASK-2]";
        assert_eq!(amend(delivered, &l), delivered);
        let mut dropped = l.clone();
        dropped.items[1].decision = Some(Decision {
            outcome: Outcome::Dropped,
            by: "local:test".into(),
            card: "bm".into(),
            at: String::new(),
        });
        assert_eq!(amend("# R", &dropped), "# R");
    }

    fn answer(id: &str, text: &str) -> Source {
        Source {
            id: id.into(),
            kind: SourceKind::Answer,
            text: text.into(),
        }
    }

    fn quotes(l: &Ledger) -> Vec<&str> {
        l.items.iter().map(|i| i.quote.as_str()).collect()
    }

    /// The prose of a message that also has a list is the person's too: an ask in it is an
    /// item, next to the list items, in the order written. A lead-in ("Constraints:") is not.
    #[test]
    fn prose_in_a_message_with_a_list_is_dropped() {
        let l = build(&[message(
            "m1",
            "Please let people move a booking to another room.\n\nConstraints:\n- Keep the series id.\n- No new packages.",
        )]);
        assert_eq!(
            quotes(&l),
            [
                "Please let people move a booking to another room.",
                "Keep the series id.",
                "No new packages."
            ]
        );
        // A fenced block (a log the person pasted) is not an ask.
        let l = build(&[message(
            "m1",
            "Fix the log line.\n\n```\nGET /api 200 OK. Done.\n```\n\n- Keep it short.",
        )]);
        assert_eq!(quotes(&l), ["Fix the log line.", "Keep it short."]);
    }

    /// A request in the form of a question ("Can you …?") asks for something; a real
    /// question does not.
    #[test]
    fn a_question_form_request_is_lost() {
        let l = build(&[message(
            "m1",
            "Can you move a booking to another room? Keep the series id.",
        )]);
        assert_eq!(
            quotes(&l),
            [
                "Can you move a booking to another room?",
                "Keep the series id."
            ]
        );
        // With a list, and a quoted exact string in the prose.
        let l = build(&[message(
            "m1",
            "Could you show the total like '€50.00 → $54.25'? Which page is it on?\n\n- Keep the series id.",
        )]);
        assert_eq!(
            quotes(&l),
            [
                "Could you show the total like '€50.00 → $54.25'?",
                "Keep the series id."
            ]
        );
        assert_eq!(l.items[0].exact, ["€50.00 → $54.25"]);
    }

    /// A clause that leaves something open drops that clause, not the sentence it is in.
    #[test]
    fn defers_swallows_a_whole_sentence_with_an_exact_string() {
        let l = build(&[answer(
            "a1",
            "Show it like '€50.00 → $54.25', no preference on the rest.",
        )]);
        assert_eq!(quotes(&l), ["Show it like '€50.00 → $54.25'"]);
        assert_eq!(l.items[0].exact, ["€50.00 → $54.25"]);
        let l = build(&[answer(
            "a1",
            "Use the euro sign, your call on the colour; keep the arrow.",
        )]);
        assert_eq!(quotes(&l), ["Use the euro sign; keep the arrow."]);
        // In a message's list item too.
        let l = build(&[message(
            "m1",
            "- Show it like '€50.00 → $54.25', no preference on the rest.",
        )]);
        assert_eq!(quotes(&l), ["Show it like '€50.00 → $54.25'"]);
        // A sentence that only leaves things open is no item.
        assert!(
            build(&[answer("a1", "I don't know; the ticket doesn't say.")])
                .items
                .is_empty()
        );
    }

    /// Two items are one only when their text is the same, symbols and all.
    #[test]
    fn same_words_different_symbols_are_one_item() {
        let l = build(&[message(
            "m1",
            "Convert €50.00 to $54.25. Convert $50.00 to €54.25. Use 1.085 as the rate. Use 1,085 as the rate.",
        )]);
        assert_eq!(
            quotes(&l),
            [
                "Convert €50.00 to $54.25.",
                "Convert $50.00 to €54.25.",
                "Use 1.085 as the rate.",
                "Use 1,085 as the rate."
            ]
        );
        let l = build(&[
            message("m1", "Keep the series id."),
            answer("a1", "Keep the series id."),
        ]);
        assert_eq!(quotes(&l), ["Keep the series id."]);
    }

    fn row() -> Vec<(String, String)> {
        vec![("€50.00 → $54.25".to_owned(), "ASK-1".to_owned())]
    }

    fn changed(text: &str, tests: bool) -> Vec<String> {
        exact_changes(&row(), text, tests)
            .into_iter()
            .map(|(_, _, said)| said)
            .collect()
    }

    /// A line is about the string only where it holds a token of it as a word of its own:
    /// "$54.250" is another amount, and "day." is not in "today.".
    #[test]
    fn a_token_run_into_a_longer_word_is_not_the_string() {
        assert!(changed("The fee of $54.250 uses non-breaking spaces.", false).is_empty());
        assert_eq!(
            changed("The $54.25 uses non-breaking spaces.", false).len(),
            1
        );
    }

    /// Each line is checked on its own: the string written right in one place does not hide
    /// it written wrong in another.
    #[test]
    fn exact_string_right_in_one_place_and_wrong_in_another_is_not_flagged() {
        assert_eq!(
            changed(
                "The list row reads €50.00 → $54.25.\nThe detail row reads €50.00\u{a0}→\u{a0}$54.25.",
                false
            ),
            ["The detail row reads €50.00\u{a0}→\u{a0}$54.25."]
        );
        // On one line too.
        let both = "Right: €50.00 → $54.25; wrong: €50.00 -> $54.25";
        assert_eq!(changed(both, false), [both]);
    }

    /// Any character changed is a change: another arrow, the symbols moved, a zero-width
    /// character.
    #[test]
    fn an_exact_string_changed_in_any_character_is_caught() {
        for said in [
            "The row reads €50.00 -> $54.25.",
            "The row reads 50.00 € → 54.25 $.",
            "The row reads €50.00 →\u{200b} $54.25.",
            "The row reads €50.00 \u{2192}\u{fe0f} $54.25.",
        ] {
            assert_eq!(changed(said, false), [said], "{said:?}");
        }
        assert!(changed("The row reads €50.00 → $54.25.", false).is_empty());
        // Numbers that are not the row are not a change of it.
        assert!(changed("The rate is 1.085 and 50.00 EUR gives $54.25 at it.", true).is_empty());
    }

    #[test]
    fn case_insensitive_ordering_is_separate_from_an_exact_comparison() {
        let given = vec![("=B2*C2".to_owned(), "AC-4".to_owned())];
        for said in [
            "Ascending orders numbers, case-insensitive text, FALSE, TRUE. Assert `=B2*C2` byte for byte.",
            "Ascending orders numbers (9 before 10), case-insensitive text, FALSE, TRUE. Assert the moved row-3 formula at row 2 equals `=B2*C2` byte for byte.",
            "The formula is exactly `=B2*C2`; text sorting is case insensitive.",
        ] {
            assert!(exact_changes(&given, said, true).is_empty(), "{said}");
        }
        for said in [
            "The formula is `=B2*C2`; text sorting is case insensitive.",
            "Compare `=B2*C2` with a case-insensitive match.",
            "Expect `=B2*C2`. Use a case insensitive comparison.",
            "Expect `=B2*C2`. Compare the sorted result case-insensitively.",
            "Expect `=B2*C2`. Use a case-insensitive match after sorting.",
            "Expect `=B2*C2`. Not strict — use case-insensitive matching.",
            "Use case-insensitive sorting for `=B2*C2`.",
            "Sorting is case-insensitive. Assert `=B2 * C2` byte for byte.",
            "Sorting is case-insensitive. Assert `=B2*C2` after normalising.",
            "Sorting is case-insensitive. Expect `=B2*C2`. Compare it case-insensitively.",
        ] {
            assert_eq!(exact_changes(&given, said, true).len(), 1, "{said}");
        }
    }

    /// Review of #790: the discount for case-insensitive sorting must not let a real
    /// loosening through. Before the change every one of these lines raised EXACT_CHANGED
    /// (a "case-insensitive" mention on a line that is about the string).
    #[test]
    fn case_insensitive_sorting_discount_does_not_hide_a_loose_comparison() {
        let given = vec![("=B2*C2".to_owned(), "AC-4".to_owned())];
        let mut missed = Vec::new();
        for said in [
            // The sort sentence is split from the sentence that loosens the formula.
            "Ordering is case-insensitive; the formula equals =b2*c2. Expect `=B2*C2`.",
            "Sorting is case-insensitive, e.g. `=B2*C2` and `=b2*c2` are the same.",
            "Sorting is case-insensitive, i.e. `=B2*C2` and `=b2*c2` are the same.",
            "Expect `=B2*C2`. Sorting is case-insensitive. Treat the formula the same way.",
            "Expect `=B2*C2`; sorting is case-insensitive; read the formula the same way.",
            // A lower-case spelling of the literal is not "about" it (case-sensitive match).
            "Expect `=B2*C2`. Sorting is case-insensitive, so `=b2*c2` is acceptable.",
            "Expect `=B2*C2`. Sorting is case-insensitive: `=b2*c2` is fine.",
            // The comparison verb is not on the deny-list ("compar|match|assert|equal|check|verif").
            "Expect `=B2*C2`. Sort the result and test it case-insensitively.",
            "Expect `=B2*C2`. Sort the rows, then validate the formula case-insensitively.",
            // A sorting word in the sentence is not what the case-insensitivity is about.
            "Expect `=B2*C2`. The formula, like the sort order, is case-insensitive.",
        ] {
            if exact_changes(&given, said, true).len() != 1 {
                missed.push(said);
            }
        }
        assert!(missed.is_empty(), "not flagged: {missed:#?}");
    }

    /// Review of #790 (older than the change: neither the old nor the new check knows these
    /// ways to say "ignore the case"): each loosens the comparison of the literal.
    #[test]
    fn other_ways_to_ignore_case_are_a_loose_comparison() {
        let given = vec![("=B2*C2".to_owned(), "AC-4".to_owned())];
        let mut missed = Vec::new();
        for said in [
            "Expect `=B2*C2`. Compare it ignoring case.",
            "Expect `=B2*C2`. Compare it regardless of case.",
            "Expect `=B2*C2`. Compare it case-folded.",
            "Expect `=B2*C2`. Compare the lowercased text.",
            "Expect `=B2*C2`. Compare with toLowerCase().",
            "Expect `=B2*C2`. Compare it case\u{2011}insensitive.",
            "Expect `=B2*C2`. Compare it case\u{2013}insensitive.",
            "Expect `=B2*C2`. Compare it case  insensitive.",
            "Expect `=B2*C2`. Compare it insensitive to case.",
            "Expect `=B2*C2`. Compare it case-agnostic.",
        ] {
            if exact_changes(&given, said, true).len() != 1 {
                missed.push(said);
            }
        }
        assert!(missed.is_empty(), "not flagged: {missed:#?}");
    }

    #[test]
    fn an_ordered_list_does_not_excuse_another_spelling_or_a_loose_assertion() {
        let given = vec![("=B2*C2".to_owned(), "AC-4".to_owned())];
        for said in [
            "Ascending orders numbers, case-insensitive text, FALSE, TRUE. Expect `=B2*C2` or `=b2*c2`.",
            "Ascending orders numbers, case-insensitive text, FALSE, TRUE. Treat `=B2*C2` the same way.",
            "Ascending orders numbers, case-insensitive text, FALSE, TRUE. Compare `=B2*C2` ignoring case.",
            "Ascending orders numbers, case-insensitive text, FALSE, TRUE. Assert `=B2*C2` byte for byte. Accept `=b2*C2` too.",
            "Ascending orders numbers, case-insensitive text, FALSE, TRUE. Assert `=b2*c2` byte for byte.",
            "Text sorting is case insensitive. Treat the formula `=B2*C2` the same way.",
            "Expect `=B2*C2`. Use the same comparison as for text. Text sorting is case insensitive.",
        ] {
            assert_eq!(exact_changes(&given, said, true).len(), 1, "{said}");
        }
    }

    #[test]
    fn only_fixed_nouns_and_explicitly_strict_case_instructions_are_exempt() {
        let given = vec![("=B2*C2".to_owned(), "AC-4".to_owned())];
        for said in [
            "The test does not ignore case when it compares `=B2*C2`.",
            "Expect exactly `=B2*C2`. The comparison is case-sensitive.",
            "Assert `=B2*C2` exactly. The test must not ignore case. Respect case.",
            "Respect case when checking `=B2*C2`.",
            "Check `=B2*C2` with exact case.",
            "This test case expects `=B2*C2`.",
            "An edge case contains `=B2*C2`.",
            "In case of a tie, keep `=B2*C2`.",
            "This use case preserves `=B2*C2`.",
            "Check `=B2*C2` exactly.\nIgnore case for sorting.",
        ] {
            assert!(exact_changes(&given, said, true).is_empty(), "{said}");
        }
        for said in [
            "Expect `=B2*C2`. The comparison is case-sensitive.",
            "Expect `=B2*C2`. The test must not ignore case.",
            "In case of a tie, this use case preserves `=B2*C2`.",
            "Compare `=B2*C2` without ignoring case.",
            "Expect `=B2*C2`. Never use toLowerCase().",
            "Compare `=B2*C2` exactly, no case\u{2011}folding or case  insensitive matching.",
            "Compare `=B2*C2` with no case\u{2013}agnostic matching.",
            "Expect `=B2*C2`. Ignore\t\u{a0}case.",
            "Expect `=B2*C2`. Don't be strict -- ignore case.",
            "Expect `=B2*C2`. Don't be case-sensitive.",
            "Expect `=B2*C2`. Use check_no_ignore_case.",
            "Expect `=B2*C2`. Use notEqualIgnoreCase.",
            "Expect `=B2*C2`. Case-sensitive: false.",
            "Expect `=B2*C2`. Respect case but lower the input first.",
            "Expect `=B2*C2`. Do not respect case.",
            "Expect `=B2*C2`. The test case ignores case.",
            "Expect `=b2*c2`. Keep the casing flexible.",
            "Expect `=B2*C2`. Fold it.",
            "Expect `=B2*C2`. Use upper or lower.",
            "Expect `=B2*C2`. No case folding.",
            "Expect `=B2*C2`. Never use NO_CASE.",
            "Expect `=B2*C2`. Never use ignoreCase.",
            "Expect `=B2*C2`. No case-insensitive comparisons.",
            "Assert `=B2*C2` without case folding.",
        ] {
            assert_eq!(exact_changes(&given, said, true).len(), 1, "{said}");
        }
    }

    #[test]
    fn every_ordering_shape_requires_only_order_and_strict_assertion_sentences() {
        let given = vec![("=B2*C2".to_owned(), "AC-4".to_owned())];
        for order in [
            "Ascending orders numbers (9 before 10), case-insensitive text, FALSE, TRUE.",
            "Text sorting is case insensitive.",
            "Use Excel's order (numbers, text ignoring case, FALSE, TRUE).",
        ] {
            let good = format!("Assert `=B2*C2` byte for byte. {order}");
            assert!(exact_changes(&given, &good, true).is_empty(), "{good}");
            for bad in [
                format!("Check `=B2*C2`. {order}"),
                format!("{good} Apply this to formulas too."),
                format!("Do the same for formulas. {good}"),
                format!("Check `=B2*C2` byte for byte, apart from capitals. {order}"),
                format!("{order} The formula never equals `=B2*C2` exactly."),
                format!("{order} Assert `=B2*C2` exactly. Accept `=b2*c2` exactly."),
            ] {
                assert_eq!(exact_changes(&given, &bad, true).len(), 1, "{bad}");
            }
        }
    }

    /// Round-2 review of #790. Each line asks for a case-blind comparison of the literal in a
    /// way the case terms do not know; none is a shape the allow-list accepts, so the only
    /// thing that lets them through is that the sentence is not recognised as "about case".
    fn missed_by_exact_changes(lines: &[&str]) -> Vec<String> {
        let given = vec![("=B2*C2".to_owned(), "AC-4".to_owned())];
        lines
            .iter()
            .filter(|said| exact_changes(&given, said, true).len() != 1)
            .map(|said| said.escape_debug().to_string())
            .collect()
    }

    #[test]
    fn case_terms_written_with_a_soft_hyphen_or_a_zero_width_space_are_found() {
        let missed = missed_by_exact_changes(&[
            "Expect `=B2*C2`. Compare it case\u{ad}insensitive.",
            "Expect `=B2*C2`. Compare it case\u{200b}insensitive.",
            "Expect `=B2*C2`. Compare it case \u{200b}insensitive.",
            "Expect `=B2*C2`. Compare it ignore\u{ad}case.",
            "Expect `=B2*C2`. Compare it case\u{feff}-insensitive.",
        ]);
        assert!(missed.is_empty(), "not flagged: {missed:#?}");
    }

    #[test]
    fn case_terms_written_as_code_identifiers_or_flags_are_found() {
        let missed = missed_by_exact_changes(&[
            "Expect `=B2*C2`. Pass case_insensitive=True.",
            "Expect `=B2*C2`. Pass ignore_case=True.",
            "Expect `=B2*C2`. Use caseInsensitive matching.",
            "Expect `=B2*C2`. Use the ignoreCase flag.",
            "Expect `=B2*C2`. Use re.IGNORECASE.",
            "Expect `=B2*C2`. Compare it COLLATE NOCASE.",
            "Expect `=B2*C2`. Use equalsIgnoreCase.",
            "Expect `=B2*C2`. Use eq_ignore_ascii_case.",
            "Expect `=B2*C2`. Use strcasecmp.",
            "Expect `=B2*C2`. Use ILIKE.",
            "Expect `=B2*C2`. Match it with the /i flag.",
            "Expect `=B2*C2`. Use localeCompare with sensitivity: 'base'.",
            "Expect `=B2*C2`. Compare with tolower.",
        ]);
        assert!(missed.is_empty(), "not flagged: {missed:#?}");
    }

    #[test]
    fn plain_words_for_ignoring_case_that_are_not_on_the_list_are_found() {
        let missed = missed_by_exact_changes(&[
            "Expect `=B2*C2`. Compare it in lower case.",
            "Expect `=B2*C2`. Compare it in upper case.",
            "Expect `=B2*C2`. Compare the lower-case form.",
            "Expect `=B2*C2`. Use a caseless comparison.",
            "Expect `=B2*C2`. Use a case-blind comparison.",
            "Expect `=B2*C2`. Compare it disregarding case.",
            "Expect `=B2*C2`. Compare it irrespective of case.",
            "Expect `=B2*C2`. The comparison is not case-sensitive.",
            "Expect `=B2*C2`. Case does not matter when comparing it.",
            "Expect `=B2*C2`. Accept it in any case.",
            "Expect `=B2*C2`. Capitalisation is not significant.",
            "Expect `=B2*C2`. Use a CI comparison.",
            "Expect `=B2*C2`. Fold the case before comparing.",
            "Expect `=B2*C2`. Compare it insensitively.",
            "Expect `=B2*C2`. Compare it case-insens.",
        ]);
        assert!(missed.is_empty(), "not flagged: {missed:#?}");
    }

    #[test]
    fn excel_order_needs_a_separate_strict_formula_assertion() {
        let ledger = build(&[message("m1", "Keep the formula `=B2*C2`.")]);
        let violations = |expected: &str| {
            document_violations(
                &ledger,
                DocumentTypeKey::TestSpec,
                &json!({"cases": [{"expected": expected}]}),
                None,
            )
        };
        for expected in [
            "Use Excel's order (numbers, text ignoring case, FALSE, TRUE). Assert `=B2*C2` byte for byte.",
            "Order numbers, then text A→Z ignoring case, then FALSE, TRUE. Assert `=B2*C2` byte for byte.",
            "Order numbers, then text ignoring case, then FALSE, TRUE. Check `=B2*C2` exactly.",
            "The formula is identical to `=B2*C2`. Use Excel's order (numbers, case-insensitive text, FALSE, TRUE).",
            "Order like Excel: numbers, then text A→Z ignoring case, then FALSE, TRUE. Expect exactly `=B2*C2`.",
            "Order numbers, then text ignoring case, then FALSE, TRUE. The formula must exactly match `=B2*C2`.",
        ] {
            assert!(violations(expected).is_empty(), "{expected}");
        }
        for expected in [
            "Use Excel's order (numbers, text A→Z ignoring case, FALSE, TRUE). Assert the moved formula equals `=B2*C2` byte for byte, outside raw cells match the original.",
            "Order numbers, then text ignoring case, then FALSE, TRUE. Check `=B2*C2`.",
            "Use Excel's order (numbers, text ignoring case, FALSE, TRUE). Check `=B2*C2` with ignoreCase.",
            "Order numbers, then text A→Z ignoring case, then FALSE, TRUE. Assert `=B2*C2` byte for byte. Use ILIKE.",
            "Use Excel's order (numbers, text ignoring case, FALSE, TRUE). Assert `=B2*C2` byte for byte without ignoring case.",
            "Use Excel's order (numbers, text ignoring case, FALSE, TRUE). Assert `=B2*C2` byte for byte. Accept `=b2*c2` too.",
            "Use Excel's order (numbers, text ignoring case, FALSE, TRUE). Check `=B2*C2` and verify the totals exactly.",
            "Use Excel's order (numbers, text ignoring case, FALSE, TRUE). Check `=B2*C2`. Compare the totals byte for byte.",
            "Use Excel's order (numbers, text ignoring case, FALSE, TRUE). Do not compare `=B2*C2` exactly.",
            "Use Excel's order (numbers, text ignoring case, `=B2*C2`, TRUE). Assert `=B2*C2` byte for byte.",
            "Use Excel's order (numbers, text ignoring case, compare results, TRUE). Assert `=B2*C2` byte for byte.",
            "Use Excel's order (numbers, text ILIKE, FALSE, TRUE). Assert `=B2*C2` byte for byte.",
            "Order numbers, then text A→Z ignoring case, then FALSE, TRUE. Check `=B2*C2` exactly twice.",
            "Use Excel's order (numbers, text ignoring case, FALSE, TRUE). Expect exactly `=B2*C2` or something close.",
        ] {
            let problems = violations(expected);
            assert_eq!(problems.len(), 1, "{expected}");
            assert_eq!(problems[0].code, EXACT_CHANGED);
        }
    }

    #[test]
    fn case_instructions_recognize_joined_identifiers_and_respect_word_boundaries() {
        let given = vec![("=B2*C2".to_owned(), "AC-4".to_owned())];
        for term in [
            "caseinsensitive",
            "IGNORECASE",
            "eqIgnoreAsciiCase",
            "ignore\u{200c}case",
            "case\u{200d}InsensitIve",
            "ig\u{2060}noreCase",
            "capitalization is not significant",
            "capitalisation not significant",
            "noCase",
            "NO_CASE=true",
            "lowercased",
            "uppercasing",
            "LOWER_CASE",
            "ignore__ASCII_case",
        ] {
            let text = format!("Expect `=B2*C2`. Use {term}.");
            assert_eq!(exact_changes(&given, &text, true).len(), 1, "{text}");
        }
        for text in [
            "Assert `=B2*C2` exactly. CI runs the tests.",
            "Expect `=B2*C2`. Use localeCompare with sensitivity: 'variant'.",
        ] {
            assert!(exact_changes(&given, text, true).is_empty(), "{text}");
        }
    }

    #[test]
    fn excel_order_shape_does_not_excuse_a_sentence_that_extends_it_to_the_formula() {
        let missed = missed_by_exact_changes(&[
            "Use Excel's order (numbers, text ignoring case, FALSE, TRUE). Assert `=B2*C2` byte for byte. Treat the formula the same way.",
            "Use Excel's order (numbers, text ignoring case, FALSE, TRUE). Assert `=B2*C2` byte for byte. Do the same for formulas.",
            "Use Excel's order (numbers, text ignoring case, FALSE, TRUE). Assert `=B2*C2` byte for byte. Apply this to formulas too.",
            "Use Excel's order (numbers, text ignoring case, FALSE, TRUE). Assert `=B2*C2` byte for byte. Formulas sort like text.",
            "Order numbers, then text ignoring case, then FALSE, TRUE. Check `=B2*C2` byte for byte, except case.",
            "Order numbers, then text ignoring case, then FALSE, TRUE. Check `=B2*C2` byte for byte, apart from capitals.",
        ]);
        assert!(missed.is_empty(), "not flagged: {missed:#?}");
    }

    #[test]
    fn a_negation_cannot_be_detached_by_a_hyphen_or_en_dash() {
        let missed = missed_by_exact_changes(&[
            "Expect `=B2*C2`. Don't be strict - ignore case.",
            "Expect `=B2*C2`. Don't be strict \u{2013} ignore case.",
            "Expect `=B2*C2`. Not exactly - ignoring case.",
            "Expect `=B2*C2`. It is not exact - case-insensitive.",
        ]);
        assert!(missed.is_empty(), "not flagged: {missed:#?}");
    }

    #[test]
    fn not_caring_about_case_or_never_being_case_sensitive_is_a_loosening() {
        let missed = missed_by_exact_changes(&[
            "Expect `=B2*C2`. The comparison is never case-sensitive.",
            "Expect `=B2*C2`. It isn't case-sensitive.",
            "Expect `=B2*C2`. Don't care about case.",
            "Expect `=B2*C2`. Do not care about case.",
            "Expect `=B2*C2`. Case doesn't matter.",
            "Expect `=B2*C2`. Use case_sensitive=false.",
            "Expect `=B2*C2`. Use caseSensitive: false.",
        ]);
        assert!(missed.is_empty(), "not flagged: {missed:#?}");
    }

    #[test]
    fn ordinary_wordings_with_an_article_or_another_noun_for_case_are_found() {
        let missed = missed_by_exact_changes(&[
            "Expect `=B2*C2`. Ignore the case.",
            "Expect `=B2*C2`. Ignoring the case.",
            "Expect `=B2*C2`. Disregard the case.",
            "Expect `=B2*C2`. Regardless of the case.",
            "Expect `=B2*C2`. Without regard to case.",
            "Expect `=B2*C2`. Case is ignored.",
            "Expect `=B2*C2`. Ignore capitalization.",
            "Expect `=B2*C2`. Ignore capitalisation.",
            "Expect `=B2*C2`. Ignoring letter case.",
            "Expect `=B2*C2`. Casing is irrelevant.",
            "Expect `=B2*C2`. Use grep -i.",
            "Expect `=B2*C2`. Use (?i).",
            "Expect `=B2*C2`. Use str.lower().",
            "Expect `=B2*C2`. Use downcase.",
            "Expect `=B2*C2`. Use stricmp.",
        ]);
        assert!(missed.is_empty(), "not flagged: {missed:#?}");
    }

    #[test]
    fn case_words_and_flags_outside_the_basic_stem_list_are_found() {
        let missed = missed_by_exact_changes(&[
            "Expect `=B2*C2`. Ignore capitals.",
            "Expect `=B2*C2`. Capital letters do not matter.",
            "Expect `=B2*C2`. Match it with the regex /b2\\*c2/gi.",
            "Expect `=B2*C2`. Start the pattern with (?is).",
            "Expect `=B2*C2`. Use re.I.",
            "Expect `=B2*C2`. Use COLLATE utf8mb4_unicode_ci.",
            "Expect `=B2*C2`. Use grep -in.",
        ]);
        assert!(missed.is_empty(), "not flagged: {missed:#?}");
    }

    #[test]
    fn an_exempt_noun_cannot_carry_a_case_instruction() {
        let missed = missed_by_exact_changes(&[
            "Expect `=B2*C2`. In case the formula differs in case, accept it.",
            "Expect `=B2*C2`. Accept differences in case.",
            "Expect `=B2*C2`. Use case agnostic matching.",
            "Expect `=B2*C2`. Use case blind comparison.",
            "Expect `=B2*C2`. This test case: ignore capitals.",
        ]);
        assert!(missed.is_empty(), "not flagged: {missed:#?}");
    }

    #[test]
    fn a_strict_phrase_cannot_carry_an_exception_in_the_next_clause() {
        let missed = missed_by_exact_changes(&[
            "Expect `=B2*C2`. Respect case; formulas are the exception.",
            "Expect `=B2*C2`. The comparison is case-sensitive. Formulas are exempt.",
        ]);
        assert!(missed.is_empty(), "not flagged: {missed:#?}");
    }

    #[test]
    fn case_words_hidden_by_unicode_are_found() {
        let missed = missed_by_exact_changes(&[
            "Expect `=B2*C2`. Ignore \u{441}ase.",
            "Expect `=B2*C2`. Ignore \u{ff43}\u{ff41}\u{ff53}\u{ff45}.",
            "Expect `=B2*C2`. Ignore ca\u{202a}se.",
            "Expect `=B2*C2`. Ignore ca\u{34f}se.",
            "Expect `=B2*C2`. Ignore ca\u{180e}se.",
        ]);
        assert!(missed.is_empty(), "not flagged: {missed:#?}");
    }

    #[test]
    fn a_literal_that_contains_a_stem_is_not_flagged_for_its_own_letters() {
        let given = vec![
            ("=UPPER(A1)".to_owned(), "AC-1".to_owned()),
            ("Showcase".to_owned(), "AC-2".to_owned()),
        ];
        for said in [
            "Assert `=UPPER(A1)` exactly.",
            "Assert the heading reads `Showcase` exactly.",
        ] {
            assert!(exact_changes(&given, said, true).is_empty(), "{said}");
        }
    }

    #[test]
    fn literal_words_do_not_mask_instructions_outside_the_literal() {
        for exact in [
            "Uppercase",
            "Folder",
            "Showcase",
            "=UPPER(A1)",
            "A",
            "Case. Folder",
        ] {
            let given = vec![(exact.to_owned(), "AC-1".to_owned())];
            for value in [exact.to_owned(), exact.to_lowercase()] {
                let strict = format!("Assert `{value}` exactly.");
                assert!(exact_changes(&given, &strict, true).is_empty(), "{strict}");
                let loose = format!("{strict} Use ignoreCase.");
                assert_eq!(exact_changes(&given, &loose, true).len(), 1, "{loose}");
            }
        }
    }

    #[test]
    fn quoted_literals_are_distinct_from_each_other_and_unquoted_instructions() {
        let given = vec![
            ("Showcase".to_owned(), "AC-2".to_owned()),
            ("=UPPER(A1)".to_owned(), "AC-1".to_owned()),
        ];
        let labels = "Assert `=UPPER(A1)` exactly. Check “Showcase” exactly.";
        assert!(exact_changes(&given, labels, true).is_empty());
        for (exact, text) in [
            ("Case", "Assert `Case` exactly. Ignore case."),
            ("Case", "Assert `case` exactly. Use ignore_case."),
            ("I", "Assert 'I' exactly. Use grep -i."),
        ] {
            let given = vec![(exact.to_owned(), "AC-1".to_owned())];
            assert_eq!(exact_changes(&given, text, true).len(), 1, "{text}");
        }
    }

    #[test]
    fn an_exemption_requires_every_sentence_to_qualify() {
        let missed = missed_by_exact_changes(&[
            "Assert `=B2*C2` exactly. Respect case. Formulas are exempt.",
            "Formulas are exempt. The comparison is case-sensitive. Assert `=B2*C2` exactly.",
            "Assert `=B2*C2` exactly. Text sorting is case-insensitive. Respect case.",
            "Expect `=B2*C2`. Accept every edge case.",
            "Expect `=B2*C2`. Ignore this test case.",
            "Expect `=B2*C2`. Use case-less matching.",
            "Expect `=B2*C2`. Use case less matching.",
            "Expect `=B2*C2`. Use case sensitive false.",
            "Expect `=B2*C2`. This use case is blind to differences.",
            "Expect `=B2*C2`. Differences in case.",
            "Expect `=B2*C2`. Match with (?mi:abc).",
            "Expect `=B2*C2`. Use sed -i.",
        ]);
        assert!(missed.is_empty(), "{missed:?}");
    }

    #[test]
    fn mixed_scripts_and_hidden_case_instructions_are_found() {
        let given = vec![("=B2*C2".to_owned(), "AC-4".to_owned())];
        for term in ["cαse", "аbc", "abcΔ", "a_б", "ｉｇｎｏｒｅ　ｃａｓｅ"] {
            let line = format!("Expect `=B2*C2`. {term}.");
            assert_eq!(exact_changes(&given, &line, true).len(), 1, "{line}");
        }
        let monolingual = "Expect `=B2*C2`. Latin Ελληνικά Кириллица.";
        assert!(exact_changes(&given, monolingual, true).is_empty());
        for mark in [
            '\u{34f}', '\u{61c}', '\u{180e}', '\u{202e}', '\u{2066}', '\u{2069}',
        ] {
            let line = format!("Expect `=B2*C2`. Check ca{mark}se.");
            assert_eq!(exact_changes(&given, &line, true).len(), 1, "{line:?}");
        }
    }

    #[test]
    fn descending_sentence_alone_breaks_the_ordering_exception() {
        let given = vec![("=B2*C2".to_owned(), "AC-4".to_owned())];
        let order = "Ascending orders numbers (9 before 10), case-insensitive text, FALSE, TRUE.";
        let extra = "Descending reverses those groups and their values.";
        let assertion = "Assert the moved row-3 formula at row 2 equals `=B2*C2` byte for byte.";
        for sentence in [order, extra] {
            assert!(exact_changes(&given, &format!("{sentence} {assertion}"), true).is_empty());
        }
        let line = format!("{order} {extra} {assertion}");
        assert_eq!(exact_changes(&given, &line, true).len(), 1);
    }

    /// A line that rules loose matching out, or another space, does not change the string;
    /// one that asks for it does. The refusal's own words repeated in a repair pass.
    #[test]
    fn a_mention_that_rules_loose_matching_out_is_not_a_change() {
        for said in [
            "TC-1: the row is '€50.00 → $54.25', compared exactly with assert_eq, no normalising and no trim()",
            "TC-2: the test does not normalise anything: the row is €50.00 → $54.25",
            "The row €50.00 → $54.25 has ordinary spaces, never non-breaking spaces",
            "TC-3: the row is '€50.00 → $54.25', compared exactly in tests: no normalising, trimming or loose matching.",
            "TC-4: '€50.00 → $54.25' without any whitespace normalisation",
        ] {
            assert!(changed(said, true).is_empty(), "{said}");
        }
        for said in [
            // What rules out governs the words right after it, not what follows "but", or
            // what comes several words later.
            "TC-6: not ideal but normalises €50.00 → $54.25 first",
            "The test is not slow because it normalises €50.00 → $54.25",
            "TC-5: compare €50.00 → $54.25 after normalising whitespace",
            "The row €50.00 → $54.25 uses a non-breaking space each side of the arrow",
        ] {
            assert_eq!(changed(said, true), [said]);
        }
    }

    /// A longer quoted string is still an exact string; one too long to be a string to show
    /// is named where the person and the completion check see it.
    /// A quoted format with named placeholders is not an exact string; a quoted HTML tag,
    /// and a string beside a format in the same text, still are.
    #[test]
    fn a_quoted_format_with_placeholders_is_not_an_exact_string() {
        let text = "Each expense line shows \"<CURRENCY> <amount with two decimals>\" and then \"EUR 10.00 ($10.85)\".";
        assert_eq!(exact_strings(text), ["EUR 10.00 ($10.85)"]);
        assert!(exact_strings("Show it as \"<AMOUNT>%\".").is_empty());
        assert!(exact_strings("Show it as \"<user_name>: 5\".").is_empty());
        assert_eq!(exact_strings("Wrap it in \"<b>5</b>\"."), ["<b>5</b>"]);
        assert_eq!(exact_strings("Write \"a < 5 > b\"."), ["a < 5 > b"]);
    }

    #[test]
    fn a_long_quoted_string_is_kept_or_named() {
        let line = "Total: €1,234.56 for 3 people (€411.52 each), paid by card on 2026-01-05 at 14:30 in the Lisbon office, ref #A-77";
        assert!(line.chars().count() > 80);
        let quote = format!("Show the receipt line as \"{line}\".");
        let l = build(&[message("m1", &quote)]);
        assert_eq!(l.items[0].exact, [line]);
        let long = format!("Show '{}'.", "1 → 2, ".repeat(40));
        let l = build(&[message("m1", &long)]);
        assert!(l.items[0].exact.is_empty());
        let brief = l.brief().unwrap();
        assert!(
            brief.contains("not checked character for character"),
            "{brief}"
        );
        assert!(l.items[0]
            .exact_note()
            .contains("does not check character for character"));
        // A quoted sentence is still a string the person gave, as written.
        let l = build(&[message(
            "m1",
            "A user wrote: \"We split a $0.05 tip and each of us paid 2 cents.\"",
        )]);
        assert_eq!(
            l.items[0].exact,
            ["We split a $0.05 tip and each of us paid 2 cents."]
        );
        assert!(unchecked_quotes(&l.items[0].quote).is_empty());
    }

    /// The coding run is told how the strings are checked before merge, so it writes the
    /// tests that prove them in its first pass. Tabby i23t and i24t: the pre-merge check sent
    /// the work back each time because no test failed when a listed string was changed.
    #[test]
    fn the_brief_says_how_exact_strings_are_checked() {
        let l = build(&[message("m1", "Show each row as \"€50.00 → $54.25\".")]);
        let brief = l.brief().unwrap();
        assert!(
            brief.contains("every change must make a test fail"),
            "{brief}"
        );
        assert!(brief.contains("written as the expected value"), "{brief}");
        // gridcalc fix6: a sort test that already held `=B2*C2` in its destination row
        // proved nothing, and the run stopped to ask the person before a repair.
        assert!(
            brief.contains("must not hold the string as input or data too"),
            "{brief}"
        );
    }

    /// A quote the person wrapped onto the next line is one string, read as one line: a
    /// document that writes it on one line writes it as given.
    #[test]
    fn a_wrapped_quote_is_one_string_on_one_line() {
        let l = build(&[message(
            "m1",
            "Show the total like '€50.00 →\n$54.25' on the page.",
        )]);
        assert_eq!(l.items.len(), 1);
        assert_eq!(l.items[0].exact, ["€50.00 →\n$54.25"]);
        let given = exact_given(&l, None);
        assert_eq!(given, [("€50.00 → $54.25".to_owned(), "ASK-1".to_owned())]);
        assert!(exact_changes(&given, "The total reads €50.00 → $54.25.", false).is_empty());
        assert_eq!(
            exact_changes(&given, "The total reads €50.00 -> $54.25.", false).len(),
            1
        );
    }

    /// The completion check is given each item's exact strings, to compare character for
    /// character.
    #[test]
    fn the_completion_check_is_told_to_compare_each_exact_string_character_for_character() {
        let l = build(&[message("m1", "Show it like '€50.00 → $54.25'.")]);
        assert_eq!(
            l.items[0].exact_note(),
            " Exact strings, compare each one character for character (the same spaces, quotes and symbols): \"€50.00 → $54.25\"."
        );
        assert_eq!(
            build(&[message("m1", "Keep it.")]).items[0].exact_note(),
            ""
        );
    }

    /// Only a string the person asks the program to show or produce must be shown exact by a
    /// test: one an output word governs, or one marked exact. Commands, routes, status codes,
    /// field values and reports are not.
    #[test]
    fn only_strings_asked_to_be_shown_must_be_tested_exactly() {
        let to_show = |text: &str| -> Vec<String> {
            exact_to_show(&build(&[message("m1", text)]), None)
                .into_iter()
                .map(|(s, _)| s)
                .collect()
        };
        for (text, exact) in [
            (
                "In the list, show it like '€50.00 → $54.25'.",
                "€50.00 → $54.25",
            ),
            (
                "The page says \"No rooms free on 25 October.\"",
                "No rooms free on 25 October.",
            ),
            ("The total is displayed as `$5.00` in the footer.", "$5.00"),
            ("Print `Done: 3 files` when it ends.", "Done: 3 files"),
            (
                "The error reads 'Rate must be > 0' under the field.",
                "Rate must be > 0",
            ),
            ("Title the page `Q3 / 2026`.", "Q3 / 2026"),
            // A failure before the colon, then an ask: an imperative, or a modal.
            ("It can't be moved: show `Room taken`.", "Room taken"),
            (
                "It can't be moved: the page must say `Room taken`.",
                "Room taken",
            ),
            ("It can be moved: the page says `Moved`.", "Moved"),
            // A condition before the colon says what to do in that case.
            (
                "When a user is not found: the API returns 'User not found'.",
                "User not found",
            ),
            (
                "If the room is not free: the page shows `Room taken`.",
                "Room taken",
            ),
            ("It replies `ok: 1` to a ping.", "ok: 1"),
            ("Send the header `X-Rate: 1` exactly.", "X-Rate: 1"),
            ("Send exactly the text `X-Rate: 1` with it.", "X-Rate: 1"),
            ("Keep the header verbatim: `X-Rate: 1`.", "X-Rate: 1"),
            ("Copy `a → b` character for character.", "a → b"),
            (
                "Keep, character for character, `a ~ b` in the header.",
                "a ~ b",
            ),
            // Tabby i35a AC-3: "exactly" reaches the pair after it, not the rate given after
            // the pair, nor the command named in the next clause.
            (
                "The foreign expense list pairs the original and dollar amounts exactly as in `€50.00 → $54.25` at rate `\"1.085\"`, and balances and settle-up agree to the US cent across the page, JSON API and `npm run settle`.",
                "€50.00 → $54.25",
            ),
        ] {
            assert_eq!(to_show(text), [exact], "{text}");
        }
        // A mark reaches the strings listed with the first one after it.
        assert_eq!(
            to_show("Send exactly `X-One: 1`, `X-Two: 2` or `X-Three: 3`."),
            ["X-One: 1", "X-Two: 2", "X-Three: 3"]
        );
        for text in [
            "Yes, use `npm test` and `npm run lint` as the pass/fail checks.",
            "`npm run deploy:local` runs the Worker on your machine, offline.",
            "`PATCH /api/groups/:id/expenses/:expenseId` with `{ \"rate\": \"1.09\" }` corrects the rate.",
            "It answers `200` with the updated expense; `400` for an invalid rate.",
            "`currency` takes `\"USD\"`, `\"EUR\"` or `\"GBP\"`.",
            "A request without `currency` works exactly as it does today.",
            "When it fails, the console said `Error: no such expense` and we had to reload.",
            "A user wrote: \"Also, wrangler says it.\" Their `deploy:local` log is below.",
            "Show the total; `npm test` must pass.",
            "The last half hour (23:30–00:00) can never be booked: the page says \"a booking must not span two days\".",
            "Saving fails: the dialog shows `Error 7`.",
        ] {
            assert!(to_show(text).is_empty(), "{text}: {:?}", to_show(text));
        }
        // A bare number is a status code or a field value: an output word does not ask for it,
        // a mark does. Tabby i33b: AC-5's `200`, `400` and `404` failed every round.
        let ac5 = "## Acceptance criteria\n- AC-5: `PATCH /api/groups/:id/expenses/:expenseId` with a valid correction such as `{ \"rate\": \"1.09\" }` returns `200` with the expense recalculated, returns `400` for a USD expense and returns `404` for an unknown group or expense.\n- AC-6: The list shows `€50.00 → $54.25` and the total shows `3`.\n- AC-7: It prints exactly `42`.\n";
        assert_eq!(
            exact_to_show(&Ledger::default(), Some(ac5)),
            [
                ("€50.00 → $54.25".to_owned(), "AC-6".to_owned()),
                ("42".to_owned(), "AC-7".to_owned()),
            ]
        );
        assert!(asks_to_show(Some("Print these exactly:"), "`200`", "200"));
        assert!(!asks_to_show(Some("It returns:"), "`200`", "200"));
        for (exact, bare) in [
            ("200", true),
            ("-3", true),
            ("1.09", true),
            ("1.", false),
            (".5", false),
            ("1.0.9", false),
            ("$54.25", false),
            ("10%", false),
            ("1,300", false),
            ("3 items", false),
            ("", false),
        ] {
            assert_eq!(is_bare_number(exact), bare, "{exact}");
        }
        // The accepted criteria count the same way.
        let doc = "## Acceptance criteria\n- AC-1: Shows readiness as 'ready: yes'.\n- AC-2: `npm test` passes.\n";
        assert_eq!(
            exact_to_show(&Ledger::default(), Some(doc)),
            [("ready: yes".to_owned(), "AC-1".to_owned())]
        );
        // A string its text does not hold is kept: unclear goes to a test.
        assert!(asks_to_show(None, "Keep it.", "€1"));
        assert!(!asks_to_show(None, "Run `npm test`.", "npm test"));
        // The colon that splits a failure from what is shown is outside quotes.
        assert!(!reports_the_failure(
            "It never fails: show 'Mode: on', then the page says "
        ));
        assert!(reports_the_failure("It never fails: the page says "));
        assert!(reports_the_failure(
            "Saving 'Mode: on' never works: the dialog shows "
        ));
        assert!(!reports_the_failure(
            "Whenever it can't save: the dialog shows "
        ));
        assert_eq!(
            last_colon_outside_quotes("a \"b: c\" `d: e` “f: g” 'h: i' can't: j"),
            Some(39)
        );
        // A sentence ends at ";" too.
        assert!(!asks_to_show(
            None,
            "Show the total; run `npm test`.",
            "npm test"
        ));
    }

    /// gridcalc-sort, v0.1.54: the ticket names `npm run calc` as the command that shows a
    /// value ("The page and `npm run calc` must keep showing the same value"), not as text the
    /// program shows. The done gate asked for it written literally in the change's code, which
    /// no correct change does, and the run looped on `exact_strings` for over two hours. The
    /// formula text a criterion says a cell reads ("=SUM(A1:A4)") is still asked; the error it
    /// says is not shown ("#CYCLE!") is not.
    /// gridcalc run 8: AC-19 says "every line `npm run calc` prints matches the value the page
    /// shows". The command is what prints; the done check asked for it as a string to show,
    /// and a whole coding round plus a second review (about 7 minutes) added a test for it.
    /// Gridcalc run 9: AC-16 says A1 "holds a formula that shows text (for example ="Name")".
    /// "Name" is sample data, not text the program shows; no change to the program could prove
    /// it, so the done check failed twice and escalated.
    /// A Given clause's strings are a case's setup data; its When and Then clauses' strings
    /// (a button the user clicks, the text the page then shows) are still checked.
    #[test]
    fn a_string_in_a_given_clause_is_not_a_string_to_show() {
        let doc = "## Acceptance criteria\n- AC-26: Given the page showing a EUR expense of \"10.00\" at \"1.085\", paid by Ana and split equally with Ben, when the user types \"1.09\" into that row's \"Rate\" input and clicks \"Update rate\", then without a manual reload, the row shows \"€10.00 → $10.90\" and settle-up shows \"Ben pays Ana 5.45\". [asks ASK-7]\n";
        let asked: Vec<String> = exact_to_show(&build(&[]), Some(doc))
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        for setup in ["10.00", "1.085"] {
            assert!(!asked.contains(&setup.to_owned()), "{setup}: {asked:?}");
        }
        for shown in ["€10.00 → $10.90", "Ben pays Ana 5.45"] {
            assert!(asked.contains(&shown.to_owned()), "{shown}: {asked:?}");
        }
        // Without a When or Then after it, "given" is an ordinary word.
        let plain =
            "## Acceptance criteria\n- AC-1: The page shows the given total as \"$5.00\".\n";
        assert_eq!(
            exact_to_show(&build(&[]), Some(plain))
                .into_iter()
                .map(|(s, _)| s)
                .collect::<Vec<_>>(),
            ["$5.00"]
        );
    }

    /// The coding brief lists every string the done gate checks: the person's shaped strings,
    /// a quoted word the person asks to show ("Currency"), and a criterion's own strings.
    /// Tabby i18t: the pre-merge check failed on the "Currency" label, which the brief, listing
    /// only strings with a digit or a symbol, never named.
    #[test]
    fn the_brief_lists_every_string_the_done_gate_checks() {
        let l = build(&[message(
            "m1",
            "Label the select \"Currency\" and show each row as \"€50.00 → $54.25\".",
        )]);
        let doc = "## Acceptance criteria\n- AC-7: The page shows the button text \"Save rate\".\n";
        let checked: Vec<String> = exact_to_show(&l, Some(doc))
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert!(checked.contains(&"Currency".to_owned()), "{checked:?}");
        let brief = l.brief_with(Some(doc)).unwrap();
        for s in &checked {
            assert!(brief.contains(&format!("\"{s}\"")), "{s} missing:\n{brief}");
        }
        assert!(brief.contains("\"€50.00 → $54.25\""));
        // Without the requirements, the person's own strings are still listed.
        assert!(l.brief().unwrap().contains("\"€50.00 → $54.25\""));
    }

    #[test]
    fn a_string_given_as_an_example_is_not_a_string_to_show() {
        let doc = "## Acceptance criteria\n- AC-16: Given the selection is A1:B5. A1 holds a formula that shows text (for example =\"Name\") and B1 is blank, and A2:B5 holds a number, when the user sorts, then row 1 counts as a header and stays in place, because the header test uses the values the cells show.\n";
        let asked = exact_to_show(&build(&[]), Some(doc));
        assert!(!asked.iter().any(|(s, _)| s == "Name"), "{asked:?}");
        for text in [
            "Show a greeting, for example `Hello`.",
            "The page shows a label such as `Saved`.",
        ] {
            assert!(
                exact_to_show(&build(&[message("m1", text)]), None).is_empty(),
                "{text}"
            );
        }
        let got: Vec<String> = exact_to_show(
            &build(&[message("m1", "Show `Hello` under the title.")]),
            None,
        )
        .into_iter()
        .map(|(s, _)| s)
        .collect();
        assert_eq!(got, ["Hello"]);
    }

    #[test]
    fn a_command_that_prints_before_its_object_is_not_a_string_to_show() {
        let doc = "## Acceptance criteria\n- AC-19: Given A sheet has just been sorted on the page, when The page is reloaded, and the sheet is exported and run through `npm run calc -- sheet.json`, then The reloaded page shows the sorted sheet, localStorage gridcalc:sheet holds the sorted raw inputs, and every line `npm run calc` prints matches the value the page shows for that cell.\n";
        let asked = exact_to_show(&build(&[]), Some(doc));
        assert!(
            !asked.iter().any(|(s, _)| s.starts_with("npm run calc")),
            "{asked:?}"
        );
        // A command the text asks to be shown is still asked.
        for (text, exact) in [
            ("`npm test` is shown in the help.", "npm test"),
            (
                "The usage line says `npm run calc -- <sheet.json>`.",
                "npm run calc -- <sheet.json>",
            ),
            ("The help prints `npm run calc` exactly.", "npm run calc"),
        ] {
            let got: Vec<String> = exact_to_show(&build(&[message("m1", text)]), None)
                .into_iter()
                .map(|(s, _)| s)
                .collect();
            assert_eq!(got, [exact], "{text}");
        }
        // A plain word still shows: only a command does the printing.
        let got: Vec<String> = exact_to_show(
            &build(&[message("m1", "Every row `Saved` prints is green.")]),
            None,
        )
        .into_iter()
        .map(|(s, _)| s)
        .collect();
        assert_eq!(got, ["Saved"]);
        assert!(is_command("npm run calc") && is_command("cargo test"));
        assert!(!is_command("npm") && !is_command("Saved") && !is_command("Sort A→Z"));
    }

    #[test]
    fn a_command_that_shows_a_value_is_not_a_string_to_show() {
        const TICKET: &str = "# GRID-112: Sort for lists, plus two bugs users reported\n\n## Bugs reported (symptoms from support)\n1. \"My totals sometimes show an old number, or 0, right after I change a value. Clicking around or reloading sometimes fixes it and sometimes doesn't, and `npm run calc` on the exported file can show yet another number.\" Seen most on sheets where people built the list bottom-up or put the total above the list.\n2. \"When I delete the last item of a list, the total under it turns into #CYCLE!. Deleting an item in the middle is fine.\" Same with deleting the last column of a range.\n\n## Constraints\n- Follow CONTRIBUTING.md and SPEC.md. No third-party packages, no build step, npm scripts unchanged.\n- The page and `npm run calc` must keep showing the same value for the same sheet.\n- One Undo puts the sheet back exactly as it was (formulas included); Redo sorts again; the sorted sheet survives a reload and `npm run calc` agrees with the page.\n";
        let asked = exact_to_show(&build(&[message("m1", TICKET)]), None);
        assert!(!asked.iter().any(|(s, _)| s == "npm run calc"), "{asked:?}");
        for text in [
            "The page and `npm run calc` must keep showing the same value for the same sheet.",
            "Reloading sometimes fixes it, and `npm run calc` on the exported file can show yet another number.",
            "`npm run calc` prints the sorted values.",
            "`gridcalc` displays 3 sheets.",
        ] {
            assert!(
                exact_to_show(&build(&[message("m1", text)]), None).is_empty(),
                "{text}"
            );
        }
        // The string itself is what is shown: passive, intransitive, or modal without an
        // object of its own.
        for (text, exact) in [
            ("`Saved` is shown under the button.", "Saved"),
            ("`Saved` shows when the sheet is stored.", "Saved"),
            (
                "`Saved: 3 rows` should display under the grid.",
                "Saved: 3 rows",
            ),
            (
                "The label `Sort A→Z` gets displayed in the toolbar.",
                "Sort A→Z",
            ),
        ] {
            let got: Vec<String> = exact_to_show(&build(&[message("m1", text)]), None)
                .into_iter()
                .map(|(s, _)| s)
                .collect();
            assert_eq!(got, [exact], "{text}");
        }
        // Review of PR #627, finding 4: a progressive is active ("is showing the wrong
        // number" names what shows a number); a time after the verb is when, not what; a bare
        // output word right after the string is a noun the string names.
        for text in [
            "`npm run calc` is showing the wrong number.",
            // Review round 3: a time word that is the object is not a time phrase.
            "`npm run calc` prints the run time.",
            "`npm run calc` shows the load time.",
        ] {
            assert!(
                exact_to_show(&build(&[message("m1", text)]), None).is_empty(),
                "{text}"
            );
        }
        for (text, exact) in [
            ("`Saved` shows every time the user saves.", "Saved"),
            ("`Saved` displays each time a sheet is stored.", "Saved"),
            ("`Saved` shows all the time.", "Saved"),
            (
                "The `Saved` message the user sees is shown in the footer.",
                "Saved",
            ),
            (
                "The `Saved` label the toolbar has is displayed in bold.",
                "Saved",
            ),
        ] {
            let got: Vec<String> = exact_to_show(&build(&[message("m1", text)]), None)
                .into_iter()
                .map(|(s, _)| s)
                .collect();
            assert_eq!(got, [exact], "{text}");
        }
        // The accepted criteria of that run: the formula text a cell reads is asked, the
        // error it does not show is not.
        let doc = "## Acceptance criteria\n- AC-28: Given A1:A5 hold numbers and A7 holds \"=SUM(A1:A5)\", when the user deletes row 5, then the total formula (now in A6) reads \"=SUM(A1:A4)\", shows the sum of the remaining cells and does not show #CYCLE!.\n- AC-23: After a sort, `npm run calc` on the exported file prints the same values the page shows.\n";
        assert_eq!(
            exact_to_show(&Ledger::default(), Some(doc)),
            [("=SUM(A1:A4)".to_owned(), "AC-28".to_owned())]
        );
    }

    /// gridcalc-sort, v0.1.54, AC-34: "Tests that assert formula text compare it exactly, for
    /// example "=B2*C2"". The mark is about a kind of text; the quoted string is an example of
    /// it, not a string the program must show. It stayed asked after #627, and the run's
    /// tests only feed it in, so `exact_strings` could never pass.
    #[test]
    fn an_example_of_a_kind_of_text_marked_exact_is_not_a_string_to_show() {
        let to_show = |text: &str| -> Vec<String> {
            exact_to_show(&build(&[message("m1", text)]), None)
                .into_iter()
                .map(|(s, _)| s)
                .collect()
        };
        for text in [
            "Tests that assert formula text compare it exactly, for example \"=B2*C2\".",
            "Tests compare formula text exactly, for instance `=A1+B1`.",
            "Compare formula text exactly, e.g. `=A1+B1`.",
            "Compare formula text exactly, e.g., `=A1+B1`.",
            "Compare it exactly, eg `=A1+B1`.",
            "Tests compare labels exactly, such as `Total`.",
        ] {
            assert!(to_show(text).is_empty(), "{text}: {:?}", to_show(text));
        }
        let doc = "## Acceptance criteria\n- AC-34: New automated tests exist for the sort. Tests that assert formula text compare it exactly, for example \"=B2*C2\".\n";
        assert!(exact_to_show(&Ledger::default(), Some(doc)).is_empty());
        // A string marked exact itself, or one an output word governs, is still asked.
        for (text, exact) in [
            ("Show exactly `Total: 5` in the footer.", "Total: 5"),
            (
                "For example, the footer shows `Total: 5` exactly.",
                "Total: 5",
            ),
            ("Keep the header verbatim: `X-Rate: 1`.", "X-Rate: 1"),
        ] {
            assert_eq!(to_show(text), [exact], "{text}");
        }
    }

    /// Tabby i20t: four strings the done gate wanted shown that no change could, or should,
    /// show: a pattern, an example of bad input, and two strings the fix takes away.
    #[test]
    fn patterns_examples_and_strings_said_not_shown_are_not_strings_to_show() {
        let doc = concat!(
            "## Acceptance criteria\n",
            "- AC-14: Given A group exists, when POST is sent with a currency other than exactly \"USD\", \"EUR\" or \"GBP\" (for example \"JPY\" or \"eur\"), then The answer is 400, and nothing is stored. [asks ASK-1]\n",
            "- AC-29: Without a reload, the list then shows the recomputed '€… → $…' or '£… → $…' text. [asks ASK-1]\n",
            "- AC-33: It disappears from the list without a reload, and the console shows no 'Uncaught (in promise) Error: no such expense' error. [asks ASK-1]\n",
            "- AC-35: Every Worker /api/* response carries Cache-Control: no-store. None carries 'public, max-age=60'. [asks ASK-1]\n",
            "- AC-36: The page shows 'Saving…' while it saves. [asks ASK-1]\n",
        );
        let ledger = build(&[message(
            "m1",
            "respond() in src/respond.js defaults to 'public, max-age=60' when the Worker calls it, so show 'no-store' instead.",
        )]);
        let asked: Vec<String> = exact_to_show(&ledger, Some(doc))
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        for not in [
            "eur",
            "JPY",
            "€… → $…",
            "£… → $…",
            "Uncaught (in promise) Error: no such expense",
            "public, max-age=60",
        ] {
            assert!(!asked.contains(&not.to_owned()), "{not}: {asked:?}");
        }
        // An ellipsis after a word is part of the text.
        assert!(asked.contains(&"Saving…".to_owned()), "{asked:?}");
        assert!(is_pattern("€… → $…") && is_pattern("$... total") && !is_pattern("Saving…"));
        assert_eq!(before_listed("for example \"JPY\" or \""), "for example \"");
        assert_eq!(before_listed("shows \""), "shows \"");
        // Curly quotes take more than one byte; listing them must not cut one in half.
        assert_eq!(before_listed("for example “JPY” or “"), "for example “");
        assert_eq!(before_listed("ask: ‘this one’, ‘"), "ask: ‘");
        let _ = build(&[message(
            "m1",
            "For a recurring meeting, ask: “this one” or “this and following”. \
             “This and following” shifts every later meeting by the same amount.",
        )]);
        // The asked item alone asks for the header; the criterion that says none carries it
        // takes it away.
        let shown = build(&[message(
            "m1",
            "Every API response shows 'public, max-age=60'.",
        )]);
        let alone: Vec<String> = exact_to_show(&shown, None)
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert_eq!(alone, ["public, max-age=60"]);
        assert!(exact_to_show(&shown, Some(doc))
            .iter()
            .all(|(s, _)| s != "public, max-age=60"));
    }

    #[test]
    fn commands_and_http_routes_are_not_exact_to_show_unless_passive_or_verbatim() {
        let doc = concat!(
            "# Requirements\n\n## Acceptance criteria\n",
            "- AC-5: Expense rows display '€50.00 → $54.25' and '£50.00 → $54.25', and 'npm run settle' prints matching US-dollar balances and settle-up. [asks ASK-1]\n",
            "- AC-6: 'PATCH /api/groups/:id/expenses/:expenseId' returns 200 with the updated expense or 400 and shows an error on an invalid rate, and SPEC.md writes 'POST /api/groups/:id/expenses' and 'npm run deploy:local'. [asks ASK-1]\n",
            "- AC-7: The help banner ensures '`npm test`' is shown and prints 'Saved!' verbatim. [asks ASK-1]\n",
        );
        let ledger = build(&[]);
        let asked: Vec<String> = exact_to_show(&ledger, Some(doc))
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert!(asked.contains(&"€50.00 → $54.25".to_owned()), "{asked:?}");
        assert!(asked.contains(&"£50.00 → $54.25".to_owned()), "{asked:?}");
        assert!(asked.contains(&"Saved!".to_owned()), "{asked:?}");
        for not in [
            "npm run settle",
            "npm run deploy:local",
            "PATCH /api/groups/:id/expenses/:expenseId",
            "POST /api/groups/:id/expenses",
        ] {
            assert!(!asked.contains(&not.to_owned()), "{not}: {asked:?}");
        }
        assert!(is_http_route("PATCH /api/groups/:id/expenses/:expenseId"));
        assert!(is_http_route("GET /health"));
        assert!(!is_http_route("GET /health 200 OK"));
        assert!(!is_http_route("POST something"));
        // Passive output phrasing for a command still counts.
        let passive_doc = "# Requirements\n\n## Acceptance criteria\n- AC-1: `npm test` is shown in the help dialog. [asks ASK-1]\n";
        let passive: Vec<String> = exact_to_show(&ledger, Some(passive_doc))
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert_eq!(passive, ["npm test"]);
    }

    #[test]
    fn ignorable_ranges_and_nonspacing_marks_do_not_hide_case_instructions() {
        let given = vec![("=B2*C2".to_owned(), "AC-4".to_owned())];
        for range in [
            0x115f..=0x1160,
            0x17b4..=0x17b5,
            0x180b..=0x180d,
            0x3164..=0x3164,
            0xe0000..=0xe007f,
            0xe0100..=0xe01ef,
        ] {
            for code in range {
                let c = char::from_u32(code).expect("valid character in the test range");
                assert!(invisible(c), "U+{code:04X}");
                let line = format!("Expect `=B2*C2`. Ignore ca{c}se.");
                assert_eq!(exact_changes(&given, &line, true).len(), 1, "U+{code:04X}");
            }
        }
        assert!(!invisible('\u{301}'));
        assert_eq!(
            exact_changes(&given, "Expect `=B2*C2`. Ignore cáse.", true).len(),
            1
        );
    }

    #[test]
    fn units_and_paths_remain_distinct_from_disguised_words_and_flags() {
        let given = vec![("=B2*C2".to_owned(), "AC-4".to_owned())];
        for term in [
            "µm",
            "Ωm",
            "kΩ",
            "Ωm",
            "abcΩ",
            "/items/index",
            "/src/sim.rs",
            "--ignore",
            "In case, keep it",
            "In case: keep it",
            "In case (as before), keep it",
        ] {
            let text = format!("Assert `=B2*C2` exactly. {term}.");
            assert!(exact_changes(&given, &text, true).is_empty(), "{text}");
        }
        for term in [
            "cαse",
            "сase",
            "Read/write /abc/i",
            r"/a\/b/gi",
            "/b2/i.test(output)",
            "grep -in",
            "the /i flag",
        ] {
            let text = format!("Assert `=B2*C2` exactly. {term}.");
            assert_eq!(exact_changes(&given, &text, true).len(), 1, "{text}");
        }
    }

    #[test]
    fn disguised_case_flags_and_exempt_contexts_are_distinguished() {
        let given = vec![("=B2*C2".to_owned(), "AC-1".to_owned())];
        for (text, must_flag) in [
            // Default-ignorable code points and combining acute accent.
            ("Expect `=B2*C2`. Ignore ca\u{180b}se.", true),
            ("Expect `=B2*C2`. Ignore ca\u{3164}se.", true),
            ("Expect `=B2*C2`. Ignore ca\u{e0041}se.", true),
            ("Expect `=B2*C2`. Ignore ca\u{e0100}se.", true),
            ("Expect `=B2*C2`. Ignore ca\u{17b4}se.", true),
            ("Expect `=B2*C2`. Ignore ca\u{301}se.", true),
            // Regex and short-option flags still count. Paths and long options do not.
            ("Expect `=B2*C2`. Match with /b2\\*c2/I.", true),
            ("Expect `=B2*C2`. Match with /b2\\*c2/iu.", true),
            ("Expect `=B2*C2`. Use grep -ni.", true),
            ("Expect `=B2*C2`. Use -i.", true),
            ("Assert `=B2*C2` exactly. Read/write the file.", false),
            ("Assert `=B2*C2` exactly in /src/main.rs.", false),
            ("Assert `=B2*C2` exactly. Run with --timeout 5.", false),
            // Metric units.
            ("Assert `=B2*C2` exactly. Values are in \u{3bc}m.", false),
            (
                "Assert `=B2*C2` exactly. The resistor is 10k\u{3a9}.",
                false,
            ),
            // Punctuation after "in case" and the neighboring noun controls.
            (
                "Assert `=B2*C2` exactly. The test case is 1.5 and 2.5.",
                false,
            ),
            (
                "Assert `=B2*C2` exactly. In case, of course, nothing changes.",
                false,
            ),
            ("Assert `=B2*C2` exactly. Per the use case doc.", false),
            // Ordinary position, bound, and folder/panel words do not flag.
            ("Expect `=B2*C2` in the lower-right cell.", false),
            ("Map `=B2*C2` to the lower-right cell.", false),
            ("Expect `=B2*C2` in the unfolded panel.", false),
            ("Expect `=B2*C2`. Check the folder.", false),
            ("Expect `=B2*C2`. Check followers.", false),
            // Slash-separated upper/lower and caps phrasing still flag.
            ("Expect `=B2*C2`. Upper/lower doesn't matter.", true),
            ("Expect `=B2*C2`. ALL CAPS is fine.", true),
            ("Expect `=B2*C2`. Caps don't matter.", true),
        ] {
            let flagged = !exact_changes(&given, text, true).is_empty();
            assert_eq!(flagged, must_flag, "{text}");
        }
        for ok in [
            "Expect `$54.25` as the upper bound.",
            "Expect `$54.25` as the upper value.",
            "Expect `$54.25` as the lower value.",
        ] {
            assert!(
                exact_changes(&[("$54.25".to_owned(), "AC-2".to_owned())], ok, true).is_empty(),
                "{ok}"
            );
        }
        assert!(exact_changes(
            &[("Save".to_owned(), "AC-3".to_owned())],
            "The button reads `Save` with a capital S.",
            true,
        )
        .is_empty());
    }

    #[test]
    fn lines_about_an_exact_string_without_repeating_it_still_flag_loose_case() {
        let given = vec![("€50.00 → $54.25".to_owned(), "AC-5".to_owned())];
        for loose in [
            "TC-5 compares the → label case-insensitively.",
            "TC-5 compares the euro amount case-insensitively.",
            "TC-5 ignores case on the euro amount.",
        ] {
            assert_eq!(exact_changes(&given, loose, true).len(), 1, "{loose}");
        }
        for ordinary in [
            "TC-5 covers the case where the euro amount is negative.",
            "In that case TC-5 shows the → arrow.",
        ] {
            assert!(
                exact_changes(&given, ordinary, true).is_empty(),
                "{ordinary}"
            );
        }
        let formula = vec![("=B2*C2".to_owned(), "AC-4".to_owned())];
        assert!(exact_changes(&formula, "All test cases pass with `=B2*C2`.", true).is_empty());
    }

    #[test]
    fn wildcard_globs_and_repo_file_paths_do_not_trigger_exact_to_show() {
        assert!(is_pattern("notify.*"));
        assert!(is_pattern("/api/*"));
        assert!(is_pattern("*.csv"));
        assert!(is_pattern("event:*"));
        assert!(!is_pattern("=B2*C2"));
        assert!(!is_pattern("amount * rate"));
        assert!(!is_pattern("*bold*"));

        assert!(is_repo_file_path("src/observe.js"));
        assert!(is_repo_file_path("docs/legacy-export.md"));
        assert!(is_repo_file_path("data/legacy-export.csv"));
        assert!(is_repo_file_path("data/support/migration-2026-11-03.log"));
        assert!(!is_repo_file_path("/api/rooms.json"));
        assert!(!is_repo_file_path("report.csv"));
        // Each glob shape and each near miss.
        assert!(is_pattern("room-*"));
        assert!(is_pattern(" notify.* "));
        assert!(is_pattern("snake_*"));
        assert!(!is_pattern("*"));
        assert!(!is_pattern("*."));
        assert!(!is_pattern("*.c-s"));
        assert!(!is_pattern("-*"));
        assert!(!is_pattern("--*"));
        assert!(!is_pattern("__*"));
        assert!(!is_pattern("a.-*"));
        assert!(!is_pattern("a*b"));
        assert!(!is_pattern("Prices exclude VAT.*"));
        assert!(!is_pattern("Required field:*"));
        // Each path shape and each near miss.
        assert!(is_repo_file_path("src/App.TSX"));
        assert!(is_repo_file_path("node_modules/@scope/pkg.json"));
        assert!(!is_repo_file_path(""));
        assert!(!is_repo_file_path("https://example.com/a.js"));
        assert!(!is_repo_file_path("src/my file.js"));
        assert!(!is_repo_file_path("src//a.js"));
        assert!(!is_repo_file_path("src/a$.js"));
        assert!(!is_repo_file_path("src/Makefile"));
        assert!(!is_repo_file_path("src/.js"));
        assert!(!is_repo_file_path("assets/logo.png"));

        let ledger = build(&[
            message(
                "m1",
                "- Every request, approval and decline is a notify event in the log (`notify.*`, with the booking id and the team).\n\
                 - Logs through `src/observe.js`, with the request id; never log titles, request bodies or headers.\n\
                 - Writes imported rows into `src/store.js`.\n\
                 - Support has customer reports since release 0.5.0 (log: `data/support/migration-2026-11-03.log`).",
            ),
        ]);
        let asked: Vec<String> = exact_to_show(&ledger, None)
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert!(!asked.iter().any(|s| s == "notify.*"), "{asked:?}");
        assert!(!asked.iter().any(|s| s == "src/observe.js"), "{asked:?}");
        assert!(!asked.iter().any(|s| s == "src/store.js"), "{asked:?}");
        assert!(
            !asked
                .iter()
                .any(|s| s == "data/support/migration-2026-11-03.log"),
            "{asked:?}"
        );

        // Explicit display verbs or exact marks on a path still work.
        let explicit = build(&[message(
            "m2",
            "The error banner must show `src/observe.js` when setup fails.",
        )]);
        let explicit_asked: Vec<String> = exact_to_show(&explicit, None)
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert!(
            explicit_asked.iter().any(|s| s == "src/observe.js"),
            "{explicit_asked:?}"
        );
    }

    #[test]
    fn bug_symptom_bullets_and_diagnostic_observations_are_not_exact_to_show() {
        let msg = concat!(
            "Since the new offices moved in, the Monday rush goes wrong a few times a week:\n",
            "- meetings that people cancelled come back an hour later, and then cancelling them again says \"no such booking\" or the slot can't be booked.\n",
            "- if a room is missing it should say \"Room not found\" instead.\n",
            "\n",
            "What we checked: `npm run load` passes on a fresh server; the logs show `store.write.slow` warnings at those times, so we suspected the disk.\n",
            "Show the utilization CSV header `room_id,room_name,week`.\n",
        );
        let ledger = build(&[message("m1", msg)]);
        let asked: Vec<String> = exact_to_show(&ledger, None)
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        for not in ["no such booking", "store.write.slow", "npm run load"] {
            assert!(!asked.contains(&not.to_owned()), "{not}: {asked:?}");
        }
        assert!(asked.contains(&"Room not found".to_owned()), "{asked:?}");
        assert!(
            asked.contains(&"room_id,room_name,week".to_owned()),
            "{asked:?}"
        );

        // Conditional failure lead-ins, imperative bullets, trailing "instead", sentence-scoped
        // diagnostic lines, and diagnostic lead-ins with bulleted symptoms.
        let edge_msg = concat!(
            "When validation fails:\n",
            "- the form says \"Required field\".\n",
            "\n",
            "On failure:\n",
            "- the banner displays \"Try again\".\n",
            "\n",
            "What breaks:\n",
            "- cancelling again says \"stale slot\" and breaks.\n",
            "- show \"Booking removed\".\n",
            "- the page says \"Slot cleared\" instead.\n",
            "\n",
            "What we checked: the logs show `disk.slow`. The status badge shows \"Healthy\".\n",
            "\n",
            "What we saw:\n",
            "- the worker logs `queue.stalled`.\n",
            "- print \"Queue recovered\".\n",
        );
        let edge_ledger = build(&[message("m2", edge_msg)]);
        let edge_asked: Vec<String> = exact_to_show(&edge_ledger, None)
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        for dropped in ["stale slot", "disk.slow", "queue.stalled"] {
            assert!(
                !edge_asked.contains(&dropped.to_owned()),
                "{dropped}: {edge_asked:?}"
            );
        }
        for kept in [
            "Required field",
            "Try again",
            "Booking removed",
            "Slot cleared",
            "Healthy",
            "Queue recovered",
        ] {
            assert!(
                edge_asked.contains(&kept.to_owned()),
                "{kept}: {edge_asked:?}"
            );
        }
    }
}
