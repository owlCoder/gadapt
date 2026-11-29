//! Allocation-free diversity estimators, robust to finite extreme magnitudes.
use crate::model::{Candidate, DiversityMetric, Variable};

#[derive(Default)]
struct Moments {
    count: usize,
    scale: f64,
    mean: f64,
    m2: f64,
}

impl Moments {
    fn push(&mut self, value: f64) {
        let magnitude = value.abs();
        if magnitude > self.scale {
            let scale_ratio = self.scale / magnitude;
            self.mean *= scale_ratio;
            self.m2 *= scale_ratio * scale_ratio;
            self.scale = magnitude;
        }
        self.count += 1;
        let normalized = if self.scale > 0.0 {
            value / self.scale
        } else {
            0.0
        };
        let delta = normalized - self.mean;
        self.mean += delta / self.count as f64;
        self.m2 += delta * (normalized - self.mean);
    }

    fn deviation(&self) -> f64 {
        if self.count < 2 {
            0.0
        } else {
            (self.m2 / (self.count - 1) as f64).max(0.0).sqrt() * self.scale
        }
    }
}

fn scaled_difference(a: f64, b: f64, variable: &Variable) -> f64 {
    let span = variable.max - variable.min;
    if span == 0.0 {
        0.0
    } else if span.is_finite() {
        (a - b) / span
    } else {
        (a * 0.5 - b * 0.5) / (variable.max * 0.5 - variable.min * 0.5)
    }
}

/// Difference of log(1+x-low) at two points. Centering before the
/// logarithm retains variation between adjacent large coordinates.
fn log_difference(a: f64, b: f64, low: f64) -> f64 {
    let x = a.min(b);
    let y = a.max(b);
    let delta = y - x;
    let denominator = 1.0 + (x - low);
    let ratio = if delta.is_finite() && denominator.is_finite() {
        delta / denominator
    } else {
        (y * 0.5 - x * 0.5) / (0.5 + (x * 0.5 - low * 0.5))
    };
    let magnitude = if ratio.is_finite() {
        ratio.ln_1p()
    } else {
        log_from_lower(y, low) - log_from_lower(x, low)
    };
    if a < b {
        -magnitude
    } else {
        magnitude
    }
}

fn log_from_lower(x: f64, low: f64) -> f64 {
    let gap = x - low;
    if gap.is_finite() {
        gap.max(0.0).ln_1p()
    } else {
        (-low).ln() + (x / -low).ln_1p()
    }
}
pub(crate) fn relative(current: f64, baseline: &mut Option<f64>) -> f64 {
    if !current.is_finite() || current <= 0.0 {
        return 0.0;
    }
    match baseline {
        None => {
            *baseline = Some(current);
            1.0
        }
        Some(b) if *b > 0.0 => (current / *b).clamp(0.0, 1.0),
        Some(_) => 1.0,
    }
}
pub(crate) fn cost(
    population: &[Candidate],
    metric: DiversityMetric,
    baseline: &mut Option<f64>,
) -> f64 {
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut count = 0;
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
        return 0.0;
    }
    let gap = max - min;
    let spread = match metric {
        DiversityMetric::LogRelative => {
            let log_gap = if min < 1.0 {
                log_from_lower(max, min)
            } else {
                (gap / min).ln_1p()
            };
            let current = log_gap / (count - 1) as f64;
            if baseline.is_none() {
                *baseline = Some(current);
                return 1.0;
            }
            // A zero first-generation baseline stays 0 forever, exactly like
            // the Python reference's log-relative cost metric (it returns 0.0
            // whenever the first-population benchmark is 0 and never re-arms).
            // The other metrics below recover to 1.0 when a positive spread
            // appears after a degenerate first generation.
            if *baseline == Some(0.0) {
                return 0.0;
            }
            current
        }
        DiversityMetric::LogStd => {
            // LogStd: sample standard deviation of the log-transformed
            // costs, using the same shift rule as the log-relative gap
            // (shift 1 - min when min < 1, otherwise no shift).
            let mut stats = Moments::default();
            for score in population
                .iter()
                .filter(|c| c.valid && c.score.is_finite())
                .map(|c| c.score)
            {
                stats.push(if min < 1.0 {
                    log_from_lower(score, min)
                } else {
                    score.ln()
                });
            }
            stats.deviation()
        }
        DiversityMetric::AffineInvariant | DiversityMetric::Linear => {
            if !gap.is_finite() {
                max * 0.5 - min * 0.5
            } else if gap > 0.0 {
                (gap * 0.5).max(f64::from_bits(1))
            } else {
                0.0
            }
        }
    };
    // Affine diversity freezes even a zero initial half-range. A later
    // positive range then receives full diversity until it collapses again.
    let initial = *baseline.get_or_insert(spread);
    if initial == 0.0 {
        f64::from(u8::from(spread > 0.0))
    } else {
        relative(spread, baseline)
    }
}
pub(crate) fn columns(
    population: &[Candidate],
    vars: &[Variable],
    metric: DiversityMetric,
    baselines: &mut [Option<f64>],
) -> Vec<f64> {
    let mut result = Vec::with_capacity(vars.len());
    for (i, variable) in vars.iter().enumerate() {
        let mut values = population
            .iter()
            .filter(|candidate| candidate.valid && !candidate.immigrant)
            .map(|candidate| candidate.values[i]);
        let Some(anchor) = values.next() else {
            result.push(0.0);
            continue;
        };
        let mut stats = Moments::default();
        stats.push(0.0);
        let mut distinct = false;
        for value in values {
            distinct |= value != anchor;
            let centered = match metric {
                // LogStd is already the sample standard deviation in
                // log-space, so columnar diversity is unchanged by it.
                DiversityMetric::LogRelative | DiversityMetric::LogStd => {
                    log_difference(value, anchor, variable.min)
                }
                DiversityMetric::Linear | DiversityMetric::AffineInvariant => {
                    scaled_difference(value, anchor, variable)
                }
            };
            stats.push(centered);
        }
        let spread = stats.deviation();
        // Distinct valid inputs can still fall below the smallest
        // representable transformed spread. Retain the binary64 floor.
        let spread = if distinct {
            spread.max(f64::from_bits(1))
        } else {
            0.0
        };
        result.push(relative(spread, &mut baselines[i]));
    }
    result
}

