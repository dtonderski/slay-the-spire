//! Persistent multi-threaded Rust rollout pool owning FairEnvironment instances,
//! forced-action advancement, progress/behavior tracking, and native trajectory buffers.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;
use sts_env::{
    parse_seed, FairCombatPhase, FairDecision, FairEnvironment, FairRunObservation, FairRunOutcome,
    FairRunScreen, PublicChoice,
};

use crate::combat_enc::{
    encode_combat_row, pack_combat_rows, CombatRow, PackedCombatBatch, RUN_CONTEXT_DIM,
};
use crate::crypto_rng::{episode_environment_seed, PyRandom};
use crate::macro_enc::{
    encode_macro_row, pack_macro_rows, ClosedCardRewards, MacroRow, PackedMacroBatch,
};
use crate::thread_pool::{panic_payload_string, PoolError, WorkerPool};

#[derive(Debug, Clone)]
pub enum RolloutError {
    Timeout,
    Message(String),
}

impl From<String> for RolloutError {
    fn from(s: String) -> Self {
        Self::Message(s)
    }
}

impl From<PoolError> for RolloutError {
    fn from(e: PoolError) -> Self {
        match e {
            PoolError::Timeout => Self::Timeout,
            PoolError::WorkerPanicked(msg) => {
                Self::Message(format!("Rollout worker panicked: {msg}"))
            }
        }
    }
}

pub const ACT1_BOSS_FLOOR: i32 = 16;
pub const ACT1_CLEAR_BONUS: f64 = 5.0;
pub const HEART_PROGRESS_FLOOR: i32 = 55;
pub const HEART_PROGRESS_SCALE: f64 = 3.0;
pub const HEART_ACT_CLEAR_BONUS: f64 = 2.0;
pub const HEART_ACT4_ENTRY_BONUS: f64 = 4.0;
pub const HEART_WIN_BONUS: f64 = 30.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Objective {
    Act1,
    Heart,
}

impl Objective {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "act1" => Ok(Self::Act1),
            "heart" => Ok(Self::Heart),
            _ => Err(format!("Unsupported objective: {s}")),
        }
    }
}

#[derive(Clone, Default)]
pub struct BehaviorCounts {
    pub rest_heal_by_band: [i64; 4],
    pub rest_opp_by_band: [i64; 4],
    pub rest_smith: i64,
    pub rest_total: i64,
    pub rest_opt_smith: i64,
    pub rest_opt_total: i64,
    pub rest_opt_p_smith_sum: f64,
    pub rest_opt_p_smith_by_band: [f64; 4],
    pub rest_opt_count_by_band: [i64; 4],
    pub rest_fullhp_opt_heal: i64,
    pub rest_fullhp_opt_total: i64,
    pub rest_fullhp_p_smith_sum: f64,
    pub card_taken: i64,
    pub card_closed: i64,
    pub map_nodes: i64,
    pub elite_nodes: i64,
    pub combat_potions_used: i64,
    pub shop_removes: i64,
}

#[derive(Clone)]
pub struct RunProgress {
    pub furthest_floor: i32,
    pub furthest_act: i32,
    pub acts_cleared: i32,
    pub ruby_seen: bool,
    pub emerald_seen: bool,
    pub sapphire_seen: bool,
    pub heart_reached: bool,
}

impl Default for RunProgress {
    fn default() -> Self {
        Self {
            furthest_floor: 0,
            furthest_act: 1,
            acts_cleared: 0,
            ruby_seen: false,
            emerald_seen: false,
            sapphire_seen: false,
            heart_reached: false,
        }
    }
}

impl RunProgress {
    fn observed(&self, obs: &FairRunObservation) -> Self {
        let ctx = &obs.context;
        let cleared = match ctx.outcome {
            FairRunOutcome::Act3Clear | FairRunOutcome::HeartClear => 3,
            _ => (ctx.act - 1).clamp(0, 3),
        };
        let heart_monster = match &obs.screen {
            FairRunScreen::Combat(c) => c.monsters.iter().any(|m| m.content_key == "Corrupt Heart"),
            _ => false,
        };
        let heart = matches!(ctx.outcome, FairRunOutcome::HeartClear) || heart_monster;
        Self {
            furthest_floor: self.furthest_floor.max(ctx.floor),
            furthest_act: self.furthest_act.max(ctx.act),
            acts_cleared: self.acts_cleared.max(cleared),
            ruby_seen: self.ruby_seen || ctx.keys.ruby,
            emerald_seen: self.emerald_seen || ctx.keys.emerald,
            sapphire_seen: self.sapphire_seen || ctx.keys.sapphire,
            heart_reached: self.heart_reached || heart,
        }
    }
}

#[derive(Clone)]
pub struct EpisodeSummary {
    pub seed: String,
    pub status: &'static str,
    pub total_reward: Option<f64>,
    pub accepted_actions: usize,
    pub furthest_act1_floor: i32,
    pub final_deck_size: usize,
    pub final_upgrades: usize,
    pub behavior: BehaviorCounts,
    pub progress: RunProgress,
    pub error: Option<String>,
}

pub struct BatchConfig {
    pub objective: Objective,
    pub max_actions: usize,
    pub env_master_seed: i64,
    pub record_steps: bool,
    pub greedy: bool,
}

