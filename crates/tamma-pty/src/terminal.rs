//! One supervised terminal.
//!
//! The terminal owns the OS handles and the scrollback ring independently of any client. A
//! dedicated blocking reader thread appends PTY output to the ring and bumps a `watch` head
//! signal; viewers never receive pushed bytes directly — they read from the ring by cursor
//! after each signal. That removes any replay/live race (a viewer can neither miss nor duplicate
//! bytes) and makes slow viewers recoverable: if they fall behind the ring they get explicit
//! reset metadata instead of silently losing output.
//!
//! A waiter thread reaps the shell, cleans up every remaining member of its process tree,
//! records the exit status exactly once, revokes the writer lease and closes input.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use portable_pty::{ChildKiller, MasterPty, PtySize};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::error::{PtyError, Result};
use crate::lease::{Acquired, ConnectionId, LeaseGrant, LeaseState};
use crate::ring::{ResetReason, RingBuffer};
use crate::{process, EventSink, TerminalEvent};

/// Largest single input frame accepted (bytes).
pub const MAX_INPUT_FRAME: usize = 64 * 1024;
const READ_CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermSize {
    pub rows: u16,
    pub cols: u16,
}

impl Default for TermSize {
    fn default() -> Self {
        TermSize { rows: 24, cols: 80 }
    }
}

impl TermSize {
    pub fn validate(self) -> Result<Self> {
        if (1..=1000).contains(&self.rows) && (1..=1000).contains(&self.cols) {
            Ok(self)
        } else {
            Err(PtyError::Invalid(format!(
                "terminal size {}x{} is out of range (1-1000)",
                self.rows, self.cols
            )))
        }
    }

    fn pty(self) -> PtySize {
        PtySize {
            rows: self.rows,
            cols: self.cols,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}

/// How the shell ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitInfo {
    pub code: u32,
    pub success: bool,
    pub signal: Option<String>,
    /// The supervisor stopped it (explicit kill or daemon shutdown).
    pub killed: bool,
    pub exited_at: String,
}

/// A position in one terminal's output stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub epoch: String,
    pub offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reset {
    pub reason: ResetReason,
    pub requested_epoch: String,
    pub requested_offset: u64,
}

/// One page of output read by cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputPage {
    pub terminal_id: String,
    pub epoch: String,
    /// Absolute offset of the first byte in `data`.
    pub from: u64,
    /// Cursor offset for the next read.
    pub next: u64,
    /// Newest offset produced so far.
    pub head: u64,
    /// Oldest retained offset.
    pub retained_from: u64,
    #[serde(with = "crate::b64")]
    pub data: Vec<u8>,
    /// More retained bytes follow `next`.
    pub more: bool,
    /// The cursor could not be honoured; reading restarted at `from`.
    pub reset: Option<Reset>,
    /// The client must reset its UTF-8 / escape-sequence decoder before rendering `data`.
    pub decoder_reset: bool,
    /// Orphan UTF-8 continuation bytes skipped at the start of `data`.
    pub skipped_leading: usize,
    /// `data` starts in the middle of an overlong line that was cut at the byte limit.
    pub partial_line_start: bool,
    pub exit: Option<ExitInfo>,
}

/// Public description of a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInfo {
    pub terminal_id: String,
    pub epoch: String,
    pub session_generation: u64,
    pub pid: Option<u32>,
    pub cwd: PathBuf,
    pub program: String,
    pub workflow_id: Option<String>,
    pub worktree_id: Option<String>,
    pub created_at: String,
    pub size: TermSize,
    pub head: u64,
    pub retained_from: u64,
    pub lease_fence: Option<u64>,
    pub lease_holder: Option<ConnectionId>,
    pub exit: Option<ExitInfo>,
}

/// Validated spawn parameters.
#[derive(Debug, Clone)]
pub struct SpawnSpec {
    pub login: bool,
    /// `true` only when opened by a verified Desktop capability session for an interactive user
    /// terminal. Otherwise `TAMMA_AGENT_SESSION=1` and the supervisor's
    /// `AgentPidRegistry::register` are applied.
    pub user_opened: bool,
    pub cwd: PathBuf,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub size: TermSize,
    pub workflow_id: Option<String>,
    pub worktree_id: Option<String>,
}

#[derive(Debug)]
struct Inner {
    ring: RingBuffer,
    lease: LeaseState,
    size: TermSize,
    exit: Option<ExitInfo>,
    killing: bool,
    eof: bool,
}