pub(crate) fn parent_distance(a: &[f64], b: &[f64], vars: &[Variable]) -> f64 {
    if vars.is_empty() {
        return 0.0;
    }
    let sum: f64 = a
        .iter()
        .zip(b)
        .zip(vars)
        .map(|((&x, &y), variable)| scaled_difference(x, y, variable).abs().min(1.0))
        .sum();
    (sum / vars.len() as f64).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scores(values: &[f64]) -> Vec<Candidate> {
        values
            .iter()
            .map(|&value| {
                let mut candidate = Candidate::new(Vec::new());
                candidate.valid = true;
                candidate.score = value;
                candidate
            })
            .collect()
    }

    #[test]
    fn log_relative_cost_is_the_mean_of_ordered_gaps() {
        let mut initial = None;
        let metric = DiversityMetric::LogRelative;
        assert_eq!(cost(&scores(&[2.0, 3.0, 8.0]), metric, &mut initial), 1.0);
        assert_eq!(cost(&scores(&[2.0, 7.0, 8.0]), metric, &mut initial), 1.0);
        assert!((cost(&scores(&[2.0, 3.0, 4.0]), metric, &mut initial) - 0.5).abs() < 1e-14);
    }

    #[test]
    fn affine_cost_diversity_compares_half_ranges() {
        let mut initial = None;
        let metric = DiversityMetric::AffineInvariant;
        assert_eq!(cost(&scores(&[-1e308, 1e308]), metric, &mut initial), 1.0);
        assert_eq!(cost(&scores(&[-5e307, 5e307]), metric, &mut initial), 0.5);
        assert_eq!(cost(&scores(&[5e307, 5e307]), metric, &mut initial), 0.0);
    }

    #[test]
    fn affine_cost_diversity_recovers_from_constant_initial_population() {
        let mut initial = None;
        let metric = DiversityMetric::AffineInvariant;
        assert_eq!(cost(&scores(&[0.0, 0.0]), metric, &mut initial), 0.0);
        let z = f64::from_bits(1);
        assert_eq!(cost(&scores(&[0.0, z]), metric, &mut initial), 1.0);
        assert_eq!(initial, Some(0.0));
        assert_eq!(cost(&scores(&[0.0, 100.0]), metric, &mut initial), 1.0);
        assert_eq!(cost(&scores(&[0.0, 1.0]), metric, &mut initial), 1.0);
        assert_eq!(initial, Some(0.0));
    }

    #[test]
    fn log_relative_cost_diversity_keeps_a_zero_baseline_like_python() {
        // Parity with the Python log-relative cost metric: once the
        // first-generation log-gap baseline is 0, the coefficient stays 0
        // for the whole run, while LogStd and AffineInvariant recover.
        let mut relative_base = None;
        let mut std_base = None;
        let mut affine_base = None;
        assert_eq!(
            cost(
                &scores(&[2.0, 2.0]),
                DiversityMetric::LogRelative,
                &mut relative_base
            ),
            1.0
        );
        assert_eq!(
            cost(&scores(&[2.0, 2.0]), DiversityMetric::LogStd, &mut std_base),
            0.0
        );
        assert_eq!(
            cost(
                &scores(&[2.0, 2.0]),
                DiversityMetric::AffineInvariant,
                &mut affine_base
            ),
            0.0
        );
        assert_eq!(relative_base, Some(0.0));
        // A later positive spread: LogRelative stays 0 (Python parity) ...
        assert_eq!(
            cost(
                &scores(&[2.0, 9.0]),
                DiversityMetric::LogRelative,
                &mut relative_base
            ),
            0.0
        );
        assert_eq!(relative_base, Some(0.0));
        // ... while LogStd and AffineInvariant recover to full diversity.
        assert_eq!(
            cost(&scores(&[2.0, 9.0]), DiversityMetric::LogStd, &mut std_base),
            1.0
        );
        assert_eq!(
            cost(
                &scores(&[2.0, 9.0]),
                DiversityMetric::AffineInvariant,
                &mut affine_base
            ),
            1.0
        );
    }

    #[test]
    fn columnar_extreme_span_survives() {
        let var = Variable::new(-1e308, 1e308, None).unwrap();
        let mut a = Candidate::new(vec![-1e308]);
        a.valid = true;
        let mut b = Candidate::new(vec![1e308]);
        b.valid = true;
        let mut baselines = vec![None];
        let result = columns(&[a, b], &[var], DiversityMetric::Linear, &mut baselines);
        assert_eq!(result, vec![1.0]);
    }

    #[test]
    fn logarithmic_column_stays_distinct_at_adjacent_extreme_values() {
        let high = 1e308_f64;
        let adjacent = f64::from_bits(high.to_bits() - 1);
        let variable = Variable::new(-high, high, None).unwrap();
        let mut a = Candidate::new(vec![high]);
        a.valid = true;
        let mut b = Candidate::new(vec![adjacent]);
        b.valid = true;
        let mut baselines = [None];
        assert_eq!(
            columns(
                &[a, b],
                &[variable],
                DiversityMetric::LogRelative,
                &mut baselines
            ),
            [1.0]
        );
        assert!(baselines[0].unwrap() > 1e-18);
    }

    #[test]
    fn scaled_variance_keeps_a_representable_deviation_when_squaring_would_underflow() {
        let mut stats = Moments::default();
        stats.push(0.0);
        stats.push(2e-200);
        assert!((stats.deviation() / 2e-200 - 0.5_f64.sqrt()).abs() < 1e-15);
    }

    #[test]
    fn log_std_cost_is_the_sample_std_of_log_costs() {
        // LogStd: ALD = sample std of the log-costs, cdc = ALD/ALD1.
        // Skorovi [1, 2, 4]: min = 1 >= 1, pa je L = [ln1, ln2, ln4] i
        // ALD1 = std{0, ln2, 2 ln2} = ln2. Prva generacija daje cdc = 1.
        let mut baseline = None;
        assert_eq!(
            cost(
                &scores(&[1.0, 2.0, 4.0]),
                DiversityMetric::LogStd,
                &mut baseline
            ),
            1.0
        );
        let initial = baseline.expect("baseline set on the first generation");
        assert!((initial - 2.0_f64.ln()).abs() < 1e-15, "ALD1 = {initial}");
        // Druga populacija [1, 2, 2.5]: L = [0, ln2, ln2.5]; uzoračka std
        // izračunata direktno (n-1), normirana na ALD1.
        let l = [0.0_f64, 2.0_f64.ln(), 2.5_f64.ln()];
        let mean = l.iter().sum::<f64>() / 3.0;
        let var = l.iter().map(|x| (x - mean) * (x - mean)).sum::<f64>() / 2.0;
        let expected = (var.sqrt() / 2.0_f64.ln()).clamp(0.0, 1.0);
        let actual = cost(
            &scores(&[1.0, 2.0, 2.5]),
            DiversityMetric::LogStd,
            &mut baseline,
        );
        assert!(
            (actual - expected).abs() < 1e-14,
            "cdc = {actual}, expected {expected}"
        );
        // Konvergirana populacija: ALD = 0, pa je cdc = 0.
        assert_eq!(
            cost(
                &scores(&[3.0, 3.0, 3.0]),
                DiversityMetric::LogStd,
                &mut baseline
            ),
            0.0
        );
    }

    #[test]
    fn log_std_cost_uses_the_same_shift_below_one_as_the_log_relative_gap() {
        // min < 1: shift = 1 - min, L_i = log1p(c_i - min). Skorovi [0, 1, 3]
        // daju L = [0, ln2, ln4], isto kao [1, 2, 4] iznad, pa je ALD1 = ln2.
        let mut baseline = None;
        assert_eq!(
            cost(
                &scores(&[0.0, 1.0, 3.0]),
                DiversityMetric::LogStd,
                &mut baseline
            ),
            1.0
        );
        let initial = baseline.expect("baseline set on the first generation");
        assert!((initial - 2.0_f64.ln()).abs() < 1e-15, "ALD1 = {initial}");
    }

    #[test]
    fn log_std_columnar_matches_log_relative_because_columns_already_use_std() {
        let var = Variable::new(0.0, 10.0, None).unwrap();
        let mk = |v: f64| {
            let mut c = Candidate::new(vec![v]);
            c.valid = true;
            c.score = v;
            c
        };
        let pop = [mk(1.0), mk(2.0), mk(9.0), mk(4.5)];
        let vars = [var];
        let mut base_relative = vec![None];
        let mut base_std = vec![None];
        let a = columns(
            &pop,
            &vars,
            DiversityMetric::LogRelative,
            &mut base_relative,
        );
        let b = columns(&pop, &vars, DiversityMetric::LogStd, &mut base_std);
        assert_eq!(a, b);
        assert_eq!(base_relative, base_std);
    }
}
