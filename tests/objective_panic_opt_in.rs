//! Opt-in catching of objective panics in `GA::execute`
//! (`Options::catch_objective_panics` -> `GAError::ObjectivePanic`).
//!
//! With the option disabled (the default) an objective panic propagates out of
//! `GA::execute` unchanged, as documented in `tests/robustness_api.rs`; the
//! default flow stays bit-identical (the engine and `v2_trace` hash regression
//! tests are not touched by this file). With the option enabled the panicking
//! call is charged to `max_evaluations`, the run aborts with the typed error,
//! no further objective call happens (the budget is never exceeded), and the
//! state of the aborted run is not used afterwards.
//!
//! The tests use only arithmetic without libm, so they are platform-independent.
use gadapt::{
    Fitness, GAError, Options, ScenarioMode, ScenarioObjective, ScenarioOutcome, Termination, GA,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn sphere(x: &[f64]) -> f64 {
    x.iter().map(|v| v * v).sum()
}

/// Build a GA over one variable with a counting objective that panics at call
/// `panic_at` (1-based). `payload` selects the panic payload kind.
fn panicking_ga<'a>(
    panic_at: usize,
    budget: usize,
    payload: &'a str,
    calls: &'a Cell<usize>,
    seen: &'a Rc<RefCell<Vec<Vec<f64>>>>,
) -> GA<'a> {
    let mut ga = GA::new(move |x: &[f64]| {
        let n = calls.get() + 1;
        calls.set(n);
        seen.borrow_mut().push(x.to_vec());
        if n == panic_at {
            match payload {
                "str" => panic!("injected &str panic at call {n}"),
                "string" => panic!("injected String panic at call {n}"),
                "other" => std::panic::panic_any(42u32),
                other => panic!("{other}"),
            }
        }
        sphere(x)
    });
    ga.add(-5.0, 5.0, None).unwrap();
    ga.options.population_size = 8;
    ga.options.max_evaluations = Some(budget);
    ga.options.timeout = None;
    ga
}

fn bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|v| v.to_bits()).collect()
}

#[test]
fn option_is_disabled_by_default() {
    assert!(!Options::default().catch_objective_panics);
}

#[test]
fn disabled_panic_propagates_unchanged() {
    let calls = Cell::new(0usize);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut ga = panicking_ga(3, 1_000, "str", &calls, &seen);
    // Default options: catch_objective_panics = false.
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ga.execute()));
    assert!(outcome.is_err(), "the objective panic must propagate");
    drop(ga);
    assert_eq!(calls.get(), 3);
    assert!(
        calls.get() <= 1_000,
        "the budget cannot be exceeded by a panic"
    );
}

#[test]
fn enabled_panic_on_the_first_call_becomes_a_typed_error() {
    let calls = Cell::new(0usize);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut ga = panicking_ga(1, 10, "str", &calls, &seen);
    ga.options.catch_objective_panics = true;
    // The first call is a legacy boundary probe (probe_cost_function defaults to true).
    let err = ga.execute().unwrap_err();
    let display = err.to_string();
    match err {
        GAError::ObjectivePanic {
            message,
            evaluations,
        } => {
            assert_eq!(message, "injected &str panic at call 1");
            assert_eq!(evaluations, 1, "the panicking probe call is charged");
            assert!(evaluations <= 10);
            assert!(display.contains("injected &str panic at call 1"));
        }
        other => panic!("expected ObjectivePanic, got {other:?}"),
    }
    drop(ga);
    assert_eq!(calls.get(), 1, "no call may happen after the panic");
}

#[test]
fn enabled_mid_run_panic_charges_the_call_and_stops_the_run() {
    let calls = Cell::new(0usize);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut ga = panicking_ga(25, 500, "string", &calls, &seen);
    ga.options.catch_objective_panics = true;
    let err = ga.execute().unwrap_err();
    match err {
        GAError::ObjectivePanic {
            message,
            evaluations,
        } => {
            assert_eq!(message, "injected String panic at call 25");
            assert_eq!(evaluations, 25);
            assert!(evaluations <= 500);
        }
        other => panic!("expected ObjectivePanic, got {other:?}"),
    }
    drop(ga);
    assert_eq!(calls.get(), 25, "the run must stop at the panicking call");
    assert!(calls.get() <= 500);
    // 2 probes + 8 initial candidates + 15 offspring calls before the panic.
    assert_eq!(seen.borrow().len(), 25);
}

