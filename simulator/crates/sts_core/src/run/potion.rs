use crate::{
    card::{CardInstance, CardType, TargetRequirement},
    combat::transition::{
        choose_discard_select, choose_draw_select, choose_exhaust_select, choose_hand_select,
        close_discovery_source_card_with_force_exhaust, confirm_discard_select,
        confirm_draw_select, confirm_exhaust_select_with_dead_branch_count, confirm_hand_select,
        confirm_hand_select_without_retrieval, discard_select_ui_to_discard_index,
        draw_select_ui_to_draw_index, flush_pending_player_spikes_damage_if_ready,
        hand_select_ui_to_hand_index,
    },
    combat::{
        apply_burning_blood, CombatDecisionState, CombatPhase, CombatState, DiscardSelectPurpose,
        ExhaustSelectPurpose, HandSelectPurpose, PotionCardRewardKind,
    },
    content::shop_pool::{
        burn_all_discovery_card_choice_generations,
        burn_colorless_discovery_card_choice_generations, burn_discovery_card_choice_generations,
    },
    ids::{CardId, MonsterId},
    map::RoomKind,
    potion::{
        Potion, ANCIENT_POTION_ARTIFACT, BLOCK_POTION_BLOCK, BLOOD_POTION_HEAL_PERCENT,
        CULTIST_POTION_RITUAL, DEXTERITY_POTION_DEXTERITY, ENERGY_POTION_ENERGY,
        ESSENCE_OF_STEEL_PLATED_ARMOR, EXPLOSIVE_POTION_DAMAGE, FEAR_POTION_VULNERABLE,
        FIRE_POTION_DAMAGE, FLEX_POTION_TEMP_STRENGTH, FRUIT_JUICE_MAX_HP,
        HEART_OF_IRON_METALLICIZE, LIQUID_BRONZE_THORNS, REGEN_POTION_REGEN, SNECKO_OIL_DRAW,
        SPEED_POTION_TEMP_DEXTERITY, STRENGTH_POTION_STRENGTH, SWIFT_POTION_DRAW, WEAK_POTION_WEAK,
    },
    relic::Relic,
    run::reward::{
        apply_dead_branch_for_exhaust_count, enter_final_boss_victory, target_elite_combat_gold,
        target_normal_combat_gold, target_potion_reward_offer, target_random_combat_potion,
        target_random_potion,
    },
    run::state::RunRngStream,
    RunAction, RunPhase, RunState, SimError, SimResult,
};

// DiscoveryAction generates a fresh three-card offer at the start of every
// update, even after a card was selected. ACTION_DUR_FAST is 0.25 seconds and
// collection.2 gives gameplay actions a fixed 1/60-second delta, so the opening
// update is followed by fifteen more generations before tickDuration completes.
const DISCOVERY_POST_SELECT_GENERATIONS: usize = 15;

pub fn validate_potion_action(run: &RunState, action: RunAction) -> SimResult<()> {
    if run.phase == RunPhase::Combat {
        let combat = run
            .combat
            .as_ref()
            .ok_or(SimError::InvalidState("combat state is missing"))?;
        if combat.phase != CombatPhase::WaitingForPlayer {
            return Err(SimError::IllegalAction(
                "combat is not waiting for player input",
            ));
        }
    }

    match action {
        RunAction::UsePotion { slot, target } => {
            let potion = run
                .potion_at_slot(slot)
                .ok_or(SimError::IllegalAction("potion slot is not available"))?;

            if potion == Potion::Fairy {
                return Err(SimError::IllegalAction("Fairy is passive"));
            }

            if potion.requires_combat() {
                if run.phase != RunPhase::Combat {
                    return Err(SimError::IllegalAction("potion use requires combat phase"));
                }
                let combat = run
                    .combat
                    .as_ref()
                    .ok_or(SimError::InvalidState("combat state is missing"))?;

                if potion.requires_target() {
                    // Match vanilla PotionPopUp.updateTargetMode() (targetRequired,
                    // NOT isThrown): Explosive Potion is AoE and has
                    // targetRequired == false in desktop-1.0.jar, so only Fire,
                    // Fear, and Weak are blocked while a modal screen is open.
                    if matches!(potion, Potion::Fire | Potion::Fear | Potion::Weak)
                        && (combat.decision.is_some() || run.card_grid.is_some())
                    {
                        return Err(SimError::IllegalAction(
                            "targeted potion cannot be used while a selection is open",
                        ));
                    }
                    let Some(target) = target else {
                        return Err(SimError::IllegalAction("potion requires a target"));
                    };
                    if !combat
                        .monsters
                        .iter()
                        .any(|monster| monster.id == target && monster.alive)
                    {
                        return Err(SimError::IllegalAction("potion target is not alive"));
                    }
                } else if target.is_some() {
                    return Err(SimError::IllegalAction("potion does not take a target"));
                }
                if potion == Potion::SmokeBomb && current_room_kind(run) == Some(RoomKind::Boss) {
                    return Err(SimError::IllegalAction(
                        "Smoke Bomb cannot be used in boss combat",
                    ));
                }
                if potion == Potion::SmokeBomb
                    && combat
                        .monsters
                        .iter()
                        .any(|monster| monster.alive && monster.back_attack)
                {
                    return Err(SimError::IllegalAction(
                        "Smoke Bomb cannot be used while surrounded",
                    ));
                }
            } else if target.is_some() {
                return Err(SimError::IllegalAction("potion does not take a target"));
            }

            Ok(())
        }
        RunAction::DiscardPotion { slot } => {
            run.potion_at_slot(slot)
                .ok_or(SimError::IllegalAction("potion slot is not available"))?;
            Ok(())
        }
        RunAction::ChooseCombatCardReward { index } => {
            validate_combat_card_reward_choice(run, index)
        }
        RunAction::SkipCombatCardReward => validate_combat_card_reward_skip(run),
        RunAction::ChooseHandSelect { index } => validate_hand_select_choice(run, index),
        RunAction::ConfirmHandSelect => validate_hand_select_confirm(run),
        RunAction::ConfirmHandSelectWithoutRetrieval => {
            validate_hand_select_confirm_without_retrieval(run)
        }
        RunAction::ChooseDrawSelect { index } => validate_draw_select_choice(run, index),
        RunAction::ConfirmDrawSelect => validate_draw_select_confirm(run),
        RunAction::ChooseDiscardSelect { index } => validate_discard_select_choice(run, index),
        RunAction::ConfirmDiscardSelect => validate_discard_select_confirm(run),
        RunAction::ChooseExhaustSelect { index } => validate_exhaust_select_choice(run, index),
        RunAction::ConfirmExhaustSelect => validate_exhaust_select_confirm(run),
        _ => Err(SimError::IllegalAction("not a potion action")),
    }
}

fn current_room_kind(run: &RunState) -> Option<RoomKind> {
    run.current_room_override.or_else(|| {
        run.map.as_ref().and_then(|map_state| {
            map_state
                .map
                .node(map_state.current_node)
                .map(|node| node.room_kind)
        })
    })
}

pub fn validate_combat_card_reward_skip(run: &RunState) -> SimResult<()> {
    let combat = run.combat.as_ref().ok_or(SimError::IllegalAction(
        "combat card reward requires combat",
    ))?;
    if combat.potion_card_reward_choices().is_some()
        || matches!(
            combat.decision.as_ref(),
            Some(
                CombatDecisionState::NilrysCodexCardReward { .. }
                    | CombatDecisionState::ForeignInfluenceCardReward { .. }
            )
        )
    {
        Ok(())
    } else {
        Err(SimError::IllegalAction(
            "no skippable combat card reward is open",
        ))
    }
}

pub fn validate_combat_card_reward_choice(run: &RunState, index: usize) -> SimResult<()> {
    let combat = run.combat.as_ref().ok_or(SimError::IllegalAction(
        "combat card reward requires combat",
    ))?;
    let choices = combat
        .combat_card_reward_choices()
        .ok_or(SimError::IllegalAction("no combat card reward is open"))?;
    if index >= choices.len() {
        return Err(SimError::IllegalAction(
            "combat card reward index out of range",
        ));
    }
    Ok(())
}

pub fn validate_hand_select_choice(run: &RunState, index: usize) -> SimResult<()> {
    let combat = run
        .combat
        .as_ref()
        .ok_or(SimError::IllegalAction("hand select requires combat"))?;
    let hand_index = hand_select_ui_to_hand_index(combat, index)?;
    let hand_select = combat
        .hand_select()
        .ok_or(SimError::IllegalAction("no hand select is open"))?;
    if hand_select.purpose != HandSelectPurpose::ForethoughtPutAnyOnDraw
        && hand_select.purpose != HandSelectPurpose::PreparedDiscard
        && hand_select.selected_hand_index == Some(hand_index)
    {
        return Err(SimError::IllegalAction(
            "hand select choice is already selected",
        ));
    }
    if hand_select.purpose == HandSelectPurpose::PreparedDiscard {
        let required = combat
            .piles
            .limbo
            .iter()
            .find(|card| card.id == hand_select.source_card_id)
            .map(|card| if card.upgrades > 0 { 2 } else { 1 })
            .ok_or(SimError::IllegalAction("Prepared source card is missing"))?;
        if hand_select.selected_hand_indices.len() >= required {
            return Err(SimError::IllegalAction(
                "Prepared discard selection is already full",
            ));
        }
    }
    Ok(())
}

pub fn validate_hand_select_confirm(run: &RunState) -> SimResult<()> {
    let combat = run
        .combat
        .as_ref()
        .ok_or(SimError::IllegalAction("hand select requires combat"))?;
    let hand_select = combat
        .hand_select()
        .ok_or(SimError::IllegalAction("no hand select is open"))?;
    if hand_select.purpose == HandSelectPurpose::PreparedDiscard {
        let required = combat
            .piles
            .limbo
            .iter()
            .find(|card| card.id == hand_select.source_card_id)
            .map(|card| if card.upgrades > 0 { 2 } else { 1 })
            .ok_or(SimError::IllegalAction("Prepared source card is missing"))?;
        if hand_select.selected_hand_indices.len() != required {
            return Err(SimError::IllegalAction(
                "Prepared requires the exact discard count",
            ));
        }
    } else if hand_select.purpose != HandSelectPurpose::ForethoughtPutAnyOnDraw
        && hand_select.selected_hand_index.is_none()
    {
        return Err(SimError::IllegalAction("hand select choice is required"));
    }
    Ok(())
}

fn validate_hand_select_confirm_without_retrieval(run: &RunState) -> SimResult<()> {
    validate_hand_select_confirm(run)?;
    let combat = run
        .combat
        .as_ref()
        .ok_or(SimError::IllegalAction("hand select requires combat"))?;
    let hand_select = combat
        .hand_select()
        .ok_or(SimError::IllegalAction("no hand select is open"))?;
    if hand_select.purpose == HandSelectPurpose::PreparedDiscard {
        return Err(SimError::IllegalAction(
            "Prepared skipped retrieval is not implemented",
        ));
    }
    if !combat.pending_hidden_hand_card_until_end_turn.is_empty() {
        return Err(SimError::IllegalAction(
            "pending hidden hand card already occupied",
        ));
    }
    if hand_select.purpose == HandSelectPurpose::ArmamentsUpgrade {
        let source_settled = combat
            .piles
            .exhaust_pile
            .iter()
            .chain(combat.piles.discard_pile.iter())
            .any(|card| card.id == hand_select.source_card_id);
        if !source_settled && !combat.play_top_force_exhaust_active {
            return Err(SimError::IllegalAction(
                "skipped Armaments retrieval requires force-played or settled source",
            ));
        }
    }
    Ok(())
}

pub fn validate_draw_select_choice(run: &RunState, index: usize) -> SimResult<()> {
    let combat = run
        .combat
        .as_ref()
        .ok_or(SimError::IllegalAction("draw select requires combat"))?;
    let draw_index = draw_select_ui_to_draw_index(combat, index)?;
    let draw_select = combat
        .draw_select()
        .ok_or(SimError::IllegalAction("no draw select is open"))?;
    if draw_select.purpose != crate::combat::DrawSelectPurpose::Scry
        && draw_select.selected_draw_index == Some(draw_index)
    {
        return Err(SimError::IllegalAction(
            "draw select choice is already selected",
        ));
    }
    Ok(())
}

pub fn validate_draw_select_confirm(run: &RunState) -> SimResult<()> {
    let combat = run
        .combat
        .as_ref()
        .ok_or(SimError::IllegalAction("draw select requires combat"))?;
    let draw_select = combat
        .draw_select()
        .ok_or(SimError::IllegalAction("no draw select is open"))?;
    if draw_select.selected_draw_index.is_none()
        && draw_select.purpose != crate::combat::DrawSelectPurpose::Scry
    {
        return Err(SimError::IllegalAction("draw select choice is required"));
    }
    Ok(())
}

pub fn validate_discard_select_choice(run: &RunState, index: usize) -> SimResult<()> {
    let combat = run
        .combat
        .as_ref()
        .ok_or(SimError::IllegalAction("discard select requires combat"))?;
    discard_select_ui_to_discard_index(combat, index)?;
    let discard_select = combat
        .discard_select()
        .ok_or(SimError::IllegalAction("no discard select is open"))?;
    // Liquid Memories auto-confirms on reaching max_choices; keep this defensive
    // guard so manually constructed at-capacity states reject over-capacity picks.
    if discard_select.purpose == DiscardSelectPurpose::LiquidMemoriesReturnToHand
        && !discard_select.selected_discard_indices.contains(&index)
        && discard_select.selected_discard_indices.len() >= discard_select.max_choices
    {
        return Err(SimError::IllegalAction("too many discard select choices"));
    }
    Ok(())
}

pub fn validate_discard_select_confirm(run: &RunState) -> SimResult<()> {
    let combat = run
        .combat
        .as_ref()
        .ok_or(SimError::IllegalAction("discard select requires combat"))?;
    let discard_select = combat
        .discard_select()
        .ok_or(SimError::IllegalAction("no discard select is open"))?;
    if discard_select.purpose == DiscardSelectPurpose::LiquidMemoriesReturnToHand {
        let selected_count = if discard_select.selected_discard_indices.is_empty() {
            usize::from(discard_select.selected_discard_index.is_some())
        } else {
            discard_select.selected_discard_indices.len()
        };
        if selected_count < discard_select.max_choices {
            return Err(SimError::IllegalAction("discard select choice is required"));
        }
    } else if discard_select.selected_discard_index.is_none() {
        return Err(SimError::IllegalAction("discard select choice is required"));
    }
    Ok(())
}

pub fn validate_exhaust_select_choice(run: &RunState, index: usize) -> SimResult<()> {
    let combat = run
        .combat
        .as_ref()
        .ok_or(SimError::IllegalAction("exhaust select requires combat"))?;
    // Probe the same non-RNG selection transition used by apply so legality
    // cannot advertise a Purity addition after its selection cap.
    let mut probe = combat.clone();
    choose_exhaust_select(&mut probe, index)
}

pub fn validate_exhaust_select_confirm(run: &RunState) -> SimResult<()> {
    let combat = run
        .combat
        .as_ref()
        .ok_or(SimError::IllegalAction("exhaust select requires combat"))?;
    let exhaust_select = combat
        .exhaust_select()
        .ok_or(SimError::IllegalAction("no exhaust select is open"))?;
    let unique_selected = unique_selected_indices(&exhaust_select.selected_hand_indices);
    match exhaust_select.purpose {
        ExhaustSelectPurpose::TrueGritExhaustOne => {
            if unique_selected.len() != 1 {
                return Err(SimError::IllegalAction(
                    "True Grit requires a selected card",
                ));
            }
            require_hand_index(combat, unique_selected[0])?;
        }
        ExhaustSelectPurpose::RecycleExhaustOne => {
            if unique_selected.len() != 1 {
                return Err(SimError::IllegalAction("Recycle requires a selected card"));
            }
            require_hand_index(combat, unique_selected[0])?;
        }
        ExhaustSelectPurpose::BurningPactDraw2 | ExhaustSelectPurpose::BurningPactDraw3 => {
            if unique_selected.len() != 1 {
                return Err(SimError::IllegalAction(
                    "Burning Pact requires exactly one card",
                ));
            }
            require_hand_index(combat, unique_selected[0])?;
        }
        ExhaustSelectPurpose::ExhumeReturnToHand => {
            let index = exhaust_select
                .selected_hand_indices
                .first()
                .copied()
                .ok_or(SimError::IllegalAction("exhaust select choice is required"))?;
            if index >= combat.piles.exhaust_pile.len() {
                return Err(SimError::IllegalAction("exhaust select index out of range"));
            }
        }
        ExhaustSelectPurpose::PurityExhaustUpTo3
        | ExhaustSelectPurpose::GamblingChip
        | ExhaustSelectPurpose::Exhaust => {}
    }
    Ok(())
}

fn unique_selected_indices(selected: &[usize]) -> Vec<usize> {
    let mut unique = selected.to_vec();
    unique.sort_unstable();
    unique.dedup();
    unique
}

fn require_hand_index(combat: &CombatState, index: usize) -> SimResult<()> {
    if index >= combat.piles.hand.len() {
        return Err(SimError::IllegalAction("exhaust select index out of range"));
    }
    Ok(())
}

pub(crate) fn apply_validated_hand_select_choice_owned(
    mut next: RunState,
    index: usize,
) -> SimResult<RunState> {
    let combat = next.combat.as_mut().expect("validated combat");
    choose_hand_select(combat, index)?;
    Ok(next)
}

pub(crate) fn apply_validated_hand_select_confirm_owned(mut next: RunState) -> SimResult<RunState> {
    let mut combat = next.combat.as_ref().expect("validated combat").clone();
    let exhaust_before = combat.piles.exhaust_pile.len();
    let handled_dead_branch_count = confirm_hand_select(&mut combat)?;
    let exhaust_count = combat
        .piles
        .exhaust_pile
        .len()
        .saturating_sub(exhaust_before);
    apply_dead_branch_for_exhaust_count(
        &mut next,
        &mut combat,
        exhaust_count.saturating_sub(handled_dead_branch_count),
    )?;
    settle_run_after_select_confirm(next, combat)
}

pub(crate) fn apply_validated_hand_select_confirm_without_retrieval_owned(
    mut next: RunState,
) -> SimResult<RunState> {
    let mut combat = next.combat.as_ref().expect("validated combat").clone();
    let exhaust_before = combat.piles.exhaust_pile.len();
    let handled_dead_branch_count = confirm_hand_select_without_retrieval(&mut combat)?;
    let exhaust_count = combat
        .piles
        .exhaust_pile
        .len()
        .saturating_sub(exhaust_before);
    apply_dead_branch_for_exhaust_count(
        &mut next,
        &mut combat,
        exhaust_count.saturating_sub(handled_dead_branch_count),
    )?;
    settle_run_after_select_confirm(next, combat)
}

pub(crate) fn apply_validated_draw_select_choice_owned(
    mut next: RunState,
    index: usize,
) -> SimResult<RunState> {
    let mut combat = next.combat.as_ref().expect("validated combat").clone();
    choose_draw_select(&mut combat, index)?;

    // Secret Technique/Weapon close their one-card search immediately. Scry
    // keeps the selected top card and its queued card effects behind the
    // explicit CONFIRM boundary.
    if combat
        .draw_select()
        .is_some_and(|select| select.purpose != crate::combat::DrawSelectPurpose::Scry)
    {
        let exhaust_before = combat.piles.exhaust_pile.len();
        let handled_dead_branch_count = confirm_draw_select(&mut combat)?;
        let exhaust_count = combat
            .piles
            .exhaust_pile
            .len()
            .saturating_sub(exhaust_before);
        apply_dead_branch_for_exhaust_count(
            &mut next,
            &mut combat,
            exhaust_count.saturating_sub(handled_dead_branch_count),
        )?;
    }
    settle_run_after_select_confirm(next, combat)
}

pub(crate) fn apply_validated_draw_select_confirm_owned(mut next: RunState) -> SimResult<RunState> {
    let mut combat = next.combat.as_ref().expect("validated combat").clone();
    let exhaust_before = combat.piles.exhaust_pile.len();
    let handled_dead_branch_count = confirm_draw_select(&mut combat)?;
    let exhaust_count = combat
        .piles
        .exhaust_pile
        .len()
        .saturating_sub(exhaust_before);
    apply_dead_branch_for_exhaust_count(
        &mut next,
        &mut combat,
        exhaust_count.saturating_sub(handled_dead_branch_count),
    )?;
    settle_run_after_select_confirm(next, combat)
}

#[cfg(test)]
pub fn apply_discard_select_choice(run: &RunState, index: usize) -> SimResult<RunState> {
    validate_discard_select_choice(run, index)?;
    apply_validated_discard_select_choice_owned(run.clone(), index)
}

pub(crate) fn apply_validated_discard_select_choice_owned(
    mut next: RunState,
    index: usize,
) -> SimResult<RunState> {
    let purpose = next
        .combat
        .as_ref()
        .and_then(CombatState::discard_select)
        .map(|select| select.purpose)
        .ok_or(SimError::IllegalAction("no discard select is open"))?;
    let mut combat = next.combat.as_ref().expect("validated combat").clone();
    choose_discard_select(&mut combat, index)?;
    if matches!(
        purpose,
        DiscardSelectPurpose::HeadbuttPutOnDraw | DiscardSelectPurpose::HologramReturnToHand
    ) || (purpose == DiscardSelectPurpose::LiquidMemoriesReturnToHand
        && combat
            .discard_select()
            .is_some_and(|select| select.selected_discard_indices.len() >= select.max_choices))
    {
        let exhaust_before = combat.piles.exhaust_pile.len();
        let handled_dead_branch_count = confirm_discard_select(&mut combat)?;
        let exhaust_count = combat
            .piles
            .exhaust_pile
            .len()
            .saturating_sub(exhaust_before);
        apply_dead_branch_for_exhaust_count(
            &mut next,
            &mut combat,
            exhaust_count.saturating_sub(handled_dead_branch_count),
        )?;
        flush_pending_player_spikes_damage_if_ready(&mut combat)?;
    }
    // Closing the original selection may execute a queued copy whose damage
    // wins combat. Use the same run handoff as hand/exhaust confirms instead
    // of publishing a Won combat with no next action.
    settle_run_after_select_confirm(next, combat)
}

#[cfg(test)]
pub fn apply_discard_select_confirm(run: &RunState) -> SimResult<RunState> {
    validate_discard_select_confirm(run)?;
    apply_validated_discard_select_confirm_owned(run.clone())
}

pub(crate) fn apply_validated_discard_select_confirm_owned(
    mut next: RunState,
) -> SimResult<RunState> {
    let mut combat = next.combat.as_ref().expect("validated combat").clone();
    let exhaust_before = combat.piles.exhaust_pile.len();
    let handled_dead_branch_count = confirm_discard_select(&mut combat)?;
    let exhaust_count = combat
        .piles
        .exhaust_pile
        .len()
        .saturating_sub(exhaust_before);
    apply_dead_branch_for_exhaust_count(
        &mut next,
        &mut combat,
        exhaust_count.saturating_sub(handled_dead_branch_count),
    )?;
    flush_pending_player_spikes_damage_if_ready(&mut combat)?;
    settle_run_after_select_confirm(next, combat)
}

#[cfg(test)]
pub fn apply_exhaust_select_choice(run: &RunState, index: usize) -> SimResult<RunState> {
    validate_exhaust_select_choice(run, index)?;
    apply_validated_exhaust_select_choice_owned(run.clone(), index)
}

pub(crate) fn apply_validated_exhaust_select_choice_owned(
    mut next: RunState,
    index: usize,
) -> SimResult<RunState> {
    let purpose = next
        .combat
        .as_ref()
        .and_then(CombatState::exhaust_select)
        .map(|select| select.purpose)
        .expect("validated exhaust select");
    let combat = next.combat.as_mut().expect("validated combat");
    choose_exhaust_select(combat, index)?;
    if purpose == ExhaustSelectPurpose::ExhumeReturnToHand {
        let mut combat = next.combat.as_ref().expect("validated combat").clone();
        let before = combat.clone();
        let exhaust_before = combat.piles.exhaust_pile.len();
        let handled_dead_branch_count =
            confirm_exhaust_select_with_dead_branch_count(&mut combat, true)?;
        let exhaust_count = exhaust_count_for_confirmed_select(&before, &combat, exhaust_before);
        apply_dead_branch_for_exhaust_count(
            &mut next,
            &mut combat,
            exhaust_count.saturating_sub(handled_dead_branch_count),
        )?;
        // Exhume closes on its single pick; UseCardAction then exhausts Exhume,
        // and Charon's Ashes/Feel No Pain-Juggernaut damage can win combat.
        return settle_run_after_select_confirm(next, combat);
    }
    Ok(next)
}

