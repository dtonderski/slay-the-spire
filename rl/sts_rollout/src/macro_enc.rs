//! Structurally fair macro observation & action encoder (consumes FairRunObservation + PublicChoice ONLY).

use sts_env::{
    FairCard, FairCardSlot, FairMapNode, FairMapObservation, FairRunObservation, FairRunScreen,
    PublicChoice,
};

use crate::vocab::MacroVocab;

pub const IDS: usize = 6;
pub const MACRO_NUMBERS: usize = 31;
pub const COUNTER_SLOTS: usize = 3;

const HP_FRACTION: usize = 0;
const HP: usize = 1;
const MAX_HP: usize = 2;
const GOLD: usize = 3;
const FLOOR: usize = 4;
const DECK_SIZE: usize = 5;
const RUBY: usize = 6;
const EMERALD: usize = 7;
const SAPPHIRE: usize = 8;
const FINAL_ACT: usize = 9;
const PRICE: usize = 10;
const AFFORDABLE: usize = 11;
const AMOUNT: usize = 12;
const DISTANCE: usize = 13;
const BURNING: usize = 14;
const UPGRADES: usize = 15;
const AHEAD: usize = 16;
const COST: usize = 23;
const COST_MODIFIED: usize = 24;
const TEMPORARY: usize = 25;
const DYNAMIC: usize = 26;
const SELECTED: usize = 27;
const COUNTERS: usize = 28;

fn room_index(room_kind: &str) -> Option<usize> {
    match room_kind {
        "combat" => Some(0),
        "elite" => Some(1),
        "event" => Some(2),
        "rest" => Some(3),
        "shop" => Some(4),
        "treasure" => Some(5),
        "boss" => Some(6),
        _ => None,
    }
}

#[derive(Clone, Default)]
pub struct ClosedCardRewards {
    pub queued: Option<Vec<bool>>,
    pub shown_slot: Option<usize>,
    pub closed_cards: Vec<FairCardSlot>,
}

impl ClosedCardRewards {
    pub fn blocks(&self, obs: &FairRunObservation, action: PublicChoice) -> bool {
        let Some(queued) = &self.queued else {
            return false;
        };
        let FairRunScreen::Reward(screen) = &obs.screen else {
            return false;
        };
        match action {
            PublicChoice::OpenQueuedCardReward { reward_slot } => queued
                .get(usize::from(reward_slot))
                .copied()
                .unwrap_or(false),
            PublicChoice::OpenCardReward => {
                if screen.cards.is_empty() {
                    return !queued.is_empty() && queued[0];
                }
                if let Some(slot) = self.shown_slot {
                    return queued.get(slot).copied().unwrap_or(false);
                }
                screen.cards == self.closed_cards
            }
            _ => false,
        }
    }

    pub fn advanced(
        &self,
        before: Option<&FairRunObservation>,
        action: PublicChoice,
        after: Option<&FairRunObservation>,
    ) -> Result<Self, String> {
        let Some(after_obs) = after else {
            return Ok(Self::default());
        };
        if !matches!(
            after_obs.screen,
            FairRunScreen::Reward(_)
                | FairRunScreen::Grid(_)
                | FairRunScreen::Idle
                | FairRunScreen::Map(_)
        ) {
            return Ok(Self::default());
        }
        let Some(before_obs) = before else {
            return Ok(self.clone());
        };
        let FairRunScreen::Reward(screen) = &before_obs.screen else {
            return Ok(self.clone());
        };

        let mut queued = self
            .queued
            .clone()
            .unwrap_or_else(|| vec![false; screen.queued_card_rewards.len()]);
        if queued.len() != screen.queued_card_rewards.len() {
            return Err("Untracked change of public queued card rewards".to_owned());
        }
        let mut shown_slot = self.shown_slot;
        let mut closed_cards = self.closed_cards.clone();

        match action {
            PublicChoice::OpenQueuedCardReward { reward_slot } => {
                shown_slot = Some(usize::from(reward_slot));
            }
            PublicChoice::OpenCardReward if screen.cards.is_empty() => {
                shown_slot = if !queued.is_empty() { Some(0) } else { None };
            }
            _ => {}
        }

        let after_cards: &[FairCardSlot] = match &after_obs.screen {
            FairRunScreen::Reward(r) => &r.cards,
            _ => &screen.cards,
        };

        if screen.card_reward_flow == "active" && after_cards.is_empty() {
            if let Some(slot) = shown_slot {
                if slot < queued.len() {
                    queued.remove(slot);
                }
            }
            shown_slot = None;
        } else if matches!(action, PublicChoice::CloseCardReward) {
            if let Some(slot) = shown_slot {
                if slot < queued.len() {
                    queued[slot] = true;
                }
            } else {
                closed_cards = after_cards.to_vec();
            }
        } else if after_cards != screen.cards.as_slice()
            && !matches!(
                action,
                PublicChoice::OpenCardReward | PublicChoice::OpenQueuedCardReward { .. }
            )
        {
            shown_slot = None;
        }

        Ok(Self {
            queued: Some(queued),
            shown_slot,
            closed_cards,
        })
    }
}

