#!/usr/bin/env bash
# Smoke-tests a deployed Worker on the account's workers.dev subdomain: GET /healthz must be 200.
# Usage: worker-smoke.sh <worker-name>   (needs CLOUDFLARE_API_TOKEN / CLOUDFLARE_ACCOUNT_ID)
set -euo pipefail
name="$1"
sub=$(curl -fsS -H "Authorization: Bearer $CLOUDFLARE_API_TOKEN" \
  "https://api.cloudflare.com/client/v4/accounts/$CLOUDFLARE_ACCOUNT_ID/workers/subdomain" \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>process.stdout.write(JSON.parse(s).result.subdomain))')
url="https://$name.$sub.workers.dev/healthz"
# A new workers.dev hostname can 404 for a minute after the first deploy: poll for up to ~3 min.
code=000
for _ in $(seq 1 36); do
  code=$(curl -s -o /dev/null -w '%{http_code}' -m 10 "$url" || true)
  [ "$code" = 200 ] && break
  sleep 5
done
echo "GET $url -> $code"
echo "### $name: \`$url\` → $code" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
[ "$code" = 200 ]
