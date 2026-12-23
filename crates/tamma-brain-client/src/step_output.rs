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
//! - A hash is the SHA-256 (lowercase hex) of the step's saved output, computed here, never
//!   read from the reply.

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

/// A step's declared `output.report`, by field name (the directive's JSON object keeps no
/// order), and its `result_from`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputContract {
    pub fields: Vec<(String, FieldType)>,
    pub result_from: Option<String>,
}

/// Why a declaration from the directive cannot be used. The step does not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Malformed;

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
        let obj = spec.as_object().ok_or(Malformed)?;
        if obj.len() != 1 {
            return Err(Malformed);
        }
        let (kind, value) = obj.iter().next().ok_or(Malformed)?;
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
    /// A value the app supplies (a `sha256` hash, or a value the executor computed) is missing
    /// or of the wrong type: another turn cannot change that.
    Invalid,
}

impl OutputContract {
    /// The step's report contract. `Ok(None)` when it declares no `output.report` (an
    /// `output` with only `local` caps, or none at all).
    pub fn of(directive: &StepDirective) -> Result<Option<Self>, Malformed> {
        let Some(output) = &directive.output else {
            return Ok(None);
        };
        let output = output.as_object().ok_or(Malformed)?;
        let Some(report) = output.get("report") else {
            return Ok(None);
        };
        let report = report.as_object().ok_or(Malformed)?;
        if report.is_empty() {
            return Err(Malformed);
        }
        let fields = report
            .iter()
            .map(|(name, spec)| {
                if !is_id(name) {
                    return Err(Malformed);
                }
                Ok((name.clone(), FieldType::parse(spec)?))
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
            Some(_) => return Err(Malformed),
        };
        Ok(Some(OutputContract {
            fields,
            result_from,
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

    /// Checks `reply` against the contract. `app` holds the values the executor computed for
    /// declared fields (they are kept, not read from the reply).
    pub fn judge(&self, reply: &str, app: &BTreeMap<String, ReportValue>) -> Judged {
        let mut report = BTreeMap::new();
        for (name, t) in &self.fields {
            if let Some(v) = app.get(name) {
                if !t.fits(v) {
                    return Judged::Invalid;
                }
                report.insert(name.clone(), v.clone());
            }
        }
        let parsed = crate::fill::parse_stage_json(reply);
        let mut problems = Vec::new();
        for (name, t, wanted) in self.reply_fields(|n| app.contains_key(n)) {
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
        if parsed.is_none() && !problems.is_empty() {
            problems.insert(0, "- the reply is not a JSON object".to_owned());
        }
        if problems.is_empty() {
            Judged::Fits(report)
        } else {
            Judged::Repair(problems)
        }
    }

    /// Fills each `sha256` field with `sha256`, the app's own hash of the step's saved output.
    /// `Err` when a field needs it and there is none.
    pub fn fill_hashes(
        &self,
        report: &mut BTreeMap<String, ReportValue>,
        sha256: Option<&str>,
    ) -> Result<(), Malformed> {
        for (name, t) in &self.fields {
            if *t == FieldType::Sha256 && !report.contains_key(name) {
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

/// The note a repair turn's brief gets: what was wrong with the reply.
pub fn repair_note(problems: &[String]) -> String {
    format!(
        "\n\nYour previous reply did not give the values this step must report:\n{}\nDo the \
         step again and reply in the format above.",
        problems.join("\n")
    )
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

    pub fn name(&self) -> &str {
        match self {
            HashRule::Lock(n) | HashRule::Match { name: n, .. } => n,
        }
    }
}

/// The app's own hash of a step's saved output.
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
            "kind": {"enum": ["bug", "feature"]}, "files": {"count": true},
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
        assert_eq!(
            OutputContract::of(&directive(
                Some(json!({"local": {"n": {"max_items": 2}}})),
                None
            )),
            Ok(None)
        );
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
        ] {
            assert_eq!(
                OutputContract::of(&directive(Some(bad.clone()), None)),
                Err(Malformed),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_reply_fits_or_names_each_problem_and_app_values_are_kept() {
        let c = contract(json!({
            "kind": {"enum": ["bug", "feature"]}, "files": {"count": true},
            "risky": {"bool": true}, "digest": {"sha256": true},
        }));
        let none = BTreeMap::new();
        let fits = c.judge(
            "Done.\n```json\n{\"kind\": \"bug\", \"files\": 3, \"risky\": false, \"digest\": \"zz\"}\n```",
            &none,
        );
        let Judged::Fits(report) = fits else {
            panic!("{fits:?}")
        };
        assert_eq!(report.get("kind"), Some(&ReportValue::Text("bug".into())));
        assert_eq!(report.get("files"), Some(&ReportValue::Count(3)));
        assert_eq!(report.get("risky"), Some(&ReportValue::Bool(false)));
        assert!(
            !report.contains_key("digest"),
            "a hash is never read from the reply"
        );

        assert_eq!(
            c.judge(
                &json!({"kind": "chore", "files": 1_000_001, "risky": "yes"}).to_string(),
                &none
            ),
            Judged::Repair(vec![
                "- \"files\" must be a whole number from 0 to 1000000".into(),
                "- \"kind\" must be one of \"bug\", \"feature\"".into(),
                "- \"risky\" must be true or false".into(),
            ])
        );
        assert_eq!(
            c.judge(
                &json!({"kind": "bug", "files": -1, "risky": true}).to_string(),
                &none
            ),
            Judged::Repair(vec![
                "- \"files\" must be a whole number from 0 to 1000000".into()
            ])
        );
        assert_eq!(
            c.judge("no json here", &none),
            Judged::Repair(vec![
                "- the reply is not a JSON object".into(),
                "- \"files\" is missing".into(),
                "- \"kind\" is missing".into(),
                "- \"risky\" is missing".into(),
            ])
        );

        // A value the executor computed is kept, and must fit too.
        let progress = contract(json!({"progress": {"enum": ["approved", "progress", "stuck"]}}));
        let app = BTreeMap::from([("progress".to_owned(), ReportValue::Text("stuck".into()))]);
        assert_eq!(progress.reply_format(&["progress".to_owned()]), None);
        assert!(progress.reply_format(&[]).is_some());
        assert_eq!(progress.judge("anything", &app), Judged::Fits(app.clone()));
        let wrong = BTreeMap::from([("progress".to_owned(), ReportValue::Count(2))]);
        assert_eq!(progress.judge("anything", &wrong), Judged::Invalid);
        let digest = contract(json!({"digest": {"sha256": true}}));
        let sha = BTreeMap::from([("digest".to_owned(), ReportValue::Text(output_hash("x")))]);
        assert_eq!(digest.judge("", &sha), Judged::Fits(sha.clone()));
        let mut kept = sha.clone();
        digest.fill_hashes(&mut kept, None).unwrap();
        assert_eq!(kept, sha, "a hash the executor computed is not replaced");
        let flag = contract(json!({"ok": {"bool": true}}));
        let as_bool = BTreeMap::from([("ok".to_owned(), ReportValue::Bool(true))]);
        assert_eq!(flag.judge("", &as_bool), Judged::Fits(as_bool.clone()));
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
        let Judged::Fits(mut report) = c.judge(r#"{"verdict": "poor"}"#, &BTreeMap::new()) else {
            panic!()
        };
        assert_eq!(c.fill_hashes(&mut report.clone(), None), Err(Malformed));
        let sha = output_hash("saved");
        c.fill_hashes(&mut report, Some(&sha)).unwrap();
        assert_eq!(report.get("digest"), Some(&ReportValue::Text(sha)));
        assert_eq!(c.result(&report).as_deref(), Some("poor"));
        assert_eq!(contract(json!({"a": {"bool": true}})).result(&report), None);
        let counted = OutputContract {
            fields: Vec::new(),
            result_from: Some("n".into()),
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
        assert_eq!(lock.name(), "plan");
        let m = HashRule::of(&directive(
            None,
            Some(json!({"match": "plan", "sha256": sha})),
        ))
        .unwrap()
        .unwrap();
        assert_eq!(m.name(), "plan");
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
}
