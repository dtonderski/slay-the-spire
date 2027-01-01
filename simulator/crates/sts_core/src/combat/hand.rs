use crate::{
    action::InternalAction,
    combat::{
        transition::{apply_on_exhaust_effects_for_end_turn, dead_branch_card_for_end_turn},
        CombatState,
    },
    content::cards::{
        get_card_definition, BURN_END_TURN_DAMAGE, BURN_ID, DECAY_ID, DOUBT_ID, ENTRENCH_ID,
        ENTRENCH_PLUS_ID, GHOSTLY_ARMOR_ID, GHOSTLY_ARMOR_PLUS_ID, REGRET_ID, SHAME_ID,
    },
    ids::CardId,
    rng::ExternalRngInput,
    CardInstance, SimError, SimResult,
};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum EtherealEndTurnFollowUp {
    DeadBranch(CardInstance),
    GainBlock { amount: i32 },
    DarkEmbraceDraw,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EndOfTurnHandResolution {
    /// The visible hand existed at END click but was completely consumed by
    /// auto-play curses before DiscardAtEndOfTurnAction.
    pub(crate) auto_play_emptied_hand: bool,
    /// Per-ethereal addToBot order: Dead Branch then Dark Embrace (FIDL02353).
    pub(crate) ethereal_follow_ups: Vec<EtherealEndTurnFollowUp>,
    pub(crate) deferred_juggernaut_damage: Vec<i32>,
}

pub fn resolve_end_of_turn_hand(state: &mut CombatState) -> SimResult<()> {
    resolve_end_of_turn_hand_with_deferred_dark_embrace_draws(state).map(|_| ())
}

pub(crate) fn resolve_end_of_turn_hand_with_deferred_dark_embrace_draws(
    state: &mut CombatState,
) -> SimResult<EndOfTurnHandResolution> {
    resolve_end_of_turn_hand_with_queued_autoplay(state, None)
}

/// `queued_autoplay` is the card-instance set `callEndOfTurnActions` queued
/// from the hand at END click. Burns drawn later (Combust / Runic Cube) stay
/// in hand and are discarded without playing (FIDL01762 step 1393).
pub(crate) fn resolve_end_of_turn_hand_with_queued_autoplay(
    state: &mut CombatState,
    queued_autoplay: Option<&std::collections::HashSet<CardId>>,
) -> SimResult<EndOfTurnHandResolution> {
    let mut next = state.clone();
    let resolution = resolve_end_of_turn_hand_inner(&mut next, queued_autoplay, false)?;
    *state = next;
    Ok(resolution)
}

/// Publish hand settlement without executing addToBot block/draw/card actions.
#[cfg(any(test, feature = "test-fixtures"))]
pub(crate) fn resolve_end_of_turn_hand_with_deferred_callbacks(
    state: &mut CombatState,
) -> SimResult<EndOfTurnHandResolution> {
    let mut next = state.clone();
    let resolution = resolve_end_of_turn_hand_inner(&mut next, None, true)?;
    *state = next;
    Ok(resolution)
}

pub(crate) fn draw_dark_embrace_with_follow_ups_deferred(
    state: &mut CombatState,
    count: usize,
) -> SimResult<Vec<InternalAction>> {
    use crate::combat::transition::player_draw_cards_with_deferred_evolve;
    let mut follow_ups = Vec::new();
    for _ in 0..count {
        follow_ups.extend(player_draw_cards_with_deferred_evolve(state, 1)?);
    }
    Ok(follow_ups)
}

fn resolve_end_of_turn_hand_inner(
    state: &mut CombatState,
    queued_autoplay: Option<&std::collections::HashSet<CardId>>,
    defer_block: bool,
) -> SimResult<EndOfTurnHandResolution> {
    let auto_play_emptied_hand = resolve_end_of_turn_autoplay_in_place(state, queued_autoplay)?;
    let mut resolution = exhaust_unplayed_ethereal_cards_inner(state, defer_block)?;
    resolution.auto_play_emptied_hand = auto_play_emptied_hand;
    Ok(resolution)
}

/// Play Burn/Decay/Regret/Doubt/Shame queued by `callEndOfTurnActions`.
/// Constricted and ethereal exhaust belong to later `AbstractRoom.endTurn`
/// actions and must not run here.
pub(crate) fn resolve_end_of_turn_autoplay_with_queued(
    state: &mut CombatState,
    queued_autoplay: Option<&std::collections::HashSet<CardId>>,
) -> SimResult<bool> {
    let mut next = state.clone();
    let auto_play_emptied_hand = resolve_end_of_turn_autoplay_in_place(&mut next, queued_autoplay)?;
    *state = next;
    Ok(auto_play_emptied_hand)
}

fn resolve_end_of_turn_autoplay_in_place(
    state: &mut CombatState,
    queued_autoplay: Option<&std::collections::HashSet<CardId>>,
) -> SimResult<bool> {
    let hand_was_nonempty = !state.piles.hand.is_empty();
    let hand_size_for_regret = state.piles.hand.len() as i32;
    apply_end_of_turn_for_playing_cards_in_hand_order(
        state,
        hand_size_for_regret,
        queued_autoplay,
        false,
    )?;
    Ok(hand_was_nonempty && state.piles.hand.is_empty())
}

pub(crate) fn discard_end_of_turn_hand(state: &mut CombatState) -> SimResult<()> {
    discard_non_retain_hand(state)
}

/// Resolve only the end-turn cards that auto-play before the bulk hand discard.
/// CommunicationMod can observe this queue boundary when Time Warp ends a turn
/// while a hand-selection action is closing.
pub fn resolve_end_of_turn_playing_cards_for_time_warp_lag(
    state: &mut CombatState,
) -> SimResult<()> {
    let hand_size = state.piles.hand.len() as i32;
    apply_end_of_turn_for_playing_cards_in_hand_order(state, hand_size, None, false)
}

fn apply_end_of_turn_for_playing_cards_in_hand_order(
    state: &mut CombatState,
    hand_size: i32,
    queued_autoplay: Option<&std::collections::HashSet<CardId>>,
    skip_curses: bool,
) -> SimResult<()> {
    let hand = std::mem::take(&mut state.piles.hand);

    let mut hand = hand;
    let mut remaining_indices = Vec::with_capacity(hand.len());
    for index in 0..hand.len() {
        let mut card = hand[index];
        let previous_card_in_use = state.card_in_use;
        let queued = queued_autoplay.is_none_or(|ids| ids.contains(&card.id));
        let is_end_turn_curse = matches!(card.content_id, REGRET_ID | DOUBT_ID | SHAME_ID);
        let auto_played = queued
            && matches!(
                card.content_id,
                BURN_ID | DECAY_ID | REGRET_ID | DOUBT_ID | SHAME_ID
            )
            && !(skip_curses && is_end_turn_curse);
        if auto_played {
            // End-turn curses/statuses are queued as cards. AbstractPlayer moves
            // the queued card out of hand into cardInUse before its card action;
            // UseCardAction clears freeToPlayOnce and returns it to discard only
            // after that action settles.
            state.card_in_use = Some(card.id);
            card.free_to_play_once = false;
        }

        let mut settled_before_draw_follow_ups = false;
        let moves_to_discard = if !auto_played {
            remaining_indices.push(index);
            false
        } else {
            match card.content_id {
                BURN_ID => {
                    let burn_damage = if card.upgrades > 0 {
                        BURN_END_TURN_DAMAGE * 2
                    } else {
                        BURN_END_TURN_DAMAGE
                    };
                    let hp_loss =
                        crate::combat::hp_loss::lose_player_blockable_hp(state, burn_damage);
                    settled_before_draw_follow_ups =
                        apply_end_turn_card_hp_loss_hooks_with_live_hand(
                            state,
                            hp_loss,
                            card,
                            &mut hand,
                            &remaining_indices,
                            index,
                        )?;
                    true
                }
                DECAY_ID => {
                    let hp_loss = crate::combat::hp_loss::lose_player_blockable_hp(state, 2);
                    settled_before_draw_follow_ups =
                        apply_end_turn_card_hp_loss_hooks_with_live_hand(
                            state,
                            hp_loss,
                            card,
                            &mut hand,
                            &remaining_indices,
                            index,
                        )?;
                    true
                }
                REGRET_ID => {
                    let hp_loss = crate::combat::hp_loss::lose_player_hp(state, hand_size);
                    settled_before_draw_follow_ups =
                        apply_end_turn_card_hp_loss_hooks_with_live_hand(
                            state,
                            hp_loss,
                            card,
                            &mut hand,
                            &remaining_indices,
                            index,
                        )?;
                    true
                }
                // Doubt is auto-played via CardQueueItem at end of turn (see
                // Doubt.triggerOnEndOfTurnForPlayingCard). That removes it from hand
                // before DiscardAtEndOfTurnAction. Runic Pyramid only skips the bulk
                // hand discard — it does not keep auto-played curses (FIDL00288).
                DOUBT_ID => {
                    let had_no_weak = state.player.powers.weak == 0;
                    crate::relic::apply_player_weak_with_relics(
                        &mut state.player.powers,
                        &state.player.authority.relics,
                        1,
                    )?;
                    if had_no_weak && state.player.powers.weak > 0 {
                        state.player.weak_just_applied = true;
                    }
                    true
                }
                SHAME_ID => {
                    let had_no_frail = state.player.powers.frail == 0;
                    crate::relic::apply_player_frail_with_relics(
                        &mut state.player.powers,
                        &state.player.authority.relics,
                        1,
                    )?;
                    if had_no_frail && state.player.powers.frail > 0 {
                        state.player.frail_just_applied = true;
                    }
                    true
                }
                _ => {
                    remaining_indices.push(index);
                    false
                }
            }
        };

        if !moves_to_discard {
            continue;
        }

        if state.player.hp <= 0 {
            // LoseHPAction is ahead of the queued UseCardAction. A lethal
            // end-turn card therefore remains cardInUse while the queued
            // DiscardAtEndOfTurnAction is cancelled, leaving later hand cards
            // untouched just as the source action queue does.
            let mut remaining = remaining_indices
                .iter()
                .map(|remaining_index| hand[*remaining_index])
                .collect::<Vec<_>>();
            remaining.extend(hand.iter().skip(index + 1).copied());
            remaining.extend(std::mem::take(&mut state.piles.hand));
            state.piles.hand = remaining;
            return Ok(());
        }

        state.card_in_use = previous_card_in_use;
        if !settled_before_draw_follow_ups {
            state.piles.discard_pile.push(card);
        }
    }
    // End-turn card actions can trigger relic draws before the hand cleanup
    // action finishes. Those cards are already in the authoritative hand and
    // must be discarded by the following DiscardAtEndOfTurnAction; do not lose
    // them when replacing the temporary list of cards being processed.
    let drawn_during_cleanup = std::mem::take(&mut state.piles.hand);
    let remaining = remaining_indices
        .into_iter()
        .map(|index| hand[index])
        .collect::<Vec<_>>();
    state.piles.hand = remaining;
    state.piles.hand.extend(drawn_during_cleanup);
    Ok(())
}

fn apply_end_turn_card_hp_loss_hooks_with_live_hand(
    state: &mut CombatState,
    hp_loss: i32,
    settled_card: CardInstance,
    pending_hand: &mut [CardInstance],
    retained_indices: &[usize],
    current_index: usize,
) -> SimResult<bool> {
    // CardQueue removes only the current Burn/Decay/Regret. Every other card
    // remains in the real hand while Runic Cube/Centennial Puzzle draws, so the
    // ten-card cap must include both earlier retained cards and later queued
    // cards. The simulator parks that hand slice while iterating; restore it
    // around the HP-loss hook and keep only newly drawn cards in state storage.
    let mut live_indices = retained_indices.to_vec();
    live_indices.extend((current_index + 1)..pending_hand.len());
    let mut index_by_id = std::collections::HashMap::new();
    let drawn_before = std::mem::take(&mut state.piles.hand);
    for index in &live_indices {
        let card = pending_hand[*index];
        index_by_id.insert(card.id, *index);
        state.piles.hand.push(card);
    }
    state.piles.hand.extend(drawn_before);

    let prior_follow_up_count = state.pending_hp_loss_draw_follow_ups.len();
    crate::combat::hp_loss::apply_player_card_hp_loss_hooks_queued_follow_ups(state, hp_loss)?;
    let settled = state.player.hp > 0;
    if settled {
        state.piles.discard_pile.push(settled_card);
        let follow_ups = state
            .pending_hp_loss_draw_follow_ups
            .split_off(prior_follow_up_count);
        crate::combat::transition::resolve_deferred_draw_follow_ups(
            state,
            follow_ups.into_iter().collect(),
        )?;
    } else {
        // The death screen freezes actions queued by the lethal HP-loss event.
        state
            .pending_hp_loss_draw_follow_ups
            .truncate(prior_follow_up_count);
    }

    let combined = std::mem::take(&mut state.piles.hand);
    for card in combined {
        if let Some(index) = index_by_id.get(&card.id).copied() {
            pending_hand[index] = card;
        } else {
            state.piles.hand.push(card);
        }
    }
    Ok(settled)
}

/// The Bomb can end combat while all status/curse CardQueueItems from
/// `callEndOfTurnActions` still belong to the same turn queue.
pub(crate) fn apply_end_of_turn_autoplay_for_bomb_victory(
    state: &mut CombatState,
) -> SimResult<()> {
    let hand_size = state.piles.hand.len() as i32;
    apply_end_of_turn_for_playing_cards_in_hand_order(state, hand_size, None, false)
}

/// Called only when `room.cannotLose` (e.g. `Darkling`s) bypassed
/// `AbstractMonster.damage()`'s `cleanCardQueue()`. Because
/// `clearPostCombatActions()` only clears `actions` and leaves `cardQueue`
/// intact, queued end-of-turn `Burn` and curse plays still resolve before
/// victory publication (`QLFK00079` s1135).
pub(crate) fn apply_end_of_turn_curses_for_calendar_victory(
    state: &mut CombatState,
) -> SimResult<()> {
    let queued_cards = state
        .piles
        .hand
        .iter()
        .filter(|card| {
            matches!(
                card.content_id,
                BURN_ID | DECAY_ID | REGRET_ID | DOUBT_ID | SHAME_ID
            )
        })
        .map(|card| card.id)
        .collect::<std::collections::HashSet<_>>();
    let hand_size = state.piles.hand.len() as i32;
    apply_end_of_turn_for_playing_cards_in_hand_order(state, hand_size, Some(&queued_cards), false)
}

pub(crate) fn exhaust_unplayed_ethereal_cards(
    state: &mut CombatState,
) -> SimResult<EndOfTurnHandResolution> {
    exhaust_unplayed_ethereal_cards_inner(state, false)
}

fn is_ethereal_card(content_id: crate::ContentId) -> bool {
    get_card_definition(content_id).is_some_and(|definition| definition.keywords.ethereal)
}

fn is_self_retaining_card(content_id: crate::ContentId) -> bool {
    get_card_definition(content_id).is_some_and(|definition| definition.keywords.retain)
}

fn end_of_turn_ethereal_exhaust_order(state: &mut CombatState) -> SimResult<Vec<CardId>> {
    // DiscardAtEndOfTurnAction moves cards with `retain || selfRetain` to limbo
    // before cloning `hand` for `Collections.shuffle(c)`. Equilibrium's
    // `EquilibriumPower.atEndOfTurn` sets `retain = true` on every non-ethereal
    // card beforehand, whereas Runic Pyramid skips only the discard loop and
    // leaves non-ethereal cards in `hand` for the shuffle.
    let non_retained: Vec<CardInstance> = state
        .piles
        .hand
        .iter()
        .copied()
        .filter(|card| {
            !is_self_retaining_card(card.content_id)
                && !(state.player.retain_hand_next_turn && !is_ethereal_card(card.content_id))
        })
        .collect();
    let non_retained_ethereal_count = non_retained
        .iter()
        .filter(|card| is_ethereal_card(card.content_id))
        .count();

    if non_retained_ethereal_count >= 2 && !state.pending_external_rng.is_empty() {
        let ethereal_ids = match state.pending_external_rng.first() {
            Some(ExternalRngInput::DiscardAtEndOfTurnShuffle { order }) => {
                if order.len() != non_retained.len() {
                    return Err(SimError::ExternalRngMismatch(
                        "discard_at_end_of_turn_shuffle",
                    ));
                }
                let mut seen = vec![false; non_retained.len()];
                for &hand_index in order {
                    let Some(slot) = seen.get_mut(hand_index) else {
                        return Err(SimError::ExternalRngMismatch(
                            "discard_at_end_of_turn_shuffle",
                        ));
                    };
                    if *slot {
                        return Err(SimError::ExternalRngMismatch(
                            "discard_at_end_of_turn_shuffle",
                        ));
                    }
                    *slot = true;
                }
                // DiscardAtEndOfTurnAction iterates `order` forward and calls
                // `triggerOnEndOfPlayerTurn()`, each queuing via `addToTop`, so
                // queued actions execute in reverse `order` (LIFO). Entrench and
                // Ghostly Armor override `triggerOnEndOfPlayerTurn()` to
                // `addToTop(new ExhaustAllEtherealAction())`, which scans live
                // hand forward and `addToTop`s `ExhaustSpecificCardAction` per
                // ethereal — exhausting remaining ethereals in reverse hand order.
                let mut remaining_ethereal_in_hand: Vec<CardId> = non_retained
                    .iter()
                    .filter(|card| is_ethereal_card(card.content_id))
                    .map(|card| card.id)
                    .collect();
                let mut ids = Vec::with_capacity(remaining_ethereal_in_hand.len());
                for &hand_index in order.iter().rev() {
                    let card = non_retained[hand_index];
                    if matches!(
                        card.content_id,
                        ENTRENCH_ID | ENTRENCH_PLUS_ID | GHOSTLY_ARMOR_ID | GHOSTLY_ARMOR_PLUS_ID
                    ) {
                        while let Some(id) = remaining_ethereal_in_hand.pop() {
                            ids.push(id);
                        }
                        break;
                    }
                    if is_ethereal_card(card.content_id) {
                        if let Some(pos) = remaining_ethereal_in_hand
                            .iter()
                            .position(|&id| id == card.id)
                        {
                            remaining_ethereal_in_hand.remove(pos);
                            ids.push(card.id);
                        }
                    }
                }
                ids
            }
            Some(_) => {
                return Err(SimError::ExternalRngMismatch(
                    "discard_at_end_of_turn_shuffle",
                ));
            }
            None => unreachable!(),
        };
        state.pending_external_rng.remove(0);
        return Ok(ethereal_ids);
    }

    // Legacy traces collected before DiscardAtEndOfTurnAction shuffle capture
    // (and single-ethereal turns where shuffle order is invariant) retain the
    // existing reverse-hand-order sequence.
    let mut ethereal_ids: Vec<CardId> = state
        .piles
        .hand
        .iter()
        .filter(|card| is_ethereal_card(card.content_id))
        .map(|card| card.id)
        .collect();
    ethereal_ids.reverse();
    Ok(ethereal_ids)
}

fn exhaust_unplayed_ethereal_cards_inner(
    state: &mut CombatState,
    defer_block: bool,
) -> SimResult<EndOfTurnHandResolution> {
    let ethereal_ids = end_of_turn_ethereal_exhaust_order(state)?;

    let first_dead_branch_id = (!ethereal_ids.is_empty())
        .then(|| state.reserve_card_instance_ids(ethereal_ids.len()))
        .transpose()?;
    let mut deferred_juggernaut_damage = Vec::new();
    let mut ethereal_follow_ups = Vec::new();
    let mut dead_branch_count = 0_u64;
    for card_id in ethereal_ids {
        if let Some(index) = state.piles.hand.iter().position(|card| card.id == card_id) {
            let card = state.piles.hand.remove(index);
            state.piles.exhaust_pile.push(card);
            let nominal_block = state.player.powers.feel_no_pain;
            if defer_block {
                crate::combat::transition::apply_on_exhaust_effects_for_end_turn_deferred_block(
                    state, card_id,
                )?;
            } else if let Some(amount) = apply_on_exhaust_effects_for_end_turn(state, card_id)? {
                deferred_juggernaut_damage.push(amount);
            }
            let generated_id = CardId::new(
                first_dead_branch_id.expect("ethereal cards reserve a Dead Branch ID range")
                    + dead_branch_count,
            );
            if let Some(card) = dead_branch_card_for_end_turn(state, generated_id)? {
                ethereal_follow_ups.push(EtherealEndTurnFollowUp::DeadBranch(card));
                dead_branch_count += 1;
            }
            // CardGroup.moveToExhaustPile invokes relics before powers.
            // Keep the existing modeled FNP-before-DE power ordering here;
            // universal mixed-power insertion ordering is a separate audit.
            if defer_block && nominal_block > 0 {
                ethereal_follow_ups.push(EtherealEndTurnFollowUp::GainBlock {
                    amount: nominal_block,
                });
            }
            let embrace = state.player.powers.dark_embrace.max(0) as usize;
            for _ in 0..embrace {
                ethereal_follow_ups.push(EtherealEndTurnFollowUp::DarkEmbraceDraw);
            }
        }
    }
    Ok(EndOfTurnHandResolution {
        auto_play_emptied_hand: false,
        ethereal_follow_ups,
        deferred_juggernaut_damage,
    })
}

fn discard_non_retain_hand(state: &mut CombatState) -> SimResult<()> {
    if state
        .player
        .authority
        .relics
        .contains(&crate::Relic::RunicPyramid)
    {
        apply_on_retained_card_effects(state)?;
        apply_sands_of_time_end_of_turn_cost(state)?;
        return Ok(());
    }
    let retain_hand = std::mem::take(&mut state.player.retain_hand_next_turn);

    let mut retained = Vec::new();
    let mut discarded = Vec::new();

    for card in state.piles.hand.drain(..) {
        if retain_hand
            || get_card_definition(card.content_id)
                .is_some_and(|definition| definition.keywords.retain)
        {
            retained.push(card);
        } else {
            discarded.push(card);
        }
    }

    state.piles.hand = retained;
    discarded.reverse();
    state.piles.discard_pile.extend(discarded);
    apply_on_retained_card_effects(state)?;
    apply_sands_of_time_end_of_turn_cost(state)?;
    Ok(())
}

fn apply_on_retained_card_effects(state: &mut CombatState) -> SimResult<()> {
    use crate::content::cards::WINDMILL_STRIKE_ANY_COLOR_ID;
    for card in &mut state.piles.hand {
        if card.content_id == crate::content::cards::PERSEVERANCE_ANY_COLOR_ID {
            let increment = if card.upgrades > 0 { 3 } else { 2 };
            card.perseverance_retain_block = card
                .perseverance_retain_block
                .checked_add(increment)
                .ok_or(SimError::InvalidState(
                    "Perseverance retain block overflows i32",
                ))?;
        }
        if card.content_id != WINDMILL_STRIKE_ANY_COLOR_ID {
            continue;
        }
        // WindmillStrike.onRetained: upgradeDamage(magicNumber).
        // magicNumber is 4, or 5 after upgradeMagicNumber(1).
        let bonus = if card.upgrades > 0 { 5 } else { 4 };
        card.windmill_retain_damage =
            card.windmill_retain_damage
                .checked_add(bonus)
                .ok_or(SimError::InvalidState(
                    "Windmill Strike retain damage overflows i32",
                ))?;
    }
    Ok(())
}

fn apply_sands_of_time_end_of_turn_cost(state: &mut CombatState) -> SimResult<()> {
    use crate::content::cards::{SANDS_OF_TIME_ID, SANDS_OF_TIME_PLUS_ID};
    for card in &mut state.piles.hand {
        if !matches!(card.content_id, SANDS_OF_TIME_ID | SANDS_OF_TIME_PLUS_ID) {
            continue;
        }
        if card.temp_cost_turn_only {
            crate::combat::cost::reduce_card_cost_for_combat(card, 1)?;
        } else {
            let current = card.temp_cost.map_or_else(
                || {
                    get_card_definition(card.content_id)
                        .map(|definition| i32::from(definition.cost))
                        .unwrap_or(4)
                },
                i32::from,
            );
            card.temp_cost = Some(current.saturating_sub(1).clamp(0, 255) as u8);
            card.combat_cost_under_turn_override = None;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        content::cards::{
            BLOOD_FOR_BLOOD_ID, DEFEND_R_ID, STRIKE_R_ID, WINDMILL_STRIKE_ANY_COLOR_ID, WOUND_ID,
        },
        ids::CardId,
        CardInstance,
    };

    #[test]
    fn end_turn_trigger_cards_discard_in_hand_order() {
        let mut state = CombatState::initial_fixture();
        state.piles.hand = vec![
            CardInstance::new(CardId::new(1), DEFEND_R_ID),
            CardInstance::new(CardId::new(2), REGRET_ID),
            CardInstance::new(CardId::new(3), BURN_ID),
            CardInstance::new(CardId::new(4), DOUBT_ID),
        ];
        state.piles.discard_pile.clear();

        resolve_end_of_turn_hand(&mut state).expect("end-turn hand resolves");

        assert_eq!(
            state
                .piles
                .hand
                .iter()
                .map(|card| card.content_id)
                .collect::<Vec<_>>(),
            vec![DEFEND_R_ID]
        );
        assert_eq!(
            state
                .piles
                .discard_pile
                .iter()
                .map(|card| card.content_id)
                .collect::<Vec<_>>(),
            vec![REGRET_ID, BURN_ID, DOUBT_ID]
        );
        assert_eq!(state.player.powers.weak, 1);
    }

    #[test]
    fn end_turn_doubt_leaves_hand_even_with_runic_pyramid() {
        // Doubt is card-queue auto-played at EOT; Pyramid only skips bulk discard.
        let mut state = CombatState::initial_fixture();
        state.player.authority.relics = vec![crate::Relic::RunicPyramid];
        state.piles.hand = vec![
            CardInstance::new(CardId::new(1), DEFEND_R_ID),
            CardInstance::new(CardId::new(2), DOUBT_ID),
        ];
        state.piles.discard_pile.clear();

        resolve_end_of_turn_hand(&mut state).expect("end-turn hand resolves");

        assert_eq!(state.player.powers.weak, 1);
        assert!(state
            .piles
            .hand
            .iter()
            .all(|card| card.content_id != DOUBT_ID));
        assert_eq!(
            state
                .piles
                .discard_pile
                .iter()
                .map(|card| card.content_id)
                .collect::<Vec<_>>(),
            vec![DOUBT_ID]
        );
        assert!(state
            .piles
            .hand
            .iter()
            .any(|card| card.content_id == DEFEND_R_ID));
    }

    #[test]
    fn end_turn_doubt_and_shame_preserve_hand_order_in_discard() {
        let mut state = CombatState::initial_fixture();
        state.piles.hand = vec![
            CardInstance::new(CardId::new(1), SHAME_ID),
            CardInstance::new(CardId::new(2), DOUBT_ID),
        ];
        state.piles.discard_pile.clear();

        resolve_end_of_turn_hand(&mut state).expect("end-turn hand resolves");

        assert_eq!(
            state
                .piles
                .discard_pile
                .iter()
                .map(|card| card.content_id)
                .collect::<Vec<_>>(),
            vec![SHAME_ID, DOUBT_ID]
        );
        assert_eq!(state.player.powers.weak, 1);
        assert_eq!(state.player.powers.frail, 1);
    }

    #[test]
    fn lethal_end_turn_card_stays_in_use_before_discard_cleanup() {
        let mut state = CombatState::initial_fixture();
        state.player.hp = 1;
        state.piles.hand = vec![
            CardInstance::new(CardId::new(1), DEFEND_R_ID),
            CardInstance::new(CardId::new(2), REGRET_ID),
        ];
        state.piles.discard_pile.clear();

        let next = crate::combat::end_player_turn(&state).expect("end turn resolves");

        assert_eq!(next.phase, crate::combat::CombatPhase::Lost);
        assert_eq!(next.card_in_use, Some(CardId::new(2)));
        assert_eq!(next.piles.hand.len(), 1);
        assert_eq!(next.piles.hand[0].content_id, DEFEND_R_ID);
        assert!(next.piles.discard_pile.is_empty());
    }

    #[test]
    fn end_turn_card_damage_triggers_rupture() {
        for content_id in [BURN_ID, DECAY_ID, REGRET_ID] {
            let mut state = CombatState::initial_fixture();
            state.player.powers.rupture = 2;
            state.piles.hand = vec![CardInstance::new(CardId::new(1), content_id)];
            state.piles.discard_pile.clear();

            resolve_end_of_turn_hand(&mut state).expect("end-turn damage card resolves");

            assert_eq!(state.player.powers.strength, 2, "{content_id:?}");
        }
    }

    #[test]
    fn end_turn_burn_cube_draw_counts_the_other_nine_hand_cards() {
        let mut state = CombatState::initial_fixture();
        state.player.authority.relics = vec![crate::Relic::RunicCube];
        state.player.powers.evolve = 2;
        state.piles.hand.clear();
        state.piles.draw_pile = vec![
            CardInstance::new(CardId::new(20), STRIKE_R_ID),
            CardInstance::new(CardId::new(21), WOUND_ID),
        ];
        state.piles.discard_pile.clear();
        let burn = CardInstance::new(CardId::new(1), BURN_ID);
        let mut pending_hand = vec![burn];
        pending_hand.extend((2..=10).map(|id| CardInstance::new(CardId::new(id), DEFEND_R_ID)));

        let hp_loss =
            crate::combat::hp_loss::lose_player_blockable_hp(&mut state, BURN_END_TURN_DAMAGE);
        let settled = apply_end_turn_card_hp_loss_hooks_with_live_hand(
            &mut state,
            hp_loss,
            burn,
            &mut pending_hand,
            &[],
            0,
        )
        .expect("Burn HP-loss queue settles");

        assert!(settled);
        assert_eq!(state.piles.hand.len(), 1);
        assert_eq!(state.piles.hand[0].content_id, WOUND_ID);
        assert_eq!(
            state.piles.draw_pile.len(),
            1,
            "Evolve draw sees a full live hand"
        );
        assert_eq!(state.piles.discard_pile, vec![burn]);
        assert!(state.pending_hp_loss_draw_follow_ups.is_empty());
    }

    #[test]
    fn windmill_retain_damage_overflow_is_rejected() {
        let mut state = CombatState::initial_fixture();
        state.piles.hand = vec![CardInstance::new(
            CardId::new(1),
            WINDMILL_STRIKE_ANY_COLOR_ID,
        )];
        state.piles.hand[0].windmill_retain_damage = i32::MAX;

        assert_eq!(
            apply_on_retained_card_effects(&mut state),
            Err(SimError::InvalidState(
                "Windmill Strike retain damage overflows i32"
            ))
        );
    }

    #[test]
    fn end_turn_regret_updates_blood_for_blood_still_in_hand() {
        let mut state = CombatState::initial_fixture();
        state.piles.hand = vec![
            CardInstance::new(CardId::new(1), BLOOD_FOR_BLOOD_ID),
            CardInstance::new(CardId::new(2), REGRET_ID),
        ];
        state.piles.discard_pile.clear();

        resolve_end_of_turn_hand(&mut state).expect("end-turn hand resolves");

        let blood_for_blood = state
            .piles
            .hand
            .iter()
            .find(|card| card.content_id == BLOOD_FOR_BLOOD_ID)
            .expect("Blood for Blood remains in hand until discard cleanup");
        assert_eq!(blood_for_blood.blood_for_blood_cost_reduction, 1);
        assert_eq!(state.player.damage_events_this_combat, 1);
    }

    #[test]
    fn discard_at_end_of_turn_shuffle_input_controls_ethereal_exhaust_order() {
        use crate::content::cards::{CARNAGE_ID, DAZED_ID, VOID_ID};

        let mut state = CombatState::initial_fixture();
        state.piles.hand = vec![
            CardInstance::new(CardId::new(1), VOID_ID),
            CardInstance::new(CardId::new(2), DAZED_ID),
            CardInstance::new(CardId::new(3), STRIKE_R_ID),
            CardInstance::new(CardId::new(4), CARNAGE_ID),
        ];
        state.piles.exhaust_pile.clear();
        // Shuffled order: [Carnage(3), Dazed(1), Strike(2), Void(0)].
        // LIFO addToTop execution: Void(0), Dazed(1), Carnage(3).
        state
            .pending_external_rng
            .push(ExternalRngInput::DiscardAtEndOfTurnShuffle {
                order: vec![3, 1, 2, 0],
            });

        resolve_end_of_turn_hand(&mut state).expect("end-turn hand resolves");

        assert!(state.pending_external_rng.is_empty());
        assert_eq!(
            state
                .piles
                .exhaust_pile
                .iter()
                .map(|card| card.id)
                .collect::<Vec<_>>(),
            vec![CardId::new(1), CardId::new(2), CardId::new(4)]
        );
    }

    #[test]
    fn discard_at_end_of_turn_shuffle_honors_entrench_and_ghostly_armor_exhaust_all() {
        use crate::content::cards::{CARNAGE_ID, DAZED_ID, VOID_ID};

        // Case 1: Ghostly Armor last in shuffled list runs ExhaustAllEtherealAction
        // first, exhausting remaining ethereals in reverse hand order.
        let mut state = CombatState::initial_fixture();
        state.piles.hand = vec![
            CardInstance::new(CardId::new(1), VOID_ID),
            CardInstance::new(CardId::new(2), GHOSTLY_ARMOR_ID),
            CardInstance::new(CardId::new(3), DAZED_ID),
        ];
        state.piles.exhaust_pile.clear();
        state
            .pending_external_rng
            .push(ExternalRngInput::DiscardAtEndOfTurnShuffle {
                order: vec![0, 2, 1],
            });
        resolve_end_of_turn_hand(&mut state).expect("ghostly armor exhaust-all resolves");
        assert_eq!(
            state
                .piles
                .exhaust_pile
                .iter()
                .map(|card| card.id)
                .collect::<Vec<_>>(),
            vec![CardId::new(3), CardId::new(2), CardId::new(1)]
        );

        // Case 2: Void appears after Entrench in shuffled list, so Void exhausts
        // first and then Entrench's ExhaustAllEtherealAction exhausts Carnage then Dazed.
        let mut state = CombatState::initial_fixture();
        state.piles.hand = vec![
            CardInstance::new(CardId::new(1), VOID_ID),
            CardInstance::new(CardId::new(2), ENTRENCH_ID),
            CardInstance::new(CardId::new(3), DAZED_ID),
            CardInstance::new(CardId::new(4), CARNAGE_ID),
        ];
        state.piles.exhaust_pile.clear();
        // Shuffled order: [Dazed(2), Carnage(3), Entrench(1), Void(0)].
        // LIFO: Void(0) first, then Entrench(1) -> reverse remaining hand [Carnage(3), Dazed(2)].
        state
            .pending_external_rng
            .push(ExternalRngInput::DiscardAtEndOfTurnShuffle {
                order: vec![2, 3, 1, 0],
            });
        resolve_end_of_turn_hand(&mut state).expect("entrench exhaust-all resolves");
        assert_eq!(
            state
                .piles
                .exhaust_pile
                .iter()
                .map(|card| card.id)
                .collect::<Vec<_>>(),
            vec![CardId::new(1), CardId::new(4), CardId::new(3)]
        );
    }

    #[test]
    fn discard_at_end_of_turn_shuffle_excludes_self_retaining_cards_from_indices() {
        use crate::content::cards::{DAZED_ID, PERSEVERANCE_ANY_COLOR_ID, VOID_ID};

        let mut state = CombatState::initial_fixture();
        state.piles.hand = vec![
            CardInstance::new(CardId::new(1), PERSEVERANCE_ANY_COLOR_ID),
            CardInstance::new(CardId::new(2), VOID_ID),
            CardInstance::new(CardId::new(3), DAZED_ID),
        ];
        state.piles.exhaust_pile.clear();
        // Perseverance is moved to limbo before Collections.shuffle(c), so `order`
        // indexes the 2 non-retained cards [Void(0), Dazed(1)].
        state
            .pending_external_rng
            .push(ExternalRngInput::DiscardAtEndOfTurnShuffle { order: vec![1, 0] });

        resolve_end_of_turn_hand(&mut state).expect("retained card excluded from shuffle indices");

        assert!(state.pending_external_rng.is_empty());
        assert_eq!(
            state
                .piles
                .exhaust_pile
                .iter()
                .map(|card| card.id)
                .collect::<Vec<_>>(),
            vec![CardId::new(2), CardId::new(3)]
        );
        assert_eq!(state.piles.hand.len(), 1);
        assert_eq!(state.piles.hand[0].id, CardId::new(1));
    }

    #[test]
    fn discard_at_end_of_turn_shuffle_distinguishes_equilibrium_from_runic_pyramid() {
        use crate::content::cards::{DAZED_ID, VOID_ID};

        // Equilibrium sets `retain = true` on every non-ethereal card before
        // DiscardAtEndOfTurnAction, so Entrench moves to limbo before
        // Collections.shuffle(c): `order` indexes only [Void(0), Dazed(1)] and
        // Entrench does not trigger ExhaustAllEtherealAction.
        let mut eq = CombatState::initial_fixture();
        eq.player.retain_hand_next_turn = true;
        eq.piles.hand = vec![
            CardInstance::new(CardId::new(1), VOID_ID),
            CardInstance::new(CardId::new(2), ENTRENCH_ID),
            CardInstance::new(CardId::new(3), DAZED_ID),
        ];
        eq.piles.exhaust_pile.clear();
        eq.pending_external_rng
            .push(ExternalRngInput::DiscardAtEndOfTurnShuffle { order: vec![1, 0] });
        resolve_end_of_turn_hand(&mut eq).expect("Equilibrium hand resolves");
        assert!(eq.pending_external_rng.is_empty());
        assert_eq!(
            eq.piles
                .exhaust_pile
                .iter()
                .map(|card| card.id)
                .collect::<Vec<_>>(),
            vec![CardId::new(1), CardId::new(3)]
        );
        assert_eq!(eq.piles.hand.len(), 1);
        assert_eq!(eq.piles.hand[0].id, CardId::new(2));

        // Runic Pyramid does not set `retain = true`, so Entrench stays in the
        // shuffled list and, when last in `order`, runs ExhaustAllEtherealAction
        // first (exhausting remaining ethereals in reverse hand order: Dazed then Void).
        let mut pyramid = CombatState::initial_fixture();
        pyramid.player.authority.relics = vec![crate::Relic::RunicPyramid];
        pyramid.piles.hand = vec![
            CardInstance::new(CardId::new(1), VOID_ID),
            CardInstance::new(CardId::new(2), ENTRENCH_ID),
            CardInstance::new(CardId::new(3), DAZED_ID),
        ];
        pyramid.piles.exhaust_pile.clear();
        pyramid
            .pending_external_rng
            .push(ExternalRngInput::DiscardAtEndOfTurnShuffle {
                order: vec![2, 0, 1],
            });
        resolve_end_of_turn_hand(&mut pyramid).expect("Runic Pyramid hand resolves");
        assert!(pyramid.pending_external_rng.is_empty());
        assert_eq!(
            pyramid
                .piles
                .exhaust_pile
                .iter()
                .map(|card| card.id)
                .collect::<Vec<_>>(),
            vec![CardId::new(3), CardId::new(1)]
        );
        assert_eq!(pyramid.piles.hand.len(), 1);
        assert_eq!(pyramid.piles.hand[0].id, CardId::new(2));
    }

    #[test]
    fn discard_at_end_of_turn_shuffle_rejects_invalid_inputs_atomically_and_leaves_single_ethereal_unconsumed(
    ) {
        use crate::content::cards::{DAZED_ID, VOID_ID};
        use crate::rng::MathUtilsRngState;

        for bad_input in [
            ExternalRngInput::DiscardAtEndOfTurnShuffle { order: vec![0] },
            ExternalRngInput::DiscardAtEndOfTurnShuffle { order: vec![0, 2] },
            ExternalRngInput::DiscardAtEndOfTurnShuffle { order: vec![0, 0] },
            ExternalRngInput::CardGroupGetRandomCardByType {
                state: MathUtilsRngState {
                    state0: 1,
                    state1: 2,
                },
                range_inclusive: 5,
            },
        ] {
            let mut state = CombatState::initial_fixture();
            state.piles.hand = vec![
                CardInstance::new(CardId::new(1), VOID_ID),
                CardInstance::new(CardId::new(2), DAZED_ID),
            ];
            state.pending_external_rng.push(bad_input);
            let before = state.clone();

            assert_eq!(
                resolve_end_of_turn_hand(&mut state),
                Err(SimError::ExternalRngMismatch(
                    "discard_at_end_of_turn_shuffle"
                ))
            );
            assert_eq!(state, before);
        }

        // Single ethereal card does not consume a spurious shuffle record.
        let mut single = CombatState::initial_fixture();
        single.piles.hand = vec![
            CardInstance::new(CardId::new(1), VOID_ID),
            CardInstance::new(CardId::new(2), STRIKE_R_ID),
        ];
        single
            .pending_external_rng
            .push(ExternalRngInput::DiscardAtEndOfTurnShuffle { order: vec![1, 0] });
        resolve_end_of_turn_hand(&mut single).expect("single ethereal resolves");
        assert_eq!(single.pending_external_rng.len(), 1);
    }

    #[test]
    fn run_end_turn_forwards_and_consumes_discard_at_end_of_turn_shuffle() {
        use crate::{
            action::CombatAction,
            content::cards::{DAZED_ID, VOID_ID},
            run::{apply_run_decision_action, RunDecisionAction, RunPhase, RunState},
        };

        let mut run = RunState::seeded_ironclad(7, 0);
        let mut combat = CombatState::cultist_fixture();
        combat.piles.hand = vec![
            CardInstance::new(CardId::new(1), VOID_ID),
            CardInstance::new(CardId::new(2), DAZED_ID),
        ];
        combat.piles.exhaust_pile.clear();
        let combat = run.init_combat(combat).expect("combat initializes");
        run.install_combat_owner(combat).expect("combat installs");
        run.phase = RunPhase::Combat;
        run.pending_external_rng
            .push(ExternalRngInput::DiscardAtEndOfTurnShuffle { order: vec![1, 0] });

        let next =
            apply_run_decision_action(&run, RunDecisionAction::Combat(CombatAction::EndTurn))
                .expect("run end turn consumes shuffle external RNG");

        assert!(next.pending_external_rng.is_empty());
        let exhaust_ids: Vec<CardId> = next
            .combat
            .as_ref()
            .expect("combat continues")
            .piles
            .exhaust_pile
            .iter()
            .map(|card| card.id)
            .collect();
        assert_eq!(exhaust_ids, vec![CardId::new(1), CardId::new(2)]);
    }
}
