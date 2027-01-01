use super::{
    finish_warcry_source, move_forethought_selected_card_to_draw_bottom, remove_card_from_pile,
};
use crate::{
    action::CardPile,
    combat::{
        draw::MAX_HAND_SIZE, CombatDecisionState, CombatState, DiscardSelectPurpose,
        DrawSelectPurpose, ExhaustSelectPurpose, HandSelectPurpose,
    },
    ids::CardId,
    SimError, SimResult,
};
use std::collections::VecDeque;

pub(super) fn await_hand_select(
    state: &mut CombatState,
    source_card_id: CardId,
    purpose: HandSelectPurpose,
) -> SimResult<Vec<crate::action::InternalAction>> {
    // Warcry queues PutOnDeckAction(amount=1, isRandom=false). Vanilla opens
    // HandCardSelectScreen only when hand.size() > amount. The played Warcry is
    // in limbo, so the decisive hand is the non-source cards the sim still holds
    // as a limbo stand-in. When size <= amount, every remaining non-source card
    // is moved via getRandomCard(cardRandomRng) without a player decision — so a
    // lone drawn card is auto-placed and END is legal immediately (no CHOOSE/
    // CONFIRM). Empty hand (failed draw) still only settles the source.
    if matches!(
        purpose,
        HandSelectPurpose::WarcryPutOnDraw | HandSelectPurpose::ThinkingAheadPutOnDraw
    ) {
        let selectable: Vec<usize> = state
            .piles
            .hand
            .iter()
            .enumerate()
            .filter(|(_, card)| card.id != source_card_id)
            .map(|(index, _)| index)
            .collect();
        // PutOnDeckAction amount is 1 for Warcry / Warcry+.
        const PUT_ON_DECK_AMOUNT: usize = 1;
        if selectable.len() <= PUT_ON_DECK_AMOUNT {
            if !selectable.is_empty() {
                // CardGroup.getRandomCard(cardRandomRng) always draws
                // random(size-1), including the singleton size==1 case.
                let mut remaining = selectable.len();
                while remaining > 0 {
                    let candidates: Vec<usize> = state
                        .piles
                        .hand
                        .iter()
                        .enumerate()
                        .filter(|(_, card)| card.id != source_card_id)
                        .map(|(index, _)| index)
                        .collect();
                    let pick = state
                        .rng
                        .card_random_rng
                        .random_int((candidates.len() - 1) as i32)
                        as usize;
                    let index = candidates[pick];
                    let put_back = state.piles.hand[index].id;
                    let card = remove_card_from_pile(state, put_back, CardPile::Hand)?;
                    state.piles.push_draw_top(card);
                    remaining -= 1;
                }
            }
            finish_warcry_source(state, source_card_id)?;
            return Ok(Vec::new());
        }
    }
    // Dual Wield with a single eligible attack/power: CM does not surface a
    // HAND_SELECT frame for force-played Dual Wield (source already out of hand).
    // Hand-played Dual Wield still opens the select even with one eligible card.
    let mut dual_wield_restore_on_confirm = Vec::new();
    if purpose == HandSelectPurpose::ArmamentsUpgrade {
        // ArmamentsAction removes cards that could not be upgraded when the
        // selection opens, then returns them after the selected card. Preserve
        // that frozen screen membership across intervening potion actions.
        let mut selectable = Vec::with_capacity(state.piles.hand.len());
        for card in state.piles.hand.drain(..) {
            if card.id == source_card_id || super::card_instance_is_upgradeable(&card) {
                selectable.push(card);
            } else {
                dual_wield_restore_on_confirm.push(card);
            }
        }
        state.piles.hand = selectable;
    }
    // This field also preserves the generic PlayTop force-exhaust marker while
    // any source-delaying hand selection is open.
    let mut dual_wield_force_exhaust = state.play_top_force_exhaust_active;
    if purpose == HandSelectPurpose::DualWieldCopy {
        // Hand-played Dual Wield is already out of hand by the time the select
        // opens (`PlayCard` ran first). Only PlayTop/Havoc sets the force flag.
        dual_wield_force_exhaust = state.play_top_force_exhaust_active;
        // Park the source in limbo while the select is open so combat hand
        // projection matches CommunicationMod (source already in cardInUse).
        if let Some(index) = state
            .piles
            .hand
            .iter()
            .position(|card| card.id == source_card_id)
        {
            let source = state.piles.hand.remove(index);
            state.piles.limbo.push(source);
        }
        // CommunicationMod Dual Wield hand only exposes Attack/Power candidates.
        // Force-play multi-select: skills re-enter hand on CONFIRM (9074cf38
        // Defend_R uuids), while statuses/curses leave every combat pile for the
        // rest of the fight (FIDL00242 Shame).
        let eligible_count = state
            .piles
            .hand
            .iter()
            .filter(|card| super::dual_wield_select_allows_card(card))
            .count();
        // Multi-select Dual Wield (force or hand-play after source is parked in
        // limbo) drops non-Attack/Power cards from the serialized hand. Skills
        // restore on CONFIRM (9074cf38 Defend_R); statuses stay gone (FIDL00242
        // Shame). Note: PlayTop stages Dual Wield into hand before await, so
        // source_started_in_hand is not a reliable force-play signal here.
        if eligible_count > 1 {
            let mut eligible = Vec::new();
            for card in state.piles.hand.drain(..) {
                if super::dual_wield_select_allows_card(&card) {
                    eligible.push(card);
                } else if super::dual_wield_non_eligible_restores_on_confirm(&card)
                    || card.combat_only
                {
                    // Generated combat-only statuses (for example Wild
                    // Strike's Wound) are transient hand cards, not the
                    // deck-owned Status/Curses that Dual Wield intentionally
                    // drops. Restore them with skills when CONFIRM rebuilds
                    // the filtered hand.
                    dual_wield_restore_on_confirm.push(card);
                }
                // else: deck-owned status/curse dropped from combat piles for this fight
            }
            state.piles.hand = eligible;
        }
        let eligible: Vec<usize> = state
            .piles
            .hand
            .iter()
            .enumerate()
            .filter(|(_, card)| super::dual_wield_select_allows_card(card))
            .map(|(index, _)| index)
            .collect();
        if eligible.is_empty() {
            state.piles.hand.extend(dual_wield_restore_on_confirm);
            if let Some(limbo_index) = state
                .piles
                .limbo
                .iter()
                .position(|card| card.id == source_card_id)
            {
                let mut source = state.piles.limbo.remove(limbo_index);
                if dual_wield_force_exhaust {
                    source.free_to_play_once = false;
                    state.piles.push_exhaust(source);
                    if state.card_in_use == Some(source_card_id) {
                        state.card_in_use = None;
                    }
                    let _ = super::apply_purity_card_exhausted(state, source_card_id)?;
                } else {
                    state.piles.hand.push(source);
                    let _ = super::move_delayed_played_source_with_exhaust_policy(
                        state,
                        source_card_id,
                        true,
                        false,
                    )?;
                }
            }
            state.play_top_force_exhaust_active = false;
            if state.piles.hand.is_empty() {
                super::apply_unceasing_top_after_hand_emptied(state)?;
            }
            return Ok(Vec::new());
        }
        if eligible.len() == 1 {
            // DualWieldAction auto-applies when only one Attack/Power remains.
            // CommunicationMod therefore never publishes a HAND_SELECT frame.
            let _ = super::confirm_dual_wield_select(
                state,
                source_card_id,
                eligible[0],
                dual_wield_restore_on_confirm,
                dual_wield_force_exhaust,
                true,
            )?;
            return Ok(Vec::new());
        }
    }
    if matches!(
        purpose,
        HandSelectPurpose::WarcryPutOnDraw
            | HandSelectPurpose::ThinkingAheadPutOnDraw
            | HandSelectPurpose::ForethoughtPutOnDraw
            | HandSelectPurpose::ForethoughtPutAnyOnDraw
            | HandSelectPurpose::PreparedDiscard
            | HandSelectPurpose::SetupPutOnDraw,
    ) {
        // UseCardAction has already moved the source to limbo / cardInUse.
        // The internal stand-in must leave hand while the screen is open so
        // queued Runic Cube/Evolve draws see the target hand capacity.
        if let Some(index) = state
            .piles
            .hand
            .iter()
            .position(|card| card.id == source_card_id)
        {
            let source = state.piles.hand.remove(index);
            state.piles.limbo.push(source);
        }
    }
    if purpose == HandSelectPurpose::SetupPutOnDraw {
        // SetupAction.update(): empty hand finishes immediately; singleton hand
        // auto-places getTopCard on top of draw pile without opening a screen.
        if state.piles.hand.is_empty() {
            let force_exhaust = state.play_top_force_exhaust_active;
            state.play_top_force_exhaust_active = false;
            return Ok(vec![
                crate::action::InternalAction::SettleStagedSourceCard {
                    card_id: source_card_id,
                    force_exhaust,
                },
            ]);
        }
        if state.piles.hand.len() == 1 {
            let target_id = state.piles.hand[0].id;
            super::move_setup_selected_card_to_draw_top(state, target_id)?;
            let force_exhaust = state.play_top_force_exhaust_active;
            state.play_top_force_exhaust_active = false;
            return Ok(vec![
                crate::action::InternalAction::SettleStagedSourceCard {
                    card_id: source_card_id,
                    force_exhaust,
                },
            ]);
        }
    }
    if purpose == HandSelectPurpose::PreparedDiscard {
        let required = state
            .piles
            .limbo
            .iter()
            .find(|card| card.id == source_card_id)
            .map(|card| if card.upgrades > 0 { 2 } else { 1 })
            .ok_or(SimError::IllegalAction("Prepared source card is missing"))?;
        if state.piles.hand.len() <= required {
            // DiscardAction auto-path uses CardGroup.getTopCard repeatedly.
            let selected = (0..state.piles.hand.len()).rev().collect();
            super::confirm_prepared_discard(
                state,
                source_card_id,
                selected,
                dual_wield_force_exhaust,
            )?;
            state.play_top_force_exhaust_active = false;
            return Ok(Vec::new());
        }
    }
    state.decision = Some(CombatDecisionState::HandSelect {
        state: crate::combat::HandSelectState {
            purpose,
            source_card_id,
            selected_hand_index: None,
            selected_hand_indices: Vec::new(),
            dual_wield_restore_on_confirm,
            dual_wield_force_exhaust,
            copy_owned: false,
        },
        pending_actions: VecDeque::new(),
    });
    Ok(Vec::new())
}

