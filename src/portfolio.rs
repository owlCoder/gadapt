//! Opt-in native portfolio: a GAdapt run (with restarts) and an IPOP-CMA-ES arm share one exact
//! budget of real objective calls, interleaved by a chunk scheduler. This reproduces the `pf`
//! portfolio prototype as a library API.
//!
//! Prior art: portfolios of evolutionary algorithms (Peng et al. 2010, doi:10.1109/TEVC.2010.2040183;
//! AMALGAM, Vrugt & Robinson 2007, doi:10.1073/pnas.0610471104) and IPOP-CMA-ES (Auger & Hansen 2005,
//! doi:10.1109/CEC.2005.1554902). This is an engineering port, **no novelty claim**.
//!
//! # Threading and budget contract
//!
//! - By default the user objective is only ever called on the calling thread (it may be `FnMut`,
//!   not `Send`). The single opt-in exception is [`run_portfolio_shared`] with
//!   [`PortfolioParams::evaluation_threads`] > 1 (objective `Fn + Sync`): then the CMA arm's
//!   pending generation and the opt-in final re-evaluation are evaluated in batches on up to
//!   that many scoped threads, with fixed result slots applied on the calling thread in call
//!   order, so the run stays bit-deterministic per seed; a worker panic becomes the same
//!   [PortfolioError::Panic] as sequentially.
//! - The GA arm runs in one worker thread; its objective forwards each point through a channel to
//!   the calling thread, which evaluates it and sends back the value. The CMA arm is a step-wise
//!   state machine ([CmaState]) driven directly on the calling thread, so a CMA generation may be
//!   split across scheduler slices exactly as in the prototype.
//! - At most `params.max_evaluations` real objective calls are made; the GA worker is always shut
//!   down (stop flag + closed channels + `join`, and the engine honors the stop flag even while
//!   (re)sampling its initial population — via a crate-private hook, not the public
//!   `GA::set_exit_callback`), so `join` returns promptly even after a panic;
//!   a worker panic becomes [PortfolioError::ArmPanic] and a panic on the calling
//!   thread (objective or CMA numerics) becomes [PortfolioError::Panic] after the worker is joined.
//!   No synthetic objective value is ever counted as a call.
//!
//! # Domain convention
//!
//! The objective receives points in the declared variable domain, like [`GA`]. The GA arm
//! searches that domain directly; the CMA arm works in the normalized unit cube and its points are
//! mapped back with `min + (max - min) * y`, clamped to `[min, max]` so rounding can never leave the
//! declared domain, before the objective call (bit-identical to the prototype when every variable is
//! `[0, 1]`). Only continuous bounded variables (`step == None`, default grid
//! precision, finite `min < max`) are accepted; anything else is a typed
//! [PortfolioError::Configuration].
//!
//! # Seed policy and determinism (same as the stability preset prototype)
//!
//! GA restart `k` uses seed `mix(seed, 200 + k)`; the CMA arm uses `Rng::new(mix(seed, 300))`.
//! `mix` is the splitmix64-style combiner of the stability tool. Given the same seed, a
//! deterministic objective, identical numeric conditions and `ga_options.timeout == None`
//! (as in [`PortfolioParams::s1_preset`]), the whole run — including the complete sequence of evaluated points —
//! is bit-deterministic. With `seed_ga`, the global-best snapshot used to seed a GA restart is
//! requested through the scheduler channel, so it is the scheduler's exact state at that logical
//! point (no race with the CMA arm). A wall-clock `timeout` in `ga_options` is inherently not
//! bit-deterministic and is excluded from the guarantee.
//!
//! # Population bound
//!
//! The CMA population is hard-capped: the base lambda is validated before any call and every
//! IPOP-restart derivative `base * inc^k` saturates at [`MAX_CMA_POPULATION`] (scaled down for
//! large dimensions), so a restart can never trigger an oversized allocation. The confirmed
//! [`PortfolioParams::s1_preset`] configuration never reaches the cap.
use crate::cma::MAX_CMA_DIMENSION;
use crate::{
    CmaState, ExitCriterion, FinalReevaluation, FinalReevaluationReport, FinalReevaluationSamples,
    GeneMutationRate, GeneMutationSelection, GeneticHooks, GridPrecision, Mutation,
    OffspringMutationSelection, Options, PopulationMutationRate, Rng, Variable, GA,
};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvError, Sender, TryRecvError};
use std::sync::Arc;

/// Scheduler and arm parameters of the portfolio. Defaults match the stability preset's scheduler
/// defaults (`pf` without overrides, except `max_evaluations`/`seed` which are run-specific
/// here); note that `ga_options` defaults to a plain [`Options::default`], **not** to the fixed
/// stability configuration — use [`PortfolioParams::s1_preset`] for that.
///
/// # Examples
///
/// ```
/// use gadapt::{run_portfolio, PortfolioParams, Variable};
/// let mut objective = |x: &[f64]| (x[0] - 0.3).powi(2);
/// let vars = [Variable::new(0.0, 1.0, None).unwrap()];
/// let params = PortfolioParams {
///     seed: 7,
///     max_evaluations: 1_000,
///     chunk: 100,
///     ..PortfolioParams::default() // keep every other default
/// };
/// let result = run_portfolio(&mut objective, &vars, &params).unwrap();
/// assert_eq!(result.evaluations, 1_000);
/// assert!(result.best.is_finite());
/// ```
#[derive(Clone, Debug)]
pub struct PortfolioParams {
    /// Base seed of the run; see the module docs for the per-arm seed policy.
    pub seed: u64,
    /// Exact total budget of real objective calls shared by both arms.
    pub max_evaluations: usize,
    /// Template of the GA options for every GA restart. `seed` and `max_evaluations` are overridden
    /// by the portfolio (per-restart seed `mix(seed, 200 + k)`, internal cap = the full budget, or
    /// `max_evaluations - reserve` when [`PortfolioParams::final_reevaluation`] is set, because the
    /// scheduler and the GA arm then run on the search budget and the reserve is spent afterwards;
    /// as in the prototype); every other field is used as given.
    pub ga_options: Options,
    /// Calls per scheduling slice.
    pub chunk: usize,
    /// Minimum long-run share of calls for the trailing arm.
    pub share_min: f64,
    /// Round-robin warm-up calls per arm (the first `2 * warm` calls alternate arms in whole
    /// scheduling slices of `chunk` calls, so when `chunk` does not divide `warm` the split at the
    /// end of the warm-up can differ from `warm` / `warm` by up to one slice).
    pub warm: usize,
    /// Initial CMA step size for global restarts (unit cube).
    pub sigma0: f64,
    /// IPOP multiplier of the CMA population per global restart (`lambda_k = base * inc^k`).
    pub inc: f64,
    /// CMA restarts alternate between uniform starts and the global best (step size `s0`).
    pub from_best: bool,
    /// Step size of the from-best CMA restarts.
    pub s0: f64,
    /// Seed GA restarts (after the first) with the global best as one initial candidate.
    pub seed_ga: bool,
    /// Multiplier of the base CMA population, for both global and from-best restarts.
    pub lambda_mult: f64,
    /// End a CMA restart after at least this many calls, at a complete-generation boundary; 0 disables.
    pub restart_cap: usize,
    /// Prefer the arm with the larger exponentially averaged relative log-progress per call
    /// (EMA weight 0.5) instead of the historical best. Translation-sensitive heuristic.
    pub progress_rate: bool,
    /// Opt-in final re-evaluation over the top-k distinct points seen during the
    /// whole run (default `None` = disabled, the historical behavior). Same semantics
    /// as [`Options::final_reevaluation`] (final re-evaluation): the scheduler
    /// and the GA arm run on `(1 - reserve_fraction) * max_evaluations` calls, then
    /// the top-k distinct seen points — ranked by the observed objective value —
    /// are re-evaluated through the objective (every call charged) and the point
    /// with the smallest mean is returned; `max_evaluations` is never exceeded.
    /// `ga_options.final_reevaluation` must stay `None` (rejected by validation
    /// otherwise). The
    /// report is in [`PortfolioResult::final_reevaluation`]; see [`FinalReevaluation`].
    /// Non-finite observed values are never selected as candidates (they are
    /// failures, as in the CMA arm's fitness ranking and the best-so-far tracking
    /// of this module), and the archive keeps one `(domain point, unit-cube point,
    /// observed value)` entry per served search call, so memory grows linearly
    /// with the search budget: O(`max_evaluations`) entries of `2 * d` `f64` each.
    pub final_reevaluation: Option<FinalReevaluation>,
    /// Opt-in: let distribution means of the CMA arm take part in the final
    /// re-evaluation (default `0` = none, the historical candidate set). Under noise
    /// the best observed points are partly lucky draws, while the mean of a CMA-ES
    /// distribution averages over a whole generation but is never evaluated by the
    /// search itself.
    ///
    /// With `n > 0`, the mean after the last completed generation of each of the up
    /// to `n` latest CMA restarts becomes a candidate (latest restart first, repeated
    /// points once, a restart that observed no finite value is left out). The
    /// remaining places up to [`FinalReevaluation::top_k`] are filled with the best
    /// observed points as before, so the number of candidates, the samples per
    /// candidate and the budget do not change; [`FinalReevaluationReport`] lists the
    /// means first. The search phase is bit-identical to the run without this option.
    /// Requires [`PortfolioParams::final_reevaluation`] and `n <= top_k`, otherwise
    /// the run is rejected before any objective call.
    ///
    /// ```
    /// use gadapt::{
    ///     run_portfolio, FinalReevaluation, FinalReevaluationSamples, PortfolioParams, Variable,
    /// };
    /// let mut objective = |x: &[f64]| x.iter().map(|v| (v - 0.5).powi(2)).sum::<f64>();
    /// let vars = [
    ///     Variable::new(0.0, 1.0, None).unwrap(),
    ///     Variable::new(0.0, 1.0, None).unwrap(),
    /// ];
    /// let params = PortfolioParams {
    ///     seed: 7,
    ///     max_evaluations: 2_000,
    ///     final_reevaluation: Some(FinalReevaluation {
    ///         reserve_fraction: 0.1,
    ///         top_k: 8,
    ///         samples: FinalReevaluationSamples::SplitReserve,
    ///     }),
    ///     final_reevaluation_cma_means: 4,
    ///     ..PortfolioParams::default()
    /// };
    /// let result = run_portfolio(&mut objective, &vars, &params).unwrap();
    /// assert_eq!(result.evaluations, 2_000);
    /// assert_eq!(result.final_reevaluation.unwrap().candidates, 8);
    /// ```
    pub final_reevaluation_cma_means: usize,
    /// Opt-in: score each candidate of the final re-evaluation by the median of its
    /// samples instead of their mean (default `false` = mean, the historical rule).
    /// The median is not moved by a few grossly wrong measurements, and it exists
    /// for noise whose mean does not (Cauchy noise, for example). Under Gaussian
    /// noise it is a noisier estimate than the mean for the same number of samples.
    ///
    /// The candidates, their samples, the budget and the search phase do not change,
    /// only the score. [`FinalReevaluationReport::means`] and
    /// [`FinalReevaluationReport::winner_mean`] then hold medians. An even number of
    /// samples gives the midpoint of the two middle values, and non-finite samples
    /// are left out as with the mean. Requires
    /// [`PortfolioParams::final_reevaluation`], otherwise the run is rejected before
    /// any objective call.
    pub final_reevaluation_median: bool,
    /// Opt-in parallel (batch) evaluation of the CMA arm's generations and of the
    /// opt-in final re-evaluation, for expensive objectives (default `None` = one
    /// thread, the historical sequential flow, bit-identical to previous versions).
    /// `Some(1)` is the same sequential flow; `Some(0)` is rejected by validation
    /// before any objective call. `Some(n)` with `n > 1` takes effect only through
    /// [`run_portfolio_shared`] (objective `Fn + Sync`): each CMA generation pending
    /// in the current scheduler slice is evaluated with `std::thread::scope` over
    /// at most `n` threads — contiguous index slices per thread, fixed result slots,
    /// results applied on the calling thread in the original call order — and the
    /// final re-evaluation is batched the same way. A batch is cut at the scheduler
    /// slice and at the remaining budget exactly like the sequential loop (a
    /// generation larger than the slice is served in several batches; `tell` still
    /// receives the complete generation in order), so the scheduler sees the same
    /// arm counters as sequentially and `max_evaluations` stays exact. The GA arm
    /// stays on its one-point-per-message channel (batching it would need a batch
    /// wire protocol, and the engine-side batch cannot help there because the real
    /// objective is only reachable from the calling thread). For a fixed [`seed`](Self::seed)
    /// the returned [`PortfolioResult`] is bit-identical for any `n`; only the
    /// wall-clock time changes. With plain [`run_portfolio`] (an `FnMut` objective)
    /// the option has no effect: the sequential path runs and
    /// [`PortfolioResult::evaluation_threads_used`] reports `1`. A panic of the
    /// objective in a worker thread becomes the same [`PortfolioError::Panic`] as
    /// sequentially (the first panicking point in call order). The objective must
    /// be a pure `Fn + Sync` function: with `Some(n)`, `n > 1`, it may run on up to
    /// `n` threads and must not rely on call order, thread-local state or external
    /// mutation. `ga_options.evaluation_threads` has no effect on the GA arm (its
    /// objective is a channel forwarder, so the engine falls back to sequential
    /// there). No new dependencies; MSRV 1.70 (`std::thread::scope` is stable since
    /// 1.63).
    ///
    /// ```
    /// use gadapt::{run_portfolio_shared, PortfolioParams, Variable};
    /// let objective = |x: &[f64]| x.iter().map(|v| (v - 0.5).powi(2)).sum::<f64>();
    /// let vars = [
    ///     Variable::new(0.0, 1.0, None).unwrap(),
    ///     Variable::new(0.0, 1.0, None).unwrap(),
    /// ];
    /// let params = PortfolioParams {
    ///     seed: 7,
    ///     max_evaluations: 2_000,
    ///     evaluation_threads: Some(4),
    ///     ..PortfolioParams::default()
    /// };
    /// let result = run_portfolio_shared(&objective, &vars, &params).unwrap();
    /// assert_eq!(result.evaluations, 2_000);
    /// assert_eq!(result.evaluation_threads_used, 4);
    /// assert!(result.best < 0.1);
    /// ```
    pub evaluation_threads: Option<usize>,
}

