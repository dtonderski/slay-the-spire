# Project History

This is a curated record of major decisions, not a changelog. Git, tests, and
immutable traces hold implementation detail.

## Simulator and verification

The project began as both an attempt to build a strong Ironclad A20 Heart agent
and an experiment in whether LLM-assisted development could produce a faithful
Slay the Spire simulator. Rust was chosen over adopting `sts_lightspeed` because
its type system made iterative invariants easier to inspect and because prior
simulators could not serve as real-game authority.

The simulator therefore retained action queues, named RNG streams, snapshots,
and deterministic replay instead of simplifying mechanics for early RL. Real-
game CommunicationMod traces became the primary evidence.

Early development mixed simulator, search, verification, live tooling, UI, and
RL code under one umbrella. A workspace reorganization separated those owners.
The later leanification went further: speculative search/RL and the Rust live
application were deleted, leaving the core simulator, strict verifier, thin
Python binding, and collection bridge. Removed implementations and their design
documents remain recoverable from Git history.

## Trace-driven fidelity

Plausible mechanics repeatedly failed on queue order, delayed effects, hidden
RNG consumption, identity preservation, and importer semantics. Work shifted to
first-divergence diagnosis against immutable traces. Observations became expected
output only, never a source for simulator repair.

A major verifier failure temporarily violated that principle: replay generated
alternative transitions and selected whichever matched the post-state. At its
peak, dozens of fallback families made green traces prove only that one guess
matched. Removing all post-state candidate selection caused the corpus pass rate
to collapse, exposing honest simulator defects and collector races. The durable
rule is architectural: transition code must not see expected post-state.

CommunicationMod could also publish readiness during unresolved work. Boundary
schemas evolved to identify polls, interaction-ready, quiescent, and terminal
responses; fence command execution; expose queued end turns and effects; and
prevent overtaking transport states from completing the wrong action. Schema
versions are collection epochs, not forward-compatible payload revisions.

Some target behavior is genuinely non-seeded. Courier colored restock uses the
UI-advanced process-global `MathUtils.random`, and Secret Portal eligibility uses
target gameplay time. These became narrow typed external inputs captured before
the transition, never values inferred from observed results.

## Collection lessons

SlayTheData guidance was initially used to reach varied run states, but legal
mapping became brittle once simulator and source trajectories diverged. Fidelity
discovery moved to uniformly random concrete actions advertised by
CommunicationMod, with collection and verification kept separate.

A later audit found the discovery collector had accumulated exclusions for known
divergences and hangs, discarded accepted-command failures, and abandoned weak
combats. Those policies censored the distribution and were removed. Every
advertised gameplay action is now eligible and post-start failures remain
immutable evidence.

Collection acceleration also corrupted evidence when multiplied frame delta
changed gameplay action lifecycles and later the dungeon playtime clock. Those
cohorts were frozen outside the authoritative corpus. Visual acceleration,
action ticks, and gameplay clocks must remain separate.

PR #41 originally mixed simulator-fidelity changes with evidence from an
unqualified collection epoch. The collection-first revision deliberately
leaves those simulator changes for a separate, source-backed review. In
particular CommunicationMod `WAIT` counts listener frames, not declared
elapsed gameplay milliseconds; replay must not manufacture event timing from
that command. Collection fixes, strict schema-7 transport support, independent
capture review/promotion, and subsequent simulator fixes are separate stages.
Missing or partial campaign evidence is a review stop, not permission to retry
an interrupted run or take over another owner. Workspace/reviewed-corpus passes
do not qualify the accelerated collection runtime or its new captures.

## Agent direction

The deterministic combat search was useful for collection but was never the
final player. Early PUCT experiments on first-combat A0 roots produced weak
value contrast and a large experimental stack. That stack, the old fair Python
`RunEnv`, and associated artifact schemas were deleted rather than maintained as
premature infrastructure.

The durable interface is the Rust fair boundary: public observations and
public, decision-local choices derived from authoritative legality. Future
search or learning systems should be built as consumers of that boundary and
must earn complexity from a concrete experiment.

