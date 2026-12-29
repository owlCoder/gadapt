//! `saturation_reset`, `GeneMutationSelection::StepWidth` and
//! `OffspringMutationSelection::SameParents`.

use gadapt::{GAError, GeneMutationSelection, Mutation, OffspringMutationSelection, Options, GA};

/// Every point the objective was called with, and the best score.
fn run(change: impl Fn(&mut Options), flat: bool) -> (Vec<Vec<f64>>, f64) {
    let mut points = Vec::new();
    let mut ga = GA::new(|x: &[f64]| {
        points.push(x.to_vec());
        if flat {
            // nothing ever improves, so every generation counts as saturated
            1.0
        } else {
            x.iter().map(|v| (v - 1.0) * (v - 1.0)).sum()
        }
    });
    ga.options.population_size = 20;
    ga.options.max_evaluations = Some(600);
    ga.options.number_of_generations = Some(100_000);
    ga.options.max_attempt_no = 65_536;
    ga.options.seed = 7;
    change(&mut ga.options);
    for _ in 0..4 {
        ga.add(-10.0, 10.0, None).unwrap();
    }
    let best = ga.execute().unwrap().min_cost.expect("a score");
    drop(ga);
    (points, best)
}

#[test]
fn a_reset_that_never_triggers_changes_nothing() {
    let plain = run(|_| {}, false);
    let never = run(|o| o.saturation_reset = Some(usize::MAX), false);
    assert_eq!(plain, never);
}

#[test]
fn saturation_reset_changes_the_search_within_the_original_bounds() {
    let plain = run(|_| {}, true);
    let reset = run(|o| o.saturation_reset = Some(2), true);
    assert_ne!(plain.0, reset.0);
    assert_eq!(plain.0.len(), reset.0.len());
    assert!(reset.0.iter().flatten().all(|v| (-10.0..=10.0).contains(v)));
    assert_eq!(reset, run(|o| o.saturation_reset = Some(2), true));
}

#[test]
fn step_width_selection_runs_and_needs_adaptive_step() {
    let adaptive = |o: &mut Options| o.mutation_operators = Some(vec![Mutation::AdaptiveStep]);
    let plain = run(adaptive, false);
    let by_width = run(
        |o| {
            adaptive(o);
            o.gene_mutation_selection = GeneMutationSelection::StepWidth;
        },
        false,
    );
    assert_ne!(plain.0, by_width.0);
    assert!(by_width.1.is_finite());

    let mut ga = GA::new(|x: &[f64]| x[0]);
    ga.options.gene_mutation_selection = GeneMutationSelection::StepWidth;
    ga.add(0.0, 1.0, None).unwrap();
    assert!(matches!(ga.execute(), Err(GAError::Configuration(_))));
}

#[test]
fn same_parents_selection_runs_and_validates_its_tolerance() {
    let same = |tolerance: f64| {
        run(
            move |o| {
                o.offspring_mutation_selection = OffspringMutationSelection::SameParents;
                o.same_parents_tolerance = tolerance;
            },
            false,
        )
    };
    // at 1 every pair counts as the same, so all of them are mutated
    assert_ne!(same(5e-9).0, same(1.0).0);
    for bad in [-0.1, 1.5, f64::NAN] {
        let mut ga = GA::new(|x: &[f64]| x[0]);
        ga.options.same_parents_tolerance = bad;
        ga.add(0.0, 1.0, None).unwrap();
        assert!(matches!(ga.execute(), Err(GAError::Configuration(_))));
    }
    let mut ga = GA::new(|x: &[f64]| x[0]);
    ga.options.saturation_reset = Some(0);
    ga.add(0.0, 1.0, None).unwrap();
    assert!(matches!(ga.execute(), Err(GAError::Configuration(_))));
}
