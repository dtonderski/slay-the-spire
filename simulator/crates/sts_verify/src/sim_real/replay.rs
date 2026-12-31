use super::*;

fn boundary(action: &TraceAction, _category: &str, reason: impl Into<String>) -> SeedStartBoundary {
    SeedStartBoundary {
        path: format!("$.actions[step={}].command", action.step),
        reason: reason.into(),
    }
}

fn initialize_run(
    start: &StartRunCommand,
    boss_unlocks: BossUnlockState,
    profile: &TraceProfile,
) -> Result<RunState, String> {
    if !start.character.eq_ignore_ascii_case("IRONCLAD") {
        return Err(format!("unsupported character {:?}", start.character));
    }
    let mut run = RunState::try_seeded_ironclad_with_boss_unlocks(
        start.numeric_seed as u64,
        start.ascension,
        boss_unlocks,
    )
    .map_err(|error| error.to_string())?;
    run.hp = start.verification_starting_hp;
    run.max_hp = start.verification_starting_hp;
    run.note_card_content_id = profile
        .note_card
        .as_deref()
        .map(|note_card| {
            content_id_from_key(note_card).ok_or_else(|| format!("unknown Note card {note_card:?}"))
        })
        .transpose()?;
    run.note_card_upgrades = profile.note_upgrades;
    run.set_final_act_available(profile.final_act_available)
        .map_err(|error| error.to_string())?;
    run.validate().map_err(|error| error.to_string())?;
    Ok(run)
}

fn compare_direct_run(
    report: &mut SimRealReport,
    action: &TraceAction,
    post: &TraceState,
    run: &RunState,
    terminal_game_over_pending: bool,
    calling_bell_ftue_open: bool,
) -> Result<(), String> {
    // A collector can terminate the CommunicationMod process immediately after
    // a valid action. With no game_state there is no authoritative room snapshot
    // to compare; the protocol's only meaningful postcondition is in_game=false.
    // Keep the direct transition validated, but do not invent a next map from an
    // absent publication.
    if post.message.get("game_state").is_none()
        && post.message.get("in_game").and_then(Value::as_bool) == Some(false)
        && post
            .message
            .get("available_commands")
            .and_then(Value::as_array)
            .is_some_and(|commands| commands.iter().any(|command| command == "start"))
    {
        compare_subset(
            report,
            action,
            json!({ "in_game": false }),
            json!({ "in_game": run.phase != RunPhase::Complete || terminal_game_over_pending }),
        );
        return Ok(());
    }
    let (mut observed, mut simulated) = if calling_bell_ftue_open {
        (
            seed_start_calling_bell_ftue_observed_subset(&post.message),
            seed_start_calling_bell_ftue_simulated_subset(run),
        )
    } else if run.card_grid.is_some() {
        (
            seed_start_grid_observed_subset(&post.message),
            seed_start_grid_simulated_subset(run),
        )
    } else {
        match run.phase {
            RunPhase::Combat => {
                let mut observed = seed_start_combat_observed_subset(&post.message);
                let mut simulated = seed_start_simulated_combat_subset(run);
                mask_gambling_chip_pre_show_intent_debug(run, &mut observed, &mut simulated);
                (observed, simulated)
            }
            RunPhase::Reward
                if run
                    .reward
                    .as_ref()
                    .is_some_and(|reward| !reward.boss_relic_choices.is_empty()) =>
            {
                (
                    seed_start_boss_reward_observed_subset(&post.message),
                    seed_start_boss_reward_simulated_subset(run),
                )
            }
            RunPhase::Reward => (
                seed_start_reward_observed_subset(&post.message),
                seed_start_reward_simulated_subset(run),
            ),
            // A queued obtain is not in the master deck yet: the leave screen
            // still shows the pre-obtain deck and the card lands on the exit
            // transition. The canonical deck already excludes pending obtains.
            RunPhase::Event => (
                seed_start_event_observed_subset(&post.message),
                seed_start_event_simulated_subset(run),
            ),
            RunPhase::Idle => (
                seed_start_map_return_observed_subset(&post.message),
                seed_start_simulated_map_return(run)?,
            ),
            RunPhase::Victory => (
                seed_start_victory_observed_subset(&post.message),
                seed_start_victory_simulated_subset(run),
            ),
            RunPhase::Rest => (
                seed_start_rest_observed_subset(&post.message),
                seed_start_rest_simulated_subset(run),
            ),
            // Reserved boss-relic pool entries exist before the chest is opened.
            // Project BOSS_REWARD only while the boss-relic reward screen is active.
            RunPhase::Treasure
                if run
                    .reward
                    .as_ref()
                    .is_some_and(|reward| !reward.boss_relic_choices.is_empty()) =>
            {
                (
                    seed_start_boss_reward_observed_subset(&post.message),
                    seed_start_boss_reward_simulated_subset(run),
                )
            }
            RunPhase::Treasure => (
                seed_start_treasure_observed_subset(&post.message),
                seed_start_treasure_simulated_subset(run),
            ),
            RunPhase::Shop => (
                seed_start_shop_observed_subset(&post.message),
                if run.shop_merchant_open {
                    seed_start_shop_screen_simulated_subset(run)
                } else {
                    seed_start_shop_room_simulated_subset(run)
                },
            ),
            RunPhase::Complete => (
                seed_start_victory_observed_subset(&post.message),
                seed_start_complete_simulated_subset(run, terminal_game_over_pending),
            ),
        }
    };
    if let Some(observed_keys) = post
        .message
        .get("game_state")
        .and_then(|game| game.get("keys"))
    {
        if let (Some(observed), Some(simulated)) =
            (observed.as_object_mut(), simulated.as_object_mut())
        {
            observed.insert("keys".to_owned(), observed_keys.clone());
            simulated.insert(
                "keys".to_owned(),
                json!({
                    "emerald": run.has_emerald_key,
                    "ruby": run.has_ruby_key,
                    "sapphire": run.has_sapphire_key,
                }),
            );
        }
    }
    compare_subset(report, action, observed, simulated);
    Ok(())
}

fn combat_decision(run: &RunState, command: &str) -> Result<RunDecisionAction, String> {
    if run
        .combat
        .as_ref()
        .is_some_and(|combat| combat.phase == sts_core::adapter_internals::CombatPhase::Lost)
        && command_head_eq(command, "PROCEED")
    {
        return Ok(RunDecisionAction::Run(RunAction::Proceed));
    }
    // Potion use remains legal while a hand/discard/exhaust selection is
    // open. Decode it before the active-selection command binding so an
    // interrupting POTION USE is not misread as an invalid selection action.
    if let Some(potion_use) = parse_potion_use(command) {
        return Ok(RunDecisionAction::Run(RunAction::UsePotion {
            slot: potion_use.slot,
            target: seed_start_potion_command_target(run, &potion_use),
        }));
    }
    if let Some(decision) = seed_start_active_combat_decision(run)? {
        return seed_start_bind_combat_decision_command(decision, command)
            .map(|(action, _)| RunDecisionAction::Run(action));
    }
    let combat = run
        .combat
        .as_ref()
        .ok_or_else(|| "combat phase has no combat state".to_owned())?;
    let action = combat_action_from_command(command, combat)
        .ok_or_else(|| format!("could not decode combat command {command:?}"))?;
    if let Some(reason) = unsupported_seed_start_combat_command(combat, command) {
        return Err(reason);
    }
    Ok(RunDecisionAction::Combat(action))
}

