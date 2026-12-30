"""Public position-free token macro observation encoder + anti-loop public restrictions."""

import hashlib
from collections import Counter
from dataclasses import dataclass
from functools import lru_cache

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
    EventChoice,
    EventScreen,
    GridScreen,
    MapNode,
    MapScreen,
    QueuedCardReward,
    RelicOffer,
    RewardScreen,
    ShopCardOffer,
    ShopOffer,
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
HP_FRACTION, HP, MAX_HP, GOLD, FLOOR, DECK_SIZE, RUBY, EMERALD, SAPPHIRE, FINAL_ACT = range(10)
PRICE, AFFORDABLE, AMOUNT, DISTANCE, BURNING, UPGRADES = range(10, 16)
AHEAD = 16
COST, COST_MODIFIED, TEMPORARY, DYNAMIC, SELECTED = range(AHEAD + len(ROOMS), AHEAD + len(ROOMS) + 5)
COUNTERS = SELECTED + 1
COUNTER_SLOTS = 3
MACRO_NUMBERS = COUNTERS + COUNTER_SLOTS

Token = tuple[list[int], dict[int, float]]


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
    """Public-only anti-loop restrictions (native legality unchanged).

    - Commit room exit (`return_to_room`) and merchant exit (`enter_shop` after `leave_shop`).
    - Direct campfire smithing (`rest_open_smith` masked whenever `rest_smith` is legal).
    - Closing a card reward without taking a card is final (`closed_card_rewards`).
    - Avoid visible optional Prismatic Shard (unsupported cross-color cards, Issue #202).
    """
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
    closed = closed_card_rewards
    if closed is not None and all(a.kind in _OPEN_CARD_REWARD for a in actions):
        closed = None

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

        blocked_shard = avoid_prismatic and len(actions) > 1 and key == RelicKey.PRISMATIC_SHARD
        blocked_nav = action.kind == "return_to_room" or (shop_finished and action.kind == "enter_shop")
        blocked_smith = direct_smith and action.kind == "rest_open_smith"
        blocked_reopen = closed is not None and closed.blocks(observation, action)
        blocked_boss_skip = action.kind == "skip_reward" and has_boss_proceed
        blocked_full_potion = (
            action.kind == "take_potion_reward" and belt_full and not has_sozu and len(actions) > 1
        )
        blocked_grid_toggle = False
        if isinstance(observation.screen, GridScreen):
            gs = observation.screen
            if action.kind == "toggle_grid_card":
                already_selected = action.card_slot == gs.selected or action.card_slot in gs.selected_indices
                blocked_grid_toggle = has_confirm_grid or already_selected
            elif action.kind == "cancel_grid" and len(actions) > 1:
                blocked_grid_toggle = True
        result.append(
            not (
                blocked_shard
                or blocked_nav
                or blocked_smith
                or blocked_reopen
                or blocked_boss_skip
                or blocked_full_potion
                or blocked_grid_toggle
            )
        )

    if not any(result):
        raise ValueError("Policy restriction left no eligible macro action")
    return tuple(result)


@lru_cache(maxsize=65536)
def _text(text: str) -> int:
    digest = hashlib.blake2b(text.encode(), digest_size=8).digest()
    return _TEXT0 + int.from_bytes(digest, "little") % TEXT_BUCKETS


def _card(card: Card) -> Token:
    key = card.content_key.value
    ids = [_CARD[key.removesuffix("+")]]
    if key.endswith("+") or card.upgrade_level:
        ids.append(_text("upgraded"))
    if card.bottled:
        ids.append(_text("bottled"))
    values = card.dynamic
    dynamic = sum(
        v or 0
        for v in (
            values.rampage_damage_bonus,
            values.ritual_dagger_damage_bonus,
            values.windmill_retain_damage,
            values.steam_barrier_block_reduction,
        )
    )
    return ids, {
        UPGRADES: card.upgrade_level / 5.0,
        COST: card.cost / 3.0,
        COST_MODIFIED: float(card.cost_is_modified),
        TEMPORARY: float(card.temporary),
        DYNAMIC: dynamic / 10.0,
    }


def _relic(relic: Relic) -> Token:
    if len(relic.state) > COUNTER_SLOTS:
        raise ValueError(f"Too many public counters on {relic.content_key.value}")
    counters = sorted(relic.state, key=lambda c: c.key.value)
    return [_text("type=relic"), _RELIC[relic.content_key.value]], {
        COUNTERS + i: c.value / 10.0 for i, c in enumerate(counters)
    }


def _price(gold: int, value: int) -> dict[int, float]:
    return {PRICE: value / 100.0, AFFORDABLE: float(gold >= value)}


def _shop_offer(gold: int, offer: ShopOffer) -> Token:
    if isinstance(offer, ShopCardOffer):
        ids, numbers = _card(offer.card)
    else:
        key = offer.content_key
        ids = [_RELIC[key.value] if isinstance(key, RelicKey) else _POTION[key.value]]
        numbers = {}
    return [_text("type=shop_offer"), *ids], numbers | _price(gold, offer.price)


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