pub fn macro_eligibility(
    obs: &FairRunObservation,
    choices: &[PublicChoice],
    shop_finished: bool,
    closed_cards: &ClosedCardRewards,
    avoid_prismatic: bool,
) -> Result<Vec<bool>, String> {
    let direct_smith = choices
        .iter()
        .any(|c| matches!(c, PublicChoice::RestSmith { .. }));
    let has_confirm_grid = matches!(obs.screen, FairRunScreen::Grid(_))
        && choices
            .iter()
            .any(|c| matches!(c, PublicChoice::ConfirmGrid));
    let has_boss_proceed = match &obs.screen {
        FairRunScreen::Reward(r) => {
            !r.boss_relic_choices.is_empty()
                && choices.iter().any(|c| matches!(c, PublicChoice::Proceed))
        }
        _ => false,
    };
    let has_sozu = obs.context.relics.iter().any(|r| r.content_key == "Sozu");
    let belt_full = !obs.context.potion_slots.is_empty()
        && obs
            .context
            .potion_slots
            .iter()
            .all(|s| s.content_key.is_some());
    let all_open_card = choices.iter().all(|c| {
        matches!(
            c,
            PublicChoice::OpenCardReward | PublicChoice::OpenQueuedCardReward { .. }
        )
    });
    let use_closed = !all_open_card;

    let mut result = Vec::with_capacity(choices.len());
    for &action in choices {
        let relic_key: Option<&str> = match action {
            PublicChoice::BuyShopRelic { shop_slot } => {
                let FairRunScreen::Shop(s) = &obs.screen else {
                    return Err("Expected shop screen".to_owned());
                };
                Some(
                    s.relics
                        .get(usize::from(shop_slot))
                        .ok_or("Unresolved public relic reference")?
                        .content_key
                        .as_str(),
                )
            }
            PublicChoice::TakeRelicReward => {
                let FairRunScreen::Reward(r) = &obs.screen else {
                    return Err("Expected reward screen".to_owned());
                };
                r.relic_offer.as_deref()
            }
            PublicChoice::TakeRelicRewardAt { reward_slot } => {
                let FairRunScreen::Reward(r) = &obs.screen else {
                    return Err("Expected reward screen".to_owned());
                };
                Some(
                    r.relic_offers
                        .get(usize::from(reward_slot))
                        .ok_or("Unresolved public relic reference")?
                        .content_key
                        .as_str(),
                )
            }
            PublicChoice::ChooseBossRelicReward { reward_slot } => {
                let FairRunScreen::Reward(r) = &obs.screen else {
                    return Err("Expected reward screen".to_owned());
                };
                Some(
                    r.boss_relic_choices
                        .get(usize::from(reward_slot))
                        .ok_or("Unresolved public relic reference")?
                        .as_str(),
                )
            }
            _ => None,
        };

        let mut blocked_grid = false;
        if let FairRunScreen::Grid(gs) = &obs.screen {
            match action {
                PublicChoice::ToggleGridCard { card_slot } => {
                    let slot = usize::from(card_slot);
                    blocked_grid = has_confirm_grid
                        || gs.selected == Some(slot)
                        || gs.selected_indices.contains(&slot);
                }
                PublicChoice::CancelGrid if choices.len() > 1 => {
                    blocked_grid = true;
                }
                _ => {}
            }
        }

        let blocked =
            (avoid_prismatic && choices.len() > 1 && relic_key == Some("Prismatic Shard"))
                || matches!(action, PublicChoice::ReturnToRoom)
                || (shop_finished && matches!(action, PublicChoice::EnterShop))
                || (direct_smith && matches!(action, PublicChoice::RestOpenSmith))
                || (use_closed && closed_cards.blocks(obs, action))
                || (matches!(action, PublicChoice::SkipReward) && has_boss_proceed)
                || (matches!(action, PublicChoice::TakePotionReward { .. })
                    && belt_full
                    && !has_sozu
                    && choices.len() > 1)
                || blocked_grid;

        result.push(!blocked);
    }

    if !result.iter().any(|&ok| ok) {
        return Err("Policy restriction left no eligible macro action".to_owned());
    }
    Ok(result)
}

