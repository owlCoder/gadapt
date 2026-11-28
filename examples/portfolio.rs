//! Opt-in stability portfolio on a rotated Rastrigin-like objective.
//!
//! `gadapt::run_portfolio` runs a GAdapt arm (with restarts) and an IPOP-CMA-ES
//! arm over **one exact budget** of real objective calls, interleaved by a chunk
//! scheduler. The parameters below are the complete stability preset
//! `pf:smin=0.4,chunk=400,lm=4` (including its reference GA options) via
//! `PortfolioParams::s1_preset`.
//!
//! Run with: `cargo run --example portfolio`
use gadapt::{run_portfolio, PortfolioParams, Rng, Variable};
use std::f64::consts::PI;

/// Deterministic orthogonal matrix (columns) via classical Gram-Schmidt on a seeded matrix.
fn rotation_matrix(d: usize, seed: u64) -> Vec<Vec<f64>> {
    let mut rng = Rng::new(seed);
    let mut cols: Vec<Vec<f64>> = (0..d)
        .map(|_| (0..d).map(|_| rng.normal()).collect())
        .collect();
    for i in 0..d {
        for j in 0..i {
            let (before, from_i) = cols.split_at_mut(i);
            let ci = &mut from_i[0];
            let cj = &before[j];
            let dot: f64 = ci.iter().zip(cj).map(|(a, b)| a * b).sum();
            for (a, b) in ci.iter_mut().zip(cj) {
                *a -= dot * b;
            }
        }
        let norm: f64 = cols[i].iter().map(|v| v * v).sum::<f64>().sqrt();
        for v in cols[i].iter_mut() {
            *v /= norm;
        }
    }
    cols
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let d = 10;
    let q = rotation_matrix(d, 20261122);

    // Rotated Rastrigin-like objective on [-5.12, 5.12]^d: f(x) = 10*d + sum_i (z_i^2 - 10 cos(2 pi z_i)), z = Q^T x.
    let mut objective = |x: &[f64]| {
        let mut f = 10.0 * d as f64;
        for qi in q.iter() {
            let z: f64 = qi.iter().zip(x).map(|(qij, xj)| qij * xj).sum();
            f += z * z - 10.0 * (2.0 * PI * z).cos();
        }
        f
    };

    let variables: Vec<Variable> = (0..d)
        .map(|_| Variable::new(-5.12, 5.12, None).unwrap())
        .collect();
    // Complete stability preset `pf:smin=0.4,chunk=400,lm=4` (scheduler + reference GA options).
    // Only the run-specific arguments (seed, exact budget) are given explicitly.
    let params = PortfolioParams::s1_preset(
        20261122, 12_000, // exact budget shared by both arms
    );

    let result = run_portfolio(&mut objective, &variables, &params)?;

    println!("best objective value: {:.6}", result.best);
    println!("best point: {:?}", result.best_point);
    println!("evaluations (exact budget): {}", result.evaluations);
    println!(
        "call split: GA {} calls ({} restarts), CMA {} calls ({} restarts)",
        result.ga_calls, result.ga_restarts, result.cma_calls, result.cma_restarts
    );
    println!("best-so-far improvements: {}", result.best_trace.len());
    Ok(())
}
