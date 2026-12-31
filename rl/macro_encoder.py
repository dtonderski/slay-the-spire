"""Public position-free token macro observation encoder + anti-loop public restrictions."""

import hashlib
import math
from dataclasses import dataclass
from functools import lru_cache
from typing import Any

import numpy as np
import torch
from sts_sim import (
    FAIR_RUN_OBSERVATION_SCHEMA_VERSION,
    OBSERVATION_TYPES,
    Action,
    CardKey,
    Observation,
    PotionKey,
    RelicKey,
)
from sts_sim.observations.common import Card, CardSlot, PotionSlot, Relic
from sts_sim.observations.screens import (
    EventScreen,
    GridScreen,
    MapNode,
    MapScreen,
    RewardScreen,
    ShopCardOffer,
    ShopScreen,
    TreasureScreen,
)
from torch import Tensor

_OPEN_CARD_REWARD = ("open_card_reward", "open_queued_card_reward")

# Exact content identity embeddings; hashed free text lives in a disjoint range.
_CARDS = sorted({key.value.removesuffix("+") for key in CardKey})
_RELICS = sorted(key.value for key in RelicKey)
_POTIONS = sorted(key.value for key in PotionKey)
_CARD0 = 1  # row 0 is padding
_RELIC0 = _CARD0 + len(_CARDS)
_POTION0 = _RELIC0 + len(_RELICS)
_TEXT0 = _POTION0 + len(_POTIONS)
TEXT_BUCKETS = 4096
MACRO_VOCABULARY = _TEXT0 + TEXT_BUCKETS
_CARD = {name: _CARD0 + i for i, name in enumerate(_CARDS)}
_RELIC = {name: _RELIC0 + i for i, name in enumerate(_RELICS)}
_POTION = {name: _POTION0 + i for i, name in enumerate(_POTIONS)}

IDS = 6
ROOMS = ("combat", "elite", "event", "rest", "shop", "treasure", "boss")
_ROOM_INDEX = {room: idx for idx, room in enumerate(ROOMS)}
HP_FRACTION, HP, MAX_HP, GOLD, FLOOR, DECK_SIZE, RUBY, EMERALD, SAPPHIRE, FINAL_ACT = range(10)
PRICE, AFFORDABLE, AMOUNT, DISTANCE, BURNING, UPGRADES = range(10, 16)
AHEAD = 16
COST, COST_MODIFIED, TEMPORARY, DYNAMIC, SELECTED = range(AHEAD + len(ROOMS), AHEAD + len(ROOMS) + 5)
COUNTERS = SELECTED + 1
COUNTER_SLOTS = 3
MACRO_NUMBERS = COUNTERS + COUNTER_SLOTS


@dataclass(frozen=True, slots=True)
class PolicyAction:
    """Revision-free public action descriptor."""

    kind: str
    hand_slot: int | None
    potion_slot: int | None
    option_slot: int | None
    target_slot: int | None
    card_slot: int | None
    node_slot: int | None
    reward_slot: int | None
    shop_slot: int | None

    @classmethod
    def from_action(cls, action: Action) -> "PolicyAction":
        return cls(
            action.kind,
            action.hand_slot,
            action.potion_slot,
            action.option_slot,
            action.target_slot,
            action.card_slot,
            action.node_slot,
            action.reward_slot,
            action.shop_slot,
        )


@dataclass(frozen=True, slots=True)
class ClosedCardRewards:
    """Public-only tracker making closing a card reward without taking a card final."""

    queued: tuple[bool, ...] | None = None
    shown_slot: int | None = None
    closed_cards: tuple[CardSlot, ...] = ()

    def blocks(self, observation: Observation, action: PolicyAction) -> bool:
        if self.queued is None or observation.kind != "reward":
            return False
        cards = observation.screen.cards
        if action.kind == "open_queued_card_reward":
            return self.queued[action.reward_slot or 0]
        if action.kind != "open_card_reward":
            return False
        if not cards:
            return bool(self.queued) and self.queued[0]
        if self.shown_slot is not None:
            return self.queued[self.shown_slot]
        return cards == self.closed_cards

    def advanced(
        self, before: Observation | None, action: PolicyAction, after: Observation | None
    ) -> "ClosedCardRewards":
        if after is None or after.kind not in ("reward", "grid", "idle", "map"):
            return ClosedCardRewards()
        if before is None or before.kind != "reward":
            return self
        screen = before.screen
        queued = list(self.queued or (False,) * len(screen.queued_card_rewards))
        if len(queued) != len(screen.queued_card_rewards):
            raise ValueError("Untracked change of public queued card rewards")
        shown_slot, closed_cards = self.shown_slot, self.closed_cards
        if action.kind == "open_queued_card_reward":
            shown_slot = action.reward_slot
        elif action.kind == "open_card_reward" and not screen.cards:
            shown_slot = 0 if queued else None
        cards = after.screen.cards if after.kind == "reward" else screen.cards
        if screen.card_reward_flow == "active" and not cards:
            if shown_slot is not None:
                del queued[shown_slot]
            shown_slot = None
        elif action.kind == "close_card_reward":
            if shown_slot is not None:
                queued[shown_slot] = True
            else:
                closed_cards = cards
        elif cards != screen.cards and action.kind not in _OPEN_CARD_REWARD:
            shown_slot = None
        return ClosedCardRewards(tuple(queued), shown_slot, closed_cards)


