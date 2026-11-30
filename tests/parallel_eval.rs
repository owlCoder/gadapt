//! Opt-in parallel (batch) evaluation: `Options::evaluation_threads` with the
//! shareable objective constructors `GA::new_shared` / `GA::try_new_shared`.
//!
//! Contract under test (parallel evaluation, phase 1):
//!
//! - same seed → bit-identical `RunResult` for `evaluation_threads` in
//!   {`None`, `Some(1)`, `Some(2)`, `Some(4)`, `Some(8)`}, on several
//!   objectives and with `final_reevaluation` enabled;
//! - the evaluation budget stays exact (a physical counter inside the
//!   objective), including when the last batch is cut by the budget;
//! - `Some(0)` is rejected before the first objective call;
//! - configurations where bit-identity is not guaranteed silently fall back
//!   to the sequential path (plain `GA::new`, `acceptable_cost`,
//!   non-`Legacy` operator policy);
//! - with `catch_objective_panics` a panic in a worker thread becomes the same
//!   `GAError::ObjectivePanic` as sequentially (the `evaluations` field then
//!   counts the whole batch — the one documented difference); without the
//!   opt-in the panic propagates out of `execute` unchanged.
//!
//! The objectives below use only arithmetic (no libm), so the tests are
//! platform-independent; the bit-identity comparisons happen inside one
//! process, so no frozen constants are involved.
use gadapt::{
    Crossover, ExitCriterion, FinalReevaluation, FinalReevaluationSamples, Fitness, GAError,
    MutationOperatorPolicy, Options, ParentSelection, RunResult, RunWarning, SolutionStatus,
    Termination, GA,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn sphere(xs: &[f64]) -> f64 {
    xs.iter().map(|x| x * x).sum()
}

fn rosenbrock(xs: &[f64]) -> f64 {
    (0..xs.len() - 1)
        .map(|i| 100.0 * (xs[i + 1] - xs[i] * xs[i]).powi(2) + (1.0 - xs[i]).powi(2))
        .sum()
}

fn elliptic(xs: &[f64]) -> f64 {
    xs.iter()
        .enumerate()
        .map(|(i, v)| (i + 1) as f64 * (v - 0.25 * i as f64).powi(2))
        .sum()
}

/// Bit-level fingerprint of everything that must be identical across thread
/// counts: the returned point, the best objective, the call counters, the
/// per-generation history, and the final re-evaluation report.
#[derive(Debug, PartialEq)]
struct Fingerprint {
    success: bool,
    warnings: Vec<RunWarning>,
    solution_status: SolutionStatus,
    termination: Termination,
    result_values: Vec<u64>,
    min_cost: Option<u64>,
    best_objective: Option<u64>,
    best_violation: Option<u64>,
    feasible: bool,
    acceptable: bool,
    iterations: usize,
    objective_evaluations: usize,
    valid: usize,
    invalid: usize,
    cached: usize,
    number_of_evaluations: usize,
    evals_per_generation: Vec<usize>,
    history: Vec<u64>,
    immigration_events: usize,
    duplicate_fallbacks: usize,
    invalid_population_resamples: usize,
    reliability_restarts: usize,
    credit_summary: String,
    reeval: Option<gadapt::FinalReevaluationReport>,
}

fn bits(v: &[f64]) -> Vec<u64> {
    v.iter().map(|x| x.to_bits()).collect()
}

fn fingerprint(r: &RunResult) -> Fingerprint {
    Fingerprint {
        success: r.success,
        warnings: r.warnings.clone(),
        solution_status: r.solution_status,
        termination: r.termination_reason,
        result_values: bits(&r.result_values),
        min_cost: r.min_cost.map(|v| v.to_bits()),
        best_objective: r.best_objective.map(|v| v.to_bits()),
        best_violation: r.best_violation.map(|v| v.to_bits()),
        feasible: r.feasible,
        acceptable: r.acceptable,
        iterations: r.number_of_iterations,
        objective_evaluations: r.objective_evaluations,
        valid: r.valid_objective_evaluations,
        invalid: r.invalid_objective_evaluations,
        cached: r.cached_objective_requests,
        number_of_evaluations: r.number_of_evaluations,
        evals_per_generation: r.number_of_evaluations_per_generation.clone(),
        history: bits(&r.min_cost_per_generation),
        immigration_events: r.immigration_events,
        duplicate_fallbacks: r.duplicate_fallbacks,
        invalid_population_resamples: r.invalid_population_resamples,
        reliability_restarts: r.reliability_restarts,
        credit_summary: format!("{:?}", r.operator_credit_summary),
        reeval: r.final_reevaluation.clone(),
    }
}

fn reeval_cfg() -> FinalReevaluation {
    FinalReevaluation {
        reserve_fraction: 0.25,
        top_k: 4,
        samples: FinalReevaluationSamples::SplitReserve,
    }
}

/// One test task: objective, domain, and the run configuration.
struct Task {
    name: &'static str,
    objective: fn(&[f64]) -> f64,
    dims: usize,
    step: Option<f64>,
    population_size: usize,
    budget: usize,
    generations: usize,
    immigration: usize,
    cache: bool,
    reeval: bool,
    seed: u64,
}

impl Task {
    fn run(&self, threads: Option<usize>) -> (Fingerprint, usize) {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in_obj = Arc::clone(&calls);
        let objective = self.objective;
        let mut ga = GA::new_shared(move |xs: &[f64]| {
            calls_in_obj.fetch_add(1, Ordering::SeqCst);
            objective(xs)
        });
        for _ in 0..self.dims {
            ga.add(-5.0, 5.0, self.step).unwrap();
        }
        ga.options.population_size = self.population_size;
        ga.options.exit_criterion = ExitCriterion::Generations;
        ga.options.number_of_generations = Some(self.generations);
        ga.options.max_evaluations = Some(self.budget);
        ga.options.timeout = None;
        ga.options.immigration_number = self.immigration;
        ga.options.cache_evaluations = self.cache;
        if self.reeval {
            ga.options.final_reevaluation = Some(reeval_cfg());
        }
        ga.options.seed = self.seed;
        ga.options.evaluation_threads = threads;
        let result = ga.execute().expect("run must succeed");
        (fingerprint(&result), calls.load(Ordering::SeqCst))
    }
}

const THREAD_COUNTS: [Option<usize>; 5] = [None, Some(1), Some(2), Some(4), Some(8)];

#[test]
fn same_seed_bit_identical_result_for_1_2_4_8_threads_with_final_reevaluation() {
    let tasks = [
        Task {
            name: "sphere",
            objective: sphere,
            dims: 3,
            step: None,
            population_size: 16,
            budget: 600,
            generations: 40,
            immigration: 0,
            cache: false,
            reeval: true,
            seed: 20261128,
        },
        Task {
            name: "rosenbrock",
            objective: rosenbrock,
            dims: 4,
            step: None,
            population_size: 12,
            budget: 500,
            generations: 60,
            immigration: 0,
            cache: false,
            reeval: true,
            seed: 20261128,
        },
        Task {
            name: "elliptic-discrete-cache",
            objective: elliptic,
            dims: 2,
            step: Some(2.0),
            population_size: 8,
            budget: 240,
            generations: 50,
            immigration: 0,
            cache: true,
            reeval: true,
            seed: 20261128,
        },
    ];
    for task in &tasks {
        let mut reference: Option<(Fingerprint, usize)> = None;
        for threads in THREAD_COUNTS {
            let got = task.run(threads);
            if let Some((ref_fp, ref_calls)) = &reference {
                assert_eq!(
                    &got.0, ref_fp,
                    "task {}: threads={threads:?} must be bit-identical to the default flow",
                    task.name
                );
                assert_eq!(
                    got.1, *ref_calls,
                    "task {}: physical call count must not depend on threads={threads:?}",
                    task.name
                );
            } else {
                let (fp, calls) = &got;
                assert_eq!(
                    fp.objective_evaluations, *calls,
                    "task {}: every physical call is charged (cache off or all-distinct)",
                    task.name
                );
                assert!(
                    fp.reeval.is_some(),
                    "task {}: re-evaluation report present",
                    task.name
                );
                reference = Some(got);
            }
        }
    }
}

#[test]
fn immigrants_are_batched_and_bit_identical() {
    // immigration_number > 0 exercises the immigrant batch site.
    let task = Task {
        name: "rosenbrock-immigration",
        objective: rosenbrock,
        dims: 3,
        step: None,
        population_size: 12,
        budget: 480,
        generations: 50,
        immigration: 3,
        cache: false,
        reeval: true,
        seed: 77,
    };
    let mut reference: Option<Fingerprint> = None;
    for threads in THREAD_COUNTS {
        let (fp, calls) = task.run(threads);
        assert!(
            fp.immigration_events > 0,
            "immigration must actually happen"
        );
        if let Some(ref_fp) = &reference {
            assert_eq!(
                &fp, ref_fp,
                "threads={threads:?} must match the default flow"
            );
        } else {
            reference = Some(fp);
        }
        assert_eq!(reference.as_ref().unwrap().objective_evaluations, calls);
    }
}

#[test]
fn budget_is_exact_when_the_last_batch_is_cut() {
    // An odd budget that cuts the last offspring batch mid-way: the physical
    // counter inside the objective must equal the charged count exactly.
    for budget in [137usize, 64, 33] {
        let task = Task {
            name: "sphere-budget-cut",
            objective: sphere,
            dims: 3,
            step: None,
            population_size: 8,
            budget,
            generations: 1_000,
            immigration: 0,
            cache: false,
            reeval: false,
            seed: 5,
        };
        let mut reference: Option<(Fingerprint, usize)> = None;
        for threads in THREAD_COUNTS {
            let (fp, calls) = task.run(threads);
            assert_eq!(fp.termination, Termination::EvaluationBudget);
            assert_eq!(
                fp.objective_evaluations, budget,
                "budget {budget}, threads={threads:?}"
            );
            assert_eq!(
                calls, budget,
                "physical calls must equal the budget (threads={threads:?})"
            );
            if let Some((ref_fp, ref_calls)) = &reference {
                assert_eq!(
                    &fp, ref_fp,
                    "budget {budget}: threads={threads:?} bit-identical"
                );
                assert_eq!(calls, *ref_calls);
            } else {
                reference = Some((fp, calls));
            }
        }
    }
}

#[test]
fn zero_threads_is_rejected_before_any_call() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_in_obj = Arc::clone(&calls);
    let mut ga = GA::new_shared(move |xs: &[f64]| {
        calls_in_obj.fetch_add(1, Ordering::SeqCst);
        sphere(xs)
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.max_evaluations = Some(100);
    ga.options.evaluation_threads = Some(0);
    let err = ga.execute().unwrap_err();
    assert!(
        matches!(err, GAError::Configuration(_)),
        "Some(0) must be a configuration error, got {err:?}"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "rejection must happen before any call"
    );
    // The default (None) and Some(1) stay valid.
    assert!(Options::default().evaluation_threads.is_none());
    let mut ga2 = GA::new_shared(sphere);
    ga2.add(-1.0, 1.0, None).unwrap();
    ga2.options.max_evaluations = Some(50);
    ga2.options.evaluation_threads = Some(1);
    assert!(ga2.execute().is_ok());
}

#[test]
fn non_shared_objective_falls_back_to_the_sequential_path() {
    // `GA::new` (FnMut) cannot be shared: evaluation_threads > 1 must be a
    // silent no-op, bit-identical to the default flow.
    let run = |threads: Option<usize>| {
        let mut ga = GA::new(|xs: &[f64]| sphere(xs));
        for _ in 0..3 {
            ga.add(-5.0, 5.0, None).unwrap();
        }
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(300);
        ga.options.timeout = None;
        ga.options.seed = 42;
        ga.options.evaluation_threads = threads;
        ga.execute().unwrap()
    };
    let reference = fingerprint(&run(None));
    for threads in [Some(1), Some(2), Some(4), Some(8)] {
        assert_eq!(
            &fingerprint(&run(threads)),
            &reference,
            "plain callback + threads={threads:?} must be the sequential flow"
        );
    }
}

#[test]
fn shared_objective_with_one_thread_matches_the_plain_constructor() {
    let build = |shared: bool| {
        let mut ga = if shared {
            GA::new_shared(|xs: &[f64]| elliptic(xs))
        } else {
            GA::new(|xs: &[f64]| elliptic(xs))
        };
        for _ in 0..3 {
            ga.add(-4.0, 4.0, None).unwrap();
        }
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(400);
        ga.options.timeout = None;
        ga.options.seed = 9;
        ga
    };
    let ra = build(true).execute().unwrap();
    let rb = build(false).execute().unwrap();
    assert_eq!(fingerprint(&ra), fingerprint(&rb));
}

#[test]
fn acceptable_cost_disables_the_batch_path_silently() {
    // `acceptable_cost` is set: the batch path is not accuracy-guaranteed, so the
    // engine falls back to the sequential flow with no error and no warning.
    let run = |threads: Option<usize>| {
        let mut ga = GA::new_shared(|xs: &[f64]| sphere(xs));
        for _ in 0..2 {
            ga.add(-5.0, 5.0, None).unwrap();
        }
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(300);
        ga.options.timeout = None;
        ga.options.acceptable_cost = Some(1e300); // reached at the first valid evaluation
        ga.options.seed = 13;
        ga.options.evaluation_threads = threads;
        ga.execute().unwrap()
    };
    let reference = fingerprint(&run(None));
    assert_eq!(reference.termination, Termination::AcceptableTarget);
    for threads in [Some(2), Some(4), Some(8)] {
        let r = run(threads);
        assert_eq!(
            &fingerprint(&r),
            &reference,
            "acceptable_cost + threads={threads:?} must fall back to the sequential flow"
        );
    }
}

#[test]
fn non_legacy_operator_policy_disables_the_batch_path_silently() {
    let run = |threads: Option<usize>| {
        let mut ga = GA::new_shared(|xs: &[f64]| sphere(xs));
        for _ in 0..2 {
            ga.add(-5.0, 5.0, None).unwrap();
        }
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(300);
        ga.options.timeout = None;
        ga.options.mutation_operator_policy = MutationOperatorPolicy::Uniform;
        ga.options.seed = 21;
        ga.options.evaluation_threads = threads;
        ga.execute().unwrap()
    };
    let reference = fingerprint(&run(None));
    assert!(
        reference.credit_summary != "None",
        "the credit summary must be populated for a non-Legacy policy"
    );
    for threads in [Some(2), Some(4), Some(8)] {
        assert_eq!(
            &fingerprint(&run(threads)),
            &reference,
            "policy != Legacy + threads={threads:?} must fall back to the sequential flow"
        );
    }
}

#[test]
fn fallible_shared_objective_counts_invalid_calls_identically() {
    // try_new_shared with an Err branch: invalid evaluations are charged, and
    // the counters must be identical for every thread count.
    let run = |threads: Option<usize>| {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in_obj = Arc::clone(&calls);
        let mut ga = GA::try_new_shared(move |xs: &[f64]| -> Result<Fitness, String> {
            calls_in_obj.fetch_add(1, Ordering::SeqCst);
            if xs[0] > 4.0 {
                Err("out of trust region".to_string())
            } else {
                Ok(Fitness::Scalar(sphere(xs)))
            }
        });
        for _ in 0..2 {
            ga.add(-5.0, 5.0, None).unwrap();
        }
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(260);
        ga.options.timeout = None;
        ga.options.seed = 31;
        ga.options.evaluation_threads = threads;
        let r = ga.execute().unwrap();
        (fingerprint(&r), calls.load(Ordering::SeqCst))
    };
    let (reference, ref_calls) = run(None);
    assert!(reference.invalid > 0, "the Err branch must be exercised");
    for threads in [Some(1), Some(2), Some(4), Some(8)] {
        let (fp, calls) = run(threads);
        assert_eq!(&fp, &reference, "threads={threads:?} bit-identical");
        assert_eq!(calls, ref_calls);
        assert_eq!(fp.objective_evaluations, calls);
    }
}

/// Objective that panics on its `panic_at`-th physical call (1-based).
fn panicking_shared(
    panic_at: usize,
    budget: usize,
    catch: bool,
    threads: Option<usize>,
    calls: &Arc<AtomicUsize>,
) -> GA<'static> {
    let calls = Arc::clone(calls);
    let mut ga = GA::new_shared(move |xs: &[f64]| {
        let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
        if n == panic_at {
            panic!("injected panic at call {n}");
        }
        sphere(xs)
    });
    ga.add(-5.0, 5.0, None).unwrap();
    ga.options.population_size = 8;
    ga.options.max_evaluations = Some(budget);
    ga.options.timeout = None;
    ga.options.catch_objective_panics = catch;
    ga.options.evaluation_threads = threads;
    ga.options.seed = 3;
    ga
}

#[test]
fn panic_in_a_worker_with_opt_in_matches_sequential_except_the_documented_count() {
    // Panic at physical call 5, i.e. inside the initial-population batch
    // (2 probes + 8 initial candidates; the batch charges all 8 upfront).
    let run = |catch: bool, threads: Option<usize>| {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut ga = panicking_shared(5, 100, catch, threads, &calls);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ga.execute()));
        let err = match outcome {
            Ok(Ok(_)) => panic!("the objective must panic at call 5"),
            Ok(Err(e)) => Some(e),
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default();
                panic!("panic must be caught with the opt-in, propagated: {msg}")
            }
        };
        (err.unwrap(), calls.load(Ordering::SeqCst))
    };
    // Sequential reference with the opt-in: typed error, 5 calls charged.
    let (seq_err, seq_calls) = run(true, None);
    let GAError::ObjectivePanic {
        message: seq_msg,
        evaluations: seq_evals,
    } = seq_err
    else {
        panic!("expected ObjectivePanic, got {seq_err:?}")
    };
    assert_eq!(seq_msg, "injected panic at call 5");
    assert_eq!(seq_evals, 5);
    assert_eq!(seq_calls, 5);
    // Batch with the opt-in: same message, same abort point; the documented
    // difference is that `evaluations` counts the whole charged batch
    // (2 probes + 8 initial candidates = 10), and all batch calls physically
    // ran because the scope joins every worker.
    for threads in [Some(2), Some(4), Some(8)] {
        let (err, calls) = run(true, threads);
        let GAError::ObjectivePanic {
            message,
            evaluations,
        } = err
        else {
            panic!("expected ObjectivePanic, got {err:?}")
        };
        assert_eq!(message, seq_msg, "threads={threads:?}");
        assert_eq!(evaluations, 10, "threads={threads:?}: whole batch charged");
        assert!(evaluations <= 100, "budget never exceeded");
        assert_eq!(
            calls, 10,
            "threads={threads:?}: the scope joins all workers"
        );
    }
}

