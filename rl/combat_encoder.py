"""Public numeric v3 combat observation + action encoder with shuffleable per-state samples."""

from dataclasses import dataclass
from typing import get_args

import numpy as np
import torch
from sts_sim import ACTION_KINDS, CardKey, CounterKey, MonsterKey, PotionKey, PowerKey, RelicKey
from sts_sim.observations.combat import IntentCategory, SelectionKind, SlimeSize
from torch import Tensor, nn

NUMERIC_VERSION = 3
ACTION_ROW_WIDTH = 12
ACTION_OWNER = 0
ACTION_LEGAL_INDEX = 1
ACTION_KIND = 2
ACTION_HAND = 3
ACTION_POTION = 4
ACTION_OPTION = 5
ACTION_TARGET = 6
ACTION_REVISION = 11

CANDIDATE_WIDTH = 6
CANDIDATE_OWNER = 0
CANDIDATE_KIND = 1
CANDIDATE_TARGET = 5

RUN_CONTEXT_DIM = 8  # act/4, floor/55, deck_size/40, is_elite, is_boss, ruby, emerald, sapphire

N_CARDS = len(CardKey)
N_POWERS = len(PowerKey)
N_MONSTERS = len(MonsterKey)
N_RELICS = len(RelicKey)
N_POTIONS = len(PotionKey) + 1  # 0 = empty slot
N_COUNTERS = len(CounterKey)
COUNTER_LABELS = np.array([key.value for key in CounterKey])
N_INTENTS = 2 + len(get_args(IntentCategory))  # hidden, none, *categories
N_SLIME_SIZES = 1 + len(get_args(SlimeSize))  # None, *sizes
N_SELECTION_KINDS = 1 + len(get_args(SelectionKind))  # None, *kinds
SELECTION_KIND_NAMES = (None, *get_args(SelectionKind))
VARIABLE_COUNT_SELECTIONS = frozenset(
    {
        "forethought_put_any_on_draw",
        "scry",
        "gambling_chip",
        "purity_exhaust_up_to_three",
    }
)
KIND_CODE = {name: i for i, name in enumerate(ACTION_KINDS)}

CARD_TABLES = ("hand", "draw", "discard", "exhaust", "stasis", "selection_cards")
CARD_STATE_COLS = [2, 3, 4, 5, 7, 8, 9, 10, 11, 12, 17]
CARD_EMBED_DIM = 16
CARD_FEATURE_DIM = CARD_EMBED_DIM + len(CARD_STATE_COLS)

ENEMY_EMBED_DIM = 16
ENEMY_STATE_DIM = 4 + N_POWERS + N_INTENTS + 4 + N_SLIME_SIZES + 5
ENEMY_FEATURE_DIM = ENEMY_EMBED_DIM + ENEMY_STATE_DIM + CARD_FEATURE_DIM

RELIC_EMBED_DIM = 16
RELIC_COUNTER_SLOTS = 3
RELIC_FEATURE_DIM = RELIC_EMBED_DIM + RELIC_COUNTER_SLOTS

POTION_EMBED_DIM = 16
PLAYER_FEATURE_DIM = 6 + RUN_CONTEXT_DIM + N_POWERS

OBSERVATION_GROUPS = (
    "player",
    "hand",
    "draw",
    "discard",
    "exhaust",
    "enemies",
    "relics",
    "potions",
    "selection_context",
    "selection_options",
)


class NumericBatch:
    """Read-only view over a v3 numeric_decisions payload."""

    def __init__(self, payload: tuple) -> None:
        version, self.symbols, tables, self.model_rows = payload
        if version != NUMERIC_VERSION:
            raise ValueError(f"Unsupported numeric transport version: {version}")
        self.tables = {
            name: np.frombuffer(data, dtype=np.int64).reshape(-1, width)
            for name, (width, data) in tables.items()
        }
        self.size = len(self.model_rows)
        self.action_rows = self.table("action_rows", ACTION_ROW_WIDTH)

    @classmethod
    def from_tables(cls, tables: dict[str, np.ndarray], size: int) -> "NumericBatch":
        batch = cls((NUMERIC_VERSION, [], {}, list(range(size))))
        batch.tables = tables
        batch.action_rows = batch.table("action_rows", ACTION_ROW_WIDTH)
        return batch

    def __len__(self) -> int:
        return self.size

    def table(self, name: str, width: int) -> np.ndarray:
        arr = self.tables.get(name)
        if arr is None or len(arr) == 0:
            return np.empty((0, width), dtype=np.int64)
        if arr.shape[1] != width:
            raise ValueError(f"Table {name} expected width {width}, got {arr.shape[1]}")
        return arr

    def lengths(self, table: np.ndarray) -> list[int]:
        if len(table) == 0:
            return [0] * self.size
        return np.bincount(table[:, 0], minlength=self.size).tolist()


