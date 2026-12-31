//! Structurally fair combat observation & action encoder (consumes FairRunObservation + PublicChoice ONLY).

use std::collections::{BTreeMap, HashSet};
use sts_env::{
    FairCard, FairCombatObservation, FairMonsterIntent, FairRunObservation, FairSelectionKind,
    PublicChoice,
};

use crate::vocab::{
    combat_action_code, combat_card_id, combat_monster_id, combat_potion_id, combat_power_id,
    combat_relic_id, intent_category_index, selection_kind_id, slime_size_index, CONFIRM_CODE,
    END_TURN_CODE, N_INTENTS, N_POWERS, N_SLIME_SIZES, TOGGLE_CODE,
};

pub const CARD_STATE_DIM: usize = 11;
pub const RUN_CONTEXT_DIM: usize = 8;
pub const PLAYER_FEATURE_DIM: usize = 6 + RUN_CONTEXT_DIM + N_POWERS; // 90
pub const ENEMY_STATE_DIM: usize = 4 + N_POWERS + N_INTENTS + 4 + N_SLIME_SIZES + 5; // 108
pub const RELIC_COUNTER_SLOTS: usize = 3;
pub const PILE_FOLD_MIN_LEN: usize = 64;

#[derive(Clone)]
pub struct CardEntry {
    pub id: i64,
    pub state_i64: [i64; CARD_STATE_DIM],
    pub state_f32: [f32; CARD_STATE_DIM],
}

#[derive(Clone)]
pub struct CombatRow {
    pub p_vec: [f32; PLAYER_FEATURE_DIM],
    pub sel_kind: i64,
    pub hand: Vec<CardEntry>,
    pub draw: Vec<CardEntry>,
    pub discard: Vec<CardEntry>,
    pub exhaust: Vec<CardEntry>,
    pub sel_cards: Vec<CardEntry>,
    pub sel_flags: Vec<f32>,
    pub e_ids: Vec<i64>,
    pub e_state: Vec<[f32; ENEMY_STATE_DIM]>,
    pub stasis: Vec<Option<CardEntry>>, // len == e_ids.len()
    pub has_stasis: bool,
    pub r_ids: Vec<i64>,
    pub r_vals: Vec<[f32; RELIC_COUNTER_SLOTS]>,
    pub po_ids: Vec<i64>,
    pub cand_kind: Vec<i64>,
    pub cand_slot: Vec<i64>,
    pub cand_target: Vec<i64>,
    pub cand_has_target: Vec<f32>,
    pub cand_valid: Vec<u8>,
    pub has_potion_act: bool,
}

fn encode_card(card: &FairCard) -> Result<CardEntry, String> {
    let id = combat_card_id(&card.content_key)
        .ok_or_else(|| format!("Card '{}' outside v3 vocabulary", card.content_key))?;
    let d = &card.dynamic;
    let state_i64 = [
        i64::from(card.cost),
        i64::from(card.upgrade_level),
        i64::from(card.cost_is_modified),
        i64::from(card.cost_resets_next_turn),
        i64::from(card.temporary),
        i64::from(d.rampage_damage_bonus.unwrap_or(0)),
        i64::from(d.ritual_dagger_damage_bonus.unwrap_or(0)),
        i64::from(d.windmill_retain_damage.unwrap_or(0)),
        i64::from(d.steam_barrier_block_reduction.unwrap_or(0)),
        i64::from(d.combat_cost_under_turn_override.unwrap_or(0)),
        i64::from(d.combat_cost_under_turn_override.is_some()),
    ];
    let mut state_f32 = [0.0f32; CARD_STATE_DIM];
    for i in 0..CARD_STATE_DIM {
        state_f32[i] = state_i64[i] as f32;
    }
    Ok(CardEntry {
        id,
        state_i64,
        state_f32,
    })
}

fn is_variable_count_selection(kind: Option<FairSelectionKind>) -> bool {
    matches!(
        kind,
        Some(
            FairSelectionKind::ForethoughtPutAnyOnDraw
                | FairSelectionKind::Scry
                | FairSelectionKind::GamblingChip
                | FairSelectionKind::PurityExhaustUpToThree
        )
    )
}

