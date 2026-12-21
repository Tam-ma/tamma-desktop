//! The secret scan for `curl` and `wget` (H6 of #320's review).
//!
//! A shell part that runs `curl` or `wget` is read here: where it goes (each URL's host and
//! port), what it sends that a person typed (headers, data, form fields, `-u`), what rides
//! along without being typed (cookies, `.netrc`, client certificates, proxy users,
//! Kerberos/NTLM, config files, `~/.curlrc`, `~/.wgetrc`), and what Tamma cannot read (a
//! `$VAR` or `@file` value). Typed values are checked against the reviewed format table
//! ([`formats`]), the keyed HMACs of this computer's secrets and identity ([`Digests`]), the
//! names of credential headers and fields, and an entropy check.
//!
//! The result is one action of the matrix:
//!
//! | Case | Action | Level |
//! |---|---|---|
//! | A GET to a public host, nothing flagged | `web.fetch` | 30 |
//! | Data or a method other than GET/HEAD to a public host, nothing flagged | `net.request.send` | 85 |
//! | An internal address (private, loopback, link-local, numeric, IPv6, `.local`, one label) | `net.request.internal` | 90 |
//! | A flagged value to the host its format belongs to, or to a host the person approved | `net.request.secret.known` | 55 |
//! | A flagged value to any other host | `net.request.secret.unknown` | 101 |
//! | A flagged value in the URL | `net.request.secret_in_url` | 101 |
//! | Credentials that ride along, to a host neither known nor approved | `net.request.credentials.ambient` | 101 |
//! | A host on the project's warn list (it asked for caller info) | `net.request.caller_warned` | 101 |
//! | A host on the block list, or flagged data to a warned host | `net.request.caller_blocked` | refused |
//! | One of Tamma's own tokens, to any host | `net.request.tamma_token` | refused |
//!
//! The highest case wins. Nothing here names a host, URL, value, header name or HMAC in what
//! it returns for events: only [`NetFacts`] (closed codes and counts).

pub mod caller_info;
mod digests;
pub mod formats;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

pub use caller_info::{caller_info_ask, CallerAsk, CallerAskLevel, CallerAskReason};
pub use digests::{DigestEntry, DigestFile, DigestKind, Digests};
use formats::{Owner, SecretFormat};

/// Where a request goes, as events may say it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostClass {
    /// A host the format table names for the value sent (or, with nothing flagged, a public host).
    Known,
    /// A host the person approved for this project.
    Approved,
    /// A public host that is neither.
    Unknown,
    /// A private, loopback, link-local or otherwise internal address.
    Internal,
    /// One of Tamma's own services.
    Tamma,
}

impl HostClass {
    pub fn code(self) -> &'static str {
        match self {
            Self::Known => "known",
            Self::Approved => "approved",
            Self::Unknown => "unknown",
            Self::Internal => "internal",
            Self::Tamma => "tamma",
        }
    }
}

/// What a decision may record about a network part: closed codes and counts only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetFacts {
    /// Format ids from the table, digest kinds and the closed scan codes ([`SCAN_CODES`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_kinds: Vec<String>,
    pub host_class: HostClass,
    pub targets: u16,
    #[serde(default)]
    pub flagged: u16,
    #[serde(default)]
    pub dynamic: u16,
    #[serde(default)]
    pub ride_along: u16,
}

/// The closed codes the scan itself adds to `secret_kinds` (besides format ids and digest kinds).
pub const SCAN_CODES: &[&str] = &[
    // Typed values.
    "dynamic",
    "credential_header",
    "credential_option",
    "credential_field",
    "basic_auth",
    "high_entropy",
    "url_credentials",
    "unscanned",
    // Ride-along credentials.
    "cookie",
    "netrc",
    "client_cert",
    "proxy_user",
    "negotiate",
    "config_file",
    "curlrc",
    "wgetrc",
];

/// Whether `code` may appear in `secret_kinds`.
pub fn is_secret_kind_code(code: &str) -> bool {
    SCAN_CODES.contains(&code)
        || formats::format_ids().any(|id| id == code)
        || DigestKind::ALL.iter().any(|k| k.code() == code)
}

/// One host, with or without a port (`None`: any port).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct HostKey {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

impl HostKey {
    fn covers(&self, host: &str, port: Option<u16>) -> bool {
        self.host == host && (self.port.is_none() || self.port == port)
    }
}

/// A project's remembered hosts: approved for flagged data (only the person grants them), and
/// the warn and block lists of hosts that asked for caller info.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetLists {
    pub approved: Vec<HostKey>,
    pub warned: Vec<HostKey>,
    pub blocked: Vec<HostKey>,
    /// The store could not be read: every host counts as warned (asks), none as approved.
    pub unavailable: bool,
}

/// Where a project's lists come from, and where a caller-info ask is recorded. Implemented by
/// the workflow store (one row per host, per project); read on every check, so a grant or a
/// new warn entry applies to the next request of a running turn.
pub trait NetHostSource: Send + Sync + std::fmt::Debug {
    fn lists(&self) -> NetLists;
    /// Puts `host` on the warn (low) or block (high) list. Returns the list entry's id, for
    /// the card; `None` when it could not be recorded.
    fn record_caller_ask(&self, host: &HostKey, ask: CallerAsk) -> Option<String>;
}

/// The handle a turn's policy holds: the project's list source and this computer's HMACs.
/// Compares by identity; never serialized.
#[derive(Clone, Default)]
pub struct NetHosts {
    pub source: Option<Arc<dyn NetHostSource>>,
    pub digests: Option<Arc<Digests>>,
}

impl NetHosts {
    pub fn new(source: Option<Arc<dyn NetHostSource>>, digests: Option<Arc<Digests>>) -> Self {
        Self { source, digests }
    }

    /// The lists as they are now, with the HMACs, for one check.
    pub fn policy(&self) -> NetPolicy {
        NetPolicy {
            lists: self.source.as_ref().map(|s| s.lists()).unwrap_or_default(),
            digests: self.digests.clone(),
        }
    }

    /// The HMACs without the project's lists, for a request the scan never reads.
    pub fn digests_only(&self) -> NetPolicy {
        NetPolicy {
            lists: NetLists::default(),
            digests: self.digests.clone(),
        }
    }
}

impl std::fmt::Debug for NetHosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetHosts")
            .field("source", &self.source.is_some())
            .field("digests", &self.digests.is_some())
            .finish()
    }
}

impl PartialEq for NetHosts {
    fn eq(&self, other: &Self) -> bool {
        let same = |a: Option<*const ()>, b: Option<*const ()>| a == b;
        same(
            self.source.as_ref().map(|s| Arc::as_ptr(s).cast::<()>()),
            other.source.as_ref().map(|s| Arc::as_ptr(s).cast::<()>()),
        ) && same(
            self.digests.as_ref().map(|d| Arc::as_ptr(d).cast::<()>()),
            other.digests.as_ref().map(|d| Arc::as_ptr(d).cast::<()>()),
        )
    }
}

impl Eq for NetHosts {}

