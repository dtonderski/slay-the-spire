"""Four independent networks: CombatActor, CombatCritic, MacroActor, MacroCritic."""

import numpy as np
import torch
import torch.nn.functional as F
from torch import Tensor, nn

from combat_encoder import CombatActionEncoder, CombatBatch, CombatTransformer
from macro_encoder import MACRO_NUMBERS, MACRO_VOCABULARY, MacroBatch


def _sample_categorical_inverse_cdf(probs: Tensor, uniforms: Tensor) -> Tensor:
    """Exact vectorized per-row categorical sampling from uniform draws in [0, 1)."""
    cdf = probs.cumsum(dim=-1)
    cdf = cdf / cdf[:, -1:].clamp_min(1e-12)
    u = uniforms.clamp(min=0.0, max=1.0 - 1e-7).unsqueeze(-1)
    return (cdf <= u).sum(dim=-1).clamp(max=probs.shape[-1] - 1)


class CombatActor(nn.Module):
    """Independent combat policy network."""

    def __init__(self, width: int = 64, layers: int = 2, heads: int = 4) -> None:
        super().__init__()
        self.backbone = CombatTransformer(width=width, layers=layers, heads=heads)
        self.policy_query = nn.Linear(width, width)
        self.action_encoder = CombatActionEncoder(width=width)
        nn.init.zeros_(self.policy_query.weight)
        nn.init.zeros_(self.policy_query.bias)

    def logits(self, batch: CombatBatch[Tensor], *, check_finite: bool = True) -> tuple[Tensor, Tensor]:
        state, features = self.backbone(batch)
        action_vecs, valid = self.action_encoder(batch, features)
        raw = torch.bmm(action_vecs, self.policy_query(state).unsqueeze(-1)).squeeze(-1)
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
        masked_logits, valid = self.logits(batch, check_finite=True)
        log_probs = F.log_softmax(masked_logits, dim=-1)
        probs = torch.where(valid, log_probs.exp(), torch.zeros_like(log_probs))
        if greedy:
            idx_t = masked_logits.argmax(dim=-1)
        elif uniforms is not None:
            idx_t = _sample_categorical_inverse_cdf(
                probs, torch.from_numpy(uniforms).to(device=masked_logits.device, dtype=probs.dtype)
            )
        else:
            idx_t = torch.multinomial(probs, 1).squeeze(-1)
        if not bool(valid.gather(1, idx_t.unsqueeze(1)).all().item()):
            raise ValueError("Sampled ineligible combat action")
        chosen_lp = log_probs.gather(1, idx_t.unsqueeze(1)).squeeze(1)
        return idx_t.cpu().tolist(), chosen_lp.cpu().tolist()

    def evaluate(self, batch: CombatBatch[Tensor], actions: Tensor, *, check_finite: bool = True) -> tuple[Tensor, Tensor]:
        masked_logits, valid = self.logits(batch, check_finite=check_finite)
        log_probs = F.log_softmax(masked_logits, dim=-1)
        probs = torch.where(valid, log_probs.exp(), torch.zeros_like(log_probs))
        chosen_lp = log_probs.gather(1, actions.unsqueeze(1)).squeeze(1)
        safe_lp = torch.where(valid, log_probs, torch.zeros_like(log_probs))
        return chosen_lp, -(probs * safe_lp).sum(dim=-1)


class CombatCritic(nn.Module):
    """Independent combat value network predicting remaining run return."""

    def __init__(self, width: int = 64, layers: int = 2, heads: int = 4) -> None:
        super().__init__()
        self.backbone = CombatTransformer(width=width, layers=layers, heads=heads)
        self.value_head = nn.Linear(width, 1)
        nn.init.zeros_(self.value_head.weight)
        nn.init.zeros_(self.value_head.bias)

    def forward(self, batch: CombatBatch[Tensor], *, check_finite: bool = True) -> Tensor:
        state, _ = self.backbone(batch)
        values = self.value_head(state).squeeze(-1)
        if check_finite and not bool(torch.isfinite(values).all().item()):
            raise ValueError("Non-finite combat critic values")
        return values


