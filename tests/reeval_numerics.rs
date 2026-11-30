//! Final re-evaluation: numerical edge cases found by an independent review.
//!
//! * a very large `top_k` must not be pre-allocated (it used to abort with a capacity
//!   overflow after the search phase);
//! * the mean of finite samples must stay finite (the plain sum overflowed to `+inf`);
//! * a positive measured violation must not be averaged down to zero.
use gadapt::{
    run_portfolio, FinalReevaluation, FinalReevaluationSamples, PortfolioParams, Variable, GA,
};
use std::panic::{catch_unwind, AssertUnwindSafe};

fn reeval(fraction: f64, top_k: usize, r: usize) -> FinalReevaluation {
    FinalReevaluation {
        reserve_fraction: fraction,
        top_k,
        samples: FinalReevaluationSamples::Fixed(r),
    }
}

fn small_ga(objective: impl Fn(&[f64]) -> f64 + Sync + 'static) -> GA<'static> {
    let mut ga = GA::new_shared(objective);
    ga.add(0.0, 1.0, Some(1.0)).unwrap();
    ga.options.population_size = 4;
    ga.options.number_of_generations = Some(0);
    ga.options.probe_cost_function = false;
    ga.options.cache_evaluations = false;
    ga.options.timeout = None;
    ga
}

#[test]
fn ga_huge_top_k_is_not_preallocated() {
    let mut ga = small_ga(|_| 1.0);
    ga.options.max_evaluations = Some(usize::MAX);
    ga.options.final_reevaluation = Some(reeval(0.5, usize::MAX / 4, 1));
    let outcome = catch_unwind(AssertUnwindSafe(|| ga.execute()));
    // The run needs no more than `population_size` search calls; it may report a
    // typed error or succeed, but it must not panic.
    assert!(outcome.is_ok(), "huge top_k must not panic");
}

#[test]
fn ga_reevaluation_mean_of_finite_samples_is_finite() {
    let mut ga = small_ga(|_| f64::MAX);
    ga.options.max_evaluations = Some(8);
    ga.options.final_reevaluation = Some(reeval(0.25, 1, 2));
    let result = ga.execute().unwrap();
    let report = result.final_reevaluation.expect("report");
    assert_eq!(report.means.len(), 1);
    assert_eq!(report.means[0], f64::MAX);
    assert_eq!(result.best_objective, Some(f64::MAX));
}

#[test]
fn portfolio_huge_top_k_is_not_preallocated() {
    let vars = [Variable::new(0.0, 1.0, None).unwrap()];
    let params = PortfolioParams {
        max_evaluations: 64,
        final_reevaluation: Some(reeval(0.5, usize::MAX / 4, 1)),
        ..PortfolioParams::default()
    };
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let mut f = |x: &[f64]| x[0];
        run_portfolio(&mut f, &vars, &params)
    }));
    assert!(outcome.is_ok(), "huge top_k must not panic");
}

#[test]
fn portfolio_reevaluation_mean_of_finite_samples_is_finite() {
    let vars = [Variable::new(0.0, 1.0, None).unwrap()];
    let params = PortfolioParams {
        max_evaluations: 64,
        final_reevaluation: Some(reeval(0.5, 1, 4)),
        ..PortfolioParams::default()
    };
    let mut f = |_: &[f64]| f64::MAX;
    let result = run_portfolio(&mut f, &vars, &params).unwrap();
    let report = result.final_reevaluation.expect("report");
    assert_eq!(report.means[0], f64::MAX);
    assert_eq!(result.best, f64::MAX);
}
