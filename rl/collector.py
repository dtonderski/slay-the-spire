"""Single-device cooperative wave-batched natural A0 Act-1 collector with causal rewards."""

import hashlib
from dataclasses import dataclass, field
from typing import Literal

import numpy as np
import torch
from sts_sim import CombatStep, Decision, MonsterKey, RelicKey, State

from combat_encoder import (
    RUN_CONTEXT_DIM,
    CombatSample,
    NumericBatch,
    pack_combat_samples,
    slice_combat_batch,
)
from macro_encoder import (
    ClosedCardRewards,
    MacroInput,
    PolicyAction,
    encode_macro,
    pack_macro_inputs,
)
from models import CombatActor, MacroActor

ACT1_BOSS_FLOOR = 16
ACT1_CLEAR_BONUS = 5.0
MAX_ACTIONS_ACT1 = 1500

HEART_PROGRESS_FLOOR = 55
HEART_PROGRESS_SCALE = 3.0
HEART_ACT_CLEAR_BONUS = 2.0
HEART_ACT4_ENTRY_BONUS = 4.0
HEART_WIN_BONUS = 30.0
MAX_ACTIONS_HEART = 4000

Owner = Literal["combat", "macro"]
Objective = Literal["act1", "heart"]
EpisodeStatus = Literal["act1_clear", "act3_clear", "heart_clear", "death", "cutoff", "error"]


def episode_environment_seed(master_seed: int, run_seed: str) -> int:
    digest = hashlib.sha256(f"v1-courier-env:{master_seed}:{run_seed}".encode()).digest()
    return int.from_bytes(digest[:8], "little")


@dataclass
class StepRecord:
    owner: Owner
    sample: CombatSample | MacroInput
    action: int  # index into candidates (combat) or legal actions (macro)
    log_prob: float
    reward: float = 0.0  # causal incremental reward attributed to this step
    act: int = 1
    floor: int = 0
    hp_fraction: float = 1.0


@dataclass
class BehaviorCounts:
    rest_heal_by_band: list[int] = field(default_factory=lambda: [0, 0, 0, 0])
    rest_opp_by_band: list[int] = field(default_factory=lambda: [0, 0, 0, 0])
    rest_smith: int = 0
    rest_total: int = 0
    rest_opt_smith: int = 0
    rest_opt_total: int = 0
    rest_opt_p_smith_sum: float = 0.0
    rest_opt_p_smith_by_band: list[float] = field(default_factory=lambda: [0.0, 0.0, 0.0, 0.0])
    rest_opt_count_by_band: list[int] = field(default_factory=lambda: [0, 0, 0, 0])
    rest_fullhp_opt_heal: int = 0
    rest_fullhp_opt_total: int = 0
    rest_fullhp_p_smith_sum: float = 0.0
    card_taken: int = 0
    card_closed: int = 0
    map_nodes: int = 0
    elite_nodes: int = 0
    combat_potions_used: int = 0
    shop_removes: int = 0


@dataclass
class RunProgress:
    furthest_floor: int = 0
    furthest_act: int = 1
    acts_cleared: int = 0
    ruby_seen: bool = False
    emerald_seen: bool = False
    sapphire_seen: bool = False
    heart_reached: bool = False

    def observed(self, decision: Decision | CombatStep) -> "RunProgress":
        if isinstance(decision, CombatStep):
            ctx = decision
            monsters = decision.monsters
        else:
            ctx = decision.observation.context
            monsters = (
                tuple(m.content_key for m in decision.observation.screen.monsters)
                if decision.observation.kind == "combat"
                else ()
            )
        cleared = min(3, max(0, ctx.act - 1))
        if ctx.outcome in ("act3_clear", "heart_clear"):
            cleared = 3
        heart = ctx.outcome == "heart_clear" or MonsterKey.CORRUPT_HEART in monsters
        return RunProgress(
            furthest_floor=max(self.furthest_floor, ctx.floor),
            furthest_act=max(self.furthest_act, ctx.act),
            acts_cleared=max(self.acts_cleared, cleared),
            ruby_seen=self.ruby_seen or ctx.keys.ruby,
            emerald_seen=self.emerald_seen or ctx.keys.emerald,
            sapphire_seen=self.sapphire_seen or ctx.keys.sapphire,
            heart_reached=self.heart_reached or heart,
        )


