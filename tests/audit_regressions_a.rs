//! Phase A audit regressions: the confirmed regressions of an independent
//! audit of the native port.
use gadapt::*;
use std::cell::RefCell;
use std::rc::Rc;

fn recorded_run(
    vars: &[(f64, f64, Option<f64>)],
    configure: impl FnOnce(&mut Options),
    budget: usize,
) -> (RunResult, Vec<Vec<f64>>) {
    let seen = RefCell::new(Vec::new());
    let mut ga = GA::new(|xs: &[f64]| {
        seen.borrow_mut().push(xs.to_vec());
        // Scaled to stay finite even at +-1e308 bounds.
        xs.iter().map(|x| x * 1e-200 * (x * 1e-200)).sum::<f64>()
    });
    for &(min, max, step) in vars {
        ga.add(min, max, step).unwrap();
    }
    ga.options.max_evaluations = Some(budget);
    ga.options.probe_cost_function = false;
    configure(&mut ga.options);
    let result = ga.execute().unwrap();
    drop(ga);
    (result, seen.into_inner())
}

fn o_max(ga: &GA) -> usize {
    ga.options.max_evaluations.unwrap_or(usize::MAX)
}

fn assert_all_inputs_valid(vars: &[(f64, f64, Option<f64>)], seen: &[Vec<f64>]) {
    for xs in seen {
        assert_eq!(xs.len(), vars.len());
        for (x, &(min, max, step)) in xs.iter().zip(vars) {
            assert!(x.is_finite(), "non-finite input {x}");
            assert!(
                *x >= min && *x <= max,
                "out of bounds {x} not in [{min}, {max}]"
            );
            if let Some(step) = step {
                let v = Variable::new(min, max, Some(step)).unwrap();
                assert!(v.contains(*x), "off-grid input {x} for step {step}");
            }
        }
    }
}

#[test]
fn audit_extreme_continuous_bounds() {
    let vars = [(-1e308, 1e308, None), (-1e308, 1e308, None)];
    let (r, seen) = recorded_run(
        &vars,
        |o| {
            o.population_size = 8;
            o.seed = 7;
        },
        200,
    );
    assert_all_inputs_valid(&vars, &seen);
    assert!(r.min_cost.is_some());
}

#[test]
fn audit_extreme_discrete_bounds() {
    let vars = [(-1e308, 1e308, Some(1e307))];
    let (r, seen) = recorded_run(
        &vars,
        |o| {
            o.population_size = 8;
            o.seed = 11;
        },
        200,
    );
    assert_all_inputs_valid(&vars, &seen);
    assert!(r.min_cost.is_some());
}

#[test]
fn audit_rounding_excluded_endpoint_grid() {
    // 0..1 by 0.6: nominal grid {0, 0.6, 1.2}; 1.2 is out of bounds.
    let vars = [(0.0, 1.0, Some(0.6))];
    let (r, seen) = recorded_run(
        &vars,
        |o| {
            o.population_size = 8;
            o.seed = 3;
        },
        300,
    );
    assert_all_inputs_valid(&vars, &seen);
    assert!(r.min_cost.is_some());
}

#[test]
fn audit_subnormal_and_huge_costs() {
    let seen = RefCell::new(Vec::new());
    let mut ga = GA::new(|xs: &[f64]| {
        seen.borrow_mut().push(xs[0]);
        // Alternate between subnormal and huge magnitudes.
        if xs[0] > 0.5 {
            1e308
        } else {
            f64::from_bits(1)
        }
    });
    ga.add(0.0, 1.0, None).unwrap();
    ga.options.population_size = 8;
    ga.options.max_evaluations = Some(120);
    ga.options.probe_cost_function = false;
    ga.options.seed = 5;
    let r = ga.execute().unwrap();
    assert!(r.objective_evaluations <= 120);
    assert!(r.min_cost.is_some());
}

