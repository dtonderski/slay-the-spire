"""Undiscounted unified cross-domain GAE + HL-Gauss PPO updates (FP32 or encoder-only FP16)."""

from collections.abc import Callable
from dataclasses import dataclass
from typing import Any, Literal

import numpy as np
import torch
from torch import Tensor, nn

from collector import CollectedBatch
from combat_encoder import merge_combat_batches
from macro_encoder import merge_macro_batches
from models import CombatActor, CombatCritic, MacroActor, MacroCritic

RATIO_CHECK_ATOL = 1e-3
GAE_LAMBDA = 0.99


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
    gae_lambda: float = GAE_LAMBDA
    max_grad_norm: float = 0.5
    eval_batch_size: int = 512
    precision: Literal["fp32", "fp16"] = "fp32"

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


def compute_unified_gae(
    step_rewards: np.ndarray,
    step_dones: np.ndarray,
    step_is_macro: np.ndarray,
    combat_values: np.ndarray,
    macro_values: np.ndarray,
    *,
    gae_lambda: float = 1.0,
) -> tuple[np.ndarray, np.ndarray, np.ndarray, np.ndarray]:
    """Undiscounted (gamma=1) cross-domain GAE over the unified chronological step stream.

    Bridges combat <-> macro transitions via each step's own critic value V(s_t), with
    terminal bootstrap V_T = 0 on every episode boundary (`step_dones[t] == True`).
    When `gae_lambda == 1.0`, telescopes exactly to MC returns G_t and A_t = G_t - V(s_t).
    Returns `(combat_adv, combat_td_returns, macro_adv, macro_td_returns)` in float32.
    """
    if not (0.0 <= gae_lambda <= 1.0):
        raise ValueError(f"gae_lambda must be in [0, 1], got {gae_lambda}")
    n = len(step_rewards)
    if len(step_dones) != n or len(step_is_macro) != n:
        raise ValueError("Unified step arrays must have identical lengths")
    if n == 0:
        empty = np.empty(0, dtype=np.float32)
        if len(combat_values) != 0 or len(macro_values) != 0:
            raise ValueError("Non-empty domain values for empty step stream")
        return empty, empty, empty, empty
    if not bool(step_dones[-1]):
        raise ValueError("Unified GAE requires complete terminal episodes (last step_done must be True)")

    m_mask = np.asarray(step_is_macro, dtype=np.bool_)
    c_mask = ~m_mask
    if int(c_mask.sum()) != len(combat_values) or int(m_mask.sum()) != len(macro_values):
        raise ValueError(
            f"Unified step count mismatch: mask combat={int(c_mask.sum())} vs {len(combat_values)}, "
            f"macro={int(m_mask.sum())} vs {len(macro_values)}"
        )

    values = np.empty(n, dtype=np.float64)
    if len(combat_values) > 0:
        values[c_mask] = combat_values
    if len(macro_values) > 0:
        values[m_mask] = macro_values
    rewards = np.asarray(step_rewards, dtype=np.float64)
    if not (np.all(np.isfinite(values)) and np.all(np.isfinite(rewards))):
        raise ValueError("Non-finite values or rewards passed to compute_unified_gae")

    adv = np.empty(n, dtype=np.float64)
    next_v = 0.0
    gae = 0.0
    lam = float(gae_lambda)
    dones_list = step_dones.tolist()
    rew_list = rewards.tolist()
    val_list = values.tolist()
    for t in range(n - 1, -1, -1):
        if dones_list[t]:
            next_v = 0.0
            gae = 0.0
        v_t = val_list[t]
        delta = rew_list[t] + next_v - v_t
        gae = delta + lam * gae
        adv[t] = gae
        next_v = v_t

    td_returns = values + adv
    return (
        adv[c_mask].astype(np.float32),
        td_returns[c_mask].astype(np.float32),
        adv[m_mask].astype(np.float32),
        td_returns[m_mask].astype(np.float32),
    )