pub struct WaveBatch {
    pub is_macro: bool,
    pub combat: Option<PackedCombatBatch>,
    pub macro_batch: Option<PackedMacroBatch>,
    pub uniforms: Vec<f32>,
    pub ep_indices: Vec<usize>,
}

pub enum RecordedStep {
    Combat {
        row: Box<CombatRow>,
        action: i64,
        log_prob: f32,
        reward: f64,
    },
    Macro {
        row: MacroRow,
        action: i64,
        log_prob: f32,
        reward: f64,
    },
}

impl RecordedStep {
    fn add_reward(&mut self, delta: f64) {
        match self {
            Self::Combat { reward, .. } | Self::Macro { reward, .. } => *reward += delta,
        }
    }

    fn reward(&self) -> f64 {
        match self {
            Self::Combat { reward, .. } | Self::Macro { reward, .. } => *reward,
        }
    }
}

pub struct EpisodeRunner {
    pub ep_idx: usize,
    pub seed: String,
    pub objective: Objective,
    pub env: Option<FairEnvironment>,
    pub decision: Option<FairDecision>,
    pub py_rng: PyRandom,
    pub steps: Vec<RecordedStep>,
    pub total_reward_acc: f64,
    pub accepted: usize,
    pub furthest_act1_floor: i32,
    pub progress: RunProgress,
    pub act4_entry_credited: bool,
    pub previous_macro_kind: Option<&'static str>,
    pub finished_shop: Option<(i32, i32)>,
    pub closed_cards: ClosedCardRewards,
    pub behavior: BehaviorCounts,
    pub act: i32,
    pub floor: i32,
    pub keys_vec: [f32; 3],
    pub in_combat: bool,
    pub deck_size: usize,
    pub upgrades: usize,
    pub room_kind: String,
    pub pending_reward: f64,
    pub done: Option<EpisodeSummary>,
    // Pending encoded row for the current wave awaiting step_wave
    pub pending_combat: Option<CombatRow>,
    pub pending_macro: Option<MacroRow>,
}

impl EpisodeRunner {
    pub fn start(
        ep_idx: usize,
        seed: String,
        policy_seed: u64,
        objective: Objective,
        max_actions: usize,
        env_master_seed: i64,
    ) -> Self {
        let mut runner = Self {
            ep_idx,
            seed: seed.clone(),
            objective,
            env: None,
            decision: None,
            py_rng: PyRandom::seed_u64(policy_seed),
            steps: Vec::new(),
            total_reward_acc: 0.0,
            accepted: 0,
            furthest_act1_floor: 0,
            progress: RunProgress::default(),
            act4_entry_credited: false,
            previous_macro_kind: None,
            finished_shop: None,
            closed_cards: ClosedCardRewards::default(),
            behavior: BehaviorCounts::default(),
            act: 1,
            floor: 0,
            keys_vec: [0.0; 3],
            in_combat: false,
            deck_size: 10,
            upgrades: 0,
            room_kind: "combat".to_owned(),
            pending_reward: 0.0,
            done: None,
            pending_combat: None,
            pending_macro: None,
        };

        let init_res = catch_unwind(AssertUnwindSafe(
            || -> Result<(FairEnvironment, FairDecision), String> {
                let parsed = parse_seed(&seed).map_err(|e| e.to_string())?;
                let final_act = objective == Objective::Heart;
                let trng = episode_environment_seed(env_master_seed, &seed);
                let env =
                    FairEnvironment::new_ironclad_with_training_rng(parsed, 0, final_act, trng)
                        .map_err(|e| e.to_string())?;
                let dec = env.decision().map_err(|e| e.to_string())?;
                Ok((env, dec))
            },
        ));

        match init_res {
            Ok(Ok((env, dec))) => {
                runner.env = Some(env);
                runner.decision = Some(dec);
                runner.advance_forced_safe(max_actions);
            }
            Ok(Err(msg)) => {
                runner.finish("error", None, Some(msg));
            }
            Err(payload) => {
                let msg = panic_payload_string(payload);
                runner.finish(
                    "error",
                    None,
                    Some(format!("Panic during episode init: {msg}")),
                );
            }
        }
        runner
    }

    pub fn run_context_vector(&self) -> [f32; RUN_CONTEXT_DIM] {
        [
            (f64::from(self.act) / 4.0) as f32,
            (f64::from(self.floor) / 55.0) as f32,
            (self.deck_size as f64 / 40.0) as f32,
            if self.room_kind == "elite" { 1.0 } else { 0.0 },
            if self.room_kind == "boss" { 1.0 } else { 0.0 },
            self.keys_vec[0],
            self.keys_vec[1],
            self.keys_vec[2],
        ]
    }

    fn credit_reward(&mut self, delta: f64) {
        if delta == 0.0 {
            return;
        }
        self.total_reward_acc += delta;
        if let Some(last) = self.steps.last_mut() {
            last.add_reward(delta);
        } else {
            self.pending_reward += delta;
        }
    }

