//! Pair generation and admission into the offspring cohort.
use crate::coordinates::Parents;
use crate::model::{
    validate_operator_genome, Candidate, CrossoverProbabilityPolicy, GAError, Options, Variable,
};
use crate::mutation::ParentDiversity;
use crate::{diversity, operators, GeneticHooks, Rng};
use std::rc::Rc;

pub(crate) const UNIQUE_ATTEMPTS: usize = 15;
pub(crate) const MUTATE_AFTER: usize = 5;

#[derive(Clone, Copy)]
pub(crate) struct ParentCostSpread {
    value: f64,
    halved: bool,
    scaled_up: bool,
}

impl ParentCostSpread {
    // Exact power of two: even the smallest positive f64 divided by a
    // supported population (at most 65,536) has a normal mean after scaling.
    const SUBNORMAL_SCALE: f64 = (1_u128 << 127) as f64 * 2.0;

    pub fn from_population(population: &[Candidate]) -> Self {
        let (mut min, mut max, mut count) = (f64::INFINITY, f64::NEG_INFINITY, 0);
        for score in population
            .iter()
            .filter(|c| c.valid && c.score.is_finite())
            .map(|c| c.score)
        {
            min = min.min(score);
            max = max.max(score);
            count += 1;
        }
        if count < 2 {
            return Self {
                value: 0.0,
                halved: false,
                scaled_up: false,
            };
        }
        let range = max - min;
        let halved = !range.is_finite();
        let range = if halved { max * 0.5 - min * 0.5 } else { range };
        let mean = range / (count - 1) as f64;
        let scaled_up = range > 0.0 && mean < f64::MIN_POSITIVE;
        Self {
            value: if scaled_up {
                (range * Self::SUBNORMAL_SCALE) / (count - 1) as f64
            } else {
                mean
            },
            halved,
            scaled_up,
        }
    }

    fn coefficient(self, a: f64, b: f64) -> f64 {
        let gap = (a - b).abs();
        if self.value == 0.0 {
            return gap.min(f64::MAX);
        }
        let numerator = if self.scaled_up {
            // Overflow here means the later gap vastly exceeds the initial
            // spread, so its normalized coefficient necessarily saturates.
            let scaled = gap * Self::SUBNORMAL_SCALE;
            return (scaled / self.value).min(1.0);
        } else if self.halved {
            if gap.is_finite() {
                gap * 0.5
            } else {
                (a * 0.5 - b * 0.5).abs()
            }
        } else {
            gap
        };
        if numerator.is_finite() {
            (numerator / self.value).min(1.0)
        } else {
            (a / self.value - b / self.value).abs().min(1.0)
        }
    }
}

pub(crate) struct Offspring {
    pub values: Vec<f64>,
    pub parents: ParentDiversity,
    pub repaired: bool,
    pub withhold_credit: bool,
    pub trace: Vec<(usize, usize)>,
    /// Set only with `learned_coordinates_probability`.
    pub genes: Option<Rc<Parents>>,
    /// The step of a child whose values that operator made.
    pub step: Option<Vec<f64>>,
    /// (violation, objective) of the better parent.
    pub rank: (f64, f64),
    /// Variables mutated by a learned step width.
    pub adapted: Vec<usize>,
}

fn rank_of(candidate: &Candidate) -> (f64, f64) {
    if candidate.valid {
        (candidate.violation, candidate.objective)
    } else {
        (f64::INFINITY, f64::INFINITY)
    }
}

/// What a measured child teaches the operators that made it.
#[derive(Debug, Clone)]
pub(crate) struct Lesson {
    /// (violation, objective) that the child has to beat.
    pub rank: (f64, f64),
    pub step: Option<Vec<f64>>,
    pub adapted: Vec<usize>,
}

impl Lesson {
    pub fn of(rank: (f64, f64), step: Option<Vec<f64>>, adapted: Vec<usize>) -> Option<Box<Self>> {
        (step.is_some() || !adapted.is_empty()).then(|| {
            Box::new(Self {
                rank,
                step,
                adapted,
            })
        })
    }
}

impl Offspring {
    pub fn new(values: Vec<f64>, parents: ParentDiversity) -> Self {
        Self {
            values,
            parents,
            repaired: false,
            withhold_credit: false,
            trace: Vec::new(),
            genes: None,
            step: None,
            rank: (f64::INFINITY, f64::INFINITY),
            adapted: Vec::new(),
        }
    }
}

pub(crate) struct Mating<'a> {
    pub elites: &'a [Candidate],
    pub vars: &'a [Variable],
    pub options: &'a Options,
    pub cost_probability: f64,
    pub column_probability: f64,
}

