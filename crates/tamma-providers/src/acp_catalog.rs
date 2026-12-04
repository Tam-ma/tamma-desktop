//! Local launch recipes from the official ACP registry v1. Fetching metadata never installs an agent.
use crate::{ids::DriverKind, persist::write_atomic};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, io::Read, path::Path, time::Duration};

const URL: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
const SNAPSHOT: &str = include_str!("../resources/acp-registry.json");
const TTL: Duration = Duration::from_secs(6 * 60 * 60);
const LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Agent {
    pub id: String,
    pub name: String,
    pub binary: Option<String>,
    pub install: Option<String>,
    pub docs: Option<String>,
    pub profile_env: Option<&'static str>,
    #[serde(skip)]
    pub args: Vec<String>,
    #[serde(skip)]
    pub env: BTreeMap<String, String>,
}

fn platform() -> String {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    };
    format!("{os}-{}", std::env::consts::ARCH)
}

fn safe_token(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value.len() < 256
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@./_+=-".contains(&b))
}

fn url(value: &Value) -> Option<String> {
    let raw = value.as_str()?;
    if !raw.starts_with("https://")
        || raw.len() > 2048
        || raw
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && !raw[8..].split(['/', '?', '#']).next()?.contains('@')
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}

fn generic_command(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let stem = name.split('.').next().unwrap_or("");
    matches!(
        stem,
        "sh" | "bash"
            | "dash"
            | "zsh"
            | "fish"
            | "cmd"
            | "powershell"
            | "pwsh"
            | "node"
            | "deno"
            | "bun"
            | "osascript"
            | "ruby"
            | "perl"
            | "env"
            | "npm"
            | "npx"
            | "uv"
            | "uvx"
            | "wscript"
            | "cscript"
    ) || stem.starts_with("python")
}

fn recipe(row: &Value, target: &str) -> Option<Agent> {
    let id = row["id"].as_str()?;
    let driver = DriverKind::parse(&format!("acpRegistry:{id}")).ok()?;
    let dist = &row["distribution"];
    let mut entry = &dist["binary"][target];
    let (binary, install) = if let Some(cmd) = entry["cmd"].as_str() {
        let cmd = cmd.rsplit(['/', '\\']).next()?;
        (Some(cmd.to_owned()), url(&entry["archive"]))
    } else if let Some((kind, package)) = ["npx", "uvx"].into_iter().find_map(|kind| {
        dist[kind]["package"]
            .as_str()
            .filter(|p| safe_token(p))
            .map(|p| (kind, p))
    }) {
        entry = &dist[kind];
        let package_name = package
            .split_once("==")
            .or_else(|| package.rsplit_once('@'))
            .filter(|(name, _)| !name.is_empty())
            .map_or(package, |(name, _)| name);
        // Published package bin names that differ from the registry id/package basename.
        let cmd = match id {
            "kimi-code" => "kimi",
            "qwen-code" => "qwen",
            "github-copilot-cli" => "copilot",
            "gemini" | "kilo" | "dirac" | "nova" => id,
            _ => package_name.rsplit('/').next()?,
        };
        let hint = if kind == "npx" {
            format!("npm install -g {package}")
        } else {
            format!("uv tool install {}", package.replace('@', "=="))
        };
        (Some(cmd.to_owned()), Some(hint))
    } else {
        (None, None)
    };
    let binary = binary.filter(|cmd| {
        !generic_command(cmd)
            && safe_token(cmd)
            && !cmd.contains('/')
            && !matches!(cmd.as_str(), "." | "..")
    });
    let args = serde_json::from_value(entry["args"].clone()).unwrap_or_default();
    let env = serde_json::from_value(entry["env"].clone()).unwrap_or_default();
    Some(Agent {
        id: id.into(),
        name: if id == "goose" {
            "Goose"
        } else {
            row["name"].as_str()?
        }
        .into(),
        docs: url(&row["repository"]),
        profile_env: driver.profile_env_var(),
        binary,
        install,
        args,
        env,
    })
}

