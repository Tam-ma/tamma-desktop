//! Keeps the published flow definitions of this computer up to date (#962 W0). What is trusted
//! and chosen is [`tamma_workflows::flow_store`]'s; this fetches the files and gives the
//! workflows what came.
//!
//! The saved flows are set before the workflows recover, and nothing here is ever waited for: a
//! start and a run use what is saved. The index is asked for at start and then hourly, with its
//! ETag; the versions it needs are fetched right after it. A failed check is one log line. With
//! no flow to run at all, the Orchestrator says once whether they are still to be downloaded or
//! this version of Tamma cannot use them.
//!
//! A stage whose prompt is still downloading waits for it ([`tamma_workflows::prompt_wait`]):
//! the prompts waiting runs need are fetched before the others, a new wait starts a check at
//! once, and while any run waits a failed check is tried again sooner than the hourly check:
//! the first [`FAST_RETRIES`] within [`FIRST_RETRY`], then each wait twice the last, up to
//! [`WAITING_RETRY_CEILING`]. Each check says how the store answered for the prompts the
//! waiting runs need ([`PromptStoreLink`], the worst of the check), which their chats tell the
//! person.
//!
//! The request says nothing about the person or the computer: no account, no identifier, and a
//! `User-Agent` of the app's name and version only.

use std::collections::BTreeSet;
use std::error::Error as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::{header, redirect, Client, Error as HttpError, Response, StatusCode};
use tamma_core::act_own::{self, OwnAct, WebOutcome};
use tamma_workflows::flow_store::{
    built_in_keys, log_refused_prompts, Chosen, FlowStore, Refused, RefusedPrompt, Skipped,
    TrustedKey, WantedPrompt, CHANNELS, MAX_PROMPT_BYTES,
};
use tamma_workflows::flow_tooling::{MAX_INDEX_BYTES, MAX_VERSION_BYTES};
use tamma_workflows::prompt_wait::PromptStoreLink;
use tamma_workflows::shared_flows::Broken;
use tamma_workflows::Workflows;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// Where the store is, unless [`ADDRESS_ENV`] names another: an https address or a folder.
pub const DEFAULT_ADDRESS: &str = "https://flows.tamma.dev/production/";
pub const ADDRESS_ENV: &str = "TAMMA_FLOWS_URL";

/// How long after one good check the next one starts, and the random time added to it.
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
const CHECK_SPREAD: Duration = Duration::from_secs(10 * 60);
/// After a failed check the next one comes sooner, each wait twice the last, up to the normal one.
const FIRST_RETRY: Duration = Duration::from_secs(60);
/// While a run waits for prompts (or a kept start on its asker), how many retries in a row come
/// within [`FIRST_RETRY`] before the waits grow, and the longest they grow to. A client safety
/// floor on how often the store is asked, not flow policy: the flows say nothing about it, and
/// a waiting run's own limits are its flow's.
const FAST_RETRIES: u32 = 3;
const WAITING_RETRY_CEILING: Duration = Duration::from_secs(15 * 60);
/// The longest one request may take, its body included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

const INDEX: &str = "index.json";

/// Where the flows come from and who may sign them.
#[derive(Debug, Clone)]
pub struct FlowStoreConfig {
    pub address: String,
    pub keys: Vec<TrustedKey>,
    /// The longest one request may take, its body included.
    pub request_timeout: Duration,
}

impl FlowStoreConfig {
    /// The app's own: [`ADDRESS_ENV`], else [`DEFAULT_ADDRESS`], with the built-in keys.
    pub fn from_env(address: Option<String>) -> FlowStoreConfig {
        FlowStoreConfig {
            address: address
                .filter(|a| !a.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_ADDRESS.to_owned()),
            keys: built_in_keys(),
            request_timeout: REQUEST_TIMEOUT,
        }
    }
}

