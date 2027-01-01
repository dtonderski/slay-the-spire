"""V1 Act-1 joint combat + macro PPO trainer (single device, causal MC returns, greedy eval)."""

import argparse
import json
import math
import os
import random
import time
from pathlib import Path

import numpy as np
import torch

from collector import (
    MAX_ACTIONS_ACT1,
    MAX_ACTIONS_HEART,
    CollectedBatch,
    EpisodeResult,
    Objective,
    RustRolloutCollector,
    collect_episodes,
)
from models import (
    HL_GAUSS_BINS,
    HL_GAUSS_SIGMA_RATIO,
    CombatActor,
    CombatCritic,
    MacroActor,
    MacroCritic,
    count_unique_params,
    unique_parameters,
)
from ppo import GAE_LAMBDA, GRAD_PROBE_PAIRS, PPOConfig, ppo_update
from tracking import (
    DEFAULT_WANDB_PROJECT,
    WandbTracker,
    collect_run_metadata,
    derive_wandb_group,
)


def load_validation_seeds(path: Path) -> list[str]:
    values = json.loads(path.read_text())
    if not isinstance(values, list) or not values:
        raise ValueError("Validation seeds must be a nonempty JSON list of decimal strings")
    canonical = [str(int(s)) for s in values]
    if len(set(canonical)) != len(canonical):
        raise ValueError("Duplicate validation seeds")
    return canonical


def summarize_episodes(episodes: list[EpisodeResult], elapsed_s: float) -> dict[str, float]:
    n = len(episodes)
    act1_clears = sum(ep.status == "act1_clear" or ep.progress.acts_cleared >= 1 for ep in episodes)
    act2_clears = sum(ep.progress.acts_cleared >= 2 for ep in episodes)
    act3_clears = sum(ep.progress.acts_cleared >= 3 for ep in episodes)
    act4_entries = sum(ep.progress.furthest_act >= 4 for ep in episodes)
    heart_reaches = sum(ep.progress.heart_reached for ep in episodes)
    heart_wins = sum(ep.status == "heart_clear" for ep in episodes)
    ruby_seen = sum(ep.progress.ruby_seen for ep in episodes)
    emerald_seen = sum(ep.progress.emerald_seen for ep in episodes)
    sapphire_seen = sum(ep.progress.sapphire_seen for ep in episodes)
    all_keys = sum(ep.progress.ruby_seen and ep.progress.emerald_seen and ep.progress.sapphire_seen for ep in episodes)
    deaths = sum(ep.status == "death" for ep in episodes)
    cutoffs = sum(ep.status == "cutoff" for ep in episodes)
    errors = sum(ep.status == "error" for ep in episodes)
    completed = [ep for ep in episodes if ep.total_reward is not None]
    total_actions = sum(ep.accepted_actions for ep in episodes)

    heal_by_band = [sum(ep.behavior.rest_heal_by_band[b] for ep in episodes) for b in range(4)]
    opp_by_band = [sum(ep.behavior.rest_opp_by_band[b] for ep in episodes) for b in range(4)]
    rest_smith = sum(ep.behavior.rest_smith for ep in episodes)
    rest_total = sum(ep.behavior.rest_total for ep in episodes)
    rest_opt_smith = sum(ep.behavior.rest_opt_smith for ep in episodes)
    rest_opt_total = sum(ep.behavior.rest_opt_total for ep in episodes)
    rest_opt_p_smith = sum(ep.behavior.rest_opt_p_smith_sum for ep in episodes)
    rest_fullhp_heal = sum(ep.behavior.rest_fullhp_opt_heal for ep in episodes)
    rest_fullhp_total = sum(ep.behavior.rest_fullhp_opt_total for ep in episodes)
    rest_fullhp_p_smith = sum(ep.behavior.rest_fullhp_p_smith_sum for ep in episodes)
    p_smith_by_band = [sum(ep.behavior.rest_opt_p_smith_by_band[b] for ep in episodes) for b in range(4)]
    opt_cnt_by_band = [sum(ep.behavior.rest_opt_count_by_band[b] for ep in episodes) for b in range(4)]
    card_taken = sum(ep.behavior.card_taken for ep in episodes)
    card_closed = sum(ep.behavior.card_closed for ep in episodes)
    map_nodes = sum(ep.behavior.map_nodes for ep in episodes)
    elite_nodes = sum(ep.behavior.elite_nodes for ep in episodes)
    potions_used = sum(ep.behavior.combat_potions_used for ep in episodes)
    shop_removes = sum(ep.behavior.shop_removes for ep in episodes)

    out: dict[str, float] = {
        "episodes": float(n),
        "act1_clear_rate": act1_clears / max(1, n),
        "act1_clears": float(act1_clears),
        "act2_clear_rate": act2_clears / max(1, n),
        "act2_clears": float(act2_clears),
        "act3_clear_rate": act3_clears / max(1, n),
        "act3_clears": float(act3_clears),
        "act4_entry_rate": act4_entries / max(1, n),
        "act4_entries": float(act4_entries),
        "heart_reach_rate": heart_reaches / max(1, n),
        "heart_win_rate": heart_wins / max(1, n),
        "heart_wins": float(heart_wins),
        "ruby_rate": ruby_seen / max(1, n),
        "emerald_rate": emerald_seen / max(1, n),
        "sapphire_rate": sapphire_seen / max(1, n),
        "all_keys_rate": all_keys / max(1, n),
        "deaths": float(deaths),
        "cutoffs": float(cutoffs),
        "errors": float(errors),
        "mean_floor": sum(max(ep.progress.furthest_floor, ep.furthest_act1_floor) for ep in episodes) / max(1, n),
        "mean_act1_floor": sum(ep.furthest_act1_floor for ep in episodes) / max(1, n),
        "mean_reward": sum(ep.total_reward for ep in completed if ep.total_reward is not None) / max(1, len(completed)),
        "mean_deck_size": sum(ep.final_deck_size for ep in episodes) / max(1, n),
        "mean_upgrades": sum(ep.final_upgrades for ep in episodes) / max(1, n),
        "rest_smith_rate": rest_smith / max(1, rest_total),
        "rest_total": float(rest_total),
        "rest_opt_smith_rate": rest_opt_smith / rest_opt_total if rest_opt_total else float("nan"),
        "rest_opt_total": float(rest_opt_total),
        "rest_opt_p_smith_mean": rest_opt_p_smith / rest_opt_total if rest_opt_total else float("nan"),
        "rest_fullhp_heal_rate": rest_fullhp_heal / rest_fullhp_total if rest_fullhp_total else float("nan"),
        "rest_fullhp_p_smith_mean": rest_fullhp_p_smith / rest_fullhp_total if rest_fullhp_total else float("nan"),
        "rest_fullhp_opt_total": float(rest_fullhp_total),
        "card_take_rate": card_taken / max(1, card_taken + card_closed),
        "elite_rate": elite_nodes / max(1, map_nodes),
        "potions_per_run": potions_used / max(1, n),
        "shop_removes_per_run": shop_removes / max(1, n),
        "episodes_per_sec": n / max(elapsed_s, 1e-9),
        "actions_per_sec": total_actions / max(elapsed_s, 1e-9),
        "collection_seconds": elapsed_s,
    }
    for b, label in enumerate(("00_25", "25_50", "50_75", "75_100")):
        out[f"heal_rate_{label}"] = heal_by_band[b] / opp_by_band[b] if opp_by_band[b] else float("nan")
        out[f"heal_opp_{label}"] = float(opp_by_band[b])
        out[f"p_smith_{label}"] = p_smith_by_band[b] / opt_cnt_by_band[b] if opt_cnt_by_band[b] else float("nan")
    return out


