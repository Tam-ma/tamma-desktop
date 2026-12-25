//! The published flow definitions on this computer (#962 W0): which index is trusted, which
//! version of each flow a new run uses, and the files behind them. The contract is
//! `docs/STORE.md` in Tam-ma/flows. Nothing here uses the network: the daemon fetches and hands
//! the bytes over (`tammad::flow_store`).
//!
//! One folder per store address, so a test folder's high `seq` never blocks the real store:
//!
//! ```text
//! index.json                   the signed index in use, as it was fetched
//! index.etag.json              its ETag, with the sha256 of the index it belongs to
//! trusted.json                 the highest seq ever trusted, and that payload's sha256
//! flows/<id>/<version>.json    the versions in use
//! prompts/<role>/<action>/<sha256>.md   the prompt texts in use, named as the index names them
//! ```
//!
//! Trusting an index writes `trusted.json` first, so a crash between the two writes leaves an
//! older index that was trusted before. It still loads: the rollback rule is for fetched ones.
//!
//! Each flow stands alone. A version not downloaded yet, or with other bytes than the index
//! says, holds back only its own flow, and never gives way to an older version. Only a version
//! whose bytes are right but that this app cannot run does.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tamma_core::act_own::{self, OwnAct};

use crate::error::WorkflowError;
use crate::events::ev;
use crate::flow_tooling::{
    hex_sha256, is_flow_id, parse_json, INDEX_SCHEMA, MAX_INDEX_BYTES, MAX_VERSION_BYTES,
    SIGNED_INDEX_SCHEMA,
};
use crate::orc::{ensure_orc, record_message, OrcMessage};
use crate::provider_health::chat_project;
use crate::service::Workflows;
use crate::shared_flows::{self, Broken, FlowVersion, Loaded, SharedFlow, ENGINE_API_VERSION};

/// The store this app reads.
pub const TARGET: &str = "desktop";
/// What the signature covers before the payload.
const SIGNED_PREFIX: &[u8] = b"tamma-flow-index.v1\n";
/// The channels a store has; the last part of its address names one.
pub const CHANNELS: [&str; 2] = ["production", "staging"];

/// How many signatures of an index are looked at: more than there are ever keys.
const MAX_SIGNATURES: usize = 8;
/// The longest ETag kept.
const MAX_ETAG_BYTES: usize = 256;
/// The largest prompt file downloaded from the R2 store (256 KiB).
pub const MAX_PROMPT_BYTES: usize = 256 * 1024;

/// A public key whose signature makes an index trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedKey {
    pub key_id: String,
    pub public_key: [u8; 32],
}

/// The keys built into the app: the current one and the next (`flows/keys.json`, a copy of the
/// flows repository's). Dropping one takes a release.
pub fn built_in_keys() -> Vec<TrustedKey> {
    #[derive(Deserialize)]
    struct Keys {
        keys: Vec<Key>,
    }
    #[derive(Deserialize)]
    struct Key {
        key_id: String,
        public_key: String,
    }
    let keys: Keys = serde_json::from_str(include_str!("../flows/keys.json"))
        .expect("the built-in flow keys are valid");
    keys.keys
        .into_iter()
        .map(|k| TrustedKey {
            key_id: k.key_id,
            public_key: URL_SAFE_NO_PAD
                .decode(k.public_key)
                .ok()
                .and_then(|b| b.try_into().ok())
                .expect("a built-in flow key is 32 bytes"),
        })
        .collect()
}

/// Why an index or a version was not taken. Safe to log: it never quotes what was read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("it is larger than {0} bytes")]
    TooLarge(usize),
    #[error("it is not a signed flow index")]
    NotAnIndex,
    #[error("its format is not one this app knows")]
    UnknownSchema,
    #[error("no built-in key signed it")]
    Signature,
    #[error("it is for another target or channel")]
    OtherStore,
    #[error("its seq {got} is below {trusted}, the highest one trusted")]
    Older { got: u64, trusted: u64 },
    #[error("its seq {0} was trusted before with other content")]
    Changed(u64),
    #[error("its size or sha256 is not the one in the index")]
    WrongBytes,
    #[error("it could not be saved: {0}")]
    Save(std::io::ErrorKind),
}

impl From<std::io::Error> for Refused {
    fn from(e: std::io::Error) -> Self {
        Refused::Save(e.kind())
    }
}

/// Version requirement on the Desktop release, sitting beside `requires` in the signed index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MinDesktop {
    Version(FlowVersion),
    Invalid,
}

/// One published version as the index lists it.
#[derive(Debug, Clone, PartialEq)]
struct Listed {
    sha256: String,
    size: u64,
    requires: Value,
    min_desktop: Option<MinDesktop>,
}

#[derive(Debug, Clone, PartialEq)]
struct Entry {
    active: FlowVersion,
    versions: BTreeMap<FlowVersion, Listed>,
}

/// One published prompt as the index lists it (`prompts["<role>/<action>"]`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ListedPrompt {
    role: String,
    action: String,
    path: String,
    sha256: String,
    size: u64,
    version: Option<u64>,
    variables: Vec<String>,
}

/// One downloaded and verified prompt from the R2 store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPrompt {
    pub key: String,
    pub role: String,
    pub action: String,
    pub sha256: String,
    pub version: Option<u64>,
    pub variables: Vec<String>,
    pub raw: String,
}

