"""Public numeric v3 combat observation + action encoder (pure-GPU padded batches)."""

import math
from dataclasses import dataclass
from typing import Any, get_args

import numpy as np
import torch
import torch.nn.functional as F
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
RUN_CONTEXT_DIM = 8  # act/4, floor/55, deck_size/40, is_elite, is_boss, ruby, emerald, sapphire

N_CARDS = len(CardKey)
N_POWERS = len(PowerKey)
N_MONSTERS = len(MonsterKey)
N_RELICS = len(RelicKey)
N_POTIONS = len(PotionKey) + 1  # 0 = empty slot
COUNTER_RANK = np.argsort(np.argsort(np.array([key.value for key in CounterKey]))).astype(np.int64)
_PLAYER_DIV = np.array([100.0, 100.0, 100.0, 10.0, 10.0, 1000.0], dtype=np.float32)
_ENEMY_STATS_DIV = np.array([100.0, 100.0, 100.0, 1.0], dtype=np.float32)
_ENEMY_NUM_DIV = np.array([100.0, 1.0, 1.0, 1.0], dtype=np.float32)
_ENEMY_EXT_DIV = np.array([1.0, 1.0, 1.0, 1000.0, 1.0], dtype=np.float32)
_INTENT_EYE = np.eye(2 + len(get_args(IntentCategory)), dtype=np.float32)
_SLIME_EYE = np.eye(1 + len(get_args(SlimeSize)), dtype=np.float32)
N_INTENTS = len(_INTENT_EYE)
N_SLIME_SIZES = len(_SLIME_EYE)
N_SELECTION_KINDS = 1 + len(get_args(SelectionKind))
SELECTION_KIND_NAMES = (None, *get_args(SelectionKind))
VARIABLE_COUNT_SELECTIONS = frozenset(
    {"forethought_put_any_on_draw", "scry", "gambling_chip", "purity_exhaust_up_to_three"}
)
KIND_CODE = {name: i for i, name in enumerate(ACTION_KINDS)}

_PLAY_CODE = KIND_CODE["play_hand_slot"]
_USE_POTION_CODE = KIND_CODE["use_potion_slot"]
_DISCARD_POTION_CODE = KIND_CODE["discard_potion_slot"]
_TOGGLE_CODE = KIND_CODE["toggle_visible_card"]
_CHOOSE_OPT_CODE = KIND_CODE["choose_visible_option"]
_CONFIRM_CODE = KIND_CODE["confirm_selection"]
_CONFIRM_NO_RET_CODE = KIND_CODE["confirm_selection_without_retrieval"]
_SKIP_SEL_CODE = KIND_CODE["skip_selection"]
_END_TURN_CODE = KIND_CODE["end_turn"]
_SUPPORTED_KINDS = np.zeros(len(ACTION_KINDS), dtype=np.bool_)
for _k in (
    _PLAY_CODE,
    _USE_POTION_CODE,
    _DISCARD_POTION_CODE,
    _TOGGLE_CODE,
    _CHOOSE_OPT_CODE,
    _END_TURN_CODE,
    _CONFIRM_CODE,
    _CONFIRM_NO_RET_CODE,
    _SKIP_SEL_CODE,
):
    _SUPPORTED_KINDS[_k] = True

CARD_STATE_COLS = [2, 3, 4, 5, 7, 8, 9, 10, 11, 12, 17]
_PILE_KEY_COLS = [0, 1, *CARD_STATE_COLS]
_PILE_FOLD_MIN_LEN = 64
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

# Field specs for generic device transfer, minibatch slicing, and worker merging:
# (attr_name, length_key_or_None, fill_value)
_TENSOR_SPECS: tuple[tuple[str, str | None, int], ...] = (
    ("p_vec", None, 0),
    ("sel_kind", None, 0),
    ("hand_ids", "hand", 0),
    ("hand_state", "hand", 0),
    ("hand_valid", "hand", 0),
    ("pile_ids", "pile", 0),
    ("pile_state", "pile", 0),
    ("pile_group", "pile", 2),
    ("pile_log_count", "pile", 0),
    ("pile_valid", "pile", 0),
    ("sel_ids", "sel", 0),
    ("sel_state", "sel", 0),
    ("sel_flags", "sel", 0),
    ("sel_valid", "sel", 0),
    ("e_ids", "e", 0),
    ("e_state", "e", 0),
    ("e_valid", "e", 0),
    ("stasis_ids", "stasis", 0),
    ("stasis_state", "stasis", 0),
    ("stasis_valid", "stasis", 0),
    ("r_ids", "r", 0),
    ("r_vals", "r", 0),
    ("r_valid", "r", 0),
    ("po_ids", "po", 0),
    ("po_valid", "po", 0),
    ("cand_kind", "cand", _END_TURN_CODE),
    ("cand_slot", "cand", 0),
    ("cand_target", "cand", 0),
    ("cand_has_target", "cand", 0),
    ("cand_valid", "cand", 0),
)
_LEN_KEYS = ("hand", "pile", "sel", "e", "r", "po", "cand", "total")


class NumericBatch:
    """Read-only view over a v3 numeric_decisions / numeric_steps payload."""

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

    def table(self, name: str, width: int) -> np.ndarray:
        arr = self.tables.get(name)
        if arr is None or len(arr) == 0:
            return np.empty((0, width), dtype=np.int64)
        if arr.shape[1] != width:
            raise ValueError(f"Table {name} expected width {width}, got {arr.shape[1]}")
        return arr


def _group_bounds(owners: np.ndarray, n_groups: int) -> np.ndarray:
    counts = np.bincount(owners, minlength=n_groups) if len(owners) else np.zeros(n_groups, dtype=np.int64)
    bounds = np.empty(n_groups + 1, dtype=np.int64)
    bounds[0] = 0
    np.cumsum(counts, out=bounds[1:])
    return bounds


def _local_positions(owners: np.ndarray, bsize: int) -> tuple[np.ndarray, np.ndarray]:
    counts = np.bincount(owners, minlength=bsize) if len(owners) else np.zeros(bsize, dtype=np.int64)
    if len(owners) == 0:
        return counts, np.empty(0, dtype=np.int64)
    starts = np.cumsum(counts) - counts
    return counts, np.arange(len(owners), dtype=np.int64) - np.repeat(starts, counts)


