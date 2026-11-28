//! Network worker: owns the daemon connection so the render loop never blocks on IPC.
//!
//! It hydrates through `events.subscribe` from its cursor, forwards live `events.delta` /
//! `events.snapshot` notifications, runs UI commands, and on connection loss reconnects with
//! bounded backoff, resuming from the last committed `high_water` (and the store id, so a
//! cursor minted by another store forces a fresh snapshot instead of guessing history).

use std::time::Duration;

use serde_json::{json, Value};
use tamma_core::{EventFilter, Seq, StateRoot, StoredEvent};
use tamma_store::{Snapshot, SnapshotReason, SyncResponse};
use tammad::{Client, ClientError};
use tokio::sync::mpsc;

use crate::exit::{CliError, Exit};
use crate::model::{self, Decision, Dial, InboxItem};
use crate::session::{self, Session};

/// Events shown in the stream after a snapshot hydration (the snapshot carries no history).
const TAIL_EVENTS: u64 = 40;
const MAX_BACKOFF: Duration = Duration::from_secs(5);

/// Requests from the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum NetCommand {
    RefreshStatus,
    SetDial(u8),
    Decide {
        item: InboxItem,
        decision: Decision,
        feedback: Option<String>,
    },
    OpenDesktop(Option<String>),
}

/// Updates for the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum NetEvent {
    Connected {
        server_version: String,
        store_id: String,
        head: Seq,
    },
    /// Initial / resumed hydration.
    Sync(SyncResponse),
    /// Recent history to seed the stream after a snapshot (already reflected in the model).
    Tail(Vec<StoredEvent>),
    /// Live committed events.
    Events {
        events: Vec<StoredEvent>,
        high_water: Seq,
    },
    Status(Value),
    Dial(Dial),
    Notice {
        ok: bool,
        text: String,
    },
    Reconnecting {
        attempt: u32,
        reason: String,
    },
}

/// Worker settings.
#[derive(Debug, Clone, Copy, Default)]
pub struct NetConfig {
    /// Start the first subscription at the current head instead of hydrating from seq 0
    /// (service mode streams only new events).
    pub start_at_head: bool,
}

fn backoff(attempt: u32) -> Duration {
    let ms = 100u64.saturating_mul(1 << attempt.min(6));
    Duration::from_millis(ms).min(MAX_BACKOFF)
}

/// `true` when the error means the connection is gone (reconnect), not a rejected request.
fn is_disconnect(e: &CliError) -> bool {
    e.exit == Exit::Unavailable && e.retryable
}

/// Runs until the command channel closes.
pub async fn run(
    root: StateRoot,
    initial: Option<Session>,
    config: NetConfig,
    mut cmds: mpsc::Receiver<NetCommand>,
    tx: mpsc::Sender<NetEvent>,
) {
    let mut pending = initial;
    let mut cursor: Option<Seq> = None;
    let mut store_id: Option<String> = None;
    let mut attempt = 0u32;
    loop {
        let session = match pending.take() {
            Some(s) => s,
            None => match session::try_attach(&root).await {
                Ok(s) => s,
                Err(e) => {
                    attempt = attempt.saturating_add(1);
                    let _ = tx
                        .send(NetEvent::Reconnecting {
                            attempt,
                            reason: e.message,
                        })
                        .await;
                    tokio::select! {
                        _ = tokio::time::sleep(backoff(attempt)) => {}
                        cmd = cmds.recv() => match cmd {
                            None => return,
                            Some(_) => {
                                let _ = tx.send(NetEvent::Notice {
                                    ok: false,
                                    text: "reconnecting… command not sent".into(),
                                }).await;
                            }
                        }
                    }
                    continue;
                }
            },
        };
        let mut client = session.client;
        let ack = client.ack.clone();
        let (server_version, sid, head) = ack
            .map(|a| (a.server.version, a.store_id, a.head))
            .unwrap_or_default();
        if store_id.as_deref().is_some_and(|old| old != sid) {
            cursor = None;
        }
        store_id = Some(sid.clone());
        let start = cursor.unwrap_or(if config.start_at_head {
            head
        } else {
            Seq::ZERO
        });
        if tx
            .send(NetEvent::Connected {
                server_version,
                store_id: sid.clone(),
                head,
            })
            .await
            .is_err()
        {
            return;
        }
        match connected(&mut client, &sid, start, &mut cursor, &mut cmds, &tx).await {
            Flow::Quit => return,
            Flow::Reconnect(reason) => {
                attempt = 1;
                if tx
                    .send(NetEvent::Reconnecting { attempt, reason })
                    .await
                    .is_err()
                {
                    return;
                }
                tokio::time::sleep(backoff(0)).await;
            }
        }
    }
}

enum Flow {
    Quit,
    Reconnect(String),
}

async fn subscribe(
    client: &mut Client,
    store_id: &str,
    after: Seq,
    tx: &mpsc::Sender<NetEvent>,
) -> Result<Seq, CliError> {
    let result = client
        .call(
            "events.subscribe",
            json!({"after_seq": after, "store_id": store_id}),
        )
        .await?;
    let sync: SyncResponse = serde_json::from_value(result["sync"].clone())
        .map_err(|e| CliError::internal(format!("unexpected sync response: {e}")))?;
    let hw = sync.high_water();
    let is_snapshot = matches!(sync, SyncResponse::Snapshot { .. });
    let _ = tx.send(NetEvent::Sync(sync)).await;
    if is_snapshot && hw.get() > 0 {
        let from = Seq::new(hw.get().saturating_sub(TAIL_EVENTS)).unwrap_or(Seq::ZERO);
        let mut tail = Vec::new();
        model::replay_pages(client, EventFilter::all(), from, Some(hw), None, |p| {
            tail.extend(p.events.iter().cloned())
        })
        .await?;
        let _ = tx.send(NetEvent::Tail(tail)).await;
    }
    Ok(hw)
}