    fn finish(&mut self, status: &'static str, total_reward: Option<f64>, error: Option<String>) {
        self.done = Some(EpisodeSummary {
            seed: self.seed.clone(),
            status,
            total_reward,
            accepted_actions: self.accepted,
            furthest_act1_floor: self.furthest_act1_floor,
            final_deck_size: self.deck_size,
            final_upgrades: self.upgrades,
            behavior: self.behavior.clone(),
            progress: self.progress.clone(),
            error,
        });
        self.env = None;
        self.decision = None;
        self.pending_combat = None;
        self.pending_macro = None;
    }

    fn update_public_progress_and_check_terminal(&mut self, max_actions: usize) -> bool {
        let Some(dec) = &self.decision else {
            return true;
        };
        let obs = &dec.observation;
        let ctx = &obs.context;
        let act = ctx.act;
        let floor = ctx.floor;
        let outcome = ctx.outcome;
        let is_combat = matches!(obs.screen, FairRunScreen::Combat(_));
        self.in_combat = is_combat;
        self.deck_size = ctx.deck.len();
        self.upgrades = ctx
            .deck
            .iter()
            .filter(|c| c.upgrade_level > 0 || c.content_key.ends_with('+'))
            .count();

        if self.in_combat && matches!(floor, 16 | 33 | 50 | 55) {
            self.room_kind = "boss".to_owned();
        }
        self.act = act;
        self.floor = floor;
        self.keys_vec = [
            if ctx.keys.ruby { 1.0 } else { 0.0 },
            if ctx.keys.emerald { 1.0 } else { 0.0 },
            if ctx.keys.sapphire { 1.0 } else { 0.0 },
        ];

        let prev_progress = self.progress.clone();
        self.progress = prev_progress.observed(obs);

        match self.objective {
            Objective::Act1 => {
                if act == 1 && floor > self.furthest_act1_floor {
                    let new_floor = floor.min(ACT1_BOSS_FLOOR);
                    if new_floor > self.furthest_act1_floor {
                        let delta = f64::from(new_floor - self.furthest_act1_floor)
                            / f64::from(ACT1_BOSS_FLOOR);
                        self.credit_reward(delta);
                        self.furthest_act1_floor = new_floor;
                    }
                }
                if outcome == FairRunOutcome::Death {
                    self.finish("death", Some(self.total_reward_acc), None);
                    return true;
                }
                if act >= 2 {
                    let delta = f64::from((ACT1_BOSS_FLOOR - self.furthest_act1_floor).max(0))
                        / f64::from(ACT1_BOSS_FLOOR)
                        + ACT1_CLEAR_BONUS;
                    self.credit_reward(delta);
                    self.furthest_act1_floor = ACT1_BOSS_FLOOR;
                    self.finish("act1_clear", Some(self.total_reward_acc), None);
                    return true;
                }
            }
            Objective::Heart => {
                if act == 1 && floor > self.furthest_act1_floor {
                    self.furthest_act1_floor = floor.min(ACT1_BOSS_FLOOR);
                }
                let old_fl = prev_progress.furthest_floor.min(HEART_PROGRESS_FLOOR);
                let new_fl = self.progress.furthest_floor.min(HEART_PROGRESS_FLOOR);
                if new_fl > old_fl {
                    self.credit_reward(
                        HEART_PROGRESS_SCALE * f64::from(new_fl - old_fl)
                            / f64::from(HEART_PROGRESS_FLOOR),
                    );
                }
                if self.progress.acts_cleared > prev_progress.acts_cleared {
                    self.credit_reward(
                        HEART_ACT_CLEAR_BONUS
                            * f64::from(self.progress.acts_cleared - prev_progress.acts_cleared),
                    );
                }
                if !self.act4_entry_credited && self.progress.furthest_act >= 4 {
                    self.act4_entry_credited = true;
                    self.credit_reward(HEART_ACT4_ENTRY_BONUS);
                }
                match outcome {
                    FairRunOutcome::Death => {
                        self.finish("death", Some(self.total_reward_acc), None);
                        return true;
                    }
                    FairRunOutcome::Act3Clear => {
                        self.finish("act3_clear", Some(self.total_reward_acc), None);
                        return true;
                    }
                    FairRunOutcome::HeartClear => {
                        self.credit_reward(HEART_WIN_BONUS);
                        self.finish("heart_clear", Some(self.total_reward_acc), None);
                        return true;
                    }
                    _ => {}
                }
            }
        }

        let n_act = self.decision.as_ref().map_or(0, |d| d.choices.len());
        if outcome != FairRunOutcome::Ongoing || n_act == 0 {
            self.finish(
                "error",
                None,
                Some(format!(
                    "Invalid terminal boundary: outcome={outcome:?}, actions={n_act}"
                )),
            );
            return true;
        }
        if self.accepted >= max_actions {
            self.finish(
                "cutoff",
                None,
                Some(format!("Action budget {max_actions} exhausted")),
            );
            return true;
        }
        false
    }

