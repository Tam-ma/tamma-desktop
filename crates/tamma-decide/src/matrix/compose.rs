//! What `docker compose up` starts, read from the project's compose files: whether a service
//! is privileged or mounts anything outside the run folder, and whether the Docker engine it
//! talks to may be another computer's. The facts `container.run` (60) needs. Anything this
//! reading cannot settle counts as the risky case (`container.run.host`, 95): a file it cannot
//! read or parse, a value it cannot see (`${VAR}`), another file it pulls in (`include`,
//! `extends`, `env_file`-set compose variables), a Docker context or host it cannot place.
//!
//! Every file is read through [`super::host_disk`], so the SaaS's shell reader, which never
//! looks at its own computer, finds none and reads every `docker compose up` as risky.

use std::path::{Path, PathBuf};

use serde_yaml_ng::Value;
use sha2::{Digest, Sha256};

use super::inherited_env::InheritedEnv;

/// The files `docker compose` reads from the project folder when none is named: the first
/// present of the four, then its override file. All present are read here.
const COMPOSE_FILES: &[&str] = &[
    "compose.yaml",
    "compose.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
    "compose.override.yaml",
    "compose.override.yml",
    "docker-compose.override.yaml",
    "docker-compose.override.yml",
];

/// The largest compose, `.env` or Docker config file read.
const MAX_FILE_BYTES: u64 = 256 * 1024;

/// Variables that point `docker compose` at other files, folders, settings or engines.
const STEERING_VARS: &[&str] = &[
    "DOCKER_HOST",
    "DOCKER_CONTEXT",
    "DOCKER_CONFIG",
    "DOCKER_TLS_VERIFY",
    "DOCKER_CERT_PATH",
    "COMPOSE_FILE",
    "COMPOSE_PATH_SEPARATOR",
    "COMPOSE_PROJECT_DIRECTORY",
    "COMPOSE_PROFILES",
];

/// Service keys that give a container more of the host than its own namespaces: any of them
/// present counts as privileged, whatever its value.
const HOST_ACCESS_KEYS: &[&str] = &[
    "cap_add",
    "devices",
    "device_cgroup_rules",
    "security_opt",
    "volumes_from",
    "pid",
    "ipc",
    "uts",
    "userns_mode",
    "cgroup",
    "cgroup_parent",
    "network_mode",
    "sysctls",
    "gpus",
    "runtime",
    "isolation",
];

/// The facts for `container.run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ComposeFacts {
    /// A service is privileged, or has access to the host beyond a plain container.
    pub privileged: bool,
    /// A service mounts or builds from a place outside the run folder, or the engine may be
    /// another computer's (a remote context or `DOCKER_HOST`), or the files could not be read.
    pub outside: bool,
}

impl ComposeFacts {
    pub(crate) const RISKY: Self = Self {
        privileged: true,
        outside: true,
    };
}

/// What `docker compose up` in `dir` starts. `home` is the agent's home folder, where Docker
/// keeps its current context; `env` the environment the agent's shell inherits; `in_run`
/// whether a path, relative to `dir` as compose reads it, is inside the run folder.
pub(crate) fn up_in(
    dir: &Path,
    home: Option<&Path>,
    env: &InheritedEnv,
    in_run: impl Fn(&str) -> bool,
) -> ComposeFacts {
    if STEERING_VARS.iter().any(|v| env.may_be_set(v)) || !local_engine(home) {
        return ComposeFacts::RISKY;
    }
    if !dot_env_steers_nothing(dir) {
        return ComposeFacts::RISKY;
    }
    let mut facts = ComposeFacts {
        privileged: false,
        outside: false,
    };
    let mut any = false;
    for name in COMPOSE_FILES {
        let path = dir.join(name);
        if !super::host_disk::exists(&path) {
            continue;
        }
        any = true;
        let Some(file) = read_file(&path).and_then(|text| file_facts(&text, &in_run)) else {
            return ComposeFacts::RISKY;
        };
        facts.privileged |= file.privileged;
        facts.outside |= file.outside;
    }
    // With none here, compose looks in the folders above, which are not the run's.
    if any {
        facts
    } else {
        ComposeFacts::RISKY
    }
}

/// A file's text, when it is a regular file of at most [`MAX_FILE_BYTES`].
fn read_file(path: &Path) -> Option<String> {
    let meta = super::host_disk::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    super::host_disk::read_to_string(path).ok()
}

/// Whether the project's `.env`, which compose reads for its own settings, sets none of them.
fn dot_env_steers_nothing(dir: &Path) -> bool {
    let path = dir.join(".env");
    if !super::host_disk::exists(&path) {
        return true;
    }
    read_file(&path).is_some_and(|text| !text.contains("COMPOSE_") && !text.contains("DOCKER_"))
}