#[test]
fn panic_in_a_worker_without_opt_in_propagates() {
    for threads in [None, Some(2), Some(4), Some(8)] {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut ga = panicking_shared(5, 100, false, threads, &calls);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ga.execute()));
        let payload = outcome.expect_err("the panic must propagate out of execute");
        let msg = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        assert_eq!(msg, "injected panic at call 5", "threads={threads:?}");
        // Sequential stops at the panicking call; the batch joins all workers,
        // so the whole batch physically ran. Either way the panic is not lost
        // and the run does not hang.
        let expected_calls = if threads.is_some_and(|t| t > 1) {
            10
        } else {
            5
        };
        assert_eq!(
            calls.load(Ordering::SeqCst),
            expected_calls,
            "threads={threads:?}"
        );
    }
}

#[test]
fn cache_with_duplicate_points_is_bit_identical_across_threads() {
    // A tiny discrete grid (3 points per variable) forces duplicate genomes
    // inside one batch together with `cache_evaluations`: the in-batch
    // duplicate/cache-hit accounting must match the sequential flow exactly.
    let run = |threads: Option<usize>| {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in_obj = Arc::clone(&calls);
        let mut ga = GA::new_shared(move |xs: &[f64]| {
            calls_in_obj.fetch_add(1, Ordering::SeqCst);
            elliptic(xs)
        });
        for _ in 0..2 {
            ga.add(-2.0, 2.0, Some(2.0)).unwrap(); // 3-point grid per variable
        }
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(200);
        ga.options.timeout = None;
        ga.options.cache_evaluations = true;
        ga.options.final_reevaluation = Some(reeval_cfg());
        ga.options.seed = 1991;
        ga.options.evaluation_threads = threads;
        let r = ga.execute().unwrap();
        (fingerprint(&r), calls.load(Ordering::SeqCst))
    };
    let (reference, ref_calls) = run(None);
    assert!(
        reference.cached > 0,
        "the tiny grid must produce cache hits"
    );
    for threads in [Some(1), Some(2), Some(4), Some(8)] {
        let (fp, calls) = run(threads);
        assert_eq!(
            &fp, &reference,
            "threads={threads:?} bit-identical with cache+dups"
        );
        assert_eq!(
            calls, ref_calls,
            "physical calls identical (threads={threads:?})"
        );
        assert_eq!(
            fp.objective_evaluations + fp.cached,
            calls + fp.cached,
            "charged + cached accounting consistent"
        );
    }
}