pub(super) fn direct_decision(run: &RunState, command: &str) -> Result<RunDecisionAction, String> {
    // CommunicationMod's executePotionCommand uses physical belt slots for
    // DISCARD as well as USE. Bind it before other choice-screen decoders;
    // activation is not performed, and the core validates the discard slot.
    let mut tokens = command.split_whitespace();
    if tokens
        .next()
        .is_some_and(|token| token.eq_ignore_ascii_case("POTION"))
        && tokens
            .next()
            .is_some_and(|token| token.eq_ignore_ascii_case("DISCARD"))
    {
        if let Some(slot) = tokens.next().and_then(|token| token.parse::<usize>().ok()) {
            return Ok(RunDecisionAction::Run(RunAction::DiscardPotion { slot }));
        }
    }
    if run.phase == RunPhase::Combat {
        return combat_decision(run, command);
    }
    let legal = legal_run_decision_actions(run).map_err(|error| error.to_string())?;
    let selected = if let Some(index) = choose_index(command) {
        if run.phase == RunPhase::Reward && run.card_grid.is_none() {
            // Reward CHOOSE indices follow CommunicationMod choice_list order,
            // not the denser legal-action vector (which also includes Proceed/Skip).
            Some(RunDecisionAction::Run(
                seed_start_bind_reward_choose_action(run, index)?,
            ))
        } else if run.phase == RunPhase::Shop && run.card_grid.is_none() && run.shop_merchant_open {
            // CommunicationMod's merchant list excludes LeaveShop and belt actions.
            Some(RunDecisionAction::Run(
                shop_action_for_choice_index(run, index).map_err(|error| error.to_string())?,
            ))
        } else if run.phase == RunPhase::Rest && run.card_grid.is_none() {
            // Rest options are screen commands, not per-card Smith/Remove actions.
            let options = seed_start_rest_screen_actions(run).map_err(|error| error.to_string())?;
            Some(RunDecisionAction::Rest(*options.get(index).ok_or_else(
                || format!("rest choice {index} out of range"),
            )?))
        } else {
            // A relic pickup can open a card grid without leaving Reward phase
            // (for example Bottled Flame/Lightning/Tornado). CommunicationMod
            // CHOOSE then addresses the active grid, not the outer reward list.
            legal.get(index).copied()
        }
    } else if command_head_eq(command, "CONFIRM") {
        legal.iter().copied().find(|action| {
            matches!(
                action,
                RunDecisionAction::GridConfirm
                    | RunDecisionAction::Run(RunAction::ConfirmHandSelect)
                    | RunDecisionAction::Run(RunAction::ConfirmDrawSelect)
                    | RunDecisionAction::Run(RunAction::ConfirmDiscardSelect)
                    | RunDecisionAction::Run(RunAction::ConfirmExhaustSelect)
            )
        })
    } else if command_head_eq(command, "CANCEL") {
        legal
            .iter()
            .copied()
            .find(|action| matches!(action, RunDecisionAction::GridCancel))
    } else if command_head_eq(command, "RETURN") {
        legal
            .iter()
            .copied()
            .find(|action| matches!(action, RunDecisionAction::MapReturn))
    } else if command_head_eq(command, "PROCEED") {
        legal.iter().copied().find(|action| {
            matches!(
                action,
                RunDecisionAction::Run(RunAction::Proceed)
                    | RunDecisionAction::Rest(RestAction::Proceed)
            )
        })
    } else if command_head_eq(command, "LEAVE") {
        legal
            .iter()
            .copied()
            .find(|action| matches!(action, RunDecisionAction::Run(RunAction::LeaveShop)))
    } else if command_head_eq(command, "SKIP") {
        // CommunicationMod SKIP on an open CardRewardScreen closes back to the
        // outer combat-reward list (card item remains). Prefer CloseCardReward
        // over SkipReward, which would abandon the whole reward overlay.
        let card_reward_open = run
            .reward
            .as_ref()
            .is_some_and(sts_core::adapter_internals::RewardScreen::card_reward_is_active);
        legal.iter().copied().find(|action| {
            if card_reward_open {
                matches!(action, RunDecisionAction::Run(RunAction::CloseCardReward))
            } else {
                matches!(
                    action,
                    RunDecisionAction::Run(
                        RunAction::SkipReward
                            | RunAction::SkipPotionReward
                            | RunAction::SkipCombatCardReward
                            | RunAction::CloseCardReward
                    )
                )
            }
        })
    } else {
        parse_potion_use(command).map(|potion_use| {
            RunDecisionAction::Run(RunAction::UsePotion {
                slot: potion_use.slot,
                target: seed_start_potion_command_target(run, &potion_use),
            })
        })
    };
    selected.ok_or_else(|| {
        format!(
            "command {command:?} does not identify one of {} simulator-owned legal actions in {:?}",
            legal.len(),
            run.phase
        )
    })
}

/// Vanilla `ProceedButton.update()` / `ProceedButton.goToNextDungeon()` checks
/// `relicCount == 3 && this.callingBellCheck` on `COMBAT_REWARD` before
/// advancing. `ProceedButton` is constructed by `OverlayMenu` inside
/// `AbstractDungeon.<init>`, so `callingBellCheck` starts `true` once per act.
/// In `ProceedButton.update()`, `MonsterRoomBoss` (`goToTreasureRoom`) and
/// `EventRoom` short-circuit before `callingBellCheck`, whereas `NeowRoom`
/// (which extends `AbstractRoom`, not `EventRoom`) falls through and
/// `TreasureRoomBoss` runs the same check in `goToNextDungeon()`.
/// On first `PROCEED` with 3 unclaimed relic rewards, vanilla clears
/// `callingBellCheck` and opens a `FtueTip` (dismissed via `GotItButton` at
/// `(1080, 700)` in 1920x1080 top-left coordinates, hitbox `220x60`) without
/// mutating run state or advancing rooms.
fn should_open_calling_bell_ftue(
    run: &RunState,
    calling_bell_check_disarmed_act: Option<i32>,
) -> bool {
    if calling_bell_check_disarmed_act == Some(run.current_act) {
        return false;
    }
    if run.phase != RunPhase::Reward || run.card_grid.is_some() {
        return false;
    }
    let Some(reward) = run.reward.as_ref() else {
        return false;
    };
    if !reward.boss_relic_choices.is_empty() || reward.card_reward_is_active() {
        return false;
    }
    // `MonsterRoomBoss` short-circuits to `goToTreasureRoom()` before `callingBellCheck`;
    // `TreasureRoomBoss` (`boss_chest_opened`) runs `callingBellCheck` in `goToNextDungeon()`.
    if run.current_room_kind() == Some(RoomKind::Boss) && !run.boss_chest_opened {
        return false;
    }
    // `EventRoom` short-circuits before `callingBellCheck`; Act 1's map root uses
    // `RoomKind::Event` for Neow, so keep `RewardContinuation::Neow` allowed.
    if reward.continuation == RewardContinuation::Event
        || (reward.continuation != RewardContinuation::Neow
            && run.current_room_kind() == Some(RoomKind::Event))
    {
        return false;
    }
    let relic_count = usize::from(reward.relic_offer.is_some())
        + usize::from(reward.pending_relic_offer.is_some())
        + reward.queued_relic_offers.len();
    relic_count == 3
}