def _scatter_powers(rows: np.ndarray, count: int) -> np.ndarray:
    out = np.zeros((count, N_POWERS), dtype=np.float32)
    if len(rows):
        if int(rows[:, 1].min()) < 0 or int(rows[:, 1].max()) >= N_POWERS:
            raise ValueError("Power id outside content vocabulary v3")
        out[rows[:, 0], rows[:, 1]] = rows[:, 2]
    return out


def _combat_eligibility(candidates: np.ndarray, selection_kind_id: int, selected_slots: np.ndarray) -> np.ndarray:
    """Prevent toggle_visible_card infinite loops while preserving every valid selection subset."""
    elig = np.ones(len(candidates), dtype=np.bool_)
    kinds = candidates[:, 0]
    toggle_mask = kinds == _TOGGLE_CODE
    if not np.any(toggle_mask):
        return elig
    has_confirm = bool(np.any(kinds == _CONFIRM_CODE))
    sel_name = SELECTION_KIND_NAMES[selection_kind_id] if 0 <= selection_kind_id < len(SELECTION_KIND_NAMES) else None
    selected_set = set(int(x) for x in selected_slots[:, 0]) if len(selected_slots) else set()
    if sel_name in VARIABLE_COUNT_SELECTIONS:
        at_cap = sel_name == "purity_exhaust_up_to_three" and len(selected_set) >= 3
        for idx in np.flatnonzero(toggle_mask):
            if at_cap or int(candidates[idx, 3]) in selected_set:
                elig[idx] = False
    else:
        for idx in np.flatnonzero(toggle_mask):
            if has_confirm or int(candidates[idx, 3]) in selected_set:
                elig[idx] = False
    if not np.any(elig):
        elig[:] = True
    return elig


def _bulk_to_device(arrays: list[np.ndarray], device: torch.device) -> list[Tensor]:
    """Transfer NumPy arrays to device with at most one H2D copy per dtype."""
    out: list[Tensor | None] = [None] * len(arrays)
    groups: dict[np.dtype, list[tuple[int, np.ndarray]]] = {}
    for i, arr in enumerate(arrays):
        if arr.size == 0:
            out[i] = torch.empty(arr.shape, dtype=torch.from_numpy(arr).dtype, device=device)
        else:
            groups.setdefault(arr.dtype, []).append((i, arr))
    for items in groups.values():
        if len(items) == 1:
            idx, arr = items[0]
            out[idx] = torch.from_numpy(arr).to(device)
            continue
        gpu_flat = torch.from_numpy(np.concatenate([a.reshape(-1) for _, a in items])).to(device)
        pos = 0
        for idx, arr in items:
            out[idx] = gpu_flat[pos : pos + arr.size].view(arr.shape)
            pos += arr.size
    return [t for t in out if t is not None]


@dataclass(frozen=True, slots=True)
class CombatRowRef:
    """Zero-copy reference to one row inside a wave's host CombatBatch."""

    wave: "CombatBatch[np.ndarray]"
    row: int


