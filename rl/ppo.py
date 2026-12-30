"""Monte Carlo causal return-to-go + strict FP32 PPO updates for four independent networks."""

from collections.abc import Callable
from dataclasses import dataclass
from typing import Any

import numpy as np
import torch
from torch import Tensor, nn

from collector import CollectedBatch
from combat_encoder import merge_combat_batches
from macro_encoder import merge_macro_batches
from models import CombatActor, CombatCritic, MacroActor, MacroCritic

RATIO_CHECK_ATOL = 1e-3


@dataclass
class PPOConfig:
    epochs: int = 4
    critic_epochs: int | None = None
    minibatch_size: int = 512
    clip_eps: float = 0.2
    entropy_coef: float = 0.01
    macro_entropy_coef: float | None = None
    target_kl: float | None = None
    vf_coef: float = 0.5
    max_grad_norm: float = 0.5
    eval_batch_size: int = 512

    @property
    def effective_macro_entropy_coef(self) -> float:
        return self.entropy_coef if self.macro_entropy_coef is None else self.macro_entropy_coef

    @property
    def effective_critic_epochs(self) -> int:
        return self.epochs if self.critic_epochs is None else self.critic_epochs


def _critic_r2(values: np.ndarray, returns: np.ndarray) -> tuple[float, float]:
    mse = float(np.mean((values - returns) ** 2))
    var = float(np.var(returns))
    return mse, (1.0 - mse / var if var > 1e-12 else float("nan"))