pub(super) fn await_draw_select(
    state: &mut CombatState,
    source_card_id: CardId,
    purpose: DrawSelectPurpose,
) -> SimResult<Vec<crate::action::InternalAction>> {
    // Capture and consume any force-exhaust (Havoc / Distilled Chaos) flag so
    // forced Secret Weapon+ / Scry cards exhaust on confirm (FIDL01489).
    let source_card_force_exhaust = state.play_top_force_exhaust_active;
    state.play_top_force_exhaust_active = false;
    // STS removes Secret Technique/Weapon from hand (cardInUse) before the
    // filtered grid opens. Keeping the source in hand makes a full 10-card hand
    // overflow the retrieved skill into discard (FIDL00413).
    if let Some(source_index) = state
        .piles
        .hand
        .iter()
        .position(|card| card.id == source_card_id)
    {
        let source = state.piles.hand.remove(source_index);
        state.piles.limbo.push(source);
    }
    let mut selectable_card_ids = Vec::new();
    if purpose == DrawSelectPurpose::Scry {
        if state.piles.draw_pile.is_empty() {
            // ScryAction.update triggers onScry() (Nirvana) before returning
            // early on an empty draw pile, skips GridSelectScreen and
            // discardPile.triggerOnScry(), and lets the source card finish
            // resolving its remaining queued actions before settling.
            if state.monsters.iter().any(|monster| monster.alive) && state.player.powers.nirvana > 0
            {
                super::apply_player_direct_block_gain(state, state.player.powers.nirvana)?;
            }
            return Ok(vec![
                crate::action::InternalAction::SettleStagedSourceCard {
                    card_id: source_card_id,
                    force_exhaust: source_card_force_exhaust,
                },
            ]);
        }
        let scry_count = state
            .piles
            .limbo
            .iter()
            .find(|card| card.id == source_card_id)
            .map(|card| {
                if card.content_id == crate::content::cards::THIRD_EYE_ANY_COLOR_ID {
                    if card.upgrades > 0 {
                        5
                    } else {
                        3
                    }
                } else if card.content_id == crate::content::cards::JUST_LUCKY_ANY_COLOR_ID {
                    if card.upgrades > 0 {
                        2
                    } else {
                        1
                    }
                } else {
                    1
                }
            })
            .unwrap_or(1);
        selectable_card_ids.extend(
            state
                .piles
                .draw_pile
                .iter()
                .rev()
                .take(scry_count)
                .map(|card| card.id),
        );
        state
            .piles
            .draw_pile_knowledge
            .reveal_prefix(&selectable_card_ids);
    }
    for card in &state.piles.draw_pile {
        if purpose == DrawSelectPurpose::Scry {
            continue;
        }
        let selectable = match purpose {
            DrawSelectPurpose::SecretTechniqueSkillToHand => {
                crate::content::cards::get_card_definition(card.content_id)
                    .is_some_and(|definition| definition.card_type == crate::card::CardType::Skill)
            }
            DrawSelectPurpose::SecretWeaponAttackToHand => {
                crate::content::cards::get_card_definition(card.content_id)
                    .is_some_and(|definition| definition.card_type == crate::card::CardType::Attack)
            }
            DrawSelectPurpose::Scry => false,
        };
        if !selectable {
            continue;
        }
        if selectable_card_ids.is_empty() {
            selectable_card_ids.push(card.id);
        } else {
            // CardGroup::addToRandomSpot chooses an inclusive insertion slot
            // from the already-built temporary group.
            let index = state
                .rng
                .card_random_rng
                .random_int((selectable_card_ids.len() - 1) as i32)
                as usize;
            selectable_card_ids.insert(index, card.id);
        }
    }
    state.decision = Some(CombatDecisionState::DrawSelect {
        state: crate::combat::DrawSelectState {
            purpose,
            source_card_id,
            selectable_card_ids,
            selected_draw_index: None,
            selected_draw_indices: Vec::new(),
            pending_actions: Default::default(),
            source_card_force_exhaust,
        },
    });
    Ok(Vec::new())
}

