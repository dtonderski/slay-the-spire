"""Monte Carlo causal return-to-go + PPO updates for four independent networks."""

import math
from dataclasses import dataclass

import numpy as np
import torch
from torch import Tensor

from collector import EpisodeResult
from combat_encoder import CombatSample, pack_combat_samples
from macro_encoder import MacroInput, pack_macro_inputs
from models import CombatActor, CombatCritic, MacroActor, MacroCritic

RATIO_CHECK_ATOL = 1e-3


def compute_mc_returns(episodes: list[EpisodeResult]) -> tuple[list[float], list[float]]:
    """Exact undiscounted causal reward-to-go G_t = sum_{k>=t} r_k across each unified episode.

    Returns (combat_returns, macro_returns) aligned with flattened combat/macro steps.
    """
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
        # Invariant: G_0 must equal total_reward when episode has >= 1 policy step.
        if ep.steps and not math.isclose(step_returns[0], ep.total_reward, abs_tol=1e-6, rel_tol=1e-5):
            raise ValueError(f"Return-to-go mismatch: G_0={step_returns[0]} vs total={ep.total_reward}")
        for step, ret in zip(ep.steps, step_returns, strict=True):
            if step.owner == "combat":
                combat_returns.append(ret)
            else:
                macro_returns.append(ret)
    return combat_returns, macro_returns


@dataclass
class PPOConfig:
    epochs: int = 4
    minibatch_size: int = 512
    clip_eps: float = 0.2
    entropy_coef: float = 0.01
    macro_entropy_coef: float | None = None
    max_grad_norm: float = 0.5
    eval_batch_size: int = 512

    @property
    def effective_macro_entropy_coef(self) -> float:
        return self.entropy_coef if self.macro_entropy_coef is None else self.macro_entropy_coef


def _critic_r2(values: np.ndarray, returns: np.ndarray) -> tuple[float, float]:
    mse = float(np.mean((values - returns) ** 2))
    var = float(np.var(returns))
    r2 = 1.0 - mse / var if var > 1e-12 else float("nan")
    return mse, r2