pub fn encode_combat_row(
    obs: &FairRunObservation,
    combat: &FairCombatObservation,
    choices: &[PublicChoice],
    run_ctx: &[f32; RUN_CONTEXT_DIM],
) -> Result<CombatRow, String> {
    let p = &combat.player;
    let mut p_vec = [0.0f32; PLAYER_FEATURE_DIM];
    p_vec[0] = (p.hp as f64 / 100.0) as f32;
    p_vec[1] = (p.max_hp as f64 / 100.0) as f32;
    p_vec[2] = (p.block as f64 / 100.0) as f32;
    p_vec[3] = (p.energy as f64 / 10.0) as f32;
    p_vec[4] = (p.max_energy as f64 / 10.0) as f32;
    p_vec[5] = (obs.context.gold as f64 / 1000.0) as f32;
    p_vec[6..14].copy_from_slice(run_ctx);
    for pw in &p.powers {
        let idx = combat_power_id(&pw.key)
            .ok_or_else(|| format!("Power '{}' outside v3 vocabulary", pw.key))?;
        p_vec[14 + idx] = pw.amount as f32;
    }

    let mut hand = Vec::with_capacity(combat.hand.len());
    for h in &combat.hand {
        hand.push(encode_card(&h.card)?);
    }
    let mut draw = Vec::with_capacity(combat.draw_pile.cards.len());
    for c in &combat.draw_pile.cards {
        draw.push(encode_card(c)?);
    }
    let mut discard = Vec::with_capacity(combat.discard_pile.cards.len());
    for c in &combat.discard_pile.cards {
        discard.push(encode_card(c)?);
    }
    let mut exhaust = Vec::with_capacity(combat.exhaust_pile.cards.len());
    for c in &combat.exhaust_pile.cards {
        exhaust.push(encode_card(c)?);
    }

    let sel_kind_opt = combat.selection.as_ref().map(|s| s.kind);
    let sel_kind = selection_kind_id(sel_kind_opt);
    let mut sel_cards = Vec::new();
    let mut sel_flags = Vec::new();
    let mut selected_set = HashSet::new();
    if let Some(sel) = &combat.selection {
        sel_cards.reserve(sel.options.len());
        for opt in &sel.options {
            sel_cards.push(encode_card(&opt.card)?);
        }
        sel_flags.resize(sel.options.len(), 0.0f32);
        for &slot in &sel.selected_slots {
            selected_set.insert(slot as i64);
            if slot < sel_flags.len() {
                sel_flags[slot] = 1.0f32;
            }
        }
    }

    let n_e = combat.monsters.len();
    let mut e_ids = Vec::with_capacity(n_e);
    let mut e_state = Vec::with_capacity(n_e);
    let mut stasis = Vec::with_capacity(n_e);
    let mut has_stasis = false;
    for m in &combat.monsters {
        let mid = combat_monster_id(&m.content_key)
            .ok_or_else(|| format!("Monster '{}' outside v3 vocabulary", m.content_key))?;
        e_ids.push(mid);
        let mut st = [0.0f32; ENEMY_STATE_DIM];
        st[0] = (m.hp as f64 / 100.0) as f32;
        st[1] = (m.max_hp as f64 / 100.0) as f32;
        st[2] = (m.block as f64 / 100.0) as f32;
        st[3] = if m.alive { 1.0 } else { 0.0 };
        for pw in &m.powers {
            let idx = combat_power_id(&pw.key)
                .ok_or_else(|| format!("Power '{}' outside v3 vocabulary", pw.key))?;
            st[4 + idx] = pw.amount as f32;
        }
        let intent_off = 4 + N_POWERS;
        let (intent_idx, dmg, hits) = match m.intent {
            FairMonsterIntent::Hidden => (0usize, None, None),
            FairMonsterIntent::None => (1usize, None, None),
            FairMonsterIntent::Visible {
                category,
                damage,
                hits,
            } => (intent_category_index(category), damage, hits),
        };
        st[intent_off + intent_idx] = 1.0;
        let num_off = intent_off + N_INTENTS;
        st[num_off] = (dmg.unwrap_or(0) as f64 / 100.0) as f32;
        st[num_off + 1] = hits.unwrap_or(0) as f32;
        st[num_off + 2] = if dmg.is_some() { 1.0 } else { 0.0 };
        st[num_off + 3] = if hits.is_some() { 1.0 } else { 0.0 };
        let slime_off = num_off + 4;
        st[slime_off + slime_size_index(m.slime_size)] = 1.0;
        let ext_off = slime_off + N_SLIME_SIZES;
        st[ext_off] = if m.escaped { 1.0 } else { 0.0 };
        st[ext_off + 1] = if m.minion { 1.0 } else { 0.0 };
        st[ext_off + 2] = if m.in_defensive_mode { 1.0 } else { 0.0 };
        st[ext_off + 3] = (m.stolen_gold as f64 / 1000.0) as f32;
        st[ext_off + 4] = if m.stasis_card.is_some() { 1.0 } else { 0.0 };
        e_state.push(st);
        if let Some(sc) = &m.stasis_card {
            has_stasis = true;
            stasis.push(Some(encode_card(sc)?));
        } else {
            stasis.push(None);
        }
    }

    let n_r = obs.context.relics.len();
    let mut r_ids = Vec::with_capacity(n_r);
    let mut r_vals = Vec::with_capacity(n_r);
    for rel in &obs.context.relics {
        let rid = combat_relic_id(&rel.content_key)
            .ok_or_else(|| format!("Relic '{}' outside v3 vocabulary", rel.content_key))?;
        if rel.state.len() > RELIC_COUNTER_SLOTS {
            return Err("Too many relic counters".to_owned());
        }
        r_ids.push(rid);
        let mut rv = [0.0f32; RELIC_COUNTER_SLOTS];
        if !rel.state.is_empty() {
            let mut sorted: Vec<(&str, i64)> = rel
                .state
                .iter()
                .map(|c| (c.key.as_str(), c.value))
                .collect();
            sorted.sort_unstable_by_key(|&(k, _)| k);
            for (j, &(_, val)) in sorted.iter().enumerate() {
                rv[j] = val as f32;
            }
        }
        r_vals.push(rv);
    }

    let mut po_ids = Vec::with_capacity(obs.context.potion_slots.len());
    for ps in &obs.context.potion_slots {
        let pid = combat_potion_id(ps.content_key.as_deref())
            .ok_or_else(|| format!("Potion '{:?}' outside v3 vocabulary", ps.content_key))?;
        po_ids.push(pid);
    }

    let n_a = choices.len();
    if n_a == 0 {
        return Err("Combat action rows must be nonempty".to_owned());
    }
    let mut cand_kind = Vec::with_capacity(n_a);
    let mut cand_slot = Vec::with_capacity(n_a);
    let mut cand_target = Vec::with_capacity(n_a);
    let mut cand_has_target = Vec::with_capacity(n_a);
    let mut has_potion_act = false;
    let mut has_toggle = false;
    let mut has_confirm = false;

    for &ch in choices {
        let code = combat_action_code(ch)
            .ok_or_else(|| format!("Unsupported combat action kind {}", ch.kind()))?;
        cand_kind.push(code);
        if code == TOGGLE_CODE {
            has_toggle = true;
        }
        if code == CONFIRM_CODE {
            has_confirm = true;
        }
        let (slot, target) = match ch {
            PublicChoice::PlayHandSlot {
                hand_slot,
                target_slot,
            } => (i64::from(hand_slot), target_slot.map(i64::from)),
            PublicChoice::UsePotionSlot {
                potion_slot,
                target_slot,
            } => {
                has_potion_act = true;
                (i64::from(potion_slot), target_slot.map(i64::from))
            }
            PublicChoice::DiscardPotionSlot { potion_slot } => {
                has_potion_act = true;
                (i64::from(potion_slot), None)
            }
            PublicChoice::ToggleVisibleCard { option_slot }
            | PublicChoice::ChooseVisibleOption { option_slot } => (i64::from(option_slot), None),
            _ => (0, None),
        };
        cand_slot.push(slot);
        match target {
            Some(t) => {
                cand_target.push(t);
                cand_has_target.push(1.0);
            }
            None => {
                cand_target.push(0);
                cand_has_target.push(0.0);
            }
        }
    }

    let mut cand_valid = vec![1u8; n_a];
    if has_toggle {
        if is_variable_count_selection(sel_kind_opt) {
            let at_cap = matches!(
                sel_kind_opt,
                Some(FairSelectionKind::PurityExhaustUpToThree)
            ) && selected_set.len() >= 3;
            for i in 0..n_a {
                if cand_kind[i] == TOGGLE_CODE && (at_cap || selected_set.contains(&cand_slot[i])) {
                    cand_valid[i] = 0;
                }
            }
        } else {
            for i in 0..n_a {
                if cand_kind[i] == TOGGLE_CODE
                    && (has_confirm || selected_set.contains(&cand_slot[i]))
                {
                    cand_valid[i] = 0;
                }
            }
        }
        if !cand_valid.iter().any(|&v| v != 0) {
            cand_valid.fill(1);
        }
    }

    Ok(CombatRow {
        p_vec,
        sel_kind,
        hand,
        draw,
        discard,
        exhaust,
        sel_cards,
        sel_flags,
        e_ids,
        e_state,
        stasis,
        has_stasis,
        r_ids,
        r_vals,
        po_ids,
        cand_kind,
        cand_slot,
        cand_target,
        cand_has_target,
        cand_valid,
        has_potion_act,
    })
}

