# Flow tooling: `tamma flow check` and `tamma flow engine`

Flow definitions live in Tam-ma/flows, not in this repository. This repository keeps what a
definition can name: the primitive actions, their code floors, and the engine version. Two
commands carry that to the flows repository's CI. Both run from a checkout or a release binary,
with no app, daemon, state root, home folder or network.

```
tamma flow engine --json
tamma flow check <folder>... [--against <folder|index>]... --json
```

With `--json`, stdout is exactly one JSON document. Building `tamma-cli` on Ubuntu needs Rust
and a C compiler (`build-essential`); no other system package.

## `tamma flow engine`

| Field | Meaning |
|---|---|
| `engineApiVersion` | The number `requires.engine` is compared with (`ENGINE_API_VERSION`). |
| `definitionSchema` | `version` (the definition format), `file`, and `schema` (the JSON Schema). |
| `catalog` | `flow-catalog.v1.json`: every action Tamma has, the ids of the built-in workflows, the levels, every trigger, and the engine version that introduced each feature. See [The catalog](#the-catalog). |

Each release attaches both files as `shared-flow.schema.json` and `flow-catalog.v1.json`, next
to the `tamma-cli-<platform>` archives. Readers ignore fields they do not know.

## The catalog

`actions` lists everything Tamma can do, not only what a definition can name. **Read `callable`:
only an entry with `callable: true` can be a step's `action`.** An entry without the field is
callable, because catalogs from before it listed steps only. Naming any other action is the
`action` finding, and the app's loader refuses the definition.

| Field of an action | Meaning |
|---|---|
| `id` | A step's action, or with `callable: false` an action in Tamma's action matrix. |
| `callable` | Whether a step can name it. `false` means that no flow step does this yet. |
| `title`, `description` | For someone building a flow. |
| `group` | `{id, title}`: what kind of action it is. |
| `level` | The automation level from which it runs on its own. This is the level Tamma ships with; Settings can change it for one action, `orc.resolve.ambiguity`. |
| `mutating` | Whether it changes something. For an action that is not a step, `false` only when the matrix marks it read-only. |
| `matrix_action` | Steps only: the matrix action whose level the step runs at. That action has no entry of its own. Two steps can share one. |
| `inputs`, `outcomes`, `floors`, `roles` | Steps only. Each property of `inputs` has a `description`. |

Tamma does it on its own if your automation level is at least the action's level; otherwise it
asks you first.

`levels` says that in words, as `{level, title, description}`, sorted from 0 to 101. Each entry
covers a range: every level from just after the previous entry's up to its own. To explain an
action, take the first entry whose `level` is at or above the action's.

| Entry | Covers | Title |
|---|---|---|
| 0 | 0 | Never asks |
| 75, the level Tamma suggests | 1 to 75 | Runs on its own at the suggested level |
| 100 | 76 to 100 | Asks first, unless you raise the level |
| 101 | 101 | Always asks |

`built_in` lists, sorted, the ids of the workflows built into Tamma, their other names included.
A definition can't use one of them: it is the `built_in` finding, and the app's loader refuses it
too. The list comes from the same table the engine looks a workflow up in. A catalog without the
field is from before it was added, and says nothing about which ids are taken.

## `tamma flow check`

Each folder holds `<id>/<major.minor.patch>.json`. Several folders are merged, and several
`--against` sources are merged too, so moving a flow between folders is not a change. An
`--against` source is a folder of the same shape, or a store index (signed, or its bare
payload). The index's signature is not verified here: the index only says which versions and
hashes were published. An index's `schema` must be `tamma.flow-index.v1`, in an envelope of
`tamma.signed-flow-index.v1` when it is signed. An empty folder is valid; a folder that does not
exist is an error. Files and folders whose name starts with a dot are ignored. Anything else in a
checked folder that is not `<id>/<major.minor.patch>.json`, a linked folder included, is a
`path` finding. In an `--against` folder it is an error (exit 2), because a folder of another
shape would otherwise read as nothing published. An empty folder inside one is ignored when its
name is a flow id, and counts as that same `path` finding or error when it is not (an empty
`shared/` means the path is one level too high).

| Exit code | Meaning |
|---|---|
| 0 | No findings |
| 1 | Findings |
| 2 | Wrong usage, or a folder or index that cannot be read |

`checked` lists `{id, version, sha256}` for every version that was read and went through every
check, including one with findings from those checks. A version skipped early (`path`, `size`,
`built_in`, `json`, `engine_too_new`, `schema`), or that the app cannot read at all (`unreadable`
with no `at`), is not in it.

`findings` lists `{code, flow, version, sha256, file, at, needs}`, leaving out fields that do not
apply. `at` is a JSON pointer; a missing field is named by the pointer it would have, unless
the pointer stops at a key above it (see below).

The app's loader runs the same checks on each definition it loads (all but `path`, `size`,
`duplicate`, `flow_range` and the version rules, which need the files around it), so it never
accepts what `check` refuses there. Its reasons name a problem and a pointer, never a value.
The loader also runs the step rules from #954 that `check` does not run yet: each step's
action fits how the flow runs (`repos.*` as its own run, `worktree.*` inline), at its level in
the shipped matrix; no action is a step twice; steps run in their actions' order; and an inline
flow names every worktree step. Those reasons name the step's id.

