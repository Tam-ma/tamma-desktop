//! Token usage read from a tool's own session log, for tools that do not report per-turn
//! usage over their wire protocol.
//!
//! Kimi Code writes one `usage.record` line per model turn to
//! `<KIMI_CODE_HOME>/sessions/<workspace>/<session>/agents/main/wire.jsonl`:
//!
//! ```json
//! {"type":"usage.record","model":"kimi-code/k3.1-pro","usageScope":"turn","time":1795575916825,
//!  "usage":{"inputOther":6306,"output":259,"inputCacheRead":12288,"inputCacheCreation":0}}
//! ```
//!
//! Files are read only; nothing is written, and log content never leaves this module except as
//! token counts and a model id. (Idea credit: the community t3code-usage-dashboard project,
//! which prices Kimi session logs at Moonshot API rates.)

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use crate::driver::{TokenUsage, UsageReported};

/// Largest log read (bytes); larger logs are skipped rather than read in full.
const MAX_LOG_BYTES: u64 = 256 * 1024 * 1024;
/// Workspace directories scanned to find a session the first time it is seen.
const MAX_WORKSPACES: usize = 1_024;
/// Sessions / logs remembered (folder and read offset) before the caches are reset.
const MAX_CACHED: usize = 512;

/// Per-process caches: session folder by (home, id), and how far each log has been read. A
/// turn reads only the bytes appended since the previous turn of the same session.
#[derive(Default)]
struct Caches {
    dirs: HashMap<(PathBuf, String), PathBuf>,
    offsets: HashMap<PathBuf, u64>,
}

fn caches() -> std::sync::MutexGuard<'static, Caches> {
    static C: OnceLock<Mutex<Caches>> = OnceLock::new();
    C.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// Usage summed from a session log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedUsage {
    pub usage: TokenUsage,
    pub reported: UsageReported,
    pub model: Option<String>,
    pub aux_models: Vec<String>,
    pub model_usage: Vec<crate::driver::ModelTokenUsage>,
    pub records: usize,
}

fn safe_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Directory of a Kimi session, by session id (`session_<uuid>` or the bare uuid).
pub fn kimi_session_dir(home: &Path, session_id: &str) -> Option<PathBuf> {
    if !safe_session_id(session_id) {
        return None;
    }
    let names = if session_id.starts_with("session_") {
        vec![session_id.to_owned()]
    } else {
        vec![format!("session_{session_id}"), session_id.to_owned()]
    };
    let key = (home.to_path_buf(), session_id.to_owned());
    if let Some(dir) = caches().dirs.get(&key).filter(|d| d.is_dir()) {
        return Some(dir.clone());
    }
    let sessions = home.join("sessions");
    let entries = std::fs::read_dir(&sessions).ok()?;
    for ws in entries.flatten().take(MAX_WORKSPACES) {
        if !ws.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        for name in &names {
            let dir = ws.path().join(name);
            if dir.is_dir() {
                let mut c = caches();
                if c.dirs.len() >= MAX_CACHED {
                    c.dirs.clear();
                }
                c.dirs.insert(key, dir.clone());
                return Some(dir);
            }
        }
    }
    None
}

/// Sums `usage.record` turn lines at or after `since_ms` in a Kimi session.
pub fn kimi_turn_usage(home: &Path, session_id: &str, since_ms: i64) -> Option<LoggedUsage> {
    let dir = kimi_session_dir(home, session_id)?;
    let log = dir.join("agents").join("main").join("wire.jsonl");
    let meta = std::fs::metadata(&log).ok()?;
    if !meta.is_file() || meta.len() > MAX_LOG_BYTES {
        return None;
    }
    let mut file = std::fs::File::open(&log).ok()?;
    // Resume where the previous turn stopped; a shorter file was rewritten, so start over.
    let start = caches()
        .offsets
        .get(&log)
        .copied()
        .filter(|o| *o <= meta.len())
        .unwrap_or(0);
    file.seek(SeekFrom::Start(start)).ok()?;
    let (usage, consumed) = parse_kimi_wire_from(BufReader::new(file), since_ms);
    let mut c = caches();
    if c.offsets.len() >= MAX_CACHED {
        c.offsets.clear();
    }
    c.offsets.insert(log, start + consumed);
    usage
}

