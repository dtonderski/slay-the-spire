//! Frozen v3 combat vocabularies + dynamic fair-catalog macro vocabularies.

use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;
use sts_env::{
    fair_content_catalog, FairIntentCategory, FairSelectionKind, PublicChoice, SlimeSize,
};

use crate::crypto_rng::blake2b_8_u64_le;

pub const N_CARDS: usize = 339;
pub const N_MONSTERS: usize = 62;
pub const N_RELICS: usize = 157;
pub const N_POWERS: usize = 76;
pub const N_INTENTS: usize = 15; // 0 = hidden, 1 = none, 2..=14 = category
pub const N_SLIME_SIZES: usize = 4; // 0 = None, 1 = Small, 2 = Medium, 3 = Large

pub const PLAY_CODE: i64 = 0;
pub const END_TURN_CODE: i64 = 1;
pub const USE_POTION_CODE: i64 = 36;
pub const DISCARD_POTION_CODE: i64 = 37;
pub const TOGGLE_CODE: i64 = 38;
pub const CHOOSE_OPT_CODE: i64 = 39;
pub const CONFIRM_CODE: i64 = 40;
pub const CONFIRM_NO_RET_CODE: i64 = 41;
pub const SKIP_SEL_CODE: i64 = 42;

pub static CARD_KEYS: [&str; N_CARDS] = [
    "AFTER_IMAGE",
    "APOTHEOSIS",
    "APOTHEOSIS+",
    "Anger",
    "Anger+",
    "Apparition",
    "Apparition+",
    "Armaments",
    "Armaments+",
    "Ascenders Bane",
    "BACKFLIP",
    "BANDAGE_UP",
    "BANDAGE_UP+",
    "BANE",
    "BARRICADE",
    "BARRICADE+",
    "BEAM_CELL",
    "BERSERK",
    "BERSERK+",
    "BIASED_COGNITION",
    "BLASPHEMY",
    "BLASPHEMY+",
    "BLIND",
    "BLIND+",
    "BLOOD_FOR_BLOOD",
    "BLOOD_FOR_BLOOD+",
    "BLUDGEON",
    "BLUDGEON+",
    "BODY_SLAM",
    "BODY_SLAM+",
    "BOOT_SEQUENCE",
    "BOWLING_BASH",
    "BRUTALITY",
    "BRUTALITY+",
    "Bash",
    "Bash+",
    "Battle Trance",
    "Battle Trance+",
    "Bite",
    "Bite+",
    "Bloodletting",
    "Bloodletting+",
    "Burn",
    "Burning Pact",
    "Burning Pact+",
    "CALTROPS",
    "CAPACITOR",
    "CARNAGE",
    "CARNAGE+",
    "CHARGE_BATTERY",
    "CHRYSALIS",
    "CHRYSALIS+",
    "CLASH",
    "CLASH+",
    "CLOAK_AND_DAGGER",
    "CLOTHESLINE",
    "CLOTHESLINE+",
    "COMBUST",
    "COMBUST+",
    "COMPILE_DRIVER",
    "CONCLUDE",
    "COOLHEADED",
    "CORRUPTION",
    "CORRUPTION+",
    "CREATIVE_AI",
    "CRESCENDO",
    "CRIPPLING_CLOUD",
    "CRUSH_JOINTS",
    "Cleave",
    "Cleave+",
    "Clumsy",
    "CurseOfTheBell",
    "DAGGER_SPRAY",
    "DARKNESS",
    "DARK_SHACKLES",
    "DARK_SHACKLES+",
    "DEADLY_POISON",
    "DEEP_BREATH",
    "DEEP_BREATH+",
    "DISARM",
    "DISARM+",
    "DISCOVERY",
    "DISCOVERY+",
    "DOPPELGANGER",
    "DOUBLE_TAP",
    "DOUBLE_TAP+",
    "DROPKICK",
    "DROPKICK+",
    "Dark Embrace",
    "Dark Embrace+",
    "Dazed",
    "Decay",
    "Defend_R",
    "Defend_R+",
    "Demon Form",
    "Demon Form+",
    "Doubt",
    "Dramatic Entrance",
    "Dramatic Entrance+",
    "Dual Wield",
    "Dual Wield+",
    "EMPTY_BODY",
    "EMPTY_MIND",
    "ENLIGHTENMENT",
    "ENLIGHTENMENT+",
    "ENTRENCH",
    "ENTRENCH+",
    "EQUILIBRIUM",
    "EVALUATE",
    "EVISCERATE",
    "EVOLVE",
    "EVOLVE+",
    "EXHUME",
    "EXHUME+",
    "Ethereal_Strike",
    "FASTING",
    "FEAR_NO_EVIL",
    "FEED",
    "FEED+",
    "FIEND_FIRE",
    "FIEND_FIRE+",
    "FINESSE",
    "FINESSE+",
    "FIRE_BREATHING",
    "FIRE_BREATHING+",
    "FLAME_BARRIER",
    "FLAME_BARRIER+",
    "FLURRY_OF_BLOWS",
    "FLYING_SLEEVES",
    "FOLLOW_UP",
    "FORETHOUGHT",
    "FORETHOUGHT+",
    "Feel No Pain",
    "Feel No Pain+",
    "Flash of Steel",
    "Flash of Steel+",
    "Flex",
    "Flex+",
    "GHOSTLY_ARMOR",
    "GHOSTLY_ARMOR+",
    "GOOD_INSTINCTS",
    "GOOD_INSTINCTS+",
    "GO_FOR_THE_EYES",
    "HALT",
    "HAND_OF_GREED",
    "HAND_OF_GREED+",
    "HEAVY_BLADE",
    "HEAVY_BLADE+",
    "HOLOGRAM",
    "Havoc",
    "Havoc+",
    "Headbutt",
    "Headbutt+",
    "Hemokinesis",
    "Hemokinesis+",
    "IMPATIENCE",
    "IMPATIENCE+",
    "IMPERVIOUS",
    "IMPERVIOUS+",
    "INFERNAL_BLADE",
    "INFERNAL_BLADE+",
    "INSIGHT",
    "INTIMIDATE",
    "INTIMIDATE+",
    "IRON_WAVE",
    "IRON_WAVE+",
    "Immolate",
    "Immolate+",
    "Inflame",
    "Inflame+",
    "Injury",
    "J.A.X.",
    "J.A.X.+",
    "JACK_OF_ALL_TRADES",
    "JACK_OF_ALL_TRADES+",
    "JUDGEMENT",
    "JUGGERNAUT",
    "JUGGERNAUT+",
    "JUST_LUCKY",
    "LEAP",
    "LEG_SWEEP",
    "LESSON_LEARNED",
    "LIKE_WATER",
    "Limit Break",
    "Limit Break+",
    "MADNESS",
    "MADNESS+",
    "MAGNETISM",
    "MAGNETISM+",
    "MALAISE",
    "MASTER_OF_STRATEGY",
    "MASTER_OF_STRATEGY+",
    "MAYHEM",
    "MAYHEM+",
    "METAMORPHOSIS",
    "METAMORPHOSIS+",
    "Metallicize",
    "Metallicize+",
    "Mind Blast",
    "Mind Blast+",
    "NIRVANA",
    "Necronomicurse",
    "Normality",
    "Offering",
    "Offering+",
    "PANACEA",
    "PANACEA+",
    "PANACHE",
    "PANACHE+",
    "PANIC_BUTTON",
    "PANIC_BUTTON+",
    "PERFECTED_STRIKE",
    "PERFECTED_STRIKE+",
    "POISONED_STAB",
    "POWER_THROUGH",
    "POWER_THROUGH+",
    "PRAY",
    "PREPARED",
    "PRESSURE_POINTS",
    "PROSTRATE",
    "PROTECT",
    "PUMMEL",
    "PUMMEL+",
    "PURITY",
    "PURITY+",
    "Pain",
    "Parasite",
    "Pommel Strike",
    "Pommel Strike+",
    "QUICK_SLASH",
    "RAGE",
    "RAGE+",
    "RAMPAGE",
    "RAMPAGE+",
    "REAPER",
    "REAPER+",
    "RECKLESS_CHARGE",
    "RECKLESS_CHARGE+",
    "RECURSION",
    "RECYCLE",
    "RIP_AND_TEAR",
    "RUPTURE",
    "RUPTURE+",
    "Regret",
    "Retain_Defend",
    "RitualDagger",
    "SADISTIC_NATURE",
    "SADISTIC_NATURE+",
    "SANDS_OF_TIME",
    "SANDS_OF_TIME+",
    "SCRAPE",
    "SECOND_WIND",
    "SECOND_WIND+",
    "SECRET_TECHNIQUE",
    "SECRET_TECHNIQUE+",
    "SECRET_WEAPON",
    "SECRET_WEAPON+",
    "SHIV",
    "SHOCKWAVE",
    "SHOCKWAVE+",
    "SKEWER",
    "SKIM",
    "SLICE",
    "SNEAKY_STRIKE",
    "STATIC_DISCHARGE",
    "STEAM_BARRIER",
    "STORM",
    "STORM_OF_STEEL",
    "STREAMLINE",
    "SWEEPING_BEAM",
    "Searing Blow",
    "Searing Blow+",
    "Seeing Red",
    "Seeing Red+",
    "Sentinel",
    "Sentinel+",
    "Sever Soul",
    "Sever Soul+",
    "Shame",
    "Shrug It Off",
    "Shrug It Off+",
    "Slimed",
    "Spot Weakness",
    "Spot Weakness+",
    "Strike_R",
    "Strike_R+",
    "Swift Strike",
    "Swift Strike+",
    "Sword Boomerang",
    "Sword Boomerang+",
    "THE_BOMB",
    "THE_BOMB+",
    "THINKING_AHEAD",
    "THINKING_AHEAD+",
    "THIRD_EYE",
    "THUNDERCLAP+",
    "TRANQUILITY",
    "TRANSMUTATION",
    "TRANSMUTATION+",
    "TRIP",
    "TRIP+",
    "Thunderclap",
    "True Grit",
    "True Grit+",
    "Twin Strike",
    "Twin Strike+",
    "UNLOAD",
    "Uppercut",
    "Uppercut+",
    "VIOLENCE",
    "VIOLENCE+",
    "Void",
    "WALLOP",
    "WILD_STRIKE",
    "WILD_STRIKE+",
    "WINDMILL_STRIKE",
    "Warcry",
    "Warcry+",
    "Whirlwind",
    "Whirlwind+",
    "Wound",
    "Writhe",
    "COLD_SNAP",
    "PIERCING_WAIL",
    "BLUR",
    "DISTRACTION",
    "EMPTY_FIST",
    "EXPERTISE",
    "FLYING_KNEE",
    "FOREIGN_INFLUENCE",
    "MASTER_REALITY",
    "PERSEVERANCE",
    "STACK",
    "TEMPEST",
    "DASH",
    "RUSHDOWN",
    "SETUP",
    "BALL_LIGHTNING",
    "CONSUME",
];

