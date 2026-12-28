use gadapt::{Crossover, GAError, GA};

fn ga<'a>(alpha: f64) -> GA<'a> {
    let mut ga = GA::new(|x: &[f64]| x.iter().map(|v| (v - 1.0) * (v - 1.0)).sum());
    for _ in 0..4 {
        ga.add(-5.0, 5.0, None).unwrap();
    }
    ga.options.max_evaluations = Some(2_000);
    ga.options.crossover = Crossover::Blx;
    ga.options.crossover_blx_alpha = alpha;
    ga
}

#[test]
fn a_run_stays_within_budget_and_repeats() {
    let first = ga(0.3).execute().unwrap();
    let again = ga(0.3).execute().unwrap();
    assert!(first.objective_evaluations <= 2_000);
    assert_eq!(first.result_values, again.result_values);
    assert!(first.best_objective.unwrap() < 1e-2);
}

#[test]
fn an_unusable_alpha_is_rejected_before_any_call() {
    for alpha in [-0.1, f64::NAN, f64::INFINITY] {
        assert!(matches!(
            ga(alpha).execute(),
            Err(GAError::Configuration(_))
        ));
    }
}
