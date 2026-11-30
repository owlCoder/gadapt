//! Seeded call-sequence trace regression for the opt-in mutation-mixture and diversity options
//! (`mixed_random_share`, `cost_diversity_metric`, `gene_count_bound`,
//! `columnar_selection_random`).
//!
//! Hashes the full sequence of objective calls (x vectors + results) plus
//! the run summary for a fixed set of tasks. The expected constants were
//! recorded on 26 Nov 2026, before any of these options was added (the commit
//! `a62bc94` named in the test predates this repository's published history);
//! the default `Options` flow must stay bit-identical.
//!
//! Set `GADAPT_V2_TRACE_RECORD=1` to print the hashes instead of asserting.

use crate::{
    DiversityMetric, ExitCriterion, GAError, GeneCountBound, GeneMutationRate,
    GeneMutationSelection, Mutation, OffspringMutationSelection, Options, PopulationMutationRate,
    GA,
};

struct Fnv(u64);
impl Fnv {
    fn new() -> Self {
        Self(0xcbf29ce484222325)
    }
    fn byte(&mut self, b: u8) {
        self.0 ^= b as u64;
        self.0 = self.0.wrapping_mul(0x100000001b3);
    }
    fn u64(&mut self, v: u64) {
        for b in v.to_le_bytes() {
            self.byte(b);
        }
    }
    fn f64(&mut self, v: f64) {
        self.u64(v.to_bits());
    }
}

fn objective(kind: u8, xs: &[f64]) -> f64 {
    match kind {
        0 => xs.iter().map(|x| x * x).sum(),
        1 => {
            let d = xs.len() as f64;
            d * 10.0
                + xs.iter()
                    .map(|x| x * x - 10.0 * (2.0 * std::f64::consts::PI * x).cos())
                    .sum::<f64>()
        }
        2 => xs
            .windows(2)
            .map(|w| {
                let t = 1.0 - w[0];
                let u = w[1] - w[0] * w[0];
                100.0 * u * u + t * t
            })
            .sum(),
        _ => {
            xs.iter()
                .enumerate()
                .map(|(i, x)| {
                    let d = x - i as f64;
                    d * d
                })
                .sum::<f64>()
                + 7.0
        }
    }
}

fn reference_style(seed: u64, budget: usize) -> Options {
    Options {
        population_size: 64,
        population_mutation_rates: vec![
            PopulationMutationRate::Random,
            PopulationMutationRate::ColumnarDiversity,
            PopulationMutationRate::CostDiversity,
        ],
        offspring_mutation_selection: OffspringMutationSelection::Mixed,
        gene_mutation_rate: GeneMutationRate::Mixed,
        gene_mutation_selection: GeneMutationSelection::Mixed,
        mutation_operators: Some(vec![
            Mutation::Random,
            Mutation::Normal,
            Mutation::CostDiversityNormal,
        ]),
        population_mutation_fraction: 0.6,
        decision_variable_mutation_fraction: 0.6,
        keep_elitism_percentage: 50.0,
        crossover_probability: 0.5,
        immigration_number: 0,
        ensure_unique_individuals: false,
        exit_criterion: ExitCriterion::Generations,
        number_of_generations: Some(1_000_000 - 1),
        timeout: None,
        max_evaluations: Some(budget),
        seed,
        ..Options::default()
    }
}

struct Task {
    name: &'static str,
    kind: u8,
    dims: usize,
    step: Option<f64>,
    seed: u64,
    budget: usize,
    reference: bool,
}

fn tasks() -> Vec<Task> {
    vec![
        Task {
            name: "sphere_d2_default",
            kind: 0,
            dims: 2,
            step: None,
            seed: 7,
            budget: 600,
            reference: false,
        },
        Task {
            name: "rastrigin_d5_default",
            kind: 1,
            dims: 5,
            step: None,
            seed: 13,
            budget: 900,
            reference: false,
        },
        Task {
            name: "rosenbrock_d3_discrete_default",
            kind: 2,
            dims: 3,
            step: Some(0.25),
            seed: 29,
            budget: 700,
            reference: false,
        },
        Task {
            name: "shifted_sphere_d10_reference_mix",
            kind: 3,
            dims: 10,
            step: None,
            seed: 42,
            budget: 1600,
            reference: true,
        },
        Task {
            name: "sphere_d20_default",
            kind: 0,
            dims: 20,
            step: None,
            seed: 99,
            budget: 1200,
            reference: false,
        },
    ]
}

fn run_trace(task: &Task) -> (u64, usize, usize) {
    let mut hash = Fnv::new();
    let result = {
        let mut ga = GA::new(|xs: &[f64]| {
            let y = objective(task.kind, xs);
            for &x in xs {
                hash.f64(x);
            }
            hash.f64(y);
            y
        });
        for _ in 0..task.dims {
            ga.add(-5.12, 5.12, task.step).unwrap();
        }
        let mut options = if task.reference {
            reference_style(task.seed, task.budget)
        } else {
            Options {
                timeout: None,
                max_evaluations: Some(task.budget),
                seed: task.seed,
                ..Options::default()
            }
        };
        options.max_evaluations = Some(task.budget);
        ga.options = options;
        ga.execute().unwrap()
    };
    hash.u64(result.objective_evaluations as u64);
    hash.u64(result.valid_objective_evaluations as u64);
    hash.u64(result.number_of_iterations as u64);
    match result.best_objective {
        Some(b) => hash.f64(b),
        None => hash.u64(0x7ff8_0000_0000_0001),
    }
    for &v in &result.result_values {
        hash.f64(v);
    }
    (
        hash.0,
        result.objective_evaluations,
        result.valid_objective_evaluations,
    )
}

