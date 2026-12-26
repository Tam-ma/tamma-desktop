//! Provider problems reach the person through the Orchestrator, as a normal chat message,
//! never as a banner. The hub's `PROVIDER.*` events are the trigger: each one that concerns an
//! account sends that account here, and a background thread asks the hub how the account is
//! now ([`tamma_providers::ProviderHub::account_health`], which also names the real next
//! ready account) and, when that is news, has the Orchestrator post it
//! ([`tamma_workflows::Workflows::post_provider_notice`]).
//!
//! The hub calls its event sink while it holds its own lock, so the sink only queues: the
//! thread reads the hub and writes the workflow store later, never inside the hub's lock.
//!
//! What is news ([`Tracker`]): an account gets an issue it was not reported with (out of
//! usage, needs sign-in, not responding, can't run), or an announced issue ends ("back");
//! Tamma moved work off an account that has no issue of its own (nearly used up, errors). The
//! same notice is not repeated for an account within [`DEBOUNCE_MS`], so a flapping account
//! or repeated health checks never fill the chat, and the Orchestrator's store keeps the last
//! state it reported per account, so a restart does not repeat it either.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use serde_json::Value;
use tamma_providers::health::{AccountHealth, HealthIssue, NamedAccount};
use tamma_providers::{ProviderEvent, ProviderHub};
use tamma_workflows::provider_health::ProviderNotice;
use tamma_workflows::Workflows;

/// The same notice about the same account is not posted again within this time.
pub(crate) const DEBOUNCE_MS: i64 = 30 * 60_000;
/// How often accounts with an announced issue are looked at again, to say when they are back
/// (a resting account comes back without an event).
const RECHECK: Duration = Duration::from_secs(60);

/// What an event asks the thread to look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Signal {
    /// How is this account now? `switched_back`: Tamma just moved work back to it.
    Account { id: String, switched_back: bool },
    /// Tamma moved work from one account to another.
    Switched {
        from: String,
        to: String,
        reason: String,
    },
    /// A higher-ranked chosen account/model was skipped because its driver cannot enforce
    /// required tool or turn restrictions.
    RestrictionsSkipped {
        from: String,
        from_model: String,
        to: String,
        to_model: String,
        role: String,
    },
    /// This account's tool has hooks that do not run in Tamma.
    HooksOff { id: String },
    /// Files were left out of this account's turn.
    FilesLeftOut {
        id: String,
        files: Vec<String>,
        more: u64,
    },
    /// The hub and the Orchestrator are open: handle what waited, look at known issues.
    Wake,
}

