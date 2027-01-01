"""Correctness, fairness, and numerical invariant tests for V1 Act-1 tandem PPO."""

import math
import sys
import unittest
from pathlib import Path

import numpy as np
import torch
from sts_sim import State

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from collector import (
    BehaviorCounts,
    EpisodeResult,
    RustRolloutCollector,
    StepRecord,
    collect_episodes,
    compute_mc_returns,
    episode_environment_seed,
    rust_rollout_available,
)
from combat_encoder import (
    CombatRowRef,
    RUN_CONTEXT_DIM,
    NumericBatch,
    build_combat_batch,
    collate_combat_refs_host,
    merge_combat_batches,
)
from macro_encoder import (
    IDS,
    MACRO_NUMBERS,
    MacroInput,
    PolicyAction,
    pack_macro_inputs,
)
from models import (
    CombatActor,
    CombatCritic,
    MacroActor,
    MacroCritic,
    _sample_categorical_inverse_cdf,
    hl_gauss_edges,
    hl_gauss_target_probs,
)
from ppo import PPOConfig, compute_unified_gae, ppo_update


def _make_campfire_input(n_smith: int = 15, n_other: int = 2) -> MacroInput:
    """Synthetic campfire MacroInput: n_other (heal/recall) + n_smith upgrade candidates."""
    n_cand = n_other + n_smith
    # 1 summary token + n_cand candidate tokens with distinct IDs so representations differ
    ids = np.zeros((1 + n_cand, IDS), dtype=np.int64)
    ids[0, 0] = 1
    for j in range(n_cand):
        ids[1 + j, 0] = 10 + j
    numbers = np.zeros((1 + n_cand, MACRO_NUMBERS), dtype=np.float32)
    numbers[0, 0] = 0.5
    eligibility = (True,) * n_cand
    smith_indices = tuple(range(n_other, n_cand))
    return MacroInput(ids=ids, numbers=numbers, count=n_cand, eligibility=eligibility, smith_indices=smith_indices)


