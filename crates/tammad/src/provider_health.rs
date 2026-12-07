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
use tamma_providers::health::{AccountHealth, NamedAccount};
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
        ev::SWITCHBACK_COMPLETED => s("to")
            .map(|to| vec![account(to, true)])
            .unwrap_or_default(),
        ev::QUOTA_RECOVERED => s("accountId")
            .map(|id| vec![account(id, s("switchedFrom").is_some())])
            .unwrap_or_default(),
        t if t.starts_with("PROVIDER.") && t != ev::ACCOUNT_REMOVED => s("accountId")
            .map(|id| vec![account(id, false)])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn issue_state(state: &str) -> bool {
    matches!(state, "out" | "sign_in" | "unreachable" | "cannot_run")
}

/// Decides what is news. Pure: the caller supplies the account's health, the last state the
/// Orchestrator reported for it (read once per account) and the time.
#[derive(Debug, Default)]
pub(crate) struct Tracker {
    /// The issue last reported (or known) per account (lowercased id).
    announced: HashMap<String, String>,
    /// Accounts whose last reported state was read from the store.
    seeded: HashSet<String>,
    /// When each (account, state) was last posted.
    posted: HashMap<(String, String), i64>,
}

impl Tracker {
    fn seed(&mut self, key: &str, last: impl FnOnce() -> Option<String>) {
        if self.seeded.insert(key.to_owned()) {
            if let Some(state) = last().filter(|s| issue_state(s)) {
                self.announced.insert(key.to_owned(), state);
            }
        }
    }

    /// Whether `state` may be posted for `key` now (not within [`DEBOUNCE_MS`] of the same
    /// one); records it when so.
    fn fresh(&mut self, key: &str, state: &str, now: i64) -> bool {
        let slot = (key.to_owned(), state.to_owned());
        if self
            .posted
            .get(&slot)
            .is_some_and(|at| now - at < DEBOUNCE_MS)
        {
            return false;
        }
        self.posted.insert(slot, now);
        true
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
        if !h.enabled {
            // Turned off by the person: nothing to tell, and nothing to be "back" from.
            self.announced.remove(&key);
            return None;
        }
        match h.issue {
            Some(issue) => {
                let state = issue.as_str();
                if self.announced.get(&key).map(String::as_str) == Some(state) {
                    return None;
                }
                self.announced.insert(key.clone(), state.to_owned());
                self.fresh(&key, state, now)
                    .then(|| ProviderNotice::Issue(h.clone()))
            }
            None => {
                self.announced.remove(&key)?;
                self.fresh(&key, "back", now).then(|| ProviderNotice::Back {
                    account: h.account.clone(),
                    switched_back,
                })
            }
        }
    }

    /// Tamma moved work off `from` (whose health is given). Only a move the person would not
    /// otherwise hear about: ahead of a limit or after errors, from an account with no issue
    /// of its own (an issue's notice already says where the work went).
    pub(crate) fn switched(
        &mut self,
        from: &AccountHealth,
        to: NamedAccount,
        reason: &str,
        now: i64,
    ) -> Option<ProviderNotice> {
        if !matches!(reason, "preemptive" | "error") || !from.enabled || from.issue.is_some() {
            return None;
        }
        let key = from.account.account_id.to_ascii_lowercase();
        let state = format!("switched:{reason}:{}", to.account_id.to_ascii_lowercase());
        self.fresh(&key, &state, now)
            .then(|| ProviderNotice::Switched {
                from: from.account.clone(),
                to,
                reason: reason.to_owned(),
            })
    }

    /// Accounts with an issue reported, to look at again.
    fn with_issue(&self) -> Vec<String> {
        self.announced.keys().cloned().collect()
    }
}

#[derive(Default)]
struct Slots {
    hub: OnceLock<Weak<ProviderHub>>,
    workflows: OnceLock<Weak<Workflows>>,
}

