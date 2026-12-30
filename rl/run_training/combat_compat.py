"""Explicit weights-only migration of legacy v1/v2 combat vocabularies to v3."""

from collections.abc import Mapping

from encoders.cards import CARD_FEATURE_DIM
from encoders.enemies import ENEMY_EMBEDDING_DIM
from encoders.player import PLAYER_STAT_DIM
from encoders.potions import POTION_EMBEDDING_DIM
from encoders.vocabulary import (
    CARD_KEYS,
    CARD_KEYS_V1,
    CARD_KEYS_V2,
    POWER_KEYS,
    POWER_KEYS_V1,
)
from torch import Tensor, nn

_V3_CARD_ADDITIONS = (
    "BLUR",
    "DISTRACTION",
    "EMPTY_FIST",
    "EXPERTISE",
    "FLYING_KNEE",
    "FOREIGN_INFLUENCE",
    "MASTER_REALITY",
    "PERSEVERANCE",
    "STACK",
    "TEMPEST",
)
_V3_POWER_ADDITIONS = ("blur", "draw_card", "energized", "master_reality")
_ENEMY_POWER_OFFSET = ENEMY_EMBEDDING_DIM + 4


def _insert_zero_columns(source: Tensor, target_shape: tuple[int, ...], offset: int, extra: int) -> Tensor:
    extended = source.new_zeros(target_shape)
    extended[:, :offset] = source[:, :offset]
    extended[:, offset + extra :] = source[:, offset:]
    return extended


def frozen_weights(model: nn.Module, weights: Mapping[str, Tensor], *, adapt_legacy: bool) -> dict[str, Tensor]:
    expected = model.state_dict()
    if set(weights) != set(expected):
        raise ValueError("Frozen combat checkpoint parameter keys differ")
    card_key = "observation_encoder.cards.embedding.weight"
    player_key = "observation_encoder.player.projection.weight"
    enemy_key = "observation_encoder.enemies.projection.weight"
    play_key = "action_encoder.encoders.play_hand_slot.0.weight"
    potion_key = "action_encoder.encoders.use_potion_slot.0.weight"
    legacy_keys = {card_key, player_key, enemy_key, play_key, potion_key}

    result = dict(weights)
    if adapt_legacy:
        if CARD_KEYS != CARD_KEYS_V2 + _V3_CARD_ADDITIONS:
            raise ValueError("Unsupported target card vocabulary for legacy migration")
        if POWER_KEYS != POWER_KEYS_V1 + _V3_POWER_ADDITIONS:
            raise ValueError("Unsupported target power vocabulary for legacy migration")

        legacy_card_rows = (len(CARD_KEYS_V1), len(CARD_KEYS_V2))
        source_cards = weights[card_key]
        target_cards = expected[card_key]
        if source_cards.shape[0] not in legacy_card_rows or source_cards.shape[1] != target_cards.shape[1]:
            raise ValueError("Explicit legacy adaptation requires a v1 or v2 card embedding")
        extended_cards = source_cards.new_zeros(target_cards.shape)
        extended_cards[: source_cards.shape[0]] = source_cards
        result[card_key] = extended_cards

        extra_powers = len(POWER_KEYS) - len(POWER_KEYS_V1)
        power_offsets = {
            player_key: PLAYER_STAT_DIM + len(POWER_KEYS_V1),
            enemy_key: _ENEMY_POWER_OFFSET + len(POWER_KEYS_V1),
            play_key: CARD_FEATURE_DIM + _ENEMY_POWER_OFFSET + len(POWER_KEYS_V1),
            potion_key: POTION_EMBEDDING_DIM + _ENEMY_POWER_OFFSET + len(POWER_KEYS_V1),
        }
        for name, offset in power_offsets.items():
            source = weights[name]
            target = expected[name]
            if source.shape != (target.shape[0], target.shape[1] - extra_powers):
                raise ValueError(f"Explicit legacy adaptation requires v1/v2 power dimensions: {name}")
            result[name] = _insert_zero_columns(source, tuple(target.shape), offset, extra_powers)

    for name, value in result.items():
        if value.shape != expected[name].shape:
            if name in legacy_keys and not adapt_legacy:
                raise ValueError("Legacy combat checkpoint requires explicit --adapt-legacy-combat-checkpoint")
            raise ValueError(f"Frozen combat checkpoint shape mismatch: {name}")
    return result
