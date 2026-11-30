//! Randomized equivalence test of the opt-in parallel batch path.
//!
//! `Options::evaluation_threads` promises a bit-identical `RunResult` for any
//! thread count (deterministic objective, no `timeout`). This file draws a few
//! hundred pseudo-random configurations from the space where the batch path is
//! active (shared objective, `MutationOperatorPolicy::Legacy`, no
//! `acceptable_cost`) and compares 2 and 4 threads with the sequential flow of
//! the same shared objective. The generator is weighted toward duplicate-heavy
//! runs — evaluation cache on, coarse discrete grids, plateau objectives, no
//! mutation, small budgets that end inside a generation — because duplicates at
//! the budget boundary are where the batch accounting differs from the
//! sequential one. Own splitmix64 PRNG, fixed seeds, no new dependencies, and
//! libm-free objectives.
use gadapt::{
    Crossover, ExitCriterion, FinalReevaluation, FinalReevaluationSamples, Options,
    ParentSelection, PopulationMutationRate, RunResult, GA,
};
use std::sync::atomic::{AtomicUsize, Ordering};

struct SplitMix64(u64);
impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next_u64() % 100 < percent
    }
}

fn pick<T: Copy>(rng: &mut SplitMix64, items: &[T]) -> T {
    items[rng.below(items.len())]
}

fn objective(kind: usize, xs: &[f64]) -> f64 {
    match kind {
        0 => xs.iter().map(|x| (x - 0.3) * (x - 0.3)).sum(),
        1 => xs.iter().map(|x| (x * 2.0).floor().abs()).sum(),
        _ => xs.iter().map(|x| (x - 0.5).abs()).sum::<f64>() + 1.0,
    }
}

struct Config {
    kind: usize,
    dims: usize,
    step: Option<f64>,
    options: Options,
}

fn random_config(case: u64) -> Config {
    let mut r = SplitMix64(0xA5A5_0000 ^ case.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut o = Options {
        timeout: None,
        seed: r.next_u64() % 100_000,
        population_size: pick(&mut r, &[4, 7, 8, 16, 32]),
        keep_elitism_percentage: pick(&mut r, &[25.0, 50.0, 75.0, 90.0]),
        crossover: pick(
            &mut r,
            &[
                Crossover::Uniform,
                Crossover::Blending,
                Crossover::Differential,
            ],
        ),
        parent_selection: pick(
            &mut r,
            &[
                ParentSelection::TopToBottom,
                ParentSelection::Random,
                ParentSelection::Roulette,
            ],
        ),
        population_mutation_fraction: pick(&mut r, &[0.0, 0.0, 0.1, 0.6]),
        cache_evaluations: r.chance(80),
        ensure_unique_individuals: r.chance(15),
        ..Options::default()
    };
    if r.chance(30) {
        o.population_mutation_rates = vec![PopulationMutationRate::Strict];
    }
    let keep = {
        let abandoned =
            (o.population_size as f64 * (1.0 - o.keep_elitism_percentage / 100.0)).round();
        o.population_size - abandoned as usize
    };
    o.immigration_number = pick(&mut r, &[0, 0, 1, 3]).min(keep.saturating_sub(1));
    o.exit_criterion = pick(
        &mut r,
        &[
            ExitCriterion::Evaluations,
            ExitCriterion::Generations,
            ExitCriterion::AverageCost,
        ],
    );
    let budget = o.population_size + pick(&mut r, &[0, 1, 3, 5, 9, 17, 40, 150]);
    o.max_evaluations = Some(budget);
    o.probe_cost_function = r.chance(70);
    if r.chance(15) && budget >= 40 {
        o.final_reevaluation = Some(FinalReevaluation {
            reserve_fraction: 0.25,
            top_k: 2,
            samples: FinalReevaluationSamples::SplitReserve,
        });
    }
    Config {
        kind: r.below(3),
        dims: pick(&mut r, &[1, 2, 3]),
        step: pick(&mut r, &[None, None, Some(0.5), Some(1.0)]),
        options: o,
    }
}

type Fingerprint = (Vec<u64>, Option<u64>, usize, usize, usize, usize, String);

fn fingerprint(r: &RunResult) -> Fingerprint {
    (
        r.result_values.iter().map(|x| x.to_bits()).collect(),
        r.best_objective.map(f64::to_bits),
        r.objective_evaluations,
        r.cached_objective_requests,
        r.number_of_iterations,
        r.valid_objective_evaluations,
        format!("{:?}", r.termination_reason),
    )
}

fn run(cfg: &Config, threads: Option<usize>) -> (Fingerprint, usize) {
    let calls = AtomicUsize::new(0);
    let kind = cfg.kind;
    let mut ga = GA::new_shared(|xs: &[f64]| {
        calls.fetch_add(1, Ordering::SeqCst);
        objective(kind, xs)
    });
    for _ in 0..cfg.dims {
        ga.add(-2.0, 2.0, cfg.step).unwrap();
    }
    ga.options = cfg.options.clone();
    ga.options.evaluation_threads = threads;
    let result = ga.execute().expect("generated configurations are valid");
    let fp = fingerprint(&result);
    (fp, calls.load(Ordering::SeqCst))
}

/// Generator cases that produced a different batch result before the fix of
/// provisional duplicate charges at the budget boundary (found by running this
/// generator over 20,000 cases against the old code); kept so the regression is
/// caught deterministically.
const KNOWN_BOUNDARY_CASES: [u64; 10] =
    [351, 1292, 2240, 2427, 2821, 3288, 3890, 14981, 15051, 15701];

#[test]
fn random_configurations_are_bit_identical_for_every_thread_count() {
    // `GADAPT_PARALLEL_FUZZ_CASES` widens the random part for local soak runs.
    let n: u64 = std::env::var("GADAPT_PARALLEL_FUZZ_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let mut cached_runs = 0;
    for case in (0..n).chain(KNOWN_BOUNDARY_CASES) {
        let cfg = random_config(case);
        let (reference, ref_calls) = run(&cfg, None);
        if reference.3 > 0 {
            cached_runs += 1;
        }
        assert!(ref_calls <= cfg.options.max_evaluations.unwrap());
        for threads in [Some(2), Some(4)] {
            let (fp, calls) = run(&cfg, threads);
            assert_eq!(fp, reference, "case {case}, threads {threads:?}");
            assert_eq!(calls, ref_calls, "case {case}, threads {threads:?}");
        }
    }
    assert!(
        cached_runs > 30,
        "the generator must produce cache hits ({cached_runs})"
    );
}