#[test]
fn enabled_panic_with_probes_disabled_hits_the_initial_population() {
    let calls = Cell::new(0usize);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut ga = panicking_ga(3, 100, "str", &calls, &seen);
    ga.options.probe_cost_function = false;
    ga.options.catch_objective_panics = true;
    let err = ga.execute().unwrap_err();
    match err {
        GAError::ObjectivePanic { evaluations, .. } => assert_eq!(evaluations, 3),
        other => panic!("expected ObjectivePanic, got {other:?}"),
    }
    drop(ga);
    assert_eq!(calls.get(), 3);
}

#[test]
fn enabled_panic_in_reliability_mode_respects_the_budget() {
    let calls = Cell::new(0usize);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut ga = panicking_ga(30, 200, "str", &calls, &seen);
    ga.options.reliability_mode = true;
    ga.options.acceptable_cost = Some(0.0);
    ga.options.catch_objective_panics = true;
    let err = ga.execute().unwrap_err();
    match err {
        GAError::ObjectivePanic {
            message,
            evaluations,
        } => {
            assert!(message.contains("injected &str panic at call 30"));
            assert_eq!(evaluations, 30);
            assert!(evaluations <= 200);
        }
        other => panic!("expected ObjectivePanic, got {other:?}"),
    }
    drop(ga);
    assert_eq!(calls.get(), 30);
}

#[test]
fn budget_is_never_exceeded_and_a_panic_beyond_the_budget_never_fires() {
    // Panic scheduled exactly at the budget limit: charged, not exceeded.
    let calls = Cell::new(0usize);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut ga = panicking_ga(30, 30, "str", &calls, &seen);
    ga.options.catch_objective_panics = true;
    match ga.execute().unwrap_err() {
        GAError::ObjectivePanic { evaluations, .. } => assert_eq!(evaluations, 30),
        other => panic!("expected ObjectivePanic, got {other:?}"),
    }
    drop(ga);
    assert_eq!(calls.get(), 30);

    // Panic scheduled past the budget: the run finishes normally within it.
    let calls = Cell::new(0usize);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut ga = panicking_ga(1_000, 60, "str", &calls, &seen);
    ga.options.catch_objective_panics = true;
    let result = ga.execute().expect("no panic within the budget");
    assert_eq!(calls.get(), 60);
    assert_eq!(result.objective_evaluations, 60);
    assert_eq!(result.termination_reason, Termination::EvaluationBudget);
}

#[test]
fn determinism_before_the_panic_is_preserved() {
    let run = |catch: bool| {
        let calls = Cell::new(0usize);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut ga = panicking_ga(17, 400, "str", &calls, &seen);
        ga.options.catch_objective_panics = catch;
        ga.options.seed = 20261128;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ga.execute()));
        let (err, calls) = match outcome {
            Ok(Ok(_)) => panic!("the objective must panic at call 17"),
            Ok(Err(e)) => (Some(e), calls.get()),
            Err(_) => (None, calls.get()),
        };
        let seen_snapshot = seen.borrow().clone();
        (err, calls, seen_snapshot)
    };
    // Option on: typed error, deterministic message and evaluation count.
    let (err_a, calls_a, seen_a) = run(true);
    let (err_b, calls_b, seen_b) = run(true);
    assert_eq!(calls_a, 17);
    assert_eq!(calls_a, calls_b);
    assert_eq!(
        seen_a, seen_b,
        "same seed: identical call sequence before the panic"
    );
    let (msg_a, evals_a) = match err_a.unwrap() {
        GAError::ObjectivePanic {
            message,
            evaluations,
        } => (message, evaluations),
        other => panic!("expected ObjectivePanic, got {other:?}"),
    };
    match err_b.unwrap() {
        GAError::ObjectivePanic {
            message,
            evaluations,
        } => {
            assert_eq!(message, msg_a);
            assert_eq!(evaluations, evals_a);
        }
        other => panic!("expected ObjectivePanic, got {other:?}"),
    }
    assert_eq!(evals_a, 17);
    // Option off: the panic propagates, but the flow before it is identical.
    let (err_c, calls_c, seen_c) = run(false);
    assert!(
        err_c.is_none(),
        "with the option off the panic must propagate"
    );
    assert_eq!(calls_c, 17);
    assert_eq!(
        seen_c, seen_a,
        "the opt-in must not change the pre-panic flow"
    );
}

