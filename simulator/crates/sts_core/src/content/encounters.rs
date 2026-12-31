use crate::{
    map::TargetMapAct,
    rng::{JavaRng, StsRng},
    SimError, SimResult,
};
use serde::{Deserialize, Serialize};

/// Profile-scoped boss discovery inputs used by the target's boss-list setup.
///
/// An unseen boss is selected before the seeded shuffle is considered, so a
/// seed alone is not sufficient to reconstruct boss identity on every profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BossUnlockState {
    pub guardian_seen: bool,
    pub hexaghost_seen: bool,
    pub slime_boss_seen: bool,
    pub champ_seen: bool,
    pub automaton_seen: bool,
    pub collector_seen: bool,
    pub awakened_one_seen: bool,
    pub donu_deca_seen: bool,
    pub time_eater_seen: bool,
}

impl Default for BossUnlockState {
    fn default() -> Self {
        Self {
            guardian_seen: true,
            hexaghost_seen: true,
            slime_boss_seen: true,
            champ_seen: true,
            automaton_seen: true,
            collector_seen: true,
            awakened_one_seen: true,
            donu_deca_seen: true,
            time_eater_seen: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Act1Boss {
    #[default]
    Hexaghost,
    SlimeBoss,
    Guardian,
}

impl Act1Boss {
    #[must_use]
    pub fn from_trace_name(name: &str) -> Option<Self> {
        match name {
            "Hexaghost" => Some(Self::Hexaghost),
            "Slime Boss" | "SlimeBoss" => Some(Self::SlimeBoss),
            "The Guardian" | "TheGuardian" | "Guardian" => Some(Self::Guardian),
            _ => None,
        }
    }

    #[must_use]
    pub const fn trace_name(self) -> &'static str {
        match self {
            Self::Hexaghost => "Hexaghost",
            Self::SlimeBoss => "Slime Boss",
            Self::Guardian => "The Guardian",
        }
    }

    pub(crate) fn is_default(value: &Self) -> bool {
        *value == Self::Hexaghost
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Act3Boss {
    #[default]
    AwakenedOne,
    TimeEater,
    DonuAndDeca,
}

impl Act3Boss {
    #[must_use]
    pub fn from_trace_name(name: &str) -> Option<Self> {
        match name {
            "Awakened One" | "AwakenedOne" => Some(Self::AwakenedOne),
            "Time Eater" | "TimeEater" => Some(Self::TimeEater),
            "Donu and Deca" | "DonuAndDeca" => Some(Self::DonuAndDeca),
            _ => None,
        }
    }

    #[must_use]
    pub const fn trace_name(self) -> &'static str {
        match self {
            Self::AwakenedOne => "Awakened One",
            Self::TimeEater => "Time Eater",
            Self::DonuAndDeca => "Donu and Deca",
        }
    }

    pub(crate) fn is_default(value: &Self) -> bool {
        *value == Self::AwakenedOne
    }
}

pub const EXORDIUM_WEAK_ENCOUNTERS: [(&str, f32); 4] = [
    ("Cultist", 2.0),
    ("Jaw Worm", 2.0),
    ("2 Louse", 2.0),
    ("Small Slimes", 2.0),
];

pub const EXORDIUM_STRONG_ENCOUNTERS: [(&str, f32); 10] = [
    ("Blue Slaver", 2.0),
    ("Gremlin Gang", 1.0),
    ("Looter", 2.0),
    ("Large Slime", 2.0),
    ("Lots of Slimes", 1.0),
    ("Exordium Thugs", 1.5),
    ("Exordium Wildlife", 1.5),
    ("Red Slaver", 1.0),
    ("3 Louse", 2.0),
    ("2 Fungi Beasts", 2.0),
];

pub const EXORDIUM_ELITE_ENCOUNTERS: [(&str, f32); 3] =
    [("GremlinNob", 1.0), ("Lagavulin", 1.0), ("3 Sentries", 1.0)];

pub const CITY_WEAK_ENCOUNTERS: [(&str, f32); 5] = [
    ("Spheric Guardian", 2.0),
    ("Chosen", 2.0),
    ("Shell Parasite", 2.0),
    ("3 Byrds", 2.0),
    ("2 Thieves", 2.0),
];

pub const CITY_STRONG_ENCOUNTERS: [(&str, f32); 8] = [
    ("Chosen and Byrds", 2.0),
    ("Sentry and Sphere", 2.0),
    ("Snake Plant", 6.0),
    ("Snecko", 4.0),
    ("Centurion and Healer", 6.0),
    ("Cultist and Chosen", 3.0),
    ("3 Cultists", 3.0),
    ("Shelled Parasite and Fungi", 3.0),
];

pub const CITY_ELITE_ENCOUNTERS: [(&str, f32); 3] = [
    ("Gremlin Leader", 1.0),
    ("Slavers", 1.0),
    ("Book of Stabbing", 1.0),
];

pub const BEYOND_WEAK_ENCOUNTERS: [(&str, f32); 3] =
    [("3 Darklings", 2.0), ("Orb Walker", 2.0), ("3 Shapes", 2.0)];

pub const BEYOND_STRONG_ENCOUNTERS: [(&str, f32); 8] = [
    ("Spire Growth", 1.0),
    ("Transient", 1.0),
    ("4 Shapes", 1.0),
    ("Maw", 1.0),
    ("Sphere and 2 Shapes", 1.0),
    ("Jaw Worm Horde", 1.0),
    ("3 Darklings", 1.0),
    ("Writhing Mass", 1.0),
];

pub const BEYOND_ELITE_ENCOUNTERS: [(&str, f32); 3] =
    [("Giant Head", 2.0), ("Nemesis", 2.0), ("Reptomancer", 2.0)];

#[must_use]
pub fn generate_exordium_normal_encounters(seed: i64) -> Vec<String> {
    let mut rng = StsRng::new(seed);
    let mut encounters = generate_exordium_weak_encounters_with_rng(&mut rng, 3)
        .expect("static Exordium weak encounter pool is valid");
    append_exordium_strong_encounters_with_rng(&mut rng, &mut encounters, 12)
        .expect("static Exordium strong encounter pool is valid");
    encounters
}

#[must_use]
pub fn generate_exordium_elite_encounters(seed: i64) -> Vec<String> {
    let mut rng = StsRng::new(seed);
    let mut normal_encounters = generate_exordium_weak_encounters_with_rng(&mut rng, 3)
        .expect("static Exordium weak encounter pool is valid");
    append_exordium_strong_encounters_with_rng(&mut rng, &mut normal_encounters, 12)
        .expect("static Exordium strong encounter pool is valid");
    generate_exordium_elite_encounters_with_rng(&mut rng, 10)
        .expect("static Exordium elite encounter pool is valid")
}

#[must_use]
pub fn target_exordium_act_one_boss(seed: i64) -> String {
    target_exordium_act_one_boss_kind(seed)
        .expect("static Exordium encounter pools are valid")
        .trace_name()
        .to_owned()
}

#[must_use]
pub fn target_exordium_act_one_boss_with_unlocks(seed: i64, unlocks: BossUnlockState) -> String {
    target_exordium_act_one_boss_kind_with_unlocks(seed, unlocks)
        .expect("static Exordium encounter pools are valid")
        .trace_name()
        .to_owned()
}

pub fn target_exordium_act_one_boss_kind(seed: i64) -> SimResult<Act1Boss> {
    target_exordium_act_one_boss_kind_with_unlocks(seed, BossUnlockState::default())
}

pub fn target_exordium_act_one_boss_kind_with_unlocks(
    seed: i64,
    unlocks: BossUnlockState,
) -> SimResult<Act1Boss> {
    if !unlocks.guardian_seen {
        return Ok(Act1Boss::Guardian);
    }
    if !unlocks.hexaghost_seen {
        return Ok(Act1Boss::Hexaghost);
    }
    if !unlocks.slime_boss_seen {
        return Ok(Act1Boss::SlimeBoss);
    }
    let mut rng = StsRng::new(seed);
    let mut normal_encounters = generate_exordium_weak_encounters_with_rng(&mut rng, 3)?;
    append_exordium_strong_encounters_with_rng(&mut rng, &mut normal_encounters, 12)?;
    let _elite_encounters = generate_exordium_elite_encounters_with_rng(&mut rng, 10)?;
    let mut bosses = [Act1Boss::Guardian, Act1Boss::Hexaghost, Act1Boss::SlimeBoss];
    JavaRng::new(rng.random_long()).collections_shuffle(&mut bosses);
    Ok(bosses[0])
}

#[must_use]
pub fn target_city_act_two_boss(seed: i64) -> String {
    try_target_city_act_two_boss(seed).expect("static City encounter pools are valid")
}

#[must_use]
pub fn target_city_act_two_boss_with_unlocks(seed: i64, unlocks: BossUnlockState) -> String {
    try_target_city_act_two_boss_with_unlocks(seed, unlocks)
        .expect("static City encounter pools are valid")
}

pub fn try_target_city_act_two_boss(seed: i64) -> SimResult<String> {
    try_target_city_act_two_boss_with_unlocks(seed, BossUnlockState::default())
}

pub fn try_target_city_act_two_boss_with_unlocks(
    seed: i64,
    unlocks: BossUnlockState,
) -> SimResult<String> {
    if !unlocks.champ_seen {
        return Ok("Champ".to_owned());
    }
    if !unlocks.automaton_seen {
        return Ok("Automaton".to_owned());
    }
    if !unlocks.collector_seen {
        return Ok("Collector".to_owned());
    }
    let mut rng = StsRng::new(seed);
    advance_exordium_content_generation_rng(&mut rng)?;
    let mut normal_encounters = generate_city_weak_encounters_with_rng(&mut rng, 2)?;
    append_city_strong_encounters_with_rng(&mut rng, &mut normal_encounters, 12)?;
    let _elite_encounters = generate_city_elite_encounters_with_rng(&mut rng, 10)?;
    let mut bosses = ["Automaton", "Collector", "Champ"];
    JavaRng::new(rng.random_long()).collections_shuffle(&mut bosses);
    Ok(bosses[0].to_owned())
}

#[must_use]
pub fn target_beyond_act_three_boss(seed: i64) -> String {
    target_beyond_act_three_boss_kind(seed)
        .expect("static Beyond encounter pools are valid")
        .trace_name()
        .to_owned()
}

#[must_use]
pub fn target_beyond_act_three_boss_with_unlocks(seed: i64, unlocks: BossUnlockState) -> String {
    target_beyond_act_three_boss_kind_with_unlocks(seed, unlocks)
        .expect("static Beyond encounter pools are valid")
        .trace_name()
        .to_owned()
}

pub fn target_beyond_act_three_boss_kind(seed: i64) -> SimResult<Act3Boss> {
    target_beyond_act_three_boss_kind_with_unlocks(seed, BossUnlockState::default())
}

pub fn target_beyond_act_three_boss_kind_with_unlocks(
    seed: i64,
    unlocks: BossUnlockState,
) -> SimResult<Act3Boss> {
    target_beyond_act_three_bosses_with_unlocks(seed, unlocks).map(|(first, _)| first)
}

/// Returns `(first_boss, second_boss)` matching `TheBeyond.initializeBoss()`.
///
/// When any Act 3 boss is unseen, vanilla pushes that same boss twice
/// (`bossList.size() == 2`), so after Boss #1 `remove(0)` leaves `size() == 1`
/// and `ProceedButton.update()` does NOT trigger `goToDoubleBoss()` — hence
/// `second_boss` is `None`. When all 3 bosses are unlocked, vanilla shuffles
/// all 3 with `new Random(monsterRng.randomLong())` and pushes them, so A20
/// fights `bosses[0]` followed by `bosses[1]`.
pub fn target_beyond_act_three_bosses_with_unlocks(
    seed: i64,
    unlocks: BossUnlockState,
) -> SimResult<(Act3Boss, Option<Act3Boss>)> {
    if !unlocks.awakened_one_seen {
        return Ok((Act3Boss::AwakenedOne, None));
    }
    if !unlocks.donu_deca_seen {
        return Ok((Act3Boss::DonuAndDeca, None));
    }
    if !unlocks.time_eater_seen {
        return Ok((Act3Boss::TimeEater, None));
    }
    let mut rng = StsRng::new(seed);
    advance_exordium_content_generation_rng(&mut rng)?;
    let _ = generate_city_encounter_lists_with_rng(&mut rng)?;
    let mut normal_encounters = generate_beyond_weak_encounters_with_rng(&mut rng, 2)?;
    append_beyond_strong_encounters_with_rng(&mut rng, &mut normal_encounters, 12)?;
    let _elite_encounters = generate_beyond_elite_encounters_with_rng(&mut rng, 10)?;
    let mut bosses = [
        Act3Boss::AwakenedOne,
        Act3Boss::TimeEater,
        Act3Boss::DonuAndDeca,
    ];
    JavaRng::new(rng.random_long()).collections_shuffle(&mut bosses);
    Ok((bosses[0], Some(bosses[1])))
}

#[must_use]
pub fn generate_city_normal_encounters(seed: i64) -> Vec<String> {
    let mut rng = StsRng::new(seed);
    let mut encounters = generate_city_weak_encounters_with_rng(&mut rng, 2)
        .expect("static City weak encounter pool is valid");
    append_city_strong_encounters_with_rng(&mut rng, &mut encounters, 12)
        .expect("static City strong encounter pool is valid");
    encounters
}

#[must_use]
pub fn generate_city_elite_encounters(seed: i64) -> Vec<String> {
    let mut rng = StsRng::new(seed);
    let mut normal_encounters = generate_city_weak_encounters_with_rng(&mut rng, 2)
        .expect("static City weak encounter pool is valid");
    append_city_strong_encounters_with_rng(&mut rng, &mut normal_encounters, 12)
        .expect("static City strong encounter pool is valid");
    generate_city_elite_encounters_with_rng(&mut rng, 10)
        .expect("static City elite encounter pool is valid")
}

#[must_use]
pub fn generate_beyond_normal_encounters(seed: i64) -> Vec<String> {
    let mut rng = StsRng::new(seed);
    advance_exordium_content_generation_rng(&mut rng)
        .expect("static Exordium encounter pools are valid");
    let _ = generate_city_encounter_lists_with_rng(&mut rng)
        .expect("static City encounter pools are valid");
    let (normal, _) = generate_beyond_encounter_lists_with_rng(&mut rng)
        .expect("static Beyond encounter pools are valid");
    normal
}

#[must_use]
pub fn generate_beyond_elite_encounters(seed: i64) -> Vec<String> {
    let mut rng = StsRng::new(seed);
    advance_exordium_content_generation_rng(&mut rng)
        .expect("static Exordium encounter pools are valid");
    let _ = generate_city_encounter_lists_with_rng(&mut rng)
        .expect("static City encounter pools are valid");
    let (_, elite) = generate_beyond_encounter_lists_with_rng(&mut rng)
        .expect("static Beyond encounter pools are valid");
    elite
}

pub fn advance_exordium_content_generation_rng(rng: &mut StsRng) -> SimResult<()> {
    let mut normal_encounters = generate_exordium_weak_encounters_with_rng(rng, 3)?;
    append_exordium_strong_encounters_with_rng(rng, &mut normal_encounters, 12)?;
    let _elite_encounters = generate_exordium_elite_encounters_with_rng(rng, 10)?;
    let _boss_shuffle_seed = rng.random_long();
    Ok(())
}

pub fn generate_city_encounter_lists_with_rng(
    rng: &mut StsRng,
) -> SimResult<(Vec<String>, Vec<String>)> {
    let mut normal_encounters = generate_city_weak_encounters_with_rng(rng, 2)?;
    append_city_strong_encounters_with_rng(rng, &mut normal_encounters, 12)?;
    let elite_encounters = generate_city_elite_encounters_with_rng(rng, 10)?;
    // AbstractDungeon consumes one monster-RNG long to seed the shuffled boss
    // list after constructing each act's encounter lists.  Beyond generation
    // continues from that stream, so omitting the City draw changes Act 3's
    // weak encounter order.
    let _boss_shuffle_seed = rng.random_long();
    Ok((normal_encounters, elite_encounters))
}

pub fn generate_beyond_encounter_lists_with_rng(
    rng: &mut StsRng,
) -> SimResult<(Vec<String>, Vec<String>)> {
    let mut normal_encounters = generate_beyond_weak_encounters_with_rng(rng, 2)?;
    append_beyond_strong_encounters_with_rng(rng, &mut normal_encounters, 12)?;
    let elite_encounters = generate_beyond_elite_encounters_with_rng(rng, 10)?;
    let _boss_shuffle_seed = rng.random_long();
    Ok((normal_encounters, elite_encounters))
}

/// Returns the normal encounter key for the `combat_index`-th Act 1 combat room entered.
/// Target `AbstractDungeon.monsterList` is populated once at run start; normal rooms consume
/// entries sequentially from this list.
#[must_use]
pub fn normal_encounter_key_at_combat_index(seed: i64, combat_index: usize) -> Option<String> {
    generate_exordium_normal_encounters(seed)
        .into_iter()
        .nth(combat_index)
}

/// Returns the normal encounter key for the `combat_index`-th combat room entered in the City.
#[must_use]
pub fn city_normal_encounter_key_at_combat_index(seed: i64, combat_index: usize) -> Option<String> {
    generate_city_normal_encounters(seed)
        .into_iter()
        .nth(combat_index)
}

#[must_use]
pub fn exordium_elite_encounter_key_at_combat_index(
    seed: i64,
    combat_index: usize,
) -> Option<String> {
    generate_exordium_elite_encounters(seed)
        .into_iter()
        .nth(combat_index)
}

#[must_use]
pub fn city_elite_encounter_key_at_combat_index(seed: i64, combat_index: usize) -> Option<String> {
    generate_city_elite_encounters(seed)
        .into_iter()
        .nth(combat_index)
}

#[must_use]
pub fn target_normal_encounter_key_at_combat_index(
    seed: i64,
    act: TargetMapAct,
    combat_index: usize,
) -> Option<String> {
    match act {
        TargetMapAct::Exordium => normal_encounter_key_at_combat_index(seed, combat_index),
        TargetMapAct::City => city_normal_encounter_key_at_combat_index(seed, combat_index),
        TargetMapAct::Beyond => generate_beyond_normal_encounters(seed)
            .into_iter()
            .nth(combat_index),
    }
}

fn generate_exordium_weak_encounters_with_rng(
    rng: &mut StsRng,
    count: usize,
) -> SimResult<Vec<String>> {
    let pool = normalized_monster_weights(&EXORDIUM_WEAK_ENCOUNTERS)?;
    let mut encounters = Vec::with_capacity(count);

    populate_monster_list(&pool, rng, &mut encounters, count)?;
    Ok(encounters)
}

fn generate_city_weak_encounters_with_rng(
    rng: &mut StsRng,
    count: usize,
) -> SimResult<Vec<String>> {
    let pool = normalized_monster_weights(&CITY_WEAK_ENCOUNTERS)?;
    let mut encounters = Vec::with_capacity(count);

    populate_monster_list(&pool, rng, &mut encounters, count)?;
    Ok(encounters)
}

fn generate_beyond_weak_encounters_with_rng(
    rng: &mut StsRng,
    count: usize,
) -> SimResult<Vec<String>> {
    let pool = normalized_monster_weights(&BEYOND_WEAK_ENCOUNTERS)?;
    let mut encounters = Vec::with_capacity(count);

    populate_monster_list(&pool, rng, &mut encounters, count)?;
    Ok(encounters)
}

pub fn append_exordium_strong_encounters_with_rng(
    rng: &mut StsRng,
    encounters: &mut Vec<String>,
    count: usize,
) -> SimResult<()> {
    let pool = normalized_monster_weights(&EXORDIUM_STRONG_ENCOUNTERS)?;
    let exclusions = first_strong_exclusions(encounters.last().map(String::as_str));
    populate_first_strong_enemy(&pool, rng, encounters, &exclusions)?;
    populate_monster_list(&pool, rng, encounters, count)
}

pub fn append_city_strong_encounters_with_rng(
    rng: &mut StsRng,
    encounters: &mut Vec<String>,
    count: usize,
) -> SimResult<()> {
    let pool = normalized_monster_weights(&CITY_STRONG_ENCOUNTERS)?;
    let exclusions = city_first_strong_exclusions(encounters.last().map(String::as_str));
    populate_first_strong_enemy(&pool, rng, encounters, &exclusions)?;
    populate_monster_list(&pool, rng, encounters, count)
}

pub fn append_beyond_strong_encounters_with_rng(
    rng: &mut StsRng,
    encounters: &mut Vec<String>,
    count: usize,
) -> SimResult<()> {
    let pool = normalized_monster_weights(&BEYOND_STRONG_ENCOUNTERS)?;
    let exclusions = beyond_first_strong_exclusions(encounters.last().map(String::as_str));
    populate_first_strong_enemy(&pool, rng, encounters, &exclusions)?;
    populate_monster_list(&pool, rng, encounters, count)
}

pub fn generate_exordium_elite_encounters_with_rng(
    rng: &mut StsRng,
    count: usize,
) -> SimResult<Vec<String>> {
    let pool = normalized_monster_weights(&EXORDIUM_ELITE_ENCOUNTERS)?;
    let mut encounters = Vec::with_capacity(count);

    populate_elite_monster_list(&pool, rng, &mut encounters, count)?;
    Ok(encounters)
}

pub fn generate_city_elite_encounters_with_rng(
    rng: &mut StsRng,
    count: usize,
) -> SimResult<Vec<String>> {
    let pool = normalized_monster_weights(&CITY_ELITE_ENCOUNTERS)?;
    let mut encounters = Vec::with_capacity(count);

    populate_elite_monster_list(&pool, rng, &mut encounters, count)?;
    Ok(encounters)
}

pub fn generate_beyond_elite_encounters_with_rng(
    rng: &mut StsRng,
    count: usize,
) -> SimResult<Vec<String>> {
    let pool = normalized_monster_weights(&BEYOND_ELITE_ENCOUNTERS)?;
    let mut encounters = Vec::with_capacity(count);

    populate_elite_monster_list(&pool, rng, &mut encounters, count)?;
    Ok(encounters)
}

fn populate_monster_list(
    pool: &[(&str, f32)],
    rng: &mut StsRng,
    encounters: &mut Vec<String>,
    count: usize,
) -> SimResult<()> {
    let target_len = encounters.len() + count;
    while encounters.len() < target_len {
        let candidate = roll_monster_info(pool, rng.random_float())?;
        if encounters.last().is_some_and(|last| last == candidate)
            || encounters
                .len()
                .checked_sub(2)
                .and_then(|index| encounters.get(index))
                .is_some_and(|two_back| two_back == candidate)
        {
            continue;
        }
        encounters.push(candidate.to_owned());
    }
    Ok(())
}

fn populate_elite_monster_list(
    pool: &[(&str, f32)],
    rng: &mut StsRng,
    encounters: &mut Vec<String>,
    count: usize,
) -> SimResult<()> {
    let target_len = encounters.len() + count;
    while encounters.len() < target_len {
        let candidate = roll_monster_info(pool, rng.random_float())?;
        if encounters.last().is_some_and(|last| last == candidate) {
            continue;
        }
        encounters.push(candidate.to_owned());
    }
    Ok(())
}

fn populate_first_strong_enemy(
    pool: &[(&str, f32)],
    rng: &mut StsRng,
    encounters: &mut Vec<String>,
    exclusions: &[&str],
) -> SimResult<()> {
    loop {
        let candidate = roll_monster_info(pool, rng.random_float())?;
        if !exclusions.contains(&candidate) {
            encounters.push(candidate.to_owned());
            return Ok(());
        }
    }
}

fn first_strong_exclusions(last_weak: Option<&str>) -> Vec<&'static str> {
    match last_weak {
        Some("Looter") => vec!["Exordium Thugs"],
        Some("Blue Slaver") => vec!["Red Slaver", "Exordium Thugs"],
        Some("2 Louse") => vec!["3 Louse"],
        Some("Small Slimes") => vec!["Large Slime", "Lots of Slimes"],
        _ => Vec::new(),
    }
}

fn city_first_strong_exclusions(last_weak: Option<&str>) -> Vec<&'static str> {
    match last_weak {
        Some("Spheric Guardian") => vec!["Sentry and Sphere"],
        Some("3 Byrds") => vec!["Chosen and Byrds"],
        Some("Chosen") => vec!["Chosen and Byrds", "Cultist and Chosen"],
        _ => Vec::new(),
    }
}

fn beyond_first_strong_exclusions(last_weak: Option<&str>) -> Vec<&'static str> {
    match last_weak {
        Some("3 Darklings") => vec!["3 Darklings"],
        Some("Orb Walker") => vec!["Orb Walker"],
        Some("3 Shapes") => vec!["4 Shapes"],
        _ => Vec::new(),
    }
}