pub(super) fn await_discard_select(
    state: &mut CombatState,
    source_card_id: CardId,
    purpose: DiscardSelectPurpose,
) -> SimResult<Vec<crate::action::InternalAction>> {
    if purpose == DiscardSelectPurpose::HologramReturnToHand {
        let source_card = state
            .piles
            .hand
            .iter()
            .position(|card| card.id == source_card_id)
            .map(|index| state.piles.hand.remove(index))
            .ok_or(SimError::IllegalAction(
                "Hologram source card is not in hand",
            ))?;
        let force_exhaust = state.play_top_force_exhaust_active;
        if state.piles.discard_pile.is_empty() {
            super::settle_hologram_source_after_discard_select(state, source_card, force_exhaust)?;
            state.play_top_force_exhaust_active = false;
            return Ok(Vec::new());
        }
        if state.piles.discard_pile.len() == 1 {
            if state.piles.hand.len() < crate::combat::draw::MAX_HAND_SIZE {
                let selected = state.piles.discard_pile.remove(0);
                state.piles.hand.push(selected);
            }
            super::settle_hologram_source_after_discard_select(state, source_card, force_exhaust)?;
            state.play_top_force_exhaust_active = false;
            return Ok(Vec::new());
        }
        state.decision = Some(CombatDecisionState::DiscardSelect {
            state: crate::combat::DiscardSelectState {
                purpose,
                source_card_id: Some(source_card_id),
                source_card: Some(source_card),
                source_card_force_exhaust: force_exhaust,
                selected_discard_indices: Vec::new(),
                max_choices: 1,
                selected_discard_index: None,
                pending_actions: VecDeque::new(),
            },
        });
        state.play_top_force_exhaust_active = false;
        return Ok(Vec::new());
    }
    if purpose == DiscardSelectPurpose::HeadbuttPutOnDraw {
        let source_card = if let Some(index) = state
            .piles
            .hand
            .iter()
            .position(|card| card.id == source_card_id)
        {
            Some(state.piles.hand.remove(index))
        } else if let Some(index) = state
            .piles
            .discard_pile
            .iter()
            .position(|card| card.id == source_card_id)
        {
            Some(state.piles.discard_pile.remove(index))
        } else if state
            .piles
            .exhaust_pile
            .iter()
            .any(|card| card.id == source_card_id)
        {
            // A Headbutt played by Havoc is already in exhaust when its
            // discard selection opens. Its identity is retained separately
            // below so confirmation can preserve the forced-play settlement.
            None
        } else {
            return Err(SimError::IllegalAction(
                "Headbutt source card is not in a playable destination",
            ));
        };

        let force_exhaust = state.play_top_force_exhaust_active;
        if state.piles.discard_pile.is_empty() {
            super::settle_headbutt_source_after_discard_select(state, source_card, force_exhaust)?;
            state.play_top_force_exhaust_active = false;
            return Ok(Vec::new());
        }
        // Headbutt's singleton auto-placement is part of the card queue even
        // when the damage just killed the final monster. Only a multi-card
        // discard suppresses the player-facing select on a lethal action.
        if state.piles.discard_pile.len() == 1 {
            let selected = state.piles.discard_pile.remove(0);
            state.piles.push_draw_top(selected);
            super::settle_headbutt_source_after_discard_select(state, source_card, force_exhaust)?;
            state.play_top_force_exhaust_active = false;
            return Ok(Vec::new());
        }
        if state.monsters.iter().all(|monster| {
            !(monster.alive
                || crate::content::monsters::awakened_one_is_half_dead(monster)
                || monster.content_id == crate::content::monsters::DARKLING_ID && monster.escaped)
        }) {
            super::settle_headbutt_source_after_discard_select(state, source_card, force_exhaust)?;
            state.play_top_force_exhaust_active = false;
            return Ok(Vec::new());
        }
        state.decision = Some(CombatDecisionState::DiscardSelect {
            state: crate::combat::DiscardSelectState {
                purpose,
                source_card_id: Some(source_card_id),
                source_card,
                source_card_force_exhaust: force_exhaust,
                selected_discard_indices: Vec::new(),
                max_choices: 1,
                selected_discard_index: None,
                pending_actions: VecDeque::new(),
            },
        });
        state.play_top_force_exhaust_active = false;
        return Ok(Vec::new());
    }
    state.decision = Some(CombatDecisionState::DiscardSelect {
        state: crate::combat::DiscardSelectState {
            purpose,
            source_card_id: Some(source_card_id),
            source_card: None,
            source_card_force_exhaust: false,
            selected_discard_indices: Vec::new(),
            max_choices: 1,
            selected_discard_index: None,
            pending_actions: VecDeque::new(),
        },
    });
    Ok(Vec::new())
}