impl Mating<'_> {
    pub fn combine(
        &self,
        (a, b): (usize, usize),
        mut hooks: Option<&mut (dyn GeneticHooks + '_)>,
        rng: &mut Rng,
    ) -> Result<[Vec<f64>; 2], GAError> {
        let probabilities = [
            self.options.crossover_probability,
            self.cost_probability,
            self.column_probability,
        ];
        let option = match self.options.crossover_probability_policy {
            CrossoverProbabilityPolicy::Fixed => 0,
            CrossoverProbabilityPolicy::CostDiversity => 1,
            CrossoverProbabilityPolicy::ColumnarDiversity => 2,
            CrossoverProbabilityPolicy::FixedAndCostDiversity => rng.usize(2),
            CrossoverProbabilityPolicy::FixedAndColumnarDiversity => 2 * rng.usize(2),
            CrossoverProbabilityPolicy::Mixed => 1 + rng.usize(2),
            CrossoverProbabilityPolicy::All => rng.usize(3),
        };
        let probability = probabilities[option];
        let probability = hooks
            .as_mut()
            .and_then(|h| h.crossover_probability(probability, rng))
            .unwrap_or(probability);
        if !(0.0..=1.0).contains(&probability) {
            return Err(GAError::Configuration(
                "custom crossover probability must be in [0, 1]".into(),
            ));
        }

        let first = &self.elites[a];
        let second = &self.elites[b];
        if let Some(custom) = hooks.as_mut().and_then(|hook| {
            hook.crossover_pair(first.into(), second.into(), self.vars, probability, rng)
        }) {
            return self.checked_pair(custom);
        }
        let (mut left, mut right) = operators::cross_pair(
            first,
            second,
            self.elites,
            self.vars,
            self.options,
            probability,
            rng,
        );
        if let Some(hook) = hooks {
            let third = (0..self.elites.len())
                .rev()
                .find(|&i| i != a && i != b)
                .map_or(first, |i| &self.elites[i]);
            if let Some(custom) = hook.crossover(
                &first.values,
                &second.values,
                &third.values,
                self.vars,
                probability,
                rng,
            ) {
                validate_operator_genome(&custom, self.vars)?;
                left = custom;
            }
            if let Some(custom) = hook.crossover(
                &second.values,
                &first.values,
                &third.values,
                self.vars,
                probability,
                rng,
            ) {
                validate_operator_genome(&custom, self.vars)?;
                right = custom;
            }
        }
        Ok([left, right])
    }

    fn checked_pair(&self, genomes: [Vec<f64>; 2]) -> Result<[Vec<f64>; 2], GAError> {
        for genome in &genomes {
            validate_operator_genome(genome, self.vars)?;
        }
        Ok(genomes)
    }

    /// (violation, objective) of the better parent of a pair.
    pub fn rank(&self, (a, b): (usize, usize)) -> (f64, f64) {
        let (a, b) = (rank_of(&self.elites[a]), rank_of(&self.elites[b]));
        if b < a {
            b
        } else {
            a
        }
    }

    /// The parents of a pair, the better one first.
    pub fn genes(&self, (a, b): (usize, usize)) -> Rc<Parents> {
        let (mut better, mut other) = (&self.elites[a], &self.elites[b]);
        if rank_of(other) < rank_of(better) {
            std::mem::swap(&mut better, &mut other);
        }
        Rc::new(Parents {
            better: better.values.clone(),
            other: other.values.clone(),
        })
    }

    pub fn parent_diversity(
        &self,
        (a, b): (usize, usize),
        spread: ParentCostSpread,
    ) -> ParentDiversity {
        let first = &self.elites[a];
        let second = &self.elites[b];
        let structural = diversity::parent_distance(&first.values, &second.values, self.vars);
        let cost = spread.coefficient(first.score, second.score);
        ParentDiversity {
            // Python round(x, 8): correctly rounded decimal, exact dyadic
            // halves to even. Rescaling in binary and rounding half away from
            // zero deviates at decimal halfway values (e.g. 0.001953125).
            structural: round_decimal(structural, 8),
            cost,
        }
    }
}

