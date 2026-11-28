//! Opt-in parallel (batch) evaluation of an expensive objective.
//!
//! Run with: `cargo run --release --example parallel_objective`
//!
//! The objective sleeps 1 ms per call (a stand-in for an ms-scale industrial
//! simulation). The same run is executed once with the default sequential
//! flow (`evaluation_threads = None`, one thread) and once with
//! `evaluation_threads = Some(4)` over a `GA::new_shared` objective; the
//! example prints both wall-clock times and the measured speedup, and
//! asserts that the two runs return the bit-identical result (same best
//! point, same best objective, same evaluation count and history).
use gadapt::{ExitCriterion, RunResult, GA};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Simulated expensive objective: about 1 ms per call plus a cheap sphere.
fn expensive_objective(xs: &[f64]) -> f64 {
    std::thread::sleep(Duration::from_millis(1));
    xs.iter().map(|x| (x - 0.3).powi(2)).sum()
}

fn run(threads: Option<usize>) -> (Duration, RunResult, usize) {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_in_objective = Arc::clone(&calls);
    let mut ga = GA::new_shared(move |xs: &[f64]| {
        calls_in_objective.fetch_add(1, Ordering::Relaxed);
        expensive_objective(xs)
    });
    for _ in 0..10 {
        ga.add(-5.0, 5.0, None).unwrap();
    }
    ga.options.population_size = 32;
    ga.options.exit_criterion = ExitCriterion::Generations;
    ga.options.number_of_generations = Some(1_000_000);
    ga.options.max_evaluations = Some(1_024); // the budget binds before the generation limit
    ga.options.timeout = None;
    ga.options.seed = 7;
    ga.options.evaluation_threads = threads;
    let start = Instant::now();
    let result = ga.execute().expect("run must succeed");
    (start.elapsed(), result, calls.load(Ordering::Relaxed))
}

fn bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|v| v.to_bits()).collect()
}

fn main() {
    println!("opt-in parallel evaluation: 1 ms objective, budget = 1024 calls, seed = 7");
    let (t1, r1, c1) = run(None);
    let (t4, r4, c4) = run(Some(4));

    println!("threads | wall time | objective calls | best objective");
    println!(
        "      1 | {:>9.3?} | {:>15} | {:.12}",
        t1,
        r1.objective_evaluations,
        r1.best_objective.unwrap()
    );
    println!(
        "      4 | {:>9.3?} | {:>15} | {:.12}",
        t4,
        r4.objective_evaluations,
        r4.best_objective.unwrap()
    );
    let speedup = t1.as_secs_f64() / t4.as_secs_f64();
    println!("measured speedup with 4 threads: {speedup:.2}x");

    // Proof that the parallel run returns exactly the same result.
    assert_eq!(c1, c4, "physical call count must be identical");
    assert_eq!(r1.objective_evaluations, r4.objective_evaluations);
    assert_eq!(bits(&r1.result_values), bits(&r4.result_values));
    assert_eq!(
        r1.best_objective.map(|v| v.to_bits()),
        r4.best_objective.map(|v| v.to_bits())
    );
    assert_eq!(
        r1.min_cost_per_generation.len(),
        r4.min_cost_per_generation.len()
    );
    assert_eq!(
        bits(&r1.min_cost_per_generation),
        bits(&r4.min_cost_per_generation)
    );
    assert_eq!(
        r1.number_of_evaluations_per_generation,
        r4.number_of_evaluations_per_generation
    );
    println!("result check: best point, best objective, call count and history are bit-identical");
}