impl Default for PortfolioParams {
    fn default() -> Self {
        Self {
            seed: 0,
            max_evaluations: 10_000,
            ga_options: Options::default(),
            chunk: 200,
            share_min: 0.2,
            warm: 600,
            sigma0: 0.3,
            inc: 2.0,
            from_best: false,
            s0: 0.05,
            seed_ga: false,
            lambda_mult: 1.0,
            restart_cap: 0,
            progress_rate: false,
            final_reevaluation: None,
            final_reevaluation_cma_means: 0,
            final_reevaluation_median: false,
            evaluation_threads: None,
        }
    }
}

/// Hard upper bound for the CMA population of the portfolio arms. The base lambda is validated
/// against this bound before any objective call, and every IPOP-restart derivative
/// `base * inc^k` saturates at it (dimension-scaled), so a restart can never request an
/// oversized allocation. The fixed [`PortfolioParams::s1_preset`] configuration (`lambda_mult = 4`)
/// stays far below the cap.
pub const MAX_CMA_POPULATION: usize = 1 << 16;

/// Effective CMA population cap for dimension `d`: at most [`MAX_CMA_POPULATION`], and small
/// enough that `lambda * d` candidate vectors stay within a fixed element budget.
fn lambda_cap(d: usize) -> usize {
    MAX_CMA_POPULATION.min((1 << 24) / d.max(1))
}

impl PortfolioParams {
    /// The stability portfolio preset `pf:smin=0.4,chunk=400,lm=4`, including its reference
    /// GA options template ([`s1_ga_options`]). This is **opt-in**: [`PortfolioParams::default`] is
    /// unchanged. `seed` and `max_evaluations` are the run-specific arguments; every GA restart
    /// still overrides the template's `seed`/`max_evaluations` (`mix(seed, 200 + k)` and the
    /// search budget — `max_evaluations - reserve` when [`PortfolioParams::final_reevaluation`]
    /// is set, otherwise the full `max_evaluations`), exactly as in the prototype.
    ///
    /// # Examples
    ///
    /// ```
    /// use gadapt::{run_portfolio, PortfolioParams, Variable};
    /// let mut objective = |x: &[f64]| x.iter().map(|v| (v - 0.5).powi(2)).sum::<f64>();
    /// let vars = [
    ///     Variable::new(0.0, 1.0, None).unwrap(),
    ///     Variable::new(0.0, 1.0, None).unwrap(),
    /// ];
    /// let params = PortfolioParams::s1_preset(7, 2_000);
    /// let result = run_portfolio(&mut objective, &vars, &params).unwrap();
    /// assert_eq!(result.evaluations, 2_000);
    /// assert!(result.best.is_finite());
    /// ```
    pub fn s1_preset(seed: u64, max_evaluations: usize) -> Self {
        Self {
            seed,
            max_evaluations,
            ga_options: s1_ga_options(seed, max_evaluations),
            chunk: 400,
            share_min: 0.4,
            warm: 600,
            sigma0: 0.3,
            inc: 2.0,
            from_best: false,
            s0: 0.05,
            seed_ga: false,
            lambda_mult: 4.0,
            restart_cap: 0,
            progress_rate: false,
            final_reevaluation: None,
            final_reevaluation_cma_means: 0,
            final_reevaluation_median: false,
            evaluation_threads: None,
        }
    }
}

/// The reference GA options template of the stability preset, exposed so that
/// [`PortfolioParams::s1_preset`] reproduces that configuration exactly. `seed` and `max_evaluations` are placeholders
/// here; the portfolio overrides them per GA restart, as in the prototype.
pub fn s1_ga_options(seed: u64, max_evaluations: usize) -> Options {
    Options {
        population_size: 64,
        population_mutation_rates: vec![
            PopulationMutationRate::Random,
            PopulationMutationRate::ColumnarDiversity,
            PopulationMutationRate::CostDiversity,
        ],
        offspring_mutation_selection: OffspringMutationSelection::Mixed,
        gene_mutation_rate: GeneMutationRate::Mixed,
        gene_mutation_selection: GeneMutationSelection::Mixed,
        mutation_operators: Some(vec![
            Mutation::Random,
            Mutation::Normal,
            Mutation::CostDiversityNormal,
        ]),
        population_mutation_fraction: 0.6,
        decision_variable_mutation_fraction: 0.6,
        keep_elitism_percentage: 50.0,
        crossover_probability: 0.5,
        immigration_number: 0,
        ensure_unique_individuals: false,
        exit_criterion: ExitCriterion::Generations,
        number_of_generations: Some(1_000_000 - 1),
        timeout: None,
        max_evaluations: Some(max_evaluations),
        seed,
        ..Options::default()
    }
}

/// Typed error of [run_portfolio].
///
/// # Examples
///
/// ```
/// use gadapt::{run_portfolio, PortfolioError, PortfolioParams, Variable};
/// let mut objective = |x: &[f64]| x[0];
/// // A discrete variable is rejected before any objective call.
/// let vars = [Variable::new(0.0, 1.0, Some(0.5)).unwrap()];
/// let params = PortfolioParams {
///     max_evaluations: 100,
///     ..PortfolioParams::default()
/// };
/// let err = run_portfolio(&mut objective, &vars, &params).unwrap_err();
/// assert!(matches!(err, PortfolioError::Configuration(_)));
/// ```
#[derive(Debug)]
pub enum PortfolioError {
    /// Invalid variables or parameters (e.g. a discrete variable); rejected before any objective call.
    Configuration(String),
    /// The GA worker thread panicked; the thread was joined before this was returned.
    ArmPanic(String),
    /// A panic on the calling thread (user objective or CMA numerics); the worker was joined first.
    Panic(String),
}

impl fmt::Display for PortfolioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration(m) => write!(f, "invalid portfolio configuration: {m}"),
            Self::ArmPanic(m) => write!(f, "portfolio GA arm panicked: {m}"),
            Self::Panic(m) => write!(f, "portfolio run panicked on the calling thread: {m}"),
        }
    }
}
impl std::error::Error for PortfolioError {}

/// Outcome of one [run_portfolio] execution.
///
/// # Examples
///
/// ```
/// use gadapt::{run_portfolio, PortfolioParams, Variable};
/// let mut objective = |x: &[f64]| (x[0] - 0.3).powi(2);
/// let vars = [Variable::new(0.0, 1.0, None).unwrap()];
/// let params = PortfolioParams {
///     seed: 1,
///     max_evaluations: 800,
///     ..PortfolioParams::default()
/// };
/// let result = run_portfolio(&mut objective, &vars, &params).unwrap();
/// assert_eq!(result.evaluations, 800);
/// assert_eq!(result.ga_calls + result.cma_calls, 800);
/// assert!(result.best.is_finite());
/// assert_eq!(result.best_point.as_ref().map(|p| p.len()), Some(1));
/// assert_eq!(result.best_trace.last().map(|(_, f)| *f), Some(result.best));
/// ```
#[derive(Clone, Debug)]
pub struct PortfolioResult {
    /// Real objective calls made; never more than `params.max_evaluations`.
    pub evaluations: usize,
    /// Real calls served to the GA arm.
    pub ga_calls: usize,
    /// Real calls served to the CMA arm.
    pub cma_calls: usize,
    /// GA restarts after the initial run (completed GA runs minus one), read from the
    /// worker's final state **after** `join`; 0 when only the initial run completed.
    pub ga_restarts: usize,
    /// CMA restarts started.
    pub cma_restarts: usize,
    /// Best finite objective value seen (f64::INFINITY if none).
    pub best: f64,
    /// Best point in the declared variable domain, when a finite value was seen.
    pub best_point: Option<Vec<f64>>,
    /// Best-so-far trace: `(1-based call index, best finite value)` on each strict improvement.
    pub best_trace: Vec<(usize, f64)>,
    /// Report of the opt-in final re-evaluation
    /// ([`PortfolioParams::final_reevaluation`]); `None` when disabled. When a winner
    /// exists, `best`/`best_point` describe the winner and `best` is its mean over
    /// the re-evaluation samples (which can exceed the best single observed value of
    /// the search phase); `best_trace` still records every strict improvement seen,
    /// including re-evaluation samples.
    pub final_reevaluation: Option<FinalReevaluationReport>,
    /// Number of threads that actually evaluated objective calls in this run:
    /// `1` means the sequential path. When [`PortfolioParams::evaluation_threads`]
    /// requested more than one thread and the run went through
    /// [`run_portfolio_shared`] (objective `Fn + Sync`) and at least one batch
    /// was dispatched, this is that thread count; otherwise `1` (default flow,
    /// `Some(1)`, or a plain [`run_portfolio`] `FnMut` objective, which cannot be
    /// shared with worker threads).
    pub evaluation_threads_used: usize,
}

