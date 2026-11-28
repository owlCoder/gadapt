use gadapt::{Fitness, GA};
use std::path::PathBuf;
use std::process::Command;

#[test]
#[ignore = "requires GADAPT_PYTHON and GADAPT_PYTHON_SOURCE"]
fn python_and_rust_agree_on_contract_fixtures() {
    let interpreter = std::env::var_os("GADAPT_PYTHON").expect("path to Python with NumPy");
    let source = std::env::var_os("GADAPT_PYTHON_SOURCE").expect("path to Python checkout");
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/python_reference.py");
    let output = Command::new(interpreter)
        .env("PYTHONPATH", source)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg(script)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 150);
    for row in stdout.lines() {
        let fields: Vec<_> = row.split_whitespace().collect();
        match fields[0] {
            "parent-spread" => {
                check_parent_spread_fixture(&fields);
                continue;
            }
            "rounded-grid" => {
                let variable = gadapt::Variable::new(
                    fields[1].parse().unwrap(),
                    fields[2].parse().unwrap(),
                    Some(fields[3].parse().unwrap()),
                )
                .unwrap();
                let value = variable.grid_point(fields[4].parse().unwrap()).unwrap();
                assert_eq!(format!("{:016x}", value.to_bits()), fields[5], "{row}");
                let explicit = gadapt::Variable::new_with_precision(
                    variable.min,
                    variable.max,
                    variable.step,
                    gadapt::GridPrecision::DecimalPlaces(fields[7].parse().unwrap()),
                )
                .unwrap();
                let value = explicit.grid_point(fields[4].parse().unwrap()).unwrap();
                assert_eq!(format!("{:016x}", value.to_bits()), fields[6], "{row}");
                continue;
            }
            "constraint-tie" => {
                check_constraint_tie_fixture(&fields);
                continue;
            }
            "call-rate" => {
                check_call_rate_fixture(&fields);
                continue;
            }
            "epsilon-initial" => {
                check_epsilon_initial_fixture(&fields);
                continue;
            }
            "paired-configuration" => {
                check_paired_configuration_fixture(&fields);
                continue;
            }
            "operator-mutation" => {
                check_primitive_mutation_fixture(&fields);
                continue;
            }
            "mating" => {
                check_mating_fixture(&fields);
                continue;
            }
            "duplicates" => {
                check_duplicate_fixture(&fields);
                continue;
            }
            "columnar" => {
                check_columnar_fixture(&fields);
                continue;
            }
            "requested" | "initial-only" => {
                check_stop_fixture(&fields);
                continue;
            }
            "operator-pair" => {
                check_operator_pair_fixture(&fields);
                continue;
            }
            "failed-probe" => {
                check_failed_probe_fixture(&fields);
                continue;
            }
            "affine-zero" => {
                check_affine_zero_fixture(&fields);
                continue;
            }
            "gene-selectors" => {
                check_gene_selector_fixture(&fields);
                continue;
            }
            "scenario-penalty" => {
                check_scenario_fixture(&fields);
                continue;
            }
            _ => {}
        }
        let parse_float = |i: usize| fields[i].parse::<f64>().unwrap();
        let low = parse_float(0);
        let high = parse_float(1);
        let constrained = fields[5] == "1";
        let mut calls = Vec::new();
        let mut ga = GA::try_new(|x| {
            let value = x[0];
            calls.push(format!("{:016x}", value.to_bits()));
            if constrained {
                if value == high {
                    return Err("invalid endpoint".into());
                }
                return Ok(Fitness::Constrained {
                    objective: 1.0,
                    violation: f64::from(u8::from(value > low)),
                });
            }
            Ok(Fitness::Scalar(f64::from(u8::from(value != high))))
        });
        ga.add(low, high, Some(parse_float(2))).unwrap();
        ga.options.constraint_handling =
            constrained.then_some(gadapt::ConstraintMethod::FeasibilityRules);
        ga.options.reliability_mode = true;
        ga.options.max_evaluations = Some(fields[3].parse().unwrap());
        ga.options.acceptable_cost = Some(parse_float(4));
        ga.options.discrete_certification = true;
        let out = ga.execute().unwrap();
        assert!(out.discrete_search_applied, "{row}");
        assert_eq!(
            out.objective_evaluations,
            fields[6].parse().unwrap(),
            "{row}"
        );
        assert_eq!(
            out.valid_objective_evaluations,
            fields[7].parse().unwrap(),
            "{row}"
        );
        assert_eq!(
            out.discrete_absence_certified,
            Some(fields[8] == "1"),
            "{row}"
        );
        assert_eq!(out.acceptable, fields[9] == "1", "{row}");
        assert_eq!(
            out.invalid_objective_evaluations,
            fields[12].parse().unwrap(),
            "{row}"
        );
        assert_eq!(
            out.discrete_points_checked,
            Some(fields[13].parse().unwrap()),
            "{row}"
        );
        assert_eq!(
            out.discrete_space_size,
            Some(fields[14].parse().unwrap()),
            "{row}"
        );
        assert_eq!(
            out.discrete_space_exhausted,
            Some(fields[15] == "1"),
            "{row}"
        );
        let reason = match out.termination_reason {
            gadapt::Termination::AcceptableTarget => "acceptable_target",
            gadapt::Termination::DiscreteSpaceExhausted => "discrete_space_exhausted",
            other => panic!("unexpected certification termination: {other:?}"),
        };
        assert_eq!(reason, fields[16], "{row}");
        assert_eq!(
            format!("{:016x}", out.best_objective.unwrap().to_bits()),
            fields[17],
            "{row}"
        );
        assert_eq!(
            format!("{:016x}", out.best_violation.unwrap().to_bits()),
            fields[18],
            "{row}"
        );
        assert_eq!(
            format!("{:016x}", out.result_values[0].to_bits()),
            fields[10],
            "{row}"
        );
        drop(ga);
        assert_eq!(calls.join(","), fields[11], "{row}");
    }
}

