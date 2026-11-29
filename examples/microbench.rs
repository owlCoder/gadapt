//! Local throughput measurement with a deterministic, cheap Rust objective.
//!
//! Run with: `cargo run --release --example microbench`
//!
//! Optional arguments: `cargo run --release --example microbench -- <reps> [--raw]`.
//! `<reps>` (default `7`) is the number of timed repetitions per workload and seed —
//! the median time is reported — and `--raw` prints one CSV row per repetition with
//! the individual elapsed time instead. The `checksum` column is identical across
//! repetitions and profiles: it fingerprints the deterministic result, not the timing.
use gadapt::{ExitCriterion, GA};
use std::hint::black_box;
use std::time::Instant;

const EVALUATIONS: usize = 12_288;
const SEEDS: [u64; 6] = [11, 29, 47, 63, 87, 109];

fn sample<const TRACE: bool>(step: Option<f64>, seed: u64) -> (u128, u64, u64) {
    let mut transcript = 0xcbf2_9ce4_8422_2325_u64;
    let mut ga = GA::new(|values| {
        let cost: f64 = black_box(values).iter().map(|x| (x - 0.125).powi(2)).sum();
        if TRACE {
            for value in values.iter().copied().chain(std::iter::once(cost)) {
                transcript = transcript.rotate_left(7) ^ value.to_bits();
                transcript = transcript.wrapping_mul(0x100_0000_01b3);
            }
        }
        cost
    });
    for _ in 0..10 {
        ga.add(-4.0, 4.0, step).unwrap();
    }
    ga.options.seed = seed;
    ga.options.exit_criterion = ExitCriterion::Generations;
    ga.options.number_of_generations = Some(EVALUATIONS);
    ga.options.max_evaluations = Some(EVALUATIONS);
    ga.options.auto_unique_for_discrete = false;
    ga.options.probe_cost_function = false;
    let start = Instant::now();
    let result = ga.execute().unwrap();
    let elapsed = start.elapsed().as_nanos();
    assert_eq!(result.objective_evaluations, EVALUATIONS);
    assert_eq!(result.invalid_objective_evaluations, 0);
    let checksum = result
        .result_values
        .iter()
        .chain(&result.min_cost_per_generation)
        .fold(0_u64, |value, x| value.rotate_left(7) ^ x.to_bits());
    drop(ga);
    (elapsed, checksum, transcript)
}

fn main() {
    let repetitions = std::env::args().nth(1).map_or(7, |n| {
        n.parse::<usize>().expect("positive repetition count")
    });
    assert!(repetitions > 0);
    let raw = std::env::args().nth(2).is_some_and(|arg| {
        assert_eq!(arg, "--raw", "optional second argument is --raw");
        true
    });
    assert!(std::env::args().nth(3).is_none(), "too many arguments");
    if raw {
        println!("workload,seed,rep,evaluations,elapsed_ns,checksum,transcript_checksum");
    } else {
        println!("workload,seed,evaluations,median_ns,checksum");
    }
    for (name, step) in [
        ("continuous", None),
        ("dyadic", Some(0.125)),
        ("decimal", Some(0.1)),
    ] {
        for seed in SEEDS {
            let (_, expected, transcript) = sample::<true>(step, seed);
            let mut times: Vec<_> = (0..repetitions)
                .map(|_| {
                    let (time, checksum, _) = sample::<false>(step, seed);
                    assert_eq!(checksum, expected);
                    time
                })
                .collect();
            if raw {
                for (rep, time) in times.into_iter().enumerate() {
                    println!("{name},{seed},{rep},{EVALUATIONS},{time},{expected:016x},{transcript:016x}");
                }
            } else {
                times.sort_unstable();
                println!(
                    "{name},{seed},{EVALUATIONS},{},{expected:016x}",
                    times[repetitions / 2]
                );
            }
        }
    }
}
