# Decisions and results

## Simulator

- Letting the verifier select transitions by matching the observed successor
  concealed gameplay errors. Replay now commits one transition before comparison.
- SlayTheData action sequences became unreliable after the first divergence.
  Filtering hangs, abandoning weak fights and retrying failed commands also
  biased coverage. Sample all executable choices and retain failures.
- Early accelerated captures changed card retrieval and dungeon playtime.
  Those cohorts remain outside the reviewed corpus. [Collection clocks](../simulator/tools/communication/README.md#timing)
  need separate qualification.

## Learning

- **October 2026, frozen combat.** In 54 low-HP campfire states, privileged
  continuations cleared Act 1 in 32/432 trials after healing and 3/432 after
  the preferred upgrade. Adding 25 public HP moved the critic by only 0.000338.
  A [synthetic pilot](https://github.com/dtonderski/slay-the-spire/blob/fb313e3d9d4f607b1fca178956f1dc8c4f1463fe/rl/run_training/README.md#synthetic-pre-boss-campfire-experiment)
  produced 50/768 clears with uniform choices, 50 with hashed features and 49
  with explicit HP paths. No improvement in this budget.
- **November 2026, deck representation.** On 419,178 states from 19,985
  `overnight-exploration-20261023` runs, held-out boss-clear AUC was 0.785
  for hashed features, 0.794 for scalars, 0.809 for card counts and 0.808
  for tokens. These were supervised predictions from a single policy.
- **December 2026, [trainer reset](https://github.com/dtonderski/slay-the-spire/pull/206).**
  `macro-tokens-v2c-20261117` iteration 2304 had macro critic R² ≈ 0.02 on
  31,391 decisions. At full HP with smithing available and no Dream Catcher,
  it healed 153 times and upgraded once. We switched to joint training from
  scratch. The retired SlayTheData sampler fitted independent end-of-run
  inventory marginals, losing correlations needed for natural combat starts.
- **30 December 2026, [V1](../rl/README.md).** Before the potion and chest
  fixes, final greedy checkpoints from `v1-act1-clean-s{101,202,303}` cleared
  A0 Act 1 on 134, 179 and 161 of the same 256 held-out seeds after 350
  batches of 128 runs each. The 474/768 total includes 18 timeouts as failures.
  With full HP, smithing available and no Dream Catcher, all 221 choices were
  heals. The cause remains open.

[Earlier experiments](https://github.com/dtonderski/slay-the-spire/blob/92bd4f51d985f291b05bcd8f81bbce3791c8bc1e/docs/project_history.md)
· [Search literature and proposals](https://github.com/dtonderski/slay-the-spire/tree/92bd4f51d985f291b05bcd8f81bbce3791c8bc1e/docs/literature_review)
