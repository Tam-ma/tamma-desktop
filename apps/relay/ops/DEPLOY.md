# Relay Deployment (wrangler)

The relay deploys as one Worker (`tamma-relay`) with a SQLite-backed Durable Object class (`HostRelayDO`). Nothing account-specific is committed: [`wrangler.toml`](../wrangler.toml) is a template.

## Prerequisites

- A Cloudflare account with Workers and Durable Objects (SQLite backend) enabled.
- `wrangler` run on demand (`pnpm dlx wrangler@4 …`). It is not a workspace dependency, so CI stays hermetic and installs stay small.
- Credentials only from the environment: `CLOUDFLARE_API_TOKEN` (Workers Scripts:Edit) and `CLOUDFLARE_ACCOUNT_ID`.

## Staging, then production

```sh
cd apps/relay
pnpm typecheck && pnpm test && pnpm opacity:check   # same gates as CI
pnpm dlx wrangler@4 deploy --env staging            # tamma-relay-staging
# run the soak + packet-capture suites against staging, record results in
# docs/stories/epic-D7/story-D7-3/verification.md
pnpm dlx wrangler@4 deploy                          # production
```

Optional secrets and vars:

```sh
pnpm dlx wrangler@4 secret put PUSH_GATEWAY_TOKEN [--env staging]
```

`PUSH_GATEWAY_URL` and `RELAY_PUBLIC_ORIGIN` are plain vars. Set them in your own untracked override or with `--var`.

If you deploy with your own config file (`wrangler deploy -c <override>`), copy the `[observability.logs]` block with `invocation_logs = false` into it. Without it, Cloudflare logs every request, including client IP addresses, which the relay privacy statement promises not to keep.

## CI pipeline

[`relay-deploy.workflow.yml.example`](./relay-deploy.workflow.yml.example) is a ready-to-enable GitHub Actions workflow. It is manual-dispatch only, deploys staging first, and pulls credentials from repository secrets. To enable it, copy it to `.github/workflows/relay-deploy.yml`. It lives here so it never runs before an account exists.

## Observability

- Counters only. The host queries `{"t":"diag.query"}` over its socket and gets frame/byte/queue/wake counters plus gauges (`queue_depth`, `held_bytes`, `tombstones`, `db_bytes`, …).
- Worker logs carry only typed, counters-only fields (see `src/logger.ts`). No content, ids or ciphertext.
- The soak test's counters double as the cost-estimate input: hibernation keeps idle sockets free (pings are runtime auto-responses), and per-frame SQLite writes are bounded to the held row plus one counters row.

## Rollback

`pnpm dlx wrangler@4 rollback [--env staging]`. Durable Object storage survives rollbacks. Schema changes are additive (`CREATE … IF NOT EXISTS`).

## Automated deploys (current)

`.github/workflows/deploy-workers.yml` deploys to the Tamma Cloudflare account using the org secrets `CLOUDFLARE_API_TOKEN` / `CLOUDFLARE_ACCOUNT_ID`. It runs on every push to `main` that touches the relay or Lawh packages, and on manual dispatch. Each run:

1. Runs the relay and Lawh gates (typecheck, tests, opacity gate).
2. Deploys `tamma-relay-staging` and smoke-tests `GET /healthz`.
3. Deploys `tamma-relay` (production) and smoke-tests it.
4. Deploys hosted Lawh (`tamma-lawh-app` + `tamma-lawh-content`, R2 `tamma-lawh-blobs`, a shared generated `LAWH_SEED_HEX`) only when the variables `LAWH_APP_ORIGIN` and `LAWH_CONTENT_ORIGIN` are set. The two origins must be on different registrable hosts.
