//! Per-session MCP config files (Wave 13A).
//!
//! Tamma injects its control-plane MCP server (`tamma mcp`) — and any other instance- or
//! turn-scoped stdio servers — into a harness session by writing a temporary config file inside
//! the instance's **private** profile (`<profile>/run/`), passing it with `--mcp-config`, and
//! deleting it when the session ends. The user's global harness configuration is never read or
//! modified.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::driver::{ErrorKind, McpServerSpec, ProviderError};

/// Most servers a single session may receive.
pub const MAX_MCP_SERVERS: usize = 32;

/// Merges context-level and turn-level servers; a later spec with the same name wins.
pub fn merge_servers(base: &[McpServerSpec], extra: &[McpServerSpec]) -> Vec<McpServerSpec> {
    let mut by_name: BTreeMap<&str, &McpServerSpec> = BTreeMap::new();
    for spec in base.iter().chain(extra) {
        by_name.insert(spec.name.as_str(), spec);
    }
    by_name.into_values().cloned().collect()
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Validates specs before anything is written or spawned.
pub fn validate_servers(specs: &[McpServerSpec]) -> Result<(), ProviderError> {
    if specs.len() > MAX_MCP_SERVERS {
        return Err(ProviderError::unsupported(format!(
            "at most {MAX_MCP_SERVERS} MCP servers per session"
        )));
    }
    for s in specs {
        if !valid_name(&s.name) {
            return Err(ProviderError::unsupported(
                "MCP server names must be 1-64 ASCII letters, digits, `_` or `-`",
            ));
        }
        let bad = |v: &str| v.is_empty() || v.contains('\0') || v.len() > 4096;
        if bad(&s.command) || s.args.iter().any(|a| a.contains('\0') || a.len() > 4096) {
            return Err(ProviderError::unsupported(format!(
                "MCP server `{}` has an invalid command line",
                s.name
            )));
        }
        for (k, v) in &s.env {
            // Tamma's own server may pass its own settings (`TAMMA_HOME`, ...), never a name
            // the launcher owns or a credential other than its agent token.
            let tamma_setting = s.name == "tamma"
                && k.to_ascii_uppercase().starts_with("TAMMA_")
                && !crate::launch_env::is_launcher_name(k)
                && !crate::launch_env::looks_like_credential(k);
            if (crate::launch_env::is_forbidden_override(k)
                && !(s.name == "tamma"
                    && (k == "TAMMA_AGENT_TOKEN"
                        || k == "TAMMA_TURN_TOKEN"
                        || k == tamma_core::AGENT_SESSION_ENV))
                && !tamma_setting)
                || k.is_empty()
                || bad(k)
            {
                return Err(ProviderError::unsupported(format!(
                    "MCP server `{}` may not set environment variable `{k}`",
                    s.name
                )));
            }
            if v.contains('\0') || v.len() > 4096 {
                return Err(ProviderError::unsupported(format!(
                    "MCP server `{}` has an invalid environment value",
                    s.name
                )));
            }
        }
    }
    Ok(())
}

/// How long a CLI waits for a tool of a server Tamma gives it: 24 days, about the longest a
/// timer in Node takes. Such a call can wait for a person's answer, which has no deadline;
/// Tamma bounds everything else in it.
pub const TOOL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(24 * 24 * 60 * 60);

/// The `{"mcpServers": {...}}` document understood by Claude Code and the Agent SDK.
pub fn mcp_servers_json(specs: &[McpServerSpec]) -> Value {
    mcp_servers_json_with_internal_tamma_env(specs, &[])
}

fn mcp_servers_json_with_internal_tamma_env(
    specs: &[McpServerSpec],
    internal_tamma_env: &[(&str, &str)],
) -> Value {
    let mut servers = Map::new();
    for s in specs {
        let mut env = s.env.clone();
        if s.name == "tamma" {
            for (k, v) in internal_tamma_env {
                env.insert((*k).to_owned(), (*v).to_owned());
            }
        }
        servers.insert(
            s.name.clone(),
            json!({
                "type": "stdio",
                "command": s.command,
                "args": s.args,
                "env": env,
                // Without it Claude Code gives up on a call it hears nothing of for 30 minutes.
                "timeout": u64::try_from(TOOL_TIMEOUT.as_millis()).unwrap_or(u64::MAX),
            }),
        );
    }
    Value::Object(servers)
}

/// Some harnesses encode server settings in process arguments. Pass only a private file
/// path through those transports and let the Tamma MCP process read its credential.
pub(crate) fn private_agent_config(
    root: &Path,
    servers: &mut [McpServerSpec],
) -> Result<Option<McpConfigFile>, ProviderError> {
    let Some(server) = servers.iter_mut().find(|s| {
        s.name == "tamma"
            && (s.env.contains_key("TAMMA_AGENT_TOKEN") || s.env.contains_key("TAMMA_TURN_TOKEN"))
    }) else {
        return Ok(None);
    };
    let file = McpConfigFile::write(root, std::slice::from_ref(server))?;
    server.env.remove("TAMMA_AGENT_TOKEN");
    server.env.remove("TAMMA_TURN_TOKEN");
    server.env.remove("TAMMA_TURN_ID");
    // The handshake nonce is read from the same owner-only file: never also in the harness's
    // own config (OpenCode's `OPENCODE_CONFIG_CONTENT`) or process arguments.
    server.env.remove(crate::mcp_visibility::HANDSHAKE_ENV);
    server.env.insert(
        "TAMMA_AGENT_CONFIG".into(),
        file.path().to_string_lossy().into_owned(),
    );
    Ok(Some(file))
}

/// A temporary MCP config file; removed on drop.
#[derive(Debug)]
pub struct McpConfigFile {
    path: PathBuf,
}

impl McpConfigFile {
    /// Writes `specs` to a fresh owner-only file under `<private_root>/run/`.
    pub fn write(private_root: &Path, specs: &[McpServerSpec]) -> Result<Self, ProviderError> {
        Self::write_with_internal_tamma_env(private_root, specs, &[])
    }

    /// Writes `specs` after validating all caller-supplied entries, then injects internal
    /// daemon-only environment variables (such as the per-turn sandbox MCP bypass secret) strictly
    /// into Tamma's own `"tamma"` server entry inside the owner-only config file.
    pub(crate) fn write_with_internal_tamma_env(
        private_root: &Path,
        specs: &[McpServerSpec],
        internal_tamma_env: &[(&str, &str)],
    ) -> Result<Self, ProviderError> {
        Self::write_with_internal_and_project_servers(
            private_root,
            specs,
            internal_tamma_env,
            &BTreeMap::new(),
        )
    }

    /// Like [`Self::write_with_internal_tamma_env`], also merging explicitly approved project MCP
    /// server definitions without ever overwriting `"tamma"` or any explicit server in `specs`.
    pub(crate) fn write_with_internal_and_project_servers(
        private_root: &Path,
        specs: &[McpServerSpec],
        internal_tamma_env: &[(&str, &str)],
        approved_project_servers: &BTreeMap<String, Value>,
    ) -> Result<Self, ProviderError> {
        validate_servers(specs)?;
        let dir = private_root.join("run");
        let io = |e: crate::error::HubError| {
            ProviderError::new(
                ErrorKind::Unavailable,
                format!("cannot write the session MCP config: {e}"),
            )
        };
        let path = dir.join(format!("mcp-{}.json", uuid::Uuid::new_v4().simple()));
        let mut servers = match mcp_servers_json_with_internal_tamma_env(specs, internal_tamma_env)
        {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        for (name, cfg) in approved_project_servers {
            if !name.eq_ignore_ascii_case("tamma") && !servers.contains_key(name) {
                servers.insert(name.clone(), cfg.clone());
            }
        }
        let body = serde_json::to_vec_pretty(&json!({
            "mcpServers": Value::Object(servers)
        }))
        .map_err(|e| ProviderError::new(ErrorKind::Unknown, e.to_string()))?;
        crate::persist::write_bytes_atomic(&path, &body).map_err(io)?;
        Ok(McpConfigFile { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for McpConfigFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_isolated_config_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let spec = McpServerSpec::new("tamma", "tamma")
            .arg("mcp")
            .env("TAMMA_HOME", "/srv/tamma");
        let path;
        {
            let f = McpConfigFile::write(dir.path(), std::slice::from_ref(&spec)).unwrap();
            path = f.path().to_path_buf();
            assert!(path.starts_with(dir.path().join("run")));
            let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(v["mcpServers"]["tamma"]["command"], "tamma");
            assert_eq!(v["mcpServers"]["tamma"]["args"][0], "mcp");
            assert_eq!(v["mcpServers"]["tamma"]["type"], "stdio");
            // A person's answer inside a call has no deadline.
            assert_eq!(v["mcpServers"]["tamma"]["timeout"], 24 * 86_400_000_u64);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&path).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
        }
        assert!(!path.exists(), "config is removed when the session ends");
    }

    #[test]
    fn agent_credential_lives_in_the_private_file_until_the_dispatch_ends() {
        let dir = tempfile::tempdir().unwrap();
        let mut servers =
            [McpServerSpec::new("tamma", "tamma").env("TAMMA_AGENT_TOKEN", "fixture")];
        let file = private_agent_config(dir.path(), &mut servers)
            .unwrap()
            .unwrap();
        let path = file.path().to_owned();
        let config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            config["mcpServers"]["tamma"]["env"]["TAMMA_AGENT_TOKEN"],
            "fixture"
        );
        assert!(!servers[0].env.contains_key("TAMMA_AGENT_TOKEN"));
        assert_eq!(servers[0].env["TAMMA_AGENT_CONFIG"], path.to_string_lossy());
        drop(file);
        assert!(!path.exists());
    }

    #[test]
    fn the_handshake_nonce_lives_only_in_the_private_file_when_there_is_one() {
        let dir = tempfile::tempdir().unwrap();
        let hs = crate::mcp_visibility::HANDSHAKE_ENV;
        let mut servers = [McpServerSpec::new("tamma", "tamma")
            .env("TAMMA_TURN_TOKEN", "fixture")
            .env("TAMMA_TURN_ID", "t1")
            .env(hs, "nonce-1")];
        let file = private_agent_config(dir.path(), &mut servers)
            .unwrap()
            .unwrap();
        let config: Value = serde_json::from_slice(&std::fs::read(file.path()).unwrap()).unwrap();
        assert_eq!(config["mcpServers"]["tamma"]["env"][hs], "nonce-1");
        assert!(!servers[0].env.contains_key(hs));
        // No credential, no private file: the nonce stays in the server's own env.
        let mut plain = [McpServerSpec::new("tamma", "tamma").env(hs, "nonce-2")];
        assert!(private_agent_config(dir.path(), &mut plain)
            .unwrap()
            .is_none());
        assert_eq!(plain[0].env[hs], "nonce-2");
    }

    #[test]
    fn rejects_bad_names_and_credential_env() {
        assert!(validate_servers(&[McpServerSpec::new("bad name", "x")]).is_err());
        assert!(validate_servers(&[McpServerSpec::new("ok", "x").env("API_TOKEN", "v")]).is_err());
        assert!(validate_servers(&[McpServerSpec::new("ok", "")]).is_err());
        // Only Tamma's own server passes its own settings, never the launcher's names.
        let tamma = |k: &str| validate_servers(&[McpServerSpec::new("tamma", "tamma").env(k, "v")]);
        assert!(tamma("TAMMA_HOME").is_ok());
        assert!(tamma("TAMMA_AGENT_TOKEN").is_ok());
        for k in [
            "TAMMA_USER_SESSION_SECRET",
            "TAMMA_CONSENT_EXECUTABLE",
            "TAMMA_OTHER_SECRET",
            crate::sandbox::MCP_BYPASS_TOKEN_ENV,
            "HOME",
        ] {
            assert!(tamma(k).is_err(), "{k}");
        }
        assert!(validate_servers(&[McpServerSpec::new("ok", "x").env("TAMMA_HOME", "v")]).is_err());
        let a = McpServerSpec::new("t", "a");
        let b = McpServerSpec::new("t", "b");
        let merged = merge_servers(&[a], &[b]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].command, "b");
    }

    #[test]
    fn internal_tamma_env_injects_only_into_tamma_server_after_validation() {
        let dir = tempfile::tempdir().unwrap();
        let specs = vec![
            McpServerSpec::new("tamma", "/bin/tamma")
                .arg("--no-bootstrap")
                .arg("mcp")
                .env(tamma_core::AGENT_SESSION_ENV, "1"),
            McpServerSpec::new("other", "/bin/other"),
        ];
        let file = McpConfigFile::write_with_internal_tamma_env(
            dir.path(),
            &specs,
            &[(crate::sandbox::MCP_BYPASS_TOKEN_ENV, "secret-bypass")],
        )
        .unwrap();
        let doc: Value = serde_json::from_slice(&std::fs::read(file.path()).unwrap()).unwrap();
        assert_eq!(
            doc["mcpServers"]["tamma"]["env"][crate::sandbox::MCP_BYPASS_TOKEN_ENV],
            "secret-bypass"
        );
        assert!(doc["mcpServers"]["other"]["env"]
            .get(crate::sandbox::MCP_BYPASS_TOKEN_ENV)
            .is_none());
    }
}