def _update_combat(
    samples: list[CombatSample],
    actions: np.ndarray,
    old_log_probs: np.ndarray,
    returns: np.ndarray,
    actor: CombatActor,
    critic: CombatCritic,
    actor_opt: torch.optim.Optimizer,
    critic_opt: torch.optim.Optimizer,
    cfg: PPOConfig,
    rng: np.random.Generator,
    device: torch.device,
) -> dict[str, float]:
    n = len(samples)
    if n == 0:
        return {"combat/decisions": 0.0}

    # 1. Freeze critic values V(s) and check epoch-0 PPO log-prob invariant before any update.
    actor.eval()
    critic.eval()
    old_values = np.empty(n, dtype=np.float32)
    max_lp_err = 0.0
    with torch.no_grad():
        for start in range(0, n, cfg.eval_batch_size):
            end = min(n, start + cfg.eval_batch_size)
            batch, cands, ctxs, elig = pack_combat_samples(samples[start:end])
            vals = critic(batch, ctxs)
            old_values[start:end] = vals.cpu().numpy()
            act_t = torch.from_numpy(actions[start:end]).to(device)
            lp_now, _ = actor.evaluate(batch, cands, ctxs, act_t, elig)
            err = float((lp_now.cpu().numpy() - old_log_probs[start:end]).__abs__().max())
            if err > max_lp_err:
                max_lp_err = err
    if max_lp_err > RATIO_CHECK_ATOL:
        raise RuntimeError(f"Combat epoch-0 log-prob mismatch: max |Δlp| = {max_lp_err:.6f} > {RATIO_CHECK_ATOL}")

    mse, r2 = _critic_r2(old_values, returns)
    advantages = (returns - old_values).astype(np.float32)

    actor.train()
    critic.train()
    kls: list[float] = []
    clip_fracs: list[float] = []
    entropies: list[float] = []
    a_gnorms: list[float] = []
    c_gnorms: list[float] = []
    a_clips: list[float] = []
    c_clips: list[float] = []

    for _ in range(cfg.epochs):
        perm = rng.permutation(n)
        for start in range(0, n, cfg.minibatch_size):
            idx = perm[start : start + cfg.minibatch_size]
            if len(idx) < 2:
                continue
            mb_samples = [samples[int(i)] for i in idx]
            batch, cands, ctxs, elig = pack_combat_samples(mb_samples)
            act_t = torch.from_numpy(actions[idx]).to(device)
            old_lp_t = torch.from_numpy(old_log_probs[idx]).to(device)
            ret_t = torch.from_numpy(returns[idx]).to(device)
            adv_t = torch.from_numpy(advantages[idx]).to(device)
            adv_norm = (adv_t - adv_t.mean()) / (adv_t.std(unbiased=False) + 1e-8)

            # Actor PPO step
            actor_opt.zero_grad(set_to_none=True)
            new_lp, ent = actor.evaluate(batch, cands, ctxs, act_t, elig)
            log_ratio = new_lp - old_lp_t
            ratio = log_ratio.exp()
            surr1 = ratio * adv_norm
            surr2 = torch.clamp(ratio, 1.0 - cfg.clip_eps, 1.0 + cfg.clip_eps) * adv_norm
            actor_loss = -torch.minimum(surr1, surr2).mean() - cfg.entropy_coef * ent.mean()
            if not torch.isfinite(actor_loss):
                raise RuntimeError("Non-finite combat actor loss")
            actor_loss.backward()
            agn = float(torch.nn.utils.clip_grad_norm_(actor.parameters(), cfg.max_grad_norm, error_if_nonfinite=True))
            actor_opt.step()

            # Critic MSE step (independent network + optimizer)
            critic_opt.zero_grad(set_to_none=True)
            pred_v = critic(batch, ctxs)
            critic_loss = (pred_v - ret_t).square().mean()
            if not torch.isfinite(critic_loss):
                raise RuntimeError("Non-finite combat critic loss")
            critic_loss.backward()
            cgn = float(torch.nn.utils.clip_grad_norm_(critic.parameters(), cfg.max_grad_norm, error_if_nonfinite=True))
            critic_opt.step()

            with torch.no_grad():
                approx_kl = float(((ratio - 1.0) - log_ratio).mean().item())
                clip_frac = float(((ratio - 1.0).abs() > cfg.clip_eps).float().mean().item())
            kls.append(approx_kl)
            clip_fracs.append(clip_frac)
            entropies.append(float(ent.mean().item()))
            a_gnorms.append(agn)
            c_gnorms.append(cgn)
            a_clips.append(float(agn > cfg.max_grad_norm))
            c_clips.append(float(cgn > cfg.max_grad_norm))

    # Post-update (in-batch) critic R² to distinguish underfitting from out-of-batch generalization gaps.
    critic.eval()
    post_values = np.empty(n, dtype=np.float32)
    with torch.no_grad():
        for start in range(0, n, cfg.eval_batch_size):
            end = min(n, start + cfg.eval_batch_size)
            batch, _, ctxs, _ = pack_combat_samples(samples[start:end])
            post_values[start:end] = critic(batch, ctxs).cpu().numpy()
    post_mse, post_r2 = _critic_r2(post_values, returns)

    return {
        "combat/decisions": float(n),
        "combat/critic_mse": mse,
        "combat/critic_r2": r2,
        "combat/critic_mse_post": post_mse,
        "combat/critic_r2_post": post_r2,
        "combat/value_mean": float(old_values.mean()),
        "combat/value_std": float(old_values.std()),
        "combat/return_mean": float(returns.mean()),
        "combat/approx_kl": float(np.mean(kls)) if kls else 0.0,
        "combat/clip_fraction": float(np.mean(clip_fracs)) if clip_fracs else 0.0,
        "combat/entropy": float(np.mean(entropies)) if entropies else 0.0,
        "combat/actor_grad_norm": float(np.mean(a_gnorms)) if a_gnorms else 0.0,
        "combat/critic_grad_norm": float(np.mean(c_gnorms)) if c_gnorms else 0.0,
        "combat/actor_clip_rate": float(np.mean(a_clips)) if a_clips else 0.0,
        "combat/critic_clip_rate": float(np.mean(c_clips)) if c_clips else 0.0,
        "combat/epoch0_max_lp_err": max_lp_err,
    }