    fn record_behavior(&mut self, action: PublicChoice, p_smith: Option<f64>) {
        let Some(dec) = &self.decision else {
            return;
        };
        let obs = &dec.observation;
        if matches!(obs.screen, FairRunScreen::Combat(_)) {
            if matches!(action, PublicChoice::UsePotionSlot { .. }) {
                self.behavior.combat_potions_used += 1;
            }
            return;
        }
        if matches!(obs.screen, FairRunScreen::Rest(_)) && dec.choices.len() > 1 {
            self.behavior.rest_total += 1;
            let has_heal = dec
                .choices
                .iter()
                .any(|a| matches!(a, PublicChoice::RestHeal));
            let has_smith = dec
                .choices
                .iter()
                .any(|a| matches!(a, PublicChoice::RestSmith { .. }));
            let hpf =
                f64::from(obs.context.player_hp) / f64::from(obs.context.player_max_hp.max(1));
            let band = if hpf < 0.25 {
                0
            } else if hpf < 0.50 {
                1
            } else if hpf < 0.75 {
                2
            } else {
                3
            };
            if has_heal {
                self.behavior.rest_opp_by_band[band] += 1;
                if matches!(action, PublicChoice::RestHeal) {
                    self.behavior.rest_heal_by_band[band] += 1;
                }
            }
            if has_heal && has_smith {
                self.behavior.rest_opt_total += 1;
                self.behavior.rest_opt_count_by_band[band] += 1;
                if matches!(action, PublicChoice::RestSmith { .. }) {
                    self.behavior.rest_opt_smith += 1;
                }
                if let Some(ps) = p_smith {
                    self.behavior.rest_opt_p_smith_sum += ps;
                    self.behavior.rest_opt_p_smith_by_band[band] += ps;
                }
                let no_dream = !obs
                    .context
                    .relics
                    .iter()
                    .any(|r| r.content_key == "Dream Catcher");
                if obs.context.player_hp == obs.context.player_max_hp && no_dream {
                    self.behavior.rest_fullhp_opt_total += 1;
                    if matches!(action, PublicChoice::RestHeal) {
                        self.behavior.rest_fullhp_opt_heal += 1;
                    }
                    if let Some(ps) = p_smith {
                        self.behavior.rest_fullhp_p_smith_sum += ps;
                    }
                }
            }
            if matches!(action, PublicChoice::RestSmith { .. }) {
                self.behavior.rest_smith += 1;
            }
        } else if matches!(action, PublicChoice::TakeCardReward { .. }) {
            self.behavior.card_taken += 1;
        } else if matches!(action, PublicChoice::CloseCardReward) {
            self.behavior.card_closed += 1;
        } else if let PublicChoice::ChooseMapNode { node_slot } = action {
            self.behavior.map_nodes += 1;
            if let FairRunScreen::Map(ms) = &obs.screen {
                if ms
                    .nodes
                    .get(usize::from(node_slot))
                    .is_some_and(|n| n.room_kind == "elite")
                {
                    self.behavior.elite_nodes += 1;
                }
            }
        } else if matches!(action, PublicChoice::OpenShopRemove) {
            self.behavior.shop_removes += 1;
        }
    }

    fn apply_action_inner(&mut self, legal_index: usize, p_smith: Option<f64>) {
        let Some(dec) = self.decision.as_ref() else {
            return;
        };
        let Some(&action) = dec.choices.get(legal_index) else {
            self.finish(
                "error",
                None,
                Some(format!("Invalid legal_index {legal_index}")),
            );
            return;
        };
        let rev = dec.revision;
        let was_combat = matches!(dec.observation.screen, FairRunScreen::Combat(_));
        self.record_behavior(action, p_smith);

        let Some(env) = self.env.as_mut() else {
            return;
        };
        let nxt = match env.step_at_public_index(rev, legal_index) {
            Ok(d) => d,
            Err(e) => {
                self.finish("error", None, Some(format!("FairError: {e}")));
                return;
            }
        };
        self.accepted += 1;

        let before = &self.decision.as_ref().unwrap().observation;
        let after = &nxt.observation;
        let is_combat_after = matches!(
            &after.screen,
            FairRunScreen::Combat(c) if c.phase == FairCombatPhase::WaitingForPlayer
        );

        // Update macro trackers identically to collector.py
        if !was_combat {
            match action {
                PublicChoice::LeaveShop => {
                    self.finished_shop = Some((before.context.act, before.context.floor));
                }
                PublicChoice::ChooseMapNode { node_slot } => {
                    self.finished_shop = None;
                    if let FairRunScreen::Map(ms) = &before.screen {
                        if let Some(nd) = ms.nodes.get(usize::from(node_slot)) {
                            self.room_kind = nd.room_kind.clone();
                        }
                    }
                }
                _ => {}
            }
            let after_opt = if is_combat_after { None } else { Some(after) };
            match self.closed_cards.advanced(Some(before), action, after_opt) {
                Ok(cc) => self.closed_cards = cc,
                Err(msg) => {
                    self.finish("error", None, Some(msg));
                    return;
                }
            }
            self.previous_macro_kind = Some(action.kind());
        } else {
            // In combat, `before` is CombatStep (None) in collector.py, so closed_cards resets on combat exit
            if !is_combat_after {
                let _ = self
                    .closed_cards
                    .advanced(None, action, Some(after))
                    .map(|cc| {
                        self.closed_cards = cc;
                    });
            }
        }
        self.decision = Some(nxt);
    }

