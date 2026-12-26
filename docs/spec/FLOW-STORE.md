# The flow store on this computer

Desktop ships no shared flow. It reads the published ones from a signed store. The store's own
contract (layout, signature, who may publish) is `docs/STORE.md` in Tam-ma/flows. This page says
what Desktop does with it. Code: `tamma_workflows::flow_store` (trust, choice, files) and
`tammad::flow_store` (fetching).

## Where it reads

`https://flows.tamma.dev/production/`. `TAMMA_FLOWS_URL` names another store for development: an
https address, or the full path of a folder, whose last part is `production` or `staging`. Plain
http is taken only for this computer's own address, `127.0.0.1` or `[::1]`, never for a name such
as `localhost`, which is looked up. The built-in keys (`crates/tamma-workflows/flows/keys.json`, a
copy of the flows repository's) must have signed it, wherever it is.

A request carries no account and no identifier. Its headers are `Host`, `Accept: */*`, a
`User-Agent` with the app's name and version, and for the index `If-None-Match` with the ETag it
last got. Redirects are not followed. The computer's proxy settings (`HTTPS_PROXY` and the like)
apply: the connection then goes to the proxy, and the secure connection still ends at the store's
host.

Only one well-formed ETag (`"…"` or `W/"…"`, at most 256 bytes) is kept or sent, also when it is
read back from disk: a `*` would match every index, so no new one would ever come. A 4xx answer
to a request with an ETag drops it, and the next check asks without one.

## When it reads

The saved flows are set before the workflows recover, so neither an app start nor a run ever
waits for the network. The daemon checks the index when it starts, then every 60 to 70 minutes.
After a failed check it tries again in a minute, then in twice the time, up to an hour. The
versions new runs need are fetched right after the index, not when a run first needs one. These
times count only while the computer is awake: after a sleep the rest of the wait still runs.

At shutdown the checks stop, and a write that is running is waited for like the rest of the
daemon's work, before another daemon may use the folder.

One request takes 30 seconds at most, its body included. A failed check is logged with its kind
(not found by DNS, refused, no TLS, timed out, or the HTTP status), never with an address. Only
an error of the TLS library itself counts as no TLS; a malformed body is another failure. A file
larger than its limit (1 MiB for the index, 4 MiB for a version) is refused as soon as more than
that has come, without reading the rest.

Each request is recorded as `ACT.WEB.REQUESTED` (host, purpose and how it ended; no path), each
file written or deleted as `ACT.STATE.WRITTEN` or `ACT.STATE.REMOVED`
([ACT-EVENTS.md](ACT-EVENTS.md)). An hourly check that finds nothing new is one such event. A
file to delete that is not there is no act.
`ORC.FLOWS.RECOVERED` says that a flow can run again after the person was told that none could.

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
| `index.json` is damaged | After a start, no flows until the next good check; while the daemon runs, the flows it loaded stay. The `seq` floor holds |
| More than eight signatures | Only the first eight are looked at |
| The ETag cannot be saved | The index is taken; the next check asks without one |
| One flow's entry in the index is not usable | That flow is off |
| An entry's `enabled` is there and is not a JSON boolean | The entry is not usable, and its switch cannot be read (`switch_unreadable`): `adl.coding` and `adl.debug` are held as off on it |

## Turned off in the store

Each flow's entry carries `enabled`, a JSON boolean for the whole flow (not per version). The
store always writes it; an entry without one counts as on. Other keys an entry gains later are
not read. (Lite packs list `workflows.<id>.enabled`; the Desktop index has no `workflows`.)

A flow that is `false` is turned off. That is not broken: its version is still chosen,
downloaded and kept, so:

- No new run of it starts. `workflow.shared.run` answers `skipped: true`, `reason:
  "flow_turned_off"`, `turned_off` naming the flow, and `why` (`turned off in the flow store`).
- A start is refused the same way, before any step runs, when any flow in its `requires.flows`
  tree is off, at any depth; `turned_off` names that flow, and `why` says a flow it starts is
  turned off without naming it. Flows that start each other never load (a
  flow starts at most one other, and a cycle through it is refused), and the walk goes at most `tamma_core::MAX_WORKFLOW_DEPTH` (3) levels
  down, the depth a run may start child runs to; a deeper tree answers
  `reason: "flow_too_deep"`.
- Runs already going finish on the version they started with, and resume after a restart.
- A step that starts a flow turned off after its run started (`load.leftovers`) refuses with
  `reason: "flow_turned_off"`, as one whose definition did not load refuses with
  `flow_disabled`.
- `workflow.list` lists it under `unavailable` with `reason` (`flow_turned_off`, `flow_too_deep`,
  or `flow_disabled` for a broken one) and a plain `text`, never under `definitions`.
- A person's start of a flow the store may still bring is kept until it comes; one the index
  lists as off (it, or a flow it starts) is not kept, even while its file downloads: it is
  refused as above. A start kept before that ends without a run when its flow is known to be
  off, and its project's chat says why: `flows.held_turned_off` (switched off in the flow
  store) or `flows.held_too_deep`, never that the store no longer offers it.
