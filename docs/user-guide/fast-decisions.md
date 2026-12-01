# Fast decisions

Fast decisions is an optional, experimental feature. It uses TypeSafe Jev for small structured choices, such as whether a request is clear or which configured model size fits a task.

It does not write code or run tools. Tamma and your coding tools keep control of the work and its permissions.

## Turn it on

Fast decisions is off by default. Start Tamma with the experimental flag:

```sh
tamma-desktop --experimental=jev
```

Then open **Settings → Advanced → Fast decisions (TypeSafe Jev)**:

1. Read and accept the consent notice.
2. Add your own TypeSafe key.
3. Turn on the decision points you want.

Your key is stored in your operating system's credential store. Without the experimental flag, the settings page is hidden and Tamma makes no TypeSafe requests, even if a key is saved.

## Modes and safety

Each decision point starts in **Compare only**. **Show suggestions** keeps the standard choice while showing the suggestion. **Use when confident** applies a choice only when a calibrated threshold allows it.

Tool safety hints can only make Tamma ask more often. They cannot approve a command that the normal rules would ask about or refuse.

**Recent decisions** explains what happened in plain English, including suggestions, comparisons, fallbacks, and cases where the normal safety rule won.

## Turn it off

- Turn off individual decision points at any time.
- **Revoke consent** stops all TypeSafe requests immediately.
- **Remove key** deletes the saved key from your credential store.
- Restart without `--experimental=jev` to hide the feature again.

Read the [full fast decisions guide](../guides/FAST-DECISIONS.md) for the data fields, redaction, size limits, and TypeSafe data-handling notes. For the technical background and current evidence limits, see the [Jev study](../research/JEV-STUDY.md).
