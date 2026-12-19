# Protocol v3 wire fixtures (D14-1)

One JSON body per v3 DTO, shared byte-for-byte by Desktop (`tamma-brain-client`),
TammaBrain (`tamma-brain-protocol`) and Elsa (`BrainCellDtos.cs`). Each side parses every
file in this folder and writes it back; the result must equal the file (as JSON values).

`invalid/` holds bodies every side must refuse: an `autonomy_dial` of 101 or 255 (never
clamped), a `fire` without a `client_request_id` or with `pull_facts` on the wrong trigger,
and closed fact structs with an unknown or missing field.

Edit these files in one place and copy them to the other two repositories unchanged.
