//! Edge-case tests for the opt-in native portfolio (`gadapt::run_portfolio`).
//!
//! Scope: exact budget on tiny/awkward configurations, domain mapping at extreme
//! bounds, non-finite objective values, panicking objectives, scheduler parameter
//! boundaries (`share_min`, `chunk`, `warm`), dimension one, and bit determinism.
//! Bug fixes in `src/portfolio.rs` / `src/cma.rs` were driven by failing tests in
//! this file.
use gadapt::{run_portfolio, PortfolioError, PortfolioParams, PortfolioResult, Variable};
use std::f64::consts::PI;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn unit_vars(d: usize) -> Vec<Variable> {
    (0..d)
        .map(|_| Variable::new(0.0, 1.0, None).unwrap())
        .collect()
}

#[test]
fn public_ga_exit_callback_keeps_its_initialization_boundary() {
    let calls = std::cell::Cell::new(0);
    let mut ga = gadapt::GA::new(|_| {
        calls.set(calls.get() + 1);
        f64::INFINITY
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.reliability_mode = true;
    ga.options.acceptable_cost = Some(-1.0);
    ga.options.probe_cost_function = false;
    ga.options.max_evaluations = Some(12);
    ga.set_exit_callback(|| true);

    ga.execute().unwrap();
    assert_eq!(calls.get(), 12);
}

fn params(seed: u64, budget: usize) -> PortfolioParams {
    PortfolioParams {
        seed,
        max_evaluations: budget,
        ..PortfolioParams::default()
    }
}

/// Rastrigin-like objective on the unit cube (fast, multimodal).
fn rastrigin_unit(x: &[f64]) -> f64 {
    10.0 * x.len() as f64
        + x.iter()
            .map(|v| {
                let z = 5.12 * (2.0 * v - 1.0);
                z * z - 10.0 * (2.0 * PI * z).cos()
            })
            .sum::<f64>()
}

/// Budget/trace invariants that must hold for every successful run.
fn assert_exact_budget(calls: usize, budget: usize, r: &PortfolioResult) {
    assert_eq!(calls, budget, "objective call count must equal the budget");
    assert_eq!(
        r.evaluations, budget,
        "reported evaluations must equal the budget"
    );
    assert!(
        r.evaluations <= budget,
        "no call may happen beyond the budget"
    );
    assert_eq!(
        r.ga_calls + r.cma_calls,
        r.evaluations,
        "call split must sum up"
    );
    for (i, &(n, f)) in r.best_trace.iter().enumerate() {
        assert!(n >= 1 && n <= budget, "trace index {n} out of budget");
        assert!(f.is_finite(), "trace value must be finite");
        if i + 1 < r.best_trace.len() {
            assert!(r.best_trace[i + 1].1 < f, "trace must strictly improve");
        }
    }
    if r.best.is_finite() {
        assert_eq!(r.best_trace.last().map(|&(_, f)| f), Some(r.best));
        assert!(r.best_point.is_some());
    } else {
        assert!(r.best_trace.is_empty() && r.best_point.is_none());
    }
}

fn assert_same_run(a: &PortfolioResult, b: &PortfolioResult) {
    assert_eq!(a.evaluations, b.evaluations);
    assert_eq!(a.ga_calls, b.ga_calls);
    assert_eq!(a.cma_calls, b.cma_calls);
    assert_eq!(a.ga_restarts, b.ga_restarts);
    assert_eq!(a.cma_restarts, b.cma_restarts);
    assert_eq!(a.best.to_bits(), b.best.to_bits());
    let bits = |p: &Option<Vec<f64>>| {
        p.as_ref()
            .map(|v| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>())
    };
    assert_eq!(bits(&a.best_point), bits(&b.best_point));
    assert_eq!(a.best_trace.len(), b.best_trace.len());
    for (x, y) in a.best_trace.iter().zip(&b.best_trace) {
        assert_eq!(x.0, y.0);
        assert_eq!(x.1.to_bits(), y.1.to_bits());
    }
}

#[test]
fn budgets_1_to_10_are_spent_exactly_in_every_scheduler_variant() {
    for budget in 1..=10usize {
        let variants = [
            params(11, budget),
            PortfolioParams {
                chunk: 1,
                ..params(12, budget)
            },
            PortfolioParams {
                chunk: 1,
                share_min: 0.5,
                warm: 3,
                ..params(13, budget)
            },
        ];
        for variant in variants {
            let calls = Arc::new(AtomicUsize::new(0));
            let c = calls.clone();
            let mut obj = move |x: &[f64]| {
                c.fetch_add(1, Ordering::SeqCst);
                rastrigin_unit(x)
            };
            let r = run_portfolio(&mut obj, &unit_vars(2), &variant)
                .unwrap_or_else(|e| panic!("budget {budget} failed: {e}"));
            assert_exact_budget(calls.load(Ordering::SeqCst), budget, &r);
        }
    }
}

#[test]
fn dimension_one_spends_the_exact_budget() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut obj = move |x: &[f64]| {
        c.fetch_add(1, Ordering::SeqCst);
        assert_eq!(x.len(), 1);
        (x[0] - 0.3).powi(2)
    };
    let p = PortfolioParams {
        seed: 5,
        max_evaluations: 800,
        chunk: 25,
        ..PortfolioParams::default()
    };
    let r = run_portfolio(&mut obj, &unit_vars(1), &p).unwrap();
    assert_exact_budget(calls.load(Ordering::SeqCst), 800, &r);
    assert!(r.best < 0.01, "d=1 sphere-ish best = {}", r.best);
    let bp = r.best_point.unwrap();
    assert_eq!(bp.len(), 1);
    assert!((0.0..=1.0).contains(&bp[0]));
}

#[test]
fn very_narrow_bounds_keep_every_point_in_the_declared_domain() {
    for (lo, hi) in [(1.0, 1.0 + f64::EPSILON), (-1e-9, 1e-9), (0.5, 0.5 + 1e-12)] {
        let vars = vec![
            Variable::new(lo, hi, None).unwrap(),
            Variable::new(lo, hi, None).unwrap(),
        ];
        let seen: Arc<Mutex<Vec<Vec<f64>>>> = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let mut obj = move |x: &[f64]| {
            c.fetch_add(1, Ordering::SeqCst);
            s.lock().unwrap().push(x.to_vec());
            rastrigin_unit(x)
        };
        let p = PortfolioParams {
            seed: 9,
            max_evaluations: 400,
            chunk: 20,
            ..PortfolioParams::default()
        };
        let r = run_portfolio(&mut obj, &vars, &p)
            .unwrap_or_else(|e| panic!("narrow [{lo}, {hi}] failed: {e}"));
        assert_exact_budget(calls.load(Ordering::SeqCst), 400, &r);
        let pts = seen.lock().unwrap();
        assert_eq!(pts.len(), 400);
        for x in pts.iter() {
            for &v in x {
                assert!(v.is_finite(), "non-finite point {x:?} in [{lo}, {hi}]");
                assert!(v >= lo && v <= hi, "point {x:?} outside [{lo}, {hi}]");
            }
        }
        if let Some(bp) = &r.best_point {
            for &v in bp {
                assert!(v >= lo && v <= hi);
            }
        }
    }
}

#[test]
fn very_wide_bounds_stay_finite_and_in_the_declared_domain() {
    for (lo, hi) in [(-1e300, 1e300), (0.0, 1e300), (-1e308, 0.0)] {
        let vars = vec![
            Variable::new(lo, hi, None).unwrap(),
            Variable::new(lo, hi, None).unwrap(),
        ];
        let seen: Arc<Mutex<Vec<Vec<f64>>>> = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let mut obj = move |x: &[f64]| {
            c.fetch_add(1, Ordering::SeqCst);
            s.lock().unwrap().push(x.to_vec());
            x.iter().map(|v| v * 1e-300).sum::<f64>().abs()
        };
        let p = PortfolioParams {
            seed: 17,
            max_evaluations: 300,
            chunk: 15,
            ..PortfolioParams::default()
        };
        let r = run_portfolio(&mut obj, &vars, &p)
            .unwrap_or_else(|e| panic!("wide [{lo}, {hi}] failed: {e}"));
        assert_exact_budget(calls.load(Ordering::SeqCst), 300, &r);
        for x in seen.lock().unwrap().iter() {
            for &v in x {
                assert!(v.is_finite(), "non-finite point {x:?} in [{lo}, {hi}]");
                assert!(v >= lo && v <= hi, "point {x:?} outside [{lo}, {hi}]");
            }
        }
    }
}

#[test]
fn bounds_with_infinite_width_are_rejected_before_any_call() {
    // max - min overflows to +inf: the CMA->domain map would produce NaN/inf points.
    let vars = vec![Variable::new(-f64::MAX, f64::MAX, None).unwrap()];
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut obj = move |x: &[f64]| {
        c.fetch_add(1, Ordering::SeqCst);
        x.iter().map(|v| v * v).sum::<f64>()
    };
    let r = run_portfolio(&mut obj, &vars, &params(3, 100));
    assert!(
        matches!(r, Err(PortfolioError::Configuration(_))),
        "infinite-width bounds must be a Configuration error, got {r:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0, "no call on invalid input");
}

#[test]
fn all_nan_objective_runs_the_full_budget_without_panicking() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut obj = move |_x: &[f64]| {
        c.fetch_add(1, Ordering::SeqCst);
        f64::NAN
    };
    let p = PortfolioParams {
        seed: 23,
        max_evaluations: 600,
        chunk: 30,
        ..PortfolioParams::default()
    };
    let r = run_portfolio(&mut obj, &unit_vars(2), &p)
        .expect("NaN values are real calls, not a portfolio error");
    assert_exact_budget(calls.load(Ordering::SeqCst), 600, &r);
    assert!(r.best.is_infinite(), "NaN is never a best value");
    assert!(r.best_point.is_none() && r.best_trace.is_empty());
}

#[test]
fn all_infinite_objective_is_handled_like_nan() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut obj = move |_x: &[f64]| {
        c.fetch_add(1, Ordering::SeqCst);
        f64::INFINITY
    };
    let p = PortfolioParams {
        seed: 24,
        max_evaluations: 600,
        chunk: 30,
        ..PortfolioParams::default()
    };
    let r = run_portfolio(&mut obj, &unit_vars(2), &p).expect("+inf objective must not error");
    assert_exact_budget(calls.load(Ordering::SeqCst), 600, &r);
    assert!(r.best.is_infinite() && r.best_point.is_none());
}