fn write_card(
    v: &MacroVocab,
    ids: &mut [i64; IDS],
    nums: &mut [f32; MACRO_NUMBERS],
    col0: usize,
    card: &FairCard,
) -> Result<usize, String> {
    let mut col = col0;
    ids[col] = v.card_id(&card.content_key)?;
    col += 1;
    if card.content_key.ends_with('+') || card.upgrade_level > 0 {
        ids[col] = v.t_upgraded;
        col += 1;
    }
    if card.bottled {
        ids[col] = v.t_bottled;
        col += 1;
    }
    let d = &card.dynamic;
    let dyn_sum = d.rampage_damage_bonus.unwrap_or(0)
        + d.ritual_dagger_damage_bonus.unwrap_or(0)
        + d.windmill_retain_damage.unwrap_or(0)
        + d.steam_barrier_block_reduction.unwrap_or(0);
    nums[UPGRADES] = (f64::from(card.upgrade_level) / 5.0) as f32;
    nums[COST] = (f64::from(card.cost) / 3.0) as f32;
    nums[COST_MODIFIED] = if card.cost_is_modified { 1.0 } else { 0.0 };
    nums[TEMPORARY] = if card.temporary { 1.0 } else { 0.0 };
    nums[DYNAMIC] = (f64::from(dyn_sum) / 10.0) as f32;
    Ok(col)
}

/// BFS from `start` returning `(slot, distance)` in exact BFS insertion order (matching Python `_ahead`).
fn bfs_ahead(nodes: &[FairMapNode], start: &[usize]) -> Vec<(usize, usize)> {
    let mut visited = vec![false; nodes.len()];
    let mut out = Vec::with_capacity(nodes.len());
    let mut frontier = Vec::with_capacity(start.len());
    for &s in start {
        if s < nodes.len() && !visited[s] {
            visited[s] = true;
            out.push((s, 1));
            frontier.push((s, 1usize));
        }
    }
    let mut next_frontier = Vec::new();
    while !frontier.is_empty() {
        next_frontier.clear();
        for &(slot, dist) in &frontier {
            for &child in &nodes[slot].children {
                if child < nodes.len() && !visited[child] {
                    visited[child] = true;
                    out.push((child, dist + 1));
                    next_frontier.push((child, dist + 1));
                }
            }
        }
        std::mem::swap(&mut frontier, &mut next_frontier);
    }
    out
}

fn map_node_ahead_vec(nodes: &[FairMapNode], node_slot: usize) -> [f32; 7] {
    let mut vec = [0.0f32; 7];
    let ahead = bfs_ahead(nodes, &nodes[node_slot].children);
    if !ahead.is_empty() {
        let mut counts = [0u32; 7];
        for (slot, _) in ahead {
            if let Some(idx) = room_index(&nodes[slot].room_kind) {
                counts[idx] += 1;
            }
        }
        let denom = counts.iter().sum::<u32>().max(1) as f64;
        for col in 0..7 {
            vec[col] = (f64::from(counts[col]) / denom) as f32;
        }
    }
    vec
}