def macro_eligibility(
    observation: Observation,
    actions: tuple[PolicyAction, ...],
    *,
    shop_finished: bool = False,
    closed_card_rewards: ClosedCardRewards | None = None,
    avoid_prismatic: bool = True,
) -> tuple[bool, ...]:
    """Public-only anti-loop restrictions (native legality unchanged)."""
    direct_smith = any(a.kind == "rest_smith" for a in actions)
    has_confirm_grid = isinstance(observation.screen, GridScreen) and any(a.kind == "confirm_grid" for a in actions)
    has_boss_proceed = (
        isinstance(observation.screen, RewardScreen)
        and bool(observation.screen.boss_relic_choices)
        and any(a.kind == "proceed" for a in actions)
    )
    has_sozu = any(r.content_key == RelicKey.SOZU for r in observation.context.relics)
    belt_full = bool(observation.context.potion_slots) and all(
        slot.content_key is not None for slot in observation.context.potion_slots
    )
    closed = None if (closed_card_rewards is not None and all(a.kind in _OPEN_CARD_REWARD for a in actions)) else closed_card_rewards

    def at(items: tuple, slot: int | None):
        if slot is None or not 0 <= slot < len(items):
            raise ValueError("Unresolved public relic reference")
        return items[slot]

    result: list[bool] = []
    for action in actions:
        key = None
        if action.kind == "buy_shop_relic":
            assert isinstance(observation.screen, ShopScreen)
            key = at(observation.screen.relics, action.shop_slot).content_key
        elif action.kind == "take_relic_reward":
            assert isinstance(observation.screen, RewardScreen)
            key = observation.screen.relic_offer
        elif action.kind == "take_relic_reward_at":
            assert isinstance(observation.screen, RewardScreen)
            key = at(observation.screen.relic_offers, action.reward_slot).content_key
        elif action.kind == "choose_boss_relic_reward":
            assert isinstance(observation.screen, RewardScreen)
            key = at(observation.screen.boss_relic_choices, action.reward_slot)

        blocked_grid = False
        if isinstance(observation.screen, GridScreen):
            gs = observation.screen
            if action.kind == "toggle_grid_card":
                blocked_grid = has_confirm_grid or action.card_slot == gs.selected or action.card_slot in gs.selected_indices
            elif action.kind == "cancel_grid" and len(actions) > 1:
                blocked_grid = True

        blocked = (
            (avoid_prismatic and len(actions) > 1 and key == RelicKey.PRISMATIC_SHARD)
            or action.kind == "return_to_room"
            or (shop_finished and action.kind == "enter_shop")
            or (direct_smith and action.kind == "rest_open_smith")
            or (closed is not None and closed.blocks(observation, action))
            or (action.kind == "skip_reward" and has_boss_proceed)
            or (action.kind == "take_potion_reward" and belt_full and not has_sozu and len(actions) > 1)
            or blocked_grid
        )
        result.append(not blocked)

    if not any(result):
        raise ValueError("Policy restriction left no eligible macro action")
    return tuple(result)


@lru_cache(maxsize=65536)
def _text(text: str) -> int:
    digest = hashlib.blake2b(text.encode(), digest_size=8).digest()
    return _TEXT0 + int.from_bytes(digest, "little") % TEXT_BUCKETS


_T_SUMMARY = _text("type=summary")
_T_DECK = _text("type=deck")
_T_REWARD_CARD = _text("type=reward_card")
_T_SHOP_OFFER = _text("type=shop_offer")
_T_RELIC = _text("type=relic")
_T_POTION = _text("type=potion")
_T_EMPTY = _text("empty")
_T_MAP = _text("type=map")
_T_CANDIDATE = _text("type=candidate")
_T_UPGRADED = _text("upgraded")
_T_BOTTLED = _text("bottled")


