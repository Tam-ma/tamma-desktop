//! The field allowlist for every remote reply (MOBILE-REMOTE §5, MULTI-DEVICE-SYNC §4).
//!
//! A paired device's reply, to a read or to a write, is rebuilt from named fields only:
//! [`remote_reply`] walks the local reply by the method's [`Shape`] and copies nothing it does
//! not name. A local path, a command line, a context-store reference or a credential in any
//! other field of the row, projection or payload stays on this computer, whatever a later
//! change adds to the local model. Because the executor projects a reply before `tamma_saqr`
//! stores it as the command's receipt, `command.status` replays only the projection.
//!
//! Every kept string is redacted: a credential becomes `[REDACTED]` and a context-store
//! reference becomes [`CONTEXT_REFERENCE`]. Free text that explains a failure or a decision (a
//! thread's last error, a card's summary and reason, a check's reason, a review issue) is
//! [`Shape::Prose`]: before that redaction, [`LocalPaths`] makes each path in it relative to
//! its project, so neither the home folder nor the user name leaves.
//!
//! [`REMOTE_REPLIES`] names the kind and shape of every method the daemon answers, and a write's
//! shape is a small acknowledgement. `ANSWERED_BY_SAQR` (test only) names the methods
//! `tamma_saqr` answers itself with no allowlist of its own, and
//! [`tamma_saqr::allowlist::PROJECTED_HERE`] the ones it answers through its own named-field
//! allowlist (`device.list`). A test checks the three lists against the Saqr gateway's
//! [`tamma_saqr::allowlist::REMOTE_METHODS`], so a new remote method cannot ship without a
//! decision, and a method in none of them gets an empty reply.

use serde_json::{Map, Value};
use tamma_core::homes::{Homes, Rules};

/// How one value of a remote reply is copied.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Shape {
    /// A JSON scalar (null, boolean, number or string), with strings redacted. An object or
    /// a list in its place is left out.
    Scalar,
    /// A string of free text explaining a failure or a decision: its paths are made
    /// project-relative by [`LocalPaths::scrub`], then it is redacted like a [`Shape::Scalar`].
    /// Anything but a string or null is left out.
    Prose,
    /// A closed diagnostic code (`THREAD.FAILED`, `PROVIDER.QUOTA.EXHAUSTED`): an uppercase
    /// dotted name of at most 80 bytes, kept as written, or null. Anything else (free text, a
    /// path, a number, an object) is left out, so the field can never carry prose.
    Code,
    /// A list whose every item is copied by the inner shape.
    List(&'static Shape),
    /// An object of which only the named fields are copied, each by its own shape.
    Fields(&'static [(&'static str, Shape)]),
    /// An object keyed by local ids (a run's outputs by stage id): every entry is copied by
    /// the named fields, and an entry with none of them is left out.
    Keyed(&'static [(&'static str, Shape)]),
    /// The first shape that matches the value's JSON kind.
    Either(&'static Shape, &'static Shape),
    /// Like [`Shape::Fields`], but an object with none of the named fields is left out.
    NonEmptyFields(&'static [(&'static str, Shape)]),
}

use Shape::{Code, Either, Fields, Keyed, List, NonEmptyFields, Prose, Scalar};

/// What a context-store reference (`ctx:v1:…`) in kept text becomes.
pub(crate) const CONTEXT_REFERENCE: &str = "[context]";

/// A kept string as a remote receives it: credentials redacted and each context-store
/// reference (`ctx:v1:` and the id characters after it) replaced by
/// [`CONTEXT_REFERENCE`].
fn redact(text: &str) -> String {
    const PREFIX: &str = "ctx:v1:";
    let text = tamma_core::redact::redact(text);
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(at) = rest.find(PREFIX) {
        out.push_str(&rest[..at]);
        out.push_str(CONTEXT_REFERENCE);
        let after = &rest[at + PREFIX.len()..];
        let body = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || "-_./:+=".contains(c)))
            .unwrap_or(after.len());
        // Sentence punctuation after a reference is not part of it.
        let body = after[..body].trim_end_matches(['.', ':']).len();
        rest = &after[body..];
    }
    out.push_str(rest);
    out
}

/// What [`Shape::Prose`] replaces a path outside every project and every home folder with.
pub(crate) const OUTSIDE_PROJECT: &str = "<outside project>";

/// This computer's project folders and home folders, against which [`Shape::Prose`] text is
/// rewritten: a path inside a project becomes relative to it, a path under a home folder
/// becomes `~/…` without the user name, and any other absolute path (Unix, `C:\…` or a
/// `\\server` share) becomes [`OUTSIDE_PROJECT`].
#[derive(Debug, Clone)]
pub(crate) struct LocalPaths {
    /// Project folders, longest first, so a worktree inside a repository wins.
    roots: Vec<String>,
    homes: Homes,
}

impl LocalPaths {
    pub(crate) fn new(roots: Vec<String>, homes: &[&str]) -> Self {
        LocalPaths {
            roots: Vec::new(),
            homes: Homes::new(homes),
        }
        .with_roots(roots)
    }

    /// `roots` with this computer's own home folders.
    pub(crate) fn local(roots: Vec<String>) -> Self {
        let homes = tamma_core::homes::local_homes();
        Self::new(roots, &homes.iter().map(String::as_str).collect::<Vec<_>>())
    }

    fn with_roots(mut self, roots: impl IntoIterator<Item = String>) -> Self {
        for root in roots {
            let root = root.trim().trim_end_matches(['/', '\\']).to_owned();
            // A drive or filesystem root would make every path "inside the project".
            if root.len() > 3 && !self.roots.contains(&root) {
                self.roots.push(root);
            }
        }
        self.roots.sort_by_key(|r| std::cmp::Reverse(r.len()));
        self
    }

    /// These paths plus every `repo_path` and `worktree_path` the local `reply` names (a
    /// thread's own folders), read before the reply is projected.
    fn with_reply_roots(&self, reply: &Value) -> Self {
        fn collect(v: &Value, out: &mut Vec<String>) {
            match v {
                Value::Object(obj) => {
                    for (k, v) in obj {
                        match (k.as_str(), v) {
                            ("repo_path" | "worktree_path", Value::String(s)) => {
                                out.push(s.clone());
                            }
                            _ => collect(v, out),
                        }
                    }
                }
                Value::Array(items) => items.iter().for_each(|v| collect(v, out)),
                _ => {}
            }
        }
        let mut found = Vec::new();
        collect(reply, &mut found);
        self.clone().with_roots(found)
    }

    /// `text` with each project path made relative, each home folder made `~` and each other
    /// absolute path replaced by [`OUTSIDE_PROJECT`].
    ///
    /// Each word is also read through every escape `tamma_core::homes` decodes (percent, JSON
    /// `\uXXXX` and `\/`, `\xHH`, shell and quote escapes, several layers deep). `Homes::scrub`
    /// reads another user's home in its usual location through the same layers, replacing only
    /// the encoded bytes of the home; this pass still rewrites the other absolute paths it shows.
    pub(crate) fn scrub(&self, text: &str) -> String {
        // First as written, so every path a reading shows as written is rewritten before a
        // decoding can break it (a backslash reading halves the `\\` of `\\server\<name>`).
        // This computer's own home is left to the last pass: it is also found in decoded
        // readings, and finding it here would rewrite only part of an encoded project path.
        let as_written = LocalPaths {
            roots: self.roots.clone(),
            homes: Homes::as_written(),
        };
        let written = as_written.scrub_plain(text);
        // Then each escaped word (`%2FUsers%2F<name>…`, `%252F…`, `\u002fUsers…`, `\/Users\/…`,
        // `\x2f…`) is read with the next [`RUN_ON_WORDS`] words, so a name with spaces in it is
        // read whole. Where a decoded reading of that window has a path to rewrite, every word
        // of the window is replaced by a decoded reading of its own, not yet rewritten: the last
        // that has a path to rewrite by itself, or else its last.
        let pieces: Vec<&str> = written.split_inclusive(char::is_whitespace).collect();
        // Each word's reading, and whether it has a path to rewrite by itself. A route the
        // first pass kept stays as written: it names no person in any reading.
        let mut offset = 0;
        let readings: Vec<Option<(String, bool)>> = pieces
            .iter()
            .map(|piece| {
                let before = &written[..offset];
                offset += piece.len();
                let word = piece.trim_end();
                if absolute_path_len(word).is_some_and(|n| is_route(before, &word[..n])) {
                    return None;
                }
                let (mut last, mut rewritten) = (None, None);
                tamma_core::homes::for_each_decoded(piece.trim_end(), |r| {
                    if self.scrub_plain(r) != r {
                        rewritten = Some(r.to_owned());
                    }
                    last = Some(r.to_owned());
                });
                rewritten.map(|r| (r, true)).or(last.map(|r| (r, false)))
            })
            .collect();
        let mut decode = vec![false; pieces.len()];
        for (i, reading) in readings.iter().enumerate() {
            let Some((_, alone)) = reading else { continue };
            let end = window_end(&pieces, i);
            // A word that rewrites by itself marks its window without reading the window again.
            let mut rewrites = *alone;
            if !rewrites {
                let window = pieces[i..end].concat();
                tamma_core::homes::for_each_decoded(window.trim_end(), |plain| {
                    rewrites |= self.scrub_plain(plain) != plain;
                });
            }
            if rewrites {
                decode[i..end].fill(true);
            }
        }
        let decoded: String = pieces
            .iter()
            .zip(readings.iter().zip(&decode))
            .map(|(piece, reading)| match reading {
                (Some((r, _)), true) => format!("{r}{}", &piece[piece.trim_end().len()..]),
                _ => (*piece).to_owned(),
            })
            .collect();
        // Last, the whole text at once, so a path's run-on is never cut at a window's edge.
        self.scrub_plain(&decoded)
    }

    fn scrub_plain(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for root in &self.roots {
            out = relative_to(&out, root);
        }
        let out = self.homes.scrub(&out, Rules::Request).into_owned();
        outside_paths(&out)
    }
}

/// Request methods after which a `/path` is a web route (`GET /health`), not a file.
const HTTP_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

/// Folder names (compared without case) that put a person's name in the segment after them,
/// wherever they sit (`/Volumes/Data/Users/<name>`, `/mnt/data/home/<name>`): a path holding
/// one is never read as a route.
const HOME_SEGMENTS: &[&str] = &["users", "home", "homes", "root"];

/// Whether the `path` that follows `before` is a web route: `before` ends with a request method
/// and one space, and the path starts with `/` (not a drive or a share; [`absolute_path_len`]
/// never starts one at `//`) and has no [`HOME_SEGMENTS`] segment.
///
/// Any other absolute path after a method is kept by design, even one that names a disk or a
/// client (`POST /Volumes/Big/clients/acme`): it carries no home folder or user name, and a
/// route cannot be told from it.
fn is_route(before: &str, path: &str) -> bool {
    let mut decoded_names_a_person = false;
    tamma_core::homes::for_each_decoded(path, |r| decoded_names_a_person |= names_a_person(r));
    if !path.starts_with('/') || names_a_person(path) || decoded_names_a_person {
        return false;
    }
    let Some(before) = before.strip_suffix(' ') else {
        return false;
    };
    let method = HTTP_METHODS.iter().find(|m| before.ends_with(**m));
    let starts_word = method.is_some_and(|m| {
        before[..before.len() - m.len()]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric())
    });
    starts_word
}

/// Whether a request path may name a person: a [`HOME_SEGMENTS`] segment, a backslash, a `//`
/// (a share or another address), a `~name` or `~/`, or a drive path (`C:/`, `C:\`).
fn names_a_person(path: &str) -> bool {
    let b = path.as_bytes();
    let home_segment = path
        .split(['/', '\\'])
        .any(|seg| is_home_segment(seg.as_bytes()));
    let tilde = b.windows(2).any(|w| {
        w[0] == b'~' && (w[1].is_ascii_alphabetic() || matches!(w[1], b'_' | b'/' | b'\\'))
    });
    let drive = (0..b.len().saturating_sub(2)).any(|i| {
        b[i].is_ascii_alphabetic()
            && b[i + 1] == b':'
            && matches!(b[i + 2], b'/' | b'\\')
            && (i == 0 || !b[i - 1].is_ascii_alphanumeric())
    });
    home_segment || tilde || drive || path.contains('\\') || path.contains("//")
}

/// How many words after a path [`absolute_path_len`] reads for the rest of a folder name.
const RUN_ON_WORDS: usize = 6;

/// The end (exclusive) of the window of `pieces` from `i`: its word and the next
/// [`RUN_ON_WORDS`] words, blanks between them included.
fn window_end(pieces: &[&str], i: usize) -> usize {
    let mut words = 0;
    let mut end = i + 1;
    while end < pieces.len() && words < RUN_ON_WORDS {
        if !pieces[end].trim().is_empty() {
            words += 1;
        }
        end += 1;
    }
    end
}

/// Whether `seg` is one of the [`HOME_SEGMENTS`].
fn is_home_segment(seg: &[u8]) -> bool {
    HOME_SEGMENTS
        .iter()
        .any(|h| seg.eq_ignore_ascii_case(h.as_bytes()))
}