#[derive(Clone)]
pub struct MacroRow {
    pub ids: Vec<[i64; IDS]>,
    pub numbers: Vec<[f32; MACRO_NUMBERS]>,
    pub count: usize,
    pub eligibility: Vec<bool>,
    pub smith_indices: Vec<usize>,
}

pub fn encode_macro_row(
    obs: &FairRunObservation,
    choices: &[PublicChoice],
    previous_kind: Option<&str>,
    shop_finished: bool,
    closed_cards: &ClosedCardRewards,
    avoid_prismatic: bool,
) -> Result<MacroRow, String> {
    let v = MacroVocab::global();
    let eligibility =
        macro_eligibility(obs, choices, shop_finished, closed_cards, avoid_prismatic)?;
    let smith_indices: Vec<usize> = choices
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            (eligibility[i] && matches!(c, PublicChoice::RestSmith { .. })).then_some(i)
        })
        .collect();

    let ctx = &obs.context;
    let detail: &str = match &obs.screen {
        FairRunScreen::Event(s) => &s.event,
        FairRunScreen::Grid(s) => &s.purpose,
        FairRunScreen::Treasure(s) => &s.chest_size,
        FairRunScreen::Reward(s) => &s.card_reward_flow,
        _ => "",
    };

    let map_ahead = ctx
        .map
        .as_ref()
        .map(|m: &FairMapObservation| bfs_ahead(&m.nodes, &m.reachable_nodes));
    let n_map = map_ahead.as_ref().map_or(0, Vec::len);
    let n_rc = match &obs.screen {
        FairRunScreen::Reward(r) => r.cards.len(),
        _ => 0,
    };
    let n_shop = match &obs.screen {
        FairRunScreen::Shop(s) => {
            s.cards.iter().filter(|o| !o.sold).count()
                + s.relics.iter().filter(|o| !o.sold).count()
                + s.potions.iter().filter(|o| !o.sold).count()
        }
        _ => 0,
    };
    let total = 1
        + ctx.deck.len()
        + n_rc
        + n_shop
        + ctx.relics.len()
        + ctx.potion_slots.len()
        + n_map
        + choices.len();

    let mut ids = Vec::with_capacity(total);
    let mut numbers = Vec::with_capacity(total);

    // 0: Summary token
    let boss_tag = match &ctx.act_boss {
        Some(b) => format!("boss={b}"),
        None => "boss=None".to_owned(),
    };
    let prev_tag = match previous_kind {
        Some(k) => format!("previous={k}"),
        None => "previous=None".to_owned(),
    };
    ids.push([
        v.t_summary,
        v.text_id(&format!("screen={}", obs.screen.kind())),
        v.text_id(&format!("act={}", ctx.act)),
        v.text_id(&boss_tag),
        v.text_id(&format!("detail={detail}")),
        v.text_id(&prev_tag),
    ]);
    let mut s_num = [0.0f32; MACRO_NUMBERS];
    s_num[HP_FRACTION] = (f64::from(ctx.player_hp) / f64::from(ctx.player_max_hp.max(1))) as f32;
    s_num[HP] = (f64::from(ctx.player_hp) / 100.0) as f32;
    s_num[MAX_HP] = (f64::from(ctx.player_max_hp) / 100.0) as f32;
    s_num[GOLD] = (f64::from(ctx.gold).ln_1p() / 7.0) as f32;
    s_num[FLOOR] = (f64::from(ctx.floor) / 55.0) as f32;
    s_num[DECK_SIZE] = (ctx.deck.len() as f64 / 40.0) as f32;
    s_num[RUBY] = if ctx.keys.ruby { 1.0 } else { 0.0 };
    s_num[EMERALD] = if ctx.keys.emerald { 1.0 } else { 0.0 };
    s_num[SAPPHIRE] = if ctx.keys.sapphire { 1.0 } else { 0.0 };
    s_num[FINAL_ACT] = if ctx.final_act_available { 1.0 } else { 0.0 };
    numbers.push(s_num);

    // Deck tokens
    for card in &ctx.deck {
        let mut row_id = [0i64; IDS];
        let mut row_num = [0.0f32; MACRO_NUMBERS];
        row_id[0] = v.t_deck;
        write_card(v, &mut row_id, &mut row_num, 1, card)?;
        ids.push(row_id);
        numbers.push(row_num);
    }

    // Reward cards
    if let FairRunScreen::Reward(r) = &obs.screen {
        for slot in &r.cards {
            let mut row_id = [0i64; IDS];
            let mut row_num = [0.0f32; MACRO_NUMBERS];
            row_id[0] = v.t_reward_card;
            write_card(v, &mut row_id, &mut row_num, 1, &slot.card)?;
            ids.push(row_id);
            numbers.push(row_num);
        }
    }

    // Unsold shop offers (cards, relics, potions)
    if let FairRunScreen::Shop(s) = &obs.screen {
        for o in s.cards.iter().filter(|o| !o.sold) {
            let mut row_id = [0i64; IDS];
            let mut row_num = [0.0f32; MACRO_NUMBERS];
            row_id[0] = v.t_shop_offer;
            write_card(v, &mut row_id, &mut row_num, 1, &o.card)?;
            row_num[PRICE] = (f64::from(o.price) / 100.0) as f32;
            row_num[AFFORDABLE] = if ctx.gold >= o.price { 1.0 } else { 0.0 };
            ids.push(row_id);
            numbers.push(row_num);
        }
        for o in s.relics.iter().filter(|o| !o.sold) {
            let mut row_id = [0i64; IDS];
            let mut row_num = [0.0f32; MACRO_NUMBERS];
            row_id[0] = v.t_shop_offer;
            row_id[1] = v.relic_id(&o.content_key)?;
            row_num[PRICE] = (f64::from(o.price) / 100.0) as f32;
            row_num[AFFORDABLE] = if ctx.gold >= o.price { 1.0 } else { 0.0 };
            ids.push(row_id);
            numbers.push(row_num);
        }
        for o in s.potions.iter().filter(|o| !o.sold) {
            let mut row_id = [0i64; IDS];
            let mut row_num = [0.0f32; MACRO_NUMBERS];
            row_id[0] = v.t_shop_offer;
            row_id[1] = v.potion_id(&o.content_key)?;
            row_num[PRICE] = (f64::from(o.price) / 100.0) as f32;
            row_num[AFFORDABLE] = if ctx.gold >= o.price { 1.0 } else { 0.0 };
            ids.push(row_id);
            numbers.push(row_num);
        }
    }

    // Relics
    for relic in &ctx.relics {
        if relic.state.len() > COUNTER_SLOTS {
            return Err(format!("Too many public counters on {}", relic.content_key));
        }
        let mut row_id = [0i64; IDS];
        let mut row_num = [0.0f32; MACRO_NUMBERS];
        row_id[0] = v.t_relic;
        row_id[1] = v.relic_id(&relic.content_key)?;
        if !relic.state.is_empty() {
            let mut sorted: Vec<(&str, i64)> = relic
                .state
                .iter()
                .map(|c| (c.key.as_str(), c.value))
                .collect();
            sorted.sort_unstable_by_key(|&(k, _)| k);
            for (j, &(_, val)) in sorted.iter().enumerate() {
                row_num[COUNTERS + j] = (val as f64 / 10.0) as f32;
            }
        }
        ids.push(row_id);
        numbers.push(row_num);
    }

    // Potions
    for ps in &ctx.potion_slots {
        let mut row_id = [0i64; IDS];
        row_id[0] = v.t_potion;
        row_id[1] = match &ps.content_key {
            Some(k) => v.potion_id(k)?,
            None => v.t_empty,
        };
        ids.push(row_id);
        numbers.push([0.0f32; MACRO_NUMBERS]);
    }

    // Map ahead nodes
    if let (Some(map), Some(ahead)) = (&ctx.map, &map_ahead) {
        for &(slot, dist) in ahead {
            let nd = &map.nodes[slot];
            let mut row_id = [0i64; IDS];
            let mut row_num = [0.0f32; MACRO_NUMBERS];
            row_id[0] = v.t_map;
            row_id[1] = v.text_id(&format!("room={}", nd.room_kind));
            row_num[DISTANCE] = (dist as f64 / 15.0) as f32;
            row_num[BURNING] = if nd.burning_elite { 1.0 } else { 0.0 };
            ids.push(row_id);
            numbers.push(row_num);
        }
    }

    // Candidate tokens
    for &action in choices {
        let mut row_id = [0i64; IDS];
        let mut row_num = [0.0f32; MACRO_NUMBERS];
        row_id[0] = v.t_candidate;
        row_id[1] = v.text_id(&format!("kind={}", action.kind()));
        let mut col = 2usize;

        match action {
            PublicChoice::OpenShopRemove => {
                let FairRunScreen::Shop(s) = &obs.screen else {
                    return Err("Expected shop screen".to_owned());
                };
                let cost = s.remove_cost.ok_or("Missing shop remove_cost")?;
                row_num[PRICE] = (f64::from(cost) / 100.0) as f32;
                row_num[AFFORDABLE] = if ctx.gold >= cost { 1.0 } else { 0.0 };
            }
            PublicChoice::UsePotionSlot { potion_slot, .. }
            | PublicChoice::DiscardPotionSlot { potion_slot } => {
                let ps = ctx
                    .potion_slots
                    .get(usize::from(potion_slot))
                    .ok_or("Unresolved potion_slot")?;
                if let Some(k) = &ps.content_key {
                    row_id[col] = v.potion_id(k)?;
                    col += 1;
                }
            }
            PublicChoice::ChooseEventOption { option_slot } => {
                if let FairRunScreen::Event(ev) = &obs.screen {
                    let ch = ev
                        .choices
                        .get(usize::from(option_slot))
                        .ok_or("Unresolved event option_slot")?;
                    row_id[col] = v.text_id(&format!("choice={}:{}", ev.event, ch.label));
                    col += 1;
                }
            }
            PublicChoice::ToggleGridCard { card_slot } => {
                let FairRunScreen::Grid(gs) = &obs.screen else {
                    return Err("Expected grid screen".to_owned());
                };
                let slot = usize::from(card_slot);
                let item = gs.cards.get(slot).ok_or("Unresolved grid card_slot")?;
                col = write_card(v, &mut row_id, &mut row_num, col, &item.card)?;
                row_num[SELECTED] =
                    if gs.selected == Some(slot) || gs.selected_indices.contains(&slot) {
                        1.0
                    } else {
                        0.0
                    };
            }
            PublicChoice::RestSmith { card_slot } | PublicChoice::RestRemoveCard { card_slot } => {
                let slot = usize::from(card_slot);
                let card = match &obs.screen {
                    FairRunScreen::Grid(gs) => {
                        &gs.cards.get(slot).ok_or("Unresolved grid card_slot")?.card
                    }
                    _ => ctx.deck.get(slot).ok_or("Unresolved deck card_slot")?,
                };
                col = write_card(v, &mut row_id, &mut row_num, col, card)?;
            }
            PublicChoice::ChooseMapNode { node_slot } => {
                let FairRunScreen::Map(ms) = &obs.screen else {
                    return Err("Expected map screen".to_owned());
                };
                let slot = usize::from(node_slot);
                let node = ms.nodes.get(slot).ok_or("Unresolved map node_slot")?;
                row_id[col] = v.text_id(&format!("room={}", node.room_kind));
                col += 1;
                row_num[BURNING] = if node.burning_elite { 1.0 } else { 0.0 };
                let av = map_node_ahead_vec(&ms.nodes, slot);
                row_num[AHEAD..AHEAD + 7].copy_from_slice(&av);
            }
            PublicChoice::BuyShopCard { shop_slot } => {
                let FairRunScreen::Shop(s) = &obs.screen else {
                    return Err("Expected shop screen".to_owned());
                };
                let o = s
                    .cards
                    .get(usize::from(shop_slot))
                    .ok_or("Unresolved shop card slot")?;
                col = write_card(v, &mut row_id, &mut row_num, col, &o.card)?;
                row_num[PRICE] = (f64::from(o.price) / 100.0) as f32;
                row_num[AFFORDABLE] = if ctx.gold >= o.price { 1.0 } else { 0.0 };
            }
            PublicChoice::BuyShopRelic { shop_slot } => {
                let FairRunScreen::Shop(s) = &obs.screen else {
                    return Err("Expected shop screen".to_owned());
                };
                let o = s
                    .relics
                    .get(usize::from(shop_slot))
                    .ok_or("Unresolved shop relic slot")?;
                row_id[col] = v.relic_id(&o.content_key)?;
                col += 1;
                row_num[PRICE] = (f64::from(o.price) / 100.0) as f32;
                row_num[AFFORDABLE] = if ctx.gold >= o.price { 1.0 } else { 0.0 };
            }
            PublicChoice::BuyShopPotion { shop_slot } => {
                let FairRunScreen::Shop(s) = &obs.screen else {
                    return Err("Expected shop screen".to_owned());
                };
                let o = s
                    .potions
                    .get(usize::from(shop_slot))
                    .ok_or("Unresolved shop potion slot")?;
                row_id[col] = v.potion_id(&o.content_key)?;
                col += 1;
                row_num[PRICE] = (f64::from(o.price) / 100.0) as f32;
                row_num[AFFORDABLE] = if ctx.gold >= o.price { 1.0 } else { 0.0 };
            }
            PublicChoice::TakeCardReward { reward_slot } => {
                if let FairRunScreen::Reward(r) = &obs.screen {
                    let c = r
                        .cards
                        .get(usize::from(reward_slot))
                        .ok_or("Unresolved card reward slot")?;
                    col = write_card(v, &mut row_id, &mut row_num, col, &c.card)?;
                }
            }
            PublicChoice::TakeRelicRewardAt { reward_slot } => {
                if let FairRunScreen::Reward(r) = &obs.screen {
                    let o = r
                        .relic_offers
                        .get(usize::from(reward_slot))
                        .ok_or("Unresolved relic_offers slot")?;
                    row_id[col] = v.relic_id(&o.content_key)?;
                    col += 1;
                }
            }
            PublicChoice::ChooseBossRelicReward { reward_slot } => {
                if let FairRunScreen::Reward(r) = &obs.screen {
                    let key = r
                        .boss_relic_choices
                        .get(usize::from(reward_slot))
                        .ok_or("Unresolved boss relic slot")?;
                    row_id[col] = v.relic_id(key)?;
                    col += 1;
                }
            }
            PublicChoice::OpenQueuedCardReward { reward_slot } => {
                if let FairRunScreen::Reward(r) = &obs.screen {
                    let q = r
                        .queued_card_rewards
                        .get(usize::from(reward_slot))
                        .ok_or("Unresolved queued_card_rewards slot")?;
                    row_num[AMOUNT] = (q.choice_count as f64 / 100.0) as f32;
                }
            }
            PublicChoice::TakePotionReward { reward_slot } => {
                if let FairRunScreen::Reward(r) = &obs.screen {
                    let slot = usize::from(reward_slot);
                    let pk: Option<&str> = if !r.potion_offers.is_empty() {
                        Some(
                            r.potion_offers
                                .get(slot)
                                .ok_or("Unresolved potion_offers slot")?
                                .as_str(),
                        )
                    } else if slot == 0 {
                        r.potion_offer.as_deref()
                    } else {
                        return Err("Unresolved potion_offer slot".to_owned());
                    };
                    if let Some(k) = pk {
                        row_id[col] = v.potion_id(k)?;
                        col += 1;
                    }
                }
            }
            PublicChoice::TakeRelicReward => {
                if let FairRunScreen::Reward(r) = &obs.screen {
                    if let Some(k) = &r.relic_offer {
                        row_id[col] = v.relic_id(k)?;
                        col += 1;
                    }
                }
            }
            PublicChoice::TakeSapphireKey => {
                if let FairRunScreen::Reward(r) = &obs.screen {
                    let slot = r
                        .sapphire_key_relic_slot
                        .ok_or("Missing sapphire_key_relic_slot")?;
                    let o = r
                        .relic_offers
                        .get(slot)
                        .ok_or("Unresolved sapphire_key relic slot")?;
                    row_id[col] = v.relic_id(&o.content_key)?;
                    col += 1;
                }
            }
            PublicChoice::TakeGoldReward => {
                if let FairRunScreen::Reward(r) = &obs.screen {
                    row_num[AMOUNT] = (f64::from(r.gold_offer) / 100.0) as f32;
                }
            }
            PublicChoice::TakeStolenGoldReward => {
                if let FairRunScreen::Reward(r) = &obs.screen {
                    row_num[AMOUNT] = (f64::from(r.stolen_gold_offer) / 100.0) as f32;
                }
            }
            _ => {}
        }
        let _ = col;
        ids.push(row_id);
        numbers.push(row_num);
    }

    Ok(MacroRow {
        ids,
        numbers,
        count: choices.len(),
        eligibility,
        smith_indices,
    })
}