def _fmt(v: float, fmt: str = ".3f") -> str:
    return "nan" if (isinstance(v, float) and math.isnan(v)) else format(v, fmt)


BASE_ACTOR_LR = 1e-4
BASE_ACTOR_WIDTH = 64


def default_actor_lr(width: int) -> float:
    """Inverse-width actor LR heuristic (1e-4 at width=64, 5e-5 at width=128)."""
    if width <= 0:
        raise ValueError(f"width must be > 0, got {width}")
    return BASE_ACTOR_LR * (BASE_ACTOR_WIDTH / float(width))


def parse_actor_residual_scale(raw: str, layers: int) -> float:
    """Resolve --actor-residual-scale ('inv_sqrt_2l' or positive float)."""
    if layers <= 0:
        raise ValueError(f"layers must be > 0, got {layers}")
    if raw == "inv_sqrt_2l":
        return 1.0 / math.sqrt(2.0 * float(layers))
    try:
        val = float(raw)
    except ValueError as exc:
        raise ValueError(f"--actor-residual-scale must be 'inv_sqrt_2l' or a positive float, got {raw!r}") from exc
    if not math.isfinite(val) or val <= 0.0:
        raise ValueError(f"--actor-residual-scale must be finite and > 0, got {raw!r}")
    return val


def _capture_rng_state(py_rng: random.Random, np_rng: np.random.Generator, device: torch.device) -> dict[str, object]:
    return {
        "python": py_rng.getstate(),
        "numpy": np_rng.bit_generator.state,
        "torch": torch.get_rng_state(),
        "torch_cuda": torch.cuda.get_rng_state(device) if device.type == "cuda" else None,
    }


def _restore_rng_state(
    rng_state: dict[str, object],
    py_rng: random.Random,
    np_rng: np.random.Generator,
    device: torch.device,
) -> None:
    py_st = rng_state.get("python")
    if isinstance(py_st, tuple):
        py_rng.setstate(py_st)
    np_st = rng_state.get("numpy")
    if isinstance(np_st, dict):
        np_rng.bit_generator.state = np_st
    t_state = rng_state.get("torch")
    if isinstance(t_state, torch.Tensor):
        torch.set_rng_state(t_state.cpu().to(torch.uint8))
    if device.type == "cuda":
        c_state = rng_state.get("torch_cuda")
        if isinstance(c_state, torch.Tensor):
            torch.cuda.set_rng_state(c_state.cpu().to(torch.uint8), device)


def _load_optimizer_state(opt: torch.optim.Optimizer, state_dict: dict, device: torch.device) -> None:
    opt.load_state_dict(state_dict)
    for st in opt.state.values():
        if isinstance(st, dict):
            for k, v in list(st.items()):
                if isinstance(v, torch.Tensor):
                    st[k] = v.to(device=device)