def _update_macro(
    samples: list[MacroInput],
    actions: np.ndarray,
    old_log_probs: np.ndarray,
    returns: np.ndarray,
    actor: MacroActor,
    critic: MacroCritic,
    actor_opt: torch.optim.Optimizer,
    critic_opt: torch.optim.Optimizer,
    cfg: PPOConfig,
    rng: np.random.Generator,
    device: torch.device,
) -> dict[str, float]:
    n = len(samples)
    if n == 0:
        return {"macro/decisions": 0.0}

    actor.eval()
    critic.eval()
    old_values = np.empty(n, dtype=np.float32)
    max_lp_err = 0.0
    with torch.no_grad():
        for start in range(0, n, cfg.eval_batch_size):
            end = min(n, start + cfg.eval_batch_size)
            mbatch = pack_macro_inputs(samples[start:end], device)
            vals = critic(mbatch)
            old_values[start:end] = vals.cpu().numpy()
            lp_now, _ = actor.evaluate(mbatch, actions[start:end].tolist())
            err = float((lp_now.cpu().numpy() - old_log_probs[start:end]).__abs__().max())
            if err > max_lp_err:
                max_lp_err = err
    if max_lp_err > RATIO_CHECK_ATOL:
        raise RuntimeError(f"Macro epoch-0 log-prob mismatch: max |Δlp| = {max_lp_err:.6f} > {RATIO_CHECK_ATOL}")

    mse, r2 = _critic_r2(old_values, returns)
    advantages = (returns - old_values).astype(np.float32)

    actor.train()
    critic.train()
    kls: list[float] = []
    clip_fracs: list[float] = []
    entropies: list[float] = []
    a_gnorms: list[float] = []
    c_gnorms: list[float] = []
    a_clips: list[float] = []
    c_clips: list[float] = []

    for _ in range(cfg.epochs):
        perm = rng.permutation(n)
        for start in range(0, n, cfg.minibatch_size):
            idx = perm[start : start + cfg.minibatch_size]
            if len(idx) < 2:
                continue
            mbatch = pack_macro_inputs([samples[int(i)] for i in idx], device)
            mb_actions = actions[idx].tolist()
            old_lp_t = torch.from_numpy(old_log_probs[idx]).to(device)
            ret_t = torch.from_numpy(returns[idx]).to(device)
            adv_t = torch.from_numpy(advantages[idx]).to(device)
            adv_norm = (adv_t - adv_t.mean()) / (adv_t.std(unbiased=False) + 1e-8)

            actor_opt.zero_grad(set_to_none=True)
            new_lp, ent = actor.evaluate(mbatch, mb_actions)
            log_ratio = new_lp - old_lp_t
            ratio = log_ratio.exp()
            surr1 = ratio * adv_norm
            surr2 = torch.clamp(ratio, 1.0 - cfg.clip_eps, 1.0 + cfg.clip_eps) * adv_norm
            actor_loss = (
                -torch.minimum(surr1, surr2).mean()
                - cfg.effective_macro_entropy_coef * ent.mean()
            )
            if not torch.isfinite(actor_loss):
                raise RuntimeError("Non-finite macro actor loss")
            actor_loss.backward()
            agn = float(torch.nn.utils.clip_grad_norm_(actor.parameters(), cfg.max_grad_norm, error_if_nonfinite=True))
            actor_opt.step()

            critic_opt.zero_grad(set_to_none=True)
            pred_v = critic(mbatch)
            critic_loss = (pred_v - ret_t).square().mean()
            if not torch.isfinite(critic_loss):
                raise RuntimeError("Non-finite macro critic loss")
            critic_loss.backward()
            cgn = float(torch.nn.utils.clip_grad_norm_(critic.parameters(), cfg.max_grad_norm, error_if_nonfinite=True))
            critic_opt.step()

            with torch.no_grad():
                approx_kl = float(((ratio - 1.0) - log_ratio).mean().item())
                clip_frac = float(((ratio - 1.0).abs() > cfg.clip_eps).float().mean().item())
            kls.append(approx_kl)
            clip_fracs.append(clip_frac)
            entropies.append(float(ent.mean().item()))
            a_gnorms.append(agn)
            c_gnorms.append(cgn)
            a_clips.append(float(agn > cfg.max_grad_norm))
            c_clips.append(float(cgn > cfg.max_grad_norm))

    critic.eval()
    post_values = np.empty(n, dtype=np.float32)
    with torch.no_grad():
        for start in range(0, n, cfg.eval_batch_size):
            end = min(n, start + cfg.eval_batch_size)
            mbatch = pack_macro_inputs(samples[start:end], device)
            post_values[start:end] = critic(mbatch).cpu().numpy()
    post_mse, post_r2 = _critic_r2(post_values, returns)

    return {
        "macro/decisions": float(n),
        "macro/critic_mse": mse,
        "macro/critic_r2": r2,
        "macro/critic_mse_post": post_mse,
        "macro/critic_r2_post": post_r2,
        "macro/value_mean": float(old_values.mean()),
        "macro/value_std": float(old_values.std()),
        "macro/return_mean": float(returns.mean()),
        "macro/approx_kl": float(np.mean(kls)) if kls else 0.0,
        "macro/clip_fraction": float(np.mean(clip_fracs)) if clip_fracs else 0.0,
        "macro/entropy": float(np.mean(entropies)) if entropies else 0.0,
        "macro/actor_grad_norm": float(np.mean(a_gnorms)) if a_gnorms else 0.0,
        "macro/critic_grad_norm": float(np.mean(c_gnorms)) if c_gnorms else 0.0,
        "macro/actor_clip_rate": float(np.mean(a_clips)) if a_clips else 0.0,
        "macro/critic_clip_rate": float(np.mean(c_clips)) if c_clips else 0.0,
        "macro/epoch0_max_lp_err": max_lp_err,
    }