pub(super) fn await_copied_hand_select(
    state: &mut CombatState,
    purpose: HandSelectPurpose,
) -> SimResult<Vec<crate::action::InternalAction>> {
    if matches!(
        purpose,
        HandSelectPurpose::WarcryPutOnDraw | HandSelectPurpose::ThinkingAheadPutOnDraw
    ) {
        // PutOnDeckAction amount is 1. The original is in cardInUse/exhaust by
        // the time a DuplicationPower copy runs; every remaining hand card is
        // eligible. size<=amount auto-places via getRandomCard(cardRandomRng).
        const PUT_ON_DECK_AMOUNT: usize = 1;
        if state.piles.hand.len() <= PUT_ON_DECK_AMOUNT {
            if !state.piles.hand.is_empty() {
                let mut remaining = state.piles.hand.len();
                while remaining > 0 {
                    let pick = state
                        .rng
                        .card_random_rng
                        .random_int((state.piles.hand.len() - 1) as i32)
                        as usize;
                    let put_back = state.piles.hand[pick].id;
                    let card = remove_card_from_pile(state, put_back, CardPile::Hand)?;
                    state.piles.push_draw_top(card);
                    remaining -= 1;
                }
            }
            return Ok(Vec::new());
        }
    }
    // ForethoughtAction.update: empty hand is a no-op; unupgraded singleton
    // auto-places getTopCard without a screen. Upgraded (chooseAny) still
    // opens even with one card. The copy is purgeOnUse, so this must not
    // settle the original source.
    if matches!(
        purpose,
        HandSelectPurpose::ForethoughtPutOnDraw | HandSelectPurpose::ForethoughtPutAnyOnDraw
    ) {
        if state.piles.hand.is_empty() {
            return Ok(Vec::new());
        }
        if purpose == HandSelectPurpose::ForethoughtPutOnDraw && state.piles.hand.len() == 1 {
            let card_id = state.piles.hand[0].id;
            move_forethought_selected_card_to_draw_bottom(state, card_id)?;
            return Ok(Vec::new());
        }
    }
    if purpose == HandSelectPurpose::SetupPutOnDraw {
        if state.piles.hand.is_empty() {
            return Ok(Vec::new());
        }
        if state.piles.hand.len() == 1 {
            let card_id = state.piles.hand[0].id;
            super::move_setup_selected_card_to_draw_top(state, card_id)?;
            return Ok(Vec::new());
        }
    }
    state.decision = Some(CombatDecisionState::HandSelect {
        state: crate::combat::HandSelectState {
            purpose,
            // No live source occupies hand. A dummy ID keeps the existing
            // exclusion check from matching a real card.
            source_card_id: CardId::new(0),
            selected_hand_index: None,
            selected_hand_indices: Vec::new(),
            dual_wield_restore_on_confirm: Vec::new(),
            dual_wield_force_exhaust: false,
            copy_owned: true,
        },
        pending_actions: VecDeque::new(),
    });
    Ok(Vec::new())
}