#[test]
fn enabled_without_a_panic_is_bit_identical_to_the_default_run() {
    let run = |catch: bool| {
        let mut ga = GA::new(sphere);
        for _ in 0..3 {
            ga.add(-5.0, 5.0, None).unwrap();
        }
        ga.options.population_size = 16;
        ga.options.max_evaluations = Some(400);
        ga.options.timeout = None;
        ga.options.seed = 7;
        ga.options.catch_objective_panics = catch;
        ga.execute().unwrap()
    };
    let a = run(false);
    let b = run(true);
    assert_eq!(bits(&a.result_values), bits(&b.result_values));
    assert_eq!(
        a.best_objective.map(|v| v.to_bits()),
        b.best_objective.map(|v| v.to_bits())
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
    assert_eq!(a.warnings, b.warnings);
    assert_eq!(a.solution_status, b.solution_status);
}

#[test]
fn panic_payload_kinds_are_mapped_to_messages() {
    for (payload, expected) in [
        ("str", "injected &str panic at call 1"),
        ("string", "injected String panic at call 1"),
        ("other", "objective panicked"),
    ] {
        let calls = Cell::new(0usize);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut ga = panicking_ga(1, 10, payload, &calls, &seen);
        ga.options.catch_objective_panics = true;
        match ga.execute().unwrap_err() {
            GAError::ObjectivePanic {
                message,
                evaluations,
            } => {
                assert_eq!(message, expected, "payload={payload}");
                assert_eq!(evaluations, 1, "payload={payload}");
            }
            other => panic!("expected ObjectivePanic, got {other:?}"),
        }
        drop(ga);
        assert_eq!(calls.get(), 1, "payload={payload}");
    }
}

#[test]
fn enabled_catches_panics_of_fallible_and_scenario_objectives() {
    // Fallible callback objective (`GA::try_new`).
    let calls = Cell::new(0usize);
    let calls_ref = &calls;
    let mut ga = GA::try_new(move |_: &[f64]| -> Result<Fitness, String> {
        calls_ref.set(calls_ref.get() + 1);
        if calls_ref.get() == 4 {
            panic!("fallible objective boom");
        }
        Ok(Fitness::Scalar(0.0))
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.population_size = 8;
    ga.options.max_evaluations = Some(100);
    ga.options.timeout = None;
    ga.options.catch_objective_panics = true;
    match ga.execute().unwrap_err() {
        GAError::ObjectivePanic {
            message,
            evaluations,
        } => {
            assert_eq!(message, "fallible objective boom");
            assert_eq!(evaluations, 4);
        }
        other => panic!("expected ObjectivePanic, got {other:?}"),
    }
    drop(ga);
    assert_eq!(calls.get(), 4);

    // Scenario objective: the evaluator panics on the third physical call
    // (the first call of the second candidate's batch).
    let physical = Cell::new(0usize);
    let source = ScenarioObjective::new(
        vec!["a".into(), "b".into()],
        100,
        ScenarioMode::Full,
        |_, _| {
            physical.set(physical.get() + 1);
            if physical.get() == 3 {
                panic!("scenario evaluator boom");
            }
            ScenarioOutcome::Measured {
                objective: 1.0,
                violation: 0.0,
            }
        },
        || physical.get(),
    )
    .unwrap();
    let mut ga = GA::with_scenarios(source);
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.max_evaluations = Some(50);
    ga.options.timeout = None;
    ga.options.catch_objective_panics = true;
    match ga.execute().unwrap_err() {
        GAError::ObjectivePanic {
            message,
            evaluations,
        } => {
            assert_eq!(message, "scenario evaluator boom");
            // Two candidate evaluations were charged (the second one panicked
            // mid-batch); the charged count never exceeds the budget.
            assert_eq!(evaluations, 2);
            assert!(evaluations <= 50);
        }
        other => panic!("expected ObjectivePanic, got {other:?}"),
    }
    drop(ga);
    assert_eq!(physical.get(), 3, "no physical call after the panic");
}
