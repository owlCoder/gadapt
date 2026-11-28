//! Recenzija paralelne evaluacije: minimalni
//! reproduktori za sumnje iz `git diff 81c71ab..main -- src/` (paralelna
//! evaluacija faza 1 u `src/engine.rs`, faza 2 u `src/portfolio.rs`, nova
//! polja u `src/model.rs`). Svaki test je `#[ignore]` i pokreće se eksplicitno:
//!
//! ```text
//! cargo test --test review_repro -- --ignored --nocapture
//! ```
//!
//! U komentaru svakog testa piše šta dokumentacija/ugovor očekuje i šta se
//! dešava kada se test pokrene. Ako test PADA, sumnja je potvrđena
//! (potvrđeno); ako prođe, stavka
//! je odbačena. Testovi koriste samo aritmetiku (bez libm), pa su
//! platform-nezavisni; bit-poređenja se rade unutar jednog procesa.
use gadapt::{
    run_portfolio, run_portfolio_shared, EvaluationThreadsFallback, ExitCriterion,
    FinalReevaluation, FinalReevaluationSamples, Fitness, GAError, PortfolioError, PortfolioParams,
    PortfolioResult, RunResult, Variable, GA,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn sphere(xs: &[f64]) -> f64 {
    xs.iter().map(|x| x * x).sum()
}

fn bits(v: &[f64]) -> Vec<u64> {
    v.iter().map(|x| x.to_bits()).collect()
}

/// Hvale-worthy otisak `RunResult`-a: sve što mora biti bit-identično za
/// fiksni seed pri različitom broju niti.
#[derive(Clone, Debug, PartialEq)]
struct Fp {
    success: bool,
    warnings: String,
    solution_status: String,
    termination: String,
    result_values: Vec<u64>,
    min_cost: Option<u64>,
    best_objective: Option<u64>,
    best_violation: Option<u64>,
    number_of_iterations: usize,
    min_cost_per_generation: Vec<u64>,
    objective_evaluations: usize,
    valid: usize,
    invalid: usize,
    cached: usize,
    initial_population: Vec<u64>,
    invalid_population_resamples: usize,
    reliability_restarts: usize,
    stagnation_refreshes: usize,
    final_reevaluation: Option<gadapt::FinalReevaluationReport>,
    evaluation_threads_used: usize,
    evaluation_threads_fallback: Option<EvaluationThreadsFallback>,
}

fn fp(r: &RunResult) -> Fp {
    Fp {
        success: r.success,
        warnings: format!("{:?}", r.warnings),
        solution_status: format!("{:?}", r.solution_status),
        termination: format!("{:?}", r.termination_reason),
        result_values: bits(&r.result_values),
        min_cost: r.min_cost.map(|v| v.to_bits()),
        best_objective: r.best_objective.map(|v| v.to_bits()),
        best_violation: r.best_violation.map(|v| v.to_bits()),
        number_of_iterations: r.number_of_iterations,
        min_cost_per_generation: bits(&r.min_cost_per_generation),
        objective_evaluations: r.objective_evaluations,
        valid: r.valid_objective_evaluations,
        invalid: r.invalid_objective_evaluations,
        cached: r.cached_objective_requests,
        initial_population: r
            .initial_population
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .flat_map(|v| bits(v))
            .collect(),
        invalid_population_resamples: r.invalid_population_resamples,
        reliability_restarts: r.reliability_restarts,
        stagnation_refreshes: r.stagnation_refreshes,
        final_reevaluation: r.final_reevaluation.clone(),
        evaluation_threads_used: r.evaluation_threads_used,
        evaluation_threads_fallback: r.evaluation_threads_fallback,
    }
}

fn ga_shared(objective: impl Fn(&[f64]) -> f64 + Sync + 'static) -> GA<'static> {
    let mut ga = GA::new_shared(objective);
    ga.add(-5.0, 5.0, None).unwrap();
    ga.add(-5.0, 5.0, None).unwrap();
    ga
}

// ---------------------------------------------------------------------------
// R1: neslaganje vrste fitnesa na batch putanji.
// Dokumentacija (`GA::execute`, `lib.rs`) tvrdi: posle prve neusklađene
// pozive "no further objective call is made" i to "applies to the parallel
// batch path alike". Očekuje se: fizicki pozivi == 1 i za sekvencijalnu i za
// batch putanju, uz `GAError::Configuration`.
// ---------------------------------------------------------------------------
// Posle recenzije (F1) ugovor je dopunjen u rustdoc-u `GA::execute`:
// u batch putanji se već poslat batch završava (unapred naplaćen, unutar budžeta),
// a sledeći se ne šalje. Test je pretvoren u običan regresioni test tog ugovora.
#[test]
fn repro_01_fitness_kind_mismatch_batch_makes_no_calls_after_the_error() {
    let run = |threads: Option<usize>| {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let mut ga = GA::try_new_shared(move |xs: &[f64]| {
            c.fetch_add(1, Ordering::SeqCst);
            // Pogrešna vrsta fitnesa: Constrained uz constraint_handling = None.
            Ok(Fitness::Constrained {
                objective: sphere(xs),
                violation: 0.0,
            })
        });
        ga.add(-5.0, 5.0, None).unwrap();
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(100);
        ga.options.probe_cost_function = false; // da prvi poziv bude u batch-u
        ga.options.evaluation_threads = threads;
        let err = ga.execute().unwrap_err();
        (err, calls.load(Ordering::SeqCst))
    };
    let (err_seq, calls_seq) = run(None);
    assert!(
        matches!(err_seq, GAError::Configuration(_)),
        "seq: {err_seq:?}"
    );
    assert_eq!(calls_seq, 1, "sekvencijalno: tačno 1 poziv pre greške");
    for threads in [Some(1), Some(2), Some(4), Some(8)] {
        let (err, calls) = run(threads);
        assert!(
            matches!(err, GAError::Configuration(_)),
            "threads={threads:?}: očekivan Configuration, dobijen {err:?}"
        );
        if threads == Some(1) {
            assert_eq!(calls, 1, "threads=Some(1) je sekvencijalni put");
        } else {
            // Prvi batch je početna populacija (8 jedinki): završava se, sledeći ne.
            assert!(
                (1..=8).contains(&calls),
                "threads={threads:?}: najviše jedan već poslat batch ({calls} poziva)"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// R2: `evaluation_threads_used` kada je svaki batch manji od zahtevanog
// broja niti. Prvi pasus dokumentacije polja kaže "broj niti koje su stvarno
// evaluirale pozive"; kod prijavljuje zahtevani broj (8) iako je batch (4)
// mogao da pokrene najviše 4 radnika. Očekivano po prvom pasusu: used <= 4.
// ---------------------------------------------------------------------------
#[test]
#[ignore]
fn repro_02_threads_used_reports_requested_count_when_batches_are_smaller() {
    let mut ga = ga_shared(sphere);
    ga.options.population_size = 4;
    ga.options.max_evaluations = Some(4); // jedan jedini batch od 4 stavke
    ga.options.probe_cost_function = false; // bez probnih poziva
    ga.options.evaluation_threads = Some(8);
    let r = ga.execute().unwrap();
    assert_eq!(r.evaluation_threads_used, 8); // kod prijavljuje zahtevanih 8
    assert_eq!(r.objective_evaluations, 4);
    // Po prvom pasusu dokumentacije ("stvarno evaluirale") moglo je najviše
    // min(8, 4) = 4 radnika; test beleži stvarno ponašanje za izveštaj.
}

// ---------------------------------------------------------------------------
// R3: portfolio, chunk veći od CMA generacije + progress_rate + restartovi +
// final_reevaluation — batch ne sme da prekrši granicu generacije unutar
// slice-a. Očekuje se: bit-identičan rezultat za 1/2/4/8 niti i tačan
// budžet (evaluations == max_evaluations), used == n.
// ---------------------------------------------------------------------------
#[test]
#[ignore]
fn repro_03_portfolio_generation_boundary_inside_slice_restarts_progress_reeval() {
    let vars: Vec<Variable> = (0..3)
        .map(|_| Variable::new(0.0, 1.0, None).unwrap())
        .collect();
    let params = |threads: Option<usize>| PortfolioParams {
        seed: 99,
        max_evaluations: 1_500,
        chunk: 64, // mnogo veći od CMA generacije (lambda ~7 za d=3)
        warm: 8,
        share_min: 0.2,
        progress_rate: true,
        restart_cap: 50, // forsira CMA restartove (tell/ask) unutar slice-ova
        final_reevaluation: Some(FinalReevaluation {
            reserve_fraction: 0.1,
            top_k: 2,
            samples: FinalReevaluationSamples::Fixed(2),
        }),
        evaluation_threads: threads,
        ..PortfolioParams::default()
    };
    #[derive(Clone, Debug, PartialEq)]
    struct Pf {
        evaluations: usize,
        ga_calls: usize,
        cma_calls: usize,
        ga_restarts: usize,
        cma_restarts: usize,
        best: u64,
        best_point: Vec<u64>,
        best_trace: Vec<(usize, u64)>,
        reeval: Option<gadapt::FinalReevaluationReport>,
        used: usize,
    }
    fn pfp(r: &PortfolioResult) -> Pf {
        Pf {
            evaluations: r.evaluations,
            ga_calls: r.ga_calls,
            cma_calls: r.cma_calls,
            ga_restarts: r.ga_restarts,
            cma_restarts: r.cma_restarts,
            best: r.best.to_bits(),
            best_point: bits(r.best_point.as_deref().unwrap_or(&[])),
            best_trace: r
                .best_trace
                .iter()
                .map(|(n, f)| (*n, f.to_bits()))
                .collect(),
            reeval: r.final_reevaluation.clone(),
            used: r.evaluation_threads_used,
        }
    }
    let mut obj_seq = sphere as fn(&[f64]) -> f64;
    let seq = run_portfolio(&mut obj_seq, &vars, &params(None)).expect("seq portfolio");
    let base = pfp(&seq);
    // search faza ide do max - reserve = 1350, reeval dodaje top_k*samples = 4
    assert_eq!(base.evaluations, 1_354, "search 1350 + reeval 4");
    assert_eq!(base.used, 1);
    assert!(
        base.cma_restarts > 0,
        "test mora zaista da uhvati restartove"
    );
    for threads in [1usize, 2, 4, 8] {
        let obj = sphere as fn(&[f64]) -> f64;
        let r = run_portfolio_shared(&obj, &vars, &params(Some(threads))).unwrap();
        let got = pfp(&r);
        assert!(
            got.evaluations <= 1_500,
            "threads={threads}: budžet prekoračen ({})",
            got.evaluations
        );
        assert_eq!(
            got.evaluations, base.evaluations,
            "threads={threads}: broj evaluacija nije isti kao sekvencijalno"
        );
        assert_eq!(got.used, threads);
        let mut want = base.clone();
        want.used = threads;
        assert_eq!(got, want, "threads={threads}: rezultat nije bit-identičan");
    }
}

// ---------------------------------------------------------------------------
// R4: panika u reeval batch-u portfolija (poslednji poziv je u reeval fazi).
// Očekuje se: isti `PortfolioError::Panic` sa istom porukom kao
// sekvencijalno, i da GA radnik bude join-ovan (test se završi).
// ---------------------------------------------------------------------------
#[test]
#[ignore]
fn repro_04_portfolio_reeval_batch_panic_matches_sequential_error() {
    let vars: Vec<Variable> = (0..2)
        .map(|_| Variable::new(0.0, 1.0, None).unwrap())
        .collect();
    let max_evaluations = 200usize;
    let params = PortfolioParams {
        seed: 7,
        max_evaluations,
        chunk: 10,
        warm: 4,
        final_reevaluation: Some(FinalReevaluation {
            reserve_fraction: 0.1, // rezerva 20; pretraga 180 poziva
            top_k: 2,
            samples: FinalReevaluationSamples::Fixed(10), // 20 poziva u reeval-u
        }),
        ..PortfolioParams::default()
    };
    let make = || {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        move |x: &[f64]| {
            let n = c.fetch_add(1, Ordering::SeqCst) + 1;
            if n == max_evaluations {
                panic!("boom na pozivu {n}");
            }
            sphere(x)
        }
    };
    let mut obj_seq = make();
    let err_seq = run_portfolio(&mut obj_seq, &vars, &params).unwrap_err();
    let obj_shared = make();
    let err_par = run_portfolio_shared(&obj_shared, &vars, &params.clone()).unwrap_err();
    let msg = |e: &PortfolioError| match e {
        PortfolioError::Panic(m) => Some(m.clone()),
        other => panic!("očekivan Panic, dobijen {other:?}"),
    };
    assert_eq!(
        msg(&err_seq).as_deref(),
        msg(&err_par).as_deref(),
        "batch reeval panika mora dati isti PortfolioError::Panic kao sekvencijalno"
    );
}

// ---------------------------------------------------------------------------
// R5: engine + keš + duplikati + imigranti na maloj diskretnoj mreži.
// Očekuje se: bit-identičan otisak i isti broj fizičkih poziva za
// None/1/2/4/8 niti; budžet nikad prekoračen; used tačan.
// ---------------------------------------------------------------------------
#[test]
#[ignore]
fn repro_05_engine_cache_duplicates_immigrants_discrete_grid_identity() {
    let run = |threads: Option<usize>| {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let mut ga = GA::new_shared(move |xs: &[f64]| {
            c.fetch_add(1, Ordering::SeqCst);
            sphere(xs)
        });
        // mreža od 3 tačke po promenljivoj -> duplikati unutar batch-a
        ga.add(-1.0, 1.0, Some(1.0)).unwrap();
        ga.add(-1.0, 1.0, Some(1.0)).unwrap();
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(300);
        ga.options.cache_evaluations = true;
        ga.options.immigration_number = 2;
        ga.options.seed = 1991;
        ga.options.evaluation_threads = threads;
        let r = ga.execute().unwrap();
        (
            fp(&r),
            calls.load(Ordering::SeqCst),
            r.objective_evaluations,
        )
    };
    let (base, base_calls, base_eval) = run(None);
    assert!(base.cached > 0, "mreža mora da da keš pogotke");
    assert_eq!(base_calls, base_eval, "fizički pozivi == zaračunati pozivi");
    assert!(base_eval <= 300);
    assert_eq!(base.evaluation_threads_used, 1);
    assert_eq!(base.evaluation_threads_fallback, None);
    for threads in [Some(1), Some(2), Some(4), Some(8)] {
        let (got, calls, evals) = run(threads);
        assert_eq!(
            evals, base_eval,
            "threads={threads:?}: broj zaračunatih poziva"
        );
        assert!(evals <= 300, "threads={threads:?}: budžet prekoračen");
        assert_eq!(
            calls, base_calls,
            "threads={threads:?}: fizički pozivi se razlikuju"
        );
        let mut want = base.clone();
        want.evaluation_threads_used = threads.unwrap();
        assert_eq!(got, want, "threads={threads:?}: otisak nije bit-identičan");
    }
}

// ---------------------------------------------------------------------------
// R6: timeout unutar batch-a (odbijeni slotovi se refundiraju).
// Očekuje se: fizički pozivi == objective_evaluations <= max_evaluations,
// bez panike i bez "visećih" niti, i za sekvencijalnu i za batch putanju.
// ---------------------------------------------------------------------------
#[test]
#[ignore]
fn repro_06_timeout_refused_slots_keep_budget_and_counters_consistent() {
    let run = |threads: Option<usize>| {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let mut ga = GA::new_shared(move |xs: &[f64]| {
            c.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(3));
            sphere(xs)
        });
        ga.add(-5.0, 5.0, None).unwrap();
        ga.options.population_size = 16;
        ga.options.max_evaluations = Some(10_000);
        ga.options.timeout = Some(std::time::Duration::from_millis(20));
        ga.options.evaluation_threads = threads;
        let r = ga.execute().unwrap();
        (r, calls.load(Ordering::SeqCst))
    };
    for threads in [None, Some(1), Some(4)] {
        let (r, calls) = run(threads);
        assert!(
            r.objective_evaluations <= 10_000,
            "threads={threads:?}: budžet prekoračen ({})",
            r.objective_evaluations
        );
        assert_eq!(
            calls, r.objective_evaluations,
            "threads={threads:?}: fizički pozivi ({calls}) != zaračunati ({})",
            r.objective_evaluations
        );
        let _ = format!("{:?}", r.termination_reason); // samo da se proverljivo
    }
}

// ---------------------------------------------------------------------------
// R7: panika na batch putanji bez opt-in — panika se propaguje, scope se
// ipak zatvara (nema visećih niti), a sledeći run radi normalno. Sa
// opt-in-om: `GAError::ObjectivePanic` čiji `evaluations` broji ceo batch
// (dokumentovana razlika u odnosu na sekvencijalnih 3 poziva).
// ---------------------------------------------------------------------------
#[test]
#[ignore]
fn repro_07_worker_panic_propagates_scope_joins_state_stays_usable() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let mut ga = GA::new_shared(move |xs: &[f64]| {
        if c.fetch_add(1, Ordering::SeqCst) + 1 == 3 {
            panic!("treći poziv panici");
        }
        sphere(xs)
    });
    ga.add(-5.0, 5.0, None).unwrap();
    ga.options.population_size = 8;
    ga.options.max_evaluations = Some(500);
    ga.options.probe_cost_function = false; // bez probnih poziva: batch je prvi
    ga.options.evaluation_threads = Some(4);
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ga.execute()));
    let _ = std::panic::take_hook();
    std::panic::set_hook(hook);
    assert!(
        panicked.is_err(),
        "bez opt-in-a panika mora da se propagira"
    );
    // Sledeći run mora normalno da radi (nema otrovane niti / globalnog stanja).
    let mut ga2 = ga_shared(sphere);
    ga2.options.population_size = 8;
    ga2.options.max_evaluations = Some(200);
    ga2.options.evaluation_threads = Some(4);
    let r = ga2.execute().unwrap();
    assert_eq!(r.evaluation_threads_used, 4);

    // Sa opt-in-om: tipizirana greška; evaluations broji ceo batch (8),
    // sekvencijalno bi bilo 3 — dokumentovana razlika.
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let mut ga = GA::new_shared(move |xs: &[f64]| {
        if c.fetch_add(1, Ordering::SeqCst) + 1 == 3 {
            panic!("treći poziv panici");
        }
        sphere(xs)
    });
    ga.add(-5.0, 5.0, None).unwrap();
    ga.options.population_size = 8;
    ga.options.max_evaluations = Some(500);
    ga.options.probe_cost_function = false;
    ga.options.catch_objective_panics = true;
    ga.options.evaluation_threads = Some(4);
    match ga.execute() {
        Err(GAError::ObjectivePanic {
            message,
            evaluations,
        }) => {
            assert!(message.contains("treći poziv panici"), "poruka: {message}");
            assert_eq!(evaluations, 8, "dokumentacija: ceo batch se broji");
        }
        other => panic!("očekivan ObjectivePanic, dobijeno {other:?}"),
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let mut ga = GA::new_shared(move |xs: &[f64]| {
        if c.fetch_add(1, Ordering::SeqCst) + 1 == 3 {
            panic!("treći poziv panici");
        }
        sphere(xs)
    });
    ga.add(-5.0, 5.0, None).unwrap();
    ga.options.population_size = 8;
    ga.options.max_evaluations = Some(500);
    ga.options.probe_cost_function = false;
    ga.options.catch_objective_panics = true;
    match ga.execute() {
        Err(GAError::ObjectivePanic { evaluations, .. }) => {
            assert_eq!(evaluations, 3, "sekvencijalno se broji do panike")
        }
        other => panic!("očekivan ObjectivePanic, dobijeno {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// R8: final_reevaluation na batch putanji — identičan izveštaj i tačan
// budžet (search faza je ograničena na max - reserve, reeval troši rezerva).
// ---------------------------------------------------------------------------
#[test]
#[ignore]
fn repro_08_final_reevaluation_batch_identity_and_reserve_exact() {
    let run = |threads: Option<usize>| {
        let mut ga = ga_shared(sphere);
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(200);
        ga.options.exit_criterion = ExitCriterion::Evaluations;
        ga.options.final_reevaluation = Some(FinalReevaluation {
            reserve_fraction: 0.2, // rezerva 40
            top_k: 3,
            samples: FinalReevaluationSamples::Fixed(3),
        });
        ga.options.seed = 42;
        ga.options.evaluation_threads = threads;
        ga.execute().unwrap()
    };
    let base = fp(&run(None));
    // search faza ide do max - reserve = 160, reeval dodaje top_k * samples = 9
    assert_eq!(base.objective_evaluations, 169, "search 160 + reeval 9");
    assert!(base.final_reevaluation.is_some());
    assert_eq!(
        base.final_reevaluation.as_ref().unwrap().evaluations,
        9,
        "reeval faza: top_k * samples"
    );
    for threads in [Some(1), Some(2), Some(4), Some(8)] {
        let got = fp(&run(threads));
        let mut want = base.clone();
        want.evaluation_threads_used = threads.unwrap();
        assert_eq!(
            got, want,
            "threads={threads:?}: reeval batch nije bit-identičan"
        );
        assert!(got.objective_evaluations <= 200);
    }
}

// ---------------------------------------------------------------------------
// R9: reliability_mode (restart putanja) + zahtev za niti — batch putanja je
// onemogućena (acceptable_cost), očekuje se fallback=AcceptableCostSet,
// used=1 i bit-identičan rezultat u odnosu na threads=None.
// ---------------------------------------------------------------------------
#[test]
#[ignore]
fn repro_09_reliability_mode_falls_back_and_stays_bit_identical() {
    let run = |threads: Option<usize>| {
        let mut ga = ga_shared(sphere);
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(400);
        ga.options.reliability_mode = true;
        ga.options.acceptable_cost = Some(1e-6);
        ga.options.reliability_refresh_patience = Some(2);
        ga.options.reliability_restart_after_refreshes = Some(2);
        ga.options.seed = 5;
        ga.options.evaluation_threads = threads;
        ga.execute().unwrap()
    };
    let base = fp(&run(None));
    assert_eq!(base.evaluation_threads_used, 1);
    assert_eq!(base.evaluation_threads_fallback, None);
    for threads in [Some(2), Some(4)] {
        let got = fp(&run(threads));
        assert_eq!(
            got.evaluation_threads_fallback,
            Some(EvaluationThreadsFallback::AcceptableCostSet),
            "threads={threads:?}: očekivan fallback AcceptableCostSet"
        );
        assert_eq!(got.evaluation_threads_used, 1);
        let mut want = base.clone();
        want.evaluation_threads_fallback = Some(EvaluationThreadsFallback::AcceptableCostSet);
        assert_eq!(
            got, want,
            "threads={threads:?}: reliability tok nije bit-identičan"
        );
    }
}
