# Simulator

[sts_core](crates/sts_core/src/) owns game state, rules and RNG.
[sts_env](crates/sts_env/src/) projects the [fair API](docs/python_api.md).
[sts_verify](crates/sts_verify/src/) replays immutable game traces.
Read [source findings](docs/research.md) before changing RNG, action queues,
save loading or generation. Run commands from the repository root.

## Replay

```bash
cargo run -p sts_verify --bin sts_verify -- simulator/verification/corpus/permanent_traces
```

The permanent corpus (schemas 6 and 7) lives outside Git in
`dtonderski/sts-permanent-traces`, organized into cohort subdirectories such as
`ironclad_a0/` and `ironclad_a20h/`. With `HF_TOKEN` available,
`bash .cursor/start.sh` downloads it. Pass one file or directory (`sts_verify`
recurses into subdirectories, so you can target the full corpus or a single
cohort). The verifier uses up to 24 workers and fails on invalid, incomplete or
divergent traces. [Capture](tools/communication/README.md), replay and promotion
are separate.

- Validate the declared start, including profile, unlocks and any `START_VERIFY`
  HP override. Check each command's settlement fence and apply it once.
  Stop at the first mismatch. Never select a successor using the recording.
- Only typed call-time environmental inputs may supplement actions after start.
  Schema 7 adds stronger fences and action-time playtime. Missing schema-6
  timing may cause divergence. Never derive elapsed milliseconds from `WAIT`.
- `CHOOSE` indexes the screen's choices. Merchant indices exclude leaving and
  belt actions. Campfire indices exclude individual upgrade/removal targets.
  `SKIP` returns standalone Neow cards to Leave, but a card RewardItem can
  reopen from its outer list, including Tiny House.
- Ordinary steps enforce legality and input checks. Full `validate()` scans
  are explicit audits used for imports, restores and tests.

## Checks

[Rust checks](../AGENTS.md#testing) · [Bridge tests](tools/communication/README.md#checks)

```bash
uv sync --project simulator/python --reinstall-package sts-sim
uv run --project simulator/python --no-sync python -m unittest discover -s simulator/python/tests -q
(cd simulator/python && uv run ty check && uv run ruff check sts_sim)
```

For local binding development use `(cd simulator/python && uv run maturin develop --uv)`.
[Synthetic campfire fixtures](python/tests/fixtures/campfire/metadata-current.json)
pin each journal's hash and accepted prefix. If a rule change invalidates a
prefix, preserve the original and record a distinct simulator-generated fixture.

## Synthetic combat probes

```bash
cargo build -p sts_core --example combat_fuzz --release
uv run --no-project python simulator/tools/combat_fuzz_campaign.py \
  --binary target/release/examples/combat_fuzz --start 0 --count 1000 \
  --out tmp/combat-fuzz/campaign-0
uv run --no-project python -m unittest discover -s simulator/tools -p combat_fuzz_campaign_test.py
target/release/examples/combat_fuzz replay path/to/failure.json
```

Use a new output directory. Preserve the binary and profile with the seed,
since profiles can change setup draws. Inspect failure journals before calling
a timeout or action bound a hang. Synthetic cases cannot establish game parity.
