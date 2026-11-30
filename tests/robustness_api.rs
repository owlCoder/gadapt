//! Robustness tests for the public-API guarantees claimed in README.md, the
//! rustdoc of `gadapt`, and docs/PARITY.md:
//!
//! - the evaluation budget (`Options::max_evaluations`) is a hard cap on real
//!   objective calls, including budgets of 1 and budgets below the population
//!   size; `Some(0)` is rejected as a configuration error before any call;
//! - a fixed seed is bit-deterministic within one process; a different seed
//!   changes the run flow;
//! - NaN / +-inf / callback errors / panics of the objective are charged to the
//!   budget and never cause a budget overrun;
//! - every objective call receives a point inside the declared variable
//!   domain (fixed variables and discrete grids included), also for extreme
//!   bounds;
//! - `run_portfolio` honors the same budget, domain, determinism and panic
//!   guarantees;
//! - the exit criteria (`ExitCriterion::*`, exit callback, timeout) stop the
//!   run within the budget.
//!
//! The tests use only arithmetic without libm (`+ - *`, `powi`), so they do
//! not depend on libm bit-identity across platforms; bit comparisons are always
//! between two runs inside the same test process. "Property" loops use a small
//! local splitmix64 generator instead of a proptest-style dependency.
use gadapt::{
    run_portfolio, ExitCriterion, GAError, Options, PortfolioError, PortfolioParams, RunResult,
    RunWarning, SolutionStatus, Termination, Variable, GA,
};
use std::time::Duration;

/// Small deterministic generator for the property loops (splitmix64).
struct SplitMix64(u64);
impl SplitMix64 {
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

fn bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|v| v.to_bits()).collect()
}

/// Sphere objective; only integer powers, no libm calls.
fn sphere(x: &[f64]) -> f64 {
    x.iter().map(|v| v * v).sum()
}

/// Finite for every finite input, including |x| up to f64::MAX.
fn scaled(x: &[f64]) -> f64 {
    x.iter().map(|v| v * 1e-308).sum()
}

fn assert_same_run(a: &RunResult, b: &RunResult) {
    assert_eq!(bits(&a.result_values), bits(&b.result_values));
    assert_eq!(
        a.best_objective.map(|v| v.to_bits()),
        b.best_objective.map(|v| v.to_bits())
    );
    assert_eq!(
        a.best_violation.map(|v| v.to_bits()),
        b.best_violation.map(|v| v.to_bits())
    );
    assert_eq!(
        bits(&a.min_cost_per_generation),
        bits(&b.min_cost_per_generation)
    );
    assert_eq!(
        a.number_of_evaluations_per_generation,
        b.number_of_evaluations_per_generation
    );
    assert_eq!(a.objective_evaluations, b.objective_evaluations);
    assert_eq!(a.valid_objective_evaluations, b.valid_objective_evaluations);
    assert_eq!(
        a.invalid_objective_evaluations,
        b.invalid_objective_evaluations
    );
    assert_eq!(a.number_of_iterations, b.number_of_iterations);
    assert_eq!(a.termination_reason, b.termination_reason);
    assert_eq!(a.solution_status, b.solution_status);
    assert_eq!(a.warnings, b.warnings);
    assert_eq!(a.seed, b.seed);
    let pa = a
        .initial_population
        .as_ref()
        .map(|p| p.iter().map(|g| bits(g)).collect::<Vec<_>>());
    let pb = b
        .initial_population
        .as_ref()
        .map(|p| p.iter().map(|g| bits(g)).collect::<Vec<_>>());
    assert_eq!(pa, pb);
}

fn run_sphere(seed: u64) -> RunResult {
    let mut ga = GA::new(sphere);
    for _ in 0..3 {
        ga.add(-5.0, 5.0, None).unwrap();
    }
    ga.options.seed = seed;
    ga.options.timeout = None;
    ga.options.population_size = 16;
    ga.options.max_evaluations = Some(400);
    ga.options.capture_initial_population = true;
    ga.execute().unwrap()
}

/// Run a GA with a counting, recording objective; returns (calls, result).
fn run_and_record(
    seed: u64,
    budget: usize,
    specs: &[(f64, f64, Option<f64>)],
    cache: bool,
    probes: bool,
    record: &mut Vec<Vec<f64>>,
) -> (usize, RunResult) {
    let mut calls = 0usize;
    let result = {
        let mut ga = GA::new(|x: &[f64]| {
            calls += 1;
            record.push(x.to_vec());
            scaled(x)
        });
        for &(min, max, step) in specs {
            ga.add(min, max, step).unwrap();
        }
        ga.options.seed = seed;
        ga.options.timeout = None;
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(budget);
        ga.options.cache_evaluations = cache;
        ga.options.probe_cost_function = probes;
        ga.execute().unwrap()
    };
    (calls, result)
}