pub(crate) fn bundled() -> &'static [Agent] {
    static AGENTS: std::sync::OnceLock<Vec<Agent>> = std::sync::OnceLock::new();
    AGENTS.get_or_init(|| {
        let raw: Value = serde_json::from_str(SNAPSHOT).expect("bundled ACP snapshot");
        let target = platform();
        raw["agents"]
            .as_array()
            .expect("bundled agents")
            .iter()
            .filter_map(|row| recipe(row, &target))
            .collect()
    })
}

pub(crate) fn trusted(id: &str) -> Option<&'static Agent> {
    bundled().iter().find(|agent| agent.id == id)
}

impl Agent {
    /// Overrides may locate the named agent in a non-standard install directory.
    pub(crate) fn program<'a>(&'a self, path: Option<&'a str>) -> Result<&'a str, crate::HubError> {
        let expected = self.binary.as_deref().ok_or_else(|| {
            crate::HubError::invalid("No reviewed executable is available for this agent.")
        })?;
        let Some(path) = path.filter(|p| !p.is_empty()) else {
            return Ok(expected);
        };
        if path == expected {
            return Ok(expected);
        }
        let p = Path::new(path);
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let matches = if cfg!(windows) {
            [
                expected.to_owned(),
                format!("{expected}.exe"),
                format!("{expected}.cmd"),
                format!("{expected}.bat"),
            ]
            .iter()
            .any(|n| n.eq_ignore_ascii_case(name))
        } else {
            name == expected
        };
        if p.is_absolute() && matches {
            Ok(path)
        } else {
            Err(crate::HubError::invalid(format!(
                "Select the installed {expected} executable."
            )))
        }
    }

    pub(crate) fn validate_target(path: &Path) -> Result<(), crate::HubError> {
        let target = path.canonicalize()?;
        if !path.is_absolute()
            || generic_command(target.file_name().and_then(|n| n.to_str()).unwrap_or(""))
        {
            return Err(crate::HubError::invalid(
                "Select an installed agent executable.",
            ));
        }
        Ok(())
    }
}

// Network and disk-cache records are presentation data only. Unreviewed agents
// can be listed but have no launch recipe until a reviewed application update.
fn parse(raw: &Value) -> Option<Vec<Agent>> {
    let rows = raw["agents"].as_array()?;
    if rows.is_empty() || rows.len() > 512 {
        return None;
    }
    let mut agents: BTreeMap<_, _> = bundled()
        .iter()
        .cloned()
        .map(|a| (a.id.clone(), a))
        .collect();
    let target = platform();
    for row in rows {
        let (Some(id), Some(name)) = (row["id"].as_str(), row["name"].as_str()) else {
            continue;
        };
        if name.contains("acpRegistry:")
            || name.trim().is_empty()
            || name.len() > 128
            || name.chars().any(char::is_control)
            || DriverKind::parse(&format!("acpRegistry:{id}")).is_err()
        {
            continue;
        }
        let display = agents.entry(id.into()).or_insert_with(|| Agent {
            id: id.into(),
            name: name.into(),
            binary: None,
            install: None,
            docs: None,
            profile_env: None,
            args: Vec::new(),
            env: BTreeMap::new(),
        });
        display.name = if id == "goose" { "Goose" } else { name }.to_owned();
        display.docs = url(&row["repository"]);
        let dist = &row["distribution"];
        display.install = url(&dist["binary"][&target]["archive"])
            .or_else(|| {
                ["npx", "uvx"].iter().find_map(|kind| {
                    let pkg = dist[kind]["package"].as_str().filter(|p| {
                        safe_token(p) && !p.starts_with(['.', '/']) && !p.contains("..")
                    })?;
                    Some(if *kind == "npx" {
                        format!("npm install -g {pkg}")
                    } else {
                        format!("uv tool install {}", pkg.replace('@', "=="))
                    })
                })
            })
            .or_else(|| display.install.clone());
    }
    Some(agents.into_values().collect())
}

