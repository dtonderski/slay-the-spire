# Act 1 and A0 Heart PPO

Train Ironclad from scratch on natural A0 starts. Combat and macro each have
an independent actor and critic. Both learn from the same run using undiscounted
causal Monte Carlo returns.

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
  --run-id my-heart-run --objective heart \
  --validation-seeds /path/to/validation-seeds.json \
  --device cuda --seed 101 --batch-size 128 --minibatch-size 1024 \
  --updates 500 --eval-every 25 --entropy-coef 0.01 --macro-entropy-coef 0.03
```

Training samples actions and skips the whole batch on errors or cutoffs.
Greedy validation counts cutoffs as failures. Rank error-free checkpoints by
clear rate, then fewer cutoffs, then mean reward. Keep final test seeds separate
from both training and checkpoint selection. Local outputs under `rl/wandb/<run-id>/`
include `config.json`, `metrics.jsonl`, `best.pt` and `latest.pt`.

[Combat](combat_encoder.py) and [macro](macro_encoder.py) filter actions using
[public information](../simulator/docs/python_api.md) without changing simulator
legality. At campfires the [actor](models.py) chooses smithing before choosing
a card. Entropy applies to the first choice only.

## Checks

```bash
uv run --project rl --no-sync python -m unittest discover -s rl/tests -v
uv run --project rl --no-sync ty check rl/combat_encoder.py rl/macro_encoder.py \
  rl/models.py rl/collector.py rl/ppo.py rl/train.py
```