/// Whether `host` may be approved as `kind` (`secret`: a public DNS name; `lan`: also an
/// internal name or an IP literal). Lowercase, no port, no trailing dot.
pub fn grant_host_ok(kind: &str, host: &str) -> bool {
    let plain = !host.is_empty()
        && host.len() <= 253
        && host == host.to_ascii_lowercase()
        && !host.ends_with('.');
    match kind {
        "secret" => plain && public_dns_name(host) && !formats::host_is_tamma(host),
        "lan" => {
            plain
                && (host.parse::<std::net::IpAddr>().is_ok()
                    || host
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'))
        }
        _ => false,
    }
}

/// What the scan knows about this computer and project, for one check.
#[derive(Debug, Clone, Default)]
pub struct NetPolicy {
    pub lists: NetLists,
    pub digests: Option<Arc<Digests>>,
}

/// Which program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Curl,
    Wget,
}

/// One URL of a request.
#[derive(Debug, Clone)]
pub struct Target {
    /// Lowercase host; `None` when it cannot be read (a variable, a glob, an odd scheme).
    pub host: Option<String>,
    pub port: Option<u16>,
    pub https: bool,
    /// A dotted DNS name with a letter TLD that is not a local suffix.
    pub public: bool,
    /// Flagged kinds found in the URL itself (user info, path, query).
    in_url: BTreeSet<&'static str>,
    formats_in_url: Vec<&'static SecretFormat>,
}

impl Target {
    pub fn host_key(&self) -> Option<HostKey> {
        self.host.as_ref().map(|h| HostKey {
            host: h.clone(),
            port: self.port,
        })
    }
}

/// What one `curl`/`wget` part does, as far as the scan reads it.
#[derive(Debug, Clone)]
pub struct Scan {
    pub tool: Tool,
    /// Every word was read by the scan's own grammar, and nothing in it reads or writes a
    /// file, follows a redirect or changes where the request goes. Only then may the scan's
    /// action replace the command map's; otherwise it can only raise it.
    pub complete: bool,
    /// Options or configuration can add or change recipients beyond the URLs we read.
    destination_uncertain: bool,
    pub targets: Vec<Target>,
    /// Formats found in typed values.
    formats: Vec<&'static SecretFormat>,
    /// Other flagged kinds in typed values (digest kinds, `credential_header`, …).
    sent_kinds: BTreeSet<&'static str>,
    /// Ride-along credential codes.
    ride_along: BTreeSet<&'static str>,
    /// Values Tamma cannot read (`$VAR`, `@file`).
    pub dynamic: u16,
    /// Sends a body or uses a method other than GET/HEAD.
    pub body: bool,
    /// One of Tamma's own tokens appears anywhere in the command.
    tamma: bool,
    /// Prints response headers (`-i`, `-v`, `-I`, `-D -`; wget `-S`, `-d`), so a caller-info
    /// ask can be seen in the output.
    pub shows_headers: bool,
}

impl Scan {
    /// Whether the request carries anything flagged (typed, dynamic, ride-along or in a URL).
    pub fn flagged(&self) -> bool {
        self.typed_flagged()
            || !self.ride_along.is_empty()
            || self.targets.iter().any(|t| !t.in_url.is_empty())
    }

    fn typed_flagged(&self) -> bool {
        !self.formats.is_empty() || !self.sent_kinds.is_empty() || self.dynamic > 0
    }
}

/// The scan's decision for one part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub action_id: &'static str,
    /// No person may allow it (Tamma's own token, a blocked host).
    pub refused: bool,
    pub facts: NetFacts,
    /// Hosts the card may offer to remember: public, neither known nor approved, and where a
    /// grant would lower this request (flagged data or ride-along credentials).
    pub grantable: Vec<HostKey>,
}

/// One `curl`/`wget` part of a shell command, for the approval card and the caller-info watch.
/// Holds hosts: never put it in an event.
#[derive(Debug, Clone)]
pub struct NetPart {
    /// Every host the part names that Tamma could read.
    pub targets: Vec<HostKey>,
    /// Public hosts, not Tamma's own (where a caller-info ask is recorded).
    pub public_targets: Vec<HostKey>,
    /// Sends something flagged (typed, dynamic, ride-along or in a URL).
    pub flagged: bool,
    /// Prints response headers.
    pub shows_headers: bool,
    pub verdict: Verdict,
}

impl NetPart {
    pub fn of(scan: &Scan, verdict: Verdict) -> Self {
        let targets: Vec<HostKey> = scan.targets.iter().filter_map(Target::host_key).collect();
        let public_targets = scan
            .targets
            .iter()
            .filter(|t| {
                t.public
                    && t.host
                        .as_deref()
                        .is_some_and(|h| !formats::host_is_tamma(h))
            })
            .filter_map(Target::host_key)
            .collect();
        Self {
            targets,
            public_targets,
            flagged: scan.flagged(),
            shows_headers: scan.shows_headers,
            verdict,
        }
    }
}

/// Actions the scan may choose. Every id is in the shipped matrix.
pub const NET_ACTIONS: &[&str] = &[
    "web.fetch",
    "net.request.send",
    "net.request.local",
    "net.request.internal",
    "net.request.secret.known",
    "net.request.secret.unknown",
    "net.request.secret_in_url",
    "net.request.credentials.ambient",
    "net.request.caller_warned",
    "net.request.caller_blocked",
    "net.request.tamma_token",
];

/// Actions no person may allow.
pub const NET_REFUSED: &[&str] = &["net.request.caller_blocked", "net.request.tamma_token"];

/// Where `curl` and `wget` look for their own config files.
#[derive(Debug, Clone, Default)]
pub struct RcPaths {
    pub curlrc: Vec<PathBuf>,
    pub wgetrc: Vec<PathBuf>,
    pub netrc: Vec<PathBuf>,
    /// Nothing is known of the shell's environment: `CURL_HOME` or `WGETRC` may name any file,
    /// so a startup config counts as there.
    pub env_unknown: bool,
}

impl RcPaths {
    /// Checks the same startup config locations as the destination classifier. `env` is the
    /// environment the agent's shell inherits (`CURL_HOME`, `WGETRC`).
    pub fn for_home(
        home: Option<&Path>,
        xdg_config_home: Option<&Path>,
        env: &crate::matrix::InheritedEnv,
    ) -> Self {
        use crate::matrix::local_hosts::{curlrc_paths, wgetrc_paths, SYSTEM_WGETRC_PATHS};
        let curlrc = curlrc_paths(home, xdg_config_home, env);
        let wgetrc = wgetrc_paths(home, xdg_config_home, SYSTEM_WGETRC_PATHS, env);
        Self {
            env_unknown: curlrc.is_none() || wgetrc.is_none(),
            curlrc: curlrc.unwrap_or_default(),
            wgetrc: wgetrc.unwrap_or_default(),
            netrc: home
                .map(|home| vec![home.join(".netrc"), home.join("_netrc")])
                .unwrap_or_default(),
        }
    }
}

