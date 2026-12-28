//! Crossover and mutation along directions learned from successful steps.
//!
//! The other operators change one gene at a time, so they struggle when a good
//! move needs several genes together. This one keeps the covariance of the
//! steps that led from the better parent to a better child, takes its principal
//! axes as coordinates, crosses the parents in them and mutates a few of them.
//! The idea is not new: it follows covariance matrix adaptation with an
//! evolution path (Hansen and Ostermeier 2001), adaptive encoding (Hansen
//! 2008) and eigenvector-based crossover (Guo and Yang 2015).
use crate::cma::{jacobi, MAX_CMA_DIMENSION};
use crate::model::{GAError, Variable};
use crate::Rng;

const INITIAL_STEP_SIZE: f64 = 0.3;
const MAX_STEP_SIZE: f64 = 1.0;
// Keeps the recorded steps, which are divided by the step size, finite.
const MIN_STEP_SIZE: f64 = 1e-100;
const TARGET_SUCCESS_RATE: f64 = 0.2;
const BETTER_PARENT_PROBABILITY: f64 = 0.9;
const MUTATED_AXES: f64 = 3.0;
const MIN_RELATIVE_EIGENVALUE: f64 = 1e-20;

/// The two parents of a child, kept for the operator.
#[derive(Debug)]
pub(crate) struct Parents {
    pub better: Vec<f64>,
    pub other: Vec<f64>,
    /// `(violation, objective)` of the better parent.
    pub rank: (f64, f64),
}

/// One set of random draws of the operator.
struct Draw {
    from_better: Vec<bool>,
    mutated: Vec<usize>,
    normals: Vec<f64>,
}

/// State of the operator during one run. Positions are relative to the bounds.
pub(crate) struct LearnedCoordinates {
    n: usize,
    low: Vec<f64>,
    range: Vec<f64>,
    step_size: f64,
    /// Row-major `n x n`.
    covariance: Vec<f64>,
    path: Vec<f64>,
    /// The axes are the columns of the row-major matrix.
    axes: Vec<f64>,
    /// Geometric mean 1.
    lengths: Vec<f64>,
    updates: usize,
}

impl LearnedCoordinates {
    pub fn check(vars: &[Variable]) -> Result<(), GAError> {
        if vars.len() < 2 || vars.len() > MAX_CMA_DIMENSION {
            return Err(GAError::Configuration(format!(
                "learned_coordinates_probability needs 2 to {MAX_CMA_DIMENSION} variables"
            )));
        }
        if vars
            .iter()
            .any(|v| v.step.is_some() || !(v.max - v.min).is_finite())
        {
            return Err(GAError::Configuration(
                "learned_coordinates_probability needs continuous variables with a finite range"
                    .into(),
            ));
        }
        Ok(())
    }

    pub fn new(vars: &[Variable]) -> Self {
        let n = vars.len();
        let mut identity = vec![0.0; n * n];
        for i in 0..n {
            identity[i * n + i] = 1.0;
        }
        Self {
            n,
            low: vars.iter().map(|v| v.min).collect(),
            range: vars
                .iter()
                .map(|v| {
                    let range = v.max - v.min;
                    if range > 0.0 {
                        range
                    } else {
                        1.0
                    }
                })
                .collect(),
            step_size: INITIAL_STEP_SIZE,
            covariance: identity.clone(),
            path: vec![0.0; n],
            axes: identity,
            lengths: vec![1.0; n],
            updates: 0,
        }
    }

    /// The values of a child of `parents`, and the step from the better parent
    /// that [`Self::learn`] takes once the child has been measured.
    pub fn propose(
        &mut self,
        parents: &Parents,
        vars: &[Variable],
        rng: &mut Rng,
    ) -> (Vec<f64>, Vec<f64>) {
        self.decompose_if_due();
        let draw = self.draw(rng);
        self.apply(&parents.better, &parents.other, &draw, vars)
    }

