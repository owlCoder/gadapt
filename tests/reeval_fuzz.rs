//! Fuzz-style robustness tests for the opt-in final re-evaluation
//! (`Options::final_reevaluation`, `PortfolioParams::final_reevaluation`) and
//! for the public fields of `PortfolioParams` (fixed seeds, own splitmix64
//! PRNG, no new dependencies).
//!
//! For thousands of pseudo-random configurations — including edge and
//! nonsense values (reserve fractions 0/1/NaN/+-inf, a reserve that rounds
//! to zero, top_k 0/1/huge, `Fixed(0)`/`Fixed(usize::MAX)`, double-set
//! re-evaluation on both portfolio levels, `max_evaluations` 0/None, invalid
//! scheduler scalars) — this file checks the documented contracts:
//!
//! 1. the library never panics: `GA::execute` is wrapped in `catch_unwind`
//!    (the fuzz objectives never panic there) and `run_portfolio` must return
//!    its typed errors instead of letting a panic escape;
//! 2. the objective is never called more than the budget (a counter inside
//!    the objective); with the re-evaluation enabled the search phase never
//!    exceeds the carved `budget - reserve` and the re-evaluation phase never
//!    exceeds the reserve;
//! 3. an invalid configuration is a typed `Err` before the first objective
//!    call (a dedicated test lists each defect individually);
//! 4. the same seed gives a bit-identical result (`RunResult` and
//!    `PortfolioResult`, including the `FinalReevaluationReport`);
//! 5. with the option disabled (`None`) the result is bit-identical to the
//!    untouched default;
//! 6. under a noisy objective the returned x is one of the points actually
//!    passed to the objective (compared by bits).
//!
//! All arithmetic avoids libm, so results do not depend on platform math; bit
//! comparisons are always between two runs in the same test process.
use gadapt::portfolio::MAX_CMA_POPULATION;
use gadapt::{
    run_portfolio, ExitCriterion, FinalReevaluation, FinalReevaluationReport,
    FinalReevaluationSamples, GAError, GridPrecision, Options, PortfolioError, PortfolioParams,
    PortfolioResult, RunResult, Variable, GA, MAX_CMA_DIMENSION,
};
use std::cell::{Cell, RefCell};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

// ---------------------------------------------------------------------------
// Deterministic PRNG (splitmix64), no external crates
// ---------------------------------------------------------------------------

struct SplitMix64(u64);
impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }
}

fn pick<'a, T>(rng: &mut SplitMix64, items: &'a [T]) -> &'a T {
    &items[rng.below(items.len() as u64) as usize]
}

// ---------------------------------------------------------------------------
// Value pools: defaults, edge cases, nonsense values
// ---------------------------------------------------------------------------

const FRACS: &[f64] = &[
    0.0,
    1.0,
    -0.5,
    2.0,
    0.1,
    0.25,
    0.5,
    0.9,
    0.999_999,
    1e-300,
    0.5 + f64::EPSILON,
    f64::NAN,
    f64::INFINITY,
    f64::NEG_INFINITY,
];
const TOPKS: &[usize] = &[0, 1, 2, 3, 8, 64, 65_536, usize::MAX];
const SAMPLES: &[FinalReevaluationSamples] = &[
    FinalReevaluationSamples::Fixed(0),
    FinalReevaluationSamples::Fixed(1),
    FinalReevaluationSamples::Fixed(2),
    FinalReevaluationSamples::Fixed(8),
    FinalReevaluationSamples::Fixed(usize::MAX),
    FinalReevaluationSamples::SplitReserve,
];
const GA_BUDGETS: &[Option<usize>] = &[
    None,
    Some(0),
    Some(1),
    Some(2),
    Some(3),
    Some(7),
    Some(10),
    Some(100),
    Some(101),
    Some(400),
    Some(1_000),
];
const PF_BUDGETS_RAW: &[usize] = &[0, 1, 2, 3, 7, 10, 50, 100, 400, 1_000];
const CHUNKS: &[usize] = &[0, 1, 2, 7, 50, 200, usize::MAX];
const SHARES: &[f64] = &[0.0, 0.2, 0.4, 0.5, 0.6, -0.1, f64::NAN, f64::INFINITY];
const WARMS: &[usize] = &[0, 1, 3, 10, 600, usize::MAX];
const SIGMAS: &[f64] = &[
    0.0,
    -0.1,
    0.05,
    0.3,
    1.0,
    1.1,
    f64::NAN,
    f64::INFINITY,
    f64::NEG_INFINITY,
];
const INCS: &[f64] = &[0.5, 1.0, 2.0, 4.0, 1e9, f64::NAN, f64::INFINITY];
const LMULTS: &[f64] = &[0.5, 1.0, 4.0, 1e6, 1e300, f64::NAN, f64::INFINITY];
const RCAPS: &[usize] = &[0, 1, 10, 100, usize::MAX];
const POPS: &[usize] = &[3, 4, 8, 16, 32];

/// Valid decision-variable specs for the GA fuzz (continuous and discrete).
const GA_SPECS: &[(f64, f64, Option<f64>)] = &[
    (-5.0, 5.0, None),
    (0.0, 1.0, None),
    (-1e6, 1e6, None),
    (2.0, 2.0, None),
    (0.0, 10.0, Some(3.0)),
    (0.0, 1.0, Some(0.5)),
    (-1.0, 1.0, Some(0.25)),
];
/// Valid continuous specs for the portfolio fuzz (the portfolio accepts only
/// continuous bounded variables).
const PF_SPECS: &[(f64, f64)] = &[
    (0.0, 1.0),
    (-5.0, 5.0),
    (-100.0, 100.0),
    (5e-324, 1e-323),
    (0.0, f64::MAX),
];

fn mk(frac: f64, top_k: usize, samples: FinalReevaluationSamples) -> FinalReevaluation {
    FinalReevaluation {
        reserve_fraction: frac,
        top_k,
        samples,
    }
}

// ---------------------------------------------------------------------------
// Mirrors of the crate-private reserve/validation arithmetic (same f64 ops)
// ---------------------------------------------------------------------------

/// `floor(reserve_fraction * budget)` in f64, exactly as `FinalReevaluation::reserve`.
fn reserve_of(reserve_fraction: f64, budget: usize) -> usize {
    (budget as f64 * reserve_fraction) as usize
}

/// Mirror of `FinalReevaluation::validate` (the documented rules).
fn reeval_valid(cfg: &FinalReevaluation, budget: usize) -> bool {
    if !cfg.reserve_fraction.is_finite() || !(0.0..1.0).contains(&cfg.reserve_fraction) {
        return false;
    }
    let reserve = reserve_of(cfg.reserve_fraction, budget);
    if reserve == 0 || cfg.top_k == 0 {
        return false;
    }
    match cfg.samples {
        FinalReevaluationSamples::Fixed(r) => {
            r >= 1 && cfg.top_k.checked_mul(r).is_some_and(|t| t <= reserve)
        }
        FinalReevaluationSamples::SplitReserve => reserve >= cfg.top_k,
    }
}

