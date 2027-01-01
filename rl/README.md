# Act 1 and A0 Heart PPO

Train Ironclad from scratch on natural A0 starts. Combat and macro each have
an independent actor and 51-bin HL-Gauss distributional critic ($\sigma = 0.75$
bins). Both learn from the same run using undiscounted unified cross-domain GAE
($\gamma = 1.0, \lambda = 0.99$). Optional `--macro-logit-cap` is off by default.
When `--lr-actor` is omitted, it defaults to inverse-width scaling
`1e-4 * (64 / width)` (`1e-4` at `width=64`, `5e-5` at `width=128`), with critic
LR defaulting to `1e-3`.

- `--objective act1` (default): `final_act=False`, `+1/16` per newly observed
  Act-1 floor up to 16, `+5` on accepted Act-2 entry, `0` on death.
- `--objective heart`: `final_act=True`, `+3/55` per newly observed floor up to
  55, `+2` per observed act clear (Acts 1–3), `+4` on observed Act-4 entry,
  `+30` on explicit Heart victory, `0` on death, with no explicit per-key
  shaping.

## Run from the repository root

Use a new run ID and a JSON list of unique decimal seed strings for validation.

```bash
uv sync --project rl
uv run --project rl --no-sync python rl/train.py \
  --run-id my-heart-run --objective heart --issue 207 \
  --validation-seeds /path/to/validation-seeds.json \
  --device cuda --seed 101 --batch-size 128 --minibatch-size 1024 \
  --updates 500 --eval-every 25 --critic-epochs 1 \
  --entropy-coef 0.01 --macro-entropy-coef 0.01
```

Training samples actions and skips the whole batch on errors or cutoffs.
Greedy validation counts cutoffs as failures. Rank error-free checkpoints by
clear rate, then fewer cutoffs, then mean reward. Keep final test seeds separate
from both training and checkpoint selection. Local outputs under `rl/wandb/<run-id>/`
include `config.json`, `metrics.jsonl`, `best.pt` and `latest.pt`. Checkpoints
(`best.pt`, `latest.pt`, and `ckpt_upd_<NNNN>.pt`) also store optimizer state
dicts under `"optimizers"` (`{"joint": ...}` under `--shared-transformer`, or
`combat_actor`, `combat_critic`, `macro_actor`, and `macro_critic` otherwise,
omitting `macro_critic` under `--shared-macro-backbone`), RNG states under
`"rng_state"`, and training progress under `"progress"`. Pass `--resume <path>`
to resume a run with restored weights, optimizers, RNG, progress, `metrics.jsonl`
append, and W&B run continuation.

Rollout collection runs in a native Rust worker pool (`rl/sts_rollout`, built
automatically by `uv sync --project rl`) that steps games, encodes combat and
macro observations from public `sts_env` observations, enforces a per-batch
watchdog timeout with repro dumps and worker respawn, and feeds centralized
batches directly to `--device` inference (`--collect-workers` controls Rust
thread count; `0` explicitly selects the pure-Python reference collector). CUDA
training compiles explicit pre-norm SDPA transformer encoders by default
(`--no-compile` to disable) and supports opt-in encoder-only FP16 updates via
`--precision fp16` (rollouts, baseline value/log-prob checks, losses, and
optimizer state remain FP32, with FP16 epoch-0 log-prob drift logged alongside).
Optional `--shared-transformer` shares one transformer trunk across combat and
macro actors and critics (keeping the two input encoders and four task heads
separate, with a single optimizer and interleaved minibatches),
`--grad-probe-every N` runs a read-only FP32 diagnostic gradient interference
probe every `N` accepted updates, `--combat-scorer {dot,scaled_dot,qk_norm}`
selects the combat action scoring head, `--actor-residual-scale` scales the
attention and FFN residual branches in combat/macro actor pre-LN transformer
layers (`inv_sqrt_2l` or a positive float, leaving critics unchanged),
`--checkpoint-every N` saves periodic
`ckpt_upd_<NNNN>.pt` snapshots, and `--accepted-updates N` stops after `N`
accepted PPO updates while aligning eval/probe cadence to accepted updates.

W&B tracking is enabled automatically (`--wandb-mode online|offline|disabled`,
project `--wandb-project sts-rl`) and **fail-open**: W&B errors warn once and
never interrupt training or local logging. Pass `--issue <N>` to group runs
under `issue-<N>`. Checkpoints stay local by default, with git SHA, dirty
state, seeds, hardware, wall time, and checkpoint paths logged to both
`config.json` and W&B.

[Combat](combat_encoder.py) and [macro](macro_encoder.py) filter actions using
[public information](../simulator/docs/python_api.md) without changing simulator
legality. At campfires the [actor](models.py) chooses smithing before choosing
a card. Entropy applies to the first choice only.

## Checks

```bash
uv run --project rl --no-sync python -m unittest discover -s rl/tests -v
uv run --project rl --no-sync ty check rl/combat_encoder.py rl/macro_encoder.py \
  rl/models.py rl/collector.py rl/ppo.py rl/tracking.py rl/train.py
```
