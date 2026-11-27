# Epic D1: CLI Mode Parity, Local Migration & Seamless Daemon Handoff

## Overview

Epic D1 turns the existing terminal-first Tamma experience into a thin, reliable client of TammaDesktop's native `tammad`. It preserves the commands, layered configuration, Ink interactions, dry-run behavior, and scripting contracts that users already know, while ensuring that execution and state belong to the same daemon used by Desktop and Mobile.

The epic also provides the safe migration path from legacy Tamma single-user installations. A signed `tamma-local-export-v1.tar.gz` can be imported repeatedly without duplicating events or documents, raw secrets are deliberately re-authorized into the OS keychain, and historical lineage remains queryable.

Finally, D1 makes the two local surfaces peers rather than separate products. `/desktop` and Desktop's **Open in terminal** attach to the exact same workflow, stream, worktree, decisions, and provider session. Closing either surface detaches the presentation without losing work.

## Design principles

- **One state root, one daemon, one SQLite writer.** All local surfaces resolve `TAMMA_HOME` and connect to `tammad`; the CLI never starts a shadow engine.
- **Parity is characterized, not remembered.** Golden command/config/TUI tests protect existing behavior while implementation moves behind IPC.
- **Execution survives clients.** Detach and stop are different operations with explicit names and events.
- **Mutations are idempotent.** Every command that changes state carries a command receipt and is safe to retry after reconnect.
- **Imports preserve history.** Stable source identifiers and checksums map legacy events, documents, conventions, workflows, budgets, prompt overrides, and action policies without rewriting lineage.
- **Secrets move by re-authorization, not archive extraction.** Archives contain metadata and secret references, never reusable raw credentials.
- **Governance stays in the daemon.** CLI convenience cannot lower autonomy floors, bypass always-escalate actions, or turn replay into execution.
- **Handoff changes presentation only.** Workflow ID, document lineage, event sequence, worktree, provider continuity, and pending decisions remain intact.

## Stories

| Story | Title | Priority | Status | Est. Effort |
|---|---|---|---|---|
| D1-1 | [CLI Package Extraction & Daemon Auto-Bootstrap](./story-D1-1/D1-1-cli-package-extraction-and-daemon-auto-bootstrap.md) | P0 | drafted | 5–7 days |
| D1-2 | [Interactive TUI & Headless Service Parity](./story-D1-2/D1-2-interactive-tui-and-headless-service-parity.md) | P0 | drafted | 6–8 days |
| D1-3 | [Legacy Tamma Single-User State Importer](./story-D1-3/D1-3-legacy-tamma-single-user-state-importer.md) | P0 | drafted | 6–8 days |
| D1-4 | [CLI Inbox, Dial, Accounts, Cost & Pair Commands](./story-D1-4/D1-4-cli-inbox-dial-accounts-cost-and-pair-commands.md) | P1 | drafted | 5–7 days |
| D1-5 | [Bidirectional CLI↔Desktop Live Handoff](./story-D1-5/D1-5-bidirectional-cli-desktop-live-handoff.md) | P1 | drafted | 6–8 days |

**Total estimated effort:** 28–38 days.

## Dependency flow

```text
D2 daemon / IPC / store / worktrees ──► D1-1 package + bootstrap ──► D1-2 parity
                                         │                            │
D3 accounts / quotas / failover ─────────┼────────────────────────────┼──► D1-4 commands
Tamma 47-2 signed local export ──────────┘                            │
                                                                      ▼
                                                            D1-5 live CLI↔Desktop handoff
                                                                      │
                                                            D5 native shell + D7 pairing
```

D1-3 depends on D1-1's canonical store access and on the Tamma SaaS exporter contract, not on a direct PostgreSQL connection. D1-5 depends on D1-2 and the Desktop single-instance/deep-link integration from D5-1. D1-4 consumes canonical D3/D4/D7 services rather than implementing separate CLI-only policy, quota, or pairing models.

## Primary design reference

[CLI Mode & CLI↔Desktop Handoff Design](../../design/CLI-MODE-AND-HANDOFF-DESIGN.md)

## Epic-level acceptance evidence

The epic is complete when:

1. A cold `tamma start -i` auto-starts one compatible daemon and runs issue selection, planning, approval, implementation, and PR monitoring with legacy-visible behavior.
2. Existing layered config fixtures produce the same effective values and provenance; no secrets appear in stdout, stderr, events, or logs.
3. Importing the same valid legacy export twice produces identical database counts and source mappings; tampering fails before a committed final state.
4. All new commands have stable human and JSON output, documented exit codes, and daemon-side authorization.
5. A workflow can move terminal → Desktop → terminal during streaming and while awaiting a decision without a new workflow, repeated turn, lost event, or resolved-decision race.
6. Tests pass on macOS, Windows, and Linux, including socket/named-pipe bootstrap, concurrent startup, disconnect/reconnect, and process detachment.
