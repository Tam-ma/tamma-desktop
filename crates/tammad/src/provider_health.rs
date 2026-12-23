//! Provider problems reach the person through the Orchestrator, as a normal chat message,
//! never as a banner. The hub's `PROVIDER.*` events are the trigger: each one that concerns an
//! account sends that account here, and a background thread asks the hub how the account is
//! now ([`tamma_providers::ProviderHub::account_health`]) and, when that is news, has the
//! Orchestrator post it
//! ([`tamma_workflows::Workflows::post_provider_notice`]).
//!
//! The hub calls its event sink while it holds its own lock, so the sink only queues: the
//! thread reads the hub and writes the workflow store later, never inside the hub's lock.
//!
//! What is news ([`Tracker`]): an account gets an issue it was not reported with (out of
//! usage, needs sign-in, not responding, can't run), or an announced issue ends ("back");
//! Tamma moved work off an account with an issue (naming the account and model that took it:
//! only a move knows them), off one model that ran out, or off an account or model with no
//! issue of its own (nearly used up, errors). A move the person picked is not told: they know.
//! Each ranking's move is told once, until that ranking runs its first choice again or the
//! window it ran out in resets. The same issue is not repeated for an account within
//! [`DEBOUNCE_MS`], so a flapping account or repeated health checks never fill the chat, and
//! the Orchestrator's store keeps every notice it posted, so a restart does not repeat them
//! either.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use serde_json::Value;
use tamma_providers::health::{AccountHealth, NamedAccount};
use tamma_providers::{ProviderEvent, ProviderHub};
use tamma_workflows::provider_health::{ProviderNotice, ToldNotice, WorkStop, MOVED};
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
    /// Tamma moved `role` work ranked by `chain` off `from` running `from_model` to `to`
    /// running `to_model` (empty: that account's default model), on its own (`reason`).
    Switched {
        from: String,
        from_model: String,
        to: String,
        to_model: String,
        role: String,
        chain: String,
        reason: String,
    },
    /// `role` work ranked by `chain` left `from` running `from_model` for its limits, to `to`
    /// running `to_model` (`QUOTA_FELL_BACK`, on its own: Tamma chose it). `out_of_usage`: the
    /// model or account ran out, until `resets_at` when known; otherwise it is nearly used up.
    FellBack {
        from: String,
        from_model: String,
        to: String,
        to_model: String,
        role: String,
        chain: String,
        resets_at: Option<i64>,
        out_of_usage: bool,
    },
    /// A new piece of work ranked by `chain` runs on its first choice: no move of that
    /// ranking's work is current any more.
    FirstChoice { chain: String },
    /// A higher-ranked chosen account/model was skipped because its driver cannot enforce
    /// required tool or turn restrictions.
    RestrictionsSkipped {
        from: String,
        from_model: String,
        to: String,
        to_model: String,
        role: String,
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
        // The person picked the account: they know where the work went.
        ev::FAILOVER_SWITCHED if s("kind") == Some("manual") => Vec::new(),
        ev::FAILOVER_SWITCHED => match (s("from"), s("to"), s("role"), s("chainId"), s("kind")) {
            (Some(from), Some(to), Some(role), Some(chain), Some(kind)) => vec![
                Signal::Switched {
                    from: from.to_owned(),
                    from_model: s("fromModel").unwrap_or_default().to_owned(),
                    to: to.to_owned(),
                    to_model: s("model").unwrap_or_default().to_owned(),
                    role: role.to_owned(),
                    chain: chain.to_owned(),
                    reason: kind.to_owned(),
                },
                account(to, false),
            ],
            _ => Vec::new(),
        },
        ev::ROUTING_SELECTED => match (p.get("position").and_then(Value::as_u64), s("chainId")) {
            (Some(0), Some(chain)) => vec![Signal::FirstChoice {
                chain: chain.to_owned(),
            }],
            _ => Vec::new(),
        },
        // The person took an offered switch: they chose it, and the turn's reply says so.
        ev::QUOTA_FELL_BACK if s("mode") == Some("accepted") => Vec::new(),
        // Work left an account for its limits: it ran out (the hub then sends no
        // `FAILOVER_SWITCHED`), or routing passed over it, used up or nearly.
        ev::QUOTA_FELL_BACK => match (
            s("fromAccountId"),
            s("toAccountId"),
            s("role"),
            s("chainId"),
        ) {
            (Some(from), Some(to), Some(role), Some(chain)) => vec![Signal::FellBack {
                from: from.to_owned(),
                from_model: s("fromModel").unwrap_or_default().to_owned(),
                to: to.to_owned(),
                to_model: s("toModel").unwrap_or_default().to_owned(),
                role: role.to_owned(),
                chain: chain.to_owned(),
                resets_at: p.get("resetsAt").and_then(Value::as_i64),
                out_of_usage: s("fromReason") == Some("out_of_usage"),
            }],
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
        ev::SWITCHBACK_COMPLETED => {
            let mut out: Vec<Signal> = s("to").map(|to| account(to, true)).into_iter().collect();
            // Back on the ranking's first choice: that ranking's moves are over.
            if let (Some(0), Some(chain)) =
                (p.get("position").and_then(Value::as_u64), s("chainId"))
            {
                out.push(Signal::FirstChoice {
                    chain: chain.to_owned(),
                });
            }
            out
        }
        ev::QUOTA_RECOVERED => s("accountId")
            .map(|id| vec![account(id, s("switchedFrom").is_some())])
            .unwrap_or_default(),
        t if t.starts_with("PROVIDER.") && t != ev::ACCOUNT_REMOVED => s("accountId")
            .map(|id| vec![account(id, false)])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// The issue a reported state says the account has: the state itself, or the issue before
/// where its work moved (`sign_in:moved:reviewer:claude:sonnet`).
fn announced_issue(state: &str) -> Option<&str> {
    let issue = state.split_once(MOVED).map_or(state, |(issue, _)| issue);
    matches!(
        issue,
        "out" | "sign_in" | "unreachable" | "cannot_run" | "tools_hidden"
    )
    .then_some(issue)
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
    /// One-shot notices (`RestrictionsSkipped`, `MovedOff`) that could not be posted yet because
    /// no chat exists yet (or posting failed): retried on subsequent wakeups/rechecks.
    unposted_notices: Vec<ProviderNotice>,
    /// Last posted `RestrictionsSkipped` destination state per account (lowercased id), used
    /// to dedupe only consecutive identical fallback destinations while always reporting a real
    /// change (e.g. Opus → Sonnet → Opus).
    last_restrictions_skipped: HashMap<String, String>,
    /// Last posted move (`MovedOff`, `ModelOut`, `Switched`) per account (lowercased) and
    /// ranking (chain id): a move to where that ranking's work already went is not news, a
    /// move anywhere else is (A → B → A tells the return to A). Each ranking has its own
    /// order, so two projects ranking one role differently each keep their own.
    last_moved: HashMap<(String, String), Moved>,
}

/// A move told for one account and ranking ([`Tracker::last_moved`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Moved {
    /// The notice's [`ProviderNotice::state`].
    state: String,
    /// When the account or model it moved off comes back (the window resets): from then on
    /// the same move is news again.
    until: Option<i64>,
}

/// Where Tamma moved `role` work ranked by `chain`: to `to`, running `to_model` (empty: that
/// account's default model).
#[derive(Debug, Clone)]
pub(crate) struct Move {
    pub(crate) to: NamedAccount,
    pub(crate) to_model: String,
    pub(crate) role: String,
    pub(crate) chain: String,
}

fn key_of(notice: &ProviderNotice) -> String {
    notice.account().account_id.to_ascii_lowercase()
}

/// Whether `notice` is a queued `MovedOff` for this account and ranking.
fn queued_move(notice: &ProviderNotice, key: &str, chain: &str) -> bool {
    matches!(notice, ProviderNotice::MovedOff { chain: c, .. } if c == chain)
        && key_of(notice) == key
}

/// When the account or model a move notice moved off comes back, when known.
fn move_until(notice: &ProviderNotice) -> Option<i64> {
    match notice {
        ProviderNotice::MovedOff { resets_at_ms, .. }
        | ProviderNotice::ModelOut { resets_at_ms, .. } => *resets_at_ms,
        _ => None,
    }
}

impl Tracker {
    /// The last state reported for an account seen for the first time, read from the store
    /// when it could not be read at start ([`Tracker::hydrate`]).
    fn seed(&mut self, key: &str, last: impl FnOnce() -> Option<String>) {
        if self.seeded.insert(key.to_owned()) {
            if let Some(state) = last() {
                self.replay(key, state, None, None);
            }
        }
    }

    /// What one posted notice told the person: its account's issue (or its end), or where a
    /// ranking's work went (`chain`, until `until`).
    fn replay(&mut self, key: &str, state: String, chain: Option<String>, until: Option<i64>) {
        if state == "back" {
            self.announced.remove(key);
            self.last_moved.retain(|(k, _), _| k != key);
            return;
        }
        if state.starts_with("restrictions_skipped:") {
            self.last_restrictions_skipped.insert(key.to_owned(), state);
            return;
        }
        if let Some(issue) = announced_issue(&state) {
            self.announced.insert(key.to_owned(), issue.to_owned());
        }
        if let Some(chain) = chain {
            self.last_moved
                .insert((key.to_owned(), chain), Moved { state, until });
        }
    }

    /// Every notice the Orchestrator posted, oldest first, read at start: an account left
    /// with an issue before a restart is still told "back" when it recovers, and a move
    /// already told for a ranking stays quiet.
    pub(crate) fn hydrate(&mut self, told: impl IntoIterator<Item = ToldNotice>) {
        for t in told {
            let key = t.account_id.to_ascii_lowercase();
            self.seeded.insert(key.clone());
            self.replay(&key, t.state, t.chain, t.resets_at_ms);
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
        // A queued move is only told while its issue lasts.
        self.unposted_notices
            .retain(|n| key_of(n) != key || Tracker::still_true(Some(h), n));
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
                .then(|| ProviderNotice::issue(h, issue))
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

    /// Whether a queued `notice` is still true for its account's health now (`None`: the
    /// account is gone). A `MovedOff` is only while the account is on and has that issue.
    pub(crate) fn still_true(h: Option<&AccountHealth>, notice: &ProviderNotice) -> bool {
        match notice {
            ProviderNotice::MovedOff { issue, .. } => {
                h.is_some_and(|h| h.enabled && h.issue == Some(issue.issue()))
            }
            _ => true,
        }
    }

    /// Tamma moved work off `from`, whose `issue` stops work: the issue, told with where that
    /// work really went (`mv`). The issue's own notice could not name it (each ranking has its
    /// own order), so this is news even after the issue was told, and a move of that ranking's
    /// work anywhere else is news again.
    pub(crate) fn moved_off(
        &mut self,
        from: &AccountHealth,
        issue: WorkStop,
        mv: Move,
        last: impl FnOnce() -> Option<String>,
        now: i64,
    ) -> Option<ProviderNotice> {
        let key = from.account.account_id.to_ascii_lowercase();
        self.seed(&key, last);
        let chain = mv.chain.clone();
        let notice = ProviderNotice::MovedOff {
            account: from.account.clone(),
            issue,
            code: from.code.clone(),
            resets_at_ms: from.resets_at_ms,
            to: mv.to,
            model: mv.to_model,
            role: mv.role,
            chain: mv.chain,
        };
        if self.quiet_move(&key, &chain, &notice, now) {
            // The chat already says this: an older queued move would overwrite it.
            self.unposted_notices
                .retain(|n| !queued_move(n, &key, &chain));
            return None;
        }
        Some(notice)
    }

    /// Whether the move `notice` (of the work `chain` ranks, off `key`) is not news.
    ///
    /// While the chat's last move for that ranking stands, the same move in the same window
    /// (its reset time) is not news, and a move anywhere else, or in a new window, is (A → B → A
    /// tells the return; a block that outlives its reset time keeps that reset time, so it is
    /// told once). A new reset time is a new window once the told one has passed; before that
    /// it only drifted between reads (or the block outlived it), and is news only past
    /// [`DEBOUNCE_MS`] after the last post. Once its moves ended (the ranking ran its first choice, or the account was
    /// back), the same move posted within [`DEBOUNCE_MS`] is not news again: a ranking whose
    /// work keeps leaving and coming back (long and short tasks taking turns) says it once.
    fn quiet_move(&mut self, key: &str, chain: &str, notice: &ProviderNotice, now: i64) -> bool {
        let state = notice.state();
        if let Some(m) = self.last_moved.get(&(key.to_owned(), chain.to_owned())) {
            if m.state != state {
                return false;
            }
            if m.until == move_until(notice) {
                return true;
            }
            // The window it moved off has reset: this is a new one.
            if m.until.is_some_and(|until| until <= now) {
                return false;
            }
            let drifted = !self.fresh(key, &state, now);
            if drifted {
                self.remember_move(key.to_owned(), chain, notice);
            }
            return drifted;
        }
        let recent = !self.fresh(key, &state, now);
        if recent {
            // The chat still says it, from a moment ago.
            self.remember_move(key.to_owned(), chain, notice);
        }
        recent
    }

    /// `from`'s `from_model` ran out until `resets_at` (when known) but the account still
    /// runs (an account that is out is told by [`Tracker::moved_off`]), so Tamma moved the
    /// work (`mv`). Not news while it is where that ranking's work last went.
    pub(crate) fn model_out(
        &mut self,
        from: &AccountHealth,
        from_model: String,
        resets_at: Option<i64>,
        mv: Move,
        last: impl FnOnce() -> Option<String>,
        now: i64,
    ) -> Option<ProviderNotice> {
        let key = from.account.account_id.to_ascii_lowercase();
        self.seed(&key, last);
        let chain = mv.chain.clone();
        let notice = ProviderNotice::ModelOut {
            account: from.account.clone(),
            from_model,
            resets_at_ms: resets_at,
            to: mv.to,
            to_model: mv.to_model,
            role: mv.role,
            chain: mv.chain,
        };
        (!self.quiet_move(&key, &chain, &notice, now)).then_some(notice)
    }

    /// Tamma moved work (`mv`) off `from` running `from_model` (whose health is given), an
    /// account whose issue, if any, does not stop work ([`Tracker::moved_off`] tells the
    /// others). Only a move the person would not otherwise hear about: ahead of a limit or
    /// after errors. Not news while it is where that ranking's work last went.
    pub(crate) fn switched(
        &mut self,
        from: &AccountHealth,
        from_model: String,
        mv: Move,
        reason: &str,
        now: i64,
    ) -> Option<ProviderNotice> {
        // An account that only hides Tamma's tools still takes work: its notice never said
        // where work went, so a move away from it is told.
        if !matches!(reason, "preemptive" | "error") || !from.enabled {
            return None;
        }
        let key = from.account.account_id.to_ascii_lowercase();
        let chain = mv.chain.clone();
        let notice = ProviderNotice::Switched {
            from: from.account.clone(),
            from_model,
            to: mv.to,
            to_model: mv.to_model,
            reason: reason.to_owned(),
            role: mv.role,
            chain: mv.chain,
        };
        (!self.quiet_move(&key, &chain, &notice, now)).then_some(notice)
    }

    /// Work ranked by `chain` runs on its first choice: the moves told for that ranking are
    /// over, so the next one is news, and a queued one is no longer true.
    pub(crate) fn first_choice(&mut self, chain: &str) {
        self.last_moved.retain(|(_, c), _| c != chain);
        self.unposted_notices.retain(|n| n.chain() != Some(chain));
    }

    /// Whether a move told for `chain` stands ([`Tracker::first_choice`] would end it).
    pub(crate) fn has_moves(&self, chain: &str) -> bool {
        self.last_moved.keys().any(|(_, c)| c == chain)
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
            ProviderNotice::Issue { issue, .. } => {
                self.unposted.remove(&key);
                self.announced
                    .insert(key.clone(), issue.as_str().to_owned());
                self.posted.insert((key, state), now);
            }
            ProviderNotice::MovedOff { issue, chain, .. } => {
                self.unposted.remove(&key);
                self.unposted_notices
                    .retain(|n| !queued_move(n, &key, chain));
                self.announced
                    .insert(key.clone(), issue.as_str().to_owned());
                self.posted.insert((key.clone(), state), now);
                self.remember_move(key, chain, notice);
            }
            ProviderNotice::Back { .. } | ProviderNotice::ToolsVisible { .. } => {
                self.unposted.remove(&key);
                self.announced.remove(&key);
                // The next issue's moves are news again, wherever they go.
                self.last_moved.retain(|(k, _), _| *k != key);
                self.posted.insert((key, state), now);
            }
            ProviderNotice::Switched { chain, .. } | ProviderNotice::ModelOut { chain, .. } => {
                self.posted.insert((key.clone(), state), now);
                self.remember_move(key, chain, notice);
            }
            ProviderNotice::RestrictionsSkipped { .. } => {
                self.unposted_notices
                    .retain(|n| !(key_of(n) == key && n.state() == state));
                self.last_restrictions_skipped.insert(key, state);
            }
        }
    }

    /// Where the work `chain` ranks went off `key`, as the chat now says (`notice`).
    fn remember_move(&mut self, key: String, chain: &str, notice: &ProviderNotice) {
        let moved = Moved {
            state: notice.state(),
            until: move_until(notice),
        };
        self.last_moved.insert((key, chain.to_owned()), moved);
    }

    /// `notice` could not be posted: an issue, moved-off or model-skipped notice is kept and
    /// retried once the person has a chat; nothing is recorded as told.
    pub(crate) fn not_posted(&mut self, notice: &ProviderNotice) {
        match notice {
            ProviderNotice::Issue { .. } => {
                self.unposted.insert(key_of(notice));
            }
            ProviderNotice::MovedOff { chain, .. } => {
                // Only where that ranking's work went last is still true.
                let key = key_of(notice);
                self.unposted_notices
                    .retain(|n| !queued_move(n, &key, chain));
                if self.unposted_notices.len() < 64 {
                    self.unposted_notices.push(notice.clone());
                }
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
        post_retries(&mut tracker, &hub, &wf, retry_notices);
        for s in batch {
            if let Some(notice) = decide(&mut tracker, &hub, &wf, s) {
                post(&mut tracker, &hub, &wf, &notice);
            }
        }
    }
}

/// Posts the notices that waited for a chat, dropping a move queued before the first chat
/// that is no longer true (its account recovered, was turned off or removed).
fn post_retries(
    tracker: &mut Tracker,
    hub: &ProviderHub,
    wf: &Workflows,
    notices: Vec<ProviderNotice>,
) {
    for notice in notices {
        let h = hub.account_health(&notice.account().account_id);
        if Tracker::still_true(h.as_ref(), &notice) {
            post(tracker, hub, wf, &notice);
        }
    }
}

/// Posts `notice` and records it only once it is in the chat, at the hub's time (the one
/// reset times are on).
fn post(tracker: &mut Tracker, hub: &ProviderHub, wf: &Workflows, notice: &ProviderNotice) {
    let now = hub.now_ms();
    match wf.post_provider_notice(notice) {
        Ok(Some(_)) => tracker.record_posted(notice, now),
        // The chat already says this (the store's own dedupe of issues): the person knows.
        Ok(None)
            if notice.chain().is_none()
                && wf
                    .provider_notice_last(&notice.account().account_id)
                    .ok()
                    .flatten()
                    == Some(notice.state()) =>
        {
            tracker.record_posted(notice, now);
        }
        // Nobody has chatted yet: say it once they have.
        Ok(None) => tracker.not_posted(notice),
        Err(e) => {
            tracing::warn!(error = %e, "could not post a provider notice to the chat");
            tracker.not_posted(notice);
        }
    }
}

/// Work ranked by `chain` runs on its first choice: its told moves end, kept by `keep` for a
/// restart first. If that fails, the tracker still holds them as the store does, and the
/// next first choice (every turn that runs on it) tries again.
fn end_moves<E: std::fmt::Display>(
    tracker: &mut Tracker,
    chain: &str,
    keep: impl FnOnce(&str) -> Result<(), E>,
) {
    if tracker.has_moves(chain) {
        if let Err(e) = keep(chain) {
            tracing::warn!(error = %e, "could not keep that a ranking's moves ended");
            return;
        }
    }
    tracker.first_choice(chain);
}

fn decide(
    tracker: &mut Tracker,
    hub: &ProviderHub,
    wf: &Workflows,
    signal: Signal,
) -> Option<ProviderNotice> {
    let last = |id: &str| wf.provider_notice_last(id).ok().flatten();
    // The hub's time: reset times in its events and health are on its clock.
    let now = hub.now_ms();
    match signal {
        Signal::Wake => None,
        Signal::Account { id, switched_back } => {
            let h = hub.account_health(&id)?;
            tracker.observe(&h, switched_back, || last(&id), now)
        }
        Signal::FirstChoice { chain } => {
            end_moves(tracker, &chain, |c| wf.provider_moves_ended(c));
            None
        }
        Signal::Switched {
            from,
            from_model,
            to,
            to_model,
            role,
            chain,
            reason,
        } => {
            let from = hub.account_health(&from)?;
            let mv = Move {
                to: hub.account_health(&to)?.account,
                to_model,
                role,
                chain,
            };
            let last_from = || last(&from.account.account_id);
            if let Some(issue) = from.issue.and_then(WorkStop::of).filter(|_| from.enabled) {
                // Its issue is the news, with the account and model that really took the work.
                return tracker.moved_off(&from, issue, mv, last_from, now);
            }
            // An issue that does not stop work (hidden tools) is told first.
            tracker
                .observe(&from, false, last_from, now)
                .or_else(|| tracker.switched(&from, from_model, mv, &reason, now))
        }
        Signal::FellBack {
            from,
            from_model,
            to,
            to_model,
            role,
            chain,
            resets_at,
            out_of_usage,
        } => {
            let from = hub.account_health(&from)?;
            let mv = Move {
                to: hub.account_health(&to)?.account,
                to_model,
                role,
                chain,
            };
            let last_from = || last(&from.account.account_id);
            if let Some(issue) = from.issue.and_then(WorkStop::of).filter(|_| from.enabled) {
                return tracker.moved_off(&from, issue, mv, last_from, now);
            }
            if out_of_usage {
                // Only that model ran out: the account itself still runs.
                return tracker.model_out(&from, from_model, resets_at, mv, last_from, now);
            }
            tracker.switched(&from, from_model, mv, "preemptive", now)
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
            code: None,
            // As the hub gives it: only an account that is out has a reset time.
            resets_at_ms: (issue == Some(HealthIssue::Out)).then_some(1_000),
            other_ready: issue.is_some(),
        }
    }

    fn none() -> Option<String> {
        None
    }

    /// `role` work, ranked by the role's own ranking, moved to `to` running `model`.
    fn mv(to: &str, model: &str, role: &str) -> Move {
        Move {
            to: named(to),
            to_model: model.into(),
            role: role.into(),
            chain: format!("{role}-ranking"),
        }
    }

    /// A notice told before a restart, as the store gives it back.
    fn told_row(id: &str, state: &str, chain: Option<&str>, resets: Option<i64>) -> ToldNotice {
        ToldNotice {
            account_id: id.into(),
            state: state.into(),
            chain: chain.map(str::to_owned),
            resets_at_ms: resets,
        }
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
        let mv = Move {
            to,
            to_model: String::new(),
            role: "developer".into(),
            chain: "developer-ranking".into(),
        };
        let n = t.switched(from, String::new(), mv, reason, now)?;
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
        assert!(matches!(n, ProviderNotice::Issue { .. }));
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
            told_row("Gemini", "unreachable", None, None),
            told_row("kimi-code", "out", None, Some(5)),
            told_row("kimi-code", "back", None, None),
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
    fn an_issue_is_told_once_and_its_end_once() {
        let mut t = Tracker::default();
        let out = health("kimi-code", Some(HealthIssue::Out));
        let Some(ProviderNotice::Issue { other_ready, .. }) = tell(&mut t, &out, false, none, 0)
        else {
            panic!("out is news");
        };
        assert!(other_ready);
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
            assert!(matches!(n, Some(ProviderNotice::Issue { issue: told, .. }) if told == issue));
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
        // An issue told with where its work moved is still that issue after a restart, and
        // the same move stays quiet; a move of that ranking's work elsewhere is news.
        let mut t2 = Tracker::default();
        t2.hydrate([told_row(
            "kimi-code",
            "sign_in:moved:reviewer:claude:sonnet",
            Some("reviewer-ranking"),
            None,
        )]);
        let signed_out = health("kimi-code", Some(HealthIssue::SignIn));
        assert_eq!(tell(&mut t2, &signed_out, false, none, 0), None);
        assert_eq!(t2.to_recheck(), vec!["kimi-code".to_owned()]);
        let reviewer_to = |t: &mut Tracker, to: &str| {
            t.moved_off(
                &signed_out,
                WorkStop::SignIn,
                mv(to, "sonnet", "reviewer"),
                none,
                0,
            )
        };
        assert_eq!(reviewer_to(&mut t2, "claude"), None);
        assert!(reviewer_to(&mut t2, "claude-2").is_some());
        // A moved state stored without its ranking still restores the issue, and no move.
        let mut t3 = Tracker::default();
        t3.hydrate([told_row("kimi-code", "sign_in:moved:claude", None, None)]);
        assert_eq!(tell(&mut t3, &signed_out, false, none, 0), None);
        assert!(t3.last_moved.is_empty());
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
            other_ready: false,
            resets_at_ms: None,
            ..health("opencode-work", Some(HealthIssue::ToolsHidden))
        };
        let Some(ProviderNotice::Issue { issue, .. }) = tell(&mut t, &hidden, false, none, 0)
        else {
            panic!("hidden tools are news");
        };
        assert_eq!(issue, HealthIssue::ToolsHidden);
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
        t.hydrate([told_row("opencode-work", "tools_hidden", None, None)]);
        assert_eq!(tell(&mut t, &hidden, false, none, 0), None);
        assert!(matches!(
            tell(&mut t, &health("opencode-work", None), false, none, 1),
            Some(ProviderNotice::ToolsVisible { .. })
        ));
    }

    #[test]
    fn a_move_away_from_an_account_that_only_hides_tamma_tools_is_still_told() {
        let mut t = Tracker::default();
        let hidden = AccountHealth {
            other_ready: false,
            resets_at_ms: None,
            ..health("opencode-work", Some(HealthIssue::ToolsHidden))
        };
        assert!(matches!(
            t.switched(&hidden, String::new(), mv("claude-msd", "", "developer"), "error", 0),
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
    }

    #[test]
    fn a_nearly_used_up_account_is_told_once_per_ranking_and_not_again_later() {
        let mut t = Tracker::default();
        let kimi = health("kimi-code", None);
        let pass_over = |t: &mut Tracker, role: &str, now: i64| {
            let n = t.switched(
                &kimi,
                String::new(),
                mv("claude", "", role),
                "preemptive",
                now,
            )?;
            t.record_posted(&n, now);
            Some(n)
        };
        let reviewer = pass_over(&mut t, "reviewer", 0).expect("news");
        assert!(reviewer
            .text()
            .contains("so I moved reviewer steps to claude."));
        let developer = pass_over(&mut t, "developer", 1).expect("news");
        assert!(developer
            .text()
            .contains("so I moved developer steps to claude."));
        // Every later turn passes over it again, past the 30-minute mark too: quiet.
        for now in [2, DEBOUNCE_MS + 2, 2 * DEBOUNCE_MS + 2] {
            assert_eq!(pass_over(&mut t, "reviewer", now), None);
            assert_eq!(pass_over(&mut t, "developer", now), None);
        }
    }

    #[test]
    fn one_model_running_out_is_told_with_both_models_once_per_destination() {
        let mut t = Tracker::default();
        let claude = health("claude", None);
        let out_to = |t: &mut Tracker, to: &str, to_model: &str| {
            let n = t.model_out(
                &claude,
                "sonnet".into(),
                None,
                mv(to, to_model, "reviewer"),
                none,
                0,
            )?;
            t.record_posted(&n, 0);
            Some(n)
        };
        let n = out_to(&mut t, "claude", "opus").expect("news");
        assert_eq!(
            n.text(),
            "claude's sonnet model is out of usage, so I moved reviewer steps to its opus model."
        );
        assert_eq!(out_to(&mut t, "claude", "opus"), None);
        let n = out_to(&mut t, "claude-2", "sonnet").expect("another account is news");
        assert!(n
            .text()
            .ends_with("so I moved reviewer steps to claude-2 (sonnet)."));
        assert!(out_to(&mut t, "claude", "opus").is_some());
    }

    #[test]
    fn a_move_back_to_the_first_account_is_told() {
        let mut t = Tracker::default();
        let kimi = health("kimi-code", None);
        assert!(switch(&mut t, &kimi, named("claude"), "preemptive", 0).is_some());
        assert!(switch(&mut t, &kimi, named("claude-2"), "preemptive", 1).is_some());
        // Back to `claude` well within the debounce: the chat says `claude-2`, so it is news.
        let n = switch(&mut t, &kimi, named("claude"), "preemptive", 2).expect("news");
        assert!(n.text().ends_with("so I moved developer steps to claude."));
        assert_eq!(
            switch(&mut t, &kimi, named("claude"), "preemptive", 3),
            None
        );
    }

    /// Plans a move of `role` work off `from` and, as when the post succeeds, records it.
    fn move_off(
        t: &mut Tracker,
        from: &AccountHealth,
        to: &str,
        model: &str,
        role: &str,
        now: i64,
    ) -> Option<ProviderNotice> {
        let issue = from.issue.and_then(WorkStop::of).unwrap();
        let n = t.moved_off(from, issue, mv(to, model, role), none, now)?;
        t.record_posted(&n, now);
        Some(n)
    }

    #[test]
    fn a_move_off_an_account_with_an_issue_is_told_once_per_ranking_and_destination() {
        let mut t = Tracker::default();
        let out = health("kimi-code", Some(HealthIssue::Out));
        // The issue was already told, without an account: where its work went is news.
        tell(&mut t, &out, false, none, 0).expect("issue");
        let n = move_off(&mut t, &out, "claude", "sonnet", "reviewer", 0).expect("news");
        assert_eq!(n.state(), "out:moved:reviewer:claude:sonnet");
        assert_eq!(
            move_off(&mut t, &out, "claude", "sonnet", "reviewer", 0),
            None
        );
        // Another ranking (here another role's): where its work went is news too, and
        // repeating turns of both stay quiet.
        assert!(move_off(&mut t, &out, "claude-3", "opus", "developer", 0).is_some());
        assert_eq!(
            move_off(&mut t, &out, "claude", "sonnet", "reviewer", 0),
            None
        );
        assert_eq!(
            move_off(&mut t, &out, "claude-3", "opus", "developer", 0),
            None
        );
        // A → B → A: the return is told.
        assert!(move_off(&mut t, &out, "claude", "opus", "reviewer", 0).is_some());
        assert!(move_off(&mut t, &out, "claude", "sonnet", "reviewer", 0).is_some());
        // Still the same issue: no second issue notice, and its end is told.
        assert_eq!(tell(&mut t, &out, false, none, 4), None);
        assert!(matches!(
            tell(&mut t, &health("kimi-code", None), false, none, 5),
            Some(ProviderNotice::Back { .. })
        ));
        // Out again later: the same move is news for the new issue.
        tell(&mut t, &out, false, none, DEBOUNCE_MS + 10).expect("issue again");
        assert!(move_off(
            &mut t,
            &out,
            "claude",
            "sonnet",
            "reviewer",
            DEBOUNCE_MS + 10
        )
        .is_some());
    }

    #[test]
    fn an_unposted_move_waits_for_the_chat_and_keeps_only_the_latest() {
        let mut t = Tracker::default();
        let out = health("kimi-code", Some(HealthIssue::SignIn));
        let plan = |t: &mut Tracker, to: &str, role: &str| {
            t.moved_off(&out, WorkStop::SignIn, mv(to, "sonnet", role), none, 0)
                .unwrap()
        };
        let first = plan(&mut t, "claude", "reviewer");
        t.not_posted(&first);
        let other_role = plan(&mut t, "claude", "developer");
        t.not_posted(&other_role);
        let latest = plan(&mut t, "claude-2", "reviewer");
        t.not_posted(&latest);
        assert_eq!(
            t.take_unposted_notices(),
            vec![other_role.clone(), latest.clone()]
        );
        t.not_posted(&latest);
        t.record_posted(&latest, 2);
        assert!(t.take_unposted_notices().is_empty());
        assert_eq!(
            t.announced.get("kimi-code").map(String::as_str),
            Some("sign_in")
        );
    }

    #[test]
    fn a_queued_move_is_dropped_once_it_is_no_longer_true() {
        let signed_out = health("kimi-code", Some(HealthIssue::SignIn));
        let queue = |t: &mut Tracker| {
            let n = t
                .moved_off(
                    &signed_out,
                    WorkStop::SignIn,
                    mv("claude", "sonnet", "reviewer"),
                    none,
                    0,
                )
                .unwrap();
            t.not_posted(&n);
            n
        };
        // It signs in again before anyone chatted: no "needs sign-in … meanwhile", and no
        // "back" from an issue nobody heard of.
        let mut t = Tracker::default();
        let n = queue(&mut t);
        let back = health("kimi-code", None);
        assert!(Tracker::still_true(Some(&signed_out), &n));
        assert!(!Tracker::still_true(Some(&back), &n));
        assert_eq!(t.observe(&back, false, none, 1), None);
        assert!(t.take_unposted_notices().is_empty());
        // Turned off, removed, or now with another issue: dropped too.
        let mut off = signed_out.clone();
        off.enabled = false;
        let out = health("kimi-code", Some(HealthIssue::Out));
        assert!(!Tracker::still_true(Some(&off), &n));
        assert!(!Tracker::still_true(Some(&out), &n));
        assert!(!Tracker::still_true(None, &n));
        for now_health in [off, out] {
            let mut t = Tracker::default();
            queue(&mut t);
            let _ = t.observe(&now_health, false, none, 1);
            assert!(t.take_unposted_notices().is_empty());
        }
        // Another account's health leaves it queued.
        let mut t = Tracker::default();
        let n = queue(&mut t);
        let _ = t.observe(&health("codex", None), false, none, 1);
        assert_eq!(t.take_unposted_notices(), vec![n]);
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
                json!({"from": "a", "to": "b", "fromModel": "opus", "model": "sonnet",
                    "role": "reviewer", "chainId": "shop-reviewers", "kind": "preemptive"})
            )),
            vec![
                Signal::Switched {
                    from: "a".into(),
                    from_model: "opus".into(),
                    to: "b".into(),
                    to_model: "sonnet".into(),
                    role: "reviewer".into(),
                    chain: "shop-reviewers".into(),
                    reason: "preemptive".into()
                },
                Signal::Account {
                    id: "b".into(),
                    switched_back: false
                }
            ]
        );
        // Work left a used-up (or nearly used-up) account: the hub sends no switch for it.
        for (from_reason, out_of_usage) in [("out_of_usage", true), ("nearly_used_up", false)] {
            assert_eq!(
                signals(&e(
                    ev::QUOTA_FELL_BACK,
                    json!({"fromAccountId": "a", "fromModel": "sonnet", "toAccountId": "b",
                        "toModel": "opus", "fromReason": from_reason, "role": "developer",
                        "mode": "automatic", "chainId": "coding", "resetsAt": 7})
                )),
                vec![Signal::FellBack {
                    from: "a".into(),
                    from_model: "sonnet".into(),
                    to: "b".into(),
                    to_model: "opus".into(),
                    role: "developer".into(),
                    chain: "coding".into(),
                    resets_at: Some(7),
                    out_of_usage,
                }]
            );
        }
        // An offered switch the person took: they chose it, nothing to tell.
        assert!(signals(&e(
            ev::QUOTA_FELL_BACK,
            json!({"fromAccountId": "a", "toAccountId": "b", "toModel": "opus",
                "fromReason": "out_of_usage", "role": "developer", "mode": "accepted"})
        ))
        .is_empty());
        // A move names its role and ranking, or it is no move to tell.
        assert!(signals(&e(
            ev::QUOTA_FELL_BACK,
            json!({"fromAccountId": "a", "toAccountId": "b", "fromReason": "out_of_usage",
                "chainId": "coding"})
        ))
        .is_empty());
        assert!(signals(&e(
            ev::QUOTA_FELL_BACK,
            json!({"fromAccountId": "a", "toAccountId": "b", "fromReason": "out_of_usage",
                "role": "developer"})
        ))
        .is_empty());
        assert!(signals(&e(
            ev::FAILOVER_SWITCHED,
            json!({"from": "a", "to": "b", "role": "reviewer", "kind": "error"})
        ))
        .is_empty());
        // The person picked the account: nothing to tell.
        assert!(signals(&e(
            ev::FAILOVER_SWITCHED,
            json!({"from": "a", "to": "b", "role": "reviewer", "chainId": "shop-reviewers",
                "kind": "manual"})
        ))
        .is_empty());
        // New work on a ranking's first choice ends that ranking's moves; further down, not.
        assert_eq!(
            signals(&e(
                ev::ROUTING_SELECTED,
                json!({"instanceId": "a", "position": 0, "chainId": "coding"})
            )),
            vec![Signal::FirstChoice {
                chain: "coding".into()
            }]
        );
        assert!(signals(&e(
            ev::ROUTING_SELECTED,
            json!({"instanceId": "b", "position": 1, "chainId": "coding"})
        ))
        .is_empty());
        assert!(signals(&e(
            ev::ROUTING_SELECTED,
            json!({"instanceId": "a", "resumed": true, "chainId": "coding"})
        ))
        .is_empty());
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
        // Back on the ranking's first choice: that ranking's moves are over.
        assert_eq!(
            signals(&e(
                ev::SWITCHBACK_COMPLETED,
                json!({"from": "b", "to": "a", "position": 0, "chainId": "coding"})
            )),
            vec![
                Signal::Account {
                    id: "a".into(),
                    switched_back: true
                },
                Signal::FirstChoice {
                    chain: "coding".into()
                }
            ]
        );
        assert_eq!(
            signals(&e(
                ev::SWITCHBACK_COMPLETED,
                json!({"from": "c", "to": "b", "position": 1, "chainId": "coding"})
            )),
            vec![Signal::Account {
                id: "b".into(),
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
            ProviderNotice::Issue {
                issue: HealthIssue::SignIn,
                ..
            }
        ));
        t.record_posted(&retry_issue, 3_000);
        assert!(t.announced.get("codex").map(String::as_str) == Some("sign_in"));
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
        assert_eq!(retry_notices.len(), 1);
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

    /// Generic, unlike a closure: it builds a `RegisterSpec`, `ChainSetSpec`, `TurnSpec`,
    /// `RouteSpec` and `AcceptSwitchSpec`.
    fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
        serde_json::from_value(v).unwrap()
    }

    const HOUR: i64 = 3_600_000;

    /// The recorded benchmark run's accounts (`claude-3`, `kimi-code`, `claude`) in a real
    /// hub: the chat and coding rankings start with `claude-3` on Opus. `events` are what the
    /// hub sent for the turn a test recorded.
    struct Recorded {
        _dir: tempfile::TempDir,
        hub: Arc<ProviderHub>,
        wf: Workflows,
        factory: Arc<tamma_providers::drivers::ScriptedFactory>,
        clock: Arc<tamma_providers::clock::ManualClock>,
        seen: Arc<Mutex<Vec<ProviderEvent>>>,
        /// What the workflows store recorded: (event type, payload).
        recorded: Arc<Mutex<Vec<(String, Value)>>>,
        events: Vec<ProviderEvent>,
    }

    impl Recorded {
        fn new() -> Recorded {
            let dir = tempfile::tempdir().unwrap();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let sink: tamma_providers::EventSink = {
                let seen = seen.clone();
                Arc::new(move |e| seen.lock().unwrap().push(e))
            };
            let factory = tamma_providers::drivers::ScriptedFactory::new();
            let clock = Arc::new(tamma_providers::clock::ManualClock::new(1_800_000_000_000));
            let hub = Arc::new(
                ProviderHub::open(
                    tamma_providers::HubConfig {
                        providers_dir: dir.path().join("providers"),
                        factory: factory.clone(),
                        clock: clock.clone(),
                        ambient: tamma_providers::AmbientEnv::Fixed(vec![(
                            "PATH".into(),
                            "/usr/bin:/bin".into(),
                        )]),
                        default_mcp_servers: Vec::new(),
                        secrets: None,
                        env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                        sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
                    },
                    sink,
                    tamma_core::agent_pids::AgentPidRegistry::new(),
                )
                .unwrap(),
            );
            for id in ["claude-3", "kimi-code", "claude"] {
                hub.register(spec(json!({
                    "instance_id": id, "driver": "claude", "account": id,
                    "account_home": "isolated", "display_name": id, "models": ["opus", "sonnet"],
                })))
                .unwrap();
            }
            let recorded = Arc::new(Mutex::new(Vec::new()));
            let wf = Workflows::open(
                tamma_workflows::WorkflowsConfig::new(
                    dir.path().join("workflows"),
                    tamma_core::agent_pids::AgentPidRegistry::new(),
                ),
                {
                    let recorded = recorded.clone();
                    Arc::new(move |e: &tamma_workflows::events::WorkflowEvent| {
                        recorded
                            .lock()
                            .unwrap()
                            .push((e.event_type.clone(), e.payload.clone()));
                        Ok(())
                    })
                },
            )
            .unwrap();
            let r = Recorded {
                _dir: dir,
                hub,
                wf,
                factory,
                clock,
                seen,
                recorded,
                events: Vec::new(),
            };
            let first = json!({"instance_id": "claude-3", "model": "opus"});
            for (id, role) in [("chat", "orchestrator"), ("coding", "coder")] {
                r.rank(
                    id,
                    role,
                    None,
                    &json!([
                        first,
                        {"instance_id": "kimi-code", "model": ""},
                        {"instance_id": "claude", "model": "sonnet"},
                    ]),
                );
            }
            r
        }

        /// Ranks `role` work (in `project`, when given) as `entries`, as ranking `id`.
        fn rank(&self, id: &str, role: &str, project: Option<&str>, entries: &Value) {
            self.hub
                .set_chain(spec(json!({"chain": {
                    "id": id, "scope": {"role": role, "project": project}, "entries": entries,
                }})))
                .unwrap();
        }

        /// What the hub sent since the last look.
        fn take_events(&self) -> Vec<ProviderEvent> {
            std::mem::take(&mut *self.seen.lock().unwrap())
        }

        /// Runs `turn`: its result, and what the hub sent for it.
        fn turn(&self, turn: Value) -> (Value, Vec<ProviderEvent>) {
            self.take_events();
            let ran = self.hub.run_turn(spec(turn)).unwrap();
            (ran, self.take_events())
        }

        /// A reviewer turn of workflow `wf`.
        fn review(&self, wf: &str) -> (Value, Vec<ProviderEvent>) {
            self.turn(json!({"workflow_id": wf, "role": "reviewer", "input": "review"}))
        }

        fn now(&self) -> i64 {
            tamma_providers::clock::Clock::now_ms(&*self.clock)
        }

        /// The payloads of the workflows store's `ty` events so far.
        fn recorded(&self, ty: &str) -> Vec<Value> {
            self.recorded
                .lock()
                .unwrap()
                .iter()
                .filter(|(t, _)| t == ty)
                .map(|(_, p)| p.clone())
                .collect()
        }
    }

    /// The recorded reviewer ranking: `kimi-code` first, then `claude` and `claude-3` on
    /// Sonnet, then `claude-3` on Opus.
    fn recorded_ranking() -> Value {
        json!([
            {"instance_id": "kimi-code", "model": ""},
            {"instance_id": "claude", "model": "sonnet"},
            {"instance_id": "claude-3", "model": "sonnet"},
            {"instance_id": "claude-3", "model": "opus"},
        ])
    }

    /// The recorded run: the reviewer turn fails on `kimi-code` with `fail` and runs on
    /// `claude`.
    fn recorded(fail: tamma_providers::driver::ProviderError) -> Recorded {
        rig(&recorded_ranking(), "kimi-code", fail)
    }

    /// One reviewer turn, ranked by `reviewer` (ranking `desktop-reviewer`), that fails on
    /// `fail_on` with `fail` and runs on `claude`.
    fn rig(
        reviewer: &Value,
        fail_on: &str,
        fail: tamma_providers::driver::ProviderError,
    ) -> Recorded {
        let mut r = Recorded::new();
        r.rank("desktop-reviewer", "reviewer", None, reviewer);
        r.factory.account(fail_on).fail_next_turn(fail);
        let (ran, events) = r.review("wf");
        assert_eq!(ran["selected"]["instance_id"], "claude");
        r.events = events;
        r
    }

    /// `id`'s usage read with only its `model` window `pct` used.
    fn reads(r: &Recorded, id: &str, model: &str, pct: f64) {
        use tamma_providers::usage::{Provenance, UsageSnapshot, UsageWindow, WindowKind};
        let mut s = UsageSnapshot::new(r.now());
        s.windows = vec![UsageWindow {
            id: format!("weekly-{model}"),
            kind: WindowKind::Weekly,
            label: "Weekly".into(),
            used_percent: pct,
            resets_at_ms: Some(r.now() + 72 * HOUR),
            window_duration_mins: Some(7 * 24 * 60),
            model_scope: Some(model.into()),
            group: None,
            provenance: Provenance::UpstreamProbe,
        }];
        r.factory.account(id).set_probe(Ok(s));
        r.hub.probe(id).unwrap();
    }

    /// `model`'s weekly usage ran out, until `resets`.
    fn model_out_until(model: &str, resets: i64) -> tamma_providers::driver::ProviderError {
        let mut out = tamma_providers::driver::ProviderError::quota(
            "weekly",
            tamma_providers::usage::WindowKind::Weekly,
            Some(resets),
        );
        out.model = Some(model.into());
        out
    }

    fn signed_out() -> Recorded {
        use tamma_providers::driver::{ErrorKind, ProviderError};
        recorded(ProviderError::new(ErrorKind::AuthExpired, "not signed in"))
    }

    /// Every notice the recorded turn's events lead to, in order, through one tracker.
    fn told(r: &Recorded) -> Vec<ProviderNotice> {
        told_with(&mut Tracker::default(), r, &r.events)
    }

    /// Every notice `events` lead to through `t`, in order, each told (as a posted one is).
    fn told_with(t: &mut Tracker, r: &Recorded, events: &[ProviderEvent]) -> Vec<ProviderNotice> {
        let mut out = Vec::new();
        for e in events {
            for s in signals(e) {
                if let Some(n) = decide(t, &r.hub, &r.wf, s) {
                    t.record_posted(&n, r.now());
                    out.push(n);
                }
            }
        }
        out
    }

    /// The hub's one event of type `ty` in `events`.
    fn only<'a>(events: &'a [ProviderEvent], ty: &str) -> &'a Value {
        let found: Vec<&ProviderEvent> = events.iter().filter(|e| e.event_type == ty).collect();
        assert_eq!(found.len(), 1, "one {ty}");
        &found[0].payload
    }

    /// The notices about `kimi-code` end with one move naming `to`, after at most the plain
    /// issue notice (which names no account), and nothing names `claude-3`.
    fn assert_told_where_work_went(notices: &[ProviderNotice], to: &str) {
        for n in notices {
            assert!(!n.text().contains("claude-3"));
            assert!(!n.payload().to_string().contains("claude-3"));
        }
        let kimi: Vec<&ProviderNotice> = notices
            .iter()
            .filter(|n| key_of(n) == "kimi-code")
            .collect();
        let (moved, before) = kimi.split_last().expect("kimi-code is told");
        assert!(matches!(moved, ProviderNotice::MovedOff { .. }));
        assert!(moved.text().contains(to));
        assert!(before.len() <= 1);
        for n in before {
            assert!(matches!(n, ProviderNotice::Issue { .. }));
            assert!(n
                .text()
                .ends_with("I'll use another ready account if work needs one."));
        }
    }

    #[test]
    fn a_move_off_a_signed_out_account_names_the_account_and_model_that_ran() {
        let r = signed_out();
        assert_eq!(
            r.hub.account_health("kimi-code").unwrap().issue,
            Some(HealthIssue::SignIn)
        );
        // The hub's own switch says where the work went, with the model and the role.
        let switched = r
            .events
            .iter()
            .find(|e| e.event_type == tamma_providers::events::FAILOVER_SWITCHED)
            .expect("the hub moved the work");
        assert_eq!(switched.payload["from"], "kimi-code");
        assert_eq!(switched.payload["to"], "claude");
        assert_eq!(switched.payload["model"], "sonnet");
        assert_eq!(switched.payload["role"], "reviewer");
        let notices = told(&r);
        assert_told_where_work_went(&notices, "claude (sonnet) for reviewer steps");
        let moved = notices.last().unwrap();
        assert!(moved.text().contains("needs sign-in"));
        assert_eq!(moved.payload()["toModel"], "sonnet");
    }

    #[test]
    fn the_recorded_switch_names_the_account_and_model_that_ran() {
        let r = signed_out();
        // Event 31734 of the benchmark run, in the hub's current form (with the role, the
        // model it left and the ranking).
        let recorded = ProviderEvent::new(
            tamma_providers::events::FAILOVER_SWITCHED,
            json!({"from": "kimi-code", "kind": "error", "model": "sonnet",
                "provider_instance_id": "claude", "reason": "error", "status": "active",
                "task": "review-diff review (attempt 0)", "to": "claude", "workflowId": "wf",
                "role": "reviewer", "fromModel": "", "chainId": "desktop-reviewer"}),
        );
        let mut t = Tracker::default();
        let notices: Vec<ProviderNotice> = signals(&recorded)
            .into_iter()
            .filter_map(|s| decide(&mut t, &r.hub, &r.wf, s))
            .collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(
            notices[0].text(),
            "claude account kimi-code needs sign-in; I'll use claude (sonnet) for reviewer steps meanwhile."
        );
        assert!(!notices[0].payload().to_string().contains("claude-3"));
    }

    #[test]
    fn running_out_names_the_account_and_model_work_moved_to() {
        let r = recorded(tamma_providers::driver::ProviderError::quota(
            "weekly",
            tamma_providers::usage::WindowKind::Weekly,
            Some(1_800_000_000_000 + 3_600_000),
        ));
        assert_eq!(
            r.hub.account_health("kimi-code").unwrap().issue,
            Some(HealthIssue::Out)
        );
        // The hub sends no switch for a used-up account, only its fallback record.
        let fell_back = r
            .events
            .iter()
            .find(|e| e.event_type == tamma_providers::events::QUOTA_FELL_BACK)
            .expect("the hub recorded the fallback");
        assert_eq!(fell_back.payload["toAccountId"], "claude");
        assert_eq!(fell_back.payload["toModel"], "sonnet");
        assert_eq!(fell_back.payload["role"], "reviewer");
        let notices = told(&r);
        assert_told_where_work_went(&notices, "claude (sonnet) for reviewer steps");
        assert!(notices.last().unwrap().text().contains(" is out until "));
    }

    #[test]
    fn a_sign_in_issue_before_any_move_names_no_other_account() {
        let r = signed_out();
        let mut t = Tracker::default();
        let n = decide(
            &mut t,
            &r.hub,
            &r.wf,
            Signal::Account {
                id: "kimi-code".into(),
                switched_back: false,
            },
        )
        .expect("the issue is news");
        assert_eq!(
            n.text(),
            "claude account kimi-code needs sign-in; I'll use another ready account if work needs one."
        );
        let p = n.payload();
        assert!(!p.to_string().contains("claude-3"));
        assert!(p.get("fallback").is_none());
        assert!(p.get("to").is_none());
        assert_eq!(p["otherReady"], true);
    }

    #[test]
    fn one_model_running_out_names_both_models_from_the_hubs_events() {
        // `claude` is ranked on Sonnet, then on Opus: only its Sonnet runs out.
        let reviewer = json!([
            {"instance_id": "claude", "model": "sonnet"},
            {"instance_id": "claude", "model": "opus"},
            {"instance_id": "claude-3", "model": "sonnet"},
        ]);
        let r = rig(
            &reviewer,
            "claude",
            model_out_until("sonnet", 1_800_000_000_000 + HOUR),
        );
        // The account itself still runs.
        assert_eq!(r.hub.account_health("claude").unwrap().issue, None);
        let fell_back = r
            .events
            .iter()
            .find(|e| e.event_type == tamma_providers::events::QUOTA_FELL_BACK)
            .expect("the hub recorded the fallback");
        assert_eq!(fell_back.payload["fromAccountId"], "claude");
        assert_eq!(fell_back.payload["fromModel"], "sonnet");
        assert_eq!(fell_back.payload["toAccountId"], "claude");
        assert_eq!(fell_back.payload["toModel"], "opus");
        let notices = told(&r);
        assert_eq!(notices.len(), 1);
        assert_eq!(
            notices[0].text(),
            "claude's sonnet model is out of usage, so I moved reviewer steps to its opus model."
        );
    }

    #[test]
    fn a_queued_move_whose_account_recovered_is_not_posted() {
        let r = signed_out();
        let mut t = Tracker::default();
        let queued = |account: &str| ProviderNotice::MovedOff {
            account: named(account),
            issue: WorkStop::SignIn,
            code: None,
            resets_at_ms: None,
            to: named("claude-3"),
            model: "sonnet".into(),
            role: "reviewer".into(),
            chain: "desktop-reviewer".into(),
        };
        // `claude` is signed in: its queued move is no longer true and is dropped. Nobody has
        // chatted yet, so a move that is posted waits again for the chat.
        post_retries(
            &mut t,
            &r.hub,
            &r.wf,
            vec![queued("claude"), queued("kimi-code")],
        );
        assert_eq!(t.take_unposted_notices(), vec![queued("kimi-code")]);
    }

    #[test]
    fn a_move_is_news_again_once_the_window_it_ran_out_in_resets() {
        let mut t = Tracker::default();
        let claude = health("claude", None);
        // Sonnet ran out until `resets`, as of `now`.
        let out = |t: &mut Tracker, resets: i64, now: i64| {
            let n = t.model_out(
                &claude,
                "sonnet".into(),
                Some(resets),
                mv("claude", "opus", "reviewer"),
                none,
                now,
            )?;
            t.record_posted(&n, now);
            Some(n)
        };
        assert!(out(&mut t, 1_000, 0).is_some());
        assert_eq!(out(&mut t, 1_000, 999), None);
        // The hub keeps a block until a read or a trial shows it lifted, past its reset time
        // too: the same window is never told again, however late.
        assert_eq!(out(&mut t, 1_000, 5_000), None);
        // Next window (a new reset time, the told one passed): Sonnet ran out again, and that
        // is news once, however soon.
        assert!(out(&mut t, 2_000, 5_001).is_some());
        assert_eq!(out(&mut t, 2_000, 5_002), None);
        assert_eq!(out(&mut t, 2_000, 9_000), None);
    }

    #[test]
    fn a_reset_time_that_drifts_between_reads_is_told_once() {
        let mut t = Tracker::default();
        let claude = health("claude", None);
        let out = |t: &mut Tracker, resets: i64, now: i64| {
            let n = t.model_out(
                &claude,
                "sonnet".into(),
                Some(resets),
                mv("claude", "opus", "reviewer"),
                none,
                now,
            )?;
            t.record_posted(&n, now);
            Some(n)
        };
        let resets = 5 * HOUR;
        assert!(out(&mut t, resets, 0).is_some());
        // Each read dates the same reset a little differently: still the same window.
        for (drift, now) in [(1_000, 60_000), (-2_000, 120_000), (3_000, 180_000)] {
            assert_eq!(out(&mut t, resets + drift, now), None, "drift {drift}");
        }
        // Before the told reset time, even a reset an hour later is not a new window yet...
        assert_eq!(out(&mut t, resets + HOUR, 240_000), None);
        // ...until the debounce passed.
        assert!(out(&mut t, resets + 2 * HOUR, DEBOUNCE_MS + 1).is_some());
        // Once the told reset time passed, a new one is a new window at once.
        let told = resets + 2 * HOUR;
        assert!(out(&mut t, told + 5 * HOUR, told + 1).is_some());
        assert_eq!(out(&mut t, told + 5 * HOUR - 3_000, told + 60_000), None);
    }

    #[test]
    fn a_ranking_back_on_its_first_choice_makes_its_next_move_news() {
        let mut t = Tracker::default();
        let kimi = health("kimi-code", None);
        let nearly = |t: &mut Tracker, role: &str, now: i64| {
            let n = t.switched(
                &kimi,
                String::new(),
                mv("claude", "", role),
                "preemptive",
                now,
            )?;
            t.record_posted(&n, now);
            Some(n)
        };
        assert!(nearly(&mut t, "reviewer", 0).is_some());
        assert!(nearly(&mut t, "developer", 0).is_some());
        // Nothing told for a ranking that never moved.
        assert!(!t.has_moves("tester-ranking"));
        // Short and long tasks taking turns: the work leaves and comes back, but the same
        // move is told once within the debounce.
        assert!(t.has_moves("reviewer-ranking"));
        t.first_choice("reviewer-ranking");
        assert_eq!(nearly(&mut t, "reviewer", 60_000), None);
        assert_eq!(nearly(&mut t, "reviewer", 120_000), None);
        // Later, it is news again.
        assert!(t.has_moves("reviewer-ranking"));
        t.first_choice("reviewer-ranking");
        assert!(nearly(&mut t, "reviewer", DEBOUNCE_MS + 1).is_some());
        // Another ranking's move is still the one the chat says.
        assert_eq!(nearly(&mut t, "developer", DEBOUNCE_MS + 1), None);
        // A queued move of that ranking is no longer where its work goes.
        let signed_out = health("kimi-code", Some(HealthIssue::SignIn));
        let queued = t
            .moved_off(
                &signed_out,
                WorkStop::SignIn,
                mv("claude", "sonnet", "tester"),
                none,
                0,
            )
            .unwrap();
        t.not_posted(&queued);
        t.first_choice("tester-ranking");
        assert!(t.take_unposted_notices().is_empty());
    }

    #[test]
    fn a_restart_restores_every_rankings_move_in_the_order_told() {
        let mut t = Tracker::default();
        t.hydrate([
            told_row(
                "kimi-code",
                "switched:preemptive:developer::claude:",
                Some("developer-ranking"),
                None,
            ),
            told_row(
                "claude",
                "model_out:sonnet:reviewer:claude:opus",
                Some("reviewer-ranking"),
                Some(1_000),
            ),
            told_row(
                "kimi-code",
                "sign_in:moved:tester:claude:sonnet",
                Some("tester-ranking"),
                None,
            ),
            // Later notices about another account leave these as they were.
            told_row("claude-3", "unreachable", None, None),
        ]);
        let kimi = health("kimi-code", None);
        assert_eq!(
            t.switched(
                &kimi,
                String::new(),
                mv("claude", "", "developer"),
                "preemptive",
                0
            ),
            None
        );
        let claude = health("claude", None);
        let out = |t: &mut Tracker, now: i64| {
            t.model_out(
                &claude,
                "sonnet".into(),
                Some(1_000),
                mv("claude", "opus", "reviewer"),
                none,
                now,
            )
        };
        assert_eq!(out(&mut t, 0), None);
        assert_eq!(out(&mut t, 5_000), None);
        let signed_out = health("kimi-code", Some(HealthIssue::SignIn));
        assert_eq!(
            t.moved_off(
                &signed_out,
                WorkStop::SignIn,
                mv("claude", "sonnet", "tester"),
                none,
                0
            ),
            None
        );
        // The issue told with the move is still known, and its end still told.
        assert!(matches!(
            tell(&mut t, &kimi, false, none, 1),
            Some(ProviderNotice::Back { .. })
        ));
        // A "back" told later ends them: the next move is news.
        let mut t = Tracker::default();
        t.hydrate([
            told_row(
                "kimi-code",
                "sign_in:moved:tester:claude:sonnet",
                Some("tester-ranking"),
                None,
            ),
            told_row("kimi-code", "back", None, None),
        ]);
        assert!(t.to_recheck().is_empty());
        assert!(t
            .moved_off(
                &signed_out,
                WorkStop::SignIn,
                mv("claude", "sonnet", "tester"),
                none,
                0
            )
            .is_some());
    }

    #[test]
    fn two_projects_ranking_a_role_differently_each_get_one_line() {
        let r = Recorded::new();
        r.rank(
            "shop-reviewers",
            "reviewer",
            Some("shop"),
            &json!([
                {"instance_id": "kimi-code", "model": ""},
                {"instance_id": "claude", "model": "sonnet"},
            ]),
        );
        r.rank(
            "blog-reviewers",
            "reviewer",
            Some("blog"),
            &json!([
                {"instance_id": "kimi-code", "model": ""},
                {"instance_id": "claude-3", "model": "opus"},
            ]),
        );
        r.factory.account("kimi-code").fail_next_turn(
            tamma_providers::driver::ProviderError::quota(
                "weekly",
                tamma_providers::usage::WindowKind::Weekly,
                Some(r.now() + 24 * HOUR),
            ),
        );
        let mut t = Tracker::default();
        let mut moves = Vec::new();
        for (wf, project) in [
            ("shop-1", "shop"),
            ("blog-1", "blog"),
            ("shop-2", "shop"),
            ("blog-2", "blog"),
        ] {
            let (_, events) = r.turn(json!({
                "workflow_id": wf, "project_id": project, "role": "reviewer", "input": "review",
            }));
            let fell_back = only(&events, tamma_providers::events::QUOTA_FELL_BACK);
            assert_eq!(fell_back["chainId"], format!("{project}-reviewers"));
            moves.extend(
                told_with(&mut t, &r, &events)
                    .into_iter()
                    .filter(|n| n.chain().is_some()),
            );
        }
        // One line per ranking, never repeated as the projects take turns.
        assert_eq!(moves.len(), 2);
        assert!(moves[0]
            .text()
            .ends_with("I'll use claude (sonnet) for reviewer steps meanwhile."));
        assert!(moves[1]
            .text()
            .ends_with("I'll use claude-3 (opus) for reviewer steps meanwhile."));
    }

    #[test]
    fn a_model_that_ran_out_again_next_window_is_told_again() {
        let r = Recorded::new();
        r.rank(
            "desktop-reviewer",
            "reviewer",
            None,
            &json!([
                {"instance_id": "claude", "model": "sonnet"},
                {"instance_id": "claude", "model": "opus"},
            ]),
        );
        let mut t = Tracker::default();
        let mut week = |wf: &str| {
            let (_, events) = r.review(wf);
            told_with(&mut t, &r, &events)
                .iter()
                .map(ProviderNotice::text)
                .collect::<Vec<_>>()
        };
        let moved =
            "claude's sonnet model is out of usage, so I moved reviewer steps to its opus model.";
        r.factory
            .account("claude")
            .fail_next_turn(model_out_until("sonnet", r.now() + HOUR));
        assert_eq!(week("wf-1"), vec![moved]);
        // The window resets: the next review runs on Sonnet again, with nothing to tell.
        r.clock.advance(2 * HOUR);
        assert!(week("wf-2").is_empty());
        r.factory
            .account("claude")
            .fail_next_turn(model_out_until("sonnet", r.now() + HOUR));
        assert_eq!(week("wf-3"), vec![moved]);
    }

    #[test]
    fn a_nearly_used_up_model_names_both_models_from_the_hubs_events() {
        let r = Recorded::new();
        r.rank(
            "desktop-reviewer",
            "reviewer",
            None,
            &json!([
                {"instance_id": "claude", "model": "sonnet"},
                {"instance_id": "claude", "model": "opus"},
                {"instance_id": "claude-3", "model": "sonnet"},
            ]),
        );
        // Only `claude`'s Sonnet is past the switching threshold.
        reads(&r, "claude", "sonnet", 95.0);
        let (ran, events) = r.turn(json!({
            "workflow_id": "wf", "role": "reviewer", "input": "review", "long_task": true,
        }));
        assert_eq!(ran["selected"]["instance_id"], "claude");
        let fell_back = only(&events, tamma_providers::events::QUOTA_FELL_BACK);
        assert_eq!(fell_back["fromReason"], "nearly_used_up");
        assert_eq!(
            (&fell_back["fromModel"], &fell_back["toModel"]),
            (&json!("sonnet"), &json!("opus"))
        );
        let notices = told_with(&mut Tracker::default(), &r, &events);
        assert_eq!(notices.len(), 1);
        assert_eq!(
            notices[0].text(),
            "claude's sonnet model is nearly used up, so I moved reviewer steps to its opus model."
        );
        assert_eq!(notices[0].payload()["chainId"], "desktop-reviewer");
    }

    #[test]
    fn a_move_the_person_picked_is_not_told() {
        use tamma_providers::driver::{ErrorKind, ProviderError};
        let r = Recorded::new();
        r.rank("desktop-reviewer", "reviewer", None, &recorded_ranking());
        let (ran, _) = r.review("wf-a");
        assert_eq!(ran["selected"]["instance_id"], "kimi-code");
        // Another review finds `kimi-code` signed out and moves on: that is told.
        r.factory
            .account("kimi-code")
            .fail_next_turn(ProviderError::new(ErrorKind::AuthExpired, "not signed in"));
        let (ran, events) = r.review("wf-b");
        assert_eq!(ran["selected"]["instance_id"], "claude");
        let mut t = Tracker::default();
        assert!(told_with(&mut t, &r, &events)
            .iter()
            .any(|n| matches!(n, ProviderNotice::MovedOff { .. })));
        // The person moves the first review off it by hand, somewhere else.
        r.take_events();
        r.hub
            .select(spec(json!({
                "workflow_id": "wf-a", "role": "reviewer",
                "target_instance_id": "claude-3", "target_model": "sonnet",
            })))
            .unwrap();
        let events = r.take_events();
        let switched = only(&events, tamma_providers::events::FAILOVER_SWITCHED);
        assert_eq!(
            (&switched["from"], &switched["kind"]),
            (&json!("kimi-code"), &json!("manual"))
        );
        assert_eq!(told_with(&mut t, &r, &events), Vec::new());
    }

    #[test]
    fn an_offered_switch_the_person_took_is_not_told() {
        let r = Recorded::new();
        let chat = || {
            r.turn(json!({
                "workflow_id": "orc-shop", "role": "orchestrator", "input": "hello",
                "quota_switch": "offer",
            }))
            .0
        };
        assert_eq!(chat()["selected"]["instance_id"], "claude-3");
        r.factory.account("claude-3").fail_next_turn(
            tamma_providers::driver::ProviderError::quota(
                "weekly",
                tamma_providers::usage::WindowKind::Weekly,
                Some(r.now() + 24 * HOUR),
            ),
        );
        let offered = chat();
        assert_eq!(offered["suspension"]["reason"], "switch_offered");
        let to = &offered["quota"]["switch_to"];
        r.take_events();
        r.hub
            .accept_switch(spec(json!({
                "workflow_id": "orc-shop", "offer_id": to["offer_id"],
                "instance_id": to["instance_id"], "model": to["model"],
            })))
            .unwrap();
        let events = r.take_events();
        let fell_back = events
            .iter()
            .find(|e| e.event_type == tamma_providers::events::QUOTA_FELL_BACK)
            .expect("the hub recorded the move");
        assert_eq!(fell_back.payload["mode"], "accepted");
        assert!(signals(fell_back).is_empty());
        // Only the account's own issue can be news: the person chose where the work went.
        let notices = told_with(&mut Tracker::default(), &r, &events);
        assert!(notices.iter().all(|n| n.chain().is_none()));
    }

    /// The texts of the provider notices `r`'s store holds that say where work moved.
    fn stored_moves(r: &Recorded) -> Vec<String> {
        r.wf.provider_notice_texts()
            .unwrap()
            .into_iter()
            .filter(|t| t.contains(" moved ") || t.contains(" meanwhile"))
            .collect()
    }

    #[test]
    fn a_model_out_again_in_a_new_window_reaches_the_chat_again() {
        let r = Recorded::new();
        r.wf.note_user_chat("shop").unwrap();
        let claude = r.hub.account_health("claude").unwrap();
        let mut t = Tracker::default();
        // The first window resets between the second and third passes.
        let first = r.now() + 90_000;
        let second = r.now() + 8 * HOUR;
        // Each routing pass says it again; only a new window is news, however soon.
        for resets in [first, first, second, second] {
            let planned = t.model_out(
                &claude,
                "sonnet".into(),
                Some(resets),
                mv("claude", "opus", "reviewer"),
                none,
                r.now(),
            );
            if let Some(n) = planned {
                post(&mut t, &r.hub, &r.wf, &n);
            }
            r.clock.advance(60_000);
        }
        let moved =
            "claude's sonnet model is out of usage, so I moved reviewer steps to its opus model.";
        assert_eq!(stored_moves(&r), vec![moved, moved]);
    }

    #[test]
    fn a_move_after_its_ranking_ran_its_first_choice_reaches_the_chat_again() {
        let r = Recorded::new();
        r.wf.note_user_chat("shop").unwrap();
        let kimi = r.hub.account_health("kimi-code").unwrap();
        let mut t = Tracker::default();
        let nearly = |t: &mut Tracker| {
            let planned = t.switched(
                &kimi,
                String::new(),
                mv("claude", "sonnet", "reviewer"),
                "preemptive",
                r.now(),
            );
            if let Some(n) = planned {
                post(t, &r.hub, &r.wf, &n);
            }
        };
        nearly(&mut t);
        nearly(&mut t);
        // A short task ran the first choice; the next long one leaves it again at once: the
        // chat already says it.
        assert!(t.has_moves("reviewer-ranking"));
        t.first_choice("reviewer-ranking");
        r.clock.advance(60_000);
        nearly(&mut t);
        // Much later, after another first choice: news again.
        assert!(t.has_moves("reviewer-ranking"));
        t.first_choice("reviewer-ranking");
        r.clock.advance(DEBOUNCE_MS + 1);
        nearly(&mut t);
        nearly(&mut t);
        let moved = "claude account kimi-code is nearly used up, so I moved reviewer steps to claude (sonnet).";
        assert_eq!(stored_moves(&r), vec![moved, moved]);
    }

    #[test]
    fn a_flapping_account_is_told_where_its_work_went_once() {
        let r = Recorded::new();
        r.wf.note_user_chat("shop").unwrap();
        let signed_out = AccountHealth {
            issue: Some(HealthIssue::SignIn),
            resets_at_ms: None,
            ..r.hub.account_health("kimi-code").unwrap()
        };
        let signed_in = r.hub.account_health("kimi-code").unwrap();
        let mut t = Tracker::default();
        for _ in 0..3 {
            let planned = t.moved_off(
                &signed_out,
                WorkStop::SignIn,
                mv("claude", "sonnet", "reviewer"),
                none,
                r.now(),
            );
            if let Some(n) = planned {
                post(&mut t, &r.hub, &r.wf, &n);
            }
            r.clock.advance(60_000);
            // It signs in again, for a moment.
            if let Some(n) = t.observe(&signed_in, false, none, r.now()) {
                post(&mut t, &r.hub, &r.wf, &n);
            }
            r.clock.advance(60_000);
        }
        assert_eq!(stored_moves(&r).len(), 1);
    }

    #[test]
    fn a_switch_back_to_the_first_choice_ends_the_move_told() {
        use tamma_providers::usage::{Provenance, UsageSnapshot, UsageWindow, WindowKind};
        let r = Recorded::new();
        // The rig's accounts are all Claude subscriptions, and a running subscription with
        // quota left holds its company's other subscriptions out: work would never leave it
        // for `kimi-code`. The fallback here is pay-per-use, as Kimi is another company.
        r.hub
            .register(spec(json!({
                "instance_id": "claude-api", "driver": "claude", "account": "claude-api",
                "account_home": "isolated", "billing": "api", "models": ["sonnet"],
            })))
            .unwrap();
        // A ranking that returns to an account once it recovers.
        r.hub
            .set_chain(spec(json!({"chain": {
                "id": "desktop-reviewer", "scope": {"role": "reviewer"},
                "entries": [
                    {"instance_id": "kimi-code", "model": ""},
                    {"instance_id": "claude-api", "model": "sonnet"},
                ],
                "policy": {"auto_return_on_recovery": true},
            }})))
            .unwrap();
        let resets = r.now() + 24 * HOUR;
        let out = || {
            tamma_providers::driver::ProviderError::quota(
                "weekly",
                WindowKind::Weekly,
                Some(resets),
            )
        };
        let mut t = Tracker::default();
        let mut moves = 0;
        let mut tell = |t: &mut Tracker, events: &[ProviderEvent]| {
            moves += told_with(t, &r, events)
                .iter()
                .filter(|n| n.chain().is_some())
                .count();
        };
        r.factory.account("kimi-code").fail_next_turn(out());
        let (ran, events) = r.review("wf");
        assert_eq!(ran["selected"]["instance_id"], "claude-api");
        tell(&mut t, &events);
        // `kimi-code` recovers while the review is idle: it switches back to its first choice.
        // Only a reading taken after the error can clear the block it caused.
        r.clock.advance(60_000);
        let mut read = UsageSnapshot::new(r.now());
        read.full = true;
        read.windows = vec![UsageWindow {
            id: "weekly".into(),
            kind: WindowKind::Weekly,
            label: "weekly".into(),
            used_percent: 5.0,
            resets_at_ms: Some(resets),
            window_duration_mins: Some(10_080),
            model_scope: None,
            group: None,
            provenance: Provenance::UpstreamProbe,
        }];
        r.factory.account("kimi-code").set_probe(Ok(read));
        r.take_events();
        r.hub.probe("kimi-code").unwrap();
        let events = r.take_events();
        let back = only(&events, tamma_providers::events::SWITCHBACK_COMPLETED);
        assert_eq!(
            (&back["position"], &back["chainId"]),
            (&json!(0), &json!("desktop-reviewer"))
        );
        // Its "back" is what ends the move told: the ranking's first choice then finds no
        // move left to end.
        let told = told_with(&mut t, &r, &events);
        assert_eq!(
            told.iter().map(ProviderNotice::state).collect::<Vec<_>>(),
            vec!["back"]
        );
        assert!(r.recorded("PROVIDER_HEALTH.MOVES.ENDED").is_empty());
        // It runs out again, later: where the work went is news again.
        r.clock.advance(DEBOUNCE_MS + 1);
        r.factory.account("kimi-code").fail_next_turn(out());
        let (ran, events) = r.review("wf");
        assert_eq!(ran["selected"]["instance_id"], "claude-api");
        tell(&mut t, &events);
        assert_eq!(moves, 2);
    }

    /// A reviewer's usage read: Sonnet's weekly window `pct` used, until `resets`.
    fn sonnet_reads(r: &Recorded, pct: f64, resets: i64) {
        use tamma_providers::usage::{Provenance, UsageSnapshot, UsageWindow, WindowKind};
        let mut s = UsageSnapshot::new(r.now());
        s.windows = vec![UsageWindow {
            id: "weekly-sonnet".into(),
            kind: WindowKind::Weekly,
            label: "Weekly".into(),
            used_percent: pct,
            resets_at_ms: Some(resets),
            window_duration_mins: Some(7 * 24 * 60),
            model_scope: Some("sonnet".into()),
            group: None,
            provenance: Provenance::UpstreamProbe,
        }];
        r.factory.account("claude").set_probe(Ok(s));
        r.hub.probe("claude").unwrap();
    }

    #[test]
    fn a_switch_back_with_no_issue_told_ends_the_move_by_its_first_choice() {
        let r = Recorded::new();
        r.rank(
            "desktop-reviewer",
            "reviewer",
            None,
            &json!([
                {"instance_id": "claude", "model": "sonnet"},
                {"instance_id": "claude", "model": "opus"},
            ]),
        );
        let resets = r.now() + 72 * HOUR;
        let review = || {
            r.turn(json!({
                "workflow_id": "wf", "role": "reviewer", "input": "review", "long_task": true,
            }))
        };
        let mut t = Tracker::default();
        let moves = |t: &mut Tracker, events: &[ProviderEvent]| -> Vec<String> {
            told_with(t, &r, events)
                .iter()
                .filter(|n| n.chain().is_some())
                .map(ProviderNotice::text)
                .collect()
        };
        let (ran, _) = review();
        assert_eq!(ran["selected"]["model"], "sonnet");
        // Sonnet is nearly used up: the review moves to Opus, which is told. The account has no
        // issue, so it is never "back" from one.
        sonnet_reads(&r, 95.0, resets);
        let (ran, events) = review();
        assert_eq!(ran["selected"]["model"], "opus");
        let first = moves(&mut t, &events);
        assert_eq!(first.len(), 1, "{first:?}");
        // Sonnet has room again: the next review switches back, with nothing to tell, and only
        // the first choice ends the move.
        sonnet_reads(&r, 5.0, resets);
        let (ran, events) = review();
        assert_eq!(ran["selected"]["model"], "sonnet");
        let back = only(&events, tamma_providers::events::SWITCHBACK_COMPLETED);
        assert_eq!(back["position"], 0);
        assert!(told_with(&mut t, &r, &events).is_empty());
        let ended = r.recorded("PROVIDER_HEALTH.MOVES.ENDED");
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(ended[0]["chainId"], "desktop-reviewer");
        // Later, the same move again (same window) is news.
        r.clock.advance(DEBOUNCE_MS + 1);
        sonnet_reads(&r, 95.0, resets);
        let (ran, events) = review();
        assert_eq!(ran["selected"]["model"], "opus");
        assert_eq!(moves(&mut t, &events), first);
    }

    #[test]
    fn a_first_choice_is_kept_for_a_restart_so_the_same_move_is_news_again() {
        let r = Recorded::new();
        r.wf.note_user_chat("shop").unwrap();
        let kimi = r.hub.account_health("kimi-code").unwrap();
        let nearly = |t: &mut Tracker| {
            t.switched(
                &kimi,
                String::new(),
                mv("claude", "sonnet", "reviewer"),
                "preemptive",
                r.now(),
            )
        };
        let mut t = Tracker::default();
        let told = nearly(&mut t).unwrap();
        post(&mut t, &r.hub, &r.wf, &told);
        assert_eq!(stored_moves(&r).len(), 1);
        let restarted = || {
            let mut t = Tracker::default();
            t.hydrate(r.wf.provider_notice_states().unwrap());
            t
        };
        // Restarted before its first choice: the chat still says where the work went.
        assert_eq!(nearly(&mut restarted()), None);
        let first = Signal::FirstChoice {
            chain: "reviewer-ranking".into(),
        };
        assert_eq!(decide(&mut t, &r.hub, &r.wf, first), None);
        let ended = r.recorded("PROVIDER_HEALTH.MOVES.ENDED");
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(ended[0]["chainId"], "reviewer-ranking");
        // Restarted after it: the same move is news.
        assert_eq!(nearly(&mut restarted()), Some(told));
    }

    #[test]
    fn moves_a_failed_write_could_not_end_stand_until_the_next_first_choice() {
        let mut t = Tracker::default();
        let kimi = health("kimi-code", None);
        let nearly = |t: &mut Tracker, now: i64| {
            let n = t.switched(
                &kimi,
                String::new(),
                mv("claude", "sonnet", "reviewer"),
                "preemptive",
                now,
            )?;
            t.record_posted(&n, now);
            Some(n)
        };
        assert!(nearly(&mut t, 0).is_some());
        let later = DEBOUNCE_MS + 1;
        // The store could not keep it: the move stands, as the store still says.
        let mut tried = Vec::new();
        end_moves(&mut t, "reviewer-ranking", |c| {
            tried.push(c.to_owned());
            Err("disk full")
        });
        assert_eq!(tried, ["reviewer-ranking"]);
        assert_eq!(nearly(&mut t, later), None);
        // The next first choice keeps it, and the move is over.
        end_moves(&mut t, "reviewer-ranking", |_| Ok::<(), &str>(()));
        assert!(nearly(&mut t, later + 1).is_some());
        // With no move told, nothing is written.
        end_moves(&mut t, "tester-ranking", |_| -> Result<(), &str> {
            panic!("nothing to keep")
        });
    }
}