class TestV1Correctness(unittest.TestCase):
    def test_hierarchical_campfire_zero_init_uniform_families(self) -> None:
        torch.manual_seed(0)
        actor = MacroActor(width=32, layers=1, heads=4)
        inp = _make_campfire_input(n_smith=15, n_other=2)  # heal, recall, 15 smiths
        batch = pack_macro_inputs([inp], torch.device("cpu"))
        with torch.no_grad():
            probs = actor.full_action_probs(batch)[0]
            self.assertAlmostEqual(float(probs.sum()), 1.0, places=6)
            self.assertAlmostEqual(float(probs[0]), 1.0 / 3.0, places=6)
            self.assertAlmostEqual(float(probs[1]), 1.0 / 3.0, places=6)
            self.assertAlmostEqual(float(probs[2:].sum()), 1.0 / 3.0, places=6)
            for j in range(2, 17):
                self.assertAlmostEqual(float(probs[j]), 1.0 / 45.0, places=6)

            # Family entropy must be log(3), NOT biased by log(15)
            _, ent = actor.evaluate(batch, [2])
            self.assertAlmostEqual(float(ent[0]), math.log(3.0), places=5)

    def test_hierarchical_campfire_exact_probs_and_no_entropy_bias(self) -> None:
        torch.manual_seed(42)
        actor = MacroActor(width=32, layers=1, heads=4)
        with torch.no_grad():
            actor.policy_head.weight.normal_(0, 0.5)
            actor.smith_card_head.weight.normal_(0, 0.5)

        inp = _make_campfire_input(n_smith=15, n_other=2)
        batch = pack_macro_inputs([inp], torch.device("cpu"))
        with torch.no_grad():
            probs = actor.full_action_probs(batch)[0]
        self.assertAlmostEqual(float(probs.sum()), 1.0, places=5)

        # Verify evaluate() log_prob matches log(full_action_probs) for every native action
        with torch.no_grad():
            for a in range(inp.count):
                lp, ent = actor.evaluate(batch, [a])
                self.assertAlmostEqual(float(lp[0].exp()), float(probs[a]), places=5)
                # Family entropy is bounded above by log(3) even with 15 smith actions
                self.assertLessEqual(float(ent[0]), math.log(3.0) + 1e-5)

        # Verify gradients flow through both heads for smith actions
        actor.zero_grad()
        lp, ent = actor.evaluate(batch, [5])
        (-lp[0] - 0.01 * ent[0]).backward()
        self.assertIsNotNone(actor.policy_head.weight.grad)
        self.assertIsNotNone(actor.smith_card_head.weight.grad)
        self.assertGreater(float(actor.policy_head.weight.grad.abs().sum()), 0.0)
        self.assertGreater(float(actor.smith_card_head.weight.grad.abs().sum()), 0.0)

    def test_hierarchical_campfire_greedy_uses_family_first(self) -> None:
        """If P(smith)=0.60 split over 15 cards (0.04 each) and P(heal)=0.40, greedy must pick smith."""
        torch.manual_seed(7)
        actor = MacroActor(width=16, layers=1, heads=4)
        inp = _make_campfire_input(n_smith=15, n_other=1)  # 1 heal + 15 smiths
        batch = pack_macro_inputs([inp], torch.device("cpu"))

        # Force z_smith > z_heal by making heal token distinct and biasing policy_head
        with torch.no_grad():
            hidden = actor.backbone(batch)
            h_heal = hidden[0, 1]
            h_smith = hidden[0, 2:].mean(dim=0)
            direction = h_smith - h_heal
            actor.policy_head.weight.copy_(direction.unsqueeze(0) / (direction.norm() + 1e-6) * 0.5)
            actor.policy_head.bias.zero_()
            actor.smith_card_head.weight.zero_()
            actor.smith_card_head.bias.zero_()

        with torch.no_grad():
            probs = actor.full_action_probs(batch)[0]
        p_heal = float(probs[0])
        p_smith_total = float(probs[1:].sum())
        max_single_smith = float(probs[1:].max())
        self.assertGreater(p_smith_total, p_heal)
        self.assertGreater(p_heal, max_single_smith)

        with torch.no_grad():
            choices, _, p_smiths = actor.act(batch, greedy=True)
        self.assertIn(choices[0], inp.smith_indices)
        self.assertIsNotNone(p_smiths[0])
        assert p_smiths[0] is not None
        self.assertAlmostEqual(p_smiths[0], p_smith_total, places=5)

    def test_hierarchical_campfire_smith_only(self) -> None:
        """Campfire with only smith actions (e.g. Coffee Dripper, no recall) works with zero entropy."""
        actor = MacroActor(width=16, layers=1, heads=4)
        inp = _make_campfire_input(n_smith=5, n_other=0)
        batch = pack_macro_inputs([inp], torch.device("cpu"))
        with torch.no_grad():
            probs = actor.full_action_probs(batch)[0]
            self.assertAlmostEqual(float(probs.sum()), 1.0, places=6)
            lp, ent = actor.evaluate(batch, [2])
            self.assertAlmostEqual(float(ent[0]), 0.0, places=6)
            self.assertAlmostEqual(float(lp[0]), math.log(1.0 / 5.0), places=5)

    def test_combat_toggle_anti_loop_eligibility(self) -> None:
        from combat_encoder import KIND_CODE, SELECTION_KIND_NAMES, _combat_eligibility

        toggle = KIND_CODE["toggle_visible_card"]
        confirm = KIND_CODE["confirm_selection"]
        cands = np.array(
            [
                [toggle, -1, -1, 0, -1],
                [toggle, -1, -1, 1, -1],
                [confirm, -1, -1, -1, -1],
            ],
            dtype=np.int64,
        )
        # Fixed-count selection (headbutt) with confirm legal -> all toggles masked
        headbutt_id = SELECTION_KIND_NAMES.index("headbutt_put_on_draw")
        elig = _combat_eligibility(cands, headbutt_id, np.array([[0]], dtype=np.int64))
        self.assertEqual(elig.tolist(), [False, False, True])

        # Variable-count selection (gambling_chip) -> already-selected slot 0 masked, slot 1 & confirm allowed
        gchip_id = SELECTION_KIND_NAMES.index("gambling_chip")
        elig_gc = _combat_eligibility(cands, gchip_id, np.array([[0]], dtype=np.int64))
        self.assertEqual(elig_gc.tolist(), [False, True, True])

    def test_causal_mc_returns_and_quarantine(self) -> None:
        dummy_mi = _make_campfire_input(n_smith=2, n_other=1)
        ep = EpisodeResult(
            seed="1",
            status="act1_clear",
            steps=[
                StepRecord("macro", dummy_mi, 0, -1.0, reward=0.0625),
                StepRecord("combat", dummy_mi, 0, -1.0, reward=0.0),
                StepRecord("combat", dummy_mi, 0, -1.0, reward=0.0625),
                StepRecord("macro", dummy_mi, 0, -1.0, reward=5.0),
            ],
            total_reward=5.125,
            accepted_actions=4,
            furthest_act1_floor=16,
            final_deck_size=12,
            final_upgrades=1,
            behavior=BehaviorCounts(),
        )
        c_rets, m_rets = compute_mc_returns([ep])
        # Step 0 (macro): 0.0625 + 0 + 0.0625 + 5.0 = 5.125
        # Step 1 (combat): 0 + 0.0625 + 5.0 = 5.0625
        # Step 2 (combat): 0.0625 + 5.0 = 5.0625
        # Step 3 (macro): 5.0 (no past rewards leaked!)
        self.assertEqual(m_rets, [5.125, 5.0])
        self.assertEqual(c_rets, [5.0625, 5.0625])

        bad_ep = EpisodeResult(
            seed="2",
            status="error",
            steps=[],
            total_reward=None,
            accepted_actions=0,
            furthest_act1_floor=0,
            final_deck_size=10,
            final_upgrades=0,
            behavior=BehaviorCounts(),
            error="boom",
        )
        with self.assertRaises(ValueError):
            compute_mc_returns([ep, bad_ep])

    def test_unified_cross_domain_gae_exact_and_boundaries(self) -> None:
        # Two episodes across macro <-> combat transitions:
        # Ep 1: M0(r=0.1, V=1.0) -> C0(r=0.0, V=2.0) -> C1(r=0.5, V=1.5) -> M1(r=2.0, V=3.0, done)
        # Ep 2: M2(r=0.2, V=0.5) -> C2(r=1.0, V=1.0, done)
        step_is_macro = np.array([True, False, False, True, True, False], dtype=np.bool_)
        step_rewards = np.array([0.1, 0.0, 0.5, 2.0, 0.2, 1.0], dtype=np.float32)
        step_dones = np.array([False, False, False, True, False, True], dtype=np.bool_)
        c_vals = np.array([2.0, 1.5, 1.0], dtype=np.float32)
        m_vals = np.array([1.0, 3.0, 0.5], dtype=np.float32)

        # 1. lambda = 1.0 telescopes exactly to MC returns and (MC - V)
        c_adv1, c_ret1, m_adv1, m_ret1 = compute_unified_gae(
            step_rewards, step_dones, step_is_macro, c_vals, m_vals, gae_lambda=1.0
        )
        np.testing.assert_allclose(m_ret1, [2.6, 2.0, 1.2], atol=1e-6)
        np.testing.assert_allclose(c_ret1, [2.5, 2.5, 1.0], atol=1e-6)
        np.testing.assert_allclose(m_adv1, [1.6, -1.0, 0.7], atol=1e-6)
        np.testing.assert_allclose(c_adv1, [0.5, 1.0, 0.0], atol=1e-6)

        # 2. lambda = 0.0 is exact 1-step TD across domain boundaries with V_T = 0 at done
        # Ep 1 deltas: d3 = 2.0 + 0 - 3.0 = -1.0 (NO leak from Ep 2's V=0.5!)
        #              d2 = 0.5 + 3.0 - 1.5 = 2.0
        #              d1 = 0.0 + 1.5 - 2.0 = -0.5
        #              d0 = 0.1 + 2.0 - 1.0 = 1.1
        # Ep 2 deltas: d5 = 1.0 + 0 - 1.0 = 0.0
        #              d4 = 0.2 + 1.0 - 0.5 = 0.7
        c_adv0, c_ret0, m_adv0, m_ret0 = compute_unified_gae(
            step_rewards, step_dones, step_is_macro, c_vals, m_vals, gae_lambda=0.0
        )
        np.testing.assert_allclose(m_adv0, [1.1, -1.0, 0.7], atol=1e-6)
        np.testing.assert_allclose(c_adv0, [-0.5, 2.0, 0.0], atol=1e-6)
        np.testing.assert_allclose(m_ret0, m_vals + m_adv0, atol=1e-6)
        np.testing.assert_allclose(c_ret0, c_vals + c_adv0, atol=1e-6)

        # 3. lambda = 0.9 exact backward recursion
        # Ep 1: A3 = -1.0
        #       A2 = 2.0 + 0.9 * (-1.0) = 1.1
        #       A1 = -0.5 + 0.9 * 1.1 = 0.49
        #       A0 = 1.1 + 0.9 * 0.49 = 1.541
        # Ep 2: A5 = 0.0
        #       A4 = 0.7 + 0.9 * 0.0 = 0.7
        c_adv9, c_ret9, m_adv9, m_ret9 = compute_unified_gae(
            step_rewards, step_dones, step_is_macro, c_vals, m_vals, gae_lambda=0.9
        )
        np.testing.assert_allclose(m_adv9, [1.541, -1.0, 0.7], atol=1e-5)
        np.testing.assert_allclose(c_adv9, [0.49, 1.1, 0.0], atol=1e-5)
        np.testing.assert_allclose(m_ret9, [2.541, 2.0, 1.2], atol=1e-5)
        np.testing.assert_allclose(c_ret9, [2.49, 2.6, 1.0], atol=1e-5)

        # 4. Fail-fast guards
        with self.assertRaises(ValueError):
            compute_unified_gae(step_rewards, step_dones, step_is_macro, c_vals, m_vals, gae_lambda=1.01)
        with self.assertRaises(ValueError):
            bad_dones = step_dones.copy()
            bad_dones[-1] = False
            compute_unified_gae(step_rewards, bad_dones, step_is_macro, c_vals, m_vals, gae_lambda=0.99)
        with self.assertRaises(ValueError):
            compute_unified_gae(step_rewards, step_dones, step_is_macro, c_vals[:-1], m_vals, gae_lambda=0.99)

    def test_worker_pool_unified_gae_ppo_update(self) -> None:
        torch.manual_seed(41)
        device = torch.device("cpu")
        ca = CombatActor(width=32, layers=1, heads=4).to(device)
        cc = CombatCritic(width=32, layers=1, heads=4).to(device)
        ma = MacroActor(width=32, layers=1, heads=4).to(device)
        mc = MacroCritic(width=32, layers=1, heads=4).to(device)
        with torch.no_grad():
            cc.value_head.weight.normal_(0, 0.3)
            mc.value_head.weight.normal_(0, 0.3)
        init_sds = [
            {k: v.detach().clone() for k, v in net.state_dict().items()}
            for net in (ca, cc, ma, mc)
        ]

        with RustRolloutCollector(num_threads=2) as pool:
            batch = pool.collect(
                ["4001", "4002", "4003", "4004"], [41, 42, 43, 44], ca, ma, device=device, objective="act1", greedy=False
            )
        self.assertEqual(int((~batch.step_is_macro).sum()), len(batch.combat_returns))
        self.assertEqual(int(batch.step_is_macro.sum()), len(batch.macro_returns))
        self.assertEqual(int(batch.step_dones.sum()), len(batch.episodes))

        # lambda=1.0: critic_target_r2 matches critic_r2 (MC returns)
        opts1 = [torch.optim.Adam(net.parameters(), lr=1e-3) for net in (ca, cc, ma, mc)]
        m1 = ppo_update(
            batch, ca, cc, ma, mc, *opts1,
            PPOConfig(epochs=2, critic_epochs=1, minibatch_size=64, gae_lambda=1.0),
            np.random.default_rng(13), device,
        )
        self.assertAlmostEqual(m1["combat/critic_r2"], m1["combat/critic_target_r2"], places=5)
        self.assertAlmostEqual(m1["macro/critic_r2"], m1["macro/critic_target_r2"], places=5)

        # Reset and run lambda=0.95 on the exact same batch
        for net, sd in zip((ca, cc, ma, mc), init_sds, strict=True):
            net.load_state_dict(sd)
        opts95 = [torch.optim.Adam(net.parameters(), lr=1e-3) for net in (ca, cc, ma, mc)]
        m95 = ppo_update(
            batch, ca, cc, ma, mc, *opts95,
            PPOConfig(epochs=2, critic_epochs=1, minibatch_size=64, gae_lambda=0.95),
            np.random.default_rng(13), device,
        )
        self.assertAlmostEqual(m95["combat/critic_r2"], m1["combat/critic_r2"], places=5)
        self.assertAlmostEqual(m95["macro/critic_r2"], m1["macro/critic_r2"], places=5)
        self.assertNotAlmostEqual(m95["combat/critic_target_r2"], m95["combat/critic_r2"], places=3)
        self.assertGreater(m95["combat/adv_std"], 0.0)
        self.assertGreater(m95["macro/adv_std"], 0.0)

    def test_macro_logit_cap_bounds_probs_and_worker_parity(self) -> None:
        torch.manual_seed(31)
        cap = 2.5
        uncapped = MacroActor(width=16, layers=1, heads=4)
        capped = MacroActor(width=16, layers=1, heads=4, logit_cap=cap)
        with torch.no_grad():
            uncapped.policy_head.weight.normal_(0, 5.0)
            uncapped.policy_head.bias.normal_(0, 2.0)
            capped.load_state_dict(uncapped.state_dict())

        # Binary campfire (1 heal + 5 smiths -> 2 families)
        inp = _make_campfire_input(n_smith=5, n_other=1)
        batch = pack_macro_inputs([inp], torch.device("cpu"))
        with torch.no_grad():
            p_unc = uncapped.full_action_probs(batch)[0]
            p_cap = capped.full_action_probs(batch)[0]
            fam_cap = torch.tensor([p_cap[0].item(), p_cap[1:].sum().item()])
            # Theoretical binary floor with cap=2.5 is 1 / (1 + exp(5.0)) ~= 0.00669
            self.assertGreaterEqual(float(fam_cap.min()), 1.0 / (1.0 + math.exp(2.0 * cap)) - 1e-6)
            # Greedy family choice is strictly preserved (tanh is monotonic)
            c_unc, _, _ = uncapped.act(batch, greedy=True)
            c_cap, _, _ = capped.act(batch, greedy=True)
            self.assertEqual(c_unc[0] in inp.smith_indices, c_cap[0] in inp.smith_indices)
            # Uncapped extreme weights would crush one family below 1e-4, whereas cap keeps it alive
            self.assertGreater(float(fam_cap.min()), 0.005)
            self.assertLess(float(min(p_unc[0].item(), p_unc[1:].sum().item())), float(fam_cap.min()))

        # Rust collector with macro_logit_cap matches main MacroActor log-probs to < 1e-4
        ca = CombatActor(width=16, layers=1, heads=4)
        cc = CombatCritic(width=16, layers=1, heads=4)
        mc = MacroCritic(width=16, layers=1, heads=4)
        with RustRolloutCollector(num_threads=1) as pool:
            b = pool.collect(["5001", "5002"], [51, 52], ca, capped, device=torch.device("cpu"), objective="act1", greedy=False)
        opts = [torch.optim.Adam(net.parameters(), lr=1e-3) for net in (ca, cc, capped, mc)]
        metrics = ppo_update(
            b, ca, cc, capped, mc, *opts,
            PPOConfig(epochs=1, critic_epochs=1, minibatch_size=32, gae_lambda=0.99),
            np.random.default_rng(7), torch.device("cpu"),
        )
        self.assertLess(metrics["macro/epoch0_max_lp_err"], 1e-4)

    def test_hl_gauss_targets_init_and_ppo_step(self) -> None:
        edges = hl_gauss_edges(-2.0, 46.0, 51)
        centers = 0.5 * (edges[:-1] + edges[1:])
        sigma = 0.75 * float((46.0 - (-2.0)) / 51)
        ys = torch.tensor([0.0, 0.5, 3.2, 9.0, 43.0], dtype=torch.float32)
        probs = hl_gauss_target_probs(ys, edges, sigma)
        np.testing.assert_allclose(probs.sum(dim=-1).numpy(), np.ones(len(ys)), atol=1e-6)
        means = (probs * centers.unsqueeze(0)).sum(dim=-1)
        # Left/right padding preserves unbiased expectation even at G=0.0 and G=43.0
        np.testing.assert_allclose(means.numpy(), ys.numpy(), atol=0.05)

        torch.manual_seed(61)
        dev = torch.device("cpu")
        ca = CombatActor(width=32, layers=1, heads=4).to(dev)
        cc = CombatCritic(width=32, layers=1, heads=4, v_min=-2.0, v_max=46.0, num_bins=51).to(dev)
        ma = MacroActor(width=32, layers=1, heads=4).to(dev)
        mc = MacroCritic(width=32, layers=1, heads=4, v_min=-2.0, v_max=46.0, num_bins=51).to(dev)

        # Gentle prior init: no absurdly negative tail logits and sensible initial E[V] near [0.3, 1.5]
        for crit in (cc, mc):
            bias = crit.value_head.bias.detach()
            self.assertGreater(float(bias.min().item()), -10.0)
            init_p = torch.softmax(bias, dim=-1)
            init_v = float((init_p * centers).sum().item())
            self.assertGreater(init_v, 0.3)
            self.assertLess(init_v, 1.5)

        b = collect_episodes(["6001", "6002", "6003", "6004"], [61, 62, 63, 64], ca, ma, device=dev, objective="heart", greedy=False)
        cc_before = [p.detach().clone() for p in cc.parameters()]
        mc_before = [p.detach().clone() for p in mc.parameters()]
        opts = [torch.optim.Adam(net.parameters(), lr=1e-3) for net in (ca, cc, ma, mc)]
        metrics = ppo_update(
            b, ca, cc, ma, mc, *opts,
            PPOConfig(epochs=2, critic_epochs=1, minibatch_size=64, gae_lambda=0.99),
            np.random.default_rng(17), dev,
        )
        self.assertLess(metrics["combat/epoch0_max_lp_err"], 1e-4)
        self.assertLess(metrics["macro/epoch0_max_lp_err"], 1e-4)
        self.assertTrue(any(not torch.equal(p, q) for p, q in zip(cc.parameters(), cc_before, strict=True)))
        self.assertTrue(any(not torch.equal(p, q) for p, q in zip(mc.parameters(), mc_before, strict=True)))
        for k, v in metrics.items():
            if not math.isnan(v):
                self.assertTrue(math.isfinite(v), f"Non-finite HL-Gauss metric {k}={v}")

    def test_combat_batch_collate_shuffle_equivalence(self) -> None:
        """Collating real simulator CombatBatch rows in reversed order matches direct forward."""
        states = []
        for s in ("101", "102", "103"):
            st = State.new(s, ascension=0, final_act=False)
            dec = st.decision()
            # Advance to first combat
            while dec.observation.kind != "combat":
                dec = st.step(dec.actions[0])
            states.append(st)

        raw_batch = NumericBatch(State.numeric_decisions(states))
        decs = [st.decision() for st in states]
        ctxs = np.stack([np.full(RUN_CONTEXT_DIM, 0.1 * (i + 1), dtype=np.float32) for i in range(len(states))])
        host_batch, _ = build_combat_batch(
            raw_batch,
            ctxs,
            [d.revision for d in decs],
            [len(d.actions) for d in decs],
        )
        refs = [CombatRowRef(host_batch, i) for i in range(len(states))]

        torch.manual_seed(123)
        actor = CombatActor(width=32, layers=1, heads=4)
        critic = CombatCritic(width=32, layers=1, heads=4)
        with torch.no_grad():
            actor.policy_query.weight.normal_(0, 0.2)
            critic.value_head.weight.normal_(0, 0.2)
        actor.eval()
        critic.eval()

        dev = torch.device("cpu")
        t_fwd = collate_combat_refs_host(refs).to_device(dev)
        t_rev = collate_combat_refs_host(list(reversed(refs))).to_device(dev)
        with torch.no_grad():
            l_fwd, v_fwd = actor.logits(t_fwd)
            l_rev, v_rev = actor.logits(t_rev)
            val_fwd = critic(t_fwd)
            val_rev = critic(t_rev)

        for i in range(len(refs)):
            j = len(refs) - 1 - i
            n = int(v_fwd[i].sum().item())
            self.assertEqual(n, int(v_rev[j].sum().item()))
            self.assertTrue(torch.allclose(l_fwd[i, :n], l_rev[j, :n], atol=1e-5))
            self.assertAlmostEqual(float(val_fwd[i]), float(val_rev[j]), places=5)

    def test_stasis_merge_pads_to_max_enemy_width(self) -> None:
        """Merging a Stasis chunk (width 3) with a wider non-Stasis chunk (width 7) aligns Stasis to enemy width."""
        from dataclasses import replace
        from combat_encoder import N_SELECTION_KINDS

        st = State.new("101", ascension=0, final_act=False)
        dec = st.decision()
        while dec.observation.kind != "combat":
            dec = st.step(dec.actions[0])
        base, _ = build_combat_batch(
            NumericBatch(State.numeric_decisions([st])),
            np.zeros((1, RUN_CONTEXT_DIM), dtype=np.float32),
            [dec.revision],
            [len(dec.actions)],
        )

        def _with_enemy_width(b, width: int, *, with_stasis: bool):
            e_ids = np.zeros((1, width), dtype=np.int64)
            e_state = np.zeros((1, width, b.e_state.shape[2]), dtype=np.float32)
            e_valid = np.ones((1, width), dtype=np.bool_)
            w0 = min(width, b.e_ids.shape[1])
            e_ids[:, :w0] = b.e_ids[:, :w0]
            e_state[:, :w0] = b.e_state[:, :w0]
            st_w = width if with_stasis else 0
            st_ids = np.zeros((1, st_w), dtype=np.int64)
            st_state = np.zeros((1, st_w, b.stasis_state.shape[2]), dtype=np.float32)
            st_valid = np.zeros((1, st_w), dtype=np.bool_)
            if with_stasis:
                st_ids[0, 1] = 1
                st_state[0, 1, 0] = 1.0
                st_valid[0, 1] = True
            lens = dict(b.lens)
            lens["e"] = np.array([width], dtype=np.int64)
            lens["total"] = lens["total"] - b.lens["e"] + lens["e"]
            return replace(
                b,
                e_ids=e_ids,
                e_state=e_state,
                e_valid=e_valid,
                stasis_ids=st_ids,
                stasis_state=st_state,
                stasis_valid=st_valid,
                lens=lens,
                has_stasis=with_stasis,
            )

        chunk_stasis = _with_enemy_width(base, 3, with_stasis=True)
        chunk_wide = _with_enemy_width(base, 7, with_stasis=False)

        torch.manual_seed(55)
        actor = CombatActor(width=32, layers=1, heads=4).eval()
        critic = CombatCritic(width=32, layers=1, heads=4).eval()
        with torch.no_grad():
            actor.policy_query.weight.normal_(0, 0.2)
            critic.value_head.weight.normal_(0, 0.2)
            dev = torch.device("cpu")
            solo_s_l, solo_s_v = actor.logits(chunk_stasis.to_device(dev))
            solo_w_l, solo_w_v = actor.logits(chunk_wide.to_device(dev))
            solo_s_val = critic(chunk_stasis.to_device(dev))
            solo_w_val = critic(chunk_wide.to_device(dev))

            for merged in (
                collate_combat_refs_host([CombatRowRef(chunk_stasis, 0), CombatRowRef(chunk_wide, 0)]).to_device(dev),
                merge_combat_batches([chunk_stasis, chunk_wide], dev),
            ):
                self.assertTrue(merged.has_stasis)
                self.assertEqual(merged.e_ids.shape[1], 7)
                self.assertEqual(merged.stasis_ids.shape[1], 7)
                self.assertEqual(merged.stasis_state.shape[1], 7)
                self.assertEqual(merged.stasis_valid.shape[1], 7)
                m_l, m_v = actor.logits(merged)
                m_val = critic(merged)
                ns = int(solo_s_v[0].sum().item())
                nw = int(solo_w_v[0].sum().item())
                self.assertTrue(torch.allclose(m_l[0, :ns], solo_s_l[0, :ns], atol=1e-5))
                self.assertTrue(torch.allclose(m_l[1, :nw], solo_w_l[0, :nw], atol=1e-5))
                self.assertAlmostEqual(float(m_val[0]), float(solo_s_val[0]), places=5)
                self.assertAlmostEqual(float(m_val[1]), float(solo_w_val[0]), places=5)

                # Sub-selecting the 3-enemy row trims both e_* and stasis_* cleanly to width 3
                sub = merged.index_select(np.array([0], dtype=np.int64), torch.tensor([0], dtype=torch.long))
                self.assertEqual(sub.e_ids.shape[1], 3)
                self.assertEqual(sub.stasis_ids.shape[1], 3)
                sub_l, _ = actor.logits(sub)
                self.assertTrue(torch.allclose(sub_l[0, :ns], solo_s_l[0, :ns], atol=1e-5))

    def test_pile_folding_forward_and_backward_exact_equivalence(self) -> None:
        """Multiplicity-aware pile folding preserves exact forward outputs and gradients while bounding tokens."""
        from unittest.mock import patch

        import combat_encoder

        states = []
        for s in ("101", "102"):
            st = State.new(s, ascension=0, final_act=False)
            dec = st.decision()
            while dec.observation.kind != "combat":
                dec = st.step(dec.actions[0])
            states.append(st)

        raw = NumericBatch(State.numeric_decisions(states))
        decs = [st.decision() for st in states]
        ctxs = np.zeros((2, RUN_CONTEXT_DIM), dtype=np.float32)

        # Inject 150 identical copies of a card into owner 0's exhaust pile and 1 copy into owner 1's exhaust pile.
        draw_tbl = raw.table("draw", 18)
        sample_row = draw_tbl[draw_tbl[:, 0] == 0][0:1].copy()
        dup_rows = np.repeat(sample_row, 150, axis=0)
        other_row = sample_row.copy()
        other_row[0, 0] = 1
        raw.tables["exhaust"] = np.concatenate([dup_rows, other_row], axis=0)

        revs = [d.revision for d in decs]
        counts = [len(d.actions) for d in decs]
        folded, _ = build_combat_batch(raw, ctxs, revs, counts)
        with patch.object(combat_encoder, "_PILE_FOLD_MIN_LEN", 10_000):
            unfolded, _ = build_combat_batch(raw, ctxs, revs, counts)

        self.assertTrue(folded.has_pile_dups)
        self.assertFalse(unfolded.has_pile_dups)
        self.assertGreater(unfolded.pile_ids.shape[1], 150)
        self.assertLess(folded.pile_ids.shape[1], 32)

        dev = torch.device("cpu")
        tf = folded.to_device(dev)
        tu = unfolded.to_device(dev)

        torch.manual_seed(7)
        actor_f = CombatActor(width=32, layers=2, heads=4)
        actor_u = CombatActor(width=32, layers=2, heads=4)
        actor_u.load_state_dict(actor_f.state_dict())
        actor_f.eval()
        actor_u.eval()

        lf, vf = actor_f.logits(tf)
        lu, vu = actor_u.logits(tu)
        self.assertTrue(torch.equal(vf, vu))
        self.assertLess((lf[vf] - lu[vu]).abs().max().item(), 1e-5)

        weights = torch.linspace(0.5, 1.5, int(vf.sum()))
        (lf[vf] * weights).sum().backward()
        (lu[vu] * weights).sum().backward()
        for (name, pf), (_, pu) in zip(actor_f.named_parameters(), actor_u.named_parameters(), strict=True):
            if pu.grad is None:
                self.assertIsNone(pf.grad, name)
            else:
                assert pf.grad is not None
                self.assertLess((pf.grad - pu.grad).abs().max().item(), 1e-5, name)

        # Merging a folded batch with an unfolded batch preserves exact outputs.
        raw_plain = NumericBatch(State.numeric_decisions(states[:1]))
        plain, _ = build_combat_batch(raw_plain, ctxs[:1], revs[:1], counts[:1])
        self.assertFalse(plain.has_pile_dups)
        merged = merge_combat_batches([folded, plain], dev)
        self.assertTrue(merged.has_pile_dups)
        with torch.no_grad():
            lm, vm = actor_f.logits(merged)
            lp, vp = actor_f.logits(plain.to_device(dev))
        self.assertLess((lm[0, vm[0]] - lu[0, vu[0]]).abs().max().item(), 1e-5)
        self.assertLess((lm[1, vm[1]] - lu[1, vu[1]]).abs().max().item(), 1e-5)
        self.assertLess((lm[2, vm[2]] - lp[0, vp[0]]).abs().max().item(), 1e-5)

        # index_select preserves exact outputs when slicing out a subset of rows.
        sub = tf.index_select(np.array([0], dtype=np.int64), torch.tensor([0], device=dev))
        self.assertTrue(sub.has_pile_dups)
        with torch.no_grad():
            ls, vs = actor_f.logits(sub)
        self.assertLess((ls[0, vs[0]] - lu[0, vu[0]]).abs().max().item(), 1e-5)

    def test_vectorized_macro_matches_reference_forward_and_grads(self) -> None:
        """Vectorized MacroActor matches a per-row scalar reference in forward and gradients."""
        torch.manual_seed(11)
        actor = MacroActor(width=32, layers=1, heads=4)
        with torch.no_grad():
            actor.policy_head.weight.normal_(0, 0.5)
            actor.policy_head.bias.normal_(0, 0.2)
            actor.smith_card_head.weight.normal_(0, 0.5)
            actor.smith_card_head.bias.normal_(0, 0.2)

        def _non_smith_input(n_cand: int) -> MacroInput:
            ids = np.zeros((2 + n_cand, IDS), dtype=np.int64)
            ids[0, 0] = 1
            ids[1, 0] = 2
            for j in range(n_cand):
                ids[2 + j, 0] = 50 + j
            nums = np.zeros((2 + n_cand, MACRO_NUMBERS), dtype=np.float32)
            nums[:, 0] = np.linspace(0.1, 0.9, 2 + n_cand, dtype=np.float32)
            elig = tuple(j != 1 for j in range(n_cand))
            return MacroInput(ids=ids, numbers=nums, count=n_cand, eligibility=elig, smith_indices=())

        inputs = [
            _non_smith_input(4),
            _make_campfire_input(n_smith=6, n_other=2),
            _make_campfire_input(n_smith=4, n_other=0),
        ]
        actions = [2, 5, 1]
        batch = pack_macro_inputs(inputs, torch.device("cpu"))

        actor.zero_grad()
        lp_vec, ent_vec = actor.evaluate(batch, actions)
        (-lp_vec.sum() - 0.03 * ent_vec.sum()).backward()
        vec_grads = {n: p.grad.detach().clone() for n, p in actor.named_parameters() if p.grad is not None}

        # Scalar per-row reference
        actor.zero_grad()
        hidden = actor.backbone(batch)
        ref_lps, ref_ents = [], []
        for i, inp in enumerate(inputs):
            start = inp.ids.shape[0] - inp.count
            h_c = hidden[i, start : start + inp.count]
            smith_set = set(inp.smith_indices)
            other_idx = [j for j, ok in enumerate(inp.eligibility) if ok and j not in smith_set]
            smith_idx = [j for j in inp.smith_indices if inp.eligibility[j]]
            z_other = [actor.policy_head(h_c[j]).squeeze(-1) for j in other_idx]
            if smith_idx:
                h_s = h_c[smith_idx]
                log_p_card = torch.log_softmax(actor.smith_card_head(h_s).squeeze(-1), dim=-1)
                p_card = log_p_card.exp()
                z_smith = actor.policy_head((p_card.unsqueeze(-1) * h_s).sum(dim=0)).squeeze(-1)
                fam_logits = torch.stack(z_other + [z_smith])
            else:
                log_p_card = None
                fam_logits = torch.stack(z_other)
            log_p_fam = torch.log_softmax(fam_logits, dim=-1)
            p_fam = log_p_fam.exp()
            ref_ents.append(-(p_fam * log_p_fam).sum())
            act = actions[i]
            if act in smith_set:
                assert log_p_card is not None
                ref_lps.append(log_p_fam[-1] + log_p_card[smith_idx.index(act)])
            else:
                ref_lps.append(log_p_fam[other_idx.index(act)])
        ref_lp_t, ref_ent_t = torch.stack(ref_lps), torch.stack(ref_ents)
        (-ref_lp_t.sum() - 0.03 * ref_ent_t.sum()).backward()

        self.assertTrue(torch.allclose(lp_vec.detach(), ref_lp_t.detach(), atol=1e-5))
        self.assertTrue(torch.allclose(ent_vec.detach(), ref_ent_t.detach(), atol=1e-5))
        for n, p in actor.named_parameters():
            g_ref = p.grad if p.grad is not None else torch.zeros_like(p)
            g_vec = vec_grads.get(n, torch.zeros_like(p))
            self.assertTrue(torch.allclose(g_vec, g_ref, atol=1e-5), f"Grad mismatch in {n}")

    def test_inverse_cdf_sampler_edge_cases(self) -> None:
        probs = torch.tensor(
            [
                [0.0, 0.25, 0.0, 0.75, 0.0],
                [0.0, 0.0, 1.0, 0.0, 0.0],
                [0.5, 0.5, 0.0, 0.0, 0.0],
            ],
            dtype=torch.float32,
        )
        for u_val, expected in (
            (0.0, [1, 2, 0]),
            (0.249999, [1, 2, 0]),
            (0.250001, [3, 2, 0]),
            (0.500001, [3, 2, 1]),
            (1.0 - 1e-7, [3, 2, 1]),
            (1.0, [3, 2, 1]),
        ):
            idx = _sample_categorical_inverse_cdf(probs, torch.full((3,), u_val))
            self.assertEqual(idx.tolist(), expected, f"Failed for u={u_val}")

    def test_compile_encoder_preserves_state_dict_keys(self) -> None:
        ca = CombatActor(width=16, layers=1, heads=2)
        ma = MacroActor(width=16, layers=1, heads=2)
        ca_keys = list(ca.state_dict().keys())
        ma_keys = list(ma.state_dict().keys())
        ca.backbone.compile_encoder()
        ma.backbone.compile_encoder()
        self.assertEqual(list(ca.state_dict().keys()), ca_keys)
        self.assertEqual(list(ma.state_dict().keys()), ma_keys)

    def test_worker_pool_determinism_and_ppo_step(self) -> None:
        torch.manual_seed(23)
        device = torch.device("cpu")
        ca = CombatActor(width=32, layers=1, heads=4).to(device)
        cc = CombatCritic(width=32, layers=1, heads=4).to(device)
        ma = MacroActor(width=32, layers=1, heads=4).to(device)
        mc = MacroCritic(width=32, layers=1, heads=4).to(device)
        seeds = ["3001", "3002", "3003", "3004"]
        rng_seeds = [31, 32, 33, 34]

        seq_batch = collect_episodes(seeds, rng_seeds, ca, ma, device=device, objective="act1", greedy=False)
        with RustRolloutCollector(num_threads=2) as pool:
            batch = pool.collect(seeds, rng_seeds, ca, ma, device=device, objective="act1", greedy=False, record_steps=True)
        self.assertEqual([e.status for e in batch.episodes], [e.status for e in seq_batch.episodes])
        self.assertEqual([e.furthest_act1_floor for e in batch.episodes], [e.furthest_act1_floor for e in seq_batch.episodes])
        self.assertEqual([e.accepted_actions for e in batch.episodes], [e.accepted_actions for e in seq_batch.episodes])
        self.assertEqual([e.total_reward for e in batch.episodes], [e.total_reward for e in seq_batch.episodes])

        opts = [torch.optim.Adam(net.parameters(), lr=1e-3) for net in (ca, cc, ma, mc)]
        metrics = ppo_update(
            batch,
            ca,
            cc,
            ma,
            mc,
            *opts,
            PPOConfig(epochs=2, minibatch_size=64),
            np.random.default_rng(5),
            device,
        )
        self.assertLess(metrics["combat/epoch0_max_lp_err"], 1e-4)
        self.assertLess(metrics["macro/epoch0_max_lp_err"], 1e-4)

    def test_four_independent_networks_and_end_to_end_ppo_step(self) -> None:
        torch.manual_seed(99)
        device = torch.device("cpu")
        ca = CombatActor(width=32, layers=1, heads=4).to(device)
        cc = CombatCritic(width=32, layers=1, heads=4).to(device)
        ma = MacroActor(width=32, layers=1, heads=4).to(device)
        mc = MacroCritic(width=32, layers=1, heads=4).to(device)

        # Zero shared parameter pointers across all four networks
        ptrs = [set(id(p) for p in net.parameters()) for net in (ca, cc, ma, mc)]
        for i in range(4):
            for j in range(i + 1, 4):
                self.assertTrue(ptrs[i].isdisjoint(ptrs[j]))

        # Collect 4 real natural A0 Act-1 runs and verify deterministic replay + epoch-0 ratio invariant
        b1 = collect_episodes(
            ["1001", "1002", "1003", "1004"],
            [11, 12, 13, 14],
            ca,
            ma,
            device=device,
            objective="act1",
            greedy=False,
        )
        b2 = collect_episodes(
            ["1001", "1002", "1003", "1004"],
            [11, 12, 13, 14],
            ca,
            ma,
            device=device,
            objective="act1",
            greedy=False,
        )
        eps1, eps2 = b1.episodes, b2.episodes
        self.assertEqual([e.status for e in eps1], [e.status for e in eps2])
        self.assertEqual([e.furthest_act1_floor for e in eps1], [e.furthest_act1_floor for e in eps2])
        self.assertEqual([e.accepted_actions for e in eps1], [e.accepted_actions for e in eps2])
        self.assertTrue(all(e.total_reward is not None for e in eps1))

        # No revision field on PolicyAction
        self.assertFalse(hasattr(PolicyAction, "revision"))

        before = [tuple(p.detach().clone() for p in net.parameters()) for net in (ca, cc, ma, mc)]
        opts = [torch.optim.Adam(net.parameters(), lr=1e-3) for net in (ca, cc, ma, mc)]
        metrics = ppo_update(
            b1,
            ca,
            cc,
            ma,
            mc,
            *opts,
            PPOConfig(epochs=2, minibatch_size=64),
            np.random.default_rng(7),
            device,
        )
        self.assertLess(metrics["combat/epoch0_max_lp_err"], 1e-4)
        self.assertLess(metrics["macro/epoch0_max_lp_err"], 1e-4)
        self.assertIn("combat/critic_r2_post", metrics)
        self.assertIn("macro/critic_r2_post", metrics)
        for k, v in metrics.items():
            if not math.isnan(v):
                self.assertTrue(math.isfinite(v), f"Non-finite metric {k}={v}")

        # Verify all 4 networks actually updated weights
        for net, prev in zip((ca, cc, ma, mc), before, strict=True):
            changed = any(not torch.equal(p, q) for p, q in zip(net.parameters(), prev, strict=True))
            self.assertTrue(changed)

    def test_full_potion_belt_sozu_and_boss_skip_eligibility(self) -> None:
        from types import SimpleNamespace
        from sts_sim import PotionKey, RelicKey
        from sts_sim.observations.common import PotionSlot, Relic
        from sts_sim.observations.screens import RewardScreen
        from macro_encoder import macro_eligibility

        def make_action(kind: str) -> PolicyAction:
            return PolicyAction(kind, None, None, None, None, None, None, None, None)

        # 1. Full potion belt WITHOUT Sozu -> take_potion_reward masked; discard/proceed allowed
        p0, p1 = list(PotionKey)[:2]
        full_slots = tuple(PotionSlot(slot=i, content_key=p0) for i in range(3))
        screen = RewardScreen(
            cards=(),
            queued_card_rewards=(),
            gold_offer=0,
            stolen_gold_offer=0,
            potion_offer=p1,
            potion_offers=(p1,),
            relic_offer=None,
            relic_offers=(),
            sapphire_key_relic_slot=None,
            emerald_key_offer=False,
            boss_relic_choices=(),
            card_reward_flow="none",
        )
        actions = (make_action("take_potion_reward"), make_action("discard_potion_slot"), make_action("proceed"))
        obs_no_sozu = SimpleNamespace(
            kind="reward",
            screen=screen,
            context=SimpleNamespace(potion_slots=full_slots, relics=()),
        )
        self.assertEqual(macro_eligibility(obs_no_sozu, actions), (False, True, True))

        # 2. Full potion belt WITH Sozu -> take_potion_reward consumes the offer and stays eligible
        obs_sozu = SimpleNamespace(
            kind="reward",
            screen=screen,
            context=SimpleNamespace(
                potion_slots=full_slots,
                relics=(Relic(slot=0, content_key=RelicKey.SOZU, state=()),),
            ),
        )
        self.assertEqual(macro_eligibility(obs_sozu, actions), (True, True, True))

        # 3. Boss relic screen with proceed -> skip_reward masked; proceed + boss relic choices eligible
        boss_screen = RewardScreen(
            cards=(),
            queued_card_rewards=(),
            gold_offer=0,
            stolen_gold_offer=0,
            potion_offer=None,
            potion_offers=(),
            relic_offer=None,
            relic_offers=(),
            sapphire_key_relic_slot=None,
            emerald_key_offer=False,
            boss_relic_choices=(RelicKey.RUNIC_PYRAMID, RelicKey.SOZU, RelicKey.ECTOPLASM),
            card_reward_flow="none",
        )
        boss_actions = (
            make_action("skip_reward"),
            make_action("proceed"),
            PolicyAction("choose_boss_relic_reward", None, None, None, None, None, None, 0, None),
        )
        obs_boss = SimpleNamespace(
            kind="reward",
            screen=boss_screen,
            context=SimpleNamespace(potion_slots=(), relics=()),
        )
        self.assertEqual(macro_eligibility(obs_boss, boss_actions), (False, True, True))

    def test_heart_objective_collection_rewards_and_ppo_step(self) -> None:
        from collector import (
            HEART_ACT4_ENTRY_BONUS,
            HEART_ACT_CLEAR_BONUS,
            HEART_PROGRESS_FLOOR,
            HEART_PROGRESS_SCALE,
            collect_episodes,
        )
        from train import summarize_episodes

        torch.manual_seed(17)
        device = torch.device("cpu")
        ca = CombatActor(width=32, layers=1, heads=4).to(device)
        cc = CombatCritic(width=32, layers=1, heads=4).to(device)
        ma = MacroActor(width=32, layers=1, heads=4).to(device)
        mc = MacroCritic(width=32, layers=1, heads=4).to(device)

        batch = collect_episodes(
            ["2001", "2002", "2003", "2004"],
            [21, 22, 23, 24],
            ca,
            ma,
            device=device,
            objective="heart",
            greedy=False,
        )
        eps = batch.episodes
        self.assertEqual(len(eps), 4)
        for ep in eps:
            self.assertIn(ep.status, ("death", "act3_clear", "heart_clear"))
            self.assertIsNotNone(ep.total_reward)
            assert ep.total_reward is not None
            # Exact telescoping reward check (zero explicit key bonus!)
            expected = (
                HEART_PROGRESS_SCALE * min(ep.progress.furthest_floor, HEART_PROGRESS_FLOOR) / HEART_PROGRESS_FLOOR
                + HEART_ACT_CLEAR_BONUS * ep.progress.acts_cleared
                + (HEART_ACT4_ENTRY_BONUS if ep.progress.furthest_act >= 4 else 0.0)
            )
            self.assertAlmostEqual(ep.total_reward, expected, places=5)

        opts = [torch.optim.Adam(net.parameters(), lr=1e-3) for net in (ca, cc, ma, mc)]
        # critic_epochs=0 leaves critic weights untouched while still updating actors
        ca_init = {k: v.detach().clone() for k, v in ca.state_dict().items()}
        ma_init = {k: v.detach().clone() for k, v in ma.state_dict().items()}
        cc_before = [p.detach().clone() for p in cc.parameters()]
        mc_before = [p.detach().clone() for p in mc.parameters()]
        ppo_update(
            batch,
            ca,
            cc,
            ma,
            mc,
            *opts,
            PPOConfig(epochs=1, critic_epochs=0, minibatch_size=64),
            np.random.default_rng(23),
            device,
        )
        for p, q in zip(cc.parameters(), cc_before, strict=True):
            self.assertTrue(torch.equal(p, q))
        for p, q in zip(mc.parameters(), mc_before, strict=True):
            self.assertTrue(torch.equal(p, q))

        # Restore actors to match batch old_log_probs and verify critic_epochs=1 updates all 4 networks
        ca.load_state_dict(ca_init)
        ma.load_state_dict(ma_init)
        metrics = ppo_update(
            batch,
            ca,
            cc,
            ma,
            mc,
            *opts,
            PPOConfig(epochs=2, critic_epochs=1, minibatch_size=64, entropy_coef=0.01, macro_entropy_coef=0.03),
            np.random.default_rng(19),
            device,
        )
        self.assertLess(metrics["combat/epoch0_max_lp_err"], 1e-4)
        self.assertTrue(any(not torch.equal(p, q) for p, q in zip(cc.parameters(), cc_before, strict=True)))
        self.assertTrue(any(not torch.equal(p, q) for p, q in zip(mc.parameters(), mc_before, strict=True)))

        # Verify target_kl early-stopping stops actor epochs early and shared macro backbone updates cleanly
        ma_sh = MacroActor(width=32, layers=1, heads=4).to(device)
        mc_sh = MacroCritic(width=32, layers=1, heads=4, backbone=ma_sh.backbone).to(device)
        self.assertIs(ma_sh.backbone, mc_sh.backbone)
        ca_sh = CombatActor(width=32, layers=1, heads=4).to(device)
        cc_sh = CombatCritic(width=32, layers=1, heads=4).to(device)
        sh_batch = collect_episodes(["2001", "2002"], [31, 32], ca_sh, ma_sh, device=device, objective="act1", greedy=False)
        ca_opt = torch.optim.Adam(ca_sh.parameters(), lr=1e-2)
        cc_opt = torch.optim.Adam(cc_sh.parameters(), lr=1e-3)
        m_opt = torch.optim.Adam(
            [{"params": list(ma_sh.parameters()), "lr": 1e-3}, {"params": list(mc_sh.value_head.parameters()), "lr": 1e-3}]
        )
        vh_before = [p.detach().clone() for p in mc_sh.value_head.parameters()]
        sh_metrics = ppo_update(
            sh_batch,
            ca_sh,
            cc_sh,
            ma_sh,
            mc_sh,
            ca_opt,
            cc_opt,
            m_opt,
            None,
            PPOConfig(epochs=4, critic_epochs=1, minibatch_size=8, target_kl=1e-9, vf_coef=0.5),
            np.random.default_rng(29),
            device,
        )
        self.assertLess(sh_metrics["combat/actor_epochs_run"], 4.0)
        self.assertLess(sh_metrics["macro/epoch0_max_lp_err"], 1e-4)
        self.assertTrue(any(not torch.equal(p, q) for p, q in zip(mc_sh.value_head.parameters(), vh_before, strict=True)))

        # Verify RustRolloutCollector quarantines cutoff batches cleanly and recovers on the next batch
        with RustRolloutCollector(num_threads=2) as pool:
            cut_batch = pool.collect(
                ["1001", "1002"], [1, 2], ca_sh, ma_sh, device=device, objective="act1", greedy=True, max_actions=2, record_steps=True
            )
            self.assertTrue(any(ep.status == "cutoff" and ep.total_reward is None for ep in cut_batch.episodes))
            self.assertEqual(len(cut_batch.combat_chunks), 0)
            self.assertEqual(len(cut_batch.macro_chunks), 0)
            recovered = pool.collect(
                ["1001", "1002"], [1, 2], ca_sh, ma_sh, device=device, objective="act1", greedy=True, record_steps=False
            )
            self.assertEqual(len(recovered.episodes), 2)
            self.assertTrue(all(ep.status != "error" for ep in recovered.episodes))
        self.assertLess(metrics["macro/epoch0_max_lp_err"], 1e-4)
        stats = summarize_episodes(eps, 1.0)
        for key in ("heart_win_rate", "act4_entry_rate", "act3_clear_rate", "all_keys_rate", "mean_floor"):
            self.assertIn(key, stats)

    def test_tracking_issue_group_metadata_and_fail_open(self) -> None:
        import json
        import tempfile
        from unittest.mock import patch

        from tracking import WandbTracker, collect_run_metadata, derive_wandb_group
        import train as train_mod

        self.assertEqual(derive_wandb_group(207, None), "issue-207")
        self.assertEqual(derive_wandb_group(207, "custom-group"), "custom-group")
        self.assertIsNone(derive_wandb_group(None, None))

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            seeds_path = tmp_path / "seeds.json"
            seeds_path.write_text(json.dumps(["1001", "1002"]))
            out_dir = tmp_path / "run-meta"
            out_dir.mkdir()

            meta = collect_run_metadata(
                cli_config={"seed": 42, "objective": "act1"},
                out_dir=out_dir,
                validation_seeds_path=seeds_path,
                validation_seeds=["1001", "1002"],
                device=torch.device("cpu"),
                issue=207,
                wandb_project="sts-rl",
                wandb_group="issue-207",
            )
            self.assertIsNotNone(meta["git_sha"])
            self.assertIsInstance(meta["git_dirty"], bool)
            self.assertEqual(meta["issue"], 207)
            self.assertTrue(meta["issue_url"].endswith("/issues/207"))
            self.assertEqual(meta["wandb_group"], "issue-207")
            self.assertEqual(meta["seeds"]["validation_seeds_count"], 2)
            self.assertEqual(len(meta["seeds"]["validation_seeds_sha256"]), 64)
            self.assertEqual(meta["hardware"]["device"], "cpu")
            self.assertEqual(meta["checkpoints"]["dir"], str(out_dir.resolve()))

            # 1. Fail-open when wandb.init raises
            class BrokenInitWandb:
                def init(self, **_kwargs: object) -> object:
                    raise RuntimeError("server unreachable")

            t_broken_init = WandbTracker(
                mode="online",
                project="sts-rl",
                name="broken-init",
                group="issue-207",
                tags=[],
                config=meta,
                out_dir=out_dir,
                wandb_module=BrokenInitWandb(),
            )
            self.assertFalse(t_broken_init.active)
            t_broken_init.log({"iteration": 0, "elapsed_s": 1.0, "val/act1_clear_rate": 0.5}, step=0)
            t_broken_init.update_summary({"wall_seconds": 1.0})
            t_broken_init.finish()

            # 2. Fail-open when run.log, summary, and finish raise
            class BrokenRun:
                url = "http://localhost:8080/sorry/sts-rl/runs/abc123"

                @property
                def summary(self) -> dict:
                    raise RuntimeError("summary down")

                def log(self, *_args: object, **_kwargs: object) -> None:
                    raise RuntimeError("log down")

                def finish(self) -> None:
                    raise RuntimeError("finish down")

            class BrokenOpsWandb:
                def init(self, **_kwargs: object) -> object:
                    return BrokenRun()

            t_broken_ops = WandbTracker(
                mode="online",
                project="sts-rl",
                name="broken-ops",
                group="issue-207",
                tags=[],
                config=meta,
                out_dir=out_dir,
                wandb_module=BrokenOpsWandb(),
            )
            self.assertTrue(t_broken_ops.active)
            self.assertEqual(t_broken_ops.group_url, "http://localhost:8080/sorry/sts-rl/groups/issue-207")
            t_broken_ops.log({"iteration": 1, "elapsed_s": 2.0, "val/act1_clear_rate": float("nan")}, step=1)
            t_broken_ops.update_summary({"wall_seconds": 2.0})
            t_broken_ops.finish()
            self.assertFalse(t_broken_ops.active)

            # 3. End-to-end train.main() with failing W&B preserves local outputs & checkpoints
            with patch.object(train_mod, "WandbTracker", side_effect=lambda **kw: WandbTracker(**kw, wandb_module=BrokenInitWandb())):
                train_mod.main(
                    [
                        "--run-id",
                        "e2e-failopen",
                        "--validation-seeds",
                        str(seeds_path),
                        "--output-root",
                        str(tmp_path),
                        "--device",
                        "cpu",
                        "--issue",
                        "207",
                        "--updates",
                        "0",
                        "--width",
                        "16",
                        "--layers",
                        "1",
                        "--wandb-mode",
                        "online",
                    ]
                )
            run_dir = tmp_path / "e2e-failopen"
            cfg = json.loads((run_dir / "config.json").read_text())
            self.assertEqual(cfg["wandb_group"], "issue-207")
            self.assertEqual(cfg["issue"], 207)
            self.assertAlmostEqual(cfg["gae_lambda"], 0.99, places=6)
            self.assertAlmostEqual(cfg["effective_lr_actor"], 4e-4, places=9)
            self.assertAlmostEqual(cfg["lr_critic"], 1e-3, places=9)
            self.assertAlmostEqual(train_mod.default_actor_lr(64), 1e-4, places=9)
            self.assertAlmostEqual(train_mod.default_actor_lr(128), 5e-5, places=9)
            self.assertTrue(cfg["hl_gauss"])
            self.assertEqual(cfg["hl_gauss_bins"], 51)
            self.assertAlmostEqual(cfg["hl_gauss_sigma_ratio"], 0.75, places=6)
            self.assertIsNone(cfg["macro_logit_cap"])
            self.assertTrue((run_dir / "metrics.jsonl").exists())
            self.assertTrue((run_dir / "best.pt").exists())
            self.assertTrue((run_dir / "latest.pt").exists())

            # 4. Real wandb SDK offline smoke test
            offline_dir = tmp_path / "offline-smoke"
            offline_dir.mkdir()
            t_off = WandbTracker(
                mode="offline",
                project="sts-rl",
                name="offline-smoke",
                group="issue-207",
                tags=["test"],
                config=meta,
                out_dir=offline_dir,
            )
            self.assertTrue(t_off.active)
            t_off.log({"iteration": 0, "elapsed_s": 0.5, "val/act1_clear_rate": 0.25, "val/nan_v": float("nan")}, step=0)
            t_off.update_summary({"wall_seconds": 0.5, "checkpoint_dir": str(offline_dir)})
            t_off.finish()
            self.assertFalse(t_off.active)

    def test_combat_dup_pile_log_count_bias_matches_expanded_reference(self) -> None:
        """Floating per-key src_key_padding_mask matches expanded [B*H, L, L] bias in forward and backward."""
        from dataclasses import replace
        from combat_encoder import N_SELECTION_KINDS

        states = []
        for s in ("101", "102", "103"):
            st = State.new(s, ascension=0, final_act=False)
            dec = st.decision()
            while dec.observation.kind != "combat":
                dec = st.step(dec.actions[0])
            states.append(st)
        decs = [st.decision() for st in states]
        base, _ = build_combat_batch(
            NumericBatch(State.numeric_decisions(states)),
            np.zeros((len(states), RUN_CONTEXT_DIM), dtype=np.float32),
            [d.revision for d in decs],
            [len(d.actions) for d in decs],
        )
        self.assertGreater(base.pile_ids.shape[1], 0)
        lc = np.zeros_like(base.pile_log_count)
        lc[:, : min(3, lc.shape[1])] = np.log(np.arange(2, 2 + min(3, lc.shape[1]), dtype=np.float32))
        # Also put a non-zero value on an invalid slot to ensure pile_valid masking works.
        lc = np.where(base.pile_valid, lc, 99.0).astype(np.float32)
        dup_host = replace(base, has_pile_dups=True, pile_log_count=lc)
        nodup_host = replace(base, has_pile_dups=False, pile_log_count=np.zeros_like(lc))

        dev = torch.device("cpu")
        tb_dup = dup_host.to_device(dev)
        tb_nodup = nodup_host.to_device(dev)

        def _expanded_ref_forward(bb, batch):
            bsize = batch.bsize
            gw = bb.group_embed.weight
            parts = [
                bb.summary_embed.weight.view(1, 1, bb.width).expand(bsize, 1, bb.width),
                (bb.player_proj(batch.p_vec) + gw[0]).unsqueeze(1),
                (bb.sel_ctx_proj(torch.nn.functional.one_hot(batch.sel_kind, num_classes=N_SELECTION_KINDS).to(gw.dtype)) + gw[8]).unsqueeze(1),
            ]
            vparts = [torch.ones((bsize, 3), dtype=torch.bool, device=dev)]
            wparts = [gw.new_zeros((bsize, 3))]
            if batch.hand_ids.shape[1] > 0:
                hf = torch.cat((bb.card_embed(batch.hand_ids), batch.hand_state), dim=-1)
                parts.append(bb.card_proj(hf) + gw[1])
                vparts.append(batch.hand_valid)
                wparts.append(gw.new_zeros((bsize, batch.hand_ids.shape[1])))
            pf = torch.cat((bb.card_embed(batch.pile_ids), batch.pile_state), dim=-1)
            parts.append(bb.card_proj(pf) + bb.group_embed(batch.pile_group))
            vparts.append(batch.pile_valid)
            wparts.append(batch.pile_log_count.to(gw.dtype) * batch.pile_valid.to(gw.dtype))
            if batch.e_ids.shape[1] > 0:
                st_slot = gw.new_zeros((bsize, batch.e_ids.shape[1], pf.shape[-1]))
                ef = torch.cat((bb.enemy_embed(batch.e_ids), batch.e_state, st_slot), dim=-1)
                parts.append(bb.enemy_proj(ef) + gw[5])
                vparts.append(batch.e_valid)
                wparts.append(gw.new_zeros((bsize, batch.e_ids.shape[1])))
            if batch.r_ids.shape[1] > 0:
                parts.append(bb.relic_proj(torch.cat((bb.relic_embed(batch.r_ids), batch.r_vals), dim=-1)) + gw[6])
                vparts.append(batch.r_valid)
                wparts.append(gw.new_zeros((bsize, batch.r_ids.shape[1])))
            if batch.po_ids.shape[1] > 0:
                parts.append(bb.potion_proj(bb.potion_embed(batch.po_ids)) + gw[7])
                vparts.append(batch.po_valid)
                wparts.append(gw.new_zeros((bsize, batch.po_ids.shape[1])))
            if batch.sel_ids.shape[1] > 0:
                sf = torch.cat((bb.card_embed(batch.sel_ids), batch.sel_state), dim=-1)
                parts.append(bb.card_proj(sf) + bb.sel_flag_proj(batch.sel_flags) + gw[9])
                vparts.append(batch.sel_valid)
                wparts.append(gw.new_zeros((bsize, batch.sel_ids.shape[1])))
            tokens = torch.cat(parts, dim=1)
            valid_all = torch.cat(vparts, dim=1)
            log_w_all = torch.cat(wparts, dim=1)
            compact_l = int(batch.total_lens.max())
            if compact_l < tokens.shape[1]:
                dst = (valid_all.long().cumsum(dim=1) - 1).clamp(min=0)
                vf = valid_all.to(tokens.dtype)
                tokens = tokens.new_zeros((bsize, compact_l, bb.width)).scatter_add(
                    1, dst.unsqueeze(-1).expand(-1, -1, bb.width), tokens * vf.unsqueeze(-1)
                )
                log_w = log_w_all.new_zeros((bsize, compact_l)).scatter_add(1, dst, log_w_all * vf)
                padding = torch.arange(compact_l, device=dev).unsqueeze(0) >= valid_all.sum(dim=1, keepdim=True)
            else:
                log_w = log_w_all
                padding = ~valid_all
            key_bias = torch.where(padding, torch.full_like(log_w, float("-inf")), log_w)
            nhead = bb.encoder.layers[0].self_attn.num_heads
            attn_bias = key_bias.unsqueeze(1).expand(bsize, compact_l, compact_l).repeat_interleave(nhead, dim=0)
            x = tokens
            for layer in bb.encoder.layers:
                h = layer.norm1(x)
                ao, _ = layer.self_attn(h, h, h, attn_mask=attn_bias, need_weights=False)
                x = x + ao
                x = x + layer.linear2(layer.activation(layer.linear1(layer.norm2(x))))
            return bb.norm(x)[:, 0]

        torch.manual_seed(7)
        actor = CombatActor(width=32, layers=2, heads=4).to(dev)
        critic = CombatCritic(width=32, layers=2, heads=4).to(dev)
        with torch.no_grad():
            actor.policy_query.weight.normal_(0, 0.2)
            critic.value_head.weight.normal_(0, 0.2)

        # Ensure log-count bias is genuinely active (shifts summary embedding vs nodup)
        s_dup, _ = actor.backbone(tb_dup)
        s_nodup, _ = actor.backbone(tb_nodup)
        self.assertGreater(float((s_dup - s_nodup).abs().max().item()), 1e-3)

        # Exact forward + backward gradient parity vs expanded [B*H, L, L] reference
        actor.zero_grad()
        s_dup.sum().backward()
        cand_grads = {n: p.grad.detach().clone() for n, p in actor.named_parameters() if p.grad is not None}

        actor.zero_grad()
        s_ref = _expanded_ref_forward(actor.backbone, tb_dup)
        s_ref.sum().backward()
        self.assertTrue(torch.allclose(s_dup.detach(), s_ref.detach(), atol=1e-5))
        self.assertFalse(bool(torch.isnan(s_dup).any().item()))
        for n, p in actor.named_parameters():
            if p.grad is not None:
                self.assertTrue(torch.allclose(cand_grads[n], p.grad, atol=1e-5), f"Grad mismatch in {n}")

        # Exact parity under eval() + no_grad() AND eval() + inference_mode()
        # (Guards against PyTorch BetterTransformer fastpath corrupting float src_key_padding_mask.)
        actor.eval()
        with torch.no_grad():
            s_ng, _ = actor.backbone(tb_dup)
            l_ng, v_ng = actor.logits(tb_dup, check_finite=True)
            self.assertFalse(bool(torch.isnan(s_ng).any().item()))
            self.assertTrue(torch.allclose(s_ng, s_ref.detach(), atol=1e-5))
        with torch.inference_mode():
            s_inf, _ = actor.backbone(tb_dup)
            l_inf, v_inf = actor.logits(tb_dup, check_finite=True)
            self.assertFalse(bool(torch.isnan(s_inf).any().item()))
            self.assertTrue(torch.allclose(s_inf, s_ref.detach(), atol=1e-5))
            self.assertTrue(torch.allclose(l_inf[v_inf], l_ng[v_ng], atol=1e-5))

        # compile_encoder() preserves state_dict keys unchanged
        pre_keys = list(actor.state_dict().keys())
        actor.backbone.compile_encoder()
        self.assertEqual(list(actor.state_dict().keys()), pre_keys)

        # Critic forward + backward parity vs expanded [B*H, L, L] reference
        critic.zero_grad()
        v_dup = critic(tb_dup)
        v_dup.sum().backward()
        c_grads = {n: p.grad.detach().clone() for n, p in critic.named_parameters() if p.grad is not None}
        critic.zero_grad()
        centers = critic.get_buffer("_bin_centers")
        v_ref = (torch.softmax(critic.value_head(_expanded_ref_forward(critic.backbone, tb_dup)), dim=-1) * centers).sum(dim=-1)
        v_ref.sum().backward()
        self.assertFalse(bool(torch.isnan(v_dup).any().item()))
        self.assertTrue(torch.allclose(v_dup.detach(), v_ref.detach(), atol=1e-5))
        for n, p in critic.named_parameters():
            if p.grad is not None:
                self.assertTrue(torch.allclose(c_grads[n], p.grad, atol=1e-5), f"Critic grad mismatch in {n}")

    def test_rust_rollout_primitives_and_bit_exact_parity(self) -> None:
        import hashlib
        import importlib
        import random

        from combat_encoder import _TENSOR_SPECS
        from macro_encoder import _text

        self.assertTrue(rust_rollout_available(), "_sts_rollout must be built for V2 rollout tests")
        mod = importlib.import_module("_sts_rollout")

        # 1. Primitives: SHA-256 env seed, BLAKE2b-64, MacroVocab text id, MT19937 draws
        for master, rseed, pseed, txt in (
            (20261230, "1001", 42, "type=summary"),
            (20261230, "987654321012345678", (1 << 62) + 12345, "screen=combat"),
            (0, "0", 0, ""),
        ):
            r_env, r_b2, r_tid, r_draws = mod.verify_primitives(master, rseed, pseed, txt)
            self.assertEqual(r_env, episode_environment_seed(master, rseed))
            self.assertEqual(r_b2, int.from_bytes(hashlib.blake2b(txt.encode(), digest_size=8).digest(), "little"))
            self.assertEqual(r_tid, _text(txt))
            py_rng = random.Random(pseed)
            self.assertEqual(r_draws, [py_rng.random() for _ in range(5)])

        # 2. Full end-to-end episode + encoded tensor parity (act1 and heart)
        torch.manual_seed(77)
        device = torch.device("cpu")
        ca = CombatActor(width=32, layers=1, heads=4).to(device)
        ma = MacroActor(width=32, layers=1, heads=4).to(device)
        with torch.no_grad():
            ca.policy_query.weight.normal_(0, 0.3)
            ma.policy_head.weight.normal_(0, 0.3)
            ma.smith_card_head.weight.normal_(0, 0.3)

        with RustRolloutCollector(num_threads=2) as pool:
            for objective in ("act1", "heart"):
                seeds = ["7001", "7002", "7003", "7004"]
                pseeds = [701, 702, 703, 704]
                py_b = collect_episodes(seeds, pseeds, ca, ma, device=device, objective=objective, greedy=False)
                rs_b = pool.collect(seeds, pseeds, ca, ma, device=device, objective=objective, greedy=False)

                self.assertEqual(len(rs_b.episodes), len(py_b.episodes))
                for pe, re in zip(py_b.episodes, rs_b.episodes, strict=True):
                    self.assertEqual(re.seed, pe.seed)
                    self.assertEqual(re.status, pe.status)
                    self.assertEqual(re.accepted_actions, pe.accepted_actions)
                    self.assertEqual(re.furthest_act1_floor, pe.furthest_act1_floor)
                    self.assertEqual(re.final_deck_size, pe.final_deck_size)
                    self.assertEqual(re.final_upgrades, pe.final_upgrades)
                    self.assertEqual(re.progress, pe.progress)
                    self.assertEqual(re.behavior, pe.behavior)
                    if pe.total_reward is None:
                        self.assertIsNone(re.total_reward)
                    else:
                        self.assertIsNotNone(re.total_reward)
                        self.assertAlmostEqual(re.total_reward, pe.total_reward, places=6)

                np.testing.assert_array_equal(rs_b.step_is_macro, py_b.step_is_macro)
                np.testing.assert_array_equal(rs_b.step_dones, py_b.step_dones)
                np.testing.assert_allclose(rs_b.step_rewards, py_b.step_rewards, atol=1e-6)
                np.testing.assert_array_equal(rs_b.combat_actions, py_b.combat_actions)
                np.testing.assert_allclose(rs_b.combat_log_probs, py_b.combat_log_probs, atol=1e-6)
                np.testing.assert_allclose(rs_b.combat_returns, py_b.combat_returns, atol=1e-6)
                np.testing.assert_array_equal(rs_b.macro_actions, py_b.macro_actions)
                np.testing.assert_allclose(rs_b.macro_log_probs, py_b.macro_log_probs, atol=1e-6)
                np.testing.assert_allclose(rs_b.macro_returns, py_b.macro_returns, atol=1e-6)

                # Every combat and macro feature tensor must match Python bit-for-bit
                self.assertEqual(len(rs_b.combat_chunks), len(py_b.combat_chunks))
                if py_b.combat_chunks:
                    pc, rc = py_b.combat_chunks[0], rs_b.combat_chunks[0]
                    self.assertEqual(rc.has_stasis, pc.has_stasis)
                    self.assertEqual(rc.has_potion_act, pc.has_potion_act)
                    self.assertEqual(rc.has_pile_dups, pc.has_pile_dups)
                    for name, _, _ in _TENSOR_SPECS:
                        np.testing.assert_array_equal(getattr(rc, name), getattr(pc, name), err_msg=f"{objective} combat.{name}")
                self.assertEqual(len(rs_b.macro_chunks), len(py_b.macro_chunks))
                if py_b.macro_chunks:
                    pm, rm = py_b.macro_chunks[0], rs_b.macro_chunks[0]
                    for field in ("ids", "numbers", "padding", "cand_pos", "other_mask", "smith_mask", "safe_smith_mask", "has_smith"):
                        np.testing.assert_array_equal(getattr(rm, field), getattr(pm, field), err_msg=f"{objective} macro.{field}")

    def test_sdpa_encoder_parity_vs_nn_transformer_encoder(self) -> None:
        torch.manual_seed(123)
        ca = CombatActor(width=32, layers=2, heads=4)
        ma = MacroActor(width=32, layers=2, heads=4)
        x = torch.randn(4, 15, 32, requires_grad=True)
        pad = torch.zeros(4, 15, dtype=torch.bool)
        pad[0, 12:] = True
        pad[2, 9:] = True

        for bb in (ca.backbone, ma.backbone):
            # Train forward + backward parity vs nn.TransformerEncoder
            bb.train()
            x1 = x.detach().clone().requires_grad_(True)
            out_sdpa = bb._encode_sdpa(x1, pad)
            bb.zero_grad()
            out_sdpa.sum().backward()
            g_sdpa = {n: p.grad.detach().clone() for n, p in bb.encoder.named_parameters() if p.grad is not None}
            gx_sdpa = x1.grad.detach().clone()

            x2 = x.detach().clone().requires_grad_(True)
            out_ref = bb.encoder(x2, src_key_padding_mask=pad)
            bb.zero_grad()
            out_ref.sum().backward()
            self.assertTrue(torch.allclose(out_sdpa.detach(), out_ref.detach(), atol=1e-5))
            self.assertTrue(torch.allclose(gx_sdpa, x2.grad, atol=1e-5))
            for n, p in bb.encoder.named_parameters():
                if p.grad is not None:
                    self.assertTrue(torch.allclose(g_sdpa[n], p.grad, atol=1e-5), f"Grad mismatch in {n}")

            # Eval / inference_mode parity
            bb.eval()
            with torch.inference_mode():
                out_inf = bb._encode_sdpa(x.detach(), pad)
                self.assertTrue(torch.allclose(out_inf, out_ref.detach(), atol=1e-5))

    def test_rust_vocab_matches_python_exactly(self) -> None:
        import importlib

        from sts_sim import CardKey, MonsterKey, PotionKey, PowerKey, RelicKey
        import macro_encoder as me

        mod = importlib.import_module("_sts_rollout")
        vt = mod.vocab_tables()

        # Verify complete, duplicate-free coverage against Python's authoritative enums
        for name, enum_cls in (
            ("cards", CardKey),
            ("monsters", MonsterKey),
            ("relics", RelicKey),
            ("potions", PotionKey),
            ("powers", PowerKey),
        ):
            keys = vt[name]
            expected = {k.value for k in enum_cls}
            self.assertEqual(len(keys), len(set(keys)), f"Duplicate Rust {name} key")
            self.assertEqual(set(keys), expected, f"Rust {name} drifted from Python {enum_cls.__name__}")
        self.assertEqual(vt["macro_text0"], me._TEXT0)
        self.assertEqual(vt["macro_n_cards"], len(me._CARDS))
        self.assertEqual(vt["macro_n_relics"], len(me._RELICS))
        self.assertEqual(vt["macro_n_potions"], len(me._POTIONS))

    def test_ppo_rejects_ineligible_macro_and_combat_actions(self) -> None:
        from dataclasses import replace

        torch.manual_seed(55)
        device = torch.device("cpu")
        ca = CombatActor(width=32, layers=1, heads=4).to(device)
        cc = CombatCritic(width=32, layers=1, heads=4).to(device)
        ma = MacroActor(width=32, layers=1, heads=4).to(device)
        mc = MacroCritic(width=32, layers=1, heads=4).to(device)

        with RustRolloutCollector(num_threads=2) as pool:
            batch = pool.collect(["4001", "4002"], [41, 42], ca, ma, device=device, objective="act1", greedy=False)

        # Find a macro row with an ineligible slot (padding or masked-out candidate) and inject it
        mb = batch.macro_chunks[0]
        inelig_m = np.argwhere(~(mb.other_mask | mb.smith_mask))
        self.assertGreater(len(inelig_m), 0)
        row_m, bad_act_m = int(inelig_m[0, 0]), int(inelig_m[0, 1])
        bad_m_actions = batch.macro_actions.copy()
        bad_m_actions[row_m] = bad_act_m
        bad_m_batch = replace(batch, macro_actions=bad_m_actions)
        opts = [torch.optim.Adam(net.parameters(), lr=1e-3) for net in (ca, cc, ma, mc)]
        with self.assertRaisesRegex(ValueError, "Chosen macro action is ineligible"):
            ppo_update(bad_m_batch, ca, cc, ma, mc, *opts, PPOConfig(epochs=1, minibatch_size=64), np.random.default_rng(1), device)

        # Also verify ineligible combat action is rejected
        cb = batch.combat_chunks[0]
        inelig_c = np.argwhere(~cb.cand_valid)
        self.assertGreater(len(inelig_c), 0)
        row_c, bad_act_c = int(inelig_c[0, 0]), int(inelig_c[0, 1])
        bad_c_actions = batch.combat_actions.copy()
        bad_c_actions[row_c] = bad_act_c
        bad_c_batch = replace(batch, combat_actions=bad_c_actions)
        with self.assertRaisesRegex(ValueError, "Chosen combat action is ineligible"):
            ppo_update(bad_c_batch, ca, cc, ma, mc, *opts, PPOConfig(epochs=1, minibatch_size=64), np.random.default_rng(1), device)

    def test_rust_collector_watchdog_timeout_dump_and_recovery(self) -> None:
        import tempfile

        torch.manual_seed(66)
        device = torch.device("cpu")
        ca = CombatActor(width=32, layers=1, heads=4).to(device)
        ma = MacroActor(width=32, layers=1, heads=4).to(device)
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            with RustRolloutCollector(num_threads=2, batch_timeout_s=0.001, hang_dump_dir=tmp_path) as pool:
                timed_out = pool.collect(
                    ["1001", "1002", "1003", "1004"], [1, 2, 3, 4], ca, ma, device=device, objective="act1", greedy=True, record_steps=True
                )
                self.assertEqual(len(timed_out.episodes), 4)
                self.assertTrue(all(ep.status == "error" and ep.total_reward is None for ep in timed_out.episodes))
                self.assertEqual(len(timed_out.combat_chunks), 0)
                self.assertEqual(len(timed_out.macro_chunks), 0)
                self.assertTrue(list(tmp_path.glob("hang_repro_*.pt")))

                # Pool respawned cleanly and completes the next batch normally
                pool.batch_timeout_s = 30.0
                recovered = pool.collect(
                    ["1001", "1002"], [1, 2], ca, ma, device=device, objective="act1", greedy=True, record_steps=False
                )
                self.assertEqual(len(recovered.episodes), 2)
                self.assertTrue(all(ep.status != "error" for ep in recovered.episodes))

    @unittest.skipUnless(torch.cuda.is_available(), "CUDA required for GPU parity test")
    def test_rust_rollout_cuda_parity(self) -> None:
        torch.manual_seed(88)
        device = torch.device("cuda")
        ca = CombatActor(width=32, layers=2, heads=4).to(device)
        ma = MacroActor(width=32, layers=2, heads=4).to(device)
        with torch.no_grad():
            ca.policy_query.weight.normal_(0, 0.25)
            ma.policy_head.weight.normal_(0, 0.25)
        seeds = ["9001", "9002", "9003", "9004"]
        pseeds = [901, 902, 903, 904]
        py_b = collect_episodes(seeds, pseeds, ca, ma, device=device, objective="heart", greedy=False)
        with RustRolloutCollector(num_threads=2) as pool:
            rs_b = pool.collect(seeds, pseeds, ca, ma, device=device, objective="heart", greedy=False)
        self.assertEqual([e.status for e in rs_b.episodes], [e.status for e in py_b.episodes])
        self.assertEqual([e.accepted_actions for e in rs_b.episodes], [e.accepted_actions for e in py_b.episodes])
        np.testing.assert_array_equal(rs_b.combat_actions, py_b.combat_actions)
        np.testing.assert_array_equal(rs_b.macro_actions, py_b.macro_actions)
        np.testing.assert_allclose(rs_b.combat_log_probs, py_b.combat_log_probs, atol=1e-5)
        np.testing.assert_allclose(rs_b.macro_log_probs, py_b.macro_log_probs, atol=1e-5)

    @unittest.skipUnless(torch.cuda.is_available(), "CUDA required for FP16 encoder-only PPO test")
    def test_fp16_encoder_only_ppo_update_and_cleanup(self) -> None:
        torch.manual_seed(404)
        device = torch.device("cuda")
        ca = CombatActor(width=64, layers=2, heads=4).to(device)
        cc = CombatCritic(width=64, layers=2, heads=4).to(device)
        ma = MacroActor(width=64, layers=2, heads=4).to(device)
        mc = MacroCritic(width=64, layers=2, heads=4).to(device)
        with torch.no_grad():
            ca.policy_query.weight.normal_(0, 0.2)
            ma.policy_head.weight.normal_(0, 0.2)
            cc.value_head.weight.normal_(0, 0.2)
            mc.value_head.weight.normal_(0, 0.2)

        with RustRolloutCollector(num_threads=2) as pool:
            batch = pool.collect(["8001", "8002", "8003", "8004"], [81, 82, 83, 84], ca, ma, device=device, objective="act1", greedy=False)

        opts = [torch.optim.Adam(net.parameters(), lr=5e-4, fused=True) for net in (ca, cc, ma, mc)]
        metrics = ppo_update(
            batch,
            ca,
            cc,
            ma,
            mc,
            *opts,
            PPOConfig(epochs=2, critic_epochs=1, minibatch_size=128, precision="fp16"),
            np.random.default_rng(19),
            device,
        )
        self.assertLess(metrics["combat/epoch0_max_lp_err"], 1e-3)
        self.assertLess(metrics["macro/epoch0_max_lp_err"], 1e-3)
        self.assertTrue(math.isfinite(metrics["combat/fp16_epoch0_max_lp_err"]))
        self.assertTrue(math.isfinite(metrics["macro/fp16_epoch0_max_lp_err"]))
        self.assertLess(metrics["combat/fp16_epoch0_max_lp_err"], 0.05)
        self.assertLess(metrics["macro/fp16_epoch0_max_lp_err"], 0.05)
        self.assertEqual(metrics["combat/scaler_overflows"], 0.0)
        self.assertEqual(metrics["macro/scaler_overflows"], 0.0)
        for net in (ca, cc, ma, mc):
            self.assertIsNone(net.backbone._amp_dtype)
            self.assertFalse(net.backbone._amp_allow_eval)
            for p in net.parameters():
                self.assertTrue(bool(torch.isfinite(p).all().item()))

        # Shared macro backbone + target_kl under FP16 also works cleanly and restores amp flags
        ma_sh = MacroActor(width=64, layers=2, heads=4).to(device)
        mc_sh = MacroCritic(width=64, layers=2, heads=4, backbone=ma_sh.backbone).to(device)
        with RustRolloutCollector(num_threads=2) as pool:
            b_sh = pool.collect(["8005", "8006"], [85, 86], ca, ma_sh, device=device, objective="act1", greedy=False)
        m_opt = torch.optim.Adam(
            [{"params": list(ma_sh.parameters()), "lr": 5e-4}, {"params": list(mc_sh.value_head.parameters()), "lr": 1e-3}],
            fused=True,
        )
        sh_m = ppo_update(
            b_sh,
            ca,
            cc,
            ma_sh,
            mc_sh,
            opts[0],
            opts[1],
            m_opt,
            None,
            PPOConfig(epochs=3, critic_epochs=2, minibatch_size=64, target_kl=1e-9, precision="fp16"),
            np.random.default_rng(23),
            device,
        )
        self.assertTrue(math.isfinite(sh_m["macro/fp16_epoch0_max_lp_err"]))
        self.assertIsNone(ma_sh.backbone._amp_dtype)
        self.assertFalse(ma_sh.backbone._amp_allow_eval)

    def test_shared_transformer_joint_update_and_grad_probe_safety(self) -> None:
        """Shared transformer shares one trunk across all 4 tasks; grad probe leaves weights/opt/RNG bit-exact."""
        import copy

        from models import count_unique_params, unique_parameters
        from ppo import GRAD_PROBE_PAIRS

        device = torch.device("cuda" if torch.cuda.is_available() else "cpu")

        def make_shared_system(seed: int):
            torch.manual_seed(seed)
            ca = CombatActor(width=32, layers=2, heads=4).to(device)
            cc = CombatCritic(width=32, layers=2, heads=4, backbone=ca.backbone).to(device)
            ma = MacroActor(
                width=32,
                layers=2,
                heads=4,
                shared_encoder=ca.backbone.encoder,
                shared_norm=ca.backbone.norm,
            ).to(device)
            mc = MacroCritic(width=32, layers=2, heads=4, backbone=ma.backbone).to(device)
            if device.type == "cuda":
                ca.backbone.compile_encoder()
                ma.backbone.compile_encoder()
            shared_params = unique_parameters(ca.backbone.encoder, ca.backbone.norm)
            trunk_actor_p = unique_parameters(ca, ma)
            critic_head_p = unique_parameters(cc.value_head, mc.value_head)
            self.assertEqual(len(trunk_actor_p) + len(critic_head_p), len(unique_parameters(ca, cc, ma, mc)))
            opt = torch.optim.Adam(
                [
                    {"params": trunk_actor_p, "lr": 1e-4},
                    {"params": critic_head_p, "lr": 1e-3},
                ],
                fused=(device.type == "cuda"),
            )
            return ca, cc, ma, mc, shared_params, opt

        ca1, cc1, ma1, mc1, sp1, opt1 = make_shared_system(42)
        ca2, cc2, ma2, mc2, sp2, opt2 = make_shared_system(42)

        # Verify structural sharing: 1 shared transformer, 2 input encoders, 4 heads
        self.assertIs(ca1.backbone, cc1.backbone)
        self.assertIs(ma1.backbone, mc1.backbone)
        self.assertIs(ca1.backbone.encoder, ma1.backbone.encoder)
        self.assertIs(ca1.backbone.norm, ma1.backbone.norm)
        self.assertIsNot(ca1.backbone, ma1.backbone)
        self.assertLess(
            count_unique_params(ca1, cc1, ma1, mc1),
            count_unique_params(ca1) + count_unique_params(cc1) + count_unique_params(ma1) + count_unique_params(mc1),
        )

        # Collect one real batch
        with RustRolloutCollector(num_threads=2) as pool:
            batch = pool.collect(
                ["201", "202", "203", "204"],
                [11, 12, 13, 14],
                ca1,
                ma1,
                device=device,
                objective="act1",
                greedy=False,
                record_steps=True,
            )

        cfg = PPOConfig(
            epochs=2,
            critic_epochs=1,
            minibatch_size=64,
            vf_coef=0.5,
            precision="fp16" if device.type == "cuda" else "fp32",
        )
        rng1 = np.random.default_rng(777)
        rng2 = np.random.default_rng(777)

        m_noprobe = ppo_update(
            batch,
            ca1,
            cc1,
            ma1,
            mc1,
            opt1,
            None,
            opt1,
            None,
            cfg,
            rng1,
            device,
            joint_opt=opt1,
            shared_transformer_params=sp1,
            run_grad_probe=False,
        )
        m_probe = ppo_update(
            batch,
            ca2,
            cc2,
            ma2,
            mc2,
            opt2,
            None,
            opt2,
            None,
            cfg,
            rng2,
            device,
            joint_opt=opt2,
            shared_transformer_params=sp2,
            run_grad_probe=True,
            grad_probe_seed=999,
        )

        # Exact invariance on CPU (bit-exact) and tight FP tolerance on CUDA (atomicAdd ULP)
        self.assertEqual(rng1.bit_generator.state, rng2.bit_generator.state)
        for p1, p2 in zip(unique_parameters(ca1, cc1, ma1, mc1), unique_parameters(ca2, cc2, ma2, mc2), strict=True):
            if device.type == "cpu":
                self.assertTrue(torch.equal(p1, p2), "Gradient probe mutated CPU parameter updates!")
            else:
                self.assertTrue(torch.allclose(p1, p2, atol=1e-6, rtol=1e-6), "Gradient probe mutated CUDA parameter updates!")
        s1 = opt1.state_dict()["state"]
        s2 = opt2.state_dict()["state"]
        self.assertEqual(set(s1.keys()), set(s2.keys()))
        for k in s1:
            for field in s1[k]:
                v1, v2 = s1[k][field], s2[k][field]
                if isinstance(v1, torch.Tensor):
                    if device.type == "cpu":
                        self.assertTrue(torch.equal(v1, v2), f"CPU optimizer state {k}.{field} differed!")
                    else:
                        self.assertTrue(
                            torch.allclose(v1, v2, atol=1e-6, rtol=1e-6),
                            f"CUDA optimizer state {k}.{field} differed: max={(v1 - v2).abs().max().item()}",
                        )
                else:
                    self.assertEqual(v1, v2)
        for k, v in m_noprobe.items():
            if math.isnan(v):
                self.assertTrue(math.isnan(m_probe[k]))
            else:
                self.assertAlmostEqual(v, m_probe[k], places=5, msg=f"Metric {k} differed")

        # Also verify bit-exact (0-ULP) probe invariance on deterministic CPU
        if device.type == "cuda":
            cpu = torch.device("cpu")
            torch.manual_seed(99)
            c1 = CombatActor(width=16, layers=1, heads=2)
            cc1_c = CombatCritic(width=16, layers=1, heads=2, backbone=c1.backbone)
            m1 = MacroActor(width=16, layers=1, heads=2, shared_encoder=c1.backbone.encoder, shared_norm=c1.backbone.norm)
            mc1_c = MacroCritic(width=16, layers=1, heads=2, backbone=m1.backbone)
            o1 = torch.optim.Adam(unique_parameters(c1, cc1_c, m1, mc1_c), lr=1e-4)
            torch.manual_seed(99)
            c2 = CombatActor(width=16, layers=1, heads=2)
            cc2_c = CombatCritic(width=16, layers=1, heads=2, backbone=c2.backbone)
            m2 = MacroActor(width=16, layers=1, heads=2, shared_encoder=c2.backbone.encoder, shared_norm=c2.backbone.norm)
            mc2_c = MacroCritic(width=16, layers=1, heads=2, backbone=m2.backbone)
            o2 = torch.optim.Adam(unique_parameters(c2, cc2_c, m2, mc2_c), lr=1e-4)
            with RustRolloutCollector(num_threads=1) as cpool:
                cbatch = cpool.collect(["205", "206"], [21, 22], c1, m1, device=cpu, objective="act1", record_steps=True)
            ccfg = PPOConfig(epochs=2, critic_epochs=1, minibatch_size=32, vf_coef=0.5, precision="fp32")
            ppo_update(
                cbatch, c1, cc1_c, m1, mc1_c, o1, None, o1, None, ccfg, np.random.default_rng(12), cpu,
                joint_opt=o1, shared_transformer_params=unique_parameters(c1.backbone.encoder, c1.backbone.norm),
                run_grad_probe=False,
            )
            ppo_update(
                cbatch, c2, cc2_c, m2, mc2_c, o2, None, o2, None, ccfg, np.random.default_rng(12), cpu,
                joint_opt=o2, shared_transformer_params=unique_parameters(c2.backbone.encoder, c2.backbone.norm),
                run_grad_probe=True, grad_probe_seed=555,
            )
            for p1, p2 in zip(unique_parameters(c1, cc1_c, m1, mc1_c), unique_parameters(c2, cc2_c, m2, mc2_c), strict=True):
                self.assertTrue(torch.equal(p1, p2))
            cs1, cs2 = o1.state_dict()["state"], o2.state_dict()["state"]
            for k in cs1:
                for field in cs1[k]:
                    if isinstance(cs1[k][field], torch.Tensor):
                        self.assertTrue(torch.equal(cs1[k][field], cs2[k][field]))

        # Verify probe outputs, loss-weight scaling, cosines, and cross-domain final policy drift
        self.assertEqual(m_probe["grad_probe/combat_samples"], m_probe["grad_probe/macro_samples"])
        self.assertGreaterEqual(m_probe["grad_probe/combat_samples"], 2.0)
        self.assertAlmostEqual(
            m_probe["grad_probe/norm_weighted_combat_value"],
            0.5 * m_probe["grad_probe/norm_raw_combat_value"],
            places=6,
        )
        self.assertAlmostEqual(
            m_probe["grad_probe/norm_weighted_macro_value"],
            0.5 * m_probe["grad_probe/norm_raw_macro_value"],
            places=6,
        )
        self.assertAlmostEqual(
            m_probe["grad_probe/norm_weighted_combat_policy"],
            m_probe["grad_probe/norm_raw_combat_policy"],
            places=6,
        )
        for _, _, pair_name in GRAD_PROBE_PAIRS:
            cval = m_probe[f"grad_probe/cos_{pair_name}"]
            self.assertTrue(math.isnan(cval) or (-1.0 <= cval <= 1.0))
        self.assertTrue(math.isfinite(m_probe["combat/final_kl"]))
        self.assertTrue(math.isfinite(m_probe["macro/final_kl"]))
        self.assertGreater(m_probe["combat/actor_opt_steps"], 0.0)
        self.assertGreater(m_probe["macro/actor_opt_steps"], 0.0)

        # Verify strict=True state_dict compatibility into independent eval actors
        ca_eval = CombatActor(width=32, layers=2, heads=4)
        ma_eval = MacroActor(width=32, layers=2, heads=4)
        ca_eval.load_state_dict(copy.deepcopy({k: v.cpu() for k, v in ca1.state_dict().items()}), strict=True)
        ma_eval.load_state_dict(copy.deepcopy({k: v.cpu() for k, v in ma1.state_dict().items()}), strict=True)

        # Verify end-to-end train.main() with --shared-transformer --accepted-updates 1 --grad-probe-every 1
        import json
        import tempfile
        from pathlib import Path
        import train as train_mod

        with tempfile.TemporaryDirectory() as td:
            tmp_path = Path(td)
            seeds_path = tmp_path / "val.json"
            seeds_path.write_text(json.dumps(["301", "302"]))
            train_mod.main(
                [
                    "--run-id",
                    "e2e-shared",
                    "--validation-seeds",
                    str(seeds_path),
                    "--output-root",
                    str(tmp_path),
                    "--device",
                    "cpu",
                    "--batch-size",
                    "4",
                    "--minibatch-size",
                    "32",
                    "--accepted-updates",
                    "1",
                    "--eval-every",
                    "1",
                    "--grad-probe-every",
                    "1",
                    "--width",
                    "16",
                    "--layers",
                    "1",
                    "--ppo-epochs",
                    "1",
                    "--critic-epochs",
                    "1",
                    "--collect-workers",
                    "1",
                    "--shared-transformer",
                    "--wandb-mode",
                    "disabled",
                ]
            )
            run_dir = tmp_path / "e2e-shared"
            cfg_out = json.loads((run_dir / "config.json").read_text())
            self.assertTrue(cfg_out["shared_transformer"])
            self.assertGreater(cfg_out["params_shared_transformer"], 0)
            self.assertLess(
                cfg_out["params_total"],
                cfg_out["params_combat_actor"]
                + cfg_out["params_combat_critic"]
                + cfg_out["params_macro_actor"]
                + cfg_out["params_macro_critic"],
            )
            rows = [json.loads(line) for line in (run_dir / "metrics.jsonl").read_text().splitlines() if line.strip()]
            train_rows = [r for r in rows if r["kind"] == "train"]
            self.assertEqual(len(train_rows), 1)
            self.assertEqual(train_rows[0]["updates"], 1)
            self.assertIn("train/grad_probe/rolling_med_combat_policy_vs_macro_policy", train_rows[0])
            self.assertIn("train/grad_probe/neg_frac_combat_policy_vs_macro_policy", train_rows[0])
            self.assertIn("train/combat/final_kl", train_rows[0])
            self.assertIn("train/macro/final_kl", train_rows[0])

    def test_combat_scorers_diagnostics_and_periodic_checkpoints(self) -> None:
        """Verify dot, scaled_dot (1/sqrt(d)), qk_norm (non-affine LN + 1/sqrt(d)), diagnostics, and checkpoints."""
        import json
        import math
        import tempfile
        from pathlib import Path
        import train as train_mod

        device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
        w = 32
        torch.manual_seed(123)
        ca_dot = CombatActor(width=w, layers=1, heads=4, scorer="dot").to(device)
        ca_scaled = CombatActor(width=w, layers=1, heads=4, scorer="scaled_dot").to(device)
        ca_qkn = CombatActor(width=w, layers=1, heads=4, scorer="qk_norm").to(device)
        ma = MacroActor(width=w, layers=1, heads=4).to(device)

        # dot & scaled_dot zero-init policy_query; qk_norm uses standard non-zero init
        self.assertEqual(float(ca_dot.policy_query.weight.abs().max().item()), 0.0)
        self.assertEqual(float(ca_scaled.policy_query.weight.abs().max().item()), 0.0)
        self.assertGreater(float(ca_qkn.policy_query.weight.abs().max().item()), 0.0)

        # Give dot and scaled_dot identical non-zero weights and verify exact 1/sqrt(w) ratio
        ca_dot.load_state_dict(ca_qkn.state_dict(), strict=True)
        ca_scaled.load_state_dict(ca_qkn.state_dict(), strict=True)
        with RustRolloutCollector(num_threads=1) as pool:
            batch = pool.collect(["401", "402"], [31, 32], ca_qkn, ma, device=device, objective="act1", record_steps=True)
        cb = batch.combat_chunks[0].to_device(device)

        ca_dot.eval()
        ca_scaled.eval()
        ca_qkn.eval()
        with torch.no_grad():
            z_dot, v_dot = ca_dot.logits(cb)
            z_sc, v_sc = ca_scaled.logits(cb)
            z_qk, v_qk = ca_qkn.logits(cb)
        self.assertTrue(torch.equal(v_dot, v_sc) and torch.equal(v_dot, v_qk))
        self.assertTrue(torch.allclose(z_sc[v_sc], z_dot[v_dot] / math.sqrt(w), atol=1e-5, rtol=1e-5))

        # qk_norm logits strictly bounded in [-sqrt(w), +sqrt(w)] and invariant to positive scaling of policy_query
        bound = math.sqrt(w) + 1e-4
        self.assertLessEqual(float(z_qk[v_qk].abs().max().item()), bound)
        ca_qkn_big = CombatActor(width=w, layers=1, heads=4, scorer="qk_norm").to(device)
        ca_qkn_big.load_state_dict(ca_qkn.state_dict(), strict=True)
        with torch.no_grad():
            ca_qkn_big.policy_query.weight.mul_(10.0)
            ca_qkn_big.policy_query.bias.mul_(10.0)
            z_qk_big, _ = ca_qkn_big.logits(cb)
        self.assertTrue(torch.allclose(z_qk[v_qk], z_qk_big[v_qk], atol=1e-4, rtol=1e-4))

        # Verify smooth finite step-0 gradients and PPO step with FP16 on CUDA for qk_norm
        ca_qkn.train()
        cc = CombatCritic(width=w, layers=1, heads=4).to(device)
        mc = MacroCritic(width=w, layers=1, heads=4).to(device)
        if device.type == "cuda":
            ca_qkn.backbone.compile_encoder()
            cc.backbone.compile_encoder()
            ma.backbone.compile_encoder()
            mc.backbone.compile_encoder()
        opts = [torch.optim.Adam(m.parameters(), lr=1e-4) for m in (ca_qkn, cc, ma, mc)]
        m = ppo_update(
            batch,
            ca_qkn,
            cc,
            ma,
            mc,
            opts[0],
            opts[1],
            opts[2],
            opts[3],
            PPOConfig(epochs=2, critic_epochs=1, minibatch_size=64, precision="fp16" if device.type == "cuda" else "fp32"),
            np.random.default_rng(7),
            device,
        )
        for key in (
            "combat/query_norm_mean",
            "combat/action_vec_norm_mean",
            "combat/logit_std",
            "combat/logit_max_abs",
            "combat/logit_spread_mean",
        ):
            self.assertIn(key, m)
            self.assertTrue(math.isfinite(m[key]))
        self.assertLessEqual(m["combat/logit_max_abs"], bound)

        # End-to-end --combat-scorer qk_norm --checkpoint-every 1
        with tempfile.TemporaryDirectory() as td:
            tmp_path = Path(td)
            seeds_path = tmp_path / "val.json"
            seeds_path.write_text(json.dumps(["403", "404"]))
            train_mod.main(
                [
                    "--run-id",
                    "e2e-qknorm",
                    "--validation-seeds",
                    str(seeds_path),
                    "--output-root",
                    str(tmp_path),
                    "--device",
                    "cpu",
                    "--batch-size",
                    "4",
                    "--minibatch-size",
                    "32",
                    "--accepted-updates",
                    "1",
                    "--eval-every",
                    "1",
                    "--checkpoint-every",
                    "1",
                    "--combat-scorer",
                    "qk_norm",
                    "--width",
                    "16",
                    "--layers",
                    "1",
                    "--ppo-epochs",
                    "1",
                    "--critic-epochs",
                    "1",
                    "--collect-workers",
                    "1",
                    "--wandb-mode",
                    "disabled",
                ]
            )
            run_dir = tmp_path / "e2e-qknorm"
            self.assertTrue((run_dir / "ckpt_upd_0001.pt").exists())
            cfg_out = json.loads((run_dir / "config.json").read_text())
            self.assertEqual(cfg_out["combat_scorer"], "qk_norm")
            rows = [json.loads(line) for line in (run_dir / "metrics.jsonl").read_text().splitlines() if line.strip()]
            tr_rows = [r for r in rows if r["kind"] == "train"]
            self.assertIn("train/combat/query_norm_mean", tr_rows[0])
            self.assertIn("train/combat/action_vec_norm_mean", tr_rows[0])
            self.assertIn("train/combat/logit_std", tr_rows[0])

    def test_save_checkpoint_optimizer_states_round_trip(self) -> None:
        """save_checkpoint persists non-empty optimizer states cleanly across all three optimizer layouts."""
        import tempfile
        import train as train_mod
        from models import unique_parameters

        def _step_adam(opt: torch.optim.Optimizer) -> None:
            opt.zero_grad()
            for group in opt.param_groups:
                for p in group["params"]:
                    if p.requires_grad:
                        p.grad = torch.full_like(p, 0.01)
            opt.step()

        def _assert_populated_and_equal(saved_sd: dict, fresh_opt: torch.optim.Optimizer) -> None:
            self.assertTrue(saved_sd["state"], "Expected non-empty optimizer state after Adam step")
            for state in saved_sd["state"].values():
                self.assertIn("step", state)
                self.assertIn("exp_avg", state)
                self.assertIn("exp_avg_sq", state)
                self.assertGreater(float(state["step"]), 0.0)
            fresh_opt.load_state_dict(saved_sd)
            loaded_sd = fresh_opt.state_dict()
            self.assertEqual(set(saved_sd["state"].keys()), set(loaded_sd["state"].keys()))
            for k in saved_sd["state"]:
                for field in ("step", "exp_avg", "exp_avg_sq"):
                    self.assertTrue(torch.equal(saved_sd["state"][k][field], loaded_sd["state"][k][field]))

        base_keys = {"iteration", "updates", "combat_actor", "combat_critic", "macro_actor", "macro_critic", "config"}
        w = 16

        with tempfile.TemporaryDirectory() as td:
            tmp_path = Path(td)

            # 1. Legacy backwards-compatible call without optimizers
            ca = CombatActor(width=w, layers=1, heads=2)
            cc = CombatCritic(width=w, layers=1, heads=2)
            ma = MacroActor(width=w, layers=1, heads=2)
            mc = MacroCritic(width=w, layers=1, heads=2)
            legacy_path = tmp_path / "legacy.pt"
            train_mod.save_checkpoint(
                legacy_path,
                iteration=1,
                updates=1,
                combat_actor=ca,
                combat_critic=cc,
                macro_actor=ma,
                macro_critic=mc,
                config={"mode": "legacy"},
            )
            legacy_ckpt = torch.load(legacy_path, map_location="cpu", weights_only=False)
            self.assertEqual(set(legacy_ckpt.keys()), base_keys)

            # 2. Independent mode (4 optimizers)
            ca_opt = torch.optim.Adam(ca.parameters(), lr=1e-4)
            cc_opt = torch.optim.Adam(cc.parameters(), lr=1e-3)
            ma_opt = torch.optim.Adam(ma.parameters(), lr=1e-4)
            mc_opt = torch.optim.Adam(mc.parameters(), lr=1e-3)
            for opt in (ca_opt, cc_opt, ma_opt, mc_opt):
                _step_adam(opt)

            indep_path = tmp_path / "indep.pt"
            train_mod.save_checkpoint(
                indep_path,
                iteration=2,
                updates=2,
                combat_actor=ca,
                combat_critic=cc,
                macro_actor=ma,
                macro_critic=mc,
                config={"mode": "independent"},
                combat_actor_opt=ca_opt,
                combat_critic_opt=cc_opt,
                macro_actor_opt=ma_opt,
                macro_critic_opt=mc_opt,
            )
            indep_ckpt = torch.load(indep_path, map_location="cpu", weights_only=False)
            self.assertEqual(set(indep_ckpt.keys()), base_keys | {"optimizers"})
            self.assertEqual(
                set(indep_ckpt["optimizers"].keys()),
                {"combat_actor", "combat_critic", "macro_actor", "macro_critic"},
            )
            _assert_populated_and_equal(
                indep_ckpt["optimizers"]["combat_actor"],
                torch.optim.Adam(CombatActor(width=w, layers=1, heads=2).parameters(), lr=1e-4),
            )
            _assert_populated_and_equal(
                indep_ckpt["optimizers"]["combat_critic"],
                torch.optim.Adam(CombatCritic(width=w, layers=1, heads=2).parameters(), lr=1e-3),
            )
            _assert_populated_and_equal(
                indep_ckpt["optimizers"]["macro_actor"],
                torch.optim.Adam(MacroActor(width=w, layers=1, heads=2).parameters(), lr=1e-4),
            )
            _assert_populated_and_equal(
                indep_ckpt["optimizers"]["macro_critic"],
                torch.optim.Adam(MacroCritic(width=w, layers=1, heads=2).parameters(), lr=1e-3),
            )

            # 3. Shared-macro-backbone mode (3 optimizers, macro_critic omitted)
            ma_s = MacroActor(width=w, layers=1, heads=2)
            mc_s = MacroCritic(width=w, layers=1, heads=2, backbone=ma_s.backbone)
            ca_s_opt = torch.optim.Adam(ca.parameters(), lr=1e-4)
            cc_s_opt = torch.optim.Adam(cc.parameters(), lr=1e-3)
            ma_s_opt = torch.optim.Adam(
                [
                    {"params": list(ma_s.parameters()), "lr": 1e-4},
                    {"params": list(mc_s.value_head.parameters()), "lr": 1e-3},
                ]
            )
            for opt in (ca_s_opt, cc_s_opt, ma_s_opt):
                _step_adam(opt)

            smb_path = tmp_path / "shared_macro.pt"
            train_mod.save_checkpoint(
                smb_path,
                iteration=3,
                updates=3,
                combat_actor=ca,
                combat_critic=cc,
                macro_actor=ma_s,
                macro_critic=mc_s,
                config={"mode": "shared_macro_backbone"},
                combat_actor_opt=ca_s_opt,
                combat_critic_opt=cc_s_opt,
                macro_actor_opt=ma_s_opt,
                macro_critic_opt=None,
            )
            smb_ckpt = torch.load(smb_path, map_location="cpu", weights_only=False)
            self.assertEqual(set(smb_ckpt.keys()), base_keys | {"optimizers"})
            self.assertEqual(set(smb_ckpt["optimizers"].keys()), {"combat_actor", "combat_critic", "macro_actor"})
            self.assertNotIn("macro_critic", smb_ckpt["optimizers"])
            ma_s2 = MacroActor(width=w, layers=1, heads=2)
            mc_s2 = MacroCritic(width=w, layers=1, heads=2, backbone=ma_s2.backbone)
            _assert_populated_and_equal(
                smb_ckpt["optimizers"]["macro_actor"],
                torch.optim.Adam(
                    [
                        {"params": list(ma_s2.parameters()), "lr": 1e-4},
                        {"params": list(mc_s2.value_head.parameters()), "lr": 1e-3},
                    ]
                ),
            )
            _assert_populated_and_equal(
                smb_ckpt["optimizers"]["combat_actor"],
                torch.optim.Adam(CombatActor(width=w, layers=1, heads=2).parameters(), lr=1e-4),
            )
            _assert_populated_and_equal(
                smb_ckpt["optimizers"]["combat_critic"],
                torch.optim.Adam(CombatCritic(width=w, layers=1, heads=2).parameters(), lr=1e-3),
            )

            # 4. Shared-transformer mode (joint optimizer only, no duplication)
            ca_t = CombatActor(width=w, layers=1, heads=2)
            cc_t = CombatCritic(width=w, layers=1, heads=2, backbone=ca_t.backbone)
            ma_t = MacroActor(
                width=w,
                layers=1,
                heads=2,
                shared_encoder=ca_t.backbone.encoder,
                shared_norm=ca_t.backbone.norm,
            )
            mc_t = MacroCritic(width=w, layers=1, heads=2, backbone=ma_t.backbone)
            joint_opt = torch.optim.Adam(
                [
                    {"params": unique_parameters(ca_t, ma_t), "lr": 1e-4},
                    {"params": unique_parameters(cc_t.value_head, mc_t.value_head), "lr": 1e-3},
                ]
            )
            _step_adam(joint_opt)

            st_path = tmp_path / "shared_transformer.pt"
            train_mod.save_checkpoint(
                st_path,
                iteration=4,
                updates=4,
                combat_actor=ca_t,
                combat_critic=cc_t,
                macro_actor=ma_t,
                macro_critic=mc_t,
                config={"mode": "shared_transformer"},
                joint_opt=joint_opt,
                combat_actor_opt=joint_opt,
                combat_critic_opt=None,
                macro_actor_opt=joint_opt,
                macro_critic_opt=None,
            )
            st_ckpt = torch.load(st_path, map_location="cpu", weights_only=False)
            self.assertEqual(set(st_ckpt.keys()), base_keys | {"optimizers"})
            self.assertEqual(set(st_ckpt["optimizers"].keys()), {"joint"})

            ca_t2 = CombatActor(width=w, layers=1, heads=2)
            cc_t2 = CombatCritic(width=w, layers=1, heads=2, backbone=ca_t2.backbone)
            ma_t2 = MacroActor(
                width=w,
                layers=1,
                heads=2,
                shared_encoder=ca_t2.backbone.encoder,
                shared_norm=ca_t2.backbone.norm,
            )
            mc_t2 = MacroCritic(width=w, layers=1, heads=2, backbone=ma_t2.backbone)
            _assert_populated_and_equal(
                st_ckpt["optimizers"]["joint"],
                torch.optim.Adam(
                    [
                        {"params": unique_parameters(ca_t2, ma_t2), "lr": 1e-4},
                        {"params": unique_parameters(cc_t2.value_head, mc_t2.value_head), "lr": 1e-3},
                    ]
                ),
            )

    def test_actor_residual_scale_branches_and_validation(self) -> None:
        import math
        import train as train_mod

        self.assertAlmostEqual(
            train_mod.parse_actor_residual_scale("inv_sqrt_2l", 4), 1.0 / math.sqrt(8.0), places=12
        )
        self.assertEqual(train_mod.parse_actor_residual_scale("1.0", 4), 1.0)
        for bad in ("0", "-0.5", "nan", "inf", "bad"):
            with self.assertRaises(ValueError):
                train_mod.parse_actor_residual_scale(bad, 4)
        with self.assertRaises(ValueError):
            CombatActor(width=32, layers=2, heads=4, residual_scale=0.0)
        with self.assertRaises(ValueError):
            MacroActor(width=32, layers=2, heads=4, residual_scale=-1.0)

        torch.manual_seed(321)
        scale = 1.0 / math.sqrt(8.0)
        ca_def = CombatActor(width=32, layers=4, heads=4, scorer="qk_norm")
        ca_one = CombatActor(width=32, layers=4, heads=4, scorer="qk_norm", residual_scale=1.0)
        ca_sc = CombatActor(width=32, layers=4, heads=4, scorer="qk_norm", residual_scale=scale)
        ca_one.load_state_dict(ca_def.state_dict())
        ca_sc.load_state_dict(ca_def.state_dict())

        ma_def = MacroActor(width=32, layers=4, heads=4)
        ma_one = MacroActor(width=32, layers=4, heads=4, residual_scale=1.0)
        ma_sc = MacroActor(width=32, layers=4, heads=4, residual_scale=scale)
        ma_one.load_state_dict(ma_def.state_dict())
        ma_sc.load_state_dict(ma_def.state_dict())

        # Critics remain unscaled at 1.0
        cc = CombatCritic(width=32, layers=4, heads=4)
        mc = MacroCritic(width=32, layers=4, heads=4)
        self.assertEqual(cc.backbone.residual_scale, 1.0)
        self.assertEqual(mc.backbone.residual_scale, 1.0)

        x = torch.randn(3, 11, 32)
        pad = torch.zeros(3, 11, dtype=torch.bool)
        pad[1, 8:] = True

        for bb_def, bb_one, bb_sc in (
            (ca_def.backbone, ca_one.backbone, ca_sc.backbone),
            (ma_def.backbone, ma_one.backbone, ma_sc.backbone),
        ):
            out_def = bb_def._encode_sdpa(x, pad)
            out_one = bb_one._encode_sdpa(x, pad)
            self.assertTrue(torch.equal(out_def, out_one))

            out_sc = bb_sc._encode_sdpa(x, pad)
            self.assertFalse(torch.allclose(out_def, out_sc))

            # Verify exact reference pre-LN residual branch scaling on both attn and FFN
            ref = x
            keep = (~pad)[:, None, None, :]
            for layer in bb_sc.encoder.layers:
                assert isinstance(layer, torch.nn.TransformerEncoderLayer)
                sa = layer.self_attn
                assert sa.in_proj_weight is not None and sa.in_proj_bias is not None
                nhead = sa.num_heads
                hd = 32 // nhead
                h = layer.norm1(ref)
                q, k, v = torch.nn.functional.linear(h, sa.in_proj_weight, sa.in_proj_bias).chunk(3, dim=-1)
                q = q.view(3, 11, nhead, hd).transpose(1, 2)
                k = k.view(3, 11, nhead, hd).transpose(1, 2)
                v = v.view(3, 11, nhead, hd).transpose(1, 2)
                ctx = torch.nn.functional.scaled_dot_product_attention(q, k, v, attn_mask=keep)
                ctx = ctx.transpose(1, 2).contiguous().view(3, 11, 32)
                ref = ref + scale * torch.nn.functional.linear(ctx, sa.out_proj.weight, sa.out_proj.bias)
                ref = ref + scale * layer.linear2(layer.activation(layer.linear1(layer.norm2(ref))))
            self.assertTrue(torch.allclose(out_sc, ref, atol=1e-6))

    def test_checkpoint_resume_preserves_weights_opt_rng_and_progress(self) -> None:
        """Resuming from latest.pt matches an uninterrupted run across weights, optimizers, RNG, and progress."""
        import json
        import tempfile
        import train as train_mod

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            seeds_path = tmp_path / "val_seeds.json"
            seeds_path.write_text(json.dumps(["101", "102"]))

            def base_args(run_id: str, accepted_updates: int, device_str: str) -> list[str]:
                return [
                    "--run-id",
                    run_id,
                    "--validation-seeds",
                    str(seeds_path),
                    "--objective",
                    "act1",
                    "--output-root",
                    str(tmp_path),
                    "--device",
                    device_str,
                    "--seed",
                    "77",
                    "--batch-size",
                    "2",
                    "--accepted-updates",
                    str(accepted_updates),
                    "--eval-every",
                    "2",
                    "--checkpoint-every",
                    "2",
                    "--width",
                    "32",
                    "--layers",
                    "2",
                    "--ppo-epochs",
                    "2",
                    "--critic-epochs",
                    "1",
                    "--combat-scorer",
                    "qk_norm",
                    "--actor-residual-scale",
                    "inv_sqrt_2l",
                    "--minibatch-size",
                    "64",
                    "--collect-workers",
                    "2",
                    "--wandb-mode",
                    "disabled",
                ]

            # 1) Exact CPU bit-for-bit parity: uninterrupted 4 updates vs 2 + resume -> 4 updates
            train_mod.main(base_args("uninterrupted", 4, "cpu"))
            train_mod.main(base_args("resumed", 2, "cpu"))
            res_ckpt_2 = tmp_path / "resumed" / "latest.pt"
            self.assertTrue(res_ckpt_2.exists())
            train_mod.main(base_args("resumed", 4, "cpu") + ["--resume", str(res_ckpt_2)])

            ck_u = torch.load(tmp_path / "uninterrupted" / "latest.pt", map_location="cpu", weights_only=False)
            ck_r = torch.load(tmp_path / "resumed" / "latest.pt", map_location="cpu", weights_only=False)
            self.assertEqual(ck_r["iteration"], ck_u["iteration"])
            self.assertEqual(ck_r["updates"], ck_u["updates"])
            self.assertEqual(ck_r["progress"]["skipped_batches"], ck_u["progress"]["skipped_batches"])
            self.assertEqual(ck_r["progress"]["total_train_episodes"], ck_u["progress"]["total_train_episodes"])
            self.assertEqual(ck_r["progress"]["best_key"], ck_u["progress"]["best_key"])
            self.assertEqual(ck_r["progress"]["last_eval_marker"], ck_u["progress"]["last_eval_marker"])
            self.assertEqual(ck_r["rng_state"]["python"], ck_u["rng_state"]["python"])
            self.assertEqual(ck_r["rng_state"]["numpy"]["state"], ck_u["rng_state"]["numpy"]["state"])
            self.assertTrue(torch.equal(ck_r["rng_state"]["torch"], ck_u["rng_state"]["torch"]))

            for mkey in ("combat_actor", "combat_critic", "macro_actor", "macro_critic"):
                for pname, t_u in ck_u[mkey].items():
                    self.assertTrue(torch.equal(ck_r[mkey][pname], t_u), f"Weight mismatch in {mkey}.{pname}")
            for okey in ("combat_actor", "combat_critic", "macro_actor", "macro_critic"):
                st_u = ck_u["optimizers"][okey]["state"]
                st_r = ck_r["optimizers"][okey]["state"]
                self.assertEqual(set(st_r.keys()), set(st_u.keys()))
                for pid in st_u:
                    for fk, vu in st_u[pid].items():
                        vr = st_r[pid][fk]
                        if isinstance(vu, torch.Tensor):
                            self.assertTrue(torch.equal(vr, vu), f"Opt mismatch in {okey}[{pid}].{fk}")
                        else:
                            self.assertEqual(vr, vu)

            rows_u = [json.loads(l) for l in (tmp_path / "uninterrupted" / "metrics.jsonl").read_text().splitlines() if l.strip()]
            rows_r = [json.loads(l) for l in (tmp_path / "resumed" / "metrics.jsonl").read_text().splitlines() if l.strip()]
            self.assertEqual(len(rows_r), len(rows_u))
            self.assertEqual([(r["kind"], r["iteration"], r["updates"]) for r in rows_r], [(r["kind"], r["iteration"], r["updates"]) for r in rows_u])

            # 2) Mismatched residual scale on --resume must fail loudly
            with self.assertRaisesRegex(ValueError, "effective_actor_residual_scale"):
                train_mod.main(
                    [
                        a if a != "inv_sqrt_2l" else "1.0"
                        for a in base_args("resumed_bad", 4, "cpu")
                    ]
                    + ["--resume", str(res_ckpt_2)]
                )

            # 3) CUDA fused-Adam resume smoke test when GPU is available
            if torch.cuda.is_available():
                train_mod.main(base_args("cuda_resumed", 2, "cuda") + ["--no-compile"])
                c_ckpt = tmp_path / "cuda_resumed" / "latest.pt"
                train_mod.main(base_args("cuda_resumed", 4, "cuda") + ["--no-compile", "--resume", str(c_ckpt)])
                ck_c = torch.load(c_ckpt, map_location="cpu", weights_only=False)
                self.assertEqual(ck_c["updates"], 4)
                self.assertIn("optimizers", ck_c)
                self.assertIn("rng_state", ck_c)


if __name__ == "__main__":
    unittest.main()
