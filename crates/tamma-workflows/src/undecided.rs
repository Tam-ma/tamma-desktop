//! Behaviour the coding agent had to choose itself (#1267), because neither the request, the
//! settled requirements nor the person's answers decide it.
//!
//! The coding run reports each such point ([`Undecided`], kept with the run). The reviewer of
//! the change judges each one and adds the ones the report does not name. Both end up in one
//! [`Ledger`] for the work. Once the review passes, and before anything is pushed or merged,
//! the person is asked about every point that is still open, on one card: keep what was built,
//! or the other reading, which is a fix round like any other. Tamma decides without the person
//! only where it may do so for the requirements ([`RULE`]).
//!
//! A point is asked only when its two readings are told apart by an example with two different
//! results; the others are only listed. A point is dropped only for a reason in [`Reason`] whose
//! evidence Tamma checked: whatever is missing or not found is asked.
//!
//! The words are the agents' and stay on this computer: tasks for other devices, events and the
//! run's outputs carry ids and counts.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::devruns::test_gaps::clean;
use crate::engine::{load_workflow, wf_event, Step, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::tasks::{create_task, get_bookmark, open_bookmark, Gate, NewTask};
use crate::Workflows;

/// The gate a finished change waits at, and the `kind` of its card's subject.
pub const GATE: &str = "undecided";
/// The stable code of a refused answer from anyone but the person.
pub const PERSON_ONLY: &str = "WORK.UNDECIDED.PERSON_ONLY";
/// The answers a point's card offers. Any other text is the person's own reading.
pub const KEEP: &str = "keep";
pub const OTHER: &str = "other";
/// The action whose level and the dial, both at 100, let Tamma settle an open point itself:
/// the rule the requirements use.
pub const RULE: &str = "orc.resolve.ambiguity";
/// The member of a coding or a diff review reply that holds the points.
pub const FIELD: &str = "undecided";

const LEDGER: &str = "work.undecided";
const REPLIES: &str = "work.undecided.review";
/// The most points kept of one reply.
const MOST: usize = 60;
/// A quote shorter than this could be found in any request.
const MIN_QUOTE: usize = 10;
const FENCE_BYTES: usize = 64 * 1024;

/// What the coding turn is told to report (see `devruns::coding`).
pub(crate) const REPORT_RULE: &str = "`undecided`: did you have to choose a behaviour that the request, the requirements and the person's answers do not decide, and where another reasonable reading gives a different behaviour, different data or a different test result? Then one entry for each: `undecided` is the case nothing decides, `built` what your code does in it, `other` the other reading, and `example` one concrete case with the result of each reading. `touches` lists what the point is about, of stored_data, other_people, money and access (`[]` for none of them). `avoided` gives the place of a line in your `avoided` list about the same behaviour (1 is the first). Look first how the project already treats the same case: follow that, and it is no entry. Neither is a choice nobody can observe, such as a name or the code's structure. Do not stop to ask: build the reading that fits best, and Tamma asks the person before the merge. Give `[]` when there is none.";

/// The coding reply's member, as its contract shows it.
pub(crate) const REPORT_SHAPE: &str = "\"undecided\": [{\"undecided\": \"the case nothing decides\", \"built\": \"what the code does in it\", \"other\": \"the other reading\", \"example\": {\"when\": \"one concrete case\", \"built\": \"its result now\", \"other\": \"its result with the other reading\"}, \"touches\": [\"stored_data\" | \"other_people\" | \"money\" | \"access\"], \"avoided\": [1]}] (`[]` when there is none), ";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Example {
    pub when: String,
    pub built: String,
    pub other: String,
}

/// One behaviour nobody decided.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub id: String,
    pub undecided: String,
    #[serde(default)]
    pub built: String,
    #[serde(default)]
    pub other: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub example: Option<Example>,
    /// What it touches; `None` when that was not said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub touches: Option<Vec<String>>,
    /// The lines on what the tests stay clear of that are about this point.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub avoided: Vec<String>,
}

