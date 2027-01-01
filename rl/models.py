"""Four independent networks: CombatActor, CombatCritic, MacroActor, MacroCritic."""

import math
from typing import Literal

import numpy as np
import torch
import torch.nn.functional as F
from torch import Tensor, nn

from combat_encoder import CombatActionEncoder, CombatBatch, CombatTransformer
from macro_encoder import MACRO_NUMBERS, MACRO_VOCABULARY, MacroBatch

_SQRT2 = math.sqrt(2.0)
HL_GAUSS_BINS = 51
HL_GAUSS_SIGMA_RATIO = 0.75


def hl_gauss_edges(v_min: float, v_max: float, num_bins: int) -> Tensor:
    if num_bins < 2 or v_max <= v_min:
        raise ValueError(f"Invalid HL-Gauss support: [{v_min}, {v_max}] with {num_bins} bins")
    return torch.linspace(v_min, v_max, num_bins + 1, dtype=torch.float32)


def hl_gauss_target_probs(targets: Tensor, edges: Tensor, sigma: float) -> Tensor:
    """Exact Farebrother et al. (2024) HL-Gauss histogram targets over bin edges."""
    v_min = edges[0]
    v_max = edges[-1]
    y = targets.to(edges.dtype).clamp(min=v_min, max=v_max).unsqueeze(-1)
    cdf = 0.5 * (1.0 + torch.erf((edges.unsqueeze(0) - y) / (_SQRT2 * sigma)))
    probs = (cdf[:, 1:] - cdf[:, :-1]).clamp_min(0.0)
    return probs / probs.sum(dim=-1, keepdim=True).clamp_min(1e-12)


def _init_hl_gauss_head(head: nn.Linear, edges: Tensor, init_center: float = 0.5, init_sigma: float = 1.5, uniform_mix: float = 0.02) -> None:
    """Zero-weight init with gentle prior near `init_center` and well-conditioned tail logits."""
    nn.init.zeros_(head.weight)
    with torch.no_grad():
        prior = hl_gauss_target_probs(torch.tensor([init_center], dtype=edges.dtype), edges, init_sigma)[0]
        prior = (1.0 - uniform_mix) * prior + uniform_mix / float(len(prior))
        log_prior = prior.clamp_min(1e-6).log()
        head.bias.copy_(log_prior - log_prior.max())


def _sample_categorical_inverse_cdf(probs: Tensor, uniforms: Tensor) -> Tensor:
    """Exact vectorized per-row categorical sampling from uniform draws in [0, 1)."""
    cdf = probs.cumsum(dim=-1)
    cdf = cdf / cdf[:, -1:].clamp_min(1e-12)
    u = uniforms.clamp(min=0.0, max=1.0 - 1e-7).unsqueeze(-1)
    return (cdf <= u).sum(dim=-1).clamp(max=probs.shape[-1] - 1)


def unique_parameters(*modules: nn.Module) -> list[nn.Parameter]:
    """Return deduplicated parameters across modules preserving discovery order."""
    seen: set[int] = set()
    params: list[nn.Parameter] = []
    for mod in modules:
        for p in mod.parameters():
            pid = id(p)
            if pid not in seen:
                seen.add(pid)
                params.append(p)
    return params


def count_unique_params(*modules: nn.Module) -> int:
    return sum(p.numel() for p in unique_parameters(*modules))


CombatScorer = Literal["dot", "scaled_dot", "qk_norm"]


