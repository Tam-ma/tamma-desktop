//! `tamma timing <workflow>`: where a run's time went, read from the daemon's event store
//! (`workflow.timing`). `--json` prints the daemon's object as is; the plain form is a set of
//! tables: buckets, phases and steps, delays and blockers, turns with their models, answers,
//! and what the events could not tell.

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

/// `21m 05s`, `7s`, or `-` for nothing.
fn dur(ms: i64) -> String {
    if ms <= 0 {
        "-".into()
    } else if ms < 1000 {
        "<1s".into()
    } else {
        format::uptime(ms as u64)
    }
}

/// `HH:MM:SS` (UTC) of a Unix millisecond time.
fn clock(ms: i64) -> String {
    let s = ms.div_euclid(1000).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

fn text(v: &Value, key: &str) -> String {
    format::clean(v[key].as_str().unwrap_or("-"))
}

fn share(part: i64, whole: i64) -> String {
    if whole <= 0 {
        "-".into()
    } else {
        format!("{}%", (part * 100 + whole / 2) / whole)
    }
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

fn bucket_cells(b: &Value) -> Vec<String> {
    BUCKET_KEYS.iter().map(|k| dur(ms(b, k))).collect()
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
    let row = |name: &str, t: i64| vec![name.to_owned(), dur(t), share(t, wall)];
    let mut rows = vec![row("agent working", ms(b, "agent_ms"))];
    if separable {
        rows.push(row("tools running", ms(b, "tools_ms")));
    } else {
        rows.push(vec![
            "tools running".into(),
            "in agent".into(),
            "no tool events".into(),
        ]);
    }
    rows.push(row("waiting on the person", ms(b, "person_ms")));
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
    rows.push(row("repair rounds and retries", ms(b, "repair_ms")));
    rows.push(row("Tamma's own steps", ms(b, "tamma_ms")));
    rows.push(row("unexplained", ms(b, "unexplained_ms")));
    rows.push(row("total", wall));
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
        r.extend(bucket_cells(&ph["buckets"]));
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
            r.extend(bucket_cells(&st["buckets"]));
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
            let mut role = format!("{}/{}", text(t, "role"), text(t, "work_role"));
            if let Some(routing) = t["routing_role"].as_str() {
                let _ = write!(role, " via {}", format::clean(routing));
            }
            if let Some(flag) = t["role_flag"].as_str() {
                let _ = write!(role, " !{flag}:{}", text(t, "inputs_role"));
            }
            let model = match (t["requested_model"].as_str(), t["actual_model"].as_str()) {
                (Some(r), Some(a)) if r != a => {
                    format!("{} → {}", format::clean(r), format::clean(a))
                }
                (_, Some(a)) => format::clean(a),
                (Some(r), None) => format::clean(r),
                (None, None) => "-".into(),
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
            let tk = &t["tokens"];
            vec![
                t["index"].to_string(),
                place,
                agent,
                role,
                text(t, "account"),
                text(t, "provider"),
                model,
                session.into(),
                fallback,
                tokens(&tk["input"]),
                tokens(&tk["cache_read"]),
                tokens(&tk["cache_write"]),
                tokens(&tk["output"]),
                t["cost_usd"]
                    .as_str()
                    .map_or("-".into(), |c| format!("${}", format::clean(c))),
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
                    "MODEL",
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
        assert!(out.contains("sonnet → claude-sonnet-5-5"));
        assert!(out.contains("!contradicts_inputs:product_owner"));
        assert!(out.contains("!routing_role:planner"));
        assert!(out.contains("note: stage_start_inferred"));
    }

    #[test]
    fn durations_and_clock_times_read_plainly() {
        assert_eq!(dur(0), "-");
        assert_eq!(dur(400), "<1s");
        assert_eq!(dur(65_000), "1m 05s");
        assert_eq!(clock(1_796_540_021_375), "06:53:41");
        assert_eq!(share(1, 3), "33%");
        assert_eq!(share(1, 0), "-");
        assert_eq!(tokens(&json!(3_945_142)), "3.9M");
        assert_eq!(tokens(&json!(2713)), "2.7k");
        assert_eq!(tokens(&json!(8)), "8");
        assert_eq!(tokens(&Value::Null), "?");
    }
}