The subsequent synthetic-combat and natural A0 run learners were retired for a
fresh design of both agents. The deletion includes their models, feature
encoders, checkpoint adapters, evaluation and the SlayTheData loadout pipeline.
That pipeline fit independent final-loadout marginals by ending floor from
historical A0 Ironclad runs. The ending-floor cohort measures inventories after
each run's last logged choices, and the independent sampler loses correlations
between cards, relics, and HP. Its synthetic roots therefore provide no estimate
of naturally reached precombat states or policy strength. The original cohort
definitions and fit checks are in the [retired loadout guide](https://github.com/dtonderski/slay-the-spire/blob/fb313e3d9d4f607b1fca178956f1dc8c4f1463fe/rl/tools/README.md).

## Durable lessons

- Exact replay and data collection are different products and evidence.
- A verifier that sees the answer will eventually select behavior to match it.
- A green suite measures verifier honesty before simulator fidelity.
- Captures are immutable; invalid epochs are quarantined, not repaired.
- Explicit environmental inputs are narrow exceptions to seed determinism and
  must be captured before the affected transition.
- Fairness belongs at observation/action boundaries; full state remains valid
  for simulation and verification but not policy input. Public draw-pile order
  is an explicit combat history record, never reconstructed from hidden order.
- One current schema is preferable to compatibility machinery for disposable
  research artifacts.
- Large speculative subsystems and per-fix design documents age poorly. Keep
  code, tests, traces, and a small set of current contracts.

## Synthetic HP curriculum (September 2026)

The operator authorized a temporary, opt-in Act 1 experiment: initialize collection
runs at 10000/10000 HP, take random accepted actions, and create independent combat
roots at 100/100 HP for both seed-disjoint training and frozen validation. These
are synthetic initial scenarios, not normal-game parity evidence. The source run
is never repaired from observations; scenario creation does not mutate it, consume
RNG, or recompute already-applied combat-start effects. Captured traces and verifier
replay are unchanged. High HP does not guarantee collector survival; deaths,
cutoffs, and unsupported transitions remain reported rather than replaced.

The subsequent Act 4 extension retains 100/100 independent combat roots and
10000/10000 collection starts. It enables the existing final-act profile only at
run creation, using the implemented named-map-RNG burning-elite selection. Keys
are earned through legal actions, with a public-map/key-priority collector rather
than unmodified uniform random collection. Schema 5 exposes the burning marker
and boss chest category; it does not reveal hidden encounters or rewards. Earlier
Act 1 artifacts retain their original constructor inputs and are not rewritten.

## Run-level health conditioning and campfire pilot (October 2026)

The A0 macro actor/critic with frozen sampled combat exposed substantial macro
headroom but weak HP conditioning. On 54 naturally reached low-HP campfires,
adding 25 HP to public model inputs changed mean value by only 0.000338.
Privileged diagnostic continuations (not training targets or deployed search)
cleared 32/432 times after healing versus 3/432 after the actor's best-scored
single upgrade. This rejected the premise that the existing critic already
represented healing's continuation benefit adequately for value-guided search.
Measured context saturation motivated ablations, not a proven sole cause.

A subsequent bounded pilot reconstructed immutable natural action prefixes at
pre-boss campfires: 128 training roots, 32 seed-disjoint evaluation roots,
current-HP-only synthetic initialization, fixed inventory/max-HP/RNG, and binary
accepted Act-2-entry rewards. Both encoder arms used fresh weights, frozen combat,
4,096 matched root/HP/policy-RNG setups, 256 updates, and learning rate 0.001.
The health arm added normalized public-HP residual paths; the hashed arm retained
the original encoder mathematics. This also changed learning rate from the older
natural-run experiment, so comparisons against that experiment do not isolate
curriculum alone.

Eight matched policy-RNG repetitions at each of three held-out HP levels yielded:

| Policy | Synthetic root clears | Separate natural-start clears |
| --- | --- | --- |
| Initial uniform macro | 50/768 | 3/128 |
| Trained hashed encoder | 50/768 | 4/128 |
| Trained explicit-health paths | 49/768 | 2/128 |

All pilot training, scheduled validation and additional evaluations completed
without errors/cutoffs or discarded batches. The paired root-bootstrap 95%
interval for hashed-minus-initial clear rate was [-0.651, +0.651] percentage
points; health-minus-initial was [-0.781, +0.521]. These conditional synthetic
results and small natural evaluation do not establish useful policy improvement.

At 15% versus 85% HP, mean values were 0.190 versus 0.192 (hashed) and 0.173
versus 0.202 (health), while measured clear rates were 0% versus about 18%.
Health-arm initial healing probability remained about 11.26% at both HP levels.
Both critics' root-value MSE was worse than their initial zero predictor. Root
successes comprised only 6.30% of training episodes, but roughly 20% of the
critic's decision-level targets were positive because successful episodes had
more macro decisions. Predictions near this pooled target mean are consistent
with weak state discrimination; this is not proof that loss weighting alone
caused the failure. Neither arm saw any successful training episode starting
below 25% HP, including its sampled heals, limiting that stratum's teaching signal.

Conclusion: this short-root/binary-reward recipe and simple explicit-health paths
were insufficient in the tested budget. Do not scale an unchanged run on the
assumption the curriculum solved credit assignment. Root-level value calibration,
context/action-family interactions, and exploration remain investigations; the
broader curriculum idea is not ruled out. The [original protocol](https://github.com/dtonderski/slay-the-spire/blob/fb313e3d9d4f607b1fca178956f1dc8c4f1463fe/rl/run_training/README.md#synthetic-pre-boss-campfire-experiment)
is in Git history.

## Macro encoder diagnosis (November 2026)

Replaying journals of the `overnight-exploration-20261023` campaign (1.78M
natural A0 attempts, hashed encoder, frozen combat) showed that the macro policy
did not condition on its deck. Over about 5,500 late training runs:

- Pick rate of a card was the same with 0, 1 or 2+ copies already held
  (Shrug It Off 45/49/51%, Pommel Strike 60/58/59%).
- A card was taken on 96% of reward screens at every deck size.
- 38% of campfire upgrades went to Strike or Defend, about their deck share.
- Card pick rates at iteration 100 and iteration 27,800 were nearly identical;
  only mean floor moved (28.7 to 34.2).

An offline comparison trained fresh predictors of "clears the current act's
boss" on 419,178 mid-run states from 19,985 of those runs, scored by AUC on
held-out runs:

| Predictor | All | Act 2 | Act 3 | Campfire before boss, acts 1/2/3 |
|---|---|---|---|---|
| 15 scalars (HP, floor, gold, sizes) | 0.794 | 0.634 | 0.655 | 0.72 / 0.71 / 0.71 |
| Hashed encoder | 0.785 | 0.604 | 0.587 | 0.52 / 0.56 / 0.53 |
| Position-free card counts | 0.809 | 0.686 | 0.711 | 0.73 / 0.76 / 0.73 |
| Tokens with a small transformer | 0.808 | 0.705 | 0.711 | 0.76 / 0.76 / 0.74 |

The hashed encoder was worse than plain scalars. This motivated an opt-in
[token encoder](https://github.com/dtonderski/slay-the-spire/blob/fb313e3d9d4f607b1fca178956f1dc8c4f1463fe/rl/run_training/README.md#token-encoder)
for the retired trainer. All states came from one policy with similar decks.
The tests measured supervised prediction and the token predictors used no map
input. The experiment ended without an online training result for that encoder.

## RL reset and Act 1 baseline (30 December 2026)

After [retiring the previous trainers](https://github.com/dtonderski/slay-the-spire/pull/206),
we reviewed the later `macro-tokens-v2c-20261117` evaluation journals at
iteration 2304. The macro critic explained only 2% of return variance across
31,391 decisions. At full HP with smithing available and no Dream Catcher,
the policy healed 153 times and upgraded once. These symptoms warranted a
simpler baseline. The review could not isolate their cause.

We chose one question for V1. Can combat and macro policies trained together
from scratch learn to clear natural A0 Act 1 runs? Measure the greedy policy's
Act 2 entry rate on fixed held-out seeds. This was a design decision, with
the first training result still pending.

The baseline uses single-device PPO with four independent networks, one
actor and one scalar critic per policy. Both policies learn from the same
sequence of incremental rewards using undiscounted Monte Carlo returns.
At campfires the policy chooses whether to smith before choosing a card,
so a larger deck doesn't automatically give smithing more initial weight.
Keep fairness and correctness checks plus essential metrics. Defer GAE,
KL early stopping, split-device collection, extra evaluation modes and
experiment infrastructure until the baseline gives us a reason to add them.

We also moved the backlog from `TODO.md` to [GitHub Issues](https://github.com/dtonderski/slay-the-spire/issues)
so parallel worktrees can share it without editing the same file.

## Open questions

- What trace coverage is sufficient before large simulator-only training runs?
- Which public state and action representations support useful held-out
  decisions for a full-run policy?
- What seed count and compute budget define the final A20 Heart claim?
