# Synthetic campfire API fixtures

These journals came from a simulator experiment. `metadata-current.json`
records each journal's provenance, SHA-256, and accepted-prefix length ending at
an unused Act 1 campfire on floor 15. The binding tests start a natural run from
the recorded seed and replay its checked public actions to reach that campfire.
The original journal payloads, including unused suffixes, are intact. HP variants
are independent synthetic initial states.

The original validation journal predates the grid-preview legality fix in #95
and requests a second toggle at step 51, when the only legal actions are Confirm
and Cancel. That journal and its original metadata are available in Git history.
The current validation fixture is the unchanged `eval-440-103.jsonl.gz` from the
same simulator experiment, stored under a distinct fixture name with its own
276-action prefix.

These fixtures cover source-state immutability, revision fencing, deterministic
variant creation, and HP-only configuration. If a confirmed simulator change
invalidates a prefix, use a distinct simulator-generated journal and record its
provenance, hash, and prefix length in `metadata-current.json`. Preserve the
old journal in Git history. Real-game captures follow the separate
[verification contract](../../../../docs/verification.md).
