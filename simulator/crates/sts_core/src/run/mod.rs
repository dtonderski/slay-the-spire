pub mod decision;
pub mod event;
pub mod grid;
pub mod map;
mod map_overlay;
pub use map_overlay::MapRoomScreen;
pub mod neow;
pub mod potion;
pub mod rest;
pub mod reward;
pub mod shop;
pub mod state;

pub use decision::{
    apply_run_decision_action, legal_run_decision_actions, validate_run_decision_action,
    RunDecisionAction,
};
#[cfg(any(test, feature = "test-fixtures"))]
pub use event::apply_event_action;
#[cfg(test)]
pub use event::match_and_keep_label_index_for_group;
pub use event::{
    enter_event_screen, event_screen, golden_shrine_gold, legal_event_actions,
    match_and_keep_group_index_for_label, validate_event_action, Event, EventChoice, EventScreen,
    GOLDEN_SHRINE_GOLD,
};
#[cfg(any(test, feature = "test-fixtures"))]
pub use grid::select_grid_card;
pub use grid::{
    cancel_grid, confirm_grid, open_astrolabe_grid, open_bonfire_elementals_grid, open_bottle_grid,
    open_calling_bell_grid, open_designer_remove_and_upgrade_grid, open_dollys_mirror_grid,
    open_empty_cage_grid, open_neow_remove_grid, open_neow_upgrade_grid, open_pandoras_box_grid,
    open_rest_remove_grid, open_rest_smith_grid, open_shop_remove_grid, CardGridScreen,
    GridPurpose,
};
#[cfg(any(test, feature = "test-fixtures"))]
pub use map::apply_map_action_on_run;
pub use map::{apply_initial_monster_ai_rolls, legal_map_actions_on_run};
#[cfg(test)]
pub use neow::generate_neow_colorless_reward;
pub use neow::{
    apply_neow_boss_swap, apply_neow_relic_reward, apply_neow_simple_drawback,
    apply_neow_simple_reward, generate_neow_card_reward, generate_neow_card_reward_with_rng,
    generate_neow_colorless_reward_with_card_rng_counter, generate_neow_colorless_reward_with_rng,
    generate_neow_options, generate_neow_options_with_hp, generate_neow_three_potions,
    generate_neow_three_potions_with_rng, generate_neow_transform_reward,
    generate_neow_transform_reward_with_rng, open_neow_reward_grid, GeneratedNeowOption,
    NeowBossSwapReward, NeowCardReward, NeowColorlessReward, NeowDrawback, NeowPotionReward,
    NeowRelicReward, NeowRewardType, NeowTransformReward,
};
#[cfg(any(test, feature = "test-fixtures"))]
pub use potion::apply_potion_action;
pub use potion::validate_potion_action;
#[cfg(any(test, feature = "test-fixtures"))]
pub use rest::apply_rest_action;
pub use rest::{legal_rest_actions, rest_heal_amount, validate_rest_action, REST_HEAL_PERCENT};
#[cfg(any(test, feature = "test-fixtures"))]
pub use reward::{apply_combat_action_on_run, apply_run_action, target_card_reward_choices};
pub use reward::{
    consume_neow_three_potions_hidden_card_reward, enter_boss_relic_reward_screen,
    enter_chest_relic_reward_screen, enter_elite_combat_reward_screen,
    enter_normal_combat_reward_screen, enter_reward_screen, roll_event_relic_reward,
    roll_reward_screen_relic, setup_treasure_room, target_elite_relic_tier,
    target_normal_combat_gold, target_potion_reward_offer, target_random_combat_potion,
    target_random_potion, target_relic_tier, CombatRewardKind, TreasureRoomState,
};
#[cfg(test)]
pub use shop::shop_remove_cost_for_run;
pub use shop::{
    affordable_shop_picks, enter_shop_room, generate_shop_screen, leave_shop_merchant,
    leave_shop_room, legal_shop_actions, open_shop_merchant, shop_action_for_choice_index,
    shop_relic_tier_roll, validate_shop_action, ShopCardSlot, ShopPick, ShopPotionSlot,
    ShopRelicSlot, ShopScreen, SHOP_BASE_REMOVE_PRICE,
};
#[cfg(any(test, feature = "test-fixtures"))]
pub use shop::{apply_shop_action, enter_shop_screen};
pub use state::{
    Act1Boss, Act3Boss, CardRewardFlow, EventRoomChance, RewardContinuation, RewardScreen,
    RunAction, RunPhase, RunState, RunTerminalOutcome, DEFAULT_EVENT_ROOM_MONSTER_CHANCE,
    DEFAULT_EVENT_ROOM_SHOP_CHANCE, DEFAULT_EVENT_ROOM_TREASURE_CHANCE, STARTING_GOLD,
};