@dataclass(frozen=True)
class CombatBatch[A]:
    """Padded combat batch holding either host NumPy arrays or device PyTorch tensors."""

    bsize: int
    p_vec: A
    sel_kind: A
    hand_ids: A
    hand_state: A
    hand_valid: A
    pile_ids: A
    pile_state: A
    pile_group: A
    pile_log_count: A
    pile_valid: A
    sel_ids: A
    sel_state: A
    sel_flags: A
    sel_valid: A
    e_ids: A
    e_state: A
    e_valid: A
    stasis_ids: A
    stasis_state: A
    stasis_valid: A
    r_ids: A
    r_vals: A
    r_valid: A
    po_ids: A
    po_valid: A
    cand_kind: A
    cand_slot: A
    cand_target: A
    cand_has_target: A
    cand_valid: A
    lens: dict[str, np.ndarray]
    has_stasis: bool
    has_potion_act: bool
    has_pile_dups: bool = False

    @property
    def total_lens(self) -> np.ndarray:
        return self.lens["total"]

    @staticmethod
    def from_packed_buffers(d: dict[str, Any], device: torch.device | None = None) -> "CombatBatch[Any]":
        """Unpack 3 contiguous dtype buffers emitted by `_sts_rollout` directly into host NumPy or GPU tensors."""
        b = int(d["bsize"])
        mh, mp_, ms, me_, stw, mr, mpo, ma = (
            int(d["max_h"]),
            int(d["max_p"]),
            int(d["max_s"]),
            int(d["max_e"]),
            int(d["st_w"]),
            int(d["max_r"]),
            int(d["max_po"]),
            int(d["max_a"]),
        )
        cs = len(CARD_STATE_COLS)
        lens_flat = np.frombuffer(d["lens_buf"], dtype=np.int64).reshape(8, b)
        lens = {k: lens_flat[i].copy() for i, k in enumerate(_LEN_KEYS)}

        f32_shapes = (
            ("p_vec", (b, PLAYER_FEATURE_DIM)),
            ("hand_state", (b, mh, cs)),
            ("pile_state", (b, mp_, cs)),
            ("pile_log_count", (b, mp_)),
            ("sel_state", (b, ms, cs)),
            ("sel_flags", (b, ms, 1)),
            ("e_state", (b, me_, ENEMY_STATE_DIM)),
            ("stasis_state", (b, stw, cs)),
            ("r_vals", (b, mr, RELIC_COUNTER_SLOTS)),
            ("cand_has_target", (b, ma)),
        )
        i64_shapes = (
            ("sel_kind", (b,)),
            ("hand_ids", (b, mh)),
            ("pile_ids", (b, mp_)),
            ("pile_group", (b, mp_)),
            ("sel_ids", (b, ms)),
            ("e_ids", (b, me_)),
            ("stasis_ids", (b, stw)),
            ("r_ids", (b, mr)),
            ("po_ids", (b, mpo)),
            ("cand_kind", (b, ma)),
            ("cand_slot", (b, ma)),
            ("cand_target", (b, ma)),
        )
        u8_shapes = (
            ("hand_valid", (b, mh)),
            ("pile_valid", (b, mp_)),
            ("sel_valid", (b, ms)),
            ("e_valid", (b, me_)),
            ("stasis_valid", (b, stw)),
            ("r_valid", (b, mr)),
            ("po_valid", (b, mpo)),
            ("cand_valid", (b, ma)),
        )

        f32_np = np.frombuffer(d["f32_buf"], dtype=np.float32)
        i64_np = np.frombuffer(d["i64_buf"], dtype=np.int64)
        u8_np = np.frombuffer(d["u8_buf"], dtype=np.bool_)

        kw: dict[str, Any] = {}
        if device is not None:
            # Transfer in one H2D copy per dtype from Rust-packed contiguous buffers.
            f32_t = torch.from_numpy(f32_np.copy()).to(device) if f32_np.size else torch.empty(0, dtype=torch.float32, device=device)
            i64_t = torch.from_numpy(i64_np.copy()).to(device) if i64_np.size else torch.empty(0, dtype=torch.int64, device=device)
            u8_t = torch.from_numpy(u8_np.copy()).to(device) if u8_np.size else torch.empty(0, dtype=torch.bool, device=device)
            for buf, specs in ((f32_t, f32_shapes), (i64_t, i64_shapes), (u8_t, u8_shapes)):
                pos = 0
                for name, shape in specs:
                    sz = 1
                    for dim in shape:
                        sz *= dim
                    kw[name] = buf[pos : pos + sz].view(shape) if sz else buf.new_empty(shape)
                    pos += sz
        else:
            f32_c = f32_np.copy()
            i64_c = i64_np.copy()
            u8_c = u8_np.copy()
            for buf, specs in ((f32_c, f32_shapes), (i64_c, i64_shapes), (u8_c, u8_shapes)):
                pos = 0
                for name, shape in specs:
                    sz = 1
                    for dim in shape:
                        sz *= dim
                    kw[name] = buf[pos : pos + sz].reshape(shape)
                    pos += sz

        return CombatBatch(
            bsize=b,
            lens=lens,
            has_stasis=bool(d["has_stasis"]),
            has_potion_act=bool(d["has_potion_act"]),
            has_pile_dups=bool(d["has_pile_dups"]),
            **kw,
        )

    def to_device(self: "CombatBatch[np.ndarray]", device: torch.device) -> "CombatBatch[Tensor]":
        arrays = [getattr(self, name) for name, _, _ in _TENSOR_SPECS]
        tensors = _bulk_to_device(arrays, device)
        kw: dict[str, Any] = {name: t for (name, _, _), t in zip(_TENSOR_SPECS, tensors, strict=True)}
        return CombatBatch(
            bsize=self.bsize,
            lens=self.lens,
            has_stasis=self.has_stasis,
            has_potion_act=self.has_potion_act,
            has_pile_dups=self.has_pile_dups,
            **kw,
        )

    def index_select(self: "CombatBatch[Tensor]", idx_np: np.ndarray, idx_gpu: Tensor) -> "CombatBatch[Tensor]":
        sub_lens = {k: v[idx_np] for k, v in self.lens.items()}
        maxes = {k: int(sub_lens[k].max()) for k in _LEN_KEYS if k != "total"}
        maxes["stasis"] = maxes["e"] if self.has_stasis else 0
        kw: dict[str, Any] = {}
        for name, lkey, _ in _TENSOR_SPECS:
            t: Tensor = getattr(self, name).index_select(0, idx_gpu)
            kw[name] = t[:, : maxes[lkey]] if lkey is not None else t
        return CombatBatch(
            bsize=len(idx_np),
            lens=sub_lens,
            has_stasis=self.has_stasis,
            has_potion_act=self.has_potion_act,
            has_pile_dups=self.has_pile_dups,
            **kw,
        )


def _dedup_pile_table(tbl: np.ndarray) -> tuple[np.ndarray, np.ndarray, bool]:
    """Collapse identical (owner, card_id, state) pile rows while preserving owner order."""
    if len(tbl) <= 1:
        return tbl, np.zeros(len(tbl), dtype=np.float32), False
    keys = np.ascontiguousarray(tbl[:, _PILE_KEY_COLS], dtype=np.int64)
    key_view = keys.view(np.dtype((np.void, keys.dtype.itemsize * keys.shape[1]))).ravel()
    _, first_idx, counts = np.unique(key_view, return_index=True, return_counts=True)
    if len(first_idx) == len(tbl):
        return tbl, np.zeros(len(tbl), dtype=np.float32), False
    # Restore owner-sorted order expected by _local_positions.
    owners = tbl[first_idx, 0]
    order = np.argsort(owners, kind="stable")
    first_idx = first_idx[order]
    counts = counts[order]
    return tbl[first_idx], np.log(counts.astype(np.float32)), True