/// Parses a CommunicationMod `CLICK LEFT <x> <y> [<timeout>]` command targeting
/// `GotItButton.hb` for the centered `FtueTip` (`x = 960 + 120 = 1080`,
/// `y = 1080 - (540 - 160) = 700`, `width = 220`, `height = 60` at 1920x1080).
/// Vanilla `Hitbox.update(float, float)` uses strict inequalities (`mX > x &&
/// mX < x + width && mY > y && mY < y + height`).
fn is_calling_bell_ftue_dismiss_click(command: &str) -> bool {
    let mut tokens = command.split_whitespace();
    let Some(verb) = tokens.next() else {
        return false;
    };
    let Some(button) = tokens.next() else {
        return false;
    };
    let Some(x_tok) = tokens.next() else {
        return false;
    };
    let Some(y_tok) = tokens.next() else {
        return false;
    };
    if !verb.eq_ignore_ascii_case("CLICK") || !button.eq_ignore_ascii_case("LEFT") {
        return false;
    }
    let (Ok(x), Ok(y)) = (x_tok.parse::<f64>(), y_tok.parse::<f64>()) else {
        return false;
    };
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    if let Some(timeout_tok) = tokens.next() {
        if timeout_tok.parse::<u32>().is_err() {
            return false;
        }
    }
    if tokens.next().is_some() {
        return false;
    }
    970.0 < x && x < 1190.0 && 670.0 < y && y < 730.0
}

#[derive(Default)]
pub(super) struct StreamingSeedStartReplay {
    seed_sim: Option<RunState>,
    terminal_game_over_pending: bool,
    calling_bell_check_disarmed_act: Option<i32>,
    calling_bell_ftue_open: bool,
}

pub(super) struct SeedStartReplayInputs<'a> {
    pub(super) start: &'a StartRunCommand,
    pub(super) boss_unlocks: BossUnlockState,
    pub(super) profile: &'a TraceProfile,
    pub(super) source_playtime_seconds: Option<u32>,
}

pub(super) fn verify_seed_start_transition(
    state: &mut StreamingSeedStartReplay,
    action: &TraceAction,
    post: &TraceState,
    external_rng: &[sts_core::adapter_internals::ExternalRngInput],
    report: &mut SimRealReport,
    inputs: SeedStartReplayInputs<'_>,
) -> Option<SeedStartBoundary> {
    let SeedStartReplayInputs {
        start,
        boss_unlocks,
        profile,
        source_playtime_seconds,
    } = inputs;
    let boundary = if start.matches_command(&action.command) {
        if state.seed_sim.is_some() {
            Some(boundary(
                action,
                "invalid_start_command",
                "START appeared after initialization",
            ))
        } else {
            match initialize_run(start, boss_unlocks, profile) {
                Ok(run) => {
                    if let Err(reason) =
                        compare_direct_run(report, action, post, &run, false, false)
                    {
                        Some(boundary(action, "invalid_direct_projection", reason))
                    } else {
                        state.seed_sim = Some(run);
                        state.terminal_game_over_pending = false;
                        state.calling_bell_check_disarmed_act = None;
                        state.calling_bell_ftue_open = false;
                        None
                    }
                }
                Err(reason) => Some(boundary(action, "invalid_start_state", reason)),
            }
        }
    } else {
        let Some(current) = state.seed_sim.as_ref() else {
            return Some(boundary(
                action,
                "missing_start_state",
                "command arrived before START",
            ));
        };
        if state.calling_bell_ftue_open {
            if command_head_eq(&action.command, "STATE") || command_head_eq(&action.command, "WAIT")
            {
                if !external_rng.is_empty() {
                    Some(boundary(
                        action,
                        "unconsumed_external_rng",
                        "observation command cannot consume external RNG",
                    ))
                } else if let Err(reason) = compare_direct_run(
                    report,
                    action,
                    post,
                    current,
                    state.terminal_game_over_pending,
                    true,
                ) {
                    Some(boundary(action, "invalid_direct_projection", reason))
                } else {
                    None
                }
            } else if is_calling_bell_ftue_dismiss_click(&action.command) {
                if !external_rng.is_empty() {
                    Some(boundary(
                        action,
                        "unconsumed_external_rng",
                        "FTUE dismissal cannot consume external RNG",
                    ))
                } else if let Err(reason) = compare_direct_run(
                    report,
                    action,
                    post,
                    current,
                    state.terminal_game_over_pending,
                    false,
                ) {
                    Some(boundary(action, "invalid_direct_projection", reason))
                } else if let Some(diff_boundary) = seed_start_take_first_diff_boundary(report) {
                    Some(diff_boundary)
                } else {
                    state.calling_bell_ftue_open = false;
                    None
                }
            } else {
                Some(boundary(
                    action,
                    "unsupported_command",
                    format!(
                        "command {:?} is invalid while Calling Bell FTUE overlay is open",
                        action.command
                    ),
                ))
            }
        } else if command_head_eq(&action.command, "PROCEED")
            && should_open_calling_bell_ftue(current, state.calling_bell_check_disarmed_act)
        {
            if !action.command.trim().eq_ignore_ascii_case("PROCEED") {
                Some(boundary(
                    action,
                    "unsupported_command",
                    format!(
                        "unexpected trailing arguments on PROCEED: {:?}",
                        action.command
                    ),
                ))
            } else if !external_rng.is_empty() {
                Some(boundary(
                    action,
                    "unconsumed_external_rng",
                    "Calling Bell FTUE check cannot consume external RNG",
                ))
            } else if let Err(reason) = compare_direct_run(
                report,
                action,
                post,
                current,
                state.terminal_game_over_pending,
                true,
            ) {
                Some(boundary(action, "invalid_direct_projection", reason))
            } else if let Some(diff_boundary) = seed_start_take_first_diff_boundary(report) {
                Some(diff_boundary)
            } else {
                state.calling_bell_check_disarmed_act = Some(current.current_act);
                state.calling_bell_ftue_open = true;
                None
            }
        } else if current.phase == RunPhase::Complete
            && state.terminal_game_over_pending
            && action.command.trim().eq_ignore_ascii_case("PROCEED")
        {
            if !external_rng.is_empty() {
                Some(boundary(
                    action,
                    "unconsumed_external_rng",
                    "terminal presentation exit cannot consume external RNG",
                ))
            } else {
                compare_subset(
                    report,
                    action,
                    json!({
                        "in_game": post.message.get("in_game").and_then(Value::as_bool),
                    }),
                    json!({ "in_game": false }),
                );
                let diff = seed_start_take_first_diff_boundary(report);
                if diff.is_none() {
                    state.terminal_game_over_pending = false;
                }
                diff
            }
        } else if command_head_eq(&action.command, "STATE")
            || command_head_eq(&action.command, "WAIT")
        {
            // Observation commands do not advance the simulator. The recorded
            // frame is expected output only.
            if !external_rng.is_empty() {
                Some(boundary(
                    action,
                    "unconsumed_external_rng",
                    "observation command cannot consume external RNG",
                ))
            } else if let Err(reason) = compare_direct_run(
                report,
                action,
                post,
                current,
                state.terminal_game_over_pending,
                false,
            ) {
                Some(boundary(action, "invalid_direct_projection", reason))
            } else {
                None
            }
        } else {
            match direct_decision(current, &action.command) {
                Err(reason) => Some(boundary(action, "unsupported_command", reason)),
                Ok(decision) => {
                    let mut source = current.clone();
                    // Action metadata is authoritative when present. Older
                    // traces fall back to the immediately preceding source
                    // observation until collection records action timing again.
                    if let Some(playtime_seconds) =
                        action.playtime_seconds.or(source_playtime_seconds)
                    {
                        source.playtime_seconds = playtime_seconds;
                    }
                    source
                        .pending_external_rng
                        .extend(external_rng.iter().cloned());
                    match apply_run_decision_action(&source, decision) {
                        Err(error) => Some(boundary(
                            action,
                            "transition_error",
                            error.to_string(),
                        )),
                        Ok(next) if !next.pending_external_rng.is_empty() => Some(boundary(
                            action,
                            "unconsumed_external_rng",
                            format!(
                                "{} typed external RNG input(s) were not consumed by the direct transition",
                                next.pending_external_rng.len()
                            ),
                        )),
                        Ok(next) => {
                            let next_terminal_game_over_pending = source.phase != RunPhase::Complete
                                && next.phase == RunPhase::Complete
                                && source.phase != RunPhase::Combat;
                            if let Err(reason) = compare_direct_run(
                                report,
                                action,
                                post,
                                &next,
                                next_terminal_game_over_pending,
                                false,
                            ) {
                                Some(boundary(action, "invalid_direct_projection", reason))
                            } else {
                                state.seed_sim = Some(next);
                                state.terminal_game_over_pending = next_terminal_game_over_pending;
                                None
                            }
                        }
                    }
                }
            }
        }
    };

    boundary.or_else(|| seed_start_take_first_diff_boundary(report))
}

