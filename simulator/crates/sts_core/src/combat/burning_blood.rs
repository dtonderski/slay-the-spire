use crate::{
    combat::{CombatPhase, CombatState},
    content::character::BURNING_BLOOD_HEAL_AMOUNT,
    relic::{
        heal_combat_player_with_relics, Relic, BLACK_BLOOD_HEAL, FACE_OF_CLERIC_MAX_HP_GAIN,
        MEAT_ON_THE_BONE_HEAL,
    },
    SimError, SimResult,
};

pub fn apply_burning_blood(state: &mut CombatState) -> SimResult<()> {
    if state.phase != CombatPhase::Won || state.player.hp <= 0 {
        return Ok(());
    }

    let mut next = state.clone();
    // AbstractRoom.endBattle triggers Meat on the Bone before
    // AbstractPlayer.onVictory iterates relics in acquisition order.
    if next.player.authority.relics.contains(&Relic::MeatOnTheBone)
        && next.player.hp <= next.player.max_hp / 2
    {
        heal_combat_player_with_relics(&mut next, MEAT_ON_THE_BONE_HEAL)?;
    }

    let relics = next.player.authority.relics.clone();
    for relic in relics {
        match relic {
            Relic::BlackBlood => {
                heal_combat_player_with_relics(&mut next, BLACK_BLOOD_HEAL)?;
            }
            Relic::BurningBlood => {
                heal_combat_player_with_relics(&mut next, BURNING_BLOOD_HEAL_AMOUNT)?;
            }
            Relic::FaceOfCleric => {
                next.player.max_hp = next
                    .player
                    .max_hp
                    .checked_add(FACE_OF_CLERIC_MAX_HP_GAIN)
                    .ok_or(SimError::InvalidState(
                        "Face of Cleric max HP gain overflowed",
                    ))?;
                heal_combat_player_with_relics(&mut next, FACE_OF_CLERIC_MAX_HP_GAIN)?;
            }
            _ => {}
        }
    }
    *state = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn won_combat_with_relics(hp: i32, max_hp: i32, relics: Vec<Relic>) -> CombatState {
        let mut state = CombatState::cultist_fixture();
        state.player.hp = hp;
        state.player.max_hp = max_hp;
        state.phase = CombatPhase::Won;
        state.player.authority.relics = relics;
        state
    }

    #[test]
    fn face_of_cleric_increases_max_hp_and_heals_one_on_victory() {
        let mut state =
            won_combat_with_relics(70, 80, vec![Relic::BurningBlood, Relic::FaceOfCleric]);
        apply_burning_blood(&mut state).expect("victory relics apply");
        assert_eq!(state.player.max_hp, 81);
        assert_eq!(state.player.hp, 77);
    }

    #[test]
    fn face_of_cleric_with_mark_of_the_bloom_raises_max_hp_without_healing() {
        let mut state = won_combat_with_relics(
            70,
            80,
            vec![Relic::BurningBlood, Relic::FaceOfCleric, Relic::MarkOfBloom],
        );
        apply_burning_blood(&mut state).expect("victory relics apply");
        assert_eq!(state.player.max_hp, 81);
        assert_eq!(state.player.hp, 70);
    }

    #[test]
    fn face_of_cleric_with_magic_flower_uses_combat_heal_rounding() {
        let mut state =
            won_combat_with_relics(70, 80, vec![Relic::FaceOfCleric, Relic::MagicFlower]);
        apply_burning_blood(&mut state).expect("victory relics apply");
        assert_eq!(state.player.max_hp, 81);
        assert_eq!(state.player.hp, 72);
    }

    #[test]
    fn meat_on_the_bone_triggers_before_burning_blood_and_face_of_cleric() {
        let mut state = won_combat_with_relics(
            40,
            80,
            vec![
                Relic::BurningBlood,
                Relic::MeatOnTheBone,
                Relic::FaceOfCleric,
            ],
        );
        apply_burning_blood(&mut state).expect("victory relics apply");
        // Meat on the Bone (+12 -> 52) runs before Burning Blood (+6 -> 58)
        // and Face of Cleric (+1 max_hp -> 81, +1 hp -> 59).
        assert_eq!(state.player.max_hp, 81);
        assert_eq!(state.player.hp, 59);
    }

    #[test]
    fn victory_relics_do_not_trigger_or_revive_when_player_hp_is_zero() {
        let mut state = won_combat_with_relics(
            0,
            80,
            vec![
                Relic::BurningBlood,
                Relic::MeatOnTheBone,
                Relic::FaceOfCleric,
            ],
        );
        apply_burning_blood(&mut state).expect("victory relics skip dead player");
        assert_eq!(state.player.max_hp, 80);
        assert_eq!(state.player.hp, 0);
    }
}