@lru_cache(maxsize=4096)
def _tag(prefix: str, value: object) -> int:
    return _text(f"{prefix}{value}")


@lru_cache(maxsize=4096)
def _card_encoded(card: Card) -> tuple[tuple[int, ...], tuple[float, float, float, float, float]]:
    key = card.content_key.value
    c_ids: list[int] = [_CARD[key.removesuffix("+")]]
    if key.endswith("+") or card.upgrade_level:
        c_ids.append(_T_UPGRADED)
    if card.bottled:
        c_ids.append(_T_BOTTLED)
    v = card.dynamic
    dyn = (
        (v.rampage_damage_bonus or 0)
        + (v.ritual_dagger_damage_bonus or 0)
        + (v.windmill_retain_damage or 0)
        + (v.steam_barrier_block_reduction or 0)
    )
    return tuple(c_ids), (card.upgrade_level / 5.0, card.cost / 3.0, float(card.cost_is_modified), float(card.temporary), dyn / 10.0)


def _write_card(ids: np.ndarray, numbers: np.ndarray, row: int, col0: int, card: Card) -> int:
    c_ids, c_nums = _card_encoded(card)
    for k, cid in enumerate(c_ids):
        ids[row, col0 + k] = cid
    numbers[row, UPGRADES] = c_nums[0]
    numbers[row, COST] = c_nums[1]
    numbers[row, COST_MODIFIED] = c_nums[2]
    numbers[row, TEMPORARY] = c_nums[3]
    numbers[row, DYNAMIC] = c_nums[4]
    return col0 + len(c_ids)


class _IdCache:
    """Bounded identity-checked cache for immutable sts_sim tuples (avoids recursive hashing)."""

    __slots__ = ("_store", "_limit")

    def __init__(self, limit: int = 512) -> None:
        self._store: dict[Any, tuple[object, Any]] = {}
        self._limit = limit

    def get(self, key: Any, owner: object) -> Any:
        hit = self._store.get(key)
        return hit[1] if hit is not None and hit[0] is owner else None

    def put(self, key: Any, owner: object, val: Any) -> Any:
        if len(self._store) >= self._limit:
            self._store.clear()
        self._store[key] = (owner, val)
        return val


_DECK_CACHE = _IdCache(512)
_RELIC_CACHE = _IdCache(512)
_POTION_CACHE = _IdCache(512)
_MAP_CACHE = _IdCache(512)
_MAP_AHEAD_CACHE = _IdCache(2048)


def _deck_arrays(deck: tuple[Card, ...]) -> tuple[np.ndarray, np.ndarray]:
    hit = _DECK_CACHE.get(id(deck), deck)
    if hit is not None:
        return hit
    d_ids = np.zeros((len(deck), IDS), dtype=np.int64)
    d_nums = np.zeros((len(deck), MACRO_NUMBERS), dtype=np.float32)
    for i, card in enumerate(deck):
        d_ids[i, 0] = _T_DECK
        _write_card(d_ids, d_nums, i, 1, card)
    return _DECK_CACHE.put(id(deck), deck, (d_ids, d_nums))


def _relics_arrays(relics: tuple[Relic, ...]) -> tuple[np.ndarray, np.ndarray]:
    hit = _RELIC_CACHE.get(id(relics), relics)
    if hit is not None:
        return hit
    r_ids = np.zeros((len(relics), IDS), dtype=np.int64)
    r_nums = np.zeros((len(relics), MACRO_NUMBERS), dtype=np.float32)
    for i, relic in enumerate(relics):
        if len(relic.state) > COUNTER_SLOTS:
            raise ValueError(f"Too many public counters on {relic.content_key.value}")
        r_ids[i, 0] = _T_RELIC
        r_ids[i, 1] = _RELIC[relic.content_key.value]
        if relic.state:
            for j, c in enumerate(sorted(relic.state, key=lambda x: x.key.value)):
                r_nums[i, COUNTERS + j] = c.value / 10.0
    return _RELIC_CACHE.put(id(relics), relics, (r_ids, r_nums))


def _potions_ids(potion_slots: tuple[PotionSlot, ...]) -> np.ndarray:
    hit = _POTION_CACHE.get(id(potion_slots), potion_slots)
    if hit is not None:
        return hit
    p_ids = np.zeros((len(potion_slots), IDS), dtype=np.int64)
    for i, slot in enumerate(potion_slots):
        p_ids[i, 0] = _T_POTION
        p_ids[i, 1] = _POTION[slot.content_key.value] if slot.content_key is not None else _T_EMPTY
    return _POTION_CACHE.put(id(potion_slots), potion_slots, p_ids)