    fn draw(&self, rng: &mut Rng) -> Draw {
        let n = self.n;
        let from_better = (0..n)
            .map(|_| rng.bool(BETTER_PARENT_PROBABILITY))
            .collect();
        let probability = (MUTATED_AXES / n as f64).min(1.0);
        let count = (0..n).filter(|_| rng.bool(probability)).count().max(1);
        let mut order: Vec<usize> = (0..n).collect();
        for i in 0..count {
            order.swap(i, i + rng.usize(n - i));
        }
        order.truncate(count);
        let normals = (0..count).map(|_| rng.normal()).collect();
        Draw {
            from_better,
            mutated: order,
            normals,
        }
    }

    fn apply(
        &self,
        better: &[f64],
        other: &[f64],
        draw: &Draw,
        vars: &[Variable],
    ) -> (Vec<f64>, Vec<f64>) {
        let n = self.n;
        let relative = |values: &[f64]| -> Vec<f64> {
            (0..n)
                .map(|i| (values[i] - self.low[i]) / self.range[i])
                .collect()
        };
        let (better, other) = (relative(better), relative(other));
        // coordinate of a position along axis j
        let along = |position: &[f64], j: usize| -> f64 {
            (0..n).map(|i| position[i] * self.axes[i * n + j]).sum()
        };
        let mut coordinates: Vec<f64> = (0..n)
            .map(|j| along(if draw.from_better[j] { &better } else { &other }, j))
            .collect();
        let scale = (n as f64 / draw.mutated.len() as f64).sqrt();
        for (&axis, &normal) in draw.mutated.iter().zip(&draw.normals) {
            coordinates[axis] += self.step_size * self.lengths[axis] * normal * scale;
        }
        let mut values = Vec::with_capacity(n);
        let mut step = Vec::with_capacity(n);
        for i in 0..n {
            let mut position: f64 = (0..n).map(|j| coordinates[j] * self.axes[i * n + j]).sum();
            if position < 0.0 {
                position = -position;
            }
            if position > 1.0 {
                position = 2.0 - position;
            }
            position = position.clamp(0.0, 1.0);
            let value = self.low[i] + position * self.range[i];
            let clipped = value.clamp(vars[i].min, vars[i].max);
            if clipped != value {
                position = (clipped - self.low[i]) / self.range[i];
            }
            values.push(clipped);
            step.push((position - better[i]) / self.step_size);
        }
        (values, step)
    }

    /// Updates the step size from the outcome of a proposed child and, after a
    /// success, the covariance from its step.
    pub fn learn(&mut self, step: &[f64], success: bool) {
        let n = self.n;
        let path_rate = 2.0 / (n as f64 + 2.0);
        let covariance_rate = 2.0 / ((n * n) as f64 + 6.0);
        let damping = 1.0 + n as f64 / 2.0;
        let change =
            (f64::from(u8::from(success)) - TARGET_SUCCESS_RATE) / (1.0 - TARGET_SUCCESS_RATE);
        self.step_size =
            (self.step_size * (change / damping).exp()).clamp(MIN_STEP_SIZE, MAX_STEP_SIZE);
        if !success {
            return;
        }
        let weight = (path_rate * (2.0 - path_rate)).sqrt();
        for (path, &s) in self.path.iter_mut().zip(step) {
            *path = (1.0 - path_rate) * *path + weight * s;
        }
        for i in 0..n {
            for j in 0..n {
                self.covariance[i * n + j] = (1.0 - covariance_rate) * self.covariance[i * n + j]
                    + covariance_rate * (self.path[i] * self.path[j]);
            }
        }
        self.updates += 1;
    }

    fn decompose_if_due(&mut self) {
        let n = self.n;
        if self.updates < (n / 4).max(1) {
            return;
        }
        self.updates = 0;
        for i in 0..n {
            for j in i + 1..n {
                let mean = 0.5 * (self.covariance[i * n + j] + self.covariance[j * n + i]);
                self.covariance[i * n + j] = mean;
                self.covariance[j * n + i] = mean;
            }
        }
        if self.covariance.iter().any(|v| !v.is_finite()) {
            // Not reachable from finite parents; start over rather than fail.
            *self = Self {
                step_size: self.step_size,
                low: std::mem::take(&mut self.low),
                range: std::mem::take(&mut self.range),
                ..Self::identity(n)
            };
            return;
        }
        let mut matrix = self.covariance.clone();
        let (values, vectors) = jacobi(&mut matrix, n);
        let largest = values.iter().copied().fold(f64::MIN_POSITIVE, f64::max);
        let floor = (MIN_RELATIVE_EIGENVALUE * largest).max(f64::MIN_POSITIVE);
        let logs: Vec<f64> = values.iter().map(|v| v.max(floor).ln()).collect();
        let mean = logs.iter().sum::<f64>() / n as f64;
        self.lengths = logs.iter().map(|l| (0.5 * (l - mean)).exp()).collect();
        self.axes = vectors;
    }