fn draw_reeval_raw(rng: &mut SplitMix64) -> FinalReevaluation {
    mk(*pick(rng, FRACS), *pick(rng, TOPKS), *pick(rng, SAMPLES))
}

/// Rejection-sample a configuration that satisfies the documented rules for
/// `budget` (which must be at least 2).
fn draw_reeval_valid(rng: &mut SplitMix64, budget: usize) -> FinalReevaluation {
    for _ in 0..64 {
        let cfg = draw_reeval_raw(rng);
        if reeval_valid(&cfg, budget) {
            return cfg;
        }
    }
    mk(0.5, 1, FinalReevaluationSamples::SplitReserve)
}

// ---------------------------------------------------------------------------
// Objectives
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Sphere,
    Scaled,
    Noisy,
    NonfiniteCycle,
}

/// Deterministic objective value for call number `n` (1-based). `Noisy` adds a
/// deterministic per-call perturbation in [-0.5, 0.5); `NonfiniteCycle`
/// returns NaN/+inf on two of three calls and the sphere on the third.
fn value(kind: Kind, x: &[f64], n: usize) -> f64 {
    let base: f64 = x.iter().map(|v| v * v).sum();
    match kind {
        Kind::Sphere => base,
        Kind::Scaled => x.iter().map(|v| v * 1e-308).sum(),
        Kind::Noisy => {
            let noise = ((n as u64).wrapping_mul(2_654_435_761) >> 11) as f64
                / 9_007_199_254_740_992.0
                - 0.5;
            base + noise
        }
        Kind::NonfiniteCycle => match n % 3 {
            0 => f64::NAN,
            1 => f64::INFINITY,
            _ => base,
        },
    }
}

type Seen = Rc<RefCell<Vec<Vec<f64>>>>;

fn bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|v| v.to_bits()).collect()
}

fn opt_bits(value: Option<f64>) -> Option<u64> {
    value.map(|v| v.to_bits())
}

// ---------------------------------------------------------------------------
// Runners (objective counter + recorded points live inside the objective)
// ---------------------------------------------------------------------------

fn draw_ga_vars(rng: &mut SplitMix64) -> Vec<(f64, f64, Option<f64>)> {
    let n = 1 + rng.below(3) as usize;
    (0..n).map(|_| *pick(rng, GA_SPECS)).collect()
}

fn draw_pf_vars(rng: &mut SplitMix64) -> Vec<Variable> {
    let n = 1 + rng.below(4) as usize;
    (0..n)
        .map(|_| {
            let &(lo, hi) = pick(rng, PF_SPECS);
            Variable::new(lo, hi, None).expect("pre-filtered valid spec")
        })
        .collect()
}

/// Fresh default options/params, routed through functions so the field-by-field
/// construction below is not a `Default::default()` initializer (clippy
/// `field_reassign_with_default`).
fn default_options() -> Options {
    Options::default()
}

fn default_params() -> PortfolioParams {
    PortfolioParams::default()
}

/// Small valid GA options template; `timeout` is always `None` so runs are
/// deterministic and the re-evaluation plan is always fully spent.
fn ga_options_base(rng: &mut SplitMix64) -> Options {
    let mut o = default_options();
    o.population_size = *pick(rng, &[4usize, 8, 16, 32]);
    o.keep_elitism_percentage = 50.0;
    o.exit_criterion = ExitCriterion::Generations;
    o.number_of_generations = Some(1 + rng.below(50) as usize);
    o.timeout = None;
    o.probe_cost_function = rng.below(2) == 0;
    o.cache_evaluations = false;
    o.seed = rng.next_u64();
    o
}

fn ga_options_fixed() -> Options {
    let mut o = default_options();
    o.population_size = 8;
    o.keep_elitism_percentage = 50.0;
    o.exit_criterion = ExitCriterion::Generations;
    o.number_of_generations = Some(1_000);
    o.timeout = None;
    o.probe_cost_function = false;
    o.cache_evaluations = false;
    o
}

fn pf_ga_template_fixed() -> Options {
    let mut o = default_options();
    o.population_size = 8;
    o.keep_elitism_percentage = 50.0;
    o.exit_criterion = ExitCriterion::Generations;
    o.number_of_generations = Some(1_000_000);
    o.timeout = None;
    o.probe_cost_function = false;
    o.cache_evaluations = false;
    o
}

fn pf_ga_template(rng: &mut SplitMix64) -> Options {
    let mut o = pf_ga_template_fixed();
    o.population_size = *pick(rng, POPS);
    o.seed = rng.next_u64(); // overridden by the portfolio anyway
    o
}

/// One pseudo-random `PortfolioParams`, mostly over invalid values (raw mode).
fn pf_params_raw(rng: &mut SplitMix64) -> PortfolioParams {
    let mut p = default_params();
    p.seed = rng.next_u64();
    p.max_evaluations = *pick(rng, PF_BUDGETS_RAW);
    p.ga_options = pf_ga_template(rng);
    p.chunk = *pick(rng, CHUNKS);
    p.share_min = *pick(rng, SHARES);
    p.warm = *pick(rng, WARMS);
    p.sigma0 = *pick(rng, SIGMAS);
    p.inc = *pick(rng, INCS);
    p.from_best = rng.below(2) == 0;
    p.s0 = *pick(rng, SIGMAS);
    p.seed_ga = rng.below(2) == 0;
    p.lambda_mult = *pick(rng, LMULTS);
    p.restart_cap = *pick(rng, RCAPS);
    p.progress_rate = rng.below(2) == 0;
    match rng.below(10) {
        0..=4 => {
            p.final_reevaluation = Some(draw_reeval_raw(rng));
            if rng.below(4) == 0 {
                // both levels at once: must be a configuration error
                p.ga_options.final_reevaluation = Some(draw_reeval_raw(rng));
            }
        }
        5..=6 => {
            p.ga_options.final_reevaluation = Some(draw_reeval_raw(rng));
        }
        _ => {}
    }
    p
}

