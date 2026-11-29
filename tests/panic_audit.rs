//! Panic audit of the public API.
//!
//! Every probe reaches the crate only through public entry points
//! (`GA`, `Options`, `Variable`, `run_portfolio*`, `ScenarioObjective`,
//! `VerifiedCallRateBandit`, `CmaState`, `cma::jacobi`, `Rng`). Invalid
//! configuration must surface as a typed `Err` (`GAError::...` /
//! `PortfolioError::...`), never as a panic; the only accepted panics are the
//! ones documented under `# Panics` in the rustdoc of the public item, and
//! those are asserted here with `catch_unwind`.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;

use gadapt::cma::{jacobi, reflect};
use gadapt::{
    run_portfolio, run_portfolio_shared, CmaState, ExitCriterion, FinalReevaluation,
    FinalReevaluationSamples, Fitness, GAError, GridPrecision, Mutation, Options, ParentSelection,
    PhysicalObservation, PhysicalStatus, PortfolioError, PortfolioParams, Rng, Sampling,
    ScenarioMode, ScenarioObjective, ScenarioOutcome, Variable, VerifiedCallRateBandit, GA,
};

fn sphere(xs: &[f64]) -> f64 {
    xs.iter().map(|v| v * v).sum()
}

/// Run `f` under `catch_unwind`; returns `Err(payload)` when it panicked.
fn probe<T>(
    f: impl FnOnce() -> T + std::panic::UnwindSafe,
) -> Result<T, Box<dyn std::any::Any + Send>> {
    catch_unwind(f)
}

/// A GA run over `options`/`vars` must never panic: invalid configuration is
/// a typed `Err`, valid configuration an `Ok` run.
fn ga_run(
    options: Options,
    vars: &[(f64, f64, Option<f64>)],
) -> Result<gadapt::RunResult, GAError> {
    let mut ga = GA::new(sphere);
    ga.options = options;
    for &(min, max, step) in vars {
        ga.add(min, max, step)?;
    }
    ga.execute()
}

