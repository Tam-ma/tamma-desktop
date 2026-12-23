//! The Orchestrator tells the person about its accounts in the chat, as a normal message: an
//! account ran out, needs sign-in, stopped answering or can't run, which account and model
//! took its work once work really moved (or that none is ready), when one is back, and when
//! it moved work to another account. Also when an account's own harness plugin or config hides Tamma's tools
//! from the model, and when they reach it again (Tamma never changes that config). The message goes to the project the person last wrote in (one place, not
//! every project), is part of the Orchestrator's own mailbox, and is never repeated for the
//! state it already reported for that account, across restarts too.
//!
//! The event (`ORC.MESSAGE.APPENDED`, `kind: provider.health`) carries the English `text`
//! and a structured `providerHealth` the Desktop renders in the person's language.

use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use tamma_providers::health::{AccountHealth, HealthIssue, NamedAccount};

use crate::error::Result;
use crate::events::ev;
use crate::orc::{ensure_orc, record_message, OrcMessage};
use crate::service::Workflows;

/// The mailbox kind of these messages.
pub const KIND: &str = "provider.health";

/// The `meta` key prefix (then the chain id) of the last notice told before a ranking ran its
/// first choice again ([`Workflows::provider_moves_ended`]).
const MOVES_ENDED: &str = "provider_health.moves_ended:";

/// What the Orchestrator tells the person about one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderNotice {
    /// The account has `issue`. No other account is named: which one takes a turn depends on
    /// its role and ranking, so it is named once work really moves ([`Self::MovedOff`]).
    Issue {
        account: NamedAccount,
        issue: HealthIssue,
        /// Why a [`HealthIssue::CannotRun`] account can't run, when known.
        code: Option<String>,
        /// When an [`HealthIssue::Out`] account comes back, when known.
        resets_at_ms: Option<i64>,
        /// Another ranked account is ready to take its work ([`AccountHealth::other_ready`]).
        other_ready: bool,
    },
    /// The account has an issue that stops work, and Tamma moved its `role` work (ranked by
    /// `chain`) to `to`, running `model` (empty: that account's default model). Its state
    /// starts with the issue, so a restart still knows it.
    MovedOff {
        account: NamedAccount,
        issue: WorkStop,
        /// Why a [`WorkStop::CannotRun`] account can't run, when known.
        code: Option<String>,
        /// When an [`WorkStop::Out`] account comes back, when known.
        resets_at_ms: Option<i64>,
        to: NamedAccount,
        model: String,
        role: String,
        chain: String,
    },
    /// The account is back. `switched_back`: Tamma moved work back to it.
    Back {
        account: NamedAccount,
        switched_back: bool,
    },
    /// Tamma's tools reach the account's model again, after it was reported hiding them
    /// ([`HealthIssue::ToolsHidden`]). Reported as the state `back`, like [`Self::Back`].
    ToolsVisible { account: NamedAccount },
    /// The account's `from_model` ran out (the account itself still runs) until
    /// `resets_at_ms` when known, so Tamma moved its `role` work (ranked by `chain`) to `to`
    /// running `to_model`: another model of the same account, or another account. An empty
    /// model is that account's default model.
    ModelOut {
        account: NamedAccount,
        from_model: String,
        resets_at_ms: Option<i64>,
        to: NamedAccount,
        to_model: String,
        role: String,
        chain: String,
    },
    /// Tamma moved `role` work (ranked by `chain`) off `from` running `from_model` to `to`
    /// running `to_model` (`reason`: `preemptive` or `error`): another model of the same
    /// account, or another account. An empty model is that account's default model.
    Switched {
        from: NamedAccount,
        from_model: String,
        to: NamedAccount,
        to_model: String,
        reason: String,
        role: String,
        chain: String,
    },
    /// A higher-ranked chosen account/model was skipped for a role because its driver cannot
    /// enforce the turn's required tool allowlist or turn limit; Tamma used another ranked
    /// account instead.
    RestrictionsSkipped {
        from: NamedAccount,
        from_model: String,
        to: NamedAccount,
        to_model: String,
        role: String,
    },
}

/// A model's name in a sentence: the account's `default` model when none is named.
fn model_or_default(model: &str) -> &str {
    match model.trim() {
        "" => "default",
        m => m,
    }
}