/// Repair a raw draw into a valid `PortfolioParams` (mirrors `validate`).
fn pf_params_valid(rng: &mut SplitMix64, dims: usize) -> PortfolioParams {
    let mut p = pf_params_raw(rng);
    if p.max_evaluations < 2 {
        p.max_evaluations = 64;
    }
    if p.chunk == 0 {
        p.chunk = 8;
    }
    if !p.share_min.is_finite() || !(0.0..=0.5).contains(&p.share_min) {
        p.share_min = 0.2;
    }
    if !(p.sigma0.is_finite() && p.sigma0 > 0.0 && p.sigma0 <= 1.0) {
        p.sigma0 = 0.3;
    }
    if !(p.s0.is_finite() && p.s0 > 0.0 && p.s0 <= 1.0) {
        p.s0 = 0.05;
    }
    if !p.inc.is_finite() || p.inc < 1.0 {
        p.inc = 2.0;
    }
    if !p.lambda_mult.is_finite() || p.lambda_mult < 1.0 {
        p.lambda_mult = 1.0;
    }
    let base_f = (4 + (3.0 * (dims as f64).ln()) as usize) as f64 * p.lambda_mult;
    let cap = MAX_CMA_POPULATION.min((1usize << 24) / dims.max(1));
    if !base_f.is_finite() || base_f.round() > cap as f64 {
        p.lambda_mult = 1.0;
    }
    if p.ga_options.population_size < 4 {
        p.ga_options.population_size = 8;
    }
    p.ga_options.final_reevaluation = None;
    if rng.below(2) == 0 {
        p.final_reevaluation = None;
    } else {
        p.final_reevaluation = Some(draw_reeval_valid(rng, p.max_evaluations));
    }
    p
}

/// Outcome of one `catch_unwind`-wrapped `GA::execute`.
type GaOutcome = Result<Result<RunResult, GAError>, Box<dyn std::any::Any + Send>>;

/// One `GA::execute` with a counting, recording objective. The objective never
/// panics, so any `Err` payload from `catch_unwind` is a library panic.
fn run_ga(
    options: &Options,
    specs: &[(f64, f64, Option<f64>)],
    kind: Kind,
) -> (usize, Seen, GaOutcome) {
    let calls = Rc::new(Cell::new(0usize));
    let seen: Seen = Rc::new(RefCell::new(Vec::new()));
    let c2 = calls.clone();
    let s2 = seen.clone();
    let mut ga = GA::new(move |x: &[f64]| {
        let n = c2.get() + 1;
        c2.set(n);
        s2.borrow_mut().push(x.to_vec());
        value(kind, x, n)
    });
    for &(lo, hi, step) in specs {
        ga.add(lo, hi, step).expect("pre-filtered valid spec");
    }
    ga.options = options.clone();
    let outcome = catch_unwind(AssertUnwindSafe(|| ga.execute()));
    (calls.get(), seen, outcome)
}

struct PfRun {
    calls: usize,
    seen: Seen,
    panicked: bool,
    result: Result<PortfolioResult, PortfolioError>,
}

fn run_pf(
    params: &PortfolioParams,
    vars: &[Variable],
    kind: Kind,
    panic_at: Option<usize>,
) -> PfRun {
    let calls = Rc::new(Cell::new(0usize));
    let seen: Seen = Rc::new(RefCell::new(Vec::new()));
    let panicked = Rc::new(Cell::new(false));
    let c2 = calls.clone();
    let s2 = seen.clone();
    let p2 = panicked.clone();
    let mut objective = move |x: &[f64]| {
        let n = c2.get() + 1;
        c2.set(n);
        s2.borrow_mut().push(x.to_vec());
        if let Some(p) = panic_at {
            if n == p {
                p2.set(true);
                panic!("injected portfolio objective panic #{n}");
            }
        }
        value(kind, x, n)
    };
    let result = run_portfolio(&mut objective, vars, params);
    PfRun {
        calls: calls.get(),
        seen,
        panicked: panicked.get(),
        result,
    }
}

// ---------------------------------------------------------------------------
// Shared checks
// ---------------------------------------------------------------------------

/// Invariants of one completed (`Ok`) GA run with the re-evaluation option in
/// whatever state `options` declares.
fn check_ga_ok(case: usize, options: &Options, result: &RunResult, calls: usize, seen: &Seen) {
    let budget = options.max_evaluations;
    assert_eq!(result.objective_evaluations, calls, "case {case}");
    assert_eq!(result.number_of_evaluations, calls, "case {case}");
    assert_eq!(seen.borrow().len(), calls, "case {case}");
    if let Some(b) = budget {
        assert!(calls <= b, "case {case}: {calls} calls exceed budget {b}");
    }
    match &options.final_reevaluation {
        Some(cfg) => {
            let b = budget.expect("case {case}: re-evaluation requires a budget");
            let reserve = reserve_of(cfg.reserve_fraction, b);
            let report = result
                .final_reevaluation
                .as_ref()
                .expect("case {case}: report missing");
            assert_eq!(report.reserve, reserve, "case {case}");
            // The pool can be empty when the carved search budget was spent
            // entirely on probes, so candidates may be 0 ("at most top_k").
            assert!(
                report.candidates <= cfg.top_k,
                "case {case}: candidates {} above top_k {}",
                report.candidates,
                cfg.top_k
            );
            assert_eq!(
                report.samples_per_candidate.len(),
                report.candidates,
                "case {case}"
            );
            assert_eq!(report.means.len(), report.candidates, "case {case}");
            let planned: usize = report.samples_per_candidate.iter().sum();
            assert!(
                planned <= reserve,
                "case {case}: planned {planned} exceeds reserve {reserve}"
            );
            // timeout is None in every fuzz template, so the whole plan is spent
            assert_eq!(
                report.evaluations, planned,
                "case {case}: re-evaluation calls differ from the plan"
            );
            assert!(calls <= b, "case {case}: {calls} calls exceed budget {b}");
            assert!(
                calls - report.evaluations <= b - reserve,
                "case {case}: search phase above the carved budget"
            );
            match report.winner {
                Some(w) => {
                    assert!(w < report.candidates, "case {case}");
                    assert!(!report.means[w].is_nan(), "case {case}");
                    assert_eq!(
                        opt_bits(report.winner_mean),
                        Some(report.means[w].to_bits()),
                        "case {case}"
                    );
                }
                None => {
                    assert!(
                        report.means.iter().all(|m| m.is_nan()),
                        "case {case}: no winner but a finite mean"
                    );
                    assert!(report.winner_mean.is_none(), "case {case}");
                }
            }
            if result.success {
                let rv = bits(&result.result_values);
                assert!(
                    seen.borrow().iter().any(|p| bits(p) == rv),
                    "case {case}: returned x is not an evaluated candidate"
                );
                if let Some(w) = report.winner {
                    assert_eq!(
                        opt_bits(result.best_objective),
                        Some(report.means[w].to_bits()),
                        "case {case}: best_objective must be the winner mean"
                    );
                }
            }
        }
        None => {
            assert!(result.final_reevaluation.is_none(), "case {case}");
            if result.success {
                let rv = bits(&result.result_values);
                assert!(
                    seen.borrow().iter().any(|p| bits(p) == rv),
                    "case {case}: returned x is not an evaluated candidate"
                );
            }
        }
    }
}