@dataclass(frozen=True, slots=True)
class CombatSample:
    """Self-contained public combat observation + legal candidates for arbitrary PPO minibatching."""

    player: np.ndarray  # [1, 6] int64
    player_powers: np.ndarray  # [P, 2] int64 (power_id, amount)
    hand: np.ndarray  # [H, 17] int64 (cols 1..17)
    draw: np.ndarray  # [D, 17]
    discard: np.ndarray  # [Di, 17]
    exhaust: np.ndarray  # [Ex, 17]
    selection_cards: np.ndarray  # [Sc, 17]
    stasis: np.ndarray  # [St, 18] int64 (col 0 = local enemy idx, cols 1..17)
    enemies: np.ndarray  # [E, 17] int64 (cols 1..17)
    enemy_powers: np.ndarray  # [EP, 3] int64 (local enemy idx, power_id, amount)
    relics: np.ndarray  # [R, 1] int64 (relic_id)
    relic_counters: np.ndarray  # [RC, 3] int64 (local relic idx, counter_id, value)
    potions: np.ndarray  # [Po, 2] int64 (potion_id, slot)
    selection_kind: int
    selection_options: np.ndarray  # [So, 1] int64 (slot)
    selected_slots: np.ndarray  # [Ss, 1] int64 (slot)
    candidates: np.ndarray  # [A, 5] int64 (kind, hand, potion, option, target)
    eligibility: np.ndarray  # [A] bool (public anti-toggle-loop mask; native legality unchanged)
    run_context: np.ndarray  # [RUN_CONTEXT_DIM] float32

    @property
    def num_actions(self) -> int:
        return int(len(self.candidates))


def _group_bounds(owners: np.ndarray, n_groups: int) -> np.ndarray:
    counts = np.bincount(owners, minlength=n_groups) if len(owners) else np.zeros(n_groups, dtype=np.int64)
    bounds = np.empty(n_groups + 1, dtype=np.int64)
    bounds[0] = 0
    np.cumsum(counts, out=bounds[1:])
    return bounds