/// Whether the Docker engine is this computer's: no current context, the default one, or one
/// whose endpoint is a local socket or pipe. Anything unreadable is not.
fn local_engine(home: Option<&Path>) -> bool {
    let Some(home) = home else {
        return false;
    };
    let docker = home.join(".docker");
    let config = docker.join("config.json");
    if !super::host_disk::exists(&config) {
        return true;
    }
    let Some(config) =
        read_file(&config).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
    else {
        return false;
    };
    let context = match config.get("currentContext") {
        None => return true,
        Some(serde_json::Value::String(name)) if name.is_empty() || name == "default" => {
            return true
        }
        Some(serde_json::Value::String(name)) => name.clone(),
        Some(_) => return false,
    };
    let meta: PathBuf = docker
        .join("contexts")
        .join("meta")
        .join(hex::encode(Sha256::digest(context.as_bytes())))
        .join("meta.json");
    read_file(&meta)
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|m| {
            m.pointer("/Endpoints/docker/Host")
                .and_then(serde_json::Value::as_str)
                .map(|host| host.starts_with("unix://") || host.starts_with("npipe://"))
        })
        .unwrap_or(false)
}

/// One compose file's facts, or `None` when it cannot be read whole.
fn file_facts(text: &str, in_run: &impl Fn(&str) -> bool) -> Option<ComposeFacts> {
    let root: Value = serde_yaml_ng::from_str(text).ok()?;
    let root = root.as_mapping()?;
    let mut facts = ComposeFacts {
        privileged: false,
        outside: false,
    };
    for (key, value) in root {
        match key.as_str()? {
            // Other files, folded in.
            "include" => return None,
            "services" => {
                for (_, service) in value.as_mapping()? {
                    let service = service_facts(service, in_run)?;
                    facts.privileged |= service.privileged;
                    facts.outside |= service.outside;
                }
            }
            // A named volume with driver options can bind any host folder.
            "volumes" => {
                if let Some(volumes) = value.as_mapping() {
                    facts.outside |= volumes.iter().any(|(_, v)| {
                        v.as_mapping()
                            .is_some_and(|m| m.iter().any(|(k, _)| k.as_str() != Some("name")))
                    });
                }
            }
            // Secrets and configs read from files: each must be in the run.
            "secrets" | "configs" => {
                for (_, entry) in value.as_mapping()? {
                    if let Some(file) = entry.get("file") {
                        facts.outside |= !file.as_str().is_some_and(|f| plain(f) && in_run(f));
                    }
                }
            }
            _ => {}
        }
    }
    Some(facts)
}

/// One service's facts, or `None` when it cannot be read whole.
fn service_facts(service: &Value, in_run: &impl Fn(&str) -> bool) -> Option<ComposeFacts> {
    let service = service.as_mapping()?;
    let mut facts = ComposeFacts {
        privileged: false,
        outside: false,
    };
    for (key, value) in service {
        let key = key.as_str()?;
        match key {
            // Another file's service, or keys merged in from elsewhere.
            "extends" | "<<" => return None,
            "privileged" => facts.privileged |= value.as_bool() != Some(false),
            k if HOST_ACCESS_KEYS.contains(&k) => facts.privileged = true,
            "volumes" => {
                for volume in value.as_sequence()? {
                    facts.outside |= !volume_in_run(volume, in_run);
                }
            }
            "build" => {
                let context = match value {
                    Value::String(c) => Some(c.as_str()),
                    Value::Mapping(_) => value.get("context").map_or(Some("."), Value::as_str),
                    _ => None,
                };
                facts.outside |= !context.is_some_and(|c| plain(c) && in_run(c));
            }
            _ => {}
        }
    }
    Some(facts)
}

/// Whether a service's volume mounts only a named volume, a tmpfs or a folder in the run.
fn volume_in_run(volume: &Value, in_run: &impl Fn(&str) -> bool) -> bool {
    match volume {
        // `SOURCE:TARGET[:MODE]`, or only `TARGET` (an anonymous volume).
        Value::String(spec) => {
            if !plain(spec) || spec.contains('\\') {
                return false;
            }
            let mut fields = spec.split(':');
            let first = fields.next().unwrap_or_default();
            match fields.next() {
                None => true,
                Some(_) if named_volume(first) => true,
                Some(_) => in_run(first),
            }
        }
        Value::Mapping(_) => {
            let source = volume.get("source").and_then(Value::as_str);
            match volume.get("type").and_then(Value::as_str) {
                Some("volume") => source.is_none_or(|s| plain(s) && named_volume(s)),
                Some("tmpfs") => true,
                Some("bind") => source.is_some_and(|s| plain(s) && in_run(s)),
                _ => false,
            }
        }
        _ => false,
    }
}

/// A named volume: a name, not a path (`data`, `db_data`).
fn named_volume(source: &str) -> bool {
    !source.is_empty()
        && source
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        && !source.starts_with('.')
}