def _eval_domain_baseline(
    prefix: str,
    full_batch: Any,
    actions: np.ndarray,
    old_log_probs: np.ndarray,
    actor: nn.Module,
    critic: nn.Module,
    actor_eval: Callable[[Any, Tensor, bool], tuple[Tensor, Tensor]],
    critic_eval: Callable[[Any, bool], Tensor],
    cfg: PPOConfig,
    device: torch.device,
) -> tuple[np.ndarray, float, float, float, np.ndarray, Tensor, Tensor, Tensor]:
    """Freeze pre-update V(s), validate action eligibility, and check epoch-0 PPO log-prob invariant."""
    n = full_batch.bsize
    actions_gpu = torch.from_numpy(actions).to(device)
    old_lp_gpu = torch.from_numpy(old_log_probs).to(device)
    eval_order = np.argsort(full_batch.total_lens, kind="mergesort")
    eval_order_gpu = torch.from_numpy(eval_order).to(device)

    # Validate chosen action eligibility across the full batch in one GPU reduction (zero inner-loop syncs).
    act_idx = actions_gpu.unsqueeze(1)
    if prefix == "macro":
        all_valid = bool(
            (full_batch.smith_mask.gather(1, act_idx) | full_batch.other_mask.gather(1, act_idx)).all().item()
        )
        if not all_valid:
            raise ValueError("Chosen macro action is ineligible")
    elif prefix == "combat":
        all_valid = bool(full_batch.cand_valid.gather(1, act_idx).all().item())
        if not all_valid:
            raise ValueError("Chosen combat action is ineligible")

    actor.eval()
    critic.eval()
    old_values_gpu = torch.empty(n, dtype=torch.float32, device=device)
    max_lp_err_gpu = torch.zeros((), dtype=torch.float32, device=device)
    with torch.no_grad():
        for start in range(0, n, cfg.eval_batch_size):
            end = start + cfg.eval_batch_size
            idx = eval_order[start:end]
            idx_gpu = eval_order_gpu[start:end]
            mbatch = full_batch.index_select(idx, idx_gpu)
            v_pred = critic_eval(mbatch, False)
            old_values_gpu.scatter_(0, idx_gpu, v_pred)
            lp_now, _ = actor_eval(mbatch, actions_gpu.index_select(0, idx_gpu), False)
            batch_err = (lp_now - old_lp_gpu.index_select(0, idx_gpu)).abs().max()
            max_lp_err_gpu = torch.maximum(max_lp_err_gpu, batch_err)
    old_values = old_values_gpu.cpu().numpy()
    max_lp_err = float(max_lp_err_gpu.item())
    if not bool(np.all(np.isfinite(old_values))):
        raise ValueError(f"Non-finite {prefix} critic output")
    if not np.isfinite(max_lp_err) or max_lp_err > RATIO_CHECK_ATOL:
        raise RuntimeError(f"{prefix.title()} epoch-0 log-prob mismatch: max |Δlp| = {max_lp_err:.6f} > {RATIO_CHECK_ATOL}")

    # When FP16 encoder autocast is active, also measure actual FP16 vs rollout log-prob drift at epoch 0.
    fp16_max_lp_err = 0.0
    fp16_mean_lp_err = 0.0
    if cfg.precision == "fp16" and device.type == "cuda":
        bb = getattr(actor, "backbone", None)
        if bb is not None and hasattr(bb, "set_amp_dtype"):
            fp16_max_gpu = torch.zeros((), dtype=torch.float32, device=device)
            fp16_sum_gpu = torch.zeros((), dtype=torch.float32, device=device)
            bb.set_amp_dtype(torch.float16, allow_eval=True)
            try:
                with torch.no_grad():
                    for start in range(0, n, cfg.eval_batch_size):
                        end = start + cfg.eval_batch_size
                        idx = eval_order[start:end]
                        idx_gpu = eval_order_gpu[start:end]
                        mbatch = full_batch.index_select(idx, idx_gpu)
                        lp_fp16, _ = actor_eval(mbatch, actions_gpu.index_select(0, idx_gpu), False)
                        diff = (lp_fp16 - old_lp_gpu.index_select(0, idx_gpu)).abs()
                        fp16_max_gpu = torch.maximum(fp16_max_gpu, diff.max())
                        fp16_sum_gpu = fp16_sum_gpu + diff.sum()
            finally:
                bb.set_amp_dtype(None)
            fp16_max_lp_err = float(fp16_max_gpu.item())
            fp16_mean_lp_err = float((fp16_sum_gpu / float(n)).item())
            if not np.isfinite(fp16_max_lp_err):
                raise RuntimeError(f"Non-finite {prefix} FP16 epoch-0 log-prob error")

    return old_values, max_lp_err, fp16_max_lp_err, fp16_mean_lp_err, eval_order, eval_order_gpu, actions_gpu, old_lp_gpu


