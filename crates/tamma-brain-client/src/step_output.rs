//! Engine 8 on the device: what a step reports (`output.report`, `result_from`) and the hash
//! a step locks or matches (`hash`).
//!
//! The contract is the cell's (Tam-ma/tamma `CatalogFlowPolicy.Outputs.cs` and
//! `CatalogFlowPolicy.Hashes.cs`, `flows/brain/README.md` "Values, conditions, locks and open
//! waits"). Everything here is a primitive: the fields, their types and the hash names all
//! come from the directive; this module only reads them, checks a reply against them and says
//! what is wrong.
//!
//! - A report value is read from the step's JSON reply: a top-level field of the JSON object
//!   the reply is, or the first fenced JSON block in it (the same reading as `{stage.field}`
//!   in [`crate::fill`]).
//! - A value is one of: an id from the field's `enum`, a `count` (a whole number from 0 to
//!   [`MAX_COUNT`]), a `bool`, or a `sha256`. A `sha256` field is never read from the reply: a
//!   model never supplies a hash. The driver fills it with the app's own hash of the step's
//!   saved output.
//! - A local value (`output.local`) is read from the same JSON object and kept to its caps. It
//!   stays on this computer: later steps and gates read it from the step's saved output, and no
//!   receipt, event, log or note carries it. A problem line names the field and its cap, never
//!   the value.
//! - A field cannot have a name the saved result has for itself ([`RESERVED_FIELDS`]), be both
//!   reported and local, or be larger than what is kept of a step: such a step does not run.
//! - A hash is of the step's saved output, computed here, never read from the reply. What leaves
//!   this computer is that SHA-256 under a random key of the run ([`output_hash`]): 64 lowercase
//!   hex digits, equal for equal text within the run. The cell only compares them.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::protocol::{is_valid_sha256_hex, ReportValue, StepDirective};

/// The largest `count` the cell takes (`CatalogReport.MaxCount`).
pub const MAX_COUNT: u64 = 1_000_000;

/// The type a declared report field has: exactly one of these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldType {
    Enum(Vec<String>),
    Count,
    Bool,
    Sha256,
}

/// The most repair turns a flow may give a step (`output.repair_turns`): the app's own ceiling.
pub const MAX_REPAIR_TURNS: u8 = 3;
/// The repair turns a step gets when its flow names none.
pub const DEFAULT_REPAIR_TURNS: u8 = 1;

/// The most fields `output.local` declares (the cell's `MaxLocalFields`).
pub const MAX_LOCAL_FIELDS: usize = 16;
/// The largest `max_items` (the cell's `MaxLocalItems`).
pub const MAX_LOCAL_ITEMS: u64 = 100;
/// The largest `max_chars` (the cell's `MaxLocalChars`).
pub const MAX_LOCAL_CHARS: u64 = 10_000;
/// The most bytes of one step's output this app keeps whole: local fields that can only be
/// larger are refused before the step runs. (The daemon's store limit; a test there holds the
/// two together.)
pub const MAX_KEPT_BYTES: usize = 64 * 1024;

/// The names a declared field cannot have: a saved step result has them for itself
/// (`tamma_workflows::step_result`; a test in the daemon holds the two together). A reply's
/// `status` is always the step's own, never a declared field.
pub const RESERVED_FIELDS: [&str; 5] = [
    "status",
    "data",
    "files",
    "full_json_path",
    "data_omitted_inline",
];
/// The one result field of its own a step may also declare, and only in `output.local`: as a
/// text it is the result's own summary, which is never empty.
pub const SUMMARY: &str = "summary";

/// The caps of one `output.local` field. With `max_items` the value is a list of at most that
/// many entries, and `max_chars` then caps each entry; with `max_chars` alone it is one text.
/// Characters are Unicode scalar values. An empty text or list fits: the field is there and
/// says there is nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalCaps {
    pub max_items: Option<usize>,
    pub max_chars: Option<usize>,
}

impl LocalCaps {
    /// `Err` says what is wrong with the caps, for [`Refused`].
    fn parse(spec: &Value) -> Result<Self, &'static str> {
        let spec = spec
            .as_object()
            .filter(|o| !o.is_empty())
            .ok_or("it has no caps")?;
        let mut caps = LocalCaps {
            max_items: None,
            max_chars: None,
        };
        for (name, value) in spec {
            let (cap, most, wrong) = match name.as_str() {
                "max_items" => (
                    &mut caps.max_items,
                    MAX_LOCAL_ITEMS,
                    "its max_items is not a whole number from 1 to 100",
                ),
                "max_chars" => (
                    &mut caps.max_chars,
                    MAX_LOCAL_CHARS,
                    "its max_chars is not a whole number from 1 to 10,000",
                ),
                _ => return Err("it has a cap this app does not know"),
            };
            *cap = Some(
                value
                    .as_u64()
                    .filter(|n| (1..=most).contains(n))
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or(wrong)?,
            );
        }
        Ok(caps)
    }

    fn fits(&self, value: &Value) -> bool {
        let short = |text: &str| self.max_chars.is_none_or(|n| text.chars().count() <= n);
        match self.max_items {
            None => value.as_str().is_some_and(short),
            Some(most) => value.as_array().is_some_and(|items| {
                items.len() <= most
                    && items.iter().all(|item| match item {
                        Value::String(text) => short(text),
                        other => short(&other.to_string()),
                    })
            }),
        }
    }

    /// What the reply must give, for the reply format and a repair turn.
    fn wanted(&self) -> String {
        match (self.max_items, self.max_chars) {
            (None, None) => "a text".to_owned(),
            (None, Some(chars)) => format!("a text of at most {}", many(chars, "character")),
            (Some(items), None) => format!("a list of at most {}", many(items, "item")),
            (Some(items), Some(chars)) => format!(
                "a list of at most {}, each at most {}",
                many(items, "item"),
                many(chars, "character")
            ),
        }
    }

    /// The characters a value at its caps has, as far as they say: each takes at least a byte.
    /// With `max_items` alone nothing caps an entry (10,000 is the most `max_chars` may say, not
    /// a default), so such a list counts for nothing here and only the saved output decides.
    fn at_most(&self) -> usize {
        self.max_items
            .unwrap_or(1)
            .saturating_mul(self.max_chars.unwrap_or(0))
    }
}

