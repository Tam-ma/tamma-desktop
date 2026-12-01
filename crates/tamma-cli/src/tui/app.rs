//! Pure TUI state machine: keys and network events in, [`NetCommand`]s out. No I/O, so every
//! behavior is unit-testable and the renderer is a function of this state alone.

use std::collections::VecDeque;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tamma_core::event::tag_keys;
use tamma_core::{Seq, StoredEvent};
use tamma_store::SyncResponse;

use super::net::{NetCommand, NetEvent};
use crate::format;
use crate::model::{Decision, Dial, InboxItem, Model, DIAL_RANGE};

/// Bounded stream history.
pub const STREAM_CAP: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conn {
    Connecting,
    Connected,
    Reconnecting { attempt: u32, reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Input,
    Inbox,
}

/// One rendered line of the orchestrator stream.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamLine {
    pub seq: Seq,
    pub event_type: String,
    pub summary: String,
    pub workflow: Option<String>,
    /// `COMPLETED` / `FAILED` / other status segment, for styling.
    pub status: String,
}

impl StreamLine {
    pub fn from_event(e: &StoredEvent) -> Self {
        StreamLine {
            seq: e.seq,
            event_type: e.event_type.as_str().to_owned(),
            summary: format::event_summary(e),
            workflow: e.tag(tag_keys::WORKFLOW_ID).map(str::to_owned),
            status: e.event_type.status().to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flash {
    pub text: String,
    pub error: bool,
}

/// Parsed slash command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slash {
    Status,
    Dial(Option<u8>),
    Approve(Option<String>),
    Reject(String),
    Desktop,
    Inbox,
    /// Steer the attached workflow's thread.
    Steer(String),
    /// Switch the attached workflow (the workflow selector).
    Attach(String),
    /// List known workflows in the flash line.
    Workflows,
    /// Cancel the attached workflow; `true` once confirmed with `/stop yes`.
    Stop(bool),
    Help,
    Quit,
}

/// Parses one `/command args` line.
pub fn parse_slash(line: &str) -> Result<Slash, String> {
    let line = line.trim();
    let body = line
        .strip_prefix('/')
        .ok_or_else(|| "commands start with `/` (try /help)".to_owned())?;
    let (cmd, rest) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
    let rest = rest.trim();
    match cmd {
        "status" => Ok(Slash::Status),
        "dial" if rest.is_empty() => Ok(Slash::Dial(None)),
        "dial" => match rest.parse::<u8>() {
            Ok(v) if DIAL_RANGE.contains(&v) => Ok(Slash::Dial(Some(v))),
            _ => Err(format!(
                "/dial takes an integer {}-{}",
                DIAL_RANGE.start(),
                DIAL_RANGE.end()
            )),
        },
        "approve" => Ok(Slash::Approve((!rest.is_empty()).then(|| rest.to_owned()))),
        "reject" if rest.is_empty() => Err("/reject needs feedback: /reject <why>".into()),
        "reject" => Ok(Slash::Reject(rest.to_owned())),
        "desktop" => Ok(Slash::Desktop),
        "inbox" => Ok(Slash::Inbox),
        "steer" if rest.is_empty() => Err("/steer needs text: /steer <guidance>".into()),
        "steer" => Ok(Slash::Steer(rest.to_owned())),
        "attach" | "wf" if rest.is_empty() => Ok(Slash::Workflows),
        "attach" | "wf" => Ok(Slash::Attach(rest.to_owned())),
        "workflows" => Ok(Slash::Workflows),
        "stop" if rest.is_empty() => Ok(Slash::Stop(false)),
        "stop" if rest == "yes" => Ok(Slash::Stop(true)),
        "stop" => Err("/stop takes no argument; confirm with /stop yes".into()),
        "help" | "?" => Ok(Slash::Help),
        "quit" | "exit" | "q" => Ok(Slash::Quit),
        other => Err(format!("unknown command `/{other}` (try /help)")),
    }
}

pub const HELP: &str = "/status  /dial <0-100>  /approve [id]  /reject <why>  /steer <text>  \
                        /attach <wf>  /stop  /desktop  /inbox  /quit  · Tab: focus inbox · ↑↓ \
                        select · a approve · r reject · q / Ctrl-C detach (daemon keeps running)";

/// Whole TUI state.
#[derive(Debug, Clone)]
pub struct App {
    pub model: Model,
    pub stream: VecDeque<StreamLine>,
    pub input: String,
    pub focus: Focus,
    pub selected: usize,
    /// Lines scrolled up from the live tail (0 = following).
    pub scroll: usize,
    pub conn: Conn,
    /// Hydrated state is current since the last (re)connect.
    pub fresh: bool,
    pub server_version: Option<String>,
    pub uptime_ms: Option<u64>,
    pub dial: Option<Dial>,
    pub flash: Option<Flash>,
    pub attach: Option<String>,
    /// Stage progress of the attached workflow: `(stage_id, state)`.
    pub stages: Vec<(String, String)>,
    /// `/stop` was requested and awaits `/stop yes`.
    pub stop_pending: bool,
    /// Handoff cursor: events at or below it were already rendered by the source surface and
    /// are folded into the model without being shown again.
    pub stream_floor: Seq,
    pub should_quit: bool,
    pub show_help: bool,
}

impl App {
    pub fn new(attach: Option<String>) -> Self {
        App {
            model: Model::default(),
            stream: VecDeque::new(),
            input: String::new(),
            focus: Focus::Input,
            selected: 0,
            scroll: 0,
            conn: Conn::Connecting,
            fresh: false,
            server_version: None,
            uptime_ms: None,
            dial: None,
            flash: None,
            attach,
            stages: Vec::new(),
            stop_pending: false,
            stream_floor: Seq::ZERO,
            should_quit: false,
            show_help: false,
        }
    }

    pub fn decisions(&self) -> Vec<InboxItem> {
        let mut items = self.model.pending_decisions();
        if let Some(wf) = &self.attach {
            // An attached workflow's own decisions come first.
            items.sort_by_key(|i| i.workflow_id.as_deref() != Some(wf.as_str()));
        }
        items
    }

    pub fn selected_decision(&self) -> Option<InboxItem> {
        self.decisions().into_iter().nth(self.selected)
    }

    fn clamp_selection(&mut self) {
        let n = self.decisions().len();
        if n == 0 {
            self.selected = 0;
        } else if self.selected >= n {
            self.selected = n - 1;
        }
    }

    fn info(&mut self, text: impl Into<String>) {
        self.flash = Some(Flash {
            text: text.into(),
            error: false,
        });
    }

    fn error(&mut self, text: impl Into<String>) {
        self.flash = Some(Flash {
            text: text.into(),
            error: true,
        });
    }

    fn push_events(&mut self, events: &[StoredEvent]) {
        for e in events {
            if e.seq <= self.stream_floor || self.stream.back().is_some_and(|l| l.seq >= e.seq) {
                continue; // already shown (tail overlap / resumed cursor / handoff cursor)
            }
            self.stream.push_back(StreamLine::from_event(e));
            if self.stream.len() > STREAM_CAP {
                self.stream.pop_front();
            }
            if self.scroll > 0 {
                self.scroll += 1; // keep the viewport pinned while scrolled up
            }
        }
    }

    /// Applies a network update.
    pub fn on_net(&mut self, ev: NetEvent) {
        match ev {
            NetEvent::Connected {
                server_version,
                head,
                ..
            } => {
                self.conn = Conn::Connected;
                self.server_version = Some(server_version);
                self.model.head = self.model.head.max(head);
            }
            NetEvent::Sync(sync) => {
                if let SyncResponse::Delta { events, .. } = &sync {
                    self.push_events(events);
                }
                self.model.apply_sync(&sync);
                self.fresh = true;
                self.clamp_selection();
            }
            NetEvent::Tail(events) => self.push_events(&events),
            NetEvent::Events { events, high_water } => {
                for e in &events {
                    self.model.apply_event(e);
                }
                self.model.head = self.model.head.max(high_water);
                self.push_events(&events);
                self.clamp_selection();
            }
            NetEvent::Status(v) => {
                self.uptime_ms = v["uptime_ms"].as_u64();
                if let Some(ver) = v["version"].as_str() {
                    self.server_version = Some(ver.to_owned());
                }
            }
            NetEvent::Dial(d) => self.dial = Some(d),
            NetEvent::Stages {
                workflow_id,
                stages,
            } => {
                if self.attach.as_deref() == Some(workflow_id.as_str()) {
                    self.stages = stages;
                }
            }
            NetEvent::Notice { ok, text } => {
                if ok {
                    self.info(text)
                } else {
                    self.error(text)
                }
            }
            NetEvent::Reconnecting { attempt, reason } => {
                self.conn = Conn::Reconnecting { attempt, reason };
                self.fresh = false;
            }
        }
    }

    /// Handles one key press.
    pub fn on_key(&mut self, key: KeyEvent) -> Option<NetCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if ctrl => {
                self.should_quit = true;
                return None;
            }
            KeyCode::Char('d') if ctrl && self.input.is_empty() => {
                self.should_quit = true;
                return None;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::Input => Focus::Inbox,
                    Focus::Inbox => Focus::Input,
                };
                return None;
            }
            KeyCode::PageUp => {
                self.scroll = (self.scroll + 10).min(self.stream.len().saturating_sub(1));
                return None;
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_sub(10);
                return None;
            }
            _ => {}
        }
        match self.focus {
            Focus::Inbox => self.on_inbox_key(key),
            Focus::Input => self.on_input_key(key),
        }
    }

    fn move_selection(&mut self, down: bool) {
        let n = self.decisions().len();
        if n == 0 {
            return;
        }
        self.selected = if down {
            (self.selected + 1).min(n - 1)
        } else {
            self.selected.saturating_sub(1)
        };
    }

    fn on_inbox_key(&mut self, key: KeyEvent) -> Option<NetCommand> {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(false),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(true),
            KeyCode::Char('a') | KeyCode::Enter => return self.run(Slash::Approve(None)),
            KeyCode::Char('r') => {
                self.focus = Focus::Input;
                self.input = "/reject ".into();
            }
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Esc => self.focus = Focus::Input,
            _ => {}
        }
        None
    }

    fn on_input_key(&mut self, key: KeyEvent) -> Option<NetCommand> {
        match key.code {
            KeyCode::Enter => {
                let line = std::mem::take(&mut self.input);
                return self.submit(&line);
            }
            KeyCode::Esc => {
                self.input.clear();
                self.show_help = false;
            }
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Up if self.input.is_empty() => self.move_selection(false),
            KeyCode::Down if self.input.is_empty() => self.move_selection(true),
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.input.push(c);
            }
            _ => {}
        }
        None
    }

    /// Submits one input line.
    pub fn submit(&mut self, line: &str) -> Option<NetCommand> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        if !line.starts_with('/') {
            self.error(
                "plain input is only a prompt inside a workflow chat; type /help for commands",
            );
            return None;
        }
        match parse_slash(line) {
            Ok(cmd) => self.run(cmd),
            Err(e) => {
                self.error(e);
                None
            }
        }
    }

    fn require_fresh(&mut self) -> bool {
        if self.conn == Conn::Connected && self.fresh {
            true
        } else {
            self.error("reconnecting… decisions are disabled until state is fresh");
            false
        }
    }

    fn run(&mut self, cmd: Slash) -> Option<NetCommand> {
        match cmd {
            Slash::Status => Some(NetCommand::RefreshStatus),
            Slash::Dial(None) => {
                let d = self.dial.clone().unwrap_or_else(Dial::default_value);
                self.info(format!("dial {} ({})", d.value, d.source));
                None
            }
            Slash::Dial(Some(v)) => Some(NetCommand::SetDial(v)),
            Slash::Approve(id) => self.decide(id, Decision::Approve, None),
            Slash::Reject(feedback) => self.decide(None, Decision::Reject, Some(feedback)),
            Slash::Desktop => Some(NetCommand::OpenDesktop {
                workflow: self
                    .attach
                    .clone()
                    .or_else(|| self.selected_decision().and_then(|d| d.workflow_id)),
                // Hand off exactly what this surface has rendered: Desktop resumes after it.
                cursor: self.model.head,
            }),
            Slash::Steer(text) => match self.attach.clone() {
                Some(thread_id) => Some(NetCommand::Steer { thread_id, text }),
                None => {
                    self.error("attach a workflow first: /attach <workflow-id>");
                    None
                }
            },
            Slash::Attach(id) => {
                self.attach = Some(id.clone());
                self.stages.clear();
                self.stop_pending = false;
                self.info(format!("attached to {}", format::clean(&id)));
                Some(NetCommand::Stages(id))
            }
            Slash::Workflows => {
                let ids: Vec<String> = self
                    .model
                    .threads()
                    .iter()
                    .take(8)
                    .map(|r| format!("{} [{}]", format::clean(&r.id), format::clean(&r.status)))
                    .collect();
                if ids.is_empty() {
                    self.info("no workflows yet");
                } else {
                    self.info(format!("workflows: {} · /attach <id>", ids.join("  ")));
                }
                None
            }
            Slash::Stop(confirmed) => {
                let Some(wf) = self.attach.clone() else {
                    self.error("attach a workflow first: /attach <workflow-id>");
                    return None;
                };
                if confirmed && self.stop_pending {
                    self.stop_pending = false;
                    Some(NetCommand::StopWorkflow(wf))
                } else {
                    self.stop_pending = true;
                    self.error(format!(
                        "cancel workflow {}? type /stop yes to confirm (detaching with q never \
                         stops it)",
                        format::clean(&wf)
                    ));
                    None
                }
            }
            Slash::Inbox => {
                self.focus = Focus::Inbox;
                None
            }
            Slash::Help => {
                self.show_help = !self.show_help;
                self.info(HELP);
                None
            }
            Slash::Quit => {
                self.should_quit = true;
                None
            }
        }
    }

    fn decide(
        &mut self,
        id: Option<String>,
        decision: Decision,
        feedback: Option<String>,
    ) -> Option<NetCommand> {
        if !self.require_fresh() {
            return None;
        }
        let item = match id {
            Some(id) => self.decisions().into_iter().find(|d| d.id == id),
            None => self.selected_decision(),
        };
        match item {
            Some(item) => Some(NetCommand::Decide {
                item,
                decision,
                feedback,
            }),
            None => {
                self.error("no pending decision selected");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    pub(crate) fn approval_event(seq: u64, id: &str, wf: &str) -> StoredEvent {
        serde_json::from_value(json!({
            "seq": seq.to_string(),
            "event_id": "0190f5e2-0000-7000-8000-000000000000",
            "type": "APPROVAL.REQUEST.PENDING",
            "schema_version": 1,
            "recorded_at": "2026-11-28T10:00:00.000Z",
            "correlation_id": "0190f5e2-0000-7000-8000-000000000000",
            "payload": {"approval_id": id, "workflow_id": wf, "title": format!("Approve {id}")},
            "tags": [{"key": "workflowId", "value": wf}],
        }))
        .unwrap()
    }

    fn connected_app() -> App {
        let mut app = App::new(None);
        app.on_net(NetEvent::Connected {
            server_version: "0.1.0".into(),
            store_id: "s".into(),
            head: Seq::ZERO,
        });
        app.on_net(NetEvent::Sync(SyncResponse::Delta {
            events: vec![
                approval_event(1, "ap-1", "wf-1"),
                approval_event(2, "ap-2", "wf-2"),
            ],
            high_water: Seq::new(2).unwrap(),
        }));
        app
    }

    #[test]
    fn slash_parsing() {
        assert_eq!(parse_slash("/status"), Ok(Slash::Status));
        assert_eq!(parse_slash("/dial 0"), Ok(Slash::Dial(Some(0))));
        assert_eq!(parse_slash("/dial 50"), Ok(Slash::Dial(Some(50))));
        assert_eq!(parse_slash("/dial 90"), Ok(Slash::Dial(Some(90))));
        assert_eq!(parse_slash("/dial"), Ok(Slash::Dial(None)));
        assert!(parse_slash("/dial -1").is_err());
        assert!(parse_slash("/dial 101").is_err());
        assert!(parse_slash("/dial abc").is_err());
        assert_eq!(parse_slash("/approve"), Ok(Slash::Approve(None)));
        assert_eq!(
            parse_slash("/approve ap-9"),
            Ok(Slash::Approve(Some("ap-9".into())))
        );
        assert_eq!(
            parse_slash("/reject  too risky "),
            Ok(Slash::Reject("too risky".into()))
        );
        assert!(parse_slash("/reject").is_err());
        assert_eq!(parse_slash("/quit"), Ok(Slash::Quit));
        assert_eq!(parse_slash("/desktop"), Ok(Slash::Desktop));
        assert!(parse_slash("/nope").is_err());
        assert!(parse_slash("status").is_err());
    }

    #[test]
    fn typing_and_submitting_produces_commands() {
        let mut app = connected_app();
        for c in "/dial 92".chars() {
            assert!(app.on_key(key(KeyCode::Char(c))).is_none());
        }
        assert_eq!(app.input, "/dial 92");
        assert_eq!(
            app.on_key(key(KeyCode::Enter)),
            Some(NetCommand::SetDial(92))
        );
        assert!(app.input.is_empty());
        assert_eq!(app.submit("/status"), Some(NetCommand::RefreshStatus));
        assert!(app.submit("hello").is_none());
        assert!(app.flash.as_ref().unwrap().error);
    }

    #[test]
    fn inbox_selection_and_decisions() {
        let mut app = connected_app();
        assert_eq!(app.decisions().len(), 2);
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.focus, Focus::Inbox);
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Down)); // clamped
        assert_eq!(app.selected, 1);
        match app.on_key(key(KeyCode::Char('a'))) {
            Some(NetCommand::Decide { item, decision, .. }) => {
                assert_eq!(item.id, "ap-2");
                assert_eq!(decision, Decision::Approve);
            }
            other => panic!("{other:?}"),
        }
        app.on_key(key(KeyCode::Char('r')));
        assert_eq!(app.focus, Focus::Input);
        assert_eq!(app.input, "/reject ");
        match app.submit("/reject not now") {
            Some(NetCommand::Decide {
                item,
                decision: Decision::Reject,
                feedback,
            }) => {
                assert_eq!(item.id, "ap-2");
                assert_eq!(feedback.as_deref(), Some("not now"));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            app.submit("/approve ap-1"),
            Some(NetCommand::Decide { item, .. }) if item.id == "ap-1"
        ));
    }

    #[test]
    fn decisions_are_disabled_while_reconnecting() {
        let mut app = connected_app();
        app.on_net(NetEvent::Reconnecting {
            attempt: 1,
            reason: "closed".into(),
        });
        assert!(app.submit("/approve").is_none());
        assert!(app.flash.as_ref().unwrap().text.contains("reconnecting"));
        // Read-only commands still go through.
        assert_eq!(app.submit("/status"), Some(NetCommand::RefreshStatus));
    }

    #[test]
    fn live_events_update_model_and_stream() {
        let mut app = connected_app();
        assert_eq!(app.stream.len(), 2);
        let mut resolved = approval_event(3, "ap-1", "wf-1");
        resolved.event_type = tamma_core::EventType::parse("APPROVAL.RESPOND.COMPLETED").unwrap();
        resolved.payload = json!({"approval_id": "ap-1", "status": "approved"});
        app.on_net(NetEvent::Events {
            events: vec![resolved.clone()],
            high_water: Seq::new(3).unwrap(),
        });
        assert_eq!(app.decisions().len(), 1);
        assert_eq!(app.stream.len(), 3);
        // Duplicate delivery after a resume is ignored in the stream.
        app.on_net(NetEvent::Tail(vec![resolved]));
        assert_eq!(app.stream.len(), 3);
        assert_eq!(app.model.head.get(), 3);
    }

    #[test]
    fn ctrl_c_and_quit() {
        let mut app = App::new(None);
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit);
        let mut app = App::new(None);
        app.submit("/quit");
        assert!(app.should_quit);
    }

    #[test]
    fn desktop_targets_attached_workflow() {
        let mut app = App::new(Some("wf-7".into()));
        app.model.head = Seq::new(41).unwrap();
        assert_eq!(
            app.submit("/desktop"),
            Some(NetCommand::OpenDesktop {
                workflow: Some("wf-7".into()),
                cursor: Seq::new(41).unwrap(),
            })
        );
    }

    #[test]
    fn steer_attach_and_confirmed_stop() {
        let mut app = App::new(None);
        assert!(app.submit("/steer focus on tests").is_none());
        assert!(app.flash.as_ref().is_some_and(|f| f.error));
        assert_eq!(
            app.submit("/attach wf-3"),
            Some(NetCommand::Stages("wf-3".into()))
        );
        assert_eq!(app.attach.as_deref(), Some("wf-3"));
        assert_eq!(
            app.submit("/steer focus on tests"),
            Some(NetCommand::Steer {
                thread_id: "wf-3".into(),
                text: "focus on tests".into()
            })
        );
        // `/stop yes` without a prior `/stop` never cancels.
        assert!(app.submit("/stop yes").is_none());
        assert!(app.submit("/stop").is_none());
        assert!(app.stop_pending);
        assert_eq!(
            app.submit("/stop yes"),
            Some(NetCommand::StopWorkflow("wf-3".into()))
        );
        assert!(parse_slash("/stop now").is_err());
        assert_eq!(parse_slash("/attach"), Ok(Slash::Workflows));
    }

    #[test]
    fn handoff_cursor_folds_but_does_not_reshow_events() {
        let mut app = App::new(Some("wf-1".into()));
        app.stream_floor = Seq::new(2).unwrap();
        let events: Vec<StoredEvent> = (1..=4)
            .map(|i| approval_event(i, &format!("ap-{i}"), "wf-1"))
            .collect();
        app.on_net(NetEvent::Events {
            events,
            high_water: Seq::new(4).unwrap(),
        });
        assert_eq!(app.model.pending_decisions().len(), 4);
        let shown: Vec<u64> = app.stream.iter().map(|l| l.seq.get()).collect();
        assert_eq!(shown, vec![3, 4]);
    }

    #[test]
    fn stages_only_apply_to_the_attached_workflow() {
        let mut app = App::new(Some("wf-1".into()));
        app.on_net(NetEvent::Stages {
            workflow_id: "wf-2".into(),
            stages: vec![("plan".into(), "done".into())],
        });
        assert!(app.stages.is_empty());
        app.on_net(NetEvent::Stages {
            workflow_id: "wf-1".into(),
            stages: vec![("plan".into(), "done".into())],
        });
        assert_eq!(app.stages.len(), 1);
    }
}