pub struct PackedMacroBatch {
    pub bsize: usize,
    pub max_t: usize,
    pub max_c: usize,
    pub ids: Vec<i64>,
    pub numbers: Vec<f32>,
    pub padding: Vec<u8>,
    pub cand_pos: Vec<i64>,
    pub other_mask: Vec<u8>,
    pub smith_mask: Vec<u8>,
    pub safe_smith_mask: Vec<u8>,
    pub has_smith: Vec<u8>,
    pub token_lengths: Vec<i64>,
    pub cand_lengths: Vec<i64>,
}

pub fn pack_macro_rows(rows: &[&MacroRow]) -> PackedMacroBatch {
    let b = rows.len();
    let max_t = rows.iter().map(|r| r.ids.len()).max().unwrap_or(0);
    let max_c = rows.iter().map(|r| r.count).max().unwrap_or(0);

    let mut ids = vec![0i64; b * max_t * IDS];
    let mut numbers = vec![0.0f32; b * max_t * MACRO_NUMBERS];
    let mut padding = vec![1u8; b * max_t];
    let mut cand_pos = vec![0i64; b * max_c];
    let mut other_mask = vec![0u8; b * max_c];
    let mut smith_mask = vec![0u8; b * max_c];
    let mut safe_smith_mask = vec![0u8; b * max_c];
    let mut has_smith = vec![0u8; b];
    let mut token_lengths = Vec::with_capacity(b);
    let mut cand_lengths = Vec::with_capacity(b);

    for (i, r) in rows.iter().enumerate() {
        let sz = r.ids.len();
        let cnt = r.count;
        token_lengths.push(sz as i64);
        cand_lengths.push(cnt as i64);

        for t in 0..sz {
            let idx = i * max_t + t;
            ids[idx * IDS..(idx + 1) * IDS].copy_from_slice(&r.ids[t]);
            numbers[idx * MACRO_NUMBERS..(idx + 1) * MACRO_NUMBERS].copy_from_slice(&r.numbers[t]);
            padding[idx] = 0;
        }
        let cand_start = sz - cnt;
        for j in 0..cnt {
            cand_pos[i * max_c + j] = (cand_start + j) as i64;
        }
        if !r.smith_indices.is_empty() {
            has_smith[i] = 1;
            for &j in &r.smith_indices {
                smith_mask[i * max_c + j] = 1;
                safe_smith_mask[i * max_c + j] = 1;
            }
            for (j, &ok) in r.eligibility.iter().enumerate() {
                if ok && smith_mask[i * max_c + j] == 0 {
                    other_mask[i * max_c + j] = 1;
                }
            }
        } else {
            for (j, &ok) in r.eligibility.iter().enumerate() {
                if ok {
                    other_mask[i * max_c + j] = 1;
                }
            }
            if max_c > 0 {
                safe_smith_mask[i * max_c] = 1;
            }
        }
    }

    PackedMacroBatch {
        bsize: b,
        max_t,
        max_c,
        ids,
        numbers,
        padding,
        cand_pos,
        other_mask,
        smith_mask,
        safe_smith_mask,
        has_smith,
        token_lengths,
        cand_lengths,
    }
}
