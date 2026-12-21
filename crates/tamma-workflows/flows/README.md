# Flow definition format

This folder holds the format of a flow definition, not the definitions:

- `shared-flow.schema.json`: the JSON Schema every definition must match.
- `flow-catalog.v1.json`: every action Tamma has, which of them a definition can name
  (`callable`, with inputs, outcomes and floors), the engine version that introduced each, and
  the ids of the workflows built into Tamma, which no definition can take (`built_in`).
  Generated from code. To refresh it:
  `TAMMA_UPDATE_FLOW_CATALOG=1 cargo test -p tamma-workflows --test flow_check the_checked_in_catalog_is_current`.

Definitions live in Tam-ma/flows, which checks them with `tamma flow check`
(`docs/spec/FLOW-TOOLING.md`).
