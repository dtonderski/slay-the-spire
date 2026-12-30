# Literature review and research proposals

These notes collect prior art and possible experiments. Policy inputs and
actions follow the [fair API contract](../../simulator/docs/fair_api.md).

## Fair planning

- [Research tree](research_tree.md): open questions and possible experiment branches.
- [Combat tree-search review](combat_tree_search.md): paper summaries and rationale
  for particle/belief search over exact simulator hypotheses.

Belief hypotheses must depend only on public information/history, not the live
environment's true hidden state. This proposal is not permission to repair
simulator replay from observations.

## Privileged teacher/search research

- [Reading list](papers/README.md): UCT, Expert Iteration,
  AlphaZero, and related policy-improvement work.

Privileged search uses the simulator's hidden state. Experiments should state
whether search is privileged or restricted to public information and history.

Return to the [knowledge index](../README.md) for current workflows and durable
project decisions.