#[test]
fn audit_all_compensatory_modes_run() {
    for mode in [
        CompensatoryMode::Gated,
        CompensatoryMode::Ungated,
        CompensatoryMode::Permuted,
        CompensatoryMode::Resample,
    ] {
        let vars = [(0.0, 1.0, None), (0.0, 1.0, None), (0.0, 1.0, None)];
        let (r, seen) = recorded_run(
            &vars,
            |o| {
                o.population_size = 8;
                o.compensatory_mutation = Some(mode);
                o.seed = 13;
            },
            300,
        );
        assert_all_inputs_valid(&vars, &seen);
        assert!(r.min_cost.is_some(), "mode {mode:?}");
    }
}

#[test]
fn audit_differential_with_tiny_pool() {
    let vars = [(-2.0, 2.0, None), (-2.0, 2.0, None)];
    let (r, seen) = recorded_run(
        &vars,
        |o| {
            o.population_size = 4;
            o.keep_elitism_percentage = 50.0;
            o.crossover = Crossover::Differential;
            o.crossover_probability = 1.0;
            o.seed = 17;
        },
        300,
    );
    assert_all_inputs_valid(&vars, &seen);
    assert!(r.min_cost.is_some());
}

#[test]
fn audit_mutation_focus_and_decay() {
    let vars = [(0.0, 1.0, Some(0.05)), (0.0, 1.0, None)];
    let (r, seen) = recorded_run(
        &vars,
        |o| {
            o.population_size = 8;
            o.mutation_focus_generations = Some(2.0);
            o.min_std_dev_decay_generations = Some(2.0);
            o.seed = 19;
        },
        400,
    );
    assert_all_inputs_valid(&vars, &seen);
    assert!(r.min_cost.is_some());
}

#[test]
fn audit_zero_mutated_candidates_disables_mutation() {
    let vars = [(0.0, 1.0, None)];
    let (r, _) = recorded_run(
        &vars,
        |o| {
            o.population_size = 8;
            o.max_mutated_candidates = Some(0);
            o.mutation_operator_policy = MutationOperatorPolicy::Ucb;
            o.seed = 23;
        },
        200,
    );
    let summary = r.operator_credit_summary.unwrap();
    assert!(summary.iter().all(|s| s.selections == 0), "{summary:?}");
}

#[test]
fn audit_ucb_credit_accounting_is_consistent() {
    let vars = [(0.0, 1.0, None), (0.0, 1.0, None), (0.0, 1.0, None)];
    let (r, _) = recorded_run(
        &vars,
        |o| {
            o.population_size = 8;
            o.mutation_operator_policy = MutationOperatorPolicy::Ucb;
            o.max_mutated_variables = Some(2);
            o.seed = 29;
        },
        600,
    );
    let summary = r.operator_credit_summary.unwrap();
    let selections: usize = summary.iter().map(|s| s.selections).sum();
    assert!(selections > 0);
    for s in &summary {
        assert!(s.observations + s.withheld > 0 || s.selections == 0);
        assert!(s.recent_mean_reward >= 0.0 && s.recent_mean_reward <= 1.0);
    }
}