/// Whether `word` (the rest of a folder name, then more of a path), as written or in any decoded
/// reading (`Disk/%55sers/<name>`, `Zork%5Cdocs`), carries the path on: it holds a
/// [`HOME_SEGMENTS`] folder after its first segment with a name after it or, after a drive,
/// share or rooted path (`windows`), any separator after its first character. A word that
/// starts a relative path of its own (`see /etc/hosts and src/users/list.rs`) cannot be told
/// from the rest of a folder name (`/Volumes/Macintosh HD/Users/<name>`), so it is taken as
/// one: privacy wins over exact wording, and the relative path is replaced with the absolute
/// one. One decoding serves both checks.
fn continues_the_path(word: &str, windows: bool) -> bool {
    let carries = |w: &str| {
        segments_enter_a_home(w) || (windows && w.find(['/', '\\']).is_some_and(|at| at > 0))
    };
    let mut decoded = false;
    tamma_core::homes::for_each_decoded(word, |r| decoded |= carries(r));
    carries(word) || decoded
}

/// Whether `word` as written holds a [`HOME_SEGMENTS`] folder after its first segment, with a
/// name after it.
fn segments_enter_a_home(word: &str) -> bool {
    let mut segments = word.as_bytes().split(|b| matches!(b, b'/' | b'\\')).skip(1);
    let mut after_home = false;
    segments.any(|seg| {
        let named = after_home && !seg.is_empty();
        after_home = is_home_segment(seg);
        named
    })
}

/// Whether `rest`, which starts with `\`, is a rooted path into a home: a [`HOME_SEGMENTS`]
/// folder right after the `\`, then `\` and a name. Reads a few bytes only, so trying it at
/// every `\` of a long text stays linear.
fn rooted_home(rest: &str) -> bool {
    let after = &rest.as_bytes()[1..];
    HOME_SEGMENTS.iter().any(|h| {
        let n = h.len();
        after.len() > n + 1
            && is_home_segment(&after[..n])
            && after[n] == b'\\'
            && !ends_path(char::from(after[n + 1]))
    })
}

/// Whether `c` ends a path in prose.
fn ends_path(c: char) -> bool {
    c.is_whitespace() || "\"'`<>|()[]{},;".contains(c)
}

/// Whether a path may start right after `prev` (the start of the text, a space, a quote, an
/// opening bracket, the `:` of an scp-style `user@host:/path`, or the U+FFFD a bad escape
/// decodes to), so a URL's or a relative path's inner `/` is never taken for one.
fn may_start_path(prev: Option<char>) -> bool {
    prev.is_none_or(|c| c.is_whitespace() || "\"'`<([{=,;:\u{FFFD}".contains(c))
}

/// The length in bytes of a `~name` home shorthand at the start of `rest` (another user's
/// home, as a shell writes it), if one starts there.
fn other_home_len(rest: &str) -> Option<usize> {
    let name = rest.strip_prefix('~')?;
    let len = name
        .find(|c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c)))
        .unwrap_or(name.len());
    let after = name[len..].chars().next();
    // A user name starts with a letter or `_`, so `~5 files` is not a home.
    let named = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
    (named && after.is_none_or(|c| c == '/' || c == '\\' || ends_path(c))).then_some(1 + len)
}

/// Whether `root` is a Windows path, compared without case and with either separator.
fn is_windows_path(root: &str) -> bool {
    let b = root.as_bytes();
    (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || root.starts_with("\\\\")
}

/// The length in bytes of `root` at the start of `text`, compared with either separator and,
/// for a Windows root, without case.
fn root_prefix(text: &str, root: &str, windows: bool) -> Option<usize> {
    let mut chars = text.char_indices();
    for r in root.chars() {
        let (_, t) = chars.next()?;
        let same = match (r, t) {
            ('/' | '\\', '/' | '\\') => true,
            _ if windows => r.to_lowercase().eq(t.to_lowercase()),
            _ => r == t,
        };
        if !same {
            return None;
        }
    }
    Some(chars.next().map_or(text.len(), |(i, _)| i))
}

/// `text` with every whole occurrence of the project folder `root` made relative to it:
/// `root/src/a.rs` becomes `src/a.rs` and `root` alone becomes `.`.
fn relative_to(text: &str, root: &str) -> String {
    let windows = is_windows_path(root);
    let mut out = String::with_capacity(text.len());
    let mut prev = None;
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if may_start_path(prev) {
            if let Some(n) = root_prefix(rest, root, windows) {
                match rest[n..].chars().next() {
                    Some('/' | '\\') => {
                        i += n + 1;
                        prev = Some('/');
                        continue;
                    }
                    next if next.is_none_or(|c| ends_path(c) || c == '.' || c == ':') => {
                        out.push('.');
                        i += n;
                        prev = Some('.');
                        continue;
                    }
                    // A longer folder name that starts with the root's: not this project.
                    _ => {}
                }
            }
        }
        let c = rest.chars().next().expect("i is below the text's length");
        out.push(c);
        prev = Some(c);
        i += c.len_utf8();
    }
    out
}

/// The length in bytes of an absolute path at the start of `rest`, if one starts there: a Unix
/// path (`/a`, never `//`), a drive path (`C:\` or `C:/`) or a share (`\\server`).
fn absolute_path_len(rest: &str) -> Option<usize> {
    if !starts_a_path(rest) {
        return None;
    }
    let mut end = rest.find(ends_path).unwrap_or(rest.len());
    // Folder names with spaces in them (`/Volumes/My Big Disk/Users/<name>`): the path runs on
    // through the next [`RUN_ON_WORDS`] words on its line, whatever blanks part them, up to the
    // last that goes on into a home folder and a name. A drive, share or rooted Windows path
    // (`\\fs01\<first> <last>\docs`) also runs on to the last that goes on into a folder.
    let windows = !rest.starts_with('/');
    let mut probe = end;
    for _ in 0..RUN_ON_WORDS {
        let blank = rest[probe..]
            .find(|c: char| !c.is_whitespace() || matches!(c, '\n' | '\r'))
            .unwrap_or(rest.len() - probe);
        let start = probe + blank;
        let len = rest[start..].find(ends_path).unwrap_or(rest.len() - start);
        if blank == 0 || len == 0 {
            break;
        }
        probe = start + len;
        let word = &rest[start..probe];
        // A word that starts a path of its own has its own run-on.
        if starts_a_path(word) {
            break;
        }
        if continues_the_path(word, windows) {
            end = probe;
        }
    }
    // Sentence punctuation after a path is not part of it.
    Some(rest[..end].trim_end_matches(['.', ':']).len())
}

/// Whether an absolute path starts at the start of `rest`: a Unix path (`/a`, never `//`), a
/// drive path (`C:\` or `C:/`), a share (`\\server`) or a rooted path into a home.
fn starts_a_path(rest: &str) -> bool {
    let b = rest.as_bytes();
    match b {
        [b'/', c, ..] => *c != b'/' && !ends_path(char::from(*c)),
        [d, b':', b'/' | b'\\', ..] => d.is_ascii_alphabetic(),
        [b'\\', b'\\', c, ..] => *c != b'\\' && !ends_path(char::from(*c)),
        // A rooted Windows path with no drive (`\Users\<name>`), only into a home, so prose
        // escapes such as `\n` stay.
        [b'\\', ..] => rooted_home(rest),
        _ => false,
    }
}

/// `text` with every absolute path that starts where a path may start replaced by
/// [`OUTSIDE_PROJECT`] (a web route after a request method excepted), and every `~name` home
/// shorthand made `~`.
fn outside_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev = None;
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if may_start_path(prev) {
            if let Some(n) = absolute_path_len(rest) {
                if is_route(&out, &rest[..n]) {
                    out.push_str(&rest[..n]);
                } else {
                    out.push_str(OUTSIDE_PROJECT);
                }
                i += n;
                prev = Some('>');
                continue;
            }
            if let Some(n) = other_home_len(rest) {
                out.push('~');
                i += n;
                prev = Some('~');
                continue;
            }
        }
        let c = rest.chars().next().expect("i is below the text's length");
        out.push(c);
        prev = Some(c);
        i += c.len_utf8();
    }
    out
}

/// The named `fields` of `obj`, each copied by its own shape.
fn named(
    obj: &Map<String, Value>,
    fields: &[(&str, Shape)],
    paths: &LocalPaths,
) -> Map<String, Value> {
    fields
        .iter()
        .filter_map(|(name, shape)| {
            let v = project(obj.get(*name)?, shape, paths)?;
            Some(((*name).to_owned(), v))
        })
        .collect()
}

/// `[A-Z][A-Z0-9_]*(\.[A-Z0-9_]+)+`, at most 80 bytes: the iOS `CompanionIssue` diagnostic
/// code form, with at least one dot (a bare uppercase run could be a key id such as `AKIA…`),
/// and nothing redaction would change.
fn is_diagnostic_code(s: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    };
    s.len() <= 80
        && s.contains('.')
        && s.starts_with(|c: char| c.is_ascii_uppercase())
        && s.split('.').all(part)
        && redact(s) == s
}

/// Copies `value` by `shape`, or `None` when its JSON kind does not match the shape. Fields
/// absent from `value` stay absent, so a client sees no new nulls.
pub(crate) fn project(value: &Value, shape: &Shape, paths: &LocalPaths) -> Option<Value> {
    let project = |v: &Value, s: &Shape| project(v, s, paths);
    match (shape, value) {
        (Scalar, Value::String(s)) => Some(Value::String(redact(s))),
        (Scalar, Value::Null | Value::Bool(_) | Value::Number(_)) => Some(value.clone()),
        (Prose, Value::String(s)) => Some(Value::String(redact(&paths.scrub(s)))),
        (Prose, Value::Null) => Some(Value::Null),
        (Code, Value::String(s)) if is_diagnostic_code(s) => Some(value.clone()),
        (Code, Value::Null) => Some(Value::Null),
        (List(item), Value::Array(items)) => Some(Value::Array(
            items.iter().filter_map(|v| project(v, item)).collect(),
        )),
        (Fields(fields), Value::Object(obj)) => Some(Value::Object(named(obj, fields, paths))),
        (NonEmptyFields(fields), Value::Object(obj)) => {
            let kept = named(obj, fields, paths);
            (!kept.is_empty()).then_some(Value::Object(kept))
        }
        (Keyed(fields), Value::Object(obj)) => Some(Value::Object(
            obj.iter()
                .filter_map(|(key, v)| {
                    let kept = named(v.as_object()?, fields, paths);
                    (!kept.is_empty()).then(|| (redact(key), Value::Object(kept)))
                })
                .collect(),
        )),
        (Either(first, second), _) => project(value, first).or_else(|| project(value, second)),
        _ => None,
    }
}

/// What a remote method's reply is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A read of a local read model.
    Read,
    /// A write: its reply is an acknowledgement built from ids and states, and the executor
    /// records it as a `REMOTE.COMMAND.ACCEPTED` command.
    Write,
}

/// What a paired device receives for a `method` reply: the reply projected through the
/// method's allowlist, with [`Shape::Prose`] paths made relative to `paths` and the folders
/// the reply itself names. A method with no allowlist gets an empty object: nothing leaves
/// without a decision here.
pub(crate) fn remote_reply(method: &str, reply: Value, paths: &LocalPaths) -> Value {
    REMOTE_REPLIES
        .iter()
        .find(|(m, _, _)| *m == method)
        .and_then(|(_, _, shape)| project(&reply, shape, &paths.with_reply_roots(&reply)))
        .unwrap_or_else(|| Value::Object(Map::new()))
}

/// Whether `method` is a remote write, committed as a `REMOTE.COMMAND.ACCEPTED` command.
pub(crate) fn is_write(method: &str) -> bool {
    REMOTE_REPLIES
        .iter()
        .any(|(m, kind, _)| *m == method && *kind == Kind::Write)
}

/// Remote methods `tamma_saqr` answers itself, never through the daemon's executor, so no
/// reply of theirs passes [`remote_reply`], and that have no field allowlist of their own.
/// Only a test reads it: it is the record that each was decided on. (`device.list` is
/// answered by `tamma_saqr` through [`tamma_saqr::allowlist::device_list_reply`].)
#[cfg(test)]
pub(crate) const ANSWERED_BY_SAQR: &[(&str, &str)] = &[(
    "command.status",
    "the stored receipts of earlier replies, each already projected here",
)];