/// The background notifier: [`Notifier::sender`] goes into the hub's event sink, and
/// [`Notifier::attach`] gives the thread the hub and the Orchestrator once both are open.
#[derive(Clone)]
pub(crate) struct Notifier {
    slots: Arc<Slots>,
    tx: Arc<Mutex<Option<Sender<Signal>>>>,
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
        Notifier {
            slots,
            tx: Arc::new(Mutex::new(spawned.is_ok().then_some(tx))),
        }
    }

    /// A sender for the hub's event sink (`None` when the thread could not start). The
    /// notifier keeps none itself, so the thread ends with the hub.
    pub(crate) fn sender(&self) -> Option<Sender<Signal>> {
        self.tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    pub(crate) fn attach(&self, hub: &Arc<ProviderHub>, workflows: &Arc<Workflows>) {
        let _ = self.slots.hub.set(Arc::downgrade(hub));
        let _ = self.slots.workflows.set(Arc::downgrade(workflows));
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn run(slots: &Slots, rx: &Receiver<Signal>) {
    let mut tracker = Tracker::default();
    let mut waiting: Vec<Signal> = Vec::new();
    loop {
        let signal = match rx.recv_timeout(RECHECK) {
            Ok(s) => Some(s),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let (Some(hub), Some(wf)) = (
            slots.hub.get().and_then(Weak::upgrade),
            slots.workflows.get().and_then(Weak::upgrade),
        ) else {
            // Opening: keep what came in until the Orchestrator is there (bounded).
            if let Some(s) = signal {
                if waiting.len() < 256 {
                    waiting.push(s);
                }
            }
            continue;
        };
        let mut batch = std::mem::take(&mut waiting);
        match signal {
            Some(s) => batch.push(s),
            None => batch.extend(tracker.with_issue().into_iter().map(|id| Signal::Account {
                id,
                switched_back: false,
            })),
        }
        for s in batch {
            if let Some(notice) = decide(&mut tracker, &hub, &wf, s) {
                if let Err(e) = wf.post_provider_notice(&notice) {
                    tracing::warn!(error = %e, "could not post a provider notice to the chat");
                }
            }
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
        Signal::Account { id, switched_back } => {
            let h = hub.account_health(&id)?;
            tracker.observe(&h, switched_back, || last(&id), now)
        }
        Signal::Switched { from, to, reason } => {
            let from = hub.account_health(&from)?;
            let to = hub.account_health(&to)?.account;
            // The account that lost the work may have an issue of its own: that is the news.
            tracker
                .observe(&from, false, || last(&from.account.account_id), now)
                .or_else(|| tracker.switched(&from, to, &reason, now))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tamma_providers::health::HealthIssue;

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
            resets_at_ms: issue.map(|_| 1_000),
            fallback: issue.map(|_| named("claude-msd")),
        }
    }

    fn none() -> Option<String> {
        None
    }

    #[test]
    fn an_issue_is_told_once_with_the_fallback_and_its_end_once() {
        let mut t = Tracker::default();
        let out = health("kimi-code", Some(HealthIssue::Out));
        let Some(ProviderNotice::Issue(h)) = t.observe(&out, false, none, 0) else {
            panic!("out is news");
        };
        assert_eq!(h.fallback.unwrap().account_id, "claude-msd");
        // Repeated health checks: nothing new.
        for i in 1..10 {
            assert_eq!(t.observe(&out, false, none, i * 60_000), None);
        }
        let back = health("kimi-code", None);
        assert_eq!(
            t.observe(&back, true, none, 3_600_000),
            Some(ProviderNotice::Back {
                account: named("kimi-code"),
                switched_back: true
            })
        );
        assert_eq!(t.observe(&back, false, none, 3_700_000), None);
    }

    #[test]
    fn an_account_that_was_never_reported_is_not_back() {
        let mut t = Tracker::default();
        assert_eq!(t.observe(&health("codex", None), false, none, 0), None);
    }

    #[test]
    fn each_issue_kind_is_told_and_a_new_kind_is_news() {
        let mut t = Tracker::default();
        for (i, issue) in [
            HealthIssue::SignIn,
            HealthIssue::Unreachable,
            HealthIssue::CannotRun,
            HealthIssue::Out,
        ]
        .into_iter()
        .enumerate()
        {
            let n = t.observe(&health("codex", Some(issue)), false, none, i as i64);
            assert!(matches!(n, Some(ProviderNotice::Issue(ref h)) if h.issue == Some(issue)));
        }
    }

    #[test]
    fn a_flapping_account_does_not_fill_the_chat() {
        let mut t = Tracker::default();
        let down = health("gemini", Some(HealthIssue::Unreachable));
        let up = health("gemini", None);
        assert!(t.observe(&down, false, none, 0).is_some());
        assert!(t.observe(&up, false, none, 60_000).is_some());
        // Down and up again within the debounce window: quiet.
        assert_eq!(t.observe(&down, false, none, 120_000), None);
        assert_eq!(t.observe(&up, false, none, 180_000), None);
        // Much later it is news again.
        assert!(t.observe(&down, false, none, DEBOUNCE_MS + 1).is_some());
    }

    #[test]
    fn a_restart_does_not_repeat_what_was_reported() {
        let mut t = Tracker::default();
        let out = health("kimi-code", Some(HealthIssue::Out));
        assert_eq!(t.observe(&out, false, || Some("out".into()), 0), None);
        // …and its end is still told.
        assert!(matches!(
            t.observe(&health("kimi-code", None), false, none, 1),
            Some(ProviderNotice::Back { .. })
        ));
        // A reported "back" does not make the next issue old news.
        let mut t = Tracker::default();
        assert!(t.observe(&out, false, || Some("back".into()), 0).is_some());
    }

    #[test]
    fn a_turned_off_account_is_quiet() {
        let mut t = Tracker::default();
        let mut off = health("glm", Some(HealthIssue::Out));
        off.enabled = false;
        assert_eq!(t.observe(&off, false, none, 0), None);
    }

    #[test]
    fn moves_are_told_only_when_nothing_else_explains_them() {
        let mut t = Tracker::default();
        let kimi = health("kimi-code", None);
        assert!(matches!(
            t.switched(&kimi, named("claude-msd"), "preemptive", 0),
            Some(ProviderNotice::Switched { ref reason, .. }) if reason == "preemptive"
        ));
        assert_eq!(
            t.switched(&kimi, named("claude-msd"), "preemptive", 1),
            None
        );
        assert_eq!(t.switched(&kimi, named("claude-msd"), "manual", 2), None);
        assert_eq!(t.switched(&kimi, named("claude-msd"), "exhausted", 3), None);
        let out = health("kimi-code", Some(HealthIssue::Out));
        assert_eq!(t.switched(&out, named("claude-msd"), "error", 4), None);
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
    }
}
