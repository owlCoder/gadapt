//! Correlation-guided compensatory mutation. Reuse normalized elite columns
//! and cache a bounded number of partner rows per generation.
use crate::model::{Candidate, CompensatoryMode, Variable};
use crate::operators::{lerp, reflect_unit, snap, unit_position};
use crate::rng::Rng;

const EPSILON: f64 = 1e-12;

struct Column {
    values: Vec<f64>,
    mean: f64,
    variance: f64,
    halves: [(f64, f64); 2],
}

impl Column {
    fn new(values: Vec<f64>, gated: bool) -> Self {
        let (mean, variance) = moments(values.iter().copied());
        let halves = if gated {
            [
                moments(values.iter().step_by(2).copied()),
                moments(values.iter().skip(1).step_by(2).copied()),
            ]
        } else {
            [(0.0, 0.0); 2]
        };
        Self {
            values,
            mean,
            variance,
            halves,
        }
    }

    fn pair(&self, other: &Self, gated: bool) -> Partner {
        let denominator = (self.variance * other.variance).sqrt();
        if denominator <= EPSILON {
            return Partner::default();
        }
        let covariance =
            covariance_values(self.values.iter().zip(&other.values), self.mean, other.mean);
        if gated {
            let correlation = |parity: usize| {
                let (left_mean, left_var) = self.halves[parity];
                let (right_mean, right_var) = other.halves[parity];
                let denominator = (left_var * right_var).sqrt();
                if denominator == 0.0 {
                    return 0.0;
                }
                let pairs = self
                    .values
                    .iter()
                    .zip(&other.values)
                    .skip(parity)
                    .step_by(2);
                covariance_values(pairs, left_mean, right_mean) / denominator
            };
            let left = correlation(0);
            let right = correlation(1);
            if left.abs() < 0.5 || right.abs() < 0.5 || left.signum() != right.signum() {
                return Partner::default();
            }
        }
        Partner {
            covariance,
            strength: (covariance / denominator).abs().min(1.0),
        }
    }
}

fn moments(values: impl Iterator<Item = f64> + Clone) -> (f64, f64) {
    let (sum, count) = values
        .clone()
        .fold((0.0, 0), |(sum, count), x| (sum + x, count + 1));
    let mean = sum / f64::from(count);
    let variance = values.map(|x| (x - mean).powi(2)).sum::<f64>() / f64::from(count - 1);
    (mean, variance)
}

fn covariance_values<'a>(
    values: impl Iterator<Item = (&'a f64, &'a f64)>,
    means_left: f64,
    means_right: f64,
) -> f64 {
    let (sum, count) = values.fold((0.0, 0), |(sum, count), (x, y)| {
        (sum + (x - means_left) * (y - means_right), count + 1)
    });
    sum / f64::from(count - 1)
}

#[derive(Clone, Copy, Default)]
struct Partner {
    covariance: f64,
    strength: f64,
}

pub(crate) struct Linkage {
    mode: CompensatoryMode,
    columns: Vec<Column>,
    partners: Vec<Option<Vec<Partner>>>,
    remaining_cache_rows: usize,
}

impl Linkage {
    pub fn build(elites: &[Candidate], vars: &[Variable], mode: CompensatoryMode) -> Option<Self> {
        let gated = mode == CompensatoryMode::Gated;
        let dims = vars.len();
        if dims < 2 || elites.len() < dims + 2 {
            return None;
        }
        let rows: Vec<_> = elites.iter().filter(|c| c.evaluation_complete).collect();
        if rows.len() < dims + 2 || (gated && rows.len() < 6) {
            return None;
        }
        let columns = vars
            .iter()
            .enumerate()
            .map(|(i, variable)| {
                Column::new(
                    rows.iter()
                        .map(|c| unit_position(c.values[i], variable))
                        .collect(),
                    gated,
                )
            })
            .collect();
        // Cache up to ~1 MiB of pair data. Larger problems keep the same
        // partner rule and compute uncached pairs when they are needed.
        let remaining_cache_rows = (65_536 / dims).min(dims);
        Some(Self {
            mode,
            columns,
            partners: vec![None; dims],
            remaining_cache_rows,
        })
    }

    fn strongest_partner(&mut self, index: usize, used: &[bool]) -> Option<(usize, f64)> {
        let gated = self.mode == CompensatoryMode::Gated;
        if self.partners[index].is_none() && self.remaining_cache_rows > 0 {
            let row = self
                .columns
                .iter()
                .enumerate()
                .map(|(j, other)| {
                    if j == index {
                        Partner::default()
                    } else {
                        self.columns[index].pair(other, gated)
                    }
                })
                .collect();
            self.partners[index] = Some(row);
            self.remaining_cache_rows -= 1;
        }
        let mut best = None;
        let mut strength = 0.0;
        for (j, _) in used.iter().enumerate().filter(|(_, &taken)| !taken) {
            let partner = self.partners[index].as_ref().map_or_else(
                || self.columns[index].pair(&self.columns[j], gated),
                |row| row[j],
            );
            if partner.strength > strength {
                best = Some((j, partner.covariance));
                strength = partner.strength;
            }
        }
        best
    }

