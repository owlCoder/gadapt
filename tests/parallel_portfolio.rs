//! Opt-in parallel (batch) evaluation inside the portfolio (phase 2): `run_portfolio_shared` with
//! `PortfolioParams::evaluation_threads`.
//!
//! Contract under test:
//!
//! - same seed → bit-identical `PortfolioResult` for `evaluation_threads` in
//!   {`None`, `Some(1)`, `Some(2)`, `Some(4)`, `Some(8)`}, on several tasks, with
//!   and without the opt-in `final_reevaluation`; the shared entry point with
//!   `None` is bit-identical to plain `run_portfolio`;
//! - the budget stays exact (a physical counter inside the objective) and the
//!   arm split (`ga_calls`/`cma_calls`) is identical across thread counts —
//!   the scheduler sees the same numbers as sequentially, a batch never exceeds
//!   its scheduler slice (a CMA generation larger than the slice is served in
//!   several batches);
//! - `Some(0)` is rejected before the first objective call;
//! - a plain `run_portfolio` (`FnMut` objective) ignores a thread request: the
//!   sequential path runs and `evaluation_threads_used` reports `1`;
//! - `evaluation_threads_used` reports the requested thread count once a batch
//!   was dispatched;
//! - a panic of the objective in a worker thread becomes the same typed
//!   `PortfolioError::Panic` (same message) as the sequential run.
//!
//! The objectives below use only arithmetic (no libm), so the tests are
//! platform-independent; the bit-identity comparisons happen inside one
//! process, so no frozen constants are involved.
use gadapt::{
    run_portfolio, run_portfolio_shared, FinalReevaluation, FinalReevaluationSamples, Options,
    PortfolioError, PortfolioParams, PortfolioResult, Variable,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn sphere(y: &[f64]) -> f64 {
    y.iter().map(|v| (v - 0.3).powi(2)).sum()
}

fn elliptic(y: &[f64]) -> f64 {
    y.iter()
        .enumerate()
        .map(|(i, v)| (i + 1) as f64 * v * v)
        .sum()
}

fn rosenbrock(y: &[f64]) -> f64 {
    (0..y.len() - 1)
        .map(|i| 100.0 * (y[i + 1] - y[i] * y[i]).powi(2) + (1.0 - y[i]).powi(2))
        .sum()
}

fn task_fn(name: &str) -> fn(&[f64]) -> f64 {
    match name {
        "sphere" => sphere,
        "elliptic" => elliptic,
        "rosenbrock" => rosenbrock,
        other => panic!("unknown task {other}"),
    }
}

fn unit_vars(d: usize) -> Vec<Variable> {
    (0..d)
        .map(|_| Variable::new(0.0, 1.0, None).unwrap())
        .collect()
}

/// Bit-level fingerprint of everything that must be identical across thread
/// counts (NaN-safe: `f64`s are compared by their bits).
#[derive(Debug, PartialEq)]
struct PfFingerprint {
    evaluations: usize,
    ga_calls: usize,
    cma_calls: usize,
    ga_restarts: usize,
    cma_restarts: usize,
    best: u64,
    best_point: Option<Vec<u64>>,
    best_trace: Vec<(usize, u64)>,
    reeval: Option<ReevalFingerprint>,
}

#[derive(Debug, PartialEq)]
struct ReevalFingerprint {
    reserve: usize,
    candidates: usize,
    samples_per_candidate: Vec<usize>,
    evaluations: usize,
    means: Vec<u64>,
    winner: Option<usize>,
    winner_mean: Option<u64>,
}

fn bits(v: &[f64]) -> Vec<u64> {
    v.iter().map(|x| x.to_bits()).collect()
}

fn fingerprint(r: &PortfolioResult) -> PfFingerprint {
    PfFingerprint {
        evaluations: r.evaluations,
        ga_calls: r.ga_calls,
        cma_calls: r.cma_calls,
        ga_restarts: r.ga_restarts,
        cma_restarts: r.cma_restarts,
        best: r.best.to_bits(),
        best_point: r.best_point.as_ref().map(|p| bits(p)),
        best_trace: r
            .best_trace
            .iter()
            .map(|(n, f)| (*n, f.to_bits()))
            .collect(),
        reeval: r.final_reevaluation.as_ref().map(|rep| ReevalFingerprint {
            reserve: rep.reserve,
            candidates: rep.candidates,
            samples_per_candidate: rep.samples_per_candidate.clone(),
            evaluations: rep.evaluations,
            means: bits(&rep.means),
            winner: rep.winner,
            winner_mean: rep.winner_mean.map(|m| m.to_bits()),
        }),
    }
}

/// Small portfolio configuration: short warm-up, small slices.
fn params(seed: u64, budget: usize, threads: Option<usize>) -> PortfolioParams {
    PortfolioParams {
        seed,
        max_evaluations: budget,
        ga_options: Options {
            population_size: 8,
            timeout: None,
            ..Options::default()
        },
        chunk: 50,
        warm: 20,
        share_min: 0.2,
        evaluation_threads: threads,
        ..PortfolioParams::default()
    }
}

/// Run through `run_portfolio_shared` with a physical call counter.
fn run_shared(
    task: fn(&[f64]) -> f64,
    vars: &[Variable],
    p: &PortfolioParams,
) -> (PortfolioResult, usize) {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let objective = move |x: &[f64]| {
        c.fetch_add(1, Ordering::SeqCst);
        task(x)
    };
    let r = run_portfolio_shared(&objective, vars, p).expect("portfolio run");
    (r, calls.load(Ordering::SeqCst))
}

/// Run through plain `run_portfolio` with a physical call counter.
fn run_seq(
    task: fn(&[f64]) -> f64,
    vars: &[Variable],
    p: &PortfolioParams,
) -> (PortfolioResult, usize) {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut objective = move |x: &[f64]| {
        c.fetch_add(1, Ordering::SeqCst);
        task(x)
    };
    let r = run_portfolio(&mut objective, vars, p).expect("portfolio run");
    (r, calls.load(Ordering::SeqCst))
}

#[test]
fn same_seed_bit_identical_result_for_1_2_4_8_threads() {
    let cases = [
        ("sphere", 2usize, 11u64, 1_200usize),
        ("elliptic", 5, 23, 1_500),
        ("rosenbrock", 4, 7, 1_000),
    ];
    for (task, d, seed, budget) in cases {
        let task = task_fn(task);
        let vars = unit_vars(d);
        let base = fingerprint(&run_shared(task, &vars, &params(seed, budget, None)).0);
        // the plain FnMut entry point gives the same result as the shared one
        let plain = run_seq(task, &vars, &params(seed, budget, None));
        assert_eq!(fingerprint(&plain.0), base, "shared(None) vs run_portfolio");
        assert_eq!(plain.1, base.evaluations, "physical calls vs evaluations");
        for threads in [1usize, 2, 4, 8] {
            let (r, calls) = run_shared(task, &vars, &params(seed, budget, Some(threads)));
            assert_eq!(
                fingerprint(&r),
                base,
                "task d={d} seed={seed}: threads={threads} differs from 1 thread"
            );
            assert_eq!(
                calls, base.evaluations,
                "physical call count, threads={threads}"
            );
            assert_eq!(
                r.evaluation_threads_used, threads,
                "reported thread count, threads={threads}"
            );
        }
        let (r_none, _) = run_shared(task, &vars, &params(seed, budget, None));
        assert_eq!(r_none.evaluation_threads_used, 1);
    }
}

#[test]
fn same_seed_bit_identical_result_with_final_reevaluation() {
    let budget = 1_000usize;
    let mut p = params(9, budget, None);
    p.final_reevaluation = Some(FinalReevaluation {
        reserve_fraction: 0.2,
        top_k: 4,
        samples: FinalReevaluationSamples::SplitReserve,
    });
    let vars = unit_vars(3);
    let task = task_fn("sphere");
    let (r0, calls0) = run_shared(task, &vars, &p);
    let base = fingerprint(&r0);
    assert_eq!(r0.evaluations, budget);
    assert_eq!(
        calls0, budget,
        "every re-evaluation call is physical and charged"
    );
    let rep = r0.final_reevaluation.as_ref().expect("report present");
    assert_eq!(rep.reserve, 200);
    assert_eq!(
        r0.ga_calls + r0.cma_calls + rep.evaluations,
        budget,
        "search + re-evaluation = total budget"
    );
    assert_eq!(rep.samples_per_candidate.iter().sum::<usize>(), 200);
    for threads in [1usize, 2, 4, 8] {
        let mut pt = p.clone();
        pt.evaluation_threads = Some(threads);
        let (r, calls) = run_shared(task, &vars, &pt);
        assert_eq!(
            fingerprint(&r),
            base,
            "with final_reevaluation, threads={threads} differs"
        );
        assert_eq!(calls, budget);
        assert_eq!(r.evaluation_threads_used, threads);
    }
}

#[test]
fn budget_and_arm_split_are_exact_when_the_slice_cuts_the_batch() {
    // chunk = 3 < CMA lambda for d = 2 (round((4 + 3*ln2) * 1.0) = 6), so every
    // CMA slice cuts the pending generation and the batch must be cut at the
    // slice exactly like the sequential loop; the budget (517) also cuts mid-slice.
    let budget = 517usize;
    let vars = unit_vars(2);
    let task = task_fn("elliptic");
    let mut base_params = params(5, budget, None);
    base_params.chunk = 3;
    base_params.warm = 6;
    let (r0, calls0) = run_shared(task, &vars, &base_params);
    assert_eq!(r0.evaluations, budget);
    assert_eq!(calls0, budget);
    assert_eq!(r0.ga_calls + r0.cma_calls, budget);
    let base = fingerprint(&r0);
    for threads in [1usize, 2, 4, 8] {
        let mut p = base_params.clone();
        p.evaluation_threads = Some(threads);
        let (r, calls) = run_shared(task, &vars, &p);
        assert_eq!(fingerprint(&r), base, "threads={threads}");
        assert_eq!(calls, budget, "exact budget, threads={threads}");
        assert_eq!(
            r.ga_calls, r0.ga_calls,
            "same GA arm split, threads={threads}"
        );
        assert_eq!(
            r.cma_calls, r0.cma_calls,
            "same CMA arm split, threads={threads}"
        );
    }
}

#[test]
fn zero_threads_is_rejected_before_any_call() {
    let vars = unit_vars(2);
    let task = task_fn("sphere");
    for entry in ["shared", "plain"] {
        let p = params(1, 100, Some(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let result = if entry == "shared" {
            let objective = move |x: &[f64]| {
                c.fetch_add(1, Ordering::SeqCst);
                task(x)
            };
            run_portfolio_shared(&objective, &vars, &p)
        } else {
            let mut objective = move |x: &[f64]| {
                c.fetch_add(1, Ordering::SeqCst);
                task(x)
            };
            run_portfolio(&mut objective, &vars, &p)
        };
        assert!(
            matches!(result, Err(PortfolioError::Configuration(_))),
            "{entry}: {result:?}"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "no call may happen, {entry}"
        );
    }
}

#[test]
fn fnmut_entry_ignores_the_thread_request_and_reports_one() {
    let vars = unit_vars(3);
    let task = task_fn("sphere");
    let (r_none, calls_none) = run_seq(task, &vars, &params(3, 800, None));
    let p4 = params(3, 800, Some(4));
    let (r4, calls4) = run_seq(task, &vars, &p4);
    assert_eq!(fingerprint(&r4), fingerprint(&r_none));
    assert_eq!(calls4, calls_none);
    assert_eq!(
        r4.evaluation_threads_used, 1,
        "FnMut objective stays sequential"
    );
}

#[test]
fn panic_in_a_worker_thread_matches_the_sequential_portfolio_error() {
    // The objective panics on its 500th physical call; the call sequence is
    // identical across thread counts, so both runs must fail with the same
    // typed PortfolioError::Panic and the same message.
    let vars = unit_vars(2);
    let budget = 1_000usize;
    let make_objective = |calls: Arc<AtomicUsize>| {
        move |x: &[f64]| {
            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 500 {
                panic!("boom at {n}");
            }
            sphere(x)
        }
    };
    let seq_calls = Arc::new(AtomicUsize::new(0));
    let mut seq_obj = make_objective(seq_calls.clone());
    let seq = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_portfolio(&mut seq_obj, &vars, &params(17, budget, None))
    }));
    let seq_err = match seq {
        Ok(Ok(_)) => panic!("sequential run must panic"),
        Ok(Err(e)) => e,
        Err(payload) => panic!("sequential panic escaped run_portfolio: {payload:?}"),
    };
    let seq_msg = match &seq_err {
        PortfolioError::Panic(m) => m.clone(),
        other => panic!("expected PortfolioError::Panic, got {other:?}"),
    };
    assert_eq!(seq_msg, "boom at 500");
    for threads in [2usize, 4, 8] {
        let calls = Arc::new(AtomicUsize::new(0));
        let objective = make_objective(calls.clone());
        let par = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_portfolio_shared(&objective, &vars, &params(17, budget, Some(threads)))
        }));
        let par_err = match par {
            Ok(Ok(_)) => panic!("threads={threads}: run must panic"),
            Ok(Err(e)) => e,
            Err(payload) => {
                panic!("threads={threads}: panic escaped run_portfolio_shared: {payload:?}")
            }
        };
        match &par_err {
            PortfolioError::Panic(m) => {
                assert_eq!(m, &seq_msg, "threads={threads}: same message as sequential");
            }
            other => panic!("threads={threads}: expected PortfolioError::Panic, got {other:?}"),
        }
    }
}