#[cfg(test)]
pub fn apply_exhaust_select_confirm(run: &RunState) -> SimResult<RunState> {
    validate_exhaust_select_confirm(run)?;
    apply_validated_exhaust_select_confirm_owned(run.clone())
}

pub(crate) fn apply_validated_exhaust_select_confirm_owned(
    mut next: RunState,
) -> SimResult<RunState> {
    let mut combat = next.combat.as_ref().expect("validated combat").clone();
    let before = combat.clone();
    let exhaust_before = combat.piles.exhaust_pile.len();
    let handled_dead_branch_count =
        confirm_exhaust_select_with_dead_branch_count(&mut combat, true)?;
    let exhaust_count = exhaust_count_for_confirmed_select(&before, &combat, exhaust_before);
    apply_dead_branch_for_exhaust_count(
        &mut next,
        &mut combat,
        exhaust_count.saturating_sub(handled_dead_branch_count),
    )?;
    // Burning Pact + Feel No Pain can queue Juggernaut damage that kills the
    // last monster during CONFIRM (15ab4cc step 1102). Unlike PlayCard, select
    // confirms do not go through apply_combat_action_on_run's Won → reward path.
    settle_run_after_select_confirm(next, combat)
}

/// Attach post-select combat and open rewards when selection settlement won.
/// Both explicit CONFIRM and single-choice auto-confirm use this boundary.
fn settle_run_after_select_confirm(mut next: RunState, combat: CombatState) -> SimResult<RunState> {
    next.store_rng_counter(RunRngStream::CardRandom, &combat.rng.card_random_rng);
    let won = combat.phase == CombatPhase::Won;
    next.combat = Some(combat);
    if won {
        enter_combat_reward_for_current_room(&mut next)?;
    }
    resume_nilry_end_turn_if_idle_owned(next)
}

fn exhaust_count_for_confirmed_select(
    before: &CombatState,
    after: &CombatState,
    exhaust_before: usize,
) -> usize {
    let Some(select) = before.exhaust_select() else {
        return after
            .piles
            .exhaust_pile
            .len()
            .saturating_sub(exhaust_before);
    };
    if select.purpose != ExhaustSelectPurpose::ExhumeReturnToHand {
        return after
            .piles
            .exhaust_pile
            .len()
            .saturating_sub(exhaust_before);
    }
    let Some(source_card_id) = select.source_card_id else {
        return 0;
    };
    let source_started_in_hand = before
        .piles
        .hand
        .iter()
        .any(|card| card.id == source_card_id);
    let source_started_in_select = select
        .source_card
        .is_some_and(|card| card.id == source_card_id);
    let source_ended_in_exhaust = after
        .piles
        .exhaust_pile
        .iter()
        .any(|card| card.id == source_card_id);
    usize::from((source_started_in_hand || source_started_in_select) && source_ended_in_exhaust)
}

/// DiscoveryAction then UseCardAction run before Time Warp's EndTurnAction.
/// Defer Time Warp while pending actions and the Discovery source settle, then
/// let the caller flush `settle_time_warp_end_turn_if_ready` once combat is idle
/// (FIDL00508).
fn settle_discovery_source_before_time_warp_end(
    combat: &mut CombatState,
    source_card: Option<CardInstance>,
    source_card_force_exhaust: bool,
    pending_actions: std::collections::VecDeque<crate::InternalAction>,
) -> SimResult<()> {
    let previous_defer_time_warp = combat.defer_time_warp_end_turn;
    combat.defer_time_warp_end_turn = true;
    if !pending_actions.is_empty() {
        let transition =
            crate::combat::transition::process_internal_queue(combat, pending_actions)?;
        *combat = transition.state;
    }
    close_discovery_source_card_with_force_exhaust(combat, source_card, source_card_force_exhaust)?;
    combat.defer_time_warp_end_turn = previous_defer_time_warp;
    Ok(())
}

fn settle_foreign_influence_source(
    combat: &mut CombatState,
    source: Option<CardInstance>,
    mut pending: std::collections::VecDeque<crate::InternalAction>,
) -> SimResult<()> {
    let index = pending
        .iter()
        .position(|a| matches!(a, crate::InternalAction::SettleForeignInfluenceSource))
        .ok_or(SimError::InvalidState(
            "Foreign Influence continuation lacks source boundary",
        ))?;
    let later = pending.split_off(index + 1);
    pending.pop_back();
    let old_defer = combat.defer_time_warp_end_turn;
    combat.defer_time_warp_end_turn = true;
    settle_card_reward_potion_actions(combat, pending)?;
    close_discovery_source_card_with_force_exhaust(combat, source, false)?;
    settle_card_reward_potion_actions(combat, later)?;
    combat.defer_time_warp_end_turn = old_defer;
    Ok(())
}

#[cfg(test)]
pub fn apply_combat_card_reward_choice(run: &RunState, index: usize) -> SimResult<RunState> {
    validate_combat_card_reward_choice(run, index)?;
    apply_validated_combat_card_reward_choice_owned(run.clone(), index)
}

pub(crate) fn apply_validated_combat_card_reward_choice_owned(
    mut next: RunState,
    index: usize,
) -> SimResult<RunState> {
    next.provision_combat_card_rng();
    let fairy_heal_percent = super::reward::fairy_heal_percent_for_combat(
        &next,
        next.combat.as_ref().expect("validated combat"),
    );
    let mut resumed_end_turn_before = None;
    let closing_nilry = matches!(
        next.combat
            .as_ref()
            .and_then(|combat| combat.decision.as_ref()),
        Some(CombatDecisionState::NilrysCodexCardReward { .. })
    );
    let mut won = {
        let combat = next.combat.as_mut().expect("validated combat");
        let played_discovery_card_id = matches!(
            combat.decision.as_ref(),
            Some(CombatDecisionState::DiscoveryCardReward {
                source_card: Some(_),
                ..
            })
        )
        .then(|| combat.next_card_instance_id())
        .transpose()?
        .map(CardId::new);
        let decision = combat
            .decision
            .take()
            .ok_or(SimError::IllegalAction("no combat card reward is open"))?;
        match decision {
            CombatDecisionState::PotionCardReward {
                choices,
                reward_kind,
                pending_actions,
            } => {
                finish_potion_discovery_generations(combat, reward_kind);
                let potion_copies = if combat.player.authority.relics.contains(&Relic::SacredBark) {
                    2
                } else {
                    1
                };
                let choice = choices[index];
                for _ in 0..potion_copies {
                    let mut card =
                        crate::combat::transition::make_generated_card(combat, choice.content_id)?;
                    card = crate::combat::transition::upgrade_created_card_for_master_reality(
                        combat, card,
                    )?;
                    crate::combat::cost::set_card_cost_for_turn(&mut card, 0)?;
                    // DiscoveryAction adds each copy to hand while hand.size() < 10
                    // (amount == 2 with hand.size() == 9 adds one to hand and one to
                    // discard; hand.size() >= 10 adds both to discard).
                    if combat.piles.hand.len() < crate::combat::draw::MAX_HAND_SIZE {
                        combat.piles.hand.push(card);
                    } else {
                        combat.piles.push_discard(card);
                    }
                }
                settle_card_reward_potion_actions(combat, pending_actions)?;
                next.card_random_rng_counter = combat.rng.card_random_rng.counter();
            }
            CombatDecisionState::ForeignInfluenceCardReward {
                choices,
                source_card,
                upgraded,
                pending_actions,
            } => {
                let mut card = CardInstance {
                    combat_only: true,
                    ..CardInstance::new(
                        CardId::new(combat.next_card_instance_id()?),
                        choices[index].content_id,
                    )
                };
                // setCostForTurn ignores existing negative (X) costs.
                if upgraded
                    && crate::content::cards::get_card_definition(card.content_id)
                        .is_none_or(|d| d.cost >= 0)
                {
                    card.temp_cost = Some(0);
                    card.temp_cost_turn_only = true;
                }
                if matches!(
                    card.content_id,
                    crate::content::cards::BLOOD_FOR_BLOOD_ID
                        | crate::content::cards::BLOOD_FOR_BLOOD_PLUS_ID
                ) {
                    card.blood_for_blood_cost_reduction = combat.player.damage_events_this_combat;
                }
                card = crate::combat::transition::upgrade_created_card_for_master_reality(
                    combat, card,
                )?;
                if combat.piles.hand.len() < crate::combat::draw::MAX_HAND_SIZE {
                    combat.piles.hand.push(card);
                } else {
                    combat.piles.push_discard(card);
                }
                // No Discovery tail generations: this native action generated
                // once, when the modal opened, using two distinct streams.
                settle_foreign_influence_source(combat, source_card, pending_actions)?;
                combat.play_top_force_exhaust_active = false;
                combat.activate_next_queued_decision_if_idle();
                if combat.time_warp_end_turn && combat.player.hp > 0 && combat.decision.is_none() {
                    combat.relic_counters.fairy_consumed = false;
                    combat.relic_counters.fairy_heal_percent = fairy_heal_percent;
                    resumed_end_turn_before = Some(combat.clone());
                }
                crate::combat::transition::settle_time_warp_end_turn_if_ready(combat)?;
                next.card_random_rng_counter = combat.rng.card_random_rng.counter();
            }
            CombatDecisionState::DiscoveryCardReward {
                choices,
                source_card,
                source_card_force_exhaust,
                source_card_play_top: _,
                pending_actions,
            } => {
                let card_id = if let Some(card_id) = played_discovery_card_id {
                    card_id
                } else {
                    CardId::new(combat.next_card_instance_id()?)
                };
                // DiscoveryAction.update generates a discarded three-card offer
                // before every duration branch. ACTION_DUR_FAST at collection.2's
                // fixed 1/60-second tick leaves fifteen updates after opening;
                // consume those source-derived generations before retrieval.
                let generations = DISCOVERY_POST_SELECT_GENERATIONS;
                burn_all_discovery_card_choice_generations(
                    &mut combat.rng.card_random_rng,
                    3,
                    generations,
                );
                let choice = choices[index];
                let mut card = CardInstance::combat_generated(card_id, choice.content_id, 0);
                card.temp_cost_turn_only = true;
                // DiscoveryAction adds the generated card after the cards already in hand.
                card = crate::combat::transition::upgrade_created_card_for_master_reality(
                    combat, card,
                )?;
                combat.piles.hand.push(card);
                // card.use() follow-ups queued behind DiscoveryAction (for example
                // Hex's Dazed insertion) resolve after the selected card is
                // retrieved and before UseCardAction settles the Discovery source.
                // Time Warp's forced EndTurnAction then flushes once the source
                // settles and combat is idle (FIDL00508).
                settle_discovery_source_before_time_warp_end(
                    combat,
                    source_card,
                    source_card_force_exhaust,
                    pending_actions,
                )?;
                combat.play_top_force_exhaust_active = false;
                combat.activate_next_queued_decision_if_idle();
                if combat.time_warp_end_turn && combat.player.hp > 0 && combat.decision.is_none() {
                    combat.relic_counters.fairy_consumed = false;
                    combat.relic_counters.fairy_heal_percent = fairy_heal_percent;
                    resumed_end_turn_before = Some(combat.clone());
                }
                crate::combat::transition::settle_time_warp_end_turn_if_ready(combat)?;
                next.card_random_rng_counter = combat.rng.card_random_rng.counter();
            }
            CombatDecisionState::ToolboxCardReward {
                choices,
                pending_actions,
            } => {
                let choice = choices[index];
                let card_id = CardId::new(combat.next_card_instance_id()?);
                let card = CardInstance {
                    combat_only: true,
                    ..CardInstance::new(card_id, choice.content_id)
                };
                let card = crate::combat::transition::upgrade_created_card_for_master_reality(
                    combat, card,
                )?;
                combat.piles.hand.insert(0, card);
                next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                crate::relic::settle_pending_opening_combat_actions(combat)?;
                crate::relic::settle_pending_start_of_turn_relic_actions(combat)?;
                settle_card_reward_potion_actions(combat, pending_actions)?;
                next.card_random_rng_counter = combat.rng.card_random_rng.counter();
            }
            CombatDecisionState::NilrysCodexCardReward { choices } => {
                combat.relic_counters.fairy_consumed = false;
                combat.relic_counters.fairy_heal_percent = fairy_heal_percent;
                resumed_end_turn_before = Some(combat.clone());
                let choice = choices[index];
                // Shuffle the chosen card into a random draw-pile spot (combat-only).
                crate::combat::transition::add_generated_card_to_draw_pile_random_spot_public(
                    combat,
                    choice.content_id,
                )?;
                next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                // Closing the offer resumes the paused end-turn queue: no further
                // END command is emitted before the monster turn.
                *combat = crate::combat::turn::end_player_turn(combat)?;
            }
            other => {
                combat.decision = Some(other);
                return Err(SimError::IllegalAction("no combat card reward is open"));
            }
        }
        let won = combat.phase == CombatPhase::Won;
        if !won {
            combat.activate_next_queued_decision_if_idle();
        }
        if combat.decision.is_none() && combat.phase != CombatPhase::Lost {
            combat.card_in_use = None;
        }
        won
    };
    if next.phase == RunPhase::Combat {
        if let Some(rng) = next.combat.as_ref().and_then(|c| c.run_card_rng.as_ref()) {
            next.card_rng_counter = rng.counter();
        }
    }
    if let Some(before) = resumed_end_turn_before {
        let mut after = next
            .combat
            .as_ref()
            .expect("end-turn resume keeps combat state")
            .clone();
        let finish_revived_end_turn = !after.resume_end_turn_after_nilrys_codex;
        after = super::reward::settle_run_after_combat_transition(
            &mut next,
            &before,
            after,
            finish_revived_end_turn,
        )?;
        won = after.phase == CombatPhase::Won;
        next.combat = Some(after);
    }
    if won {
        let card_random = next
            .combat
            .as_ref()
            .map(|combat| combat.rng.card_random_rng.clone());
        if let Some(card_random) = card_random {
            next.store_rng_counter(RunRngStream::CardRandom, &card_random);
        }
        enter_combat_reward_for_current_room(&mut next)?;
    }
    if closing_nilry {
        Ok(next)
    } else {
        resume_nilry_end_turn_if_idle_owned(next)
    }
}

pub(crate) fn apply_validated_combat_card_reward_skip_owned(
    mut next: RunState,
) -> SimResult<RunState> {
    next.provision_combat_card_rng();
    let fairy_heal_percent = super::reward::fairy_heal_percent_for_combat(
        &next,
        next.combat.as_ref().expect("validated combat"),
    );
    let combat = next.combat.as_mut().expect("validated combat");
    match combat.decision.take() {
        Some(CombatDecisionState::ForeignInfluenceCardReward {
            source_card,
            pending_actions,
            ..
        }) => {
            settle_foreign_influence_source(combat, source_card, pending_actions)?;
            combat.play_top_force_exhaust_active = false;
            combat.activate_next_queued_decision_if_idle();
            let before_time_warp =
                if combat.time_warp_end_turn && combat.player.hp > 0 && combat.decision.is_none() {
                    combat.relic_counters.fairy_consumed = false;
                    combat.relic_counters.fairy_heal_percent = fairy_heal_percent;
                    Some(combat.clone())
                } else {
                    None
                };
            crate::combat::transition::settle_time_warp_end_turn_if_ready(combat)?;
            next.card_random_rng_counter = combat.rng.card_random_rng.counter();
            if let Some(rng) = combat.run_card_rng.as_ref() {
                next.card_rng_counter = rng.counter();
            }
            let mut won = combat.phase == CombatPhase::Won;
            if let Some(before) = before_time_warp {
                let after = next
                    .combat
                    .as_ref()
                    .expect("Foreign Influence skip keeps combat state")
                    .clone();
                let finish_revived_end_turn = !after.resume_end_turn_after_nilrys_codex;
                let mut after = super::reward::settle_run_after_combat_transition(
                    &mut next,
                    &before,
                    after,
                    finish_revived_end_turn,
                )?;
                won = after.phase == CombatPhase::Won;
                if !won {
                    after.activate_next_queued_decision_if_idle();
                }
                next.combat = Some(after);
            }
            if let Some(combat) = next.combat.as_mut() {
                if combat.decision.is_none() && combat.phase != CombatPhase::Lost {
                    combat.card_in_use = None;
                }
            }
            if won {
                let card_random = next
                    .combat
                    .as_ref()
                    .map(|combat| combat.rng.card_random_rng.clone());
                if let Some(card_random) = card_random {
                    next.store_rng_counter(RunRngStream::CardRandom, &card_random);
                }
                enter_combat_reward_for_current_room(&mut next)?;
            }
            resume_nilry_end_turn_if_idle_owned(next)
        }
        Some(CombatDecisionState::PotionCardReward {
            reward_kind,
            pending_actions,
            ..
        }) => {
            finish_potion_discovery_generations(combat, reward_kind);
            settle_card_reward_potion_actions(combat, pending_actions)?;
            next.card_random_rng_counter = combat.rng.card_random_rng.counter();
            combat.activate_next_queued_decision_if_idle();
            if combat.decision.is_none() && combat.phase != CombatPhase::Lost {
                combat.card_in_use = None;
            }
            // Queued draws can win via on-draw effects just as choosing can.
            if combat.phase == CombatPhase::Won {
                enter_combat_reward_for_current_room(&mut next)?;
            }
            resume_nilry_end_turn_if_idle_owned(next)
        }
        Some(CombatDecisionState::NilrysCodexCardReward { .. }) => {
            // Skipping the offer resumes the paused end-turn queue with no
            // insert: powers, discard, monsters, then the next hand.
            combat.relic_counters.fairy_consumed = false;
            combat.relic_counters.fairy_heal_percent = fairy_heal_percent;
            let before = combat.clone();
            let finished = crate::combat::turn::end_player_turn(combat)?;
            let finish_revived_end_turn = !finished.resume_end_turn_after_nilrys_codex;
            let finished = super::reward::settle_run_after_combat_transition(
                &mut next,
                &before,
                finished,
                finish_revived_end_turn,
            )?;
            let won = finished.phase == CombatPhase::Won;
            next.combat = Some(finished);
            if won {
                enter_combat_reward_for_current_room(&mut next)?;
            } else if let Some(combat) = next.combat.as_mut() {
                combat.activate_next_queued_decision_if_idle();
            }
            Ok(next)
        }
        other => {
            combat.decision = other;
            Err(SimError::IllegalAction(
                "no skippable combat card reward is open",
            ))
        }
    }
}

fn finish_potion_discovery_generations(combat: &mut CombatState, kind: PotionCardRewardKind) {
    // Potions use the same DiscoveryAction update/duration loop as the card.
    // Extend its existing collection.2 fixed-tick rule to the matching typed
    // or colorless source pool. Never regenerate/rebind the displayed offer.
    let rng = &mut combat.rng.card_random_rng;
    let card_type = match kind {
        PotionCardRewardKind::Attack => CardType::Attack,
        PotionCardRewardKind::Skill => CardType::Skill,
        PotionCardRewardKind::Power => CardType::Power,
        PotionCardRewardKind::Colorless => {
            burn_colorless_discovery_card_choice_generations(
                rng,
                3,
                DISCOVERY_POST_SELECT_GENERATIONS,
            );
            return;
        }
    };
    burn_discovery_card_choice_generations(rng, card_type, 3, DISCOVERY_POST_SELECT_GENERATIONS);
}

fn resume_nilry_end_turn_if_idle_owned(mut next: RunState) -> SimResult<RunState> {
    let Some(combat) = next.combat.as_ref() else {
        return Ok(next);
    };
    if !combat.resume_end_turn_after_nilrys_codex
        || combat.decision.is_some()
        || combat.phase != CombatPhase::WaitingForPlayer
    {
        return Ok(next);
    }
    let before = combat.clone();
    let after = crate::combat::turn::end_player_turn(&before)?;
    let finish_revived_end_turn = !after.resume_end_turn_after_nilrys_codex;
    let after = super::reward::settle_run_after_combat_transition(
        &mut next,
        &before,
        after,
        finish_revived_end_turn,
    )?;
    let won = after.phase == CombatPhase::Won;
    next.combat = Some(after);
    if won {
        enter_combat_reward_for_current_room(&mut next)?;
    }
    Ok(next)
}

fn queue_potion_hand_selection(
    combat: &mut CombatState,
    action: crate::InternalAction,
) -> SimResult<()> {
    // GamblersBrew.use tests emptiness at use time before enqueuing its action.
    // A later reward/draw must not create a selector that was never queued.
    let actions = if matches!(action, crate::InternalAction::OpenGamblersBrewSelection)
        && combat.piles.hand.is_empty()
    {
        std::collections::VecDeque::new()
    } else {
        std::collections::VecDeque::from([action])
    };
    queue_combat_potion_actions(combat, actions).map(|_| ())
}

// Returns whether the actions ran now. Merely appending behind a screen must
// not publish an unrelated combat RNG advance into the run-owned counter.
fn queue_combat_potion_actions(
    combat: &mut CombatState,
    mut actions: std::collections::VecDeque<crate::InternalAction>,
) -> SimResult<bool> {
    // PotionPopUp invokes onUsePotion after use. Its HealAction follows the
    // potion's actions and waits behind the same open offer/grid.
    if combat.relics.contains(&Relic::ToyOrnithopter) {
        actions.push_back(crate::InternalAction::HealPlayer {
            amount: crate::relic::TOY_ORNITHOPTER_HEAL,
        });
    }
    if actions.is_empty() {
        return Ok(false);
    }
    if let Some(pending) = combat_open_decision_pending_mut(combat) {
        // GameActionManager drains actions before cardQueue. Potion addToBot
        // goes after older ordinary actions but before parked card items.
        let index = pending
            .iter()
            .position(|a| {
                matches!(
                    a,
                    crate::InternalAction::ResolveTopDrawCard { .. }
                        | crate::InternalAction::PlayCardCopy { .. }
                )
            })
            .unwrap_or(pending.len());
        for (offset, action) in actions.into_iter().enumerate() {
            pending.insert(index + offset, action);
        }
        Ok(false)
    } else {
        settle_card_reward_potion_actions(combat, actions)?;
        Ok(true)
    }
}

fn settle_card_reward_potion_actions(
    combat: &mut CombatState,
    pending_actions: std::collections::VecDeque<crate::InternalAction>,
) -> SimResult<()> {
    if !pending_actions.is_empty() {
        *combat = crate::combat::transition::process_internal_queue(combat, pending_actions)?.state;
    }
    Ok(())
}

fn combat_open_decision_pending_mut(
    combat: &mut CombatState,
) -> Option<&mut std::collections::VecDeque<crate::InternalAction>> {
    // addToBot follows any potion reward already queued behind the open screen.
    // Earlier draws already attached to the current decision still drain first.
    let decision = combat
        .queued_decisions
        .back_mut()
        .or(combat.decision.as_mut())?;
    match decision {
        CombatDecisionState::HandSelect {
            pending_actions, ..
        }
        | CombatDecisionState::DiscoveryCardReward {
            pending_actions, ..
        }
        | CombatDecisionState::PotionCardReward {
            pending_actions, ..
        }
        | CombatDecisionState::ForeignInfluenceCardReward {
            pending_actions, ..
        }
        | CombatDecisionState::ToolboxCardReward {
            pending_actions, ..
        } => Some(pending_actions),
        CombatDecisionState::DrawSelect { state } => Some(&mut state.pending_actions),
        CombatDecisionState::DiscardSelect { state } => Some(&mut state.pending_actions),
        CombatDecisionState::ExhaustSelect { state } => Some(&mut state.pending_actions),
        CombatDecisionState::NilrysCodexCardReward { .. } => {
            Some(&mut combat.pending_nilrys_codex_potion_actions)
        }
    }
}

fn distilled_chaos_target(
    combat: &mut CombatState,
    target: TargetRequirement,
) -> SimResult<Option<MonsterId>> {
    if target != TargetRequirement::Enemy {
        return Ok(None);
    }

    let living = combat
        .monsters
        .iter()
        .filter(|monster| monster.alive)
        .map(|monster| monster.id)
        .collect::<Vec<_>>();
    if living.is_empty() {
        return Err(SimError::IllegalAction("no living monsters to target"));
    }

    let index = combat
        .rng
        .card_random_rng
        .random_int((living.len() - 1) as i32) as usize;
    Ok(Some(living[index]))
}

fn potion_multiplier(run: &RunState) -> i32 {
    if run.relics.contains(&crate::Relic::SacredBark) {
        2
    } else {
        1
    }
}

fn checked_potion_stat_gain(current: i32, base_amount: i32, multiplier: i32) -> SimResult<i32> {
    base_amount
        .checked_mul(multiplier)
        .and_then(|amount| current.checked_add(amount))
        .ok_or(SimError::InvalidState(
            "combat potion stat gain overflows i32",
        ))
}