/// Why one prompt entry of the index was not taken. Safe to log: a code, never what was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptRefusal {
    /// The key is not `<role>/<action>` with plain names.
    Key,
    /// `sha256` is not 64 lowercase hex digits.
    Sha256,
    /// `size` is missing, 0 or above [`MAX_PROMPT_BYTES`].
    Size,
    /// `path` is neither `prompts/<role>/<action>/<sha256>.md` nor `prompts/<role>/<action>.md`
    /// for this entry's key and `sha256`.
    Path,
    /// `prompts` is there but is not an object; no entry of it was read.
    NotAnObject,
}

impl PromptRefusal {
    /// The code a log line carries.
    pub fn code(self) -> &'static str {
        match self {
            PromptRefusal::Key => "key_not_role_action",
            PromptRefusal::Sha256 => "sha256_not_hex",
            PromptRefusal::Size => "size_out_of_range",
            PromptRefusal::Path => "path_not_for_key_and_sha256",
            PromptRefusal::NotAnObject => "prompts_not_an_object",
        }
    }
}

/// A prompt entry of the index this app did not take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedPrompt {
    /// The entry's key as the index has it (`*` when `prompts` is not an object).
    pub key: String,
    pub reason: PromptRefusal,
}

/// The longest part of a refused key a log line shows.
const MAX_LOGGED_KEY_CHARS: usize = 130;

/// A name read from the index or the disk as a log line shows it: cut short and escaped.
fn shown_name(name: &str) -> String {
    let cut: String = name.chars().take(MAX_LOGGED_KEY_CHARS).collect();
    cut.escape_debug().to_string()
}

/// Logs each prompt entry in `each`, by key and reason code, then one line with how many of the
/// index's `listed` prompt entries were refused in all. Never the prompt text or a file's bytes.
pub fn log_refused_prompts(each: &[&RefusedPrompt], refused: usize, listed: usize) {
    for r in each {
        tracing::warn!(prompt = %shown_name(&r.key), reason = r.reason.code(), "a prompt entry of the flow index was refused");
    }
    if refused > 0 {
        tracing::warn!(
            refused,
            listed,
            "prompt entries of the flow index were refused; a stage that needs one cannot start"
        );
    }
}

/// All verified prompts currently available from the R2 store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadedPrompts {
    /// Keyed by `<role>/<action>`.
    pub prompts: BTreeMap<String, StoredPrompt>,
    /// Keys listed in the index whose verified bytes are not downloaded yet.
    pub downloading: BTreeSet<String>,
    /// True when no signed index has been downloaded yet.
    pub no_index: bool,
    /// The index `seq` these prompts came from (for pinning per run).
    pub seq: Option<u64>,
    /// How many prompt entries the index lists, refused ones included.
    pub listed: usize,
    /// The keys of those this app refused ([`Chosen::refused_prompts`] says why).
    pub refused: BTreeSet<String>,
    /// No prompt store answers on this computer (none is set up, or nothing checks it): what is
    /// here is all there will be, so a stage waits for nothing.
    pub store_off: bool,
}

impl LoadedPrompts {
    /// Converts the loaded store prompts into the `roles/<role>/<action> -> raw` map used as the
    /// base prompt layer by Settings and local stage prompt resolution.
    pub fn to_role_map(&self) -> BTreeMap<String, String> {
        self.prompts
            .values()
            .map(|p| (format!("roles/{}/{}", p.role, p.action), p.raw.clone()))
            .collect()
    }

    /// These prompts, keeping `previous`'s verified copy of each prompt still downloading: a
    /// new index that changes a prompt never takes away the one in use before the new one has
    /// arrived (offline, the earlier verified copy goes on answering).
    pub fn keeping_from(mut self, previous: &LoadedPrompts) -> LoadedPrompts {
        for key in &self.downloading {
            if let Some(old) = previous.prompts.get(key) {
                self.prompts
                    .entry(key.clone())
                    .or_insert_with(|| old.clone());
            }
        }
        self
    }
}

/// A prompt file the chosen set lacks and needs to download.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct WantedPrompt {
    pub key: String,
    pub role: String,
    pub action: String,
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

/// A verified index. A flow whose entry is not usable is `None`: only that flow is off.
#[derive(Debug, Clone, PartialEq)]
struct Index {
    seq: u64,
    payload_sha256: String,
    flows: BTreeMap<String, Option<Entry>>,
    /// The flows the store switched off (`enabled` exactly JSON `false`), read before anything
    /// else in their entry: off stays off however broken the rest of the entry is. No new run
    /// starts; a usable version is still chosen and kept, so runs already going finish.
    off: BTreeSet<String>,
    /// The flows whose `enabled` is there but not a JSON boolean: the switch cannot be read.
    /// Their entry is broken ([`entry`]); coding and debug are held as off on it.
    unreadable: BTreeSet<String>,
    prompts: BTreeMap<String, ListedPrompt>,
    refused_prompts: Vec<RefusedPrompt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Trusted {
    seq: u64,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
struct SavedEtag {
    etag: String,
    index_sha256: String,
}

/// A version the chosen set lacks.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Wanted {
    pub id: String,
    pub version: FlowVersion,
    sha256: String,
    size: u64,
}

impl Wanted {
    /// Where the version is, from the store's address.
    pub fn path(&self) -> String {
        version_path(&self.id, self.version)
    }
}

/// A version passed over for an older one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub id: String,
    pub version: FlowVersion,
    pub sha256: String,
    pub reason: String,
    /// Its `min_desktop` names a newer Tamma: the version is not meant for this app.
    pub for_newer_app: bool,
}

