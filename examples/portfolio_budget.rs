//! Opt-in two-arm portfolio (GAdapt + IPOP-CMA-ES) under one exact budget.
//!
//! `run_portfolio` interleaves a GAdapt arm (with restarts) and an IPOP-CMA-ES
//! arm over a single shared budget of real objective calls
//! (`PortfolioParams::max_evaluations`); the split is reported in
//! `PortfolioResult::ga_calls` / `cma_calls`, and `ga_calls + cma_calls` always
//! equals the real number of calls made. Variables must be continuous and
//! bounded (`step == None`). `PortfolioParams::default()` uses a plain
//! `Options::default()` GA template; for the ready-made scheduler preset use
//! `PortfolioParams::s1_preset` (see `examples/portfolio.rs`).
//!
//! Run with: `cargo run --release --example portfolio_budget`
use gadapt::{run_portfolio, PortfolioParams, Variable};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let d = 5;
    // 5-D Rosenbrock on [-2, 2]^5.
    let mut objective = |x: &[f64]| {
        (0..d - 1)
            .map(|i| 100.0 * (x[i + 1] - x[i].powi(2)).powi(2) + (1.0 - x[i]).powi(2))
            .sum::<f64>()
    };
    let variables: Vec<Variable> = (0..d)
        .map(|_| Variable::new(-2.0, 2.0, None).unwrap())
        .collect();

    // Exact budget of real calls shared by both arms, calls per scheduling
    // slice, round-robin warm-up (the first 2*150 calls alternate arms), and
    // the minimum long-run share of calls for the trailing arm.
    let params = PortfolioParams {
        seed: 20261128,
        max_evaluations: 3_000,
        chunk: 100,
        warm: 150,
        share_min: 0.4,
        ..PortfolioParams::default()
    };

    let result = run_portfolio(&mut objective, &variables, &params)?;

    let ga_share = 100.0 * result.ga_calls as f64 / result.evaluations as f64;
    let cma_share = 100.0 * result.cma_calls as f64 / result.evaluations as f64;
    println!("budget:         {}", params.max_evaluations);
    println!(
        "real calls:     {} (GA {} + CMA-ES {})",
        result.evaluations, result.ga_calls, result.cma_calls
    );
    println!("arm shares:     GA {ga_share:.1}% / CMA-ES {cma_share:.1}%");
    println!(
        "restarts:       GA {}, CMA-ES {}",
        result.ga_restarts, result.cma_restarts
    );
    println!("best objective: {:.6}", result.best);
    println!("best point:     {:?}", result.best_point);
    println!("improvements:   {}", result.best_trace.len());

    assert!(result.evaluations <= params.max_evaluations);
    assert_eq!(result.ga_calls + result.cma_calls, result.evaluations);
    Ok(())
}