    pub fn advance_forced_safe(&mut self, max_actions: usize) {
        let res = catch_unwind(AssertUnwindSafe(|| {
            while self.done.is_none() {
                if self.update_public_progress_and_check_terminal(max_actions) {
                    return;
                }
                let n_act = self.decision.as_ref().map_or(0, |d| d.choices.len());
                if n_act != 1 {
                    return;
                }
                self.apply_action_inner(0, None);
            }
        }));
        if let Err(payload) = res {
            if self.done.is_none() {
                let msg = panic_payload_string(payload);
                self.finish(
                    "error",
                    None,
                    Some(format!("Panic inside advance_forced: {msg}")),
                );
            }
        }
    }

    pub fn encode_for_combat(&mut self) -> Result<(), String> {
        let dec = self.decision.as_ref().ok_or("Missing decision")?;
        let FairRunScreen::Combat(combat) = &dec.observation.screen else {
            return Err("Expected combat screen".to_owned());
        };
        if combat.phase != FairCombatPhase::WaitingForPlayer {
            return Err(format!("Unexpected combat phase {:?}", combat.phase));
        }
        let rctx = self.run_context_vector();
        let row = encode_combat_row(&dec.observation, combat, &dec.choices, &rctx)?;
        self.pending_combat = Some(row);
        Ok(())
    }

    pub fn encode_for_macro(&mut self) -> Result<(), String> {
        let dec = self.decision.as_ref().ok_or("Missing decision")?;
        let shop_fin = self.finished_shop
            == Some((dec.observation.context.act, dec.observation.context.floor));
        let row = encode_macro_row(
            &dec.observation,
            &dec.choices,
            self.previous_macro_kind,
            shop_fin,
            &self.closed_cards,
            true,
        )?;
        self.pending_macro = Some(row);
        Ok(())
    }

    pub fn apply_model_choice(
        &mut self,
        is_macro: bool,
        choice: usize,
        log_prob: f32,
        p_smith: Option<f64>,
        record_steps: bool,
        max_actions: usize,
    ) {
        if record_steps {
            let r_init = self.pending_reward;
            self.pending_reward = 0.0;
            if is_macro {
                if let Some(row) = self.pending_macro.take() {
                    self.steps.push(RecordedStep::Macro {
                        row,
                        action: choice as i64,
                        log_prob,
                        reward: r_init,
                    });
                }
            } else if let Some(row) = self.pending_combat.take() {
                self.steps.push(RecordedStep::Combat {
                    row: Box::new(row),
                    action: choice as i64,
                    log_prob,
                    reward: r_init,
                });
            }
        } else {
            self.pending_combat = None;
            self.pending_macro = None;
            self.pending_reward = 0.0;
        }

        let res = catch_unwind(AssertUnwindSafe(|| {
            self.apply_action_inner(choice, p_smith);
            if self.done.is_none() {
                // Fast combat continuation: if still in combat WaitingForPlayer, stay in combat loop
                loop {
                    let stay_combat = match &self.decision {
                        Some(d) => matches!(
                            &d.observation.screen,
                            FairRunScreen::Combat(c) if c.phase == FairCombatPhase::WaitingForPlayer
                        ),
                        None => false,
                    };
                    if stay_combat {
                        // Ensure progress/room_kind are synced immediately on macro -> combat entry
                        if !self.in_combat
                            && self.update_public_progress_and_check_terminal(max_actions)
                        {
                            return;
                        }
                        let n_act = self.decision.as_ref().unwrap().choices.len();
                        if n_act == 0 {
                            self.finish(
                                "error",
                                None,
                                Some("Invalid terminal boundary: 0 combat actions".to_owned()),
                            );
                            return;
                        }
                        if self.accepted >= max_actions {
                            self.finish(
                                "cutoff",
                                None,
                                Some(format!("Action budget {max_actions} exhausted")),
                            );
                            return;
                        }
                        if n_act == 1 {
                            self.apply_action_inner(0, None);
                            if self.done.is_some() {
                                return;
                            }
                            continue;
                        }
                        return;
                    }
                    // Macro / terminal / combat exit -> full advance_forced
                    self.advance_forced_safe(max_actions);
                    return;
                }
            }
        }));
        if let Err(payload) = res {
            if self.done.is_none() {
                let msg = panic_payload_string(payload);
                self.finish(
                    "error",
                    None,
                    Some(format!("Panic during step_wave: {msg}")),
                );
            }
        }
    }
}

pub enum ActiveWave {
    None,
    Combat(Vec<usize>),
    Macro(Vec<usize>),
}

pub struct FinishedBatch {
    pub episodes: Vec<EpisodeSummary>,
    pub combat_batch: Option<PackedCombatBatch>,
    pub combat_actions: Vec<i64>,
    pub combat_log_probs: Vec<f32>,
    pub combat_returns: Vec<f32>,
    pub macro_batch: Option<PackedMacroBatch>,
    pub macro_actions: Vec<i64>,
    pub macro_log_probs: Vec<f32>,
    pub macro_returns: Vec<f32>,
    pub step_is_macro: Vec<u8>,
    pub step_rewards: Vec<f32>,
    pub step_dones: Vec<u8>,
}