#[test]
fn mixed_finite_and_nonfinite_values_keep_only_finite_bests() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut obj = move |x: &[f64]| {
        c.fetch_add(1, Ordering::SeqCst);
        if x[0] > 0.5 {
            f64::NAN
        } else if x[1] > 0.5 {
            f64::NEG_INFINITY
        } else {
            x.iter().map(|v| (v - 0.25).powi(2)).sum::<f64>()
        }
    };
    let p = PortfolioParams {
        seed: 25,
        max_evaluations: 900,
        chunk: 45,
        ..PortfolioParams::default()
    };
    let r = run_portfolio(&mut obj, &unit_vars(2), &p).unwrap();
    assert_exact_budget(calls.load(Ordering::SeqCst), 900, &r);
    assert!(r.best.is_finite() && r.best < 0.1, "best = {}", r.best);
    let bp = r.best_point.unwrap();
    assert!(
        bp[0] <= 0.5 && bp[1] <= 0.5,
        "best point {bp:?} must come from finite region"
    );
}

#[test]
fn objective_panic_on_the_first_call_is_a_typed_error() {
    let mut obj = |_x: &[f64]| -> f64 { panic!("boom-first") };
    let r = run_portfolio(&mut obj, &unit_vars(2), &params(1, 100));
    match r {
        Err(PortfolioError::Panic(m)) => assert!(m.contains("boom-first"), "message: {m}"),
        other => panic!("expected PortfolioError::Panic, got {other:?}"),
    }
}