/// A value compose uses as written: no `${VAR}` it would fill in first.
fn plain(value: &str) -> bool {
    !value.contains('$')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(text: &str) -> Option<ComposeFacts> {
        // In the run: a relative path that does not climb out.
        file_facts(text, &|p: &str| {
            !p.starts_with(['/', '~']) && !p.split('/').any(|s| s == "..")
        })
    }

    const SAFE: ComposeFacts = ComposeFacts {
        privileged: false,
        outside: false,
    };

    /// The whole reading, from real folders, the same on every OS: a plain local file in the
    /// folder is safe; no file, a remote engine, or a `.env` that steers compose is risky.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn up_in_reads_the_folder_and_the_engine_on_every_os() {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let env = InheritedEnv::empty_known();
        let in_run = |p: &str| !p.starts_with(['/', '~', '\\']) && !p.contains("..");
        assert_eq!(
            up_in(dir.path(), Some(home.path()), &env, in_run),
            ComposeFacts::RISKY
        );
        std::fs::write(
            dir.path().join("compose.yaml"),
            "services:\n  web:\n    image: nginx\n    volumes:\n      - ./src:/app/src\n",
        )
        .unwrap();
        assert_eq!(up_in(dir.path(), Some(home.path()), &env, in_run), SAFE);
        assert_eq!(up_in(dir.path(), None, &env, in_run), ComposeFacts::RISKY);
        std::fs::create_dir_all(home.path().join(".docker")).unwrap();
        std::fs::write(
            home.path().join(".docker").join("config.json"),
            r#"{"currentContext":"default"}"#,
        )
        .unwrap();
        assert_eq!(up_in(dir.path(), Some(home.path()), &env, in_run), SAFE);
        std::fs::write(
            home.path().join(".docker").join("config.json"),
            r#"{"currentContext":"prod"}"#,
        )
        .unwrap();
        assert_eq!(
            up_in(dir.path(), Some(home.path()), &env, in_run),
            ComposeFacts::RISKY
        );
        std::fs::remove_file(home.path().join(".docker").join("config.json")).unwrap();
        std::fs::write(dir.path().join(".env"), "DOCKER_HOST=ssh://prod\n").unwrap();
        assert_eq!(
            up_in(dir.path(), Some(home.path()), &env, in_run),
            ComposeFacts::RISKY
        );
    }

    #[test]
    fn a_plain_local_file_is_neither_privileged_nor_outside() {
        for text in [
            "services:\n  web:\n    image: nginx\n    ports: [\"8080:80\"]\n",
            "services:\n  web:\n    build: .\n    volumes:\n      - ./src:/app/src\n      - data:/var/lib/data\n      - /tmp/cache\nvolumes:\n  data: {}\n",
            "services:\n  db:\n    image: postgres\n    privileged: false\n    volumes:\n      - type: volume\n        source: db\n        target: /var/lib/postgresql\n      - type: bind\n        source: ./init\n        target: /docker-entrypoint-initdb.d\n",
        ] {
            assert_eq!(facts(text), Some(SAFE), "{text}");
        }
    }

    #[test]
    fn host_access_mounts_outside_and_unread_values_count() {
        for (text, privileged, outside) in [
            ("services:\n  a:\n    image: x\n    privileged: true\n", true, false),
            ("services:\n  a:\n    image: x\n    cap_add: [SYS_ADMIN]\n", true, false),
            ("services:\n  a:\n    image: x\n    network_mode: host\n", true, false),
            ("services:\n  a:\n    image: x\n    volumes: [\"/:/host\"]\n", false, true),
            ("services:\n  a:\n    image: x\n    volumes: [\"../:/up\"]\n", false, true),
            ("services:\n  a:\n    image: x\n    volumes: [\"~/.ssh:/root/.ssh\"]\n", false, true),
            ("services:\n  a:\n    image: x\n    volumes: [\"${HOME}:/h\"]\n", false, true),
            ("services:\n  a:\n    build: ..\n", false, true),
            ("services:\n  a:\n    image: x\nvolumes:\n  v:\n    driver_opts: {type: none, o: bind, device: /}\n", false, true),
            ("services:\n  a:\n    image: x\nsecrets:\n  s:\n    file: /etc/shadow\n", false, true),
        ] {
            assert_eq!(
                facts(text),
                Some(ComposeFacts { privileged, outside }),
                "{text}"
            );
        }
        for text in [
            "include:\n  - other.yaml\nservices: {}\n",
            "services:\n  a:\n    extends: {file: ../base.yaml, service: a}\n",
            "services: [a]\n",
            "not: [valid\n",
            "---\nservices: {}\n---\nservices: {}\n",
        ] {
            assert_eq!(facts(text), None, "{text}");
        }
    }
}