fn plain(text: &str) -> String {
    text.trim()
        .trim_end_matches(['?', '.'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn same(a: &str, b: &str) -> bool {
    plain(a) == plain(b)
}

/// The lines `item["avoided"]` names by place (1 is the first) or repeats.
fn linked(item: &Value, avoided: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let one: [Value; 1];
    let all: &[Value] = match &item["avoided"] {
        Value::Array(all) => all.as_slice(),
        Value::Null => &[],
        other => {
            one = [other.clone()];
            &one
        }
    };
    for x in all {
        let line = match x {
            Value::Number(n) => n
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .and_then(|n| avoided.get(n.checked_sub(1)?)),
            Value::String(s) => avoided.iter().find(|l| same(l, s)),
            _ => None,
        };
        if let Some(line) = line.filter(|l| !l.is_empty() && !out.contains(l)) {
            out.push(line.clone());
        }
    }
    out
}

impl Point {
    /// Reads one entry of a reply; `None` when it does not name what was undecided.
    fn read(item: &Value, avoided: &[String]) -> Option<Self> {
        let text = |v: &Value| v.as_str().and_then(clean).unwrap_or_default();
        if let Some(only) = item.as_str() {
            return clean(only).map(|undecided| Self {
                undecided,
                ..Self::default()
            });
        }
        let undecided = item[FIELD].as_str().and_then(clean)?;
        let example = &item["example"];
        Some(Self {
            id: String::new(),
            undecided,
            built: text(&item["built"]),
            other: text(&item["other"]),
            example: example.is_object().then(|| Example {
                when: text(&example["when"]),
                built: text(&example["built"]),
                other: text(&example["other"]),
            }),
            touches: item["touches"].as_array().map(|all| {
                all.iter()
                    .filter_map(Value::as_str)
                    .filter_map(clean)
                    .collect()
            }),
            avoided: linked(item, avoided),
        })
    }

    /// Whether the person can be asked: both readings, and an example they differ in.
    fn can_ask(&self) -> bool {
        !self.built.is_empty()
            && !self.other.is_empty()
            && !same(&self.built, &self.other)
            && self.example.as_ref().is_some_and(|e| {
                !e.when.is_empty()
                    && !e.built.is_empty()
                    && !e.other.is_empty()
                    && !same(&e.built, &e.other)
            })
    }

    /// Takes over what `newer` says, keeping what it leaves out.
    fn update(&mut self, newer: &Self) {
        for (old, new) in [
            (&mut self.built, &newer.built),
            (&mut self.other, &newer.other),
        ] {
            if !new.is_empty() {
                old.clone_from(new);
            }
        }
        if newer.example.is_some() {
            self.example.clone_from(&newer.example);
        }
        self.link(newer);
    }

    /// Adds what `other` says the point touches and is linked to.
    fn link(&mut self, other: &Self) {
        if let Some(more) = &other.touches {
            let mine = self.touches.get_or_insert_with(Vec::new);
            for t in more {
                if !mine.contains(t) {
                    mine.push(t.clone());
                }
            }
        }
        for line in &other.avoided {
            if !self.avoided.contains(line) {
                self.avoided.push(line.clone());
            }
        }
    }

    fn lines(&self) -> String {
        let mut out = format!("[{}] {}", self.id, self.undecided);
        let mut add = |label: &str, text: &str| {
            if !text.is_empty() {
                out.push_str(&format!("\n  {label}: {text}"));
            }
        };
        add("Built", &self.built);
        add("Other reading", &self.other);
        if let Some(e) = &self.example {
            add(
                "Example",
                &format!(
                    "{}: now {}; with the other reading {}",
                    e.when, e.built, e.other
                ),
            );
        }
        for line in &self.avoided {
            add("The tests stay clear of it", line);
        }
        out
    }
}

/// The points a coding run's turns report, kept with the run and handed to the next run on the
/// same work.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Undecided {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<Point>,
    /// How many ids were given out.
    #[serde(default)]
    given: u32,
}

impl Undecided {
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Reads one reply; `avoided` is its list of what the tests stay clear of. A finished turn's
    /// points replace the ones before, which it was given to check; a turn that did not finish
    /// only adds; a reply without the field changes nothing. An entry with only the id of an
    /// earlier point keeps that point's words.
    pub fn read(&mut self, reply: &Value, finished: bool, avoided: &[String]) {
        let Some(items) = items(&reply[FIELD]) else {
            return;
        };
        let before = self.points.clone();
        if finished {
            self.points.clear();
        }
        for item in items {
            let known = item["id"]
                .as_str()
                .and_then(|id| before.iter().find(|p| p.id == id.trim()));
            let point = match (Point::read(&item, avoided), known) {
                (None, None) => continue,
                (None, Some(known)) => {
                    let mut p = known.clone();
                    let links = linked(&item, avoided);
                    if !links.is_empty() {
                        p.avoided = links;
                    }
                    p
                }
                (Some(mut p), _) => {
                    match before.iter().find(|b| same(&b.undecided, &p.undecided)) {
                        Some(b) => p.id.clone_from(&b.id),
                        None => {
                            self.given += 1;
                            p.id = format!("b{}", self.given);
                        }
                    }
                    p
                }
            };
            match self
                .points
                .iter_mut()
                .find(|p| same(&p.undecided, &point.undecided))
            {
                Some(p) => *p = point,
                None if self.points.len() < MOST => self.points.push(point),
                None => tracing::warn!("more undecided behaviours than are kept"),
            }
        }
    }

    /// What the next turn that may change the code is given to check.
    pub(crate) fn for_turn(&self) -> Option<String> {
        (!self.is_empty()).then(|| {
            self.points
                .iter()
                .map(Point::lines)
                .collect::<Vec<_>>()
                .join("\n")
        })
    }
}

/// A reply's entries; `None` when the field is missing or cannot be read.
fn items(said: &Value) -> Option<Vec<Value>> {
    match said {
        Value::Array(all) => Some(all.clone()),
        Value::Object(_) => Some(vec![said.clone()]),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    Agent,
    Reviewer,
}

/// Why a point needs no question. Tamma checked the evidence of each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub(crate) enum Reason {
    /// The request, the requirements or an answer says it, in these words.
    Decided { quote: String },
    /// The project did it this way before the change.
    Project { file: String, line: u64 },
    /// Nobody can see the difference. Never for a point on stored data, other people, money or
    /// access.
    Unobservable { why: String },
    /// A fix round took the behaviour out of the change.
    Gone { why: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum State {
    /// To be asked.
    Open,
    /// Its readings are not told apart: shown in the work's details, never asked.
    Listed,
    Dropped(Reason),
    Settled {
        /// What was built stays.
        keep: bool,
        /// The reading that was chosen, in words.
        answer: String,
        /// The person decided; else Tamma did, by [`RULE`].
        person: bool,
        /// The review round it was settled in.
        at: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub point: Point,
    pub from: Source,
    /// The last finished coding run still reports it.
    #[serde(default)]
    pub reported: bool,
    /// The review round it came up in.
    #[serde(default)]
    pub round: u64,
    #[serde(flatten)]
    pub state: State,
}

/// Every point of one work run, and what became of it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Ledger {
    #[serde(default)]
    pub entries: Vec<Entry>,
    /// The reviews that were read into it.
    #[serde(default)]
    pub read: Vec<String>,
}

/// What a dropped point's evidence is checked against.
pub(crate) struct Evidence<'a> {
    /// The request, the requirements and the answers.
    pub asked: &'a str,
    /// Whether a file had such a line before the change.
    pub in_project: &'a dyn Fn(&str, u64) -> bool,
}

impl Ledger {
    pub(crate) fn load(conn: &Connection, workflow_id: &str) -> Result<Self> {
        Ok(match crate::inputs::kept(conn, LEDGER, workflow_id)? {
            Some(v) => serde_json::from_value(v)?,
            None => Self::default(),
        })
    }

    fn save(&self, conn: &Connection, workflow_id: &str) -> Result<()> {
        crate::inputs::keep(conn, LEDGER, workflow_id, &serde_json::to_value(self)?)
    }

    fn find(&mut self, undecided: &str) -> Option<&mut Entry> {
        self.entries
            .iter_mut()
            .find(|e| same(&e.point.undecided, undecided))
    }

    fn add(&mut self, mut point: Point, from: Source, round: u64) {
        point.id = format!("p{}", self.entries.len() + 1);
        let mut entry = Entry {
            point,
            from,
            reported: from == Source::Agent,
            round,
            state: State::Open,
        };
        entry.weigh();
        self.entries.push(entry);
    }

    /// Takes in what the last finished coding run reports.
    pub(crate) fn report(&mut self, said: &Undecided, round: u64) {
        for e in &mut self.entries {
            e.reported = false;
        }
        for p in &said.points {
            let Some(e) = self.find(&p.undecided) else {
                self.add(p.clone(), Source::Agent, round);
                continue;
            };
            e.reported = true;
            let reworded = !p.built.is_empty() && !same(&p.built, &e.point.built);
            let pending = matches!(e.state, State::Open | State::Listed);
            // What was kept or dropped is no longer what is built, or is back in the change:
            // that is a new question.
            let again = match &e.state {
                State::Dropped(Reason::Gone { .. }) => true,
                State::Settled { keep: true, .. } | State::Dropped(_) => reworded,
                _ => false,
            };
            if again {
                e.round = round;
            }
            if again || pending {
                e.point.update(p);
                e.weigh();
            } else {
                e.point.link(p);
            }
        }
    }

    /// Takes in one reviewer's reply (its [`FIELD`]), once for each `key`. `drops`: whether this
    /// reviewer alone may drop a point.
    pub(crate) fn review(
        &mut self,
        key: &str,
        said: &Value,
        round: u64,
        avoided: &[String],
        evidence: &Evidence<'_>,
        drops: bool,
    ) {
        if self.read.iter().any(|k| k == key) {
            return;
        }
        self.read.push(key.to_owned());
        for item in items(said).unwrap_or_default().iter().take(MOST) {
            let id = item["id"].as_str().map(str::trim).unwrap_or_default();
            let point = Point::read(item, avoided);
            let at = self
                .entries
                .iter()
                .position(|e| !id.is_empty() && e.point.id == id)
                .or_else(|| {
                    let p = point.as_ref()?;
                    self.entries
                        .iter()
                        .position(|e| same(&e.point.undecided, &p.undecided))
                });
            let Some(at) = at else {
                if let Some(point) = point {
                    self.add(point, Source::Reviewer, round);
                }
                continue;
            };
            let e = &mut self.entries[at];
            if !matches!(e.state, State::Open | State::Listed) {
                continue;
            }
            // The reviewer adds what the report left out; it does not reword the rest.
            let mut given = item.clone();
            if let Some(o) = given.as_object_mut() {
                o.insert(FIELD.into(), json!(e.point.undecided));
            }
            let more = Point::read(&given, avoided).unwrap_or_default();
            let said_touches = more.touches.is_some();
            if !e.point.can_ask() {
                e.point.update(&more);
            }
            e.point.link(&more);
            e.weigh();
            if drops {
                if let Some(why) = e.dropped(item, round, said_touches, evidence) {
                    e.state = State::Dropped(why);
                }
            }
        }
    }

    fn open(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| e.state == State::Open)
    }

    /// The points the person or [`RULE`] changed in `round`: what the next fix round builds.
    fn changed(&self, round: u64) -> Vec<&Entry> {
        self.entries
            .iter()
            .filter(|e| matches!(&e.state, State::Settled { keep: false, at, .. } if *at == round))
            .collect()
    }

    /// Records the answers to the points on a card. A point with no answer stays open.
    fn answer(&mut self, ids: &Value, response: &Value, round: u64) -> Vec<(String, String)> {
        let feedback = (response["decision"] == "request_revision")
            .then(|| response["feedback"].as_str())
            .flatten()
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let mut told = Vec::new();
        for e in &mut self.entries {
            let id = json!(e.point.id);
            if e.state != State::Open || !ids.as_array().is_some_and(|a| a.contains(&id)) {
                continue;
            }
            let given = response["answers"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|a| a["questionId"] == id)
                .and_then(|a| a["answer"].as_str())
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .or(feedback);
            let Some(given) = given else { continue };
            let (keep, answer, line) = match given {
                KEEP => (
                    true,
                    e.point.built.clone(),
                    format!("Keep what was built: {}", e.point.built),
                ),
                OTHER => (
                    false,
                    e.point.other.clone(),
                    format!("Not what was built. Do this instead: {}", e.point.other),
                ),
                own => (
                    false,
                    own.to_owned(),
                    format!("Not as built. In the person's words: {own}"),
                ),
            };
            told.push((e.question(), line));
            e.state = State::Settled {
                keep,
                answer,
                person: true,
                at: round,
            };
        }
        told
    }
}

impl Entry {
    /// Open when it can be asked, else only listed.
    fn weigh(&mut self) {
        self.state = if self.point.can_ask() {
            State::Open
        } else {
            State::Listed
        };
    }

    /// The reason a reviewer's entry gives for asking nothing, when its evidence holds.
    fn dropped(
        &self,
        item: &Value,
        round: u64,
        said_touches: bool,
        evidence: &Evidence<'_>,
    ) -> Option<Reason> {
        let why = || item["why"].as_str().and_then(clean);
        match item["because"].as_str().map(str::trim)? {
            "decided" => {
                let said = item["quote"].as_str()?;
                let words = plain(said.trim().trim_matches(|c: char| "\"'`“”‘’«»".contains(c)));
                let quote = clean(said)?;
                (words.chars().count() >= MIN_QUOTE && plain(evidence.asked).contains(&words))
                    .then_some(Reason::Decided { quote })
            }
            "project" => {
                let file = item["file"].as_str()?.trim().to_owned();
                let line = match &item["line"] {
                    Value::String(s) => s.trim().parse().ok()?,
                    v => v.as_u64()?,
                };
                (evidence.in_project)(&file, line).then_some(Reason::Project { file, line })
            }
            "unobservable" => {
                // Said by this reviewer to touch nothing, and by nobody to touch something.
                let touches_nothing =
                    said_touches && self.point.touches.as_ref().is_some_and(Vec::is_empty);
                touches_nothing
                    .then(why)
                    .flatten()
                    .map(|why| Reason::Unobservable { why })
            }
            // Only after a fix round, and only when the coding run no longer reports it.
            "gone" => (round > self.round && !self.reported)
                .then(why)
                .flatten()
                .map(|why| Reason::Gone { why }),
            _ => None,
        }
    }

    /// The point as the later stages read it with its answer.
    fn question(&self) -> String {
        format!(
            "Behaviour {}: {} (built: {}; other reading: {})",
            self.point.id, self.point.undecided, self.point.built, self.point.other
        )
    }

    /// The point as its card shows it on this computer.
    fn card(&self) -> Value {
        let show = |t: &str| tamma_core::redact::scrub_for_posting(t);
        let e = self.point.example.clone().unwrap_or_default();
        json!({
            "questionId": self.point.id,
            "impact": "high",
            "question": show(&self.point.undecided),
            "built": show(&self.point.built),
            "other": show(&self.point.other),
            "example": {"when": show(&e.when), "built": show(&e.built), "other": show(&e.other)},
            "avoided": self.point.avoided.iter().map(|l| show(l)).collect::<Vec<_>>(),
            "found_by": self.from,
        })
    }
}

/// Removes the words of a card's points, for a copy that may leave this computer.
pub(crate) fn without_words(subject: &mut Value) {
    if subject["kind"] != GATE {
        return;
    }
    for q in subject["questions"].as_array_mut().into_iter().flatten() {
        *q = json!({"questionId": q["questionId"], "impact": q["impact"]});
    }
}

/// Refuses an answer about open points from anyone but the person: their own card, and the
/// delivery approval that carries them. An escalated copy keeps the card's subject.
pub(crate) fn check_answer(subject: &Value, principal: &str) -> Result<()> {
    let about = subject["kind"] == GATE || subject[GATE].is_array();
    if about && !crate::open_points::may_answer(principal) {
        return Err(WorkflowError::coded(
            tamma_core::ErrorCode::InvalidRequest,
            PERSON_ONLY,
            "Only the person decides a behaviour their request leaves open.",
        ));
    }
    Ok(())
}

/// Takes the points out of a review reply before it is checked and stored as a review: the
/// review document keeps its shape, an unreadable list costs no second turn, and the words stay
/// out of a document other devices can read.
pub(crate) fn take(body: &mut Value) -> Option<Value> {
    if !(body["verdict"].is_string() && body["subject"].is_object()) {
        return None;
    }
    body.as_object_mut()?.remove(FIELD)
}

/// Keeps what [`take`] took out of the reply of the review run `run_id`.
pub(crate) fn keep_reply(conn: &Connection, run_id: &str, said: &Value) -> Result<()> {
    // A reply sent back for its shape named points; the repaired one that names none takes
    // nothing back.
    let none = said.as_array().is_some_and(Vec::is_empty);
    if none && crate::inputs::kept(conn, REPLIES, run_id)?.is_some() {
        return Ok(());
    }
    crate::inputs::keep(conn, REPLIES, run_id, said)
}

/// What the reviewer is asked: to judge each point there is, and to look for more. The agent's
/// words are fenced as data.
fn reviewer_ask(ledger: &Ledger, form: &str) -> String {
    let mut out = format!(
        "Behaviour nobody decided. Look in the change for behaviour that the request, the requirements and the person's answers do not decide, where another reasonable reading gives a different behaviour, different data or a different test result. The person is asked about each one before the merge. It is not an issue and does not change your verdict: raise an issue only for what is wrong. {form} Each entry for a point that is not listed below: {{\"undecided\": \"the case nothing decides\", \"built\": \"what the change does in it\", \"other\": \"the other reading\", \"example\": {{\"when\": \"one concrete case\", \"built\": \"its result now\", \"other\": \"its result with the other reading\"}}, \"touches\": [\"stored_data\" | \"other_people\" | \"money\" | \"access\"], \"avoided\": [the places, 1 first, of the lines under known behaviours the tests stay clear of that are about it]}}. Leave out what the project already does one way in the same case, and what nobody can observe."
    );
    let known: Vec<String> = ledger
        .entries
        .iter()
        .filter(|e| matches!(e.state, State::Open | State::Listed))
        .map(|e| {
            let gone = if e.reported || e.from == Source::Reviewer {
                ""
            } else {
                "\n  The implementer no longer reports this one."
            };
            format!("{}{gone}", e.point.lines())
        })
        .collect();
    if !known.is_empty() {
        out.push_str(&format!(
            "\nThese points are known already. Give one entry for each, with its `id`, and do not describe it again under other words. `{{\"id\": \"p1\"}}` alone means the person is asked. A point needs no question only for one of these reasons, and Tamma checks what you give: {{\"id\": \"p1\", \"because\": \"decided\", \"quote\": \"the exact words of the request, a requirement or an answer that decide it\"}}; {{\"id\": \"p1\", \"because\": \"project\", \"file\": \"path/from/repo/root\", \"line\": 12}} for the place where the project did it this way before the change; {{\"id\": \"p1\", \"because\": \"unobservable\", \"touches\": [], \"why\": \"...\"}} when nobody can see the difference, never for stored data, other people, money or access; {{\"id\": \"p1\", \"because\": \"gone\", \"why\": \"...\"}} when a fix round took it out of the change. That it is a usual default is no reason.\n{}",
            crate::inputs::fenced("tamma-undecided", &known.join("\n"), FENCE_BYTES)
        ));
    }
    out
}

const LOCAL_FORM: &str = "Give them in one more member at the top of your reply, beside `issues`, that the reply shape does not list: \"undecided\": [ … ], `[]` when there is none.";
const CLOUD_FORM: &str =
    "Give them in the same JSON object, as \"undecided\": [ … ], `[]` when there is none.";

/// What came of asking about the open points.
pub(crate) enum Asked {
    /// Nothing is open: the change goes on.
    Go,
    Wait(Step),
    /// The person chose another behaviour: the review that sends the work back.
    Change(Value),
}

/// The delivery approval of a run on Tamma AI that holds open points.
pub struct OpenDelivery {
    pub ids: Vec<String>,
    pub title: String,
    /// Ids and counts only.
    pub shared: String,
    /// The card on this computer.
    pub local: String,
}

impl Workflows {
    /// The last coding run of a work run: what it says is undecided and what its tests avoid.
    fn undecided_reported(&self, wf: &WorkflowRow) -> Result<(Undecided, Vec<String>)> {
        let facts = self.read(|c| crate::devruns::store::last_coding_facts(c, &wf.workflow_id))?;
        Ok(facts.map_or_else(Default::default, |f| {
            let avoided = f.test_gaps.avoided.lines;
            (f.undecided, avoided.into_iter().map(|l| l.text).collect())
        }))
    }

    /// The part of a diff review's brief on undecided behaviour. The coding run's report goes in
    /// the ledger first, so the reviewer names each point by the id the person's card uses.
    pub(crate) fn undecided_brief(&self, wf: &WorkflowRow, round: u64) -> Result<String> {
        let ledger = self.undecided_report(wf, round)?;
        Ok(reviewer_ask(&ledger, LOCAL_FORM))
    }

    /// [`Self::undecided_brief`] for a reviewer of a run on Tamma AI.
    pub fn undecided_cloud_brief(&self, wf: &WorkflowRow) -> Result<String> {
        let round = self.undecided_cloud_round(wf)?;
        let ledger = self.undecided_report(wf, round)?;
        Ok(reviewer_ask(&ledger, CLOUD_FORM))
    }

    /// A run on Tamma AI counts no review rounds here: each review that was read is one.
    fn undecided_cloud_round(&self, wf: &WorkflowRow) -> Result<u64> {
        let ledger = self.read(|c| Ledger::load(c, &wf.workflow_id))?;
        Ok(ledger.read.len() as u64)
    }

    fn undecided_report(&self, wf: &WorkflowRow, round: u64) -> Result<Ledger> {
        let (said, _) = self.undecided_reported(wf)?;
        self.tx(|tx| {
            let mut ledger = Ledger::load(tx, &wf.workflow_id)?;
            let before = ledger.clone();
            ledger.report(&said, round);
            if ledger != before {
                ledger.save(tx, &wf.workflow_id)?;
            }
            Ok(ledger)
        })
    }

    /// Reads a finished diff review's points into the ledger, once.
    pub(crate) fn undecided_reviewed(
        &self,
        wf: &WorkflowRow,
        implement: &Value,
        review_run: &str,
        round: u64,
    ) -> Result<()> {
        self.undecided_report(wf, round)?;
        let said = self.read(|c| crate::inputs::kept(c, REPLIES, review_run))?;
        let base = crate::completion::comparison_base(wf, implement).map(str::to_owned);
        let root = implement["worktree_id"]
            .as_str()
            .zip(self.cfg.ports.workspace.as_ref())
            .and_then(|(id, ws)| ws.active_path(id).ok());
        self.undecided_read(
            wf,
            review_run,
            &said.unwrap_or(Value::Null),
            round,
            root.as_deref().zip(base.as_deref()),
            true,
        )
    }

    /// Reads one reviewer's reply of a run on Tamma AI. `alone`: it is the only reviewer, so a
    /// point may be dropped on its evidence; one seat of several only adds points.
    pub fn undecided_cloud_reviewed(
        &self,
        wf: &WorkflowRow,
        key: &str,
        reply: &str,
        alone: bool,
    ) -> Result<()> {
        let round = self.undecided_cloud_round(wf)?;
        self.undecided_report(wf, round)?;
        let said = crate::ports::extract_json_object(reply)
            .map(|v| v[FIELD].clone())
            .unwrap_or_default();
        let checkout = self.undecided_checkout(wf);
        let project = checkout
            .as_ref()
            .map(|r| (r.worktree_path.as_path(), r.resolved_base_oid.as_str()));
        self.undecided_read(wf, key, &said, round, project, alone)
    }

    fn undecided_read(
        &self,
        wf: &WorkflowRow,
        key: &str,
        said: &Value,
        round: u64,
        project: Option<(&std::path::Path, &str)>,
        drops: bool,
    ) -> Result<()> {
        let (_, avoided) = self.undecided_reported(wf)?;
        let inputs = self.request_inputs(wf)?;
        let mut asked = inputs.request;
        asked.extend(inputs.answers);
        asked.extend(inputs.approved.map(|a| a.document));
        asked.extend(self.read(|c| not_done_replies(c, &wf.workflow_id))?);
        let git = self.cfg.ports.workspace.as_ref().map(|ws| ws.git().clone());
        let in_project = |file: &str, line: u64| {
            git.as_ref()
                .zip(project)
                .is_some_and(|(git, (root, base))| had_line(git, root, base, file, line))
        };
        let evidence = Evidence {
            asked: &asked.join("\n"),
            in_project: &in_project,
        };
        // The project's files are read before the write transaction. When the ledger changed
        // meanwhile (another reader), the reply is read into the newer one.
        loop {
            let mut ledger = self.read(|c| Ledger::load(c, &wf.workflow_id))?;
            let before = ledger.clone();
            ledger.review(key, said, round, &avoided, &evidence, drops);
            if ledger == before {
                return Ok(());
            }
            let saved = self.tx(|tx| {
                let current = Ledger::load(tx, &wf.workflow_id)? == before;
                if current {
                    ledger.save(tx, &wf.workflow_id)?;
                }
                Ok(current)
            })?;
            if saved {
                return Ok(());
            }
        }
    }

    /// Holds a change whose review passed until every open point is decided.
    pub(crate) fn undecided_hold(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        round: u64,
    ) -> Result<Asked> {
        let now = self.now();
        self.tx(|tx| {
            let current = load_workflow(tx, &wf.workflow_id)?;
            if current.generation != wf.generation || current.status != "running" {
                return Ok(Asked::Wait(Step::Stale));
            }
            let mut ledger = Ledger::load(tx, &wf.workflow_id)?;
            let revision = format!("r{round}");
            let mut attempt = 0;
            loop {
                let gate = Gate {
                    workflow_id: &wf.workflow_id,
                    generation: wf.generation,
                    gate: GATE,
                    subject_id: stage_id,
                    subject_revision: &revision,
                    attempt,
                };
                let Some(bm) = get_bookmark(tx, &gate.id())? else {
                    break;
                };
                if bm.is_open() {
                    return Ok(Asked::Wait(Step::Waiting {
                        bookmark_id: bm.bookmark_id,
                        kind: GATE.into(),
                    }));
                }
                let response = bm.response.clone().unwrap_or(Value::Null);
                let by = bm.consumed_by.as_deref().unwrap_or_default();
                if crate::open_points::may_answer(by) {
                    if response["decision"] == "reject" {
                        return Ok(Asked::Wait(Step::Rejected {
                            reason: "The person stopped the work at a behaviour the request leaves open.".into(),
                        }));
                    }
                    let told = ledger.answer(&bm.request["points"], &response, round);
                    if !told.is_empty() {
                        ledger.save(tx, &wf.workflow_id)?;
                        crate::open_points::record_settled_points(tx, &wf.workflow_id, &told)?;
                        let changed = ledger.changed(round).len();
                        wf_event(
                            tx,
                            "WORKFLOW.UNDECIDED.SETTLED",
                            wf,
                            "running",
                            json!({"decided_by": "person", "answered": told.len(), "changed": changed, "left": ledger.open().count()}),
                        )?;
                    }
                }
                attempt += 1;
            }
            if ledger.open().next().is_some()
                && by_rule(tx)?
            {
                settle_by_rule(tx, wf, &mut ledger, round)?;
            }
            let open: Vec<&Entry> = ledger.open().collect();
            if open.is_empty() {
                let changed = ledger.changed(round);
                return Ok(if changed.is_empty() {
                    Asked::Go
                } else {
                    Asked::Change(change_review(&changed))
                });
            }
            let ids: Vec<&str> = open.iter().map(|e| e.point.id.as_str()).collect();
            let gate = Gate {
                workflow_id: &wf.workflow_id,
                generation: wf.generation,
                gate: GATE,
                subject_id: stage_id,
                subject_revision: &revision,
                attempt,
            };
            let (bm, fresh) = open_bookmark(
                tx,
                &gate,
                &json!({"points": ids}),
                "clarification-answers/v1",
                &now,
            )?;
            if fresh {
                let questions: Vec<Value> = open.iter().map(|e| e.card()).collect();
                create_task(
                    tx,
                    &bm.bookmark_id,
                    &NewTask {
                        kind: "clarification",
                        workflow_id: wf.workflow_id.clone(),
                        issue_id: wf.issue_id.clone(),
                        project_id: wf.project_id.clone(),
                        title: "Behaviour your request leaves open".into(),
                        summary: format!(
                            "The change is built and reviewed. {} not decided by the request, the requirements or your answers, so the agent had to choose. Keep what was built, or choose the other reading: that starts a fix round. Nothing is merged until you answer.",
                            counted(open.len())
                        ),
                        subject: json!({"kind": GATE, "id": stage_id, "revision": revision, "questions": questions}),
                        action_key: RULE.into(),
                        reason: "behaviour the request leaves open needs the person".into(),
                        always_escalate: true,
                    },
                    &now,
                )?;
                wf_event(
                    tx,
                    "WORKFLOW.UNDECIDED.ASKED",
                    wf,
                    "waiting",
                    json!({"stage_id": stage_id, "round": round, "asked": open.len()}),
                )?;
            }
            Ok(Asked::Wait(Step::Waiting {
                bookmark_id: bm.bookmark_id,
                kind: GATE.into(),
            }))
        })
    }

    /// The lines on what the tests avoid that the person was already asked about, as one of
    /// their points: the merge question does not repeat them.
    pub(crate) fn undecided_asked_lines(&self, workflow_id: &str) -> Vec<String> {
        self.read(|c| Ledger::load(c, workflow_id))
            .map(|l| {
                l.entries
                    .into_iter()
                    .filter(|e| matches!(e.state, State::Settled { person: true, .. }))
                    .flat_map(|e| e.point.avoided)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Every point of a work run and what became of it, for Desktop's own view of the work.
    /// Never for an agent, the Orchestrator or another device.
    pub fn undecided_details(&self, workflow_id: &str) -> Result<Vec<Value>> {
        let ledger = self.read(|c| Ledger::load(c, workflow_id))?;
        let show = |t: &str| tamma_core::redact::scrub_for_posting(t);
        Ok(ledger
            .entries
            .iter()
            .map(|e| {
                let mut v = e.card();
                let outcome = match &e.state {
                    State::Open => json!({"state": "open"}),
                    State::Listed => json!({"state": "listed"}),
                    State::Dropped(why) => {
                        let (reason, evidence) = match why {
                            Reason::Decided { quote } => ("decided", show(quote)),
                            Reason::Project { file, line } => ("project", format!("{file}:{line}")),
                            Reason::Unobservable { why } => ("unobservable", show(why)),
                            Reason::Gone { why } => ("gone", show(why)),
                        };
                        json!({"state": "dropped", "reason": reason, "evidence": evidence})
                    }
                    State::Settled {
                        keep,
                        answer,
                        person,
                        ..
                    } => json!({
                        "state": if *keep { "kept" } else { "changed" },
                        "answer": show(answer),
                        "decided_by": if *person { "person" } else { "tamma" },
                    }),
                };
                if let (Some(v), Value::Object(o)) = (v.as_object_mut(), outcome) {
                    v.extend(o);
                }
                v
            })
            .collect())
    }

    /// The open points a run on Tamma AI is about to deliver, as the approval that asks the
    /// person; `None` when nothing is open. The server has no step yet that could take another
    /// reading back into the run, so the card says what a "no" does before the person chooses.
    pub fn undecided_delivery(&self, wf: &WorkflowRow) -> Result<Option<OpenDelivery>> {
        let round = self.undecided_cloud_round(wf)?;
        // Also what no reviewer was asked about.
        self.undecided_report(wf, round)?;
        let ledger = self.tx(|tx| {
            let mut ledger = Ledger::load(tx, &wf.workflow_id)?;
            if ledger.open().next().is_some() && by_rule(tx)? {
                settle_by_rule(tx, wf, &mut ledger, round)?;
            }
            Ok(ledger)
        })?;
        let open: Vec<&Entry> = ledger.open().collect();
        if open.is_empty() {
            return Ok(None);
        }
        let points: Vec<String> = open
            .iter()
            .map(|e| {
                let p = &e.point;
                let x = p.example.clone().unwrap_or_default();
                tamma_core::redact::scrub_for_posting(&format!(
                    "- {}\n  Built: {}\n  Other reading: {}\n  Example: {}. Now: {}. With the other reading: {}.",
                    p.undecided, p.built, p.other, x.when, x.built, x.other
                ))
            })
            .collect();
        let place = self.undecided_place(wf);
        let shared = format!(
            "The change is reviewed, but {} not decided by the request, the requirements or your answers. Open this on the computer that did the work to read them.",
            counted(open.len()).to_lowercase()
        );
        Ok(Some(OpenDelivery {
            ids: open.iter().map(|e| e.point.id.clone()).collect(),
            title: "Deliver the change as it was built?".into(),
            shared,
            local: format!(
                "The change is reviewed. {} not decided by the request, the requirements or your answers, so the agent had to choose:\n{}\n\nAccept to keep all of it as built and deliver the change. Reject to deliver nothing: this run then ends without a merge. The change is not lost. It stays {place}. To get another reading, answer the run's \"Not done\" question with the behaviour you want, and Tamma works on from there; or merge or change the branch yourself.",
                counted(open.len()),
                points.join("\n"),
            ),
        }))
    }

    /// Where the finished change of a work run is, in words.
    fn undecided_place(&self, wf: &WorkflowRow) -> String {
        match self.undecided_checkout(wf) {
            Some(r) => {
                let folder = r.worktree_path.display();
                match r.branch {
                    Some(b) => format!("on the branch {b} in {folder}"),
                    None => format!("in {folder}"),
                }
            }
            None => "in the run's own folder".to_owned(),
        }
    }

    /// Records that the person delivered the open points as they were built.
    pub fn undecided_delivered(&self, wf: &WorkflowRow, ids: &[String]) -> Result<()> {
        let round = self.undecided_cloud_round(wf)?;
        self.tx(|tx| {
            let mut ledger = Ledger::load(tx, &wf.workflow_id)?;
            let answers: Vec<Value> = ids
                .iter()
                .map(|id| json!({"questionId": id, "answer": KEEP}))
                .collect();
            let told = ledger.answer(
                &json!(ids),
                &json!({"decision": "accept", "answers": answers}),
                round,
            );
            ledger.save(tx, &wf.workflow_id)?;
            crate::open_points::record_settled_points(tx, &wf.workflow_id, &told)?;
            wf_event(
                tx,
                "WORKFLOW.UNDECIDED.SETTLED",
                wf,
                "running",
                json!({"decided_by": "person", "answered": told.len(), "changed": 0, "left": ledger.open().count()}),
            )
        })
    }

    /// What a run that ended without a merge tells the person about its open points; `None`
    /// when none is open. Counts only: it goes into the run's checks.
    pub(crate) fn undecided_left(&self, wf: &WorkflowRow) -> Option<String> {
        let ledger = self.read(|c| Ledger::load(c, &wf.workflow_id)).ok()?;
        let open = ledger.open().count();
        let branch = self
            .undecided_checkout(wf)
            .and_then(|r| r.branch)
            .map_or_else(
                || "the run's branch".to_owned(),
                |b| format!("the branch {b}"),
            );
        (open > 0).then(|| {
            format!(
                "{} not decided, so the change was not merged. It is still on {branch}. Reply with the behaviour you want and Tamma goes on from the change, or merge the branch yourself. The run's result card lists each one with both readings.",
                counted(open)
            )
        })
    }

    fn undecided_checkout(&self, wf: &WorkflowRow) -> Option<tamma_git::WorktreeRecord> {
        let ws = self.cfg.ports.workspace.as_deref()?;
        crate::engine::existing_checkout(ws, wf).ok().flatten()
    }
}

/// What the person replied to the run's "Not done" questions, in their words.
fn not_done_replies(conn: &Connection, workflow_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT COALESCE(consumed_by, ''), json_extract(response, '$.feedback') FROM bookmarks
         WHERE workflow_id = ?1 AND gate = 'user_escalation' AND subject_id = ?2
           AND json_extract(response, '$.feedback') IS NOT NULL ORDER BY opened_at",
    )?;
    let rows = stmt
        .query_map([workflow_id, crate::done_gates::NOT_DONE], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter(|(by, _)| crate::done_gates::by_person(by))
        .map(|(_, said)| said)
        .collect())
}

fn counted(n: usize) -> String {
    if n == 1 {
        "One behaviour is".to_owned()
    } else {
        format!("{n} behaviours are")
    }
}

/// Whether Tamma may decide without the person: exactly when it may for the requirements.
fn by_rule(conn: &Connection) -> Result<bool> {
    let level = crate::policy::decide(conn, RULE)?;
    Ok(crate::requirements::driver::is_automated_threshold(&level))
}

/// Where Tamma may settle an ambiguity itself, what was built stays, recorded as Tamma's choice.
fn settle_by_rule(
    tx: &Connection,
    wf: &WorkflowRow,
    ledger: &mut Ledger,
    round: u64,
) -> Result<()> {
    let mut kept = 0;
    for e in &mut ledger.entries {
        if e.state == State::Open {
            kept += 1;
            e.state = State::Settled {
                keep: true,
                answer: e.point.built.clone(),
                person: false,
                at: round,
            };
        }
    }
    ledger.save(tx, &wf.workflow_id)?;
    wf_event(
        tx,
        "WORKFLOW.UNDECIDED.SETTLED",
        wf,
        "running",
        json!({"decided_by": "tamma", "answered": kept, "changed": 0, "left": 0}),
    )
}

/// The review that sends the chosen readings back. It is part of the run's outputs, which other
/// devices read, so it names the points; the person's answers, which every turn is given on
/// this computer, say what they chose.
fn change_review(changed: &[&Entry]) -> Value {
    let issues: Vec<Value> = changed
        .iter()
        .map(|e| {
            let id = &e.point.id;
            json!({
                "id": format!("undecided-{id}"),
                "severity": "blocking",
                "category": "correctness",
                "description": format!("The person decided behaviour {id} differently from what was built. Their answers, given with this work, say under \"Behaviour {id}\" what they want."),
                "proposedAction": format!("Change behaviour {id} to what the person chose, and cover it with a test."),
            })
        })
        .collect();
    json!({
        "verdict": "request_changes",
        "summary": "The person chose another behaviour than the one that was built.",
        "issues": issues,
    })
}

/// Whether `file` had a line `line` with something on it at `base`, the commit the change
/// started from. Read from git, so no path leads out of the project.
fn had_line(
    git: &tamma_git::Git,
    root: &std::path::Path,
    base: &str,
    file: &str,
    line: u64,
) -> bool {
    let file = file.strip_prefix("./").unwrap_or(file);
    if file.is_empty() || line == 0 {
        return false;
    }
    git.cmd(root)
        .args([
            "show",
            "--no-textconv",
            "--end-of-options",
            &format!("{base}:{file}"),
        ])
        .run_allow_fail_bounded(4 * 1024 * 1024)
        .ok()
        .filter(|(out, _)| out.success())
        .is_some_and(|(out, _)| {
            usize::try_from(line - 1)
                .ok()
                .and_then(|n| out.text().lines().nth(n).map(|l| !l.trim().is_empty()))
                .unwrap_or(false)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(undecided: &str) -> Value {
        json!({
            "undecided": undecided, "built": "it is refused", "other": "it is accepted",
            "example": {"when": "a meeting yesterday", "built": "error 400", "other": "it is saved"},
            "touches": [],
        })
    }

    fn report(points: Value) -> Undecided {
        let mut said = Undecided::default();
        said.read(&json!({"undecided": points}), true, &[]);
        said
    }

    const NOTHING: Evidence<'static> = Evidence {
        asked: "",
        in_project: &|_, _| false,
    };

    fn states(l: &Ledger) -> Vec<(&str, &State)> {
        l.entries
            .iter()
            .map(|e| (e.point.id.as_str(), &e.state))
            .collect()
    }

    #[test]
    fn a_turn_repeats_a_point_by_its_id_and_a_finished_turn_replaces_the_list() {
        let avoided = [String::new(), "past dates; t1 uses next year".to_owned()];
        let mut said = Undecided::default();
        let mut first = point("Meetings in the past");
        first["avoided"] = json!([2, 1, 9]);
        said.read(
            &json!({"undecided": [first, point("Two rooms"), "Only words", 3]}),
            true,
            &avoided,
        );
        let ids = |s: &Undecided| s.points.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&said), ["b1", "b2", "b3"]);
        assert_eq!(said.points[0].avoided, [avoided[1].clone()]);

        // Left out of a reply, or a turn that failed: nothing is retired.
        let kept = said.clone();
        said.read(&json!({}), true, &[]);
        said.read(&json!({"undecided": []}), false, &[]);
        assert_eq!(said, kept);

        // An id alone keeps the words; the same words keep the id; a new point gets a new one.
        said.read(
            &json!({"undecided": [{"id": "b1"}, point("two  rooms."), point("A third"), {"id": "b9"}]}),
            true,
            &[],
        );
        assert_eq!(ids(&said), ["b1", "b2", "b4"]);
        assert_eq!(said.points[0], kept.points[0]);
        said.read(&json!({"undecided": []}), true, &[]);
        assert!(said.is_empty());
        // Facts saved by an earlier version.
        assert!(serde_json::from_str::<Undecided>("{}").unwrap().is_empty());
        assert!(serde_json::from_str::<Ledger>("{}")
            .unwrap()
            .entries
            .is_empty());
    }

    #[test]
    fn only_a_point_whose_readings_differ_in_an_example_is_asked() {
        let mut same_result = point("same result");
        same_result["example"]["other"] = json!("Error 400.");
        let mut no_example = point("no example");
        no_example["example"] = json!(null);
        let mut one_reading = point("one reading");
        one_reading["other"] = json!("");
        let mut l = Ledger::default();
        l.report(
            &report(json!([
                same_result,
                no_example,
                one_reading,
                point("asked")
            ])),
            0,
        );
        assert_eq!(
            states(&l),
            [
                ("p1", &State::Listed),
                ("p2", &State::Listed),
                ("p3", &State::Listed),
                ("p4", &State::Open)
            ]
        );
        // The reviewer can add what was missing.
        let more = json!([{"id": "p2", "example": {"when": "x", "built": "1", "other": "2"}}]);
        l.review("r", &more, 0, &[], &NOTHING, true);
        assert_eq!(l.entries[1].state, State::Open);
        assert_eq!(l.entries[1].point.undecided, "no example");
    }

    #[test]
    fn a_reviewer_names_a_known_point_by_id_or_words_once_and_adds_its_own() {
        let mut l = Ledger::default();
        l.report(&report(json!([point("Meetings in the past")])), 0);
        let said = json!([{"id": "p1"}, point("meetings in the PAST?"), point("Its own")]);
        l.review("r0", &said, 0, &[], &NOTHING, true);
        assert_eq!(states(&l), [("p1", &State::Open), ("p2", &State::Open)]);
        assert_eq!(l.entries[1].from, Source::Reviewer);
        // The same reply is read once, and one that cannot be read adds nothing.
        let once = l.clone();
        l.review("r0", &json!([point("Another")]), 0, &[], &NOTHING, true);
        assert_eq!(l, once);
        for bad in [Value::Null, json!("none"), json!([3, null, {"id": "p7"}])] {
            l.review(&bad.to_string(), &bad, 0, &[], &NOTHING, true);
        }
        assert_eq!(l.entries, once.entries);
    }

    #[test]
    fn a_point_is_dropped_only_on_evidence_tamma_finds() {
        let evidence = Evidence {
            asked: "Issue brief:\nMeetings in the past are\n refused with an error.",
            in_project: &|file, line| file == "src/a.js" && line == 12,
        };
        let judge = |touches: Value, said: Value, drops: bool| {
            let mut p = point("Meetings in the past");
            p["touches"] = touches;
            let mut l = Ledger::default();
            l.report(&report(json!([p])), 0);
            let mut said = said;
            said["id"] = json!("p1");
            l.review("r", &json!([said]), 0, &[], &evidence, drops);
            l.entries.remove(0).state
        };
        let none = json!([]);
        let decided =
            json!({"because": "decided", "quote": "\"meetings in the past are refused\""});
        assert!(matches!(
            judge(none.clone(), decided.clone(), true),
            State::Dropped(Reason::Decided { .. })
        ));
        assert_eq!(
            judge(
                none.clone(),
                json!({"because": "project", "file": "src/a.js", "line": "12"}),
                true
            ),
            State::Dropped(Reason::Project {
                file: "src/a.js".into(),
                line: 12
            })
        );
        let unseen = json!({"because": "unobservable", "touches": [], "why": "only a name"});
        assert!(matches!(
            judge(none.clone(), unseen.clone(), true),
            State::Dropped(Reason::Unobservable { .. })
        ));

        for (touches, said) in [
            (none.clone(), json!({})),
            (none.clone(), json!({"because": "usual"})),
            (none.clone(), json!({"because": "decided"})),
            (
                none.clone(),
                json!({"because": "decided", "quote": "refused"}),
            ),
            (
                none.clone(),
                json!({"because": "decided", "quote": "meetings in the past are saved"}),
            ),
            (
                none.clone(),
                json!({"because": "project", "file": "src/a.js", "line": 13}),
            ),
            (
                none.clone(),
                json!({"because": "project", "file": "src/a.js"}),
            ),
            (
                none.clone(),
                json!({"because": "unobservable", "touches": []}),
            ),
            // Not said to touch nothing, by this reviewer or by the coding run.
            (
                none.clone(),
                json!({"because": "unobservable", "why": "only a name"}),
            ),
            (
                none.clone(),
                json!({"because": "unobservable", "touches": ["money"], "why": "x"}),
            ),
            (json!(["stored_data"]), unseen.clone()),
            // No fix round since.
            (none.clone(), json!({"because": "gone", "why": "removed"})),
        ] {
            assert_eq!(judge(touches, said.clone(), true), State::Open, "{said}");
        }
        // One of several reviewers drops nothing.
        assert_eq!(judge(none, decided, false), State::Open);
    }

    #[test]
    fn a_point_a_fix_took_out_leaves_only_when_both_say_so_and_comes_back_when_it_does() {
        let gone = json!([{"id": "p1", "because": "gone", "why": "the check was removed"}]);
        let mut l = Ledger::default();
        l.report(&report(json!([point("Meetings in the past")])), 0);
        l.report(&report(json!([point("Meetings in the past")])), 1);
        l.review("r1", &gone, 1, &[], &NOTHING, true);
        assert_eq!(l.entries[0].state, State::Open, "still reported");
        l.report(&Undecided::default(), 2);
        assert_eq!(
            l.entries[0].state,
            State::Open,
            "left out alone retires nothing"
        );
        assert!(reviewer_ask(&l, LOCAL_FORM).contains("no longer reports this one"));
        l.review("r2", &gone, 2, &[], &NOTHING, true);
        assert!(matches!(
            l.entries[0].state,
            State::Dropped(Reason::Gone { .. })
        ));
        l.report(&report(json!([point("Meetings in the past")])), 3);
        assert_eq!(l.entries[0].state, State::Open);
    }

    #[test]
    fn answers_settle_points_and_one_left_blank_stays_open() {
        let mut l = Ledger::default();
        l.report(
            &report(json!([point("a"), point("b"), point("c"), point("d")])),
            0,
        );
        let ids = json!(["p1", "p2", "p3", "p4"]);
        let response = json!({"decision": "accept", "answers": [
            {"questionId": "p1", "answer": "keep"}, {"questionId": "p2", "answer": "other"},
            {"questionId": "p3", "answer": " Warn, then save. "}, {"questionId": "p4", "answer": " "},
        ]});
        let told = l.answer(&ids, &response, 2);
        assert_eq!(told.len(), 3);
        assert!(told[0]
            .0
            .starts_with("Behaviour p1: a (built: it is refused; other"));
        assert_eq!(
            told[1].1,
            "Not what was built. Do this instead: it is accepted"
        );
        assert!(told[2].1.ends_with("Warn, then save."));
        assert_eq!(
            l.open().map(|e| e.point.id.as_str()).collect::<Vec<_>>(),
            ["p4"]
        );
        let changed = l.changed(2);
        assert_eq!(changed.len(), 2);
        assert!(l.changed(3).is_empty(), "a change is one fix round");
        // The review that sends it back is read on other devices: ids only.
        let review = change_review(&changed).to_string();
        assert!(
            review.contains("undecided-p2") && !review.contains("accepted"),
            "{review}"
        );
        // Reported again: a point that was answered is not asked again, unless what was kept is
        // no longer what is built.
        l.report(&report(json!([point("a"), point("b")])), 3);
        assert_eq!(l.open().count(), 1);
        let mut other = point("a");
        other["built"] = json!("it is saved with a warning");
        l.report(&report(json!([other])), 4);
        assert_eq!(l.entries[0].state, State::Open);
        // What is kept survives a restart.
        let stored = serde_json::to_value(&l).unwrap();
        assert_eq!(serde_json::from_value::<Ledger>(stored).unwrap(), l);
        // A reply in the person's own words answers every point left on the card.
        let mut all = Ledger::default();
        all.report(&report(json!([point("a"), point("b")])), 0);
        all.answer(
            &ids,
            &json!({"decision": "request_revision", "feedback": "Save them."}),
            0,
        );
        assert_eq!(all.changed(0).len(), 2);
    }

    #[test]
    fn the_words_leave_the_review_and_every_shared_copy_of_the_card() {
        let review = json!({"verdict": "approve", "subject": {}, "undecided": [point("secret")]});
        let mut body = review.clone();
        assert!(take(&mut body).is_some());
        assert_eq!(body, json!({"verdict": "approve", "subject": {}}));
        let mut other = json!({"tasks": [], "undecided": 1});
        assert!(take(&mut other).is_none() && other["undecided"] == 1);

        let mut l = Ledger::default();
        l.report(&report(json!([point("secret")])), 0);
        let mut subject = json!({"kind": GATE, "questions": [l.entries[0].card()]});
        assert_eq!(subject["questions"][0]["example"]["built"], "error 400");
        assert!(check_answer(&subject, "agent:x").is_err());
        assert!(check_answer(&subject, "local-uid:501").is_ok());
        assert!(check_answer(&json!({"kind": "action", GATE: ["p1"]}), "schedule:x").is_err());
        assert!(check_answer(&json!({"kind": "action"}), "schedule:x").is_ok());
        without_words(&mut subject);
        assert_eq!(
            subject["questions"],
            json!([{"questionId": "p1", "impact": "high"}])
        );
    }

    #[test]
    fn a_repaired_reply_without_points_takes_none_back() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE receipts (scope TEXT NOT NULL, command_id TEXT NOT NULL, digest TEXT NOT NULL,
             response TEXT NOT NULL, created_at TEXT NOT NULL, PRIMARY KEY (scope, command_id))",
        )
        .unwrap();
        let first = json!([point("a")]);
        keep_reply(&conn, "run", &first).unwrap();
        keep_reply(&conn, "run", &json!([])).unwrap();
        assert_eq!(
            crate::inputs::kept(&conn, REPLIES, "run").unwrap(),
            Some(first)
        );
        let second = json!([point("b")]);
        keep_reply(&conn, "run", &second).unwrap();
        assert_eq!(
            crate::inputs::kept(&conn, REPLIES, "run").unwrap(),
            Some(second)
        );
    }

    #[test]
    fn a_project_line_is_one_the_change_did_not_write() {
        let dir = tempfile::tempdir().unwrap();
        let git = tamma_git::Git::system().unwrap();
        let run = |args: &[&str]| {
            git.cmd(dir.path())
                .args(args.iter().copied())
                .run()
                .unwrap()
                .text()
                .trim()
                .to_owned()
        };
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "Tamma Test"],
            &["config", "user.email", "tamma-test@example.invalid"],
        ] {
            run(args);
        }
        std::fs::write(dir.path().join("a.js"), "one\n\nthree\n").unwrap();
        run(&["add", "a.js"]);
        run(&["commit", "-qm", "base"]);
        let base = run(&["rev-parse", "HEAD"]);
        std::fs::write(dir.path().join("a.js"), "one\ntwo\nthree\nfour\n").unwrap();
        std::fs::write(dir.path().join("new.js"), "x\n").unwrap();
        let had = |file: &str, line| had_line(&git, dir.path(), &base, file, line);
        assert!(had("a.js", 1) && had("./a.js", 3));
        for (file, line) in [
            ("a.js", 0),
            ("a.js", 2),
            ("a.js", 4),
            ("new.js", 1),
            ("../a.js", 1),
            ("", 1),
        ] {
            assert!(!had(file, line), "{file}:{line}");
        }
    }
}
