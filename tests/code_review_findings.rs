//! Regression tests for the verified findings of the two independent code
//! reviews of the public API (see the review reports kept outside this
//! repository): the `ExitCriterion::Evaluations` + `cache_evaluations`
//! termination, and the remaining items are covered by unit tests next to
//! the code (`src/model.rs`, `src/diversity.rs`, `src/mutation.rs`).

use gadapt::{ExitCriterion, GA, Termination};
use std::cell::Cell;

/// `ExitCriterion::Evaluations` + `cache_evaluations = true` +
/// `timeout = None` must terminate once every evaluation request is a cache
/// hit and the budget can no longer be spent: on a fully cached two-point
/// discrete grid the run exits with `Termination::NoProgress` after the
/// existing idle threshold, instead of spinning until the exit callback,
/// the timeout, or a generation limit.
#[test]
fn evaluations_criterion_with_cache_terminates_on_cache_hit_streak() {
    let generations = Cell::new(0usize);
    let mut ga = GA::new(|xs: &[f64]| xs[0]);
    ga.add(0.0, 1.0, Some(1.0)).unwrap(); // grid {0.0, 1.0}
    ga.options.population_size = 4;
    ga.options.max_evaluations = Some(10_000);
    ga.options.cache_evaluations = true;
    ga.options.exit_criterion = ExitCriterion::Evaluations;
    ga.options.timeout = None;
    ga.options.number_of_generations = None;
    // Safety net only: before the fix this callback is the only thing that
    // stops the run (ExternalStop at the cap). The fix must stop the run
    // with NoProgress long before the cap.
    ga.set_exit_callback(|| {
        let n = generations.get() + 1;
        generations.set(n);
        n >= 25_000
    });
    let result = ga.execute().unwrap();
    assert_eq!(result.termination_reason, Termination::NoProgress);
    assert!(
        result.objective_evaluations < 10_000,
        "the budget must not be spent on cache hits: {}",
        result.objective_evaluations
    );
    assert!(result.cached_objective_requests > 0);
    assert!(
        generations.get() < 25_000,
        "the exit callback must not be what stopped the run"
    );
}

/// Control case: with the cache off (the default) every request is charged,
/// so the same configuration still spends exactly the budget and exits with
/// `Termination::EvaluationBudget` — the default flow is unchanged.
#[test]
fn evaluations_criterion_without_cache_still_spends_the_budget() {
    let mut ga = GA::new(|xs: &[f64]| xs[0]);
    ga.add(0.0, 1.0, Some(1.0)).unwrap();
    ga.options.population_size = 4;
    ga.options.max_evaluations = Some(100);
    ga.options.cache_evaluations = false;
    ga.options.exit_criterion = ExitCriterion::Evaluations;
    ga.options.timeout = None;
    ga.options.number_of_generations = None;
    let result = ga.execute().unwrap();
    assert_eq!(result.termination_reason, Termination::EvaluationBudget);
    assert_eq!(result.objective_evaluations, 100);
    assert_eq!(result.cached_objective_requests, 0);
}