#[test]
fn audit_bandit_matches_python_formula() {
    // Python: rad = sqrt(log(8*k*(t+1)^2/delta)/(2n));
    // p_upper = min(1, (succ+unknown)/n + rad);
    // cost_lower = max(1, calls/n - (N-1)*rad); score = p_upper/cost_lower.
    let mut b = VerifiedCallRateBandit::new(3, 0.05).unwrap();
    let a0 = b.add_operator();
    let a1 = b.add_operator();
    let obs = |status, calls, violation| PhysicalObservation {
        status,
        actual_calls: calls,
        scenario_ids: (0..calls).map(|i| format!("s{i}")).collect(),
        measured_violations: vec![violation; calls],
    };
    b.observe(a0, &obs(PhysicalStatus::VerifiedFeasible, 3, 0.0))
        .unwrap();
    b.observe(a0, &obs(PhysicalStatus::NumericallyUnknown, 2, 0.0))
        .unwrap();
    b.observe(a1, &obs(PhysicalStatus::MeasuredInfeasible, 1, 1.0))
        .unwrap();
    let t = 3.0_f64;
    let k = 2.0_f64;
    let delta = 0.05_f64;
    let rad = |n: f64| (8.0 * k * (t + 1.0).powi(2) / delta).ln().sqrt() / (2.0 * n).sqrt();
    let score = |succ: f64, unknown: f64, calls: f64, n: f64| {
        let r = rad(n);
        let upper = (1.0_f64).min((succ + unknown) / n + r);
        let lower = (1.0_f64).max(calls / n - 2.0 * r);
        upper / lower
    };
    let s0 = b.optimistic_score(a0).unwrap();
    let s1 = b.optimistic_score(a1).unwrap();
    assert!((s0 - score(1.0, 1.0, 5.0, 2.0)).abs() < 1e-15, "{s0}");
    assert!((s1 - score(0.0, 0.0, 1.0, 1.0)).abs() < 1e-15, "{s1}");
    let summary = b.summary();
    assert_eq!(summary[0].certified_success_per_true_call, Some(1.0 / 5.0));
    assert!((summary[0].optimistic_score.unwrap() - s0).abs() < 1e-15);
    assert_eq!(summary[1].certified_success_per_true_call, Some(0.0));
}

#[test]
fn audit_bandit_choose_prefers_better_paid_arm() {
    let mut b = VerifiedCallRateBandit::new(2, 0.05).unwrap();
    let good = b.add_operator();
    let bad = b.add_operator();
    let ok = PhysicalObservation {
        status: PhysicalStatus::VerifiedFeasible,
        actual_calls: 2,
        scenario_ids: vec!["a".into(), "b".into()],
        measured_violations: vec![0.0, 0.0],
    };
    let fail = PhysicalObservation {
        status: PhysicalStatus::MeasuredInfeasible,
        actual_calls: 1,
        scenario_ids: vec!["a".into()],
        measured_violations: vec![1.0],
    };
    for _ in 0..50 {
        b.observe(good, &ok).unwrap();
        b.observe(bad, &fail).unwrap();
    }
    let mut rng = Rng::new(1);
    let mut good_choices = 0;
    for _ in 0..200 {
        if b.choose(&mut rng) == Some(good) {
            good_choices += 1;
        }
    }
    assert!(good_choices > 150, "good arm chosen {good_choices}/200");
}

// ---------- randomized fuzz over public options ----------

