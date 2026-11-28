//! Early stopping: requested cost, external exit callback, and wall-clock
//! timeout — and how to read the reason the run stopped from
//! `RunResult::termination_reason`.
//!
//! - `ExitCriterion::RequestedCost` with a finite `Options::requested_cost`
//!   stops as soon as a feasible candidate reaches the target cost
//!   (`Termination::RequestedCost`).
//! - `GA::set_exit_callback` registers a closure checked between generations;
//!   returning `true` stops the run (`Termination::ExternalStop`). The same
//!   hook exists as `GeneticHooks::exit`.
//! - `Options::timeout` is a wall-clock deadline (`Termination::Timeout`). A
//!   near-zero deadline reliably fires at the first generation boundary, which
//!   keeps this example fast and deterministic; with a real duration the
//!   timeout is inherently non-deterministic across machines.
//!
//! Run with: `cargo run --release --example early_stopping`
use gadapt::{ExitCriterion, Termination, GA};
use std::time::Duration;

/// Shared 2-D quadratic on [-5, 5]^2 with a generation backstop only.
fn base() -> GA<'static> {
    let mut ga = GA::new(|xs: &[f64]| (xs[0] - 2.0).powi(2) + (xs[1] - 3.0).powi(2));
    ga.add(-5.0, 5.0, None).unwrap();
    ga.add(-5.0, 5.0, None).unwrap();
    ga.options.seed = 20261128;
    ga.options.exit_criterion = ExitCriterion::Generations;
    ga.options.number_of_generations = Some(10_000); // backstop only
    ga
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // (a) Stop when a feasible candidate reaches the requested cost.
    let mut ga = base();
    ga.options.exit_criterion = ExitCriterion::RequestedCost;
    ga.options.requested_cost = 0.5;
    ga.options.max_evaluations = Some(5_000);
    let by_cost = ga.execute()?;
    assert_eq!(by_cost.termination_reason, Termination::RequestedCost);
    assert!(by_cost.best_objective.is_some_and(|v| v <= 0.5));
    assert!(by_cost.objective_evaluations <= 5_000);

    // (b) External exit callback: stop after five between-generation checks.
    let mut ga = base();
    ga.options.max_evaluations = Some(100_000);
    let mut checks = 0;
    ga.set_exit_callback(move || {
        checks += 1;
        checks >= 5
    });
    let by_callback = ga.execute()?;
    assert_eq!(by_callback.termination_reason, Termination::ExternalStop);
    assert!(by_callback.number_of_iterations <= 5);
    assert!(by_callback.objective_evaluations <= 100_000);

    // (c) Wall-clock timeout: a near-zero deadline fires at the first check.
    let mut ga = base();
    ga.options.max_evaluations = Some(100_000);
    ga.options.timeout = Some(Duration::from_nanos(1));
    let by_timeout = ga.execute()?;
    assert_eq!(by_timeout.termination_reason, Termination::Timeout);

    for (name, r) in [
        ("requested_cost = 0.5", &by_cost),
        ("exit callback (5 checks)", &by_callback),
        ("timeout = 1 ns", &by_timeout),
    ] {
        println!(
            "{name:<26} -> {:?} after {} evaluations, {} generations, warnings {:?}",
            r.termination_reason, r.objective_evaluations, r.number_of_iterations, r.warnings
        );
    }
    Ok(())
}
