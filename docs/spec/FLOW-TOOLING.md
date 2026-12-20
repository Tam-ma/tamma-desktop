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
| `catalog` | `flow-catalog.v1.json`: every action with its inputs schema, outcomes, level and floors, and the engine version that introduced each feature. |

Each release attaches both files as `shared-flow.schema.json` and `flow-catalog.v1.json`, next
to the `tamma-cli-<platform>` archives. Readers ignore fields they do not know.

## `tamma flow check`

Each folder holds `<id>/<major.minor.patch>.json`. Several folders are merged, and several
`--against` sources are merged too, so moving a flow between folders is not a change. An
`--against` source is a folder of the same shape, or a store index (signed, or its bare
payload). The index's signature is not verified here: the index only says which versions and
hashes were published. An empty folder is valid; a folder that does not exist is an error. Files
and folders whose name starts with a dot are ignored.

| Exit code | Meaning |
|---|---|
| 0 | No findings |
| 1 | Findings |
| 2 | Wrong usage, or a folder or index that cannot be read |

`checked` lists `{id, version, sha256}` for every version that was read and went through every
check, including one with findings from those checks. A version skipped early (`path`, `size`,
`json`, `engine_too_new`, `schema`) is not in it.

`findings` lists `{code, flow, version, sha256, file, at, needs}`, leaving out fields that do not
apply. `at` is a JSON pointer.

| Code | Found when | `needs` |
|---|---|---|
| `path` | A file is not at `<id>/<version>.json`, or its `id` or `version` says otherwise | |
| `size` | A file is over 4 MiB | `<=4194304` |
| `json` | A file is not JSON | |
| `engine_too_new` | `requires.engine` is above this engine; nothing after it is checked | `>=N` |
| `schema` | The definition does not match the format schema | |
| `action` | A step names an action this engine does not have | |
| `inputs` | A step's parameters do not match its action's inputs schema | |
| `floor` | A parameter asks for more than its code floor | `<=N` |
| `engine_too_low` | The definition uses a feature newer than the engine it declares | `>=N` |
| `outcome` | A trigger counts an outcome the last step never gives | |
| `flow_undeclared` | A step starts a flow that `requires.flows` does not list | |
| `flow_unused` | `requires.flows` lists a flow no step starts | |
| `flow_range` | A `requires.flows` range matches no version, checked or published | |
| `loader` | The app's loader refuses the definition for another reason | |
| `duplicate` | One flow id is in two checked folders | |
| `bump` | A version's number rises less than its change needs | `minor`, `major` |
| `below_newest` | A new version is below the newest published one | |
| `changed` | A published version's bytes are different | |
| `removed` | A published version is gone | |

### Output names no content

Output holds ids, versions, hashes, codes and pointers, never a definition's values. A schema
error is a code and a pointer, because a validator's own message can quote the value. A pointer
stops before a key the schema does not declare, because an author can write anything there.

### Version rules

A change needs at least:

- **major**: a step id gone, a kept step's action changed, kept steps reordered, or a trigger
  gone;
- **minor**: a step or trigger added, a higher `requires.engine`, or any change to
  `requires.flows`;
- **patch**: anything else.

### Flows that start flows

A step that starts a flow names it in its `flow` parameter, and the definition lists it with a
caret range:

```json
"requires": { "engine": ">=2", "flows": { "sample.other": "^1.0.0" } }
```

`^1.2` and `^1.2.0` match 1.2.0 up to, not including, 2.0.0. While the major is 0, the range
stops at the next minor.

## Floors

A parameter above its code floor is refused, by `tamma flow check` and by the app's loader; it is
never lowered silently. The primitive still applies its floors when it runs.