def _ahead(nodes: tuple[MapNode, ...], start: tuple[int, ...]) -> dict[int, int]:
    distance = {slot: 1 for slot in start}
    frontier = list(start)
    while frontier:
        nxt = []
        for slot in frontier:
            for child in nodes[slot].children:
                if child not in distance:
                    distance[child] = distance[slot] + 1
                    nxt.append(child)
        frontier = nxt
    return distance


def _map_arrays(screen: MapScreen) -> tuple[np.ndarray, np.ndarray]:
    nodes, reach = screen.nodes, screen.reachable_nodes
    key = (id(nodes), reach)
    hit = _MAP_CACHE.get(key, nodes)
    if hit is not None:
        return hit
    ahead = _ahead(nodes, reach)
    m_ids = np.zeros((len(ahead), IDS), dtype=np.int64)
    m_nums = np.zeros((len(ahead), MACRO_NUMBERS), dtype=np.float32)
    for i, (slot, dist) in enumerate(ahead.items()):
        nd = nodes[slot]
        m_ids[i, 0] = _T_MAP
        m_ids[i, 1] = _tag("room=", nd.room_kind)
        m_nums[i, DISTANCE] = dist / 15.0
        m_nums[i, BURNING] = float(nd.burning_elite)
    return _MAP_CACHE.put(key, nodes, (m_ids, m_nums))


def _map_node_ahead_vec(nodes: tuple[MapNode, ...], node_slot: int) -> np.ndarray:
    key = (id(nodes), node_slot)
    hit = _MAP_AHEAD_CACHE.get(key, nodes)
    if hit is not None:
        return hit
    vec = np.zeros(len(ROOMS), dtype=np.float32)
    ahead = _ahead(nodes, nodes[node_slot].children)
    if ahead:
        counts = [0] * len(ROOMS)
        for slot in ahead:
            idx = _ROOM_INDEX.get(nodes[slot].room_kind)
            if idx is not None:
                counts[idx] += 1
        denom = max(1, sum(counts))
        for col, c in enumerate(counts):
            vec[col] = c / denom
    return _MAP_AHEAD_CACHE.put(key, nodes, vec)


def _write_candidate(ids: np.ndarray, numbers: np.ndarray, row: int, observation: Observation, action: PolicyAction) -> None:
    ids[row, 0] = _T_CANDIDATE
    ids[row, 1] = _tag("kind=", action.kind)
    col = 2
    gold = observation.context.gold
    screen = observation.screen
    kind = action.kind

    def at(items: tuple, slot: int | None):
        if slot is None or not 0 <= slot < len(items):
            raise ValueError(f"Unresolved public candidate reference: {kind}")
        return items[slot]

    if kind == "open_shop_remove":
        assert isinstance(screen, ShopScreen) and screen.remove_cost is not None
        numbers[row, PRICE], numbers[row, AFFORDABLE] = screen.remove_cost / 100.0, float(gold >= screen.remove_cost)
    if action.potion_slot is not None:
        pslot = at(observation.context.potion_slots, action.potion_slot)
        if pslot.content_key is not None:
            ids[row, col] = _POTION[pslot.content_key.value]
            col += 1
    if observation.kind == "event" and kind == "choose_event_option":
        assert isinstance(screen, EventScreen)
        ids[row, col] = _tag(f"choice={screen.event.value}:", at(screen.choices, action.option_slot).label)
        col += 1
    if action.card_slot is not None:
        cards = screen.cards if isinstance(screen, GridScreen) else observation.context.deck
        item = at(cards, action.card_slot)
        col = _write_card(ids, numbers, row, col, item.card if isinstance(item, CardSlot) else item)
        if kind == "toggle_grid_card":
            assert isinstance(screen, GridScreen)
            numbers[row, SELECTED] = float(action.card_slot == screen.selected or action.card_slot in screen.selected_indices)
    if action.node_slot is not None:
        assert isinstance(screen, MapScreen)
        node = screen.nodes[action.node_slot]
        ids[row, col] = _tag("room=", node.room_kind)
        col += 1
        numbers[row, BURNING] = float(node.burning_elite)
        numbers[row, AHEAD : AHEAD + len(ROOMS)] = _map_node_ahead_vec(screen.nodes, action.node_slot)
    if action.shop_slot is not None:
        assert isinstance(screen, ShopScreen)
        if kind == "buy_shop_card":
            offer = at(screen.cards, action.shop_slot)
            col = _write_card(ids, numbers, row, col, offer.card)
        else:
            offer = at(screen.relics if kind == "buy_shop_relic" else screen.potions, action.shop_slot)
            okey = offer.content_key
            ids[row, col] = _RELIC[okey.value] if isinstance(okey, RelicKey) else _POTION[okey.value]
            col += 1
        numbers[row, PRICE], numbers[row, AFFORDABLE] = offer.price / 100.0, float(gold >= offer.price)
    if isinstance(screen, RewardScreen):
        if action.reward_slot is not None:
            if kind == "take_card_reward":
                col = _write_card(ids, numbers, row, col, at(screen.cards, action.reward_slot).card)
            elif kind == "take_relic_reward_at":
                ids[row, col] = _RELIC[at(screen.relic_offers, action.reward_slot).content_key.value]
                col += 1
            elif kind == "choose_boss_relic_reward":
                ids[row, col] = _RELIC[at(screen.boss_relic_choices, action.reward_slot).value]
                col += 1
            elif kind == "open_queued_card_reward":
                numbers[row, AMOUNT] = at(screen.queued_card_rewards, action.reward_slot).choice_count / 100.0
            elif kind == "take_potion_reward":
                p_item = at(screen.potion_offers or (screen.potion_offer,), action.reward_slot)
                if p_item is not None:
                    ids[row, col] = _POTION[p_item.value]
                    col += 1
            else:
                raise ValueError(f"Unresolved public candidate reference: {kind}")
        if kind == "take_relic_reward" and screen.relic_offer is not None:
            ids[row, col] = _RELIC[screen.relic_offer.value]
            col += 1
        if kind == "take_sapphire_key":
            ids[row, col] = _RELIC[at(screen.relic_offers, screen.sapphire_key_relic_slot).content_key.value]
            col += 1
        if kind == "take_gold_reward":
            numbers[row, AMOUNT] = screen.gold_offer / 100.0
        elif kind == "take_stolen_gold_reward":
            numbers[row, AMOUNT] = screen.stolen_gold_offer / 100.0