#[test]
// The expected hashes were recorded with glibc's libm (Linux). macOS and Windows libm can
// differ from glibc in the last bit of ln/cos/exp, so the bit-level trace is only a
// contract on Linux (CI ubuntu-latest).
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "bit-level trace hashes are recorded with glibc libm"
)]
fn v2_default_call_trace_hashes_match_base_commit_a62bc94() {
    // Expected values recorded with GADAPT_V2_TRACE_RECORD=1 on the base
    // commit a62bc94 (26 Nov 2026, before this repository's published history),
    // before any mutation-mixture option was added (only this test file
    // existed; no library behavior was changed).
    let expected: [(&str, u64, usize); 5] = [
        ("sphere_d2_default", 0x3aab50c9c25cba0f, 600),
        ("rastrigin_d5_default", 0xcb005fc617f9b83b, 900),
        ("rosenbrock_d3_discrete_default", 0xc18471a6271bca7b, 338),
        ("shifted_sphere_d10_reference_mix", 0x19ff44886a73b15d, 1600),
        ("sphere_d20_default", 0x03f0560f83ef2b3f, 1200),
    ];
    let record = std::env::var("GADAPT_V2_TRACE_RECORD").is_ok();
    for (task, (name, want_hash, want_evals)) in tasks().iter().zip(expected.iter()) {
        let (hash, evals, _valid) = run_trace(task);
        if record {
            println!("V2TRACE {} {hash:016x} {evals}", task.name);
            continue;
        }
        assert_eq!(task.name, *name, "task table changed");
        assert_eq!(
            hash, *want_hash,
            "call-sequence hash drifted for {}",
            task.name
        );
        assert_eq!(
            evals, *want_evals,
            "evaluation count drifted for {}",
            task.name
        );
    }
}

/// Reference-style trace on the shifted sphere (d=10) with an opt-in override.
fn reference_trace(seed: u64, budget: usize, configure: impl FnOnce(&mut Options)) -> (u64, usize) {
    let mut hash = Fnv::new();
    let result = {
        let mut ga = GA::new(|xs: &[f64]| {
            let y = objective(3, xs);
            for &x in xs {
                hash.f64(x);
            }
            hash.f64(y);
            y
        });
        for _ in 0..10 {
            ga.add(-5.12, 5.12, None).unwrap();
        }
        let mut options = reference_style(seed, budget);
        configure(&mut options);
        ga.options = options;
        ga.execute().unwrap()
    };
    hash.u64(result.objective_evaluations as u64);
    (hash.0, result.objective_evaluations)
}

#[test]
fn v2_opt_in_variants_execute_the_full_budget_and_diverge_from_default() {
    let budget = 800;
    let base = reference_trace(42, budget, |_| ());
    let rho0 = reference_trace(42, budget, |o| o.mixed_random_share = Some(0.0));
    let rho1 = reference_trace(42, budget, |o| o.mixed_random_share = Some(1.0));
    let logstd = reference_trace(42, budget, |o| {
        o.cost_diversity_metric = DiversityMetric::LogStd
    });
    let uncapped = reference_trace(42, budget, |o| {
        o.gene_count_bound = GeneCountBound::UncappedProportional
    });
    let both = reference_trace(42, budget, |o| {
        o.cost_diversity_metric = DiversityMetric::LogStd;
        o.gene_count_bound = GeneCountBound::UncappedProportional;
    });
    let colrand = reference_trace(42, budget, |o| o.columnar_selection_random = true);
    for (name, (hash, evals)) in [
        ("base", base),
        ("rho0", rho0),
        ("rho1", rho1),
        ("logstd", logstd),
        ("uncapped", uncapped),
        ("logstd+uncapped", both),
        ("columnar_selection_random", colrand),
    ] {
        assert_eq!(evals, budget, "{name} must spend the whole budget");
        if name != "base" {
            assert_ne!(hash, base.0, "{name} must change the call trace");
        }
    }
    assert_ne!(rho0.0, rho1.0);
}

#[test]
fn v2_invalid_mixed_random_share_is_rejected_before_any_call() {
    let mut calls = 0usize;
    let err = {
        let mut ga = GA::new(|xs: &[f64]| {
            calls += 1;
            xs[0] * xs[0]
        });
        ga.add(-1.0, 1.0, None).unwrap();
        ga.options.mixed_random_share = Some(2.0);
        ga.execute().unwrap_err()
    };
    assert!(matches!(err, GAError::Configuration(_)), "{err:?}");
    assert_eq!(calls, 0);
}