/// splitmix64-style combiner of (seed, counter) -> library seed, identical to the stability tooling.
fn mix(seed: u64, k: u64) -> u64 {
    let mut z = seed
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(k.wrapping_mul(0xBF58_476D_1CE4_E5B9))
        .wrapping_add(0x94D0_49BB_1331_11EB);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// (best finite value, best point) in unit-cube coordinates. Only ever touched on the
/// calling thread: the GA worker asks for it through the channel (`GaRequest::SeedBest`),
/// so no lock is needed — a plain field keeps the per-call bookkeeping allocation- and
/// lock-free.
struct SharedBest {
    best: f64,
    point: Option<Vec<f64>>,
}

/// Number of `try_recv` polls before falling back to the blocking `recv` on an arm channel.
///
/// The GA-arm handoff is a strict request/response ping-pong per objective call. Waking a
/// parked thread costs several µs, while the producer typically needs well under a µs, so a
/// bounded spin removes most futex wake-ups from the hot path (`try_recv` on an empty
/// channel is a plain atomic load, no syscall). Message order, blocking and close semantics
/// are exactly those of [`Receiver::recv`], so the served call sequence is unchanged.
const RECV_SPIN_ITERS: usize = 4_096;

/// Bounded `try_recv` spin, then the blocking `recv`; identical semantics to `recv`.
fn recv_spin<T>(rx: &Receiver<T>) -> Result<T, RecvError> {
    for _ in 0..RECV_SPIN_ITERS {
        match rx.try_recv() {
            Ok(v) => return Ok(v),
            Err(TryRecvError::Empty) => std::hint::spin_loop(),
            Err(TryRecvError::Disconnected) => return Err(RecvError),
        }
    }
    rx.recv()
}

struct SeedHooks {
    x: Option<Vec<f64>>,
}
impl GeneticHooks for SeedHooks {
    fn initial_candidate(&mut self, _v: &[Variable], _r: &mut Rng) -> Option<Vec<f64>> {
        self.x.take()
    }
}

/// Request from the GA worker thread to the calling thread.
enum GaRequest {
    /// Evaluate this point (declared variable domain) and return its value.
    Point(Vec<f64>),
    /// `seed_ga` restart: ask for the current global best (unit-cube coordinates). Served by
    /// the scheduler itself, so the snapshot is deterministic (no race on the shared mutex).
    SeedBest,
}

/// Response from the calling thread to the GA worker thread.
enum GaResponse {
    /// Objective value of the last requested point.
    Value(f64),
    /// Current global best in unit-cube coordinates (`None` when nothing finite was seen).
    Best(Option<Vec<f64>>),
}

/// Event returned by [`GaArm::next`].
enum ArmEvent {
    Point(Vec<f64>),
    SeedBest,
    Closed,
}

/// GA arm: a worker thread whose objective forwards points to the calling thread.
struct GaArm {
    req: Option<Receiver<GaRequest>>,
    resp: Option<Sender<GaResponse>>,
    handle: Option<std::thread::JoinHandle<()>>,
    restarts: Arc<AtomicUsize>,
    calls: usize,
    best: f64,
    alive: bool,
}

impl GaArm {
    /// Blocks until the arm asks for something; `Closed` when the arm thread ended.
    fn next(&mut self) -> ArmEvent {
        match recv_spin(self.req.as_ref().unwrap()) {
            Ok(GaRequest::Point(x)) => ArmEvent::Point(x),
            Ok(GaRequest::SeedBest) => ArmEvent::SeedBest,
            Err(_) => {
                self.alive = false;
                ArmEvent::Closed
            }
        }
    }

    /// Cancels the arm, closes both channel directions and joins the worker thread.
    /// The restart counter is read only **after** a successful join, so it reflects the
    /// worker's final state (not a mid-run value). No synthetic objective value is sent as
    /// a cancellation sentinel.
    fn finish(mut self, stop: &AtomicBool) -> Result<(usize, usize), String> {
        stop.store(true, Ordering::SeqCst);
        let calls = self.calls;
        drop(self.resp.take());
        drop(self.req.take());
        match self.handle.take().expect("arm handle").join() {
            Ok(()) => Ok((calls, self.restarts.load(Ordering::SeqCst))),
            Err(payload) => Err(panic_message(payload)),
        }
    }
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else {
        "arm panicked".to_string()
    }
}

/// Outcome of one objective call inside a parallel batch slot.
enum PfSlot {
    Done(f64),
    /// Panic payload caught in the worker thread; re-thrown on the calling
    /// thread (first slot in index order) so the run fails exactly as the
    /// sequential flow.
    Panic(Box<dyn std::any::Any + Send>),
}

/// Parallel batch evaluator over domain points, in fixed slot order.
type BatchEval<'a> = dyn Fn(&[Vec<f64>], usize) -> Vec<PfSlot> + 'a;

/// Evaluate `xs` on at most `threads` scoped threads: each thread gets a
/// contiguous slice of the indices and writes into its own slots, so the
/// result order is fixed and no shared mutable state is touched. Every
/// worker call is wrapped in `catch_unwind`, so the scope itself never
/// panics; the caller re-throws the first panicking slot (index order) on
/// the calling thread, which turns it into the same typed
/// [`PortfolioError::Panic`] as a sequential objective panic.
fn shared_batch_eval<F: Fn(&[f64]) -> f64 + Sync>(
    objective: &F,
    xs: &[Vec<f64>],
    threads: usize,
) -> Vec<PfSlot> {
    let n = xs.len();
    if n == 0 {
        return Vec::new();
    }
    let mut slots: Vec<Option<PfSlot>> = (0..n).map(|_| None).collect();
    let workers = threads.max(1).min(n);
    std::thread::scope(|scope| {
        let mut rest = slots.as_mut_slice();
        let mut base = 0usize;
        for w in 0..workers {
            let len = n / workers + usize::from(w < n % workers);
            let (chunk, tail) = rest.split_at_mut(len);
            rest = tail;
            scope.spawn(move || {
                for (j, slot) in chunk.iter_mut().enumerate() {
                    let x = &xs[base + j];
                    *slot = Some(
                        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            objective(x)
                        })) {
                            Ok(f) => PfSlot::Done(f),
                            Err(payload) => PfSlot::Panic(payload),
                        },
                    );
                }
            });
            base += len;
        }
    });
    slots
        .into_iter()
        .map(|slot| slot.expect("every batch slot is filled"))
        .collect()
}

/// Per-call CMA bookkeeping, shared verbatim by the sequential and the batch
/// path: arm counters/best, shared best (unit-cube coordinates), recorder,
/// re-evaluation archive, and the `tell` feed.
#[allow(clippy::too_many_arguments)]
fn apply_cma_result(
    cma: &mut CmaArm,
    shared: &mut SharedBest,
    rec: &mut Rec,
    archive: &mut Option<&mut Vec<ArchivedPoint>>,
    vars: &[Variable],
    f: f64,
    y: &[f64],
    x: &[f64],
) {
    cma.calls += 1;
    // A non-finite observation is a failure, never "best" (the same rule as
    // `Rec::call` below and `cma::fail_key`): a `-inf` must not become the arm or
    // shared best and later seed a `from_best` / `seed_ga` restart.
    if f.is_finite() && f < cma.best {
        cma.best = f;
    }
    if f.is_finite() && f < shared.best {
        shared.best = f;
        shared.point = Some(y.to_vec());
    }
    rec.call(f, Some(x));
    archive_push(archive, vars, x, f);
    cma.push_f(f);
}

#[allow(clippy::too_many_arguments)]
fn spawn_ga_arm(
    variables: Vec<Variable>,
    template: Options,
    seed: u64,
    budget: usize,
    stop: Arc<AtomicBool>,
    seed_ga: bool,
    err: Arc<std::sync::Mutex<Option<String>>>,
    restarts: Arc<AtomicUsize>,
) -> GaArm {
    let (req_tx, req_rx) = channel::<GaRequest>();
    let (resp_tx, resp_rx) = channel::<GaResponse>();
    let thread_restarts = restarts.clone();
    let handle = std::thread::spawn(move || {
        let mut k = 0u64;
        let mut idle = 0u32;
        let mut real_runs = 0u64;
        while !stop.load(Ordering::SeqCst) {
            let forwarded = Arc::new(AtomicUsize::new(0));
            let fwd = forwarded.clone();
            let mut ga = GA::new(|x: &[f64]| {
                if stop.load(Ordering::SeqCst) {
                    return f64::INFINITY;
                }
                if req_tx.send(GaRequest::Point(x.to_vec())).is_err() {
                    return f64::INFINITY;
                }
                match recv_spin(&resp_rx) {
                    // Count only points the scheduler actually served; a request that
                    // gets no value (stop/closed channels) is synthetic and must not
                    // make the run look real.
                    Ok(GaResponse::Value(f)) => {
                        fwd.fetch_add(1, Ordering::SeqCst);
                        f
                    }
                    _ => f64::INFINITY,
                }
            });
            let mut opts = template.clone();
            opts.seed = mix(seed, 200 + k);
            opts.max_evaluations = Some(budget);
            ga.options = opts;
            let st = stop.clone();
            ga.set_exit_callback(move || st.load(Ordering::SeqCst));
            // Additionally honor the stop flag while (re)sampling an all-invalid initial
            // cohort (reliability mode) via the crate-private hook, so a cancelled worker
            // cannot resample forever and `join` always returns promptly. The public
            // `GA::set_exit_callback` contract (between generations only) is unchanged.
            let st_initial = stop.clone();
            if seed_ga && k > 0 {
                // Ask the scheduler for the current global best through the channel instead
                // of reading the shared mutex from this thread (which would race with the
                // CMA arm on the calling thread).
                if req_tx.send(GaRequest::SeedBest).is_err() {
                    break;
                }
                let best = match recv_spin(&resp_rx) {
                    Ok(GaResponse::Best(b)) => b,
                    _ => break,
                };
                if let Some(b) = best {
                    let x: Vec<f64> = variables
                        .iter()
                        .zip(&b)
                        .map(|(v, yi)| (v.min + (v.max - v.min) * yi).clamp(v.min, v.max))
                        .collect();
                    ga.set_hooks(SeedHooks { x: Some(x) });
                }
            }
            for v in &variables {
                assert!(
                    ga.add(v.min, v.max, None).is_ok(),
                    "portfolio: pre-validated variable rejected by GA"
                );
            }
            if let Err(e) =
                ga.execute_with_initial_stop(Some(&|| st_initial.load(Ordering::SeqCst)))
            {
                // A failed run is fatal for the arm: store the error and stop, so
                // the caller reports it instead of restarting the arm (each restart
                // would burn another objective call and inflate `ga_restarts`).
                *err.lock().unwrap() = Some(e.to_string());
                break;
            }
            if forwarded.load(Ordering::SeqCst) == 0 {
                idle += 1;
                if idle >= 2 {
                    // A restart that cannot evaluate at all would busy-loop; end the arm instead.
                    break;
                }
            } else {
                idle = 0;
                // Only runs that served at least one real objective call count as runs;
                // a phantom run after the scheduler is done (stop not yet observed)
                // must not inflate the restart count.
                real_runs += 1;
            }
            k += 1;
        }
        // Restarts = real runs after the initial one, read after join (PL-05).
        thread_restarts.store(
            real_runs.saturating_sub(1).min(usize::MAX as u64) as usize,
            Ordering::SeqCst,
        );
    });
    GaArm {
        req: Some(req_rx),
        resp: Some(resp_tx),
        handle: Some(handle),
        restarts,
        calls: 0,
        best: f64::INFINITY,
        alive: true,
    }
}

/// One CMA generation whose points are served one by one through the scheduler.
struct PendingGen {
    xs: Vec<Vec<f64>>,
    fs: Vec<f64>,
    idx: usize,
}

/// CMA arm as a step-wise state machine on the calling thread. `next_point` mirrors the prototype
/// worker thread exactly: generations may be split across scheduler slices; `tell` runs when the
/// last point of a generation has been served, and a new restart (with its RNG draws in the same
/// order) is started at the same logical point.
struct CmaArm {
    d: usize,
    base: usize,
    rng: Rng,
    k: i32,
    r: usize,
    state: Option<CmaState>,
    pending: Option<PendingGen>,
    restart_calls: usize,
    calls: usize,
    best: f64,
    alive: bool,
    /// `(restart number, distribution mean)` of the latest restarts, oldest first;
    /// filled only for [`PortfolioParams::final_reevaluation_cma_means`].
    means: Vec<(usize, Vec<f64>)>,
}

impl CmaArm {
    fn new(d: usize, params: &PortfolioParams) -> Self {
        let base_f = (4 + (3.0 * (d as f64).ln()) as usize) as f64 * params.lambda_mult;
        // `validate` rejects an unrepresentable base before spawn; clamp here as well so the
        // float->usize cast can never saturate into a huge allocation.
        let base = base_f.round().min(lambda_cap(d) as f64) as usize;
        Self {
            d,
            base,
            rng: Rng::new(mix(params.seed, 300)),
            k: 0,
            r: 0,
            state: None,
            pending: None,
            restart_calls: 0,
            calls: 0,
            best: f64::INFINITY,
            alive: true,
            means: Vec::new(),
        }
    }