#[test]
fn objective_panic_mid_run_is_typed_and_the_next_run_is_unaffected() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut obj = move |x: &[f64]| {
        let n = c.fetch_add(1, Ordering::SeqCst) + 1;
        if n == 37 {
            panic!("boom-{n}"); // String payload
        }
        rastrigin_unit(x)
    };
    let r = run_portfolio(&mut obj, &unit_vars(2), &params(2, 500));
    match r {
        Err(PortfolioError::Panic(m)) => assert!(m.contains("boom-37"), "message: {m}"),
        other => panic!("expected PortfolioError::Panic, got {other:?}"),
    }
    // The worker thread was joined; a fresh portfolio run works normally.
    let calls2 = Arc::new(AtomicUsize::new(0));
    let c2 = calls2.clone();
    let mut obj2 = move |x: &[f64]| {
        c2.fetch_add(1, Ordering::SeqCst);
        rastrigin_unit(x)
    };
    let r2 = run_portfolio(&mut obj2, &unit_vars(2), &params(2, 200)).unwrap();
    assert_exact_budget(calls2.load(Ordering::SeqCst), 200, &r2);
}

#[test]
fn share_min_boundaries_zero_and_half_spend_the_exact_budget() {
    for smin in [0.0, 0.5] {
        let p = PortfolioParams {
            seed: 21,
            max_evaluations: 1500,
            chunk: 50,
            warm: 100,
            share_min: smin,
            ..PortfolioParams::default()
        };
        let run_once = |seed_offset: u64| {
            let calls = Arc::new(AtomicUsize::new(0));
            let c = calls.clone();
            let mut obj = move |x: &[f64]| {
                c.fetch_add(1, Ordering::SeqCst);
                rastrigin_unit(x)
            };
            let pp = PortfolioParams {
                seed: p.seed + seed_offset,
                ..p.clone()
            };
            let r = run_portfolio(&mut obj, &unit_vars(2), &pp).unwrap();
            (calls.load(Ordering::SeqCst), r)
        };
        let (c1, r1) = run_once(0);
        let (_c2, r2) = run_once(0);
        assert_exact_budget(c1, 1500, &r1);
        assert_same_run(&r1, &r2);
        assert!(
            r1.ga_calls > 0 && r1.cma_calls > 0,
            "both arms must be served"
        );
    }
}

