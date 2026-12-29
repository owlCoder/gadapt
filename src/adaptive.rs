//! Step widths learned per variable for [`Mutation::AdaptiveStep`](crate::Mutation).
//!
//! A success rule in the style of Rechenberg's one-fifth rule, applied to each
//! variable: the width grows after a child better than its better parent and
//! shrinks otherwise.

use crate::operators::{sample, snap};
use crate::{Rng, Variable};
use std::cell::RefCell;

const SUCCESS_LOG_FACTOR: f64 = 0.2;
const TARGET_SUCCESS_RATE: f64 = 0.2;
/// Width of a continuous variable never gets below this fraction of its range.
const MIN_WIDTH: f64 = 1e-12;
const DEFAULT_MAX_WIDTH: f64 = 0.6;

#[derive(Debug)]
pub(crate) struct AdaptiveSteps {
    /// Fraction of each variable's range.
    widths: Vec<f64>,
    max_width: f64,
    /// Variables stepped by their width since the last [`Self::take`].
    marked: RefCell<Vec<usize>>,
}

impl AdaptiveSteps {
    pub fn new(variables: usize, max_width: f64) -> Self {
        let max_width = if max_width > 0.0 && max_width <= 1.0 {
            max_width
        } else {
            DEFAULT_MAX_WIDTH
        };
        Self {
            widths: vec![max_width; variables],
            max_width,
            marked: RefCell::new(Vec::new()),
        }
    }

    /// The new value of variable `index`: with `random_probability` anywhere in
    /// its range, otherwise a normal step of the learned width.
    pub fn mutate(
        &self,
        value: f64,
        index: usize,
        variable: &Variable,
        random_probability: f64,
        rng: &mut Rng,
    ) -> f64 {
        if rng.unit() < random_probability {
            return sample(variable, rng);
        }
        self.marked.borrow_mut().push(index);
        let (low, high) = (variable.min, variable.max);
        let mut next = value + rng.normal() * self.widths[index] * (high - low);
        // reflected at the bounds; the second bound catches a step longer than the range
        if next < low {
            next = (2.0 * low - next).min(high);
        }
        if next > high {
            next = (2.0 * high - next).max(low);
        }
        let next = snap(next, variable);
        match variable.grid_index(value) {
            // a step smaller than the grid moves to a neighbouring point
            Some(at) if next == value => {
                let up = variable.grid_point(at + 1).filter(|&p| p <= high);
                let down = at
                    .checked_sub(1)
                    .and_then(|i| variable.grid_point(i))
                    .filter(|&p| p >= low);
                let (first, second) = if rng.bool(0.5) {
                    (up, down)
                } else {
                    (down, up)
                };
                first.or(second).map_or(next, |p| snap(p, variable))
            }
            _ => next,
        }
    }

    /// The learned step width of variable `index`.
    pub fn width(&self, index: usize) -> f64 {
        self.widths[index]
    }

    /// The variables stepped since the previous call.
    pub fn take(&self) -> Vec<usize> {
        self.marked.take()
    }

    /// Updates the widths of the variables a child was stepped in.
    /// `target` is the success rate at which a width stays the same.
    pub fn learn(&mut self, stepped: &[usize], vars: &[Variable], success: bool, target: f64) {
        let factor = if success {
            SUCCESS_LOG_FACTOR.exp()
        } else {
            (-SUCCESS_LOG_FACTOR * target / (1.0 - target)).exp()
        };
        // a variable stepped twice in one child still learns once
        let mut stepped = stepped.to_vec();
        stepped.sort_unstable();
        stepped.dedup();
        for index in stepped {
            let floor = vars[index]
                .grid_len()
                .map_or(MIN_WIDTH, |points| 1.0 / (points.max(2) - 1) as f64);
            self.widths[index] = (self.widths[index] * factor).max(floor).min(self.max_width);
        }
    }