class CombatActor(nn.Module):
    """Independent (or optionally shared-backbone) combat policy network."""

    def __init__(
        self,
        width: int = 64,
        layers: int = 2,
        heads: int = 4,
        *,
        scorer: CombatScorer = "dot",
        backbone: CombatTransformer | None = None,
        shared_encoder: nn.TransformerEncoder | None = None,
        shared_norm: nn.LayerNorm | None = None,
        residual_scale: float = 1.0,
    ) -> None:
        super().__init__()
        if scorer not in ("dot", "scaled_dot", "qk_norm"):
            raise ValueError(f"Unsupported combat scorer: {scorer}")
        self.scorer: CombatScorer = scorer
        self._score_scale: float = 1.0 if scorer == "dot" else (1.0 / math.sqrt(width))
        self.backbone = (
            CombatTransformer(
                width=width,
                layers=layers,
                heads=heads,
                shared_encoder=shared_encoder,
                shared_norm=shared_norm,
                residual_scale=residual_scale,
            )
            if backbone is None
            else backbone
        )
        self.policy_query = nn.Linear(width, width)
        self.action_encoder = CombatActionEncoder(width=width)
        if scorer != "qk_norm":
            nn.init.zeros_(self.policy_query.weight)
            nn.init.zeros_(self.policy_query.bias)

    def _raw_scores(self, batch: CombatBatch[Tensor]) -> tuple[Tensor, Tensor, Tensor, Tensor]:
        state, features = self.backbone(batch)
        action_vecs, valid = self.action_encoder(batch, features)
        q_raw = self.policy_query(state)
        if self.scorer == "qk_norm":
            w = q_raw.shape[-1]
            q_s = F.layer_norm(q_raw, (w,))
            a_s = F.layer_norm(action_vecs, (w,))
            raw = torch.bmm(a_s, q_s.unsqueeze(-1)).squeeze(-1) * self._score_scale
        elif self.scorer == "scaled_dot":
            raw = torch.bmm(action_vecs, q_raw.unsqueeze(-1)).squeeze(-1) * self._score_scale
        else:
            raw = torch.bmm(action_vecs, q_raw.unsqueeze(-1)).squeeze(-1)
        return raw, valid, q_raw, action_vecs

    def logits(self, batch: CombatBatch[Tensor], *, check_finite: bool = True) -> tuple[Tensor, Tensor]:
        raw, valid, _, _ = self._raw_scores(batch)
        if check_finite and not bool(torch.isfinite(raw).all().item()):
            raise ValueError("Non-finite raw combat logits")
        return raw.masked_fill(~valid, -torch.inf), valid

    def act(
        self,
        batch: CombatBatch[Tensor],
        *,
        greedy: bool = False,
        uniforms: np.ndarray | None = None,
    ) -> tuple[list[int], list[float]]:
        raw, valid, _, _ = self._raw_scores(batch)
        masked_logits = raw.masked_fill(~valid, -torch.inf)
        log_probs = F.log_softmax(masked_logits, dim=-1)
        probs = torch.where(valid, log_probs.exp(), torch.zeros_like(log_probs))
        if greedy:
            idx_t = masked_logits.argmax(dim=-1)
        elif uniforms is not None:
            idx_t = _sample_categorical_inverse_cdf(
                probs, torch.from_numpy(uniforms).to(device=masked_logits.device, dtype=probs.dtype)
            )
        else:
            safe_probs = torch.where(torch.isfinite(probs), probs, valid.to(probs.dtype))
            idx_t = torch.multinomial(safe_probs, 1).squeeze(-1)
        chosen_lp = log_probs.gather(1, idx_t.unsqueeze(1)).squeeze(1)
        if masked_logits.device.type == "cuda":
            flags = torch.stack(
                (
                    torch.isfinite(raw).all().float(),
                    valid.gather(1, idx_t.unsqueeze(1)).all().float(),
                )
            )
            host = torch.cat((idx_t.float(), chosen_lp, flags)).cpu().tolist()
            n = batch.bsize
            if host[-2] < 0.5:
                raise ValueError("Non-finite raw combat logits")
            if host[-1] < 0.5:
                raise ValueError("Sampled ineligible combat action")
            return [int(x) for x in host[:n]], host[n : 2 * n]
        if not bool(torch.isfinite(raw).all().item()):
            raise ValueError("Non-finite raw combat logits")
        if not bool(valid.gather(1, idx_t.unsqueeze(1)).all().item()):
            raise ValueError("Sampled ineligible combat action")
        return idx_t.cpu().tolist(), chosen_lp.cpu().tolist()

    def evaluate(self, batch: CombatBatch[Tensor], actions: Tensor, *, check_finite: bool = True) -> tuple[Tensor, Tensor]:
        masked_logits, valid = self.logits(batch, check_finite=check_finite)
        log_probs = F.log_softmax(masked_logits, dim=-1)
        probs = torch.where(valid, log_probs.exp(), torch.zeros_like(log_probs))
        chosen_lp = log_probs.gather(1, actions.unsqueeze(1)).squeeze(1)
        safe_lp = torch.where(valid, log_probs, torch.zeros_like(log_probs))
        return chosen_lp, -(probs * safe_lp).sum(dim=-1)

    def evaluate_with_diagnostics(
        self, batch: CombatBatch[Tensor], actions: Tensor
    ) -> tuple[Tensor, Tensor, Tensor, Tensor, Tensor, Tensor, Tensor, Tensor]:
        """Single-pass FP32 evaluation returning chosen log-probs plus scorer norm/logit accumulators."""
        raw, valid, q_raw, action_vecs = self._raw_scores(batch)
        masked_logits = raw.masked_fill(~valid, -torch.inf)
        log_probs = F.log_softmax(masked_logits, dim=-1)
        chosen_lp = log_probs.gather(1, actions.unsqueeze(1)).squeeze(1)

        q_norm_sum = q_raw.norm(dim=-1).sum()
        av_norms = action_vecs.norm(dim=-1)
        v_f = valid.to(raw.dtype)
        av_norm_sum = (av_norms * v_f).sum()
        valid_count = v_f.sum()
        safe_raw = torch.where(valid, raw, torch.zeros_like(raw))
        logit_sum = safe_raw.sum()
        logit_sq_sum = (safe_raw * safe_raw).sum()
        logit_max_abs = safe_raw.abs().max()
        row_max = raw.masked_fill(~valid, -torch.inf).max(dim=-1).values
        row_min = raw.masked_fill(~valid, torch.inf).min(dim=-1).values
        spread_sum = (row_max - row_min).sum()
        return chosen_lp, q_norm_sum, av_norm_sum, valid_count, logit_sum, logit_sq_sum, logit_max_abs, spread_sum


