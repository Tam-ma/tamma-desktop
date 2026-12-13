//! Where a file writes an asked exact string as a literal, read the way its language reads it
//! ([`crate::exact_proof`] changes those places and runs the tests).
//!
//! A small lexer sorts each byte of a source file into code, string literal or comment, per
//! language: `//` and `/* … */` comments (a whole block, so `*out = "…"` is code), `#` comments
//! in Python and shell-like files; `"…"`, `'…'`, template `` `…` ``, Python `"""…"""` and
//! `'''…'''`, Rust raw strings `r#"…"#`, and Rust char literals (a lifetime `&'a` or `'static`
//! is code). In the program's code a literal counts anywhere outside a comment
//! ([`code_places`]). In a test file only a string literal in the position of the value an
//! assertion expects counts ([`expected_places`]):
//!
//! * `expect(<actual>).<matcher>(<expected>)`, the chain over lines and through `.not`;
//! * the expected argument of a two-argument assertion (`assert.equal(actual, expected)`,
//!   `assert_eq!`, `self.assertEqual`; the first for `assertIn`);
//! * the right of `==` / `===` in `assert(…)`, `assert.ok(…)`, `assert!(…)` and a Python
//!   `assert` statement, the left of a Python `in`, or the argument of `.includes(…)` /
//!   `.contains(…)` inside such an assertion.
//!
//! Brackets `{…}` and `[…]` around the literal are part of the expected value
//! (`toEqual({ formula: "…" })`); any other call around it makes it an input
//! (`assert.equal(sheet.eval("=B2*C2"), 20)`). The literal is refused when the actual side of
//! its assertion holds it too (`expect("x").toBe("x")`), or when a string literal outside an
//! expected position holds it in the same test or outside every test (an `expected` constant,
//! a stub that returns it, a `beforeEach` that feeds it in). Comments and test titles
//! (`it('updates A6 to "=SUM(A1:A4)"', …)`) never count either way; a sibling test is its own.

/// How a file's language is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lang {
    /// JavaScript and TypeScript.
    Js,
    Python,
    Rust,
    /// `#` comments and quoted strings: Ruby, shell, YAML, TOML…
    Hash,
    /// `//` and `/* */` comments, `"` and `'` literals: C, Java, Go, Kotlin, Swift…
    CLike,
    /// Markup and templates (HTML, Svelte, Vue, CSS…): text is not quoted; only comments are
    /// told apart.
    Markup,
}

impl Lang {
    pub(crate) fn of(path: &str) -> Lang {
        let p = path.to_ascii_lowercase();
        let ext = p.rsplit('.').next().unwrap_or_default();
        match ext {
            "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts" => Lang::Js,
            "py" | "pyi" => Lang::Python,
            "rs" => Lang::Rust,
            "rb" | "sh" | "bash" | "zsh" | "pl" | "r" | "yaml" | "yml" | "toml" | "ex" | "exs"
            | "cr" | "nim" | "jl" | "coffee" | "cmake" => Lang::Hash,
            "c" | "h" | "cc" | "cpp" | "hpp" | "cs" | "java" | "kt" | "kts" | "swift" | "go"
            | "php" | "scala" | "dart" | "m" | "mm" => Lang::CLike,
            _ => Lang::Markup,
        }
    }
}

/// What a byte of the file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    Code,
    Str,
    Comment,
}

/// A string literal: `start..end` with its quotes, `inner` its content, and whether backslash
/// escape sequences apply inside it.
#[derive(Debug, Clone, Copy)]
struct StrLit {
    start: usize,
    end: usize,
    inner: (usize, usize),
    escapes: bool,
}