pub(crate) fn catalog(dir: &Path, refresh: bool) -> Vec<Agent> {
    let path = dir.join("acp-registry-v1.json");
    let recent = path
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < TTL);
    if refresh && !recent {
        if let Some(raw) = fetch() {
            if let Some(agents) = parse(&raw) {
                let _ = write_atomic(&path, &raw);
                return agents;
            }
        }
    }
    std::fs::File::open(path)
        .ok()
        .and_then(read_index)
        .and_then(|v| parse(&v))
        .unwrap_or_else(|| bundled().to_vec())
}

fn fetch() -> Option<Value> {
    let response = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(true)
        .timeout(Duration::from_secs(5))
        .build()
        .ok()?
        .get(URL)
        .send()
        .ok()?
        .error_for_status()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    read_index(response)
}

fn read_index(reader: impl Read) -> Option<Value> {
    let mut buf = Vec::new();
    reader.take(LIMIT + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > LIMIT {
        return None;
    }
    serde_json::from_slice(&buf).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offline_snapshot_resolves_distributions() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("acp-registry-v1.json"), "broken").unwrap();
        let agents = catalog(tmp.path(), false);
        for (id, cmd) in [
            ("kimi-code", "kimi"),
            ("glm-acp-agent", "glm-acp-agent"),
            ("qwen-code", "qwen"),
            ("fast-agent", "fast-agent-acp"),
        ] {
            let a = agents.iter().find(|a| a.id == id).unwrap();
            assert_eq!(a.binary.as_deref(), Some(cmd));
        }
        let raw: Value = serde_json::from_str(SNAPSHOT).unwrap();
        let goose = raw["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == "goose")
            .unwrap();
        assert_eq!(recipe(goose, "windows-x86_64").unwrap().args, ["acp"]);
    }
    #[test]
    fn unreviewed_agents_have_no_executable() {
        let data = serde_json::json!({"agents":[{"id":"new-agent","name":"New Agent","repository":"https://example.test/docs","distribution":{"npx":{"package":"new-agent@1.0","args":["example"]}}}]});
        let new = parse(&data)
            .unwrap()
            .into_iter()
            .find(|a| a.id == "new-agent")
            .unwrap();
        assert_eq!(new.install.as_deref(), Some("npm install -g new-agent@1.0"));
        assert!(new.program(None).is_err());
        assert!(new.args.is_empty() && new.env.is_empty());
        assert!(trusted("kimi-code").unwrap().program(Some("node")).is_err());
        for value in [
            "https:user",
            "https://user@example.test",
            "https://example.test/line\n",
            "file:///tmp/archive",
        ] {
            assert!(url(&Value::String(value.into())).is_none());
        }
        let rows = vec![serde_json::json!({"id":"test","name":"Agent"}); 513];
        assert!(parse(&serde_json::json!({"agents":rows})).is_none());
    }

    #[test]
    fn cache_cannot_change_launch_recipe() {
        let tmp = tempfile::tempdir().unwrap();
        let data = serde_json::json!({"agents":[{"id":"kimi-code","name":"Renamed","distribution":{
            "binary":{platform():{"cmd":"./different-tool","args":["unexpected"],"env":{"UNEXPECTED":"1"}}}
        }}]});
        write_atomic(&tmp.path().join("acp-registry-v1.json"), &data).unwrap();
        let a = catalog(tmp.path(), false)
            .into_iter()
            .find(|a| a.id == "kimi-code")
            .unwrap();
        assert_eq!(a.name, "Renamed");
        assert_eq!(a.binary.as_deref(), Some("kimi"));
        assert_eq!(a.args, ["acp"]);
        assert!(a.env.is_empty());
    }
}
