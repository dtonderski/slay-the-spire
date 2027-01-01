"""Undiscounted unified cross-domain GAE + HL-Gauss PPO updates (FP32 or encoder-only FP16)."""

from collections.abc import Callable
from dataclasses import dataclass
import time
from typing import Any, Literal

import numpy as np
import torch
from torch import Tensor, nn

from collector import CollectedBatch
from combat_encoder import merge_combat_batches
from macro_encoder import merge_macro_batches
from models import CombatActor, CombatCritic, MacroActor, MacroCritic, unique_parameters

RATIO_CHECK_ATOL = 1e-3
GAE_LAMBDA = 0.99

GRAD_PROBE_PAIRS: tuple[tuple[str, str, str], ...] = (
    ("combat_policy", "combat_value", "combat_policy_vs_combat_value"),
    ("macro_policy", "macro_value", "macro_policy_vs_macro_value"),
    ("combat_policy", "macro_policy", "combat_policy_vs_macro_policy"),
    ("combat_value", "macro_value", "combat_value_vs_macro_value"),
    ("combat_policy", "macro_value", "combat_policy_vs_macro_value"),
    ("macro_policy", "combat_value", "macro_policy_vs_combat_value"),
)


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
) -> tuple[np.ndarray, float, float, float, np.ndarray, Tensor, Tensor, Tensor, dict[str, float]]:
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
    collect_combat_diag = prefix == "combat" and isinstance(actor, CombatActor)
    q_norm_sum = torch.zeros((), dtype=torch.float32, device=device)
    av_norm_sum = torch.zeros((), dtype=torch.float32, device=device)
    valid_act_sum = torch.zeros((), dtype=torch.float32, device=device)
    logit_sum = torch.zeros((), dtype=torch.float32, device=device)
    logit_sq_sum = torch.zeros((), dtype=torch.float32, device=device)
    logit_max_abs = torch.zeros((), dtype=torch.float32, device=device)
    spread_sum = torch.zeros((), dtype=torch.float32, device=device)
    with torch.no_grad():
        for start in range(0, n, cfg.eval_batch_size):
            end = start + cfg.eval_batch_size
            idx = eval_order[start:end]
            idx_gpu = eval_order_gpu[start:end]
            mbatch = full_batch.index_select(idx, idx_gpu)
            v_pred = critic_eval(mbatch, False)
            old_values_gpu.scatter_(0, idx_gpu, v_pred)
            if collect_combat_diag:
                assert isinstance(actor, CombatActor)
                lp_now, qn, avn, vc, ls, lsq, lmax, sp = actor.evaluate_with_diagnostics(
                    mbatch, actions_gpu.index_select(0, idx_gpu)
                )
                q_norm_sum = q_norm_sum + qn
                av_norm_sum = av_norm_sum + avn
                valid_act_sum = valid_act_sum + vc
                logit_sum = logit_sum + ls
                logit_sq_sum = logit_sq_sum + lsq
                logit_max_abs = torch.maximum(logit_max_abs, lmax)
                spread_sum = spread_sum + sp
            else:
                lp_now, _ = actor_eval(mbatch, actions_gpu.index_select(0, idx_gpu), False)
            batch_err = (lp_now - old_lp_gpu.index_select(0, idx_gpu)).abs().max()
            max_lp_err_gpu = torch.maximum(max_lp_err_gpu, batch_err)
    old_values = old_values_gpu.cpu().numpy()
    max_lp_err = float(max_lp_err_gpu.item())
    if not bool(np.all(np.isfinite(old_values))):
        raise ValueError(f"Non-finite {prefix} critic output")
    if not np.isfinite(max_lp_err) or max_lp_err > RATIO_CHECK_ATOL:
        raise RuntimeError(f"{prefix.title()} epoch-0 log-prob mismatch: max |Δlp| = {max_lp_err:.6f} > {RATIO_CHECK_ATOL}")

    diag_metrics: dict[str, float] = {}
    if collect_combat_diag and n > 0:
        vc_val = max(1.0, float(valid_act_sum.item()))
        l_mean = float(logit_sum.item()) / vc_val
        l_var = max(0.0, float(logit_sq_sum.item()) / vc_val - l_mean * l_mean)
        diag_metrics = {
            "combat/query_norm_mean": float(q_norm_sum.item()) / float(n),
            "combat/action_vec_norm_mean": float(av_norm_sum.item()) / vc_val,
            "combat/logit_std": float(l_var**0.5),
            "combat/logit_max_abs": float(logit_max_abs.item()),
            "combat/logit_spread_mean": float(spread_sum.item()) / float(n),
        }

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

    return (
        old_values,
        max_lp_err,
        fp16_max_lp_err,
        fp16_mean_lp_err,
        eval_order,
        eval_order_gpu,
        actions_gpu,
        old_lp_gpu,
        diag_metrics,
    )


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
    skipped_opt_steps = 0
    actor_opt_steps = 0
    critic_opt_steps = 0
    actor_examples = 0
    critic_examples = 0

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
                    if do_actor:
                        actor_examples += mb_n
                    if do_critic:
                        critic_examples += mb_n
                    if actor_scaler is not None:
                        old_sc = actor_scaler.get_scale()
                        actor_scaler.unscale_(actor_opt)
                        gn = torch.nn.utils.clip_grad_norm_(shared_params, cfg.max_grad_norm, error_if_nonfinite=False)
                        actor_scaler.step(actor_opt)
                        actor_scaler.update()
                        if actor_scaler.get_scale() < old_sc:
                            scaler_overflows += 1
                            skipped_opt_steps += 1
                        else:
                            if do_actor:
                                actor_opt_steps += 1
                            if do_critic:
                                critic_opt_steps += 1
                    else:
                        gn = torch.nn.utils.clip_grad_norm_(shared_params, cfg.max_grad_norm, error_if_nonfinite=True)
                        actor_opt.step()
                        if do_actor:
                            actor_opt_steps += 1
                        if do_critic:
                            critic_opt_steps += 1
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
                        actor_examples += mb_n
                        if actor_scaler is not None:
                            old_sc = actor_scaler.get_scale()
                            actor_scaler.unscale_(actor_opt)
                            agn = torch.nn.utils.clip_grad_norm_(actor.parameters(), cfg.max_grad_norm, error_if_nonfinite=False)
                            actor_scaler.step(actor_opt)
                            actor_scaler.update()
                            if actor_scaler.get_scale() < old_sc:
                                scaler_overflows += 1
                                skipped_opt_steps += 1
                            else:
                                actor_opt_steps += 1
                        else:
                            agn = torch.nn.utils.clip_grad_norm_(actor.parameters(), cfg.max_grad_norm, error_if_nonfinite=True)
                            actor_opt.step()
                            actor_opt_steps += 1
                        kls_t.append(kl_acc)
                        epoch_kls_t.append(kl_acc)
                        clip_fracs_t.append(clip_acc)
                        entropies_t.append(ent_acc)
                        a_gnorms_t.append(agn)
                    if do_critic:
                        assert critic_opt is not None
                        critic_examples += mb_n
                        if critic_scaler is not None:
                            old_sc = critic_scaler.get_scale()
                            critic_scaler.unscale_(critic_opt)
                            cgn = torch.nn.utils.clip_grad_norm_(critic.parameters(), cfg.max_grad_norm, error_if_nonfinite=False)
                            critic_scaler.step(critic_opt)
                            critic_scaler.update()
                            if critic_scaler.get_scale() < old_sc:
                                scaler_overflows += 1
                                skipped_opt_steps += 1
                            else:
                                critic_opt_steps += 1
                        else:
                            cgn = torch.nn.utils.clip_grad_norm_(critic.parameters(), cfg.max_grad_norm, error_if_nonfinite=True)
                            critic_opt.step()
                            critic_opt_steps += 1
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
        f"{prefix}/skipped_opt_steps": float(skipped_opt_steps),
        f"{prefix}/actor_opt_steps": float(actor_opt_steps),
        f"{prefix}/critic_opt_steps": float(critic_opt_steps),
        f"{prefix}/actor_examples": float(actor_examples),
        f"{prefix}/critic_examples": float(critic_examples),
    }