    /// Feed a complete generation to the running restart; returns its stop signal.
    fn tell(&mut self, g: &PendingGen, keep_means: usize) -> bool {
        let state = self.state.as_mut().expect("CMA state");
        let stop = state.tell(&g.xs, &g.fs);
        // A restart that has seen no finite value has no mean worth a call.
        if keep_means > 0 && state.best_f().is_finite() {
            match self.means.last_mut() {
                Some((run, mean)) if *run == self.r => mean.copy_from_slice(state.mean()),
                _ => {
                    self.means.push((self.r, state.mean().to_vec()));
                    if self.means.len() > keep_means {
                        self.means.remove(0);
                    }
                }
            }
        }
        stop
    }

    /// The kept means as re-evaluation candidates `(domain x, unit-cube y)`, latest
    /// restart first, repeated points once. The budget can end exactly on a generation
    /// boundary, before any later call triggers the `tell`; that generation is fed
    /// first, so that its mean is not lost.
    fn mean_candidates(
        &mut self,
        keep_means: usize,
        vars: &[Variable],
    ) -> Vec<(Vec<f64>, Vec<f64>)> {
        let mut cands: Vec<(Vec<f64>, Vec<f64>)> = Vec::new();
        if keep_means == 0 {
            return cands;
        }
        if matches!(&self.pending, Some(g) if g.fs.len() == g.xs.len()) {
            if let Some(g) = self.pending.take() {
                self.tell(&g, keep_means);
            }
        }
        for (_, mean) in self.means.iter().rev() {
            let x: Vec<f64> = vars
                .iter()
                .zip(mean)
                .map(|(v, m)| (v.min + (v.max - v.min) * m).clamp(v.min, v.max))
                .collect();
            // The same unit-cube form as the archive entries, so that a mean equal to
            // a seen point counts once.
            let y: Vec<f64> = x
                .iter()
                .zip(vars)
                .map(|(xi, v)| (xi - v.min) / (v.max - v.min))
                .collect();
            if !cands.iter().any(|(_, cy)| cy == &y) {
                cands.push((x, y));
            }
        }
        cands
    }

    fn start_restart(&mut self, p: &PortfolioParams, shared: &SharedBest) {
        let d = self.d;
        let use_best = p.from_best && self.r % 2 == 1;
        let best = shared.point.clone();
        self.state = Some(match (use_best, best) {
            (true, Some(b)) => CmaState::new(b, p.s0, self.base, None),
            _ => {
                let cap = lambda_cap(d);
                let lam_f = (self.base as f64) * p.inc.powi(self.k);
                // IPOP growth saturates at the hard cap instead of overflowing into a huge
                // allocation; the preset never reaches the cap.
                let lam = if lam_f.is_finite() && lam_f <= cap as f64 {
                    lam_f.round() as usize
                } else {
                    cap
                };
                self.k += 1;
                let x0: Vec<f64> = (0..d).map(|_| self.rng.unit()).collect();
                CmaState::new(x0, p.sigma0, lam.max(4).min(cap), None)
            }
        });
        self.r += 1;
        self.restart_calls = 0;
    }

    fn ask(&mut self) {
        let (xs, _) = self.state.as_mut().expect("CMA state").ask(&mut self.rng);
        self.pending = Some(PendingGen {
            xs,
            fs: Vec::new(),
            idx: 0,
        });
    }

    /// Next unit-cube point, copied into `out`; false only if the arm ended (it never does
    /// mid-run). Copying into a caller buffer avoids one heap allocation per call.
    fn next_point_into(
        &mut self,
        p: &PortfolioParams,
        shared: &SharedBest,
        out: &mut Vec<f64>,
    ) -> bool {
        loop {
            if let Some(g) = &mut self.pending {
                if g.idx < g.xs.len() {
                    out.clear();
                    out.extend_from_slice(&g.xs[g.idx]);
                    g.idx += 1;
                    return true;
                }
            }
            match self.pending.take() {
                Some(g) => {
                    self.restart_calls += g.fs.len();
                    let done = restart_done(
                        self.tell(&g, p.final_reevaluation_cma_means),
                        self.restart_calls,
                        p.restart_cap,
                    );
                    if done {
                        self.state = None;
                    } else {
                        self.ask();
                    }
                }
                None => {
                    if self.state.is_none() {
                        self.start_restart(p, shared);
                    }
                    self.ask();
                }
            }
        }
    }

    fn push_f(&mut self, f: f64) {
        if let Some(g) = &mut self.pending {
            g.fs.push(f);
        }
    }

    /// Points left in the current pending generation; 0 when a `tell`/`ask`
    /// transition is due (the batch path never crosses that boundary).
    fn pending_remaining(&self) -> usize {
        self.pending.as_ref().map_or(0, |g| g.xs.len() - g.idx)
    }
}

fn restart_done(natural_stop: bool, calls: usize, cap: usize) -> bool {
    natural_stop || (cap > 0 && calls >= cap)
}

fn log_progress(before: f64, after: f64, calls: usize) -> f64 {
    if !before.is_finite() || !after.is_finite() || calls == 0 || after >= before {
        return 0.0;
    }
    let scale = before.abs().max(after.abs()).max(1e-12);
    // Divide before subtracting to avoid overflow; signed objectives need no f*.
    (before / scale - after / scale).ln_1p() / calls as f64
}

/// Best-so-far recorder on the calling thread.
struct Rec {
    n: usize,
    best: f64,
    best_point: Option<Vec<f64>>,
    events: Vec<(usize, f64)>,
}
impl Rec {
    fn new() -> Self {
        Self {
            n: 0,
            best: f64::INFINITY,
            best_point: None,
            events: Vec::new(),
        }
    }
    fn remaining(&self, budget: usize) -> usize {
        budget - self.n
    }
    fn call(&mut self, f: f64, point: Option<&[f64]>) {
        self.n += 1;
        if f.is_finite() && f < self.best {
            self.best = f;
            self.best_point = point.map(|p| p.to_vec());
            self.events.push((self.n, f));
        }
    }
}

/// Chunk scheduler on the calling thread; mirrors the prototype `schedule` loop decision by decision.
struct Scheduler<'a, F> {
    objective: &'a mut F,
    vars: &'a [Variable],
    p: &'a PortfolioParams,
    shared: &'a mut SharedBest,
    ga: &'a mut GaArm,
    cma: &'a mut CmaArm,
    rec: &'a mut Rec,
    /// Reused per-call scratch buffers (unit-cube point / domain point); no per-call allocation.
    ybuf: Vec<f64>,
    xbuf: Vec<f64>,
    /// Search-phase budget: `max_evaluations - reserve` when the opt-in final
    /// re-evaluation is enabled, otherwise `max_evaluations`.
    search_budget: usize,
    /// Archive of every served point `(domain x, unit-cube y, observed f)` for the
    /// opt-in final re-evaluation; `None` when disabled (no per-call allocation).
    archive: Option<&'a mut Vec<ArchivedPoint>>,
    /// Effective evaluation thread count (`1` = the sequential path). Only
    /// `> 1` when a shared (`Fn + Sync`) objective was registered through
    /// [`run_portfolio_shared`]; then `batch` is `Some`.
    threads: usize,
    /// Parallel batch evaluator over domain points (`None` on the sequential path).
    batch: Option<&'a BatchEval<'a>>,
    /// Set when at least one batch was actually dispatched to worker threads;
    /// reported as [`PortfolioResult::evaluation_threads_used`].
    batch_dispatched: bool,
    /// Fatal GA-arm error store, shared with the worker; when it holds an error the
    /// scheduler stops serving (the run will be aborted with that error after join).
    ga_err: &'a std::sync::Mutex<Option<String>>,
}

/// One archived served point: `(domain x, unit-cube y, observed f)`.
type ArchivedPoint = (Vec<f64>, Vec<f64>, f64);
/// Outcome of the portfolio final re-evaluation: `(report, winner)` where the
/// winner is `(index, mean, domain point)`.
type ReevalOutcome = (FinalReevaluationReport, Option<(usize, f64, Vec<f64>)>);

/// Record one served call in the re-evaluation archive (only when enabled). `y` is
/// recomputed from the domain point exactly as an objective wrapper that normalizes
/// to the unit cube would compute it. Free function so the caller can pass disjoint
/// fields (`archive`, `vars`, and the scratch `x`) without aliasing borrows.
fn archive_push(
    archive: &mut Option<&mut Vec<ArchivedPoint>>,
    vars: &[Variable],
    x: &[f64],
    f: f64,
) {
    if let Some(arch) = archive.as_mut() {
        let y: Vec<f64> = x
            .iter()
            .zip(vars)
            .map(|(xi, v)| (xi - v.min) / (v.max - v.min))
            .collect();
        arch.push((x.to_vec(), y, f));
    }
}

