//! Discrete control grids: transformer tap levels and generator voltage
//! set-points, as in optimal reactive power dispatch (ORPD).
//!
//! In ORPD every control lives on a nested value grid of R positions (tap
//! ratios in [0.9, 1.1], generator voltage set-points within the bus voltage
//! limits); a continuous solver value is snapped to the nearest grid point
//! before each power-flow evaluation. GAdapt models the same contract with a
//! discrete `step` per variable: the effective domain is the nominal grid
//! `min + i * step`, exposed through `Variable::grid_len`, `grid_point`, and
//! `contains`.
//!
//! The objective below is a cheap deterministic stand-in for one
//! Newton-Raphson power flow (active losses in MW); the discrete search
//! mechanics are identical with a real ORPD objective.
//!
//! Run with: `cargo run --release --example orpd_tap_levels`
use gadapt::{ExitCriterion, Variable, GA};

/// Number of discrete positions per control (R = 33, as in the ORPD grids).
const LEVELS: usize = 33;

/// Grid step of a control spanning `[min, max]` with `LEVELS` positions.
fn step_of(min: f64, max: f64) -> f64 {
    (max - min) / (LEVELS - 1) as f64
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Two generator voltage set-points in [0.94, 1.06] p.u., three transformer
    // tap ratios in [0.9, 1.1]; every control on its own 33-level nominal grid.
    let vg = Variable::new(0.94, 1.06, Some(step_of(0.94, 1.06)))?;
    let tap = Variable::new(0.9, 1.1, Some(step_of(0.9, 1.1)))?;
    println!(
        "tap grid: {} points, first {:?}, last {:?}",
        tap.grid_len().unwrap(),
        tap.grid_point(0),
        tap.grid_point(LEVELS - 1)
    );
    assert_eq!(vg.grid_len(), Some(LEVELS));
    assert_eq!(tap.grid_len(), Some(LEVELS));

    let mut ga = GA::new(|xs| {
        // Stand-in for active power losses (MW): quadratic in each control's
        // deviation from its loss-minimizing set-point, plus a coupling term
        // between the voltage and tap controls.
        let mut loss = 3.0;
        for &v in &xs[..2] {
            loss += 8.0 * (v - 1.01).powi(2);
        }
        for &t in &xs[2..] {
            loss += 5.0 * (t - 1.02).powi(2);
        }
        let v_sum: f64 = xs[..2].iter().sum();
        let t_sum: f64 = xs[2..].iter().sum();
        loss + 0.5 * (v_sum - t_sum).powi(2)
    });
    ga.add(0.94, 1.06, Some(step_of(0.94, 1.06)))?;
    ga.add(0.94, 1.06, Some(step_of(0.94, 1.06)))?;
    for _ in 0..3 {
        ga.add(0.9, 1.1, Some(step_of(0.9, 1.1)))?;
    }
    ga.options.seed = 20261128;
    ga.options.exit_criterion = ExitCriterion::Generations;
    ga.options.number_of_generations = Some(80);
    ga.options.max_evaluations = Some(3_000);
    let result = ga.execute()?;

    println!("best losses (MW): {:?}", result.best_objective);
    println!("best point:       {:?}", result.result_values);

    // Every returned control must lie exactly on its nominal grid; report the
    // grid level (tap position) of each coordinate.
    let variables = [vg, vg, tap, tap, tap];
    let mut space = 1_usize;
    for (i, (&x, var)) in result
        .result_values
        .iter()
        .zip(variables.iter())
        .enumerate()
    {
        let count = var.grid_len().unwrap();
        space *= count;
        let level = (0..count)
            .min_by(|&a, &b| {
                (var.grid_point(a).unwrap() - x)
                    .abs()
                    .partial_cmp(&(var.grid_point(b).unwrap() - x).abs())
                    .unwrap()
            })
            .unwrap();
        println!(
            "x[{i}] = {x}  on-grid: {}  level {level}/{}",
            var.contains(x),
            count - 1
        );
        assert!(var.contains(x), "control {i} must be a nominal grid point");
    }
    println!("full discrete space: {space} points (33^5)");
    println!("evaluations:      {}", result.objective_evaluations);
    println!("stopped because:  {:?}", result.termination_reason);
    assert!(result.objective_evaluations <= 3_000);
    Ok(())
}
