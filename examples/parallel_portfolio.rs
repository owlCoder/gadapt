//! Opt-in parallel (batch) evaluation inside the portfolio:
//! `run_portfolio_shared` with `PortfolioParams::evaluation_threads`.
//!
//! Run with: `cargo run --release --example parallel_portfolio`
//!
//! The objective sleeps 1 ms per call (a stand-in for an ms-scale industrial
//! simulation). The same portfolio run is executed once with the default
//! sequential flow (`evaluation_threads = None`, one thread) and once with
//! `evaluation_threads = Some(4)` over a shared (`Fn + Sync`) objective; the
//! example prints both wall-clock times and the measured speedup, and asserts
//! that the two runs return the bit-identical `PortfolioResult` (same
//! evaluations, same arm split, same best point, same best trace). Only the
//! CMA arm is batched (each pending generation on up to 4 scoped threads, plus
//! the final re-evaluation when enabled); the GA arm keeps its sequential
//! one-point-per-message channel.
use gadapt::{run_portfolio_shared, Options, PortfolioParams, PortfolioResult, Variable};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Simulated expensive objective: about 1 ms per call plus a cheap Rosenbrock.
fn expensive_objective(x: &[f64]) -> f64 {
    std::thread::sleep(Duration::from_millis(1));
    (0..x.len() - 1)
        .map(|i| 100.0 * (x[i + 1] - x[i] * x[i]).powi(2) + (1.0 - x[i]).powi(2))
        .sum()
}

fn run(threads: Option<usize>) -> (Duration, PortfolioResult, usize) {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let objective = move |x: &[f64]| {
        c.fetch_add(1, Ordering::Relaxed);
        expensive_objective(x)
    };
    let vars: Vec<Variable> = (0..5)
        .map(|_| Variable::new(0.0, 1.0, None).unwrap())
        .collect();
    let params = PortfolioParams {
        seed: 7,
        max_evaluations: 1_024,
        ga_options: Options {
            population_size: 16,
            timeout: None,
            ..Options::default()
        },
        chunk: 64,
        warm: 32,
        // with the progress-rate heuristic the CMA arm leads on this task and
        // receives the large majority of the calls, so the batch path dominates
        progress_rate: true,
        evaluation_threads: threads,
        ..PortfolioParams::default()
    };
    let start = Instant::now();
    let result = run_portfolio_shared(&objective, &vars, &params).expect("run must succeed");
    (start.elapsed(), result, calls.load(Ordering::Relaxed))
}

fn bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|v| v.to_bits()).collect()
}

fn main() {
    println!("opt-in parallel portfolio evaluation: 1 ms objective (Rosenbrock, d = 5), budget = 1024 calls, seed = 7");
    println!("scheduler: chunk = 64, warm = 32, progress_rate = true (the CMA arm leads and takes most calls)");
    let (t1, r1, c1) = run(None);
    let (t4, r4, c4) = run(Some(4));

    println!("threads | wall time | objective calls | GA calls | CMA calls | best objective");
    println!(
        "      1 | {:>9.3?} | {:>15} | {:>8} | {:>9} | {:.12}",
        t1, c1, r1.ga_calls, r1.cma_calls, r1.best
    );
    println!(
        "      4 | {:>9.3?} | {:>15} | {:>8} | {:>9} | {:.12}",
        t4, c4, r4.ga_calls, r4.cma_calls, r4.best
    );
    let speedup = t1.as_secs_f64() / t4.as_secs_f64();
    println!("measured speedup with 4 threads: {speedup:.2}x");
    println!(
        "evaluation_threads_used: 1 thread -> {}, 4 threads -> {}",
        r1.evaluation_threads_used, r4.evaluation_threads_used
    );

    // Proof that the parallel run returns exactly the same result.
    assert_eq!(c1, c4, "physical call count must be identical");
    assert_eq!(r1.evaluations, r4.evaluations);
    assert_eq!(r1.ga_calls, r4.ga_calls, "same GA arm split");
    assert_eq!(r1.cma_calls, r4.cma_calls, "same CMA arm split");
    assert_eq!(r1.best.to_bits(), r4.best.to_bits());
    assert_eq!(
        r1.best_point.as_ref().map(|p| bits(p)),
        r4.best_point.as_ref().map(|p| bits(p))
    );
    assert_eq!(
        r1.best_trace
            .iter()
            .map(|(n, f)| (*n, f.to_bits()))
            .collect::<Vec<_>>(),
        r4.best_trace
            .iter()
            .map(|(n, f)| (*n, f.to_bits()))
            .collect::<Vec<_>>()
    );
    assert_eq!(r4.evaluation_threads_used, 4);
    println!(
        "result check: evaluations, arm split, best point, best value and trace are bit-identical"
    );
}
