"""Wave-batched natural A0 Act-1 & Heart collector (native Rust pool + Python reference)."""

import hashlib
import importlib
import math
import random
import time
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import Any, Literal

import numpy as np
import torch
from sts_sim import CombatStep, Decision, MonsterKey, RelicKey, State

from combat_encoder import (
    ACTION_KIND,
    ACTION_LEGAL_INDEX,
    ACTION_OWNER,
    ACTION_REVISION,
    RUN_CONTEXT_DIM,
    CombatBatch,
    CombatRowRef,
    NumericBatch,
    _group_bounds,
    _USE_POTION_CODE,
    build_combat_batch,
    collate_combat_refs_host,
)
from macro_encoder import (
    ClosedCardRewards,
    MacroBatch,
    MacroInput,
    PolicyAction,
    encode_macro,
    pack_macro_inputs,
    pack_macro_inputs_host,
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
    sample: CombatRowRef | MacroInput
    action: int  # index into candidates (combat) or legal actions (macro)
    log_prob: float
    reward: float = 0.0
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
        cleared = 3 if ctx.outcome in ("act3_clear", "heart_clear") else min(3, max(0, ctx.act - 1))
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


def compute_mc_returns(episodes: list[EpisodeResult]) -> tuple[list[float], list[float]]:
    """Exact undiscounted causal reward-to-go G_t = sum_{k>=t} r_k across each unified episode."""
    combat_returns: list[float] = []
    macro_returns: list[float] = []
    for ep in episodes:
        if ep.total_reward is None:
            raise ValueError("Cannot compute returns for incomplete/errored episode")
        running = 0.0
        step_returns = [0.0] * len(ep.steps)
        for t in range(len(ep.steps) - 1, -1, -1):
            running += ep.steps[t].reward
            step_returns[t] = running
        if ep.steps and not math.isclose(step_returns[0], ep.total_reward, abs_tol=1e-6, rel_tol=1e-5):
            raise ValueError(f"Return-to-go mismatch: G_0={step_returns[0]} vs total={ep.total_reward}")
        for step, ret in zip(ep.steps, step_returns, strict=True):
            (combat_returns if step.owner == "combat" else macro_returns).append(ret)
    return combat_returns, macro_returns


@dataclass
class _EpisodeRunner:
    seed: str
    objective: Objective
    state: State
    decision: Decision | CombatStep
    py_rng: random.Random
    steps: list[StepRecord] = field(default_factory=list)
    total_reward_acc: float = 0.0
    accepted: int = 0
    furthest_act1_floor: int = 0
    progress: RunProgress = field(default_factory=RunProgress)
    act4_entry_credited: bool = False
    previous_macro: PolicyAction | None = None
    finished_shop: tuple[int, int] | None = None
    closed_cards: ClosedCardRewards = field(default_factory=ClosedCardRewards)
    behavior: BehaviorCounts = field(default_factory=BehaviorCounts)
    # Public history tracked across macro -> combat transitions (never hidden state).
    act: int = 1
    floor: int = 0
    keys_vec: tuple[float, float, float] = (0.0, 0.0, 0.0)
    in_combat: bool = False
    deck_size: int = 10
    upgrades: int = 0
    _last_deck: object = None
    room_kind: str = "combat"
    pending_reward: float = 0.0
    done: EpisodeResult | None = None

    def run_context_vector(self) -> np.ndarray:
        return np.array(
            [
                self.act / 4.0,
                self.floor / 55.0,
                self.deck_size / 40.0,
                float(self.room_kind == "elite"),
                float(self.room_kind == "boss"),
                self.keys_vec[0],
                self.keys_vec[1],
                self.keys_vec[2],
            ],
            dtype=np.float32,
        )

    def _credit_reward(self, delta: float) -> None:
        if delta == 0.0:
            return
        self.total_reward_acc += delta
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
            act, floor, outcome, keys = d.act, d.floor, d.outcome, d.keys
            self.in_combat = True
        else:
            ctx = d.observation.context
            act, floor, outcome, keys = ctx.act, ctx.floor, ctx.outcome, ctx.keys
            self.in_combat = d.observation.kind == "combat"
            if ctx.deck is not self._last_deck:
                self._last_deck = ctx.deck
                self.deck_size = len(ctx.deck)
                self.upgrades = sum(1 for c in ctx.deck if c.upgrade_level > 0 or c.content_key.value.endswith("+"))
        if self.in_combat and floor in (16, 33, 50, 55):
            self.room_kind = "boss"
        self.act, self.floor = act, floor
        self.keys_vec = (float(keys.ruby), float(keys.emerald), float(keys.sapphire))

        prev_progress = self.progress
        self.progress = prev_progress.observed(d)

        if self.objective == "act1":
            if act == 1 and floor > self.furthest_act1_floor:
                new_floor = min(floor, ACT1_BOSS_FLOOR)
                if new_floor > self.furthest_act1_floor:
                    self._credit_reward((new_floor - self.furthest_act1_floor) / float(ACT1_BOSS_FLOOR))
                    self.furthest_act1_floor = new_floor
            if outcome == "death":
                return self._finish("death", self.total_reward_acc)
            if act >= 2:
                self._credit_reward(max(0, ACT1_BOSS_FLOOR - self.furthest_act1_floor) / float(ACT1_BOSS_FLOOR) + ACT1_CLEAR_BONUS)
                self.furthest_act1_floor = ACT1_BOSS_FLOOR
                return self._finish("act1_clear", self.total_reward_acc)
        else:
            if act == 1 and floor > self.furthest_act1_floor:
                self.furthest_act1_floor = min(floor, ACT1_BOSS_FLOOR)
            old_fl, new_fl = min(prev_progress.furthest_floor, HEART_PROGRESS_FLOOR), min(self.progress.furthest_floor, HEART_PROGRESS_FLOOR)
            if new_fl > old_fl:
                self._credit_reward(HEART_PROGRESS_SCALE * (new_fl - old_fl) / float(HEART_PROGRESS_FLOOR))
            if self.progress.acts_cleared > prev_progress.acts_cleared:
                self._credit_reward(HEART_ACT_CLEAR_BONUS * (self.progress.acts_cleared - prev_progress.acts_cleared))
            if not self.act4_entry_credited and self.progress.furthest_act >= 4:
                self.act4_entry_credited = True
                self._credit_reward(HEART_ACT4_ENTRY_BONUS)
            if outcome == "death":
                return self._finish("death", self.total_reward_acc)
            if outcome == "act3_clear":
                return self._finish("act3_clear", self.total_reward_acc)
            if outcome == "heart_clear":
                self._credit_reward(HEART_WIN_BONUS)
                return self._finish("heart_clear", self.total_reward_acc)

        if outcome != "ongoing" or not d.actions:
            return self._finish("error", None, error=f"Invalid terminal boundary: outcome={outcome}, actions={len(d.actions)}")
        if self.accepted >= max_actions:
            return self._finish("cutoff", None, error=f"Action budget {max_actions} exhausted")
        return False

    def advance_forced(self, max_actions: int) -> None:
        while self.done is None:
            if self.update_public_progress_and_check_terminal(max_actions) or len(self.decision.actions) != 1:
                return
            self._apply_action(0)

    def _apply_action(self, legal_index: int, *, p_smith: float | None = None, desc: PolicyAction | None = None) -> None:
        before = None if isinstance(self.decision, CombatStep) else self.decision.observation
        action = self.decision.actions[legal_index]
        if desc is None:
            desc = PolicyAction.from_action(action)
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
        if obs.kind == "rest" and len(self.decision.actions) > 1:
            self.behavior.rest_total += 1
            has_heal = any(a.kind == "rest_heal" for a in self.decision.actions)
            has_smith = any(a.kind == "rest_smith" for a in self.decision.actions)
            hpf = obs.context.player_hp / max(1, obs.context.player_max_hp)
            band = 0 if hpf < 0.25 else 1 if hpf < 0.50 else 2 if hpf < 0.75 else 3
            if has_heal:
                self.behavior.rest_opp_by_band[band] += 1
                if desc.kind == "rest_heal":
                    self.behavior.rest_heal_by_band[band] += 1
            if has_heal and has_smith:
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
            if obs.kind == "map" and desc.node_slot is not None and obs.screen.nodes[desc.node_slot].room_kind == "elite":
                self.behavior.elite_nodes += 1
        elif desc.kind == "open_shop_remove":
            self.behavior.shop_removes += 1


def _handle_combat_step_error(wave: list[_EpisodeRunner], old_revs: list[int], exc: Exception, limit: int) -> None:
    marked = False
    for r, old_rev in zip(wave, old_revs, strict=True):
        if r.state.revision == old_rev:
            r._finish("error", None, error=f"{type(exc).__name__}: {exc}")
            marked = True
        else:
            r.accepted += 1
            r.decision = r.state.decision()
            r.advance_forced(limit)
    if not marked and wave:
        wave[0]._finish("error", None, error=f"{type(exc).__name__}: {exc}")


def _advance_forced_combat_numeric(
    forced: list[tuple[_EpisodeRunner, int, int, int]], limit: int
) -> list[_EpisodeRunner]:
    """Step 1-action forced combat turns via State.numeric_steps without typed Decision decoding."""
    still_in_combat: list[_EpisodeRunner] = []
    pending = forced
    while pending:
        wave_r = [x[0] for x in pending]
        step_idx, step_rev = [x[1] for x in pending], [x[2] for x in pending]
        for r, _, _, kind_code in pending:
            if kind_code == _USE_POTION_CODE:
                r.behavior.combat_potions_used += 1
        try:
            nxt_p = State.numeric_steps([r.state for r in wave_r], step_idx, step_rev)
        except (ValueError, RuntimeError) as exc:
            _handle_combat_step_error(wave_r, step_rev, exc, limit)
            break
        nb = NumericBatch(nxt_p)
        nar = nb.action_rows
        nab = _group_bounds(nar[:, ACTION_OWNER], len(wave_r))
        mset = set(nb.model_rows)
        nxt_pending: list[tuple[_EpisodeRunner, int, int, int]] = []
        for i, r in enumerate(wave_r):
            r.accepted += 1
            a0, a1 = int(nab[i]), int(nab[i + 1])
            if i in mset:
                if a1 - a0 == 0:
                    r._finish("error", None, error="Invalid terminal boundary: 0 combat actions")
                elif r.accepted >= limit:
                    r._finish("cutoff", None, error=f"Action budget {limit} exhausted")
                elif a1 - a0 == 1:
                    nxt_pending.append((r, int(nar[a0, ACTION_LEGAL_INDEX]), int(nar[a0, ACTION_REVISION]), int(nar[a0, ACTION_KIND])))
                else:
                    still_in_combat.append(r)
            else:
                r.decision = r.state.decision()
                r.advance_forced(limit)
                if r.done is None and r.in_combat:
                    still_in_combat.append(r)
        pending = nxt_pending
    return still_in_combat


@dataclass
class CollectedBatch:
    """Episode summaries plus host-collated combat/macro batches and unified step stream."""

    episodes: list[EpisodeResult]
    combat_chunks: list[CombatBatch[np.ndarray]]
    combat_actions: np.ndarray
    combat_log_probs: np.ndarray
    combat_returns: np.ndarray
    macro_chunks: list[MacroBatch[np.ndarray]]
    macro_actions: np.ndarray
    macro_log_probs: np.ndarray
    macro_returns: np.ndarray
    step_is_macro: np.ndarray
    step_rewards: np.ndarray
    step_dones: np.ndarray


def _empty_collected_batch(episodes: list[EpisodeResult]) -> CollectedBatch:
    empty_i = np.empty(0, dtype=np.int64)
    empty_f = np.empty(0, dtype=np.float32)
    empty_b = np.empty(0, dtype=np.bool_)
    return CollectedBatch(
        episodes=episodes,
        combat_chunks=[],
        combat_actions=empty_i,
        combat_log_probs=empty_f,
        combat_returns=empty_f,
        macro_chunks=[],
        macro_actions=empty_i,
        macro_log_probs=empty_f,
        macro_returns=empty_f,
        step_is_macro=empty_b,
        step_rewards=empty_f,
        step_dones=empty_b,
    )


def _pack_collected_batch(episodes: list[EpisodeResult], record_steps: bool) -> CollectedBatch:
    stripped = [replace(ep, steps=[]) for ep in episodes]
    if not record_steps or any(ep.total_reward is None for ep in episodes):
        return _empty_collected_batch(stripped)
    empty_i = np.empty(0, dtype=np.int64)
    empty_f = np.empty(0, dtype=np.float32)
    empty_b = np.empty(0, dtype=np.bool_)
    c_rets, m_rets = compute_mc_returns(episodes)
    c_refs: list[CombatRowRef] = []
    c_acts: list[int] = []
    c_lps: list[float] = []
    m_inps: list[MacroInput] = []
    m_acts: list[int] = []
    m_lps: list[float] = []
    s_is_macro: list[bool] = []
    s_rewards: list[float] = []
    s_dones: list[bool] = []
    for ep in episodes:
        n_steps = len(ep.steps)
        for idx, st in enumerate(ep.steps):
            s_is_macro.append(st.owner == "macro")
            s_rewards.append(st.reward)
            s_dones.append(idx == n_steps - 1)
            if st.owner == "combat":
                assert isinstance(st.sample, CombatRowRef)
                c_refs.append(st.sample)
                c_acts.append(st.action)
                c_lps.append(st.log_prob)
            else:
                assert isinstance(st.sample, MacroInput)
                m_inps.append(st.sample)
                m_acts.append(st.action)
                m_lps.append(st.log_prob)
    return CollectedBatch(
        episodes=stripped,
        combat_chunks=[collate_combat_refs_host(c_refs)] if c_refs else [],
        combat_actions=np.asarray(c_acts, dtype=np.int64) if c_refs else empty_i,
        combat_log_probs=np.asarray(c_lps, dtype=np.float32) if c_refs else empty_f,
        combat_returns=np.asarray(c_rets, dtype=np.float32) if c_refs else empty_f,
        macro_chunks=[pack_macro_inputs_host(m_inps)] if m_inps else [],
        macro_actions=np.asarray(m_acts, dtype=np.int64) if m_inps else empty_i,
        macro_log_probs=np.asarray(m_lps, dtype=np.float32) if m_inps else empty_f,
        macro_returns=np.asarray(m_rets, dtype=np.float32) if m_inps else empty_f,
        step_is_macro=np.asarray(s_is_macro, dtype=np.bool_) if s_is_macro else empty_b,
        step_rewards=np.asarray(s_rewards, dtype=np.float32) if s_rewards else empty_f,
        step_dones=np.asarray(s_dones, dtype=np.bool_) if s_dones else empty_b,
    )


@torch.inference_mode()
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
    record_steps: bool = True,
    ascension: int = 0,
) -> CollectedBatch:
    """Cooperatively batch actor forwards across all seeds using parallel Rust numeric_steps."""
    if objective not in ("act1", "heart"):
        raise ValueError(f"Unsupported objective: {objective}")
    limit = (MAX_ACTIONS_HEART if objective == "heart" else MAX_ACTIONS_ACT1) if max_actions is None else max_actions
    final_act = objective == "heart"
    combat_actor.eval()
    macro_actor.eval()

    runners: list[_EpisodeRunner] = []
    for seed, pseed in zip(seeds, policy_seeds, strict=True):
        state = State.new(
            seed,
            ascension=ascension,
            final_act=final_act,
            training_rng_seed=episode_environment_seed(env_master_seed, seed),
        )
        r = _EpisodeRunner(seed=seed, objective=objective, state=state, decision=state.decision(), py_rng=random.Random(pseed))
        r.advance_forced(limit)
        runners.append(r)

    while True:
        combat_wave = [r for r in runners if r.done is None and r.in_combat]
        macro_wave = [r for r in runners if r.done is None and not r.in_combat]
        if not combat_wave and not macro_wave:
            break

        if len(macro_wave) > len(combat_wave):
            macro_inputs: list[MacroInput] = []
            macro_descs: list[tuple[PolicyAction, ...]] = []
            for r in macro_wave:
                assert not isinstance(r.decision, CombatStep)
                obs = r.decision.observation
                descs = tuple(PolicyAction.from_action(a) for a in r.decision.actions)
                macro_descs.append(descs)
                macro_inputs.append(
                    encode_macro(
                        obs,
                        descs,
                        previous=r.previous_macro,
                        shop_finished=r.finished_shop == (obs.context.act, obs.context.floor),
                        closed_card_rewards=r.closed_cards,
                        avoid_prismatic=True,
                    )
                )
            uniforms_m = (
                None
                if greedy
                else np.fromiter((r.py_rng.random() for r in macro_wave for _ in (0, 1)), dtype=np.float32, count=2 * len(macro_wave)).reshape(-1, 2)
            )
            choices, lps, p_smiths = macro_actor.act(pack_macro_inputs(macro_inputs, device), greedy=greedy, uniforms=uniforms_m)
            for r, mi, descs, choice, lp, ps in zip(macro_wave, macro_inputs, macro_descs, choices, lps, p_smiths, strict=True):
                assert not isinstance(r.decision, CombatStep)
                if record_steps:
                    ctx = r.decision.observation.context
                    r.steps.append(StepRecord("macro", mi, choice, lp, r.pending_reward, ctx.act, ctx.floor, ctx.player_hp / max(1, ctx.player_max_hp)))
                    r.pending_reward = 0.0
                r._apply_action(choice, p_smith=ps, desc=descs[choice])
                r.advance_forced(limit)
            continue

        payload = State.numeric_decisions([r.state for r in combat_wave])
        while combat_wave:
            num_batch = NumericBatch(payload)
            revs = [r.state.revision for r in combat_wave]
            act_b = _group_bounds(num_batch.action_rows[:, ACTION_OWNER], len(combat_wave))
            counts = [int(act_b[i + 1] - act_b[i]) for i in range(len(combat_wave))]
            host_batch, legal_lists = build_combat_batch(
                num_batch, np.stack([r.run_context_vector() for r in combat_wave], axis=0), revs, counts
            )
            uniforms = None if greedy else np.fromiter((r.py_rng.random() for r in combat_wave), dtype=np.float32, count=len(combat_wave))
            choices, lps = combat_actor.act(host_batch.to_device(device), greedy=greedy, uniforms=uniforms)

            p_tbl = num_batch.table("player", 6)
            hp_col, max_hp_col = p_tbl[:, 0], p_tbl[:, 1]
            step_idx: list[int] = []
            for row_i, (r, lidx, choice, lp) in enumerate(zip(combat_wave, legal_lists, choices, lps, strict=True)):
                if record_steps:
                    r.steps.append(
                        StepRecord(
                            "combat",
                            CombatRowRef(host_batch, row_i),
                            choice,
                            lp,
                            r.pending_reward,
                            r.act,
                            r.floor,
                            int(hp_col[row_i]) / max(1, int(max_hp_col[row_i])),
                        )
                    )
                    r.pending_reward = 0.0
                if int(host_batch.cand_kind[row_i, choice]) == _USE_POTION_CODE:
                    r.behavior.combat_potions_used += 1
                step_idx.append(lidx[choice])

            try:
                nxt_payload = State.numeric_steps([r.state for r in combat_wave], step_idx, revs)
            except (ValueError, RuntimeError) as exc:
                _handle_combat_step_error(combat_wave, revs, exc, limit)
                break

            nxt_batch = NumericBatch(nxt_payload)
            nxt_arows = nxt_batch.action_rows
            nxt_act_b = _group_bounds(nxt_arows[:, ACTION_OWNER], len(combat_wave))
            mset = set(nxt_batch.model_rows)
            continuing: list[_EpisodeRunner] = []
            forced: list[tuple[_EpisodeRunner, int, int, int]] = []
            all_cont = True
            for i, r in enumerate(combat_wave):
                r.accepted += 1
                a0, a1 = int(nxt_act_b[i]), int(nxt_act_b[i + 1])
                if i in mset:
                    if a1 - a0 == 0:
                        all_cont = False
                        r._finish("error", None, error="Invalid terminal boundary: 0 combat actions")
                    elif r.accepted >= limit:
                        all_cont = False
                        r._finish("cutoff", None, error=f"Action budget {limit} exhausted")
                    elif a1 - a0 == 1:
                        all_cont = False
                        forced.append((r, int(nxt_arows[a0, ACTION_LEGAL_INDEX]), int(nxt_arows[a0, ACTION_REVISION]), int(nxt_arows[a0, ACTION_KIND])))
                    else:
                        continuing.append(r)
                else:
                    all_cont = False
                    r.decision = r.state.decision()
                    r.advance_forced(limit)
                    if r.done is None and r.in_combat:
                        continuing.append(r)

            if forced:
                continuing.extend(_advance_forced_combat_numeric(forced, limit))
            combat_wave = continuing
            if not combat_wave:
                break
            if all_cont:
                payload = nxt_payload
            else:
                if sum(1 for r in runners if r.done is None and not r.in_combat) > len(combat_wave):
                    break
                payload = State.numeric_decisions([r.state for r in combat_wave])

    return _pack_collected_batch([r.done for r in runners if r.done is not None], record_steps)