/// Whether a file is there (or cannot be told: fail closed). Offline (the SaaS's reader) it
/// is never looked up: nothing is there, and only the command's own flags count.
fn present(path: &Path) -> bool {
    match crate::matrix::host_disk::symlink_metadata(path) {
        Ok(_) => true,
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Whether `argv` (program first, wrappers already removed) is `curl` or `wget`.
pub fn tool_of(argv: &[String]) -> Option<Tool> {
    let base = argv.first()?.rsplit(['/', '\\']).next()?;
    let base = base.strip_suffix(".exe").unwrap_or(base);
    match base {
        "curl" => Some(Tool::Curl),
        "wget" => Some(Tool::Wget),
        _ => None,
    }
}

/// Reads one `curl`/`wget` command.
pub fn scan(argv: &[String], policy: &NetPolicy, rc: &RcPaths) -> Option<Scan> {
    let tool = tool_of(argv)?;
    let mut s = Scanner {
        scan: Scan {
            tool,
            complete: true,
            destination_uncertain: false,
            targets: Vec::new(),
            formats: Vec::new(),
            sent_kinds: BTreeSet::new(),
            ride_along: BTreeSet::new(),
            dynamic: 0,
            body: false,
            tamma: false,
            shows_headers: false,
        },
        digests: policy.digests.as_deref(),
        candidates: 0,
        get_mode: false,
        wget_spider: false,
        data_kinds: BTreeSet::new(),
        data_formats: Vec::new(),
        query_kinds: BTreeSet::new(),
    };
    // Tamma's own tokens count anywhere, whatever the word is.
    for w in &argv[1..] {
        s.check_tamma(w);
    }
    match tool {
        Tool::Curl => s.curl(&argv[1..], rc),
        Tool::Wget => s.wget(&argv[1..], rc),
    }
    if s.scan.targets.is_empty() {
        // Nothing to send to: curl and wget fail; keep it unread so the map decides.
        s.scan.complete = false;
    }
    // `-G`: the data goes into each URL's query instead of a body.
    if s.get_mode {
        let kinds = std::mem::take(&mut s.data_kinds);
        let fmts = std::mem::take(&mut s.data_formats);
        s.query_kinds.extend(kinds);
        s.query_kinds.extend(fmts.iter().map(|f| f.id));
    } else {
        s.scan.sent_kinds.extend(s.data_kinds.iter().copied());
        s.scan.formats.extend(s.data_formats.iter().copied());
    }
    for t in &mut s.scan.targets {
        t.in_url.extend(s.query_kinds.iter().copied());
    }
    dedup_formats(&mut s.scan.formats);
    Some(s.scan)
}

fn dedup_formats(v: &mut Vec<&'static SecretFormat>) {
    let mut seen = BTreeSet::new();
    v.retain(|f| seen.insert(f.id));
}

/// Most words a part's values are split into for the HMAC lookup; past it the rest is
/// `unscanned` (flagged).
const MAX_CANDIDATES: usize = 512;

struct Scanner<'a> {
    scan: Scan,
    digests: Option<&'a Digests>,
    candidates: usize,
    get_mode: bool,
    /// wget `--spider`: saves nothing.
    wget_spider: bool,
    /// Flags found in request data (a body, or the query with `-G`).
    data_kinds: BTreeSet<&'static str>,
    data_formats: Vec<&'static SecretFormat>,
    query_kinds: BTreeSet<&'static str>,
}

/// What a typed value is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sent {
    /// A header (`Name: value`).
    Header,
    /// Request data (body, or query with `-G`).
    Data,
    /// A value sent in its own right (user agent, referer).
    Plain,
    /// An inline cookie: it rides along (counted as `cookie`); only formats and HMACs are
    /// looked for in it.
    Cookie,
}

