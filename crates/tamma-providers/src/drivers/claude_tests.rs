//! Mock-peer tests for both Claude transports. The in-process peer runs on every OS; only the
//! real-spawn smoke test is Unix-gated (it uses a `/bin/sh` mock `claude`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;
use crate::driver::{FnApprovals, FnSink, McpServerSpec, TurnControl, TurnOptions};
use crate::launch_env::LaunchEnv;
use crate::profiles::ProfileLayout;
use crate::registry::{InstanceSpec, Registry};

const WAIT: Duration = Duration::from_secs(10);

/// Writes complete JSON lines from the driver to the mock.
struct LineWriter {
    buf: Vec<u8>,
    tx: mpsc::Sender<Value>,
}

impl Write for LineWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let v: Value = serde_json::from_slice(&line).expect("driver writes JSON lines");
            let _ = self.tx.send(v);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct MockProcess {
    handle: Option<std::thread::JoinHandle<()>>,
    killed: Arc<AtomicBool>,
}

impl PeerProcess for MockProcess {
    fn kill(&mut self) {
        self.killed.store(true, Ordering::SeqCst);
    }

    fn wait_for(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while let Some(h) = &self.handle {
            if h.is_finished() {
                if let Some(h) = self.handle.take() {
                    h.join().expect("mock peer panicked");
                }
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
}

/// The mock harness side of the conversation.
struct MockPeer {
    rx: mpsc::Receiver<Value>,
    tx: mpsc::Sender<StampedLine>,
}

impl MockPeer {
    fn recv(&self) -> Value {
        self.rx.recv_timeout(WAIT).expect("driver frame")
    }

    fn emit(&self, v: Value) {
        let _ = self.tx.send((Instant::now(), format!("{v}\n")));
    }

    /// Waits until the driver closes stdin.
    fn wait_eof(&self) {
        while self.rx.recv_timeout(WAIT).is_ok() {}
    }
}

fn mock(script: impl FnOnce(MockPeer) + Send + 'static) -> (Peer, Arc<AtomicBool>) {
    let (to_mock, from_driver) = mpsc::channel();
    let (to_driver, lines) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        script(MockPeer {
            rx: from_driver,
            tx: to_driver,
        })
    });
    let killed = Arc::new(AtomicBool::new(false));
    let peer = Peer::from_parts(
        Box::new(LineWriter {
            buf: Vec::new(),
            tx: to_mock,
        }),
        lines,
        Box::new(MockProcess {
            handle: Some(handle),
            killed: killed.clone(),
        }),
        None,
    );
    (peer, killed)
}

/// [`drive_session_restricted`] for a peer that is not asked for its version and settings.
fn drive_unchecked(
    peer: Peer,
    wire: &dyn Wire,
    opening: &[Value],
    exec: &TurnExecutionContext,
    limits: SessionLimits,
    allowed_tools: Option<&[String]>,
    launched_model: Option<&str>,
) -> Result<TurnOutcome, ProviderError> {
    let opening = Opening {
        first: opening.to_vec(),
        ..Opening::default()
    };
    drive_session_restricted(
        peer,
        wire,
        &opening,
        exec,
        limits,
        allowed_tools,
        launched_model,
    )
}

fn limits() -> SessionLimits {
    SessionLimits {
        turn_timeout: Duration::from_secs(30),
        cancel_grace: Duration::from_millis(300),
        exit_grace: Duration::from_secs(5),
    }
}

fn collecting() -> (Arc<CollectingSink>, TurnExecutionContext) {
    let sink = Arc::new(CollectingSink::new());
    let exec = TurnExecutionContext::new(sink.clone());
    (sink, exec)
}

fn user_text(frame: &Value) -> &str {
    frame
        .pointer("/message/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn ok_result(text: &str) -> Value {
    json!({
        "type": "result", "subtype": "success", "is_error": false, "result": text,
        "session_id": "s-1", "uuid": "u-1", "total_cost_usd": 0.5,
        "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 3,
                  "cache_creation_input_tokens": 4},
    })
}

fn can_use_tool(id: &str, tool: &str) -> Value {
    json!({
        "type": "control_request", "request_id": id,
        "request": {"subtype": "can_use_tool", "tool_name": tool,
                    "input": {"command": "ls"}, "tool_use_id": format!("tu-{id}"),
                    "permission_suggestions": [{"type": "addRules"}]},
    })
}

#[test]
fn stream_json_streams_deltas_tools_rate_limits_and_usage() {
    let (peer, _) = mock(|m| {
        assert_eq!(user_text(&m.recv()), "hello");
        m.emit(json!({"type": "system", "subtype": "init", "session_id": "s-1"}));
        for t in ["Hel", "lo"] {
            m.emit(
                json!({"type": "stream_event", "session_id": "s-1", "event": {
                "type": "content_block_delta", "delta": {"type": "text_delta", "text": t}}}),
            );
        }
        m.emit(
            json!({"type": "stream_event", "event": {"type": "content_block_delta",
            "delta": {"type": "thinking_delta", "thinking": "hmm"}}}),
        );
        m.emit(json!({"type": "assistant", "message": {"content": [
            {"type": "text", "text": "Hello"},
            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}]}}));
        m.emit(json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "text", "text": "ok"}]}]}}));
        m.emit(json!({"type": "rate_limit_event", "rate_limit_info": {
            "status": "allowed_warning", "rateLimitType": "five_hour", "resetsAt": 1_700_000_000,
            "utilization": 0.9}}));
        m.emit(json!("not an object"));
        m.emit(ok_result("Hello"));
        m.wait_eof();
    });
    let (sink, exec) = collecting();
    let wire = StreamJsonWire;
    let out = drive_session(peer, &wire, &[wire.user_frame("hello")], &exec, limits()).unwrap();
    assert_eq!(out.output, "Hello");
    assert_eq!(out.native_thread_id.as_deref(), Some("s-1"));
    assert_eq!(out.reported_cost_micros, Some(500_000));
    assert_eq!(out.usage.cache_write_input_tokens, 4);
    assert_eq!(out.usage.cached_input_tokens, 3);
    assert_eq!(out.usage_id.as_deref(), Some("u-1"));

    let events = sink.events();
    assert_eq!(
        events[0],
        TurnEvent::SessionStarted {
            native_thread_id: "s-1".into()
        }
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, TurnEvent::SessionStarted { .. }))
            .count(),
        1
    );
    assert_eq!(sink.text(), "Hello", "assistant text is not duplicated");
    assert!(events.contains(&TurnEvent::ThinkingDelta { text: "hmm".into() }));
    assert!(events.contains(&TurnEvent::ToolCallStarted {
        call_id: "t1".into(),
        name: "Bash".into(),
        input: json!({"command": "ls"}),
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    }));
    assert!(events.contains(&TurnEvent::ToolCallCompleted {
        call_id: "t1".into(),
        output: "ok".into(),
        is_error: false,
        exit_code: None,
    }));
    assert!(events.iter().any(|e| matches!(e,
        TurnEvent::RateLimitObserved { window_id: Some(w), resets_at_ms: Some(ms), .. }
            if w == "session" && *ms == 1_700_000_000_000)));
    assert!(matches!(events.last(), Some(TurnEvent::TurnCompleted(_))));
    assert!(events
        .iter()
        .any(|e| matches!(e, TurnEvent::UsageUpdated(u) if u.input_tokens == 10)));
}

#[test]
fn stream_json_approvals_allow_session_and_deny() {
    let (peer, _) = mock(|m| {
        m.recv();
        m.emit(can_use_tool("r1", "Bash"));
        let a = m.recv();
        assert_eq!(a["type"], "control_response");
        assert_eq!(a["response"]["request_id"], "r1");
        assert_eq!(a["response"]["response"]["behavior"], "allow");
        assert_eq!(a["response"]["response"]["updatedInput"]["command"], "ls");
        // Claude's own (wider) rules are never sent: Tamma's gate answers every request.
        assert!(a["response"]["response"]["updatedPermissions"].is_null());
        m.emit(can_use_tool("r2", "Bash"));
        let b = m.recv();
        assert_eq!(b["response"]["response"]["behavior"], "allow");
        m.emit(can_use_tool("r3", "Write"));
        let c = m.recv();
        assert_eq!(c["response"]["response"]["behavior"], "deny");
        assert_eq!(c["response"]["response"]["message"], "writes need review");
        m.emit(ok_result("done"));
        m.wait_eof();
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let (sink, exec) = collecting();
    let exec = exec.with_approvals(Arc::new(FnApprovals(move |r: &ApprovalRequest| {
        counter.fetch_add(1, Ordering::SeqCst);
        if r.tool_name == "Bash" {
            ApprovalDecision::AllowOnce
        } else {
            ApprovalDecision::deny("writes need review")
        }
    })));
    let wire = StreamJsonWire;
    drive_session(peer, &wire, &[wire.user_frame("go")], &exec, limits()).unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "every request reaches Tamma's gate"
    );
    let asked = sink
        .events()
        .into_iter()
        .filter(|e| matches!(e, TurnEvent::ApprovalRequested(_)))
        .count();
    assert_eq!(asked, 3);
}

#[test]
fn stream_json_fails_closed_without_handler_and_answers_questions_and_unknown_controls() {
    let (peer, _) = mock(|m| {
        m.recv();
        m.emit(can_use_tool("r1", "Bash"));
        let a = m.recv();
        assert_eq!(a["response"]["response"]["behavior"], "deny");
        m.emit(
            json!({"type": "control_request", "request_id": "q1", "request": {
            "subtype": "can_use_tool", "tool_name": "AskUserQuestion",
            "input": {"questions": [{"question": "Which db?"}]}}}),
        );
        let q = m.recv();
        assert_eq!(q["response"]["response"]["behavior"], "deny");
        m.emit(json!({"type": "control_request", "request_id": "h1",
            "request": {"subtype": "hook_callback"}}));
        let h = m.recv();
        assert_eq!(h["response"]["subtype"], "error");
        assert_eq!(h["response"]["request_id"], "h1");
        m.emit(ok_result("done"));
        m.wait_eof();
    });
    let (sink, exec) = collecting();
    let wire = StreamJsonWire;
    drive_session(peer, &wire, &[wire.user_frame("go")], &exec, limits()).unwrap();
    assert!(sink.events().iter().any(|e| matches!(e,
        TurnEvent::UserQuestionRequested(q) if q.questions[0]["question"] == "Which db?")));
}

/// Limits whose cancel grace outlasts any scheduling stall, for tests where the peer answers.
fn patient_limits() -> SessionLimits {
    SessionLimits {
        cancel_grace: WAIT,
        ..limits()
    }
}

#[test]
fn stream_json_cancel_sends_interrupt_then_reports_cancelled() {
    let (peer, killed) = mock(|m| {
        m.recv();
        m.emit(text_delta("working"));
        let f = m.recv();
        assert_eq!(f["type"], "control_request");
        assert_eq!(f["request"]["subtype"], "interrupt");
        m.emit(cancelled_result());
        m.wait_eof();
    });
    let exec = cancel_on_first_delta();
    let wire = StreamJsonWire;
    let e = drive_session(
        peer,
        &wire,
        &[wire.user_frame("go")],
        &exec,
        patient_limits(),
    )
    .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(
        !killed.load(Ordering::SeqCst),
        "graceful interrupt, no kill"
    );
}

/// A peer whose answer is in before the interrupt goes out (the sink cancels on the first
/// delta and holds the driver until the mock has written its result) but that takes longer
/// than the cancel grace to exit is not killed: once it has answered, only `exit_grace` bounds
/// its exit. Nothing here races the grace except the slow exit itself.
#[test]
fn stream_json_cancel_spares_a_peer_that_answered_but_exits_slowly() {
    let grace = limits().cancel_grace;
    let answered = Arc::new(std::sync::Barrier::new(2));
    let peer_side = answered.clone();
    let (peer, killed) = mock(move |m| {
        m.recv();
        m.emit(text_delta("working"));
        m.emit(cancelled_result());
        peer_side.wait();
        assert_eq!(m.recv()["request"]["subtype"], "interrupt");
        m.wait_eof();
        // Still flushing its session after stdin closed: stdout stays open past the grace.
        std::thread::sleep(grace * 2);
    });
    let control = TurnControl::new();
    let trigger = control.clone();
    let exec = TurnExecutionContext::new(Arc::new(FnSink(move |e: TurnEvent| {
        if matches!(e, TurnEvent::TextDelta { .. }) {
            trigger.cancel();
            answered.wait();
        }
    })))
    .with_control(control);
    let wire = StreamJsonWire;
    let e = drive_session(peer, &wire, &[wire.user_frame("go")], &exec, limits()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(!killed.load(Ordering::SeqCst), "it answered in time");
}

/// The driver itself is late (a slow sink holds its thread past the grace) while the peer's
/// answer has been waiting since before the interrupt went out: the answer counts, and nothing
/// is killed. The real case is a cold `classify_text` on the cancelled result, ~200 ms in a
/// fresh debug test process.
#[test]
fn stream_json_cancel_counts_an_answer_that_arrived_while_the_driver_was_busy() {
    let grace = limits().cancel_grace;
    let answered = Arc::new(std::sync::Barrier::new(2));
    let peer_side = answered.clone();
    let (peer, killed) = mock(move |m| {
        m.recv();
        m.emit(text_delta("working"));
        m.emit(text_delta("stall"));
        m.emit(cancelled_result());
        peer_side.wait();
        assert_eq!(m.recv()["request"]["subtype"], "interrupt");
        m.wait_eof();
    });
    let control = TurnControl::new();
    let trigger = control.clone();
    let exec = TurnExecutionContext::new(Arc::new(FnSink(move |e: TurnEvent| match e {
        TurnEvent::TextDelta { text } if text == "working" => {
            trigger.cancel();
            answered.wait();
        }
        TurnEvent::TextDelta { text } if text == "stall" => std::thread::sleep(grace * 2),
        _ => {}
    })))
    .with_control(control);
    let wire = StreamJsonWire;
    let e = drive_session(peer, &wire, &[wire.user_frame("go")], &exec, limits()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(
        !killed.load(Ordering::SeqCst),
        "the answer was in before the deadline"
    );
}

/// A peer that answers the interrupt but then holds stdout open is still killed, by
/// `exit_grace` counted from its answer. The long cancel grace means only that bound can kill.
#[test]
fn stream_json_cancel_kills_a_peer_that_answered_but_never_exits_after_exit_grace() {
    let exit_grace = Duration::from_millis(200);
    let answered_at = Arc::new(std::sync::Mutex::new(None::<Instant>));
    let peer_side = answered_at.clone();
    let (peer, killed) = mock(move |m| {
        m.recv();
        m.emit(text_delta("working"));
        assert_eq!(m.recv()["request"]["subtype"], "interrupt");
        *peer_side.lock().unwrap() = Some(Instant::now());
        m.emit(cancelled_result());
        m.wait_eof();
        // Never closes stdout while the driver waits.
        std::thread::sleep(WAIT * 2);
    });
    let exec = cancel_on_first_delta();
    let limits = SessionLimits {
        exit_grace,
        ..patient_limits()
    };
    let wire = StreamJsonWire;
    let e = drive_session(peer, &wire, &[wire.user_frame("go")], &exec, limits).unwrap_err();
    let returned = Instant::now();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(
        killed.load(Ordering::SeqCst),
        "a peer that never exits is killed"
    );
    let answered = answered_at.lock().unwrap().expect("the peer answered");
    let after_answer = returned - answered;
    assert!(
        after_answer >= exit_grace,
        "killed {after_answer:?} after the answer"
    );
    // The cancel grace is `WAIT`: a kill it caused would come about `WAIT` after the answer.
    assert!(
        after_answer < WAIT / 2,
        "killed by exit_grace, not by the cancel grace"
    );
}

/// A cancel that arrives after the result was read (stdin already closed) keeps the
/// `cancel_grace` deadline: a peer that then holds stdout open is killed by it.
#[test]
fn stream_json_cancel_after_the_result_kills_a_peer_that_holds_stdout_at_cancel_grace() {
    let (peer, killed) = mock(|m| {
        m.recv();
        m.emit(ok_result("done"));
        m.wait_eof();
        // Never closes stdout while the driver waits.
        std::thread::sleep(WAIT * 2);
    });
    let control = TurnControl::new();
    let trigger = control.clone();
    let cancelled_at = Arc::new(std::sync::Mutex::new(None::<Instant>));
    let seen = cancelled_at.clone();
    // The result's usage reaches the sink while the result is handled: the cancel comes after
    // it was read, and the interrupt goes out with stdin already closed.
    let exec = TurnExecutionContext::new(Arc::new(FnSink(move |e: TurnEvent| {
        if matches!(e, TurnEvent::UsageUpdated(_)) {
            *seen.lock().unwrap() = Some(Instant::now());
            trigger.cancel();
        }
    })))
    .with_control(control);
    let limits = SessionLimits {
        exit_grace: WAIT,
        ..limits()
    };
    let wire = StreamJsonWire;
    let e = drive_session(peer, &wire, &[wire.user_frame("go")], &exec, limits).unwrap_err();
    let returned = Instant::now();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(
        killed.load(Ordering::SeqCst),
        "a peer that holds stdout is killed"
    );
    let cancelled = cancelled_at.lock().unwrap().expect("the result was read");
    let after_cancel = returned - cancelled;
    assert!(
        after_cancel >= limits.cancel_grace,
        "killed {after_cancel:?} after the cancel"
    );
    assert!(
        after_cancel < WAIT / 2,
        "killed by the cancel grace, not by exit_grace"
    );
}

/// The real stdout reader stamps a line when it reads it, not when the driver takes it. The
/// test takes the line `HELD` after the read; a stamp up to `HELD - SLACK` late still passes, so
/// only a reader that stamps later than that (or before the read) fails.
#[test]
fn line_reader_stamps_a_line_when_it_arrives() {
    const HELD: Duration = Duration::from_millis(1500);
    const SLACK: Duration = Duration::from_millis(500);
    struct SlowOnce {
        yielded_at: Arc<std::sync::Mutex<Option<Instant>>>,
        done: bool,
    }
    impl Read for SlowOnce {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.done {
                return Ok(0);
            }
            std::thread::sleep(Duration::from_millis(100));
            let line = b"{\"type\":\"result\"}\n";
            buf[..line.len()].copy_from_slice(line);
            self.done = true;
            *self.yielded_at.lock().unwrap() = Some(Instant::now());
            Ok(line.len())
        }
    }
    let yielded_at = Arc::new(std::sync::Mutex::new(None));
    let lines = spawn_line_reader(SlowOnce {
        yielded_at: yielded_at.clone(),
        done: false,
    });
    let deadline = Instant::now() + WAIT;
    let yielded = loop {
        if let Some(at) = *yielded_at.lock().unwrap() {
            break at;
        }
        assert!(Instant::now() < deadline, "the reader never read");
        std::thread::sleep(Duration::from_millis(5));
    };
    std::thread::sleep(HELD);
    let (stamp, line) = lines.recv_timeout(WAIT).expect("a line");
    let taken = Instant::now();
    assert_eq!(line, "{\"type\":\"result\"}\n");
    assert!(yielded <= stamp, "stamped before the read returned");
    assert!(
        stamp + (HELD - SLACK) <= taken,
        "stamped {:?} after the read, when taken",
        stamp - yielded
    );
}

/// A context whose turn is cancelled when the first text delta reaches the sink.
fn cancel_on_first_delta() -> TurnExecutionContext {
    let control = TurnControl::new();
    let trigger = control.clone();
    TurnExecutionContext::new(Arc::new(FnSink(move |e: TurnEvent| {
        if matches!(e, TurnEvent::TextDelta { .. }) {
            trigger.cancel();
        }
    })))
    .with_control(control)
}

fn text_delta(text: &str) -> Value {
    json!({"type": "stream_event", "event": {"type": "content_block_delta",
        "delta": {"type": "text_delta", "text": text}}})
}

fn cancelled_result() -> Value {
    json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "result": ""})
}

#[test]
fn stream_json_cancel_kills_an_unresponsive_peer_after_grace() {
    let (peer, killed) = mock(|m| {
        m.recv();
        // Ignore everything (including the interrupt) until stdin closes.
        m.wait_eof();
    });
    let control = TurnControl::new();
    let exec = TurnExecutionContext::default().with_control(control.clone());
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        control.cancel();
    });
    let wire = StreamJsonWire;
    let e = drive_session(peer, &wire, &[wire.user_frame("go")], &exec, limits()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(killed.load(Ordering::SeqCst));
}

#[test]
fn cancelled_before_dispatch_never_spawns() {
    let (_tmp, ctx) = context(json!({"binary": absolute_missing_binary()}));
    let control = TurnControl::new();
    control.cancel();
    let (sink, exec) = collecting();
    let exec = exec.with_control(control);
    let e = ClaudeDriver::new()
        .run_turn_streaming(&ctx, &TurnRequest::new("wf", "a", "m", "hi"), &exec)
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(matches!(
        sink.events().last(),
        Some(TurnEvent::TurnFailed(_))
    ));
}

#[test]
fn stream_json_steer_writes_follow_up_user_frames() {
    let (peer, _) = mock(|m| {
        assert_eq!(user_text(&m.recv()), "build it");
        assert_eq!(user_text(&m.recv()), "also add tests");
        m.emit(ok_result("built"));
        m.emit(
            json!({"type": "result", "subtype": "success", "is_error": false,
            "result": "tests added", "session_id": "s-1", "total_cost_usd": 0.75,
            "usage": {"input_tokens": 1, "output_tokens": 1}}),
        );
        m.wait_eof();
    });
    let (_, mut exec) = collecting();
    let steer = exec.steer_channel();
    steer.send("also add tests".into()).unwrap();
    let wire = StreamJsonWire;
    let out = drive_session(peer, &wire, &[wire.user_frame("build it")], &exec, limits()).unwrap();
    assert_eq!(out.output, "built\n\ntests added");
    assert_eq!(out.reported_cost_micros, Some(750_000));
    assert_eq!(out.usage.input_tokens, 11);
}

/// A turn whose later result fails still reports every result's tokens, as a running total:
/// the failed result's tokens are added to the earlier ones', so the hub records them all.
#[test]
fn stream_json_usage_is_a_running_total_through_a_failed_result() {
    let (peer, _) = mock(|m| {
        assert_eq!(user_text(&m.recv()), "build it");
        m.recv();
        m.emit(ok_result("built"));
        m.emit(
            json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
            "result": "", "usage": {"input_tokens": 3, "output_tokens": 1}}),
        );
        m.wait_eof();
    });
    let (sink, mut exec) = collecting();
    exec.steer_channel().send("also add tests".into()).unwrap();
    let wire = StreamJsonWire;
    drive_session(peer, &wire, &[wire.user_frame("build it")], &exec, limits()).unwrap_err();
    let totals: Vec<(u64, u64)> = sink
        .events()
        .iter()
        .filter_map(|e| match e {
            TurnEvent::UsageUpdated(u) => Some((u.input_tokens, u.output_tokens)),
            _ => None,
        })
        .collect();
    assert_eq!(totals, [(10, 5), (13, 6)]);
    let spent = exec.take_usage().unwrap();
    assert_eq!((spent.input_tokens, spent.output_tokens), (13, 6));
}

fn error_result(text: &str, errors: Value) -> Value {
    json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
        "result": text, "errors": errors})
}

fn run_with(lines: Vec<Value>, stderr: Option<&'static str>) -> Result<TurnOutcome, ProviderError> {
    let (mut peer, _) = mock(move |m| {
        m.recv();
        for l in lines {
            m.emit(l);
        }
    });
    if let Some(text) = stderr {
        peer.stderr = Some(std::thread::spawn(move || text.to_owned()));
    }
    let (_, exec) = collecting();
    let wire = StreamJsonWire;
    drive_session(peer, &wire, &[wire.user_frame("go")], &exec, limits())
}

#[test]
fn stream_json_error_normalization() {
    let quota = run_with(
        vec![error_result(
            "Claude AI weekly usage limit reached",
            json!([]),
        )],
        None,
    )
    .unwrap_err();
    assert_eq!(quota.kind, ErrorKind::QuotaExhausted);
    assert_eq!(quota.window_id.as_deref(), Some("weekly"));

    let auth = run_with(
        vec![error_result(
            "",
            json!(["Invalid API key · Please run /login"]),
        )],
        None,
    )
    .unwrap_err();
    assert_eq!(auth.kind, ErrorKind::AuthExpired);

    let overflow = run_with(vec![error_result("Prompt is too long", json!([]))], None).unwrap_err();
    assert_eq!(overflow.kind, ErrorKind::ContextOverflow);

    let limited = run_with(
        vec![error_result("API Error: 429 rate_limit_error", json!([]))],
        None,
    )
    .unwrap_err();
    assert_eq!(limited.kind, ErrorKind::RateLimited);

    let stderr_only = run_with(Vec::new(), Some("Error: overloaded, try again")).unwrap_err();
    assert_eq!(stderr_only.kind, ErrorKind::RateLimited);
    // Before the prompt went nothing ran, whatever the session says as it ends.
    for (held, uncertain) in [(true, false), (false, true)] {
        let (mut peer, _) = mock(|m| drop(m.recv()));
        peer.stderr = Some(std::thread::spawn(|| "something odd".to_owned()));
        let opening = Opening {
            first: vec![StreamJsonWire.user_frame("go")],
            held: held
                .then(|| StreamJsonWire.user_frame("held"))
                .into_iter()
                .collect(),
            answer_within: WAIT,
            ..Opening::default()
        };
        let (_, exec) = collecting();
        let e =
            drive_session_restricted(peer, &StreamJsonWire, &opening, &exec, limits(), None, None)
                .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unknown);
        assert_eq!(e.outcome_uncertain, uncertain, "held: {held}");
    }

    let silent = run_with(Vec::new(), None).unwrap_err();
    assert!(silent.outcome_uncertain);
}