pub static MONSTER_KEYS: [&str; N_MONSTERS] = [
    "Acid Slime (S)",
    "Awakened One",
    "Bear",
    "Blue Slaver",
    "Book of Stabbing",
    "Bronze Automaton",
    "Bronze Orb",
    "Byrd",
    "Centurion",
    "Chosen",
    "Corrupt Heart",
    "Cultist",
    "Dagger",
    "Darkling",
    "Deca",
    "Donu",
    "Exploder",
    "Fixed Simple Monster",
    "Fungi Beast",
    "Giant Head",
    "Green Louse",
    "Gremlin Fat",
    "Gremlin Leader",
    "Gremlin Nob",
    "Gremlin Thief",
    "Gremlin Tsundere",
    "Gremlin Warrior",
    "Gremlin Wizard",
    "Guardian",
    "Hexaghost",
    "Jaw Worm",
    "Lagavulin",
    "Looter",
    "Mugger",
    "Mystic",
    "Nemesis",
    "Orb Walker",
    "Pointy",
    "Red Louse",
    "Red Slaver",
    "Reptomancer",
    "Repulsor",
    "Romeo",
    "Sentry",
    "Shelled Parasite",
    "Slime Boss",
    "Snake Plant",
    "Snecko",
    "Spheric Guardian",
    "Spike Slime",
    "Spiker",
    "Spire Growth",
    "Spire Shield",
    "Spire Spear",
    "Taskmaster",
    "The Champ",
    "The Collector",
    "The Maw",
    "Time Eater",
    "Torch Head",
    "Transient",
    "Writhing Mass",
];

