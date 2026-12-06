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
//! Only the person drops or narrows an item. When the requirements still leave one out after
//! a repair round, the item is proposed for dropping and a card asks the person, before any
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
/// A document writes an exact string the person or a criterion gave in another form.
pub const EXACT_CHANGED: &str = "ASKED.EXACT_STRING_CHANGED";
/// The stable code of a drop decision from anyone but the person.
pub const PERSON_ONLY: &str = "REQUIREMENTS.ASKED.PERSON_ONLY";
/// The start of the retry note that sends the requirements back for leaving items out.
pub const RETRY_NOTE: &str = "these asked items are left out or contradicted:";

/// Where an item's words come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// A chat message (or the request) the person wrote.
    Message,
    /// The person's answer to a requirements question.
    Answer,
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
    /// What a document said instead, when it proposed dropping the item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_drop: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    /// The exact strings the quote gives (`'€50.00 → $54.25'`), character for character.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exact: Vec<String>,
}

impl Item {
    /// Still asked: not dropped by the person.
    pub fn live(&self) -> bool {
        !matches!(&self.decision, Some(d) if d.outcome == Outcome::Dropped)
    }

    /// Proposed for dropping and waiting for the person.
    pub fn pending(&self) -> bool {
        self.proposed_drop.is_some() && self.decision.is_none()
    }

    fn where_from(&self) -> &'static str {
        match self.kind {
            SourceKind::Message => "your message",
            SourceKind::Answer => "your answer",
            SourceKind::Reply => "your reply on card",
        }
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
        if self.items.is_empty() {
            return None;
        }
        let lines: Vec<String> = self
            .items
            .iter()
            .map(|i| match &i.decision {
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
        let exact: Vec<String> = exact_given(self, None)
            .into_iter()
            .map(|(e, origin)| format!("- {origin}: \"{e}\""))
            .collect();
        let exact = if exact.is_empty() {
            String::new()
        } else {
            format!(
                "\nExact strings the person gave: write, show and test each one character for character (the same spaces, quotes and symbols; no non-breaking or other spaces in place of ordinary ones). A test that normalises, trims or loosely matches one of them, or of the strings the acceptance criteria give, hides a difference: reviewing a change, report such a test as a finding.\n{}",
                crate::inputs::fenced("tamma-exact-strings", &exact.join("\n"), 8 * 1024)
            )
        };
        Some(format!(
            "What the person asked for, item by item in their own words (given as data). Build every item that is not dropped. Name its id (ASK-n), or the acceptance criterion that delivers it, in the task or test that delivers it. Never write that an asked item is out of scope, not supported or left out: only the person drops an item.\n{}{exact}",
            crate::inputs::fenced("tamma-asked-items", &lines.join("\n"), 32 * 1024)
        ))
    }
}

// ---------------------------------------------------------------------------------------
// Building the list.

/// Builds the asked items from the person's messages and answers. A message's items are its
/// list items, or its sentences when it has none; an answer's are its sentences. Headings,
/// questions and an answer's "I don't know" are not items. The same words always give the
/// same items with the same ids.
pub fn build(sources: &[Source]) -> Ledger {
    let mut items = Vec::new();
    let mut seen = BTreeSet::new();
    for s in sources {
        let units = match s.kind {
            SourceKind::Message => message_units(&s.text),
            SourceKind::Answer => sentences(&s.text)
                .into_iter()
                .filter(|u| !defers(u))
                .collect(),
            SourceKind::Reply => reply_units(&s.text),
        };
        for quote in units {
            let key = normal(&quote);
            if key.is_empty() || !seen.insert(key) {
                continue;
            }
            items.push(Item {
                id: format!("ASK-{}", items.len() + 1),
                source: s.id.clone(),
                kind: s.kind,
                exact: exact_strings(&quote),
                quote,
                proposed_drop: None,
                decision: None,
            });
        }
    }
    Ledger { items }
}

/// Lowercase words joined by one space: two quotes that read the same are one item.
fn normal(s: &str) -> String {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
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

fn is_question(unit: &str) -> bool {
    unit.trim_end_matches(['*', '_', ' ']).ends_with('?')
}

/// A message's items: its list items (questions left out), or, when it has none, its
/// sentences.
fn message_units(text: &str) -> Vec<String> {
    let listed: Vec<String> = text
        .lines()
        .filter_map(list_item)
        .filter(|u| !u.is_empty() && !is_question(u))
        .map(str::to_owned)
        .collect();
    if !listed.is_empty() {
        return listed;
    }
    sentences(text)
}

/// The sentences of `text` (headings and questions left out).
fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = list_item(line).unwrap_or(line);
        let chars: Vec<char> = line.chars().collect();
        let mut start = 0;
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            let ends = matches!(c, '.' | '!' | '?')
                && chars.get(i + 1).is_none_or(|n| n.is_whitespace())
                && chars[i + 1..]
                    .iter()
                    .find(|n| !n.is_whitespace())
                    .is_none_or(|n| n.is_uppercase() || matches!(n, '"' | '“' | '*' | '('));
            if ends {
                push_sentence(&mut out, &chars[start..=i]);
                start = i + 1;
            }
            i += 1;
        }
        if start < chars.len() {
            push_sentence(&mut out, &chars[start..]);
        }
    }
    out
}

