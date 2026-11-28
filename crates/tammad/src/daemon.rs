//! Daemon bootstrap, accept loop and graceful drain.
//!
//! Startup order (readiness is only advertised once every step succeeded):
//! 1. take the single-instance lock on the canonical state root;
//! 2. open the store (WAL recovery, migrations, blob reconciliation);
//! 3. remove any stale endpoint (safe: we hold the lock) and bind the local listener;
//! 4. publish `daemon.pid` attach metadata.
//!
//! Shutdown (signal or `daemon.shutdown`): stop accepting, let connections finish admitted
//! requests within the drain timeout, drain and join the store writer, unlink the endpoint,
//! remove `daemon.pid`, and only then release the lock.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tamma_core::{StateRoot, PROTOCOL_VERSION};
use tamma_store::{Store, StoreConfig, StoreError};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::ipc::codec::{Frame, FrameCodec};
use crate::ipc::router::{serve_connection, ServerState};
use crate::ipc::rpc::{Response, RpcError};
use crate::ipc::transport::Listener;
use crate::lock::{InstanceLock, LockError, PidInfo};

/// Daemon settings.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub state_root: StateRoot,
    pub store: StoreConfig,
    /// Concurrent client connections; extra connections get `Overloaded` and are closed.
    pub max_connections: usize,
    /// Time allowed for connections to finish admitted work on shutdown.
    pub drain_timeout: Duration,
    /// Time a new connection has to complete `daemon.hello`.
    pub hello_timeout: Duration,
}

impl DaemonConfig {
    pub fn new(state_root: StateRoot) -> Self {
        DaemonConfig {
            state_root,
            store: StoreConfig::default(),
            max_connections: 64,
            drain_timeout: Duration::from_secs(10),
            hello_timeout: Duration::from_secs(10),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("tammad is already running for this state root")]
    AlreadyRunning { holder: Option<PidInfo> },
    #[error("instance lock: {0}")]
    Lock(std::io::Error),
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("binding the IPC endpoint: {0}")]
    Bind(std::io::Error),
    #[error("publishing daemon metadata: {0}")]
    Publish(std::io::Error),
}

/// A running daemon.
#[derive(Debug)]
pub struct RunningDaemon {
    pub info: PidInfo,
    shutdown: CancellationToken,
    task: JoinHandle<()>,
}

impl RunningDaemon {
    pub fn endpoint(&self) -> &std::path::Path {
        &self.info.endpoint
    }

    /// Token that triggers a graceful drain when cancelled.
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    /// Requests shutdown and waits for the drain to finish.
    pub async fn shutdown(self) {
        self.shutdown.cancel();
        self.wait().await;
    }

    /// Waits until the daemon has fully stopped (after a signal or `daemon.shutdown`).
    pub async fn wait(self) {
        if let Err(e) = self.task.await {
            tracing::error!(error = %e, "daemon task panicked");
        }
    }
}

/// Boots the daemon and starts serving in the background.
pub async fn start(config: DaemonConfig) -> Result<RunningDaemon, StartError> {
    let root = config.state_root.clone();
    let mut lock = match InstanceLock::acquire(&root) {
        Ok(lock) => lock,
        Err(LockError::Held { holder }) => return Err(StartError::AlreadyRunning { holder }),
        Err(LockError::Io(e)) => return Err(StartError::Lock(e)),
    };

    let store = {
        let root = root.clone();
        let store_config = config.store.clone();
        tokio::task::spawn_blocking(move || Store::open(&root, store_config))
            .await
            .map_err(|e| StartError::Lock(std::io::Error::other(e.to_string())))??
    };
    let reconcile = store.reconcile_report();
    if reconcile.orphans_removed + reconcile.temp_files_removed > 0
        || !reconcile.required_missing.is_empty()
    {
        tracing::warn!(?reconcile, "blob store reconciled at startup");
    }

    let listener = match Listener::bind(&root) {
        Ok(l) => l,
        Err(e) => {
            store.shutdown();
            return Err(StartError::Bind(e));
        }
    };
    let info = PidInfo {
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol: PROTOCOL_VERSION,
        endpoint: PathBuf::from(listener.endpoint()),
        store_id: store.store_id().to_owned(),
        started_at: tamma_core::now_rfc3339(),
    };
    if let Err(e) = lock.publish(&info) {
        listener.cleanup();
        store.shutdown();
        return Err(StartError::Publish(e));
    }

    let shutdown = CancellationToken::new();
    let state = Arc::new(ServerState::new(
        store.clone(),
        root,
        shutdown.clone(),
        config.hello_timeout,
    ));
    tracing::info!(pid = info.pid, endpoint = %info.endpoint.display(), store_id = %info.store_id, "tammad ready");
    let task = tokio::spawn(serve(state, listener, lock, config));
    Ok(RunningDaemon {
        info,
        shutdown,
        task,
    })
}

async fn reject_overloaded(stream: crate::ipc::transport::BoxStream) {
    use futures_util::SinkExt;
    let mut framed = tokio_util::codec::FramedWrite::new(stream, FrameCodec::default());
    let response = Response::err(
        serde_json::Value::Null,
        RpcError::new(
            tamma_core::ErrorCode::Overloaded,
            "connection limit reached",
        ),
    );
    if let Ok(bytes) = serde_json::to_vec(&response) {
        let _ = framed.send(Frame::json(bytes)).await;
    }
}

async fn serve(
    state: Arc<ServerState>,
    mut listener: Listener,
    lock: InstanceLock,
    config: DaemonConfig,
) {
    let tracker = TaskTracker::new();
    let slots = Arc::new(Semaphore::new(config.max_connections));
    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => match slots.clone().try_acquire_owned() {
                    Ok(permit) => {
                        let state = state.clone();
                        tracker.spawn(async move {
                            serve_connection(state, stream, peer).await;
                            drop(permit);
                        });
                    }
                    Err(_) => {
                        tracing::warn!("connection limit reached");
                        tracker.spawn(reject_overloaded(stream));
                    }
                },
                Err(e) => {
                    tracing::error!(error = %e, "accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    tracing::info!("draining connections");
    tracker.close();
    if tokio::time::timeout(config.drain_timeout, tracker.wait())
        .await
        .is_err()
    {
        tracing::warn!("drain timeout elapsed; closing remaining connections");
    }
    let store = state.store.clone();
    let _ = tokio::task::spawn_blocking(move || store.shutdown()).await;
    listener.cleanup();
    lock.release();
    tracing::info!("tammad stopped");
}
