//! The structural ("shape") validation layer.
//!
//! A tiny declarative schema language that reproduces the subset of zod used by
//! `@tamma/document-contracts` and reports the same stable codes at the same JSON Pointers:
//!
//! | Failure | Code |
//! |---|---|
//! | wrong JSON type, missing required string/number/array/object, fractional `int` | `SHAPE.INVALID_TYPE` |
//! | value outside an enum, wrong literal (also when missing) | `SHAPE.INVALID_VALUE` |
//! | regex / timestamp format | `SHAPE.INVALID_FORMAT` |
//! | no union option matches (also when missing) | `SHAPE.INVALID_UNION` |
//! | unknown key on a closed object (pointer = the object) | `SHAPE.UNRECOGNIZED_KEYS` |
//! | below / above a length or numeric bound | `SHAPE.TOO_SMALL` / `SHAPE.TOO_BIG` |
//!
//! String lengths count UTF-16 code units, exactly like JavaScript `String.length`.

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One validation failure with a stable code and RFC 6901 JSON Pointer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Violation {
    pub code: String,
    pub pointer: String,
    pub message: String,
    pub repairable: bool,
}

impl Violation {
    pub fn new(code: &str, pointer: String, message: impl Into<String>, repairable: bool) -> Self {
        Violation {
            code: code.to_owned(),
            pointer,
            message: message.into(),
            repairable,
        }
    }
}

/// Deterministic ordering: pointer, then code, then message (same as the TS package).
pub fn sort_violations(v: &mut [Violation]) {
    v.sort_by(|a, b| {
        a.pointer
            .cmp(&b.pointer)
            .then_with(|| a.code.cmp(&b.code))
            .then_with(|| a.message.cmp(&b.message))
    });
}

/// RFC 6901 pointer builder.
#[derive(Debug, Clone, Default)]
pub struct Pointer(Vec<String>);

impl Pointer {
    pub fn root() -> Self {
        Pointer(Vec::new())
    }

    pub fn key(&self, k: &str) -> Pointer {
        let mut p = self.clone();
        p.0.push(k.replace('~', "~0").replace('/', "~1"));
        p
    }

    pub fn idx(&self, i: usize) -> Pointer {
        let mut p = self.clone();
        p.0.push(i.to_string());
        p
    }

    pub fn render(&self) -> String {
        self.0.iter().map(|s| format!("/{s}")).collect()
    }
}

/// Formats beyond plain regex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// RFC 3339 UTC timestamp with a `Z` suffix (zod `z.iso.datetime()`).
    UtcTimestamp,
}

/// A literal value.
#[derive(Debug, Clone, PartialEq)]
pub enum Lit {
    Int(i64),
    Str(&'static str),
    Bool(bool),
}

impl Lit {
    /// The literal as JSON text (`true`, `3`, `"x"`).
    pub fn json(&self) -> String {
        match self {
            Lit::Int(i) => i.to_string(),
            Lit::Str(s) => format!("{s:?}"),
            Lit::Bool(b) => b.to_string(),
        }
    }

    fn matches(&self, v: &Value) -> bool {
        match (self, v) {
            (Lit::Int(i), Value::Number(n)) => n.as_f64() == Some(*i as f64),
            (Lit::Str(s), Value::String(x)) => s == x,
            (Lit::Bool(b), Value::Bool(x)) => b == x,
            _ => false,
        }
    }
}

/// A numeric bound: `(value, inclusive)`.
pub type Bound = (f64, bool);

/// A schema node.
#[derive(Debug, Clone)]
pub enum Shape {
    Str {
        min: usize,
        max: usize,
        pattern: Option<&'static Regex>,
        format: Option<Format>,
    },
    Num {
        min: Option<Bound>,
        max: Option<Bound>,
        int: bool,
    },
    Bool,
    Enum(&'static [&'static str]),
    Lit(Lit),
    Arr {
        item: Box<Shape>,
        min: usize,
        max: usize,
    },
    Obj(Vec<Field>),
    Union(Vec<Shape>),
}

/// An object member.
#[derive(Debug, Clone)]
pub struct Field {
    pub name: &'static str,
    pub shape: Shape,
    pub required: bool,
}

/// Required member.
pub fn req(name: &'static str, shape: Shape) -> Field {
    Field {
        name,
        shape,
        required: true,
    }
}

/// Optional member (absent is fine; `null` is a type error, as in zod).
pub fn opt(name: &'static str, shape: Shape) -> Field {
    Field {
        name,
        shape,
        required: false,
    }
}