impl<F: FnMut(&[f64]) -> f64> Scheduler<'_, F> {
    fn run(&mut self) {
        let p = self.p;
        let mut slice_arm = 0usize;
        let mut slice_left = 0usize;
        let mut warm_turn = 0usize;
        let mut rates = [0.0f64; 2];
        let mut slice_start_best = f64::INFINITY;
        let mut slice_start_calls = 0usize;
        while self.rec.remaining(self.search_budget) > 0 {
            // A failed GA run is fatal for the whole portfolio: stop serving
            // immediately instead of spending the rest of the budget on the CMA
            // arm; the stored error is returned after the worker joins.
            if self.ga_err.lock().unwrap().is_some() {
                break;
            }
            if slice_left == 0 {
                let total = self.ga.calls + self.cma.calls;
                slice_arm = if total < p.warm.saturating_mul(2) {
                    warm_turn ^= 1;
                    warm_turn
                } else {
                    let leader = if p.progress_rate && rates[0] != rates[1] {
                        usize::from(rates[1] > rates[0])
                    } else if self.ga.best <= self.cma.best {
                        0
                    } else {
                        1
                    };
                    let trail = 1 - leader;
                    let trail_calls = if trail == 0 {
                        self.ga.calls
                    } else {
                        self.cma.calls
                    };
                    // keep the trailing arm at its minimum share
                    if (trail_calls as f64) < p.share_min * total as f64 {
                        trail
                    } else {
                        leader
                    }
                };
                let alive = if slice_arm == 0 {
                    self.ga.alive
                } else {
                    self.cma.alive
                };
                if !alive {
                    slice_arm = 1 - slice_arm;
                }
                slice_left = if total < p.warm.saturating_mul(2) {
                    p.warm.min(p.chunk)
                } else {
                    p.chunk
                };
                slice_start_best = if slice_arm == 0 {
                    self.ga.best
                } else {
                    self.cma.best
                };
                slice_start_calls = if slice_arm == 0 {
                    self.ga.calls
                } else {
                    self.cma.calls
                };
            }
            if slice_arm == 0 {
                let mut point: Option<Vec<f64>> = None;
                while point.is_none() {
                    match self.ga.next() {
                        ArmEvent::Point(x) => point = Some(x),
                        ArmEvent::SeedBest => {
                            // Deterministic seed_ga snapshot: the worker asks through the
                            // channel, so the value served here is exactly the scheduler's
                            // state at this logical point (no race with the CMA arm).
                            let b = self.shared.point.clone();
                            let _ = self.ga.resp.as_ref().unwrap().send(GaResponse::Best(b));
                        }
                        ArmEvent::Closed => {
                            slice_left = 0;
                            break;
                        }
                    }
                }
                let Some(x) = point else {
                    if !self.ga.alive && !self.cma.alive {
                        break;
                    }
                    continue;
                };
                let f = (self.objective)(&x);
                self.ga.calls += 1;
                // Non-finite = failure, never best (same rule as `Rec::call` and `cma::fail_key`).
                if f.is_finite() && f < self.ga.best {
                    self.ga.best = f;
                }
                {
                    // shared best in unit-cube coordinates, as in the prototype
                    let y = &mut self.ybuf;
                    y.clear();
                    y.extend(
                        self.vars
                            .iter()
                            .zip(&x)
                            .map(|(v, xi)| (xi - v.min) / (v.max - v.min)),
                    );
                    if f.is_finite() && f < self.shared.best {
                        self.shared.best = f;
                        self.shared.point = Some(y.clone());
                    }
                }
                self.rec.call(f, Some(&x));
                archive_push(&mut self.archive, self.vars, &x, f);
                let _ = self.ga.resp.as_ref().unwrap().send(GaResponse::Value(f));
                slice_left -= 1;
                if slice_left == 0 && p.progress_rate {
                    rates[0] = 0.5 * rates[0]
                        + 0.5
                            * log_progress(
                                slice_start_best,
                                self.ga.best,
                                self.ga.calls - slice_start_calls,
                            );
                }
            } else {
                let rem = self.rec.remaining(self.search_budget);
                let want = slice_left.min(rem);
                if self.threads > 1 && want > 0 {
                    // Opt-in batch path: evaluate up to `want` points of the current
                    // CMA generation in parallel. The batch never crosses a
                    // generation boundary (a `tell`/`ask` transition stays on the
                    // calling thread exactly as sequentially), is cut at the slice
                    // (`want <= slice_left`) and at the remaining budget, and the
                    // results are applied below in the original call order — so the
                    // scheduler counters, the arm split and the budget are the same
                    // as in the sequential loop.
                    let ys = self.collect_cma_batch(p, want);
                    if ys.is_empty() {
                        slice_left = 0;
                        if !self.ga.alive && !self.cma.alive {
                            break;
                        }
                        continue;
                    }
                    let xs: Vec<Vec<f64>> = ys
                        .iter()
                        .map(|y| {
                            self.vars
                                .iter()
                                .zip(y.iter())
                                .map(|(v, yi)| (v.min + (v.max - v.min) * yi).clamp(v.min, v.max))
                                .collect()
                        })
                        .collect();
                    let slots = match self.batch {
                        Some(eval) => eval(&xs, self.threads),
                        None => unreachable!("batch path requires a shared objective"),
                    };
                    self.batch_dispatched = true;
                    for ((y, x), slot) in ys.iter().zip(xs.iter()).zip(slots) {
                        match slot {
                            PfSlot::Done(f) => apply_cma_result(
                                self.cma,
                                self.shared,
                                self.rec,
                                &mut self.archive,
                                self.vars,
                                f,
                                y,
                                x,
                            ),
                            // Same typed error as a sequential objective panic:
                            // re-thrown here, caught by the outer catch_unwind in
                            // `run_portfolio_impl` and returned as PortfolioError::Panic.
                            PfSlot::Panic(payload) => std::panic::resume_unwind(payload),
                        }
                    }
                    slice_left -= ys.len();
                    if slice_left == 0 && p.progress_rate {
                        rates[1] = 0.5 * rates[1]
                            + 0.5
                                * log_progress(
                                    slice_start_best,
                                    self.cma.best,
                                    self.cma.calls - slice_start_calls,
                                );
                    }
                } else {
                    let y = &mut self.ybuf;
                    if !self.cma.next_point_into(p, self.shared, y) {
                        slice_left = 0;
                        if !self.ga.alive && !self.cma.alive {
                            break;
                        }
                        continue;
                    }
                    let x = &mut self.xbuf;
                    x.clear();
                    x.extend(
                        self.vars
                            .iter()
                            .zip(y.iter())
                            .map(|(v, yi)| (v.min + (v.max - v.min) * yi).clamp(v.min, v.max)),
                    );
                    let f = (self.objective)(x);
                    apply_cma_result(
                        self.cma,
                        self.shared,
                        self.rec,
                        &mut self.archive,
                        self.vars,
                        f,
                        y,
                        x,
                    );
                    slice_left -= 1;
                    if slice_left == 0 && p.progress_rate {
                        rates[1] = 0.5 * rates[1]
                            + 0.5
                                * log_progress(
                                    slice_start_best,
                                    self.cma.best,
                                    self.cma.calls - slice_start_calls,
                                );
                    }
                }
            }
        }
    }

    /// Collect up to `want` unit-cube points for one batch, stopping at a
    /// generation boundary (a pending generation exhausted means the `tell`/`ask`
    /// transition is due on the calling thread, exactly as sequentially; when no
    /// generation is pending, the first `next_point_into` performs that transition
    /// and primes a new one).
    fn collect_cma_batch(&mut self, p: &PortfolioParams, want: usize) -> Vec<Vec<f64>> {
        let mut ys: Vec<Vec<f64>> = Vec::with_capacity(want.min(1024));
        while ys.len() < want {
            if self.cma.pending_remaining() == 0 && !ys.is_empty() {
                break;
            }
            if !self.cma.next_point_into(p, self.shared, &mut self.ybuf) {
                break;
            }
            ys.push(self.ybuf.clone());
        }
        ys
    }
}

fn validate(variables: &[Variable], p: &PortfolioParams) -> Result<(), PortfolioError> {
    let cfg = |m: String| PortfolioError::Configuration(m);
    if variables.is_empty() {
        return Err(cfg("the portfolio needs at least one variable".into()));
    }
    for (i, v) in variables.iter().enumerate() {
        if v.step.is_some() {
            return Err(cfg(format!(
                "variable {i} has a discrete step; only continuous bounded variables are supported"
            )));
        }
        if !matches!(v.precision, GridPrecision::Step) {
            return Err(cfg(format!(
                "variable {i} uses an explicit grid precision; only continuous bounded variables are supported"
            )));
        }
        if !v.min.is_finite() || !v.max.is_finite() || v.min >= v.max {
            return Err(cfg(format!(
                "variable {i} must have finite bounds with min < max"
            )));
        }
        if !(v.max - v.min).is_finite() {
            // e.g. [-f64::MAX, f64::MAX]: the unit-cube -> domain map would produce
            // NaN/infinite points, so reject before any objective call.
            return Err(cfg(format!(
                "variable {i} has non-finite width: max - min overflows"
            )));
        }
    }
    if p.max_evaluations == 0 {
        return Err(cfg("max_evaluations must be at least 1".into()));
    }
    if p.evaluation_threads == Some(0) {
        return Err(cfg("evaluation_threads must be at least 1".into()));
    }
    if p.chunk == 0 {
        return Err(cfg("chunk must be at least 1".into()));
    }
    if !p.share_min.is_finite() || !(0.0..=0.5).contains(&p.share_min) {
        return Err(cfg("share_min must be in [0, 0.5]".into()));
    }
    if !(p.sigma0.is_finite() && p.sigma0 > 0.0 && p.sigma0 <= 1.0) {
        return Err(cfg("sigma0 must be in (0, 1]".into()));
    }
    if !(p.s0.is_finite() && p.s0 > 0.0 && p.s0 <= 1.0) {
        return Err(cfg("s0 must be in (0, 1]".into()));
    }
    if !p.inc.is_finite() || p.inc < 1.0 {
        return Err(cfg("inc must be finite and >= 1".into()));
    }
    if !p.lambda_mult.is_finite() || p.lambda_mult < 1.0 {
        return Err(cfg("lambda_mult must be finite and >= 1".into()));
    }
    if p.ga_options.population_size < 4 {
        return Err(cfg(
            "ga_options.population_size must be at least 4 (GA requirement)".into(),
        ));
    }
    // The portfolio GA arm always runs a scalar callback objective (`GA::new`, i.e.
    // `Fitness::Scalar`), so `constraint_handling` can never apply. The engine detects
    // that mismatch only at the first callback (after real calls were already spent),
    // so reject it here, before the first objective call, as documented for
    // `run_portfolio`.
    if p.ga_options.constraint_handling.is_some() {
        return Err(cfg(
            "ga_options.constraint_handling is not supported by the portfolio GA arm: the arm always uses a scalar objective (GA::new / Fitness::Scalar); remove constraint_handling from ga_options"
                .into(),
        ));
    }
    let d = variables.len();
    if d > MAX_CMA_DIMENSION {
        return Err(cfg(format!(
            "the CMA arm supports at most {MAX_CMA_DIMENSION} dimensions, got {d}"
        )));
    }
    // CMA population bound: the base lambda must be representable and within the hard cap
    // (derived IPOP lambdas saturate at the cap at runtime, so only the base is a
    // configuration error). This is checked before any allocation and any objective call.
    let base_f = (4 + (3.0 * (d as f64).ln()) as usize) as f64 * p.lambda_mult;
    let cap = lambda_cap(d);
    if !base_f.is_finite() || base_f.round() > cap as f64 {
        return Err(cfg(format!(
            "derived CMA base population {base_f} exceeds the supported bound {cap} (lambda_mult too large)"
        )));
    }
    // Opt-in final re-evaluation over all seen points: validated against the total
    // budget before any call. The GA-arm template must not carry its own
    // `final_reevaluation` — rejected unconditionally, not only in combination with
    // the portfolio-level option: set only in `ga_options`, every GA restart would
    // carve its own reserve out of the shared budget and spend it on its small pool,
    // with no `PortfolioResult::final_reevaluation` report.
    if p.ga_options.final_reevaluation.is_some() {
        return Err(cfg(
            "set final_reevaluation on PortfolioParams only, not in ga_options: the portfolio GA arm would spend a per-restart reserve of the shared budget with no PortfolioResult::final_reevaluation report".into(),
        ));
    }
    if let Some(re) = &p.final_reevaluation {
        re.validate(p.max_evaluations).map_err(cfg)?;
    }
    if p.final_reevaluation_cma_means > 0 {
        let top_k = p.final_reevaluation.as_ref().map(|re| re.top_k);
        if top_k.map_or(true, |k| p.final_reevaluation_cma_means > k) {
            return Err(cfg(
                "final_reevaluation_cma_means requires final_reevaluation and must not exceed its top_k".into(),
            ));
        }
    }
    if p.final_reevaluation_median && p.final_reevaluation.is_none() {
        return Err(cfg(
            "final_reevaluation_median requires final_reevaluation".into()
        ));
    }
    // Effective GA options are validated by the same engine contract as `GA::execute`
    // (options, variables/dimensions, objective evidence), before the worker is spawned and
    // before any real objective call. The portfolio GA arm uses a plain callback: no
    // independent counter, no scenarios. The arm always runs on the search budget
    // `max_evaluations - reserve` (the opt-in final re-evaluation carves the reserve
    // out first), so the template is validated against that same budget — validating
    // it against the full budget could let a template that is only invalid at the
    // search budget (e.g. `upstream_budget_semantics` with a large population) pass
    // here and fail inside the worker after real objective calls were already spent.
    let reserve = p
        .final_reevaluation
        .as_ref()
        .map(|cfg| cfg.reserve(p.max_evaluations));
    let search_budget = p.max_evaluations - reserve.unwrap_or(0);
    let mut template = p.ga_options.clone();
    template.seed = mix(p.seed, 200);
    template.max_evaluations = Some(search_budget);
    crate::engine::resolve_options(
        &template,
        variables,
        crate::engine::ObjectiveEvidence::Callback,
    )
    .map_err(|e| cfg(format!("ga_options: {e}")))?;
    Ok(())
}

