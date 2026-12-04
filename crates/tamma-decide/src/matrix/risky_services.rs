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

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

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
/// `lan.port`, peer relay, connectors, headless browser CDP). Always locked at 101.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TammaEndpoints {
    pub ports: Vec<u16>,
    pub state_root: Option<PathBuf>,
}

/// Callback returning live in-memory ports owned by a Tamma subsystem.
pub type TammaPortsProvider = fn() -> Vec<u16>;

static TAMMA_RUNTIME_PORTS: OnceLock<Mutex<BTreeMap<u16, usize>>> = OnceLock::new();
static TAMMA_PORT_PROVIDERS: OnceLock<Mutex<Vec<TammaPortsProvider>>> = OnceLock::new();

fn runtime_ports_map() -> &'static Mutex<BTreeMap<u16, usize>> {
    TAMMA_RUNTIME_PORTS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn port_providers() -> &'static Mutex<Vec<TammaPortsProvider>> {
    TAMMA_PORT_PROVIDERS.get_or_init(|| Mutex::new(Vec::new()))
}

/// RAII guard holding one in-memory Tamma port registration (gateway `lan.port`, peer relay,
/// connector listener, etc.) until the listener stops.
#[derive(Debug)]
pub struct TammaPortGuard {
    port: u16,
}

impl Drop for TammaPortGuard {
    fn drop(&mut self) {
        let mut map = runtime_ports_map()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = map.get_mut(&self.port) {
            if *count <= 1 {
                map.remove(&self.port);
            } else {
                *count -= 1;
            }
        }
    }
}

/// Registers an in-memory port owned by Tamma until the returned guard is dropped.
pub fn register_tamma_port(port: u16) -> TammaPortGuard {
    if port != 0 {
        let mut map = runtime_ports_map()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *map.entry(port).or_insert(0) += 1;
    }
    TammaPortGuard { port }
}

/// Registers a callback returning live in-memory ports owned by a Tamma subsystem (e.g. headless
/// browser CDP ports) without coupling that crate to `tamma-decide`.
pub fn register_tamma_ports_provider(provider: fn() -> Vec<u16>) {
    let mut list = port_providers()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !list.iter().any(|&p| std::ptr::fn_addr_eq(p, provider)) {
        list.push(provider);
    }
}