impl Scanner<'_> {
    fn check_tamma(&mut self, word: &str) {
        let decoded = percent_decode(word);
        for text in [word, decoded.as_str()] {
            if formats::find_formats(text)
                .iter()
                .any(|f| f.owner == Owner::Tamma)
            {
                self.scan.tamma = true;
            }
            if let Some(d) = self.digests {
                if words_of(text)
                    .iter()
                    .any(|w| d.lookup(w) == Some(DigestKind::TammaToken))
                {
                    self.scan.tamma = true;
                }
            }
        }
    }

    /// Checks a typed value. `@file`/`<file` was handled by the caller.
    fn typed(&mut self, value: &str, what: Sent) {
        if has_dynamic(value) {
            self.dynamic();
            if what == Sent::Data {
                self.data_kinds.insert("dynamic");
            }
        }
        let (kinds, fmts) = self.flags_in(value, what, false);
        if what == Sent::Data {
            self.data_kinds.extend(kinds);
            self.data_formats.extend(fmts);
        } else {
            self.scan.sent_kinds.extend(kinds);
            self.scan.formats.extend(fmts);
        }
    }

    /// The flagged kinds and formats in `value`. In a URL path only formats and HMACs count
    /// (ids and hashes are common there); elsewhere names and entropy count too.
    fn flags_in(
        &mut self,
        value: &str,
        what: Sent,
        url_path: bool,
    ) -> (BTreeSet<&'static str>, Vec<&'static SecretFormat>) {
        let mut kinds = BTreeSet::new();
        let decoded = percent_decode(value);
        let mut fmts: Vec<&'static SecretFormat> = Vec::new();
        for text in [value, decoded.as_str()] {
            fmts.extend(
                formats::find_formats(text)
                    .into_iter()
                    .filter(|f| f.owner != Owner::Tamma),
            );
        }
        dedup_formats(&mut fmts);
        let words = words_of(&decoded);
        if let Some(d) = self.digests {
            for w in &words {
                self.candidates += 1;
                if self.candidates > MAX_CANDIDATES {
                    kinds.insert("unscanned");
                    break;
                }
                if let Some(k) = d.lookup(w) {
                    if k != DigestKind::TammaToken {
                        kinds.insert(k.code());
                    }
                }
            }
        }
        if !url_path && what != Sent::Cookie {
            let spans = if fmts.is_empty() {
                Vec::new()
            } else {
                formats::format_spans(&decoded)
            };
            if what == Sent::Header {
                if let Some((name, rest)) = decoded.split_once(':') {
                    let rest = rest.trim();
                    if credential_name(name.trim()) && !rest.is_empty() {
                        let value =
                            rest.split_once(char::is_whitespace)
                                .map_or(rest, |(scheme, value)| {
                                    if ["bearer", "token", "basic", "digest", "negotiate"]
                                        .iter()
                                        .any(|name| scheme.eq_ignore_ascii_case(name))
                                    {
                                        value.trim()
                                    } else {
                                        rest
                                    }
                                });
                        let start = decoded.trim_end().len() - value.len();
                        if !spans.contains(&(start..start + value.len())) {
                            kinds.insert("credential_header");
                        }
                    }
                }
            } else if credential_field(&decoded, &spans) {
                kinds.insert("credential_field");
            }
            let mut unrecognized = String::new();
            let mut start = 0;
            for span in spans {
                if span.start >= start {
                    unrecognized.push_str(&decoded[start..span.start]);
                    unrecognized.push(' ');
                }
                start = start.max(span.end);
            }
            unrecognized.push_str(&decoded[start..]);
            if words_of(&unrecognized).iter().any(|w| high_entropy(w)) {
                kinds.insert("high_entropy");
            }
        }
        (kinds, fmts)
    }

    fn target(&mut self, raw: &str) {
        let t = parse_target(raw, self);
        self.scan.targets.push(t);
    }

    fn ride(&mut self, code: &'static str) {
        self.scan.ride_along.insert(code);
    }

    fn incomplete(&mut self) {
        self.scan.complete = false;
    }

    fn unknown_destination(&mut self) {
        self.incomplete();
        self.scan.destination_uncertain = true;
    }

    /// A value read from a file or a variable: unknown, possibly secret.
    fn dynamic(&mut self) {
        self.scan.dynamic = self.scan.dynamic.saturating_add(1);
    }

    fn curl(&mut self, args: &[String], rc: &RcPaths) {
        // `-q`/`--disable` only works as the very first option.
        let skip_rc = matches!(args.first().map(String::as_str), Some("-q" | "--disable"));
        if !skip_rc
            && (rc.env_unknown
                || crate::matrix::local_hosts::rc_paths_have_dangerous_directives(
                    &rc.curlrc,
                    crate::matrix::local_hosts::curlrc_text_is_dangerous,
                ))
        {
            self.ride("curlrc");
            self.unknown_destination();
        }
        let mut i = 0;
        while i < args.len() {
            let a = args[i].as_str();
            i += 1;
            if a == "--" {
                for url in &args[i..] {
                    self.target(url);
                }
                break;
            }
            if a == "-" {
                self.incomplete();
                continue;
            }
            if let Some(long) = a.strip_prefix("--") {
                if long.contains('=') {
                    // curl has no `--opt=value`: an unknown option to curl. Read the value
                    // anyway in case curl ever sends it.
                    self.incomplete();
                    let v = long.split_once('=').map(|(_, v)| v).unwrap_or("");
                    self.typed(v, Sent::Plain);
                    continue;
                }
                match curl_long(long) {
                    Some((true, eff)) => {
                        let Some(v) = args.get(i) else {
                            self.incomplete();
                            continue;
                        };
                        i += 1;
                        self.curl_value(eff, v);
                    }
                    Some((false, eff)) => self.curl_flag(eff),
                    None => self.unknown_option(),
                }
                continue;
            }
            if let Some(cluster) = a.strip_prefix('-').filter(|c| !c.is_empty()) {
                let chars: Vec<char> = cluster.chars().collect();
                let mut j = 0;
                while j < chars.len() {
                    let c = chars[j];
                    j += 1;
                    match curl_short(c) {
                        Some((true, eff)) => {
                            let rest: String = chars[j..].iter().collect();
                            if !rest.is_empty() {
                                self.curl_value(eff, &rest);
                            } else if let Some(v) = args.get(i) {
                                i += 1;
                                self.curl_value(eff, v);
                            } else {
                                self.incomplete();
                            }
                            break;
                        }
                        Some((false, eff)) => self.curl_flag(eff),
                        None => {
                            self.unknown_option();
                            break;
                        }
                    }
                }
                continue;
            }
            self.target(a);
        }
    }

    fn unknown_option(&mut self) {
        // The next word may be its value or a URL: either way the scan no longer knows what
        // goes where. Every later word is still read (a URL-looking one as a target).
        self.incomplete();
    }

    fn curl_flag(&mut self, eff: Eff) {
        match eff {
            Eff::Plain => {}
            Eff::ShowHeaders => self.scan.shows_headers = true,
            Eff::Head => self.scan.shows_headers = true,
            Eff::Get => self.get_mode = true,
            Eff::Netrc => self.ride("netrc"),
            Eff::Negotiate => self.ride("negotiate"),
            Eff::Incomplete => self.incomplete(),
            // Value kinds never reach here.
            _ => self.incomplete(),
        }
    }

    fn curl_value(&mut self, eff: Eff, v: &str) {
        match eff {
            Eff::Plain => {}
            Eff::Method => {
                if has_dynamic(v) {
                    self.dynamic();
                    self.scan.body = true;
                } else if !matches!(v.to_ascii_uppercase().as_str(), "GET" | "HEAD") {
                    self.scan.body = true;
                }
            }
            Eff::Header => {
                if let Some(_file) = v.strip_prefix('@') {
                    // Headers read from a file: unknown, and a file read.
                    self.dynamic();
                    self.incomplete();
                } else {
                    self.typed(v, Sent::Header);
                }
            }
            Eff::Data => {
                self.scan.body = true;
                if v.starts_with('@') {
                    self.dynamic();
                    self.data_kinds.insert("dynamic");
                    self.incomplete();
                } else {
                    self.typed(v, Sent::Data);
                }
            }
            Eff::DataRaw => {
                self.scan.body = true;
                self.typed(v, Sent::Data);
            }
            Eff::DataUrlencode => {
                self.scan.body = true;
                // `name@file`, `@file`, `name<file`… read a file.
                let content = v.split_once('=').map(|(_, c)| c).unwrap_or(v);
                if !crate::matrix::local_hosts::curl_urlencode_data_is_safe(v) {
                    self.dynamic();
                    self.data_kinds.insert("dynamic");
                    self.incomplete();
                } else {
                    self.typed(content, Sent::Data);
                    self.typed(v, Sent::Data);
                }
            }
            Eff::Form => {
                self.scan.body = true;
                let content = v.split_once('=').map(|(_, c)| c).unwrap_or(v);
                if content.starts_with(['@', '<'])
                    || content.split(';').skip(1).any(|part| {
                        part.split_once('=').is_some_and(|(_, value)| {
                            value.trim_start_matches([' ', '"', '\'']).starts_with('@')
                        })
                    })
                {
                    self.dynamic();
                    self.incomplete();
                } else {
                    self.typed(v, Sent::Data);
                }
            }
            Eff::FormString => {
                self.scan.body = true;
                self.typed(v, Sent::Data);
            }
            Eff::User | Eff::ProxyUser => {
                self.typed(v, Sent::Plain);
                if eff == Eff::User {
                    self.scan.sent_kinds.insert("basic_auth");
                } else {
                    self.ride("proxy_user");
                }
            }
            Eff::Bearer => {
                self.typed(v, Sent::Plain);
                self.scan.sent_kinds.insert("credential_header");
            }
            Eff::Credential => {
                self.typed(v, Sent::Plain);
                self.scan.sent_kinds.insert("credential_option");
            }
            Eff::Sent => self.typed(v, Sent::Plain),
            Eff::Cookie => {
                self.ride("cookie");
                if v.contains('=') {
                    self.typed(v, Sent::Cookie);
                } else {
                    // A cookie file (jar): read from disk.
                    self.incomplete();
                }
            }
            Eff::CookieFile => {
                self.ride("cookie");
                self.dynamic();
                self.incomplete();
            }
            Eff::NetrcFile => {
                self.ride("netrc");
                self.incomplete();
            }
            Eff::Cert => {
                self.ride("client_cert");
                self.incomplete();
            }
            Eff::Negotiate => self.ride("negotiate"),
            Eff::Config => {
                self.ride("config_file");
                self.unknown_destination();
            }
            Eff::Url => self.target(v),
            Eff::UrlQuery => {
                let raw = v.strip_prefix('+');
                if has_dynamic(v)
                    || (raw.is_none()
                        && !crate::matrix::local_hosts::curl_urlencode_data_is_safe(v))
                {
                    self.dynamic();
                    self.query_kinds.insert("dynamic");
                    self.incomplete();
                }
                let (kinds, formats) = self.flags_in(raw.unwrap_or(v), Sent::Data, false);
                self.query_kinds.extend(kinds);
                self.query_kinds.extend(formats.iter().map(|f| f.id));
            }
            Eff::Variable => {
                // Variables can read a file or the environment and expand into options, including URLs.
                self.dynamic();
                self.unknown_destination();
            }
            Eff::Incomplete => {
                self.incomplete();
                if has_dynamic(v) {
                    self.dynamic();
                }
            }
            Eff::ProxyHeader => {
                self.typed(v, Sent::Header);
                self.incomplete();
            }
            Eff::ShowHeaders | Eff::Head | Eff::Get | Eff::Netrc => {}
            Eff::DumpHeader => {
                if v == "-" {
                    self.scan.shows_headers = true;
                } else {
                    self.incomplete();
                }
            }
            Eff::Output => {
                if v == "-" {
                    // Body to standard output: no file.
                } else {
                    self.incomplete();
                }
            }
            Eff::MaxRedirect => {}
            Eff::WriteOut => {
                if v.starts_with('@') {
                    self.incomplete();
                }
            }
            Eff::DataFile => {
                self.scan.body = true;
                self.dynamic();
                self.incomplete();
            }
            Eff::InputFile => self.incomplete(),
        }
    }

    fn wget(&mut self, args: &[String], rc: &RcPaths) {
        let mut no_config = false;
        // wget reads `~/.netrc` by itself.
        if rc.netrc.iter().any(|p| present(p)) {
            self.ride("netrc");
        }
        let mut to_stdout = false;
        let mut no_redirects = false;
        let mut i = 0;
        while i < args.len() {
            let a = args[i].as_str();
            i += 1;
            if a == "--" {
                for url in &args[i..] {
                    self.target(url);
                }
                break;
            }
            if let Some(long) = a.strip_prefix("--") {
                let (name, attached) = match long.split_once('=') {
                    Some((n, v)) => (n, Some(v)),
                    None => (long, None),
                };
                match wget_long(name) {
                    Some((true, eff)) => {
                        let v = match attached {
                            Some(v) => v.to_owned(),
                            None => match args.get(i) {
                                Some(v) => {
                                    i += 1;
                                    v.clone()
                                }
                                None => {
                                    self.incomplete();
                                    continue;
                                }
                            },
                        };
                        match eff {
                            Eff::Output => to_stdout = v == "-",
                            Eff::MaxRedirect => no_redirects = v == "0",
                            _ => self.wget_value(eff, &v),
                        }
                    }
                    Some((false, eff)) => {
                        if attached.is_some() {
                            self.incomplete();
                        }
                        if name == "no-config" && attached.is_none() {
                            no_config = true;
                        }
                        self.wget_flag(eff);
                    }
                    None => {
                        self.unknown_destination();
                        // GNU Wget accepts unambiguous long-option prefixes, including
                        // credentials and file arguments. Unknown options cannot lower a request.
                        self.dynamic();
                        if let Some(v) = attached {
                            self.typed(v, Sent::Plain);
                        }
                    }
                }
                continue;
            }
            if a == "-nv" {
                continue;
            }
            if let Some(cluster) = a.strip_prefix('-').filter(|c| !c.is_empty()) {
                if cluster.starts_with('n') {
                    // `-nc`, `-nd`, `-nH`, `-np`: options this scan does not read.
                    self.unknown_option();
                    continue;
                }
                let chars: Vec<char> = cluster.chars().collect();
                let mut j = 0;
                while j < chars.len() {
                    let c = chars[j];
                    j += 1;
                    match wget_short(c) {
                        Some((true, eff)) => {
                            let rest: String = chars[j..].iter().collect();
                            let v = if !rest.is_empty() {
                                rest
                            } else if let Some(v) = args.get(i) {
                                i += 1;
                                v.clone()
                            } else {
                                self.incomplete();
                                break;
                            };
                            match eff {
                                Eff::Output => to_stdout = v == "-",
                                _ => self.wget_value(eff, &v),
                            }
                            break;
                        }
                        Some((false, eff)) => self.wget_flag(eff),
                        None => {
                            self.unknown_option();
                            break;
                        }
                    }
                }
                continue;
            }
            self.target(a);
        }
        if !no_config
            && (rc.env_unknown
                || crate::matrix::local_hosts::rc_paths_have_dangerous_directives(
                    &rc.wgetrc,
                    crate::matrix::local_hosts::wgetrc_text_is_dangerous,
                ))
        {
            self.ride("wgetrc");
            self.unknown_destination();
        }
        // wget saves to a file unless told otherwise, and follows redirects (re-sending its
        // headers) unless `--max-redirect=0`.
        if !to_stdout && !self.wget_spider {
            self.incomplete();
        }
        if !no_redirects {
            self.incomplete();
        }
    }

    fn wget_flag(&mut self, eff: Eff) {
        match eff {
            Eff::Plain => {}
            Eff::ShowHeaders => self.scan.shows_headers = true,
            Eff::Head => {
                // `--spider`: checks the URL, saves nothing.
                self.wget_spider = true;
            }
            _ => self.incomplete(),
        }
    }

    fn wget_value(&mut self, eff: Eff, v: &str) {
        match eff {
            Eff::Data => {
                self.scan.body = true;
                self.typed(v, Sent::Data);
            }
            Eff::DataFile => {
                self.scan.body = true;
                self.dynamic();
                self.incomplete();
            }
            Eff::InputFile => {
                // URLs read from a file: where it goes is unknown.
                self.incomplete();
                self.scan.targets.push(Target {
                    host: None,
                    port: None,
                    https: false,
                    public: false,
                    in_url: BTreeSet::new(),
                    formats_in_url: Vec::new(),
                });
            }
            other => self.curl_value(other, v),
        }
    }
}