type CaseList = Vec<(&'static str, Options)>;
type CmaCaseList = Vec<(&'static str, Box<dyn FnOnce() -> CmaState>)>;
type VarCaseList = Vec<(&'static str, Options, Vec<(f64, f64, Option<f64>)>)>;

fn default_opts() -> Options {
    Options {
        max_evaluations: Some(200),
        number_of_generations: Some(5),
        ..Options::default()
    }
}

const ONE_VAR: [(f64, f64, Option<f64>); 1] = [(0.0, 1.0, None)];

// ---------------------------------------------------------------------------
// Variable construction and accessors
// ---------------------------------------------------------------------------

#[test]
fn variable_new_rejects_invalid_bounds_and_steps_without_panicking() {
    for (min, max, step) in [
        (f64::NAN, 1.0, None),
        (0.0, f64::NAN, None),
        (f64::INFINITY, 1.0, None),
        (1.0, 0.0, None),       // lo > hi
        (0.0, 1.0, Some(0.0)),  // step zero
        (0.0, 1.0, Some(-1.0)), // negative step
        (0.0, 1.0, Some(f64::NAN)),
        (0.0, 1.0, Some(f64::INFINITY)),
        (0.0, 1.0, Some(2.0)), // step larger than the range
        (1.0, 1.0, Some(0.5)), // step does not fit a fixed variable
    ] {
        let r = probe(AssertUnwindSafe(|| Variable::new(min, max, step)));
        match r {
            Ok(Err(GAError::Configuration(_))) => {}
            other => panic!("Variable::new({min}, {max}, {step:?}) => {other:?}"),
        }
    }
}

#[test]
fn variable_new_accepts_degenerate_but_valid_inputs() {
    // Equal bounds: a fixed variable.
    let fixed = Variable::new(0.5, 0.5, None).unwrap();
    assert_eq!(fixed.grid_len(), None);
    assert!(fixed.contains(0.5));
    assert!(!fixed.contains(0.6));
    // A step that leaves no grid point beyond min is rejected; one exact
    // step is fine.
    assert!(Variable::new(0.0, 1.0, Some(1.0)).is_ok());
    assert!(Variable::new(0.0, 0.9, Some(1.0)).is_err());
    // Huge ratio: treated as continuous, not an overflow.
    let huge = Variable::new(0.0, 1e10, Some(1.0)).unwrap();
    assert_eq!(huge.grid_len(), None);
    // Extreme finite bounds.
    let wide = Variable::new(-f64::MAX, f64::MAX, None).unwrap();
    assert!(wide.contains(0.0));
    assert!(!wide.contains(f64::NAN));
    // Subnormal step: ratio overflows to inf, treated as continuous.
    let tiny = Variable::new(0.0, 1.0, Some(5e-324)).unwrap();
    assert_eq!(tiny.grid_len(), None);
    // Public accessors never panic, even on a struct literal that skipped
    // `Variable::new` validation.
    let raw = Variable {
        min: 0.0,
        max: 1.0,
        step: Some(0.0),
        precision: GridPrecision::Step,
    };
    assert_eq!(raw.grid_len(), None);
    assert_eq!(raw.grid_point(0), None);
    assert!(raw.contains(0.5));
    let raw_nan = Variable {
        min: 0.0,
        max: 1.0,
        step: Some(f64::NAN),
        precision: GridPrecision::DecimalPlaces(400),
    };
    assert_eq!(raw_nan.grid_len(), None);
    assert_eq!(raw_nan.grid_point(3), None);
    assert!(!raw_nan.contains(0.5));
}

#[test]
fn ga_rejects_unvalidated_struct_literal_variables_as_configuration() {
    // Bypassing `Variable::new` with a raw struct literal must still be caught
    // by run validation, not panic.
    let bad = Variable {
        min: 1.0,
        max: 0.0,
        step: None,
        precision: GridPrecision::Step,
    };
    let mut ga = GA::new(sphere);
    ga.options = default_opts();
    ga.variables.push(bad);
    match probe(AssertUnwindSafe(|| ga.execute())) {
        Ok(Err(GAError::Configuration(_))) => {}
        other => panic!("expected typed configuration error, got {other:?}"),
    }
    // Empty variable list is a configuration error, not a panic.
    let mut ga = GA::new(sphere);
    ga.options = default_opts();
    match probe(AssertUnwindSafe(|| ga.execute())) {
        Ok(Err(GAError::Configuration(_))) => {}
        other => panic!("expected typed configuration error, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Options extremes: every invalid combination is Err(GAError::Configuration)
// ---------------------------------------------------------------------------

#[test]
fn options_extremes_are_configuration_errors_not_panics() {
    let cases: CaseList = vec![
        (
            "population 0",
            Options {
                population_size: 0,
                ..default_opts()
            },
        ),
        (
            "population 3",
            Options {
                population_size: 3,
                ..default_opts()
            },
        ),
        (
            "population MAX",
            Options {
                population_size: usize::MAX,
                ..default_opts()
            },
        ),
        (
            "elitism 0 keeps none",
            Options {
                keep_elitism_percentage: 0.0,
                ..default_opts()
            },
        ),
        (
            "elitism NaN",
            Options {
                keep_elitism_percentage: f64::NAN,
                ..default_opts()
            },
        ),
        (
            "elitism -1",
            Options {
                keep_elitism_percentage: -1.0,
                ..default_opts()
            },
        ),
        (
            "elitism 101",
            Options {
                keep_elitism_percentage: 101.0,
                ..default_opts()
            },
        ),
        (
            "elitism 100 keeps none",
            Options {
                keep_elitism_percentage: 100.0,
                ..default_opts()
            },
        ),
        (
            "parents Some(0)",
            Options {
                number_of_crossover_parents: Some(0),
                ..default_opts()
            },
        ),
        (
            "parents Some(1)",
            Options {
                number_of_crossover_parents: Some(1),
                ..default_opts()
            },
        ),
        (
            "parents Some(MAX)",
            Options {
                number_of_crossover_parents: Some(usize::MAX),
                ..default_opts()
            },
        ),
        (
            "parent tournament 1",
            Options {
                parent_selection: ParentSelection::Tournament(1),
                ..default_opts()
            },
        ),
        (
            "parent tournament MAX",
            Options {
                parent_selection: ParentSelection::Tournament(usize::MAX),
                ..default_opts()
            },
        ),
        (
            "offspring sampling tournament 1",
            Options {
                offspring_mutation_sampling: Sampling::Tournament(1),
                ..default_opts()
            },
        ),
        (
            "gene sampling tournament 1",
            Options {
                gene_mutation_sampling: Sampling::Tournament(1),
                ..default_opts()
            },
        ),
        (
            "gene sampling tournament > dims",
            Options {
                gene_mutation_sampling: Sampling::Tournament(2),
                ..default_opts()
            },
        ),
        (
            "empty operator list",
            Options {
                mutation_operators: Some(vec![]),
                ..default_opts()
            },
        ),
        (
            "Mixed operator",
            Options {
                mutation_operators: Some(vec![Mutation::Mixed]),
                ..default_opts()
            },
        ),
        (
            "empty pop rates",
            Options {
                population_mutation_rates: vec![],
                ..default_opts()
            },
        ),
        (
            "empty gene rates",
            Options {
                gene_mutation_rates: Some(vec![]),
                ..default_opts()
            },
        ),
        (
            "Mixed gene rate",
            Options {
                gene_mutation_rates: Some(vec![gadapt::GeneMutationRate::Mixed]),
                ..default_opts()
            },
        ),
        (
            "credit window 0",
            Options {
                mutation_credit_window: 0,
                ..default_opts()
            },
        ),
        (
            "attempts 0",
            Options {
                max_attempt_no: 0,
                ..default_opts()
            },
        ),
        (
            "attempts MAX",
            Options {
                max_attempt_no: usize::MAX,
                ..default_opts()
            },
        ),
        (
            "budget 0",
            Options {
                max_evaluations: Some(0),
                ..default_opts()
            },
        ),
        (
            "budget MAX",
            Options {
                max_evaluations: Some(usize::MAX),
                ..default_opts()
            },
        ),
        (
            "threads 0",
            Options {
                evaluation_threads: Some(0),
                ..default_opts()
            },
        ),
        (
            "threads MAX",
            Options {
                evaluation_threads: Some(usize::MAX),
                ..default_opts()
            },
        ),
        (
            "acceptable NaN",
            Options {
                acceptable_cost: Some(f64::NAN),
                ..default_opts()
            },
        ),
        (
            "acceptable inf",
            Options {
                acceptable_cost: Some(f64::INFINITY),
                ..default_opts()
            },
        ),
        (
            "requested NaN",
            Options {
                exit_criterion: ExitCriterion::RequestedCost,
                requested_cost: f64::NAN,
                ..default_opts()
            },
        ),
        (
            "penalty 0",
            Options {
                constraint_penalty_weight: 0.0,
                ..default_opts()
            },
        ),
        (
            "penalty NaN",
            Options {
                constraint_penalty_weight: f64::NAN,
                ..default_opts()
            },
        ),
        (
            "penalty 1e101",
            Options {
                constraint_penalty_weight: 1e101,
                ..default_opts()
            },
        ),
        (
            "std dev NaN",
            Options {
                normal_mutation_min_std_dev: f64::NAN,
                ..default_opts()
            },
        ),
        (
            "std dev max > 1",
            Options {
                normal_mutation_max_std_dev: 1.5,
                ..default_opts()
            },
        ),
        (
            "std dev max < min",
            Options {
                normal_mutation_min_std_dev: 0.5,
                normal_mutation_max_std_dev: 0.1,
                ..default_opts()
            },
        ),
        (
            "std dev equal",
            Options {
                normal_mutation_min_std_dev: 0.3,
                normal_mutation_max_std_dev: 0.3,
                ..default_opts()
            },
        ),
        (
            "immigration huge",
            Options {
                immigration_number: usize::MAX,
                ..default_opts()
            },
        ),
        (
            "adaptive pct NaN",
            Options {
                adaptive_immigration_percentage: f64::NAN,
                ..default_opts()
            },
        ),
        (
            "adaptive pct -1",
            Options {
                adaptive_immigration_percentage: -1.0,
                ..default_opts()
            },
        ),
        (
            "adaptive threshold NaN",
            Options {
                adaptive_immigration_diversity_threshold: f64::NAN,
                ..default_opts()
            },
        ),
        (
            "reliability without budget",
            Options {
                reliability_mode: true,
                max_evaluations: None,
                acceptable_cost: Some(0.0),
                ..default_opts()
            },
        ),
        (
            "reliability without acceptable",
            Options {
                reliability_mode: true,
                max_evaluations: Some(100),
                acceptable_cost: None,
                ..default_opts()
            },
        ),
        (
            "refresh patience 0",
            Options {
                reliability_mode: true,
                reliability_refresh_patience: Some(0),
                max_evaluations: Some(100),
                acceptable_cost: Some(1.0),
                ..default_opts()
            },
        ),
        (
            "restart 0",
            Options {
                reliability_mode: true,
                reliability_restart_after_refreshes: Some(0),
                max_evaluations: Some(100),
                acceptable_cost: Some(1.0),
                ..default_opts()
            },
        ),
        (
            "stagnation patience 0",
            Options {
                reliability_mode: true,
                stagnation_restart_patience: Some(0),
                max_evaluations: Some(100),
                acceptable_cost: Some(1.0),
                ..default_opts()
            },
        ),
        (
            "focus generations 0",
            Options {
                mutation_focus_generations: Some(0.0),
                ..default_opts()
            },
        ),
        (
            "focus generations -1",
            Options {
                mutation_focus_generations: Some(-1.0),
                ..default_opts()
            },
        ),
        (
            "focus prob NaN",
            Options {
                mutation_focus_exploration_probability: f64::NAN,
                ..default_opts()
            },
        ),
        (
            "decay 0",
            Options {
                min_std_dev_decay_generations: Some(0.0),
                ..default_opts()
            },
        ),
        (
            "pop fraction NaN",
            Options {
                population_mutation_fraction: f64::NAN,
                ..default_opts()
            },
        ),
        (
            "gene fraction inf",
            Options {
                decision_variable_mutation_fraction: f64::INFINITY,
                ..default_opts()
            },
        ),
        (
            "xover prob NaN",
            Options {
                crossover_probability: f64::NAN,
                ..default_opts()
            },
        ),
        (
            "xover min > max",
            Options {
                crossover_min_probability: 0.9,
                crossover_max_probability: 0.1,
                ..default_opts()
            },
        ),
        (
            "share NaN",
            Options {
                mixed_random_share: Some(f64::NAN),
                ..default_opts()
            },
        ),
        (
            "share 2",
            Options {
                mixed_random_share: Some(2.0),
                ..default_opts()
            },
        ),
        (
            "Evaluations without budget",
            Options {
                exit_criterion: ExitCriterion::Evaluations,
                max_evaluations: None,
                ..default_opts()
            },
        ),
        (
            "epsilon without generations",
            Options {
                constraint_handling: Some(gadapt::ConstraintMethod::Epsilon),
                number_of_generations: None,
                ..default_opts()
            },
        ),
        (
            "upstream budget < pop",
            Options {
                upstream_budget_semantics: true,
                max_evaluations: Some(4),
                population_size: 32,
                ..default_opts()
            },
        ),
        (
            "max_mutated_candidates 0",
            Options {
                max_mutated_candidates: Some(0),
                ..default_opts()
            },
        ),
        (
            "max_mutated_variables 0",
            Options {
                max_mutated_variables: Some(0),
                ..default_opts()
            },
        ),
        (
            "max_mutated_variables MAX",
            Options {
                max_mutated_variables: Some(usize::MAX),
                ..default_opts()
            },
        ),
        (
            "timeout zero",
            Options {
                timeout: Some(Duration::ZERO),
                ..default_opts()
            },
        ),
        (
            "generations 0",
            Options {
                number_of_generations: Some(0),
                ..default_opts()
            },
        ),
        (
            "generations MAX",
            Options {
                number_of_generations: Some(usize::MAX),
                ..default_opts()
            },
        ),
        (
            "reeval fraction 0",
            Options {
                final_reevaluation: Some(FinalReevaluation {
                    reserve_fraction: 0.0,
                    top_k: 2,
                    samples: FinalReevaluationSamples::SplitReserve,
                }),
                ..default_opts()
            },
        ),
        (
            "reeval fraction 1",
            Options {
                final_reevaluation: Some(FinalReevaluation {
                    reserve_fraction: 1.0,
                    top_k: 2,
                    samples: FinalReevaluationSamples::SplitReserve,
                }),
                ..default_opts()
            },
        ),
        (
            "reeval top_k 0",
            Options {
                final_reevaluation: Some(FinalReevaluation {
                    reserve_fraction: 0.5,
                    top_k: 0,
                    samples: FinalReevaluationSamples::SplitReserve,
                }),
                ..default_opts()
            },
        ),
        (
            "reeval Fixed(0)",
            Options {
                final_reevaluation: Some(FinalReevaluation {
                    reserve_fraction: 0.5,
                    top_k: 2,
                    samples: FinalReevaluationSamples::Fixed(0),
                }),
                ..default_opts()
            },
        ),
        (
            "reeval without budget",
            Options {
                max_evaluations: None,
                final_reevaluation: Some(FinalReevaluation {
                    reserve_fraction: 0.5,
                    top_k: 2,
                    samples: FinalReevaluationSamples::SplitReserve,
                }),
                ..default_opts()
            },
        ),
        (
            "reeval budget MAX",
            Options {
                max_evaluations: Some(usize::MAX),
                timeout: Some(Duration::from_millis(200)),
                final_reevaluation: Some(FinalReevaluation {
                    reserve_fraction: 0.999_999,
                    top_k: 2,
                    samples: FinalReevaluationSamples::SplitReserve,
                }),
                ..default_opts()
            },
        ),
    ];
    for (name, options) in cases {
        let outcome = probe(AssertUnwindSafe(|| ga_run(options, &ONE_VAR)));
        match outcome {
            Ok(Ok(_)) | Ok(Err(GAError::Configuration(_))) | Ok(Err(GAError::Evaluation(_))) => {}
            Ok(Err(other)) => panic!("{name}: unexpected error variant {other:?}"),
            Err(_) => panic!("{name}: PANICKED instead of returning a typed error"),
        }
    }
}

#[test]
fn valid_but_extreme_options_run_without_panicking() {
    let cases: CaseList = vec![
        (
            "population 4",
            Options {
                population_size: 4,
                ..default_opts()
            },
        ),
        (
            "population 65536 small budget",
            Options {
                population_size: 65_536,
                max_evaluations: Some(10),
                ..default_opts()
            },
        ),
        (
            "parents Some(MAX)",
            Options {
                number_of_crossover_parents: Some(usize::MAX),
                ..default_opts()
            },
        ),
        (
            "parent tournament 0",
            Options {
                parent_selection: ParentSelection::Tournament(0),
                ..default_opts()
            },
        ),
        (
            "gene tournament 0",
            Options {
                gene_mutation_sampling: Sampling::Tournament(0),
                ..default_opts()
            },
        ),
        (
            "budget MAX",
            Options {
                max_evaluations: Some(usize::MAX),
                ..default_opts()
            },
        ),
        (
            "threads MAX shared-less",
            Options {
                evaluation_threads: Some(usize::MAX),
                ..default_opts()
            },
        ),
        (
            "share Some(0)",
            Options {
                mixed_random_share: Some(0.0),
                ..default_opts()
            },
        ),
        (
            "share Some(1)",
            Options {
                mixed_random_share: Some(1.0),
                ..default_opts()
            },
        ),
        (
            "attempts 1",
            Options {
                max_attempt_no: 1,
                ..default_opts()
            },
        ),
        (
            "immigration max valid",
            Options {
                population_size: 8,
                immigration_number: 3,
                ..default_opts()
            },
        ),
        (
            "timeout zero",
            Options {
                timeout: Some(Duration::ZERO),
                ..default_opts()
            },
        ),
        (
            "generations 0",
            Options {
                number_of_generations: Some(0),
                ..default_opts()
            },
        ),
        (
            "max_mutated_variables 0",
            Options {
                max_mutated_variables: Some(0),
                ..default_opts()
            },
        ),
        (
            "reeval saturating reserve",
            Options {
                max_evaluations: Some(usize::MAX),
                // A near-1 fraction makes `floor(fraction * budget)` saturate the
                // f64->usize cast; the short timeout bounds the re-evaluation loop.
                timeout: Some(Duration::from_millis(200)),
                final_reevaluation: Some(FinalReevaluation {
                    reserve_fraction: 0.999_999,
                    top_k: 2,
                    samples: FinalReevaluationSamples::SplitReserve,
                }),
                number_of_generations: Some(1),
                ..default_opts()
            },
        ),
    ];
    for (name, options) in cases {
        let budget = options.max_evaluations;
        let outcome = probe(AssertUnwindSafe(|| ga_run(options, &ONE_VAR)));
        match outcome {
            Ok(Ok(result)) => {
                assert!(
                    result.objective_evaluations <= budget.unwrap_or(usize::MAX),
                    "{name}: budget exceeded"
                );
            }
            Ok(Err(e)) => panic!("{name}: valid config rejected with {e:?}"),
            Err(_) => panic!("{name}: PANICKED on a valid configuration"),
        }
    }
}

// ---------------------------------------------------------------------------
// Objective return values and panics
// ---------------------------------------------------------------------------

#[test]
fn nonfinite_objective_values_are_charged_invalid_never_panic() {
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, -1e300] {
        let mut ga = GA::new(move |_: &[f64]| value);
        ga.add(0.0, 1.0, None).unwrap();
        ga.options = default_opts();
        let outcome = probe(AssertUnwindSafe(|| ga.execute()));
        match outcome {
            Ok(Ok(r)) => assert!(r.objective_evaluations <= 200),
            Ok(Err(e)) => panic!("objective {value}: unexpected error {e:?}"),
            Err(_) => panic!("objective {value}: PANICKED"),
        }
    }
    // Constrained fitness with invalid violations.
    for violation in [f64::NAN, -1.0, f64::INFINITY, 1e200] {
        let mut ga = GA::constrained(move |xs: &[f64]| (xs[0], violation));
        ga.add(0.0, 1.0, None).unwrap();
        ga.options.max_evaluations = Some(200);
        ga.options.number_of_generations = Some(5);
        let outcome = probe(AssertUnwindSafe(|| ga.execute()));
        match outcome {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => panic!("violation {violation}: unexpected error {e:?}"),
            Err(_) => panic!("violation {violation}: PANICKED"),
        }
    }
}

#[test]
fn objective_panic_propagates_by_default_and_is_typed_with_the_opt_in() {
    // Default (documented): the panic propagates out of execute.
    let mut ga = GA::new(|_: &[f64]| -> f64 { panic!("boom") });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options = default_opts();
    let outcome = probe(AssertUnwindSafe(|| ga.execute()));
    assert!(outcome.is_err(), "default flow must propagate the panic");
    // Opt-in: typed error.
    let mut ga = GA::new(|_: &[f64]| -> f64 { panic!("boom") });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options = default_opts();
    ga.options.catch_objective_panics = true;
    match ga.execute() {
        Err(GAError::ObjectivePanic { evaluations, .. }) => assert!(evaluations <= 200),
        other => panic!("expected ObjectivePanic, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Portfolio extremes
// ---------------------------------------------------------------------------

fn pf_params() -> PortfolioParams {
    PortfolioParams {
        seed: 1,
        max_evaluations: 120,
        chunk: 10,
        warm: 8,
        ..PortfolioParams::default()
    }
}

#[test]
fn portfolio_invalid_params_are_configuration_errors_not_panics() {
    let vars = [Variable::new(0.0, 1.0, None).unwrap()];
    let cases: Vec<(&str, PortfolioParams, Vec<Variable>)> = vec![
        ("empty vars", pf_params(), vec![]),
        (
            "zero budget",
            PortfolioParams {
                max_evaluations: 0,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "chunk 0",
            PortfolioParams {
                chunk: 0,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "threads 0",
            PortfolioParams {
                evaluation_threads: Some(0),
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "warm MAX",
            PortfolioParams {
                warm: usize::MAX,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "chunk MAX",
            PortfolioParams {
                chunk: usize::MAX,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "restart_cap MAX",
            PortfolioParams {
                restart_cap: usize::MAX,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "share NaN",
            PortfolioParams {
                share_min: f64::NAN,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "share 0.6",
            PortfolioParams {
                share_min: 0.6,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "share -1",
            PortfolioParams {
                share_min: -1.0,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "sigma0 0",
            PortfolioParams {
                sigma0: 0.0,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "sigma0 NaN",
            PortfolioParams {
                sigma0: f64::NAN,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "sigma0 2",
            PortfolioParams {
                sigma0: 2.0,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "s0 0",
            PortfolioParams {
                s0: 0.0,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "inc 0.5",
            PortfolioParams {
                inc: 0.5,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "inc NaN",
            PortfolioParams {
                inc: f64::NAN,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "inc MAX",
            PortfolioParams {
                inc: f64::MAX,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "lambda_mult 0",
            PortfolioParams {
                lambda_mult: 0.0,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "lambda_mult NaN",
            PortfolioParams {
                lambda_mult: f64::NAN,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "lambda_mult 1e300",
            PortfolioParams {
                lambda_mult: 1e300,
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "ga pop 3",
            PortfolioParams {
                ga_options: Options {
                    population_size: 3,
                    ..Options::default()
                },
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "discrete var",
            pf_params(),
            vec![Variable::new(0.0, 1.0, Some(0.5)).unwrap()],
        ),
        (
            "precision var",
            pf_params(),
            vec![Variable::new_with_precision(
                0.0,
                1.0,
                Some(0.5),
                GridPrecision::DecimalPlaces(1),
            )
            .unwrap()],
        ),
        (
            "fixed var",
            pf_params(),
            vec![Variable::new(0.5, 0.5, None).unwrap()],
        ),
        (
            "lo>hi var",
            pf_params(),
            vec![Variable {
                min: 1.0,
                max: 0.0,
                step: None,
                precision: GridPrecision::Step,
            }],
        ),
        (
            "infinite width",
            pf_params(),
            vec![Variable::new(-f64::MAX, f64::MAX, None).unwrap()],
        ),
        (
            "NaN bound",
            pf_params(),
            vec![Variable {
                min: f64::NAN,
                max: 1.0,
                step: None,
                precision: GridPrecision::Step,
            }],
        ),
        (
            "reeval on both levels",
            PortfolioParams {
                final_reevaluation: Some(FinalReevaluation {
                    reserve_fraction: 0.1,
                    top_k: 2,
                    samples: FinalReevaluationSamples::SplitReserve,
                }),
                ga_options: Options {
                    final_reevaluation: Some(FinalReevaluation {
                        reserve_fraction: 0.1,
                        top_k: 2,
                        samples: FinalReevaluationSamples::SplitReserve,
                    }),
                    ..Options::default()
                },
                ..pf_params()
            },
            vars.to_vec(),
        ),
        (
            "reeval fraction 0",
            PortfolioParams {
                final_reevaluation: Some(FinalReevaluation {
                    reserve_fraction: 0.0,
                    top_k: 2,
                    samples: FinalReevaluationSamples::SplitReserve,
                }),
                ..pf_params()
            },
            vars.to_vec(),
        ),
    ];
    for (name, params, variables) in cases {
        let mut objective = sphere;
        let outcome = probe(AssertUnwindSafe(|| {
            run_portfolio(&mut objective, &variables, &params)
        }));
        match outcome {
            Ok(Err(PortfolioError::Configuration(_))) => {}
            Ok(Ok(_)) => {} // tolerated: configuration accepted, run completed
            Ok(Err(other)) => panic!("portfolio {name}: unexpected error variant {other:?}"),
            Err(_) => panic!("portfolio {name}: PANICKED instead of a typed error"),
        }
    }
}

#[test]
fn portfolio_valid_extremes_run_without_panicking() {
    let vars = [Variable::new(0.0, 1.0, None).unwrap()];
    let cases: Vec<(&str, PortfolioParams)> = vec![
        (
            "budget 1",
            PortfolioParams {
                max_evaluations: 1,
                ..pf_params()
            },
        ),
        (
            "budget 2",
            PortfolioParams {
                max_evaluations: 2,
                ..pf_params()
            },
        ),
        (
            "warm 0",
            PortfolioParams {
                warm: 0,
                ..pf_params()
            },
        ),
        (
            "warm MAX",
            PortfolioParams {
                warm: usize::MAX,
                ..pf_params()
            },
        ),
        (
            "chunk 1",
            PortfolioParams {
                chunk: 1,
                ..pf_params()
            },
        ),
        (
            "chunk MAX",
            PortfolioParams {
                chunk: usize::MAX,
                ..pf_params()
            },
        ),
        (
            "inc MAX",
            PortfolioParams {
                inc: f64::MAX,
                max_evaluations: 200,
                ..pf_params()
            },
        ),
        (
            "inc 1",
            PortfolioParams {
                inc: 1.0,
                ..pf_params()
            },
        ),
        (
            "from_best",
            PortfolioParams {
                from_best: true,
                ..pf_params()
            },
        ),
        (
            "seed_ga",
            PortfolioParams {
                seed_ga: true,
                ..pf_params()
            },
        ),
        (
            "progress_rate",
            PortfolioParams {
                progress_rate: true,
                ..pf_params()
            },
        ),
        (
            "share 0.5",
            PortfolioParams {
                share_min: 0.5,
                ..pf_params()
            },
        ),
        (
            "threads 4 shared",
            PortfolioParams {
                evaluation_threads: Some(4),
                ..pf_params()
            },
        ),
        (
            "reeval valid",
            PortfolioParams {
                max_evaluations: 200,
                final_reevaluation: Some(FinalReevaluation {
                    reserve_fraction: 0.1,
                    top_k: 3,
                    samples: FinalReevaluationSamples::SplitReserve,
                }),
                ..pf_params()
            },
        ),
    ];
    for (name, params) in cases {
        let mut objective = sphere;
        let sequential = probe(AssertUnwindSafe(|| {
            run_portfolio(&mut objective, &vars, &params)
        }));
        match sequential {
            Ok(Ok(r)) => assert!(
                r.evaluations <= params.max_evaluations,
                "{name}: evaluations beyond budget"
            ),
            Ok(Err(e)) => panic!("portfolio {name}: valid config rejected with {e:?}"),
            Err(_) => panic!("portfolio {name}: PANICKED (sequential)"),
        }
        let shared = probe(AssertUnwindSafe(|| {
            run_portfolio_shared(&sphere, &vars, &params)
        }));
        match shared {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => panic!("portfolio {name}: valid config rejected with {e:?} (shared)"),
            Err(_) => panic!("portfolio {name}: PANICKED (shared)"),
        }
    }
}

#[test]
fn portfolio_too_many_dimensions_is_a_configuration_error() {
    let vars: Vec<Variable> = (0..2049)
        .map(|_| Variable::new(0.0, 1.0, None).unwrap())
        .collect();
    let mut objective = sphere;
    let params = pf_params();
    match probe(AssertUnwindSafe(|| {
        run_portfolio(&mut objective, &vars, &params)
    })) {
        Ok(Err(PortfolioError::Configuration(_))) => {}
        other => panic!(
            "expected configuration error, got {}",
            match &other {
                Ok(Ok(_)) => "Ok".to_string(),
                Ok(Err(e)) => format!("{e:?}"),
                Err(_) => "PANIC".to_string(),
            }
        ),
    }
}

// ---------------------------------------------------------------------------
// Scenario objectives and the bandit
// ---------------------------------------------------------------------------

#[test]
fn scenario_suite_rejects_invalid_registration_without_panicking() {
    use std::cell::Cell;
    let calls = Cell::new(0usize);
    let eval = |_xs: &[f64], _s: &str| {
        calls.set(calls.get() + 1);
        ScenarioOutcome::Measured {
            objective: 0.0,
            violation: 0.0,
        }
    };
    let counter = || calls.get();
    for (name, ids, budget) in [
        ("no scenarios", vec![], 10usize),
        ("one scenario", vec!["a".to_string()], 10),
        ("duplicate ids", vec!["a".to_string(), "a".to_string()], 10),
        ("empty id", vec!["a".to_string(), "".to_string()], 10),
        ("budget < ids", vec!["a".to_string(), "b".to_string()], 1),
        ("budget 0", vec!["a".to_string(), "b".to_string()], 0),
    ] {
        let r = probe(AssertUnwindSafe(|| {
            ScenarioObjective::new(ids, budget, ScenarioMode::Full, eval, counter)
        }));
        match r {
            Ok(Err(_)) => {}
            Ok(Ok(_)) => panic!("scenario registration {name}: unexpectedly accepted"),
            Err(_) => panic!("scenario registration {name}: PANICKED"),
        }
    }
}

#[test]
fn scenario_evaluate_candidate_handles_bad_input_and_counter_without_panicking() {
    use std::cell::Cell;
    let calls = Cell::new(0usize);
    let suite = ScenarioObjective::new(
        vec!["a".to_string(), "b".to_string()],
        100,
        ScenarioMode::Full,
        |_xs: &[f64], _s: &str| {
            calls.set(calls.get() + 1);
            ScenarioOutcome::Measured {
                objective: 1.0,
                violation: 0.0,
            }
        },
        || calls.get(),
    )
    .unwrap();
    let mut suite = suite;
    // Non-finite candidate values are a configuration error.
    match probe(AssertUnwindSafe(|| suite.evaluate_candidate(&[f64::NAN]))) {
        Ok(Err(_)) => {}
        Ok(Ok(_)) => panic!("non-finite candidate: unexpectedly accepted"),
        Err(_) => panic!("non-finite candidate: PANICKED"),
    }
    // A normal call works.
    match probe(AssertUnwindSafe(|| suite.evaluate_candidate(&[0.5]))) {
        Ok(Ok(Some(a))) => assert_eq!(a.actual_calls, 2),
        Ok(Ok(None)) => panic!("normal call: refused"),
        Ok(Err(e)) => panic!("normal call: unexpected {e:?}"),
        Err(_) => panic!("normal call: PANICKED"),
    }
    // A counter that does not advance exactly once is an Evaluation error.
    let stuck = ScenarioObjective::new(
        vec!["a".to_string(), "b".to_string()],
        100,
        ScenarioMode::Full,
        |_xs: &[f64], _s: &str| ScenarioOutcome::Measured {
            objective: 1.0,
            violation: 0.0,
        },
        || 0usize,
    )
    .unwrap();
    let mut stuck = stuck;
    match probe(AssertUnwindSafe(|| stuck.evaluate_candidate(&[0.5]))) {
        Ok(Err(_)) => {}
        Ok(Ok(_)) => panic!("stuck counter: unexpectedly accepted"),
        Err(_) => panic!("stuck counter: PANICKED"),
    }
    // Scenario objective with zero scenarios cannot be constructed; using a
    // valid one inside GA with a mismatched credit mode is a configuration error.
    let counter2 = Cell::new(0usize);
    let suite = ScenarioObjective::new(
        vec!["a".to_string(), "b".to_string()],
        1_000,
        ScenarioMode::StopFixed,
        |xs: &[f64], _s: &str| {
            counter2.set(counter2.get() + 1);
            ScenarioOutcome::Measured {
                objective: xs[0],
                violation: 0.0,
            }
        },
        || counter2.get(),
    )
    .unwrap();
    let mut ga = GA::with_scenarios(suite);
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.max_evaluations = Some(200);
    ga.options.number_of_generations = Some(5);
    ga.options.mutation_operator_policy = gadapt::MutationOperatorPolicy::Uniform;
    ga.options.mutation_operator_credit = gadapt::MutationCredit::ScenarioFeasibility;
    match probe(AssertUnwindSafe(|| ga.execute())) {
        Ok(Err(GAError::Configuration(_))) => {}
        Ok(Ok(_)) => {}
        Ok(Err(e)) => panic!("scenario credit mismatch: unexpected {e:?}"),
        Err(_) => panic!("scenario credit mismatch: PANICKED"),
    }
}

#[test]
fn bandit_rejects_invalid_input_without_panicking() {
    for (count, delta) in [
        (1usize, 0.5f64),
        (0, 0.5),
        (2, 0.0),
        (2, 1.0),
        (2, f64::NAN),
        (2, -0.5),
    ] {
        let r = probe(AssertUnwindSafe(|| {
            VerifiedCallRateBandit::new(count, delta)
        }));
        match r {
            Ok(Err(_)) => {}
            Ok(Ok(_)) => panic!("bandit::new({count}, {delta}): unexpectedly accepted"),
            Err(_) => panic!("bandit::new({count}, {delta}): PANICKED"),
        }
    }
    let mut bandit = VerifiedCallRateBandit::new(2, 0.05).unwrap();
    let a = bandit.add_operator();
    // Unknown arm.
    let obs = PhysicalObservation {
        status: PhysicalStatus::NumericallyUnknown,
        actual_calls: 1,
        scenario_ids: vec!["a".to_string()],
        measured_violations: vec![0.0],
    };
    match probe(AssertUnwindSafe(|| bandit.observe(99, &obs))) {
        Ok(Err(_)) => {}
        Ok(Ok(())) => panic!("unknown arm: unexpectedly accepted"),
        Err(_) => panic!("unknown arm: PANICKED"),
    }
    for (name, bad) in [
        (
            "zero calls",
            PhysicalObservation {
                status: PhysicalStatus::NumericallyUnknown,
                actual_calls: 0,
                scenario_ids: vec![],
                measured_violations: vec![],
            },
        ),
        (
            "calls > scenarios",
            PhysicalObservation {
                status: PhysicalStatus::NumericallyUnknown,
                actual_calls: 3,
                scenario_ids: vec!["a".into(), "b".into(), "c".into()],
                measured_violations: vec![0.0, 0.0, 0.0],
            },
        ),
        (
            "len mismatch",
            PhysicalObservation {
                status: PhysicalStatus::NumericallyUnknown,
                actual_calls: 1,
                scenario_ids: vec!["a".into(), "b".into()],
                measured_violations: vec![0.0],
            },
        ),
        (
            "empty id",
            PhysicalObservation {
                status: PhysicalStatus::NumericallyUnknown,
                actual_calls: 1,
                scenario_ids: vec!["".into()],
                measured_violations: vec![0.0],
            },
        ),
        (
            "dup ids",
            PhysicalObservation {
                status: PhysicalStatus::NumericallyUnknown,
                actual_calls: 2,
                scenario_ids: vec!["a".into(), "a".into()],
                measured_violations: vec![0.0, 0.0],
            },
        ),
        (
            "NaN violation",
            PhysicalObservation {
                status: PhysicalStatus::NumericallyUnknown,
                actual_calls: 1,
                scenario_ids: vec!["a".into()],
                measured_violations: vec![f64::NAN],
            },
        ),
        (
            "negative violation",
            PhysicalObservation {
                status: PhysicalStatus::NumericallyUnknown,
                actual_calls: 1,
                scenario_ids: vec!["a".into()],
                measured_violations: vec![-1.0],
            },
        ),
        (
            "verified partial",
            PhysicalObservation {
                status: PhysicalStatus::VerifiedFeasible,
                actual_calls: 1,
                scenario_ids: vec!["a".into()],
                measured_violations: vec![0.0],
            },
        ),
        (
            "verified with violation",
            PhysicalObservation {
                status: PhysicalStatus::VerifiedFeasible,
                actual_calls: 2,
                scenario_ids: vec!["a".into(), "b".into()],
                measured_violations: vec![0.0, 0.5],
            },
        ),
        (
            "infeasible all zero",
            PhysicalObservation {
                status: PhysicalStatus::MeasuredInfeasible,
                actual_calls: 1,
                scenario_ids: vec!["a".into()],
                measured_violations: vec![0.0],
            },
        ),
    ] {
        match probe(AssertUnwindSafe(|| bandit.observe(a, &bad))) {
            Ok(Err(_)) => {}
            Ok(Ok(())) => panic!("observation {name}: unexpectedly accepted"),
            Err(_) => panic!("observation {name}: PANICKED"),
        }
    }
    // Valid observations and choose/summary on an empty and a filled bandit.
    assert!(probe(AssertUnwindSafe(|| bandit.observe(a, &obs)))
        .unwrap()
        .is_ok());
    let mut rng = Rng::new(1);
    assert!(bandit.choose(&mut rng).is_some());
    let empty = VerifiedCallRateBandit::new(2, 0.5).unwrap();
    assert_eq!(empty.choose(&mut rng), None);
    assert!(empty.summary().is_empty());
    assert_eq!(empty.arm(0), None);
    assert_eq!(empty.optimistic_score(0), None);
}

// ---------------------------------------------------------------------------
// CMA building block: documented panics (asserted), plus public jacobi
// ---------------------------------------------------------------------------

#[test]
fn cma_state_new_panics_are_the_documented_contract() {
    // All of these are documented under `# Panics` of `CmaState::new`.
    let cases: CmaCaseList = vec![
        (
            "empty mean",
            Box::new(|| CmaState::new(vec![], 0.3, 4, None)),
        ),
        (
            "non-finite mean",
            Box::new(|| CmaState::new(vec![f64::NAN], 0.3, 4, None)),
        ),
        (
            "oversized mean",
            Box::new(|| CmaState::new(vec![0.5; gadapt::MAX_CMA_DIMENSION + 1], 0.3, 4, None)),
        ),
        (
            "sigma 0",
            Box::new(|| CmaState::new(vec![0.5], 0.0, 4, None)),
        ),
        (
            "sigma NaN",
            Box::new(|| CmaState::new(vec![0.5], f64::NAN, 4, None)),
        ),
        (
            "sigma inf",
            Box::new(|| CmaState::new(vec![0.5], f64::INFINITY, 4, None)),
        ),
        (
            "lambda 1",
            Box::new(|| CmaState::new(vec![0.5], 0.3, 1, None)),
        ),
        (
            "lambda 0",
            Box::new(|| CmaState::new(vec![0.5], 0.3, 0, None)),
        ),
        (
            "cov wrong len",
            Box::new(|| CmaState::new(vec![0.5, 0.5], 0.3, 4, Some(vec![1.0; 3]))),
        ),
        (
            "cov non-finite",
            Box::new(|| CmaState::new(vec![0.5, 0.5], 0.3, 4, Some(vec![1.0, 0.0, 0.0, f64::NAN]))),
        ),
        // Indefinite matrix (det < 0): panics in the eigen decomposition.
        (
            "cov non-SPD",
            Box::new(|| CmaState::new(vec![0.5, 0.5], 0.3, 4, Some(vec![1.0, 2.0, 2.0, 1.0]))),
        ),
    ];
    for (name, make) in cases {
        let r = probe(AssertUnwindSafe(make));
        assert!(r.is_err(), "{name}: documented panic expected");
    }
}

#[test]
fn cma_state_tell_rejects_partial_generations_with_documented_panic() {
    let mut cma = CmaState::new(vec![0.5, 0.5], 0.3, 4, None);
    let mut rng = Rng::new(42);
    let (xs, _zs) = cma.ask(&mut rng);
    // Wrong counts and wrong point dimension are documented panics.
    assert!(probe(AssertUnwindSafe(|| cma.tell(&xs[..3], &[0.0; 4]))).is_err());
    assert!(probe(AssertUnwindSafe(|| cma.tell(&xs, &[0.0; 3]))).is_err());
    assert!(probe(AssertUnwindSafe(|| {
        let bad = vec![vec![0.5, 0.5, 0.5]; 4];
        cma.tell(&bad, &[0.0; 4])
    }))
    .is_err());
    assert!(probe(AssertUnwindSafe(|| {
        let bad = vec![vec![f64::NAN, 0.5]; 4];
        cma.tell(&bad, &[0.0; 4])
    }))
    .is_err());
    // Non-finite fitness values are NOT a panic: they count as failures.
    let (xs, _zs) = cma.ask(&mut rng);
    let fs = vec![f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1.0];
    let ok_tell = probe(AssertUnwindSafe(|| cma.tell(&xs, &fs)));
    assert!(matches!(ok_tell, Ok(false) | Ok(true)));
    assert_eq!(cma.best_f(), 1.0);
}

#[test]
fn cma_jacobi_and_reflect_public_surface() {
    // reflect never panics.
    assert_eq!(reflect(-0.3), 0.3);
    assert_eq!(reflect(2.5), 0.5);
    assert!(reflect(f64::NAN).is_nan());
    // jacobi panics on invalid input; the panic must be documented under
    // `# Panics` (checked in src/cma.rs rustdoc).
    assert!(
        probe(AssertUnwindSafe(|| jacobi(&mut [], 0))).is_err(),
        "d = 0 must panic"
    );
    assert!(
        probe(AssertUnwindSafe(|| jacobi(&mut [0.0; 3], 2))).is_err(),
        "len != d*d must panic"
    );
    assert!(
        probe(AssertUnwindSafe(|| jacobi(&mut [f64::NAN; 4], 2))).is_err(),
        "non-finite input must panic"
    );
    // Valid symmetric input works.
    let mut a = vec![2.0, 1.0, 1.0, 2.0];
    let (ev, _v) = jacobi(&mut a, 2);
    assert!((ev[0] - 1.0).abs() < 1e-12 && (ev[1] - 3.0).abs() < 1e-12);
}

#[test]
fn rng_usize_zero_is_a_documented_panic() {
    let mut rng = Rng::new(1);
    assert!(probe(AssertUnwindSafe(|| rng.usize(0))).is_err());
    assert_eq!(rng.usize(1), 0);
    // Extreme bounds stay in range and never panic.
    for bound in [1usize, 2, usize::MAX] {
        assert!(rng.usize(bound) < bound);
    }
}

// ---------------------------------------------------------------------------
// Fitness kind mismatch is a typed configuration error at the first call
// ---------------------------------------------------------------------------

#[test]
fn fitness_kind_mismatch_is_a_configuration_error_not_a_panic() {
    // Constrained fitness with constraint_handling = None.
    let mut ga = GA::try_new(|_: &[f64]| {
        Ok(Fitness::Constrained {
            objective: 1.0,
            violation: 0.0,
        })
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options = default_opts();
    match probe(AssertUnwindSafe(|| ga.execute())) {
        Ok(Err(GAError::Configuration(_))) => {}
        other => panic!("expected Configuration, got {other:?}"),
    }
    // Scalar fitness with constraint_handling = Some(..).
    let mut ga = GA::new(sphere);
    ga.add(0.0, 1.0, None).unwrap();
    ga.options = default_opts();
    ga.options.constraint_handling = Some(gadapt::ConstraintMethod::Penalty);
    match probe(AssertUnwindSafe(|| ga.execute())) {
        Ok(Err(GAError::Configuration(_))) => {}
        other => panic!("expected Configuration, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Abusive custom hooks: every contract violation is a typed error, not a panic
// ---------------------------------------------------------------------------

use gadapt::{CandidateView, GeneMutationView, GenerationView, GeneticHooks};

/// Hooks that violate one contract at a time; `which` selects the violation.
struct NastyHooks {
    which: u32,
}
impl GeneticHooks for NastyHooks {
    fn initial_candidate(&mut self, v: &[Variable], _rng: &mut Rng) -> Option<Vec<f64>> {
        if self.which == 0 {
            Some(vec![f64::NAN; v.len()])
        } else if self.which == 1 {
            Some(vec![0.5; v.len() + 1]) // wrong length
        } else {
            None
        }
    }
    fn immigrant(&mut self, v: &[Variable], _rng: &mut Rng) -> Option<Vec<f64>> {
        if self.which == 2 {
            Some(vec![999.0; v.len()]) // outside the domain
        } else {
            None
        }
    }
    fn immigration_count(
        &mut self,
        _ranked: &[CandidateView<'_>],
        _default: usize,
    ) -> Option<usize> {
        if self.which == 3 {
            Some(usize::MAX)
        } else {
            None
        }
    }
    fn ranking_key(&mut self, _c: CandidateView<'_>) -> Option<f64> {
        if self.which == 4 {
            Some(f64::NAN)
        } else {
            None
        }
    }
    fn update_diversity(&mut self, _r: &[CandidateView<'_>], cost: &mut f64, columns: &mut [f64]) {
        if self.which == 5 {
            *cost = 2.0;
            for c in columns.iter_mut() {
                *c = f64::NAN;
            }
        }
    }
    fn select_parent(&mut self, ranked: &[CandidateView<'_>], _rng: &mut Rng) -> Option<usize> {
        if self.which == 6 {
            Some(ranked.len() + 10) // out of range
        } else {
            None
        }
    }
    fn crossover_probability(&mut self, _default: f64, _rng: &mut Rng) -> Option<f64> {
        if self.which == 7 {
            Some(7.0) // outside [0, 1]
        } else {
            None
        }
    }
    fn crossover_pair(
        &mut self,
        _a: CandidateView<'_>,
        _b: CandidateView<'_>,
        variables: &[Variable],
        _p: f64,
        _rng: &mut Rng,
    ) -> Option<[Vec<f64>; 2]> {
        if self.which == 8 {
            Some([
                vec![f64::INFINITY; variables.len()],
                vec![0.0; variables.len()],
            ])
        } else {
            None
        }
    }
    fn crossover(
        &mut self,
        _a: &[f64],
        _b: &[f64],
        _c: &[f64],
        variables: &[Variable],
        _p: f64,
        _rng: &mut Rng,
    ) -> Option<Vec<f64>> {
        if self.which == 9 {
            Some(vec![-1e300; variables.len()]) // outside the domain
        } else {
            None
        }
    }
    fn select_genes(
        &mut self,
        _values: &[f64],
        _variables: &[Variable],
        indices: &mut [usize],
        _rng: &mut Rng,
    ) {
        if self.which == 10 {
            for i in indices.iter_mut() {
                *i = usize::MAX; // out of range
            }
        }
    }
    fn mutate_gene(&mut self, _gene: GeneMutationView<'_>, _rng: &mut Rng) -> Option<f64> {
        if self.which == 11 {
            Some(f64::NAN) // non-finite custom mutation
        } else {
            None
        }
    }
    fn mutate(
        &mut self,
        values: &mut [f64],
        _variables: &[Variable],
        _columns: &[f64],
        _rng: &mut Rng,
    ) -> bool {
        if self.which == 12 {
            values.fill(f64::NAN);
            true
        } else {
            false
        }
    }
    fn exit(&mut self, _g: GenerationView<'_>) -> bool {
        false
    }
}

#[test]
fn abusive_hooks_are_typed_configuration_errors_not_panics() {
    for which in 0..13u32 {
        let mut ga = GA::new(sphere);
        ga.add(0.0, 1.0, None).unwrap();
        ga.add(0.0, 1.0, None).unwrap();
        ga.options = default_opts();
        ga.options.immigration_number = 1;
        ga.set_hooks(NastyHooks { which });
        let outcome = probe(AssertUnwindSafe(|| ga.execute()));
        match outcome {
            Ok(Ok(_)) => {} // tolerated: the violation may not be reached
            Ok(Err(GAError::Configuration(_))) => {}
            Ok(Err(e)) => panic!("hooks violation {which}: unexpected error variant {e:?}"),
            Err(_) => panic!("hooks violation {which}: PANICKED instead of a typed error"),
        }
    }
}

// ---------------------------------------------------------------------------
// True-call-rate bandit policy over a scenario suite (operator credit path)
// ---------------------------------------------------------------------------

#[test]
fn true_call_rate_policy_over_scenarios_never_panics() {
    use std::cell::Cell;
    let calls = Cell::new(0usize);
    let suite = ScenarioObjective::new(
        vec!["s1".to_string(), "s2".to_string(), "s3".to_string()],
        5_000,
        ScenarioMode::Full,
        |xs: &[f64], _s: &str| {
            calls.set(calls.get() + 1);
            ScenarioOutcome::Measured {
                objective: xs[0] * xs[0],
                violation: 0.0,
            }
        },
        || calls.get(),
    )
    .unwrap();
    let mut ga = GA::with_scenarios(suite);
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.max_evaluations = Some(200);
    ga.options.number_of_generations = Some(5);
    ga.options.mutation_operator_policy = gadapt::MutationOperatorPolicy::UcbTrueCallRate;
    ga.options.mutation_operator_credit = gadapt::MutationCredit::CensoredVerifiedPerCost;
    let outcome = probe(AssertUnwindSafe(|| ga.execute()));
    match outcome {
        Ok(Ok(r)) => {
            assert!(r.physical_operator_credit.is_some());
            assert!(r.objective_evaluations <= 200);
        }
        Ok(Err(e)) => panic!("true-call-rate run rejected: {e:?}"),
        Err(_) => panic!("true-call-rate run PANICKED"),
    }
}

// ---------------------------------------------------------------------------
// Opt-in engine paths with extreme-but-valid settings
// ---------------------------------------------------------------------------

#[test]
fn opt_in_paths_with_extreme_settings_never_panic() {
    let cases: VarCaseList = vec![
        (
            "reliability + discrete certification, tiny grid",
            Options {
                reliability_mode: true,
                discrete_certification: true,
                acceptable_cost: Some(-1.0), // unreachable: inspect the whole grid
                max_evaluations: Some(50),
                number_of_generations: Some(3),
                ..Options::default()
            },
            vec![(0.0, 1.0, Some(0.25))],
        ),
        (
            "reliability + certification, budget below grid",
            Options {
                reliability_mode: true,
                discrete_certification: true,
                acceptable_cost: Some(-1.0),
                max_evaluations: Some(3),
                number_of_generations: Some(3),
                ..Options::default()
            },
            vec![(0.0, 1.0, Some(0.1))],
        ),
        (
            "reliability + refresh + restart",
            Options {
                reliability_mode: true,
                acceptable_cost: Some(-1.0),
                max_evaluations: Some(300),
                number_of_generations: Some(50),
                reliability_refresh_patience: Some(2),
                reliability_refresh_percentage: 100.0,
                reliability_restart_after_refreshes: Some(2),
                stagnation_restart_patience: Some(3),
                ..Options::default()
            },
            vec![(0.0, 1.0, None)],
        ),
        (
            "all compensatory modes",
            Options {
                compensatory_mutation: Some(gadapt::CompensatoryMode::Permuted),
                max_evaluations: Some(200),
                number_of_generations: Some(10),
                ..Options::default()
            },
            vec![(0.0, 1.0, None), (0.0, 1.0, None), (0.0, 1.0, None)],
        ),
        (
            "differential crossover, population 4",
            Options {
                population_size: 4,
                crossover: gadapt::Crossover::Differential,
                number_of_crossover_parents: Some(3),
                max_evaluations: Some(200),
                number_of_generations: Some(10),
                ..Options::default()
            },
            vec![(0.0, 1.0, None), (0.0, 1.0, None)],
        ),
        (
            "cache + unique + discrete",
            Options {
                cache_evaluations: true,
                ensure_unique_individuals: true,
                max_evaluations: Some(100),
                number_of_generations: Some(10),
                ..Options::default()
            },
            vec![(0.0, 1.0, Some(0.5)), (0.0, 1.0, Some(0.5))],
        ),
        (
            "upstream semantics",
            Options {
                upstream_budget_semantics: true,
                max_evaluations: Some(100),
                number_of_generations: Some(10),
                ..Options::default()
            },
            vec![(0.0, 1.0, None)],
        ),
        (
            "extreme bounds, all metrics",
            Options {
                cost_diversity_metric: gadapt::DiversityMetric::LogStd,
                columnar_diversity_metric: gadapt::DiversityMetric::AffineInvariant,
                gene_count_bound: gadapt::GeneCountBound::UncappedProportional,
                columnar_selection_random: true,
                max_evaluations: Some(200),
                number_of_generations: Some(5),
                ..Options::default()
            },
            vec![(-f64::MAX, f64::MAX, None), (1e-300, 1e300, None)],
        ),
        (
            "fixed variables only",
            Options {
                max_evaluations: Some(50),
                number_of_generations: Some(5),
                ..Options::default()
            },
            vec![(0.5, 0.5, None), (1.0, 1.0, None)],
        ),
        (
            "mixed fixed and stepped variables",
            Options {
                max_evaluations: Some(100),
                number_of_generations: Some(5),
                ..Options::default()
            },
            vec![(0.5, 0.5, None), (0.0, 1.0, Some(0.3))],
        ),
    ];
    for (name, options, vars) in cases {
        let budget = options.max_evaluations;
        let outcome = probe(AssertUnwindSafe(|| ga_run(options, &vars)));
        match outcome {
            Ok(Ok(r)) => {
                assert!(
                    r.objective_evaluations <= budget.unwrap_or(usize::MAX),
                    "{name}: budget exceeded"
                );
                for (x, &(min, max, step)) in r.result_values.iter().zip(&vars) {
                    let _ = step;
                    assert!(
                        x.is_finite() && *x >= min && *x <= max,
                        "{name}: {x} outside [{min}, {max}]"
                    );
                }
            }
            Ok(Err(e)) => panic!("{name}: valid opt-in config rejected with {e:?}"),
            Err(_) => panic!("{name}: PANICKED"),
        }
    }
}
