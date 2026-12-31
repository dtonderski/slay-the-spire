#![forbid(unsafe_code)]
//! Native Rust rollout pool + fair combat/macro observation encoders for RL training.
//! Consumes ONLY `sts_env`'s public fair API; never imports `sts_core`.

mod combat_enc;
mod crypto_rng;
mod macro_enc;
mod pool;
mod thread_pool;
mod vocab;

use std::time::Duration;

use pyo3::exceptions::{PyTimeoutError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList};

use crate::combat_enc::PackedCombatBatch;
use crate::crypto_rng::{blake2b_8_u64_le, episode_environment_seed, PyRandom};
use crate::macro_enc::PackedMacroBatch;
use crate::pool::{BatchConfig, EpisodeSummary, NativeRolloutPool, Objective, RolloutError};

fn rollout_err_to_py(err: RolloutError) -> PyErr {
    match err {
        RolloutError::Timeout => PyTimeoutError::new_err("Native rollout worker timed out"),
        RolloutError::Message(msg) => PyValueError::new_err(msg),
    }
}

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn i64_to_pybytes<'py>(py: Python<'py>, data: &[i64]) -> PyResult<Bound<'py, PyBytes>> {
    PyBytes::new_with(py, data.len() * 8, |buf| {
        for (dst, &val) in buf.as_chunks_mut::<8>().0.iter_mut().zip(data.iter()) {
            *dst = val.to_ne_bytes();
        }
        Ok(())
    })
}

fn f32_to_pybytes<'py>(py: Python<'py>, data: &[f32]) -> PyResult<Bound<'py, PyBytes>> {
    PyBytes::new_with(py, data.len() * 4, |buf| {
        for (dst, &val) in buf.as_chunks_mut::<4>().0.iter_mut().zip(data.iter()) {
            *dst = val.to_ne_bytes();
        }
        Ok(())
    })
}

fn u8_to_pybytes<'py>(py: Python<'py>, data: &[u8]) -> Bound<'py, PyBytes> {
    PyBytes::new(py, data)
}

fn extend_i64_ne(out: &mut Vec<u8>, data: &[i64]) {
    for &val in data {
        out.extend_from_slice(&val.to_ne_bytes());
    }
}

fn extend_f32_ne(out: &mut Vec<u8>, data: &[f32]) {
    for &val in data {
        out.extend_from_slice(&val.to_ne_bytes());
    }
}

