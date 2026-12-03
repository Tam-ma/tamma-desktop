//! Log commands: `tamma logs [--follow]` (committed DCB events, read-only) and
//! `tamma daemon logs [--follow]` (the daemon's own redacted structured log file).
//!
//! Following prints as it goes and returns `Ok(None)` (output already handled); every other
//! form returns one [`Outcome`].

use std::fmt::Write as _;
use std::io::{BufRead, Read, Seek, SeekFrom, Write as _};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_core::event::tag_keys;
use tamma_core::{EventFilter, Seq, StoredEvent};
use tamma_store::SyncResponse;

use crate::cli::LogsArgs;
use crate::commands::{Ctx, Outcome};
use crate::exit::CliError;
use crate::{format, model};

fn filter_for(workflow: Option<&str>) -> Result<EventFilter, CliError> {
    match workflow {
        Some(wf) => EventFilter::tagged(tag_keys::WORKFLOW_ID, wf)
            .map_err(|e| CliError::usage(format!("invalid workflow id: {e}"))),
        None => Ok(EventFilter::all()),
    }
}

fn print_event(e: &StoredEvent, json_mode: bool) -> bool {
    let line = if json_mode {
        json!({"event": "daemon.event", "data": format::redacted_event(e)}).to_string()
    } else {
        format::sanitize(&format::event_line(e), false)
    };
    let mut out = std::io::stdout();
    writeln!(out, "{line}").and_then(|_| out.flush()).is_ok()
}

/// `tamma logs`.
pub async fn logs(
    ctx: &Ctx,
    args: &LogsArgs,
    json_mode: bool,
) -> Result<Option<Outcome>, CliError> {
    let filter = filter_for(args.workflow.as_deref())?;
    let mut s = ctx.session().await?;
    let head = s.client.ack.as_ref().map(|a| a.head).unwrap_or_default();
    let after = match args.after_seq {
        Some(a) => Seq::new(a).map_err(|e| CliError::usage(e.to_string()))?,
        None => Seq::new(head.get().saturating_sub(args.tail)).unwrap_or(Seq::ZERO),
    };
    let mut events: Vec<StoredEvent> = Vec::new();
    let through = model::replay_pages(
        &mut s.client,
        filter.clone(),
        after,
        Some(head),
        None,
        |p| events.extend(p.events.iter().cloned()),
    )
    .await?;
    if !args.follow {
        let mut human = String::new();
        for e in &events {
            let _ = writeln!(human, "{}", format::event_line(e));
        }
        if events.is_empty() {
            human.push_str("no events");
        }
        return Ok(Some(Outcome::ok(
            "logs",
            json!({
                "workflowId": args.workflow,
                "after_seq": after,
                "head": through.max(head),
                "count": events.len(),
                "events": events.iter().map(format::redacted_event).collect::<Vec<_>>(),
            }),
            human.trim_end().to_owned(),
        )));
    }
    for e in &events {
        if !print_event(e, json_mode) {
            return Ok(None);
        }
    }
    // Live tail: one filtered subscription resuming exactly at the replayed head.
    let mut params =
        serde_json::to_value(&filter).map_err(|e| CliError::internal(e.to_string()))?;
    params["after_seq"] = json!(head);
    let result = s.client.call("events.subscribe", params).await?;
    if let Ok(SyncResponse::Delta { events, .. }) =
        serde_json::from_value::<SyncResponse>(result["sync"].clone())
    {
        for e in events.iter().filter(|e| e.seq > head) {
            if !print_event(e, json_mode) {
                return Ok(None);
            }
        }
    }
    let mut shutdown = std::pin::pin!(crate::tui::shutdown_signal());
    loop {
        tokio::select! {
            _ = &mut shutdown => return Ok(None),
            n = s.client.next_notification(Duration::from_secs(3600)) => match n {
                Ok(n) if n.method == "events.delta" => {
                    let events: Vec<StoredEvent> =
                        serde_json::from_value(n.params["events"].clone()).unwrap_or_default();
                    for e in &events {
                        if !print_event(e, json_mode) {
                            return Ok(None);
                        }
                    }
                }
                Ok(n) if n.method == "events.snapshot" || n.method == "events.reset" => {
                    eprintln!("note: the live tail skipped ahead ({}); use `tamma replay` for the gap", n.method);
                }
                Ok(_) | Err(tammad::ClientError::Timeout) => {}
                Err(e) => return Err(CliError::from(e)),
            }
        }
    }
}

