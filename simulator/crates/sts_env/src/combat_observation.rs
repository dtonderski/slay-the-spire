//! Deterministic, player-visible combat observation projection.
//!
//! This module is deliberately symbolic. Tensor extraction belongs in an RL
//! wrapper, and authoritative instance IDs and hidden simulator state never
//! cross this boundary.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, error::Error, fmt};
use sts_core::adapter_internals::{
    card::CardInstance,
    combat::{
        turn_powers::monster_damage_to_player, CombatDecisionState, CombatOrb, CombatPhase,
        CombatState, DiscardSelectPurpose, DrawSelectPurpose, ExhaustSelectPurpose,
        HandSelectPurpose, MonsterIntent, MonsterState, PotionCardRewardKind, SlimeSize,
    },
    content::{cards::get_card_definition, monsters::get_monster_definition},
    effective_card_cost_with_corruption,
    potion::Potion,
    power::PlayerPowers,
    relic::{Relic, MATRYOSHKA_MAX_CHESTS, OMAMORI_CHARGES},
    run::{RunPhase, RunState},
};

/// Version of the serialized symbolic fair-combat observation contract.
pub const FAIR_COMBAT_OBSERVATION_SCHEMA_VERSION: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FairObservationError {
    NoActiveCombat,
    InvalidAuthoritativeState,
    UnknownPublicContent,
    /// Public pool identity for content that exists in the game but has no
    /// modeled `CardDefinition`. Never carries an internal content id.
    UnmodeledPublicContent(&'static str),
}

impl fmt::Display for FairObservationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoActiveCombat => f.write_str("no active combat"),
            Self::InvalidAuthoritativeState => f.write_str("authoritative combat state is invalid"),
            Self::UnknownPublicContent => f.write_str("public combat content is unknown"),
            Self::UnmodeledPublicContent(public_key) => {
                write!(f, "public combat content is unmodeled: {public_key}")
            }
        }
    }
}

