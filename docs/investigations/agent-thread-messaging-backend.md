# Agent thread messaging backend investigation

| Existing integration point | Implementation plan |
|---|---|
| crates/tamma-threads/src/db.rs:93 and :302 | Upgrade version 1 atomically, default old rows to user, index sender history, revoke tokens when attempts leave running state. |
| crates/tamma-threads/src/tree.rs:768 and :816 | Resolve identity and enforce scope, rate and depth in the insertion transaction. Add provenance to delivery events and sender timeline. |
| crates/tamma-threads/src/tree.rs:1240 and :1877 | Wrap consumed peer messages, compute depth from consumed messages, mint a 32-byte random token and store its digest. |
| crates/tamma-threads/src/tree.rs:2020 | Include provenance in detail. Use a bounded merged transcript query for pagination. |
| crates/tamma-threads/src/service.rs:248 and :377 | Dispatch transcript and wait. Notify a condition variable after commit while holding the predicate mutex. |
| crates/tammad/src/ipc/threads.rs:38 and :100 | Reuse daemon governance and blocking dispatch. |
| crates/tamma-threads/src/config/mod.rs:30 | Register agents and ship messaging defaults in the built-in catalog. |
| crates/tammad/src/daemon.rs:113 and :278, crates/tamma-threads/src/providers.rs:179, crates/tamma-providers/src/hub.rs:2221 | Override the daemon MCP server for one turn through the driver request. |
| crates/tamma-providers/src/mcp_config.rs:37 and :96 | Reuse server validation and private config lifecycle. |
| crates/tamma-mcp/src/lib.rs:106, :209, :267, :449 and :540 | Gate tools by profile and credential, validate bounds, forward the credential privately and extend the wait deadline. |
| crates/tamma-cli/src/cli.rs:293 and crates/tamma-cli/src/ops.rs:379 | Add send and wait, preserve plural CLI spelling and accept singular. |

## Transport decisions

Codex exec builds command-line MCP environment overrides in `crates/tamma-providers/src/drivers/codex.rs:1649`. The hub writes the credential-bearing spec to the private run directory, and passes its path as `TAMMA_AGENT_CONFIG`. The MCP server reads the token from that file. This also keeps the token out of OpenCode's launch environment. The file guard covers one provider dispatch, including failure and failover.

Cursor's print transport and Gemini's stream-json transport originally omitted MCP settings in `crates/tamma-providers/src/drivers/extra_harnesses.rs:1459`. Thread turns use Cursor's ACP session MCP configuration and Gemini's system-defaults file. Existing CLI account credentials and system policy continue to apply. [Cursor ACP](https://cursor.com/docs/cli/acp) · [Gemini configuration](https://geminicli.com/docs/reference/configuration/)

The governance catalog validates namespaced keys in `crates/tamma-workflows/src/governance.rs:58`. The thread runtime asks for `thread.agent_message.cross_project`. The daemon adapter resolves the corresponding `agent-action:thread.agent_message.cross_project` descriptor in the Action Catalog.