def build_combat_batch(
    batch: NumericBatch,
    run_contexts: np.ndarray,
    expected_revisions: list[int],
    expected_action_counts: list[int],
) -> tuple[CombatBatch[np.ndarray], list[list[int]]]:
    """Validate a NumericBatch and build a padded host CombatBatch in vectorized NumPy."""
    bsize = batch.size
    if run_contexts.shape != (bsize, RUN_CONTEXT_DIM):
        raise ValueError(f"Expected run_contexts shape ({bsize}, {RUN_CONTEXT_DIM})")
    if batch.model_rows != list(range(bsize)):
        raise ValueError("Combat numeric batch must represent every requested state once in order")

    p_stats = (batch.table("player", 6) / _PLAYER_DIV).astype(np.float32)
    p_vec = np.concatenate(
        (p_stats, run_contexts.astype(np.float32, copy=False), _scatter_powers(batch.table("player_powers", 3), bsize)),
        axis=1,
    )

    def _check_cards(ids: np.ndarray) -> None:
        if int(ids.min()) < 0 or int(ids.max()) >= N_CARDS:
            raise ValueError("Card id outside content vocabulary v3")

    hand_tbl = batch.table("hand", 18)
    hand_lens, hand_pos = _local_positions(hand_tbl[:, 0], bsize)
    max_h = int(hand_lens.max()) if bsize else 0
    hand_ids = np.zeros((bsize, max_h), dtype=np.int64)
    hand_state = np.zeros((bsize, max_h, len(CARD_STATE_COLS)), dtype=np.float32)
    hand_valid = np.zeros((bsize, max_h), dtype=np.bool_)
    if len(hand_tbl):
        _check_cards(hand_tbl[:, 1])
        o = hand_tbl[:, 0]
        hand_ids[o, hand_pos] = hand_tbl[:, 1]
        hand_state[o, hand_pos] = hand_tbl[:, CARD_STATE_COLS]
        hand_valid[o, hand_pos] = True

    draw_tbl, disc_tbl, exh_tbl = batch.table("draw", 18), batch.table("discard", 18), batch.table("exhaust", 18)
    d_lens, d_pos = _local_positions(draw_tbl[:, 0], bsize)
    di_lens, di_pos = _local_positions(disc_tbl[:, 0], bsize)
    ex_lens, ex_pos = _local_positions(exh_tbl[:, 0], bsize)
    pile_lens = d_lens + di_lens + ex_lens
    max_p = int(pile_lens.max()) if bsize else 0
    has_pile_dups = False
    d_logc: np.ndarray | None = None
    di_logc: np.ndarray | None = None
    ex_logc: np.ndarray | None = None
    if max_p > _PILE_FOLD_MIN_LEN:
        draw_tbl, d_logc, d_dup = _dedup_pile_table(draw_tbl)
        disc_tbl, di_logc, di_dup = _dedup_pile_table(disc_tbl)
        exh_tbl, ex_logc, ex_dup = _dedup_pile_table(exh_tbl)
        has_pile_dups = d_dup or di_dup or ex_dup
        if has_pile_dups:
            d_lens, d_pos = _local_positions(draw_tbl[:, 0], bsize)
            di_lens, di_pos = _local_positions(disc_tbl[:, 0], bsize)
            ex_lens, ex_pos = _local_positions(exh_tbl[:, 0], bsize)
            pile_lens = d_lens + di_lens + ex_lens
            max_p = int(pile_lens.max()) if bsize else 0
    pile_ids = np.zeros((bsize, max_p), dtype=np.int64)
    pile_state = np.zeros((bsize, max_p, len(CARD_STATE_COLS)), dtype=np.float32)
    pile_group = np.full((bsize, max_p), 2, dtype=np.int64)
    pile_log_count = np.zeros((bsize, max_p), dtype=np.float32)
    pile_valid = np.zeros((bsize, max_p), dtype=np.bool_)
    for tbl, pos_, grp, base, logc in (
        (draw_tbl, d_pos, 2, None, d_logc),
        (disc_tbl, di_pos, 3, d_lens, di_logc),
        (exh_tbl, ex_pos, 4, d_lens + di_lens, ex_logc),
    ):
        if len(tbl):
            _check_cards(tbl[:, 1])
            o = tbl[:, 0]
            p = pos_ if base is None else base[o] + pos_
            pile_ids[o, p] = tbl[:, 1]
            pile_state[o, p] = tbl[:, CARD_STATE_COLS]
            pile_group[o, p] = grp
            if has_pile_dups and logc is not None:
                pile_log_count[o, p] = logc
            pile_valid[o, p] = True

    sel_tbl = batch.table("selection_cards", 18)
    sel_lens, sel_pos = _local_positions(sel_tbl[:, 0], bsize)
    max_s = int(sel_lens.max()) if bsize else 0
    sel_ids = np.zeros((bsize, max_s), dtype=np.int64)
    sel_state = np.zeros((bsize, max_s, len(CARD_STATE_COLS)), dtype=np.float32)
    sel_flags = np.zeros((bsize, max_s, 1), dtype=np.float32)
    sel_valid = np.zeros((bsize, max_s), dtype=np.bool_)
    if len(sel_tbl):
        _check_cards(sel_tbl[:, 1])
        o = sel_tbl[:, 0]
        sel_ids[o, sel_pos] = sel_tbl[:, 1]
        sel_state[o, sel_pos] = sel_tbl[:, CARD_STATE_COLS]
        sel_valid[o, sel_pos] = True
    sel_slt = batch.table("selected_slots", 2)
    if len(sel_slt) and max_s > 0:
        sel_flags[sel_slt[:, 0], sel_slt[:, 1], 0] = 1.0
    sel_kind = batch.table("selection", 1)[:, 0].copy()

    e_tbl = batch.table("enemies", 18)
    e_lens, e_pos = _local_positions(e_tbl[:, 0], bsize)
    max_e = int(e_lens.max()) if bsize else 0
    e_ids = np.zeros((bsize, max_e), dtype=np.int64)
    e_state = np.zeros((bsize, max_e, ENEMY_STATE_DIM), dtype=np.float32)
    e_valid = np.zeros((bsize, max_e), dtype=np.bool_)
    st_tbl = batch.table("stasis", 18)
    has_stasis = len(st_tbl) > 0
    st_w = max_e if has_stasis else 0
    stasis_ids = np.zeros((bsize, st_w), dtype=np.int64)
    stasis_state = np.zeros((bsize, st_w, len(CARD_STATE_COLS)), dtype=np.float32)
    stasis_valid = np.zeros((bsize, st_w), dtype=np.bool_)
    if len(e_tbl):
        if int(e_tbl[:, 1].min()) < 0 or int(e_tbl[:, 1].max()) >= N_MONSTERS:
            raise ValueError("Monster id outside vocabulary")
        eo = e_tbl[:, 0]
        e_ids[eo, e_pos] = e_tbl[:, 1]
        e_valid[eo, e_pos] = True
        e_state[eo, e_pos] = np.concatenate(
            (
                (e_tbl[:, 2:6] / _ENEMY_STATS_DIV).astype(np.float32),
                _scatter_powers(batch.table("enemy_powers", 3), len(e_tbl)),
                _INTENT_EYE[e_tbl[:, 7]],
                (e_tbl[:, 8:12] / _ENEMY_NUM_DIV).astype(np.float32),
                _SLIME_EYE[e_tbl[:, 6]],
                (e_tbl[:, 12:17] / _ENEMY_EXT_DIV).astype(np.float32),
            ),
            axis=1,
        )
        if has_stasis:
            _check_cards(st_tbl[:, 1])
            ge = st_tbl[:, 0]
            stasis_ids[eo[ge], e_pos[ge]] = st_tbl[:, 1]
            stasis_state[eo[ge], e_pos[ge]] = st_tbl[:, CARD_STATE_COLS]
            stasis_valid[eo[ge], e_pos[ge]] = True

    r_tbl = batch.table("relics", 2)
    r_lens, r_pos = _local_positions(r_tbl[:, 0], bsize)
    max_r = int(r_lens.max()) if bsize else 0
    r_ids = np.zeros((bsize, max_r), dtype=np.int64)
    r_vals = np.zeros((bsize, max_r, RELIC_COUNTER_SLOTS), dtype=np.float32)
    r_valid = np.zeros((bsize, max_r), dtype=np.bool_)
    if len(r_tbl):
        if int(r_tbl[:, 1].min()) < 0 or int(r_tbl[:, 1].max()) >= N_RELICS:
            raise ValueError("Relic id outside vocabulary")
        ro = r_tbl[:, 0]
        r_ids[ro, r_pos] = r_tbl[:, 1]
        r_valid[ro, r_pos] = True
        rc = batch.table("relic_counters", 3)
        if len(rc):
            r_cnts = np.bincount(rc[:, 0], minlength=len(r_tbl))
            if np.any(r_cnts > RELIC_COUNTER_SLOTS):
                raise ValueError("Too many relic counters")
            rc = rc[np.lexsort((COUNTER_RANK[rc[:, 1]], rc[:, 0]))]
            slots = np.arange(len(rc)) - np.repeat(np.cumsum(r_cnts) - r_cnts, r_cnts)
            gr = rc[:, 0]
            r_vals[ro[gr], r_pos[gr], slots] = rc[:, 2]

    po_tbl = batch.table("potions", 3)
    po_lens, po_pos = _local_positions(po_tbl[:, 0], bsize)
    max_po = int(po_lens.max()) if bsize else 0
    po_ids = np.zeros((bsize, max_po), dtype=np.int64)
    po_valid = np.zeros((bsize, max_po), dtype=np.bool_)
    if len(po_tbl):
        if int(po_tbl[:, 1].min()) < 0 or int(po_tbl[:, 1].max()) >= N_POTIONS:
            raise ValueError("Potion id outside vocabulary")
        poo = po_tbl[:, 0]
        po_ids[poo, po_pos] = po_tbl[:, 1]
        po_valid[poo, po_pos] = True

    rows = batch.action_rows
    if len(rows) == 0 or np.any(np.diff(rows[:, ACTION_OWNER]) < 0):
        raise ValueError("Combat action rows must be nonempty and owner-sorted")
    if not np.array_equal(rows[:, ACTION_OWNER], np.repeat(np.arange(bsize, dtype=np.int64), expected_action_counts)):
        raise ValueError("Combat action row owners/counts mismatch")
    owners = rows[:, ACTION_OWNER]
    kinds = rows[:, ACTION_KIND]
    if not bool(_SUPPORTED_KINDS[kinds].all()):
        bad = int(kinds[np.flatnonzero(~_SUPPORTED_KINDS[kinds])[0]])
        raise NotImplementedError(f"Unsupported combat action kind code {bad} ({ACTION_KINDS[bad]})")
    cand_lens, cand_pos = _local_positions(owners, bsize)
    if not np.array_equal(rows[:, ACTION_REVISION], np.repeat(np.asarray(expected_revisions, dtype=np.int64), cand_lens)):
        raise ValueError("Combat action revision mismatch")

    act_b = _group_bounds(owners, bsize)
    sel_slt_b = _group_bounds(sel_slt[:, 0], bsize)
    max_a = int(cand_lens.max()) if bsize else 0
    cand_valid = np.zeros((bsize, max_a), dtype=np.bool_)
    cand_valid[owners, cand_pos] = True
    has_toggle = bool(np.any(kinds == _TOGGLE_CODE))
    lidx_all = rows[:, ACTION_LEGAL_INDEX]
    legal_lists: list[list[int]] = []
    for i in range(bsize):
        a0, a1 = int(act_b[i]), int(act_b[i + 1])
        li = lidx_all[a0:a1].tolist()
        if sorted(li) != list(range(expected_action_counts[i])):
            raise ValueError("Combat action rows must cover every legal index once")
        legal_lists.append(li)
        if has_toggle and np.any(kinds[a0:a1] == _TOGGLE_CODE):
            cand_valid[i, : a1 - a0] = _combat_eligibility(
                rows[a0:a1, ACTION_KIND : ACTION_TARGET + 1],
                int(sel_kind[i]),
                sel_slt[sel_slt_b[i] : sel_slt_b[i + 1], 1:],
            )

    cand_kind = np.full((bsize, max_a), _END_TURN_CODE, dtype=np.int64)
    cand_slot = np.zeros((bsize, max_a), dtype=np.int64)
    cand_target = np.zeros((bsize, max_a), dtype=np.int64)
    cand_has_target = np.zeros((bsize, max_a), dtype=np.float32)
    cand_kind[owners, cand_pos] = kinds
    slot_vals = np.zeros(len(kinds), dtype=np.int64)
    m_play = kinds == _PLAY_CODE
    if np.any(m_play):
        slot_vals[m_play] = rows[m_play, ACTION_HAND]
    m_pot = (kinds == _USE_POTION_CODE) | (kinds == _DISCARD_POTION_CODE)
    has_potion_act = bool(np.any(m_pot))
    if has_potion_act:
        slot_vals[m_pot] = rows[m_pot, ACTION_POTION]
    m_opt = (kinds == _TOGGLE_CODE) | (kinds == _CHOOSE_OPT_CODE)
    if np.any(m_opt):
        slot_vals[m_opt] = rows[m_opt, ACTION_OPTION]
    cand_slot[owners, cand_pos] = slot_vals
    tgt_col = rows[:, ACTION_TARGET]
    present = tgt_col >= 0
    cand_target[owners, cand_pos] = np.where(present, tgt_col, 0)
    cand_has_target[owners, cand_pos] = present.astype(np.float32)

    lens = {
        "hand": hand_lens,
        "pile": pile_lens,
        "sel": sel_lens,
        "e": e_lens,
        "r": r_lens,
        "po": po_lens,
        "cand": cand_lens,
        "total": 3 + hand_lens + pile_lens + e_lens + r_lens + po_lens + sel_lens,
    }
    return (
        CombatBatch(
            bsize=bsize,
            p_vec=p_vec,
            sel_kind=sel_kind,
            hand_ids=hand_ids,
            hand_state=hand_state,
            hand_valid=hand_valid,
            pile_ids=pile_ids,
            pile_state=pile_state,
            pile_group=pile_group,
            pile_log_count=pile_log_count,
            pile_valid=pile_valid,
            sel_ids=sel_ids,
            sel_state=sel_state,
            sel_flags=sel_flags,
            sel_valid=sel_valid,
            e_ids=e_ids,
            e_state=e_state,
            e_valid=e_valid,
            stasis_ids=stasis_ids,
            stasis_state=stasis_state,
            stasis_valid=stasis_valid,
            r_ids=r_ids,
            r_vals=r_vals,
            r_valid=r_valid,
            po_ids=po_ids,
            po_valid=po_valid,
            cand_kind=cand_kind,
            cand_slot=cand_slot,
            cand_target=cand_target,
            cand_has_target=cand_has_target,
            cand_valid=cand_valid,
            lens=lens,
            has_stasis=has_stasis,
            has_potion_act=has_potion_act,
            has_pile_dups=has_pile_dups,
        ),
        legal_lists,
    )


