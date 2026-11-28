use gadapt::{
    CandidateView, ConstraintMethod, Fitness, GAError, GenerationView, GeneticHooks, Rng,
    ScenarioMode, ScenarioObjective, ScenarioOutcome, Termination, Variable, GA,
};
use std::cell::{Cell, RefCell};
use std::time::Duration;

#[test]
fn large_half_integer_grid_counts_match_python_ties_to_even() {
    // Python DecisionVariable.make_random_value uses round(ratio) when
    // math.isclose accepts it. At this scale its tolerance exceeds 0.5.
    for (maximum, expected) in [
        (500_000_000.5, 500_000_001),
        (500_000_001.5, 500_000_003),
        (999_999_998.5, 999_999_999),
    ] {
        let variable = Variable::new(0.0, maximum, Some(1.0)).unwrap();
        assert_eq!(variable.grid_len(), Some(expected), "max={maximum}");
        assert_eq!(variable.grid_point(expected), None);
        // A nominal last point may round above max (already documented);
        // the preceding point must remain an admissible mesh value.
        assert!(variable.contains(variable.grid_point(expected - 2).unwrap()));
    }
}

struct OrderedZeros<'a> {
    created: usize,
    ranked: &'a RefCell<Vec<f64>>,
    custom_order: bool,
}

impl GeneticHooks for OrderedZeros<'_> {
    fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
        self.created += 1;
        Some(vec![self.created as f64 / 4.0])
    }

    fn ranking_key(&mut self, candidate: CandidateView<'_>) -> Option<f64> {
        self.custom_order.then_some(if candidate.values[0] == 0.25 {
            0.0
        } else {
            -0.0
        })
    }

    fn exit(&mut self, generation: GenerationView<'_>) -> bool {
        *self.ranked.borrow_mut() = generation.ranked.iter().map(|c| c.values[0]).collect();
        true
    }
}

fn check_signed_zero_objective_ties(method: Option<ConstraintMethod>) {
    let ranked = RefCell::new(Vec::new());
    let mut ga = GA::try_new(|xs| {
        let objective = if xs[0] == 0.25 { 0.0 } else { -0.0 };
        Ok(if method.is_some() {
            Fitness::Constrained {
                objective,
                violation: 0.0,
            }
        } else {
            Fitness::Scalar(objective)
        })
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.number_of_generations = Some(1);
    ga.options.constraint_handling = method;
    ga.set_hooks(OrderedZeros {
        created: 0,
        ranked: &ranked,
        custom_order: false,
    });
    let result = ga.execute().unwrap();
    assert_eq!(*ranked.borrow(), vec![0.25, 0.5], "{method:?}");
    assert_eq!(result.result_values, vec![0.25]);
    assert_eq!(result.objective_evaluations, 4);
    assert_eq!(result.termination_reason, Termination::ExternalStop);
}

#[test]
fn signed_zero_scalar_ties_keep_the_first_candidates() {
    check_signed_zero_objective_ties(None);
}

#[test]
fn signed_zero_feasible_ties_keep_the_first_candidates() {
    check_signed_zero_objective_ties(Some(ConstraintMethod::FeasibilityRules));
}

#[test]
fn signed_zero_epsilon_ties_keep_the_first_candidates() {
    check_signed_zero_objective_ties(Some(ConstraintMethod::Epsilon));
}

#[test]
fn signed_zero_custom_ranking_ties_keep_the_first_candidates() {
    let ranked = RefCell::new(Vec::new());
    let mut ga = GA::new(|_| 0.0);
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.set_hooks(OrderedZeros {
        created: 0,
        ranked: &ranked,
        custom_order: true,
    });
    let result = ga.execute().unwrap();
    assert_eq!(*ranked.borrow(), vec![0.25, 0.5]);
    assert_eq!(result.objective_evaluations, 4);
}

#[test]
fn restart_requires_a_nonzero_refresh_percentage_before_any_evaluation() {
    let calls = Cell::new(0);
    let mut ga = GA::new(|_| {
        calls.set(calls.get() + 1);
        1.0
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(40);
    ga.options.acceptable_cost = Some(0.0);
    ga.options.reliability_refresh_patience = Some(1);
    ga.options.reliability_refresh_percentage = 0.0;
    ga.options.reliability_restart_after_refreshes = Some(1);
    assert!(matches!(ga.execute(), Err(GAError::Configuration(_))));
    assert_eq!(calls.get(), 0);
}

#[test]
fn timeout_before_the_first_scenario_does_not_charge_or_admit_a_candidate() {
    struct Initial<'a>(&'a Cell<usize>);
    impl GeneticHooks for Initial<'_> {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            // The first read audits the engine request; the second audits
            // the scenario adapter, after the engine's deadline guard.
            self.0.set(2);
            Some(vec![0.5])
        }
    }
    let reads_until_delay = Cell::new(0);
    let delayed = Cell::new(false);
    let calls = Cell::new(0);
    let objective = ScenarioObjective::new(
        vec!["a".into(), "b".into()],
        2,
        ScenarioMode::Full,
        |_, _| {
            calls.set(calls.get() + 1);
            ScenarioOutcome::Unknown
        },
        || {
            let remaining = reads_until_delay.get();
            if remaining > 0 {
                reads_until_delay.set(remaining - 1);
                if remaining == 1 {
                    std::thread::sleep(Duration::from_millis(100));
                    delayed.set(true);
                }
            }
            calls.get()
        },
    )
    .unwrap();
    let mut ga = GA::with_scenarios(objective);
    ga.add(0.0, 1.0, None).unwrap();
    ga.set_hooks(Initial(&reads_until_delay));
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.capture_initial_population = true;
    ga.options.timeout = Some(Duration::from_millis(50));
    let result = ga.execute().unwrap();
    assert!(
        delayed.get(),
        "the test must cross the inner deadline guard"
    );
    assert_eq!(calls.get(), 0);
    assert_eq!(result.physical_evaluations, Some(0));
    assert_eq!(result.objective_evaluations, 0);
    assert_eq!(result.invalid_objective_evaluations, 0);
    assert_eq!(result.initial_population, Some(vec![]));
    assert_eq!(result.termination_reason, Termination::Timeout);
}

#[test]
fn scenario_pair_limits_keep_paid_unknowns_distinct_from_measurements() {
    for (objective, violation, complete) in
        [(1e150, 0.0, true), (1e151, 0.0, false), (0.0, 1e151, false)]
    {
        let calls = Cell::new(0);
        let mut source = ScenarioObjective::new(
            vec!["a".into(), "b".into()],
            2,
            ScenarioMode::Full,
            |_, _| {
                calls.set(calls.get() + 1);
                ScenarioOutcome::Measured {
                    objective,
                    violation,
                }
            },
            || calls.get(),
        )
        .unwrap();
        let trial = source.evaluate_candidate(&[0.5]).unwrap().unwrap();
        assert_eq!(calls.get(), 2);
        assert_eq!(trial.actual_calls, 2);
        assert_eq!(trial.fitness.is_some(), complete);
        assert_eq!(source.summary().complete_candidates, usize::from(complete));
        if !complete {
            assert_eq!(trial.status, gadapt::PhysicalStatus::NumericallyUnknown);
            assert!(trial
                .observations
                .iter()
                .all(|sample| matches!(sample, Some(ScenarioOutcome::Unknown))));
            assert!(source
                .summary()
                .scenarios
                .iter()
                .all(|(_, counts)| counts.unknown == 1 && counts.infeasible == 0));
        }
    }
}
