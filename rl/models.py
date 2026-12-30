"""Four independent networks: CombatActor, CombatCritic, MacroActor, MacroCritic."""

import numpy as np
import torch
import torch.nn.functional as F
from torch import Tensor, nn

from combat_encoder import CombatActionEncoder, CombatTransformer, NumericBatch
from macro_encoder import MACRO_NUMBERS, MACRO_VOCABULARY, MacroBatch


class CombatActor(nn.Module):
    """Independent combat policy network."""

    def __init__(self, width: int = 64, layers: int = 2, heads: int = 4) -> None:
        super().__init__()
        self.backbone = CombatTransformer(width=width, layers=layers, heads=heads)
        self.policy_query = nn.Linear(width, width)
        self.action_encoder = CombatActionEncoder(width=width)
        nn.init.zeros_(self.policy_query.weight)
        nn.init.zeros_(self.policy_query.bias)

    def logits(
        self,
        batch: NumericBatch,
        candidates: np.ndarray,
        run_contexts: np.ndarray,
        eligibility: np.ndarray | None = None,
    ) -> tuple[Tensor, Tensor]:
        state, features = self.backbone(batch, run_contexts)
        query = self.policy_query(state)
        action_vecs, valid = self.action_encoder(candidates, features)
        raw = torch.bmm(action_vecs, query.unsqueeze(-1)).squeeze(-1)
        if not torch.isfinite(raw).all():
            raise ValueError("Non-finite raw combat logits")
        if eligibility is not None:
            valid = valid & torch.from_numpy(eligibility).to(valid.device)
        return raw.masked_fill(~valid, -torch.inf), valid

    def act(
        self,
        batch: NumericBatch,
        candidates: np.ndarray,
        run_contexts: np.ndarray,
        eligibility: np.ndarray | None = None,
        *,
        greedy: bool = False,
        generators: list[torch.Generator] | None = None,
    ) -> tuple[list[int], list[float]]:
        masked_logits, valid = self.logits(batch, candidates, run_contexts, eligibility)
        log_probs = F.log_softmax(masked_logits, dim=-1)
        probs = log_probs.exp()
        choices: list[int] = []
        chosen_lps: list[float] = []
        for i in range(masked_logits.shape[0]):
            if greedy:
                idx = int(masked_logits[i].argmax().item())
            else:
                gen = generators[i] if generators is not None else None
                idx = int(torch.multinomial(probs[i], 1, generator=gen).item())
            if not bool(valid[i, idx].item()):
                raise ValueError("Sampled ineligible combat action")
            choices.append(idx)
            chosen_lps.append(float(log_probs[i, idx].item()))
        return choices, chosen_lps

    def evaluate(
        self,
        batch: NumericBatch,
        candidates: np.ndarray,
        run_contexts: np.ndarray,
        actions: Tensor,
        eligibility: np.ndarray | None = None,
    ) -> tuple[Tensor, Tensor]:
        masked_logits, valid = self.logits(batch, candidates, run_contexts, eligibility)
        log_probs = F.log_softmax(masked_logits, dim=-1)
        probs = log_probs.exp()
        chosen_lp = log_probs.gather(1, actions.unsqueeze(1)).squeeze(1)
        safe_lp = torch.where(valid, log_probs, torch.zeros_like(log_probs))
        entropy = -(probs * safe_lp).sum(dim=-1)
        return chosen_lp, entropy


class CombatCritic(nn.Module):
    """Independent combat value network predicting remaining run return."""

    def __init__(self, width: int = 64, layers: int = 2, heads: int = 4) -> None:
        super().__init__()
        self.backbone = CombatTransformer(width=width, layers=layers, heads=heads)
        self.value_head = nn.Linear(width, 1)
        nn.init.zeros_(self.value_head.weight)
        nn.init.zeros_(self.value_head.bias)

    def forward(self, batch: NumericBatch, run_contexts: np.ndarray) -> Tensor:
        state, _ = self.backbone(batch, run_contexts)
        values = self.value_head(state).squeeze(-1)
        if not torch.isfinite(values).all():
            raise ValueError("Non-finite combat critic values")
        return values