def _eval_final_policy_drift(
    prefix: str,
    full_batch: Any,
    actions_gpu: Tensor,
    old_lp_gpu: Tensor,
    eval_order: np.ndarray,
    eval_order_gpu: Tensor,
    actor: nn.Module,
    actor_eval: Callable[[Any, Tensor, bool], tuple[Tensor, Tensor]],
    cfg: PPOConfig,
    device: torch.device,
) -> dict[str, float]:
    """Measure final FP32 policy drift relative to rollout log-probs after ALL updates finish."""
    n = full_batch.bsize
    if n == 0:
        return {}
    actor.eval()
    kl_sum = torch.zeros((), dtype=torch.float32, device=device)
    clip_sum = torch.zeros((), dtype=torch.float32, device=device)
    max_abs_dlp = torch.zeros((), dtype=torch.float32, device=device)
    with torch.no_grad():
        for start in range(0, n, cfg.eval_batch_size):
            end = start + cfg.eval_batch_size
            idx = eval_order[start:end]
            idx_gpu = eval_order_gpu[start:end]
            mbatch = full_batch.index_select(idx, idx_gpu)
            new_lp, _ = actor_eval(mbatch, actions_gpu.index_select(0, idx_gpu), False)
            log_ratio = new_lp - old_lp_gpu.index_select(0, idx_gpu)
            ratio = log_ratio.exp()
            kl_sum = kl_sum + ((ratio - 1.0) - log_ratio).sum()
            clip_sum = clip_sum + ((ratio - 1.0).abs() > cfg.clip_eps).float().sum()
            max_abs_dlp = torch.maximum(max_abs_dlp, log_ratio.abs().max())
    inv_n = 1.0 / float(n)
    return {
        f"{prefix}/final_kl": float((kl_sum * inv_n).item()),
        f"{prefix}/final_clip_fraction": float((clip_sum * inv_n).item()),
        f"{prefix}/final_max_abs_dlp": float(max_abs_dlp.item()),
    }


def _eval_post_critic(
    prefix: str,
    full_batch: Any,
    eval_order: np.ndarray,
    eval_order_gpu: Tensor,
    mc_returns: np.ndarray,
    target_returns: np.ndarray,
    critic: nn.Module,
    critic_eval: Callable[[Any, bool], Tensor],
    cfg: PPOConfig,
    device: torch.device,
) -> tuple[float, float, float]:
    n = full_batch.bsize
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
    return post_mse, post_r2, post_target_r2


def _build_minibatch_slices(
    n: int,
    tok_lens: np.ndarray,
    minibatch_size: int,
    rng: np.random.Generator,
    device: torch.device,
) -> tuple[Tensor, list[tuple[np.ndarray, int, int, tuple[tuple[int, int], ...]]]]:
    perm = rng.permutation(n)
    sorted_perm = np.empty_like(perm)
    mb_slices: list[tuple[np.ndarray, int, int, tuple[tuple[int, int], ...]]] = []
    for start in range(0, n, minibatch_size):
        end = min(start + minibatch_size, n)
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
    return torch.from_numpy(sorted_perm).to(device), mb_slices


