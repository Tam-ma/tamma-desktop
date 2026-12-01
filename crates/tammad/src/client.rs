//! Minimal async client for the daemon protocol (used by the CLI, the desktop host and tests).

use std::collections::VecDeque;
use std::path::Path;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tamma_core::{Hello, HelloAck};
use tokio::io::{ReadHalf, WriteHalf};
use tokio_util::codec::{FramedRead, FramedWrite};

use crate::ipc::codec::{Frame, FrameCodec, FrameError};
use crate::ipc::rpc::{Notification, Response, RpcError, JSONRPC};
use crate::ipc::transport::{self, BoxStream};

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Rpc(#[from] RpcError),
    #[error("connection closed by daemon")]
    Closed,
    #[error("timed out waiting for the daemon")]
    Timeout,
}

impl ClientError {
    pub fn rpc(&self) -> Option<&RpcError> {
        match self {
            ClientError::Rpc(e) => Some(e),
            _ => None,
        }
    }
}

/// One daemon connection.
pub struct Client {
    reader: FramedRead<ReadHalf<BoxStream>, FrameCodec>,
    writer: FramedWrite<WriteHalf<BoxStream>, FrameCodec>,
    next_id: u64,
    notifications: VecDeque<Notification>,
    pub ack: Option<HelloAck>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("next_id", &self.next_id)
            .field("ack", &self.ack)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Opens a raw connection (no negotiation).
    pub async fn connect(endpoint: &Path) -> Result<Client, ClientError> {
        let stream = transport::connect(endpoint).await?;
        let (r, w) = tokio::io::split(stream);
        Ok(Client {
            reader: FramedRead::new(r, FrameCodec::default()),
            writer: FramedWrite::new(w, FrameCodec::default()),
            next_id: 1,
            notifications: VecDeque::new(),
            ack: None,
        })
    }

    /// Connects and negotiates with this build's protocol version (unprivileged local peer).
    pub async fn connect_and_hello(endpoint: &Path, name: &str) -> Result<Client, ClientError> {
        let mut client = Self::connect(endpoint).await?;
        client
            .hello(Hello::new(name, env!("CARGO_PKG_VERSION")))
            .await?;
        Ok(client)
    }

    /// Connects and negotiates with an explicit user-session proof (Desktop capability secret or
    /// interactive CLI TTY confirmation).
    pub async fn connect_with_user_session(
        endpoint: &Path,
        name: &str,
        auth: tamma_core::UserSessionAuth,
    ) -> Result<Client, ClientError> {
        let mut client = Self::connect(endpoint).await?;
        client
            .hello(Hello::new(name, env!("CARGO_PKG_VERSION")).with_user_session(auth))
            .await?;
        Ok(client)
    }

    pub async fn hello(&mut self, hello: Hello) -> Result<HelloAck, ClientError> {
        let value = self
            .call("daemon.hello", serde_json::to_value(hello)?)
            .await?;
        let ack: HelloAck = serde_json::from_value(value)?;
        self.ack = Some(ack.clone());
        Ok(ack)
    }

    /// Sends a request and waits for its response, buffering interleaved notifications.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"jsonrpc": JSONRPC, "id": id, "method": method, "params": params});
        self.writer
            .send(Frame::json(serde_json::to_vec(&request)?))
            .await?;
        loop {
            let response = self.read_message().await?;
            if let Some(response) = response {
                if response.id == json!(id) || response.id.is_null() {
                    return match (response.result, response.error) {
                        (_, Some(err)) => Err(ClientError::Rpc(err)),
                        (Some(result), None) => Ok(result),
                        (None, None) => Ok(Value::Null),
                    };
                }
            }
        }
    }

    /// Writes raw bytes to the socket (protocol tests).
    pub async fn send_raw(&mut self, bytes: &[u8]) -> Result<(), ClientError> {
        use tokio::io::AsyncWriteExt;
        let inner = self.writer.get_mut();
        inner.write_all(bytes).await?;
        inner.flush().await?;
        Ok(())
    }

    /// Reads the next response, queueing notifications. `Ok(None)` after a notification.
    async fn read_message(&mut self) -> Result<Option<Response>, ClientError> {
        let frame = self.reader.next().await.ok_or(ClientError::Closed)??;
        let value: Value = serde_json::from_slice(&frame.payload)?;
        if value.get("method").is_some() && value.get("id").is_none() {
            self.notifications.push_back(serde_json::from_value(value)?);
            return Ok(None);
        }
        Ok(Some(serde_json::from_value(value)?))
    }

    /// Reads the next response frame (protocol tests).
    pub async fn read_response(&mut self) -> Result<Response, ClientError> {
        loop {
            if let Some(r) = self.read_message().await? {
                return Ok(r);
            }
        }
    }

    /// Next server notification, waiting up to `timeout`.
    pub async fn next_notification(
        &mut self,
        timeout: Duration,
    ) -> Result<Notification, ClientError> {
        if let Some(n) = self.notifications.pop_front() {
            return Ok(n);
        }
        tokio::time::timeout(timeout, async {
            loop {
                if self.read_message().await?.is_none() {
                    if let Some(n) = self.notifications.pop_front() {
                        return Ok(n);
                    }
                }
            }
        })
        .await
        .map_err(|_| ClientError::Timeout)?
    }

    /// `true` once the daemon has closed the connection.
    pub async fn is_closed(&mut self, timeout: Duration) -> bool {
        matches!(
            tokio::time::timeout(timeout, self.reader.next()).await,
            Ok(None) | Ok(Some(Err(_)))
        )
    }
}