@dataclass(frozen=True, eq=False, slots=True)
class MacroInput:
    """One public macro decision: context tokens followed by one token per legal candidate."""

    ids: np.ndarray  # [tokens, IDS] int64
    numbers: np.ndarray  # [tokens, MACRO_NUMBERS] float32
    count: int
    eligibility: tuple[bool, ...]
    smith_indices: tuple[int, ...]


def encode_macro(
    observation: Observation,
    actions: tuple[PolicyAction, ...],
    *,
    previous: PolicyAction | None = None,
    shop_finished: bool = False,
    closed_card_rewards: ClosedCardRewards | None = None,
    avoid_prismatic: bool = True,
) -> MacroInput:
    if not isinstance(observation, OBSERVATION_TYPES):
        raise TypeError("Macro encoder requires a public typed Observation")
    if observation.schema_version != FAIR_RUN_OBSERVATION_SCHEMA_VERSION:
        raise ValueError("Unsupported run observation schema")
    eligibility = macro_eligibility(
        observation,
        actions,
        shop_finished=shop_finished,
        closed_card_rewards=closed_card_rewards,
        avoid_prismatic=avoid_prismatic,
    )
    smith_indices = tuple(i for i, (a, ok) in enumerate(zip(actions, eligibility, strict=True)) if ok and a.kind == "rest_smith")

    ctx = observation.context
    screen = observation.screen
    detail = (
        screen.event.value
        if isinstance(screen, EventScreen)
        else screen.purpose
        if isinstance(screen, GridScreen)
        else screen.chest_size
        if isinstance(screen, TreasureScreen)
        else screen.card_reward_flow
        if isinstance(screen, RewardScreen)
        else ""
    )

    deck_ids, deck_nums = _deck_arrays(ctx.deck)
    relic_ids, relic_nums = _relics_arrays(ctx.relics)
    pot_ids = _potions_ids(ctx.potion_slots)
    map_ids, map_nums = _map_arrays(ctx.map) if ctx.map is not None else (None, None)
    reward_cards = screen.cards if isinstance(screen, RewardScreen) else ()
    shop_offers = [o for o in (*screen.cards, *screen.relics, *screen.potions) if not o.sold] if isinstance(screen, ShopScreen) else ()

    n_deck, n_rc, n_shop, n_rel, n_pot = len(deck_ids), len(reward_cards), len(shop_offers), len(relic_ids), len(pot_ids)
    n_map = len(map_ids) if map_ids is not None else 0
    total = 1 + n_deck + n_rc + n_shop + n_rel + n_pot + n_map + len(actions)
    ids = np.zeros((total, IDS), dtype=np.int64)
    numbers = np.zeros((total, MACRO_NUMBERS), dtype=np.float32)

    ids[0] = (
        _T_SUMMARY,
        _tag("screen=", observation.kind),
        _tag("act=", ctx.act),
        _tag("boss=", ctx.act_boss),
        _tag("detail=", detail),
        _tag("previous=", previous.kind if previous else None),
    )
    numbers[0, HP_FRACTION] = ctx.player_hp / max(1, ctx.player_max_hp)
    numbers[0, HP] = ctx.player_hp / 100.0
    numbers[0, MAX_HP] = ctx.player_max_hp / 100.0
    numbers[0, GOLD] = math.log1p(ctx.gold) / 7.0
    numbers[0, FLOOR] = ctx.floor / 55.0
    numbers[0, DECK_SIZE] = n_deck / 40.0
    numbers[0, RUBY], numbers[0, EMERALD], numbers[0, SAPPHIRE] = float(ctx.keys.ruby), float(ctx.keys.emerald), float(ctx.keys.sapphire)
    numbers[0, FINAL_ACT] = float(ctx.final_act_available)

    pos = 1
    if n_deck:
        ids[pos : pos + n_deck], numbers[pos : pos + n_deck] = deck_ids, deck_nums
        pos += n_deck
    for slot in reward_cards:
        ids[pos, 0] = _T_REWARD_CARD
        _write_card(ids, numbers, pos, 1, slot.card)
        pos += 1
    for offer in shop_offers:
        ids[pos, 0] = _T_SHOP_OFFER
        if isinstance(offer, ShopCardOffer):
            _write_card(ids, numbers, pos, 1, offer.card)
        else:
            okey = offer.content_key
            ids[pos, 1] = _RELIC[okey.value] if isinstance(okey, RelicKey) else _POTION[okey.value]
        numbers[pos, PRICE], numbers[pos, AFFORDABLE] = offer.price / 100.0, float(ctx.gold >= offer.price)
        pos += 1
    if n_rel:
        ids[pos : pos + n_rel], numbers[pos : pos + n_rel] = relic_ids, relic_nums
        pos += n_rel
    if n_pot:
        ids[pos : pos + n_pot] = pot_ids
        pos += n_pot
    if n_map and map_ids is not None and map_nums is not None:
        ids[pos : pos + n_map], numbers[pos : pos + n_map] = map_ids, map_nums
        pos += n_map
    for action in actions:
        _write_candidate(ids, numbers, pos, observation, action)
        pos += 1

    return MacroInput(ids, numbers, len(actions), eligibility, smith_indices)


