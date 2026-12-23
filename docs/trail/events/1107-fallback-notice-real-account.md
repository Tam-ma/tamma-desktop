---
schema: 1
kind: pr
pr: 1107
title: Provider notices name the account and model work really moved to, never a guess
date: 2026-12-23
session: 6f168edb-f68b-4158-b7e2-eedee6f744df
agent: claude-code
---

## What happened
In benchmark run s1 (orch-claude-opus), the chat said "kimi-code needs sign-in; I'll use claude-3 meanwhile", but the review ran on `claude` with Sonnet. `ProviderHub::account_health` named a fallback through `ready_fallback`: the first ready entry over all stored chains, Chat ranking first. It ignored the turn's role and ranking, and every chain started with `claude-3`. The issue notice was posted (event 31732) before the real `FAILOVER.SWITCHED` (31734). `decide()` then dropped the switch, because an issue notice was assumed to say where the work went. Now the hub reports only `other_ready`. The issue notice names no other account. A switch off an account with an issue posts `MovedOff`, with the switch's own account and model, as the state `<issue>:moved:<role>:<to>:<model>` and the ranking (`chainId`) in its payload.

## What we learned
- Account health is per account, but which account takes a turn depends on its role and ranking. Only a real switch event knows the answer, so any name chosen from account health alone is a guess.
- The notice store dedupes on the last state per account, and restarts restore the issue from that state. A new notice about an account with an issue must keep the issue readable in its state, or "back" is lost after a restart.
- Notices stored with the old `fallback` field are still rendered from the event log. The Desktop treats that field as "another account is ready" and never shows the name.

- Running out of usage never sends `FAILOVER_SWITCHED`: the hub sends `QUOTA_EXHAUSTED` and `QUOTA_FELL_BACK`, and routing that passes over a used-up account sends only `QUOTA_FELL_BACK`. The notifier ignored it until review found that.
- A move belongs to one ranking (`chainId`), not just one role: two projects can rank the same role differently. Moves are deduped per account and ranking, against the last posted destination (A → B → A tells the return to A).
- A move queued before the first chat must be checked again before it is posted. The retries were posted before the batch looked at accounts again, so a recovered account still got "needs sign-in … meanwhile".
- A Rust closure is not generic: one `spec` closure used for `RegisterSpec`, `ChainSetSpec` and `TurnSpec` does not compile.
- CodeQL counts a test's assert message that prints notice text or payloads as cleartext logging.

- `display_name` and the Desktop's `formatAccountDisplayName` joined provider and label ("claude kimi-code"), which reads as two names. A label that doesn't already start with the provider is now "<provider> account <label>" (Desktop: the `account.named` key, en/ar). The Providers dashboard, the account switcher and welcome discovery each built their own joined name; all three now use the formatter.
- An issue notice now carries a plain `HealthIssue` instead of an `AccountHealth` whose issue might be `None`, so no branch handles an issue notice without an issue.

- One account can sit in a ranking twice, at two models. A per-model quota block leaves the account running, so the move is told as `ModelOut`, naming both models. It used to be dropped as an "exhausted" switch from an account with no issue.
- An offered switch the person took (`QUOTA_FELL_BACK` `mode: accepted`) posts nothing: they chose it, and the turn's reply already says so.
- A 30-minute debounce on moves repeated "nearly used up" lines on every routing pass. A move is now news only while it isn't where that ranking's work last went.
- A told move has to end, or the next week's identical move is never told. It ends when new work on that ranking runs its first choice again (`SELECT.SUCCEEDED` at position 0), or when the window it ran out in resets (`resetsAt`).
- A switch the person picked (`FAILOVER_SWITCHED` kind `manual`) is not news, even off an account with an issue.
- A move ahead of a limit or after errors can stay on one account, at another model: `FAILOVER_SWITCHED` now carries `fromModel` and `chainId`, and the notice names both models.
- A restart reads, oldest first, each account's last issue and last "back", and each ranking's last move that is still current. A `meta` row per ranking (`provider_health.moves_ended:<chain>`) marks where that ranking last ran its first choice. The last state per account alone loses the moves of every other ranking.
- After upgrading to this version, each ranking's current move is told once more: the moves told before it carry no ranking, so nothing restores them.
- The store's dedupe on the last state per account swallowed a move the notifier found news again (a new window, a first choice). For moves, the notifier decides and the store keeps every row.
- The hub keeps a model's or account's block until a read or a trial shows it lifted, even past its reset time. A move is news again only in a new window (a new reset time), never by comparing the clock with the old one.
- One role can mix long and short tasks: a long one passes over a nearly used-up account, a short one runs it first. A move whose ranking just ran its first choice is not told again within the debounce.
- A switch-back to a ranking's first choice ends its moves too (`SWITCHBACK.COMPLETED` now carries `position`).
- The notifier must read the hub's clock, not the system's: reset times are on the hub's clock, and a test hub's clock is not now.
- The Orchestrator's own work and a role id the Desktop has no name for are told without a role ("so I moved work to …"), never as "Tamma steps" or a raw id. Every canonical role has an in-sentence name, and only those: since v0.1.66 every role-bearing event records the canonical name, so no stored notice carries an older one.
- Role ids in the Desktop's text go through `roleInline.<id>`, so Arabic reads "المراجع", not "reviewer". The `role.<id>` names are capitalised headings ("Planner"): inside a sentence they read wrong, and lowercasing in code would break other languages.

- Every durable write records an event in the same function (`tamma-store` act_sites test). Ending a ranking's moves writes a meta row, so it records `PROVIDER_HEALTH.MOVES.ENDED`, with the chain and the message seq it ends at.

- A test that passes with the code under test deleted proves nothing: the first switch-back test passed without the switch-back's first-choice signal, because the account's "back" already ended the move. Each path that ends a move needs a case where only that path can end it.
- A reset time can drift between usage reads. A move whose only change is its reset time is a new window once the told reset time has passed, and is told at once. Before that it is drift, told only past the debounce. No tolerance constant is needed.
- When the store can't keep that a ranking's moves ended, the tracker keeps them too, so memory and store agree. The next first choice tries again.
- The English fallback names roles as the Desktop does ("interface designer"), never the wire id.

## Keep doing
- Put an account in a chat message only when an event says work actually ran there, and take the model and role from that event.
- Feed the hub's real events through `signals()` and `decide()` in component tests. A hand-built `Signal` hid the missing `QUOTA_FELL_BACK` mapping.