fn assert_same_report(
    case: usize,
    a: &Option<FinalReevaluationReport>,
    b: &Option<FinalReevaluationReport>,
) {
    match (a, b) {
        (None, None) => {}
        (Some(x), Some(y)) => {
            assert_eq!(x.reserve, y.reserve, "case {case}");
            assert_eq!(x.candidates, y.candidates, "case {case}");
            assert_eq!(
                x.samples_per_candidate, y.samples_per_candidate,
                "case {case}"
            );
            assert_eq!(x.evaluations, y.evaluations, "case {case}");
            assert_eq!(bits(&x.means), bits(&y.means), "case {case}");
            assert_eq!(x.winner, y.winner, "case {case}");
            assert_eq!(
                opt_bits(x.winner_mean),
                opt_bits(y.winner_mean),
                "case {case}"
            );
        }
        _ => panic!("case {case}: report presence differs"),
    }
}

fn assert_same_ga_result(case: usize, a: &RunResult, b: &RunResult) {
    assert_eq!(
        bits(&a.result_values),
        bits(&b.result_values),
        "case {case}"
    );
    assert_eq!(
        opt_bits(a.best_objective),
        opt_bits(b.best_objective),
        "case {case}"
    );
    assert_eq!(opt_bits(a.min_cost), opt_bits(b.min_cost), "case {case}");
    assert_eq!(
        bits(&a.min_cost_per_generation),
        bits(&b.min_cost_per_generation),
        "case {case}"
    );
    assert_eq!(
        a.number_of_evaluations_per_generation, b.number_of_evaluations_per_generation,
        "case {case}"
    );
    assert_eq!(
        a.objective_evaluations, b.objective_evaluations,
        "case {case}"
    );
    assert_eq!(
        a.number_of_iterations, b.number_of_iterations,
        "case {case}"
    );
    assert_eq!(a.termination_reason, b.termination_reason, "case {case}");
    assert_eq!(a.solution_status, b.solution_status, "case {case}");
    assert_eq!(a.seed, b.seed, "case {case}");
    assert_eq!(a.success, b.success, "case {case}");
    assert_same_report(case, &a.final_reevaluation, &b.final_reevaluation);
}

/// Invariants of one completed (`Ok`) portfolio run.
fn check_pf_ok(
    case: usize,
    params: &PortfolioParams,
    result: &PortfolioResult,
    calls: usize,
    seen: &Seen,
) {
    let b = params.max_evaluations;
    assert!(calls <= b, "case {case}: {calls} calls exceed budget {b}");
    assert_eq!(result.evaluations, calls, "case {case}");
    assert_eq!(seen.borrow().len(), calls, "case {case}");
    let reeval_evals = result
        .final_reevaluation
        .as_ref()
        .map_or(0, |r| r.evaluations);
    assert_eq!(
        result.ga_calls + result.cma_calls + reeval_evals,
        result.evaluations,
        "case {case}: call split mismatch"
    );
    for (i, &(n, f)) in result.best_trace.iter().enumerate() {
        assert!((1..=b).contains(&n), "case {case}: trace index {n}");
        assert!(f.is_finite(), "case {case}: trace value not finite");
        if i + 1 < result.best_trace.len() {
            assert!(
                result.best_trace[i + 1].1 < f,
                "case {case}: trace not strictly improving"
            );
        }
    }
    match &params.final_reevaluation {
        Some(cfg) => {
            let reserve = reserve_of(cfg.reserve_fraction, b);
            let report = result
                .final_reevaluation
                .as_ref()
                .expect("case {case}: report missing");
            assert_eq!(report.reserve, reserve, "case {case}");
            assert!(
                report.candidates <= cfg.top_k,
                "case {case}: candidates {} above top_k {}",
                report.candidates,
                cfg.top_k
            );
            if report.candidates == 0 {
                // Every seen observation was non-finite: non-finite values are
                // failures and never re-evaluation candidates, so there is nothing
                // to re-evaluate (empty plan, no winner).
                assert!(report.samples_per_candidate.is_empty(), "case {case}");
                assert!(report.means.is_empty(), "case {case}");
                assert_eq!(report.evaluations, 0, "case {case}");
                assert!(report.winner.is_none(), "case {case}");
                assert!(report.winner_mean.is_none(), "case {case}");
            }
            assert_eq!(
                report.samples_per_candidate.len(),
                report.candidates,
                "case {case}"
            );
            assert_eq!(report.means.len(), report.candidates, "case {case}");
            let planned: usize = report.samples_per_candidate.iter().sum();
            assert!(planned <= reserve, "case {case}: plan above reserve");
            assert_eq!(report.evaluations, planned, "case {case}");
            // the scheduler spends exactly the carved search budget
            assert_eq!(
                calls,
                b - reserve + report.evaluations,
                "case {case}: search phase must spend exactly budget - reserve"
            );
            match report.winner {
                Some(w) => {
                    assert!(w < report.candidates, "case {case}");
                    assert!(!report.means[w].is_nan(), "case {case}");
                    assert_eq!(
                        result.best.to_bits(),
                        report.means[w].to_bits(),
                        "case {case}: best must be the winner mean"
                    );
                    assert_eq!(
                        opt_bits(report.winner_mean),
                        Some(report.means[w].to_bits()),
                        "case {case}"
                    );
                    let bp = result
                        .best_point
                        .as_ref()
                        .expect("case {case}: winner point");
                    let bb = bits(bp);
                    assert!(
                        seen.borrow().iter().any(|p| bits(p) == bb),
                        "case {case}: winner point is not an evaluated point"
                    );
                }
                None => {
                    assert!(
                        report.means.iter().all(|m| m.is_nan()),
                        "case {case}: no winner but a finite mean"
                    );
                    assert!(report.winner_mean.is_none(), "case {case}");
                    if result.best.is_finite() {
                        assert_eq!(
                            result.best_trace.last().map(|&(_, f)| f.to_bits()),
                            Some(result.best.to_bits()),
                            "case {case}"
                        );
                    } else {
                        assert!(
                            result.best_trace.is_empty() && result.best_point.is_none(),
                            "case {case}"
                        );
                    }
                }
            }
        }
        None => {
            assert!(result.final_reevaluation.is_none(), "case {case}");
            assert_eq!(
                result.ga_calls + result.cma_calls,
                result.evaluations,
                "case {case}"
            );
            if result.best.is_finite() {
                assert_eq!(
                    result.best_trace.last().map(|&(_, f)| f.to_bits()),
                    Some(result.best.to_bits()),
                    "case {case}"
                );
                assert!(result.best_point.is_some(), "case {case}");
            } else {
                assert!(
                    result.best_trace.is_empty() && result.best_point.is_none(),
                    "case {case}"
                );
            }
        }
    }
}