#[test]
fn share_min_outside_zero_half_is_rejected_with_zero_calls() {
    for smin in [0.5 + 1e-12, -1e-12, f64::NAN, f64::INFINITY] {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let mut obj = move |x: &[f64]| {
            c.fetch_add(1, Ordering::SeqCst);
            rastrigin_unit(x)
        };
        let p = PortfolioParams {
            share_min: smin,
            ..params(6, 100)
        };
        let r = run_portfolio(&mut obj, &unit_vars(2), &p);
        assert!(
            matches!(r, Err(PortfolioError::Configuration(_))),
            "share_min {smin} must be rejected, got {r:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn chunk_one_alternates_during_warmup_and_spends_the_exact_budget() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut obj = move |x: &[f64]| {
        c.fetch_add(1, Ordering::SeqCst);
        rastrigin_unit(x)
    };
    let p = PortfolioParams {
        seed: 31,
        max_evaluations: 400,
        chunk: 1,
        warm: 10,
        ..PortfolioParams::default()
    };
    let r = run_portfolio(&mut obj, &unit_vars(2), &p).unwrap();
    assert_exact_budget(calls.load(Ordering::SeqCst), 400, &r);
    // 2*warm warm-up calls alternate arms one by one, so each arm gets at least `warm`.
    assert!(
        r.ga_calls >= 10 && r.cma_calls >= 10,
        "split: {}/{}",
        r.ga_calls,
        r.cma_calls
    );
}

#[test]
fn extreme_warm_values_do_not_overflow_and_keep_the_budget_exact() {
    for warm in [0usize, 1, usize::MAX] {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let mut obj = move |x: &[f64]| {
            c.fetch_add(1, Ordering::SeqCst);
            rastrigin_unit(x)
        };
        let p = PortfolioParams {
            seed: 41,
            max_evaluations: 300,
            chunk: 10,
            warm,
            ..PortfolioParams::default()
        };
        let r = run_portfolio(&mut obj, &unit_vars(2), &p)
            .unwrap_or_else(|e| panic!("warm={warm} must not fail: {e}"));
        assert_exact_budget(calls.load(Ordering::SeqCst), 300, &r);
    }
}

#[test]
fn repeated_runs_are_bit_identical_and_a_new_seed_changes_the_run() {
    let p = PortfolioParams {
        seed: 77,
        max_evaluations: 1200,
        chunk: 1,
        share_min: 0.5,
        warm: 30,
        ..PortfolioParams::default()
    };
    let run = |pp: &PortfolioParams| {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let mut obj = move |x: &[f64]| {
            c.fetch_add(1, Ordering::SeqCst);
            rastrigin_unit(x)
        };
        let r = run_portfolio(&mut obj, &unit_vars(3), pp).unwrap();
        (calls.load(Ordering::SeqCst), r)
    };
    let (c1, r1) = run(&p);
    let (_c2, r2) = run(&p);
    let (_c3, r3) = run(&p);
    assert_exact_budget(c1, 1200, &r1);
    assert_same_run(&r1, &r2);
    assert_same_run(&r2, &r3);
    let p_other = PortfolioParams { seed: 78, ..p };
    let (_, r4) = run(&p_other);
    assert!(
        r4.best.to_bits() != r1.best.to_bits()
            || r4.best_trace != r1.best_trace
            || r4.ga_calls != r1.ga_calls
            || r4.cma_calls != r1.cma_calls,
        "a different seed must change the run"
    );
}

#[test]
fn no_configuration_calls_beyond_the_budget() {
    for budget in [1usize, 2, 3, 7, 10, 1000, 1001] {
        for chunk in [1usize, 200] {
            for smin in [0.0, 0.5] {
                let calls = Arc::new(AtomicUsize::new(0));
                let c = calls.clone();
                let mut obj = move |x: &[f64]| {
                    c.fetch_add(1, Ordering::SeqCst);
                    rastrigin_unit(x)
                };
                let p = PortfolioParams {
                    seed: 91,
                    max_evaluations: budget,
                    chunk,
                    share_min: smin,
                    warm: 40,
                    ..PortfolioParams::default()
                };
                let r = run_portfolio(&mut obj, &unit_vars(2), &p)
                    .unwrap_or_else(|e| panic!("budget={budget} chunk={chunk} smin={smin}: {e}"));
                assert_exact_budget(calls.load(Ordering::SeqCst), budget, &r);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Regresije za nezavisnu recenziju bibliotečkog portfolija (PL-01..PL-07).
// Svaki test je deterministički i pada pre odgovarajuće ispravke.
// ---------------------------------------------------------------------------

use gadapt::{CmaState, ExitCriterion, MutationCreditAssignment, Options, Rng, Sampling};

/// PL-01: posle panike cilja u pouzdanom (reliability) režimu sa ogromnim internim
/// budžetom, `run_portfolio` mora brzo da vrati `Err(Panic)` (worker se gasi i join-uje),
/// a ne da beskonačno čeka u `join`. Pre ispravke engine-a worker beskonačno
/// resempluje nevažeću populaciju i test pada na `recv_timeout`.
#[test]
fn pl01_reliability_shutdown_after_first_panic_returns_promptly() {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut n = 0usize;
        let mut obj = |_x: &[f64]| -> f64 {
            n += 1;
            if n == 1 {
                panic!("pl01 first call panic");
            }
            0.0
        };
        let ga_options = Options {
            reliability_mode: true,
            acceptable_cost: Some(-1.0),
            probe_cost_function: false,
            timeout: None,
            population_size: 4,
            ..Options::default()
        };
        let p = PortfolioParams {
            seed: 1,
            max_evaluations: usize::MAX, // interni budžet GA kraka: praktično beskonačan
            warm: 0,
            share_min: 0.0,
            ga_options,
            ..PortfolioParams::default()
        };
        let r = run_portfolio(&mut obj, &unit_vars(1), &p);
        let _ = tx.send((n, r));
    });
    let (n, r) = rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("run_portfolio mora promptno vratiti Err(Panic) posle panike cilja (PL-01: worker se mora ugasiti)");
    assert_eq!(n, 1, "tačno jedan stvarni poziv pre panike");
    match r {
        Err(PortfolioError::Panic(m)) => {
            assert!(m.contains("pl01 first call panic"), "poruka: {m}")
        }
        other => panic!("očekivan Err(Panic), dobijeno {other:?}"),
    }
}

/// PL-03: nevažeće efektivne GA opcije (i pravila koja zavise od dimenzija / tipa cilja)
/// moraju se odbiti kao `Configuration` PRE prvog stvarnog poziva cilja.
#[test]
fn pl03_invalid_ga_options_are_rejected_before_any_objective_call() {
    let run = |ga_options: Options, vars_n: usize| {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let mut obj = move |x: &[f64]| {
            c.fetch_add(1, Ordering::SeqCst);
            rastrigin_unit(x)
        };
        let p = PortfolioParams {
            seed: 4,
            max_evaluations: 1_000,
            chunk: 20,
            warm: 20,
            ga_options,
            ..PortfolioParams::default()
        };
        let r = run_portfolio(&mut obj, &unit_vars(vars_n), &p);
        (r, calls.load(Ordering::SeqCst))
    };
    // nevažeća verovatnoća ukrštanja (van [0,1])
    let g = Options {
        crossover_probability: 2.0,
        ..Options::default()
    };
    let (r, calls) = run(g, 2);
    assert!(
        matches!(r, Err(PortfolioError::Configuration(_))),
        "crossover_probability=2.0 mora biti Configuration, dobijeno {r:?}"
    );
    assert_eq!(calls, 0, " nijedan stvarni poziv pre odbijanja (PL-03)");
    // турнир veći od broja promenljivih (pravilo koje zavisi od dimenzija)
    let g = Options {
        gene_mutation_sampling: Sampling::Tournament(5),
        ..Options::default()
    };
    let (r, calls) = run(g, 2);
    assert!(matches!(r, Err(PortfolioError::Configuration(_))), "{r:?}");
    assert_eq!(calls, 0, "nijedan poziv za tournament > d (PL-03)");
    // upareni kredit zahteva nezavisan fizički brojač, koji callback portfolija nema
    let g = Options {
        mutation_credit_assignment: MutationCreditAssignment::Paired,
        ..Options::default()
    };
    let (r, calls) = run(g, 2);
    assert!(matches!(r, Err(PortfolioError::Configuration(_))), "{r:?}");
    assert_eq!(calls, 0, "nijedan poziv za paired bez brojača (PL-03)");
    // scenario kredit bez scenario cilja
    let g = Options {
        mutation_operator_policy: gadapt::MutationOperatorPolicy::Ucb,
        mutation_operator_credit: gadapt::MutationCredit::ScenarioFeasibility,
        ..Options::default()
    };
    let (r, calls) = run(g, 2);
    assert!(matches!(r, Err(PortfolioError::Configuration(_))), "{r:?}");
    assert_eq!(
        calls, 0,
        "nijedan poziv za scenario kredit bez scenarija (PL-03)"
    );
}

/// PL-04: `seed_ga=true` mora davati bit-identičan kompletan trag u ponovljenim
/// pokretanjima (snapshot globalnog best-a pri restartu preko rasporedivača,
/// bez trke sa CMA delom na pozivajućoj niti).
#[test]
fn pl04_seed_ga_restarts_use_a_deterministic_best_snapshot() {
    let run_once = || {
        let trace = Arc::new(Mutex::new(Vec::<u64>::new()));
        let t = trace.clone();
        let mut obj = move |x: &[f64]| {
            t.lock().unwrap().extend(x.iter().map(|v| v.to_bits()));
            rastrigin_unit(x)
        };
        let ga_options = Options {
            population_size: 4,
            probe_cost_function: false,
            timeout: None,
            exit_criterion: ExitCriterion::Generations,
            number_of_generations: Some(0), // česti restartovi
            ..Options::default()
        };
        let p = PortfolioParams {
            seed: 19,
            max_evaluations: 600,
            chunk: 10,
            warm: 10,
            share_min: 0.5,
            seed_ga: true,
            ga_options,
            ..PortfolioParams::default()
        };
        let r = run_portfolio(&mut obj, &unit_vars(2), &p).unwrap();
        let t = trace.lock().unwrap().clone();
        (t, r.ga_calls, r.cma_calls, r.ga_restarts)
    };
    let first = run_once();
    assert!(
        first.3 > 0,
        "mora biti restartova da bi se videla determinističnost"
    );
    for i in 0..40 {
        let again = run_once();
        assert_eq!(
            again.0, first.0,
            "ponovljeno pokretanje {i}: kompletan trag mora biti bit-identičan (PL-04)"
        );
        assert_eq!((again.1, again.2, again.3), (first.1, first.2, first.3));
    }
}

/// PL-05: `ga_restarts` se mora čitati POSLE join-a worker niti (i brojati restartove
/// posle početnog pokretanja), ne pre zatvaranja kanala.
#[test]
fn pl05_ga_restarts_are_counted_after_the_worker_joins() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut obj = move |x: &[f64]| {
        c.fetch_add(1, Ordering::SeqCst);
        rastrigin_unit(x)
    };
    let ga_options = Options {
        population_size: 4,
        probe_cost_function: false,
        timeout: None,
        exit_criterion: ExitCriterion::Generations,
        number_of_generations: Some(0), // svaki run = tačno 4 poziva (samo inicijalizacija)
        ..Options::default()
    };
    let p = PortfolioParams {
        seed: 33,
        max_evaluations: 1_000,
        chunk: 1_000,
        warm: 0,
        share_min: 0.0,
        ga_options,
        ..PortfolioParams::default()
    };
    let r = run_portfolio(&mut obj, &unit_vars(2), &p).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1_000);
    assert_eq!(r.ga_calls, 1_000);
    assert_eq!(r.cma_calls, 0);
    // 1000 poziva / 4 poziva po runu = 250 završenih runova; restartovi posle početnog = 249
    assert_eq!(
        r.ga_restarts,
        1_000 / 4 - 1,
        "ga_restarts se čita posle join-a i broji restartove posle početnog run-a (PL-05)"
    );
}

/// `run_portfolio` ne zahteva `Send` od cilja — cilj se
/// poziva samo na pozivajućoj niti, pa `Rc`-zasnovan brojač (koji je `!Send`) mora da
/// kompajlira i da izbroji tačno budžet poziva.
#[test]
fn no_send_objective_is_supported_because_calls_stay_on_the_calling_thread() {
    let calls = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let c = calls.clone();
    let mut obj = move |x: &[f64]| {
        c.set(c.get() + 1);
        rastrigin_unit(x)
    };
    let p = params(21, 200);
    let r = run_portfolio(&mut obj, &unit_vars(2), &p).unwrap();
    assert_exact_budget(calls.get(), 200, &r);
}

/// Konzistentnost broja restarta posle `join` i za male
/// budžete (proširenje PL-05). Svaki GA run traje tačno 4 poziva (samo inicijalizacija,
/// `number_of_generations = Some(0)`), ceo budžet ide GA kraku, pa za budžet B (deljiv sa 4)
/// mora važiti `ga_restarts == B/4 - 1` i `ga_calls == B`.
#[test]
fn ga_restarts_after_join_are_consistent_for_small_budgets() {
    let ga_options = Options {
        population_size: 4,
        probe_cost_function: false,
        timeout: None,
        exit_criterion: ExitCriterion::Generations,
        number_of_generations: Some(0),
        ..Options::default()
    };
    for budget in (4..=40usize).step_by(4) {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let mut obj = move |x: &[f64]| {
            c.fetch_add(1, Ordering::SeqCst);
            rastrigin_unit(x)
        };
        let p = PortfolioParams {
            seed: 33,
            max_evaluations: budget,
            chunk: 1_000,
            warm: 0,
            share_min: 0.0,
            ga_options: ga_options.clone(),
            ..PortfolioParams::default()
        };
        let r = run_portfolio(&mut obj, &unit_vars(2), &p)
            .unwrap_or_else(|e| panic!("budget {budget}: {e}"));
        assert_exact_budget(calls.load(Ordering::SeqCst), budget, &r);
        assert_eq!(r.cma_calls, 0, "budget {budget}: ceo budžet ide GA kraku");
        assert_eq!(
            r.ga_restarts,
            budget / 4 - 1,
            "budget {budget}: restartovi posle join-a = završeni runovi - 1"
        );
    }
}

/// PL-06a: nepredstavljiva bazna CMA populacija (lambda_mult = f64::MAX) mora biti
/// `Configuration` pre ijednog poziva, a ne `capacity overflow` panika posle poziva.
#[test]
fn pl06a_unrepresentable_cma_population_is_rejected_before_any_call() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut obj = move |x: &[f64]| {
        c.fetch_add(1, Ordering::SeqCst);
        rastrigin_unit(x)
    };
    let p = PortfolioParams {
        seed: 8,
        max_evaluations: 1,
        lambda_mult: f64::MAX,
        ..PortfolioParams::default()
    };
    let r = run_portfolio(&mut obj, &unit_vars(2), &p);
    assert!(
        matches!(r, Err(PortfolioError::Configuration(_))),
        "lambda_mult=f64::MAX mora biti Configuration pre poziva, dobijeno {r:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

/// PL-06b: rast populacije pri IPOP restartu (inc=1e300 → izvedeni lambda = inf) mora
/// saturirati na definisanoj gornjoj granici, bez ogromnih alokacija i bez panike.
#[test]
fn pl06b_cma_population_growth_is_capped_at_restarts() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut obj = move |x: &[f64]| {
        c.fetch_add(1, Ordering::SeqCst);
        rastrigin_unit(x)
    };
    let p = PortfolioParams {
        seed: 12,
        max_evaluations: 600,
        chunk: 10,
        warm: 0,
        share_min: 0.5,
        inc: 1e300,     // drugi restart: base * inc^k = inf
        restart_cap: 8, // forsiraj restart posle 8 CMA poziva
        ..PortfolioParams::default()
    };
    let r = run_portfolio(&mut obj, &unit_vars(2), &p).expect(
        "saturnirani lambda mora normalno završiti run (PL-06), bez capacity overflow panike",
    );
    assert_eq!(calls.load(Ordering::SeqCst), 600);
    assert_eq!(r.evaluations, 600);
    assert!(
        r.cma_restarts >= 2,
        "mora biti barem jedan CMA restart: {}",
        r.cma_restarts
    );
}

/// PL-07: javni `CmaState` ugovor — neposredna validacija konstruktora i oblika
/// `tell` poziva (potpuna generacija, ispravna dimenzija), uz dokumentovanu politiku
/// za nevažeće fitness vrednosti.
#[test]
#[should_panic(expected = "sigma")]
fn pl07a_cma_state_rejects_zero_sigma_immediately() {
    let _ = CmaState::new(vec![0.5; 2], 0.0, 4, None);
}

#[test]
#[should_panic(expected = "lambda")]
fn pl07b_cma_state_rejects_too_small_lambda() {
    let _ = CmaState::new(vec![0.5; 2], 0.3, 0, None);
}

#[test]
#[should_panic(expected = "finite")]
fn pl07c_cma_state_rejects_nan_mean() {
    let _ = CmaState::new(vec![0.5, f64::NAN], 0.3, 4, None);
}

#[test]
#[should_panic(expected = "covariance")]
fn pl07d_cma_state_rejects_wrong_covariance_size() {
    let _ = CmaState::new(vec![0.5; 2], 0.3, 4, Some(vec![1.0; 3]));
}

#[test]
#[should_panic(expected = "complete generation")]
fn pl07e_cma_state_rejects_partial_tell() {
    let mut st = CmaState::new(vec![0.5; 2], 0.3, 4, None);
    let mut rng = Rng::new(1);
    let (xs, _) = st.ask(&mut rng);
    // nepotpuna generacija: 2 od 4 tačaka — ne sme tiho promeniti stanje
    st.tell(&xs[..2], &[0.0, 1.0]);
}

#[test]
#[should_panic(expected = "dimension")]
fn pl07f_cma_state_rejects_wrong_point_dimension() {
    let mut st = CmaState::new(vec![0.5; 2], 0.3, 4, None);
    let mut rng = Rng::new(1);
    let (xs, _) = st.ask(&mut rng);
    let bad: Vec<Vec<f64>> = xs.iter().map(|_| vec![0.5; 3]).collect();
    st.tell(&bad, &[0.0; 4]);
}

#[test]
fn pl07g_cma_state_accepts_full_generation_and_documents_nonfinite_fitness_policy() {
    let mut st = CmaState::new(vec![0.5; 2], 0.3, 4, None);
    let mut rng = Rng::new(7);
    let (xs, _) = st.ask(&mut rng);
    assert_eq!(xs.len(), 4);
    // NaN i +inf su dozvoljene fitness vrednosti (sortiraju se kao najgore po total_cmp);
    // best_f prati samo finite minimum.
    let fs = [1.0, f64::NAN, f64::INFINITY, 0.5];
    let stop = st.tell(&xs, &fs);
    assert!(!stop);
    assert_eq!(st.best_f(), 0.5);
    assert_eq!(st.generation(), 1);
    // isti seed + iste potpune generacije => isto stanje
    let mut a = CmaState::new(vec![0.5; 2], 0.3, 4, None);
    let mut b = CmaState::new(vec![0.5; 2], 0.3, 4, None);
    let mut r1 = Rng::new(9);
    let mut r2 = Rng::new(9);
    for _ in 0..3 {
        let (xa, _) = a.ask(&mut r1);
        let (xb, _) = b.ask(&mut r2);
        assert_eq!(xa, xb);
        let fs: Vec<f64> = xa.iter().map(|x| x.iter().map(|v| v * v).sum()).collect();
        a.tell(&xa, &fs);
        b.tell(&xb, &fs);
    }
    assert_eq!(a.best_f().to_bits(), b.best_f().to_bits());
}
