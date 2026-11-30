//! Regression tests for the verified findings of the independent code reviews
//! of the public API (see the review reports kept outside this repository): the
//! `ExitCriterion::Evaluations` + `cache_evaluations` termination, the portfolio
//! validation/non-finite findings, and the remaining items are covered by unit
//! tests next to the code (`src/model.rs`, `src/diversity.rs`, `src/mutation.rs`).

use gadapt::{
    ExitCriterion, FinalReevaluation, FinalReevaluationSamples, PortfolioError, PortfolioParams,
    RunWarning, Termination, Variable, GA,
};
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

/// `final_reevaluation` + `cache_evaluations` on a fully cached grid: every
/// re-evaluation sample is a cache hit, the phase charges nothing and reports
/// `RunWarning::FinalReevaluationAllCacheHits` (on a noisy objective it would
/// have measured no new information).
#[test]
fn final_reevaluation_with_fully_cached_pool_warns_and_charges_nothing() {
    let mut ga = GA::new(|xs: &[f64]| xs[0]);
    ga.add(0.0, 1.0, Some(1.0)).unwrap(); // grid {0.0, 1.0}: everything gets cached
    ga.options.population_size = 4;
    ga.options.max_evaluations = Some(100);
    ga.options.cache_evaluations = true;
    ga.options.number_of_generations = Some(3);
    ga.options.timeout = None;
    ga.options.final_reevaluation = Some(FinalReevaluation {
        reserve_fraction: 0.2, // reserve 20 of 100
        top_k: 2,
        samples: FinalReevaluationSamples::Fixed(2),
    });
    let result = ga.execute().unwrap();
    let report = result.final_reevaluation.expect("re-evaluation report");
    assert!(report.candidates > 0);
    assert_eq!(
        report.evaluations, 0,
        "all re-evaluation samples are cache hits"
    );
    assert!(result
        .warnings
        .contains(&RunWarning::FinalReevaluationAllCacheHits));
    assert!(result.objective_evaluations <= 100);
}

/// Control case: without the cache the re-evaluation phase really charges the
/// objective and no warning is reported.
#[test]
fn final_reevaluation_without_cache_charges_the_reserve_and_does_not_warn() {
    let mut ga = GA::new(|xs: &[f64]| xs[0]);
    ga.add(0.0, 1.0, Some(1.0)).unwrap();
    ga.options.population_size = 4;
    ga.options.max_evaluations = Some(100);
    ga.options.cache_evaluations = false;
    ga.options.number_of_generations = Some(3);
    ga.options.timeout = None;
    ga.options.final_reevaluation = Some(FinalReevaluation {
        reserve_fraction: 0.2,
        top_k: 2,
        samples: FinalReevaluationSamples::Fixed(2),
    });
    let result = ga.execute().unwrap();
    let report = result.final_reevaluation.expect("re-evaluation report");
    assert_eq!(
        report.evaluations,
        report.candidates * 2,
        "every re-evaluation sample is a real objective call"
    );
    assert!(report.evaluations > 0);
    assert!(!result
        .warnings
        .contains(&RunWarning::FinalReevaluationAllCacheHits));
    assert!(result.objective_evaluations <= 100);
}

/// `ExitCriterion::Evaluations` + cache off + `keep_elitism_percentage = 100` (and
/// zero immigration) produces generations that attempt no evaluation at all, so the
/// budget can never be spent. The 20-generation no-progress streak must terminate the
/// run with `Termination::NoProgress` (the Python reference exits
/// `no_new_evaluations` in the same situation) instead of spinning until the timeout,
/// the exit callback, or a generation limit.
#[test]
fn evaluations_criterion_full_elitism_without_cache_terminates() {
    let generations = Cell::new(0usize);
    let mut ga = GA::new(|xs: &[f64]| xs[0] * xs[0]);
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.keep_elitism_percentage = 100.0;
    ga.options.immigration_number = 0;
    ga.options.max_evaluations = Some(50);
    ga.options.cache_evaluations = false;
    ga.options.exit_criterion = ExitCriterion::Evaluations;
    ga.options.timeout = None;
    ga.options.number_of_generations = None;
    // Safety net only: before the fix this callback is the only thing that stops
    // the run (ExternalStop at the cap).
    ga.set_exit_callback(|| {
        let n = generations.get() + 1;
        generations.set(n);
        n >= 25_000
    });
    let result = ga.execute().unwrap();
    assert_eq!(result.termination_reason, Termination::NoProgress);
    // Only the two boundary probes and the initial cohort were charged.
    assert_eq!(result.objective_evaluations, 6);
    assert!(
        generations.get() < 25_000,
        "the exit callback must not be what stopped the run"
    );
}

