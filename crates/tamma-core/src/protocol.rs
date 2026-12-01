//! IPC protocol version and capability negotiation.
//!
//! Every connection starts with `daemon.hello`. The daemon accepts any client with the same
//! **major** version and settles on the lower of the two minor versions. A different major
//! version fails closed with [`CoreError::ProtocolMismatch`] before any other method dispatches.

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::seq::Seq;
use crate::{MAX_FRAME_BYTES, REPLAY_WINDOW};

/// Selects the credential directories used by the official CLI.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountHome {
    #[default]
    System,
    Isolated,
    Custom(std::path::PathBuf),
}

/// A `major.minor` protocol version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

impl std::fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// The protocol this build speaks.
pub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion { major: 1, minor: 0 };

/// Wire encoding identifier for JSON-RPC control frames.
pub const ENCODING_JSON: &str = "json";

/// Features this daemon build can serve.
pub const SERVER_FEATURES: &[&str] = &[
    "daemon.status",
    "daemon.shutdown",
    "events.replay",
    "notification.decide",
    "events.subscribe",
    "command.submit",
];

/// Capabilities advertised by the daemon in `HelloAck`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub encodings: Vec<String>,
    pub features: Vec<String>,
    pub max_frame_bytes: usize,
    pub replay_window: usize,
}

impl Capabilities {
    pub fn server() -> Self {
        Capabilities {
            encodings: vec![ENCODING_JSON.to_owned()],
            features: SERVER_FEATURES.iter().map(|s| (*s).to_owned()).collect(),
            max_frame_bytes: MAX_FRAME_BYTES,
            replay_window: REPLAY_WINDOW,
        }
    }
}

/// Free-form client/server identification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub name: String,
    pub version: String,
}

fn default_encodings() -> Vec<String> {
    vec![ENCODING_JSON.to_owned()]
}

/// Optional user-session authentication presented during `daemon.hello`.
///
/// Only the Desktop app's per-launch capability secret confers governance/terminal authority.
/// Any other/legacy `kind` deserializes as [`UserSessionAuth::Unsupported`] and receives zero
/// privilege. `Debug` redacts any capability secret so it can never reach logs or diagnostics.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UserSessionAuth {
    /// Desktop app per-launch capability secret (never placed in any child-process environment).
    Capability { secret: String },
    /// Any unsupported or removed authentication kind (including legacy self-asserted `cli_tty`).
    #[serde(other)]
    Unsupported,
}

impl std::fmt::Debug for UserSessionAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UserSessionAuth::Capability { .. } => {
                f.write_str("UserSessionAuth::Capability { secret: <redacted> }")
            }
            UserSessionAuth::Unsupported => f.write_str("UserSessionAuth::Unsupported"),
        }
    }
}

/// `daemon.hello` request params.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: ProtocolVersion,
    pub client: PeerInfo,
    #[serde(default = "default_encodings")]
    pub encodings: Vec<String>,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_session: Option<UserSessionAuth>,
}

impl Hello {
    pub fn new(client_name: &str, client_version: &str) -> Self {
        Hello {
            protocol: PROTOCOL_VERSION,
            client: PeerInfo {
                name: client_name.to_owned(),
                version: client_version.to_owned(),
            },
            encodings: default_encodings(),
            features: Vec::new(),
            user_session: None,
        }
    }

    pub fn with_user_session(mut self, auth: UserSessionAuth) -> Self {
        self.user_session = Some(auth);
        self
    }
}

/// `daemon.hello` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloAck {
    pub protocol: ProtocolVersion,
    pub server: PeerInfo,
    pub encoding: String,
    pub capabilities: Capabilities,
    /// Stable identity of the store this daemon serves; cursors are only valid against it.
    pub store_id: String,
    /// Committed head at negotiation time.
    pub head: Seq,
    /// `true` when this connection presented and verified the Desktop capability secret.
    #[serde(default)]
    pub user_session_verified: bool,
}

/// Outcome of a successful negotiation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Negotiated {
    pub version: ProtocolVersion,
    pub encoding: String,
}

/// Negotiates against this build's [`PROTOCOL_VERSION`]. Fails closed on major mismatch or when
/// the client offers no encoding we speak.
pub fn negotiate(hello: &Hello) -> Result<Negotiated, CoreError> {
    negotiate_with(PROTOCOL_VERSION, hello)
}

pub fn negotiate_with(server: ProtocolVersion, hello: &Hello) -> Result<Negotiated, CoreError> {
    if hello.protocol.major != server.major {
        return Err(CoreError::ProtocolMismatch {
            client: hello.protocol.major,
            server: server.major,
        });
    }
    if !hello.encodings.iter().any(|e| e == ENCODING_JSON) {
        return Err(CoreError::InvalidEvent(
            "client must offer the `json` control encoding".into(),
        ));
    }
    Ok(Negotiated {
        version: ProtocolVersion {
            major: server.major,
            minor: server.minor.min(hello.protocol.minor),
        },
        encoding: ENCODING_JSON.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_major_negotiates_lowest_minor() {
        let mut hello = Hello::new("cli", "0.1.0");
        hello.protocol.minor = 9;
        let n = negotiate_with(ProtocolVersion { major: 1, minor: 3 }, &hello).unwrap();
        assert_eq!(n.version, ProtocolVersion { major: 1, minor: 3 });
        hello.protocol.minor = 0;
        let n = negotiate_with(ProtocolVersion { major: 1, minor: 3 }, &hello).unwrap();
        assert_eq!(n.version.minor, 0);
    }

    #[test]
    fn major_mismatch_fails_closed() {
        let mut hello = Hello::new("cli", "0.1.0");
        hello.protocol.major = 2;
        let err = negotiate(&hello).unwrap_err();
        assert!(matches!(
            err,
            CoreError::ProtocolMismatch {
                client: 2,
                server: 1
            }
        ));
        assert_eq!(err.code(), crate::ErrorCode::ProtocolMismatch);
    }

    #[test]
    fn requires_json_encoding() {
        let mut hello = Hello::new("cli", "0.1.0");
        hello.encodings = vec!["cbor".into()];
        assert!(negotiate(&hello).is_err());
    }
}
