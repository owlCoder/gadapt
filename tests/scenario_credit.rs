use std::cell::Cell;

#[test]
fn expired_scenario_immigrant_does_not_count_as_an_admitted_replacement() {
    use gadapt::{GeneticHooks, Rng, Variable};
    use std::time::Duration;
    struct SlowImmigrant;
    impl GeneticHooks for SlowImmigrant {
        fn initial_candidate(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            Some(vec![0.25])
        }
        fn immigrant(&mut self, _: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
            std::thread::sleep(Duration::from_millis(500));
            Some(vec![0.75])
        }
    }
    let calls = Cell::new(0);
    let source = ScenarioObjective::new(
        vec!["a".into(), "b".into()],
        16,
        ScenarioMode::Full,
        |_, _| {
            calls.set(calls.get() + 1);
            ScenarioOutcome::Measured {
                objective: 1.0,
                violation: 0.0,
            }
        },
        || calls.get(),
    )
    .unwrap();
    let mut ga = GA::with_scenarios(source);
    ga.add(0.0, 1.0, None).unwrap();
    ga.set_hooks(SlowImmigrant);
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.timeout = Some(Duration::from_millis(500));
    ga.options.immigration_number = 1;
    let result = ga.execute().unwrap();
    drop(ga);
    assert_eq!(calls.get(), 8);
    assert_eq!(result.physical_evaluations, Some(calls.get()));
    assert_eq!(result.objective_evaluations, 4);
    assert_eq!(result.termination_reason, Termination::Timeout);
    assert_eq!(result.best_objective, Some(1.0));
    assert_eq!(result.immigration_events, 0);
    let summary = result.scenario_summary.unwrap();
    assert_eq!(summary.actual_calls, calls.get());
    assert_eq!(summary.candidate_requests, 4);
    assert_eq!(summary.complete_candidates, 4);
    assert_eq!(summary.verified_feasible_candidates, 4);
}

use gadapt::{
    CandidateView, GeneticHooks, MutationCredit, MutationCreditAssignment, MutationOperatorPolicy,
    Rng, ScenarioMode, ScenarioObjective, ScenarioOutcome, SolutionStatus, Termination, GA,
};

fn ids() -> Vec<String> {
    ["a", "b", "c"].into_iter().map(str::to_owned).collect()
}

