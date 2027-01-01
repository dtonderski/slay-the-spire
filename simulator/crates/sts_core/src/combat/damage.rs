use crate::{
    combat::{MonsterState, PlayerState},
    content::monsters::{
        guardian_on_hp_damage_for_ascension, large_acid_slime_on_hp_damage,
        mark_awakened_one_half_dead, DARKLING_ID, GREMLIN_WARRIOR_ID, SHELLED_PARASITE_ID,
        TRANSIENT_ID,
    },
    ids::{CardId, MonsterId},
    power::PlayerPowers,
    relic::Relic,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DamageInfo {
    pub source: DamageSource,
    pub target: MonsterId,
    pub amount: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DamageSource {
    Card(CardId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttackDamageResult {
    pub hp_damage: i32,
    pub broke_block: bool,
    pub curl_up_block: Option<i32>,
    pub malleable_block: Option<i32>,
    pub shell_broke: bool,
}

pub fn deal_unmodified_damage_to_monster(monster: &mut MonsterState, amount: i32) -> i32 {
    deal_unmodified_damage_to_monster_for_ascension(monster, amount, 0)
}

pub(crate) fn deal_unmodified_damage_to_monster_for_ascension(
    monster: &mut MonsterState,
    amount: i32,
    ascension: u8,
) -> i32 {
    deal_unmodified_damage_to_monster_inner(monster, amount, true, ascension)
}

/// HP_LOSS-style damage (e.g. Charon's Ashes): ignores Block, does not trigger Malleable.
pub fn deal_hp_loss_damage_to_monster(monster: &mut MonsterState, amount: i32) -> i32 {
    deal_hp_loss_damage_to_monster_for_ascension(monster, amount, 0)
}

pub(crate) fn deal_hp_loss_damage_to_monster_for_ascension(
    monster: &mut MonsterState,
    amount: i32,
    ascension: u8,
) -> i32 {
    let amount = cap_monster_damage_with_intangible(monster, amount);
    let amount = if monster.powers.invincible_max > 0 {
        amount.min(monster.powers.invincible.max(0))
    } else {
        amount
    };
    let hp_damage = monster.hp.max(0).min(amount);
    monster.hp -= hp_damage;
    if monster.powers.invincible_max > 0 {
        monster.powers.invincible = monster.powers.invincible.saturating_sub(hp_damage);
    }
    if monster.hp <= 0 {
        monster.hp = 0;
        monster.alive = false;
        monster.block = 0;
        if mark_awakened_one_half_dead(monster) {
        } else if monster.content_id == DARKLING_ID {
            mark_darkling_half_dead(monster);
        }
    }
    guardian_on_hp_damage_for_ascension(monster, hp_damage, ascension);
    large_acid_slime_on_hp_damage(monster, hp_damage);
    transient_shifting_on_hp_damage(monster, hp_damage);
    hp_damage
}

/// Darkling Life Link (RegrowPower): when every Darkling is half-dead, they all
/// die for real and the encounter can end.
///
/// Source: `Darkling.damage` — after a Darkling first reaches 0 HP it sets
/// `halfDead` and then:
/// ```text
/// allDead = true
/// for each monster with id "Darkling":
///     if !halfDead: allDead = false
/// if allDead:
///     room.cannotLose = false
///     this.halfDead = false
///     for each monster: monster.die()
/// ```
/// `die()` only permanently kills while `!cannotLose`, so half-dead Darklings
/// otherwise stay in limbo for the COUNT → REINCARNATE sequence.
///
/// Sim mapping: half-dead is `!alive && escaped`. Permanent death clears
/// `escaped` so remaining Darklings do not take regrow turns.
///
/// Returns true when Life Link permanently killed the pack.
#[must_use]
pub fn resolve_darkling_life_link(monsters: &mut [MonsterState]) -> bool {
    let mut saw_darkling = false;
    let mut all_half_dead = true;
    for monster in monsters.iter() {
        if monster.content_id != DARKLING_ID {
            continue;
        }
        saw_darkling = true;
        if monster.alive || !monster.escaped {
            all_half_dead = false;
            break;
        }
    }
    if !saw_darkling || !all_half_dead {
        return false;
    }
    for monster in monsters.iter_mut() {
        if monster.content_id != DARKLING_ID {
            continue;
        }
        monster.alive = false;
        monster.escaped = false;
        monster.hp = 0;
        monster.block = 0;
    }
    true
}

/// Applies direct damage without resolving Guardian's Mode Shift immediately.
///
/// Multi-hit thorns are queued once per hit in the target game. Guardian's
/// defensive block is queued after that complete attack, so a hit that reaches
/// zero Mode Shift must not make the later thorns hits strike the new block.
pub(crate) fn deal_unmodified_damage_to_monster_deferred_guardian(
    monster: &mut MonsterState,
    amount: i32,
) -> i32 {
    deal_unmodified_damage_to_monster_inner(monster, amount, false, 0)
}

fn deal_unmodified_damage_to_monster_inner(
    monster: &mut MonsterState,
    amount: i32,
    resolve_guardian_mode_shift: bool,
    ascension: u8,
) -> i32 {
    let amount = cap_monster_damage_with_intangible(monster, amount);
    let amount = if monster.powers.invincible_max > 0 {
        amount.min(monster.powers.invincible.max(0))
    } else {
        amount
    };
    let blocked = monster.block.min(amount);
    monster.block -= blocked;
    let hp_damage = monster.hp.max(0).min(amount - blocked);
    monster.hp -= hp_damage;
    if monster.powers.invincible_max > 0 {
        monster.powers.invincible = monster.powers.invincible.saturating_sub(hp_damage);
    }

    if monster.hp <= 0 {
        monster.hp = 0;
        monster.alive = false;
        monster.block = 0;
        if mark_awakened_one_half_dead(monster) {
            // The first death resolves on the Awakened One's next monster turn.
        } else if monster.content_id == DARKLING_ID {
            mark_darkling_half_dead(monster);
        }
    }
    if resolve_guardian_mode_shift {
        guardian_on_hp_damage_for_ascension(monster, hp_damage, ascension);
    }
    large_acid_slime_on_hp_damage(monster, hp_damage);
    transient_shifting_on_hp_damage(monster, hp_damage);

    hp_damage
}

pub(crate) fn deal_attack_damage_to_monster(
    monster: &mut MonsterState,
    relics: &[Relic],
    amount: i32,
) -> AttackDamageResult {
    let amount = if monster.powers.flight > 0 || monster.powers.flight_grounding_pending {
        amount / 2
    } else {
        amount
    };
    let amount = cap_monster_damage_with_intangible(monster, amount);
    let block_before = monster.block;
    let blocked = monster.block.min(amount);
    monster.block -= blocked;
    let unblocked =
        crate::relic::apply_attack_damage_relics_to_unblocked_damage(relics, amount - blocked);
    let unblocked = if monster.powers.invincible_max > 0 {
        unblocked.min(monster.powers.invincible.max(0))
    } else {
        unblocked
    };
    let hp_damage = monster.hp.max(0).min(unblocked);
    monster.hp -= hp_damage;
    if monster.powers.invincible_max > 0 {
        monster.powers.invincible = monster.powers.invincible.saturating_sub(hp_damage);
    }

    if monster.hp <= 0 {
        monster.hp = 0;
        monster.alive = false;
        monster.block = 0;
        if mark_awakened_one_half_dead(monster) {
            // The first death resolves on the Awakened One's next monster turn.
        } else if monster.content_id == DARKLING_ID {
            mark_darkling_half_dead(monster);
        }
    }
    let curl_up_block = if monster.alive && hp_damage > 0 && monster.powers.curl_up > 0 {
        let amount = monster.powers.curl_up;
        monster.powers.curl_up = 0;
        Some(amount)
    } else {
        None
    };
    let malleable_block = if monster.alive && hp_damage > 0 && monster.powers.malleable > 0 {
        let amount = monster.powers.malleable;
        monster.powers.malleable += 1;
        Some(amount)
    } else {
        None
    };
    if monster.alive
        && hp_damage > 0
        && monster.content_id == GREMLIN_WARRIOR_ID
        && monster.powers.anger > 0
    {
        monster.powers.strength += monster.powers.anger;
    }
    if monster.alive && hp_damage > 0 && monster.powers.flight > 0 {
        monster.powers.flight -= 1;
        if monster.powers.flight == 0 {
            monster.powers.flight_grounding_pending = true;
        }
    }
    let shell_broke = reduce_monster_plated_armor_after_hp_damage(monster, hp_damage);
    large_acid_slime_on_hp_damage(monster, hp_damage);
    transient_shifting_on_hp_damage(monster, hp_damage);

    AttackDamageResult {
        hp_damage,
        broke_block: block_before > 0 && blocked == block_before,
        curl_up_block,
        malleable_block,
        shell_broke,
    }
}

fn cap_monster_damage_with_intangible(monster: &MonsterState, amount: i32) -> i32 {
    if monster.powers.intangible > 0 && amount > 1 {
        1
    } else {
        amount
    }
}

fn reduce_monster_plated_armor_after_hp_damage(monster: &mut MonsterState, hp_damage: i32) -> bool {
    if !monster.alive || hp_damage <= 0 || monster.powers.plated_armor <= 0 {
        return false;
    }

    monster.powers.plated_armor -= 1;
    // Shell-break Stun is ChangeStateAction("ARMOR_BREAK") after Plated Armor
    // is removed; only Shelled Parasite handles that state change in vanilla.
    monster.content_id == SHELLED_PARASITE_ID && monster.powers.plated_armor == 0
}

fn transient_shifting_on_hp_damage(monster: &mut MonsterState, hp_damage: i32) {
    if !monster.alive || hp_damage <= 0 || monster.content_id != TRANSIENT_ID {
        return;
    }

    monster.powers.strength -= hp_damage;
    monster.temp_strength_down += hp_damage;
}

pub fn deal_damage_info_to_monster_with_result(
    monster: &mut MonsterState,
    info: DamageInfo,
    player: PlayerPowers,
    temp_strength: i32,
    relics: &[Relic],
) -> AttackDamageResult {
    let amount = calculate_player_attack_damage(
        info.amount,
        player,
        temp_strength,
        monster.powers.vulnerable,
        monster.powers.slow.saturating_sub(1),
        relics,
    );
    deal_attack_damage_to_monster(monster, relics, amount)
}

pub(crate) fn calculate_player_attack_damage(
    base: i32,
    player: PlayerPowers,
    temp_strength: i32,
    target_vulnerable: i32,
    target_slow: i32,
    relics: &[Relic],
) -> i32 {
    // VigorPower.atDamageGive adds to NORMAL attack damage like Strength, before
    // Weak / Vulnerable / Slow multipliers. It is consumed after the Attack card.
    let mut amount = (base + player.strength + temp_strength + player.vigor).max(0) as f64;
    if player.weak > 0 {
        amount *= 0.75;
    }
    if target_vulnerable > 0 {
        amount *= if relics.contains(&Relic::PaperPhrog) {
            1.75
        } else {
            1.5
        };
    }
    if target_slow > 0 {
        amount *= 1.0 + f64::from(target_slow) * 0.1;
    }
    // Wrath stance: double attack damage. Divinity triples (Blasphemy).
    if player.wrath > 0 {
        amount *= 2.0;
    }
    if player.divinity > 0 {
        amount *= 3.0;
    }
    amount.floor().max(0.0) as i32
}

/// Reflects thorns-style spikes damage to the player after an attack hits the monster.
pub fn reflect_spikes_to_player(player: &mut PlayerState, relics: &[Relic], spikes: i32) -> i32 {
    if spikes <= 0 {
        return 0;
    }

    let incoming = crate::combat::hp_loss::cap_player_damage_with_intangible(player, spikes);
    let blocked = player.block.min(incoming);
    player.block -= blocked;
    let buffered = crate::relic::apply_buffer_to_hp_loss(&mut player.powers, incoming - blocked);
    let hp_loss = crate::relic::mitigate_hp_loss(relics, buffered);
    player.hp -= hp_loss;
    hp_loss
}

fn mark_darkling_half_dead(monster: &mut MonsterState) {
    // Darkling.damage calls setMove(COUNT) before the queued RollMoveAction.
    // The later RollMoveAction still consumes an AI draw and sets REINCARNATE;
    // the queued COUNT move is restored after that action.
    let queues_count_move = !matches!(monster.intent, crate::MonsterIntent::DarklingCount);
    monster.escaped = true;
    monster.intent = crate::MonsterIntent::DarklingCount;
    monster.powers = Default::default();
    // Darkling.damage clears every power on first death. Dark Shackles'
    // GainStrengthPower is therefore removed with ShackledPower and must not
    // restore Strength after REINCARNATE.
    monster.temp_strength_down = 0;
    if queues_count_move {
        crate::content::monsters::record_target_move(monster);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        content::monsters::{monster_state, target_move_byte_for_monster, DARKLING_A0},
        ids::MonsterId,
    };

    fn assert_darkling_count_pose(monster: &MonsterState) {
        assert!(!monster.alive);
        assert!(monster.escaped);
        assert_eq!(monster.intent, crate::MonsterIntent::DarklingCount);
        assert_eq!(target_move_byte_for_monster(monster), Some(4));
    }

    #[test]
    fn darkling_first_death_uses_unknown_count_pose_for_attack_damage_paths() {
        let mut attack = monster_state(&DARKLING_A0, MonsterId::new(1));
        attack.hp = 1;
        let result = deal_damage_info_to_monster_with_result(
            &mut attack,
            DamageInfo {
                source: DamageSource::Card(CardId::new(1)),
                target: MonsterId::new(1),
                amount: 1,
            },
            PlayerPowers::default(),
            0,
            &[],
        );
        assert_eq!(result.hp_damage, 1);
        assert_darkling_count_pose(&attack);

        let mut unmodified = monster_state(&DARKLING_A0, MonsterId::new(2));
        unmodified.hp = 1;
        assert_eq!(deal_unmodified_damage_to_monster(&mut unmodified, 1), 1);
        assert_darkling_count_pose(&unmodified);
    }

    #[test]
    fn plated_armor_break_only_signals_stun_for_shelled_parasite() {
        let mut donu = monster_state(&crate::content::monsters::DONU_A0, MonsterId::new(1));
        donu.powers.plated_armor = 1;
        let donu_res = deal_damage_info_to_monster_with_result(
            &mut donu,
            DamageInfo {
                source: DamageSource::Card(CardId::new(1)),
                target: MonsterId::new(1),
                amount: 5,
            },
            PlayerPowers::default(),
            0,
            &[],
        );
        assert_eq!(donu.powers.plated_armor, 0);
        assert!(!donu_res.shell_broke);

        let mut parasite = monster_state(
            &crate::content::monsters::SHELLED_PARASITE_A0,
            MonsterId::new(2),
        );
        parasite.block = 0;
        parasite.powers.plated_armor = 1;
        let parasite_res = deal_damage_info_to_monster_with_result(
            &mut parasite,
            DamageInfo {
                source: DamageSource::Card(CardId::new(1)),
                target: MonsterId::new(2),
                amount: 5,
            },
            PlayerPowers::default(),
            0,
            &[],
        );
        assert_eq!(parasite.powers.plated_armor, 0);
        assert!(parasite_res.shell_broke);
    }

    #[test]
    fn guardian_unmodified_damage_uses_a19_sharp_hide() {
        let mut guardian = monster_state(&crate::content::monsters::GUARDIAN_A0, MonsterId::new(1));
        guardian.mode_shift = 5;
        deal_unmodified_damage_to_monster_for_ascension(&mut guardian, 5, 19);
        assert!(guardian.in_defensive_mode);
        assert_eq!(
            guardian.intent,
            crate::MonsterIntent::GuardianCloseUp { sharp_hide: 4 }
        );
    }

    #[test]
    fn killing_byrd_retains_original_intent_and_move_byte() {
        let mut byrd = monster_state(&crate::content::monsters::BYRD_A0, MonsterId::new(1));
        byrd.hp = 1;
        byrd.powers.flight = 0;
        byrd.move_history = vec![3, 1];
        byrd.intent = crate::MonsterIntent::AttackMultiple { damage: 1, hits: 5 };
        let original_move = target_move_byte_for_monster(&byrd);

        let result = deal_damage_info_to_monster_with_result(
            &mut byrd,
            DamageInfo {
                source: DamageSource::Card(CardId::new(1)),
                target: MonsterId::new(1),
                amount: 10,
            },
            PlayerPowers::default(),
            0,
            &[],
        );

        assert_eq!(result.hp_damage, 1);
        assert!(!byrd.alive);
        assert_eq!(
            byrd.intent,
            crate::MonsterIntent::AttackMultiple { damage: 1, hits: 5 },
            "dead Byrd must keep its original ATTACK intent"
        );
        assert_eq!(target_move_byte_for_monster(&byrd), original_move);

        let mut byrd_unmod = monster_state(&crate::content::monsters::BYRD_A0, MonsterId::new(2));
        byrd_unmod.hp = 1;
        byrd_unmod.powers.flight = 0;
        byrd_unmod.move_history = vec![3, 1];
        byrd_unmod.intent = crate::MonsterIntent::AttackMultiple { damage: 1, hits: 5 };
        assert_eq!(deal_unmodified_damage_to_monster(&mut byrd_unmod, 10), 1);
        assert!(!byrd_unmod.alive);
        assert_eq!(
            byrd_unmod.intent,
            crate::MonsterIntent::AttackMultiple { damage: 1, hits: 5 }
        );
    }
}