def slice_combat_batch(
    batch: NumericBatch,
    expected_revisions: list[int],
    expected_action_counts: list[int],
    run_contexts: list[np.ndarray],
) -> tuple[list[CombatSample], list[list[int]]]:
    """Validate a NumericBatch and slice it into independent per-state CombatSamples.

    Returns (samples, legal_indices_per_state). Every legal action is kept in public order.
    """
    n = len(expected_revisions)
    if batch.model_rows != list(range(n)):
        raise ValueError("Combat numeric batch must represent every requested state once in order")
    rows = batch.action_rows
    if len(rows) == 0 or np.any(np.diff(rows[:, ACTION_OWNER]) < 0):
        raise ValueError("Combat action rows must be nonempty and owner-sorted")
    expected_owners = np.repeat(np.arange(n, dtype=np.int64), expected_action_counts)
    if not np.array_equal(rows[:, ACTION_OWNER], expected_owners):
        raise ValueError("Combat action row owners/counts mismatch")

    # Pre-slice all observation-owned tables by contiguous owner index.
    player = batch.table("player", 6)
    p_pow = batch.table("player_powers", 3)
    p_pow_b = _group_bounds(p_pow[:, 0], n)
    card_tbls = {name: batch.table(name, 18) for name in ("hand", "draw", "discard", "exhaust", "selection_cards")}
    card_b = {name: _group_bounds(tbl[:, 0], n) for name, tbl in card_tbls.items()}
    enemies = batch.table("enemies", 18)
    enemy_b = _group_bounds(enemies[:, 0], n)
    n_enemies_total = len(enemies)
    e_pow = batch.table("enemy_powers", 3)
    e_pow_b = _group_bounds(e_pow[:, 0], n_enemies_total)
    stasis = batch.table("stasis", 18)
    stasis_b = _group_bounds(stasis[:, 0], n_enemies_total)
    relics = batch.table("relics", 2)
    relic_b = _group_bounds(relics[:, 0], n)
    n_relics_total = len(relics)
    r_cnt = batch.table("relic_counters", 3)
    r_cnt_b = _group_bounds(r_cnt[:, 0], n_relics_total)
    potions = batch.table("potions", 3)
    pot_b = _group_bounds(potions[:, 0], n)
    sel_kind = batch.table("selection", 1)[:, 0]
    sel_opt = batch.table("selection_options", 2)
    sel_opt_b = _group_bounds(sel_opt[:, 0], n)
    sel_slt = batch.table("selected_slots", 2)
    sel_slt_b = _group_bounds(sel_slt[:, 0], n)
    act_b = _group_bounds(rows[:, ACTION_OWNER], n)

    samples: list[CombatSample] = []
    legal_indices: list[list[int]] = []
    for i in range(n):
        arows = rows[act_b[i] : act_b[i + 1]]
        cnt = expected_action_counts[i]
        if np.any(arows[:, ACTION_REVISION] != expected_revisions[i]):
            raise ValueError("Combat action revision mismatch")
        lidx = arows[:, ACTION_LEGAL_INDEX].tolist()
        if sorted(lidx) != list(range(cnt)):
            raise ValueError("Combat action rows must cover every legal index once")
        legal_indices.append(lidx)

        e0, e1 = int(enemy_b[i]), int(enemy_b[i + 1])
        ep_slice = e_pow[e_pow_b[e0] : e_pow_b[e1]].copy()
        if len(ep_slice):
            ep_slice[:, 0] -= e0
        st_slice = stasis[stasis_b[e0] : stasis_b[e1]].copy()
        if len(st_slice):
            st_slice[:, 0] -= e0

        r0, r1 = int(relic_b[i]), int(relic_b[i + 1])
        rc_slice = r_cnt[r_cnt_b[r0] : r_cnt_b[r1]].copy()
        if len(rc_slice):
            rc_slice[:, 0] -= r0

        ctx = np.asarray(run_contexts[i], dtype=np.float32)
        if ctx.shape != (RUN_CONTEXT_DIM,):
            raise ValueError(f"Expected run_context shape ({RUN_CONTEXT_DIM},), got {ctx.shape}")

        sel_slt_slice = sel_slt[sel_slt_b[i] : sel_slt_b[i + 1], 1:].copy()
        cands = arows[:, ACTION_KIND : ACTION_TARGET + 1].copy()
        elig = _combat_eligibility(cands, int(sel_kind[i]), sel_slt_slice)

        samples.append(
            CombatSample(
                player=player[i : i + 1].copy(),
                player_powers=p_pow[p_pow_b[i] : p_pow_b[i + 1], 1:].copy(),
                hand=card_tbls["hand"][card_b["hand"][i] : card_b["hand"][i + 1], 1:].copy(),
                draw=card_tbls["draw"][card_b["draw"][i] : card_b["draw"][i + 1], 1:].copy(),
                discard=card_tbls["discard"][card_b["discard"][i] : card_b["discard"][i + 1], 1:].copy(),
                exhaust=card_tbls["exhaust"][card_b["exhaust"][i] : card_b["exhaust"][i + 1], 1:].copy(),
                selection_cards=card_tbls["selection_cards"][
                    card_b["selection_cards"][i] : card_b["selection_cards"][i + 1], 1:
                ].copy(),
                stasis=st_slice,
                enemies=enemies[e0:e1, 1:].copy(),
                enemy_powers=ep_slice,
                relics=relics[r0:r1, 1:].copy(),
                relic_counters=rc_slice,
                potions=potions[pot_b[i] : pot_b[i + 1], 1:].copy(),
                selection_kind=int(sel_kind[i]),
                selection_options=sel_opt[sel_opt_b[i] : sel_opt_b[i + 1], 1:].copy(),
                selected_slots=sel_slt_slice,
                candidates=cands,
                eligibility=elig,
                run_context=ctx.copy(),
            )
        )
    return samples, legal_indices


