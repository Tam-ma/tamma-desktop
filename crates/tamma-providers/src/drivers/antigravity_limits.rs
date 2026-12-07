//! Antigravity's plan limits, read with `agy usage --json`.
//!
//! `agy` reports its limits per model group ("Gemini Models", "Claude and GPT models"), each
//! with a 5-hour and a weekly window: how much is left (`remaining_fraction`) and when it resets
//! (`reset_time`, the Unix epoch while the window is unused). Only this read-only command runs:
//! Tamma never handles a token and never calls Google itself.
//!
//! One `agy usage` runs at a time across the app, and an answer is reused for
//! [`USAGE_TTL`] (a failure for [`FAILURE_TTL`]), so several accounts and screens never hammer
//! `agy`. Group members are matched to the account's model ids with `agy models`, reused for
//! [`MODELS_TTL`].

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::driver::{ErrorKind, ProviderError};
use crate::usage::{Provenance, UsageSnapshot, UsageWindow, WindowGroup, WindowKind};

/// How long `agy usage --json` may take. With [`MODELS_TIMEOUT`], three accounts read one after
/// another still answer within the app's 75-second wait for a limit check.
pub const USAGE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long `agy models` may take.
pub const MODELS_TIMEOUT: Duration = Duration::from_secs(8);
/// How long an answer is reused.
pub const USAGE_TTL: Duration = Duration::from_secs(180);
/// How long a failed read is reused before `agy` is asked again.
pub const FAILURE_TTL: Duration = Duration::from_secs(60);
/// How long the model list used to match group members is reused.
pub const MODELS_TTL: Duration = Duration::from_secs(6 * 3600);

const MAX_GROUPS: usize = 8;
const MAX_BUCKETS: usize = 8;
const MAX_MEMBERS: usize = 64;
const MAX_MODELS: usize = 256;
const MAX_CACHED: usize = 16;

/// One `agy` invocation's program and environment (the child starts from an empty one).
pub struct AgyCall<'a> {
    pub program: &'a str,
    pub env: &'a BTreeMap<String, String>,
    pub cwd: &'a Path,
    /// Every `agy` run is tracked and marked as an agent session (see
    /// [`crate::detect::run_probe_command`]).
    pub agent_pids: &'a tamma_core::agent_pids::AgentPidRegistry,
}

/// Shows the program only: the environment may hold secrets.
impl std::fmt::Debug for AgyCall<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgyCall")
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

impl AgyCall<'_> {
    fn key(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.program.hash(&mut h);
        self.env.hash(&mut h);
        h.finish()
    }

    fn run(&self, args: &[&str], timeout: Duration) -> Result<crate::detect::ProbeOutput, ()> {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let env: Vec<(String, String)> = self
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        crate::detect::run_probe_command(
            self.program,
            &args,
            &env,
            Some(self.cwd),
            timeout,
            self.agent_pids,
        )
        .map_err(|_| ())
    }
}

/// One model group as `agy` reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct AgyGroup {
    pub name: String,
    /// Model names from the group's description ("Models within this group: A, B").
    pub members: Vec<String>,
    pub buckets: Vec<AgyBucket>,
}

/// One limit window of a group.
#[derive(Debug, Clone, PartialEq)]
pub struct AgyBucket {
    pub id: String,
    pub window: String,
    pub name: String,
    /// Share left, in `[0, 1]`.
    pub remaining: f64,
    /// `None` when `agy` gave the epoch: the window is unused and has no reset pending.
    pub resets_at_ms: Option<i64>,
}

struct Cached<T> {
    at: Instant,
    ttl: Duration,
    /// Wall-clock time after which the value is never served (a window resets then).
    not_after_ms: Option<i64>,
    value: T,
}

impl<T> Cached<T> {
    fn live(&self, now_ms: i64) -> bool {
        self.at.elapsed() < self.ttl && self.not_after_ms.is_none_or(|t| now_ms < t)
    }
}

/// The `agy models` list (id, display name), and the account's model ids when it was read.
type ModelList = (Vec<(String, String)>, Vec<String>);

/// One `agy usage` answer and when it was read.
type GroupsRead = (i64, Result<Vec<AgyGroup>, ProviderError>);

#[derive(Default)]
struct Caches {
    usage: HashMap<u64, Cached<GroupsRead>>,
    models: HashMap<u64, Cached<ModelList>>,
}