async fn connected(
    client: &mut Client,
    store_id: &str,
    start: Seq,
    cursor: &mut Option<Seq>,
    cmds: &mut mpsc::Receiver<NetCommand>,
    tx: &mpsc::Sender<NetEvent>,
) -> Flow {
    match subscribe(client, store_id, start, tx).await {
        Ok(hw) => *cursor = Some(hw),
        Err(e) => return Flow::Reconnect(e.message),
    }
    if let Err(e) = refresh(client, tx).await {
        if is_disconnect(&e) {
            return Flow::Reconnect(e.message);
        }
    }
    loop {
        tokio::select! {
            cmd = cmds.recv() => {
                let Some(cmd) = cmd else { return Flow::Quit };
                if let Err(e) = handle(client, cmd, tx).await {
                    let disconnect = is_disconnect(&e);
                    let _ = tx.send(NetEvent::Notice { ok: false, text: e.message.clone() }).await;
                    if disconnect {
                        return Flow::Reconnect(e.message);
                    }
                }
            }
            n = client.next_notification(Duration::from_secs(3600)) => match n {
                Ok(n) => {
                    if let Err(reason) = notification(client, &n.method, n.params, cursor, tx).await {
                        return Flow::Reconnect(reason);
                    }
                }
                Err(ClientError::Timeout) => {}
                Err(e) => return Flow::Reconnect(format!("connection lost: {e}")),
            }
        }
    }
}

async fn notification(
    client: &mut Client,
    method: &str,
    params: Value,
    cursor: &mut Option<Seq>,
    tx: &mpsc::Sender<NetEvent>,
) -> Result<(), String> {
    let parse_seq = |v: &Value| serde_json::from_value::<Seq>(v.clone()).ok();
    match method {
        "events.delta" => {
            let events: Vec<StoredEvent> =
                serde_json::from_value(params["events"].clone()).map_err(|e| e.to_string())?;
            let high_water = parse_seq(&params["high_water"]).unwrap_or_default();
            *cursor = Some(high_water);
            let _ = tx.send(NetEvent::Events { events, high_water }).await;
        }
        "events.snapshot" => {
            let snapshot: Snapshot =
                serde_json::from_value(params["snapshot"].clone()).map_err(|e| e.to_string())?;
            let high_water = parse_seq(&params["high_water"]).unwrap_or(snapshot.head);
            let reason: SnapshotReason = serde_json::from_value(params["reason"].clone())
                .unwrap_or(SnapshotReason::GapExceedsWindow);
            *cursor = Some(high_water);
            let _ = tx
                .send(NetEvent::Sync(SyncResponse::Snapshot {
                    snapshot,
                    high_water,
                    reason,
                }))
                .await;
        }
        "events.reset" => {
            // The delta was too large for one frame: hydrate through bounded pages.
            let after = parse_seq(&params["after_seq"]).unwrap_or_default();
            let mut events = Vec::new();
            let head = model::replay_pages(client, EventFilter::all(), after, None, None, |p| {
                events.extend(p.events.iter().cloned())
            })
            .await
            .map_err(|e| e.message)?;
            *cursor = Some(head);
            let _ = tx
                .send(NetEvent::Events {
                    events,
                    high_water: head,
                })
                .await;
        }
        "events.error" => return Err(format!("subscription failed: {}", params["error"])),
        _ => {}
    }
    Ok(())
}

async fn refresh(client: &mut Client, tx: &mpsc::Sender<NetEvent>) -> Result<(), CliError> {
    let status = client.call("daemon.status", json!({})).await?;
    let _ = tx.send(NetEvent::Status(status)).await;
    let dial = model::read_dial(client, None).await?;
    let _ = tx.send(NetEvent::Dial(dial)).await;
    Ok(())
}

async fn handle(
    client: &mut Client,
    cmd: NetCommand,
    tx: &mpsc::Sender<NetEvent>,
) -> Result<(), CliError> {
    let notice = match cmd {
        NetCommand::RefreshStatus => {
            refresh(client, tx).await?;
            "status refreshed".to_owned()
        }
        NetCommand::SetDial(value) => {
            model::set_dial(client, value, None).await?;
            let dial = model::read_dial(client, None).await?;
            let text = format!("dial set to {}", dial.value);
            let _ = tx.send(NetEvent::Dial(dial)).await;
            text
        }
        NetCommand::Decide {
            item,
            decision,
            feedback,
        } => {
            model::decide(client, &item, decision, feedback.as_deref()).await?;
            format!("{} {}", decision.status(), item.id)
        }
        NetCommand::OpenDesktop(workflow) => {
            let url = crate::desktop::route(workflow.as_deref())?;
            let launch_url = url.clone();
            tokio::task::spawn_blocking(move || crate::desktop::launch(&launch_url))
                .await
                .map_err(|e| CliError::internal(e.to_string()))??;
            format!("opened {url} in TammaDesktop")
        }
    };
    let _ = tx
        .send(NetEvent::Notice {
            ok: true,
            text: notice,
        })
        .await;
    Ok(())
}
