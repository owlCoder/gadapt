//! Reliability fixes for the public API: the fitness-kind /
//! `constraint_handling` mismatch must be a typed configuration error (not a
//! silently invalid evaluation), and `RunResult` must report the evaluation
//! thread count actually used.
//!
//! The first tests reproduce a configuration trap: after
//! `GA::constrained(...)`, replacing the whole `ga.options` clears
//! `constraint_handling` while the objective still returns
//! `Fitness::Constrained`; previously every evaluation was silently invalid
//! and the GA degenerated into a random search without any error.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use gadapt::{
    ConstraintMethod, EvaluationThreadsFallback, FinalReevaluation, FinalReevaluationSamples,
    Fitness, GAError, MutationOperatorPolicy, Options, GA,
};

// ---------------------------------------------------------------------------
// Zamka 1: neslaganje vrste fitnesa i `constraint_handling`
// ---------------------------------------------------------------------------

#[test]
fn constrained_objective_with_replaced_options_is_a_configuration_error() {
    let calls = Cell::new(0usize);
    let mut ga = GA::constrained(|xs: &[f64]| {
        calls.set(calls.get() + 1);
        ((xs[0] - 1.0).powi(2), (xs[0] - 0.5).max(0.0))
    });
    ga.add(-2.0, 3.0, None).unwrap();
    // The reported trap: replacing the whole options struct clears
    // `constraint_handling` while the objective still returns
    // `Fitness::Constrained`.
    ga.options = Options::default();
    ga.options.max_evaluations = Some(100);
    let err = ga.execute().unwrap_err();
    assert!(
        matches!(err, GAError::Configuration(_)),
        "expected GAError::Configuration, got {err:?}"
    );
    let msg = err.to_string();
    assert!(msg.contains("constraint_handling"), "message: {msg}");
    assert!(msg.contains("Constrained"), "message: {msg}");
    // The offending call is charged to the budget and no further call is made.
    assert_eq!(calls.get(), 1, "exactly the first (charged) call happened");
}