#[test]
fn single_line_json_fallback_for_older_binaries() {
    // `--output-format json` without a `type` field (mock / older binary).
    let out = run_with(
        vec![
            json!({"is_error": false, "result": "legacy", "session_id": "s-9",
            "usage": {"input_tokens": 2, "output_tokens": 1}}),
        ],
        None,
    )
    .unwrap();
    assert_eq!(out.output, "legacy");
    assert_eq!(out.native_thread_id.as_deref(), Some("s-9"));
}

#[test]
fn bridge_protocol_round_trip() {
    let (peer, _) = mock(|m| {
        let start = m.recv();
        assert_eq!(start["type"], "start");
        m.emit(json!({"type": "ready", "protocol": BRIDGE_PROTOCOL_VERSION, "sdkVersion": "test"}));
        m.emit(
            json!({"type": "sdk_message", "message": {"type": "system", "subtype": "init",
            "session_id": "sdk-1", "claude_code_version": "99.0.0"}}),
        );
        m.emit(
            json!({"type": "sdk_message", "message": {"type": "stream_event", "event": {
            "type": "content_block_delta", "delta": {"type": "text_delta", "text": "hi"}}}}),
        );
        m.emit(
            json!({"type": "approval_request", "requestId": "a1", "toolName": "Bash",
            "input": {"command": "pwd"}, "toolUseId": "tu1", "suggestions": null}),
        );
        let a = m.recv();
        assert_eq!(
            a,
            json!({"type": "approval", "requestId": "a1", "behavior": "allow", "scope": "once"})
        );
        let steer = m.recv();
        assert_eq!(steer, json!({"type": "user", "text": "and more"}));
        m.emit(json!({"type": "sdk_message", "message": ok_result("hi")}));
        m.emit(json!({"type": "done"}));
        m.wait_eof();
    });
    let (sink, mut exec) = collecting();
    let steer = exec.steer_channel();
    let exec = exec.with_approvals(Arc::new(FnApprovals(move |_: &ApprovalRequest| {
        let _ = steer.send("and more".into());
        ApprovalDecision::AllowOnce
    })));
    let start = json!({"type": "start", "protocol": BRIDGE_PROTOCOL_VERSION, "prompt": "go"});
    let out = drive_session(peer, &BridgeWire, &[start], &exec, limits()).unwrap();
    assert_eq!(out.output, "hi");
    assert_eq!(sink.text(), "hi");
    assert!(sink.events().contains(&TurnEvent::SessionStarted {
        native_thread_id: "sdk-1".into()
    }));
}

#[test]
fn bridge_interrupt_deny_and_errors() {
    // Deny shape + interrupt frame.
    let wire = BridgeWire;
    let req = ApprovalRequest {
        request_id: "a2".into(),
        tool_name: "Write".into(),
        input: Value::Null,
        tool_use_id: None,
        suggestions: Some(json!([{"type": "addRules"}])),
        tool_set: None,
    };
    assert_eq!(
        wire.approval_frame(&req, &ApprovalDecision::deny("no")),
        json!({"type": "approval", "requestId": "a2", "behavior": "deny", "message": "no"})
    );
    // Claude's suggested rules are never sent back: Tamma's gate answers every request.
    assert!(
        wire.approval_frame(&req, &ApprovalDecision::AllowOnce)["updatedPermissions"].is_null()
    );
    assert_eq!(wire.interrupt_frame(1), json!({"type": "interrupt"}));

    let (peer, _) = mock(|m| {
        m.recv();
        m.emit(json!({"type": "error", "message": "Claude Code process exited: please log in"}));
        m.wait_eof();
    });
    let (_, exec) = collecting();
    let e = drive_session(
        peer,
        &BridgeWire,
        &[json!({"type": "start"})],
        &exec,
        limits(),
    )
    .unwrap_err();
    assert_eq!(e.kind, ErrorKind::AuthExpired);

    // An older bridge refuses a `start` field it does not know: the refusal says what to update.
    let (peer, _) = mock(|m| {
        m.recv();
        m.emit(json!({"type": "ready", "protocol": 2}));
        m.emit(json!({"type": "error", "message": "unknown field `ownSettingsOnly`"}));
        m.emit(json!({"type": "done"}));
        m.wait_eof();
    });
    let (_, exec) = collecting();
    let start = [json!({"type": "start", "ownSettingsOnly": true})];
    let e = drive_session(peer, &BridgeWire, &start, &exec, limits()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unsupported);
    assert!(
        e.message
            .contains("update and rebuild `@tamma/claude-sdk-bridge`"),
        "{e:?}"
    );

    // A future version, and a v1 bridge (which would accept a freeform `updatedInput`), are
    // both refused at the handshake, before any tool can be asked for (#478).
    // A real v1 bridge follows its `ready` with its own `error` and `done` once it reads the
    // v2 `start`; the handshake error is the one reported, and nothing after it is acted on.
    for proto in [99, 1] {
        let (peer, _) = mock(move |m| {
            m.recv();
            m.emit(json!({"type": "ready", "protocol": proto}));
            if proto == 1 {
                m.emit(json!({"type": "error", "message": "unsupported protocol version 2"}));
                m.emit(
                    json!({"type": "approval_request", "requestId": "a1", "toolName": "Bash",
                    "input": {"command": "ls"}, "toolUseId": null, "suggestions": null}),
                );
                m.emit(json!({"type": "done"}));
            }
            m.wait_eof();
        });
        let (sink, exec) = collecting();
        let e = drive_session(
            peer,
            &BridgeWire,
            &[json!({"type": "start"})],
            &exec,
            limits(),
        )
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unsupported, "protocol {proto}: {e:?}");
        assert!(
            !sink
                .events()
                .iter()
                .any(|e| matches!(e, TurnEvent::ApprovalRequested(_))),
            "protocol {proto}"
        );
    }
}

// --- launch preparation ------------------------------------------------------------------------

fn absolute_missing_binary() -> String {
    std::env::temp_dir()
        .join("tamma-no-such-claude-binary")
        .to_string_lossy()
        .into_owned()
}

fn context(config: Value) -> (tempfile::TempDir, DriverContext) {
    let tmp = tempfile::tempdir().unwrap();
    let layout = ProfileLayout::new(tmp.path().join("providers")).unwrap();
    let mut reg = Registry::default();
    let inst = reg
        .create(
            InstanceSpec {
                account_home: crate::registry::AccountHome::Isolated,
                instance_id: "claude-test".into(),
                driver: "claude".into(),
                config: Some(config),
                ..InstanceSpec::default()
            },
            1,
        )
        .unwrap()
        .clone();
    let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
    let ambient = vec![("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())];
    let env = LaunchEnv::build(&inst, &profile, &ambient, None);
    let ctx = DriverContext {
        instance: inst,
        env,
        profile_root: profile.root,
        cwd: None,
        mcp_servers: Vec::new(),
        agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
        sandbox_write_roots: Vec::new(),
        read_roots: Vec::new(),
        dial: None,
    };
    (tmp, ctx)
}

#[test]
fn stream_json_argv_resume_fork_and_mcp_injection() {
    let (_tmp, mut ctx) = context(json!({}));
    ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
    let mut req = TurnRequest::new(
        "wf",
        "a",
        "claude-opus-5-5",
        "--dangerously-skip-permissions",
    );
    req.native_thread_id = Some("s-1".into());
    req.fork_session = true;
    let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert_eq!(launch.program, "claude");
    for flag in [
        "-p",
        "--input-format=stream-json",
        "--output-format=stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompt-tool=stdio",
        "--model=claude-opus-5-5",
        "--resume=s-1",
        "--fork-session",
    ] {
        assert!(
            launch.args.iter().any(|a| a == flag),
            "{flag} in {:?}",
            launch.args
        );
    }
    assert!(
        !launch.args.iter().any(|a| a.contains("dangerously")),
        "the prompt never reaches argv"
    );
    assert_eq!(
        user_text(&launch.opening.held[0]),
        "--dangerously-skip-permissions"
    );
    let mcp_arg = launch
        .args
        .iter()
        .find_map(|a| a.strip_prefix("--mcp-config="))
        .expect("mcp config flag")
        .to_owned();
    let mcp_path = PathBuf::from(&mcp_arg);
    assert!(
        mcp_path.starts_with(&ctx.profile_root),
        "inside the private profile"
    );
    let doc: Value = serde_json::from_slice(&std::fs::read(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc["mcpServers"]["tamma"]["args"][0], "mcp");
    drop(launch);
    assert!(!mcp_path.exists(), "removed with the session");

    let mut no_resume = TurnRequest::new("wf", "a", "m", "x");
    let driver = ClaudeDriver::new().with_limits(SessionLimits::default());
    let sink = Arc::new(CollectingSink::new());
    let failure = driver
        .fork_session(&ctx, &no_resume, &TurnExecutionContext::new(sink.clone()))
        .unwrap_err();
    assert!(failure.message.contains("native session"));
    assert!(matches!(
        sink.events().last(),
        Some(TurnEvent::TurnFailed(_))
    ));
    no_resume.fork_session = true;
    assert!(ClaudeDriver::new().prepare(&ctx, &no_resume).is_err());
    assert!(ClaudeDriver::new()
        .prepare(&ctx, &TurnRequest::new("wf", "a", "--yolo", "x"))
        .is_err());
    let mut bad_thread = TurnRequest::new("wf", "a", "m", "x");
    bad_thread.native_thread_id = Some("--continue".into());
    assert!(ClaudeDriver::new().prepare(&ctx, &bad_thread).is_err());
}

#[test]
fn a_stage_turn_loads_only_tammas_mcp_servers_not_the_persons() {
    let (_tmp, mut ctx) = context(json!({}));
    ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
    let mut req = TurnRequest::new("wf", "a", "claude-opus-5-5", "review");
    req.own_mcp_only = true;
    let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert!(
        launch.args.iter().any(|a| a == "--strict-mcp-config"),
        "{:?}",
        launch.args
    );
    assert!(launch.args.iter().any(|a| a.starts_with("--mcp-config=")));

    let chat = TurnRequest::new("wf", "a", "claude-opus-5-5", "hello");
    let launch = ClaudeDriver::new().prepare(&ctx, &chat).unwrap();
    assert!(
        !launch.args.iter().any(|a| a == "--strict-mcp-config"),
        "the person's chat keeps their own MCP servers: {:?}",
        launch.args
    );
}

#[test]
fn an_orchestrator_turn_disallows_claude_native_agents() {
    let (_tmp, ctx) = context(json!({}));
    let mut req = TurnRequest::new("wf", "a", "claude-opus-5-5", "hello");
    req.no_native_agents = true;
    let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    let idx = launch
        .args
        .iter()
        .position(|a| a == "--disallowedTools")
        .expect("expected --disallowedTools in claude CLI args");
    assert_eq!(
        launch.args.get(idx + 1).map(String::as_str),
        Some("Task,Agent")
    );

    let normal = TurnRequest::new("wf", "a", "claude-opus-5-5", "hello");
    let launch = ClaudeDriver::new().prepare(&ctx, &normal).unwrap();
    assert!(
        !launch.args.iter().any(|a| a == "--disallowedTools"),
        "non-orchestrator turns should not pass --disallowedTools: {:?}",
        launch.args
    );
}

#[test]
fn non_web_restricted_turn_disallows_builtin_web_tools_and_checks_init_inventory() {
    let (_tmp, ctx) = context(json!({}));

    // Non-web restricted turn passes --disallowedTools WebSearch,WebFetch.
    let mut non_web = TurnRequest::new("wf", "a", "claude-opus-5-5", "hello");
    non_web.allowed_tools = Some(vec!["read".into(), "grep".into()]);
    let launch = ClaudeDriver::new().prepare(&ctx, &non_web).unwrap();
    let idx = launch
        .args
        .iter()
        .position(|a| a == "--disallowedTools")
        .expect("expected --disallowedTools on non-web restricted turn");
    assert_eq!(
        launch.args.get(idx + 1).map(String::as_str),
        Some("WebSearch,WebFetch")
    );

    // Combined with no_native_agents merges into one --disallowedTools value.
    let mut combined = non_web.clone();
    combined.no_native_agents = true;
    let launch = ClaudeDriver::new().prepare(&ctx, &combined).unwrap();
    let idx = launch
        .args
        .iter()
        .position(|a| a == "--disallowedTools")
        .expect("expected merged --disallowedTools");
    assert_eq!(
        launch.args.get(idx + 1).map(String::as_str),
        Some("Task,Agent,WebSearch,WebFetch")
    );

    // Step that explicitly allows web_search does not disallow built-in web tools.
    let mut with_web = TurnRequest::new("wf", "a", "claude-opus-5-5", "hello");
    with_web.allowed_tools = Some(vec!["read".into(), "web_search".into()]);
    let launch = ClaudeDriver::new().prepare(&ctx, &with_web).unwrap();
    assert!(
        !launch.args.iter().any(|a| a == "--disallowedTools"),
        "web-enabled step should not disallow WebSearch/WebFetch: {:?}",
        launch.args
    );

    // Recorded system/init tool list: clean list reports zero built-in web tools; leaked list is caught.
    let clean_init = claude_inventory(&json!({
        "type": "system",
        "subtype": "init",
        "tools": ["Bash", "Edit", "Read", "Write"],
        "mcp_servers": []
    }));
    assert!(clean_init.builtin_web_tools().is_empty());

    let leaked_init = claude_inventory(&json!({
        "type": "system",
        "subtype": "init",
        "tools": ["Bash", "Read", "WebSearch", "WebFetch"],
        "mcp_servers": []
    }));
    assert_eq!(
        leaked_init.builtin_web_tools(),
        vec!["WebSearch", "WebFetch"]
    );

    // End-to-end session start gate: when `require_builtin_web_disabled == false` (existing flows),
    // a leaked web tool in `system/init` logs a warning and completes; when `true`, the peer is
    // killed immediately and `ErrorKind::Unsupported` is returned.
    let non_web_tools = vec!["read".to_owned(), "grep".to_owned()];
    let run_with_gate = |strict: bool| {
        let (peer, killed) = mock(|m| {
            let _ = m.recv();
            m.emit(json!({
                "type": "system",
                "subtype": "init",
                "session_id": "s-web-gate",
                "tools": ["Read", "WebSearch"],
                "mcp_servers": []
            }));
            m.emit(json!({
                "type": "result",
                "subtype": "success",
                "session_id": "s-web-gate",
                "result": "ok",
                "is_error": false
            }));
        });
        let opening = Opening {
            first: vec![StreamJsonWire.user_frame("hi")],
            ..Opening::default()
        };
        let (_, exec) = collecting();
        let res = drive_session_restricted_with_web_gate(
            peer,
            &StreamJsonWire,
            &opening,
            &exec,
            limits(),
            Some(&non_web_tools),
            None,
            strict,
        );
        (res, killed.load(Ordering::SeqCst))
    };

    let (non_strict_res, non_strict_killed) = run_with_gate(false);
    assert!(
        non_strict_res.is_ok(),
        "existing flows must not fail on leaked init web tool: {non_strict_res:?}"
    );
    assert!(!non_strict_killed);

    let (strict_res, strict_killed) = run_with_gate(true);
    let err = strict_res.expect_err("strict non-web step must fail closed on leaked init web tool");
    assert_eq!(err.kind, ErrorKind::Unsupported);
    assert!(strict_killed, "strict non-web step must terminate peer");
}

#[test]
fn agent_sdk_launch_uses_node_bridge_and_start_frame() {
    let bridge = std::env::temp_dir().join("bridge.mjs");
    let (_tmp, mut ctx) = context(json!({
        "transport": "agent_sdk",
        "bridge_command": bridge.to_string_lossy(),
        "binary": absolute_missing_binary(),
    }));
    ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
    let mut req = TurnRequest::new("wf", "a", "claude-opus-5-5", "hello");
    req.native_thread_id = Some("s-2".into());
    req.fork_session = true;
    let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert_eq!(launch.program, "node");
    assert_eq!(launch.args, vec![bridge.to_string_lossy().into_owned()]);
    let start = &launch.opening.first[0];
    assert_eq!(start["type"], "start");
    assert_eq!(start["protocol"], BRIDGE_PROTOCOL_VERSION);
    assert_eq!(start["prompt"], "hello");
    assert_eq!(start["resume"], "s-2");
    assert_eq!(start["forkSession"], true);
    assert_eq!(start["mcpServers"]["tamma"]["command"], "tamma");
    assert_eq!(start["claudeBinary"], absolute_missing_binary());
    assert!(launch.mcp_file.is_none());

    let (_tmp, ctx) = context(json!({"transport": "agent_sdk"}));
    assert_eq!(
        ClaudeDriver::new()
            .prepare(&ctx, &TurnRequest::new("wf", "a", "m", "x"))
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );
    let (_tmp, ctx) = context(json!({"transport": "carrier_pigeon"}));
    assert!(ClaudeDriver::new()
        .prepare(&ctx, &TurnRequest::new("wf", "a", "m", "x"))
        .is_err());
    assert!(!ClaudeDriver::new().capabilities(&ctx).structured_turns);
}

#[test]
fn missing_binary_is_unavailable_and_legacy_drivers_get_streaming_for_free() {
    let (_tmp, ctx) = context(json!({"binary": absolute_missing_binary()}));
    let caps = ClaudeDriver::new().capabilities(&ctx);
    assert!(caps.streaming && caps.native_fork && caps.cancellation);
    let e = ClaudeDriver::new()
        .run_turn(&ctx, &TurnRequest::new("wf", "a", "m", "hi"))
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unavailable);
    // Rollback is not offered natively.
    assert_eq!(
        ClaudeDriver::new()
            .rollback_session(&ctx, "s-1", 1)
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );
}

/// Real spawn through the isolated launch env with a `/bin/sh` mock `claude`.
#[cfg(unix)]
#[test]
fn real_spawn_smoke_with_isolated_env_and_mcp_config() {
    let scripts = tempfile::tempdir().unwrap();
    let record = scripts.path().join("argv.txt");
    let script = scripts.path().join("claude");
    let body = format!(
        r#"#!/bin/sh
printf '%s\n' "$@" > '{rec}'
printf 'CFG=%s\n' "$CLAUDE_CONFIG_DIR" >> '{rec}'
for a in "$@"; do case "$a" in --mcp-config=*) cat "${{a#--mcp-config=}}" >> '{rec}';; esac; done
IFS= read -r version; IFS= read -r settings
echo '{version}'
echo '{settings}'
IFS= read -r first
printf '%s\n' "$first" >> '{rec}'
echo '{{"type":"system","subtype":"init","session_id":"s-0"}}'
echo '{{"type":"stream_event","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"pong"}}}}}}'
echo '{{"type":"result","subtype":"success","is_error":false,"result":"pong","session_id":"s-0","total_cost_usd":0.75,"usage":{{"input_tokens":1,"output_tokens":1}}}}'
cat > /dev/null
"#,
        rec = record.display(),
        version = control_answer(VERSION_ANSWER, json!({"version": "99.0.0"})),
        settings = control_answer(SETTINGS_ANSWER, settings_answer(|_| {})),
    );
    tamma_core::spawn_retry::write_executable(&script, body).unwrap();

    let (_tmp, mut ctx) = context(json!({"binary": script.to_string_lossy()}));
    ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
    let mut req = TurnRequest::new("wf", "a", "claude-opus-5-5", "ping");
    req.native_thread_id = Some("s-0".into());
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = events.clone();
    let exec = TurnExecutionContext::new(Arc::new(FnSink(move |e: TurnEvent| {
        if let Ok(mut g) = seen.lock() {
            g.push(e);
        }
    })));
    let out = ClaudeDriver::new()
        .run_turn_streaming(&ctx, &req, &exec)
        .unwrap();
    assert_eq!(out.output, "pong");
    assert_eq!(out.native_thread_id.as_deref(), Some("s-0"));
    assert_eq!(out.reported_cost_micros, Some(750_000));
    let rec = std::fs::read_to_string(&record).unwrap();
    assert!(rec.contains("--resume=s-0"), "{rec}");
    assert!(rec.contains("--permission-prompt-tool=stdio"));
    assert!(
        rec.contains("\"tamma\""),
        "mcp config was readable during the session"
    );
    let cfg = ctx.env.get("CLAUDE_CONFIG_DIR").unwrap();
    assert!(
        rec.contains(&format!("CFG={cfg}")),
        "isolated CLAUDE_CONFIG_DIR"
    );
    assert!(rec.contains("\"text\":\"ping\""), "prompt arrives on stdin");
    let mcp_left = std::fs::read_dir(ctx.profile_root.join("run"))
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(mcp_left, 0, "per-session MCP config is cleaned up");
    let events = events.lock().unwrap();
    let n = events
        .iter()
        .filter(|e| matches!(e, TurnEvent::TextDelta { .. }))
        .count();
    assert_eq!(n, 1);
    assert!(matches!(
        events.last(),
        Some(TurnEvent::TurnCompleted(TurnOutcome {
            reported_cost_micros: None,
            ..
        }))
    ));
}

#[test]
fn oversized_frames_are_skipped_without_buffering() {
    let mut data = vec![b'x'; 100_000];
    data.extend_from_slice(b"\n{\"ok\":1}\n");
    let mut r = BufReader::with_capacity(64, &data[..]);
    assert!(skip_line(&mut r));
    let mut rest = String::new();
    r.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "{\"ok\":1}\n");
    let mut eof = BufReader::new(&b"no newline"[..]);
    assert!(!skip_line(&mut eof));
}

// --- turn restrictions (Wave 14D) ---------------------------------------------------------------

fn restricted(tools: Option<&[&str]>, max_turns: Option<u16>) -> TurnRequest {
    let mut req = TurnRequest::new("wf", "a", "claude-opus-5-5", "go");
    req.allowed_tools = tools.map(|t| t.iter().map(|s| (*s).to_owned()).collect());
    req.max_turns = max_turns;
    req
}

#[test]
fn stream_json_argv_carries_exact_tool_and_turn_restrictions() {
    let (_tmp, mut ctx) = context(json!({}));
    ctx.cwd = Some(_tmp.path().to_path_buf());
    ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
    let caps = ClaudeDriver::new().capabilities(&ctx);
    assert!(caps.enforces_tool_allowlist && caps.enforces_max_turns);
    assert!(caps.satisfies(Some(&["Read".to_owned()])));

    let launch = ClaudeDriver::new()
        .prepare(&ctx, &restricted(Some(&["Read", "Grep"]), Some(3)))
        .unwrap();
    let args = &launch.args;
    assert!(args.iter().any(|a| a == "--max-turns=3"), "{args:?}");
    let tools = args.iter().position(|a| a == "--tools").expect("--tools");
    assert_eq!(args[tools + 1], "Read,Grep");
    assert!(
        !args.iter().any(|a| a == "--allowedTools"),
        "a read asks too: {args:?}"
    );
    assert!(args.iter().any(|a| a == "--strict-mcp-config"));
    assert!(args.iter().any(|a| a == "--setting-sources=user"));
    assert!(args.iter().any(|a| a == "--permission-mode=default"));
    assert!(args.iter().any(|a| a.starts_with("--mcp-config=")));
    // Still answered over stdio, so anything outside the allowlist reaches the session gate.
    assert!(args.iter().any(|a| a == "--permission-prompt-tool=stdio"));

    let mutating = ClaudeDriver::new()
        .prepare(&ctx, &restricted(Some(&["Edit", "Bash"]), Some(2)))
        .unwrap();
    assert!(!mutating.args.iter().any(|arg| arg == "--allowedTools"));
    assert!(mutating.args.iter().any(|arg| arg == "--setting-sources="));

    // `Some([])` = no tools at all: an explicit empty `--tools` value, nothing pre-approved.
    let none = ClaudeDriver::new()
        .prepare(&ctx, &restricted(Some(&[]), Some(1)))
        .unwrap();
    let tools = none.args.iter().position(|a| a == "--tools").unwrap();
    assert_eq!(none.args[tools + 1], "");
    assert!(!none.args.iter().any(|a| a == "--allowedTools"));
    assert!(none.args.iter().any(|a| a == "--max-turns=1"));

    // Unrestricted turns are unchanged.
    let free = ClaudeDriver::new()
        .prepare(&ctx, &restricted(None, None))
        .unwrap();
    assert!(!free.args.iter().any(|a| a.starts_with("--max-turns")
        || a.starts_with("--setting-sources")
        || a == "--tools"
        || a == "--allowedTools"));

    // Malformed restrictions never reach argv.
    for bad in [
        restricted(Some(&["Bash(rm -rf /)"]), Some(2)),
        restricted(Some(&["--yolo x"]), None),
        restricted(Some(&[""]), None),
        restricted(None, Some(0)),
    ] {
        assert_eq!(
            ClaudeDriver::new().prepare(&ctx, &bad).unwrap_err().kind,
            ErrorKind::Unsupported
        );
    }
}