    pub fn apply(&mut self, values: &mut [f64], before: &[f64], vars: &[Variable], rng: &mut Rng) {
        let mut changed: Vec<_> = (0..vars.len())
            .filter(|&i| values[i] != before[i])
            .collect();
        if changed.is_empty() {
            return;
        }
        let mut used: Vec<_> = vars.iter().map(|v| v.min == v.max).collect();
        for &i in &changed {
            used[i] = true;
        }
        for k in (1..changed.len()).rev() {
            let j = rng.usize(k + 1);
            changed.swap(j, k);
        }
        for i in changed {
            let Some((j, cross)) = self.strongest_partner(i, &used) else {
                continue;
            };
            let partner = if self.mode == CompensatoryMode::Permuted {
                let free_count = used.iter().filter(|&&taken| !taken).count();
                let chosen = rng.usize(free_count);
                (0..vars.len()).filter(|&x| !used[x]).nth(chosen).unwrap()
            } else {
                j
            };
            let variance = self.columns[i].variance + EPSILON;
            let slope = cross / variance;
            let x = unit_position(values[i], &vars[i]);
            let new_x = if self.mode == CompensatoryMode::Resample {
                let conditional_variance =
                    (self.columns[j].variance - cross.powi(2) / variance).max(0.0);
                self.columns[j].mean
                    + slope * (x - self.columns[i].mean)
                    + conditional_variance.sqrt() * rng.normal()
            } else {
                unit_position(values[partner], &vars[partner])
                    + slope.clamp(-2.0, 2.0) * (x - unit_position(before[i], &vars[i]))
            };
            if new_x.is_finite() {
                let variable = &vars[partner];
                values[partner] = snap(
                    lerp(variable.min, variable.max, reflect_unit(new_x)),
                    variable,
                );
                used[partner] = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn elites(dimensions: usize, count: usize) -> Vec<Candidate> {
        (0..count)
            .map(|i| {
                let x = i as f64 / count as f64;
                let mut candidate = Candidate::new(vec![x; dimensions]);
                candidate.valid = true;
                candidate.evaluation_complete = true;
                candidate
            })
            .collect()
    }

    #[test]
    fn gated_correlation_tracks_a_partner() {
        let vars = vec![Variable::new(0.0, 1.0, None).unwrap(); 2];
        let mut model = Linkage::build(&elites(2, 8), &vars, CompensatoryMode::Gated).unwrap();
        let mut values = [0.7, 0.4];
        model.apply(&mut values, &[0.4, 0.4], &vars, &mut Rng::new(7));
        assert!(values[1] > 0.4 && values[1] <= 1.0);
    }

    #[test]
    fn linkage_requires_two_dimensions_and_enough_complete_rows() {
        // Documented requirements of Options::compensatory_mutation: dims >= 2,
        // at least dims + 2 elites with a complete evaluation, and 6 such rows
        // for Gated (the Python reference: d + 2 evaluated elites, gated
        // halves of >= 3, scalar covariance for d = 1).
        let one = vec![Variable::new(0.0, 1.0, None).unwrap(); 1];
        assert!(Linkage::build(&elites(1, 8), &one, CompensatoryMode::Ungated).is_none());
        let two = vec![Variable::new(0.0, 1.0, None).unwrap(); 2];
        assert!(Linkage::build(&elites(2, 3), &two, CompensatoryMode::Ungated).is_none());
        assert!(Linkage::build(&elites(2, 4), &two, CompensatoryMode::Ungated).is_some());
        assert!(Linkage::build(&elites(2, 4), &two, CompensatoryMode::Gated).is_none());
        assert!(Linkage::build(&elites(2, 6), &two, CompensatoryMode::Gated).is_some());
    }

    #[test]
    fn ranking_surrogates_do_not_supply_evaluated_elites() {
        let vars = vec![Variable::new(0.0, 1.0, None).unwrap(); 2];
        let mut population = elites(2, 8);
        for candidate in &mut population[..5] {
            candidate.evaluation_complete = false;
        }
        assert!(Linkage::build(&population, &vars, CompensatoryMode::Ungated).is_none());
        population[4].evaluation_complete = true;
        assert!(Linkage::build(&population, &vars, CompensatoryMode::Ungated).is_some());
    }

    #[test]
    fn large_dimensions_use_same_partner_rule() {
        let vars = vec![Variable::new(0.0, 1.0, None).unwrap(); 257];
        let mut model =
            Linkage::build(&elites(vars.len(), 259), &vars, CompensatoryMode::Ungated).unwrap();
        model.remaining_cache_rows = 0;
        let before = vec![0.4; vars.len()];
        let mut values = before.clone();
        values[0] = 0.7;
        model.apply(&mut values, &before, &vars, &mut Rng::new(7));
        assert!(values[1] > 0.4);
        assert_eq!(values[2..], before[2..]);
    }
}