fn combat_batch_to_py<'py>(py: Python<'py>, b: &PackedCombatBatch) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("bsize", b.bsize)?;
    d.set_item("max_h", b.max_h)?;
    d.set_item("max_p", b.max_p)?;
    d.set_item("max_s", b.max_s)?;
    d.set_item("max_e", b.max_e)?;
    d.set_item("st_w", b.st_w)?;
    d.set_item("max_r", b.max_r)?;
    d.set_item("max_po", b.max_po)?;
    d.set_item("max_a", b.max_a)?;
    d.set_item("has_stasis", b.has_stasis)?;
    d.set_item("has_potion_act", b.has_potion_act)?;
    d.set_item("has_pile_dups", b.has_pile_dups)?;

    // Pack all fields into 3 contiguous flat buffers (one per dtype) -> 1 H2D copy per dtype, zero Python concat!
    let f32_len = b.p_vec.len()
        + b.hand_state.len()
        + b.pile_state.len()
        + b.pile_log_count.len()
        + b.sel_state.len()
        + b.sel_flags.len()
        + b.e_state.len()
        + b.stasis_state.len()
        + b.r_vals.len()
        + b.cand_has_target.len();
    let mut f32_bytes = Vec::with_capacity(f32_len * 4);
    extend_f32_ne(&mut f32_bytes, &b.p_vec);
    extend_f32_ne(&mut f32_bytes, &b.hand_state);
    extend_f32_ne(&mut f32_bytes, &b.pile_state);
    extend_f32_ne(&mut f32_bytes, &b.pile_log_count);
    extend_f32_ne(&mut f32_bytes, &b.sel_state);
    extend_f32_ne(&mut f32_bytes, &b.sel_flags);
    extend_f32_ne(&mut f32_bytes, &b.e_state);
    extend_f32_ne(&mut f32_bytes, &b.stasis_state);
    extend_f32_ne(&mut f32_bytes, &b.r_vals);
    extend_f32_ne(&mut f32_bytes, &b.cand_has_target);

    let i64_len = b.sel_kind.len()
        + b.hand_ids.len()
        + b.pile_ids.len()
        + b.pile_group.len()
        + b.sel_ids.len()
        + b.e_ids.len()
        + b.stasis_ids.len()
        + b.r_ids.len()
        + b.po_ids.len()
        + b.cand_kind.len()
        + b.cand_slot.len()
        + b.cand_target.len();
    let mut i64_bytes = Vec::with_capacity(i64_len * 8);
    extend_i64_ne(&mut i64_bytes, &b.sel_kind);
    extend_i64_ne(&mut i64_bytes, &b.hand_ids);
    extend_i64_ne(&mut i64_bytes, &b.pile_ids);
    extend_i64_ne(&mut i64_bytes, &b.pile_group);
    extend_i64_ne(&mut i64_bytes, &b.sel_ids);
    extend_i64_ne(&mut i64_bytes, &b.e_ids);
    extend_i64_ne(&mut i64_bytes, &b.stasis_ids);
    extend_i64_ne(&mut i64_bytes, &b.r_ids);
    extend_i64_ne(&mut i64_bytes, &b.po_ids);
    extend_i64_ne(&mut i64_bytes, &b.cand_kind);
    extend_i64_ne(&mut i64_bytes, &b.cand_slot);
    extend_i64_ne(&mut i64_bytes, &b.cand_target);

    let u8_len = b.hand_valid.len()
        + b.pile_valid.len()
        + b.sel_valid.len()
        + b.e_valid.len()
        + b.stasis_valid.len()
        + b.r_valid.len()
        + b.po_valid.len()
        + b.cand_valid.len();
    let mut u8_bytes = Vec::with_capacity(u8_len);
    u8_bytes.extend_from_slice(&b.hand_valid);
    u8_bytes.extend_from_slice(&b.pile_valid);
    u8_bytes.extend_from_slice(&b.sel_valid);
    u8_bytes.extend_from_slice(&b.e_valid);
    u8_bytes.extend_from_slice(&b.stasis_valid);
    u8_bytes.extend_from_slice(&b.r_valid);
    u8_bytes.extend_from_slice(&b.po_valid);
    u8_bytes.extend_from_slice(&b.cand_valid);

    let lens_len = b.lens_hand.len() * 8;
    let mut lens_bytes = Vec::with_capacity(lens_len * 8);
    extend_i64_ne(&mut lens_bytes, &b.lens_hand);
    extend_i64_ne(&mut lens_bytes, &b.lens_pile);
    extend_i64_ne(&mut lens_bytes, &b.lens_sel);
    extend_i64_ne(&mut lens_bytes, &b.lens_e);
    extend_i64_ne(&mut lens_bytes, &b.lens_r);
    extend_i64_ne(&mut lens_bytes, &b.lens_po);
    extend_i64_ne(&mut lens_bytes, &b.lens_cand);
    extend_i64_ne(&mut lens_bytes, &b.lens_total);

    d.set_item("f32_buf", PyBytes::new(py, &f32_bytes))?;
    d.set_item("i64_buf", PyBytes::new(py, &i64_bytes))?;
    d.set_item("u8_buf", PyBytes::new(py, &u8_bytes))?;
    d.set_item("lens_buf", PyBytes::new(py, &lens_bytes))?;
    Ok(d)
}