pub fn text(max: usize) -> Shape {
    Shape::Str {
        min: 1,
        max,
        pattern: None,
        format: None,
    }
}

pub fn string(min: usize, max: usize) -> Shape {
    Shape::Str {
        min,
        max,
        pattern: None,
        format: None,
    }
}

pub fn pattern(re: &'static Regex) -> Shape {
    Shape::Str {
        min: 0,
        max: usize::MAX,
        pattern: Some(re),
        format: None,
    }
}

pub fn bounded_pattern(re: &'static Regex, min: usize, max: usize) -> Shape {
    Shape::Str {
        min,
        max,
        pattern: Some(re),
        format: None,
    }
}

pub fn timestamp() -> Shape {
    Shape::Str {
        min: 0,
        max: usize::MAX,
        pattern: None,
        format: Some(Format::UtcTimestamp),
    }
}

pub fn number(min: Option<Bound>, max: Option<Bound>) -> Shape {
    Shape::Num {
        min,
        max,
        int: false,
    }
}

pub fn int(min: Option<i64>, max: Option<i64>) -> Shape {
    Shape::Num {
        min: min.map(|m| (m as f64, true)),
        max: max.map(|m| (m as f64, true)),
        int: true,
    }
}

pub fn arr(item: Shape, min: usize, max: usize) -> Shape {
    Shape::Arr {
        item: Box::new(item),
        min,
        max,
    }
}

pub fn obj(fields: Vec<Field>) -> Shape {
    Shape::Obj(fields)
}

/// Short JSON type name for a received value.
fn value_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Concise human/LLM-readable summary of what `shape` expects (used in missing-field
/// violations and repair hints).
pub fn expected_summary(shape: &Shape) -> String {
    match shape {
        Shape::Str {
            min,
            max,
            pattern,
            format,
        } => {
            if format.is_some() {
                "RFC 3339 UTC timestamp string ending in Z".into()
            } else if let Some(re) = pattern {
                if *max == usize::MAX {
                    format!("string matching /{}/", re.as_str())
                } else {
                    format!("string (len {min}..={max}) matching /{}/", re.as_str())
                }
            } else if *max == usize::MAX {
                format!("string (len >= {min})")
            } else {
                format!("string (len {min}..={max} characters)")
            }
        }
        Shape::Num { min, max, int } => {
            let kind = if *int { "integer" } else { "number" };
            let lo = min.map(|(m, inc)| format!("{} {m}", if inc { ">=" } else { ">" }));
            let hi = max.map(|(m, inc)| format!("{} {m}", if inc { "<=" } else { "<" }));
            match (lo, hi) {
                (Some(l), Some(h)) => format!("{kind} ({l} and {h})"),
                (Some(l), None) => format!("{kind} ({l})"),
                (None, Some(h)) => format!("{kind} ({h})"),
                (None, None) => kind.into(),
            }
        }
        Shape::Bool => "boolean".into(),
        Shape::Enum(opts) => format!("one of {}", opts.join(" | ")),
        Shape::Lit(lit) => format!("literal {}", lit.json()),
        Shape::Arr { item, min, max } => {
            format!("array ({min}..={max} items) of {}", expected_summary(item))
        }
        Shape::Obj(fields) => {
            let keys: Vec<String> = fields
                .iter()
                .map(|f| {
                    if f.required {
                        f.name.to_owned()
                    } else {
                        format!("{}?", f.name)
                    }
                })
                .collect();
            format!("object with allowed keys: {}", keys.join(", "))
        }
        Shape::Union(opts) => {
            let forms: Vec<String> = opts.iter().map(form).collect();
            format!("one of {}", forms.join(" or "))
        }
    }
}

/// Resolves an RFC 6901 JSON Pointer against `root`, traversing array indices and object fields.
pub fn shape_at<'a>(root: &'a Shape, pointer: &str) -> Option<&'a Shape> {
    if pointer.is_empty() {
        return Some(root);
    }
    let rest = pointer.strip_prefix('/')?;
    let mut cur = root;
    for raw_seg in rest.split('/') {
        let seg = raw_seg.replace("~1", "/").replace("~0", "~");
        match cur {
            Shape::Obj(fields) => {
                cur = &fields.iter().find(|f| f.name == seg)?.shape;
            }
            Shape::Arr { item, .. } => {
                seg.parse::<usize>().ok()?;
                cur = item;
            }
            _ => return None,
        }
    }
    Some(cur)
}