def _merge_host_chunks(
    total_n: int,
    sources: list[tuple[CombatBatch[np.ndarray], np.ndarray, np.ndarray]],
) -> CombatBatch[np.ndarray]:
    """Generic merge of (wave_batch, dst_indices, src_indices) chunks into one host CombatBatch."""
    has_stasis = any(w.has_stasis for w, _, _ in sources)
    has_potion_act = any(w.has_potion_act for w, _, _ in sources)
    has_pile_dups = any(w.has_pile_dups for w, _, _ in sources)
    max_e = max(w.e_ids.shape[1] for w, _, _ in sources)
    sample_w = sources[0][0]
    kw: dict[str, Any] = {}
    for name, lkey, fill in _TENSOR_SPECS:
        if lkey is None:
            ref = getattr(sample_w, name)
            out = np.empty((total_n, *ref.shape[1:]), dtype=ref.dtype)
            for w, dst, src in sources:
                out[dst] = getattr(w, name)[src]
        else:
            max_w = (max_e if has_stasis else 0) if lkey == "stasis" else max(getattr(w, name).shape[1] for w, _, _ in sources)
            ref = getattr(sample_w, name)
            shape = (total_n, max_w, *ref.shape[2:])
            out = np.full(shape, fill, dtype=ref.dtype) if fill else np.zeros(shape, dtype=ref.dtype)
            if max_w:
                for w, dst, src in sources:
                    arr = getattr(w, name)
                    if arr.shape[1]:
                        out[dst, : arr.shape[1]] = arr[src]
        kw[name] = out
    lens: dict[str, np.ndarray] = {}
    for k in _LEN_KEYS:
        arr_l = np.empty(total_n, dtype=np.int64)
        for w, dst, src in sources:
            arr_l[dst] = w.lens[k][src]
        lens[k] = arr_l
    return CombatBatch(
        bsize=total_n,
        lens=lens,
        has_stasis=has_stasis,
        has_potion_act=has_potion_act,
        has_pile_dups=has_pile_dups,
        **kw,
    )