/// Every remote method the daemon answers, whether it is a read or a write, and the only
/// fields of its reply that leave this computer.
pub(crate) const REMOTE_REPLIES: &[(&str, Kind, &Shape)] = &[
    ("remote.ping", Kind::Read, &PING),
    ("events.resume", Kind::Read, &EVENTS_RESUME),
    ("thread.list", Kind::Read, &THREAD_LIST),
    ("thread.read", Kind::Read, &THREAD_READ),
    ("inbox.list", Kind::Read, &INBOX_LIST),
    ("workflow.list", Kind::Read, &WORKFLOW_LIST),
    ("workflow.read", Kind::Read, &WORKFLOW_READ),
    ("diff.read", Kind::Read, &DIFF_READ),
    ("quota.read", Kind::Read, &QUOTA_READ),
    ("orc.prompt", Kind::Write, &PROMPT_ACK),
    ("orc.steer", Kind::Write, &DELIVERY_ACK),
    ("orc.stop", Kind::Write, &DELIVERY_ACK),
    ("task.respond", Kind::Write, &TASK_ACK),
    ("peer.message.deliver", Kind::Write, &PEER_ACK),
    ("peer.message.reply", Kind::Write, &PEER_ACK),
    ("peer.message.ack", Kind::Write, &PEER_ACK),
];

/// What a thread delivery (`orc.steer`, `orc.stop`, and `orc.prompt` to a thread) reports:
/// ids, the mode and outcome, and the thread's state. Neither app reads more than the
/// envelope of a write.
const DELIVERY_FIELDS: [(&str, Shape); 8] = [
    ("thread_id", Scalar),
    ("message_id", Scalar),
    ("mode", Scalar),
    ("requested_mode", Scalar),
    ("delivered", Scalar),
    ("outcome", Scalar),
    ("work_state", Scalar),
    ("state", Scalar),
];

const DELIVERY_ACK: Shape = Fields(&DELIVERY_FIELDS);

/// `orc.prompt`: a thread delivery, or a chat turn's message and reply ids. The reply text,
/// the tools the Orchestrator ran and their results (runs, documents, inbox), its proposals
/// and its state stay on this computer.
const PROMPT_ACK: Shape = Fields(&[
    DELIVERY_FIELDS[0],
    DELIVERY_FIELDS[1],
    DELIVERY_FIELDS[2],
    DELIVERY_FIELDS[3],
    DELIVERY_FIELDS[4],
    DELIVERY_FIELDS[5],
    DELIVERY_FIELDS[6],
    DELIVERY_FIELDS[7],
    ("reply_id", Scalar),
    ("replayed", Scalar),
]);

/// `task.respond`: the answered card's id, kind, state, revision and who resolved it, and
/// whether its run resumed.
const TASK_ACK: Shape = Fields(&[
    (
        "task",
        Fields(&[
            ("task_id", Scalar),
            ("kind", Scalar),
            ("state", Scalar),
            ("revision", Scalar),
            ("resolved_by", Scalar),
        ]),
    ),
    ("resumed", Scalar),
]);

/// A desktop peer's `peer.message.*`: the message id and its delivery state. The sending
/// computer reads only the receipt's time; message text, replies, metadata and computer and
/// device names stay here.
const PEER_ACK: Shape = Fields(&[
    ("message_id", Scalar),
    ("project_id", Scalar),
    ("to_project_id", Scalar),
    ("state", Scalar),
    ("acked", Scalar),
    ("acked_at", Scalar),
    ("replied_at", Scalar),
    ("duplicate", Scalar),
    ("replayed", Scalar),
]);

const PING: Shape = Fields(&[("ok", Scalar)]);

const EVENTS_RESUME: Shape = Fields(&[
    ("seq", Scalar),
    ("storeId", Scalar),
    ("snapshot", Scalar),
    ("hasMore", Scalar),
    (
        "events",
        List(&Fields(&[
            ("seq", Scalar),
            ("type", Scalar),
            ("subject", Fields(&[("kind", Scalar), ("id", Scalar)])),
        ])),
    ),
]);

/// A thread row of `thread.list`: what the iOS and Android thread lists show (title, project,
/// branch, state, summary) and the ids they link by. iOS drops every thread whose
/// `parent_thread_id` is absent, so it stays, null for a top-level thread. `task`, the thread's
/// opening request in the person's words, stays only because Android shows it when a thread
/// has no summary yet. `last_error_code` is the closed code a phone shows its own words for
/// (#549); the prose `last_error` stays on this computer.
const THREAD_LIST: Shape = Fields(&[(
    "threads",
    List(&Fields(&[
        ("thread_id", Scalar),
        ("parent_thread_id", Scalar),
        ("root_workflow_id", Scalar),
        ("project_id", Scalar),
        ("title", Prose),
        ("branch", Prose),
        ("work_state", Scalar),
        ("requires_approval", Scalar),
        ("summary", Prose),
        ("task", Prose),
        ("last_error_code", Code),
    ])),
)]);

/// `thread.read`, as pinned by the mobile fixture (`thread_read_reply.json`, which the Android
/// decoder tests read): the thread's state, ids and counts, the transcript, every output with
/// its kind and the text or verdict in its payload, the attempts and the sub-threads. The
/// thread's folder, worktree folder and options, attempt hand-offs, and the thread's context
/// entries (context-store references), notices, approvals and cleanup outcomes stay on this
/// computer. Output text and review findings are [`Shape::Prose`].
const THREAD_READ: Shape = Fields(&[
    (
        "thread",
        Fields(&[
            ("thread_id", Scalar),
            ("parent_thread_id", Scalar),
            ("root_thread_id", Scalar),
            ("root_workflow_id", Scalar),
            ("project_id", Scalar),
            ("kind", Scalar),
            ("role_id", Scalar),
            ("title", Prose),
            ("task", Prose),
            ("summary", Prose),
            ("provider_instance_id", Scalar),
            ("model_id", Scalar),
            ("target_instance_id", Scalar),
            ("workspace_mode", Scalar),
            ("workspace_state", Scalar),
            ("base_ref", Prose),
            ("worktree_id", Scalar),
            ("branch", Prose),
            ("work_state", Scalar),
            ("status", Scalar),
            ("autonomy_level", Scalar),
            ("depth", Scalar),
            ("generation", Scalar),
            ("cancel_fenced", Scalar),
            ("requires_approval", Scalar),
            ("panel_id", Scalar),
            ("family", Scalar),
            ("fork_of", Scalar),
            ("fork_point", Scalar),
            ("turns", Scalar),
            ("tokens", Scalar),
            ("last_error", Prose),
            ("last_error_code", Code),
            ("created_at", Scalar),
            ("updated_at", Scalar),
        ]),
    ),
    (
        "messages",
        List(&Fields(&[
            ("thread_id", Scalar),
            ("message_id", Scalar),
            ("ordinal", Scalar),
            ("kind", Scalar),
            ("state", Scalar),
            ("mode", Scalar),
            ("hop", Scalar),
            ("sender_kind", Scalar),
            ("sender_thread_id", Scalar),
            ("sender_attempt_id", Scalar),
            ("sender_thread_title", Prose),
            ("body", Prose),
            ("text", Prose),
            ("created_at", Scalar),
        ])),
    ),
    (
        "outputs",
        List(&Fields(&[
            ("output_id", Scalar),
            ("attempt_id", Scalar),
            ("kind", Scalar),
            ("created_at", Scalar),
            ("payload", Either(&OUTPUT_PAYLOAD, &Prose)),
        ])),
    ),
    (
        "attempts",
        List(&Fields(&[
            ("attempt_id", Scalar),
            ("ordinal", Scalar),
            ("generation", Scalar),
            ("state", Prose),
            ("model_id", Scalar),
            ("requested_model", Scalar),
            ("provider_instance_id", Scalar),
            ("switched_from", Scalar),
            ("tokens", Scalar),
            ("started_at", Scalar),
            ("finished_at", Scalar),
        ])),
    ),
    (
        "children",
        List(&Fields(&[
            ("thread_id", Scalar),
            ("role_id", Scalar),
            ("work_state", Scalar),
        ])),
    ),
]);

/// An output's payload: a summary's text, or a review's verdict and findings. A finding is
/// whatever the agent wrote, so only these named fields of it leave, every string among them
/// path-rewritten, and a finding with none of them is left out.
const OUTPUT_PAYLOAD: Shape = Fields(&[
    ("text", Prose),
    ("summary", Prose),
    ("message", Prose),
    ("verdict", Prose),
    (
        "findings",
        List(&NonEmptyFields(&[
            ("id", Either(&Prose, &Scalar)),
            ("severity", Either(&Prose, &Scalar)),
            ("title", Prose),
            ("description", Prose),
            ("message", Prose),
            ("file", Prose),
            ("line", Either(&Prose, &Scalar)),
        ])),
    ),
]);

/// `inbox.list`: each decision card's title, summary, reason and closed codes, the revision a
/// `task.respond` compares against, the subject's kind and revision that tie a diff approval to
/// its run, and a not-done question's failed check ids and whether it asks to confirm. The rest
/// of a card's subject (commands, paths, open work, evidence) stays on this computer.
const INBOX_LIST: Shape = Fields(&[
    ("pending_count", Scalar),
    (
        "tasks",
        List(&Fields(&[
            ("task_id", Scalar),
            ("kind", Scalar),
            ("workflow_id", Scalar),
            ("project_id", Scalar),
            ("title", Prose),
            ("summary", Prose),
            ("action_key", Scalar),
            ("reason", Prose),
            ("severity", Scalar),
            ("revision", Scalar),
            ("state", Scalar),
            ("resolved_by", Scalar),
            ("age_ms", Scalar),
            ("created_at", Scalar),
            ("updated_at", Scalar),
            (
                "subject",
                Fields(&[
                    ("kind", Scalar),
                    ("revision", Scalar),
                    ("failed_checks", List(&Scalar)),
                    // Android's vote buttons and dial on an agent's question card.
                    (
                        "options",
                        List(&Fields(&[
                            ("id", Scalar),
                            ("label", Prose),
                            ("recommended", Scalar),
                        ])),
                    ),
                    ("dial", Scalar),
                    ("needs_confirmation", Scalar),
                    ("confirm_completion", Scalar),
                    ("accept_as_is", Scalar),
                ]),
            ),
        ])),
    ),
]);

/// `workflow.list`: each run's ids, status and current stage, and each definition's title.
const WORKFLOW_LIST: Shape = Fields(&[
    (
        "workflows",
        List(&Fields(&[
            ("workflow_id", Scalar),
            ("definition_id", Scalar),
            ("issue_id", Scalar),
            ("project_id", Scalar),
            ("status", Scalar),
            ("stage", Scalar),
        ])),
    ),
    (
        "definitions",
        List(&Fields(&[("id", Scalar), ("title", Prose)])),
    ),
]);

/// A review a run hands back: its verdict and issues, never its evidence.
const REVIEW: Shape = Fields(&[
    ("verdict", Prose),
    (
        "issues",
        List(&Fields(&[
            ("id", Either(&Prose, &Scalar)),
            ("severity", Either(&Prose, &Scalar)),
            ("description", Prose),
        ])),
    ),
]);

/// A completion check: its verdict and each check's id, result and reason, never the open work
/// a check found.
const CHECKS: Shape = List(&Fields(&[
    ("id", Scalar),
    ("ok", Scalar),
    ("reason", Prose),
]));

/// `workflow.read`: the run's status, generation (sent back with a stop) and stages, its
/// completion verdict, and of its outputs only each stage's checkpoint and head (which open the
/// stage's diff), its reviews, and a completion check or repair's verdict. Run parameters,
/// escalations, the evidence of done, review evidence, open work and every other output stay
/// on this computer.
const WORKFLOW_READ: Shape = Fields(&[
    ("workflow_id", Scalar),
    ("definition_id", Scalar),
    ("issue_id", Scalar),
    ("project_id", Scalar),
    ("status", Scalar),
    ("generation", Scalar),
    (
        "stages",
        List(&Fields(&[
            ("stage_id", Scalar),
            ("kind", Scalar),
            ("state", Scalar),
        ])),
    ),
    (
        "completion_check",
        Fields(&[("verdict", Prose), ("checks", CHECKS)]),
    ),
    (
        "outputs",
        Keyed(&[
            ("checkpoint_id", Scalar),
            ("head", Scalar),
            ("pending_review_id", Scalar),
            ("pending_review", REVIEW),
            ("previous_review", REVIEW),
            ("target", Scalar),
            ("repair", REVIEW),
            ("verdict", Prose),
            ("checks", CHECKS),
        ]),
    ),
]);

/// `diff.read`: each file's path and hunks with their rows, and the cursor of the next page.
/// Object ids, modes, sizes and segment attribution stay on this computer.
const DIFF_READ: Shape = Fields(&[
    ("checkpoint_id", Scalar),
    (
        "files",
        List(&Fields(&[
            ("path", Prose),
            (
                "hunks",
                List(&Fields(&[
                    ("old_start", Scalar),
                    ("old_lines", Scalar),
                    ("new_start", Scalar),
                    ("new_lines", Scalar),
                    ("section", Scalar),
                    (
                        "rows",
                        List(&Fields(&[
                            ("kind", Scalar),
                            ("old_line", Scalar),
                            ("new_line", Scalar),
                            ("text", Scalar),
                        ])),
                    ),
                ])),
            ),
        ])),
    ),
    (
        "next_cursor",
        Fields(&[("file", Scalar), ("hunk", Scalar), ("row", Scalar)]),
    ),
]);