/// What the saved index and files give now.
#[derive(Debug, Default)]
pub struct Chosen {
    /// What new runs use.
    pub loaded: Loaded,
    /// The versions to fetch.
    pub wanted: Vec<Wanted>,
    pub skipped: Vec<Skipped>,
    /// The files the choice read.
    used: BTreeSet<(String, String)>,
    /// Verified prompts loaded from the R2 store.
    pub prompts: LoadedPrompts,
    /// Prompt files still needing download.
    pub wanted_prompts: Vec<WantedPrompt>,
    /// Relative paths of prompt files in use (protected from pruning).
    used_prompts: BTreeSet<String>,
    /// The index's prompt entries this app did not take.
    pub refused_prompts: Vec<RefusedPrompt>,
}

fn version_path(id: &str, version: FlowVersion) -> String {
    format!("flows/{id}/{version}.json")
}

/// The path of an older index's prompt entry: one object per prompt.
fn flat_prompt_path(role: &str, action: &str) -> String {
    format!("prompts/{role}/{action}.md")
}

/// The path STORE.md names: one object per text of a prompt, named by its sha256.
fn hashed_prompt_path(role: &str, action: &str, sha256: &str) -> String {
    format!("prompts/{role}/{action}/{sha256}.md")
}

fn is_valid_prompt_ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && !s.starts_with('-')
        && !is_windows_reserved(s)
}

/// A name Windows keeps for a device (`con`, `prn`, `aux`, `nul`, `com1`-`com9`, `lpt1`-`lpt9`),
/// in any case: a file or folder with it cannot be made there.
fn is_windows_reserved(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let numbered = |prefix: &str| {
        lower
            .strip_prefix(prefix)
            .is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']))
    };
    matches!(lower.as_str(), "con" | "prn" | "aux" | "nul") || numbered("com") || numbered("lpt")
}

/// The running Desktop release version (`major.minor.patch`, ignoring any pre-release or build
/// metadata suffix).
pub fn current_app_version() -> FlowVersion {
    let raw = env!("CARGO_PKG_VERSION");
    let core = raw.split(['-', '+']).next().unwrap_or(raw);
    FlowVersion::try_from(core.to_owned()).expect("CARGO_PKG_VERSION starts with major.minor.patch")
}

/// The saved store of one address.
#[derive(Debug)]
pub struct FlowStore {
    dir: PathBuf,
    channel: String,
    keys: Vec<TrustedKey>,
    app_version: FlowVersion,
    trusted: Option<Trusted>,
    index: Option<Index>,
}

impl FlowStore {
    /// Opens what `root` (`TAMMA_HOME/flows`) holds for the store at `address`, whose last part
    /// names its channel. Nothing saved, or a damaged file, is not an error: there are no
    /// flows until an index is taken.
    pub fn open(root: &Path, address: &str, channel: &str, keys: Vec<TrustedKey>) -> FlowStore {
        let mut store = FlowStore {
            dir: root.join(&hex_sha256(address.as_bytes())[..16]),
            channel: channel.to_owned(),
            keys,
            app_version: current_app_version(),
            trusted: None,
            index: None,
        };
        store.reload();
        store
    }

    /// Overrides the Desktop release version used when evaluating `min_desktop` entries.
    pub fn with_app_version(mut self, version: FlowVersion) -> Self {
        self.app_version = version;
        self
    }

    /// Reads and verifies the saved index again; whether it is usable. One that is not leaves
    /// the index read before in use.
    pub fn reload(&mut self) -> bool {
        let saved = read_capped(&self.dir.join("index.json"), MAX_INDEX_BYTES)
            .and_then(|bytes| self.verify(&bytes).ok());
        let usable = saved.is_some();
        self.index = saved.or(self.index.take());
        let saved: Option<Trusted> = read_capped(&self.dir.join("trusted.json"), MAX_INDEX_BYTES)
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let of_index = self.index.as_ref().map(|i| Trusted {
            seq: i.seq,
            sha256: i.payload_sha256.clone(),
        });
        // The highest ever trusted: the saved mark, or with none the saved index's own.
        self.trusted = [self.trusted.take(), of_index, saved]
            .into_iter()
            .flatten()
            .max_by_key(|t| t.seq);
        usable
    }

    /// The ETag to ask with: only beside the usable index it came with.
    pub fn etag(&self) -> Option<String> {
        self.index.as_ref()?;
        let saved: SavedEtag = serde_json::from_slice(&read_capped(
            &self.dir.join("index.etag.json"),
            MAX_INDEX_BYTES,
        )?)
        .ok()?;
        let index = read_capped(&self.dir.join("index.json"), MAX_INDEX_BYTES)?;
        (saved.index_sha256 == hex_sha256(&index) && is_etag(&saved.etag)).then_some(saved.etag)
    }