@dataclass
class EpisodeResult:
    seed: str
    status: EpisodeStatus
    steps: list[StepRecord]
    total_reward: float | None  # None on cutoff/error
    accepted_actions: int
    furthest_act1_floor: int
    final_deck_size: int
    final_upgrades: int
    behavior: BehaviorCounts
    progress: RunProgress = field(default_factory=RunProgress)
    error: str | None = None


@dataclass
class _EpisodeRunner:
    seed: str
    objective: Objective
    state: State
    decision: Decision | CombatStep
    rng: torch.Generator
    steps: list[StepRecord] = field(default_factory=list)
    accepted: int = 0
    furthest_act1_floor: int = 0
    progress: RunProgress = field(default_factory=RunProgress)
    act4_entry_credited: bool = False
    previous_macro: PolicyAction | None = None
    finished_shop: tuple[int, int] | None = None
    closed_cards: ClosedCardRewards = field(default_factory=ClosedCardRewards)
    behavior: BehaviorCounts = field(default_factory=BehaviorCounts)
    # Public history tracked across macro -> combat transitions (never hidden state).
    deck_size: int = 10
    upgrades: int = 0
    max_hp: int = 80
    room_kind: str = "combat"
    pending_reward: float = 0.0
    done: EpisodeResult | None = None

    def run_context_vector(self) -> np.ndarray:
        d = self.decision
        if isinstance(d, CombatStep):
            act, floor, keys = d.act, d.floor, d.keys
        else:
            ctx = d.observation.context
            act, floor, keys = ctx.act, ctx.floor, ctx.keys
        return np.array(
            [
                act / 4.0,
                floor / 55.0,
                self.deck_size / 40.0,
                float(self.room_kind == "elite"),
                float(self.room_kind == "boss"),
                float(keys.ruby),
                float(keys.emerald),
                float(keys.sapphire),
            ],
            dtype=np.float32,
        )

    def _credit_reward(self, delta: float) -> None:
        if delta == 0.0:
            return
        if self.steps:
            self.steps[-1].reward += delta
        else:
            self.pending_reward += delta

    def _finish(self, status: EpisodeStatus, total_reward: float | None, error: str | None = None) -> bool:
        self.done = EpisodeResult(
            seed=self.seed,
            status=status,
            steps=self.steps,
            total_reward=total_reward,
            accepted_actions=self.accepted,
            furthest_act1_floor=self.furthest_act1_floor,
            final_deck_size=self.deck_size,
            final_upgrades=self.upgrades,
            behavior=self.behavior,
            progress=self.progress,
            error=error,
        )
        return True

    def update_public_progress_and_check_terminal(self, max_actions: int) -> bool:
        d = self.decision
        if isinstance(d, CombatStep):
            act, floor, outcome = d.act, d.floor, d.outcome
        else:
            ctx = d.observation.context
            act, floor, outcome = ctx.act, ctx.floor, ctx.outcome
            self.deck_size = len(ctx.deck)
            self.upgrades = sum(1 for c in ctx.deck if c.upgrade_level > 0 or c.content_key.value.endswith("+"))
            self.max_hp = max(1, ctx.player_max_hp)
            if d.observation.kind == "combat" and floor in (16, 33, 50, 55):
                self.room_kind = "boss"

        prev_progress = self.progress
        self.progress = prev_progress.observed(d)

        if self.objective == "act1":
            if act == 1 and floor > self.furthest_act1_floor:
                new_floor = min(floor, ACT1_BOSS_FLOOR)
                if new_floor > self.furthest_act1_floor:
                    self._credit_reward((new_floor - self.furthest_act1_floor) / float(ACT1_BOSS_FLOOR))
                    self.furthest_act1_floor = new_floor

            if outcome == "death":
                return self._finish("death", sum(s.reward for s in self.steps) + self.pending_reward)

            if act >= 2:
                remaining_floor = max(0, ACT1_BOSS_FLOOR - self.furthest_act1_floor)
                self._credit_reward(remaining_floor / float(ACT1_BOSS_FLOOR) + ACT1_CLEAR_BONUS)
                self.furthest_act1_floor = ACT1_BOSS_FLOOR
                return self._finish("act1_clear", sum(s.reward for s in self.steps) + self.pending_reward)
        else:
            # Heart objective: causal incremental floor, act-clear, Act-4 entry, and Heart-win rewards.
            # Zero explicit per-key shaping: keys are learned through Act-4 entry and Heart victory.
            if act == 1 and floor > self.furthest_act1_floor:
                self.furthest_act1_floor = min(floor, ACT1_BOSS_FLOOR)
            old_fl = min(prev_progress.furthest_floor, HEART_PROGRESS_FLOOR)
            new_fl = min(self.progress.furthest_floor, HEART_PROGRESS_FLOOR)
            if new_fl > old_fl:
                self._credit_reward(HEART_PROGRESS_SCALE * (new_fl - old_fl) / float(HEART_PROGRESS_FLOOR))
            if self.progress.acts_cleared > prev_progress.acts_cleared:
                self._credit_reward(HEART_ACT_CLEAR_BONUS * (self.progress.acts_cleared - prev_progress.acts_cleared))
            if not self.act4_entry_credited and self.progress.furthest_act >= 4:
                self.act4_entry_credited = True
                self._credit_reward(HEART_ACT4_ENTRY_BONUS)

            if outcome == "death":
                return self._finish("death", sum(s.reward for s in self.steps) + self.pending_reward)
            if outcome == "act3_clear":
                return self._finish("act3_clear", sum(s.reward for s in self.steps) + self.pending_reward)
            if outcome == "heart_clear":
                self._credit_reward(HEART_WIN_BONUS)
                return self._finish("heart_clear", sum(s.reward for s in self.steps) + self.pending_reward)

        if outcome != "ongoing" or not d.actions:
            return self._finish(
                "error",
                None,
                error=f"Invalid terminal boundary: outcome={outcome}, actions={len(d.actions)}",
            )

        if self.accepted >= max_actions:
            return self._finish("cutoff", None, error=f"Action budget {max_actions} exhausted")

        return False

    def advance_forced(self, max_actions: int) -> None:
        """Execute 1-action forced transitions without entering the policy trajectory."""
        while self.done is None:
            if self.update_public_progress_and_check_terminal(max_actions):
                return
            if len(self.decision.actions) != 1:
                return
            self._apply_action(0, record_behavior=True)

    def _apply_action(
        self, legal_index: int, *, record_behavior: bool, p_smith: float | None = None
    ) -> None:
        before = None if isinstance(self.decision, CombatStep) else self.decision.observation
        action = self.decision.actions[legal_index]
        desc = PolicyAction.from_action(action)
        if record_behavior:
            self._record_behavior(before, desc, p_smith=p_smith)
        try:
            nxt = self.state.advance(action)
        except (ValueError, RuntimeError) as exc:
            self._finish("error", None, error=f"{type(exc).__name__}: {exc}")
            return
        self.accepted += 1
        after = None if isinstance(nxt, CombatStep) else nxt.observation
        if desc.kind == "leave_shop":
            ctx = self.decision if isinstance(self.decision, CombatStep) else self.decision.observation.context
            self.finished_shop = (ctx.act, ctx.floor)
        elif desc.kind == "choose_map_node":
            self.finished_shop = None
            if before is not None and before.kind == "map" and desc.node_slot is not None:
                self.room_kind = before.screen.nodes[desc.node_slot].room_kind
        self.closed_cards = self.closed_cards.advanced(before, desc, after)
        if before is not None and before.kind != "combat":
            self.previous_macro = desc
        self.decision = nxt

    def _record_behavior(self, obs, desc: PolicyAction, *, p_smith: float | None = None) -> None:
        if obs is None or obs.kind == "combat":
            if desc.kind == "use_potion_slot":
                self.behavior.combat_potions_used += 1
            return
        if obs.kind == "rest":
            if len(self.decision.actions) > 1:
                self.behavior.rest_total += 1
                has_heal = any(a.kind == "rest_heal" for a in self.decision.actions)
                has_smith = any(a.kind == "rest_smith" for a in self.decision.actions)
                if has_heal:
                    hpf = obs.context.player_hp / max(1, obs.context.player_max_hp)
                    band = 0 if hpf < 0.25 else 1 if hpf < 0.50 else 2 if hpf < 0.75 else 3
                    self.behavior.rest_opp_by_band[band] += 1
                    if desc.kind == "rest_heal":
                        self.behavior.rest_heal_by_band[band] += 1
                if has_heal and has_smith:
                    hpf = obs.context.player_hp / max(1, obs.context.player_max_hp)
                    band = 0 if hpf < 0.25 else 1 if hpf < 0.50 else 2 if hpf < 0.75 else 3
                    self.behavior.rest_opt_total += 1
                    self.behavior.rest_opt_count_by_band[band] += 1
                    if desc.kind == "rest_smith":
                        self.behavior.rest_opt_smith += 1
                    if p_smith is not None:
                        self.behavior.rest_opt_p_smith_sum += p_smith
                        self.behavior.rest_opt_p_smith_by_band[band] += p_smith
                    no_dream = not any(r.content_key == RelicKey.DREAM_CATCHER for r in obs.context.relics)
                    if obs.context.player_hp == obs.context.player_max_hp and no_dream:
                        self.behavior.rest_fullhp_opt_total += 1
                        if desc.kind == "rest_heal":
                            self.behavior.rest_fullhp_opt_heal += 1
                        if p_smith is not None:
                            self.behavior.rest_fullhp_p_smith_sum += p_smith
                if desc.kind == "rest_smith":
                    self.behavior.rest_smith += 1
        elif desc.kind == "take_card_reward":
            self.behavior.card_taken += 1
        elif desc.kind == "close_card_reward":
            self.behavior.card_closed += 1
        elif desc.kind == "choose_map_node":
            self.behavior.map_nodes += 1
            if obs.kind == "map" and desc.node_slot is not None:
                if obs.screen.nodes[desc.node_slot].room_kind == "elite":
                    self.behavior.elite_nodes += 1
        elif desc.kind == "open_shop_remove":
            self.behavior.shop_removes += 1