- Turned on again, the next start runs it.
- The load gate keeps reading its limits from the check flow while that flow is off: off
  refuses new check runs, never the check itself. A hold still starts the check's stop flow
  (`stop_on_hold`, its `load.leftovers` step with `heavy-hold` in `stop_on`): only that stop
  flow's own switch, or a flow it starts, stops it.
- A run that ended with its stop flow (`project.processes.stop`) off, or nested too deep,
  stops nothing it left, and says so (`FLOW.UNAVAILABLE`, `reason: "flow_turned_off"` or
  `"flow_too_deep"`), as one with no stop flow does.

### Coding and debug (`adl.coding`, `adl.debug`)

Off means off for these too, and for the whole tree a run needs, as a shared flow's start
walks `requires.flows`. A coding run can hand off to debug, so coding's tree holds both
`adl.coding` and `adl.debug` (and what a store definition of either starts); debug's holds
`adl.debug`. A new local run while a flow of its tree is turned off is refused
(`DEVRUN.FLOW.TURNED_OFF`, with `flow_id` naming the flow that is off). A tree nested deeper
than a start may go (`flow_too_deep`) is held as off too, named by the flow whose start it
refuses: it fails closed. The built-in path does not run in its place.

- The work run that asked for it waits: status `waiting`, escalation
  `{"flow_off": {"run": "coding" | "debug", "flow_id"}}` (`flow_id` names the flow that is off),
  and `WORKFLOW.RUN.WAITING` with `gate: "flow_off"`, `run` (the kind of run it waits to
  start), `bookmark_id` naming the flow that is off, `reason: "flow_turned_off"` and a plain
  `message`: coding's or debugging's, after the run it waits to start, whichever flow of its
  tree is off (coding work waiting because debug is off reads that coding is off). Desktop shows
  the same line on the run, in the person's language, with Cancel. The same text goes to its
  chat thread as a `run.paused` note: the work is switched off at the moment and the request is
  kept. It is neither done nor failed. While Tamma ends the wait by itself, the run reads as
  working, never "Waiting on you": the person can only cancel it. When only a restart of Tamma
  ends it (`flow_store_address_unusable`, `flow_store_client_unusable`), or the app does not
  know the reason, the project, the sidebar and the Overview say it waits on them.