impl Error for FairObservationError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairCombatObservation {
    pub schema_version: u32,
    pub phase: FairCombatPhase,
    pub player: FairPlayer,
    /// Public left-to-right orb slots. Empty slots are represented explicitly.
    pub orb_slots: Vec<FairOrbSlot>,
    pub hand: Vec<FairHandCard>,
    pub draw_pile: FairPile,
    pub discard_pile: FairPile,
    pub exhaust_pile: FairPile,
    pub monsters: Vec<FairMonster>,
    pub selection: Option<FairSelection>,
    pub public_counters: Vec<FairCounter>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FairCombatPhase {
    WaitingForPlayer,
    MonsterTurn,
    Won,
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairPlayer {
    pub hp: i32,
    pub max_hp: i32,
    pub block: i32,
    pub energy: i32,
    pub max_energy: i32,
    pub powers: Vec<FairPower>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairOrbSlot {
    pub slot: usize,
    pub orb: Option<FairOrb>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FairOrb {
    Lightning,
    Frost,
    Dark { evoke: i32 },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FairCard {
    /// Stable public content key, never an internal numeric `ContentId`.
    pub content_key: String,
    /// Effective cost currently displayed to the player. `-1` denotes X cost.
    pub cost: i32,
    /// Whether the displayed cost differs through combat-local cost state.
    pub cost_is_modified: bool,
    /// Whether that combat-local cost expires at the next player turn.
    pub cost_resets_next_turn: bool,
    /// Instance-local upgrades not already represented by `content_key`.
    pub upgrade_level: u8,
    pub bottled: bool,
    /// Whether public history identifies this as a combat-only generated card.
    pub temporary: bool,
    pub dynamic: FairCardDynamicValues,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FairCardDynamicValues {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rampage_damage_bonus: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ritual_dagger_damage_bonus: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windmill_retain_damage: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perseverance_retain_block: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_barrier_block_reduction: Option<i32>,
    /// Combat-long cost that will reappear when the displayed turn-only cost
    /// expires (for example Streamline played under a zero-cost override).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub combat_cost_under_turn_override: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairHandCard {
    /// Decision-local public reference; never an authoritative card ID.
    pub slot: usize,
    pub card: FairCard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairKnownPosition {
    /// Next-draw index. `0` is the next card that will be drawn.
    pub position: usize,
    pub card: FairCard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairPile {
    /// Public contents in canonical multiset order.
    pub cards: Vec<FairCard>,
    /// Known next-draw positions, sorted by position. Empty when no order is
    /// publicly known. Known cards are a subset of `cards`.
    pub known_positions: Vec<FairKnownPosition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairMonster {
    pub slot: usize,
    pub content_key: String,
    pub slime_size: Option<SlimeSize>,
    pub hp: i32,
    pub max_hp: i32,
    pub block: i32,
    pub powers: Vec<FairPower>,
    /// Gold visibly stolen by this monster and recoverable on kill.
    pub stolen_gold: i32,
    /// Public card held by Bronze Orb's Stasis, without its instance ID.
    pub stasis_card: Option<FairCard>,
    pub intent: FairMonsterIntent,
    pub alive: bool,
    pub escaped: bool,
    pub minion: bool,
    pub targetable: bool,
    pub in_defensive_mode: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "visibility", rename_all = "snake_case")]
pub enum FairMonsterIntent {
    Hidden,
    None,
    Visible {
        category: FairIntentCategory,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        damage: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hits: Option<i32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FairIntentCategory {
    Unknown,
    Attack,
    AttackBuff,
    AttackDebuff,
    AttackDefend,
    Buff,
    Debuff,
    StrongDebuff,
    Defend,
    DefendBuff,
    Escape,
    Sleep,
    Stun,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FairPower {
    pub key: String,
    pub amount: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairRelic {
    pub slot: usize,
    pub content_key: String,
    pub state: Vec<FairCounter>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FairCounter {
    pub key: String,
    pub value: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairPotionSlot {
    pub slot: usize,
    pub content_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairSelection {
    pub kind: FairSelectionKind,
    pub options: Vec<FairSelectionOption>,
    pub selected_slots: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairSelectionOption {
    pub slot: usize,
    pub card: FairCard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FairSelectionKind {
    PotionAttackReward,
    PotionSkillReward,
    PotionPowerReward,
    PotionColorlessReward,
    ToolboxReward,
    DiscoveryReward,
    WarcryPutOnDraw,
    ArmamentsUpgrade,
    ForethoughtPutOnDraw,
    ForethoughtPutAnyOnDraw,
    ThinkingAheadPutOnDraw,
    PreparedDiscard,
    DualWieldCopy,
    SecretTechniqueSkillToHand,
    SecretWeaponAttackToHand,
    Scry,
    LiquidMemoriesReturnToHand,
    HeadbuttPutOnDraw,
    HologramReturnToHand,
    Exhaust,
    GamblingChip,
    ExhumeReturnToHand,
    PurityExhaustUpToThree,
    BurningPactDrawTwo,
    BurningPactDrawThree,
    TrueGritExhaustOne,
    RecycleExhaustOne,
}

/// Projects the active authoritative combat into deterministic public data.
///
/// The projection borrows state, performs no RNG draws, and does not validate
/// or mutate hidden simulator internals. Errors are intentionally coarse and
/// carry no internal identity.
pub fn fair_combat_observation(
    run: &RunState,
) -> Result<FairCombatObservation, FairObservationError> {
    let combat = match (run.phase, run.combat.as_ref()) {
        (RunPhase::Combat, Some(combat)) => combat,
        (RunPhase::Combat, None) | (_, Some(_)) => {
            return Err(FairObservationError::InvalidAuthoritativeState);
        }
        (_, None) => return Err(FairObservationError::NoActiveCombat),
    };
    let corruption_active = combat.player.powers.corruption > 0;

    let hand = combat
        .piles
        .hand
        .iter()
        .enumerate()
        .map(|(slot, card)| {
            Ok(FairHandCard {
                slot,
                card: project_card(card, corruption_active)?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let draw_cards = canonical_cards(&combat.piles.draw_pile, corruption_active)?;
    let slot_count = usize::try_from(combat.max_orbs)
        .map_err(|_| FairObservationError::InvalidAuthoritativeState)?;
    if combat.orbs.len() > slot_count {
        return Err(FairObservationError::InvalidAuthoritativeState);
    }
    let orb_slots = (0..slot_count)
        .map(|slot| {
            let orb = combat
                .orbs
                .get(slot)
                .copied()
                .map(project_orb)
                .transpose()?;
            Ok(FairOrbSlot { slot, orb })
        })
        .collect::<Result<Vec<_>, FairObservationError>>()?;
    let known_draw_positions = project_known_draw_positions(combat, corruption_active)?;

    Ok(FairCombatObservation {
        schema_version: FAIR_COMBAT_OBSERVATION_SCHEMA_VERSION,
        phase: project_phase(combat.phase),
        player: FairPlayer {
            hp: combat.player.hp,
            max_hp: combat.player.max_hp,
            block: combat.player.block,
            energy: combat.player.energy,
            max_energy: combat.player.max_energy,
            powers: project_player_powers(combat)?,
        },
        orb_slots,
        hand,
        draw_pile: FairPile {
            cards: draw_cards,
            known_positions: known_draw_positions,
        },
        discard_pile: FairPile {
            cards: canonical_cards(&combat.piles.discard_pile, corruption_active)?,
            known_positions: Vec::new(),
        },
        exhaust_pile: FairPile {
            cards: canonical_cards(&combat.piles.exhaust_pile, corruption_active)?,
            known_positions: Vec::new(),
        },
        monsters: combat
            .monsters
            .iter()
            .enumerate()
            .map(|(slot, monster)| project_monster(slot, monster, combat))
            .collect::<Result<Vec<_>, _>>()?,
        selection: project_selection(combat, corruption_active)?,
        public_counters: project_public_counters(combat),
    })
}

fn project_phase(phase: CombatPhase) -> FairCombatPhase {
    match phase {
        CombatPhase::WaitingForPlayer => FairCombatPhase::WaitingForPlayer,
        CombatPhase::MonsterTurn => FairCombatPhase::MonsterTurn,
        CombatPhase::Won => FairCombatPhase::Won,
        CombatPhase::Lost => FairCombatPhase::Lost,
    }
}

pub(crate) fn project_card(
    card: &CardInstance,
    corruption_active: bool,
) -> Result<FairCard, FairObservationError> {
    let definition = get_card_definition(card.content_id)
        .ok_or_else(|| unmodeled_or_unknown_public_content(card.content_id))?;
    let cost = effective_card_cost_with_corruption(card, corruption_active)
        .map_err(|_| FairObservationError::InvalidAuthoritativeState)?;
    Ok(FairCard {
        content_key: definition.key.to_owned(),
        cost,
        cost_is_modified: cost != i32::from(definition.cost),
        cost_resets_next_turn: card.temp_cost_turn_only,
        upgrade_level: card.upgrades.max(card.searing_blow_upgrades),
        bottled: card.bottled,
        temporary: card.combat_only,
        dynamic: FairCardDynamicValues {
            rampage_damage_bonus: nonzero(card.rampage_damage_bonus),
            ritual_dagger_damage_bonus: nonzero(card.ritual_dagger_damage_bonus),
            windmill_retain_damage: nonzero(card.windmill_retain_damage),
            perseverance_retain_block: nonzero(card.perseverance_retain_block),
            steam_barrier_block_reduction: nonzero(card.steam_barrier_block_reduction),
            combat_cost_under_turn_override: card.combat_cost_under_turn_override.map(i32::from),
        },
    })
}

fn unmodeled_or_unknown_public_content(
    content_id: sts_core::adapter_internals::ContentId,
) -> FairObservationError {
    match sts_core::adapter_internals::run::reward::any_color_reward_card_key(content_id) {
        Some(public_key) => FairObservationError::UnmodeledPublicContent(public_key),
        None => FairObservationError::UnknownPublicContent,
    }
}

fn project_orb(orb: CombatOrb) -> Result<FairOrb, FairObservationError> {
    match orb {
        CombatOrb::Lightning => Ok(FairOrb::Lightning),
        CombatOrb::Frost => Ok(FairOrb::Frost),
        CombatOrb::Dark { evoke } if evoke >= 0 => Ok(FairOrb::Dark { evoke }),
        CombatOrb::Dark { .. } => Err(FairObservationError::InvalidAuthoritativeState),
    }
}

fn project_known_draw_positions(
    combat: &CombatState,
    corruption_active: bool,
) -> Result<Vec<FairKnownPosition>, FairObservationError> {
    if combat.relics.contains(&Relic::FrozenEye) {
        return combat
            .piles
            .draw_pile
            .iter()
            .rev()
            .enumerate()
            .map(|(position, card)| {
                Ok(FairKnownPosition {
                    position,
                    card: project_card(card, corruption_active)?,
                })
            })
            .collect();
    }
    let pile_len = combat.piles.draw_pile.len();
    let mut emitted = Vec::new();
    let mut seen_positions = BTreeMap::<usize, ()>::new();
    for (position, card_id) in combat.piles.draw_pile_knowledge.iter_sorted() {
        let position = usize::from(position);
        if position >= pile_len || seen_positions.contains_key(&position) {
            continue;
        }
        let Some(card) = combat
            .piles
            .draw_pile
            .iter()
            .find(|card| card.id == card_id)
        else {
            continue;
        };
        seen_positions.insert(position, ());
        emitted.push(FairKnownPosition {
            position,
            card: project_card(card, corruption_active)?,
        });
    }
    Ok(emitted)
}

fn canonical_cards(
    cards: &[CardInstance],
    corruption_active: bool,
) -> Result<Vec<FairCard>, FairObservationError> {
    let mut projected = cards
        .iter()
        .map(|card| project_card(card, corruption_active))
        .collect::<Result<Vec<_>, _>>()?;
    projected.sort();
    Ok(projected)
}

fn project_monster(
    slot: usize,
    monster: &MonsterState,
    combat: &CombatState,
) -> Result<FairMonster, FairObservationError> {
    let definition = get_monster_definition(monster.content_id)
        .ok_or(FairObservationError::UnknownPublicContent)?;
    Ok(FairMonster {
        slot,
        content_key: definition.name.to_owned(),
        slime_size: monster.slime_size,
        hp: monster.hp,
        max_hp: monster.max_hp,
        block: monster.block,
        powers: project_monster_powers(monster),
        stolen_gold: monster.stolen_gold,
        stasis_card: monster
            .stasis_card
            .as_ref()
            .map(|card| project_card(card, combat.player.powers.corruption > 0))
            .transpose()?,
        intent: project_intent(monster, combat)?,
        alive: monster.alive,
        escaped: monster.escaped,
        minion: monster.powers.minion > 0,
        targetable: monster.alive,
        in_defensive_mode: monster.in_defensive_mode,
    })
}

fn project_intent(
    monster: &MonsterState,
    combat: &CombatState,
) -> Result<FairMonsterIntent, FairObservationError> {
    if !monster.alive {
        return Ok(FairMonsterIntent::None);
    }
    if combat.relics.contains(&Relic::RunicDome) {
        return Ok(FairMonsterIntent::Hidden);
    }

    let (category, base_damage, hits) = intent_public_fields(monster);
    let damage = base_damage
        .map(|damage| monster_damage_to_player(&combat.player, monster, damage))
        .transpose()
        .map_err(|_| FairObservationError::InvalidAuthoritativeState)?;
    Ok(FairMonsterIntent::Visible {
        category,
        damage,
        hits,
    })
}

fn intent_public_fields(monster: &MonsterState) -> (FairIntentCategory, Option<i32>, Option<i32>) {
    use sts_core::adapter_internals::content::monsters::{
        ACID_SLIME_ID, BANDIT_BEAR_ID, BANDIT_LEADER_ID, BRONZE_ORB_ID, BYRD_ID, CHOSEN_ID,
        GREMLIN_WIZARD_ID, GUARDIAN_ID, HEXAGHOST_ID, LAGAVULIN_ID, RED_LOUSE_ID, SLIME_BOSS_ID,
        SNECKO_ID, SPIKER_ID, SPIKE_SLIME_ID,
    };
    use FairIntentCategory as C;
    use MonsterIntent as I;

    let attack = |category, damage| (category, Some(damage), Some(1));
    match monster.intent {
        I::PendingAiRoll | I::DarklingCount | I::AwakenedOneHalfDead => (C::Unknown, None, None),
        I::Attack { damage } | I::AttackStealGold { damage, .. } => attack(C::Attack, damage),
        I::AttackAddSlimedToDiscard { damage, .. }
        | I::AttackAddWoundsToDiscard { damage, .. }
        | I::AttackAddVoidToDraw { damage, .. }
        | I::AttackApplyPlayerFrail { damage, .. }
        | I::AttackApplyPlayerFrailAndWeak { damage, .. }
        | I::AttackApplyPlayerFrailAndVulnerable { damage, .. }
        | I::AttackApplyPlayerWeak { damage, .. }
        | I::AttackApplyPlayerVulnerable { damage, .. }
        | I::AttackApplyPlayerWeakAndVulnerable { damage, .. }
        | I::AddBurnToDiscardAndDraw { damage, .. } => attack(C::AttackDebuff, damage),
        I::AttackMultiple { damage, hits } if monster.content_id == GUARDIAN_ID && hits == 2 => {
            (C::AttackBuff, Some(damage), Some(hits))
        }
        I::AttackMultiple { damage, hits } => (C::Attack, Some(damage), Some(hits)),
        I::AttackMultipleAddDazedToDiscard { damage, hits, .. }
        | I::AttackMultipleApplyPlayerWeak { damage, hits, .. }
        | I::AttackMultipleUpgradeBurns { damage, hits, .. } => {
            (C::AttackDebuff, Some(damage), Some(hits))
        }
        I::AttackAndBlock { damage, .. } => attack(C::AttackDefend, damage),
        I::AttackHealSelf { damage } => attack(C::AttackBuff, damage),
        I::AddBurnToDiscard { damage, .. } if damage > 0 => attack(C::AttackDebuff, damage),
        I::Block { .. } if monster.content_id == GREMLIN_WIZARD_ID => (C::Unknown, None, None),
        I::Block { .. } => (C::Defend, None, None),
        I::StrengthAndBlock { .. } if matches!(monster.content_id, RED_LOUSE_ID | SPIKER_ID) => {
            (C::Buff, None, None)
        }
        I::StrengthAndBlock { .. } | I::EncourageGremlins { .. } => (C::DefendBuff, None, None),
        I::StrengthSelf { .. } if monster.content_id == GREMLIN_WIZARD_ID => {
            (C::Unknown, None, None)
        }
        I::StrengthSelf { amount: 0 } if monster.content_id == BYRD_ID => (C::Unknown, None, None),
        I::Ritual { .. }
        | I::HealAllMonsters { .. }
        | I::StrengthSelf { .. }
        | I::StrengthAllMonsters { .. }
        | I::GuardianCloseUp { .. } => (C::Buff, None, None),
        I::ApplyPlayerFrailAndWeak { .. }
            if matches!(monster.content_id, ACID_SLIME_ID | SPIKE_SLIME_ID) =>
        {
            (C::Debuff, None, None)
        }
        I::SiphonPlayer { .. }
            if matches!(
                monster.content_id,
                LAGAVULIN_ID | BRONZE_ORB_ID | BANDIT_BEAR_ID
            ) =>
        {
            (C::StrongDebuff, None, None)
        }
        I::ApplyPlayerHex { .. } if monster.content_id == CHOSEN_ID => {
            (C::StrongDebuff, None, None)
        }
        I::ApplyPlayerConfusion if monster.content_id == SNECKO_ID => (C::StrongDebuff, None, None),
        I::ApplyPlayerWeak { .. }
        | I::ApplyPlayerHex { .. }
        | I::ApplyPlayerWeakStrengthSelf { .. }
        | I::ApplyPlayerConfusion
        | I::AddDazedToDiscard { .. }
        | I::AddDazedToDraw { .. }
        | I::AddBurnToDiscard { .. }
        | I::SiphonPlayer { .. } => (C::Debuff, None, None),
        I::ApplyPlayerFrailAndWeak { .. }
        | I::ApplyPlayerFrailWeakVulnerable { .. }
        | I::ApplyPlayerConstricted { .. }
        | I::ApplyPlayerEntangled { .. } => (C::StrongDebuff, None, None),
        I::AddSlimedToDiscard { .. } if monster.content_id == SLIME_BOSS_ID => {
            (C::StrongDebuff, None, None)
        }
        I::AddSlimedToDiscard { .. } => (C::Debuff, None, None),
        I::Sleep => (C::Sleep, None, None),
        I::Stun
            if matches!(
                monster.content_id,
                SLIME_BOSS_ID | HEXAGHOST_ID | BANDIT_LEADER_ID
            ) =>
        {
            (C::Unknown, None, None)
        }
        I::Stun => (C::Stun, None, None),
        I::Escape => (C::Escape, None, None),
        I::DefensiveCharge { .. }
        | I::SummonGremlins { .. }
        | I::SummonCollectorTorchHeads { .. } => (C::Unknown, None, None),
    }
}

fn project_player_powers(combat: &CombatState) -> Result<Vec<FairPower>, FairObservationError> {
    let mut powers = combat.player.powers;
    powers.strength = powers
        .strength
        .checked_add(combat.player.temp_strength)
        .ok_or(FairObservationError::InvalidAuthoritativeState)?;
    powers.thorns = powers
        .thorns
        .checked_add(combat.player.temp_thorns)
        .ok_or(FairObservationError::InvalidAuthoritativeState)?;
    let mut result = Vec::new();
    push_player_power_fields(&mut result, powers);
    push_power(&mut result, "energized", combat.player.energy_next_turn);
    push_power(
        &mut result,
        "master_reality",
        i32::from(combat.player.powers.master_reality),
    );
    push_power(&mut result, "lose_strength", combat.player.temp_strength);
    push_power(&mut result, "lose_dexterity", combat.player.temp_dexterity);
    push_power(&mut result, "temporary_thorns", combat.player.temp_thorns);
    push_power(&mut result, "rage", combat.player.temp_rage_block);
    push_power(&mut result, "no_block", combat.player.no_block_turns);
    push_power(&mut result, "no_draw", i32::from(combat.player.cannot_draw));
    push_power(&mut result, "double_tap", combat.double_tap_pending);
    let duplication = combat
        .duplication_potion_stacks
        .checked_add(i32::from(combat.duplication_potion_pending))
        .ok_or(FairObservationError::InvalidAuthoritativeState)?;
    push_power(&mut result, "duplication", duplication);
    for timer in &combat.bomb_timers {
        push_power(
            &mut result,
            &format!("bomb_{}_damage", timer.turns_remaining),
            timer.damage,
        );
    }
    result.sort();
    Ok(result)
}

fn push_player_power_fields(result: &mut Vec<FairPower>, p: PlayerPowers) {
    for (key, amount) in [
        ("strength", p.strength),
        ("focus", p.focus),
        ("mantra", p.mantra),
        ("weak", p.weak),
        ("dexterity", p.dexterity),
        ("frail", p.frail),
        ("vulnerable", p.vulnerable),
        ("ritual", p.ritual),
        ("demon_form", p.demon_form),
        ("metallicize", p.metallicize),
        ("regen", p.regen),
        ("thorns", p.thorns),
        ("plated_armor", p.plated_armor),
        ("artifact", p.artifact),
        ("feel_no_pain", p.feel_no_pain),
        ("dark_embrace", p.dark_embrace),
        ("barricade", p.barricade),
        ("blur", p.blur),
        ("draw_card", p.draw_card),
        ("evolve", p.evolve),
        ("berserk", p.berserk),
        ("fasting", p.fasting),
        ("like_water", p.like_water),
        ("nirvana", p.nirvana),
        ("rupture", p.rupture),
        ("juggernaut", p.juggernaut),
        ("brutality", p.brutality),
        ("mayhem", p.mayhem),
        ("combust", p.combust),
        ("combust_damage", p.combust_damage),
        ("fire_breathing", p.fire_breathing),
        ("corruption", p.corruption),
        ("magnetism", p.magnetism),
        ("creative_ai", p.creative_ai),
        ("storm", p.storm),
        ("after_image", p.after_image),
        ("static_discharge", p.static_discharge),
        ("wrath", p.wrath),
        ("panache", p.panache),
        ("panache_cards_played", p.panache_cards_played),
        ("buffer", p.buffer),
        ("intangible", p.intangible),
        ("sadistic_nature", p.sadistic_nature),
        ("hex", p.hex),
        ("confusion", p.confusion),
        ("entangled", p.entangled),
        ("constricted", p.constricted),
        ("vigor", p.vigor),
    ] {
        push_power(result, key, amount);
    }
}

fn project_monster_powers(monster: &MonsterState) -> Vec<FairPower> {
    let p = monster.powers;
    let mut result = Vec::new();
    for (key, amount) in [
        ("vulnerable", p.vulnerable),
        ("poison", p.poison),
        ("lock_on", p.lock_on),
        ("mark", p.mark),
        ("weak", p.weak),
        ("strength", p.strength),
        ("artifact", p.artifact),
        ("flight", p.flight),
        ("intangible", p.intangible),
        ("plated_armor", p.plated_armor),
        ("painful_stabs", p.painful_stabs),
        ("explosive", p.explosive),
        ("ritual", p.ritual),
        ("spikes", p.spikes),
        ("curl_up", p.curl_up),
        ("anger", p.anger),
        ("metallicize", p.metallicize),
        ("malleable", p.malleable),
        ("spore_cloud", p.spore_cloud),
        ("strength_up", p.strength_up),
        ("slow", p.slow),
        ("restore_strength", monster.temp_strength_down),
    ] {
        push_power(&mut result, key, amount);
    }
    if !monster.in_defensive_mode {
        push_power(&mut result, "mode_shift", monster.mode_shift);
    }
    result.sort();
    result
}

fn push_power(result: &mut Vec<FairPower>, key: &str, amount: i32) {
    if amount != 0 {
        result.push(FairPower {
            key: key.to_owned(),
            amount,
        });
    }
}

pub(crate) fn project_relic_state(
    relic: Relic,
    run: &RunState,
    combat: Option<&CombatState>,
) -> Vec<FairCounter> {
    let mut state = Vec::new();
    let mut push = |key: &str, value: i64| {
        state.push(FairCounter {
            key: key.to_owned(),
            value,
        });
    };
    match relic {
        Relic::LizardTail => push("available", i64::from(!run.lizard_tail_used)),
        Relic::InkBottle => push("cards", i64::from(run.ink_bottle_cards_played)),
        Relic::Nunchaku => push("attacks", i64::from(run.nunchaku_attacks_played)),
        Relic::PenNib => push("attacks", i64::from(run.pen_nib_attacks_played)),
        Relic::HappyFlower => push("turns", i64::from(run.happy_flower_turns)),
        Relic::Sundial => push("shuffles", i64::from(run.sundial_shuffles)),
        Relic::IncenseBurner => push("turns", i64::from(run.incense_burner_counter)),
        Relic::Omamori => push(
            "charges_remaining",
            i64::from(OMAMORI_CHARGES.saturating_sub(run.omamori_charges_used)),
        ),
        Relic::MawBank => push("active", i64::from(!run.maw_bank_broken)),
        Relic::AncientTeaSet => push("armed", i64::from(run.ancient_tea_set_armed)),
        Relic::Girya => push("lifts", i64::from(run.girya_lifts)),
        Relic::Matryoshka => push(
            "chests_remaining",
            i64::from(MATRYOSHKA_MAX_CHESTS.saturating_sub(run.matryoshka_chests_opened)),
        ),
        Relic::NlothsMask => push("chests_remaining", i64::from(!run.nloths_mask_used)),
        Relic::TinyChest => push("rooms", i64::from(run.tiny_chest_counter)),
        Relic::WingBoots => push("charges", i64::from(run.wing_boots_charges)),
        Relic::NeowsLament => push(
            "combats_remaining",
            i64::from(run.neow_lament_combats_remaining),
        ),
        Relic::OrnamentalFan
        | Relic::Shuriken
        | Relic::Kunai
        | Relic::LetterOpener
        | Relic::CentennialPuzzle
        | Relic::Akabeko
        | Relic::Pocketwatch
        | Relic::ArtOfWar
        | Relic::OrangePellets
        | Relic::Necronomicon
        | Relic::SelfFormingClay
        | Relic::RedSkull
        | Relic::VelvetChoker
        | Relic::HornCleat
        | Relic::CaptainsWheel
        | Relic::StoneCalendar => {
            if let Some(combat) = combat {
                project_combat_only_relic_state(relic, combat, &mut state);
            }
        }
        _ => {}
    }
    state
}

fn project_combat_only_relic_state(
    relic: Relic,
    combat: &CombatState,
    state: &mut Vec<FairCounter>,
) {
    let counters = &combat.relic_counters;
    let mut push = |key: &str, value: i64| {
        state.push(FairCounter {
            key: key.to_owned(),
            value,
        });
    };
    match relic {
        Relic::OrnamentalFan => push(
            "attacks_this_turn",
            i64::from(counters.ornamental_fan_attacks_this_turn),
        ),
        Relic::Shuriken => push(
            "attacks_this_turn",
            i64::from(counters.shuriken_attacks_this_turn),
        ),
        Relic::Kunai => push(
            "attacks_this_turn",
            i64::from(counters.kunai_attacks_this_turn),
        ),
        Relic::LetterOpener => push(
            "skills_this_turn",
            i64::from(counters.letter_opener_skills_this_turn),
        ),
        Relic::CentennialPuzzle => push("triggers", i64::from(counters.centennial_puzzle_triggers)),
        Relic::Akabeko => push(
            "attacks_this_combat",
            i64::from(counters.attacks_played_this_combat),
        ),
        Relic::Pocketwatch => push(
            "cards_last_turn",
            i64::from(counters.cards_played_last_turn),
        ),
        Relic::ArtOfWar => push(
            "attacks_last_turn",
            i64::from(counters.attacks_played_last_turn),
        ),
        Relic::OrangePellets => {
            push(
                "attack_played",
                i64::from(counters.orange_pellets_attack_played),
            );
            push(
                "skill_played",
                i64::from(counters.orange_pellets_skill_played),
            );
            push(
                "power_played",
                i64::from(counters.orange_pellets_power_played),
            );
        }
        Relic::Necronomicon => push(
            "used_this_turn",
            i64::from(counters.necronomicon_used_this_turn),
        ),
        Relic::SelfFormingClay => push(
            "next_turn_block",
            i64::from(counters.self_forming_clay_next_turn_block),
        ),
        Relic::RedSkull => push("active", i64::from(counters.red_skull_active)),
        Relic::VelvetChoker => push(
            "cards_this_turn",
            i64::from(counters.cards_played_this_turn),
        ),
        Relic::HornCleat | Relic::CaptainsWheel | Relic::StoneCalendar => push(
            "player_turns_started",
            i64::from(counters.player_turns_started),
        ),
        _ => {}
    }
}

fn project_public_counters(combat: &CombatState) -> Vec<FairCounter> {
    [
        (
            "cards_played_this_turn",
            i64::from(combat.relic_counters.cards_played_this_turn),
        ),
        (
            "attacks_played_this_turn",
            i64::from(combat.relic_counters.attacks_played_this_turn),
        ),
        (
            "cards_discarded_this_turn",
            i64::from(combat.total_discarded_this_turn),
        ),
    ]
    .into_iter()
    .map(|(key, value)| FairCounter {
        key: key.to_owned(),
        value,
    })
    .collect()
}

fn project_selection(
    combat: &CombatState,
    corruption_active: bool,
) -> Result<Option<FairSelection>, FairObservationError> {
    let Some(decision) = combat.decision.as_ref() else {
        return Ok(None);
    };
    let selection = match decision {
        CombatDecisionState::PotionCardReward {
            choices,
            reward_kind,
            ..
        } => FairSelection {
            kind: match reward_kind {
                PotionCardRewardKind::Attack => FairSelectionKind::PotionAttackReward,
                PotionCardRewardKind::Skill => FairSelectionKind::PotionSkillReward,
                PotionCardRewardKind::Power => FairSelectionKind::PotionPowerReward,
                PotionCardRewardKind::Colorless => FairSelectionKind::PotionColorlessReward,
            },
            options: ordered_options(choices, corruption_active)?,
            selected_slots: Vec::new(),
        },
        CombatDecisionState::ToolboxCardReward { choices, .. } => FairSelection {
            kind: FairSelectionKind::ToolboxReward,
            options: ordered_options(choices, corruption_active)?,
            selected_slots: Vec::new(),
        },
        CombatDecisionState::NilrysCodexCardReward { choices } => FairSelection {
            // Same transport as Toolbox/Discovery card-reward overlays.
            kind: FairSelectionKind::ToolboxReward,
            options: ordered_options(choices, corruption_active)?,
            selected_slots: Vec::new(),
        },
        // Native customCombatOpen uses the same discovery-style reward overlay.
        CombatDecisionState::DiscoveryCardReward { choices, .. }
        | CombatDecisionState::ForeignInfluenceCardReward { choices, .. } => FairSelection {
            kind: FairSelectionKind::DiscoveryReward,
            options: ordered_options(choices, corruption_active)?,
            selected_slots: Vec::new(),
        },
        CombatDecisionState::HandSelect { state, .. } => selection_from_source_indices(
            hand_selection_kind(state.purpose),
            &combat.piles.hand,
            mapped_source_indices(combat.piles.hand.len(), |ui_index| {
                sts_core::adapter_internals::combat::transition::hand_select_ui_to_hand_index(
                    combat, ui_index,
                )
            })?,
            canonical_slot_set(
                state
                    .selected_hand_indices
                    .iter()
                    .copied()
                    .chain(state.selected_hand_index),
            ),
            false,
            corruption_active,
        )?,
        CombatDecisionState::DrawSelect { state } => selection_from_source_indices(
            draw_selection_kind(state.purpose),
            &combat.piles.draw_pile,
            mapped_source_indices(combat.piles.draw_pile.len(), |ui_index| {
                sts_core::adapter_internals::combat::transition::draw_select_ui_to_draw_index(
                    combat, ui_index,
                )
            })?,
            canonical_slot_set(
                state
                    .selected_draw_indices
                    .iter()
                    .copied()
                    .chain(state.selected_draw_index),
            ),
            true,
            corruption_active,
        )?,
        CombatDecisionState::DiscardSelect { state } => {
            selection_from_source_indices(
                discard_selection_kind(state.purpose),
                &combat.piles.discard_pile,
                mapped_source_indices(combat.piles.discard_pile.len(), |ui_index| {
                    sts_core::adapter_internals::combat::transition::discard_select_ui_to_discard_index(combat, ui_index)
                })?,
                canonical_slot_set(
                    state
                        .selected_discard_indices
                        .iter()
                        .copied()
                        .chain(state.selected_discard_index),
                ),
                true,
                corruption_active,
            )?
        }
        CombatDecisionState::ExhaustSelect { state } => {
            let mut mapping_combat = combat.clone();
            mapping_combat
                .exhaust_select_mut()
                .expect("matched exhaust selection")
                .selected_hand_indices
                .clear();
            let cards = if state.purpose == ExhaustSelectPurpose::ExhumeReturnToHand {
                &combat.piles.exhaust_pile
            } else {
                &combat.piles.hand
            };
            selection_from_source_indices(
                exhaust_selection_kind(state.purpose),
                cards,
                mapped_source_indices(cards.len(), |ui_index| {
                    sts_core::adapter_internals::combat::transition::exhaust_select_ui_to_hand_index(
                        &mapping_combat,
                        ui_index,
                    )
                })?,
                canonical_slot_set(state.selected_hand_indices.iter().copied()),
                state.purpose == ExhaustSelectPurpose::ExhumeReturnToHand,
                corruption_active,
            )?
        }
    };
    Ok(Some(selection))
}

fn ordered_options(
    cards: &[CardInstance],
    corruption_active: bool,
) -> Result<Vec<FairSelectionOption>, FairObservationError> {
    cards
        .iter()
        .enumerate()
        .map(|(slot, card)| {
            Ok(FairSelectionOption {
                slot,
                card: project_card(card, corruption_active)?,
            })
        })
        .collect()
}

fn selection_from_source_indices(
    kind: FairSelectionKind,
    cards: &[CardInstance],
    source_indices: Vec<usize>,
    selected_source_indices: Vec<usize>,
    canonicalize: bool,
    corruption_active: bool,
) -> Result<FairSelection, FairObservationError> {
    let mut indexed = source_indices
        .into_iter()
        .map(|source_index| {
            let card = cards
                .get(source_index)
                .ok_or(FairObservationError::InvalidAuthoritativeState)?;
            Ok((source_index, project_card(card, corruption_active)?))
        })
        .collect::<Result<Vec<_>, FairObservationError>>()?;
    if canonicalize {
        indexed.sort_by(|left, right| left.1.cmp(&right.1));
    }
    let selected_slots = if canonicalize {
        // Multiple source cards can have the same public representation. Match
        // selected cards by public value and multiplicity, rather than letting
        // the stable sort preserve a hidden pile index as a tie-breaker.
        let mut selected_counts = BTreeMap::<FairCard, usize>::new();
        for source_index in selected_source_indices {
            let card = indexed
                .iter()
                .find(|(candidate_index, _)| *candidate_index == source_index)
                .map(|(_, card)| card)
                .ok_or(FairObservationError::InvalidAuthoritativeState)?;
            *selected_counts.entry(card.clone()).or_default() += 1;
        }

        let mut selected_slots = Vec::new();
        for (slot, (_, card)) in indexed.iter().enumerate() {
            let Some(remaining) = selected_counts.get_mut(card) else {
                continue;
            };
            if *remaining > 0 {
                selected_slots.push(slot);
                *remaining -= 1;
            }
        }
        if selected_counts.values().any(|remaining| *remaining != 0) {
            return Err(FairObservationError::InvalidAuthoritativeState);
        }
        selected_slots
    } else {
        indexed
            .iter()
            .enumerate()
            .filter_map(|(slot, (source_index, _))| {
                selected_source_indices
                    .contains(source_index)
                    .then_some(slot)
            })
            .collect()
    };
    let options = indexed
        .into_iter()
        .enumerate()
        .map(|(slot, (_, card))| FairSelectionOption { slot, card })
        .collect();
    Ok(FairSelection {
        kind,
        options,
        selected_slots,
    })
}

fn mapped_source_indices(
    maximum_count: usize,
    mut map: impl FnMut(usize) -> sts_core::adapter_internals::SimResult<usize>,
) -> Result<Vec<usize>, FairObservationError> {
    let mut source_indices = Vec::new();
    for ui_index in 0..maximum_count {
        match map(ui_index) {
            Ok(source_index) => source_indices.push(source_index),
            Err(sts_core::adapter_internals::SimError::IllegalAction(message))
                if message.ends_with("index out of range") =>
            {
                break
            }
            Err(sts_core::adapter_internals::SimError::UnknownContent(content_id)) => {
                return Err(unmodeled_or_unknown_public_content(content_id));
            }
            Err(_) => return Err(FairObservationError::InvalidAuthoritativeState),
        }
    }
    Ok(source_indices)
}

fn canonical_slot_set(slots: impl IntoIterator<Item = usize>) -> Vec<usize> {
    let mut slots = slots.into_iter().collect::<Vec<_>>();
    slots.sort_unstable();
    slots.dedup();
    slots
}

fn hand_selection_kind(purpose: HandSelectPurpose) -> FairSelectionKind {
    match purpose {
        HandSelectPurpose::WarcryPutOnDraw => FairSelectionKind::WarcryPutOnDraw,
        HandSelectPurpose::ArmamentsUpgrade => FairSelectionKind::ArmamentsUpgrade,
        HandSelectPurpose::ForethoughtPutOnDraw => FairSelectionKind::ForethoughtPutOnDraw,
        HandSelectPurpose::ForethoughtPutAnyOnDraw => FairSelectionKind::ForethoughtPutAnyOnDraw,
        HandSelectPurpose::ThinkingAheadPutOnDraw => FairSelectionKind::ThinkingAheadPutOnDraw,
        HandSelectPurpose::PreparedDiscard => FairSelectionKind::PreparedDiscard,
        HandSelectPurpose::DualWieldCopy => FairSelectionKind::DualWieldCopy,
        // Reuse ForethoughtPutOnDraw to preserve the frozen FairSelectionKind /
        // RL v3 vocabulary dimensions.
        HandSelectPurpose::SetupPutOnDraw => FairSelectionKind::ForethoughtPutOnDraw,
    }
}

fn draw_selection_kind(purpose: DrawSelectPurpose) -> FairSelectionKind {
    match purpose {
        DrawSelectPurpose::SecretTechniqueSkillToHand => {
            FairSelectionKind::SecretTechniqueSkillToHand
        }
        DrawSelectPurpose::SecretWeaponAttackToHand => FairSelectionKind::SecretWeaponAttackToHand,
        DrawSelectPurpose::Scry => FairSelectionKind::Scry,
    }
}

fn discard_selection_kind(purpose: DiscardSelectPurpose) -> FairSelectionKind {
    match purpose {
        DiscardSelectPurpose::LiquidMemoriesReturnToHand => {
            FairSelectionKind::LiquidMemoriesReturnToHand
        }
        DiscardSelectPurpose::HeadbuttPutOnDraw => FairSelectionKind::HeadbuttPutOnDraw,
        DiscardSelectPurpose::HologramReturnToHand => FairSelectionKind::HologramReturnToHand,
    }
}

fn exhaust_selection_kind(purpose: ExhaustSelectPurpose) -> FairSelectionKind {
    match purpose {
        ExhaustSelectPurpose::Exhaust => FairSelectionKind::Exhaust,
        ExhaustSelectPurpose::GamblingChip => FairSelectionKind::GamblingChip,
        ExhaustSelectPurpose::ExhumeReturnToHand => FairSelectionKind::ExhumeReturnToHand,
        ExhaustSelectPurpose::PurityExhaustUpTo3 => FairSelectionKind::PurityExhaustUpToThree,
        ExhaustSelectPurpose::BurningPactDraw2 => FairSelectionKind::BurningPactDrawTwo,
        ExhaustSelectPurpose::BurningPactDraw3 => FairSelectionKind::BurningPactDrawThree,
        ExhaustSelectPurpose::TrueGritExhaustOne => FairSelectionKind::TrueGritExhaustOne,
        ExhaustSelectPurpose::RecycleExhaustOne => FairSelectionKind::Exhaust,
    }
}

pub fn potion_key(potion: Potion) -> &'static str {
    match potion {
        Potion::Fire => "fire",
        Potion::Block => "block",
        Potion::Fear => "fear",
        Potion::GamblersBrew => "gamblers_brew",
        Potion::Blood => "blood",
        Potion::Elixir => "elixir",
        Potion::HeartOfIron => "heart_of_iron",
        Potion::Dexterity => "dexterity",
        Potion::Energy => "energy",
        Potion::Explosive => "explosive",
        Potion::Strength => "strength",
        Potion::Swift => "swift",
        Potion::Weak => "weak",
        Potion::Attack => "attack",
        Potion::Skill => "skill",
        Potion::Power => "power",
        Potion::Colorless => "colorless",
        Potion::Flex => "flex",
        Potion::Speed => "speed",
        Potion::BlessingOfTheForge => "blessing_of_the_forge",
        Potion::Regen => "regen",
        Potion::Ancient => "ancient",
        Potion::LiquidBronze => "liquid_bronze",
        Potion::EssenceOfSteel => "essence_of_steel",
        Potion::Duplication => "duplication",
        Potion::DistilledChaos => "distilled_chaos",
        Potion::LiquidMemories => "liquid_memories",
        Potion::Cultist => "cultist",
        Potion::FruitJuice => "fruit_juice",
        Potion::SneckoOil => "snecko_oil",
        Potion::Fairy => "fairy_in_a_bottle",
        Potion::SmokeBomb => "smoke_bomb",
        Potion::EntropicBrew => "entropic_brew",
    }
}

fn nonzero(value: i32) -> Option<i32> {
    (value != 0).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sts_core::adapter_internals::{
        apply_run_decision_action,
        content::cards::{
            ANGER_ID, BASH_ID, DEEP_BREATH_ID, DEFEND_R_ID, DUAL_WIELD_ID, FORETHOUGHT_ID,
            HEADBUTT_ID, INFLAME_ID, POMMEL_STRIKE_ID, STRIKE_R_ID, VIOLENCE_ID, WILD_STRIKE_ID,
            WINDMILL_STRIKE_ANY_COLOR_ID,
        },
        content::monsters::{monster_state, BRONZE_ORB_A0, GUARDIAN_A0, LOOTER_A0},
        CardId, CardInstance, CombatAction, MonsterId, RunAction, RunDecisionAction, StsRng,
    };

    fn observation(run: &RunState) -> FairCombatObservation {
        fair_combat_observation(run).expect("fixture projects")
    }

    fn observation_bytes(run: &RunState) -> Vec<u8> {
        serde_json::to_vec(&observation(run)).expect("observation serializes")
    }

    fn assert_hidden_equivalent(label: &str, left: &RunState, right: &RunState) {
        assert_eq!(
            observation_bytes(left),
            observation_bytes(right),
            "hidden-state mutation changed fair observation: {label}"
        );
    }

    fn assert_public_change(label: &str, baseline: &RunState, changed: &RunState) {
        assert_ne!(
            observation_bytes(baseline),
            observation_bytes(changed),
            "public-state mutation did not change fair observation: {label}"
        );
    }

    fn reorder_cards(cards: &[CardInstance], order: &[usize]) -> Vec<CardInstance> {
        order.iter().map(|index| cards[*index]).collect()
    }

    #[test]
    fn master_reality_is_a_visible_presence_marker_and_projection_is_pure() {
        let mut state = RunState::combat_fixture();
        state.combat.as_mut().unwrap().player.powers.master_reality = true;
        let before = serde_json::to_value(&state).unwrap();
        let powers = project_player_powers(state.combat.as_ref().unwrap()).unwrap();
        assert!(powers
            .iter()
            .any(|p| p.key == "master_reality" && p.amount == 1));
        assert_eq!(before, serde_json::to_value(&state).unwrap());
    }

    #[test]
    fn perseverance_growth_is_public_and_projection_is_rng_pure() {
        let mut state = RunState::combat_fixture();
        let c = state.combat.as_mut().unwrap();
        c.piles.hand = vec![CardInstance::new(
            CardId::new(1000),
            sts_core::content::cards::PERSEVERANCE_ANY_COLOR_ID,
        )];
        c.piles.hand[0].perseverance_retain_block = 5;
        let before = serde_json::to_value(&state).unwrap();
        let obs = observation(&state);
        assert_eq!(obs.hand[0].card.dynamic.perseverance_retain_block, Some(5));
        assert_eq!(before, serde_json::to_value(&state).unwrap());
    }

    #[test]
    fn blur_is_a_visible_power_and_projection_is_rng_pure() {
        let mut state = RunState::combat_fixture();
        state.combat.as_mut().unwrap().player.powers.blur = 2;
        let before = serde_json::to_value(&state).unwrap();
        let powers = project_player_powers(state.combat.as_ref().unwrap()).unwrap();
        assert!(powers.iter().any(|p| p.key == "blur" && p.amount == 2));
        assert_eq!(before, serde_json::to_value(&state).unwrap());
    }

    #[test]
    fn hidden_draw_order_rng_and_internal_ids_do_not_change_public_bytes() {
        let mut left = RunState::combat_fixture();
        let combat = left.combat.as_mut().expect("combat");
        combat.piles.draw_pile = vec![
            CardInstance::new(CardId::new(101), STRIKE_R_ID),
            CardInstance::new(CardId::new(102), DEFEND_R_ID),
            CardInstance::new(CardId::new(103), BASH_ID),
        ];
        combat.piles.discard_pile = vec![
            CardInstance::new(CardId::new(104), STRIKE_R_ID),
            CardInstance::new(CardId::new(105), BASH_ID),
        ];
        combat.piles.exhaust_pile = vec![
            CardInstance::new(CardId::new(106), DEFEND_R_ID),
            CardInstance::new(CardId::new(107), STRIKE_R_ID),
        ];

        let mut right = left.clone();
        let combat = right.combat.as_mut().expect("combat");
        combat.piles.draw_pile.reverse();
        combat.piles.discard_pile.reverse();
        combat.piles.exhaust_pile.reverse();
        for (index, card) in combat
            .piles
            .hand
            .iter_mut()
            .chain(combat.piles.draw_pile.iter_mut())
            .chain(combat.piles.discard_pile.iter_mut())
            .chain(combat.piles.exhaust_pile.iter_mut())
            .enumerate()
        {
            card.id = CardId::new(8_000 + index as u64);
        }
        combat.monsters[0].id = MonsterId::new(9_000);
        combat.rng.shuffle_rng = StsRng::with_counter(123, 17);
        combat.rng.monster_rng = StsRng::with_counter(456, 18);
        combat.rng.monster_hp_rng = StsRng::with_counter(789, 19);
        combat.rng.card_random_rng = StsRng::with_counter(999, 20);

        assert_hidden_equivalent("pile order, IDs, and RNG", &left, &right);
    }

    #[test]
    fn every_hidden_pile_permutation_has_the_same_public_bytes() {
        let mut base = RunState::combat_fixture();
        let combat = base.combat.as_mut().expect("combat");
        combat.piles.draw_pile = vec![
            CardInstance::new(CardId::new(101), STRIKE_R_ID),
            CardInstance::new(CardId::new(102), DEFEND_R_ID),
            CardInstance::new(CardId::new(103), BASH_ID),
        ];
        combat.piles.discard_pile = vec![
            CardInstance::new(CardId::new(104), STRIKE_R_ID),
            CardInstance::new(CardId::new(105), DEFEND_R_ID),
            CardInstance::new(CardId::new(106), BASH_ID),
        ];
        combat.piles.exhaust_pile = vec![
            CardInstance::new(CardId::new(107), STRIKE_R_ID),
            CardInstance::new(CardId::new(108), DEFEND_R_ID),
            CardInstance::new(CardId::new(109), BASH_ID),
        ];
        let base_combat = base.combat.as_ref().expect("combat");
        let permutations = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];

        for order in permutations {
            let mut variant = base.clone();
            let combat = variant.combat.as_mut().expect("combat");
            combat.piles.draw_pile = reorder_cards(&base_combat.piles.draw_pile, &order);
            combat.piles.discard_pile = reorder_cards(&base_combat.piles.discard_pile, &order);
            combat.piles.exhaust_pile = reorder_cards(&base_combat.piles.exhaust_pile, &order);
            assert_hidden_equivalent("all hidden pile permutations", &base, &variant);
        }
    }

    #[test]
    fn frozen_eye_reveals_top_to_bottom_draw_order() {
        let mut hidden = RunState::combat_fixture();
        let combat = hidden.combat.as_mut().expect("combat");
        combat.piles.draw_pile = vec![
            CardInstance::new(CardId::new(101), STRIKE_R_ID),
            CardInstance::new(CardId::new(102), DEFEND_R_ID),
            CardInstance::new(CardId::new(103), BASH_ID),
        ];
        assert!(observation(&hidden).draw_pile.known_positions.is_empty());

        let mut revealed = hidden.clone();
        revealed.relics.push(Relic::FrozenEye);
        revealed
            .combat
            .as_mut()
            .expect("combat")
            .relics
            .push(Relic::FrozenEye);
        let projected = observation(&revealed);
        let keys = projected
            .draw_pile
            .known_positions
            .iter()
            .map(|entry| (entry.position, entry.card.content_key.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(keys, vec![(0, "Bash"), (1, "Defend_R"), (2, "Strike_R")]);

        let mut permuted = revealed.clone();
        permuted
            .combat
            .as_mut()
            .expect("combat")
            .piles
            .draw_pile
            .reverse();
        assert_ne!(observation_bytes(&revealed), observation_bytes(&permuted));
    }

    #[test]
    fn runic_dome_hides_every_intent_field() {
        let visible = RunState::combat_fixture();
        let FairMonsterIntent::Visible {
            damage: visible_damage,
            ..
        } = &observation(&visible).monsters[0].intent
        else {
            panic!("fixture intent should be visible");
        };
        assert!(visible_damage.is_some());

        let mut first = visible.clone();
        first.relics.push(Relic::RunicDome);
        first
            .combat
            .as_mut()
            .expect("combat")
            .relics
            .push(Relic::RunicDome);
        let mut second = first.clone();
        second.combat.as_mut().expect("combat").monsters[0].intent =
            MonsterIntent::AttackMultiple {
                damage: 999,
                hits: 999,
            };

        assert_hidden_equivalent("Runic Dome hidden intent", &first, &second);
        assert_eq!(
            observation(&first).monsters[0].intent,
            FairMonsterIntent::Hidden
        );
    }

    #[test]
    fn visible_intent_reports_modified_damage_and_hit_count() {
        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat");
        combat.player.powers.vulnerable = 1;
        combat.monsters[0].powers.strength = 2;
        combat.monsters[0].powers.weak = 1;
        combat.monsters[0].intent = MonsterIntent::AttackMultiple {
            damage: 10,
            hits: 3,
        };

        assert_eq!(
            observation(&run).monsters[0].intent,
            FairMonsterIntent::Visible {
                category: FairIntentCategory::Attack,
                damage: Some(13),
                hits: Some(3),
            }
        );
    }

    #[test]
    fn visible_power_totals_keep_their_public_turn_end_components() {
        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat");
        combat.player.powers.strength = 2;
        combat.player.temp_strength = 3;
        combat.player.powers.thorns = 1;
        combat.player.temp_thorns = 4;
        combat.monsters[0].powers.strength = -2;
        combat.monsters[0].temp_strength_down = 3;

        let projected = observation(&run);
        let player_power = |key: &str| {
            projected
                .player
                .powers
                .iter()
                .find(|power| power.key == key)
                .map(|power| power.amount)
        };
        assert_eq!(player_power("strength"), Some(5));
        assert_eq!(player_power("lose_strength"), Some(3));
        assert_eq!(player_power("thorns"), Some(5));
        assert_eq!(player_power("temporary_thorns"), Some(4));
        assert!(projected.monsters[0].powers.contains(&FairPower {
            key: "restore_strength".to_owned(),
            amount: 3,
        }));
    }

    #[test]
    fn modeled_foreign_influence_choices_use_public_discovery_transport_without_rng() {
        let mut run = RunState::combat_fixture();
        let ids = [
            sts_core::adapter_internals::content::cards::CONCLUDE_ANY_COLOR_ID,
            sts_core::adapter_internals::content::cards::SKEWER_ANY_COLOR_ID,
            sts_core::adapter_internals::content::cards::WHIRLWIND_ID,
        ];
        run.combat.as_mut().unwrap().decision =
            Some(CombatDecisionState::ForeignInfluenceCardReward {
                choices: ids
                    .into_iter()
                    .enumerate()
                    .map(|(i, id)| CardInstance::new(CardId::new(500 + i as u64), id))
                    .collect(),
                source_card: None,
                upgraded: true,
                pending_actions: std::collections::VecDeque::from([
                    sts_core::adapter_internals::InternalAction::SettleForeignInfluenceSource,
                ]),
            });
        let before = serde_json::to_value(&run).unwrap();
        let projected = observation(&run);
        let selection = projected.selection.unwrap();
        assert_eq!(selection.kind, FairSelectionKind::DiscoveryReward);
        assert_eq!(selection.options.len(), 3);
        assert_eq!(serde_json::to_value(run).unwrap(), before);
    }

    #[test]
    fn next_turn_buffs_are_public_powers_without_mutating_rng() {
        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().unwrap();
        combat.player.powers.draw_card = 4;
        combat.player.energy_next_turn = 3;
        let before = serde_json::to_value(&run).unwrap();
        let projected = observation(&run);
        for (key, amount) in [("draw_card", 4), ("energized", 3)] {
            assert!(projected.player.powers.contains(&FairPower {
                key: key.into(),
                amount
            }));
        }
        assert_eq!(serde_json::to_value(&run).unwrap(), before);
    }

    #[test]
    fn private_monster_and_relic_counters_are_not_projected() {
        let left = RunState::combat_fixture();
        let mut right = left.clone();
        let combat = right.combat.as_mut().expect("combat");
        combat.monsters[0].move_history = vec![1, 2, 3];
        combat.monsters[0].rolled_attack_damage = Some(999);
        combat.monsters[0].powers.book_stab_count = 99;
        combat.monsters[0].powers.flight_grounding_pending = true;
        combat.relic_counters.fairy_heal_percent = 99;
        combat.relic_counters.fairy_consumed = true;
        combat.relic_counters.necronomicon_used_this_turn = true;
        combat.pending_player_spikes_damage = 99;
        combat.pending_start_of_turn_relic_energy = 99;
        combat.pending_monster_death_relic_triggers = 99;
        combat
            .piles
            .limbo
            .push(CardInstance::new(CardId::new(7_777), BASH_ID));
        combat
            .queued_decisions
            .push_back(CombatDecisionState::ToolboxCardReward {
                choices: vec![CardInstance::new(CardId::new(7_778), STRIKE_R_ID)],
                pending_actions: Default::default(),
            });

        assert_hidden_equivalent("private counters, queues, and limbo", &left, &right);
    }

    #[test]
    fn active_card_reward_pending_actions_are_hidden() {
        for toolbox in [false, true] {
            let mut left = RunState::combat_fixture();
            let choices = vec![CardInstance::new(CardId::new(9_001), STRIKE_R_ID)];
            left.combat.as_mut().expect("combat").decision = Some(if toolbox {
                CombatDecisionState::ToolboxCardReward {
                    choices,
                    pending_actions: Default::default(),
                }
            } else {
                CombatDecisionState::PotionCardReward {
                    choices,
                    reward_kind: PotionCardRewardKind::Attack,
                    pending_actions: Default::default(),
                }
            });
            let mut right = left.clone();
            let decision = right
                .combat
                .as_mut()
                .expect("combat")
                .decision
                .as_mut()
                .expect("reward");
            let pending = match decision {
                CombatDecisionState::PotionCardReward {
                    pending_actions, ..
                }
                | CombatDecisionState::ToolboxCardReward {
                    pending_actions, ..
                } => pending_actions,
                _ => unreachable!(),
            };
            pending.push_back(
                sts_core::adapter_internals::InternalAction::OpenPotionCardReward {
                    reward_kind: PotionCardRewardKind::Skill,
                },
            );
            pending.push_back(sts_core::adapter_internals::InternalAction::OpenElixirSelection);
            pending
                .push_back(sts_core::adapter_internals::InternalAction::OpenGamblersBrewSelection);
            pending.push_back(
                sts_core::adapter_internals::InternalAction::GainBlockFromPotion { amount: 999 },
            );
            pending.push_back(
                sts_core::adapter_internals::InternalAction::GainEnergyFromPotion { amount: 99 },
            );
            pending.push_back(
                sts_core::adapter_internals::InternalAction::GainDexterityFromSpeedPotion {
                    amount: 999,
                },
            );
            pending.push_back(
                sts_core::adapter_internals::InternalAction::ApplyDexLossFromSpeedPotion {
                    amount: 999,
                },
            );
            pending.push_back(sts_core::adapter_internals::InternalAction::DrawCards { count: 99 });
            pending.push_back(
                sts_core::adapter_internals::InternalAction::RandomizeHandCostsForSneckoOil,
            );
            pending.push_back(
                sts_core::adapter_internals::InternalAction::GainArtifactFromPotion { amount: 99 },
            );
            pending.push_back(
                sts_core::adapter_internals::InternalAction::GainStrengthFromPotion { amount: 99 },
            );
            pending.push_back(
                sts_core::adapter_internals::InternalAction::ApplyStrengthLossFromFlexPotion {
                    amount: 99,
                },
            );
            pending.push_back(
                sts_core::adapter_internals::InternalAction::GainDexterityFromPotion { amount: 99 },
            );
            pending.push_back(
                sts_core::adapter_internals::InternalAction::GainPlatedArmorFromPotion {
                    amount: 99,
                },
            );
            assert_hidden_equivalent("active card reward pending actions", &left, &right);
        }
    }

    #[test]
    fn nilry_pending_potion_actions_are_hidden() {
        let mut left = RunState::combat_fixture_with_relics(vec![Relic::NilrysCodex]);
        left.combat.as_mut().expect("combat").decision =
            Some(CombatDecisionState::NilrysCodexCardReward {
                choices: vec![CardInstance::new(CardId::new(9_001), STRIKE_R_ID)],
            });
        let mut right = left.clone();
        let pending = &mut right
            .combat
            .as_mut()
            .expect("combat")
            .pending_nilrys_codex_potion_actions;
        pending.push_back(
            sts_core::adapter_internals::InternalAction::GainDexterityFromSpeedPotion {
                amount: 999,
            },
        );
        pending.push_back(
            sts_core::adapter_internals::InternalAction::ApplyDexLossFromSpeedPotion {
                amount: 999,
            },
        );
        pending.push_back(sts_core::adapter_internals::InternalAction::DrawCards { count: 99 });
        pending
            .push_back(sts_core::adapter_internals::InternalAction::RandomizeHandCostsForSneckoOil);
        pending.push_back(
            sts_core::adapter_internals::InternalAction::OpenPotionCardReward {
                reward_kind: PotionCardRewardKind::Skill,
            },
        );
        pending.push_back(
            sts_core::adapter_internals::InternalAction::GainArtifactFromPotion { amount: 99 },
        );
        pending.push_back(
            sts_core::adapter_internals::InternalAction::GainStrengthFromPotion { amount: 99 },
        );
        pending.push_back(
            sts_core::adapter_internals::InternalAction::ApplyStrengthLossFromFlexPotion {
                amount: 99,
            },
        );
        right
            .combat
            .as_mut()
            .expect("combat")
            .preserve_temp_strength_on_next_start = true;
        right
            .combat
            .as_mut()
            .expect("combat")
            .pending_nilrys_codex_potion_actions
            .push_back(
                sts_core::adapter_internals::InternalAction::GainDexterityFromPotion { amount: 99 },
            );
        right
            .combat
            .as_mut()
            .expect("combat")
            .pending_nilrys_codex_potion_actions
            .push_back(
                sts_core::adapter_internals::InternalAction::GainPlatedArmorFromPotion {
                    amount: 99,
                },
            );
        assert_hidden_equivalent("Nilry pending potion actions", &left, &right);
    }

    #[test]
    fn time_warp_damage_strength_context_is_hidden() {
        let left = RunState::combat_fixture();
        let mut right = left.clone();
        right
            .combat
            .as_mut()
            .expect("combat")
            .time_warp_pre_gain_strength =
            vec![(MonsterId::new(777), 998), (MonsterId::new(123), -99)];
        assert_hidden_equivalent("Time Warp DamageInfo context", &left, &right);
    }

    #[test]
    fn deferred_hand_callback_context_is_not_policy_data() {
        let left = RunState::combat_fixture();
        let mut right = left.clone();
        let combat = right.combat.as_mut().expect("combat");
        combat.time_warp_end_turn_pre_discard_settled = true;
        combat.pending_end_turn_hand_resolution = Some(
            serde_json::from_value(serde_json::json!({
                "auto_play_emptied_hand": false,
                "ethereal_follow_ups": [
                    {"GainBlock": {"amount": 6}},
                    {"DeadBranch": CardInstance::new(CardId::new(777), STRIKE_R_ID)},
                    "DarkEmbraceDraw"
                ],
                "deferred_juggernaut_damage": [5, 5]
            }))
            .expect("privileged queue fixture"),
        );
        assert_hidden_equivalent(
            "deferred hand callbacks and held generated identity",
            &left,
            &right,
        );
    }

    #[test]
    fn public_orb_slots_poison_and_windmill_damage_are_projected() {
        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat");
        combat.max_orbs = 3;
        combat.orbs = vec![CombatOrb::Lightning, CombatOrb::Dark { evoke: 24 }];
        combat.monsters[0].powers.poison = 5;
        combat.monsters[0].powers.lock_on = 2;
        combat.piles.hand = vec![CardInstance::new(
            CardId::new(100),
            WINDMILL_STRIKE_ANY_COLOR_ID,
        )];
        combat.piles.hand[0].windmill_retain_damage = 8;

        let projected = observation(&run);
        assert_eq!(projected.schema_version, 4);
        assert_eq!(
            projected.orb_slots,
            vec![
                FairOrbSlot {
                    slot: 0,
                    orb: Some(FairOrb::Lightning),
                },
                FairOrbSlot {
                    slot: 1,
                    orb: Some(FairOrb::Dark { evoke: 24 }),
                },
                FairOrbSlot { slot: 2, orb: None },
            ]
        );
        assert!(projected.monsters[0].powers.contains(&FairPower {
            key: "poison".to_owned(),
            amount: 5,
        }));
        assert!(projected.monsters[0].powers.contains(&FairPower {
            key: "lock_on".to_owned(),
            amount: 2,
        }));
        assert_eq!(
            projected.hand[0].card.dynamic.windmill_retain_damage,
            Some(8)
        );
    }

    #[test]
    fn fair_projection_rejects_invalid_orb_contracts() {
        let mut occupied = RunState::combat_fixture();
        occupied.combat.as_mut().expect("combat").orbs = vec![CombatOrb::Frost];
        assert_eq!(
            fair_combat_observation(&occupied),
            Err(FairObservationError::InvalidAuthoritativeState)
        );

        let mut negative_dark = RunState::combat_fixture();
        let combat = negative_dark.combat.as_mut().expect("combat");
        combat.max_orbs = 1;
        combat.orbs = vec![CombatOrb::Dark { evoke: -1 }];
        assert_eq!(
            fair_combat_observation(&negative_dark),
            Err(FairObservationError::InvalidAuthoritativeState)
        );
    }

    #[test]
    fn public_cards_and_counters_are_projected() {
        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat");
        combat.relic_counters.cards_played_this_turn = 2;
        combat.piles.hand[0].content_id =
            sts_core::adapter_internals::content::cards::STEAM_BARRIER_ANY_COLOR_ID;
        combat.piles.hand[0].steam_barrier_block_reduction = 2;
        combat.piles.hand[0].temp_cost = Some(0);
        combat.piles.hand[0].temp_cost_turn_only = true;
        combat.piles.hand[0].combat_cost_under_turn_override = Some(1);
        combat.total_discarded_this_turn = 3;

        let projected = observation(&run);
        assert_eq!(projected.hand[0].card.cost, 0);
        assert_eq!(
            projected.hand[0].card.dynamic.steam_barrier_block_reduction,
            Some(2)
        );
        assert_eq!(
            projected.hand[0]
                .card
                .dynamic
                .combat_cost_under_turn_override,
            Some(1)
        );
        assert_eq!(projected.public_counters[0].value, 2);
        assert_eq!(
            projected
                .public_counters
                .iter()
                .find(|counter| counter.key == "cards_discarded_this_turn")
                .map(|counter| counter.value),
            Some(3)
        );
    }

    #[test]
    fn public_monster_mode_stolen_gold_and_stasis_card_are_projected_without_ids() {
        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat");
        let mut guardian = monster_state(&GUARDIAN_A0, MonsterId::new(41));
        guardian.mode_shift = 17;
        let mut looter = monster_state(&LOOTER_A0, MonsterId::new(42));
        looter.stolen_gold = 15;
        let mut orb = monster_state(&BRONZE_ORB_A0, MonsterId::new(43));
        orb.stasis_card = Some(CardInstance::new(CardId::new(8_888), BASH_ID));
        combat.monsters = vec![guardian, looter, orb];

        let projected = observation(&run);
        assert!(projected.monsters[0].powers.contains(&FairPower {
            key: "mode_shift".to_owned(),
            amount: 17,
        }));
        assert_eq!(projected.monsters[1].stolen_gold, 15);
        assert_eq!(
            projected.monsters[2]
                .stasis_card
                .as_ref()
                .expect("public stasis card")
                .content_key,
            "Bash"
        );

        let mut renumbered = run.clone();
        renumbered.combat.as_mut().expect("combat").monsters[2]
            .stasis_card
            .as_mut()
            .expect("stasis card")
            .id = CardId::new(9_999);
        assert_hidden_equivalent("stasis card instance ID", &run, &renumbered);
    }

    #[test]
    fn canonical_selection_does_not_reveal_source_pile_order() {
        let mut left = RunState::combat_fixture();
        let combat = left.combat.as_mut().expect("combat");
        combat.piles.draw_pile = vec![
            CardInstance::new(CardId::new(101), STRIKE_R_ID),
            CardInstance::new(CardId::new(102), DEFEND_R_ID),
            CardInstance::new(CardId::new(103), BASH_ID),
        ];
        combat.decision = Some(CombatDecisionState::DrawSelect {
            state: sts_core::adapter_internals::combat::DrawSelectState {
                purpose: DrawSelectPurpose::SecretWeaponAttackToHand,
                source_card_id: CardId::new(777),
                selectable_card_ids: Vec::new(),
                selected_draw_index: None,
                selected_draw_indices: Vec::new(),
                pending_actions: Default::default(),
                source_card_force_exhaust: false,
            },
        });
        let mut right = left.clone();
        right
            .combat
            .as_mut()
            .expect("combat")
            .piles
            .draw_pile
            .reverse();

        assert_hidden_equivalent("canonical selection pile order", &left, &right);
        let keys = observation(&left)
            .selection
            .expect("draw selection")
            .options
            .into_iter()
            .map(|option| option.card.content_key)
            .collect::<Vec<_>>();
        assert_eq!(keys, vec!["Bash", "Strike_R"]);
    }

    #[test]
    fn canonical_selection_normalizes_selected_duplicate_cards() {
        let mut left = RunState::combat_fixture();
        let combat = left.combat.as_mut().expect("combat");
        combat.piles.draw_pile = vec![
            CardInstance::new(CardId::new(101), STRIKE_R_ID),
            CardInstance::new(CardId::new(102), STRIKE_R_ID),
            CardInstance::new(CardId::new(103), DEFEND_R_ID),
        ];
        combat.decision = Some(CombatDecisionState::DrawSelect {
            state: sts_core::adapter_internals::combat::DrawSelectState {
                purpose: DrawSelectPurpose::SecretWeaponAttackToHand,
                source_card_id: CardId::new(777),
                selectable_card_ids: Vec::new(),
                selected_draw_index: Some(0),
                selected_draw_indices: Vec::new(),
                pending_actions: Default::default(),
                source_card_force_exhaust: false,
            },
        });

        let mut right = left.clone();
        right
            .combat
            .as_mut()
            .expect("combat")
            .piles
            .draw_pile
            .reverse();
        if let Some(CombatDecisionState::DrawSelect { state }) =
            right.combat.as_mut().expect("combat").decision.as_mut()
        {
            state.selected_draw_index = Some(2);
        } else {
            panic!("draw selection");
        }

        assert_hidden_equivalent("canonical duplicate selection identity", &left, &right);
        assert_eq!(
            observation(&left)
                .selection
                .expect("draw selection")
                .selected_slots,
            vec![0]
        );
    }

    #[test]
    fn invalid_selection_mapping_returns_a_coarse_error() {
        let mut run = RunState::combat_fixture();
        run.combat.as_mut().expect("combat").decision = Some(CombatDecisionState::ExhaustSelect {
            state: sts_core::adapter_internals::combat::ExhaustSelectState {
                purpose: ExhaustSelectPurpose::PurityExhaustUpTo3,
                source_card_id: None,
                source_card: None,
                source_card_force_exhaust: false,
                selected_hand_indices: Vec::new(),
                interrupted_by_cultist_potion: false,
                pending_actions: Default::default(),
            },
        });

        assert_eq!(
            fair_combat_observation(&run),
            Err(FairObservationError::InvalidAuthoritativeState)
        );
    }

    #[test]
    fn hand_selection_reuses_core_candidate_filtering_without_exposing_source_id() {
        let mut run = RunState::combat_fixture();
        let combat = run.combat.as_mut().expect("combat");
        combat.piles.hand = vec![
            CardInstance::new(CardId::new(201), DUAL_WIELD_ID),
            CardInstance::new(CardId::new(202), STRIKE_R_ID),
            CardInstance::new(CardId::new(203), DEFEND_R_ID),
            CardInstance::new(CardId::new(204), INFLAME_ID),
        ];
        combat.decision = Some(CombatDecisionState::HandSelect {
            state: sts_core::adapter_internals::combat::HandSelectState {
                purpose: HandSelectPurpose::DualWieldCopy,
                source_card_id: CardId::new(201),
                selected_hand_index: None,
                selected_hand_indices: Vec::new(),
                dual_wield_restore_on_confirm: Vec::new(),
                dual_wield_force_exhaust: false,
                copy_owned: false,
            },
            pending_actions: Default::default(),
        });

        let selection = observation(&run).selection.expect("hand selection");
        assert_eq!(
            selection
                .options
                .iter()
                .map(|option| (option.slot, option.card.content_key.as_str()))
                .collect::<Vec<_>>(),
            vec![(0, "Strike_R"), (1, "Inflame")]
        );

        let mut renumbered = run.clone();
        let combat = renumbered.combat.as_mut().expect("combat");
        combat.piles.hand[0].id = CardId::new(9_201);
        let Some(CombatDecisionState::HandSelect { state, .. }) = combat.decision.as_mut() else {
            panic!("hand selection");
        };
        state.source_card_id = CardId::new(9_201);
        assert_hidden_equivalent("hand source-card ID", &run, &renumbered);
    }

    #[test]
    fn projection_is_deterministic_and_side_effect_free() {
        let run = RunState::combat_fixture();
        let before = run.clone();
        let first = observation_bytes(&run);
        let second = observation_bytes(&run);
        assert_eq!(first, second);
        assert_eq!(run, before);
    }

    #[test]
    fn public_state_changes_are_observable() {
        let baseline = RunState::combat_fixture();

        let mut hp_changed = baseline.clone();
        hp_changed.combat.as_mut().expect("combat").player.hp -= 1;
        assert_public_change("player hp", &baseline, &hp_changed);

        let mut hand_reordered = baseline.clone();
        hand_reordered
            .combat
            .as_mut()
            .expect("combat")
            .piles
            .hand
            .swap(0, 1);
        assert_public_change("hand order", &baseline, &hand_reordered);

        let mut pile_membership_changed = baseline.clone();
        pile_membership_changed
            .combat
            .as_mut()
            .expect("combat")
            .piles
            .draw_pile[0]
            .content_id = DEFEND_R_ID;
        assert_public_change("draw-pile membership", &baseline, &pile_membership_changed);

        let mut intent_changed = baseline.clone();
        intent_changed.combat.as_mut().expect("combat").monsters[0].intent =
            MonsterIntent::Attack { damage: 42 };
        assert_public_change("visible monster intent", &baseline, &intent_changed);
    }

    #[test]
    fn hidden_equivalent_errors_have_the_same_coarse_category() {
        let mut left = RunState::combat_fixture();
        left.combat.as_mut().expect("combat").piles.hand[0].content_id =
            sts_core::adapter_internals::ContentId::new(9_999_999);

        let mut right = left.clone();
        let combat = right.combat.as_mut().expect("combat");
        combat.piles.draw_pile.reverse();
        combat.piles.discard_pile.reverse();
        combat.rng.shuffle_rng = StsRng::with_counter(123, 17);
        combat.rng.monster_rng = StsRng::with_counter(456, 18);
        combat.monsters[0].move_history = vec![4, 5, 6];

        assert_eq!(
            fair_combat_observation(&left),
            fair_combat_observation(&right)
        );
        assert_eq!(
            fair_combat_observation(&left),
            Err(FairObservationError::UnknownPublicContent)
        );
    }

    #[test]
    fn public_errors_do_not_embed_internal_ids() {
        let idle = RunState::map_fixture();
        assert_eq!(
            fair_combat_observation(&idle),
            Err(FairObservationError::NoActiveCombat)
        );

        let mut missing_combat = RunState::map_fixture();
        missing_combat.phase = RunPhase::Combat;
        assert_eq!(
            fair_combat_observation(&missing_combat),
            Err(FairObservationError::InvalidAuthoritativeState)
        );

        let mut unknown = RunState::combat_fixture();
        unknown.combat.as_mut().expect("combat").piles.hand[0].content_id =
            sts_core::adapter_internals::ContentId::new(9_999_999);
        let error = fair_combat_observation(&unknown).expect_err("unknown content fails");
        assert_eq!(error, FairObservationError::UnknownPublicContent);
        assert!(!error.to_string().contains("9999999"));
    }

    #[test]
    fn unmodeled_prismatic_pool_cards_fail_without_fabricating_cost() {
        let synthetic =
            sts_core::adapter_internals::content::shop_pool::shop_card_content_id("DODGE_AND_ROLL");
        assert!(
            sts_core::adapter_internals::content::cards::get_card_definition(synthetic).is_none()
        );
        assert_eq!(
            sts_core::adapter_internals::run::reward::any_color_reward_card_key(synthetic),
            Some("DODGE_AND_ROLL")
        );

        let mut run = RunState::combat_fixture();
        run.combat.as_mut().expect("combat").piles.hand[0] =
            CardInstance::new(CardId::new(1), synthetic);

        let error =
            fair_combat_observation(&run).expect_err("unmodeled pool content is not projected");
        assert_eq!(
            error,
            FairObservationError::UnmodeledPublicContent("DODGE_AND_ROLL")
        );
        assert_eq!(
            error.to_string(),
            "public combat content is unmodeled: DODGE_AND_ROLL"
        );
    }

    #[test]
    fn serialized_schema_matches_the_path_sensitive_allowlist() {
        let run = RunState::combat_fixture();
        let ordinary = observation(&run);
        let mut rich = ordinary.clone();
        rich.orb_slots = vec![
            FairOrbSlot {
                slot: 0,
                orb: Some(FairOrb::Dark { evoke: 6 }),
            },
            FairOrbSlot {
                slot: 1,
                orb: Some(FairOrb::Lightning),
            },
            FairOrbSlot { slot: 2, orb: None },
        ];
        rich.selection = Some(FairSelection {
            kind: FairSelectionKind::ArmamentsUpgrade,
            options: vec![FairSelectionOption {
                slot: 0,
                card: rich.hand[0].card.clone(),
            }],
            selected_slots: vec![0],
        });
        rich.monsters[0].intent = FairMonsterIntent::Hidden;
        rich.monsters[0].stasis_card = Some(rich.hand[0].card.clone());
        rich.monsters[0].slime_size = Some(sts_core::adapter_internals::SlimeSize::Small);
        rich.monsters[0].powers = vec![FairPower {
            key: "Strength".to_owned(),
            amount: 2,
        }];
        rich.hand[0].card.dynamic.rampage_damage_bonus = Some(3);
        rich.hand[0].card.dynamic.ritual_dagger_damage_bonus = Some(1);
        rich.hand[0].card.dynamic.windmill_retain_damage = Some(2);
        rich.hand[0].card.dynamic.steam_barrier_block_reduction = Some(1);
        rich.hand[0].card.dynamic.combat_cost_under_turn_override = Some(0);
        let mut known_order = rich.clone();
        known_order.draw_pile.known_positions = rich
            .draw_pile
            .cards
            .iter()
            .enumerate()
            .map(|(position, card)| FairKnownPosition {
                position,
                card: card.clone(),
            })
            .collect();
        let mut visible_intent = ordinary.clone();
        visible_intent.monsters[0].intent = FairMonsterIntent::Visible {
            category: FairIntentCategory::Attack,
            damage: Some(6),
            hits: Some(1),
        };
        let mut none_intent = ordinary.clone();
        none_intent.monsters[0].intent = FairMonsterIntent::None;

        for (label, observation) in [
            ("ordinary fixture", ordinary),
            ("optional and tagged variants", rich),
            ("known draw order", known_order),
            ("visible intent", visible_intent),
            ("none intent", none_intent),
        ] {
            let value = serde_json::to_value(&observation).expect("observation serializes");
            crate::fair_json_allowlist::check_schema(
                &value,
                &crate::fair_json_allowlist::FAIR_COMBAT_OBSERVATION_SCHEMA,
                "$",
            )
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        }

        let mut leaked = serde_json::to_value(observation(&run)).expect("observation serializes");
        leaked["player"]["seed"] = serde_json::json!(1);
        let error = crate::fair_json_allowlist::check_schema(
            &leaked,
            &crate::fair_json_allowlist::FAIR_COMBAT_OBSERVATION_SCHEMA,
            "$",
        )
        .expect_err("reused generic key must fail at this path");
        assert!(
            error.contains("player.seed"),
            "path-sensitive allowlist should reject $.player.seed, got {error}"
        );
    }

    fn known_keys(run: &RunState) -> Vec<(usize, String)> {
        observation(run)
            .draw_pile
            .known_positions
            .iter()
            .map(|entry| (entry.position, entry.card.content_key.clone()))
            .collect()
    }

    fn play_headbutt(run: RunState, card_id: u64, discard_index: usize) -> RunState {
        let target = run.combat.as_ref().expect("combat").monsters[0].id;
        let run = apply_run_decision_action(
            &run,
            RunDecisionAction::Combat(CombatAction::PlayCard {
                card_id: CardId::new(card_id),
                target: Some(target),
            }),
        )
        .expect("play Headbutt");
        apply_run_decision_action(
            &run,
            RunDecisionAction::Run(RunAction::ChooseDiscardSelect {
                index: discard_index,
            }),
        )
        .expect("choose Headbutt target")
    }

    fn double_headbutt_run() -> RunState {
        let mut run = RunState::combat_fixture();
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 3;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), HEADBUTT_ID),
                CardInstance::new(CardId::new(2), HEADBUTT_ID),
                CardInstance::new(CardId::new(3), POMMEL_STRIKE_ID),
                CardInstance::new(CardId::new(4), DEEP_BREATH_ID),
                CardInstance::new(CardId::new(5), WILD_STRIKE_ID),
            ];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(10), STRIKE_R_ID),
                CardInstance::new(CardId::new(11), STRIKE_R_ID),
                CardInstance::new(CardId::new(12), STRIKE_R_ID),
            ];
            combat.piles.discard_pile = vec![
                CardInstance::new(CardId::new(20), BASH_ID),
                CardInstance::new(CardId::new(21), DEFEND_R_ID),
            ];
            combat.piles.exhaust_pile.clear();
            combat.piles.draw_pile_knowledge = Default::default();
        }
        let run = play_headbutt(run, 1, 0);
        play_headbutt(run, 2, 0)
    }

    #[test]
    fn double_headbutt_public_actions_expose_newest_card_at_position_zero() {
        let run = double_headbutt_run();
        assert_eq!(
            known_keys(&run),
            vec![(0, "Defend_R".to_owned()), (1, "Bash".to_owned())]
        );
        assert!(observation(&run)
            .draw_pile
            .cards
            .iter()
            .any(|card| card.content_key == "Defend_R"));
        let encoded = serde_json::to_string(&observation(&run)).expect("serializes");
        assert!(!encoded.contains("card_id"));
        assert!(!encoded.contains("known_order"));
        assert!(!encoded.contains("\"count\""));
    }

    #[test]
    fn singleton_headbutt_auto_place_exposes_the_only_discard_card() {
        let mut run = RunState::combat_fixture();
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 1;
            combat.piles.hand = vec![CardInstance::new(CardId::new(1), HEADBUTT_ID)];
            combat.piles.draw_pile = vec![CardInstance::new(CardId::new(10), STRIKE_R_ID)];
            combat.piles.discard_pile = vec![CardInstance::new(CardId::new(20), BASH_ID)];
            combat.piles.draw_pile_knowledge = Default::default();
        }
        let target = run.combat.as_ref().expect("combat").monsters[0].id;
        let run = apply_run_decision_action(
            &run,
            RunDecisionAction::Combat(CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: Some(target),
            }),
        )
        .expect("singleton Headbutt auto-places");
        assert!(run.combat.as_ref().expect("combat").decision.is_none());
        assert_eq!(known_keys(&run), vec![(0, "Bash".to_owned())]);
    }

    #[test]
    fn public_draw_shifts_known_positions() {
        let run = double_headbutt_run();
        let target = run.combat.as_ref().expect("combat").monsters[0].id;
        let drawn = apply_run_decision_action(
            &run,
            RunDecisionAction::Combat(CombatAction::PlayCard {
                card_id: CardId::new(3),
                target: Some(target),
            }),
        )
        .expect("Pommel Strike draws the known top");
        assert_eq!(known_keys(&drawn), vec![(0, "Bash".to_owned())]);
        assert!(drawn
            .combat
            .as_ref()
            .expect("combat")
            .piles
            .hand
            .iter()
            .any(|card| card.content_id == DEFEND_R_ID));
    }

    #[test]
    fn public_shuffle_invalidates_known_positions() {
        let run = double_headbutt_run();
        assert!(!known_keys(&run).is_empty());
        let shuffled = apply_run_decision_action(
            &run,
            RunDecisionAction::Combat(CombatAction::PlayCard {
                card_id: CardId::new(4),
                target: None,
            }),
        )
        .expect("Deep Breath shuffles");
        assert!(known_keys(&shuffled).is_empty());
    }

    #[test]
    fn random_insert_invalidates_known_positions() {
        let run = double_headbutt_run();
        let target = run.combat.as_ref().expect("combat").monsters[0].id;
        let mutated = apply_run_decision_action(
            &run,
            RunDecisionAction::Combat(CombatAction::PlayCard {
                card_id: CardId::new(5),
                target: Some(target),
            }),
        )
        .expect("Wild Strike inserts randomly");
        assert!(known_keys(&mutated).is_empty());
    }

    #[test]
    fn forethought_records_bottom_insert() {
        let mut run = RunState::combat_fixture();
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 1;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), FORETHOUGHT_ID),
                CardInstance::new(CardId::new(2), DEFEND_R_ID),
            ];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(10), STRIKE_R_ID),
                CardInstance::new(CardId::new(11), BASH_ID),
            ];
            combat.piles.discard_pile.clear();
            combat.piles.draw_pile_knowledge = Default::default();
        }
        let run = apply_run_decision_action(
            &run,
            RunDecisionAction::Combat(CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: None,
            }),
        )
        .expect("play Forethought");
        let run = if run.combat.as_ref().expect("combat").decision.is_some() {
            let run = apply_run_decision_action(
                &run,
                RunDecisionAction::Run(RunAction::ChooseHandSelect { index: 0 }),
            )
            .expect("choose Forethought card");
            apply_run_decision_action(&run, RunDecisionAction::Run(RunAction::ConfirmHandSelect))
                .expect("confirm Forethought")
        } else {
            run
        };
        let pile_len = run.combat.as_ref().expect("combat").piles.draw_pile.len();
        assert_eq!(
            known_keys(&run),
            vec![(pile_len - 1, "Defend_R".to_owned())]
        );
        assert_eq!(
            run.combat.as_ref().expect("combat").piles.draw_pile[0].content_id,
            DEFEND_R_ID
        );
    }

    #[test]
    fn hidden_permutation_of_known_and_unknown_cards_does_not_change_public_bytes() {
        let run = double_headbutt_run();
        let baseline = observation_bytes(&run);
        let combat = run.combat.as_ref().expect("combat");
        let defend_id = combat
            .piles
            .draw_pile
            .iter()
            .find(|card| card.content_id == DEFEND_R_ID)
            .expect("Defend")
            .id;
        let mut permuted = run.clone();
        {
            let combat = permuted.combat.as_mut().expect("combat");
            combat.piles.draw_pile.reverse();
            let Some(index) = combat
                .piles
                .draw_pile
                .iter()
                .position(|card| card.id == defend_id)
            else {
                panic!("permuted pile lost Defend");
            };
            let last = combat.piles.draw_pile.len() - 1;
            combat
                .piles
                .draw_pile
                .swap(index, last.saturating_sub(1).min(index));
        }
        assert_eq!(baseline, observation_bytes(&permuted));

        let mut renumbered = run.clone();
        {
            let combat = renumbered.combat.as_mut().expect("combat");
            let tracked: std::collections::BTreeSet<_> = combat
                .piles
                .draw_pile_knowledge
                .iter_sorted()
                .map(|(_, id)| id)
                .collect();
            for (index, card) in combat.piles.draw_pile.iter_mut().enumerate() {
                if !tracked.contains(&card.id) {
                    card.id = CardId::new(8_000 + index as u64);
                }
            }
        }
        assert_eq!(baseline, observation_bytes(&renumbered));
    }

    #[test]
    fn frozen_eye_overlay_ignores_tracker_and_follows_true_order() {
        let mut run = double_headbutt_run();
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.piles.draw_pile.reverse();
        }
        assert_eq!(
            known_keys(&run),
            vec![(0, "Defend_R".to_owned()), (1, "Bash".to_owned())]
        );
        run.relics.push(Relic::FrozenEye);
        run.combat
            .as_mut()
            .expect("combat")
            .relics
            .push(Relic::FrozenEye);
        let keys = known_keys(&run);
        let true_order = run
            .combat
            .as_ref()
            .expect("combat")
            .piles
            .draw_pile
            .iter()
            .rev()
            .enumerate()
            .map(|(position, card)| {
                let key = sts_core::adapter_internals::content::cards::get_card_definition(
                    card.content_id,
                )
                .expect("definition")
                .key;
                (position, key.to_owned())
            })
            .collect::<Vec<_>>();
        assert_eq!(keys, true_order);
        assert_ne!(
            keys,
            vec![(0, "Defend_R".to_owned()), (1, "Bash".to_owned())]
        );
    }

    #[test]
    fn clone_snapshot_and_rejected_action_preserve_knowledge() {
        let run = double_headbutt_run();
        let cloned = run.clone();
        assert_eq!(observation_bytes(&run), observation_bytes(&cloned));

        let json = serde_json::to_string(&run).expect("snapshot serializes");
        let restored: RunState = serde_json::from_str(&json).expect("snapshot restores");
        restored.validate().expect("snapshot validates");
        assert_eq!(known_keys(&run), known_keys(&restored));

        let rejected = apply_run_decision_action(
            &run,
            RunDecisionAction::Combat(CombatAction::PlayCard {
                card_id: CardId::new(99),
                target: None,
            }),
        );
        assert!(rejected.is_err());
        assert_eq!(known_keys(&run), known_keys(&cloned));
        assert_eq!(
            run.combat
                .as_ref()
                .expect("combat")
                .piles
                .draw_pile_knowledge,
            cloned
                .combat
                .as_ref()
                .expect("combat")
                .piles
                .draw_pile_knowledge
        );
    }

    #[test]
    fn observation_does_not_consume_rng() {
        let run = double_headbutt_run();
        let combat = run.combat.as_ref().expect("combat");
        let before = (
            combat.rng.shuffle_rng.counter(),
            combat.rng.card_random_rng.counter(),
            combat.rng.monster_rng.counter(),
            combat.rng.monster_hp_rng.counter(),
        );
        let _ = observation(&run);
        let combat = run.combat.as_ref().expect("combat");
        let after = (
            combat.rng.shuffle_rng.counter(),
            combat.rng.card_random_rng.counter(),
            combat.rng.monster_rng.counter(),
            combat.rng.monster_hp_rng.counter(),
        );
        assert_eq!(before, after);
    }

    #[test]
    fn duplicate_public_cards_remain_a_membership_subset() {
        let mut run = RunState::combat_fixture();
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 1;
            combat.piles.hand = vec![CardInstance::new(CardId::new(1), HEADBUTT_ID)];
            combat.piles.draw_pile = vec![CardInstance::new(CardId::new(10), DEFEND_R_ID)];
            combat.piles.discard_pile = vec![
                CardInstance::new(CardId::new(20), DEFEND_R_ID),
                CardInstance::new(CardId::new(21), DEFEND_R_ID),
            ];
            combat.piles.draw_pile_knowledge = Default::default();
        }
        let run = play_headbutt(run, 1, 1);
        assert_eq!(known_keys(&run), vec![(0, "Defend_R".to_owned())]);
        let defend_count = observation(&run)
            .draw_pile
            .cards
            .iter()
            .filter(|card| card.content_key == "Defend_R")
            .count();
        assert_eq!(defend_count, 2);
    }

    #[test]
    fn toolbox_first_screen_does_not_expose_parked_opening_draw() {
        let run = RunState::combat_fixture_with_relics(vec![Relic::Toolbox]);
        let combat = run.combat.as_ref().expect("combat");
        assert!(combat.piles.hand.is_empty());
        assert!(matches!(
            combat.decision,
            Some(CombatDecisionState::ToolboxCardReward { .. })
        ));
        assert!(known_keys(&run).is_empty());
        assert!(!observation(&run).draw_pile.cards.is_empty());
    }

    #[test]
    fn distilled_chaos_interrupt_does_not_reveal_unplayed_tops() {
        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::DistilledChaos];
        run.empty_potion_slots = vec![1, 2];
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 3;
            // DualWieldAction auto-copies a singleton eligible target. Keep
            // two attacks so this fixture actually exercises a selector pause.
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), STRIKE_R_ID),
                CardInstance::new(CardId::new(2), DEFEND_R_ID),
                CardInstance::new(CardId::new(3), ANGER_ID),
            ];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(101), WILD_STRIKE_ID),
                CardInstance::new(CardId::new(102), ANGER_ID),
                CardInstance::new(CardId::new(103), DUAL_WIELD_ID),
            ];
            combat.piles.discard_pile.clear();
            combat.piles.draw_pile_knowledge = Default::default();
        }
        let run = apply_run_decision_action(
            &run,
            RunDecisionAction::Run(RunAction::UsePotion {
                slot: 0,
                target: None,
            }),
        )
        .expect("Distilled Chaos pauses at Dual Wield");
        assert!(matches!(
            run.combat.as_ref().expect("combat").decision,
            Some(CombatDecisionState::HandSelect { .. })
        ));
        // All three PlayTop actions extract before the card lane runs.
        // Unplayed siblings stay privately held in limbo, not restored into
        // the draw pile or exposed as draw-pile identities/order.
        let combat = run.combat.as_ref().expect("combat");
        for id in [CardId::new(101), CardId::new(102)] {
            assert!(combat.piles.limbo.iter().any(|card| card.id == id));
        }
        assert!(observation(&run).draw_pile.cards.is_empty());
        assert!(
            known_keys(&run).is_empty(),
            "unplayed Distilled Chaos tops must not become known_positions: {:?}",
            known_keys(&run)
        );
    }

    #[test]
    fn distilled_chaos_interrupt_does_not_leave_stale_headbutt_positions() {
        let mut run = RunState::combat_fixture();
        run.potions = vec![Potion::DistilledChaos];
        run.empty_potion_slots = vec![1, 2];
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 2;
            // Retain two eligible attacks after Headbutt leaves the hand so
            // Dual Wield still opens the pause whose hidden piles we inspect.
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), HEADBUTT_ID),
                CardInstance::new(CardId::new(2), STRIKE_R_ID),
                CardInstance::new(CardId::new(3), ANGER_ID),
            ];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(101), WILD_STRIKE_ID),
                CardInstance::new(CardId::new(102), ANGER_ID),
                CardInstance::new(CardId::new(103), DUAL_WIELD_ID),
            ];
            combat.piles.discard_pile = vec![CardInstance::new(CardId::new(20), BASH_ID)];
            combat.piles.draw_pile_knowledge = Default::default();
        }
        let target = run.combat.as_ref().expect("combat").monsters[0].id;
        let run = apply_run_decision_action(
            &run,
            RunDecisionAction::Combat(CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: Some(target),
            }),
        )
        .expect("singleton Headbutt auto-places Bash");
        assert_eq!(known_keys(&run), vec![(0, "Bash".to_owned())]);
        let run = apply_run_decision_action(
            &run,
            RunDecisionAction::Run(RunAction::UsePotion {
                slot: 0,
                target: None,
            }),
        )
        .expect("Distilled Chaos pauses after Headbutt");
        assert!(matches!(
            run.combat.as_ref().expect("combat").decision,
            Some(CombatDecisionState::HandSelect { .. })
        ));
        assert!(
            known_keys(&run).is_empty(),
            "interrupt restore must not keep shifted or newly revealed tops: {:?}",
            known_keys(&run)
        );
    }

    #[test]
    fn violence_duplicate_attacks_do_not_branch_on_private_instance_choice() {
        let mut left = RunState::combat_fixture();
        {
            let combat = left.combat.as_mut().expect("combat");
            combat.player.energy = 2;
            combat.piles.hand = vec![
                CardInstance::new(CardId::new(1), HEADBUTT_ID),
                CardInstance::new(CardId::new(2), VIOLENCE_ID),
            ];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(10), STRIKE_R_ID),
                CardInstance::new(CardId::new(11), STRIKE_R_ID),
            ];
            combat.piles.discard_pile = vec![CardInstance::new(CardId::new(20), BASH_ID)];
            combat.piles.draw_pile_knowledge = Default::default();
        }
        let target = left.combat.as_ref().expect("combat").monsters[0].id;
        let left = apply_run_decision_action(
            &left,
            RunDecisionAction::Combat(CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: Some(target),
            }),
        )
        .expect("singleton Headbutt auto-places Bash");
        let mut right = left.clone();
        {
            let combat = right.combat.as_mut().expect("combat");
            combat.piles.draw_pile.reverse();
        }
        assert_eq!(observation_bytes(&left), observation_bytes(&right));
        let left = apply_run_decision_action(
            &left,
            RunDecisionAction::Combat(CombatAction::PlayCard {
                card_id: CardId::new(2),
                target: None,
            }),
        )
        .expect("Violence on original order");
        let right = apply_run_decision_action(
            &right,
            RunDecisionAction::Combat(CombatAction::PlayCard {
                card_id: CardId::new(2),
                target: None,
            }),
        )
        .expect("Violence on reversed order");
        assert_eq!(known_keys(&left), known_keys(&right));
        assert!(known_keys(&left).is_empty());
        assert_eq!(
            observation(&left).draw_pile.cards,
            observation(&right).draw_pile.cards
        );
    }

    #[test]
    fn bronze_orb_stasis_from_draw_invalidates_known_positions() {
        let mut run = RunState::combat_fixture();
        {
            let combat = run.combat.as_mut().expect("combat");
            combat.player.energy = 1;
            combat.piles.hand = vec![CardInstance::new(CardId::new(1), HEADBUTT_ID)];
            combat.piles.draw_pile = vec![
                CardInstance::new(CardId::new(10), STRIKE_R_ID),
                CardInstance::new(CardId::new(11), STRIKE_R_ID),
                CardInstance::new(CardId::new(12), STRIKE_R_ID),
            ];
            combat.piles.discard_pile = vec![CardInstance::new(CardId::new(20), BASH_ID)];
            combat.piles.draw_pile_knowledge = Default::default();
            combat.monsters = vec![monster_state(&BRONZE_ORB_A0, MonsterId::new(1))];
            combat.monsters[0].intent = MonsterIntent::SiphonPlayer {
                strength: 0,
                dexterity: 0,
            };
        }
        let target = run.combat.as_ref().expect("combat").monsters[0].id;
        let run = apply_run_decision_action(
            &run,
            RunDecisionAction::Combat(CombatAction::PlayCard {
                card_id: CardId::new(1),
                target: Some(target),
            }),
        )
        .expect("singleton Headbutt auto-places Bash");
        assert_eq!(known_keys(&run), vec![(0, "Bash".to_owned())]);
        let run = apply_run_decision_action(&run, RunDecisionAction::Combat(CombatAction::EndTurn))
            .expect("Bronze Orb Stasis resolves on EndTurn");
        let combat = run.combat.as_ref().expect("combat");
        assert!(combat.monsters[0].stasis_card.is_some());
        let stasis_key = observation(&run).monsters[0]
            .stasis_card
            .as_ref()
            .expect("public stasis card")
            .content_key
            .clone();
        assert!(
            known_keys(&run).iter().all(|(_, key)| key != &stasis_key),
            "stasis card must not remain a known draw position: {:?}",
            known_keys(&run)
        );
    }
}