fn normalized_monster_weights(
    entries: &[(&'static str, f32)],
) -> SimResult<Vec<(&'static str, f32)>> {
    if entries.is_empty()
        || entries
            .iter()
            .any(|(name, weight)| name.is_empty() || !weight.is_finite() || *weight <= 0.0)
    {
        return Err(SimError::InvalidState(
            "encounter pool entries must have names and positive finite weights",
        ));
    }
    let mut entries = entries.to_vec();
    entries.sort_by(|(_, left_weight), (_, right_weight)| left_weight.total_cmp(right_weight));
    let total: f32 = entries.iter().map(|(_, weight)| *weight).sum();
    if !total.is_finite() || total <= 0.0 {
        return Err(SimError::InvalidState(
            "encounter pool total weight is invalid",
        ));
    }
    Ok(entries
        .iter()
        .map(|(name, weight)| (*name, *weight / total))
        .collect())
}

fn roll_monster_info<'a>(entries: &'a [(&'a str, f32)], roll: f32) -> SimResult<&'a str> {
    if !roll.is_finite() || !(0.0..1.0).contains(&roll) {
        return Err(SimError::InvalidState(
            "encounter roll must be finite and within [0, 1)",
        ));
    }
    let mut cumulative = 0.0;
    for (name, weight) in entries {
        cumulative += *weight;
        if roll < cumulative {
            return Ok(name);
        }
    }
    Err(SimError::InvalidState(
        "normalized encounter pool does not cover roll",
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        generate_beyond_normal_encounters, normalized_monster_weights, roll_monster_info,
        target_beyond_act_three_boss, target_beyond_act_three_boss_kind_with_unlocks,
        target_beyond_act_three_boss_with_unlocks, target_beyond_act_three_bosses_with_unlocks,
        target_city_act_two_boss, target_city_act_two_boss_with_unlocks,
        target_exordium_act_one_boss, target_exordium_act_one_boss_kind_with_unlocks,
        target_exordium_act_one_boss_with_unlocks, Act1Boss, Act3Boss, BossUnlockState,
        BEYOND_ELITE_ENCOUNTERS, BEYOND_STRONG_ENCOUNTERS, BEYOND_WEAK_ENCOUNTERS,
        CITY_ELITE_ENCOUNTERS, CITY_STRONG_ENCOUNTERS, CITY_WEAK_ENCOUNTERS,
        EXORDIUM_ELITE_ENCOUNTERS, EXORDIUM_STRONG_ENCOUNTERS, EXORDIUM_WEAK_ENCOUNTERS,
    };

    #[test]
    fn unseen_bosses_precede_seeded_boss_shuffle_in_target_order() {
        let unlocks = BossUnlockState {
            guardian_seen: false,
            hexaghost_seen: false,
            ..BossUnlockState::default()
        };
        assert_eq!(
            target_exordium_act_one_boss_with_unlocks(1, unlocks),
            "The Guardian"
        );
        assert_eq!(
            target_exordium_act_one_boss_kind_with_unlocks(1, unlocks),
            Ok(Act1Boss::Guardian)
        );

        let unlocks = BossUnlockState {
            champ_seen: false,
            automaton_seen: false,
            ..BossUnlockState::default()
        };
        assert_eq!(target_city_act_two_boss_with_unlocks(1, unlocks), "Champ");

        let unlocks = BossUnlockState {
            awakened_one_seen: false,
            donu_deca_seen: false,
            ..BossUnlockState::default()
        };
        assert_eq!(
            target_beyond_act_three_boss_with_unlocks(1, unlocks),
            "Awakened One"
        );
        assert_eq!(
            target_beyond_act_three_boss_kind_with_unlocks(1, unlocks),
            Ok(Act3Boss::AwakenedOne)
        );
        assert_eq!(
            target_beyond_act_three_bosses_with_unlocks(1, unlocks),
            Ok((Act3Boss::AwakenedOne, None)),
            "incomplete unlocks push the unseen boss twice, failing ProceedButton's size==2 check"
        );
        let (first, second) =
            target_beyond_act_three_bosses_with_unlocks(7, BossUnlockState::default())
                .expect("all-unlocked Act 3 bosses");
        let second = second.expect("all-unlocked A20 must schedule a second Act 3 boss");
        assert_ne!(first, second);
        assert_eq!(
            target_beyond_act_three_boss_kind_with_unlocks(7, BossUnlockState::default()),
            Ok(first)
        );
    }

    #[test]
    fn malformed_encounter_pools_and_rolls_fail_closed() {
        assert_eq!(
            normalized_monster_weights(&[]),
            Err(crate::SimError::InvalidState(
                "encounter pool entries must have names and positive finite weights"
            ))
        );
        assert_eq!(
            normalized_monster_weights(&[("Cultist", 0.0)]),
            Err(crate::SimError::InvalidState(
                "encounter pool entries must have names and positive finite weights"
            ))
        );
        assert_eq!(
            roll_monster_info(&[("Cultist", 1.0)], 1.0),
            Err(crate::SimError::InvalidState(
                "encounter roll must be finite and within [0, 1)"
            ))
        );
        assert_eq!(
            roll_monster_info(&[("Cultist", 0.25)], 0.5),
            Err(crate::SimError::InvalidState(
                "normalized encounter pool does not cover roll"
            ))
        );
    }

    #[test]
    fn every_static_encounter_pool_covers_the_largest_target_float_roll() {
        let pools: &[&[(&str, f32)]] = &[
            &EXORDIUM_WEAK_ENCOUNTERS,
            &EXORDIUM_STRONG_ENCOUNTERS,
            &EXORDIUM_ELITE_ENCOUNTERS,
            &CITY_WEAK_ENCOUNTERS,
            &CITY_STRONG_ENCOUNTERS,
            &CITY_ELITE_ENCOUNTERS,
            &BEYOND_WEAK_ENCOUNTERS,
            &BEYOND_STRONG_ENCOUNTERS,
            &BEYOND_ELITE_ENCOUNTERS,
        ];
        let largest_roll_below_one = f32::from_bits(1.0_f32.to_bits() - 1);

        for entries in pools {
            let normalized = normalized_monster_weights(entries).expect("valid static pool");
            roll_monster_info(&normalized, largest_roll_below_one)
                .expect("normalized static pool covers every target roll");
        }
    }

    #[test]
    fn observed_boss_name_parsing_rejects_unknown_content() {
        assert_eq!(Act1Boss::from_trace_name("unknown act 1 boss"), None);
        assert_eq!(Act3Boss::from_trace_name("unknown act 3 boss"), None);
    }

    #[test]
    fn all_seen_profile_preserves_seed_only_boss_projection() {
        let unlocks = BossUnlockState::default();
        assert_eq!(
            target_exordium_act_one_boss_with_unlocks(1, unlocks),
            target_exordium_act_one_boss(1)
        );
        assert_eq!(
            target_city_act_two_boss_with_unlocks(1, unlocks),
            target_city_act_two_boss(1)
        );
        assert_eq!(
            target_beyond_act_three_boss_with_unlocks(1, unlocks),
            target_beyond_act_three_boss(1)
        );
    }

    #[test]
    fn city_boss_shuffle_advances_past_exordium_content_generation() {
        // AbstractDungeon constructs each act with the same monsterRng stream:
        // generateMonsters(), then initializeBoss(). Act 2 boss projection must
        // therefore advance past Act 1's generated encounters and boss shuffle.
        assert_eq!(target_city_act_two_boss(1_435_099_163_226), "Automaton");
    }

    #[test]
    fn city_boss_shuffle_is_consumed_before_beyond_encounters() {
        // 3GW8RTQXR02YY reaches Act 3 with Orb Walker as its first normal
        // encounter. Without the City boss-list shuffle draw this is Darklings.
        assert_eq!(
            generate_beyond_normal_encounters(-6_678_090_140_565_691_103)
                .first()
                .map(String::as_str),
            Some("Orb Walker")
        );
    }
}