- The request lives in that work run, also across a restart. It goes on by itself
  (`WORKFLOW.RUN.RESUMED`, `resumed_by: "flow_on"`) once its whole tree is on again, or once a
  new run of its kind would start on Tamma AI instead (signed in: there this store has no say),
  and starts its coding or debug run then. That is checked on every publish of the flows (each
  store check, and the daemon's start once its saved index is loaded), on every drive of the
  waiting run (a person's restart, a recovery after a daemon start), on each sign-in to Tamma
  AI (`brain.auth.set_session`, `brain.auth.enroll_test_seat`, a `brain.login.status` that
  answers `completed`; never one still pending), and once more right after the wait is written.
- It fails closed. With a flow store in use but no index of it readable (none saved, a damaged
  one, one signed by a key this app no longer trusts, an address or HTTP client it cannot use),
  whether the tree is on again is not known, so the work stays waiting: its escalation gains
  `"store": "<reason>"`, and it says so once (`WORKFLOW.RUN.WAITING` and a `run.paused` note).
  With `reason: "flow_store_unreadable"` the line says the store cannot be read and Tamma keeps
  trying. A store Tamma never asks in this session says what would end the wait instead:
  `flow_store_address_unusable` (the address it was started with, `TAMMA_FLOWS_URL`, can't be
  used: start it with a usable one; there is no Settings field for it) and
  `flow_store_client_unusable` (no HTTP client: restart). The person can cancel in each case. The last good index saved on this computer is used first, with no network, so
  that holds only when there is none. Tamma keeps checking on its own (at start, then about
  every hour, sooner after a failure, and sooner when a connection comes back: at once after a good check, and after a failed
  one no sooner than the first retry, 60 s after it), and the first check that reads an index publishes it
  and releases the work if its tree is on, with no restart or click; an index with the flow
  still off says that again. Each time why it waits changes, the wait records the flow of its
  tree that holds it now (`flow_off.flow_id`; one the store's index can't be read for keeps the
  last) and its `WORKFLOW.RUN.WAITING` names it as `bookmark_id`. When another flow of its tree
  holds it for the same reason, `flow_off.flow_id` is updated to it and nothing is said again. A sign-in to Tamma AI that happened, or hosted Lawh online
  again, is such a connection back. An address or client the app cannot use is never fetched: there Cancel, or a
  restart that can read the store, ends the wait. With no flow store in use at all, nothing can be
  off, and the work goes on.
- Only work already waiting fails closed. A new start with no readable index is not refused:
  it runs as it always did. A flow whose entry is gone, or broken
  with no `enabled` or with `"enabled": true`, is on: the built-in path runs. One whose switch
  cannot be read, for `adl.coding` or `adl.debug`, is held as off (see below). The person can also cancel it: a
  cancelled run stays cancelled when the flow comes back on.
- Only a new run is refused: the run a stage attempt already started (a crash between starting
  it and recording it) is found and goes on.
- A continuation (one a person's escalation answer asked for, or an automatic one) keeps what
  it decided with the stage (`<key>_continuation`) before it waits. When it goes on, it uses
  that, asks nothing again and counts nothing twice.
- A person who restarts the work while its tree is still off, or a recovery drive after a
  daemon restart, leaves it waiting: no step runs. The work waits on the same request, with no
  second wait event or note.
- A run already going finishes, and a debug hand-off inside a coding run already going is
  part of that run.
- A stage whose prompt is still downloading waits for it first (`PROMPT.DOWNLOADING`): no
  run is asked for yet, so nothing is said of the switch. Once the prompt is here, the start
  meets the switch and the work waits on `flow_off` as above, until the flow is on. In the
  other order (the switch first, then a prompt a coding stage needs starts downloading), the
  work waits on the switch, and once the flow is on it waits for the prompt; a restart between
  the two keeps the switch's wait as it was, said once.
- With no entry for these ids, no `enabled` in it, or one broken in another way, the built-in
  path runs as before. An explicit JSON `false` refuses. `enabled` is read before anything else
  in an entry: an entry that says `false` stays off however broken the rest of it is (its
  `active` not listed, a path that is not the contract's, versions that fail to load). It is
  listed as broken and stays off, so new work is still refused and never falls back to the
  built-in path.
- A switch that is there but is not a JSON boolean (the string `"false"`, `"yes"`, `0`,
  `null`, an object) cannot be read. The entry is broken, which keeps any other flow off, and
  `adl.coding` and `adl.debug` are held as off on it too (fail closed): a new run is refused
  (`DEVRUN.FLOW.TURNED_OFF` with `reason: "flow_switch_unreadable"`), and work waits on the
  same `flow_off` wait, with the request kept and the escalation's `store` set to
  `flow_switch_unreadable`. `WORKFLOW.RUN.WAITING` carries that `reason`, and its `message`
  and `run.paused` note say Tamma can't read whether coding (or debugging) is switched on in
  its flow store, never that anyone turned it off. The work goes on by itself once the store
  publishes a valid `true` (or drops the switch, or the entry).
- A run on Tamma AI follows Tamma AI's own index, not this one. Tamma AI work whose debug hunt
  the server named starts it on this computer; while not signed in that is a local run, and
  with a flow of its tree off it waits on `flow_off` as local work does, starting the hunt
  again once it may.

## Which version runs

The newest one not above `active` whose every `requires` in the index is met and that loads (the
checks of [FLOW-TOOLING.md](FLOW-TOOLING.md)). A file that is not UTF-8 does not load. One that fails either is passed over for the next
older one, and logged once. If none is left, the flow is off; that is logged once too.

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
| `flow_turned_off` | The store turned it, or a flow it starts, off ([above](#turned-off-in-the-store)) |
| `flow_too_deep` | The flows it starts nest more than 3 levels down |

A failed check goes to the log only. With no flow to run at all, the Orchestrator also says why,
in the chat the person last used. Each message is said once, also across restarts, until a check
finds a flow that can run; after that it is said again when it is true again:

| Message | When |
|---|---|
| `flows.missing` | There is no index, or a flow is still to be downloaded |
| `flows.unusable` | The flows are here and this version of Tamma can run none, because it is too old or their entries in the index are not usable |

A store that lists no flows is neither.
