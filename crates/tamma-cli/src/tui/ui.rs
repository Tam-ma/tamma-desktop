//! Rendering: a pure function of [`App`].
//!
//! ```text
//!  Tamma ─ <project> ─ <workflow|all workflows>                      ● connected
//!  tammad 0.1.0 · head 42 · Dial 85 · 2 pending · up 12m 08s
//! ┌ orc stream ───────────────────────────────┐┌ Inbox (2) ──────────────┐
//! │    41  WORKFLOW.STEP.COMPLETED  title=…   ││> ap-1  Merge PR  wf-1   │
//! └───────────────────────────────────────────┘└─────────────────────────┘
//!  threads  wf-1 ▶ running │ wf-2 ⏸ waiting
//!  /help for commands · Tab focus inbox · /desktop opens visual mode
//! ┌ > ────────────────────────────────────────────────────────────────────┐
//! │ /dial 90▏                                                            │
//! └──────────────────────────────────────────────────────────────────────┘
//! ```
//! Narrow terminals (< 80 columns) stack the inbox under the stream.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use ratatui::Frame;

use super::app::{App, Conn, Focus, StreamLine, HELP};
use crate::format;
use crate::model;

const NARROW: u16 = 80;

pub fn render(frame: &mut Frame, app: &App) {
    let [title, status, main, threads, hint, input] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(4),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(3),
    ])
    .areas(frame.area());

    render_title(frame, app, title);
    render_status(frame, app, status);
    let (stream_area, inbox_area) = if main.width < NARROW {
        let [a, b] = Layout::vertical([Constraint::Min(3), Constraint::Length(6)]).areas(main);
        (a, b)
    } else {
        let [a, b] = Layout::horizontal([Constraint::Percentage(64), Constraint::Percentage(36)])
            .areas(main);
        (a, b)
    };
    render_stream(frame, app, stream_area);
    render_inbox(frame, app, inbox_area);
    render_threads(frame, app, threads);
    render_hint(frame, app, hint);
    render_input(frame, app, input);
}

fn conn_span(conn: &Conn) -> Span<'static> {
    match conn {
        Conn::Connected => Span::styled("● connected", Style::new().fg(Color::Green)),
        Conn::Connecting => Span::styled("◌ connecting…", Style::new().fg(Color::Yellow)),
        Conn::Reconnecting { attempt, .. } => Span::styled(
            format!("◌ Reconnecting… (attempt {attempt})"),
            Style::new().fg(Color::Yellow),
        ),
    }
}

fn render_title(frame: &mut Frame, app: &App, area: Rect) {
    let project = format::clean(&app.model.project_name().unwrap_or_else(|| "local".into()));
    let scope = format::clean(app.attach.as_deref().unwrap_or("all workflows"));
    let left = format!(" Tamma ─ {project} ─ {scope} ");
    let conn = conn_span(&app.conn);
    let pad = (area.width as usize).saturating_sub(left.chars().count() + conn.width() + 1);
    let line = Line::from(vec![
        Span::styled(left, Style::new().add_modifier(Modifier::BOLD)),
        Span::raw(" ".repeat(pad)),
        conn,
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn render_status(frame: &mut Frame, app: &App, area: Rect) {
    let dial = app
        .dial
        .as_ref()
        .map_or_else(|| "Dial —".to_owned(), |d| format!("Dial {}", d.value));
    let mut parts = vec![
        format!("tammad {}", app.server_version.as_deref().unwrap_or("?")),
        format!("head {}", app.model.head),
        dial,
        format!("{} pending", app.decisions().len()),
    ];
    if let Some(ms) = app.uptime_ms {
        parts.push(format!("up {}", format::uptime(ms)));
    }
    if !app.stages.is_empty() {
        let done = app.stages.iter().filter(|(_, s)| s == "done").count();
        let current = app
            .stages
            .iter()
            .find(|(_, s)| s != "done")
            .map_or("complete".to_owned(), |(id, s)| {
                format!("{} {}", format::clean(id), format::clean(s))
            });
        parts.push(format!("stage {done}/{} {current}", app.stages.len()));
    }
    if let Conn::Reconnecting { reason, .. } = &app.conn {
        parts.push(format::clip(reason, 48));
    }
    let line = Line::from(Span::styled(
        format!(" {}", parts.join(" · ")),
        Style::new().fg(Color::Gray),
    ));
    frame.render_widget(Paragraph::new(line), area);
}

fn stream_style(line: &StreamLine) -> Style {
    match line.status.as_str() {
        "FAILED" | "REJECTED" => Style::new().fg(Color::Red),
        "PENDING" | "REQUESTED" => Style::new().fg(Color::Yellow),
        "COMPLETED" => Style::new().fg(Color::Green),
        _ => Style::new(),
    }
}

fn render_stream(frame: &mut Frame, app: &App, area: Rect) {
    let title = if app.scroll > 0 {
        format!(" orc stream (scrolled ↑{}) ", app.scroll)
    } else {
        " orc stream ".to_owned()
    };
    let block = Block::new().borders(Borders::ALL).title(title);
    let height = block.inner(area).height as usize;
    let end = app.stream.len().saturating_sub(app.scroll);
    let start = end.saturating_sub(height);
    let lines: Vec<Line> = if app.stream.is_empty() {
        vec![Line::from(Span::styled(
            "waiting for events…",
            Style::new().fg(Color::DarkGray),
        ))]
    } else {
        app.stream
            .range(start..end)
            .map(|l| {
                let dim = app
                    .attach
                    .as_deref()
                    .is_some_and(|wf| l.workflow.as_deref() != Some(wf));
                let base = if dim {
                    Style::new().fg(Color::DarkGray)
                } else {
                    Style::new()
                };
                Line::from(vec![
                    Span::styled(format!("{:>6} ", l.seq.to_string()), base),
                    Span::styled(
                        format!("{:<28} ", l.event_type),
                        base.patch(stream_style(l)),
                    ),
                    Span::styled(l.summary.clone(), base),
                ])
            })
            .collect()
    };
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn render_inbox(frame: &mut Frame, app: &App, area: Rect) {
    let decisions = app.decisions();
    let focused = app.focus == Focus::Inbox;
    let border = if focused {
        Style::new().fg(Color::Cyan)
    } else {
        Style::new()
    };
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(border)
        .title(format!(" Inbox ({}) ", decisions.len()));
    if decisions.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "no pending decisions",
                Style::new().fg(Color::DarkGray),
            ))
            .block(block),
            area,
        );
        return;
    }
    let items: Vec<ListItem> = decisions
        .iter()
        .map(|d| {
            let title = format::clean(if d.title.is_empty() { &d.id } else { &d.title });
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("{} ", format::clean(&d.id)),
                    Style::new().add_modifier(Modifier::BOLD),
                ),
                Span::raw(title),
                Span::styled(
                    d.workflow_id
                        .as_deref()
                        .map(|w| format!("  {}", format::clean(w)))
                        .unwrap_or_default(),
                    Style::new().fg(Color::DarkGray),
                ),
            ]))
        })
        .collect();
    let list = List::new(items)
        .block(block)
        .highlight_symbol("> ")
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    let mut state = ListState::default().with_selected(Some(app.selected));
    frame.render_stateful_widget(list, area, &mut state);
}