pub(super) fn await_copied_discard_select(
    state: &mut CombatState,
    purpose: DiscardSelectPurpose,
) -> SimResult<Vec<crate::action::InternalAction>> {
    if purpose != DiscardSelectPurpose::HeadbuttPutOnDraw {
        return Err(SimError::IllegalAction(
            "copied discard select purpose is unsupported",
        ));
    }
    if state.piles.discard_pile.is_empty()
        || state.monsters.iter().all(|monster| {
            !(monster.alive
                || crate::content::monsters::awakened_one_is_half_dead(monster)
                || monster.content_id == crate::content::monsters::DARKLING_ID && monster.escaped)
        })
    {
        return Ok(Vec::new());
    }
    if state.piles.discard_pile.len() == 1 {
        let card = state.piles.discard_pile.remove(0);
        state.piles.push_draw_top(card);
        return Ok(Vec::new());
    }
    state.decision = Some(CombatDecisionState::DiscardSelect {
        state: crate::combat::DiscardSelectState {
            purpose,
            source_card_id: None,
            source_card: None,
            source_card_force_exhaust: false,
            selected_discard_indices: Vec::new(),
            max_choices: 1,
            selected_discard_index: None,
            pending_actions: VecDeque::new(),
        },
    });
    Ok(Vec::new())
}