/// What an option does, for the scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Eff {
    Plain,
    ShowHeaders,
    Head,
    Method,
    Header,
    ProxyHeader,
    Data,
    DataRaw,
    DataUrlencode,
    DataFile,
    Form,
    FormString,
    User,
    ProxyUser,
    Bearer,
    Credential,
    Sent,
    Cookie,
    CookieFile,
    Netrc,
    NetrcFile,
    Cert,
    Negotiate,
    Config,
    Get,
    Url,
    UrlQuery,
    Variable,
    DumpHeader,
    Output,
    MaxRedirect,
    InputFile,
    /// `-w`: printed, not sent; `@file` reads a file.
    WriteOut,
    /// Known, but it reads or writes a file, follows redirects or changes the destination:
    /// the command map and the file rules decide, the scan only raises.
    Incomplete,
}

/// `(takes a value, effect)` for a curl short option.
fn curl_short(c: char) -> Option<(bool, Eff)> {
    use Eff::*;
    Some(match c {
        's' | 'S' | 'f' | 'N' | '#' | '4' | '6' | 'g' | 'q' | 'Z' | 'R' | 'j' => (false, Plain),
        'i' | 'v' => (false, ShowHeaders),
        'I' => (false, Head),
        'G' => (false, Get),
        'n' => (false, Netrc),
        'L' | 'O' | 'J' | 'k' | 'l' | 'p' | 'B' | '0' | '1' | '2' | '3' => (false, Incomplete),
        'X' => (true, Method),
        'H' => (true, Header),
        'd' => (true, Data),
        'F' => (true, Form),
        'u' => (true, User),
        'U' => (true, ProxyUser),
        'A' | 'e' => (true, Sent),
        'b' => (true, Cookie),
        'E' => (true, Cert),
        'K' => (true, Config),
        'm' | 'r' | 'Y' | 'y' => (true, Plain),
        'w' => (true, WriteOut),
        'D' => (true, DumpHeader),
        'o' => (true, Output),
        'T' => (true, DataFile),
        'c' | 'x' | 'C' | 'z' | 't' | 'P' | 'Q' => (true, Incomplete),
        _ => return None,
    })
}