class CombatCritic(nn.Module):
    """Independent (or optionally shared-backbone) HL-Gauss distributional combat value network."""

    def __init__(
        self,
        width: int = 64,
        layers: int = 2,
        heads: int = 4,
        *,
        backbone: CombatTransformer | None = None,
        v_min: float = -2.0,
        v_max: float = 46.0,
        num_bins: int = HL_GAUSS_BINS,
        sigma_ratio: float = HL_GAUSS_SIGMA_RATIO,
    ) -> None:
        super().__init__()
        self.backbone = CombatTransformer(width=width, layers=layers, heads=heads) if backbone is None else backbone
        edges = hl_gauss_edges(v_min, v_max, num_bins)
        self._hl_sigma = sigma_ratio * float((v_max - v_min) / num_bins)
        self.register_buffer("_bin_edges", edges)
        self.register_buffer("_bin_centers", 0.5 * (edges[:-1] + edges[1:]))
        self.value_head = nn.Linear(width, num_bins)
        _init_hl_gauss_head(self.value_head, edges)

    def _raw_head(self, batch: CombatBatch[Tensor], *, check_finite: bool = True) -> Tensor:
        state, _ = self.backbone(batch)
        out = self.value_head(state)
        if check_finite and not bool(torch.isfinite(out).all().item()):
            raise ValueError("Non-finite combat critic output")
        return out

    def forward(self, batch: CombatBatch[Tensor], *, check_finite: bool = True) -> Tensor:
        out = self._raw_head(batch, check_finite=check_finite)
        centers = self.get_buffer("_bin_centers")
        return (F.softmax(out, dim=-1) * centers).sum(dim=-1)

    def value_loss(self, batch: CombatBatch[Tensor], targets: Tensor, *, check_finite: bool = False) -> Tensor:
        out = self._raw_head(batch, check_finite=check_finite)
        edges = self.get_buffer("_bin_edges")
        t_probs = hl_gauss_target_probs(targets, edges, self._hl_sigma)
        return -(t_probs * F.log_softmax(out, dim=-1)).sum(dim=-1)