pub(super) fn await_exhaust_select(
    state: &mut CombatState,
    source_card_id: CardId,
    purpose: ExhaustSelectPurpose,
) -> SimResult<Vec<crate::action::InternalAction>> {
    let source_card = if matches!(
        purpose,
        ExhaustSelectPurpose::BurningPactDraw2
            | ExhaustSelectPurpose::BurningPactDraw3
            | ExhaustSelectPurpose::ExhumeReturnToHand
            | ExhaustSelectPurpose::TrueGritExhaustOne
            | ExhaustSelectPurpose::RecycleExhaustOne,
    ) {
        if state
            .piles
            .hand
            .iter()
            .any(|card| card.id == source_card_id)
        {
            Some(remove_card_from_pile(
                state,
                source_card_id,
                CardPile::Hand,
            )?)
        } else if state
            .piles
            .discard_pile
            .iter()
            .chain(state.piles.exhaust_pile.iter())
            .any(|card| card.id == source_card_id)
        {
            None
        } else {
            return Err(SimError::UnknownCard(source_card_id));
        }
    } else if purpose == ExhaustSelectPurpose::PurityExhaustUpTo3 {
        state
            .piles
            .hand
            .iter()
            .position(|card| card.id == source_card_id)
            .map(|index| state.piles.hand.remove(index))
    } else {
        None
    };
    let exhaust_select = crate::combat::ExhaustSelectState {
        purpose,
        source_card_id: Some(source_card_id),
        source_card,
        source_card_force_exhaust: state.play_top_force_exhaust_active,
        selected_hand_indices: Vec::new(),
        interrupted_by_cultist_potion: false,
        pending_actions: VecDeque::new(),
    };
    // ExhumeAction checks the live hand size when the queued action runs, not
    // when Exhume.use() is queued. Start-of-turn draws (Offering plus Dark
    // Embrace behind Mayhem, for example) can fill the hand in between. A full
    // hand makes ExhumeAction finish without opening GRID; UseCardAction still
    // settles the source after older onUseCard follow-ups (Hex, Ink Bottle).
    if purpose == ExhaustSelectPurpose::ExhumeReturnToHand
        && state.piles.hand.len() >= MAX_HAND_SIZE
    {
        return Ok(stage_source_card_settlement(
            state,
            exhaust_select.source_card,
            exhaust_select.source_card_force_exhaust,
        ));
    }
    if purpose == ExhaustSelectPurpose::ExhumeReturnToHand {
        // ExhumeAction's singleton branch uses the physical pile size before
        // filtering Exhumes. Larger piles open a grid even if only one card
        // remains eligible after Exhumes are temporarily removed.
        let eligible = state.piles.exhaust_pile.iter().find(|card| {
            card.content_id != crate::content::cards::EXHUME_ID
                && card.content_id != crate::content::cards::EXHUME_PLUS_ID
        });
        if eligible.is_none() || state.piles.exhaust_pile.len() == 1 {
            if let Some(card) = eligible {
                super::pile_actions::return_exhaust_card_to_hand(state, card.id)?;
            }
            return Ok(stage_source_card_settlement(
                state,
                exhaust_select.source_card,
                exhaust_select.source_card_force_exhaust,
            ));
        }
    }
    if matches!(
        purpose,
        ExhaustSelectPurpose::RecycleExhaustOne | ExhaustSelectPurpose::TrueGritExhaustOne
    ) {
        // RecycleAction.update and ExhaustAction.update never open a screen for
        // zero/one live hand cards. Check after removing the source into limbo,
        // and settle the source at its UseCardAction slot behind older
        // onUseCard follow-ups (Hex, Ink Bottle).
        if state.piles.hand.is_empty() {
            return Ok(stage_source_card_settlement(
                state,
                exhaust_select.source_card,
                exhaust_select.source_card_force_exhaust,
            ));
        }
        if state.piles.hand.len() == 1 {
            let target_card = state.piles.hand.remove(0);
            if purpose == ExhaustSelectPurpose::RecycleExhaustOne {
                // RecycleAction.update addToTop's GainEnergyAction ahead of
                // older onUseCard/UseCardAction queue items.
                let energy_gain = super::recycle_energy_gain(state, &target_card)?;
                state.player.energy = state
                    .player
                    .energy
                    .checked_add(energy_gain)
                    .ok_or(SimError::InvalidState("Recycle energy gain overflows i32"))?;
            }
            state.piles.push_exhaust(target_card);
            // Park the played source in limbo before onExhaust hooks allocate
            // card IDs, then queue source UseCardAction settlement ahead of
            // the exhausted card's addToBot callbacks.
            let mut follow_ups = stage_source_card_settlement(
                state,
                exhaust_select.source_card,
                exhaust_select.source_card_force_exhaust,
            );
            super::apply_on_exhaust_effects_except_bot_queued_powers(state, target_card.id)?;
            follow_ups.extend(super::feel_no_pain_block_follow_up(state));
            follow_ups.extend(super::dead_branch_follow_up(state));
            follow_ups.extend(super::queued_dark_embrace_then_necronomicurse_follow_ups(
                state,
                target_card.id,
            ));
            if exhaust_select.source_card.is_none()
                && state.piles.hand.is_empty()
                && state
                    .player
                    .authority
                    .relics
                    .contains(&crate::relic::Relic::UnceasingTop)
            {
                follow_ups.push(crate::action::InternalAction::UnceasingTopDraw);
            }
            return Ok(follow_ups);
        }
    }
    state.decision = Some(CombatDecisionState::ExhaustSelect {
        state: exhaust_select,
    });
    Ok(Vec::new())
}