fn thread_icon(status: &str) -> &'static str {
    if status.contains("fail") {
        "✗"
    } else if model::is_resolved(status) {
        "✓"
    } else if status.contains("wait") || status.contains("pause") || status.contains("pending") {
        "⏸"
    } else {
        "▶"
    }
}

fn render_threads(frame: &mut Frame, app: &App, area: Rect) {
    let threads = app.model.threads();
    let mut spans = vec![Span::styled(
        " threads ",
        Style::new().add_modifier(Modifier::BOLD),
    )];
    if threads.is_empty() {
        spans.push(Span::styled("none", Style::new().fg(Color::DarkGray)));
    }
    for (i, t) in threads.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" │ ", Style::new().fg(Color::DarkGray)));
        }
        let style = if app.attach.as_deref() == Some(t.id.as_str()) {
            Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::new()
        };
        spans.push(Span::styled(
            format!(
                "{} {} {}",
                format::clean(&t.id),
                thread_icon(&t.status),
                format::clean(&t.status)
            ),
            style,
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::new().bg(Color::Black)),
        area,
    );
}

fn render_hint(frame: &mut Frame, app: &App, area: Rect) {
    let line = match &app.flash {
        Some(f) if f.error => Line::from(Span::styled(
            format!(" ✗ {}", format::clean(&f.text)),
            Style::new().fg(Color::Red),
        )),
        Some(f) => Line::from(Span::styled(
            format!(" {}", format::clean(&f.text)),
            Style::new().fg(Color::Cyan),
        )),
        None if app.show_help => Line::from(format!(" {HELP}")),
        None => Line::from(Span::styled(
            " /help for commands · Tab focus inbox · /desktop to open visual mode",
            Style::new().fg(Color::DarkGray),
        )),
    };
    frame.render_widget(Paragraph::new(line), area);
}