pub struct NativeRolloutPool {
    workers: WorkerPool,
    runners: Vec<Option<EpisodeRunner>>,
    active_wave: ActiveWave,
    max_actions: usize,
    record_steps: bool,
    greedy: bool,
}

impl NativeRolloutPool {
    pub fn new(num_threads: usize) -> Self {
        Self {
            workers: WorkerPool::new(num_threads),
            runners: Vec::new(),
            active_wave: ActiveWave::None,
            max_actions: 4000,
            record_steps: true,
            greedy: false,
        }
    }

    pub fn num_threads(&self) -> usize {
        self.workers.num_threads()
    }

    fn reset_after_timeout(&mut self) {
        self.runners.clear();
        self.active_wave = ActiveWave::None;
    }

    pub fn start_batch(
        &mut self,
        seeds: Vec<String>,
        policy_seeds: Vec<u64>,
        cfg: BatchConfig,
        timeout: Option<Duration>,
    ) -> Result<(), RolloutError> {
        if seeds.len() != policy_seeds.len() {
            return Err(RolloutError::Message(
                "seeds and policy_seeds must have identical lengths".to_owned(),
            ));
        }
        self.max_actions = cfg.max_actions;
        self.record_steps = cfg.record_steps;
        self.greedy = cfg.greedy;
        self.active_wave = ActiveWave::None;

        let jobs: Vec<(usize, String, u64)> = seeds
            .into_iter()
            .zip(policy_seeds)
            .enumerate()
            .map(|(i, (s, ps))| (i, s, ps))
            .collect();

        let started = match self
            .workers
            .par_map_timeout(jobs, timeout, move |(i, seed, pseed)| {
                EpisodeRunner::start(
                    i,
                    seed,
                    pseed,
                    cfg.objective,
                    cfg.max_actions,
                    cfg.env_master_seed,
                )
            }) {
            Ok(v) => v,
            Err(PoolError::Timeout) => {
                self.reset_after_timeout();
                return Err(RolloutError::Timeout);
            }
            Err(e) => return Err(e.into()),
        };
        self.runners = started.into_iter().map(Some).collect();
        Ok(())
    }