class _MacroBackbone(nn.Module):
    def __init__(self, width: int = 64, layers: int = 2, heads: int = 4) -> None:
        super().__init__()
        self.embedding = nn.Embedding(MACRO_VOCABULARY, width, padding_idx=0)
        self.numbers = nn.Linear(MACRO_NUMBERS, width)
        layer = nn.TransformerEncoderLayer(
            d_model=width,
            nhead=heads,
            dim_feedforward=4 * width,
            dropout=0.0,
            norm_first=True,
            batch_first=True,
        )
        self.encoder = nn.TransformerEncoder(layer, num_layers=layers, enable_nested_tensor=False)
        self.norm = nn.LayerNorm(width)

    def forward(self, batch: MacroBatch) -> Tensor:
        tokens = self.embedding(batch.ids).sum(dim=2) + self.numbers(batch.numbers)
        return self.norm(self.encoder(tokens, src_key_padding_mask=batch.padding))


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

    def _row_distribution(
        self,
        h_c: Tensor,
        z_c: Tensor,
        eligibility: tuple[bool, ...],
        smith_indices: tuple[int, ...],
    ) -> tuple[Tensor, Tensor, tuple[int, ...], tuple[int, ...], Tensor | None]:
        """Return (log_p_family, entropy_family, other_indices, smith_indices, log_p_card_or_None).

        For non-campfire screens (no eligible rest_smith), family == eligible candidates directly.
        For campfire screens with eligible rest_smith, family == [other eligible..., SMITH_FAMILY].
        Entropy is strictly family-level H(family) so multi-card smithing gets zero cardinality bias.
        """
        if not torch.isfinite(z_c).all():
            raise ValueError("Non-finite raw macro logits")
        device = z_c.device
        if not smith_indices:
            allowed = [j for j, ok in enumerate(eligibility) if ok]
            if not allowed:
                raise ValueError("No eligible macro candidates")
            fam_logits = z_c[torch.tensor(allowed, dtype=torch.long, device=device)]
            log_p_fam = F.log_softmax(fam_logits, dim=0)
            p_fam = log_p_fam.exp()
            entropy = -(p_fam * log_p_fam).sum()
            return log_p_fam, entropy, tuple(allowed), (), None

        smith_set = set(smith_indices)
        other_idx = tuple(j for j, ok in enumerate(eligibility) if ok and j not in smith_set)
        smith_t = torch.tensor(smith_indices, dtype=torch.long, device=device)
        h_smith_cards = h_c.index_select(0, smith_t)
        card_logits = self.smith_card_head(h_smith_cards).squeeze(-1)
        if not torch.isfinite(card_logits).all():
            raise ValueError("Non-finite smith card logits")
        log_p_card = F.log_softmax(card_logits, dim=0)
        p_card = log_p_card.exp()
        h_smith_pool = (p_card.unsqueeze(-1) * h_smith_cards).sum(dim=0, keepdim=True)
        z_smith = self.policy_head(h_smith_pool).squeeze(-1)  # [1]

        if other_idx:
            other_t = torch.tensor(other_idx, dtype=torch.long, device=device)
            fam_logits = torch.cat((z_c.index_select(0, other_t), z_smith), dim=0)
            log_p_fam = F.log_softmax(fam_logits, dim=0)
            p_fam = log_p_fam.exp()
            entropy = -(p_fam * log_p_fam).sum()
        else:
            log_p_fam = z_c.new_zeros((1,))
            entropy = z_c.new_zeros(())
        return log_p_fam, entropy, other_idx, smith_indices, log_p_card

    def full_action_probs(self, batch: MacroBatch) -> list[Tensor]:
        """Exact native-action probability vector per row (for unit tests and diagnostics)."""
        hidden = self.backbone(batch)
        all_z = self.policy_head(hidden).squeeze(-1)
        out: list[Tensor] = []
        for i in range(len(batch.lengths)):
            start, count = batch.cand_starts[i], batch.lengths[i]
            h_c = hidden[i, start : start + count]
            z_c = all_z[i, start : start + count]
            log_p_fam, _, other_idx, smith_idx, log_p_card = self._row_distribution(
                h_c, z_c, batch.eligibilities[i], batch.smith_indices[i]
            )
            probs = z_c.new_zeros((count,))
            p_fam = log_p_fam.exp()
            for pos, cand_i in enumerate(other_idx):
                probs[cand_i] = p_fam[pos]
            if smith_idx:
                assert log_p_card is not None
                p_smith = p_fam[-1]
                p_card = log_p_card.exp()
                for pos, cand_i in enumerate(smith_idx):
                    probs[cand_i] = p_smith * p_card[pos]
            out.append(probs)
        return out

    def act(
        self,
        batch: MacroBatch,
        *,
        greedy: bool = False,
        generators: list[torch.Generator] | None = None,
    ) -> tuple[list[int], list[float], list[float | None]]:
        hidden = self.backbone(batch)
        all_z = self.policy_head(hidden).squeeze(-1)
        choices: list[int] = []
        chosen_lps: list[float] = []
        p_smiths: list[float | None] = []
        for i in range(len(batch.lengths)):
            start, count = batch.cand_starts[i], batch.lengths[i]
            h_c = hidden[i, start : start + count]
            z_c = all_z[i, start : start + count]
            log_p_fam, _, other_idx, smith_idx, log_p_card = self._row_distribution(
                h_c, z_c, batch.eligibilities[i], batch.smith_indices[i]
            )
            p_smiths.append(float(log_p_fam[-1].exp().item()) if smith_idx else None)
            gen = generators[i] if generators is not None else None
            if greedy:
                fam_choice = int(log_p_fam.argmax().item())
            else:
                fam_choice = int(torch.multinomial(log_p_fam.exp(), 1, generator=gen).item())

            if smith_idx and fam_choice == len(other_idx):
                assert log_p_card is not None
                if greedy:
                    card_pos = int(log_p_card.argmax().item())
                else:
                    card_pos = int(torch.multinomial(log_p_card.exp(), 1, generator=gen).item())
                native_choice = smith_idx[card_pos]
                lp = float((log_p_fam[-1] + log_p_card[card_pos]).item())
            else:
                native_choice = other_idx[fam_choice]
                lp = float(log_p_fam[fam_choice].item())
            choices.append(native_choice)
            chosen_lps.append(lp)
        return choices, chosen_lps, p_smiths

    def evaluate(self, batch: MacroBatch, actions: list[int]) -> tuple[Tensor, Tensor]:
        hidden = self.backbone(batch)
        all_z = self.policy_head(hidden).squeeze(-1)
        lps: list[Tensor] = []
        ents: list[Tensor] = []
        for i, chosen in enumerate(actions):
            start, count = batch.cand_starts[i], batch.lengths[i]
            h_c = hidden[i, start : start + count]
            z_c = all_z[i, start : start + count]
            log_p_fam, entropy, other_idx, smith_idx, log_p_card = self._row_distribution(
                h_c, z_c, batch.eligibilities[i], batch.smith_indices[i]
            )
            if smith_idx and chosen in smith_idx:
                assert log_p_card is not None
                card_pos = smith_idx.index(chosen)
                lp = log_p_fam[-1] + log_p_card[card_pos]
            elif chosen in other_idx:
                fam_pos = other_idx.index(chosen)
                lp = log_p_fam[fam_pos]
            else:
                raise ValueError(f"Chosen macro action {chosen} is ineligible")
            lps.append(lp)
            ents.append(entropy)
        return torch.stack(lps), torch.stack(ents)


class MacroCritic(nn.Module):
    """Independent macro value network predicting remaining run return from the summary token."""

    def __init__(self, width: int = 64, layers: int = 2, heads: int = 4) -> None:
        super().__init__()
        self.backbone = _MacroBackbone(width=width, layers=layers, heads=heads)
        self.value_head = nn.Linear(width, 1)
        nn.init.zeros_(self.value_head.weight)
        nn.init.zeros_(self.value_head.bias)

    def forward(self, batch: MacroBatch) -> Tensor:
        hidden = self.backbone(batch)
        values = self.value_head(hidden[:, 0]).squeeze(-1)
        if not torch.isfinite(values).all():
            raise ValueError("Non-finite macro critic values")
        return values