/// The account signals one hub event carries (empty for events about no account).
pub(crate) fn signals(e: &ProviderEvent) -> Vec<Signal> {
    use tamma_providers::events as ev;
    let p = &e.payload;
    let s = |k: &str| p.get(k).and_then(Value::as_str).filter(|v| !v.is_empty());
    let account = |id: &str, switched_back: bool| Signal::Account {
        id: id.to_owned(),
        switched_back,
    };
    match e.event_type {
        ev::FAILOVER_SWITCHED => match (s("from"), s("to")) {
            (Some(from), Some(to)) => vec![
                Signal::Switched {
                    from: from.to_owned(),
                    to: to.to_owned(),
                    reason: s("kind").or(s("reason")).unwrap_or("manual").to_lowercase(),
                },
                account(to, false),
            ],
            _ => Vec::new(),
        },
        ev::RESTRICTIONS_SKIPPED => match (s("fromAccountId"), s("toAccountId")) {
            (Some(from), Some(to)) => vec![Signal::RestrictionsSkipped {
                from: from.to_owned(),
                from_model: s("fromModel").unwrap_or_default().to_owned(),
                to: to.to_owned(),
                to_model: s("toModel").unwrap_or_default().to_owned(),
                role: s("role").unwrap_or_default().to_owned(),
            }],
            _ => Vec::new(),
        },
        ev::SWITCHBACK_COMPLETED => s("to")
            .map(|to| vec![account(to, true)])
            .unwrap_or_default(),
        ev::QUOTA_RECOVERED => s("accountId")
            .map(|id| vec![account(id, s("switchedFrom").is_some())])
            .unwrap_or_default(),
        ev::ACCOUNT_FILES_LEFT_OUT => {
            let files: Vec<String> = p["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f.as_str().map(str::to_owned))
                .collect();
            s("accountId")
                .filter(|_| !files.is_empty())
                .map(|id| {
                    vec![Signal::FilesLeftOut {
                        id: id.to_owned(),
                        files,
                        more: p["more"].as_u64().unwrap_or(0),
                    }]
                })
                .unwrap_or_default()
        }
        ev::ACCOUNT_HOOKS_OFF => s("accountId")
            .map(|id| vec![Signal::HooksOff { id: id.to_owned() }])
            .unwrap_or_default(),
        t if t.starts_with("PROVIDER.") && t != ev::ACCOUNT_REMOVED => s("accountId")
            .map(|id| vec![account(id, false)])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn issue_state(state: &str) -> bool {
    matches!(
        state,
        "out" | "sign_in" | "unreachable" | "cannot_run" | "tools_hidden"
    )
}

/// Decides what is news. Pure: the caller supplies the account's health, the last state the
/// Orchestrator reported for it (read once per account) and the time.
///
/// Planning ([`Tracker::observe`], [`Tracker::switched`]) changes nothing the person was
/// told; only [`Tracker::record_posted`], called once the notice is in the chat, does. So a
/// notice that could not be posted (nobody has chatted yet, a store error) is planned again
/// on the next look, and a recovery is never "back" from an issue the person did not hear of.
#[derive(Debug, Default)]
pub(crate) struct Tracker {
    /// The issue last reported (or known) per account (lowercased id).
    announced: HashMap<String, String>,
    /// Accounts whose last reported state was read from the store.
    seeded: HashSet<String>,
    /// When each (account, state) was last posted.
    posted: HashMap<(String, String), i64>,
    /// Accounts with an issue that could not be posted yet: looked at again.
    unposted: HashSet<String>,
    /// One-shot notices (such as `RestrictionsSkipped`) that could not be posted yet because
    /// no chat exists yet (or posting failed): retried on subsequent wakeups/rechecks.
    unposted_notices: Vec<ProviderNotice>,
    /// Last posted `RestrictionsSkipped` destination state per account (lowercased id), used
    /// to dedupe only consecutive identical fallback destinations while always reporting a real
    /// change (e.g. Opus → Sonnet → Opus).
    last_restrictions_skipped: HashMap<String, String>,
}

fn key_of(notice: &ProviderNotice) -> String {
    notice.account().account_id.to_ascii_lowercase()
}

impl Tracker {
    fn seed(&mut self, key: &str, last: impl FnOnce() -> Option<String>) {
        if self.seeded.insert(key.to_owned()) {
            if let Some(state) = last() {
                if issue_state(&state) {
                    self.announced.insert(key.to_owned(), state);
                } else if state.starts_with("restrictions_skipped:") {
                    self.last_restrictions_skipped.insert(key.to_owned(), state);
                }
            }
        }
    }

    /// What the Orchestrator last reported for every account, read at start: an account
    /// left with an issue before a restart is still told "back" when it recovers.
    pub(crate) fn hydrate(&mut self, states: impl IntoIterator<Item = (String, String)>) {
        for (id, state) in states {
            let key = id.to_ascii_lowercase();
            self.seed(&key, || Some(state));
        }
    }

    /// Whether `state` may be posted for `key` now (not within [`DEBOUNCE_MS`] of the same
    /// one).
    fn fresh(&self, key: &str, state: &str, now: i64) -> bool {
        !self
            .posted
            .get(&(key.to_owned(), state.to_owned()))
            .is_some_and(|at| now - at < DEBOUNCE_MS)
    }

    /// The account's health now: an issue it was not reported with, or the end of one.
    pub(crate) fn observe(
        &mut self,
        h: &AccountHealth,
        switched_back: bool,
        last: impl FnOnce() -> Option<String>,
        now: i64,
    ) -> Option<ProviderNotice> {
        let key = h.account.account_id.to_ascii_lowercase();
        self.seed(&key, last);
        self.unposted.remove(&key);
        if !h.enabled {
            // Turned off by the person: nothing to tell, and nothing to be "back" from.
            self.announced.remove(&key);
            return None;
        }
        match h.issue {
            Some(issue) => {
                let state = issue.as_str();
                (self.announced.get(&key).map(String::as_str) != Some(state)
                    && self.fresh(&key, state, now))
                .then(|| ProviderNotice::Issue(h.clone()))
            }
            None => {
                let was = self.announced.get(&key)?;
                if !self.fresh(&key, "back", now) {
                    return None;
                }
                Some(if was == "tools_hidden" {
                    // The account never stopped working: its tools are back, not the account.
                    ProviderNotice::ToolsVisible {
                        account: h.account.clone(),
                    }
                } else {
                    ProviderNotice::Back {
                        account: h.account.clone(),
                        switched_back,
                    }
                })
            }
        }
    }

    /// Tamma moved work off `from` (whose health is given). Only a move the person would not
    /// otherwise hear about: ahead of a limit or after errors, from an account with no issue
    /// of its own (an issue's notice already says where the work went).
    pub(crate) fn switched(
        &self,
        from: &AccountHealth,
        to: NamedAccount,
        reason: &str,
        now: i64,
    ) -> Option<ProviderNotice> {
        // An account that only hides Tamma's tools still takes work: its notice never said
        // where work went, so a move away from it is told.
        if !matches!(reason, "preemptive" | "error")
            || !from.enabled
            || from.issue.is_some_and(HealthIssue::blocks_work)
        {
            return None;
        }
        let notice = ProviderNotice::Switched {
            from: from.account.clone(),
            to,
            reason: reason.to_owned(),
        };
        self.fresh(&key_of(&notice), &notice.state(), now)
            .then_some(notice)
    }

    /// A higher-ranked chosen account/model was skipped because its driver cannot enforce
    /// required tool or turn limits; tell the person plainly instead of silently switching.
    /// Deduplicates only consecutive identical destinations so a real change (e.g. Opus →
    /// Sonnet → Opus) always posts.
    pub(crate) fn restrictions_skipped(
        &mut self,
        from: &AccountHealth,
        from_model: String,
        to: NamedAccount,
        to_model: String,
        role: String,
        _now: i64,
    ) -> Option<ProviderNotice> {
        if !from.enabled {
            return None;
        }
        let notice = ProviderNotice::RestrictionsSkipped {
            from: from.account.clone(),
            from_model,
            to,
            to_model,
            role,
        };
        let key = key_of(&notice);
        let state = notice.state();
        if self.last_restrictions_skipped.get(&key).map(String::as_str) == Some(state.as_str()) {
            // The chat already shows this exact destination: drop any stale intermediate
            // queued skip notice for this account so a later retry never overwrites it.
            self.unposted_notices.retain(|n| {
                !(matches!(n, ProviderNotice::RestrictionsSkipped { .. }) && key_of(n) == key)
            });
            return None;
        }
        Some(notice)
    }

    /// `notice` is in the chat (or the chat already says it): what the person now knows.
    pub(crate) fn record_posted(&mut self, notice: &ProviderNotice, now: i64) {
        let key = key_of(notice);
        let state = notice.state();
        match notice {
            ProviderNotice::Issue(h) => {
                self.unposted.remove(&key);
                if let Some(issue) = h.issue {
                    self.announced
                        .insert(key.clone(), issue.as_str().to_owned());
                }
                self.posted.insert((key, state), now);
            }
            ProviderNotice::Back { .. } | ProviderNotice::ToolsVisible { .. } => {
                self.unposted.remove(&key);
                self.announced.remove(&key);
                self.posted.insert((key, state), now);
            }
            ProviderNotice::HooksOff { .. } | ProviderNotice::FilesLeftOut { .. } => {
                self.unposted_notices
                    .retain(|n| !(key_of(n) == key && n.state() == state));
            }
            ProviderNotice::Switched { .. } => {
                self.posted.insert((key, state), now);
            }
            ProviderNotice::RestrictionsSkipped { .. } => {
                self.unposted_notices
                    .retain(|n| !(key_of(n) == key && n.state() == state));
                self.last_restrictions_skipped.insert(key, state);
            }
        }
    }

    /// `notice` could not be posted: an issue or model-skipped notice is kept and retried
    /// once the person has a chat; nothing is recorded as told.
    pub(crate) fn not_posted(&mut self, notice: &ProviderNotice) {
        match notice {
            ProviderNotice::HooksOff { .. } | ProviderNotice::FilesLeftOut { .. } => {
                if !self.unposted_notices.contains(notice) && self.unposted_notices.len() < 64 {
                    self.unposted_notices.push(notice.clone());
                }
            }
            ProviderNotice::Issue(_) => {
                self.unposted.insert(key_of(notice));
            }
            ProviderNotice::RestrictionsSkipped { .. } => {
                // Collapse the pending queue to the latest destination per account so rapid
                // pre-chat switches (e.g. Opus -> Sonnet -> Opus) always land the chat on the
                // current model rather than dropping a return to an earlier destination.
                let key = key_of(notice);
                self.unposted_notices.retain(|n| {
                    !(matches!(n, ProviderNotice::RestrictionsSkipped { .. }) && key_of(n) == key)
                });
                if self.unposted_notices.len() < 64 {
                    self.unposted_notices.push(notice.clone());
                }
            }
            _ => {}
        }
    }

    /// Pending one-shot notices waiting for a chat to exist so they can be posted.
    pub(crate) fn take_unposted_notices(&mut self) -> Vec<ProviderNotice> {
        std::mem::take(&mut self.unposted_notices)
    }

    /// Accounts with a pending health issue that has not been posted yet.
    pub(crate) fn unposted_accounts(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.unposted.iter().cloned().collect();
        ids.sort();
        ids
    }

    /// Accounts to look at again: an issue was reported (to say when it is back) or is
    /// waiting to be.
    fn to_recheck(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .announced
            .keys()
            .chain(self.unposted.iter())
            .cloned()
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }
}

#[derive(Default)]
struct Slots {
    hub: OnceLock<Weak<ProviderHub>>,
    workflows: OnceLock<Weak<Workflows>>,
}

/// The background notifier: [`Notifier::sender`] goes into the hub's event sink, and
/// [`Notifier::attach`] gives the thread the hub and the Orchestrator once both are open.
pub(crate) struct Notifier {
    slots: Arc<Slots>,
    tx: Mutex<Option<Sender<Signal>>>,
    /// Wakes the thread once attached, so what came in while opening is handled at once.
    wake: Mutex<Option<Sender<Signal>>>,
}

fn take<T>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

impl Notifier {
    /// Starts the thread. It ends when every sender is gone (the hub was dropped).
    pub(crate) fn start() -> Notifier {
        let (tx, rx) = mpsc::channel();
        let slots = Arc::new(Slots::default());
        let worker = slots.clone();
        let spawned = std::thread::Builder::new()
            .name("tamma-provider-health".into())
            .spawn(move || run(&worker, &rx));
        if spawned.is_err() {
            tracing::warn!("provider health notices: cannot start their thread");
        }
        let tx = spawned.is_ok().then_some(tx);
        Notifier {
            slots,
            wake: Mutex::new(tx.clone()),
            tx: Mutex::new(tx),
        }
    }

    /// A sender for the hub's event sink (`None` when the thread could not start). The
    /// notifier keeps none itself past [`Notifier::attach`], so the thread ends with the hub.
    pub(crate) fn sender(&self) -> Option<Sender<Signal>> {
        take(&self.tx)
    }

    pub(crate) fn attach(&self, hub: &Arc<ProviderHub>, workflows: &Arc<Workflows>) {
        let _ = self.slots.hub.set(Arc::downgrade(hub));
        let _ = self.slots.workflows.set(Arc::downgrade(workflows));
        if let Some(wake) = take(&self.wake) {
            let _ = wake.send(Signal::Wake);
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Builds `(retry_notices, batch)` for one wakeup of [`run`]. Always flushes ALL pending
/// unposted items — both restriction notices and pending health-issue accounts — on every
/// signal so an unposted health warning is never starved by unrelated signals. On `Wake` or
/// periodic `RECHECK`, also rechecks already-announced accounts for recovery.
fn collect_wakeup(
    tracker: &mut Tracker,
    waiting: &mut Vec<Signal>,
    signal: Option<Signal>,
    recheck_due: bool,
) -> (Vec<ProviderNotice>, Vec<Signal>) {
    let mut batch = std::mem::take(waiting);
    let retry_notices = tracker.take_unposted_notices();
    let full_recheck = matches!(signal, Some(Signal::Wake) | None) || recheck_due;
    let recheck_ids = if full_recheck {
        tracker.to_recheck()
    } else {
        tracker.unposted_accounts()
    };
    batch.extend(recheck_ids.into_iter().map(|id| Signal::Account {
        id,
        switched_back: false,
    }));
    if let Some(s) = signal.filter(|s| *s != Signal::Wake) {
        batch.push(s);
    }
    (retry_notices, batch)
}

fn run(slots: &Slots, rx: &Receiver<Signal>) {
    run_with_recheck(slots, rx, RECHECK, None);
}

fn run_with_recheck(
    slots: &Slots,
    rx: &Receiver<Signal>,
    recheck: Duration,
    iterations: Option<&std::sync::atomic::AtomicUsize>,
) {
    let mut tracker = Tracker::default();
    let mut hydrated = false;
    let mut waiting: Vec<Signal> = Vec::new();
    let mut last_recheck = std::time::Instant::now();
    loop {
        if let Some(count) = iterations {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let attached = slots.hub.get().and_then(Weak::upgrade).is_some()
            && slots.workflows.get().and_then(Weak::upgrade).is_some();
        let signal = if !attached {
            // Nothing to recheck while unattached (or when Workflows::open failed): block on
            // incoming signals (`Notifier::attach` sends `Signal::Wake`) instead of spinning.
            match rx.recv() {
                Ok(s) => Some(s),
                Err(_) => return,
            }
        } else {
            let wait_for = recheck.saturating_sub(last_recheck.elapsed());
            match rx.recv_timeout(wait_for) {
                Ok(s) => Some(s),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        };
        let (Some(hub), Some(wf)) = (
            slots.hub.get().and_then(Weak::upgrade),
            slots.workflows.get().and_then(Weak::upgrade),
        ) else {
            last_recheck = std::time::Instant::now();
            // Opening / degraded start: keep what came in until the Orchestrator is there (bounded).
            if let Some(s) = signal.filter(|s| *s != Signal::Wake) {
                if waiting.len() < 256 {
                    waiting.push(s);
                }
            }
            continue;
        };
        if !hydrated {
            match wf.provider_notice_states() {
                Ok(states) => {
                    tracker.hydrate(states);
                    hydrated = true;
                }
                Err(e) => tracing::warn!(error = %e, "could not read the provider notices told"),
            }
        }
        let recheck_due = last_recheck.elapsed() >= recheck;
        if matches!(signal, Some(Signal::Wake) | None) || recheck_due {
            last_recheck = std::time::Instant::now();
        }
        let (retry_notices, batch) =
            collect_wakeup(&mut tracker, &mut waiting, signal, recheck_due);
        for notice in retry_notices {
            post(&mut tracker, &hub, &wf, &notice);
        }
        for s in batch {
            if let Some(notice) = decide(&mut tracker, &hub, &wf, s) {
                post(&mut tracker, &hub, &wf, &notice);
            }
        }
    }
}

/// Posts `notice` and records it only once it is in the chat.
fn post(tracker: &mut Tracker, hub: &ProviderHub, wf: &Workflows, notice: &ProviderNotice) {
    let now = now_ms();
    let mut posted = || {
        tracker.record_posted(notice, now);
        let id = &notice.account().account_id;
        match notice {
            ProviderNotice::HooksOff { .. } => hub.notice_posted(id, None),
            ProviderNotice::FilesLeftOut { files, .. } => hub.notice_posted(id, Some(files)),
            _ => {}
        }
    };
    match wf.post_provider_notice(notice) {
        Ok(Some(_)) => posted(),
        // The chat already says this (the store's own dedupe): the person knows.
        Ok(None)
            if wf
                .provider_notice_last(&notice.account().account_id)
                .ok()
                .flatten()
                == Some(notice.state()) =>
        {
            posted();
        }
        // Nobody has chatted yet: say it once they have.
        Ok(None) => tracker.not_posted(notice),
        Err(e) => {
            tracing::warn!(error = %e, "could not post a provider notice to the chat");
            tracker.not_posted(notice);
        }
    }
}

fn decide(
    tracker: &mut Tracker,
    hub: &ProviderHub,
    wf: &Workflows,
    signal: Signal,
) -> Option<ProviderNotice> {
    let last = |id: &str| wf.provider_notice_last(id).ok().flatten();
    let now = now_ms();
    match signal {
        Signal::Wake => None,
        Signal::Account { id, switched_back } => {
            let h = hub.account_health(&id)?;
            tracker.observe(&h, switched_back, || last(&id), now)
        }
        Signal::FilesLeftOut { id, files, more } => Some(ProviderNotice::FilesLeftOut {
            account: hub.account_health(&id)?.account,
            files,
            more,
        }),
        Signal::HooksOff { id } => Some(ProviderNotice::HooksOff {
            account: hub.account_health(&id)?.account,
        }),
        Signal::Switched { from, to, reason } => {
            let from = hub.account_health(&from)?;
            let to = hub.account_health(&to)?.account;
            // The account that lost the work may have an issue of its own: that is the news.
            tracker
                .observe(&from, false, || last(&from.account.account_id), now)
                .or_else(|| tracker.switched(&from, to, &reason, now))
        }
        Signal::RestrictionsSkipped {
            from,
            from_model,
            to,
            to_model,
            role,
        } => {
            let from = hub.account_health(&from)?;
            let to = hub.account_health(&to)?.account;
            tracker.restrictions_skipped(&from, from_model, to, to_model, role, now)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn named(id: &str) -> NamedAccount {
        NamedAccount {
            account_id: id.into(),
            provider: id.split('-').next().unwrap_or(id).into(),
            account: id.into(),
        }
    }

    fn health(id: &str, issue: Option<HealthIssue>) -> AccountHealth {
        AccountHealth {
            account: named(id),
            enabled: true,
            issue,
            code: None,
            resets_at_ms: issue.map(|_| 1_000),
            fallback: issue.map(|_| named("claude-msd")),
        }
    }

    fn none() -> Option<String> {
        None
    }

    /// Plans and, as when the post succeeds, records what was told.
    fn tell(
        t: &mut Tracker,
        h: &AccountHealth,
        switched_back: bool,
        last: impl FnOnce() -> Option<String>,
        now: i64,
    ) -> Option<ProviderNotice> {
        let n = t.observe(h, switched_back, last, now)?;
        t.record_posted(&n, now);
        Some(n)
    }

    fn switch(
        t: &mut Tracker,
        from: &AccountHealth,
        to: NamedAccount,
        reason: &str,
        now: i64,
    ) -> Option<ProviderNotice> {
        let n = t.switched(from, to, reason, now)?;
        t.record_posted(&n, now);
        Some(n)
    }

    #[test]
    fn an_issue_from_before_the_first_chat_is_told_once_the_person_chats() {
        let mut t = Tracker::default();
        let out = health("kimi-code", Some(HealthIssue::Out));
        // No chat yet: the post returns nothing, so nothing is recorded as told.
        let n = t.observe(&out, false, none, 0).expect("planned");
        t.not_posted(&n);
        assert_eq!(t.to_recheck(), vec!["kimi-code".to_owned()]);
        // Still nobody to tell on the next look.
        let n = t.observe(&out, false, none, 60_000).expect("planned again");
        t.not_posted(&n);
        // The person chats: the next look posts it, once.
        let n = t.observe(&out, false, none, 120_000).expect("told now");
        assert!(matches!(n, ProviderNotice::Issue(_)));
        t.record_posted(&n, 120_000);
        assert_eq!(t.observe(&out, false, none, 180_000), None);
    }

    #[test]
    fn a_recovery_before_the_first_chat_is_never_a_phantom_back() {
        let mut t = Tracker::default();
        let n = t
            .observe(
                &health("gemini", Some(HealthIssue::Unreachable)),
                false,
                none,
                0,
            )
            .expect("planned");
        t.not_posted(&n);
        // It recovers before anyone heard of it: no "back", and nothing left to look at.
        assert_eq!(
            t.observe(&health("gemini", None), false, none, 60_000),
            None
        );
        assert!(t.to_recheck().is_empty());
        assert_eq!(
            t.observe(&health("gemini", None), true, none, 120_000),
            None
        );
    }

    #[test]
    fn an_issue_told_before_a_restart_is_still_told_back() {
        let mut t = Tracker::default();
        t.hydrate([
            ("Gemini".to_owned(), "unreachable".to_owned()),
            ("kimi-code".to_owned(), "back".to_owned()),
        ]);
        // The cooldown ended while Tamma was closed: the recheck finds it and says so.
        assert_eq!(t.to_recheck(), vec!["gemini".to_owned()]);
        assert!(matches!(
            tell(
                &mut t,
                &health("gemini", None),
                false,
                || Some("x".into()),
                0
            ),
            Some(ProviderNotice::Back { .. })
        ));
        assert_eq!(
            tell(&mut t, &health("kimi-code", None), false, none, 1),
            None
        );
    }

    #[test]
    fn an_issue_is_told_once_with_the_fallback_and_its_end_once() {
        let mut t = Tracker::default();
        let out = health("kimi-code", Some(HealthIssue::Out));
        let Some(ProviderNotice::Issue(h)) = tell(&mut t, &out, false, none, 0) else {
            panic!("out is news");
        };
        assert_eq!(h.fallback.unwrap().account_id, "claude-msd");
        // Repeated health checks: nothing new.
        for i in 1..10 {
            assert_eq!(tell(&mut t, &out, false, none, i * 60_000), None);
        }
        let back = health("kimi-code", None);
        assert_eq!(
            tell(&mut t, &back, true, none, 3_600_000),
            Some(ProviderNotice::Back {
                account: named("kimi-code"),
                switched_back: true
            })
        );
        assert_eq!(tell(&mut t, &back, false, none, 3_700_000), None);
    }

    #[test]
    fn an_account_that_was_never_reported_is_not_back() {
        let mut t = Tracker::default();
        assert_eq!(tell(&mut t, &health("codex", None), false, none, 0), None);
    }

    #[test]
    fn each_issue_kind_is_told_and_a_new_kind_is_news() {
        let mut t = Tracker::default();
        for (i, issue) in [
            HealthIssue::SignIn,
            HealthIssue::Unreachable,
            HealthIssue::CannotRun,
            HealthIssue::Out,
            HealthIssue::ToolsHidden,
        ]
        .into_iter()
        .enumerate()
        {
            let n = tell(&mut t, &health("codex", Some(issue)), false, none, i as i64);
            assert!(matches!(n, Some(ProviderNotice::Issue(ref h)) if h.issue == Some(issue)));
        }
    }

    #[test]
    fn a_flapping_account_does_not_fill_the_chat() {
        let mut t = Tracker::default();
        let down = health("gemini", Some(HealthIssue::Unreachable));
        let up = health("gemini", None);
        assert!(tell(&mut t, &down, false, none, 0).is_some());
        assert!(tell(&mut t, &up, false, none, 60_000).is_some());
        // Down and up again within the debounce window: quiet.
        assert_eq!(tell(&mut t, &down, false, none, 120_000), None);
        assert_eq!(tell(&mut t, &up, false, none, 180_000), None);
        // Much later it is news again.
        assert!(tell(&mut t, &down, false, none, DEBOUNCE_MS + 1).is_some());
    }

    #[test]
    fn a_restart_does_not_repeat_what_was_reported() {
        let mut t = Tracker::default();
        let out = health("kimi-code", Some(HealthIssue::Out));
        assert_eq!(tell(&mut t, &out, false, || Some("out".into()), 0), None);
        // …and its end is still told.
        assert!(matches!(
            tell(&mut t, &health("kimi-code", None), false, none, 1),
            Some(ProviderNotice::Back { .. })
        ));
        // A reported "back" does not make the next issue old news.
        let mut t = Tracker::default();
        assert!(tell(&mut t, &out, false, || Some("back".into()), 0).is_some());
    }

    #[test]
    fn hidden_tools_are_told_once_and_their_return_is_told_as_such() {
        let mut t = Tracker::default();
        let hidden = AccountHealth {
            fallback: None,
            resets_at_ms: None,
            ..health("opencode-work", Some(HealthIssue::ToolsHidden))
        };
        let Some(ProviderNotice::Issue(h)) = tell(&mut t, &hidden, false, none, 0) else {
            panic!("hidden tools are news");
        };
        assert_eq!(h.issue, Some(HealthIssue::ToolsHidden));
        // Every later turn on the same account: nothing new in the chat.
        for i in 1..10 {
            assert_eq!(tell(&mut t, &hidden, false, none, i * 60_000), None);
        }
        assert_eq!(t.to_recheck(), vec!["opencode-work".to_owned()]);
        assert_eq!(
            tell(
                &mut t,
                &health("opencode-work", None),
                false,
                none,
                3_600_000
            ),
            Some(ProviderNotice::ToolsVisible {
                account: named("opencode-work")
            })
        );
        assert!(t.to_recheck().is_empty());
        // Told before a restart: still known, and its end still told.
        let mut t = Tracker::default();
        t.hydrate([("opencode-work".to_owned(), "tools_hidden".to_owned())]);
        assert_eq!(tell(&mut t, &hidden, false, none, 0), None);
        assert!(matches!(
            tell(&mut t, &health("opencode-work", None), false, none, 1),
            Some(ProviderNotice::ToolsVisible { .. })
        ));
    }

    #[test]
    fn a_move_away_from_an_account_that_only_hides_tamma_tools_is_still_told() {
        let t = Tracker::default();
        let hidden = AccountHealth {
            fallback: None,
            resets_at_ms: None,
            ..health("opencode-work", Some(HealthIssue::ToolsHidden))
        };
        assert!(matches!(
            t.switched(&hidden, named("claude-msd"), "error", 0),
            Some(ProviderNotice::Switched { ref reason, .. }) if reason == "error"
        ));
    }

    #[test]
    fn a_turned_off_account_is_quiet() {
        let mut t = Tracker::default();
        let mut off = health("glm", Some(HealthIssue::Out));
        off.enabled = false;
        assert_eq!(tell(&mut t, &off, false, none, 0), None);
    }

    #[test]
    fn moves_are_told_only_when_nothing_else_explains_them() {
        let mut t = Tracker::default();
        let kimi = health("kimi-code", None);
        assert!(matches!(
            switch(&mut t, &kimi, named("claude-msd"), "preemptive", 0),
            Some(ProviderNotice::Switched { ref reason, .. }) if reason == "preemptive"
        ));
        assert_eq!(
            switch(&mut t, &kimi, named("claude-msd"), "preemptive", 1),
            None
        );
        assert_eq!(
            switch(&mut t, &kimi, named("claude-msd"), "manual", 2),
            None
        );
        assert_eq!(
            switch(&mut t, &kimi, named("claude-msd"), "exhausted", 3),
            None
        );
        let out = health("kimi-code", Some(HealthIssue::Out));
        assert_eq!(switch(&mut t, &out, named("claude-msd"), "error", 4), None);
    }

    #[test]
    fn events_name_the_accounts_to_look_at() {
        use tamma_providers::events as ev;
        let e = |ty: &'static str, p: Value| ProviderEvent::new(ty, p);
        assert_eq!(
            signals(&e(
                ev::LIMIT_NOTICE,
                json!({"accountId": "kimi", "notice": "out"})
            )),
            vec![Signal::Account {
                id: "kimi".into(),
                switched_back: false
            }]
        );
        assert_eq!(
            signals(&e(
                ev::QUOTA_RECOVERED,
                json!({"accountId": "kimi", "switchedFrom": "claude"})
            )),
            vec![Signal::Account {
                id: "kimi".into(),
                switched_back: true
            }]
        );
        assert_eq!(
            signals(&e(
                ev::FAILOVER_SWITCHED,
                json!({"from": "a", "to": "b", "kind": "preemptive"})
            )),
            vec![
                Signal::Switched {
                    from: "a".into(),
                    to: "b".into(),
                    reason: "preemptive".into()
                },
                Signal::Account {
                    id: "b".into(),
                    switched_back: false
                }
            ]
        );
        assert_eq!(
            signals(&e(
                ev::SWITCHBACK_COMPLETED,
                json!({"from": "b", "to": "a"})
            )),
            vec![Signal::Account {
                id: "a".into(),
                switched_back: true
            }]
        );
        assert!(signals(&e(ev::ACCOUNT_REMOVED, json!({"accountId": "a"}))).is_empty());
        assert!(signals(&e(ev::TURN_COMPLETED, json!({"accountId": "a"}))).is_empty());
        assert_eq!(
            signals(&e(
                ev::RESTRICTIONS_SKIPPED,
                json!({
                    "fromAccountId": "codex",
                    "fromModel": "gpt-6.2-astra",
                    "toAccountId": "claude-Hamza",
                    "toModel": "opus",
                    "role": "planner"
                })
            )),
            vec![Signal::RestrictionsSkipped {
                from: "codex".into(),
                from_model: "gpt-6.2-astra".into(),
                to: "claude-Hamza".into(),
                to_model: "opus".into(),
                role: "planner".into(),
            }]
        );
    }

    #[test]
    fn restrictions_skipped_plans_notice_once_per_window() {
        let mut t = Tracker::default();
        let codex = health("codex", None);
        let notice = t
            .restrictions_skipped(
                &codex,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "opus".into(),
                "planner".into(),
                0,
            )
            .expect("first skip should notify");
        assert!(matches!(
            notice,
            ProviderNotice::RestrictionsSkipped {
                ref from_model,
                ref role,
                ..
            } if from_model == "gpt-6.2-astra" && role == "planner"
        ));
        t.record_posted(&notice, 0);
        // Immediate repeat for another role with the same skipped account+model -> same fallback
        // account+model is debounced.
        assert_eq!(
            t.restrictions_skipped(
                &codex,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "opus".into(),
                "implementer".into(),
                1_000,
            ),
            None
        );
        // Switching to a different destination model on the same fallback account is NOT hidden.
        let sonnet = t
            .restrictions_skipped(
                &codex,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "sonnet".into(),
                "tester".into(),
                2_000,
            )
            .expect("changed destination model must notify");
        assert!(matches!(
            sonnet,
            ProviderNotice::RestrictionsSkipped { ref to_model, .. } if to_model == "sonnet"
        ));
        t.record_posted(&sonnet, 2_000);
        // Consecutive identical Sonnet is suppressed.
        assert_eq!(
            t.restrictions_skipped(
                &codex,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "sonnet".into(),
                "reviewer".into(),
                2_500,
            ),
            None
        );
        // Switching back Opus -> Sonnet -> Opus within the debounce window is a real change and
        // MUST post so the chat does not stay stuck saying Sonnet.
        let back_to_opus = t
            .restrictions_skipped(
                &codex,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "opus".into(),
                "repairer".into(),
                3_000,
            )
            .expect("Opus -> Sonnet -> Opus must post again");
        assert!(matches!(
            back_to_opus,
            ProviderNotice::RestrictionsSkipped { ref to_model, .. } if to_model == "opus"
        ));
    }

    #[test]
    fn posting_restrictions_skipped_does_not_drop_pending_health_issue() {
        let mut t = Tracker::default();
        let codex_sign_in = health("codex", Some(HealthIssue::SignIn));

        // Before chat exists, queue BOTH a sign-in health issue and a restriction notice for codex.
        let issue = t
            .observe(&codex_sign_in, false, none, 0)
            .expect("sign-in issue planned");
        t.not_posted(&issue);
        let skipped = t
            .restrictions_skipped(
                &codex_sign_in,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "opus".into(),
                "planner".into(),
                1_000,
            )
            .expect("skip notice planned");
        t.not_posted(&skipped);
        assert_eq!(t.to_recheck(), vec!["codex".to_owned()]);

        // Chat now exists and an unrelated signal flushes the pending restriction notice first:
        // posting `RestrictionsSkipped` must NOT clear the pending `SignIn` health issue.
        let pending = t.take_unposted_notices();
        assert_eq!(pending, vec![skipped.clone()]);
        t.record_posted(&pending[0], 2_000);
        assert_eq!(
            t.to_recheck(),
            vec!["codex".to_owned()],
            "pending health issue must remain queued for retry after skip notice posts"
        );

        // Next recheck re-plans and posts the sign-in issue, which then clears `unposted`.
        let retry_issue = t
            .observe(&codex_sign_in, false, none, 3_000)
            .expect("sign-in issue must still be reported once chat exists");
        assert!(matches!(
            retry_issue,
            ProviderNotice::Issue(ref h) if h.issue == Some(HealthIssue::SignIn)
        ));
        t.record_posted(&retry_issue, 3_000);
        assert!(t.announced.get("codex").map(String::as_str) == Some("sign_in"));
    }

    #[test]
    fn a_hooks_notice_waits_for_a_chat_and_is_not_an_issue_of_the_account() {
        let e = ProviderEvent::new(
            tamma_providers::events::ACCOUNT_HOOKS_OFF,
            json!({"accountId": "claude-msd"}),
        );
        assert_eq!(
            signals(&e),
            vec![Signal::HooksOff {
                id: "claude-msd".into()
            }]
        );
        let left_out = json!({"accountId": "claude-msd", "files": ["CLAUDE.md"], "more": 1});
        assert_eq!(
            signals(&ProviderEvent::new(
                tamma_providers::events::ACCOUNT_FILES_LEFT_OUT,
                left_out
            )),
            vec![Signal::FilesLeftOut {
                id: "claude-msd".into(),
                files: vec!["CLAUDE.md".into()],
                more: 1
            }]
        );
        let mut t = Tracker::default();
        let notice = ProviderNotice::HooksOff {
            account: named("claude-msd"),
        };
        t.not_posted(&notice);
        t.not_posted(&notice);
        assert_eq!(t.take_unposted_notices(), vec![notice.clone()]);
        t.not_posted(&notice);
        t.record_posted(&notice, 1);
        assert!(t.take_unposted_notices().is_empty());
        assert!(t.to_recheck().is_empty());
        assert_eq!(
            tell(&mut t, &health("claude-msd", None), false, none, 2),
            None
        );
    }

    #[test]
    fn restrictions_skipped_is_queued_when_no_chat_exists_yet_and_flushed_later() {
        let mut t = Tracker::default();
        let codex = health("codex", None);
        let notice = t
            .restrictions_skipped(
                &codex,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "opus".into(),
                "planner".into(),
                0,
            )
            .expect("planned");

        // No chat exists yet: `not_posted` queues the notice instead of dropping it, deduping
        // identical retries, and does not mark it as posted.
        t.not_posted(&notice);
        t.not_posted(&notice);
        let pending = t.take_unposted_notices();
        assert_eq!(pending, vec![notice.clone()]);

        // Still no chat on the next recheck: put back in the queue.
        t.not_posted(&pending[0]);
        let retry = t.take_unposted_notices();
        assert_eq!(retry, vec![notice.clone()]);

        // Once a chat exists and posting succeeds, `record_posted` clears any queued copy and
        // dedupes consecutive identical destinations.
        t.not_posted(&notice);
        t.record_posted(&notice, 10_000);
        assert!(t.take_unposted_notices().is_empty());
        assert_eq!(
            t.restrictions_skipped(
                &codex,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "opus".into(),
                "implementer".into(),
                11_000,
            ),
            None
        );
    }

    #[test]
    fn queued_restrictions_skipped_collapses_to_latest_model_before_chat() {
        let mut t = Tracker::default();
        let codex = health("codex", None);

        // Queue Opus -> Sonnet -> Opus before any chat exists.
        let opus1 = t
            .restrictions_skipped(
                &codex,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "opus".into(),
                "planner".into(),
                0,
            )
            .expect("opus1");
        t.not_posted(&opus1);

        let sonnet = t
            .restrictions_skipped(
                &codex,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "sonnet".into(),
                "tester".into(),
                1_000,
            )
            .expect("sonnet");
        t.not_posted(&sonnet);

        let opus2 = t
            .restrictions_skipped(
                &codex,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "opus".into(),
                "repairer".into(),
                2_000,
            )
            .expect("opus2");
        t.not_posted(&opus2);

        // When chat exists and an unrelated signal arrives, the queue flushes the current model
        // (Opus), never ending on stale Sonnet.
        let mut waiting = Vec::new();
        let (retry_notices, _) = collect_wakeup(
            &mut t,
            &mut waiting,
            Some(Signal::Account {
                id: "other".into(),
                switched_back: false,
            }),
            false,
        );
        assert_eq!(retry_notices.len(), 1, "{retry_notices:?}");
        assert!(matches!(
            &retry_notices[0],
            ProviderNotice::RestrictionsSkipped { to_model, .. } if to_model == "opus"
        ));
        t.record_posted(&retry_notices[0], 3_000);

        // If chat already says Opus, a transient failed Sonnet notice is dropped once routing
        // returns to Opus so a later retry never reverts the chat to Sonnet.
        let failed_sonnet = t
            .restrictions_skipped(
                &codex,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "sonnet".into(),
                "tester".into(),
                4_000,
            )
            .expect("sonnet planned");
        t.not_posted(&failed_sonnet);
        assert_eq!(
            t.restrictions_skipped(
                &codex,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "opus".into(),
                "repairer".into(),
                5_000,
            ),
            None
        );
        assert!(t.take_unposted_notices().is_empty());
    }

    #[test]
    fn unrelated_signal_flushes_both_pending_health_issue_and_skip_notice_immediately() {
        let mut t = Tracker::default();
        let codex_sign_in = health("codex", Some(HealthIssue::SignIn));

        // Queue BOTH a Codex sign-in issue and a Codex restriction notice before chat exists.
        let issue = t
            .observe(&codex_sign_in, false, none, 0)
            .expect("sign-in planned");
        t.not_posted(&issue);
        let skipped = t
            .restrictions_skipped(
                &codex_sign_in,
                "gpt-6.2-astra".into(),
                named("claude-Hamza"),
                "opus".into(),
                "planner".into(),
                1_000,
            )
            .expect("skip planned");
        t.not_posted(&skipped);

        // Chat now exists and an ordinary unrelated signal arrives (recheck_due = false):
        // BOTH the pending restriction notice AND the pending health-issue account (`codex`)
        // must be scheduled for immediate flush, never postponed behind unrelated signals.
        let mut waiting = Vec::new();
        let (retry_notices, batch) = collect_wakeup(
            &mut t,
            &mut waiting,
            Some(Signal::Account {
                id: "other-account".into(),
                switched_back: false,
            }),
            false,
        );
        assert_eq!(retry_notices, vec![skipped]);
        assert!(
            batch.contains(&Signal::Account {
                id: "codex".into(),
                switched_back: false,
            }),
            "pending sign-in health issue must flush on ordinary signals too: {batch:?}"
        );
        assert!(batch.contains(&Signal::Account {
            id: "other-account".into(),
            switched_back: false,
        }));
    }

    #[test]
    fn unattached_notifier_sleeps_without_spinning_after_recheck_interval() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (tx, rx) = mpsc::channel();
        let slots = Arc::new(Slots::default());
        let iterations = Arc::new(AtomicUsize::new(0));
        let worker_slots = Arc::clone(&slots);
        let worker_iters = Arc::clone(&iterations);

        let handle = std::thread::spawn(move || {
            run_with_recheck(
                &worker_slots,
                &rx,
                Duration::from_millis(10),
                Some(&worker_iters),
            );
        });

        // Wait well past multiple 10ms recheck intervals with workflows never attached
        // (degraded start after failed `Workflows::open`) and `tx` held open: the loop must
        // stay blocked instead of spinning.
        std::thread::sleep(Duration::from_millis(80));
        let before_signal = iterations.load(Ordering::SeqCst);
        assert!(
            before_signal <= 1,
            "unattached notifier spun {before_signal} iterations past recheck interval"
        );

        // Sending a signal while unattached wakes once to buffer it, then blocks again.
        tx.send(Signal::Account {
            id: "codex".into(),
            switched_back: false,
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let after_signal = iterations.load(Ordering::SeqCst);
        assert!(
            after_signal <= 2,
            "unattached notifier spun {after_signal} iterations after buffering a signal"
        );

        drop(tx);
        handle.join().unwrap();
    }

    /// Hooks are said once they are in the chat, not once they were seen: a restart before the
    /// first chat says them again.
    #[test]
    fn a_notice_counts_as_told_only_once_it_is_in_the_chat() {
        let dir = tempfile::tempdir().unwrap();
        let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
        let mut providers = crate::DaemonConfig::new(root).providers;
        providers.ambient = tamma_providers::AmbientEnv::Fixed(Vec::new());
        providers.env_secrets = Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
        providers.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
        let hub = Arc::new(
            ProviderHub::open(
                providers,
                tamma_providers::events::null_sink(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        let account = json!({"instance_id": "claude-msd", "driver": "claude",
            "account_home": "isolated", "models": ["m"]});
        hub.register(serde_json::from_value(account).unwrap())
            .unwrap();
        let wf = Workflows::open(
            tamma_workflows::WorkflowsConfig::new(
                dir.path().into(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            Arc::new(|_| Ok(())),
        )
        .unwrap();
        let notice = ProviderNotice::HooksOff {
            account: named("claude-msd"),
        };
        let mut tracker = Tracker::default();
        post(&mut tracker, &hub, &wf, &notice);
        assert!(!hub.hooks_off_told("claude-msd"), "there is no chat yet");
        assert_eq!(tracker.take_unposted_notices(), vec![notice.clone()]);
        // The message is stored whether or not a model answers it.
        let _ = wf.orc_chat(json!({"text": "hello", "project_id": "p"}), "local:test");
        post(&mut tracker, &hub, &wf, &notice);
        assert!(hub.hooks_off_told("claude-msd"));
        assert!(tracker.take_unposted_notices().is_empty());
    }
}