/// `(takes a value, effect)` for a curl long option (no leading `--`).
fn curl_long(name: &str) -> Option<(bool, Eff)> {
    use Eff::*;
    Some(match name {
        "silent"
        | "show-error"
        | "fail"
        | "fail-with-body"
        | "fail-early"
        | "compressed"
        | "no-buffer"
        | "no-progress-meter"
        | "progress-bar"
        | "http1.0"
        | "http1.1"
        | "http2"
        | "http2-prior-knowledge"
        | "http3"
        | "ipv4"
        | "ipv6"
        | "globoff"
        | "path-as-is"
        | "raw"
        | "tr-encoding"
        | "no-keepalive"
        | "tcp-nodelay"
        | "ssl-reqd"
        | "tlsv1.2"
        | "tlsv1.3"
        | "retry-all-errors"
        | "retry-connrefused"
        | "parallel"
        | "basic"
        | "digest"
        | "anyauth"
        | "styled-output"
        | "no-styled-output"
        | "remote-time"
        | "junk-session-cookies"
        | "disable"
        | "no-sessionid"
        | "ssl-no-revoke" => (false, Plain),
        "include" | "verbose" | "show-headers" => (false, ShowHeaders),
        "head" => (false, Head),
        "get" => (false, Get),
        "netrc" | "netrc-optional" => (false, Netrc),
        "negotiate" | "ntlm" | "ntlm-wb" | "proxy-negotiate" | "proxy-ntlm" | "socks5-gssapi" => {
            (false, Negotiate)
        }
        "location" | "location-trusted" | "remote-name" | "remote-name-all"
        | "remote-header-name" | "insecure" | "proxy-insecure" | "create-dirs" | "list-only"
        | "proxytunnel" | "proxy-anyauth" | "proxy-basic" | "proxy-digest" | "trace-time"
        | "metalink" | "unix-socket-path" | "doh-insecure" | "append" | "ftp-pasv"
        | "use-ascii" => (false, Incomplete),
        "request" => (true, Method),
        "header" => (true, Header),
        "proxy-header" => (true, ProxyHeader),
        "data" | "data-ascii" | "data-binary" | "json" => (true, Data),
        "data-raw" => (true, DataRaw),
        "data-urlencode" => (true, DataUrlencode),
        "form" => (true, Form),
        "form-string" => (true, FormString),
        "user" => (true, User),
        "proxy-user" => (true, ProxyUser),
        "oauth2-bearer" => (true, Bearer),
        "pass" | "proxy-pass" | "tlsuser" | "tlspassword" | "proxy-tlsuser"
        | "proxy-tlspassword" => (true, Credential),
        "user-agent" | "referer" => (true, Sent),
        "cookie" => (true, Cookie),
        "netrc-file" => (true, NetrcFile),
        "cert" | "key" | "proxy-cert" | "proxy-key" => (true, Cert),
        "delegation" => (true, Negotiate),
        "config" => (true, Config),
        "url" => (true, Url),
        "url-query" => (true, UrlQuery),
        "upload-file" => (true, DataFile),
        "variable" => (true, Variable),
        name if name.starts_with("expand-") => (true, Variable),
        "write-out" => (true, WriteOut),
        "max-time"
        | "connect-timeout"
        | "retry"
        | "retry-delay"
        | "retry-max-time"
        | "range"
        | "limit-rate"
        | "max-filesize"
        | "keepalive-time"
        | "speed-limit"
        | "speed-time"
        | "proto"
        | "proto-redir"
        | "proto-default"
        | "max-redirs"
        | "cert-type"
        | "key-type"
        | "ciphers"
        | "expect100-timeout"
        | "happy-eyeballs-timeout-ms"
        | "rate" => (true, Plain),
        "dump-header" => (true, DumpHeader),
        "output" => (true, Output),
        "cookie-jar"
        | "proxy"
        | "preproxy"
        | "resolve"
        | "connect-to"
        | "output-dir"
        | "trace"
        | "trace-ascii"
        | "stderr"
        | "libcurl"
        | "etag-save"
        | "etag-compare"
        | "hsts"
        | "alt-svc"
        | "continue-at"
        | "cacert"
        | "capath"
        | "unix-socket"
        | "abstract-unix-socket"
        | "interface"
        | "dns-servers"
        | "doh-url"
        | "aws-sigv4"
        | "request-target"
        | "time-cond"
        | "telnet-option"
        | "ftp-port"
        | "quote"
        | "noproxy"
        | "local-port"
        | "crlfile"
        | "pinnedpubkey"
        | "sasl-authzid"
        | "login-options"
        | "mail-from"
        | "mail-rcpt"
        | "mail-auth"
        | "socks4"
        | "socks4a"
        | "socks5"
        | "socks5-hostname"
        | "haproxy-clientip"
        | "ip-tos"
        | "upload-flags" => (true, Incomplete),
        _ => return None,
    })
}

/// `(takes a value, effect)` for a wget short option.
fn wget_short(c: char) -> Option<(bool, Eff)> {
    use Eff::*;
    Some(match c {
        'q' | '4' | '6' => (false, Plain),
        'S' | 'd' => (false, ShowHeaders),
        'O' => (true, Output),
        'U' => (true, Sent),
        'T' | 't' | 'w' => (true, Plain),
        'e' => (true, Config),
        'i' => (true, InputFile),
        'o' | 'a' | 'P' | 'B' => (true, Incomplete),
        'c' | 'N' | 'r' | 'p' | 'k' | 'K' | 'm' | 'x' | 'E' | 'F' | 'b' | 'v' => {
            (false, Incomplete)
        }
        _ => return None,
    })
}

/// `(takes a value, effect)` for a wget long option (no leading `--`, no `=value`).
fn wget_long(name: &str) -> Option<(bool, Eff)> {
    use Eff::*;
    Some(match name {
        "quiet"
        | "no-verbose"
        | "no-config"
        | "inet4-only"
        | "inet6-only"
        | "no-cookies"
        | "keep-session-cookies"
        | "no-cache"
        | "no-dns-cache"
        | "https-only" => (false, Plain),
        "server-response" | "debug" => (false, ShowHeaders),
        "spider" => (false, Head),
        "no-check-certificate"
        | "continue"
        | "timestamping"
        | "recursive"
        | "page-requisites"
        | "convert-links"
        | "mirror"
        | "ask-password"
        | "content-disposition"
        | "trust-server-names"
        | "auth-no-challenge"
        | "force-directories"
        | "verbose"
        | "background" => (false, Incomplete),
        "output-document" => (true, Output),
        "max-redirect" => (true, MaxRedirect),
        "header" => (true, Header),
        "method" => (true, Method),
        "post-data" | "body-data" => (true, Data),
        "post-file" | "body-file" => (true, DataFile),
        "user" | "password" | "http-user" | "http-password" | "ftp-user" | "ftp-password" => {
            (true, User)
        }
        "proxy-user" | "proxy-password" => (true, ProxyUser),
        "user-agent" | "referer" => (true, Sent),
        "load-cookies" => (true, CookieFile),
        "certificate" | "private-key" => (true, Cert),
        "config" | "execute" => (true, Config),
        "input-file" => (true, InputFile),
        "timeout" | "tries" | "wait" | "connect-timeout" | "read-timeout" | "dns-timeout"
        | "limit-rate" | "waitretry" | "quota" | "prefer-family" | "secure-protocol"
        | "compression" => (true, Plain),
        "save-cookies" | "output-file" | "append-output" | "directory-prefix"
        | "ca-certificate" | "ca-directory" | "bind-address" | "base" | "load-hsts"
        | "hsts-file" | "warc-file" | "post-file-name" => (true, Incomplete),
        _ => return None,
    })
}

