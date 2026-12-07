//! RFC 8785 (JCS) canonical JSON and `sha256:<hex>` content digests.
//!
//! Byte-for-byte compatible with `@tamma/document-contracts` `canonicalJson`/`contentDigest`:
//! object keys sorted by UTF-16 code units, no insignificant whitespace, ECMAScript
//! `Number.prototype.toString` number rendering and `JSON.stringify` string escaping.

use serde_json::Value;
use sha2::{Digest, Sha256};

/// Canonical JSON text of `value`.
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_value(value, &mut out);
    out
}

/// `sha256:<64 lowercase hex>` over the UTF-8 canonical JSON of `value`.
pub fn content_digest(value: &Value) -> String {
    format!(
        "sha256:{}",
        hex::encode(Sha256::digest(canonical_json(value).as_bytes()))
    )
}

fn write_value(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else {
                out.push_str(&ecma_number(n.as_f64().unwrap_or(0.0)));
            }
        }
        Value::String(s) => write_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            out.push('{');
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(k, out);
                out.push(':');
                write_value(v, out);
            }
            out.push('}');
        }
    }
}

/// `JSON.stringify` escaping (identical to serde_json's: `\"`, `\\`, short escapes for
/// `\b \f \n \r \t`, lowercase `\u00xx` for other C0 controls, everything else literal).
fn write_string(s: &str, out: &mut String) {
    // Serializing a `str` into memory cannot fail.
    out.push_str(&serde_json::to_string(s).expect("a string serializes"));
}

/// ECMAScript `Number::toString(10)` for a finite double.
pub fn ecma_number(v: f64) -> String {
    if !v.is_finite() {
        return "null".to_owned();
    }
    if v == 0.0 {
        return "0".to_owned();
    }
    if v.fract() == 0.0 && v.abs() < 1e21 {
        return format!("{v:.0}");
    }
    // Shortest round-trip digits and exponent from Rust's `{:e}` (e.g. "1.5e-7").
    let sci = format!("{:e}", v.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((sci.as_str(), "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let k = i32::try_from(digits.len()).unwrap_or(i32::MAX);
    let n = exp + 1;
    let sign = if v < 0.0 { "-" } else { "" };
    let body = if k <= n && n <= 21 {
        format!(
            "{digits}{}",
            "0".repeat(usize::try_from(n - k).unwrap_or(0))
        )
    } else if 0 < n && n <= 21 {
        let split = usize::try_from(n).unwrap_or(0);
        format!("{}.{}", &digits[..split], &digits[split..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat(usize::try_from(-n).unwrap_or(0)))
    } else {
        let e = n - 1;
        let e_sign = if e >= 0 { "+" } else { "-" };
        let (first, rest) = digits.split_at(1);
        if rest.is_empty() {
            format!("{first}e{e_sign}{}", e.abs())
        } else {
            format!("{first}.{rest}e{e_sign}{}", e.abs())
        }
    };
    format!("{sign}{body}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_follow_ecmascript() {
        for (v, s) in [
            (0.92, "0.92"),
            (3.0, "3"),
            (-0.0, "0"),
            (1e21, "1e+21"),
            (1.5e21, "1.5e+21"),
            (1e-7, "1e-7"),
            (0.000001, "0.000001"),
            (123.456, "123.456"),
            (-2.5, "-2.5"),
            (1e20, "100000000000000000000"),
        ] {
            assert_eq!(ecma_number(v), s, "{v}");
        }
    }

    #[test]
    fn keys_sort_by_utf16_and_whitespace_is_dropped() {
        let v = json!({"b": 1, "a": [true, null, "x\n"], "\u{e000}": 0, "\u{1f600}": 1});
        assert_eq!(
            canonical_json(&v),
            "{\"a\":[true,null,\"x\\n\"],\"b\":1,\"\u{1f600}\":1,\"\u{e000}\":0}"
        );
        assert!(content_digest(&v).starts_with("sha256:"));
    }
}