fn macro_batch_to_py<'py>(py: Python<'py>, b: &PackedMacroBatch) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("bsize", b.bsize)?;
    d.set_item("max_t", b.max_t)?;
    d.set_item("max_c", b.max_c)?;

    let mut i64_bytes = Vec::with_capacity((b.ids.len() + b.cand_pos.len()) * 8);
    extend_i64_ne(&mut i64_bytes, &b.ids);
    extend_i64_ne(&mut i64_bytes, &b.cand_pos);

    let u8_len = b.padding.len()
        + b.other_mask.len()
        + b.smith_mask.len()
        + b.safe_smith_mask.len()
        + b.has_smith.len();
    let mut u8_bytes = Vec::with_capacity(u8_len);
    u8_bytes.extend_from_slice(&b.padding);
    u8_bytes.extend_from_slice(&b.other_mask);
    u8_bytes.extend_from_slice(&b.smith_mask);
    u8_bytes.extend_from_slice(&b.safe_smith_mask);
    u8_bytes.extend_from_slice(&b.has_smith);

    let mut lens_bytes = Vec::with_capacity((b.token_lengths.len() + b.cand_lengths.len()) * 8);
    extend_i64_ne(&mut lens_bytes, &b.token_lengths);
    extend_i64_ne(&mut lens_bytes, &b.cand_lengths);

    d.set_item("f32_buf", f32_to_pybytes(py, &b.numbers)?)?;
    d.set_item("i64_buf", PyBytes::new(py, &i64_bytes))?;
    d.set_item("u8_buf", PyBytes::new(py, &u8_bytes))?;
    d.set_item("lens_buf", PyBytes::new(py, &lens_bytes))?;
    Ok(d)
}

fn episode_to_py<'py>(py: Python<'py>, ep: &EpisodeSummary) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("seed", &ep.seed)?;
    d.set_item("status", ep.status)?;
    d.set_item("total_reward", ep.total_reward)?;
    d.set_item("accepted_actions", ep.accepted_actions)?;
    d.set_item("furthest_act1_floor", ep.furthest_act1_floor)?;
    d.set_item("final_deck_size", ep.final_deck_size)?;
    d.set_item("final_upgrades", ep.final_upgrades)?;
    d.set_item("error", &ep.error)?;

    let b = PyDict::new(py);
    b.set_item("rest_heal_by_band", ep.behavior.rest_heal_by_band.to_vec())?;
    b.set_item("rest_opp_by_band", ep.behavior.rest_opp_by_band.to_vec())?;
    b.set_item("rest_smith", ep.behavior.rest_smith)?;
    b.set_item("rest_total", ep.behavior.rest_total)?;
    b.set_item("rest_opt_smith", ep.behavior.rest_opt_smith)?;
    b.set_item("rest_opt_total", ep.behavior.rest_opt_total)?;
    b.set_item("rest_opt_p_smith_sum", ep.behavior.rest_opt_p_smith_sum)?;
    b.set_item(
        "rest_opt_p_smith_by_band",
        ep.behavior.rest_opt_p_smith_by_band.to_vec(),
    )?;
    b.set_item(
        "rest_opt_count_by_band",
        ep.behavior.rest_opt_count_by_band.to_vec(),
    )?;
    b.set_item("rest_fullhp_opt_heal", ep.behavior.rest_fullhp_opt_heal)?;
    b.set_item("rest_fullhp_opt_total", ep.behavior.rest_fullhp_opt_total)?;
    b.set_item(
        "rest_fullhp_p_smith_sum",
        ep.behavior.rest_fullhp_p_smith_sum,
    )?;
    b.set_item("card_taken", ep.behavior.card_taken)?;
    b.set_item("card_closed", ep.behavior.card_closed)?;
    b.set_item("map_nodes", ep.behavior.map_nodes)?;
    b.set_item("elite_nodes", ep.behavior.elite_nodes)?;
    b.set_item("combat_potions_used", ep.behavior.combat_potions_used)?;
    b.set_item("shop_removes", ep.behavior.shop_removes)?;
    d.set_item("behavior", b)?;

    let p = PyDict::new(py);
    p.set_item("furthest_floor", ep.progress.furthest_floor)?;
    p.set_item("furthest_act", ep.progress.furthest_act)?;
    p.set_item("acts_cleared", ep.progress.acts_cleared)?;
    p.set_item("ruby_seen", ep.progress.ruby_seen)?;
    p.set_item("emerald_seen", ep.progress.emerald_seen)?;
    p.set_item("sapphire_seen", ep.progress.sapphire_seen)?;
    p.set_item("heart_reached", ep.progress.heart_reached)?;
    d.set_item("progress", p)?;
    Ok(d)
}

