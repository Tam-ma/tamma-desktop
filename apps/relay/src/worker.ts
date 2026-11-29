/**
 * Deployable Worker entry (`wrangler.toml` → `main`). Re-exports the reusable
 * relay core from `@tamma/saqr-relay`: the default export is the ingress
 * Worker and `HostRelayDO` the per-host Durable Object class binding.
 */
export { default, HostRelayDO, ALLOWLIST_GENERATION_HEADER, handleRequest } from "@tamma/saqr-relay/worker";
