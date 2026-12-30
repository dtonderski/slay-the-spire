"""Stable public card and power IDs: frozen v1/v2 prefixes, then lexical additions."""

import json
from pathlib import Path

from sts_sim import CardKey, PowerKey

CARD_KEYS_V1: tuple[str, ...] = tuple(json.loads(Path(__file__).with_name("legacy_cards_v1.json").read_text()))
if len(CARD_KEYS_V1) != 322 or len(set(CARD_KEYS_V1)) != 322:
    raise ValueError("Malformed legacy card vocabulary")
CARD_KEYS_V2: tuple[str, ...] = CARD_KEYS_V1 + ("COLD_SNAP", "PIERCING_WAIL")
current_cards = {str(key) for key in CardKey}
if not set(CARD_KEYS_V2) <= current_cards:
    raise ValueError("A legacy public card identity was removed")
CARD_KEYS = CARD_KEYS_V2 + tuple(sorted(current_cards - set(CARD_KEYS_V2)))
CARD_TO_INDEX = {CardKey(key): index for index, key in enumerate(CARD_KEYS)}

POWER_KEYS_V1: tuple[str, ...] = tuple(json.loads(Path(__file__).with_name("legacy_powers_v1.json").read_text()))
if len(POWER_KEYS_V1) != 72 or len(set(POWER_KEYS_V1)) != 72:
    raise ValueError("Malformed legacy power vocabulary")
current_powers = {str(key) for key in PowerKey}
if not set(POWER_KEYS_V1) <= current_powers:
    raise ValueError("A legacy public power identity was removed")
POWER_KEYS = POWER_KEYS_V1 + tuple(sorted(current_powers - set(POWER_KEYS_V1)))
POWER_TO_INDEX = {PowerKey(key): index for index, key in enumerate(POWER_KEYS)}
