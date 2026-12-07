//! Bidirectional CLI ↔ Desktop live handoff (D1-5).
//!
//! A handoff never creates, forks or restarts anything: both surfaces are thin clients of the
//! same daemon, so "moving" a workflow means telling the target surface *which* workflow and
//! *how far* the source had rendered.
//!
//! * **CLI → Desktop** (`tamma handoff desktop`, TUI `/desktop`): resolve the workflow's
//!   committed cursor, mint `tamma://workflow/<id>?cursor=<seq>&tab=<mode>`, and ask the OS to
//!   focus the single Desktop instance. Desktop resumes its subscription after `cursor`, so
//!   events are neither lost nor shown twice. Pending decisions stay daemon-owned and
//!   first-completion-wins, so a handoff can never race them.
//! * **Desktop → CLI** (`tamma attach`, Desktop "Open in terminal"): verify the workflow,
//!   optionally take the D2 terminal single-writer lease (`pty.lease.handoff`, renewed while
//!   attached, released on detach), and open the TUI on the same stream after `--cursor`.

use std::time::Duration;

use serde_json::{json, Value};
use tamma_core::event::tag_keys;
use tamma_core::{EventFilter, Seq};
use tokio_util_free::RenewHandle;

use crate::cli::HandoffTab;
use crate::commands::{Ctx, Outcome};
use crate::exit::{CliError, Exit};
use crate::session::Session;
use crate::{desktop, format, model};

/// What a surface needs to continue a workflow exactly where another left it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffPoint {
    pub workflow_id: String,
    /// Last committed sequence carrying this workflow's tag.
    pub cursor: Seq,
    /// Store head at resolution time (`cursor <= head`).
    pub head: Seq,
    pub status: String,
    pub pending_decisions: Vec<String>,
}

/// Resolves a workflow's handoff point, failing with exit 6 if the daemon does not know it.
pub async fn resolve(s: &mut Session, workflow_id: &str) -> Result<HandoffPoint, CliError> {
    let m = model::load(&mut s.client).await?;
    let pending: Vec<String> = m
        .pending_decisions()
        .into_iter()
        .filter(|d| d.workflow_id.as_deref() == Some(workflow_id))
        .map(|d| d.id)
        .collect();
    let (mut cursor, mut status) = match m.row(model::WORKFLOWS, workflow_id) {
        Some(r) => (r.last_seq, r.status.clone()),
        None => (Seq::ZERO, String::new()),
    };
    // The projection row may lag tagged events of other aggregates: take the true last seq.
    let filter = EventFilter::tagged(tag_keys::WORKFLOW_ID, workflow_id)
        .map_err(|e| CliError::usage(format!("invalid workflow id: {e}")))?;
    let mut last = cursor;
    let head = model::replay_pages(&mut s.client, filter, cursor, Some(m.head), None, |p| {
        if let Some(e) = p.events.last() {
            last = last.max(e.seq);
        }
    })
    .await?;
    cursor = last;
    if cursor == Seq::ZERO && status.is_empty() {
        // Engine workflows without events yet still have a status row in the engine.
        match s
            .client
            .call("workflow.status", json!({"workflow_id": workflow_id}))
            .await
        {
            Ok(v) => status = v["status"].as_str().unwrap_or("unknown").to_owned(),
            Err(_) => {
                return Err(CliError::new(
                    Exit::NotFound,
                    format!("unknown workflow `{workflow_id}`"),
                )
                .with_workflow(workflow_id))
            }
        }
    }
    Ok(HandoffPoint {
        workflow_id: workflow_id.to_owned(),
        cursor,
        head: head.max(m.head),
        status,
        pending_decisions: pending,
    })
}

fn point_json(p: &HandoffPoint) -> Value {
    json!({
        "workflowId": p.workflow_id,
        "cursor": p.cursor,
        "head": p.head,
        "status": p.status,
        "pendingDecisions": p.pending_decisions,
        // A handoff only re-points a surface: it never creates or forks work.
        "created": false,
    })
}

/// `tamma handoff desktop <workflow_id>`.
pub async fn to_desktop(
    ctx: &Ctx,
    workflow_id: &str,
    tab: HandoffTab,
    cursor: Option<u64>,
    no_launch: bool,
) -> Result<Outcome, CliError> {
    if !desktop::is_handoff_id(workflow_id) {
        return Err(CliError::usage(
            "workflow id must match [A-Za-z0-9][A-Za-z0-9._-]{0,127} to be handed off",
        ));
    }
    let mut s = ctx.session().await?;
    let point = resolve(&mut s, workflow_id).await?;
    let at = match cursor {
        Some(c) if c > point.head.get() => {
            return Err(CliError::usage(format!(
                "--cursor {c} is beyond the committed head {}",
                point.head
            )))
        }
        Some(c) => c,
        None => point.cursor.get(),
    };
    let url = desktop::handoff_route(workflow_id, at, tab.as_str())?;
    let mut body = point_json(&point);
    body["cursor"] = json!(at.to_string());
    body["route"] = json!(url);
    body["tab"] = json!(tab.as_str());
    body["launched"] = json!(false);
    if !no_launch {
        let launch_url = url.clone();
        tokio::task::spawn_blocking(move || desktop::launch(&launch_url))
            .await
            .map_err(crate::worker_error)?
            .map_err(|e| e.with_workflow(workflow_id))?;
        body["launched"] = json!(true);
    }
    let human = format!(
        "{} {} at cursor {at} ({} pending decision(s) stay in the shared inbox)\n{url}",
        if no_launch {
            "handoff route for"
        } else {
            "handed off"
        },
        format::clean(workflow_id),
        point.pending_decisions.len()
    );
    Ok(Outcome::ok("handoff.desktop", body, human))
}