pub static RELIC_KEYS: [&str; N_RELICS] = [
    "Akabeko",
    "Anchor",
    "Ancient Tea Set",
    "Art of War",
    "Astrolabe",
    "Bag of Marbles",
    "Bag of Preparation",
    "Bird-Faced Urn",
    "Black Blood",
    "Black Star",
    "Blood Vial",
    "Bloody Idol",
    "Blue Candle",
    "Bottled Flame",
    "Bottled Lightning",
    "Bottled Tornado",
    "Brimstone",
    "Bronze Scales",
    "Burning Blood",
    "Busted Crown",
    "Calipers",
    "Calling Bell",
    "Captain's Wheel",
    "Cauldron",
    "Centennial Puzzle",
    "Ceramic Fish",
    "Champion Belt",
    "Charon's Ashes",
    "Chemical X",
    "Circlet",
    "Clockwork Souvenir",
    "Coffee Dripper",
    "Cracked Core",
    "Cultist Headpiece",
    "Cursed Key",
    "Darkstone Periapt",
    "Dead Branch",
    "Dolly's Mirror",
    "Dream Catcher",
    "Du-Vu Doll",
    "Ectoplasm",
    "Empty Cage",
    "Enchiridion",
    "Eternal Feather",
    "FaceOfCleric",
    "Fossilized Helix",
    "Frozen Core",
    "Frozen Egg",
    "Frozen Eye",
    "Fusion Hammer",
    "Gambling Chip",
    "Ginger",
    "Girya",
    "Golden Idol",
    "Gremlin Horn",
    "GremlinMask",
    "Hand Drill",
    "Happy Flower",
    "Holy Water",
    "Horn Cleat",
    "Ice Cream",
    "Incense Burner",
    "Ink Bottle",
    "Juzu Bracelet",
    "Kunai",
    "Lantern",
    "Lee's Waffle",
    "Letter Opener",
    "Lizard Tail",
    "Magic Flower",
    "Mango",
    "Mark of Pain",
    "Mark of the Bloom",
    "Matryoshka",
    "Maw Bank",
    "Meal Ticket",
    "Meat on the Bone",
    "Medical Kit",
    "Membership Card",
    "Mercury Hourglass",
    "Molten Egg",
    "Mummified Hand",
    "Mutagenic Strength",
    "N'loth's Gift",
    "Necronomicon",
    "Neow's Lament",
    "Nilry's Codex",
    "NlothsMask",
    "Nunchaku",
    "Odd Mushroom",
    "Oddly Smooth Stone",
    "Old Coin",
    "Omamori",
    "Orange Pellets",
    "Orichalcum",
    "Ornamental Fan",
    "Orrery",
    "Pandora's Box",
    "Pantograph",
    "Paper Phrog",
    "Peace Pipe",
    "Pear",
    "Pen Nib",
    "Philosopher's Stone",
    "Pocketwatch",
    "Potion Belt",
    "Prayer Wheel",
    "Preserved Insect",
    "Prismatic Shard",
    "Pure Water",
    "Question Card",
    "Red Circlet",
    "Red Mask",
    "Red Skull",
    "Regal Pillow",
    "Ring of the Serpent",
    "Ring of the Snake",
    "Runic Cube",
    "Runic Dome",
    "Runic Pyramid",
    "Sacred Bark",
    "Self-Forming Clay",
    "Shovel",
    "Shuriken",
    "Singing Bowl",
    "Slaver's Collar",
    "Sling of Courage",
    "Smiling Mask",
    "Snecko Eye",
    "Sozu",
    "Spirit Poop",
    "Ssserpent Head",
    "Stone Calendar",
    "Strange Spoon",
    "Strawberry",
    "Strike Dummy",
    "Sundial",
    "The Abacus",
    "The Boot",
    "The Courier",
    "Thread and Needle",
    "Tiny Chest",
    "Tiny House",
    "Toolbox",
    "Torii",
    "Toxic Egg",
    "Toy Ornithopter",
    "Tungsten Rod",
    "Turnip",
    "Unceasing Top",
    "Vajra",
    "Velvet Choker",
    "War Paint",
    "Warped Tongs",
    "Whetstone",
    "White Beast Statue",
    "Wing Boots",
];