    /// Forgets the ETag, so the next question has no condition.
    pub fn drop_etag(&self) {
        match remove(&self.dir.join("index.etag.json")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!(error = %e.kind(), "the flow index's ETag was not deleted");
            }
            _ => {}
        }
    }

    /// The most recent seq trusted.
    pub fn seq(&self) -> Option<u64> {
        self.trusted.as_ref().map(|t| t.seq)
    }

    /// Takes a fetched index: verifies it, refuses one older than any trusted before, and saves
    /// it. A refused one changes nothing. An `etag` that is not well-formed, or cannot be saved,
    /// is only not kept.
    pub fn take_index(&mut self, bytes: &[u8], etag: Option<&str>) -> Result<(), Refused> {
        let index = self.verify(bytes)?;
        if let Some(t) = &self.trusted {
            if index.seq < t.seq {
                return Err(Refused::Older {
                    got: index.seq,
                    trusted: t.seq,
                });
            }
            if index.seq == t.seq && index.payload_sha256 != t.sha256 {
                return Err(Refused::Changed(index.seq));
            }
        }
        let trusted = Trusted {
            seq: index.seq,
            sha256: index.payload_sha256.clone(),
        };
        write(&self.dir.join("trusted.json"), &json_bytes(&trusted)?)?;
        self.trusted = Some(trusted);
        write(&self.dir.join("index.json"), bytes)?;
        self.index = Some(index);
        if let Some(etag) = etag.filter(|e| is_etag(e)) {
            let saved = SavedEtag {
                etag: etag.to_owned(),
                index_sha256: hex_sha256(bytes),
            };
            let saved = json_bytes(&saved)
                .and_then(|b| write(&self.dir.join("index.etag.json"), &b).map_err(Refused::from));
            if let Err(reason) = saved {
                tracing::warn!(%reason, "the flow index was taken without its ETag");
            }
        }
        Ok(())
    }

    /// Takes the bytes fetched for `wanted`, if they are the ones the index lists.
    pub fn take_version(&self, wanted: &Wanted, bytes: &[u8]) -> Result<(), Refused> {
        if bytes.len() as u64 != wanted.size || hex_sha256(bytes) != wanted.sha256 {
            return Err(Refused::WrongBytes);
        }
        write(&self.dir.join(wanted.path()), bytes)?;
        Ok(())
    }

    /// Takes the bytes fetched for `wanted` prompt, if they match the index's size and sha256.
    pub fn take_prompt(&self, wanted: &WantedPrompt, bytes: &[u8]) -> Result<(), Refused> {
        if bytes.len() > MAX_PROMPT_BYTES {
            return Err(Refused::TooLarge(MAX_PROMPT_BYTES));
        }
        if bytes.len() as u64 != wanted.size || hex_sha256(bytes) != wanted.sha256 {
            return Err(Refused::WrongBytes);
        }
        if std::str::from_utf8(bytes).is_err() {
            return Err(Refused::WrongBytes);
        }
        write(&self.dir.join(&wanted.path), bytes)?;
        Ok(())
    }

    /// The version of each flow a new run uses: the newest not above `active` whose every
    /// requirement this app meets and that loads. Also loads all verified R2 store prompts.
    pub fn choose(&self) -> Chosen {
        let mut out = Chosen::default();
        let Some(index) = &self.index else {
            out.loaded.no_index = true;
            out.prompts.no_index = true;
            return out;
        };
        out.prompts.seq = Some(index.seq);
        out.loaded.turned_off = index.off.clone();
        out.loaded.switch_unreadable = index.unreadable.clone();
        out.prompts.listed = index.prompts.len() + index.refused_prompts.len();
        out.prompts.refused = index
            .refused_prompts
            .iter()
            .map(|r| r.key.clone())
            .collect();
        out.refused_prompts = index.refused_prompts.clone();
        for (id, entry) in &index.flows {
            match entry {
                Some(entry) => self.choose_one(id, entry, &mut out),
                None => out.loaded.broken.push(Broken {
                    id: id.clone(),
                    version: None,
                    reason: "its entry in the flow index is not usable".into(),
                }),
            }
        }
        for (key, listed) in &index.prompts {
            match self.read_prompt(listed) {
                Some(raw) => {
                    out.used_prompts.insert(listed.path.clone());
                    out.prompts.prompts.insert(
                        key.clone(),
                        StoredPrompt {
                            key: key.clone(),
                            role: listed.role.clone(),
                            action: listed.action.clone(),
                            sha256: listed.sha256.clone(),
                            version: listed.version,
                            variables: listed.variables.clone(),
                            raw,
                        },
                    );
                }
                None => {
                    out.prompts.downloading.insert(key.clone());
                    out.wanted_prompts.push(WantedPrompt {
                        key: key.clone(),
                        role: listed.role.clone(),
                        action: listed.action.clone(),
                        path: listed.path.clone(),
                        sha256: listed.sha256.clone(),
                        size: listed.size,
                    });
                }
            }
        }
        crate::shared_flows::refuse_cycles(&mut out.loaded);
        out
    }

    fn choose_one(&self, id: &str, entry: &Entry, out: &mut Chosen) {
        enum TryResult {
            Done,
            Skip(String),
        }
        let try_version = |version: FlowVersion, listed: &Listed, out: &mut Chosen| -> TryResult {
            let reason = match unmet(&listed.requires) {
                Some(reason) => reason,
                None => {
                    let Some(bytes) = self.read_version(id, version, listed) else {
                        out.loaded.downloading.insert(id.to_owned());
                        out.wanted.push(Wanted {
                            id: id.to_owned(),
                            version,
                            sha256: listed.sha256.clone(),
                            size: listed.size,
                        });
                        return TryResult::Done;
                    };
                    out.used.insert((id.to_owned(), version.to_string()));
                    match load_version(id, version, &bytes) {
                        Ok(flow) => {
                            out.loaded.flows.push(flow);
                            return TryResult::Done;
                        }
                        Err(reason) => reason,
                    }
                }
            };
            TryResult::Skip(reason)
        };

        // Primary pass (newest listed version first):
        // - An entry with `min_desktop` fits iff `min_desktop <= self.app_version`.
        // - An entry without `min_desktop` counts as fitting ONLY if it is `entry.active`.
        for (version, listed) in entry.versions.iter().rev() {
            let reason = match listed.min_desktop {
                Some(MinDesktop::Version(min_ver)) if min_ver <= self.app_version => {
                    match try_version(*version, listed, out) {
                        TryResult::Done => return,
                        TryResult::Skip(reason) => reason,
                    }
                }
                Some(MinDesktop::Version(min_ver)) => {
                    format!("it needs Tamma {min_ver} or newer")
                }
                Some(MinDesktop::Invalid) => "its min_desktop version is not valid".to_owned(),
                None if *version == entry.active => match try_version(*version, listed, out) {
                    TryResult::Done => return,
                    TryResult::Skip(reason) => reason,
                },
                None => continue,
            };
            let for_newer_app = matches!(
                listed.min_desktop,
                Some(MinDesktop::Version(min_ver)) if min_ver > self.app_version
            );
            out.skipped.push(Skipped {
                id: id.to_owned(),
                version: *version,
                sha256: listed.sha256.clone(),
                reason,
                for_newer_app,
            });
        }

        // Fallback pass: when no fitting `min_desktop` version or `active` version could run,
        // fall back through older versions below `active` that omit `min_desktop`, as before.
        for (version, listed) in entry.versions.range(..entry.active).rev() {
            if listed.min_desktop.is_some() {
                continue;
            }
            match try_version(*version, listed, out) {
                TryResult::Done => return,
                // Only versions without `min_desktop` come here.
                TryResult::Skip(reason) => out.skipped.push(Skipped {
                    id: id.to_owned(),
                    version: *version,
                    sha256: listed.sha256.clone(),
                    reason,
                    for_newer_app: false,
                }),
            }
        }
        out.loaded.broken.push(Broken {
            id: id.to_owned(),
            version: Some(entry.active.to_string()),
            reason: "this app can run none of its published versions".into(),
        });
    }

    /// A saved version, when its bytes are the ones the index lists.
    fn read_version(&self, id: &str, version: FlowVersion, listed: &Listed) -> Option<Vec<u8>> {
        read_capped(&self.dir.join(version_path(id, version)), MAX_VERSION_BYTES)
            .filter(|b| b.len() as u64 == listed.size && hex_sha256(b) == listed.sha256)
    }

    /// A saved prompt, when its bytes match the index's size, sha256, and UTF-8 validity.
    fn read_prompt(&self, listed: &ListedPrompt) -> Option<String> {
        let bytes = read_capped(&self.dir.join(&listed.path), MAX_PROMPT_BYTES)
            .filter(|b| b.len() as u64 == listed.size && hex_sha256(b) == listed.sha256)?;
        String::from_utf8(bytes).ok()
    }

    /// Deletes every version and prompt file that neither the choice read nor an unfinished run
    /// (`running`, as `(id, version)`) uses. One skipped because it does not load stays too, or
    /// each refresh would fetch it again.
    pub fn prune(&self, chosen: &Chosen, running: &BTreeSet<(String, String)>) {
        // A folder that is a link is never followed: only what this store made is deleted.
        for flow in entries(&self.dir.join("flows")).filter(is_real_dir) {
            let id = flow.file_name().to_string_lossy().into_owned();
            for file in entries(&flow.path()) {
                let name = file.file_name().to_string_lossy().into_owned();
                let version = name.strip_suffix(".json").unwrap_or(&name).to_owned();
                let key = (id.clone(), version);
                if chosen.used.contains(&key) || running.contains(&key) {
                    continue;
                }
                if let Err(e) = remove(&file.path()) {
                    tracing::warn!(flow = %shown_name(&key.0), version = %shown_name(&key.1), error = %e.kind(), "an unused flow version was not deleted");
                }
            }
        }
        // `prompts/<role>/<action>.md` and `prompts/<role>/<action>/<sha256>.md`.
        for role_dir in entries(&self.dir.join("prompts")).filter(is_real_dir) {
            let role = role_dir.file_name().to_string_lossy().into_owned();
            for file in entries(&role_dir.path()) {
                let name = file.file_name().to_string_lossy().into_owned();
                let rel = format!("prompts/{role}/{name}");
                if is_real_dir(&file) {
                    for text in entries(&file.path()) {
                        let text_name = text.file_name().to_string_lossy().into_owned();
                        let rel = format!("{rel}/{text_name}");
                        self.prune_prompt(
                            chosen,
                            &rel,
                            &text.path(),
                            (role.as_str(), name.as_str()),
                        );
                    }
                } else {
                    let action = name.strip_suffix(".md").unwrap_or(&name);
                    self.prune_prompt(chosen, &rel, &file.path(), (role.as_str(), action));
                }
            }
        }
    }

    /// Deletes the prompt file at `path` (`rel` in the store) unless the choice uses it. A log
    /// line names only its `(role, action)`, as found on disk, escaped.
    fn prune_prompt(&self, chosen: &Chosen, rel: &str, path: &Path, (role, action): (&str, &str)) {
        if chosen.used_prompts.contains(rel) {
            return;
        }
        if let Err(e) = remove(path) {
            tracing::warn!(role = %shown_name(role), action = %shown_name(action), error = %e.kind(), "an unused prompt file was not deleted");
        }
    }

    fn verify(&self, bytes: &[u8]) -> Result<Index, Refused> {
        if bytes.len() > MAX_INDEX_BYTES {
            return Err(Refused::TooLarge(MAX_INDEX_BYTES));
        }
        let envelope = parse_json(bytes).map_err(|_| Refused::NotAnIndex)?;
        if envelope["schema"] != SIGNED_INDEX_SCHEMA {
            return Err(Refused::UnknownSchema);
        }
        let payload = envelope["payload"]
            .as_str()
            .and_then(|p| URL_SAFE_NO_PAD.decode(p).ok())
            .ok_or(Refused::NotAnIndex)?;
        let signed = [SIGNED_PREFIX, &payload].concat();
        let by_a_key = |s: &Value| {
            let key = self
                .keys
                .iter()
                .find(|k| s["key_id"] == k.key_id.as_str())?;
            let sig = URL_SAFE_NO_PAD.decode(s["sig"].as_str()?).ok()?;
            let sig = Signature::from_slice(&sig).ok()?;
            let key = VerifyingKey::from_bytes(&key.public_key).ok()?;
            key.verify_strict(&signed, &sig).ok()
        };
        let signatures = envelope["signatures"].as_array();
        if !signatures.is_some_and(|all| {
            all.iter()
                .take(MAX_SIGNATURES)
                .any(|s| by_a_key(s).is_some())
        }) {
            return Err(Refused::Signature);
        }
        let doc = parse_json(&payload).map_err(|_| Refused::NotAnIndex)?;
        if doc["schema"] != INDEX_SCHEMA {
            return Err(Refused::UnknownSchema);
        }
        if doc["target"] != TARGET || doc["channel"] != self.channel.as_str() {
            return Err(Refused::OtherStore);
        }
        let (Some(seq), Some(flows)) = (doc["seq"].as_u64(), doc["flows"].as_object()) else {
            return Err(Refused::NotAnIndex);
        };
        let mut prompts = BTreeMap::new();
        let mut refused_prompts = Vec::new();
        match doc.get("prompts") {
            // STORE.md: a reader takes a missing one as empty.
            None | Some(Value::Null) => {}
            Some(Value::Object(raw_prompts)) => {
                for (key, p) in raw_prompts {
                    match prompt_entry(key, p) {
                        Ok(listed) => {
                            prompts.insert(key.clone(), listed);
                        }
                        Err(reason) => refused_prompts.push(RefusedPrompt {
                            key: key.clone(),
                            reason,
                        }),
                    }
                }
            }
            Some(_) => refused_prompts.push(RefusedPrompt {
                key: "*".into(),
                reason: PromptRefusal::NotAnObject,
            }),
        }
        Ok(Index {
            seq,
            payload_sha256: hex_sha256(&payload),
            flows: flows
                .iter()
                .map(|(id, e)| (id.clone(), entry(id, e)))
                .collect(),
            off: flows
                .iter()
                .filter(|(_, e)| e.get("enabled") == Some(&Value::Bool(false)))
                .map(|(id, _)| id.clone())
                .collect(),
            unreadable: flows
                .iter()
                .filter(|(_, e)| !matches!(e.get("enabled"), None | Some(Value::Bool(_))))
                .map(|(id, _)| id.clone())
                .collect(),
            prompts,
            refused_prompts,
        })
    }
}