/// The `final_reevaluation` pool is the **final population** (the survivors after the
/// last completed generation), not the elite cohort that entered the last generation.
/// On a deterministic objective the returned point must therefore not be worse than
/// the best point the run itself evaluated (the incumbent always survives into the
/// final population, so it is re-evaluated and can win).
#[test]
fn final_reevaluation_pool_is_the_final_population() {
    for seed in [7u64, 31, 42, 48, 72, 99] {
        let best_seen = std::cell::Cell::new(f64::INFINITY);
        let result = {
            let mut ga = GA::new(|xs: &[f64]| {
                let f = xs.iter().map(|x| x * x).sum::<f64>();
                if f < best_seen.get() {
                    best_seen.set(f);
                }
                f
            });
            ga.add(-5.0, 5.0, None).unwrap();
            ga.add(-5.0, 5.0, None).unwrap();
            ga.options.population_size = 8;
            ga.options.exit_criterion = ExitCriterion::Generations;
            ga.options.number_of_generations = Some(6);
            ga.options.timeout = None;
            ga.options.max_evaluations = Some(400);
            ga.options.final_reevaluation = Some(FinalReevaluation {
                reserve_fraction: 0.25, // reserve = 100
                top_k: 4,
                samples: FinalReevaluationSamples::SplitReserve,
            });
            ga.options.seed = seed;
            ga.execute().unwrap()
        };
        let report = result.final_reevaluation.expect("report present");
        let wi = report.winner.expect("deterministic objective has a winner");
        let returned = report.winner_mean.unwrap();
        assert!(
            returned <= best_seen.get() * (1.0 + 1e-12) + 1e-12,
            "seed {seed}: returned winner mean {returned} is worse than the best evaluated \
             point {} (pool must be the final population, not a stale generation)",
            best_seen.get()
        );
        assert_eq!(result.best_objective, Some(report.means[wi]));
    }
}

