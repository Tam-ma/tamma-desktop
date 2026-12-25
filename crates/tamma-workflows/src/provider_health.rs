//! The Orchestrator tells the person about its accounts in the chat, as a normal message: an
//! account ran out, needs sign-in, stopped answering or can't run, which account takes its
//! work meanwhile (or that none is ready), when one is back, and when it moved work to
//! another account. Also when an account's own harness plugin or config hides Tamma's tools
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

/// What the Orchestrator tells the person about one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderNotice {
    /// The account has an issue; `fallback` (if any) takes its work meanwhile.
    Issue(AccountHealth),
    /// The account is back. `switched_back`: Tamma moved work back to it.
    Back {
        account: NamedAccount,
        switched_back: bool,
    },
    /// Tamma's tools reach the account's model again, after it was reported hiding them
    /// ([`HealthIssue::ToolsHidden`]). Reported as the state `back`, like [`Self::Back`].
    ToolsVisible { account: NamedAccount },
    /// The person's or the project's settings for the account's tool have hooks, and those do
    /// not run in Tamma. Told once per account.
    HooksOff { account: NamedAccount },
    /// Files the project's instructions lead to, out of the project or to secrets, were left
    /// out of the account's turn: `files` by name, and `more` that are not named.
    FilesLeftOut {
        account: NamedAccount,
        files: Vec<String>,
        more: u64,
    },
    /// Tamma moved work from one account to another (`reason`: `preemptive` or `error`).
    Switched {
        from: NamedAccount,
        to: NamedAccount,
        reason: String,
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

fn account_with_model(account: &NamedAccount, model: &str) -> String {
    let name = account.display_name();
    let model = model.trim();
    if model.is_empty() {
        name
    } else {
        format!("{name} ({model})")
    }
}

impl ProviderNotice {
    /// The account the notice is about.
    pub fn account(&self) -> &NamedAccount {
        match self {
            ProviderNotice::Issue(h) => &h.account,
            ProviderNotice::Back { account, .. }
            | ProviderNotice::ToolsVisible { account }
            | ProviderNotice::HooksOff { account }
            | ProviderNotice::FilesLeftOut { account, .. } => account,
            ProviderNotice::Switched { from, .. }
            | ProviderNotice::RestrictionsSkipped { from, .. } => from,
        }
    }

    /// The account state the notice reports; the same state is never reported twice in a
    /// row for an account.
    pub fn state(&self) -> String {
        match self {
            ProviderNotice::Issue(h) => h.issue.map_or("ok", HealthIssue::as_str).to_owned(),
            ProviderNotice::Back { .. } | ProviderNotice::ToolsVisible { .. } => "back".to_owned(),
            ProviderNotice::HooksOff { .. } => "hooks_off".to_owned(),
            ProviderNotice::FilesLeftOut { files, more, .. } => {
                format!("files_left_out:{more}:{}", files.join(":"))
            }
            ProviderNotice::Switched { to, reason, .. } => {
                format!("switched:{reason}:{}", to.account_id.to_ascii_lowercase())
            }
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
            // The provider crate's `ALL_INSTRUCTIONS`.
            ProviderNotice::FilesLeftOut { files, .. } if files.iter().any(|f| f == "*") => {
                "The project's instructions for Claude (CLAUDE.md files and rules) were left out: Tamma couldn't check where all of them lead. The agent can still read them itself.".to_owned()
            }
            ProviderNotice::FilesLeftOut { files, more, .. } => {
                let more = if *more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                };
                format!(
                    "Left out of the project's instructions for Claude: {}{more}. They lead out of the project or to a secret file, so they don't load by themselves. The agent can still ask to read them.",
                    files.join(", ")
                )
            }
            ProviderNotice::HooksOff { account } => format!(
                "Your Claude Code or project settings have hooks. They don't run in Tamma, on {} or any other Claude account, so that Tamma decides every tool call. Your deny rules still count. Hooks run as before when you use Claude Code yourself.",
                account.display_name()
            ),
            ProviderNotice::Issue(h) if h.issue == Some(HealthIssue::ToolsHidden) => format!(
                "{}'s own plugins or settings are hiding Tamma's tools from the model, so its turns run without them. Tamma doesn't change that tool's own config: check its plugins and tool settings (for OpenCode, its global config folder), and the next turn will pick the tools up.",
                h.account.display_name()
            ),
            ProviderNotice::Issue(h) => {
                let name = h.account.display_name();
                let what = match h.issue {
                    Some(HealthIssue::Out) => match h.resets_at_ms {
                        Some(at) => format!(
                            "{name} is out until {}",
                            tamma_providers::limits::local_time_label(at)
                        ),
                        None => format!("{name} is out of usage"),
                    },
                    Some(HealthIssue::SignIn) => format!("{name} needs sign-in"),
                    Some(HealthIssue::Unreachable) => format!("{name} isn't responding"),
                    Some(HealthIssue::CannotRun) => match h.code.as_deref() {
                        // Its own tool refused the turn for the account's billing.
                        Some("billing_past_due") => {
                            format!("{name} can't run: a payment is past due")
                        }
                        Some("subscription_unusable") => {
                            format!("{name} can't use its subscription")
                        }
                        Some("claude_code_managed") => format!(
                            "{name} can't run: a setting on this computer keeps Claude Code from asking Tamma first"
                        ),
                        Some("claude_code_outdated") => {
                            format!("{name} needs a newer Claude Code")
                        }
                        Some("claude_code_no_answer") => format!(
                            "{name} can't run: Claude Code didn't answer Tamma's check. Update Claude Code, and rebuild the SDK bridge if the account uses it"
                        ),
                        Some("claude_code_did_not_ask") => format!(
                            "{name} used a tool without asking Tamma, so I stopped the turn. Update Claude Code, then check the account again"
                        ),
                        _ => format!("{name} can't run with the installed tool"),
                    },
                    // Told above.
                    Some(HealthIssue::ToolsHidden) | None => format!("{name} is ready"),
                };
                match (&h.fallback, h.issue) {
                    (Some(fb), Some(HealthIssue::Out)) if h.resets_at_ms.is_none() => {
                        format!("{what}; I'll use {} until it's back.", fb.display_name())
                    }
                    (Some(fb), _) => format!("{what}; I'll use {} meanwhile.", fb.display_name()),
                    (None, Some(HealthIssue::SignIn)) => format!(
                        "{what}, and no other ranked account is ready, so work waits until you sign in again (Settings → AI accounts)."
                    ),
                    (None, _) => format!(
                        "{what}, and no other ranked account is ready, so work waits until it's back. You can sign in to another account in Settings → AI accounts."
                    ),
                }
            }
            ProviderNotice::Back {
                account,
                switched_back: true,
            } => format!("{} is back; switching back to it.", account.display_name()),
            ProviderNotice::Back { account, .. } => {
                format!("{} is back and ready again.", account.display_name())
            }
            ProviderNotice::ToolsVisible { account } => format!(
                "Tamma's tools reach {} again.",
                account.display_name()
            ),
            ProviderNotice::Switched { from, to, reason } => {
                let (from, to) = (from.display_name(), to.display_name());
                if reason == "preemptive" {
                    format!("{from} is nearly used up, so I moved work to {to}.")
                } else {
                    format!("{from} ran into errors, so I moved work to {to}.")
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
            ProviderNotice::Issue(h) => json!({
                "event": h.issue.map_or("ok", HealthIssue::as_str),
                "account": h.account,
                "code": h.code,
                "resetsAt": h.resets_at_ms,
                "fallback": h.fallback,
            }),
            ProviderNotice::Back {
                account,
                switched_back,
            } => json!({"event": "back", "account": account, "switchedBack": switched_back}),
            ProviderNotice::ToolsVisible { account } => {
                json!({"event": "tools_back", "account": account})
            }
            ProviderNotice::FilesLeftOut {
                account,
                files,
                more,
            } => {
                json!({"event": "files_left_out", "account": account, "files": files, "more": more})
            }
            ProviderNotice::HooksOff { account } => {
                json!({"event": "hooks_off", "account": account})
            }
            ProviderNotice::Switched { from, to, reason } => {
                json!({"event": "switched", "account": from, "to": to, "reason": reason})
            }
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

impl Workflows {
    /// The last state the Orchestrator reported for `account_id` ([`ProviderNotice::state`]),
    /// if it reported any.
    pub fn provider_notice_last(&self, account_id: &str) -> Result<Option<String>> {
        self.read(|conn| last_state(conn, account_id))
    }

    /// The last state the Orchestrator reported for every account it reported on, so a
    /// restart still knows which accounts were left with an issue (and says when they are
    /// back).
    pub fn provider_notice_states(&self) -> Result<Vec<(String, String)>> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT correlation_id, body FROM orc_messages
                 WHERE kind = ?1 AND seq IN (
                     SELECT MAX(seq) FROM orc_messages WHERE kind = ?1 GROUP BY correlation_id
                 )",
            )?;
            let rows = stmt.query_map(rusqlite::params![KIND], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (Some(id), body) = row? else { continue };
                let state = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|b| b["state"].as_str().map(str::to_owned));
                if let Some(state) = state {
                    out.push((id, state));
                }
            }
            Ok(out)
        })
    }

    /// Posts `notice` to the chat of the project the person last wrote in, unless the last
    /// notice for that account reported the same state, or nobody has chatted yet. Returns
    /// the message id when posted.
    pub fn post_provider_notice(&self, notice: &ProviderNotice) -> Result<Option<String>> {
        let now = self.now();
        let state = notice.state();
        let account_id = notice.account().account_id.to_ascii_lowercase();
        self.tx(|tx| {
            if last_state(tx, &account_id)?.as_deref() == Some(state.as_str()) {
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

    fn named(id: &str, provider: &str, account: &str) -> NamedAccount {
        NamedAccount {
            account_id: id.into(),
            provider: provider.into(),
            account: account.into(),
        }
    }

    fn issue(
        issue: HealthIssue,
        resets: Option<i64>,
        fallback: Option<NamedAccount>,
    ) -> ProviderNotice {
        ProviderNotice::Issue(AccountHealth {
            account: named("kimi", "kimi", "kimi-code"),
            enabled: true,
            issue: Some(issue),
            code: None,
            resets_at_ms: resets,
            fallback,
        })
    }

    #[test]
    fn every_notice_says_what_tamma_does_about_it() {
        tamma_providers::limits::set_local_offset_secs(0);
        let claude = Some(named("claude-msd", "claude", "claude-msd"));
        // 2026-12-18 19:00 UTC.
        let at = 1_797_620_400_000;
        assert_eq!(
            issue(HealthIssue::Out, Some(at), claude.clone()).text(),
            "kimi-code is out until Dec 18 19:00; I'll use claude-msd meanwhile."
        );
        assert_eq!(
            issue(HealthIssue::Out, None, claude.clone()).text(),
            "kimi-code is out of usage; I'll use claude-msd until it's back."
        );
        assert_eq!(
            issue(HealthIssue::SignIn, None, claude.clone()).text(),
            "kimi-code needs sign-in; I'll use claude-msd meanwhile."
        );
        assert_eq!(
            issue(HealthIssue::Unreachable, None, claude.clone()).text(),
            "kimi-code isn't responding; I'll use claude-msd meanwhile."
        );
        assert!(issue(HealthIssue::Out, Some(at), None)
            .text()
            .contains("no other ranked account is ready, so work waits until it's back"));
        assert!(issue(HealthIssue::SignIn, None, None)
            .text()
            .contains("work waits until you sign in again"));
        // An account its own tool refused for billing says so, with the code for the Desktop.
        let ProviderNotice::Issue(mut refused) =
            issue(HealthIssue::CannotRun, None, claude.clone())
        else {
            unreachable!()
        };
        refused.code = Some("billing_past_due".into());
        let refused = ProviderNotice::Issue(refused);
        assert_eq!(
            refused.text(),
            "kimi-code can't run: a payment is past due; I'll use claude-msd meanwhile."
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
        assert_eq!(
            ProviderNotice::Switched {
                from: kimi,
                to: named("claude-msd", "claude", "claude-msd"),
                reason: "preemptive".into()
            }
            .text(),
            "kimi-code is nearly used up, so I moved work to claude-msd."
        );
    }

    #[test]
    fn files_left_out_are_named() {
        let notice = |more| ProviderNotice::FilesLeftOut {
            account: named("claude-msd", "claude", "claude-msd"),
            files: vec!["CLAUDE.md".into(), ".env".into()],
            more,
        };
        assert!(notice(0)
            .text()
            .contains("for Claude: CLAUDE.md, .env. They"));
        assert!(notice(2).text().contains(".env and 2 more. They"));
        assert_eq!(notice(0).payload()["files"], json!(["CLAUDE.md", ".env"]));
        assert_ne!(notice(0).state(), notice(2).state());
        let all = ProviderNotice::FilesLeftOut {
            account: named("claude-msd", "claude", "claude-msd"),
            files: vec!["*".into()],
            more: 0,
        };
        assert!(all.text().contains("couldn't check"));
    }

    #[test]
    fn hooks_and_a_claude_code_that_cannot_ask_are_told_plainly() {
        let n = ProviderNotice::HooksOff {
            account: named("claude-msd", "claude", "claude-msd"),
        };
        assert_eq!(n.state(), "hooks_off");
        assert_eq!(n.payload()["event"], "hooks_off");
        let text = n.text();
        assert!(
            text.contains("They don't run in Tamma") && text.contains("deny rules still count")
        );
        for (code, words) in [
            ("claude_code_outdated", "needs a newer Claude Code"),
            ("claude_code_managed", "a setting on this computer"),
            ("claude_code_no_answer", "rebuild the SDK bridge"),
            ("claude_code_did_not_ask", "without asking Tamma"),
        ] {
            let ProviderNotice::Issue(mut h) = issue(HealthIssue::CannotRun, None, None) else {
                unreachable!()
            };
            h.code = Some(code.into());
            let text = ProviderNotice::Issue(h).text();
            assert!(text.contains(words), "{text}");
        }
    }

    #[test]
    fn hidden_tools_are_told_plainly_without_a_fallback_and_their_return_too() {
        let n = issue(HealthIssue::ToolsHidden, None, None);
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
    fn the_payload_names_the_real_fallback() {
        let n = issue(
            HealthIssue::Out,
            Some(5),
            Some(named("claude-msd", "claude", "claude-msd")),
        );
        let p = n.payload();
        assert_eq!(p["event"], "out");
        assert_eq!(p["account"]["accountId"], "kimi");
        assert_eq!(p["resetsAt"], 5);
        assert_eq!(p["fallback"]["accountId"], "claude-msd");
        assert_eq!(n.state(), "out");
        assert!(issue(HealthIssue::Out, None, None).payload()["fallback"].is_null());
    }
}