def _flat_autograd(
    loss_fn: Callable[[np.ndarray, Tensor, int, int], Tensor],
    idx_sorted: np.ndarray,
    idx_gpu: Tensor,
    shared_params: list[nn.Parameter],
    *,
    chunk_size: int = 512,
) -> Tensor:
    """Compute exact FP32 autograd vector on `shared_params` over chunks without mutating `.grad`."""
    total_k = len(idx_sorted)
    acc: list[Tensor] | None = None
    for s0 in range(0, total_k, chunk_size):
        s1 = min(s0 + chunk_size, total_k)
        chunk_loss = loss_fn(idx_sorted[s0:s1], idx_gpu[s0:s1], s0, s1)
        grads = torch.autograd.grad(chunk_loss, shared_params, retain_graph=False, allow_unused=True)
        if acc is None:
            acc = [
                torch.zeros_like(p, dtype=torch.float32) if g is None else g.detach().float()
                for p, g in zip(shared_params, grads, strict=True)
            ]
        else:
            for j, g in enumerate(grads):
                if g is not None:
                    acc[j] = acc[j] + g.detach().float()
    assert acc is not None
    return torch.cat([t.reshape(-1) for t in acc])


def _run_shared_grad_probe(
    *,
    c_full: Any,
    c_act_gpu: Tensor,
    c_old_lp_gpu: Tensor,
    c_adv: np.ndarray,
    c_td_ret: np.ndarray,
    m_full: Any,
    m_act_gpu: Tensor,
    m_old_lp_gpu: Tensor,
    m_adv: np.ndarray,
    m_td_ret: np.ndarray,
    combat_actor: CombatActor,
    combat_critic: CombatCritic,
    macro_actor: MacroActor,
    macro_critic: MacroCritic,
    shared_params: list[nn.Parameter],
    cfg: PPOConfig,
    probe_seed: int,
    device: torch.device,
) -> dict[str, float]:
    """Diagnostic FP32 gradient probe on frozen shared transformer params before first optimizer step.

    Uses an isolated RNG and `torch.autograd.grad`, leaving training RNG, `.grad`, and optimizer state untouched.
    """
    t0 = time.monotonic()
    k = min(cfg.minibatch_size, c_full.bsize, m_full.bsize)
    if k < 2 or not shared_params:
        out: dict[str, float] = {
            "grad_probe/combat_samples": float(k),
            "grad_probe/macro_samples": float(k),
            "grad_probe/seconds": time.monotonic() - t0,
        }
        for name in ("combat_policy", "combat_value", "macro_policy", "macro_value"):
            out[f"grad_probe/norm_raw_{name}"] = float("nan")
            out[f"grad_probe/norm_weighted_{name}"] = float("nan")
        for _, _, pair_name in GRAD_PROBE_PAIRS:
            out[f"grad_probe/cos_{pair_name}"] = float("nan")
        return out

    probe_rng = np.random.default_rng(probe_seed)
    c_idx = probe_rng.choice(c_full.bsize, size=k, replace=False)
    c_idx = c_idx[np.argsort(c_full.total_lens[c_idx], kind="mergesort")]
    m_idx = probe_rng.choice(m_full.bsize, size=k, replace=False)
    m_idx = m_idx[np.argsort(m_full.total_lens[m_idx], kind="mergesort")]

    c_idx_gpu = torch.from_numpy(c_idx).to(device)
    m_idx_gpu = torch.from_numpy(m_idx).to(device)

    c_adv_t = torch.from_numpy(c_adv[c_idx]).to(device)
    c_adv_norm = (c_adv_t - c_adv_t.mean()) / (c_adv_t.std(unbiased=False) + 1e-8)
    c_ret_t = torch.from_numpy(c_td_ret[c_idx]).to(device)

    m_adv_t = torch.from_numpy(m_adv[m_idx]).to(device)
    m_adv_norm = (m_adv_t - m_adv_t.mean()) / (m_adv_t.std(unbiased=False) + 1e-8)
    m_ret_t = torch.from_numpy(m_td_ret[m_idx]).to(device)

    inv_k = 1.0 / float(k)
    mods = (combat_actor, combat_critic, macro_actor, macro_critic)
    prev_modes = [m.training for m in mods]
    for m in mods:
        m.train()
        bb = getattr(m, "backbone", None)
        if bb is not None and hasattr(bb, "set_amp_dtype"):
            bb.set_amp_dtype(None)

    try:
        def cp_loss(sub_np: np.ndarray, sub_gpu: Tensor, s0: int, s1: int) -> Tensor:
            mb = c_full.index_select(sub_np, sub_gpu)
            new_lp, ent = combat_actor.evaluate(mb, c_act_gpu.index_select(0, sub_gpu), check_finite=False)
            log_ratio = new_lp - c_old_lp_gpu.index_select(0, sub_gpu)
            ratio = log_ratio.exp()
            adv = c_adv_norm[s0:s1]
            surr1 = ratio * adv
            surr2 = torch.clamp(ratio, 1.0 - cfg.clip_eps, 1.0 + cfg.clip_eps) * adv
            return (-torch.minimum(surr1, surr2).sum() - cfg.entropy_coef * ent.sum()) * inv_k

        def cv_loss(sub_np: np.ndarray, sub_gpu: Tensor, s0: int, s1: int) -> Tensor:
            mb = c_full.index_select(sub_np, sub_gpu)
            return combat_critic.value_loss(mb, c_ret_t[s0:s1], check_finite=False).sum() * inv_k

        def mp_loss(sub_np: np.ndarray, sub_gpu: Tensor, s0: int, s1: int) -> Tensor:
            mb = m_full.index_select(sub_np, sub_gpu)
            new_lp, ent = macro_actor.evaluate(mb, m_act_gpu.index_select(0, sub_gpu), check_valid=False, check_finite=False)
            log_ratio = new_lp - m_old_lp_gpu.index_select(0, sub_gpu)
            ratio = log_ratio.exp()
            adv = m_adv_norm[s0:s1]
            surr1 = ratio * adv
            surr2 = torch.clamp(ratio, 1.0 - cfg.clip_eps, 1.0 + cfg.clip_eps) * adv
            return (-torch.minimum(surr1, surr2).sum() - cfg.effective_macro_entropy_coef * ent.sum()) * inv_k

        def mv_loss(sub_np: np.ndarray, sub_gpu: Tensor, s0: int, s1: int) -> Tensor:
            mb = m_full.index_select(sub_np, sub_gpu)
            return macro_critic.value_loss(mb, m_ret_t[s0:s1], check_finite=False).sum() * inv_k

        vecs = {
            "combat_policy": _flat_autograd(cp_loss, c_idx, c_idx_gpu, shared_params),
            "combat_value": _flat_autograd(cv_loss, c_idx, c_idx_gpu, shared_params),
            "macro_policy": _flat_autograd(mp_loss, m_idx, m_idx_gpu, shared_params),
            "macro_value": _flat_autograd(mv_loss, m_idx, m_idx_gpu, shared_params),
        }
    finally:
        for m, was_train in zip(mods, prev_modes, strict=True):
            m.train(was_train)

    weights = {
        "combat_policy": 1.0,
        "combat_value": float(cfg.vf_coef),
        "macro_policy": 1.0,
        "macro_value": float(cfg.vf_coef),
    }
    norms = {name: float(vec.norm(2).item()) for name, vec in vecs.items()}
    out = {
        "grad_probe/combat_samples": float(k),
        "grad_probe/macro_samples": float(k),
        "grad_probe/seconds": time.monotonic() - t0,
    }
    for name, raw_norm in norms.items():
        out[f"grad_probe/norm_raw_{name}"] = raw_norm
        out[f"grad_probe/norm_weighted_{name}"] = raw_norm * weights[name]
    for a, b, pair_name in GRAD_PROBE_PAIRS:
        na, nb = norms[a], norms[b]
        if na <= 1e-12 or nb <= 1e-12 or not (np.isfinite(na) and np.isfinite(nb)):
            out[f"grad_probe/cos_{pair_name}"] = float("nan")
        else:
            dot = float(torch.dot(vecs[a], vecs[b]).item())
            out[f"grad_probe/cos_{pair_name}"] = max(-1.0, min(1.0, dot / (na * nb)))
    return out