/// Domain check for one recorded objective call. The legacy boundary probes
/// (enabled by default) deliberately evaluate the two extreme corner vectors,
/// whose coordinates are `v.min`/`v.max` and may lie off a discrete grid; every
/// other call must satisfy `Variable::contains` exactly.
fn check_point_in_domain(point: &[f64], variables: &[Variable], probes: bool, context: &str) {
    let lower: Vec<f64> = variables.iter().map(|v| v.min).collect();
    let upper: Vec<f64> = variables.iter().map(|v| v.max).collect();
    let is_probe_corner = probes && (point == lower.as_slice() || point == upper.as_slice());
    for (x, var) in point.iter().zip(variables) {
        assert!(x.is_finite(), "{context}: non-finite coordinate {x}");
        assert!(
            var.min <= *x && *x <= var.max,
            "{context}: {x} outside [{}, {}]",
            var.min,
            var.max
        );
        if !is_probe_corner {
            assert!(
                var.contains(*x),
                "{context}: point {point:?} not in the domain of {var:?}"
            );
        }
    }
}

fn check_result_invariants(r: &RunResult, calls: usize, budget: usize, dims: usize, seed: u64) {
    assert!(calls <= budget, "calls {calls} exceed budget {budget}");
    assert_eq!(r.objective_evaluations, calls);
    assert_eq!(r.number_of_evaluations, calls);
    assert_eq!(
        r.valid_objective_evaluations + r.invalid_objective_evaluations,
        calls,
        "every charged call must be classified valid or invalid"
    );
    assert_eq!(r.success, r.best_objective.is_some());
    assert_eq!(r.seed, seed);
    let per_gen = &r.number_of_evaluations_per_generation;
    assert_eq!(per_gen.len(), r.min_cost_per_generation.len());
    assert!(per_gen.iter().all(|&n| n <= budget));
    assert!(per_gen.windows(2).all(|w| w[0] <= w[1]));
    if r.success {
        assert_eq!(r.result_values.len(), dims);
        assert!(r.best_objective.unwrap().is_finite());
    }
}

// ---------------------------------------------------------------------------
// Evaluation budget
// ---------------------------------------------------------------------------