fn assert_same_pf_result(case: usize, a: &PortfolioResult, b: &PortfolioResult) {
    assert_eq!(a.evaluations, b.evaluations, "case {case}");
    assert_eq!(a.ga_calls, b.ga_calls, "case {case}");
    assert_eq!(a.cma_calls, b.cma_calls, "case {case}");
    assert_eq!(a.ga_restarts, b.ga_restarts, "case {case}");
    assert_eq!(a.cma_restarts, b.cma_restarts, "case {case}");
    assert_eq!(a.best.to_bits(), b.best.to_bits(), "case {case}");
    let pb = |p: &Option<Vec<f64>>| p.as_ref().map(|v| bits(v));
    assert_eq!(pb(&a.best_point), pb(&b.best_point), "case {case}");
    assert_eq!(a.best_trace.len(), b.best_trace.len(), "case {case}");
    for (x, y) in a.best_trace.iter().zip(&b.best_trace) {
        assert_eq!(x.0, y.0, "case {case}");
        assert_eq!(x.1.to_bits(), y.1.to_bits(), "case {case}");
    }
    assert_same_report(case, &a.final_reevaluation, &b.final_reevaluation);
}

// ---------------------------------------------------------------------------
// (1) + (2) + (3): random GA `final_reevaluation` combinations
// ---------------------------------------------------------------------------

#[test]
fn fuzz_ga_final_reevaluation_combinations_never_panic_and_keep_the_budget() {
    const CASES: usize = 1_400;
    let mut rng = SplitMix64::new(0x5EED_2026_1128_1101);
    let mut ok_runs = 0usize;
    let mut cfg_errs = 0usize;
    for case in 0..CASES {
        let specs = draw_ga_vars(&mut rng);
        let mut options = ga_options_base(&mut rng);
        let budget = *pick(&mut rng, GA_BUDGETS);
        options.max_evaluations = budget;
        match rng.below(10) {
            0..=4 => options.final_reevaluation = Some(draw_reeval_raw(&mut rng)),
            _ => {
                if let Some(b) = budget {
                    if b >= 2 {
                        options.final_reevaluation = Some(draw_reeval_valid(&mut rng, b));
                    }
                }
            }
        }
        // raw cross-field combinations
        if rng.below(8) == 0 && options.final_reevaluation.is_some() {
            options.max_evaluations = None; // re-evaluation requires a budget
        }
        if rng.below(8) == 0 {
            options.reliability_mode = true;
            options.acceptable_cost = Some(0.0);
            if rng.below(2) == 0 {
                options.discrete_certification = true; // + re-evaluation: error
            }
            if options.max_evaluations.is_none() {
                options.max_evaluations = Some(64);
            }
        }
        let kind = *pick(
            &mut rng,
            &[
                Kind::Sphere,
                Kind::Scaled,
                Kind::Noisy,
                Kind::NonfiniteCycle,
            ],
        );
        let (calls, seen, outcome) = run_ga(&options, &specs, kind);
        match outcome {
            Err(_) => {
                panic!("case {case}: library panic outside the objective (options {options:?})")
            }
            Ok(Err(GAError::Configuration(_))) => {
                assert_eq!(calls, 0, "case {case}: calls before a configuration error");
                cfg_errs += 1;
            }
            Ok(Err(e)) => panic!("case {case}: unexpected error {e}"),
            Ok(Ok(result)) => {
                ok_runs += 1;
                check_ga_ok(case, &options, &result, calls, &seen);
            }
        }
    }
    eprintln!(
        "reeval_fuzz GA combinatorial: cases={CASES} ok_runs={ok_runs} config_errors={cfg_errs} library_panics=0"
    );
}

// ---------------------------------------------------------------------------
// (3) precise: each single defect is a configuration error before any call
// ---------------------------------------------------------------------------