class _MacroBackbone(nn.Module):
    def __init__(
        self,
        width: int = 64,
        layers: int = 2,
        heads: int = 4,
        *,
        shared_encoder: nn.TransformerEncoder | None = None,
        shared_norm: nn.LayerNorm | None = None,
        residual_scale: float = 1.0,
    ) -> None:
        super().__init__()
        if not math.isfinite(residual_scale) or residual_scale <= 0.0:
            raise ValueError(f"residual_scale must be finite and > 0, got {residual_scale}")
        self.residual_scale: float = float(residual_scale)
        self.embedding = nn.Embedding(MACRO_VOCABULARY, width, padding_idx=0)
        self.numbers = nn.Linear(MACRO_NUMBERS, width)
        if shared_encoder is None:
            layer = nn.TransformerEncoderLayer(
                d_model=width, nhead=heads, dim_feedforward=4 * width, dropout=0.0, norm_first=True, batch_first=True
            )
            self.encoder = nn.TransformerEncoder(layer, num_layers=layers, enable_nested_tensor=False)
        else:
            self.encoder = shared_encoder
        self.norm = nn.LayerNorm(width) if shared_norm is None else shared_norm
        self._amp_dtype: torch.dtype | None = None
        self._amp_allow_eval: bool = False
        object.__setattr__(self, "_encoder_fn", self._encode_sdpa)

    def _encode_sdpa(self, x: Tensor, padding: Tensor) -> Tensor:
        """Apply pre-norm encoder layers with explicit SDPA (preserves state_dict, faster than TransformerEncoder)."""
        bsize, seq_l, width = x.shape
        keep = (~padding)[:, None, None, :]
        for layer in self.encoder.layers:
            assert isinstance(layer, nn.TransformerEncoderLayer)
            sa = layer.self_attn
            assert sa.in_proj_weight is not None and sa.in_proj_bias is not None
            nhead = sa.num_heads
            head_dim = width // nhead
            h = layer.norm1(x)
            q, k, v = F.linear(h, sa.in_proj_weight, sa.in_proj_bias).chunk(3, dim=-1)
            q = q.view(bsize, seq_l, nhead, head_dim).transpose(1, 2)
            k = k.view(bsize, seq_l, nhead, head_dim).transpose(1, 2)
            v = v.view(bsize, seq_l, nhead, head_dim).transpose(1, 2)
            ctx = F.scaled_dot_product_attention(q, k, v, attn_mask=keep)
            ctx = ctx.transpose(1, 2).contiguous().view(bsize, seq_l, width)
            attn_out = F.linear(ctx, sa.out_proj.weight, sa.out_proj.bias)
            x = x + attn_out if self.residual_scale == 1.0 else x + self.residual_scale * attn_out
            ffn_out = layer.linear2(layer.activation(layer.linear1(layer.norm2(x))))
            x = x + ffn_out if self.residual_scale == 1.0 else x + self.residual_scale * ffn_out
        return x

    def set_amp_dtype(self, dtype: torch.dtype | None, *, allow_eval: bool = False) -> None:
        """Enable/disable CUDA autocast on the transformer encoder (training grad passes by default)."""
        self._amp_dtype = dtype
        self._amp_allow_eval = allow_eval and dtype is not None

    def compile_encoder(self) -> None:
        """Compile transformer encoder without altering module state_dict keys."""
        object.__setattr__(self, "_encoder_fn", torch.compile(self._encode_sdpa, dynamic=True))

    def forward(self, batch: MacroBatch[Tensor]) -> Tensor:
        tokens = self.embedding(batch.ids).sum(dim=2) + self.numbers(batch.numbers)
        encoder_fn = object.__getattribute__(self, "_encoder_fn")
        if (
            self._amp_dtype is not None
            and tokens.device.type == "cuda"
            and (torch.is_grad_enabled() or self._amp_allow_eval)
        ):
            with torch.autocast("cuda", dtype=self._amp_dtype):
                enc_out = encoder_fn(tokens, batch.padding).float()
        else:
            enc_out = encoder_fn(tokens, batch.padding)
        return self.norm(enc_out)