/// The role whose steps moved, as a sentence names it: `None` for the Orchestrator's own work
/// and for a name that is no canonical role (the sentence then names no role).
fn steps_of(role: &str) -> Option<&'static str> {
    tamma_core::roles::CanonicalRole::parse(role.trim()).and_then(in_sentence)
}

/// A role's name inside an English sentence, as the Desktop's `roleInline.<id>` says it
/// ("interface designer", never `ux_designer`). The Orchestrator's own work has none.
fn in_sentence(role: tamma_core::roles::CanonicalRole) -> Option<&'static str> {
    use tamma_core::roles::CanonicalRole as R;
    Some(match role {
        R::Orchestrator => return None,
        R::ProductOwner => "product owner",
        R::Developer => "developer",
        R::Devops => "DevOps",
        R::Sre => "SRE",
        R::Tester => "tester",
        R::Architect => "architect",
        R::Reviewer => "reviewer",
        R::Pentester => "pentester",
        R::TechWriter => "tech writer",
        R::UxDesigner => "interface designer",
        R::Researcher => "researcher",
        R::Dba => "DBA",
        R::ScrumMaster => "scrum master",
        R::Support => "support",
    })
}

/// What moved, in a sentence: `<role> steps`, or `work` ([`steps_of`]).
fn moved_work(role: &str) -> String {
    steps_of(role).map_or_else(|| "work".to_owned(), |r| format!("{r} steps"))
}

fn account_with_model(account: &NamedAccount, model: &str) -> String {
    let name = account.display_name();
    let model = model.trim();
    if model.is_empty() {
        name
    } else {
        format!("{name} ({model})")
    }
}

/// An issue that stops an account taking work ([`HealthIssue::blocks_work`]): the ones Tamma
/// moves work off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkStop {
    Out,
    SignIn,
    Unreachable,
    CannotRun,
}

impl WorkStop {
    /// `None` for [`HealthIssue::ToolsHidden`]: Tamma keeps using that account.
    pub fn of(issue: HealthIssue) -> Option<WorkStop> {
        match issue {
            HealthIssue::Out => Some(WorkStop::Out),
            HealthIssue::SignIn => Some(WorkStop::SignIn),
            HealthIssue::Unreachable => Some(WorkStop::Unreachable),
            HealthIssue::CannotRun => Some(WorkStop::CannotRun),
            HealthIssue::ToolsHidden => None,
        }
    }

    pub fn issue(self) -> HealthIssue {
        match self {
            WorkStop::Out => HealthIssue::Out,
            WorkStop::SignIn => HealthIssue::SignIn,
            WorkStop::Unreachable => HealthIssue::Unreachable,
            WorkStop::CannotRun => HealthIssue::CannotRun,
        }
    }

    pub fn as_str(self) -> &'static str {
        self.issue().as_str()
    }
}

/// What happened to an account that can't take work, in English ("kimi-code needs sign-in").
fn issue_what(
    account: &NamedAccount,
    issue: WorkStop,
    code: Option<&str>,
    resets_at_ms: Option<i64>,
) -> String {
    let name = account.display_name();
    match issue {
        WorkStop::Out => match resets_at_ms {
            Some(at) => format!(
                "{name} is out until {}",
                tamma_providers::limits::local_time_label(at)
            ),
            None => format!("{name} is out of usage"),
        },
        WorkStop::SignIn => format!("{name} needs sign-in"),
        WorkStop::Unreachable => format!("{name} isn't responding"),
        WorkStop::CannotRun => match code {
            // Its own tool refused the turn for the account's billing.
            Some("billing_past_due") => format!("{name} can't run: a payment is past due"),
            Some("subscription_unusable") => format!("{name} can't use its subscription"),
            _ => format!("{name} can't run with the installed tool"),
        },
    }
}

/// Between an issue and where its work moved, in [`ProviderNotice::state`]:
/// `<issue>:moved:<role>:<to>:<model>`.
pub const MOVED: &str = ":moved:";

impl ProviderNotice {
    /// The [`Self::Issue`] notice for `h`'s account, which has `issue` (its health's own).
    pub fn issue(h: &AccountHealth, issue: HealthIssue) -> ProviderNotice {
        ProviderNotice::Issue {
            account: h.account.clone(),
            issue,
            code: h.code.clone(),
            resets_at_ms: h.resets_at_ms,
            other_ready: h.other_ready,
        }
    }