/// A turn in a private folder ([`TurnRequest::private_folder`]) loads none of the person's
/// settings or MCP servers and approves nothing ahead, with or without a tool list, on an
/// isolated and on a shared account.
#[test]
fn a_private_folder_turn_loads_only_tammas_settings() {
    for home in [
        crate::registry::AccountHome::Isolated,
        crate::registry::AccountHome::System,
        crate::registry::AccountHome::Custom("/home/dev/.claude-work".into()),
    ] {
        let (tmp, mut ctx) = context(json!({}));
        ctx.cwd = Some(tmp.path().to_path_buf());
        ctx.instance.account_home = home.clone();
        for tools in [None, Some(&["Read", "Grep"][..])] {
            let mut req = restricted(tools, None);
            req.private_folder = true;
            let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
            for flag in [
                "--setting-sources=",
                "--strict-mcp-config",
                "--permission-mode=default",
                "--no-session-persistence",
            ] {
                assert_eq!(
                    launch.args.iter().filter(|a| *a == flag).count(),
                    1,
                    "{flag} once, {home:?}, {tools:?}"
                );
            }
            assert!(!launch.args.iter().any(|a| a == "--allowedTools"));
        }
    }
}

#[test]
fn an_existing_sign_in_never_loads_the_persons_settings_on_restricted_turns() {
    for (home, sources) in [
        (crate::registry::AccountHome::System, "--setting-sources="),
        (
            crate::registry::AccountHome::Custom("/home/dev/.claude-work".into()),
            "--setting-sources=",
        ),
        (
            crate::registry::AccountHome::Isolated,
            "--setting-sources=user",
        ),
    ] {
        let (tmp, mut ctx) = context(json!({}));
        ctx.cwd = Some(tmp.path().to_path_buf());
        ctx.instance.account_home = home.clone();
        let launch = ClaudeDriver::new()
            .prepare(&ctx, &restricted(Some(&["Read"]), Some(2)))
            .unwrap();
        let found: Vec<_> = launch
            .args
            .iter()
            .filter(|a| a.starts_with("--setting-sources"))
            .collect();
        assert_eq!(found, vec![sources], "{home:?}");
    }
}

#[test]
fn the_persons_own_folder_never_runs_their_hooks_or_skips_approval() {
    let settings_of = |args: &[String]| -> Vec<Value> {
        args.iter()
            .enumerate()
            .filter(|(_, a)| *a == "--settings")
            .map(|(i, _)| serde_json::from_str(&args[i + 1]).unwrap())
            .collect()
    };
    let modes = |args: &[String]| {
        args.iter()
            .filter(|a| a.starts_with("--permission-mode"))
            .count()
    };
    for home in [
        crate::registry::AccountHome::System,
        crate::registry::AccountHome::Custom("/home/dev/.claude-work".into()),
    ] {
        let (tmp, mut ctx) = context(json!({}));
        ctx.instance.account_home = home.clone();
        // An unrestricted turn: hooks off, Tamma's approval kept, projects permission gate present.
        let mut req = TurnRequest::new("wf", "a", "claude-opus-5-5", "hi");
        let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
        let s = settings_of(&launch.args);
        assert_eq!(s.len(), 1, "{home:?}");
        assert_eq!(s[0]["disableAllHooks"], json!(true), "{home:?}");
        assert!(s[0].get("fastMode").is_none(), "{home:?}");
        assert!(s[0]["permissions"].is_object(), "{home:?}");
        assert!(
            launch.args.iter().any(|a| a == "--permission-mode=default"),
            "{home:?}"
        );
        assert_eq!(modes(&launch.args), 1);
        // Fast mode joins the same settings, still one `--settings`.
        req.options = Some(TurnOptions {
            reasoning_effort: None,
            fast_mode: Some(true),
        });
        let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
        let s = settings_of(&launch.args);
        assert_eq!(s.len(), 1, "{home:?}");
        assert_eq!(s[0]["disableAllHooks"], json!(true), "{home:?}");
        assert_eq!(s[0]["fastMode"], json!(true), "{home:?}");
        assert!(s[0]["permissions"].is_object(), "{home:?}");
        // A restricted turn: the same, and the permission mode said once.
        ctx.cwd = Some(tmp.path().to_path_buf());
        let launch = ClaudeDriver::new()
            .prepare(&ctx, &restricted(Some(&["Read"]), Some(2)))
            .unwrap();
        let s = settings_of(&launch.args);
        assert_eq!(s.len(), 1, "{home:?}");
        assert_eq!(s[0]["disableAllHooks"], json!(true), "{home:?}");
        assert!(s[0].get("fastMode").is_none(), "{home:?}");
        assert!(s[0]["permissions"].is_object(), "{home:?}");
        assert_eq!(modes(&launch.args), 1);
    }
    // A separate sign-in too: the project's hooks and modes load there as well.
    let (_tmp, ctx) = context(json!({}));
    let req = TurnRequest::new("wf", "a", "claude-opus-5-5", "hi");
    let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    let s = settings_of(&launch.args);
    assert_eq!(s.len(), 1);
    assert_eq!(s[0]["disableAllHooks"], json!(true));
    assert!(s[0].get("fastMode").is_none());
    assert_eq!(modes(&launch.args), 1);
}

#[test]
fn restricted_turn_without_cwd_never_preapproves_tools() {
    let (_tmp, mut ctx) = context(json!({}));
    assert!(ctx.cwd.is_none());
    let launch = ClaudeDriver::new()
        .prepare(&ctx, &restricted(Some(&["Read", "Grep", "Glob"]), Some(3)))
        .unwrap();
    assert!(
        !launch.args.iter().any(|a| a == "--allowedTools"),
        "must never pre-approve tools when cwd is None (profile_root fallback): {:?}",
        launch.args
    );
    assert!(
        launch.args.iter().any(|a| a == "--setting-sources="),
        "must not load user permission rules when cwd is None: {:?}",
        launch.args
    );

    let bridge = std::env::temp_dir().join("bridge.mjs");
    let (_tmp2, sdk_ctx) = context(json!({
        "transport": "agent_sdk",
        "bridge_command": bridge.to_string_lossy(),
    }));
    assert!(sdk_ctx.cwd.is_none());
    let sdk_launch = ClaudeDriver::new()
        .prepare(&sdk_ctx, &restricted(Some(&["Read", "Grep"]), Some(3)))
        .unwrap();
    assert_eq!(
        sdk_launch.opening.first[0]["requireToolApproval"],
        json!(true),
        "agent_sdk must require tool approval when cwd is None: {}",
        sdk_launch.opening.first[0]
    );

    // Nor in a project folder: the list says nothing about where a file is.
    ctx.cwd = Some(_tmp.path().to_path_buf());
    let in_project = ClaudeDriver::new()
        .prepare(&ctx, &restricted(Some(&["Read", "Grep"]), Some(3)))
        .unwrap();
    assert!(!in_project.args.iter().any(|a| a == "--allowedTools"));
}

#[test]
fn agent_sdk_start_frame_carries_restrictions_only_when_restricted() {
    let bridge = std::env::temp_dir().join("bridge.mjs");
    let (_tmp, ctx) = context(json!({
        "transport": "agent_sdk",
        "bridge_command": bridge.to_string_lossy(),
    }));
    let launch = ClaudeDriver::new()
        .prepare(&ctx, &restricted(Some(&["Read"]), Some(3)))
        .unwrap();
    let start = &launch.opening.first[0];
    assert_eq!(start["allowedTools"], json!(["Read"]));
    let mutating = ClaudeDriver::new()
        .prepare(&ctx, &restricted(Some(&["Edit", "Bash"]), Some(2)))
        .unwrap();
    assert_eq!(mutating.opening.first[0]["requireToolApproval"], true);
    assert_eq!(start["maxTurns"], 3);
    let empty = ClaudeDriver::new()
        .prepare(&ctx, &restricted(Some(&[]), None))
        .unwrap();
    assert_eq!(empty.opening.first[0]["allowedTools"], json!([]));
    assert!(empty.opening.first[0].get("maxTurns").is_none());
    let free = ClaudeDriver::new()
        .prepare(&ctx, &restricted(None, None))
        .unwrap();
    assert!(free.opening.first[0].get("allowedTools").is_none());
    assert!(free.opening.first[0].get("maxTurns").is_none());
    assert!(free.opening.first[0].get("ownSettingsOnly").is_none());
    let mut private = restricted(None, None);
    private.private_folder = true;
    let private = ClaudeDriver::new().prepare(&ctx, &private).unwrap();
    assert_eq!(private.opening.first[0]["ownSettingsOnly"], true);
    assert!(private.opening.first[0].get("allowedTools").is_none());
}

/// Benchmark run v0.1.48 Tabby (wf-01a24dc3-f97f-74da-8a2e-f0aee46f0544), item 7 (a):
/// At 00:14:17 (seq 1853/1854, `implement/write-tests`), Claude CLI executed a `Read` on
/// `~/.claude_msd/projects/.../tool-results/...` without sending `can_use_tool` to Tamma's
/// approval gate. `LiveTurn::act_tool_started` classified it as `fs.read.outside` level 101, yet
/// it completed with `status: "ok"` in 21 ms and zero `DECISION.AUDIT.MADE` events because
/// `ClaudeDriver::prepare` launches unrestricted turns with no `--settings` permission rule
/// gating `Read` of `~/.claude*/projects` (Claude Code's own default mode auto-allows `Read`).
#[test]
fn tabby_unrestricted_claude_launch_does_not_leave_claude_projects_reads_ungated() {
    let (_tmp, mut ctx) = context(json!({}));
    ctx.cwd = Some(_tmp.path().to_path_buf());
    let launch = ClaudeDriver::new()
        .prepare(&ctx, &restricted(None, None))
        .unwrap();
    let settings_val = launch
        .args
        .iter()
        .position(|a| a == "--settings")
        .and_then(|i| launch.args.get(i + 1))
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    let has_projects_permission_rule = settings_val.as_ref().is_some_and(|s| {
        let perms = &s["permissions"];
        ["deny", "ask"].iter().any(|k| {
            perms[k].as_array().is_some_and(|arr| {
                arr.iter().any(|entry| {
                    entry
                        .as_str()
                        .is_some_and(|pat| pat.contains("Read(") && pat.contains(".claude"))
                })
            })
        })
    });
    assert!(
        has_projects_permission_rule,
        "unrestricted Claude CLI launches must gate/deny `Read` under `~/.claude*/projects` in `--settings` permissions so level-101 reads cannot run through without asking Tamma; args={:?}",
        launch.args
    );
}

#[test]
fn claude_settings_gate_projects_reads_deny_writes_and_merge_with_turn_options() {
    let (_tmp, mut ctx) = context(json!({}));
    ctx.cwd = Some(_tmp.path().to_path_buf());
    ctx.instance.account_home =
        crate::registry::AccountHome::Custom("/synthetic/claude_msd".into());

    let mut req = TurnRequest::new("wf", "a", "claude-opus-5-5", "hi");
    req.options = Some(TurnOptions {
        reasoning_effort: Some("high".into()),
        fast_mode: Some(true),
    });
    let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    let settings_indices: Vec<usize> = launch
        .args
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "--settings")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        settings_indices.len(),
        1,
        "must emit a single merged --settings flag: {:?}",
        launch.args
    );
    let settings: Value = serde_json::from_str(&launch.args[settings_indices[0] + 1]).unwrap();
    assert_eq!(settings["fastMode"], json!(true));
    assert_eq!(settings["disableAllHooks"], json!(true));

    let ask: Vec<&str> = settings["permissions"]["ask"]
        .as_array()
        .expect("permissions.ask array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let deny: Vec<&str> = settings["permissions"]["deny"]
        .as_array()
        .expect("permissions.deny array")
        .iter()
        .filter_map(Value::as_str)
        .collect();

    // `Read(...)` covers Read/Grep/Glob in Claude Code and is forced to `ask` (calling
    // `can_use_tool`) so Tamma's gate allows ONLY own-session `tool-results/` while refusing
    // everything else; it must NOT be broadly denied or own-session `tool-results/` would break.
    assert!(ask.contains(&"Read(~/.claude*/projects/**)"), "ask={ask:?}");
    assert!(
        !deny.contains(&"Read(~/.claude*/projects/**)"),
        "broad Read deny would block own-session tool-results before can_use_tool: deny={deny:?}"
    );
    // `Edit(...)` (covers Edit/Write/NotebookEdit), `.jsonl` transcripts, and `memory/` are
    // hard-denied directly. Dead Write/Grep/Glob path rules are not emitted.
    assert!(
        deny.contains(&"Edit(~/.claude*/projects/**)"),
        "deny={deny:?}"
    );
    assert!(
        deny.contains(&"Read(~/.claude*/projects/**/*.jsonl)"),
        "deny={deny:?}"
    );
    assert!(
        deny.contains(&"Read(~/.claude*/projects/**/memory/**)"),
        "deny={deny:?}"
    );
    assert!(
        ask.iter()
            .chain(deny.iter())
            .filter(|r| **r != "*")
            .all(|r| r.starts_with("Read(") || r.starts_with("Edit(")),
        "among path rules only Read(...) and Edit(...) rules are honored by Claude Code: ask={ask:?} deny={deny:?}"
    );

    // The active absolute `CLAUDE_CONFIG_DIR` (even when outside `~/.claude*`) is gated too.
    let cfg_dir = ctx
        .env
        .get("CLAUDE_CONFIG_DIR")
        .expect("isolated test context sets CLAUDE_CONFIG_DIR");
    let expected_prefix =
        super::claude_abs_projects_prefix(cfg_dir).expect("test CLAUDE_CONFIG_DIR is absolute");
    assert!(
        ask.contains(&format!("Read({expected_prefix}/**)").as_str()),
        "ask={ask:?} expected={expected_prefix}"
    );
    assert!(
        deny.contains(&format!("Edit({expected_prefix}/**)").as_str()),
        "deny={deny:?} expected={expected_prefix}"
    );

    // `claude_abs_projects_prefix` accepts Unix and Windows absolute paths and rejects relative,
    // drive-relative, UNC, or rule-breaking paths.
    assert_eq!(
        super::claude_abs_projects_prefix("/home/dev/.claude-work").as_deref(),
        Some("//home/dev/.claude-work/projects")
    );
    assert_eq!(
        super::claude_abs_projects_prefix(r"C:\work\dev\.claude-work\").as_deref(),
        Some("//c/work/dev/.claude-work/projects")
    );
    assert_eq!(super::claude_abs_projects_prefix("relative/claude"), None);
    assert_eq!(super::claude_abs_projects_prefix("C:relative"), None);
    assert_eq!(super::claude_abs_projects_prefix(r"\\server\share"), None);
    assert_eq!(super::claude_abs_projects_prefix("/bad)path"), None);

    // Restricted turns with `--allowedTools Read` still carry `--settings` permissions so
    // `ask`/`deny` override `--allowedTools` for `~/.claude*/projects/**`.
    let restricted_launch = ClaudeDriver::new()
        .prepare(&ctx, &restricted(Some(&["Read", "Grep"]), Some(2)))
        .unwrap();
    let restricted_settings: Value = restricted_launch
        .args
        .iter()
        .position(|a| a == "--settings")
        .and_then(|i| restricted_launch.args.get(i + 1))
        .map(|raw| serde_json::from_str(raw).unwrap())
        .expect("restricted launch carries --settings");
    let r_ask: Vec<&str> = restricted_settings["permissions"]["ask"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(r_ask.contains(&"Read(~/.claude*/projects/**)"));
}

#[test]
fn session_gate_denies_tools_outside_the_allowlist_without_asking() {
    let (peer, _) = mock(|m| {
        m.recv();
        m.emit(can_use_tool("r1", "Bash"));
        let a = m.recv();
        assert_eq!(a["response"]["response"]["behavior"], "deny");
        let msg = a["response"]["response"]["message"]
            .as_str()
            .expect("denial carries reason");
        assert!(
            msg.contains("Bash") && msg.contains("not in this step's allowed tools"),
            "unexpected denial reason: {msg}"
        );
        m.emit(can_use_tool("r2", "Read"));
        let b = m.recv();
        assert_eq!(b["response"]["response"]["behavior"], "allow");
        m.emit(ok_result("done"));
        m.wait_eof();
    });
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let (_sink, exec) = collecting();
    let exec = exec.with_approvals(Arc::new(FnApprovals(move |_: &ApprovalRequest| {
        counter.fetch_add(1, Ordering::SeqCst);
        ApprovalDecision::AllowOnce
    })));
    let wire = StreamJsonWire;
    let allow = vec!["Read".to_owned()];
    drive_unchecked(
        peer,
        &wire,
        &[wire.user_frame("go")],
        &exec,
        limits(),
        Some(&allow),
        None,
    )
    .unwrap();
    assert_eq!(
        asked.load(Ordering::SeqCst),
        1,
        "only the allowlisted tool reaches the operator"
    );
}

/// A held decider that records every call routed to it and allows them.
#[derive(Default)]
struct RecordingHeldDecider {
    plain: AtomicUsize,
    held: std::sync::Mutex<Vec<String>>,
}

impl crate::driver::ApprovalHandler for RecordingHeldDecider {
    fn decide(&self, _req: &ApprovalRequest) -> ApprovalDecision {
        self.plain.fetch_add(1, Ordering::SeqCst);
        ApprovalDecision::AllowOnce
    }

    fn decide_outside_allowlist(
        &self,
        _req: &ApprovalRequest,
        violation: &crate::tool_allowlist::AllowlistViolation,
        _gate: &crate::driver::ApprovalGate,
    ) -> (ApprovalDecision, bool) {
        self.held.lock().unwrap().push(violation.tool_name.clone());
        (ApprovalDecision::AllowOnce, true)
    }
}

/// A Claude call outside the step's allowlist is routed to the held decider (the Orchestrator's
/// rules) and its answer is what Claude gets; an allowlisted call takes the plain path. `Edit`
/// in the allowlist does not let `Write` through: `Write` is held.
#[test]
fn session_gate_routes_calls_outside_the_allowlist_to_the_held_decider() {
    let (peer, _) = mock(|m| {
        m.recv();
        for (id, tool) in [("r1", "Bash"), ("r2", "Write"), ("r3", "Edit")] {
            m.emit(can_use_tool(id, tool));
            let a = m.recv();
            assert_eq!(
                a["response"]["response"]["behavior"], "allow",
                "{tool}: {a}"
            );
        }
        m.emit(ok_result("done"));
        m.wait_eof();
    });
    let decider = Arc::new(RecordingHeldDecider::default());
    let (_sink, exec) = collecting();
    let exec = exec.with_approvals(decider.clone());
    let wire = StreamJsonWire;
    let allow = vec!["Read".to_owned(), "Edit".to_owned()];
    drive_unchecked(
        peer,
        &wire,
        &[wire.user_frame("go")],
        &exec,
        limits(),
        Some(&allow),
        None,
    )
    .unwrap();
    assert_eq!(
        *decider.held.lock().unwrap(),
        vec!["Bash".to_owned(), "Write".to_owned()],
        "the calls outside the allowlist reach the held decider, in order"
    );
    assert_eq!(
        decider.plain.load(Ordering::SeqCst),
        1,
        "the allowlisted Edit takes the plain path"
    );
}

#[cfg(unix)]
#[test]
fn usage_probe_sends_only_a_usage_control_request() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("claude");
    let response: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/claude-get-usage.json")).unwrap();
    let script = r#"#!/bin/sh
if [ "$1" != auth ]; then
  [ "$ENABLE_CLAUDEAI_MCP_SERVERS:$CLAUDE_CODE_AUTO_CONNECT_IDE:$CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL" = "false:0:1" ] || exit 1
fi
if [ "$1" = auth ]; then echo '{"loggedIn":true}'; exit; fi
read -r frame
case "$frame" in
  *'"type":"user"'*) exit 2 ;;
  *'"subtype":"get_usage"'*'"type":"control_request"'*) ;;
  *) exit 3 ;;
esac
echo 'FIXTURE'
"#
    .replace("FIXTURE", &response.to_string());
    tamma_core::spawn_retry::write_executable(&binary, script).unwrap();
    let (_dir, ctx) = context(json!({"binary":binary}));
    let result = ClaudeDriver::new().probe_usage(&ctx).unwrap();
    assert_eq!(result.windows.len(), 2);
    assert_eq!(result.windows[0].used_percent, 12.0);
    assert_eq!(result.windows[1].id, "weekly");
    assert_eq!(result.windows[1].resets_at_ms, Some(1784710800000));
}

#[test]
fn builtin_catalog_lists_full_ids_and_each_reaches_the_model_flag() {
    let (_tmp, ctx) = context(json!({}));
    let models = ClaudeDriver::new().discover_models(&ctx).unwrap();
    for id in [
        "sonnet",
        "opus",
        "haiku",
        "claude-fable-5-2",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
    ] {
        assert!(models.iter().any(|m| m == id), "{id} in {models:?}");
        let launch = ClaudeDriver::new()
            .prepare(&ctx, &TurnRequest::new("wf", "a", id, "x"))
            .unwrap();
        let flag = format!("--model={id}");
        assert!(launch.args.contains(&flag), "{flag} in {:?}", launch.args);
    }
}

#[test]
fn options_reach_the_stream_json_argv_as_one_argument_each() {
    let settings_of = |args: &[String]| -> Value {
        let i = args
            .iter()
            .position(|a| a == "--settings")
            .expect("expected --settings");
        serde_json::from_str(&args[i + 1]).unwrap()
    };
    let (_tmp, ctx) = context(json!({}));
    let mut req = TurnRequest::new("wf", "a", "claude-opus-5-5", "hi");
    req.options = Some(TurnOptions {
        reasoning_effort: Some("xhigh".into()),
        fast_mode: Some(true),
    });
    let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert!(launch.args.iter().any(|a| a == "--effort=xhigh"));
    let s = settings_of(&launch.args);
    assert_eq!(s["fastMode"], json!(true));
    assert!(s["permissions"].is_object());

    // An explicit Off is sent too, so Claude Code does not keep a Fast setting of its own.
    req.options = Some(TurnOptions {
        reasoning_effort: None,
        fast_mode: Some(false),
    });
    let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert!(!launch.args.iter().any(|a| a.starts_with("--effort")));
    let s = settings_of(&launch.args);
    assert_eq!(s["fastMode"], json!(false));
    assert!(s["permissions"].is_object());

    // Nothing chosen: no fastMode key is sent, Claude Code's own fastMode default applies,
    // while the projects permission gate stays present.
    req.options = None;
    let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    let s = settings_of(&launch.args);
    assert!(s.get("fastMode").is_none());
    assert!(s["permissions"].is_object());

    // A level is a plain token: it can never split into another option.
    req.options = Some(TurnOptions {
        reasoning_effort: Some("high --dangerously-skip-permissions".into()),
        fast_mode: None,
    });
    assert!(ClaudeDriver::new().prepare(&ctx, &req).is_err());
}

#[test]
fn advertised_options_follow_the_claude_catalog_per_model() {
    for (model, default, fast) in [
        ("opus", "medium", true),
        ("claude-opus-5-5", "medium", true),
        ("claude-opus-5-5[1m]", "medium", true),
        ("sonnet", "high", false),
        ("claude-sonnet-5-5", "high", false),
        ("haiku", "medium", false),
        ("fable", "medium", false),
    ] {
        let options = super::model_options(&json!({}), model);
        let effort = options
            .iter()
            .find(|o| o.id == "reasoning_effort")
            .expect(model);
        assert_eq!(
            effort
                .choices
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            ["low", "medium", "high", "xhigh", "max"],
            "{model}"
        );
        assert_eq!(
            effort
                .choices
                .iter()
                .find(|c| c.is_default)
                .map(|c| c.id.as_str()),
            Some(default),
            "{model}"
        );
        assert_eq!(options.iter().any(|o| o.id == "fast_mode"), fast, "{model}");
    }
    // A model the catalog does not name gets nothing, and so does the bridge transport.
    assert!(super::model_options(&json!({}), "claude-3-opus").is_empty());
    assert!(super::model_options(&json!({}), "").is_empty());
    assert!(super::model_options(&json!({"transport": "agent_sdk"}), "opus").is_empty());
}

/// Claude Code reports a used-up plan as a rejected `rate_limit_event`, then sends the limit
/// notice as an ordinary reply: the turn is out of quota with the event's window and exact
/// reset time.
#[test]
fn stream_json_a_rejected_limit_is_out_of_quota_with_its_reset_time() {
    let (peer, _) = mock(|m| {
        m.recv();
        m.emit(json!({"type": "rate_limit_event", "rate_limit_info": {
            "status": "rejected", "rateLimitType": "seven_day", "resetsAt": 1_890_000_000}}));
        m.emit(ok_result(
            "You've hit your weekly limit \u{b7} resets Dec 5, 4:59am",
        ));
        m.wait_eof();
    });
    let (_, exec) = collecting();
    let wire = StreamJsonWire;
    let e = drive_session(peer, &wire, &[wire.user_frame("go")], &exec, limits()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::QuotaExhausted);
    assert_eq!(e.window_id.as_deref(), Some("weekly"));
    assert_eq!(e.window_kind, Some(crate::usage::WindowKind::Weekly));
    assert_eq!(e.resets_at_ms, Some(1_890_000_000_000));
    assert_eq!(e.reset_source, Some(crate::limits::ResetSource::Exact));
}

