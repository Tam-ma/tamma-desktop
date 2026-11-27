# Story D3-2: Subscription CLI and ACP Driver Adapters

Status: drafted

## User Story

As a **developer using subscriptions and BYOK models**,  
I want one capability-aware execution interface across supported providers,  
So that I can select the right account and retain supported native runtime controls in the same workflow.

## Priority

P0 — Routing and quota failover depend on reliable provider protocol and error contracts

## Scope

ProviderAdapter capability trait, CLI and ACP adapters, direct API and local inference interfaces, conformance fixtures and explicit setup/health separation.

## Architectural Context

Installed tools vary in supported native resume, rollback, model scopes and how approval or question prompts are answered. [Multi-account providers and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Acceptance Criteria

1. **Unified adapter and stream semantics.** One daemon dispatch path negotiates capabilities, streams ordered typed updates, exposes failures, and cancels through a provider adapter. Unsupported requests create no native turn.

2. **Claude Code, Codex and Antigravity.** Supported versions start and complete a structured turn with model selection and isolated auth. Supported native resume retains session identity. Unsupported rollback is reported before worktree changes.

3. **ACP registry.** Kimi Code and GLM Agent run through separate registered instances with ACP initialization, session handling and typed error or unsupported responses. Invalid registry artifacts fail before spawn.

4. **Additional local CLI drivers.** OpenCode, Cursor CLI, Gemini CLI and Pi complete a supported structured execution fixture with capabilities correct for the installed protocol version.

5. **API/BYOK and local inference.** A configured direct API or OpenRouter instance streams results and normalized usage. Ollama and compatible LM Studio adapters work with configured local endpoints and model capability reporting.

6. **Quiet health and setup.** Background health starts no model session, hooks, login browser, or paid turn. Setup/catalog actions and blocking vs asynchronous responses use documented authorized entry points.

## Technical Notes

Pin fixture versions with each adapter. Publish supported and unsupported feature behavior in the projected capability matrix. Follow vendor-sanctioned runtime and account methods.

## Dependencies

- [D3-1](../story-D3-1/D3-1-multi-account-provider-instance-registry-and-isolation.md) — Instance credentials, environment context and binary leases
- [D2-5](../../epic-D2/story-D2-5/D2-5-supervised-ts-engine-bridge-and-hot-path-contracts.md) — Private worker protocol for SDK-backed adapters

## Estimated Effort

12–16 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
