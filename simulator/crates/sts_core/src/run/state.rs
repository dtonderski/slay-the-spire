use crate::{
    card::{CardInstance, CardType},
    combat::state::{PlayerAuthorityState, BASE_PLAYER_ENERGY},
    combat::{CombatDecisionState, CombatRngState, CombatState},
    content::cards::{
        card_instance_after_upgrades, card_instance_is_upgradeable, card_type_and_rarity,
        get_card_definition, is_basic_starter_card, is_curse_content_id, upgrade_card_instance,
        validate_searing_blow_metadata, SEARING_BLOW_PLUS_ID,
    },
    content::character::IRONCLAD_A0_BASE_HP,
    content::reward_pool::ironclad_reward_card_rarity,
    content::shop_pool::{
        colorless_discovery_card_choices, discovery_card_choices, shop_card_is_colorless,
        shop_card_type,
    },
    ids::{
        card_instance_id_is_supported, reserve_card_instance_id_range, CardId, ContentId,
        MapNodeId, MonsterId,
    },
    map::{MapRunState, RoomKind, TargetMapAct},
    potion::{Potion, MAX_POTIONS},
    relic::{
        apply_start_of_combat_relics, checked_add_relic_strength,
        combat_healing_amount_with_relics, initialize_ironclad_relic_pools, Relic, RelicPoolState,
        RelicSpawnContext, ANCIENT_TEA_SET_ENERGY, BLOODY_IDOL_HEAL, BUSTED_CROWN_ENERGY,
        CERAMIC_FISH_GOLD, COFFEE_DRIPPER_ENERGY, DARKSTONE_PERIAPT_MAX_HP,
        DU_VU_DOLL_STRENGTH_PER_CURSE, ECTOPLASM_ENERGY, ETERNAL_FEATHER_HEAL_PER_FIVE_CARDS,
        FUSION_HAMMER_ENERGY, GIRYA_MAX_LIFTS, HAPPY_FLOWER_THRESHOLD, INCENSE_BURNER_THRESHOLD,
        INK_BOTTLE_THRESHOLD, LEES_WAFFLE_MAX_HP, MANGO_MAX_HP, MARK_OF_PAIN_ENERGY,
        MATRYOSHKA_MAX_CHESTS, MAW_BANK_GOLD, NUNCHAKU_THRESHOLD, OLD_COIN_GOLD, OMAMORI_CHARGES,
        ORRERY_CARD_REWARDS, PANTOGRAPH_HEAL, PEAR_MAX_HP, PEN_NIB_THRESHOLD,
        PHILOSOPHERS_STONE_ENERGY, PHILOSOPHERS_STONE_MONSTER_STRENGTH, POTION_BELT_SLOTS,
        PRESERVED_INSECT_HP_DENOMINATOR, PRESERVED_INSECT_HP_NUMERATOR, RUNIC_DOME_ENERGY,
        SLAVERS_COLLAR_ENERGY, SLING_OF_COURAGE_STRENGTH, SOZU_ENERGY, SSSERPENT_HEAD_GOLD,
        STRAWBERRY_MAX_HP, TINY_CHEST_THRESHOLD, TINY_HOUSE_GOLD, TINY_HOUSE_MAX_HP,
        VELVET_CHOKER_ENERGY, WING_BOOTS_CHARGES,
    },
    rng::{
        rng_counter_is_supported, ExternalRngInput, ExternalRngKind, JavaRng, RngTraceStream,
        StsRng, TrainingExternalRng,
    },
    SimError, SimResult,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, num::NonZeroU8};