    /// The target success rate: one fifth, or between `minimum` and one fifth
    /// by the cost diversity of the population.
    pub fn target(minimum: Option<f64>, cost_diversity: f64) -> f64 {
        match minimum {
            Some(minimum) if !cost_diversity.is_nan() => {
                minimum + (TARGET_SUCCESS_RATE - minimum) * cost_diversity.clamp(0.0, 1.0)
            }
            _ => TARGET_SUCCESS_RATE,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn continuous() -> Variable {
        Variable::new(-10.0, 10.0, None).unwrap()
    }

    #[test]
    fn widths_follow_the_success_rule_within_their_limits() {
        let vars = [continuous(), continuous()];
        let mut steps = AdaptiveSteps::new(2, 0.6);
        steps.learn(&[0, 0], &vars, false, 0.2);
        assert!((steps.widths[0] - 0.6 * (-0.05_f64).exp()).abs() < 1e-15);
        assert_eq!(steps.widths[1], 0.6);
        steps.learn(&[0], &vars, true, 0.2);
        assert_eq!(steps.widths[0], 0.6);
        // one success in five leaves a width where it was
        steps.widths[0] = 0.1;
        steps.learn(&[0], &vars, true, 0.2);
        for _ in 0..4 {
            steps.learn(&[0], &vars, false, 0.2);
        }
        assert!((steps.widths[0] - 0.1).abs() < 1e-12);
        // and one in twenty does at a target of 0.05
        steps.learn(&[0], &vars, true, 0.05);
        for _ in 0..19 {
            steps.learn(&[0], &vars, false, 0.05);
        }
        assert!((steps.widths[0] - 0.1).abs() < 1e-12);
        for _ in 0..2000 {
            steps.learn(&[0], &vars, false, 0.2);
        }
        assert_eq!(steps.widths[0], 1e-12);
    }

    #[test]
    fn the_target_follows_the_cost_diversity() {
        assert_eq!(AdaptiveSteps::target(None, 0.0), 0.2);
        assert_eq!(AdaptiveSteps::target(Some(0.05), f64::NAN), 0.2);
        assert_eq!(AdaptiveSteps::target(Some(0.05), 0.0), 0.05);
        assert!((AdaptiveSteps::target(Some(0.05), 0.5) - 0.125).abs() < 1e-15);
        assert!((AdaptiveSteps::target(Some(0.05), 7.0) - 0.2).abs() < 1e-15);
    }

    #[test]
    fn a_step_has_the_learned_width_and_stays_in_bounds() {
        let variable = continuous();
        let mut steps = AdaptiveSteps::new(1, 0.6);
        steps.widths[0] = 0.01;
        let mut rng = Rng::new(5);
        let n = 20_000;
        let squares: f64 = (0..n)
            .map(|_| steps.mutate(0.0, 0, &variable, 0.0, &mut rng).powi(2))
            .sum();
        // standard deviation 0.01 * 20
        assert!(((squares / n as f64).sqrt() - 0.2).abs() < 0.005);
        assert_eq!(steps.take().len(), n);
        assert!(steps.take().is_empty());
        // at a bound a step is reflected back inside, not stopped on it
        for bound in [-10.0, 10.0] {
            let on_it = (0..200)
                .filter(|_| steps.mutate(bound, 0, &variable, 0.0, &mut rng) == bound)
                .count();
            assert_eq!(on_it, 0);
        }
        steps.widths[0] = 0.6;
        for _ in 0..2000 {
            let x = steps.mutate(9.9, 0, &variable, 0.0, &mut rng);
            assert!((-10.0..=10.0).contains(&x), "{x}");
        }
    }

    #[test]
    fn a_random_draw_is_not_learned_from() {
        let steps = AdaptiveSteps::new(1, 0.6);
        let mut rng = Rng::new(5);
        for _ in 0..100 {
            steps.mutate(0.0, 0, &continuous(), 1.0, &mut rng);
        }
        assert!(steps.take().is_empty());
    }

    #[test]
    fn a_step_below_the_grid_moves_to_a_neighbouring_point() {
        let variable = Variable::new(0.0, 1.0, Some(0.25)).unwrap();
        let mut steps = AdaptiveSteps::new(1, 0.6);
        steps.widths[0] = 1e-9;
        let mut rng = Rng::new(9);
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..100 {
            let x = steps.mutate(0.5, 0, &variable, 0.0, &mut rng);
            seen.insert((x * 4.0) as i64);
            assert_eq!(steps.mutate(1.0, 0, &variable, 0.0, &mut rng), 0.75);
        }
        assert_eq!(seen.into_iter().collect::<Vec<_>>(), [1, 3]);
        steps.learn(&[0], &[variable], false, 0.2);
        assert_eq!(steps.widths[0], 0.25);
    }
}
