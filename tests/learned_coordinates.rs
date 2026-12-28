use gadapt::{GAError, GeneticHooks, Rng, Variable, GA};

/// Ill-conditioned ellipsoid, rotated by a chain of plane rotations.
fn rotated_ellipsoid(x: &[f64]) -> f64 {
    let mut y: Vec<f64> = x.iter().map(|v| v - 0.7).collect();
    for i in 0..y.len() - 1 {
        let (sin, cos) = (0.9 + i as f64).sin_cos();
        let (a, b) = (y[i], y[i + 1]);
        y[i] = cos * a - sin * b;
        y[i + 1] = sin * a + cos * b;
    }
    let last = (y.len() - 1) as f64;
    y.iter()
        .enumerate()
        .map(|(i, v)| 1e4_f64.powf(i as f64 / last) * v * v)
        .sum()
}

fn ga<'a>(probability: f64, seed: u64) -> GA<'a> {
    let mut ga = GA::new(rotated_ellipsoid);
    for _ in 0..6 {
        ga.add(-5.0, 5.0, None).unwrap();
    }
    ga.options.seed = seed;
    ga.options.max_evaluations = Some(20_000);
    ga.options.number_of_generations = Some(100_000);
    ga.options.learned_coordinates_probability = probability;
    ga
}

#[test]
fn it_reaches_far_lower_values_on_a_rotated_function_within_the_same_budget() {
    let mut better = 0;
    for seed in 1..=6 {
        let off = ga(0.0, seed).execute().unwrap();
        let on = ga(0.8, seed).execute().unwrap();
        assert_eq!(off.objective_evaluations, 20_000);
        assert!(on.objective_evaluations <= 20_000);
        better += u32::from(on.best_objective.unwrap() < 1e-6 * off.best_objective.unwrap());
    }
    assert!(better >= 5, "{better} of 6");
}

#[test]
fn a_run_with_it_repeats_and_is_the_same_with_evaluation_threads() {
    let first = ga(0.7, 11).execute().unwrap();
    let again = ga(0.7, 11).execute().unwrap();
    assert_eq!(first.result_values, again.result_values);
    let mut shared = GA::new_shared(rotated_ellipsoid);
    for _ in 0..6 {
        shared.add(-5.0, 5.0, None).unwrap();
    }
    shared.options = ga(0.7, 11).options.clone();
    shared.options.evaluation_threads = Some(4);
    let parallel = shared.execute().unwrap();
    assert!(parallel.evaluation_threads_used > 1);
    assert_eq!(parallel.result_values, first.result_values);
    assert_eq!(parallel.objective_evaluations, first.objective_evaluations);
}

#[test]
fn unsupported_settings_are_rejected_before_any_call() {
    let calls = std::cell::Cell::new(0);
    let run = |probability: f64, variables: &[Variable]| {
        let mut ga = GA::new(|x: &[f64]| {
            calls.set(calls.get() + 1);
            x.iter().sum()
        });
        for v in variables {
            ga.add(v.min, v.max, v.step).unwrap();
        }
        ga.options.learned_coordinates_probability = probability;
        ga.options.max_evaluations = Some(100);
        ga.execute().map(|_| ())
    };
    let continuous = Variable::new(0.0, 1.0, None).unwrap();
    let stepped = Variable::new(0.0, 1.0, Some(0.25)).unwrap();
    for (probability, variables) in [
        (-0.1, vec![continuous, continuous]),
        (1.5, vec![continuous, continuous]),
        (f64::NAN, vec![continuous, continuous]),
        (0.5, vec![continuous]),
        (0.5, vec![continuous, stepped]),
    ] {
        assert!(matches!(
            run(probability, &variables),
            Err(GAError::Configuration(_))
        ));
    }
    assert_eq!(calls.get(), 0);
    assert!(run(1.0, &[continuous, continuous]).is_ok());
}

/// Mutates every child to the same point, so the operator must stay out.
struct Fixed;
impl GeneticHooks for Fixed {
    fn mutate(&mut self, genes: &mut [f64], _: &[Variable], _: &[f64], _: &mut Rng) -> bool {
        genes.fill(1.25);
        true
    }
    fn select_mutations(
        &mut self,
        children: &[gadapt::OffspringView],
        chosen: &mut [bool],
        _: &mut Rng,
    ) {
        assert_eq!(children.len(), chosen.len());
        chosen.fill(true);
    }
}

#[test]
fn a_custom_mutation_takes_precedence() {
    let points = |probability: f64| {
        let seen = std::cell::RefCell::new(Vec::new());
        let mut ga = GA::new(|x: &[f64]| {
            seen.borrow_mut().push(x.to_vec());
            x.iter().sum()
        });
        ga.add(-5.0, 5.0, None)
            .unwrap()
            .add(-5.0, 5.0, None)
            .unwrap();
        ga.options.learned_coordinates_probability = probability;
        ga.options.ensure_unique_individuals = false;
        ga.options.population_size = 16;
        ga.options.number_of_generations = Some(20);
        ga.set_hooks(Fixed);
        ga.execute().unwrap();
        drop(ga);
        seen.into_inner()
    };
    let with = points(1.0);
    assert!(with.len() > 20, "{}", with.len());
    assert_eq!(with, points(0.0));
}
