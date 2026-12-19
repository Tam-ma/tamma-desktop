//! `tamma timing <workflow>`: where a run's time went, read from the daemon's event store
//! (`workflow.timing`). `--json` prints the daemon's object as is; the plain form is a set of
//! tables: buckets, phases and steps, delays and blockers, turns with their CLIs and models,
//! answers, and what the events could not tell.

use std::fmt::Write as _;

use serde_json::{json, Value};

use crate::cli::TimingArgs;
use crate::commands::{Ctx, Outcome};
use crate::exit::{CliError, Exit};
use crate::format;

pub async fn timing(ctx: &Ctx, args: &TimingArgs) -> Result<Outcome, CliError> {
    let wf = args.workflow_id.as_str();
    let mut s = ctx.session().await?;
    let v = s
        .client
        .call("workflow.timing", json!({"workflow_id": wf}))
        .await
        .map_err(|e| match CliError::from(e) {
            err if err.exit == Exit::NotFound => err.with_workflow(wf),
            err => err,
        })?;
    let v = format::redacted(&v);
    let human = human(&v);
    Ok(Outcome::ok("timing", json!({"timing": v}), human))
}

fn ms(v: &Value, key: &str) -> i64 {
    v[key].as_i64().unwrap_or(0)
}

/// `1h 04m 09s`, `21m 05s`, `7s`, or `-` for nothing.
fn dur(ms: i64) -> String {
    if ms <= 0 {
        return "-".into();
    }
    if ms < 1000 {
        return "<1s".into();
    }
    let s = ms / 1000;
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}h {m:02}m {sec:02}s")
    } else if m > 0 {
        format!("{m}m {sec:02}s")
    } else {
        format!("{sec}s")
    }
}

/// Splits `n` whole units over `parts` (which add up to `whole`) in proportion, by largest
/// remainder, so the shown cells add up to the shown total.
fn apportion(parts: &[i64], whole: i64, n: i64) -> Vec<i64> {
    if whole <= 0 {
        return vec![0; parts.len()];
    }
    let exact: Vec<(i128, i128)> = parts
        .iter()
        .map(|p| {
            let x = i128::from((*p).max(0)) * i128::from(n);
            (x / i128::from(whole), x % i128::from(whole))
        })
        .collect();
    let mut out: Vec<i64> = exact.iter().map(|(q, _)| *q as i64).collect();
    let short = n - out.iter().sum::<i64>();
    let mut order: Vec<usize> = (0..parts.len()).filter(|&i| parts[i] > 0).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(exact[i].1));
    for &i in order.iter().take(short.max(0) as usize) {
        out[i] += 1;
    }
    out
}

/// Each bucket's time, rounded so the cells add up to `wall` as shown (whole seconds); a
/// bucket under half a second that rounds away shows `<1s`.
fn bucket_times(parts: &[i64], wall: i64) -> Vec<String> {
    let secs = apportion(parts, wall, wall / 1000);
    parts
        .iter()
        .zip(secs)
        .map(|(raw, s)| match (s, *raw > 0) {
            (0, true) => "<1s".into(),
            (s, _) => dur(s * 1000),
        })
        .collect()
}

/// `HH:MM:SS` (UTC) of a Unix millisecond time.
fn clock(ms: i64) -> String {
    let s = ms.div_euclid(1000).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

fn text(v: &Value, key: &str) -> String {
    format::clean(v[key].as_str().unwrap_or("-"))
}

fn tokens(v: &Value) -> String {
    match v.as_u64() {
        None => "?".into(),
        Some(n) if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1_000_000.0),
        Some(n) if n >= 1000 => format!("{:.1}k", n as f64 / 1000.0),
        Some(n) => n.to_string(),
    }
}

const BUCKET_KEYS: &[&str] = &[
    "agent_ms",
    "tools_ms",
    "person_ms",
    "repair_ms",
    "tamma_ms",
    "unexplained_ms",
];

fn bucket_cells(b: &Value, wall: i64) -> Vec<String> {
    let parts: Vec<i64> = BUCKET_KEYS.iter().map(|k| ms(b, k)).collect();
    bucket_times(&parts, wall)
}