| Code | Found when | `needs` |
|---|---|---|
| `path` | A file is not at `<id>/<version>.json`, or its `id` or `version` says otherwise | |
| `size` | A file is over 4 MiB | `<=4194304` |
| `json` | A file is not JSON, or an object in it gives a key twice | |
| `engine_too_new` | `requires.engine` is above this engine; nothing after it is checked | `>=N` |
| `schema` | The definition does not match the format schema | |
| `action` | A step names an action this engine does not have | |
| `inputs` | A step's parameters do not match its action's inputs schema | |
| `floor` | A parameter asks for more than its code floor | `<=N` |
| `engine_too_low` | The definition uses a feature newer than the engine it declares | `>=N` |
| `built_in` | The id is a workflow's built into Tamma | |
| `trigger` | A trigger has a name nothing fires | `one of ...` |
| `outcome` | A trigger counts an outcome the last step never gives | |
| `flow_undeclared` | A step starts a flow that `requires.flows` does not list | |
| `flow_unused` | `requires.flows` lists a flow no step starts | |
| `flow_range` | A `requires.flows` range matches no version, checked or published | |
| `step_twice` | Two steps have one `stage_id` | |
| `refusal_route` | A `refusal_routes` target is not `continue`, `same_stage`, `person` or a step of the flow (a route cannot start a flow on this engine) | |
| `more` | The definition has more than the 50 problems listed | |
| `unreadable` | It matches the format but holds a value the app cannot read, such as a version number over 32 bits or `2.0` for a whole number | |
| `duplicate` | One flow id is in two checked folders | |
| `bump` | A version's number rises less than its change needs | `minor`, `major` |
| `below_newest` | A new version is below the newest published one | |
| `changed` | A published version's bytes are different | |
| `removed` | A published version is gone | |

### Output names no content

Output holds ids, versions, hashes, codes and pointers, never a definition's values. A schema
error is a code and a pointer, because a validator's own message can quote the value. A pointer
holds the names the format declares, indexes, and, once a definition matches the format, the
names of known triggers, the outcome names in `refusal_routes` and the flow ids in `requires.flows`. It stops before any other key,
because an author can write anything there.

### Version rules

A change needs at least:

- **major**: a step id gone, a kept step's action changed, kept steps reordered, or a trigger
  gone;
- **minor**: a step or trigger added, a higher `requires.engine`, or any change to
  `requires.flows` (a flow added or removed, or a range changed in either direction);
- **patch**: anything else.

### Triggers

`catalog.triggers` is a closed list: `project-added`, `project-opened`, `person-request`, and
the checkout triggers of inline flows, `workflow-checkout` and `thread-checkout` (#954). A
published version with a misspelled trigger would never start and could not be corrected, so a
name nothing fires is refused, by the check and by the app's loader. The change that adds a call
site adds its trigger, with the engine version it first appeared in, so `engine_too_low` covers
triggers too. One exception, on purpose: `workflow-checkout` is listed before anything fires it, because
the inline worktree flow names it; runs fire it from #954b. Until then a definition can name it
and pass, and it never starts.

### Flows that start flows

A step that starts a flow names it in its `flow` parameter, and the definition lists it with a
caret range:

```json
"requires": { "engine": ">=1", "flows": { "sample.other": "^1.0.0" } }
```

`^1.2` and `^1.2.0` match 1.2.0 up to, not including, 2.0.0. While the major is 0, the range
stops at the next minor.

## Floors

A parameter above its code floor is refused, by `tamma flow check` and by the app's loader; it is
never lowered silently. The primitive still applies its floors when it runs.