/// What the person is told when no flow is here to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// None was downloaded yet.
    Missing,
    /// They are here, and this app can run none of them: it is too old, or the index is at fault.
    Unusable,
}

impl Notice {
    /// The mailbox kind of the message, also its code.
    pub fn kind(self) -> &'static str {
        match self {
            Notice::Missing => "flows.missing",
            Notice::Unusable => "flows.unusable",
        }
    }

    fn text(self) -> &'static str {
        match self {
            Notice::Missing => "I couldn't download Tamma's flows yet, so anything that needs one can't start. I'll keep trying. If this computer is offline, connect it to the internet once.",
            Notice::Unusable => "I downloaded Tamma's flows, but this version of Tamma can't use them, so anything that needs one can't start. I'll keep checking. If there's an update for Tamma, please install it.",
        }
    }
}

impl Chosen {
    /// What to tell the person after a check: nothing while one flow runs, nor when the store
    /// has none.
    pub fn notice(&self) -> Option<Notice> {
        let loaded = &self.loaded;
        if !loaded.flows.is_empty() {
            None
        } else if loaded.no_index || !loaded.downloading.is_empty() {
            Some(Notice::Missing)
        } else {
            (!loaded.broken.is_empty()).then_some(Notice::Unusable)
        }
    }
}

impl Workflows {
    /// Tells the person `notice`, in the chat they last wrote in, once until
    /// [`Self::flows_usable`]. Returns whether it was said now: not when it was before, also
    /// before a restart, nor while nobody has chatted (the next check tries again).
    pub fn say_flows(&self, notice: Notice) -> Result<bool, WorkflowError> {
        let (kind, text) = (notice.kind(), notice.text());
        let now = self.now();
        self.tx(|tx| {
            let said = crate::db::meta(tx, kind)?.is_some();
            let Some(project) = chat_project(tx)?.filter(|_| !said) else {
                return Ok(false);
            };
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                [kind, &now],
            )?;
            let orc_id = ensure_orc(tx, &project, &now)?;
            let id = record_message(
                tx,
                &OrcMessage {
                    channel: "chat",
                    direction: "outbound",
                    project_id: &project,
                    kind,
                    body: json!({"text": text}),
                    correlation_id: None,
                    causation_id: None,
                },
                &now,
            )?;
            ev(
                "ORC.MESSAGE.APPENDED",
                json!({"projectId": project, "text": text, "author": "orc", "messageId": id,
                    "kind": kind}),
            )
            .tag("projectId", &project)
            .tag("orcId", &orc_id)
            .emit(tx)?;
            Ok(true)
        })
    }

    /// A flow can run: what was said of there being none is over, so a later notice is told
    /// again.
    pub fn flows_usable(&self) -> Result<(), WorkflowError> {
        self.tx(|tx| {
            let both = [Notice::Missing.kind(), Notice::Unusable.kind()];
            let told = tx.execute("DELETE FROM meta WHERE key IN (?1, ?2)", both)?;
            if told > 0 {
                ev("ORC.FLOWS.RECOVERED", json!({"notices": told})).emit(tx)?;
            }
            Ok(())
        })
    }
}