/// Snapshots Tamma's current in-memory ports and merges them with `extra` and `state_root`.
pub fn runtime_tamma_endpoints(
    state_root: Option<PathBuf>,
    extra: &TammaEndpoints,
) -> TammaEndpoints {
    let mut ports: Vec<u16> = extra.ports.clone();
    {
        let map = runtime_ports_map()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ports.extend(map.keys().copied());
    }
    {
        let providers = port_providers()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for provider in providers {
            ports.extend(provider().into_iter().filter(|&p| p != 0));
        }
    }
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

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Classifies a Unix domain socket target (design §3):
/// - abstract sockets -> `Unidentified` (90);
/// - socket under Tamma's `state_root` -> `Tamma` (101, locked);
/// - control sockets (`docker.sock`, `containerd.sock`, `podman.sock`, `~/.docker/run/*`,
///   `~/.colima/*`, `~/.orbstack/*`, `~/Library/Containers/com.docker.docker/*`) -> `Control` (101);
/// - verified run-owned socket strictly inside `run_root` or `scratch_root` -> `Run` (35/55);
/// - anything else -> `Unidentified` (90).
pub fn classify_unix_socket(
    raw_path: &str,
    is_abstract: bool,
    run_root: Option<&Path>,
    scratch_root: Option<&Path>,
    home_dir: Option<&Path>,
    tamma: &TammaEndpoints,
    verified_run_owned: bool,
) -> (LocalServiceClass, Option<&'static str>) {
    if is_abstract || raw_path.is_empty() {
        return (LocalServiceClass::Unidentified, None);
    }
    let expanded = if let Some(rest) = raw_path.strip_prefix("~/") {
        if let Some(home) = home_dir {
            home.join(rest)
        } else {
            PathBuf::from(raw_path)
        }
    } else {
        PathBuf::from(raw_path)
    };
    let lexical = normalize_lexical_path(&if expanded.is_absolute() {
        expanded
    } else if let Some(rr) = run_root {
        rr.join(expanded)
    } else {
        expanded
    });
    let canonical = std::fs::canonicalize(&lexical).unwrap_or_else(|_| lexical.clone());

    // Check Tamma IPC socket under `state_root` first (locked 101), carving out paths that stay
    // strictly inside the run's own worktree (`run_root`) or scratch folder (`scratch_root`)
    // when those live under `<state_root>/worktrees/...`.
    if let Some(ref sr) = tamma.state_root {
        let norm_sr = normalize_lexical_path(sr);
        let canon_sr = std::fs::canonicalize(sr).unwrap_or_else(|_| norm_sr.clone());
        if lexical.starts_with(&norm_sr) || canonical.starts_with(&canon_sr) {
            let in_run_or_scratch = [run_root, scratch_root]
                .into_iter()
                .flatten()
                .any(|allowed| {
                    let norm_a = normalize_lexical_path(allowed);
                    let canon_a = std::fs::canonicalize(allowed).unwrap_or_else(|_| norm_a.clone());
                    norm_a.starts_with(&norm_sr)
                        && norm_a != norm_sr
                        && canon_a.starts_with(&canon_sr)
                        && canon_a != canon_sr
                        && lexical.starts_with(&norm_a)
                        && canonical.starts_with(&canon_a)
                        && !lexical
                            .symlink_metadata()
                            .is_ok_and(|m| m.file_type().is_symlink())
                });
            if !in_run_or_scratch {
                return (LocalServiceClass::Tamma, Some("tamma"));
            }
        }
    }

    // Check control sockets on both lexical and canonical paths (catches symlinks to docker.sock).
    if let Some(entry) = match_control_socket(&lexical, home_dir)
        .or_else(|| match_control_socket(&canonical, home_dir))
    {
        return (LocalServiceClass::Control, Some(entry.id));
    }

    // Run-owned socket strictly inside run folder or scratch folder.
    if verified_run_owned
        && !canonical
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        let in_run = run_root.is_some_and(|rr| {
            let norm_rr = normalize_lexical_path(rr);
            let canon_rr = std::fs::canonicalize(rr).unwrap_or(norm_rr);
            canonical.starts_with(&canon_rr)
        });
        let in_scratch = scratch_root.is_some_and(|sr| {
            let norm_sr = normalize_lexical_path(sr);
            let canon_sr = std::fs::canonicalize(sr).unwrap_or(norm_sr);
            canonical.starts_with(&canon_sr)
        });
        if in_run || in_scratch {
            return (LocalServiceClass::Run, None);
        }
    }

    (LocalServiceClass::Unidentified, None)
}

#[cfg(test)]
mod tests {
    use super::*;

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
                Some(scratch),
                Some(home),
                &tamma,
                true
            ),
            (LocalServiceClass::Run, None)
        );
        // Managed worktree inside state_root: run-owned socket inside worktree is Run,
        // while daemon socket directly under state_root stays Tamma (101 locked).
        let managed_run = Path::new("/home/dev/.tamma/worktrees/wt-1");
        assert_eq!(
            classify_unix_socket(
                "/home/dev/.tamma/worktrees/wt-1/app.sock",
                false,
                Some(managed_run),
                Some(scratch),
                Some(home),
                &tamma,
                true
            ),
            (LocalServiceClass::Run, None)
        );
        assert_eq!(
            classify_unix_socket(
                "/home/dev/.tamma/tammad.sock",
                false,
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
                Some(scratch),
                Some(home),
                &tamma,
                true
            ),
            (LocalServiceClass::Unidentified, None)
        );
    }
}