def ppo_update(
    episodes: list[EpisodeResult],
    combat_actor: CombatActor,
    combat_critic: CombatCritic,
    macro_actor: MacroActor,
    macro_critic: MacroCritic,
    combat_actor_opt: torch.optim.Optimizer,
    combat_critic_opt: torch.optim.Optimizer,
    macro_actor_opt: torch.optim.Optimizer,
    macro_critic_opt: torch.optim.Optimizer,
    cfg: PPOConfig,
    rng: np.random.Generator,
    device: torch.device,
) -> dict[str, float]:
    """Run causal MC return-to-go + PPO updates on all combat and macro steps of a complete batch."""
    if not episodes or any(ep.total_reward is None for ep in episodes):
        raise ValueError("Whole-batch quarantine violated: incomplete/errored episode passed to ppo_update")

    combat_rets, macro_rets = compute_mc_returns(episodes)
    c_samples: list[CombatSample] = []
    c_actions: list[int] = []
    c_lps: list[float] = []
    m_samples: list[MacroInput] = []
    m_actions: list[int] = []
    m_lps: list[float] = []
    for ep in episodes:
        for step in ep.steps:
            if step.owner == "combat":
                assert isinstance(step.sample, CombatSample)
                c_samples.append(step.sample)
                c_actions.append(step.action)
                c_lps.append(step.log_prob)
            else:
                assert isinstance(step.sample, MacroInput)
                m_samples.append(step.sample)
                m_actions.append(step.action)
                m_lps.append(step.log_prob)

    c_metrics = _update_combat(
        c_samples,
        np.asarray(c_actions, dtype=np.int64),
        np.asarray(c_lps, dtype=np.float32),
        np.asarray(combat_rets, dtype=np.float32),
        combat_actor,
        combat_critic,
        combat_actor_opt,
        combat_critic_opt,
        cfg,
        rng,
        device,
    )
    m_metrics = _update_macro(
        m_samples,
        np.asarray(m_actions, dtype=np.int64),
        np.asarray(m_lps, dtype=np.float32),
        np.asarray(macro_rets, dtype=np.float32),
        macro_actor,
        macro_critic,
        macro_actor_opt,
        macro_critic_opt,
        cfg,
        rng,
        device,
    )
    return {**c_metrics, **m_metrics}