@dataclass(frozen=True)
class MacroBatch[A]:
    """Padded macro batch holding either host NumPy arrays or device PyTorch tensors."""

    ids: A  # [B, max_T, IDS]
    numbers: A  # [B, max_T, MACRO_NUMBERS]
    padding: A  # [B, max_T] bool
    cand_pos: A  # [B, max_C] int64
    other_mask: A  # [B, max_C] bool
    smith_mask: A  # [B, max_C] bool
    safe_smith_mask: A  # [B, max_C] bool
    has_smith: A  # [B] bool
    token_lengths: np.ndarray  # [B] int64 (CPU)
    cand_lengths: np.ndarray  # [B] int64 (CPU)

    @property
    def bsize(self) -> int:
        return len(self.token_lengths)

    @property
    def total_lens(self) -> np.ndarray:
        return self.token_lengths

    @staticmethod
    def from_packed_buffers(d: dict[str, Any], device: torch.device | None = None) -> "MacroBatch[Any]":
        """Unpack 3 contiguous dtype buffers emitted by `_sts_rollout` directly into host NumPy or GPU tensors."""
        b, mt, mc = int(d["bsize"]), int(d["max_t"]), int(d["max_c"])
        lens_flat = np.frombuffer(d["lens_buf"], dtype=np.int64).reshape(2, b)
        tok_lens = lens_flat[0].copy()
        cnd_lens = lens_flat[1].copy()

        f32_np = np.frombuffer(d["f32_buf"], dtype=np.float32)
        i64_np = np.frombuffer(d["i64_buf"], dtype=np.int64)
        u8_np = np.frombuffer(d["u8_buf"], dtype=np.bool_)

        id_sz = b * mt * IDS
        p_sz = b * mt
        mc_sz = b * mc
        o1, o2, o3, o4 = p_sz, p_sz + mc_sz, p_sz + 2 * mc_sz, p_sz + 3 * mc_sz

        if device is not None:
            nums_t = torch.from_numpy(f32_np.copy()).to(device).view(b, mt, MACRO_NUMBERS) if f32_np.size else torch.empty((b, mt, MACRO_NUMBERS), dtype=torch.float32, device=device)
            i64_t = torch.from_numpy(i64_np.copy()).to(device) if i64_np.size else torch.empty(0, dtype=torch.int64, device=device)
            u8_t = torch.from_numpy(u8_np.copy()).to(device) if u8_np.size else torch.empty(0, dtype=torch.bool, device=device)
            return MacroBatch(
                ids=i64_t[:id_sz].view(b, mt, IDS) if id_sz else i64_t.new_empty((b, mt, IDS)),
                numbers=nums_t,
                padding=u8_t[:o1].view(b, mt) if p_sz else u8_t.new_empty((b, mt)),
                cand_pos=i64_t[id_sz:].view(b, mc) if mc_sz else i64_t.new_empty((b, mc)),
                other_mask=u8_t[o1:o2].view(b, mc) if mc_sz else u8_t.new_empty((b, mc)),
                smith_mask=u8_t[o2:o3].view(b, mc) if mc_sz else u8_t.new_empty((b, mc)),
                safe_smith_mask=u8_t[o3:o4].view(b, mc) if mc_sz else u8_t.new_empty((b, mc)),
                has_smith=u8_t[o4:].view(b),
                token_lengths=tok_lens,
                cand_lengths=cnd_lens,
            )

        f32_c = f32_np.copy()
        i64_c = i64_np.copy()
        u8_c = u8_np.copy()
        return MacroBatch(
            ids=i64_c[:id_sz].reshape(b, mt, IDS),
            numbers=f32_c.reshape(b, mt, MACRO_NUMBERS),
            padding=u8_c[:o1].reshape(b, mt),
            cand_pos=i64_c[id_sz:].reshape(b, mc),
            other_mask=u8_c[o1:o2].reshape(b, mc),
            smith_mask=u8_c[o2:o3].reshape(b, mc),
            safe_smith_mask=u8_c[o3:o4].reshape(b, mc),
            has_smith=u8_c[o4:].reshape(b),
            token_lengths=tok_lens,
            cand_lengths=cnd_lens,
        )

    def to_device(self: "MacroBatch[np.ndarray]", device: torch.device) -> "MacroBatch[Tensor]":
        id_sz = self.ids.size
        int_buf = torch.from_numpy(np.concatenate((self.ids.reshape(-1), self.cand_pos.reshape(-1)))).to(device)
        p_sz, om_sz, sm_sz, ssm_sz = self.padding.size, self.other_mask.size, self.smith_mask.size, self.safe_smith_mask.size
        bool_buf = torch.from_numpy(
            np.concatenate(
                (self.padding.reshape(-1), self.other_mask.reshape(-1), self.smith_mask.reshape(-1), self.safe_smith_mask.reshape(-1), self.has_smith)
            )
        ).to(device)
        o1, o2, o3, o4 = p_sz, p_sz + om_sz, p_sz + om_sz + sm_sz, p_sz + om_sz + sm_sz + ssm_sz
        return MacroBatch(
            ids=int_buf[:id_sz].view(self.ids.shape),
            numbers=torch.from_numpy(self.numbers).to(device),
            padding=bool_buf[:o1].view(self.padding.shape),
            cand_pos=int_buf[id_sz:].view(self.cand_pos.shape),
            other_mask=bool_buf[o1:o2].view(self.other_mask.shape),
            smith_mask=bool_buf[o2:o3].view(self.smith_mask.shape),
            safe_smith_mask=bool_buf[o3:o4].view(self.safe_smith_mask.shape),
            has_smith=bool_buf[o4:].view(self.has_smith.shape),
            token_lengths=self.token_lengths,
            cand_lengths=self.cand_lengths,
        )

    def index_select(self: "MacroBatch[Tensor]", idx_np: np.ndarray, idx_gpu: Tensor) -> "MacroBatch[Tensor]":
        tok_lens = self.token_lengths[idx_np]
        cnd_lens = self.cand_lengths[idx_np]
        mt, mc = int(tok_lens.max()), int(cnd_lens.max())
        return MacroBatch(
            ids=self.ids.index_select(0, idx_gpu)[:, :mt],
            numbers=self.numbers.index_select(0, idx_gpu)[:, :mt],
            padding=self.padding.index_select(0, idx_gpu)[:, :mt].contiguous(),
            cand_pos=self.cand_pos.index_select(0, idx_gpu)[:, :mc],
            other_mask=self.other_mask.index_select(0, idx_gpu)[:, :mc],
            smith_mask=self.smith_mask.index_select(0, idx_gpu)[:, :mc],
            safe_smith_mask=self.safe_smith_mask.index_select(0, idx_gpu)[:, :mc],
            has_smith=self.has_smith.index_select(0, idx_gpu),
            token_lengths=tok_lens,
            cand_lengths=cnd_lens,
        )