def _update_domain(
    prefix: str,
    full_batch: Any,
    actions: np.ndarray,
    old_log_probs: np.ndarray,
    returns: np.ndarray,
    actor: nn.Module,
    critic: nn.Module,
    actor_opt: torch.optim.Optimizer,
    critic_opt: torch.optim.Optimizer | None,
    actor_eval: Callable[[Any, Tensor, bool], tuple[Tensor, Tensor]],
    critic_eval: Callable[[Any, bool], Tensor],
    entropy_coef: float,
    cfg: PPOConfig,
    rng: np.random.Generator,
    device: torch.device,
) -> dict[str, float]:
    n = full_batch.bsize
    if n == 0:
        return {f"{prefix}/decisions": 0.0}
    shared_opt = critic_opt is None or critic_opt is actor_opt
    if shared_opt:
        seen_ids: set[int] = set()
        shared_params: list[nn.Parameter] = []
        for p in (*actor.parameters(), *critic.parameters()):
            if id(p) not in seen_ids:
                seen_ids.add(id(p))
                shared_params.append(p)
    else:
        shared_params = []

    actions_gpu = torch.from_numpy(actions).to(device)
    old_lp_gpu = torch.from_numpy(old_log_probs).to(device)
    returns_gpu = torch.from_numpy(returns).to(device)
    tok_lens: np.ndarray = full_batch.total_lens
    eval_order = np.argsort(tok_lens, kind="mergesort")

    # 1. Freeze critic baseline V(s) and verify epoch-0 PPO log-prob invariant (length-sorted eval).
    actor.eval()
    critic.eval()
    old_values = np.empty(n, dtype=np.float32)
    max_lp_err = 0.0
    with torch.no_grad():
        for start in range(0, n, cfg.eval_batch_size):
            idx = eval_order[start : start + cfg.eval_batch_size]
            idx_gpu = torch.from_numpy(idx).to(device)
            mbatch = full_batch.index_select(idx, idx_gpu)
            old_values[idx] = critic_eval(mbatch, True).cpu().numpy()
            lp_now, _ = actor_eval(mbatch, actions_gpu.index_select(0, idx_gpu), True)
            err = float((lp_now.cpu().numpy() - old_log_probs[idx]).__abs__().max())
            if err > max_lp_err:
                max_lp_err = err
    if max_lp_err > RATIO_CHECK_ATOL:
        raise RuntimeError(f"{prefix.title()} epoch-0 log-prob mismatch: max |Δlp| = {max_lp_err:.6f} > {RATIO_CHECK_ATOL}")

    mse, r2 = _critic_r2(old_values, returns)
    advantages_gpu = torch.from_numpy((returns - old_values).astype(np.float32)).to(device)

    actor.train()
    critic.train()
    kls_t: list[Tensor] = []
    clip_fracs_t: list[Tensor] = []
    entropies_t: list[Tensor] = []
    a_gnorms_t: list[Tensor] = []
    c_gnorms_t: list[Tensor] = []

    critic_epochs = cfg.effective_critic_epochs
    if cfg.epochs < 0 or critic_epochs < 0:
        raise ValueError("PPO epochs and critic_epochs must be non-negative")
    total_epochs = max(cfg.epochs, critic_epochs)
    actor_stopped = False
    actor_epochs_run = 0

    for epoch in range(total_epochs):
        do_actor = epoch < cfg.epochs and not actor_stopped
        do_critic = epoch < critic_epochs
        if not do_actor and not do_critic:
            break
        if do_actor:
            actor_epochs_run += 1
        epoch_kls_t: list[Tensor] = []
        perm = rng.permutation(n)
        for start in range(0, n, cfg.minibatch_size):
            idx = perm[start : start + cfg.minibatch_size]
            mb_n = len(idx)
            if mb_n < 2:
                continue
            # Normalize advantages over the full shuffled minibatch, then accumulate exact FP32
            # gradients across 2 length-sorted microbatches (75% short / 25% long) to cut padding.
            if mb_n >= 128:
                idx = idx[np.argsort(tok_lens[idx], kind="mergesort")]
                cut = (mb_n * 3) // 4
                sub_ranges: tuple[tuple[int, int], ...] = ((0, cut), (cut, mb_n))
            else:
                sub_ranges = ((0, mb_n),)
            idx_all_gpu = torch.from_numpy(idx).to(device)
            inv_n = 1.0 / float(mb_n)
            if do_actor:
                adv_all = advantages_gpu.index_select(0, idx_all_gpu)
                adv_norm_all = (adv_all - adv_all.mean()) / (adv_all.std(unbiased=False) + 1e-8)
                kl_acc = adv_all.new_zeros(())
                clip_acc = adv_all.new_zeros(())
                ent_acc = adv_all.new_zeros(())
            if shared_opt:
                actor_opt.zero_grad(set_to_none=True)
            else:
                if do_actor:
                    actor_opt.zero_grad(set_to_none=True)
                if do_critic:
                    assert critic_opt is not None
                    critic_opt.zero_grad(set_to_none=True)

            v_scale = (cfg.vf_coef * inv_n) if shared_opt else inv_n
            for s0, s1 in sub_ranges:
                sub_gpu = idx_all_gpu[s0:s1]
                mbatch = full_batch.index_select(idx[s0:s1], sub_gpu)
                if do_actor:
                    act_t = actions_gpu.index_select(0, sub_gpu)
                    old_lp_t = old_lp_gpu.index_select(0, sub_gpu)
                    adv_norm = adv_norm_all[s0:s1]

                    new_lp, ent = actor_eval(mbatch, act_t, False)
                    log_ratio = new_lp - old_lp_t
                    ratio = log_ratio.exp()
                    surr1 = ratio * adv_norm
                    surr2 = torch.clamp(ratio, 1.0 - cfg.clip_eps, 1.0 + cfg.clip_eps) * adv_norm
                    ((-torch.minimum(surr1, surr2).sum() - entropy_coef * ent.sum()) * inv_n).backward()

                    with torch.no_grad():
                        kl_acc = kl_acc + ((ratio - 1.0) - log_ratio).sum() * inv_n
                        clip_acc = clip_acc + ((ratio - 1.0).abs() > cfg.clip_eps).float().sum() * inv_n
                        ent_acc = ent_acc + ent.sum() * inv_n

                if do_critic:
                    ret_t = returns_gpu.index_select(0, sub_gpu)
                    pred_v = critic_eval(mbatch, False)
                    ((pred_v - ret_t).square().sum() * v_scale).backward()

            if shared_opt:
                gn = torch.nn.utils.clip_grad_norm_(shared_params, cfg.max_grad_norm, error_if_nonfinite=True)
                actor_opt.step()
                if do_actor:
                    kls_t.append(kl_acc)
                    epoch_kls_t.append(kl_acc)
                    clip_fracs_t.append(clip_acc)
                    entropies_t.append(ent_acc)
                    a_gnorms_t.append(gn)
                if do_critic:
                    c_gnorms_t.append(gn)
            else:
                if do_actor:
                    agn = torch.nn.utils.clip_grad_norm_(actor.parameters(), cfg.max_grad_norm, error_if_nonfinite=True)
                    actor_opt.step()
                    kls_t.append(kl_acc)
                    epoch_kls_t.append(kl_acc)
                    clip_fracs_t.append(clip_acc)
                    entropies_t.append(ent_acc)
                    a_gnorms_t.append(agn)
                if do_critic:
                    assert critic_opt is not None
                    cgn = torch.nn.utils.clip_grad_norm_(critic.parameters(), cfg.max_grad_norm, error_if_nonfinite=True)
                    critic_opt.step()
                    c_gnorms_t.append(cgn)

        if do_actor and cfg.target_kl is not None and epoch_kls_t:
            if float(torch.stack(epoch_kls_t).mean().item()) > cfg.target_kl:
                actor_stopped = True

    # Post-update (in-batch) critic R².
    critic.eval()
    post_values = np.empty(n, dtype=np.float32)
    with torch.no_grad():
        for start in range(0, n, cfg.eval_batch_size):
            idx = eval_order[start : start + cfg.eval_batch_size]
            idx_gpu = torch.from_numpy(idx).to(device)
            post_values[idx] = critic_eval(full_batch.index_select(idx, idx_gpu), True).cpu().numpy()
    post_mse, post_r2 = _critic_r2(post_values, returns)

    if kls_t:
        a_gn = torch.stack(a_gnorms_t)
        a_stats = (
            float(torch.stack(kls_t).mean().item()),
            float(torch.stack(clip_fracs_t).mean().item()),
            float(torch.stack(entropies_t).mean().item()),
            float(a_gn.mean().item()),
            float((a_gn > cfg.max_grad_norm).float().mean().item()),
        )
    else:
        a_stats = (0.0,) * 5
    if c_gnorms_t:
        c_gn = torch.stack(c_gnorms_t)
        c_stats = (
            float(c_gn.mean().item()),
            float((c_gn > cfg.max_grad_norm).float().mean().item()),
        )
    else:
        c_stats = (0.0, 0.0)

    return {
        f"{prefix}/decisions": float(n),
        f"{prefix}/critic_mse": mse,
        f"{prefix}/critic_r2": r2,
        f"{prefix}/critic_mse_post": post_mse,
        f"{prefix}/critic_r2_post": post_r2,
        f"{prefix}/value_mean": float(old_values.mean()),
        f"{prefix}/value_std": float(old_values.std()),
        f"{prefix}/return_mean": float(returns.mean()),
        f"{prefix}/approx_kl": a_stats[0],
        f"{prefix}/clip_fraction": a_stats[1],
        f"{prefix}/entropy": a_stats[2],
        f"{prefix}/actor_grad_norm": a_stats[3],
        f"{prefix}/critic_grad_norm": c_stats[0],
        f"{prefix}/actor_clip_rate": a_stats[4],
        f"{prefix}/critic_clip_rate": c_stats[1],
        f"{prefix}/actor_epochs_run": float(actor_epochs_run),
        f"{prefix}/epoch0_max_lp_err": max_lp_err,
    }