fn check_paired_configuration_fixture(fields: &[&str]) {
    let mut ga = GA::new(|_| panic!("invalid configuration must precede objective calls"));
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.mutation_operator_policy = gadapt::MutationOperatorPolicy::Uniform;
    ga.options.mutation_credit_assignment = gadapt::MutationCreditAssignment::Paired;
    ga.options.max_mutated_variables = Some(1);
    ga.options.gene_mutation_selection = gadapt::GeneMutationSelection::Random;
    if fields[1] == "uniqueness" {
        ga.options.ensure_unique_individuals = true;
        ga.set_evaluation_counter(|| 0).unwrap();
    }
    assert_eq!(fields[2], "rejected");
    assert!(matches!(
        ga.execute(),
        Err(gadapt::GAError::Configuration(_))
    ));
}

fn check_constraint_tie_fixture(fields: &[&str]) {
    struct Initial(usize);
    impl gadapt::GeneticHooks for Initial {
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
    let mut ga = GA::constrained(|values| {
        [(10.0, 1.0), (-10.0, 1.0), (20.0, 2.0), (30.0, 3.0)][values[0] as usize]
    });
    ga.add(0.0, 3.0, Some(1.0)).unwrap();
    ga.set_hooks(Initial(0));
    ga.set_exit_callback(|| true);
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.constraint_penalty_weight = 2.0;
    ga.options.constraint_handling = Some(match fields[1] {
        "penalty" => gadapt::ConstraintMethod::Penalty,
        "adaptive_penalty" => gadapt::ConstraintMethod::AdaptivePenalty,
        "feasibility_rules" => gadapt::ConstraintMethod::FeasibilityRules,
        "epsilon" => gadapt::ConstraintMethod::Epsilon,
        _ => unreachable!(),
    });
    ga.options.number_of_generations = Some(3);
    ga.options.reliability_mode = fields[2] == "1";
    ga.options.max_evaluations = ga.options.reliability_mode.then_some(8);
    ga.options.acceptable_cost = ga.options.reliability_mode.then_some(-1000.0);
    let out = ga.execute().unwrap();
    assert!(out.success && !out.feasible);
    for (actual, expected) in [
        out.min_cost.unwrap(),
        out.best_objective.unwrap(),
        out.best_violation.unwrap(),
        out.result_values[0],
    ]
    .iter()
    .zip(&fields[3..])
    {
        let expected: f64 = expected.parse().unwrap();
        assert!(
            (actual - expected).abs() <= 2e-14,
            "{}: {actual} vs {expected}",
            fields.join(" ")
        );
    }
}

fn check_call_rate_fixture(fields: &[&str]) {
    use gadapt::{PhysicalObservation, PhysicalStatus, VerifiedCallRateBandit};
    let count = fields[1].parse::<usize>().unwrap();
    let mut bandit = VerifiedCallRateBandit::new(count, fields[2].parse().unwrap()).unwrap();
    for _ in 0..3 {
        bandit.add_operator();
    }
    assert_eq!(fields.len(), 10);
    let mut rng = gadapt::Rng::new(19);
    let choices = (0..24)
        .map(|_| bandit.choose(&mut rng).unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(choices.join(","), fields[6]);
    assert_eq!(format!("{:016x}", rng.next_u64()), fields[7]);
    for i in 0..600 {
        let status = [
            PhysicalStatus::VerifiedFeasible,
            PhysicalStatus::MeasuredInfeasible,
            PhysicalStatus::NumericallyUnknown,
        ][i % 7 % 3];
        let calls = if status == PhysicalStatus::VerifiedFeasible {
            count
        } else {
            1 + i % count
        };
        bandit
            .observe(
                i % 3,
                &PhysicalObservation {
                    status,
                    actual_calls: calls,
                    scenario_ids: (0..calls).map(|j| j.to_string()).collect(),
                    measured_violations: vec![
                        f64::from(u8::from(
                            status == PhysicalStatus::MeasuredInfeasible
                        ));
                        calls
                    ],
                },
            )
            .unwrap();
    }
    let mut rng = gadapt::Rng::new(29);
    let choices = (0..24)
        .map(|_| bandit.choose(&mut rng).unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(choices.join(","), fields[8]);
    assert_eq!(format!("{:016x}", rng.next_u64()), fields[9]);
    for (arm, expected) in bandit.summary().iter().zip(&fields[3..6]) {
        let expected: Vec<_> = expected
            .split(',')
            .map(|x| x.parse::<f64>().unwrap())
            .collect();
        let actual = [
            arm.stats.trials as f64,
            arm.stats.verified_successes as f64,
            arm.stats.unknown as f64,
            arm.stats.actual_calls as f64,
            arm.certified_success_per_true_call.unwrap(),
            arm.optimistic_score.unwrap(),
        ];
        for (&actual, expected) in actual.iter().zip(expected) {
            assert!(
                (actual - expected).abs() <= 2e-14,
                "{}: {actual} vs {expected}",
                fields.join(" ")
            );
        }
    }
}

fn check_epsilon_initial_fixture(fields: &[&str]) {
    struct Initial(usize);
    impl gadapt::GeneticHooks for Initial {
        fn initial_candidate(
            &mut self,
            _: &[gadapt::Variable],
            _: &mut gadapt::Rng,
        ) -> Option<Vec<f64>> {
            self.0 += 1;
            Some(vec![[0.05, 0.25, 1.0, 2.0][self.0 - 1]])
        }
    }
    let mut ga = GA::constrained(|values| (-values[0], values[0]));
    ga.add(0.0, 2.0, None).unwrap();
    ga.set_hooks(Initial(0));
    let phase: usize = fields[2].parse().unwrap();
    let mut checks = 0;
    ga.set_exit_callback(move || {
        checks += 1;
        checks > phase
    });
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.max_mutated_candidates = Some(0);
    ga.options.must_mutate_for_same_parents = false;
    ga.options.crossover = gadapt::Crossover::Differential;
    ga.options.crossover_probability = 0.0;
    ga.options.parent_selection = gadapt::ParentSelection::TopToBottom;
    ga.options.constraint_handling = Some(gadapt::ConstraintMethod::Epsilon);
    ga.options.number_of_generations = Some(fields[1].parse::<usize>().unwrap() - 1);
    let out = ga.execute().unwrap();
    assert!(
        (out.min_cost.unwrap() - fields[3].parse::<f64>().unwrap()).abs() <= 2e-14,
        "{}: {:?}",
        fields.join(" "),
        out.min_cost
    );
    assert_eq!(out.best_violation, Some(fields[4].parse().unwrap()));
    assert_eq!(out.objective_evaluations, 4 + 2 * phase);
}

fn check_primitive_mutation_fixture(fields: &[&str]) {
    use gadapt::{GeneMutationRate, GeneMutationSelection, GeneticHooks, Mutation, Rng, Variable};
    struct SharedDraws(u64);
    impl GeneticHooks for SharedDraws {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            Some(vec![0.5])
        }
        fn crossover_pair(
            &mut self,
            _: gadapt::CandidateView<'_>,
            _: gadapt::CandidateView<'_>,
            _: &[Variable],
            _: f64,
            _: &mut Rng,
        ) -> Option<[Vec<f64>; 2]> {
            Some([vec![0.5], vec![0.5]])
        }
        fn select_mutations(
            &mut self,
            _: &[gadapt::OffspringView<'_>],
            selected: &mut [bool],
            _: &mut Rng,
        ) {
            selected.fill(true);
        }
        fn update_diversity(
            &mut self,
            _: &[gadapt::CandidateView<'_>],
            cost: &mut f64,
            columns: &mut [f64],
        ) {
            *cost = 0.2;
            columns.fill(0.4);
        }
        fn select_genes(&mut self, _: &[f64], _: &[Variable], _: &mut [usize], rng: &mut Rng) {
            *rng = Rng::new(self.0);
        }
    }
    let mut observed = Vec::new();
    let mut ga = GA::new(|values| {
        observed.push(values[0]);
        1.0
    });
    ga.add(
        0.0,
        1.0,
        (fields[3] != "none").then(|| fields[3].parse().unwrap()),
    )
    .unwrap();
    ga.set_hooks(SharedDraws(fields[2].parse().unwrap()));
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.auto_unique_for_discrete = false;
    ga.options.max_evaluations = Some(5);
    ga.options.gene_mutation_selection = GeneMutationSelection::Random;
    ga.options.gene_mutation_rate = GeneMutationRate::Strict;
    ga.options.max_mutated_variables = Some(1);
    ga.options.mutation = match fields[1] {
        "random" => Mutation::Random,
        "fixed-normal" => Mutation::FixedNormal,
        "column-normal" => Mutation::Normal,
        "cost-normal" => Mutation::CostDiversityNormal,
        "extreme" => Mutation::ExtremePointed,
        _ => unreachable!(),
    };
    let out = ga.execute().unwrap();
    assert_eq!(out.objective_evaluations, 5);
    drop(ga);
    let expected: f64 = fields[4].parse().unwrap();
    assert!(
        (observed[4] - expected).abs() <= 2e-14,
        "{}: {} vs {expected}",
        fields.join(" "),
        observed[4]
    );
}

fn check_mating_fixture(fields: &[&str]) {
    let mut ga = GA::new(|values| {
        assert!((0.0..=1.0).contains(&values[0]));
        assert_eq!(values[1], 0.25);
        1.0
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.add(0.25, 0.25, None).unwrap();
    ga.options.population_size = 12;
    ga.options.exit_criterion = gadapt::ExitCriterion::Generations;
    ga.options.number_of_generations = Some(1);
    ga.options.number_of_crossover_parents = Some(fields[1].parse().unwrap());
    ga.options.parent_selection = gadapt::ParentSelection::TopToBottom;
    ga.options.crossover = gadapt::Crossover::Differential;
    ga.options.probe_cost_function = false;
    let out = ga.execute().unwrap();
    assert_eq!(out.objective_evaluations, fields[2].parse().unwrap());
    assert_eq!(
        format!("{:016x}", out.min_cost.unwrap().to_bits()),
        fields[3]
    );
}

fn check_duplicate_fixture(fields: &[&str]) {
    let mut calls = Vec::new();
    let mut ga = GA::new(|values| {
        calls.push(values[0]);
        if calls.len() == 5 {
            0.0
        } else {
            1.0
        }
    });
    ga.add(0.25, 0.25, None).unwrap();
    ga.options.population_size = 4;
    ga.options.reliability_mode = true;
    ga.options.ensure_unique_individuals = true;
    ga.options.must_mutate_for_same_parents = false;
    ga.options.exit_criterion = gadapt::ExitCriterion::Generations;
    ga.options.number_of_generations = Some(1);
    ga.options.probe_cost_function = false;
    ga.options.max_evaluations = Some(5);
    ga.options.acceptable_cost = Some(0.0);
    let out = ga.execute().unwrap();
    assert!(out.acceptable);
    assert_eq!(out.objective_evaluations, fields[1].parse().unwrap());
    assert_eq!(
        format!("{:016x}", out.best_objective.unwrap().to_bits()),
        fields[2]
    );
    drop(ga);
    assert_eq!(calls, [0.25; 5]);
}

fn check_columnar_fixture(fields: &[&str]) {
    use gadapt::{CandidateView, GeneticHooks, Rng, Variable};
    use std::cell::{Cell, RefCell};

    struct Replay<'a> {
        initial: Vec<f64>,
        offspring: Vec<f64>,
        samples: usize,
        births: usize,
        captured: &'a RefCell<Vec<f64>>,
    }
    impl GeneticHooks for Replay<'_> {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            let value = self.initial[self.samples % self.initial.len()];
            self.samples += 1;
            Some(vec![value])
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
            let value = self.offspring[self.births % self.offspring.len()];
            self.births += 1;
            Some(vec![value])
        }
        fn update_diversity(&mut self, _: &[CandidateView<'_>], _: &mut f64, columns: &mut [f64]) {
            self.captured.borrow_mut().push(columns[0]);
        }
    }

    let vector = |text: &str| text.split(',').map(|x| x.parse::<f64>().unwrap()).collect();
    let captured = RefCell::new(Vec::new());
    let counter = Cell::new(0);
    let mut ga = GA::new(|_| {
        counter.set(counter.get() + 1);
        if counter.get() <= 8 {
            1.0
        } else {
            0.0
        }
    });
    ga.add(fields[2].parse().unwrap(), fields[3].parse().unwrap(), None)
        .unwrap();
    ga.options.population_size = 8;
    ga.options.probe_cost_function = false;
    ga.options.max_mutated_candidates = Some(0);
    ga.options.must_mutate_for_same_parents = false;
    ga.options.exit_criterion = gadapt::ExitCriterion::Generations;
    ga.options.number_of_generations = Some(2);
    ga.options.columnar_diversity_metric = match fields[1] {
        "linear" => gadapt::DiversityMetric::Linear,
        "log_relative" => gadapt::DiversityMetric::LogRelative,
        metric => panic!("unexpected metric {metric}"),
    };
    ga.set_hooks(Replay {
        initial: vector(fields[4]),
        offspring: vector(fields[5]),
        captured: &captured,
        samples: 0,
        births: 0,
    });
    ga.execute().unwrap();
    let values = captured.borrow();
    assert_eq!(values.len(), 2);
    for (&actual, expected) in values.iter().zip(&fields[6..]) {
        let expected: f64 = expected.parse().unwrap();
        assert!(
            (actual - expected).abs() <= 2e-14,
            "{}: {actual} vs {expected}",
            fields.join(" ")
        );
    }
}

fn check_stop_fixture(fields: &[&str]) {
    use gadapt::{ConstraintMethod, ExitCriterion, SolutionStatus, Termination};
    let mut ga = if fields[0] == "requested" {
        let mut ga = GA::constrained(|_| (-10.0, 1.0));
        ga.options.constraint_handling = Some(ConstraintMethod::Penalty);
        ga.options.constraint_penalty_weight = 1.0;
        ga.options.requested_cost = 0.0;
        ga.options.exit_criterion = ExitCriterion::RequestedRankingCost;
        ga
    } else {
        let mut ga = GA::new(|_| 1.0);
        ga.options.exit_criterion = ExitCriterion::Generations;
        ga.options.number_of_generations = Some(0);
        ga
    };
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.capture_initial_population = true;
    let out = ga.execute().unwrap();
    assert_eq!(out.objective_evaluations, fields[1].parse().unwrap());
    assert_eq!(
        out.initial_population.as_ref().unwrap().len(),
        fields[3].parse::<usize>().unwrap()
    );
    assert_eq!(
        format!("{:016x}", out.min_cost.unwrap().to_bits()),
        fields[2]
    );
    assert_eq!(out.number_of_iterations, 0);
    if fields[0] == "requested" {
        assert_eq!(out.termination_reason, Termination::RequestedRankingCost);
        assert_eq!(out.solution_status, SolutionStatus::Infeasible);
    } else {
        assert_eq!(out.termination_reason, Termination::GenerationLimit);
    }
}

fn check_scenario_fixture(fields: &[&str]) {
    use gadapt::{
        PhysicalStatus, ScenarioMode, ScenarioObjective, ScenarioOutcome,
        ScenarioViolationAggregation,
    };
    use std::cell::Cell;
    let calls = Cell::new(0);
    let mut evaluator = ScenarioObjective::new(
        vec!["a".into(), "b".into()],
        2,
        ScenarioMode::Full,
        |_, id| {
            calls.set(calls.get() + 1);
            if id == "a" {
                ScenarioOutcome::Measured {
                    objective: 2.0,
                    violation: 0.25,
                }
            } else {
                ScenarioOutcome::Measured {
                    objective: 6.0,
                    violation: 0.75,
                }
            }
        },
        || calls.get(),
    )
    .unwrap()
    .with_violation_aggregation(ScenarioViolationAggregation::Sum);
    let assessment = evaluator.evaluate_candidate(&[0.0]).unwrap().unwrap();
    let (objective, violation) = assessment.fitness.unwrap().pair();
    assert_eq!(assessment.status, PhysicalStatus::MeasuredInfeasible);
    assert_eq!(assessment.actual_calls, fields[1].parse().unwrap());
    assert_eq!(
        format!("{:016x}", (objective + 4.0 * violation).to_bits()),
        fields[2]
    );
}

fn check_gene_selector_fixture(fields: &[&str]) {
    use gadapt::{
        GeneMutationRate, GeneMutationSelection, GeneMutationView, GeneticHooks, OffspringView,
        Rng, Sampling, Variable,
    };
    use std::cell::Cell;

    struct Observe<'a>(&'a Cell<usize>);
    impl GeneticHooks for Observe<'_> {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            Some(vec![0.25; 3])
        }
        fn select_mutations(
            &mut self,
            _: &[OffspringView<'_>],
            selected: &mut [bool],
            _: &mut Rng,
        ) {
            selected.fill(false);
            selected[0] = true;
        }
        fn mutate_gene(&mut self, gene: GeneMutationView<'_>, _: &mut Rng) -> Option<f64> {
            self.0.set(self.0.get() + 1);
            Some(gene.value + 0.01)
        }
    }

    let mut counts = Vec::new();
    for seed in 0..128 {
        let calls = Cell::new(0);
        let mut ga = GA::new(|_| 1.0);
        for _ in 0..3 {
            ga.add(0.0, 1.0, None).unwrap();
        }
        ga.set_hooks(Observe(&calls));
        ga.options.population_size = 4;
        ga.options.probe_cost_function = false;
        ga.options.max_evaluations = Some(5);
        ga.options.seed = seed;
        ga.options.gene_mutation_rate = GeneMutationRate::Strict;
        ga.options.max_mutated_variables = Some(3);
        ga.options.gene_mutation_sampling = Sampling::TopToBottom;
        ga.options.gene_mutation_selection = match fields[1] {
            "random" => GeneMutationSelection::Random,
            "columnar" => GeneMutationSelection::ColumnarDiversity,
            "mixed" => GeneMutationSelection::Mixed,
            _ => unreachable!(),
        };
        let out = ga.execute().unwrap();
        assert_eq!(out.objective_evaluations, 5);
        counts.push(calls.get());
    }
    assert_eq!(
        counts.iter().min().copied(),
        Some(fields[2].parse().unwrap())
    );
    assert_eq!(
        counts.iter().max().copied(),
        Some(fields[3].parse().unwrap())
    );
}

fn check_affine_zero_fixture(fields: &[&str]) {
    use gadapt::{CandidateView, DiversityMetric, GeneticHooks, Rng, Variable};
    use std::cell::{Cell, RefCell};
    struct Phases<'a> {
        cohort: &'a Cell<usize>,
        created: usize,
        coefficients: &'a RefCell<Vec<f64>>,
    }
    impl GeneticHooks for Phases<'_> {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            Some(vec![0.0])
        }
        fn ranking_key(&mut self, candidate: CandidateView<'_>) -> Option<f64> {
            Some(-candidate.values[0])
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
            self.created += 1;
            if self.created % 2 == 1 {
                self.cohort.set(self.cohort.get() + 1);
            }
            Some(vec![self.cohort.get() as f64])
        }
        fn update_diversity(&mut self, _: &[CandidateView<'_>], cost: &mut f64, _: &mut [f64]) {
            self.coefficients.borrow_mut().push(*cost);
        }
    }
    let phase = Cell::new(0);
    let calls = Cell::new(0);
    let coefficients = RefCell::new(Vec::new());
    let mut ga = GA::new(|_| {
        calls.set(calls.get() + 1);
        let position = calls.get() % 2;
        match phase.get() {
            1 => position as f64 * 100.0,
            2 => position as f64,
            _ => 0.0,
        }
    });
    ga.add(0.0, 10.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.cost_diversity_metric = DiversityMetric::AffineInvariant;
    ga.options.max_mutated_candidates = Some(0);
    ga.options.must_mutate_for_same_parents = false;
    ga.options.exit_criterion = gadapt::ExitCriterion::Generations;
    ga.options.number_of_generations = Some(4);
    ga.set_hooks(Phases {
        cohort: &phase,
        created: 0,
        coefficients: &coefficients,
    });
    ga.execute().unwrap();
    let actual = coefficients.borrow();
    assert_eq!(actual.len(), 4);
    for (&actual, expected) in actual.iter().zip(&fields[1..5]) {
        assert_eq!(actual, expected.parse::<f64>().unwrap());
    }
}

fn check_failed_probe_fixture(fields: &[&str]) {
    struct Interior;
    impl gadapt::GeneticHooks for Interior {
        fn initial_candidate(
            &mut self,
            _: &[gadapt::Variable],
            _: &mut gadapt::Rng,
        ) -> Option<Vec<f64>> {
            Some(vec![0.5])
        }
    }
    let mut calls = Vec::new();
    let mut ga = GA::try_new(|values| {
        calls.push(format!("{:016x}", values[0].to_bits()));
        if values[0] == 0.0 {
            Err("lower boundary failed".into())
        } else {
            Ok(gadapt::Fitness::Scalar(1.0))
        }
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(8);
    ga.options.acceptable_cost = Some(0.0);
    ga.options.number_of_generations = Some(0);
    ga.set_hooks(Interior);
    let out = ga.execute().unwrap();
    assert!(out.success);
    assert_eq!(out.objective_evaluations, fields[1].parse().unwrap());
    assert_eq!(out.invalid_objective_evaluations, 1);
    assert_eq!(out.warnings, [gadapt::RunWarning::InvalidBoundaryProbe]);
    drop(ga);
    assert_eq!(calls.join(","), fields[2]);
}

fn check_parent_spread_fixture(fields: &[&str]) {
    use gadapt::{CandidateView, GeneticHooks, OffspringView, Rng, Variable};
    use std::cell::Cell;
    struct Parents<'a> {
        initial: usize,
        selected: usize,
        pair: [usize; 2],
        expected: u64,
        captured: &'a Cell<bool>,
    }
    impl GeneticHooks for Parents<'_> {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            let index = self.initial;
            self.initial += 1;
            Some(vec![index as f64])
        }
        fn select_parent(&mut self, _: &[CandidateView<'_>], _: &mut Rng) -> Option<usize> {
            let index = self.pair[self.selected % 2];
            self.selected += 1;
            Some(index)
        }
        fn select_mutations(
            &mut self,
            children: &[OffspringView<'_>],
            selected: &mut [bool],
            _: &mut Rng,
        ) {
            assert_eq!(children.len(), 2);
            for child in children {
                assert_eq!(child.parent_cost_distance.to_bits(), self.expected);
            }
            self.captured.set(true);
            selected.fill(false);
        }
    }
    let mut costs: Vec<f64> = fields[2].split(',').map(|v| v.parse().unwrap()).collect();
    let survivors = costs.len();
    let worst = costs[survivors - 1] + 2.0 * (costs[survivors - 1] - costs[0]);
    costs.resize(2 * survivors, worst);
    let raw_python = u64::from_str_radix(fields[5], 16).unwrap();
    let exact_ratio = u64::from_str_radix(fields[6], 16).unwrap();
    if fields[1] == "0" {
        assert_ne!(raw_python, exact_ratio, "document the Python artifact");
    } else {
        assert_eq!(raw_python, exact_ratio, "scaled source equivalence");
    }
    let captured = Cell::new(false);
    let calls = Cell::new(0);
    let mut ga = GA::new(|values| {
        calls.set(calls.get() + 1);
        costs[values[0] as usize]
    });
    ga.add(0.0, (costs.len() - 1) as f64, None).unwrap();
    ga.set_hooks(Parents {
        initial: 0,
        selected: 0,
        pair: [fields[3].parse().unwrap(), fields[4].parse().unwrap()],
        expected: exact_ratio,
        captured: &captured,
    });
    ga.options.population_size = costs.len();
    ga.options.probe_cost_function = false;
    ga.options.number_of_crossover_parents = Some(2);
    ga.options.number_of_generations = Some(1);
    ga.options.max_evaluations = Some(costs.len() + 2);
    let result = ga.execute().unwrap();
    drop(ga);
    assert!(captured.get());
    assert_eq!(result.objective_evaluations, costs.len() + 2);
    assert_eq!(calls.get(), result.objective_evaluations);
    assert_eq!(result.invalid_objective_evaluations, 0);
}

fn check_operator_pair_fixture(fields: &[&str]) {
    use gadapt::{Crossover, GeneticHooks, ParentSelection, Rng, Variable};
    struct InitialRows {
        next: usize,
        pool: usize,
    }
    const ROWS: [[f64; 3]; 6] = [
        [0.0, 0.25, 1.0],
        [1.0, 0.75, 0.0],
        [0.5, 0.5, 0.25],
        [0.75, 0.0, 0.5],
        [0.25, 1.0, 0.75],
        [0.0, 0.0, 0.0],
    ];
    impl GeneticHooks for InitialRows {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            let values = ROWS[self.next % self.pool].to_vec();
            self.next += 1;
            Some(values)
        }
    }
    let pool = fields[3].parse::<usize>().unwrap();
    let step = (fields[4] != "none").then(|| fields[4].parse::<f64>().unwrap());
    let mut observed = Vec::new();
    let mut ga = GA::new(|values| {
        observed.push(values.to_vec());
        1.0
    });
    for _ in 0..3 {
        ga.add(0.0, 1.0, step).unwrap();
    }
    ga.set_hooks(InitialRows { next: 0, pool });
    ga.options.population_size = 2 * pool;
    ga.options.seed = fields[2].parse().unwrap();
    ga.options.probe_cost_function = false;
    ga.options.auto_unique_for_discrete = false;
    ga.options.parent_selection = ParentSelection::TopToBottom;
    ga.options.crossover_probability = 0.6;
    ga.options.number_of_generations = Some(1);
    ga.options.max_mutated_candidates = Some(0);
    ga.options.must_mutate_for_same_parents = false;
    ga.options.crossover = match fields[1].split('-').next().unwrap() {
        "blending" => Crossover::Blending,
        "uniform" => Crossover::Uniform,
        "differential" => Crossover::Differential,
        _ => unreachable!(),
    };
    let result = ga.execute().unwrap();
    assert_eq!(result.invalid_objective_evaluations, 0);
    drop(ga);
    for (child, text) in observed[2 * pool..2 * pool + 2].iter().zip(&fields[5..]) {
        let expected: Vec<_> = text.split(',').map(|x| x.parse::<f64>().unwrap()).collect();
        for (&actual, expected) in child.iter().zip(expected) {
            assert!(
                (actual - expected).abs() < 2e-14,
                "{}: {actual} vs {expected}",
                fields.join(" ")
            );
        }
    }
}
