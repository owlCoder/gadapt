//! Opt-in `elite_reevaluation` and `median_of_repeats` through the public API.
use gadapt::{
    run_portfolio, ExitCriterion, FinalReevaluation, FinalReevaluationSamples, GAError,
    GenerationView, GeneticHooks, PortfolioParams, RunEvent, RunResult, ScenarioMode,
    ScenarioObjective, ScenarioOutcome, Variable, GA,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn reeval() -> Option<FinalReevaluation> {
    Some(FinalReevaluation {
        reserve_fraction: 0.1,
        top_k: 8,
        samples: FinalReevaluationSamples::SplitReserve,
    })
}

fn sphere(x: &[f64]) -> f64 {
    x.iter().map(|v| (v - 1.0).powi(2)).sum()
}

/// Sphere in which every 17th call reports a grossly wrong, very good value.
fn gross_run(seed: u64, elites: usize, median: bool) -> (RunResult, f64) {
    let mut calls = 0usize;
    let mut ga = GA::new(move |x: &[f64]| {
        calls += 1;
        if calls % 17 == 0 {
            -1e9
        } else {
            sphere(x)
        }
    });
    ga.options.seed = seed;
    ga.options.max_evaluations = Some(3_000);
    // The default stopping rule ends a run whose cost stops falling.
    ga.options.exit_criterion = ExitCriterion::Evaluations;
    ga.options.timeout = None;
    ga.options.elite_reevaluation = elites;
    ga.options.median_of_repeats = median;
    ga.options.final_reevaluation = reeval();
    for _ in 0..3 {
        ga.add(-5.0, 5.0, None).unwrap();
    }
    let result = ga.execute().unwrap();
    let truth = sphere(&result.result_values);
    (result, truth)
}

#[test]
fn elite_reevaluation_with_the_median_is_not_held_by_lucky_measurements() {
    let (mut plain, mut robust) = (0.0, 0.0);
    for seed in 1..=8 {
        let (_, a) = gross_run(seed, 0, false);
        let (result, b) = gross_run(seed, 16, true);
        assert_eq!(result.objective_evaluations, 3_000);
        assert!(b < 1.0, "seed {seed}: {b}");
        plain += a;
        robust += b;
    }
    assert!(robust * 5.0 < plain, "robust {robust}, plain {plain}");
}

#[test]
fn every_generation_starts_by_measuring_the_best_point_again() {
    type Log = Rc<RefCell<Vec<(Vec<f64>, f64)>>>;
    let log: Log = Rc::default();
    let ends: Rc<RefCell<Vec<usize>>> = Rc::default();
    let (inner, seen) = (log.clone(), ends.clone());
    let mut ga = GA::new(move |x: &[f64]| {
        let value = sphere(x);
        inner.borrow_mut().push((x.to_vec(), value));
        value
    });
    ga.options.max_evaluations = Some(600);
    ga.options.number_of_generations = Some(100_000);
    ga.options.population_size = 16;
    ga.options.probe_cost_function = false;
    ga.options.elite_reevaluation = 3;
    ga.set_event_listener(move |event| {
        if let RunEvent::Generation {
            objective_evaluations,
            ..
        } = event
        {
            seen.borrow_mut().push(objective_evaluations);
        }
    });
    for _ in 0..3 {
        ga.add(-5.0, 5.0, None).unwrap();
    }
    let result = ga.execute().unwrap();
    assert_eq!(result.objective_evaluations, 600);
    let log = log.borrow();
    assert_eq!(log.len(), 600);
    // The first cohort, then the end of every generation.
    let mut starts = vec![16];
    starts.extend(ends.borrow().iter().copied());
    assert!(starts.len() > 10);
    for &start in starts.iter().filter(|&&s| s + 3 <= 600) {
        let best = log[..start]
            .iter()
            .map(|c| c.1)
            .fold(f64::INFINITY, f64::min);
        let again = &log[start];
        assert_eq!(again.1, best, "generation starting at call {start}");
        for (point, _) in &log[start..start + 3] {
            assert!(log[..start].iter().any(|c| &c.0 == point));
        }
    }
}

/// Records whether the elites a generation starts with are ordered by score.
struct Order(Rc<RefCell<Vec<bool>>>);

impl GeneticHooks for Order {
    fn exit(&mut self, view: GenerationView<'_>) -> bool {
        let scores: Vec<f64> = view.ranked.iter().filter_map(|c| c.score).collect();
        let objectives: Vec<f64> = view.ranked.iter().filter_map(|c| c.objective).collect();
        let sorted = scores.windows(2).all(|w| w[0] <= w[1]);
        self.0.borrow_mut().push(sorted && scores == objectives);
        false
    }
}

#[test]
fn a_generation_breeds_from_the_elites_in_their_new_order() {
    let seen: Rc<RefCell<Vec<bool>>> = Rc::default();
    let mut calls = 0usize;
    // Noise that changes the order of the elites in most generations.
    let mut ga = GA::new(move |x: &[f64]| {
        calls += 1;
        sphere(x) + (calls % 7) as f64
    });
    ga.options.max_evaluations = Some(800);
    ga.options.exit_criterion = ExitCriterion::Evaluations;
    ga.options.population_size = 16;
    ga.options.elite_reevaluation = 8;
    ga.set_hooks(Order(seen.clone()));
    for _ in 0..3 {
        ga.add(-5.0, 5.0, None).unwrap();
    }
    ga.execute().unwrap();
    let seen = seen.borrow();
    assert!(seen.len() > 10 && seen.iter().all(|&ok| ok), "{seen:?}");
}

/// Point and value of one call, as bits.
type Call = (Vec<u64>, u64);

/// Points and values of every call of one run; `noise` is added to the value of each call.
fn traced(elites: usize, on_noise: bool, noise: fn(usize) -> f64) -> Vec<Call> {
    let calls: Rc<RefCell<Vec<Call>>> = Rc::default();
    let inner = calls.clone();
    let mut ga = GA::new(move |x: &[f64]| {
        let value = sphere(x) + noise(inner.borrow().len());
        let point = x.iter().map(|v| v.to_bits()).collect();
        inner.borrow_mut().push((point, value.to_bits()));
        value
    });
    ga.options.max_evaluations = Some(1_200);
    ga.options.exit_criterion = ExitCriterion::Evaluations;
    ga.options.number_of_generations = Some(100_000);
    ga.options.timeout = None;
    ga.options.population_size = 16;
    ga.options.elite_reevaluation = elites;
    ga.options.elite_reevaluation_on_noise = on_noise;
    for _ in 0..3 {
        ga.add(-5.0, 5.0, None).unwrap();
    }
    ga.execute().unwrap();
    let trace = calls.borrow().clone();
    trace
}

#[test]
fn without_noise_only_the_best_individual_is_measured_again() {
    let quiet = |_: usize| 0.0;
    let waiting = traced(8, true, quiet);
    assert_eq!(waiting, traced(1, false, quiet));
    assert_ne!(waiting, traced(8, false, quiet));
}

#[test]
fn once_a_repeated_value_differs_the_whole_number_is_measured_again() {
    let noisy = |call: usize| (call % 7) as f64 * 1e-3;
    let waiting = traced(8, true, noisy);
    let one = traced(1, false, noisy);
    let all = traced(8, false, noisy);
    assert_eq!(waiting.len(), 1_200);
    assert_ne!(waiting, one);
    assert_ne!(waiting, all);
    // Calls that measure a point already measured: close to those of the fixed number.
    let repeats = |trace: &[Call]| {
        let points: std::collections::HashSet<_> = trace.iter().map(|c| &c.0).collect();
        trace.len() - points.len()
    };
    assert!(
        repeats(&waiting) * 10 > repeats(&all) * 8,
        "{} {}",
        repeats(&waiting),
        repeats(&all)
    );
    assert!(repeats(&waiting) > repeats(&one) * 3);
}

#[test]
fn the_median_also_scores_the_final_reevaluation() {
    let (with, truth) = gross_run(1, 0, true);
    let (without, _) = gross_run(1, 0, false);
    let means = |r: &RunResult| r.final_reevaluation.clone().expect("report").means;
    // About two of the 37 samples of a finalist are grossly wrong.
    assert!(means(&with).iter().all(|&m| m >= 0.0), "{:?}", means(&with));
    assert!(means(&without).iter().any(|&m| m < -1e6));
    assert_eq!(with.best_objective, Some(truth));
}

#[test]
fn the_result_does_not_depend_on_the_number_of_threads() {
    let run = |threads: Option<usize>| {
        let mut ga = GA::new_shared(sphere);
        ga.options.max_evaluations = Some(1_500);
        ga.options.number_of_generations = Some(100_000);
        ga.options.timeout = None;
        ga.options.elite_reevaluation = 8;
        ga.options.median_of_repeats = true;
        ga.options.final_reevaluation = reeval();
        ga.options.evaluation_threads = threads;
        for _ in 0..4 {
            ga.add(-5.0, 5.0, None).unwrap();
        }
        let r = ga.execute().unwrap();
        (r.result_values, r.best_objective, r.objective_evaluations)
    };
    let one = run(None);
    assert_eq!(one.2, 1_500);
    assert_eq!(one, run(Some(4)));
}

#[test]
fn invalid_combinations_are_rejected_before_any_call() {
    type Change = fn(&mut gadapt::Options);
    let cases: [(&str, Change); 5] = [
        ("number of elites", |o| o.elite_reevaluation = 33),
        ("cache_evaluations", |o| {
            o.elite_reevaluation = 1;
            o.cache_evaluations = true;
        }),
        ("reliability_mode", |o| {
            o.elite_reevaluation = 1;
            o.reliability_mode = true;
            o.acceptable_cost = Some(0.0);
        }),
        ("median_of_repeats requires", |o| o.median_of_repeats = true),
        ("elite_reevaluation_on_noise requires", |o| {
            o.elite_reevaluation_on_noise = true
        }),
    ];
    for (needle, change) in cases {
        let calls = Rc::new(RefCell::new(0));
        let inner = calls.clone();
        let mut ga = GA::new(move |x: &[f64]| {
            *inner.borrow_mut() += 1;
            sphere(x)
        });
        ga.options.max_evaluations = Some(500);
        change(&mut ga.options);
        ga.add(-5.0, 5.0, None).unwrap();
        let error = ga.execute().unwrap_err();
        assert!(matches!(error, GAError::Configuration(_)), "{error}");
        assert!(error.to_string().contains(needle), "{needle}: {error}");
        assert_eq!(*calls.borrow(), 0);
    }
}

#[test]
fn a_scenario_objective_is_rejected_before_any_call() {
    let calls = Cell::new(0usize);
    let suite = ScenarioObjective::new(
        vec!["a".to_string(), "b".to_string()],
        100,
        ScenarioMode::Full,
        |xs: &[f64], _: &str| {
            calls.set(calls.get() + 1);
            ScenarioOutcome::Measured {
                objective: sphere(xs),
                violation: 0.0,
            }
        },
        || calls.get(),
    )
    .unwrap();
    let mut ga = GA::with_scenarios(suite);
    ga.options.max_evaluations = Some(100);
    ga.options.elite_reevaluation = 1;
    ga.add(-5.0, 5.0, None).unwrap();
    let error = ga.execute().unwrap_err();
    assert!(error.to_string().contains("scenario"), "{error}");
    assert_eq!(calls.get(), 0);
}

#[test]
fn the_portfolio_passes_the_option_to_its_genetic_arm() {
    let vars = [
        Variable::new(-5.0, 5.0, None).unwrap(),
        Variable::new(-5.0, 5.0, None).unwrap(),
    ];
    let run = |elites: usize, median: bool| {
        let mut params = PortfolioParams::s1_preset(3, 2_000);
        params.ga_options.elite_reevaluation = elites;
        params.ga_options.median_of_repeats = median;
        let mut calls: Vec<Vec<f64>> = Vec::new();
        let mut objective = |x: &[f64]| {
            calls.push(x.to_vec());
            sphere(x)
        };
        let out = run_portfolio(&mut objective, &vars, &params);
        (out, calls)
    };
    let (_, plain) = run(0, false);
    let (out, with) = run(16, true);
    assert_eq!((out.unwrap().evaluations, with.len()), (2_000, 2_000));
    assert_ne!(plain, with);
    let (rejected, calls) = run(0, true);
    assert!(rejected.is_err() && calls.is_empty());
}

/// What a run does, in order: the hooks and the objective calls.
#[derive(Clone, Debug, PartialEq)]
enum Event {
    Start(usize),
    Exit(usize),
    Final,
    Call(Vec<u64>),
}

struct Announce(Rc<RefCell<Vec<Event>>>);

impl GeneticHooks for Announce {
    fn generation_start(&mut self, generation: usize) {
        self.0.borrow_mut().push(Event::Start(generation));
    }

    fn final_reevaluation_start(&mut self) {
        self.0.borrow_mut().push(Event::Final);
    }

    fn exit(&mut self, view: GenerationView<'_>) -> bool {
        self.0
            .borrow_mut()
            .push(Event::Exit(view.completed_generations));
        false
    }
}

fn announced(elites: usize, finals: bool, hooks: bool) -> (Vec<Event>, RunResult) {
    let events: Rc<RefCell<Vec<Event>>> = Rc::default();
    let inner = events.clone();
    let mut calls = 0usize;
    let mut ga = GA::new(move |x: &[f64]| {
        calls += 1;
        let point = x.iter().map(|v| v.to_bits()).collect();
        inner.borrow_mut().push(Event::Call(point));
        sphere(x) + (calls % 7) as f64
    });
    ga.options.max_evaluations = Some(800);
    ga.options.exit_criterion = ExitCriterion::Evaluations;
    ga.options.timeout = None;
    ga.options.population_size = 16;
    ga.options.probe_cost_function = false;
    ga.options.elite_reevaluation = elites;
    ga.options.final_reevaluation = if finals { reeval() } else { None };
    if hooks {
        ga.set_hooks(Announce(events.clone()));
    }
    for _ in 0..3 {
        ga.add(-5.0, 5.0, None).unwrap();
    }
    let result = ga.execute().unwrap();
    let events = events.borrow().clone();
    (events, result)
}

#[test]
fn a_generation_is_announced_before_its_first_call() {
    let (events, result) = announced(4, true, true);
    let starts: Vec<usize> = events
        .iter()
        .filter_map(|e| match e {
            Event::Start(g) => Some(*g),
            _ => None,
        })
        .collect();
    assert!(starts.len() > 10);
    assert_eq!(starts, (1..=starts.len()).collect::<Vec<_>>());
    for &g in &starts {
        let at = events.iter().position(|e| *e == Event::Start(g)).unwrap();
        let exit = at
            + events[at..]
                .iter()
                .position(|e| *e == Event::Exit(g - 1))
                .unwrap();
        // between the two there are only points measured again
        assert!(exit > at + 1, "generation {g}");
        for event in &events[at + 1..exit] {
            assert!(matches!(event, Event::Call(_)) && events[..at].contains(event));
        }
    }
    let last = events.iter().position(|e| *e == Event::Final).unwrap();
    assert_eq!(events.iter().filter(|e| **e == Event::Final).count(), 1);
    let report = result.final_reevaluation.unwrap();
    let samples: usize = report.samples_per_candidate.iter().sum();
    assert_eq!(events.len() - last - 1, samples);
    assert!(events[last..]
        .iter()
        .skip(1)
        .all(|e| matches!(e, Event::Call(_))));
}

#[test]
fn without_a_final_reevaluation_only_generations_are_announced() {
    let (events, _) = announced(0, false, true);
    assert!(!events.contains(&Event::Final));
    // nothing is measured again, so a generation starts and goes on to its boundary
    let at = events.iter().position(|e| *e == Event::Start(1)).unwrap();
    assert_eq!(events[at + 1], Event::Exit(0));
}

#[test]
fn listening_to_the_announcements_changes_nothing() {
    let (with, a) = announced(4, true, true);
    let (without, b) = announced(4, true, false);
    let calls: Vec<Event> = with
        .into_iter()
        .filter(|e| matches!(e, Event::Call(_)))
        .collect();
    assert_eq!(calls, without);
    assert_eq!(a.result_values, b.result_values);
}