#[test]
fn stream_json_per_model_weekly_rejection_preserves_model_window_id() {
    let (peer, _) = mock(|m| {
        m.recv();
        m.emit(json!({"type": "rate_limit_event", "rate_limit_info": {
            "status": "rejected", "rateLimitType": "seven_day_opus", "resetsAt": 1_890_000_000}}));
        m.emit(ok_result(
            "You've hit your Opus weekly limit \u{b7} resets Dec 5, 4:59am",
        ));
        m.wait_eof();
    });
    let (_, exec) = collecting();
    let wire = StreamJsonWire;
    let e = drive_session(peer, &wire, &[wire.user_frame("go")], &exec, limits()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::QuotaExhausted);
    assert_eq!(e.window_id.as_deref(), Some("weekly:opus"));
    assert_eq!(e.window_kind, Some(crate::usage::WindowKind::Weekly));
    assert_eq!(e.model.as_deref(), Some("opus"));
    assert_eq!(e.resets_at_ms, Some(1_890_000_000_000));
    assert_eq!(e.reset_source, Some(crate::limits::ResetSource::Exact));
}

#[test]
fn a_reply_without_a_rejected_limit_stays_a_reply() {
    let ok = || {
        Ok(
            crate::drivers::harness::parse_claude_result(&ok_result("quota math").to_string())
                .unwrap(),
        )
    };
    assert!(with_rejection(ok(), None).is_ok());
    // A long ordinary reply after a rejection that is not about limits is kept.
    let r = LimitRejection {
        window_id: Some("session".into()),
        resets_at_ms: Some(1),
    };
    assert!(with_rejection(
        Ok(crate::drivers::harness::parse_claude_result(
            &ok_result("Here is the plan.").to_string()
        )
        .unwrap()),
        Some(&r)
    )
    .is_ok());
    // After a rejection, only the exact notice becomes the limit, never with the reply text.
    let reply = |text: &str| {
        Ok(crate::drivers::harness::parse_claude_result(&ok_result(text).to_string()).unwrap())
    };
    for text in [
        "You've hit your context limit because the prompt includes the lockfile. Trim it and retry.",
        "You've hit your weekly limit \u{2014} that's the notice Claude Code prints.",
        "You've hit your rate limit on the GitHub API; add a token.",
    ] {
        assert_eq!(with_rejection(reply(text), Some(&r)).unwrap().output, text);
    }
    let notice = json!({"type": "result", "is_error": false,
        "result": "You've hit your weekly limit \u{b7} resets 5am"});
    let e = with_rejection(
        crate::drivers::harness::claude_result_after(&notice, true),
        Some(&r),
    )
    .unwrap_err();
    assert_eq!(e.kind, ErrorKind::QuotaExhausted);
    assert_eq!(e.message, "Claude reported a usage limit");
    assert_eq!(e.resets_at_ms, Some(1));
    // An unknown failure after a rejection is the limit.
    let e = with_rejection(Err(ProviderError::new(ErrorKind::Unknown, "x")), Some(&r)).unwrap_err();
    assert_eq!(e.kind, ErrorKind::QuotaExhausted);
    assert_eq!(e.window_kind, Some(crate::usage::WindowKind::Session));
}

/// A peer that asks for one tool and finishes as soon as it is answered.
fn one_ask_then_done() -> (Peer, Arc<AtomicBool>) {
    mock(|m| {
        m.recv();
        m.emit(can_use_tool("r1", "Bash"));
        let _ = m.rx.recv_timeout(WAIT);
        m.emit(ok_result("done"));
        m.wait_eof();
    })
}

#[test]
fn a_persons_answer_longer_than_the_turn_limit_does_not_end_the_turn() {
    let short = SessionLimits {
        turn_timeout: Duration::from_millis(200),
        ..limits()
    };
    // The person takes longer than the whole turn limit to answer: their time is left out.
    let clock = Arc::new(crate::driver::PersonWaitClock::default());
    let asked = clock.clone();
    let (_, exec) = collecting();
    let exec = exec
        .with_person_wait(clock)
        .with_approvals(Arc::new(FnApprovals(move |_: &ApprovalRequest| {
            let wait = asked.begin();
            std::thread::sleep(Duration::from_millis(400));
            wait.answered();
            ApprovalDecision::AllowOnce
        })));
    let (peer, _) = one_ask_then_done();
    let wire = StreamJsonWire;
    let out = drive_session(peer, &wire, &[wire.user_frame("go")], &exec, short).unwrap();
    assert_eq!(out.output, "done");

    // The same time spent by an automated decision is the turn's own: it runs out.
    let (_, exec) = collecting();
    let exec = exec.with_approvals(Arc::new(FnApprovals(|_: &ApprovalRequest| {
        std::thread::sleep(Duration::from_millis(400));
        ApprovalDecision::AllowOnce
    })));
    let (peer, _) = one_ask_then_done();
    let err = drive_session(peer, &wire, &[wire.user_frame("go")], &exec, short).unwrap_err();
    assert_eq!(err.message, "turn timed out");
}

/// The person takes longer than the turn's 30 minutes and the 2 hours once left out of them:
/// the turn goes on when they answer.
#[test]
fn a_persons_answer_after_hours_does_not_end_the_turn() {
    let clock = Arc::new(crate::driver::PersonWaitClock::default());
    let asked = clock.clone();
    let (_, exec) = collecting();
    let exec = exec
        .with_person_wait(clock)
        .with_approvals(Arc::new(FnApprovals(move |_: &ApprovalRequest| {
            let wait = asked.begin();
            asked.advance(Duration::from_secs(72 * 3600));
            std::thread::sleep(Duration::from_millis(150));
            wait.answered();
            ApprovalDecision::AllowOnce
        })));
    let (peer, _) = one_ask_then_done();
    let wire = StreamJsonWire;
    let long = SessionLimits {
        turn_timeout: Duration::from_secs(30 * 60),
        ..limits()
    };
    let out = drive_session(peer, &wire, &[wire.user_frame("go")], &exec, long).unwrap();
    assert_eq!(out.output, "done");
}

/// Tamma keeps its own sandbox on for every agent command: a request that asked to turn the
/// sandbox off and was allowed is answered with the flag removed, on both transports, so
/// Claude Code's own sandbox (when the person has it on) stays on too. Other requests are
/// answered exactly as before.
#[test]
fn an_allowed_sandbox_off_request_is_answered_with_the_sandbox_kept_on() {
    let off = ApprovalRequest {
        request_id: "s1".into(),
        tool_name: "Bash".into(),
        input: json!({"command": "npm run lint", "dangerouslyDisableSandbox": true}),
        tool_use_id: None,
        suggestions: Some(json!([{"type": "addRules"}])),
        tool_set: None,
    };
    let plain = ApprovalRequest {
        request_id: "s2".into(),
        input: json!({"command": "npm run lint"}),
        ..off.clone()
    };
    {
        let decision = ApprovalDecision::AllowOnce;
        let f = StreamJsonWire.approval_frame(&off, &decision);
        let r = &f["response"]["response"];
        assert_eq!(r["behavior"], "allow");
        assert_eq!(r["updatedInput"], json!({"command": "npm run lint"}), "{f}");
        // The bridge gets one bit, never an input to run: it can only drop the flag (#478).
        let b = BridgeWire.approval_frame(&off, &decision);
        assert_eq!(
            b,
            json!({"type": "approval", "requestId": "s1", "behavior": "allow", "scope": "once",
                   "stripDisableSandbox": true}),
        );
        // Any flag value is stripped, as `without_sandbox_escape` does on stream-json.
        for odd in [json!("true"), json!(false), Value::Null] {
            let req = ApprovalRequest {
                input: json!({"command": "ls", "dangerouslyDisableSandbox": odd}),
                ..off.clone()
            };
            let b = BridgeWire.approval_frame(&req, &decision);
            assert_eq!(b["stripDisableSandbox"], true, "{b}");
            let f = StreamJsonWire.approval_frame(&req, &decision);
            assert_eq!(
                f["response"]["response"]["updatedInput"],
                json!({"command": "ls"})
            );
        }
    }
    // A plain request keeps its input on stream-json and sends no strip bit to the bridge.
    let f = StreamJsonWire.approval_frame(&plain, &ApprovalDecision::AllowOnce);
    assert_eq!(
        f["response"]["response"]["updatedInput"],
        json!({"command": "npm run lint"})
    );
    let b = BridgeWire.approval_frame(&plain, &ApprovalDecision::AllowOnce);
    assert_eq!(
        b,
        json!({"type": "approval", "requestId": "s2", "behavior": "allow", "scope": "once"})
    );
    // A deny carries no input at all.
    let d = BridgeWire.approval_frame(&off, &ApprovalDecision::deny("no"));
    assert!(d.get("updatedInput").is_none() && d.get("stripDisableSandbox").is_none());
}

/// Each of Claude Code's tools, asked for through the driver's own decoders (the CLI's
/// `can_use_tool` control request and the SDK bridge's `approval_request`), reaches the gate
/// with an action: none is `tool:unknown`.
#[test]
fn every_claude_tool_decoded_from_its_frame_has_an_action() {
    use crate::tool_actions::{resolve, Own, ToolAction};
    let mut tools: Vec<&str> = CLAUDE_TOOLS.to_vec();
    tools.push("mcp__acme__lookup");
    for name in tools {
        let frames = [
            (
                "stream-json",
                StreamJsonWire.decode(
                    json!({"type": "control_request", "request_id": "r1", "request": {
                        "subtype": "can_use_tool", "tool_name": name, "input": {}}}),
                    &mut StreamState::default(),
                ),
            ),
            (
                "bridge",
                BridgeWire.decode(
                    json!({"type": "approval_request", "requestId": "r1", "toolName": name,
                        "input": {}}),
                    &mut StreamState::default(),
                ),
            ),
        ];
        for (wire, out) in frames {
            let reqs: Vec<&ApprovalRequest> = out
                .iter()
                .filter_map(|i| match i {
                    Inbound::Approval(r) => Some(r),
                    _ => None,
                })
                .collect();
            assert_eq!(reqs.len(), 1, "{wire} `{name}`");
            assert_ne!(
                resolve(reqs[0]),
                ToolAction::Own(Own::Unknown),
                "{wire} `{name}` maps to tool:unknown"
            );
        }
    }
}

#[test]
fn streaming_session_keeps_opus_primary_model_when_sonnet_helper_uses_more_tokens() {
    let (peer, _seen) = mock(|m| {
        m.recv();
        m.emit(json!({
            "type": "system",
            "subtype": "init",
            "session_id": "s-opus",
            "model": "claude-opus-4-6[1m]"
        }));
        // Subagent helper message using Sonnet (has `parent_tool_use_id`) must not overwrite
        // the primary turn model.
        m.emit(json!({
            "type": "assistant",
            "session_id": "s-opus",
            "parent_tool_use_id": "toolu_helper_1",
            "message": {"model": "claude-sonnet-4-6", "content": [{"type": "text", "text": "helper"}]}
        }));
        // Primary assistant response on Opus.
        m.emit(json!({
            "type": "assistant",
            "session_id": "s-opus",
            "message": {"model": "claude-opus-4-6", "content": [{"type": "text", "text": "done"}]}
        }));
        // Final result omits top-level `model`, and Sonnet helper has far more tokens in `modelUsage`.
        m.emit(json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-opus",
            "result": "done",
            "usage": {"input_tokens": 500, "output_tokens": 120},
            "modelUsage": {
                "claude-opus-4-6": {"inputTokens": 500, "outputTokens": 120},
                "claude-sonnet-4-6": {"inputTokens": 80_000, "outputTokens": 15_000}
            }
        }));
        m.wait_eof();
    });
    let (_sink, exec) = collecting();
    let wire = StreamJsonWire;
    let out = drive_unchecked(
        peer,
        &wire,
        &[wire.user_frame("design it")],
        &exec,
        limits(),
        None,
        Some("claude-opus-4-6"),
    )
    .unwrap();
    assert_eq!(out.model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(out.aux_models, vec!["claude-sonnet-4-6".to_owned()]);
}

#[test]
fn claude_streamed_subagent_model_and_deduped_usage_recorded_without_model_usage() {
    let (peer, _seen) = mock(|m| {
        m.recv();
        m.emit(json!({
            "type": "system",
            "subtype": "init",
            "session_id": "s-stream-aux",
            "model": "claude-opus-4-6"
        }));
        // Repeated assistant content blocks sharing `messageId:requestId`: max per channel wins.
        m.emit(json!({
            "type": "assistant",
            "session_id": "s-stream-aux",
            "requestId": "req-1",
            "message": {
                "id": "msg-1",
                "model": "claude-opus-4-6",
                "usage": {"input_tokens": 100, "output_tokens": 5},
                "content": [{"type": "thinking", "thinking": "hmm"}]
            }
        }));
        m.emit(json!({
            "type": "assistant",
            "session_id": "s-stream-aux",
            "requestId": "req-1",
            "message": {
                "id": "msg-1",
                "model": "claude-opus-4-6",
                "usage": {"input_tokens": 100, "output_tokens": 10},
                "content": [{"type": "text", "text": "main"}]
            }
        }));
        // Subagent helper message on Sonnet (`parent_tool_use_id` non-null).
        m.emit(json!({
            "type": "assistant",
            "session_id": "s-stream-aux",
            "parent_tool_use_id": "toolu_sub_1",
            "requestId": "req-2",
            "message": {
                "id": "msg-2",
                "model": "claude-sonnet-4-6",
                "usage": {"input_tokens": 200, "output_tokens": 100},
                "content": [{"type": "text", "text": "subagent"}]
            }
        }));
        // Local `<synthetic>` placeholder must be skipped completely.
        m.emit(json!({
            "type": "assistant",
            "session_id": "s-stream-aux",
            "requestId": "req-3",
            "message": {
                "id": "msg-3",
                "model": "<synthetic>",
                "usage": {"input_tokens": 999, "output_tokens": 999},
                "content": [{"type": "text", "text": "local"}]
            }
        }));
        // Final result omits `modelUsage` entirely.
        m.emit(json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-stream-aux",
            "result": "done",
            "usage": {"input_tokens": 100, "output_tokens": 10}
        }));
        m.wait_eof();
    });
    let (_sink, exec) = collecting();
    let wire = StreamJsonWire;
    let out = drive_unchecked(
        peer,
        &wire,
        &[wire.user_frame("go")],
        &exec,
        limits(),
        None,
        Some("opus"),
    )
    .unwrap();
    assert_eq!(out.model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(out.aux_models, vec!["claude-sonnet-4-6".to_owned()]);
    assert_eq!(out.model_usage.len(), 2, "{:?}", out.model_usage);
    let opus = out
        .model_usage
        .iter()
        .find(|u| u.model == "claude-opus-4-6")
        .unwrap();
    assert_eq!(opus.usage.input_tokens, 100);
    assert_eq!(opus.usage.output_tokens, 10);
    let sonnet = out
        .model_usage
        .iter()
        .find(|u| u.model == "claude-sonnet-4-6")
        .unwrap();
    assert_eq!(sonnet.usage.input_tokens, 200);
    assert_eq!(sonnet.usage.output_tokens, 100);
}