pub static POTION_KEYS: [&str; 33] = [
    "ancient",
    "attack",
    "blessing_of_the_forge",
    "block",
    "blood",
    "colorless",
    "cultist",
    "dexterity",
    "distilled_chaos",
    "duplication",
    "elixir",
    "energy",
    "entropic_brew",
    "essence_of_steel",
    "explosive",
    "fairy_in_a_bottle",
    "fear",
    "fire",
    "flex",
    "fruit_juice",
    "gamblers_brew",
    "heart_of_iron",
    "liquid_bronze",
    "liquid_memories",
    "power",
    "regen",
    "skill",
    "smoke_bomb",
    "snecko_oil",
    "speed",
    "strength",
    "swift",
    "weak",
];

pub static POWER_KEYS: [&str; N_POWERS] = [
    "after_image",
    "anger",
    "artifact",
    "barricade",
    "berserk",
    "bomb_1_damage",
    "bomb_2_damage",
    "bomb_3_damage",
    "brutality",
    "buffer",
    "combust",
    "combust_damage",
    "confusion",
    "constricted",
    "corruption",
    "creative_ai",
    "curl_up",
    "dark_embrace",
    "demon_form",
    "dexterity",
    "double_tap",
    "duplication",
    "entangled",
    "evolve",
    "explosive",
    "fasting",
    "feel_no_pain",
    "fire_breathing",
    "flight",
    "focus",
    "frail",
    "hex",
    "intangible",
    "juggernaut",
    "like_water",
    "lock_on",
    "lose_dexterity",
    "lose_strength",
    "magnetism",
    "malleable",
    "mantra",
    "mark",
    "mayhem",
    "metallicize",
    "mode_shift",
    "nirvana",
    "no_block",
    "no_draw",
    "painful_stabs",
    "panache",
    "panache_cards_played",
    "plated_armor",
    "poison",
    "rage",
    "regen",
    "restore_strength",
    "ritual",
    "rupture",
    "sadistic_nature",
    "slow",
    "spikes",
    "spore_cloud",
    "static_discharge",
    "storm",
    "strength",
    "strength_up",
    "temporary_thorns",
    "thorns",
    "vigor",
    "vulnerable",
    "weak",
    "wrath",
    "blur",
    "draw_card",
    "energized",
    "master_reality",
];