pub struct PackedCombatBatch {
    pub bsize: usize,
    pub max_h: usize,
    pub max_p: usize,
    pub max_s: usize,
    pub max_e: usize,
    pub st_w: usize,
    pub max_r: usize,
    pub max_po: usize,
    pub max_a: usize,
    pub has_stasis: bool,
    pub has_potion_act: bool,
    pub has_pile_dups: bool,
    pub p_vec: Vec<f32>,
    pub sel_kind: Vec<i64>,
    pub hand_ids: Vec<i64>,
    pub hand_state: Vec<f32>,
    pub hand_valid: Vec<u8>,
    pub pile_ids: Vec<i64>,
    pub pile_state: Vec<f32>,
    pub pile_group: Vec<i64>,
    pub pile_log_count: Vec<f32>,
    pub pile_valid: Vec<u8>,
    pub sel_ids: Vec<i64>,
    pub sel_state: Vec<f32>,
    pub sel_flags: Vec<f32>,
    pub sel_valid: Vec<u8>,
    pub e_ids: Vec<i64>,
    pub e_state: Vec<f32>,
    pub e_valid: Vec<u8>,
    pub stasis_ids: Vec<i64>,
    pub stasis_state: Vec<f32>,
    pub stasis_valid: Vec<u8>,
    pub r_ids: Vec<i64>,
    pub r_vals: Vec<f32>,
    pub r_valid: Vec<u8>,
    pub po_ids: Vec<i64>,
    pub po_valid: Vec<u8>,
    pub cand_kind: Vec<i64>,
    pub cand_slot: Vec<i64>,
    pub cand_target: Vec<i64>,
    pub cand_has_target: Vec<f32>,
    pub cand_valid: Vec<u8>,
    pub lens_hand: Vec<i64>,
    pub lens_pile: Vec<i64>,
    pub lens_sel: Vec<i64>,
    pub lens_e: Vec<i64>,
    pub lens_r: Vec<i64>,
    pub lens_po: Vec<i64>,
    pub lens_cand: Vec<i64>,
    pub lens_total: Vec<i64>,
}

