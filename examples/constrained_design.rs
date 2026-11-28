//! Constrained design with the constraint-handling API.
//!
//! `GA::constrained` takes an objective returning `(objective, violation)` —
//! the violation is nonnegative and zero exactly when the candidate is
//! feasible — and ranks with `ConstraintMethod::FeasibilityRules` (a feasible
//! candidate always ranks before an infeasible one, violations break ties
//! among infeasible ones). The same objective can be ranked by a penalty
//! instead: build the run with `GA::try_new` returning `Fitness::Constrained`
//! and set `Options::constraint_handling` to `ConstraintMethod::Penalty` with
//! a weight in `Options::constraint_penalty_weight`.
//!
//! Problem: minimize `(x - 2)^2 + (y - 2)^2` on `[-5, 5]^2` subject to
//! `x + y <= 2`. The constrained optimum lies on the boundary at `(1, 1)`
//! with cost `2`.
//!
//! Run with: `cargo run --release --example constrained_design`
use gadapt::{ConstraintMethod, ExitCriterion, Fitness, RunResult, GA};

/// Shared problem: objective and aggregate violation (0.0 exactly when feasible).
fn evaluate(xs: &[f64]) -> (f64, f64) {
    let objective = (xs[0] - 2.0).powi(2) + (xs[1] - 2.0).powi(2);
    let violation = (xs[0] + xs[1] - 2.0).max(0.0);
    (objective, violation)
}

/// Problem dimensions, seed, and an exact evaluation budget for both runs.
fn configure(ga: &mut GA<'_>) {
    ga.add(-5.0, 5.0, None).unwrap();
    ga.add(-5.0, 5.0, None).unwrap();
    ga.options.seed = 20261128;
    ga.options.exit_criterion = ExitCriterion::Generations;
    ga.options.number_of_generations = Some(60);
    ga.options.max_evaluations = Some(2_000);
}

fn report(name: &str, result: &RunResult) {
    println!("--- {name}");
    println!("best objective:  {:?}", result.best_objective);
    println!("best violation:  {:?}", result.best_violation);
    println!("feasible:        {}", result.feasible);
    println!("status:          {:?}", result.solution_status);
    println!("stopped because: {:?}", result.termination_reason);
    println!(
        "evaluations:     {} (budget 2000)",
        result.objective_evaluations
    );
    println!("best point:      {:?}", result.result_values);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Method 1: feasibility rules (the default chosen by `GA::constrained`).
    let mut ga = GA::constrained(evaluate);
    configure(&mut ga);
    let rules = ga.execute()?;

    // Method 2: penalty ranking over the same (objective, violation) pair,
    // built explicitly through the fallible-objective API.
    let mut ga = GA::try_new(|xs| {
        let (objective, violation) = evaluate(xs);
        Ok(Fitness::Constrained {
            objective,
            violation,
        })
    });
    configure(&mut ga);
    ga.options.constraint_handling = Some(ConstraintMethod::Penalty);
    ga.options.constraint_penalty_weight = 1_000.0;
    let penalty = ga.execute()?;

    report("feasibility rules", &rules);
    report("penalty (weight 1000)", &penalty);

    // Feasibility rules must return a feasible best candidate within budget.
    assert!(rules.feasible);
    assert_eq!(rules.best_violation, Some(0.0));
    assert!(rules.objective_evaluations <= 2_000);
    assert!(penalty.objective_evaluations <= 2_000);
    Ok(())
}