const MONEY: Shape = Fields(&[("micros", Scalar), ("usd", Scalar)]);

/// `quota.read`: each account's name, provider, availability and limit windows, and the cost
/// totals. Credential generations, plans, model lists, budgets and reservations stay on this
/// computer.
const QUOTA_READ: Shape = Fields(&[
    (
        "accounts",
        List(&Fields(&[
            ("instance_id", Scalar),
            ("unavailable", Scalar),
            (
                "projection",
                Fields(&[("account", Scalar), ("provider", Scalar)]),
            ),
            (
                "windows",
                List(&Fields(&[
                    ("kind", Scalar),
                    ("window_duration_mins", Scalar),
                    ("used_percent", Scalar),
                    ("resets_at_ms", Scalar),
                ])),
            ),
        ])),
    ),
    (
        "cost",
        Fields(&[(
            "totals",
            Fields(&[
                ("actual_usd", MONEY),
                ("estimated_usd", MONEY),
                ("imputed_subscription_value_usd", MONEY),
            ]),
        )]),
    ),
]);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    /// A GitHub-token-shaped value, assembled at run time so no credential literal is in the
    /// source.
    fn token() -> String {
        ["gh", "p_", &"Q7x".repeat(12)].concat()
    }

    const HOST: &str = "build-7.corp.internal";
    /// The user name, and the home folder and project built from it at run time, so the source
    /// holds no personal path.
    const USER: &str = "someone";

    fn home() -> String {
        ["", "Users", USER].join("/")
    }

    fn repo() -> String {
        format!("{}/Code/secret-repo", home())
    }

    fn path() -> String {
        format!("{}/src/main.rs", repo())
    }

    /// A run's worktree, outside the repository as Tamma keeps them.
    fn worktree() -> String {
        format!("{}/.tamma/worktrees/w-1", home())
    }

    /// The paths a test daemon knows: no registered project, and the test home folder.
    fn paths() -> LocalPaths {
        LocalPaths::new(Vec::new(), &[&home()])
    }

    fn reply(method: &str, local: Value) -> Value {
        remote_reply(method, local, &paths())
    }
    const COMMAND: &str = "cargo run --release -- --db /var/lib/app.db";
    const CTX: &str = "ctx:v1:blob-7f3a9c";

    /// What an agent did on this computer, as an ACT.* payload records it.
    fn act() -> Value {
        json!({"host": HOST, "path": path(), "command": COMMAND, "context": CTX, "auth": token()})
    }

    /// Adds local-only fields to every object in `v`, at every depth: a remote reply that
    /// passed any unnamed field through would carry one of them.
    fn poison(v: &mut Value) {
        match v {
            Value::Object(obj) => {
                obj.values_mut().for_each(poison);
                obj.insert("act".into(), act());
                obj.insert("context_ref".into(), json!(CTX));
                obj.insert("credential".into(), json!(token()));
                obj.insert("cwd".into(), json!(path()));
                obj.insert("command_line".into(), json!(COMMAND));
                obj.insert("host".into(), json!(HOST));
            }
            Value::Array(items) => items.iter_mut().for_each(poison),
            _ => {}
        }
    }

    /// Each remote read's local reply as the daemon builds it, with local detail in the
    /// fields the local model really has, and a token in one field the remote keeps.
    fn local_replies() -> Vec<(&'static str, Value)> {
        let tok = token();
        vec![
            ("remote.ping", json!({"ok": true})),
            (
                "events.resume",
                json!({"seq": 9, "storeId": "s-1", "snapshot": false, "hasMore": false,
                       "events": [{"seq": 9, "type": "THREAD.MESSAGE.APPENDED",
                                   "subject": {"kind": "thread", "id": "t-1"},
                                   "payload": act()}]}),
            ),
            (
                "thread.list",
                json!({"threads": [{
                    "thread_id": "t-1", "parent_thread_id": null, "root_thread_id": "t-1",
                    "project_id": "p-1", "title": format!("Fix login {tok}"),
                    "task": "Fix the login page", "repo_path": repo(), "worktree_path": worktree(),
                    "options": {"env": {"TOKEN": tok}, "cwd": path()}, "branch": "fix/login",
                    "work_state": "working", "status": "running", "last_error": COMMAND,
                    "last_error_code": "PROVIDER.QUOTA.EXHAUSTED",
                    "panel_id": CTX, "waiting_on": [act()],
                }]}),
            ),
            (
                "thread.read",
                json!({
                    "thread": {"thread_id": "t-1", "work_state": "failed", "repo_path": repo(),
                               "worktree_path": worktree(), "options": act(), "task": "Fix the login page",
                               "last_error": format!(
                                   "auth failed {tok} in {}/src/lib.rs, log at {}/tmp/x.log, see /etc/hosts",
                                   repo(), home()),
                               "last_error_code": "THREAD.FAILED",
                               "autonomy_level": 40},
                    "children": [{"thread_id": "t-2", "role_id": "coder", "work_state": "idle"}],
                    "messages": [{"message_id": "m-1", "state": "delivered", "text": "Hello",
                                  "body": "Hello", "sender_thread_id": "t-9",
                                  "sender_attempt_id": "a-9", "hop": 1}],
                    "attempts": [{"attempt_id": "a-1", "model_id": "opus",
                                  "handoff": act(), "switched_from": "work-old", "tokens": 5}],
                    "notices": [{"notice_id": 1, "payload": act()}],
                    "context": [{"entry_id": 1, "kind": "ref", "payload": {"ref": CTX}}],
                    "outputs": [{"output_id": 3, "kind": "act", "payload": act()},
                                {"output_id": 4, "payload": {"text": "Done", "detail": act()}},
                                {"output_id": 5, "payload": "Plain"},
                                {"output_id": 6, "kind": "review", "payload": {
                                    "verdict": "approve", "notes": act(),
                                    "findings": [{"severity": "minor", "patch": COMMAND,
                                                  "description": format!("{}/src/lib.rs leaks", repo())}]}}],
                    "approvals": [{"approval_id": "ap-1", "question": COMMAND}],
                    "cleanup": [{"cancel_id": "c-1", "detail": act()}],
                }),
            ),
            (
                "inbox.list",
                json!({"pending_count": 1, "tasks": [{
                    "task_id": "k-1", "kind": "action", "workflow_id": "w-1",
                    "project_id": "p-1", "bookmark_id": CTX, "issue_id": "i-1",
                    "title": format!("Approve {tok}"), "summary": "Push the branch",
                    "revision": 2, "state": "pending", "age_ms": 5,
                    "reason": format!("Push {} to {}", repo(), "C:\\Temp\\out"),
                    "subject": {"kind": "diff", "revision": "abc", "candidates": [COMMAND],
                                "lint_candidates": [COMMAND], "open": [path()], "repo": path()},
                    "response": act(), "options": [{"id": "x", "label": COMMAND}],
                }, {
                    "task_id": "k-2", "kind": "help", "project_id": "p-1", "revision": 1,
                    "title": "Coder needs your help", "summary": format!("Which of {CTX}?"),
                    "subject": {"kind": "help", "id": "h-1", "question": path(),
                                "correlation_key": CTX, "owner_key": HOST, "role": "coder",
                                "level": 3, "dial": 40,
                                "options": [{"id": "a", "label": "Keep it", "recommended": true,
                                             "detail": act()}]},
                }]}),
            ),
            (
                "workflow.list",
                json!({"workflows": [{"workflow_id": "w-1", "definition_id": "adl.plan",
                                      "status": "running", "stage": "plan",
                                      "coding": {"run_id": "r-1",
                                                 "last_error_data": act()}}],
                       "definitions": [{"id": "adl.plan", "title": format!("Plan {tok}"),
                                        "description": COMMAND, "stages": ["plan"]}]}),
            ),
            (
                "workflow.read",
                json!({
                    "workflow_id": "w-1", "status": "waiting", "generation": 3,
                    "correlation_id": CTX, "graph": [act()], "escalation": act(),
                    "stages": [{"stage_id": "implement", "state": "running",
                                "role": "coder", "failure": act(), "document_id": CTX}],
                    "outputs": {"implement": {"checkpoint_id": "cp-1", "head": "abc",
                                              "worktree_path": worktree(),
                                              "pending_review": {"verdict": "request_changes",
                                                  "issues": [{"id": "i-1", "severity": "blocking",
                                                      "description": format!("Fix {}", path())}], "evidence": {"run_commands": [COMMAND],
                                                  "excerpts": [{"file": path()}]}}},
                                "done_evidence": {"commands": [COMMAND], "cwd": path()},
                                "note": format!("token {tok}")},
                    "completion_check": {"verdict": "not_finished", "checks": [{
                        "id": "tests", "ok": false, "open": [path()],
                        "reason": format!("{} failed under {}", path(), home())}]},
                    "review_history": [act()], "pending_tasks": [act()],
                }),
            ),
            (
                "diff.read",
                json!({
                    "checkpoint_id": "cp-1", "layout": "unified",
                    "attribution": {"by": HOST}, "segments": [{"repo": path()}],
                    "files": [{"path": "src/lib.rs", "old_oid": CTX, "new_mode": "100644",
                               "hunks": [{"old_start": 1, "old_lines": 1, "new_start": 1,
                                          "new_lines": 2, "section": "fn main",
                                          "rows": [{"kind": "add", "old_line": null,
                                                    "new_line": 2,
                                                    "text": format!("let t = \"{tok}\";")}]}]}],
                    "next_cursor": {"file": 1, "hunk": 0, "row": 0},
                }),
            ),
            (
                "quota.read",
                json!({
                    "accounts": [{
                        "instance_id": "work", "credential_generation": 4,
                        "unavailable": {"reason": "cannot_run", "code": COMMAND},
                        "projection": {"account": format!("me {tok}"), "provider": "Claude",
                                       "credentialGeneration": 4, "models": [HOST],
                                       "billing": act()},
                        "windows": [{"kind": "session", "window_duration_mins": 300,
                                     "used_percent": 12.5, "provenance": act()}],
                        "runtime": act(),
                    }],
                    "cost": {"currency": "USD",
                             "totals": {"actual_usd": {"micros": 10, "usd": "0.00"}},
                             "budgets": [act()], "reservations": [act()]},
                }),
            ),
            (
                // A chat turn: the Orchestrator's reply, and the raw results of the tools it ran.
                "orc.prompt",
                json!({
                    "message_id": "m-1", "reply_id": "m-2", "replayed": false,
                    "reply": format!("I read {}", path()),
                    "tool_results": [{"tool": "workflow.status",
                                      "result": {"graph": [act()], "escalation": act(),
                                                 "coding": {"run_id": "r-1"}}},
                                     {"tool": "document.lineage", "result": {"text": CTX}}],
                    "orc": {"cwd": path(), "state": act()}, "proposal": act(),
                }),
            ),
            (
                "orc.steer",
                json!({"thread_id": "t-1", "message_id": "m-3", "mode": "steer",
                       "delivered": true, "work_state": "working", "sender": act(),
                       "text": COMMAND}),
            ),
            (
                "orc.stop",
                json!({"thread_id": "t-1", "mode": "interrupt", "outcome": "restarted",
                       "generation": 3, "superseded_attempts": 1, "message_id": null,
                       "detail": act()}),
            ),
            (
                "task.respond",
                json!({"resumed": true, "task": {
                    "task_id": "k-1", "kind": "action", "state": "resolved", "revision": 3,
                    "resolved_by": "device:d-1", "title": format!("Approve {tok}"),
                    "subject": {"candidates": [COMMAND], "open": [path()]},
                    "response": act(), "bookmark_id": CTX,
                }}),
            ),
            (
                "peer.message.deliver",
                json!({"message_id": "pm-1", "to_project_id": "p-2", "acked": true,
                       "acked_at": "2026-12-06T00:00:00Z", "state": "delivered",
                       "reply": format!("see {}", path()), "replied_at": null,
                       "duplicate": false}),
            ),
            (
                "peer.message.reply",
                json!({"message_id": "pm-1", "from_computer": HOST, "to_computer": HOST,
                       "to_device_id": CTX, "state": "replied", "reply": COMMAND,
                       "reply_metadata": act(), "retry_count": 0, "replayed": false}),
            ),
            (
                "peer.message.ack",
                json!({"message_id": "pm-1", "from_project_id": "p-1", "remote": act(),
                       "state": "acked", "acked": true, "timed_out": false,
                       "reply": tok, "replayed": true}),
            ),
        ]
    }

    fn assert_nothing_local(method: &str, out: &Value) {
        let text = out.to_string();
        for leaked in [
            HOST,
            &path(),
            &home(),
            USER,
            COMMAND,
            CTX,
            &token(),
            "/var/lib/app.db",
        ] {
            assert!(!text.contains(leaked), "{method} leaked {leaked:?}: {text}");
        }
    }

    /// The local reply of `method`, as is and poisoned at every depth, leaves out every
    /// local-only value on its way to a remote.
    fn assert_leak_free(method: &str) {
        let (_, mut local) = local_replies()
            .into_iter()
            .find(|(m, _)| *m == method)
            .expect("a leak fixture for each remote read");
        assert_nothing_local(method, &reply(method, local.clone()));
        poison(&mut local);
        assert_nothing_local(method, &reply(method, local));
    }

    macro_rules! leak_tests {
        ($($name:ident => $method:literal),* $(,)?) => {
            $(#[test]
            fn $name() {
                assert_leak_free($method);
            })*

            #[test]
            fn every_remote_reply_has_a_leak_test() {
                let tested: BTreeSet<&str> = [$($method),*].into_iter().collect();
                let fixtures: BTreeSet<&str> = local_replies().iter().map(|(m, _)| *m).collect();
                let listed: BTreeSet<&str> = REMOTE_REPLIES.iter().map(|(m, _, _)| *m).collect();
                assert_eq!(tested, listed, "every remote reply needs a leak test here");
                assert_eq!(fixtures, listed, "every remote reply needs a leak fixture here");
            }
        };
    }

    leak_tests! {
        remote_ping_leaks_nothing_local => "remote.ping",
        events_resume_leaks_nothing_local => "events.resume",
        thread_list_leaks_nothing_local => "thread.list",
        thread_read_leaks_nothing_local => "thread.read",
        inbox_list_leaks_nothing_local => "inbox.list",
        workflow_list_leaks_nothing_local => "workflow.list",
        workflow_read_leaks_nothing_local => "workflow.read",
        diff_read_leaks_nothing_local => "diff.read",
        quota_read_leaks_nothing_local => "quota.read",
        orc_prompt_leaks_nothing_local => "orc.prompt",
        orc_steer_leaks_nothing_local => "orc.steer",
        orc_stop_leaks_nothing_local => "orc.stop",
        task_respond_leaks_nothing_local => "task.respond",
        peer_message_deliver_leaks_nothing_local => "peer.message.deliver",
        peer_message_reply_leaks_nothing_local => "peer.message.reply",
        peer_message_ack_leaks_nothing_local => "peer.message.ack",
    }

    #[test]
    fn every_remote_method_has_a_reply_shape_or_is_answered_by_saqr() {
        let gateway: BTreeSet<&str> = tamma_saqr::allowlist::REMOTE_METHODS
            .iter()
            .map(|(m, _)| *m)
            .collect();
        let mut decided: Vec<&str> = REMOTE_REPLIES
            .iter()
            .map(|(m, _, _)| *m)
            .chain(ANSWERED_BY_SAQR.iter().map(|(m, _)| *m))
            .chain(tamma_saqr::allowlist::PROJECTED_HERE.iter().copied())
            .collect();
        decided.sort_unstable();
        let unique: BTreeSet<&str> = decided.iter().copied().collect();
        assert_eq!(unique.len(), decided.len(), "a method is listed twice");
        assert_eq!(
            gateway, unique,
            "each remote method needs a kind and field allowlist in REMOTE_REPLIES, a field \
             allowlist in tamma_saqr (PROJECTED_HERE), or a reason in ANSWERED_BY_SAQR"
        );
    }

    /// `device.list` leaves through `tamma_saqr`'s own named-field allowlist: no key
    /// material, peer route or field a later change adds to the local row.
    #[test]
    fn device_list_leaks_nothing_local() {
        let local = serde_json::json!({
            "hostName": "This computer",
            "devices": [{
                "deviceId": "dev-1", "label": "Phone", "platform": "ios", "status": "active",
                "approvedAt": 1, "lastSeenAt": 2,
                "jkt": "thumbprint", "noiseFingerprint": "fingerprint",
                "peerRoute": "ws://192.168.1.20:47321/saqr", "remoteHostId": "host-2",
                "repo_path": "/home/dev/secret-project",
            }],
        });
        let out = tamma_saqr::allowlist::device_list_reply(&local);
        let text = out.to_string();
        for leak in [
            "peerRoute",
            "jkt",
            "noiseFingerprint",
            "192.168",
            "repo_path",
            "host-2",
        ] {
            assert!(!text.contains(leak), "{leak} in {text}");
        }
        assert_eq!(out["devices"][0]["label"], "Phone");
        assert_eq!(out["hostName"], "This computer");
        assert!(!ANSWERED_BY_SAQR.iter().any(|(m, _)| *m == "device.list"));
    }

    #[test]
    fn a_method_that_can_be_held_offline_is_a_write_with_an_acknowledgement() {
        for (method, delivery) in tamma_saqr::allowlist::REMOTE_METHODS {
            if *delivery == tamma_saqr::allowlist::Delivery::Holdable {
                assert!(is_write(method), "{method}");
            }
        }
        assert!(!is_write("thread.read") && !is_write("device.list"));
    }

    #[test]
    fn what_the_shipped_remote_screens_read_survives() {
        let replies: std::collections::HashMap<_, _> = local_replies().into_iter().collect();
        let out = |m: &str| reply(m, replies[m].clone());

        let threads = out("thread.list");
        let row = &threads["threads"][0];
        // iOS drops a thread whose `parent_thread_id` is absent rather than null.
        assert_eq!(row.get("parent_thread_id"), Some(&Value::Null));
        assert_eq!(row["title"], "Fix login [REDACTED]");
        assert_eq!(row["task"], "Fix the login page");
        assert_eq!(row["branch"], "fix/login");
        assert_eq!(row["last_error_code"], "PROVIDER.QUOTA.EXHAUSTED");
        assert!(row.get("repo_path").is_none() && row.get("options").is_none());

        let read = out("thread.read");
        assert_eq!(
            read["thread"],
            json!({"thread_id": "t-1", "work_state": "failed", "task": "Fix the login page",
                   "last_error": "auth failed [REDACTED] in src/lib.rs, log at ~/tmp/x.log, see <outside project>",
                   "last_error_code": "THREAD.FAILED",
                   "autonomy_level": 40})
        );
        assert_eq!(
            read["messages"],
            json!([{"message_id": "m-1", "state": "delivered", "text": "Hello", "body": "Hello",
                    "sender_thread_id": "t-9", "sender_attempt_id": "a-9", "hop": 1}])
        );
        assert_eq!(
            read["outputs"],
            json!([{"output_id": 3, "kind": "act", "payload": {}},
                   {"output_id": 4, "payload": {"text": "Done"}},
                   {"output_id": 5, "payload": "Plain"},
                   {"output_id": 6, "kind": "review", "payload": {"verdict": "approve",
                    "findings": [{"severity": "minor", "description": "src/lib.rs leaks"}]}}])
        );
        assert_eq!(read["children"][0]["role_id"], "coder");
        for local in ["notices", "context", "approvals", "cleanup"] {
            assert!(read.get(local).is_none(), "{local}");
        }

        let inbox = out("inbox.list");
        assert_eq!(
            inbox["tasks"][0]["subject"],
            json!({"kind": "diff", "revision": "abc"})
        );
        assert_eq!(inbox["tasks"][0]["revision"], 2);
        // Android's vote buttons and dial on an agent's question card.
        assert_eq!(
            inbox["tasks"][1]["subject"],
            json!({"kind": "help", "dial": 40,
                   "options": [{"id": "a", "label": "Keep it", "recommended": true}]})
        );
        assert_eq!(inbox["tasks"][1]["summary"], "Which of [context]?");
        // Outside every known project: under the home folder, then outside it.
        assert_eq!(
            inbox["tasks"][0]["reason"],
            "Push ~/Code/secret-repo to <outside project>"
        );

        let run = out("workflow.read");
        assert_eq!(
            run["outputs"],
            json!({"implement": {"checkpoint_id": "cp-1", "head": "abc",
                   "pending_review": {"verdict": "request_changes", "issues": [
                       {"id": "i-1", "severity": "blocking", "description": "Fix ~/Code/secret-repo/src/main.rs"}]}}})
        );
        assert_eq!(
            run["completion_check"],
            json!({"verdict": "not_finished", "checks": [
                {"id": "tests", "ok": false, "reason": "~/Code/secret-repo/src/main.rs failed under ~"}]})
        );
        assert_eq!(
            run["stages"],
            json!([{"stage_id": "implement", "state": "running"}])
        );
        assert_eq!(run["generation"], 3);

        let diff = out("diff.read");
        assert_eq!(
            diff["files"][0]["hunks"][0]["rows"][0]["text"],
            "let t = \"[REDACTED]\";"
        );
        assert_eq!(diff["next_cursor"], json!({"file": 1, "hunk": 0, "row": 0}));

        let quota = out("quota.read");
        let account = &quota["accounts"][0];
        assert!(
            account.get("unavailable").is_none(),
            "an object is not a scalar"
        );
        assert_eq!(
            account["projection"],
            json!({"account": "me [REDACTED]", "provider": "Claude"})
        );
        assert_eq!(account["windows"][0]["window_duration_mins"], 300);
        assert_eq!(
            quota["cost"],
            json!({"totals": {"actual_usd": {"micros": 10, "usd": "0.00"}}})
        );

        let events = out("events.resume");
        assert_eq!(
            events,
            json!({"seq": 9, "storeId": "s-1", "snapshot": false, "hasMore": false,
                   "events": [{"seq": 9, "type": "THREAD.MESSAGE.APPENDED",
                               "subject": {"kind": "thread", "id": "t-1"}}]})
        );
        assert_eq!(out("remote.ping"), json!({"ok": true}));
    }

    #[test]
    fn a_reply_that_is_not_an_object_reaches_a_remote_as_an_empty_one() {
        assert_eq!(reply("thread.list", json!([path()])), json!({}));
    }

    #[test]
    fn a_method_with_no_allowlist_gets_an_empty_reply() {
        let local = json!({"work_state": "working", "cwd": path()});
        assert_eq!(reply("device.list", local.clone()), json!({}));
        assert_eq!(reply("thread.delete", local), json!({}));
    }

    #[test]
    fn a_value_of_the_wrong_kind_is_left_out() {
        let none = LocalPaths::new(Vec::new(), &[]);
        let object = json!({"path": path()});
        // A scalar never carries an object or a list.
        assert_eq!(project(&object, &Scalar, &none), None);
        assert_eq!(project(&json!([path()]), &Scalar, &none), None);
        // A list is only a list, and its items of the wrong kind drop out.
        assert_eq!(project(&object, &List(&Scalar), &none), None);
        assert_eq!(
            project(&json!(["a", {"p": path()}, 2]), &List(&Scalar), &none),
            Some(json!(["a", 2]))
        );
        // Neither side of an `Either` matches a list.
        let payload = Either(&Fields(&[("text", Scalar)]), &Scalar);
        assert_eq!(project(&json!([path()]), &payload, &none), None);
        let out = reply(
            "thread.read",
            json!({"outputs": [{"output_id": 1, "payload": [path()]}]}),
        );
        assert_eq!(out, json!({"outputs": [{"output_id": 1}]}));
    }

    #[test]
    fn a_context_reference_in_kept_text_is_replaced() {
        assert_eq!(
            redact(&format!("see {CTX}, and ({CTX}) then ctx:v1:. Or {CTX}?")),
            "see [context], and ([context]) then [context]. Or [context]?"
        );
        let out = reply(
            "thread.list",
            json!({"threads": [{"thread_id": "t-1", "title": format!("From {CTX} today")}]}),
        );
        assert_eq!(out["threads"][0]["title"], "From [context] today");
    }

    #[test]
    fn a_write_reply_is_its_acknowledgement() {
        let replies: std::collections::HashMap<_, _> = local_replies().into_iter().collect();
        let out = |m: &str| reply(m, replies[m].clone());
        assert_eq!(
            out("orc.prompt"),
            json!({"message_id": "m-1", "reply_id": "m-2", "replayed": false})
        );
        assert_eq!(
            out("orc.steer"),
            json!({"thread_id": "t-1", "message_id": "m-3", "mode": "steer",
                   "delivered": true, "work_state": "working"})
        );
        assert_eq!(
            out("orc.stop"),
            json!({"thread_id": "t-1", "mode": "interrupt", "outcome": "restarted",
                   "message_id": null})
        );
        assert_eq!(
            out("task.respond"),
            json!({"resumed": true, "task": {"task_id": "k-1", "kind": "action",
                   "state": "resolved", "revision": 3, "resolved_by": "device:d-1"}})
        );
        assert_eq!(
            out("peer.message.ack"),
            json!({"message_id": "pm-1", "state": "acked", "acked": true, "replayed": true})
        );
    }

    #[test]
    fn a_path_inside_a_project_becomes_relative_to_it() {
        let paths = LocalPaths::new(vec![repo(), format!("{}/", home())], &[&home()]);
        assert_eq!(
            paths.scrub(&format!("cannot open {} (in {}).", path(), repo())),
            "cannot open src/main.rs (in .)."
        );
        // A worktree inside the repository is the longer, closer root.
        let worktree = format!("{}/.tamma/wt-1", repo());
        let paths = LocalPaths::new(vec![repo(), worktree.clone()], &[&home()]);
        assert_eq!(paths.scrub(&format!("{worktree}/a.rs")), "a.rs");
        // A folder whose name only starts with the project's is another folder.
        assert_eq!(
            paths.scrub(&format!("{}2/a.rs", repo())),
            "~/Code/secret-repo2/a.rs"
        );
        // A home folder or a drive given as a project would make everything relative.
        assert_eq!(
            LocalPaths::new(vec!["/".into(), "C:\\".into()], &[]).roots,
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_path_outside_every_project_loses_the_home_folder_and_user_name() {
        let paths = LocalPaths::new(vec![repo()], &[&home()]);
        let out = paths.scrub(&format!(
            "read {}/.ssh/config, wrote '/var/tmp/x.log', see https://example.com/a/b and src/lib.rs",
            home()
        ));
        assert_eq!(
            out,
            "read ~/.ssh/config, wrote '<outside project>', see https://example.com/a/b and src/lib.rs"
        );
        // Another user's home is a home too.
        let other = ["", "home", "alice", "notes.md"].join("/");
        assert_eq!(paths.scrub(&other), "~/notes.md");
        assert!(!paths.scrub(&home()).contains(USER));
    }

    #[test]
    fn windows_paths_follow_the_same_rule() {
        let home = ["C:", "Users", USER].join("\\");
        let project = format!("{home}\\Code\\shop");
        let paths = LocalPaths::new(vec![project], &[&home]);
        let text = format!(
            "at c:/users/{USER}/code/shop/src/a.rs: and {home}\\AppData\\x.log, D:\\tmp\\y and \\\\server\\share\\f"
        );
        let out = paths.scrub(&text);
        assert!(!out.contains(USER), "{out}");
        assert!(out.starts_with("at src/a.rs: and ~"), "{out}");
        assert!(
            out.ends_with("x.log, <outside project> and <outside project>"),
            "{out}"
        );
    }

    #[test]
    fn a_thread_failure_code_is_kept_only_as_a_closed_code() {
        for code in [
            "THREAD.FAILED",
            "PROVIDER_FAILOVER.CHAIN.EXHAUSTED",
            "PROVIDER.QUOTA.EXHAUSTED",
            "THREAD.TURN_BUDGET_EXHAUSTED",
        ] {
            let read = reply("thread.read", json!({"thread": {"last_error_code": code}}));
            assert_eq!(read, json!({"thread": {"last_error_code": code}}));
            let list = reply(
                "thread.list",
                json!({"threads": [{"last_error_code": code}]}),
            );
            assert_eq!(list, json!({"threads": [{"last_error_code": code}]}));
        }
        let read = reply("thread.read", json!({"thread": {"last_error_code": null}}));
        assert_eq!(read, json!({"thread": {"last_error_code": null}}));
        // Free text, a path, a token, a lowercase or over-long name, or any other JSON kind is
        // left out: the field never carries anything a phone could show as prose.
        let long = format!("THREAD.{}", "X".repeat(80));
        for leak in [
            json!(format!("auth failed in {}/src/lib.rs", repo())),
            json!(token()),
            json!("thread.failed"),
            json!("THREAD.FAILED: see /etc/hosts"),
            json!("THREAD..FAILED"),
            json!(".THREAD"),
            json!("1THREAD"),
            json!("THREAD"),
            json!("AKIAIOSFODNN7EXAMPLE"),
            json!("AWS.AKIAIOSFODNN7EXAMPLE"),
            json!(""),
            json!(long),
            json!(-32004),
            json!(true),
            json!({"code": "THREAD.FAILED"}),
            json!(["THREAD.FAILED"]),
        ] {
            let read = reply(
                "thread.read",
                json!({"thread": {"thread_id": "t-1", "last_error_code": leak}}),
            );
            assert_eq!(read, json!({"thread": {"thread_id": "t-1"}}), "{leak}");
            let list = reply(
                "thread.list",
                json!({"threads": [{"thread_id": "t-1", "last_error_code": leak}]}),
            );
            assert_eq!(list, json!({"threads": [{"thread_id": "t-1"}]}), "{leak}");
        }
    }

    #[test]
    fn prose_that_is_neither_text_nor_null_is_left_out() {
        let out = reply(
            "thread.read",
            json!({"thread": {"thread_id": "t-1", "last_error": {"path": path()}}}),
        );
        assert_eq!(out, json!({"thread": {"thread_id": "t-1"}}));
        let out = reply("thread.read", json!({"thread": {"last_error": null}}));
        assert_eq!(out, json!({"thread": {"last_error": null}}));
    }

    /// Free text holding this computer's home folder, another user's Windows home, a path inside
    /// the thread's project and a token: what an agent or a person may write in any field.
    fn probe() -> String {
        let windows = ["C:", "Users", "probeuser", "secret", "a.txt"].join("\\");
        format!(
            "see {}/Documents/notes.txt, {}/src/a.rs, {windows} and {}",
            home(),
            repo(),
            token()
        )
    }

    /// The field at `pointer` of the projected `local` reply holds the probe with its paths
    /// rewritten and its token redacted, never as written.
    fn assert_prose(local: Value, pointer: &str) {
        let out = reply("thread.read", local);
        let text = out
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{pointer} missing: {out}"));
        for raw in [home().as_str(), USER, "probeuser", "C:\\", &token()] {
            assert!(!text.contains(raw), "{pointer} kept {raw:?}: {text}");
        }
        for rewritten in ["~/Documents/notes.txt", " src/a.rs,", "[REDACTED]"] {
            assert!(
                text.contains(rewritten),
                "{pointer} lacks {rewritten:?}: {text}"
            );
        }
    }

    macro_rules! prose_tests {
        ($($name:ident: $pointer:literal => $local:expr),* $(,)?) => {
            $(#[test]
            fn $name() {
                assert_prose($local, $pointer);
            })*
        };
    }

    prose_tests! {
        thread_title_is_prose: "/thread/title" =>
            json!({"thread": {"repo_path": repo(), "title": probe()}}),
        thread_task_is_prose: "/thread/task" =>
            json!({"thread": {"repo_path": repo(), "task": probe()}}),
        thread_summary_is_prose: "/thread/summary" =>
            json!({"thread": {"repo_path": repo(), "summary": probe()}}),
        thread_base_ref_is_prose: "/thread/base_ref" =>
            json!({"thread": {"repo_path": repo(), "base_ref": probe()}}),
        thread_branch_is_prose: "/thread/branch" =>
            json!({"thread": {"repo_path": repo(), "branch": probe()}}),
        thread_last_error_is_prose: "/thread/last_error" =>
            json!({"thread": {"repo_path": repo(), "last_error": probe()}}),
        message_body_is_prose: "/messages/0/body" =>
            json!({"thread": {"repo_path": repo()}, "messages": [{"body": probe()}]}),
        message_text_is_prose: "/messages/0/text" =>
            json!({"thread": {"repo_path": repo()}, "messages": [{"text": probe()}]}),
        message_sender_title_is_prose: "/messages/0/sender_thread_title" =>
            json!({"thread": {"repo_path": repo()}, "messages": [{"sender_thread_title": probe()}]}),
        attempt_state_is_prose: "/attempts/0/state" =>
            json!({"thread": {"repo_path": repo()}, "attempts": [{"state": probe()}]}),
        output_text_is_prose: "/outputs/0/payload/text" =>
            json!({"thread": {"repo_path": repo()}, "outputs": [{"payload": {"text": probe()}}]}),
        output_summary_is_prose: "/outputs/0/payload/summary" =>
            json!({"thread": {"repo_path": repo()}, "outputs": [{"payload": {"summary": probe()}}]}),
        output_message_is_prose: "/outputs/0/payload/message" =>
            json!({"thread": {"repo_path": repo()}, "outputs": [{"payload": {"message": probe()}}]}),
        output_string_payload_is_prose: "/outputs/0/payload" =>
            json!({"thread": {"repo_path": repo()}, "outputs": [{"payload": probe()}]}),
        review_verdict_is_prose: "/outputs/0/payload/verdict" =>
            json!({"thread": {"repo_path": repo()}, "outputs": [{"payload": {"verdict": probe()}}]}),
        finding_file_is_prose: "/outputs/0/payload/findings/0/file" =>
            json!({"thread": {"repo_path": repo()},
                   "outputs": [{"payload": {"findings": [{"file": probe()}]}}]}),
        finding_message_is_prose: "/outputs/0/payload/findings/0/message" =>
            json!({"thread": {"repo_path": repo()},
                   "outputs": [{"payload": {"findings": [{"message": probe()}]}}]}),
        finding_title_is_prose: "/outputs/0/payload/findings/0/title" =>
            json!({"thread": {"repo_path": repo()},
                   "outputs": [{"payload": {"findings": [{"title": probe()}]}}]}),
        finding_description_is_prose: "/outputs/0/payload/findings/0/description" =>
            json!({"thread": {"repo_path": repo()},
                   "outputs": [{"payload": {"findings": [{"description": probe()}]}}]}),
        finding_id_is_prose: "/outputs/0/payload/findings/0/id" =>
            json!({"thread": {"repo_path": repo()},
                   "outputs": [{"payload": {"findings": [{"id": probe()}]}}]}),
        finding_severity_is_prose: "/outputs/0/payload/findings/0/severity" =>
            json!({"thread": {"repo_path": repo()},
                   "outputs": [{"payload": {"findings": [{"severity": probe()}]}}]}),
        finding_line_is_prose: "/outputs/0/payload/findings/0/line" =>
            json!({"thread": {"repo_path": repo()},
                   "outputs": [{"payload": {"findings": [{"line": probe()}]}}]}),
    }

    #[test]
    fn a_finding_keeps_a_numeric_line_and_one_with_no_named_field_is_left_out() {
        let out = reply(
            "thread.read",
            json!({"outputs": [{"payload": {"findings": [
                {"line": 12, "severity": "minor"},
                {"patch": path(), "context": CTX},
            ]}}]}),
        );
        assert_eq!(
            out["outputs"][0]["payload"]["findings"],
            json!([{"line": 12, "severity": "minor"}])
        );
    }

    /// Free text an agent or a person may write in any string field: a path under this
    /// computer's home folder and another user's Windows home. No token, so a field kept as
    /// written by [`Shape::Scalar`] comes back unchanged.
    fn sweep_probe() -> String {
        let windows = ["C:", "Users", "probeuser", "a.txt"].join("\\");
        format!("see {}/notes.txt and {windows}", home())
    }

    /// How many [`Shape::Either`] nodes `shape` holds, counting both branches of each.
    fn eithers(shape: &Shape) -> usize {
        match shape {
            Scalar | Prose | Code => 0,
            List(item) => eithers(item),
            Fields(fields) | NonEmptyFields(fields) | Keyed(fields) => {
                fields.iter().map(|(_, s)| eithers(s)).sum()
            }
            Either(first, other) => 1 + eithers(first) + eithers(other),
        }
    }

    /// A local reply with the probe in every string leaf `shape` names.
    ///
    /// Every [`Shape::Either`] has a fixed index (pre-order, over both branches), counted in
    /// `next`; it is filled by its second shape when its bit in `flipped` is set and by its first
    /// otherwise. Filling every `flipped` below `1 << eithers(shape)` reaches every branch at
    /// every depth, including an `Either` inside another's first branch.
    fn fill(shape: &Shape, flipped: u64, next: &mut usize) -> Value {
        match shape {
            Scalar | Prose | Code => json!(sweep_probe()),
            List(item) => json!([fill(item, flipped, next)]),
            Fields(fields) | NonEmptyFields(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(k, s)| ((*k).to_owned(), fill(s, flipped, next)))
                    .collect(),
            ),
            Keyed(fields) => json!({"key": fill(&Fields(fields), flipped, next)}),
            Either(first, other) => {
                let index = *next;
                *next += 1;
                if flipped & (1 << index) == 0 {
                    let v = fill(first, flipped, next);
                    *next += eithers(other);
                    v
                } else {
                    *next += eithers(first);
                    fill(other, flipped, next)
                }
            }
        }
    }

    /// Every leaf of `method`'s reply, projected by `shape`, still equal to the probe for some
    /// choice of [`Shape::Either`] branches, as `method/pointer`.
    fn kept_as_written(method: &str, shape: &Shape) -> BTreeSet<String> {
        let n = eithers(shape);
        assert!(
            n < 16,
            "{method}: {n} Either nodes is too many to fill every combination"
        );
        let mut kept = BTreeSet::new();
        for flipped in 0..1u64 << n {
            let local = fill(shape, flipped, &mut 0);
            let projected =
                project(&local, shape, &paths().with_reply_roots(&local)).unwrap_or_default();
            let mut out = BTreeSet::new();
            unchanged(&projected, "", &mut out);
            kept.extend(out.into_iter().map(|p| format!("{method}{p}")));
        }
        kept
    }

    /// The JSON pointer (list indexes as `*`) of every string in `v` still equal to the probe.
    fn unchanged(v: &Value, at: &str, out: &mut BTreeSet<String>) {
        match v {
            Value::String(s) if *s == sweep_probe() => {
                out.insert(at.to_owned());
            }
            Value::Array(items) => items
                .iter()
                .for_each(|i| unchanged(i, &format!("{at}/*"), out)),
            Value::Object(obj) => obj
                .iter()
                .for_each(|(k, v)| unchanged(v, &format!("{at}/{k}"), out)),
            _ => {}
        }
    }

    /// Free text a remote receives as written (credentials still redacted), each with the reason
    /// it is not [`Shape::Prose`].
    const RAW_FREE_TEXT: &[(&str, &str)] = &[
        (
            "quota.read/accounts/*/projection/account",
            "the account's own label: it goes only to the person's own paired device, and it is \
             what the Usage screen shows",
        ),
        (
            "diff.read/files/*/hunks/*/rows/*/text",
            "the code the diff screen exists to show; rewriting a path in it would corrupt the code",
        ),
        (
            "diff.read/files/*/hunks/*/section",
            "the hunk header the diff screen shows, code like the rows",
        ),
    ];

    /// The other string leaves of any remote reply that may leave exactly as written: ids,
    /// states, closed codes, counts, timestamps and flags. Every other string is
    /// [`Shape::Prose`] or in [`RAW_FREE_TEXT`] with its reason. A field added as a raw
    /// [`Shape::Scalar`] fails the sweep until it is named in one of them or made prose.
    const RAW_LEAVES: &[(&str, &[&str])] = &[
        ("remote.ping", &["/ok"]),
        (
            "events.resume",
            &[
                "/events/*/seq",
                "/events/*/subject/id",
                "/events/*/subject/kind",
                "/events/*/type",
                "/hasMore",
                "/seq",
                "/snapshot",
                "/storeId",
            ],
        ),
        (
            "thread.list",
            &[
                "/threads/*/parent_thread_id",
                "/threads/*/project_id",
                "/threads/*/requires_approval",
                "/threads/*/root_workflow_id",
                "/threads/*/thread_id",
                "/threads/*/work_state",
            ],
        ),
        (
            "thread.read",
            &[
                "/attempts/*/attempt_id",
                "/attempts/*/finished_at",
                "/attempts/*/generation",
                "/attempts/*/model_id",
                "/attempts/*/ordinal",
                "/attempts/*/provider_instance_id",
                "/attempts/*/requested_model",
                "/attempts/*/started_at",
                "/attempts/*/switched_from",
                "/attempts/*/tokens",
                "/children/*/role_id",
                "/children/*/thread_id",
                "/children/*/work_state",
                "/messages/*/created_at",
                "/messages/*/hop",
                "/messages/*/kind",
                "/messages/*/message_id",
                "/messages/*/mode",
                "/messages/*/ordinal",
                "/messages/*/sender_attempt_id",
                "/messages/*/sender_kind",
                "/messages/*/sender_thread_id",
                "/messages/*/state",
                "/messages/*/thread_id",
                "/outputs/*/attempt_id",
                "/outputs/*/created_at",
                "/outputs/*/kind",
                "/outputs/*/output_id",
                "/thread/autonomy_level",
                "/thread/cancel_fenced",
                "/thread/created_at",
                "/thread/depth",
                "/thread/family",
                "/thread/fork_of",
                "/thread/fork_point",
                "/thread/generation",
                "/thread/kind",
                "/thread/model_id",
                "/thread/panel_id",
                "/thread/parent_thread_id",
                "/thread/project_id",
                "/thread/provider_instance_id",
                "/thread/requires_approval",
                "/thread/role_id",
                "/thread/root_thread_id",
                "/thread/root_workflow_id",
                "/thread/status",
                "/thread/target_instance_id",
                "/thread/thread_id",
                "/thread/tokens",
                "/thread/turns",
                "/thread/updated_at",
                "/thread/work_state",
                "/thread/workspace_mode",
                "/thread/workspace_state",
                "/thread/worktree_id",
            ],
        ),
        (
            "inbox.list",
            &[
                "/pending_count",
                "/tasks/*/action_key",
                "/tasks/*/age_ms",
                "/tasks/*/created_at",
                "/tasks/*/kind",
                "/tasks/*/project_id",
                "/tasks/*/resolved_by",
                "/tasks/*/revision",
                "/tasks/*/severity",
                "/tasks/*/state",
                "/tasks/*/subject/accept_as_is",
                "/tasks/*/subject/confirm_completion",
                "/tasks/*/subject/dial",
                "/tasks/*/subject/failed_checks/*",
                "/tasks/*/subject/kind",
                "/tasks/*/subject/needs_confirmation",
                "/tasks/*/subject/options/*/id",
                "/tasks/*/subject/options/*/recommended",
                "/tasks/*/subject/revision",
                "/tasks/*/task_id",
                "/tasks/*/updated_at",
                "/tasks/*/workflow_id",
            ],
        ),
        (
            "workflow.list",
            &[
                "/definitions/*/id",
                "/workflows/*/definition_id",
                "/workflows/*/issue_id",
                "/workflows/*/project_id",
                "/workflows/*/stage",
                "/workflows/*/status",
                "/workflows/*/workflow_id",
            ],
        ),
        (
            "workflow.read",
            &[
                "/completion_check/checks/*/id",
                "/completion_check/checks/*/ok",
                "/definition_id",
                "/generation",
                "/issue_id",
                "/outputs/key/checkpoint_id",
                "/outputs/key/checks/*/id",
                "/outputs/key/checks/*/ok",
                "/outputs/key/head",
                "/outputs/key/pending_review_id",
                "/outputs/key/target",
                "/project_id",
                "/stages/*/kind",
                "/stages/*/stage_id",
                "/stages/*/state",
                "/status",
                "/workflow_id",
            ],
        ),
        (
            "diff.read",
            &[
                "/checkpoint_id",
                "/files/*/hunks/*/new_lines",
                "/files/*/hunks/*/new_start",
                "/files/*/hunks/*/old_lines",
                "/files/*/hunks/*/old_start",
                "/files/*/hunks/*/rows/*/kind",
                "/files/*/hunks/*/rows/*/new_line",
                "/files/*/hunks/*/rows/*/old_line",
                "/next_cursor/file",
                "/next_cursor/hunk",
                "/next_cursor/row",
            ],
        ),
        (
            "quota.read",
            &[
                "/accounts/*/instance_id",
                "/accounts/*/projection/provider",
                "/accounts/*/unavailable",
                "/accounts/*/windows/*/kind",
                "/accounts/*/windows/*/resets_at_ms",
                "/accounts/*/windows/*/used_percent",
                "/accounts/*/windows/*/window_duration_mins",
                "/cost/totals/actual_usd/micros",
                "/cost/totals/actual_usd/usd",
                "/cost/totals/estimated_usd/micros",
                "/cost/totals/estimated_usd/usd",
                "/cost/totals/imputed_subscription_value_usd/micros",
                "/cost/totals/imputed_subscription_value_usd/usd",
            ],
        ),
        (
            "orc.prompt",
            &[
                "/delivered",
                "/message_id",
                "/mode",
                "/outcome",
                "/replayed",
                "/reply_id",
                "/requested_mode",
                "/state",
                "/thread_id",
                "/work_state",
            ],
        ),
        (
            "orc.steer",
            &[
                "/delivered",
                "/message_id",
                "/mode",
                "/outcome",
                "/requested_mode",
                "/state",
                "/thread_id",
                "/work_state",
            ],
        ),
        (
            "orc.stop",
            &[
                "/delivered",
                "/message_id",
                "/mode",
                "/outcome",
                "/requested_mode",
                "/state",
                "/thread_id",
                "/work_state",
            ],
        ),
        (
            "task.respond",
            &[
                "/resumed",
                "/task/kind",
                "/task/resolved_by",
                "/task/revision",
                "/task/state",
                "/task/task_id",
            ],
        ),
        (
            "peer.message.deliver",
            &[
                "/acked",
                "/acked_at",
                "/duplicate",
                "/message_id",
                "/project_id",
                "/replayed",
                "/replied_at",
                "/state",
                "/to_project_id",
            ],
        ),
        (
            "peer.message.reply",
            &[
                "/acked",
                "/acked_at",
                "/duplicate",
                "/message_id",
                "/project_id",
                "/replayed",
                "/replied_at",
                "/state",
                "/to_project_id",
            ],
        ),
        (
            "peer.message.ack",
            &[
                "/acked",
                "/acked_at",
                "/duplicate",
                "/message_id",
                "/project_id",
                "/replayed",
                "/replied_at",
                "/state",
                "/to_project_id",
            ],
        ),
    ];

    #[test]
    fn only_the_named_raw_leaves_of_any_reply_keep_a_path_as_written() {
        let raw: BTreeSet<String> = RAW_LEAVES
            .iter()
            .flat_map(|(m, ps)| ps.iter().map(move |p| format!("{m}{p}")))
            .collect();
        let raw: BTreeSet<String> = raw
            .into_iter()
            .chain(RAW_FREE_TEXT.iter().map(|(leaf, _)| (*leaf).to_owned()))
            .collect();
        let kept: BTreeSet<String> = REMOTE_REPLIES
            .iter()
            .flat_map(|(method, _, shape)| kept_as_written(method, shape))
            .collect();
        let unexpected: Vec<_> = kept.difference(&raw).collect();
        assert!(
            unexpected.is_empty(),
            "free text kept as written: {unexpected:#?}"
        );
        let stale: Vec<_> = raw.difference(&kept).collect();
        assert!(
            stale.is_empty(),
            "named raw leaves that no longer exist: {stale:#?}"
        );
    }

    /// A raw fallback nested in another `Either`'s first branch, the review's example of a
    /// mutation a sweep of "all first" and "all second" passes misses.
    static NESTED_RAW: Shape = Either(&Fields(&[("title", Either(&Fields(&[]), &Scalar))]), &Prose);

    #[test]
    fn the_sweep_reaches_a_raw_leaf_inside_an_either_in_another_eithers_first_branch() {
        assert_eq!(eithers(&NESTED_RAW), 2);
        assert_eq!(
            kept_as_written("probe", &NESTED_RAW),
            BTreeSet::from(["probe/title".to_owned()])
        );
    }

    #[test]
    fn another_users_home_shorthand_and_an_scp_path_lose_the_name_and_the_path() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        assert_eq!(
            paths.scrub("read ~probeuser/notes.txt, ~probeuser and ~/ok"),
            "read ~/notes.txt, ~ and ~/ok"
        );
        assert_eq!(
            paths.scrub("copied with scp me@host:/srv/data/a.db then 10:30"),
            "copied with scp me@host:<outside project> then 10:30"
        );
        // A tilde that is not a home shorthand stays.
        assert_eq!(paths.scrub("about ~5 files, a~b"), "about ~5 files, a~b");
    }

    #[test]
    fn another_users_percent_encoded_home_loses_the_name() {
        let paths = LocalPaths::new(vec![repo()], &[&home()]);
        let unix = ["", "Users", "probeuser", "notes.txt"].join("%2F");
        let windows = ["C%3A", "Users", "probeuser", "a.txt"].join("%5C");
        let out = paths.scrub(&format!("opened {unix} and {windows}\tthen a%2Fb"));
        assert!(!out.contains("probeuser"), "{out}");
        // `a%2Fb` falls in the rewritten window of the first path, so it is shown decoded.
        assert_eq!(out, "opened ~/notes.txt and ~\\a.txt\tthen a/b");
        assert_eq!(paths.scrub("then a%2Fb"), "then a%2Fb");
        // This computer's own project, encoded, still becomes relative.
        let encoded = format!("{}/src/a.rs", repo()).replace('/', "%2F");
        assert_eq!(paths.scrub(&encoded), "src/a.rs");
        // Not an encoding: a lone `%`, a bad escape or a sign is read as written.
        assert_eq!(
            paths.scrub("100%2 and %+F and a%zz"),
            "100%2 and %+F and a%zz"
        );
    }

    #[test]
    fn a_percent_encoded_home_loses_the_name_through_every_layer_and_a_bad_escape() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        let cases = [
            // Encoded twice.
            ["", "Users", "probeuser", "x"].join("%252F"),
            // One escape that is not UTF-8 beside the encoded path.
            format!("%FF{}", ["", "Users", "probeuser", "x"].join("%2F")),
            // A home shorthand, with no separator encoded.
            "%7Eprobeuser".to_owned(),
            // An encoded letter inside a file address.
            "file:///%55sers/probeuser/x".to_owned(),
        ];
        for case in cases {
            let out = paths.scrub(&format!("opened {case} today"));
            assert!(!out.contains("probeuser"), "{case} -> {out}");
            assert!(
                out.starts_with("opened ") && out.ends_with(" today"),
                "{out}"
            );
        }
        // A bad escape decodes to U+FFFD, after which a path may start.
        let out = paths.scrub("read x%FF/etc/hosts today");
        assert_eq!(out, format!("read x\u{FFFD}{OUTSIDE_PROJECT} today"));
    }

    #[test]
    fn a_home_behind_any_escape_the_decoder_reads_loses_the_name() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        let parts = ["", "Users", "probeuser", "x"];
        let cases = [
            // JSON `\uXXXX`.
            parts.join("\\u002f"),
            // JSON's escaped solidus, inside quotes.
            format!("\"{}\"", parts.join("\\/")),
            // A C or Python byte escape.
            parts.join("\\x2f"),
            // Encoded backslashes: a rooted Windows path with no drive.
            parts.join("%5C"),
            // A Windows home with JSON's doubled backslashes.
            ["C:", "Users", "probeuser", "x"].join("\\\\"),
        ];
        for case in cases {
            let out = paths.scrub(&format!("opened {case} today"));
            assert!(!out.contains("probeuser"), "{case} -> {out}");
            assert!(
                out.starts_with("opened ") && out.ends_with(" today"),
                "{out}"
            );
        }
        // A rooted backslash path is read only into a home, so prose escapes stay.
        assert_eq!(
            paths.scrub("split on \\n and \\t\\x"),
            "split on \\n and \\t\\x"
        );
    }

    #[test]
    fn an_escaped_windows_home_with_a_space_in_the_name_loses_all_of_it() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        let parts = ["C:", "Users", "probeuser Zork", "x"];
        let cases = [
            parts.join("%5C"),
            parts.join("\\\\"),
            parts.join("\\u005c"),
            parts.join("\\x5c"),
        ];
        for case in cases {
            let out = paths.scrub(&format!("opened {case} today"));
            assert!(
                !out.contains("probeuser") && !out.contains("Zork"),
                "{case} -> {out}"
            );
            assert!(out.ends_with(" today"), "{out}");
        }
    }

    #[test]
    fn prose_full_of_path_starts_scrubs_in_linear_time() {
        let paths = LocalPaths::new(vec![repo()], &[&home()]);
        let units = [
            "=\\a",
            "=\\Users",
            "=\\Users\\a ",
            "/a ",
            "/a b ",
            "a%2F ",
            "~a ",
            "%5C%5Cfs01%5Cp ",
        ];
        for unit in units {
            let text = unit.repeat(20_000);
            let started = std::time::Instant::now();
            paths.scrub(&text);
            let took = started.elapsed();
            assert!(
                took < std::time::Duration::from_secs(3),
                "{unit:?}: {took:?}"
            );
        }
    }

    #[test]
    fn a_path_at_the_edge_of_an_escaped_window_keeps_its_run_on() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        let spaced = format!("/Volumes/My Disk/{}", ["Users", "probeuser", "x"].join("/"));
        let windows = ["C:", "Users", "probeuser Zork", "x"].join("%5C");
        // The path as the fifth, sixth and seventh word after the escaped one.
        for fillers in 4..=6 {
            let w = vec!["w"; fillers].join(" ");
            for case in [
                format!("100%25 {w} {spaced}"),
                format!("%2Fq {w} {windows} today"),
            ] {
                let out = paths.scrub(&case);
                assert!(
                    !out.contains("probeuser") && !out.contains("Zork"),
                    "{case} -> {out}"
                );
            }
        }
    }

    /// The rest of a user name with a space in it, after a drive or share path, when the word
    /// that carries it has only an encoded separator.
    #[test]
    fn a_name_whose_rest_has_only_an_encoded_separator_is_hidden_whole() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        let cases = [
            r"C:\Users%5Cprobeuser Zork%5Cx",
            r"C:/Users%2Fprobeuser Zork%2Fx",
            r"C:\Users%255Cprobeuser Zork%255Cx",
            r"D:\\Users%5Cprobeuser Zork%5Cdocs",
            r"(C:\x2fUsers\x2fprobeuser    Zork%2Fdocs",
            r"\\fs01\probeuser Zork%5Cdocs",
            r"\\fs01%5Cprobeuser Zork%5Cdocs",
            r"\\?\UNC\fs01\probeuser Zork%5Cdocs",
        ];
        for case in cases {
            for text in [case.to_owned(), format!("read {case} today")] {
                let out = paths.scrub(&text);
                assert!(
                    !out.contains("probeuser") && !out.contains("Zork"),
                    "{text} -> {out}"
                );
            }
        }
    }

    /// A request's path is a route only when no reading of it holds a share, a `~name`, a
    /// drive path or a backslash, and a route is kept as written, never decoded.
    #[test]
    fn a_route_whose_query_holds_a_home_or_a_share_is_not_a_route() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        let cases = [
            r"GET /api/files?path=\\fs01\probeuser\docs",
            r"GET /x?p=~probeuser/docs",
            r"GET /api?file=//fs01/probeuser",
            r"GET /api/files?path=%5C%5Cfs01%5Cprobeuser%5Cdocs",
            r"POST /%255Cfs01/probeuser/docs",
            r"GET /api?file=C:/probeuser/docs",
        ];
        for case in cases {
            let out = paths.scrub(case);
            assert!(!out.contains("probeuser"), "{case} -> {out}");
        }
        assert_eq!(
            paths.scrub("GET /api/v1/runs?q=a%20b returns 500"),
            "GET /api/v1/runs?q=a%20b returns 500"
        );
    }

    /// A word that starts with a separator but does not start a path (`\Disk\…`, `//Users`, a
    /// lone `/`) is still read as the rest of a folder name.
    #[test]
    fn a_separator_that_starts_no_path_does_not_stop_the_run_on() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        let unix = ["Users", "probeuser", "x"].join("/");
        for case in [
            r"/Volumes/My \Disk\Users\probeuser\x".to_owned(),
            r"C:\Foo \Zork\Users\probeuser\x".to_owned(),
            format!("/Volumes/My //{unix}"),
            format!("/Volumes/My / Disk/{unix}"),
        ] {
            let case = case.as_str();
            let out = paths.scrub(case);
            assert!(
                !out.contains("probeuser") && !out.contains("Zork"),
                "{case} -> {out}"
            );
            assert_eq!(out, OUTSIDE_PROJECT, "{case}");
        }
    }

    /// A word that starts a path of its own ends the run-on: it is rewritten on its own, with its
    /// own run-on, instead of being read again as the rest of the path before it.
    #[test]
    fn a_path_after_a_path_is_rewritten_on_its_own() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        let second = ["", "srv", "Users", "probeuser", "x"].join("/");
        assert_eq!(
            paths.scrub(&format!("moved /tmp/a.log {second}")),
            format!("moved {OUTSIDE_PROJECT} {OUTSIDE_PROJECT}")
        );
    }

    /// The run-on reads six words after a path: a home in the sixth is hidden, one in the seventh
    /// is not read.
    #[test]
    fn the_run_on_stops_after_six_words() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        // `home` after a folder (not `/Volumes/<disk>/Users`, which `tamma_core::homes` knows
        // itself), so only the run-on can find it.
        let tail = ["Disk", "home", "probeuser", "x"].join("/");
        let six = format!("/Volumes/My w w w w w {tail}");
        assert_eq!(paths.scrub(&six), OUTSIDE_PROJECT);
        let seven = format!("/Volumes/My w w w w w w {tail}");
        assert_eq!(
            paths.scrub(&seven),
            format!("{OUTSIDE_PROJECT} w w w w w w {tail}")
        );
    }

    /// Every reading a remote could take of each input hides the name: a share beside an escape
    /// in the same word, percent- and JSON-encoded shares, the reverse direction, and folder or
    /// user names with spaces in them.
    #[test]
    fn no_reading_keeps_a_name_another_reading_hides() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        let cases = [
            r"%5C%5Cfs01%5Cprobeuser%5Cdocs",
            r"\\\\fs01\\probeuser\\docs",
            r"%5C%5Cfs01\probeuser\docs",
            r"x %5C%5Cfs01%5Cprobeuser",
            r"\\fs01\probeuser,%2Fx",
            r"\\fs01\probeuser;%2Fx",
            r#""\\fs01\probeuser"%2Fx"#,
            r"\\fs01%5Cprobeuser,%2Fx",
            r"/etc/hosts,\\fs01\probeuser",
            r"%2Fx,\\fs01\probeuser",
            r"\\fs01\probeuser|C:%5CUsers%5Cprobeuser",
            r"/Volumes/My Disk/%55sers/probeuser/x",
            r"\\fs01\probeuser Zork\docs",
            r"%5C%5Cfs01%5Cprobeuser Zork%5Cdocs",
            // Several readings rewrite; only the last decodes every escape.
            r"%2Fx,\x2fUsers\/probeuser/docs",
        ];
        for case in cases {
            for text in [case.to_owned(), format!("read {case} today")] {
                let out = paths.scrub(&text);
                assert!(
                    !out.contains("probeuser") && !out.contains("Zork"),
                    "{text} -> {out}"
                );
            }
        }
        // A drive or share path cannot be told from a user name with spaces in it followed by
        // more of the path, so a relative path within the run-on goes with it: privacy wins
        // over exact wording.
        assert_eq!(
            paths.scrub(r"copied \\fs01\share\a.txt to out/b.txt"),
            format!("copied {OUTSIDE_PROJECT}")
        );
    }

    #[test]
    fn a_share_keeps_its_double_backslash_beside_an_escaped_word() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        let share = ["", "", "fs01", "probeuser", "docs"].join("\\");
        assert_eq!(
            paths.scrub(&format!("read %2Fetc%2Fhosts then {share}")),
            format!("read {OUTSIDE_PROJECT} then {OUTSIDE_PROJECT}")
        );
    }

    #[test]
    fn a_folder_name_with_blanks_in_it_never_hides_the_home_after_it() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        let tail = ["Users", "probeuser", "x"].join("/");
        let cases = [
            format!("/Volumes/My Big Disk/{tail}"),
            format!("/Volumes/Samsung T7 Shield/{tail}"),
            format!("/Volumes/Macintosh  HD/{tail}"),
            format!("/Volumes/Macintosh\tHD/{tail}"),
            format!("/Volumes/Macintosh\u{a0}HD/{tail}"),
            format!("GET /Volumes/Macintosh  HD/{tail}"),
        ];
        for case in cases {
            let out = paths.scrub(&format!("opened {case} today"));
            assert!(!out.contains("probeuser"), "{case} -> {out}");
            // `tamma_core::homes` shortens `/Volumes/<disk>/Users/<name>` to `~` itself.
            assert!(
                out.ends_with(&format!("{OUTSIDE_PROJECT} today")) || out.ends_with(" ~/x today"),
                "{out}"
            );
        }
        // A relative path into a `users` folder after an absolute path cannot be told from the
        // rest of a folder name, so it goes with it (see `continues_the_path`).
        assert_eq!(
            paths.scrub("see /etc/hosts and src/users/list.rs now"),
            format!("see {OUTSIDE_PROJECT} now")
        );
        // Words that go into no home stay, after blanks or at the end.
        assert_eq!(
            paths.scrub("see /etc/hosts and then a/b  "),
            format!("see {OUTSIDE_PROJECT} and then a/b  ")
        );
    }

    #[test]
    fn a_web_route_after_a_request_method_stays_but_a_home_never_does() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        assert_eq!(
            paths.scrub("GET /health returns 500, POST /api/v1/runs too"),
            "GET /health returns 500, POST /api/v1/runs too"
        );
        // A method word inside another word, or without its space, is not a request.
        assert_eq!(
            paths.scrub("FORGET /etc/hosts, GET:/etc/hosts and GET  /etc/hosts"),
            "FORGET <outside project>, GET:<outside project> and GET  <outside project>"
        );
    }

    #[test]
    fn a_path_with_a_home_folder_anywhere_in_it_is_never_a_route() {
        let paths = LocalPaths::new(Vec::new(), &[]);
        let unix = |parts: &[&str]| format!("/{}", parts.join("/"));
        let u = "probeuser";
        let cases = [
            format!("GET {}", unix(&["Users", u, "x"])),
            format!("GET {}", unix(&["Volumes", "Data", "Users", u, "x"])),
            format!(
                "GET {}",
                unix(&["Volumes", "Macintosh HD", "Users", u, "x"])
            ),
            format!(
                "GET {}",
                unix(&["Network", "Servers", "h", "Users", u, "x"])
            ),
            format!("GET {}", unix(&["mnt", "data", "home", u, "x"])),
            format!("GET {}", unix(&["export", "home", u, "x"])),
            format!("GET {}", unix(&["usr", "home", u, "x"])),
            format!("GET {}", unix(&["nfs", "users", u, "x"])),
            format!("GET {}", unix(&["srv", "homes", u, "x"])),
            format!("HEAD {}", unix(&["Volumes", "Big", "Users", u, "proj"])),
            format!("GET {}", ["C:", "Data", "Users", u, "x"].join("\\")),
            format!("GET \\\\server\\share\\{u}\\x"),
        ];
        for case in &cases {
            let out = paths.scrub(case);
            assert!(!out.contains(u), "{case} -> {out}");
        }
        // No user name in the path, but a home folder: still not a route.
        let no_name = [
            ("GET", unix(&["Users", "Shared", "x"])),
            ("GET", unix(&["root", "x"])),
            ("DELETE", unix(&["HOME", "x"])),
        ];
        for (method, path) in no_name {
            let out = paths.scrub(&format!("{method} {path}"));
            assert_eq!(out, format!("{method} {OUTSIDE_PROJECT}"), "{path}");
        }
    }
}