/// What a daemon with `config` saved under `root` (`TAMMA_HOME/flows`), read as the daemon
/// reads it, and the channel it is for. No network, and nothing is written.
pub fn open_saved(
    config: &FlowStoreConfig,
    root: &std::path::Path,
) -> Result<(FlowStore, &'static str), &'static str> {
    let (source, channel) = Source::parse(&config.address)?;
    let store = FlowStore::open(root, &source.name(), channel, config.keys.clone());
    Ok((store, channel))
}

/// The client every request to the store goes through: the app's name and version as its
/// `User-Agent` and nothing else about the person, no redirects, `request_timeout` a request.
fn http_client(config: &FlowStoreConfig) -> Result<Client, HttpError> {
    Client::builder()
        .user_agent(concat!("Tamma Desktop/", env!("CARGO_PKG_VERSION")))
        .redirect(redirect::Policy::none())
        .timeout(config.request_timeout)
        .build()
}

/// Why [`probe_index`] did not take the store's index. Safe to print: no address, no path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexProbe {
    /// It came and is not one this app trusts (unsigned, another key, another store, ...): no
    /// later check takes it either.
    Refused(String),
    /// It did not come, or could not be saved: a later check may still bring it.
    NotTaken(String),
}

/// Asks for the index at `config`'s address now and checks it as a daemon's check does, saving
/// it under `scratch` (a folder of its own, never a daemon's). Nothing else is fetched.
pub async fn probe_index(config: &FlowStoreConfig, scratch: PathBuf) -> Result<(), IndexProbe> {
    let (source, channel) =
        Source::parse(&config.address).map_err(|r| IndexProbe::Refused(r.to_owned()))?;
    let http = http_client(config).map_err(|_| IndexProbe::NotTaken("no HTTP client".into()))?;
    let file = source
        .get(&http, INDEX, MAX_INDEX_BYTES)
        .await
        .map_err(|e| match e {
            Failed::Refused(r) => IndexProbe::Refused(r.to_string()),
            other => IndexProbe::NotTaken(other.to_string()),
        })?;
    let (name, keys) = (source.name(), config.keys.clone());
    blocking(move || {
        FlowStore::open(&scratch, &name, channel, keys)
            .take_index(&file.bytes, file.etag.as_deref())
    })
    .await
    .map_err(|r| match r {
        Refused::Save(_) => IndexProbe::NotTaken(r.to_string()),
        _ => IndexProbe::Refused(r.to_string()),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    Web(url::Url),
    Folder(PathBuf),
}

/// A fetched file.
#[derive(Debug, PartialEq, Eq)]
struct File {
    bytes: Vec<u8>,
    etag: Option<String>,
}

/// Why a file was not taken. Safe to log: no address, no path and nothing of what was read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum Failed {
    #[error(transparent)]
    Lost(#[from] Lost),
    #[error("{0}")]
    Read(std::io::ErrorKind),
    #[error(transparent)]
    Refused(#[from] Refused),
}

/// Why a file did not come, or not whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum Lost {
    #[error("HTTP {0}")]
    Http(u16),
    #[error("it is larger than {0} bytes")]
    TooLarge(usize),
    #[error("the request timed out")]
    Timeout,
    #[error("its host was not found (DNS)")]
    Dns,
    #[error("the connection was refused")]
    Refused,
    #[error("no secure connection (TLS)")]
    Tls,
    #[error("the request failed on the way")]
    Other,
}

impl Failed {
    /// How the store answers, as this failure tells it: not reached at all (this computer may
    /// be offline); reached with an index this version cannot use (only an update helps);
    /// reached with a file that could not be saved here; or reached and not giving the file.
    fn link(&self) -> PromptStoreLink {
        match self {
            Failed::Lost(Lost::Dns | Lost::Timeout | Lost::Refused | Lost::Other) => {
                PromptStoreLink::Offline
            }
            Failed::Refused(Refused::UnknownSchema | Refused::Signature | Refused::OtherStore) => {
                PromptStoreLink::UpdateNeeded
            }
            Failed::Refused(Refused::Save(_)) => PromptStoreLink::CannotSave,
            Failed::Lost(Lost::Http(_) | Lost::TooLarge(_) | Lost::Tls)
            | Failed::Read(_)
            | Failed::Refused(
                Refused::TooLarge(_)
                | Refused::NotAnIndex
                | Refused::Older { .. }
                | Refused::Changed(_)
                | Refused::WrongBytes,
            ) => PromptStoreLink::Failing,
        }
    }
}

impl Lost {
    /// Its code in [`WebOutcome::reason`].
    fn code(self) -> &'static str {
        match self {
            Lost::Http(_) => "http",
            Lost::TooLarge(_) => "too_large",
            Lost::Timeout => "timeout",
            Lost::Dns => "dns",
            Lost::Refused => "refused",
            Lost::Tls => "tls",
            Lost::Other => "other",
        }
    }

    /// The kind of a client error only: the error's own text holds the address.
    fn of(e: &HttpError) -> Lost {
        if e.is_timeout() {
            return Lost::Timeout;
        }
        let mut cause = e.source();
        while let Some(c) = cause {
            // hyper-util's connect error is private; its text is this fixed word.
            if c.to_string() == "dns error" {
                return Lost::Dns;
            }
            // What rustls did not accept, a certificate included, at connect or once the body
            // has begun. Only rustls's own error counts: hyper gives the same I/O kind
            // (InvalidData) for a malformed body, which is no TLS failure.
            if c.is::<rustls::Error>() {
                return Lost::Tls;
            }
            let io = c.downcast_ref::<std::io::Error>();
            if io.map(std::io::Error::kind) == Some(std::io::ErrorKind::ConnectionRefused) {
                return Lost::Refused;
            }
            // An I/O error's `source` passes over the error it holds.
            cause = match io.and_then(std::io::Error::get_ref) {
                Some(held) => Some(held),
                None => c.source(),
            };
        }
        Lost::Other
    }
}

/// One request to the store, recorded as Tamma's own act once it is over: with how it ended, or
/// as cut off when it is dropped before that.
struct Asked {
    host: String,
    purpose: &'static str,
    end: WebOutcome,
}

impl Asked {
    fn new(base: &url::Url, path: &str) -> Asked {
        Asked {
            host: base.host_str().unwrap_or_default().to_owned(),
            purpose: if path == INDEX {
                "flows.index"
            } else if path.starts_with("prompts/") {
                "flows.prompt"
            } else {
                "flows.version"
            },
            end: WebOutcome {
                status: "cut_off",
                ..WebOutcome::default()
            },
        }
    }

    fn lost(&mut self, why: Lost) -> Lost {
        self.end.status = "failed";
        self.end.reason = Some(why.code());
        why
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        act_own::record(OwnAct::web_requested(&self.host, self.purpose, self.end));
    }
}

impl Source {
    /// The store at `address`, with the channel its last part names.
    fn parse(address: &str) -> Result<(Source, &'static str), &'static str> {
        let address = address.trim();
        let (source, last) = if address.contains("://") {
            let mut url = url::Url::parse(address).map_err(|_| "it is not an address")?;
            // Plain http only to this computer, named by its address: a name such as
            // `localhost` is looked up, and can be made to point elsewhere.
            let loopback = matches!(url.host_str(), Some("127.0.0.1" | "[::1]"));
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

    /// The file at `path`, of at most `cap` bytes.
    async fn get(&self, http: &Client, path: &str, cap: usize) -> Result<File, Failed> {
        match self {
            Source::Folder(dir) => {
                let file = dir.join(path);
                let bytes = blocking(move || read_capped(&file, cap)).await?;
                Ok(File { bytes, etag: None })
            }
            Source::Web(base) => {
                let (answer, asked) = ask(http, base, path, None).await?;
                Ok(file_of(answer, asked, cap).await?)
            }
        }
    }
}

/// Asks for `path` under `base`; with `etag`, only if it changed. The answer, and the request's
/// record to finish.
async fn ask(
    http: &Client,
    base: &url::Url,
    path: &str,
    etag: Option<&str>,
) -> Result<(Response, Asked), Lost> {
    let mut url = base.clone();
    url.set_path(&format!("{}{path}", base.path()));
    let mut request = http.get(url);
    if let Some(etag) = etag {
        request = request.header(header::IF_NONE_MATCH, etag);
    }
    let mut asked = Asked::new(base, path);
    match request.send().await {
        Ok(answer) => {
            asked.end.http_status = Some(answer.status().as_u16());
            Ok((answer, asked))
        }
        Err(e) => Err(asked.lost(Lost::of(&e))),
    }
}

/// The file in an answer, read no further than `cap` bytes.
async fn file_of(mut answer: Response, mut asked: Asked, cap: usize) -> Result<File, Lost> {
    if answer.status() != StatusCode::OK {
        return Err(asked.lost(Lost::Http(answer.status().as_u16())));
    }
    let etag = answer.headers().get(header::ETAG);
    let etag = etag.and_then(|v| v.to_str().ok()).map(str::to_owned);
    let mut bytes = Vec::new();
    loop {
        match answer.chunk().await {
            Ok(Some(chunk)) if bytes.len() + chunk.len() > cap => {
                return Err(asked.lost(Lost::TooLarge(cap)));
            }
            Ok(Some(chunk)) => bytes.extend_from_slice(&chunk),
            Ok(None) => break,
            Err(e) => return Err(asked.lost(Lost::of(&e))),
        }
    }
    asked.end.status = "ok";
    asked.end.bytes = Some(bytes.len());
    Ok(File { bytes, etag })
}

fn read_capped(file: &std::path::Path, cap: usize) -> Result<Vec<u8>, Failed> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(file)
        .and_then(|f| f.take(cap as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| Failed::Read(e.kind()))?;
    if bytes.len() > cap {
        return Err(Lost::TooLarge(cap).into());
    }
    Ok(bytes)
}

/// The flow definitions of one daemon.
pub struct Flows {
    source: Source,
    http: Client,
    store: Arc<Mutex<FlowStore>>,
    /// What was logged of each flow: the sha256 of a version passed over, or why the flow is
    /// off. Once each per daemon.
    logged: Mutex<BTreeSet<(String, String)>>,
    workflows: Arc<Workflows>,
    /// Everything here that may write: it goes on when the check that started it is dropped.
    work: TaskTracker,
    /// A run started to wait for prompts: the next check starts now.
    wake: Arc<Notify>,
}

impl std::fmt::Debug for Flows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Flows").finish_non_exhaustive()
    }
}

impl Flows {
    /// Opens the saved flows under `root` and gives them to `workflows`. No network. A store
    /// that cannot be opened (an address or an HTTP client this app cannot use) gives them a
    /// store with no index that is never asked, and why: a store is in use and none of it can
    /// be read, so work waiting on a flow it turned off stays waiting (it fails closed) and the
    /// person is told what would end it, or can cancel it.
    pub async fn open(
        config: &FlowStoreConfig,
        root: PathBuf,
        workflows: Arc<Workflows>,
    ) -> Option<Arc<Flows>> {
        let http = || http_client(config).map_err(|e| e.to_string());
        Self::open_with(config, root, workflows, http).await
    }

    /// [`Self::open`] with the HTTP client `http` makes.
    async fn open_with(
        config: &FlowStoreConfig,
        root: PathBuf,
        workflows: Arc<Workflows>,
        http: impl FnOnce() -> Result<Client, String>,
    ) -> Option<Arc<Flows>> {
        let never_asked = |workflows: Arc<Workflows>, why: &'static str| {
            blocking(move || {
                workflows.set_shared_flows(tamma_workflows::shared_flows::Loaded {
                    no_index: true,
                    never_asked: Some(why),
                    ..Default::default()
                });
            })
        };
        let (source, channel) = match Source::parse(&config.address) {
            Ok(parsed) => parsed,
            Err(reason) => {
                tracing::error!(reason, "the flow store address is not usable; no flows");
                let why = tamma_workflows::devruns::FLOW_STORE_ADDRESS_UNUSABLE;
                never_asked(workflows, why).await;
                return None;
            }
        };
        let http = match http() {
            Ok(http) => http,
            Err(error) => {
                tracing::error!(%error, "no HTTP client for the flow store; no flows");
                let why = tamma_workflows::devruns::FLOW_STORE_CLIENT_UNUSABLE;
                never_asked(workflows, why).await;
                return None;
            }
        };
        let (name, keys) = (source.name(), config.keys.clone());
        let store = blocking(move || FlowStore::open(&root, &name, channel, keys)).await;
        let wake = Arc::new(Notify::new());
        let waits = wake.clone();
        workflows.on_prompt_wait(Arc::new(move || waits.notify_one()));
        let flows = Arc::new(Flows {
            source,
            http,
            store: Arc::new(Mutex::new(store)),
            logged: Mutex::default(),
            workflows,
            work: TaskTracker::new(),
            wake,
        });
        flows.publish().await;
        Some(flows)
    }

    /// Checks now, then about every hour until `shutdown`; sooner after a failure, sooner still
    /// while a run waits for prompts ([`retry_wait`]), and at once when a run starts to. Each
    /// check gives the workflows the flows again ([`Self::publish`]), which makes each kept
    /// store flow start that may be made now: one whose asker could not be told at the check
    /// before (its device's record unreadable) is asked about again, soon at first, then less
    /// often. The task ends once nothing here writes any more.
    /// A connection coming back (`connected`: a sign-in to Tamma AI, hosted Lawh online again)
    /// checks sooner than the next one due: see [`pause`].
    pub fn start(
        self: Arc<Self>,
        shutdown: CancellationToken,
        connected: Arc<tokio::sync::Notify>,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut failures = 0;
            let mut asker_rounds = 0;
            loop {
                let checked = tokio::select! {
                    biased;
                    () = shutdown.cancelled() => break,
                    checked = self.check() => checked,
                };
                failures = if checked { 0 } else { failures + 1 };
                let workflows = self.workflows.clone();
                let (waiting, asker, link) = self
                    .run(move || {
                        (
                            workflows.waits_for_prompts(),
                            workflows.kept_start_waits_on_its_asker(),
                            workflows.prompt_store_link(),
                        )
                    })
                    .await;
                asker_rounds = if asker { asker_rounds + 1 } else { 0 };
                let wait = retry_wait(failures, asker_rounds, random(), waiting, link);
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => break,
                    () = self.wake.notified() => {}
                    () = pause(wait, failures, &connected) => {}
                }
            }
            self.work.close();
            self.work.wait().await;
        })
    }

    /// One check: the index, then the flow versions and prompt files it needs. Whether all of it
    /// went well.
    pub async fn check(&self) -> bool {
        let index = self.check_index().await;
        if let Err(reason) = &index {
            tracing::warn!(%reason, "the flow index was not updated; the saved flows stay");
        }
        // How the store answered for the prompts waiting runs need, the worst of this check: a
        // later file that came does not hide a needed one that did not.
        let mut link = Answered::default();
        if let Err(failed) = &index {
            self.answered(&mut link, failed.link()).await;
        }
        let mut good = index.is_ok();
        // The versions and prompts are fetched even so: the saved index may still lack some.
        let mut tried = BTreeSet::new();
        let mut tried_prompts = BTreeSet::new();
        loop {
            let mut chosen = self.publish().await;
            if let Some(next) = chosen.wanted.iter().position(|w| !tried.contains(w)) {
                let wanted = chosen.wanted.swap_remove(next);
                tried.insert(wanted.clone());
                let path = wanted.path();
                let got = self.source.get(&self.http, &path, MAX_VERSION_BYTES);
                let taken = match got.await {
                    Ok(file) => {
                        let wanted = wanted.clone();
                        self.with_store(move |s| s.take_version(&wanted, &file.bytes))
                            .await
                            .map_err(Failed::from)
                    }
                    Err(reason) => Err(reason),
                };
                if let Err(reason) = taken {
                    good = false;
                    tracing::warn!(flow = %wanted.id, version = %wanted.version, %reason, "a flow version was not downloaded");
                }
                continue;
            }
            let workflows = self.workflows.clone();
            let needed = self.run(move || workflows.wanted_prompts()).await;
            if let Some(next) = next_prompt(&chosen.wanted_prompts, &tried_prompts, &needed) {
                let wanted = chosen.wanted_prompts.swap_remove(next);
                tried_prompts.insert(wanted.clone());
                let path = wanted.path.clone();
                let got = self.source.get(&self.http, &path, MAX_PROMPT_BYTES);
                let taken = match got.await {
                    Ok(file) => {
                        let wanted = wanted.clone();
                        self.with_store(move |s| s.take_prompt(&wanted, &file.bytes))
                            .await
                            .map_err(Failed::from)
                    }
                    Err(reason) => Err(reason),
                };
                if let Err(reason) = &taken {
                    good = false;
                    tracing::warn!(prompt = %wanted.key, %reason, "a prompt file was not downloaded");
                }
                if needed.contains(&wanted.key) {
                    let got = taken
                        .as_ref()
                        .map_or_else(Failed::link, |_| PromptStoreLink::Downloading);
                    self.answered(&mut link, got).await;
                }
                continue;
            }
            // Nothing a run needs failed in this check: its prompts are coming.
            if link.worst.is_none() {
                self.answered(&mut link, PromptStoreLink::Downloading).await;
            }
            self.tell(&chosen).await;
            if good {
                self.prune(chosen).await;
            }
            return good;
        }
    }

    /// Takes `got`, how the store answered a request for what waiting runs need, into this
    /// check's `link`: the worst so far is said, once it changes.
    async fn answered(&self, link: &mut Answered, got: PromptStoreLink) {
        let Some(worst) = link.take(got) else {
            return;
        };
        let workflows = self.workflows.clone();
        self.run(move || workflows.set_prompt_store_link(worst))
            .await;
    }

    async fn check_index(&self) -> Result<(), Failed> {
        let mut changed = None;
        let etag = self.with_store(|s| s.etag()).await;
        if let (Source::Web(base), Some(etag)) = (&self.source, etag) {
            let (answer, mut asked) = ask(&self.http, base, INDEX, Some(&etag)).await?;
            if answer.status() != StatusCode::NOT_MODIFIED {
                if answer.status().is_client_error() {
                    // The condition itself may be what it refuses.
                    self.with_store(|s| s.drop_etag()).await;
                }
                changed = Some(file_of(answer, asked, MAX_INDEX_BYTES).await?);
            } else {
                asked.end.status = "unchanged";
                drop(asked);
                if self.with_store(FlowStore::reload).await {
                    return Ok(());
                }
                // The saved one is damaged: it is fetched whole.
            }
        }
        let File { bytes, etag } = match changed {
            Some(file) => file,
            None => self.source.get(&self.http, INDEX, MAX_INDEX_BYTES).await?,
        };
        self.with_store(move |s| s.take_index(&bytes, etag.as_deref()))
            .await?;
        Ok(())
    }

    /// Gives the workflows what the saved set holds now.
    async fn publish(&self) -> Chosen {
        let chosen = self.with_store(|s| s.choose()).await;
        self.log(&chosen);
        // Setting the flows also starts the clean-up runs that waited for one (#965) and makes
        // the kept store flow starts that may be made now, so no lock is held here and it is off
        // the async threads.
        let (workflows, loaded, prompts) = (
            self.workflows.clone(),
            chosen.loaded.clone(),
            chosen.prompts.clone(),
        );
        self.run(move || {
            let prompts = prompts.keeping_from(&workflows.store_prompts());
            workflows.set_store_prompts(prompts);
            workflows.set_shared_flows(loaded);
        })
        .await;
        chosen
    }

    fn log(&self, chosen: &Chosen) {
        let (skipped, broken, turned_off) = self.not_logged(chosen);
        for s in skipped {
            tracing::info!(flow = %s.id, version = %s.version, sha256 = %s.sha256, reason = %s.reason, "a flow version was passed over");
        }
        for b in broken {
            tracing::warn!(flow = %b.id, reason = %b.reason, "a flow is off");
        }
        for id in turned_off {
            // Escaped, as every flow id logged from the index.
            tracing::info!(flow = ?id, "a flow is turned off in the flow store");
        }
        let refused = self.prompts_not_logged(chosen);
        if !refused.is_empty() {
            log_refused_prompts(
                &refused,
                chosen.prompts.refused.len(),
                chosen.prompts.listed,
            );
        }
    }

    /// The refused prompt entries this has not returned before, so an hourly check of the same
    /// index does not log all of them again.
    fn prompts_not_logged<'c>(&self, chosen: &'c Chosen) -> Vec<&'c RefusedPrompt> {
        let mut logged = lock(&self.logged);
        let refused = chosen.refused_prompts.iter();
        refused
            .filter(|r| logged.insert((format!("prompt {}", r.key), r.reason.code().to_owned())))
            .collect()
    }

    /// The versions passed over, the flows that are off, and the flows the store turned off,
    /// that this has not returned before.
    fn not_logged<'c>(
        &self,
        chosen: &'c Chosen,
    ) -> (Vec<&'c Skipped>, Vec<&'c Broken>, Vec<&'c String>) {
        let mut logged = lock(&self.logged);
        let mut first = |id: &str, what: &str| logged.insert((id.to_owned(), what.to_owned()));
        let skipped = chosen.skipped.iter();
        let skipped = skipped.filter(|s| first(&s.id, &s.sha256)).collect();
        let broken = chosen.loaded.broken.iter();
        let broken = broken.filter(|b| first(&b.id, &b.reason)).collect();
        let turned_off = chosen.loaded.turned_off.iter();
        let turned_off = turned_off.filter(|id| first(id, "turned_off")).collect();
        (skipped, broken, turned_off)
    }

    /// Deletes the versions nothing uses any more. New runs already start on the chosen ones.
    async fn prune(&self, chosen: Chosen) {
        let workflows = self.workflows.clone();
        match self.run(move || workflows.flow_versions_in_use()).await {
            Ok(running) => self.with_store(move |s| s.prune(&chosen, &running)).await,
            Err(e) => tracing::warn!(error = %e, "unused flow versions were not deleted"),
        }
    }

    /// Tells the person why no flow can run, once until one can.
    async fn tell(&self, chosen: &Chosen) {
        let (workflows, notice) = (self.workflows.clone(), chosen.notice());
        let usable = !chosen.loaded.flows.is_empty();
        let told = self.run(move || match notice {
            Some(notice) => workflows.say_flows(notice).map(drop),
            None if usable => workflows.flows_usable(),
            None => Ok(()),
        });
        if let Err(e) = told.await {
            tracing::warn!(error = %e, "whether the flows can run was not told");
        }
    }

    /// Runs `f` on the store off the async threads.
    async fn with_store<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut FlowStore) -> T + Send + 'static,
    ) -> T {
        let store = self.store.clone();
        self.run(move || f(&mut lock(&store))).await
    }

    /// Runs `f` off the async threads, as work a shutdown waits for.
    async fn run<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> T {
        joined(self.work.spawn_blocking(f)).await
    }
}

