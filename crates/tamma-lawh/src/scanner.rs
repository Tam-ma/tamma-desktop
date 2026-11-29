//! Streaming, cross-chunk secret scanner (defense in depth).
//!
//! Matches key-shaped material — a known prefix followed by a minimum run of key-alphabet
//! characters — across arbitrary chunk boundaries with bounded memory: only the last
//! `max_rule_len - 1` bytes of the previous chunk are retained. A hit is sticky and reports only
//! the rule **class**; the matched bytes are never returned, logged or stored.
//!
//! Prefixes are assembled with `concat!` so this source never contains a literal credential
//! prefix (repository no-secret guard).

/// Character class required after a prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tail {
    /// `[A-Za-z0-9_-]`
    Token,
    /// `[A-Za-z0-9]`
    Alnum,
    /// `[A-Z0-9]`
    UpperAlnum,
    /// Anything (the prefix alone is conclusive).
    Any,
}

impl Tail {
    fn accepts(self, b: u8) -> bool {
        match self {
            Tail::Token => b.is_ascii_alphanumeric() || b == b'_' || b == b'-',
            Tail::Alnum => b.is_ascii_alphanumeric(),
            Tail::UpperAlnum => b.is_ascii_uppercase() || b.is_ascii_digit(),
            Tail::Any => true,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Rule {
    class: &'static str,
    prefix: &'static str,
    tail: Tail,
    min_tail: usize,
}

const RULES: &[Rule] = &[
    Rule {
        class: "anthropic-api-key",
        prefix: concat!("sk", "-ant-"),
        tail: Tail::Token,
        min_tail: 20,
    },
    Rule {
        class: "openai-project-key",
        prefix: concat!("sk", "-proj-"),
        tail: Tail::Token,
        min_tail: 20,
    },
    Rule {
        class: "github-token",
        prefix: concat!("gh", "p_"),
        tail: Tail::Alnum,
        min_tail: 20,
    },
    Rule {
        class: "github-token",
        prefix: concat!("gh", "o_"),
        tail: Tail::Alnum,
        min_tail: 20,
    },
    Rule {
        class: "github-token",
        prefix: concat!("gh", "s_"),
        tail: Tail::Alnum,
        min_tail: 20,
    },
    Rule {
        class: "github-token",
        prefix: concat!("github", "_pat_"),
        tail: Tail::Token,
        min_tail: 20,
    },
    Rule {
        class: "linear-api-key",
        prefix: concat!("lin", "_api_"),
        tail: Tail::Alnum,
        min_tail: 20,
    },
    Rule {
        class: "tamma-agent-key",
        prefix: concat!("tamma", "_rr_"),
        tail: Tail::Token,
        min_tail: 16,
    },
    Rule {
        class: "lawh-key",
        prefix: concat!("lawh", "_key_"),
        tail: Tail::Token,
        min_tail: 16,
    },
    Rule {
        class: "slack-token",
        prefix: concat!("xox", "b-"),
        tail: Tail::Token,
        min_tail: 10,
    },
    Rule {
        class: "aws-access-key",
        prefix: concat!("AK", "IA"),
        tail: Tail::UpperAlnum,
        min_tail: 16,
    },
    Rule {
        class: "private-key",
        prefix: concat!("PRIVATE ", "KEY-----"),
        tail: Tail::Any,
        min_tail: 0,
    },
];

fn max_rule_len() -> usize {
    RULES
        .iter()
        .map(|r| r.prefix.len() + r.min_tail)
        .max()
        .unwrap_or(1)
}

/// Incremental scanner over a byte stream.
#[derive(Debug, Default)]
pub struct Scanner {
    carry: Vec<u8>,
    hit: Option<&'static str>,
    scanned: u64,
}

impl Scanner {
    pub fn new() -> Scanner {
        Scanner::default()
    }

    /// Feeds the next chunk; returns the rule class on the first (sticky) hit.
    pub fn feed(&mut self, chunk: &[u8]) -> Option<&'static str> {
        if self.hit.is_some() {
            return self.hit;
        }
        self.scanned = self
            .scanned
            .saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        let mut window = std::mem::take(&mut self.carry);
        window.extend_from_slice(chunk);
        if let Some(class) = scan_window(&window) {
            self.hit = Some(class);
            return self.hit;
        }
        let keep = max_rule_len().saturating_sub(1).min(window.len());
        self.carry = window[window.len() - keep..].to_vec();
        None
    }

    /// The sticky result after the final chunk.
    pub fn finish(&self) -> Option<&'static str> {
        self.hit
    }

    /// Bytes scanned so far.
    pub fn scanned(&self) -> u64 {
        self.scanned
    }

    /// Bytes retained between chunks (bounded memory evidence).
    pub fn carry_len(&self) -> usize {
        self.carry.len()
    }
}

fn scan_window(w: &[u8]) -> Option<&'static str> {
    for rule in RULES {
        let p = rule.prefix.as_bytes();
        if w.len() < p.len() + rule.min_tail {
            continue;
        }
        let mut i = 0;
        while i + p.len() + rule.min_tail <= w.len() {
            if &w[i..i + p.len()] == p {
                let tail = &w[i + p.len()..i + p.len() + rule.min_tail];
                if tail.iter().all(|b| rule.tail.accepts(*b)) {
                    return Some(rule.class);
                }
            }
            i += 1;
        }
    }
    None
}

/// Scans a whole buffer in fixed chunks.
pub fn scan_all(bytes: &[u8]) -> Option<&'static str> {
    let mut s = Scanner::new();
    for chunk in bytes.chunks(64 * 1024) {
        if let Some(c) = s.feed(chunk) {
            return Some(c);
        }
    }
    s.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic() -> String {
        format!("{}{}", concat!("sk", "-ant-"), "A1b2C3d4E5f6G7h8I9j0KLMNOP")
    }

    #[test]
    fn detects_keys_split_at_every_byte_boundary() {
        let doc = format!("<p>before</p>{}<p>after</p>", synthetic());
        let bytes = doc.as_bytes();
        for cut in 0..=bytes.len() {
            let mut s = Scanner::new();
            let a = s.feed(&bytes[..cut]);
            let b = s.feed(&bytes[cut..]);
            assert_eq!(a.or(b), Some("anthropic-api-key"), "cut at {cut}");
            assert!(s.carry_len() <= max_rule_len());
        }
        // Byte-at-a-time.
        let mut s = Scanner::new();
        let mut found = None;
        for b in bytes {
            found = found.or(s.feed(std::slice::from_ref(b)));
        }
        assert_eq!(found, Some("anthropic-api-key"));
    }

    #[test]
    fn harmless_near_misses_pass() {
        let short = format!("{}{}", concat!("sk", "-ant-"), "short");
        let spaced = format!("{} {}", concat!("lin", "_api_"), "A".repeat(30));
        for text in [
            short.as_str(),
            spaced.as_str(),
            "task-antelope",
            "AKIAlower",
            "PRIVATE KEY",
        ] {
            assert_eq!(scan_all(text.as_bytes()), None, "{text}");
        }
    }

    #[test]
    fn every_rule_fires() {
        for rule in RULES {
            let tail = match rule.tail {
                Tail::UpperAlnum => "Q".repeat(rule.min_tail + 2),
                _ => "x".repeat(rule.min_tail + 2),
            };
            let text = format!("lead {}{} trail", rule.prefix, tail);
            assert_eq!(scan_all(text.as_bytes()), Some(rule.class));
        }
    }
}