/// Vanilla `MonsterGroup.showIntent()` runs on `BattleStartEffect`'s real-time
/// `deltaTime` timer, so Turn-1 Gambling Chip `HAND_SELECT` frames can observe
/// `intent: "DEBUG"` even though `rollMove()` (`move_id`) has already run.
/// Drop only the transient `intent` string in that exact case; `move_id`, HP,
/// block, and powers remain strictly compared.
fn mask_gambling_chip_pre_show_intent_debug(
    run: &RunState,
    observed: &mut Value,
    simulated: &mut Value,
) {
    let is_turn1_gambling_chip = run.combat.as_ref().is_some_and(|combat| {
        combat.relic_counters.player_turns_started <= 1
            && combat
                .exhaust_select()
                .is_some_and(|es| es.purpose == ExhaustSelectPurpose::GamblingChip)
    });
    if !is_turn1_gambling_chip {
        return;
    }
    let all_living_debug = observed
        .get("monsters")
        .and_then(Value::as_array)
        .is_some_and(|monsters| {
            !monsters.is_empty()
                && monsters
                    .iter()
                    .filter(|monster| {
                        monster
                            .get("current_hp")
                            .and_then(Value::as_i64)
                            .unwrap_or(0)
                            > 0
                    })
                    .all(|monster| monster.get("intent").and_then(Value::as_str) == Some("DEBUG"))
        });
    if !all_living_debug {
        return;
    }
    for subset in [observed, simulated] {
        if let Some(monsters) = subset.get_mut("monsters").and_then(Value::as_array_mut) {
            for monster in monsters {
                if monster
                    .get("current_hp")
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    > 0
                {
                    if let Some(map) = monster.as_object_mut() {
                        map.remove("intent");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rest_choose_addresses_only_screen_options() {
        let mut run = RunState::map_fixture();
        run.phase = RunPhase::Rest;
        run.relics.extend([Relic::PeacePipe, Relic::Shovel]);
        let before = run.clone();
        let options = seed_start_rest_screen_actions(&run).unwrap();
        assert!(legal_run_decision_actions(&run).unwrap().len() > options.len());
        for (index, option) in options.iter().enumerate() {
            assert_eq!(
                direct_decision(&run, &format!("CHOOSE {index}")).unwrap(),
                RunDecisionAction::Rest(*option)
            );
        }
        assert!(direct_decision(&run, &format!("CHOOSE {}", options.len())).is_err());
        assert_eq!(run, before, "binding must not consume RNG or change state");
    }

    #[test]
    fn merchant_choose_does_not_address_leave_or_belt_actions() {
        let mut run = RunState::map_fixture();
        run.gold = 10_000;
        sts_core::adapter_internals::enter_shop_screen(&mut run).unwrap();
        run.gain_potion(Potion::Fire).unwrap();
        let before = run.clone();
        let picks = affordable_shop_picks(&run);
        assert!(legal_run_decision_actions(&run).unwrap().len() > picks.len());
        for index in 0..picks.len() {
            assert_eq!(
                direct_decision(&run, &format!("CHOOSE {index}")).unwrap(),
                RunDecisionAction::Run(shop_action_for_choice_index(&run, index).unwrap())
            );
        }
        assert!(direct_decision(&run, &format!("CHOOSE {}", picks.len())).is_err());
        assert_eq!(run, before, "binding must not consume RNG or change state");
    }

    #[test]
    fn discard_binds_physical_slot_after_an_earlier_belt_hole() {
        let mut run = RunState::map_fixture();
        run.gain_potion(Potion::Fire).unwrap();
        run.gain_potion(Potion::Block).unwrap();
        let run = apply_run_decision_action(
            &run,
            RunDecisionAction::Run(RunAction::DiscardPotion { slot: 0 }),
        )
        .unwrap();
        let before = run.clone();
        let decision = direct_decision(&run, "potion discard 1").unwrap();
        assert_eq!(
            decision,
            RunDecisionAction::Run(RunAction::DiscardPotion { slot: 1 })
        );
        assert_eq!(run, before, "binding is read-only");
        let discarded = apply_run_decision_action(&run, decision).unwrap();
        assert!(discarded.potion_at_slot(1).is_none());
        assert_eq!(discarded.deck, run.deck);
        assert_eq!(discarded.gold, run.gold);
        assert_eq!(discarded.hp, run.hp);
        assert_eq!(discarded.map, run.map);
        assert!(apply_run_decision_action(&discarded, decision).is_err());
    }

    #[test]
    fn discard_does_not_resolve_an_owned_grid() {
        let mut run = RunState::seeded_ironclad(1, 0);
        run.gain_potion(Potion::Fire).unwrap();
        sts_core::adapter_internals::open_neow_remove_grid(&mut run, 1);
        let decision = direct_decision(&run, "POTION DISCARD 0").unwrap();
        let discarded = apply_run_decision_action(&run, decision).unwrap();
        assert_eq!(discarded.card_grid, run.card_grid);
        assert_eq!(discarded.event, run.event);
        assert_eq!(discarded.deck, run.deck);
        assert_eq!(discarded.phase, run.phase);
        assert!(discarded.potion_at_slot(0).is_none());
    }

    #[test]
    fn discard_interrupts_combat_selection_without_confirming_it() {
        let mut run = RunState::combat_fixture();
        run.gain_potion(Potion::Fire).unwrap();
        run.gain_potion(Potion::Elixir).unwrap();
        let run = apply_run_decision_action(
            &run,
            RunDecisionAction::Run(RunAction::UsePotion {
                slot: 1,
                target: None,
            }),
        )
        .unwrap();
        assert!(run.combat.as_ref().unwrap().decision.is_some());
        let decision = direct_decision(&run, "POTION DISCARD 0").unwrap();
        let discarded = apply_run_decision_action(&run, decision).unwrap();
        assert_eq!(discarded.combat, run.combat);
        assert_eq!(discarded.deck, run.deck);
        assert!(discarded.potion_at_slot(0).is_none());
    }

    #[test]
    fn invalid_discard_slot_does_not_advance_the_run() {
        let run = RunState::map_fixture();
        let before = run.clone();
        for command in ["POTION DISCARD", "POTION DISCARD -1", "POTION DISCARD nope"] {
            assert!(direct_decision(&run, command).is_err());
        }
        for command in ["POTION DISCARD 0", "POTION DISCARD 99"] {
            let decision = direct_decision(&run, command).unwrap();
            assert!(apply_run_decision_action(&run, decision).is_err());
        }
        assert_eq!(run, before);
    }

    #[test]
    fn event_death_projects_game_over_then_exits_on_proceed_once() {
        let mut run = RunState::seeded_ironclad(1, 0);
        run.phase = RunPhase::Event;
        run.current_act = 2;
        run.current_floor = 27;
        run.hp = 10;
        run.max_hp = 80;
        run.gold = 42;
        run.event = Some(sts_core::adapter_internals::EventScreen {
            event: sts_core::adapter_internals::Event::ForgottenAltar,
            choices: vec![
                sts_core::adapter_internals::EventChoice {
                    label: "Sacrifice".to_owned(),
                },
                sts_core::adapter_internals::EventChoice {
                    label: "Desecrate".to_owned(),
                },
            ],
            stage: 0,
            event_data: 0,
        });
        let start = StartRunCommand {
            character: "IRONCLAD".to_owned(),
            ascension: 0,
            external_seed: "1".to_owned(),
            numeric_seed: 1,
            verification_starting_hp: 80,
        };
        let profile = TraceProfile {
            note_card: None,
            note_upgrades: 0,
            final_act_available: None,
        };
        let inputs = SeedStartReplayInputs {
            start: &start,
            boss_unlocks: BossUnlockState::default(),
            profile: &profile,
            source_playtime_seconds: None,
        };
        let mut replay = StreamingSeedStartReplay {
            seed_sim: Some(run),
            terminal_game_over_pending: false,
            calling_bell_check_disarmed_act: None,
            calling_bell_ftue_open: false,
        };
        let mut report = SimRealReport {
            total_actions: 0,
            verified_actions: 0,
            terminal: false,
            failure: None,
            unexpected_diff: None,
        };

        let choose_action = TraceAction {
            step: 1,
            command: "CHOOSE 0".to_owned(),
            command_meta: None,
            playtime_seconds: None,
        };
        let game_over_post = TraceState {
            step: 1,
            message: json!({
                "in_game": true,
                "game_state": {
                    "screen_type": "GAME_OVER",
                    "floor": 27,
                    "gold": 42,
                    "current_hp": 0,
                    "max_hp": 85
                }
            }),
        };
        assert!(verify_seed_start_transition(
            &mut replay,
            &choose_action,
            &game_over_post,
            &[],
            &mut report,
            inputs,
        )
        .is_none());
        assert!(replay.terminal_game_over_pending);

        // STATE on GAME_OVER preserves terminal_game_over_pending and fails closed if
        // observed skips GAME_OVER with in_game=false + available_commands=["start"].
        let state_action = TraceAction {
            step: 2,
            command: "STATE".to_owned(),
            command_meta: None,
            playtime_seconds: None,
        };
        assert!(verify_seed_start_transition(
            &mut replay,
            &state_action,
            &game_over_post,
            &[],
            &mut report,
            SeedStartReplayInputs {
                start: &start,
                boss_unlocks: BossUnlockState::default(),
                profile: &profile,
                source_playtime_seconds: None,
            },
        )
        .is_none());
        assert!(replay.terminal_game_over_pending);

        let mut early_exit_report = SimRealReport {
            total_actions: 0,
            verified_actions: 0,
            terminal: false,
            failure: None,
            unexpected_diff: None,
        };
        let premature_exit_post = TraceState {
            step: 2,
            message: json!({ "in_game": false, "available_commands": ["start"] }),
        };
        assert!(verify_seed_start_transition(
            &mut replay,
            &state_action,
            &premature_exit_post,
            &[],
            &mut early_exit_report,
            SeedStartReplayInputs {
                start: &start,
                boss_unlocks: BossUnlockState::default(),
                profile: &profile,
                source_playtime_seconds: None,
            },
        )
        .is_some());
        assert!(replay.terminal_game_over_pending);

        let proceed_action = TraceAction {
            step: 3,
            command: "PROCEED".to_owned(),
            command_meta: None,
            playtime_seconds: None,
        };
        let exit_post = TraceState {
            step: 3,
            message: json!({ "in_game": false }),
        };
        assert!(verify_seed_start_transition(
            &mut replay,
            &proceed_action,
            &exit_post,
            &[],
            &mut report,
            SeedStartReplayInputs {
                start: &start,
                boss_unlocks: BossUnlockState::default(),
                profile: &profile,
                source_playtime_seconds: None,
            },
        )
        .is_none());
        assert!(!replay.terminal_game_over_pending);

        // A second PROCEED after GAME_OVER already closed must fail closed.
        let duplicate_proceed = TraceAction {
            step: 4,
            command: "PROCEED".to_owned(),
            command_meta: None,
            playtime_seconds: None,
        };
        assert!(verify_seed_start_transition(
            &mut replay,
            &duplicate_proceed,
            &exit_post,
            &[],
            &mut report,
            SeedStartReplayInputs {
                start: &start,
                boss_unlocks: BossUnlockState::default(),
                profile: &profile,
                source_playtime_seconds: None,
            },
        )
        .is_some());
    }

    #[test]
    fn combat_loss_proceed_leaves_no_pending_game_over_and_rejects_duplicate_proceed() {
        let mut run = RunState::combat_fixture();
        run.current_act = 4;
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.hp = 0;
            combat.phase = sts_core::adapter_internals::CombatPhase::Lost;
        }
        let start = StartRunCommand {
            character: "IRONCLAD".to_owned(),
            ascension: 0,
            external_seed: "1".to_owned(),
            numeric_seed: 1,
            verification_starting_hp: 80,
        };
        let profile = TraceProfile {
            note_card: None,
            note_upgrades: 0,
            final_act_available: None,
        };
        let mut replay = StreamingSeedStartReplay {
            seed_sim: Some(run),
            terminal_game_over_pending: false,
            calling_bell_check_disarmed_act: None,
            calling_bell_ftue_open: false,
        };
        let mut report = SimRealReport {
            total_actions: 0,
            verified_actions: 0,
            terminal: false,
            failure: None,
            unexpected_diff: None,
        };
        let proceed_action = TraceAction {
            step: 1,
            command: "PROCEED".to_owned(),
            command_meta: None,
            playtime_seconds: None,
        };
        let exit_post = TraceState {
            step: 1,
            message: json!({ "in_game": false }),
        };
        assert!(verify_seed_start_transition(
            &mut replay,
            &proceed_action,
            &exit_post,
            &[],
            &mut report,
            SeedStartReplayInputs {
                start: &start,
                boss_unlocks: BossUnlockState::default(),
                profile: &profile,
                source_playtime_seconds: None,
            },
        )
        .is_none());
        assert!(!replay.terminal_game_over_pending);

        // Even in Act 4, a second PROCEED after combat-loss exit must fail closed.
        let duplicate = TraceAction {
            step: 2,
            command: "PROCEED".to_owned(),
            command_meta: None,
            playtime_seconds: None,
        };
        assert!(verify_seed_start_transition(
            &mut replay,
            &duplicate,
            &exit_post,
            &[],
            &mut report,
            SeedStartReplayInputs {
                start: &start,
                boss_unlocks: BossUnlockState::default(),
                profile: &profile,
                source_playtime_seconds: None,
            },
        )
        .is_some());
    }

    fn calling_bell_three_relic_reward_run() -> RunState {
        let mut run = RunState::seeded_ironclad(1, 0);
        run.phase = RunPhase::Reward;
        run.reward = Some(RewardScreen {
            continuation: RewardContinuation::Neow,
            choices: Vec::new(),
            queued_card_rewards: Vec::new(),
            gold_offer: 0,
            stolen_gold_offer: 0,
            potion_offer: None,
            potion_offers: Vec::new(),
            relic_offer: Some(Relic::BloodVial),
            pending_relic_offer: Some(Relic::Matryoshka),
            queued_relic_offers: vec![Relic::PeacePipe],
            boss_relic_choices: Vec::new(),
            card_reward_flow: sts_core::adapter_internals::CardRewardFlow::None,
        });
        run
    }

    fn deck_json_for_test(run: &RunState) -> Vec<Value> {
        run.deck
            .iter()
            .map(|card| {
                json!({
                    "id": simulated_card_projection_key(card),
                    "upgrades": card.upgrades,
                })
            })
            .collect()
    }

    fn calling_bell_ftue_trace_state(run: &RunState) -> TraceState {
        TraceState {
            step: 0,
            message: json!({
                "in_game": true,
                "available_commands": ["key", "click", "wait", "state", "profile", "abandon"],
                "game_state": {
                    "screen_type": "NONE",
                    "screen_name": "FTUE",
                    "is_screen_up": true,
                    "act": run.current_act,
                    "floor": run.current_floor,
                    "gold": run.gold,
                    "current_hp": run.hp,
                    "max_hp": run.max_hp,
                    "deck": deck_json_for_test(run),
                    "relics": run.relics.iter().map(|relic| {
                        json!({ "id": relic_key_trace_name(*relic) })
                    }).collect::<Vec<_>>(),
                    "choice_list": Value::Null,
                }
            }),
        }
    }

    fn calling_bell_combat_reward_trace_state(run: &RunState) -> TraceState {
        let reward = run.reward.as_ref().expect("reward screen");
        let rewards = reward
            .relic_offer
            .iter()
            .chain(reward.pending_relic_offer.iter())
            .chain(reward.queued_relic_offers.iter())
            .map(|relic| {
                json!({
                    "reward_type": "RELIC",
                    "relic": { "id": relic_key_trace_name(*relic) },
                })
            })
            .collect::<Vec<_>>();
        TraceState {
            step: 0,
            message: json!({
                "in_game": true,
                "available_commands": ["choose", "proceed", "key", "click", "wait", "state", "profile", "abandon"],
                "game_state": {
                    "screen_type": "COMBAT_REWARD",
                    "screen_name": "COMBAT_REWARD",
                    "is_screen_up": true,
                    "act": run.current_act,
                    "floor": run.current_floor,
                    "gold": run.gold,
                    "current_hp": run.hp,
                    "max_hp": run.max_hp,
                    "deck": deck_json_for_test(run),
                    "relics": run.relics.iter().map(|relic| {
                        json!({ "id": relic_key_trace_name(*relic) })
                    }).collect::<Vec<_>>(),
                    "choice_list": vec!["relic"; rewards.len()],
                    "screen_state": {
                        "rewards": rewards,
                    },
                }
            }),
        }
    }

    fn test_replay_inputs() -> (StartRunCommand, TraceProfile) {
        (
            StartRunCommand {
                character: "IRONCLAD".to_owned(),
                ascension: 0,
                external_seed: "1".to_owned(),
                numeric_seed: 1,
                verification_starting_hp: 80,
            },
            TraceProfile {
                note_card: None,
                note_upgrades: 0,
                final_act_available: None,
            },
        )
    }

    fn test_report() -> SimRealReport {
        SimRealReport {
            total_actions: 0,
            verified_actions: 0,
            terminal: false,
            failure: None,
            unexpected_diff: None,
        }
    }

    fn test_action(step: u32, command: &str) -> TraceAction {
        TraceAction {
            step,
            command: command.to_owned(),
            command_meta: None,
            playtime_seconds: None,
        }
    }

    #[test]
    fn calling_bell_ftue_dismiss_click_bounds() {
        assert!(is_calling_bell_ftue_dismiss_click(
            "CLICK LEFT 1080 700 250"
        ));
        assert!(is_calling_bell_ftue_dismiss_click("click left 970.5 670.5"));
        assert!(is_calling_bell_ftue_dismiss_click(
            "CLICK LEFT 1189.5 729.5 0"
        ));
        // Exact perimeter coordinates miss Hitbox.update's strict inequalities.
        assert!(!is_calling_bell_ftue_dismiss_click(
            "CLICK LEFT 970 700 250"
        ));
        assert!(!is_calling_bell_ftue_dismiss_click(
            "CLICK LEFT 1190 700 250"
        ));
        assert!(!is_calling_bell_ftue_dismiss_click(
            "CLICK LEFT 1080 670 250"
        ));
        assert!(!is_calling_bell_ftue_dismiss_click(
            "CLICK LEFT 1080 730 250"
        ));
        assert!(!is_calling_bell_ftue_dismiss_click(
            "CLICK RIGHT 1080 700 250"
        ));
        assert!(!is_calling_bell_ftue_dismiss_click(
            "CLICK LEFT NaN 700 250"
        ));
        assert!(!is_calling_bell_ftue_dismiss_click(
            "CLICK LEFT 1080 inf 250"
        ));
        assert!(!is_calling_bell_ftue_dismiss_click(
            "CLICK LEFT 1080 700 -1"
        ));
        assert!(!is_calling_bell_ftue_dismiss_click(
            "CLICK LEFT 1080 700 nope"
        ));
        assert!(!is_calling_bell_ftue_dismiss_click(
            "CLICK LEFT 1080 700 250 extra"
        ));
        assert!(!is_calling_bell_ftue_dismiss_click("PROCEED"));
    }

    #[test]
    fn calling_bell_ftue_opens_on_first_proceed_and_respects_room_short_circuits() {
        let mut run = calling_bell_three_relic_reward_run();
        assert!(should_open_calling_bell_ftue(&run, None));
        assert!(!should_open_calling_bell_ftue(&run, Some(run.current_act)));

        // Advancing to a new act constructs a new ProceedButton with callingBellCheck = true.
        run.current_act = 2;
        assert!(should_open_calling_bell_ftue(&run, Some(1)));

        // EventRoom short-circuits before callingBellCheck (unlike NeowRoom).
        run.reward.as_mut().unwrap().continuation = RewardContinuation::Event;
        assert!(!should_open_calling_bell_ftue(&run, None));
        run.reward.as_mut().unwrap().continuation = RewardContinuation::Map;
        assert!(!should_open_calling_bell_ftue(&run, None));

        // MonsterRoomBoss short-circuits before callingBellCheck, while TreasureRoomBoss runs it.
        let mut boss_run = RunState::seeded_ironclad(1, 0);
        let boss_node = boss_run
            .map
            .as_ref()
            .expect("map")
            .map
            .nodes
            .iter()
            .find(|node| node.room_kind == RoomKind::Boss)
            .expect("boss node")
            .id;
        boss_run.map.as_mut().expect("map").current_node = boss_node;
        boss_run.phase = RunPhase::Reward;
        boss_run.boss_chest_opened = false;
        boss_run.reward = Some(RewardScreen {
            continuation: RewardContinuation::Treasure,
            choices: Vec::new(),
            queued_card_rewards: Vec::new(),
            gold_offer: 0,
            stolen_gold_offer: 0,
            potion_offer: None,
            potion_offers: Vec::new(),
            relic_offer: Some(Relic::BloodVial),
            pending_relic_offer: Some(Relic::Matryoshka),
            queued_relic_offers: vec![Relic::PeacePipe],
            boss_relic_choices: Vec::new(),
            card_reward_flow: sts_core::adapter_internals::CardRewardFlow::None,
        });
        assert!(!should_open_calling_bell_ftue(&boss_run, None));
        boss_run.boss_chest_opened = true;
        assert!(should_open_calling_bell_ftue(&boss_run, None));

        // Taking one relic drops the count below 3, so ProceedButton skips the FTUE.
        boss_run
            .reward
            .as_mut()
            .unwrap()
            .queued_relic_offers
            .clear();
        assert!(!should_open_calling_bell_ftue(&boss_run, None));
    }

    #[test]
    fn calling_bell_ftue_replay_lifecycle_rollback_and_fail_closed_guards() {
        let run = calling_bell_three_relic_reward_run();
        let ftue_post = calling_bell_ftue_trace_state(&run);
        let reward_post = calling_bell_combat_reward_trace_state(&run);
        let (start, profile) = test_replay_inputs();
        let make_inputs = || SeedStartReplayInputs {
            start: &start,
            boss_unlocks: BossUnlockState::default(),
            profile: &profile,
            source_playtime_seconds: None,
        };
        let mut state = StreamingSeedStartReplay {
            seed_sim: Some(run.clone()),
            terminal_game_over_pending: false,
            calling_bell_check_disarmed_act: None,
            calling_bell_ftue_open: false,
        };
        let fake_rng = [
            sts_core::adapter_internals::ExternalRngInput::CardGroupGetRandomCardByType {
                state: sts_core::adapter_internals::MathUtilsRngState {
                    state0: 1,
                    state1: 2,
                },
                range_inclusive: 1,
            },
        ];

        // Projection diff on opening PROCEED rolls back without disarming or opening FTUE.
        let mut report = test_report();
        let diff_boundary = verify_seed_start_transition(
            &mut state,
            &test_action(4, "PROCEED"),
            &reward_post,
            &[],
            &mut report,
            make_inputs(),
        );
        assert!(diff_boundary.is_some());
        assert!(!state.calling_bell_ftue_open);
        assert_eq!(state.calling_bell_check_disarmed_act, None);

        // Missing available_commands fails closed on FTUE projection.
        let mut missing_avail_post = ftue_post.clone();
        missing_avail_post
            .message
            .as_object_mut()
            .unwrap()
            .remove("available_commands");
        let mut report = test_report();
        assert!(verify_seed_start_transition(
            &mut state,
            &test_action(4, "PROCEED"),
            &missing_avail_post,
            &[],
            &mut report,
            make_inputs(),
        )
        .is_some());
        assert!(!state.calling_bell_ftue_open);
        assert_eq!(state.calling_bell_check_disarmed_act, None);

        // Opening PROCEED rejects external RNG and trailing arguments.
        let mut report = test_report();
        assert!(verify_seed_start_transition(
            &mut state,
            &test_action(5, "PROCEED"),
            &ftue_post,
            &fake_rng,
            &mut report,
            make_inputs(),
        )
        .is_some());
        assert!(!state.calling_bell_ftue_open);
        assert!(verify_seed_start_transition(
            &mut state,
            &test_action(5, "PROCEED extra"),
            &ftue_post,
            &[],
            &mut report,
            make_inputs(),
        )
        .is_some());
        assert!(!state.calling_bell_ftue_open);

        // First PROCEED with 3 relic rewards opens the FTUE without advancing run state.
        let mut report = test_report();
        let boundary = verify_seed_start_transition(
            &mut state,
            &test_action(5, "PROCEED"),
            &ftue_post,
            &[],
            &mut report,
            make_inputs(),
        );
        assert!(
            boundary.is_none(),
            "expected FTUE open to pass: {boundary:?}"
        );
        assert!(state.calling_bell_ftue_open);
        assert_eq!(state.calling_bell_check_disarmed_act, Some(run.current_act));
        assert_eq!(state.seed_sim.as_ref(), Some(&run));

        // WAIT while FTUE is open keeps FTUE open, verifies NONE/FTUE, and rejects external RNG.
        let boundary = verify_seed_start_transition(
            &mut state,
            &test_action(6, "WAIT 30"),
            &ftue_post,
            &[],
            &mut report,
            make_inputs(),
        );
        assert!(
            boundary.is_none(),
            "expected WAIT during FTUE to pass: {boundary:?}"
        );
        assert!(state.calling_bell_ftue_open);
        assert!(verify_seed_start_transition(
            &mut state,
            &test_action(6, "WAIT 30"),
            &ftue_post,
            &fake_rng,
            &mut report,
            make_inputs(),
        )
        .is_some());
        assert!(state.calling_bell_ftue_open);

        // Non-dismiss commands and bad clicks fail closed while FTUE is open.
        for bad_cmd in [
            "PROCEED",
            "CHOOSE 0",
            "CLICK LEFT 100 100 250",
            "CLICK LEFT 970 700 250",
        ] {
            let boundary = verify_seed_start_transition(
                &mut state,
                &test_action(7, bad_cmd),
                &ftue_post,
                &[],
                &mut report,
                make_inputs(),
            );
            assert!(
                boundary.is_some(),
                "expected {bad_cmd:?} to fail closed while FTUE is open"
            );
            assert!(state.calling_bell_ftue_open);
        }

        // Dismiss CLICK rejects external RNG and rolls back on projection diff.
        assert!(verify_seed_start_transition(
            &mut state,
            &test_action(8, "CLICK LEFT 1080 700 250"),
            &reward_post,
            &fake_rng,
            &mut report,
            make_inputs(),
        )
        .is_some());
        assert!(state.calling_bell_ftue_open);
        let mut diff_report = test_report();
        assert!(verify_seed_start_transition(
            &mut state,
            &test_action(8, "CLICK LEFT 1080 700 250"),
            &ftue_post,
            &[],
            &mut diff_report,
            make_inputs(),
        )
        .is_some());
        assert!(state.calling_bell_ftue_open);

        // Clicking GotItButton dismisses the FTUE back to COMBAT_REWARD with all 3 relics intact.
        let boundary = verify_seed_start_transition(
            &mut state,
            &test_action(8, "CLICK LEFT 1080 700 250"),
            &reward_post,
            &[],
            &mut report,
            make_inputs(),
        );
        assert!(
            boundary.is_none(),
            "expected FTUE dismiss to pass: {boundary:?}"
        );
        assert!(!state.calling_bell_ftue_open);
        assert_eq!(state.calling_bell_check_disarmed_act, Some(run.current_act));

        // Second PROCEED in the same act advances to MAP instead of reopening the FTUE.
        let expected_after_proceed =
            apply_run_decision_action(&run, RunDecisionAction::Run(RunAction::Proceed))
                .expect("proceed from Neow reward");
        let map_subset = seed_start_simulated_map_return(&expected_after_proceed).unwrap();
        let map_post = TraceState {
            step: 9,
            message: json!({
                "in_game": true,
                "available_commands": ["choose", "return", "key", "click", "wait", "state", "profile", "abandon"],
                "game_state": {
                    "screen_type": "MAP",
                    "act": expected_after_proceed.current_act,
                    "floor": expected_after_proceed.current_floor,
                    "gold": expected_after_proceed.gold,
                    "current_hp": expected_after_proceed.hp,
                    "max_hp": expected_after_proceed.max_hp,
                    "deck": deck_json_for_test(&expected_after_proceed),
                    "relics": expected_after_proceed.relics.iter().map(|relic| {
                        json!({ "id": relic_key_trace_name(*relic) })
                    }).collect::<Vec<_>>(),
                    "choice_list": map_subset["choices"].clone(),
                    "screen_state": {
                        "first_node_chosen": map_subset["first_node_chosen"].clone(),
                        "current_node": map_subset["current_node"].clone(),
                        "next_nodes": map_subset["next_nodes"].clone(),
                    },
                }
            }),
        };
        let boundary = verify_seed_start_transition(
            &mut state,
            &test_action(9, "PROCEED"),
            &map_post,
            &[],
            &mut report,
            make_inputs(),
        );
        assert!(
            boundary.is_none(),
            "expected second PROCEED to advance to MAP: {boundary:?}"
        );
        assert!(!state.calling_bell_ftue_open);
        assert_eq!(state.seed_sim.as_ref().unwrap().phase, RunPhase::Idle);
    }

    #[test]
    fn gambling_chip_turn1_debug_intent_masks_only_intent_and_keeps_move_id_strict() {
        let mut run = RunState::combat_fixture();
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.relic_counters.player_turns_started = 1;
            combat.decision = Some(
                sts_core::adapter_internals::CombatDecisionState::ExhaustSelect {
                    state: sts_core::adapter_internals::combat::ExhaustSelectState {
                        purpose: ExhaustSelectPurpose::GamblingChip,
                        source_card_id: None,
                        source_card: None,
                        source_card_force_exhaust: false,
                        selected_hand_indices: Vec::new(),
                        interrupted_by_cultist_potion: false,
                        pending_actions: Default::default(),
                    },
                },
            );
        }
        let mut observed = json!({
            "monsters": [
                { "name": "Centurion", "intent": "DEBUG", "move_id": 1, "current_hp": 76 }
            ]
        });
        let mut simulated = json!({
            "monsters": [
                { "name": "Centurion", "intent": "ATTACK", "move_id": 1, "current_hp": 76 }
            ]
        });
        mask_gambling_chip_pre_show_intent_debug(&run, &mut observed, &mut simulated);
        assert_eq!(observed, simulated);
        assert_eq!(observed["monsters"][0]["move_id"], 1);
        assert!(observed["monsters"][0].get("intent").is_none());

        // Mismatched move_id must still fail comparison.
        let mut obs_bad = json!({
            "monsters": [
                { "name": "Centurion", "intent": "DEBUG", "move_id": 2, "current_hp": 76 }
            ]
        });
        let mut sim_bad = json!({
            "monsters": [
                { "name": "Centurion", "intent": "ATTACK", "move_id": 1, "current_hp": 76 }
            ]
        });
        mask_gambling_chip_pre_show_intent_debug(&run, &mut obs_bad, &mut sim_bad);
        assert_ne!(obs_bad, sim_bad);
    }
}