def _update_domain(
    prefix: str,
    full_batch: Any,
    actions_gpu: Tensor,
    old_lp_gpu: Tensor,
    eval_order: np.ndarray,
    eval_order_gpu: Tensor,
    old_values: np.ndarray,
    max_lp_err: float,
    fp16_max_lp_err: float,
    fp16_mean_lp_err: float,
    advantages: np.ndarray,
    target_returns: np.ndarray,
    mc_returns: np.ndarray,
    actor: nn.Module,
    critic: nn.Module,
    actor_opt: torch.optim.Optimizer,
    critic_opt: torch.optim.Optimizer | None,
    actor_eval: Callable[[Any, Tensor, bool], tuple[Tensor, Tensor]],
    critic_eval: Callable[[Any, bool], Tensor],
    critic_loss_eval: Callable[[Any, Tensor, bool], Tensor],
    entropy_coef: float,
    cfg: PPOConfig,
    rng: np.random.Generator,
    device: torch.device,
) -> dict[str, float]:
    n = full_batch.bsize
    if n == 0:
        return {f"{prefix}/decisions": 0.0}
    use_fp16 = cfg.precision == "fp16" and device.type == "cuda"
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

    target_returns_gpu = torch.from_numpy(target_returns).to(device)
    advantages_gpu = torch.from_numpy(advantages).to(device)
    tok_lens: np.ndarray = full_batch.total_lens

    mse, r2 = _critic_r2(old_values, mc_returns)
    _, target_r2 = _critic_r2(old_values, target_returns)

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
    scaler_overflows = 0

    actor_scaler = torch.amp.GradScaler("cuda", init_scale=4096.0) if use_fp16 else None
    critic_scaler = torch.amp.GradScaler("cuda", init_scale=4096.0) if (use_fp16 and not shared_opt) else None

    if use_fp16:
        for mod in (actor, critic):
            bb = getattr(mod, "backbone", None)
            if bb is not None and hasattr(bb, "set_amp_dtype"):
                bb.set_amp_dtype(torch.float16)

    try:
        for epoch in range(total_epochs):
            do_actor = epoch < cfg.epochs and not actor_stopped
            do_critic = epoch < critic_epochs
            if not do_actor and not do_critic:
                break
            if do_actor:
                actor_epochs_run += 1
            epoch_kls_t: list[Tensor] = []
            perm = rng.permutation(n)
            sorted_perm = np.empty_like(perm)
            mb_slices: list[tuple[np.ndarray, int, int, tuple[tuple[int, int], ...]]] = []
            for start in range(0, n, cfg.minibatch_size):
                end = min(start + cfg.minibatch_size, n)
                idx = perm[start:end]
                mb_n = len(idx)
                if mb_n < 2:
                    sorted_perm[start:end] = idx
                    continue
                if mb_n >= 128:
                    idx_s = idx[np.argsort(tok_lens[idx], kind="mergesort")]
                    cut = (mb_n * 3) // 4
                    sub_ranges: tuple[tuple[int, int], ...] = ((0, cut), (cut, mb_n))
                else:
                    idx_s = idx
                    sub_ranges = ((0, mb_n),)
                sorted_perm[start:end] = idx_s
                mb_slices.append((idx_s, start, end, sub_ranges))
            sorted_perm_gpu = torch.from_numpy(sorted_perm).to(device)

            for idx_s, start, end, sub_ranges in mb_slices:
                mb_n = end - start
                idx_all_gpu = sorted_perm_gpu[start:end]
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
                    mbatch = full_batch.index_select(idx_s[s0:s1], sub_gpu)
                    if do_actor:
                        act_t = actions_gpu.index_select(0, sub_gpu)
                        old_lp_t = old_lp_gpu.index_select(0, sub_gpu)
                        adv_norm = adv_norm_all[s0:s1]

                        new_lp, ent = actor_eval(mbatch, act_t, False)
                        log_ratio = new_lp - old_lp_t
                        ratio = log_ratio.exp()
                        surr1 = ratio * adv_norm
                        surr2 = torch.clamp(ratio, 1.0 - cfg.clip_eps, 1.0 + cfg.clip_eps) * adv_norm
                        a_loss = (-torch.minimum(surr1, surr2).sum() - entropy_coef * ent.sum()) * inv_n
                        if actor_scaler is not None:
                            actor_scaler.scale(a_loss).backward()
                        else:
                            a_loss.backward()

                        with torch.no_grad():
                            kl_acc = kl_acc + ((ratio - 1.0) - log_ratio).sum() * inv_n
                            clip_acc = clip_acc + ((ratio - 1.0).abs() > cfg.clip_eps).float().sum() * inv_n
                            ent_acc = ent_acc + ent.sum() * inv_n

                    if do_critic:
                        ret_t = target_returns_gpu.index_select(0, sub_gpu)
                        c_loss = critic_loss_eval(mbatch, ret_t, False).sum() * v_scale
                        active_c_scaler = actor_scaler if shared_opt else critic_scaler
                        if active_c_scaler is not None:
                            active_c_scaler.scale(c_loss).backward()
                        else:
                            c_loss.backward()

                if shared_opt:
                    if actor_scaler is not None:
                        old_sc = actor_scaler.get_scale()
                        actor_scaler.unscale_(actor_opt)
                        gn = torch.nn.utils.clip_grad_norm_(shared_params, cfg.max_grad_norm, error_if_nonfinite=False)
                        actor_scaler.step(actor_opt)
                        actor_scaler.update()
                        if actor_scaler.get_scale() < old_sc:
                            scaler_overflows += 1
                    else:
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
                        if actor_scaler is not None:
                            old_sc = actor_scaler.get_scale()
                            actor_scaler.unscale_(actor_opt)
                            agn = torch.nn.utils.clip_grad_norm_(actor.parameters(), cfg.max_grad_norm, error_if_nonfinite=False)
                            actor_scaler.step(actor_opt)
                            actor_scaler.update()
                            if actor_scaler.get_scale() < old_sc:
                                scaler_overflows += 1
                        else:
                            agn = torch.nn.utils.clip_grad_norm_(actor.parameters(), cfg.max_grad_norm, error_if_nonfinite=True)
                            actor_opt.step()
                        kls_t.append(kl_acc)
                        epoch_kls_t.append(kl_acc)
                        clip_fracs_t.append(clip_acc)
                        entropies_t.append(ent_acc)
                        a_gnorms_t.append(agn)
                    if do_critic:
                        assert critic_opt is not None
                        if critic_scaler is not None:
                            old_sc = critic_scaler.get_scale()
                            critic_scaler.unscale_(critic_opt)
                            cgn = torch.nn.utils.clip_grad_norm_(critic.parameters(), cfg.max_grad_norm, error_if_nonfinite=False)
                            critic_scaler.step(critic_opt)
                            critic_scaler.update()
                            if critic_scaler.get_scale() < old_sc:
                                scaler_overflows += 1
                        else:
                            cgn = torch.nn.utils.clip_grad_norm_(critic.parameters(), cfg.max_grad_norm, error_if_nonfinite=True)
                            critic_opt.step()
                        c_gnorms_t.append(cgn)

            if do_actor and cfg.target_kl is not None and epoch_kls_t:
                if float(torch.stack(epoch_kls_t).mean().item()) > cfg.target_kl:
                    actor_stopped = True
    finally:
        if use_fp16:
            for mod in (actor, critic):
                bb = getattr(mod, "backbone", None)
                if bb is not None and hasattr(bb, "set_amp_dtype"):
                    bb.set_amp_dtype(None)

    # Post-update (in-batch) critic R² against true MC returns and TD(lambda) targets.
    critic.eval()
    post_values_gpu = torch.empty(n, dtype=torch.float32, device=device)
    with torch.no_grad():
        for start in range(0, n, cfg.eval_batch_size):
            end = start + cfg.eval_batch_size
            idx = eval_order[start:end]
            idx_gpu = eval_order_gpu[start:end]
            post_values_gpu.scatter_(0, idx_gpu, critic_eval(full_batch.index_select(idx, idx_gpu), False))
    post_values = post_values_gpu.cpu().numpy()
    if not bool(np.all(np.isfinite(post_values))):
        raise ValueError(f"Non-finite post-update {prefix} critic output")
    post_mse, post_r2 = _critic_r2(post_values, mc_returns)
    _, post_target_r2 = _critic_r2(post_values, target_returns)

    if kls_t:
        a_gn = torch.stack(a_gnorms_t)
        a_gn_fin = a_gn[torch.isfinite(a_gn)]
        a_stats = (
            float(torch.stack(kls_t).mean().item()),
            float(torch.stack(clip_fracs_t).mean().item()),
            float(torch.stack(entropies_t).mean().item()),
            float(a_gn_fin.mean().item()) if a_gn_fin.numel() else 0.0,
            float((a_gn_fin > cfg.max_grad_norm).float().mean().item()) if a_gn_fin.numel() else 0.0,
        )
    else:
        a_stats = (0.0,) * 5
    if c_gnorms_t:
        c_gn = torch.stack(c_gnorms_t)
        c_gn_fin = c_gn[torch.isfinite(c_gn)]
        c_stats = (
            float(c_gn_fin.mean().item()) if c_gn_fin.numel() else 0.0,
            float((c_gn_fin > cfg.max_grad_norm).float().mean().item()) if c_gn_fin.numel() else 0.0,
        )
    else:
        c_stats = (0.0, 0.0)

    return {
        f"{prefix}/decisions": float(n),
        f"{prefix}/critic_mse": mse,
        f"{prefix}/critic_r2": r2,
        f"{prefix}/critic_mse_post": post_mse,
        f"{prefix}/critic_r2_post": post_r2,
        f"{prefix}/critic_target_r2": target_r2,
        f"{prefix}/critic_target_r2_post": post_target_r2,
        f"{prefix}/adv_std": float(advantages.std()),
        f"{prefix}/value_mean": float(old_values.mean()),
        f"{prefix}/value_std": float(old_values.std()),
        f"{prefix}/return_mean": float(mc_returns.mean()),
        f"{prefix}/approx_kl": a_stats[0],
        f"{prefix}/clip_fraction": a_stats[1],
        f"{prefix}/entropy": a_stats[2],
        f"{prefix}/actor_grad_norm": a_stats[3],
        f"{prefix}/critic_grad_norm": c_stats[0],
        f"{prefix}/actor_clip_rate": a_stats[4],
        f"{prefix}/critic_clip_rate": c_stats[1],
        f"{prefix}/actor_epochs_run": float(actor_epochs_run),
        f"{prefix}/epoch0_max_lp_err": max_lp_err,
        f"{prefix}/fp16_epoch0_max_lp_err": fp16_max_lp_err,
        f"{prefix}/fp16_epoch0_mean_lp_err": fp16_mean_lp_err,
        f"{prefix}/scaler_overflows": float(scaler_overflows),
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
    """Run unified cross-domain GAE + PPO updates on all combat and macro steps of a complete batch."""
    if not batch.episodes or any(ep.total_reward is None for ep in batch.episodes):
        raise ValueError("Whole-batch quarantine violated: incomplete/errored episode passed to ppo_update")
    c_full = merge_combat_batches(batch.combat_chunks, device) if batch.combat_chunks else None
    m_full = merge_macro_batches(batch.macro_chunks, device) if batch.macro_chunks else None

    c_actor_eval = lambda b, a, chk: combat_actor.evaluate(b, a, check_finite=chk)
    c_critic_eval = lambda b, chk: combat_critic(b, check_finite=chk)
    c_critic_loss_eval = lambda b, t, chk: combat_critic.value_loss(b, t, check_finite=chk)
    m_actor_eval = lambda b, a, chk: macro_actor.evaluate(b, a, check_valid=chk, check_finite=chk)
    m_critic_eval = lambda b, chk: macro_critic(b, check_finite=chk)
    m_critic_loss_eval = lambda b, t, chk: macro_critic.value_loss(b, t, check_finite=chk)

    # 1. Freeze both critics' pre-update V(s), validate actions, and check epoch-0 ratios BEFORE any optimizer step.
    if c_full is not None:
        (
            c_old_v,
            c_lp_err,
            c_fp16_max_err,
            c_fp16_mean_err,
            c_eval_order,
            c_eval_order_gpu,
            c_act_gpu,
            c_old_lp_gpu,
        ) = _eval_domain_baseline(
            "combat",
            c_full,
            batch.combat_actions,
            batch.combat_log_probs,
            combat_actor,
            combat_critic,
            c_actor_eval,
            c_critic_eval,
            cfg,
            device,
        )
    else:
        c_old_v = np.empty(0, dtype=np.float32)

    if m_full is not None:
        (
            m_old_v,
            m_lp_err,
            m_fp16_max_err,
            m_fp16_mean_err,
            m_eval_order,
            m_eval_order_gpu,
            m_act_gpu,
            m_old_lp_gpu,
        ) = _eval_domain_baseline(
            "macro",
            m_full,
            batch.macro_actions,
            batch.macro_log_probs,
            macro_actor,
            macro_critic,
            m_actor_eval,
            m_critic_eval,
            cfg,
            device,
        )
    else:
        m_old_v = np.empty(0, dtype=np.float32)

    # 2. Compute frozen unified cross-domain GAE (gamma=1, lambda=cfg.gae_lambda).
    c_adv, c_td_ret, m_adv, m_td_ret = compute_unified_gae(
        batch.step_rewards,
        batch.step_dones,
        batch.step_is_macro,
        c_old_v,
        m_old_v,
        gae_lambda=cfg.gae_lambda,
    )

    # 3. Run PPO epochs on each domain using the frozen advantages and TD(lambda) targets.
    c_metrics = (
        _update_domain(
            "combat",
            c_full,
            c_act_gpu,
            c_old_lp_gpu,
            c_eval_order,
            c_eval_order_gpu,
            c_old_v,
            c_lp_err,
            c_fp16_max_err,
            c_fp16_mean_err,
            c_adv,
            c_td_ret,
            batch.combat_returns,
            combat_actor,
            combat_critic,
            combat_actor_opt,
            combat_critic_opt,
            c_actor_eval,
            c_critic_eval,
            c_critic_loss_eval,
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
            m_act_gpu,
            m_old_lp_gpu,
            m_eval_order,
            m_eval_order_gpu,
            m_old_v,
            m_lp_err,
            m_fp16_max_err,
            m_fp16_mean_err,
            m_adv,
            m_td_ret,
            batch.macro_returns,
            macro_actor,
            macro_critic,
            macro_actor_opt,
            macro_critic_opt,
            m_actor_eval,
            m_critic_eval,
            m_critic_loss_eval,
            cfg.effective_macro_entropy_coef,
            cfg,
            rng,
            device,
        )
        if m_full is not None
        else {"macro/decisions": 0.0}
    )
    return {**c_metrics, **m_metrics}
