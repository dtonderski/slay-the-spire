# Reinforcement learning (V1 — Act 1 tandem PPO)

V1 tests one question: **can a fair agent learn to beat Act 1 from scratch**
using joint combat + macro PPO on natural A0 simulator runs?

## Design

- **Four independent networks** (`models.py`): `CombatActor`, `CombatCritic`,
  `MacroActor`, `MacroCritic` (separate weights, Adam optimizers, and gradient
  clipping).
- **Combat inputs** (`combat_encoder.py`): public v3 `State.numeric_decisions`
  tables plus public run context (`act`, `floor`, `deck_size`, room kind, keys)
  sliced into shuffleable `CombatSample`s.
- **Macro inputs** (`macro_encoder.py`): position-free token sequence (summary,
  deck, visible reward/shop offers, relics + counters, potions, reachable map
  nodes, legal candidates).
- **Hierarchical campfire smithing**: samples action family first (`heal`,
  `recall`, `smith`), then card given `smith`, executes the direct native
  `rest_smith` action, and uses family-level entropy `H(family)` to avoid
  multi-card cardinality bias.
- **Public-only anti-loop restrictions**: `commit_room_and_merchant_exit`,
  `final_card_skip`, `direct_smith`, full-potion-belt pickup masking (excluding
  Sozu), boss-relic `skip_reward` masking (preserving `proceed`), grid/combat
  selection anti-toggle-loop masks, and visible optional Prismatic Shard
  avoidance (native legality stays unchanged).
- **Algorithm** (`ppo.py`, `collector.py`): single-device cooperative
  wave-batched collection, causal incremental Act-1 rewards (`+1/16` per newly
  observed floor, `+5` on accepted Act-2 entry, `0` on death), undiscounted
  causal Monte Carlo reward-to-go, frozen critic baselines, whole-batch
  quarantine on simulator errors/cutoffs, fatal epoch-0 PPO log-prob invariant
  check, and greedy held-out evaluation.

## Run

```bash
uv run --project rl --no-sync python rl/train.py \
  --run-id my-act1-run \
  --validation-seeds /path/to/validation-seeds.json \
  --device cuda --seed 101 --batch-size 128 --minibatch-size 1024 \
  --updates 350 --eval-every 25
```

## Checks

```bash
uv run --project rl --no-sync python -m unittest discover -s rl/tests -v
uv run --project rl --no-sync ty check rl/combat_encoder.py rl/macro_encoder.py \
  rl/models.py rl/collector.py rl/ppo.py rl/train.py
```

Policies use public information and public history only; see the
[fair API contract](../simulator/docs/fair_api.md),
[Python API](../simulator/docs/python_api.md),
[project objective](../PROJECT_OVERVIEW.md), and
[experiment findings](../docs/project_history.md).