def collate_combat_refs_host(refs: list[CombatRowRef]) -> CombatBatch[np.ndarray]:
    if not refs:
        raise ValueError("Cannot collate empty combat ref list")
    grouped: dict[int, tuple[CombatBatch[np.ndarray], list[int], list[int]]] = {}
    for dst_i, ref in enumerate(refs):
        entry = grouped.get(id(ref.wave))
        if entry is None:
            grouped[id(ref.wave)] = (ref.wave, [dst_i], [ref.row])
        else:
            entry[1].append(dst_i)
            entry[2].append(ref.row)
    sources = [(w, np.asarray(d, dtype=np.int64), np.asarray(s, dtype=np.int64)) for w, d, s in grouped.values()]
    return _merge_host_chunks(len(refs), sources)


def merge_combat_batches(batches: list[CombatBatch[np.ndarray]], device: torch.device) -> CombatBatch[Tensor]:
    if len(batches) == 1:
        return batches[0].to_device(device)
    total_n = sum(b.bsize for b in batches)
    sources: list[tuple[CombatBatch[np.ndarray], np.ndarray, np.ndarray]] = []
    pos = 0
    for b in batches:
        sources.append((b, np.arange(pos, pos + b.bsize, dtype=np.int64), np.arange(b.bsize, dtype=np.int64)))
        pos += b.bsize
    return _merge_host_chunks(total_n, sources).to_device(device)


@dataclass(slots=True)
class CombatActionFeatures:
    hand: Tensor  # [B, max_H, CARD_FEATURE_DIM]
    enemies: Tensor  # [B, max_E, ENEMY_FEATURE_DIM]
    potions: Tensor  # [B, max_Po, POTION_EMBED_DIM]
    selection: Tensor  # [B, max_S, CARD_FEATURE_DIM + 1]


