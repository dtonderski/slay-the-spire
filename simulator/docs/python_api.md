# Fair API

[FairEnvironment](../crates/sts_env/src/environment.rs) owns state and commits
a legal action only after it can project the successor. [Public choices](../crates/sts_env/src/action.rs)
come from core legality. [State](../python/sts_sim/__init__.py) is the Python wrapper.

```python
from sts_sim import State

state = State.new("HUMAN1", ascension=0)
decision = state.decision()
if decision.actions:
    successor = state.step(decision.actions[0])
```

## Visibility

- A policy may use [combat](../crates/sts_env/src/combat_observation.rs) and
  [run](../crates/sts_env/src/run_observation.rs) projections, current choices
  and explicit public history. Slots identify choices for one decision only.
  Revisions reject stale actions. Keep them, constructor seeds, internal IDs,
  RNG and private queues out of features. Equal public histories must yield
  identical observations, ordering and public errors regardless of hidden state.
  Reading observations and enumerating choices must consume no RNG.
- The current act map is public even before Neow
  (`GameStateConverter.getGameState` → `convertMapToJson`). Hidden encounters,
  question-mark outcomes and Runic Dome intents stay hidden.
- Piles are canonical multisets. Draw position zero is next. Only
  [tracked reveals and inserts](../crates/sts_core/src/combat/pile_knowledge.rs)
  and visible effects such as Frozen Eye expose order. Invalidate uncertain
  positions after hidden changes. Never rebuild them from the true pile or
  private IDs. Frozen Eye overlays the view without writing history.
- `clone()` copies the actual hidden state. Searching it is privileged.
  Fair search needs independently sampled hypotheses conditioned on public
  information and history, with source-backed priors. Refuse unsupported cases.
- Public information can still be missing, including general turn number,
  monster move history and some retention effects. Hidden-state perturbation
  tests cover specific cases. They cannot prove complete non-interference.

## Running episodes

Use `observation.kind` to narrow [typed screens](../python/sts_sim/observations/).
Frozen values can share Python objects. Use visible slots for identity.
`advance(action)` returns a compact `CombatStep` during ongoing combat and a
full `Decision` otherwise. Use `step` when the full successor is required.

`final_act=True` enables key collection and the burning elite without granting
keys. Read `context.outcome` for death, Act 3 or Heart victory. A `complete`
screen can still require Proceed. Never label `unknown_complete`, timeouts or
simulator failures as game outcomes.

## Supported-surface limits

- Prismatic Shard and Foreign Influence may produce unsupported cards. Fail
  explicitly and preserve generated offers. Never filter or reroll for coverage.
- Courier colored restocks require a [call-time external draw](research.md#process-global-rng).
  Strict seed-only play rejects a missing input atomically. Simulator training
  can supply a private per-run `training_rng_seed` at construction. Record it
  separately, never consume gameplay RNG to create it, and never combine it
  with captured inputs or claim exact global RNG replay.

## Numeric combat batches

[Numeric transport](../bindings/py_sts/src/numeric.rs) defines row layouts.
`numeric_decisions` returns version, symbols, tables and combat model rows.
Tables contain widths and owned native-endian signed int64 bytes. Model rows
map compact combat owners to input states. Action rows index the original
batch and current legal list. Match each index to its exported revision.

**Discard the batch on a stepping error.** `numeric_steps` attempts independent
steps and keeps accepted changes even if another state fails. Duplicate or
borrowed states fail before stepping. `STS_NUMERIC_THREADS` sets the worker
cap once per process.

Use typed observations for permanent deck, known draw positions, orbs and
Perseverance's retained block. Numeric v3 omits these. After catalog changes
run `uv run --no-project python simulator/python/tools/generate_content_ids.py`
from the root and append to the [numeric vocabulary](../bindings/py_sts/src/vocabulary.rs)
without renumbering existing entries. Enum ordinals are unsuitable as IDs.

## Synthetic starts

Keep these separate from trace replay and natural evaluation.

- `new_synthetic` overrides initial HP and max HP.
- `synthetic_rest_root(hp)` forks an unused A0 Act 1 campfire, varying only
  current HP and advancing revision. Entry effects and RNG stay settled.
- `from_synthetic_spec` constructs an independent A0 fight. Equipment is
  already owned. Combat-start effects run once and can change HP before play.
  See [construction rules](../crates/sts_env/src/synthetic.rs).