def _combat_eligibility(candidates: np.ndarray, selection_kind_id: int, selected_slots: np.ndarray) -> np.ndarray:
    """Prevent toggle_visible_card infinite loops while preserving every valid selection subset."""
    elig = np.ones(len(candidates), dtype=np.bool_)
    toggle_code = KIND_CODE["toggle_visible_card"]
    kinds = candidates[:, 0]
    toggle_mask = kinds == toggle_code
    if not np.any(toggle_mask):
        return elig
    confirm_code = KIND_CODE["confirm_selection"]
    has_confirm = bool(np.any(kinds == confirm_code))
    sel_name = SELECTION_KIND_NAMES[selection_kind_id] if 0 <= selection_kind_id < len(SELECTION_KIND_NAMES) else None
    selected_set = set(int(x) for x in selected_slots[:, 0]) if len(selected_slots) else set()
    if sel_name in VARIABLE_COUNT_SELECTIONS:
        at_cap = sel_name == "purity_exhaust_up_to_three" and len(selected_set) >= 3
        for idx in np.flatnonzero(toggle_mask):
            slot = int(candidates[idx, 3])  # option slot (col 3 in candidates without owner)
            if at_cap or slot in selected_set:
                elig[idx] = False
    else:
        for idx in np.flatnonzero(toggle_mask):
            slot = int(candidates[idx, 3])
            if has_confirm or slot in selected_set:
                elig[idx] = False
    if not np.any(elig):
        elig[:] = True
    return elig


def _concat_owned(arrays: list[np.ndarray], width_without_owner: int) -> np.ndarray:
    total = sum(len(a) for a in arrays)
    if total == 0:
        return np.empty((0, width_without_owner + 1), dtype=np.int64)
    out = np.empty((total, width_without_owner + 1), dtype=np.int64)
    offset = 0
    for owner, arr in enumerate(arrays):
        m = len(arr)
        if m:
            out[offset : offset + m, 0] = owner
            out[offset : offset + m, 1:] = arr
            offset += m
    return out


def _concat_shifted(arrays: list[np.ndarray], offsets: list[int], width: int) -> np.ndarray:
    total = sum(len(a) for a in arrays)
    if total == 0:
        return np.empty((0, width), dtype=np.int64)
    out = np.empty((total, width), dtype=np.int64)
    pos = 0
    for arr, shift in zip(arrays, offsets, strict=True):
        m = len(arr)
        if m:
            out[pos : pos + m] = arr
            out[pos : pos + m, 0] += shift
            pos += m
    return out


def pack_combat_samples(samples: list[CombatSample]) -> tuple[NumericBatch, np.ndarray, np.ndarray, np.ndarray]:
    """Pack arbitrary CombatSamples into (NumericBatch, candidates [sum_A, 6], run_contexts [B, D], elig [B, max_A])."""
    if not samples:
        raise ValueError("Cannot pack empty combat sample list")
    enemy_offsets: list[int] = []
    e_acc = 0
    relic_offsets: list[int] = []
    r_acc = 0
    for s in samples:
        enemy_offsets.append(e_acc)
        e_acc += len(s.enemies)
        relic_offsets.append(r_acc)
        r_acc += len(s.relics)

    tables = {
        "player": np.concatenate([s.player for s in samples], axis=0),
        "player_powers": _concat_owned([s.player_powers for s in samples], 2),
        "hand": _concat_owned([s.hand for s in samples], 17),
        "draw": _concat_owned([s.draw for s in samples], 17),
        "discard": _concat_owned([s.discard for s in samples], 17),
        "exhaust": _concat_owned([s.exhaust for s in samples], 17),
        "selection_cards": _concat_owned([s.selection_cards for s in samples], 17),
        "stasis": _concat_shifted([s.stasis for s in samples], enemy_offsets, 18),
        "enemies": _concat_owned([s.enemies for s in samples], 17),
        "enemy_powers": _concat_shifted([s.enemy_powers for s in samples], enemy_offsets, 3),
        "relics": _concat_owned([s.relics for s in samples], 1),
        "relic_counters": _concat_shifted([s.relic_counters for s in samples], relic_offsets, 3),
        "potions": _concat_owned([s.potions for s in samples], 2),
        "selection": np.array([[s.selection_kind] for s in samples], dtype=np.int64),
        "selection_options": _concat_owned([s.selection_options for s in samples], 1),
        "selected_slots": _concat_owned([s.selected_slots for s in samples], 1),
    }
    candidates = _concat_owned([s.candidates for s in samples], 5)
    run_contexts = np.stack([s.run_context for s in samples], axis=0)
    max_a = max(len(s.eligibility) for s in samples)
    elig = np.zeros((len(samples), max_a), dtype=np.bool_)
    for i, s in enumerate(samples):
        elig[i, : len(s.eligibility)] = s.eligibility
    return NumericBatch.from_tables(tables, len(samples)), candidates, run_contexts, elig