/// Correctly rounded decimal rounding to `decimals` places, matching Python's
/// round(value, decimals) bit for bit (same formatting technique as the
/// nominal grid rounding in model.rs).
fn round_decimal(value: f64, decimals: usize) -> f64 {
    debug_assert!(value.is_finite());
    format!("{value:.decimals$}")
        .parse()
        .expect("a formatted finite f64 parses back")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structural_diversity_uses_python_decimal_rounding() {
        // Python: round(average(|m-f|/span), 8) — correctly rounded decimal,
        // exact dyadic halves go to even. (x*1e8).round()/1e8 rounds half away
        // from zero after a binary rescale and deviates at decimal halves.
        let var = Variable::new(0.0, 1.0, None).unwrap();
        let options = Options::default();
        let candidate = |v: f64| {
            let mut c = Candidate::new(vec![v]);
            c.valid = true;
            c.score = v;
            c
        };
        for (a, b, expected) in [
            (0.0f64, 0.001953125f64, 0.00195312f64), // exact dyadic tie -> even
            (0.0, 0.000237575, 0.00023757),          // stored just below the half
            (0.2, 0.7, 0.5),                         // plain value, both agree
            (0.1, 0.9, 0.8),
        ] {
            let elites = [candidate(a), candidate(b)];
            let mating = Mating {
                elites: &elites,
                vars: std::slice::from_ref(&var),
                options: &options,
                cost_probability: 0.5,
                column_probability: 0.5,
            };
            let spread = ParentCostSpread::from_population(&elites);
            let d = mating.parent_diversity((0, 1), spread);
            assert_eq!(
                d.structural.to_bits(),
                expected.to_bits(),
                "a={a} b={b}: python round({}/1, 8)={expected}",
                (a - b).abs()
            );
        }
    }

    fn spread(scores: &[f64]) -> ParentCostSpread {
        let population: Vec<_> = scores
            .iter()
            .map(|&score| {
                let mut candidate = Candidate::new(vec![]);
                candidate.valid = true;
                candidate.score = score;
                candidate
            })
            .collect();
        ParentCostSpread::from_population(&population)
    }

    #[test]
    fn subnormal_parent_spread_preserves_scale_invariant_ratios() {
        let unit = f64::from_bits(1);
        let scale = 2.0_f64.powi(128);
        for (scores, pair) in [
            (vec![0.0, unit, unit, unit], (0.0, unit)),
            (vec![0.0, 3.0 * unit, 3.0 * unit], (0.0, unit)),
            (vec![0.0, 5.0 * unit, 5.0 * unit, 5.0 * unit], (0.0, unit)),
            (
                vec![7.0 * unit, 10.0 * unit, 10.0 * unit],
                (7.0 * unit, 8.0 * unit),
            ),
            (
                vec![-7.0 * unit, -4.0 * unit, -4.0 * unit],
                (-7.0 * unit, -6.0 * unit),
            ),
            (vec![-5.0 * unit, 0.0, 0.0, 0.0], (-unit, 0.0)),
            (vec![0.0, f64::MIN_POSITIVE, f64::MIN_POSITIVE], (0.0, unit)),
        ] {
            let tiny = spread(&scores);
            let scaled = spread(&scores.iter().map(|v| v * scale).collect::<Vec<_>>());
            assert_eq!(
                tiny.coefficient(pair.0, pair.1).to_bits(),
                scaled.coefficient(pair.0 * scale, pair.1 * scale).to_bits(),
                "scores={scores:?}, pair={pair:?}"
            );
            assert_eq!(tiny.coefficient(pair.0, pair.0), 0.0);
            assert_eq!(tiny.coefficient(-f64::MAX, f64::MAX), 1.0);
            assert_eq!(tiny.coefficient(0.0, f64::MAX), 1.0);
        }
    }

    #[test]
    fn genuinely_constant_parent_spread_keeps_the_raw_gap_fallback() {
        let unit = f64::from_bits(1);
        for scores in [vec![], vec![unit], vec![unit; 4], vec![-0.0, 0.0]] {
            let initial = spread(&scores);
            assert_eq!(initial.coefficient(0.0, unit), unit);
            assert_eq!(initial.coefficient(-f64::MAX, f64::MAX), f64::MAX);
            assert_eq!(initial.coefficient(0.0, 0.0), 0.0);
        }
    }

    #[test]
    fn an_unrepresentable_initial_range_still_normalizes_parent_gaps() {
        let mut population = [Candidate::new(vec![]), Candidate::new(vec![])];
        for (candidate, score) in population.iter_mut().zip([-1e308, 1e308]) {
            candidate.valid = true;
            candidate.score = score;
        }
        let spread = ParentCostSpread::from_population(&population);
        assert_eq!(spread.coefficient(-1e308, 1e308), 1.0);
        assert_eq!(spread.coefficient(0.0, 1e308), 0.5);
        assert_eq!(spread.coefficient(1.0, 1.0), 0.0);
    }
}
