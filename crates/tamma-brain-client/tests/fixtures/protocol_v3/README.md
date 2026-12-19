# Protocol v3 wire fixtures (D14-1)

One JSON body per v3 DTO, shared byte-for-byte by Desktop (`tamma-brain-client`) and Elsa
(`BrainCellDtos.cs`), and to be shared with TammaBrain (`tamma-brain-protocol`), which has no
parity test yet. Each side parses every file in this folder and writes it back; the result
must equal the file (as JSON values).

`invalid/` holds bodies every side must refuse: an `autonomy_dial` of 101 or 255 (never
clamped), a `fire` without a `client_request_id` or with `pull_facts` on the wrong trigger,
and closed fact structs with an unknown or missing field.

Edit these files in one place and copy them to the other two repositories unchanged.

Two known differences, both read the same on every side:

- A receipt's empty `documents` list: the gateway and Elsa always write it, Desktop leaves it
  out. Parity tests treat `"documents": []` as absent.
- Some bodies exist only on the gateway's public API (`start_run_*`, `next_step_response_v3`,
  `cancel_run_request_v3`, `intervene_response`: the public decision carries the gateway's
  `step_seq`). Elsa sees their internal forms, so its parity test skips them by name.