    /// The ranking whose work a move notice is about (`None` for the others).
    pub fn chain(&self) -> Option<&str> {
        match self {
            ProviderNotice::MovedOff { chain, .. }
            | ProviderNotice::ModelOut { chain, .. }
            | ProviderNotice::Switched { chain, .. } => Some(chain),
            _ => None,
        }
    }

    /// The account the notice is about.
    pub fn account(&self) -> &NamedAccount {
        match self {
            ProviderNotice::Issue { account, .. }
            | ProviderNotice::MovedOff { account, .. }
            | ProviderNotice::ModelOut { account, .. }
            | ProviderNotice::Back { account, .. }
            | ProviderNotice::ToolsVisible { account } => account,
            ProviderNotice::Switched { from, .. }
            | ProviderNotice::RestrictionsSkipped { from, .. } => from,
        }
    }

    /// The account state the notice reports; the same state is never reported twice in a
    /// row for an account.
    pub fn state(&self) -> String {
        match self {
            ProviderNotice::Issue { issue, .. } => issue.as_str().to_owned(),
            ProviderNotice::MovedOff {
                issue,
                to,
                model,
                role,
                ..
            } => format!(
                "{}{MOVED}{}:{}:{}",
                issue.as_str(),
                role.trim().to_ascii_lowercase(),
                to.account_id.to_ascii_lowercase(),
                model.trim().to_ascii_lowercase()
            ),
            ProviderNotice::ModelOut {
                from_model,
                to,
                to_model,
                role,
                ..
            } => format!(
                "model_out:{}:{}:{}:{}",
                from_model.trim().to_ascii_lowercase(),
                role.trim().to_ascii_lowercase(),
                to.account_id.to_ascii_lowercase(),
                to_model.trim().to_ascii_lowercase()
            ),
            ProviderNotice::Back { .. } | ProviderNotice::ToolsVisible { .. } => "back".to_owned(),
            ProviderNotice::Switched {
                from_model,
                to,
                to_model,
                reason,
                role,
                ..
            } => format!(
                "switched:{reason}:{}:{}:{}:{}",
                role.trim().to_ascii_lowercase(),
                from_model.trim().to_ascii_lowercase(),
                to.account_id.to_ascii_lowercase(),
                to_model.trim().to_ascii_lowercase()
            ),
            ProviderNotice::RestrictionsSkipped {
                from_model,
                to,
                to_model,
                ..
            } => format!(
                "restrictions_skipped:{}:{}:{}",
                from_model.trim().to_ascii_lowercase(),
                to.account_id.to_ascii_lowercase(),
                to_model.trim().to_ascii_lowercase()
            ),
        }
    }