@lru_cache(maxsize=256)
def _map_tokens(screen: MapScreen) -> tuple[Token, ...]:
    return tuple(
        (
            [_text("type=map"), _text(f"room={screen.nodes[slot].room_kind}")],
            {DISTANCE: dist / 15.0, BURNING: float(screen.nodes[slot].burning_elite)},
        )
        for slot, dist in _ahead(screen.nodes, screen.reachable_nodes).items()
    )


def _candidate_facts(observation: Observation, action: PolicyAction) -> tuple[object, ...]:
    facts: list[object] = [action]

    def at(items: tuple, slot: int | None) -> object:
        if slot is None or not 0 <= slot < len(items):
            raise ValueError(f"Unresolved public candidate reference: {action.kind}")
        return items[slot]

    if action.potion_slot is not None:
        facts.append(at(observation.context.potion_slots, action.potion_slot))
    if observation.kind == "event" and action.kind == "choose_event_option":
        assert isinstance(observation.screen, EventScreen)
        facts.append(at(observation.screen.choices, action.option_slot))
    if action.card_slot is not None:
        cards = observation.screen.cards if isinstance(observation.screen, GridScreen) else observation.context.deck
        facts.append(at(cards, action.card_slot))
    if action.node_slot is not None:
        assert isinstance(observation.screen, MapScreen)
        node = observation.screen.nodes[action.node_slot]
        facts.extend((node, tuple(observation.screen.nodes[i] for i in node.children)))
    if action.shop_slot is not None:
        assert isinstance(observation.screen, ShopScreen)
        offers = {
            "buy_shop_card": observation.screen.cards,
            "buy_shop_relic": observation.screen.relics,
            "buy_shop_potion": observation.screen.potions,
        }
        facts.append(at(offers[action.kind], action.shop_slot))
    if isinstance(observation.screen, RewardScreen):
        screen = observation.screen
        if action.reward_slot is not None:
            offers = {
                "take_card_reward": screen.cards,
                "take_relic_reward_at": screen.relic_offers,
                "choose_boss_relic_reward": screen.boss_relic_choices,
                "open_queued_card_reward": screen.queued_card_rewards,
                "take_potion_reward": screen.potion_offers or (screen.potion_offer,),
            }
            facts.append(at(offers[action.kind], action.reward_slot))
        if action.kind == "take_relic_reward":
            facts.append(screen.relic_offer)
        if action.kind == "take_sapphire_key":
            facts.append(at(screen.relic_offers, screen.sapphire_key_relic_slot))
        if action.kind in ("take_gold_reward", "take_stolen_gold_reward"):
            facts.append(screen.gold_offer if action.kind == "take_gold_reward" else screen.stolen_gold_offer)
    return tuple(facts)


def _candidate_token(observation: Observation, action: PolicyAction) -> Token:
    ids = [_text("type=candidate"), _text(f"kind={action.kind}")]
    numbers: dict[int, float] = {}
    gold = observation.context.gold
    screen = observation.screen

    if action.kind == "open_shop_remove":
        assert isinstance(screen, ShopScreen) and screen.remove_cost is not None
        numbers.update(_price(gold, screen.remove_cost))

    for fact in _candidate_facts(observation, action)[1:]:
        if isinstance(fact, CardSlot):
            fact = fact.card
        if isinstance(fact, Card):
            c_ids, c_nums = _card(fact)
            ids += c_ids
            numbers |= c_nums
            if action.kind == "toggle_grid_card":
                assert isinstance(screen, GridScreen)
                numbers[SELECTED] = float(
                    action.card_slot == screen.selected or action.card_slot in screen.selected_indices
                )
        elif isinstance(fact, ShopCardOffer):
            c_ids, c_nums = _card(fact.card)
            ids += c_ids
            numbers |= c_nums
            numbers.update(_price(gold, fact.price))
        elif isinstance(fact, ShopOffer):
            key = fact.content_key
            ids.append(_RELIC[key.value] if isinstance(key, RelicKey) else _POTION[key.value])
            numbers.update(_price(gold, fact.price))
        elif isinstance(fact, RelicOffer):
            ids.append(_RELIC[fact.content_key.value])
        elif isinstance(fact, RelicKey):
            ids.append(_RELIC[fact.value])
        elif isinstance(fact, PotionKey):
            ids.append(_POTION[fact.value])
        elif isinstance(fact, PotionSlot):
            if fact.content_key is not None:
                ids.append(_POTION[fact.content_key.value])
        elif isinstance(fact, EventChoice):
            assert isinstance(screen, EventScreen)
            ids.append(_text(f"choice={screen.event.value}:{fact.label}"))
        elif isinstance(fact, MapNode):
            assert isinstance(screen, MapScreen)
            ids.append(_text(f"room={fact.room_kind}"))
            numbers[BURNING] = float(fact.burning_elite)
            rooms: Counter[str] = Counter(screen.nodes[slot].room_kind for slot in _ahead(screen.nodes, fact.children))
            denom = max(1, sum(rooms.values()))
            for col, room in enumerate(ROOMS):
                numbers[AHEAD + col] = rooms[room] / denom
        elif isinstance(fact, QueuedCardReward):
            numbers[AMOUNT] = fact.choice_count / 100.0
        elif isinstance(fact, int):
            numbers[AMOUNT] = fact / 100.0
        elif isinstance(fact, tuple) or fact is None:
            continue
        else:
            raise TypeError(f"Unsupported candidate fact: {type(fact).__name__}")
    return ids, numbers