fn blood_potion_heal(max_hp: i32, multiplier: i32) -> SimResult<i32> {
    let heal =
        i64::from(max_hp) * i64::from(BLOOD_POTION_HEAL_PERCENT) * i64::from(multiplier) / 100;
    i32::try_from(heal).map_err(|_| SimError::InvalidState("Blood Potion heal exceeds i32"))
}

#[cfg(any(test, feature = "test-fixtures"))]
pub fn apply_potion_action(run: &RunState, action: RunAction) -> SimResult<RunState> {
    validate_potion_action(run, action)?;
    apply_validated_potion_action_owned(run.clone(), action)
}

pub(crate) fn apply_validated_potion_action_owned(
    mut next: RunState,
    action: RunAction,
) -> SimResult<RunState> {
    next.provision_combat_card_rng();
    match action {
        RunAction::UsePotion { slot, target } => {
            let potion = next.take_potion_slot(slot)?;
            if let (Some(target_id), Some(combat)) = (target, next.combat.as_mut()) {
                // PotionPopUp.updateTargetMode updates flipHorizontal for
                // Surrounded before potion.use(target).
                crate::combat::transition::update_surrounded_facing_for_target(combat, target_id);
            }
            let multiplier = potion_multiplier(&next);
            let mut victory_healing_applied = false;
            let mut defer_potion_use_relics = false;
            match potion {
                Potion::Fire => {
                    defer_potion_use_relics = true;
                    let target = target.expect("validated fire potion target");
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::DealFirePotionDamage {
                            target,
                            amount: FIRE_POTION_DAMAGE * multiplier,
                        },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                    victory_healing_applied = combat.phase == CombatPhase::Won;
                }
                Potion::Block => {
                    defer_potion_use_relics = true;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let amount = checked_potion_stat_gain(0, BLOCK_POTION_BLOCK, multiplier)?;
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::GainBlockFromPotion { amount },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::Fear => {
                    defer_potion_use_relics = true;
                    let target = target.expect("validated fear potion target");
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::ApplyMonsterVulnerableFromPotion {
                            target,
                            amount: FEAR_POTION_VULNERABLE * multiplier,
                        },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::Blood => {
                    if let Some(combat) = next.combat.as_mut() {
                        defer_potion_use_relics = true;
                        let heal = blood_potion_heal(combat.player.max_hp, multiplier)?;
                        let actions =
                            std::collections::VecDeque::from([crate::InternalAction::HealPlayer {
                                amount: heal,
                            }]);
                        if queue_combat_potion_actions(combat, actions)? {
                            next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                        }
                    } else {
                        let heal = blood_potion_heal(next.max_hp, multiplier)?;
                        next.heal_player(heal)?;
                    }
                }
                Potion::Ancient => {
                    defer_potion_use_relics = true;
                    let amount = checked_potion_stat_gain(0, ANCIENT_POTION_ARTIFACT, multiplier)?;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    // AncientPotion.use addToBots ApplyPowerAction. Its Artifact
                    // cannot reject earlier queued losses before it is applied.
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::GainArtifactFromPotion { amount },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::HeartOfIron => {
                    defer_potion_use_relics = true;
                    let amount =
                        checked_potion_stat_gain(0, HEART_OF_IRON_METALLICIZE, multiplier)?;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::GainMetallicizeFromPotion { amount },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::Cultist => {
                    defer_potion_use_relics = true;
                    let amount = checked_potion_stat_gain(0, CULTIST_POTION_RITUAL, multiplier)?;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::GainRitualFromPotion { amount },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::Dexterity => {
                    defer_potion_use_relics = true;
                    let amount =
                        checked_potion_stat_gain(0, DEXTERITY_POTION_DEXTERITY, multiplier)?;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::GainDexterityFromPotion { amount },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::Energy => {
                    defer_potion_use_relics = true;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::GainEnergyFromPotion {
                            amount: ENERGY_POTION_ENERGY * multiplier,
                        },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::EssenceOfSteel => {
                    defer_potion_use_relics = true;
                    let amount =
                        checked_potion_stat_gain(0, ESSENCE_OF_STEEL_PLATED_ARMOR, multiplier)?;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::GainPlatedArmorFromPotion { amount },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::Explosive => {
                    defer_potion_use_relics = true;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::DealExplosivePotionDamage {
                            amount: EXPLOSIVE_POTION_DAMAGE * multiplier,
                        },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                    victory_healing_applied = combat.phase == CombatPhase::Won;
                }
                Potion::LiquidBronze => {
                    defer_potion_use_relics = true;
                    let amount = checked_potion_stat_gain(0, LIQUID_BRONZE_THORNS, multiplier)?;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::GainThornsFromPotion { amount },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::Regen => {
                    defer_potion_use_relics = true;
                    let amount = checked_potion_stat_gain(0, REGEN_POTION_REGEN, multiplier)?;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::GainRegenFromPotion { amount },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::Strength => {
                    defer_potion_use_relics = true;
                    let amount = checked_potion_stat_gain(0, STRENGTH_POTION_STRENGTH, multiplier)?;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::GainStrengthFromPotion { amount },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::Flex => {
                    defer_potion_use_relics = true;
                    let amount =
                        checked_potion_stat_gain(0, FLEX_POTION_TEMP_STRENGTH, multiplier)?;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::GainStrengthFromPotion { amount },
                        crate::InternalAction::ApplyStrengthLossFromFlexPotion { amount },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::Speed => {
                    defer_potion_use_relics = true;
                    let amount =
                        checked_potion_stat_gain(0, SPEED_POTION_TEMP_DEXTERITY, multiplier)?;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    // SpeedPotion.use queues positive Dexterity, then DexLoss.
                    // Both read live amounts at execution, before the onUse heal.
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::GainDexterityFromSpeedPotion { amount },
                        crate::InternalAction::ApplyDexLossFromSpeedPotion { amount },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::Swift | Potion::SneckoOil => {
                    defer_potion_use_relics = true;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let count = if potion == Potion::Swift {
                        SWIFT_POTION_DRAW
                    } else {
                        SNECKO_OIL_DRAW
                    } * multiplier as usize;
                    let mut actions =
                        std::collections::VecDeque::from([crate::InternalAction::DrawCards {
                            count,
                        }]);
                    if potion == Potion::SneckoOil {
                        actions.push_back(crate::InternalAction::RandomizeHandCostsForSneckoOil);
                    }
                    // Use the same queue with or without a screen: draw-time
                    // Confusion advances the live card RNG, while addToBot
                    // callbacks (Fire Breathing, Evolve) follow existing actions.
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::SmokeBomb => {
                    if matches!(
                        current_room_kind(&next),
                        Some(RoomKind::Combat | RoomKind::Elite)
                    ) {
                        // The target's normal room escape path constructs and
                        // then hides the ordinary gold reward. Its amount is
                        // not observable on the empty reward screen, but the
                        // treasureRng draw affects the next combat reward.
                        let mut treasure_rng = next.rng_for_stream(RunRngStream::Treasure);
                        if current_room_kind(&next) == Some(RoomKind::Elite) {
                            let _ = target_elite_combat_gold(&mut treasure_rng);
                        } else {
                            let _ = target_normal_combat_gold(&mut treasure_rng);
                        }
                        next.store_rng_counter(RunRngStream::Treasure, &treasure_rng);

                        // AbstractRoom.addPotionToRewards still performs the
                        // ordinary drop roll before Smoke Bomb hides the
                        // reward screen. A hit also selects a potion, even
                        // though that potion is never displayed. Smoke Bomb
                        // marks the room as smoked; it does not mark the
                        // monsters as escaped, so the source's normal 40%
                        // base chance still applies here.
                    }

                    if matches!(
                        current_room_kind(&next),
                        Some(RoomKind::Combat | RoomKind::Elite | RoomKind::Event)
                    ) {
                        let mut potion_rng = next.rng_for_stream(RunRngStream::Potion);
                        let reward_count = if current_room_kind(&next) == Some(RoomKind::Elite) {
                            2
                        } else {
                            1
                        };
                        let potion_count = next.potions.len();
                        let potion_capacity = next.potion_capacity();
                        let has_white_beast_statue = next.relics.contains(&Relic::WhiteBeastStatue);
                        let _hidden_potion_offer = target_potion_reward_offer(
                            &mut potion_rng,
                            &mut next.potion_chance,
                            reward_count,
                            potion_count,
                            potion_capacity,
                            has_white_beast_statue,
                        )?;
                        next.store_rng_counter(RunRngStream::Potion, &potion_rng);
                    }
                    let mut combat = next
                        .combat
                        .as_ref()
                        .expect("validated combat state")
                        .clone();
                    combat.phase = CombatPhase::Won;
                    apply_burning_blood(&mut combat)?;
                    next.combat = Some(combat);
                    next.leave_combat()?;
                    next.pending_event_combat_gold_offer = 0;
                    next.pending_event_combat_gold_bonus = 0;
                    next.pending_event_combat_elite_gold = false;
                    next.pending_event_combat_relic_offer = None;
                    // AbstractRoom.update calls combatRewardScreen.openCombat(TEXT[1], true)
                    // when `this.smoked` is true, publishing an empty COMBAT_REWARD screen
                    // whose PROCEED opens the completed-room map.
                    next.reward = Some(crate::RewardScreen {
                        continuation: crate::RewardContinuation::None,
                        choices: Vec::new(),
                        queued_card_rewards: Vec::new(),
                        gold_offer: 0,
                        stolen_gold_offer: 0,
                        potion_offer: None,
                        potion_offers: Vec::new(),
                        relic_offer: None,
                        pending_relic_offer: None,
                        queued_relic_offers: Vec::new(),
                        boss_relic_choices: Vec::new(),
                        card_reward_flow: crate::run::CardRewardFlow::None,
                    });
                    next.phase = RunPhase::Reward;
                }
                Potion::Elixir => {
                    defer_potion_use_relics = true;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    queue_potion_hand_selection(
                        combat,
                        crate::InternalAction::OpenElixirSelection,
                    )?;
                }
                Potion::BlessingOfTheForge => {
                    defer_potion_use_relics = true;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::UpgradeHandCardsFromPotion,
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::Duplication => {
                    defer_potion_use_relics = true;
                    let amount = checked_potion_stat_gain(0, 1, multiplier)?;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::GainDuplicationFromPotion { amount },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::DistilledChaos => {
                    defer_potion_use_relics = true;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    // Constructors consume their target draws up front. The
                    // ordinary action lane extracts all tops into limbo before
                    // the card lane resolves any of them; a selector parks the
                    // remaining card items, never staging them into live hand.
                    let actions = (0..3 * multiplier)
                        .map(|_| {
                            distilled_chaos_target(combat, TargetRequirement::Enemy).map(|target| {
                                crate::InternalAction::PlayTopDrawCard {
                                    target,
                                    exhaust_played_card: false,
                                    random_living_target: false,
                                }
                            })
                        })
                        .collect::<SimResult<std::collections::VecDeque<_>>>()?;
                    queue_combat_potion_actions(combat, actions)?;
                    // The shared transition owns its terminal Burning Blood.
                    victory_healing_applied = combat.phase == CombatPhase::Won;
                    // Unlike deferred stat potions, these constructor draws
                    // already occurred at use, even if a screen parks actions.
                    next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                }
                Potion::LiquidMemories => {
                    defer_potion_use_relics = true;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::OpenLiquidMemoriesSelection {
                            max_choices: multiplier as usize,
                        },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::Weak => {
                    defer_potion_use_relics = true;
                    let target = target.expect("validated weak potion target");
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::ApplyMonsterWeakFromPotion {
                            target,
                            amount: WEAK_POTION_WEAK * multiplier,
                        },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                Potion::FruitJuice => {
                    let max_hp = FRUIT_JUICE_MAX_HP * multiplier;
                    next.gain_max_hp(max_hp)?;
                }
                Potion::GamblersBrew => {
                    defer_potion_use_relics = true;
                    let combat = next.combat.as_mut().expect("validated combat state");
                    queue_potion_hand_selection(
                        combat,
                        crate::InternalAction::OpenGamblersBrewSelection,
                    )?;
                }
                Potion::EntropicBrew => {
                    // EntropicBrew.use() queues ObtainPotionAction (combat) or
                    // ObtainPotionEffect in effectsQueue (non-combat), both of
                    // which execute after TopPanel.destroyPotion(slot) frees
                    // Entropic Brew's own belt slot.
                    let mut rng = crate::rng::StsRng::with_counter(
                        next.potion_rng_seed as i64,
                        next.potion_rng_counter,
                    );
                    if next.can_gain_potions() {
                        let capacity = next.potion_capacity();
                        let combat_fill = next.phase == RunPhase::Combat;
                        for _ in 0..capacity {
                            let potion = if combat_fill {
                                target_random_combat_potion(&mut rng)
                            } else {
                                target_random_potion(&mut rng)
                            };
                            if next.open_potion_slots() > 0 {
                                next.gain_potion(potion)
                                    .expect("open potion slot validated");
                            }
                        }
                    }
                    next.potion_rng_counter = rng.counter();
                }
                Potion::Attack | Potion::Skill | Potion::Colorless | Potion::Power => {
                    defer_potion_use_relics = true;
                    let reward_kind = match potion {
                        Potion::Attack => PotionCardRewardKind::Attack,
                        Potion::Skill => PotionCardRewardKind::Skill,
                        Potion::Colorless => PotionCardRewardKind::Colorless,
                        Potion::Power => PotionCardRewardKind::Power,
                        _ => unreachable!("matched discovery potion"),
                    };
                    let combat = next.combat.as_mut().expect("validated combat state");
                    let actions = std::collections::VecDeque::from([
                        crate::InternalAction::OpenPotionCardReward { reward_kind },
                    ]);
                    if queue_combat_potion_actions(combat, actions)? {
                        next.card_random_rng_counter = combat.rng.card_random_rng.counter();
                    }
                }
                _ => {
                    return Err(SimError::IllegalAction(
                        "potion mechanics are not implemented",
                    ));
                }
            }
            if defer_potion_use_relics {
                // Any queued combat potion that resolved immediately through
                // `process_internal_queue` already ran `settle_combat_end_from_current_hp`
                // (including Burning Blood / Black Blood / Meat on the Bone).
                victory_healing_applied = next
                    .combat
                    .as_ref()
                    .is_some_and(|combat| combat.phase == CombatPhase::Won);
            } else if let Some(combat) = next.combat.as_mut() {
                crate::relic::apply_potion_use_relics_to_combat(combat)?;
            } else {
                let max_hp = next.max_hp;
                let relics = next.relics.clone();
                crate::relic::apply_potion_use_relics_to_run_hp(&mut next.hp, max_hp, &relics);
            }
            if next.phase == RunPhase::Combat {
                if let Some(rng) = next.combat.as_ref().and_then(|c| c.run_card_rng.as_ref()) {
                    next.card_rng_counter = rng.counter();
                }
            }
            let won = next
                .combat
                .as_ref()
                .map(|combat| combat.phase == CombatPhase::Won)
                .unwrap_or(false);
            if won {
                if let Some(combat) = next.combat.as_mut() {
                    combat.clear_decisions_on_combat_end();
                }
                if !victory_healing_applied {
                    if let Some(combat) = next.combat.as_mut() {
                        apply_burning_blood(combat)?;
                    }
                }
                enter_combat_reward_for_current_room(&mut next)?;
            }
        }
        RunAction::DiscardPotion { slot } => {
            next.take_potion_slot(slot)?;
        }
        _ => unreachable!("validated potion action"),
    }

    Ok(next)
}

fn enter_combat_reward_for_current_room(run: &mut RunState) -> SimResult<()> {
    match current_room_kind(run) {
        Some(RoomKind::Boss) if run.current_act == 3 => enter_final_boss_victory(run),
        Some(RoomKind::Boss) => super::reward::enter_boss_combat_reward_screen(run),
        Some(RoomKind::Elite) => super::reward::enter_elite_combat_reward_screen(run),
        _ => super::reward::enter_reward_screen(run),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        apply_combat_action_on_run, apply_run_action,
        combat::DiscardSelectState,
        content::cards::{
            BASH_ID, BURNING_PACT_ID, BURN_ID, CLASH_ID, CLEAVE_ID, DARK_EMBRACE_ID, DAZED_ID,
            DEFEND_R_ID, DOUBLE_TAP_ID, EXHUME_ID, HEADBUTT_ID, HEADBUTT_PLUS_ID, PARASITE_ID,
            PURITY_ID, STRIKE_R_ID, WARCRY_ID,
        },
        content::monsters::{monster_state, WRITHING_MASS_A0},
        content::shop_pool::ironclad_combat_discovery_pool,
        legal_run_decision_actions,
        rng::StsRng,
        CombatAction, MonsterIntent,
    };

    #[test]
    fn lethal_explosive_potion_clears_open_discard_select_instead_of_stale_won_decision() {
        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::Explosive];
        run.empty_potion_slots = vec![1, 2];
        let monster_id;
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.monsters.truncate(1);
            combat.monsters[0].hp = 5;
            combat.monsters[0].alive = true;
            monster_id = combat.monsters[0].id;
            combat.piles.discard_pile = vec![CardInstance::new(CardId::new(20), STRIKE_R_ID)];
            combat.decision = Some(CombatDecisionState::DiscardSelect {
                state: DiscardSelectState {
                    purpose: DiscardSelectPurpose::HeadbuttPutOnDraw,
                    source_card_id: Some(CardId::new(1)),
                    source_card: None,
                    source_card_force_exhaust: false,
                    selected_discard_indices: Vec::new(),
                    max_choices: 1,
                    selected_discard_index: None,
                    pending_actions: Default::default(),
                },
            });
        }

        let queued = apply_run_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: Some(monster_id),
            },
        )
        .expect("lethal explosive potion queues behind an open Headbutt select");
        queued
            .validate()
            .expect("queued potion keeps open Headbutt select valid");
        assert_eq!(queued.phase, crate::RunPhase::Combat);
        assert_eq!(
            queued.combat.as_ref().expect("combat").monsters[0].hp,
            5,
            "ExplosivePotion DamageAction waits behind the open DiscardSelect"
        );

        let next = apply_discard_select_choice(&queued, 0)
            .expect("confirming Headbutt drains the queued lethal Explosive Potion");
        next.validate()
            .expect("potion victory does not keep a stale combat select");
        assert_ne!(next.phase, crate::RunPhase::Combat);
    }

    fn headbutt_selection_run(
        content_id: crate::ContentId,
        monster_hp: i32,
        double_tap: bool,
    ) -> RunState {
        // Target Headbutt.use queues DamageAction, then
        // DiscardPileToTopOfDeckAction; the selection must finish before the
        // existing combat-end queue hands off to run rewards. Double Tap's
        // queued copy executes only after the original grid closes.
        let mut run = RunState::combat_fixture_with_relics(vec![Relic::BurningBlood]);
        let target;
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.hp = 60;
            combat.player.max_hp = 80;
            combat.player.energy = 2;
            combat.piles.hand = vec![CardInstance::new(CardId::new(1), content_id)];
            if double_tap {
                combat
                    .piles
                    .hand
                    .push(CardInstance::new(CardId::new(4), DOUBLE_TAP_ID));
            }
            combat.piles.draw_pile.clear();
            combat.piles.discard_pile = vec![
                CardInstance::new(CardId::new(2), STRIKE_R_ID),
                CardInstance::new(CardId::new(3), DEFEND_R_ID),
            ];
            combat.monsters.truncate(1);
            combat.monsters[0].hp = monster_hp;
            combat.monsters[0].alive = true;
            target = combat.monsters[0].id;
        }
        if double_tap {
            run = apply_combat_action_on_run(
                &run,
                CombatAction::PlayCard {
                    card_id: CardId::new(4),
                    target: None,
                },
            )
            .expect("Double Tap queues a copy behind the original selection");
        }
        let selecting = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: Some(target),
            },
        )
        .expect("Headbutt opens a discard choice");
        assert_eq!(selecting.phase, RunPhase::Combat);
        assert!(selecting
            .combat
            .as_ref()
            .and_then(CombatState::discard_select)
            .is_some());
        selecting
    }

    #[test]
    fn lethal_headbutt_choice_opens_rewards_once_for_base_and_upgrade() {
        for content_id in [HEADBUTT_ID, HEADBUTT_PLUS_ID] {
            let selecting = headbutt_selection_run(content_id, 13, true);
            let restored: RunState = serde_json::from_str(
                &serde_json::to_string(&selecting).expect("serialize selection"),
            )
            .expect("restore selection");
            let action = RunAction::ChooseDiscardSelect { index: 1 };
            let next = apply_run_action(&selecting, action).expect("choose discard card");
            assert_eq!(next.phase, RunPhase::Reward);
            assert!(next.reward.is_some());
            assert!(next.combat.is_none());
            assert_eq!(next.hp, 66, "Burning Blood heals only once");
            assert!(!legal_run_decision_actions(&next)
                .expect("reward actions")
                .is_empty());
            next.validate().expect("valid reward state");
            assert_eq!(next, apply_run_action(&restored, action).expect("repeat"));
            assert_eq!(
                next,
                apply_discard_select_choice(&selecting, 1).expect("direct selection API"),
            );
        }
    }

    #[test]
    fn exhume_pick_whose_source_exhaust_wins_combat_opens_rewards() {
        // Exhume.use queues ExhumeAction; its UseCardAction then exhausts
        // Exhume, and CharonsAshes.onExhaust's DamageAllEnemiesAction can kill
        // the last monster after the single grid pick closes the selection.
        use crate::relic::CHARONS_ASHES_DAMAGE;
        let mut run = RunState::combat_fixture_with_relics(vec![Relic::CharonsAshes]);
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 1;
            combat.piles.hand = vec![CardInstance::new(CardId::new(1), EXHUME_ID)];
            combat.piles.draw_pile.clear();
            combat.piles.discard_pile.clear();
            combat.piles.exhaust_pile = vec![
                CardInstance::new(CardId::new(2), STRIKE_R_ID),
                CardInstance::new(CardId::new(3), DEFEND_R_ID),
            ];
            combat.monsters.truncate(1);
            combat.monsters[0].hp = CHARONS_ASHES_DAMAGE;
            combat.monsters[0].alive = true;
        }
        let selecting = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            },
        )
        .expect("Exhume opens its exhaust-pile grid");
        assert!(selecting
            .combat
            .as_ref()
            .and_then(CombatState::exhaust_select)
            .is_some());

        let next = apply_run_action(&selecting, RunAction::ChooseExhaustSelect { index: 0 })
            .expect("pick a card to exhume");
        assert_eq!(next.phase, RunPhase::Reward);
        assert!(next.combat.is_none());
        assert!(!legal_run_decision_actions(&next)
            .expect("reward actions")
            .is_empty());
        next.validate().expect("valid reward state");
    }

    #[test]
    fn lethal_headbutt_explicit_confirm_opens_rewards() {
        let mut selecting = headbutt_selection_run(HEADBUTT_ID, 13, true);
        choose_discard_select(selecting.combat.as_mut().expect("combat"), 1)
            .expect("select without auto-confirm");
        let next = apply_discard_select_confirm(&selecting).expect("confirm");
        assert_eq!(next.phase, RunPhase::Reward);
        assert!(next.combat.is_none());
        assert_eq!(next.hp, 66);
        next.validate().expect("valid reward state");
    }

    #[test]
    fn nonlethal_headbutt_choice_keeps_combat_and_selected_card_on_top() {
        let selecting = headbutt_selection_run(HEADBUTT_ID, 40, false);
        let next = apply_run_action(&selecting, RunAction::ChooseDiscardSelect { index: 1 })
            .expect("choose discard card");
        assert_eq!(next.phase, RunPhase::Combat);
        assert!(next.reward.is_none());
        let combat = next.combat.as_ref().expect("active combat");
        assert!(combat.discard_select().is_none());
        assert_eq!(
            combat.piles.draw_pile.last().expect("draw top").id,
            CardId::new(3)
        );
        assert_eq!(combat.player.hp, 60);
        next.validate().expect("valid combat");
    }

    #[test]
    fn burning_pact_confirm_enters_reward_when_feel_no_pain_juggernaut_kills_last() {
        // 15ab4cc step 1102: exhaust Burn under FNP queues Juggernaut damage that
        // kills the last Darkling during CONFIRM; run must open combat reward.
        let mut run = RunState::combat_fixture();
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 2;
            combat.player.powers.feel_no_pain = 3;
            combat.player.powers.juggernaut = 5;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), BURNING_PACT_ID),
                CardInstance::new(CardId::new(2), BURN_ID),
                CardInstance::new(CardId::new(3), STRIKE_R_ID),
            ];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(4), DEFEND_R_ID),
                CardInstance::new(CardId::new(5), STRIKE_R_ID),
            ];
            combat.piles.discard_pile.clear();
            combat.monsters.truncate(1);
            combat.monsters[0].hp = 3;
            combat.monsters[0].alive = true;
        }

        let after_play = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            },
        )
        .expect("Burning Pact opens exhaust select");
        assert!(after_play
            .combat
            .as_ref()
            .and_then(|c| c.exhaust_select())
            .is_some());

        let after_choose =
            apply_run_action(&after_play, RunAction::ChooseExhaustSelect { index: 0 })
                .expect("select Burn");
        let after_confirm = apply_run_action(&after_choose, RunAction::ConfirmExhaustSelect)
            .expect("confirm Burning Pact");

        assert_eq!(
            after_confirm.phase,
            RunPhase::Reward,
            "lethal Juggernaut from FNP block on exhaust select CONFIRM must open rewards"
        );
        assert!(after_confirm.reward.is_some());
    }

    #[test]
    fn nilry_choose_enters_reward_when_metallicize_juggernaut_kills_last() {
        // Closing CodexAction continues end-turn powers. Metallicize's
        // Juggernaut hit can empty the field; the run must open combat rewards
        // the same way PlayCard / exhaust CONFIRM do (FIDL00108 step 1621).
        let mut run = RunState::combat_fixture_with_relics(vec![crate::relic::Relic::NilrysCodex]);
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.powers.metallicize = 3;
            combat.player.powers.juggernaut = 5;
            combat.piles.hand = vec![CardInstance::new(CardId::new(1), STRIKE_R_ID)];
            combat.piles.draw_pile = (10..20)
                .map(|id| CardInstance::new(CardId::new(id), STRIKE_R_ID))
                .collect();
            combat.monsters.truncate(1);
            combat.monsters[0].hp = 5;
            combat.monsters[0].block = 0;
            combat.monsters[0].alive = true;
        }

        let paused = apply_combat_action_on_run(&run, CombatAction::EndTurn)
            .expect("Nilry pauses at Codex offer");
        assert!(matches!(
            paused
                .combat
                .as_ref()
                .and_then(|combat| combat.decision.as_ref()),
            Some(CombatDecisionState::NilrysCodexCardReward { .. })
        ));

        let after_choose =
            apply_run_action(&paused, RunAction::ChooseCombatCardReward { index: 0 })
                .expect("Codex choose resumes end-turn");
        assert_eq!(
            after_choose.phase,
            RunPhase::Reward,
            "lethal Juggernaut from Metallicize on Codex close must open rewards"
        );
        assert!(after_choose.reward.is_some());
    }

    #[test]
    fn nilry_choose_and_skip_settle_writhing_mass_parasite_on_resume() {
        let mut run = RunState::combat_fixture_with_relics(vec![
            crate::relic::Relic::NilrysCodex,
            crate::relic::Relic::CeramicFish,
        ]);
        let starting_deck_len = run.deck.len();
        let starting_gold = run.gold;
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.piles.hand = vec![CardInstance::new(CardId::new(1), STRIKE_R_ID)];
            combat.piles.draw_pile = (10..20)
                .map(|id| CardInstance::new(CardId::new(id), STRIKE_R_ID))
                .collect();
            let mut mass = monster_state(&WRITHING_MASS_A0, crate::MonsterId::new(1));
            mass.intent = MonsterIntent::ApplyPlayerFrailAndWeak { frail: 2, weak: 2 };
            combat.monsters = vec![mass];
        }

        let paused = apply_combat_action_on_run(&run, CombatAction::EndTurn)
            .expect("Nilry pauses before Writhing Mass turn");
        assert_eq!(paused.deck.len(), starting_deck_len);

        for resumed in [
            apply_run_action(&paused, RunAction::ChooseCombatCardReward { index: 0 })
                .expect("Codex choose resumes Mega Debuff"),
            apply_run_action(&paused, RunAction::SkipCombatCardReward)
                .expect("Codex skip resumes Mega Debuff"),
        ] {
            assert_eq!(resumed.deck.len(), starting_deck_len + 1);
            assert_eq!(
                resumed.gold,
                starting_gold + crate::relic::CERAMIC_FISH_GOLD
            );
            assert_eq!(
                resumed
                    .deck
                    .iter()
                    .filter(|card| card.content_id == PARASITE_ID)
                    .count(),
                1
            );
            let combat = resumed.combat.as_ref().expect("combat continues");
            assert!(!combat.writhing_mass_mega_debuff_triggered);
            assert!(resumed.pending_combat_obtain_cards.is_empty());
        }
    }

    #[test]
    fn nilry_skip_persists_lizard_tail_consumed_during_resumed_monster_turn() {
        let mut run = RunState::combat_fixture_with_relics(vec![
            crate::relic::Relic::NilrysCodex,
            crate::relic::Relic::LizardTail,
        ]);
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.hp = 1;
            combat.player.max_hp = 100;
            combat.piles.hand = vec![CardInstance::new(CardId::new(1), STRIKE_R_ID)];
            combat.piles.draw_pile = (10..20)
                .map(|id| CardInstance::new(CardId::new(id), STRIKE_R_ID))
                .collect();
            combat.monsters.truncate(1);
            combat.monsters[0].intent = MonsterIntent::Attack { damage: 20 };
        }
        run.hp = 1;
        run.max_hp = 100;

        let paused = apply_combat_action_on_run(&run, CombatAction::EndTurn)
            .expect("Nilry pauses before lethal monster turn");
        let resumed = apply_run_action(&paused, RunAction::SkipCombatCardReward)
            .expect("Codex skip resumes through Lizard Tail");

        assert!(resumed.lizard_tail_used);
        let combat = resumed
            .combat
            .as_ref()
            .expect("Lizard Tail keeps combat active");
        assert!(combat.player.hp > 0);
        assert!(combat.lizard_tail_used);
    }

    #[test]
    fn exhaust_confirm_act_three_boss_enters_victory_not_reward() {
        let mut run = RunState::combat_fixture();
        run.current_act = 3;
        run.current_floor = 50;
        run.current_room_override = Some(RoomKind::Boss);
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.phase = CombatPhase::Won;
            for monster in &mut combat.monsters {
                monster.hp = 0;
                monster.alive = false;
            }
        }

        enter_combat_reward_for_current_room(&mut run).expect("Act 3 boss win from select CONFIRM");

        assert_eq!(run.phase, RunPhase::Victory);
        assert!(run.reward.is_none());
        assert!(run.combat.is_none());
    }

    #[test]
    fn burning_pact_dead_branch_precedes_dark_embrace_draw() {
        let mut run = RunState::combat_fixture_with_relics(vec![Relic::DeadBranch]);
        let initial_card_random_counter = run.card_random_rng_counter;
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.player.powers.dark_embrace = 1;
        combat.piles.hand = vec![
            CardInstance::new(CardId::new(1), BURNING_PACT_ID),
            CardInstance::new(CardId::new(2), BASH_ID),
            CardInstance::new(CardId::new(3), DEFEND_R_ID),
        ];
        // CommunicationMod exposes the bottom-first draw-pile order. Burning
        // Pact draws ids 6 and 5; Dark Embrace then draws id 4. Dead Branch's
        // MakeTempCardInHand action must settle between those draw actions.
        combat.piles.draw_pile = vec![
            CardInstance::new(CardId::new(4), STRIKE_R_ID),
            CardInstance::new(CardId::new(5), STRIKE_R_ID),
            CardInstance::new(CardId::new(6), CLASH_ID),
        ];
        combat.piles.discard_pile.clear();
        combat.piles.exhaust_pile.clear();

        let after_play = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            },
        )
        .expect("Burning Pact opens exhaust select");
        let after_choose =
            apply_run_action(&after_play, RunAction::ChooseExhaustSelect { index: 0 })
                .expect("select Bash");
        let after_confirm = apply_run_action(&after_choose, RunAction::ConfirmExhaustSelect)
            .expect("confirm Burning Pact");
        let combat = after_confirm.combat.expect("combat remains open");
        let hand_ids: Vec<_> = combat.piles.hand.iter().map(|card| card.id).collect();
        assert_eq!(
            hand_ids[0..3],
            [CardId::new(3), CardId::new(6), CardId::new(5)]
        );
        assert_eq!(hand_ids[4], CardId::new(4));
        assert_eq!(hand_ids[3], CardId::new(7));
        assert!(combat.piles.hand[3].combat_only);
        assert_eq!(
            after_confirm.card_random_rng_counter,
            initial_card_random_counter + 1
        );
    }

    #[test]
    fn warcry_hex_dead_branch_uses_combat_rng_after_dazed_insert() {
        // FIDL01442: Warcry CONFIRM puts the selected card on draw, Hex inserts
        // Dazed, then Dead Branch rolls into hand on the same cardRandomRng.
        let mut run = RunState::combat_fixture_with_relics(vec![Relic::DeadBranch]);
        {
            let combat = run.combat.as_mut().expect("combat fixture");
            combat.player.powers.hex = 1;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), WARCRY_ID),
                CardInstance::new(CardId::new(2), STRIKE_R_ID),
                CardInstance::new(CardId::new(3), DEFEND_R_ID),
            ];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(4), BASH_ID),
                CardInstance::new(CardId::new(5), CLEAVE_ID),
                CardInstance::new(CardId::new(6), DEFEND_R_ID),
            ];
            combat.piles.discard_pile.clear();
            combat.piles.exhaust_pile.clear();
        }

        let after_play = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            },
        )
        .expect("Warcry should open its hand-select screen");
        let after_choose = apply_run_action(&after_play, RunAction::ChooseHandSelect { index: 0 })
            .expect("select Strike");

        let combat = after_choose.combat.as_ref().expect("combat remains open");
        let mut expected_rng = combat.rng.card_random_rng.clone();
        let mut expected_draw = combat
            .piles
            .draw_pile
            .iter()
            .map(|card| card.content_id)
            .collect::<Vec<_>>();
        expected_draw.push(STRIKE_R_ID);
        let generated_index = expected_rng.random_int((expected_draw.len() - 1) as i32) as usize;
        expected_draw.insert(generated_index, DAZED_ID);
        let pool = ironclad_combat_discovery_pool();
        let dead_branch_id = pool[expected_rng.random_int((pool.len() - 1) as i32) as usize];

        let after_confirm = apply_run_action(&after_choose, RunAction::ConfirmHandSelect)
            .expect("confirm Warcry selection");
        let combat = after_confirm.combat.expect("combat remains open");

        assert_eq!(
            combat
                .piles
                .draw_pile
                .iter()
                .map(|card| card.content_id)
                .collect::<Vec<_>>(),
            expected_draw
        );
        assert_eq!(
            combat.piles.hand.last().map(|card| card.content_id),
            Some(dead_branch_id)
        );
        assert_ne!(
            dead_branch_id,
            pool[after_choose
                .combat
                .as_ref()
                .expect("pre-confirm combat")
                .rng
                .card_random_rng
                .clone()
                .random_int((pool.len() - 1) as i32) as usize],
            "Dead Branch must not reuse the pre-Hex cardRandomRng counter"
        );
    }

    #[derive(Debug, Clone, Copy)]
    enum PotionStatDestination {
        Block,
        Artifact,
        Metallicize,
        Ritual,
        Dexterity,
        PlatedArmor,
        Thorns,
        Regen,
        Strength,
        TempStrength,
        SpeedDexterity,
        SpeedTempDexterity,
        DuplicationStacks,
    }

    #[derive(Debug, Clone, Copy)]
    enum MonsterDebuffDestination {
        Weak,
        Vulnerable,
    }

    #[test]
    fn monster_debuff_potion_overflow_preserves_run_and_potion_slot() {
        let cases = [
            (
                Potion::Weak,
                MonsterDebuffDestination::Weak,
                SimError::InvalidState("monster Weak application overflows i32"),
            ),
            (
                Potion::Fear,
                MonsterDebuffDestination::Vulnerable,
                SimError::InvalidState("monster Vulnerable application overflows i32"),
            ),
        ];

        for (potion, destination, expected_error) in cases {
            let mut run = RunState::combat_fixture();
            run.potions = vec![potion];
            run.empty_potion_slots = vec![1, 2];
            let monster = run
                .combat
                .as_mut()
                .expect("combat fixture")
                .monsters
                .first_mut()
                .expect("combat fixture monster");
            let target = monster.id;
            match destination {
                MonsterDebuffDestination::Weak => monster.powers.weak = i32::MAX,
                MonsterDebuffDestination::Vulnerable => {
                    monster.powers.vulnerable = i32::MAX;
                }
            }
            let before = run.clone();

            assert_eq!(
                apply_potion_action(
                    &run,
                    RunAction::UsePotion {
                        slot: 0,
                        target: Some(target),
                    },
                ),
                Err(expected_error),
                "{potion:?} {destination:?}"
            );
            assert_eq!(run, before, "{potion:?} {destination:?}");
            assert_eq!(run.potion_at_slot(0), Some(potion));
        }
    }

    #[test]
    fn combat_potion_stat_overflow_leaves_exact_input_state() {
        let cases = [
            (Potion::Block, PotionStatDestination::Block),
            (Potion::Ancient, PotionStatDestination::Artifact),
            (Potion::HeartOfIron, PotionStatDestination::Metallicize),
            (Potion::Cultist, PotionStatDestination::Ritual),
            (Potion::Dexterity, PotionStatDestination::Dexterity),
            (Potion::EssenceOfSteel, PotionStatDestination::PlatedArmor),
            (Potion::LiquidBronze, PotionStatDestination::Thorns),
            (Potion::Regen, PotionStatDestination::Regen),
            (Potion::Strength, PotionStatDestination::Strength),
            (Potion::Flex, PotionStatDestination::TempStrength),
            (Potion::Speed, PotionStatDestination::SpeedDexterity),
            (Potion::Speed, PotionStatDestination::SpeedTempDexterity),
            (
                Potion::Duplication,
                PotionStatDestination::DuplicationStacks,
            ),
        ];

        for (potion, destination) in cases {
            let mut run = RunState::combat_fixture();
            run.potions = vec![potion];
            run.empty_potion_slots = vec![1, 2];
            let combat = run.combat.as_mut().expect("combat fixture");
            match destination {
                PotionStatDestination::Block => combat.player.block = i32::MAX,
                PotionStatDestination::Artifact => combat.player.powers.artifact = i32::MAX,
                PotionStatDestination::Metallicize => {
                    combat.player.powers.metallicize = i32::MAX;
                }
                PotionStatDestination::Ritual => combat.player.powers.ritual = i32::MAX,
                PotionStatDestination::Dexterity | PotionStatDestination::SpeedDexterity => {
                    combat.player.powers.dexterity = i32::MAX;
                }
                PotionStatDestination::PlatedArmor => {
                    combat.player.powers.plated_armor = i32::MAX;
                }
                PotionStatDestination::Thorns => combat.player.powers.thorns = i32::MAX,
                PotionStatDestination::Regen => combat.player.powers.regen = i32::MAX,
                PotionStatDestination::Strength => combat.player.powers.strength = i32::MAX,
                PotionStatDestination::TempStrength => combat.player.temp_strength = i32::MAX,
                PotionStatDestination::SpeedTempDexterity => {
                    combat.player.temp_dexterity = i32::MAX;
                }
                PotionStatDestination::DuplicationStacks => {
                    combat.duplication_potion_stacks = i32::MAX;
                }
            }
            let before = run.clone();

            assert_eq!(
                apply_potion_action(
                    &run,
                    RunAction::UsePotion {
                        slot: 0,
                        target: None,
                    },
                ),
                Err(SimError::InvalidState(
                    "combat potion stat gain overflows i32"
                )),
                "{potion:?} {destination:?}"
            );
            assert_eq!(run, before, "{potion:?} {destination:?}");
        }
    }

    #[test]
    fn sacred_bark_doubles_checked_combat_potion_stats() {
        for potion in [
            Potion::Block,
            Potion::HeartOfIron,
            Potion::Speed,
            Potion::Duplication,
        ] {
            let mut run = RunState::combat_fixture();
            run.relics.push(crate::Relic::SacredBark);
            run.potions = vec![potion];
            run.empty_potion_slots = vec![1, 2];

            let next = apply_potion_action(
                &run,
                RunAction::UsePotion {
                    slot: 0,
                    target: None,
                },
            )
            .expect("checked Sacred Bark potion effect succeeds");
            let combat = next.combat.as_ref().expect("combat remains active");
            match potion {
                Potion::Block => assert_eq!(combat.player.block, BLOCK_POTION_BLOCK * 2),
                Potion::HeartOfIron => {
                    assert_eq!(
                        combat.player.powers.metallicize,
                        HEART_OF_IRON_METALLICIZE * 2
                    );
                }
                Potion::Speed => {
                    assert_eq!(
                        combat.player.powers.dexterity,
                        SPEED_POTION_TEMP_DEXTERITY * 2
                    );
                    assert_eq!(
                        combat.player.temp_dexterity,
                        SPEED_POTION_TEMP_DEXTERITY * 2
                    );
                }
                Potion::Duplication => assert_eq!(combat.duplication_potion_stacks, 2),
                _ => unreachable!("representative checked potion list"),
            }
        }
    }

    #[test]
    fn blood_potion_uses_wide_percentage_intermediate() {
        let mut run = RunState::combat_fixture();
        run.relics.push(crate::Relic::SacredBark);
        run.potions = vec![Potion::Blood];
        run.empty_potion_slots = vec![1, 2];
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.player.hp = 1;
        combat.player.max_hp = i32::MAX;

        let next = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("wide Blood Potion heal succeeds");

        assert_eq!(
            next.combat
                .as_ref()
                .expect("combat remains active")
                .player
                .hp,
            858_993_459
        );
    }

    #[test]
    fn full_belt_entropic_brew_frees_its_slot_before_refilling() {
        let mut run = RunState::map_fixture();
        run.potions = vec![Potion::Swift, Potion::Elixir, Potion::EntropicBrew];
        run.empty_potion_slots.clear();
        let starting_rng_counter = run.potion_rng_counter;

        let next = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 2,
                target: None,
            },
        )
        .expect("full-belt Entropic Brew frees its slot and refills");

        assert_eq!(next.potions.len(), next.potion_capacity());
        assert!(next.empty_potion_slots.is_empty());
        assert!(next.potion_rng_counter > starting_rng_counter);
    }

    #[test]
    fn resource_potion_overflow_fails_before_returning_partial_state() {
        let mut energy = RunState::combat_fixture();
        energy.potions = vec![Potion::Energy];
        energy.empty_potion_slots = vec![1, 2];
        energy
            .combat
            .as_mut()
            .expect("combat fixture")
            .player
            .energy = i32::MAX;
        assert_eq!(
            apply_potion_action(
                &energy,
                RunAction::UsePotion {
                    slot: 0,
                    target: None,
                },
            ),
            Err(SimError::InvalidState(
                "Energy Potion energy gain overflows i32"
            ))
        );
        assert_eq!(energy.potion_at_slot(0), Some(Potion::Energy));

        let mut fruit_juice = RunState::combat_fixture();
        fruit_juice.potions = vec![Potion::FruitJuice];
        fruit_juice.empty_potion_slots = vec![1, 2];
        fruit_juice.max_hp = i32::MAX;
        assert_eq!(
            apply_potion_action(
                &fruit_juice,
                RunAction::UsePotion {
                    slot: 0,
                    target: None,
                },
            ),
            Err(SimError::InvalidState("run integer addition overflows i32"))
        );
        assert_eq!(fruit_juice.potion_at_slot(0), Some(Potion::FruitJuice));

        let mut mirrored = RunState::combat_fixture();
        mirrored.potions = vec![Potion::FruitJuice];
        mirrored.empty_potion_slots = vec![1, 2];
        mirrored
            .combat
            .as_mut()
            .expect("combat fixture")
            .player
            .max_hp = i32::MAX;
        assert_eq!(
            apply_potion_action(
                &mirrored,
                RunAction::UsePotion {
                    slot: 0,
                    target: None,
                },
            ),
            Err(SimError::InvalidState("run integer addition overflows i32"))
        );
        assert_eq!(mirrored.potion_at_slot(0), Some(Potion::FruitJuice));
    }

    #[test]
    fn distilled_chaos_top_deck_combust_applies_its_end_turn_power() {
        use crate::content::cards::{COMBUST_ID, DEFEND_R_ID, STRIKE_R_ID};

        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::DistilledChaos];
        run.empty_potion_slots = vec![1, 2];
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.piles.draw_pile = vec![
            CardInstance::new(CardId::new(101), DEFEND_R_ID),
            CardInstance::new(CardId::new(102), STRIKE_R_ID),
            CardInstance::new(CardId::new(103), COMBUST_ID),
        ];

        let next = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Distilled Chaos resolves top three cards");
        let mut combat = next.combat.expect("combat remains open");

        assert_eq!(combat.player.powers.combust, 1);
        assert_eq!(combat.player.powers.combust_damage, 5);
        let player_hp = combat.player.hp;
        let monster_hp = combat.monsters[0].hp;
        crate::combat::turn_powers::apply_end_of_player_turn_powers(&mut combat)
            .expect("end-turn powers resolve");
        assert_eq!(combat.player.hp, player_hp - 1);
        assert_eq!(combat.monsters[0].hp, monster_hp - 5);
    }

    #[test]
    fn distilled_chaos_killing_last_monster_applies_victory_heal_once() {
        use crate::content::cards::STRIKE_R_ID;
        use crate::content::character::BURNING_BLOOD_HEAL_AMOUNT;

        let mut run = RunState::combat_fixture_with_relics(vec![crate::relic::Relic::BurningBlood]);
        run.potions = vec![Potion::DistilledChaos];
        run.empty_potion_slots = vec![1, 2];
        let before_hp;
        {
            let combat = run.combat.as_mut().expect("combat fixture");
            combat.player.hp -= 10;
            before_hp = combat.player.hp;
            for monster in &mut combat.monsters {
                monster.alive = false;
                monster.hp = 0;
            }
            combat.monsters[0].alive = true;
            combat.monsters[0].hp = 1;
            combat.piles.draw_pile = vec![CardInstance::new(CardId::new(101), STRIKE_R_ID)];
        }
        run.hp = before_hp;
        let expected_hp = before_hp + BURNING_BLOOD_HEAL_AMOUNT;

        let next = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Distilled Chaos kills the last monster");

        assert_eq!(next.phase, RunPhase::Reward);
        assert_eq!(next.hp, expected_hp);
        assert!(next.combat.is_none());
    }

    #[test]
    fn distilled_chaos_holds_queued_cards_authoritatively_until_hand_select() {
        use crate::content::cards::{ANGER_ID, DUAL_WIELD_ID, STRIKE_R_ID, WILD_STRIKE_ID};

        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::DistilledChaos];
        run.empty_potion_slots = vec![1, 2];
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.piles.draw_pile = vec![
            CardInstance::new(CardId::new(101), WILD_STRIKE_ID),
            CardInstance::new(CardId::new(102), DUAL_WIELD_ID),
            CardInstance::new(CardId::new(103), ANGER_ID),
            CardInstance::new(CardId::new(104), STRIKE_R_ID),
        ];

        let next = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Distilled Chaos pauses at Dual Wield selection");
        let combat = next.combat.as_ref().expect("combat remains open");

        combat
            .validate()
            .expect("queued and generated card IDs remain unique");
        assert_eq!(
            combat
                .piles
                .limbo
                .iter()
                .map(|card| card.content_id)
                .collect::<Vec<_>>(),
            vec![DUAL_WIELD_ID],
            "the force-played Dual Wield remains cardInUse while its select is open"
        );
        assert!(matches!(
            &combat.decision,
            Some(CombatDecisionState::HandSelect {
                state: crate::combat::HandSelectState {
                    purpose: HandSelectPurpose::DualWieldCopy,
                    ..
                },
                ..
            })
        ));
        assert!(!combat
            .piles
            .hand
            .iter()
            .any(|card| card.content_id == DUAL_WIELD_ID));
        assert_eq!(combat.piles.draw_pile.len(), 1);
        assert_eq!(combat.piles.draw_pile[0].content_id, WILD_STRIKE_ID);
    }

    #[test]
    fn swift_potion_during_secret_weapon_waits_behind_the_grid() {
        use crate::content::cards::{DEFEND_R_ID, SECRET_WEAPON_ID, STRIKE_R_ID};
        use crate::CombatAction;

        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::Swift];
        run.empty_potion_slots = vec![1, 2];
        {
            let combat = run.combat.as_mut().expect("combat fixture");
            combat.player.energy = 1;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), SECRET_WEAPON_ID),
                CardInstance::new(CardId::new(2), DEFEND_R_ID),
            ];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(10), DEFEND_R_ID),
                CardInstance::new(CardId::new(11), STRIKE_R_ID),
                CardInstance::new(CardId::new(12), STRIKE_R_ID),
                CardInstance::new(CardId::new(13), DEFEND_R_ID),
            ];
            combat.piles.discard_pile.clear();
        }
        let selecting = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            },
        )
        .expect("Secret Weapon opens a draw select");
        let draw_before = selecting
            .combat
            .as_ref()
            .expect("combat")
            .piles
            .draw_pile
            .clone();
        let next = apply_potion_action(
            &selecting,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Swift Potion is legal during Secret Weapon");
        let combat = next.combat.as_ref().expect("combat remains open");
        assert!(matches!(
            combat.decision,
            Some(CombatDecisionState::DrawSelect { .. })
        ));
        assert_eq!(combat.piles.draw_pile, draw_before);
        let pending = match combat.decision.as_ref() {
            Some(CombatDecisionState::DrawSelect { state }) => &state.pending_actions,
            _ => panic!("draw select"),
        };
        assert_eq!(pending.len(), 1);
        assert!(
            matches!(pending[0], crate::InternalAction::DrawCards { count: 3 }),
            "Swift's DrawCardAction waits behind the grid"
        );
        let mut combat = next.combat.clone().expect("combat");
        choose_draw_select(&mut combat, 0).expect("choose an attack");
        confirm_draw_select(&mut combat).expect("confirm then draw");
        assert!(combat.decision.is_none());
        assert!(
            combat
                .piles
                .hand
                .iter()
                .any(|card| card.content_id == STRIKE_R_ID),
            "selected attack is retrieved before the queued Swift draw"
        );
        assert_eq!(
            combat.piles.hand.len(),
            5,
            "Defend remains, retrieved Strike, then Swift draws three"
        );
    }

    #[test]
    fn distilled_chaos_during_secret_technique_waits_behind_the_grid() {
        use crate::content::cards::{DEFEND_R_ID, SECRET_TECHNIQUE_ID, STRIKE_R_ID};
        use crate::CombatAction;

        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::DistilledChaos];
        run.empty_potion_slots = vec![1, 2];
        {
            let combat = run.combat.as_mut().expect("combat fixture");
            combat.player.energy = 1;
            combat.piles.hand = vec![CardInstance::new(CardId::new(1), SECRET_TECHNIQUE_ID)];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(10), DEFEND_R_ID),
                CardInstance::new(CardId::new(11), DEFEND_R_ID),
                CardInstance::new(CardId::new(12), STRIKE_R_ID),
                CardInstance::new(CardId::new(13), DEFEND_R_ID),
                CardInstance::new(CardId::new(14), DEFEND_R_ID),
            ];
            combat.piles.discard_pile.clear();
        }
        let selecting = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            },
        )
        .expect("Secret Technique opens a draw select");
        let draw_before = selecting
            .combat
            .as_ref()
            .expect("combat")
            .piles
            .draw_pile
            .clone();
        let next = apply_potion_action(
            &selecting,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Distilled Chaos is legal during Secret Technique");
        let combat = next.combat.as_ref().expect("combat remains open");
        assert!(matches!(
            combat.decision,
            Some(CombatDecisionState::DrawSelect { .. })
        ));
        assert_eq!(combat.piles.draw_pile, draw_before);
        let pending = match combat.decision.as_ref() {
            Some(CombatDecisionState::DrawSelect { state }) => &state.pending_actions,
            _ => panic!("draw select"),
        };
        assert_eq!(
            pending.len(),
            3,
            "three PlayTop actions wait behind the grid"
        );
    }

    #[test]
    fn distilled_chaos_reshuffles_to_resolve_its_third_action() {
        use crate::content::cards::DEFEND_R_ID;

        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::DistilledChaos];
        run.empty_potion_slots = vec![1, 2];
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.piles.draw_pile = vec![
            CardInstance::new(CardId::new(101), DEFEND_R_ID),
            CardInstance::new(CardId::new(102), DEFEND_R_ID),
        ];
        combat.piles.discard_pile = vec![CardInstance::new(CardId::new(103), DEFEND_R_ID)];

        let next = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Distilled Chaos reshuffles before its third action");
        let combat = next.combat.expect("combat remains open");

        assert_eq!(combat.player.block, 15);
        assert!(combat.piles.draw_pile.is_empty());
        assert_eq!(combat.piles.discard_pile.len(), 3);
    }

    #[test]
    fn smoke_bomb_runs_end_of_combat_healing() {
        let mut run = RunState::combat_fixture();
        run.current_room_override = Some(RoomKind::Elite);
        run.relics = vec![crate::relic::Relic::BurningBlood];
        run.potions = vec![Potion::SmokeBomb];
        run.empty_potion_slots = vec![1, 2];
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.player.hp = 10;
        combat.player.max_hp = 80;

        let next = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Smoke Bomb escapes elite combat");

        assert_eq!(next.hp, 16);
        assert!(next.combat.is_none());
        assert_eq!(next.phase, RunPhase::Reward);
        assert!(next
            .reward
            .as_ref()
            .is_some_and(crate::run::reward::reward_is_empty));
        assert_eq!(next.potion_at_slot(0), None);
        let after_proceed =
            apply_run_action(&next, RunAction::Proceed).expect("proceed opens map after escape");
        assert_eq!(after_proceed.phase, RunPhase::Idle);
    }

    #[test]
    fn targeted_potion_flips_surrounded_and_smoke_bomb_blocked_until_elite_dies() {
        let mut run = RunState::combat_fixture();
        run.current_room_override = Some(RoomKind::Elite);
        run.potions = vec![Potion::Fear, Potion::SmokeBomb];
        run.empty_potion_slots = vec![2];
        let shield_id = MonsterId::new(1);
        let spear_id = MonsterId::new(2);
        let shield = crate::content::monsters::monster_state_for_ascension(
            &crate::content::monsters::SPIRE_SHIELD_A0,
            shield_id,
            0,
        );
        let spear = crate::content::monsters::monster_state_for_ascension(
            &crate::content::monsters::SPIRE_SPEAR_A0,
            spear_id,
            0,
        );
        run.combat.as_mut().expect("combat fixture").monsters = vec![shield, spear];

        assert_eq!(
            validate_potion_action(
                &run,
                RunAction::UsePotion {
                    slot: 1,
                    target: None,
                },
            ),
            Err(SimError::IllegalAction(
                "Smoke Bomb cannot be used while surrounded"
            ))
        );

        let after_fear = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: Some(shield_id),
            },
        )
        .expect("Fear Potion flips surrounded facing");
        let monsters = &after_fear.combat.as_ref().expect("combat").monsters;
        assert!(!monsters[0].back_attack);
        assert!(monsters[1].back_attack);

        // Once one elite dies and clears BackAttack, Smoke Bomb becomes legal.
        let mut after_kill = after_fear;
        {
            let combat = after_kill.combat.as_mut().expect("combat");
            combat.monsters[1].hp = 0;
            combat.monsters[1].alive = false;
            crate::combat::transition::apply_monster_death_hooks(combat, spear_id)
                .expect("Spear death hooks resolve");
        }
        assert!(validate_potion_action(
            &after_kill,
            RunAction::UsePotion {
                slot: 1,
                target: None,
            },
        )
        .is_ok());
    }

    #[test]
    fn smoke_bomb_normal_combat_consumes_hidden_gold_rng_draw() {
        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::SmokeBomb];
        run.empty_potion_slots = vec![1, 2];
        run.treasure_rng_seed = 34_961_238_615_626;
        run.treasure_rng_counter = 4;
        // The target's Java RNG reference sequence returns 25 at counter 1,
        // forcing the ordinary 40% hidden drop roll to hit. This makes the
        // regression cover the subsequent hidden potion-selection draw too.
        run.potion_rng_seed = 22_079_335_079;
        run.potion_rng_counter = 1;
        run.current_room_override = Some(RoomKind::Combat);

        let next = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Smoke Bomb escapes normal combat");

        assert_eq!(next.treasure_rng_counter, 5);
        let mut expected_potion_rng = run.rng_for_stream(RunRngStream::Potion);
        let mut expected_potion_chance = run.potion_chance;
        let hidden_potion_offer = target_potion_reward_offer(
            &mut expected_potion_rng,
            &mut expected_potion_chance,
            1,
            run.potions.len(),
            run.potion_capacity(),
            run.relics.contains(&crate::relic::Relic::WhiteBeastStatue),
        )
        .expect("Smoke Bomb hidden potion roll");
        assert!(
            hidden_potion_offer.is_some(),
            "counter-1 reference roll must exercise hidden potion selection"
        );
        assert_eq!(next.potion_rng_counter, expected_potion_rng.counter());
        assert_eq!(next.potion_chance, expected_potion_chance);
        assert_eq!(next.phase, RunPhase::Reward);
        assert!(next
            .reward
            .as_ref()
            .is_some_and(crate::run::reward::reward_is_empty));
        let after_proceed =
            apply_run_action(&next, RunAction::Proceed).expect("proceed opens map after escape");
        assert_eq!(after_proceed.phase, RunPhase::Idle);
    }

    #[test]
    fn smoke_bomb_event_combat_discards_pending_event_reward() {
        let mut run = RunState::combat_fixture();
        run.current_room_override = Some(RoomKind::Event);
        run.potions = vec![Potion::SmokeBomb];
        run.empty_potion_slots = vec![1, 2];
        run.pending_event_combat_gold_offer = 27;
        run.pending_event_combat_relic_offer = Some(Relic::RedMask);

        let mut expected_potion_rng = run.rng_for_stream(RunRngStream::Potion);
        let mut expected_potion_chance = run.potion_chance;
        let _ = target_potion_reward_offer(
            &mut expected_potion_rng,
            &mut expected_potion_chance,
            1,
            run.potions.len(),
            run.potion_capacity(),
            run.relics.contains(&Relic::WhiteBeastStatue),
        )
        .expect("event Smoke Bomb hidden potion roll");

        let next = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Smoke Bomb escapes event combat");

        assert_eq!(next.pending_event_combat_gold_offer, 0);
        assert_eq!(next.pending_event_combat_relic_offer, None);
        assert_eq!(next.potion_rng_counter, expected_potion_rng.counter());
        assert_eq!(next.potion_chance, expected_potion_chance);
        next.validate().expect("escaped event combat is valid");
    }

    #[test]
    fn explosive_potion_kill_releases_spore_cloud() {
        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::Explosive];
        run.empty_potion_slots = vec![1, 2];
        let combat = run.combat.as_mut().unwrap();
        let mut surviving = combat.monsters[0].clone();
        surviving.id = MonsterId::new(1);
        surviving.hp = 20;
        surviving.max_hp = 20;
        surviving.alive = true;
        surviving.powers.spore_cloud = 0;
        let mut dying = surviving.clone();
        dying.id = MonsterId::new(2);
        dying.hp = EXPLOSIVE_POTION_DAMAGE;
        dying.powers.spore_cloud = 2;
        combat.monsters = vec![surviving, dying];

        let next = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: Some(MonsterId::new(1)),
            },
        )
        .unwrap();
        let combat = next.combat.unwrap();

        assert_eq!(combat.player.powers.vulnerable, 2);
        assert_eq!(combat.monsters[0].hp, 10);
        assert!(!combat.monsters[1].alive);
    }

    #[test]
    fn explosive_potion_wakes_sleeping_lagavulin() {
        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::Explosive];
        run.empty_potion_slots = vec![1, 2];
        run.combat = Some(CombatState::lagavulin_fixture());

        let next = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: Some(MonsterId::new(1)),
            },
        )
        .expect("Explosive Potion damages Lagavulin");
        let monster = &next.combat.expect("combat remains open").monsters[0];

        assert_eq!(monster.sleep_turns_remaining, 0);
        assert_eq!(monster.intent, crate::MonsterIntent::Stun);
        assert_eq!(
            crate::content::monsters::target_move_byte_for_monster(monster),
            Some(4)
        );
    }

    #[test]
    fn discovery_potion_choice_is_appended_to_hand() {
        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        let original_ids = combat
            .piles
            .hand
            .iter()
            .map(|card| card.id)
            .collect::<Vec<_>>();
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        let choice_content = combat.piles.hand[0].content_id;
        combat.decision = Some(CombatDecisionState::PotionCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                choice_content,
            )],
            reward_kind: PotionCardRewardKind::Colorless,
            pending_actions: Default::default(),
        });
        combat.rng.card_random_rng = StsRng::new(123);
        let mut expected_rng = combat.rng.card_random_rng.clone();
        burn_colorless_discovery_card_choice_generations(
            &mut expected_rng,
            3,
            DISCOVERY_POST_SELECT_GENERATIONS,
        );

        let next = apply_combat_card_reward_choice(&run, 0).expect("potion card choice");
        let combat = next.combat.expect("combat remains open");
        let hand = &combat.piles.hand;

        assert_eq!(
            hand[..original_ids.len()]
                .iter()
                .map(|card| card.id)
                .collect::<Vec<_>>(),
            original_ids
        );
        assert_eq!(hand.last().map(|card| card.id), Some(chosen_id));
        assert_eq!(
            serde_json::to_value(&combat.rng.card_random_rng).unwrap(),
            serde_json::to_value(&expected_rng).unwrap(),
            "retrieval keeps the selected offer but completes DiscoveryAction's ignored generations"
        );
    }

    #[test]
    fn discovery_potion_queues_behind_an_active_combat_decision() {
        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::Skill];
        run.empty_potion_slots = vec![1, 2];
        crate::combat::transition::open_exhaust_select(
            run.combat.as_mut().expect("combat fixture"),
        )
        .expect("open the active exhaust decision");

        let next = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Skill Potion can be used during an active combat decision");
        let combat = next.combat.expect("combat remains open");

        assert!(matches!(
            combat.decision,
            Some(CombatDecisionState::ExhaustSelect { .. })
        ));
        assert!(combat.queued_decisions.is_empty());
        assert_eq!(
            combat
                .exhaust_select()
                .expect("active exhaust decision")
                .pending_actions,
            std::collections::VecDeque::from([crate::InternalAction::OpenPotionCardReward {
                reward_kind: PotionCardRewardKind::Skill
            },]),
        );
        assert_eq!(
            combat.rng.card_random_rng,
            run.combat.as_ref().unwrap().rng.card_random_rng
        );
        assert!(combat.potion_card_reward_choices().is_none());
    }

    #[test]
    fn snecko_oil_synchronizes_run_and_combat_card_random_rng() {
        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::SneckoOil];
        run.empty_potion_slots = vec![1, 2];

        let next = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Snecko Oil applies");
        let expected_rng = next.card_random_rng();
        let combat = next.combat.expect("combat remains open");

        assert_eq!(
            combat.rng.card_random_rng, expected_rng,
            "Snecko Oil's card-random draws must remain authoritative inside combat"
        );
    }

    #[test]
    fn snecko_oil_preserves_x_cost_cards_without_consuming_card_rng() {
        use crate::content::cards::{STRIKE_R_ID, WHIRLWIND_ID};

        let mut combat = CombatState::initial_fixture();
        combat.piles.hand = vec![
            CardInstance::new(CardId::new(1), WHIRLWIND_ID),
            CardInstance::new(CardId::new(2), STRIKE_R_ID),
        ];
        let mut rng = StsRng::new(3);

        crate::combat::cost::randomize_playable_hand_costs_for_snecko_oil(&mut combat, &mut rng)
            .expect("Snecko Oil randomizes playable hand costs");

        assert_eq!(combat.piles.hand[0].temp_cost, None);
        assert_eq!(combat.piles.hand[1].temp_cost, Some(0));
        assert_eq!(rng.counter(), 1);
    }

    #[test]
    fn discovery_card_choice_is_appended_to_hand() {
        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        let original_ids = combat
            .piles
            .hand
            .iter()
            .map(|card| card.id)
            .collect::<Vec<_>>();
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        let choice_content = combat.piles.hand[0].content_id;
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                choice_content,
            )],
            source_card: None,
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0).expect("Discovery card choice");
        let combat = next.combat.expect("combat remains open");
        let hand = &combat.piles.hand;

        assert_eq!(
            hand[..original_ids.len()]
                .iter()
                .map(|card| card.id)
                .collect::<Vec<_>>(),
            original_ids
        );
        assert_eq!(hand.last().map(|card| card.id), Some(chosen_id));
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "Discovery retrieve burns fifteen discarded generateCardChoices generations"
        );
    }

    #[test]
    fn discovery_retrieve_while_hexed_vs_solo_chosen_burns_fifteen_generations() {
        use crate::content::cards::STRIKE_R_ID;
        use crate::content::monsters::{monster_state, CHOSEN_A0};
        use crate::ids::MonsterId;

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.player.powers.hex = 1;
        combat.monsters = vec![monster_state(&CHOSEN_A0, MonsterId::new(1))];
        combat.piles.hand = (1..=4)
            .map(|id| CardInstance::new(CardId::new(id), STRIKE_R_ID))
            .collect();
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: None,
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next =
            apply_combat_card_reward_choice(&run, 0).expect("solo Chosen Hexed Discovery retrieve");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "Hex against a single living enemy burns fifteen discarded generateCardChoices generations"
        );
    }

    #[test]
    fn discovery_retrieve_with_five_remaining_cards_vs_awakened_one_and_cultist_burns_fifteen_generations(
    ) {
        use crate::content::cards::STRIKE_R_ID;
        use crate::content::monsters::{monster_state, AWAKENED_ONE_A0, CULTIST_A0};
        use crate::ids::MonsterId;

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.monsters = vec![
            monster_state(&CULTIST_A0, MonsterId::new(1)),
            monster_state(&AWAKENED_ONE_A0, MonsterId::new(2)),
        ];
        combat.piles.hand = (1..=5)
            .map(|id| CardInstance::new(CardId::new(id), STRIKE_R_ID))
            .collect();
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: None,
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("five-card remaining Discovery vs Awakened One and Cultist");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "Awakened One with another living enemy + 5 remaining cards use fifteen discarded generations"
        );
    }

    #[test]
    fn discovery_retrieve_lone_early_magnetism_source_from_six_card_hand_burns_fifteen_generations()
    {
        use crate::content::cards::{DISCOVERY_ID, STRIKE_R_ID};

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.player.powers.magnetism = 1;
        combat.relic_counters.cards_played_this_turn = 1;
        combat.piles.hand = (1..=6)
            .map(|id| CardInstance::new(CardId::new(id), STRIKE_R_ID))
            .collect();
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: Some(CardInstance {
                combat_only: true,
                ..CardInstance::new(CardId::new(99), DISCOVERY_ID)
            }),
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("lone early-turn Magnetism Discovery retrieve");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "lone early-turn Magnetism-generated Discovery from a 6-card remaining hand burns fifteen discarded generations"
        );
    }

    #[test]
    fn discovery_retrieve_early_magnetism_source_remaining_five_with_leftover_magnetism_burns_fifteen_generations(
    ) {
        use crate::content::cards::{DISCOVERY_ID, ENLIGHTENMENT_ID, STRIKE_R_ID};

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.player.powers.magnetism = 1;
        combat.relic_counters.cards_played_this_turn = 1;
        combat.piles.hand = vec![
            CardInstance {
                combat_only: true,
                ..CardInstance::new(CardId::new(1), ENLIGHTENMENT_ID)
            },
            CardInstance::new(CardId::new(2), STRIKE_R_ID),
            CardInstance::new(CardId::new(3), STRIKE_R_ID),
            CardInstance::new(CardId::new(4), STRIKE_R_ID),
            CardInstance::new(CardId::new(5), STRIKE_R_ID),
        ];
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: Some(CardInstance {
                combat_only: true,
                ..CardInstance::new(CardId::new(99), DISCOVERY_ID)
            }),
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("remaining-5 Magnetism Discovery with leftover Magnetism card");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "early-turn Magnetism Discovery retrieve from a 5-card remaining hand that still holds another Magnetism card burns fifteen discarded generations"
        );
    }

    #[test]
    fn discovery_retrieve_early_magnetism_source_with_another_generated_card_burns_fifteen_generations(
    ) {
        use crate::content::cards::{DISCOVERY_ID, FLASH_OF_STEEL_ID, STRIKE_R_ID};

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.player.powers.magnetism = 1;
        combat.relic_counters.cards_played_this_turn = 1;
        combat.piles.hand = (1..=5)
            .map(|id| CardInstance::new(CardId::new(id), STRIKE_R_ID))
            .chain(std::iter::once(CardInstance {
                combat_only: true,
                ..CardInstance::new(CardId::new(50), FLASH_OF_STEEL_ID)
            }))
            .collect();
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: Some(CardInstance {
                combat_only: true,
                ..CardInstance::new(CardId::new(99), DISCOVERY_ID)
            }),
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("early-turn Magnetism Discovery with leftover generated card");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "early-turn Magnetism-generated Discovery that leaves another generated card burns fifteen discarded generations"
        );
    }

    #[test]
    fn discovery_retrieve_mayhem_play_top_magnetism_source_burns_fifteen_generations() {
        use crate::content::cards::{DISCOVERY_ID, FLASH_OF_STEEL_ID, STRIKE_R_ID};

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.player.powers.magnetism = 2;
        combat.player.powers.mayhem = 1;
        combat.relic_counters.cards_played_this_turn = 1;
        combat.piles.hand = (1..=5)
            .map(|id| CardInstance::new(CardId::new(id), STRIKE_R_ID))
            .chain(std::iter::once(CardInstance {
                combat_only: true,
                ..CardInstance::new(CardId::new(50), FLASH_OF_STEEL_ID)
            }))
            .collect();
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: Some(CardInstance {
                combat_only: true,
                ..CardInstance::new(CardId::new(99), DISCOVERY_ID)
            }),
            source_card_force_exhaust: false,
            source_card_play_top: true,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("Mayhem PlayTop Magnetism Discovery retrieve");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "Mayhem PlayTop Magnetism-generated Discovery burns fifteen discarded generations"
        );
    }

    #[test]
    fn discovery_retrieve_with_two_remaining_status_cards_vs_donu_deca_burns_fifteen_generations() {
        use crate::content::cards::{DAZED_ID, STRIKE_R_ID};
        use crate::content::monsters::{monster_state, DECA_A0, DONU_A0};
        use crate::ids::MonsterId;

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.monsters = vec![
            monster_state(&DECA_A0, MonsterId::new(1)),
            monster_state(&DONU_A0, MonsterId::new(2)),
        ];
        combat.piles.hand = vec![
            CardInstance::new(CardId::new(1), STRIKE_R_ID),
            CardInstance::new(CardId::new(2), DAZED_ID),
        ];
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: None,
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("Donu/Deca two-card remaining Discovery retrieve");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "Donu/Deca two remaining with a status use fifteen discarded generateCardChoices generations"
        );
    }

    #[test]
    fn discovery_retrieve_with_two_remaining_non_status_cards_burns_fifteen_generations() {
        use crate::content::cards::STRIKE_R_ID;

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.piles.hand = vec![
            CardInstance::new(CardId::new(1), STRIKE_R_ID),
            CardInstance::new(CardId::new(2), STRIKE_R_ID),
        ];
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: None,
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("two-card remaining non-status Discovery retrieve");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "two remaining non-status cards use fifteen discarded generateCardChoices generations"
        );
    }

    #[test]
    fn discovery_retrieve_with_four_remaining_cards_vs_time_eater_burns_fifteen_generations() {
        use crate::content::cards::STRIKE_R_ID;
        use crate::content::monsters::TIME_EATER_ID;

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.monsters[0].content_id = TIME_EATER_ID;
        combat.piles.hand = vec![
            CardInstance::new(CardId::new(1), STRIKE_R_ID),
            CardInstance::new(CardId::new(2), STRIKE_R_ID),
            CardInstance::new(CardId::new(3), STRIKE_R_ID),
            CardInstance::new(CardId::new(4), STRIKE_R_ID),
        ];
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: None,
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("four-card remaining Time Eater Discovery retrieve");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "four remaining cards versus Time Eater burn fifteen discarded generateCardChoices generations"
        );
    }

    #[test]
    fn discovery_retrieve_magnetism_generated_later_in_turn_burns_fifteen_generations() {
        use crate::content::cards::{DISCOVERY_ID, STRIKE_R_ID};

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.player.powers.magnetism = 1;
        combat.relic_counters.cards_played_this_turn = 3;
        combat.piles.hand = (1..=4)
            .map(|id| CardInstance::new(CardId::new(id), STRIKE_R_ID))
            .collect();
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: Some(CardInstance {
                combat_only: true,
                ..CardInstance::new(CardId::new(99), DISCOVERY_ID)
            }),
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("later-turn Magnetism Discovery retrieve");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "Magnetism-generated Discovery later in the turn burns fifteen discarded generations"
        );
    }

    #[test]
    fn discovery_retrieve_combat_only_with_magnetism_burns_fifteen_generations() {
        use crate::content::cards::{DISCOVERY_ID, STRIKE_R_ID};

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.player.powers.magnetism = 1;
        combat.piles.hand = (1..=4)
            .map(|id| CardInstance::new(CardId::new(id), STRIKE_R_ID))
            .collect();
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: Some(CardInstance {
                combat_only: true,
                ..CardInstance::new(CardId::new(99), DISCOVERY_ID)
            }),
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("Jack-of-All-Trades Discovery retrieve");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "combat-only Discovery that Magnetism did not generate burns fifteen discarded generations"
        );
    }

    #[test]
    fn discovery_retrieve_early_magnetism_source_from_five_card_hand_burns_fifteen_generations() {
        use crate::content::cards::{DISCOVERY_ID, STRIKE_R_ID};

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.player.powers.magnetism = 1;
        combat.relic_counters.cards_played_this_turn = 1;
        combat.piles.hand = (1..=5)
            .map(|id| CardInstance::new(CardId::new(id), STRIKE_R_ID))
            .collect();
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: Some(CardInstance {
                combat_only: true,
                ..CardInstance::new(CardId::new(99), DISCOVERY_ID)
            }),
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("early-turn Magnetism Discovery from a 5-card remaining hand");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "early-turn Magnetism-generated Discovery from a 5-card remaining hand burns fifteen discarded generations"
        );
    }

    #[test]
    fn discovery_retrieve_combat_only_without_magnetism_burns_fifteen_generations() {
        use crate::content::cards::{DISCOVERY_ID, STRIKE_R_ID};

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.piles.hand = (1..=4)
            .map(|id| CardInstance::new(CardId::new(id), STRIKE_R_ID))
            .collect();
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: Some(CardInstance {
                combat_only: true,
                ..CardInstance::new(CardId::new(99), DISCOVERY_ID)
            }),
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("combat-only Discovery without Magnetism");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "combat-generated Discovery without Magnetism burns fifteen discarded generations"
        );
    }

    #[test]
    fn discovery_retrieve_with_six_remaining_cards_without_awakened_one_burns_fifteen_generations()
    {
        use crate::content::cards::STRIKE_R_ID;

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.rng.card_random_rng = StsRng::with_counter(-571_295_464_674_976_203, 16);
        combat.piles.hand = (1..=6)
            .map(|id| CardInstance::new(CardId::new(id), STRIKE_R_ID))
            .collect();
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                STRIKE_R_ID,
            )],
            source_card: None,
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("full-hand Discovery retrieve without Awakened One");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.rng.card_random_rng.counter(),
            62,
            "6 remaining cards without Awakened One use fifteen discarded generations"
        );
    }

    #[test]
    fn played_discovery_choice_does_not_reuse_its_held_source_id() {
        use crate::content::cards::DISCOVERY_ID;

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        let source_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        let choice_id = CardId::new(source_id.get() + 1);
        let chosen_id = CardId::new(choice_id.get() + 1);
        let choice_content = combat.piles.hand[0].content_id;
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(choice_id, choice_content)],
            source_card: Some(CardInstance::new(source_id, DISCOVERY_ID)),
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0).expect("Discovery card choice");
        let combat = next.combat.expect("combat remains open");

        combat
            .validate()
            .expect("held Discovery and generated choice IDs remain unique");
        assert_eq!(
            combat.piles.hand.last().map(|card| card.id),
            Some(chosen_id)
        );
        assert!(combat
            .piles
            .exhaust_pile
            .iter()
            .any(|card| card.id == source_id && card.content_id == DISCOVERY_ID));
    }

    #[test]
    fn discovery_retrieve_flushes_time_warp_end_turn_after_source_settles() {
        use crate::content::cards::{BASH_ID, DISCOVERY_ID, HEAVY_BLADE_ID, SHRUG_IT_OFF_ID};
        use crate::content::monsters::TIME_EATER_ID;

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.player.energy = 2;
        combat.time_warp_end_turn = true;
        combat.monsters[0].content_id = TIME_EATER_ID;
        combat.monsters[0].powers.time_warp = 0;
        combat.monsters[0].hp = 200;
        combat.monsters[0].max_hp = 200;
        combat.piles.hand = vec![
            CardInstance::new(CardId::new(1), HEAVY_BLADE_ID),
            CardInstance::new(CardId::new(2), HEAVY_BLADE_ID),
            CardInstance::new(CardId::new(3), BASH_ID),
        ];
        combat.piles.draw_pile = (20..=29)
            .map(|id| CardInstance::new(CardId::new(id), BASH_ID))
            .collect();
        combat.piles.discard_pile.clear();
        let source_id = CardId::new(10);
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                SHRUG_IT_OFF_ID,
            )],
            source_card: Some(CardInstance::new(source_id, DISCOVERY_ID)),
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0)
            .expect("Discovery retrieve after Time Warp 12th card");
        let combat = next.combat.expect("combat remains open");

        assert_eq!(
            combat.player.energy, 3,
            "Time Warp forced end-turn must advance to the next turn and refill energy"
        );
        assert!(
            !combat.time_warp_end_turn,
            "Time Warp EndTurn must flush once Discovery settles"
        );
        assert!(combat
            .piles
            .exhaust_pile
            .iter()
            .any(|card| card.id == source_id && card.content_id == DISCOVERY_ID));
        assert_eq!(
            combat
                .piles
                .discard_pile
                .iter()
                .map(|card| card.content_id)
                .collect::<Vec<_>>(),
            vec![SHRUG_IT_OFF_ID, BASH_ID, HEAVY_BLADE_ID, HEAVY_BLADE_ID],
            "retrieved card enters hand before Time Warp discards the hand right-to-left"
        );
    }

    #[test]
    fn discovery_played_at_time_warp_eleven_flushes_end_turn_on_choose() {
        use crate::content::cards::{BASH_ID, DISCOVERY_ID, STRIKE_R_ID};
        use crate::content::monsters::TIME_EATER_ID;
        use crate::run::{apply_run_decision_action, RunDecisionAction};
        use crate::CombatAction;

        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.player.energy = 3;
        combat.monsters[0].content_id = TIME_EATER_ID;
        combat.monsters[0].powers.time_warp = 11;
        combat.monsters[0].hp = 200;
        combat.monsters[0].max_hp = 200;
        combat.piles.hand = vec![
            CardInstance::new(CardId::new(1), DISCOVERY_ID),
            CardInstance::new(CardId::new(2), STRIKE_R_ID),
        ];
        combat.piles.draw_pile = (20..=29)
            .map(|id| CardInstance::new(CardId::new(id), BASH_ID))
            .collect();
        combat.piles.discard_pile.clear();

        let opened = apply_run_decision_action(
            &run,
            RunDecisionAction::Combat(CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            }),
        )
        .expect("play Discovery as 12th card");
        let opened_combat = opened.combat.as_ref().expect("combat open");
        assert!(matches!(
            opened_combat.decision,
            Some(CombatDecisionState::DiscoveryCardReward { .. })
        ));
        assert_eq!(opened_combat.monsters[0].powers.time_warp, 11);

        let after_choose = apply_combat_card_reward_choice(&opened, 0)
            .expect("choose Discovery card and flush Time Warp");
        let after_combat = after_choose.combat.as_ref().expect("combat open");
        assert_eq!(after_combat.monsters[0].powers.time_warp, 0);
        assert!(!after_combat.time_warp_end_turn);
        assert_eq!(after_combat.player.energy, 3);
        assert!(after_combat
            .piles
            .exhaust_pile
            .iter()
            .any(|card| card.id == CardId::new(1) && card.content_id == DISCOVERY_ID));
    }

    #[test]
    fn discovery_time_warp_refreshes_fairy_state_from_run_before_forced_end_turn() {
        use crate::combat::MonsterIntent;
        use crate::content::cards::{BASH_ID, DISCOVERY_ID, SHRUG_IT_OFF_ID};
        use crate::content::monsters::TIME_EATER_ID;
        use crate::Potion;

        // Case 1: Fairy was discarded while Discovery modal was open (stale
        // fairy_heal_percent = 30 on combat, no Fairy in run.potions). Time
        // Eater's lethal attack must NOT grant a free revival.
        let mut run = RunState::combat_fixture();
        run.potions.clear();
        let combat = run.combat.as_mut().expect("combat fixture");
        combat.player.authority.hp = 5;
        combat.player.authority.max_hp = 80;
        combat.relic_counters.fairy_heal_percent = 30;
        combat.relic_counters.fairy_consumed = false;
        combat.time_warp_end_turn = true;
        combat.monsters[0].content_id = TIME_EATER_ID;
        combat.monsters[0].hp = 200;
        combat.monsters[0].max_hp = 200;
        combat.monsters[0].intent = MonsterIntent::Attack { damage: 20 };
        combat.piles.hand.clear();
        combat.piles.draw_pile = (20..=29)
            .map(|id| CardInstance::new(CardId::new(id), BASH_ID))
            .collect();
        combat.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(CardId::new(11), SHRUG_IT_OFF_ID)],
            source_card: Some(CardInstance::new(CardId::new(10), DISCOVERY_ID)),
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let after_discarded_fairy =
            apply_combat_card_reward_choice(&run, 0).expect("choose Discovery");
        let after_combat = after_discarded_fairy.combat.expect("combat present");
        assert_eq!(after_combat.phase, CombatPhase::Lost);
        assert_eq!(after_combat.player.hp, 0);

        // Case 2: Stale fairy_consumed == true from an earlier Fairy while a
        // second Fairy sits in run.potions. Surviving Time Eater's attack must
        // NOT delete the second Fairy from run.potions.
        let mut run2 = RunState::combat_fixture();
        run2.potions = vec![Potion::Fairy];
        let combat2 = run2.combat.as_mut().expect("combat fixture");
        combat2.player.authority.hp = 60;
        combat2.player.authority.max_hp = 80;
        combat2.relic_counters.fairy_consumed = true;
        combat2.relic_counters.fairy_heal_percent = 0;
        combat2.time_warp_end_turn = true;
        combat2.monsters[0].content_id = TIME_EATER_ID;
        combat2.monsters[0].hp = 200;
        combat2.monsters[0].max_hp = 200;
        combat2.monsters[0].intent = MonsterIntent::Attack { damage: 10 };
        combat2.piles.hand.clear();
        combat2.piles.draw_pile = (20..=29)
            .map(|id| CardInstance::new(CardId::new(id), BASH_ID))
            .collect();
        combat2.decision = Some(CombatDecisionState::DiscoveryCardReward {
            choices: vec![CardInstance::new(CardId::new(11), SHRUG_IT_OFF_ID)],
            source_card: Some(CardInstance::new(CardId::new(10), DISCOVERY_ID)),
            source_card_force_exhaust: false,
            source_card_play_top: false,
            pending_actions: Default::default(),
        });

        let after_survive = apply_combat_card_reward_choice(&run2, 0).expect("choose Discovery");
        assert_eq!(
            after_survive.potions,
            vec![Potion::Fairy],
            "stale fairy_consumed must not delete an unused Fairy potion"
        );
    }

    #[test]
    fn foreign_influence_choose_and_skip_flush_time_warp_end_turn() {
        use crate::content::cards::{BASH_ID, FOREIGN_INFLUENCE_ANY_COLOR_ID, STRIKE_R_ID};
        use crate::content::monsters::TIME_EATER_ID;

        let make_run = || {
            let mut run = RunState::combat_fixture();
            let combat = run.combat.as_mut().expect("combat fixture");
            combat.player.energy = 1;
            combat.time_warp_end_turn = true;
            combat.monsters[0].content_id = TIME_EATER_ID;
            combat.monsters[0].hp = 200;
            combat.monsters[0].max_hp = 200;
            combat.piles.hand = vec![CardInstance::new(CardId::new(1), STRIKE_R_ID)];
            combat.piles.draw_pile = (20..=29)
                .map(|id| CardInstance::new(CardId::new(id), BASH_ID))
                .collect();
            combat.piles.discard_pile.clear();
            combat.decision = Some(CombatDecisionState::ForeignInfluenceCardReward {
                choices: vec![CardInstance::new(CardId::new(11), STRIKE_R_ID)],
                source_card: Some(CardInstance::new(
                    CardId::new(10),
                    FOREIGN_INFLUENCE_ANY_COLOR_ID,
                )),
                upgraded: false,
                pending_actions: std::collections::VecDeque::from([
                    crate::InternalAction::SettleForeignInfluenceSource,
                ]),
            });
            run
        };

        let chosen = apply_combat_card_reward_choice(&make_run(), 0)
            .expect("Foreign Influence choice flushes Time Warp");
        let chosen_combat = chosen.combat.expect("combat open");
        assert!(!chosen_combat.time_warp_end_turn);
        assert_eq!(chosen_combat.player.energy, 3);
        assert!(chosen_combat
            .piles
            .exhaust_pile
            .iter()
            .any(|card| card.id == CardId::new(10)));

        let skipped = apply_validated_combat_card_reward_skip_owned(make_run())
            .expect("Foreign Influence skip flushes Time Warp");
        let skipped_combat = skipped.combat.expect("combat open");
        assert!(!skipped_combat.time_warp_end_turn);
        assert_eq!(skipped_combat.player.energy, 3);
        assert!(skipped_combat
            .piles
            .exhaust_pile
            .iter()
            .any(|card| card.id == CardId::new(10)));
    }

    #[test]
    fn toolbox_card_choice_is_inserted_at_front_of_hand() {
        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        let original_ids = combat
            .piles
            .hand
            .iter()
            .map(|card| card.id)
            .collect::<Vec<_>>();
        let chosen_id = CardId::new(
            combat
                .next_card_instance_id()
                .expect("fixture has card ID allocation headroom"),
        );
        let choice_content = combat.piles.hand[0].content_id;
        combat.decision = Some(CombatDecisionState::ToolboxCardReward {
            choices: vec![CardInstance::new(
                CardId::new(chosen_id.get() + 1),
                choice_content,
            )],
            pending_actions: Default::default(),
        });

        let next = apply_combat_card_reward_choice(&run, 0).expect("Toolbox card choice");
        let hand = &next.combat.expect("combat remains open").piles.hand;

        assert_eq!(hand[0].id, chosen_id);
        assert_eq!(
            hand[1..].iter().map(|card| card.id).collect::<Vec<_>>(),
            original_ids
        );
    }

    #[test]
    fn happy_flower_energy_waits_for_opening_toolbox_choice() {
        let mut run = RunState::map_fixture();
        run.phase = RunPhase::Combat;
        run.current_room_override = Some(RoomKind::Combat);
        run.relics = vec![
            crate::relic::Relic::HappyFlower,
            crate::relic::Relic::Toolbox,
        ];
        run.happy_flower_turns = 2;

        let combat = run
            .init_combat(CombatState::initial_fixture())
            .expect("combat initializes");
        assert!(combat.toolbox_card_reward_choices().is_some());
        assert_eq!(combat.happy_flower_turns, 0);
        assert_eq!(combat.player.energy, 3);
        assert_eq!(combat.pending_start_of_turn_relic_energy, 1);

        let json = serde_json::to_string(&combat).expect("combat serializes");
        let combat: CombatState = serde_json::from_str(&json).expect("combat deserializes");
        run.combat = Some(combat);

        let next = apply_combat_card_reward_choice(&run, 0).expect("Toolbox card choice");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(combat.player.energy, 4);
        assert_eq!(combat.pending_start_of_turn_relic_energy, 0);
    }

    #[test]
    fn toolbox_opening_queue_keeps_hand_and_anchor_block_pending_until_choice() {
        let mut run = RunState::map_fixture();
        run.phase = RunPhase::Combat;
        run.current_room_override = Some(RoomKind::Combat);
        run.relics = vec![crate::relic::Relic::Anchor, crate::relic::Relic::Toolbox];

        let combat = run
            .init_combat(CombatState::initial_fixture())
            .expect("combat initializes");
        assert!(combat.toolbox_card_reward_choices().is_some());
        assert!(combat.piles.hand.is_empty());
        assert_eq!(combat.piles.draw_pile.len(), 4);
        assert_eq!(combat.player.block, 0);
        assert_eq!(combat.pending_opening_hand_draw, 3);
        assert_eq!(combat.pending_opening_combat_block, 10);

        run.combat = Some(combat);
        let next = apply_combat_card_reward_choice(&run, 0).expect("Toolbox card choice");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(combat.piles.hand.len(), 4);
        assert_eq!(combat.player.block, 10);
        assert_eq!(combat.pending_opening_hand_draw, 0);
        assert_eq!(combat.pending_opening_combat_block, 0);
    }

    #[test]
    fn toolbox_defers_mark_of_pain_wounds_until_after_choice() {
        let mut run = RunState::map_fixture();
        run.phase = RunPhase::Combat;
        run.current_room_override = Some(RoomKind::Combat);
        run.relics = vec![
            crate::relic::Relic::MarkOfPain,
            crate::relic::Relic::Toolbox,
        ];

        let mut combat = run
            .init_combat(CombatState::initial_fixture())
            .expect("combat initializes");
        crate::run::map::add_mark_of_pain_wounds_to_draw_pile(&mut run, &mut combat)
            .expect("deferred Mark of Pain at combat entry");
        assert!(combat.toolbox_card_reward_choices().is_some());
        assert!(
            combat
                .piles
                .draw_pile
                .iter()
                .all(|card| card.content_id != crate::content::cards::WOUND_ID),
            "Wounds must not appear on the Toolbox reward screen"
        );
        run.combat = Some(combat);

        let next = apply_combat_card_reward_choice(&run, 0).expect("Toolbox card choice");
        let combat = next.combat.expect("combat remains open");
        let wound_count = combat
            .piles
            .draw_pile
            .iter()
            .filter(|card| card.content_id == crate::content::cards::WOUND_ID)
            .count();
        assert_eq!(wound_count, crate::relic::MARK_OF_PAIN_WOUNDS);
    }

    #[test]
    fn mercury_hourglass_damage_waits_for_opening_toolbox_choice() {
        let mut run = RunState::map_fixture();
        run.phase = RunPhase::Combat;
        run.current_room_override = Some(RoomKind::Combat);
        run.relics = vec![
            crate::relic::Relic::MercuryHourglass,
            crate::relic::Relic::Toolbox,
        ];

        let combat = run
            .init_combat(CombatState::initial_fixture())
            .expect("combat initializes");
        assert!(combat.toolbox_card_reward_choices().is_some());
        assert_eq!(combat.monsters[0].hp, combat.monsters[0].max_hp);
        assert_eq!(
            combat.pending_start_of_turn_relic_damage,
            crate::relic::MERCURY_HOURGLASS_DAMAGE
        );

        run.combat = Some(combat);
        let next = apply_combat_card_reward_choice(&run, 0).expect("Toolbox card choice");
        let combat = next.combat.expect("combat remains open");
        assert_eq!(
            combat.monsters[0].hp,
            combat.monsters[0].max_hp - crate::relic::MERCURY_HOURGLASS_DAMAGE
        );
        assert_eq!(combat.pending_start_of_turn_relic_damage, 0);
    }

    #[test]
    fn pending_relic_energy_overflow_is_atomic_and_rejected_by_toolbox() {
        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat fixture");
        let choice_content = combat.piles.hand[0].content_id;
        combat.player.energy = i32::MAX;
        combat.pending_start_of_turn_relic_energy = 1;
        combat.decision = Some(CombatDecisionState::ToolboxCardReward {
            choices: vec![CardInstance::new(CardId::new(10_000), choice_content)],
            pending_actions: Default::default(),
        });
        let combat_before = combat.clone();

        assert_eq!(
            crate::relic::settle_pending_start_of_turn_relic_actions(combat),
            Err(SimError::InvalidState(
                "pending start-of-turn relic energy overflows i32"
            ))
        );
        assert_eq!(*combat, combat_before);

        let before = run.clone();

        assert_eq!(
            apply_combat_card_reward_choice(&run, 0),
            Err(SimError::InvalidState(
                "pending start-of-turn relic energy overflows i32"
            ))
        );
        assert_eq!(run, before);
    }

    #[test]
    fn toolbox_choice_activates_queued_gambling_chip_selection() {
        let mut run = RunState::map_fixture();
        run.phase = RunPhase::Combat;
        run.current_room_override = Some(RoomKind::Combat);
        run.relics = vec![
            crate::relic::Relic::GamblingChip,
            crate::relic::Relic::Toolbox,
        ];

        let combat = run
            .init_combat(CombatState::initial_fixture())
            .expect("combat initializes");
        assert!(matches!(
            combat.decision.as_ref(),
            Some(CombatDecisionState::ToolboxCardReward { .. })
        ));
        assert!(matches!(
            combat.queued_decisions.front(),
            Some(CombatDecisionState::ExhaustSelect { state })
                if state.purpose == ExhaustSelectPurpose::GamblingChip
        ));
        run.install_combat_owner(combat)
            .expect("Toolbox combat owner installs");

        let next = apply_combat_card_reward_choice(&run, 0).expect("Toolbox card choice");
        let combat = next.combat.as_ref().expect("combat remains open");
        assert!(matches!(
            combat.decision.as_ref(),
            Some(CombatDecisionState::ExhaustSelect { state })
                if state.purpose == ExhaustSelectPurpose::GamblingChip
        ));
        assert!(combat.queued_decisions.is_empty());

        let next = apply_exhaust_select_confirm(&next).expect("Gambling Chip confirmation");
        assert!(next.combat.expect("combat remains open").decision.is_none());
    }

    #[test]
    fn purity_confirm_draws_unceasing_top_when_hand_empties() {
        // FIDL01681 step 1290: Purity exhausts the rest of the hand; Unceasing
        // Top then draws the current top (Warcry).
        let mut run = RunState::combat_fixture_with_relics(vec![Relic::UnceasingTop]);
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 0;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), crate::content::cards::PURITY_ID),
                CardInstance::new(CardId::new(2), BASH_ID),
                CardInstance::new(CardId::new(3), crate::content::cards::BODY_SLAM_ID),
                CardInstance::new(CardId::new(4), crate::content::cards::POMMEL_STRIKE_ID),
            ];
            combat.piles.draw_pile = vec![CardInstance::new(
                CardId::new(5),
                crate::content::cards::WARCRY_ID,
            )];
            combat.piles.discard_pile.clear();
            combat.piles.exhaust_pile.clear();
        }
        let opened = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            },
        )
        .expect("Purity opens exhaust select");
        let chosen = apply_run_action(&opened, RunAction::ChooseExhaustSelect { index: 0 })
            .expect("choose 0");
        let chosen = apply_run_action(&chosen, RunAction::ChooseExhaustSelect { index: 0 })
            .expect("choose 1");
        let chosen = apply_run_action(&chosen, RunAction::ChooseExhaustSelect { index: 0 })
            .expect("choose 2");
        let next = apply_exhaust_select_confirm(&chosen).expect("Purity CONFIRM");
        let combat = next.combat.as_ref().expect("combat");
        assert_eq!(
            combat
                .piles
                .hand
                .iter()
                .map(|card| card.content_id)
                .collect::<Vec<_>>(),
            vec![crate::content::cards::WARCRY_ID],
            "Unceasing Top should draw Warcry after Purity empties the hand"
        );
    }

    #[test]
    fn purity_confirm_dead_branch_precedes_dark_embrace_draw() {
        // FIDL01373 step 1145: Purity CONFIRM with no selection exhausts Purity.
        // AbstractPlayer.onExhaust runs relics before powers, so Dead Branch's
        // MakeTempCardInHand is addToBot before Dark Embrace's DrawCardAction.
        let mut run = RunState::combat_fixture_with_relics(vec![Relic::DeadBranch]);
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 0;
            combat.player.powers.dark_embrace = 1;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), PURITY_ID),
                CardInstance::new(CardId::new(2), CLASH_ID),
            ];
            combat.piles.draw_pile = vec![CardInstance::new(CardId::new(3), DARK_EMBRACE_ID)];
            combat.piles.discard_pile.clear();
            combat.piles.exhaust_pile.clear();
        }
        let opened = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            },
        )
        .expect("Purity opens exhaust select");
        let next = apply_exhaust_select_confirm(&opened).expect("Purity CONFIRM with no picks");
        let combat = next.combat.as_ref().expect("combat");
        combat.validate().expect("Purity CONFIRM piles stay unique");
        let hand: Vec<_> = combat.piles.hand.iter().collect();
        assert_eq!(
            hand.first().map(|card| card.content_id),
            Some(CLASH_ID),
            "Clash remains in hand: {:?}",
            hand.iter().map(|card| card.content_id).collect::<Vec<_>>()
        );
        assert!(
            hand.get(1).is_some_and(|card| card.combat_only),
            "Dead Branch should generate before Dark Embrace draws: {:?}",
            hand.iter().map(|card| card.content_id).collect::<Vec<_>>()
        );
        assert_eq!(
            hand.get(2).map(|card| card.content_id),
            Some(DARK_EMBRACE_ID),
            "Dark Embrace should draw after Dead Branch generates: {:?}",
            hand.iter().map(|card| card.content_id).collect::<Vec<_>>()
        );
    }

    #[test]
    fn purity_multi_select_dead_branch_keeps_unique_card_ids() {
        // FIDL01582 step 967: three selected cards plus Purity. Purity holds the
        // highest instance id so Dead Branch cannot reuse it. Full retrieval
        // must remain a valid combat state so skipped-retrieval can still be
        // considered when the observed frame parked the selection.
        let mut run = RunState::combat_fixture_with_relics(vec![Relic::DeadBranch]);
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 1;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(2), STRIKE_R_ID),
                CardInstance::new(CardId::new(3), STRIKE_R_ID),
                CardInstance::new(CardId::new(4), STRIKE_R_ID),
                CardInstance::new(CardId::new(5), CLASH_ID),
                CardInstance::new(CardId::new(50), PURITY_ID),
            ];
            combat.piles.draw_pile.clear();
            combat.piles.discard_pile.clear();
            combat.piles.exhaust_pile.clear();
        }
        let opened = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(50),
                target: None,
            },
        )
        .expect("Purity opens exhaust select");
        let mut selected = opened;
        for _ in 0..3 {
            selected = apply_run_action(&selected, RunAction::ChooseExhaustSelect { index: 0 })
                .expect("select a card");
        }
        let next =
            apply_exhaust_select_confirm(&selected).expect("Purity CONFIRM with three picks");
        let combat = next.combat.as_ref().expect("combat");
        combat
            .validate()
            .expect("multi-select Purity plus Dead Branch must not duplicate card ids");
        assert_eq!(
            combat
                .piles
                .hand
                .iter()
                .filter(|card| card.content_id == CLASH_ID && !card.combat_only)
                .count(),
            1,
            "unselected Clash remains: {:?}",
            combat
                .piles
                .hand
                .iter()
                .map(|card| card.content_id)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            combat
                .piles
                .exhaust_pile
                .iter()
                .filter(|card| card.content_id == PURITY_ID)
                .count(),
            1
        );
    }

    #[test]
    fn liquid_memories_empty_and_small_discard_piles_complete_without_selection() {
        let use_liquid_memories = |mut run: RunState| {
            run.potions = vec![Potion::LiquidMemories];
            run.empty_potion_slots = vec![1, 2];
            apply_potion_action(
                &run,
                RunAction::UsePotion {
                    slot: 0,
                    target: None,
                },
            )
            .expect("Liquid Memories resolves")
        };

        let mut empty = RunState::combat_fixture();
        empty
            .combat
            .as_mut()
            .expect("combat fixture")
            .piles
            .discard_pile
            .clear();
        let empty = use_liquid_memories(empty);
        let combat = empty.combat.as_ref().expect("combat remains open");
        assert!(combat.decision.is_none());
        assert!(combat.piles.discard_pile.is_empty());
        assert_eq!(empty.potion_at_slot(0), None);

        let mut singleton = RunState::combat_fixture();
        let returned_id = CardId::new(10_000);
        singleton
            .combat
            .as_mut()
            .expect("combat fixture")
            .piles
            .discard_pile = vec![CardInstance::new(returned_id, STRIKE_R_ID)];
        let singleton = use_liquid_memories(singleton);
        let combat = singleton.combat.expect("combat remains open");
        assert!(combat.decision.is_none());
        assert!(combat.piles.discard_pile.is_empty());
        assert!(combat
            .piles
            .hand
            .iter()
            .any(|card| card.id == returned_id && card.temp_cost == Some(0)));

        let mut full_hand = RunState::combat_fixture();
        let combat = full_hand.combat.as_mut().expect("combat fixture");
        combat.piles.hand = (0..crate::combat::draw::MAX_HAND_SIZE)
            .map(|id| CardInstance::new(CardId::new(20_000 + id as u64), STRIKE_R_ID))
            .collect();
        combat.piles.discard_pile = vec![CardInstance::new(returned_id, STRIKE_R_ID)];
        let full_hand = use_liquid_memories(full_hand);
        let combat = full_hand.combat.expect("combat remains open");
        assert!(combat.decision.is_none());
        assert_eq!(combat.piles.hand.len(), crate::combat::draw::MAX_HAND_SIZE);
        assert_eq!(combat.piles.discard_pile.len(), 1);

        let mut grid = RunState::combat_fixture();
        grid.potions = vec![Potion::LiquidMemories];
        grid.empty_potion_slots = vec![1, 2];
        let combat = grid.combat.as_mut().expect("combat fixture");
        combat.piles.hand = (0..crate::combat::draw::MAX_HAND_SIZE)
            .map(|id| CardInstance::new(CardId::new(20_000 + id as u64), STRIKE_R_ID))
            .collect();
        combat.piles.discard_pile = vec![
            CardInstance::new(returned_id, STRIKE_R_ID),
            CardInstance::new(CardId::new(10_001), STRIKE_R_ID),
        ];
        let opened = apply_potion_action(
            &grid,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Liquid Memories opens the grid for a larger discard pile");
        let confirmed = apply_discard_select_choice(&opened, 0).expect("choose with a full hand");
        let combat = confirmed.combat.expect("combat remains open");
        assert!(combat.decision.is_none());
        assert_eq!(combat.piles.hand.len(), crate::combat::draw::MAX_HAND_SIZE);
        assert_eq!(combat.piles.discard_pile.len(), 2);
        assert!(combat
            .piles
            .discard_pile
            .iter()
            .all(|card| card.temp_cost.is_none()));
    }

    #[test]
    fn liquid_memories_sacred_bark_auto_confirms_on_second_choice_in_selection_order() {
        let mut run = RunState::combat_fixture();
        run.relics.push(crate::Relic::SacredBark);
        run.potions = vec![Potion::LiquidMemories];
        run.empty_potion_slots = vec![1, 2];
        {
            let combat = run.combat.as_mut().expect("combat fixture");
            combat.piles.hand.truncate(2);
            combat.piles.discard_pile = vec![
                CardInstance::new(CardId::new(10_000), STRIKE_R_ID),
                CardInstance::new(CardId::new(10_001), STRIKE_R_ID),
                CardInstance::new(CardId::new(10_002), DEFEND_R_ID),
                CardInstance::new(CardId::new(10_003), BASH_ID),
            ];
        }

        let opened = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Liquid Memories opens a two-card grid with Sacred Bark");

        // First pick keeps the grid open, allows toggling/deselecting, and does not advertise
        // CONFIRM because BetterDiscardPileToHandAction opens with anyNumber=false.
        let first = apply_discard_select_choice(&opened, 3).expect("select first card (Bash)");
        let select = first
            .combat
            .as_ref()
            .and_then(CombatState::discard_select)
            .expect("grid stays open after 1 of 2 choices");
        assert_eq!(select.max_choices, 2);
        assert_eq!(select.selected_discard_indices, vec![3]);

        let legal = legal_run_decision_actions(&first).expect("legal actions");
        let choose =
            |index| crate::RunDecisionAction::Run(RunAction::ChooseDiscardSelect { index });
        assert!(legal.contains(&choose(0)));
        assert!(legal.contains(&choose(3)), "deselecting slot 3 stays legal");
        assert!(
            !legal.contains(&crate::RunDecisionAction::Run(
                RunAction::ConfirmDiscardSelect
            )),
            "early CONFIRM is illegal when only 1 of 2 mandatory picks is selected"
        );
        assert_eq!(
            apply_discard_select_confirm(&first),
            Err(SimError::IllegalAction("discard select choice is required"))
        );

        // Deselecting slot 3 returns to 0 selected cards.
        let deselected = apply_discard_select_choice(&first, 3).expect("deselect slot 3");
        assert!(deselected
            .combat
            .as_ref()
            .and_then(CombatState::discard_select)
            .expect("grid stays open after deselect")
            .selected_discard_indices
            .is_empty());

        // Selecting slot 2 (Defend) then slot 0 (Strike) auto-confirms immediately in selection
        // order (Defend before Strike), matching GridCardSelectScreen (!anyNumber) and
        // BetterDiscardPileToHandAction.
        let pick1 = apply_discard_select_choice(&deselected, 2).expect("select Defend");
        let confirmed = apply_discard_select_choice(&pick1, 0)
            .expect("selecting second card auto-confirms Liquid Memories");
        let combat = confirmed.combat.expect("combat remains open");
        assert!(combat.decision.is_none());
        assert_eq!(combat.piles.discard_pile.len(), 2);
        assert_eq!(combat.piles.hand.len(), 4);
        assert_eq!(combat.piles.hand[2].id, CardId::new(10_002));
        assert_eq!(combat.piles.hand[2].temp_cost, Some(0));
        assert_eq!(combat.piles.hand[3].id, CardId::new(10_000));
        assert_eq!(combat.piles.hand[3].temp_cost, Some(0));

        // With 9 cards in hand and Sacred Bark, only the first selected card enters hand at
        // cost 0 while the second selected card remains untouched in discard_pile.
        let mut nine_hand = run;
        {
            let combat = nine_hand.combat.as_mut().expect("combat fixture");
            combat.piles.hand = (1..=9)
                .map(|id| CardInstance::new(CardId::new(100 + id), STRIKE_R_ID))
                .collect();
        }
        let opened_nine = apply_potion_action(
            &nine_hand,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Liquid Memories opens with 9-card hand");
        let pick1 = apply_discard_select_choice(&opened_nine, 3).expect("select Bash first");
        let resolved_nine =
            apply_discard_select_choice(&pick1, 0).expect("select Strike second to auto-confirm");
        let combat_nine = resolved_nine.combat.expect("combat remains open");
        assert!(combat_nine.decision.is_none());
        assert_eq!(combat_nine.piles.hand.len(), 10);
        assert_eq!(combat_nine.piles.hand[9].id, CardId::new(10_003));
        assert_eq!(combat_nine.piles.hand[9].temp_cost, Some(0));
        assert_eq!(combat_nine.piles.discard_pile.len(), 3);
        assert_eq!(combat_nine.piles.discard_pile[0].id, CardId::new(10_000));
        assert_eq!(combat_nine.piles.discard_pile[0].temp_cost, None);
    }

    #[test]
    fn sacred_bark_doubles_discovery_potion_copies_with_hand_cap_overflow() {
        for potion in [
            Potion::Attack,
            Potion::Skill,
            Potion::Power,
            Potion::Colorless,
        ] {
            let mut run = RunState::combat_fixture();
            run.relics.push(crate::Relic::SacredBark);
            run.potions = vec![potion];
            run.empty_potion_slots = vec![1, 2];
            {
                let combat = run.combat.as_mut().expect("combat fixture");
                combat.piles.hand.truncate(2);
                combat.piles.discard_pile.clear();
            }

            let opened = apply_potion_action(
                &run,
                RunAction::UsePotion {
                    slot: 0,
                    target: None,
                },
            )
            .expect("discovery potion opens card reward");
            let chosen_content_id = opened
                .combat
                .as_ref()
                .and_then(CombatState::potion_card_reward_choices)
                .expect("potion card reward choices")[1]
                .content_id;
            let resolved =
                apply_run_action(&opened, RunAction::ChooseCombatCardReward { index: 1 })
                    .expect("choose potion reward card");
            let combat = resolved.combat.as_ref().expect("combat remains open");
            assert_eq!(combat.piles.hand.len(), 4);
            assert_eq!(combat.piles.hand[2].content_id, chosen_content_id);
            assert_eq!(combat.piles.hand[3].content_id, chosen_content_id);
            assert_ne!(combat.piles.hand[2].id, combat.piles.hand[3].id);
            assert_eq!(combat.piles.hand[2].temp_cost, Some(0));
            assert!(combat.piles.hand[2].temp_cost_turn_only);
            assert_eq!(combat.piles.hand[3].temp_cost, Some(0));
            assert!(combat.piles.hand[3].temp_cost_turn_only);
            assert!(combat.piles.discard_pile.is_empty());
        }

        // With 9 cards in hand and Sacred Bark, first copy goes to hand and second overflows to discard.
        let mut nine_hand = RunState::combat_fixture();
        nine_hand.relics.push(crate::Relic::SacredBark);
        nine_hand.potions = vec![Potion::Skill];
        nine_hand.empty_potion_slots = vec![1, 2];
        {
            let combat = nine_hand.combat.as_mut().expect("combat fixture");
            combat.piles.hand = (1..=9)
                .map(|id| CardInstance::new(CardId::new(100 + id), STRIKE_R_ID))
                .collect();
            combat.piles.discard_pile.clear();
        }
        let opened = apply_potion_action(
            &nine_hand,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Skill potion opens card reward");
        let chosen_content_id = opened
            .combat
            .as_ref()
            .and_then(CombatState::potion_card_reward_choices)
            .expect("choices")[0]
            .content_id;
        let resolved = apply_run_action(&opened, RunAction::ChooseCombatCardReward { index: 0 })
            .expect("choose with 9-card hand");
        let combat = resolved.combat.as_ref().expect("combat");
        assert_eq!(combat.piles.hand.len(), 10);
        assert_eq!(combat.piles.hand[9].content_id, chosen_content_id);
        assert_eq!(combat.piles.hand[9].temp_cost, Some(0));
        assert!(combat.piles.hand[9].temp_cost_turn_only);
        assert_eq!(combat.piles.discard_pile.len(), 1);
        assert_eq!(combat.piles.discard_pile[0].content_id, chosen_content_id);
        assert_eq!(combat.piles.discard_pile[0].temp_cost, None);
        assert!(!combat.piles.discard_pile[0].temp_cost_turn_only);

        // With 10 cards in hand and Sacred Bark, both copies overflow to discard.
        let mut ten_hand = nine_hand;
        ten_hand
            .combat
            .as_mut()
            .expect("combat")
            .piles
            .hand
            .push(CardInstance::new(CardId::new(110), STRIKE_R_ID));
        let opened_ten = apply_potion_action(
            &ten_hand,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Skill potion opens card reward at 10 cards");
        let chosen_ten = opened_ten
            .combat
            .as_ref()
            .and_then(CombatState::potion_card_reward_choices)
            .expect("choices")[0]
            .content_id;
        let resolved_ten =
            apply_run_action(&opened_ten, RunAction::ChooseCombatCardReward { index: 0 })
                .expect("choose with 10-card hand");
        let combat_ten = resolved_ten.combat.as_ref().expect("combat");
        assert_eq!(combat_ten.piles.hand.len(), 10);
        assert_eq!(combat_ten.piles.discard_pile.len(), 2);
        assert_eq!(combat_ten.piles.discard_pile[0].content_id, chosen_ten);
        assert_eq!(combat_ten.piles.discard_pile[1].content_id, chosen_ten);
        assert_ne!(
            combat_ten.piles.discard_pile[0].id,
            combat_ten.piles.discard_pile[1].id
        );
    }

    #[test]
    fn potion_card_reward_preserves_x_cost_blood_for_blood_and_master_reality() {
        let mut run = RunState::combat_fixture();
        run.relics.push(crate::Relic::SacredBark);
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.piles.hand.clear();
            combat.piles.discard_pile.clear();
            combat.player.damage_events_this_combat = 2;
            combat.player.powers.master_reality = true;
            combat.decision = Some(CombatDecisionState::PotionCardReward {
                choices: vec![
                    CardInstance::new(CardId::new(500), crate::content::cards::WHIRLWIND_ID),
                    CardInstance::new(CardId::new(501), crate::content::cards::BLOOD_FOR_BLOOD_ID),
                    CardInstance::new(CardId::new(502), STRIKE_R_ID),
                ],
                reward_kind: PotionCardRewardKind::Attack,
                pending_actions: Default::default(),
            });
        }

        // X-cost card keeps temp_cost == None and is upgraded by Master Reality on both copies.
        let after_x = apply_run_action(&run, RunAction::ChooseCombatCardReward { index: 0 })
            .expect("choose Whirlwind");
        let x_hand = &after_x.combat.as_ref().expect("combat").piles.hand;
        assert_eq!(x_hand.len(), 2);
        for card in x_hand {
            assert_eq!(card.content_id, crate::content::cards::WHIRLWIND_PLUS_ID);
            assert_eq!(card.temp_cost, None);
            assert!(!card.temp_cost_turn_only);
        }

        // Blood for Blood inherits damage_events_this_combat, upgrades via Master Reality,
        // and sets turn-only cost 0.
        let after_bfb = apply_run_action(&run, RunAction::ChooseCombatCardReward { index: 1 })
            .expect("choose Blood for Blood");
        let bfb_hand = &after_bfb.combat.as_ref().expect("combat").piles.hand;
        assert_eq!(bfb_hand.len(), 2);
        for card in bfb_hand {
            assert_eq!(
                card.content_id,
                crate::content::cards::BLOOD_FOR_BLOOD_PLUS_ID
            );
            assert_eq!(card.blood_for_blood_cost_reduction, 2);
            assert_eq!(card.temp_cost, Some(0));
            assert!(card.temp_cost_turn_only);
        }
    }

    #[test]
    fn toy_ornithopter_heals_after_liquid_memories_grid_closes() {
        let mut run = RunState::combat_fixture();
        run.hp = 50;
        run.max_hp = 80;
        run.relics.push(Relic::ToyOrnithopter);
        run.potions = vec![Potion::LiquidMemories];
        run.empty_potion_slots = vec![1, 2];
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.piles.discard_pile = vec![
                CardInstance::new(CardId::new(11_000), STRIKE_R_ID),
                CardInstance::new(CardId::new(11_001), DEFEND_R_ID),
            ];
        }

        let opened = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Liquid Memories opens discard grid");
        assert!(opened
            .combat
            .as_ref()
            .and_then(CombatState::discard_select)
            .is_some());
        assert_eq!(
            opened.hp, 50,
            "Toy Ornithopter HealAction waits behind BetterDiscardPileToHandAction"
        );

        let chosen = apply_discard_select_choice(&opened, 0).expect("choose discard card");
        assert!(chosen.combat.as_ref().unwrap().decision.is_none());
        assert_eq!(
            chosen.hp,
            50 + crate::relic::TOY_ORNITHOPTER_HEAL,
            "Toy Ornithopter heals after the discard grid closes"
        );
    }

    #[test]
    fn toy_ornithopter_heals_immediately_when_liquid_memories_skips_grid() {
        for discard_cards in [
            Vec::new(),
            vec![CardInstance::new(CardId::new(11_100), STRIKE_R_ID)],
        ] {
            let mut run = RunState::combat_fixture();
            run.hp = 50;
            run.max_hp = 80;
            run.relics.push(Relic::ToyOrnithopter);
            run.potions = vec![Potion::LiquidMemories];
            run.empty_potion_slots = vec![1, 2];
            run.combat.as_mut().expect("combat").piles.discard_pile = discard_cards;

            let after = apply_potion_action(
                &run,
                RunAction::UsePotion {
                    slot: 0,
                    target: None,
                },
            )
            .expect("Liquid Memories resolves without grid");
            assert!(after.combat.as_ref().unwrap().decision.is_none());
            assert_eq!(after.hp, 50 + crate::relic::TOY_ORNITHOPTER_HEAL);
        }
    }

    #[test]
    fn liquid_memories_queues_behind_an_open_combat_selection_and_defers_toy_ornithopter() {
        let mut run = RunState::combat_fixture();
        run.hp = 50;
        run.max_hp = 80;
        run.relics.push(Relic::ToyOrnithopter);
        run.potions = vec![Potion::Elixir, Potion::LiquidMemories];
        run.empty_potion_slots = vec![2];
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(11_200), STRIKE_R_ID),
                CardInstance::new(CardId::new(11_201), DEFEND_R_ID),
            ];
            combat.piles.discard_pile = vec![
                CardInstance::new(CardId::new(11_202), BASH_ID),
                CardInstance::new(CardId::new(11_203), CLEAVE_ID),
            ];
        }

        let elixir_open = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Elixir opens exhaust selection");
        assert!(elixir_open
            .combat
            .as_ref()
            .unwrap()
            .exhaust_select()
            .is_some());
        assert_eq!(elixir_open.hp, 50);

        let queued = apply_potion_action(
            &elixir_open,
            RunAction::UsePotion {
                slot: 1,
                target: None,
            },
        )
        .expect("Liquid Memories queues behind Elixir");
        assert!(
            queued.combat.as_ref().unwrap().exhaust_select().is_some(),
            "Elixir remains active while Liquid Memories waits in pending_actions"
        );
        assert_eq!(queued.hp, 50);

        let after_elixir = apply_exhaust_select_confirm(&queued).expect("confirm Elixir");
        assert!(
            after_elixir
                .combat
                .as_ref()
                .unwrap()
                .discard_select()
                .is_some(),
            "Liquid Memories opens after Elixir closes"
        );
        assert_eq!(
            after_elixir.hp,
            50 + crate::relic::TOY_ORNITHOPTER_HEAL,
            "Elixir's Toy Ornithopter heal runs before Liquid Memories opens, while Liquid Memories' heal waits"
        );

        let after_lm =
            apply_discard_select_choice(&after_elixir, 0).expect("choose Liquid Memories card");
        assert!(after_lm.combat.as_ref().unwrap().decision.is_none());
        assert_eq!(
            after_lm.hp,
            50 + 2 * crate::relic::TOY_ORNITHOPTER_HEAL,
            "Liquid Memories' Toy Ornithopter heal runs after its grid closes"
        );
    }

    #[test]
    fn combat_potions_queue_behind_open_hand_select_and_resolve_on_confirm() {
        let mut run = RunState::combat_fixture();
        run.hp = 50;
        run.max_hp = 80;
        run.relics.push(Relic::ToyOrnithopter);
        run.potions = vec![Potion::Explosive, Potion::Block, Potion::HeartOfIron];
        run.empty_potion_slots = Vec::new();
        let target_id;
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.monsters.truncate(1);
            combat.monsters[0].hp = 60;
            combat.monsters[0].max_hp = 60;
            target_id = combat.monsters[0].id;
            combat.player.block = 0;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(12_000), WARCRY_ID),
                CardInstance::new(CardId::new(12_001), STRIKE_R_ID),
                CardInstance::new(CardId::new(12_002), DEFEND_R_ID),
            ];
            combat.piles.draw_pile = vec![CardInstance::new(CardId::new(12_003), BASH_ID)];
        }

        let selecting = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(12_000),
                target: None,
            },
        )
        .expect("Warcry opens HAND_SELECT");
        let after_explosive = apply_potion_action(
            &selecting,
            RunAction::UsePotion {
                slot: 0,
                target: Some(target_id),
            },
        )
        .expect("Explosive Potion queues behind Warcry HAND_SELECT");
        let after_block = apply_potion_action(
            &after_explosive,
            RunAction::UsePotion {
                slot: 1,
                target: None,
            },
        )
        .expect("Block Potion queues behind Warcry HAND_SELECT");
        let after_hoi = apply_potion_action(
            &after_block,
            RunAction::UsePotion {
                slot: 2,
                target: None,
            },
        )
        .expect("Heart of Iron queues behind Warcry HAND_SELECT");

        let combat_open = after_hoi.combat.as_ref().expect("combat");
        assert!(combat_open.hand_select().is_some());
        assert_eq!(combat_open.monsters[0].hp, 60);
        assert_eq!(combat_open.player.block, 0);
        assert_eq!(combat_open.player.powers.metallicize, 0);
        assert_eq!(after_hoi.hp, 50);

        let chosen = apply_run_action(&after_hoi, RunAction::ChooseHandSelect { index: 0 })
            .expect("select card for Warcry");
        let confirmed =
            apply_run_action(&chosen, RunAction::ConfirmHandSelect).expect("confirm Warcry");
        let combat_done = confirmed.combat.as_ref().expect("combat");
        assert!(combat_done.decision.is_none());
        assert_eq!(combat_done.monsters[0].hp, 60 - EXPLOSIVE_POTION_DAMAGE);
        assert_eq!(combat_done.player.block, BLOCK_POTION_BLOCK);
        assert_eq!(
            combat_done.player.powers.metallicize,
            HEART_OF_IRON_METALLICIZE
        );
        assert_eq!(confirmed.hp, 50 + 3 * crate::relic::TOY_ORNITHOPTER_HEAL);
    }

    #[test]
    fn targeted_potions_are_rejected_while_combat_selection_is_open() {
        use crate::combat::{
            DrawSelectPurpose, DrawSelectState, ExhaustSelectState, HandSelectState,
        };

        let mut base = RunState::combat_fixture();
        base.relics.push(Relic::PotionBelt);
        base.potions = vec![
            Potion::Fire,
            Potion::Fear,
            Potion::Weak,
            Potion::Block,
            Potion::Explosive,
        ];
        base.empty_potion_slots = Vec::new();
        let target_id = base.combat.as_ref().expect("combat").monsters[0].id;

        let decisions = vec![
            CombatDecisionState::HandSelect {
                state: HandSelectState {
                    purpose: HandSelectPurpose::WarcryPutOnDraw,
                    source_card_id: CardId::new(1),
                    selected_hand_index: None,
                    selected_hand_indices: Vec::new(),
                    dual_wield_restore_on_confirm: Vec::new(),
                    dual_wield_force_exhaust: false,
                    copy_owned: false,
                },
                pending_actions: Default::default(),
            },
            CombatDecisionState::DrawSelect {
                state: DrawSelectState {
                    purpose: DrawSelectPurpose::SecretWeaponAttackToHand,
                    source_card_id: CardId::new(1),
                    selectable_card_ids: Vec::new(),
                    selected_draw_index: None,
                    selected_draw_indices: Vec::new(),
                    pending_actions: Default::default(),
                    source_card_force_exhaust: false,
                },
            },
            CombatDecisionState::ExhaustSelect {
                state: ExhaustSelectState {
                    purpose: ExhaustSelectPurpose::BurningPactDraw2,
                    source_card_id: Some(CardId::new(1)),
                    source_card: None,
                    source_card_force_exhaust: false,
                    selected_hand_indices: Vec::new(),
                    interrupted_by_cultist_potion: false,
                    pending_actions: Default::default(),
                },
            },
            CombatDecisionState::ToolboxCardReward {
                choices: vec![CardInstance::new(CardId::new(12_200), STRIKE_R_ID)],
                pending_actions: Default::default(),
            },
        ];

        for decision in decisions {
            let mut run = base.clone();
            run.combat.as_mut().expect("combat").decision = Some(decision);
            let legal = crate::legal_run_decision_actions(&run).expect("legal actions");
            for slot in 0..3 {
                let action = RunAction::UsePotion {
                    slot,
                    target: Some(target_id),
                };
                assert_eq!(
                    validate_potion_action(&run, action),
                    Err(SimError::IllegalAction(
                        "targeted potion cannot be used while a selection is open"
                    ))
                );
                assert!(!legal.contains(&crate::RunDecisionAction::Run(action)));
            }
            // Non-targeted potions (including AoE Explosive, targetRequired==false)
            // remain legal under modal combat selections.
            assert!(validate_potion_action(
                &run,
                RunAction::UsePotion {
                    slot: 3,
                    target: None,
                },
            )
            .is_ok());
            assert!(validate_potion_action(
                &run,
                RunAction::UsePotion {
                    slot: 4,
                    target: Some(target_id),
                },
            )
            .is_ok());
        }
    }

    #[test]
    fn blessing_of_the_forge_during_queued_elixir_upgrades_warcry_dead_branch_card() {
        let mut run = RunState::combat_fixture();
        run.relics.push(Relic::DeadBranch);
        run.potions = vec![Potion::Elixir, Potion::BlessingOfTheForge];
        run.empty_potion_slots = vec![2];
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(12_100), WARCRY_ID),
                CardInstance::new(CardId::new(12_101), STRIKE_R_ID),
                CardInstance::new(CardId::new(12_102), DEFEND_R_ID),
            ];
            combat.piles.draw_pile = vec![CardInstance::new(CardId::new(12_103), BASH_ID)];
        }

        let warcry_open = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(12_100),
                target: None,
            },
        )
        .expect("Warcry opens HAND_SELECT");
        let warcry_chosen =
            apply_run_action(&warcry_open, RunAction::ChooseHandSelect { index: 0 })
                .expect("select card");
        let with_elixir = apply_potion_action(
            &warcry_chosen,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Elixir queues behind Warcry");
        let elixir_open = apply_run_action(&with_elixir, RunAction::ConfirmHandSelect)
            .expect("Warcry settles, queues Dead Branch behind Elixir, and opens Elixir");
        assert!(elixir_open
            .combat
            .as_ref()
            .unwrap()
            .exhaust_select()
            .is_some());
        assert_eq!(
            elixir_open.combat.as_ref().unwrap().piles.hand.len(),
            2,
            "Dead Branch card waits behind Elixir"
        );

        let with_blessing = apply_potion_action(
            &elixir_open,
            RunAction::UsePotion {
                slot: 1,
                target: None,
            },
        )
        .expect("Blessing queues behind Elixir and Dead Branch");
        assert!(
            with_blessing
                .combat
                .as_ref()
                .unwrap()
                .piles
                .hand
                .iter()
                .all(|card| card.upgrades == 0),
            "Blessing does not upgrade while Elixir selection is open"
        );

        let after_elixir = apply_exhaust_select_confirm(&with_blessing).expect("confirm Elixir");
        let hand = &after_elixir.combat.as_ref().unwrap().piles.hand;
        assert_eq!(hand.len(), 3, "Dead Branch added 1 card to hand");
        assert!(hand[2].combat_only, "third card is the Dead Branch card");
        for card in hand {
            if crate::content::cards::upgrade_card_instance(*card)
                .unwrap()
                .is_some()
            {
                panic!("expected BlessingOfTheForge to upgrade every upgradeable card in hand, found {card:?}");
            }
        }
    }

    #[test]
    fn combat_blood_and_power_potions_queue_behind_toolbox_card_reward() {
        let mut run = RunState::combat_fixture();
        run.hp = 40;
        run.max_hp = 80;
        run.potions = vec![Potion::Blood, Potion::Duplication, Potion::LiquidBronze];
        run.empty_potion_slots = Vec::new();
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.decision = Some(CombatDecisionState::ToolboxCardReward {
                choices: vec![
                    CardInstance::new(CardId::new(12_200), STRIKE_R_ID),
                    CardInstance::new(CardId::new(12_201), DEFEND_R_ID),
                    CardInstance::new(CardId::new(12_202), BASH_ID),
                ],
                pending_actions: Default::default(),
            });
        }

        let after_blood = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Blood Potion queues behind Toolbox");
        let after_dup = apply_potion_action(
            &after_blood,
            RunAction::UsePotion {
                slot: 1,
                target: None,
            },
        )
        .expect("Duplication Potion queues behind Toolbox");
        let after_bronze = apply_potion_action(
            &after_dup,
            RunAction::UsePotion {
                slot: 2,
                target: None,
            },
        )
        .expect("Liquid Bronze queues behind Toolbox");

        assert_eq!(after_bronze.hp, 40);
        let open = after_bronze.combat.as_ref().unwrap();
        assert_eq!(open.duplication_potion_stacks, 0);
        assert_eq!(open.player.powers.thorns, 0);

        let chosen = apply_combat_card_reward_choice(&after_bronze, 0).expect("choose Toolbox");
        assert_eq!(chosen.hp, 40 + (80 * BLOOD_POTION_HEAL_PERCENT / 100));
        let done = chosen.combat.as_ref().unwrap();
        assert_eq!(done.duplication_potion_stacks, 1);
        assert_eq!(done.player.powers.thorns, LIQUID_BRONZE_THORNS);
    }

    #[test]
    fn fire_and_explosive_potions_reduce_lagavulin_sleep_metallicize() {
        for potion in [Potion::Fire, Potion::Explosive] {
            let mut run = RunState::combat_fixture();
            run.potions = vec![potion];
            run.empty_potion_slots = vec![1, 2];
            let target_id;
            {
                let combat = run.combat.as_mut().expect("combat");
                let mut lagavulin =
                    monster_state(&crate::content::monsters::LAGAVULIN_A0, MonsterId::new(1));
                lagavulin.block = 0;
                lagavulin.sleep_turns_remaining = 3;
                lagavulin.powers.metallicize = 8;
                target_id = lagavulin.id;
                combat.monsters = vec![lagavulin];
            }
            let target = potion.requires_target().then_some(target_id);
            let after = apply_potion_action(&run, RunAction::UsePotion { slot: 0, target })
                .expect("potion wakes Lagavulin");
            let lagavulin = &after.combat.as_ref().unwrap().monsters[0];
            assert_eq!(lagavulin.sleep_turns_remaining, 0);
            assert_eq!(
                lagavulin.powers.metallicize, 0,
                "{potion:?} must remove Lagavulin's 8 sleep Metallicize on wake"
            );
        }
    }

    #[test]
    fn lethal_sadistic_debuff_and_damage_potions_apply_victory_healing_once() {
        for potion in [Potion::Fear, Potion::Weak] {
            let mut run = RunState::combat_fixture_with_relics(vec![Relic::BurningBlood]);
            run.hp = 50;
            run.max_hp = 80;
            run.potions = vec![potion];
            run.empty_potion_slots = vec![1, 2];
            let target_id;
            {
                let combat = run.combat.as_mut().expect("combat");
                combat.player.powers.sadistic_nature = 5;
                combat.monsters.truncate(1);
                combat.monsters[0].hp = 5;
                target_id = combat.monsters[0].id;
            }
            let after = apply_potion_action(
                &run,
                RunAction::UsePotion {
                    slot: 0,
                    target: Some(target_id),
                },
            )
            .expect("Sadistic Nature lethal debuff potion wins combat");
            assert_ne!(after.phase, crate::RunPhase::Combat);
            assert_eq!(
                after.hp,
                50 + crate::content::character::BURNING_BLOOD_HEAL_AMOUNT,
                "{potion:?} lethal via Sadistic Nature must apply Burning Blood once"
            );
        }

        for potion in [Potion::Fire, Potion::Explosive] {
            let mut run = RunState::combat_fixture_with_relics(vec![
                Relic::BurningBlood,
                Relic::ToyOrnithopter,
            ]);
            run.hp = 50;
            run.max_hp = 80;
            run.potions = vec![potion];
            run.empty_potion_slots = vec![1, 2];
            let target_id;
            {
                let combat = run.combat.as_mut().expect("combat");
                combat.monsters.truncate(1);
                combat.monsters[0].hp = 5;
                target_id = combat.monsters[0].id;
            }
            let target = potion.requires_target().then_some(target_id);
            let after = apply_potion_action(&run, RunAction::UsePotion { slot: 0, target })
                .expect("lethal damage potion wins combat");
            assert_ne!(after.phase, crate::RunPhase::Combat);
            assert_eq!(
                after.hp,
                50 + crate::relic::TOY_ORNITHOPTER_HEAL
                    + crate::content::character::BURNING_BLOOD_HEAL_AMOUNT,
                "{potion:?} must heal Toy Ornithopter + single Burning Blood on lethal"
            );
        }
    }

    #[test]
    fn burning_pact_post_source_potions_respect_modal_lethal_and_draw_ordering() {
        // 1. Modal potion (Elixir) parks Evolve and Dark Embrace behind its selection.
        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::Elixir];
        run.empty_potion_slots = vec![1, 2];
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.powers.evolve = 1;
            combat.player.powers.dark_embrace = 1;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(13_000), BURNING_PACT_ID),
                CardInstance::new(CardId::new(13_001), STRIKE_R_ID),
                CardInstance::new(CardId::new(13_006), DEFEND_R_ID),
            ];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(13_002), BASH_ID),
                CardInstance::new(CardId::new(13_003), DEFEND_R_ID),
                CardInstance::new(CardId::new(13_004), DAZED_ID),
                CardInstance::new(CardId::new(13_005), CLEAVE_ID),
            ];
        }
        let bp_open = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(13_000),
                target: None,
            },
        )
        .expect("Burning Pact opens exhaust select");
        let bp_chosen = apply_exhaust_select_choice(&bp_open, 0).expect("choose Strike");
        let with_elixir = apply_potion_action(
            &bp_chosen,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Elixir queues behind Burning Pact");
        let elixir_open = apply_exhaust_select_confirm(&with_elixir)
            .expect("Burning Pact settles, then Elixir opens before Evolve/Dark Embrace");
        let elixir_combat = elixir_open.combat.as_ref().unwrap();
        assert!(elixir_combat.exhaust_select().is_some());
        assert!(
            elixir_combat
                .piles
                .discard_pile
                .iter()
                .any(|card| card.id == CardId::new(13_000)),
            "Burning Pact must settle to discard before Elixir opens"
        );
        assert_eq!(
            elixir_combat.piles.hand.len(),
            3,
            "Evolve and Dark Embrace draws must stay parked behind Elixir"
        );
        let after_elixir = apply_exhaust_select_confirm(&elixir_open).expect("confirm Elixir");
        assert!(after_elixir.combat.as_ref().unwrap().decision.is_none());
        assert_eq!(
            after_elixir.combat.as_ref().unwrap().piles.hand.len(),
            5,
            "Evolve and Dark Embrace draws resolve once Elixir closes"
        );

        // 2. Lethal Explosive Potion behind Burning Pact cancels post-combat Evolve/Dead Branch draws.
        let mut lethal_run = RunState::combat_fixture_with_relics(vec![Relic::DeadBranch]);
        lethal_run.potions = vec![Potion::Explosive];
        lethal_run.empty_potion_slots = vec![1, 2];
        let target_id;
        {
            let combat = lethal_run.combat.as_mut().expect("combat");
            combat.monsters.truncate(1);
            combat.monsters[0].hp = 10;
            target_id = combat.monsters[0].id;
            combat.player.powers.dark_embrace = 1;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(13_100), BURNING_PACT_ID),
                CardInstance::new(CardId::new(13_101), STRIKE_R_ID),
                CardInstance::new(CardId::new(13_105), DEFEND_R_ID),
            ];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(13_102), BASH_ID),
                CardInstance::new(CardId::new(13_103), DEFEND_R_ID),
                CardInstance::new(CardId::new(13_104), CLEAVE_ID),
            ];
        }
        let bp_open = apply_combat_action_on_run(
            &lethal_run,
            CombatAction::PlayCard {
                card_id: CardId::new(13_100),
                target: None,
            },
        )
        .expect("Burning Pact opens");
        let bp_chosen = apply_exhaust_select_choice(&bp_open, 0).expect("choose Strike");
        let with_explosive = apply_potion_action(
            &bp_chosen,
            RunAction::UsePotion {
                slot: 0,
                target: Some(target_id),
            },
        )
        .expect("Explosive queues behind Burning Pact");
        let won =
            apply_exhaust_select_confirm(&with_explosive).expect("lethal Explosive wins combat");
        assert_ne!(won.phase, crate::RunPhase::Combat);

        // 3. Snecko Oil behind Burning Pact keeps DrawCards(5) after Burning Pact enters discard.
        let mut snecko_run = RunState::combat_fixture();
        snecko_run.potions = vec![Potion::SneckoOil];
        snecko_run.empty_potion_slots = vec![1, 2];
        {
            let combat = snecko_run.combat.as_mut().expect("combat");
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(13_200), BURNING_PACT_ID),
                CardInstance::new(CardId::new(13_201), STRIKE_R_ID),
                CardInstance::new(CardId::new(13_204), DEFEND_R_ID),
            ];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(13_202), BASH_ID),
                CardInstance::new(CardId::new(13_203), DEFEND_R_ID),
            ];
            combat.piles.discard_pile = Vec::new();
        }
        let bp_open = apply_combat_action_on_run(
            &snecko_run,
            CombatAction::PlayCard {
                card_id: CardId::new(13_200),
                target: None,
            },
        )
        .expect("Burning Pact opens");
        let bp_chosen = apply_exhaust_select_choice(&bp_open, 0).expect("choose Strike");
        let with_snecko = apply_potion_action(
            &bp_chosen,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Snecko Oil queues behind Burning Pact");
        let confirmed = apply_exhaust_select_confirm(&with_snecko).expect("confirm Burning Pact");
        let hand = &confirmed.combat.as_ref().unwrap().piles.hand;
        assert!(
            hand.iter().any(|card| card.id == CardId::new(13_200)),
            "Burning Pact entered discard before Snecko Oil's DrawCards(5) shuffled and drew it"
        );
    }

    #[test]
    fn run_level_confirm_paths_generate_dead_branch_once_before_dark_embrace() {
        // 1. Corrupted Armaments CONFIRM
        let mut run = RunState::combat_fixture_with_relics(vec![Relic::DeadBranch]);
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 3;
            combat.player.powers.corruption = 1;
            combat.player.powers.dark_embrace = 1;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), crate::content::cards::ARMAMENTS_ID),
                CardInstance::new(CardId::new(2), STRIKE_R_ID),
                CardInstance::new(CardId::new(3), DEFEND_R_ID),
            ];
            combat.piles.draw_pile = vec![CardInstance::new(CardId::new(4), BASH_ID)];
            combat.piles.discard_pile.clear();
            combat.piles.exhaust_pile.clear();
        }
        let opened = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            },
        )
        .expect("Armaments opens hand select");
        let chosen = crate::apply_run_decision_action(
            &opened,
            crate::RunDecisionAction::Run(RunAction::ChooseHandSelect { index: 0 }),
        )
        .expect("choose Strike_R");
        let confirmed = crate::apply_run_decision_action(
            &chosen,
            crate::RunDecisionAction::Run(RunAction::ConfirmHandSelect),
        )
        .expect("confirm Armaments");
        let combat = confirmed.combat.as_ref().expect("combat");
        combat.validate().expect("valid Armaments confirm");
        assert_eq!(combat.piles.hand.len(), 4);
        assert_eq!(
            combat.piles.hand.iter().filter(|c| c.combat_only).count(),
            1,
            "run/potion.rs must not double-generate Dead Branch for Armaments"
        );
        assert!(combat.piles.hand[2].combat_only);
        assert_eq!(combat.piles.hand[3].id, CardId::new(4));

        // 2. Corrupted Dual Wield CONFIRM
        let mut run = RunState::combat_fixture_with_relics(vec![Relic::DeadBranch]);
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 3;
            combat.player.powers.corruption = 1;
            combat.player.powers.dark_embrace = 1;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), crate::content::cards::DUAL_WIELD_ID),
                CardInstance::new(CardId::new(2), STRIKE_R_ID),
                CardInstance::new(CardId::new(3), CLEAVE_ID),
            ];
            combat.piles.draw_pile = vec![CardInstance::new(CardId::new(4), BASH_ID)];
            combat.piles.discard_pile.clear();
            combat.piles.exhaust_pile.clear();
        }
        let opened = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            },
        )
        .expect("Dual Wield opens hand select");
        let chosen = crate::apply_run_decision_action(
            &opened,
            crate::RunDecisionAction::Run(RunAction::ChooseHandSelect { index: 0 }),
        )
        .expect("choose Strike_R");
        let confirmed = crate::apply_run_decision_action(
            &chosen,
            crate::RunDecisionAction::Run(RunAction::ConfirmHandSelect),
        )
        .expect("confirm Dual Wield");
        let combat = confirmed.combat.as_ref().expect("combat");
        combat.validate().expect("valid Dual Wield confirm");
        assert_eq!(combat.piles.hand.len(), 5);
        assert_eq!(
            combat.piles.hand.iter().filter(|c| c.combat_only).count(),
            2,
            "Dual Wield produces 1 copy + 1 Dead Branch card (no double-generation)"
        );
        assert!(combat.piles.hand[3].combat_only);
        assert_eq!(combat.piles.hand[4].id, CardId::new(4));

        // 3. True Grit+ CONFIRM
        let mut run = RunState::combat_fixture_with_relics(vec![Relic::DeadBranch]);
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 3;
            combat.player.powers.dark_embrace = 1;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), crate::content::cards::TRUE_GRIT_PLUS_ID),
                CardInstance::new(CardId::new(2), STRIKE_R_ID),
                CardInstance::new(CardId::new(3), DEFEND_R_ID),
            ];
            combat.piles.draw_pile = vec![CardInstance::new(CardId::new(4), BASH_ID)];
            combat.piles.discard_pile.clear();
            combat.piles.exhaust_pile.clear();
        }
        let opened = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            },
        )
        .expect("True Grit+ opens exhaust select");
        let chosen = apply_exhaust_select_choice(&opened, 0).expect("choose Strike_R");
        let confirmed = apply_exhaust_select_confirm(&chosen).expect("confirm True Grit+");
        let combat = confirmed.combat.as_ref().expect("combat");
        combat.validate().expect("valid True Grit+ confirm");
        assert_eq!(combat.piles.hand.len(), 3);
        assert_eq!(
            combat.piles.hand.iter().filter(|c| c.combat_only).count(),
            1,
            "run/potion.rs must not double-generate Dead Branch for True Grit+"
        );
        assert!(combat.piles.hand[1].combat_only);
        assert_eq!(combat.piles.hand[2].id, CardId::new(4));

        // 4. Exhume CHOOSE (auto-confirm)
        let mut run = RunState::combat_fixture_with_relics(vec![Relic::DeadBranch]);
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 3;
            combat.player.powers.dark_embrace = 1;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), EXHUME_ID),
                CardInstance::new(CardId::new(2), STRIKE_R_ID),
            ];
            combat.piles.exhaust_pile = vec![
                CardInstance::new(CardId::new(3), DEFEND_R_ID),
                CardInstance::new(CardId::new(4), CLEAVE_ID),
            ];
            combat.piles.draw_pile = vec![CardInstance::new(CardId::new(5), BASH_ID)];
            combat.piles.discard_pile.clear();
        }
        let opened = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            },
        )
        .expect("Exhume opens exhaust select");
        let confirmed =
            apply_exhaust_select_choice(&opened, 0).expect("Exhume choose auto-confirms");
        let combat = confirmed.combat.as_ref().expect("combat");
        combat.validate().expect("valid Exhume confirm");
        assert_eq!(combat.piles.hand.len(), 4);
        assert_eq!(
            combat.piles.hand.iter().filter(|c| c.combat_only).count(),
            1,
            "run/potion.rs must not double-generate Dead Branch for Exhume"
        );
        assert!(combat.piles.hand[2].combat_only);
        assert_eq!(combat.piles.hand[3].id, CardId::new(5));

        // 5. Elixir CONFIRM
        let mut run = RunState::combat_fixture_with_relics(vec![Relic::DeadBranch]);
        run.potions = vec![Potion::Elixir];
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.powers.dark_embrace = 1;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), STRIKE_R_ID),
                CardInstance::new(CardId::new(2), DEFEND_R_ID),
            ];
            combat.piles.draw_pile = vec![CardInstance::new(CardId::new(3), BASH_ID)];
            combat.piles.discard_pile.clear();
            combat.piles.exhaust_pile.clear();
        }
        let opened = apply_potion_action(
            &run,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Elixir opens exhaust select");
        let chosen = apply_exhaust_select_choice(&opened, 0).expect("choose Strike_R");
        let confirmed = apply_exhaust_select_confirm(&chosen).expect("confirm Elixir");
        let combat = confirmed.combat.as_ref().expect("combat");
        combat.validate().expect("valid Elixir confirm");
        assert_eq!(combat.piles.hand.len(), 3);
        assert_eq!(
            combat.piles.hand.iter().filter(|c| c.combat_only).count(),
            1,
            "run/potion.rs must not double-generate Dead Branch for Elixir"
        );
        assert!(combat.piles.hand[1].combat_only);
        assert_eq!(combat.piles.hand[2].id, CardId::new(3));
    }

    #[test]
    fn cultist_potion_during_burning_pact_does_not_suppress_exhaust_and_draw() {
        // FIDL00066: Drinking Cultist Potion during Burning Pact's hand select
        // must not hide/suppress the selected card's exhaust and draw.
        let mut run = RunState::combat_fixture_with_relics(Vec::new());
        run.potions = vec![Potion::Cultist];
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 1;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), crate::content::cards::BURNING_PACT_ID),
                CardInstance::new(CardId::new(2), STRIKE_R_ID),
                CardInstance::new(CardId::new(3), DEFEND_R_ID),
            ];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(4), BASH_ID),
                CardInstance::new(CardId::new(5), crate::content::cards::BODY_SLAM_ID),
            ];
            combat.piles.discard_pile.clear();
            combat.piles.exhaust_pile.clear();
        }
        let opened = apply_combat_action_on_run(
            &run,
            CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            },
        )
        .expect("Burning Pact opens exhaust select");
        let after_potion = apply_potion_action(
            &opened,
            RunAction::UsePotion {
                slot: 0,
                target: None,
            },
        )
        .expect("Cultist Potion is usable during Burning Pact select");
        let chosen = apply_exhaust_select_choice(&after_potion, 0)
            .expect("selecting Strike_R for Burning Pact");
        let confirmed =
            apply_exhaust_select_confirm(&chosen).expect("confirming Burning Pact exhaust select");
        let combat = confirmed.combat.as_ref().expect("combat");
        combat.validate().expect("valid state");
        assert!(combat.pending_hidden_hand_card_until_end_turn.is_empty());
        assert_eq!(combat.player.powers.ritual, 1);
        assert!(combat
            .piles
            .exhaust_pile
            .iter()
            .any(|card| card.id == CardId::new(2)));
        assert_eq!(combat.piles.draw_pile.len(), 0);
        assert_eq!(combat.piles.hand.len(), 3);
    }
}
