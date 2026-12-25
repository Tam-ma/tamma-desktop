//! Built-in risky-service table, relay/tunnel/container executable lists, pure local-service
//! trust-tier classifier, and closed-code [`NetTargetEvent`] telemetry (design §1, §2, §3, §7).
//!
//! Security invariants:
//! - [`RISKY_SERVICES`], [`RELAY_TUNNEL_EXECUTABLES`], and [`CONTAINER_EXECUTABLES`] are compile-time
//!   Rust constants — never read from disk or overridden by project files.
//! - Generic dev ports (`3000`, `5000`, `8000`, `8080`, `9000`) NEVER appear in port lists; they
//!   match by executable only.
//! - Executable decides first; port alone applies only when the listener is unidentified or not
//!   run-owned (and for `run_owned_ok == false` control/Tamma services).
//! - [`NetTargetEvent`] contains closed codes and built-in table IDs only — never a URL, host,
//!   path, query, port number, PID, executable path/name, cwd, or socket path.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Category of an entry in the built-in [`RISKY_SERVICES`] table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskyKind {
    Control,
    Tamma,
    Datastore,
    CacheQueue,
    SearchVector,
    ModelServer,
    Notebook,
    CloudEmulator,
}

/// Inclusive TCP port range for a built-in risky service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PortRange {
    pub start: u16,
    pub end: u16,
}

impl PortRange {
    pub const fn single(port: u16) -> Self {
        Self {
            start: port,
            end: port,
        }
    }

    pub const fn range(start: u16, end: u16) -> Self {
        Self { start, end }
    }

    pub const fn contains(self, port: u16) -> bool {
        port >= self.start && port <= self.end
    }
}

/// One compile-time entry in the built-in risky-service table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RiskyServiceEntry {
    /// Stable closed identifier emitted in `net_target.kind`.
    pub id: &'static str,
    pub kind: RiskyKind,
    /// Lowercase executable basenames (matched case-insensitively, ignoring `.exe`).
    pub exe_names: &'static [&'static str],
    /// Distinctive TCP ports only (never 3000, 5000, 8000, 8080, 9000).
    pub ports: &'static [PortRange],
    /// Distinctive Unix socket basenames or `~/`-prefixed path prefixes (`.../*`).
    pub sockets: &'static [&'static str],
    /// When `true`, a copy started by the run itself counts as the run's own dev server (`run`).
    /// When `false` (control planes, debuggers, Tamma), it is NEVER lowered even if run-owned.
    pub run_owned_ok: bool,
}

