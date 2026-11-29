//! Tenant-local search text: visible-HTML extraction and English + Arabic normalization.
//!
//! Indexing and querying share one [`normalize`] so diacritics, letter variants and digits
//! match consistently. Scripts, styles, templates and comments never reach the index.

use unicode_normalization::UnicodeNormalization;

/// Upper bound on indexed body text per page.
pub const MAX_INDEXED_CHARS: usize = 256 * 1024;

/// Extracts visible text from HTML, dropping `<script>`, `<style>`, `<template>`,
/// `<noscript>` element bodies and comments, and decoding common entities.
pub fn visible_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len().min(MAX_INDEXED_CHARS));
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if lower[i..].starts_with("<!--") {
                i = lower[i..].find("-->").map_or(bytes.len(), |e| i + e + 3);
                continue;
            }
            let mut skipped = false;
            for tag in ["script", "style", "template", "noscript"] {
                let open = format!("<{tag}");
                if lower[i..].starts_with(&open)
                    && lower[i + open.len()..]
                        .chars()
                        .next()
                        .is_none_or(|c| c == '>' || c.is_whitespace() || c == '/')
                {
                    let close = format!("</{tag}");
                    i = lower[i..].find(&close).map_or(bytes.len(), |e| {
                        let after = i + e;
                        lower[after..]
                            .find('>')
                            .map_or(bytes.len(), |g| after + g + 1)
                    });
                    out.push(' ');
                    skipped = true;
                    break;
                }
            }
            if skipped {
                continue;
            }
            i = lower[i..].find('>').map_or(bytes.len(), |g| i + g + 1);
            out.push(' ');
            continue;
        }
        let next = lower[i..].find('<').map_or(bytes.len(), |n| i + n);
        out.push_str(&decode_entities(&html[i..next]));
        i = next;
        if out.len() > MAX_INDEXED_CHARS {
            break;
        }
    }
    let mut collapsed = String::with_capacity(out.len());
    for word in out.split_whitespace() {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(word);
    }
    truncate_chars(&collapsed, MAX_INDEXED_CHARS)
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        let Some(end) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let decoded = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Search normalization shared by index and query:
/// * Unicode NFKD, Latin combining marks removed, lowercase;
/// * Arabic diacritics (harakat U+064B–U+065F, superscript alef U+0670) and tatweel removed;
/// * alef variants (أ إ آ ٱ) → ا, teh marbuta ة → ه, alef maksura ى → ي, ئ → ي, ؤ → و;
/// * Arabic-Indic (٠–٩) and Extended Arabic-Indic (۰–۹) digits → ASCII.
pub fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.nfkd() {
        let cp = u32::from(c);
        let mapped = match cp {
            0x0300..=0x036F => None,
            0x064B..=0x065F | 0x0670 | 0x0640 => None,
            0x0622 | 0x0623 | 0x0625 | 0x0671 => Some('\u{0627}'),
            0x0629 => Some('\u{0647}'),
            0x0649 | 0x0626 => Some('\u{064A}'),
            0x0624 => Some('\u{0648}'),
            0x0660..=0x0669 => char::from_digit(cp - 0x0660, 10),
            0x06F0..=0x06F9 => char::from_digit(cp - 0x06F0, 10),
            _ => Some(c),
        };
        if let Some(m) = mapped {
            for l in m.to_lowercase() {
                out.push(l);
            }
        }
    }
    // NFKD decomposes آ/أ/إ into alef + combining mark; recompose leftovers via the map above.
    out.nfc().collect()
}

/// Query tokens (normalized words, bounded count and length).
pub fn query_tokens(query: &str) -> Vec<String> {
    normalize(query)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .take(8)
        .map(|t| t.chars().take(64).collect())
        .collect()
}

/// An FTS5 prefix query (`"tok"* AND ...`), every token quoted; bound as a parameter.
pub fn fts_query(tokens: &[String]) -> Option<String> {
    if tokens.is_empty() {
        return None;
    }
    Some(
        tokens
            .iter()
            .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" AND "),
    )
}

/// Deterministic relevance over **authorized** text only (no corpus statistics).
pub fn score(tokens: &[String], title: &str, body: &str) -> u64 {
    let count = |hay: &str, t: &str| {
        u64::try_from(
            hay.split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.starts_with(t))
                .count(),
        )
        .unwrap_or(0)
    };
    tokens
        .iter()
        .map(|t| count(title, t) * 8 + count(body, t).min(50))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_scripts_styles_templates_and_comments() {
        let html = r#"<html><head><style>.x{color:red}</style><script>var secretToken=1</script></head>
            <body><h1>Hello &amp; welcome</h1><template><p>hidden</p></template><!-- note -->
            <noscript>ns</noscript><p>World&#33;</p><scripty>kept</scripty></body></html>"#;
        let t = visible_text(html);
        assert!(t.contains("Hello & welcome"));
        assert!(t.contains("World!"));
        assert!(t.contains("kept"));
        for hidden in ["secretToken", "color", "hidden", "note", "ns"] {
            assert!(
                !t.split(' ').any(|w| w.contains(hidden)),
                "{hidden} leaked: {t}"
            );
        }
    }

    #[test]
    fn arabic_and_english_normalization() {
        // Diacritics, alef/teh-marbuta/yeh variants and Arabic-Indic digits.
        assert_eq!(normalize("مَدْرَسَة"), normalize("مدرسه"));
        assert_eq!(normalize("أحمد"), normalize("احمد"));
        assert_eq!(normalize("إسلام"), normalize("اسلام"));
        assert_eq!(normalize("آمن"), normalize("امن"));
        assert_eq!(normalize("مستشفى"), normalize("مستشفي"));
        assert_eq!(normalize("٢٠٢٦"), "2026");
        assert_eq!(normalize("۲۰۲۶"), "2026");
        assert_eq!(normalize("Café ÉLAN"), "cafe elan");
        assert_eq!(normalize("ســلام"), normalize("سلام"));
    }

    #[test]
    fn query_tokens_are_quoted() {
        let q = fts_query(&query_tokens("he said \"drop\" OR x*")).unwrap();
        assert_eq!(
            q,
            "\"he\"* AND \"said\"* AND \"drop\"* AND \"or\"* AND \"x\"*"
        );
    }
}