/// Runs `f` off the async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    joined(tokio::task::spawn_blocking(f)).await
}

/// What `task` gave; a panic in it goes on here.
async fn joined<T>(task: JoinHandle<T>) -> T {
    match task.await {
        Ok(out) => out,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How the store answered, within one check, for the prompts waiting runs need.
#[derive(Debug, Default)]
struct Answered {
    worst: Option<PromptStoreLink>,
}

impl Answered {
    /// Takes `got`; the worst answer of the check if it is new (to be said), else `None`.
    /// Within a check an answer never takes back a worse one.
    fn take(&mut self, got: PromptStoreLink) -> Option<PromptStoreLink> {
        let worst = self.worst.map_or(got, |w| w.max(got));
        (self.worst != Some(worst)).then(|| {
            self.worst = Some(worst);
            worst
        })
    }
}

/// Which of `wanted` to fetch next: one not `tried` yet, one a waiting run `needs` first.
fn next_prompt(
    wanted: &[WantedPrompt],
    tried: &BTreeSet<WantedPrompt>,
    needs: &BTreeSet<String>,
) -> Option<usize> {
    let untried = |w: &WantedPrompt| !tried.contains(w);
    wanted
        .iter()
        .position(|w| untried(w) && needs.contains(&w.key))
        .or_else(|| wanted.iter().position(untried))
}

/// How long until the next check after `failures` failed ones in a row: [`wait_after`], or
/// sooner ([`waiting_retry`], still spread by `random`): after a failure while a run is
/// `waiting` for prompts (not when the store's `link` says only an update gets them, where
/// asking sooner changes nothing), and while a kept store flow start has waited on its asker
/// (a paired device whose record could not be read) for `asker_rounds` checks in a row.
fn retry_wait(
    failures: u32,
    asker_rounds: u32,
    random: f64,
    waiting: bool,
    link: Option<PromptStoreLink>,
) -> Duration {
    let mut wait = wait_after(failures, random);
    if failures > 0 && waiting && link != Some(PromptStoreLink::UpdateNeeded) {
        wait = wait.min(waiting_retry(failures, random));
    }
    if asker_rounds > 0 {
        wait = wait.min(waiting_retry(asker_rounds, random));
    }
    wait
}

/// The wait before retry `n` (from 1) of something that waits: within [`FIRST_RETRY`] for the
/// first [`FAST_RETRIES`], then each twice the last, up to [`WAITING_RETRY_CEILING`]; spread
/// by `random` in 0..=1.
fn waiting_retry(n: u32, random: f64) -> Duration {
    let doublings = n.saturating_sub(FAST_RETRIES).min(16);
    FIRST_RETRY
        .saturating_mul(1 << doublings)
        .min(WAITING_RETRY_CEILING)
        .mul_f64(0.75 + random / 4.0)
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

/// The wait after a check, with `failures` failed ones in a row: `wait` ([`retry_wait`]), or
/// less once `connected` is told. After a good check a connection back checks at once; after a
/// failure, no sooner than [`FIRST_RETRY`] after it (or `wait`, when that is sooner), so however
/// often a connection comes back the store is not asked more often than the backoff allows.
async fn pause(wait: Duration, failures: u32, connected: &tokio::sync::Notify) {
    let checked_at = tokio::time::Instant::now();
    tokio::select! {
        () = tokio::time::sleep(wait) => {}
        () = connected.notified() => {
            if failures > 0 {
                tokio::time::sleep_until(checked_at + FIRST_RETRY.min(wait)).await;
            }
        }
    }
}

/// A random number in 0..=1. It is never sent.
fn random() -> f64 {
    f64::from(uuid::Uuid::new_v4().as_fields().0) / f64::from(u32::MAX)
}

#[cfg(test)]
mod tests;