def ppo_update(
    batch: CollectedBatch,
    combat_actor: CombatActor,
    combat_critic: CombatCritic,
    macro_actor: MacroActor,
    macro_critic: MacroCritic,
    combat_actor_opt: torch.optim.Optimizer,
    combat_critic_opt: torch.optim.Optimizer | None,
    macro_actor_opt: torch.optim.Optimizer,
    macro_critic_opt: torch.optim.Optimizer | None,
    cfg: PPOConfig,
    rng: np.random.Generator,
    device: torch.device,
) -> dict[str, float]:
    """Run causal MC return-to-go + PPO updates on all combat and macro steps of a complete batch."""
    if not batch.episodes or any(ep.total_reward is None for ep in batch.episodes):
        raise ValueError("Whole-batch quarantine violated: incomplete/errored episode passed to ppo_update")
    c_full = merge_combat_batches(batch.combat_chunks, device) if batch.combat_chunks else None
    m_full = merge_macro_batches(batch.macro_chunks, device) if batch.macro_chunks else None

    c_metrics = (
        _update_domain(
            "combat",
            c_full,
            batch.combat_actions,
            batch.combat_log_probs,
            batch.combat_returns,
            combat_actor,
            combat_critic,
            combat_actor_opt,
            combat_critic_opt,
            lambda b, a, chk: combat_actor.evaluate(b, a, check_finite=chk),
            lambda b, chk: combat_critic(b, check_finite=chk),
            cfg.entropy_coef,
            cfg,
            rng,
            device,
        )
        if c_full is not None
        else {"combat/decisions": 0.0}
    )
    m_metrics = (
        _update_domain(
            "macro",
            m_full,
            batch.macro_actions,
            batch.macro_log_probs,
            batch.macro_returns,
            macro_actor,
            macro_critic,
            macro_actor_opt,
            macro_critic_opt,
            lambda b, a, chk: macro_actor.evaluate(b, a, check_valid=chk, check_finite=chk),
            lambda b, chk: macro_critic(b, check_finite=chk),
            cfg.effective_macro_entropy_coef,
            cfg,
            rng,
            device,
        )
        if m_full is not None
        else {"macro/decisions": 0.0}
    )
    return {**c_metrics, **m_metrics}