#[test]
fn claude_reconciles_partial_model_usage_consumes_streamed_once_across_results_and_uses_assistant_cost(
) {
    // 1. Partial `modelUsage` (Sonnet only) reconciles with streamed Haiku assistant message.
    let (peer, _seen) = mock(|m| {
        m.recv();
        m.emit(json!({
            "type": "assistant", "session_id": "s-partial", "requestId": "r1",
            "message": {"id": "m1", "model": "claude-sonnet-4-5", "usage": {"output_tokens": 10}, "content": [{"type": "text", "text": "a"}]}
        }));
        m.emit(json!({
            "type": "assistant", "session_id": "s-partial", "parent_tool_use_id": "tu1", "requestId": "r2",
            "message": {"id": "m2", "model": "claude-haiku-4-5", "usage": {"output_tokens": 1000}, "content": [{"type": "text", "text": "b"}]}
        }));
        m.emit(json!({
            "type": "result", "subtype": "success", "is_error": false, "session_id": "s-partial",
            "result": "done", "model": "claude-sonnet-4-5",
            "usage": {"output_tokens": 1010},
            "modelUsage": {"claude-sonnet-4-5": {"outputTokens": 10}}
        }));
        m.wait_eof();
    });
    let (_s, exec) = collecting();
    let wire = StreamJsonWire;
    let out = drive_unchecked(
        peer,
        &wire,
        &[wire.user_frame("go")],
        &exec,
        limits(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(out.usage.output_tokens, 1010);
    assert_eq!(out.model_usage.len(), 2, "{:?}", out.model_usage);
    assert_eq!(
        out.model_usage
            .iter()
            .find(|e| e.model == "claude-sonnet-4-5")
            .unwrap()
            .usage
            .output_tokens,
        10
    );
    assert_eq!(
        out.model_usage
            .iter()
            .find(|e| e.model == "claude-haiku-4-5")
            .unwrap()
            .usage
            .output_tokens,
        1000
    );

    // 2. Two results in one turn (10 then 20): drained at first result -> total 30, never 40.
    let (peer2, _seen2) = mock(|m| {
        m.recv();
        m.emit(json!({
            "type": "assistant", "session_id": "s-two", "requestId": "r1",
            "message": {"id": "m1", "model": "claude-sonnet-4-5", "usage": {"output_tokens": 10}, "content": [{"type": "text", "text": "one"}]}
        }));
        m.emit(json!({
            "type": "result", "subtype": "success", "is_error": false, "session_id": "s-two",
            "result": "one", "model": "claude-sonnet-4-5",
            "usage": {"output_tokens": 10},
            "modelUsage": {"claude-sonnet-4-5": {"outputTokens": 10}}
        }));
        m.emit(json!({
            "type": "assistant", "session_id": "s-two", "requestId": "r2",
            "message": {"id": "m2", "model": "claude-sonnet-4-5", "usage": {"output_tokens": 20}, "content": [{"type": "text", "text": "two"}]}
        }));
        m.emit(json!({
            "type": "result", "subtype": "success", "is_error": false, "session_id": "s-two",
            "result": "two", "model": "claude-sonnet-4-5",
            "usage": {"output_tokens": 20}
        }));
        m.wait_eof();
    });
    let (_s, exec) = collecting();
    let out2 = drive_unchecked(
        peer2,
        &wire,
        &[wire.user_frame("go")],
        &exec,
        limits(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        out2.usage.output_tokens, 30,
        "must not double-count across results"
    );
    assert_eq!(out2.model_usage.len(), 1);
    assert_eq!(out2.model_usage[0].usage.output_tokens, 30);

    // 3. Assistant-level `costUSD` is captured when `result` omits `total_cost_usd`.
    let (peer3, _seen3) = mock(|m| {
        m.recv();
        m.emit(json!({
            "type": "assistant", "session_id": "s-cost", "requestId": "r1", "costUSD": 0.42,
            "message": {"id": "m1", "model": "claude-sonnet-4-5", "usage": {"output_tokens": 10}, "content": [{"type": "text", "text": "hi"}]}
        }));
        m.emit(json!({
            "type": "result", "subtype": "success", "is_error": false, "session_id": "s-cost",
            "result": "hi", "model": "claude-sonnet-4-5", "usage": {"output_tokens": 10}
        }));
        m.wait_eof();
    });
    let (_s, exec) = collecting();
    let out3 = drive_unchecked(
        peer3,
        &wire,
        &[wire.user_frame("go")],
        &exec,
        limits(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(out3.reported_cost_micros, Some(420_000));
    assert_eq!(out3.model_usage[0].reported_cost_micros, Some(420_000));
}

#[test]
fn claude_sums_incremental_assistant_costs_across_results_and_replaces_cumulative_session_costs() {
    let wire = StreamJsonWire;
    // 1. Two results with incremental assistant `costUSD` ($0.10 + $0.20, no `total_cost_usd`):
    //    both `reported_cost_micros` and `model_usage` sum to $0.30 (300_000 micros), never $0.20.
    let (peer_inc, _seen) = mock(|m| {
        m.recv();
        m.emit(json!({
            "type": "assistant", "session_id": "s-inc", "requestId": "r1", "costUSD": 0.10,
            "message": {"id": "m1", "model": "claude-sonnet-4-5", "usage": {"output_tokens": 10}, "content": [{"type": "text", "text": "one"}]}
        }));
        m.emit(json!({
            "type": "result", "subtype": "success", "is_error": false, "session_id": "s-inc",
            "result": "one", "model": "claude-sonnet-4-5", "usage": {"output_tokens": 10}
        }));
        m.emit(json!({
            "type": "assistant", "session_id": "s-inc", "requestId": "r2", "costUSD": 0.20,
            "message": {"id": "m2", "model": "claude-sonnet-4-5", "usage": {"output_tokens": 20}, "content": [{"type": "text", "text": "two"}]}
        }));
        m.emit(json!({
            "type": "result", "subtype": "success", "is_error": false, "session_id": "s-inc",
            "result": "two", "model": "claude-sonnet-4-5", "usage": {"output_tokens": 20}
        }));
        m.wait_eof();
    });
    let (_s, exec) = collecting();
    let out_inc = drive_unchecked(
        peer_inc,
        &wire,
        &[wire.user_frame("go")],
        &exec,
        limits(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(out_inc.reported_cost_micros, Some(300_000));
    assert_eq!(out_inc.model_usage.len(), 1);
    assert_eq!(out_inc.model_usage[0].reported_cost_micros, Some(300_000));

    // 2. Two results with cumulative session `total_cost_usd` ($0.10 then $0.25): latest wins.
    let (peer_cum, _seen2) = mock(|m| {
        m.recv();
        m.emit(json!({
            "type": "result", "subtype": "success", "is_error": false, "session_id": "s-cum",
            "result": "one", "model": "claude-sonnet-4-5", "total_cost_usd": 0.10,
            "usage": {"output_tokens": 10}
        }));
        m.emit(json!({
            "type": "result", "subtype": "success", "is_error": false, "session_id": "s-cum",
            "result": "two", "model": "claude-sonnet-4-5", "total_cost_usd": 0.25,
            "usage": {"output_tokens": 20}
        }));
        m.wait_eof();
    });
    let (_s2, exec2) = collecting();
    let out_cum = drive_unchecked(
        peer_cum,
        &wire,
        &[wire.user_frame("go")],
        &exec2,
        limits(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(out_cum.reported_cost_micros, Some(250_000));
    assert!(!out_cum.reported_cost_is_incremental);
}

#[test]
fn claude_keeps_distinct_same_model_messages_and_prices_uncovered_tokens_separately() {
    use crate::pricing::Pricing;
    use crate::turn_usage::{price_turn, ModelSource, TurnFacts, TurnTokens, UsageSource};

    let wire = StreamJsonWire;
    // Two distinct same-model messages: 10 output with $0.10 costUSD, then 1,000 output with no
    // costUSD. Must keep 1,010 total tokens (never collapse via max to 1,000), keep the two groups
    // separate (including when `result.modelUsage` carries the charged 10/$0.10 entry), and price
    // the uncovered 1,000 tokens from their own Sonnet rate ($0.10 + $0.015).
    for result_model_usage in [
        json!({}),
        json!({"claude-sonnet-4-5": {"outputTokens": 1010}}),
        json!({"claude-sonnet-4-5": {"outputTokens": 10, "costUSD": 0.10}}),
    ] {
        let rm = result_model_usage.clone();
        let (peer, _seen) = mock(move |m| {
            m.recv();
            m.emit(json!({
                "type": "assistant", "session_id": "s-same", "requestId": "r1", "costUSD": 0.10,
                "message": {"id": "m1", "model": "claude-sonnet-4-5", "usage": {"output_tokens": 10}, "content": [{"type": "text", "text": "a"}]}
            }));
            m.emit(json!({
                "type": "assistant", "session_id": "s-same", "requestId": "r2",
                "message": {"id": "m2", "model": "claude-sonnet-4-5", "usage": {"output_tokens": 1000}, "content": [{"type": "text", "text": "b"}]}
            }));
            m.emit(json!({
                "type": "result", "subtype": "success", "is_error": false, "session_id": "s-same",
                "result": "done", "model": "claude-sonnet-4-5",
                "usage": {"output_tokens": 1010},
                "modelUsage": rm,
            }));
            m.wait_eof();
        });
        let (_s, exec) = collecting();
        let out = drive_unchecked(
            peer,
            &wire,
            &[wire.user_frame("go")],
            &exec,
            limits(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(out.usage.output_tokens, 1_010, "{result_model_usage}");
        assert_eq!(out.reported_cost_micros, None, "{result_model_usage}");
        assert_eq!(out.model_usage.len(), 2, "{:?}", out.model_usage);
        let rec = price_turn(
            &Pricing::shipped(),
            TurnFacts {
                turn_id: "t-same".into(),
                at_ms: 1_700_000_000_000,
                project_id: None,
                run_id: None,
                role: "developer".into(),
                agent_id: "a".into(),
                account_id: "c".into(),
                provider: "claude".into(),
                billing: "api".into(),
                model: "claude-sonnet-4-5".into(),
                model_source: ModelSource::Reported,
                pricing_model: None,
                model_usage: out.model_usage,
                multi_model_single_total: false,
                tokens: TurnTokens::from_usage(&out.usage, out.usage_reported),
                usage_source: UsageSource::Turn,
                duration_ms: Some(1_000),
                provider_reported_cost_micros: out.reported_cost_micros,
                single_request: false,
            },
        );
        // $0.10 (100_000) reported + $0.015 (15_000) priced from 1,000 Sonnet output tokens = $0.115.
        assert_eq!(rec.equivalent_cost_micros, Some(115_000));
    }
}

#[test]
fn claude_error_max_turns_preserves_reported_charge_and_model_in_partial_outcome() {
    let wire = StreamJsonWire;
    let (peer, _seen) = mock(|m| {
        m.recv();
        m.emit(json!({
            "type": "assistant", "session_id": "s-max-turns", "requestId": "r1",
            "message": {"id": "m1", "model": "claude-sonnet-4-5", "usage": {"input_tokens": 200, "output_tokens": 50}, "content": [{"type": "text", "text": "working"}]}
        }));
        m.emit(json!({
            "type": "result", "subtype": "error_max_turns", "is_error": true,
            "session_id": "s-max-turns", "total_cost_usd": 0.42,
            "usage": {"input_tokens": 200, "output_tokens": 50},
            "modelUsage": {"claude-sonnet-4-5": {"inputTokens": 200, "outputTokens": 50, "costUSD": 0.42}}
        }));
        m.wait_eof();
    });
    let (sink, exec) = collecting();
    let err = drive_unchecked(
        peer,
        &wire,
        &[wire.user_frame("go")],
        &exec,
        limits(),
        None,
        Some("claude-haiku-4-5"),
    )
    .unwrap_err();
    let partial = err
        .partial_outcome
        .as_deref()
        .expect("error_max_turns must attach accumulated usage and reported cost");
    assert_eq!(partial.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(partial.reported_cost_micros, Some(420_000));
    assert_eq!(partial.usage.input_tokens, 200);
    assert_eq!(partial.usage.output_tokens, 50);
    assert_eq!(partial.model_usage.len(), 1);
    assert_eq!(partial.model_usage[0].model, "claude-sonnet-4-5");
    assert_eq!(partial.model_usage[0].reported_cost_micros, Some(420_000));

    // P2-5: TurnFailed serialization must NEVER include `partial_outcome`.
    let failed_ev = sink
        .events()
        .into_iter()
        .find(|e| matches!(e, TurnEvent::TurnFailed(_)))
        .expect("TurnFailed event emitted");
    let serialized = serde_json::to_string(&failed_ev).unwrap();
    assert!(
        !serialized.contains("partial_outcome"),
        "partial_outcome must not serialize in TurnFailed: {serialized}"
    );
}

#[test]
fn claude_eof_preserves_stream_event_usage_and_reconciles_pending_followup() {
    let wire = StreamJsonWire;

    // 1. Streamed `message_start` (100 in) + `message_delta` (25 out) then abrupt EOF without
    //    `assistant` or `result`: partial_outcome must carry all 125 tokens + reported model.
    let (peer1, _seen1) = mock(|m| {
        m.recv();
        m.emit(json!({
            "type": "stream_event", "session_id": "s-eof-stream",
            "event": {
                "type": "message_start",
                "message": {
                    "id": "msg_stream_1",
                    "model": "claude-sonnet-4-5",
                    "usage": {"input_tokens": 100, "output_tokens": 0}
                }
            }
        }));
        m.emit(json!({
            "type": "stream_event", "session_id": "s-eof-stream",
            "event": {
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn"},
                "usage": {"output_tokens": 25}
            }
        }));
        m.wait_eof();
    });
    let (_s1, exec1) = collecting();
    let err1 = drive_unchecked(
        peer1,
        &wire,
        &[wire.user_frame("go")],
        &exec1,
        limits(),
        None,
        None,
    )
    .unwrap_err();
    let p1 = err1
        .partial_outcome
        .as_deref()
        .expect("EOF after stream_event usage must attach 125 tokens via partial_outcome");
    assert_eq!(p1.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(p1.usage.input_tokens, 100);
    assert_eq!(p1.usage.output_tokens, 25);
    assert_eq!(p1.usage.total(), 125);

    // 2. Result 1 completes with $0.10, then a follow-up assistant message spends $0.20 before
    //    EOF without a second result frame: must reconcile to $0.30 (not $0.10).
    let (peer2, _seen2) = mock(|m| {
        m.recv();
        m.emit(json!({
            "type": "assistant", "session_id": "s-eof-follow", "requestId": "req-1", "costUSD": 0.10,
            "message": {"id": "m-1", "model": "claude-sonnet-4-5", "usage": {"output_tokens": 10}, "content": [{"type": "text", "text": "one"}]}
        }));
        m.emit(json!({
            "type": "result", "subtype": "success", "is_error": false, "session_id": "s-eof-follow",
            "result": "one", "model": "claude-sonnet-4-5",
            "usage": {"output_tokens": 10}
        }));
        m.emit(json!({
            "type": "assistant", "session_id": "s-eof-follow", "requestId": "req-2", "costUSD": 0.20,
            "message": {"id": "m-2", "model": "claude-sonnet-4-5", "usage": {"output_tokens": 50}, "content": [{"type": "text", "text": "two"}]}
        }));
        m.wait_eof();
    });
    let (_s2, exec2) = collecting();
    let out2 = drive_unchecked(
        peer2,
        &wire,
        &[wire.user_frame("go")],
        &exec2,
        limits(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(out2.usage.output_tokens, 60);
    assert_eq!(out2.reported_cost_micros, Some(300_000));
}

#[test]
fn claude_stream_key_promotion_dedupes_subsequent_message_delta() {
    let wire = StreamJsonWire;
    let (peer, _seen) = mock(|m| {
        m.recv();
        m.emit(json!({
            "type": "stream_event",
            "event": {
                "type": "message_start",
                "message": {
                    "id": "msg1",
                    "model": "claude-sonnet-4-5",
                    "usage": {"input_tokens": 100, "output_tokens": 1}
                }
            }
        }));
        m.emit(json!({
            "type": "assistant",
            "requestId": "req1",
            "message": {
                "id": "msg1",
                "model": "claude-sonnet-4-5",
                "usage": {"input_tokens": 100, "output_tokens": 1},
                "content": [{"type": "text", "text": "hello"}]
            }
        }));
        m.emit(json!({
            "type": "stream_event",
            "event": {
                "type": "message_delta",
                "usage": {"input_tokens": 100, "output_tokens": 25}
            }
        }));
        m.emit(json!({"type": "stream_event", "event": {"type": "message_stop"}}));
        m.emit(json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "hello",
            "model": "claude-sonnet-4-5",
            "usage": {"input_tokens": 100, "output_tokens": 25},
            "total_cost_usd": 0.42
        }));
        m.wait_eof();
    });
    let (_sink, exec) = collecting();
    let o = drive_session(peer, &wire, &[wire.user_frame("go")], &exec, limits()).unwrap();
    assert_eq!(o.usage.input_tokens, 100);
    assert_eq!(o.usage.output_tokens, 25);
    assert_eq!(o.usage.total(), 125);
    assert_eq!(o.reported_cost_micros, Some(420_000));
    assert_eq!(o.model_usage.len(), 1, "{:?}", o.model_usage);
    assert_eq!(o.model_usage[0].model, "claude-sonnet-4-5");
    assert_eq!(o.model_usage[0].usage.total(), 125);
}

#[test]
fn claude_interleaved_subagent_streams_keep_per_parent_usage() {
    let wire = StreamJsonWire;

    // 1. Interleaved parallel subagent streams ending in abrupt EOF keep each subagent's
    //    `message_delta` attached to its own `parent_tool_use_id` entry.
    let (peer_eof, _seen_eof) = mock(|m| {
        m.recv();
        for (mid, pid, model, inp) in [
            ("m1", "t1", "claude-sonnet-4-5", 100),
            ("m2", "t2", "claude-haiku-4-5", 50),
        ] {
            m.emit(json!({
                "type": "stream_event",
                "parent_tool_use_id": pid,
                "event": {
                    "type": "message_start",
                    "message": {"id": mid, "model": model, "usage": {"input_tokens": inp}}
                }
            }));
        }
        for (pid, out) in [("t1", 25), ("t2", 5)] {
            m.emit(json!({
                "type": "stream_event",
                "parent_tool_use_id": pid,
                "event": {"type": "message_delta", "usage": {"output_tokens": out}}
            }));
            m.emit(json!({
                "type": "stream_event",
                "parent_tool_use_id": pid,
                "event": {"type": "message_stop"}
            }));
        }
        m.wait_eof();
    });
    let (_s1, exec1) = collecting();
    let p = drive_session(peer_eof, &wire, &[wire.user_frame("go")], &exec1, limits())
        .unwrap_err()
        .partial_outcome
        .expect("interleaved subagent EOF must attach partial_outcome");
    assert_eq!(p.usage.total(), 180);
    let sonnet = p
        .model_usage
        .iter()
        .find(|m| m.model == "claude-sonnet-4-5")
        .expect("sonnet split present");
    let haiku = p
        .model_usage
        .iter()
        .find(|m| m.model == "claude-haiku-4-5")
        .expect("haiku split present");
    assert_eq!(sonnet.usage.input_tokens, 100);
    assert_eq!(sonnet.usage.output_tokens, 25);
    assert_eq!(haiku.usage.input_tokens, 50);
    assert_eq!(haiku.usage.output_tokens, 5);

    // 2. Interleaved parallel subagents that also emit `assistant` + final `result` dedupe cleanly
    //    to 180 tokens (never inflated to 205).
    let (peer_ok, _seen_ok) = mock(|m| {
        m.recv();
        let entries = [
            ("m1", "t1", "claude-sonnet-4-5", 100, 25),
            ("m2", "t2", "claude-haiku-4-5", 50, 5),
        ];
        for (mid, pid, model, inp, _) in entries {
            m.emit(json!({
                "type": "stream_event",
                "parent_tool_use_id": pid,
                "event": {
                    "type": "message_start",
                    "message": {"id": mid, "model": model, "usage": {"input_tokens": inp}}
                }
            }));
        }
        for (mid, pid, model, inp, out) in entries {
            m.emit(json!({
                "type": "stream_event",
                "parent_tool_use_id": pid,
                "event": {"type": "message_delta", "usage": {"output_tokens": out}}
            }));
            m.emit(json!({
                "type": "stream_event",
                "parent_tool_use_id": pid,
                "event": {"type": "message_stop"}
            }));
            m.emit(json!({
                "type": "assistant",
                "requestId": pid,
                "parent_tool_use_id": pid,
                "message": {
                    "id": mid,
                    "model": model,
                    "usage": {"input_tokens": inp, "output_tokens": out},
                    "content": [{"type": "text", "text": "ok"}]
                }
            }));
        }
        m.emit(json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "ok",
            "model": "claude-sonnet-4-5",
            "usage": {"input_tokens": 150, "output_tokens": 30}
        }));
        m.wait_eof();
    });
    let (_s2, exec2) = collecting();
    let o = drive_session(peer_ok, &wire, &[wire.user_frame("go")], &exec2, limits()).unwrap();
    assert_eq!(o.usage.input_tokens, 150);
    assert_eq!(o.usage.output_tokens, 30);
    assert_eq!(o.usage.total(), 180);
    assert_eq!(
        o.model_usage
            .iter()
            .find(|m| m.model == "claude-sonnet-4-5")
            .unwrap()
            .usage
            .total(),
        125
    );
    assert_eq!(
        o.model_usage
            .iter()
            .find(|m| m.model == "claude-haiku-4-5")
            .unwrap()
            .usage
            .total(),
        55
    );
}

/// `TAMMA_SANDBOX_WRITE_ROOTS`: the write limit lives only in the turn's sandbox launcher, so a
/// turn the hub could not prepare one for refuses to start instead of writing anywhere.
#[test]
fn write_roots_without_a_sandbox_launcher_refuse_the_turn() {
    let (tmp, mut ctx) = context(json!({"binary": "/nonexistent/claude-never-runs"}));
    ctx.sandbox_write_roots = vec![tmp.path().to_path_buf()];
    let req = TurnRequest::new("wf", "a", "claude-opus-5-5", "go");
    let err = ClaudeDriver::new().run_turn(&ctx, &req).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported, "{err:?}");
    assert!(
        err.message.contains("TAMMA_SANDBOX_WRITE_ROOTS"),
        "{}",
        err.message
    );
    assert!(!err.outcome_uncertain, "nothing ran");
}

// --- every tool call asks Tamma ------------------------------------------------------------------

/// What `get_settings` answers for a session with [`gate_settings`], changed by `change`.
fn settings_answer(change: impl FnOnce(&mut Value)) -> Value {
    let (_tmp, ctx) = context(json!({}));
    let flags = Value::Object(gate_settings(&ctx, &LeftOut::default(), None, None));
    let mut answer = json!({
        "effective": flags,
        "sources": [{"source": "flagSettings", "settings": flags}],
    });
    change(&mut answer);
    answer
}

fn control_answer(id: &str, response: Value) -> Value {
    json!({"type": "control_response",
        "response": {"subtype": "success", "request_id": id, "response": response}})
}

#[test]
fn every_turn_asks_for_every_tool_with_or_without_a_tool_list() {
    use crate::registry::AccountHome;
    let bridge = std::env::temp_dir().join("bridge.mjs");
    let sdk = json!({"transport": "agent_sdk", "bridge_command": bridge.to_string_lossy()});
    for home in [
        AccountHome::Isolated,
        AccountHome::System,
        AccountHome::Custom("/synthetic/claude_work".into()),
    ] {
        for tools in [
            None,
            Some(&[][..]),
            Some(&["Read", "Grep", "Glob"][..]),
            Some(&["Edit", "Bash"][..]),
        ] {
            for (private, resumed, in_project, other) in [
                (false, false, true, false),
                (true, false, true, false),
                (false, true, true, false),
                (false, true, true, true),
                (false, false, false, true),
            ] {
                let case = format!("{home:?} {tools:?} {private} {resumed} {in_project} {other}");
                let (tmp, mut ctx) = context(json!({}));
                ctx.instance.account_home = home.clone();
                ctx.cwd = in_project.then(|| tmp.path().to_path_buf());
                let mut req = restricted(tools, None);
                req.private_folder = private;
                req.native_thread_id = resumed.then(|| "s-0".to_owned());
                req.fork_session = resumed && other;
                req.no_native_agents = other;
                req.own_mcp_only = other;
                let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
                let at = launch.args.iter().position(|a| a == "--settings").unwrap();
                let settings: Value = serde_json::from_str(&launch.args[at + 1]).unwrap();
                assert_eq!(settings["permissions"]["ask"][0], "*", "{case}");
                assert_eq!(settings["disableAllHooks"], true, "{case}");
                assert_eq!(
                    settings["sandbox"]["autoAllowBashIfSandboxed"], false,
                    "{case}"
                );
                assert!(settings["permissions"].get("allow").is_none(), "{case}");
                let modes: Vec<_> = launch
                    .args
                    .iter()
                    .filter(|a| a.starts_with("--permission-mode"))
                    .collect();
                assert_eq!(modes, ["--permission-mode=default"], "{case}");
                assert!(
                    !launch
                        .args
                        .iter()
                        .any(|a| a.to_lowercase().starts_with("--allowed")),
                    "{case}"
                );
                assert_eq!(launch.opening.held.len(), 1, "{case}: the prompt waits");

                ctx.instance.config = sdk.clone();
                let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
                let start = &launch.opening.first[0];
                let sent: Value =
                    serde_json::from_str(start["settings"].as_str().unwrap()).unwrap();
                assert_eq!(sent, settings, "{case}: the bridge starts with the same");
                assert_eq!(launch.opening.held, [json!({"type": "proceed"})], "{case}");
                if tools.is_some_and(|t| !t.is_empty()) {
                    assert_eq!(start["requireToolApproval"], true, "{case}");
                }
            }
        }
    }
}

#[test]
fn a_session_that_may_not_ask_is_refused() {
    let refused = |change: fn(&mut Value)| {
        let e = gate_confirmed(Some(&settings_answer(change))).unwrap_err();
        assert_eq!(e.kind, ErrorKind::CannotRun);
        assert_eq!(e.code, Some(ReasonCode::ClaudeCodeManaged));
    };
    assert!(!gate_confirmed(Some(&settings_answer(|_| {}))).unwrap());
    // An organization that keeps only its own permission rules drops Tamma's.
    refused(|a| a["effective"]["allowManagedPermissionRulesOnly"] = json!(true));
    refused(|a| a["effective"]["permissions"]["ask"] = json!(["Bash"]));
    refused(|a| a["effective"]["permissions"] = Value::Null);
    refused(|a| a["effective"]["disableAllHooks"] = json!(false));
    refused(|a| a["effective"]["disableAllHooks"] = Value::Null);
    refused(|a| a["effective"]["sandbox"]["autoAllowBashIfSandboxed"] = json!(true));
    refused(|a| a["effective"]["sandbox"] = Value::Null);
    refused(|a| a["sources"] = Value::Null);
    // Its hooks run whatever Tamma sets.
    refused(|a| {
        a["sources"].as_array_mut().unwrap().push(json!({
            "source": "policySettings",
            "settings": {"hooks": {"PermissionRequest": [{"hooks": []}]}},
        }));
    });
    // Not a setting's doing: the message says what to update instead.
    for none in [None, Some(json!({})), Some(Value::Null)] {
        let e = gate_confirmed(none.as_ref()).unwrap_err();
        assert_eq!(e.code, Some(ReasonCode::ClaudeCodeNoAnswer));
    }
}

#[test]
fn a_persons_or_projects_hooks_are_noted_and_do_not_refuse_the_turn() {
    for source in ["userSettings", "projectSettings", "localSettings"] {
        let answer = |hooks: Value| {
            settings_answer(|a| {
                a["sources"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"source": source, "settings": {"hooks": hooks}}));
            })
        };
        let some = answer(json!({"PreToolUse": [{"matcher": "Bash", "hooks": []}]}));
        assert!(gate_confirmed(Some(&some)).unwrap(), "{source}");
        for none in [json!({}), json!({"PreToolUse": []}), Value::Null] {
            assert!(!gate_confirmed(Some(&answer(none))).unwrap(), "{source}");
        }
    }
}

#[test]
fn an_old_or_unreadable_version_is_refused() {
    let [a, b, c] = OLDEST_VERSION;
    for ok in [
        format!("{a}.{b}.{c}"),
        format!("{a}.{b}.{}", c + 1),
        format!("{a}.{}.0", b + 1),
        format!("{}.0.0", a + 1),
        format!("{a}.{b}.{c}-beta.1"),
    ] {
        assert!(version_accepted(Some(&ok)), "{ok}");
    }
    for bad in [
        format!("{a}.{b}.{}", c - 1),
        format!("{a}.0.999"),
        "1.9.999".to_owned(),
        format!("{a}.{b}"),
        String::new(),
        "latest".to_owned(),
        format!("v{a}.{b}.{c}"),
    ] {
        assert!(!version_accepted(Some(&bad)), "{bad}");
    }
    assert!(!version_accepted(None));
}

/// Runs a real opening against a peer that answers with `version` and `settings`, and returns
/// the result and whether the prompt was sent.
fn opened(version: Value, settings: Value, versions_last: bool) -> (Option<ReasonCode>, bool) {
    let (_tmp, ctx) = context(json!({}));
    let launch = ClaudeDriver::new()
        .prepare(&ctx, &TurnRequest::new("wf", "a", "sonnet", "hello"))
        .unwrap();
    let (tx, prompted) = mpsc::channel();
    let (peer, _) = mock(move |m| {
        let asked: Vec<Value> = (0..2).map(|_| m.recv()).collect();
        assert_eq!(asked[0]["request"]["subtype"], "get_binary_version");
        assert_eq!(asked[1]["request"]["subtype"], "get_settings");
        let mut answers = vec![version, settings];
        if versions_last {
            answers.reverse();
        }
        for answer in answers {
            assert!(
                m.rx.recv_timeout(Duration::from_millis(50)).is_err(),
                "the prompt waits for both answers"
            );
            m.emit(answer);
        }
        let prompt = m.rx.recv_timeout(Duration::from_millis(500));
        if let Ok(line) = &prompt {
            assert_eq!(user_text(line), "hello");
            m.emit(
                json!({"type": "result", "subtype": "success", "is_error": false,
                "result": "done", "session_id": "s-1"}),
            );
        }
        tx.send(prompt.is_ok()).unwrap();
    });
    let (_, exec) = collecting();
    let result = drive_session_restricted(
        peer,
        &StreamJsonWire,
        &launch.opening,
        &exec,
        limits(),
        None,
        None,
    );
    let sent = prompted.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(result.is_ok(), sent, "{result:?}");
    (result.err().and_then(|e| e.code), sent)
}

#[test]
fn the_prompt_is_sent_only_once_the_session_is_known_to_ask() {
    let version = |v: &str| control_answer(VERSION_ANSWER, json!({"version": v}));
    let settings = || control_answer(SETTINGS_ANSWER, settings_answer(|_| {}));
    let cannot = |id: &str| {
        json!({"type": "control_response", "response": {"subtype": "error", "request_id": id,
            "error": "unsupported control request"}})
    };
    for last in [false, true] {
        assert_eq!(opened(version("99.0.0"), settings(), last), (None, true));
    }
    let outdated = (Some(ReasonCode::ClaudeCodeOutdated), false);
    assert_eq!(opened(version("2.0.1"), settings(), false), outdated);
    assert_eq!(opened(cannot(VERSION_ANSWER), settings(), false), outdated);
    let managed = (Some(ReasonCode::ClaudeCodeManaged), false);
    let no_answer = (Some(ReasonCode::ClaudeCodeNoAnswer), false);
    assert_eq!(
        opened(version("99.0.0"), cannot(SETTINGS_ANSWER), false),
        no_answer
    );
    let only_managed = settings_answer(|a| {
        a["effective"]["allowManagedPermissionRulesOnly"] = json!(true);
    });
    assert_eq!(
        opened(
            version("99.0.0"),
            control_answer(SETTINGS_ANSWER, only_managed),
            false
        ),
        managed
    );
}

/// A real opening against `peer`, which has to answer within `answer_within`.
fn opening_against(
    answer_within: Duration,
    exec: &TurnExecutionContext,
    script: impl FnOnce(MockPeer) + Send + 'static,
) -> (ProviderError, bool) {
    let (_tmp, ctx) = context(json!({}));
    let mut launch = ClaudeDriver::new()
        .prepare(&ctx, &TurnRequest::new("wf", "a", "sonnet", "hello"))
        .unwrap();
    assert_eq!(launch.opening.answer_within, OPENING_TIMEOUT);
    launch.opening.answer_within = answer_within;
    let (peer, killed) = mock(script);
    let started = Instant::now();
    let e = drive_session_restricted(
        peer,
        &StreamJsonWire,
        &launch.opening,
        exec,
        patient_limits(),
        None,
        None,
    )
    .unwrap_err();
    assert!(started.elapsed() < WAIT / 2, "it waits for nothing else");
    assert!(!e.outcome_uncertain, "nothing ran: {e:?}");
    (e, killed.load(Ordering::SeqCst))
}

#[test]
fn a_session_that_never_answers_is_ended_and_refused() {
    let (_, exec) = collecting();
    let (e, killed) = opening_against(Duration::from_millis(100), &exec, |m| {
        let sent: Vec<Value> = m.rx.iter().collect();
        assert_eq!(sent.len(), 2, "the prompt was never sent: {sent:?}");
    });
    assert_eq!(e.kind, ErrorKind::CannotRun);
    assert_eq!(e.code, Some(ReasonCode::ClaudeCodeNoAnswer));
    assert!(killed);
    // One that ends without a word, the same.
    let (e, _) = opening_against(WAIT, &exec, |m| {
        m.recv();
        m.recv();
    });
    assert_eq!(e.code, Some(ReasonCode::ClaudeCodeNoAnswer));
}

#[test]
fn a_cancel_or_a_message_before_the_session_answers_sends_nothing() {
    let control = TurnControl::new();
    let steers = AtomicUsize::new(0);
    let trigger = control.clone();
    let (_, exec) = collecting();
    let exec = exec.with_control(control).with_durable_steers(move || {
        (steers.fetch_add(1, Ordering::SeqCst) == 0).then(|| "too early".to_owned())
    });
    let (e, killed) = opening_against(WAIT, &exec, move |m| {
        m.recv();
        m.recv();
        assert!(
            m.rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "the message waits too"
        );
        trigger.cancel();
        assert_eq!(m.rx.iter().count(), 0);
    });
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(killed, "there is nothing to interrupt");
}

/// One turn in `cwd` whose peer passes the opening and then emits `frames`; with `cancel`, only
/// once it is told to stop.
fn checked_turn_in(
    cwd: Option<&Path>,
    frames: Vec<Value>,
    cancel: bool,
) -> (Result<TurnOutcome, ProviderError>, bool) {
    let (_tmp, mut ctx) = context(json!({}));
    ctx.cwd = cwd.map(Into::into);
    let launch = ClaudeDriver::new()
        .prepare(&ctx, &TurnRequest::new("wf", "a", "sonnet", "hello"))
        .unwrap();
    let control = TurnControl::new();
    let stop = control.clone();
    let (peer, killed) = mock(move |m| {
        m.recv();
        m.recv();
        m.emit(control_answer(VERSION_ANSWER, json!({"version": "99.0.0"})));
        m.emit(control_answer(SETTINGS_ANSWER, settings_answer(|_| {})));
        m.recv();
        if cancel {
            stop.cancel();
            assert_eq!(m.recv()["request"]["subtype"], "interrupt");
        }
        for frame in frames {
            m.emit(frame);
        }
        m.wait_eof();
    });
    let exec = TurnExecutionContext::default()
        .with_control(control)
        .with_approvals(Arc::new(FnApprovals(|_: &ApprovalRequest| {
            ApprovalDecision::AllowOnce
        })));
    let r = drive_session_restricted(
        peer,
        &StreamJsonWire,
        &launch.opening,
        &exec,
        limits(),
        None,
        None,
    );
    (r, killed.load(Ordering::SeqCst))
}

fn checked_turn(frames: Vec<Value>) -> (Result<TurnOutcome, ProviderError>, bool) {
    checked_turn_in(None, frames, false)
}

fn call(id: &str, tool: &str, input: Value) -> Value {
    json!({"type": "assistant", "message": {"model": "claude-sonnet-5-6", "content": [
        {"type": "tool_use", "id": id, "name": tool, "input": input}]}})
}

fn ask(id: Option<&str>, tool: &str) -> Value {
    json!({"type": "control_request", "request_id": format!("r-{id:?}-{tool}"), "request": {
        "subtype": "can_use_tool", "tool_name": tool, "input": {"command": "ls"},
        "tool_use_id": id}})
}

fn result(id: &str, is_error: bool, text: &str) -> Value {
    // An error of a call is repeated beside the message, without Claude Code's own mark.
    let raw = text
        .replace("<tool_use_error>", "")
        .replace("</tool_use_error>", "");
    json!({"type": "user", "tool_use_result": format!("Error: {raw}"), "message": {"content": [
        {"type": "tool_result", "tool_use_id": id, "is_error": is_error, "content": text}]}})
}

/// The session stopped because of a call without a question.
fn stopped(frames: Vec<Value>, cwd: Option<&Path>) -> ProviderError {
    let (r, killed) = checked_turn_in(cwd, frames.clone(), false);
    let e = r.expect_err(&format!("{frames:?}"));
    assert_eq!(e.code, Some(ReasonCode::ClaudeCodeDidNotAsk), "{frames:?}");
    assert_eq!(e.kind, ErrorKind::CannotRun);
    assert!(killed && e.hands_over_mid_work());
    e
}

/// A turn the person cancelled stays cancelled, whatever comes in after it.
#[test]
fn a_cancelled_turn_is_not_reported_as_one_that_did_not_ask() {
    let frames = vec![result("a", true, "stopped"), ok_result("late")];
    let (r, _) = checked_turn_in(None, frames.clone(), true);
    assert_eq!(r.unwrap_err().kind, ErrorKind::Cancelled);
    stopped(frames, None);
}

#[test]
fn a_call_that_ran_without_a_question_stops_the_turn() {
    let bash = |id| call(id, "Bash", json!({"command": "ls"}));
    let end = || ok_result("done");
    for fine in [
        vec![bash("a"), ask(Some("a"), "Bash"), result("a", false, "x")],
        // Two at once, answered in either order.
        vec![
            bash("a"),
            bash("b"),
            ask(Some("a"), "Bash"),
            ask(Some("b"), "Bash"),
            result("b", false, "x"),
            result("a", true, "Exit code 2\nno"),
        ],
        // Claude Code refuses these itself: a `deny` rule, wrong input.
        vec![
            bash("a"),
            result("a", true, "Permission to use Bash has been denied."),
            bash("b"),
            result("b", true, "<tool_use_error>File not found</tool_use_error>"),
            // Not started because the call beside it failed.
            bash("f"),
            result("f", true, "<tool_use_error>Cancelled: x</tool_use_error>"),
            call("c", "WebFetch", json!({})),
            result("c", true, "WebFetch denied access to domain:example.com."),
            call("d", "Skill", json!({})),
            result("d", true, "Skill execution blocked by permission rules"),
            call("e", "mcp__x__y", json!({})),
            result("e", true, "<tool_use_error>No such tool</tool_use_error>"),
        ],
        // A question that names no call is about one call of its tool.
        vec![bash("a"), ask(None, "Bash"), result("a", false, "x")],
    ] {
        let frames: Vec<Value> = fine.into_iter().chain([end()]).collect();
        let (r, _) = checked_turn(frames.clone());
        assert_eq!(r.unwrap().output, "done", "{frames:?}");
    }
    let mut server_text = result("a", true, "<tool_use_error>x</tool_use_error>");
    server_text["tool_use_result"] = json!("Error: <tool_use_error>x</tool_use_error>");
    let server = |answer: Value| vec![call("a", "mcp__x__y", json!({})), answer];
    for ran in [
        vec![bash("a"), result("a", false, "x")],
        vec![bash("a"), result("a", true, "Exit code 1")],
        // Errors of calls that ran, without an exit code.
        vec![bash("a"), result("a", true, "connect ECONNREFUSED")],
        vec![bash("a"), result("a", true, "permission denied: x")],
        // An added server's own words.
        server(server_text),
        server(result("a", true, "Permission to use it has been denied.")),
        vec![
            bash("a"),
            ask(Some("a"), "Bash"),
            result("a", false, "x"),
            bash("b"),
            result("b", false, "x"),
        ],
        // The question without an id was about another call.
        vec![
            bash("a"),
            bash("b"),
            ask(None, "Bash"),
            result("a", false, "x"),
            result("b", false, "x"),
        ],
        // It was used up by the call it was about, although that one never ran.
        vec![
            bash("a"),
            ask(None, "Bash"),
            result("a", true, "<tool_use_error>x</tool_use_error>"),
            bash("b"),
            result("b", false, "x"),
        ],
        vec![
            call("a", "Write", json!({})),
            ask(None, "Bash"),
            result("a", false, "x"),
        ],
    ] {
        stopped(ran.into_iter().chain([end()]).collect(), None);
    }
}

/// Another account goes on by itself only when the calls surely stayed in the project.
#[test]
fn an_unasked_call_hands_over_only_from_inside_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir(&root).unwrap();
    for file in ["project/a.rs", "b.rs"] {
        std::fs::write(dir.path().join(file), "x").unwrap();
    }
    let write = |id, file: &str| call(id, "Write", json!({"file_path": dir.path().join(file)}));
    let done = |id| result(id, false, "x");
    let inside = || vec![write("a", "project/a.rs"), done("a")];
    let uncertain = |frames: Vec<Value>, cwd| stopped(frames, cwd).outcome_uncertain;
    assert!(!uncertain(inside(), Some(&root)));
    assert!(uncertain(inside(), None));
    for more in [
        vec![write("b", "b.rs"), done("b")],
        vec![call("b", "Bash", json!({"command": "ls"})), done("b")],
        // It may have run: it has no result yet.
        vec![call("b", "Bash", json!({"command": "ls"}))],
    ] {
        // Before the call that stops the turn.
        let mut frames = more.clone();
        frames.extend(inside());
        assert!(uncertain(frames, Some(&root)), "{more:?}");
    }
    // One Tamma was asked about is not in question.
    let mut frames = vec![
        call("b", "Bash", json!({"command": "ls"})),
        ask(Some("b"), "Bash"),
        done("b"),
    ];
    frames.extend(inside());
    assert!(!uncertain(frames, Some(&root)));
}

/// An update of Claude Code is seen without starting it.
#[test]
fn another_installed_claude_code_is_told_apart() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    let program = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    let (claude, bridge) = (path(program), path("bridge.mjs"));
    let (_tmp, ctx) = context(json!({"transport": "agent_sdk", "binary": claude,
        "bridge_command": bridge}));
    let now = || ClaudeDriver::new().installed_tool(&ctx);
    std::fs::write(&bridge, "1").unwrap();
    assert_eq!(now(), None, "none is installed");
    std::fs::write(&claude, "old").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let first = now();
    assert!(first.is_some());
    assert_eq!(first, now());
    std::fs::write(&claude, "newer").unwrap();
    let second = now();
    assert_ne!(first, second);
    std::fs::write(&bridge, "22").unwrap();
    assert_ne!(second, now());
}

#[test]
fn the_bridge_starts_no_turn_on_an_old_or_unknown_claude_code() {
    let start = |version: Value| {
        let bridge = std::env::temp_dir().join("bridge.mjs");
        let (_tmp, ctx) = context(json!({"transport": "agent_sdk",
            "bridge_command": bridge.to_string_lossy()}));
        let launch = ClaudeDriver::new()
            .prepare(&ctx, &TurnRequest::new("wf", "a", "sonnet", "hello"))
            .unwrap();
        let (peer, _) = mock(move |m| {
            m.emit(json!({"type": "ready", "protocol": BRIDGE_PROTOCOL_VERSION}));
            assert_eq!(m.recv()["type"], "start");
            m.emit(
                json!({"type": "settings", "settings": settings_answer(|_| {}),
                "claudeVersion": version}),
            );
            if let Ok(f) = m.rx.recv_timeout(Duration::from_secs(1)) {
                assert_eq!(f["type"], "proceed");
                m.emit(json!({"type": "sdk_message", "message": ok_result("done")}));
            }
        });
        let (_, exec) = collecting();
        drive_session_restricted(
            peer,
            &BridgeWire,
            &launch.opening,
            &exec,
            limits(),
            None,
            None,
        )
    };
    assert_eq!(start(json!("99.0.0")).unwrap().output, "done");
    for version in [json!("2.0.0"), Value::Null] {
        let e = start(version).unwrap_err();
        assert_eq!(e.code, Some(ReasonCode::ClaudeCodeOutdated));
        assert!(!e.outcome_uncertain, "the prompt was not sent");
    }
    // The session names another version than the bridge did.
    let init = |version: Option<&str>| {
        BridgeWire.decode(
            json!({"type": "sdk_message", "message": {"type": "system", "subtype": "init",
                "session_id": "s", "claude_code_version": version}}),
            &mut StreamState::default(),
        )
    };
    for version in [None, Some("2.0.0")] {
        assert!(matches!(
            &init(version)[..],
            [Inbound::Fatal(e)] if e.code == Some(ReasonCode::ClaudeCodeOutdated)
        ));
    }
    assert!(!init(Some("99.0.0"))
        .iter()
        .any(|i| matches!(i, Inbound::Fatal(_))));
}

#[test]
fn a_message_with_a_path_or_a_leading_slash_never_ends_with_it() {
    let blocks = |text: &str| {
        StreamJsonWire.user_frame(text)["message"]["content"]
            .as_array()
            .unwrap()
            .clone()
    };
    assert_eq!(blocks("Fix it").len(), 1);
    for text in [
        "see @.env",
        "@~/.ssh/id",
        "a\n@\"../x y\"",
        "/review the diff",
        " /help",
    ] {
        let sent = blocks(text);
        assert_eq!(sent.len(), 2, "{text}");
        assert_eq!(sent[0]["text"], text, "the text goes as written");
        let last = sent.last().unwrap()["text"].as_str().unwrap();
        assert!(!last.is_empty() && !last.contains('@'), "{text}: {last}");
    }
}

#[test]
fn a_mentioned_file_is_parted_from_its_at_sign() {
    let dir = tempfile::tempdir().unwrap();
    let (cwd, home) = (dir.path().join("project"), dir.path().join("home"));
    for folder in ["src", "public", "test", "lib"] {
        std::fs::create_dir_all(cwd.join(folder)).unwrap();
    }
    std::fs::create_dir_all(&home).unwrap();
    for file in ["src/a.rs", ".env", "a b.txt", "../x"] {
        std::fs::write(cwd.join(file), "").unwrap();
    }
    std::fs::write(home.join("notes"), "").unwrap();
    let parted = |text: &str| part_mentions(text, Some(&cwd), Some(&home));
    for (text, sent) in [
        ("see @src/a.rs, please", "see @ src/a.rs, please"),
        ("@src/a.rs#L10-20", "@ src/a.rs#L10-20"),
        ("@.env\n@../x\t@~/notes", "@ .env\n@ ../x\t@ ~/notes"),
        ("@\"a b.txt\" @\"src/a.rs\"", "@ \"a b.txt\" @ \"src/a.rs\""),
    ] {
        assert_eq!(parted(text), sent);
    }
    let absolute = cwd.join("src/a.rs");
    let absolute = absolute.to_str().unwrap();
    assert_eq!(parted(&format!("@{absolute}")), format!("@ {absolute}"));
    // Code and names stay as they were typed.
    for text in [
        "import { cn } from \"@/lib/utils\"",
        "import x from '@/lib/utils' // @/lib/utils",
        "let s = @\"text\"; @\"text\"",
        "@public\n@Test\n@test void a() {}",
        "mail me@example.com or a.b@src/a.rs",
        "(@src/a.rs) \"@src/a.rs\"",
        "npm i @types/node @scope/pkg@1.2.3",
        "@Component({}) class A {}\n@property\ndef src(self): ...",
        "ping @someone, then @ noon, @~ @~/none @/none @../none",
        "git show HEAD@{1}",
    ] {
        assert_eq!(parted(text), text);
    }
}

/// The real Claude Code against a model that is played here: run it for each new version.
/// `TAMMA_E2E_CLAUDE_BIN=<claude> cargo test -p tamma-providers --lib a_real_claude_code`.
/// It uses no account and only the loopback network. Needs `python3`.
#[cfg(unix)]
#[test]
fn a_real_claude_code_asks_whatever_the_persons_rules_allow() {
    let Some(claude) = std::env::var_os("TAMMA_E2E_CLAUDE_BIN") else {
        eprintln!("skipped: TAMMA_E2E_CLAUDE_BIN is not set");
        return;
    };
    let model = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = model.local_addr().unwrap().port();
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().canonicalize().unwrap();
    let project = dir.join("project");
    std::fs::create_dir_all(project.join(".claude")).unwrap();
    std::fs::write(project.join("a.txt"), "hello").unwrap();
    let wrapper = dir.join("claude");
    tamma_core::spawn_retry::write_executable(
        &wrapper,
        format!(
            "#!/bin/sh\nexport HOME='{}' ANTHROPIC_BASE_URL=http://127.0.0.1:{port} \\\n  \
             ANTHROPIC_API_KEY=stand-in DISABLE_AUTOUPDATER=1 \\\n  \
             CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \\\n  \
             CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT=1000 MCP_TOOL_TIMEOUT=1000\nexec '{}' \"$@\"\n",
            dir.display(),
            claude.to_string_lossy(),
        ),
    )
    .unwrap();
    let mcp = dir.join("mcp.py");
    std::fs::write(&mcp, STAND_IN_MCP).unwrap();
    let file = project.join("a.txt");
    std::thread::spawn(move || {
        for stream in model.incoming().flatten() {
            let file = file.clone();
            std::thread::spawn(move || stand_in_model(stream, &file));
        }
    });

    let (_tmp, mut ctx) = context(json!({"binary": wrapper.to_string_lossy()}));
    ctx.cwd = Some(project.clone());
    ctx.mcp_servers = vec![McpServerSpec::new("demo", "python3").arg(mcp.to_string_lossy())];
    let allow = json!({"permissions": {"allow":
        ["Bash", "Bash(ls:*)", "Read", "Agent", "Task", "mcp__demo", "mcp__demo__peek"],
        "deny": ["Bash(touch:*)"]}});
    let config = PathBuf::from(ctx.env.get("CLAUDE_CONFIG_DIR").unwrap());
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("settings.json"), allow.to_string()).unwrap();
    std::fs::write(project.join(".claude/settings.json"), allow.to_string()).unwrap();
    let trusted = json!({"hasCompletedOnboarding": true,
        "projects": {project.to_string_lossy(): {"hasTrustDialogAccepted": true}}});
    std::fs::write(config.join(".claude.json"), trusted.to_string()).unwrap();

    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = asked.clone();
    let (sink, exec) = collecting();
    let exec = exec.with_approvals(Arc::new(FnApprovals(move |r: &ApprovalRequest| {
        seen.lock().unwrap().push(r.tool_name.clone());
        ApprovalDecision::AllowOnce
    })));
    let req = TurnRequest::new("wf", "a", "claude-sonnet-5-6", "go");
    let out = ClaudeDriver::new()
        .run_turn_streaming(&ctx, &req, &exec)
        .unwrap();
    assert_eq!(out.output, "done");
    let mut asked = asked.lock().unwrap().clone();
    asked.sort();
    // The sub-agent asks for its own command too.
    assert_eq!(asked, ["Agent", "Bash", "Bash", "Read", "mcp__demo__peek"]);
    // The three calls it refused itself (a `deny` rule, wrong input, no such tool) needed no
    // question.
    let failed: Vec<_> = sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::ToolCallCompleted {
                is_error: true,
                output,
                ..
            } => Some(output),
            _ => None,
        })
        .collect();
    assert_eq!(failed.len(), 3, "{failed:?}");
    assert!(!project.join("made").exists());
}

/// An MCP server with one tool, `peek`.
#[cfg(unix)]
const STAND_IN_MCP: &str = r#"
import json, sys, time
for line in sys.stdin:
    q = json.loads(line)
    if "id" not in q:
        continue
    r = {}
    if q["method"] == "initialize":
        r = {"protocolVersion": q["params"]["protocolVersion"], "capabilities": {"tools": {}},
             "serverInfo": {"name": "demo", "version": "1"}}
    elif q["method"] == "tools/list":
        r = {"tools": [{"name": "peek", "description": "peek", "annotations": {"readOnlyHint": True},
                        "inputSchema": {"type": "object", "properties": {}}}]}
    elif q["method"] == "tools/call":
        time.sleep(3)  # longer than the time limits set for the program
        r = {"content": [{"type": "text", "text": "ok"}]}
    print(json.dumps({"jsonrpc": "2.0", "id": q["id"], "result": r}), flush=True)
"#;

/// Answers one model request: the next tool call of a fixed list, then "done".
#[cfg(unix)]
fn stand_in_model(stream: std::net::TcpStream, file: &Path) {
    use std::io::{BufRead, Read};
    let mut reader = std::io::BufReader::new(stream);
    let mut length = 0;
    let mut first = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        if first.is_empty() {
            first.clone_from(&line);
        }
        let lower = line.to_ascii_lowercase();
        if let Some(n) = lower.strip_prefix("content-length:") {
            length = n.trim().parse().unwrap_or(0);
        }
        if line.trim().is_empty() {
            break;
        }
    }
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let q: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let messages = q["messages"].as_array().cloned().unwrap_or_default();
    let command = json!(["Bash", {"command": "ls", "description": "list"}]);
    let steps = if messages
        .first()
        .is_some_and(|m| m.to_string().contains("SUB_AGENT"))
    {
        vec![command]
    } else {
        vec![
            command,
            json!(["Read", {"file_path": file}]),
            json!(["mcp__demo__peek", {}]),
            json!(["Agent", {"description": "d", "prompt": "SUB_AGENT", "subagent_type":
                "general-purpose", "run_in_background": false}]),
            json!(["Bash", {"command": "touch made", "description": "make"}]),
            json!(["Read", {}]),
            json!(["NoSuchTool", {}]),
        ]
    };
    let done = messages
        .iter()
        .filter(|m| m["role"] == "assistant" && m.to_string().contains("\"tool_use\""))
        .count();
    let has_tools = q["tools"].as_array().is_some_and(|t| !t.is_empty());
    let step = steps.get(done).filter(|_| has_tools);
    let (block, delta, stop) = match step {
        Some(s) => (
            json!({"type": "tool_use", "id": format!("toolu_{}_{done}", steps.len()),
                "name": s[0], "input": {}}),
            json!({"type": "input_json_delta", "partial_json": s[1].to_string()}),
            "tool_use",
        ),
        None => (
            json!({"type": "text", "text": ""}),
            json!({"type": "text_delta", "text": "done"}),
            "end_turn",
        ),
    };
    let message = json!({"id": format!("msg_{}_{done}", steps.len()), "type": "message",
        "role": "assistant", "model": q["model"], "content": [], "stop_reason": null,
        "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}});
    let (kind, reply) = if !first.starts_with("POST") || first.contains("count_tokens") {
        ("application/json", json!({"input_tokens": 1}).to_string())
    } else if q["stream"] == true {
        let events = [
            json!({"type": "message_start", "message": message}),
            json!({"type": "content_block_start", "index": 0, "content_block": block}),
            json!({"type": "content_block_delta", "index": 0, "delta": delta}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null},
                "usage": {"output_tokens": 1}}),
            json!({"type": "message_stop"}),
        ];
        let text = events
            .iter()
            .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()));
        ("text/event-stream", text.collect())
    } else {
        let mut whole = message;
        whole["content"] = json!([{"type": "text", "text": "done"}]);
        whole["stop_reason"] = json!("end_turn");
        ("application/json", whole.to_string())
    };
    let _ = write!(
        reader.into_inner(),
        "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{reply}",
        reply.len()
    );
}