def save_checkpoint(
    path: Path,
    *,
    iteration: int,
    updates: int,
    combat_actor: CombatActor,
    combat_critic: CombatCritic,
    macro_actor: MacroActor,
    macro_critic: MacroCritic,
    config: dict,
    joint_opt: torch.optim.Optimizer | None = None,
    combat_actor_opt: torch.optim.Optimizer | None = None,
    combat_critic_opt: torch.optim.Optimizer | None = None,
    macro_actor_opt: torch.optim.Optimizer | None = None,
    macro_critic_opt: torch.optim.Optimizer | None = None,
    rng_state: dict[str, object] | None = None,
    progress: dict[str, object] | None = None,
) -> None:
    optimizers: dict[str, dict] = {}
    if joint_opt is not None:
        optimizers["joint"] = joint_opt.state_dict()
    else:
        if combat_actor_opt is not None:
            optimizers["combat_actor"] = combat_actor_opt.state_dict()
        if combat_critic_opt is not None:
            optimizers["combat_critic"] = combat_critic_opt.state_dict()
        if macro_actor_opt is not None:
            optimizers["macro_actor"] = macro_actor_opt.state_dict()
        if macro_critic_opt is not None:
            optimizers["macro_critic"] = macro_critic_opt.state_dict()

    payload: dict[str, object] = {
        "iteration": iteration,
        "updates": updates,
        "combat_actor": combat_actor.state_dict(),
        "combat_critic": combat_critic.state_dict(),
        "macro_actor": macro_actor.state_dict(),
        "macro_critic": macro_critic.state_dict(),
        "config": config,
    }
    if optimizers:
        payload["optimizers"] = optimizers
    if rng_state is not None:
        payload["rng_state"] = rng_state
    if progress is not None:
        payload["progress"] = progress

    tmp = path.with_suffix(".tmp")
    torch.save(payload, tmp)
    tmp.replace(path)


