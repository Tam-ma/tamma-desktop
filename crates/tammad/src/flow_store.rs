//! Keeps the published flow definitions of this computer up to date (#962 W0). What is trusted
//! and chosen is [`tamma_workflows::flow_store`]'s; this fetches the files and gives the
//! workflows what came.
//!
//! The saved flows are set before the workflows recover, and nothing here is ever waited for: a
//! start and a run use what is saved. The index is asked for at start and then hourly, with its
//! ETag; the versions it needs are fetched right after it. A failed check is one log line, unless
//! there are no flows at all: then the Orchestrator says once that it needs a connection.
//!
//! The request says nothing about the person or the computer: no account, no identifier, and a
//! `User-Agent` of the app's name and version only.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tamma_workflows::flow_store::{built_in_keys, Chosen, FlowStore, TrustedKey, CHANNELS};
use tamma_workflows::flow_tooling::{MAX_INDEX_BYTES, MAX_VERSION_BYTES};
use tamma_workflows::Workflows;
use tokio_util::sync::CancellationToken;

/// Where the store is, unless [`ADDRESS_ENV`] names another: an https address or a folder.
pub const DEFAULT_ADDRESS: &str = "https://flows.tamma.dev/production/";
pub const ADDRESS_ENV: &str = "TAMMA_FLOWS_URL";

/// How long after one good check the next one starts, and the random time added to it.
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
const CHECK_SPREAD: Duration = Duration::from_secs(10 * 60);
/// After a failed check the next one comes sooner, each wait twice the last, up to the normal one.
const FIRST_RETRY: Duration = Duration::from_secs(60);
/// The longest one request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Where the flows come from and who may sign them.
#[derive(Debug, Clone)]
pub struct FlowStoreConfig {
    pub address: String,
    pub keys: Vec<TrustedKey>,
}