struct Lexed {
    class: Vec<Class>,
    strings: Vec<StrLit>,
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// Whether the quote at byte index `i` in Python source is preceded by a raw-string prefix
/// (`r`/`R`, `rb`/`br`/`rf`/`fr` case-insensitively, preceded by start-of-input or `!is_ident`).
fn is_python_raw_prefix(b: &[u8], i: usize) -> bool {
    let boundary = |pos: usize| pos == 0 || !is_ident(b[pos - 1]);
    if i >= 1 && b[i - 1].eq_ignore_ascii_case(&b'r') && boundary(i - 1) {
        return true;
    }
    if i >= 2 && boundary(i - 2) {
        let pair = [b[i - 2].to_ascii_lowercase(), b[i - 1].to_ascii_lowercase()];
        return matches!(pair, [b'r', b'b' | b'f'] | [b'b' | b'f', b'r']);
    }
    false
}

/// Whether `/` at byte index `i` in JS/TS source can begin a regular expression literal (rather
/// than a division operator), based on the preceding non-whitespace code token.
fn js_regex_can_start(b: &[u8], class: &[Class], i: usize) -> bool {
    let mut k = i;
    while k > 0 {
        k -= 1;
        if class[k] == Class::Comment || b[k].is_ascii_whitespace() {
            continue;
        }
        if class[k] != Class::Code {
            return false;
        }
        if matches!(
            b[k],
            b'(' | b'['
                | b'{'
                | b','
                | b';'
                | b':'
                | b'='
                | b'!'
                | b'?'
                | b'&'
                | b'|'
                | b'~'
                | b'^'
                | b'+'
                | b'-'
                | b'*'
                | b'%'
                | b'<'
                | b'>'
        ) {
            return true;
        }
        if is_ident(b[k]) {
            let mut start = k;
            while start > 0 && class[start - 1] == Class::Code && is_ident(b[start - 1]) {
                start -= 1;
            }
            return matches!(
                &b[start..=k],
                b"return"
                    | b"case"
                    | b"throw"
                    | b"typeof"
                    | b"void"
                    | b"delete"
                    | b"in"
                    | b"of"
                    | b"instanceof"
                    | b"new"
                    | b"yield"
                    | b"await"
                    | b"do"
                    | b"else"
            );
        }
        return false;
    }
    true
}

/// Scans a single-line JS/TS regular expression literal `/pattern/flags` starting at `i` (where
/// `b[i] == b'/'`), returning the exclusive end byte offset past any flags if a closing `/` is
/// found before a line break.
fn scan_js_regex(b: &[u8], i: usize) -> Option<usize> {
    let n = b.len();
    let mut j = i + 1;
    let mut in_class = false;
    while j < n {
        match b[j] {
            b'\n' | b'\r' => return None,
            b'\\' => {
                if j + 1 >= n || matches!(b[j + 1], b'\n' | b'\r') {
                    return None;
                }
                j += 2;
            }
            b'[' => {
                in_class = true;
                j += 1;
            }
            b']' => {
                in_class = false;
                j += 1;
            }
            b'/' if !in_class => {
                let mut end = j + 1;
                while end < n && b[end].is_ascii_alphabetic() {
                    end += 1;
                }
                return Some(end);
            }
            _ => j += 1,
        }
    }
    None
}

/// Sorts each byte of `text` into code, string literal or comment.
fn lex(text: &str, lang: Lang) -> Lexed {
    let b = text.as_bytes();
    let n = b.len();
    let mut class = vec![Class::Code; n];
    let mut strings = Vec::new();
    let mark = |class: &mut Vec<Class>, from: usize, to: usize, c: Class| {
        for x in &mut class[from..to.min(n)] {
            *x = c;
        }
    };
    let line_end = |i: usize| text[i..].find('\n').map_or(n, |k| i + k);
    let slashes = matches!(lang, Lang::Js | Lang::Rust | Lang::CLike);
    let hash = matches!(lang, Lang::Python | Lang::Hash);
    let mut i = 0;
    while i < n {
        let c = b[i];
        let next = b.get(i + 1).copied();
        if lang == Lang::Markup {
            if b[i..].starts_with(b"<!--") {
                let j = text[i..].find("-->").map_or(n, |k| i + k + 3);
                mark(&mut class, i, j, Class::Comment);
                i = j;
            } else if b[i..].starts_with(b"/*") {
                let j = text[i + 2..].find("*/").map_or(n, |k| i + 2 + k + 2);
                mark(&mut class, i, j, Class::Comment);
                i = j;
            } else if c == b'/'
                && next == Some(b'/')
                && text[..i]
                    .rsplit('\n')
                    .next()
                    .is_some_and(|l| l.trim().is_empty())
            {
                let j = line_end(i);
                mark(&mut class, i, j, Class::Comment);
                i = j;
            } else {
                i += 1;
            }
            continue;
        }
        if slashes && c == b'/' && next == Some(b'/') {
            let j = line_end(i);
            mark(&mut class, i, j, Class::Comment);
            i = j;
            continue;
        }
        if slashes && c == b'/' && next == Some(b'*') {
            let j = text[i + 2..].find("*/").map_or(n, |k| i + 2 + k + 2);
            mark(&mut class, i, j, Class::Comment);
            i = j;
            continue;
        }
        // JS/TS regex literal (`/`...`/flags`): skip so quotes, backticks, or braces inside a
        // regex (e.g. ``/`([^`\n]+)`/g``) never open unclosed strings or corrupt brace pairing.
        if lang == Lang::Js && c == b'/' && js_regex_can_start(b, &class, i) {
            if let Some(end) = scan_js_regex(b, i) {
                mark(&mut class, i, end, Class::Comment);
                i = end;
                continue;
            }
        }
        if hash && c == b'#' {
            let j = line_end(i);
            mark(&mut class, i, j, Class::Comment);
            i = j;
            continue;
        }
        // Rust raw strings: r"…", r#"…"#, br#"…"#.
        if lang == Lang::Rust && c == b'r' && (i == 0 || !is_ident(b[i - 1]) || b[i - 1] == b'b') {
            let hashes = b[i + 1..].iter().take_while(|&&x| x == b'#').count();
            if b.get(i + 1 + hashes) == Some(&b'"') {
                let open = i + 1 + hashes + 1;
                let close: String = std::iter::once('"')
                    .chain(std::iter::repeat_n('#', hashes))
                    .collect();
                let (inner_end, end) = text[open..]
                    .find(&close)
                    .map_or((n, n), |k| (open + k, open + k + close.len()));
                mark(&mut class, i, end, Class::Str);
                strings.push(StrLit {
                    start: i,
                    end,
                    inner: (open, inner_end),
                    escapes: false,
                });
                i = end;
                continue;
            }
        }
        // Rust: a lifetime is code; a char literal is a string.
        if lang == Lang::Rust && c == b'\'' {
            let after = &text[i + 1..];
            let char_end = if after.starts_with('\\') {
                after
                    .get(2..)
                    .and_then(|rest| rest.find('\''))
                    .map(|k| i + 1 + 2 + k)
            } else {
                after
                    .chars()
                    .next()
                    .map(char::len_utf8)
                    .filter(|l| b.get(i + 1 + l) == Some(&b'\''))
                    .map(|l| i + 1 + l)
            };
            match char_end {
                Some(close) => {
                    mark(&mut class, i, close + 1, Class::Str);
                    strings.push(StrLit {
                        start: i,
                        end: close + 1,
                        inner: (i + 1, close),
                        escapes: true,
                    });
                    i = close + 1;
                }
                None => i += 1,
            }
            continue;
        }
        let quote = match c {
            b'"' | b'\'' => true,
            b'`' => matches!(lang, Lang::Js | Lang::CLike),
            _ => false,
        };
        if !quote {
            i += 1;
            continue;
        }
        let py_raw = lang == Lang::Python && is_python_raw_prefix(b, i);
        // Python triple-quoted strings.
        if lang == Lang::Python && next == Some(c) && b.get(i + 2) == Some(&c) {
            let delim = &text[i..i + 3];
            let (inner_end, end) = text[i + 3..]
                .find(delim)
                .map_or((n, n), |k| (i + 3 + k, i + 3 + k + 3));
            mark(&mut class, i, end, Class::Str);
            strings.push(StrLit {
                start: i,
                end,
                inner: (i + 3, inner_end),
                escapes: !py_raw,
            });
            i = end;
            continue;
        }
        // A quoted string with escapes; `"` and `'` end at the line (unterminated), a
        // template or Go raw string runs on. Python raw strings still skip `\"` / `\'`
        // while lexing, but set `escapes: false` so `\n` is not treated as an escape.
        let multiline = c == b'`';
        let lex_escapes = !(c == b'`' && lang == Lang::CLike);
        let mut j = i + 1;
        while j < n && b[j] != c && (multiline || b[j] != b'\n') {
            j += if lex_escapes && b[j] == b'\\' { 2 } else { 1 };
        }
        let inner_end = j.min(n);
        let end = if j < n && b[j] == c { j + 1 } else { inner_end };
        mark(&mut class, i, end, Class::Str);
        strings.push(StrLit {
            start: i,
            end,
            inner: (i + 1, inner_end),
            escapes: lex_escapes && !py_raw,
        });
        i = end;
    }
    Lexed { class, strings }
}

/// Whether `text[at..at + len]` sits as the entire content between a matching pair of string
/// quotes (`"…"`, `'…'`, `` `…` ``) or markup tags (`>…<`).
pub(crate) fn is_whole_literal(text: &str, at: usize, len: usize) -> bool {
    let b = text.as_bytes();
    let Some(before) = at.checked_sub(1).and_then(|i| b.get(i).copied()) else {
        return false;
    };
    let Some(after) = b.get(at + len).copied() else {
        return false;
    };
    matches!(
        (before, after),
        (b'"', b'"') | (b'\'', b'\'') | (b'`', b'`') | (b'>', b'<')
    )
}

/// Whether `prefix` (bytes inside a string literal that interprets backslash escapes, right
/// before a candidate word) ends with a string escape sequence (`\n`, `\t`, `\r`, `\0`, `\b`,
/// `\f`, `\v`, `\xNN`, `\uNNNN`, `\u{...}`), preceded by an odd number of backslashes so
/// `\\n` is an escaped backslash + literal `n`, not a newline escape.
fn ends_with_escape(prefix: &[u8]) -> bool {
    let odd_slashes = |pos: usize| {
        prefix[..pos]
            .iter()
            .rev()
            .take_while(|&&c| c == b'\\')
            .count()
            % 2
            == 1
    };
    let n = prefix.len();
    if n >= 2
        && matches!(
            prefix[n - 1],
            b'n' | b't' | b'r' | b'0' | b'b' | b'f' | b'v'
        )
        && odd_slashes(n - 1)
    {
        return true;
    }
    if n >= 4
        && prefix[n - 3] == b'x'
        && prefix[n - 2].is_ascii_hexdigit()
        && prefix[n - 1].is_ascii_hexdigit()
        && odd_slashes(n - 3)
    {
        return true;
    }
    if n >= 6
        && prefix[n - 5] == b'u'
        && prefix[n - 4..n].iter().all(u8::is_ascii_hexdigit)
        && odd_slashes(n - 5)
    {
        return true;
    }
    if n >= 5 && prefix[n - 1] == b'}' {
        let hex_len = prefix[..n - 1]
            .iter()
            .rev()
            .take_while(|&&c| c.is_ascii_hexdigit())
            .count();
        if (1..=6).contains(&hex_len)
            && n >= hex_len + 4
            && prefix[n - 2 - hex_len] == b'{'
            && prefix[n - 3 - hex_len] == b'u'
            && odd_slashes(n - 3 - hex_len)
        {
            return true;
        }
    }
    false
}

/// The byte offsets where `text` (a file of the program, in `lang`) writes `exact` outside a
/// comment, as a whole word: a short asked word ("move", "one") inside a longer one
/// (`removeRow`, `someone`) is not where the program shows it. Inside a string literal, a
/// preceding escape sequence (`\nTotal`, `\tMove`, `\x20Move`, `\u0020Move`) counts as a word
/// boundary. The places where `exact` is a whole string literal or a whole markup text
/// (`"move"`, `>Move<`) come first, in file order, then the rest: those are tried first
/// ([`crate::exact_proof`] tries only a few places).
pub(crate) fn code_places(text: &str, lang: Lang, exact: &str) -> Vec<usize> {
    let lx = lex(text, lang);
    let b = text.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let first_word = exact.as_bytes().first().copied().is_some_and(word);
    let last_word = exact.as_bytes().last().copied().is_some_and(word);
    let after_escape = |at: usize| -> bool {
        if lx.class[at] != Class::Str {
            return false;
        }
        let idx = lx.strings.partition_point(|s| s.start <= at);
        let Some(lit) = idx.checked_sub(1).and_then(|i| lx.strings.get(i)) else {
            return false;
        };
        lit.escapes
            && lit.inner.0 < at
            && at <= lit.inner.1
            && ends_with_escape(&b[lit.inner.0..at])
    };
    let mut places: Vec<(bool, usize)> = text
        .match_indices(exact)
        .map(|(at, _)| at)
        .filter(|&at| {
            lx.class[at..at + exact.len()]
                .iter()
                .all(|c| *c != Class::Comment)
        })
        .filter(|&at| {
            let end = at + exact.len();
            let blocked_before = first_word && at > 0 && word(b[at - 1]) && !after_escape(at);
            let blocked_after = last_word && end < b.len() && word(b[end]);
            !blocked_before && !blocked_after
        })
        .map(|at| (!is_whole_literal(text, at, exact.len()), at))
        .collect();
    places.sort();
    places.into_iter().map(|(_, at)| at).collect()
}

/// A bracket pair over code bytes: `(open, close, kind)`.
type Pair = (usize, usize, u8);

fn pairs(text: &str, lx: &Lexed) -> Vec<Pair> {
    let b = text.as_bytes();
    let mut stack: Vec<(usize, u8)> = Vec::new();
    let mut out = Vec::new();
    for (i, &c) in b.iter().enumerate() {
        if lx.class[i] != Class::Code {
            continue;
        }
        match c {
            b'(' | b'[' | b'{' => stack.push((i, c)),
            b')' | b']' | b'}' => {
                let want = match c {
                    b')' => b'(',
                    b']' => b'[',
                    _ => b'{',
                };
                if let Some(k) = stack.iter().rposition(|(_, o)| *o == want) {
                    let (open, kind) = stack[k];
                    stack.truncate(k);
                    out.push((open, i, kind));
                }
            }
            _ => {}
        }
    }
    // Unclosed brackets run to the end.
    for (open, kind) in stack {
        out.push((open, b.len(), kind));
    }
    out
}

/// The brackets around `at`, innermost first.
fn around(pairs: &[Pair], at: usize) -> Vec<Pair> {
    let mut v: Vec<Pair> = pairs
        .iter()
        .copied()
        .filter(|(o, c, _)| *o < at && at < *c)
        .collect();
    v.sort_by_key(|(o, _, _)| std::cmp::Reverse(*o));
    v
}

/// The call path right before the `(` at `open` (`assert.equal`, `.toBe`, `assert_eq!`,
/// `self.assertEqual`), with where it starts; `None` for a bracket that only groups.
fn callee(text: &str, lx: &Lexed, open: usize) -> Option<(String, usize)> {
    let b = text.as_bytes();
    let mut i = open;
    while i > 0 && b[i - 1].is_ascii_whitespace() {
        i -= 1;
    }
    let end = i;
    if i > 0 && b[i - 1] == b'!' {
        i -= 1;
    }
    while i > 0
        && lx.class[i - 1] == Class::Code
        && (is_ident(b[i - 1]) || b[i - 1] == b'.' || b[i - 1] == b':')
    {
        i -= 1;
    }
    // `.toBe` on the line after `expect(…)`: the dot may follow a line break.
    let path = text[i..end].to_owned();
    (!path.trim_matches(|c| c == '.' || c == '!').is_empty()).then_some((path, i))
}

/// The last name of a call path (`assert.strictEqual` → `strictEqual`).
fn last(path: &str) -> &str {
    path.rsplit(['.', ':']).next().unwrap_or(path)
}

/// The first name of a call path (`it.only` → `it`).
fn first(path: &str) -> &str {
    path.trim_start_matches('.')
        .split(['.', ':'])
        .next()
        .unwrap_or(path)
}

const MATCHERS: &[&str] = &[
    "toBe",
    "toEqual",
    "toStrictEqual",
    "toContain",
    "toContainEqual",
    "toMatch",
    "toMatchObject",
    "toHaveTextContent",
    "toHaveValue",
    "toHaveDisplayValue",
    "toMatchInlineSnapshot",
    "toThrow",
    "toThrowError",
    "equal",
    "equals",
    "eql",
    "include",
    "contain",
];
const TWO_ARG: &[&str] = &[
    "equal",
    "strictEqual",
    "deepEqual",
    "deepStrictEqual",
    "assert_eq!",
    "assertEqual",
    "assertEquals",
    "assert_equal",
    "assertIn",
    "assertMultiLineEqual",
    "is",
    "same",
    "deepEquals",
];
const BOOLEAN: &[&str] = &[
    "assert",
    "assert.ok",
    "assert!",
    "assertTrue",
    "self.assertTrue",
];
const TEST_CALLS: &[&str] = &["it", "test", "specify", "bench"];
const TITLED: &[&str] = &[
    "it", "test", "specify", "bench", "describe", "context", "suite",
];

/// Splits the code between `from` and `to` at its top-level commas.
fn args(text: &str, lx: &Lexed, pairs: &[Pair], from: usize, to: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = from;
    let mut i = from;
    while i < to {
        if lx.class[i] == Class::Code {
            if let Some((_, close, _)) = pairs.iter().find(|(o, _, _)| *o == i) {
                i = *close + 1;
                continue;
            }
            if text.as_bytes()[i] == b',' {
                out.push((start, i));
                start = i + 1;
            }
        }
        i += 1;
    }
    if !text[start..to].trim().is_empty() {
        out.push((start, to));
    }
    out
}

/// The first top-level `==` or `===` (not `!=`, `<=`, `>=`) between `from` and `to`, with
/// the bytes it takes.
fn equals(
    text: &str,
    lx: &Lexed,
    pairs: &[Pair],
    from: usize,
    to: usize,
) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    let mut i = from;
    while i < to {
        if lx.class[i] == Class::Code {
            if let Some((_, close, _)) = pairs.iter().find(|(o, _, _)| *o == i) {
                i = *close + 1;
                continue;
            }
            if b[i] == b'='
                && b.get(i + 1) == Some(&b'=')
                && (i == 0 || !b"!<>=".contains(&b[i - 1]))
            {
                let len = if b.get(i + 2) == Some(&b'=') { 3 } else { 2 };
                return Some((i, len));
            }
        }
        i += 1;
    }
    None
}