/// The one lock every `agy usage` / `agy models` read for limits goes through.
fn caches() -> MutexGuard<'static, Caches> {
    static CACHES: OnceLock<Mutex<Caches>> = OnceLock::new();
    CACHES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn store<T>(
    map: &mut HashMap<u64, Cached<T>>,
    key: u64,
    ttl: Duration,
    not_after_ms: Option<i64>,
    now_ms: i64,
    value: T,
) {
    map.retain(|_, c| c.live(now_ms));
    while map.len() >= MAX_CACHED {
        let Some(oldest) = map.iter().min_by_key(|(_, c)| c.at).map(|(k, _)| *k) else {
            break;
        };
        map.remove(&oldest);
    }
    map.insert(
        key,
        Cached {
            at: Instant::now(),
            ttl,
            not_after_ms,
            value,
        },
    );
}

/// The earliest reset still ahead in a reading: a cached copy is never served past it.
fn earliest_reset(groups: &[AgyGroup], now_ms: i64) -> Option<i64> {
    groups
        .iter()
        .flat_map(|g| &g.buckets)
        .filter_map(|b| b.resets_at_ms)
        .filter(|r| *r > now_ms)
        .min()
}

/// The account's limits. Waits for any other read to finish, then answers from the cache
/// while it is fresh, unless `fresh` (the person pressed Try again). `models` are the account's
/// model ids: a new one missing from the cached `agy models` list has the list read again.
pub fn read_limits(
    call: &AgyCall<'_>,
    now_ms: i64,
    models: &[String],
    fresh: bool,
) -> Result<UsageSnapshot, ProviderError> {
    let mut caches = caches();
    let key = call.key();
    let cached = caches
        .usage
        .get(&key)
        .filter(|c| !fresh && c.live(now_ms))
        .map(|c| c.value.clone());
    let (read_at, groups) = match cached {
        Some(hit) => hit,
        None => {
            let result = read_groups(call);
            let (ttl, not_after) = match &result {
                Ok(groups) => (USAGE_TTL, earliest_reset(groups, now_ms)),
                Err(_) => (FAILURE_TTL, None),
            };
            let read = (now_ms, result);
            store(&mut caches.usage, key, ttl, not_after, now_ms, read.clone());
            read
        }
    };
    let groups = groups?;
    let catalog = catalog(&mut caches, call, key, models, now_ms);
    Ok(snapshot(&groups, &catalog, read_at))
}

/// The `agy models` list. It is read again when it is old or empty, and once when the account
/// has a model it doesn't name (one added since it was read), so a new model joins its group.
fn catalog(
    caches: &mut Caches,
    call: &AgyCall<'_>,
    key: u64,
    models: &[String],
    now_ms: i64,
) -> Vec<(String, String)> {
    if let Some(c) = caches.models.get(&key).filter(|c| c.live(now_ms)) {
        let (list, asked) = &c.value;
        let new = models
            .iter()
            .any(|m| !m.is_empty() && !list.iter().any(|(id, _)| id == m) && !asked.contains(m));
        if !new {
            return list.clone();
        }
    }
    let listed = read_models(call);
    // An empty list is asked again sooner: it leaves groups unmatched.
    let ttl = if listed.is_empty() {
        FAILURE_TTL
    } else {
        MODELS_TTL
    };
    let value = (listed.clone(), models.to_vec());
    store(&mut caches.models, key, ttl, None, now_ms, value);
    listed
}

fn read_groups(call: &AgyCall<'_>) -> Result<Vec<AgyGroup>, ProviderError> {
    let out = call
        .run(&["usage", "--json"], USAGE_TIMEOUT)
        .map_err(|()| ProviderError::new(ErrorKind::Unavailable, "could not start agy"))?;
    if out.timed_out {
        return Err(ProviderError::new(
            ErrorKind::Unavailable,
            "agy took too long to report its limits",
        ));
    }
    if !out.success {
        let text = format!("{}\n{}", out.stdout, out.stderr).to_ascii_lowercase();
        if text.contains("sign in") || text.contains("signed in") {
            return Err(ProviderError::new(
                ErrorKind::Unavailable,
                "agy isn't signed in, so it can't report its limits",
            ));
        }
        let unknown = [
            "unknown command",
            "unknown subcommand",
            "unrecognized",
            "no such command",
            "invalid command",
            "unexpected argument",
        ];
        if unknown.iter().any(|u| text.contains(u)) {
            return Err(ProviderError::unsupported(
                "this agy version doesn't report its limits",
            ));
        }
        return Err(ProviderError::new(
            ErrorKind::Unavailable,
            "agy couldn't report its limits",
        ));
    }
    parse_usage(&out.stdout)
}