fn render_input(frame: &mut Frame, app: &App, area: Rect) {
    let focused = app.focus == Focus::Input;
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(if focused {
            Style::new().fg(Color::Cyan)
        } else {
            Style::new()
        })
        .title(" > ");
    let inner = block.inner(area);
    // Keep the cursor visible on long input by showing the tail.
    let width = inner.width.saturating_sub(1) as usize;
    let count = app.input.chars().count();
    let visible: String = app
        .input
        .chars()
        .skip(count.saturating_sub(width))
        .collect();
    let cursor_x = inner.x + visible.chars().count() as u16;
    frame.render_widget(Paragraph::new(visible).block(block), area);
    if focused {
        frame.set_cursor_position((cursor_x, inner.y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Dial;
    use crate::tui::net::NetEvent;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::Terminal;
    use serde_json::json;
    use tamma_core::{Seq, StoredEvent};
    use tamma_store::SyncResponse;

    fn event(seq: u64, ty: &str, payload: serde_json::Value, wf: &str) -> StoredEvent {
        serde_json::from_value(json!({
            "seq": seq.to_string(),
            "event_id": "0190f5e2-0000-7000-8000-000000000000",
            "type": ty,
            "schema_version": 1,
            "recorded_at": "2026-11-28T10:00:00.000Z",
            "correlation_id": "0190f5e2-0000-7000-8000-000000000000",
            "payload": payload,
            "tags": [{"key": "workflowId", "value": wf}],
        }))
        .unwrap()
    }

    fn text(buf: &Buffer) -> String {
        let mut s = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    fn draw(app: &App, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| render(f, app)).unwrap();
        text(terminal.backend().buffer())
    }

    fn seeded() -> App {
        let mut app = App::new(None);
        app.on_net(NetEvent::Connected {
            server_version: "0.1.0".into(),
            store_id: "s".into(),
            head: Seq::ZERO,
        });
        app.on_net(NetEvent::Sync(SyncResponse::Delta {
            events: vec![
                event(
                    1,
                    "PROJECT.REGISTER.COMPLETED",
                    json!({"project_id": "p1", "name": "tamma-desktop"}),
                    "wf-1",
                ),
                event(
                    2,
                    "WORKFLOW.START.COMPLETED",
                    json!({"workflow_id": "wf-1", "status": "running", "title": "Fix retry loop"}),
                    "wf-1",
                ),
                event(
                    3,
                    "WORKFLOW.START.COMPLETED",
                    json!({"workflow_id": "wf-2", "status": "waiting"}),
                    "wf-2",
                ),
                event(
                    4,
                    "APPROVAL.REQUEST.PENDING",
                    json!({"approval_id": "ap-1", "workflow_id": "wf-1", "title": "Merge PR #12"}),
                    "wf-1",
                ),
            ],
            high_water: Seq::new(4).unwrap(),
        }));
        app.on_net(NetEvent::Dial(Dial {
            value: 90,
            source: "daemon".into(),
            seq: None,
            document_type: None,
        }));
        app.on_net(NetEvent::Status(
            json!({"uptime_ms": 728_000, "version": "0.1.0"}),
        ));
        app
    }

    #[test]
    fn renders_all_zones() {
        let app = seeded();
        let screen = draw(&app, 120, 24);
        assert!(
            screen.contains("Tamma ─ tamma-desktop ─ all workflows"),
            "{screen}"
        );
        assert!(screen.contains("● connected"));
        assert!(screen.contains("tammad 0.1.0 · head 4 · Dial 90 · 1 pending · up 12m 08s"));
        assert!(screen.contains("orc stream"));
        assert!(screen.contains("APPROVAL.REQUEST.PENDING"));
        assert!(screen.contains("Inbox (1)"));
        assert!(screen.contains("> ap-1 Merge PR #12"));
        assert!(screen.contains("threads"));
        assert!(screen.contains("wf-2 ⏸ waiting"));
        assert!(screen.contains("wf-1 ▶ running"));
        assert!(screen.contains("/help for commands"));
    }

    #[test]
    fn workflow_failure_event_uses_error_icon_for_derived_status() {
        let mut app = App::new(None);
        app.on_net(NetEvent::Sync(SyncResponse::Delta {
            events: vec![event(
                1,
                "WORKFLOW.STEP.FAILED",
                json!({"workflow_id": "wf-1"}),
                "wf-1",
            )],
            high_water: Seq::new(1).unwrap(),
        }));
        assert!(draw(&app, 120, 24).contains("wf-1 ✗ step_failed"));
    }

    #[test]
    fn shows_input_flash_and_reconnecting() {
        let mut app = seeded();
        app.input = "/dial 9".into();
        app.on_net(NetEvent::Reconnecting {
            attempt: 2,
            reason: "connection lost".into(),
        });
        app.submit("/approve");
        let screen = draw(&app, 100, 20);
        assert!(screen.contains("Reconnecting… (attempt 2)"), "{screen}");
        assert!(screen.contains("/dial 9"));
        assert!(screen.contains("decisions are disabled"));
    }

    #[test]
    fn narrow_terminal_stacks_and_empty_states() {
        let app = App::new(Some("wf-9".into()));
        let screen = draw(&app, 60, 20);
        assert!(screen.contains("connecting"), "{screen}");
        assert!(screen.contains("waiting for events…"));
        assert!(screen.contains("no pending decisions"));
        assert!(screen.contains("wf-9"));
        assert!(screen.contains("threads none"));
    }

    #[test]
    fn tiny_terminal_does_not_panic() {
        let app = seeded();
        for (w, h) in [(1, 1), (10, 3), (20, 8)] {
            let _ = draw(&app, w, h);
        }
    }
}