#[test]
fn scalar_objective_with_constraint_handling_is_a_configuration_error() {
    let calls = Cell::new(0usize);
    let mut ga = GA::new(|xs: &[f64]| {
        calls.set(calls.get() + 1);
        xs[0] * xs[0]
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.constraint_handling = Some(ConstraintMethod::Penalty);
    ga.options.max_evaluations = Some(100);
    let err = ga.execute().unwrap_err();
    assert!(
        matches!(err, GAError::Configuration(_)),
        "expected GAError::Configuration, got {err:?}"
    );
    let msg = err.to_string();
    assert!(msg.contains("constraint_handling"), "message: {msg}");
    assert!(msg.contains("Scalar"), "message: {msg}");
    assert_eq!(calls.get(), 1, "exactly the first (charged) call happened");
}

#[test]
fn try_new_constrained_fitness_without_handling_errors_on_first_call() {
    let mut ga = GA::try_new(|_| {
        Ok(Fitness::Constrained {
            objective: 1.0,
            violation: 0.0,
        })
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.probe_cost_function = false;
    ga.options.max_evaluations = Some(50);
    let err = ga.execute().unwrap_err();
    assert!(
        matches!(err, GAError::Configuration(_)),
        "expected GAError::Configuration, got {err:?}"
    );
    assert!(err.to_string().contains("constraint_handling"));
}

#[test]
fn try_new_scalar_fitness_with_handling_errors_on_first_call() {
    let mut ga = GA::try_new(|xs| Ok(Fitness::Scalar(xs[0])));
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.probe_cost_function = false;
    ga.options.constraint_handling = Some(ConstraintMethod::FeasibilityRules);
    ga.options.max_evaluations = Some(50);
    let err = ga.execute().unwrap_err();
    assert!(
        matches!(err, GAError::Configuration(_)),
        "expected GAError::Configuration, got {err:?}"
    );
    assert!(err.to_string().contains("constraint_handling"));
}

#[test]
fn batch_path_reports_the_same_configuration_error() {
    let calls = AtomicUsize::new(0);
    let counter = &calls;
    let mut ga = GA::try_new_shared(move |xs: &[f64]| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(Fitness::Constrained {
            objective: xs[0],
            violation: 0.0,
        })
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options = Options::default(); // clears `constraint_handling`
    ga.options.probe_cost_function = false;
    ga.options.population_size = 8;
    ga.options.max_evaluations = Some(100);
    ga.options.evaluation_threads = Some(4);
    let err = ga.execute().unwrap_err();
    assert!(
        matches!(err, GAError::Configuration(_)),
        "expected GAError::Configuration, got {err:?}"
    );
    assert!(err.to_string().contains("constraint_handling"));
    let n = calls.load(Ordering::SeqCst);
    // Only the first dispatched batch was evaluated; the error stops the run,
    // so no call happens after it, and the budget is respected.
    assert!((1..=8).contains(&n), "calls after the error: {n}");
    assert!(n <= 100);
}

#[test]
fn final_reevaluation_configuration_does_not_mask_the_mismatch() {
    let mut ga = GA::constrained(|xs: &[f64]| (xs[0] * xs[0], 0.0));
    ga.add(-1.0, 1.0, None).unwrap();
    let options = Options {
        probe_cost_function: false,
        max_evaluations: Some(200),
        final_reevaluation: Some(FinalReevaluation {
            reserve_fraction: 0.25,
            top_k: 2,
            samples: FinalReevaluationSamples::Fixed(4),
        }),
        ..Options::default()
    };
    ga.options = options; // `constraint_handling` cleared by the replacement
    let err = ga.execute().unwrap_err();
    assert!(
        matches!(err, GAError::Configuration(_)),
        "expected GAError::Configuration, got {err:?}"
    );
    assert!(err.to_string().contains("constraint_handling"));
}

#[test]
fn mismatch_error_respects_a_tiny_budget() {
    let calls = Cell::new(0usize);
    let mut ga = GA::constrained(|xs: &[f64]| {
        calls.set(calls.get() + 1);
        (xs[0], 0.0)
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options = Options::default();
    ga.options.probe_cost_function = false;
    ga.options.max_evaluations = Some(5);
    let err = ga.execute().unwrap_err();
    assert!(matches!(err, GAError::Configuration(_)));
    assert_eq!(calls.get(), 1);
    assert!(
        calls.get() <= 5,
        "the charged call never exceeds the budget"
    );
}

// ---------------------------------------------------------------------------
// The consistent flows keep working unchanged
// ---------------------------------------------------------------------------

#[test]
fn default_scalar_flow_still_runs() {
    let mut ga = GA::new(|xs: &[f64]| xs[0] * xs[0]);
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.max_evaluations = Some(50);
    let r = ga.execute().unwrap();
    assert!(r.success);
    assert!(r.valid_objective_evaluations > 0);
    assert_eq!(r.invalid_objective_evaluations, 0);
}

#[test]
fn consistent_constrained_flow_still_runs() {
    let mut ga = GA::constrained(|xs: &[f64]| (xs[0] * xs[0], (xs[0] - 0.5).max(0.0)));
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.max_evaluations = Some(50);
    let r = ga.execute().unwrap();
    assert!(r.success);
    assert!(r.valid_objective_evaluations > 0);
}

// ---------------------------------------------------------------------------
// Zamka 2: `RunResult` reports the evaluation threads actually used
// ---------------------------------------------------------------------------

#[test]
fn run_result_reports_parallel_threads_when_the_batch_path_is_used() {
    let mut ga = GA::new_shared(|xs: &[f64]| xs.iter().map(|v| v * v).sum::<f64>());
    ga.add(-5.0, 5.0, None).unwrap();
    ga.options.population_size = 8;
    ga.options.max_evaluations = Some(200);
    ga.options.evaluation_threads = Some(4);
    let r = ga.execute().unwrap();
    assert_eq!(r.evaluation_threads_used, 4);
    assert_eq!(r.evaluation_threads_fallback, None);
}

#[test]
fn run_result_reports_fallback_for_a_plain_callback() {
    let mut ga = GA::new(|xs: &[f64]| xs[0] * xs[0]);
    ga.add(-5.0, 5.0, None).unwrap();
    ga.options.max_evaluations = Some(100);
    ga.options.evaluation_threads = Some(4);
    let r = ga.execute().unwrap();
    assert_eq!(r.evaluation_threads_used, 1);
    assert_eq!(
        r.evaluation_threads_fallback,
        Some(EvaluationThreadsFallback::ObjectiveNotShareable)
    );
}

#[test]
fn run_result_reports_fallback_when_an_operator_policy_is_active() {
    let mut ga = GA::new_shared(|xs: &[f64]| xs[0] * xs[0]);
    ga.add(-5.0, 5.0, None).unwrap();
    ga.options.max_evaluations = Some(100);
    ga.options.mutation_operator_policy = MutationOperatorPolicy::Ucb;
    ga.options.evaluation_threads = Some(4);
    let r = ga.execute().unwrap();
    assert_eq!(r.evaluation_threads_used, 1);
    assert_eq!(
        r.evaluation_threads_fallback,
        Some(EvaluationThreadsFallback::OperatorPolicyActive)
    );
}

#[test]
fn run_result_reports_fallback_when_acceptable_cost_is_set() {
    let mut ga = GA::new_shared(|xs: &[f64]| xs[0] * xs[0]);
    ga.add(-5.0, 5.0, None).unwrap();
    ga.options.max_evaluations = Some(100);
    ga.options.reliability_mode = true;
    ga.options.acceptable_cost = Some(1e9);
    ga.options.evaluation_threads = Some(4);
    let r = ga.execute().unwrap();
    assert_eq!(r.evaluation_threads_used, 1);
    assert_eq!(
        r.evaluation_threads_fallback,
        Some(EvaluationThreadsFallback::AcceptableCostSet)
    );
}

#[test]
fn run_result_reports_one_thread_by_default() {
    for threads in [None, Some(1)] {
        let mut ga = GA::new_shared(|xs: &[f64]| xs[0] * xs[0]);
        ga.add(-5.0, 5.0, None).unwrap();
        ga.options.max_evaluations = Some(50);
        ga.options.evaluation_threads = threads;
        let r = ga.execute().unwrap();
        assert_eq!(r.evaluation_threads_used, 1, "threads={threads:?}");
        assert_eq!(r.evaluation_threads_fallback, None, "threads={threads:?}");
    }
}

/// `RunResult::best_objective` is the best complete valid search evaluation of
/// the whole run (never lost by a later generation); the two boundary probes
/// count only with `reliability_mode` or `acceptable_cost`.
#[test]
fn best_objective_is_the_best_search_evaluation_and_probes_count_only_when_tracked() {
    use std::cell::RefCell;
    for seed in 0..40u64 {
        for (budget, acceptable) in [(5usize, None), (37, None), (200, None), (200, Some(-1.0))] {
            // (best over search points, best over every call including the probes)
            let seen = RefCell::new((f64::INFINITY, f64::INFINITY));
            let result = {
                let mut ga = gadapt::GA::new(|xs: &[f64]| {
                    // Rastrigin-like: the box corners are good, so a probe can beat
                    // every early search point.
                    let f: f64 = xs
                        .iter()
                        .map(|x| 4.0 - x * x + 3.0 * (6.0 * x).cos().abs())
                        .sum();
                    let probe = xs.iter().all(|&x| x == -2.0) || xs.iter().all(|&x| x == 2.0);
                    let mut s = seen.borrow_mut();
                    if !probe && f < s.0 {
                        s.0 = f;
                    }
                    if f < s.1 {
                        s.1 = f;
                    }
                    f
                });
                for _ in 0..2 {
                    ga.add(-2.0, 2.0, None).unwrap();
                }
                ga.options.population_size = 4;
                ga.options.max_evaluations = Some(budget);
                ga.options.acceptable_cost = acceptable;
                ga.options.timeout = None;
                ga.options.seed = seed;
                ga.execute().unwrap()
            };
            let (search, all) = seen.into_inner();
            let expected = if acceptable.is_some() { all } else { search };
            assert_eq!(
                result.best_objective,
                expected.is_finite().then_some(expected),
                "seed {seed}, budget {budget}, acceptable {acceptable:?}"
            );
        }
    }
}