class MacroActor(nn.Module):
    """Independent (or shared-backbone) macro policy network with hierarchical campfire smithing."""

    def __init__(
        self,
        width: int = 64,
        layers: int = 2,
        heads: int = 4,
        *,
        backbone: _MacroBackbone | None = None,
        shared_encoder: nn.TransformerEncoder | None = None,
        shared_norm: nn.LayerNorm | None = None,
        logit_cap: float | None = None,
        residual_scale: float = 1.0,
    ) -> None:
        super().__init__()
        if logit_cap is not None and logit_cap <= 0.0:
            raise ValueError(f"logit_cap must be > 0, got {logit_cap}")
        self.logit_cap = logit_cap
        self.backbone = (
            _MacroBackbone(
                width=width,
                layers=layers,
                heads=heads,
                shared_encoder=shared_encoder,
                shared_norm=shared_norm,
                residual_scale=residual_scale,
            )
            if backbone is None
            else backbone
        )
        self.policy_head = nn.Linear(width, 1)
        self.smith_card_head = nn.Linear(width, 1)
        for head in (self.policy_head, self.smith_card_head):
            nn.init.zeros_(head.weight)
            nn.init.zeros_(head.bias)

    def _batched_distribution_raw(
        self, batch: MacroBatch[Tensor]
    ) -> tuple[Tensor, Tensor, Tensor, Tensor, Tensor, Tensor, Tensor]:
        hidden = self.backbone(batch)
        h_c = hidden.gather(1, batch.cand_pos.unsqueeze(-1).expand(-1, -1, hidden.shape[-1]))
        z_c = self.policy_head(h_c).squeeze(-1)
        card_logits = self.smith_card_head(h_c).squeeze(-1)
        raw_finite = torch.isfinite(z_c).all() & torch.isfinite(card_logits).all()

        zeros_c = torch.zeros_like(card_logits)
        log_p_card = F.log_softmax(card_logits.masked_fill(~batch.safe_smith_mask, -torch.inf), dim=-1)
        safe_log_p_card = torch.where(batch.smith_mask, log_p_card, zeros_c)
        p_card = torch.where(batch.smith_mask, log_p_card.exp(), zeros_c)

        z_smith = self.policy_head(torch.bmm(p_card.unsqueeze(1), h_c)).squeeze(-1)
        fam_logits = torch.cat((z_c, z_smith), dim=1)
        if self.logit_cap is not None:
            fam_logits = self.logit_cap * torch.tanh(fam_logits / self.logit_cap)
        fam_valid = torch.cat((batch.other_mask, batch.has_smith.unsqueeze(1)), dim=1)
        log_p_fam = F.log_softmax(fam_logits.masked_fill(~fam_valid, -torch.inf), dim=-1)
        zeros_f = torch.zeros_like(log_p_fam)
        safe_log_p_fam = torch.where(fam_valid, log_p_fam, zeros_f)
        p_fam = torch.where(fam_valid, log_p_fam.exp(), zeros_f)
        entropy = -(p_fam * safe_log_p_fam).sum(dim=-1)
        return log_p_fam, safe_log_p_fam, p_fam, entropy, log_p_card, safe_log_p_card, raw_finite

    def _batched_distribution(
        self, batch: MacroBatch[Tensor], *, check_finite: bool = True
    ) -> tuple[Tensor, Tensor, Tensor, Tensor, Tensor, Tensor]:
        log_p_fam, safe_log_p_fam, p_fam, entropy, log_p_card, safe_log_p_card, raw_finite = (
            self._batched_distribution_raw(batch)
        )
        if check_finite and not bool(raw_finite.item()):
            raise ValueError("Non-finite raw macro logits")
        return log_p_fam, safe_log_p_fam, p_fam, entropy, log_p_card, safe_log_p_card

    def full_action_probs(self, batch: MacroBatch[Tensor]) -> list[Tensor]:
        _, _, p_fam, _, log_p_card, _ = self._batched_distribution(batch, check_finite=True)
        p_card = torch.where(batch.smith_mask, log_p_card.exp(), torch.zeros_like(log_p_card))
        native_probs = torch.where(batch.smith_mask, p_fam[:, -1:] * p_card, p_fam[:, :-1])
        return [native_probs[i, : int(c)] for i, c in enumerate(batch.cand_lengths)]

    def act(
        self,
        batch: MacroBatch[Tensor],
        *,
        greedy: bool = False,
        uniforms: np.ndarray | None = None,
    ) -> tuple[list[int], list[float], list[float | None]]:
        log_p_fam, safe_log_p_fam, p_fam, _, log_p_card, safe_log_p_card, raw_finite = (
            self._batched_distribution_raw(batch)
        )
        max_c = batch.cand_pos.shape[1]
        p_card_safe = torch.where(batch.safe_smith_mask, log_p_card.exp(), torch.zeros_like(log_p_card))
        if greedy:
            fam_choice, card_choice = log_p_fam.argmax(dim=-1), log_p_card.argmax(dim=-1)
        elif uniforms is not None:
            u_t = torch.from_numpy(uniforms).to(device=log_p_fam.device, dtype=p_fam.dtype)
            fam_choice = _sample_categorical_inverse_cdf(p_fam, u_t[:, 0])
            card_choice = _sample_categorical_inverse_cdf(p_card_safe, u_t[:, 1])
        else:
            fam_valid = torch.cat((batch.other_mask, batch.has_smith.unsqueeze(1)), dim=1)
            p_fam_s = torch.where(torch.isfinite(p_fam), p_fam, fam_valid.to(p_fam.dtype))
            p_card_s = torch.where(torch.isfinite(p_card_safe), p_card_safe, batch.safe_smith_mask.to(p_card_safe.dtype))
            fam_choice = torch.multinomial(p_fam_s, 1).squeeze(-1)
            card_choice = torch.multinomial(p_card_s, 1).squeeze(-1)

        is_smith = batch.has_smith & (fam_choice == max_c)
        native_choice = torch.where(is_smith, card_choice, fam_choice)
        other_lp = safe_log_p_fam.gather(1, fam_choice.clamp(max=max_c - 1).unsqueeze(1)).squeeze(1)
        smith_lp = safe_log_p_fam[:, -1] + safe_log_p_card.gather(1, card_choice.unsqueeze(1)).squeeze(1)
        chosen_lp = torch.where(is_smith, smith_lp, other_lp)

        if batch.ids.device.type == "cuda":
            # Single D2H sync for choices, log-probs, p_smith, has_smith, and finite check.
            host = (
                torch.cat(
                    (
                        native_choice.float(),
                        chosen_lp,
                        p_fam[:, -1],
                        batch.has_smith.float(),
                        raw_finite.float().unsqueeze(0),
                    )
                )
                .cpu()
                .tolist()
            )
            if host[-1] < 0.5:
                raise ValueError("Non-finite raw macro logits")
            n = batch.bsize
            choices_out = [int(x) for x in host[:n]]
            lps_out = host[n : 2 * n]
            ps_vals = host[2 * n : 3 * n]
            hs_vals = host[3 * n : 4 * n]
            p_smiths = [float(ps) if hs > 0.5 else None for ps, hs in zip(ps_vals, hs_vals, strict=True)]
            return choices_out, lps_out, p_smiths

        if not bool(raw_finite.item()):
            raise ValueError("Non-finite raw macro logits")
        p_smiths = [
            float(ps) if hs else None
            for ps, hs in zip(p_fam[:, -1].cpu().tolist(), batch.has_smith.cpu().tolist(), strict=True)
        ]
        return native_choice.cpu().tolist(), chosen_lp.cpu().tolist(), p_smiths

    def evaluate(
        self,
        batch: MacroBatch[Tensor],
        actions: list[int] | Tensor,
        *,
        check_valid: bool = True,
        check_finite: bool = True,
    ) -> tuple[Tensor, Tensor]:
        _, safe_log_p_fam, _, entropy, _, safe_log_p_card = self._batched_distribution(batch, check_finite=check_finite)
        act_t = actions if isinstance(actions, Tensor) else torch.tensor(actions, dtype=torch.long, device=safe_log_p_fam.device)
        idx = act_t.unsqueeze(1)
        is_smith = batch.smith_mask.gather(1, idx).squeeze(1)
        if check_valid and not bool((is_smith | batch.other_mask.gather(1, idx).squeeze(1)).all().item()):
            raise ValueError("Chosen macro action is ineligible")
        other_lp = safe_log_p_fam.gather(1, idx).squeeze(1)
        smith_lp = safe_log_p_fam[:, -1] + safe_log_p_card.gather(1, idx).squeeze(1)
        return torch.where(is_smith, smith_lp, other_lp), entropy