/// Run the opt-in portfolio: one GAdapt arm (worker thread) and one IPOP-CMA-ES arm (calling
/// thread) over a single exact budget of `params.max_evaluations` real calls of `objective`.
///
/// `objective` receives points in the declared variable domain and is only called on the calling
/// thread. Invalid variables, parameters and GA options are rejected with
/// [PortfolioError::Configuration] before the first objective call. For the stability
/// configuration use [PortfolioParams::s1_preset]. See the module docs for the threading,
/// budget and determinism contract.
///
/// ```
/// use gadapt::{run_portfolio, PortfolioParams, Variable};
/// let mut calls = 0usize;
/// let mut objective = |x: &[f64]| {
///     calls += 1;
///     x.iter().map(|v| (v - 0.5).powi(2)).sum::<f64>()
/// };
/// let result = run_portfolio(
///     &mut objective,
///     &[Variable::new(0.0, 1.0, None).unwrap(), Variable::new(0.0, 1.0, None).unwrap()],
///     &PortfolioParams {
///         seed: 7,
///         max_evaluations: 2_000,
///         ..PortfolioParams::default()
///     },
/// )
/// .unwrap();
/// assert_eq!(result.evaluations, 2_000);
/// assert_eq!(calls, 2_000);
/// assert_eq!(result.ga_calls + result.cma_calls, 2_000);
/// assert!(result.best < 0.1);
/// assert_eq!(result.best_trace.last().map(|(_, f)| *f), Some(result.best));
/// ```
pub fn run_portfolio<F>(
    objective: &mut F,
    variables: &[Variable],
    params: &PortfolioParams,
) -> Result<PortfolioResult, PortfolioError>
where
    F: FnMut(&[f64]) -> f64,
{
    // An `FnMut` objective cannot be shared with worker threads, so the
    // sequential path runs regardless of `params.evaluation_threads`
    // (reported as `PortfolioResult::evaluation_threads_used == 1`).
    run_portfolio_impl(objective, variables, params, 1, None)
}

/// Run the opt-in portfolio with a **shareable** objective (`Fn + Sync`), the
/// parallel counterpart of [`run_portfolio`]: same arms, scheduler, budget and
/// determinism contract, but with [`PortfolioParams::evaluation_threads`] =
/// `Some(n)`, `n > 1`, the CMA arm evaluates each pending generation in one
/// batch on up to `n` scoped threads and the opt-in final re-evaluation is
/// batched the same way (the GA arm keeps its sequential one-point-per-message
/// channel). For a fixed [`PortfolioParams::seed`] the returned
/// [`PortfolioResult`] is bit-identical for any `n` — only the wall-clock time
/// changes; `max_evaluations` stays exact (every batch is cut at the scheduler
/// slice and the remaining budget). A panic of the objective in a worker
/// thread becomes the same [`PortfolioError::Panic`] as with [`run_portfolio`].
/// The objective must be a pure function of its point: with `Some(n)`, `n > 1`,
/// it runs on up to `n` threads and must not rely on call order, thread-local
/// state or external mutation. The number of threads actually used is reported
/// in [`PortfolioResult::evaluation_threads_used`]. See
/// [`PortfolioParams::evaluation_threads`] for the full contract.
///
/// ```
/// use gadapt::{run_portfolio_shared, PortfolioParams, Variable};
/// let objective = |x: &[f64]| x.iter().map(|v| (v - 0.5).powi(2)).sum::<f64>();
/// let vars = [
///     Variable::new(0.0, 1.0, None).unwrap(),
///     Variable::new(0.0, 1.0, None).unwrap(),
/// ];
/// let params = PortfolioParams {
///     seed: 7,
///     max_evaluations: 2_000,
///     evaluation_threads: Some(4),
///     ..PortfolioParams::default()
/// };
/// let result = run_portfolio_shared(&objective, &vars, &params).unwrap();
/// assert_eq!(result.evaluations, 2_000);
/// assert_eq!(result.evaluation_threads_used, 4);
/// assert!(result.best < 0.1);
/// ```
pub fn run_portfolio_shared<F>(
    objective: &F,
    variables: &[Variable],
    params: &PortfolioParams,
) -> Result<PortfolioResult, PortfolioError>
where
    F: Fn(&[f64]) -> f64 + Sync,
{
    let threads = params.evaluation_threads.unwrap_or(1);
    // `Some(0)` is rejected by `validate` inside the impl, before any call.
    let batch: Option<Box<BatchEval<'_>>> = if threads > 1 {
        Some(Box::new(|xs, t| shared_batch_eval(objective, xs, t)))
    } else {
        None
    };
    let mut objective_ref = objective;
    run_portfolio_impl(
        &mut objective_ref,
        variables,
        params,
        threads,
        batch.as_deref(),
    )
}

/// Shared body of [`run_portfolio`] and [`run_portfolio_shared`]. `threads`/`batch`
/// are the resolved opt-in parallel evaluation (`threads > 1` only together with
/// `Some(batch)`).
fn run_portfolio_impl<F>(
    objective: &mut F,
    variables: &[Variable],
    params: &PortfolioParams,
    threads: usize,
    batch: Option<&BatchEval<'_>>,
) -> Result<PortfolioResult, PortfolioError>
where
    F: FnMut(&[f64]) -> f64,
{
    validate(variables, params)?;
    let threads = if batch.is_some() { threads } else { 1 };
    let d = variables.len();
    let stop = Arc::new(AtomicBool::new(false));
    let mut shared = SharedBest {
        best: f64::INFINITY,
        point: None,
    };
    let err = Arc::new(std::sync::Mutex::new(None));
    let restarts = Arc::new(AtomicUsize::new(0));
    // Opt-in final re-evaluation: the scheduler and the GA arm run on the search
    // budget `max_evaluations - reserve`; the reserve is spent afterwards on
    // re-evaluating the top-k distinct seen points. Default (`None`): search budget
    // is the full `max_evaluations`, no archive, bit-identical default flow.
    let reeval = params.final_reevaluation.clone();
    let reserve = reeval
        .as_ref()
        .map(|cfg| cfg.reserve(params.max_evaluations));
    let search_budget = params.max_evaluations - reserve.unwrap_or(0);
    let mut ga = spawn_ga_arm(
        variables.to_vec(),
        params.ga_options.clone(),
        params.seed,
        search_budget,
        stop.clone(),
        params.seed_ga,
        err.clone(),
        restarts.clone(),
    );
    let mut cma = CmaArm::new(d, params);
    let mut rec = Rec::new();
    let mut archive: Option<Vec<ArchivedPoint>> = reeval.as_ref().map(|_| Vec::new());
    let mut reeval_outcome: Option<ReevalOutcome> = None;
    let mut batch_dispatched = false;
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        {
            let mut scheduler = Scheduler {
                objective: &mut *objective,
                vars: variables,
                p: params,
                shared: &mut shared,
                ga: &mut ga,
                cma: &mut cma,
                rec: &mut rec,
                ybuf: Vec::with_capacity(d),
                xbuf: Vec::with_capacity(d),
                search_budget,
                archive: archive.as_mut(),
                threads,
                batch,
                batch_dispatched: false,
                ga_err: &err,
            };
            scheduler.run();
            batch_dispatched = scheduler.batch_dispatched;
        }
        // Final re-evaluation on the calling thread, after the scheduler loop. The
        // GA worker may still be parked on its channel, but no further point is
        // served, so the objective call sequence is exactly: search calls, then the
        // re-evaluation calls below. Skipped when the GA arm already failed fatally
        // (the run is aborted with that error below, no reserve is spent).
        if err.lock().unwrap().is_none() {
            if let Some(cfg) = &params.final_reevaluation {
                let arch = archive.take().unwrap_or_default();
                let means = cma.mean_candidates(params.final_reevaluation_cma_means, variables);
                reeval_outcome = Some(portfolio_final_reevaluation(
                    &mut *objective,
                    &mut rec,
                    params,
                    means,
                    arch,
                    cfg,
                    reserve.unwrap_or(0),
                    threads,
                    batch,
                    &mut batch_dispatched,
                ));
            }
        }
    }));
    // Always cancel and join the GA arm, even if the scheduler itself panicked.
    let joined = ga.finish(&stop);
    if let Err(payload) = outcome {
        return Err(PortfolioError::Panic(panic_message(payload)));
    }
    let (ga_calls, ga_restarts) = match joined {
        Ok(counts) => counts,
        Err(msg) => return Err(PortfolioError::ArmPanic(msg)),
    };
    // A stored GA-arm error is always fatal: it is reported whether or not the arm
    // served objective calls before failing (an invalid configuration detectable
    // only at the first callback must not come back as a silently "successful" run
    // with phantom restarts).
    if let Some(e) = err.lock().unwrap().take() {
        return Err(PortfolioError::Configuration(if ga_calls == 0 {
            format!("GA arm stopped before any evaluation: {e}")
        } else {
            format!("GA arm failed after {ga_calls} served evaluations: {e}")
        }));
    }
    let mut result = PortfolioResult {
        evaluations: rec.n,
        ga_calls,
        cma_calls: cma.calls,
        ga_restarts,
        cma_restarts: cma.r,
        best: rec.best,
        best_point: rec.best_point,
        best_trace: rec.events,
        final_reevaluation: None,
        evaluation_threads_used: if batch_dispatched { threads } else { 1 },
    };
    if let Some((report, winner)) = reeval_outcome {
        if let Some((_wi, wmean, wx)) = winner {
            result.best = wmean;
            result.best_point = Some(wx);
        }
        result.final_reevaluation = Some(report);
    }
    Ok(result)
}