pub fn combat_card_id(key: &str) -> Option<i64> {
    static MAP: OnceLock<HashMap<&'static str, i64>> = OnceLock::new();
    MAP.get_or_init(|| {
        CARD_KEYS
            .iter()
            .enumerate()
            .map(|(i, &k)| (k, i as i64))
            .collect()
    })
    .get(key)
    .copied()
}

pub fn combat_monster_id(key: &str) -> Option<i64> {
    static MAP: OnceLock<HashMap<&'static str, i64>> = OnceLock::new();
    MAP.get_or_init(|| {
        MONSTER_KEYS
            .iter()
            .enumerate()
            .map(|(i, &k)| (k, i as i64))
            .collect()
    })
    .get(key)
    .copied()
}

pub fn combat_relic_id(key: &str) -> Option<i64> {
    static MAP: OnceLock<HashMap<&'static str, i64>> = OnceLock::new();
    MAP.get_or_init(|| {
        RELIC_KEYS
            .iter()
            .enumerate()
            .map(|(i, &k)| (k, i as i64))
            .collect()
    })
    .get(key)
    .copied()
}

pub fn combat_potion_id(key: Option<&str>) -> Option<i64> {
    static MAP: OnceLock<HashMap<&'static str, i64>> = OnceLock::new();
    let Some(name) = key else {
        return Some(0);
    };
    MAP.get_or_init(|| {
        POTION_KEYS
            .iter()
            .enumerate()
            .map(|(i, &k)| (k, (i + 1) as i64))
            .collect()
    })
    .get(name)
    .copied()
}

pub fn combat_power_id(key: &str) -> Option<usize> {
    static MAP: OnceLock<HashMap<&'static str, usize>> = OnceLock::new();
    MAP.get_or_init(|| {
        POWER_KEYS
            .iter()
            .enumerate()
            .map(|(i, &k)| (k, i))
            .collect()
    })
    .get(key)
    .copied()
}