/// Holds a terminal's single-writer lease, renewing it until released.
#[derive(Debug)]
pub struct PtyLease {
    pub terminal_id: String,
    pub grant: Value,
    renew: RenewHandle,
    session: Option<Session>,
}

/// Lease TTL requested by `tamma attach --pty`; renewed at half-life.
pub const LEASE_TTL: Duration = Duration::from_secs(30);

impl PtyLease {
    /// Claims a workflow terminal lease once the previous holder has released it.
    pub async fn acquire(ctx: &Ctx, terminal_id: &str) -> Result<PtyLease, CliError> {
        if !desktop::is_handoff_id(terminal_id) {
            return Err(CliError::usage("invalid terminal id"));
        }
        let mut s = ctx.session().await?;
        crate::ops::require(&s, "pty", "`tamma attach --pty`")?;
        let params = json!({
            "terminal_id": terminal_id,
            "action": "acquire",
        });
        let grant = s.client.call("pty.lease.handoff", params.clone()).await?;
        // Renewals must come from the same connection (the lease holder), so the session
        // moves into the renew task and comes back on release.
        let renew = RenewHandle::spawn(s, params, LEASE_TTL / 2);
        Ok(PtyLease {
            terminal_id: terminal_id.to_owned(),
            grant,
            renew,
            session: None,
        })
    }

    /// Stops renewing and releases the lease on the holder connection.
    pub async fn release(mut self) -> Result<Value, CliError> {
        self.session = self.renew.stop().await;
        let Some(mut s) = self.session.take() else {
            // The holder connection is gone; the daemon already dropped its lease.
            return Ok(json!({"released": true, "reason": "holder connection closed"}));
        };
        let v = s
            .client
            .call(
                "pty.lease.handoff",
                json!({"terminal_id": self.terminal_id, "action": "release"}),
            )
            .await?;
        Ok(v)
    }
}

/// `tamma attach <workflow_id> [--cursor] [--pty] [--no-tui]`.
pub async fn attach(
    ctx: &Ctx,
    workflow_id: &str,
    cursor: Option<u64>,
    pty: Option<&str>,
    no_tui: bool,
) -> Result<Option<Outcome>, CliError> {
    let mut s = ctx.session().await?;
    let point = resolve(&mut s, workflow_id).await?;
    drop(s);
    let at = match cursor {
        // The head is a valid `Seq`, so any cursor at or below it is one too.
        Some(c) => match Seq::new(c) {
            Ok(at) if at <= point.head => at,
            _ => {
                return Err(CliError::usage(format!(
                    "--cursor {c} is beyond the committed head {}",
                    point.head
                )))
            }
        },
        None => point.cursor,
    };
    let lease = match pty {
        Some(t) => Some(PtyLease::acquire(ctx, t).await?),
        None => None,
    };
    let grant = lease.as_ref().map(|l| l.grant.clone());
    let result = if no_tui {
        Ok(())
    } else {
        crate::tui::run_attached(
            ctx.root.clone(),
            ctx.bootstrap,
            Some(workflow_id.to_owned()),
            Some(at),
        )
        .await
    };
    let released = match lease {
        Some(l) => Some(l.release().await?),
        None => None,
    };
    result?;
    if !no_tui {
        return Ok(None);
    }
    let mut body = point_json(&point);
    body["cursor"] = json!(at);
    body["attached"] = json!(true);
    body["lease"] = json!({"terminalId": pty, "grant": grant, "release": released});
    let human = format!(
        "attached to {} at cursor {at} (status {}, {} pending decision(s)){}",
        format::clean(workflow_id),
        format::clean(&point.status),
        point.pending_decisions.len(),
        pty.map(|t| format!(" · lease on {} taken and released", format::clean(t)))
            .unwrap_or_default()
    );
    Ok(Some(Outcome::ok("attach", body, human)))
}

/// Minimal cancellable renew loop built on tokio primitives only (no extra crates).
mod tokio_util_free {
    use std::time::Duration;

    use serde_json::Value;
    use tokio::sync::oneshot;

    use crate::session::Session;

    #[derive(Debug)]
    pub struct RenewHandle {
        stop: Option<oneshot::Sender<()>>,
        task: tokio::task::JoinHandle<Option<Session>>,
    }

    impl RenewHandle {
        pub fn spawn(mut s: Session, params: Value, every: Duration) -> Self {
            let (stop, mut stopped) = oneshot::channel();
            let task = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = &mut stopped => return Some(s),
                        _ = tokio::time::sleep(every) => {
                            if s.client.call("pty.lease.handoff", params.clone()).await.is_err() {
                                return None;
                            }
                        }
                    }
                }
            });
            RenewHandle {
                stop: Some(stop),
                task,
            }
        }

        pub async fn stop(&mut self) -> Option<Session> {
            if let Some(tx) = self.stop.take() {
                let _ = tx.send(());
            }
            (&mut self.task).await.ok().flatten()
        }
    }
}