def _scatter_powers(rows: np.ndarray, count: int) -> np.ndarray:
    out = np.zeros((count, N_POWERS), dtype=np.float32)
    if len(rows):
        if int(rows[:, 1].min()) < 0 or int(rows[:, 1].max()) >= N_POWERS:
            raise ValueError("Power id outside content vocabulary v3")
        out[rows[:, 0], rows[:, 1]] = rows[:, 2]
    return out


def _token_layout(counts: np.ndarray) -> tuple[int, np.ndarray, np.ndarray]:
    positions = counts.sum(axis=1) + 1
    width = int(positions.max())
    flat_counts = counts.T.reshape(-1)
    source_starts = np.cumsum(flat_counts) - flat_counts
    target_starts = np.arange(len(counts))[:, None] * width + np.cumsum(counts, axis=1) - counts + 1
    grouped = np.repeat(target_starts.T.reshape(-1) - source_starts, flat_counts)
    grouped += np.arange(len(grouped))
    destinations = np.concatenate((np.arange(len(counts)) * width, grouped))
    return width, positions, destinations


@dataclass
class CombatActionFeatures:
    rows: dict[str, Tensor]
    lengths: dict[str, list[int]]

    def __len__(self) -> int:
        return len(self.lengths["hand"])


class CombatTransformer(nn.Module):
    """Independent combat entity transformer producing summary [B, d_model] and flat action features."""

    def __init__(self, width: int = 64, layers: int = 2, heads: int = 4) -> None:
        super().__init__()
        self.width = width
        self.player_proj = nn.Linear(PLAYER_FEATURE_DIM, width)
        self.card_embed = nn.Embedding(N_CARDS, CARD_EMBED_DIM)
        self.card_proj = nn.Linear(CARD_FEATURE_DIM, width)
        self.enemy_embed = nn.Embedding(N_MONSTERS, ENEMY_EMBED_DIM)
        self.enemy_proj = nn.Linear(ENEMY_FEATURE_DIM, width)
        self.relic_embed = nn.Embedding(N_RELICS, RELIC_EMBED_DIM)
        self.relic_proj = nn.Linear(RELIC_FEATURE_DIM, width)
        self.potion_embed = nn.Embedding(N_POTIONS, POTION_EMBED_DIM)
        self.potion_proj = nn.Linear(POTION_EMBED_DIM, width)
        self.sel_ctx_proj = nn.Linear(N_SELECTION_KINDS, width)
        self.sel_flag_proj = nn.Linear(1, width, bias=False)
        self.group_embed = nn.Embedding(len(OBSERVATION_GROUPS), width)
        self.summary_embed = nn.Embedding(1, width)
        layer = nn.TransformerEncoderLayer(
            d_model=width,
            nhead=heads,
            dim_feedforward=4 * width,
            dropout=0.0,
            norm_first=True,
            batch_first=True,
        )
        self.encoder = nn.TransformerEncoder(layer, num_layers=layers, enable_nested_tensor=False)
        self.norm = nn.LayerNorm(width)

    def forward(
        self, batch: NumericBatch, run_contexts: np.ndarray
    ) -> tuple[Tensor, CombatActionFeatures]:
        device = self.summary_embed.weight.device
        bsize = batch.size
        if run_contexts.shape != (bsize, RUN_CONTEXT_DIM):
            raise ValueError(f"Expected run_contexts shape ({bsize}, {RUN_CONTEXT_DIM})")

        # Player + run context
        p_stats = (batch.table("player", 6) / np.array([100.0, 100.0, 100.0, 10.0, 10.0, 1000.0])).astype(np.float32)
        p_pows = _scatter_powers(batch.table("player_powers", 3), bsize)
        p_vec = np.concatenate((p_stats, run_contexts.astype(np.float32), p_pows), axis=1)
        p_tok = self.player_proj(torch.from_numpy(p_vec).to(device))

        # Cards (all 6 card tables encoded together)
        ctables = [batch.table(name, 18) for name in CARD_TABLES]
        c_lengths = {name: batch.lengths(tbl) for name, tbl in zip(CARD_TABLES, ctables, strict=True)}
        c_rows = np.concatenate(ctables, axis=0)
        if len(c_rows):
            c_ids = c_rows[:, 1]
            if int(c_ids.min()) < 0 or int(c_ids.max()) >= N_CARDS:
                raise ValueError("Card id outside content vocabulary v3")
            c_id_t = torch.from_numpy(c_ids.copy()).to(device)
            c_st_t = torch.from_numpy(c_rows[:, CARD_STATE_COLS].astype(np.float32)).to(device)
            c_feat = torch.cat((self.card_embed(c_id_t), c_st_t), dim=1)
            c_tok = self.card_proj(c_feat)
        else:
            c_feat = p_tok.new_zeros((0, CARD_FEATURE_DIM))
            c_tok = p_tok.new_zeros((0, self.width))
        c_sizes = [sum(c_lengths[name]) for name in CARD_TABLES]
        c_feat_map = dict(zip(CARD_TABLES, c_feat.split(c_sizes), strict=True))
        c_tok_map = dict(zip(CARD_TABLES, c_tok.split(c_sizes), strict=True))

        # Enemies (+ stasis)
        e_rows = batch.table("enemies", 18)
        e_len = batch.lengths(e_rows)
        if len(e_rows):
            e_ids = e_rows[:, 1]
            if int(e_ids.min()) < 0 or int(e_ids.max()) >= N_MONSTERS:
                raise ValueError("Monster id outside vocabulary")
            e_stats = (e_rows[:, 2:6] / np.array([100.0, 100.0, 100.0, 1.0])).astype(np.float32)
            e_pows = _scatter_powers(batch.table("enemy_powers", 3), len(e_rows))
            e_int = np.eye(N_INTENTS, dtype=np.float32)[e_rows[:, 7]]
            e_num = (e_rows[:, 8:12] / np.array([100.0, 1.0, 1.0, 1.0])).astype(np.float32)
            e_slm = np.eye(N_SLIME_SIZES, dtype=np.float32)[e_rows[:, 6]]
            e_ext = (e_rows[:, 12:17] / np.array([1.0, 1.0, 1.0, 1000.0, 1.0])).astype(np.float32)
            e_state = np.concatenate((e_stats, e_pows, e_int, e_num, e_slm, e_ext), axis=1)
            stasis_slot = p_tok.new_zeros((len(e_rows), CARD_FEATURE_DIM))
            st_owners = batch.table("stasis", 18)[:, 0]
            if len(st_owners):
                stasis_slot = stasis_slot.index_copy(
                    0, torch.from_numpy(st_owners.copy()).to(device), c_feat_map["stasis"]
                )
            e_feat = torch.cat(
                (self.enemy_embed(torch.from_numpy(e_ids.copy()).to(device)), torch.from_numpy(e_state).to(device), stasis_slot),
                dim=1,
            )
            e_tok = self.enemy_proj(e_feat)
        else:
            e_feat = p_tok.new_zeros((0, ENEMY_FEATURE_DIM))
            e_tok = p_tok.new_zeros((0, self.width))

        # Relics + counters
        r_rows = batch.table("relics", 2)
        r_len = batch.lengths(r_rows)
        if len(r_rows):
            r_ids = r_rows[:, 1]
            if int(r_ids.min()) < 0 or int(r_ids.max()) >= N_RELICS:
                raise ValueError("Relic id outside vocabulary")
            rc = batch.table("relic_counters", 3)
            r_vals = np.zeros((len(r_rows), RELIC_COUNTER_SLOTS), dtype=np.float32)
            if len(rc):
                r_cnts = np.bincount(rc[:, 0], minlength=len(r_rows))
                if np.any(r_cnts > RELIC_COUNTER_SLOTS):
                    raise ValueError("Too many relic counters")
                order = np.lexsort((COUNTER_LABELS[rc[:, 1]], rc[:, 0]))
                rc = rc[order]
                slots = np.arange(len(rc)) - np.repeat(np.cumsum(r_cnts) - r_cnts, r_cnts)
                r_vals[rc[:, 0], slots] = rc[:, 2]
            r_feat = torch.cat(
                (self.relic_embed(torch.from_numpy(r_ids.copy()).to(device)), torch.from_numpy(r_vals).to(device)),
                dim=1,
            )
            r_tok = self.relic_proj(r_feat)
        else:
            r_tok = p_tok.new_zeros((0, self.width))

        # Potions
        po_rows = batch.table("potions", 3)
        po_len = batch.lengths(po_rows)
        if len(po_rows):
            po_ids = po_rows[:, 1]
            if int(po_ids.min()) < 0 or int(po_ids.max()) >= N_POTIONS:
                raise ValueError("Potion id outside vocabulary")
            po_feat = self.potion_embed(torch.from_numpy(po_ids.copy()).to(device))
            po_tok = self.potion_proj(po_feat)
        else:
            po_feat = p_tok.new_zeros((0, POTION_EMBED_DIM))
            po_tok = p_tok.new_zeros((0, self.width))

        # Selection context & options
        sel_len = c_lengths["selection_cards"]
        sel_arr = np.array(sel_len, dtype=np.int64)
        sel_starts = np.cumsum(sel_arr) - sel_arr
        n_sel = int(sel_arr.sum())
        flags = np.zeros((n_sel, 1), dtype=np.float32)
        sel_slt = batch.table("selected_slots", 2)
        if len(sel_slt):
            flags[sel_starts[sel_slt[:, 0]] + sel_slt[:, 1], 0] = 1.0
        flags_t = torch.from_numpy(flags).to(device)
        sel_kind = batch.table("selection", 1)[:, 0]
        sel_ctx_vec = np.eye(N_SELECTION_KINDS, dtype=np.float32)[sel_kind]
        sel_ctx_tok = self.sel_ctx_proj(torch.from_numpy(sel_ctx_vec).to(device))
        sel_opt_feat = torch.cat((c_feat_map["selection_cards"], flags_t), dim=1)
        sel_opt_tok = c_tok_map["selection_cards"] + self.sel_flag_proj(flags_t)

        groups = {
            "player": (p_tok, [1] * bsize),
            "hand": (c_tok_map["hand"], c_lengths["hand"]),
            "draw": (c_tok_map["draw"], c_lengths["draw"]),
            "discard": (c_tok_map["discard"], c_lengths["discard"]),
            "exhaust": (c_tok_map["exhaust"], c_lengths["exhaust"]),
            "enemies": (e_tok, e_len),
            "relics": (r_tok, r_len),
            "potions": (po_tok, po_len),
            "selection_context": (sel_ctx_tok, [1] * bsize),
            "selection_options": (sel_opt_tok, sel_len),
        }
        counts = np.array([groups[name][1] for name in OBSERVATION_GROUPS], dtype=np.int64).T
        max_toks, positions, destinations = _token_layout(counts)
        kinds = np.repeat(np.arange(len(OBSERVATION_GROUPS), dtype=np.int64), counts.sum(axis=0))
        grouped = torch.cat([groups[name][0] for name in OBSERVATION_GROUPS], dim=0)
        grouped = grouped + self.group_embed(torch.from_numpy(kinds).to(device))
        summary_seed = self.summary_embed.weight.expand(bsize, -1)
        packed = torch.cat((summary_seed, grouped), dim=0)
        tokens = p_tok.new_zeros((bsize * max_toks, self.width)).index_copy(
            0, torch.from_numpy(destinations).to(device), packed
        )
        tokens = tokens.view(bsize, max_toks, self.width)
        padding = torch.from_numpy(np.arange(max_toks)[None, :] >= positions[:, None]).to(device)
        hidden = self.norm(self.encoder(tokens, src_key_padding_mask=padding))
        action_features = CombatActionFeatures(
            rows={"hand": c_feat_map["hand"], "enemies": e_feat, "potions": po_feat, "selection": sel_opt_feat},
            lengths={"hand": c_lengths["hand"], "enemies": e_len, "potions": po_len, "selection": sel_len},
        )
        return hidden[:, 0], action_features