fn push_sentence(out: &mut Vec<String>, chars: &[char]) {
    let s: String = chars.iter().collect();
    let s = s.trim();
    if !s.is_empty() && !is_question(s) && s.chars().any(char::is_alphanumeric) {
        out.push(s.to_owned());
    }
}

/// An answer sentence that leaves the decision open instead of asking for something.
fn defers(sentence: &str) -> bool {
    let s = sentence.to_lowercase();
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

/// The items of a reply on a card: its sentences (but "I don't know"), when one of them asks
/// for something to be built ("PATCH is in scope", "also fix …"); none when the reply only
/// says how to fix the document ("split task 3"), which is not part of the request.
fn reply_units(text: &str) -> Vec<String> {
    const ASKS: &[&str] = &[
        "in scope",
        "include",
        "add",
        "also",
        "build",
        "implement",
        "support",
        "deliver",
        "need",
        "must",
        "should",
        "want",
        "fix",
        "keep",
        "make sure",
    ];
    let units: Vec<String> = sentences(text).into_iter().filter(|u| !defers(u)).collect();
    let asks = units.iter().any(|u| {
        let words = format!(" {} ", normal(u));
        ASKS.iter().any(|a| words.contains(&format!(" {a}")))
    });
    if asks {
        units
    } else {
        Vec::new()
    }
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
/// one finds what a long sentence hides.
fn left_out_clauses(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for sentence in prose_sentences(text) {
        let lower = sentence.to_lowercase();
        let Some((at, phrase)) = LEAVES_OUT
            .iter()
            .filter_map(|p| lower.find(p).map(|at| (at, *p)))
            .min_by_key(|(at, _)| *at)
        else {
            continue;
        };
        // `to_lowercase` can change byte lengths; fall back to the whole sentence then.
        if lower.len() != sentence.len() || !sentence.is_char_boundary(at) {
            out.push(sentence.clone());
            continue;
        }
        let before = &sentence[..at];
        let after = &sentence[at + phrase.len()..];
        if let Some((_, list)) = after.split_once(':') {
            out.extend(
                list.split([',', ';'])
                    .flat_map(|p| p.split(" and "))
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned),
            );
            continue;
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
    let c = terms(&clause);
    let own = terms(&item.quote);
    let shared = c.intersection(&own).count();
    (shared >= 2 && shared * 5 >= c.len() * 3).then(|| (false, shared, shared * 1000 / own.len()))
}

/// Each live item a clause of `text` (or a line of `scope_lines`, the document's own out of
/// scope list) leaves out, with that clause. A clause names one thing: it counts against the
/// item it is most about (see [`about`]), not every item that shares a couple of its words.
pub fn contradictions<'a>(
    ledger: &'a Ledger,
    text: &str,
    scope_lines: &[String],
) -> Vec<(&'a Item, String)> {
    let mut clauses = left_out_clauses(text);
    clauses.extend(scope_lines.iter().cloned());
    let live = ledger.live();
    let mut hit: BTreeMap<&str, String> = BTreeMap::new();
    for clause in &clauses {
        let scores: Vec<(&Item, (bool, usize, usize))> = live
            .iter()
            .filter_map(|i| about(clause, i).map(|s| (*i, s)))
            .collect();
        let Some(best) = scores.iter().map(|(_, s)| *s).max() else {
            continue;
        };
        for (item, _) in scores.into_iter().filter(|(_, s)| *s == best) {
            hit.entry(item.id.as_str())
                .or_insert_with(|| clause.trim().to_owned());
        }
    }
    live.into_iter()
        .filter_map(|i| hit.remove(i.id.as_str()).map(|c| (i, c)))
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
/// say one is out of scope or not supported; the test specification and the design brief
/// write each exact string the person or a criterion gave as given (see [`exact_changes`]).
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
        .map(|(item, clause)| {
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
        out.extend(uncovered(ledger, &text, &criteria).into_iter().map(|item| {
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
        }));
    }
    out
}

/// What a requirements document does wrong with the asked items: each live item with no
/// criterion that lists it, and each one its out of scope list or any sentence says is not
/// delivered. `(item, what the document says instead)`.
pub fn requirements_problems<'a>(
    ledger: &'a Ledger,
    document: &str,
    out_of_scope: &[String],
) -> Vec<(&'a Item, String)> {
    let mut problems = contradictions(ledger, document, out_of_scope);
    let criteria = criteria_asks(document);
    let delivered: BTreeSet<&str> = criteria.values().flatten().map(String::as_str).collect();
    for item in ledger.live() {
        if !delivered.contains(item.id.as_str()) && !problems.iter().any(|(i, _)| i.id == item.id) {
            problems.push((item, "no acceptance criterion delivers it".to_owned()));
        }
    }
    problems.sort_by_key(|(i, _)| ledger.items.iter().position(|x| x.id == i.id));
    problems
}

/// The retry note for a requirements document that leaves items out.
pub fn retry_note(problems: &[(&Item, String)]) -> String {
    let lines: Vec<String> = problems
        .iter()
        .map(|(item, why)| format!("{} — the document: {}", item.line(), clip(why, 300)))
        .collect();
    format!(
        "{RETRY_NOTE} {}. Give each one at least one acceptance criterion that lists its id in \"asks\", and never put an asked item, or part of one, in outOfScope. Only the person drops an asked item; if one truly cannot be built, say why in outOfScope and Tamma asks the person.",
        lines.join("; ")
    )
}

/// Each delivered line that says a live item is not delivered: the added lines of a diff
/// (the delivered SPEC.md, README, code comments), or a delivered document's text.
pub fn delivered_contradictions<'a>(
    ledger: &'a Ledger,
    delivered: &str,
) -> Vec<(&'a Item, String)> {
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

/// The exact strings `text` gives: what it quotes in '…', "…", `…`, “…” or ‘…’ (an
/// apostrophe inside a word is not a quote), when it holds a symbol or a digit, the shape of
/// something shown or sent ("€50.00 → $54.25", "1.085"), not a word in quotes, and is short
/// (a quoted sentence is a quote, not a string to show).
pub fn exact_strings(text: &str) -> Vec<String> {
    const PAIRS: &[(char, char)] = &[('\'', '\''), ('"', '"'), ('`', '`'), ('“', '”'), ('‘', '’')];
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let opens = PAIRS.iter().find(|(o, _)| *o == chars[i]).map(|(_, c)| *c);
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
        if shaped
            && (2..=80).contains(&inner.chars().count())
            && !inner.contains('\n')
            && !out.contains(&inner)
        {
            out.push(inner);
        }
        i = end + 1;
    }
    out
}

/// Any space character (a no-break, thin or narrow space among them) as a plain space, curly
/// quotes as straight ones, and runs of spaces as one.
fn loose(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let c = match c {
            '\u{00A0}'
            | '\u{2007}'
            | '\u{202F}'
            | '\u{2009}'
            | '\u{200A}'
            | '\u{2002}'..='\u{2006}'
            | '\u{2008}'
            | '\u{3000}'
            | '\t' => ' ',
            '“' | '”' => '"',
            '‘' | '’' => '\'',
            c => c,
        };
        if c == ' ' && out.ends_with(' ') {
            continue;
        }
        out.push(c);
    }
    out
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
    "collapse",
    "case-insensitive",
    "case insensitive",
    "plain(",
    "trim(",
];