    /// The message, in English (the Desktop shows `providerHealth` in the person's language).
    pub fn text(&self) -> String {
        match self {
            ProviderNotice::Issue {
                account,
                issue,
                code,
                resets_at_ms,
                other_ready,
            } => {
                let Some(stop) = WorkStop::of(*issue) else {
                    // Hidden tools: Tamma keeps using the account, so nothing takes its work.
                    return format!(
                        "{}'s own plugins or settings are hiding Tamma's tools from the model, so its turns run without them. Tamma doesn't change that tool's own config: check its plugins and tool settings (for OpenCode, its global config folder), and the next turn will pick the tools up.",
                        account.display_name()
                    );
                };
                let what = issue_what(account, stop, code.as_deref(), *resets_at_ms);
                match stop {
                    _ if *other_ready => {
                        format!("{what}; I'll use another ready account if work needs one.")
                    }
                    WorkStop::SignIn => format!(
                        "{what}, and no other ranked account is ready, so work waits until you sign in again (Settings → AI accounts)."
                    ),
                    _ => format!(
                        "{what}, and no other ranked account is ready, so work waits until it's back. You can sign in to another account in Settings → AI accounts."
                    ),
                }
            }
            ProviderNotice::MovedOff {
                account,
                issue,
                code,
                resets_at_ms,
                to,
                model,
                role,
                ..
            } => {
                let what = issue_what(account, *issue, code.as_deref(), *resets_at_ms);
                let to = account_with_model(to, model);
                let for_role =
                    steps_of(role).map_or_else(String::new, |r| format!(" for {r} steps"));
                if *issue == WorkStop::Out && resets_at_ms.is_none() {
                    format!("{what}; I'll use {to}{for_role} until it's back.")
                } else {
                    format!("{what}; I'll use {to}{for_role} meanwhile.")
                }
            }
            ProviderNotice::ModelOut {
                account,
                from_model,
                to,
                to_model,
                role,
                ..
            } => {
                let name = account.display_name();
                let from_model = model_or_default(from_model);
                let moved = moved_work(role);
                if to.account_id.eq_ignore_ascii_case(&account.account_id) {
                    format!(
                        "{name}'s {from_model} model is out of usage, so I moved {moved} to its {} model.",
                        model_or_default(to_model)
                    )
                } else {
                    format!(
                        "{name}'s {from_model} model is out of usage, so I moved {moved} to {}.",
                        account_with_model(to, to_model)
                    )
                }
            }
            ProviderNotice::Back {
                account,
                switched_back: true,
            } => format!("{} is back; switching back to it.", account.display_name()),
            ProviderNotice::Back { account, .. } => {
                format!("{} is back and ready again.", account.display_name())
            }
            ProviderNotice::ToolsVisible { account } => {
                format!("Tamma's tools reach {} again.", account.display_name())
            }
            ProviderNotice::Switched {
                from,
                from_model,
                to,
                to_model,
                reason,
                role,
                ..
            } => {
                let what = if reason == "preemptive" {
                    "is nearly used up"
                } else {
                    "ran into errors"
                };
                let moved = moved_work(role);
                if to.account_id.eq_ignore_ascii_case(&from.account_id) {
                    format!(
                        "{}'s {} model {what}, so I moved {moved} to its {} model.",
                        from.display_name(),
                        model_or_default(from_model),
                        model_or_default(to_model)
                    )
                } else {
                    format!(
                        "{} {what}, so I moved {moved} to {}.",
                        from.display_name(),
                        account_with_model(to, to_model)
                    )
                }
            }
            ProviderNotice::RestrictionsSkipped {
                from,
                from_model,
                to,
                to_model,
                role,
            } => {
                let from_label = account_with_model(from, from_model);
                let to_label = account_with_model(to, to_model);
                let role = role.trim();
                if role.is_empty() {
                    format!(
                        "{from_label} was skipped because it can't enforce tool allowlists or turn limits; I'm using {to_label} instead."
                    )
                } else {
                    format!(
                        "{from_label} was skipped for {role} steps because it can't enforce tool allowlists or turn limits; I'm using {to_label} instead."
                    )
                }
            }
        }
    }

    /// The structured notice the Desktop renders (`ORC.MESSAGE.APPENDED.providerHealth`).
    pub fn payload(&self) -> Value {
        match self {
            ProviderNotice::Issue {
                account,
                issue,
                code,
                resets_at_ms,
                other_ready,
            } => json!({
                "event": issue.as_str(),
                "account": account,
                "code": code,
                "resetsAt": resets_at_ms,
                "otherReady": other_ready,
            }),
            ProviderNotice::MovedOff {
                account,
                issue,
                code,
                resets_at_ms,
                to,
                model,
                role,
                chain,
            } => json!({
                "event": issue.as_str(),
                "account": account,
                "code": code,
                "resetsAt": resets_at_ms,
                "to": to,
                "toModel": model,
                "role": role,
                "chainId": chain,
            }),
            ProviderNotice::ModelOut {
                account,
                from_model,
                resets_at_ms,
                to,
                to_model,
                role,
                chain,
            } => json!({
                "event": "model_out",
                "account": account,
                "fromModel": from_model,
                "resetsAt": resets_at_ms,
                "to": to,
                "toModel": to_model,
                "role": role,
                "chainId": chain,
            }),
            ProviderNotice::Back {
                account,
                switched_back,
            } => json!({"event": "back", "account": account, "switchedBack": switched_back}),
            ProviderNotice::ToolsVisible { account } => {
                json!({"event": "tools_back", "account": account})
            }
            ProviderNotice::Switched {
                from,
                from_model,
                to,
                to_model,
                reason,
                role,
                chain,
            } => json!({
                "event": "switched",
                "account": from,
                "fromModel": from_model,
                "to": to,
                "toModel": to_model,
                "reason": reason,
                "role": role,
                "chainId": chain,
            }),
            ProviderNotice::RestrictionsSkipped {
                from,
                from_model,
                to,
                to_model,
                role,
            } => json!({
                "event": "restrictions_skipped",
                "account": from,
                "fromModel": from_model,
                "to": to,
                "toModel": to_model,
                "role": role,
                "reason": "restrictions_unenforced",
            }),
        }
    }
}