def main(argv: list[str] | None = None) -> None:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--run-id", required=True)
    p.add_argument("--validation-seeds", type=Path, required=True)
    p.add_argument("--objective", choices=("act1", "heart"), default="act1")
    p.add_argument("--output-root", type=Path, default=Path("rl/wandb"))
    p.add_argument("--device", choices=("cpu", "cuda"), default="cuda")
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--batch-size", type=int, default=64)
    p.add_argument("--updates", type=int, default=400)
    p.add_argument(
        "--accepted-updates",
        type=int,
        default=None,
        help="Stop after this many accepted PPO updates (aligns eval/probe cadence to accepted updates)",
    )
    p.add_argument("--eval-every", type=int, default=20)
    p.add_argument("--max-hours", type=float, default=None)
    p.add_argument("--max-actions", type=int, default=None)
    p.add_argument(
        "--lr-actor",
        type=float,
        default=None,
        help="Actor Adam learning rate (default: inverse-width 1e-4 * 64 / --width)",
    )
    p.add_argument("--lr-critic", type=float, default=1e-3)
    p.add_argument("--entropy-coef", type=float, default=0.01)
    p.add_argument("--macro-entropy-coef", type=float, default=None)
    p.add_argument("--width", type=int, default=64)
    p.add_argument("--layers", type=int, default=2)
    p.add_argument("--ppo-epochs", type=int, default=4)
    p.add_argument("--critic-epochs", type=int, default=None, help="Critic update epochs per batch (default: --ppo-epochs)")
    p.add_argument("--target-kl", type=float, default=None, help="Stop further actor PPO epochs after an epoch exceeds this KL")
    p.add_argument("--shared-macro-backbone", action="store_true", help="Share transformer backbone between MacroActor and MacroCritic")
    p.add_argument(
        "--shared-transformer",
        action="store_true",
        help="Share one transformer trunk across all 4 tasks (separate combat/macro input encoders and 4 heads)",
    )
    p.add_argument(
        "--grad-probe-every",
        type=int,
        default=0,
        help="Run diagnostic shared-transformer gradient interference probe every N accepted updates (0 = off)",
    )
    p.add_argument(
        "--combat-scorer",
        choices=("dot", "scaled_dot", "qk_norm"),
        default="dot",
        help="CombatActor action scoring head: dot (unscaled), scaled_dot (1/sqrt(d)), or qk_norm (non-affine LN + 1/sqrt(d))",
    )
    p.add_argument(
        "--actor-residual-scale",
        default="1.0",
        help="Residual branch multiplier for combat/macro actor pre-LN transformer layers ('inv_sqrt_2l' or positive float; critics unchanged)",
    )
    p.add_argument(
        "--checkpoint-every",
        type=int,
        default=0,
        help="Save periodic snapshot checkpoints ckpt_upd_<NNNN>.pt every N accepted updates (0 = off)",
    )
    p.add_argument("--vf-coef", type=float, default=0.5, help="Value loss weight when sharing a backbone")
    p.add_argument("--macro-logit-cap", type=float, default=None, help="Optional soft cap on MacroActor family logits via cap * tanh(z / cap)")
    p.add_argument("--minibatch-size", type=int, default=512)
    p.add_argument("--issue", type=int, default=None, help="GitHub issue number (derives W&B group issue-<N>)")
    p.add_argument("--wandb-project", default=DEFAULT_WANDB_PROJECT)
    p.add_argument("--wandb-group", default=None)
    p.add_argument("--wandb-mode", choices=("online", "offline", "disabled"), default="online")
    p.add_argument(
        "--collect-workers",
        type=int,
        default=None,
        help="Native Rust rollout threads (0 = pure-Python reference collector; default: auto)",
    )
    p.add_argument(
        "--precision",
        choices=("fp32", "fp16"),
        default="fp32",
        help="PPO encoder compute precision on CUDA (rollouts and baseline eval always run in FP32)",
    )
    p.add_argument("--no-compile", action="store_true", help="Disable torch.compile on CUDA encoders")
    p.add_argument(
        "--resume",
        type=Path,
        default=None,
        help="Resume training from a saved checkpoint (restores weights, optimizers, RNG, and training progress)",
    )
    args = p.parse_args(argv)

    if args.macro_logit_cap is not None and args.macro_logit_cap <= 0.0:
        raise ValueError(f"--macro-logit-cap must be > 0, got {args.macro_logit_cap}")
    if args.shared_transformer and args.shared_macro_backbone:
        raise ValueError("--shared-transformer and --shared-macro-backbone are mutually exclusive")
    if args.accepted_updates is not None and args.accepted_updates < 0:
        raise ValueError(f"--accepted-updates must be >= 0, got {args.accepted_updates}")
    if args.grad_probe_every < 0:
        raise ValueError(f"--grad-probe-every must be >= 0, got {args.grad_probe_every}")
    if args.checkpoint_every < 0:
        raise ValueError(f"--checkpoint-every must be >= 0, got {args.checkpoint_every}")
    lr_actor = default_actor_lr(args.width) if args.lr_actor is None else args.lr_actor
    if lr_actor <= 0.0:
        raise ValueError(f"--lr-actor must be > 0, got {lr_actor}")
    actor_residual_scale = parse_actor_residual_scale(args.actor_residual_scale, args.layers)
    if actor_residual_scale != 1.0 and (args.shared_transformer or args.shared_macro_backbone):
        raise ValueError("--actor-residual-scale != 1.0 cannot be combined with shared actor/critic backbones")

    if args.collect_workers is None:
        args.collect_workers = min(12, max(1, (os.cpu_count() or 1) // 2))

    objective: Objective = args.objective
    hl_vmin = -2.0 if objective == "heart" else -1.0
    hl_vmax = 46.0 if objective == "heart" else 8.0
    max_actions = (
        (MAX_ACTIONS_HEART if objective == "heart" else MAX_ACTIONS_ACT1)
        if args.max_actions is None
        else args.max_actions
    )
    device = torch.device(args.device)
    if device.type == "cuda" and not torch.cuda.is_available():
        raise RuntimeError("CUDA requested but unavailable")

    torch.manual_seed(args.seed)
    py_rng = random.Random(args.seed)
    np_rng = np.random.default_rng(args.seed)

    val_seeds = load_validation_seeds(args.validation_seeds)
    val_seed_set = set(val_seeds)

    resume_ckpt: dict | None = None
    if args.resume is not None:
        if not args.resume.exists():
            raise FileNotFoundError(f"--resume checkpoint not found: {args.resume}")
        resume_ckpt = torch.load(args.resume, map_location="cpu", weights_only=False)
        rcfg = resume_ckpt.get("config", {})
        checks = [
            ("objective", rcfg.get("objective"), objective),
            ("width", rcfg.get("width"), args.width),
            ("layers", rcfg.get("layers"), args.layers),
            ("combat_scorer", rcfg.get("combat_scorer", "dot"), args.combat_scorer),
            ("shared_transformer", bool(rcfg.get("shared_transformer", False)), args.shared_transformer),
            ("shared_macro_backbone", bool(rcfg.get("shared_macro_backbone", False)), args.shared_macro_backbone),
        ]
        for fname, old_v, new_v in checks:
            if old_v is not None and old_v != new_v:
                raise ValueError(f"--resume mismatch on {fname}: checkpoint={old_v!r} vs cli={new_v!r}")
        old_rs = float(rcfg.get("effective_actor_residual_scale", 1.0))
        if abs(old_rs - actor_residual_scale) > 1e-9:
            raise ValueError(
                f"--resume mismatch on effective_actor_residual_scale: checkpoint={old_rs!r} vs cli={actor_residual_scale!r}"
            )

    out_dir = args.output_root / args.run_id
    out_dir.mkdir(parents=True, exist_ok=(resume_ckpt is not None))

    if args.shared_transformer:
        combat_actor = CombatActor(width=args.width, layers=args.layers, scorer=args.combat_scorer).to(device)
        combat_critic = CombatCritic(
            width=args.width,
            layers=args.layers,
            backbone=combat_actor.backbone,
            v_min=hl_vmin,
            v_max=hl_vmax,
            num_bins=HL_GAUSS_BINS,
            sigma_ratio=HL_GAUSS_SIGMA_RATIO,
        ).to(device)
        macro_actor = MacroActor(
            width=args.width,
            layers=args.layers,
            shared_encoder=combat_actor.backbone.encoder,
            shared_norm=combat_actor.backbone.norm,
            logit_cap=args.macro_logit_cap,
        ).to(device)
        macro_critic = MacroCritic(
            width=args.width,
            layers=args.layers,
            backbone=macro_actor.backbone,
            v_min=hl_vmin,
            v_max=hl_vmax,
            num_bins=HL_GAUSS_BINS,
            sigma_ratio=HL_GAUSS_SIGMA_RATIO,
        ).to(device)
        shared_transformer_params: list[torch.nn.Parameter] | None = unique_parameters(
            combat_actor.backbone.encoder, combat_actor.backbone.norm
        )
    else:
        combat_actor = CombatActor(
            width=args.width,
            layers=args.layers,
            scorer=args.combat_scorer,
            residual_scale=actor_residual_scale,
        ).to(device)
        combat_critic = CombatCritic(
            width=args.width,
            layers=args.layers,
            v_min=hl_vmin,
            v_max=hl_vmax,
            num_bins=HL_GAUSS_BINS,
            sigma_ratio=HL_GAUSS_SIGMA_RATIO,
        ).to(device)
        macro_actor = MacroActor(
            width=args.width,
            layers=args.layers,
            logit_cap=args.macro_logit_cap,
            residual_scale=actor_residual_scale,
        ).to(device)
        macro_critic = MacroCritic(
            width=args.width,
            layers=args.layers,
            backbone=macro_actor.backbone if args.shared_macro_backbone else None,
            v_min=hl_vmin,
            v_max=hl_vmax,
            num_bins=HL_GAUSS_BINS,
            sigma_ratio=HL_GAUSS_SIGMA_RATIO,
        ).to(device)
        shared_transformer_params = None

    if device.type == "cuda" and not args.no_compile:
        combat_actor.backbone.compile_encoder()
        if not args.shared_transformer:
            combat_critic.backbone.compile_encoder()
        macro_actor.backbone.compile_encoder()
        if not args.shared_macro_backbone and not args.shared_transformer:
            macro_critic.backbone.compile_encoder()

    use_fused = device.type == "cuda"
    joint_opt: torch.optim.Optimizer | None = None
    if args.shared_transformer:
        trunk_and_actor_params = unique_parameters(combat_actor, macro_actor)
        critic_head_params = unique_parameters(combat_critic.value_head, macro_critic.value_head)
        all_unique = unique_parameters(combat_actor, combat_critic, macro_actor, macro_critic)
        if len(trunk_and_actor_params) + len(critic_head_params) != len(all_unique):
            raise RuntimeError("Shared-transformer optimizer parameter partition mismatch")
        joint_opt = torch.optim.Adam(
            [
                {"params": trunk_and_actor_params, "lr": lr_actor},
                {"params": critic_head_params, "lr": args.lr_critic},
            ],
            fused=use_fused,
        )
        combat_actor_opt = joint_opt
        combat_critic_opt: torch.optim.Optimizer | None = None
        macro_actor_opt = joint_opt
        macro_critic_opt: torch.optim.Optimizer | None = None
    elif args.shared_macro_backbone:
        combat_actor_opt = torch.optim.Adam(combat_actor.parameters(), lr=lr_actor, fused=use_fused)
        combat_critic_opt = torch.optim.Adam(combat_critic.parameters(), lr=args.lr_critic, fused=use_fused)
        macro_actor_opt = torch.optim.Adam(
            [
                {"params": list(macro_actor.parameters()), "lr": lr_actor},
                {"params": list(macro_critic.value_head.parameters()), "lr": args.lr_critic},
            ],
            fused=use_fused,
        )
        macro_critic_opt = None
    else:
        combat_actor_opt = torch.optim.Adam(combat_actor.parameters(), lr=lr_actor, fused=use_fused)
        combat_critic_opt = torch.optim.Adam(combat_critic.parameters(), lr=args.lr_critic, fused=use_fused)
        macro_actor_opt = torch.optim.Adam(macro_actor.parameters(), lr=lr_actor, fused=use_fused)
        macro_critic_opt = torch.optim.Adam(macro_critic.parameters(), lr=args.lr_critic, fused=use_fused)

    if args.shared_transformer:
        if joint_opt is None:
            raise RuntimeError("Missing joint_opt for shared transformer")
    if resume_ckpt is not None:
        combat_actor.load_state_dict(resume_ckpt["combat_actor"], strict=True)
        combat_critic.load_state_dict(resume_ckpt["combat_critic"], strict=True)
        macro_actor.load_state_dict(resume_ckpt["macro_actor"], strict=True)
        macro_critic.load_state_dict(resume_ckpt["macro_critic"], strict=True)
        opts_sd = resume_ckpt.get("optimizers")
        if not isinstance(opts_sd, dict) or not opts_sd:
            raise ValueError(f"--resume checkpoint {args.resume} has no saved optimizer states")
        if joint_opt is not None:
            if "joint" not in opts_sd:
                raise ValueError(f"--resume checkpoint {args.resume} missing 'joint' optimizer state")
            _load_optimizer_state(joint_opt, opts_sd["joint"], device)
        else:
            for key, opt_obj in (
                ("combat_actor", combat_actor_opt),
                ("combat_critic", combat_critic_opt),
                ("macro_actor", macro_actor_opt),
                ("macro_critic", macro_critic_opt),
            ):
                if opt_obj is not None:
                    if key not in opts_sd:
                        raise ValueError(f"--resume checkpoint {args.resume} missing {key!r} optimizer state")
                    _load_optimizer_state(opt_obj, opts_sd[key], device)
        if isinstance(resume_ckpt.get("rng_state"), dict):
            _restore_rng_state(resume_ckpt["rng_state"], py_rng, np_rng, device)

    wandb_group = derive_wandb_group(args.issue, args.wandb_group)
    cli_config = {k: str(v) if isinstance(v, Path) else v for k, v in vars(args).items()}
    cli_config["max_actions"] = max_actions
    cli_config["effective_macro_entropy_coef"] = (
        args.entropy_coef if args.macro_entropy_coef is None else args.macro_entropy_coef
    )
    cli_config["effective_lr_actor"] = lr_actor
    cli_config["effective_actor_residual_scale"] = actor_residual_scale
    cli_config["effective_critic_epochs"] = args.ppo_epochs if args.critic_epochs is None else args.critic_epochs
    cli_config["gae_lambda"] = GAE_LAMBDA
    cli_config["hl_gauss"] = True
    cli_config["hl_gauss_bins"] = HL_GAUSS_BINS
    cli_config["hl_gauss_sigma_ratio"] = HL_GAUSS_SIGMA_RATIO
    cli_config["hl_gauss_vmin"] = hl_vmin
    cli_config["hl_gauss_vmax"] = hl_vmax
    cli_config["params_total"] = count_unique_params(combat_actor, combat_critic, macro_actor, macro_critic)
    cli_config["params_shared_transformer"] = (
        count_unique_params(combat_actor.backbone.encoder, combat_actor.backbone.norm)
        if args.shared_transformer
        else 0
    )
    cli_config["params_combat_actor"] = count_unique_params(combat_actor)
    cli_config["params_combat_critic"] = count_unique_params(combat_critic)
    cli_config["params_macro_actor"] = count_unique_params(macro_actor)
    cli_config["params_macro_critic"] = count_unique_params(macro_critic)
    config = collect_run_metadata(
        cli_config=cli_config,
        out_dir=out_dir,
        validation_seeds_path=args.validation_seeds,
        validation_seeds=val_seeds,
        device=device,
        issue=args.issue,
        wandb_project=args.wandb_project,
        wandb_group=wandb_group,
    )
    (out_dir / "config.json").write_text(json.dumps(config, indent=2) + "\n")

    tags = [f"objective:{objective}"]
    if args.issue is not None:
        tags.append(f"issue:{args.issue}")
    if args.shared_transformer:
        tags.append("arch:shared_transformer")
    if args.combat_scorer != "dot":
        tags.append(f"scorer:{args.combat_scorer}")
    if actor_residual_scale != 1.0:
        tags.append(f"res_scale:{actor_residual_scale:.4f}")
    resume_prog: dict = resume_ckpt.get("progress", {}) if (resume_ckpt is not None and isinstance(resume_ckpt.get("progress"), dict)) else {}
    resume_wandb_id = resume_prog.get("wandb_run_id") if isinstance(resume_prog.get("wandb_run_id"), str) else None
    tracker = WandbTracker(
        mode=args.wandb_mode,
        project=args.wandb_project,
        name=args.run_id,
        group=wandb_group,
        tags=tags,
        config=config,
        out_dir=out_dir,
        run_id=resume_wandb_id,
        resume="allow" if resume_wandb_id is not None else None,
    )
    if tracker.run_url:
        print(
            f"[WANDB] run={tracker.run_url}" + (f" group={tracker.group_url}" if tracker.group_url else ""),
            flush=True,
        )

    ppo_cfg = PPOConfig(
        epochs=args.ppo_epochs,
        critic_epochs=args.critic_epochs,
        minibatch_size=args.minibatch_size,
        entropy_coef=args.entropy_coef,
        macro_entropy_coef=args.macro_entropy_coef,
        target_kl=args.target_kl,
        vf_coef=args.vf_coef,
        gae_lambda=GAE_LAMBDA,
        precision=args.precision,
    )

    started = time.monotonic()
    elapsed_offset_s = float(resume_prog.get("elapsed_s", 0.0)) if resume_ckpt is not None else 0.0
    deadline = (
        started + max(0.0, args.max_hours * 3600.0 - elapsed_offset_s)
        if args.max_hours is not None
        else math.inf
    )
    metrics_path = out_dir / "metrics.jsonl"
    raw_bk = resume_prog.get("best_key") if resume_ckpt is not None else None
    best_key: tuple[float, ...] | None = tuple(float(v) for v in raw_bk) if isinstance(raw_bk, (list, tuple)) else None
    start_iteration = int(resume_ckpt["iteration"]) if resume_ckpt is not None else 0
    optimizer_updates = int(resume_ckpt["updates"]) if resume_ckpt is not None else 0
    skipped_batches = int(resume_prog.get("skipped_batches", 0)) if resume_ckpt is not None else 0
    total_train_episodes = int(resume_prog.get("total_train_episodes", 0)) if resume_ckpt is not None else 0
    last_iteration = start_iteration
    if resume_ckpt is not None:
        print(
            f"[RESUME] Loaded {args.resume} (it={start_iteration}, upd={optimizer_updates}, "
            f"skip={skipped_batches}, elapsed={elapsed_offset_s/3600.0:.2f}h)",
            flush=True,
        )

    pool = (
        RustRolloutCollector(num_threads=args.collect_workers, hang_dump_dir=out_dir)
        if args.collect_workers > 0
        else None
    )

    def collect_batch(seeds: list[str], pseeds: list[int], *, greedy: bool, record_steps: bool) -> CollectedBatch:
        if pool is not None:
            return pool.collect(
                seeds,
                pseeds,
                combat_actor,
                macro_actor,
                device=device,
                objective=objective,
                greedy=greedy,
                max_actions=max_actions,
                record_steps=record_steps,
            )
        return collect_episodes(
            seeds,
            pseeds,
            combat_actor,
            macro_actor,
            device=device,
            objective=objective,
            greedy=greedy,
            max_actions=max_actions,
            record_steps=record_steps,
        )

    try:
        mfile_mode = "a" if (resume_ckpt is not None and metrics_path.exists()) else "x"
        with metrics_path.open(mfile_mode) as mfile:

            def current_elapsed_s() -> float:
                return elapsed_offset_s + (time.monotonic() - started)

            def current_progress() -> dict[str, object]:
                return {
                    "skipped_batches": skipped_batches,
                    "total_train_episodes": total_train_episodes,
                    "elapsed_s": current_elapsed_s(),
                    "best_key": list(best_key) if best_key is not None else None,
                    "last_eval_marker": last_eval_marker,
                    "wandb_run_id": tracker.run_id,
                    "probe_cos_history": probe_cos_history,
                }

            def save_state(path: Path, iteration: int) -> None:
                save_checkpoint(
                    path,
                    iteration=iteration,
                    updates=optimizer_updates,
                    combat_actor=combat_actor,
                    combat_critic=combat_critic,
                    macro_actor=macro_actor,
                    macro_critic=macro_critic,
                    config=config,
                    joint_opt=joint_opt,
                    combat_actor_opt=combat_actor_opt,
                    combat_critic_opt=combat_critic_opt,
                    macro_actor_opt=macro_actor_opt,
                    macro_critic_opt=macro_critic_opt,
                    rng_state=_capture_rng_state(py_rng, np_rng, device),
                    progress=current_progress(),
                )

            def log_row(row: dict) -> None:
                clean = {k: (None if isinstance(v, float) and math.isnan(v) else v) for k, v in row.items()}
                mfile.write(json.dumps(clean) + "\n")
                mfile.flush()
                tracker.log(row, step=int(row["iteration"]))

            def run_eval(iteration: int) -> float:
                nonlocal best_key
                t0 = time.monotonic()
                eps = collect_batch(
                    val_seeds, [100000 + i for i in range(len(val_seeds))], greedy=True, record_steps=False
                ).episodes
                stats = summarize_episodes(eps, time.monotonic() - t0)
                row = {
                    "kind": "eval",
                    "iteration": iteration,
                    "updates": optimizer_updates,
                    "elapsed_s": current_elapsed_s(),
                    **{f"val/{k}": v for k, v in stats.items()},
                }
                log_row(row)
                if objective == "heart":
                    print(
                        f"[EVAL it={iteration:4d} upd={optimizer_updates:4d} t={row['elapsed_s']/60:5.1f}m] "
                        f"heart={stats['heart_win_rate']:.1%} ({int(stats['heart_wins'])}/{len(val_seeds)}) "
                        f"a1/a2/a3/a4={stats['act1_clear_rate']:.0%}/{stats['act2_clear_rate']:.0%}/{stats['act3_clear_rate']:.0%}/{stats['act4_entry_rate']:.0%} "
                        f"keys={stats['all_keys_rate']:.0%} floor={stats['mean_floor']:.2f} rew={stats['mean_reward']:.2f} "
                        f"optSm={_fmt(stats['rest_opt_smith_rate'], '.1%')} "
                        f"pSm(0-25/100)={_fmt(stats['p_smith_00_25'], '.2f')}/{_fmt(stats['rest_fullhp_p_smith_mean'], '.2f')} "
                        f"err={int(stats['errors'])} cut={int(stats['cutoffs'])} ({stats['episodes_per_sec']:.1f} ep/s)",
                        flush=True,
                    )
                    key: tuple[float, ...] = (
                        stats["heart_win_rate"],
                        stats["act4_entry_rate"],
                        stats["act3_clear_rate"],
                        -stats["cutoffs"],
                        stats["mean_reward"],
                    )
                else:
                    print(
                        f"[EVAL it={iteration:4d} upd={optimizer_updates:4d} t={row['elapsed_s']/60:5.1f}m] "
                        f"clear={stats['act1_clear_rate']:.1%} ({int(stats['act1_clears'])}/{len(val_seeds)}) "
                        f"floor={stats['mean_floor']:.2f} rew={stats['mean_reward']:.2f} "
                        f"deck={stats['mean_deck_size']:.1f}(+{stats['mean_upgrades']:.1f}) "
                        f"take={stats['card_take_rate']:.0%} optSmith={_fmt(stats['rest_opt_smith_rate'], '.1%')} "
                        f"pSm(0-25/100)={_fmt(stats['p_smith_00_25'], '.2f')}/{_fmt(stats['rest_fullhp_p_smith_mean'], '.2f')} "
                        f"fullHpHeal={_fmt(stats['rest_fullhp_heal_rate'], '.0%')} "
                        f"err={int(stats['errors'])} cut={int(stats['cutoffs'])} "
                        f"({stats['episodes_per_sec']:.1f} ep/s)",
                        flush=True,
                    )
                    key = (stats["act1_clear_rate"], -stats["cutoffs"], stats["mean_reward"])
                if stats["errors"] == 0 and (best_key is None or key > best_key):
                    best_key = key
                    best_path = out_dir / "best.pt"
                    save_state(best_path, iteration)
                    tracker.update_summary(
                        {
                            "best_iteration": iteration,
                            "best_updates": optimizer_updates,
                            "best_checkpoint": str(best_path.resolve()),
                            **{f"best/{k}": v for k, v in stats.items()},
                        }
                    )
                return stats["heart_win_rate"] if objective == "heart" else stats["act1_clear_rate"]

            if device.type == "cuda":
                torch.cuda.reset_peak_memory_stats(device)
            raw_hist = resume_prog.get("probe_cos_history") if resume_ckpt is not None else None
            probe_cos_history: dict[str, list[float]] = {
                pair_name: list(raw_hist.get(pair_name, [])) if isinstance(raw_hist, dict) else []
                for _, _, pair_name in GRAD_PROBE_PAIRS
            }
            max_iterations = args.updates if args.accepted_updates is None else max(args.updates, args.accepted_updates * 4)
            last_eval_marker = int(resume_prog.get("last_eval_marker", 0)) if resume_ckpt is not None else 0

            if resume_ckpt is None:
                run_eval(0)
            for iteration in range(start_iteration + 1, max_iterations + 1):
                if args.accepted_updates is not None and optimizer_updates >= args.accepted_updates:
                    break
                if time.monotonic() >= deadline:
                    break
                train_seeds: list[str] = []
                policy_seeds: list[int] = []
                for _ in range(args.batch_size):
                    s = str(py_rng.getrandbits(63))
                    while s in val_seed_set:
                        s = str(py_rng.getrandbits(63))
                    train_seeds.append(s)
                    policy_seeds.append(py_rng.getrandbits(63))

                t0 = time.monotonic()
                collected = collect_batch(train_seeds, policy_seeds, greedy=False, record_steps=True)
                eps = collected.episodes
                coll_s = time.monotonic() - t0
                ep_stats = summarize_episodes(eps, coll_s)
                total_train_episodes += len(eps)

                t1 = time.monotonic()
                incomplete = any(ep.total_reward is None for ep in eps)
                if incomplete:
                    skipped_batches += 1
                    upd_stats: dict[str, float] = {"batch_discarded": 1.0}
                    errs = [ep.error for ep in eps if ep.error is not None]
                    print(
                        f"[WARN it={iteration:4d}] Quarantined batch (err={int(ep_stats['errors'])}, "
                        f"cut={int(ep_stats['cutoffs'])}) sample_err={errs[0] if errs else None}",
                        flush=True,
                    )
                else:
                    next_upd = optimizer_updates + 1
                    do_probe = (
                        args.shared_transformer
                        and args.grad_probe_every > 0
                        and (next_upd % args.grad_probe_every == 0)
                    )
                    probe_seed = (args.seed * 1_000_003 + next_upd * 97) & ((1 << 63) - 1)
                    upd_stats = ppo_update(
                        collected,
                        combat_actor,
                        combat_critic,
                        macro_actor,
                        macro_critic,
                        combat_actor_opt,
                        combat_critic_opt,
                        macro_actor_opt,
                        macro_critic_opt,
                        ppo_cfg,
                        np_rng,
                        device,
                        joint_opt=joint_opt,
                        shared_transformer_params=shared_transformer_params,
                        run_grad_probe=do_probe,
                        grad_probe_seed=probe_seed,
                    )
                    if do_probe:
                        for _, _, pair_name in GRAD_PROBE_PAIRS:
                            val = upd_stats.get(f"grad_probe/cos_{pair_name}", float("nan"))
                            hist = probe_cos_history[pair_name]
                            if not math.isnan(val):
                                hist.append(val)
                            if hist:
                                upd_stats[f"grad_probe/rolling_med_{pair_name}"] = float(np.median(hist[-10:]))
                                upd_stats[f"grad_probe/neg_frac_{pair_name}"] = sum(v < 0.0 for v in hist) / len(hist)
                            else:
                                upd_stats[f"grad_probe/rolling_med_{pair_name}"] = float("nan")
                                upd_stats[f"grad_probe/neg_frac_{pair_name}"] = float("nan")
                    upd_stats["batch_discarded"] = 0.0
                    optimizer_updates += 1
                upd_s = time.monotonic() - t1
                last_iteration = iteration

                row = {
                    "kind": "train",
                    "iteration": iteration,
                    "updates": optimizer_updates,
                    "skipped_batches": skipped_batches,
                    "elapsed_s": current_elapsed_s(),
                    "update_seconds": upd_s,
                    **{f"train/{k}": v for k, v in ep_stats.items()},
                    **{f"train/{k}": v for k, v in upd_stats.items()},
                }
                if device.type == "cuda":
                    row["cuda/peak_alloc_mb"] = torch.cuda.max_memory_allocated(device) / (1024.0 * 1024.0)
                    row["cuda/peak_reserved_mb"] = torch.cuda.max_memory_reserved(device) / (1024.0 * 1024.0)
                log_row(row)

                if iteration == 1 or iteration % 10 == 0:
                    print(
                        f"[TRN  it={iteration:4d} upd={optimizer_updates:4d} skip={skipped_batches}] "
                        f"clr={ep_stats['act1_clear_rate']:.1%} fl={ep_stats['mean_floor']:.2f} "
                        f"cR2={_fmt(upd_stats.get('combat/critic_r2', float('nan')), '+.2f')}->{_fmt(upd_stats.get('combat/critic_r2_post', float('nan')), '+.2f')} "
                        f"mR2={_fmt(upd_stats.get('macro/critic_r2', float('nan')), '+.2f')}->{_fmt(upd_stats.get('macro/critic_r2_post', float('nan')), '+.2f')} "
                        f"cKL={_fmt(upd_stats.get('combat/approx_kl', float('nan')), '.4f')} "
                        f"mKL={_fmt(upd_stats.get('macro/approx_kl', float('nan')), '.4f')} "
                        f"pSm={_fmt(ep_stats['rest_opt_p_smith_mean'], '.2f')} "
                        f"coll={coll_s:.1f}s upd={upd_s:.1f}s ({ep_stats['actions_per_sec']:.0f} act/s)",
                        flush=True,
                    )

                should_eval = (
                    (not incomplete and optimizer_updates > 0 and optimizer_updates % args.eval_every == 0)
                    if args.accepted_updates is not None
                    else (iteration % args.eval_every == 0)
                )
                if should_eval:
                    run_eval(iteration)
                    last_eval_marker = optimizer_updates if args.accepted_updates is not None else iteration
                    save_state(out_dir / "latest.pt", iteration)
                elif not incomplete and optimizer_updates > 0 and optimizer_updates % 25 == 0:
                    save_state(out_dir / "latest.pt", iteration)

                if not incomplete and args.checkpoint_every > 0 and optimizer_updates > 0 and optimizer_updates % args.checkpoint_every == 0:
                    save_state(out_dir / f"ckpt_upd_{optimizer_updates:04d}.pt", iteration)

            latest_path = out_dir / "latest.pt"
            cur_marker = optimizer_updates if args.accepted_updates is not None else last_iteration
            if cur_marker > 0 and cur_marker != last_eval_marker and time.monotonic() < deadline:
                run_eval(last_iteration)
                last_eval_marker = cur_marker
            save_state(latest_path, last_iteration)
    finally:
        if pool is not None:
            pool.close()
        wall_s = elapsed_offset_s + (time.monotonic() - started)
        summary_data: dict[str, object] = {
            "wall_seconds": wall_s,
            "wall_minutes": wall_s / 60.0,
            "final_iteration": last_iteration,
            "optimizer_updates": optimizer_updates,
            "skipped_batches": skipped_batches,
            "total_train_episodes": total_train_episodes,
            "checkpoint_dir": str(out_dir.resolve()),
            "latest_checkpoint": str((out_dir / "latest.pt").resolve()),
        }
        if device.type == "cuda":
            summary_data["cuda/peak_alloc_mb"] = torch.cuda.max_memory_allocated(device) / (1024.0 * 1024.0)
            summary_data["cuda/peak_reserved_mb"] = torch.cuda.max_memory_reserved(device) / (1024.0 * 1024.0)
        tracker.update_summary(summary_data)
        tracker.finish()


if __name__ == "__main__":
    main()