fn stage_source_card_settlement(
    state: &mut CombatState,
    source_card: Option<crate::card::CardInstance>,
    force_exhaust: bool,
) -> Vec<crate::action::InternalAction> {
    let Some(source) = source_card else {
        return Vec::new();
    };
    let card_id = source.id;
    state.piles.limbo.push(source);
    vec![crate::action::InternalAction::SettleStagedSourceCard {
        card_id,
        force_exhaust,
    }]
}

pub(super) fn open_potion_card_reward(
    state: &mut CombatState,
    reward_kind: crate::combat::PotionCardRewardKind,
) -> SimResult<Vec<crate::action::InternalAction>> {
    use crate::card::{CardInstance, CardType};
    use crate::combat::PotionCardRewardKind;
    use crate::content::shop_pool::{colorless_discovery_card_choices, discovery_card_choices};

    // The queue's clearPostCombatActions boundary cancels already-pending
    // offers. Do not add a perpetual dead-room veto here: DiscoveryAction
    // itself can still run if enqueued after that point-in-time clear.
    if state.decision.is_some() {
        return Err(SimError::InvalidState(
            "potion reward started before prior decision closed",
        ));
    }
    let next_card_id = state.reserve_card_instance_ids(3)?;
    let rng = &mut state.rng.card_random_rng;
    let content_ids = match reward_kind {
        PotionCardRewardKind::Attack => discovery_card_choices(rng, CardType::Attack, 3),
        PotionCardRewardKind::Skill => discovery_card_choices(rng, CardType::Skill, 3),
        PotionCardRewardKind::Power => discovery_card_choices(rng, CardType::Power, 3),
        PotionCardRewardKind::Colorless => colorless_discovery_card_choices(rng, 3),
    };
    let choices = content_ids
        .into_iter()
        .enumerate()
        .map(|(index, content_id)| {
            CardInstance::new(CardId::new(next_card_id + index as u64), content_id)
        })
        .collect();
    state.decision = Some(CombatDecisionState::PotionCardReward {
        choices,
        reward_kind,
        pending_actions: VecDeque::new(),
    });
    Ok(Vec::new())
}