/// Validates `value` against `shape`, appending violations.
pub fn check(shape: &Shape, value: Option<&Value>, ptr: &Pointer, out: &mut Vec<Violation>) {
    let at = || ptr.render();
    let Some(value) = value else {
        let code = match shape {
            Shape::Enum(_) | Shape::Lit(_) => "SHAPE.INVALID_VALUE",
            Shape::Union(_) => "SHAPE.INVALID_UNION",
            _ => "SHAPE.INVALID_TYPE",
        };
        out.push(Violation::new(
            code,
            at(),
            format!(
                "missing required field (expected {})",
                expected_summary(shape)
            ),
            true,
        ));
        return;
    };
    match shape {
        Shape::Str {
            min,
            max,
            pattern,
            format,
        } => {
            let Value::String(s) = value else {
                out.push(Violation::new(
                    "SHAPE.INVALID_TYPE",
                    at(),
                    format!("expected string (got {})", value_kind(value)),
                    true,
                ));
                return;
            };
            let len = s.encode_utf16().count();
            if len < *min {
                out.push(Violation::new(
                    "SHAPE.TOO_SMALL",
                    at(),
                    format!("expected at least {min} characters (got {len})"),
                    true,
                ));
            }
            if len > *max {
                out.push(Violation::new(
                    "SHAPE.TOO_BIG",
                    at(),
                    format!("expected at most {max} characters (got {len})"),
                    true,
                ));
            }
            if let Some(re) = pattern {
                if !re.is_match(s) {
                    out.push(Violation::new(
                        "SHAPE.INVALID_FORMAT",
                        at(),
                        format!("does not match the required format /{}/", re.as_str()),
                        true,
                    ));
                }
            }
            if let Some(Format::UtcTimestamp) = format {
                if !is_utc_timestamp(s) {
                    out.push(Violation::new(
                        "SHAPE.INVALID_FORMAT",
                        at(),
                        "expected an RFC 3339 UTC timestamp ending in Z",
                        true,
                    ));
                }
            }
        }
        Shape::Num { min, max, int } => {
            let Some(n) = value.as_f64().filter(|_| value.is_number()) else {
                out.push(Violation::new(
                    "SHAPE.INVALID_TYPE",
                    at(),
                    format!(
                        "expected {} (got {})",
                        if *int { "integer" } else { "number" },
                        value_kind(value)
                    ),
                    true,
                ));
                return;
            };
            if *int && n.fract() != 0.0 {
                out.push(Violation::new(
                    "SHAPE.INVALID_TYPE",
                    at(),
                    format!("expected integer (got {n})"),
                    true,
                ));
            }
            if let Some((m, inclusive)) = min {
                if (*inclusive && n < *m) || (!*inclusive && n <= *m) {
                    out.push(Violation::new(
                        "SHAPE.TOO_SMALL",
                        at(),
                        format!(
                            "expected a number {} {m} (got {n})",
                            if *inclusive { ">=" } else { ">" }
                        ),
                        true,
                    ));
                }
            }
            if let Some((m, inclusive)) = max {
                if (*inclusive && n > *m) || (!*inclusive && n >= *m) {
                    out.push(Violation::new(
                        "SHAPE.TOO_BIG",
                        at(),
                        format!(
                            "expected a number {} {m} (got {n})",
                            if *inclusive { "<=" } else { "<" }
                        ),
                        true,
                    ));
                }
            }
        }
        Shape::Bool => {
            if !value.is_boolean() {
                out.push(Violation::new(
                    "SHAPE.INVALID_TYPE",
                    at(),
                    format!("expected boolean (got {})", value_kind(value)),
                    true,
                ));
            }
        }
        Shape::Enum(options) => {
            let ok = value.as_str().is_some_and(|s| options.contains(&s));
            if !ok {
                out.push(Violation::new(
                    "SHAPE.INVALID_VALUE",
                    at(),
                    format!("expected one of {}", options.join("|")),
                    true,
                ));
            }
        }
        Shape::Lit(lit) => {
            if !lit.matches(value) {
                out.push(Violation::new(
                    "SHAPE.INVALID_VALUE",
                    at(),
                    format!("expected literal {lit:?}"),
                    true,
                ));
            }
        }
        Shape::Arr { item, min, max } => {
            let Value::Array(items) = value else {
                out.push(Violation::new(
                    "SHAPE.INVALID_TYPE",
                    at(),
                    format!("expected array (got {})", value_kind(value)),
                    true,
                ));
                return;
            };
            for (i, v) in items.iter().enumerate() {
                check(item, Some(v), &ptr.idx(i), out);
            }
            if items.len() < *min {
                out.push(Violation::new(
                    "SHAPE.TOO_SMALL",
                    at(),
                    format!("expected at least {min} items (got {})", items.len()),
                    true,
                ));
            }
            if items.len() > *max {
                out.push(Violation::new(
                    "SHAPE.TOO_BIG",
                    at(),
                    format!("expected at most {max} items (got {})", items.len()),
                    true,
                ));
            }
        }
        Shape::Obj(fields) => {
            let Value::Object(map) = value else {
                out.push(Violation::new(
                    "SHAPE.INVALID_TYPE",
                    at(),
                    format!("expected object (got {})", value_kind(value)),
                    true,
                ));
                return;
            };
            for f in fields {
                match map.get(f.name) {
                    None if !f.required => {}
                    v => check(&f.shape, v, &ptr.key(f.name), out),
                }
            }
            let mut unknown: Vec<&str> = map
                .keys()
                .filter(|k| !fields.iter().any(|f| f.name == k.as_str()))
                .map(String::as_str)
                .collect();
            if !unknown.is_empty() {
                unknown.sort_unstable();
                let allowed: Vec<&str> = fields.iter().map(|f| f.name).collect();
                out.push(Violation::new(
                    "SHAPE.UNRECOGNIZED_KEYS",
                    at(),
                    format!(
                        "unrecognized keys: {} (allowed keys: {})",
                        unknown.join(", "),
                        allowed.join(", ")
                    ),
                    true,
                ));
            }
        }
        Shape::Union(options) => {
            let tried: Vec<(&Shape, Vec<Violation>)> = options
                .iter()
                .map(|o| {
                    let mut scratch = Vec::new();
                    check(o, Some(value), ptr, &mut scratch);
                    (o, scratch)
                })
                .collect();
            if !tried.iter().any(|(_, scratch)| scratch.is_empty()) {
                let forms: Vec<String> = options.iter().map(form).collect();
                let here = at();
                let got = match value {
                    Value::Object(m) if m.is_empty() => "it has no members".to_owned(),
                    Value::Object(m) => {
                        let keys: Vec<&str> = m.keys().map(String::as_str).collect();
                        // An object with exactly one form's members fails inside that form:
                        // say what is wrong there, not only which forms exist.
                        let inside = tried.iter().find_map(|(o, scratch)| match o {
                            Shape::Obj(fields)
                                if fields.iter().all(|f| !f.required || m.contains_key(f.name))
                                    && m.keys()
                                        .all(|k| fields.iter().any(|f| f.name == k.as_str())) =>
                            {
                                let wrong: Vec<String> = scratch
                                    .iter()
                                    .map(|v| {
                                        let member =
                                            v.pointer.strip_prefix(&here).unwrap_or(&v.pointer);
                                        format!(
                                            "{} is wrong ({})",
                                            member.trim_start_matches('/'),
                                            v.message
                                        )
                                    })
                                    .collect();
                                Some((form(o), wrong.join("; ")))
                            }
                            _ => None,
                        });
                        match inside {
                            Some((shape, wrong)) => {
                                format!("it has the members of {shape}, but {wrong}")
                            }
                            None => format!("it has {}", keys.join(", ")),
                        }
                    }
                    Value::Array(_) => "it is an array".to_owned(),
                    Value::String(_) => "it is a string".to_owned(),
                    Value::Number(_) => "it is a number".to_owned(),
                    Value::Bool(_) => "it is a boolean".to_owned(),
                    Value::Null => "it is null".to_owned(),
                };
                out.push(Violation::new(
                    "SHAPE.INVALID_UNION",
                    at(),
                    format!(
                        "matches none of the forms allowed here: {}; {got}",
                        forms.join(" or ")
                    ),
                    true,
                ));
            }
        }
    }
}