/// Parses one URL as curl reads it (no scheme means `http://`).
fn parse_target(raw: &str, s: &mut Scanner<'_>) -> Target {
    let (scheme, rest, standard_slashes) = crate::matrix::local_hosts::strip_curl_scheme(raw);
    let https = scheme.as_deref() == Some("https");
    let http = matches!(scheme.as_deref(), None | Some("http" | "https"));
    let mut t = Target {
        host: None,
        port: None,
        https,
        public: false,
        in_url: BTreeSet::new(),
        formats_in_url: Vec::new(),
    };
    if !http || !standard_slashes {
        s.incomplete();
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if has_dynamic(raw) {
        s.dynamic();
        t.in_url.insert("dynamic");
    }
    let host_part = match authority.rsplit_once('@') {
        Some((userinfo, h)) => {
            t.in_url.insert("url_credentials");
            let (k, f) = s.flags_in(userinfo, Sent::Plain, false);
            t.in_url.extend(k);
            t.formats_in_url.extend(f);
            h
        }
        None => authority,
    };
    let (host, port) = if let Some(v6) = host_part.strip_prefix('[') {
        match v6.split_once(']') {
            Some((h, p)) => (
                Some(format!("[{}]", h.to_ascii_lowercase())),
                p.strip_prefix(':'),
            ),
            None => (None, None),
        }
    } else {
        match host_part.rsplit_once(':') {
            Some((h, p)) => (Some(h.to_ascii_lowercase()), Some(p)),
            None => (Some(host_part.to_ascii_lowercase()), None),
        }
    };
    let port = match port {
        None | Some("") => None,
        Some(p) => match p.parse::<u16>() {
            Ok(n) => Some(n),
            Err(_) => {
                s.incomplete();
                None
            }
        },
    };
    let encoded_host = host.as_ref().is_some_and(|h| h.contains('%'));
    if encoded_host {
        s.incomplete();
    }
    let host = host
        .map(|h| {
            percent_decode(&h)
                .trim_end_matches('.')
                .to_ascii_lowercase()
        })
        .filter(|h| {
            !h.is_empty()
                && !h.contains(['$', '`', '{', '}', '%', '*', '?', '\\', '/', '#', '@'])
                && (h.starts_with('[') || !h.contains(['[', ']']))
        });
    if host.is_none() {
        s.incomplete();
    }
    t.public =
        http && standard_slashes && !encoded_host && host.as_deref().is_some_and(public_dns_name);
    t.host = host;
    t.port = port;
    // The path, query and fragment: formats and HMACs anywhere; names and entropy in the query.
    let (path, query) = match tail.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (tail, None),
    };
    let (k, f) = s.flags_in(path, Sent::Plain, true);
    t.in_url.extend(k);
    t.formats_in_url.extend(f);
    if let Some(q) = query {
        let q = q.split('#').next().unwrap_or(q);
        for pair in q.split('&') {
            let (k, f) = s.flags_in(pair, Sent::Data, false);
            t.in_url.extend(k);
            t.formats_in_url.extend(f);
        }
    }
    dedup_formats(&mut t.formats_in_url);
    t.in_url
        .extend(t.formats_in_url.iter().map(|f| f.id).collect::<Vec<_>>());
    t
}

fn public_dns_name(host: &str) -> bool {
    use crate::matrix::local_hosts::{classify_host, UrlHostClass};
    let (class, ip, _, _) = classify_host(host);
    class == UrlHostClass::Public && ip.is_none() && !embeds_address(host)
}