def _load_sts_rollout() -> Any | None:
    try:
        return importlib.import_module("_sts_rollout")
    except ImportError:
        return None


def rust_rollout_available() -> bool:
    """Return True if the native `_sts_rollout` Rust extension module is importable."""
    return _load_sts_rollout() is not None


def _episode_from_rust(d: dict[str, Any]) -> EpisodeResult:
    return EpisodeResult(
        seed=str(d["seed"]),
        status=d["status"],
        steps=[],
        total_reward=d["total_reward"],
        accepted_actions=int(d["accepted_actions"]),
        furthest_act1_floor=int(d["furthest_act1_floor"]),
        final_deck_size=int(d["final_deck_size"]),
        final_upgrades=int(d["final_upgrades"]),
        behavior=BehaviorCounts(**d["behavior"]),
        progress=RunProgress(**d["progress"]),
        error=d["error"],
    )


class RustRolloutCollector:
    """Native Rust rollout pool + fair combat/macro encoders feeding centralized GPU/CPU inference."""

    def __init__(
        self,
        num_threads: int | None = None,
        *,
        batch_timeout_s: float = 180.0,
        hang_dump_dir: Path | None = None,
    ) -> None:
        mod = _load_sts_rollout()
        if mod is None:
            raise RuntimeError(
                "Native `_sts_rollout` extension is not built. Run `uv sync --project rl` "
                "(or pass `--collect-workers 0` to use the pure-Python reference collector)."
            )
        if num_threads is not None and num_threads < 1:
            raise ValueError("num_threads must be >= 1")
        if batch_timeout_s <= 0.0:
            raise ValueError("batch_timeout_s must be > 0")
        self._pool: Any = mod.RolloutPool(num_threads)
        self.num_threads: int = int(self._pool.num_threads)
        self.batch_timeout_s: float = float(batch_timeout_s)
        self.hang_dump_dir: Path | None = hang_dump_dir

    def _timeout_result(
        self,
        seeds: list[str],
        policy_seeds: list[int],
        combat_actor: CombatActor,
        macro_actor: MacroActor,
        *,
        objective: Objective,
        greedy: bool,
        max_actions: int,
        env_master_seed: int,
    ) -> CollectedBatch:
        dump_note = ""
        if self.hang_dump_dir is not None:
            dump_path = self.hang_dump_dir / f"hang_repro_{int(time.time())}.pt"
            torch.save(
                {
                    "combat_actor": combat_actor.state_dict(),
                    "macro_actor": macro_actor.state_dict(),
                    "seeds": seeds,
                    "policy_seeds": policy_seeds,
                    "objective": objective,
                    "greedy": greedy,
                    "max_actions": max_actions,
                    "env_master_seed": env_master_seed,
                },
                dump_path,
            )
            dump_note = f" (repro saved to {dump_path})"
        msg = f"Rollout timed out after {self.batch_timeout_s:.1f}s{dump_note}"
        print(f"[WARN watchdog] {msg}", flush=True)
        return _empty_collected_batch(
            [EpisodeResult(s, "error", [], None, 0, 0, 0, 0, BehaviorCounts(), error=msg) for s in seeds]
        )

    @torch.no_grad()
    def collect(
        self,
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
        record_steps: bool = True,
    ) -> CollectedBatch:
        if objective not in ("act1", "heart"):
            raise ValueError(f"Unsupported objective: {objective}")
        if len(seeds) != len(policy_seeds):
            raise ValueError("seeds and policy_seeds must have the same length")
        if not seeds:
            return _empty_collected_batch([])
        limit = (MAX_ACTIONS_HEART if objective == "heart" else MAX_ACTIONS_ACT1) if max_actions is None else max_actions
        combat_actor.eval()
        macro_actor.eval()
        deadline = time.monotonic() + self.batch_timeout_s

        def remaining_ms() -> int:
            rem = deadline - time.monotonic()
            if rem <= 0.0:
                raise TimeoutError("Rollout batch deadline exceeded")
            return max(1, int(rem * 1000.0))

        try:
            self._pool.start_batch(
                seeds,
                [int(s) for s in policy_seeds],
                objective=objective,
                max_actions=limit,
                env_master_seed=env_master_seed,
                record_steps=record_steps,
                greedy=greedy,
                timeout_ms=remaining_ms(),
            )

            while (wave := self._pool.next_wave(timeout_ms=remaining_ms())) is not None:
                kind, bdict, u_bytes, _ep_indices = wave
                if kind == "combat":
                    cb = CombatBatch.from_packed_buffers(bdict, device=device)
                    uniforms = None if greedy else np.frombuffer(u_bytes, dtype=np.float32).copy()
                    choices, lps = combat_actor.act(cb, greedy=greedy, uniforms=uniforms)
                    self._pool.step_wave(choices, lps, None, timeout_ms=remaining_ms())
                else:
                    mb = MacroBatch.from_packed_buffers(bdict, device=device)
                    uniforms_m = None if greedy else np.frombuffer(u_bytes, dtype=np.float32).reshape(-1, 2).copy()
                    choices, lps, p_smiths = macro_actor.act(mb, greedy=greedy, uniforms=uniforms_m)
                    self._pool.step_wave(choices, lps, p_smiths, timeout_ms=remaining_ms())
        except TimeoutError:
            return self._timeout_result(
                seeds,
                policy_seeds,
                combat_actor,
                macro_actor,
                objective=objective,
                greedy=greedy,
                max_actions=limit,
                env_master_seed=env_master_seed,
            )

        fin = self._pool.finish_batch()
        episodes = [_episode_from_rust(ep) for ep in fin["episodes"]]
        cb_raw = fin["combat_batch"]
        mb_raw = fin["macro_batch"]
        return CollectedBatch(
            episodes=episodes,
            combat_chunks=[CombatBatch.from_packed_buffers(cb_raw, device=None)] if cb_raw is not None else [],
            combat_actions=np.frombuffer(fin["combat_actions"], dtype=np.int64).copy(),
            combat_log_probs=np.frombuffer(fin["combat_log_probs"], dtype=np.float32).copy(),
            combat_returns=np.frombuffer(fin["combat_returns"], dtype=np.float32).copy(),
            macro_chunks=[MacroBatch.from_packed_buffers(mb_raw, device=None)] if mb_raw is not None else [],
            macro_actions=np.frombuffer(fin["macro_actions"], dtype=np.int64).copy(),
            macro_log_probs=np.frombuffer(fin["macro_log_probs"], dtype=np.float32).copy(),
            macro_returns=np.frombuffer(fin["macro_returns"], dtype=np.float32).copy(),
            step_is_macro=np.frombuffer(fin["step_is_macro"], dtype=np.bool_).copy(),
            step_rewards=np.frombuffer(fin["step_rewards"], dtype=np.float32).copy(),
            step_dones=np.frombuffer(fin["step_dones"], dtype=np.bool_).copy(),
        )

    def close(self) -> None:
        self._pool = None

    def __enter__(self) -> "RustRolloutCollector":
        return self

    def __exit__(self, *args: object) -> None:
        self.close()