#[pyclass(unsendable)]
pub struct RolloutPool {
    inner: NativeRolloutPool,
}

#[pymethods]
impl RolloutPool {
    #[new]
    #[pyo3(signature = (num_threads = None))]
    fn new(num_threads: Option<usize>) -> Self {
        let threads = num_threads.unwrap_or_else(|| {
            std::env::var("STS_NUMERIC_THREADS")
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .filter(|&n| n > 0)
                .unwrap_or_else(|| {
                    std::thread::available_parallelism()
                        .map_or(1, usize::from)
                        .div_ceil(2)
                })
        });
        Self {
            inner: NativeRolloutPool::new(threads),
        }
    }

    #[getter]
    fn num_threads(&self) -> usize {
        self.inner.num_threads()
    }

    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (seeds, policy_seeds, objective = "heart", max_actions = 4000, env_master_seed = 20261230, record_steps = true, greedy = false, timeout_ms = None))]
    fn start_batch(
        &mut self,
        py: Python<'_>,
        seeds: Vec<String>,
        policy_seeds: Vec<u64>,
        objective: &str,
        max_actions: usize,
        env_master_seed: i64,
        record_steps: bool,
        greedy: bool,
        timeout_ms: Option<u64>,
    ) -> PyResult<()> {
        let cfg = BatchConfig {
            objective: Objective::parse(objective).map_err(PyValueError::new_err)?,
            max_actions,
            env_master_seed,
            record_steps,
            greedy,
        };
        let timeout = timeout_ms.map(Duration::from_millis);
        py.detach(|| self.inner.start_batch(seeds, policy_seeds, cfg, timeout))
            .map_err(rollout_err_to_py)
    }

    #[pyo3(signature = (timeout_ms = None))]
    fn next_wave<'py>(
        &mut self,
        py: Python<'py>,
        timeout_ms: Option<u64>,
    ) -> PyResult<Option<Py<PyAny>>> {
        let timeout = timeout_ms.map(Duration::from_millis);
        let res = py
            .detach(|| self.inner.next_wave(timeout))
            .map_err(rollout_err_to_py)?;
        let Some(wave) = res else {
            return Ok(None);
        };
        let kind = if wave.is_macro { "macro" } else { "combat" };
        let batch_dict: Py<PyAny> = if let Some(cb) = &wave.combat {
            combat_batch_to_py(py, cb)?.into_any().unbind()
        } else {
            macro_batch_to_py(py, wave.macro_batch.as_ref().unwrap())?
                .into_any()
                .unbind()
        };
        let u_bytes = f32_to_pybytes(py, &wave.uniforms)?;
        Ok(Some(
            (kind, batch_dict, u_bytes, wave.ep_indices)
                .into_pyobject(py)?
                .into_any()
                .unbind(),
        ))
    }

    #[pyo3(signature = (choices, log_probs, p_smiths = None, timeout_ms = None))]
    fn step_wave(
        &mut self,
        py: Python<'_>,
        choices: Vec<usize>,
        log_probs: Vec<f32>,
        p_smiths: Option<Vec<Option<f64>>>,
        timeout_ms: Option<u64>,
    ) -> PyResult<()> {
        let timeout = timeout_ms.map(Duration::from_millis);
        py.detach(|| self.inner.step_wave(choices, log_probs, p_smiths, timeout))
            .map_err(rollout_err_to_py)
    }

    fn finish_batch<'py>(&mut self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let fin = py
            .detach(|| self.inner.finish_batch())
            .map_err(PyValueError::new_err)?;
        let d = PyDict::new(py);
        let ep_list = PyList::empty(py);
        for ep in &fin.episodes {
            ep_list.append(episode_to_py(py, ep)?)?;
        }
        d.set_item("episodes", ep_list)?;
        match &fin.combat_batch {
            Some(cb) => d.set_item("combat_batch", combat_batch_to_py(py, cb)?)?,
            None => d.set_item("combat_batch", py.None())?,
        }
        d.set_item("combat_actions", i64_to_pybytes(py, &fin.combat_actions)?)?;
        d.set_item(
            "combat_log_probs",
            f32_to_pybytes(py, &fin.combat_log_probs)?,
        )?;
        d.set_item("combat_returns", f32_to_pybytes(py, &fin.combat_returns)?)?;
        match &fin.macro_batch {
            Some(mb) => d.set_item("macro_batch", macro_batch_to_py(py, mb)?)?,
            None => d.set_item("macro_batch", py.None())?,
        }
        d.set_item("macro_actions", i64_to_pybytes(py, &fin.macro_actions)?)?;
        d.set_item("macro_log_probs", f32_to_pybytes(py, &fin.macro_log_probs)?)?;
        d.set_item("macro_returns", f32_to_pybytes(py, &fin.macro_returns)?)?;
        d.set_item("step_is_macro", u8_to_pybytes(py, &fin.step_is_macro))?;
        d.set_item("step_rewards", f32_to_pybytes(py, &fin.step_rewards)?)?;
        d.set_item("step_dones", u8_to_pybytes(py, &fin.step_dones))?;
        Ok(d)
    }
}

