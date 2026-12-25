# tamma-shell-reader

The desktop's own reading of an agent's `Bash` call, for the Tamma SaaS. Contract
`tamma-shell-reader/1`; the JSON schema is
[`contract/tamma-shell-reader-1.schema.json`](contract/tamma-shell-reader-1.schema.json).

It runs the desktop's code, not a copy of it:

- the action map and command map (`tamma_decide::matrix`)
- the Orchestrator's routing rules (`tamma_decide::orchestrator::route`), which the desktop's
  `tamma-providers::orchestrator_route` also calls
- the #587 judge prompt and reply classifier (`tamma_decide::orchestrator::judge`), which the
  desktop's `tamma-providers::orchestrator_judge` also calls
- the governance-command check (`tamma_decide::governance`)

It has no tokio, network, provider or database crate, and it writes nothing to disk.

## It never looks at its own computer

The SaaS runs the reader beside its API, not on the runner. Before the first request, the
reader takes the classifier offline (`tamma_decide::matrix::host_disk::go_offline`):

- every file lookup reports "not found"
- every environment lookup reports "not set"

Paths resolve as written against the request's `context`. A rule that needs a fact only the
runner's disk could give takes its fail-closed branch. This is the matrix's `when_unknown`: an
unknown remote or repository, a possibly-present hook or a staged secret all read as the
strictest case. The same goes for a `.git` that may already exist before `git init`.

curl and wget config files and `.netrc` are never looked up. A plain fetch such as
`curl -s https://example.com` reads as `web.fetch` (30) whatever any home folder holds. Only
credentials or a config the command names itself count: `curl --netrc`, `curl -K`,
`wget --config`.

The reader also reads every call as a step that may edit, and with no `run_root`
every call is out of scope and goes to the person.

## Protocol

`tamma-shell-reader serve` reads JSON lines on stdin and answers each one in order on stdout,
one line per answer, flushed after each. Logs go to stderr only, and the reader exits 0 on EOF.
It expects an environment that holds only `PATH` and `LANG`.

1. **Ready line.** First comes `{"ready":true,"protocol":1,"reader":"<version>"}`.
2. **Ids.** Every request has an `id`: a non-empty string of at most 64 characters. Its answer
   echoes it.
3. **Operations.**
   - `read`: the call's action, its level, its parts, and the `routing_kind` the desktop's
     router gives it (`always_ask`, `unclear`, `unseeable_value` or `null`).
     A program the command map does not list is `always_ask`: the person answers, and the
     model is never asked, as on the desktop (#1100, from 0.1.71; before it, `unclear`).
     `judge_prompt` answers such a call `not_unclear`, and `judge_reply` answers it
     `escalated` whatever the reply says.
   - `judge_prompt`: the #587 prompt for a call the router sends to the model at `dial`. If the
     model is not shown the call, the answer instead gives `to_person` (`not_unclear`,
     `too_large`, `withheld` or `unseeable_value`).
   - `judge_reply`: the engine's reading of the model's reply. The `outcome` is one of
     `allowed`, `escalated`, `unmapped`, `cannot_map`, `unreadable` or `unseeable_value`. An
     `allowed` answer always names at least one action, and every level in it is at most `dial`.
4. **Bounds.**

   | Item | Limit |
   | --- | --- |
   | A line | 262144 bytes |
   | A `reply` | 65536 bytes |
   | A prompt | 131072 bytes |
   | A context path | 4096 bytes, absolute, with no NUL |

   A line or reply over its limit is answered `too_large`. A prompt over its limit is answered
   `to_person: "too_large"`.
5. **Errors.** The error codes form a closed set: `bad_request`, `too_large`, `internal` and
   `unsupported_op`. If a `read` panics, the answer fails closed as `unknown` at 101.
6. **Answers.** Answers carry names and codes only: action ids, levels, program names and
   closed reason codes. They never carry a path, host, file content or environment value.
7. **Budgets.** Tests in `tests/serve.rs` check these:

   | Step | Budget |
   | --- | --- |
   | Start to the ready line | ≤ 3 s |
   | `read` | ≤ 100 ms |
   | `judge_prompt` and `judge_reply` | ≤ 1 s each |

## Release assets

Each release tag `v<version>` publishes the following. `<version>` has no leading `v`.

| Asset | Contents |
| --- | --- |
| `tamma-shell-reader-<version>-linux-x64.tar.gz` | The static musl binary `tamma-shell-reader` (`x86_64-unknown-linux-musl`), at the top level of the archive. |
| `tamma-shell-reader-<version>-linux-x64.tar.gz.sha256` | The SHA-256 of the archive, in `sha256sum` format. |
| `tamma-shell-reader-<version>-linux-x64.bin.sha256` | The SHA-256 of the extracted `tamma-shell-reader` binary, in `sha256sum` format. |

All three files also appear in the release's `SHA256SUMS.txt`. The SaaS `shell-reader.lock`
pins both hashes.

## Tests

```sh
cargo test -p tamma-shell-reader
# against a built binary, as CI does with the static release build:
TAMMA_SHELL_READER_BIN=$PWD/target/x86_64-unknown-linux-musl/release/tamma-shell-reader \
  cargo test -p tamma-shell-reader --test serve
```
