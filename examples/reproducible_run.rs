//! Reproducibility: the same seed reproduces the same run, and the
//! configuration is what you log.
//!
//! For a fixed `Options::seed` and a deterministic objective, `GA::execute`
//! produces the same sequence of objective calls and the same `RunResult`
//! (integer RNG draws are platform-independent). Two caveats from the crate
//! docs: a wall-clock `Options::timeout` is inherently non-deterministic, so
//! reproducible runs set it to `None`; and no claim is made that the stream
//! matches Python's `random`/NumPy.
//!
//! Logging the configuration: `Options` implements `Debug`, so `format!("{:?}",
//! options)` is a complete dump; in practice you record the fields that define
//! the run (as in `config_record` below) plus `RunResult::seed`, and a
//! fingerprint of the outcome for quick comparison in log files.
//!
//! Run with: `cargo run --release --example reproducible_run`
use gadapt::{ExitCriterion, Options, RunResult, GA};
use std::f64::consts::PI;

/// 4-D Rastrigin on [-5.12, 5.12]^4 with a fixed seed and no wall-clock timeout.
fn build(seed: u64) -> GA<'static> {
    let mut ga = GA::new(|xs: &[f64]| {
        10.0 * xs.len() as f64
            + xs.iter()
                .map(|v| v * v - 10.0 * (2.0 * PI * v).cos())
                .sum::<f64>()
    });
    for _ in 0..4 {
        ga.add(-5.12, 5.12, None).unwrap();
    }
    ga.options.seed = seed;
    ga.options.exit_criterion = ExitCriterion::Generations;
    ga.options.number_of_generations = Some(40);
    ga.options.max_evaluations = Some(2_000);
    ga.options.timeout = None; // a wall-clock timeout would break bit-reproducibility
    ga
}

/// FNV-1a fingerprint over the bits of a result, for log files.
fn fingerprint(result: &RunResult) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut mix = |bits: u64| {
        hash ^= bits;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    };
    mix(result.seed);
    mix(result.objective_evaluations as u64);
    if let Some(best) = result.best_objective {
        mix(best.to_bits());
    }
    for v in &result.result_values {
        mix(v.to_bits());
    }
    for c in &result.min_cost_per_generation {
        mix(c.to_bits());
    }
    hash
}

/// One-line record of the run-defining configuration.
fn config_record(options: &Options) -> String {
    format!(
        "seed={} pop={} generations={:?} max_evaluations={:?} timeout={:?} exit={:?} mutation={:?}",
        options.seed,
        options.population_size,
        options.number_of_generations,
        options.max_evaluations,
        options.timeout,
        options.exit_criterion,
        options.mutation,
    )
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let options = build(20261128).options.clone();
    println!("config: {}", config_record(&options));
    println!(
        "full Options Debug dump available ({} bytes) via format!(\"{{:?}}\", options)",
        format!("{options:?}").len()
    );

    let mut ga1 = build(20261128);
    let r1 = ga1.execute()?;
    let mut ga2 = build(20261128);
    let r2 = ga2.execute()?;
    let mut ga3 = build(20261129);
    let r3 = ga3.execute()?;

    let same = r1.best_objective == r2.best_objective
        && r1
            .result_values
            .iter()
            .zip(&r2.result_values)
            .all(|(a, b)| a.to_bits() == b.to_bits())
        && r1
            .min_cost_per_generation
            .iter()
            .zip(&r2.min_cost_per_generation)
            .all(|(a, b)| a.to_bits() == b.to_bits());
    println!(
        "seed 20261128 run twice: identical = {same} (best {:?}, {} evaluations)",
        r1.best_objective, r1.objective_evaluations
    );
    println!("  run 1 fingerprint: {:016x}", fingerprint(&r1));
    println!("  run 2 fingerprint: {:016x}", fingerprint(&r2));
    println!(
        "seed 20261129 once: best {:?}, fingerprint {:016x}, identical to run 1: {}",
        r3.best_objective,
        fingerprint(&r3),
        fingerprint(&r3) == fingerprint(&r1)
    );

    assert!(same, "same seed must reproduce the same run");
    assert_eq!(r1.seed, 20261128);
    assert_eq!(r2.seed, 20261128);
    assert!(r1.objective_evaluations <= 2_000);
    Ok(())
}