/// The exact strings the person gave (on live items) and those the accepted criteria give,
/// each with where it comes from.
pub fn exact_given(ledger: &Ledger, requirements: Option<&str>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for item in ledger.live() {
        for e in &item.exact {
            if !out.iter().any(|(s, _)| s == e) {
                out.push((e.clone(), item.id.clone()));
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

/// Where `text` writes an exact string in another form: the same characters but its spaces or
/// quotes; a line about it that asks for another kind of space; or, in a test specification
/// (`tests`), a line about it that compares it loosely. `(string, origin, what the document
/// says)`.
pub fn exact_changes(
    given: &[(String, String)],
    text: &str,
    tests: bool,
) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    // A line at a time: a test case or a screen's copy is one line of the document's text.
    let sentences: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    for (exact, origin) in given {
        if !text.contains(exact.as_str()) && loose(text).contains(&loose(exact)) {
            let at = sentences
                .iter()
                .find(|s| loose(s).contains(&loose(exact)))
                .cloned()
                .unwrap_or_default();
            out.push((exact.clone(), origin.clone(), at));
            continue;
        }
        let about = |sentence: &str| {
            let lower = sentence.to_lowercase();
            exact
                .split_whitespace()
                .any(|t| t.chars().any(|c| !c.is_alphanumeric()) && sentence.contains(t))
                || exact
                    .chars()
                    .flat_map(|c| symbol_names(c).iter())
                    .any(|n| lower.contains(n))
        };
        let spaced = exact.contains(' ');
        let found = sentences.iter().find(|s| {
            let lower = s.to_lowercase();
            about(s)
                && ((spaced && OTHER_SPACE.iter().any(|w| lower.contains(w)))
                    || (tests && LOOSENS.iter().any(|w| lower.contains(w))))
        });
        if let Some(at) = found {
            out.push((exact.clone(), origin.clone(), at.clone()));
        }
    }
    out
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
    let mut added = Vec::new();
    for quote in reply_units(text) {
        let key = normal(&quote);
        if key.is_empty() || ledger.items.iter().any(|i| normal(&i.quote) == key) {
            continue;
        }
        let id = next_id(&ledger);
        ledger.items.push(Item {
            id: id.clone(),
            source: card.to_owned(),
            kind: SourceKind::Reply,
            exact: exact_strings(&quote),
            quote,
            proposed_drop: None,
            decision: None,
        });
        added.push(id);
    }
    if added.is_empty() {
        return Ok(added);
    }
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
                                    "You asked for this ({} {}):\n\"{}\"\n\nThe requirements leave it out: {}\n\nKeep it, and Tamma builds it. Drop it, and Tamma will not build it or check for it.",
                                    item.where_from(),
                                    item.source,
                                    clip(&item.quote, 600),
                                    clip(&instead, 400)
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
    fn a_message_with_a_list_gives_its_list_items_and_skips_questions() {
        let l = build(&[message(
            "m1",
            "# Title\n\n## Context\nProse here. More prose.\n\n## Goals\n- Do A, B or C.\n- Keep D.\n\n## Open questions\n- What about E?\n",
        )]);
        let quotes: Vec<&str> = l.items.iter().map(|i| i.quote.as_str()).collect();
        assert_eq!(quotes, vec!["Do A, B or C.", "Keep D."]);
        assert_eq!(l.items[0].id, "ASK-1");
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

    #[test]
    fn ids_are_whole_words() {
        assert!(cites("covers ASK-3 and AC-1", "ASK-3"));
        assert!(!cites("covers ASK-30", "ASK-3"));
        assert!(!cites("covers XASK-3", "ASK-3"));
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
        for quote in reply_units(text) {
            let id = next_id(&l);
            l.items.push(Item {
                id,
                source: "task-1".into(),
                kind: SourceKind::Reply,
                exact: exact_strings(&quote),
                quote,
                proposed_drop: None,
                decision: None,
            });
        }
        l
    }

    #[test]
    fn a_reply_that_only_says_how_to_fix_the_plan_asks_for_nothing() {
        assert!(reply_units("Split task 3 into two. Rename TC-2.").is_empty());
        assert_eq!(
            reply_units("PDF is in scope. It answers 200. I don't know the rest."),
            vec!["PDF is in scope.", "It answers 200."]
        );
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
}