#[test]
fn cache_duplicates_at_the_budget_boundary_are_bit_identical_across_threads() {
    // In-batch duplicates are charged provisionally while an offspring or
    // immigrant batch is collected and refunded when they turn out to be cache
    // hits. Collection must not stop because of such a provisional charge: the
    // sequential flow keeps going after a free cache hit, so stopping early
    // changes the RNG stream and the result. Without mutation
    // (`population_mutation_fraction = 0`) uniform crossover of the elite
    // produces exact copies, and a plateau objective keeps many elites equal,
    // so duplicates land right at the budget boundary.
    let run = |threads: Option<usize>, seed: u64, budget: usize| {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in_obj = Arc::clone(&calls);
        let mut ga = GA::new_shared(move |xs: &[f64]| {
            calls_in_obj.fetch_add(1, Ordering::SeqCst);
            xs.iter().map(|x| (x * 2.0).floor().abs()).sum::<f64>()
        });
        for _ in 0..2 {
            ga.add(-2.0, 2.0, None).unwrap();
        }
        ga.options.population_size = 32;
        ga.options.parent_selection = ParentSelection::TopToBottom;
        ga.options.crossover = Crossover::Uniform;
        ga.options.population_mutation_fraction = 0.0;
        ga.options.max_evaluations = Some(budget);
        ga.options.timeout = None;
        ga.options.cache_evaluations = true;
        ga.options.seed = seed;
        ga.options.evaluation_threads = threads;
        let r = ga.execute().unwrap();
        (fingerprint(&r), calls.load(Ordering::SeqCst))
    };
    let mut cached_runs = 0;
    for seed in [117_061u64, 1, 2, 3, 4, 5, 6, 7] {
        for budget in [36usize, 39, 45, 52, 70, 100] {
            let (reference, ref_calls) = run(None, seed, budget);
            if reference.cached > 0 {
                cached_runs += 1;
            }
            for threads in [Some(2), Some(4)] {
                let (fp, calls) = run(threads, seed, budget);
                assert_eq!(
                    &fp, &reference,
                    "seed {seed}, budget {budget}, threads {threads:?}"
                );
                assert_eq!(calls, ref_calls, "seed {seed}, budget {budget}");
            }
        }
    }
    assert!(cached_runs > 0, "the setup must produce cache hits");
}