class _MacroBackbone(nn.Module):
    def __init__(self, width: int = 64, layers: int = 2, heads: int = 4) -> None:
        super().__init__()
        self.embedding = nn.Embedding(MACRO_VOCABULARY, width, padding_idx=0)
        self.numbers = nn.Linear(MACRO_NUMBERS, width)
        layer = nn.TransformerEncoderLayer(
            d_model=width, nhead=heads, dim_feedforward=4 * width, dropout=0.0, norm_first=True, batch_first=True
        )
        self.encoder = nn.TransformerEncoder(layer, num_layers=layers, enable_nested_tensor=False)
        self.norm = nn.LayerNorm(width)
        object.__setattr__(self, "_encoder_fn", self.encoder)

    def compile_encoder(self) -> None:
        """Compile transformer encoder without altering module state_dict keys."""
        object.__setattr__(self, "_encoder_fn", torch.compile(self.encoder, dynamic=True))

    def forward(self, batch: MacroBatch[Tensor]) -> Tensor:
        tokens = self.embedding(batch.ids).sum(dim=2) + self.numbers(batch.numbers)
        encoder_fn = object.__getattribute__(self, "_encoder_fn")
        return self.norm(encoder_fn(tokens, src_key_padding_mask=batch.padding))


class MacroActor(nn.Module):
    """Independent macro policy network with hierarchical campfire smithing and family-level entropy."""

    def __init__(self, width: int = 64, layers: int = 2, heads: int = 4) -> None:
        super().__init__()
        self.backbone = _MacroBackbone(width=width, layers=layers, heads=heads)
        self.policy_head = nn.Linear(width, 1)
        self.smith_card_head = nn.Linear(width, 1)
        for head in (self.policy_head, self.smith_card_head):
            nn.init.zeros_(head.weight)
            nn.init.zeros_(head.bias)

    def _batched_distribution(
        self, batch: MacroBatch[Tensor], *, check_finite: bool = True
    ) -> tuple[Tensor, Tensor, Tensor, Tensor, Tensor, Tensor]:
        hidden = self.backbone(batch)
        h_c = hidden.gather(1, batch.cand_pos.unsqueeze(-1).expand(-1, -1, hidden.shape[-1]))
        z_c = self.policy_head(h_c).squeeze(-1)
        card_logits = self.smith_card_head(h_c).squeeze(-1)
        if check_finite and not bool((torch.isfinite(z_c).all() & torch.isfinite(card_logits).all()).item()):
            raise ValueError("Non-finite raw macro logits")

        zeros_c = torch.zeros_like(card_logits)
        log_p_card = F.log_softmax(card_logits.masked_fill(~batch.safe_smith_mask, -torch.inf), dim=-1)
        safe_log_p_card = torch.where(batch.smith_mask, log_p_card, zeros_c)
        p_card = torch.where(batch.smith_mask, log_p_card.exp(), zeros_c)

        z_smith = self.policy_head(torch.bmm(p_card.unsqueeze(1), h_c)).squeeze(-1)
        fam_logits = torch.cat((z_c, z_smith), dim=1)
        fam_valid = torch.cat((batch.other_mask, batch.has_smith.unsqueeze(1)), dim=1)
        log_p_fam = F.log_softmax(fam_logits.masked_fill(~fam_valid, -torch.inf), dim=-1)
        zeros_f = torch.zeros_like(log_p_fam)
        safe_log_p_fam = torch.where(fam_valid, log_p_fam, zeros_f)
        p_fam = torch.where(fam_valid, log_p_fam.exp(), zeros_f)
        entropy = -(p_fam * safe_log_p_fam).sum(dim=-1)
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
        log_p_fam, safe_log_p_fam, p_fam, _, log_p_card, safe_log_p_card = self._batched_distribution(
            batch, check_finite=True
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
            fam_choice = torch.multinomial(p_fam, 1).squeeze(-1)
            card_choice = torch.multinomial(p_card_safe, 1).squeeze(-1)

        is_smith = batch.has_smith & (fam_choice == max_c)
        native_choice = torch.where(is_smith, card_choice, fam_choice)
        other_lp = safe_log_p_fam.gather(1, fam_choice.clamp(max=max_c - 1).unsqueeze(1)).squeeze(1)
        smith_lp = safe_log_p_fam[:, -1] + safe_log_p_card.gather(1, card_choice.unsqueeze(1)).squeeze(1)
        chosen_lp = torch.where(is_smith, smith_lp, other_lp)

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
    """Independent (or optionally shared-backbone) macro value network from the summary token."""

    def __init__(
        self,
        width: int = 64,
        layers: int = 2,
        heads: int = 4,
        *,
        backbone: _MacroBackbone | None = None,
    ) -> None:
        super().__init__()
        self.backbone = _MacroBackbone(width=width, layers=layers, heads=heads) if backbone is None else backbone
        self.value_head = nn.Linear(width, 1)
        nn.init.zeros_(self.value_head.weight)
        nn.init.zeros_(self.value_head.bias)

    def forward(self, batch: MacroBatch[Tensor], *, check_finite: bool = True) -> Tensor:
        values = self.value_head(self.backbone(batch)[:, 0]).squeeze(-1)
        if check_finite and not bool(torch.isfinite(values).all().item()):
            raise ValueError("Non-finite macro critic values")
        return values