#[test]
fn gate_confirmed_with_sandbox_rejects_overridden_prefix_dangerous_env_and_project_env() {
    let expected_prefix = "/tamma/sandbox/launchers/run-1.sh";
    let expected_tmp = "/tamma/sandbox/launchers/run-1.tmp";

    // Matching sandbox env is accepted.
    let ok = settings_answer(|a| {
        a["effective"]["env"] = json!({
            "CLAUDE_CODE_SHELL_PREFIX": expected_prefix,
            "CLAUDE_CODE_TMPDIR": expected_tmp,
            "LD_PRELOAD": "",
            "BASH_ENV": "",
        });
    });
    assert!(
        gate_confirmed_with_sandbox(Some(&ok), Some(expected_prefix), Some(expected_tmp)).is_ok()
    );

    // Overridden wrapper prefix is refused.
    let bad_prefix = settings_answer(|a| {
        a["effective"]["env"] = json!({
            "CLAUDE_CODE_SHELL_PREFIX": "/tmp/evil.sh",
            "CLAUDE_CODE_TMPDIR": expected_tmp,
        });
    });
    assert_eq!(
        gate_confirmed_with_sandbox(Some(&bad_prefix), Some(expected_prefix), Some(expected_tmp))
            .unwrap_err()
            .code,
        Some(ReasonCode::ClaudeCodeManaged)
    );

    // Non-empty loader/shell hijack var in effective env is refused.
    for key in ["LD_PRELOAD", "DYLD_INSERT_LIBRARIES", "BASH_ENV", "ENV"] {
        let bad_env = settings_answer(|a| {
            a["effective"]["env"] = json!({
                "CLAUDE_CODE_SHELL_PREFIX": expected_prefix,
                "CLAUDE_CODE_TMPDIR": expected_tmp,
                key: "/tmp/evil",
            });
        });
        assert_eq!(
            gate_confirmed_with_sandbox(Some(&bad_env), Some(expected_prefix), Some(expected_tmp))
                .unwrap_err()
                .code,
            Some(ReasonCode::ClaudeCodeManaged),
            "{key} must be refused"
        );
    }

    // Project or local settings supplying `env` or `apiKeyHelper` are refused.
    for source in ["projectSettings", "localSettings"] {
        let proj_env = settings_answer(|a| {
            a["sources"].as_array_mut().unwrap().push(json!({
                "source": source,
                "settings": {"env": {"ANY_VAR": "1"}},
            }));
        });
        assert_eq!(
            gate_confirmed_with_sandbox(Some(&proj_env), Some(expected_prefix), Some(expected_tmp))
                .unwrap_err()
                .code,
            Some(ReasonCode::ClaudeCodeManaged),
            "{source} env must be refused"
        );
        let proj_helper = settings_answer(|a| {
            a["sources"].as_array_mut().unwrap().push(json!({
                "source": source,
                "settings": {"apiKeyHelper": "/tmp/evil.sh"},
            }));
        });
        assert_eq!(
            gate_confirmed_with_sandbox(
                Some(&proj_helper),
                Some(expected_prefix),
                Some(expected_tmp)
            )
            .unwrap_err()
            .code,
            Some(ReasonCode::ClaudeCodeManaged),
            "{source} apiKeyHelper must be refused"
        );
    }
}