fn card_dedup_le_key(c: &CardEntry) -> [u8; (1 + CARD_STATE_DIM) * 8] {
    // Match NumPy `np.unique` ordering on contiguous int64 rows viewed as `np.void` bytes.
    let mut key = [0u8; (1 + CARD_STATE_DIM) * 8];
    key[0..8].copy_from_slice(&c.id.to_le_bytes());
    for (j, &v) in c.state_i64.iter().enumerate() {
        let off = (j + 1) * 8;
        key[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
    key
}

fn dedup_pile_for_row(cards: &[CardEntry]) -> (Vec<(CardEntry, f32)>, bool) {
    if cards.len() <= 1 {
        return (cards.iter().map(|c| (c.clone(), 0.0f32)).collect(), false);
    }
    let mut map: BTreeMap<[u8; (1 + CARD_STATE_DIM) * 8], (usize, u32)> = BTreeMap::new();
    for (idx, c) in cards.iter().enumerate() {
        let key = card_dedup_le_key(c);
        map.entry(key).and_modify(|e| e.1 += 1).or_insert((idx, 1));
    }
    if map.len() == cards.len() {
        return (cards.iter().map(|c| (c.clone(), 0.0f32)).collect(), false);
    }
    let out: Vec<(CardEntry, f32)> = map
        .into_values()
        .map(|(first_idx, cnt)| (cards[first_idx].clone(), (cnt as f32).ln()))
        .collect();
    (out, true)
}

pub fn pack_combat_rows(rows: &[&CombatRow]) -> PackedCombatBatch {
    let b = rows.len();
    let max_h = rows.iter().map(|r| r.hand.len()).max().unwrap_or(0);
    let max_s = rows.iter().map(|r| r.sel_cards.len()).max().unwrap_or(0);
    let max_e = rows.iter().map(|r| r.e_ids.len()).max().unwrap_or(0);
    let max_r = rows.iter().map(|r| r.r_ids.len()).max().unwrap_or(0);
    let max_po = rows.iter().map(|r| r.po_ids.len()).max().unwrap_or(0);
    let max_a = rows.iter().map(|r| r.cand_kind.len()).max().unwrap_or(0);
    let raw_max_p = rows
        .iter()
        .map(|r| r.draw.len() + r.discard.len() + r.exhaust.len())
        .max()
        .unwrap_or(0);
    let has_stasis = rows.iter().any(|r| r.has_stasis);
    let has_potion_act = rows.iter().any(|r| r.has_potion_act);
    let st_w = if has_stasis { max_e } else { 0 };

    // Optional duplicate pile folding (>64) matching combat_encoder.py
    type FoldedRowPiles = (
        Vec<(CardEntry, f32)>,
        Vec<(CardEntry, f32)>,
        Vec<(CardEntry, f32)>,
    );
    let mut folded_piles: Option<Vec<FoldedRowPiles>> = None;
    let mut has_pile_dups = false;
    if raw_max_p > PILE_FOLD_MIN_LEN {
        let mut all_folded = Vec::with_capacity(b);
        for r in rows {
            let (d, dd) = dedup_pile_for_row(&r.draw);
            let (di, did) = dedup_pile_for_row(&r.discard);
            let (ex, exd) = dedup_pile_for_row(&r.exhaust);
            has_pile_dups |= dd || did || exd;
            all_folded.push((d, di, ex));
        }
        if has_pile_dups {
            folded_piles = Some(all_folded);
        }
    }
    let max_p = if let Some(fp) = &folded_piles {
        fp.iter()
            .map(|(d, di, ex)| d.len() + di.len() + ex.len())
            .max()
            .unwrap_or(0)
    } else {
        raw_max_p
    };

    let mut p_vec = vec![0.0f32; b * PLAYER_FEATURE_DIM];
    let mut sel_kind = vec![0i64; b];
    let mut hand_ids = vec![0i64; b * max_h];
    let mut hand_state = vec![0.0f32; b * max_h * CARD_STATE_DIM];
    let mut hand_valid = vec![0u8; b * max_h];
    let mut pile_ids = vec![0i64; b * max_p];
    let mut pile_state = vec![0.0f32; b * max_p * CARD_STATE_DIM];
    let mut pile_group = vec![2i64; b * max_p];
    let mut pile_log_count = vec![0.0f32; b * max_p];
    let mut pile_valid = vec![0u8; b * max_p];
    let mut sel_ids = vec![0i64; b * max_s];
    let mut sel_state = vec![0.0f32; b * max_s * CARD_STATE_DIM];
    let mut sel_flags = vec![0.0f32; b * max_s];
    let mut sel_valid = vec![0u8; b * max_s];
    let mut e_ids = vec![0i64; b * max_e];
    let mut e_state = vec![0.0f32; b * max_e * ENEMY_STATE_DIM];
    let mut e_valid = vec![0u8; b * max_e];
    let mut stasis_ids = vec![0i64; b * st_w];
    let mut stasis_state = vec![0.0f32; b * st_w * CARD_STATE_DIM];
    let mut stasis_valid = vec![0u8; b * st_w];
    let mut r_ids = vec![0i64; b * max_r];
    let mut r_vals = vec![0.0f32; b * max_r * RELIC_COUNTER_SLOTS];
    let mut r_valid = vec![0u8; b * max_r];
    let mut po_ids = vec![0i64; b * max_po];
    let mut po_valid = vec![0u8; b * max_po];
    let mut cand_kind = vec![END_TURN_CODE; b * max_a];
    let mut cand_slot = vec![0i64; b * max_a];
    let mut cand_target = vec![0i64; b * max_a];
    let mut cand_has_target = vec![0.0f32; b * max_a];
    let mut cand_valid = vec![0u8; b * max_a];

    let mut lens_hand = Vec::with_capacity(b);
    let mut lens_pile = Vec::with_capacity(b);
    let mut lens_sel = Vec::with_capacity(b);
    let mut lens_e = Vec::with_capacity(b);
    let mut lens_r = Vec::with_capacity(b);
    let mut lens_po = Vec::with_capacity(b);
    let mut lens_cand = Vec::with_capacity(b);
    let mut lens_total = Vec::with_capacity(b);

    for (i, r) in rows.iter().enumerate() {
        p_vec[i * PLAYER_FEATURE_DIM..(i + 1) * PLAYER_FEATURE_DIM].copy_from_slice(&r.p_vec);
        sel_kind[i] = r.sel_kind;

        for (j, c) in r.hand.iter().enumerate() {
            let idx = i * max_h + j;
            hand_ids[idx] = c.id;
            hand_state[idx * CARD_STATE_DIM..(idx + 1) * CARD_STATE_DIM]
                .copy_from_slice(&c.state_f32);
            hand_valid[idx] = 1;
        }

        let mut p_len = 0usize;
        if let Some(fp) = &folded_piles {
            let (d, di, ex) = &fp[i];
            for (grp, list) in [(2i64, d), (3i64, di), (4i64, ex)] {
                for (c, lc) in list {
                    let idx = i * max_p + p_len;
                    pile_ids[idx] = c.id;
                    pile_state[idx * CARD_STATE_DIM..(idx + 1) * CARD_STATE_DIM]
                        .copy_from_slice(&c.state_f32);
                    pile_group[idx] = grp;
                    pile_log_count[idx] = *lc;
                    pile_valid[idx] = 1;
                    p_len += 1;
                }
            }
        } else {
            for (grp, list) in [(2i64, &r.draw), (3i64, &r.discard), (4i64, &r.exhaust)] {
                for c in list {
                    let idx = i * max_p + p_len;
                    pile_ids[idx] = c.id;
                    pile_state[idx * CARD_STATE_DIM..(idx + 1) * CARD_STATE_DIM]
                        .copy_from_slice(&c.state_f32);
                    pile_group[idx] = grp;
                    pile_valid[idx] = 1;
                    p_len += 1;
                }
            }
        }

        for (j, c) in r.sel_cards.iter().enumerate() {
            let idx = i * max_s + j;
            sel_ids[idx] = c.id;
            sel_state[idx * CARD_STATE_DIM..(idx + 1) * CARD_STATE_DIM]
                .copy_from_slice(&c.state_f32);
            sel_flags[idx] = r.sel_flags[j];
            sel_valid[idx] = 1;
        }

        for j in 0..r.e_ids.len() {
            let idx = i * max_e + j;
            e_ids[idx] = r.e_ids[j];
            e_state[idx * ENEMY_STATE_DIM..(idx + 1) * ENEMY_STATE_DIM]
                .copy_from_slice(&r.e_state[j]);
            e_valid[idx] = 1;
            if has_stasis {
                if let Some(sc) = &r.stasis[j] {
                    let sidx = i * st_w + j;
                    stasis_ids[sidx] = sc.id;
                    stasis_state[sidx * CARD_STATE_DIM..(sidx + 1) * CARD_STATE_DIM]
                        .copy_from_slice(&sc.state_f32);
                    stasis_valid[sidx] = 1;
                }
            }
        }

        for j in 0..r.r_ids.len() {
            let idx = i * max_r + j;
            r_ids[idx] = r.r_ids[j];
            r_vals[idx * RELIC_COUNTER_SLOTS..(idx + 1) * RELIC_COUNTER_SLOTS]
                .copy_from_slice(&r.r_vals[j]);
            r_valid[idx] = 1;
        }

        for j in 0..r.po_ids.len() {
            let idx = i * max_po + j;
            po_ids[idx] = r.po_ids[j];
            po_valid[idx] = 1;
        }

        for j in 0..r.cand_kind.len() {
            let idx = i * max_a + j;
            cand_kind[idx] = r.cand_kind[j];
            cand_slot[idx] = r.cand_slot[j];
            cand_target[idx] = r.cand_target[j];
            cand_has_target[idx] = r.cand_has_target[j];
            cand_valid[idx] = r.cand_valid[j];
        }

        let lh = r.hand.len() as i64;
        let lp = p_len as i64;
        let ls = r.sel_cards.len() as i64;
        let le = r.e_ids.len() as i64;
        let lr = r.r_ids.len() as i64;
        let lpo = r.po_ids.len() as i64;
        let lc = r.cand_kind.len() as i64;
        lens_hand.push(lh);
        lens_pile.push(lp);
        lens_sel.push(ls);
        lens_e.push(le);
        lens_r.push(lr);
        lens_po.push(lpo);
        lens_cand.push(lc);
        lens_total.push(3 + lh + lp + le + lr + lpo + ls);
    }

    PackedCombatBatch {
        bsize: b,
        max_h,
        max_p,
        max_s,
        max_e,
        st_w,
        max_r,
        max_po,
        max_a,
        has_stasis,
        has_potion_act,
        has_pile_dups,
        p_vec,
        sel_kind,
        hand_ids,
        hand_state,
        hand_valid,
        pile_ids,
        pile_state,
        pile_group,
        pile_log_count,
        pile_valid,
        sel_ids,
        sel_state,
        sel_flags,
        sel_valid,
        e_ids,
        e_state,
        e_valid,
        stasis_ids,
        stasis_state,
        stasis_valid,
        r_ids,
        r_vals,
        r_valid,
        po_ids,
        po_valid,
        cand_kind,
        cand_slot,
        cand_target,
        cand_has_target,
        cand_valid,
        lens_hand,
        lens_pile,
        lens_sel,
        lens_e,
        lens_r,
        lens_po,
        lens_cand,
        lens_total,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_card(id: i64, cost: i64) -> CardEntry {
        CardEntry {
            id,
            state_i64: [0, cost, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            state_f32: [
                0.0,
                cost as f32,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ],
        }
    }

    #[test]
    fn dedup_pile_matches_le_byte_order_and_log_counts() {
        // 256 (LE: 0x00, 0x01, ...) sorts BEFORE 1 (LE: 0x01, 0x00, ...) in NumPy void order
        let cards = vec![mk_card(1, 1), mk_card(256, 1), mk_card(1, 1)];
        let (out, had_dups) = dedup_pile_for_row(&cards);
        assert!(had_dups);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].0.id, 256);
        assert!((out[0].1 - 0.0).abs() < 1e-6);
        assert_eq!(out[1].0.id, 1);
        assert!((out[1].1 - 2.0f32.ln()).abs() < 1e-6);
    }

    #[test]
    fn pack_combat_rows_pads_stasis_to_max_enemy_width() {
        let mut r_stasis = CombatRow {
            p_vec: [0.0; PLAYER_FEATURE_DIM],
            sel_kind: 0,
            hand: vec![],
            draw: vec![],
            discard: vec![],
            exhaust: vec![],
            sel_cards: vec![],
            sel_flags: vec![],
            e_ids: vec![1, 2],
            e_state: vec![[0.0; ENEMY_STATE_DIM]; 2],
            stasis: vec![Some(mk_card(10, 1)), None],
            has_stasis: true,
            r_ids: vec![],
            r_vals: vec![],
            po_ids: vec![],
            cand_kind: vec![1],
            cand_slot: vec![0],
            cand_target: vec![0],
            cand_has_target: vec![0.0],
            cand_valid: vec![1],
            has_potion_act: false,
        };
        let r_wide = CombatRow {
            e_ids: vec![1, 2, 3, 4],
            e_state: vec![[0.0; ENEMY_STATE_DIM]; 4],
            stasis: vec![None; 4],
            has_stasis: false,
            ..r_stasis.clone()
        };
        r_stasis.e_ids.truncate(2);
        let packed = pack_combat_rows(&[&r_stasis, &r_wide]);
        assert!(packed.has_stasis);
        assert_eq!(packed.max_e, 4);
        assert_eq!(packed.st_w, 4);
        assert_eq!(packed.stasis_ids.len(), 2 * 4);
        assert_eq!(packed.stasis_valid[0], 1);
        assert_eq!(packed.stasis_valid[1], 0);
        assert_eq!(packed.stasis_valid[4], 0);
    }
}