#[test]
fn cache_duplicates_in_an_immigrant_batch_are_bit_identical_across_threads() {
    // The immigrant wave has the same provisional duplicate charges as the
    // offspring wave: on a coarse grid with the cache on, random immigrants
    // repeat each other and earlier points, and small budgets end inside the
    // immigrant wave. Compares the whole `RunResult` (thread report fields
    // reset), including `immigration_events`.
    let run = |threads: Option<usize>, seed: u64, budget: usize| {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in_obj = Arc::clone(&calls);
        let mut ga = GA::new_shared(move |xs: &[f64]| {
            calls_in_obj.fetch_add(1, Ordering::SeqCst);
            xs.iter().map(|x| (x - 0.5).abs()).sum::<f64>()
        });
        ga.add(-2.0, 2.0, Some(0.5)).unwrap(); // 9-point grid
        ga.options.population_size = 7;
        ga.options.keep_elitism_percentage = 75.0;
        ga.options.immigration_number = 3;
        ga.options.population_mutation_fraction = 0.1;
        ga.options.max_evaluations = Some(budget);
        ga.options.timeout = None;
        ga.options.cache_evaluations = true;
        ga.options.seed = seed;
        ga.options.evaluation_threads = threads;
        let mut r = ga.execute().unwrap();
        r.evaluation_threads_used = 0;
        r.evaluation_threads_fallback = None;
        (
            format!("{r:?}"),
            r.immigration_events,
            calls.load(Ordering::SeqCst),
        )
    };
    let mut immigrant_runs = 0;
    for seed in 0..60u64 {
        for budget in [7usize, 8, 9, 10, 12, 15, 20, 30] {
            let (reference, immigrants, ref_calls) = run(None, seed, budget);
            if immigrants > 0 {
                immigrant_runs += 1;
            }
            for threads in [Some(2), Some(4)] {
                let (fp, _, calls) = run(threads, seed, budget);
                assert_eq!(
                    fp, reference,
                    "seed {seed}, budget {budget}, threads {threads:?}"
                );
                assert_eq!(calls, ref_calls);
            }
        }
    }
    assert!(immigrant_runs > 0, "the setup must admit immigrants");
}