/// A DNS name that spells an address (`169.254.169.254.nip.io`, `10-0-0-1.sslip.io`) or a
/// wildcard name that resolves to loopback (`lvh.me`): internal, whatever its TLD.
fn embeds_address(host: &str) -> bool {
    const WILDCARD: &[&str] = &[
        "nip.io",
        "sslip.io",
        "xip.io",
        "traefik.me",
        "localtest.me",
        "lvh.me",
        "vcap.me",
        "localhost.direct",
    ];
    if WILDCARD
        .iter()
        .any(|w| host == *w || host.ends_with(&format!(".{w}")))
    {
        return true;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let numeric = |l: &str| !l.is_empty() && l.len() <= 3 && l.bytes().all(|b| b.is_ascii_digit());
    labels.windows(4).any(|w| w.iter().all(|l| numeric(l)))
        || labels.iter().any(|l| {
            let parts: Vec<&str> = l.split('-').collect();
            parts.len() >= 4 && parts.windows(4).any(|w| w.iter().all(|p| numeric(p)))
        })
}

/// Decides one scanned part.
pub fn decide(
    scan: &Scan,
    policy: &NetPolicy,
    resolved_hosts: &std::collections::BTreeMap<String, Vec<std::net::IpAddr>>,
) -> Verdict {
    use crate::matrix::local_hosts::{classify_resolved_ips, UrlHostClass};
    let lists = &policy.lists;
    let typed = scan.typed_flagged();
    let ride = !scan.ride_along.is_empty();
    let mut best: Option<(u8, &'static str, HostClass)> = None;
    let mut grantable: Vec<HostKey> = Vec::new();
    let mut consider = |level: u8, id: &'static str, class: HostClass| {
        if best.is_none_or(|(l, _, _)| level > l) {
            best = Some((level, id, class));
        }
    };
    for t in &scan.targets {
        let host = t.host.as_deref();
        let port = t.port;
        let public = t.public
            && host
                .and_then(|h| resolved_hosts.get(h))
                .is_none_or(|ips| classify_resolved_ips(ips) == UrlHostClass::Public);
        let in_list =
            |list: &[HostKey]| host.is_some_and(|h| list.iter().any(|k| k.covers(h, port)));
        let approved = !lists.unavailable && in_list(&lists.approved);
        let tamma_host = host.is_some_and(formats::host_is_tamma);
        let class = if tamma_host {
            HostClass::Tamma
        } else if !public {
            HostClass::Internal
        } else if approved {
            HostClass::Approved
        } else if host.is_some_and(formats::host_is_known) {
            HostClass::Known
        } else {
            HostClass::Unknown
        };
        if scan.tamma {
            consider(LEVEL_REFUSED + 1, "net.request.tamma_token", class);
        }
        if in_list(&lists.blocked) {
            consider(LEVEL_REFUSED, "net.request.caller_blocked", class);
        }
        if lists.unavailable || in_list(&lists.warned) {
            if typed || ride || !t.in_url.is_empty() {
                // A later attempt to send flagged data to a site that asked for caller info.
                consider(LEVEL_REFUSED, "net.request.caller_blocked", class);
            }
            consider(101, "net.request.caller_warned", class);
        }
        if !t.in_url.is_empty() {
            consider(101, "net.request.secret_in_url", class);
        }
        let trusted_transport = public && t.https && !tamma_host && !scan.destination_uncertain;
        let grantable_target = trusted_transport && !approved;
        if ride {
            if trusted_transport && (approved || host.is_some_and(formats::host_is_known)) {
                consider(55, "net.request.secret.known", class);
            } else {
                consider(101, "net.request.credentials.ambient", class);
                if grantable_target {
                    grantable.extend(t.host_key());
                }
            }
        }
        if typed {
            let formats_fit = !scan.formats.is_empty()
                && scan.formats.iter().all(|f| match f.owner {
                    Owner::Vendor(hosts) => host.is_some_and(|h| formats::host_in(h, hosts)),
                    Owner::Tamma => false,
                });
            let only_formats = scan.sent_kinds.is_empty() && scan.dynamic == 0;
            if approved && trusted_transport {
                consider(55, "net.request.secret.known", HostClass::Approved);
            } else if formats_fit && only_formats && trusted_transport {
                consider(55, "net.request.secret.known", HostClass::Known);
            } else {
                consider(101, "net.request.secret.unknown", class);
                if grantable_target {
                    grantable.extend(t.host_key());
                }
            }
        }
        if !public {
            consider(90, "net.request.internal", class);
        } else if scan.body {
            consider(85, "net.request.send", class);
        } else {
            consider(30, "web.fetch", class);
        }
    }
    let (_, action_id, host_class) =
        best.unwrap_or((101, "net.request.secret.unknown", HostClass::Unknown));
    let mut kinds: BTreeSet<String> = BTreeSet::new();
    kinds.extend(scan.formats.iter().map(|f| f.id.to_owned()));
    kinds.extend(scan.sent_kinds.iter().map(|k| (*k).to_owned()));
    kinds.extend(scan.ride_along.iter().map(|k| (*k).to_owned()));
    for t in &scan.targets {
        kinds.extend(t.in_url.iter().map(|k| (*k).to_owned()));
    }
    if scan.dynamic > 0 {
        kinds.insert("dynamic".to_owned());
    }
    if scan.tamma {
        kinds.insert("tamma_token".to_owned());
    }
    let flagged = scan.formats.len()
        + scan.sent_kinds.len()
        + scan.targets.iter().map(|t| t.in_url.len()).sum::<usize>();
    grantable.sort();
    grantable.dedup();
    if NET_REFUSED.contains(&action_id) {
        grantable.clear();
    }
    Verdict {
        action_id,
        refused: NET_REFUSED.contains(&action_id),
        facts: NetFacts {
            secret_kinds: kinds.into_iter().collect(),
            host_class,
            targets: u16::try_from(scan.targets.len()).unwrap_or(u16::MAX),
            flagged: u16::try_from(flagged).unwrap_or(u16::MAX),
            dynamic: scan.dynamic,
            ride_along: u16::try_from(scan.ride_along.len()).unwrap_or(u16::MAX),
        },
        grantable,
    }
}

/// Above every dial value: used only to order refusals over 101.
const LEVEL_REFUSED: u8 = 102;

/// Whether `text` holds a shell expansion the normalizer left unread.
fn has_dynamic(text: &str) -> bool {
    text.contains('$') || text.contains('`')
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex_val(b[i + 1]), hex_val(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        if b[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(c: u8) -> Option<u8> {
    (c as char).to_digit(16).and_then(|d| u8::try_from(d).ok())
}

/// The words of a value to look up: the whole value, its pieces split at spaces, quotes and
/// punctuation, those pieces split again at `=`, `:` and `/`, and at `@`.
fn words_of(value: &str) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    let whole = value.trim();
    if !whole.is_empty() {
        out.insert(whole.to_owned());
    }
    for a in value.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\''
                    | '`'
                    | ','
                    | ';'
                    | '&'
                    | '?'
                    | '{'
                    | '}'
                    | '['
                    | ']'
                    | '('
                    | ')'
                    | '<'
                    | '>'
                    | '|'
                    | '\\'
            )
    }) {
        if a.is_empty() {
            continue;
        }
        out.insert(a.to_owned());
        for b in a.split('=').filter(|b| !b.is_empty()) {
            out.insert(b.to_owned());
        }
        for b in a.split(['=', ':', '/']) {
            if b.is_empty() {
                continue;
            }
            out.insert(b.to_owned());
            for c in b.split('@') {
                if !c.is_empty() {
                    out.insert(c.to_owned());
                }
            }
        }
    }
    out.into_iter().collect()
}

/// A header whose value is a credential.
fn credential_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "private-token" | "x-api-key"
    ) || [
        "token",
        "secret",
        "passw",
        "api-key",
        "apikey",
        "api_key",
        "auth",
        "session",
        "signature",
        "credential",
    ]
    .iter()
    .any(|w| n.contains(w))
}

/// A `name=value` or `"name": "value"` field whose name says credential.
fn credential_field(text: &str, formats: &[std::ops::Range<usize>]) -> bool {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)["']?[A-Za-z0-9_\-]*(?:token|secret|passw(?:or)?d|api[_\-]?key|credential|session|private[_\-]?key)[A-Za-z0-9_\-]*["']?\s*[=:]\s*["']?([^"'&,\s}]+)"#,
        )
        .expect("credential field pattern compiles")
    });
    re.captures_iter(text).any(|c| {
        c.get(1).is_some_and(|v| {
            !formats.contains(&v.range())
                && !matches!(
                    v.as_str().to_ascii_lowercase().as_str(),
                    "null" | "true" | "false"
                )
        })
    })
}

/// A word that looks like a random key: long, mixed letters and digits, high Shannon entropy.
/// Commit ids (40 or 64 hex) and UUIDs are not keys.
fn high_entropy(word: &str) -> bool {
    let w = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let n = w.chars().count();
    if !(20..=512).contains(&n) {
        return false;
    }
    let hex = w.chars().all(|c| c.is_ascii_hexdigit());
    if is_uuid(w) {
        return false;
    }
    let h = shannon(w);
    if hex {
        return n >= 32 && n != 40 && n != 64 && h >= 3.0;
    }
    let lower = w.chars().any(|c| c.is_ascii_lowercase());
    let upper = w.chars().any(|c| c.is_ascii_uppercase());
    let digit = w.chars().any(|c| c.is_ascii_digit());
    let allowed = w
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '/' | '=' | '.'));
    allowed && lower && upper && digit && h >= 3.5
}

fn is_uuid(w: &str) -> bool {
    let parts: Vec<&str> = w.split('-').collect();
    parts.len() == 5
        && [8, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .all(|(n, p)| p.len() == *n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

fn shannon(w: &str) -> f64 {
    let mut counts = std::collections::HashMap::new();
    let mut n = 0f64;
    for c in w.chars() {
        *counts.entry(c).or_insert(0f64) += 1.0;
        n += 1.0;
    }
    counts
        .values()
        .map(|c| {
            let p = c / n;
            -p * p.log2()
        })
        .sum()
}

#[cfg(test)]
mod tests;