class CombatTransformer(nn.Module):
    """Independent combat entity transformer producing summary [B, width] and action features."""

    def __init__(
        self,
        width: int = 64,
        layers: int = 2,
        heads: int = 4,
        *,
        shared_encoder: nn.TransformerEncoder | None = None,
        shared_norm: nn.LayerNorm | None = None,
        residual_scale: float = 1.0,
    ) -> None:
        super().__init__()
        if not math.isfinite(residual_scale) or residual_scale <= 0.0:
            raise ValueError(f"residual_scale must be finite and > 0, got {residual_scale}")
        self.width = width
        self.residual_scale: float = float(residual_scale)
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
        self.group_embed = nn.Embedding(10, width)
        self.summary_embed = nn.Embedding(1, width)
        if shared_encoder is None:
            layer = nn.TransformerEncoderLayer(
                d_model=width, nhead=heads, dim_feedforward=4 * width, dropout=0.0, norm_first=True, batch_first=True
            )
            self.encoder = nn.TransformerEncoder(layer, num_layers=layers, enable_nested_tensor=False)
        else:
            self.encoder = shared_encoder
        self.norm = nn.LayerNorm(width) if shared_norm is None else shared_norm
        self._amp_dtype: torch.dtype | None = None
        self._amp_allow_eval: bool = False
        object.__setattr__(self, "_encoder_fn", self._encode_sdpa)
        object.__setattr__(self, "_bias_encoder_fn", self._encode_with_key_bias)

    def _run_sdpa_layers(self, x: Tensor, attn_mask: Tensor) -> Tensor:
        bsize, seq_l, width = x.shape
        for layer in self.encoder.layers:
            assert isinstance(layer, nn.TransformerEncoderLayer)
            sa = layer.self_attn
            assert sa.in_proj_weight is not None and sa.in_proj_bias is not None
            nhead = sa.num_heads
            head_dim = width // nhead
            h = layer.norm1(x)
            q, k, v = F.linear(h, sa.in_proj_weight, sa.in_proj_bias).chunk(3, dim=-1)
            q = q.view(bsize, seq_l, nhead, head_dim).transpose(1, 2)
            k = k.view(bsize, seq_l, nhead, head_dim).transpose(1, 2)
            v = v.view(bsize, seq_l, nhead, head_dim).transpose(1, 2)
            ctx = F.scaled_dot_product_attention(q, k, v, attn_mask=attn_mask)
            ctx = ctx.transpose(1, 2).contiguous().view(bsize, seq_l, width)
            attn_out = F.linear(ctx, sa.out_proj.weight, sa.out_proj.bias)
            x = x + attn_out if self.residual_scale == 1.0 else x + self.residual_scale * attn_out
            ffn_out = layer.linear2(layer.activation(layer.linear1(layer.norm2(x))))
            x = x + ffn_out if self.residual_scale == 1.0 else x + self.residual_scale * ffn_out
        return x

    def _encode_sdpa(self, x: Tensor, padding: Tensor) -> Tensor:
        """Apply pre-norm encoder layers with explicit SDPA (preserves state_dict, faster than TransformerEncoder)."""
        return self._run_sdpa_layers(x, (~padding)[:, None, None, :])

    def _encode_with_key_bias(self, x: Tensor, key_bias: Tensor) -> Tensor:
        """Apply encoder layers with a broadcast [B, 1, 1, L] float SDPA mask.

        Bypasses nn.TransformerEncoder's C++ fastpath, which corrupts floating
        src_key_padding_mask under no_grad()/inference_mode() in PyTorch 2.14+.
        """
        return self._run_sdpa_layers(x, key_bias[:, None, None, :])

    def set_amp_dtype(self, dtype: torch.dtype | None, *, allow_eval: bool = False) -> None:
        """Enable/disable CUDA autocast on the transformer encoder (training grad passes by default)."""
        self._amp_dtype = dtype
        self._amp_allow_eval = allow_eval and dtype is not None

    def compile_encoder(self) -> None:
        """Compile transformer encoder without altering module state_dict keys."""
        object.__setattr__(self, "_encoder_fn", torch.compile(self._encode_sdpa, dynamic=True))
        object.__setattr__(self, "_bias_encoder_fn", torch.compile(self._encode_with_key_bias, dynamic=True))

    def forward(self, batch: CombatBatch[Tensor]) -> tuple[Tensor, CombatActionFeatures]:
        bsize = batch.bsize
        device = self.summary_embed.weight.device
        gw = self.group_embed.weight

        summary_tok = self.summary_embed.weight.view(1, 1, self.width).expand(bsize, 1, self.width)
        p_tok = (self.player_proj(batch.p_vec) + gw[0]).unsqueeze(1)
        sel_ctx_oh = torch.nn.functional.one_hot(batch.sel_kind, num_classes=N_SELECTION_KINDS).to(p_tok.dtype)
        sel_ctx_tok = (self.sel_ctx_proj(sel_ctx_oh) + gw[8]).unsqueeze(1)

        token_parts: list[Tensor] = [summary_tok, p_tok, sel_ctx_tok]
        valid_parts: list[Tensor] = [torch.ones((bsize, 3), dtype=torch.bool, device=device)]
        pile_start = 3

        if batch.hand_ids.shape[1] > 0:
            hand_feat = torch.cat((self.card_embed(batch.hand_ids), batch.hand_state), dim=-1)
            token_parts.append(self.card_proj(hand_feat) + gw[1])
            valid_parts.append(batch.hand_valid)
            pile_start += batch.hand_ids.shape[1]
        else:
            hand_feat = p_tok.new_zeros((bsize, 0, CARD_FEATURE_DIM))

        pile_w = batch.pile_ids.shape[1]
        if pile_w > 0:
            pile_feat = torch.cat((self.card_embed(batch.pile_ids), batch.pile_state), dim=-1)
            token_parts.append(self.card_proj(pile_feat) + self.group_embed(batch.pile_group))
            valid_parts.append(batch.pile_valid)

        if batch.e_ids.shape[1] > 0:
            if batch.has_stasis:
                st_feat = torch.cat((self.card_embed(batch.stasis_ids), batch.stasis_state), dim=-1)
                st_slot = torch.where(batch.stasis_valid.unsqueeze(-1), st_feat, torch.zeros_like(st_feat))
            else:
                st_slot = p_tok.new_zeros((bsize, batch.e_ids.shape[1], CARD_FEATURE_DIM))
            e_feat = torch.cat((self.enemy_embed(batch.e_ids), batch.e_state, st_slot), dim=-1)
            token_parts.append(self.enemy_proj(e_feat) + gw[5])
            valid_parts.append(batch.e_valid)
        else:
            e_feat = p_tok.new_zeros((bsize, 0, ENEMY_FEATURE_DIM))

        if batch.r_ids.shape[1] > 0:
            token_parts.append(self.relic_proj(torch.cat((self.relic_embed(batch.r_ids), batch.r_vals), dim=-1)) + gw[6])
            valid_parts.append(batch.r_valid)

        if batch.po_ids.shape[1] > 0:
            po_feat = self.potion_embed(batch.po_ids)
            token_parts.append(self.potion_proj(po_feat) + gw[7])
            valid_parts.append(batch.po_valid)
        else:
            po_feat = p_tok.new_zeros((bsize, 0, POTION_EMBED_DIM))

        if batch.sel_ids.shape[1] > 0:
            sc_feat = torch.cat((self.card_embed(batch.sel_ids), batch.sel_state), dim=-1)
            sel_opt_feat = torch.cat((sc_feat, batch.sel_flags), dim=-1)
            token_parts.append(self.card_proj(sc_feat) + self.sel_flag_proj(batch.sel_flags) + gw[9])
            valid_parts.append(batch.sel_valid)
        else:
            sel_opt_feat = p_tok.new_zeros((bsize, 0, CARD_FEATURE_DIM + 1))

        tokens = torch.cat(token_parts, dim=1)
        valid_all = torch.cat(valid_parts, dim=1)
        compact_l = int(batch.total_lens.max())
        use_dup_bias = batch.has_pile_dups and pile_w > 0
        if compact_l < tokens.shape[1]:
            dst = (valid_all.long().cumsum(dim=1) - 1).clamp(min=0)
            v_f = valid_all.to(tokens.dtype)
            masked_tok = tokens * v_f.unsqueeze(-1)
            tokens = tokens.new_zeros((bsize, compact_l, self.width)).scatter_add(
                1, dst.unsqueeze(-1).expand(-1, -1, self.width), masked_tok
            )
            padding = torch.arange(compact_l, device=device).unsqueeze(0) >= valid_all.sum(dim=1, keepdim=True)
            if use_dup_bias:
                pile_lc = batch.pile_log_count.to(tokens.dtype) * batch.pile_valid.to(tokens.dtype)
                log_w = tokens.new_zeros((bsize, compact_l)).scatter_add(
                    1, dst[:, pile_start : pile_start + pile_w], pile_lc
                )
        else:
            padding = ~valid_all
            if use_dup_bias:
                log_w = tokens.new_zeros((bsize, compact_l))
                log_w[:, pile_start : pile_start + pile_w] = batch.pile_log_count.to(tokens.dtype) * batch.pile_valid.to(
                    tokens.dtype
                )

        use_amp = (
            self._amp_dtype is not None
            and device.type == "cuda"
            and (torch.is_grad_enabled() or self._amp_allow_eval)
        )
        if use_dup_bias:
            key_bias = torch.where(padding, torch.full_like(log_w, float("-inf")), log_w)
            bias_fn = object.__getattribute__(self, "_bias_encoder_fn")
            if use_amp:
                with torch.autocast("cuda", dtype=self._amp_dtype):
                    enc_out = bias_fn(tokens, key_bias).float()
            else:
                enc_out = bias_fn(tokens, key_bias)
            hidden = self.norm(enc_out)
        else:
            encoder_fn = object.__getattribute__(self, "_encoder_fn")
            if use_amp:
                with torch.autocast("cuda", dtype=self._amp_dtype):
                    enc_out = encoder_fn(tokens, padding).float()
            else:
                enc_out = encoder_fn(tokens, padding)
            hidden = self.norm(enc_out)
        return hidden[:, 0], CombatActionFeatures(hand=hand_feat, enemies=e_feat, potions=po_feat, selection=sel_opt_feat)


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
            {k: nn.Sequential(nn.Linear(dim, width), nn.ReLU(), nn.Linear(width, width)) for k, dim in input_dims.items()}
        )
        self.constants = nn.ModuleDict(
            {k: nn.Embedding(1, width) for k in ("end_turn", "confirm_selection", "confirm_selection_without_retrieval", "skip_selection")}
        )

    def forward(self, batch: CombatBatch[Tensor], features: CombatActionFeatures) -> tuple[Tensor, Tensor]:
        bsize, max_a = batch.cand_kind.shape
        kinds = batch.cand_kind
        vectors = features.hand.new_zeros((bsize, max_a, self.width))

        max_e = features.enemies.shape[1]
        if max_e > 0:
            t_idx = batch.cand_target.clamp(0, max_e - 1).unsqueeze(-1).expand(-1, -1, ENEMY_FEATURE_DIM)
            t_feat = features.enemies.gather(1, t_idx) * batch.cand_has_target.unsqueeze(-1)
        else:
            t_feat = features.hand.new_zeros((bsize, max_a, ENEMY_FEATURE_DIM))
        t_flag = batch.cand_has_target.unsqueeze(-1)

        if features.hand.shape[1] > 0:
            h_idx = batch.cand_slot.clamp(0, features.hand.shape[1] - 1).unsqueeze(-1).expand(-1, -1, CARD_FEATURE_DIM)
            h_inp = torch.cat((features.hand.gather(1, h_idx), t_feat, t_flag), dim=-1)
            vectors = torch.where((kinds == _PLAY_CODE).unsqueeze(-1), self.encoders["play_hand_slot"](h_inp), vectors)

        if batch.has_potion_act and features.potions.shape[1] > 0:
            p_idx = batch.cand_slot.clamp(0, features.potions.shape[1] - 1).unsqueeze(-1).expand(-1, -1, POTION_EMBED_DIM)
            po_g = features.potions.gather(1, p_idx)
            vectors = torch.where(
                (kinds == _USE_POTION_CODE).unsqueeze(-1),
                self.encoders["use_potion_slot"](torch.cat((po_g, t_feat, t_flag), dim=-1)),
                vectors,
            )
            vectors = torch.where(
                (kinds == _DISCARD_POTION_CODE).unsqueeze(-1), self.encoders["discard_potion_slot"](po_g), vectors
            )

        if features.selection.shape[1] > 0:
            s_idx = batch.cand_slot.clamp(0, features.selection.shape[1] - 1).unsqueeze(-1).expand(-1, -1, CARD_FEATURE_DIM + 1)
            s_g = features.selection.gather(1, s_idx)
            vectors = torch.where((kinds == _TOGGLE_CODE).unsqueeze(-1), self.encoders["toggle_visible_card"](s_g), vectors)
            vectors = torch.where((kinds == _CHOOSE_OPT_CODE).unsqueeze(-1), self.encoders["choose_visible_option"](s_g), vectors)

        for code, name in (
            (_END_TURN_CODE, "end_turn"),
            (_CONFIRM_CODE, "confirm_selection"),
            (_CONFIRM_NO_RET_CODE, "confirm_selection_without_retrieval"),
            (_SKIP_SEL_CODE, "skip_selection"),
        ):
            emb = self.constants[name]
            assert isinstance(emb, nn.Embedding)
            vectors = torch.where((kinds == code).unsqueeze(-1), emb.weight.view(1, 1, self.width), vectors)

        return vectors, batch.cand_valid