def _update_shared_transformer(
    *,
    c_full: Any,
    c_act_gpu: Tensor | None,
    c_old_lp_gpu: Tensor | None,
    c_eval_order: np.ndarray | None,
    c_eval_order_gpu: Tensor | None,
    c_old_v: np.ndarray,
    c_lp_err: float,
    c_fp16_max_err: float,
    c_fp16_mean_err: float,
    c_adv: np.ndarray,
    c_td_ret: np.ndarray,
    c_mc_ret: np.ndarray,
    m_full: Any,
    m_act_gpu: Tensor | None,
    m_old_lp_gpu: Tensor | None,
    m_eval_order: np.ndarray | None,
    m_eval_order_gpu: Tensor | None,
    m_old_v: np.ndarray,
    m_lp_err: float,
    m_fp16_max_err: float,
    m_fp16_mean_err: float,
    m_adv: np.ndarray,
    m_td_ret: np.ndarray,
    m_mc_ret: np.ndarray,
    combat_actor: CombatActor,
    combat_critic: CombatCritic,
    macro_actor: MacroActor,
    macro_critic: MacroCritic,
    joint_opt: torch.optim.Optimizer,
    cfg: PPOConfig,
    rng: np.random.Generator,
    device: torch.device,
) -> dict[str, float]:
    """Single-optimizer interleaved combat + macro PPO update for a shared transformer backbone."""
    use_fp16 = cfg.precision == "fp16" and device.type == "cuda"
    all_params = unique_parameters(combat_actor, combat_critic, macro_actor, macro_critic)
    critic_epochs = cfg.effective_critic_epochs
    if cfg.epochs < 0 or critic_epochs < 0:
        raise ValueError("PPO epochs and critic_epochs must be non-negative")
    total_epochs = max(cfg.epochs, critic_epochs)

    c_n = c_full.bsize if c_full is not None else 0
    m_n = m_full.bsize if m_full is not None else 0

    c_adv_gpu = torch.from_numpy(c_adv).to(device) if c_n > 0 else None
    c_ret_gpu = torch.from_numpy(c_td_ret).to(device) if c_n > 0 else None
    m_adv_gpu = torch.from_numpy(m_adv).to(device) if m_n > 0 else None
    m_ret_gpu = torch.from_numpy(m_td_ret).to(device) if m_n > 0 else None

    c_mse, c_r2 = _critic_r2(c_old_v, c_mc_ret) if c_n > 0 else (float("nan"), float("nan"))
    _, c_tr2 = _critic_r2(c_old_v, c_td_ret) if c_n > 0 else (float("nan"), float("nan"))
    m_mse, m_r2 = _critic_r2(m_old_v, m_mc_ret) if m_n > 0 else (float("nan"), float("nan"))
    _, m_tr2 = _critic_r2(m_old_v, m_td_ret) if m_n > 0 else (float("nan"), float("nan"))

    for mod in (combat_actor, combat_critic, macro_actor, macro_critic):
        mod.train()

    scaler = torch.amp.GradScaler("cuda", init_scale=4096.0) if use_fp16 else None
    if use_fp16:
        for mod in (combat_actor, combat_critic, macro_actor, macro_critic):
            bb = getattr(mod, "backbone", None)
            if bb is not None and hasattr(bb, "set_amp_dtype"):
                bb.set_amp_dtype(torch.float16)

    c_kls: list[Tensor] = []
    c_clips: list[Tensor] = []
    c_ents: list[Tensor] = []
    c_gnorms: list[Tensor] = []
    c_cgnorms: list[Tensor] = []
    m_kls: list[Tensor] = []
    m_clips: list[Tensor] = []
    m_ents: list[Tensor] = []
    m_gnorms: list[Tensor] = []
    m_cgnorms: list[Tensor] = []

    c_actor_stopped = False
    m_actor_stopped = False
    c_actor_epochs_run = 0
    m_actor_epochs_run = 0
    c_overflows = 0
    m_overflows = 0
    c_actor_steps = 0
    c_critic_steps = 0
    m_actor_steps = 0
    m_critic_steps = 0
    c_actor_examples = 0
    c_critic_examples = 0
    m_actor_examples = 0
    m_critic_examples = 0

    try:
        for epoch in range(total_epochs):
            c_do_actor = c_n > 0 and epoch < cfg.epochs and not c_actor_stopped
            c_do_critic = c_n > 0 and epoch < critic_epochs
            m_do_actor = m_n > 0 and epoch < cfg.epochs and not m_actor_stopped
            m_do_critic = m_n > 0 and epoch < critic_epochs
            if not (c_do_actor or c_do_critic or m_do_actor or m_do_critic):
                break

            if c_do_actor:
                c_actor_epochs_run += 1
            if m_do_actor:
                m_actor_epochs_run += 1

            c_ep_kls: list[Tensor] = []
            m_ep_kls: list[Tensor] = []

            if c_do_actor or c_do_critic:
                c_perm_gpu, c_slices = _build_minibatch_slices(c_n, c_full.total_lens, cfg.minibatch_size, rng, device)
            else:
                c_perm_gpu, c_slices = None, []
            if m_do_actor or m_do_critic:
                m_perm_gpu, m_slices = _build_minibatch_slices(m_n, m_full.total_lens, cfg.minibatch_size, rng, device)
            else:
                m_perm_gpu, m_slices = None, []

            # Deterministically interleave macro minibatches evenly across combat minibatches within each epoch.
            schedule: list[tuple[str, tuple[np.ndarray, int, int, tuple[tuple[int, int], ...]]]] = []
            ci, mi = 0, 0
            nc, nm = len(c_slices), len(m_slices)
            while ci < nc or mi < nm:
                if mi < nm and (ci >= nc or (mi + 0.5) / nm <= (ci + 0.5) / nc):
                    schedule.append(("macro", m_slices[mi]))
                    mi += 1
                else:
                    schedule.append(("combat", c_slices[ci]))
                    ci += 1

            for domain, (idx_s, start, end, sub_ranges) in schedule:
                mb_n = end - start
                inv_n = 1.0 / float(mb_n)
                joint_opt.zero_grad(set_to_none=True)

                if domain == "combat":
                    assert c_perm_gpu is not None and c_act_gpu is not None and c_old_lp_gpu is not None
                    assert c_adv_gpu is not None and c_ret_gpu is not None
                    idx_all_gpu = c_perm_gpu[start:end]
                    do_a, do_c = c_do_actor, c_do_critic
                    if do_a:
                        adv_all = c_adv_gpu.index_select(0, idx_all_gpu)
                        adv_norm_all = (adv_all - adv_all.mean()) / (adv_all.std(unbiased=False) + 1e-8)
                        kl_acc = adv_all.new_zeros(())
                        clip_acc = adv_all.new_zeros(())
                        ent_acc = adv_all.new_zeros(())
                        c_actor_examples += mb_n
                    if do_c:
                        c_critic_examples += mb_n

                    for s0, s1 in sub_ranges:
                        sub_gpu = idx_all_gpu[s0:s1]
                        mbatch = c_full.index_select(idx_s[s0:s1], sub_gpu)
                        loss_total: Tensor | None = None
                        if do_a:
                            act_t = c_act_gpu.index_select(0, sub_gpu)
                            old_lp_t = c_old_lp_gpu.index_select(0, sub_gpu)
                            adv_norm = adv_norm_all[s0:s1]
                            new_lp, ent = combat_actor.evaluate(mbatch, act_t, check_finite=False)
                            log_ratio = new_lp - old_lp_t
                            ratio = log_ratio.exp()
                            surr1 = ratio * adv_norm
                            surr2 = torch.clamp(ratio, 1.0 - cfg.clip_eps, 1.0 + cfg.clip_eps) * adv_norm
                            loss_total = (-torch.minimum(surr1, surr2).sum() - cfg.entropy_coef * ent.sum()) * inv_n
                            with torch.no_grad():
                                kl_acc = kl_acc + ((ratio - 1.0) - log_ratio).sum() * inv_n
                                clip_acc = clip_acc + ((ratio - 1.0).abs() > cfg.clip_eps).float().sum() * inv_n
                                ent_acc = ent_acc + ent.sum() * inv_n
                        if do_c:
                            ret_t = c_ret_gpu.index_select(0, sub_gpu)
                            c_loss = combat_critic.value_loss(mbatch, ret_t, check_finite=False).sum() * (
                                cfg.vf_coef * inv_n
                            )
                            loss_total = c_loss if loss_total is None else (loss_total + c_loss)
                        assert loss_total is not None
                        if scaler is not None:
                            scaler.scale(loss_total).backward()
                        else:
                            loss_total.backward()

                    if scaler is not None:
                        old_sc = scaler.get_scale()
                        scaler.unscale_(joint_opt)
                        gn = torch.nn.utils.clip_grad_norm_(all_params, cfg.max_grad_norm, error_if_nonfinite=False)
                        scaler.step(joint_opt)
                        scaler.update()
                        if scaler.get_scale() < old_sc:
                            c_overflows += 1
                        else:
                            if do_a:
                                c_actor_steps += 1
                            if do_c:
                                c_critic_steps += 1
                    else:
                        gn = torch.nn.utils.clip_grad_norm_(all_params, cfg.max_grad_norm, error_if_nonfinite=True)
                        joint_opt.step()
                        if do_a:
                            c_actor_steps += 1
                        if do_c:
                            c_critic_steps += 1

                    if do_a:
                        c_kls.append(kl_acc)
                        c_ep_kls.append(kl_acc)
                        c_clips.append(clip_acc)
                        c_ents.append(ent_acc)
                        c_gnorms.append(gn)
                    if do_c:
                        c_cgnorms.append(gn)
                else:
                    assert m_perm_gpu is not None and m_act_gpu is not None and m_old_lp_gpu is not None
                    assert m_adv_gpu is not None and m_ret_gpu is not None
                    idx_all_gpu = m_perm_gpu[start:end]
                    do_a, do_c = m_do_actor, m_do_critic
                    if do_a:
                        adv_all = m_adv_gpu.index_select(0, idx_all_gpu)
                        adv_norm_all = (adv_all - adv_all.mean()) / (adv_all.std(unbiased=False) + 1e-8)
                        kl_acc = adv_all.new_zeros(())
                        clip_acc = adv_all.new_zeros(())
                        ent_acc = adv_all.new_zeros(())
                        m_actor_examples += mb_n
                    if do_c:
                        m_critic_examples += mb_n

                    for s0, s1 in sub_ranges:
                        sub_gpu = idx_all_gpu[s0:s1]
                        mbatch = m_full.index_select(idx_s[s0:s1], sub_gpu)
                        loss_total = None
                        if do_a:
                            act_t = m_act_gpu.index_select(0, sub_gpu)
                            old_lp_t = m_old_lp_gpu.index_select(0, sub_gpu)
                            adv_norm = adv_norm_all[s0:s1]
                            new_lp, ent = macro_actor.evaluate(mbatch, act_t, check_valid=False, check_finite=False)
                            log_ratio = new_lp - old_lp_t
                            ratio = log_ratio.exp()
                            surr1 = ratio * adv_norm
                            surr2 = torch.clamp(ratio, 1.0 - cfg.clip_eps, 1.0 + cfg.clip_eps) * adv_norm
                            loss_total = (
                                -torch.minimum(surr1, surr2).sum() - cfg.effective_macro_entropy_coef * ent.sum()
                            ) * inv_n
                            with torch.no_grad():
                                kl_acc = kl_acc + ((ratio - 1.0) - log_ratio).sum() * inv_n
                                clip_acc = clip_acc + ((ratio - 1.0).abs() > cfg.clip_eps).float().sum() * inv_n
                                ent_acc = ent_acc + ent.sum() * inv_n
                        if do_c:
                            ret_t = m_ret_gpu.index_select(0, sub_gpu)
                            c_loss = macro_critic.value_loss(mbatch, ret_t, check_finite=False).sum() * (
                                cfg.vf_coef * inv_n
                            )
                            loss_total = c_loss if loss_total is None else (loss_total + c_loss)
                        assert loss_total is not None
                        if scaler is not None:
                            scaler.scale(loss_total).backward()
                        else:
                            loss_total.backward()

                    if scaler is not None:
                        old_sc = scaler.get_scale()
                        scaler.unscale_(joint_opt)
                        gn = torch.nn.utils.clip_grad_norm_(all_params, cfg.max_grad_norm, error_if_nonfinite=False)
                        scaler.step(joint_opt)
                        scaler.update()
                        if scaler.get_scale() < old_sc:
                            m_overflows += 1
                        else:
                            if do_a:
                                m_actor_steps += 1
                            if do_c:
                                m_critic_steps += 1
                    else:
                        gn = torch.nn.utils.clip_grad_norm_(all_params, cfg.max_grad_norm, error_if_nonfinite=True)
                        joint_opt.step()
                        if do_a:
                            m_actor_steps += 1
                        if do_c:
                            m_critic_steps += 1

                    if do_a:
                        m_kls.append(kl_acc)
                        m_ep_kls.append(kl_acc)
                        m_clips.append(clip_acc)
                        m_ents.append(ent_acc)
                        m_gnorms.append(gn)
                    if do_c:
                        m_cgnorms.append(gn)

            if cfg.target_kl is not None:
                if c_do_actor and c_ep_kls and float(torch.stack(c_ep_kls).mean().item()) > cfg.target_kl:
                    c_actor_stopped = True
                if m_do_actor and m_ep_kls and float(torch.stack(m_ep_kls).mean().item()) > cfg.target_kl:
                    m_actor_stopped = True
    finally:
        if use_fp16:
            for mod in (combat_actor, combat_critic, macro_actor, macro_critic):
                bb = getattr(mod, "backbone", None)
                if bb is not None and hasattr(bb, "set_amp_dtype"):
                    bb.set_amp_dtype(None)

    def _agg_domain(
        prefix: str,
        n: int,
        mse: float,
        r2: float,
        tr2: float,
        post_mse: float,
        post_r2: float,
        post_tr2: float,
        old_v: np.ndarray,
        adv: np.ndarray,
        mc_ret: np.ndarray,
        lp_err: float,
        fp16_max_err: float,
        fp16_mean_err: float,
        kls: list[Tensor],
        clips: list[Tensor],
        ents: list[Tensor],
        gnorms: list[Tensor],
        cgnorms: list[Tensor],
        epochs_run: int,
        overflows: int,
        a_steps: int,
        c_steps: int,
        a_ex: int,
        c_ex: int,
    ) -> dict[str, float]:
        if n == 0:
            return {f"{prefix}/decisions": 0.0}
        if kls:
            a_gn = torch.stack(gnorms)
            a_gn_fin = a_gn[torch.isfinite(a_gn)]
            a_stats = (
                float(torch.stack(kls).mean().item()),
                float(torch.stack(clips).mean().item()),
                float(torch.stack(ents).mean().item()),
                float(a_gn_fin.mean().item()) if a_gn_fin.numel() else 0.0,
                float((a_gn_fin > cfg.max_grad_norm).float().mean().item()) if a_gn_fin.numel() else 0.0,
            )
        else:
            a_stats = (0.0,) * 5
        if cgnorms:
            c_gn = torch.stack(cgnorms)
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
            f"{prefix}/critic_target_r2": tr2,
            f"{prefix}/critic_target_r2_post": post_tr2,
            f"{prefix}/adv_std": float(adv.std()),
            f"{prefix}/value_mean": float(old_v.mean()),
            f"{prefix}/value_std": float(old_v.std()),
            f"{prefix}/return_mean": float(mc_ret.mean()),
            f"{prefix}/approx_kl": a_stats[0],
            f"{prefix}/clip_fraction": a_stats[1],
            f"{prefix}/entropy": a_stats[2],
            f"{prefix}/actor_grad_norm": a_stats[3],
            f"{prefix}/critic_grad_norm": c_stats[0],
            f"{prefix}/actor_clip_rate": a_stats[4],
            f"{prefix}/critic_clip_rate": c_stats[1],
            f"{prefix}/actor_epochs_run": float(epochs_run),
            f"{prefix}/epoch0_max_lp_err": lp_err,
            f"{prefix}/fp16_epoch0_max_lp_err": fp16_max_err,
            f"{prefix}/fp16_epoch0_mean_lp_err": fp16_mean_err,
            f"{prefix}/scaler_overflows": float(overflows),
            f"{prefix}/skipped_opt_steps": float(overflows),
            f"{prefix}/actor_opt_steps": float(a_steps),
            f"{prefix}/critic_opt_steps": float(c_steps),
            f"{prefix}/actor_examples": float(a_ex),
            f"{prefix}/critic_examples": float(c_ex),
        }

    out: dict[str, float] = {}
    if c_n > 0:
        assert c_eval_order is not None and c_eval_order_gpu is not None
        c_pmse, c_pr2, c_ptr2 = _eval_post_critic(
            "combat",
            c_full,
            c_eval_order,
            c_eval_order_gpu,
            c_mc_ret,
            c_td_ret,
            combat_critic,
            lambda b, chk: combat_critic(b, check_finite=chk),
            cfg,
            device,
        )
        out.update(
            _agg_domain(
                "combat",
                c_n,
                c_mse,
                c_r2,
                c_tr2,
                c_pmse,
                c_pr2,
                c_ptr2,
                c_old_v,
                c_adv,
                c_mc_ret,
                c_lp_err,
                c_fp16_max_err,
                c_fp16_mean_err,
                c_kls,
                c_clips,
                c_ents,
                c_gnorms,
                c_cgnorms,
                c_actor_epochs_run,
                c_overflows,
                c_actor_steps,
                c_critic_steps,
                c_actor_examples,
                c_critic_examples,
            )
        )
    else:
        out["combat/decisions"] = 0.0

    if m_n > 0:
        assert m_eval_order is not None and m_eval_order_gpu is not None
        m_pmse, m_pr2, m_ptr2 = _eval_post_critic(
            "macro",
            m_full,
            m_eval_order,
            m_eval_order_gpu,
            m_mc_ret,
            m_td_ret,
            macro_critic,
            lambda b, chk: macro_critic(b, check_finite=chk),
            cfg,
            device,
        )
        out.update(
            _agg_domain(
                "macro",
                m_n,
                m_mse,
                m_r2,
                m_tr2,
                m_pmse,
                m_pr2,
                m_ptr2,
                m_old_v,
                m_adv,
                m_mc_ret,
                m_lp_err,
                m_fp16_max_err,
                m_fp16_mean_err,
                m_kls,
                m_clips,
                m_ents,
                m_gnorms,
                m_cgnorms,
                m_actor_epochs_run,
                m_overflows,
                m_actor_steps,
                m_critic_steps,
                m_actor_examples,
                m_critic_examples,
            )
        )
    else:
        out["macro/decisions"] = 0.0

    out["joint/scaler_overflows"] = float(c_overflows + m_overflows)
    out["joint/skipped_opt_steps"] = float(c_overflows + m_overflows)
    out["joint/opt_steps"] = float(c_actor_steps + m_actor_steps)
    return out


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
    *,
    joint_opt: torch.optim.Optimizer | None = None,
    shared_transformer_params: list[nn.Parameter] | None = None,
    run_grad_probe: bool = False,
    grad_probe_seed: int = 0,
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
            c_diag_metrics,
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
        c_lp_err = c_fp16_max_err = c_fp16_mean_err = 0.0
        c_eval_order = None
        c_eval_order_gpu = c_act_gpu = c_old_lp_gpu = None
        c_diag_metrics = {}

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
            _,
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
        m_lp_err = m_fp16_max_err = m_fp16_mean_err = 0.0
        m_eval_order = None
        m_eval_order_gpu = m_act_gpu = m_old_lp_gpu = None

    # 2. Compute frozen unified cross-domain GAE (gamma=1, lambda=cfg.gae_lambda).
    c_adv, c_td_ret, m_adv, m_td_ret = compute_unified_gae(
        batch.step_rewards,
        batch.step_dones,
        batch.step_is_macro,
        c_old_v,
        m_old_v,
        gae_lambda=cfg.gae_lambda,
    )

    # 2b. Optional diagnostic gradient interference probe on frozen shared transformer BEFORE first optimizer step.
    probe_metrics: dict[str, float] = {}
    if run_grad_probe and shared_transformer_params and c_full is not None and m_full is not None:
        assert c_act_gpu is not None and c_old_lp_gpu is not None
        assert m_act_gpu is not None and m_old_lp_gpu is not None
        probe_metrics = _run_shared_grad_probe(
            c_full=c_full,
            c_act_gpu=c_act_gpu,
            c_old_lp_gpu=c_old_lp_gpu,
            c_adv=c_adv,
            c_td_ret=c_td_ret,
            m_full=m_full,
            m_act_gpu=m_act_gpu,
            m_old_lp_gpu=m_old_lp_gpu,
            m_adv=m_adv,
            m_td_ret=m_td_ret,
            combat_actor=combat_actor,
            combat_critic=combat_critic,
            macro_actor=macro_actor,
            macro_critic=macro_critic,
            shared_params=shared_transformer_params,
            cfg=cfg,
            probe_seed=grad_probe_seed,
            device=device,
        )

    # 3. Run PPO epochs using frozen advantages and TD(lambda) targets.
    if joint_opt is not None:
        metrics = _update_shared_transformer(
            c_full=c_full,
            c_act_gpu=c_act_gpu,
            c_old_lp_gpu=c_old_lp_gpu,
            c_eval_order=c_eval_order,
            c_eval_order_gpu=c_eval_order_gpu,
            c_old_v=c_old_v,
            c_lp_err=c_lp_err,
            c_fp16_max_err=c_fp16_max_err,
            c_fp16_mean_err=c_fp16_mean_err,
            c_adv=c_adv,
            c_td_ret=c_td_ret,
            c_mc_ret=batch.combat_returns,
            m_full=m_full,
            m_act_gpu=m_act_gpu,
            m_old_lp_gpu=m_old_lp_gpu,
            m_eval_order=m_eval_order,
            m_eval_order_gpu=m_eval_order_gpu,
            m_old_v=m_old_v,
            m_lp_err=m_lp_err,
            m_fp16_max_err=m_fp16_max_err,
            m_fp16_mean_err=m_fp16_mean_err,
            m_adv=m_adv,
            m_td_ret=m_td_ret,
            m_mc_ret=batch.macro_returns,
            combat_actor=combat_actor,
            combat_critic=combat_critic,
            macro_actor=macro_actor,
            macro_critic=macro_critic,
            joint_opt=joint_opt,
            cfg=cfg,
            rng=rng,
            device=device,
        )
    else:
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
            if c_full is not None and c_act_gpu is not None and c_old_lp_gpu is not None and c_eval_order is not None and c_eval_order_gpu is not None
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
            if m_full is not None and m_act_gpu is not None and m_old_lp_gpu is not None and m_eval_order is not None and m_eval_order_gpu is not None
            else {"macro/decisions": 0.0}
        )
        metrics = {**c_metrics, **m_metrics}

    # 4. Measure final FP32 policy drift in BOTH domains after ALL updates finish.
    if c_full is not None and c_act_gpu is not None and c_old_lp_gpu is not None and c_eval_order is not None and c_eval_order_gpu is not None:
        metrics.update(
            _eval_final_policy_drift(
                "combat",
                c_full,
                c_act_gpu,
                c_old_lp_gpu,
                c_eval_order,
                c_eval_order_gpu,
                combat_actor,
                c_actor_eval,
                cfg,
                device,
            )
        )
    if m_full is not None and m_act_gpu is not None and m_old_lp_gpu is not None and m_eval_order is not None and m_eval_order_gpu is not None:
        metrics.update(
            _eval_final_policy_drift(
                "macro",
                m_full,
                m_act_gpu,
                m_old_lp_gpu,
                m_eval_order,
                m_eval_order_gpu,
                macro_actor,
                m_actor_eval,
                cfg,
                device,
            )
        )
    if c_diag_metrics:
        metrics.update(c_diag_metrics)
    if probe_metrics:
        metrics.update(probe_metrics)
    return metrics