/// A notice the Orchestrator posted, as a restart replays it
/// ([`Workflows::provider_notice_states`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToldNotice {
    /// The account it was about (lowercased).
    pub account_id: String,
    /// Its [`ProviderNotice::state`].
    pub state: String,
    /// The ranking a move notice was about ([`ProviderNotice::chain`]).
    pub chain: Option<String>,
    /// When the account (or its model) it reported out comes back, when known.
    pub resets_at_ms: Option<i64>,
}

impl Workflows {
    /// The last state the Orchestrator reported for `account_id` ([`ProviderNotice::state`]),
    /// if it reported any.
    pub fn provider_notice_last(&self, account_id: &str) -> Result<Option<String>> {
        self.read(|conn| last_state(conn, account_id))
    }

    /// What a restart needs of the notices the Orchestrator posted, oldest first: per account,
    /// its last issue (or end of one) and its last "back", and its last move per ranking that
    /// is still current (a ranking that ran its first choice since ended its moves:
    /// [`Workflows::provider_moves_ended`]).
    pub fn provider_notice_states(&self) -> Result<Vec<ToldNotice>> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT m.correlation_id, m.body FROM orc_messages m
                 WHERE m.kind = ?1 AND m.seq IN (
                     SELECT MAX(seq) FROM orc_messages WHERE kind = ?1
                     GROUP BY correlation_id,
                              json_extract(body, '$.providerHealth.chainId'),
                              json_extract(body, '$.state') = 'back'
                 )
                 AND m.seq > COALESCE((
                     SELECT CAST(value AS INTEGER) FROM meta
                     WHERE key = ?2 || json_extract(m.body, '$.providerHealth.chainId')
                 ), 0)
                 ORDER BY m.seq",
            )?;
            let rows = stmt.query_map(rusqlite::params![KIND, MOVES_ENDED], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (Some(account_id), body) = row? else {
                    continue;
                };
                let Ok(body) = serde_json::from_str::<Value>(&body) else {
                    continue;
                };
                let Some(state) = body["state"].as_str() else {
                    continue;
                };
                let health = &body["providerHealth"];
                out.push(ToldNotice {
                    account_id,
                    state: state.to_owned(),
                    chain: health["chainId"].as_str().map(str::to_owned),
                    resets_at_ms: health["resetsAt"].as_i64(),
                });
            }
            Ok(out)
        })
    }

    /// Work ranked by `chain` runs on its first choice again: the moves told for it so far are
    /// over, after a restart too (the notices stay in the chat).
    pub fn provider_moves_ended(&self, chain: &str) -> Result<()> {
        self.tx(|tx| {
            let through: i64 = tx.query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM orc_messages WHERE kind = ?1",
                [KIND],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                rusqlite::params![format!("{MOVES_ENDED}{chain}"), through],
            )?;
            ev(
                "PROVIDER_HEALTH.MOVES.ENDED",
                json!({"chainId": chain, "throughSeq": through}),
            )
            .tag("chainId", chain)
            .emit(tx)?;
            Ok(())
        })
    }

    /// Posts `notice` to the chat of the project the person last wrote in, unless nobody has
    /// chatted yet or the last notice for that account reported the same state. A move
    /// ([`ProviderNotice::chain`]) is posted whenever the notifier finds it news (a window
    /// reset, or its ranking ran its first choice since): the notifier dedupes moves. Returns
    /// the message id when posted.
    pub fn post_provider_notice(&self, notice: &ProviderNotice) -> Result<Option<String>> {
        let now = self.now();
        let state = notice.state();
        let account_id = notice.account().account_id.to_ascii_lowercase();
        self.tx(|tx| {
            if notice.chain().is_none()
                && last_state(tx, &account_id)?.as_deref() == Some(state.as_str())
            {
                return Ok(None);
            }
            let Some(project) = chat_project(tx)? else {
                return Ok(None);
            };
            let text = notice.text();
            let health = notice.payload();
            let orc_id = ensure_orc(tx, &project, &now)?;
            let id = record_message(
                tx,
                &OrcMessage {
                    channel: "chat",
                    direction: "outbound",
                    project_id: &project,
                    kind: KIND,
                    body: json!({"text": text, "state": state, "providerHealth": health}),
                    correlation_id: Some(&account_id),
                    causation_id: None,
                },
                &now,
            )?;
            ev(
                "ORC.MESSAGE.APPENDED",
                json!({"projectId": project, "text": text, "author": "orc", "messageId": id,
                    "kind": KIND, "providerHealth": health}),
            )
            .tag("projectId", &project)
            .tag("orcId", &orc_id)
            .emit(tx)?;
            Ok(Some(id))
        })
    }
}