fn many(n: usize, one: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {one}s")
    }
}

/// The two `output.local` names that are lists of ids, not a field with caps.
const LOCAL_LISTS: [&str; 2] = ["sections", "documents"];

/// The step's `output.local.sections` or `.documents`, when it declares one. What a reply must
/// do to have them is written nowhere, so this client cannot check them.
pub fn declared_local_list(directive: &StepDirective) -> Option<&'static str> {
    let local = directive.output.as_ref()?.get("local")?;
    LOCAL_LISTS
        .into_iter()
        .find(|name| local.get(name).is_some())
}

/// A step's declared `output.report` and `output.local`, by field name (the directive's JSON
/// object keeps no order), its `result_from`, and how many repair turns its replies get in all
/// (`output.repair_turns`, 0 to [`MAX_REPAIR_TURNS`], [`DEFAULT_REPAIR_TURNS`] when absent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputContract {
    /// The report's fields. Empty when the step declares only `output.local`.
    pub fields: Vec<(String, FieldType)>,
    /// The local fields: checked here, sent nowhere.
    pub local: Vec<(String, LocalCaps)>,
    pub result_from: Option<String>,
    pub repair_turns: u8,
}

/// Why a declaration from the directive cannot be used. The step does not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Malformed;

/// An output declaration that cannot be used, for this computer's log and the person: the reason,
/// and the field (an id from the flow) when one is to blame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub field: Option<String>,
    pub reason: &'static str,
}

impl From<Malformed> for Refused {
    fn from(_: Malformed) -> Self {
        Refused {
            field: None,
            reason: "the output declaration does not read",
        }
    }
}

/// The cell's id shape (`^[a-z][a-z0-9_-]{0,31}$`).
fn is_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