/// The first top-level Python ` in ` (not ` not in `) between `from` and `to`.
fn py_in(text: &str, lx: &Lexed, pairs: &[Pair], from: usize, to: usize) -> Option<usize> {
    let mut i = from;
    while i < to {
        if lx.class[i] == Class::Code {
            if let Some((_, close, _)) = pairs.iter().find(|(o, _, _)| *o == i) {
                i = *close + 1;
                continue;
            }
            let b = text.as_bytes();
            if b[i..to].starts_with(b" in ") && !b[from..i].ends_with(b" not") {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Whether the code between `from` and `to` compares at its top level (`==`, `!=`, `<`,
/// `>`, Python ` in `): an expected value that is itself a comparison is a boolean.
fn compares(text: &str, lx: &Lexed, pairs: &[Pair], from: usize, to: usize) -> bool {
    let b = text.as_bytes();
    let mut i = from;
    while i < to {
        if lx.class[i] == Class::Code {
            // A call's arguments are its own; a grouping `( … )` is still this expression.
            if let Some(&(_, close, kind)) = pairs.iter().find(|(o, _, _)| *o == i) {
                if kind != b'(' || callee(text, lx, i).is_some() {
                    i = close + 1;
                    continue;
                }
            }
            let next = b.get(i + 1).copied();
            let hit = match b[i] {
                b'=' | b'!' => next == Some(b'='),
                b'<' => true,
                // Not an arrow `=>` or `->`.
                b'>' => i == 0 || !b"=-".contains(&b[i - 1]),
                _ => b[i..to].starts_with(b" in "),
            };
            if hit {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// The clause of a boolean expression between `from` and `to` that holds `at`: the part
/// between top-level `&&` / `||` (and Python ` and ` / ` or `).
fn clause(
    text: &str,
    lx: &Lexed,
    pairs: &[Pair],
    (from, to): (usize, usize),
    at: usize,
    lang: Lang,
) -> (usize, usize) {
    let b = text.as_bytes();
    let (mut start, mut i) = (from, from);
    while i < to {
        if lx.class[i] == Class::Code {
            if let Some((_, close, _)) = pairs.iter().find(|(o, _, _)| *o == i) {
                i = *close + 1;
                continue;
            }
            let rest = &b[i..to];
            let len = if rest.starts_with(b"&&") || rest.starts_with(b"||") {
                2
            } else if lang == Lang::Python && rest.starts_with(b" and ") {
                5
            } else if lang == Lang::Python && rest.starts_with(b" or ") {
                4
            } else {
                0
            };
            if len > 0 {
                if at < i {
                    return (start, i);
                }
                start = i + len;
                i += len;
                continue;
            }
        }
        i += 1;
    }
    (start, to)
}

/// Where a string literal stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pos {
    /// The value an assertion expects; the span is the assertion's actual side.
    Expected(usize, usize),
    /// The title of a test or a group of tests.
    Title,
    /// Anything else: an input, the actual side, a constant, a stub.
    Other,
}

/// Where the string literal `lit` stands (see [`Pos`]).
fn position(text: &str, lx: &Lexed, pairs: &[Pair], lit: &StrLit, lang: Lang) -> Pos {
    let b = text.as_bytes();
    let rings = around(pairs, lit.start);
    for (k, &(open, close, kind)) in rings.iter().enumerate() {
        if kind != b'(' {
            continue;
        }
        let Some((path, path_start)) = callee(text, lx, open) else {
            continue;
        };
        let name = last(&path);
        let bare = path.trim_start_matches('.');
        // The title of a test or a group: the first argument.
        // Only a string written straight in: `it.each(["…"])` is a table of inputs.
        if TITLED.contains(&first(&path)) && !path.starts_with('.') {
            let a = args(text, lx, pairs, open + 1, close);
            let direct = k == 0 && !matches!(name, "each" | "for");
            return match a.first() {
                Some(&(s, e)) if direct && s <= lit.start && lit.end <= e => Pos::Title,
                _ => Pos::Other,
            };
        }
        // `expect(<actual>).<matcher>(<expected>)`.
        if path.starts_with('.') && MATCHERS.contains(&name) {
            let mut r = path_start;
            while r > 0 && b[r - 1].is_ascii_whitespace() {
                r -= 1;
            }
            let receiver = pairs
                .iter()
                .find(|(_, c, kind)| *kind == b'(' && *c + 1 == r);
            if let Some(&(ro, rc, _)) = receiver {
                if callee(text, lx, ro).is_some_and(|(p, _)| last(&p) == "expect")
                    && !compares(text, lx, pairs, open + 1, close)
                {
                    return Pos::Expected(ro + 1, rc);
                }
            }
            return Pos::Other;
        }
        // Two-argument assertions.
        let asserting = bare.starts_with("assert")
            || bare.starts_with("t.")
            || bare.starts_with("self.assert")
            || bare.starts_with("expect.");
        if asserting && TWO_ARG.contains(&name) {
            let a = args(text, lx, pairs, open + 1, close);
            if a.len() < 2 {
                return Pos::Other;
            }
            let want = usize::from(name != "assertIn");
            let (ws, we) = a[want];
            let (os, oe) = a[1 - want];
            return if ws <= lit.start && lit.end <= we && !compares(text, lx, pairs, ws, we) {
                Pos::Expected(os, oe)
            } else {
                Pos::Other
            };
        }
        // `assert(actual === expected)`, `assert.ok(…)`, `assert!(…)`.
        // Only the first argument (a message may follow), and only the `&&` / `||` clause
        // that holds the literal.
        if BOOLEAN.contains(&bare) {
            let Some(&first_arg) = args(text, lx, pairs, open + 1, close).first() else {
                return Pos::Other;
            };
            if lit.start >= first_arg.1 {
                return Pos::Other;
            }
            let (cs, ce) = clause(text, lx, pairs, first_arg, lit.start, lang);
            return match equals(text, lx, pairs, cs, ce) {
                Some((at, len))
                    if lit.start >= at + len && !compares(text, lx, pairs, at + len, ce) =>
                {
                    Pos::Expected(cs, at)
                }
                _ => Pos::Other,
            };
        }
        // `assert.ok(out.includes("…"))`, `assert!(out.contains("…"))`.
        if path.len() > name.len() && matches!(name, "includes" | "contains") {
            if let Some(&(oo, _, _)) = rings[k + 1..].iter().find(|(_, _, kind)| *kind == b'(') {
                if callee(text, lx, oo).is_some_and(|(p, _)| BOOLEAN.contains(&p.as_str()))
                    && !compares(text, lx, pairs, open + 1, close)
                {
                    return Pos::Expected(oo + 1, open);
                }
            }
            return Pos::Other;
        }
        // Any other call: the literal is something the test feeds in.
        return Pos::Other;
    }
    // Not inside a call: a Python `assert` statement.
    if lang == Lang::Python {
        let top = rings.last().map_or(lit.start, |(o, _, _)| *o);
        let bottom = rings
            .last()
            .map_or(lit.end, |(_, c, _)| *c + 1)
            .min(b.len());
        let line_start = text[..top].rfind('\n').map_or(0, |k| k + 1);
        let line_end = text[bottom..].find('\n').map_or(b.len(), |k| bottom + k);
        let head = &text[line_start..line_end];
        let indent = head.len() - head.trim_start().len();
        if let Some(rest) = head.trim_start().strip_prefix("assert ") {
            let from = line_start + indent + (head.trim_start().len() - rest.len());
            // A message after a top-level comma is not part of the comparison.
            let to = args(text, lx, pairs, from, line_end)
                .first()
                .map_or(line_end, |(_, e)| *e);
            if lit.start >= to {
                return Pos::Other;
            }
            // Only the `and` / `or` clause that holds the literal.
            let (from, to) = clause(text, lx, pairs, (from, to), lit.start, lang);
            if let Some((at, len)) = equals(text, lx, pairs, from, to) {
                return if lit.start >= at + len && !compares(text, lx, pairs, at + len, to) {
                    Pos::Expected(from, at)
                } else {
                    Pos::Other
                };
            }
            if let Some(at) = py_in(text, lx, pairs, from, to) {
                return if lit.end <= at && !compares(text, lx, pairs, from, at) {
                    Pos::Expected(at, to)
                } else {
                    Pos::Other
                };
            }
        }
    }
    Pos::Other
}

/// The test `at` is in, by where its body starts; `None` outside every test (the module, a
/// `describe` or a `beforeEach`, a helper function).
fn test_scope(text: &str, lx: &Lexed, pairs: &[Pair], at: usize, lang: Lang) -> Option<usize> {
    if lang == Lang::Python {
        let line_start = |i: usize| text[..i].rfind('\n').map_or(0, |k| k + 1);
        let indent = |l: &str| l.len() - l.trim_start().len();
        let start = line_start(at);
        let mut depth = indent(&text[start..]);
        let mut pos = start;
        while pos > 0 {
            let prev = line_start(pos - 1);
            let line = &text[prev..pos];
            let trimmed = line.trim_start();
            // A comment or a line of a string is not code, wherever it starts.
            let code = lx.class.get(prev + indent(line)) == Some(&Class::Code);
            if code && !trimmed.is_empty() && indent(line) < depth {
                depth = indent(line);
                let def = trimmed
                    .strip_prefix("async ")
                    .unwrap_or(trimmed)
                    .strip_prefix("def ");
                if def.is_some_and(|d| d.starts_with("test")) {
                    return Some(prev);
                }
            }
            pos = prev;
        }
        return None;
    }
    let rings = around(pairs, at);
    for (k, &(open, _, kind)) in rings.iter().enumerate() {
        if kind != b'{' {
            continue;
        }
        if lang == Lang::Rust {
            let head_start = text[..open].rfind(['{', '}', ';']).map_or(0, |k| k + 1);
            let head = &text[head_start..open];
            if head.contains("fn ") && (head.contains("#[test]") || head.contains("test]")) {
                return Some(open);
            }
            continue;
        }
        // A body passed straight to `it(…)` / `test(…)`; a function nested in it is not.
        if let Some(&(po, _, b'(')) = rings.get(k + 1) {
            if callee(text, lx, po)
                .is_some_and(|(p, _)| !p.starts_with('.') && TEST_CALLS.contains(&first(&p)))
            {
                return Some(open);
            }
        }
    }
    None
}

/// Byte offsets of `exact` in expected-value positions of a test file, split into clean places
/// (nothing in the same test or enclosing file holds `exact` as input/data) and places excluded
/// only because the same test or enclosing file also holds `exact` as input/data (never direct
/// tautologies where actual and expected both hold `exact`).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ExpectedPlaces {
    pub(crate) clean: Vec<usize>,
    pub(crate) tainted_by_input: Vec<usize>,
}

/// The byte offsets where a test file's `text` writes `exact` as the value an assertion
/// expects, and nothing in the same test or outside every test writes it otherwise.
pub(crate) fn expected_places(text: &str, lang: Lang, exact: &str) -> Vec<usize> {
    expected_places_classified(text, lang, exact).clean
}

/// Like [`expected_places`], also reporting non-tautological expected-value assertions that
/// were excluded solely because the same test or enclosing file holds `exact` as setup/input.
pub(crate) fn expected_places_classified(text: &str, lang: Lang, exact: &str) -> ExpectedPlaces {
    if lang == Lang::Markup || exact.is_empty() {
        return ExpectedPlaces::default();
    }
    let lx = lex(text, lang);
    let ps = pairs(text, &lx);
    let holding: Vec<&StrLit> = lx
        .strings
        .iter()
        .filter(|s| text[s.inner.0..s.inner.1].contains(exact))
        .collect();
    let holds = |from: usize, to: usize| holding.iter().any(|s| from <= s.start && s.end <= to);
    let mut expected = Vec::new();
    let mut tautology_scopes = Vec::new();
    let mut other_scopes = Vec::new();
    for s in &holding {
        match position(text, &lx, &ps, s, lang) {
            Pos::Title => {}
            // The actual side holds it too: a tautology.
            Pos::Expected(from, to) if holds(from, to) => {
                tautology_scopes.push(test_scope(text, &lx, &ps, s.start, lang));
            }
            Pos::Expected(..) => expected.push(*s),
            Pos::Other => other_scopes.push(test_scope(text, &lx, &ps, s.start, lang)),
        }
    }
    let mut out = ExpectedPlaces::default();
    for s in expected {
        let scope = test_scope(text, &lx, &ps, s.start, lang);
        let hits = |scopes: &[Option<usize>]| {
            scopes
                .iter()
                .any(|t| t.is_none() || scope.is_none() || *t == scope)
        };
        // A direct tautology in the same test (or helper) is never reported as input-tainted.
        if hits(&tautology_scopes) {
            continue;
        }
        let (from, to) = s.inner;
        let matches = text[from..to].match_indices(exact).map(|(at, _)| from + at);
        // Outside every test (a helper's assertion), any other place taints it.
        if hits(&other_scopes) {
            out.tainted_by_input.extend(matches);
        } else {
            out.clean.extend(matches);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: &str = "=SUM(A1:A4)";

    fn js(body: &str) -> usize {
        expected_places(body, Lang::Js, F).len()
    }

    /// Roombook on v0.1.61: the asked words "move" and "one" were changed inside `removeRow`
    /// and `someone`, no test noticed, and the check failed for an hour and a half. A word
    /// inside a longer word is not a place; a whole literal or markup text is tried first.
    #[test]
    fn a_short_word_is_found_as_a_whole_word_whole_literals_first() {
        let js = "const removeRow = 1; const label = `Move ${n}`; el.id = 'move';\n\
                  const a = moveBooking; const scope = { one: 1 }; const s = \"one\";\n\
                  const msg = 'someone'; const t = 'move it';";
        let at = code_places(js, Lang::Js, "move");
        assert_eq!(
            at,
            [js.find("'move'").unwrap() + 1, js.find("move it").unwrap()]
        );
        let at = code_places(js, Lang::Js, "one");
        assert_eq!(
            at,
            [js.find("\"one\"").unwrap() + 1, js.find("one:").unwrap()]
        );
        let html = "<button data-testid=\"remove\">Move</button><option>one</option>";
        assert_eq!(
            code_places(html, Lang::Markup, "Move"),
            [html.find(">Move<").unwrap() + 1]
        );
        assert_eq!(
            code_places(html, Lang::Markup, "one"),
            [html.find(">one<").unwrap() + 1]
        );
        // A literal that does not start or end with a word character keeps every place.
        assert_eq!(code_places("x='=SUM(A1:A4)'", Lang::Js, F).len(), 1);
    }

    #[test]
    fn string_escape_sequences_count_as_word_boundaries_in_code_places() {
        for (src, word) in [
            (r#"const s = "\nTotal";"#, "Total"),
            (r#"const s = "\tMove";"#, "Move"),
            (r#"const s = "\rDone";"#, "Done"),
            (r#"const s = "\x20Move";"#, "Move"),
            (r#"const s = "\u0020Move";"#, "Move"),
            (r#"const s = "\u{20}Move";"#, "Move"),
            (r#"const s = "\\\nTotal";"#, "Total"),
        ] {
            assert_eq!(
                code_places(src, Lang::Js, word),
                [src.find(word).unwrap()],
                "{src}"
            );
        }
        // Even number of backslashes: `\\` is a literal backslash, so `nTotal` is one word.
        for (src, word) in [
            (r#"const s = "\\nTotal";"#, "Total"),
            (r#"const s = "\\x20Move";"#, "Move"),
            (r#"const s = "\\u0020Move";"#, "Move"),
        ] {
            assert!(code_places(src, Lang::Js, word).is_empty(), "{src}");
        }
        // Rust raw string does not process backslash escapes.
        let raw_rs = r##"let s = r"\nTotal";"##;
        assert!(code_places(raw_rs, Lang::Rust, "Total").is_empty());
        // Python raw strings (single/double/triple-quoted, case-insensitive prefixes) do not
        // process backslash escapes, while still skipping `\"` / `\'` while lexing.
        for py_raw in [
            r#"r"\nTotal""#,
            r#"s = r"\nTotal""#,
            r#"s = R'\nTotal'"#,
            r#"s = rb"\nTotal""#,
            r#"s = BR"\nTotal""#,
            r#"s = rf"\nTotal""#,
            r#"s = fR'\nTotal'"#,
            r#"s = r"""\nTotal""""#,
            r#"s = r'''\nTotal'''"#,
            r#"s = r"say \"hi\" \nTotal""#,
        ] {
            assert!(
                code_places(py_raw, Lang::Python, "Total").is_empty(),
                "{py_raw}"
            );
        }
        // Non-raw Python strings and identifier-prefixed false prefixes still process escapes.
        for py_escaped in [
            r#"s = "\nTotal""#,
            r#"s = """\nTotal""""#,
            r#"s = f"\nTotal""#,
            r#"foo_r"\nTotal""#,
            r#"bar"\nTotal""#,
        ] {
            assert_eq!(
                code_places(py_escaped, Lang::Python, "Total"),
                [py_escaped.find("Total").unwrap()],
                "{py_escaped}"
            );
        }
        // Paired delimiter matching: mismatched `>Move"` is not ranked ahead of `"Move"`.
        let mixed = r#"const a = '>Move"'; const b = "Move";"#;
        assert_eq!(
            code_places(mixed, Lang::Js, "Move"),
            [mixed.rfind("Move").unwrap(), mixed.find("Move").unwrap()]
        );
    }

    #[test]
    fn the_lexer_tells_code_strings_and_comments_apart() {
        // A block comment's inner lines, a trailing comment, and a dereference.
        let src = "/*\n  \"=SUM(A1:A4)\" after a delete\n*/\nlet x = 1; // \"=SUM(A1:A4)\"\n";
        assert!(code_places(src, Lang::Rust, F).is_empty());
        let deref = "fn f(out: &mut String) {\n    *out = \"=SUM(A1:A4)\".into();\n}\n";
        assert_eq!(code_places(deref, Lang::Rust, F).len(), 1);
        // A lifetime is code, so what follows it is still read right.
        let life = "fn f<'a>(s: &'a str) -> &'a str { s } // \"=SUM(A1:A4)\"\nconst X: &'static str = \"=SUM(A1:A4)\";\n";
        assert_eq!(code_places(life, Lang::Rust, F), [life.rfind(F).unwrap()]);
        let raw = "let s = r#\"=SUM(A1:A4)\"#; let c = 'x';";
        assert_eq!(code_places(raw, Lang::Rust, F).len(), 1);
        // Python: `#` comments and triple quotes.
        let py = "# \"=SUM(A1:A4)\"\nX = \"\"\"=SUM(A1:A4)\"\"\"\n";
        assert_eq!(code_places(py, Lang::Python, F).len(), 1);
        // Markup text is not quoted, and an HTML comment is a comment.
        let html = "<button>=SUM(A1:A4)</button><!-- =SUM(A1:A4) -->";
        assert_eq!(code_places(html, Lang::Markup, F).len(), 1);
    }

    #[test]
    fn only_the_expected_side_of_an_assertion_counts() {
        for ok in [
            "it('t', () => {\n  assert.equal(after.A6, \"=SUM(A1:A4)\");\n});\n",
            "it('t', () => {\n  assert.equal(\n    after.A6,\n    \"=SUM(A1:A4)\",\n  );\n});\n",
            "it('t', () => {\n  expect(after.A6)\n    .toBe('=SUM(A1:A4)');\n});\n",
            "it('t', () => {\n  expect(after.A6).not.toBe('=SUM(A1:A5)');\n  expect(after.A6).toBe('=SUM(A1:A4)');\n});\n",
            "it('t', () => {\n  expect(got).toEqual({ formula: \"=SUM(A1:A4)\" });\n});\n",
            "it('t', () => {\n  assert.ok(out.includes(\"=SUM(A1:A4)\"));\n});\n",
            "it('t', () => {\n  assert(after.A6 === \"=SUM(A1:A4)\");\n});\n",
            "it('t', () => {\n  assert(ok && after.A6 === \"=SUM(A1:A4)\", 'msg');\n});\n",
            "it.each([[1, 2]])('t', (a, b) => {\n  expect(after.A6).toBe(\"=SUM(A1:A4)\");\n});\n",
            // A title that quotes it neither counts nor taints.
            "it('updates A6 to \"=SUM(A1:A4)\"', () => {\n  assert.equal(after.A6, \"=SUM(A1:A4)\");\n});\n",
            // A sibling test that feeds it in is its own.
            "it('a', () => {\n  sheet.set('A6', \"=SUM(A1:A4)\");\n});\nit('b', () => {\n  assert.equal(after.A6, \"=SUM(A1:A4)\");\n});\n",
            // A comment that names it.
            "it('t', () => {\n  // expects \"=SUM(A1:A4)\"\n  assert.equal(after.A6, \"=SUM(A1:A4)\");\n});\n",
        ] {
            assert_eq!(js(ok), 1, "{ok}");
        }
        for bad in [
            "it('t', () => {\n  assert.equal(sheet.eval(\"=SUM(A1:A4)\"), 20);\n});\n",
            "it('t', () => {\n  expect(parse(\"=SUM(A1:A4)\")).toBeTruthy();\n});\n",
            "it('t', () => {\n  sheet.set(\"D2\", \"=SUM(A1:A4)\");\n  sortRows(sheet);\n  assert.equal(sheet.value(\"D3\"), 20);\n});\n",
            "it('t', () => {\n  expect(\"=SUM(A1:A4)\")\n    .toBe(\"=SUM(A1:A4)\");\n});\n",
            "it('t', () => {\n  assert.equal(\n    \"=SUM(A1:A4)\",\n    \"=SUM(A1:A4)\",\n  );\n});\n",
            "it('t', () => {\n  expect({ a: \"=SUM(A1:A4)\" }.a).toBe(\"=SUM(A1:A4)\");\n});\n",
            "it('t', () => {\n  const asserted = \"=SUM(A1:A4)\";\n  assert.equal(asserted, \"=SUM(A1:A4)\");\n});\n",
            "it('t', () => {\n  const expected = \"=SUM(A1:A4)\";\n  assert.equal(expected, \"=SUM(A1:A4)\");\n});\n",
            "it('t', () => {\n  const stub = () => { return \"=SUM(A1:A4)\"; };\n  assert.equal(stub(), \"=SUM(A1:A4)\");\n});\n",
            "it('t', () => {\n  const fake = { a: \"=SUM(A1:A4)\" };\n  assert.equal(fake.a, \"=SUM(A1:A4)\");\n});\n",
            "function stub() { return \"=SUM(A1:A4)\"; }\nit('t', () => {\n  assert.equal(stub(), \"=SUM(A1:A4)\");\n});\n",
            "describe('d', () => {\n  beforeEach(() => { sheet.set('A6', \"=SUM(A1:A4)\"); });\n  it('t', () => {\n    assert.equal(after.A6, \"=SUM(A1:A4)\");\n  });\n});\n",
            // Review round 4: a table of inputs is not a title.
            "it.each([\"=SUM(A1:A4)\"])('t', (f) => expect(f).toBe(\"=SUM(A1:A4)\"));\n",
            "test.each([[\"=SUM(A1:A4)\"]])('t', (f) => {\n  expect(f).toBe(\"=SUM(A1:A4)\");\n});\n",
            // A helper's assertion fed by a test.
            "function check(got) { assert.equal(got, \"=SUM(A1:A4)\"); }\nit('t', () => check(\"=SUM(A1:A4)\"));\n",
            // A compound or a comparison in the expected place.
            "it('t', () => {\n  assert(x === 1 && \"=SUM(A1:A4)\" === \"=SUM(A1:A4)\");\n});\n",
            "it('t', () => {\n  assert.ok(x === 1 || \"=SUM(A1:A4)\" === \"=SUM(A1:A4)\");\n});\n",
            "it('t', () => {\n  expect(true).toBe(\"=SUM(A1:A4)\" === \"=SUM(A1:A4)\");\n});\n",
            "it('t', () => {\n  assert.equal(true, \"=SUM(A1:A4)\" == after.A6);\n});\n",
            "it('t', () => {\n  assert(after.A6 === \"=SUM(A1:A4)\" == true);\n});\n",
        ] {
            assert_eq!(js(bad), 0, "{bad}");
        }
    }

    #[test]
    fn python_and_rust_assertions() {
        let py = |b: &str| expected_places(b, Lang::Python, F).len();
        assert_eq!(
            py("def test_t():\n    assert after['A6'] == \"=SUM(A1:A4)\"\n"),
            1
        );
        assert_eq!(
            py("def test_t():\n    assert got == {\"A6\": \"=SUM(A1:A4)\"}\n"),
            1
        );
        assert_eq!(
            py("def test_t():\n    assert \"=SUM(A1:A4)\" in out, 'shown'\n"),
            1
        );
        assert_eq!(
            py("def test_t():\n    self.assertEqual(got, \"=SUM(A1:A4)\")\n"),
            1
        );
        assert_eq!(
            py("def test_t():\n    assert eval_formula(\"=SUM(A1:A4)\") == 20\n"),
            0
        );
        assert_eq!(
            py("def test_t():\n    # \"=SUM(A1:A4)\"\n    assert x == 1\n"),
            0
        );
        // Review round 4: a compound assert, a comparison as the expected value.
        assert_eq!(
            py("def test_t():\n    assert x == 1 and \"=SUM(A1:A4)\" == \"=SUM(A1:A4)\"\n"),
            0
        );
        assert_eq!(
            py("def test_t():\n    assert got == (\"=SUM(A1:A4)\" == \"=SUM(A1:A4)\")\n"),
            0
        );
        assert_eq!(
            py("def test_t():\n    assert ok and after['A6'] == \"=SUM(A1:A4)\"\n"),
            1
        );
        // A comment or a docstring line at column 0 inside the test is not where it ends.
        for body in [
            "def test_t():\n    sheet.set('A6', \"=SUM(A1:A4)\")\n# a note\n    assert after['A6'] == \"=SUM(A1:A4)\"\n",
            "def test_t():\n    sheet.set('A6', \"=SUM(A1:A4)\")\n    doc = '''\nfirst\n'''\n    assert after['A6'] == \"=SUM(A1:A4)\"\n",
        ] {
            assert_eq!(py(body), 0, "{body}");
        }
        assert_eq!(
            py("def test_t():\n    x = 1\n# a note\n    assert after['A6'] == \"=SUM(A1:A4)\"\n"),
            1
        );
        // A sibling test is its own; a helper outside every test taints.
        assert_eq!(
            py("def test_setup():\n    sheet.set('A6', \"=SUM(A1:A4)\")\n\ndef test_result():\n    assert after['A6'] == \"=SUM(A1:A4)\"\n"),
            1
        );
        assert_eq!(
            py("def stub():\n    return \"=SUM(A1:A4)\"\n\ndef test_t():\n    assert stub() == \"=SUM(A1:A4)\"\n"),
            0
        );
        let rs = |b: &str| expected_places(b, Lang::Rust, F).len();
        assert_eq!(
            rs("#[test]\nfn t() {\n    fn f<'a>(s: &'a str) -> &'a str { s }\n    assert_eq!(got, Cell { formula: \"=SUM(A1:A4)\" });\n}\n"),
            1
        );
        assert_eq!(
            rs("#[test]\nfn t() {\n    assert_eq!(parse(\"=SUM(A1:A4)\"), 20);\n}\n"),
            0
        );
    }

    /// Gridcalc run 10 (AC-12): a test whose fixture setup holds `=B4*C4` and whose assertion
    /// checks `assert.equal(out.D4, '=B4*C4')` is reported in `tainted_by_input`, whereas a
    /// direct tautology (`assert.equal('=B4*C4', '=B4*C4')`) stays excluded from both.
    #[test]
    fn expected_places_classified_separates_input_tainted_assertions_from_tautologies() {
        let fixture = "test('ac12', () => {\n  const sheet = { D2: '=B2*C2', D4: '=B4*C4' };\n  const out = sort(sheet);\n  assert.equal(out.D4, '=B4*C4');\n});\n";
        let classified = expected_places_classified(fixture, Lang::Js, "=B4*C4");
        assert!(classified.clean.is_empty(), "{classified:?}");
        assert_eq!(classified.tainted_by_input.len(), 1, "{classified:?}");

        let tautology = "test('t', () => {\n  assert.equal('=B4*C4', '=B4*C4');\n});\n";
        let classified = expected_places_classified(tautology, Lang::Js, "=B4*C4");
        assert!(classified.clean.is_empty(), "{classified:?}");
        assert!(classified.tainted_by_input.is_empty(), "{classified:?}");

        let clean = "test('c', () => {\n  const out = sort({ D2: '=B2*C2' });\n  assert.equal(out.D4, '=B4*C4');\n});\n";
        let classified = expected_places_classified(clean, Lang::Js, "=B4*C4");
        assert_eq!(classified.clean.len(), 1, "{classified:?}");
        assert!(classified.tainted_by_input.is_empty(), "{classified:?}");
    }

    #[test]
    fn js_regex_literal_with_backticks_does_not_corrupt_sibling_test_scopes() {
        // Reproduces Tabby i42c: a sibling test containing ``/`([^`\n]+)`/g`` previously opened
        // an unclosed template string, breaking brace pairing so the sibling's data array fell
        // out of its test scope and tainted a clean assertion in another test.
        let src = concat!(
            "test('ac6_display', async t => {\n",
            "  const amount = render();\n",
            "  assert.equal(amount, '€50.00 → $54.25');\n",
            "  assert.equal(owed / 100, 32.55);\n",
            "});\n",
            "test('ac8_spec_spans', () => {\n",
            "  const spans = [...spec.matchAll(/`([^`\\n]+)`/g)].map(m => m[1]);\n",
            "  for (const literal of ['€50.00 → $54.25']) assert.equal(spans.find(s => s === literal), literal);\n",
            "});\n",
        );
        let classified = expected_places_classified(src, Lang::Js, "€50.00 → $54.25");
        assert_eq!(classified.clean.len(), 1, "{classified:?}");
        assert!(classified.tainted_by_input.is_empty(), "{classified:?}");
    }
}