/// Verification helpers to test bit-exact parity of crypto/RNG/vocab against Python.
#[pyfunction]
fn verify_primitives(
    master_seed: i64,
    run_seed: &str,
    pseed: u64,
    text: &str,
) -> (u64, u64, i64, Vec<f64>) {
    let env_seed = episode_environment_seed(master_seed, run_seed);
    let b2 = blake2b_8_u64_le(text.as_bytes());
    let tid = vocab::MacroVocab::global().text_id(text);
    let mut rng = PyRandom::seed_u64(pseed);
    let draws = (0..5).map(|_| rng.random_f64()).collect();
    (env_seed, b2, tid, draws)
}

/// Export Rust vocab tables so Python tests can assert 100% equality with Python enums.
#[pyfunction]
fn vocab_tables<'py>(py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("cards", vocab::CARD_KEYS.to_vec())?;
    d.set_item("monsters", vocab::MONSTER_KEYS.to_vec())?;
    d.set_item("relics", vocab::RELIC_KEYS.to_vec())?;
    d.set_item("potions", vocab::POTION_KEYS.to_vec())?;
    d.set_item("powers", vocab::POWER_KEYS.to_vec())?;
    let mv = vocab::MacroVocab::global();
    let (n_cards, n_relics, n_potions) = mv.counts();
    d.set_item("macro_text0", mv.text0)?;
    d.set_item("macro_n_cards", n_cards)?;
    d.set_item("macro_n_relics", n_relics)?;
    d.set_item("macro_n_potions", n_potions)?;
    Ok(d)
}

#[pymodule]
fn _sts_rollout(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<RolloutPool>()?;
    m.add_function(wrap_pyfunction!(verify_primitives, m)?)?;
    m.add_function(wrap_pyfunction!(vocab_tables, m)?)?;
    Ok(())
}