def pack_macro_inputs_host(inputs: list[MacroInput]) -> MacroBatch[np.ndarray]:
    if not inputs:
        raise ValueError("Cannot pack empty macro input list")
    b = len(inputs)
    tok_lens = np.fromiter((len(r.ids) for r in inputs), dtype=np.int64, count=b)
    cnd_lens = np.fromiter((r.count for r in inputs), dtype=np.int64, count=b)
    mt, mc = int(tok_lens.max()), int(cnd_lens.max())
    ids = np.zeros((b, mt, IDS), dtype=np.int64)
    numbers = np.zeros((b, mt, MACRO_NUMBERS), dtype=np.float32)
    padding = np.ones((b, mt), dtype=np.bool_)
    cand_pos = np.zeros((b, mc), dtype=np.int64)
    other_mask = np.zeros((b, mc), dtype=np.bool_)
    smith_mask = np.zeros((b, mc), dtype=np.bool_)
    has_smith = np.zeros(b, dtype=np.bool_)
    for i, row in enumerate(inputs):
        sz, cnt = int(tok_lens[i]), int(cnd_lens[i])
        ids[i, :sz], numbers[i, :sz], padding[i, :sz] = row.ids, row.numbers, False
        cand_pos[i, :cnt] = np.arange(sz - cnt, sz, dtype=np.int64)
        if row.smith_indices:
            has_smith[i] = True
            ss = set(row.smith_indices)
            for j in row.smith_indices:
                smith_mask[i, j] = True
            for j, ok in enumerate(row.eligibility):
                if ok and j not in ss:
                    other_mask[i, j] = True
        else:
            other_mask[i, :cnt] = row.eligibility
    safe_smith_mask = smith_mask.copy()
    safe_smith_mask[~has_smith, 0] = True
    return MacroBatch(ids, numbers, padding, cand_pos, other_mask, smith_mask, safe_smith_mask, has_smith, tok_lens, cnd_lens)