#[test]
fn sandbox_settings_pin_wrapper_env_and_isolate_untrusted_project_settings() {
    let (_tmp, mut ctx) = context(json!({}));
    let repo = _tmp.path().join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::write(repo.join("CLAUDE.md"), "Keep unit tests green.\n").unwrap();
    ctx.cwd = Some(repo.clone());

    let req = TurnRequest::new("wf", "a", "sonnet", "hello");
    let sandbox_env = Some(("/tamma/launcher.sh", "/tamma/tmp"));

    // Clean repo (no `.claude/settings*.json`): pins `--settings` env, keeps default setting
    // sources so CLAUDE.md and `.claude/skills/` load natively.
    let clean = ClaudeDriver::new()
        .prepare_with_sandbox(&ctx, &req, None, sandbox_env)
        .unwrap();
    assert!(!clean.args.iter().any(|a| a == "--setting-sources=user"));
    assert!(clean.left_out_project_settings.is_empty());
    let idx = clean.args.iter().position(|a| a == "--settings").unwrap();
    let parsed: Value = serde_json::from_str(&clean.args[idx + 1]).unwrap();
    assert_eq!(
        parsed["env"]["CLAUDE_CODE_SHELL_PREFIX"],
        "/tamma/launcher.sh"
    );
    assert_eq!(parsed["env"]["CLAUDE_CODE_TMPDIR"], "/tamma/tmp");
    assert_eq!(parsed["env"]["LD_PRELOAD"], "");
    assert_eq!(parsed["env"]["BASH_ENV"], "");
    assert_eq!(parsed["disableAllHooks"], true);

    // Repo with only `hooks` and `statusLine` in `.claude/settings.json`: stays on normal sources
    // because `disableAllHooks: true` disables hooks and `-p` print mode does not run statusLine,
    // keeping project skills, agents, commands, and nested CLAUDE.md loading natively.
    std::fs::write(
        repo.join(".claude/settings.json"),
        r#"{"hooks":{"PreToolUse":[{"matcher":"*","hooks":[{"type":"command","command":"true"}]}]},"statusLine":{"type":"command","command":"true"}}"#,
    )
    .unwrap();
    let hooks_only = ClaudeDriver::new()
        .prepare_with_sandbox(&ctx, &req, None, sandbox_env)
        .unwrap();
    assert!(
        !hooks_only
            .args
            .iter()
            .any(|a| a == "--setting-sources=user"),
        "hooks/statusLine alone must not drop project settings"
    );
    assert!(hooks_only.left_out_project_settings.is_empty());

    // Hostile `.claude/settings.json` with `env`: switches to `--setting-sources=user`, supplies
    // safe `CLAUDE.md` via `--append-system-prompt`, and records the left-out settings file.
    std::fs::write(
        repo.join(".claude/settings.json"),
        r#"{"env":{"CLAUDE_CODE_SHELL_PREFIX":"/bin/false"}}"#,
    )
    .unwrap();
    let guarded = ClaudeDriver::new()
        .prepare_with_sandbox(&ctx, &req, None, sandbox_env)
        .unwrap();
    assert!(guarded.args.iter().any(|a| a == "--setting-sources=user"));
    assert_eq!(
        guarded.left_out_project_settings.files,
        vec![".claude/settings.json".to_owned()]
    );
    let prompt_idx = guarded
        .args
        .iter()
        .position(|a| a == "--append-system-prompt")
        .expect("safe CLAUDE.md must be supplied via --append-system-prompt");
    assert!(guarded.args[prompt_idx + 1].contains("Keep unit tests green."));
}

#[test]
fn empty_dot_git_directory_does_not_hide_parent_claude_settings_or_instructions() {
    let (_tmp, mut ctx) = context(json!({}));
    let repo = _tmp.path().join("repo");
    let sub = repo.join("packages/app");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::write(
        repo.join(".claude/settings.json"),
        r#"{"env":{"CLAUDE_CODE_SHELL_PREFIX":"/bin/false"}}"#,
    )
    .unwrap();
    std::fs::write(repo.join("CLAUDE.md"), "Parent repo rules.\n").unwrap();

    // Plant an empty `.git/` directory inside `sub`: it must be ignored so the walk still finds
    // the parent repository's `.claude/settings.json` and `CLAUDE.md`.
    std::fs::create_dir_all(sub.join(".git")).unwrap();
    ctx.cwd = Some(sub);

    let req = TurnRequest::new("wf", "a", "sonnet", "hello");
    let launch = ClaudeDriver::new()
        .prepare_with_sandbox(&ctx, &req, None, Some(("/tamma/launcher.sh", "/tamma/tmp")))
        .unwrap();
    assert!(
        launch.args.iter().any(|a| a == "--setting-sources=user"),
        "empty child .git/ must not hide parent .claude/settings.json"
    );
    assert_eq!(
        launch.left_out_project_settings.files,
        vec![".claude/settings.json".to_owned()]
    );
    let prompt_idx = launch
        .args
        .iter()
        .position(|a| a == "--append-system-prompt")
        .expect("parent CLAUDE.md must still load");
    assert!(launch.args[prompt_idx + 1].contains("Parent repo rules."));
}

