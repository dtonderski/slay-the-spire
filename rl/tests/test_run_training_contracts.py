"""Infrastructure tests only; synthetic observations do not establish game parity."""

import json
import unittest
from dataclasses import fields, replace

from run_training.contracts import PolicyAction, controller, outcome, terminal_reward
from sts_sim import (
    FAIR_RUN_OBSERVATION_SCHEMA_VERSION,
    CompleteObservation,
    Decision,
    State,
)


class ContractTests(unittest.TestCase):
    def setUp(self):
        self.initial = State.new("HUMAN1", 0).decision()

    def complete(self, act, hp=80, actions=(), status=None):
        if status is None:
            status = (
                "ongoing"
                if actions
                else (
                    "death"
                    if hp <= 0
                    else {3: "act3_clear", 4: "heart_clear"}.get(
                        act, "unknown_complete"
                    )
                )
            )
        context = replace(
            self.initial.observation.context, act=act, player_hp=hp, outcome=status
        )
        observation = CompleteObservation(
            schema_version=FAIR_RUN_OBSERVATION_SCHEMA_VERSION,
            phase="complete",
            kind="complete",
            context=context,
            screen=None,
        )
        return Decision(
            schema_version=1, revision=1, observation=observation, actions=actions
        )

    def test_initial_is_forced_not_terminal(self):
        self.assertEqual(outcome(self.initial), "ongoing")
        self.assertEqual(controller(self.initial), "forced")

    def test_victory_with_proceed_is_not_terminal(self):
        self.assertEqual(
            outcome(self.complete(3, actions=self.initial.actions)), "ongoing"
        )
        self.assertEqual(
            controller(self.complete(4, actions=self.initial.actions)), "forced"
        )

    def test_act3_is_not_heart_success(self):
        status = outcome(self.complete(3))
        self.assertEqual(status, "act3_clear")
        self.assertEqual(terminal_reward(status, "heart"), 0)
        self.assertEqual(terminal_reward(status, "act3"), 1)

    def test_heart_terminal(self):
        self.assertEqual(outcome(self.complete(4)), "heart_clear")
        self.assertEqual(terminal_reward("heart_clear", "heart"), 1)
        self.assertEqual(controller(self.complete(4)), "terminal")

    def test_death_is_zero(self):
        self.assertEqual(outcome(self.complete(2, hp=0)), "death")
        self.assertEqual(terminal_reward("death", "heart"), 0)

    def test_ambiguous_complete_is_invalid(self):
        self.assertEqual(outcome(self.complete(1)), "invalid")

    def test_positive_hp_complete_does_not_infer_success(self):
        self.assertEqual(
            outcome(self.complete(4, status="unknown_complete")), "invalid"
        )
        self.assertEqual(outcome(self.complete(3, status="ongoing")), "invalid")

    def test_empty_nonterminal_is_invalid(self):
        self.assertEqual(outcome(replace(self.initial, actions=())), "invalid")

    def test_invalid_or_unfinished_has_no_reward(self):
        for status in ("ongoing", "invalid"):
            with self.assertRaises(ValueError):
                terminal_reward(status, "heart")
        with self.assertRaises(ValueError):
            # Deliberately invalid input tests the runtime contract.
            terminal_reward("death", "unknown")  # ty: ignore[invalid-argument-type]

    def test_descriptor_omits_transport_and_family(self):
        descriptor = PolicyAction.from_action(self.initial.actions[0])
        names = {field.name for field in fields(descriptor)}
        self.assertNotIn("revision", names)
        self.assertNotIn("family", names)
        self.assertEqual(descriptor.kind, "choose_event_option")
        self.assertEqual(descriptor.option_slot, 0)

    def test_lost_combat_is_terminal_before_death_proceed(self):
        spec = {
            "seed": 1,
            "floor": 1,
            "kind": "normal",
            "encounter": "Cultist",
            "deck": [{"key": "Strike_R", "upgrades": 0}],
            "relics": [],
            "potions": [None, None, None],
            "hp": 1,
            "max_hp": 80,
            "gold": 99,
        }
        state = State.from_synthetic_spec(json.dumps(spec))
        decision = state.decision()
        for _ in range(10):
            if outcome(decision) == "death":
                self.assertTrue(
                    decision.actions
                )  # UI still permits death-screen Proceed.
                self.assertEqual(controller(decision), "terminal")
                return
            action = next(a for a in decision.actions if a.kind == "end_turn")
            decision = state.step(action)
        self.fail("Expected the explicit 1-HP synthetic combat to end in death")

    def test_macro_is_screen_routed(self):
        native = State.new("HUMAN1", 0)
        decision = native.decision()
        for _ in range(10):
            if len(decision.actions) > 1:
                self.assertEqual(controller(decision), "macro")
                return
            decision = native.step(decision.actions[0])
        self.fail("Expected a macro choice after Neow Talk")


if __name__ == "__main__":
    unittest.main()
