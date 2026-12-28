use gadapt::{GAError, Mutation, GA};

fn sphere(x: &[f64]) -> f64 {
    x.iter().map(|v| (v - 0.7) * (v - 0.7)).sum()
}

fn ga<'a>(operator: Mutation, seed: u64) -> GA<'a> {
    let mut ga = GA::new(sphere);
    for _ in 0..10 {
        ga.add(-5.0, 5.0, None).unwrap();
    }
    ga.options.seed = seed;
    ga.options.max_evaluations = Some(10_000);
    ga.options.number_of_generations = Some(1_000_000);
    ga.options.exit_criterion = gadapt::ExitCriterion::Evaluations;
    ga.options.mutation = operator;
    ga
}

#[test]
fn learned_widths_keep_improving_where_fixed_ones_stall() {
    for seed in 1..=5 {
        let normal = ga(Mutation::Normal, seed).execute().unwrap();
        let adaptive = ga(Mutation::AdaptiveStep, seed).execute().unwrap();
        assert_eq!(adaptive.objective_evaluations, 10_000);
        assert!(
            adaptive.best_objective.unwrap() < 1e-6 * normal.best_objective.unwrap(),
            "{seed}: {:?} {:?}",
            adaptive.best_objective,
            normal.best_objective
        );
    }
}

#[test]
fn a_run_with_it_repeats_and_is_the_same_with_evaluation_threads() {
    let first = ga(Mutation::AdaptiveStep, 11).execute().unwrap();
    let again = ga(Mutation::AdaptiveStep, 11).execute().unwrap();
    assert_eq!(first.result_values, again.result_values);
    let mut shared = GA::new_shared(sphere);
    for _ in 0..10 {
        shared.add(-5.0, 5.0, None).unwrap();
    }
    shared.options = ga(Mutation::AdaptiveStep, 11).options.clone();
    shared.options.evaluation_threads = Some(4);
    let parallel = shared.execute().unwrap();
    assert!(parallel.evaluation_threads_used > 1);
    assert_eq!(parallel.result_values, first.result_values);
}

#[test]
fn a_lower_target_success_rate_keeps_wider_steps() {
    // wider steps converge more slowly on a single basin
    for seed in 1..=5 {
        let fixed = ga(Mutation::AdaptiveStep, seed).execute().unwrap();
        let mut lower = ga(Mutation::AdaptiveStep, seed);
        lower.options.adaptive_step_min_success_rate = Some(0.05);
        let lower = lower.execute().unwrap();
        assert!(
            lower.best_objective.unwrap() > 1e3 * fixed.best_objective.unwrap(),
            "{seed}: {:?} {:?}",
            lower.best_objective,
            fixed.best_objective
        );
    }
}

#[test]
fn unusable_settings_are_rejected_before_any_call() {
    for (random, minimum) in [
        (-0.1, None),
        (1.1, None),
        (f64::NAN, None),
        (0.25, Some(0.0)),
        (0.25, Some(0.21)),
        (0.25, Some(f64::NAN)),
    ] {
        let mut ga = ga(Mutation::AdaptiveStep, 1);
        ga.options.adaptive_step_random_probability = random;
        ga.options.adaptive_step_min_success_rate = minimum;
        assert!(matches!(ga.execute(), Err(GAError::Configuration(_))));
    }
}
