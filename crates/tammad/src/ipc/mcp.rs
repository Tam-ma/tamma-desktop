//! JSON-RPC methods for the MCP servers the person adds to Tamma ([`crate::mcp_servers`]).
//!
//! | Method | Who |
//! |---|---|
//! | `mcp.servers.list` / `add` / `update` / `remove` / `set_enabled` / `import`, `mcp.servers.oauth.start` / `cancel` / `disconnect` | Tamma Desktop's session only (`governance::required_action`); an agent is refused with `GOVERNANCE.USER_SESSION_REQUIRED` |
//! | `mcp.list_servers`, `mcp.list_tools` | Tamma Desktop, or an agent with its own credential (Tamma's `tamma` server) |
//! | `mcp.call` | A running turn, as itself (`turn_id` + `turn_token`, from Tamma's `tamma` server) |
//!
//! `mcp.call` is decided by the calling turn's own approvals as `mcp__<server>__<tool>`
//! ([`tamma_providers::turns::ActiveTurnRegistry::decide_proxied_tool`]): the action map, the
//! Orchestrator's routing and judge (a tool the map doesn't know goes to the Orchestrator, never
//! straight to the person, and its answer is remembered), the person's remembered answers, and
//! a card when the person must decide. Only an allowed call runs, on the connection the daemon
//! owns; the reply is scrubbed before the agent sees it.
use std::sync::Arc;

use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_providers::driver::{ApprovalDecision, ApprovalRequest};

use super::router::ServerState;
use super::rpc::RpcError;
use super::transport::Peer;
use crate::mcp_servers::{valid_server_name, McpError, McpServers};

/// Methods only Tamma Desktop's session may call.
pub(crate) fn is_management(method: &str) -> bool {
    method.starts_with("mcp.servers.")
}

pub(crate) fn handles(method: &str) -> bool {
    matches!(
        method,
        "mcp.servers.list"
            | "mcp.servers.add"
            | "mcp.servers.update"
            | "mcp.servers.remove"
            | "mcp.servers.set_enabled"
            | "mcp.servers.import"
            | "mcp.servers.oauth.start"
            | "mcp.servers.oauth.cancel"
            | "mcp.servers.oauth.disconnect"
            | "mcp.list_servers"
            | "mcp.list_tools"
            | "mcp.call"
    )
}

fn rpc_error(e: McpError) -> RpcError {
    let code = match e {
        McpError::Invalid(_) | McpError::Limit => ErrorCode::InvalidParams,
        McpError::NotFound(_) => ErrorCode::NotFound,
        McpError::Denied(_) => ErrorCode::InvalidRequest,
        McpError::Store | McpError::Connect(_) => ErrorCode::Internal,
    };
    RpcError::new(code, e.message())
}

fn refused(message: &str) -> RpcError {
    RpcError::new(ErrorCode::InvalidRequest, message.to_owned())
}

fn text(raw: &Value, key: &str) -> Option<String> {
    raw[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn server_name(raw: &Value) -> Result<String, RpcError> {
    let name = text(raw, "server")
        .or_else(|| text(raw, "name"))
        .ok_or_else(|| RpcError::new(ErrorCode::InvalidParams, "name the MCP server"))?;
    if !valid_server_name(&name) {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "that is not the name of an added MCP server",
        ));
    }
    Ok(name)
}

/// Who may list the servers and their tools: Tamma Desktop, a running turn as itself, or an
/// agent with its own token.
fn may_read(state: &ServerState, desktop: bool, raw: &Value) -> bool {
    if desktop {
        return true;
    }
    if let (Some(turn_id), Some(token)) = (text(raw, "turn_id"), text(raw, "turn_token")) {
        if state
            .turns
            .authenticate_proxy_turn(&turn_id, &token)
            .is_some()
        {
            return true;
        }
    }
    if let Some(token) = text(raw, "agent_token") {
        return state
            .threads
            .as_ref()
            .is_some_and(|t| t.agent_session_info(&token).is_ok());
    }
    false
}