fn read_models(call: &AgyCall<'_>) -> Vec<(String, String)> {
    match call.run(&["models"], MODELS_TIMEOUT) {
        Ok(out) if out.success && !out.timed_out => parse_models(&out.stdout),
        _ => Vec::new(),
    }
}

/// Parses `agy usage --json`. Missing groups mean this `agy` doesn't report limits.
pub fn parse_usage(stdout: &str) -> Result<Vec<AgyGroup>, ProviderError> {
    let unexpected = || {
        ProviderError::new(
            ErrorKind::Unavailable,
            "agy reported its limits in an unexpected shape",
        )
    };
    let start = stdout.find('{').ok_or_else(unexpected)?;
    let v: Value = serde_json::from_str(stdout[start..].trim_end()).map_err(|_| unexpected())?;
    if let Some(status) = v.get("status").and_then(Value::as_str) {
        if !status.eq_ignore_ascii_case("success") {
            return Err(ProviderError::new(
                ErrorKind::Unavailable,
                "agy couldn't report its limits",
            ));
        }
    }
    let Some(groups) = v.pointer("/command/data/groups").and_then(Value::as_array) else {
        return Err(ProviderError::unsupported(
            "this agy version doesn't report its limits",
        ));
    };
    let mut out = Vec::new();
    for g in groups.iter().take(MAX_GROUPS) {
        let Some(name) = g.get("name").and_then(Value::as_str).and_then(clean) else {
            continue;
        };
        let members = g
            .get("description")
            .and_then(Value::as_str)
            .map(|d| {
                d.split_once(':')
                    .map_or(d, |(_, list)| list)
                    .split(',')
                    .filter_map(clean)
                    .take(MAX_MEMBERS)
                    .collect()
            })
            .unwrap_or_default();
        let buckets: Vec<AgyBucket> = g
            .get("buckets")
            .and_then(Value::as_array)
            .map(|b| b.iter().take(MAX_BUCKETS).filter_map(bucket).collect())
            .unwrap_or_default();
        if !buckets.is_empty() {
            out.push(AgyGroup {
                name,
                members,
                buckets,
            });
        }
    }
    if out.is_empty() {
        return Err(unexpected());
    }
    Ok(out)
}

fn bucket(b: &Value) -> Option<AgyBucket> {
    let remaining = b.get("remaining_fraction").and_then(Value::as_f64)?;
    if !remaining.is_finite() {
        return None;
    }
    let text = |k: &str| b.get(k).and_then(Value::as_str).and_then(clean);
    let resets_at_ms = b
        .get("reset_time")
        .and_then(Value::as_str)
        .and_then(|s| {
            time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()
        })
        .and_then(|t| i64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok())
        // The epoch (or earlier): the window hasn't started, so nothing is waiting to reset.
        .filter(|ms| *ms > 0);
    Some(AgyBucket {
        id: text("id").unwrap_or_default(),
        window: text("window").unwrap_or_default(),
        name: text("name").unwrap_or_default(),
        remaining: remaining.clamp(0.0, 1.0),
        resets_at_ms,
    })
}

/// Trimmed text without control characters, at most 64 characters.
fn clean(s: &str) -> Option<String> {
    let s: String = s
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    (!s.is_empty()).then_some(s)
}

/// Parses `agy models`: one `id<TAB>Display Name` line per model.
pub fn parse_models(stdout: &str) -> Vec<(String, String)> {
    stdout
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(id, name)| {
            let id = id.trim();
            let ok = !id.is_empty()
                && id.len() <= 128
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.:/@".contains(c));
            if !ok {
                return None;
            }
            Some((id.to_owned(), clean(name)?))
        })
        .take(MAX_MODELS)
        .collect()
}

/// A display name without its trailing tier: "Gemini 4 Neon (High)" → "Gemini 4 Neon".
fn without_tier(name: &str) -> &str {
    match name.rfind(" (") {
        Some(i) if name.ends_with(')') => name[..i].trim_end(),
        _ => name,
    }
}

/// The account's model ids that belong to a group, by display name.
fn group_models(members: &[String], catalog: &[(String, String)]) -> Vec<String> {
    let mut ids: Vec<String> = catalog
        .iter()
        .filter(|(_, display)| {
            members.iter().any(|m| {
                m.eq_ignore_ascii_case(display) || m.eq_ignore_ascii_case(without_tier(display))
            })
        })
        .map(|(id, _)| id.clone())
        .collect();
    ids.dedup();
    ids
}