/// Whether `etag` is one entity tag, `"…"` or `W/"…"`, of a length worth keeping. Never `*`,
/// which would match any index.
fn is_etag(etag: &str) -> bool {
    let opaque = etag.strip_prefix("W/").unwrap_or(etag);
    let opaque = opaque.strip_prefix('"').and_then(|e| e.strip_suffix('"'));
    etag.len() <= MAX_ETAG_BYTES
        && opaque.is_some_and(|e| e.bytes().all(|b| b.is_ascii_graphic() && b != b'"'))
}

/// The flow in `bytes`, or why this app cannot run it. The bytes are never changed: what runs is
/// what was hashed.
fn load_version(id: &str, version: FlowVersion, bytes: &[u8]) -> Result<SharedFlow, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "its file is not text")?;
    let mut one = shared_flows::load(&[(id, text)]);
    match one.flows.pop() {
        Some(flow) if flow.version == version => Ok(flow),
        Some(_) => Err("its file holds another version".to_owned()),
        None => Err(one.broken.pop().map(|b| b.reason).unwrap_or_default()),
    }
}

/// One flow's entry, or `None` when any part of it is not what the contract says.
fn entry(id: &str, e: &Value) -> Option<Entry> {
    if !is_flow_id(id) {
        return None;
    }
    let version = |text: &str| FlowVersion::try_from(text.to_owned()).ok();
    let mut versions = BTreeMap::new();
    for (name, v) in e["versions"].as_object()? {
        let number = version(name)?;
        // The path is never joined as given: it must be the one the contract names.
        if v["path"] != version_path(id, number).as_str() || !v["requires"].is_object() {
            return None;
        }
        let min_desktop = match v.get("min_desktop") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => match FlowVersion::try_from(s.clone()) {
                Ok(ver) => Some(MinDesktop::Version(ver)),
                Err(_) => Some(MinDesktop::Invalid),
            },
            Some(_) => Some(MinDesktop::Invalid),
        };
        versions.insert(
            number,
            Listed {
                sha256: v["sha256"].as_str()?.to_owned(),
                size: v["size"].as_u64()?,
                requires: v["requires"].clone(),
                min_desktop,
            },
        );
    }
    let active = version(e["active"].as_str()?)?;
    // `enabled` is a JSON boolean (read into `Index::off`); one not written counts as on.
    // Anything else, such as the string "false", is not the contract's: the entry is broken,
    // and its switch unreadable (`Index::unreadable`), not turned off.
    if !matches!(e.get("enabled"), None | Some(Value::Bool(_))) {
        return None;
    }
    versions
        .contains_key(&active)
        .then_some(Entry { active, versions })
}