class CombatActionEncoder(nn.Module):
    """Score-ready vectors for every legal combat action from CombatActionFeatures."""

    def __init__(self, width: int = 64) -> None:
        super().__init__()
        self.width = width
        input_dims = {
            "play_hand_slot": CARD_FEATURE_DIM + ENEMY_FEATURE_DIM + 1,
            "use_potion_slot": POTION_EMBED_DIM + ENEMY_FEATURE_DIM + 1,
            "discard_potion_slot": POTION_EMBED_DIM,
            "toggle_visible_card": CARD_FEATURE_DIM + 1,
            "choose_visible_option": CARD_FEATURE_DIM + 1,
        }
        self.encoders = nn.ModuleDict(
            {
                k: nn.Sequential(nn.Linear(dim, width), nn.ReLU(), nn.Linear(width, width))
                for k, dim in input_dims.items()
            }
        )
        self.constants = nn.ModuleDict(
            {
                k: nn.Embedding(1, width)
                for k in ("end_turn", "confirm_selection", "confirm_selection_without_retrieval", "skip_selection")
            }
        )

    def forward(self, candidates: np.ndarray, features: CombatActionFeatures) -> tuple[Tensor, Tensor]:
        device = next(self.parameters()).device
        bsize = len(features)
        owners = candidates[:, CANDIDATE_OWNER].astype(np.int64)
        kinds = candidates[:, CANDIDATE_KIND].astype(np.int64)
        sizes = {name: np.asarray(lengths, dtype=np.int64) for name, lengths in features.lengths.items()}
        bases = {name: np.cumsum(v) - v for name, v in sizes.items()}
        no_target = int(sizes["enemies"].sum())
        enemies = features.rows["enemies"]
        targets_table = torch.cat((enemies, enemies.new_zeros((1, ENEMY_FEATURE_DIM))), dim=0)

        vectors = enemies.new_zeros((len(candidates), self.width))
        object_col = {
            "play_hand_slot": (2, "hand"),
            "use_potion_slot": (3, "potions"),
            "discard_potion_slot": (3, "potions"),
            "toggle_visible_card": (4, "selection"),
            "choose_visible_option": (4, "selection"),
        }
        handled = np.zeros(len(candidates), dtype=np.bool_)
        for kind, (col, group) in object_col.items():
            sel = np.flatnonzero(kinds == KIND_CODE[kind])
            if len(sel) == 0:
                continue
            handled[sel] = True
            slots = candidates[sel, col].astype(np.int64)
            idx = bases[group][owners[sel]] + slots
            inp = features.rows[group].index_select(0, torch.from_numpy(idx).to(device))
            if kind in ("play_hand_slot", "use_potion_slot"):
                tslots = candidates[sel, CANDIDATE_TARGET].astype(np.int64)
                present = tslots >= 0
                tidx = np.full(len(sel), no_target, dtype=np.int64)
                if np.any(present):
                    tidx[present] = bases["enemies"][owners[sel][present]] + tslots[present]
                tfeat = targets_table.index_select(0, torch.from_numpy(tidx).to(device))
                flag = torch.from_numpy(present.astype(np.float32)).to(device).unsqueeze(1)
                inp = torch.cat((inp, tfeat, flag), dim=1)
            vectors = vectors.index_copy(0, torch.from_numpy(sel).to(device), self.encoders[kind](inp))

        for kind, emb in self.constants.items():
            sel = np.flatnonzero(kinds == KIND_CODE[kind])
            if len(sel):
                handled[sel] = True
                z = torch.zeros(len(sel), dtype=torch.long, device=device)
                vectors = vectors.index_copy(0, torch.from_numpy(sel).to(device), emb(z))

        if not np.all(handled):
            bad = int(kinds[np.flatnonzero(~handled)[0]])
            raise NotImplementedError(f"Unsupported combat action kind code {bad} ({ACTION_KINDS[bad]})")

        counts = np.bincount(owners, minlength=bsize)
        max_a = int(counts.max())
        starts = np.cumsum(counts) - counts
        pos = owners * max_a + np.arange(len(candidates), dtype=np.int64) - np.repeat(starts, counts)
        padded = vectors.new_zeros((bsize * max_a, self.width)).index_copy(
            0, torch.from_numpy(pos).to(device), vectors
        )
        valid = torch.from_numpy(np.arange(max_a)[None, :] < counts[:, None]).to(device)
        return padded.view(bsize, max_a, self.width), valid