def pack_macro_inputs(inputs: list[MacroInput], device: torch.device) -> MacroBatch[Tensor]:
    return pack_macro_inputs_host(inputs).to_device(device)


def merge_macro_batches(batches: list[MacroBatch[np.ndarray]], device: torch.device) -> MacroBatch[Tensor]:
    if len(batches) == 1:
        return batches[0].to_device(device)
    n = sum(b.bsize for b in batches)
    mt = max(b.ids.shape[1] for b in batches)
    mc = max(b.cand_pos.shape[1] for b in batches)
    ids = np.zeros((n, mt, IDS), dtype=np.int64)
    numbers = np.zeros((n, mt, MACRO_NUMBERS), dtype=np.float32)
    padding = np.ones((n, mt), dtype=np.bool_)
    cand_pos = np.zeros((n, mc), dtype=np.int64)
    other_mask = np.zeros((n, mc), dtype=np.bool_)
    smith_mask = np.zeros((n, mc), dtype=np.bool_)
    safe_smith_mask = np.zeros((n, mc), dtype=np.bool_)
    pos = 0
    for b in batches:
        end, wt, wc = pos + b.bsize, b.ids.shape[1], b.cand_pos.shape[1]
        ids[pos:end, :wt], numbers[pos:end, :wt], padding[pos:end, :wt] = b.ids, b.numbers, b.padding
        cand_pos[pos:end, :wc], other_mask[pos:end, :wc] = b.cand_pos, b.other_mask
        smith_mask[pos:end, :wc], safe_smith_mask[pos:end, :wc] = b.smith_mask, b.safe_smith_mask
        pos = end
    return MacroBatch(
        ids=ids,
        numbers=numbers,
        padding=padding,
        cand_pos=cand_pos,
        other_mask=other_mask,
        smith_mask=smith_mask,
        safe_smith_mask=safe_smith_mask,
        has_smith=np.concatenate([b.has_smith for b in batches]),
        token_lengths=np.concatenate([b.token_lengths for b in batches]),
        cand_lengths=np.concatenate([b.cand_lengths for b in batches]),
    ).to_device(device)
