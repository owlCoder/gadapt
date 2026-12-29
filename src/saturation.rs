//! Narrowing of the bounds around the survivors when the best score stops
//! improving, set with
//! [`Options::saturation_reset`](crate::Options::saturation_reset).

use crate::Variable;

/// The narrowed range is never thinner than this fraction of the range.
const MIN_RELATIVE_WIDTH: f64 = 1e-6;
/// The narrowed range is widened by this multiple of the span on each side.
const NARROWING_MARGIN: f64 = 2.0;

/// The diversity baselines set aside while the bounds are narrowed.
struct Saved {
    cost: Option<f64>,
    columns: Vec<(usize, Option<f64>)>,
}

/// The state of one run.
pub(crate) struct SaturationReset {
    generations: usize,
    /// Generations without improvement, or spent narrowed.
    count: usize,
    saved: Option<Saved>,
}

impl SaturationReset {
    pub fn new(generations: usize) -> Self {
        Self {
            generations,
            count: 0,
            saved: None,
        }
    }

    /// Called once per generation. `spans` holds the smallest and the largest
    /// value of every variable among the survivors; `active` are the bounds that
    /// breeding uses and equal `original` while not narrowed.
    pub fn update(
        &mut self,
        improved: bool,
        spans: &[(f64, f64)],
        original: &[Variable],
        active: &mut [Variable],
        cost: &mut Option<f64>,
        columns: &mut [Option<f64>],
    ) {
        if self.saved.is_none() && improved {
            self.count = 0;
            return;
        }
        self.count += 1;
        if self.count < self.generations {
            return;
        }
        self.count = 0;
        if self.saved.is_some() {
            self.restore(original, active, cost, columns);
        } else {
            self.narrow(spans, original, active, cost, columns);
        }
    }

    /// Puts the original bounds and baselines back, if narrowed.
    pub fn restore(
        &mut self,
        original: &[Variable],
        active: &mut [Variable],
        cost: &mut Option<f64>,
        columns: &mut [Option<f64>],
    ) {
        if let Some(saved) = self.saved.take() {
            for (i, baseline) in saved.columns {
                active[i] = original[i];
                columns[i] = baseline;
            }
            *cost = saved.cost;
            self.count = 0;
        }
    }

    fn narrow(
        &mut self,
        spans: &[(f64, f64)],
        original: &[Variable],
        active: &mut [Variable],
        cost: &mut Option<f64>,
        columns: &mut [Option<f64>],
    ) {
        let mut narrowed = Vec::new();
        for (i, (variable, &(low, high))) in original.iter().zip(spans).enumerate() {
            // discrete variables keep their grid
            let continuous = variable.grid_len().is_none() && variable.min < variable.max;
            if !continuous || low > high {
                continue;
            }
            let span = (high - low).max((variable.max - variable.min) * MIN_RELATIVE_WIDTH);
            let margin = NARROWING_MARGIN * span;
            active[i].min = (low - margin).max(variable.min);
            active[i].max = (high + margin).min(variable.max);
            // a step too fine to count as a grid on the full range would turn
            // into one on the narrowed range
            if active[i].grid_len().is_some() {
                active[i] = *variable;
                continue;
            }
            narrowed.push((i, columns[i].take()));
        }
        if !narrowed.is_empty() {
            self.saved = Some(Saved {
                cost: cost.take(),
                columns: narrowed,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Run {
        state: SaturationReset,
        original: Vec<Variable>,
        active: Vec<Variable>,
        cost: Option<f64>,
        columns: Vec<Option<f64>>,
    }

    impl Run {
        fn new(generations: usize, original: Vec<Variable>) -> Self {
            Self {
                state: SaturationReset::new(generations),
                active: original.clone(),
                cost: Some(0.5),
                columns: vec![Some(0.25); original.len()],
                original,
            }
        }

        fn step(&mut self, improved: bool, spans: &[(f64, f64)]) {
            self.state.update(
                improved,
                spans,
                &self.original,
                &mut self.active,
                &mut self.cost,
                &mut self.columns,
            );
        }

        fn bounds(&self, i: usize) -> (f64, f64) {
            (self.active[i].min, self.active[i].max)
        }
    }

    fn variable(min: f64, max: f64) -> Variable {
        Variable::new(min, max, None).unwrap()
    }

    #[test]
    fn narrows_after_stagnation_and_restores_after_as_many_generations() {
        let mut run = Run::new(2, vec![variable(-10.0, 10.0), variable(0.0, 100.0)]);
        let spans = [(1.0, 2.0), (99.0, 100.0)];
        run.step(false, &spans);
        assert_eq!(run.bounds(0), (-10.0, 10.0));
        run.step(false, &spans);
        // twice the span on each side, within the original bounds
        assert_eq!(run.bounds(0), (-1.0, 4.0));
        assert_eq!(run.bounds(1), (97.0, 100.0));
        assert_eq!(run.cost, None);
        assert_eq!(run.columns, [None, None]);
        // an improvement does not end the narrowed phase earlier or later
        run.step(true, &spans);
        assert_eq!(run.bounds(0), (-1.0, 4.0));
        run.step(true, &spans);
        assert_eq!(run.bounds(0), (-10.0, 10.0));
        assert_eq!(run.bounds(1), (0.0, 100.0));
        assert_eq!(run.cost, Some(0.5));
        assert_eq!(run.columns, [Some(0.25), Some(0.25)]);
    }

    #[test]
    fn an_improvement_restarts_the_count() {
        let mut run = Run::new(2, vec![variable(-10.0, 10.0)]);
        let spans = [(1.0, 2.0)];
        for improved in [false, true, false, true, false] {
            run.step(improved, &spans);
        }
        assert_eq!(run.bounds(0), (-10.0, 10.0));
        run.step(false, &spans);
        assert_eq!(run.bounds(0), (-1.0, 4.0));
    }

    #[test]
    fn identical_values_keep_a_minimal_width() {
        let mut run = Run::new(1, vec![variable(0.0, 100.0)]);
        run.step(false, &[(50.0, 50.0)]);
        let (low, high) = run.bounds(0);
        assert!(low < 50.0 && high > 50.0);
        assert!((high - low - 4.0e-4).abs() < 1e-9);
    }

    #[test]
    fn discrete_variables_are_left_alone() {
        let discrete = Variable::new(0.0, 10.0, Some(1.0)).unwrap();
        let mut run = Run::new(1, vec![discrete]);
        run.step(false, &[(3.0, 4.0)]);
        assert_eq!(run.bounds(0), (0.0, 10.0));
        // nothing was narrowed, so nothing was set aside
        assert_eq!(run.cost, Some(0.5));
        assert_eq!(run.columns, [Some(0.25)]);
    }
}