#[test]
fn zero_budget_is_a_configuration_error_before_any_call() {
    let mut calls = 0usize;
    let mut ga = GA::new(|_: &[f64]| {
        calls += 1;
        0.0
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.max_evaluations = Some(0);
    let err = ga.execute().unwrap_err();
    assert!(matches!(err, GAError::Configuration(_)));
    drop(ga);
    assert_eq!(
        calls, 0,
        "Some(0) must be rejected before any objective call"
    );
}

#[test]
fn evaluations_criterion_requires_a_budget_before_any_call() {
    let mut calls = 0usize;
    let mut ga = GA::new(|_: &[f64]| {
        calls += 1;
        0.0
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.exit_criterion = ExitCriterion::Evaluations;
    let err = ga.execute().unwrap_err();
    assert!(matches!(err, GAError::Configuration(_)));
    drop(ga);
    assert_eq!(calls, 0);
}

#[test]
fn budgets_at_and_below_population_are_never_exceeded() {
    for probes in [true, false] {
        for budget in [1usize, 2, 3, 5, 8] {
            let mut calls = 0usize;
            let r = {
                let mut ga = GA::new(|x: &[f64]| {
                    calls += 1;
                    sphere(x)
                });
                ga.add(-5.0, 5.0, None).unwrap();
                ga.options.population_size = 8;
                ga.options.probe_cost_function = probes;
                ga.options.max_evaluations = Some(budget);
                ga.options.timeout = None;
                ga.execute().unwrap()
            };
            assert_eq!(calls, budget, "probes={probes} budget={budget}");
            assert_eq!(r.objective_evaluations, budget);
            assert_eq!(r.termination_reason, Termination::EvaluationBudget);
            assert_eq!(
                r.valid_objective_evaluations + r.invalid_objective_evaluations,
                budget
            );
        }
    }
}

#[test]
fn evaluations_criterion_consumes_exactly_the_budget() {
    for upstream in [false, true] {
        let mut calls = 0usize;
        let r = {
            let mut ga = GA::new(|x: &[f64]| {
                calls += 1;
                sphere(x)
            });
            for _ in 0..4 {
                ga.add(-5.0, 5.0, None).unwrap();
            }
            ga.options.population_size = 8;
            ga.options.exit_criterion = ExitCriterion::Evaluations;
            ga.options.max_evaluations = Some(500);
            ga.options.upstream_budget_semantics = upstream;
            ga.options.timeout = None;
            ga.execute().unwrap()
        };
        assert_eq!(calls, 500, "upstream={upstream}");
        assert_eq!(r.termination_reason, Termination::EvaluationBudget);
        assert_eq!(r.number_of_evaluations, 500);
        assert_eq!(r.objective_evaluations, 500);
        let per_gen = &r.number_of_evaluations_per_generation;
        assert_eq!(per_gen.len(), r.min_cost_per_generation.len());
        assert_eq!(per_gen.last(), Some(&500));
        assert!(per_gen.windows(2).all(|w| w[0] <= w[1]));
    }
}

#[test]
fn upstream_budget_semantics_rejects_budget_below_population_before_any_call() {
    let mut calls = 0usize;
    let mut ga = GA::new(|_: &[f64]| {
        calls += 1;
        0.0
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.population_size = 64;
    ga.options.max_evaluations = Some(10);
    ga.options.upstream_budget_semantics = true;
    let err = ga.execute().unwrap_err();
    assert!(matches!(err, GAError::Configuration(_)));
    drop(ga);
    assert_eq!(calls, 0);
}

// ---------------------------------------------------------------------------
// Determinism per seed
// ---------------------------------------------------------------------------

#[test]
fn same_seed_is_bit_identical_across_runs() {
    let a = run_sphere(20261128);
    let b = run_sphere(20261128);
    assert_same_run(&a, &b);
}

#[test]
fn different_seeds_produce_a_different_flow() {
    let a = run_sphere(1);
    let b = run_sphere(2);
    let pa = a.initial_population.as_ref().expect("captured");
    let pb = b.initial_population.as_ref().expect("captured");
    assert_eq!(pa.len(), pb.len());
    assert!(
        pa.iter().zip(pb).any(|(x, y)| bits(x) != bits(y)),
        "different seeds must change the sampled initial population"
    );
}

// ---------------------------------------------------------------------------
// Non-finite values, callback errors, panics
// ---------------------------------------------------------------------------

#[test]
fn nonfinite_scalar_objectives_are_charged_and_rejected() {
    let mut calls = 0usize;
    let r = {
        let mut ga = GA::new(|_: &[f64]| {
            calls += 1;
            match calls % 3 {
                0 => f64::NAN,
                1 => f64::INFINITY,
                _ => f64::NEG_INFINITY,
            }
        });
        ga.add(-1.0, 1.0, None).unwrap();
        ga.options.reliability_mode = true;
        ga.options.max_evaluations = Some(50);
        ga.options.acceptable_cost = Some(0.0);
        ga.options.timeout = None;
        ga.execute().unwrap()
    };
    assert_eq!(calls, 50, "every invalid value still consumes the budget");
    assert_eq!(r.objective_evaluations, 50);
    assert_eq!(r.invalid_objective_evaluations, 50);
    assert_eq!(r.valid_objective_evaluations, 0);
    assert_eq!(r.solution_status, SolutionStatus::NoValidEvaluation);
    assert!(!r.success);
    assert_eq!(r.best_objective, None);
    assert!(r.result_values.is_empty());
}

#[test]
fn mixed_finite_and_nonfinite_objective_respects_the_budget() {
    let mut calls = 0usize;
    let r = {
        let mut ga = GA::new(|x: &[f64]| {
            calls += 1;
            if x[0] >= 0.0 {
                x[0]
            } else if calls % 2 == 0 {
                f64::NAN
            } else {
                f64::INFINITY
            }
        });
        ga.add(-2.0, 2.0, None).unwrap();
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(200);
        ga.options.timeout = None;
        ga.execute().unwrap()
    };
    assert!(calls <= 200);
    assert_eq!(r.objective_evaluations, calls);
    assert_eq!(
        r.valid_objective_evaluations + r.invalid_objective_evaluations,
        calls
    );
    assert!(r.invalid_objective_evaluations > 0);
    if r.success {
        assert!(r.best_objective.unwrap().is_finite());
    }
}

#[test]
fn callback_errors_are_charged_to_the_budget() {
    let mut calls = 0usize;
    let r = {
        let mut ga = GA::try_new(|_| {
            calls += 1;
            Err("deliberate solve failure".to_owned())
        });
        ga.add(-1.0, 1.0, None).unwrap();
        ga.options.reliability_mode = true;
        ga.options.max_evaluations = Some(30);
        ga.options.acceptable_cost = Some(0.0);
        ga.options.timeout = None;
        ga.execute().unwrap()
    };
    assert_eq!(calls, 30);
    assert_eq!(r.invalid_objective_evaluations, 30);
    assert_eq!(r.solution_status, SolutionStatus::NoValidEvaluation);
}

#[test]
fn negative_or_nonfinite_violation_is_rejected_as_invalid() {
    for violation in [-1e-9, f64::NAN, f64::INFINITY] {
        let mut calls = 0usize;
        let r = {
            let mut ga = GA::constrained(|_| {
                calls += 1;
                (1.0, violation)
            });
            ga.add(-1.0, 1.0, None).unwrap();
            ga.options.reliability_mode = true;
            ga.options.max_evaluations = Some(20);
            ga.options.acceptable_cost = Some(0.0);
            ga.options.timeout = None;
            ga.execute().unwrap()
        };
        assert_eq!(calls, 20, "violation={violation}");
        assert_eq!(r.invalid_objective_evaluations, 20);
        assert_eq!(r.solution_status, SolutionStatus::NoValidEvaluation);
    }
}

#[test]
fn panicking_objective_propagates_without_exceeding_the_budget() {
    let mut calls = 0usize;
    let mut ga = GA::new(|_: &[f64]| {
        calls += 1;
        if calls == 3 {
            panic!("injected objective panic");
        }
        0.0
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.max_evaluations = Some(1_000);
    ga.options.timeout = None;
    // Plain GA does not catch objective panics (only run_portfolio converts
    // them into typed errors); the run aborts, so the budget cannot be exceeded.
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ga.execute()));
    assert!(outcome.is_err(), "the objective panic must propagate");
    drop(ga);
    assert_eq!(calls, 3);
    assert!(calls <= 1_000);
}

// ---------------------------------------------------------------------------
// Domain guarantees
// ---------------------------------------------------------------------------

const CONTINUOUS_BOUNDS: &[(f64, f64)] = &[
    (-5.0, 5.0),
    (0.0, 1.0),
    (-1.0, 0.0),
    (2.0, 2.0), // fixed variable
    (-1e6, 1e6),
    (1e-9, 2e-9),          // tiny range
    (-1e300, 1e300),       // huge symmetric range
    (0.0, f64::MAX),       // width overflows f64
    (-f64::MAX, f64::MAX), // width overflows f64
    (5e-324, 1e-323),      // subnormal range
    (1e300, 1.7e308),      // both bounds large and positive
];

const DISCRETE_GRIDS: &[(f64, f64, f64)] = &[
    (0.0, 1.0, 0.1),
    (-1.0, 1.0, 0.25),
    (1.0, 3.0, 1.0),
    (0.0, 10.0, 3.0),
    (-2.0, 2.0, 0.5),
];

#[test]
fn property_budget_and_domain_invariants_over_random_configs() {
    let mut rng = SplitMix64(0xC0FFEE);
    for case in 0..60 {
        let dims = 1 + rng.below(3) as usize;
        let mut specs: Vec<(f64, f64, Option<f64>)> = Vec::with_capacity(dims);
        let mut variables: Vec<Variable> = Vec::with_capacity(dims);
        for _ in 0..dims {
            let spec = if rng.below(3) == 0 {
                let &(min, max, step) =
                    &DISCRETE_GRIDS[rng.below(DISCRETE_GRIDS.len() as u64) as usize];
                (min, max, Some(step))
            } else {
                let &(min, max) =
                    &CONTINUOUS_BOUNDS[rng.below(CONTINUOUS_BOUNDS.len() as u64) as usize];
                (min, max, None)
            };
            variables.push(Variable::new(spec.0, spec.1, spec.2).unwrap());
            specs.push(spec);
        }
        let budget = 1 + rng.below(150) as usize;
        let seed = rng.next_u64();
        let cache = rng.below(4) == 0;
        let probes = rng.below(2) == 0;
        let mut seen: Vec<Vec<f64>> = Vec::new();
        let (calls, r) = run_and_record(seed, budget, &specs, cache, probes, &mut seen);
        check_result_invariants(&r, calls, budget, dims, seed);
        assert_eq!(seen.len(), calls);
        for point in &seen {
            assert_eq!(point.len(), dims);
            check_point_in_domain(point, &variables, probes, &format!("case {case}"));
        }
        if r.success {
            // The reported best comes from search evaluations, never from a probe.
            for (x, var) in r.result_values.iter().zip(&variables) {
                assert!(var.contains(*x));
            }
        }
    }
}

#[test]
fn fixed_variable_is_never_varied() {
    let mut seen: Vec<f64> = Vec::new();
    let r = {
        let mut ga = GA::new(|x: &[f64]| {
            seen.push(x[0]);
            x[0] * x[0] + x[1] * x[1]
        });
        ga.add(2.5, 2.5, None).unwrap();
        ga.add(-1.0, 1.0, None).unwrap();
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(100);
        ga.options.timeout = None;
        ga.execute().unwrap()
    };
    assert!(!seen.is_empty());
    assert!(seen.iter().all(|&x| x == 2.5));
    assert!(r.success);
    assert_eq!(r.result_values[0], 2.5);
}

#[test]
fn discrete_grid_calls_stay_on_the_declared_grid() {
    // Grid whose endpoints are on the mesh: even the legacy corner probes are
    // grid points, so every call must satisfy `Variable::contains`.
    let var = Variable::new(0.0, 1.0, Some(0.1)).unwrap();
    let mut seen: Vec<f64> = Vec::new();
    let r = {
        let mut ga = GA::new(|x: &[f64]| {
            seen.push(x[0]);
            x[0]
        });
        ga.add(0.0, 1.0, Some(0.1)).unwrap();
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(120);
        ga.options.timeout = None;
        ga.execute().unwrap()
    };
    assert!(!seen.is_empty());
    assert!(seen.iter().all(|&x| var.contains(x)), "seen: {seen:?}");
    assert!(r.success);
    assert!(var.contains(r.result_values[0]));

    // Grid whose max is off the mesh (0, 3, 6, 9): with probes disabled every
    // call must be a grid point; with probes enabled only the corner vectors may
    // be off-grid, and they must stay inside [min, max].
    let var = Variable::new(0.0, 10.0, Some(3.0)).unwrap();
    for probes in [false, true] {
        let mut seen: Vec<Vec<f64>> = Vec::new();
        let specs = [(0.0, 10.0, Some(3.0))];
        let (calls, r) = run_and_record(11, 120, &specs, false, probes, &mut seen);
        assert_eq!(seen.len(), calls);
        assert!(!seen.is_empty());
        for point in &seen {
            check_point_in_domain(point, &[var], probes, "discrete (0,10,3)");
        }
        if !probes {
            assert!(seen.iter().all(|p| var.contains(p[0])), "seen: {seen:?}");
        } else {
            let off_grid: Vec<&Vec<f64>> = seen.iter().filter(|p| !var.contains(p[0])).collect();
            assert!(off_grid.len() <= 2, "seen: {seen:?}");
            assert!(off_grid.iter().all(|p| p[0] == 0.0 || p[0] == 10.0));
        }
        assert!(r.success);
        assert!(var.contains(r.result_values[0]));
    }
}

#[test]
fn extreme_bounds_keep_calls_finite_and_inside_the_domain() {
    for &(min, max) in CONTINUOUS_BOUNDS {
        let mut seen: Vec<Vec<f64>> = Vec::new();
        let (calls, r) = run_and_record(
            7,
            60,
            &[(min, max, None), (min, max, None)],
            false,
            true,
            &mut seen,
        );
        assert!(calls <= 60);
        let variables = [
            Variable::new(min, max, None).unwrap(),
            Variable::new(min, max, None).unwrap(),
        ];
        for point in &seen {
            check_point_in_domain(point, &variables, true, &format!("bounds [{min}, {max}]"));
        }
        check_result_invariants(&r, calls, 60, 2, 7);
    }
}

// ---------------------------------------------------------------------------
// Exit criteria
// ---------------------------------------------------------------------------

#[test]
fn generations_zero_evaluates_only_the_initial_population() {
    let mut calls = 0usize;
    let r = {
        let mut ga = GA::new(|x: &[f64]| {
            calls += 1;
            x[0] * x[0]
        });
        ga.add(-2.0, 2.0, None).unwrap();
        ga.options.population_size = 8;
        ga.options.number_of_generations = Some(0);
        ga.options.timeout = None;
        ga.execute().unwrap()
    };
    // Two legacy boundary probes plus the initial population, then stop.
    assert_eq!(calls, 2 + 8);
    assert_eq!(r.number_of_iterations, 0);
    assert_eq!(r.termination_reason, Termination::GenerationLimit);
    assert_eq!(r.number_of_evaluations_per_generation[0], 2 + 8);
}

#[test]
fn generations_limit_bounds_iterations_within_budget() {
    let mut calls = 0usize;
    let r = {
        let mut ga = GA::new(|x: &[f64]| {
            calls += 1;
            sphere(x)
        });
        for _ in 0..2 {
            ga.add(-5.0, 5.0, None).unwrap();
        }
        ga.options.population_size = 8;
        ga.options.exit_criterion = ExitCriterion::Generations;
        ga.options.number_of_generations = Some(5);
        ga.options.max_evaluations = Some(10_000);
        ga.options.timeout = None;
        ga.execute().unwrap()
    };
    assert_eq!(r.termination_reason, Termination::GenerationLimit);
    assert_eq!(r.number_of_iterations, 5);
    assert!(calls <= 10_000);
    assert_eq!(r.objective_evaluations, calls);
}

#[test]
fn requested_cost_and_ranking_cost_stop_at_the_target() {
    let mut calls = 0usize;
    let r = {
        let mut ga = GA::new(|x: &[f64]| {
            calls += 1;
            x[0] * x[0]
        });
        ga.add(-2.0, 2.0, None).unwrap();
        ga.options.population_size = 8;
        ga.options.exit_criterion = ExitCriterion::RequestedCost;
        ga.options.requested_cost = 1e9;
        ga.options.max_evaluations = Some(1_000);
        ga.options.timeout = None;
        ga.execute().unwrap()
    };
    assert_eq!(r.termination_reason, Termination::RequestedCost);
    assert!(calls <= 1_000);
    assert!(r.best_objective.unwrap() <= 1e9);

    let r2 = {
        let mut ga = GA::new(sphere);
        ga.add(-2.0, 2.0, None).unwrap();
        ga.options.population_size = 8;
        ga.options.exit_criterion = ExitCriterion::RequestedRankingCost;
        ga.options.requested_cost = 1e9;
        ga.options.max_evaluations = Some(1_000);
        ga.options.timeout = None;
        ga.execute().unwrap()
    };
    assert_eq!(r2.termination_reason, Termination::RequestedRankingCost);
    assert!(r2.objective_evaluations <= 1_000);
}

#[test]
fn nonfinite_requested_cost_is_a_configuration_error_before_any_call() {
    let mut calls = 0usize;
    let mut ga = GA::new(|_: &[f64]| {
        calls += 1;
        0.0
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.exit_criterion = ExitCriterion::RequestedCost;
    ga.options.requested_cost = f64::NAN;
    let err = ga.execute().unwrap_err();
    assert!(matches!(err, GAError::Configuration(_)));
    drop(ga);
    assert_eq!(calls, 0);
}

#[test]
fn exit_callback_stops_between_generations_within_budget() {
    let calls = std::cell::Cell::new(0usize);
    let r = {
        let mut ga = GA::new(|x: &[f64]| {
            calls.set(calls.get() + 1);
            x[0] * x[0]
        });
        ga.add(-2.0, 2.0, None).unwrap();
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(1_000);
        ga.options.timeout = None;
        let c = &calls;
        ga.set_exit_callback(move || c.get() >= 20);
        ga.execute().unwrap()
    };
    assert_eq!(r.termination_reason, Termination::ExternalStop);
    assert!(calls.get() >= 20);
    assert!(calls.get() <= 1_000);
    assert_eq!(r.objective_evaluations, calls.get());
}

#[test]
fn zero_timeout_stops_before_any_evaluation() {
    let mut calls = 0usize;
    let r = {
        let mut ga = GA::new(|_: &[f64]| {
            calls += 1;
            0.0
        });
        ga.add(-1.0, 1.0, None).unwrap();
        ga.options.timeout = Some(Duration::ZERO);
        ga.execute().unwrap()
    };
    assert_eq!(calls, 0);
    assert_eq!(r.objective_evaluations, 0);
    assert_eq!(r.termination_reason, Termination::Timeout);
    assert!(r.warnings.contains(&RunWarning::Timeout));
    assert!(!r.success);
}

#[test]
fn constrained_objective_keeps_budget_and_consistent_status() {
    let mut calls = 0usize;
    let r = {
        let mut ga = GA::constrained(|x: &[f64]| {
            calls += 1;
            ((x[0] - 1.0).powi(2), (x[0] - 0.5).max(0.0))
        });
        ga.add(-2.0, 3.0, None).unwrap();
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(200);
        ga.options.timeout = None;
        ga.execute().unwrap()
    };
    assert!(calls <= 200);
    assert_eq!(r.objective_evaluations, calls);
    if r.success {
        let v = r.best_violation.unwrap();
        assert!(v >= 0.0);
        assert!(r.best_objective.unwrap().is_finite());
        if r.feasible {
            assert_eq!(v, 0.0);
            assert_eq!(r.solution_status, SolutionStatus::Feasible);
        }
    }
}

// ---------------------------------------------------------------------------
// Portfolio (`run_portfolio`) under the same guarantees
// ---------------------------------------------------------------------------

fn pf_vars(dims: usize, min: f64, max: f64) -> Vec<Variable> {
    (0..dims)
        .map(|_| Variable::new(min, max, None).unwrap())
        .collect()
}

fn pf_params(seed: u64, budget: usize) -> PortfolioParams {
    PortfolioParams {
        seed,
        max_evaluations: budget,
        chunk: 16,
        warm: 4,
        share_min: 0.3,
        ga_options: Options {
            timeout: None,
            population_size: 8,
            ..Options::default()
        },
        ..PortfolioParams::default()
    }
}

#[test]
fn portfolio_budget_domain_and_trace_invariants_over_random_configs() {
    let mut rng = SplitMix64(0xBADA55);
    let bounds = [(-5.0, 5.0), (0.0, 1.0), (-100.0, 100.0), (-1e300, 1e300)];
    for case in 0..6 {
        let dims = 1 + rng.below(3) as usize;
        let (lo, hi) = bounds[rng.below(bounds.len() as u64) as usize];
        let budget = 60 + rng.below(200) as usize;
        let params = PortfolioParams {
            seed: rng.next_u64(),
            max_evaluations: budget,
            chunk: 8 + rng.below(24) as usize,
            warm: rng.below(9) as usize,
            share_min: [0.0, 0.2, 0.4][rng.below(3) as usize],
            ga_options: Options {
                timeout: None,
                population_size: 8,
                ..Options::default()
            },
            ..PortfolioParams::default()
        };
        let vars = pf_vars(dims, lo, hi);
        let mut calls = 0usize;
        let mut seen: Vec<Vec<f64>> = Vec::new();
        let r = {
            let mut objective = |x: &[f64]| {
                calls += 1;
                seen.push(x.to_vec());
                scaled(x)
            };
            run_portfolio(&mut objective, &vars, &params).unwrap()
        };
        assert_eq!(calls, r.evaluations, "case {case}");
        assert!(calls <= budget, "case {case}: {calls} > {budget}");
        assert_eq!(r.ga_calls + r.cma_calls, r.evaluations);
        assert_eq!(seen.len(), calls);
        for point in &seen {
            assert_eq!(point.len(), dims);
            for &x in point {
                assert!(x.is_finite(), "case {case}: non-finite {x}");
                assert!(x >= lo && x <= hi, "case {case}: {x} outside [{lo}, {hi}]");
            }
        }
        assert!(r.best.is_finite());
        let bp = r.best_point.as_ref().expect("finite best has a point");
        assert_eq!(bp.len(), dims);
        assert!(bp.iter().all(|&x| x >= lo && x <= hi));
        assert!(!r.best_trace.is_empty());
        assert_eq!(r.best_trace.last().map(|&(_, f)| f), Some(r.best));
    }
}

#[test]
fn portfolio_is_bit_deterministic_per_seed() {
    let run = |seed: u64| {
        let vars = pf_vars(2, -5.0, 5.0);
        let mut objective = |x: &[f64]| sphere(x);
        run_portfolio(&mut objective, &vars, &pf_params(seed, 240)).unwrap()
    };
    let a = run(99);
    let b = run(99);
    assert_eq!(a.evaluations, b.evaluations);
    assert_eq!(a.ga_calls, b.ga_calls);
    assert_eq!(a.cma_calls, b.cma_calls);
    assert_eq!(a.ga_restarts, b.ga_restarts);
    assert_eq!(a.cma_restarts, b.cma_restarts);
    assert_eq!(a.best.to_bits(), b.best.to_bits());
    assert_eq!(
        a.best_point.as_ref().map(|p| bits(p)),
        b.best_point.as_ref().map(|p| bits(p))
    );
    assert_eq!(a.best_trace.len(), b.best_trace.len());
    assert!(a
        .best_trace
        .iter()
        .zip(&b.best_trace)
        .all(|(x, y)| x.0 == y.0 && x.1.to_bits() == y.1.to_bits()));

    let c = run(100);
    let same = a.best.to_bits() == c.best.to_bits()
        && a.ga_calls == c.ga_calls
        && a.best_trace.len() == c.best_trace.len()
        && a.best_trace
            .iter()
            .zip(&c.best_trace)
            .all(|(x, y)| x.0 == y.0 && x.1.to_bits() == y.1.to_bits());
    assert!(!same, "different seeds must change the portfolio run flow");
}

#[test]
fn portfolio_converts_objective_panic_into_typed_error_within_budget() {
    let mut calls = 0usize;
    let result = {
        let mut objective = |_: &[f64]| {
            calls += 1;
            if calls == 5 {
                panic!("injected portfolio objective panic");
            }
            0.0
        };
        run_portfolio(&mut objective, &pf_vars(2, -5.0, 5.0), &pf_params(3, 500))
    };
    match result {
        Err(PortfolioError::Panic(_)) | Err(PortfolioError::ArmPanic(_)) => {}
        other => panic!("expected a typed panic error, got {other:?}"),
    }
    assert!(
        calls <= 500,
        "calls {calls} exceed the budget after a panic"
    );
}

#[test]
fn portfolio_rejects_invalid_configuration_before_any_call() {
    let mut calls = 0usize;
    let mut objective = |_: &[f64]| {
        calls += 1;
        0.0
    };
    // Discrete variable: only continuous bounded variables are accepted.
    let discrete = vec![Variable::new(0.0, 1.0, Some(0.5)).unwrap()];
    let r = run_portfolio(&mut objective, &discrete, &pf_params(1, 100));
    assert!(matches!(r, Err(PortfolioError::Configuration(_))));
    // Zero budget.
    let vars = pf_vars(2, -1.0, 1.0);
    let zero = PortfolioParams {
        max_evaluations: 0,
        ..pf_params(1, 100)
    };
    let r = run_portfolio(&mut objective, &vars, &zero);
    assert!(matches!(r, Err(PortfolioError::Configuration(_))));
    // Empty variable set.
    let r = run_portfolio(&mut objective, &[], &pf_params(1, 100));
    assert!(matches!(r, Err(PortfolioError::Configuration(_))));
    // Fixed variable (min == max) and overflowing width are not continuous domains.
    let fixed = vec![Variable::new(1.0, 1.0, None).unwrap()];
    let r = run_portfolio(&mut objective, &fixed, &pf_params(1, 100));
    assert!(matches!(r, Err(PortfolioError::Configuration(_))));
    let overflowing = vec![Variable::new(-f64::MAX, f64::MAX, None).unwrap()];
    let r = run_portfolio(&mut objective, &overflowing, &pf_params(1, 100));
    assert!(matches!(r, Err(PortfolioError::Configuration(_))));
    assert_eq!(
        calls, 0,
        "configuration must be rejected before any objective call"
    );
}

/// Every public type implements `Debug` (enforced by the
/// `missing_debug_implementations` lint); the closure-holding types print
/// their configuration without the closures.
#[test]
fn public_types_implement_debug() {
    let mut ga = gadapt::GA::new(|xs: &[f64]| xs[0] * xs[0]);
    ga.add(-1.0, 1.0, None).unwrap();
    let text = format!("{ga:?}");
    assert!(
        text.starts_with("GA {") && text.contains("objective: \"callback\""),
        "{text}"
    );
    let rng = gadapt::Rng::new(5);
    let mut a = rng.clone();
    let mut b = rng;
    assert_eq!(
        a.next_u64(),
        b.next_u64(),
        "a cloned Rng continues the same stream"
    );
    assert!(format!("{a:?}").starts_with("Rng {"));
    let cma = gadapt::CmaState::new(vec![0.5, 0.5], 0.3, 4, None);
    assert!(format!("{:?}", cma.clone()).starts_with("CmaState {"));
    let bandit = gadapt::VerifiedCallRateBandit::new(2, 0.1).unwrap();
    assert!(format!("{bandit:?}").starts_with("VerifiedCallRateBandit {"));
}