pub const fn slime_size_index(s: Option<SlimeSize>) -> usize {
    match s {
        None => 0,
        Some(SlimeSize::Small) => 1,
        Some(SlimeSize::Medium) => 2,
        Some(SlimeSize::Large) => 3,
    }
}

pub const fn intent_category_index(cat: FairIntentCategory) -> usize {
    match cat {
        FairIntentCategory::Unknown => 2,
        FairIntentCategory::Attack => 3,
        FairIntentCategory::AttackBuff => 4,
        FairIntentCategory::AttackDebuff => 5,
        FairIntentCategory::AttackDefend => 6,
        FairIntentCategory::Buff => 7,
        FairIntentCategory::Debuff => 8,
        FairIntentCategory::StrongDebuff => 9,
        FairIntentCategory::Defend => 10,
        FairIntentCategory::DefendBuff => 11,
        FairIntentCategory::Escape => 12,
        FairIntentCategory::Sleep => 13,
        FairIntentCategory::Stun => 14,
    }
}

pub const fn selection_kind_id(kind: Option<FairSelectionKind>) -> i64 {
    match kind {
        None => 0,
        Some(FairSelectionKind::PotionAttackReward) => 1,
        Some(FairSelectionKind::PotionSkillReward) => 2,
        Some(FairSelectionKind::PotionPowerReward) => 3,
        Some(FairSelectionKind::PotionColorlessReward) => 4,
        Some(FairSelectionKind::ToolboxReward) => 5,
        Some(FairSelectionKind::DiscoveryReward) => 6,
        Some(FairSelectionKind::WarcryPutOnDraw) => 7,
        Some(FairSelectionKind::ArmamentsUpgrade) => 8,
        Some(FairSelectionKind::ForethoughtPutOnDraw) => 9,
        Some(FairSelectionKind::ForethoughtPutAnyOnDraw) => 10,
        Some(FairSelectionKind::ThinkingAheadPutOnDraw) => 11,
        Some(FairSelectionKind::PreparedDiscard) => 12,
        Some(FairSelectionKind::DualWieldCopy) => 13,
        Some(FairSelectionKind::SecretTechniqueSkillToHand) => 14,
        Some(FairSelectionKind::SecretWeaponAttackToHand) => 15,
        Some(FairSelectionKind::Scry) => 16,
        Some(FairSelectionKind::LiquidMemoriesReturnToHand) => 17,
        Some(FairSelectionKind::HeadbuttPutOnDraw) => 18,
        Some(FairSelectionKind::HologramReturnToHand) => 19,
        Some(FairSelectionKind::Exhaust) => 20,
        Some(FairSelectionKind::GamblingChip) => 21,
        Some(FairSelectionKind::ExhumeReturnToHand) => 22,
        Some(FairSelectionKind::PurityExhaustUpToThree) => 23,
        Some(FairSelectionKind::BurningPactDrawTwo) => 24,
        Some(FairSelectionKind::BurningPactDrawThree) => 25,
        Some(FairSelectionKind::TrueGritExhaustOne) => 26,
        Some(FairSelectionKind::RecycleExhaustOne) => 27,
    }
}

pub const fn combat_action_code(choice: PublicChoice) -> Option<i64> {
    match choice {
        PublicChoice::PlayHandSlot { .. } => Some(PLAY_CODE),
        PublicChoice::EndTurn => Some(END_TURN_CODE),
        PublicChoice::UsePotionSlot { .. } => Some(USE_POTION_CODE),
        PublicChoice::DiscardPotionSlot { .. } => Some(DISCARD_POTION_CODE),
        PublicChoice::ToggleVisibleCard { .. } => Some(TOGGLE_CODE),
        PublicChoice::ChooseVisibleOption { .. } => Some(CHOOSE_OPT_CODE),
        PublicChoice::ConfirmSelection => Some(CONFIRM_CODE),
        PublicChoice::ConfirmSelectionWithoutRetrieval => Some(CONFIRM_NO_RET_CODE),
        PublicChoice::SkipSelection => Some(SKIP_SEL_CODE),
        _ => None,
    }
}

// ===================== Macro Vocabulary (fair_content_catalog + BLAKE2b-64) =====================

pub const TEXT_BUCKETS: u64 = 4096;