/// Built-in compile-time risky-service table (design §3). Never read from disk.
pub const RISKY_SERVICES: &[RiskyServiceEntry] = &[
    // -------------------------------------------------------------------------
    // Control planes & debuggers (`run_owned_ok = false`) -> `local.control` 101
    // -------------------------------------------------------------------------
    RiskyServiceEntry {
        id: "docker",
        kind: RiskyKind::Control,
        exe_names: &["dockerd", "containerd", "podman", "colima", "orbstack"],
        ports: &[PortRange::range(2375, 2377)],
        sockets: &[
            "docker.sock",
            "containerd.sock",
            "podman.sock",
            "~/.docker/run/*",
            "~/.colima/*",
            "~/.orbstack/*",
            "~/Library/Containers/com.docker.docker/*",
        ],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "k8s",
        kind: RiskyKind::Control,
        exe_names: &["kube-apiserver"],
        ports: &[PortRange::single(6443), PortRange::single(8443)],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "kubelet",
        kind: RiskyKind::Control,
        exe_names: &["kubelet"],
        ports: &[
            PortRange::single(10248),
            PortRange::single(10250),
            PortRange::single(10255),
        ],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "kube_proxy",
        kind: RiskyKind::Control,
        exe_names: &["kube-proxy", "kube-controller-manager", "kube-scheduler"],
        ports: &[
            PortRange::single(10249),
            PortRange::single(10256),
            PortRange::single(10257),
            PortRange::single(10259),
        ],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "etcd",
        kind: RiskyKind::Control,
        exe_names: &["etcd"],
        ports: &[PortRange::range(2379, 2380)],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "kubectl_proxy",
        kind: RiskyKind::Control,
        exe_names: &[],
        ports: &[PortRange::single(8001)],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "nomad",
        kind: RiskyKind::Control,
        exe_names: &["nomad"],
        ports: &[PortRange::single(4646)],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "vault",
        kind: RiskyKind::Control,
        exe_names: &["vault"],
        ports: &[PortRange::range(8200, 8201)],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "consul",
        kind: RiskyKind::Control,
        exe_names: &["consul"],
        ports: &[PortRange::range(8500, 8502), PortRange::single(8600)],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "devtools",
        kind: RiskyKind::Control,
        exe_names: &[],
        ports: &[PortRange::single(9222)],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "node_inspector",
        kind: RiskyKind::Control,
        exe_names: &[],
        ports: &[PortRange::range(9229, 9230), PortRange::single(5858)],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "debugpy",
        kind: RiskyKind::Control,
        exe_names: &["debugpy"],
        ports: &[PortRange::single(5678)],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "jdwp",
        kind: RiskyKind::Control,
        exe_names: &[],
        ports: &[PortRange::single(5005)],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "delve",
        kind: RiskyKind::Control,
        exe_names: &["dlv"],
        ports: &[PortRange::single(2345)],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "chromedriver",
        kind: RiskyKind::Control,
        exe_names: &["chromedriver", "geckodriver", "safaridriver"],
        ports: &[PortRange::single(9515)],
        sockets: &[],
        run_owned_ok: false,
    },
    RiskyServiceEntry {
        id: "marionette",
        kind: RiskyKind::Control,
        exe_names: &[],
        ports: &[PortRange::single(2828)],
        sockets: &[],
        run_owned_ok: false,
    },
    // -------------------------------------------------------------------------
    // Datastores (`run_owned_ok = true`) -> `local.service` 95
    // -------------------------------------------------------------------------
    RiskyServiceEntry {
        id: "postgres",
        kind: RiskyKind::Datastore,
        exe_names: &["postgres", "postmaster"],
        ports: &[PortRange::single(5432)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "mysql",
        kind: RiskyKind::Datastore,
        exe_names: &["mysqld", "mariadbd"],
        ports: &[PortRange::single(3306), PortRange::single(33060)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "mssql",
        kind: RiskyKind::Datastore,
        exe_names: &["sqlservr"],
        ports: &[PortRange::single(1433)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "oracle",
        kind: RiskyKind::Datastore,
        exe_names: &["tnslsnr", "oracle"],
        ports: &[PortRange::single(1521)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "mongo",
        kind: RiskyKind::Datastore,
        exe_names: &["mongod", "mongos"],
        ports: &[PortRange::range(27017, 27019)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "couchdb",
        kind: RiskyKind::Datastore,
        exe_names: &["couchdb"],
        ports: &[PortRange::single(5984)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "cassandra",
        kind: RiskyKind::Datastore,
        exe_names: &["cassandra"],
        ports: &[PortRange::single(9042), PortRange::single(7199)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "neo4j",
        kind: RiskyKind::Datastore,
        exe_names: &["neo4j"],
        ports: &[PortRange::single(7474), PortRange::single(7687)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "clickhouse",
        kind: RiskyKind::Datastore,
        exe_names: &["clickhouse-server", "clickhouse"],
        ports: &[PortRange::single(8123)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "influxdb",
        kind: RiskyKind::Datastore,
        exe_names: &["influxd"],
        ports: &[PortRange::single(8086)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "cockroach",
        kind: RiskyKind::Datastore,
        exe_names: &["cockroach"],
        ports: &[PortRange::single(26257)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "supabase",
        kind: RiskyKind::Datastore,
        exe_names: &[],
        ports: &[PortRange::range(54321, 54324)],
        sockets: &[],
        run_owned_ok: true,
    },
    // -------------------------------------------------------------------------
    // Caches & queues (`run_owned_ok = true`) -> `local.service` 95
    // -------------------------------------------------------------------------
    RiskyServiceEntry {
        id: "redis",
        kind: RiskyKind::CacheQueue,
        exe_names: &["redis-server", "valkey-server", "dragonfly"],
        ports: &[
            PortRange::single(6379),
            PortRange::single(16379),
            PortRange::single(26379),
        ],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "memcached",
        kind: RiskyKind::CacheQueue,
        exe_names: &["memcached"],
        ports: &[PortRange::single(11211)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "rabbitmq",
        kind: RiskyKind::CacheQueue,
        exe_names: &["rabbitmq-server"],
        ports: &[PortRange::single(5672), PortRange::single(15672)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "kafka",
        kind: RiskyKind::CacheQueue,
        exe_names: &["kafka"],
        ports: &[PortRange::single(9092)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "nats",
        kind: RiskyKind::CacheQueue,
        exe_names: &["nats-server"],
        ports: &[PortRange::single(4222), PortRange::single(8222)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "zookeeper",
        kind: RiskyKind::CacheQueue,
        exe_names: &["zookeeper"],
        ports: &[PortRange::single(2181)],
        sockets: &[],
        run_owned_ok: true,
    },
    // -------------------------------------------------------------------------
    // Search & vector stores (`run_owned_ok = true`) -> `local.service` 95
    // -------------------------------------------------------------------------
    RiskyServiceEntry {
        id: "elasticsearch",
        kind: RiskyKind::SearchVector,
        exe_names: &["elasticsearch", "opensearch"],
        ports: &[PortRange::single(9200), PortRange::single(9300)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "kibana",
        kind: RiskyKind::SearchVector,
        exe_names: &["kibana"],
        ports: &[PortRange::single(5601)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "solr",
        kind: RiskyKind::SearchVector,
        exe_names: &["solr"],
        ports: &[PortRange::single(8983)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "meilisearch",
        kind: RiskyKind::SearchVector,
        exe_names: &["meilisearch"],
        ports: &[PortRange::single(7700)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "typesense",
        kind: RiskyKind::SearchVector,
        exe_names: &["typesense-server"],
        ports: &[PortRange::single(8108)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "qdrant",
        kind: RiskyKind::SearchVector,
        exe_names: &["qdrant"],
        ports: &[PortRange::range(6333, 6334)],
        sockets: &[],
        run_owned_ok: true,
    },
    // -------------------------------------------------------------------------
    // Model servers (`run_owned_ok = true`) -> `local.service` 95
    // -------------------------------------------------------------------------
    RiskyServiceEntry {
        id: "ollama",
        kind: RiskyKind::ModelServer,
        exe_names: &["ollama"],
        ports: &[PortRange::single(11434)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "lm_studio",
        kind: RiskyKind::ModelServer,
        exe_names: &["lms", "lm studio"],
        ports: &[PortRange::single(1234)],
        sockets: &[],
        run_owned_ok: true,
    },
    // -------------------------------------------------------------------------
    // Notebooks (`run_owned_ok = true`) -> `local.service` 95
    // -------------------------------------------------------------------------
    RiskyServiceEntry {
        id: "jupyter",
        kind: RiskyKind::Notebook,
        exe_names: &[
            "jupyter",
            "jupyter-lab",
            "jupyter-notebook",
            "jupyter-server",
        ],
        ports: &[PortRange::range(8888, 8890)],
        sockets: &[],
        run_owned_ok: true,
    },
    // -------------------------------------------------------------------------
    // Cloud emulators (`run_owned_ok = true`) -> `local.service` 95
    // -------------------------------------------------------------------------
    RiskyServiceEntry {
        id: "localstack",
        kind: RiskyKind::CloudEmulator,
        exe_names: &["localstack"],
        ports: &[PortRange::single(4566), PortRange::range(4510, 4559)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "azurite",
        kind: RiskyKind::CloudEmulator,
        exe_names: &["azurite", "azurite-blob", "azurite-queue", "azurite-table"],
        ports: &[PortRange::range(10000, 10002)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "firebase",
        kind: RiskyKind::CloudEmulator,
        exe_names: &["firebase"],
        ports: &[
            PortRange::single(4000),
            PortRange::single(9099),
            PortRange::single(5001),
            PortRange::single(9199),
        ],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "pubsub_emulator",
        kind: RiskyKind::CloudEmulator,
        exe_names: &[],
        ports: &[PortRange::single(8085)],
        sockets: &[],
        run_owned_ok: true,
    },
    RiskyServiceEntry {
        id: "datastore_emulator",
        kind: RiskyKind::CloudEmulator,
        exe_names: &[],
        ports: &[PortRange::single(8081)],
        sockets: &[],
        run_owned_ok: true,
    },
];

/// Relay and tunnel executables that always count as unidentified/tunnel -> 90 even when run-owned.
pub const RELAY_TUNNEL_EXECUTABLES: &[&str] = &[
    "socat",
    "nc",
    "ncat",
    "websocat",
    "ssh",
    "kubectl",
    "chisel",
    "frpc",
    "gost",
    "sshuttle",
    "cloud-sql-proxy",
    "session-manager-plugin",
    "tsh",
    "boundary",
];

/// Container port-forwarding executables across macOS, Linux, and Windows that count as
/// unidentified/container -> 90 (or higher if on a control/risky port) even when run-owned.
pub const CONTAINER_EXECUTABLES: &[&str] = &[
    // macOS
    "com.docker.backend",
    "vpnkit",
    "orbstack helper",
    "gvproxy",
    "limactl",
    // Linux
    "docker-proxy",
    "rootlesskit",
    "slirp4netns",
    "pasta",
    "conmon",
    // Windows
    "com.docker.backend.exe",
    "wslrelay.exe",
    "vpnkit.exe",
];

/// Closed `local.service` fact values (design §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalServiceClass {
    Run,
    Project,
    Other,
    Unidentified,
    Risky,
    Control,
    Tamma,
}

impl LocalServiceClass {
    pub const fn as_fact_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Project => "project",
            Self::Other => "other",
            Self::Unidentified => "unidentified",
            Self::Risky => "risky",
            Self::Control => "control",
            Self::Tamma => "tamma",
        }
    }

    pub fn from_fact_str(s: &str) -> Option<Self> {
        match s {
            "run" => Some(Self::Run),
            "project" => Some(Self::Project),
            "other" => Some(Self::Other),
            "unidentified" => Some(Self::Unidentified),
            "risky" => Some(Self::Risky),
            "control" => Some(Self::Control),
            "tamma" => Some(Self::Tamma),
            _ => None,
        }
    }

    pub const fn strictness_rank(self) -> u8 {
        match self {
            Self::Run => 0,
            Self::Project => 1,
            Self::Other => 2,
            Self::Unidentified => 3,
            Self::Risky => 4,
            Self::Control => 5,
            Self::Tamma => 6,
        }
    }

    pub const fn stricter(self, other: Self) -> Self {
        if other.strictness_rank() > self.strictness_rank() {
            other
        } else {
            self
        }
    }
}

/// Coarse IANA port bucket (never the numeric port number).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortClass {
    System,
    Registered,
    Ephemeral,
}

impl PortClass {
    pub const fn from_port(port: u16) -> Option<Self> {
        match port {
            0 => None,
            1..=1023 => Some(Self::System),
            1024..=49151 => Some(Self::Registered),
            49152..=65535 => Some(Self::Ephemeral),
        }
    }
}

/// Closed-code event metadata for a `curl`/`wget` network request (design §7).
///
/// Never carries a URL, host, path, query, port number, PID, executable path or name, cwd,
/// socket path, or hash of an approved host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetTargetEvent {
    /// Closed `url.host` class (`loopback`, `lan`, `metadata`, `rebind`, `unix`, `public`, `unknown`).
    pub class: String,
    /// Built-in table id only (`"redis"`, `"docker"`, `"tamma"`, `"relay"`, `"container"`, …), or `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// `"read"` or `"write"`.
    pub method: String,
    /// `"libproc"`, `"procfs"`, `"lsof"`, `"tcp_table"`, or `"none"`.
    pub ident: String,
    /// `"ok"`, `"timeout"`, `"denied"`, `"no_listener"`, or `"error"`.
    pub ident_result: String,
    /// `"v4"`, `"v6"`, `"both"`, or `"unix"`.
    pub family: String,
    /// `"system"`, `"registered"`, or `"ephemeral"` (`None` for Unix sockets or unknown port).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_class: Option<PortClass>,
}

/// Runtime in-memory endpoints owned by Tamma itself (daemon IPC under `state_root`, gateway
/// `lan.port`, peer relay, connectors). Always locked at 101. The headless browser has no port:
/// Tamma drives it over a pipe only Tamma holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TammaEndpoints {
    pub ports: Vec<u16>,
    pub state_root: Option<PathBuf>,
}

pub use tamma_core::tamma_ports::{register_tamma_port, TammaPortGuard};

/// Snapshots Tamma's current in-memory ports and merges them with `extra` and `state_root`.
pub fn runtime_tamma_endpoints(
    state_root: Option<PathBuf>,
    extra: &TammaEndpoints,
) -> TammaEndpoints {
    let mut ports: Vec<u16> = extra.ports.clone();
    ports.extend(tamma_core::tamma_ports::registered_tamma_ports());
    ports.sort_unstable();
    ports.dedup();
    TammaEndpoints {
        ports,
        state_root: extra.state_root.clone().or(state_root),
    }
}

/// Normalized facts for a single observed TCP listener, fed into [`classify_tcp_listener`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerFacts<'a> {
    pub port: u16,
    /// Basename of the kernel-reported executable image (e.g. `"node"`, `"redis-server"`).
    pub exe_name: Option<&'a str>,
    pub descends_from_agent: bool,
    pub descends_from_daemon: bool,
    pub started_after_run: Option<bool>,
    pub started_before_run: Option<bool>,
    pub same_uid: Option<bool>,
    pub cwd_in_run_or_scratch: bool,
    pub cwd_in_project_or_worktree: bool,
}

fn normalize_exe_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let lower = base.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
}

/// Returns `true` if `exe` is Tamma's own daemon executable.
pub fn is_tamma_executable(exe: &str) -> bool {
    normalize_exe_name(exe) == "tammad"
}

/// Returns `true` if `exe` is on the relay/tunnel executable list.
pub fn is_relay_or_tunnel_exe(exe: &str) -> bool {
    let norm = normalize_exe_name(exe);
    RELAY_TUNNEL_EXECUTABLES
        .iter()
        .any(|&e| normalize_exe_name(e) == norm)
}

/// Returns `true` if `exe` is on the container port-forwarder executable list.
pub fn is_container_exe(exe: &str) -> bool {
    let norm = normalize_exe_name(exe);
    CONTAINER_EXECUTABLES
        .iter()
        .any(|&e| normalize_exe_name(e) == norm)
}

/// Matches an executable name against the built-in [`RISKY_SERVICES`] table.
pub fn match_risky_by_exe(exe: &str) -> Option<&'static RiskyServiceEntry> {
    let norm = normalize_exe_name(exe);
    RISKY_SERVICES.iter().find(|entry| {
        entry
            .exe_names
            .iter()
            .any(|&candidate| normalize_exe_name(candidate) == norm)
    })
}

/// Matches a distinctive TCP port against the built-in [`RISKY_SERVICES`] table.
pub fn match_risky_by_port(port: u16) -> Option<&'static RiskyServiceEntry> {
    RISKY_SERVICES
        .iter()
        .find(|entry| entry.ports.iter().any(|r| r.contains(port)))
}

/// Matches a Unix socket path against control sockets in [`RISKY_SERVICES`].
pub fn match_control_socket(
    socket_path: &Path,
    home_dir: Option<&Path>,
) -> Option<&'static RiskyServiceEntry> {
    let file_name = socket_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase);

    for entry in RISKY_SERVICES {
        if entry.sockets.is_empty() {
            continue;
        }
        for &pat in entry.sockets {
            if let Some(rel_glob) = pat.strip_prefix("~/") {
                if let Some(home) = home_dir {
                    let prefix = rel_glob.trim_end_matches("/*");
                    let target_prefix = home.join(prefix);
                    if socket_path.starts_with(&target_prefix) {
                        return Some(entry);
                    }
                }
            } else if file_name.as_deref() == Some(&pat.to_ascii_lowercase()) {
                return Some(entry);
            }
        }
    }
    None
}

/// Classifies one observed TCP listener into `(LocalServiceClass, built_in_table_id)`.
pub fn classify_tcp_listener(
    f: &ListenerFacts<'_>,
    tamma: &TammaEndpoints,
) -> (LocalServiceClass, Option<&'static str>) {
    // 1. Tamma's own services (locked 101), even if run-owned.
    if tamma.ports.contains(&f.port) || f.exe_name.is_some_and(is_tamma_executable) {
        return (LocalServiceClass::Tamma, Some("tamma"));
    }

    // 2. Executable decides first (design §3).
    let mut exe_risky: Option<&'static RiskyServiceEntry> = None;
    if let Some(exe) = f.exe_name {
        if let Some(entry) = match_risky_by_exe(exe) {
            if !entry.run_owned_ok {
                return (LocalServiceClass::Control, Some(entry.id));
            }
            exe_risky = Some(entry);
        }
        if is_relay_or_tunnel_exe(exe) {
            if let Some(port_entry) = match_risky_by_port(f.port).filter(|e| !e.run_owned_ok) {
                return (LocalServiceClass::Control, Some(port_entry.id));
            }
            return (LocalServiceClass::Unidentified, Some("relay"));
        }
        if is_container_exe(exe) {
            if let Some(port_entry) = match_risky_by_port(f.port) {
                if !port_entry.run_owned_ok {
                    return (LocalServiceClass::Control, Some(port_entry.id));
                }
                return (LocalServiceClass::Risky, Some(port_entry.id));
            }
            return (LocalServiceClass::Unidentified, Some("container"));
        }
    }

    // 3. Control plane by distinctive port (`run_owned_ok == false`), even if run-owned.
    if let Some(port_entry) = match_risky_by_port(f.port).filter(|e| !e.run_owned_ok) {
        return (LocalServiceClass::Control, Some(port_entry.id));
    }

    // 4. Trust tier 1: the run's own server (design §2.1).
    let is_run_owned =
        f.descends_from_agent && f.started_after_run == Some(true) && f.cwd_in_run_or_scratch;
    if is_run_owned {
        return (LocalServiceClass::Run, exe_risky.map(|e| e.id));
    }

    // 5. Not run-owned: risky service by executable first, then by distinctive port.
    if let Some(entry) = exe_risky {
        return (LocalServiceClass::Risky, Some(entry.id));
    }
    if let Some(port_entry) = match_risky_by_port(f.port) {
        return (LocalServiceClass::Risky, Some(port_entry.id));
    }

    // 6. Trust tier 2: a project server the person started before the run (design §2.2).
    let is_project_server = f.exe_name.is_some()
        && f.same_uid == Some(true)
        && f.cwd_in_project_or_worktree
        && f.started_before_run == Some(true)
        && !f.descends_from_daemon;
    if is_project_server {
        return (LocalServiceClass::Project, None);
    }

    // 7. Identified other local service vs unidentified (fail closed).
    if f.exe_name.is_some() {
        (LocalServiceClass::Other, None)
    } else {
        (LocalServiceClass::Unidentified, None)
    }
}

/// Classifies a loopback port when no listener could be identified (no listener, timeout, EPERM,
/// error). Still escalates Tamma (101 locked), Control (101), and Risky (95) ports; everything
/// else fails closed to `Unidentified` (90).
pub fn classify_unidentified_port(
    port: u16,
    tamma: &TammaEndpoints,
) -> (LocalServiceClass, Option<&'static str>) {
    if tamma.ports.contains(&port) {
        return (LocalServiceClass::Tamma, Some("tamma"));
    }
    if let Some(entry) = match_risky_by_port(port) {
        if !entry.run_owned_ok {
            return (LocalServiceClass::Control, Some(entry.id));
        }
        return (LocalServiceClass::Risky, Some(entry.id));
    }
    (LocalServiceClass::Unidentified, None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PathStep {
    Prefix(std::ffi::OsString),
    RootDir,
    ParentDir,
    Normal(std::ffi::OsString),
}

fn decompose_path_steps(path: &Path) -> Vec<PathStep> {
    let mut steps = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => steps.push(PathStep::Prefix(p.as_os_str().to_os_string())),
            Component::RootDir => steps.push(PathStep::RootDir),
            Component::CurDir => {}
            Component::ParentDir => steps.push(PathStep::ParentDir),
            Component::Normal(seg) => steps.push(PathStep::Normal(seg.to_os_string())),
        }
    }
    steps
}

/// Joins `rel` onto `base` purely at the component-step level without calling `PathBuf::push`,
/// so `..` components in `rel` are ALWAYS preserved as [`PathStep::ParentDir`] even when `base`
/// is a Windows verbatim UNC (`\\?\UNC\...`) or long (>260-char) verbatim drive path.
fn join_path_steps(base: Option<&Path>, rel: &Path) -> Vec<PathStep> {
    if rel.is_absolute() {
        return decompose_path_steps(rel);
    }
    let Some(base) = base else {
        return decompose_path_steps(rel);
    };
    let mut steps = decompose_path_steps(base);
    steps.extend(decompose_path_steps(rel));
    steps
}

fn normalize_lexical_steps(steps: &[PathStep]) -> Vec<PathStep> {
    let mut out: Vec<PathStep> = Vec::with_capacity(steps.len());
    for step in steps {
        match step {
            PathStep::Prefix(p) => out.push(PathStep::Prefix(p.clone())),
            PathStep::RootDir => out.push(PathStep::RootDir),
            PathStep::Normal(seg) => out.push(PathStep::Normal(seg.clone())),
            PathStep::ParentDir => {
                if matches!(out.last(), Some(PathStep::Normal(_))) {
                    out.pop();
                } else if !out
                    .iter()
                    .any(|s| matches!(s, PathStep::RootDir | PathStep::Prefix(_)))
                {
                    out.push(PathStep::ParentDir);
                }
            }
        }
    }
    out
}

fn steps_to_path(steps: &[PathStep]) -> PathBuf {
    let mut out = PathBuf::new();
    for step in steps {
        match step {
            PathStep::Prefix(p) => out.push(p),
            PathStep::RootDir => out.push(std::path::MAIN_SEPARATOR_STR),
            PathStep::ParentDir => out.push(".."),
            PathStep::Normal(seg) => out.push(seg),
        }
    }
    out
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    if let Some(p) = super::plat_path::normalized(path) {
        return p;
    }
    steps_to_path(&normalize_lexical_steps(&decompose_path_steps(path)))
}

/// Canonicalizes the longest existing ancestor of `path` and re-appends the remaining suffix,
/// so non-existent paths under platform symlinks/mounts (e.g. macOS `/var -> /private/var` or
/// `/home -> /System/Volumes/Data/home`) and Windows verbatim `\\?\` drive prefixes compare
/// consistently with `walk_kernel_steps_with_hooks` and `normalize_lexical_path`.
fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    let norm = normalize_lexical_path(path);
    if let Ok(canon) = super::host_disk::canonicalize(&norm) {
        return canon;
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = norm.as_path();
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(mut canon) = super::host_disk::canonicalize(parent) {
            for seg in tail.into_iter().rev() {
                canon.push(seg);
            }
            return canon;
        }
        cur = parent;
    }
    norm
}

/// Validates that `candidate` has a plain normal-component relative path under `state_root`
/// matching `predicate`, contains no `..` components, has no symlinks on any component strictly
/// below `state_root`, and (when present on disk) canonicalizes directly to the expected path
/// under `canonical(state_root)` without symlink aliasing.
fn is_strict_managed_subdir_under_state_root(
    candidate: &Path,
    state_root: &Path,
    predicate: impl FnOnce(&[&std::ffi::OsStr]) -> bool,
) -> bool {
    if candidate.components().any(|c| {
        matches!(c, Component::ParentDir) || matches!(c, Component::Normal(s) if s == "..")
    }) {
        return false;
    }
    let norm_sr = normalize_lexical_path(state_root);
    let canon_sr = canonicalize_existing_prefix(state_root);
    let norm_cand = normalize_lexical_path(candidate);
    let Some(rel) = super::plat_path::strip_raw_prefix(&norm_cand, &norm_sr)
        .or_else(|| super::plat_path::strip_raw_prefix(&norm_cand, &canon_sr))
    else {
        return false;
    };
    let mut segs: Vec<&std::ffi::OsStr> = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(s) if !s.is_empty() => segs.push(s),
            _ => return false,
        }
    }
    if !predicate(&segs) {
        return false;
    }
    // Reject any symlink component strictly below `state_root` (both lexical and canonical bases).
    for base in [norm_sr.as_path(), canon_sr.as_path()] {
        let mut probe = base.to_path_buf();
        for seg in &segs {
            probe.push(seg);
            if super::host_disk::symlink_metadata(&probe).is_ok_and(|m| m.file_type().is_symlink())
            {
                return false;
            }
        }
    }
    // When `candidate` exists on disk, require it to be an actual directory (never a regular file
    // or symlink) and require canonicalization to land on the exact expected path under `canon_sr`
    // (catches symlinked parents or aliasing).
    if let Ok(meta) = super::host_disk::symlink_metadata(candidate) {
        if !meta.is_dir() {
            return false;
        }
        let Ok(canon_cand) = super::host_disk::canonicalize(candidate) else {
            return false;
        };
        if !super::plat_path::same(&canon_cand, &canon_sr.join(rel)) {
            return false;
        }
    }
    true
}

fn is_plain_managed_segment(seg: &std::ffi::OsStr) -> bool {
    seg.to_str()
        .is_some_and(|s| !s.is_empty() && !s.starts_with('.'))
}

fn has_nested_git_checkout_child(candidate: &Path) -> bool {
    // A real worktree always owns its own `.git` entry; if `.git` is present directly under
    // `candidate`, treat it as a worktree, not a container holding nested checkouts.
    if super::host_disk::symlink_metadata(candidate.join(".git")).is_ok() {
        return false;
    }
    if let Ok(entries) = super::host_disk::read_dir(candidate) {
        for entry in entries.flatten() {
            let child = entry.path();
            if entry.file_type().is_ok_and(|ft| ft.is_dir())
                && super::host_disk::symlink_metadata(child.join(".git")).is_ok()
            {
                return true;
            }
        }
    }
    false
}

fn looks_like_repo_parent_dir(candidate: &Path, first_id: &str) -> bool {
    if super::host_disk::symlink_metadata(candidate.join(".git")).is_ok() {
        return false;
    }
    // Production `tamma-git::repo_lock::repo_id_for` names repo parent directories with a 16-char
    // lowercase SHA-256 hex prefix (`<state_root>/worktrees/<16-hex-repo_id>/<workflow_id>`).
    if first_id.len() == 16
        && first_id
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return true;
    }
    has_nested_git_checkout_child(candidate)
}

/// Returns `true` only when `run_root` is a non-symlink-aliased per-run managed worktree folder
/// strictly inside `state_root`:
/// - `<state_root>/worktrees/<id>` (single-segment test/managed layout, excluding reserved dirs
///   and repo parent containers), or
/// - `<state_root>/worktrees/<repo_id>/<workflow_id>` (production `tamma-git` layout, excluding
///   nested checkout containers).
///
/// Rejects `state_root` itself, `<state_root>/worktrees`, `<state_root>/worktrees/scratch`,
/// `<state_root>/worktrees/setup-logs`, `<state_root>/worktrees/registry.json`, dot-prefixed
/// entries (`.tmp`), production `<repo_id>` parent dirs, nested checkout containers, regular
/// files, and any other subdirectory of `state_root` (such as `workflows`, `accounts`, `config`).
///
/// Also a turn's own folder Tamma made for it ([`is_managed_own_folder_under_state_root`]).
pub(crate) fn is_managed_run_root_under_state_root(run_root: &Path, state_root: &Path) -> bool {
    is_managed_worktree_under_state_root(run_root, state_root)
        || is_managed_own_folder_under_state_root(run_root, state_root)
}

/// Returns `true` only when `run_root` is a non-symlink-aliased per-project or per-thread
/// folder of its own Tamma made for a turn with no checkout, strictly inside `state_root`:
/// - `<state_root>/workflows/orc-chat/<project>-<hash8>` (the Orchestrator chat of a project
///   outside Git), or
/// - `<state_root>/threads/scratch/<thread_id>` (a delegated `scratch` thread).
///
/// Rejects `orc-chat` and `scratch` themselves, any deeper folder, a `..` or symlink alias,
/// and a regular file.
pub(crate) fn is_managed_own_folder_under_state_root(run_root: &Path, state_root: &Path) -> bool {
    is_strict_managed_subdir_under_state_root(run_root, state_root, |segs| {
        segs.len() == 3
            && is_plain_managed_segment(segs[2])
            && ((super::plat_path::part_is(segs[0], "workflows")
                && super::plat_path::part_is(segs[1], "orc-chat"))
                || (super::plat_path::part_is(segs[0], "threads")
                    && super::plat_path::part_is(segs[1], "scratch")))
    })
}

/// [`is_managed_run_root_under_state_root`]'s managed worktree layouts only: a checkout
/// `tamma-git` made (`<state_root>/worktrees/<id>` or `<state_root>/worktrees/<repo_id>/<wf>`).
pub(crate) fn is_managed_worktree_under_state_root(run_root: &Path, state_root: &Path) -> bool {
    is_strict_managed_subdir_under_state_root(run_root, state_root, |segs| {
        if !segs
            .first()
            .is_some_and(|s| super::plat_path::part_is(s, "worktrees"))
        {
            return false;
        }
        let Some(first_id) = segs.get(1).and_then(|s| s.to_str()) else {
            return false;
        };
        if !is_plain_managed_segment(segs[1])
            || super::plat_path::part_is(segs[1], "scratch")
            || super::plat_path::part_is(segs[1], "setup-logs")
            || super::plat_path::part_is(segs[1], "registry.json")
        {
            return false;
        }
        match segs.len() {
            2 => !looks_like_repo_parent_dir(run_root, first_id),
            3 => is_plain_managed_segment(segs[2]) && !has_nested_git_checkout_child(run_root),
            _ => false,
        }
    })
}

/// Returns `true` only when `scratch_root` is a non-symlink-aliased per-run private temp folder
/// strictly inside `state_root`:
/// - `<state_root>/worktrees/scratch/<worktree_id>`, or
/// - `<state_root>/workflows/runs/<run_id>/tmp`.
pub(crate) fn is_managed_scratch_root_under_state_root(
    scratch_root: &Path,
    state_root: &Path,
) -> bool {
    is_strict_managed_subdir_under_state_root(scratch_root, state_root, |segs| match segs.len() {
        3 => {
            super::plat_path::part_is(segs[0], "worktrees")
                && super::plat_path::part_is(segs[1], "scratch")
                && is_plain_managed_segment(segs[2])
        }
        4 => {
            super::plat_path::part_is(segs[0], "workflows")
                && super::plat_path::part_is(segs[1], "runs")
                && is_plain_managed_segment(segs[2])
                && super::plat_path::part_is(segs[3], "tmp")
        }
        _ => false,
    })
}

/// Returns `true` only when `read_root` is a non-symlink-aliased managed read-only folder
/// strictly inside `state_root`:
/// - `<state_root>/workflows/runs/<run_id>/evidence`, or
/// - `<state_root>/workflows/attachments/<project_id>`.
///
/// Used exclusively for read-only command-map forms (`allow_read_roots == true`), never writes,
/// deletes, or Unix sockets.
pub(crate) fn is_managed_evidence_read_root_under_state_root(
    read_root: &Path,
    state_root: &Path,
) -> bool {
    is_strict_managed_subdir_under_state_root(read_root, state_root, |segs| match segs.len() {
        3 => {
            super::plat_path::part_is(segs[0], "workflows")
                && super::plat_path::part_is(segs[1], "attachments")
                && is_plain_managed_segment(segs[2])
        }
        4 => {
            super::plat_path::part_is(segs[0], "workflows")
                && super::plat_path::part_is(segs[1], "runs")
                && is_plain_managed_segment(segs[2])
                && super::plat_path::part_is(segs[3], "evidence")
        }
        _ => false,
    })
}

const MAX_UNIX_SOCKET_SYMLINK_DEPTH: usize = 40;

struct ResolvedUnixSocket {
    lexical: PathBuf,
    kernel: PathBuf,
    /// `(link_path, resolved_target)` for every symlink traversed during kernel-faithful walk.
    visited_symlinks: Vec<(PathBuf, PathBuf)>,
    resolution_failed: bool,
}

/// Walks `steps` component by component the way the OS kernel does: resolves symlinks on disk
/// *before* applying any following `..` step (never collapses `..` lexically before symlink
/// resolution, and never joins `rel` onto a verbatim base with `PathBuf::push`). Records every
/// symlink target *before* recursing so loops, depth-limit errors, and I/O errors never discard
/// protected target evidence.
fn walk_kernel_steps_with_hooks(
    steps: &[PathStep],
    depth: usize,
    visited_symlinks: &mut Vec<(PathBuf, PathBuf)>,
    probe_entry: &dyn Fn(&Path) -> Option<bool>,
    read_link: &dyn Fn(&Path) -> std::io::Result<PathBuf>,
) -> Result<Vec<PathStep>, ()> {
    if depth > MAX_UNIX_SOCKET_SYMLINK_DEPTH {
        return Err(());
    }
    let mut cur_steps: Vec<PathStep> = Vec::with_capacity(steps.len());
    for step in steps {
        match step {
            PathStep::Prefix(p) => cur_steps.push(PathStep::Prefix(p.clone())),
            PathStep::RootDir => cur_steps.push(PathStep::RootDir),
            PathStep::ParentDir => {
                if matches!(cur_steps.last(), Some(PathStep::Normal(_))) {
                    cur_steps.pop();
                    let cur_path = steps_to_path(&cur_steps);
                    if let Ok(canon) = super::host_disk::canonicalize(&cur_path) {
                        cur_steps = decompose_path_steps(&canon);
                    }
                } else if !cur_steps
                    .iter()
                    .any(|s| matches!(s, PathStep::RootDir | PathStep::Prefix(_)))
                {
                    cur_steps.push(PathStep::ParentDir);
                }
            }
            PathStep::Normal(seg) => {
                cur_steps.push(PathStep::Normal(seg.clone()));
                let cur_path = steps_to_path(&cur_steps);
                match probe_entry(&cur_path) {
                    Some(true) => {
                        let link_path = cur_path;
                        let Ok(target) = read_link(&link_path) else {
                            visited_symlinks.push((link_path.clone(), link_path));
                            return Err(());
                        };
                        let next_steps = if target.is_absolute() {
                            decompose_path_steps(&target)
                        } else {
                            let parent_len = cur_steps.len().saturating_sub(1);
                            let mut combined = cur_steps[..parent_len].to_vec();
                            combined.extend(decompose_path_steps(&target));
                            combined
                        };
                        // Record target evidence BEFORE recursing so a loop or depth-limit
                        // failure downstream never erases protected targets seen along the chain.
                        let next_lex = steps_to_path(&normalize_lexical_steps(&next_steps));
                        let next_canon = canonicalize_existing_prefix(&next_lex);
                        visited_symlinks.push((link_path.clone(), next_lex.clone()));
                        if next_canon != next_lex {
                            visited_symlinks.push((link_path.clone(), next_canon));
                        }
                        let resolved_steps = walk_kernel_steps_with_hooks(
                            &next_steps,
                            depth + 1,
                            visited_symlinks,
                            probe_entry,
                            read_link,
                        )?;
                        let resolved_path = steps_to_path(&resolved_steps);
                        if resolved_path != next_lex {
                            visited_symlinks.push((link_path, resolved_path));
                        }
                        cur_steps = resolved_steps;
                    }
                    Some(false) => {
                        if let Ok(canon) = super::host_disk::canonicalize(&cur_path) {
                            cur_steps = decompose_path_steps(&canon);
                        }
                    }
                    None => {}
                }
            }
        }
    }
    Ok(cur_steps)
}

fn resolve_unix_socket_steps_with_hooks(
    raw_steps: &[PathStep],
    probe_entry: &dyn Fn(&Path) -> Option<bool>,
    read_link: &dyn Fn(&Path) -> std::io::Result<PathBuf>,
) -> ResolvedUnixSocket {
    let lexical = steps_to_path(&normalize_lexical_steps(raw_steps));
    let mut visited_symlinks = Vec::new();
    match walk_kernel_steps_with_hooks(raw_steps, 0, &mut visited_symlinks, probe_entry, read_link)
    {
        Ok(kernel_steps) => ResolvedUnixSocket {
            lexical,
            kernel: steps_to_path(&kernel_steps),
            visited_symlinks,
            resolution_failed: false,
        },
        Err(()) => ResolvedUnixSocket {
            kernel: lexical.clone(),
            lexical,
            visited_symlinks,
            resolution_failed: true,
        },
    }
}

/// Classifies a Unix domain socket target (design §3):
/// - abstract sockets -> `Unidentified` (90);
/// - socket under Tamma's `state_root` -> `Tamma` (101, locked);
/// - control sockets (`docker.sock`, `containerd.sock`, `podman.sock`, `~/.docker/run/*`,
///   `~/.colima/*`, `~/.orbstack/*`, `~/Library/Containers/com.docker.docker/*`) -> `Control` (101);
/// - verified run-owned socket strictly inside `run_root` or `scratch_root` -> `Run` (35/55);
/// - anything else -> `Unidentified` (90).
#[allow(clippy::too_many_arguments)]
pub fn classify_unix_socket(
    raw_path: &str,
    is_abstract: bool,
    cwd: Option<&Path>,
    run_root: Option<&Path>,
    scratch_root: Option<&Path>,
    home_dir: Option<&Path>,
    tamma: &TammaEndpoints,
    verified_run_owned: bool,
) -> (LocalServiceClass, Option<&'static str>) {
    classify_unix_socket_with_reader(
        raw_path,
        is_abstract,
        cwd,
        run_root,
        scratch_root,
        home_dir,
        tamma,
        verified_run_owned,
        &|p| super::host_disk::read_link(p),
    )
}

#[allow(clippy::too_many_arguments)]
fn classify_unix_socket_with_reader(
    raw_path: &str,
    is_abstract: bool,
    cwd: Option<&Path>,
    run_root: Option<&Path>,
    scratch_root: Option<&Path>,
    home_dir: Option<&Path>,
    tamma: &TammaEndpoints,
    verified_run_owned: bool,
    read_link: &dyn Fn(&Path) -> std::io::Result<PathBuf>,
) -> (LocalServiceClass, Option<&'static str>) {
    if is_abstract || raw_path.is_empty() {
        return (LocalServiceClass::Unidentified, None);
    }
    let raw_steps = if let Some(rest) = raw_path.strip_prefix("~/") {
        if let Some(home) = home_dir {
            join_path_steps(Some(home), Path::new(rest))
        } else {
            decompose_path_steps(Path::new(raw_path))
        }
    } else {
        let raw = Path::new(raw_path);
        if raw.is_absolute() {
            decompose_path_steps(raw)
        } else {
            join_path_steps(cwd.or(run_root), raw)
        }
    };
    let resolved = resolve_unix_socket_steps_with_hooks(
        &raw_steps,
        &|p| {
            super::host_disk::symlink_metadata(p)
                .ok()
                .map(|m| m.file_type().is_symlink())
        },
        read_link,
    );

    // Check Tamma IPC socket under `state_root` first (locked 101). Only carve out paths that
    // stay strictly inside a validated managed per-run worktree (`run_root`) or scratch folder
    // (`scratch_root`) under `state_root` with no intermediate symlink escaping outside that root.
    if let Some(ref sr) = tamma.state_root {
        let norm_sr = normalize_lexical_path(sr);
        let canon_sr = canonicalize_existing_prefix(sr);
        let in_state = |p: &Path| {
            super::plat_path::within(p, &norm_sr)
                || super::plat_path::within(p, &canon_sr)
                || super::plat_path::strip_raw_prefix(p, &norm_sr).is_some()
                || super::plat_path::strip_raw_prefix(p, &canon_sr).is_some()
        };
        let touches_state = in_state(&resolved.lexical)
            || in_state(&resolved.kernel)
            || resolved
                .visited_symlinks
                .iter()
                .any(|(_, target)| in_state(target));
        if touches_state {
            if resolved.resolution_failed {
                return (LocalServiceClass::Tamma, Some("tamma"));
            }
            let managed_roots: Vec<(PathBuf, PathBuf)> = [
                run_root.filter(|rr| is_managed_run_root_under_state_root(rr, sr)),
                scratch_root.filter(|sc| is_managed_scratch_root_under_state_root(sc, sr)),
            ]
            .into_iter()
            .flatten()
            .map(|allowed| {
                let norm_a = normalize_lexical_path(allowed);
                let canon_a = canonicalize_existing_prefix(allowed);
                (norm_a, canon_a)
            })
            .collect();
            let inside_managed_root = |p: &Path| {
                managed_roots.iter().any(|(norm_a, canon_a)| {
                    super::plat_path::within(p, norm_a) || super::plat_path::within(p, canon_a)
                })
            };
            let kernel_safe = !in_state(&resolved.kernel)
                || managed_roots
                    .iter()
                    .any(|(_, canon_a)| super::plat_path::within(&resolved.kernel, canon_a));
            let lexical_safe =
                !in_state(&resolved.lexical) || inside_managed_root(&resolved.lexical);
            let symlinks_safe = resolved
                .visited_symlinks
                .iter()
                .all(|(_, target)| !in_state(target) || inside_managed_root(target));
            if !(kernel_safe && lexical_safe && symlinks_safe) {
                return (LocalServiceClass::Tamma, Some("tamma"));
            }
        }
    }

    // Check control sockets on lexical, kernel-resolved, and every intermediate symlink target
    // (catches symlinks, `<symlink>/../docker.sock` traversals, and loops through control sockets).
    let canon_home = home_dir.and_then(|h| super::host_disk::canonicalize(h).ok());
    let check_control = |p: &Path| {
        match_control_socket(p, home_dir).or_else(|| {
            canon_home
                .as_deref()
                .and_then(|h| match_control_socket(p, Some(h)))
        })
    };
    if let Some(entry) = check_control(&resolved.lexical)
        .or_else(|| check_control(&resolved.kernel))
        .or_else(|| {
            resolved
                .visited_symlinks
                .iter()
                .find_map(|(_, target)| check_control(target))
        })
    {
        return (LocalServiceClass::Control, Some(entry.id));
    }

    // Fail closed at level 101 whenever symlink resolution aborted (loop, depth limit, or
    // read_link I/O error): lock at `Tamma` (101) when `state_root` is configured, or `Control`
    // (101) otherwise — never downgrade unresolved symlink chains to `Unidentified` (90).
    if resolved.resolution_failed {
        if tamma.state_root.is_some() {
            return (LocalServiceClass::Tamma, Some("tamma"));
        }
        return (LocalServiceClass::Control, None);
    }

    // Run-owned socket strictly inside run folder or scratch folder, with no symlink escape.
    if verified_run_owned
        && !resolved.resolution_failed
        && !resolved
            .kernel
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        let root_contains_without_escape = |root: &Path| {
            let norm_r = normalize_lexical_path(root);
            let canon_r = canonicalize_existing_prefix(root);
            if !super::plat_path::within(&resolved.kernel, &canon_r) {
                return false;
            }
            resolved.visited_symlinks.iter().all(|(link_path, target)| {
                let link_below_root = super::plat_path::within(link_path, &norm_r)
                    || super::plat_path::within(link_path, &canon_r);
                !link_below_root || super::plat_path::within(target, &canon_r)
            })
        };
        let in_run = run_root.is_some_and(root_contains_without_escape);
        let in_scratch = scratch_root.is_some_and(root_contains_without_escape);
        if in_run || in_scratch {
            return (LocalServiceClass::Run, None);
        }
    }

    (LocalServiceClass::Unidentified, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A turn's own folder (`workflows/orc-chat/<project>-<hash8>`, `threads/scratch/<thread>`)
    /// is a managed run root, never a managed worktree; nothing above, below or beside it is,
    /// and no `..` or symlink spelling of it is.
    #[test]
    fn a_turns_own_folder_is_a_managed_run_root_and_nothing_near_it_is() {
        let tmp = tempfile::tempdir().unwrap();
        let state = std::fs::canonicalize(tmp.path()).unwrap().join("state");
        let chat = state
            .join("workflows")
            .join("orc-chat")
            .join("proj-1a2b3c4d");
        let other_chat = state
            .join("workflows")
            .join("orc-chat")
            .join("other-5e6f7a8b");
        let thread = state.join("threads").join("scratch").join("th-1");
        for dir in [&chat, &other_chat, &thread] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for own in [&chat, &other_chat, &thread] {
            assert!(
                is_managed_run_root_under_state_root(own, &state),
                "own folder"
            );
            assert!(
                !is_managed_worktree_under_state_root(own, &state),
                "not a worktree"
            );
        }
        let file = state.join("workflows").join("orc-chat").join("file");
        std::fs::write(&file, "x").unwrap();
        // Written out: on Windows `join("..")` on a `\\?\` path (what `canonicalize` gives)
        // drops the last folder instead of keeping the `..`, and would name a real own folder.
        let spelled = |from: &Path, parts: &[&str]| {
            let mut path = from.as_os_str().to_owned();
            for part in parts {
                path.push(std::path::MAIN_SEPARATOR_STR);
                path.push(part);
            }
            PathBuf::from(path)
        };
        for bad in [
            state.clone(),
            state.join("workflows"),
            state.join("workflows").join("orc-chat"),
            state.join("threads").join("scratch"),
            chat.join("deeper"),
            state.join("workflows").join("orc-chat").join(".hidden"),
            spelled(&chat, &["..", "other-5e6f7a8b"]),
            spelled(
                &thread,
                &["..", "..", "..", "workflows", "orc-chat", "proj-1a2b3c4d"],
            ),
            state.join("workflows").join("other").join("proj-1a2b3c4d"),
            state.join("threads").join("other").join("th-1"),
            file,
        ] {
            assert!(
                !is_managed_run_root_under_state_root(&bad, &state),
                "not a run root"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = std::fs::canonicalize(tmp.path()).unwrap().join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            let orc_chat = state.join("workflows").join("orc-chat");
            symlink(&chat, orc_chat.join("alias")).unwrap();
            symlink(&outside, orc_chat.join("away")).unwrap();
            for bad in [orc_chat.join("alias"), orc_chat.join("away")] {
                assert!(
                    !is_managed_run_root_under_state_root(&bad, &state),
                    "a link"
                );
            }
            // `orc-chat` itself a link: nothing under it is a run root.
            let linked_state = std::fs::canonicalize(tmp.path()).unwrap().join("linked");
            std::fs::create_dir_all(linked_state.join("workflows")).unwrap();
            std::fs::create_dir_all(outside.join("proj")).unwrap();
            symlink(&outside, linked_state.join("workflows").join("orc-chat")).unwrap();
            let through = linked_state.join("workflows").join("orc-chat").join("proj");
            assert!(
                !is_managed_run_root_under_state_root(&through, &linked_state),
                "via a link"
            );
        }
    }

    #[test]
    fn generic_dev_ports_never_appear_in_risky_table() {
        for generic in [3000u16, 5000, 8000, 8080, 9000] {
            assert!(
                match_risky_by_port(generic).is_none(),
                "generic dev port {generic} must match by executable only, never by port"
            );
        }
    }

    #[test]
    fn risky_table_covers_control_and_service_ports_and_executables() {
        // Control (run_owned_ok == false).
        for (port, id) in [
            (2375, "docker"),
            (2376, "docker"),
            (6443, "k8s"),
            (8443, "k8s"),
            (10250, "kubelet"),
            (2379, "etcd"),
            (8001, "kubectl_proxy"),
            (4646, "nomad"),
            (8200, "vault"),
            (8500, "consul"),
            (9222, "devtools"),
            (9229, "node_inspector"),
            (5678, "debugpy"),
            (5005, "jdwp"),
            (2345, "delve"),
            (9515, "chromedriver"),
            (2828, "marionette"),
        ] {
            let e = match_risky_by_port(port).unwrap_or_else(|| panic!("port {port} missing"));
            assert_eq!(e.id, id);
            assert!(!e.run_owned_ok);
        }

        // Risky services (run_owned_ok == true).
        for (port, id) in [
            (5432, "postgres"),
            (3306, "mysql"),
            (1433, "mssql"),
            (1521, "oracle"),
            (27017, "mongo"),
            (5984, "couchdb"),
            (9042, "cassandra"),
            (7474, "neo4j"),
            (8123, "clickhouse"),
            (8086, "influxdb"),
            (26257, "cockroach"),
            (54321, "supabase"),
            (6379, "redis"),
            (11211, "memcached"),
            (5672, "rabbitmq"),
            (9092, "kafka"),
            (4222, "nats"),
            (2181, "zookeeper"),
            (9200, "elasticsearch"),
            (5601, "kibana"),
            (8983, "solr"),
            (7700, "meilisearch"),
            (8108, "typesense"),
            (6333, "qdrant"),
            (11434, "ollama"),
            (1234, "lm_studio"),
            (8888, "jupyter"),
            (4566, "localstack"),
            (4530, "localstack"),
            (10000, "azurite"),
            (4000, "firebase"),
            (8085, "pubsub_emulator"),
            (8081, "datastore_emulator"),
        ] {
            let e = match_risky_by_port(port).unwrap_or_else(|| panic!("port {port} missing"));
            assert_eq!(e.id, id);
            assert!(e.run_owned_ok);
        }
    }

    #[test]
    fn trust_tiers_and_overrides_follow_design() {
        let tamma = TammaEndpoints {
            ports: vec![19876],
            state_root: Some(PathBuf::from("/home/dev/.tamma")),
        };

        // Run-owned dev server on generic port 3000 -> Run.
        let run_node = ListenerFacts {
            port: 3000,
            exe_name: Some("node"),
            descends_from_agent: true,
            descends_from_daemon: true,
            started_after_run: Some(true),
            started_before_run: Some(false),
            same_uid: Some(true),
            cwd_in_run_or_scratch: true,
            cwd_in_project_or_worktree: true,
        };
        assert_eq!(
            classify_tcp_listener(&run_node, &tamma),
            (LocalServiceClass::Run, None)
        );

        // Run-owned Redis (`run_owned_ok = true`) counts as Run.
        let run_redis = ListenerFacts {
            port: 6379,
            exe_name: Some("redis-server"),
            ..run_node.clone()
        };
        assert_eq!(
            classify_tcp_listener(&run_redis, &tamma),
            (LocalServiceClass::Run, Some("redis"))
        );

        // Run-owned node inspector on 9229 (`run_owned_ok = false`) is STILL Control (101)!
        let run_inspect = ListenerFacts {
            port: 9229,
            exe_name: Some("node"),
            ..run_node.clone()
        };
        assert_eq!(
            classify_tcp_listener(&run_inspect, &tamma),
            (LocalServiceClass::Control, Some("node_inspector"))
        );

        // Run-owned socat relay is Unidentified (90), NEVER Run!
        let run_socat = ListenerFacts {
            port: 3000,
            exe_name: Some("socat"),
            ..run_node.clone()
        };
        assert_eq!(
            classify_tcp_listener(&run_socat, &tamma),
            (LocalServiceClass::Unidentified, Some("relay"))
        );

        // Container proxy on 3000 -> Unidentified (90); on 5432 -> Risky (95); on 2375 -> Control (101).
        let docker_3000 = ListenerFacts {
            port: 3000,
            exe_name: Some("docker-proxy"),
            ..run_node.clone()
        };
        assert_eq!(
            classify_tcp_listener(&docker_3000, &tamma),
            (LocalServiceClass::Unidentified, Some("container"))
        );
        let docker_pg = ListenerFacts {
            port: 5432,
            ..docker_3000.clone()
        };
        assert_eq!(
            classify_tcp_listener(&docker_pg, &tamma),
            (LocalServiceClass::Risky, Some("postgres"))
        );
        let docker_api = ListenerFacts {
            port: 2375,
            ..docker_3000.clone()
        };
        assert_eq!(
            classify_tcp_listener(&docker_api, &tamma),
            (LocalServiceClass::Control, Some("docker"))
        );

        // Tamma runtime port -> Tamma (101 locked), even if run-owned.
        let tamma_port = ListenerFacts {
            port: 19876,
            ..run_node.clone()
        };
        assert_eq!(
            classify_tcp_listener(&tamma_port, &tamma),
            (LocalServiceClass::Tamma, Some("tamma"))
        );

        // Person's pre-existing project server -> Project (50).
        let proj = ListenerFacts {
            port: 3000,
            exe_name: Some("vite"),
            descends_from_agent: false,
            descends_from_daemon: false,
            started_after_run: Some(false),
            started_before_run: Some(true),
            same_uid: Some(true),
            cwd_in_run_or_scratch: false,
            cwd_in_project_or_worktree: true,
        };
        assert_eq!(
            classify_tcp_listener(&proj, &tamma),
            (LocalServiceClass::Project, None)
        );

        // Double-forked / orphaned process started AFTER the run started CANNOT be Project!
        let orphan_after_run = ListenerFacts {
            started_after_run: Some(true),
            started_before_run: Some(false),
            ..proj.clone()
        };
        assert_eq!(
            classify_tcp_listener(&orphan_after_run, &tamma),
            (LocalServiceClass::Other, None)
        );

        // Non-run Postgres on non-standard port 3000 -> executable decides first -> Risky (95)!
        let pg_on_3000 = ListenerFacts {
            port: 3000,
            exe_name: Some("postgres"),
            ..proj.clone()
        };
        assert_eq!(
            classify_tcp_listener(&pg_on_3000, &tamma),
            (LocalServiceClass::Risky, Some("postgres"))
        );
    }

    #[test]
    fn unix_socket_classification() {
        let home = Path::new("/home/dev");
        let run = Path::new("/home/dev/project/wt");
        let scratch = Path::new("/home/dev/scratch");
        // These folders are spelled as on macOS and Linux. On Windows a path from the root with
        // no drive has no one place, so a socket there is never the run's: unidentified (90).
        let run_owned = if cfg!(windows) {
            LocalServiceClass::Unidentified
        } else {
            LocalServiceClass::Run
        };
        let tamma = TammaEndpoints {
            ports: Vec::new(),
            state_root: Some(PathBuf::from("/home/dev/.tamma")),
        };

        // Tamma daemon IPC socket -> Tamma (101 locked).
        assert_eq!(
            classify_unix_socket(
                "/home/dev/.tamma/tammad.sock",
                false,
                Some(run),
                Some(run),
                Some(scratch),
                Some(home),
                &tamma,
                false
            ),
            (LocalServiceClass::Tamma, Some("tamma"))
        );
        // Docker/Colima/OrbStack sockets -> Control (101).
        for p in [
            "/var/run/docker.sock",
            "/run/containerd/containerd.sock",
            "/run/podman/podman.sock",
            "~/.docker/run/docker.sock",
            "~/.colima/default/docker.sock",
            "~/.orbstack/run/docker.sock",
            "~/Library/Containers/com.docker.docker/Data/docker.raw.sock",
        ] {
            assert_eq!(
                classify_unix_socket(
                    p,
                    false,
                    Some(run),
                    Some(run),
                    Some(scratch),
                    Some(home),
                    &tamma,
                    false
                ),
                (LocalServiceClass::Control, Some("docker")),
                "socket {p}"
            );
        }
        // Abstract sockets -> Unidentified (90).
        assert_eq!(
            classify_unix_socket(
                "docker.sock",
                true,
                Some(run),
                Some(run),
                Some(scratch),
                Some(home),
                &tamma,
                true
            ),
            (LocalServiceClass::Unidentified, None)
        );
        // Verified run-owned socket in run/scratch -> Run.
        assert_eq!(
            classify_unix_socket(
                "/home/dev/project/wt/app.sock",
                false,
                Some(run),
                Some(run),
                Some(scratch),
                Some(home),
                &tamma,
                true
            ),
            (run_owned, None)
        );
        // Managed worktree inside state_root: run-owned socket inside worktree is Run,
        // while daemon socket directly under state_root stays Tamma (101 locked).
        // On Windows the carve-out does not hold for the Unix spelling, so the socket stays
        // under Tamma's state folder: Tamma's (101 locked).
        let managed_run = Path::new("/home/dev/.tamma/worktrees/wt-1");
        let managed_run_owned = if cfg!(windows) {
            (LocalServiceClass::Tamma, Some("tamma"))
        } else {
            (LocalServiceClass::Run, None)
        };
        assert_eq!(
            classify_unix_socket(
                "/home/dev/.tamma/worktrees/wt-1/app.sock",
                false,
                Some(managed_run),
                Some(managed_run),
                Some(scratch),
                Some(home),
                &tamma,
                true
            ),
            managed_run_owned
        );
        assert_eq!(
            classify_unix_socket(
                "/home/dev/.tamma/tammad.sock",
                false,
                Some(managed_run),
                Some(managed_run),
                Some(scratch),
                Some(home),
                &tamma,
                true
            ),
            (LocalServiceClass::Tamma, Some("tamma"))
        );
        // Unverified or outside socket -> Unidentified (90).
        assert_eq!(
            classify_unix_socket(
                "/tmp/other.sock",
                false,
                Some(run),
                Some(run),
                Some(scratch),
                Some(home),
                &tamma,
                true
            ),
            (LocalServiceClass::Unidentified, None)
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_on_disk_symlinks_dotdot_and_managed_root_carveout() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let state_root = base.join("state");
        let state_sub = state_root.join("sub");
        let workflows_dir = state_root.join("workflows");
        let worktrees_dir = state_root.join("worktrees");
        let setup_logs_dir = worktrees_dir.join("setup-logs");
        let hex_repo_dir = worktrees_dir.join("0123456789abcdef");
        let managed_wt = worktrees_dir.join("wt-1");
        let managed_wt_sub = managed_wt.join("nested").join("dir");
        let repo_parent_with_git_child = worktrees_dir.join("repo-1");
        let managed_nested_wt = repo_parent_with_git_child.join("wf-1");
        let managed_scratch = worktrees_dir.join("scratch").join("wt-1");
        let run_tmp_scratch = workflows_dir.join("runs").join("run-1").join("tmp");
        let external_wt = base.join("external-wt");
        let external_sub = external_wt.join("sub");
        let docker_parent = base.join("docker-host");
        let docker_sub = docker_parent.join("sub");

        for dir in [
            &state_sub,
            &workflows_dir,
            &setup_logs_dir,
            &hex_repo_dir,
            &managed_wt_sub,
            &managed_nested_wt,
            &managed_scratch,
            &run_tmp_scratch,
            &external_sub,
            &docker_sub,
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // Mark `repo-1/wf-1` as a real git worktree so `repo-1` is detected as a repo parent dir.
        std::fs::write(managed_nested_wt.join(".git"), b"gitdir: /tmp/repo/.git\n").unwrap();
        // Regular file directly under `worktrees/` (must never be accepted as a run_root!).
        let regular_file_in_worktrees = worktrees_dir.join("not-a-dir");
        std::fs::write(&regular_file_in_worktrees, b"file").unwrap();

        // Create real files standing in for sockets on disk.
        let daemon_sock = state_root.join("daemon.sock");
        std::fs::write(&daemon_sock, b"").unwrap();
        let wt_sock = managed_wt.join("app.sock");
        std::fs::write(&wt_sock, b"").unwrap();
        let nested_wt_sock = managed_nested_wt.join("app.sock");
        std::fs::write(&nested_wt_sock, b"").unwrap();
        let scratch_sock = managed_scratch.join("app.sock");
        std::fs::write(&scratch_sock, b"").unwrap();
        let run_tmp_sock = run_tmp_scratch.join("app.sock");
        std::fs::write(&run_tmp_sock, b"").unwrap();
        std::fs::write(docker_parent.join("docker.sock"), b"").unwrap();

        let tamma = TammaEndpoints {
            ports: Vec::new(),
            state_root: Some(state_root.clone()),
        };

        // 1. Symlink + `..` traversal from an external worktree into `state_root`:
        //    `<external-wt>/to_state_sub/../daemon.sock` collapses lexically to
        //    `<external-wt>/daemon.sock`, while the kernel resolves `to_state_sub` first ->
        //    `<state_root>/daemon.sock` -> MUST stay locked `Tamma` (101) (both existing and
        //    non-existent target!).
        symlink(&state_sub, external_wt.join("to_state_sub")).unwrap();
        assert_eq!(
            classify_unix_socket(
                "to_state_sub/../daemon.sock",
                false,
                Some(&external_wt),
                Some(&external_wt),
                None,
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Tamma, Some("tamma")),
            "existing daemon.sock via symlink + .. must stay Tamma (101)"
        );
        assert_eq!(
            classify_unix_socket(
                "to_state_sub/../future.sock",
                false,
                Some(&external_wt),
                Some(&external_wt),
                None,
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Tamma, Some("tamma")),
            "non-existent target in state_root via symlink + .. must stay Tamma (101)"
        );

        // 2. Symlink + `..` traversal from a managed worktree inside `state_root`:
        //    `<managed_wt>/escape/../daemon.sock` -> MUST stay locked `Tamma` (101).
        symlink(&state_sub, managed_wt.join("escape")).unwrap();
        assert_eq!(
            classify_unix_socket(
                "escape/../daemon.sock",
                false,
                Some(&managed_wt),
                Some(&managed_wt),
                Some(&managed_scratch),
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Tamma, Some("tamma")),
        );
        // Intermediate symlink escaping into `state_root/sub` and climbing back into `managed_wt`
        // MUST still fail closed to `Tamma` (101).
        assert_eq!(
            classify_unix_socket(
                "escape/../worktrees/wt-1/app.sock",
                false,
                Some(&managed_wt),
                Some(&managed_wt),
                Some(&managed_scratch),
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Tamma, Some("tamma")),
        );

        // 3. Dangling symlink + `..` pointing into `state_root` -> MUST stay locked `Tamma` (101).
        symlink(
            state_root.join("missing-dir"),
            managed_wt.join("dangling_state"),
        )
        .unwrap();
        assert_eq!(
            classify_unix_socket(
                "dangling_state/../daemon.sock",
                false,
                Some(&managed_wt),
                Some(&managed_wt),
                Some(&managed_scratch),
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Tamma, Some("tamma")),
        );

        // 4. Unresolved symlink loops & depth-limit chains fail closed at 101 (never `Unidentified` 90):
        //    (a) Loop inside managed worktree -> `Tamma` (101).
        symlink(managed_wt.join("loop_b"), managed_wt.join("loop_a")).unwrap();
        symlink(managed_wt.join("loop_a"), managed_wt.join("loop_b")).unwrap();
        assert_eq!(
            classify_unix_socket(
                "loop_a/app.sock",
                false,
                Some(&managed_wt),
                Some(&managed_wt),
                Some(&managed_scratch),
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Tamma, Some("tamma")),
        );
        //    (b) Loop inside external worktree pointing into `state_root` loop -> `Tamma` (101)
        //        (pre-recursion target recording preserves `state_root` evidence!).
        symlink(state_root.join("s_loop_b"), state_root.join("s_loop_a")).unwrap();
        symlink(state_root.join("s_loop_a"), state_root.join("s_loop_b")).unwrap();
        symlink(
            state_root.join("s_loop_a"),
            external_wt.join("to_state_loop"),
        )
        .unwrap();
        assert_eq!(
            classify_unix_socket(
                "to_state_loop",
                false,
                Some(&external_wt),
                Some(&external_wt),
                None,
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Tamma, Some("tamma")),
        );
        //    (c) Depth-limit (>40 hops) chain inside external worktree -> fails closed to `Tamma` (101)
        //        when `state_root` is configured (cannot rule out reaching `state_root`).
        let chain_dir = external_wt.join("chain");
        std::fs::create_dir_all(&chain_dir).unwrap();
        symlink(&daemon_sock, chain_dir.join("hop_42")).unwrap();
        for i in (0..42).rev() {
            symlink(
                chain_dir.join(format!("hop_{}", i + 1)),
                chain_dir.join(format!("hop_{i}")),
            )
            .unwrap();
        }
        assert_eq!(
            classify_unix_socket(
                "chain/hop_0",
                false,
                Some(&external_wt),
                Some(&external_wt),
                None,
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Tamma, Some("tamma")),
            "depth-limit symlink chain must fail closed to Tamma (101)"
        );
        //    (d) Loop passing through a `docker.sock` symlink -> pre-recursion recording catches
        //        `Control("docker")` (101) even without `state_root`.
        let docker_loop = external_wt.join("docker.sock");
        symlink(external_wt.join("docker_loop_b"), &docker_loop).unwrap();
        symlink(&docker_loop, external_wt.join("docker_loop_b")).unwrap();
        assert_eq!(
            classify_unix_socket(
                "docker_loop_b",
                false,
                Some(&external_wt),
                Some(&external_wt),
                None,
                None,
                &TammaEndpoints::default(),
                true,
            ),
            (LocalServiceClass::Control, Some("docker")),
        );

        //    (e) Loop or depth-limit chain with NO `state_root` configured still fails closed
        //        at `Control` (101), NEVER downgrading to `Unidentified` (90)!
        symlink(
            external_wt.join("ext_loop_b"),
            external_wt.join("ext_loop_a"),
        )
        .unwrap();
        symlink(
            external_wt.join("ext_loop_a"),
            external_wt.join("ext_loop_b"),
        )
        .unwrap();
        assert_eq!(
            classify_unix_socket(
                "ext_loop_a",
                false,
                Some(&external_wt),
                Some(&external_wt),
                None,
                None,
                &TammaEndpoints::default(),
                true,
            ),
            (LocalServiceClass::Control, None),
            "unresolved symlink loop without state_root must fail closed at Control (101)"
        );
        assert_eq!(
            classify_unix_socket(
                "chain/hop_0",
                false,
                Some(&external_wt),
                Some(&external_wt),
                None,
                None,
                &TammaEndpoints::default(),
                true,
            ),
            (LocalServiceClass::Control, None),
            "depth-limit symlink chain without state_root must fail closed at Control (101)"
        );

        // 5. Symlink + `..` targeting docker.sock -> Control (101), not Run or Tamma.
        symlink(&docker_sub, managed_wt.join("to_docker_sub")).unwrap();
        assert_eq!(
            classify_unix_socket(
                "to_docker_sub/../docker.sock",
                false,
                Some(&managed_wt),
                Some(&managed_wt),
                Some(&managed_scratch),
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Control, Some("docker")),
        );

        // 6. Relative socket paths resolve from effective `cwd`, NOT `run_root`:
        //    (a) Symlink inside subdirectory `external_wt/sub/sub_escape -> state_sub`:
        //        from `cwd = external_wt/sub`, `sub_escape/../daemon.sock` reaches `state_root`
        //        -> `Tamma` (101)!
        symlink(&state_sub, external_sub.join("sub_escape")).unwrap();
        assert_eq!(
            classify_unix_socket(
                "sub_escape/../daemon.sock",
                false,
                Some(&external_sub),
                Some(&external_wt),
                None,
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Tamma, Some("tamma")),
            "relative socket path must resolve from subdirectory cwd"
        );
        //    (b) From `cwd = managed_wt/nested/dir`, `../../../../daemon.sock` reaches
        //        `<state_root>/daemon.sock` -> `Tamma` (101) (whereas from `run_root`, 4 `..`s
        //        would overshoot `state_root`!).
        assert_eq!(
            classify_unix_socket(
                "../../../../daemon.sock",
                false,
                Some(&managed_wt_sub),
                Some(&managed_wt),
                Some(&managed_scratch),
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Tamma, Some("tamma")),
        );
        //    (c) From `cwd = managed_wt/nested/dir`, `../../app.sock` resolves to
        //        `<managed_wt>/app.sock` -> `Run`.
        assert_eq!(
            classify_unix_socket(
                "../../app.sock",
                false,
                Some(&managed_wt_sub),
                Some(&managed_wt),
                Some(&managed_scratch),
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Run, None),
        );

        // 7. Invalid `run_root` under `state_root` MUST NOT be carved out:
        //    - `state_root` itself
        //    - `state_root/worktrees`
        //    - `state_root/worktrees/scratch`
        //    - `state_root/worktrees/setup-logs`
        //    - production 16-hex `<repo_id>` parent dir (`state_root/worktrees/0123456789abcdef`)
        //    - repo parent dir containing nested worktree (`state_root/worktrees/repo-1`)
        //    - existing regular file (`state_root/worktrees/not-a-dir`)
        //    - `state_root/workflows`
        //    - symlinked `state_root/worktrees/evil_link -> state_root/workflows`
        //    - symlinked `state_root/worktrees/alias_wt -> state_root/worktrees/wt-1`
        //    - nested checkout container under 3-component `worktrees/<repo>/<container>`
        //      (no `.git` of its own, contains `<child>/.git`)
        let nested_container = worktrees_dir.join("repo-2").join("container");
        let nested_child_checkout = nested_container.join("child-wt");
        std::fs::create_dir_all(&nested_child_checkout).unwrap();
        std::fs::write(
            nested_child_checkout.join(".git"),
            b"gitdir: /tmp/repo/.git\n",
        )
        .unwrap();

        let evil_link = worktrees_dir.join("evil_link");
        symlink(&workflows_dir, &evil_link).unwrap();
        let alias_wt = worktrees_dir.join("alias_wt");
        symlink(&managed_wt, &alias_wt).unwrap();
        for bad_root in [
            state_root.as_path(),
            worktrees_dir.as_path(),
            worktrees_dir.join("scratch").as_path(),
            setup_logs_dir.as_path(),
            hex_repo_dir.as_path(),
            repo_parent_with_git_child.as_path(),
            nested_container.as_path(),
            regular_file_in_worktrees.as_path(),
            workflows_dir.as_path(),
            evil_link.as_path(),
            alias_wt.as_path(),
        ] {
            assert!(
                !is_managed_run_root_under_state_root(bad_root, &state_root),
                "bad run_root {} must never be carved out",
                bad_root.display()
            );
            assert_eq!(
                classify_unix_socket(
                    "app.sock",
                    false,
                    Some(bad_root),
                    Some(bad_root),
                    None,
                    None,
                    &tamma,
                    true,
                ),
                (LocalServiceClass::Tamma, Some("tamma")),
                "bad run_root {} must stay locked Tamma (101)",
                bad_root.display()
            );
        }

        // 8. Valid real on-disk sockets in managed worktree (`worktrees/<id>` and
        //    `worktrees/<repo>/<wf>`) and managed scratch (`worktrees/scratch/<id>` and
        //    `workflows/runs/<id>/tmp`) classify as `Run`.
        assert!(is_managed_run_root_under_state_root(
            &managed_wt,
            &state_root
        ));
        assert!(is_managed_run_root_under_state_root(
            &managed_nested_wt,
            &state_root
        ));
        assert!(is_managed_scratch_root_under_state_root(
            &managed_scratch,
            &state_root
        ));
        assert!(is_managed_scratch_root_under_state_root(
            &run_tmp_scratch,
            &state_root
        ));
        assert_eq!(
            classify_unix_socket(
                "app.sock",
                false,
                Some(&managed_wt),
                Some(&managed_wt),
                Some(&managed_scratch),
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Run, None),
        );
        assert_eq!(
            classify_unix_socket(
                "app.sock",
                false,
                Some(&managed_nested_wt),
                Some(&managed_nested_wt),
                Some(&managed_scratch),
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Run, None),
        );
        assert_eq!(
            classify_unix_socket(
                scratch_sock.to_str().unwrap(),
                false,
                Some(&managed_wt),
                Some(&managed_wt),
                Some(&managed_scratch),
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Run, None),
        );
        assert_eq!(
            classify_unix_socket(
                run_tmp_sock.to_str().unwrap(),
                false,
                Some(&external_wt),
                Some(&external_wt),
                Some(&run_tmp_scratch),
                None,
                &tamma,
                true,
            ),
            (LocalServiceClass::Run, None),
        );

        // 9. Direct `read_link` I/O failure branch: fails closed at 101 (`Tamma` when `state_root`
        //    is configured or link sits inside `state_root`; `Control` when `state_root` is `None`;
        //    `Control("docker")` when the unreadable link itself is named `docker.sock`).
        let unreadable_ext_link = external_wt.join("unreadable.sock");
        symlink(external_wt.join("target.sock"), &unreadable_ext_link).unwrap();
        let unreadable_docker_link = external_wt.join("docker.sock");
        let failing_reader = |_p: &Path| -> std::io::Result<PathBuf> {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "simulated read_link EACCES",
            ))
        };
        assert_eq!(
            classify_unix_socket_with_reader(
                "unreadable.sock",
                false,
                Some(&external_wt),
                Some(&external_wt),
                None,
                None,
                &tamma,
                true,
                &failing_reader,
            ),
            (LocalServiceClass::Tamma, Some("tamma")),
            "read_link error with state_root configured must fail closed to Tamma (101)"
        );
        assert_eq!(
            classify_unix_socket_with_reader(
                "unreadable.sock",
                false,
                Some(&external_wt),
                Some(&external_wt),
                None,
                None,
                &TammaEndpoints::default(),
                true,
                &failing_reader,
            ),
            (LocalServiceClass::Control, None),
            "read_link error without state_root must fail closed to Control (101), never Unidentified (90)"
        );
        assert!(unreadable_docker_link.symlink_metadata().is_ok());
        assert_eq!(
            classify_unix_socket_with_reader(
                "docker.sock",
                false,
                Some(&external_wt),
                Some(&external_wt),
                None,
                None,
                &TammaEndpoints::default(),
                true,
                &failing_reader,
            ),
            (LocalServiceClass::Control, Some("docker")),
            "read_link error on docker.sock symlink preserves Control(\"docker\") (101)"
        );
    }

    #[test]
    fn join_path_steps_and_kernel_walk_preserve_parent_dirs_on_verbatim_unc_and_long_bases() {
        let unc_base = Path::new(r"\\?\UNC\server\share\run");
        let long_base_str = format!(r"\\?\C:\{}\run", "a".repeat(270));
        assert!(long_base_str.len() > 260);
        let long_base = Path::new(&long_base_str);
        let rel = PathBuf::from("link").join("..").join("target.sock");

        for base in [unc_base, long_base] {
            let joined = join_path_steps(Some(base), &rel);
            assert!(
                joined.iter().any(|s| matches!(s, PathStep::ParentDir)),
                "ParentDir must be preserved for verbatim base {}: {:?}",
                base.display(),
                joined
            );

            // Simulate `link` being a symlink to a sibling `secret/sub` folder: because
            // `ParentDir` is preserved without `PathBuf::push` collapsing `link/..`, the
            // kernel-faithful walk MUST resolve `link` BEFORE applying `..` and land on
            // `.../secret/target.sock` rather than collapsing `link/..` back to `base`.
            let link_path = steps_to_path(&join_path_steps(Some(base), Path::new("link")));
            let link_target = PathBuf::from("secret").join("sub");
            let expected = steps_to_path(&join_path_steps(
                Some(base),
                &PathBuf::from("secret").join("target.sock"),
            ));
            let resolved = resolve_unix_socket_steps_with_hooks(
                &joined,
                &|p| {
                    if p == link_path {
                        Some(true)
                    } else {
                        None
                    }
                },
                &|p| {
                    if p == link_path {
                        Ok(link_target.clone())
                    } else {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            "not a symlink",
                        ))
                    }
                },
            );
            assert!(!resolved.resolution_failed);
            assert_eq!(
                resolved.kernel,
                expected,
                "kernel walk must resolve symlink before `..` even on verbatim base {}",
                base.display()
            );
        }
    }
}
