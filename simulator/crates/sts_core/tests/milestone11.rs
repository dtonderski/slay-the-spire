mod support;

use sts_core::adapter_internals::{
    apply_combat_action,
    content::cards::{ASCENDERS_BANE_ID, BASH_ID, DEFEND_R_ID, STRIKE_R_ID},
    content::deck::ironclad_starter_deck_for_ascension,
    content::monsters::{
        boss_monsters_for_ascension, monster_state_for_ascension, AWAKENED_ONE_A0,
        BRONZE_AUTOMATON_A0, CHAMP_A0, CORRUPT_HEART_A0, CULTIST_A0, DECA_A0, DONU_A0, GUARDIAN_A0,
        HEXAGHOST_A0, SLIME_BOSS_A0, SPIRE_SHIELD_A0, SPIRE_SPEAR_A0, THE_COLLECTOR_A0,
        TIME_EATER_A0,
    },
    end_player_turn, CombatAction, CombatState, MonsterId, RoomKind, RunState,
};
use support::generate_placeholder_map;

#[test]
fn cultist_attack_damage_does_not_receive_legacy_flat_ascension_bonus() {
    for ascension in [0, 2, 17, 20] {
        let mut combat = CombatState::cultist_fixture();
        combat.ascension = ascension;
        combat.monsters[0].moves_executed = 1;
        combat.monsters[0].intent =
            sts_core::adapter_internals::MonsterIntent::Attack { damage: 6 };
        combat.player.hp = 80;
        combat.piles.draw_pile.clear();

        let next = end_player_turn(&combat).expect("supported monster intent");
        assert_eq!(next.player.hp, 80 - 6, "ascension {ascension}");
    }
}

#[test]
fn boss_max_hp_uses_exact_vanilla_ascension_values() {
    let cases = [
        (&HEXAGHOST_A0, 8, 250),
        (&HEXAGHOST_A0, 9, 264),
        (&SLIME_BOSS_A0, 8, 140),
        (&SLIME_BOSS_A0, 9, 150),
        (&GUARDIAN_A0, 8, 240),
        (&GUARDIAN_A0, 9, 250),
        (&BRONZE_AUTOMATON_A0, 8, 300),
        (&BRONZE_AUTOMATON_A0, 9, 320),
        (&CHAMP_A0, 8, 420),
        (&CHAMP_A0, 9, 440),
        (&THE_COLLECTOR_A0, 8, 282),
        (&THE_COLLECTOR_A0, 9, 300),
        (&AWAKENED_ONE_A0, 8, 300),
        (&AWAKENED_ONE_A0, 9, 320),
        (&TIME_EATER_A0, 8, 456),
        (&TIME_EATER_A0, 9, 480),
        (&DONU_A0, 8, 250),
        (&DONU_A0, 9, 265),
        (&DECA_A0, 8, 250),
        (&DECA_A0, 9, 265),
        (&CORRUPT_HEART_A0, 8, 750),
        (&CORRUPT_HEART_A0, 9, 800),
        (&SPIRE_SHIELD_A0, 7, 110),
        (&SPIRE_SHIELD_A0, 8, 125),
        (&SPIRE_SPEAR_A0, 7, 160),
        (&SPIRE_SPEAR_A0, 8, 180),
    ];
    for (def, ascension, expected_hp) in cases {
        let monster = monster_state_for_ascension(def, MonsterId::new(1), ascension);
        assert_eq!(monster.max_hp, expected_hp, "{} A{ascension}", def.name);
        assert_eq!(monster.hp, expected_hp, "{} A{ascension}", def.name);
    }
    // Non-boss Cultist base HP is no longer inflated by legacy +15% fallback.
    let cultist = monster_state_for_ascension(&CULTIST_A0, MonsterId::new(1), 7);
    assert_eq!(cultist.max_hp, CULTIST_A0.hp);
}

#[test]
fn a10_starter_deck_includes_ascenders_bane() {
    let a9_ids: Vec<_> = ironclad_starter_deck_for_ascension(9)
        .into_iter()
        .map(|card| card.content_id)
        .collect();
    assert_eq!(
        a9_ids,
        vec![
            STRIKE_R_ID,
            STRIKE_R_ID,
            STRIKE_R_ID,
            STRIKE_R_ID,
            STRIKE_R_ID,
            DEFEND_R_ID,
            DEFEND_R_ID,
            DEFEND_R_ID,
            DEFEND_R_ID,
            BASH_ID,
        ]
    );

    let run = RunState::combat_fixture_with_ascension(10);
    let a10_ids: Vec<_> = run.deck.iter().map(|card| card.content_id).collect();
    assert_eq!(
        a10_ids,
        vec![
            ASCENDERS_BANE_ID,
            STRIKE_R_ID,
            STRIKE_R_ID,
            STRIKE_R_ID,
            STRIKE_R_ID,
            STRIKE_R_ID,
            DEFEND_R_ID,
            DEFEND_R_ID,
            DEFEND_R_ID,
            DEFEND_R_ID,
            BASH_ID,
        ]
    );
}

#[test]
fn a20_boss_encounter_spawns_two_monsters() {
    let monsters = boss_monsters_for_ascension(&SLIME_BOSS_A0, 20);

    assert_eq!(monsters.len(), 2);
}

#[test]
fn a1_generated_maps_can_contain_elite_nodes() {
    let has_elite = (0..32).any(|seed| {
        generate_placeholder_map(seed, 1)
            .0
            .nodes
            .iter()
            .any(|node| node.room_kind == RoomKind::Elite)
    });

    assert!(has_elite);
}

#[test]
fn ascension_round_trips_through_run_state_json() {
    let run = RunState::combat_fixture_with_ascension(12);

    let json = serde_json::to_string(&run).expect("run serializes");
    let restored: RunState = serde_json::from_str(&json).expect("run deserializes");

    assert_eq!(restored.ascension, 12);
    assert_eq!(
        restored.deck.len(),
        ironclad_starter_deck_for_ascension(12).len()
    );
}

#[test]
fn a0_strike_damage_unchanged_in_combat() {
    let run = RunState::combat_fixture_with_ascension(0);
    let combat = run.combat.expect("combat");
    let strike_id = combat
        .piles
        .hand
        .iter()
        .find(|card| card.content_id == STRIKE_R_ID)
        .expect("strike")
        .id;
    let monster_id = combat.monsters[0].id;
    let hp_before = combat.monsters[0].hp;

    let next = apply_combat_action(
        &combat,
        CombatAction::PlayCard {
            card_id: strike_id,
            target: Some(monster_id),
        },
    )
    .expect("strike");

    assert_eq!(next.monsters[0].hp, hp_before - 6);
}