/// The plain rendering.
pub fn human(v: &Value) -> String {
    let wall = ms(v, "wall_ms");
    let b = &v["buckets"];
    let p = &v["person"];
    let separable = v["tools_separable"].as_bool() == Some(true);
    let mut out = format!(
        "timing {} · {} · {} · {} → {} UTC ({} → {})\n\n",
        text(v, "workflow_id"),
        text(v, "definition_id"),
        text(v, "status"),
        clock(ms(v, "started_at_ms")),
        clock(ms(v, "ended_at_ms")),
        text(v, "start_source"),
        text(v, "end_source"),
    );
    // Times and shares rounded so each column adds up to its total line.
    let parts: Vec<i64> = BUCKET_KEYS.iter().map(|k| ms(b, k)).collect();
    let times = bucket_times(&parts, wall);
    let shares = apportion(&parts, wall, 100);
    let row =
        |name: &str, i: usize| vec![name.to_owned(), times[i].clone(), format!("{}%", shares[i])];
    let mut rows = vec![row("agent working", 0)];
    if separable {
        rows.push(row("tools running", 1));
    } else {
        rows.push(vec![
            "tools running".into(),
            "in agent".into(),
            "no tool events".into(),
        ]);
    }
    rows.push(row("waiting on the person", 2));
    rows.push(vec![
        format!("  {} tool approval(s)", p["tool_approvals"]),
        dur(ms(p, "tool_approval_ms")),
        String::new(),
    ]);
    rows.push(vec![
        format!("  {} question(s), card(s), gate(s)", p["cards"]),
        dur(ms(p, "card_ms")),
        String::new(),
    ]);
    if p["replies"].as_u64().unwrap_or(0) > 0 {
        rows.push(vec![
            format!("  {} reply(ies) in the request chat", p["replies"]),
            dur(ms(p, "reply_ms")),
            String::new(),
        ]);
    }
    if p["pauses"].as_u64().unwrap_or(0) > 0 {
        rows.push(vec![
            format!("  {} pause(s) until resumed", p["pauses"]),
            dur(ms(p, "pause_ms")),
            String::new(),
        ]);
    }
    rows.push(vec![
        "  (waits can overlap: these may add up to more)".into(),
        String::new(),
        String::new(),
    ]);
    rows.push(row("repair rounds and retries", 3));
    rows.push(row("Tamma's own steps", 4));
    rows.push(row("unexplained", 5));
    rows.push(vec![
        "total".into(),
        dur(wall),
        if wall > 0 { "100%".into() } else { "-".into() },
    ]);
    out.push_str(&format::table(
        &["WHERE THE TIME WENT", "TIME", "SHARE"],
        &rows,
    ));

    let headers = [
        "PHASE / STEP",
        "START",
        "WALL",
        "AGENT",
        "TOOLS",
        "PERSON",
        "REPAIR",
        "TAMMA",
        "UNEXPL",
        "TURNS",
        "AUTO",
        "AGENT (SUB-THREAD)",
    ];
    let mut rows = Vec::new();
    for ph in v["phases"].as_array().into_iter().flatten() {
        let who = match (
            ph["title"].as_str(),
            ph["agent"].as_str(),
            ph["actor"].as_str(),
        ) {
            (Some(t), Some(a), _) => format!("{} ({})", format::clean(a), format::clean(t)),
            (_, _, Some(actor)) => format::clean(actor),
            _ => "-".into(),
        };
        let mut r = vec![
            text(ph, "id"),
            clock(ms(ph, "started_at_ms")),
            dur(ms(ph, "wall_ms")),
        ];
        r.extend(bucket_cells(&ph["buckets"], ms(ph, "wall_ms")));
        let turns = ph["turns"].as_u64().unwrap_or(0);
        r.push(if turns == 0 {
            "none".into()
        } else {
            turns.to_string()
        });
        r.push(ph["auto_allowed_tool_calls"].to_string());
        r.push(who);
        rows.push(r);
        for st in ph["steps"].as_array().into_iter().flatten() {
            let mut r = vec![
                format!("  · {}", text(st, "id")),
                clock(ms(st, "started_at_ms")),
                dur(ms(st, "wall_ms")),
            ];
            r.extend(bucket_cells(&st["buckets"], ms(st, "wall_ms")));
            r.extend([String::new(), String::new(), String::new()]);
            rows.push(r);
        }
    }
    let _ = write!(out, "\n\n{}", format::table(&headers, &rows));

    let rows: Vec<Vec<String>> = v["delays"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            let place = match d["step"].as_str() {
                Some(s) => format!("{}/{}", text(d, "phase"), format::clean(s)),
                None => text(d, "phase"),
            };
            vec![
                clock(ms(d, "started_at_ms")),
                place,
                text(d, "kind"),
                dur(ms(d, "ms")),
                d["answered_by"].as_str().map_or("-".into(), format::clean),
                text(d, "cause"),
            ]
        })
        .collect();
    if !rows.is_empty() {
        let _ = write!(
            out,
            "\n\n{}",
            format::table(
                &["DELAY AT", "PHASE/STEP", "KIND", "LENGTH", "BY", "CAUSE"],
                &rows
            )
        );
    }

    let rows: Vec<Vec<String>> = v["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            let place = match t["step"].as_str() {
                Some(s) => format!("{}/{}", text(t, "phase"), format::clean(s)),
                None => text(t, "phase"),
            };
            let agent = match t["sub_thread"].as_str() {
                Some(s) => format!("{} ({})", text(t, "agent"), format::clean(s)),
                None => text(t, "agent"),
            };
            let mut role = text(t, "role");
            if let Some(work) = t["work_role"]
                .as_str()
                .filter(|w| Some(*w) != t["role"].as_str())
            {
                let _ = write!(role, "/{}", format::clean(work));
            }
            if let Some(brain) = t["brain_role"].as_str() {
                let _ = write!(role, " (brain: {})", format::clean(brain));
            } else if let Some(routing) = t["routing_role"].as_str() {
                let _ = write!(role, " via {}", format::clean(routing));
            }
            if let Some(flag) = t["role_flag"].as_str() {
                let _ = write!(role, " !{flag}:{}", text(t, "inputs_role"));
            }
            // Requested and actual stay apart: the actual model only as reported.
            let requested = t["requested_model"]
                .as_str()
                .map_or("-".into(), format::clean);
            let actual = match (t["actual_model"].as_str(), t["model_source"].as_str()) {
                (Some(a), _) => format::clean(a),
                (None, Some(source)) => format!("unknown ({})", format::clean(source)),
                (None, None) => "unknown".into(),
            };
            let session = match t["resumed"].as_bool() {
                Some(true) => "resumed",
                Some(false) => "new",
                None => "?",
            };
            let fallback = match t["fell_back"].as_bool() {
                Some(true) => format!("yes: {}", text(t, "fallback_reason")),
                Some(false) => "no".into(),
                None => "?".into(),
            };
            // The CLI the turn ran: a program, the Agent SDK's own, or none (an API account, or a local server such as Ollama or LM Studio),
            // in the same words as the desktop's run card.
            // A turn recorded before session starts named it: unknown.
            let c = &t["cli"];
            let cli = match (
                c["kind"].as_str(),
                c["name"].as_str(),
                c["version"].as_str(),
            ) {
                (Some("none"), _, _) => "no CLI".into(),
                (Some("bundled"), _, _) => "claude (Agent SDK's own)".into(),
                (_, Some(name), Some(version)) => {
                    format!("{} {}", format::clean(name), format::clean(version))
                }
                (_, Some(name), None) => format!("{} unknown", format::clean(name)),
                (_, None, _) => "unknown".into(),
            };
            let tk = &t["tokens"];
            vec![
                t["index"].to_string(),
                place,
                agent,
                role,
                text(t, "account"),
                text(t, "provider"),
                cli,
                requested,
                actual,
                session.into(),
                fallback,
                tokens(&tk["input"]),
                tokens(&tk["cache_read"]),
                tokens(&tk["cache_write"]),
                tokens(&tk["output"]),
                match t["cost_usd"].as_str() {
                    Some(c) if t["incomplete_pricing"].as_bool() == Some(true) => {
                        format!("~${} (incomplete)", format::clean(c))
                    }
                    Some(c) if t["cost_basis"].as_str() == Some("estimated") => {
                        format!("~${} (est)", format::clean(c))
                    }
                    Some(c) => format!("${}", format::clean(c)),
                    None if t["cost_source"].as_str() == Some("unpriced")
                        || t["incomplete_pricing"].as_bool() == Some(true) =>
                    {
                        "unknown (unpriced)".into()
                    }
                    None => "-".into(),
                },
                dur(ms(t, "ms")),
                t["repair"]
                    .as_str()
                    .map_or(String::new(), |r| format!("repair: {}", format::clean(r))),
            ]
        })
        .collect();
    if !rows.is_empty() {
        let _ = write!(
            out,
            "\n\n{}",
            format::table(
                &[
                    "#",
                    "PHASE/STEP",
                    "AGENT (SUB-THREAD)",
                    "ROLE/WORK ROLE",
                    "ACCOUNT",
                    "PROVIDER",
                    "CLI",
                    "REQUESTED",
                    "ACTUAL",
                    "SESSION",
                    "FALLBACK",
                    "IN",
                    "CACHE R",
                    "CACHE W",
                    "OUT",
                    "COST",
                    "TIME",
                    "NOTE",
                ],
                &rows
            )
        );
    }

    let rows: Vec<Vec<String>> = v["answers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            vec![
                clock(ms(a, "asked_at_ms")),
                text(a, "phase"),
                text(a, "kind"),
                text(a, "answered_by"),
                dur(ms(a, "wait_ms")),
                text(a, "subject"),
            ]
        })
        .collect();
    if !rows.is_empty() {
        let _ = write!(
            out,
            "\n\n{}",
            format::table(
                &["ASKED AT", "PHASE", "KIND", "ANSWERED BY", "WAIT", "WHAT"],
                &rows
            )
        );
    }
    // Each test run with one asked exact string changed: the cost of its runtime evidence.
    let rows: Vec<Vec<String>> = v["mutations"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            vec![
                clock(ms(m, "recorded_at_ms")),
                text(m, "origin"),
                m["occurrence"].as_u64().unwrap_or_default().to_string(),
                text(m, "point"),
                if m["caught"] == true { "yes" } else { "no" }.to_owned(),
                m["failed_tests"].as_u64().unwrap_or_default().to_string(),
                dur(ms(m, "ms")),
            ]
        })
        .collect();
    if !rows.is_empty() {
        let _ = write!(
            out,
            "\n\n{}",
            format::table(
                &[
                    "CHECKED AT",
                    "ASKED",
                    "PLACE",
                    "POINT",
                    "CAUGHT",
                    "FAILED",
                    "TIME"
                ],
                &rows
            )
        );
    }
    for n in v["notes"].as_array().into_iter().flatten() {
        let _ = write!(out, "\nnote: {} · {}", text(n, "code"), text(n, "detail"));
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tamma_core::StoredEvent;

    fn gridcalc() -> Value {
        let events: Vec<StoredEvent> = serde_json::from_str(include_str!(
            "../../tammad/src/run_timing/fixtures/gridcalc-sort.events.json"
        ))
        .unwrap();
        let t =
            tammad::run_timing::build("wf-01a24a21-66d7-713c-b818-c0ff037b3d4d", &events).unwrap();
        serde_json::to_value(t).unwrap()
    }

    #[test]
    fn the_plain_form_names_every_bucket_phase_delay_and_turn() {
        let out = human(&gridcalc());
        if std::env::var_os("TAMMA_PRINT_TIMING").is_some() {
            println!("{out}");
        }
        for line in [
            "agent working",
            "waiting on the person",
            "13 tool approval(s)",
            "5 question(s), card(s), gate(s)",
            "repair rounds and retries",
            "Tamma's own steps",
            "unexplained",
        ] {
            assert!(out.contains(line), "{line}");
        }
        // The run's tool calls come from its streamed turn events: a row of their own.
        let tools = out
            .lines()
            .find(|l| l.starts_with("tools running"))
            .unwrap();
        assert!(!tools.contains("in agent"), "{tools}");
        let total = out.lines().find(|l| l.starts_with("total ")).unwrap();
        assert!(
            total.contains("53m 52s") && total.ends_with("100%"),
            "{total}"
        );
        assert!(out.contains("  · red_review"));
        assert!(out.contains("tool_approval"));
        assert!(out.contains("workflow.start failed"));
        let review = out
            .lines()
            .find(|l| l.contains("claude-sonnet-5-5"))
            .unwrap();
        assert!(review.contains(" sonnet "), "{review}");
        // The shown bucket times add up to the shown total: 53m 52s.
        let secs: i64 = out
            .lines()
            .take_while(|l| !l.starts_with("total "))
            .filter(|l| !l.starts_with("  ") && !l.starts_with("WHERE"))
            .filter_map(|l| {
                let cells: Vec<&str> = l.split("  ").filter(|c| !c.trim().is_empty()).collect();
                cells.get(1).map(|c| c.trim().to_owned())
            })
            .map(|c| parse_dur(&c))
            .sum();
        assert_eq!(secs, 53 * 60 + 52);
        assert!(out.contains("!contradicts_inputs:product_owner"));
        assert!(out.contains("!routing_role:planner"));
        assert!(out.contains("note: stage_start_inferred"));
    }

    #[test]
    fn the_person_s_replies_in_the_request_chat_have_their_own_row() {
        let events: Vec<StoredEvent> = serde_json::from_str(include_str!(
            "../../tammad/src/run_timing/fixtures/gridcalc-sort-v0146.events.json"
        ))
        .unwrap();
        let t =
            tammad::run_timing::build("wf-01a24adf-4f3e-7385-b4c8-9d0ec9a2b7c6", &events).unwrap();
        let out = human(&serde_json::to_value(t).unwrap());
        let row = out
            .lines()
            .find(|l| l.contains("reply(ies) in the request chat"))
            .unwrap();
        assert!(
            row.starts_with("  1 reply(ies)") && row.contains("47s"),
            "{row}"
        );
        // The cards row no longer counts the reply.
        assert!(out.contains("6 question(s), card(s), gate(s)"));
        assert!(!human(&gridcalc()).contains("reply(ies)"));
    }

    /// Seconds in a shown duration (`<1s` and `-` are none).
    fn parse_dur(s: &str) -> i64 {
        s.split(' ')
            .filter_map(|p| {
                let (n, unit) = p.split_at(p.len().checked_sub(1)?);
                let n: i64 = n.parse().ok()?;
                Some(match unit {
                    "h" => n * 3600,
                    "m" => n * 60,
                    "s" => n,
                    _ => 0,
                })
            })
            .sum()
    }

    #[test]
    fn shown_cells_add_up_to_the_shown_total() {
        // 3 × 1.5 s = 4.5 s, shown as 4 s: largest remainders take the whole seconds.
        assert_eq!(apportion(&[1500, 1500, 1500], 4500, 4), vec![2, 1, 1]);
        assert_eq!(apportion(&[1, 2, 997], 1000, 100), vec![0, 0, 100]);
        assert_eq!(apportion(&[0, 0], 0, 0), vec![0, 0]);
        let cells = bucket_times(&[200, 59_900, 0], 60_100);
        assert_eq!(cells, ["<1s", "1m 00s", "-"]);
    }

    #[test]
    fn an_unreported_model_shows_as_unknown_never_as_the_request() {
        // As the daemon sends them for each model source: only `reported` has an actual model.
        let v = json!({"turns": [
            {"index": 1, "requested_model": "opus", "actual_model": null,
             "model_source": "account_default"},
            {"index": 2, "requested_model": null, "actual_model": null},
            {"index": 3, "requested_model": null, "actual_model": "model-real",
             "model_source": "reported", "cli": {"name": "claude", "version": "2.1.337"}},
            {"index": 4, "requested_model": "model-asked", "actual_model": null,
             "model_source": "selected"},
            {"index": 5, "requested_model": null, "actual_model": null,
             "model_source": "catalog"},
            {"index": 6, "requested_model": null, "actual_model": null,
             "model_source": "unresolved"},
        ]});
        let out = human(&v);
        let row = |i: &str| out.lines().find(|l| l.starts_with(i)).unwrap().to_owned();
        assert!(row("1 ").contains("opus") && row("1 ").contains("unknown (account_default)"));
        assert!(row("2 ").contains("unknown"));
        assert!(row("3 ").contains("model-real"));
        assert!(!row("3 ").contains("unknown"));
        assert!(row("4 ").contains("model-asked") && row("4 ").contains("unknown (selected)"));
        assert!(row("5 ").contains("unknown (catalog)"));
        assert!(row("6 ").contains("unknown (unresolved)"));
    }

    #[test]
    fn each_turn_names_its_cli_and_a_turn_recorded_without_one_shows_unknown() {
        let v = json!({"turns": [
            {"index": 1, "provider": "claudeAgent", "actual_model": "model-real",
             "cli": {"name": "claude", "version": "2.1.337", "path": "~/.local/bin/claude"}},
            {"index": 2, "provider": "codex", "actual_model": "model-real", "cli": null},
            {"index": 3, "provider": "codex", "actual_model": "model-real",
             "cli": {"name": "codex", "version": null, "path": null}},
            {"index": 4, "provider": "anthropicApi", "actual_model": "model-real",
             "cli": {"kind": "none"}},
            {"index": 5, "provider": "claudeAgent", "actual_model": "model-real",
             "cli": {"kind": "bundled", "name": "claude"}},
        ]});
        let out = human(&v);
        assert!(out.contains(" CLI "), "{out}");
        let row = |i: &str| out.lines().find(|l| l.starts_with(i)).unwrap().to_owned();
        assert!(row("1 ").contains("claude 2.1.337"), "{}", row("1 "));
        assert!(row("2 ").contains(" unknown "), "{}", row("2 "));
        assert!(row("3 ").contains("codex unknown"), "{}", row("3 "));
        // No CLI ran, or the Agent SDK's own: said so, never "unknown".
        assert!(
            row("4 ").contains(" no CLI ") && !row("4 ").contains("unknown"),
            "{}",
            row("4 ")
        );
        assert!(
            row("5 ").contains("claude (Agent SDK's own)"),
            "{}",
            row("5 ")
        );
        // A run recorded before the field: its turns load and show the CLI as unknown.
        let old = human(&gridcalc());
        let review = old
            .lines()
            .find(|l| l.contains("claude-sonnet-5-5"))
            .unwrap();
        assert!(review.contains(" unknown "), "{review}");
    }

    #[test]
    fn timing_table_renders_estimated_incomplete_and_unpriced_costs() {
        let v = json!({"turns": [
            {"index": 1, "actual_model": "m1", "cost_usd": "0.420000", "cost_basis": "list_price", "cost_source": "provider_reported"},
            {"index": 2, "actual_model": "m2", "cost_usd": "0.005150", "cost_basis": "estimated", "cost_source": "model_priced"},
            {"index": 3, "actual_model": "m3", "cost_usd": "0.000150", "cost_basis": "estimated", "incomplete_pricing": true},
            {"index": 4, "actual_model": "m4", "cost_usd": null, "cost_source": "unpriced"},
        ]});
        let out = human(&v);
        let row = |i: &str| out.lines().find(|l| l.starts_with(i)).unwrap().to_owned();
        assert!(row("1 ").contains("$0.420000") && !row("1 ").contains("~$"));
        assert!(row("2 ").contains("~$0.005150 (est)"), "{}", row("2 "));
        assert!(
            row("3 ").contains("~$0.000150 (incomplete)"),
            "{}",
            row("3 ")
        );
        assert!(row("4 ").contains("unknown (unpriced)"), "{}", row("4 "));
    }

    #[test]
    fn each_exact_string_mutation_run_shows_its_cost() {
        let v = json!({"mutations": [
            {"recorded_at_ms": 1_796_540_021_375_i64, "origin": "ASK-28", "occurrence": 1,
             "point": "first", "caught": true, "failed_tests": 1, "ms": 4_000},
            {"recorded_at_ms": 1_796_540_021_375_i64, "origin": "ASK-28", "occurrence": 1,
             "point": "last", "caught": false, "failed_tests": 0, "ms": 65_000},
        ]});
        let out = human(&v);
        assert!(out.contains("CAUGHT"), "{out}");
        let first = out.lines().find(|l| l.contains("first")).unwrap();
        assert!(
            first.contains("ASK-28") && first.contains(" yes ") && first.contains("4s"),
            "{first}"
        );
        let last = out.lines().find(|l| l.contains("last")).unwrap();
        assert!(last.contains(" no ") && last.contains("1m 05s"), "{last}");
        assert!(!human(&json!({})).contains("CAUGHT"));
    }

    #[test]
    fn durations_and_clock_times_read_plainly() {
        assert_eq!(dur(0), "-");
        assert_eq!(dur(400), "<1s");
        assert_eq!(dur(65_000), "1m 05s");
        assert_eq!(clock(1_796_540_021_375), "06:53:41");
        assert_eq!(dur(3_849_000), "1h 04m 09s");
        assert_eq!(tokens(&json!(3_945_142)), "3.9M");
        assert_eq!(tokens(&json!(2713)), "2.7k");
        assert_eq!(tokens(&json!(8)), "8");
        assert_eq!(tokens(&Value::Null), "?");
    }
}