/// Opt-in final re-evaluation over all points seen during the run (final re-evaluation
/// semantics): after the `means` candidates (empty by default), sort the archive by the observed objective value, take the `top_k`
/// distinct points (distinct in unit-cube coordinates; entries with a non-finite
/// observed value are skipped — they are failures, never candidates), re-evaluate
/// each through the objective — every call charged via `rec`, whose total is capped
/// at `params.max_evaluations` — and return the smallest-mean point as the
/// winner `(index, mean, domain point)`. With `threads > 1` and a shared
/// objective (`batch` = `Some`), the planned calls are evaluated in one
/// parallel batch over domain points with fixed slots, applied on the calling
/// thread in the original candidate-major call order, so the report (means,
/// trace, evaluation count) is bit-identical to the sequential loop.
#[allow(clippy::too_many_arguments)]
fn portfolio_final_reevaluation<F: FnMut(&[f64]) -> f64>(
    objective: &mut F,
    rec: &mut Rec,
    params: &PortfolioParams,
    means: Vec<(Vec<f64>, Vec<f64>)>,
    mut archive: Vec<ArchivedPoint>,
    cfg: &FinalReevaluation,
    reserve: usize,
    threads: usize,
    batch: Option<&BatchEval<'_>>,
    batch_dispatched: &mut bool,
) -> (FinalReevaluationReport, Option<(usize, f64, Vec<f64>)>) {
    archive.sort_by(|a, b| a.2.total_cmp(&b.2));
    let mut cands = means;
    for (x, y, f) in &archive {
        if cands.len() == cfg.top_k {
            break;
        }
        // Non-finite observations (`-inf`, NaN of either sign) are failures, never
        // re-evaluation candidates: under `total_cmp` they sort before every finite
        // value and could win the whole reserve. Same rule as `Rec::call`/`cma::fail_key`.
        if !f.is_finite() {
            continue;
        }
        if cands.iter().any(|(_, cy)| cy == y) {
            continue;
        }
        cands.push((x.clone(), y.clone()));
    }
    let k = cands.len();
    let mut samples = vec![0usize; k];
    match cfg.samples {
        FinalReevaluationSamples::Fixed(r) => samples.fill(r),
        FinalReevaluationSamples::SplitReserve => {
            let r0 = reserve.checked_div(k).unwrap_or(0);
            let rem = reserve.checked_rem(k).unwrap_or(0);
            for (i, s) in samples.iter_mut().enumerate() {
                *s = r0 + usize::from(i < rem);
            }
        }
    }
    // Flatten the planned re-evaluation calls in candidate-major order, cut at
    // the remaining budget exactly like the sequential per-sample loop.
    let mut plan: Vec<usize> = Vec::new();
    'plan: for (i, &s) in samples.iter().enumerate() {
        for _ in 0..s {
            if rec.remaining(params.max_evaluations) == 0 {
                break 'plan;
            }
            plan.push(i);
        }
    }
    let mut samples_of: Vec<Vec<f64>> = vec![Vec::new(); k];
    let before = rec.n;
    match (threads > 1 && !plan.is_empty(), batch) {
        // Opt-in batch path: one parallel batch over all planned calls, fixed
        // slots, applied in the original call order.
        (true, Some(eval)) => {
            let xs: Vec<Vec<f64>> = plan.iter().map(|&i| cands[i].0.clone()).collect();
            let slots = eval(&xs, threads);
            *batch_dispatched = true;
            for (slot, &i) in slots.into_iter().zip(plan.iter()) {
                match slot {
                    PfSlot::Done(f) => {
                        rec.call(f, Some(&cands[i].0));
                        if f.is_finite() {
                            samples_of[i].push(f);
                        }
                    }
                    // First panicking call in order re-thrown on the calling thread:
                    // same PortfolioError::Panic as the sequential loop.
                    PfSlot::Panic(payload) => std::panic::resume_unwind(payload),
                }
            }
        }
        _ => {
            for &i in &plan {
                let f = objective(&cands[i].0);
                rec.call(f, Some(&cands[i].0));
                if f.is_finite() {
                    samples_of[i].push(f);
                }
            }
        }
    }
    let evaluations = rec.n - before;
    let mut means = vec![f64::NAN; k];
    for i in 0..k {
        if !samples_of[i].is_empty() {
            means[i] = if params.final_reevaluation_median {
                crate::model::finite_median(&samples_of[i])
            } else {
                crate::model::finite_mean(&samples_of[i])
            };
        }
    }
    let winner = (0..k)
        .filter(|&i| !means[i].is_nan())
        .min_by(|&a, &b| means[a].total_cmp(&means[b]));
    let winner_mean = winner.map(|wi| means[wi]);
    let winner_point = winner.map(|wi| (wi, means[wi], cands[wi].0.clone()));
    let report = FinalReevaluationReport {
        reserve,
        candidates: k,
        samples_per_candidate: samples,
        evaluations,
        means,
        winner,
        winner_mean,
    };
    (report, winner_point)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_handles_signed_extreme_and_unobserved_objectives() {
        assert_eq!(log_progress(f64::INFINITY, 1.0, 100), 0.0);
        assert_eq!(log_progress(1.0, 1.0, 100), 0.0);
        assert_eq!(log_progress(1.0, 0.0, 0), 0.0);
        assert!(log_progress(-2.0, -4.0, 100) > 0.0);
        assert!(log_progress(f64::MAX, -f64::MAX, 100).is_finite());
        assert_eq!(log_progress(2.0, 1.0, 10), 2.0 * log_progress(2.0, 1.0, 20));
        // A common translation can reverse the preference: this is intentional,
        // documented opt-in behavior, not an affine-invariant reward.
        assert!(log_progress(1.0, 0.0, 100) > log_progress(10.0, 8.0, 100));
        assert!(log_progress(1001.0, 1000.0, 100) < log_progress(1010.0, 1008.0, 100));
    }

    #[test]
    fn cap_is_disabled_by_default_and_never_overrides_natural_stop() {
        assert!(!restart_done(false, 12_000, 0));
        assert!(!restart_done(false, 999, 1000));
        assert!(restart_done(false, 1008, 1000));
        assert!(restart_done(true, 12, 0));
    }

    #[test]
    fn mix_is_deterministic_and_separates_streams() {
        assert_eq!(mix(42, 200), mix(42, 200));
        assert_ne!(mix(42, 200), mix(42, 201));
        assert_ne!(mix(42, 300), mix(42, 200));
        assert_ne!(mix(1, 300), mix(2, 300));
    }

    fn synthetic_arm(panic: bool, done: Arc<AtomicBool>) -> GaArm {
        let (req_tx, req) = channel::<GaRequest>();
        let (resp, resp_rx) = channel::<GaResponse>();
        let handle = std::thread::spawn(move || {
            if panic {
                panic!("injected arm panic");
            }
            // The controller must close this channel and join before returning.
            assert!(resp_rx.recv().is_err());
            drop(req_tx);
            done.store(true, Ordering::SeqCst);
        });
        GaArm {
            req: Some(req),
            resp: Some(resp),
            handle: Some(handle),
            restarts: Arc::new(AtomicUsize::new(0)),
            calls: 0,
            best: f64::INFINITY,
            alive: true,
        }
    }

    #[test]
    fn finish_joins_both_arms_and_propagates_panic() {
        let stop = AtomicBool::new(false);
        let done = Arc::new(AtomicBool::new(false));
        let result = synthetic_arm(true, done.clone()).finish(&stop);
        assert!(result.is_err());
        assert!(stop.load(Ordering::SeqCst));
        let result = synthetic_arm(false, done.clone()).finish(&stop);
        assert!(result.is_ok());
        assert!(done.load(Ordering::SeqCst), "arm was not joined");
    }

    fn counting_objective(calls: Arc<AtomicUsize>) -> impl FnMut(&[f64]) -> f64 {
        move |x: &[f64]| {
            calls.fetch_add(1, Ordering::SeqCst);
            x.iter().map(|v| v * v).sum()
        }
    }

    fn unit_vars(d: usize) -> Vec<Variable> {
        (0..d)
            .map(|_| Variable::new(0.0, 1.0, None).unwrap())
            .collect()
    }

    #[test]
    fn validation_rejects_bad_inputs_before_any_call() {
        let calls = Arc::new(AtomicUsize::new(0));
        let p = PortfolioParams {
            seed: 1,
            max_evaluations: 100,
            ..PortfolioParams::default()
        };
        // discrete variable
        let mut obj = counting_objective(calls.clone());
        let r = run_portfolio(&mut obj, &[Variable::new(0.0, 1.0, Some(0.1)).unwrap()], &p);
        assert!(matches!(r, Err(PortfolioError::Configuration(_))));
        // degenerate bounds
        let mut obj = counting_objective(calls.clone());
        let r = run_portfolio(&mut obj, &[Variable::new(1.0, 1.0, None).unwrap()], &p);
        assert!(matches!(r, Err(PortfolioError::Configuration(_))));
        // no variables
        let mut obj = counting_objective(calls.clone());
        let r = run_portfolio(&mut obj, &[], &p);
        assert!(matches!(r, Err(PortfolioError::Configuration(_))));
        // bad parameters
        for bad in [
            PortfolioParams {
                chunk: 0,
                ..p.clone()
            },
            PortfolioParams {
                share_min: 0.7,
                ..p.clone()
            },
            PortfolioParams {
                share_min: -0.1,
                ..p.clone()
            },
            PortfolioParams {
                sigma0: 0.0,
                ..p.clone()
            },
            PortfolioParams {
                sigma0: 1.5,
                ..p.clone()
            },
            PortfolioParams {
                s0: 0.0,
                ..p.clone()
            },
            PortfolioParams {
                inc: 0.5,
                ..p.clone()
            },
            PortfolioParams {
                lambda_mult: 0.5,
                ..p.clone()
            },
            PortfolioParams {
                max_evaluations: 0,
                ..p.clone()
            },
            PortfolioParams {
                ga_options: Options {
                    population_size: 3,
                    ..Options::default()
                },
                ..p.clone()
            },
        ] {
            let mut obj = counting_objective(calls.clone());
            let r = run_portfolio(&mut obj, &unit_vars(2), &bad);
            assert!(r.is_err(), "accepted {bad:?}");
            assert!(
                matches!(r, Err(PortfolioError::Configuration(_))),
                "wrong variant for {bad:?}"
            );
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "no call may happen on invalid input"
        );
    }

    #[test]
    fn scheduler_spends_the_exact_budget_with_a_scripted_ga_arm() {
        // A GA arm that always asks for the same point; the real CMA arm serves the rest.
        let (req_tx, req_rx) = channel::<GaRequest>();
        let (resp_tx, resp_rx) = channel::<GaResponse>();
        let handle = std::thread::spawn(move || loop {
            if req_tx.send(GaRequest::Point(vec![0.5, 0.5])).is_err()
                || !matches!(resp_rx.recv(), Ok(GaResponse::Value(_)))
            {
                return;
            }
        });
        let stop = Arc::new(AtomicBool::new(false));
        let mut shared = SharedBest {
            best: f64::INFINITY,
            point: None,
        };
        let restarts = Arc::new(AtomicUsize::new(0));
        let ga_err = std::sync::Mutex::new(None);
        let mut ga = GaArm {
            req: Some(req_rx),
            resp: Some(resp_tx),
            handle: Some(handle),
            restarts: restarts.clone(),
            calls: 0,
            best: f64::INFINITY,
            alive: true,
        };
        let p = PortfolioParams {
            seed: 5,
            max_evaluations: 1_000,
            chunk: 100,
            share_min: 0.2,
            warm: 200,
            ..PortfolioParams::default()
        };
        let mut cma = CmaArm::new(2, &p);
        let mut rec = Rec::new();
        let mut obj = |x: &[f64]| x.iter().map(|v| v * v).sum::<f64>();
        Scheduler {
            objective: &mut obj,
            vars: &unit_vars(2),
            p: &p,
            shared: &mut shared,
            ga: &mut ga,
            cma: &mut cma,
            rec: &mut rec,
            ybuf: Vec::with_capacity(2),
            xbuf: Vec::with_capacity(2),
            search_budget: p.max_evaluations,
            archive: None,
            threads: 1,
            batch: None,
            batch_dispatched: false,
            ga_err: &ga_err,
        }
        .run();
        assert_eq!(rec.n, 1_000);
        assert_eq!(ga.calls + cma.calls, 1_000);
        assert!(ga.calls > 0 && cma.calls > 0);
        let served = ga.calls;
        let counts = ga.finish(&stop).unwrap();
        assert_eq!(counts.0, served);
    }

    // --- opt-in final re-evaluation (PortfolioParams::final_reevaluation) ----

    fn reeval_params(seed: u64, budget: usize) -> PortfolioParams {
        PortfolioParams {
            seed,
            max_evaluations: budget,
            ga_options: Options {
                timeout: None,
                population_size: 8,
                ..Options::default()
            },
            chunk: 50,
            warm: 20,
            share_min: 0.2,
            final_reevaluation: Some(FinalReevaluation {
                reserve_fraction: 0.2, // reserve = 0.2 * budget
                top_k: 4,
                samples: FinalReevaluationSamples::SplitReserve,
            }),
            ..PortfolioParams::default()
        }
    }

    #[test]
    fn portfolio_reevaluation_spends_exact_budget_and_returns_mean_winner() {
        use std::cell::Cell;
        let calls = Cell::new(0usize);
        let budget = 1_000usize;
        let mut objective = |x: &[f64]| {
            let n = calls.get() + 1;
            calls.set(n);
            // pseudo-noise from the call index (deterministic per run)
            x.iter().map(|v| (v - 0.3).powi(2)).sum::<f64>() + (n as f64 % 11.0) * 1e-4
        };
        let vars = unit_vars(3);
        let result = run_portfolio(&mut objective, &vars, &reeval_params(9, budget)).unwrap();
        // search phase runs on 800 calls, then the reserve of 200 re-evaluates
        assert_eq!(result.evaluations, budget);
        assert_eq!(calls.get(), budget);
        assert_eq!(
            result.ga_calls
                + result.cma_calls
                + result.final_reevaluation.as_ref().unwrap().evaluations,
            budget
        );
        let report = result.final_reevaluation.clone().expect("report present");
        assert_eq!(report.reserve, 200);
        assert!(report.candidates >= 1 && report.candidates <= 4);
        assert_eq!(report.evaluations, 200);
        assert_eq!(report.samples_per_candidate.iter().sum::<usize>(), 200);
        let wi = report.winner.expect("winner");
        assert_eq!(report.winner_mean, Some(report.means[wi]));
        // the returned best is the winner and its mean
        assert_eq!(result.best, report.means[wi]);
        assert!(result.best_point.is_some());
        // same seed reproduces the same report bit-identically
        let calls2 = Cell::new(0usize);
        let mut objective2 = |x: &[f64]| {
            let n = calls2.get() + 1;
            calls2.set(n);
            x.iter().map(|v| (v - 0.3).powi(2)).sum::<f64>() + (n as f64 % 11.0) * 1e-4
        };
        let result2 = run_portfolio(&mut objective2, &vars, &reeval_params(9, budget)).unwrap();
        assert_eq!(result2.final_reevaluation, result.final_reevaluation);
        assert_eq!(result2.best.to_bits(), result.best.to_bits());
        assert_eq!(result2.best_point, result.best_point);
    }

    #[test]
    fn portfolio_reevaluation_validation_rejects_bad_configs_before_any_call() {
        use std::cell::Cell;
        let vars = unit_vars(2);
        let calls = Cell::new(0usize);
        let mut objective = |x: &[f64]| {
            calls.set(calls.get() + 1);
            x.iter().map(|v| v * v).sum::<f64>()
        };
        // ga_options.final_reevaluation combined with the portfolio-level option
        let mut p = reeval_params(1, 500);
        p.ga_options.final_reevaluation = Some(FinalReevaluation {
            reserve_fraction: 0.1,
            top_k: 2,
            samples: FinalReevaluationSamples::SplitReserve,
        });
        let err = run_portfolio(&mut objective, &vars, &p).unwrap_err();
        assert!(matches!(err, PortfolioError::Configuration(_)), "{err:?}");
        assert_eq!(calls.get(), 0);
        // invalid fraction
        let mut p = reeval_params(1, 500);
        p.final_reevaluation = Some(FinalReevaluation {
            reserve_fraction: 1.0,
            top_k: 2,
            samples: FinalReevaluationSamples::SplitReserve,
        });
        assert!(run_portfolio(&mut objective, &vars, &p).is_err());
        assert_eq!(calls.get(), 0);
        // Fixed(r) exceeding the reserve (reserve = 100, 4 * 26 > 100)
        let mut p = reeval_params(1, 500);
        p.final_reevaluation = Some(FinalReevaluation {
            reserve_fraction: 0.2,
            top_k: 4,
            samples: FinalReevaluationSamples::Fixed(26),
        });
        assert!(run_portfolio(&mut objective, &vars, &p).is_err());
        assert_eq!(calls.get(), 0);
        // valid: default has the option off
        let p = PortfolioParams {
            seed: 1,
            max_evaluations: 300,
            ..PortfolioParams::default()
        };
        let r = run_portfolio(&mut objective, &vars, &p).unwrap();
        assert!(r.final_reevaluation.is_none());
        assert_eq!(r.evaluations, 300);
    }

    #[test]
    fn cma_arm_keeps_the_latest_mean_of_each_restart() {
        // Three variables: populations 7, 14 and 28; a cap of 20 calls per restart
        // gives 3, 2 and 1 generations.
        let p = PortfolioParams {
            seed: 3,
            restart_cap: 20,
            final_reevaluation_cma_means: 4,
            ..PortfolioParams::default()
        };
        let shared = SharedBest {
            best: f64::INFINITY,
            point: None,
        };
        let mut arm = CmaArm::new(3, &p);
        let mut latest: Vec<(usize, Vec<f64>)> = Vec::new();
        let mut generation: Vec<(Vec<f64>, f64)> = Vec::new();
        let mut y = Vec::new();
        for _ in 0..21 + 28 + 28 {
            assert!(arm.next_point_into(&p, &shared, &mut y));
            let f: f64 = y.iter().map(|v| (v - 0.45).powi(2)).sum();
            arm.push_f(f);
            generation.push((y.clone(), f));
            let lambda = arm.state.as_ref().unwrap().lambda();
            if generation.len() == lambda {
                // The recombination written again: log weights over the better half.
                generation.sort_by(|a, b| a.1.total_cmp(&b.1));
                let raw: Vec<f64> = (0..lambda / 2)
                    .map(|i| ((lambda as f64 + 1.0) / 2.0).ln() - ((i + 1) as f64).ln())
                    .collect();
                let sum: f64 = raw.iter().sum();
                let mean: Vec<f64> = (0..3)
                    .map(|j| {
                        raw.iter()
                            .zip(&generation)
                            .map(|(w, (x, _))| w / sum * x[j])
                            .sum()
                    })
                    .collect();
                if latest.last().is_some_and(|(run, _)| *run == arm.r) {
                    latest.pop();
                }
                latest.push((arm.r, mean));
                generation.clear();
            }
        }
        assert_eq!(
            latest.iter().map(|(r, _)| *r).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        // The last generation has all its values but no later call has asked past it.
        assert_eq!(arm.means.len(), 2);
        let cands = arm.mean_candidates(4, &unit_vars(3));
        // Latest restart first, the last generation included.
        assert_eq!(cands.len(), 3);
        for ((x, _), (_, want)) in cands.iter().zip(latest.iter().rev()) {
            assert!(x.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-12));
        }
        // A partly served generation is not told.
        assert!(arm.next_point_into(&p, &shared, &mut y));
        arm.push_f(1.0);
        assert_eq!(arm.mean_candidates(4, &unit_vars(3)), cands);
        // A restart that has seen no finite value has no mean.
        let mut failed = CmaArm::new(3, &p);
        for _ in 0..7 {
            assert!(failed.next_point_into(&p, &shared, &mut y));
            failed.push_f(f64::NAN);
        }
        assert!(failed.mean_candidates(4, &unit_vars(3)).is_empty());
    }

    fn means_params(n: usize, budget: usize) -> PortfolioParams {
        PortfolioParams {
            seed: 11,
            max_evaluations: budget,
            final_reevaluation: Some(FinalReevaluation {
                reserve_fraction: 0.1,
                top_k: 8,
                samples: FinalReevaluationSamples::SplitReserve,
            }),
            final_reevaluation_cma_means: n,
            restart_cap: 400,
            ..PortfolioParams::default()
        }
    }

    /// Calls of one run on `[-5, 10]^2` with the optimum at 7.
    fn traced(p: &PortfolioParams) -> (PortfolioResult, Vec<Vec<f64>>) {
        let vars = [
            Variable::new(-5.0, 10.0, None).unwrap(),
            Variable::new(-5.0, 10.0, None).unwrap(),
        ];
        let mut calls = Vec::new();
        let mut objective = |x: &[f64]| {
            calls.push(x.to_vec());
            x.iter().map(|v| (v - 7.0).powi(2)).sum::<f64>()
        };
        let result = run_portfolio(&mut objective, &vars, p).unwrap();
        (result, calls)
    }

    #[test]
    fn cma_means_lead_the_finalists_without_changing_the_search() {
        let (plain, plain_calls) = traced(&means_params(0, 4_000));
        for n in [1usize, 3] {
            let (result, calls) = traced(&means_params(n, 4_000));
            assert_eq!(result.evaluations, 4_000);
            assert_eq!(result.cma_restarts, plain.cma_restarts);
            assert!(result.cma_restarts >= 3);
            assert_eq!(calls[..3_600], plain_calls[..3_600]);
            let report = result.final_reevaluation.clone().unwrap();
            assert_eq!(report.candidates, 8);
            assert_eq!(report.samples_per_candidate, vec![50; 8]);
            let finalists: Vec<&Vec<f64>> = calls[3_600..].iter().step_by(50).collect();
            let unseen: Vec<bool> = finalists
                .iter()
                .map(|x| !calls[..3_600].contains(x))
                .collect();
            // Exactly the n means come first; all other finalists were observed.
            assert_eq!(unseen, (0..8).map(|i| i < n).collect::<Vec<_>>());
            // In the variable domain, not in the unit cube.
            for x in &finalists[..n] {
                assert!(x.iter().all(|v| (v - 7.0).abs() < 0.5), "{x:?}");
            }
        }
    }

    #[test]
    fn cma_means_are_batched_like_the_sequential_run() {
        let p = means_params(4, 2_000);
        let objective = |x: &[f64]| x.iter().map(|v| (v - 0.5).powi(2)).sum::<f64>();
        let vars = unit_vars(2);
        let mut sequential = objective;
        let a = run_portfolio(&mut sequential, &vars, &p).unwrap();
        let threaded = PortfolioParams {
            evaluation_threads: Some(4),
            ..p
        };
        let b = run_portfolio_shared(&objective, &vars, &threaded).unwrap();
        assert_eq!(a.final_reevaluation, b.final_reevaluation);
        assert_eq!(a.best_point, b.best_point);
    }

    /// Every 25th call of the final phase is a gross negative error, so each of the
    /// eight finalists gets two of them among its 50 samples.
    fn with_outliers(p: &PortfolioParams) -> (PortfolioResult, Vec<Vec<f64>>) {
        let vars = unit_vars(2);
        let mut calls: Vec<Vec<f64>> = Vec::new();
        let mut objective = |x: &[f64]| {
            calls.push(x.to_vec());
            let truth = x.iter().map(|v| (v - 0.3).powi(2)).sum::<f64>();
            let n = calls.len();
            // The last finalist is hit hardest: under the mean it wins.
            match n.checked_sub(3_601) {
                Some(i) if i % 25 == 0 => truth - 1e6 * (i / 50 + 1) as f64,
                _ => truth,
            }
        };
        let result = run_portfolio(&mut objective, &vars, p).unwrap();
        (result, calls)
    }

    #[test]
    fn the_median_score_ignores_gross_errors_and_keeps_everything_else() {
        let mean = means_params(4, 4_000);
        let median = PortfolioParams {
            final_reevaluation_median: true,
            ..mean.clone()
        };
        let (a, a_calls) = with_outliers(&mean);
        let (b, b_calls) = with_outliers(&median);
        // Same search, same finalists, same samples, same budget.
        assert_eq!(a_calls, b_calls);
        assert_eq!(b.evaluations, 4_000);
        let (ra, rb) = (
            a.final_reevaluation.clone().unwrap(),
            b.final_reevaluation.clone().unwrap(),
        );
        assert_eq!(ra.samples_per_candidate, rb.samples_per_candidate);
        assert_eq!(ra.winner, Some(7));
        let truths: Vec<f64> = b_calls[3_600..]
            .iter()
            .step_by(50)
            .map(|x| x.iter().map(|v| (v - 0.3).powi(2)).sum())
            .collect();
        // 48 of the 50 samples of a finalist are its true value.
        assert_eq!(rb.means, truths);
        let best = truths.iter().copied().fold(f64::INFINITY, f64::min);
        assert_eq!(rb.winner_mean, Some(best));
        assert_eq!(b.best, best);
        let vars = unit_vars(2);
        let objective = |x: &[f64]| x.iter().map(|v| (v - 0.3).powi(2)).sum::<f64>();
        let mut sequential = objective;
        let c = run_portfolio(&mut sequential, &vars, &median).unwrap();
        let threaded = PortfolioParams {
            evaluation_threads: Some(4),
            ..median
        };
        let d = run_portfolio_shared(&objective, &vars, &threaded).unwrap();
        assert_eq!(c.final_reevaluation, d.final_reevaluation);
        assert_eq!(c.best_point, d.best_point);
    }

    #[test]
    fn the_median_score_needs_a_final_reevaluation() {
        let calls = std::cell::Cell::new(0usize);
        let mut objective = |x: &[f64]| {
            calls.set(calls.get() + 1);
            x[0]
        };
        let p = PortfolioParams {
            final_reevaluation_median: true,
            ..PortfolioParams::default()
        };
        let err = run_portfolio(&mut objective, &unit_vars(2), &p).unwrap_err();
        assert!(err.to_string().contains("final_reevaluation_median"));
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn cma_means_need_a_reevaluation_with_room_for_them() {
        let calls = std::cell::Cell::new(0usize);
        let mut objective = |x: &[f64]| {
            calls.set(calls.get() + 1);
            x[0]
        };
        let without = PortfolioParams {
            final_reevaluation: None,
            ..means_params(1, 2_000)
        };
        for p in [without, means_params(9, 2_000)] {
            let err = run_portfolio(&mut objective, &unit_vars(2), &p).unwrap_err();
            assert!(err.to_string().contains("final_reevaluation_cma_means"));
        }
        assert_eq!(calls.get(), 0);
        assert!(run_portfolio(&mut objective, &unit_vars(2), &means_params(8, 2_000)).is_ok());
    }
}