/// One union option as a repair message names it: an object by its members (`?` when
/// optional, a literal member with its value), a string as one. A union holds no other kind
/// (`documents::tests::form_has_no_arm_for_a_kind_no_union_holds`).
fn form(s: &Shape) -> String {
    match s {
        Shape::Obj(fields) => {
            let members: Vec<String> = fields
                .iter()
                .map(|f| match &f.shape {
                    Shape::Lit(l) => format!("\"{}\": {}", f.name, l.json()),
                    _ => format!("\"{}\"{}", f.name, if f.required { "" } else { "?" }),
                })
                .collect();
            format!("{{{}}}", members.join(", "))
        }
        _ => "a string".into(),
    }
}

/// `YYYY-MM-DDTHH:MM[:SS[.fff…]]Z` that is also a real calendar instant.
pub fn is_utc_timestamp(s: &str) -> bool {
    use std::sync::LazyLock;
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\d{4}-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01])T([01]\d|2[0-3]):[0-5]\d(:[0-5]\d(\.\d+)?)?Z$")
            .expect("constant timestamp regex compiles")
    });
    if !RE.is_match(s) {
        return false;
    }
    let normalized = if s.len() == 17 {
        format!("{}:00Z", &s[..16])
    } else {
        s.to_owned()
    };
    time::OffsetDateTime::parse(&normalized, &time::format_description::well_known::Rfc3339).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(shape: &Shape, v: Value) -> Vec<(String, String)> {
        let mut out = Vec::new();
        check(shape, Some(&v), &Pointer::root(), &mut out);
        sort_violations(&mut out);
        out.into_iter().map(|v| (v.code, v.pointer)).collect()
    }

    #[test]
    fn codes_match_zod() {
        let s = obj(vec![
            req("a", text(3)),
            req("n", int(Some(1), Some(5))),
            opt("e", Shape::Enum(&["x", "y"])),
            req("l", arr(text(10), 1, 2)),
        ]);
        assert_eq!(
            run(&s, json!({"a": "", "n": 1.5, "e": "z", "l": [], "zz": 1})),
            vec![
                ("SHAPE.UNRECOGNIZED_KEYS".to_owned(), String::new()),
                ("SHAPE.TOO_SMALL".to_owned(), "/a".to_owned()),
                ("SHAPE.INVALID_VALUE".to_owned(), "/e".to_owned()),
                ("SHAPE.TOO_SMALL".to_owned(), "/l".to_owned()),
                ("SHAPE.INVALID_TYPE".to_owned(), "/n".to_owned()),
            ]
        );
        assert_eq!(
            run(&s, json!({"n": 9, "l": ["a", "b", "c"]})),
            vec![
                ("SHAPE.INVALID_TYPE".to_owned(), "/a".to_owned()),
                ("SHAPE.TOO_BIG".to_owned(), "/l".to_owned()),
                ("SHAPE.TOO_BIG".to_owned(), "/n".to_owned()),
            ]
        );
    }

    fn messages(shape: &Shape, v: Value) -> Vec<(String, String)> {
        let mut out = Vec::new();
        check(shape, Some(&v), &Pointer::root(), &mut out);
        out.into_iter().map(|v| (v.code, v.message)).collect()
    }

    /// A repair turn is told how long the value was, not only the bound (Tabby v0.1.48: a
    /// 2107-character testIntent against 2000), for strings and lists, too big or too small.
    #[test]
    fn size_violations_say_the_actual_length() {
        let string = Shape::Str {
            min: 3,
            max: 5,
            pattern: None,
            format: None,
        };
        assert_eq!(
            messages(&string, json!("abcdefg")),
            vec![(
                "SHAPE.TOO_BIG".to_owned(),
                "expected at most 5 characters (got 7)".to_owned()
            )]
        );
        assert_eq!(
            messages(&string, json!("ab")),
            vec![(
                "SHAPE.TOO_SMALL".to_owned(),
                "expected at least 3 characters (got 2)".to_owned()
            )]
        );
        // UTF-16 code units, as the bound counts them.
        assert_eq!(
            messages(&string, json!("\u{1f600}\u{1f600}\u{1f600}")),
            vec![(
                "SHAPE.TOO_BIG".to_owned(),
                "expected at most 5 characters (got 6)".to_owned()
            )]
        );
        let list = arr(Shape::Bool, 1, 2);
        assert_eq!(
            messages(&list, json!([true, false, true])),
            vec![(
                "SHAPE.TOO_BIG".to_owned(),
                "expected at most 2 items (got 3)".to_owned()
            )]
        );
        assert_eq!(
            messages(&list, json!([])),
            vec![(
                "SHAPE.TOO_SMALL".to_owned(),
                "expected at least 1 items (got 0)".to_owned()
            )]
        );
    }

    #[test]
    fn pointers_escape_and_lengths_count_utf16() {
        let p = Pointer::root().key("a/b").key("c~d").idx(2);
        assert_eq!(p.render(), "/a~1b/c~0d/2");
        // One astral character is two UTF-16 code units.
        assert_eq!(run(&text(1), json!("\u{1f600}")).len(), 1);
    }

    #[test]
    fn timestamps() {
        assert!(is_utc_timestamp("2026-11-28T10:00:00Z"));
        assert!(is_utc_timestamp("2026-11-28T10:00:00.123Z"));
        assert!(!is_utc_timestamp("2026-11-28T10:00:00+02:00"));
        assert!(!is_utc_timestamp("2026-02-30T10:00:00Z"));
    }
}