/// One prompt's entry in the signed index (`prompts["<role>/<action>"]`), or why it is refused.
/// The path is never joined as given: it must be one this function builds from the key and
/// `sha256`, the hashed form STORE.md names or the flat form of older indexes.
fn prompt_entry(key: &str, p: &Value) -> Result<ListedPrompt, PromptRefusal> {
    let (role, action) = key.split_once('/').ok_or(PromptRefusal::Key)?;
    // An action with a `/` in it is not a valid name either.
    if !is_valid_prompt_ident(role) || !is_valid_prompt_ident(action) {
        return Err(PromptRefusal::Key);
    }
    let sha256 = p["sha256"].as_str().ok_or(PromptRefusal::Sha256)?;
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(PromptRefusal::Sha256);
    }
    let size = p["size"].as_u64().ok_or(PromptRefusal::Size)?;
    if size == 0 || size > MAX_PROMPT_BYTES as u64 {
        return Err(PromptRefusal::Size);
    }
    let given = p["path"].as_str().ok_or(PromptRefusal::Path)?;
    let path = [
        hashed_prompt_path(role, action, sha256),
        flat_prompt_path(role, action),
    ]
    .into_iter()
    .find(|built| built == given)
    .ok_or(PromptRefusal::Path)?;
    let version = p.get("version").and_then(Value::as_u64);
    let variables = p
        .get("variables")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Ok(ListedPrompt {
        role: role.to_owned(),
        action: action.to_owned(),
        path,
        sha256: sha256.to_owned(),
        size,
        version,
        variables,
    })
}