#[cfg(feature = "test-fixtures")]
impl Workflows {
    /// Test fixture: the person wrote in `project`'s chat (nothing answers), so provider
    /// notices have a chat to go to.
    pub fn note_user_chat(&self, project: &str) -> Result<()> {
        let now = self.now();
        self.tx(|tx| {
            ensure_orc(tx, project, &now)?;
            record_message(
                tx,
                &OrcMessage {
                    channel: "chat",
                    direction: "inbound",
                    project_id: project,
                    kind: "user",
                    body: json!({"text": "hello"}),
                    correlation_id: None,
                    causation_id: None,
                },
                &now,
            )?;
            Ok(())
        })
    }

    /// Test fixture: the text of every provider notice posted, oldest first.
    pub fn provider_notice_texts(&self) -> Result<Vec<String>> {
        self.read(|conn| {
            let mut stmt =
                conn.prepare("SELECT body FROM orc_messages WHERE kind = ?1 ORDER BY seq")?;
            let rows = stmt.query_map(rusqlite::params![KIND], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for body in rows {
                let body: Value = serde_json::from_str(&body?)?;
                out.push(body["text"].as_str().unwrap_or_default().to_owned());
            }
            Ok(out)
        })
    }
}

fn last_state(conn: &rusqlite::Connection, account_id: &str) -> Result<Option<String>> {
    let body: Option<String> = conn
        .query_row(
            "SELECT body FROM orc_messages WHERE kind = ?1 AND correlation_id = ?2
             ORDER BY seq DESC LIMIT 1",
            rusqlite::params![KIND, account_id.to_ascii_lowercase()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(body
        .and_then(|b| serde_json::from_str::<Value>(&b).ok())
        .and_then(|b| b["state"].as_str().map(str::to_owned)))
}

/// The project the person last wrote to Tamma in: the chat they are using.
pub(crate) fn chat_project(conn: &rusqlite::Connection) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT project_id FROM orc_messages
             WHERE channel = 'chat' AND direction = 'inbound' AND kind = 'user'
             ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_role_reads_in_a_sentence_as_the_desktop_names_it() {
        // The Desktop's English catalog is the source of these names.
        let catalog = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../apps/desktop/src/lib/i18n/catalog.en.ts"),
        )
        .unwrap();
        for role in tamma_core::roles::CanonicalRole::ALL {
            let line = format!("\"roleInline.{}\": ", role.as_str());
            let desktop = catalog.lines().find_map(|l| {
                l.trim()
                    .strip_prefix(line.as_str())
                    .map(|v| v.trim_end_matches(',').trim_matches('"').to_owned())
            });
            assert_eq!(in_sentence(role).map(str::to_owned), desktop, "{role}");
        }
        assert_eq!(moved_work("ux_designer"), "interface designer steps");
        assert_eq!(moved_work("orchestrator"), "work");
        assert_eq!(moved_work("ux-designer"), "work");
    }

    fn named(id: &str, provider: &str, account: &str) -> NamedAccount {
        NamedAccount {
            account_id: id.into(),
            provider: provider.into(),
            account: account.into(),
        }
    }

    fn health(issue: HealthIssue, resets: Option<i64>, other_ready: bool) -> AccountHealth {
        AccountHealth {
            account: named("kimi", "kimi", "kimi-code"),
            enabled: true,
            issue: Some(issue),
            code: None,
            resets_at_ms: resets,
            other_ready,
        }
    }

    fn issue(issue: HealthIssue, resets: Option<i64>, other_ready: bool) -> ProviderNotice {
        ProviderNotice::issue(&health(issue, resets, other_ready), issue)
    }

    fn moved(issue: WorkStop, resets: Option<i64>, model: &str, role: &str) -> ProviderNotice {
        ProviderNotice::MovedOff {
            account: named("kimi", "kimi", "kimi-code"),
            issue,
            code: None,
            resets_at_ms: resets,
            to: named("claude-msd", "claude", "claude-msd"),
            model: model.into(),
            role: role.into(),
            chain: format!("{role}-ranking"),
        }
    }

    #[test]
    fn every_notice_says_what_tamma_does_about_it() {
        tamma_providers::limits::set_local_offset_secs(0);
        // 2026-12-18 19:00 UTC.
        let at = 1_797_620_400_000;
        // Before work moved, no account is named: the turn's own ranking picks it.
        assert_eq!(
            issue(HealthIssue::SignIn, None, true).text(),
            "kimi-code needs sign-in; I'll use another ready account if work needs one."
        );
        assert_eq!(
            issue(HealthIssue::Out, Some(at), true).text(),
            "kimi-code is out until Dec 18 19:00; I'll use another ready account if work needs one."
        );
        // Once work moved, the notice names the account and model that took it.
        assert_eq!(
            moved(WorkStop::Out, Some(at), "sonnet", "reviewer").text(),
            "kimi-code is out until Dec 18 19:00; I'll use claude-msd (sonnet) for reviewer steps meanwhile."
        );
        assert_eq!(
            moved(WorkStop::Out, None, "sonnet", "reviewer").text(),
            "kimi-code is out of usage; I'll use claude-msd (sonnet) for reviewer steps until it's back."
        );
        assert_eq!(
            moved(WorkStop::SignIn, None, "sonnet", "developer").text(),
            "kimi-code needs sign-in; I'll use claude-msd (sonnet) for developer steps meanwhile."
        );
        // The account's default model: the account alone.
        assert_eq!(
            moved(WorkStop::Unreachable, None, "", "tester").text(),
            "kimi-code isn't responding; I'll use claude-msd for tester steps meanwhile."
        );
        assert!(issue(HealthIssue::Out, Some(at), false)
            .text()
            .contains("no other ranked account is ready, so work waits until it's back"));
        assert!(issue(HealthIssue::SignIn, None, false)
            .text()
            .contains("work waits until you sign in again"));
        // An account its own tool refused for billing says so, with the code for the Desktop.
        let refused = ProviderNotice::MovedOff {
            account: named("kimi", "kimi", "kimi-code"),
            issue: WorkStop::CannotRun,
            code: Some("billing_past_due".into()),
            resets_at_ms: None,
            to: named("claude-msd", "claude", "claude-msd"),
            model: "opus".into(),
            role: "architect".into(),
            chain: "architect-ranking".into(),
        };
        assert_eq!(
            refused.text(),
            "kimi-code can't run: a payment is past due; I'll use claude-msd (opus) for architect steps meanwhile."
        );
        assert_eq!(refused.payload()["code"], "billing_past_due");
        let kimi = named("kimi", "kimi", "kimi-code");
        assert_eq!(
            ProviderNotice::Back {
                account: kimi.clone(),
                switched_back: true
            }
            .text(),
            "kimi-code is back; switching back to it."
        );
        // A move ahead of a limit or after errors names both models, like a model that ran out.
        let switched = |to: NamedAccount, to_model: &str, reason: &str| ProviderNotice::Switched {
            from: kimi.clone(),
            from_model: "k2".into(),
            to,
            to_model: to_model.into(),
            reason: reason.into(),
            role: "developer".into(),
            chain: "developer-ranking".into(),
        };
        let msd = named("claude-msd", "claude", "claude-msd");
        let nearly = switched(msd.clone(), "sonnet", "preemptive");
        assert_eq!(
            nearly.text(),
            "kimi-code is nearly used up, so I moved developer steps to claude-msd (sonnet)."
        );
        assert_eq!(
            nearly.state(),
            "switched:preemptive:developer:k2:claude-msd:sonnet"
        );
        let p = nearly.payload();
        assert_eq!(
            (&p["fromModel"], &p["toModel"], &p["chainId"]),
            (&json!("k2"), &json!("sonnet"), &json!("developer-ranking"))
        );
        assert_eq!(
            switched(msd, "", "error").text(),
            "kimi-code ran into errors, so I moved developer steps to claude-msd."
        );
        assert_eq!(
            switched(kimi.clone(), "k1", "preemptive").text(),
            "kimi-code's k2 model is nearly used up, so I moved developer steps to its k1 model."
        );
        assert_eq!(
            switched(kimi.clone(), "", "error").text(),
            "kimi-code's k2 model ran into errors, so I moved developer steps to its default model."
        );
        // One model ran out, the account still runs: both models are named.
        let model_out = |to: NamedAccount, to_model: &str| ProviderNotice::ModelOut {
            account: named("claude", "claude", "claude"),
            from_model: "sonnet".into(),
            resets_at_ms: Some(at),
            to,
            to_model: to_model.into(),
            role: "reviewer".into(),
            chain: "reviewer-ranking".into(),
        };
        let claude = named("claude", "claude", "claude");
        assert_eq!(
            model_out(claude.clone(), "").text(),
            "claude's sonnet model is out of usage, so I moved reviewer steps to its default model."
        );
        assert_eq!(
            model_out(claude, "opus").text(),
            "claude's sonnet model is out of usage, so I moved reviewer steps to its opus model."
        );
        let other = model_out(named("claude-2", "claude", "claude-2"), "sonnet");
        assert_eq!(
            other.text(),
            "claude's sonnet model is out of usage, so I moved reviewer steps to claude-2 (sonnet)."
        );
        assert_eq!(other.state(), "model_out:sonnet:reviewer:claude-2:sonnet");
        let p = other.payload();
        assert_eq!(p["event"], "model_out");
        assert_eq!(p["fromModel"], "sonnet");
        assert_eq!(p["toModel"], "sonnet");
        assert_eq!(p["role"], "reviewer");
        assert_eq!(p["resetsAt"], at);
        assert_eq!(p["chainId"], "reviewer-ranking");
        // The Orchestrator's own work, or a name that is no role: no role is named.
        let chat_move = moved(WorkStop::SignIn, None, "sonnet", "orchestrator");
        assert_eq!(
            chat_move.text(),
            "kimi-code needs sign-in; I'll use claude-msd (sonnet) meanwhile."
        );
        let unknown = ProviderNotice::ModelOut {
            account: named("claude", "claude", "claude"),
            from_model: "sonnet".into(),
            resets_at_ms: None,
            to: named("claude-2", "claude", "claude-2"),
            to_model: "sonnet".into(),
            role: "security_auditor".into(),
            chain: "audit-ranking".into(),
        };
        assert_eq!(
            unknown.text(),
            "claude's sonnet model is out of usage, so I moved work to claude-2 (sonnet)."
        );
    }

    #[test]
    fn hidden_tools_are_told_plainly_without_another_account_and_their_return_too() {
        let n = issue(HealthIssue::ToolsHidden, None, false);
        let text = n.text();
        assert!(text.starts_with("kimi-code's own plugins or settings are hiding Tamma's tools"));
        assert!(text.contains("Tamma doesn't change that tool's own config"));
        assert!(!text.contains("meanwhile"));
        assert_eq!(n.state(), "tools_hidden");
        assert_eq!(n.payload()["event"], "tools_hidden");
        let back = ProviderNotice::ToolsVisible {
            account: named("kimi", "kimi", "kimi-code"),
        };
        assert_eq!(back.text(), "Tamma's tools reach kimi-code again.");
        assert_eq!(back.state(), "back");
        assert_eq!(back.payload()["event"], "tools_back");
    }

    #[test]
    fn the_payload_names_only_where_work_really_moved() {
        let n = issue(HealthIssue::Out, Some(5), true);
        let p = n.payload();
        assert_eq!(p["event"], "out");
        assert_eq!(p["account"]["accountId"], "kimi");
        assert_eq!(p["resetsAt"], 5);
        assert_eq!(p["otherReady"], true);
        assert!(p.get("to").is_none() && p.get("fallback").is_none());
        assert_eq!(n.state(), "out");

        let n = moved(WorkStop::Out, Some(5), "Sonnet", "Reviewer");
        let p = n.payload();
        assert_eq!(p["event"], "out");
        assert_eq!(p["to"]["accountId"], "claude-msd");
        assert_eq!(p["toModel"], "Sonnet");
        assert_eq!(p["role"], "Reviewer");
        assert_eq!(p["chainId"], "Reviewer-ranking");
        // Still the issue, with which role's work went where.
        assert_eq!(n.state(), "out:moved:reviewer:claude-msd:sonnet");
        assert_eq!(n.account().account_id, "kimi");
    }
}