fn window_kind(b: &AgyBucket) -> (WindowKind, Option<u32>, &'static str) {
    let w = if b.window.is_empty() {
        &b.id
    } else {
        &b.window
    }
    .to_ascii_lowercase();
    if w.contains("5h") || w.contains("5-hour") || w.contains("five") {
        (WindowKind::Session, Some(300), "5-hour")
    } else if w.contains("week") {
        (WindowKind::Weekly, Some(10_080), "Weekly")
    } else if w.contains("day") || w.contains("daily") {
        (WindowKind::Daily, Some(1_440), "Daily")
    } else if w.contains("month") {
        (WindowKind::Monthly, Some(43_200), "Monthly")
    } else {
        (WindowKind::Other, None, "")
    }
}

/// A window id: `agy:` and the bucket's id (letters, digits, `-`, `_`, `.`), made unique with
/// a number when another window already has it.
fn window_id(b: &AgyBucket, group: usize, index: usize, taken: &[UsageWindow]) -> String {
    let safe: String =
        b.id.chars()
            .filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c))
            .take(48)
            .collect();
    let base = if safe.is_empty() {
        format!("agy:{group}-{index}")
    } else {
        format!("agy:{safe}")
    };
    let free = |id: &str| !taken.iter().any(|w| w.id == id);
    if free(&base) {
        return base;
    }
    let mut n = 2;
    loop {
        let id = format!("{base}~{n}");
        if free(&id) {
            return id;
        }
        n += 1;
    }
}