/// Last `n` lines of `text`.
pub fn tail_lines(text: &str, n: usize) -> Vec<&str> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].to_vec()
}

/// Redacts and sanitises one daemon log line before it reaches the terminal. Lines written by an
/// older daemon may still hold emails, home folders or pairing codes, so those are scrubbed too.
fn clean_log_line(line: &str) -> String {
    let redacted = tamma_core::redact::redact(line);
    let personal = tamma_core::redact::redact_personal(&redacted);
    format::sanitize(&personal, false)
}

/// `tamma daemon logs [-n N] [--follow]` — reads the file; works even when tammad is down.
pub async fn daemon_logs(
    ctx: &Ctx,
    lines: usize,
    follow: bool,
) -> Result<Option<Outcome>, CliError> {
    let path = ctx.root.log_path();
    let text = match std::fs::read(&path) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(CliError::from(e)),
    };
    let tail: Vec<String> = tail_lines(&text, lines)
        .into_iter()
        .map(clean_log_line)
        .collect();
    if !follow {
        let parsed: Vec<Value> = tail
            .iter()
            .map(|l| serde_json::from_str(l).unwrap_or_else(|_| json!({"raw": l})))
            .collect();
        let human = if tail.is_empty() {
            format!("no daemon log yet at {}", path.display())
        } else {
            tail.join("\n")
        };
        return Ok(Some(Outcome::ok(
            "daemon.logs",
            json!({"path": path, "count": parsed.len(), "lines": parsed}),
            human,
        )));
    }
    let mut out = std::io::stdout();
    for l in &tail {
        if writeln!(out, "{l}").is_err() {
            return Ok(None);
        }
    }
    let _ = out.flush();
    let mut offset = text.len() as u64;
    let mut shutdown = std::pin::pin!(crate::tui::shutdown_signal());
    loop {
        tokio::select! {
            _ = &mut shutdown => return Ok(None),
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
        let Ok(mut f) = std::fs::File::open(&path) else {
            continue;
        };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len < offset {
            offset = 0; // rotated / truncated
        }
        if len == offset || f.seek(SeekFrom::Start(offset)).is_err() {
            continue;
        }
        let mut chunk = Vec::new();
        if f.read_to_end(&mut chunk).is_err() {
            continue;
        }
        // Only consume complete lines; keep a partial trailing line for the next poll.
        let complete = chunk.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        offset += complete as u64;
        for line in chunk[..complete].lines().map_while(Result::ok) {
            if writeln!(out, "{}", clean_log_line(&line)).is_err() {
                return Ok(None);
            }
        }
        let _ = out.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_takes_the_last_lines() {
        assert_eq!(tail_lines("a\nb\nc\n", 2), vec!["b", "c"]);
        assert_eq!(tail_lines("a\n", 5), vec!["a"]);
        assert!(tail_lines("", 3).is_empty());
    }

    #[test]
    fn log_lines_are_terminal_safe() {
        assert!(!clean_log_line("x\u{1b}[31my").contains('\u{1b}'));
    }

    #[test]
    fn old_log_lines_lose_emails_homes_and_pairing_codes() {
        let users = "Users";
        let email = ["sam", "example.org"].join("@");
        let line = format!(r#"{{"message":"{email} paired TM-7K3QX-M9P2R in /{users}/sam/app"}}"#);
        let out = clean_log_line(&line);
        assert!(!out.contains("sam") && !out.contains("7K3QX"), "{out}");
    }
}