class MacroCritic(nn.Module):
    """Independent (or optionally shared-backbone) HL-Gauss macro value network from the summary token."""

    def __init__(
        self,
        width: int = 64,
        layers: int = 2,
        heads: int = 4,
        *,
        backbone: _MacroBackbone | None = None,
        v_min: float = -2.0,
        v_max: float = 46.0,
        num_bins: int = HL_GAUSS_BINS,
        sigma_ratio: float = HL_GAUSS_SIGMA_RATIO,
    ) -> None:
        super().__init__()
        self.backbone = _MacroBackbone(width=width, layers=layers, heads=heads) if backbone is None else backbone
        edges = hl_gauss_edges(v_min, v_max, num_bins)
        self._hl_sigma = sigma_ratio * float((v_max - v_min) / num_bins)
        self.register_buffer("_bin_edges", edges)
        self.register_buffer("_bin_centers", 0.5 * (edges[:-1] + edges[1:]))
        self.value_head = nn.Linear(width, num_bins)
        _init_hl_gauss_head(self.value_head, edges)

    def _raw_head(self, batch: MacroBatch[Tensor], *, check_finite: bool = True) -> Tensor:
        out = self.value_head(self.backbone(batch)[:, 0])
        if check_finite and not bool(torch.isfinite(out).all().item()):
            raise ValueError("Non-finite macro critic output")
        return out

    def forward(self, batch: MacroBatch[Tensor], *, check_finite: bool = True) -> Tensor:
        out = self._raw_head(batch, check_finite=check_finite)
        centers = self.get_buffer("_bin_centers")
        return (F.softmax(out, dim=-1) * centers).sum(dim=-1)

    def value_loss(self, batch: MacroBatch[Tensor], targets: Tensor, *, check_finite: bool = False) -> Tensor:
        out = self._raw_head(batch, check_finite=check_finite)
        edges = self.get_buffer("_bin_edges")
        t_probs = hl_gauss_target_probs(targets, edges, self._hl_sigma)
        return -(t_probs * F.log_softmax(out, dim=-1)).sum(dim=-1)
