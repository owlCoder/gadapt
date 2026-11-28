use gadapt::{ConstraintMethod, ExitCriterion, Fitness, SolutionStatus, Termination, GA};

#[test]
fn zero_budget_overshoot_and_invalid_results() {
    let mut count = 0usize;
    let mut ga = GA::try_new(|_| {
        count += 1;
        Err("a deliberately invalid evaluation".to_owned())
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(11);
    ga.options.acceptable_cost = Some(0.0);
    let result = ga.execute().unwrap();
    assert_eq!(result.objective_evaluations, 11);
    assert_eq!(result.invalid_objective_evaluations, 11);
    assert_eq!(result.valid_objective_evaluations, 0);
    assert_eq!(result.solution_status, SolutionStatus::NoValidEvaluation);
    drop(ga);
    assert_eq!(count, 11);
}
#[test]
fn returns_genuinely_evaluated_incumbent() {
    let mut seen = Vec::new();
    let mut ga = GA::new(|x| {
        seen.push(x[0]);
        (x[0] - 1.0).powi(2)
    });
    ga.add(-2.0, 2.0, None).unwrap();
    ga.options.max_evaluations = Some(150);
    ga.options.reliability_mode = true;
    ga.options.acceptable_cost = Some(-1.0);
    let r = ga.execute().unwrap();
    assert_eq!(r.objective_evaluations, 150);
    let found = r.result_values[0];
    drop(ga);
    assert!(seen.contains(&found));
    assert_eq!(r.best_objective, Some((found - 1.0).powi(2)));
}
#[test]
fn simple_constrained_problem() {
    let mut ga = GA::constrained(|x| ((x[0] - 1.0).powi(2), (x[0] - 0.5).max(0.0)));
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.constraint_handling = Some(ConstraintMethod::FeasibilityRules);
    ga.options.max_evaluations = Some(400);
    ga.options.reliability_mode = true;
    ga.options.acceptable_cost = Some(0.5);
    let r = ga.execute().unwrap();
    assert!(r.objective_evaluations <= 400);
    assert!(r.best_violation.unwrap_or(f64::INFINITY) >= 0.0);
    if r.feasible {
        assert!(r.result_values[0] <= 0.5);
    }
}
#[test]
fn discrete_grid_does_not_escape_bounds() {
    let mut ga = GA::new(|x| x[0]);
    ga.add(-1.0, 1.0, Some(0.25)).unwrap();
    ga.options.max_evaluations = Some(100);
    let r = ga.execute().unwrap();
    assert!(r.result_values[0] >= -1.0 && r.result_values[0] <= 1.0);
    let steps = (r.result_values[0] + 1.0) / 0.25;
    assert!((steps - steps.round()).abs() < 1e-8);
}
#[test]
fn deterministic_runs_given_seed() {
    fn make() -> gadapt::RunResult {
        let mut ga = GA::new(|x| x[0] * x[0] + x[1] * x[1]);
        ga.add(-2.0, 2.0, None).unwrap();
        ga.add(-2.0, 2.0, None).unwrap();
        ga.options.seed = 109;
        ga.options.exit_criterion = ExitCriterion::Generations;
        ga.options.number_of_generations = Some(25);
        ga.execute().unwrap()
    }
    let a = make();
    let b = make();
    assert_eq!(a.result_values, b.result_values);
    assert_eq!(a.min_cost_per_generation, b.min_cost_per_generation);
}
#[test]
fn accepted_target_stops_before_spending_budget() {
    let mut ga = GA::new(|_| 0.0);
    ga.options.probe_cost_function = false;
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(200);
    ga.options.acceptable_cost = Some(0.0);
    let r = ga.execute().unwrap();
    assert_eq!(r.objective_evaluations, 1);
    assert_eq!(r.solution_status, SolutionStatus::Acceptable);
    assert_eq!(r.termination_reason, Termination::AcceptableTarget);
}
#[test]
fn callback_constraint_contract_checked() {
    let mut ga = GA::try_new(|_| {
        Ok(Fitness::Constrained {
            objective: 1.0,
            violation: -1.0,
        })
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.constraint_handling = Some(ConstraintMethod::Penalty);
    ga.options.max_evaluations = Some(5);
    let r = ga.execute().unwrap();
    assert_eq!(r.invalid_objective_evaluations, 5);
    assert_eq!(r.solution_status, SolutionStatus::NoValidEvaluation);
}

#[test]
fn exhaustive_discrete_absence_only_after_valid_complete_coverage() {
    let mut ga = GA::new(|_| 1.0);
    ga.add(-1.0, 1.0, Some(1.0)).unwrap();
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(3);
    ga.options.acceptable_cost = Some(0.0);
    ga.options.discrete_certification = true;
    let r = ga.execute().unwrap();
    assert!(r.discrete_search_applied);
    assert_eq!(r.discrete_space_size, Some(3));
    assert_eq!(r.discrete_points_checked, Some(3));
    assert_eq!(r.discrete_absence_certified, Some(true));
    assert_eq!(r.termination_reason, Termination::DiscreteSpaceExhausted);
}
#[test]
fn invalid_discrete_response_never_certifies_absence() {
    let mut ga = GA::try_new(|_| Err("invalid".into()));
    ga.add(0.0, 1.0, Some(1.0)).unwrap();
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(2);
    ga.options.acceptable_cost = Some(0.0);
    ga.options.discrete_certification = true;
    let r = ga.execute().unwrap();
    assert_eq!(r.discrete_space_exhausted, Some(true));
    assert_eq!(r.discrete_absence_certified, Some(false));
}

#[test]
fn grid_sampling_covers_all_indices_including_endpoints() {
    use std::collections::HashSet;
    let mut seen = HashSet::new();
    let mut ga = GA::new(|xs| {
        seen.insert(xs[0].to_bits());
        xs[0]
    });
    ga.add(0.0, 1.0, Some(0.25)).unwrap();
    ga.options.max_evaluations = Some(250);
    ga.options.exit_criterion = ExitCriterion::Generations;
    ga.options.number_of_generations = Some(20);
    let r = ga.execute().unwrap();
    assert!(r.objective_evaluations <= 250);
    drop(ga);
    assert!(seen.contains(&0.0f64.to_bits()));
    assert!(seen.contains(&1.0f64.to_bits()));
    assert!(seen.iter().all(|&bits| {
        let x = f64::from_bits(bits);
        let grid = (x / 0.25).round();
        (x / 0.25 - grid).abs() < 1e-9
    }));
}
#[test]
fn tiny_grid_step_does_not_accept_offgrid_values() {
    let v = gadapt::Variable::new(0.0, 1e-10, Some(1e-15)).unwrap();
    assert!(v.contains(1e-15));
    assert!(!v.contains(5e-16));
}
#[test]
fn focus_and_mutation_caps_are_opt_in_and_budgeted() {
    let mut ga = GA::new(|xs| xs.iter().map(|x| x * x).sum());
    for _ in 0..7 {
        ga.add(-5.0, 5.0, None).unwrap();
    }
    ga.options.mutation_focus_generations = Some(2.5);
    ga.options.max_mutated_variables = Some(1);
    ga.options.strict_mutation_decision_variable_limit = true;
    ga.options.max_evaluations = Some(100);
    ga.options.reliability_mode = true;
    ga.options.acceptable_cost = Some(-1.0);
    let r = ga.execute().unwrap();
    assert_eq!(r.objective_evaluations, 100);
    assert!(r.best_objective.is_some());
}

#[test]
fn compensatory_mutation_preserves_hard_budget() {
    let mut ga = GA::new(|xs| xs.iter().sum());
    ga.add(-1.0, 1.0, None).unwrap();
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.compensatory_mutation = Some(gadapt::CompensatoryMode::Gated);
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(81);
    ga.options.acceptable_cost = Some(-100.0);
    let r = ga.execute().unwrap();
    assert_eq!(r.objective_evaluations, 81);
}

#[test]
fn decimal_rounding_ambiguity_never_certifies_absence() {
    let mut ga = GA::new(|_| 1.0);
    ga.add(0.15, 0.45, Some(0.1)).unwrap();
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(5);
    ga.options.acceptable_cost = Some(0.0);
    ga.options.discrete_certification = true;
    let result = ga.execute().unwrap();
    assert!(!result.discrete_search_applied);
    assert_eq!(result.discrete_absence_certified, None);
}

#[test]
fn verified_stagnation_refresh_and_restarts_preserve_budget() {
    let mut ga = GA::new(|_| 1.0);
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(240);
    ga.options.acceptable_cost = Some(0.0);
    ga.options.reliability_refresh_patience = Some(2);
    ga.options.reliability_refresh_percentage = 30.0;
    ga.options.reliability_restart_after_refreshes = Some(2);
    let r = ga.execute().unwrap();
    assert_eq!(r.objective_evaluations, 240);
    assert!(r.stagnation_refreshes > 0);
    assert!(r.reliability_restarts > 0);
    assert_eq!(r.best_objective, Some(1.0));
}

struct FixedCrossover;
impl gadapt::GeneticHooks for FixedCrossover {
    fn crossover(
        &mut self,
        _a: &[f64],
        _b: &[f64],
        _c: &[f64],
        _vars: &[gadapt::Variable],
        _p: f64,
        _rng: &mut gadapt::Rng,
    ) -> Option<Vec<f64>> {
        Some(vec![0.25])
    }
}
#[test]
fn custom_rust_operator_respects_budget_and_exact_target() {
    let mut ga = GA::new(|x| (x[0] - 0.25).powi(2));
    ga.add(-1.0, 1.0, None).unwrap();
    ga.set_hooks(FixedCrossover);
    ga.options.probe_cost_function = false;
    ga.options.must_mutate_for_same_parents = false;
    ga.options.population_mutation_fraction = 0.0;
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(200);
    ga.options.acceptable_cost = Some(0.0);
    let r = ga.execute().unwrap();
    assert!(r.objective_evaluations <= 200);
    assert_eq!(r.solution_status, SolutionStatus::Acceptable);
    assert_eq!(r.result_values, vec![0.25]);
}

#[test]
fn objective_ucb_operator_credit_is_budgeted_and_reported() {
    let mut ga = GA::new(|x| x.iter().map(|v| v * v).sum());
    for _ in 0..5 {
        ga.add(-3.0, 3.0, None).unwrap();
    }
    ga.options.mutation_operator_policy = gadapt::MutationOperatorPolicy::Ucb;
    ga.options.mutation_credit_window = 10;
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(180);
    ga.options.acceptable_cost = Some(-1.0);
    let r = ga.execute().unwrap();
    let stats = r.operator_credit_summary.unwrap();
    assert_eq!(r.objective_evaluations, 180);
    assert_eq!(stats.len(), 2);
    assert!(stats.iter().map(|s| s.selections).sum::<usize>() > 0);
    assert!(stats.iter().map(|s| s.observations).sum::<usize>() > 0);
}

#[test]
fn scalar_fitness_cannot_falsely_certify_constrained_feasibility() {
    // A scalar objective combined with `constraint_handling` is a
    // configuration error detected at the first (charged) objective call, so
    // a scalar fitness can never silently pass as a constrained evaluation.
    use std::cell::Cell;
    let calls = Cell::new(0);
    let mut ga = GA::new(|_| {
        calls.set(calls.get() + 1);
        0.0
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.constraint_handling = Some(ConstraintMethod::FeasibilityRules);
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(13);
    ga.options.acceptable_cost = Some(0.0);
    let err = ga.execute().unwrap_err();
    assert!(
        matches!(err, gadapt::GAError::Configuration(_)),
        "expected GAError::Configuration, got {err:?}"
    );
    let msg = err.to_string();
    assert!(msg.contains("constraint_handling"), "message: {msg}");
    assert!(msg.contains("Scalar"), "message: {msg}");
    assert_eq!(
        calls.get(),
        1,
        "the first call is charged, then the run aborts"
    );
}
#[test]
fn epsilon_constraint_ranker_needs_a_declared_generation_horizon() {
    let mut ga = GA::constrained(|_| (1.0, 1.0));
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.constraint_handling = Some(ConstraintMethod::Epsilon);
    assert!(ga.execute().is_err());
}

#[test]
fn invalid_tournament_groups_and_stagnation_caps_fail_before_objective_probes() {
    use gadapt::ParentSelection;
    use std::cell::Cell;
    for case in 0..7 {
        let calls = Cell::new(0);
        let mut ga = GA::new(|_| {
            calls.set(calls.get() + 1);
            1.0
        });
        ga.add(0.0, 1.0, None).unwrap();
        ga.options.population_size = 4;
        match case {
            0 => ga.options.parent_selection = ParentSelection::Tournament(1),
            1 => ga.options.parent_selection = ParentSelection::Tournament(3),
            2 => ga.options.gene_mutation_sampling = gadapt::Sampling::Tournament(1),
            3 => ga.options.gene_mutation_sampling = gadapt::Sampling::Tournament(2),
            4 => ga.options.offspring_mutation_sampling = gadapt::Sampling::Tournament(1),
            5 => ga.options.offspring_mutation_sampling = gadapt::Sampling::Tournament(5),
            _ => ga.options.max_attempt_no = 65_537,
        }
        assert!(
            matches!(ga.execute(), Err(gadapt::GAError::Configuration(_))),
            "case={case}"
        );
        assert_eq!(calls.get(), 0);
    }
    let mut ga = GA::new(|_| 1.0);
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.gene_mutation_sampling = gadapt::Sampling::Tournament(0);
    ga.options.parent_selection = ParentSelection::Tournament(0);
    ga.options.offspring_mutation_sampling = gadapt::Sampling::Tournament(0);
    ga.options.number_of_generations = Some(1);
    assert!(ga.execute().unwrap().success);
}

#[test]
fn custom_operator_domains_are_checked_before_the_objective_is_called() {
    use gadapt::{CandidateView, GeneMutationView, GeneticHooks, OffspringView, Rng, Variable};
    use std::cell::Cell;
    struct Invalid {
        stage: &'static str,
        value: f64,
    }
    impl GeneticHooks for Invalid {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            Some(vec![if self.stage == "initial" {
                self.value
            } else {
                0.5
            }])
        }
        fn immigrant(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            Some(vec![self.value])
        }
        fn crossover_pair(
            &mut self,
            _: CandidateView<'_>,
            _: CandidateView<'_>,
            _: &[Variable],
            _: f64,
            _: &mut Rng,
        ) -> Option<[Vec<f64>; 2]> {
            (self.stage == "pair").then(|| [vec![self.value], vec![0.5]])
        }
        fn crossover(
            &mut self,
            _: &[f64],
            _: &[f64],
            _: &[f64],
            _: &[Variable],
            _: f64,
            _: &mut Rng,
        ) -> Option<Vec<f64>> {
            (self.stage == "child").then(|| vec![self.value])
        }
        fn select_mutations(
            &mut self,
            _: &[OffspringView<'_>],
            selected: &mut [bool],
            _: &mut Rng,
        ) {
            selected.fill(true);
        }
        fn mutate(&mut self, values: &mut [f64], _: &[Variable], _: &[f64], _: &mut Rng) -> bool {
            if matches!(self.stage, "mutation" | "unhandled") {
                values[0] = self.value;
            }
            self.stage == "mutation"
        }
        fn mutate_gene(&mut self, _: GeneMutationView<'_>, _: &mut Rng) -> Option<f64> {
            (self.stage == "gene").then_some(self.value)
        }
    }
    let variable = Variable::new(0.0, 1.0, Some(0.25)).unwrap();
    for stage in [
        "initial",
        "immigrant",
        "pair",
        "child",
        "mutation",
        "gene",
        "unhandled",
    ] {
        for value in [f64::NAN, f64::INFINITY, -1.0, 1.1, 0.3] {
            let calls = Cell::new(0);
            let mut ga = GA::new(|values| {
                assert!(
                    variable.contains(values[0]),
                    "invalid input reached the objective"
                );
                calls.set(calls.get() + 1);
                1.0
            });
            ga.variables.push(variable);
            ga.set_hooks(Invalid { stage, value });
            ga.options.population_size = 4;
            ga.options.probe_cost_function = false;
            ga.options.auto_unique_for_discrete = false;
            ga.options.immigration_number = usize::from(stage == "immigrant");
            ga.options.number_of_generations = Some(1);
            ga.options.max_mutated_variables = Some(usize::from(stage != "unhandled"));
            assert!(
                matches!(ga.execute(), Err(gadapt::GAError::Configuration(_))),
                "stage={stage}, value={value}"
            );
            assert_eq!(calls.get(), if stage == "initial" { 0 } else { 4 });
        }
    }
}

#[test]
fn equal_infeasible_violations_keep_the_legacy_first_or_reliable_lower_objective() {
    struct Rows(usize);
    impl gadapt::GeneticHooks for Rows {
        fn initial_candidate(
            &mut self,
            _: &[gadapt::Variable],
            _: &mut gadapt::Rng,
        ) -> Option<Vec<f64>> {
            let value = self.0 as f64;
            self.0 += 1;
            Some(vec![value])
        }
    }
    for reliability in [false, true] {
        let mut ga = GA::constrained(|values| (10.0 - 10.0 * values[0], 1.0));
        ga.add(0.0, 3.0, None).unwrap();
        ga.set_hooks(Rows(0));
        ga.options.population_size = 4;
        ga.options.probe_cost_function = false;
        ga.options.number_of_generations = Some(0);
        ga.options.reliability_mode = reliability;
        ga.options.max_evaluations = Some(4);
        ga.options.acceptable_cost = reliability.then_some(-100.0);
        let out = ga.execute().unwrap();
        assert_eq!(
            out.best_objective,
            Some(if reliability { -20.0 } else { 10.0 })
        );
        assert_eq!(out.result_values, [if reliability { 3.0 } else { 0.0 }]);
        assert_eq!(out.best_violation, Some(1.0));
        assert!(!out.feasible);
    }
}

#[test]
fn custom_ranking_cannot_replace_the_cost_range_with_the_first_to_last_gap() {
    use std::cell::Cell;
    struct Reordered<'a> {
        created: usize,
        parents: usize,
        captured: &'a Cell<bool>,
    }
    impl gadapt::GeneticHooks for Reordered<'_> {
        fn initial_candidate(
            &mut self,
            _: &[gadapt::Variable],
            _: &mut gadapt::Rng,
        ) -> Option<Vec<f64>> {
            let value = self.created as f64;
            self.created += 1;
            Some(vec![value])
        }
        fn ranking_key(&mut self, candidate: gadapt::CandidateView<'_>) -> Option<f64> {
            Some(candidate.values[0])
        }
        fn select_parent(
            &mut self,
            _: &[gadapt::CandidateView<'_>],
            _: &mut gadapt::Rng,
        ) -> Option<usize> {
            let selected = [0, 2, 0][self.parents % 3];
            self.parents += 1;
            Some(selected)
        }
        fn select_mutations(
            &mut self,
            offspring: &[gadapt::OffspringView<'_>],
            selected: &mut [bool],
            _: &mut gadapt::Rng,
        ) {
            // Survivor costs in custom rank order are [0, 100, 25]. The
            // absolute initial spread is (100 - 0) / (3 - 1) = 50.
            assert_eq!(offspring[0].parent_cost_distance, 0.5);
            assert_eq!(offspring[1].parent_cost_distance, 0.5);
            self.captured.set(true);
            selected.fill(false);
        }
    }
    let captured = Cell::new(false);
    let mut ga = GA::new(|values| {
        if values[0] == 0.0 {
            0.0
        } else if values[0] == 1.0 {
            100.0
        } else if values[0] == 2.0 {
            25.0
        } else {
            1000.0
        }
    });
    ga.add(0.0, 5.0, None).unwrap();
    ga.set_hooks(Reordered {
        created: 0,
        parents: 0,
        captured: &captured,
    });
    ga.options.population_size = 6;
    ga.options.probe_cost_function = false;
    ga.options.number_of_generations = Some(1);
    ga.execute().unwrap();
    assert!(captured.get());
}

#[test]
fn subnormal_parent_costs_reach_mutation_as_a_normalized_distance() {
    use std::cell::Cell;
    struct TinyCosts<'a> {
        created: usize,
        parents: usize,
        captured: &'a Cell<bool>,
    }
    impl gadapt::GeneticHooks for TinyCosts<'_> {
        fn initial_candidate(
            &mut self,
            _: &[gadapt::Variable],
            _: &mut gadapt::Rng,
        ) -> Option<Vec<f64>> {
            let value = self.created as f64;
            self.created += 1;
            Some(vec![value])
        }
        fn select_parent(
            &mut self,
            _: &[gadapt::CandidateView<'_>],
            _: &mut gadapt::Rng,
        ) -> Option<usize> {
            let index = self.parents % 2;
            self.parents += 1;
            Some(index)
        }
        fn select_mutations(
            &mut self,
            offspring: &[gadapt::OffspringView<'_>],
            selected: &mut [bool],
            _: &mut gadapt::Rng,
        ) {
            assert_eq!(offspring.len(), 2);
            for child in offspring {
                assert_eq!(child.parent_cost_distance, 1.0);
            }
            self.captured.set(true);
            selected.fill(false);
        }
    }
    let calls = Cell::new(0);
    let captured = Cell::new(false);
    let mut ga = GA::new(|values| {
        calls.set(calls.get() + 1);
        let units = if values[0] == 0.0 {
            0
        } else if values[0] < 4.0 {
            1
        } else {
            3
        };
        f64::from_bits(units)
    });
    ga.add(0.0, 7.0, None).unwrap();
    ga.set_hooks(TinyCosts {
        created: 0,
        parents: 0,
        captured: &captured,
    });
    ga.options.population_size = 8;
    ga.options.probe_cost_function = false;
    ga.options.number_of_crossover_parents = Some(2);
    ga.options.number_of_generations = Some(1);
    ga.options.max_evaluations = Some(10);
    let result = ga.execute().unwrap();
    drop(ga);
    assert!(captured.get());
    assert_eq!(calls.get(), 10);
    assert_eq!(result.objective_evaluations, calls.get());
    assert_eq!(result.invalid_objective_evaluations, 0);
}

#[test]
fn default_validation_probes_charge_actual_budget() {
    use std::cell::Cell;
    let called = Cell::new(0usize);
    let mut ga = GA::new(|x| {
        called.set(called.get() + 1);
        x[0] * x[0]
    });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(2);
    ga.options.acceptable_cost = Some(-1.0);
    let r = ga.execute().unwrap();
    assert_eq!(r.objective_evaluations, 2);
    assert_eq!(r.valid_objective_evaluations, 2);
    drop(ga);
    assert_eq!(called.get(), 2);
}
#[test]
fn native_exit_callback_stops_between_generations() {
    use std::cell::Cell;
    let times = Cell::new(0usize);
    let mut ga = GA::new(|x| x[0] * x[0]);
    ga.add(-1.0, 1.0, None).unwrap();
    ga.set_exit_callback(|| {
        times.set(times.get() + 1);
        times.get() > 1
    });
    ga.options.exit_criterion = ExitCriterion::Generations;
    ga.options.number_of_generations = Some(200);
    let r = ga.execute().unwrap();
    assert_eq!(r.termination_reason, Termination::ExternalStop);
    drop(ga);
    assert!(times.get() >= 2);
}

#[test]
fn legacy_crossover_probability_is_fixed_by_default() {
    let defaults = gadapt::Options::default();
    assert_eq!(
        defaults.crossover_probability_policy,
        gadapt::CrossoverProbabilityPolicy::Fixed
    );
    assert_eq!(defaults.crossover_probability, 0.5);
}
#[test]
fn opt_in_crossover_probability_modes_respect_budget() {
    for mode in [
        gadapt::CrossoverProbabilityPolicy::CostDiversity,
        gadapt::CrossoverProbabilityPolicy::ColumnarDiversity,
        gadapt::CrossoverProbabilityPolicy::Mixed,
        gadapt::CrossoverProbabilityPolicy::FixedAndCostDiversity,
        gadapt::CrossoverProbabilityPolicy::FixedAndColumnarDiversity,
        gadapt::CrossoverProbabilityPolicy::All,
    ] {
        let mut ga = GA::new(|x| x[0] * x[0] + x[1] * x[1]);
        ga.add(-2.0, 2.0, None).unwrap();
        ga.add(-2.0, 2.0, None).unwrap();
        ga.options.crossover_probability_policy = mode;
        ga.options.reliability_mode = true;
        ga.options.max_evaluations = Some(64);
        ga.options.acceptable_cost = Some(-1.0);
        let r = ga.execute().unwrap();
        assert_eq!(r.objective_evaluations, 64);
    }
}

#[test]
fn verified_probe_stops_before_population_or_second_probe() {
    let mut ga = GA::new(|x| x[0]);
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(64);
    ga.options.acceptable_cost = Some(0.0);
    let result = ga.execute().unwrap();
    assert_eq!(result.objective_evaluations, 1);
    assert_eq!(result.number_of_iterations, 0);
    assert_eq!(result.termination_reason, Termination::AcceptableTarget);
}

#[test]
fn timeout_zero_prevents_probes_and_initial_evaluations() {
    let mut ga = GA::new(|_| panic!("objective called after timeout"));
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.timeout = Some(std::time::Duration::ZERO);
    let result = ga.execute().unwrap();
    assert_eq!(result.objective_evaluations, 0);
    assert_eq!(result.termination_reason, Termination::Timeout);
}

#[test]
fn supports_fixed_coordinates_and_large_finite_scalar_fitness() {
    let mut ga = GA::new(|x| {
        assert_eq!(x[0], 0.12345);
        1e308
    });
    ga.add(0.12345, 0.12345, None).unwrap();
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.max_evaluations = Some(66);
    let result = ga.execute().unwrap();
    assert_eq!(result.best_objective, Some(1e308));
    assert_eq!(result.invalid_objective_evaluations, 0);
}

#[test]
fn certified_decimal_grid_passes_canonical_values_to_objective() {
    let mut ga = GA::new(|x| if x[0] == 0.3 { 0.0 } else { 1.0 });
    ga.add(0.0, 0.3, Some(0.1)).unwrap();
    ga.options.reliability_mode = true;
    ga.options.discrete_certification = true;
    ga.options.max_evaluations = Some(4);
    ga.options.acceptable_cost = Some(0.0);
    let result = ga.execute().unwrap();
    assert_eq!(result.discrete_points_checked, Some(4));
    assert_eq!(result.discrete_absence_certified, Some(false));
    assert_eq!(result.result_values, [0.3]);
}

#[test]
fn crossover_parent_count_changes_number_of_offspring() {
    fn calls(parents: Option<usize>) -> usize {
        let mut ga = GA::new(|x| x[0]);
        ga.add(0.0, 1.0, None).unwrap();
        ga.options.population_size = 12;
        ga.options.probe_cost_function = false;
        ga.options.number_of_crossover_parents = parents;
        ga.options.parent_selection = gadapt::ParentSelection::TopToBottom;
        ga.options.number_of_generations = Some(1);
        ga.options.exit_criterion = ExitCriterion::Generations;
        ga.execute().unwrap().objective_evaluations
    }
    assert_eq!(calls(None), 18);
    assert_eq!(calls(Some(2)), 14);
    assert_eq!(calls(Some(3)), 16);
    assert_eq!(calls(Some(9)), 18);
}

#[test]
fn reliability_resamples_an_invalid_initial_cohort() {
    use std::cell::Cell;
    let calls = Cell::new(0);
    let mut ga = GA::try_new(|_| {
        let i = calls.get();
        calls.set(i + 1);
        if i < 4 {
            Err("first cohort invalid".into())
        } else {
            Ok(Fitness::Scalar(0.0))
        }
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.capture_initial_population = true;
    ga.options.probe_cost_function = false;
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(8);
    ga.options.acceptable_cost = Some(0.0);
    let result = ga.execute().unwrap();
    assert_eq!(result.invalid_population_resamples, 1);
    assert_eq!(result.invalid_objective_evaluations, 4);
    assert_eq!(result.objective_evaluations, 5);
    assert_eq!(result.initial_population.unwrap().len(), 4);
    assert!(result.success && result.acceptable);
}

#[test]
fn signed_zero_remains_distinct_in_the_objective_cache() {
    struct AlternatingZero(bool);
    impl gadapt::GeneticHooks for AlternatingZero {
        fn initial_candidate(
            &mut self,
            _: &[gadapt::Variable],
            _: &mut gadapt::Rng,
        ) -> Option<Vec<f64>> {
            self.0 = !self.0;
            Some(vec![if self.0 { 0.0 } else { -0.0 }])
        }
    }
    let mut ga = GA::new(|x| if x[0].is_sign_negative() { -1.0 } else { 1.0 });
    ga.add(-1.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.cache_evaluations = true;
    ga.set_hooks(AlternatingZero(false));
    ga.set_exit_callback(|| true);
    let result = ga.execute().unwrap();
    assert_eq!(result.objective_evaluations, 2);
    assert_eq!(result.cached_objective_requests, 2);
    assert_eq!(result.best_objective, Some(-1.0));
    assert!(result.result_values[0].is_sign_negative());
}

#[test]
fn factory_builds_fresh_hooks_and_keeps_verified_incumbent() {
    use gadapt::{
        CandidateView, GAError, GenerationView, GeneticFactory, GeneticHooks, Options, Rng,
        Variable,
    };
    use std::cell::Cell;

    struct Factory<'a>(&'a Cell<usize>);
    struct Hooks(usize);
    impl<'a> GeneticFactory<'a> for Factory<'a> {
        fn build(
            &mut self,
            options: &Options,
            vars: &[Variable],
        ) -> Result<Box<dyn GeneticHooks + 'a>, GAError> {
            assert_eq!(options.population_size, 4);
            assert_eq!(vars.len(), 1);
            self.0.set(self.0.get() + 1);
            Ok(Box::new(Hooks(0)))
        }
    }
    impl GeneticHooks for Hooks {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            let x = self.0 as f64;
            self.0 += 1;
            Some(vec![x])
        }
        fn ranking_key(&mut self, candidate: CandidateView<'_>) -> Option<f64> {
            candidate.objective.map(|objective| -objective)
        }
        fn exit(&mut self, state: GenerationView<'_>) -> bool {
            assert_eq!(state.completed_generations, 0);
            assert_eq!(state.ranked[0].values, [3.0]);
            true
        }
    }
    let builds = Cell::new(0);
    let mut ga = GA::new(|x| x[0]);
    ga.add(0.0, 3.0, None).unwrap();
    ga.options.probe_cost_function = false;
    ga.options.population_size = 4;
    ga.set_factory(Factory(&builds));
    for _ in 0..2 {
        let result = ga.execute().unwrap();
        assert_eq!(result.termination_reason, Termination::ExternalStop);
        assert_eq!(result.objective_evaluations, 4);
        assert_eq!(result.best_objective, Some(0.0));
    }
    assert_eq!(builds.get(), 2);
}

#[test]
fn structured_events_report_generation_budget_and_final_result() {
    let mut generations = Vec::new();
    let mut final_calls = None;
    let mut ga = GA::new(|_| 1.0);
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.exit_criterion = ExitCriterion::Generations;
    ga.options.number_of_generations = Some(2);
    ga.set_event_listener(|event| match event {
        gadapt::RunEvent::Generation {
            number,
            objective_evaluations,
            best_score,
        } => {
            generations.push((number, objective_evaluations, best_score));
        }
        gadapt::RunEvent::Finished(out) => final_calls = Some(out.objective_evaluations),
    });
    let out = ga.execute().unwrap();
    drop(ga);
    assert_eq!(generations, [(1, 6, Some(1.0)), (2, 8, Some(1.0))]);
    assert_eq!(final_calls, Some(out.objective_evaluations));
}

#[test]
fn slow_custom_operators_cannot_schedule_an_objective_after_the_deadline() {
    use gadapt::{GeneticHooks, Rng, Variable};
    use std::cell::Cell;
    use std::time::Duration;

    struct Slow(&'static str);
    impl GeneticHooks for Slow {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            if self.0 == "initial" {
                std::thread::sleep(Duration::from_millis(30));
            }
            Some(vec![0.5])
        }
        fn immigrant(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            std::thread::sleep(Duration::from_millis(30));
            Some(vec![0.5])
        }
        fn select_mutations(
            &mut self,
            _: &[gadapt::OffspringView<'_>],
            selected: &mut [bool],
            _: &mut Rng,
        ) {
            selected.fill(true);
        }
        fn mutate(&mut self, _: &mut [f64], _: &[Variable], _: &[f64], _: &mut Rng) -> bool {
            std::thread::sleep(Duration::from_millis(30));
            true
        }
    }
    for stage in ["initial", "immigrant", "mutation"] {
        let calls = Cell::new(0);
        let mut ga = GA::new(|_| {
            calls.set(calls.get() + 1);
            1.0
        });
        ga.add(0.0, 1.0, None).unwrap();
        ga.set_hooks(Slow(stage));
        ga.options.population_size = 4;
        ga.options.probe_cost_function = false;
        ga.options.timeout = Some(Duration::from_millis(20));
        ga.options.max_evaluations = Some(100);
        ga.options.immigration_number = usize::from(stage == "immigrant");
        ga.options.capture_initial_population = true;
        let out = ga.execute().unwrap();
        let expected_maximum = if stage == "initial" { 0 } else { 4 };
        assert!(calls.get() <= expected_maximum, "{stage}: {}", calls.get());
        assert_eq!(out.objective_evaluations, calls.get());
        assert_eq!(out.termination_reason, Termination::Timeout);
        assert_eq!(
            out.initial_population.as_ref().unwrap().len(),
            calls.get(),
            "{stage}: only attempted initial candidates belong in the snapshot"
        );
    }
}

#[test]
fn expired_immigrant_hooks_do_not_report_unstarted_replacements() {
    use gadapt::{GeneticHooks, OffspringView, Rng, Variable};
    use std::cell::Cell;
    use std::time::Duration;
    struct Replacements {
        immigrants: usize,
        slow_on: usize,
    }
    impl GeneticHooks for Replacements {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            Some(vec![0.25])
        }
        fn immigrant(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            self.immigrants += 1;
            if self.immigrants == self.slow_on {
                std::thread::sleep(Duration::from_millis(500));
            }
            Some(vec![0.75])
        }
        fn select_mutations(
            &mut self,
            _: &[OffspringView<'_>],
            selected: &mut [bool],
            _: &mut Rng,
        ) {
            selected.fill(false);
        }
    }
    let mut reports = Vec::new();
    for mode in ["fixed", "adaptive", "refresh", "restart"] {
        let calls = Cell::new(0);
        let mut ga = GA::new(|_| {
            calls.set(calls.get() + 1);
            1.0
        });
        ga.add(0.0, 1.0, None).unwrap();
        ga.set_evaluation_counter(|| calls.get()).unwrap();
        ga.set_hooks(Replacements {
            immigrants: 0,
            slow_on: if mode == "restart" { 3 } else { 1 },
        });
        ga.options.population_size = 4;
        ga.options.probe_cost_function = false;
        ga.options.max_evaluations = Some(100);
        ga.options.timeout = Some(Duration::from_millis(500));
        ga.options.acceptable_cost = Some(0.0);
        match mode {
            "fixed" => ga.options.immigration_number = 1,
            "adaptive" => {
                ga.options.adaptive_immigration_patience = Some(1);
                ga.options.adaptive_immigration_percentage = 50.0;
            }
            "refresh" => {
                ga.options.reliability_mode = true;
                ga.options.reliability_refresh_patience = Some(1);
                ga.options.reliability_refresh_percentage = 50.0;
            }
            "restart" => {
                ga.options.reliability_mode = true;
                ga.options.stagnation_restart_patience = Some(1);
            }
            _ => unreachable!(),
        }
        let result = ga.execute().unwrap();
        drop(ga);
        let expected_calls = match mode {
            "fixed" => 4,
            "restart" => 8,
            _ => 6,
        };
        assert_eq!(calls.get(), expected_calls, "{mode}");
        assert_eq!(result.objective_evaluations, calls.get());
        assert_eq!(result.physical_evaluations, Some(calls.get()));
        assert_eq!(result.termination_reason, Termination::Timeout);
        assert_eq!(result.best_objective, Some(1.0));
        reports.push((
            mode,
            result.immigration_events,
            result.stagnation_refreshes,
            result.reliability_restarts,
        ));
    }
    assert!(
        reports.iter().all(|(_, immigrants, refreshes, restarts)| (
            *immigrants,
            *refreshes,
            *restarts
        ) == (0, 0, 0)),
        "{reports:?}"
    );
}

#[test]
fn attempted_invalid_and_cached_immigrants_are_still_admitted() {
    use gadapt::{GeneticHooks, OffspringView, Rng, Variable};
    use std::cell::Cell;
    struct Replacements;
    impl GeneticHooks for Replacements {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            Some(vec![0.25])
        }
        fn immigrant(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            Some(vec![0.75])
        }
        fn select_mutations(
            &mut self,
            _: &[OffspringView<'_>],
            selected: &mut [bool],
            _: &mut Rng,
        ) {
            selected.fill(false);
        }
    }
    for cached in [false, true] {
        let calls = Cell::new(0);
        let mut ga = GA::try_new(|values| {
            calls.set(calls.get() + 1);
            if !cached && values[0] == 0.75 {
                Err("paid invalid immigrant".into())
            } else {
                Ok(gadapt::Fitness::Scalar(1.0))
            }
        });
        ga.add(0.0, 1.0, None).unwrap();
        ga.set_evaluation_counter(|| calls.get()).unwrap();
        ga.set_hooks(Replacements);
        ga.options.population_size = 4;
        ga.options.probe_cost_function = false;
        ga.options.immigration_number = 1;
        ga.options.cache_evaluations = cached;
        ga.options.number_of_generations = Some(2);
        let result = ga.execute().unwrap();
        drop(ga);
        assert_eq!(result.immigration_events, 2);
        assert_eq!(result.objective_evaluations, calls.get());
        assert_eq!(result.physical_evaluations, Some(calls.get()));
        assert_eq!(
            result.invalid_objective_evaluations,
            if cached { 0 } else { 2 }
        );
        assert_eq!(result.number_of_iterations, 2);
        if cached {
            assert!(result.cached_objective_requests > 0);
        }
    }
}

#[test]
fn initial_snapshots_keep_paid_failures_and_complete_cache_hits() {
    use gadapt::{GeneticHooks, Rng, Variable};
    use std::cell::Cell;
    struct Initial {
        created: usize,
        cached: bool,
    }
    impl GeneticHooks for Initial {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            let value = if self.cached {
                0.25
            } else {
                self.created as f64 * 0.25
            };
            self.created += 1;
            Some(vec![value])
        }
    }
    for cached in [false, true] {
        let calls = Cell::new(0);
        let mut ga = GA::try_new(|values| {
            calls.set(calls.get() + 1);
            if !cached && values[0] < 0.5 {
                Err("paid invalid initial candidate".into())
            } else {
                Ok(Fitness::Scalar(1.0))
            }
        });
        ga.add(0.0, 1.0, None).unwrap();
        ga.set_evaluation_counter(|| calls.get()).unwrap();
        ga.set_hooks(Initial { created: 0, cached });
        ga.options.population_size = 4;
        ga.options.probe_cost_function = false;
        ga.options.cache_evaluations = cached;
        ga.options.capture_initial_population = true;
        ga.options.number_of_generations = Some(0);
        let result = ga.execute().unwrap();
        drop(ga);
        assert_eq!(result.initial_population.unwrap().len(), 4);
        assert_eq!(result.objective_evaluations, if cached { 1 } else { 4 });
        assert_eq!(result.objective_evaluations, calls.get());
        assert_eq!(result.physical_evaluations, Some(calls.get()));
        assert_eq!(
            result.invalid_objective_evaluations,
            if cached { 0 } else { 2 }
        );
        assert_eq!(result.cached_objective_requests, if cached { 3 } else { 0 });
    }
}

#[test]
fn duplicate_pairs_retry_crossover_before_attempting_mutation() {
    struct Retry {
        births: usize,
    }
    impl gadapt::GeneticHooks for Retry {
        fn initial_candidate(
            &mut self,
            _: &[gadapt::Variable],
            _: &mut gadapt::Rng,
        ) -> Option<Vec<f64>> {
            Some(vec![0.0])
        }
        fn crossover(
            &mut self,
            _: &[f64],
            _: &[f64],
            _: &[f64],
            _: &[gadapt::Variable],
            _: f64,
            _: &mut gadapt::Rng,
        ) -> Option<Vec<f64>> {
            self.births += 1;
            Some(vec![match self.births {
                1 | 2 => 0.0,
                3 => 0.25,
                _ => 0.5,
            }])
        }
        fn mutate(
            &mut self,
            _: &mut [f64],
            _: &[gadapt::Variable],
            _: &[f64],
            _: &mut gadapt::Rng,
        ) -> bool {
            panic!("the second crossover should supply two novel offspring");
        }
    }
    let mut evaluated = Vec::new();
    let mut ga = GA::new(|x| {
        evaluated.push(x[0]);
        x[0]
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.set_hooks(Retry { births: 0 });
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.ensure_unique_individuals = true;
    ga.options.max_mutated_candidates = Some(0);
    ga.options.must_mutate_for_same_parents = false;
    ga.options.exit_criterion = ExitCriterion::Generations;
    ga.options.number_of_generations = Some(1);
    let out = ga.execute().unwrap();
    assert_eq!(out.duplicate_fallbacks, 0);
    assert_eq!(out.objective_evaluations, 6);
    drop(ga);
    assert_eq!(evaluated, [0.0, 0.0, 0.0, 0.0, 0.25, 0.5]);
}

#[test]
fn exhausted_uniqueness_retries_admit_duplicate_within_budget() {
    use std::cell::Cell;
    let count = Cell::new(0);
    let mut ga = GA::new(|_| {
        count.set(count.get() + 1);
        if count.get() == 5 {
            0.0
        } else {
            1.0
        }
    });
    ga.add(0.25, 0.25, None).unwrap();
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.ensure_unique_individuals = true;
    ga.options.must_mutate_for_same_parents = false;
    ga.options.max_mutated_candidates = Some(0);
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(5);
    ga.options.acceptable_cost = Some(0.0);
    let out = ga.execute().unwrap();
    assert_eq!(out.duplicate_fallbacks, 2);
    assert_eq!(out.objective_evaluations, 5);
    assert_eq!(count.get(), 5);
    assert_eq!(out.termination_reason, Termination::AcceptableTarget);
    assert_eq!(out.discrete_absence_certified, None);
}

#[test]
fn newly_evaluated_immigrant_can_be_selected_as_parent() {
    use std::cell::Cell;
    struct Immigration<'a>(&'a Cell<usize>);
    impl gadapt::GeneticHooks for Immigration<'_> {
        fn initial_candidate(
            &mut self,
            _: &[gadapt::Variable],
            _: &mut gadapt::Rng,
        ) -> Option<Vec<f64>> {
            Some(vec![0.25])
        }
        fn immigrant(&mut self, _: &[gadapt::Variable], _: &mut gadapt::Rng) -> Option<Vec<f64>> {
            Some(vec![0.75])
        }
        fn select_parent(
            &mut self,
            ranked: &[gadapt::CandidateView<'_>],
            _: &mut gadapt::Rng,
        ) -> Option<usize> {
            assert_eq!(ranked[0].values, [0.75]);
            assert_eq!(ranked[0].objective, Some(0.0));
            self.0.set(self.0.get() + 1);
            Some(0)
        }
    }
    let selected = Cell::new(0);
    let mut ga = GA::new(|x| (x[0] - 0.75).abs());
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 6;
    ga.options.immigration_number = 1;
    ga.options.probe_cost_function = false;
    ga.options.number_of_generations = Some(1);
    ga.set_hooks(Immigration(&selected));
    let result = ga.execute().unwrap();
    assert_eq!(selected.get(), 3);
    assert_eq!(result.immigration_events, 1);
    assert_eq!(result.objective_evaluations, 10);
}

#[test]
fn evaluated_feasible_candidate_survives_weak_penalty_in_each_mating_pool() {
    use std::cell::Cell;
    struct ObserveElite<'a> {
        initial: usize,
        examined: &'a Cell<usize>,
    }
    impl gadapt::GeneticHooks for ObserveElite<'_> {
        fn initial_candidate(
            &mut self,
            _: &[gadapt::Variable],
            _: &mut gadapt::Rng,
        ) -> Option<Vec<f64>> {
            let value = self.initial as f64 / 4.0;
            self.initial += 1;
            Some(vec![value])
        }
        fn select_parent(
            &mut self,
            ranked: &[gadapt::CandidateView<'_>],
            _: &mut gadapt::Rng,
        ) -> Option<usize> {
            self.examined.set(self.examined.get() + 1);
            let verified = ranked
                .iter()
                .position(|c| c.values == [0.0] && c.violation == Some(0.0));
            Some(verified.expect("verified solution must remain in the mating pool"))
        }
    }
    let examined = Cell::new(0);
    let mut ga = GA::constrained(|x| {
        if x[0] == 0.0 {
            (10.0, 0.0)
        } else {
            (-10.0, 1.0)
        }
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.reliability_mode = true;
    ga.options.constraint_handling = Some(ConstraintMethod::Penalty);
    ga.options.constraint_penalty_weight = 0.01;
    ga.options.max_evaluations = Some(10);
    ga.options.acceptable_cost = Some(-1.0);
    ga.set_hooks(ObserveElite {
        initial: 0,
        examined: &examined,
    });
    let result = ga.execute().unwrap();
    assert_eq!(examined.get(), 6);
    assert_eq!(result.result_values, [0.0]);
    assert_eq!(result.best_objective, Some(10.0));
    assert!(result.feasible);
}

#[test]
fn hooks_can_replace_sibling_pair_and_one_gene_without_charging_builtin_credit() {
    use gadapt::{
        CandidateView, GeneMutationRate, GeneMutationSelection, GeneMutationView, GeneticHooks,
        MutationOperatorPolicy, Rng, Variable,
    };
    use std::cell::Cell;

    struct Custom<'a>(&'a Cell<usize>);
    impl GeneticHooks for Custom<'_> {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            Some(vec![0.25, 0.25])
        }
        fn crossover_pair(
            &mut self,
            _: CandidateView<'_>,
            _: CandidateView<'_>,
            _: &[Variable],
            _: f64,
            _: &mut Rng,
        ) -> Option<[Vec<f64>; 2]> {
            Some([vec![0.25, 0.25], vec![0.25, 0.25]])
        }
        fn crossover(
            &mut self,
            _: &[f64],
            _: &[f64],
            _: &[f64],
            _: &[Variable],
            _: f64,
            _: &mut Rng,
        ) -> Option<Vec<f64>> {
            panic!("the complete custom pair is already supplied");
        }
        fn select_genes(
            &mut self,
            values: &[f64],
            _: &[Variable],
            indices: &mut [usize],
            _: &mut Rng,
        ) {
            assert_eq!(values, [0.25, 0.25]);
            assert_eq!(indices.len(), 1);
            indices[0] = 1;
        }
        fn mutate_gene(&mut self, gene: GeneMutationView<'_>, _: &mut Rng) -> Option<f64> {
            assert_eq!(gene.index, 1);
            self.0.set(self.0.get() + 1);
            Some(0.5)
        }
    }

    let mutations = Cell::new(0);
    let mut ga = GA::new(|x| (x[1] - 0.5).abs());
    ga.add(0.0, 1.0, None).unwrap().add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.max_evaluations = Some(5);
    ga.options.acceptable_cost = Some(0.0);
    ga.options.reliability_mode = true;
    ga.options.gene_mutation_rate = GeneMutationRate::Strict;
    ga.options.gene_mutation_selection = GeneMutationSelection::Random;
    ga.options.max_mutated_variables = Some(1);
    ga.options.mutation_operator_policy = MutationOperatorPolicy::Uniform;
    ga.set_hooks(Custom(&mutations));
    let out = ga.execute().unwrap();
    assert_eq!(mutations.get(), 1);
    assert_eq!(out.objective_evaluations, 5);
    assert_eq!(out.result_values, [0.25, 0.5]);
    assert!(out.acceptable);
    assert!(out
        .operator_credit_summary
        .unwrap()
        .iter()
        .all(|arm| arm.selections == 0));
}

#[test]
fn custom_gene_selection_rejects_fixed_or_out_of_range_indices() {
    struct BadIndex(usize);
    impl gadapt::GeneticHooks for BadIndex {
        fn initial_candidate(
            &mut self,
            _: &[gadapt::Variable],
            _: &mut gadapt::Rng,
        ) -> Option<Vec<f64>> {
            Some(vec![0.0, 0.0])
        }
        fn select_genes(
            &mut self,
            _: &[f64],
            _: &[gadapt::Variable],
            selected: &mut [usize],
            _: &mut gadapt::Rng,
        ) {
            selected[0] = self.0;
        }
    }
    for bad in [1, 2] {
        let mut ga = GA::new(|_| 1.0);
        ga.add(0.0, 1.0, None).unwrap().add(0.0, 0.0, None).unwrap();
        ga.options.population_size = 4;
        ga.options.probe_cost_function = false;
        ga.options.max_evaluations = Some(7);
        ga.set_hooks(BadIndex(bad));
        assert!(matches!(
            ga.execute(),
            Err(gadapt::GAError::Configuration(_))
        ));
    }
}

#[test]
fn built_in_operators_stay_in_bounds_when_nominal_decimal_endpoints_round_outward() {
    use gadapt::{Crossover, Mutation, PopulationMutationRate, Variable};
    let variable = Variable::new(0.15, 0.45, Some(0.1)).unwrap();
    assert!(!variable.contains(variable.grid_point(0).unwrap()));
    for crossover in [
        Crossover::Blending,
        Crossover::Uniform,
        Crossover::Differential,
    ] {
        for mutation in [Mutation::Random, Mutation::Normal, Mutation::ExtremePointed] {
            let mut ga = GA::new(|x| {
                assert!(variable.contains(x[0]), "{crossover:?}/{mutation:?}: {x:?}");
                x[0]
            });
            ga.variables.push(variable);
            ga.options.probe_cost_function = false;
            ga.options.auto_unique_for_discrete = false;
            ga.options.crossover = crossover;
            ga.options.mutation = mutation;
            ga.options.population_mutation_rates = vec![PopulationMutationRate::Strict];
            ga.options.number_of_generations = Some(2);
            let result = ga.execute().unwrap();
            assert_eq!(result.invalid_objective_evaluations, 0);
            assert!(result.objective_evaluations > 32);
        }
    }
}

#[test]
fn rejects_a_discrete_domain_with_no_rounded_in_bounds_point() {
    let below_half = f64::from_bits(0.5_f64.to_bits() - 1);
    assert!(matches!(
        gadapt::Variable::new(below_half, 1.5, Some(1.0)),
        Err(gadapt::GAError::Configuration(_))
    ));
}

#[test]
fn cached_duplicate_fallback_stops_for_no_new_evaluations_without_certifying_absence() {
    let mut ga = GA::new(|_| 1.0);
    ga.add(0.25, 0.25, None).unwrap();
    ga.options.population_size = 4;
    ga.options.ensure_unique_individuals = true;
    ga.options.probe_cost_function = false;
    ga.options.reliability_mode = true;
    ga.options.cache_evaluations = true;
    ga.options.max_evaluations = Some(100);
    ga.options.acceptable_cost = Some(0.0);
    let out = ga.execute().unwrap();
    assert_eq!(out.termination_reason, Termination::NoProgress);
    assert_eq!(out.objective_evaluations, 1);
    assert_eq!(out.number_of_iterations, 20);
    assert_eq!(out.cached_objective_requests, 43);
    assert!(!out.acceptable);
    assert_eq!(out.discrete_absence_certified, None);
}

#[test]
fn explicit_grid_precision_distinguishes_integral_and_float_step_semantics() {
    use gadapt::{GridPrecision, Variable};
    let low = f64::from_bits(0.5_f64.to_bits() - 1);
    assert!(Variable::new(low, 1.5, Some(1.0)).is_err());
    let variable =
        Variable::new_with_precision(low, 1.5, Some(1.0), GridPrecision::DecimalPlaces(1)).unwrap();
    assert_eq!(variable.grid_point(0), Some(0.5));
    assert_eq!(variable.grid_point(1), Some(1.5));
    assert!(variable.contains(0.5) && variable.contains(1.5));
    assert!(!variable.contains(low) && !variable.contains(1.0));
    let rounded =
        Variable::new_with_precision(0.0, 1.0, Some(0.125), GridPrecision::DecimalPlaces(2))
            .unwrap();
    assert_eq!(rounded.grid_point(1), Some(0.12));
    assert!(!rounded.contains(0.125));
}

#[test]
fn explicit_precision_is_used_by_all_builtin_crossover_and_mutation_paths() {
    use gadapt::{Crossover, GridPrecision, Mutation, PopulationMutationRate, Variable};
    let variable = Variable::new_with_precision(
        f64::from_bits(0.5_f64.to_bits() - 1),
        1.5,
        Some(1.0),
        GridPrecision::DecimalPlaces(1),
    )
    .unwrap();
    for crossover in [
        Crossover::Blending,
        Crossover::Uniform,
        Crossover::Differential,
    ] {
        for mutation in [
            Mutation::Random,
            Mutation::Normal,
            Mutation::FixedNormal,
            Mutation::CostDiversityNormal,
            Mutation::ExtremePointed,
        ] {
            let mut ga = GA::new(|values| {
                assert!(variable.contains(values[0]), "{crossover:?}/{mutation:?}");
                values[0]
            });
            ga.variables.push(variable);
            ga.options.population_size = 4;
            ga.options.probe_cost_function = false;
            ga.options.auto_unique_for_discrete = false;
            ga.options.number_of_generations = Some(20);
            ga.options.max_evaluations = Some(20);
            ga.options.exit_criterion = ExitCriterion::Generations;
            ga.options.population_mutation_rates = vec![PopulationMutationRate::Strict];
            ga.options.crossover = crossover;
            ga.options.mutation = mutation;
            let result = ga.execute().unwrap();
            assert_eq!(result.objective_evaluations, 20);
            assert_eq!(result.invalid_objective_evaluations, 0);
        }
    }
}

#[test]
fn explicit_precision_drives_certification_and_never_certifies_collapsed_grid() {
    use gadapt::GridPrecision;
    for collapsed in [false, true] {
        let mut calls = 0;
        let mut ga = GA::new(|_| {
            calls += 1;
            1.0
        });
        if collapsed {
            ga.add_with_precision(0.0, 1.0, Some(0.25), GridPrecision::DecimalPlaces(0))
                .unwrap();
        } else {
            ga.add_with_precision(
                f64::from_bits(0.5_f64.to_bits() - 1),
                1.5,
                Some(1.0),
                GridPrecision::DecimalPlaces(1),
            )
            .unwrap();
        }
        ga.options.population_size = 4;
        ga.options.reliability_mode = true;
        ga.options.discrete_certification = true;
        ga.options.probe_cost_function = false;
        ga.options.max_evaluations = Some(if collapsed { 8 } else { 2 });
        ga.options.acceptable_cost = Some(0.0);
        let result = ga.execute().unwrap();
        drop(ga);
        assert_eq!(calls, result.objective_evaluations);
        if collapsed {
            assert!(!result.discrete_search_applied);
            assert_ne!(result.discrete_absence_certified, Some(true));
        } else {
            assert_eq!(calls, 2);
            assert_eq!(result.discrete_points_checked, Some(2));
            assert_eq!(result.discrete_absence_certified, Some(true));
        }
    }
}

#[test]
fn invalid_or_ineffective_precision_is_rejected_before_objective_calls() {
    use gadapt::{GridPrecision, Variable};
    for (step, places) in [(None, 1), (Some(1e-15), 1), (Some(0.1), 325)] {
        assert!(
            Variable::new_with_precision(0.0, 1.0, step, GridPrecision::DecimalPlaces(places))
                .is_err()
        );
    }
    let mut calls = 0;
    let mut ga = GA::new(|_| {
        calls += 1;
        1.0
    });
    ga.add(0.0, 1.0, Some(0.1)).unwrap();
    ga.variables[0].precision = GridPrecision::DecimalPlaces(325);
    assert_eq!(ga.variables[0].grid_point(0), None);
    assert!(!ga.variables[0].contains(0.0));
    assert!(matches!(
        ga.execute(),
        Err(gadapt::GAError::Configuration(_))
    ));
    drop(ga);
    assert_eq!(calls, 0);
    let finest =
        Variable::new_with_precision(0.0, 1.0, Some(0.25), GridPrecision::DecimalPlaces(324))
            .unwrap();
    assert_eq!(finest.grid_point(1), Some(0.25));
    let extreme = Variable::new_with_precision(
        f64::MAX,
        f64::MAX,
        Some(0.1),
        GridPrecision::DecimalPlaces(324),
    )
    .unwrap();
    assert_eq!(extreme.grid_point(0), Some(f64::MAX));
}

#[test]
fn discrete_timeout_after_exit_callback_does_not_count_an_unpaid_point() {
    use std::{cell::Cell, time::Duration};
    for paid_before_timeout in [0, 1] {
        let calls = Cell::new(0);
        let exits = Cell::new(0);
        let mut ga = GA::new(|_| {
            calls.set(calls.get() + 1);
            1.0
        });
        ga.add(0.0, 1.0, Some(1.0)).unwrap();
        ga.set_evaluation_counter(|| calls.get()).unwrap();
        ga.set_exit_callback(|| {
            exits.set(exits.get() + 1);
            if exits.get() == paid_before_timeout + 1 {
                // The callback returns false, but consumes the remaining
                // deadline before the next objective can be started.
                std::thread::sleep(Duration::from_millis(500));
            }
            false
        });
        ga.options.reliability_mode = true;
        ga.options.discrete_certification = true;
        ga.options.max_evaluations = Some(2);
        ga.options.acceptable_cost = Some(0.0);
        ga.options.timeout = Some(Duration::from_millis(500));
        let result = ga.execute().unwrap();
        assert_eq!(exits.get(), paid_before_timeout + 1);
        assert_eq!(calls.get(), paid_before_timeout);
        assert_eq!(result.objective_evaluations, calls.get());
        assert_eq!(result.physical_evaluations, Some(calls.get()));
        assert_eq!(result.discrete_points_checked, Some(calls.get()));
        assert_eq!(result.discrete_space_exhausted, Some(false));
        assert_eq!(result.discrete_absence_certified, Some(false));
        assert_eq!(result.termination_reason, Termination::Timeout);
        assert!(result.warnings.contains(&gadapt::RunWarning::Timeout));
        assert_eq!(result.best_objective, (calls.get() > 0).then_some(1.0));
    }
}