/// What `requires` asks that this app does not meet. A key it does not know counts as that.
fn unmet(requires: &Value) -> Option<String> {
    requires.as_object()?.iter().find_map(|(key, need)| {
        if key != "engine" {
            return Some("it requires something this app does not know".to_owned());
        }
        (!engine_meets(need.as_str().unwrap_or_default()))
            .then(|| format!("it needs a newer engine than {ENGINE_API_VERSION}"))
    })
}

/// Whether this engine meets `need`: `>=` and numbers with dots between, compared one by one, a
/// missing one counting as 0. Anything else is not met.
fn engine_meets(need: &str) -> bool {
    let numbers: Option<Vec<u32>> = need
        .strip_prefix(">=")
        .and_then(|n| n.split('.').map(|part| part.parse().ok()).collect());
    numbers.is_some_and(|n| match n.split_first() {
        Some((first, rest)) => {
            *first < ENGINE_API_VERSION
                || (*first == ENGINE_API_VERSION && rest.iter().all(|part| *part == 0))
        }
        None => false,
    })
}

fn json_bytes(value: &impl Serialize) -> Result<Vec<u8>, Refused> {
    serde_json::to_vec_pretty(value).map_err(|e| Refused::from(std::io::Error::from(e)))
}

/// The first `cap` bytes of a file and one more, so a larger file is never read whole and never
/// passes as one of `cap` bytes. A missing or unreadable one is `None`.
fn read_capped(path: &Path, cap: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
}

/// Writes all of `bytes` or nothing, and has them on disk before returning. Recorded as Tamma's
/// own act, also when it fails.
fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let written = (|| -> std::io::Result<()> {
        let dir = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|e| e.error)?;
        #[cfg(unix)]
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    })();
    act_own::record(OwnAct::state_written(path, bytes.len(), written.is_ok()));
    written
}

/// Removes one saved file, recorded as Tamma's own act, also when it fails. A file that is not
/// there is no act: nothing was removed, and nothing failed to be.
fn remove(path: &Path) -> std::io::Result<()> {
    let removed = std::fs::remove_file(path);
    if !removed
        .as_ref()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        act_own::record(OwnAct::state_removed(path, removed.is_ok()));
    }
    removed
}

/// Whether `entry` is a folder itself, not a link to one.
fn is_real_dir(entry: &std::fs::DirEntry) -> bool {
    entry.file_type().is_ok_and(|t| t.is_dir())
}

fn entries(dir: &Path) -> impl Iterator<Item = std::fs::DirEntry> {
    std::fs::read_dir(dir).into_iter().flatten().flatten()
}

#[cfg(test)]
mod loaded_prompts_tests {
    use super::*;

    fn prompt(key: &str, raw: &str) -> StoredPrompt {
        let (role, action) = key.split_once('/').unwrap();
        StoredPrompt {
            key: key.into(),
            role: role.into(),
            action: action.into(),
            sha256: hex_sha256(raw.as_bytes()),
            version: Some(1),
            variables: Vec::new(),
            raw: raw.into(),
        }
    }

    #[test]
    fn a_prompt_still_downloading_keeps_its_earlier_verified_copy() {
        let previous = LoadedPrompts {
            prompts: BTreeMap::from([
                (
                    "tester/write-tests".into(),
                    prompt("tester/write-tests", "old tests"),
                ),
                (
                    "planner/plan-work".into(),
                    prompt("planner/plan-work", "old plan"),
                ),
                ("dropped/action".into(), prompt("dropped/action", "gone")),
            ]),
            seq: Some(1),
            ..LoadedPrompts::default()
        };
        let next = LoadedPrompts {
            prompts: BTreeMap::from([(
                "planner/plan-work".into(),
                prompt("planner/plan-work", "new plan"),
            )]),
            downloading: BTreeSet::from(["tester/write-tests".to_owned()]),
            seq: Some(2),
            ..LoadedPrompts::default()
        }
        .keeping_from(&previous);
        // The changed prompt not downloaded yet answers with its earlier copy.
        assert_eq!(next.prompts["tester/write-tests"].raw, "old tests");
        // A prompt already downloaded is the new one; one the new index dropped is gone.
        assert_eq!(next.prompts["planner/plan-work"].raw, "new plan");
        assert!(!next.prompts.contains_key("dropped/action"));
        assert!(next.downloading.contains("tester/write-tests"));
        assert_eq!(next.seq, Some(2));
    }
}