/// `mcp.call`: decides the call by the turn's approvals, then runs it.
fn call(state: &ServerState, mcp: &McpServers, raw: &Value) -> Result<Value, RpcError> {
    let (Some(turn_id), Some(turn_token)) = (text(raw, "turn_id"), text(raw, "turn_token")) else {
        return Err(refused(
            "only a running turn can call an added MCP server, through Tamma's own tools",
        ));
    };
    if state
        .turns
        .authenticate_proxy_turn(&turn_id, &turn_token)
        .is_none()
    {
        return Err(refused(
            "only a running turn can call an added MCP server, and only as itself",
        ));
    }
    let server = server_name(raw)?;
    let tool = text(raw, "tool")
        .filter(|t| tamma_providers::mcp_client::valid_tool_name(t))
        .ok_or_else(|| RpcError::new(ErrorCode::InvalidParams, "name one of the server's tools"))?;
    let arguments = match &raw["arguments"] {
        Value::Null => json!({}),
        Value::Object(_) => raw["arguments"].clone(),
        _ => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "a tool's arguments are an object",
            ))
        }
    };
    // A call names a tool the server lists, so the approval is about a real tool, as the
    // server describes it.
    let Some(about) = mcp.tool_info(&server, &tool).map_err(rpc_error)? else {
        return Err(RpcError::new(
            ErrorCode::NotFound,
            format!("the MCP server “{server}” has no tool named “{tool}”"),
        ));
    };
    let request = ApprovalRequest {
        request_id: format!("mcp-{}", uuid::Uuid::now_v7().simple()),
        tool_name: format!("mcp__{server}__{tool}"),
        input: arguments.clone(),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    };
    let decision = state
        .turns
        .decide_proxied_tool_described(&turn_id, &turn_token, &request, Some(about))
        .ok_or_else(|| refused("only a running turn can call an added MCP server"))?;
    match decision {
        ApprovalDecision::AllowOnce => mcp.call(&server, &tool, &arguments).map_err(rpc_error),
        ApprovalDecision::AllowOnceWithUpdatedInput { updated_input } => {
            mcp.call(&server, &tool, &updated_input).map_err(rpc_error)
        }
        ApprovalDecision::Deny { reason } => {
            mcp.note_denied(&server, &tool);
            Ok(json!({
                "content": [{"type": "text", "text": format!("Tamma did not run {tool}: {reason}")}],
                "isError": true,
                "denied": true,
            }))
        }
    }
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    peer: &Peer,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let mcp = state.mcp_servers.clone();
    let desktop = peer.user_session == super::UserSessionKind::DesktopCapability;
    // `governance::required_action` already refused a management call from anyone else; this
    // is the same rule, kept here so the module can't be reached around it.
    if is_management(method) && !desktop {
        return Err(refused("only Tamma Desktop can manage MCP servers")
            .with_data(json!({"code": super::governance::CODE_USER_SESSION_REQUIRED})));
    }
    let state = state.clone();
    let method = method.to_owned();
    let raw = raw.unwrap_or(Value::Null);
    tokio::task::spawn_blocking(move || -> Result<Value, RpcError> {
        match method.as_str() {
            "mcp.servers.list" => Ok(mcp.list_masked()),
            "mcp.servers.add" => mcp.add(&raw).map_err(rpc_error),
            "mcp.servers.update" => mcp.update(&raw).map_err(rpc_error),
            "mcp.servers.remove" => mcp.remove(&server_name(&raw)?).map_err(rpc_error),
            "mcp.servers.set_enabled" => {
                let enabled = raw["enabled"].as_bool().ok_or_else(|| {
                    RpcError::new(ErrorCode::InvalidParams, "say whether the server is on")
                })?;
                mcp.set_enabled(&server_name(&raw)?, enabled)
                    .map_err(rpc_error)
            }
            "mcp.servers.import" => mcp.import(&raw).map_err(rpc_error),
            "mcp.servers.oauth.start" => mcp.oauth_start(&server_name(&raw)?).map_err(rpc_error),
            "mcp.servers.oauth.cancel" => {
                mcp.oauth_cancel(&server_name(&raw)?).map_err(rpc_error)
            }
            "mcp.servers.oauth.disconnect" => {
                mcp.oauth_disconnect(&server_name(&raw)?).map_err(rpc_error)
            }
            "mcp.list_servers" => {
                if !may_read(&state, desktop, &raw) {
                    return Err(refused(
                        "the added MCP servers are listed for Tamma Desktop and for agents with their own credential",
                    ));
                }
                Ok(mcp.list_for_agent())
            }
            "mcp.list_tools" => {
                if !may_read(&state, desktop, &raw) {
                    return Err(refused(
                        "the added MCP servers are listed for Tamma Desktop and for agents with their own credential",
                    ));
                }
                mcp.list_tools(&server_name(&raw)?).map_err(rpc_error)
            }
            "mcp.call" => call(&state, &mcp, &raw),
            _ => Err(RpcError::new(ErrorCode::MethodNotFound, "unknown MCP method")),
        }
    })
    .await
    .map_err(|_| RpcError::new(ErrorCode::Internal, "MCP task failed"))?
}