impl FieldType {
    fn parse(spec: &Value) -> Result<Self, Malformed> {
        let mut entries = spec.as_object().ok_or(Malformed)?.iter();
        let (Some((kind, value)), None) = (entries.next(), entries.next()) else {
            return Err(Malformed);
        };
        match (kind.as_str(), value) {
            ("enum", Value::Array(values)) if !values.is_empty() => values
                .iter()
                .map(|v| v.as_str().filter(|s| is_id(s)).map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .map(FieldType::Enum)
                .ok_or(Malformed),
            ("count", Value::Bool(true)) => Ok(FieldType::Count),
            ("bool", Value::Bool(true)) => Ok(FieldType::Bool),
            ("sha256", Value::Bool(true)) => Ok(FieldType::Sha256),
            _ => Err(Malformed),
        }
    }

    /// The value as the receipt carries it, when it has this type.
    fn read(&self, value: &Value) -> Option<ReportValue> {
        match self {
            FieldType::Enum(values) => value
                .as_str()
                .filter(|v| values.iter().any(|e| e == v))
                .map(|v| ReportValue::Text(v.to_owned())),
            FieldType::Count => value
                .as_u64()
                .filter(|n| *n <= MAX_COUNT)
                .map(ReportValue::Count),
            FieldType::Bool => value.as_bool().map(ReportValue::Bool),
            FieldType::Sha256 => value
                .as_str()
                .filter(|s| is_valid_sha256_hex(s))
                .map(|s| ReportValue::Text(s.to_owned())),
        }
    }

    fn fits(&self, value: &ReportValue) -> bool {
        let json = match value {
            ReportValue::Bool(b) => Value::Bool(*b),
            ReportValue::Count(n) => Value::from(*n),
            ReportValue::Text(s) => Value::String(s.clone()),
        };
        self.read(&json).is_some()
    }

    /// What the reply must give, for the reply format and a repair turn. `None` for a
    /// `sha256`: the reply never gives a hash.
    fn wanted(&self) -> Option<String> {
        match self {
            FieldType::Enum(values) => Some(format!(
                "one of {}",
                values
                    .iter()
                    .map(|v| format!("\"{v}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            FieldType::Count => Some(format!("a whole number from 0 to {MAX_COUNT}")),
            FieldType::Bool => Some("true or false".to_owned()),
            FieldType::Sha256 => None,
        }
    }
}

/// What a reply gave for a contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Judged {
    /// Every field the reply supplies fits. `sha256` fields are still to be filled.
    Fits(BTreeMap<String, ReportValue>),
    /// The reply's values do not fit: one line per problem, for a repair turn.
    Repair(Vec<String>),
    /// A value the executor computes is missing or of the wrong type: another turn cannot
    /// change that.
    Invalid,
}

impl OutputContract {
    /// The step's output contract. `Ok(None)` when it declares neither `output.report` nor
    /// `output.local`.
    pub fn of(directive: &StepDirective) -> Result<Option<Self>, Malformed> {
        Self::read(directive).map_err(|_| Malformed)
    }

    /// [`Self::of`], saying what is wrong with a declaration that cannot be used.
    pub fn read(directive: &StepDirective) -> Result<Option<Self>, Refused> {
        let contract = Self::parse(directive)?;
        match contract.as_ref().and_then(Self::refused) {
            Some(refused) => Err(refused),
            None => Ok(contract),
        }
    }

    /// A field that reads but can never work: its name is the saved result's own or is declared
    /// twice, or the local caps together are more than this app keeps of a step.
    fn refused(&self) -> Option<Refused> {
        let because = |field: &str, reason| {
            Some(Refused {
                field: Some(field.to_owned()),
                reason,
            })
        };
        let names = || self.fields.iter().map(|(n, _)| n.as_str());
        let local = || self.local.iter().map(|(n, _)| n.as_str());
        if let Some(name) = names()
            .find(|n| RESERVED_FIELDS.contains(n) || *n == SUMMARY)
            .or_else(|| local().find(|n| RESERVED_FIELDS.contains(n)))
        {
            return because(name, "the name is a step result's own");
        }
        if let Some(name) = names().find(|n| local().any(|l| l == *n)) {
            return because(name, "the name is in both report and local");
        }
        let total = self
            .local
            .iter()
            .fold(0_usize, |sum, (_, caps)| sum.saturating_add(caps.at_most()));
        if total > MAX_KEPT_BYTES {
            let (largest, _) = self.local.iter().max_by_key(|(_, caps)| caps.at_most())?;
            return because(largest, "the local caps are more than is kept of a step");
        }
        None
    }

    fn parse(directive: &StepDirective) -> Result<Option<Self>, Refused> {
        let of = |field: &str, reason| Refused {
            field: Some(field.to_owned()),
            reason,
        };
        let bad_name = Refused {
            field: None,
            reason: "a field has a name that is not allowed",
        };
        let Some(output) = &directive.output else {
            return Ok(None);
        };
        let output = output.as_object().ok_or(Malformed)?;
        if output.get("report").is_none() && output.get("local").is_none() {
            return Ok(None);
        }
        let declared = |key: &str| match output.get(key) {
            None => Ok(None),
            Some(Value::Object(fields)) if !fields.is_empty() => Ok(Some(fields)),
            Some(_) => Err(Malformed),
        };
        let local = declared("local")?
            .into_iter()
            .flatten()
            .map(|(name, spec)| {
                if !is_id(name) {
                    return Err(bad_name.clone());
                }
                let caps = LocalCaps::parse(spec).map_err(|why| of(name, why))?;
                Ok((name.clone(), caps))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if local.len() > MAX_LOCAL_FIELDS {
            return Err(Refused {
                field: None,
                reason: "it has more than 16 local fields",
            });
        }
        let fields = declared("report")?
            .into_iter()
            .flatten()
            .map(|(name, spec)| {
                if !is_id(name) {
                    return Err(bad_name.clone());
                }
                let t = FieldType::parse(spec)
                    .map_err(|_| of(name, "its type is not one this app knows"))?;
                Ok((name.clone(), t))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let result_from = match output.get("result_from") {
            None => None,
            Some(Value::String(from))
                if fields
                    .iter()
                    .any(|(n, t)| n == from && matches!(t, FieldType::Enum(_))) =>
            {
                Some(from.clone())
            }
            Some(_) => return Err(Malformed.into()),
        };
        let repair_turns = match output.get("repair_turns") {
            None => DEFAULT_REPAIR_TURNS,
            Some(n) => n
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .filter(|n| *n <= MAX_REPAIR_TURNS)
                .ok_or(Malformed)?,
        };
        Ok(Some(OutputContract {
            fields,
            local,
            result_from,
            repair_turns,
        }))
    }

    /// The fields the step's reply gives, with what each must be: every field that is not a
    /// `sha256` and that the executor does not compute itself (`computed`).
    fn reply_fields<'a>(
        &'a self,
        computed: impl Fn(&str) -> bool + 'a,
    ) -> impl Iterator<Item = (&'a str, &'a FieldType, String)> + 'a {
        self.fields.iter().filter_map(move |(n, t)| {
            (!computed(n))
                .then(|| t.wanted())
                .flatten()
                .map(|w| (n.as_str(), t, w))
        })
    }

    /// The reply format the step's brief gets, naming each field the reply gives and what it
    /// must be. `computed` names the fields the executor computes itself. `None` when the
    /// reply gives no field.
    pub fn reply_format(&self, computed: &[String]) -> Option<String> {
        let lines: Vec<String> = self
            .reply_fields(|n| computed.iter().any(|c| c == n))
            .map(|(name, _, wanted)| format!("- \"{name}\": {wanted}"))
            .chain(
                self.local
                    .iter()
                    .map(|(name, caps)| format!("- \"{name}\": {}", caps.wanted())),
            )
            .collect();
        (!lines.is_empty()).then(|| {
            format!(
                "\n\nReply format: your reply is one JSON object (alone, or in a ```json block) \
                 whose top-level fields include:\n{}\nIt may hold other fields too. Do not \
                 write any hash: Tamma computes those itself.",
                lines.join("\n")
            )
        })
    }

    /// Whether the step declares only `output.local`: the cell sees no field of it, so a reply
    /// that does not fit must fail the step here.
    pub fn local_only(&self) -> bool {
        self.fields.is_empty()
    }

    /// Every declared field but the `sha256` ones: what the app supplies itself when no reply
    /// gives a value.
    pub fn app_fields(&self) -> Vec<String> {
        self.fields
            .iter()
            .filter(|(_, t)| *t != FieldType::Sha256)
            .map(|(n, _)| n.clone())
            .collect()
    }

    /// The values the executor computed for the declared fields it computes (`computed`),
    /// each checked against its type. `None` when one is missing or does not fit: the app
    /// supplies it, so no reply can.
    pub fn computed_values(
        &self,
        app: &BTreeMap<String, ReportValue>,
        computed: &[String],
    ) -> Option<BTreeMap<String, ReportValue>> {
        self.fields
            .iter()
            .filter(|(name, _)| computed.contains(name))
            .map(|(name, t)| {
                app.get(name)
                    .filter(|v| t.fits(v))
                    .map(|v| (name.clone(), v.clone()))
            })
            .collect()
    }

    /// Checks `reply` against the contract. `computed` names the fields the executor computes
    /// itself: their values come from `app` only (never from the reply, never asked for in a
    /// repair turn), and the reply is [`Judged::Invalid`] when one is missing there.
    pub fn judge(
        &self,
        reply: &str,
        app: &BTreeMap<String, ReportValue>,
        computed: &[String],
    ) -> Judged {
        let Some(mut report) = self.computed_values(app, computed) else {
            return Judged::Invalid;
        };
        let parsed = crate::fill::parse_stage_json(reply);
        let mut problems = Vec::new();
        for (name, t, wanted) in self.reply_fields(|n| computed.iter().any(|c| c == n)) {
            match parsed.as_ref().and_then(|o| o.get(name)) {
                None => problems.push(format!("- \"{name}\" is missing")),
                Some(v) => match t.read(v) {
                    Some(value) => {
                        report.insert(name.to_owned(), value);
                    }
                    None => problems.push(format!("- \"{name}\" must be {wanted}")),
                },
            }
        }
        for (name, caps) in &self.local {
            match parsed.as_ref().and_then(|o| o.get(name)) {
                None => problems.push(format!("- \"{name}\" is missing")),
                Some(Value::String(text)) if name == SUMMARY && text.trim().is_empty() => {
                    problems.push(format!("- \"{name}\" must not be empty"));
                }
                Some(v) if caps.fits(v) => {}
                Some(_) => problems.push(format!("- \"{name}\" must be {}", caps.wanted())),
            }
        }
        if parsed.is_none() && !problems.is_empty() {
            problems.insert(0, "- the reply is not a JSON object".to_owned());
        }
        if problems.is_empty() {
            Judged::Fits(report)
        } else {
            Judged::Repair(problems)
        }
    }

    /// Whether `saved`, the step's output as this app kept it, has every local field within its
    /// caps: what a later step reads, not what the reply said.
    pub fn keeps_local(&self, saved: &str) -> bool {
        self.local.is_empty()
            || crate::fill::parse_stage_json(saved).is_some_and(|kept| {
                self.local
                    .iter()
                    .all(|(name, caps)| kept.get(name).is_some_and(|v| caps.fits(v)))
            })
    }

    /// Whether a field is the app's hash of the step's saved output.
    pub fn needs_hash(&self) -> bool {
        self.fields.iter().any(|(_, t)| *t == FieldType::Sha256)
    }

    /// Sets each `sha256` field to `sha256`, the app's own hash of the step's saved output,
    /// whatever the field held. `Err` when a field needs it and there is none.
    pub fn fill_hashes(
        &self,
        report: &mut BTreeMap<String, ReportValue>,
        sha256: Option<&str>,
    ) -> Result<(), Malformed> {
        for (name, t) in &self.fields {
            if *t == FieldType::Sha256 {
                let sha = sha256.ok_or(Malformed)?;
                report.insert(name.clone(), ReportValue::Text(sha.to_owned()));
            }
        }
        Ok(())
    }

    /// The step's `result` when `result_from` names one of its enums.
    pub fn result(&self, report: &BTreeMap<String, ReportValue>) -> Option<String> {
        match report.get(self.result_from.as_deref()?)? {
            ReportValue::Text(s) => Some(s.clone()),
            _ => None,
        }
    }
}

/// Whether `reply` gives an empty `summary` to a step that declares it as a local field. That
/// is the driver's to correct or refuse, like any other local field that does not fit.
pub fn declared_summary_is_empty(directive: &StepDirective, reply: &str) -> bool {
    let declared = directive
        .output
        .as_ref()
        .and_then(|o| o.get("local"))
        .is_some_and(|local| local.get(SUMMARY).is_some());
    declared
        && crate::fill::parse_stage_json(reply)
            .is_some_and(|r| r[SUMMARY].as_str().is_some_and(|s| s.trim().is_empty()))
}

/// `reply` without the fields its step declares `local`: what may be shown or noted outside the
/// saved output. `None` when the step declares none. Empty when the reply is no JSON object, as
/// then nothing tells the local text apart.
pub fn without_local(directive: &StepDirective, reply: &str) -> Option<String> {
    let local = directive.output.as_ref()?.get("local")?.as_object()?;
    let Some(Value::Object(mut fields)) = crate::fill::parse_stage_json(reply) else {
        return Some(String::new());
    };
    fields.retain(|name, _| !local.contains_key(name));
    Some(Value::Object(fields).to_string())
}

/// The note a repair turn's brief gets: what was wrong with the reply. The turn corrects the
/// reply only; what the step did stays done and is not done again.
pub fn repair_note(problems: &[String]) -> String {
    format!(
        "\n\nYou have already done this step, and its work stands. Do not do any of it again: \
         change nothing and run nothing. Only your reply is corrected now. It did not give the \
         values this step must give:\n{}\nReply once more with the whole reply in the format \
         above, with these values corrected and everything else as it was.",
        problems.join("\n")
    )
}

/// The reply a repair turn corrects, word for word: the turn starts without the earlier one's
/// session.
pub fn previous_reply_note(reply: &str) -> String {
    format!("Your previous reply, word for word:\n{reply}")
}

/// What a step does with one of the flow's hashes (`hash`): exactly one of these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HashRule {
    /// The step's saved output is hashed and the run keeps the hash.
    Lock(String),
    /// The output that locked `name` must still hash to `sha256` (the cell's kept value).
    Match { name: String, sha256: String },
}

impl HashRule {
    /// The step's hash rule. `Ok(None)` when it has none.
    pub fn of(directive: &StepDirective) -> Result<Option<Self>, Malformed> {
        let Some(hash) = &directive.hash else {
            return Ok(None);
        };
        let hash = hash.as_object().ok_or(Malformed)?;
        let name = |k: &str| hash.get(k).and_then(Value::as_str).filter(|n| is_id(n));
        match (hash.get("lock"), hash.get("match")) {
            (Some(_), None) if hash.len() == 1 => name("lock")
                .map(|n| Some(HashRule::Lock(n.to_owned())))
                .ok_or(Malformed),
            (None, Some(_)) => {
                let sha256 = hash
                    .get("sha256")
                    .and_then(Value::as_str)
                    .filter(|s| is_valid_sha256_hex(s))
                    .ok_or(Malformed)?;
                if hash.len() != 2 {
                    return Err(Malformed);
                }
                name("match")
                    .map(|n| {
                        Some(HashRule::Match {
                            name: n.to_owned(),
                            sha256: sha256.to_owned(),
                        })
                    })
                    .ok_or(Malformed)
            }
            _ => Err(Malformed),
        }
    }
}

/// The app's own hash of a step's saved output. It stays on this computer: a short text can be
/// found by trying texts against it. What a receipt carries is
/// [`crate::ExactCallExecutor::sent_hash`] of it.
pub fn output_hash(saved: &str) -> String {
    crate::device::sha256_hex(saved.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn directive(output: Option<Value>, hash: Option<Value>) -> StepDirective {
        let mut d: StepDirective = serde_json::from_value(json!({
            "step_id": "s", "step_seq": 1, "stage_id": "draft", "pack_version": "p",
            "workflow_version": "1", "role": "planner", "compiled_brief": "b",
            "acceptance_checks": [], "max_retries": 0, "directive_hash": "0",
            "expires_at_ms": 0, "watermark_id": "w",
        }))
        .unwrap();
        d.output = output;
        d.hash = hash;
        d
    }

    fn contract(report: Value) -> OutputContract {
        OutputContract::of(&directive(Some(json!({"report": report})), None))
            .unwrap()
            .unwrap()
    }

    #[test]
    fn a_contract_reads_each_declared_type_and_refuses_malformed_declarations() {
        let c = contract(json!({
            "kind": {"enum": ["bug", "feature"]}, "edits": {"count": true},
            "risky": {"bool": true}, "digest": {"sha256": true},
        }));
        assert_eq!(c.fields.len(), 4);
        assert!(c.result_from.is_none());
        let with_from = OutputContract::of(&directive(
            Some(json!({"report": {"kind": {"enum": ["a"]}}, "result_from": "kind"})),
            None,
        ))
        .unwrap()
        .unwrap();
        assert_eq!(with_from.result_from.as_deref(), Some("kind"));

        assert_eq!(OutputContract::of(&directive(None, None)), Ok(None));
        for bad in [
            json!("x"),
            json!({"report": []}),
            json!({"report": {}}),
            json!({"report": {"Bad": {"bool": true}}}),
            json!({"report": {"a": {"bool": true, "count": true}}}),
            json!({"report": {"a": {"count": false}}}),
            json!({"report": {"a": {"enum": []}}}),
            json!({"report": {"a": {"enum": ["Not An Id"]}}}),
            json!({"report": {"a": {"text": true}}}),
            json!({"report": {"a": {"count": true}}, "result_from": "a"}),
            json!({"report": {"a": {"enum": ["x"]}}, "result_from": "b"}),
            json!({"report": {"a": {"enum": ["x"]}}, "result_from": 3}),
            json!({"local": {"a": {"max_chars": 3}}, "result_from": "a"}),
            json!({"local": []}),
            json!({"local": {}}),
            json!({"local": {"Bad": {"max_items": 1}}}),
            json!({"local": {"a": {}}}),
            json!({"local": {"a": 3}}),
            json!({"local": {"a": {"max_items": 0}}}),
            json!({"local": {"a": {"max_items": 101}}}),
            json!({"local": {"a": {"max_chars": 10_001}}}),
            json!({"local": {"a": {"max_chars": 1.5}}}),
            json!({"local": {"a": {"max_chars": 5, "min_chars": 1}}}),
            json!({"local": (0..17).map(|n| (format!("f{n}"), json!({"max_items": 1})))
                .collect::<serde_json::Map<_, _>>()}),
            json!({"local": {"a": {"max_chars": 5}}, "repair_turns": 4}),
            json!({"report": {}, "local": {"a": {"max_chars": 5}}}),
        ] {
            assert_eq!(
                OutputContract::of(&directive(Some(bad.clone()), None)),
                Err(Malformed),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_refused_declaration_names_its_field_and_what_is_wrong() {
        let refused = |output: Value| {
            let why = OutputContract::read(&directive(Some(output), None)).unwrap_err();
            (why.field, why.reason)
        };
        for (caps, reason) in [
            (json!({"max_chars": 0}), "max_chars"),
            (json!({"max_items": 101}), "max_items"),
            (json!({}), "no caps"),
            (json!({"most": 3}), "does not know"),
        ] {
            let (field, why) = refused(json!({"local": {"note": caps}}));
            assert_eq!(field.as_deref(), Some("note"));
            assert!(why.contains(reason), "{why}");
        }
        let (field, _) = refused(json!({"report": {"size": {"text": true}}}));
        assert_eq!(field.as_deref(), Some("size"));
        // A name that is no id is not repeated.
        let (field, _) = refused(json!({"local": {"Not an id": {"max_chars": 3}}}));
        assert_eq!(field, None);
    }

    #[test]
    fn a_reply_without_its_local_fields_has_the_others_only() {
        let d = directive(Some(json!({"local": {"note": {"max_chars": 9}}})), None);
        let reply = "Done.\n```json\n{\"note\": \"secret\", \"tasks\": [\"a\"]}\n```";
        assert_eq!(without_local(&d, reply).unwrap(), r#"{"tasks":["a"]}"#);
        assert_eq!(without_local(&d, "secret, no JSON").unwrap(), "");
        assert_eq!(without_local(&directive(None, None), reply), None);
    }

    #[test]
    fn a_reply_fits_or_names_each_problem_and_app_values_are_kept() {
        let c = contract(json!({
            "kind": {"enum": ["bug", "feature"]}, "edits": {"count": true},
            "risky": {"bool": true}, "digest": {"sha256": true},
        }));
        let none = BTreeMap::new();
        let fits = c.judge(
            "Done.\n```json\n{\"kind\": \"bug\", \"edits\": 3, \"risky\": false, \"digest\": \"zz\"}\n```",
            &none,
            &[],
        );
        let Judged::Fits(report) = fits else {
            panic!("{fits:?}")
        };
        assert_eq!(report.get("kind"), Some(&ReportValue::Text("bug".into())));
        assert_eq!(report.get("edits"), Some(&ReportValue::Count(3)));
        assert_eq!(report.get("risky"), Some(&ReportValue::Bool(false)));
        assert!(
            !report.contains_key("digest"),
            "a hash is never read from the reply"
        );

        assert_eq!(
            c.judge(
                &json!({"kind": "chore", "edits": 1_000_001, "risky": "yes"}).to_string(),
                &none,
                &[]
            ),
            Judged::Repair(vec![
                "- \"edits\" must be a whole number from 0 to 1000000".into(),
                "- \"kind\" must be one of \"bug\", \"feature\"".into(),
                "- \"risky\" must be true or false".into(),
            ])
        );
        assert_eq!(
            c.judge(
                &json!({"kind": "bug", "edits": -1, "risky": true}).to_string(),
                &none,
                &[]
            ),
            Judged::Repair(vec![
                "- \"edits\" must be a whole number from 0 to 1000000".into()
            ])
        );
        assert_eq!(
            c.judge("no json here", &none, &[]),
            Judged::Repair(vec![
                "- the reply is not a JSON object".into(),
                "- \"edits\" is missing".into(),
                "- \"kind\" is missing".into(),
                "- \"risky\" is missing".into(),
            ])
        );

        // A value the executor computed is kept, and must fit too.
        let computed = ["progress".to_owned()];
        let progress = contract(json!({"progress": {"enum": ["approved", "progress", "stuck"]}}));
        let app = BTreeMap::from([("progress".to_owned(), ReportValue::Text("stuck".into()))]);
        assert_eq!(progress.reply_format(&computed), None);
        assert!(progress.reply_format(&[]).is_some());
        assert_eq!(
            progress.judge("anything", &app, &computed),
            Judged::Fits(app.clone())
        );
        let wrong = BTreeMap::from([("progress".to_owned(), ReportValue::Count(2))]);
        assert_eq!(
            progress.judge("anything", &wrong, &computed),
            Judged::Invalid
        );
        // A value the reply gives is read from the reply, whatever the executor put there.
        let flag = contract(json!({"ok": {"bool": true}}));
        let as_bool = BTreeMap::from([("ok".to_owned(), ReportValue::Bool(true))]);
        assert!(matches!(flag.judge("", &as_bool, &[]), Judged::Repair(_)));
        assert_eq!(
            flag.judge(r#"{"ok": false}"#, &as_bool, &[]),
            Judged::Fits(BTreeMap::from([(
                "ok".to_owned(),
                ReportValue::Bool(false)
            )]))
        );
    }

    #[test]
    fn local_values_are_kept_to_their_caps_and_never_reported() {
        let c = OutputContract::of(&directive(
            Some(json!({"local": {
                "for_approval": {"max_chars": 5},
                "questions": {"max_items": 2, "max_chars": 4},
                "follow_up": {"max_items": 1},
            }})),
            None,
        ))
        .unwrap()
        .unwrap();
        assert!(c.local_only());
        assert_eq!(c.repair_turns, DEFAULT_REPAIR_TURNS);
        let format = c.reply_format(&[]).unwrap();
        for line in [
            "- \"for_approval\": a text of at most 5 characters",
            "- \"questions\": a list of at most 2 items, each at most 4 characters",
            "- \"follow_up\": a list of at most 1 item",
        ] {
            assert!(format.contains(line), "{line}");
        }
        let judge = |reply: Value| c.judge(&reply.to_string(), &BTreeMap::new(), &[]);
        let fits = Judged::Fits(BTreeMap::new());
        // Five characters, more than five bytes.
        assert_eq!(
            judge(
                json!({"for_approval": "ééééé", "questions": ["four", "four"],
                         "follow_up": [{"question": "any shape and length"}]})
            ),
            fits
        );
        // Nothing to say is said with an empty text or list.
        assert_eq!(
            judge(json!({"for_approval": "", "questions": [], "follow_up": []})),
            fits
        );
        // Each problem names its field and cap, never the value.
        assert_eq!(
            judge(json!({"for_approval": "CANARY", "questions": ["CANARY"], "follow_up": "x"})),
            Judged::Repair(vec![
                "- \"follow_up\" must be a list of at most 1 item".into(),
                "- \"for_approval\" must be a text of at most 5 characters".into(),
                "- \"questions\" must be a list of at most 2 items, each at most 4 characters"
                    .into(),
            ])
        );
        assert_eq!(
            judge(json!({"for_approval": null, "questions": ["a", "b", "c"]})),
            Judged::Repair(vec![
                "- \"follow_up\" is missing".into(),
                "- \"for_approval\" must be a text of at most 5 characters".into(),
                "- \"questions\" must be a list of at most 2 items, each at most 4 characters"
                    .into(),
            ])
        );
    }

    #[test]
    fn a_local_field_next_to_a_report_is_judged_with_it_and_left_out_of_it() {
        let c = OutputContract::of(&directive(
            Some(json!({"report": {"kind": {"enum": ["bug"]}},
                        "local": {"for_approval": {"max_chars": 5}}})),
            None,
        ))
        .unwrap()
        .unwrap();
        assert!(!c.local_only());
        assert_eq!(
            c.judge(
                r#"{"kind": "bug", "for_approval": "short"}"#,
                &BTreeMap::new(),
                &[]
            ),
            Judged::Fits(BTreeMap::from([(
                "kind".to_owned(),
                ReportValue::Text("bug".into())
            )]))
        );
        assert_eq!(
            c.judge(r#"{"kind": "bug"}"#, &BTreeMap::new(), &[]),
            Judged::Repair(vec!["- \"for_approval\" is missing".into()])
        );
    }

    #[test]
    fn a_computed_value_the_executor_did_not_supply_is_invalid_and_never_read_from_the_reply() {
        let computed = ["progress".to_owned()];
        let c = contract(json!({
            "progress": {"enum": ["approved", "progress", "stuck"]}, "edits": {"count": true},
        }));
        let reply = json!({"progress": "approved", "edits": 2}).to_string();
        assert_eq!(
            c.judge(&reply, &BTreeMap::new(), &computed),
            Judged::Invalid
        );
        assert_eq!(c.computed_values(&BTreeMap::new(), &computed), None);
        // With it supplied, the reply still cannot change it, and only the other field is
        // asked for.
        let app = BTreeMap::from([("progress".to_owned(), ReportValue::Text("stuck".into()))]);
        let Judged::Fits(report) = c.judge(&reply, &app, &computed) else {
            panic!("fits")
        };
        assert_eq!(
            report.get("progress"),
            Some(&ReportValue::Text("stuck".into()))
        );
        assert_eq!(
            c.judge("{}", &app, &computed),
            Judged::Repair(vec!["- \"edits\" is missing".into()])
        );
    }

    #[test]
    fn repair_turns_come_from_the_flow_within_the_apps_ceiling() {
        let report = json!({"a": {"bool": true}});
        let of = |output: Value| OutputContract::of(&directive(Some(output), None));
        assert_eq!(
            of(json!({"report": report})).unwrap().unwrap().repair_turns,
            DEFAULT_REPAIR_TURNS
        );
        for n in 0..=MAX_REPAIR_TURNS {
            assert_eq!(
                of(json!({"report": report, "repair_turns": n}))
                    .unwrap()
                    .unwrap()
                    .repair_turns,
                n
            );
        }
        for bad in [
            json!(MAX_REPAIR_TURNS + 1),
            json!(256),
            json!(-1),
            json!(1.5),
            json!("1"),
        ] {
            assert_eq!(
                of(json!({"report": report, "repair_turns": bad})),
                Err(Malformed),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_reply_format_names_only_what_the_reply_gives() {
        let c = contract(json!({"kind": {"enum": ["bug"]}, "digest": {"sha256": true}}));
        let text = c.reply_format(&[]).unwrap();
        assert!(text.contains("- \"kind\": one of \"bug\""));
        assert!(!text.contains("digest"));
        let hashes_only = contract(json!({"digest": {"sha256": true}}));
        assert_eq!(hashes_only.reply_format(&[]), None);
        assert!(repair_note(&["- \"kind\" is missing".into()]).contains("\"kind\" is missing"));
    }

    #[test]
    fn sha256_fields_take_the_apps_hash_and_result_from_reads_its_enum() {
        let c = OutputContract::of(&directive(
            Some(json!({"report": {"verdict": {"enum": ["good", "poor"]},
                                   "digest": {"sha256": true}}, "result_from": "verdict"})),
            None,
        ))
        .unwrap()
        .unwrap();
        let Judged::Fits(mut report) = c.judge(r#"{"verdict": "poor"}"#, &BTreeMap::new(), &[])
        else {
            panic!()
        };
        assert_eq!(c.fill_hashes(&mut report.clone(), None), Err(Malformed));
        // Whatever a `sha256` field held, it becomes the app's hash.
        report.insert("digest".into(), ReportValue::Text("b".repeat(64)));
        let sha = output_hash("saved");
        c.fill_hashes(&mut report, Some(&sha)).unwrap();
        assert_eq!(report.get("digest"), Some(&ReportValue::Text(sha)));
        assert_eq!(c.result(&report).as_deref(), Some("poor"));
        assert_eq!(contract(json!({"a": {"bool": true}})).result(&report), None);
        let counted = OutputContract {
            fields: Vec::new(),
            local: Vec::new(),
            result_from: Some("n".into()),
            repair_turns: DEFAULT_REPAIR_TURNS,
        };
        assert_eq!(
            counted.result(&BTreeMap::from([("n".to_owned(), ReportValue::Count(1))])),
            None
        );
    }

    #[test]
    fn a_hash_rule_is_a_lock_or_a_match_with_the_kept_hash() {
        let sha = "a".repeat(64);
        assert_eq!(HashRule::of(&directive(None, None)), Ok(None));
        let lock = HashRule::of(&directive(None, Some(json!({"lock": "plan"}))))
            .unwrap()
            .unwrap();
        assert_eq!(lock, HashRule::Lock("plan".into()));
        let m = HashRule::of(&directive(
            None,
            Some(json!({"match": "plan", "sha256": sha})),
        ))
        .unwrap()
        .unwrap();
        assert_eq!(
            m,
            HashRule::Match {
                name: "plan".into(),
                sha256: sha.clone()
            }
        );
        for bad in [
            json!("plan"),
            json!({}),
            json!({"lock": "plan", "match": "plan"}),
            json!({"lock": "Plan"}),
            json!({"lock": 1}),
            json!({"lock": "plan", "sha256": sha}),
            json!({"match": "plan"}),
            json!({"match": "plan", "sha256": "ABC"}),
            json!({"match": "plan", "sha256": sha, "extra": 1}),
            json!({"match": "Bad", "sha256": sha}),
        ] {
            assert_eq!(
                HashRule::of(&directive(None, Some(bad.clone()))),
                Err(Malformed),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_field_that_can_never_work_is_refused_by_name() {
        let refused = |output: Value| {
            OutputContract::read(&directive(Some(output), None))
                .unwrap_err()
                .field
        };
        for name in RESERVED_FIELDS {
            let local = json!({"local": {name: {"max_chars": 5}}});
            assert_eq!(refused(local).as_deref(), Some(name));
            let report = json!({"report": {name: {"enum": ["done", "failed"]}}});
            assert_eq!(refused(report).as_deref(), Some(name));
        }
        // `summary` is a text of the result's own: local, never an id in a report.
        let report = json!({"report": {"summary": {"enum": ["good"]}}});
        assert_eq!(refused(report).as_deref(), Some("summary"));
        for caps in [json!({"max_chars": 500}), json!({"max_items": 5})] {
            let local = directive(Some(json!({"local": {"summary": caps}})), None);
            assert!(OutputContract::of(&local).unwrap().is_some());
        }
        // One name, one meaning.
        let both = json!({"report": {"plan": {"bool": true}}, "local": {"plan": {"max_chars": 5}}});
        assert_eq!(refused(both).as_deref(), Some("plan"));
        // Seven full fields would never be kept whole; six could.
        let full = |n: usize| {
            let mut local = serde_json::Map::new();
            local.insert("list".into(), json!({"max_items": 2, "max_chars": 10_000}));
            for i in 2..n {
                local.insert(format!("f{i}"), json!({"max_chars": 10_000}));
            }
            json!({"local": local})
        };
        assert_eq!(refused(full(7)).as_deref(), Some("list"));
        assert!(OutputContract::of(&directive(Some(full(6)), None)).is_ok());
    }

    #[test]
    fn an_empty_summary_does_not_fit_and_other_local_fields_may_be_empty() {
        let d = directive(
            Some(json!({"local": {"summary": {"max_chars": 9}, "notes": {"max_chars": 9}}})),
            None,
        );
        let c = OutputContract::of(&d).unwrap().unwrap();
        let empty = json!({"status": "done", "summary": " ", "notes": ""}).to_string();
        assert_eq!(
            c.judge(&empty, &BTreeMap::new(), &[]),
            Judged::Repair(vec!["- \"summary\" must not be empty".to_owned()])
        );
        assert!(declared_summary_is_empty(&d, &empty));
        assert!(!declared_summary_is_empty(&directive(None, None), &empty));
        let ok = json!({"summary": "s", "notes": ""}).to_string();
        assert!(matches!(
            c.judge(&ok, &BTreeMap::new(), &[]),
            Judged::Fits(_)
        ));
        assert!(!declared_summary_is_empty(&d, &ok));
    }

    #[test]
    fn a_cap_of_one_reads_as_one() {
        let caps = |items, chars| LocalCaps {
            max_items: items,
            max_chars: chars,
        };
        assert_eq!(caps(Some(1), None).wanted(), "a list of at most 1 item");
        assert_eq!(
            caps(Some(2), Some(1)).wanted(),
            "a list of at most 2 items, each at most 1 character"
        );
    }
}