@dataclass(frozen=True, eq=False, slots=True)
class MacroInput:
    """One public macro decision: context tokens followed by one token per legal candidate."""

    ids: np.ndarray  # [tokens, IDS] int64
    numbers: np.ndarray  # [tokens, MACRO_NUMBERS] float32
    count: int
    eligibility: tuple[bool, ...]
    smith_indices: tuple[int, ...]  # eligible candidate indices whose kind == "rest_smith"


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

    context = observation.context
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
    tokens: list[Token] = [
        (
            [
                _text("type=summary"),
                _text(f"screen={observation.kind}"),
                _text(f"act={context.act}"),
                _text(f"boss={context.act_boss}"),
                _text(f"detail={detail}"),
                _text(f"previous={previous.kind if previous else None}"),
            ],
            {
                HP_FRACTION: context.player_hp / max(1, context.player_max_hp),
                HP: context.player_hp / 100.0,
                MAX_HP: context.player_max_hp / 100.0,
                GOLD: float(np.log1p(context.gold)) / 7.0,
                FLOOR: context.floor / 55.0,
                DECK_SIZE: len(context.deck) / 40.0,
                RUBY: float(context.keys.ruby),
                EMERALD: float(context.keys.emerald),
                SAPPHIRE: float(context.keys.sapphire),
                FINAL_ACT: float(context.final_act_available),
            },
        )
    ]
    for card in context.deck:
        c_ids, c_nums = _card(card)
        tokens.append(([_text("type=deck"), *c_ids], c_nums))
    if isinstance(screen, RewardScreen):
        for slot in screen.cards:
            c_ids, c_nums = _card(slot.card)
            tokens.append(([_text("type=reward_card"), *c_ids], c_nums))
    if isinstance(screen, ShopScreen):
        tokens += [
            _shop_offer(context.gold, offer)
            for offer in (*screen.cards, *screen.relics, *screen.potions)
            if not offer.sold
        ]
    tokens += [_relic(relic) for relic in context.relics]
    tokens += [
        (
            [_text("type=potion"), _POTION[slot.content_key.value] if slot.content_key is not None else _text("empty")],
            {},
        )
        for slot in context.potion_slots
    ]
    if context.map is not None:
        tokens += _map_tokens(context.map)
    tokens += [_candidate_token(observation, action) for action in actions]

    ids = np.zeros((len(tokens), IDS), dtype=np.int64)
    numbers = np.zeros((len(tokens), MACRO_NUMBERS), dtype=np.float32)
    for row, (t_ids, t_nums) in enumerate(tokens):
        if len(t_ids) > IDS:
            raise ValueError(f"Token exceeded {IDS} id slots")
        ids[row, : len(t_ids)] = t_ids
        for col, val in t_nums.items():
            numbers[row, col] = val
    return MacroInput(ids, numbers, len(actions), eligibility, smith_indices)


@dataclass(frozen=True)
class MacroBatch:
    ids: Tensor  # [B, max_T, IDS]
    numbers: Tensor  # [B, max_T, MACRO_NUMBERS]
    padding: Tensor  # [B, max_T] bool (True where padded)
    cand_starts: tuple[int, ...]  # start token index of candidates in each row
    lengths: tuple[int, ...]
    eligibilities: tuple[tuple[bool, ...], ...]
    smith_indices: tuple[tuple[int, ...], ...]


def pack_macro_inputs(inputs: list[MacroInput], device: torch.device) -> MacroBatch:
    if not inputs:
        raise ValueError("Cannot pack empty macro input list")
    max_t = max(len(row.ids) for row in inputs)
    ids = np.zeros((len(inputs), max_t, IDS), dtype=np.int64)
    numbers = np.zeros((len(inputs), max_t, MACRO_NUMBERS), dtype=np.float32)
    padding = np.ones((len(inputs), max_t), dtype=np.bool_)
    starts: list[int] = []
    for i, row in enumerate(inputs):
        size = len(row.ids)
        ids[i, :size] = row.ids
        numbers[i, :size] = row.numbers
        padding[i, :size] = False
        starts.append(size - row.count)
    return MacroBatch(
        ids=torch.from_numpy(ids).to(device),
        numbers=torch.from_numpy(numbers).to(device),
        padding=torch.from_numpy(padding).to(device),
        cand_starts=tuple(starts),
        lengths=tuple(row.count for row in inputs),
        eligibilities=tuple(row.eligibility for row in inputs),
        smith_indices=tuple(row.smith_indices for row in inputs),
    )