pub struct MacroVocab {
    cards: HashMap<String, i64>,
    relics: HashMap<String, i64>,
    potions: HashMap<String, i64>,
    pub text0: i64,
    pub t_summary: i64,
    pub t_deck: i64,
    pub t_reward_card: i64,
    pub t_shop_offer: i64,
    pub t_relic: i64,
    pub t_potion: i64,
    pub t_empty: i64,
    pub t_map: i64,
    pub t_candidate: i64,
    pub t_upgraded: i64,
    pub t_bottled: i64,
}

impl MacroVocab {
    pub fn global() -> &'static Self {
        static VOCAB: OnceLock<MacroVocab> = OnceLock::new();
        VOCAB.get_or_init(|| {
            let cat = fair_content_catalog();
            let card_set: BTreeSet<&str> = cat
                .cards
                .iter()
                .map(|k| k.strip_suffix('+').unwrap_or(k))
                .collect();
            let relic_set: BTreeSet<&str> = cat.relics.iter().copied().collect();
            let potion_set: BTreeSet<&str> = cat.potions.iter().copied().collect();

            let card0 = 1i64;
            let relic0 = card0 + card_set.len() as i64;
            let potion0 = relic0 + relic_set.len() as i64;
            let text0 = potion0 + potion_set.len() as i64;

            let cards = card_set
                .into_iter()
                .enumerate()
                .map(|(i, k)| (k.to_owned(), card0 + i as i64))
                .collect();
            let relics = relic_set
                .into_iter()
                .enumerate()
                .map(|(i, k)| (k.to_owned(), relic0 + i as i64))
                .collect();
            let potions = potion_set
                .into_iter()
                .enumerate()
                .map(|(i, k)| (k.to_owned(), potion0 + i as i64))
                .collect();

            let mk = |s: &str| text0 + (blake2b_8_u64_le(s.as_bytes()) % TEXT_BUCKETS) as i64;
            MacroVocab {
                cards,
                relics,
                potions,
                text0,
                t_summary: mk("type=summary"),
                t_deck: mk("type=deck"),
                t_reward_card: mk("type=reward_card"),
                t_shop_offer: mk("type=shop_offer"),
                t_relic: mk("type=relic"),
                t_potion: mk("type=potion"),
                t_empty: mk("empty"),
                t_map: mk("type=map"),
                t_candidate: mk("type=candidate"),
                t_upgraded: mk("upgraded"),
                t_bottled: mk("bottled"),
            }
        })
    }

    pub fn card_id(&self, key: &str) -> Result<i64, String> {
        let base = key.strip_suffix('+').unwrap_or(key);
        self.cards
            .get(base)
            .copied()
            .ok_or_else(|| format!("Unknown macro card key: {key}"))
    }

    pub fn relic_id(&self, key: &str) -> Result<i64, String> {
        self.relics
            .get(key)
            .copied()
            .ok_or_else(|| format!("Unknown macro relic key: {key}"))
    }

    pub fn potion_id(&self, key: &str) -> Result<i64, String> {
        self.potions
            .get(key)
            .copied()
            .ok_or_else(|| format!("Unknown macro potion key: {key}"))
    }

    pub fn text_id(&self, s: &str) -> i64 {
        self.text0 + (blake2b_8_u64_le(s.as_bytes()) % TEXT_BUCKETS) as i64
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        (self.cards.len(), self.relics.len(), self.potions.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combat_vocab_tables_match_authoritative_fair_catalog_without_duplicates() {
        let cat = fair_content_catalog();
        let assert_same_set = |label: &str, table: &[&str], catalog: &[&str]| {
            let t_set: BTreeSet<&str> = table.iter().copied().collect();
            let c_set: BTreeSet<&str> = catalog.iter().copied().collect();
            assert_eq!(t_set.len(), table.len(), "{label} has duplicate keys");
            assert_eq!(t_set, c_set, "{label} drifted from fair_content_catalog");
        };
        assert_same_set("cards", &CARD_KEYS, &cat.cards);
        assert_same_set("monsters", &MONSTER_KEYS, &cat.monsters);
        assert_same_set("relics", &RELIC_KEYS, &cat.relics);
        assert_same_set("potions", &POTION_KEYS, &cat.potions);
        assert_same_set("powers", &POWER_KEYS, &cat.powers);
    }
}