impl FlowStoreConfig {
    /// The app's own: [`ADDRESS_ENV`], else [`DEFAULT_ADDRESS`], with the built-in keys.
    pub fn from_env(address: Option<String>) -> FlowStoreConfig {
        FlowStoreConfig {
            address: address
                .filter(|a| !a.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_ADDRESS.to_owned()),
            keys: built_in_keys(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    Web(url::Url),
    Folder(PathBuf),
}

/// What a fetch gave.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Unchanged,
    File {
        bytes: Vec<u8>,
        etag: Option<String>,
    },
}

impl Source {
    /// The store at `address`, with the channel its last part names.
    fn parse(address: &str) -> Result<(Source, &'static str), &'static str> {
        let address = address.trim();
        let (source, last) = if address.contains("://") {
            let mut url = url::Url::parse(address).map_err(|_| "it is not an address")?;
            let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
            if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
                return Err("it is not https");
            }
            if !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err("it holds more than a host and a path");
            }
            let path = format!("{}/", url.path().trim_end_matches('/'));
            url.set_path(&path);
            let last = path.trim_end_matches('/').rsplit('/').next();
            let last = last.unwrap_or_default().to_owned();
            (Source::Web(url), last)
        } else {
            let folder = PathBuf::from(address);
            if !folder.is_absolute() {
                return Err("it is neither an address nor a full path");
            }
            let last = folder.file_name().unwrap_or_default();
            let last = last.to_string_lossy().into_owned();
            (Source::Folder(folder), last)
        };
        let channel = CHANNELS.into_iter().find(|c| *c == last);
        Ok((
            source,
            channel.ok_or("its last part is not production or staging")?,
        ))
    }

    /// The address, written one way: it names the saved set.
    fn name(&self) -> String {
        match self {
            Source::Web(url) => url.to_string(),
            Source::Folder(dir) => dir.to_string_lossy().into_owned(),
        }
    }

    /// The file at `path`, of at most `cap` bytes; `etag` asks for it only if it changed.
    async fn get(
        &self,
        http: &reqwest::Client,
        path: &str,
        cap: usize,
        etag: Option<String>,
    ) -> Result<Answer, String> {
        match self {
            Source::Folder(dir) => {
                let file = dir.join(path);
                let bytes = blocking(move || read_capped(&file, cap)).await?;
                Ok(Answer::File { bytes, etag: None })
            }
            Source::Web(base) => {
                let url = base.join(path).map_err(|_| "not an address".to_owned())?;
                let mut request = http.get(url);
                if let Some(etag) = &etag {
                    request = request.header(reqwest::header::IF_NONE_MATCH, etag);
                }
                // `without_url`: the reason is logged, and the address may be a local one.
                let failed = |e: reqwest::Error| e.without_url().to_string();
                let mut answer = request.send().await.map_err(failed)?;
                if etag.is_some() && answer.status() == reqwest::StatusCode::NOT_MODIFIED {
                    return Ok(Answer::Unchanged);
                }
                if answer.status() != reqwest::StatusCode::OK {
                    return Err(format!("HTTP {}", answer.status().as_u16()));
                }
                let etag = answer.headers().get(reqwest::header::ETAG);
                let etag = etag.and_then(|v| v.to_str().ok()).map(str::to_owned);
                let mut bytes = Vec::new();
                while let Some(chunk) = answer.chunk().await.map_err(failed)? {
                    if bytes.len() + chunk.len() > cap {
                        return Err(too_large(cap));
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(Answer::File { bytes, etag })
            }
        }
    }
}

fn too_large(cap: usize) -> String {
    format!("it is larger than {cap} bytes")
}

fn read_capped(file: &std::path::Path, cap: usize) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(file)
        .and_then(|f| f.take(cap as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| e.kind().to_string())?;
    if bytes.len() > cap {
        return Err(too_large(cap));
    }
    Ok(bytes)
}

/// The flow definitions of one daemon.
pub struct Flows {
    source: Source,
    http: reqwest::Client,
    store: Arc<Mutex<FlowStore>>,
    /// The passed-over versions already logged, by id and sha256: once each per daemon.
    skips_logged: Mutex<BTreeSet<(String, String)>>,
    workflows: Arc<Workflows>,
}

impl std::fmt::Debug for Flows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Flows").finish_non_exhaustive()
    }
}

impl Flows {
    /// Opens the saved flows under `root` and gives them to `workflows`. No network.
    pub async fn open(
        config: &FlowStoreConfig,
        root: PathBuf,
        workflows: Arc<Workflows>,
    ) -> Option<Arc<Flows>> {
        let (source, channel) = match Source::parse(&config.address) {
            Ok(parsed) => parsed,
            Err(reason) => {
                tracing::error!(reason, "the flow store address is not usable; no flows");
                return None;
            }
        };
        let http = reqwest::Client::builder()
            .user_agent(concat!("Tamma Desktop/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .build();
        let http = match http {
            Ok(http) => http,
            Err(e) => {
                tracing::error!(error = %e, "no HTTP client for the flow store; no flows");
                return None;
            }
        };
        let (name, keys) = (source.name(), config.keys.clone());
        let store = blocking(move || FlowStore::open(&root, &name, channel, keys)).await;
        let flows = Arc::new(Flows {
            source,
            http,
            store: Arc::new(Mutex::new(store)),
            skips_logged: Mutex::default(),
            workflows,
        });
        flows.publish().await;
        Some(flows)
    }

    /// Checks now, then about every hour until `shutdown`; sooner after a failure.
    pub fn start(self: Arc<Self>, shutdown: CancellationToken) {
        tokio::spawn(async move {
            let mut failures = 0;
            loop {
                let checked = tokio::select! {
                    biased;
                    () = shutdown.cancelled() => return,
                    checked = self.check() => checked,
                };
                failures = if checked { 0 } else { failures + 1 };
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(wait_after(failures, random())) => {}
                }
            }
        });
    }

    /// One check: the index, then the versions it needs. Whether all of it went well.
    pub async fn check(&self) -> bool {
        let index = self.check_index().await;
        if let Err(reason) = &index {
            tracing::warn!(%reason, "the flow index was not updated; the saved flows stay");
        }
        let mut good = index.is_ok();
        // The versions are fetched even so: the saved index may still lack some.
        let mut tried = BTreeSet::new();
        loop {
            let mut chosen = self.publish().await;
            let next = chosen.wanted.iter().position(|w| !tried.contains(w));
            let Some(next) = next else {
                if good {
                    self.prune(chosen).await;
                } else if chosen.loaded.flows.is_empty() {
                    self.say_missing().await;
                }
                return good;
            };
            let wanted = chosen.wanted.swap_remove(next);
            tried.insert(wanted.clone());
            let got = self
                .source
                .get(&self.http, &wanted.path(), MAX_VERSION_BYTES, None)
                .await;
            let taken = match got {
                Ok(Answer::File { bytes, .. }) => {
                    let wanted = wanted.clone();
                    self.with_store(move |s| {
                        s.take_version(&wanted, &bytes).map_err(|e| e.to_string())
                    })
                    .await
                }
                Ok(Answer::Unchanged) => Err("no file came".to_owned()),
                Err(reason) => Err(reason),
            };
            if let Err(reason) = taken {
                good = false;
                tracing::warn!(flow = %wanted.id, version = %wanted.version, %reason, "a flow version was not downloaded");
            }
        }
    }

    async fn check_index(&self) -> Result<(), String> {
        let etag = self.with_store(|s| s.etag()).await;
        let mut answer = self.ask_index(etag).await?;
        if answer == Answer::Unchanged {
            // The saved index is read and verified again; a damaged one is fetched whole.
            if self.with_store(FlowStore::reload).await {
                return Ok(());
            }
            answer = self.ask_index(None).await?;
        }
        let Answer::File { bytes, etag } = answer else {
            return Err("no file came".into());
        };
        self.with_store(move |s| s.take_index(&bytes, etag.as_deref()))
            .await
            .map_err(|e| e.to_string())
    }

    async fn ask_index(&self, etag: Option<String>) -> Result<Answer, String> {
        self.source
            .get(&self.http, "index.json", MAX_INDEX_BYTES, etag)
            .await
    }

    /// Gives the workflows what the saved set holds now.
    async fn publish(&self) -> Chosen {
        let chosen = self.with_store(|s| s.choose()).await;
        for s in &chosen.skipped {
            let first = lock(&self.skips_logged).insert((s.id.clone(), s.sha256.clone()));
            if first {
                tracing::info!(flow = %s.id, version = %s.version, sha256 = %s.sha256, reason = %s.reason, "a flow version was passed over");
            }
        }
        // Setting flows may start a run: no lock is held here, and it is off the async threads.
        let (workflows, loaded) = (self.workflows.clone(), chosen.loaded.clone());
        blocking(move || workflows.set_shared_flows(loaded)).await;
        chosen
    }

    /// Deletes the versions nothing uses any more. New runs already start on the chosen ones.
    async fn prune(&self, chosen: Chosen) {
        let workflows = self.workflows.clone();
        match blocking(move || workflows.flow_versions_in_use()).await {
            Ok(running) => self.with_store(move |s| s.prune(&chosen, &running)).await,
            Err(e) => tracing::warn!(error = %e, "unused flow versions were not deleted"),
        }
    }

    async fn say_missing(&self) {
        let workflows = self.workflows.clone();
        if let Err(e) = blocking(move || workflows.say_flows_missing()).await {
            tracing::warn!(error = %e, "the missing flows were not reported");
        }
    }

    /// Runs `f` on the store off the async threads.
    async fn with_store<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut FlowStore) -> T + Send + 'static,
    ) -> T {
        let store = self.store.clone();
        blocking(move || f(&mut lock(&store))).await
    }
}

/// Runs `f` off the async threads; a panic in it goes on here.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(f).await {
        Ok(out) => out,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How long to wait after a check, with `failures` failed ones in a row and `random` in 0..=1.
fn wait_after(failures: u32, random: f64) -> Duration {
    let normal = CHECK_EVERY + CHECK_SPREAD.mul_f64(random);
    match failures {
        0 => normal,
        n => FIRST_RETRY
            .saturating_mul(1 << (n - 1).min(16))
            .mul_f64(1.0 + random / 4.0)
            .min(normal),
    }
}

/// A random number in 0..=1. It is never sent.
fn random() -> f64 {
    f64::from(uuid::Uuid::new_v4().as_fields().0) / f64::from(u32::MAX)
}

#[cfg(test)]
mod tests;