struct FuzzHooks {
    mode: u32,
}
impl GeneticHooks for FuzzHooks {
    fn select_parent(&mut self, ranked: &[CandidateView<'_>], _: &mut Rng) -> Option<usize> {
        if self.mode % 3 == 0 && !ranked.is_empty() {
            Some(ranked.len() - 1)
        } else {
            None
        }
    }
    fn select_mutations(&mut self, _: &[OffspringView<'_>], selected: &mut [bool], _: &mut Rng) {
        if self.mode % 4 == 0 {
            selected.fill(true);
        }
    }
    fn select_genes(
        &mut self,
        _: &[f64],
        variables: &[Variable],
        indices: &mut [usize],
        rng: &mut Rng,
    ) {
        if self.mode % 5 == 0 && indices.len() > 1 {
            indices.swap(0, 1);
            // sometimes reverse to test reordering robustness
            if rng.bool(0.5) {
                indices.reverse();
            }
            let _ = variables;
        }
    }
    fn mutate_gene(&mut self, gene: GeneMutationView<'_>, rng: &mut Rng) -> Option<f64> {
        if self.mode % 7 == 0 {
            let v = &gene.variable;
            // Custom values must respect the effective grid: only continuous
            // variables get a raw continuous draw here.
            if v.min < v.max && v.step.is_none() {
                let u = rng.unit();
                return Some(v.min * (1.0 - u) + v.max * u);
            }
        }
        None
    }
    fn crossover_probability(&mut self, default: f64, _: &mut Rng) -> Option<f64> {
        if self.mode % 6 == 0 {
            Some(default.clamp(0.0, 1.0))
        } else {
            None
        }
    }
    fn update_diversity(&mut self, _: &[CandidateView<'_>], cost: &mut f64, columns: &mut [f64]) {
        if self.mode % 8 == 0 {
            *cost = cost.clamp(0.0, 1.0);
            for c in columns.iter_mut() {
                *c = c.clamp(0.0, 1.0);
            }
        }
    }
}

#[test]
fn fuzz_option_space_no_panics_bounds_or_budget_violations() {
    let mut seed = 0x5eed_u64;
    let mut rand = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for case in 0..300 {
        let n_vars = 1 + (rand() % 5) as usize;
        let mut vars: Vec<(f64, f64, Option<f64>)> = Vec::new();
        for _ in 0..n_vars {
            let kind = rand() % 6;
            let v = match kind {
                0 => (0.0, 1.0, None),
                1 => (-3.0, 7.0, Some(0.25)),
                2 => (0.0, 1.0, Some(0.6)), // rounding-excluded endpoint
                3 => (-1e6, 1e6, None),
                4 => (-1e308, 1e308, None),        // overflowing span
                _ => (-1e308, 1e308, Some(1e307)), // extreme discrete
            };
            vars.push(v);
        }
        let seen = RefCell::new(Vec::new());
        let mut ga = GA::new(|xs: &[f64]| {
            seen.borrow_mut().push(xs.to_vec());
            xs.iter().map(|x| (x * 1e-3).sin() * 100.0).sum()
        });
        for &(min, max, step) in &vars {
            ga.add(min, max, step).unwrap();
        }
        let (dbg_vars, dbg_cfg);
        {
            let o = &mut ga.options;
            o.population_size = 4 + (rand() % 5) as usize * 2;
            o.seed = rand();
            o.max_evaluations = Some(60 + (rand() % 200) as usize);
            o.probe_cost_function = false; // boundary probes intentionally evaluate raw min/max (documented)
            o.crossover = [
                Crossover::Blending,
                Crossover::Uniform,
                Crossover::Differential,
            ][(rand() % 3) as usize];
            o.crossover_probability_policy = [
                CrossoverProbabilityPolicy::Fixed,
                CrossoverProbabilityPolicy::CostDiversity,
                CrossoverProbabilityPolicy::ColumnarDiversity,
                CrossoverProbabilityPolicy::Mixed,
                CrossoverProbabilityPolicy::All,
                CrossoverProbabilityPolicy::FixedAndCostDiversity,
                CrossoverProbabilityPolicy::FixedAndColumnarDiversity,
            ][(rand() % 7) as usize];
            let parent_choices = [
                ParentSelection::Roulette,
                ParentSelection::Random,
                ParentSelection::TopToBottom,
            ];
            o.population_mutation_rates = vec![
                PopulationMutationRate::Random,
                PopulationMutationRate::Strict,
                PopulationMutationRate::CostDiversity,
                PopulationMutationRate::ColumnarDiversity,
            ][..1 + (rand() % 4) as usize]
                .to_vec();
            o.offspring_mutation_selection = [
                OffspringMutationSelection::Random,
                OffspringMutationSelection::ParentStructuralDiversity,
                OffspringMutationSelection::ParentCostDiversity,
                OffspringMutationSelection::ParentDiversity,
                OffspringMutationSelection::Mixed,
            ][(rand() % 5) as usize];
            o.offspring_mutation_sampling = [
                Sampling::Roulette,
                Sampling::Random,
                Sampling::TopToBottom,
                Sampling::Tournament(0),
            ][(rand() % 4) as usize];
            o.gene_mutation_selection = [
                GeneMutationSelection::Random,
                GeneMutationSelection::ColumnarDiversity,
                GeneMutationSelection::Mixed,
            ][(rand() % 3) as usize];
            o.gene_mutation_rate = [
                GeneMutationRate::Random,
                GeneMutationRate::Strict,
                GeneMutationRate::ColumnarDiversity,
                GeneMutationRate::Mixed,
            ][(rand() % 4) as usize];
            o.gene_mutation_sampling = [
                Sampling::Roulette,
                Sampling::Random,
                Sampling::TopToBottom,
                if n_vars >= 2 {
                    Sampling::Tournament(2)
                } else {
                    Sampling::Tournament(0)
                },
            ][(rand() % 4) as usize];
            o.mutation = [
                Mutation::Random,
                Mutation::Normal,
                Mutation::FixedNormal,
                Mutation::CostDiversityNormal,
                Mutation::ExtremePointed,
                Mutation::Mixed,
            ][(rand() % 6) as usize];
            o.max_mutated_variables = (rand() % 2 == 0).then_some((rand() % 5) as usize);
            o.max_mutated_candidates = (rand() % 3 == 0).then_some((rand() % 6) as usize);
            o.strict_mutation_decision_variable_limit = rand() % 2 == 0;
            o.must_mutate_for_same_parents = rand() % 2 == 0;
            o.compensatory_mutation = [
                None,
                Some(CompensatoryMode::Gated),
                Some(CompensatoryMode::Ungated),
                Some(CompensatoryMode::Permuted),
                Some(CompensatoryMode::Resample),
            ][(rand() % 5) as usize];
            o.mutation_focus_generations = (rand() % 3 == 0).then_some(1.0 + (rand() % 5) as f64);
            o.min_std_dev_decay_generations = (rand() % 3 == 0).then_some(2.0);
            o.keep_elitism_percentage = [25.0, 50.0, 75.0][(rand() % 3) as usize];
            let keep = o.population_size
                - (o.population_size as f64 * (1.0 - o.keep_elitism_percentage / 100.0)).round()
                    as usize;
            o.immigration_number = if keep > 1 { (rand() % 2) as usize } else { 0 };
            let pool = keep - o.immigration_number;
            let ptournament = if pool >= 2 {
                ParentSelection::Tournament(2)
            } else {
                ParentSelection::Tournament(0)
            };
            o.parent_selection = [
                parent_choices[(rand() % 3) as usize],
                ParentSelection::Tournament(0),
                ptournament,
                ptournament,
                ParentSelection::Roulette,
                ParentSelection::Random,
            ][(rand() % 6) as usize];
            o.number_of_crossover_parents = (rand() % 3 == 0).then_some(2 + (rand() % 4) as usize);
            o.ensure_unique_individuals = rand() % 2 == 0;
            o.auto_unique_for_discrete = rand() % 2 == 0;
            if rand() % 5 == 0 {
                o.exit_criterion = ExitCriterion::Generations;
                o.number_of_generations = Some(1 + (rand() % 6) as usize);
            }
            if rand() % 4 == 0 {
                o.mutation_operator_policy =
                    [MutationOperatorPolicy::Uniform, MutationOperatorPolicy::Ucb]
                        [(rand() % 2) as usize];
                o.mutation_credit_window = 1 + (rand() % 8) as usize;
            }
            if rand() % 6 == 0 {
                o.mutation_operators = Some(
                    vec![
                        Mutation::Random,
                        Mutation::Normal,
                        Mutation::ExtremePointed,
                        Mutation::CostDiversityNormal,
                        Mutation::FixedNormal,
                    ][..1 + (rand() % 5) as usize]
                        .to_vec(),
                );
            }
            if rand() % 6 == 0 {
                o.gene_mutation_rates = Some(
                    vec![
                        GeneMutationRate::Random,
                        GeneMutationRate::Strict,
                        GeneMutationRate::ColumnarDiversity,
                    ][..1 + (rand() % 3) as usize]
                        .to_vec(),
                );
            }
            dbg_vars = vars.clone();
            dbg_cfg = (
                o.parent_selection,
                o.gene_mutation_sampling,
                o.offspring_mutation_sampling,
            );
        }
        let hooks = rand() % 4 == 0;
        if hooks {
            ga.set_hooks(FuzzHooks {
                mode: rand() as u32,
            });
        }
        let result = match ga.execute() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("case {case} FAILED: {e:?} vars={dbg_vars:?} parent={:?} gsampling={:?} osampling={:?}", dbg_cfg.0, dbg_cfg.1, dbg_cfg.2);
                panic!("execute must not fail on valid options")
            }
        };
        let evaluations = result.objective_evaluations;
        let budget = o_max(&ga);
        drop(ga);
        drop(result);
        let seen = seen.into_inner();
        assert!(
            evaluations <= budget,
            "case {case}: {evaluations} > {budget}"
        );
        // Invariants: every objective input is finite, in bounds, on grid.
        for xs in &seen {
            assert_eq!(xs.len(), vars.len(), "case {case}");
            for (x, &(min, max, step)) in xs.iter().zip(&vars) {
                assert!(
                    x.is_finite() && *x >= min && *x <= max,
                    "case {case}: {x} not in [{min},{max}]"
                );
                if let Some(step) = step {
                    let v = Variable::new(min, max, Some(step)).unwrap();
                    assert!(
                        v.contains(*x),
                        "case {case}: {x} off grid step {step} in [{min},{max}]"
                    );
                }
            }
        }
    }
}

// ---------- regression: parent structural diversity rounding ----------

struct RecordParents {
    seen: Rc<RefCell<Vec<f64>>>,
}
impl GeneticHooks for RecordParents {
    fn select_mutations(&mut self, offspring: &[OffspringView<'_>], _: &mut [bool], _: &mut Rng) {
        for o in offspring {
            self.seen.borrow_mut().push(o.parent_distance);
        }
    }
}

struct FixedInitial {
    values: RefCell<std::vec::IntoIter<f64>>,
}
impl GeneticHooks for FixedInitial {
    fn initial_candidate(&mut self, variables: &[Variable], _: &mut Rng) -> Option<Vec<f64>> {
        let x = self.values.borrow_mut().next()?;
        let _ = variables;
        Some(vec![x])
    }
}

#[test]
fn parent_structural_diversity_matches_python_round_half_even() {
    // Python: round(average(|m-f|/span), 8) — the exact dyadic tie 0.001953125
    // (= 2^-9) rounds to 0.00195312 (ties to even). The old binary rescale
    // (x*1e8).round()/1e8 gave 0.00195313 (half away from zero).
    // One hook object combining a fixed initial population and a recorder.
    struct Both {
        initial: FixedInitial,
        recorder: RecordParents,
    }
    impl GeneticHooks for Both {
        fn initial_candidate(&mut self, v: &[Variable], r: &mut Rng) -> Option<Vec<f64>> {
            self.initial.initial_candidate(v, r)
        }
        fn select_mutations(&mut self, o: &[OffspringView<'_>], s: &mut [bool], r: &mut Rng) {
            self.recorder.select_mutations(o, s, r)
        }
    }
    let seen = Rc::new(RefCell::new(Vec::new()));
    let initial_values = vec![0.0f64, 0.001953125, 0.5, 1.0];
    let mut ga = GA::new(|xs: &[f64]| xs[0]);
    ga.add(0.0, 1.0, None).unwrap();
    ga.set_hooks(Both {
        initial: FixedInitial {
            values: RefCell::new(initial_values.clone().into_iter()),
        },
        recorder: RecordParents {
            seen: Rc::clone(&seen),
        },
    });
    ga.options.population_size = 4;
    ga.options.keep_elitism_percentage = 50.0;
    ga.options.probe_cost_function = false;
    ga.options.max_evaluations = Some(40);
    ga.options.seed = 5;
    let result = ga.execute().unwrap();
    drop(ga);
    assert!(result.objective_evaluations <= 40);
    let seen = seen.borrow();
    assert!(
        seen.len() >= 2,
        "first generation produces a pair: {seen:?}"
    );
    // The first mated pair uses the two initial elites 0.0 and 0.001953125
    // (the two smallest costs), so structural diversity is 0.001953125,
    // which Python rounds to 0.00195312 (ties to even) at 8 decimals.
    for d in seen[..2].iter() {
        assert_eq!(
            d.to_bits(),
            0.00195312f64.to_bits(),
            "parent_distance {d} must be Python round(0.001953125, 8)"
        );
    }
}