#[test]
fn fuzz_ga_final_reevaluation_defects_are_configuration_errors_before_any_call() {
    type Defect = (&'static str, fn(&mut Options));
    const SPLIT: FinalReevaluationSamples = FinalReevaluationSamples::SplitReserve;
    let defects: Vec<Defect> = vec![
        ("reeval without max_evaluations", |o| {
            o.max_evaluations = None;
            o.final_reevaluation = Some(mk(0.25, 4, SPLIT));
        }),
        ("reserve_fraction=0", |o| {
            o.final_reevaluation = Some(mk(0.0, 4, SPLIT));
        }),
        ("reserve_fraction=1", |o| {
            o.final_reevaluation = Some(mk(1.0, 4, SPLIT));
        }),
        ("reserve_fraction=-0.5", |o| {
            o.final_reevaluation = Some(mk(-0.5, 4, SPLIT));
        }),
        ("reserve_fraction=2", |o| {
            o.final_reevaluation = Some(mk(2.0, 4, SPLIT));
        }),
        ("reserve_fraction=NaN", |o| {
            o.final_reevaluation = Some(mk(f64::NAN, 4, SPLIT));
        }),
        ("reserve_fraction=inf", |o| {
            o.final_reevaluation = Some(mk(f64::INFINITY, 4, SPLIT));
        }),
        ("reserve_fraction=-inf", |o| {
            o.final_reevaluation = Some(mk(f64::NEG_INFINITY, 4, SPLIT));
        }),
        ("reserve rounds to zero (budget 10, frac 0.01)", |o| {
            o.max_evaluations = Some(10);
            o.final_reevaluation = Some(mk(0.01, 1, SPLIT));
        }),
        ("top_k=0", |o| {
            o.final_reevaluation = Some(mk(0.25, 0, SPLIT));
        }),
        ("Fixed(0)", |o| {
            o.final_reevaluation = Some(mk(0.25, 4, FinalReevaluationSamples::Fixed(0)));
        }),
        ("top_k*Fixed exceeds reserve (reserve 100 < 4*26)", |o| {
            o.final_reevaluation = Some(mk(0.25, 4, FinalReevaluationSamples::Fixed(26)));
        }),
        ("top_k=usize::MAX with Fixed(1)", |o| {
            o.final_reevaluation = Some(mk(0.5, usize::MAX, FinalReevaluationSamples::Fixed(1)));
        }),
        ("SplitReserve reserve < top_k (5 < 8)", |o| {
            o.max_evaluations = Some(100);
            o.final_reevaluation = Some(mk(0.05, 8, SPLIT));
        }),
        ("reeval + discrete_certification", |o| {
            o.reliability_mode = true;
            o.acceptable_cost = Some(0.0);
            o.discrete_certification = true;
            o.final_reevaluation = Some(mk(0.25, 4, SPLIT));
        }),
        ("max_evaluations=Some(0) with reeval", |o| {
            o.max_evaluations = Some(0);
            o.final_reevaluation = Some(mk(0.25, 4, SPLIT));
        }),
    ];
    let specs = [(-5.0, 5.0, None)];
    // Positive controls: valid re-evaluation configurations run and report.
    for cfg in [
        mk(0.25, 4, SPLIT),
        mk(0.25, 4, FinalReevaluationSamples::Fixed(25)), // 4*25 == reserve 100
        mk(0.5, 1, SPLIT),
    ] {
        let mut options = ga_options_fixed();
        options.max_evaluations = Some(400);
        options.final_reevaluation = Some(cfg);
        let (calls, seen, outcome) = run_ga(&options, &specs, Kind::Sphere);
        let Ok(Ok(result)) = outcome else {
            panic!("positive control must run: {outcome:?}")
        };
        assert!(calls > 0 && calls <= 400);
        check_ga_ok(999_000, &options, &result, calls, &seen);
    }
    for (name, defect) in &defects {
        let mut options = ga_options_fixed();
        options.max_evaluations = Some(400);
        defect(&mut options);
        let (calls, _seen, outcome) = run_ga(&options, &specs, Kind::Sphere);
        assert!(
            matches!(outcome, Ok(Err(GAError::Configuration(_)))),
            "defect {name}: expected a pre-call Configuration error, got {outcome:?}"
        );
        assert_eq!(calls, 0, "defect {name}: calls before the error");
    }
    eprintln!(
        "reeval_fuzz GA defects: {} defects rejected before any objective call; 3 positive controls ran",
        defects.len()
    );
}

/// A huge but valid budget: the reserve is large in absolute terms, the run
/// must still stay within the budget and spend the reserve exactly.
#[test]
fn ga_final_reevaluation_huge_budget_stays_within_budget_and_spends_the_reserve() {
    let mut options = ga_options_fixed();
    options.number_of_generations = Some(2);
    options.max_evaluations = Some(1_000_000);
    options.final_reevaluation = Some(mk(0.1, 8, FinalReevaluationSamples::SplitReserve));
    let specs = [(-5.0, 5.0, None), (0.0, 1.0, None)];
    let (calls, seen, outcome) = run_ga(&options, &specs, Kind::Noisy);
    let Ok(Ok(result)) = outcome else {
        panic!("huge-budget run must succeed: {outcome:?}")
    };
    assert!(calls <= 1_000_000);
    check_ga_ok(999_001, &options, &result, calls, &seen);
    let report = result.final_reevaluation.expect("report");
    assert_eq!(report.reserve, 100_000);
    assert_eq!(report.evaluations, 100_000);
    assert_eq!(report.samples_per_candidate.iter().sum::<usize>(), 100_000);
    eprintln!(
        "reeval_fuzz GA huge budget: calls={calls} reserve=100000 evaluations={}",
        report.evaluations
    );
}

// ---------------------------------------------------------------------------
// (4): determinism — same seed, same options => bit-identical run
// ---------------------------------------------------------------------------

#[test]
fn fuzz_ga_final_reevaluation_same_seed_is_bit_identical() {
    const CASES: usize = 250;
    let mut rng = SplitMix64::new(0x5EED_2026_1128_1103);
    let mut compared = 0usize;
    let mut both_err = 0usize;
    for case in 0..CASES {
        let specs = draw_ga_vars(&mut rng);
        let mut options = ga_options_base(&mut rng);
        let budget = *pick(
            &mut rng,
            &[
                Some(2usize),
                Some(3),
                Some(7),
                Some(10),
                Some(100),
                Some(400),
                Some(1_000),
            ],
        );
        options.max_evaluations = budget;
        if rng.below(4) == 0 {
            options.final_reevaluation = Some(draw_reeval_raw(&mut rng)); // may be invalid
        } else {
            options.final_reevaluation = Some(draw_reeval_valid(&mut rng, budget.unwrap()));
        }
        let kind = *pick(&mut rng, &[Kind::Sphere, Kind::Noisy, Kind::NonfiniteCycle]);
        let (calls_a, _sa, a) = run_ga(&options, &specs, kind);
        let (calls_b, _sb, b) = run_ga(&options, &specs, kind);
        assert_eq!(calls_a, calls_b, "case {case}: call count differs");
        match (a, b) {
            (Ok(Ok(ra)), Ok(Ok(rb))) => {
                assert_same_ga_result(case, &ra, &rb);
                compared += 1;
            }
            (Ok(Err(GAError::Configuration(x))), Ok(Err(GAError::Configuration(y)))) => {
                assert_eq!(x, y, "case {case}: different configuration error");
                assert_eq!(calls_a, 0, "case {case}: calls before the error");
                both_err += 1;
            }
            (Ok(Err(e)), _) => panic!("case {case}: unexpected error {e}"),
            _ => panic!("case {case}: library panic in a determinism run"),
        }
    }
    eprintln!(
        "reeval_fuzz GA determinism: cases={CASES} bit_identical_ok_runs={compared} identical_config_errors={both_err}"
    );
}

// ---------------------------------------------------------------------------
// (5) + (6): option disabled is bit-identical to the untouched default; under
// a noisy objective the returned x is an actually evaluated point
// ---------------------------------------------------------------------------

#[test]
fn fuzz_ga_reeval_disabled_is_bit_identical_to_untouched_options() {
    const CASES: usize = 150;
    let mut rng = SplitMix64::new(0x5EED_2026_1128_1104);
    let mut compared = 0usize;
    for case in 0..CASES {
        let specs = draw_ga_vars(&mut rng);
        let mut options = ga_options_base(&mut rng);
        options.max_evaluations = Some(1 + rng.below(400) as usize);
        assert!(options.final_reevaluation.is_none());
        let mut explicit = options.clone();
        explicit.final_reevaluation = None; // set explicitly after construction
        let kind = *pick(&mut rng, &[Kind::Sphere, Kind::Noisy]);
        let (calls_a, seen_a, a) = run_ga(&options, &specs, kind);
        let (calls_b, _seen_b, b) = run_ga(&explicit, &specs, kind);
        assert_eq!(calls_a, calls_b, "case {case}");
        match (a, b) {
            (Ok(Ok(ra)), Ok(Ok(rb))) => {
                assert_same_ga_result(case, &ra, &rb);
                assert!(ra.final_reevaluation.is_none(), "case {case}");
                check_ga_ok(case, &options, &ra, calls_a, &seen_a);
                compared += 1;
            }
            (Ok(Err(GAError::Configuration(_))), Ok(Err(GAError::Configuration(_)))) => {}
            _ => panic!("case {case}: unexpected outcome pair"),
        }
    }
    eprintln!("reeval_fuzz GA disabled parity: cases={CASES} bit_identical_runs={compared}");
}

#[test]
fn fuzz_ga_noisy_objective_returns_an_actually_evaluated_point() {
    const CASES: usize = 300;
    let mut rng = SplitMix64::new(0x5EED_2026_1128_1105);
    let mut checked = 0usize;
    for case in 0..CASES {
        let specs = draw_ga_vars(&mut rng);
        let mut options = ga_options_base(&mut rng);
        let budget = 2 + rng.below(400) as usize;
        options.max_evaluations = Some(budget);
        if rng.below(2) == 0 {
            options.final_reevaluation = Some(draw_reeval_valid(&mut rng, budget));
        }
        let kind = *pick(&mut rng, &[Kind::Noisy, Kind::Noisy, Kind::NonfiniteCycle]);
        let (calls, seen, outcome) = run_ga(&options, &specs, kind);
        match outcome {
            Err(_) => panic!("case {case}: library panic"),
            Ok(Err(GAError::Configuration(_))) => {
                assert_eq!(calls, 0, "case {case}");
            }
            Ok(Err(e)) => panic!("case {case}: {e}"),
            Ok(Ok(result)) => {
                checked += 1;
                check_ga_ok(case, &options, &result, calls, &seen);
            }
        }
    }
    eprintln!("reeval_fuzz GA noisy membership: cases={CASES} runs_checked={checked}");
}

// ---------------------------------------------------------------------------
// (1) + (2) + (3): random `PortfolioParams` combinations
// ---------------------------------------------------------------------------

#[test]
fn fuzz_portfolio_params_combinations_never_panic_and_keep_the_budget() {
    const CASES: usize = 300;
    let mut rng = SplitMix64::new(0x5EED_2026_1128_1106);
    let mut ok_runs = 0usize;
    let mut cfg_errs = 0usize;
    for case in 0..CASES {
        let vars = draw_pf_vars(&mut rng);
        let dims = vars.len();
        let params = match rng.below(5) {
            0..=2 => pf_params_raw(&mut rng), // mostly invalid
            _ => pf_params_valid(&mut rng, dims),
        };
        let kind = *pick(&mut rng, &[Kind::Sphere, Kind::Noisy, Kind::NonfiniteCycle]);
        let run = run_pf(&params, &vars, kind, None);
        match run.result {
            Err(PortfolioError::Configuration(_)) => {
                assert_eq!(
                    run.calls, 0,
                    "case {case}: calls before a configuration error"
                );
                cfg_errs += 1;
            }
            Err(PortfolioError::Panic(m)) | Err(PortfolioError::ArmPanic(m)) => {
                panic!("case {case}: panic without an injected objective panic: {m}")
            }
            Ok(result) => {
                ok_runs += 1;
                check_pf_ok(case, &params, &result, run.calls, &run.seen);
            }
        }
    }
    eprintln!(
        "reeval_fuzz portfolio combinatorial: cases={CASES} ok_runs={ok_runs} config_errors={cfg_errs} library_panics=0"
    );
}

// ---------------------------------------------------------------------------
// (3) precise: each single `PortfolioParams` / variable defect
// ---------------------------------------------------------------------------

#[test]
fn fuzz_portfolio_params_defects_are_configuration_errors_before_any_call() {
    type Defect = (&'static str, fn(&mut PortfolioParams, &mut Vec<Variable>));
    const SPLIT: FinalReevaluationSamples = FinalReevaluationSamples::SplitReserve;
    let defects: Vec<Defect> = vec![
        ("max_evaluations=0", |p, _| p.max_evaluations = 0),
        ("chunk=0", |p, _| p.chunk = 0),
        ("share_min=0.6", |p, _| p.share_min = 0.6),
        ("share_min=-0.1", |p, _| p.share_min = -0.1),
        ("share_min=NaN", |p, _| p.share_min = f64::NAN),
        ("share_min=inf", |p, _| p.share_min = f64::INFINITY),
        ("sigma0=0", |p, _| p.sigma0 = 0.0),
        ("sigma0=1.1", |p, _| p.sigma0 = 1.1),
        ("sigma0=NaN", |p, _| p.sigma0 = f64::NAN),
        ("sigma0=-inf", |p, _| p.sigma0 = f64::NEG_INFINITY),
        ("s0=0", |p, _| p.s0 = 0.0),
        ("s0=NaN", |p, _| p.s0 = f64::NAN),
        ("inc=0.5", |p, _| p.inc = 0.5),
        ("inc=NaN", |p, _| p.inc = f64::NAN),
        ("inc=inf", |p, _| p.inc = f64::INFINITY),
        ("lambda_mult=0.5", |p, _| p.lambda_mult = 0.5),
        ("lambda_mult=NaN", |p, _| p.lambda_mult = f64::NAN),
        ("lambda_mult=inf", |p, _| p.lambda_mult = f64::INFINITY),
        ("lambda_mult=1e300 (base above cap)", |p, _| {
            p.lambda_mult = 1e300
        }),
        ("ga population=3", |p, _| p.ga_options.population_size = 3),
        ("ga elitism=101", |p, _| {
            p.ga_options.keep_elitism_percentage = 101.0
        }),
        ("empty variables", |_, v| v.clear()),
        ("discrete variable", |_, v| {
            *v = vec![Variable::new(0.0, 1.0, Some(0.5)).unwrap()]
        }),
        ("explicit grid precision", |_, v| {
            *v = vec![Variable::new_with_precision(
                0.0,
                1.0,
                Some(0.5),
                GridPrecision::DecimalPlaces(1),
            )
            .unwrap()]
        }),
        ("min>max", |_, v| {
            let mut x = Variable::new(0.0, 1.0, None).unwrap();
            x.min = 2.0;
            *v = vec![x];
        }),
        ("NaN bound", |_, v| {
            let mut x = Variable::new(0.0, 1.0, None).unwrap();
            x.max = f64::NAN;
            *v = vec![x];
        }),
        ("width overflow [-MAX, MAX]", |_, v| {
            *v = vec![Variable::new(-f64::MAX, f64::MAX, None).unwrap()]
        }),
        ("too many dimensions", |_, v| {
            *v = (0..MAX_CMA_DIMENSION + 1)
                .map(|_| Variable::new(0.0, 1.0, None).unwrap())
                .collect();
        }),
        ("reeval on both levels", |p, _| {
            p.final_reevaluation = Some(mk(0.25, 4, SPLIT));
            p.ga_options.final_reevaluation = Some(mk(0.25, 4, SPLIT));
        }),
        ("reeval in ga_options only", |p, _| {
            p.ga_options.final_reevaluation = Some(mk(0.25, 4, SPLIT));
        }),
        ("reeval frac=0", |p, _| {
            p.final_reevaluation = Some(mk(0.0, 4, SPLIT));
        }),
        ("reeval frac=1", |p, _| {
            p.final_reevaluation = Some(mk(1.0, 4, SPLIT));
        }),
        ("reeval frac=NaN", |p, _| {
            p.final_reevaluation = Some(mk(f64::NAN, 4, SPLIT));
        }),
        (
            "reeval reserve rounds to zero (budget 10, frac 0.01)",
            |p, _| {
                p.max_evaluations = 10;
                p.final_reevaluation = Some(mk(0.01, 1, SPLIT));
            },
        ),
        ("reeval top_k=0", |p, _| {
            p.final_reevaluation = Some(mk(0.25, 0, SPLIT));
        }),
        ("reeval Fixed(0)", |p, _| {
            p.final_reevaluation = Some(mk(0.25, 4, FinalReevaluationSamples::Fixed(0)));
        }),
        ("reeval top_k*Fixed exceeds reserve (100 < 4*26)", |p, _| {
            p.final_reevaluation = Some(mk(0.25, 4, FinalReevaluationSamples::Fixed(26)));
        }),
        ("reeval SplitReserve reserve < top_k (5 < 8)", |p, _| {
            p.max_evaluations = 100;
            p.final_reevaluation = Some(mk(0.05, 8, SPLIT));
        }),
    ];
    // Positive controls: a plain valid run spends the exact budget; a valid
    // re-evaluation run splits budget = search + reserve exactly.
    let vars = || {
        vec![
            Variable::new(0.0, 1.0, None).unwrap(),
            Variable::new(-2.0, 2.0, None).unwrap(),
        ]
    };
    {
        let mut params = default_params();
        params.seed = 7;
        params.max_evaluations = 200;
        params.ga_options = pf_ga_template_fixed();
        let run = run_pf(&params, &vars(), Kind::Sphere, None);
        let Ok(result) = &run.result else {
            panic!("positive control must run: {:?}", run.result)
        };
        assert_eq!(run.calls, 200);
        check_pf_ok(999_002, &params, result, run.calls, &run.seen);
    }
    {
        let mut params = default_params();
        params.seed = 8;
        params.max_evaluations = 400;
        params.ga_options = pf_ga_template_fixed();
        params.final_reevaluation = Some(mk(0.25, 4, SPLIT)); // reserve 100
        let run = run_pf(&params, &vars(), Kind::Noisy, None);
        let Ok(result) = &run.result else {
            panic!("reeval positive control must run: {:?}", run.result)
        };
        assert_eq!(run.calls, 400);
        check_pf_ok(999_003, &params, result, run.calls, &run.seen);
        assert_eq!(result.final_reevaluation.as_ref().unwrap().evaluations, 100);
    }
    for (name, defect) in &defects {
        let mut params = default_params();
        params.seed = 11;
        params.max_evaluations = 200;
        params.ga_options = pf_ga_template_fixed();
        let mut vars = vars();
        defect(&mut params, &mut vars);
        let run = run_pf(&params, &vars, Kind::Sphere, None);
        match &run.result {
            Err(PortfolioError::Configuration(_)) => {
                assert_eq!(run.calls, 0, "defect {name}: calls before the error")
            }
            other => {
                panic!("defect {name}: expected a pre-call Configuration error, got {other:?}")
            }
        }
    }
    eprintln!(
        "reeval_fuzz portfolio defects: {} defects rejected before any objective call; 2 positive controls ran",
        defects.len()
    );
}

// ---------------------------------------------------------------------------
// (4) + (5) + (6): portfolio determinism, disabled parity, noisy winner
// ---------------------------------------------------------------------------

#[test]
fn fuzz_portfolio_final_reevaluation_determinism_and_disabled_parity() {
    const CASES: usize = 90;
    let mut rng = SplitMix64::new(0x5EED_2026_1128_1107);
    let mut compared = 0usize;
    let mut parity = 0usize;
    for case in 0..CASES {
        let vars = draw_pf_vars(&mut rng);
        let mut params = pf_params_valid(&mut rng, vars.len());
        if rng.below(2) == 0 {
            params.final_reevaluation = None; // disabled-parity arm
        }
        let kind = *pick(
            &mut rng,
            &[Kind::Noisy, Kind::Noisy, Kind::Sphere, Kind::NonfiniteCycle],
        );
        let a = run_pf(&params, &vars, kind, None);
        let b = run_pf(&params, &vars, kind, None);
        assert_eq!(a.calls, b.calls, "case {case}: call count differs");
        let (Ok(ra), Ok(rb)) = (&a.result, &b.result) else {
            panic!(
                "case {case}: valid params must run: {:?} vs {:?}",
                a.result, b.result
            )
        };
        assert_same_pf_result(case, ra, rb);
        check_pf_ok(case, &params, ra, a.calls, &a.seen);
        compared += 1;
        if params.final_reevaluation.is_none() {
            // explicit None after construction == untouched default field
            let mut p2 = params.clone();
            p2.final_reevaluation = None;
            let c = run_pf(&p2, &vars, kind, None);
            let Ok(rc) = &c.result else {
                panic!("case {case}: parity run must succeed")
            };
            assert_eq!(a.calls, c.calls, "case {case}");
            assert_same_pf_result(case, ra, rc);
            parity += 1;
        }
    }
    eprintln!(
        "reeval_fuzz portfolio determinism: cases={CASES} bit_identical_runs={compared} disabled_parity_runs={parity}"
    );
}

// ---------------------------------------------------------------------------
// (1): a panicking portfolio objective becomes a typed error, budget holds
// ---------------------------------------------------------------------------

#[test]
fn fuzz_portfolio_objective_panic_is_a_typed_error_and_never_overruns_the_budget() {
    const CASES: usize = 24;
    let mut rng = SplitMix64::new(0x5EED_2026_1128_1108);
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("");
        if !message.contains("injected portfolio objective panic") {
            previous(info);
        }
    }));
    let mut typed = 0usize;
    let mut beyond = 0usize;
    for case in 0..CASES {
        let vars = draw_pf_vars(&mut rng);
        let mut params = pf_params_valid(&mut rng, vars.len());
        params.max_evaluations = 20 + rng.below(180) as usize;
        params.ga_options.final_reevaluation = None;
        params.final_reevaluation = if rng.below(2) == 0 {
            Some(draw_reeval_valid(&mut rng, params.max_evaluations))
        } else {
            None
        };
        let panic_at = 1 + rng.below(params.max_evaluations as u64 + 8) as usize;
        let run = run_pf(&params, &vars, Kind::Noisy, Some(panic_at));
        assert!(
            run.calls <= params.max_evaluations,
            "case {case}: {} calls exceed budget {}",
            run.calls,
            params.max_evaluations
        );
        if run.panicked {
            match &run.result {
                Err(PortfolioError::Panic(m)) => {
                    assert!(
                        m.contains("injected portfolio objective panic"),
                        "case {case}: unexpected panic message {m}"
                    );
                    typed += 1;
                }
                other => panic!("case {case}: expected typed Panic, got {other:?}"),
            }
        } else {
            assert!(
                run.result.is_ok(),
                "case {case}: panic not reached but the run is not Ok"
            );
            beyond += 1;
        }
    }
    // The filtering hook stays installed for the rest of the test binary, as
    // in tests/options_fuzz.rs; panics are still caught by catch_unwind.
    eprintln!(
        "reeval_fuzz portfolio panic: cases={CASES} typed_panic_errors={typed} panic_beyond_budget={beyond}"
    );
}