pub(super) fn open_foreign_influence_card_reward(
    state: &mut CombatState,
    source_card_id: CardId,
    upgraded: bool,
) -> SimResult<Vec<crate::action::InternalAction>> {
    if state.decision.is_some() {
        return Err(SimError::InvalidState(
            "Foreign Influence opened over another decision",
        ));
    }
    let card_rng = state.run_card_rng.as_mut().ok_or(SimError::InvalidState(
        "Foreign Influence requires owned run cardRng",
    ))?;
    // Labels are nonsemantic and not serialized with StsRng.
    *card_rng = card_rng
        .clone()
        .for_stream(crate::rng::RngTraceStream::CardReward);
    state.rng.card_random_rng = state
        .rng
        .card_random_rng
        .clone()
        .for_stream(crate::rng::RngTraceStream::CardRandom);
    let choices =
        crate::content::foreign_influence::choices(&mut state.rng.card_random_rng, card_rng);
    let first = state.reserve_card_instance_ids(3)?;
    let source_card = state
        .piles
        .hand
        .iter()
        .position(|c| c.id == source_card_id)
        .map(|i| state.piles.hand.remove(i));
    state.decision = Some(CombatDecisionState::ForeignInfluenceCardReward {
        choices: choices
            .into_iter()
            .enumerate()
            .map(|(i, c)| crate::card::CardInstance::new(CardId::new(first + i as u64), c))
            .collect(),
        source_card,
        upgraded,
        pending_actions: VecDeque::from([crate::InternalAction::SettleForeignInfluenceSource]),
    });
    Ok(Vec::new())
}

pub(super) fn open_discovery_card_reward(
    state: &mut CombatState,
    source_card_id: CardId,
) -> SimResult<Vec<crate::action::InternalAction>> {
    if !matches!(
        state.decision,
        Some(CombatDecisionState::DiscoveryCardReward { .. })
    ) {
        crate::combat::card_effects::open_discovery_card_reward_for_play(state, source_card_id)?;
    }
    let source_card = state
        .piles
        .hand
        .iter()
        .position(|card| card.id == source_card_id)
        .map(|index| state.piles.hand.remove(index));
    let Some(CombatDecisionState::DiscoveryCardReward {
        source_card: decision_source,
        ..
    }) = state.decision.as_mut()
    else {
        return Err(SimError::InvalidState(
            "Discovery source opened without its card reward",
        ));
    };
    *decision_source = source_card;
    if let Some(CombatDecisionState::DiscoveryCardReward {
        source_card_force_exhaust,
        source_card_play_top,
        ..
    }) = state.decision.as_mut()
    {
        *source_card_force_exhaust = state.play_top_force_exhaust_active;
        *source_card_play_top = *source_card_play_top || state.play_top_resolving_depth > 0;
    }
    Ok(Vec::new())
}