    /// Encode the next wave in parallel across persistent threads.
    /// Returns `Ok(None)` when all episodes are finished.
    pub fn next_wave(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Option<WaveBatch>, RolloutError> {
        loop {
            let mut combat_idx = Vec::new();
            let mut macro_idx = Vec::new();
            for (i, slot) in self.runners.iter().enumerate() {
                if let Some(r) = slot {
                    if r.done.is_none() {
                        if r.in_combat {
                            combat_idx.push(i);
                        } else {
                            macro_idx.push(i);
                        }
                    }
                }
            }
            if combat_idx.is_empty() && macro_idx.is_empty() {
                self.active_wave = ActiveWave::None;
                return Ok(None);
            }

            let is_macro = macro_idx.len() > combat_idx.len();
            let wave_indices = if is_macro { macro_idx } else { combat_idx };
            let greedy = self.greedy;

            let wave_runners: Vec<EpisodeRunner> = wave_indices
                .iter()
                .map(|&i| self.runners[i].take().expect("runner slot occupied"))
                .collect();

            // Encode wave in parallel, catching any encoder error or panic so the episode
            // finishes as `error` and quarantines the batch cleanly instead of poisoning the pool.
            let encoded = match self
                .workers
                .par_map_timeout(wave_runners, timeout, move |mut r| {
                    let enc_res = catch_unwind(AssertUnwindSafe(|| {
                        if is_macro {
                            r.encode_for_macro()
                        } else {
                            r.encode_for_combat()
                        }
                    }));
                    let u_res = match enc_res {
                        Ok(Ok(())) => {
                            let u = if greedy {
                                (0.0f32, 0.0f32)
                            } else if is_macro {
                                (r.py_rng.random_f32(), r.py_rng.random_f32())
                            } else {
                                (r.py_rng.random_f32(), 0.0f32)
                            };
                            Ok(u)
                        }
                        Ok(Err(msg)) => Err(msg),
                        Err(payload) => Err(format!(
                            "Panic during {} encoding: {}",
                            if is_macro { "macro" } else { "combat" },
                            panic_payload_string(payload)
                        )),
                    };
                    if let Err(msg) = &u_res {
                        r.finish("error", None, Some(msg.clone()));
                    }
                    (r, u_res)
                }) {
                Ok(v) => v,
                Err(PoolError::Timeout) => {
                    self.reset_after_timeout();
                    return Err(RolloutError::Timeout);
                }
                Err(e) => return Err(e.into()),
            };

            let mut active_indices = Vec::with_capacity(wave_indices.len());
            let mut uniforms = if greedy {
                Vec::new()
            } else {
                Vec::with_capacity(wave_indices.len() * if is_macro { 2 } else { 1 })
            };
            for (r, res) in encoded {
                let idx = r.ep_idx;
                if let Ok((u0, u1)) = res {
                    active_indices.push(idx);
                    if !greedy {
                        uniforms.push(u0);
                        if is_macro {
                            uniforms.push(u1);
                        }
                    }
                }
                self.runners[idx] = Some(r);
            }

            if active_indices.is_empty() {
                continue;
            }

            if is_macro {
                let rows: Vec<&MacroRow> = active_indices
                    .iter()
                    .map(|&i| {
                        self.runners[i]
                            .as_ref()
                            .unwrap()
                            .pending_macro
                            .as_ref()
                            .unwrap()
                    })
                    .collect();
                let packed = pack_macro_rows(&rows);
                self.active_wave = ActiveWave::Macro(active_indices.clone());
                return Ok(Some(WaveBatch {
                    is_macro: true,
                    combat: None,
                    macro_batch: Some(packed),
                    uniforms,
                    ep_indices: active_indices,
                }));
            } else {
                let rows: Vec<&CombatRow> = active_indices
                    .iter()
                    .map(|&i| {
                        self.runners[i]
                            .as_ref()
                            .unwrap()
                            .pending_combat
                            .as_ref()
                            .unwrap()
                    })
                    .collect();
                let packed = pack_combat_rows(&rows);
                self.active_wave = ActiveWave::Combat(active_indices.clone());
                return Ok(Some(WaveBatch {
                    is_macro: false,
                    combat: Some(packed),
                    macro_batch: None,
                    uniforms,
                    ep_indices: active_indices,
                }));
            }
        }
    }

    pub fn step_wave(
        &mut self,
        choices: Vec<usize>,
        log_probs: Vec<f32>,
        p_smiths: Option<Vec<Option<f64>>>,
        timeout: Option<Duration>,
    ) -> Result<(), RolloutError> {
        let (is_macro, wave_indices) =
            match std::mem::replace(&mut self.active_wave, ActiveWave::None) {
                ActiveWave::Combat(v) => (false, v),
                ActiveWave::Macro(v) => (true, v),
                ActiveWave::None => {
                    return Err(RolloutError::Message(
                        "step_wave called with no active wave".to_owned(),
                    ))
                }
            };
        if choices.len() != wave_indices.len() || log_probs.len() != wave_indices.len() {
            return Err(RolloutError::Message(
                "choices/log_probs length mismatch with active wave".to_owned(),
            ));
        }
        let ps_vec: Vec<Option<f64>> = match p_smiths {
            Some(v) => {
                if v.len() != wave_indices.len() {
                    return Err(RolloutError::Message(
                        "p_smiths length mismatch with active wave".to_owned(),
                    ));
                }
                v
            }
            None => vec![None; wave_indices.len()],
        };

        let jobs: Vec<(EpisodeRunner, usize, f32, Option<f64>)> = wave_indices
            .into_iter()
            .zip(choices)
            .zip(log_probs)
            .zip(ps_vec)
            .map(|(((i, ch), lp), ps)| (self.runners[i].take().expect("runner slot"), ch, lp, ps))
            .collect();

        let record_steps = self.record_steps;
        let max_actions = self.max_actions;
        let stepped =
            match self
                .workers
                .par_map_timeout(jobs, timeout, move |(mut r, ch, lp, ps)| {
                    r.apply_model_choice(is_macro, ch, lp, ps, record_steps, max_actions);
                    r
                }) {
                Ok(v) => v,
                Err(PoolError::Timeout) => {
                    self.reset_after_timeout();
                    return Err(RolloutError::Timeout);
                }
                Err(e) => return Err(e.into()),
            };
        for r in stepped {
            let idx = r.ep_idx;
            self.runners[idx] = Some(r);
        }
        Ok(())
    }

    pub fn finish_batch(&mut self) -> Result<FinishedBatch, String> {
        let runners: Vec<EpisodeRunner> = self.runners.drain(..).flatten().collect();
        let mut episodes = Vec::with_capacity(runners.len());
        let mut any_incomplete = false;
        for r in &runners {
            let ep = r
                .done
                .clone()
                .ok_or_else(|| format!("Episode {} not finished", r.ep_idx))?;
            if ep.total_reward.is_none() {
                any_incomplete = true;
            }
            episodes.push(ep);
        }

        if !self.record_steps || any_incomplete {
            return Ok(FinishedBatch {
                episodes,
                combat_batch: None,
                combat_actions: Vec::new(),
                combat_log_probs: Vec::new(),
                combat_returns: Vec::new(),
                macro_batch: None,
                macro_actions: Vec::new(),
                macro_log_probs: Vec::new(),
                macro_returns: Vec::new(),
                step_is_macro: Vec::new(),
                step_rewards: Vec::new(),
                step_dones: Vec::new(),
            });
        }

        let mut c_rows: Vec<&CombatRow> = Vec::new();
        let mut c_actions = Vec::new();
        let mut c_lps = Vec::new();
        let mut c_rets = Vec::new();
        let mut m_rows: Vec<&MacroRow> = Vec::new();
        let mut m_actions = Vec::new();
        let mut m_lps = Vec::new();
        let mut m_rets = Vec::new();
        let mut step_is_macro = Vec::new();
        let mut step_rewards = Vec::new();
        let mut step_dones = Vec::new();

        for (r, ep) in runners.iter().zip(episodes.iter()) {
            let n_steps = r.steps.len();
            let total_rew = ep.total_reward.unwrap();
            let mut running = 0.0f64;
            let mut step_returns = vec![0.0f64; n_steps];
            for t in (0..n_steps).rev() {
                running += r.steps[t].reward();
                step_returns[t] = running;
            }
            if n_steps > 0 {
                let diff = (step_returns[0] - total_rew).abs();
                if diff > 1e-6 && diff > 1e-5 * total_rew.abs() {
                    return Err(format!(
                        "Return-to-go mismatch: G_0={} vs total={}",
                        step_returns[0], total_rew
                    ));
                }
            }
            for (t, (st, &ret)) in r.steps.iter().zip(step_returns.iter()).enumerate() {
                step_rewards.push(st.reward() as f32);
                step_dones.push(u8::from(t == n_steps - 1));
                match st {
                    RecordedStep::Combat {
                        row,
                        action,
                        log_prob,
                        ..
                    } => {
                        step_is_macro.push(0);
                        c_rows.push(row);
                        c_actions.push(*action);
                        c_lps.push(*log_prob);
                        c_rets.push(ret as f32);
                    }
                    RecordedStep::Macro {
                        row,
                        action,
                        log_prob,
                        ..
                    } => {
                        step_is_macro.push(1);
                        m_rows.push(row);
                        m_actions.push(*action);
                        m_lps.push(*log_prob);
                        m_rets.push(ret as f32);
                    }
                }
            }
        }

        let combat_batch = if c_rows.is_empty() {
            None
        } else {
            Some(pack_combat_rows(&c_rows))
        };
        let macro_batch = if m_rows.is_empty() {
            None
        } else {
            Some(pack_macro_rows(&m_rows))
        };

        Ok(FinishedBatch {
            episodes,
            combat_batch,
            combat_actions: c_actions,
            combat_log_probs: c_lps,
            combat_returns: c_rets,
            macro_batch,
            macro_actions: m_actions,
            macro_log_probs: m_lps,
            macro_returns: m_rets,
            step_is_macro,
            step_rewards,
            step_dones,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_runs_complete_episodes_and_quarantines_cutoff() {
        let mut pool = NativeRolloutPool::new(2);
        // 1. Cutoff at max_actions=2 quarantines trajectory buffers
        pool.start_batch(
            vec!["1001".to_owned(), "1002".to_owned()],
            vec![1, 2],
            BatchConfig {
                objective: Objective::Act1,
                max_actions: 2,
                env_master_seed: 20261230,
                record_steps: true,
                greedy: true,
            },
            Some(Duration::from_secs(10)),
        )
        .expect("start_batch should succeed");
        while let Some(wave) = pool.next_wave(Some(Duration::from_secs(10))).unwrap() {
            let n = wave.ep_indices.len();
            let choices = if let Some(mb) = &wave.macro_batch {
                (0..n)
                    .map(|i| {
                        let base = i * mb.max_c;
                        (0..mb.max_c)
                            .find(|&c| mb.other_mask[base + c] != 0 || mb.smith_mask[base + c] != 0)
                            .unwrap_or(0)
                    })
                    .collect()
            } else {
                let cb = wave.combat.as_ref().unwrap();
                (0..n)
                    .map(|i| {
                        let base = i * cb.max_a;
                        (0..cb.max_a)
                            .find(|&a| cb.cand_valid[base + a] != 0)
                            .unwrap_or(0)
                    })
                    .collect()
            };
            pool.step_wave(choices, vec![0.0; n], None, Some(Duration::from_secs(10)))
                .unwrap();
        }
        let fin = pool.finish_batch().unwrap();
        assert_eq!(fin.episodes.len(), 2);
        assert!(fin.episodes.iter().any(|e| e.status == "cutoff"));
        assert!(fin.combat_batch.is_none());
        assert!(fin.macro_batch.is_none());

        // 2. Subsequent normal batch succeeds cleanly
        pool.start_batch(
            vec!["1001".to_owned()],
            vec![1],
            BatchConfig {
                objective: Objective::Act1,
                max_actions: 1500,
                env_master_seed: 20261230,
                record_steps: true,
                greedy: true,
            },
            Some(Duration::from_secs(30)),
        )
        .unwrap();
        while let Some(wave) = pool.next_wave(Some(Duration::from_secs(30))).unwrap() {
            let n = wave.ep_indices.len();
            let choices = if let Some(mb) = &wave.macro_batch {
                (0..n)
                    .map(|i| {
                        let base = i * mb.max_c;
                        (0..mb.max_c)
                            .find(|&c| mb.other_mask[base + c] != 0 || mb.smith_mask[base + c] != 0)
                            .unwrap_or(0)
                    })
                    .collect()
            } else {
                let cb = wave.combat.as_ref().unwrap();
                (0..n)
                    .map(|i| {
                        let base = i * cb.max_a;
                        (0..cb.max_a)
                            .find(|&a| cb.cand_valid[base + a] != 0)
                            .unwrap_or(0)
                    })
                    .collect()
            };
            pool.step_wave(choices, vec![0.0; n], None, Some(Duration::from_secs(30)))
                .unwrap();
        }
        let fin2 = pool.finish_batch().unwrap();
        assert_eq!(fin2.episodes.len(), 1);
        assert!(fin2.episodes[0].total_reward.is_some());
        assert!(!fin2.step_rewards.is_empty());
    }
}