/// Parses a Kimi `wire.jsonl` stream (see the module docs).
pub fn parse_kimi_wire(reader: impl BufRead, since_ms: i64) -> Option<LoggedUsage> {
    parse_kimi_wire_from(reader, since_ms).0
}

/// Like [`parse_kimi_wire`], also returning how many bytes of complete lines were consumed (a
/// trailing line still being written is left for the next read).
fn parse_kimi_wire_from(mut reader: impl BufRead, since_ms: i64) -> (Option<LoggedUsage>, u64) {
    let mut out = LoggedUsage {
        usage: TokenUsage::default(),
        reported: UsageReported::default(),
        model: None,
        aux_models: Vec::new(),
        model_usage: Vec::new(),
        records: 0,
    };
    let mut models = crate::driver::TurnModelTracker::default();
    let mut consumed = 0u64;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if buf.last() != Some(&b'\n') {
            break;
        }
        consumed += buf.len() as u64;
        let line = String::from_utf8_lossy(&buf);
        if !line.contains("usage.record") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("usage.record")
            || v.get("usageScope")
                .and_then(Value::as_str)
                .is_some_and(|s| s != "turn")
            || v.get("time")
                .and_then(Value::as_i64)
                .is_none_or(|t| t < since_ms)
        {
            continue;
        }
        let Some(u) = v.get("usage").filter(|u| u.is_object()) else {
            continue;
        };
        let n = |k: &str| u.get(k).and_then(Value::as_u64);
        let add = |slot: &mut u64, v: Option<u64>| *slot = slot.saturating_add(v.unwrap_or(0));
        let line_usage = TokenUsage {
            input_tokens: n("inputOther").unwrap_or(0),
            output_tokens: n("output").unwrap_or(0),
            cached_input_tokens: n("inputCacheRead").unwrap_or(0),
            reasoning_tokens: 0,
            cache_write_input_tokens: n("inputCacheCreation").unwrap_or(0),
        };
        let line_reported = UsageReported {
            input: n("inputOther").is_some(),
            output: n("output").is_some(),
            cache_read: n("inputCacheRead").is_some(),
            cache_write: n("inputCacheCreation").is_some(),
        };
        add(&mut out.usage.input_tokens, n("inputOther"));
        add(&mut out.usage.output_tokens, n("output"));
        add(&mut out.usage.cached_input_tokens, n("inputCacheRead"));
        add(
            &mut out.usage.cache_write_input_tokens,
            n("inputCacheCreation"),
        );
        out.reported = out.reported.union(line_reported);
        if let Some(m) = v.get("model").and_then(Value::as_str) {
            let truncated: String = m.chars().take(256).collect();
            models.observe(Some(&truncated));
            crate::driver::merge_model_usage(
                &mut out.model_usage,
                &truncated,
                line_usage,
                Some(line_reported),
            );
        }
        out.records += 1;
    }
    out.model_usage.sort_by(|a, b| a.model.cmp(&b.model));
    let (primary, aux) = models.finish();
    out.model = primary;
    out.aux_models = aux;
    ((out.records > 0).then_some(out), consumed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIRE: &str = r#"{"type":"turn.begin","time":100}
{"type":"usage.record","model":"kimi-code/k3.1-pro","usage":{"inputOther":10,"output":5,"inputCacheRead":100,"inputCacheCreation":0},"usageScope":"turn","time":900}
not json usage.record
{"type":"usage.record","model":"kimi-code/k3.1-pro","usage":{"inputOther":20,"output":7,"inputCacheRead":50,"inputCacheCreation":3},"usageScope":"turn","time":2000}
{"type":"usage.record","model":"kimi-code/k3.1-pro","usage":{"inputOther":99,"output":99},"usageScope":"session","time":2001}
"#;

    #[test]
    fn sums_turn_records_since_the_turn_started() {
        let u = parse_kimi_wire(WIRE.as_bytes(), 1_000).unwrap();
        assert_eq!(u.records, 1);
        assert_eq!(u.usage.input_tokens, 20);
        assert_eq!(u.usage.output_tokens, 7);
        assert_eq!(u.usage.cached_input_tokens, 50);
        assert_eq!(u.usage.cache_write_input_tokens, 3);
        assert_eq!(u.reported, UsageReported::all());
        assert_eq!(u.model.as_deref(), Some("kimi-code/k3.1-pro"));
        let all = parse_kimi_wire(WIRE.as_bytes(), 0).unwrap();
        assert_eq!(all.records, 2);
        assert_eq!(all.usage.input_tokens, 30);
        assert!(parse_kimi_wire(WIRE.as_bytes(), 5_000).is_none());
    }

    #[test]
    fn later_turns_read_only_appended_lines() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("sessions/wd_y/session_inc-1/agents/main");
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("wire.jsonl");
        std::fs::write(&log, WIRE).unwrap();
        let first = kimi_turn_usage(home.path(), "inc-1", 0).unwrap();
        assert_eq!(first.records, 2);
        // Nothing new: nothing counted (old lines are not re-read).
        assert!(kimi_turn_usage(home.path(), "inc-1", 0).is_none());
        // A partial line is left for the next read.
        let rec = r#"{"type":"usage.record","model":"m","usage":{"inputOther":4,"output":1},"usageScope":"turn","time":3000}"#;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        std::io::Write::write_all(&mut f, rec.as_bytes()).unwrap();
        assert!(kimi_turn_usage(home.path(), "inc-1", 0).is_none());
        std::io::Write::write_all(&mut f, b"\n").unwrap();
        let next = kimi_turn_usage(home.path(), "inc-1", 0).unwrap();
        assert_eq!((next.records, next.usage.input_tokens), (1, 4));
    }

    #[test]
    fn finds_the_session_by_id_and_refuses_odd_ids() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("sessions/wd_x/session_abc-1/agents/main");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("wire.jsonl"), WIRE).unwrap();
        assert!(kimi_turn_usage(home.path(), "abc-1", 0).is_some());
        assert!(kimi_session_dir(home.path(), "session_abc-1").is_some());
        assert!(kimi_turn_usage(home.path(), "../etc", 0).is_none());
        assert!(kimi_turn_usage(home.path(), "missing", 0).is_none());
    }

    #[test]
    fn mixed_models_keep_primary_and_collect_aux_models_and_missing_stays_none() {
        let mixed = concat!(
            r#"{"type":"usage.record","model":"kimi-code/k3.1-pro","usage":{"inputOther":10,"output":5},"usageScope":"turn","time":1000}"#,
            "\n",
            r#"{"type":"usage.record","model":"kimi-code/k3-helper","usage":{"inputOther":9000,"output":2000},"usageScope":"turn","time":2000}"#,
            "\n"
        );
        let got = parse_kimi_wire(mixed.as_bytes(), 0).unwrap();
        assert_eq!(got.model.as_deref(), Some("kimi-code/k3.1-pro"));
        assert_eq!(got.aux_models, vec!["kimi-code/k3-helper".to_owned()]);

        let missing = concat!(
            r#"{"type":"usage.record","usage":{"inputOther":10,"output":5},"usageScope":"turn","time":1000}"#,
            "\n"
        );
        let got = parse_kimi_wire(missing.as_bytes(), 0).unwrap();
        assert_eq!(got.model, None);
        assert!(got.aux_models.is_empty());
    }
}