/// The groups as usage windows: one per bucket, tagged with its group and the account's model
/// ids in it.
pub fn snapshot(groups: &[AgyGroup], catalog: &[(String, String)], now_ms: i64) -> UsageSnapshot {
    let mut windows: Vec<UsageWindow> = Vec::new();
    for (gi, g) in groups.iter().enumerate() {
        let group = WindowGroup {
            name: g.name.clone(),
            models: group_models(&g.members, catalog),
        };
        for (bi, b) in g.buckets.iter().enumerate() {
            let (kind, mins, label) = window_kind(b);
            let label = if label.is_empty() {
                b.name.clone()
            } else {
                label.to_owned()
            };
            windows.push(UsageWindow {
                id: window_id(b, gi, bi, &windows),
                kind,
                label,
                used_percent: ((1.0 - b.remaining) * 100.0).clamp(0.0, 100.0),
                resets_at_ms: b.resets_at_ms,
                window_duration_mins: mins,
                model_scope: None,
                group: Some(group.clone()),
                provenance: Provenance::UpstreamProbe,
            });
        }
    }
    UsageSnapshot {
        windows,
        ..UsageSnapshot::new(now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape of `agy usage --json` (1.5.22), with every account detail replaced.
    const RECORDED: &str = include_str!("../../tests/fixtures/agy-usage.json");

    const MODELS: &str = "Fetching available models...\n\
        gemini-4-neon-high\tGemini 4 Neon (High)\n\
        gemini-4-neon-low\tGemini 4 Neon (Low)\n\
        gemini-4-flash\tGemini 4 Flash\n\
        gemini-pro-orchestrator-neon\tOrchestrator (Neon)\n\
        claude-opus-5-5-low\tClaude Opus 5.5 (Low)\n\
        gpt-6\tGPT-6\n";

    #[test]
    fn reads_groups_buckets_and_resets() {
        let groups = parse_usage(RECORDED).unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, "Gemini Models");
        assert_eq!(
            groups[0].members,
            ["Gemini 4 Neon", "Gemini 4 Flash", "Orchestrator (Neon)"]
        );
        let five = &groups[0].buckets[1];
        assert_eq!(five.remaining, 0.0);
        assert!(five.resets_at_ms.is_some());
        // The epoch: unused, nothing waiting to reset.
        assert!(groups[1].buckets.iter().all(|b| b.resets_at_ms.is_none()));
    }

    #[test]
    fn windows_carry_their_group_and_its_model_ids() {
        let snap = snapshot(
            &parse_usage(RECORDED).unwrap(),
            &parse_models(MODELS),
            1_000,
        );
        assert_eq!(snap.windows.len(), 4);
        let five = snap
            .windows
            .iter()
            .find(|w| w.id == "agy:gemini-5h")
            .unwrap();
        assert_eq!(five.kind, WindowKind::Session);
        assert_eq!(five.window_duration_mins, Some(300));
        assert_eq!(five.used_percent, 100.0);
        let g = five.group.as_ref().unwrap();
        assert_eq!(
            g.models,
            [
                "gemini-4-neon-high",
                "gemini-4-neon-low",
                "gemini-4-flash",
                "gemini-pro-orchestrator-neon"
            ]
        );
        let weekly = snap
            .windows
            .iter()
            .find(|w| w.id == "agy:3p-weekly")
            .unwrap();
        assert_eq!(weekly.kind, WindowKind::Weekly);
        assert_eq!(weekly.used_percent, 0.0);
        assert_eq!(weekly.resets_at_ms, None);
        assert_eq!(
            weekly.group.as_ref().unwrap().models,
            ["claude-opus-5-5-low", "gpt-6"]
        );
        assert!(five.applies_to(Some("gemini-4-flash")));
        assert!(!five.applies_to(Some("gpt-6")));
        // Unknown model: held back to be safe.
        assert!(five.applies_to(None));
        for w in &snap.windows {
            w.validate().unwrap();
        }
    }

    #[test]
    fn unmatched_groups_count_for_every_model() {
        let snap = snapshot(&parse_usage(RECORDED).unwrap(), &[], 1_000);
        let five = snap
            .windows
            .iter()
            .find(|w| w.id == "agy:gemini-5h")
            .unwrap();
        assert!(five.counts_for_every_model());
        assert!(five.applies_to(Some("gpt-6")));
    }

    #[test]
    fn odd_answers_are_refused_or_skipped() {
        assert_eq!(
            parse_usage("not json").unwrap_err().kind,
            ErrorKind::Unavailable
        );
        assert_eq!(
            parse_usage(r#"{"status":"SUCCESS","command":{"name":"usage"}}"#)
                .unwrap_err()
                .kind,
            ErrorKind::Unsupported
        );
        assert_eq!(
            parse_usage(r#"{"status":"ERROR","command":{"data":{"groups":[]}}}"#)
                .unwrap_err()
                .kind,
            ErrorKind::Unavailable
        );
        // Buckets without a usable share are skipped; a group with none is dropped.
        let odd = r#"{"command":{"data":{"groups":[
            {"name":"A","buckets":[{"id":"x","remaining_fraction":"half"}]},
            {"name":"B","buckets":[{"id":"y","window":"5h","remaining_fraction":0.5,
              "reset_time":"soon"}]}]}}}"#;
        let groups = parse_usage(odd).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].buckets[0].resets_at_ms, None);
        assert!(groups[0].members.is_empty());
    }

    #[test]
    fn window_ids_stay_unique() {
        let bucket = |id: &str| AgyBucket {
            id: id.into(),
            window: "5h".into(),
            name: String::new(),
            remaining: 1.0,
            resets_at_ms: None,
        };
        let groups = [
            AgyGroup {
                name: "A".into(),
                members: Vec::new(),
                buckets: vec![bucket("x"), bucket("x"), bucket("!!"), bucket("")],
            },
            AgyGroup {
                name: "B".into(),
                members: Vec::new(),
                buckets: vec![bucket("x"), bucket("0-2")],
            },
        ];
        let ids: Vec<String> = snapshot(&groups, &[], 0)
            .windows
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(
            ids,
            [
                "agy:x",
                "agy:x~2",
                "agy:0-2",
                "agy:0-3",
                "agy:x~3",
                "agy:0-2~2"
            ]
        );
    }

    #[test]
    fn a_cached_reading_ends_at_its_first_reset_ahead() {
        let mut groups = parse_usage(RECORDED).unwrap();
        groups[0].buckets[0].resets_at_ms = Some(9_000);
        groups[0].buckets[1].resets_at_ms = Some(5_000);
        assert_eq!(earliest_reset(&groups, 1_000), Some(5_000));
        // A reset already behind says nothing about how long the reading holds.
        assert_eq!(earliest_reset(&groups, 6_000), Some(9_000));
        assert_eq!(earliest_reset(&groups, 10_000), None);
    }

    #[test]
    fn model_lines_need_a_tab_and_a_safe_id() {
        let m = parse_models("Fetching...\nok-1\tOne\nbad id\tTwo\n\tThree\nok-2\t\n");
        assert_eq!(m, [("ok-1".to_owned(), "One".to_owned())]);
    }
}