/// `RunWarning::FinalReevaluationAllCacheHits` means every planned re-evaluation
/// sample was served from the evaluation cache. When the wall-clock deadline refuses
/// all samples instead (no sample attempted, no cache hit, all means `NaN`), the
/// warning must NOT fire — the phase measured nothing, but nothing was cached either.
#[test]
fn final_reevaluation_warning_not_fired_when_deadline_refuses_samples() {
    let mut ga = GA::new(|xs: &[f64]| {
        std::thread::sleep(std::time::Duration::from_millis(5));
        xs[0] * xs[0] + xs[1] * xs[1]
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.population_size = 8;
    ga.options.exit_criterion = ExitCriterion::Evaluations;
    ga.options.max_evaluations = Some(2_000);
    ga.options.cache_evaluations = true;
    ga.options.timeout = Some(std::time::Duration::from_millis(300));
    ga.options.final_reevaluation = Some(FinalReevaluation {
        reserve_fraction: 0.2, // reserve = 400
        top_k: 3,
        samples: FinalReevaluationSamples::Fixed(2),
    });
    ga.options.seed = 11;
    let result = ga.execute().unwrap();
    assert_eq!(result.termination_reason, Termination::Timeout);
    let report = result.final_reevaluation.expect("report present");
    // The deadline expired before the re-evaluation phase: nothing was charged,
    // nothing was a cache hit, no winner.
    assert_eq!(report.evaluations, 0);
    assert!(report.means.iter().all(|m| m.is_nan()));
    assert!(report.winner.is_none());
    assert!(
        !result
            .warnings
            .contains(&RunWarning::FinalReevaluationAllCacheHits),
        "deadline-refused samples are not cache hits: {:?}",
        result.warnings
    );
}

/// `ga_options.constraint_handling = Some(..)` can never apply to the portfolio GA
/// arm, which always runs a scalar `Fitness::Scalar` callback (`GA::new`). The
/// mismatch is only detectable at the first callback (the engine's
/// `fitness_kind_mismatch`), so `validate` now rejects it with
/// `PortfolioError::Configuration` **before the first objective call** — previously
/// the error surfaced inside the worker only after up to a full scheduler chunk of
/// real calls had already been spent, contradicting the documented contract.
#[test]
fn portfolio_rejects_ga_constraint_handling_before_first_call() {
    use gadapt::{ConstraintMethod, Options};
    let ga_options = Options {
        constraint_handling: Some(ConstraintMethod::FeasibilityRules),
        ..Options::default()
    };
    let params = PortfolioParams {
        seed: 3,
        max_evaluations: 300,
        ga_options,
        ..PortfolioParams::default()
    };
    let vars = [
        Variable::new(0.0, 1.0, None).unwrap(),
        Variable::new(0.0, 1.0, None).unwrap(),
    ];
    let mut calls = 0usize;
    let result = gadapt::run_portfolio(
        &mut |x: &[f64]| {
            calls += 1;
            x.iter().map(|v| v * v).sum::<f64>()
        },
        &vars,
        &params,
    );
    match result {
        Err(PortfolioError::Configuration(msg)) => {
            assert!(
                msg.contains("constraint_handling"),
                "unexpected message: {msg}"
            );
        }
        other => panic!("expected Err(PortfolioError::Configuration), got {other:?}"),
    }
    assert_eq!(calls, 0, "rejection must happen before any objective call");
}

/// The GA-arm options template is validated against the budget the arm actually runs
/// on (`max_evaluations - reserve` when `final_reevaluation` is set), so a template that
/// is only invalid at the search budget (`upstream_budget_semantics` requires
/// `max_evaluations >= population_size`) is rejected with
/// `PortfolioError::Configuration` **before the first objective call**.
#[test]
fn portfolio_validates_ga_options_against_the_search_budget() {
    use gadapt::Options;
    let ga_options = Options {
        population_size: 128,
        upstream_budget_semantics: true,
        ..Options::default()
    };
    let params = PortfolioParams {
        seed: 5,
        max_evaluations: 150,
        final_reevaluation: Some(FinalReevaluation {
            reserve_fraction: 0.5, // search budget = 75 < population_size 128
            top_k: 2,
            samples: FinalReevaluationSamples::SplitReserve,
        }),
        ga_options,
        ..PortfolioParams::default()
    };
    let vars = [
        Variable::new(0.0, 1.0, None).unwrap(),
        Variable::new(0.0, 1.0, None).unwrap(),
    ];
    let mut calls = 0usize;
    let result = gadapt::run_portfolio(
        &mut |x: &[f64]| {
            calls += 1;
            x.iter().map(|v| v * v).sum::<f64>()
        },
        &vars,
        &params,
    );
    match result {
        Err(PortfolioError::Configuration(msg)) => {
            assert!(
                msg.contains("ga_options") && msg.contains("population size"),
                "unexpected message: {msg}"
            );
        }
        other => panic!("expected Err(PortfolioError::Configuration), got {other:?}"),
    }
    assert_eq!(calls, 0, "rejection must happen before any objective call");
}

/// The portfolio final re-evaluation ranks the archive of all seen points by the
/// *observed* value with `f64::total_cmp`, under which `-inf` and negative-NaN sort
/// before every finite value. Non-finite observations are failures and must never be
/// selected as re-evaluation candidates: the sign of one non-finite observation must
/// not change the returned winner.
#[test]
fn portfolio_final_reevaluation_never_selects_non_finite_observations() {
    let run = |poison: f64| {
        let mut calls = 0usize;
        let mut objective = |x: &[f64]| {
            calls += 1;
            if calls == 1 {
                return poison;
            }
            x.iter().map(|v| (v - 0.5).powi(2)).sum::<f64>()
        };
        let params = PortfolioParams {
            seed: 23,
            max_evaluations: 1_000,
            final_reevaluation: Some(FinalReevaluation {
                reserve_fraction: 0.2, // reserve = 200
                top_k: 1,
                samples: FinalReevaluationSamples::SplitReserve,
            }),
            ..PortfolioParams::default()
        };
        let vars = [
            Variable::new(0.0, 1.0, None).unwrap(),
            Variable::new(0.0, 1.0, None).unwrap(),
        ];
        gadapt::run_portfolio(&mut objective, &vars, &params).unwrap()
    };
    let r_neg_inf = run(f64::NEG_INFINITY);
    let r_neg_nan = run(-f64::NAN);
    let r_pos_inf = run(f64::INFINITY);
    for r in [&r_neg_inf, &r_neg_nan, &r_pos_inf] {
        let rep = r.final_reevaluation.as_ref().expect("report present");
        assert_eq!(rep.candidates, 1);
        assert_eq!(rep.samples_per_candidate, vec![200]);
        assert!(
            rep.winner_mean.is_some_and(|m| m.is_finite()),
            "winner mean must be finite: {rep:?}"
        );
        assert!(r.best.is_finite());
        assert!(
            r.best < 0.01,
            "the poisoned point must not win the reserve: best={}",
            r.best
        );
    }
    // The sign of the single non-finite observation must not matter.
    assert_eq!(r_neg_inf.best, r_pos_inf.best);
    assert_eq!(r_neg_inf.best_point, r_pos_inf.best_point);
    assert_eq!(r_neg_nan.best, r_pos_inf.best);
    assert_eq!(r_neg_nan.best_point, r_pos_inf.best_point);
}

/// A `-inf` observation must not become the GA/CMA/shared best (it is a failure, the
/// same rule as `Rec::call` and the CMA fitness key), so `from_best` CMA restarts and
/// `seed_ga` GA restarts are not seeded with the poisoned point: the sign of one
/// non-finite observation must not change the run.
#[test]
fn portfolio_arm_best_ignores_non_finite_observations() {
    let run = |poison: f64| {
        let mut calls = 0usize;
        let mut objective = |x: &[f64]| {
            calls += 1;
            if calls == 1 {
                return poison;
            }
            x.iter().map(|v| (v - 0.5).powi(2)).sum::<f64>()
        };
        let params = PortfolioParams {
            seed: 31,
            max_evaluations: 1_500,
            from_best: true,
            seed_ga: true,
            ..PortfolioParams::default()
        };
        let vars = [
            Variable::new(0.0, 1.0, None).unwrap(),
            Variable::new(0.0, 1.0, None).unwrap(),
        ];
        gadapt::run_portfolio(&mut objective, &vars, &params).unwrap()
    };
    let r_neg_inf = run(f64::NEG_INFINITY);
    let r_neg_nan = run(-f64::NAN);
    let r_pos_inf = run(f64::INFINITY);
    assert!(r_neg_inf.best.is_finite());
    assert_eq!(r_neg_inf.best, r_pos_inf.best);
    assert_eq!(r_neg_inf.best_point, r_pos_inf.best_point);
    assert_eq!(r_neg_inf.best_trace, r_pos_inf.best_trace);
    assert_eq!(r_neg_nan.best, r_pos_inf.best);
    assert_eq!(r_neg_nan.best_point, r_pos_inf.best_point);
    assert_eq!(r_neg_nan.best_trace, r_pos_inf.best_trace);
}

/// `ga_options.final_reevaluation` is rejected unconditionally (before the first
/// objective call): set only in `ga_options`, every GA restart would carve its own
/// reserve out of the shared budget and spend it on its small pool, with no
/// `PortfolioResult::final_reevaluation` report; the combined case (portfolio-level
/// field also set) stays rejected as before.
#[test]
fn portfolio_rejects_ga_options_final_reevaluation_without_portfolio_level() {
    use gadapt::Options;
    let re = || FinalReevaluation {
        reserve_fraction: 0.25,
        top_k: 3,
        samples: FinalReevaluationSamples::SplitReserve,
    };
    let mk = |ga_re: bool, pf_re: bool| PortfolioParams {
        seed: 9,
        max_evaluations: 1_000,
        ga_options: Options {
            final_reevaluation: ga_re.then(re),
            ..Options::default()
        },
        final_reevaluation: pf_re.then_some(FinalReevaluation {
            reserve_fraction: 0.2,
            top_k: 2,
            samples: FinalReevaluationSamples::SplitReserve,
        }),
        ..PortfolioParams::default()
    };
    let vars = [Variable::new(0.0, 1.0, None).unwrap()];
    for (ga_re, pf_re) in [(true, false), (true, true)] {
        let mut calls = 0usize;
        let result = gadapt::run_portfolio(
            &mut |x: &[f64]| {
                calls += 1;
                x[0] * x[0]
            },
            &vars,
            &mk(ga_re, pf_re),
        );
        match result {
            Err(PortfolioError::Configuration(msg)) => {
                assert!(
                    msg.contains("final_reevaluation"),
                    "unexpected message: {msg}"
                );
            }
            other => panic!("expected Err(PortfolioError::Configuration), got {other:?}"),
        }
        assert_eq!(calls, 0, "rejection must happen before any objective call");
    }
}