@torch.no_grad()
def collect_episodes(
    seeds: list[str],
    policy_seeds: list[int],
    combat_actor: CombatActor,
    macro_actor: MacroActor,
    *,
    device: torch.device,
    objective: Objective = "act1",
    greedy: bool = False,
    max_actions: int | None = None,
    env_master_seed: int = 20261230,
) -> list[EpisodeResult]:
    """Cooperatively batch actor forwards on a single device across all seeds in the batch."""
    if objective not in ("act1", "heart"):
        raise ValueError(f"Unsupported objective: {objective}")
    limit = (MAX_ACTIONS_HEART if objective == "heart" else MAX_ACTIONS_ACT1) if max_actions is None else max_actions
    final_act = objective == "heart"
    combat_actor.eval()
    macro_actor.eval()
    runners: list[_EpisodeRunner] = []
    for seed, pseed in zip(seeds, policy_seeds, strict=True):
        gen = torch.Generator(device=device).manual_seed(pseed)
        env_seed = episode_environment_seed(env_master_seed, seed)
        state = State.new(seed, ascension=0, final_act=final_act, training_rng_seed=env_seed)
        dec = state.decision()
        r = _EpisodeRunner(seed=seed, objective=objective, state=state, decision=dec, rng=gen)
        r.advance_forced(limit)
        runners.append(r)

    while True:
        combat_wave: list[_EpisodeRunner] = []
        macro_wave: list[_EpisodeRunner] = []
        for r in runners:
            if r.done is not None:
                continue
            screen_kind = r.decision.kind if isinstance(r.decision, CombatStep) else r.decision.observation.kind
            if screen_kind == "combat":
                combat_wave.append(r)
            else:
                macro_wave.append(r)
        if not combat_wave and not macro_wave:
            break

        if combat_wave:
            batch = NumericBatch(State.numeric_decisions([r.state for r in combat_wave]))
            revs = [r.decision.revision for r in combat_wave]
            counts = [len(r.decision.actions) for r in combat_wave]
            ctxs = [r.run_context_vector() for r in combat_wave]
            samples, legal_lists = slice_combat_batch(batch, revs, counts, ctxs)
            packed_batch, candidates, ctx_arr, elig_arr = pack_combat_samples(samples)
            choices, lps = combat_actor.act(
                packed_batch,
                candidates,
                ctx_arr,
                elig_arr,
                greedy=greedy,
                generators=[r.rng for r in combat_wave],
            )
            for r, sample, legal_idx, choice, lp in zip(combat_wave, samples, legal_lists, choices, lps, strict=True):
                d = r.decision
                if isinstance(d, CombatStep):
                    act, floor, hpf = d.act, d.floor, d.player_hp / max(1, r.max_hp)
                else:
                    ctx = d.observation.context
                    act, floor, hpf = ctx.act, ctx.floor, ctx.player_hp / max(1, ctx.player_max_hp)
                r.steps.append(
                    StepRecord(
                        owner="combat",
                        sample=sample,
                        action=choice,
                        log_prob=lp,
                        reward=r.pending_reward,
                        act=act,
                        floor=floor,
                        hp_fraction=hpf,
                    )
                )
                r.pending_reward = 0.0
                r._apply_action(legal_idx[choice], record_behavior=True)
                r.advance_forced(limit)

        if macro_wave:
            macro_inputs: list[MacroInput] = []
            for r in macro_wave:
                assert not isinstance(r.decision, CombatStep)
                obs = r.decision.observation
                descs = tuple(PolicyAction.from_action(a) for a in r.decision.actions)
                mi = encode_macro(
                    obs,
                    descs,
                    previous=r.previous_macro,
                    shop_finished=r.finished_shop == (obs.context.act, obs.context.floor),
                    closed_card_rewards=r.closed_cards,
                    avoid_prismatic=True,
                )
                macro_inputs.append(mi)
            mbatch = pack_macro_inputs(macro_inputs, device)
            choices, lps, p_smiths = macro_actor.act(
                mbatch,
                greedy=greedy,
                generators=[r.rng for r in macro_wave],
            )
            for r, mi, choice, lp, ps in zip(macro_wave, macro_inputs, choices, lps, p_smiths, strict=True):
                assert not isinstance(r.decision, CombatStep)
                ctx = r.decision.observation.context
                r.steps.append(
                    StepRecord(
                        owner="macro",
                        sample=mi,
                        action=choice,
                        log_prob=lp,
                        reward=r.pending_reward,
                        act=ctx.act,
                        floor=ctx.floor,
                        hp_fraction=ctx.player_hp / max(1, ctx.player_max_hp),
                    )
                )
                r.pending_reward = 0.0
                r._apply_action(choice, record_behavior=True, p_smith=ps)
                r.advance_forced(limit)

    return [r.done for r in runners if r.done is not None]


def collect_act1_episodes(
    seeds: list[str],
    policy_seeds: list[int],
    combat_actor: CombatActor,
    macro_actor: MacroActor,
    *,
    device: torch.device,
    greedy: bool = False,
    max_actions: int = MAX_ACTIONS_ACT1,
    env_master_seed: int = 20261230,
) -> list[EpisodeResult]:
    return collect_episodes(
        seeds,
        policy_seeds,
        combat_actor,
        macro_actor,
        device=device,
        objective="act1",
        greedy=greedy,
        max_actions=max_actions,
        env_master_seed=env_master_seed,
    )
