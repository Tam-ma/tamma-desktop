# The flow store on this computer

Desktop ships no shared flow. It reads the published ones from a signed store. The store's own
contract (layout, signature, who may publish) is `docs/STORE.md` in Tam-ma/flows. This page says
what Desktop does with it. Code: `tamma_workflows::flow_store` (trust, choice, files) and
`tammad::flow_store` (fetching).

## Where it reads

`https://flows.tamma.dev/production/`. `TAMMA_FLOWS_URL` names another store for development: an
https address, or the full path of a folder, whose last part is `production` or `staging`. The
built-in keys (`crates/tamma-workflows/flows/keys.json`, a copy of the flows repository's) must
have signed it, wherever it is.

A request carries no account and no identifier. It has a `User-Agent` with the app's name and
version, and for the index the ETag it last got. Redirects are not followed.

## When it reads

The saved flows are set before the workflows recover, so neither an app start nor a run ever
waits for the network. The daemon checks the index when it starts, then every 60 to 70 minutes.
After a failed check it tries again in a minute, then in twice the time, up to an hour. The
versions new runs need are fetched right after the index, not when a run first needs one.

## What it keeps

`TAMMA_HOME/flows/<hash of the address>/`:

| File | Holds |
|---|---|
| `trusted.json` | The highest `seq` ever trusted and that payload's sha256. Written first |
| `index.json` | The signed index in use, as fetched |
| `index.etag.json` | Its ETag, with the sha256 of the index it belongs to |
| `flows/<id>/<version>.json` | Versions |

After a good check, a version file is deleted unless the choice read it or an unfinished run
started with it.

| Case | What happens |
|---|---|
| A fetched index is too large, not signed by a built-in key, for another target or channel, older than the trusted `seq`, or the same `seq` with other content | Refused; the saved one stays |
| The store cannot be reached, or answers anything but 200 or 304 (a 404 too) | The same |
| `index.json` has a lower `seq` than `trusted.json` (a crash between the two writes) | It loads: it was trusted before |
| `trusted.json` is missing or damaged | The saved index's own `seq` and sha256 count |
| `index.json` is damaged | No flows until the next good check; the `seq` floor holds |
| One flow's entry in the index is not usable | That flow is off |

## Which version runs

The newest one not above `active` whose every `requires` in the index is met and that loads (the
checks of [FLOW-TOOLING.md](FLOW-TOOLING.md)). One that fails either is passed over for the next
older one, and logged once. If none is left, the flow is off.

A version that is not here yet, or whose bytes are not the ones the index lists, is not passed
over: its flow waits for the next download, and the other flows are not affected.

File hashes are checked when the set is loaded: at start and on every check. Runs start from that
verified copy in memory, so a file changed on disk is found at the next load or check, not when a
run starts, and never reaches a run.

A run keeps its steps, and the version and sha256 it started with. A version that lists flows in
`requires.flows` does not load yet, because no action starts one.

## What a start without a flow answers

`workflow.shared.run` answers `skipped: true` with a `reason`:

| `reason` | Meaning |
|---|---|
| `flows_not_fetched` | No usable index on this computer |
| `flow_downloading` | The version to run is not here yet |
| `flow_unavailable` | The store has no such flow |

A failed check goes to the log only. The exception is a computer with no flow at all: the
Orchestrator says once, in the chat the person last used, that it could not download them.