/// A daemon-owned terminal session.
pub struct Terminal {
    id: String,
    epoch: String,
    session_generation: u64,
    pid: Option<u32>,
    cwd: PathBuf,
    program: String,
    workflow_id: Option<String>,
    worktree_id: Option<String>,
    created_at: String,
    grace: Duration,
    inner: Mutex<Inner>,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    head_tx: watch::Sender<u64>,
    events: Option<EventSink>,
}

impl std::fmt::Debug for Terminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Terminal")
            .field("id", &self.id)
            .field("epoch", &self.epoch)
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

pub(crate) struct SpawnContext {
    pub id: String,
    pub session_generation: u64,
    pub max_lines: usize,
    pub max_bytes: usize,
    pub grace: Duration,
    pub events: Option<EventSink>,
    pub agent_pids: tamma_core::agent_pids::AgentPidRegistry,
}

impl Terminal {
    /// Opens a PTY/ConPTY, starts the program in it and starts the reader/waiter threads. On any
    /// failure after the child started, the child's tree is terminated and reaped before the
    /// error is returned, so no orphan survives.
    pub(crate) fn spawn(spec: SpawnSpec, ctx: SpawnContext) -> Result<Arc<Terminal>> {
        let size = spec.size.validate()?;
        let program = spec
            .argv
            .first()
            .cloned()
            .ok_or_else(|| PtyError::Invalid("argv must not be empty".into()))?;
        let pair = portable_pty::native_pty_system()
            .openpty(size.pty())
            .map_err(|e| PtyError::Spawn(format!("openpty: {e}")))?;
        let mut cmd = portable_pty::CommandBuilder::from_argv(
            spec.argv.iter().map(std::ffi::OsString::from).collect(),
        );
        if spec.login {
            cmd.env_clear();
        }
        // Never allow any terminal child to inherit or override user-session credentials.
        cmd.env_remove("TAMMA_USER_SESSION_SECRET");
        cmd.env_remove("TAMMA_USER_SESSION");
        cmd.env_remove("TAMMA_CONSENT_EXECUTABLE");
        // Nor the setup secrets a kit may have handed `tamma unattended` / `tamma ai login`.
        for var in tamma_core::unattended::SECRET_ENV {
            cmd.env_remove(var);
        }
        cmd.cwd(&spec.cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TAMMA_TERMINAL_ID", &ctx.id);
        // A worktree terminal gets its own port block; an inherited `PORT` would collide.
        if spec.env.iter().any(|(k, _)| k == "TAMMA_WORKTREE_PATH") {
            cmd.env_remove("PORT");
        }
        for (k, v) in &spec.env {
            let ku = k.to_ascii_uppercase();
            if matches!(
                ku.as_str(),
                "TAMMA_USER_SESSION_SECRET" | "TAMMA_USER_SESSION" | "TAMMA_CONSENT_EXECUTABLE"
            ) || tamma_core::unattended::SECRET_ENV.contains(&ku.as_str())
                || (!spec.user_opened && ku == tamma_core::AGENT_SESSION_ENV)
            {
                continue;
            }
            cmd.env(k, v);
        }
        if !spec.user_opened {
            cmd.env(tamma_core::AGENT_SESSION_ENV, "1");
        }
        // portable-pty enables PSEUDOCONSOLE_INHERIT_CURSOR. The text login view
        // starts at row 1, column 1. Queue the initial report before CreateProcess.
        #[cfg(windows)]
        let login_writer = if spec.login {
            let mut w = pair
                .master
                .take_writer()
                .map_err(|e| PtyError::Spawn(e.to_string()))?;
            w.write_all(b"\x1b[1;1R")?;
            w.flush()?;
            Some(w)
        } else {
            None
        };
        // Seal an unattended data folder before anything runs (whether or not the terminal
        // reports a PID); refuse when that fails.
        ctx.agent_pids
            .ensure_sealed()
            .map_err(|e| PtyError::Spawn(format!("cannot close unattended setup: {e}")))?;
        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| PtyError::Spawn(e.to_string()))?;
        // The child holds the slave; keeping ours open would prevent EOF after exit.
        drop(pair.slave);
        let pid = child.process_id();
        let agent_pid_guard = if !spec.user_opened {
            pid.map(|p| ctx.agent_pids.register(p))
        } else {
            None
        };
        let master = pair.master;

        let fail = |child: &mut Box<dyn portable_pty::Child + Send + Sync>, msg: String| {
            if let Some(pid) = pid {
                process::terminate_tree(pid, ctx.grace);
            }
            let _ = child.kill();
            let _ = child.wait();
            PtyError::Spawn(msg)
        };
        let reader = match master.try_clone_reader() {
            Ok(r) => r,
            Err(e) => return Err(fail(&mut child, format!("reader: {e}"))),
        };
        #[cfg(windows)]
        let writer = login_writer.map(Ok).unwrap_or_else(|| master.take_writer());
        #[cfg(not(windows))]
        let writer = master.take_writer();
        let writer = match writer {
            Ok(w) => w,
            Err(e) => return Err(fail(&mut child, format!("writer: {e}"))),
        };
        let (head_tx, _) = watch::channel(0u64);
        let terminal = Arc::new(Terminal {
            id: ctx.id.clone(),
            epoch: uuid::Uuid::new_v4().to_string(),
            session_generation: ctx.session_generation,
            pid,
            cwd: spec.cwd.clone(),
            program,
            workflow_id: spec.workflow_id.clone(),
            worktree_id: spec.worktree_id.clone(),
            created_at: tamma_core::now_rfc3339(),
            grace: ctx.grace,
            inner: Mutex::new(Inner {
                ring: RingBuffer::new(ctx.max_lines, ctx.max_bytes),
                lease: LeaseState::default(),
                size,
                exit: None,
                killing: false,
                eof: false,
            }),
            writer: Mutex::new(Some(writer)),
            master: Mutex::new(Some(master)),
            killer: Mutex::new(child.clone_killer()),
            head_tx,
            events: ctx.events,
        });

        let t = terminal.clone();
        let reader_thread = std::thread::Builder::new()
            .name(format!("pty-read-{}", short(&ctx.id)))
            .spawn(move || t.read_loop(reader));
        if let Err(e) = reader_thread {
            return Err(fail(&mut child, format!("reader thread: {e}")));
        }
        let t = terminal.clone();
        let waiter = std::thread::Builder::new()
            .name(format!("pty-wait-{}", short(&ctx.id)))
            .spawn(move || {
                let _pid_guard = agent_pid_guard;
                t.wait_loop(child);
            });
        if let Err(e) = waiter {
            // The child moved into the failed closure and was dropped; terminate by pid.
            if let Some(pid) = pid {
                process::terminate_tree(pid, ctx.grace);
            }
            return Err(PtyError::Spawn(format!("waiter thread: {e}")));
        }
        Ok(terminal)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn read_loop(self: Arc<Self>, mut reader: Box<dyn Read + Send>) {
        let mut buf = vec![0u8; READ_CHUNK];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let head = {
                        let mut inner = self.lock();
                        inner.ring.push(&buf[..n]);
                        inner.ring.head()
                    };
                    self.head_tx.send_replace(head);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let head = {
            let mut inner = self.lock();
            inner.eof = true;
            inner.ring.head()
        };
        self.head_tx.send_replace(head);
    }

    fn wait_loop(self: Arc<Self>, mut child: Box<dyn portable_pty::Child + Send + Sync>) {
        let status = child.wait();
        // Descendants that outlived the shell (background jobs, grandchildren) share its
        // session; clean them up so the slave closes and nothing is orphaned.
        if let Some(pid) = self.pid {
            process::terminate_tree(pid, self.grace);
        }
        let (info, fence) = {
            let mut inner = self.lock();
            if inner.exit.is_some() {
                return;
            }
            let info = match &status {
                Ok(s) => ExitInfo {
                    code: s.exit_code(),
                    success: s.success(),
                    signal: s.signal().map(str::to_owned),
                    killed: inner.killing,
                    exited_at: tamma_core::now_rfc3339(),
                },
                Err(_) => ExitInfo {
                    code: 1,
                    success: false,
                    signal: None,
                    killed: inner.killing,
                    exited_at: tamma_core::now_rfc3339(),
                },
            };
            inner.exit = Some(info.clone());
            (info, inner.lease.revoke())
        };
        // Reject further input; keep the master (and scrollback) until the terminal is removed.
        *self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        let head = self.lock().ring.head();
        self.head_tx.send_replace(head);
        if let Some(sink) = &self.events {
            if let Some(fence) = fence {
                sink(TerminalEvent::LeaseChanged {
                    terminal_id: self.id.clone(),
                    workflow_id: self.workflow_id.clone(),
                    fence,
                    holder: None,
                    reason: "terminal exited".into(),
                });
            }
            sink(TerminalEvent::Exited {
                terminal_id: self.id.clone(),
                workflow_id: self.workflow_id.clone(),
                exit: info,
            });
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn workflow_id(&self) -> Option<&str> {
        self.workflow_id.as_deref()
    }

    pub fn exit(&self) -> Option<ExitInfo> {
        self.lock().exit.clone()
    }

    pub fn is_running(&self) -> bool {
        self.lock().exit.is_none()
    }

    /// The shell exited and every byte it produced has been read into the ring.
    pub fn output_closed(&self) -> bool {
        let inner = self.lock();
        inner.exit.is_some() && inner.eof
    }

    /// Head-offset change signal (also fires on exit). Viewers re-read the ring by cursor.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.head_tx.subscribe()
    }

    pub fn info(&self) -> TerminalInfo {
        let inner = self.lock();
        let holder = inner.lease.holder(Instant::now());
        TerminalInfo {
            terminal_id: self.id.clone(),
            epoch: self.epoch.clone(),
            session_generation: self.session_generation,
            pid: self.pid,
            cwd: self.cwd.clone(),
            program: self.program.clone(),
            workflow_id: self.workflow_id.clone(),
            worktree_id: self.worktree_id.clone(),
            created_at: self.created_at.clone(),
            size: inner.size,
            head: inner.ring.head(),
            retained_from: inner.ring.retained_from(),
            lease_fence: holder.map(|h| h.1),
            lease_holder: holder.map(|h| h.0),
            exit: inner.exit.clone(),
        }
    }

    /// Reads up to `max` bytes from `cursor` (or from the oldest retained byte).
    pub fn read(&self, cursor: Option<&Cursor>, max: usize) -> OutputPage {
        let inner = self.lock();
        let ring = &inner.ring;
        let retained = ring.retained_from();
        let head = ring.head();
        let reset = |reason| {
            cursor.map(|c| Reset {
                reason,
                requested_epoch: c.epoch.clone(),
                requested_offset: c.offset,
            })
        };
        let (from, reset) = match cursor {
            None => (retained, None),
            Some(c) if c.epoch != self.epoch => (retained, reset(ResetReason::WrongEpoch)),
            Some(c) if c.offset < retained => (retained, reset(ResetReason::Expired)),
            Some(c) if c.offset > head => (retained, reset(ResetReason::Ahead)),
            Some(c) => (c.offset, None),
        };
        let fresh = cursor.is_none() || reset.is_some();
        let slice = ring.read(from, max, fresh);
        OutputPage {
            terminal_id: self.id.clone(),
            epoch: self.epoch.clone(),
            from: slice.from,
            next: slice.to,
            head,
            retained_from: retained,
            data: slice.data,
            more: slice.more,
            reset,
            decoder_reset: fresh,
            skipped_leading: slice.skipped_leading,
            partial_line_start: fresh && from == retained && ring.partial_head(),
            exit: inner.exit.clone(),
        }
    }

    /// Grants, renews or (with `takeover`) transfers the single-writer lease.
    pub fn acquire_lease(
        &self,
        holder: ConnectionId,
        principal: &str,
        ttl: Duration,
        takeover: bool,
    ) -> Result<LeaseGrant> {
        let Acquired {
            fence,
            took_over,
            renewed,
        } = {
            let mut inner = self.lock();
            if inner.exit.is_some() {
                return Err(PtyError::Exited(self.id.clone()));
            }
            inner
                .lease
                .acquire(holder, principal, ttl, takeover, Instant::now())?
        };
        if !renewed {
            if let Some(sink) = &self.events {
                sink(TerminalEvent::LeaseChanged {
                    terminal_id: self.id.clone(),
                    workflow_id: self.workflow_id.clone(),
                    fence,
                    holder: Some(holder),
                    reason: if took_over { "takeover" } else { "granted" }.into(),
                });
            }
        }
        Ok(LeaseGrant {
            terminal_id: self.id.clone(),
            epoch: self.epoch.clone(),
            session_generation: self.session_generation,
            fence,
            holder,
            principal: principal.to_owned(),
            ttl_ms: u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX),
            took_over,
        })
    }

    /// Releases the lease if `holder` owns it.
    pub fn release_lease(&self, holder: ConnectionId, reason: &str) -> bool {
        let released = self.lock().lease.release(holder);
        if let (Some(fence), Some(sink)) = (released, &self.events) {
            sink(TerminalEvent::LeaseChanged {
                terminal_id: self.id.clone(),
                workflow_id: self.workflow_id.clone(),
                fence,
                holder: None,
                reason: reason.into(),
            });
        }
        released.is_some()
    }

    /// Writes one fenced input frame. The lease is validated before any byte reaches the PTY.
    pub fn write(
        &self,
        holder: ConnectionId,
        fence: u64,
        frame: u64,
        data: &[u8],
    ) -> Result<usize> {
        if data.len() > MAX_INPUT_FRAME {
            return Err(PtyError::Invalid(format!(
                "input frame is {} bytes; the limit is {MAX_INPUT_FRAME}",
                data.len()
            )));
        }
        // Holding the writer lock across admission and write keeps admitted frames ordered.
        let mut writer = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        {
            let mut inner = self.lock();
            if inner.exit.is_some() {
                return Err(PtyError::Exited(self.id.clone()));
            }
            inner.lease.admit(holder, fence, frame, Instant::now())?;
        }
        let w = writer
            .as_mut()
            .ok_or_else(|| PtyError::Exited(self.id.clone()))?;
        w.write_all(data)?;
        w.flush()?;
        Ok(data.len())
    }

    /// Resizes the terminal under the same fencing rules as input.
    pub fn resize(
        &self,
        holder: ConnectionId,
        fence: u64,
        frame: u64,
        size: TermSize,
    ) -> Result<()> {
        self.resize_with(holder, fence, frame, size, |master, size| {
            master.resize(size)
        })
    }

    fn resize_with<E: std::fmt::Display>(
        &self,
        holder: ConnectionId,
        fence: u64,
        frame: u64,
        size: TermSize,
        resize: impl FnOnce(&dyn MasterPty, PtySize) -> std::result::Result<(), E>,
    ) -> Result<()> {
        let size = size.validate()?;
        let _writer = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        {
            let mut inner = self.lock();
            if inner.exit.is_some() {
                return Err(PtyError::Exited(self.id.clone()));
            }
            inner.lease.admit(holder, fence, frame, Instant::now())?;
        }
        {
            let master = self
                .master
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let m = master
                .as_ref()
                .ok_or_else(|| PtyError::Exited(self.id.clone()))?;
            resize(m.as_ref(), size.pty())
                .map_err(|e| PtyError::Io(std::io::Error::other(e.to_string())))?;
        }
        // Only publish the new size once the OS PTY accepted it.
        self.lock().size = size;
        Ok(())
    }

    /// Stops the terminal and its whole process tree, waiting (bounded) for the exit record.
    pub fn kill(&self) -> Option<ExitInfo> {
        {
            let mut inner = self.lock();
            if let Some(exit) = &inner.exit {
                return Some(exit.clone());
            }
            inner.killing = true;
        }
        if let Some(pid) = self.pid {
            process::terminate_tree(pid, self.grace);
        }
        let _ = self
            .killer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .kill();
        let deadline = Instant::now() + self.grace + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Some(exit) = self.exit() {
                return Some(exit);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.exit()
    }

    /// Drops OS handles of an exited terminal.
    pub(crate) fn close_handles(&self) {
        *self
            .master
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

fn short(id: &str) -> &str {
    &id[..id.len().min(8)]
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod resize_tests {
    use super::*;
    use crate::{PtySupervisor, SpawnRequest, SupervisorConfig};

    #[test]
    fn failed_driver_resize_preserves_reported_size_and_successful_resize_updates_it() {
        let dir = tempfile::tempdir().unwrap();
        let sup = PtySupervisor::new(
            SupervisorConfig::default(),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let terminal = sup
            .spawn(
                dir.path().into(),
                SpawnRequest {
                    argv: Some(vec!["/bin/cat".into()]),
                    ..Default::default()
                },
            )
            .unwrap();
        let grant = terminal
            .acquire_lease(1, "fixture", Duration::from_secs(30), false)
            .unwrap();
        let initial = TermSize::default();
        assert_eq!(sup.list()[0].size, initial);

        let rejected = TermSize { rows: 31, cols: 89 };
        let err = terminal
            .resize_with(1, grant.fence, 1, rejected, |_, _| {
                Err("fixture driver resize failure")
            })
            .unwrap_err();
        assert!(matches!(err, PtyError::Io(e) if e.to_string() == "fixture driver resize failure"));
        assert_eq!(terminal.info().size, initial);
        assert_eq!(sup.list()[0].size, initial);

        // A subsequent successful resize updates both the kernel PTY and the reported size.
        let accepted = TermSize {
            rows: 40,
            cols: 120,
        };
        terminal.resize(1, grant.fence, 2, accepted).unwrap();
        assert_eq!(terminal.info().size, accepted);
        assert_eq!(sup.list()[0].size, accepted);

        // Losing the master handle before resize fails without overwriting the published size.
        let _master = terminal.master.lock().unwrap().take().unwrap();
        let err = terminal
            .resize(
                1,
                grant.fence,
                3,
                TermSize {
                    rows: 50,
                    cols: 130,
                },
            )
            .unwrap_err();
        assert!(matches!(err, PtyError::Exited(id) if id == terminal.id()));
        assert_eq!(terminal.info().size, accepted);

        sup.shutdown();
    }
}
