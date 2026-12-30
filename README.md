# Slay the Spire

The goal is to beat the Heart on Ascension 20 as Ironclad using only what a player
can see or remember. [V1](rl/README.md) trains combat and run decisions together
on natural A0 Act 1 starts. Report difficulty, seeds and compute with results.

## Where to start

- [Simulator](simulator/README.md) — build, tests, strict trace replay and fuzzing.
- [Fair API](simulator/docs/python_api.md) — visibility, action identity, Python and numeric batches.
- [Training](rl/README.md) — PPO, evaluation and checkpoints.
- [Collection](simulator/tools/communication/README.md) — game mods, bridge and capture.
- [Parity research](simulator/docs/research.md) — target methods, RNG and effect ordering.
- [History](docs/project_history.md) — measured results and rejected approaches.
- [Agent rules](AGENTS.md) · [GitHub Issues](https://github.com/dtonderski/slay-the-spire/issues)

## Boundaries

`rl` consumes `simulator` through the fair API. Dependencies run one way.
Keep seeds, hidden order, private counters, snapshots and future outcomes out
of policy inputs, including indirect signals from ordering, errors and timing.

Replay advances from the initial state, accepted actions, explicit environmental
inputs and game rules. Recorded observations are expected outputs only.
Immutable game traces establish fidelity for the cases they cover. Evaluate
playing strength separately.