#[cfg(test)]
thread_local! {
    static FULL_VALIDATION_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_full_validation_count() {
    FULL_VALIDATION_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
pub(crate) fn full_validation_count() -> usize {
    FULL_VALIDATION_COUNT.with(std::cell::Cell::get)
}

pub use crate::content::encounters::{Act1Boss, Act3Boss};

pub const STARTING_GOLD: i32 = 99;
const ENCHIRIDION_HAND_LIMIT: usize = 10;
pub(crate) const NEOW_LAMENT_COMBATS: u32 = 3;

fn default_energy_per_turn() -> i32 {
    BASE_PLAYER_ENERGY
}

fn checked_combat_initialization_add(value: i32, amount: i32) -> SimResult<i32> {
    value.checked_add(amount).ok_or(SimError::InvalidState(
        "combat integer addition overflows i32",
    ))
}

fn checked_run_add(value: i32, amount: i32) -> SimResult<i32> {
    value
        .checked_add(amount)
        .ok_or(SimError::InvalidState("run integer addition overflows i32"))
}

fn checked_run_sub(value: i32, amount: i32) -> SimResult<i32> {
    value.checked_sub(amount).ok_or(SimError::InvalidState(
        "run integer subtraction overflows i32",
    ))
}

/// Persistent energy bonus from ownership, excluding combat-start bonuses.
pub fn relic_pickup_energy(key: Relic) -> Option<i32> {
    Some(match key {
        Relic::VelvetChoker => VELVET_CHOKER_ENERGY,
        Relic::CoffeeDripper => COFFEE_DRIPPER_ENERGY,
        Relic::MarkOfPain => MARK_OF_PAIN_ENERGY,
        Relic::FusionHammer => FUSION_HAMMER_ENERGY,
        Relic::Sozu => SOZU_ENERGY,
        Relic::BustedCrown => BUSTED_CROWN_ENERGY,
        Relic::PhilosophersStone => PHILOSOPHERS_STONE_ENERGY,
        Relic::CursedKey => 1,
        Relic::Ectoplasm => ECTOPLASM_ENERGY,
        Relic::RunicDome => RUNIC_DOME_ENERGY,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_obtain_omamori_metadata_must_match_pending_cards() {
        let mut run = RunState::map_fixture();
        run.pending_obtain_cards = vec![crate::content::cards::INJURY_ID];
        assert_eq!(
            run.validate(),
            Err(SimError::InvalidState(
                "pending obtain Omamori metadata does not match pending cards"
            ))
        );
        run.pending_obtain_cards_bypass_omamori = vec![true, false];
        assert_eq!(
            run.validate(),
            Err(SimError::InvalidState(
                "pending obtain Omamori metadata does not match pending cards"
            ))
        );
    }

    #[test]
    fn tiny_house_upgrades_the_target_starter_instance_on_session32_seed() {
        let mut run = RunState::seeded_ironclad(5_556_398_760_754_084_786_u64, 0);
        // Exordium's source-backed music draw precedes Neow's relic onEquip.
        assert_eq!(run.misc_rng_counter, 1);
        run.relics = vec![Relic::BurningBlood];

        let reward = crate::run::neow::apply_neow_boss_swap(&mut run)
            .expect("seed-start fixture can allocate its boss relic reward");
        assert_eq!(reward.relic, Relic::TinyHouse);

        let upgraded = run
            .deck
            .iter()
            .filter(|card| {
                matches!(
                    card.content_id,
                    id if id == crate::content::cards::STRIKE_R_PLUS_ID
                        || id == crate::content::cards::DEFEND_R_PLUS_ID
                        || id == crate::content::cards::BASH_PLUS_ID
                )
            })
            .map(|card| (card.id, card.content_id))
            .collect::<Vec<_>>();
        assert_eq!(
            upgraded,
            vec![(CardId::new(2), crate::content::cards::STRIKE_R_PLUS_ID)]
        );
        assert_eq!(
            run.reward.as_ref().and_then(|reward| reward.potion_offer),
            Some(Potion::Colorless)
        );
        assert_eq!(
            run.reward.as_ref().map(|reward| reward.continuation),
            Some(RewardContinuation::Neow)
        );
    }

    #[test]
    fn fresh_fidl01448_tiny_house_upgrades_the_third_starter_strike() {
        let run = RunState::seeded_ironclad(34_961_238_663_548, 0);
        assert_eq!(run.misc_rng_counter, 1);

        let talked =
            crate::apply_event_action(&run, crate::EventAction::Choose { choice_index: 0 })
                .expect("Neow talk opens the option screen");
        let next =
            crate::apply_event_action(&talked, crate::EventAction::Choose { choice_index: 3 })
                .expect("Neow boss-swap option resolves");

        assert_eq!(next.relics, vec![Relic::TinyHouse]);
        assert_eq!(next.deck[1].content_id, crate::content::cards::STRIKE_R_ID);
        assert_eq!(
            next.deck[2].content_id,
            crate::content::cards::STRIKE_R_PLUS_ID
        );
        assert_eq!(next.deck[3].content_id, crate::content::cards::STRIKE_R_ID);
        assert_eq!(
            next.reward.as_ref().and_then(|reward| reward.potion_offer),
            Some(Potion::BlessingOfTheForge)
        );
    }

    #[test]
    fn seeded_ironclad_uses_canonical_state_without_the_map_fixture() {
        let run = RunState::seeded_ironclad(22_079_335_079, 10);
        let fixture = RunState::map_fixture();

        run.validate().expect("seeded production run is valid");
        assert_eq!(run.phase, RunPhase::Event);
        assert_eq!(run.ascension, 10);
        assert_eq!(
            run.deck,
            crate::content::deck::ironclad_starter_deck_for_ascension(10)
        );
        assert_eq!(run.relics, vec![Relic::BurningBlood]);
        assert_ne!(run.map, fixture.map);
    }

    #[test]
    fn card_random_floor_seed_wraps_in_every_build_profile() {
        let mut run = RunState::seeded_ironclad(1, 0);
        run.reward_rng_seed = u64::MAX;
        run.current_floor = 1;

        assert_eq!(run.rng_stream_state(RunRngStream::CardRandom).seed, 0);
    }

    #[test]
    fn run_validation_rejects_card_ids_outside_the_allocation_domain() {
        let mut run = RunState::map_fixture();
        run.deck[0].id = CardId::new(0);
        assert_eq!(
            run.validate(),
            Err(SimError::InvalidState(
                "card instance ID is outside the supported allocation range"
            ))
        );

        run.deck[0].id = CardId::new(i64::MAX as u64 + 1);
        assert_eq!(
            run.validate(),
            Err(SimError::InvalidState(
                "card instance ID is outside the supported allocation range"
            ))
        );
    }

    #[test]
    fn run_validation_rejects_combat_local_rampage_metadata() {
        let mut run = RunState::map_fixture();
        run.deck[0].rampage_damage_bonus = 5;

        assert_eq!(
            run.validate(),
            Err(SimError::InvalidState(
                "run card retains a combat-local Rampage damage bonus"
            ))
        );
    }

    #[test]
    fn run_validation_rejects_combat_local_card_cost_metadata() {
        let mut temp_cost = RunState::map_fixture();
        temp_cost.deck[0].temp_cost = Some(0);
        assert_eq!(
            temp_cost.validate(),
            Err(SimError::InvalidState(
                "run card retains combat-local temporary cost metadata"
            ))
        );

        let mut combat_only = RunState::map_fixture();
        combat_only.deck[0].combat_only = true;
        assert_eq!(
            combat_only.validate(),
            Err(SimError::InvalidState("run card is marked as combat-only"))
        );

        let mut reduction = RunState::map_fixture();
        reduction.deck[0].blood_for_blood_cost_reduction = 1;
        assert_eq!(
            reduction.validate(),
            Err(SimError::InvalidState(
                "run card retains combat-local Blood for Blood cost reduction"
            ))
        );

        let mut steam = RunState::map_fixture();
        steam.deck[0].steam_barrier_block_reduction = 1;
        assert_eq!(
            steam.validate(),
            Err(SimError::InvalidState(
                "run card retains combat-local Steam Barrier block reduction"
            ))
        );
    }

    #[test]
    fn run_validation_rejects_unrepresentable_note_card_upgrades() {
        let mut run = RunState::map_fixture();
        run.note_card_content_id = Some(crate::content::cards::BASH_ID);
        run.note_card_upgrades = 2;

        assert_eq!(
            run.validate(),
            Err(SimError::InvalidState(
                "card upgrade count exceeds its content upgrade path"
            ))
        );

        run.note_card_content_id = Some(crate::content::cards::SEARING_BLOW_PLUS_ID);
        run.note_card_upgrades = 0;
        assert_eq!(
            run.validate(),
            Err(SimError::InvalidState(
                "Searing Blow+ is missing its upgrade count"
            ))
        );
    }

    #[test]
    fn run_validation_rejects_rng_counters_outside_the_target_domain() {
        let mut run = RunState::map_fixture();
        run.monster_rng_counter = i32::MAX as u32 + 1;

        assert_eq!(
            run.validate(),
            Err(SimError::InvalidState(
                "run RNG counter exceeds the target signed range"
            ))
        );
    }

    #[test]
    fn run_validation_rejects_invalid_pending_event_combat_rewards() {
        let mut negative_gold = RunState::map_fixture();
        negative_gold.pending_event_combat_gold_offer = -1;
        assert_eq!(
            negative_gold.validate(),
            Err(SimError::InvalidState(
                "pending event combat gold reward is negative"
            ))
        );

        let mut stale_gold = RunState::map_fixture();
        stale_gold.pending_event_combat_gold_offer = 25;
        assert_eq!(
            stale_gold.validate(),
            Err(SimError::InvalidState(
                "pending event combat reward exists outside combat"
            ))
        );

        let mut stale_relic = RunState::map_fixture();
        stale_relic.pending_event_combat_relic_offer = Some(Relic::OddMushroom);
        assert_eq!(
            stale_relic.validate(),
            Err(SimError::InvalidState(
                "pending event combat reward exists outside combat"
            ))
        );

        let mut stale_combat_obtain = RunState::map_fixture();
        stale_combat_obtain
            .pending_combat_obtain_cards
            .push(crate::content::cards::PARASITE_ID);
        assert_eq!(
            stale_combat_obtain.validate(),
            Err(SimError::InvalidState(
                "pending combat card obtain exists outside combat"
            ))
        );

        let mut combat = RunState::map_fixture();
        combat.phase = RunPhase::Combat;
        combat
            .install_combat_owner(CombatState::initial_fixture())
            .expect("combat owner installs");
        combat.pending_event_combat_gold_offer = 25;
        combat.pending_event_combat_relic_offer = Some(Relic::OddMushroom);
        combat
            .validate()
            .expect("pending event rewards are valid during their combat");
    }

    #[test]
    fn run_validation_rejects_consumed_or_impossible_relic_counters() {
        let mut run = RunState::map_fixture();
        run.tiny_chest_counter = TINY_CHEST_THRESHOLD - 1;
        run.wing_boots_charges = u32::from(WING_BOOTS_CHARGES);
        run.validate().expect("stable counter maxima are valid");

        run.tiny_chest_counter = TINY_CHEST_THRESHOLD;
        assert_eq!(
            run.validate(),
            Err(SimError::InvalidState(
                "run relic counter is outside its stable range"
            ))
        );

        run.tiny_chest_counter = 0;
        run.wing_boots_charges = u32::from(WING_BOOTS_CHARGES) + 1;
        assert_eq!(
            run.validate(),
            Err(SimError::InvalidState(
                "run relic counter is outside its stable range"
            ))
        );
    }

    #[test]
    fn run_validation_rejects_active_neows_lament_without_owned_identity() {
        let mut run = RunState::map_fixture();
        run.neow_lament_combats_remaining = 1;

        assert_eq!(
            run.validate(),
            Err(SimError::InvalidState(
                "active Neow's Lament counter has no owned relic"
            ))
        );
    }

    #[test]
    fn healing_at_the_target_integer_limit_clamps_without_overflow() {
        let mut run = RunState::map_fixture();
        run.max_hp = i32::MAX;
        run.hp = i32::MAX - 2;

        run.heal_player(10).expect("healing remains representable");

        assert_eq!(run.hp, i32::MAX);
        run.validate().expect("clamped healing remains valid");
    }

    #[test]
    fn gold_gain_and_floor_relic_overflow_roll_back_exactly() {
        let mut direct = RunState::map_fixture();
        direct.gold = i32::MAX;
        let direct_before = direct.clone();
        assert_eq!(
            direct.gain_gold(1),
            Err(SimError::InvalidState("run integer addition overflows i32"))
        );
        assert_eq!(direct, direct_before);

        let mut late_failure = RunState::map_fixture();
        late_failure.gold = 100;
        late_failure.max_hp = i32::MAX;
        late_failure.hp = i32::MIN;
        late_failure.relics.push(Relic::BloodyIdol);
        let late_before = late_failure.clone();
        assert_eq!(
            late_failure.gain_gold(1),
            Err(SimError::InvalidState("run HP difference overflows i32"))
        );
        assert_eq!(late_failure, late_before);

        let mut floor = RunState::map_fixture();
        floor.gold = i32::MAX - MAW_BANK_GOLD;
        floor.current_room_override = Some(RoomKind::Event);
        floor.relics.extend([Relic::MawBank, Relic::SsserpentHead]);
        let floor_before = floor.clone();
        assert_eq!(
            floor.apply_floor_entry_relics(),
            Err(SimError::InvalidState("run integer addition overflows i32"))
        );
        assert_eq!(floor, floor_before);
    }

    #[test]
    fn immediate_neow_reward_rejects_overflow_and_wrong_reward_kind() {
        let mut run = RunState::map_fixture();
        run.max_hp = i32::MAX;
        let before = run.clone();
        assert_eq!(
            crate::run::neow::apply_neow_simple_reward(
                &mut run,
                crate::run::neow::NeowRewardType::TenPercentHpBonus,
            ),
            Err(SimError::InvalidState("run integer addition overflows i32"))
        );
        assert_eq!(run, before);

        assert_eq!(
            crate::run::neow::apply_neow_simple_reward(
                &mut run,
                crate::run::neow::NeowRewardType::BossRelic,
            ),
            Err(SimError::IllegalAction(
                "Neow reward is not a simple immediate reward"
            ))
        );
        assert_eq!(run, before);
    }

    #[test]
    fn max_hp_gain_and_floor_advance_reject_overflow_atomically() {
        let mut max_hp = RunState::map_fixture();
        max_hp.max_hp = i32::MAX;
        let max_hp_before = max_hp.clone();
        assert_eq!(
            max_hp.gain_max_hp(1),
            Err(SimError::InvalidState("run integer addition overflows i32"))
        );
        assert_eq!(max_hp, max_hp_before);

        let mut current_hp = RunState::map_fixture();
        current_hp.hp = i32::MAX;
        let current_hp_before = current_hp.clone();
        assert_eq!(
            current_hp.gain_max_hp(1),
            Err(SimError::InvalidState("run integer addition overflows i32"))
        );
        assert_eq!(current_hp, current_hp_before);

        assert_eq!(
            current_hp.gain_max_hp(-1),
            Err(SimError::IllegalAction("max HP gain cannot be negative"))
        );
        assert_eq!(current_hp, current_hp_before);

        let mut floor = RunState::map_fixture();
        floor.current_floor = i32::MAX;
        let floor_before = floor.clone();
        assert_eq!(
            floor.advance_floor(),
            Err(SimError::InvalidState("run integer addition overflows i32"))
        );
        assert_eq!(floor, floor_before);
    }

    #[test]
    fn max_hp_increase_without_healing_preserves_current_hp() {
        let mut run = RunState::map_fixture();
        run.hp = 10;
        run.max_hp = 80;

        run.increase_max_hp_without_healing(2)
            .expect("max HP increase succeeds");

        assert_eq!(run.hp, 10);
        assert_eq!(run.max_hp, 82);
    }

    #[test]
    fn relic_integer_overflow_is_rejected_without_mutating_run() {
        let mut hp_run = RunState::map_fixture();
        hp_run.max_hp = i32::MAX;
        let hp_before = hp_run.clone();
        assert_eq!(
            hp_run.gain_relic(Relic::Strawberry),
            Err(SimError::InvalidState("run integer addition overflows i32"))
        );
        assert_eq!(hp_run, hp_before);

        let mut energy_run = RunState::map_fixture();
        energy_run.energy_per_turn = i32::MAX;
        let energy_before = energy_run.clone();
        assert_eq!(
            energy_run.gain_relic(Relic::CoffeeDripper),
            Err(SimError::InvalidState("run integer addition overflows i32"))
        );
        assert_eq!(energy_run, energy_before);

        let mut gold_run = RunState::map_fixture();
        gold_run.gold = i32::MAX;
        let gold_before = gold_run.clone();
        assert_eq!(
            gold_run.gain_relic(Relic::OldCoin),
            Err(SimError::InvalidState("run integer addition overflows i32"))
        );
        assert_eq!(gold_run, gold_before);

        let mut reward_run = RunState::map_fixture();
        reward_run.reward = Some(RewardScreen {
            continuation: RewardContinuation::None,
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
            card_reward_flow: CardRewardFlow::pending(u8::MAX),
        });
        let reward_before = reward_run.clone();
        assert_eq!(
            reward_run.gain_relic(Relic::TinyHouse),
            Err(SimError::InvalidState("card reward count overflows u8"))
        );
        assert_eq!(reward_run, reward_before);
    }

    #[test]
    fn prismatic_shard_derives_initial_orb_slot_during_run_combat_init() {
        let mut run = RunState::map_fixture();
        run.relics.push(Relic::PrismaticShard);
        let mut base = CombatState::cultist_fixture();
        base.max_orbs = 0;

        let combat = run.init_combat(base).expect("combat initializes");

        assert_eq!(combat.max_orbs, 1);
        assert!(combat.orbs.is_empty());
    }

    #[test]
    fn prismatic_shard_preserves_existing_orb_slots_during_run_combat_init() {
        let mut run = RunState::map_fixture();
        run.relics.push(Relic::PrismaticShard);
        let mut base = CombatState::cultist_fixture();
        base.max_orbs = 3;

        let combat = run.init_combat(base).expect("combat initializes");

        assert_eq!(combat.max_orbs, 3);
    }

    #[test]
    fn snecko_eye_does_not_grant_energy() {
        let mut run = RunState::map_fixture();

        run.gain_relic(Relic::SneckoEye)
            .expect("Snecko Eye pickup succeeds");
        let combat = run
            .init_combat(CombatState::cultist_fixture())
            .expect("combat initializes");

        assert_eq!(run.energy_per_turn, BASE_PLAYER_ENERGY);
        assert_eq!(combat.player.max_energy, BASE_PLAYER_ENERGY);
        assert_eq!(combat.player.energy, BASE_PLAYER_ENERGY);
    }

    #[test]
    fn necronomicon_on_equip_queues_necronomicurse() {
        // Target Necronomicon.onEquip queues Necronomicurse (ShowCardAndObtainEffect).
        let mut run = RunState::map_fixture();
        let before_len = run.deck.len();

        run.gain_relic(Relic::Necronomicon)
            .expect("Necronomicon pickup succeeds");

        assert!(run.relics.contains(&Relic::Necronomicon));
        assert_eq!(run.deck.len(), before_len);
        assert_eq!(
            run.pending_obtain_cards,
            vec![crate::content::cards::NECRONOMICURSE_ID]
        );

        run.flush_pending_obtain_cards()
            .expect("pending Necronomicurse settles");
        assert_eq!(run.deck.len(), before_len + 1);
        assert!(run
            .deck
            .iter()
            .any(|card| card.content_id == crate::content::cards::NECRONOMICURSE_ID));
    }

    #[test]
    fn enchiridion_power_is_inserted_at_front_of_opening_hand() {
        // Target MakeTempCardInHandAction uses CardGroup.addToTop.
        let mut run = RunState::map_fixture();
        run.gain_relic(Relic::Enchiridion)
            .expect("Enchiridion equip succeeds");
        let base = CombatState::cultist_fixture();
        let hand_before = base.piles.hand.len();
        let combat = run.init_combat(base).expect("combat initializes");

        assert_eq!(combat.piles.hand.len(), hand_before + 1);
        let front = &combat.piles.hand[0];
        assert!(front.combat_only, "Enchiridion power is combat-only");
        assert_eq!(front.temp_cost, Some(0));
        let def = crate::content::cards::get_card_definition(front.content_id)
            .expect("generated power has a definition");
        assert_eq!(def.card_type, crate::card::CardType::Power);
        // Previously pushed to the end; residual 15c51cc required addToTop.
        assert!(
            combat.piles.hand[1..]
                .iter()
                .all(|card| !card.combat_only || card.content_id != front.content_id),
            "only the front Enchiridion power should be the new combat-only power"
        );
    }

    #[test]
    fn deck_card_gain_rejects_exhausted_instance_ids_without_mutating_run() {
        let mut run = RunState::map_fixture();
        run.deck[0].id = CardId::new(crate::ids::MAX_SUPPORTED_CARD_INSTANCE_ID);
        let before = run.clone();

        assert_eq!(
            run.gain_deck_card(crate::content::cards::ANGER_ID),
            Err(SimError::InvalidState(
                "card instance ID allocation exceeds the supported domain"
            ))
        );
        assert_eq!(run, before);
    }

    #[test]
    fn deck_card_gain_stays_above_open_reward_choice_ids() {
        let mut run = RunState::map_fixture();
        let high_id = run.deck.iter().map(|card| card.id.get()).max().unwrap_or(0) + 5;
        run.reward = Some(RewardScreen {
            continuation: RewardContinuation::None,
            choices: vec![CardInstance::new(
                CardId::new(high_id),
                crate::content::cards::ANGER_ID,
            )],
            queued_card_rewards: Vec::new(),
            gold_offer: 0,
            stolen_gold_offer: 0,
            potion_offer: None,
            potion_offers: Vec::new(),
            relic_offer: None,
            pending_relic_offer: None,
            queued_relic_offers: Vec::new(),
            boss_relic_choices: Vec::new(),
            card_reward_flow: CardRewardFlow::active(1),
        });

        run.gain_deck_card(crate::content::cards::BASH_ID)
            .expect("gain after an open reward overlay allocates a fresh ID");
        assert_eq!(run.deck.last().map(|card| card.id.get()), Some(high_id + 1));
    }

    #[test]
    fn deck_card_gain_rejects_unknown_content_without_relic_side_effects() {
        let mut run = RunState::map_fixture();
        run.relics.extend([Relic::CeramicFish, Relic::MoltenEgg]);
        let before = run.clone();
        let unknown = ContentId::new(999_999);

        assert_eq!(
            run.gain_deck_card(unknown),
            Err(SimError::UnknownContent(unknown))
        );
        assert_eq!(run, before);
        assert_eq!(
            run.content_id_after_card_add_relics(crate::content::cards::STRIKE_R_ID),
            Ok(crate::content::cards::STRIKE_R_PLUS_ID)
        );
        assert_eq!(
            run.content_id_after_card_add_relics(crate::content::cards::STRIKE_R_PLUS_ID),
            Ok(crate::content::cards::STRIKE_R_PLUS_ID)
        );
    }

    #[test]
    fn molten_egg_upgrades_special_attack_on_deferred_obtain_settlement() {
        let mut run = RunState::seeded_ironclad(1, 0);
        run.relics.push(Relic::MoltenEgg);
        run.queue_pending_obtain_card(crate::content::cards::RITUAL_DAGGER_ID);

        run.flush_pending_obtain_cards()
            .expect("deferred card obtain settles");

        let ritual_dagger = run
            .deck
            .iter()
            .find(|card| card.content_id == crate::content::cards::RITUAL_DAGGER_ID)
            .expect("Ritual Dagger was added");
        assert_eq!(ritual_dagger.upgrades, 1);
    }

    #[test]
    fn deferred_searing_blow_plus_obtain_preserves_upgrade_count() {
        use crate::content::cards::SEARING_BLOW_PLUS_ID;

        let mut run = RunState::seeded_ironclad(1, 0);
        run.queue_pending_obtain_card(SEARING_BLOW_PLUS_ID);
        run.flush_pending_obtain_cards()
            .expect("deferred Searing Blow obtain settles");

        let searing_blow = run
            .deck
            .iter()
            .find(|card| card.content_id == SEARING_BLOW_PLUS_ID)
            .expect("Searing Blow+ was added");
        assert_eq!(searing_blow.searing_blow_upgrades, 1);
        run.validate().expect("deferred Searing Blow remains valid");
    }

    #[test]
    fn molten_egg_card_preview_preserves_searing_blow_upgrade_count() {
        use crate::content::cards::{upgrade_card_instance, SEARING_BLOW_ID, SEARING_BLOW_PLUS_ID};

        let mut run = RunState::seeded_ironclad(1, 0);
        run.relics.push(Relic::MoltenEgg);

        let base = CardInstance::new(CardId::new(100), SEARING_BLOW_ID);
        let plus_one = run
            .card_after_card_add_relics(base)
            .expect("Molten Egg preview upgrades Searing Blow");
        assert_eq!(plus_one.content_id, SEARING_BLOW_PLUS_ID);
        assert_eq!(plus_one.searing_blow_upgrades, 1);

        // A natural reward upgrade is already finalized before the obtain-egg
        // preview; the preview must not apply a second upgrade.
        let natural_plus_one = upgrade_card_instance(base)
            .expect("natural Searing Blow upgrade is representable")
            .expect("Searing Blow upgrades");
        let preserved = run
            .card_after_card_add_relics(natural_plus_one)
            .expect("Molten Egg preview accepts naturally upgraded Searing Blow");
        assert_eq!(preserved.content_id, SEARING_BLOW_PLUS_ID);
        assert_eq!(preserved.searing_blow_upgrades, 1);

        // Repeated upgrades remain authoritative on the CardInstance itself.
        let plus_two = upgrade_card_instance(plus_one)
            .expect("repeated Searing Blow upgrade is representable")
            .expect("Searing Blow upgrades repeatedly");
        assert_eq!(plus_two.content_id, SEARING_BLOW_PLUS_ID);
        assert_eq!(plus_two.searing_blow_upgrades, 2);
        run.deck.push(plus_two);
        run.validate()
            .expect("run remains valid after card preview");
    }

    #[test]
    fn egg_on_equip_upgrades_matching_pending_combat_reward_cards() {
        use crate::content::cards::{
            ANGER_ID, ANGER_PLUS_ID, INFLAME_ID, LIMIT_BREAK_ID, LIMIT_BREAK_PLUS_ID, STRIKE_R_ID,
            STRIKE_R_PLUS_ID,
        };
        use crate::run::{CardRewardFlow, RewardContinuation, RewardScreen};

        let mut run = RunState::seeded_ironclad(1, 0);
        run.phase = RunPhase::Reward;
        run.reward = Some(RewardScreen {
            continuation: RewardContinuation::None,
            choices: vec![
                CardInstance::new(CardId::new(1), STRIKE_R_ID),
                CardInstance::new(CardId::new(2), LIMIT_BREAK_ID),
                CardInstance::new(CardId::new(3), INFLAME_ID),
            ],
            queued_card_rewards: vec![vec![
                CardInstance::new(CardId::new(4), ANGER_ID),
                CardInstance::new(CardId::new(5), LIMIT_BREAK_ID),
            ]],
            gold_offer: 0,
            stolen_gold_offer: 0,
            potion_offer: None,
            potion_offers: Vec::new(),
            relic_offer: None,
            pending_relic_offer: None,
            queued_relic_offers: Vec::new(),
            boss_relic_choices: Vec::new(),
            card_reward_flow: CardRewardFlow::pending(1),
        });

        run.gain_relic(Relic::ToxicEgg)
            .expect("Toxic Egg equips while combat rewards are open");

        let reward = run.reward.as_ref().expect("reward screen remains");
        assert_eq!(reward.choices[0].content_id, STRIKE_R_ID);
        assert_eq!(reward.choices[1].content_id, LIMIT_BREAK_PLUS_ID);
        assert_eq!(reward.choices[2].content_id, INFLAME_ID);
        assert_eq!(reward.queued_card_rewards[0][0].content_id, ANGER_ID);
        assert_eq!(
            reward.queued_card_rewards[0][1].content_id,
            LIMIT_BREAK_PLUS_ID
        );

        run.gain_relic(Relic::MoltenEgg)
            .expect("Molten Egg equips while combat rewards are open");
        let reward = run.reward.as_ref().expect("reward screen remains");
        assert_eq!(reward.choices[0].content_id, STRIKE_R_PLUS_ID);
        assert_eq!(reward.queued_card_rewards[0][0].content_id, ANGER_PLUS_ID);
        // Already-upgraded skill stays upgraded; power remains base without Frozen Egg.
        assert_eq!(reward.choices[1].content_id, LIMIT_BREAK_PLUS_ID);
        assert_eq!(reward.choices[2].content_id, INFLAME_ID);
    }

    #[test]
    fn deck_card_add_rejects_duplicate_ids_and_combat_metadata_atomically() {
        let mut duplicate = RunState::map_fixture();
        let duplicate_before = duplicate.clone();
        assert_eq!(
            duplicate.add_deck_card(duplicate.deck[0]),
            Err(SimError::InvalidState(
                "duplicate run deck card instance ID"
            ))
        );
        assert_eq!(duplicate, duplicate_before);

        let mut combat_metadata = RunState::map_fixture();
        let mut card = CardInstance::new(CardId::new(100), crate::content::cards::ANGER_ID);
        card.temp_cost = Some(0);
        let metadata_before = combat_metadata.clone();
        assert_eq!(
            combat_metadata.add_deck_card(card),
            Err(SimError::InvalidState(
                "run card retains combat-local temporary cost metadata"
            ))
        );
        assert_eq!(combat_metadata, metadata_before);
    }

    #[test]
    fn card_added_relic_overflow_is_rejected_without_mutating_run() {
        let mut run = RunState::map_fixture();
        run.relics.push(Relic::CeramicFish);
        run.gold = i32::MAX;
        let before = run.clone();

        assert_eq!(
            run.add_deck_card(CardInstance::new(
                CardId::new(100),
                crate::content::cards::ANGER_ID,
            )),
            Err(SimError::InvalidState("run integer addition overflows i32"))
        );
        assert_eq!(run, before);

        let mut hp_run = RunState::map_fixture();
        hp_run.relics.push(Relic::DarkstonePeriapt);
        hp_run.max_hp = i32::MAX;
        let hp_before = hp_run.clone();

        assert_eq!(
            hp_run.add_deck_card(CardInstance::new(
                CardId::new(100),
                crate::content::cards::PAIN_ID,
            )),
            Err(SimError::InvalidState("run integer addition overflows i32"))
        );
        assert_eq!(hp_run, hp_before);
    }

    #[test]
    fn combat_initialization_rejects_starting_relic_arithmetic_overflow() {
        let mut energy_run = RunState::map_fixture();
        energy_run.energy_per_turn = i32::MAX;
        energy_run.relics = vec![Relic::Lantern];
        assert_eq!(
            energy_run.init_combat(CombatState::initial_fixture()),
            Err(SimError::InvalidState(
                "combat integer addition overflows i32"
            ))
        );

        let mut strength_run = RunState::map_fixture();
        strength_run.relics = vec![Relic::Vajra];
        let mut base = CombatState::initial_fixture();
        base.player.powers.strength = i32::MAX;
        base.validate().expect("input combat is valid");
        assert_eq!(
            strength_run.init_combat(base),
            Err(SimError::InvalidState(
                "combat integer addition overflows i32"
            ))
        );

        let mut red_skull_run = RunState::map_fixture();
        red_skull_run.relics = vec![Relic::RedSkull];
        red_skull_run.hp = red_skull_run.max_hp / 2;
        let mut base = CombatState::initial_fixture();
        base.player.powers.strength = i32::MAX;
        base.validate().expect("input combat is valid");
        assert_eq!(
            red_skull_run.init_combat(base),
            Err(SimError::InvalidState(
                "Red Skull Strength activation overflows i32"
            ))
        );
    }

    #[test]
    fn combat_initialization_rejects_first_turn_counter_overflow() {
        let mut run = RunState::map_fixture();
        run.relics = vec![Relic::Brimstone];
        let mut base = CombatState::initial_fixture();
        base.relic_counters.player_turns_started = i32::MAX as u32;
        base.validate().expect("input combat is valid");

        assert_eq!(
            run.init_combat(base),
            Err(SimError::InvalidState(
                "combat relic counter exceeds the target signed range"
            ))
        );
    }

    #[test]
    fn blood_vial_at_the_target_hp_limit_clamps_without_overflow() {
        let mut run = RunState::map_fixture();
        run.hp = i32::MAX;
        run.max_hp = i32::MAX;
        run.relics = vec![Relic::BloodVial];

        let combat = run
            .init_combat(CombatState::initial_fixture())
            .expect("combat initializes");

        assert_eq!(combat.player.hp, i32::MAX);
        assert_eq!(combat.player.max_hp, i32::MAX);
    }

    #[test]
    fn failed_consuming_combat_initialization_does_not_mutate_run_state() {
        let mut run = RunState::map_fixture();
        run.energy_per_turn = i32::MAX;
        run.relics = vec![Relic::Lantern];
        run.neow_lament_combats_remaining = 1;
        run.ancient_tea_set_armed = true;
        let before = run.clone();

        assert_eq!(
            run.init_combat_consuming_relics(CombatState::initial_fixture()),
            Err(SimError::InvalidState(
                "combat integer addition overflows i32"
            ))
        );
        assert_eq!(run, before);
    }

    #[test]
    fn card_reward_flow_opens_closes_and_consumes_exactly_once() {
        let reward = CardRewardFlow::pending(2);

        let mut screen = RewardScreen {
            continuation: RewardContinuation::None,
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
            card_reward_flow: reward,
        };

        screen.open_card_reward().expect("first reward opens");
        assert_eq!(screen.card_reward_flow, CardRewardFlow::active(2));
        screen.close_card_reward().expect("first reward closes");
        assert_eq!(screen.card_reward_flow, CardRewardFlow::pending(2));
        screen.open_card_reward().expect("first reward reopens");
        screen
            .consume_active_card_reward()
            .expect("first reward consumes");
        assert_eq!(screen.card_reward_flow, CardRewardFlow::pending(1));
        screen.open_card_reward().expect("second reward opens");
        screen
            .consume_active_card_reward()
            .expect("second reward consumes");
        assert_eq!(screen.card_reward_flow, CardRewardFlow::None);
    }

    #[test]
    fn zero_count_reward_flows_are_invalid() {
        assert!(
            serde_json::from_str::<CardRewardFlow>(r#"{"state":"pending","remaining":0}"#).is_err()
        );
        assert!(
            serde_json::from_str::<CardRewardFlow>(r#"{"state":"active","remaining":0}"#).is_err()
        );
    }
}

fn add_enchiridion_power_to_hand(combat: &mut CombatState) -> SimResult<()> {
    if combat.piles.hand.len() >= ENCHIRIDION_HAND_LIMIT {
        return Ok(());
    }

    let next_id = CardId::new(combat.next_card_instance_id()?);
    let content_id = discovery_card_choices(&mut combat.rng.card_random_rng, CardType::Power, 1)[0];
    let mut card = CardInstance {
        combat_only: true,
        ..CardInstance::new(next_id, content_id)
    };
    card.temp_cost = Some(0);
    card.temp_cost_turn_only = true;
    // Target MakeTempCardInHandAction uses CardGroup.addToTop (front of hand).
    combat.piles.hand.insert(0, card);
    Ok(())
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingObtainProvenance {
    /// Exact card content passed to the target's visual obtain effect.
    pub content_id: ContentId,
    /// Omamori usage counter immediately before constructing the effect.
    pub omamori_charges_used_before: u32,
    /// Whether Omamori was owned when the effect was constructed.
    pub omamori_owned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingEventTransform {
    /// Exact deck instances selected by the owning transform grid.
    pub sources: Vec<CardInstance>,
    /// Misc RNG counter immediately before generating the transformed cards.
    pub rng_counter: u32,
    /// Omamori counter immediately before queuing the transformed cards.
    pub omamori_charges_used: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingAstrolabeTransform {
    /// Exact deck instances selected by the owning Astrolabe grid.
    pub sources: Vec<CardInstance>,
    /// Misc RNG counter immediately before generating the transformed cards.
    pub rng_counter: u32,
    /// Omamori counter immediately before queuing the transformed cards.
    pub omamori_charges_used: u32,
}

#[cfg(test)]
thread_local! {
    static WHOLE_RUN_CLONE_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[derive(Debug, Default, PartialEq, Eq)]
struct RunCloneProbe;

#[cfg(test)]
impl Clone for RunCloneProbe {
    fn clone(&self) -> Self {
        WHOLE_RUN_CLONE_COUNT.with(|count| count.set(count.get() + 1));
        Self
    }
}

#[cfg(test)]
pub(crate) fn reset_whole_run_clone_count() {
    WHOLE_RUN_CLONE_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
pub(crate) fn whole_run_clone_count() -> usize {
    WHOLE_RUN_CLONE_COUNT.with(std::cell::Cell::get)
}

/// Settled run result, recorded by accepted terminal transitions, not inferred
/// from an observation or reconstructed when loading a legacy snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunTerminalOutcome {
    Death,
    Act3Clear,
    HeartClear,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunState {
    /// `None` on ongoing runs and legacy snapshots without recorded provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_outcome: Option<RunTerminalOutcome>,
    #[cfg(test)]
    #[serde(skip)]
    clone_probe: RunCloneProbe,
    pub phase: RunPhase,
    pub deck: Vec<CardInstance>,
    /// Present exactly when combat is not the active player owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_player: Option<PlayerAuthorityState>,
    pub gold: i32,
    #[serde(default = "default_energy_per_turn")]
    pub energy_per_turn: i32,
    pub map: Option<MapRunState>,
    /// Suspended completed-room screens while a dismissable map owns input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map_room_screen: Option<Box<super::MapRoomScreen>>,
    /// Persistent target map RNG state after topology and room assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map_rng: Option<StsRng>,
    /// Elite node selected by `AbstractDungeon.setEmeraldElite` for this act.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emerald_key_node: Option<MapNodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_room_override: Option<RoomKind>,
    pub combat: Option<CombatState>,
    pub reward: Option<RewardScreen>,
    #[serde(default)]
    pub event: Option<super::event::EventScreen>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_and_keep: Option<super::event::MatchAndKeepState>,
    pub shop: Option<super::shop::ShopScreen>,
    #[serde(default)]
    pub shop_merchant_open: bool,
    #[serde(default)]
    pub card_grid: Option<super::grid::CardGridScreen>,
    #[serde(default)]
    pub potions: Vec<Potion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub empty_potion_slots: Vec<usize>,
    /// Cards queued by visual obtain effects that have not committed to the
    /// master deck in the canonical simulator state yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_obtain_cards: Vec<ContentId>,
    /// Source and Omamori authority for every visual obtain effect that has
    /// not yet reached the master deck. Entries include outcomes blocked by
    /// Omamori, which therefore do not appear in `pending_obtain_cards`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_obtain_provenance: Vec<PendingObtainProvenance>,
    /// Source and RNG authority for a deferred EventTransformReturnToEvent
    /// obtain. This lets validation recompute the generated cards instead of
    /// accepting arbitrary content IDs at an intermediate Leave screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_event_transform: Option<PendingEventTransform>,
    /// Source and RNG authority for a deferred Astrolabe obtain. The selected
    /// sources leave the deck at grid confirmation, while their transformed
    /// content remains pending until the owning boundary settles it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_astrolabe_transform: Option<PendingAstrolabeTransform>,
    /// Whether each pending visual obtain already passed the target's
    /// construction-time Omamori check. Parallel to `pending_obtain_cards`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_obtain_cards_bypass_omamori: Vec<bool>,
    /// AddCardToDeckAction effects queued by a combat action. The target can
    /// expose the next waiting-for-player boundary before this action's visual
    /// obtain commits the master deck; these entries settle on the next
    /// combat-owned transition, without consulting observations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_combat_obtain_cards: Vec<ContentId>,
    /// Ordered call-time inputs for gameplay draws from process-global RNG.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_external_rng: Vec<ExternalRngInput>,
    /// Explicit simulation-only source for environmental draws. Never enabled
    /// by replay, never exported to a policy, and never mixed with captured inputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub training_external_rng: Option<TrainingExternalRng>,
    #[serde(default)]
    pub event_rng_seed: u64,
    #[serde(default)]
    pub reward_rng_seed: u64,
    #[serde(default)]
    pub card_rng_counter: u32,
    #[serde(default)]
    pub card_random_rng_counter: u32,
    #[serde(default = "default_card_rarity_factor")]
    pub card_rarity_factor: i32,
    #[serde(default)]
    pub treasure_rng_seed: u64,
    #[serde(default)]
    pub treasure_rng_counter: u32,
    #[serde(default)]
    pub potion_rng_seed: u64,
    #[serde(default)]
    pub potion_rng_counter: u32,
    #[serde(default)]
    pub potion_chance: i32,
    #[serde(default)]
    pub relic_rng_seed: u64,
    #[serde(default)]
    pub relic_rng_counter: u32,
    #[serde(default)]
    pub shuffle_rng_seed: u64,
    #[serde(default)]
    pub shuffle_rng_counter: u32,
    /// Live target `AbstractDungeon.colorlessCardPool` order. Empty means the
    /// canonical CardLibrary-derived order has not been materialized yet;
    /// `returnColorlessCard` initializes and mutates this in place.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub colorless_card_pool: Vec<ContentId>,
    #[serde(default)]
    pub relic_pools: Option<RelicPoolState>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub omamori_charges_used: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub maw_bank_broken: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ancient_tea_set_armed: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub girya_lifts: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub matryoshka_chests_opened: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub nloths_mask_used: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub tiny_chest_counter: u32,
    /// Target `EventHelper.MONSTER_CHANCE` probability in `[0, ∞)`.
    ///
    /// Accumulated with Java `float` semantics and converted to a weight via
    /// `(chance * 100.0f) as i32` at roll time. Accumulated values may exceed
    /// `1.0`; deserialize stores the recorded probability as-is.
    #[serde(default = "default_event_room_monster_chance")]
    pub event_room_monster_chance: EventRoomChance,
    /// Target `EventHelper.SHOP_CHANCE` probability. See monster field notes.
    #[serde(default = "default_event_room_shop_chance")]
    pub event_room_shop_chance: EventRoomChance,
    /// Target `EventHelper.TREASURE_CHANCE` probability. See monster field notes.
    #[serde(default = "default_event_room_treasure_chance")]
    pub event_room_treasure_chance: EventRoomChance,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub wing_boots_charges: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub neow_lament_combats_remaining: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub normal_combat_count: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub elite_combat_count: u32,
    #[serde(default)]
    pub merchant_rng_seed: u64,
    #[serde(default)]
    pub merchant_rng_counter: u32,
    #[serde(default)]
    pub event_rng_counter: u32,
    #[serde(default)]
    pub misc_rng_seed: u64,
    #[serde(default)]
    pub misc_rng_counter: u32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub pending_event_combat_gold_offer: i32,
    /// Extra gold stacked on top of combat (or replace) gold. Dead Adventurer
    /// uses this when search already claimed the event relic (FIDL00229).
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub pending_event_combat_gold_bonus: i32,
    /// When true, the combat gold roll uses the elite range.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_event_combat_elite_gold: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_event_combat_relic_offer: Option<Relic>,
    /// Combat RNG continues across chained fights in events such as the
    /// Colosseum. This carries the completed fight's streams to the next
    /// event combat without conflating them with run-level RNG streams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_event_combat_rng: Option<CombatRngState>,
    #[serde(default)]
    pub monster_rng_seed: u64,
    #[serde(default)]
    pub monster_rng_counter: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub normal_encounter_list: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub elite_encounter_list: Vec<String>,
    #[serde(default)]
    pub current_floor: i32,
    #[serde(default)]
    pub current_act: i32,
    /// Source `CardCrawlGame.playtime`, used by Secret Portal eligibility.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub playtime_seconds: u32,
    /// Profile-backed card used by Note For Yourself. `None` preserves a
    /// profile that has no saved Note card instead of inventing one.
    #[serde(default = "default_note_card_content_id")]
    pub note_card_content_id: Option<ContentId>,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub note_card_upgrades: u8,
    /// Pre-run profile capability controlling whether Act 4 keys are available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_act_available: Option<bool>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_emerald_key: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_ruby_key: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_sapphire_key: bool,
    /// Emerald Key reward appended after a completed burning-elite fight.
    #[serde(default, skip_serializing_if = "is_false")]
    pub emerald_key_reward_available: bool,
    #[serde(default, skip_serializing_if = "Act1Boss::is_default")]
    pub act1_boss: Act1Boss,
    /// Cached City boss identity for projection without observation-time RNG.
    /// Legacy snapshots and non-seeded fixtures can leave this unknown. This
    /// cache does not change the existing gameplay encounter selection rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act2_boss: Option<String>,
    #[serde(default, skip_serializing_if = "Act3Boss::is_default")]
    pub act3_boss: Act3Boss,
    /// Pending second Act 3 boss on A20 (when all three Beyond bosses are seen).
    /// Hidden from `sts_env` fair observations until Boss #1 `PROCEED` swaps it
    /// into `act3_boss`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act3_second_boss: Option<Act3Boss>,
    #[serde(default)]
    pub shop_remove_count: u32,
    #[serde(default)]
    pub act1_event_list: Vec<super::event::Event>,
    #[serde(default)]
    pub act1_shrine_list: Vec<super::event::Event>,
    #[serde(default)]
    pub act2_event_list: Vec<super::event::Event>,
    #[serde(default)]
    pub act2_shrine_list: Vec<super::event::Event>,
    #[serde(default)]
    pub act3_event_list: Vec<super::event::Event>,
    #[serde(default)]
    pub act3_shrine_list: Vec<super::event::Event>,
    #[serde(default)]
    pub special_one_time_event_list: Vec<super::event::Event>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub special_one_time_events_initialized: bool,
    #[serde(default)]
    pub ascension: u8,
    #[serde(default)]
    pub treasure_room: Option<super::reward::TreasureRoomState>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub boss_chest_opened: bool,
    /// Boss relic choices retained while the selection screen is closed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_boss_relic_choices: Vec<Relic>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub rest_room_complete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunRngStream {
    CardReward,
    CardRandom,
    Event,
    Merchant,
    Misc,
    Potion,
    Relic,
    Shuffle,
    Treasure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunRngStreamState {
    pub seed: u64,
    pub counter: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunPhase {
    Combat,
    Reward,
    Treasure,
    Rest,
    Event,
    Shop,
    Idle,
    /// The final act boss has been defeated and the target exposes its
    /// COMPLETE boundary before PROCEED enters the Spire Heart event.
    Victory,
    /// The terminal Spire Heart screen after the final event choice.
    Complete,
}

fn default_card_rarity_factor() -> i32 {
    5
}

fn default_note_card_content_id() -> Option<ContentId> {
    Some(crate::content::cards::IRON_WAVE_ID)
}

/// Target `EventHelper.BASE_MONSTER_CHANCE` / `RESET_MONSTER_CHANCE` (`0.1f`).
pub const DEFAULT_EVENT_ROOM_MONSTER_CHANCE: f32 = 0.1;
/// Target `EventHelper.BASE_SHOP_CHANCE` / `RESET_SHOP_CHANCE` (`0.03f`).
pub const DEFAULT_EVENT_ROOM_SHOP_CHANCE: f32 = 0.03;
/// Target `EventHelper.BASE_TREASURE_CHANCE` / `RESET_TREASURE_CHANCE` (`0.02f`).
pub const DEFAULT_EVENT_ROOM_TREASURE_CHANCE: f32 = 0.02;

/// Java `float` event-room probability used by `EventHelper` chance ramps.
///
/// Equality compares IEEE-754 bits so `RunState` can keep `Eq` while matching
/// the target's non-associative `0.03f` accumulation.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(transparent)]
pub struct EventRoomChance(f32);

impl EventRoomChance {
    #[must_use]
    pub const fn new(probability: f32) -> Self {
        Self(probability)
    }

    #[must_use]
    pub const fn probability(self) -> f32 {
        self.0
    }

    /// Target `(int)(chance * 100.0f)` weight used to fill the 100-slot roll table.
    #[must_use]
    pub fn weight(self) -> u32 {
        // Java casts truncate toward zero; chances are non-negative.
        (self.0 * 100.0) as u32
    }

    #[must_use]
    pub fn saturating_add(self, ramp: f32) -> Self {
        Self(self.0 + ramp)
    }
}

impl PartialEq for EventRoomChance {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for EventRoomChance {}

impl<'de> Deserialize<'de> for EventRoomChance {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = f32::deserialize(deserializer)?;
        if !value.is_finite() {
            return Err(serde::de::Error::custom("event room chance must be finite"));
        }
        Ok(Self(value))
    }
}

fn default_event_room_monster_chance() -> EventRoomChance {
    EventRoomChance::new(DEFAULT_EVENT_ROOM_MONSTER_CHANCE)
}

fn default_event_room_shop_chance() -> EventRoomChance {
    EventRoomChance::new(DEFAULT_EVENT_ROOM_SHOP_CHANCE)
}

fn default_event_room_treasure_chance() -> EventRoomChance {
    EventRoomChance::new(DEFAULT_EVENT_ROOM_TREASURE_CHANCE)
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn apply_neow_lament_to_combat(combat: &mut CombatState) {
    for monster in &mut combat.monsters {
        monster.hp = 1;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RewardScreen {
    #[serde(default)]
    pub continuation: RewardContinuation,
    pub choices: Vec<CardInstance>,
    /// Card reward choices generated eagerly by effects such as Orrery.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued_card_rewards: Vec<Vec<CardInstance>>,
    pub gold_offer: i32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub stolen_gold_offer: i32,
    pub potion_offer: Option<Potion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub potion_offers: Vec<Potion>,
    pub relic_offer: Option<Relic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_relic_offer: Option<Relic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued_relic_offers: Vec<Relic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boss_relic_choices: Vec<Relic>,
    /// State of the card-reward subflow. `remaining` includes an active screen.
    #[serde(default)]
    pub card_reward_flow: CardRewardFlow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RewardContinuation {
    #[default]
    None,
    Rest,
    Event,
    Shop,
    Map,
    Treasure,
    Neow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CardRewardFlow {
    #[default]
    None,
    Pending {
        remaining: NonZeroU8,
    },
    Active {
        remaining: NonZeroU8,
        /// Direct CardRewardScreen.open(..., null, ...) has no outer RewardItem.
        #[serde(default, skip_serializing_if = "is_false")]
        standalone: bool,
    },
}

impl CardRewardFlow {
    #[must_use]
    pub const fn pending(remaining: u8) -> Self {
        match NonZeroU8::new(remaining) {
            Some(remaining) => Self::Pending { remaining },
            None => panic!("pending card reward flow requires a positive count"),
        }
    }

    #[must_use]
    pub const fn active(remaining: u8) -> Self {
        match NonZeroU8::new(remaining) {
            Some(remaining) => Self::Active {
                remaining,
                standalone: false,
            },
            None => panic!("active card reward flow requires a positive count"),
        }
    }

    #[must_use]
    pub const fn standalone() -> Self {
        Self::Active {
            remaining: NonZeroU8::MIN,
            standalone: true,
        }
    }

    #[must_use]
    pub const fn is_standalone(self) -> bool {
        matches!(
            self,
            Self::Active {
                standalone: true,
                ..
            }
        )
    }

    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active { .. })
    }

    #[must_use]
    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    #[must_use]
    pub const fn remaining(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Pending { remaining } | Self::Active { remaining, .. } => remaining.get(),
        }
    }
}

impl RewardScreen {
    #[must_use]
    pub fn remaining_card_reward_count(&self) -> u8 {
        self.card_reward_flow.remaining()
    }

    #[must_use]
    pub fn card_reward_is_active(&self) -> bool {
        self.card_reward_flow.is_active()
    }

    #[must_use]
    pub fn card_reward_is_pending(&self) -> bool {
        self.card_reward_flow.is_pending()
    }

    pub(crate) fn set_card_reward_remaining(&mut self, count: u8) {
        self.card_reward_flow = match (self.card_reward_flow, count) {
            (_, 0) => CardRewardFlow::None,
            (
                CardRewardFlow::Active {
                    standalone: true, ..
                },
                1,
            ) => CardRewardFlow::standalone(),
            (CardRewardFlow::Active { .. }, remaining) => CardRewardFlow::active(remaining),
            (_, remaining) => CardRewardFlow::pending(remaining),
        };
    }

    pub fn open_card_reward(&mut self) -> SimResult<()> {
        self.card_reward_flow = match self.card_reward_flow {
            CardRewardFlow::Pending { remaining } => CardRewardFlow::active(remaining.get()),
            CardRewardFlow::None => {
                return Err(SimError::InvalidState(
                    "cannot open absent card reward flow",
                ));
            }
            CardRewardFlow::Active { .. } => {
                return Err(SimError::InvalidState("card reward flow is already active"));
            }
        };
        Ok(())
    }

    pub fn close_card_reward(&mut self) -> SimResult<()> {
        self.card_reward_flow = match self.card_reward_flow {
            CardRewardFlow::Active {
                standalone: true, ..
            } => {
                return Err(SimError::InvalidState(
                    "standalone card reward must close to its owner",
                ));
            }
            CardRewardFlow::Active { remaining, .. } => CardRewardFlow::pending(remaining.get()),
            CardRewardFlow::None | CardRewardFlow::Pending { .. } => {
                return Err(SimError::InvalidState("card reward flow is not active"));
            }
        };
        Ok(())
    }

    pub fn consume_active_card_reward(&mut self) -> SimResult<()> {
        self.card_reward_flow = match self.card_reward_flow {
            CardRewardFlow::Active { remaining, .. } if remaining.get() == 1 => {
                CardRewardFlow::None
            }
            CardRewardFlow::Active { remaining, .. } => {
                CardRewardFlow::pending(remaining.get() - 1)
            }
            CardRewardFlow::None | CardRewardFlow::Pending { .. } => {
                return Err(SimError::InvalidState("card reward flow is not active"));
            }
        };
        Ok(())
    }
}

pub(crate) fn validate_run_card_content(card: &CardInstance) -> SimResult<()> {
    validate_run_card_instance_id(card)?;
    validate_run_card_metadata(card)?;
    // Prismatic Shard any-color reward cards use synthetic content ids outside
    // the modeled registry (FIDL00288 Blasphemy). Allow the same keys as reward
    // choice validation so they can enter the master deck.
    if get_card_definition(card.content_id).is_some()
        || ironclad_reward_card_rarity(card.content_id).is_some()
        || super::reward::any_color_reward_card_key(card.content_id).is_some()
    {
        Ok(())
    } else {
        Err(SimError::UnknownContent(card.content_id))
    }
}

fn validate_run_choice_card_content(card: &CardInstance) -> SimResult<()> {
    validate_run_card_instance_id(card)?;
    validate_run_card_metadata(card)?;
    if get_card_definition(card.content_id).is_some()
        || ironclad_reward_card_rarity(card.content_id).is_some()
        || super::reward::any_color_reward_card_key(card.content_id).is_some()
    {
        Ok(())
    } else {
        Err(SimError::UnknownContent(card.content_id))
    }
}

fn validate_run_card_metadata(card: &CardInstance) -> SimResult<()> {
    validate_searing_blow_metadata(card)?;
    if card.temp_cost.is_some()
        || card.combat_cost_under_turn_override.is_some()
        || card.temp_cost_turn_only
    {
        return Err(SimError::InvalidState(
            "run card retains combat-local temporary cost metadata",
        ));
    }
    if card.combat_only {
        return Err(SimError::InvalidState("run card is marked as combat-only"));
    }
    if card.blood_for_blood_cost_reduction != 0 {
        return Err(SimError::InvalidState(
            "run card retains combat-local Blood for Blood cost reduction",
        ));
    }
    if card.rampage_damage_bonus != 0 {
        return Err(SimError::InvalidState(
            "run card retains a combat-local Rampage damage bonus",
        ));
    }
    if card.perseverance_retain_block != 0 {
        return Err(SimError::InvalidState(
            "run card retains combat-local Perseverance block growth",
        ));
    }
    if card.steam_barrier_block_reduction != 0 {
        return Err(SimError::InvalidState(
            "run card retains combat-local Steam Barrier block reduction",
        ));
    }
    Ok(())
}

fn validate_run_card_instance_id(card: &CardInstance) -> SimResult<()> {
    if !card_instance_id_is_supported(card.id) {
        return Err(SimError::InvalidState(
            "card instance ID is outside the supported allocation range",
        ));
    }
    Ok(())
}

fn validate_run_choice_cards(cards: &[CardInstance]) -> SimResult<()> {
    for card in cards {
        validate_run_choice_card_content(card)?;
    }
    Ok(())
}

fn is_zero_u8(value: &u8) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunAction {
    SkipReward,
    CloseCardReward,
    TakeCardReward {
        card_id: CardId,
    },
    TakeSingingBowlReward,
    TakeGoldReward,
    TakeStolenGoldReward,
    TakePotionReward {
        index: usize,
    },
    TakeRelicReward,
    TakeRelicRewardAt {
        index: usize,
    },
    TakeSapphireKey,
    TakeEmeraldKey,
    ChooseBossRelicReward {
        index: usize,
    },
    Proceed,
    OpenChest,
    OpenCardReward,
    OpenQueuedCardReward {
        index: usize,
    },
    SkipPotionReward,
    BuyShopCard {
        slot: usize,
    },
    BuyShopRelic {
        slot: usize,
    },
    BuyShopPotion {
        slot: usize,
    },
    UsePotion {
        slot: usize,
        target: Option<MonsterId>,
    },
    DiscardPotion {
        slot: usize,
    },
    ChooseCombatCardReward {
        index: usize,
    },
    SkipCombatCardReward,
    ChooseHandSelect {
        index: usize,
    },
    ConfirmHandSelect,
    ConfirmHandSelectWithoutRetrieval,
    ChooseDrawSelect {
        index: usize,
    },
    ConfirmDrawSelect,
    ChooseDiscardSelect {
        index: usize,
    },
    ConfirmDiscardSelect,
    ChooseExhaustSelect {
        index: usize,
    },
    ConfirmExhaustSelect,
    EnterShop,
    LeaveShop,
    OpenShopRemove,
}

/// Reconstruct metadata that is intrinsic to a card content when a visual
/// obtain queued only its content ID. Astrolabe transforms and then upgrades
/// each generated card before `ShowCardAndObtainEffect` settles; Searing Blow+
/// needs its first-upgrade count retained across that pending boundary.
fn pending_obtain_card_instance(id: CardId, content_id: ContentId) -> CardInstance {
    let mut card = CardInstance::new(id, content_id);
    if content_id == SEARING_BLOW_PLUS_ID {
        card.searing_blow_upgrades = 1;
    }
    card
}

impl std::ops::Deref for RunState {
    type Target = PlayerAuthorityState;

    fn deref(&self) -> &Self::Target {
        match (&self.run_player, &self.combat) {
            (Some(player), None) => player,
            (None, Some(combat)) => &combat.player.authority,
            _ => panic!("RunState player authority invariant is violated"),
        }
    }
}

impl std::ops::DerefMut for RunState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match (&mut self.run_player, &mut self.combat) {
            (Some(player), None) => player,
            (None, Some(combat)) => &mut combat.player.authority,
            _ => panic!("RunState player authority invariant is violated"),
        }
    }
}

impl RunState {
    /// Resolve a typed environmental draw at its gameplay call site. Strict
    /// replay still requires the exact ordered input; training is opt-in.
    #[track_caller]
    pub(crate) fn draw_external_rng(
        &mut self,
        kind: ExternalRngKind,
        range_inclusive: u32,
        call_site: &'static str,
    ) -> SimResult<u32> {
        if let Some(training) = self.training_external_rng.as_mut() {
            if !self.pending_external_rng.is_empty() {
                return Err(SimError::InvalidState(
                    "training environmental RNG cannot be mixed with replay inputs",
                ));
            }
            return training.draw(kind, range_inclusive);
        }
        let (state, actual_range_inclusive) = match self.pending_external_rng.first() {
            Some(ExternalRngInput::CardGroupGetRandomCardByType {
                state,
                range_inclusive,
            }) => (*state, *range_inclusive),
            Some(_) => return Err(SimError::ExternalRngMismatch(call_site)),
            None => return Err(SimError::MissingExternalRng(call_site)),
        };
        if kind != ExternalRngKind::CardGroupGetRandomCardByType
            || actual_range_inclusive != range_inclusive
        {
            return Err(SimError::ExternalRngMismatch(call_site));
        }
        self.pending_external_rng.remove(0);
        let mut rng = state;
        Ok(rng.random_int(range_inclusive))
    }

    pub(crate) fn move_pending_external_rng_to_combat(&mut self) {
        if let Some(combat) = self.combat.as_mut() {
            combat
                .pending_external_rng
                .append(&mut self.pending_external_rng);
        }
    }

    pub(crate) fn reclaim_pending_external_rng_from_combat(&mut self) {
        if let Some(combat) = self.combat.as_mut() {
            self.pending_external_rng
                .append(&mut combat.pending_external_rng);
        }
    }

    pub(crate) fn transactional<T>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> SimResult<T>,
    ) -> SimResult<T> {
        if super::decision::outer_run_transaction_active() {
            return operation(self);
        }
        let mut next = self.clone();
        let result = operation(&mut next)?;
        *self = next;
        Ok(result)
    }

    fn transactional_mutation(
        &mut self,
        operation: impl FnOnce(&mut Self) -> SimResult<()>,
    ) -> SimResult<()> {
        self.transactional(operation)
    }

    /// Publish a newly initialized combat by relinquishing the run-owned player.
    pub(crate) fn install_combat_owner(&mut self, combat: CombatState) -> SimResult<()> {
        if self.combat.is_some() || self.run_player.is_none() {
            return Err(SimError::InvalidState(
                "combat entry requires exactly one run player owner",
            ));
        }
        self.run_player = None;
        self.combat = Some(combat);
        Ok(())
    }

    /// Consume the active combat and return its player data to the run.
    pub(crate) fn leave_combat(&mut self) -> SimResult<()> {
        if self.run_player.is_some() {
            return Err(SimError::InvalidState(
                "combat exit encountered an existing run player owner",
            ));
        }
        let mut combat = self.combat.take().ok_or(SimError::InvalidState(
            "combat exit requires an active combat owner",
        ))?;
        self.pending_external_rng
            .append(&mut combat.pending_external_rng);
        self.run_player = Some(combat.player.authority);
        Ok(())
    }

    pub(crate) fn leave_combat_if_active(&mut self) {
        if self.combat.is_some() {
            self.leave_combat()
                .expect("active combat is the sole player owner");
        }
    }

    /// Cheap terminal provenance audit, also used by fair outcome projection.
    /// Unknown legacy results remain unknown; this never reconstructs a result.
    pub fn validate_terminal_outcome(&self) -> SimResult<()> {
        let Some(outcome) = self.terminal_outcome else {
            return Ok(());
        };
        if self.phase != RunPhase::Complete {
            return Err(SimError::InvalidState("terminal outcome on an ongoing run"));
        }
        let consistent = match outcome {
            RunTerminalOutcome::Death => self.hp <= 0,
            RunTerminalOutcome::Act3Clear => self.hp > 0 && self.current_act == 3,
            RunTerminalOutcome::HeartClear => self.hp > 0 && self.current_act == 4,
        };
        if !consistent {
            return Err(SimError::InvalidState(
                "terminal outcome contradicts run boundary",
            ));
        }
        Ok(())
    }

    /// Explicit structural/invariant audit for tests, snapshot restore, and
    /// verifier/import boundaries. Ordinary constructors, legal queries, and
    /// accepted transitions do not invoke this automatically.
    ///
    /// Overlay screens may legitimately coexist with their owning phase, so
    /// this rejects contradictory ownership without normalizing valid
    /// event/reward/grid subflows.
    pub fn validate(&self) -> SimResult<()> {
        super::map_overlay::validate_suspended_room(self)?;
        #[cfg(test)]
        FULL_VALIDATION_COUNT.with(|count| count.set(count.get() + 1));

        self.validate_terminal_outcome()?;
        if let Some(training) = &self.training_external_rng {
            training.validate()?;
            if !self.pending_external_rng.is_empty()
                || self
                    .combat
                    .as_ref()
                    .is_some_and(|combat| !combat.pending_external_rng.is_empty())
            {
                return Err(SimError::InvalidState(
                    "training environmental RNG cannot be mixed with replay inputs",
                ));
            }
        }
        match (&self.phase, &self.run_player, &self.combat) {
            (RunPhase::Combat, None, Some(_)) => {}
            (phase, Some(_), None) if *phase != RunPhase::Combat => {}
            (RunPhase::Combat, Some(_), Some(_)) => {
                return Err(SimError::InvalidState(
                    "combat phase has both run and combat player owners",
                ));
            }
            (RunPhase::Combat, Some(_), None) => {
                return Err(SimError::InvalidState("combat phase has no combat owner"));
            }
            (RunPhase::Combat, None, None) | (_, None, None) => {
                return Err(SimError::InvalidState("run has no player owner"));
            }
            (_, None, Some(_)) => {
                return Err(SimError::InvalidState(
                    "combat player owner exists outside combat phase",
                ));
            }
            (_, Some(_), Some(_)) => {
                return Err(SimError::InvalidState("run has two player owners"));
            }
            (_, Some(_), None) => {}
        }

        if [
            self.card_rng_counter,
            self.card_random_rng_counter,
            self.treasure_rng_counter,
            self.potion_rng_counter,
            self.relic_rng_counter,
            self.shuffle_rng_counter,
            self.merchant_rng_counter,
            self.event_rng_counter,
            self.misc_rng_counter,
            self.monster_rng_counter,
        ]
        .into_iter()
        .any(|counter| !rng_counter_is_supported(counter))
        {
            return Err(SimError::InvalidState(
                "run RNG counter exceeds the target signed range",
            ));
        }
        if self.omamori_charges_used > OMAMORI_CHARGES
            || self.girya_lifts > GIRYA_MAX_LIFTS
            || self.matryoshka_chests_opened > MATRYOSHKA_MAX_CHESTS
            || self.incense_burner_counter >= INCENSE_BURNER_THRESHOLD
            || self.pen_nib_attacks_played >= PEN_NIB_THRESHOLD
            || self.ink_bottle_cards_played >= INK_BOTTLE_THRESHOLD
            || self.happy_flower_turns >= HAPPY_FLOWER_THRESHOLD
            || self.nunchaku_attacks_played >= NUNCHAKU_THRESHOLD
            || self.tiny_chest_counter >= TINY_CHEST_THRESHOLD
            || self.wing_boots_charges > u32::from(WING_BOOTS_CHARGES)
            || self.neow_lament_combats_remaining > NEOW_LAMENT_COMBATS
        {
            return Err(SimError::InvalidState(
                "run relic counter is outside its stable range",
            ));
        }
        if self.neow_lament_combats_remaining > 0 && !self.relics.contains(&Relic::NeowsLament) {
            return Err(SimError::InvalidState(
                "active Neow's Lament counter has no owned relic",
            ));
        }
        if self.ascension > 20 {
            return Err(SimError::InvalidState("run ascension exceeds 20"));
        }
        if self.shop_remove_count > super::shop::MAX_SHOP_REMOVE_COUNT {
            return Err(SimError::InvalidState(
                "shop remove count exceeds the supported price range",
            ));
        }
        if self.max_hp <= 0 || self.hp < 0 || self.hp > self.max_hp {
            return Err(SimError::InvalidState("run player HP is out of bounds"));
        }
        if self.gold < 0 || self.energy_per_turn < 0 {
            return Err(SimError::InvalidState("run gold or energy is negative"));
        }
        if self.current_floor < 0 || !(1..=4).contains(&self.current_act) {
            return Err(SimError::InvalidState("run floor or act is out of bounds"));
        }
        if (self.has_emerald_key || self.has_ruby_key || self.has_sapphire_key)
            && self.final_act_available != Some(true)
        {
            return Err(SimError::InvalidState(
                "Act 4 key is owned when the final act is unavailable",
            ));
        }
        if let Some(map) = self.map.as_ref() {
            map.validate()?;
            if i32::try_from(map.floor).is_err() {
                return Err(SimError::InvalidState(
                    "map floor exceeds supported run range",
                ));
            }
        }
        if let Some(node_id) = self.emerald_key_node {
            let valid_elite = self.map.as_ref().is_some_and(|map| {
                map.map
                    .node(node_id)
                    .is_some_and(|node| node.room_kind == RoomKind::Elite)
            });
            if self.final_act_available != Some(true)
                || self.has_emerald_key
                || self.map_rng.is_none()
                || !valid_elite
            {
                return Err(SimError::InvalidState(
                    "emerald key marker has no valid elite map node",
                ));
            }
        }
        if self.emerald_key_reward_available {
            let current_node = self.map.as_ref().map(|map| map.current_node);
            if self.phase != RunPhase::Reward
                || self.has_emerald_key
                || self.emerald_key_node != current_node
                || self.reward.is_none()
            {
                return Err(SimError::InvalidState(
                    "emerald key reward has no completed burning elite owner",
                ));
            }
        }

        let mut deck_ids = BTreeSet::new();
        for card in &self.deck {
            if !deck_ids.insert(card.id) {
                return Err(SimError::InvalidState(
                    "duplicate run deck card instance ID",
                ));
            }
            validate_run_card_content(card)?;
        }
        for content_id in &self.pending_obtain_cards {
            if get_card_definition(*content_id).is_none() {
                return Err(SimError::UnknownContent(*content_id));
            }
        }
        for content_id in &self.pending_combat_obtain_cards {
            if get_card_definition(*content_id).is_none() {
                return Err(SimError::UnknownContent(*content_id));
            }
        }
        if self.pending_obtain_cards_bypass_omamori.len() != self.pending_obtain_cards.len() {
            return Err(SimError::InvalidState(
                "pending obtain Omamori metadata does not match pending cards",
            ));
        }
        if let Some(note_card_content_id) = self.note_card_content_id {
            if get_card_definition(note_card_content_id).is_none() {
                return Err(SimError::UnknownContent(note_card_content_id));
            }
            card_instance_after_upgrades(
                CardInstance::new(CardId::new(1), note_card_content_id),
                self.note_card_upgrades,
            )?;
        } else if self.note_card_upgrades != 0 {
            return Err(SimError::InvalidState(
                "missing Note card cannot retain upgrades",
            ));
        }
        let mut owned_relics = Vec::with_capacity(self.relics.len());
        for relic in &self.relics {
            if *relic != Relic::Circlet && owned_relics.contains(relic) {
                return Err(SimError::InvalidState("duplicate owned relic"));
            }
            owned_relics.push(*relic);
        }

        if let Some(combat) = self.combat.as_ref() {
            combat.validate()?;
            if combat.ascension != self.ascension {
                return Err(SimError::InvalidState(
                    "run and combat ascension do not match",
                ));
            }
        }

        if self.pending_event_combat_gold_offer < 0 {
            return Err(SimError::InvalidState(
                "pending event combat gold reward is negative",
            ));
        }
        if self.pending_event_combat_gold_bonus < 0 {
            return Err(SimError::InvalidState(
                "pending event combat gold bonus is negative",
            ));
        }
        if (self.pending_event_combat_gold_offer > 0
            || self.pending_event_combat_gold_bonus > 0
            || self.pending_event_combat_elite_gold
            || self.pending_event_combat_relic_offer.is_some())
            && self.phase != RunPhase::Combat
        {
            return Err(SimError::InvalidState(
                "pending event combat reward exists outside combat",
            ));
        }
        if !self.pending_combat_obtain_cards.is_empty() && self.phase != RunPhase::Combat {
            return Err(SimError::InvalidState(
                "pending combat card obtain exists outside combat",
            ));
        }
        if self.shop_merchant_open && self.shop.is_none() {
            return Err(SimError::InvalidState("open merchant has no shop screen"));
        }
        match self.phase {
            RunPhase::Reward if self.reward.is_none() => {
                return Err(SimError::InvalidState("reward phase has no reward screen"));
            }
            RunPhase::Event if self.event.is_none() => {
                return Err(SimError::InvalidState("event phase has no event screen"));
            }
            RunPhase::Shop if self.shop.is_none() => {
                return Err(SimError::InvalidState("shop phase has no shop screen"));
            }
            RunPhase::Rest if self.current_room_kind() != Some(RoomKind::Rest) => {
                return Err(SimError::InvalidState("rest phase is not in a rest room"));
            }
            RunPhase::Treasure
                if self.treasure_room.is_none()
                    && self.current_room_kind() != Some(RoomKind::Boss) =>
            {
                return Err(SimError::InvalidState(
                    "treasure phase has no treasure room",
                ));
            }
            RunPhase::Victory
                if !matches!(self.current_act, 3 | 4)
                    || self.current_room_kind() != Some(RoomKind::Boss)
                    || self.hp <= 0 =>
            {
                return Err(SimError::InvalidState(
                    "victory phase requires a living final boss room",
                ));
            }
            _ => {}
        }

        if self.reward.is_some() && self.phase != RunPhase::Reward {
            return Err(SimError::InvalidState(
                "reward screen exists outside reward phase",
            ));
        }
        let has_terminal_event = self.phase == RunPhase::Complete
            && self.event.as_ref().is_some_and(|event| {
                event.event == super::event::Event::SpireHeart
                    && event.stage == 4
                    && event.choices.is_empty()
            });
        if self.event.is_some()
            && !matches!(self.phase, RunPhase::Event | RunPhase::Reward)
            && !has_terminal_event
        {
            return Err(SimError::InvalidState(
                "event screen exists outside event, reward, or terminal complete phase",
            ));
        }
        if self.shop.is_some() && !matches!(self.phase, RunPhase::Shop | RunPhase::Reward) {
            return Err(SimError::InvalidState(
                "shop screen exists outside shop or reward phase",
            ));
        }
        if self.shop_merchant_open && !matches!(self.phase, RunPhase::Shop | RunPhase::Reward) {
            return Err(SimError::InvalidState(
                "open merchant exists outside shop or reward phase",
            ));
        }
        // Orrery (and similar shop reward overlays) close the merchant UI while
        // CombatRewardScreen is up; shop state is retained under Reward phase with
        // shop_merchant_open=false until SKIP returns to SHOP_ROOM (FIDL00405).
        if self.treasure_room.is_some()
            && !matches!(self.phase, RunPhase::Treasure | RunPhase::Reward)
        {
            return Err(SimError::InvalidState(
                "treasure room exists outside treasure or reward phase",
            ));
        }
        if let Some(linked_relic) = self
            .treasure_room
            .as_ref()
            .and_then(|treasure| treasure.sapphire_key_relic_offer)
        {
            let linked_reward_present = self.reward.as_ref().is_some_and(|reward| {
                reward.relic_offer == Some(linked_relic)
                    || reward.pending_relic_offer == Some(linked_relic)
                    || reward.queued_relic_offers.contains(&linked_relic)
            });
            if self.phase != RunPhase::Reward
                || self.final_act_available != Some(true)
                || self.has_sapphire_key
                || !linked_reward_present
            {
                return Err(SimError::InvalidState(
                    "sapphire key reward has no valid linked chest relic",
                ));
            }
        }
        if self.rest_room_complete {
            if !matches!(self.phase, RunPhase::Rest | RunPhase::Reward) {
                return Err(SimError::InvalidState(
                    "completed rest room exists outside rest or reward phase",
                ));
            }
            if self.current_room_kind() != Some(RoomKind::Rest) {
                return Err(SimError::InvalidState(
                    "completed rest state is not in a rest room",
                ));
            }
        }
        if self.boss_chest_opened || !self.pending_boss_relic_choices.is_empty() {
            if !matches!(self.phase, RunPhase::Reward | RunPhase::Treasure) {
                return Err(SimError::InvalidState(
                    "boss chest state exists outside reward or treasure phase",
                ));
            }
            if self.current_room_kind() != Some(RoomKind::Boss) {
                return Err(SimError::InvalidState(
                    "boss chest state exists outside a boss room",
                ));
            }
        }

        if let Some(screen) = &self.event {
            super::event::validate_event_screen_authority(self, screen)?;
        }

        match (&self.event, &self.match_and_keep) {
            (Some(screen), Some(state)) if screen.event == super::event::Event::MatchAndKeep => {
                for card in &state.cards {
                    if get_card_definition(card.content_id).is_none() {
                        return Err(SimError::UnknownContent(card.content_id));
                    }
                }
                for content_id in &state.matched_cards {
                    if get_card_definition(*content_id).is_none() {
                        return Err(SimError::UnknownContent(*content_id));
                    }
                }
                if state
                    .first_flipped_index
                    .is_some_and(|index| index >= state.cards.len())
                    || state
                        .second_flipped_index
                        .is_some_and(|index| index >= state.cards.len())
                {
                    return Err(SimError::InvalidState(
                        "Match and Keep flipped card index is out of bounds",
                    ));
                }
                if state.second_flipped_index.is_some() && state.first_flipped_index.is_none() {
                    return Err(SimError::InvalidState(
                        "Match and Keep second flip has no first flip",
                    ));
                }
                if state.first_flipped_index.is_some()
                    && state.first_flipped_index == state.second_flipped_index
                {
                    return Err(SimError::InvalidState(
                        "Match and Keep flipped card indices are not unique",
                    ));
                }
                if state.cards.is_empty() {
                    return Err(SimError::InvalidState("Match and Keep card state is empty"));
                }
                if state.attempts_remaining > 5 {
                    return Err(SimError::InvalidState(
                        "Match and Keep attempts exceed the starting count",
                    ));
                }
                if state.second_flipped_index.is_some() {
                    return Err(SimError::InvalidState(
                        "Match and Keep retains an unresolved second flip",
                    ));
                }
                if let Some(index) = state.first_flipped_index {
                    let card = &state.cards[index];
                    if !card.revealed || card.matched {
                        return Err(SimError::InvalidState(
                            "Match and Keep first flip flags are inconsistent",
                        ));
                    }
                }
                if state
                    .cards
                    .iter()
                    .any(|card| card.matched && !card.revealed)
                {
                    return Err(SimError::InvalidState(
                        "Match and Keep matched card is not revealed",
                    ));
                }
                for content_id in state
                    .cards
                    .iter()
                    .map(|card| card.content_id)
                    .chain(state.matched_cards.iter().copied())
                {
                    let marked_count = state
                        .cards
                        .iter()
                        .filter(|card| card.content_id == content_id && card.matched)
                        .count();
                    let recorded_count = state
                        .matched_cards
                        .iter()
                        .filter(|recorded| **recorded == content_id)
                        .count();
                    if marked_count % 2 != 0 || marked_count / 2 != recorded_count {
                        return Err(SimError::InvalidState(
                            "Match and Keep matched-card accounting is inconsistent",
                        ));
                    }
                }
                match screen.stage {
                    0 | 1
                        if state.attempts_remaining != 5
                            || state.first_flipped_index.is_some()
                            || !state.matched_cards.is_empty()
                            || state.cards.iter().any(|card| card.revealed || card.matched) =>
                    {
                        return Err(SimError::InvalidState(
                            "Match and Keep intro retains modified game state",
                        ));
                    }
                    2 if state.attempts_remaining == 0 && !state.game_done => {
                        return Err(SimError::InvalidState(
                            "Match and Keep play stage has no attempts remaining",
                        ));
                    }
                    2 if state.game_done && state.attempts_remaining != 0 => {
                        return Err(SimError::InvalidState(
                            "Match and Keep gameDone requires exhausted attempts",
                        ));
                    }
                    3 if state.attempts_remaining != 0
                        || state.first_flipped_index.is_some()
                        || !state.game_done =>
                    {
                        return Err(SimError::InvalidState(
                            "Match and Keep completion state is inconsistent",
                        ));
                    }
                    _ => {}
                }
            }
            (Some(screen), None) if screen.event == super::event::Event::MatchAndKeep => {
                return Err(SimError::InvalidState("Match and Keep state is missing"));
            }
            (_, Some(_)) => {
                return Err(SimError::InvalidState(
                    "Match and Keep state exists outside its event",
                ));
            }
            _ => {}
        }
        super::event::validate_pending_obtain_authority(self)?;

        if self.potions.len() + self.empty_potion_slots.len() > self.potion_capacity() {
            return Err(SimError::InvalidState("potion slots exceed capacity"));
        }
        let mut empty_slots = BTreeSet::new();
        for slot in &self.empty_potion_slots {
            if *slot >= self.potion_capacity() || !empty_slots.insert(*slot) {
                return Err(SimError::InvalidState("empty potion slot is invalid"));
            }
        }

        if let Some(reward) = &self.reward {
            let retained_event = self.event.is_some();
            let retained_event_map =
                self.current_room_kind() == Some(RoomKind::Event) && !retained_event;
            // Shop may retain under Reward with the merchant closed (Orrery
            // combat-reward overlay; FIDL00405).
            let retained_shop = self.shop.is_some();
            let retained_rest =
                self.rest_room_complete && self.current_room_kind() == Some(RoomKind::Rest);
            let retained_map_treasure = self.treasure_room.is_some()
                && self.current_room_kind() == Some(RoomKind::Treasure);
            let retained_boss_treasure =
                self.current_room_kind() == Some(RoomKind::Boss) && self.boss_chest_opened;
            let retained_treasure = retained_map_treasure || retained_boss_treasure;
            match reward.continuation {
                RewardContinuation::None => {
                    if self.phase == RunPhase::Reward
                        && (retained_event || retained_shop || retained_rest || retained_treasure)
                    {
                        return Err(SimError::InvalidState(
                            "reward retained owner has no typed continuation",
                        ));
                    }
                }
                RewardContinuation::Rest => {
                    if !retained_rest || retained_event || retained_shop || retained_treasure {
                        return Err(SimError::InvalidState(
                            "rest reward continuation has no completed rest room",
                        ));
                    }
                }
                RewardContinuation::Event
                    if !retained_event || retained_shop || retained_rest || retained_treasure =>
                {
                    return Err(SimError::InvalidState(
                        "event reward continuation has no event screen",
                    ));
                }
                RewardContinuation::Shop
                    if !retained_shop || retained_event || retained_rest || retained_treasure =>
                {
                    return Err(SimError::InvalidState(
                        "shop reward continuation has no retained shop",
                    ));
                }
                RewardContinuation::Map
                    if (!retained_map_treasure && !retained_event_map)
                        || retained_event
                        || retained_shop
                        || retained_rest
                        || retained_boss_treasure =>
                {
                    return Err(SimError::InvalidState(
                        "map reward continuation has no opened treasure-room chest",
                    ));
                }
                RewardContinuation::Treasure
                    if !retained_boss_treasure
                        || retained_event
                        || retained_shop
                        || retained_rest
                        || retained_map_treasure =>
                {
                    return Err(SimError::InvalidState(
                        "treasure reward continuation has no opened chest",
                    ));
                }
                RewardContinuation::Neow
                    if !self.event.as_ref().is_some_and(|event| {
                        event.event == super::event::Event::Neow && event.stage == 2
                    }) || retained_shop
                        || retained_rest
                        || retained_treasure =>
                {
                    return Err(SimError::InvalidState(
                        "Neow reward continuation has no Neow leave screen",
                    ));
                }
                RewardContinuation::Event
                | RewardContinuation::Shop
                | RewardContinuation::Map
                | RewardContinuation::Treasure
                | RewardContinuation::Neow => {}
            }
            validate_run_choice_cards(&reward.choices)?;
            for choices in &reward.queued_card_rewards {
                validate_run_choice_cards(choices)?;
            }
            match reward.card_reward_flow {
                CardRewardFlow::None
                    if !reward.choices.is_empty() || !reward.queued_card_rewards.is_empty() =>
                {
                    return Err(SimError::InvalidState(
                        "card reward choices exist without a card reward flow",
                    ));
                }
                CardRewardFlow::Active {
                    remaining,
                    standalone: true,
                } if remaining.get() != 1 => {
                    return Err(SimError::InvalidState(
                        "standalone card reward requires one screen",
                    ));
                }
                CardRewardFlow::Active { .. } if reward.choices.is_empty() => {
                    return Err(SimError::InvalidState("active card reward has no choices"));
                }
                CardRewardFlow::None
                | CardRewardFlow::Pending { .. }
                | CardRewardFlow::Active { .. } => {}
            }
            if reward.queued_card_rewards.len() > usize::from(reward.remaining_card_reward_count())
            {
                return Err(SimError::InvalidState(
                    "queued card rewards exceed remaining card reward screens",
                ));
            }
            if reward.gold_offer < 0 || reward.stolen_gold_offer < 0 {
                return Err(SimError::InvalidState("reward gold is negative"));
            }
        }
        if let Some(grid) = &self.card_grid {
            use super::grid::GridPurpose;

            match grid.purpose {
                GridPurpose::EmptyCage { remaining } | GridPurpose::NeowRemove { remaining }
                    if !(1..=2).contains(&remaining) =>
                {
                    return Err(SimError::InvalidState(
                        "card grid removal count is outside its authoritative range",
                    ));
                }
                GridPurpose::NeowTransform { count } if !(1..=2).contains(&count) => {
                    return Err(SimError::InvalidState(
                        "Neow transform count is outside its authoritative range",
                    ));
                }
                _ => {}
            }

            let has_phase_owner = match grid.purpose {
                GridPurpose::RestSmith => self.phase == RunPhase::Rest && !self.rest_room_complete,
                GridPurpose::RestRemove => {
                    self.phase == RunPhase::Rest
                        && !self.rest_room_complete
                        && self.relics.contains(&Relic::PeacePipe)
                }
                GridPurpose::ShopRemove => {
                    self.phase == RunPhase::Shop
                        && self.shop.as_ref().is_some_and(|shop| shop.remove_available)
                        && self.shop_merchant_open
                }
                GridPurpose::DollysMirror => {
                    self.phase == RunPhase::Shop
                        && self.shop.is_some()
                        && self.shop_merchant_open
                        && self.relics.contains(&Relic::DollysMirror)
                }
                GridPurpose::EventRemove
                | GridPurpose::EventObtainCard
                | GridPurpose::EventUpgrade
                | GridPurpose::EventTransform { .. }
                | GridPurpose::EventRemoveReturnToEvent { .. }
                | GridPurpose::EventObtainCardReturnToEvent { .. }
                | GridPurpose::EventUpgradeReturnToEvent { .. }
                | GridPurpose::EventTransformReturnToEvent { .. } => {
                    super::grid::event_grid_has_authoritative_owner(self, grid.purpose)
                }
                GridPurpose::NeowRemove { .. }
                | GridPurpose::NeowUpgrade
                | GridPurpose::NeowTransform { .. } => {
                    self.phase == RunPhase::Event
                        && self
                            .event
                            .as_ref()
                            .is_some_and(|screen| screen.event == super::event::Event::Neow)
                }
                GridPurpose::BonfireElementals => {
                    super::grid::event_grid_has_authoritative_owner(self, grid.purpose)
                }
                GridPurpose::DesignerRemoveAndUpgrade => {
                    super::grid::event_grid_has_authoritative_owner(self, grid.purpose)
                }
                GridPurpose::EmptyCage { .. } => {
                    ((self.phase == RunPhase::Event
                        && self
                            .event
                            .as_ref()
                            .is_some_and(|screen| screen.event == super::event::Event::Neow))
                        || (self.phase == RunPhase::Treasure
                            && self.current_room_kind() == Some(RoomKind::Boss)
                            && self.boss_chest_opened))
                        && self.relics.contains(&Relic::EmptyCage)
                }
                GridPurpose::CallingBellCurse => {
                    ((self.phase == RunPhase::Event
                        && self
                            .event
                            .as_ref()
                            .is_some_and(|screen| screen.event == super::event::Event::Neow))
                        || (self.phase == RunPhase::Treasure
                            && self.current_room_kind() == Some(RoomKind::Boss)
                            && self.boss_chest_opened))
                        && self.relics.contains(&Relic::CallingBell)
                }
                GridPurpose::PandorasBox => {
                    ((self.phase == RunPhase::Event
                        && self
                            .event
                            .as_ref()
                            .is_some_and(|screen| screen.event == super::event::Event::Neow))
                        || (self.phase == RunPhase::Treasure
                            && self.current_room_kind() == Some(RoomKind::Boss)
                            && self.boss_chest_opened))
                        && self.relics.contains(&Relic::PandorasBox)
                }
                GridPurpose::Astrolabe => {
                    ((self.phase == RunPhase::Event
                        && self
                            .event
                            .as_ref()
                            .is_some_and(|screen| screen.event == super::event::Event::Neow))
                        || (self.phase == RunPhase::Treasure
                            && self.current_room_kind() == Some(RoomKind::Boss)
                            && self.boss_chest_opened))
                        && self.relics.contains(&Relic::Astrolabe)
                }
                GridPurpose::Bottle { card_type } => {
                    let owns_bottle = match card_type {
                        CardType::Attack => self.relics.contains(&Relic::BottledFlame),
                        CardType::Skill => self.relics.contains(&Relic::BottledLightning),
                        CardType::Power => self.relics.contains(&Relic::BottledTornado),
                        CardType::Status => false,
                    };
                    owns_bottle
                        && match self.phase {
                            RunPhase::Event => self.event.is_some(),
                            RunPhase::Reward => self.reward.is_some(),
                            RunPhase::Shop => self.shop.is_some() && self.shop_merchant_open,
                            _ => false,
                        }
                }
            };
            if !has_phase_owner {
                return Err(SimError::InvalidState(
                    "card grid purpose has no authoritative phase owner",
                ));
            }
            validate_run_choice_cards(&grid.cards)?;
            let mut selected_indices = BTreeSet::new();
            if grid.selected.is_some_and(|index| index >= grid.cards.len())
                || grid
                    .selected_indices
                    .iter()
                    .any(|index| *index >= grid.cards.len())
            {
                return Err(SimError::InvalidState(
                    "card grid selection index is out of bounds",
                ));
            }
            if grid
                .selected_indices
                .iter()
                .any(|index| !selected_indices.insert(*index))
            {
                return Err(SimError::InvalidState(
                    "card grid selection indices contain duplicates",
                ));
            }
            super::grid::validate_grid_payload_authority(self, grid)?;
        }
        if let Some(shop) = &self.shop {
            for slot in &shop.cards {
                validate_run_choice_card_content(&slot.card)?;
                if !shop_card_is_colorless(slot.card.content_id)
                    && shop_card_type(slot.card.content_id).is_none()
                {
                    return Err(SimError::UnsupportedMechanic(slot.card.content_id));
                }
                if slot.price < 0 {
                    return Err(SimError::InvalidState("shop card price is negative"));
                }
            }
            if shop.relics.iter().any(|slot| slot.price < 0)
                || shop.potions.iter().any(|slot| slot.price < 0)
                || shop.remove_cost < 0
            {
                return Err(SimError::InvalidState("shop price is negative"));
            }
            if shop
                .sale_slot
                .is_some_and(|index| index >= shop.cards.len())
            {
                return Err(SimError::InvalidState("shop sale slot is out of bounds"));
            }
        }

        Ok(())
    }

    #[must_use]
    pub fn rng_stream_state(&self, stream: RunRngStream) -> RunRngStreamState {
        match stream {
            RunRngStream::CardReward => RunRngStreamState {
                seed: self.reward_rng_seed,
                counter: self.card_rng_counter,
            },
            RunRngStream::CardRandom => RunRngStreamState {
                seed: self.reward_rng_seed.wrapping_add(self.current_floor as u64),
                counter: self.card_random_rng_counter,
            },
            RunRngStream::Event => RunRngStreamState {
                seed: self.event_rng_seed,
                counter: self.event_rng_counter,
            },
            RunRngStream::Merchant => RunRngStreamState {
                seed: self.merchant_rng_seed,
                counter: self.merchant_rng_counter,
            },
            RunRngStream::Misc => RunRngStreamState {
                seed: self.misc_rng_seed,
                counter: self.misc_rng_counter,
            },
            RunRngStream::Potion => RunRngStreamState {
                seed: self.potion_rng_seed,
                counter: self.potion_rng_counter,
            },
            RunRngStream::Relic => RunRngStreamState {
                seed: self.relic_rng_seed,
                counter: self.relic_rng_counter,
            },
            RunRngStream::Shuffle => RunRngStreamState {
                seed: self.shuffle_rng_seed,
                counter: self.shuffle_rng_counter,
            },
            RunRngStream::Treasure => RunRngStreamState {
                seed: self.treasure_rng_seed,
                counter: self.treasure_rng_counter,
            },
        }
    }

    pub fn set_rng_stream_counter(&mut self, stream: RunRngStream, counter: u32) {
        match stream {
            RunRngStream::CardReward => self.card_rng_counter = counter,
            RunRngStream::CardRandom => self.card_random_rng_counter = counter,
            RunRngStream::Event => self.event_rng_counter = counter,
            RunRngStream::Merchant => self.merchant_rng_counter = counter,
            RunRngStream::Misc => self.misc_rng_counter = counter,
            RunRngStream::Potion => self.potion_rng_counter = counter,
            RunRngStream::Relic => self.relic_rng_counter = counter,
            RunRngStream::Shuffle => self.shuffle_rng_counter = counter,
            RunRngStream::Treasure => self.treasure_rng_counter = counter,
        }
    }

    #[must_use]
    pub fn rng_for_stream(&self, stream: RunRngStream) -> StsRng {
        let state = self.rng_stream_state(stream);
        let trace_stream = match stream {
            RunRngStream::CardReward => RngTraceStream::CardReward,
            RunRngStream::CardRandom => RngTraceStream::CardRandom,
            RunRngStream::Event => RngTraceStream::Event,
            RunRngStream::Merchant => RngTraceStream::Merchant,
            RunRngStream::Misc => RngTraceStream::Misc,
            RunRngStream::Potion => RngTraceStream::Potion,
            RunRngStream::Relic => RngTraceStream::Relic,
            RunRngStream::Shuffle => RngTraceStream::Shuffle,
            RunRngStream::Treasure => RngTraceStream::Treasure,
        };
        StsRng::with_counter_for_stream(state.seed as i64, state.counter, trace_stream)
    }

    /// Foreign Influence is the first modeled combat consumer of native cardRng.
    /// Transfer its simulator-owned stream into combat lazily, on an accepted
    /// action. No observed choices/state participate and no RNG is drawn here.
    pub(crate) fn provision_combat_card_rng(&mut self) {
        let needed = self.combat.as_ref().is_some_and(|c| {
            c.run_card_rng.is_none()
                && c.authoritative_cards().iter().any(|card| {
                    card.content_id == crate::content::cards::FOREIGN_INFLUENCE_ANY_COLOR_ID
                })
        });
        if needed {
            let rng = self.rng_for_stream(RunRngStream::CardReward);
            self.combat.as_mut().expect("checked combat").run_card_rng = Some(rng);
        }
    }

    pub fn store_rng_counter(&mut self, stream: RunRngStream, rng: &StsRng) {
        self.set_rng_stream_counter(stream, rng.counter());
    }

    pub fn init_combat(&self, base: CombatState) -> SimResult<CombatState> {
        let mut combat = base;
        combat.player.authority = self
            .run_player
            .as_ref()
            .ok_or(SimError::InvalidState(
                "combat initialization requires the run player owner",
            ))?
            .clone();
        combat.player.max_energy = self.energy_per_turn;
        combat.player.energy = self.energy_per_turn;
        // PrismaticShard.onEquip grants one orb slot to a non-Defect. Combat
        // bases are commonly built before RunState relics are copied in, so
        // preserve any existing slots while deriving the Shard minimum here.
        if self.relics.contains(&Relic::PrismaticShard) {
            combat.max_orbs = combat.max_orbs.max(1);
        }
        if self.relics.contains(&Relic::Toolbox) {
            // AbstractRoom parks DrawCardAction behind Toolbox's opening
            // ChooseOneColorless action. Keep the shuffled pile authoritative
            // until that decision settles instead of exposing the hand early.
            combat.defer_opening_hand_draw();
        }
        combat.ascension = self.ascension;
        if matches!(
            self.current_room_kind(),
            Some(RoomKind::Elite | RoomKind::Boss)
        ) && self.relics.contains(&Relic::SlaversCollar)
        {
            combat.player.max_energy =
                checked_combat_initialization_add(combat.player.max_energy, SLAVERS_COLLAR_ENERGY)?;
            combat.player.energy =
                checked_combat_initialization_add(combat.player.energy, SLAVERS_COLLAR_ENERGY)?;
        }
        if self.current_room_kind() == Some(RoomKind::Boss)
            && self.relics.contains(&Relic::Pantograph)
        {
            crate::relic::heal_combat_player_with_relics(&mut combat, PANTOGRAPH_HEAL)?;
        }
        if self.current_room_kind() == Some(RoomKind::Elite)
            && self.relics.contains(&Relic::PreservedInsect)
        {
            for monster in &mut combat.monsters {
                monster.hp = i32::try_from(
                    (i64::from(monster.hp) * i64::from(PRESERVED_INSECT_HP_NUMERATOR)
                        / i64::from(PRESERVED_INSECT_HP_DENOMINATOR))
                    .max(1),
                )
                .map_err(|_| SimError::InvalidState("combat HP bounds overflow i32"))?;
            }
        }
        if self.current_room_kind() == Some(RoomKind::Elite)
            && self.relics.contains(&Relic::SlingOfCourage)
        {
            checked_add_relic_strength(
                &mut combat.player.powers.strength,
                combat.player.temp_strength,
                SLING_OF_COURAGE_STRENGTH,
            )?;
        }
        if self.relics.contains(&Relic::DuVuDoll) {
            let curses = i32::try_from(
                self.deck
                    .iter()
                    .filter(|card| is_curse_content_id(card.content_id))
                    .count(),
            )
            .map_err(|_| SimError::InvalidState("combat curse count exceeds i32"))?;
            let strength =
                curses
                    .checked_mul(DU_VU_DOLL_STRENGTH_PER_CURSE)
                    .ok_or(SimError::InvalidState(
                        "combat integer multiplication overflows i32",
                    ))?;
            checked_add_relic_strength(
                &mut combat.player.powers.strength,
                combat.player.temp_strength,
                strength,
            )?;
        }
        if self.relics.contains(&Relic::Girya) {
            let strength = i32::try_from(self.girya_lifts)
                .map_err(|_| SimError::InvalidState("Girya lifts exceed i32"))?;
            checked_add_relic_strength(
                &mut combat.player.powers.strength,
                combat.player.temp_strength,
                strength,
            )?;
        }
        if self.relics.contains(&Relic::AncientTeaSet) && self.ancient_tea_set_armed {
            combat.player.energy =
                checked_combat_initialization_add(combat.player.energy, ANCIENT_TEA_SET_ENERGY)?;
        }
        if self.relics.contains(&Relic::PhilosophersStone) {
            for monster in &mut combat.monsters {
                checked_add_relic_strength(
                    &mut monster.powers.strength,
                    0,
                    PHILOSOPHERS_STONE_MONSTER_STRENGTH,
                )?;
            }
        }
        if !combat.opening_turn_pending {
            apply_start_of_combat_relics(&mut combat, &self.relics)?;
        }
        if !combat.opening_turn_pending && self.relics.contains(&Relic::Enchiridion) {
            add_enchiridion_power_to_hand(&mut combat)?;
        }
        if !combat.opening_turn_pending && self.relics.contains(&Relic::GamblingChip) {
            crate::relic::apply_opening_post_draw_choice_relics(&mut combat)?;
        }
        if !combat.opening_turn_pending && self.relics.contains(&Relic::Toolbox) {
            let next_card_id = combat.reserve_card_instance_ids(3)?;
            let choices = colorless_discovery_card_choices(&mut combat.rng.card_random_rng, 3)
                .into_iter()
                .enumerate()
                .map(|(index, content_id)| {
                    CardInstance::new(CardId::new(next_card_id + index as u64), content_id)
                })
                .collect();
            if let Some(existing) =
                combat
                    .decision
                    .replace(CombatDecisionState::ToolboxCardReward {
                        choices,
                        pending_actions: Default::default(),
                    })
            {
                combat.queued_decisions.push_back(existing);
            }
        }
        if !combat.opening_turn_pending {
            crate::relic::apply_start_of_player_turn_post_draw_relics(&mut combat)?;
        }
        Ok(combat)
    }

    pub fn init_combat_consuming_relics(&mut self, base: CombatState) -> SimResult<CombatState> {
        let mut combat = self.init_combat(base)?;
        if self.neow_lament_combats_remaining > 0 {
            apply_neow_lament_to_combat(&mut combat);
            self.neow_lament_combats_remaining -= 1;
        }
        if self.ancient_tea_set_armed {
            self.ancient_tea_set_armed = false;
        }
        if self.relics.contains(&Relic::Toolbox) || self.relics.contains(&Relic::Enchiridion) {
            self.card_random_rng_counter = combat.rng.card_random_rng.counter();
        }
        Ok(combat)
    }

    #[must_use]
    pub fn card_random_rng(&self) -> StsRng {
        self.rng_for_stream(RunRngStream::CardRandom)
    }

    pub fn reset_card_random_rng_for_combat(&mut self) {
        self.card_random_rng_counter = 0;
    }

    #[must_use]
    pub fn current_room_kind(&self) -> Option<RoomKind> {
        if let Some(room_kind) = self.current_room_override {
            return Some(room_kind);
        }
        self.map.as_ref().and_then(|map_state| {
            map_state
                .map
                .node(map_state.current_node)
                .map(|node| node.room_kind)
        })
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    #[must_use]
    pub fn combat_fixture() -> Self {
        Self::combat_fixture_with_relics(Vec::new())
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    #[must_use]
    pub fn combat_fixture_with_relics(relics: Vec<Relic>) -> Self {
        Self::combat_fixture_with_options(relics, 0)
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    #[must_use]
    pub fn combat_fixture_with_ascension(ascension: u8) -> Self {
        Self::combat_fixture_with_options(Vec::new(), ascension)
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    #[must_use]
    pub fn combat_fixture_with_options(relics: Vec<Relic>, ascension: u8) -> Self {
        let deck = crate::content::deck::ironclad_starter_deck_for_ascension(ascension);
        let mut run = Self {
            #[cfg(test)]
            clone_probe: RunCloneProbe,
            phase: RunPhase::Combat,
            training_external_rng: None,
            deck,
            run_player: Some(PlayerAuthorityState {
                hp: IRONCLAD_A0_BASE_HP,
                max_hp: IRONCLAD_A0_BASE_HP,
                relics,
                ..PlayerAuthorityState::default()
            }),
            gold: STARTING_GOLD,
            energy_per_turn: BASE_PLAYER_ENERGY,
            map: None,
            map_rng: None,
            emerald_key_node: None,
            current_room_override: None,
            combat: None,
            reward: None,
            event: None,
            match_and_keep: None,
            shop: None,
            shop_merchant_open: false,
            map_room_screen: None,
            card_grid: None,
            potions: Vec::new(),
            empty_potion_slots: Vec::new(),
            pending_obtain_cards: Vec::new(),
            pending_obtain_provenance: Vec::new(),
            pending_event_transform: None,
            pending_astrolabe_transform: None,
            pending_obtain_cards_bypass_omamori: Vec::new(),
            pending_combat_obtain_cards: Vec::new(),
            pending_external_rng: Vec::new(),
            event_rng_seed: 0,
            reward_rng_seed: 0,
            card_rng_counter: 0,
            card_random_rng_counter: 0,
            card_rarity_factor: default_card_rarity_factor(),
            treasure_rng_seed: 0,
            treasure_rng_counter: 0,
            potion_rng_seed: 0,
            potion_rng_counter: 0,
            potion_chance: 0,
            relic_rng_seed: 0,
            relic_rng_counter: 0,
            shuffle_rng_seed: 0,
            shuffle_rng_counter: 0,
            colorless_card_pool: Vec::new(),
            relic_pools: None,
            omamori_charges_used: 0,
            maw_bank_broken: false,
            ancient_tea_set_armed: false,
            girya_lifts: 0,
            matryoshka_chests_opened: 0,
            nloths_mask_used: false,
            tiny_chest_counter: 0,
            event_room_monster_chance: EventRoomChance::new(DEFAULT_EVENT_ROOM_MONSTER_CHANCE),
            event_room_shop_chance: EventRoomChance::new(DEFAULT_EVENT_ROOM_SHOP_CHANCE),
            event_room_treasure_chance: EventRoomChance::new(DEFAULT_EVENT_ROOM_TREASURE_CHANCE),
            wing_boots_charges: 0,
            neow_lament_combats_remaining: 0,
            normal_combat_count: 0,
            elite_combat_count: 0,
            merchant_rng_seed: 0,
            merchant_rng_counter: 0,
            event_rng_counter: 0,
            misc_rng_seed: 0,
            misc_rng_counter: 0,
            pending_event_combat_gold_offer: 0,
            pending_event_combat_gold_bonus: 0,
            pending_event_combat_elite_gold: false,
            pending_event_combat_relic_offer: None,
            pending_event_combat_rng: None,
            monster_rng_seed: 0,
            monster_rng_counter: 0,
            normal_encounter_list: Vec::new(),
            elite_encounter_list: Vec::new(),
            current_floor: 0,
            current_act: 1,
            playtime_seconds: 0,
            note_card_content_id: default_note_card_content_id(),
            note_card_upgrades: 0,
            final_act_available: None,
            has_emerald_key: false,
            has_ruby_key: false,
            has_sapphire_key: false,
            emerald_key_reward_available: false,
            act1_boss: Act1Boss::default(),
            act3_boss: Act3Boss::default(),
            act3_second_boss: None,
            shop_remove_count: 0,
            act1_event_list: Vec::new(),
            act1_shrine_list: Vec::new(),
            act2_event_list: Vec::new(),
            act2_shrine_list: Vec::new(),
            act3_event_list: Vec::new(),
            act3_shrine_list: Vec::new(),
            special_one_time_event_list: Vec::new(),
            special_one_time_events_initialized: false,
            ascension,
            treasure_room: None,
            boss_chest_opened: false,
            pending_boss_relic_choices: Vec::new(),
            rest_room_complete: false,
            act2_boss: None,
            terminal_outcome: None,
        };
        let combat = run
            .init_combat(CombatState::initial_fixture())
            .expect("combat initializes");
        run.install_combat_owner(combat)
            .expect("combat owner installs");
        run
    }

    fn ironclad_run_base(ascension: u8) -> Self {
        let max_hp = if ascension >= 14 {
            IRONCLAD_A0_BASE_HP - 5
        } else {
            IRONCLAD_A0_BASE_HP
        };
        // AbstractDungeon.dungeonTransitionSetup: A14 reduces maxHealth first,
        // then A6 sets currentHealth = MathUtils.round(maxHealth * 0.9f) (68/75 on A14+).
        let hp = if ascension >= 6 {
            (max_hp as f32 * 0.9_f32 + 0.5_f32).floor() as i32
        } else {
            max_hp
        };
        Self {
            #[cfg(test)]
            clone_probe: RunCloneProbe,
            phase: RunPhase::Idle,
            training_external_rng: None,
            deck: crate::content::deck::ironclad_starter_deck_for_ascension(ascension),
            run_player: Some(PlayerAuthorityState {
                hp,
                max_hp,
                relics: Vec::new(),
                ..PlayerAuthorityState::default()
            }),
            gold: STARTING_GOLD,
            energy_per_turn: BASE_PLAYER_ENERGY,
            map: None,
            map_rng: None,
            emerald_key_node: None,
            current_room_override: None,
            combat: None,
            reward: None,
            event: None,
            match_and_keep: None,
            shop: None,
            shop_merchant_open: false,
            map_room_screen: None,
            card_grid: None,
            potions: Vec::new(),
            empty_potion_slots: Vec::new(),
            pending_obtain_cards: Vec::new(),
            pending_obtain_provenance: Vec::new(),
            pending_event_transform: None,
            pending_astrolabe_transform: None,
            pending_obtain_cards_bypass_omamori: Vec::new(),
            pending_combat_obtain_cards: Vec::new(),
            pending_external_rng: Vec::new(),
            event_rng_seed: 0,
            reward_rng_seed: 0,
            card_rng_counter: 0,
            card_random_rng_counter: 0,
            card_rarity_factor: default_card_rarity_factor(),
            treasure_rng_seed: 0,
            treasure_rng_counter: 0,
            potion_rng_seed: 0,
            potion_rng_counter: 0,
            potion_chance: 0,
            relic_rng_seed: 0,
            relic_rng_counter: 0,
            shuffle_rng_seed: 0,
            shuffle_rng_counter: 0,
            colorless_card_pool: Vec::new(),
            relic_pools: None,
            omamori_charges_used: 0,
            maw_bank_broken: false,
            ancient_tea_set_armed: false,
            girya_lifts: 0,
            matryoshka_chests_opened: 0,
            nloths_mask_used: false,
            tiny_chest_counter: 0,
            event_room_monster_chance: EventRoomChance::new(DEFAULT_EVENT_ROOM_MONSTER_CHANCE),
            event_room_shop_chance: EventRoomChance::new(DEFAULT_EVENT_ROOM_SHOP_CHANCE),
            event_room_treasure_chance: EventRoomChance::new(DEFAULT_EVENT_ROOM_TREASURE_CHANCE),
            wing_boots_charges: 0,
            neow_lament_combats_remaining: 0,
            normal_combat_count: 0,
            elite_combat_count: 0,
            merchant_rng_seed: 0,
            merchant_rng_counter: 0,
            event_rng_counter: 0,
            misc_rng_seed: 0,
            misc_rng_counter: 0,
            pending_event_combat_gold_offer: 0,
            pending_event_combat_gold_bonus: 0,
            pending_event_combat_elite_gold: false,
            pending_event_combat_relic_offer: None,
            pending_event_combat_rng: None,
            monster_rng_seed: 0,
            monster_rng_counter: 0,
            normal_encounter_list: Vec::new(),
            elite_encounter_list: Vec::new(),
            current_floor: 0,
            current_act: 1,
            playtime_seconds: 0,
            note_card_content_id: default_note_card_content_id(),
            note_card_upgrades: 0,
            final_act_available: None,
            has_emerald_key: false,
            has_ruby_key: false,
            has_sapphire_key: false,
            emerald_key_reward_available: false,
            act1_boss: Act1Boss::default(),
            act3_boss: Act3Boss::default(),
            act3_second_boss: None,
            shop_remove_count: 0,
            act1_event_list: Vec::new(),
            act1_shrine_list: Vec::new(),
            act2_event_list: Vec::new(),
            act2_shrine_list: Vec::new(),
            act3_event_list: Vec::new(),
            act3_shrine_list: Vec::new(),
            special_one_time_event_list: Vec::new(),
            special_one_time_events_initialized: false,
            ascension,
            treasure_room: None,
            boss_chest_opened: false,
            pending_boss_relic_choices: Vec::new(),
            rest_room_complete: false,
            act2_boss: None,
            terminal_outcome: None,
        }
    }

    /// Explicit deterministic map fixture for tests and examples.
    /// Production runs must use [`Self::seeded_ironclad`].
    #[cfg(any(test, feature = "test-fixtures"))]
    #[must_use]
    pub fn map_fixture() -> Self {
        let mut run = Self::ironclad_run_base(0);
        run.map = Some(crate::map::milestone8_fixture());
        run
    }

    /// Start a deterministic seeded Ironclad run from production state.
    #[must_use]
    pub fn seeded_ironclad(seed: u64, ascension: u8) -> Self {
        Self::try_seeded_ironclad(seed, ascension).expect("static target encounter pools are valid")
    }

    pub fn try_seeded_ironclad(seed: u64, ascension: u8) -> SimResult<Self> {
        Self::try_seeded_ironclad_with_boss_unlocks(
            seed,
            ascension,
            crate::content::encounters::BossUnlockState::default(),
        )
    }

    /// Configure the profile-backed final act and select this act's burning elite.
    /// Selection advances only simulator-owned map RNG, matching
    /// `AbstractDungeon.setEmeraldElite` after map generation.
    pub fn set_final_act_available(&mut self, available: Option<bool>) -> SimResult<()> {
        self.final_act_available = available;
        self.emerald_key_node = None;
        if available == Some(true) && !self.has_emerald_key {
            let elite_nodes = self
                .map
                .as_ref()
                .ok_or(SimError::InvalidState("final act run has no map"))?
                .map
                .nodes
                .iter()
                .filter(|node| node.room_kind == RoomKind::Elite)
                .map(|node| node.id)
                .collect::<Vec<_>>();
            if elite_nodes.is_empty() {
                return Err(SimError::InvalidState(
                    "final act map has no elite node for the emerald key",
                ));
            }
            let map_rng = self
                .map_rng
                .as_mut()
                .ok_or(SimError::InvalidState("final act run has no map RNG"))?;
            let index = map_rng.random_int((elite_nodes.len() - 1) as i32) as usize;
            self.emerald_key_node = Some(elite_nodes[index]);
        }
        Ok(())
    }

    /// Fallible production constructor for a deterministic seeded Ironclad run.
    pub fn try_seeded_ironclad_with_boss_unlocks(
        seed: u64,
        ascension: u8,
        boss_unlocks: crate::content::encounters::BossUnlockState,
    ) -> SimResult<Self> {
        let mut run = Self::ironclad_run_base(ascension);
        let (map, map_rng) = crate::map::target::generate_target_fixed_map_with_rng_for_ascension(
            seed as i64,
            TargetMapAct::Exordium,
            ascension,
        );
        run.map = Some(map);
        run.map_rng = Some(map_rng);
        run.act1_boss = crate::content::encounters::target_exordium_act_one_boss_kind_with_unlocks(
            seed as i64,
            boss_unlocks,
        )?;
        // Match the existing City boss combat lookup (which uses default unlocks).
        // Cache its result here, not during observation or legal-action projection.
        run.act2_boss = Some(crate::content::encounters::try_target_city_act_two_boss(
            seed as i64,
        )?);
        let (act3_boss, act3_second_boss) =
            crate::content::encounters::target_beyond_act_three_bosses_with_unlocks(
                seed as i64,
                boss_unlocks,
            )?;
        run.act3_boss = act3_boss;
        run.act3_second_boss = if ascension >= 20 {
            act3_second_boss
        } else {
            None
        };
        run.relics = vec![Relic::BurningBlood];
        run.phase = RunPhase::Event;
        run.event = Some(super::event::neow_talk_screen());
        run.ascension = ascension;
        run.event_rng_seed = seed;
        run.reward_rng_seed = seed;
        run.treasure_rng_seed = seed;
        run.potion_rng_seed = seed;
        run.relic_rng_seed = seed;
        run.shuffle_rng_seed = seed;
        run.merchant_rng_seed = seed;
        run.misc_rng_seed = seed;
        // Exordium changes the act music after initializing miscRng. The
        // target music selector consumes miscRng.random(1), before Neow and
        // any relic onEquip callback can use the stream.
        let mut misc_rng = run.rng_for_stream(RunRngStream::Misc);
        let _ = misc_rng.random_int(1);
        run.store_rng_counter(RunRngStream::Misc, &misc_rng);
        run.monster_rng_seed = seed;
        // AbstractDungeon.initializeRelicList runs during dungeon setup,
        // before Neow and any later relic rewards advance relicRng. Keep the
        // shuffled pools authoritative from the start instead of initializing
        // them lazily at the first shop/reward boundary.
        run.ensure_ironclad_relic_pools();
        Ok(run)
    }

    pub fn reinit_misc_rng_for_floor(&mut self) {
        let base = self.reward_rng_seed as i64;
        self.misc_rng_seed = base.wrapping_add(i64::from(self.current_floor)) as u64;
        self.misc_rng_counter = 0;
        self.shuffle_rng_seed = self.reward_rng_seed.wrapping_add(self.current_floor as u64);
        self.shuffle_rng_counter = 0;
    }

    pub fn reinit_room_rngs_for_floor(&mut self) {
        self.card_random_rng_counter = 0;
        self.reinit_misc_rng_for_floor();
    }

    pub fn ensure_ironclad_relic_pools(&mut self) {
        if self.relic_pools.is_none() {
            self.initialize_ironclad_relic_pools();
        }
    }

    /// Target `Exordium` dungeon setup calls `initializeRelicList`: populate and
    /// shuffle each tier with a fresh `relicRng.randomLong()`, then strip relics
    /// already owned when entering from a loaded run. Later acts retain these
    /// pools and their depletion order.
    fn initialize_ironclad_relic_pools(&mut self) {
        let mut rng = StsRng::with_counter_for_stream(
            self.relic_rng_seed as i64,
            self.relic_rng_counter,
            RngTraceStream::Relic,
        );
        self.relic_pools = Some(initialize_ironclad_relic_pools(&mut rng));
        self.relic_rng_counter = rng.counter();
        let owned_keys: Vec<_> = self.relics.clone();
        if let Some(pools) = self.relic_pools.as_mut() {
            for key in owned_keys {
                pools.remove_relic(key);
            }
        }
    }

    #[must_use]
    pub fn relic_spawn_context(&self, floor_num: i32, shop_room: bool) -> RelicSpawnContext {
        RelicSpawnContext {
            floor_num,
            shop_room,
            owned_relics: self.relics.clone(),
            has_non_basic_attack: self.deck.iter().any(|card| {
                card_type_and_rarity(card.content_id).is_some_and(|(card_type, _)| {
                    card_type == CardType::Attack && !is_basic_starter_card(card.content_id)
                })
            }),
            has_non_basic_skill: self.deck.iter().any(|card| {
                card_type_and_rarity(card.content_id).is_some_and(|(card_type, _)| {
                    card_type == CardType::Skill && !is_basic_starter_card(card.content_id)
                })
            }),
            has_power: self.deck.iter().any(|card| {
                card_type_and_rarity(card.content_id)
                    .is_some_and(|(card_type, _)| card_type == CardType::Power)
            }),
        }
    }

    pub(crate) fn reserve_card_instance_ids(&self, count: usize) -> SimResult<u64> {
        // Merchant offers are card instances too. A Courier restock can add a
        // purchased offer to the deck while other offers remain in the shop;
        // allocation must stay above both sets or the next purchase can reuse an
        // unsold offer's ID and fail strict uniqueness validation. Open reward
        // overlays hold the same class of ephemeral IDs. Card grids do not:
        // Duplicator/Library validation recomputes those IDs from the current
        // deck/shop/reward high-water mark.
        let max_id = self
            .deck
            .iter()
            .map(|card| card.id.get())
            .chain(
                self.shop
                    .as_ref()
                    .into_iter()
                    .flat_map(|shop| shop.cards.iter().map(|offer| offer.card.id.get())),
            )
            .chain(self.reward.as_ref().into_iter().flat_map(|reward| {
                reward
                    .choices
                    .iter()
                    .chain(reward.queued_card_rewards.iter().flatten())
                    .map(|card| card.id.get())
            }))
            .max()
            .unwrap_or(0);
        reserve_card_instance_id_range(max_id, count)
    }

    pub fn next_card_instance_id(&self) -> SimResult<u64> {
        self.reserve_card_instance_ids(1)
    }

    pub fn gain_deck_card(&mut self, content_id: ContentId) -> SimResult<()> {
        if self.should_omamori_prevent_card(content_id) {
            self.omamori_charges_used = self
                .omamori_charges_used
                .checked_add(1)
                .ok_or(SimError::InvalidState("Omamori charge usage overflows u32"))?;
            return Ok(());
        }
        let id = CardId::new(self.next_card_instance_id()?);
        self.add_deck_card(pending_obtain_card_instance(id, content_id))
    }

    pub fn queue_pending_obtain_card(&mut self, content_id: ContentId) {
        let omamori_charges_used_before = self.omamori_charges_used;
        let omamori_owned = self.relics.contains(&Relic::Omamori);
        self.pending_obtain_provenance
            .push(PendingObtainProvenance {
                content_id,
                omamori_charges_used_before,
                omamori_owned,
            });
        if self.should_omamori_prevent_card(content_id) {
            self.omamori_charges_used += 1;
            return;
        }
        self.pending_obtain_cards.push(content_id);
        self.pending_obtain_cards_bypass_omamori.push(true);
    }

    /// Queue a card obtain created by an action in the combat queue.
    pub fn queue_pending_combat_obtain_card(&mut self, content_id: ContentId) -> SimResult<()> {
        if self.should_omamori_prevent_card(content_id) {
            self.omamori_charges_used = self
                .omamori_charges_used
                .checked_add(1)
                .ok_or(SimError::InvalidState("Omamori charge usage overflows u32"))?;
            return Ok(());
        }
        self.pending_combat_obtain_cards.push(content_id);
        Ok(())
    }

    /// Commit combat-queued card obtains after the next combat transition.
    pub fn flush_pending_combat_obtain_cards(&mut self) -> SimResult<()> {
        let pending = std::mem::take(&mut self.pending_combat_obtain_cards);
        for content_id in pending {
            self.gain_deck_card(content_id)?;
        }
        Ok(())
    }

    pub fn flush_pending_obtain_cards(&mut self) -> SimResult<()> {
        self.transactional_mutation(|next| {
            let pending = std::mem::take(&mut next.pending_obtain_cards);
            let bypass_omamori = std::mem::take(&mut next.pending_obtain_cards_bypass_omamori);
            if bypass_omamori.len() != pending.len() {
                return Err(SimError::InvalidState(
                    "pending obtain Omamori metadata does not match pending cards",
                ));
            }
            next.pending_obtain_provenance.clear();
            next.pending_event_transform = None;
            next.pending_astrolabe_transform = None;
            for (bypassed, content_id) in bypass_omamori.into_iter().zip(pending) {
                if bypassed {
                    let id = CardId::new(next.next_card_instance_id()?);
                    next.add_deck_card_inner_with_omamori(
                        pending_obtain_card_instance(id, content_id),
                        false,
                    )?;
                } else {
                    next.gain_deck_card(content_id)?;
                }
            }
            Ok(())
        })
    }

    pub fn add_deck_card(&mut self, card: CardInstance) -> SimResult<()> {
        self.transactional_mutation(|next| next.add_deck_card_inner(card))
    }

    /// Add a reward-screen card instance that was already finalized at generation
    /// (natural upgrade rolls + egg preview). Do not re-apply obtain eggs.
    pub fn add_finalized_reward_deck_card(&mut self, card: CardInstance) -> SimResult<()> {
        self.transactional_mutation(|next| next.add_deck_card_inner_with_options(card, true, false))
    }

    fn add_deck_card_inner(&mut self, card: CardInstance) -> SimResult<()> {
        self.add_deck_card_inner_with_options(card, true, true)
    }

    fn add_deck_card_inner_with_omamori(
        &mut self,
        card: CardInstance,
        apply_omamori: bool,
    ) -> SimResult<()> {
        self.add_deck_card_inner_with_options(card, apply_omamori, true)
    }

    fn add_deck_card_inner_with_options(
        &mut self,
        mut card: CardInstance,
        apply_omamori: bool,
        apply_obtain_eggs: bool,
    ) -> SimResult<()> {
        validate_run_card_content(&card)?;
        if self.deck.iter().any(|existing| existing.id == card.id) {
            return Err(SimError::InvalidState(
                "duplicate run deck card instance ID",
            ));
        }
        if apply_omamori && self.should_omamori_prevent_card(card.content_id) {
            self.omamori_charges_used = self
                .omamori_charges_used
                .checked_add(1)
                .ok_or(SimError::InvalidState("Omamori charge usage overflows u32"))?;
            return Ok(());
        }
        if apply_obtain_eggs {
            card = self.card_after_card_add_relics(card)?;
        }
        let content_id = card.content_id;
        self.deck.push(card);
        self.apply_card_added_relics(content_id)
    }

    pub fn remove_deck_card(&mut self, card_id: CardId) -> Option<CardInstance> {
        let index = self.deck.iter().position(|card| card.id == card_id)?;
        let card = self.deck.remove(index);
        self.apply_card_removed_effects(card.content_id);
        Some(card)
    }

    fn should_omamori_prevent_card(&self, content_id: ContentId) -> bool {
        self.relics.contains(&Relic::Omamori)
            && is_curse_content_id(content_id)
            && self.omamori_charges_used < OMAMORI_CHARGES
    }

    pub(crate) fn content_id_after_card_add_relics(
        &self,
        content_id: ContentId,
    ) -> SimResult<ContentId> {
        if !self
            .relics
            .iter()
            .any(|relic| matches!(relic, Relic::MoltenEgg | Relic::ToxicEgg | Relic::FrozenEgg))
        {
            return Ok(content_id);
        }
        let card_type = Self::card_type_for_obtain(content_id)?;
        Ok(if self.has_matching_obtain_egg(card_type) {
            get_card_definition(content_id)
                .and_then(|d| d.upgrade)
                .unwrap_or(content_id)
        } else {
            content_id
        })
    }

    pub(crate) fn card_after_card_add_relics(
        &self,
        mut card: CardInstance,
    ) -> SimResult<CardInstance> {
        let content_id = self.content_id_after_card_add_relics(card.content_id)?;
        // Public library type metadata is independent of effect support. A
        // known but unmodeled card must not be upgraded by a nonmatching egg.
        let has_matching_egg =
            self.has_matching_obtain_egg(Self::card_type_for_obtain(card.content_id)?);
        // Reward generation may already have upgraded Searing Blow before the
        // obtain-egg preview. Preserve that authoritative instance count instead
        // of turning one natural upgrade into a second one (FIDL01326).
        let already_upgraded = card.searing_blow_upgrades > 0;
        if has_matching_egg && !already_upgraded {
            if let Some(upgraded) = upgrade_card_instance(card)? {
                return Ok(upgraded);
            }
        }
        card.content_id = content_id;
        Ok(card)
    }

    fn card_type_for_obtain(content_id: ContentId) -> SimResult<CardType> {
        if let Some(definition) = get_card_definition(content_id) {
            return Ok(definition.card_type);
        }
        let key = super::reward::any_color_reward_card_key(content_id)
            .ok_or(SimError::UnknownContent(content_id))?;
        crate::content::card_library_types::card_type(key)
            .ok_or(SimError::UnsupportedMechanic(content_id))
    }

    fn has_matching_obtain_egg(&self, card_type: CardType) -> bool {
        match card_type {
            CardType::Attack => self.relics.contains(&Relic::MoltenEgg),
            CardType::Skill => self.relics.contains(&Relic::ToxicEgg),
            CardType::Power => self.relics.contains(&Relic::FrozenEgg),
            CardType::Status => false,
        }
    }

    /// Target egg `onEquip` upgrades matching cards already present on the open
    /// combat reward screen (including closed-but-reopenable choices and Prayer
    /// Wheel/Orrery queued card rewards).
    fn upgrade_pending_combat_reward_cards_for_eggs(&mut self) -> SimResult<()> {
        let Some(reward) = self.reward.as_ref() else {
            return Ok(());
        };
        let mut choices = reward.choices.clone();
        let mut queued_card_rewards = reward.queued_card_rewards.clone();
        for choice in &mut choices {
            *choice = self.card_after_card_add_relics(*choice)?;
        }
        for queued in &mut queued_card_rewards {
            for choice in queued {
                *choice = self.card_after_card_add_relics(*choice)?;
            }
        }
        if let Some(reward) = self.reward.as_mut() {
            reward.choices = choices;
            reward.queued_card_rewards = queued_card_rewards;
        }
        Ok(())
    }

    fn apply_card_added_relics(&mut self, content_id: ContentId) -> SimResult<()> {
        if self.relics.contains(&Relic::CeramicFish) {
            self.gain_gold(CERAMIC_FISH_GOLD)?;
        }
        if self.relics.contains(&Relic::DarkstonePeriapt) && is_curse_content_id(content_id) {
            // AbstractCreature.increaseMaxHp heals the same amount through
            // heal(amount, true). MagicFlower.onPlayerHeal applies only while
            // the current room is COMBAT (6 * 1.5 → 9).
            self.max_hp = checked_run_add(self.max_hp, DARKSTONE_PERIAPT_MAX_HP)?;
            let heal = if self.has_mark_of_bloom() {
                0
            } else if self.phase == RunPhase::Combat {
                combat_healing_amount_with_relics(DARKSTONE_PERIAPT_MAX_HP, &self.relics)
            } else {
                DARKSTONE_PERIAPT_MAX_HP
            };
            self.hp = checked_run_add(self.hp, heal)?.min(self.max_hp);
        }
        Ok(())
    }

    /// Commit combat-queued obtains to the run deck while applying their
    /// player effects directly to the combat owner supplied by the caller.
    pub(crate) fn flush_pending_combat_obtains_into(
        &mut self,
        authority: &mut PlayerAuthorityState,
    ) -> SimResult<()> {
        let pending = std::mem::take(&mut self.pending_combat_obtain_cards);
        for content_id in pending {
            if authority.relics.contains(&Relic::Omamori)
                && is_curse_content_id(content_id)
                && self.omamori_charges_used < OMAMORI_CHARGES
            {
                self.omamori_charges_used = self
                    .omamori_charges_used
                    .checked_add(1)
                    .ok_or(SimError::InvalidState("Omamori charge usage overflows u32"))?;
                continue;
            }
            let id = CardId::new(self.next_card_instance_id()?);
            let mut card = pending_obtain_card_instance(id, content_id);
            validate_run_card_content(&card)?;
            if self.deck.iter().any(|existing| existing.id == card.id) {
                return Err(SimError::InvalidState(
                    "duplicate run deck card instance ID",
                ));
            }
            card = self.card_after_card_add_relics(card)?;
            let added_content_id = card.content_id;
            self.deck.push(card);
            if authority.relics.contains(&Relic::CeramicFish) {
                self.gain_gold(CERAMIC_FISH_GOLD)?;
            }
            if authority.relics.contains(&Relic::DarkstonePeriapt)
                && is_curse_content_id(added_content_id)
            {
                authority.max_hp = checked_run_add(authority.max_hp, DARKSTONE_PERIAPT_MAX_HP)?;
                let heal = if authority.relics.contains(&Relic::MarkOfBloom) {
                    0
                } else {
                    combat_healing_amount_with_relics(DARKSTONE_PERIAPT_MAX_HP, &authority.relics)
                };
                authority.hp = checked_run_add(authority.hp, heal)?.min(authority.max_hp);
            }
        }
        Ok(())
    }

    fn apply_card_removed_effects(&mut self, content_id: ContentId) {
        if content_id == crate::content::cards::PARASITE_ID {
            self.max_hp = (self.max_hp - 3).max(1);
            self.hp = self.hp.min(self.max_hp);
        }
    }

    pub fn potion_capacity(&self) -> usize {
        // AbstractPlayer's constructor removes one base slot at A11+.
        MAX_POTIONS - usize::from(self.ascension >= 11)
            + self
                .relics
                .iter()
                .filter(|relic| **relic == Relic::PotionBelt)
                .count()
                * POTION_BELT_SLOTS
    }

    pub fn can_gain_potions(&self) -> bool {
        !self.relics.contains(&Relic::Sozu)
    }

    pub fn open_potion_slots(&self) -> usize {
        self.potion_capacity().saturating_sub(self.potions.len())
    }

    pub fn potion_index_for_slot(&self, slot: usize) -> Option<usize> {
        if slot >= self.potion_capacity() || self.empty_potion_slots.contains(&slot) {
            return None;
        }

        let earlier_empty_slots = self
            .empty_potion_slots
            .iter()
            .filter(|empty_slot| **empty_slot < slot)
            .count();
        let potion_index = slot.checked_sub(earlier_empty_slots)?;
        (potion_index < self.potions.len()).then_some(potion_index)
    }

    pub fn potion_at_slot(&self, slot: usize) -> Option<Potion> {
        self.potion_index_for_slot(slot)
            .and_then(|index| self.potions.get(index).copied())
    }

    pub fn occupied_potion_slots(&self) -> Vec<(usize, Potion)> {
        (0..self.potion_capacity())
            .filter_map(|slot| self.potion_at_slot(slot).map(|potion| (slot, potion)))
            .collect()
    }

    pub fn gain_potion(&mut self, potion: Potion) -> SimResult<()> {
        if !self.can_gain_potions() {
            return Err(SimError::IllegalAction("potions cannot be obtained"));
        }
        if self.potions.len() >= self.potion_capacity() {
            return Err(SimError::IllegalAction("potion belt is full"));
        }

        if let Some((empty_index, slot)) = self
            .empty_potion_slots
            .iter()
            .copied()
            .enumerate()
            .min_by_key(|(_, slot)| *slot)
        {
            self.empty_potion_slots.remove(empty_index);
            let earlier_empty_slots = self
                .empty_potion_slots
                .iter()
                .filter(|empty_slot| **empty_slot < slot)
                .count();
            let potion_index = slot.saturating_sub(earlier_empty_slots);
            self.potions
                .insert(potion_index.min(self.potions.len()), potion);
        } else {
            self.potions.push(potion);
        }

        Ok(())
    }

    pub fn take_potion_slot(&mut self, slot: usize) -> SimResult<Potion> {
        let Some(potion_index) = self.potion_index_for_slot(slot) else {
            return Err(SimError::IllegalAction("potion slot is not available"));
        };

        let potion = self.potions.remove(potion_index);
        if slot < self.potion_capacity() && !self.empty_potion_slots.contains(&slot) {
            self.empty_potion_slots.push(slot);
            self.empty_potion_slots.sort_unstable();
        }

        Ok(potion)
    }

    pub fn can_gain_gold(&self) -> bool {
        !self.relics.contains(&Relic::Ectoplasm)
    }

    #[must_use]
    pub fn has_mark_of_bloom(&self) -> bool {
        self.relics.contains(&Relic::MarkOfBloom)
    }

    pub fn heal_player(&mut self, amount: i32) -> SimResult<()> {
        if amount > 0 && !self.has_mark_of_bloom() {
            let missing_hp = self
                .max_hp
                .checked_sub(self.hp)
                .ok_or(SimError::InvalidState("run HP difference overflows i32"))?;
            if missing_hp > 0 {
                self.hp = checked_run_add(self.hp, amount.min(missing_hp))?;
            }
        }
        Ok(())
    }

    pub fn gain_max_hp(&mut self, amount: i32) -> SimResult<()> {
        if amount < 0 {
            return Err(SimError::IllegalAction("max HP gain cannot be negative"));
        }
        // AbstractCreature.increaseMaxHp(amount, true) heals the same amount,
        // but Mark of the Bloom blocks all healing (Singing Bowl on 13efa069:
        // max 9000→9002, current_hp stays 8361). Compute both checked updates
        // before committing so overflow leaves the run unchanged.
        let player_max_hp = checked_run_add(self.max_hp, amount)?;
        let player_hp = if self.has_mark_of_bloom() {
            self.hp
        } else {
            checked_run_add(self.hp, amount)?
        };
        self.max_hp = player_max_hp;
        self.hp = player_hp;
        Ok(())
    }

    #[cfg(test)]
    pub fn increase_max_hp_without_healing(&mut self, amount: i32) -> SimResult<()> {
        if amount < 0 {
            return Err(SimError::IllegalAction("max HP gain cannot be negative"));
        }
        self.max_hp = checked_run_add(self.max_hp, amount)?;
        Ok(())
    }

    pub(crate) fn advance_floor(&mut self) -> SimResult<()> {
        self.current_floor = checked_run_add(self.current_floor, 1)?;
        Ok(())
    }

    pub fn gain_gold(&mut self, amount: i32) -> SimResult<()> {
        self.transactional_mutation(|next| next.gain_gold_inner(amount))
    }

    fn gain_gold_inner(&mut self, amount: i32) -> SimResult<()> {
        if amount <= 0 || !self.can_gain_gold() {
            return Ok(());
        }
        self.gold = checked_run_add(self.gold, amount)?;
        if self.relics.contains(&Relic::BloodyIdol) {
            self.heal_player(BLOODY_IDOL_HEAL)?;
        }
        Ok(())
    }

    pub fn apply_floor_entry_relics(&mut self) -> SimResult<()> {
        self.transactional_mutation(|next| {
            if next.relics.contains(&Relic::MawBank) && !next.maw_bank_broken {
                next.gain_gold(MAW_BANK_GOLD)?;
            }
            if next.current_room_kind() == Some(RoomKind::Event)
                && next.relics.contains(&Relic::SsserpentHead)
            {
                next.gain_gold(SSSERPENT_HEAD_GOLD)?;
            }
            Ok(())
        })
    }

    pub fn apply_rest_site_entry_relics(&mut self) -> SimResult<()> {
        self.transactional_mutation(|next| {
            if next.relics.contains(&Relic::AncientTeaSet) {
                next.ancient_tea_set_armed = true;
            }
            if next.relics.contains(&Relic::EternalFeather) {
                let deck_len = i32::try_from(next.deck.len())
                    .map_err(|_| SimError::InvalidState("run deck size exceeds i32"))?;
                let heal = (deck_len / 5)
                    .checked_mul(ETERNAL_FEATHER_HEAL_PER_FIVE_CARDS)
                    .ok_or(SimError::InvalidState(
                        "run integer multiplication overflows i32",
                    ))?;
                next.heal_player(heal)?;
            }
            Ok(())
        })
    }

    pub fn break_maw_bank_on_shop_spend(&mut self) {
        if self.relics.contains(&Relic::MawBank) {
            self.maw_bank_broken = true;
        }
    }

    pub fn lose_relic_key(&mut self, key: Relic) -> SimResult<bool> {
        let Some(index) = self.relics.iter().position(|relic| *relic == key) else {
            return Ok(false);
        };
        self.relics.remove(index);
        // AbstractRelic.onUnequip reverses pickup energy (N'loth, Moai Head).
        if let Some(energy) = relic_pickup_energy(key) {
            self.energy_per_turn = checked_run_sub(self.energy_per_turn, energy)?;
        }
        Ok(true)
    }

    pub fn gain_relic_key(&mut self, key: Relic) -> SimResult<()> {
        self.transactional_mutation(|next| {
            next.ensure_ironclad_relic_pools();
            if let Some(pools) = next.relic_pools.as_mut() {
                pools.remove_relic(key);
            }
            next.gain_relic(key)?;
            Ok(())
        })
    }

    pub fn gain_relic(&mut self, relic: Relic) -> SimResult<()> {
        self.transactional_mutation(|next| next.gain_relic_inner(relic))
    }

    fn gain_relic_inner(&mut self, relic: Relic) -> SimResult<()> {
        if let Some(pools) = self.relic_pools.as_mut() {
            pools.remove_relic(relic);
        }
        let replaced_starter = self.replace_starter_relic_slot(relic);
        if !replaced_starter {
            self.relics.push(relic);
        }
        match relic {
            Relic::Strawberry => {
                self.max_hp = checked_run_add(self.max_hp, STRAWBERRY_MAX_HP)?;
                self.heal_player(STRAWBERRY_MAX_HP)?;
            }
            Relic::Pear => {
                self.max_hp = checked_run_add(self.max_hp, PEAR_MAX_HP)?;
                self.heal_player(PEAR_MAX_HP)?;
            }
            Relic::Mango => {
                self.max_hp = checked_run_add(self.max_hp, MANGO_MAX_HP)?;
                self.heal_player(MANGO_MAX_HP)?;
            }
            Relic::OldCoin => {
                self.gain_gold(OLD_COIN_GOLD)?;
            }
            Relic::LeesWaffle => {
                self.max_hp = checked_run_add(self.max_hp, LEES_WAFFLE_MAX_HP)?;
                self.heal_player(self.max_hp)?;
            }
            Relic::CoffeeDripper => {
                self.energy_per_turn =
                    checked_run_add(self.energy_per_turn, COFFEE_DRIPPER_ENERGY)?;
            }
            Relic::MarkOfPain => {
                self.energy_per_turn = checked_run_add(self.energy_per_turn, MARK_OF_PAIN_ENERGY)?;
            }
            Relic::FusionHammer => {
                self.energy_per_turn = checked_run_add(self.energy_per_turn, FUSION_HAMMER_ENERGY)?;
            }
            Relic::Sozu => {
                self.energy_per_turn = checked_run_add(self.energy_per_turn, SOZU_ENERGY)?;
            }
            Relic::BustedCrown => {
                self.energy_per_turn = checked_run_add(self.energy_per_turn, BUSTED_CROWN_ENERGY)?;
            }
            Relic::SneckoEye => {}
            Relic::WingBoots => {
                self.wing_boots_charges = u32::from(WING_BOOTS_CHARGES);
            }
            Relic::CallingBell => {
                super::grid::open_calling_bell_grid(self)?;
            }
            Relic::PandorasBox => {
                super::grid::open_pandoras_box_grid(self)?;
            }
            Relic::Astrolabe => {
                super::grid::open_astrolabe_grid(self)?;
            }
            Relic::VelvetChoker => {
                self.energy_per_turn = checked_run_add(self.energy_per_turn, VELVET_CHOKER_ENERGY)?;
            }
            Relic::PhilosophersStone => {
                self.energy_per_turn =
                    checked_run_add(self.energy_per_turn, PHILOSOPHERS_STONE_ENERGY)?;
            }
            Relic::CursedKey => {
                self.energy_per_turn = checked_run_add(self.energy_per_turn, 1)?;
            }
            Relic::Ectoplasm => {
                self.energy_per_turn = checked_run_add(self.energy_per_turn, ECTOPLASM_ENERGY)?;
            }
            Relic::RunicDome => {
                self.energy_per_turn = checked_run_add(self.energy_per_turn, RUNIC_DOME_ENERGY)?;
            }
            Relic::Whetstone => {
                self.upgrade_random_deck_cards(CardType::Attack, 2)?;
            }
            Relic::WarPaint => {
                self.upgrade_random_deck_cards(CardType::Skill, 2)?;
            }
            Relic::EmptyCage => {
                super::grid::open_empty_cage_grid(self);
            }
            Relic::BottledFlame => {
                super::grid::open_bottle_grid(self, CardType::Attack);
            }
            Relic::BottledLightning => {
                super::grid::open_bottle_grid(self, CardType::Skill);
            }
            Relic::BottledTornado => {
                super::grid::open_bottle_grid(self, CardType::Power);
            }
            Relic::DollysMirror => {
                super::grid::open_dollys_mirror_grid(self);
            }
            Relic::Cauldron => {
                super::reward::enter_cauldron_potion_reward_screen(self)?;
            }
            Relic::TinyHouse => {
                self.max_hp = checked_run_add(self.max_hp, TINY_HOUSE_MAX_HP)?;
                // AbstractCreature.increaseMaxHp(5, true) raises current HP by
                // the same amount as max HP; Tiny House does not add another
                // independent heal on pickup.
                self.heal_player(TINY_HOUSE_MAX_HP)?;
                self.upgrade_random_deck_cards_matching(1, |_| true)?;
                // TinyHouse adds a gold RewardItem. Golden Idol's 25% combat gold
                // bonus applies (884c8929: 50 → 63). Idol is already on self.relics
                // (Tiny House is pushed before this onEquip body).
                let house_gold =
                    super::reward::combat_gold_offer_with_relics(self, TINY_HOUSE_GOLD);
                let mut eager_card_reward = false;
                if let Some(reward) = self.reward.as_mut() {
                    reward.gold_offer = checked_run_add(reward.gold_offer, house_gold)?;
                    let mut misc_rng =
                        StsRng::with_counter(self.misc_rng_seed as i64, self.misc_rng_counter);
                    reward.potion_offer = Some(crate::run::reward::target_uniform_random_potion(
                        &mut misc_rng,
                    ));
                    self.misc_rng_counter = misc_rng.counter();
                    let remaining = reward
                        .remaining_card_reward_count()
                        .checked_add(1)
                        .ok_or(SimError::InvalidState("card reward count overflows u8"))?;
                    reward.set_card_reward_remaining(remaining);
                    // TinyHouse.onEquip constructs its RewardItem immediately. The
                    // card choices therefore consume card RNG even if the overlay is
                    // skipped before the reward is opened.
                    eager_card_reward = true;
                }
                if eager_card_reward {
                    super::reward::roll_pending_card_reward_choices(self)?;
                }
            }
            Relic::Orrery => {
                if let Some(reward) = self.reward.as_mut() {
                    let remaining = reward
                        .remaining_card_reward_count()
                        .checked_add(ORRERY_CARD_REWARDS)
                        .ok_or(SimError::InvalidState("card reward count overflows u8"))?;
                    reward.set_card_reward_remaining(remaining);
                }
            }
            Relic::MoltenEgg | Relic::ToxicEgg | Relic::FrozenEgg => {
                // Target egg onEquip walks CombatRewardScreen.rewards and upgrades
                // matching preview cards already generated for this combat reward.
                self.upgrade_pending_combat_reward_cards_for_eggs()?;
            }
            Relic::BloodVial
            | Relic::ToyOrnithopter
            | Relic::TheBoot
            | Relic::BirdFacedUrn
            | Relic::PrayerWheel
            | Relic::CrackedCore
            | Relic::FrozenCore
            | Relic::PureWater
            | Relic::HolyWater
            | Relic::RingOfTheSnake
            | Relic::RingOfTheSerpent
            | Relic::PotionBelt
            | Relic::Lantern
            | Relic::BagOfPreparation
            | Relic::BagOfMarbles
            | Relic::BronzeScales
            | Relic::ThreadAndNeedle
            | Relic::RedSkull
            | Relic::Nunchaku
            | Relic::ArtOfWar
            | Relic::Shuriken
            | Relic::Kunai
            | Relic::LetterOpener
            | Relic::HappyFlower
            | Relic::Orichalcum
            | Relic::HornCleat
            | Relic::CaptainsWheel
            | Relic::MercuryHourglass
            | Relic::StoneCalendar
            | Relic::MeatOnTheBone
            | Relic::QuestionCard
            | Relic::BlackBlood
            | Relic::MealTicket
            | Relic::RegalPillow
            | Relic::DreamCatcher
            | Relic::EternalFeather
            | Relic::Torii
            | Relic::TungstenRod
            | Relic::CeramicFish
            | Relic::MembershipCard
            | Relic::SmilingMask
            | Relic::MawBank
            | Relic::AncientTeaSet
            | Relic::Calipers
            | Relic::SingingBowl
            | Relic::Pantograph
            | Relic::Ginger
            | Relic::Turnip
            | Relic::MagicFlower
            | Relic::PaperPhrog
            | Relic::ChampionBelt
            | Relic::PreservedInsect
            | Relic::Omamori
            | Relic::SlingOfCourage
            | Relic::DarkstonePeriapt
            | Relic::DuVuDoll
            | Relic::Vajra
            | Relic::OddlySmoothStone
            | Relic::Anchor
            | Relic::InkBottle
            | Relic::OrnamentalFan
            | Relic::IceCream
            | Relic::ChemicalX
            | Relic::SlaversCollar
            | Relic::StrikeDummy
            | Relic::Brimstone
            | Relic::WhiteBeastStatue
            | Relic::Akabeko
            | Relic::CentennialPuzzle
            | Relic::PenNib
            | Relic::SelfFormingClay
            | Relic::ClockworkSouvenir
            | Relic::RunicCube
            | Relic::TheAbacus
            | Relic::GremlinHorn
            | Relic::Sundial
            | Relic::CharonsAshes
            | Relic::BlueCandle
            | Relic::MedicalKit
            | Relic::LizardTail
            | Relic::Pocketwatch
            | Relic::HandDrill
            | Relic::BurningBlood
            | Relic::Circlet
            | Relic::RedCirclet
            | Relic::CultistMask
            | Relic::FaceOfCleric
            | Relic::GremlinMask
            | Relic::NlothsMask
            | Relic::SsserpentHead
            | Relic::SacredBark
            | Relic::RunicPyramid
            | Relic::FrozenEye
            | Relic::PeacePipe
            | Relic::OrangePellets
            | Relic::Girya
            | Relic::UnceasingTop
            | Relic::Shovel
            | Relic::FossilizedHelix
            | Relic::BlackStar
            | Relic::Matryoshka
            | Relic::DeadBranch
            | Relic::MummifiedHand
            | Relic::TheCourier
            | Relic::IncenseBurner
            | Relic::TinyChest
            | Relic::StrangeSpoon
            | Relic::GamblingChip
            | Relic::Toolbox
            | Relic::JuzuBracelet
            | Relic::PrismaticShard
            | Relic::GoldenIdol
            | Relic::BloodyIdol
            | Relic::RedMask
            | Relic::Enchiridion
            | Relic::NilrysCodex
            | Relic::MutagenicStrength
            | Relic::WarpedTongs
            | Relic::MarkOfBloom
            | Relic::SpiritPoop
            | Relic::OddMushroom
            | Relic::NlothsGift
            | Relic::NeowsLament => {}
            Relic::Necronomicon => {
                // Target Necronomicon.onEquip queues Necronomicurse via
                // ShowCardAndObtainEffect; it is not always visible on the same
                // CommunicationMod poll as the relic claim.
                self.queue_pending_obtain_card(crate::content::cards::NECRONOMICURSE_ID);
            }
        }
        Ok(())
    }

    fn replace_starter_relic_slot(&mut self, relic: Relic) -> bool {
        let replaced = match relic {
            Relic::BlackBlood => Some(Relic::BurningBlood),
            Relic::FrozenCore => Some(Relic::CrackedCore),
            Relic::HolyWater => Some(Relic::PureWater),
            Relic::RingOfTheSerpent => Some(Relic::RingOfTheSnake),
            _ => None,
        };
        let Some(starter_relic) = replaced else {
            return false;
        };
        let mut replaced_relic = false;
        for owned in &mut self.relics {
            if *owned == starter_relic {
                *owned = relic;
                replaced_relic = true;
            }
        }
        replaced_relic
    }

    fn upgrade_random_deck_cards(&mut self, card_type: CardType, amount: usize) -> SimResult<()> {
        self.upgrade_random_deck_cards_matching(amount, |card| {
            card_type_and_rarity(card.content_id).is_some_and(|(candidate_type, _)| {
                candidate_type == card_type && card_instance_is_upgradeable(card)
            })
        })
    }

    fn upgrade_random_deck_cards_matching(
        &mut self,
        amount: usize,
        matches_card: impl Fn(&CardInstance) -> bool,
    ) -> SimResult<()> {
        let mut upgradeable: Vec<_> = self
            .deck
            .iter()
            .enumerate()
            .filter_map(|(index, card)| {
                (matches_card(card) && card_instance_is_upgradeable(card)).then_some(index)
            })
            .collect();

        if upgradeable.is_empty() {
            return Ok(());
        }

        let mut misc_rng = StsRng::with_counter(self.misc_rng_seed as i64, self.misc_rng_counter);
        let shuffle_seed = misc_rng.random_long();
        JavaRng::new(shuffle_seed).collections_shuffle(&mut upgradeable);

        let upgrades = upgradeable
            .into_iter()
            .take(amount)
            .map(|deck_index| {
                let upgraded = upgrade_card_instance(self.deck[deck_index])?.ok_or(
                    SimError::InvalidState("random upgrade selected a non-upgradeable card"),
                )?;
                Ok((deck_index, upgraded))
            })
            .collect::<SimResult<Vec<_>>>()?;
        self.misc_rng_counter = misc_rng.counter();
        for (deck_index, upgraded) in upgrades {
            self.deck[deck_index] = upgraded;
        }
        Ok(())
    }

    pub(crate) fn validate_final_boss_victory_action(&self, action: RunAction) -> SimResult<()> {
        if self.phase != RunPhase::Victory {
            return Err(SimError::IllegalAction(
                "final boss victory actions require victory phase",
            ));
        }
        if !matches!(self.current_act, 3 | 4) || self.current_room_kind() != Some(RoomKind::Boss) {
            return Err(SimError::InvalidState(
                "victory phase requires a final boss room",
            ));
        }
        match action {
            RunAction::Proceed => Ok(()),
            _ => Err(SimError::IllegalAction(
                "only proceed is legal after final boss victory",
            )),
        }
    }

    pub fn validate_reward_action(&self, action: RunAction) -> SimResult<()> {
        if self.phase != RunPhase::Reward {
            return Err(SimError::IllegalAction(
                "reward actions require reward phase",
            ));
        }

        let reward = self
            .reward
            .as_ref()
            .ok_or(SimError::InvalidState("reward screen is missing"))?;

        match action {
            RunAction::SkipReward => Ok(()),
            RunAction::CloseCardReward => {
                if reward.card_reward_is_active() {
                    Ok(())
                } else {
                    Err(SimError::IllegalAction("card reward is not open"))
                }
            }
            RunAction::TakeGoldReward => {
                if reward.gold_offer > 0 {
                    Ok(())
                } else {
                    Err(SimError::IllegalAction("no gold reward offered"))
                }
            }
            RunAction::TakeStolenGoldReward => {
                if reward.stolen_gold_offer > 0 {
                    Ok(())
                } else {
                    Err(SimError::IllegalAction("no stolen gold reward offered"))
                }
            }
            RunAction::TakePotionReward { index } => {
                let offered = reward
                    .potion_offers
                    .get(index)
                    .copied()
                    .or_else(|| (index == 0).then_some(reward.potion_offer).flatten());
                if offered.is_none() {
                    return Err(SimError::IllegalAction("no potion reward offered"));
                }
                // RewardItem.claimReward flashes Sozu and returns true. The
                // reward can be consumed even though no potion is obtained.
                Ok(())
            }
            RunAction::TakeRelicReward => {
                if reward.relic_offer.is_none() {
                    return Err(SimError::IllegalAction("no relic reward offered"));
                }
                if let Some(relic) = reward.relic_offer {
                    if self.relics.contains(&relic) {
                        return Err(SimError::IllegalAction("relic already owned"));
                    }
                }
                Ok(())
            }
            RunAction::TakeRelicRewardAt { index } => {
                let relic_count = usize::from(reward.relic_offer.is_some())
                    + usize::from(reward.pending_relic_offer.is_some())
                    + reward.queued_relic_offers.len();
                if index >= relic_count {
                    return Err(SimError::IllegalAction("relic reward index is not offered"));
                }
                let relic = if index == 0 {
                    reward.relic_offer
                } else if reward.pending_relic_offer.is_some() && index == 1 {
                    reward.pending_relic_offer
                } else {
                    let queued_index = index
                        - usize::from(reward.relic_offer.is_some())
                        - usize::from(reward.pending_relic_offer.is_some());
                    reward.queued_relic_offers.get(queued_index).copied()
                };
                if relic.is_some_and(|relic| self.relics.contains(&relic)) {
                    return Err(SimError::IllegalAction("relic already owned"));
                }
                Ok(())
            }
            RunAction::TakeSapphireKey => {
                let offered = self
                    .treasure_room
                    .as_ref()
                    .and_then(|treasure| treasure.sapphire_key_relic_offer);
                if offered.is_some() && !self.has_sapphire_key {
                    Ok(())
                } else {
                    Err(SimError::IllegalAction("no sapphire key reward offered"))
                }
            }
            RunAction::TakeEmeraldKey => {
                if self.emerald_key_reward_available && !self.has_emerald_key {
                    Ok(())
                } else {
                    Err(SimError::IllegalAction("no emerald key reward offered"))
                }
            }
            RunAction::ChooseBossRelicReward { index } => {
                if index < reward.boss_relic_choices.len() {
                    Ok(())
                } else {
                    Err(SimError::IllegalAction("boss relic choice is not offered"))
                }
            }
            RunAction::Proceed => {
                let final_boss_victory =
                    self.current_act == 3 && self.current_room_kind() == Some(RoomKind::Boss);
                // Ordinary combat/elite PROCEED opens a dismissable map over
                // the existing reward screen, including its unclaimed items.
                // Act 1/2 boss rewards instead enter the boss chest room.
                let map_or_boss_combat_reward = reward.continuation == RewardContinuation::None
                    && matches!(
                        self.current_room_kind(),
                        Some(RoomKind::Combat)
                            | Some(RoomKind::Elite)
                            | Some(RoomKind::Boss)
                            // Event-room fights (e.g. Masked Bandits) also leave the
                            // empty combat-reward screen via CommunicationMod PROCEED.
                            | Some(RoomKind::Event),
                    );
                // Colosseum's event-owned reward returns to the map while a
                // non-card item (typically its potion) may remain unclaimed.
                // Treasure reward Proceed uses that same overlay transition;
                // unclaimed chest offers remain available after Return.
                let event_map_reward = reward.continuation == RewardContinuation::Map
                    && matches!(
                        self.current_room_kind(),
                        Some(RoomKind::Event | RoomKind::Treasure)
                    )
                    && !reward.card_reward_is_active();
                // Dig/Dream Catcher CombatRewardScreen frames expose PROCEED
                // after the rest action has already completed. The overlay
                // leaves the room rather than returning to a second rest menu.
                let completed_rest_reward = reward.continuation == RewardContinuation::Rest
                    && self.rest_room_complete
                    && !reward.card_reward_is_active();
                // Shop-owned CombatRewardScreen frames (Cauldron / Orrery) also
                // expose PROCEED with the reward list retained under the map.
                let shop_overlay_reward = reward.continuation == RewardContinuation::Shop
                    && !reward.card_reward_is_active();
                // Tiny House's leftover CombatRewardScreen sits on an opened
                // boss chest. CommunicationMod PROCEED abandons leftover items
                // and advances to the next-act map (FIDL01495 / FIDL01669).
                let leftover_boss_treasure_reward = reward.continuation
                    == RewardContinuation::Treasure
                    && self.current_room_kind() == Some(RoomKind::Boss)
                    && self.boss_chest_opened
                    && !reward.card_reward_is_active();
                // Event-owned CombatRewardScreen frames expose PROCEED even when
                // non-card items remain (for example Woman in Blue potions). The
                // active CARD_REWARD sub-screen is choose/skip-only.
                if final_boss_victory
                    || reward.continuation == RewardContinuation::Neow
                    || (reward.continuation == RewardContinuation::Event
                        && !reward.card_reward_is_active())
                    || event_map_reward
                    || completed_rest_reward
                    || shop_overlay_reward
                    || leftover_boss_treasure_reward
                    || map_or_boss_combat_reward
                    || (reward.continuation != RewardContinuation::None
                        && super::reward::reward_is_empty(reward))
                {
                    Ok(())
                } else {
                    Err(SimError::IllegalAction("cannot proceed from reward"))
                }
            }
            RunAction::OpenCardReward => {
                if reward.remaining_card_reward_count() == 0 {
                    return Err(SimError::IllegalAction("no card reward offered"));
                }
                if reward.card_reward_is_active() {
                    return Err(SimError::IllegalAction("card reward already open"));
                }
                Ok(())
            }
            RunAction::OpenQueuedCardReward { index } => {
                if reward.remaining_card_reward_count() == 0 {
                    return Err(SimError::IllegalAction("no card reward offered"));
                }
                if reward.card_reward_is_active() {
                    return Err(SimError::IllegalAction("card reward already open"));
                }
                if index >= reward.queued_card_rewards.len() {
                    return Err(SimError::IllegalAction(
                        "queued card reward index is not offered",
                    ));
                }
                Ok(())
            }
            RunAction::OpenChest => Err(SimError::IllegalAction("not a reward action")),
            RunAction::SkipPotionReward => {
                if reward.potion_offer.is_none() && reward.potion_offers.is_empty() {
                    return Err(SimError::IllegalAction("no potion reward offered"));
                }
                Ok(())
            }
            RunAction::TakeCardReward { card_id } => {
                if !reward.card_reward_is_active() {
                    return Err(SimError::IllegalAction("card reward is not open"));
                }
                if reward.choices.iter().any(|choice| choice.id == card_id) {
                    Ok(())
                } else {
                    Err(SimError::UnknownCard(card_id))
                }
            }
            RunAction::TakeSingingBowlReward => {
                if !self.relics.contains(&Relic::SingingBowl) {
                    return Err(SimError::IllegalAction("singing bowl is not owned"));
                }
                if !reward.card_reward_is_active() || reward.choices.is_empty() {
                    return Err(SimError::IllegalAction("no open card reward to bowl"));
                }
                Ok(())
            }
            RunAction::BuyShopCard { .. }
            | RunAction::BuyShopRelic { .. }
            | RunAction::BuyShopPotion { .. }
            | RunAction::EnterShop
            | RunAction::LeaveShop
            | RunAction::OpenShopRemove => Err(SimError::IllegalAction("not a reward action")),
            RunAction::UsePotion { .. } | RunAction::DiscardPotion { .. } => {
                Err(SimError::IllegalAction("not a reward action"))
            }
            RunAction::ChooseCombatCardReward { .. } | RunAction::SkipCombatCardReward => {
                Err(SimError::IllegalAction("not a reward action"))
            }
            RunAction::ChooseHandSelect { .. }
            | RunAction::ConfirmHandSelect
            | RunAction::ConfirmHandSelectWithoutRetrieval => {
                Err(SimError::IllegalAction("not a reward action"))
            }
            RunAction::ChooseDrawSelect { .. } | RunAction::ConfirmDrawSelect => {
                Err(SimError::IllegalAction("not a reward action"))
            }
            RunAction::ChooseDiscardSelect { .. } | RunAction::ConfirmDiscardSelect => {
                Err(SimError::IllegalAction("not a reward action"))
            }
            RunAction::ChooseExhaustSelect { .. } | RunAction::ConfirmExhaustSelect => {
                Err(SimError::IllegalAction("not a reward action"))
            }
        }
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn count_content_in_deck(&self, content_id: ContentId) -> usize {
        self.deck
            .iter()
            .filter(|card| card.content_id == content_id)
            .count()
    }
}

#[cfg(test)]
mod ascension_hp_tests {
    use super::*;

    #[test]
    fn a6_and_a14_starting_hp_and_max_hp_match_dungeon_transition_setup() {
        let a5 = RunState::try_seeded_ironclad(1, 5).expect("A5 run");
        assert_eq!((a5.hp, a5.max_hp), (80, 80));

        let a6 = RunState::try_seeded_ironclad(1, 6).expect("A6 run");
        assert_eq!((a6.hp, a6.max_hp), (72, 80));

        let a13 = RunState::try_seeded_ironclad(1, 13).expect("A13 run");
        assert_eq!((a13.hp, a13.max_hp), (72, 80));

        let a14 = RunState::try_seeded_ironclad(1, 14).expect("A14 run");
        assert_eq!((a14.hp, a14.max_hp), (68, 75));

        let a20 = RunState::try_seeded_ironclad(1, 20).expect("A20 run");
        assert_eq!((a20.hp, a20.max_hp), (68, 75));
    }
}