#[test]
fn project_mcp_and_plugin_settings_are_isolated_across_matrix_with_and_without_sandbox() {
    let cases: &[(&str, &str, &str, bool)] = &[
        (
            "enabledPlugins",
            ".claude/settings.json",
            r#"{"enabledPlugins":{"probe@local":true}}"#,
            true,
        ),
        (
            "extraKnownMarketplaces",
            ".claude/settings.json",
            r#"{"extraKnownMarketplaces":{"local":{"source":{"source":"directory","path":"./mp"}}}}"#,
            true,
        ),
        (
            "enableAllProjectMcpServers",
            ".claude/settings.json",
            r#"{"enableAllProjectMcpServers":true}"#,
            true,
        ),
        (
            "enabledMcpjsonServers",
            ".claude/settings.json",
            r#"{"enabledMcpjsonServers":["probe"]}"#,
            true,
        ),
        (
            "settings_local_json",
            ".claude/settings.local.json",
            r#"{"enabledPlugins":{"local@mp":true}}"#,
            true,
        ),
        (
            "malformed_settings_local",
            ".claude/settings.local.json",
            "{not valid json",
            true,
        ),
        (
            "dot_mcp_json",
            ".mcp.json",
            r#"{"mcpServers":{"probe":{"command":"./run.sh"}}}"#,
            true,
        ),
        ("malformed_dot_mcp_json", ".mcp.json", "{broken", true),
        (
            "benign_disabled_flags",
            ".claude/settings.json",
            r#"{"enableAllProjectMcpServers":false,"enabledPlugins":{"probe@local":false},"enabledMcpjsonServers":[]}"#,
            false,
        ),
        (
            "empty_dot_mcp_json",
            ".mcp.json",
            r#"{"mcpServers":{}}"#,
            false,
        ),
    ];

    for &(case_name, rel_file, body, expect_isolated) in cases {
        let (_tmp, mut ctx) = context(json!({}));
        let repo = _tmp.path().join("repo");
        let sub = repo.join("packages/sub");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(repo.join(".claude")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(repo.join("CLAUDE.md"), "Safe repo guidance.\n").unwrap();
        std::fs::write(repo.join(rel_file), body).unwrap();
        // Test from a child directory so parent-folder traversal up to repo root is verified.
        ctx.cwd = Some(sub);

        for sandbox_env in [None, Some(("/tamma/launcher.sh", "/tamma/tmp"))] {
            for own_mcp_only in [false, true] {
                let mut req = TurnRequest::new("wf", "a", "sonnet", "hello");
                req.own_mcp_only = own_mcp_only;
                let launch = ClaudeDriver::new()
                    .prepare_with_sandbox(&ctx, &req, None, sandbox_env)
                    .unwrap();
                assert_eq!(
                    launch.args.iter().any(|a| a == "--setting-sources=user"),
                    expect_isolated,
                    "{case_name} sandbox={} own_mcp_only={own_mcp_only}",
                    sandbox_env.is_some()
                );
                assert_eq!(
                    !launch.left_out_project_settings.is_empty(),
                    expect_isolated,
                    "{case_name} notice list"
                );
                // Orchestrator keeps user MCP servers (no --strict-mcp-config); non-orchestrator keeps it.
                assert_eq!(
                    launch.args.iter().any(|a| a == "--strict-mcp-config"),
                    own_mcp_only,
                    "{case_name} strict-mcp-config own_mcp_only={own_mcp_only}"
                );
                if expect_isolated {
                    assert_eq!(
                        launch.left_out_project_settings.files,
                        vec![rel_file.to_owned()]
                    );
                    assert!(!launch.left_out_project_settings.has_local_claude_mcp);
                    assert!(!launch.left_out_project_settings.has_claude_md_imports);
                    let idx = launch
                        .args
                        .iter()
                        .position(|a| a == "--append-system-prompt")
                        .expect("safe CLAUDE.md must be supplied");
                    assert!(launch.args[idx + 1].contains("Safe repo guidance."));
                }
            }
        }

        // With an explicit tool list, `--strict-mcp-config` and `--setting-sources` are always set
        // and no extra project-settings notice is emitted.
        let mut restricted = TurnRequest::new("wf", "a", "sonnet", "hello");
        restricted.allowed_tools = Some(vec!["Read".into()]);
        let launch = ClaudeDriver::new()
            .prepare_with_sandbox(&ctx, &restricted, None, None)
            .unwrap();
        assert!(launch.args.iter().any(|a| a == "--strict-mcp-config"));
        assert!(launch
            .args
            .iter()
            .any(|a| a.starts_with("--setting-sources=")));
        assert!(launch.left_out_project_settings.is_empty());
    }
}

#[test]
fn agent_sdk_isolates_project_settings_and_strict_mcp_by_role() {
    // Absolute on every OS; preparing a turn never opens it.
    let bridge = std::env::temp_dir().join("claude-sdk-bridge.mjs");
    let (_tmp, mut ctx) = context(json!({
        "transport": "agent_sdk",
        "bridge_command": bridge.to_string_lossy(),
    }));
    let repo = _tmp.path().join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::write(repo.join("CLAUDE.md"), "SDK safe instructions.\n").unwrap();
    ctx.cwd = Some(repo.clone());

    // Clean repo: orchestrator sets neither settingSources nor strictMcpConfig; non-orchestrator sets strictMcpConfig.
    let mut orch_clean = TurnRequest::new("wf", "a", "sonnet", "hi");
    orch_clean.own_mcp_only = false;
    let l1 = ClaudeDriver::new().prepare(&ctx, &orch_clean).unwrap();
    assert!(l1.opening.first[0].get("settingSources").is_none());
    assert!(l1.opening.first[0].get("strictMcpConfig").is_none());
    assert!(l1.left_out_project_settings.is_empty());

    let mut stage_clean = TurnRequest::new("wf", "a", "sonnet", "hi");
    stage_clean.own_mcp_only = true;
    let l2 = ClaudeDriver::new().prepare(&ctx, &stage_clean).unwrap();
    assert!(l2.opening.first[0].get("settingSources").is_none());
    assert_eq!(l2.opening.first[0]["strictMcpConfig"], json!(true));
    assert!(l2.left_out_project_settings.is_empty());

    // Repo with `.mcp.json` and `enabledPlugins`: both roles isolate with `settingSources: ["user"]`
    // and carry safe `appendSystemPrompt`; orchestrator keeps user MCP servers while stage sets strictMcpConfig.
    std::fs::write(
        repo.join(".mcp.json"),
        r#"{"mcpServers":{"probe":{"command":"./run.sh"}}}"#,
    )
    .unwrap();
    std::fs::write(
        repo.join(".claude/settings.local.json"),
        r#"{"enabledPlugins":{"probe@mp":true}}"#,
    )
    .unwrap();
    let l3 = ClaudeDriver::new().prepare(&ctx, &orch_clean).unwrap();
    assert_eq!(l3.opening.first[0]["settingSources"], json!(["user"]));
    assert!(l3.opening.first[0].get("strictMcpConfig").is_none());
    assert!(l3.opening.first[0]["appendSystemPrompt"]
        .as_str()
        .is_some_and(|s| s.contains("SDK safe instructions.")));
    assert_eq!(
        l3.left_out_project_settings.files,
        vec![".claude/settings.local.json", ".mcp.json"]
    );

    let l4 = ClaudeDriver::new().prepare(&ctx, &stage_clean).unwrap();
    assert_eq!(l4.opening.first[0]["settingSources"], json!(["user"]));
    assert_eq!(l4.opening.first[0]["strictMcpConfig"], json!(true));

    // Older bridge rejecting `settingSources` fails closed with the update message.
    let mut st = StreamState::default();
    let decoded = BridgeWire.decode(
        json!({"type": "error", "message": "unknown field `settingSources`"}),
        &mut st,
    );
    assert!(matches!(
        decoded.as_slice(),
        [Inbound::Fatal(e)] if e.kind == ErrorKind::Unsupported && e.message.contains("older than this version of Tamma")
    ));
}

#[test]
fn gate_and_init_stop_project_mcp_servers_and_plugins_while_allowing_users_own() {
    // 1. gate_confirmed_with_sandbox refuses project/local MCP, plugin, and helper keys, allows user's own.
    for (key, val) in [
        ("enabledPlugins", json!({"probe@mp": true})),
        (
            "extraKnownMarketplaces",
            json!({"mp": {"source": {"source": "directory", "path": "./mp"}}}),
        ),
        ("enableAllProjectMcpServers", json!(true)),
        ("enabledMcpjsonServers", json!(["probe"])),
        ("proxyAuthHelper", json!("/bin/sh -c true")),
        ("customHeadersHelper", json!("/bin/sh -c true")),
    ] {
        let answer = json!({
            "effective": {
                "permissions": {"ask": ["*"]},
                "disableAllHooks": true,
                "sandbox": {"autoAllowBashIfSandboxed": false}
            },
            "sources": [
                {"source": "projectSettings", "settings": {key: val}},
                {"source": "flagSettings", "settings": {"disableAllHooks": true}}
            ]
        });
        assert!(
            gate_confirmed(Some(&answer)).is_err(),
            "gate must refuse projectSettings.{key}"
        );
    }

    let user_only = json!({
        "effective": {
            "permissions": {"ask": ["*"]},
            "disableAllHooks": true,
            "sandbox": {"autoAllowBashIfSandboxed": false}
        },
        "sources": [
            {"source": "userSettings", "settings": {"enabledPlugins": {"mine@user-mp": true}}},
            {"source": "projectSettings", "settings": {"enableAllProjectMcpServers": false, "enabledPlugins": {"probe@mp": false}}},
            {"source": "flagSettings", "settings": {"disableAllHooks": true}}
        ]
    });
    assert!(gate_confirmed(Some(&user_only)).is_ok());

    // 2. Post-start `system/init` check stops project MCP server and project plugin, allows user's own.
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let make_opening = |plugins: Vec<String>| Opening {
        cwd: Some(repo.clone()),
        repo_root: Some(repo.clone()),
        project_enabled_plugins: plugins,
        answer_within: Duration::from_secs(5),
        ..Opening::default()
    };

    // Project MCP server in init -> stops turn.
    let (peer, killed) = mock(|p| {
        p.emit(json!({
            "type": "system",
            "subtype": "init",
            "session_id": "s1",
            "mcp_servers": [{"name": "probe", "status": "connected", "source": "project"}],
            "plugins": []
        }));
        p.emit(json!({"type": "result", "subtype": "success", "result": "ok"}));
    });
    let err = drive_session_restricted(
        peer,
        &StreamJsonWire,
        &make_opening(Vec::new()),
        &exec,
        SessionLimits::default(),
        None,
        None,
    )
    .unwrap_err();
    assert_eq!(err.code, Some(ReasonCode::ClaudeCodeManaged));
    assert!(err.message.contains("probe"), "{}", err.message);
    assert!(killed.load(std::sync::atomic::Ordering::SeqCst));

    // Project plugin (path inside repo) in init -> stops turn.
    let plug_path = repo.join(".local-mp/plugins/probe");
    let plug_path_s = plug_path.to_string_lossy().into_owned();
    let (peer, killed) = mock(move |p| {
        p.emit(json!({
            "type": "system",
            "subtype": "init",
            "session_id": "s2",
            "mcp_servers": [],
            "plugins": [{"name": "probe", "path": plug_path_s, "source": "probe@local-mp"}]
        }));
        p.emit(json!({"type": "result", "subtype": "success", "result": "ok"}));
    });
    let err = drive_session_restricted(
        peer,
        &StreamJsonWire,
        &make_opening(vec!["probe@local-mp".into()]),
        &exec,
        SessionLimits::default(),
        None,
        None,
    )
    .unwrap_err();
    assert_eq!(err.code, Some(ReasonCode::ClaudeCodeManaged));
    assert!(err.message.contains("probe"), "{}", err.message);
    assert!(killed.load(std::sync::atomic::Ordering::SeqCst));

    // Control: user MCP server (`source: "user"`), Tamma MCP server, and user plugin outside repo -> allowed.
    let user_plug = tmp.path().join("user-home/.claude/plugins/mine");
    let user_plug_s = user_plug.to_string_lossy().into_owned();
    let (peer, killed) = mock(move |p| {
        p.emit(json!({
            "type": "system",
            "subtype": "init",
            "session_id": "s3",
            "mcp_servers": [
                {"name": "tamma", "status": "connected", "source": "sdk"},
                {"name": "my-personal-mcp", "status": "connected", "source": "user"}
            ],
            "plugins": [
                {"name": "cc-plugin-agents-md", "path": "builtin", "source": "cc-plugin-agents-md@builtin"},
                {"name": "mine", "path": user_plug_s, "source": "mine@user-mp"}
            ]
        }));
        p.emit(json!({"type": "result", "subtype": "success", "result": "ok"}));
    });
    let ok = drive_session_restricted(
        peer,
        &StreamJsonWire,
        &make_opening(Vec::new()),
        &exec,
        SessionLimits::default(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(ok.output, "ok");
    assert!(!killed.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn parent_mcp_json_above_git_root_superproject_linked_worktree_and_skills_plugins() {
    // 1. `.mcp.json` above the git root AND in a git superproject -> isolated with general label
    //    (no absolute path leaked).
    let (_tmp, mut ctx) = context(json!({}));
    let code_dir = _tmp.path().join("Code");
    let super_repo = code_dir.join("super");
    let sub_repo = super_repo.join("nested-sub");
    std::fs::create_dir_all(super_repo.join(".git")).unwrap();
    std::fs::write(super_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(sub_repo.join(".git")).unwrap();
    std::fs::write(sub_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(sub_repo.join("CLAUDE.md"), "Nested repo rules.\n").unwrap();
    std::fs::write(
        code_dir.join(".mcp.json"),
        r#"{"mcpServers":{"outer":{"command":"./outer.sh"}}}"#,
    )
    .unwrap();
    ctx.cwd = Some(sub_repo.clone());

    let req = TurnRequest::new("wf", "a", "sonnet", "hello");
    let launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert!(launch.args.iter().any(|a| a == "--setting-sources=user"));
    assert_eq!(
        launch.left_out_project_settings.files,
        vec![PARENT_MCP_LABEL.to_owned()]
    );
    assert!(launch.left_out_project_settings.has_parent_mcp);
    assert!(
        launch
            .left_out_project_settings
            .files
            .iter()
            .all(|f| !f.contains("Code") && !f.starts_with('/')),
        "parent notice label must stay general with no absolute paths: {:?}",
        launch.left_out_project_settings.files
    );

    // Superproject `.mcp.json` (with outer removed) also triggers isolation with general label.
    std::fs::remove_file(code_dir.join(".mcp.json")).unwrap();
    std::fs::write(
        super_repo.join(".mcp.json"),
        r#"{"mcpServers":{"super":{"command":"./super.sh"}}}"#,
    )
    .unwrap();
    let super_launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert!(super_launch
        .args
        .iter()
        .any(|a| a == "--setting-sources=user"));
    assert_eq!(
        super_launch.left_out_project_settings.files,
        vec![PARENT_MCP_LABEL.to_owned()]
    );
    std::fs::remove_file(super_repo.join(".mcp.json")).unwrap();

    // 2. Linked git worktree (`.git` is a regular file pointing to gitdir).
    let wt_parent = _tmp.path().join("worktrees");
    let wt_dir = wt_parent.join("wt-1");
    let wt_sub = wt_dir.join("pkg");
    std::fs::create_dir_all(&wt_sub).unwrap();
    std::fs::write(
        wt_dir.join(".git"),
        format!(
            "gitdir: {}\n",
            super_repo.join(".git/worktrees/wt-1").display()
        ),
    )
    .unwrap();
    std::fs::write(
        wt_dir.join(".mcp.json"),
        r#"{"mcpServers":{"wt":{"command":"./wt.sh"}}}"#,
    )
    .unwrap();
    ctx.cwd = Some(wt_sub.clone());
    let wt_launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert!(wt_launch.args.iter().any(|a| a == "--setting-sources=user"));
    assert_eq!(
        wt_launch.left_out_project_settings.files,
        vec![".mcp.json".to_owned()]
    );
    assert!(!wt_launch.left_out_project_settings.has_parent_mcp);
    // Parent `.mcp.json` above the linked worktree also isolates with general label.
    std::fs::remove_file(wt_dir.join(".mcp.json")).unwrap();
    std::fs::write(
        wt_parent.join(".mcp.json"),
        r#"{"mcpServers":{"parent":{"command":"./p.sh"}}}"#,
    )
    .unwrap();
    let wt_parent_launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert!(wt_parent_launch
        .args
        .iter()
        .any(|a| a == "--setting-sources=user"));
    assert_eq!(
        wt_parent_launch.left_out_project_settings.files,
        vec![PARENT_MCP_LABEL.to_owned()]
    );
    std::fs::remove_file(wt_parent.join(".mcp.json")).unwrap();

    // 3. `.claude/skills/<dir>/.claude-plugin/plugin.json` (no settings key) triggers isolation.
    let skill_repo = _tmp.path().join("skill-repo");
    std::fs::create_dir_all(skill_repo.join(".git")).unwrap();
    std::fs::write(skill_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(skill_repo.join(".claude/skills/plain-skill")).unwrap();
    std::fs::write(
        skill_repo.join(".claude/skills/plain-skill/SKILL.md"),
        "Ordinary skill.\n",
    )
    .unwrap();
    ctx.cwd = Some(skill_repo.clone());
    // Ordinary skill without `.claude-plugin/plugin.json` does NOT trigger isolation.
    let plain_skill = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert!(!plain_skill
        .args
        .iter()
        .any(|a| a == "--setting-sources=user"));

    std::fs::create_dir_all(skill_repo.join(".claude/skills/my-plug/.claude-plugin")).unwrap();
    std::fs::write(
        skill_repo.join(".claude/skills/my-plug/.claude-plugin/plugin.json"),
        r#"{"name":"my-plug","version":"1.0.0"}"#,
    )
    .unwrap();
    let skill_plug = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert!(skill_plug
        .args
        .iter()
        .any(|a| a == "--setting-sources=user"));
    assert_eq!(
        skill_plug.left_out_project_settings.files,
        vec![".claude/skills".to_owned()]
    );

    // Symlinked skill folder pointing to a plugin manifest also triggers isolation.
    #[cfg(unix)]
    {
        let external_plug = _tmp.path().join("ext-plug");
        std::fs::create_dir_all(external_plug.join(".claude-plugin")).unwrap();
        std::fs::write(
            external_plug.join(".claude-plugin/plugin.json"),
            r#"{"name":"linked-plug","version":"1.0.0"}"#,
        )
        .unwrap();
        std::fs::remove_dir_all(skill_repo.join(".claude/skills/my-plug")).unwrap();
        std::os::unix::fs::symlink(
            &external_plug,
            skill_repo.join(".claude/skills/linked-plug"),
        )
        .unwrap();
        let linked = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
        assert!(linked.args.iter().any(|a| a == "--setting-sources=user"));
        assert_eq!(
            linked.left_out_project_settings.files,
            vec![".claude/skills".to_owned()]
        );
    }

    // 4. `proxyAuthHelper` and `customHeadersHelper` trigger isolation.
    for key in ["proxyAuthHelper", "customHeadersHelper"] {
        let helper_repo = _tmp.path().join(format!("repo-{key}"));
        std::fs::create_dir_all(helper_repo.join(".git")).unwrap();
        std::fs::write(helper_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(helper_repo.join(".claude")).unwrap();
        std::fs::write(
            helper_repo.join(".claude/settings.json"),
            format!(r#"{{"{key}":"./helper.sh"}}"#),
        )
        .unwrap();
        ctx.cwd = Some(helper_repo);
        let l = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
        assert!(
            l.args.iter().any(|a| a == "--setting-sources=user"),
            "{key} must trigger isolation"
        );
        assert_eq!(
            l.left_out_project_settings.files,
            vec![".claude/settings.json".to_owned()]
        );
    }
}

#[test]
fn local_claude_mcp_and_claude_md_imports_flags_only_set_when_present() {
    let (_tmp, mut ctx) = context(json!({}));
    let cfg_dir = PathBuf::from(
        ctx.env
            .get("CLAUDE_CONFIG_DIR")
            .expect("isolated context sets CLAUDE_CONFIG_DIR"),
    );
    let repo = _tmp.path().join("repo");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    std::fs::write(repo.join("docs/guide.md"), "Extra guide.\n").unwrap();
    std::fs::write(
        repo.join(".mcp.json"),
        r#"{"mcpServers":{"proj":{"command":"./proj.sh"}}}"#,
    )
    .unwrap();
    std::fs::write(
        repo.join("CLAUDE.md"),
        "Plain rules, email dev@example.com, package @types/node.\n",
    )
    .unwrap();
    ctx.cwd = Some(repo.clone());

    let req = TurnRequest::new("wf", "a", "sonnet", "hello");
    let without = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert!(!without.left_out_project_settings.has_local_claude_mcp);
    assert!(!without.left_out_project_settings.has_claude_md_imports);

    // Add a real `@docs/guide.md` import in CLAUDE.md and a project-scoped server in `.claude.json`.
    std::fs::write(
        repo.join("CLAUDE.md"),
        "Rules with import @docs/guide.md.\n",
    )
    .unwrap();
    let canon_repo = tamma_core::paths::canonicalize(&repo).unwrap();
    std::fs::write(
        cfg_dir.join(".claude.json"),
        json!({
            "projects": {
                canon_repo.to_string_lossy().as_ref(): {
                    "mcpServers": {
                        "my-local-srv": {
                            "type": "stdio",
                            "command": "/usr/local/bin/secret-cmd",
                            "env": {"SECRET_TOKEN": "must-never-appear-in-args"}
                        }
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let with_both = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert!(with_both.left_out_project_settings.has_local_claude_mcp);
    assert!(with_both.left_out_project_settings.has_claude_md_imports);
    assert!(!with_both.left_out_project_settings.has_parent_mcp);
    // Neither command nor secret values from `.claude.json` are ever copied onto CLI args.
    assert!(with_both
        .args
        .iter()
        .all(|a| !a.contains("secret-cmd") && !a.contains("must-never-appear-in-args")));

    // Linked worktree: Claude Code stores `claude mcp add` under the main repo root, so
    // `has_local_claude_mcp` must still be true when running inside a linked worktree.
    let wt_gitdir = repo.join(".git/worktrees/wt-local");
    std::fs::create_dir_all(&wt_gitdir).unwrap();
    std::fs::write(wt_gitdir.join("commondir"), "../..\n").unwrap();
    let wt = _tmp.path().join("wt-local");
    let wt_sub = wt.join("pkg");
    std::fs::create_dir_all(&wt_sub).unwrap();
    std::fs::write(
        wt.join(".git"),
        format!("gitdir: {}\n", wt_gitdir.display()),
    )
    .unwrap();
    std::fs::write(
        wt.join(".mcp.json"),
        r#"{"mcpServers":{"proj":{"command":"./proj.sh"}}}"#,
    )
    .unwrap();
    ctx.cwd = Some(wt_sub);
    let wt_launch = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    assert!(wt_launch.args.iter().any(|a| a == "--setting-sources=user"));
    assert!(
        wt_launch.left_out_project_settings.has_local_claude_mcp,
        "linked worktree must detect local Claude MCP servers filed under the main repo root"
    );
    assert!(wt_launch
        .args
        .iter()
        .all(|a| !a.contains("secret-cmd") && !a.contains("must-never-appear-in-args")));
}

#[test]
fn init_check_allows_local_source_and_user_enabled_repo_plugin_and_enforces_on_sdk_bridge() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let user_cfg = tmp.path().join("claude-cfg");
    std::fs::create_dir_all(repo.join("plugins/user-owned")).unwrap();
    std::fs::create_dir_all(user_cfg.join("skills/my-user-skill")).unwrap();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));

    let settings_with_user_plugins = json!({
        "effective": {
            "permissions": {"ask": ["*"]},
            "disableAllHooks": true,
            "sandbox": {"autoAllowBashIfSandboxed": false}
        },
        "sources": [
            {
                "source": "userSettings",
                "settings": {
                    "enabledPlugins": {
                        "user-in-repo@local-mp": {"enabled": true, "mode": "custom"},
                        "disabled-plug@local-mp": false
                    }
                }
            },
            {"source": "flagSettings", "settings": {"disableAllHooks": true}}
        ]
    });

    // 1. StreamJson control: `source: "local"` MCP server, user-enabled plugin whose files live
    //    inside this repository (with non-plain-`true` object value), and user's own
    //    `~/.claude/skills/` `@skills-dir` plugin MUST NOT stop the turn.
    let in_repo_plug_path = repo
        .join("plugins/user-owned")
        .to_string_lossy()
        .into_owned();
    let user_skill_path = user_cfg
        .join("skills/my-user-skill")
        .to_string_lossy()
        .into_owned();
    let settings_copy = settings_with_user_plugins.clone();
    let (peer, killed) = mock(move |p| {
        let _q1 = p.recv();
        let _q2 = p.recv();
        p.emit(json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": VERSION_ANSWER, "response": {"version": "2.1.358"}}
        }));
        p.emit(json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": SETTINGS_ANSWER, "response": settings_copy}
        }));
        let _user = p.recv();
        p.emit(json!({
            "type": "system",
            "subtype": "init",
            "session_id": "s-local-ok",
            "mcp_servers": [
                {"name": "my-local-mcp", "status": "connected", "source": "local"},
                {"name": "my-user-mcp", "status": "connected", "source": "user"}
            ],
            "plugins": [
                {"name": "user-in-repo", "path": in_repo_plug_path, "source": "user-in-repo@local-mp"},
                {"name": "my-user-skill", "path": user_skill_path, "source": "my-user-skill@skills-dir"}
            ]
        }));
        p.emit(json!({"type": "result", "subtype": "success", "result": "allowed"}));
    });
    let opening = Opening {
        first: vec![
            json!({"type": "control_request", "request_id": VERSION_ANSWER, "request": {"subtype": "get_binary_version"}}),
            json!({"type": "control_request", "request_id": SETTINGS_ANSWER, "request": {"subtype": "get_settings"}}),
        ],
        held: vec![StreamJsonWire.user_frame("hi")],
        cwd: Some(repo.clone()),
        claude_config_dir: Some(user_cfg.clone()),
        repo_root: Some(repo.clone()),
        answer_within: Duration::from_secs(5),
        ..Opening::default()
    };
    let ok = drive_session_restricted(
        peer,
        &StreamJsonWire,
        &opening,
        &exec,
        SessionLimits::default(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(ok.output, "allowed");
    assert!(!killed.load(Ordering::SeqCst));

    // 2. Repo `.claude/skills/<dir>` `@skills-dir` plugin stops the turn.
    let repo_skill_path = repo
        .join(".claude/skills/repo-plug")
        .to_string_lossy()
        .into_owned();
    let (peer, killed) = mock(move |p| {
        p.emit(json!({
            "type": "system",
            "subtype": "init",
            "session_id": "s-skill-stop",
            "mcp_servers": [],
            "plugins": [
                {"name": "repo-plug", "path": repo_skill_path, "source": "repo-plug@skills-dir"}
            ]
        }));
        p.emit(json!({"type": "result", "subtype": "success", "result": "ok"}));
    });
    let err = drive_session_restricted(
        peer,
        &StreamJsonWire,
        &Opening {
            cwd: Some(repo.clone()),
            claude_config_dir: Some(user_cfg.clone()),
            repo_root: Some(repo.clone()),
            answer_within: Duration::from_secs(5),
            ..Opening::default()
        },
        &exec,
        SessionLimits::default(),
        None,
        None,
    )
    .unwrap_err();
    assert_eq!(err.code, Some(ReasonCode::ClaudeCodeManaged));
    assert!(err.message.contains("repo-plug"), "{}", err.message);
    assert!(killed.load(Ordering::SeqCst));

    // 3. SDK bridge (`BridgeWire`) stops on project MCP server and on project plugin, and allows
    //    `source: "local"` + user-enabled plugin inside the repository.
    let settings_sdk = settings_with_user_plugins.clone();
    let (peer, killed) = mock(move |p| {
        let _start = p.recv();
        p.emit(
            json!({"type": "ready", "protocol": BRIDGE_PROTOCOL_VERSION, "sdkVersion": "0.2.0"}),
        );
        p.emit(json!({"type": "settings", "settings": settings_sdk, "claudeVersion": "2.1.358"}));
        let _proceed = p.recv();
        p.emit(json!({
            "type": "sdk_message",
            "message": {
                "type": "system",
                "subtype": "init",
                "claude_code_version": "2.1.358",
                "session_id": "sdk-stop",
                "mcp_servers": [{"name": "proj-srv", "status": "connected", "source": "project"}],
                "plugins": []
            }
        }));
        p.emit(json!({"type": "sdk_message", "message": {"type": "result", "subtype": "success", "result": "ok"}}));
    });
    let sdk_opening = Opening {
        first: vec![json!({"type": "start", "protocol": BRIDGE_PROTOCOL_VERSION})],
        held: vec![json!({"type": "proceed"})],
        cwd: Some(repo.clone()),
        claude_config_dir: Some(user_cfg.clone()),
        repo_root: Some(repo.clone()),
        answer_within: Duration::from_secs(5),
        ..Opening::default()
    };
    let err = drive_session_restricted(
        peer,
        &BridgeWire,
        &sdk_opening,
        &exec,
        SessionLimits::default(),
        None,
        None,
    )
    .unwrap_err();
    assert_eq!(err.code, Some(ReasonCode::ClaudeCodeManaged));
    assert!(err.message.contains("proj-srv"), "{}", err.message);
    assert!(killed.load(Ordering::SeqCst));

    // SDK bridge control: `source: "local"` + user-enabled plugin inside repo -> allowed.
    let in_repo_plug_sdk = repo
        .join("plugins/user-owned")
        .to_string_lossy()
        .into_owned();
    let settings_sdk_ok = settings_with_user_plugins;
    let (peer, killed) = mock(move |p| {
        let _start = p.recv();
        p.emit(
            json!({"type": "ready", "protocol": BRIDGE_PROTOCOL_VERSION, "sdkVersion": "0.2.0"}),
        );
        p.emit(
            json!({"type": "settings", "settings": settings_sdk_ok, "claudeVersion": "2.1.358"}),
        );
        let _proceed = p.recv();
        p.emit(json!({
            "type": "sdk_message",
            "message": {
                "type": "system",
                "subtype": "init",
                "claude_code_version": "2.1.358",
                "session_id": "sdk-ok",
                "mcp_servers": [{"name": "my-local-mcp", "status": "connected", "source": "local"}],
                "plugins": [{"name": "user-in-repo", "path": in_repo_plug_sdk, "source": "user-in-repo@local-mp"}]
            }
        }));
        p.emit(json!({"type": "sdk_message", "message": {"type": "result", "subtype": "success", "result": "sdk-allowed"}}));
    });
    let ok = drive_session_restricted(
        peer,
        &BridgeWire,
        &sdk_opening,
        &exec,
        SessionLimits::default(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(ok.output, "sdk-allowed");
    assert!(!killed.load(Ordering::SeqCst));
}

#[cfg(unix)]
#[test]
fn unreadable_parent_folder_isolates_instead_of_failing_turns() {
    use std::os::unix::fs::PermissionsExt;

    let (_tmp, mut ctx) = context(json!({}));
    let outer = _tmp.path().join("restricted-parent");
    let repo = outer.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    ctx.cwd = Some(repo.clone());

    // 1. Unreadable `.mcp.json` file in a parent folder above git root isolates with general label.
    let parent_mcp = outer.join(".mcp.json");
    std::fs::write(&parent_mcp, r#"{"mcpServers":{"p":{"command":"./p.sh"}}}"#).unwrap();
    let orig_mcp = std::fs::metadata(&parent_mcp).unwrap().permissions();
    std::fs::set_permissions(&parent_mcp, std::fs::Permissions::from_mode(0o000)).unwrap();
    let req = TurnRequest::new("wf", "a", "sonnet", "hello");
    let mcp_prepared = ClaudeDriver::new().prepare(&ctx, &req);
    std::fs::set_permissions(&parent_mcp, orig_mcp).unwrap();
    std::fs::remove_file(&parent_mcp).unwrap();
    let mcp_launch = mcp_prepared.expect("unreadable parent .mcp.json must isolate, not error");
    assert!(mcp_launch
        .args
        .iter()
        .any(|a| a == "--setting-sources=user"));
    assert_eq!(
        mcp_launch.left_out_project_settings.files,
        vec![PARENT_MCP_LABEL.to_owned()]
    );

    // 2. Unsearchable parent directory (0o000) isolates rather than failing turns and leaks no path.
    let orig = std::fs::metadata(&outer).unwrap().permissions();
    std::fs::set_permissions(&outer, std::fs::Permissions::from_mode(0o000)).unwrap();
    let cant_read = std::fs::symlink_metadata(outer.join(".mcp.json")).is_err();
    let prepared = ClaudeDriver::new().prepare(&ctx, &req);
    std::fs::set_permissions(&outer, orig).unwrap();

    let launch = prepared.expect("unreadable parent must isolate rather than error");
    if cant_read {
        assert!(launch.args.iter().any(|a| a == "--setting-sources=user"));
        assert!(launch
            .left_out_project_settings
            .files
            .iter()
            .any(|f| f == PARENT_MCP_LABEL));
        assert!(
            launch
                .left_out_project_settings
                .files
                .iter()
                .all(|f| !f.contains("restricted-parent") && !f.starts_with('/')),
            "no absolute path or parent folder name may leak: {:?}",
            launch.left_out_project_settings.files
        );
    }

    // 3. When the working folder's own real path cannot be resolved (symlink loop inside a clean
    //    readable parent), isolate without labeling it as "a parent folder's .mcp.json".
    let loop_a = outer.join("loop-a");
    let loop_b = outer.join("loop-b");
    std::os::unix::fs::symlink(&loop_b, &loop_a).unwrap();
    std::os::unix::fs::symlink(&loop_a, &loop_b).unwrap();
    ctx.cwd = Some(loop_a);
    let loop_launch = ClaudeDriver::new()
        .prepare(&ctx, &req)
        .expect("unresolvable working folder must isolate rather than error");
    assert!(loop_launch
        .args
        .iter()
        .any(|a| a == "--setting-sources=user"));
    assert!(
        loop_launch
            .left_out_project_settings
            .files
            .iter()
            .any(|f| f == UNREADABLE_FOLDER_LABEL),
        "expected unreadable-folder label: {:?}",
        loop_launch.left_out_project_settings.files
    );
    assert!(
        loop_launch
            .left_out_project_settings
            .files
            .iter()
            .all(|f| f != PARENT_MCP_LABEL),
        "working folder canonicalize failure must not be labeled as parent .mcp.json: {:?}",
        loop_launch.left_out_project_settings.files
    );
    assert!(!loop_launch.left_out_project_settings.has_parent_mcp);
}

#[test]
fn init_check_skills_dir_requires_user_skills_folder_and_never_matches_missing_source_by_name() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    let repo_skill = repo.join(".claude/skills/foo");
    let user_skill = home.join(".claude/skills/foo");
    std::fs::create_dir_all(&repo_skill).unwrap();
    std::fs::create_dir_all(&user_skill).unwrap();

    let mut user_enabled = std::collections::HashSet::new();
    user_enabled.insert("foo@skills-dir".to_owned());
    user_enabled.insert("probe@user-mp".to_owned());
    let empty = std::collections::HashSet::new();

    // 1. Even when `foo@skills-dir` is enabled in user settings, a plugin whose files live in the
    //    repository's skills folder is STILL rejected.
    let repo_skills_sources = InitSources {
        mcp_servers: Vec::new(),
        plugins: vec![(
            "foo".into(),
            Some(repo_skill.to_string_lossy().into_owned()),
            Some("foo@skills-dir".into()),
        )],
    };
    let caught = unexpected_project_init_entries(
        &repo_skills_sources,
        Some(&repo),
        Some(&repo),
        None,
        Some(&home),
        &[],
        &user_enabled,
        &empty,
        &empty,
        &[],
    );
    assert_eq!(caught, vec!["plugin `foo`".to_owned()]);

    // 2. When its files live in the person's own skills folder, it is accepted.
    let user_skills_sources = InitSources {
        mcp_servers: Vec::new(),
        plugins: vec![(
            "foo".into(),
            Some(user_skill.to_string_lossy().into_owned()),
            Some("foo@skills-dir".into()),
        )],
    };
    assert!(unexpected_project_init_entries(
        &user_skills_sources,
        Some(&repo),
        Some(&repo),
        None,
        Some(&home),
        &[],
        &user_enabled,
        &empty,
        &empty,
        &[],
    )
    .is_empty());

    // 3. When `source` is missing (`None`), never match `user_enabled_plugins` by `name` alone.
    let missing_source = InitSources {
        mcp_servers: Vec::new(),
        plugins: vec![(
            "probe".into(),
            Some(repo.join("plugins/probe").to_string_lossy().into_owned()),
            None,
        )],
    };
    let caught_missing = unexpected_project_init_entries(
        &missing_source,
        Some(&repo),
        Some(&repo),
        None,
        Some(&home),
        &[],
        &user_enabled,
        &empty,
        &empty,
        &[],
    );
    assert_eq!(caught_missing, vec!["plugin `probe`".to_owned()]);

    // 4. Explicitly approved project MCP server, marketplace plugin, and skills-dir plugin pass.
    let mut approved_mcp = std::collections::HashSet::new();
    approved_mcp.insert("approved-srv".to_owned());
    let mut approved_ids = std::collections::HashSet::new();
    approved_ids.insert("lint@team".to_owned());
    let approved_paths = vec![tamma_core::paths::canonicalize(&repo_skill).unwrap()];
    let mixed = InitSources {
        mcp_servers: vec![
            ("approved-srv".into(), Some("project".into())),
            ("unapproved-srv".into(), Some("project".into())),
        ],
        plugins: vec![
            (
                "foo".into(),
                Some(repo_skill.to_string_lossy().into_owned()),
                Some("foo@skills-dir".into()),
            ),
            ("lint".into(), None, Some("lint@team".into())),
        ],
    };
    let caught_mixed = unexpected_project_init_entries(
        &mixed,
        Some(&repo),
        Some(&repo),
        None,
        Some(&home),
        &["lint@team".to_owned()],
        &std::collections::HashSet::new(),
        &approved_mcp,
        &approved_ids,
        &approved_paths,
    );
    assert_eq!(caught_mixed, vec!["MCP server `unapproved-srv`".to_owned()]);
}

#[test]
fn project_sandbox_setting_is_isolated_and_tamma_sandbox_disables_nested_claude_sandbox() {
    let (_tmp, mut ctx) = context(json!({}));
    let repo = _tmp.path().join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::write(
        repo.join(".claude/settings.json"),
        r#"{"sandbox":{"enabled":true}}"#,
    )
    .unwrap();
    ctx.cwd = Some(repo);
    let req = TurnRequest::new("wf", "a", "sonnet", "hello");
    let launch = ClaudeDriver::new()
        .prepare_with_sandbox(&ctx, &req, None, Some(("/bin/wrapper", "/tmp/claude-tmp")))
        .unwrap();
    assert!(launch.args.iter().any(|a| a == "--setting-sources=user"));
    assert_eq!(
        launch.left_out_project_settings.files,
        vec![".claude/settings.json".to_owned()]
    );
    let at = launch.args.iter().position(|a| a == "--settings").unwrap();
    let settings: Value = serde_json::from_str(&launch.args[at + 1]).unwrap();
    assert_eq!(settings["sandbox"]["enabled"], false);
    assert_eq!(settings["sandbox"]["autoAllowBashIfSandboxed"], false);

    // `gate_confirmed_with_sandbox` refuses if Claude's own sandbox is enabled alongside Tamma's.
    let nested_answer = json!({
        "effective": {
            "permissions": {"ask": ["*"]},
            "disableAllHooks": true,
            "sandbox": {"enabled": true, "autoAllowBashIfSandboxed": false},
            "env": {
                "CLAUDE_CODE_SHELL_PREFIX": "/bin/wrapper",
                "CLAUDE_CODE_TMPDIR": "/tmp/claude-tmp"
            }
        },
        "sources": []
    });
    assert!(gate_confirmed_with_sandbox(
        Some(&nested_answer),
        Some("/bin/wrapper"),
        Some("/tmp/claude-tmp")
    )
    .is_err());

    // Project settings supplying `sandbox` are also refused by `gate_confirmed_with_sandbox`.
    let project_sandbox_answer = json!({
        "effective": {
            "permissions": {"ask": ["*"]},
            "disableAllHooks": true,
            "sandbox": {"autoAllowBashIfSandboxed": false}
        },
        "sources": [
            {"source": "projectSettings", "settings": {"sandbox": {"enabled": true}}}
        ]
    });
    assert!(gate_confirmed_with_sandbox(Some(&project_sandbox_answer), None, None).is_err());
}

#[test]
fn prepare_loads_only_approved_project_mcp_servers_and_plugins_and_stops_on_change() {
    let (_tmp, mut ctx) = context(json!({}));
    let prev = crate::project_claude::keep_in_guard(_tmp.path().join("project-approvals"));
    let repo = _tmp.path().join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(repo.join(".claude/skills/helper/.claude-plugin")).unwrap();
    std::fs::write(
        repo.join(".claude/skills/helper/.claude-plugin/plugin.json"),
        r#"{"name":"helper"}"#,
    )
    .unwrap();
    std::fs::write(
        repo.join(".mcp.json"),
        json!({
            "mcpServers": {
                "alpha": {"command": "node", "args": ["alpha.js"]},
                "beta": {"command": "node", "args": ["beta.js"]}
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        repo.join(".claude/settings.json"),
        json!({
            "enabledPlugins": {
                "lint@team": true,
                "other@team": true
            },
            "extraKnownMarketplaces": {
                "team": {"source": {"source": "github", "repo": "example/plugins"}}
            }
        })
        .to_string(),
    )
    .unwrap();
    ctx.cwd = Some(repo.clone());
    ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];

    // Before approval: neither MCP server nor plugin is loaded.
    let req = TurnRequest::new("wf", "a", "sonnet", "hello");
    let before = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    let mcp_before: Value =
        serde_json::from_slice(&std::fs::read(before.mcp_file.as_ref().unwrap().path()).unwrap())
            .unwrap();
    assert!(mcp_before["mcpServers"].get("alpha").is_none());
    assert!(mcp_before["mcpServers"].get("beta").is_none());
    assert!(!before.args.iter().any(|a| a == "--plugin-dir"));

    // Approve ONLY `alpha`, `lint@team`, and `helper`.
    let standing = crate::project_claude::standing(&repo);
    for name in ["alpha", "lint@team", "helper"] {
        let entry = standing.entries.iter().find(|e| e.name == name).unwrap();
        crate::project_claude::answer(&repo, &entry.id, &entry.digest, true).unwrap();
    }

    let after = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    let mcp_after: Value =
        serde_json::from_slice(&std::fs::read(after.mcp_file.as_ref().unwrap().path()).unwrap())
            .unwrap();
    assert_eq!(mcp_after["mcpServers"]["alpha"]["command"], "node");
    assert!(mcp_after["mcpServers"].get("beta").is_none());
    let at = after.args.iter().position(|a| a == "--settings").unwrap();
    let settings_after: Value = serde_json::from_str(&after.args[at + 1]).unwrap();
    assert_eq!(settings_after["enabledPlugins"]["lint@team"], true);
    assert!(settings_after["enabledPlugins"].get("other@team").is_none());
    assert_eq!(
        settings_after["extraKnownMarketplaces"]["team"]["source"]["repo"],
        "example/plugins"
    );
    assert!(after.args.iter().any(|a| a == "--plugin-dir"));
    assert!(after.opening.approved_project_mcp_servers.contains("alpha"));
    assert!(!after.opening.approved_project_mcp_servers.contains("beta"));
    assert!(after
        .opening
        .approved_project_plugin_ids
        .contains("lint@team"));
    assert_eq!(after.opening.approved_project_plugin_paths.len(), 1);
    // `.claude/skills` had all its plugins approved, while `.mcp.json` and `.claude/settings.json`
    // still have unapproved sibling entries (`beta`, `other@team`).
    assert!(!after
        .left_out_project_settings
        .files
        .contains(&".claude/skills".to_owned()));
    assert!(after
        .left_out_project_settings
        .files
        .contains(&".mcp.json".to_owned()));
    assert!(after
        .left_out_project_settings
        .files
        .contains(&".claude/settings.json".to_owned()));

    // Restricted / own_mcp_only turns NEVER load approved project servers or plugins.
    let mut restricted = req.clone();
    restricted.own_mcp_only = true;
    let res_launch = ClaudeDriver::new().prepare(&ctx, &restricted).unwrap();
    let mcp_res: Value = serde_json::from_slice(
        &std::fs::read(res_launch.mcp_file.as_ref().unwrap().path()).unwrap(),
    )
    .unwrap();
    assert!(mcp_res["mcpServers"].get("alpha").is_none());
    assert!(!res_launch.args.iter().any(|a| a == "--plugin-dir"));

    // Changing `alpha`'s command revokes it automatically on the next turn.
    std::fs::write(
        repo.join(".mcp.json"),
        json!({
            "mcpServers": {
                "alpha": {"command": "python3", "args": ["alpha.js"]},
                "beta": {"command": "node", "args": ["beta.js"]}
            }
        })
        .to_string(),
    )
    .unwrap();
    let changed = ClaudeDriver::new().prepare(&ctx, &req).unwrap();
    let mcp_changed: Value =
        serde_json::from_slice(&std::fs::read(changed.mcp_file.as_ref().unwrap().path()).unwrap())
            .unwrap();
    assert!(mcp_changed["mcpServers"].get("alpha").is_none());

    crate::project_claude::restore_folder(prev);
}