struct SameParent;
impl GeneticHooks for SameParent {
    fn select_mutations(
        &mut self,
        _: &[gadapt::OffspringView<'_>],
        selected: &mut [bool],
        _: &mut Rng,
    ) {
        selected.fill(true);
    }
    fn select_parent(&mut self, _: &[CandidateView<'_>], _: &mut Rng) -> Option<usize> {
        Some(0)
    }
}

#[test]
fn paired_baseline_and_offspring_share_hard_budget() {
    let calls = Cell::new(0);
    let mut ga = GA::new(|x| {
        calls.set(calls.get() + 1);
        x[0]
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.set_evaluation_counter(|| calls.get()).unwrap();
    ga.set_hooks(SameParent);
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.mutation_operator_policy = MutationOperatorPolicy::Uniform;
    ga.options.mutation_credit_assignment = MutationCreditAssignment::Paired;
    ga.options.max_evaluations = Some(7);
    let result = ga.execute().unwrap();
    assert_eq!(result.objective_evaluations, 7);
    assert_eq!(result.verified_callback_calls, Some(7));
    assert_eq!(result.objective_evaluations, calls.get());
    assert_eq!(result.paired_baseline_evaluations, 1);
    assert_eq!(result.paired_incomplete_trials, 1);
    let observations: usize = result
        .operator_credit_summary
        .unwrap()
        .iter()
        .map(|s| s.observations)
        .sum();
    assert_eq!(observations, 1);
}

#[test]
fn censored_failure_and_unknown_never_create_a_feasible_incumbent() {
    let calls = Cell::new(0);
    let source = ScenarioObjective::new(
        ids(),
        11,
        ScenarioMode::StopFixed,
        |x, _| {
            calls.set(calls.get() + 1);
            if x[0] < 0.5 {
                ScenarioOutcome::Unknown
            } else {
                ScenarioOutcome::Measured {
                    objective: 0.0,
                    violation: 1.0,
                }
            }
        },
        || calls.get(),
    )
    .unwrap();
    let mut ga = GA::with_scenarios(source);
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.acceptable_cost = Some(0.0);
    let result = ga.execute().unwrap();
    let summary = result.scenario_summary.unwrap();
    assert_eq!(summary.actual_calls, 9);
    assert_eq!(summary.actual_calls, calls.get());
    assert_eq!(summary.verified_feasible_candidates, 0);
    assert_eq!(summary.complete_candidates, 0);
    assert_eq!(summary.unobserved_scenarios, 18);
    assert_eq!(
        summary.unknown_candidates + summary.screened_infeasible_candidates,
        9
    );
    assert_eq!(result.solution_status, SolutionStatus::NoValidEvaluation);
    assert_eq!(result.best_objective, None);
    assert_eq!(result.termination_reason, Termination::PhysicalBudget);
}

#[test]
fn feasible_target_requires_every_scenario() {
    let calls = Cell::new(0);
    let source = ScenarioObjective::new(
        ids(),
        12,
        ScenarioMode::StopAdaptive,
        |_, _| {
            calls.set(calls.get() + 1);
            ScenarioOutcome::Measured {
                objective: 3.0,
                violation: 0.0,
            }
        },
        || calls.get(),
    )
    .unwrap();
    let mut ga = GA::with_scenarios(source);
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.probe_cost_function = false;
    ga.options.acceptable_cost = Some(3.0);
    let result = ga.execute().unwrap();
    assert_eq!(result.termination_reason, Termination::AcceptableTarget);
    assert_eq!(calls.get(), 3);
    assert_eq!(result.objective_evaluations, 1);
    assert_eq!(result.best_objective, Some(3.0));
    assert_eq!(
        result
            .scenario_summary
            .unwrap()
            .verified_feasible_candidates,
        1
    );
}

#[test]
fn counter_contract_failure_stops_before_another_callback() {
    let calls = Cell::new(0);
    let source = ScenarioObjective::new(
        ids(),
        9,
        ScenarioMode::Full,
        |_, _| {
            calls.set(calls.get() + 1);
            ScenarioOutcome::Unknown
        },
        || 0,
    )
    .unwrap();
    let mut ga = GA::with_scenarios(source);
    ga.add(0.0, 1.0, None).unwrap();
    assert!(matches!(ga.execute(), Err(gadapt::GAError::Evaluation(_))));
    assert_eq!(calls.get(), 1);
}

#[test]
fn true_call_policy_attributes_paid_unknown_and_verified_trials() {
    let calls = Cell::new(0);
    let source = ScenarioObjective::new(
        ids(),
        180,
        ScenarioMode::StopFixed,
        |_, scenario| {
            let before = calls.get();
            calls.set(before + 1);
            if scenario == "a" && before % 2 == 0 {
                ScenarioOutcome::Unknown
            } else {
                ScenarioOutcome::Measured {
                    objective: 1.0,
                    violation: 0.0,
                }
            }
        },
        || calls.get(),
    )
    .unwrap();
    let mut ga = GA::with_scenarios(source);
    ga.add(0.0, 1.0, None).unwrap();
    ga.set_hooks(SameParent);
    ga.options.probe_cost_function = false;
    ga.options.population_size = 4;
    ga.options.number_of_generations = Some(20);
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(100);
    ga.options.acceptable_cost = Some(-1.0);
    ga.options.mutation_operator_policy = MutationOperatorPolicy::UcbTrueCallRate;
    ga.options.mutation_operator_credit = MutationCredit::CensoredVerifiedPerCost;
    let result = ga.execute().unwrap();
    let arms = result.physical_operator_credit.unwrap();
    let paid: u64 = arms.iter().map(|a| a.stats.actual_calls).sum();
    let unknown: u64 = arms.iter().map(|a| a.stats.unknown).sum();
    let verified: u64 = arms.iter().map(|a| a.stats.verified_successes).sum();
    assert!(paid <= calls.get() as u64);
    assert!(unknown > 0 && verified > 0);
    assert_eq!(paid, unknown + 3 * verified);
}

#[test]
fn standalone_screening_preserves_observed_and_unobserved_source_entries() {
    let calls = Cell::new(0);
    let mut source = ScenarioObjective::new(
        ids(),
        3,
        ScenarioMode::StopFixed,
        |_, scenario| {
            calls.set(calls.get() + 1);
            let violation = if scenario == "b" { 0.5 } else { 0.0 };
            ScenarioOutcome::Measured {
                objective: 2.0,
                violation,
            }
        },
        || calls.get(),
    )
    .unwrap();
    let assessment = source.evaluate_candidate(&[0.5]).unwrap().unwrap();
    assert_eq!(
        assessment.status,
        gadapt::PhysicalStatus::MeasuredInfeasible
    );
    assert_eq!(assessment.actual_calls, 2);
    assert!(matches!(
        assessment.observations[0],
        Some(ScenarioOutcome::Measured { violation, .. }) if violation == 0.0
    ));
    assert!(matches!(
        assessment.observations[1],
        Some(ScenarioOutcome::Measured { violation, .. }) if violation == 0.5
    ));
    assert!(assessment.observations[2].is_none());
    assert!(assessment.fitness.is_none());
    assert!(source.evaluate_candidate(&[0.5]).unwrap().is_none());
    assert_eq!(calls.get(), 2);
    assert_eq!(source.summary().refused_requests, 1);
}

#[test]
fn stop_adaptive_order_is_learned_from_the_cumulative_summary() {
    // Documented behavior: the StopAdaptive visit order is derived from the
    // cumulative per-scenario counters (never reset), so after a scenario
    // failed it is visited first — including in later execute() calls on the
    // same adapter.
    let calls = Cell::new(0);
    let visited = std::cell::RefCell::new(Vec::new());
    let mut source = ScenarioObjective::new(
        vec!["a".into(), "b".into()],
        8,
        ScenarioMode::StopAdaptive,
        |_, scenario| {
            calls.set(calls.get() + 1);
            visited.borrow_mut().push(scenario.to_owned());
            if scenario == "b" {
                ScenarioOutcome::Measured {
                    objective: 1.0,
                    violation: 1.0,
                }
            } else {
                ScenarioOutcome::Measured {
                    objective: 1.0,
                    violation: 0.0,
                }
            }
        },
        || calls.get(),
    )
    .unwrap();
    source.evaluate_candidate(&[0.0]).unwrap();
    source.evaluate_candidate(&[0.0]).unwrap();
    let visited = visited.borrow();
    assert_eq!(&visited[..2], &["a".to_string(), "b".to_string()]);
    assert_eq!(
        visited.len(),
        3,
        "second candidate stops after the infeasible b"
    );
    assert_eq!(visited[2], "b", "b is re-prioritized after its failure");
}

#[test]
fn full_mode_counts_infeasible_plus_unknown_as_screened_not_unknown() {
    // Documented counter semantics: in Full mode the whole suite is always
    // paid for, so a candidate with a measured infeasibility and an unknown
    // outcome is not "screened" (nothing was skipped) but is also not
    // complete; it lands in screened_infeasible_candidates, not in
    // unknown_candidates.
    let calls = Cell::new(0);
    let mut source = ScenarioObjective::new(
        vec!["a".into(), "b".into()],
        4,
        ScenarioMode::Full,
        |_, scenario| {
            calls.set(calls.get() + 1);
            if scenario == "a" {
                ScenarioOutcome::Measured {
                    objective: 1.0,
                    violation: 0.5,
                }
            } else {
                ScenarioOutcome::Unknown
            }
        },
        || calls.get(),
    )
    .unwrap();
    let assessment = source.evaluate_candidate(&[0.0]).unwrap().unwrap();
    assert_eq!(assessment.actual_calls, 2);
    assert_eq!(
        assessment.status,
        gadapt::PhysicalStatus::MeasuredInfeasible
    );
    let summary = source.summary();
    assert_eq!(summary.actual_calls, 2);
    assert_eq!(summary.complete_candidates, 0);
    assert_eq!(summary.screened_infeasible_candidates, 1);
    assert_eq!(summary.unknown_candidates, 0);
    assert_eq!(summary.unobserved_scenarios, 0);
}

#[test]
fn custom_hooks_distinguish_screening_surrogates_from_complete_and_cached_objectives() {
    struct Inspect<'a> {
        initial: usize,
        partial_seen: &'a Cell<usize>,
        complete_seen: &'a Cell<usize>,
    }
    impl GeneticHooks for Inspect<'_> {
        fn initial_candidate(&mut self, _: &[gadapt::Variable], _: &mut Rng) -> Option<Vec<f64>> {
            self.initial += 1;
            Some(vec![if self.initial == 1 { 0.25 } else { 0.75 }])
        }
        fn ranking_key(&mut self, candidate: CandidateView<'_>) -> Option<f64> {
            if candidate.values[0] == 0.25 {
                assert!(!candidate.evaluation_complete);
                assert_eq!(candidate.objective, None);
                assert_eq!(candidate.violation, Some(1.0));
                assert!(candidate.score.unwrap() > 2.0);
                self.partial_seen.set(self.partial_seen.get() + 1);
            } else {
                assert!(candidate.evaluation_complete);
                assert_eq!(candidate.objective, Some(2.0));
                assert_eq!(candidate.violation, Some(0.0));
                self.complete_seen.set(self.complete_seen.get() + 1);
            }
            None
        }
    }
    let calls = Cell::new(0);
    let partial_seen = Cell::new(0);
    let complete_seen = Cell::new(0);
    let source = ScenarioObjective::new(
        ids(),
        12,
        ScenarioMode::StopFixed,
        |x, _| {
            calls.set(calls.get() + 1);
            ScenarioOutcome::Measured {
                objective: 2.0,
                violation: f64::from(u8::from(x[0] < 0.5)),
            }
        },
        || calls.get(),
    )
    .unwrap();
    let mut ga = GA::with_scenarios(source);
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.cache_evaluations = true;
    ga.options.number_of_generations = Some(0);
    ga.set_hooks(Inspect {
        initial: 0,
        partial_seen: &partial_seen,
        complete_seen: &complete_seen,
    });
    let out = ga.execute().unwrap();
    assert_eq!(partial_seen.get(), 1);
    assert_eq!(complete_seen.get(), 3);
    assert_eq!(out.cached_objective_requests, 2);
    assert_eq!(out.best_objective, Some(2.0));
    assert_eq!(out.physical_evaluations, Some(4));
    assert_eq!(calls.get(), 4);
}

#[test]
fn paired_baseline_is_auxiliary_unless_verification_is_requested() {
    struct FixedGenome;
    impl GeneticHooks for FixedGenome {
        fn select_mutations(
            &mut self,
            _: &[gadapt::OffspringView<'_>],
            selected: &mut [bool],
            _: &mut Rng,
        ) {
            selected.fill(true);
        }
        fn initial_candidate(&mut self, _: &[gadapt::Variable], _: &mut Rng) -> Option<Vec<f64>> {
            Some(vec![0.75])
        }
        fn crossover(
            &mut self,
            _: &[f64],
            _: &[f64],
            _: &[f64],
            _: &[gadapt::Variable],
            _: f64,
            _: &mut Rng,
        ) -> Option<Vec<f64>> {
            Some(vec![0.25])
        }
    }
    for reliability in [false, true] {
        let calls = Cell::new(0);
        let mut ga = GA::new(|x| {
            calls.set(calls.get() + 1);
            if x[0] == 0.25 {
                0.0
            } else {
                1.0
            }
        });
        ga.add(0.0, 1.0, None).unwrap();
        ga.set_evaluation_counter(|| calls.get()).unwrap();
        ga.set_hooks(FixedGenome);
        ga.options.population_size = 4;
        ga.options.probe_cost_function = false;
        ga.options.number_of_generations = Some(1);
        ga.options.max_evaluations = Some(8);
        ga.options.mutation = gadapt::Mutation::Random;
        ga.options.mutation_operator_policy = MutationOperatorPolicy::Uniform;
        ga.options.mutation_credit_assignment = MutationCreditAssignment::Paired;
        ga.options.reliability_mode = reliability;
        ga.options.acceptable_cost = reliability.then_some(-1.0);
        let result = ga.execute().unwrap();
        assert_eq!(result.paired_baseline_evaluations, 2);
        assert_eq!(result.objective_evaluations, 8);
        assert_eq!(
            result.best_objective,
            Some(if reliability { 0.0 } else { 1.0 })
        );
    }
}

#[test]
fn scenario_budget_remains_spent_across_standalone_and_ga_calls() {
    let calls = Cell::new(0);
    let mut source = ScenarioObjective::new(
        ids(),
        9,
        ScenarioMode::Full,
        |_, _| {
            calls.set(calls.get() + 1);
            ScenarioOutcome::Measured {
                objective: 1.0,
                violation: 0.0,
            }
        },
        || calls.get(),
    )
    .unwrap();
    source.evaluate_candidate(&[0.25]).unwrap().unwrap();
    assert_eq!(calls.get(), 3);
    let mut ga = GA::with_scenarios(source);
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.probe_cost_function = false;
    ga.options.max_evaluations = Some(20);
    let out = ga.execute().unwrap();
    assert_eq!(out.physical_evaluations, Some(6));
    assert_eq!(out.objective_evaluations, 2);
    assert_eq!(out.scenario_summary.as_ref().unwrap().actual_calls, 9);
    assert_eq!(out.termination_reason, Termination::PhysicalBudget);
    assert_eq!(calls.get(), 9);
    let second = ga.execute().unwrap();
    assert_eq!(second.physical_evaluations, Some(0));
    assert_eq!(second.objective_evaluations, 0);
    assert_eq!(second.scenario_summary.as_ref().unwrap().actual_calls, 9);
    assert_eq!(second.termination_reason, Termination::PhysicalBudget);
    assert_eq!(calls.get(), 9);
}

#[test]
fn corrupt_scenario_accounting_cannot_be_retried_as_a_new_run() {
    let calls = Cell::new(0);
    let source = ScenarioObjective::new(
        ids(),
        9,
        ScenarioMode::Full,
        |_, _| {
            calls.set(calls.get() + 1);
            ScenarioOutcome::Unknown
        },
        || 0,
    )
    .unwrap();
    let mut ga = GA::with_scenarios(source);
    ga.add(0.0, 1.0, None).unwrap();
    assert!(matches!(ga.execute(), Err(gadapt::GAError::Evaluation(_))));
    assert_eq!(calls.get(), 1);
    assert!(matches!(ga.execute(), Err(gadapt::GAError::Evaluation(_))));
    assert_eq!(calls.get(), 1);
}

#[test]
fn callback_counter_is_audited_before_a_cached_request() {
    struct Disturb<'a> {
        calls: &'a Cell<usize>,
        samples: usize,
    }
    impl GeneticHooks for Disturb<'_> {
        fn initial_candidate(&mut self, _: &[gadapt::Variable], _: &mut Rng) -> Option<Vec<f64>> {
            self.samples += 1;
            if self.samples == 2 {
                self.calls.set(self.calls.get() + 1);
            }
            Some(vec![0.25])
        }
    }
    let calls = Cell::new(0);
    let mut ga = GA::new(|_| {
        calls.set(calls.get() + 1);
        1.0
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.cache_evaluations = true;
    ga.options.probe_cost_function = false;
    ga.set_hooks(Disturb {
        calls: &calls,
        samples: 0,
    });
    ga.set_evaluation_counter(|| calls.get()).unwrap();
    assert!(matches!(ga.execute(), Err(gadapt::GAError::Evaluation(_))));
    assert_eq!(calls.get(), 2);
    assert!(matches!(ga.execute(), Err(gadapt::GAError::Evaluation(_))));
    assert_eq!(calls.get(), 2);
}

#[test]
fn final_accounting_audits_hooks_and_events_even_when_no_next_evaluation_exists() {
    struct DisturbRanking<'a>(&'a Cell<usize>, bool);
    impl GeneticHooks for DisturbRanking<'_> {
        fn ranking_key(&mut self, _: CandidateView<'_>) -> Option<f64> {
            if !self.1 {
                self.1 = true;
                self.0.set(self.0.get() + 1);
            }
            None
        }
    }
    for scenarios in [false, true] {
        for stage in ["ranking", "generation", "finished", "discrete-finished"] {
            let calls = Cell::new(0);
            let mut ga = if scenarios {
                GA::with_scenarios(
                    ScenarioObjective::new(
                        ids(),
                        30,
                        ScenarioMode::Full,
                        |_, _| {
                            calls.set(calls.get() + 1);
                            ScenarioOutcome::Measured {
                                objective: 1.0,
                                violation: 0.0,
                            }
                        },
                        || calls.get(),
                    )
                    .unwrap(),
                )
            } else {
                let mut ga = GA::new(|_| {
                    calls.set(calls.get() + 1);
                    1.0
                });
                ga.set_evaluation_counter(|| calls.get()).unwrap();
                ga
            };
            ga.add(0.0, 1.0, (stage == "discrete-finished").then_some(0.5))
                .unwrap();
            ga.options.population_size = 4;
            ga.options.probe_cost_function = false;
            ga.options.number_of_generations = Some(usize::from(stage == "generation"));
            ga.options.max_evaluations = Some(6);
            if stage == "ranking" {
                ga.set_hooks(DisturbRanking(&calls, false));
                ga.set_event_listener(|_| panic!("no final result with corrupt accounting"));
            } else {
                ga.set_event_listener(|event| {
                    let disturb = matches!(event, gadapt::RunEvent::Generation { .. })
                        == (stage == "generation");
                    if disturb {
                        calls.set(calls.get() + 1);
                    }
                });
            }
            if stage == "discrete-finished" {
                ga.options.reliability_mode = true;
                ga.options.discrete_certification = true;
                ga.options.acceptable_cost = Some(0.0);
            }
            assert!(
                matches!(ga.execute(), Err(gadapt::GAError::Evaluation(_))),
                "scenarios={scenarios}, stage={stage}"
            );
            let at_failure = calls.get();
            assert!(matches!(ga.execute(), Err(gadapt::GAError::Evaluation(_))));
            assert_eq!(calls.get(), at_failure);
        }
    }
}

#[test]
fn paired_credit_rejects_an_explicit_conflicting_gene_limit() {
    let calls = Cell::new(0);
    let mut ga = GA::new(|_| {
        calls.set(calls.get() + 1);
        1.0
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.set_evaluation_counter(|| calls.get()).unwrap();
    ga.options.mutation_operator_policy = MutationOperatorPolicy::Uniform;
    ga.options.mutation_credit_assignment = MutationCreditAssignment::Paired;
    ga.options.max_mutated_variables = Some(2);
    assert!(matches!(
        ga.execute(),
        Err(gadapt::GAError::Configuration(_))
    ));
    assert_eq!(calls.get(), 0);
}

#[test]
fn paired_credit_requires_independent_evidence_before_any_objective_call() {
    let calls = Cell::new(0);
    let mut ga = GA::new(|_| {
        calls.set(calls.get() + 1);
        1.0
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.mutation_operator_policy = MutationOperatorPolicy::Uniform;
    ga.options.mutation_credit_assignment = MutationCreditAssignment::Paired;
    assert!(matches!(
        ga.execute(),
        Err(gadapt::GAError::Configuration(message)) if message.contains("independent physical")
    ));
    assert_eq!(calls.get(), 0);
}

#[test]
fn paired_credit_rejects_both_explicit_and_resolved_uniqueness_retries() {
    for discrete in [false, true] {
        let calls = Cell::new(0);
        let mut ga = GA::new(|_| {
            calls.set(calls.get() + 1);
            1.0
        });
        ga.add(0.0, 1.0, discrete.then_some(0.5)).unwrap();
        ga.set_evaluation_counter(|| calls.get()).unwrap();
        ga.options.mutation_operator_policy = MutationOperatorPolicy::Uniform;
        ga.options.mutation_credit_assignment = MutationCreditAssignment::Paired;
        ga.options.ensure_unique_individuals = !discrete;
        assert!(matches!(
            ga.execute(),
            Err(gadapt::GAError::Configuration(message)) if message.contains("uniqueness retries")
        ));
        assert_eq!(calls.get(), 0);

        ga.options.auto_unique_for_discrete = false;
        ga.options.ensure_unique_individuals = false;
        ga.options.population_size = 4;
        ga.options.probe_cost_function = false;
        ga.options.number_of_generations = Some(1);
        ga.set_hooks(SameParent);
        let out = ga.execute().unwrap();
        assert_eq!(out.paired_baseline_evaluations, 2);
        assert_eq!(out.verified_callback_calls, Some(8));
    }
}

#[test]
fn charged_but_invalid_paired_baselines_are_not_counted() {
    // Documented semantics of RunResult::paired_baseline_evaluations: only
    // baselines that were both charged to the budget and valid are counted;
    // a charged but invalid baseline is not (the Python reference counts it
    // as an abandoned pair instead).
    let calls = Cell::new(0);
    let mut ga = GA::new(|_| {
        calls.set(calls.get() + 1);
        f64::NAN
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.set_evaluation_counter(|| calls.get()).unwrap();
    ga.options.mutation_operator_policy = MutationOperatorPolicy::Uniform;
    ga.options.mutation_credit_assignment = MutationCreditAssignment::Paired;
    ga.options.ensure_unique_individuals = false;
    ga.options.auto_unique_for_discrete = false;
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.number_of_generations = Some(1);
    ga.set_hooks(SameParent);
    let out = ga.execute().unwrap();
    assert!(calls.get() > 0, "paired baselines were charged");
    assert_eq!(out.paired_baseline_evaluations, 0);
}

#[test]
fn paired_baseline_is_evaluated_before_the_custom_mutation_hook() {
    struct MutationAfterProbe<'a>(&'a Cell<usize>);
    impl GeneticHooks for MutationAfterProbe<'_> {
        fn initial_candidate(&mut self, _: &[gadapt::Variable], _: &mut Rng) -> Option<Vec<f64>> {
            Some(vec![0.75])
        }
        fn select_mutations(
            &mut self,
            _: &[gadapt::OffspringView<'_>],
            selected: &mut [bool],
            _: &mut Rng,
        ) {
            selected.fill(true);
        }
        fn mutate_gene(&mut self, gene: gadapt::GeneMutationView<'_>, _: &mut Rng) -> Option<f64> {
            assert_eq!(
                self.0.get(),
                5,
                "the paid paired baseline must precede mutation"
            );
            Some(gene.value * 0.5)
        }
    }
    let calls = Cell::new(0);
    let mut ga = GA::new(|x| {
        calls.set(calls.get() + 1);
        x[0]
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.max_evaluations = Some(6);
    ga.options.mutation_operator_policy = MutationOperatorPolicy::Uniform;
    ga.options.mutation_credit_assignment = MutationCreditAssignment::Paired;
    ga.set_evaluation_counter(|| calls.get()).unwrap();
    ga.set_hooks(MutationAfterProbe(&calls));
    let out = ga.execute().unwrap();
    assert_eq!(calls.get(), 6);
    assert_eq!(out.paired_baseline_evaluations, 1);
    assert_eq!(out.result_values, [0.375]);
    assert_eq!(out.physical_evaluations, Some(6));
}

#[test]
fn an_acceptable_paired_probe_stops_before_mutation() {
    struct BaselineTarget;
    impl GeneticHooks for BaselineTarget {
        fn initial_candidate(&mut self, _: &[gadapt::Variable], _: &mut Rng) -> Option<Vec<f64>> {
            Some(vec![0.75])
        }
        fn crossover_pair(
            &mut self,
            _: CandidateView<'_>,
            _: CandidateView<'_>,
            _: &[gadapt::Variable],
            _: f64,
            _: &mut Rng,
        ) -> Option<[Vec<f64>; 2]> {
            Some([vec![0.25], vec![0.25]])
        }
        fn select_mutations(
            &mut self,
            _: &[gadapt::OffspringView<'_>],
            selected: &mut [bool],
            _: &mut Rng,
        ) {
            selected.fill(true);
        }
        fn mutate(
            &mut self,
            _: &mut [f64],
            _: &[gadapt::Variable],
            _: &[f64],
            _: &mut Rng,
        ) -> bool {
            panic!("target reached during the paired baseline");
        }
    }
    let calls = Cell::new(0);
    let mut ga = GA::new(|x| {
        calls.set(calls.get() + 1);
        x[0]
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.set_evaluation_counter(|| calls.get()).unwrap();
    ga.options.population_size = 4;
    ga.options.probe_cost_function = false;
    ga.options.reliability_mode = true;
    ga.options.max_evaluations = Some(6);
    ga.options.acceptable_cost = Some(0.25);
    ga.options.mutation_operator_policy = MutationOperatorPolicy::Uniform;
    ga.options.mutation_credit_assignment = MutationCreditAssignment::Paired;
    ga.set_hooks(BaselineTarget);
    let out = ga.execute().unwrap();
    assert_eq!(out.objective_evaluations, 5);
    assert_eq!(out.paired_baseline_evaluations, 1);
    assert_eq!(out.paired_incomplete_trials, 1);
    assert_eq!(out.termination_reason, Termination::AcceptableTarget);
    assert_eq!(out.result_values, [0.25]);
}

#[test]
fn discrete_scenario_coverage_requires_full_paid_classification_at_every_point() {
    for unknown in [false, true] {
        let calls = Cell::new(0);
        let source = ScenarioObjective::new(
            ids(),
            9,
            ScenarioMode::Full,
            |values, scenario| {
                calls.set(calls.get() + 1);
                if unknown && values[0] == 0.5 && scenario == "b" {
                    ScenarioOutcome::Unknown
                } else {
                    ScenarioOutcome::Measured {
                        objective: 1.0,
                        violation: 0.0,
                    }
                }
            },
            || calls.get(),
        )
        .unwrap();
        let mut ga = GA::with_scenarios(source);
        ga.add(0.0, 1.0, Some(0.5)).unwrap();
        ga.options.reliability_mode = true;
        ga.options.discrete_certification = true;
        ga.options.max_evaluations = Some(3);
        ga.options.acceptable_cost = Some(0.0);
        let result = ga.execute().unwrap();
        assert!(result.discrete_search_applied);
        assert_eq!(result.discrete_points_checked, Some(3));
        assert_eq!(result.discrete_space_exhausted, Some(true));
        assert_eq!(result.discrete_absence_certified, Some(!unknown));
        assert_eq!(result.objective_evaluations, 3);
        assert_eq!(result.physical_evaluations, Some(9));
        assert_eq!(calls.get(), 9);
        let repeat = ga.execute().unwrap();
        assert!(!repeat.discrete_search_applied);
        assert_eq!(repeat.discrete_absence_certified, None);
        assert_eq!(repeat.physical_evaluations, Some(0));
        assert_eq!(repeat.termination_reason, Termination::PhysicalBudget);
        assert_eq!(calls.get(), 9);
    }
}

#[test]
fn screened_scenario_failures_do_not_claim_full_objective_coverage() {
    let calls = Cell::new(0);
    let source = ScenarioObjective::new(
        ids(),
        6,
        ScenarioMode::StopFixed,
        |_, _| {
            calls.set(calls.get() + 1);
            ScenarioOutcome::Measured {
                objective: 1.0,
                violation: 1.0,
            }
        },
        || calls.get(),
    )
    .unwrap();
    let mut ga = GA::with_scenarios(source);
    ga.add(0.0, 1.0, Some(1.0)).unwrap();
    ga.options.reliability_mode = true;
    ga.options.discrete_certification = true;
    ga.options.max_evaluations = Some(2);
    ga.options.acceptable_cost = Some(0.0);
    let result = ga.execute().unwrap();
    assert_eq!(result.discrete_space_exhausted, Some(true));
    assert_eq!(result.discrete_absence_certified, Some(false));
    assert_eq!(result.invalid_objective_evaluations, 2);
    assert_eq!(result.physical_evaluations, Some(2));
    assert_eq!(result.scenario_summary.unwrap().unobserved_scenarios, 4);
}

#[test]
fn discrete_scenario_coverage_stops_at_the_first_fully_verified_target() {
    let calls = Cell::new(0);
    let source = ScenarioObjective::new(
        ids(),
        9,
        ScenarioMode::Full,
        |values, _| {
            calls.set(calls.get() + 1);
            ScenarioOutcome::Measured {
                objective: 1.0 - values[0],
                violation: 0.0,
            }
        },
        || calls.get(),
    )
    .unwrap();
    let mut ga = GA::with_scenarios(source);
    ga.add(0.0, 1.0, Some(0.5)).unwrap();
    ga.options.reliability_mode = true;
    ga.options.discrete_certification = true;
    ga.options.max_evaluations = Some(3);
    ga.options.acceptable_cost = Some(0.5);
    let result = ga.execute().unwrap();
    assert_eq!(result.discrete_points_checked, Some(2));
    assert_eq!(result.physical_evaluations, Some(6));
    assert_eq!(result.result_values, [0.5]);
    assert_eq!(result.termination_reason, Termination::AcceptableTarget);
    assert_eq!(result.discrete_absence_certified, Some(false));
    assert_eq!(calls.get(), 6);
}

#[test]
fn standalone_scenario_evaluation_rejects_nonfinite_designs_before_calling_the_source() {
    let calls = Cell::new(0);
    let mut source = ScenarioObjective::new(
        ids(),
        6,
        ScenarioMode::Full,
        |_, _| {
            calls.set(calls.get() + 1);
            ScenarioOutcome::Measured {
                objective: 0.0,
                violation: 0.0,
            }
        },
        || calls.get(),
    )
    .unwrap();
    for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            source.evaluate_candidate(&[invalid]),
            Err(gadapt::GAError::Configuration(_))
        ));
    }
    assert_eq!(calls.get(), 0);
    assert_eq!(source.summary().verified_feasible_candidates, 0);
    let valid = source.evaluate_candidate(&[0.0]).unwrap().unwrap();
    assert_eq!(valid.status, gadapt::PhysicalStatus::VerifiedFeasible);
    assert_eq!(valid.actual_calls, 3);
}

#[test]
fn discrete_scenario_deadline_distinguishes_partial_and_fully_paid_final_points() {
    use std::time::Duration;
    for delayed_scenario in ["a", "b"] {
        let calls = Cell::new(0);
        let source = ScenarioObjective::new(
            vec!["a".into(), "b".into()],
            4,
            ScenarioMode::Full,
            |values, scenario| {
                calls.set(calls.get() + 1);
                if values[0] == 1.0 && scenario == delayed_scenario {
                    std::thread::sleep(Duration::from_millis(500));
                }
                ScenarioOutcome::Measured {
                    objective: 1.0,
                    violation: 0.0,
                }
            },
            || calls.get(),
        )
        .unwrap();
        let mut ga = GA::with_scenarios(source);
        ga.add(0.0, 1.0, Some(1.0)).unwrap();
        ga.options.reliability_mode = true;
        ga.options.discrete_certification = true;
        ga.options.max_evaluations = Some(2);
        ga.options.acceptable_cost = Some(0.0);
        ga.options.timeout = Some(Duration::from_millis(500));
        let result = ga.execute().unwrap();
        let complete = delayed_scenario == "b";
        assert_eq!(calls.get(), if complete { 4 } else { 3 });
        assert_eq!(result.physical_evaluations, Some(calls.get()));
        assert_eq!(result.objective_evaluations, 2);
        assert_eq!(result.discrete_points_checked, Some(2));
        // Both points have paid attempts. This field alone is not a
        // complete-scenario coverage or absence certificate.
        assert_eq!(result.discrete_space_exhausted, Some(true));
        assert_eq!(result.discrete_absence_certified, Some(complete));
        assert_eq!(result.best_objective, Some(1.0));
        assert!(result.feasible && !result.acceptable);
        assert_eq!(
            result.termination_reason,
            if complete {
                Termination::DiscreteSpaceExhausted
            } else {
                Termination::Timeout
            }
        );
        let summary = result.scenario_summary.unwrap();
        assert_eq!(summary.actual_calls, calls.get());
        assert_eq!(summary.complete_candidates, if complete { 2 } else { 1 });
        assert_eq!(summary.unknown_candidates, usize::from(!complete));
        assert_eq!(summary.unobserved_scenarios, usize::from(!complete));
    }
}