    fn identity(n: usize) -> Self {
        let mut identity = vec![0.0; n * n];
        for i in 0..n {
            identity[i * n + i] = 1.0;
        }
        Self {
            n,
            low: vec![0.0; n],
            range: vec![1.0; n],
            step_size: INITIAL_STEP_SIZE,
            covariance: identity.clone(),
            path: vec![0.0; n],
            axes: identity,
            lengths: vec![1.0; n],
            updates: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(n: usize, low: f64, high: f64) -> Vec<Variable> {
        (0..n)
            .map(|_| Variable::new(low, high, None).unwrap())
            .collect()
    }

    fn close(a: &[f64], b: &[f64], tolerance: f64) {
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).abs() <= tolerance, "{a:?} {b:?}");
        }
    }

    #[test]
    fn without_learning_it_crosses_and_mutates_single_genes() {
        let vars = vars(4, -2.0, 2.0);
        let state = LearnedCoordinates::new(&vars);
        let draw = Draw {
            from_better: vec![true, false, true, false],
            mutated: vec![2],
            normals: vec![0.25],
        };
        let (values, step) = state.apply(&[-1.0; 4], &[1.0; 4], &draw, &vars);
        let moved = -1.0 + 0.3 * 0.25 * 2.0 * 4.0;
        close(&values, &[-1.0, 1.0, moved, 1.0], 1e-12);
        close(
            &step,
            &[0.0, 0.5 / 0.3, 0.3 * 0.25 * 2.0 / 0.3, 0.5 / 0.3],
            1e-12,
        );
    }

    #[test]
    fn a_position_outside_the_box_is_reflected() {
        let vars = vars(2, 0.0, 10.0);
        let state = LearnedCoordinates::new(&vars);
        let draw = Draw {
            from_better: vec![true, true],
            mutated: vec![0],
            normals: vec![-1.0],
        };
        let (values, _) = state.apply(&[1.0, 5.0], &[1.0, 5.0], &draw, &vars);
        // 0.1 - 0.3 * sqrt(2) reflected at 0
        close(&values, &[10.0 * (0.3 * 2.0_f64.sqrt() - 0.1), 5.0], 1e-12);
    }

    #[test]
    fn successes_along_a_diagonal_turn_an_axis_to_it() {
        let vars = vars(3, 0.0, 1.0);
        let mut state = LearnedCoordinates::new(&vars);
        for k in 0..200 {
            let s = if k % 2 == 0 { 1.0 } else { -1.0 };
            state.learn(&[s, s, 0.0], true);
        }
        state.updates = 3;
        state.decompose_if_due();
        let longest = (0..3)
            .max_by(|&a, &b| state.lengths[a].total_cmp(&state.lengths[b]))
            .unwrap();
        let axis: Vec<f64> = (0..3).map(|i| state.axes[i * 3 + longest].abs()).collect();
        let half = 0.5_f64.sqrt();
        close(&axis, &[half, half, 0.0], 1e-6);
        let product: f64 = state.lengths.iter().product();
        assert!((product - 1.0).abs() < 1e-9, "{product}");
    }

    #[test]
    fn the_step_size_follows_the_success_rule_within_its_limits() {
        let vars = vars(2, 0.0, 1.0);
        let mut state = LearnedCoordinates::new(&vars);
        state.learn(&[0.0, 0.0], false);
        assert!((state.step_size - 0.3 * (-0.25_f64 / 2.0).exp()).abs() < 1e-15);
        assert_eq!(state.covariance, vec![1.0, 0.0, 0.0, 1.0]);
        for _ in 0..100 {
            state.learn(&[0.0, 0.0], true);
        }
        assert_eq!(state.step_size, 1.0);
        for _ in 0..10_000 {
            state.learn(&[0.0, 0.0], false);
        }
        assert_eq!(state.step_size, MIN_STEP_SIZE);
    }

    #[test]
    fn unsupported_variables_are_rejected() {
        assert!(LearnedCoordinates::check(&vars(1, 0.0, 1.0)).is_err());
        let stepped = vec![Variable::new(0.0, 1.0, Some(0.5)).unwrap(); 2];
        assert!(LearnedCoordinates::check(&stepped).is_err());
        assert!(LearnedCoordinates::check(&vars(2, -1e308, 1e308)).is_err());
        assert!(LearnedCoordinates::check(&vars(2, 0.0, 1.0)).is_ok());
    }

    /// Values computed with NumPy for the same steps and the same draws.
    #[test]
    fn learning_and_proposing_match_an_independent_numpy_implementation() {
        let vars: Vec<Variable> = [(-5.0, 5.0), (0.0, 2.0), (-1.0, 3.0)]
            .iter()
            .map(|&(low, high)| Variable::new(low, high, None).unwrap())
            .collect();
        let mut state = LearnedCoordinates::new(&vars);
        for (step, success) in [
            ([0.8, -0.6, 0.1], true),
            ([0.2, 0.3, -0.4], false),
            ([1.5, 1.4, 0.2], true),
            ([-0.7, -0.9, 0.05], true),
            ([0.1, 0.0, 0.9], false),
            ([0.6, 0.5, -0.3], true),
        ] {
            state.learn(&step, success);
        }
        assert_eq!(state.step_size, 1.0);
        close(
            &state.path,
            &[
                0.7142400000000001,
                0.26751999999999987,
                -0.14111999999999997,
            ],
            1e-12,
        );
        let covariance = [
            0.9366270460207411,
            0.12083613847703702,
            0.0314353820760494,
            0.12083613847703702,
            0.6686663336138273,
            0.004759834168888892,
            0.0314353820760494,
            0.004759834168888892,
            0.5748498909866667,
        ];
        close(&state.covariance, &covariance, 1e-12);
        // Eigenvectors are unique up to order and sign.
        let axes = [
            -0.11745851212284218,
            -0.34484498704338107,
            -0.9312816077003447,
            0.09774530823381866,
            0.9292049751511224,
            -0.35640422117685094,
            0.9882557121758334,
            -0.1328911173308897,
            -0.07543605428695088,
        ];
        let lengths = [0.9001723540392017, 0.9398935509450755, 1.1819406229255363];
        state.decompose_if_due();
        for j in 0..3 {
            let k = (0..3)
                .find(|&k| (state.lengths[k] - lengths[j]).abs() < 1e-12)
                .unwrap();
            let dot: f64 = (0..3)
                .map(|i| state.axes[i * 3 + k] * axes[i * 3 + j])
                .sum();
            assert!((dot.abs() - 1.0).abs() < 1e-12, "{dot}");
        }
        state.axes = axes.to_vec();
        state.lengths = lengths.to_vec();
        for (better, other, draw, values, step) in [
            (
                [1.0, 0.5, 2.0],
                [-3.0, 1.5, 0.0],
                Draw {
                    from_better: vec![true, false, true],
                    mutated: vec![2, 0],
                    normals: vec![0.5, -1.25],
                },
                [-3.5712298917612273, 0.9579222408430265, 2.02167608166014],
                [
                    -0.4571229891761227,
                    0.22896112042151323,
                    0.0054190204150349475,
                ],
            ),
            (
                [4.9, 1.9, 2.9],
                [-4.9, 0.1, -0.9],
                Draw {
                    from_better: vec![false, true, true],
                    mutated: vec![1],
                    normals: vec![3.0],
                },
                [0.8707690756191973, 0.0, 1.3000587575560014],
                [-0.4029230924380802, -0.95, -0.3999853106109996],
            ),
        ] {
            let (proposed, taken) = state.apply(&better, &other, &draw, &vars);
            close(&proposed, &values, 1e-12);
            close(&taken, &step, 1e-12);
        }
    }
}
