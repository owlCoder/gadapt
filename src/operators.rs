use crate::model::{Candidate, Crossover, Options, Variable};
use crate::rng::Rng;

pub(crate) fn sample(variable: &Variable, rng: &mut Rng) -> f64 {
    // Sampling by a uniform grid index avoids the half-weighted endpoints
    // created by sampling a continuous value and snapping to the nearest point.
    if variable.min == variable.max {
        return variable.min;
    }
    if let Some(n) = variable.grid_len() {
        let point = variable.grid_point_at_index(rng.usize(n));
        if (variable.min..=variable.max).contains(&point) {
            return point;
        }
        // Conditional redraw preserves a uniform draw over the admissible
        // nominal indices when decimal rounding excludes an endpoint.
        let range = variable
            .valid_grid_range(n)
            .expect("validated discrete domain");
        let offset = rng.usize(range.end() - range.start() + 1);
        return variable.grid_point_at_index(range.start() + offset);
    }
    let u = rng.unit();
    (variable.min * (1.0 - u) + variable.max * u).clamp(variable.min, variable.max)
}
pub(crate) fn snap(value: f64, variable: &Variable) -> f64 {
    let x = value.clamp(variable.min, variable.max);
    let Some(index) = variable.grid_index(x) else {
        return x;
    };
    let point = variable.grid_point_at_index(index);
    if (variable.min..=variable.max).contains(&point) {
        return point;
    }
    let count = variable.grid_len().expect("discrete grid");
    let range = variable
        .valid_grid_range(count)
        .expect("validated discrete domain");
    variable.grid_point_at_index(index.clamp(*range.start(), *range.end()))
}
/// Sample a best-to-worst ranked population without replacement.
pub(crate) fn sample_order(
    count: usize,
    take: usize,
    method: crate::model::Sampling,
    rng: &mut Rng,
) -> Vec<usize> {
    use crate::model::Sampling;
    let take = take.min(count);
    if take == 0 {
        return Vec::new();
    }
    match method {
        Sampling::TopToBottom => (0..take).collect(),
        Sampling::Random | Sampling::Tournament(_) => {
            let mut indexes: Vec<_> = (0..count).collect();
            let shuffle_len = if method == Sampling::Random {
                take
            } else {
                count
            };
            for i in 0..shuffle_len {
                indexes.swap(i, i + rng.usize(count - i));
            }
            if let Sampling::Tournament(requested) = method {
                let group_size = if (1..=count).contains(&requested) {
                    requested
                } else if count <= 3 {
                    count
                } else {
                    2 + usize::from(count >= 9) + usize::from(count >= 12)
                };
                let mut groups: Vec<_> = indexes.chunks_mut(group_size).collect();
                for group in &mut groups {
                    group.sort_unstable();
                }
                (0..group_size)
                    .flat_map(|rank| {
                        groups
                            .iter()
                            .filter_map(move |group| group.get(rank).copied())
                    })
                    .take(take)
                    .collect()
            } else {
                indexes.truncate(take);
                indexes
            }
        }
        Sampling::Roulette => {
            // Descending-cost order in Python gives each remaining rank i
            // from worst to best weight i+1. The tree maps a rank back to
            // its original index without shifting the rest of the sample.
            let mut ranks = vec![0; count + 1];
            for (i, slot) in ranks.iter_mut().enumerate().skip(1) {
                *slot = i & i.wrapping_neg();
            }
            let mut result = Vec::with_capacity(take);
            for remaining in (count - take + 1..=count).rev() {
                let ticket = rng.unit() * triangular(remaining);
                let target_rank = (((8.0 * ticket + 1.0).sqrt() - 1.0) / 2.0).floor() as usize;
                let mut target = target_rank.min(remaining - 1);
                let mut index = 0;
                let mut jump = count.next_power_of_two();
                while jump != 0 {
                    let next = index + jump;
                    if next <= count && ranks[next] <= target {
                        target -= ranks[next];
                        index = next;
                    }
                    jump /= 2;
                }
                result.push(count - 1 - index);
                let mut node = index + 1;
                while node <= count {
                    ranks[node] -= 1;
                    node += node & node.wrapping_neg();
                }
            }
            result
        }
    }
}

fn triangular(n: usize) -> f64 {
    n as f64 * (n as f64 + 1.0) * 0.5
}

pub(crate) fn parent_pairs(pool: &[usize], rng: &mut Rng) -> Vec<(usize, usize)> {
    let reserve = if pool.len() % 2 == 1 {
        pool[rng.usize(pool.len())]
    } else {
        0
    };
    pool.chunks(2)
        .map(|pair| (pair[0], pair.get(1).copied().unwrap_or(reserve)))
        .collect()
}

pub(crate) fn lerp(a: f64, b: f64, t: f64) -> f64 {
    let v = a * (1.0 - t) + b * t;
    if v.is_finite() {
        v
    } else {
        a * 0.5 + b * 0.5
    }
}
fn fit_differential(parent: f64, a: f64, b: f64, scale: f64, variable: &Variable) -> f64 {
    if variable.min == variable.max {
        return variable.min;
    }
    let span = variable.max - variable.min;
    let offset = (parent + scale * (a - b)) - variable.min;
    if (2.0 * span).is_finite() && offset.is_finite() {
        let folded = offset.rem_euclid(2.0 * span);
        return snap(
            variable.min
                + if folded <= span {
                    folded
                } else {
                    2.0 * span - folded
                },
            variable,
        );
    }
    let normalized = unit_position(parent, variable)
        + scale * (unit_position(a, variable) - unit_position(b, variable));
    let reflected = reflect_unit(normalized);
    snap(lerp(variable.min, variable.max, reflected), variable)
}

pub(crate) fn unit_position(value: f64, variable: &Variable) -> f64 {
    let span = variable.max - variable.min;
    if span == 0.0 {
        0.0
    } else if span.is_finite() {
        (value - variable.min) / span
    } else {
        (value * 0.5 - variable.min * 0.5) / (variable.max * 0.5 - variable.min * 0.5)
    }
}

pub(crate) fn reflect_unit(value: f64) -> f64 {
    let folded = value.rem_euclid(2.0);
    if folded <= 1.0 {
        folded
    } else {
        2.0 - folded
    }
}

/// Coupled two-offspring crossover, matching the Python pair structure.
/// The second child is generated here even if an evaluation-budget boundary
/// ultimately prevents that child from being evaluated.
pub(crate) fn cross_pair(
    mother: &Candidate,
    father: &Candidate,
    pool: &[Candidate],
    vars: &[Variable],
    options: &Options,
    prob: f64,
    rng: &mut Rng,
) -> (Vec<f64>, Vec<f64>) {
    let n = vars.len();
    if options.crossover == Crossover::Differential {
        if !rng.bool(prob) {
            return (mother.values.clone(), father.values.clone());
        }
        let available = pool
            .iter()
            .filter(|c| !std::ptr::eq(*c, mother) && !std::ptr::eq(*c, father))
            .count();
        let donors = if available >= 4 {
            let mut picked = [usize::MAX; 4];
            for slot in 0..4 {
                loop {
                    let ix = rng.usize(pool.len());
                    if std::ptr::eq(&pool[ix], mother)
                        || std::ptr::eq(&pool[ix], father)
                        || picked[..slot].contains(&ix)
                    {
                        continue;
                    }
                    picked[slot] = ix;
                    break;
                }
            }
            Some(picked)
        } else {
            None
        };
        let f1 = 0.5 + 0.5 * rng.unit();
        let f2 = if donors.is_some() {
            0.5 + 0.5 * rng.unit()
        } else {
            f1
        };
        let mut a = Vec::with_capacity(n);
        let mut b = Vec::with_capacity(n);
        for (i, v) in vars.iter().enumerate() {
            let m = mother.values[i];
            let f = father.values[i];
            let (x, y) = if let Some([da, db, dc, dd]) = donors {
                (
                    fit_differential(m, pool[da].values[i], pool[db].values[i], f1, v),
                    fit_differential(f, pool[dc].values[i], pool[dd].values[i], f2, v),
                )
            } else {
                (snap(lerp(m, f, f1), v), snap(lerp(f, m, f1), v))
            };
            a.push(x);
            b.push(y);
        }
        return (a, b);
    }
    let mut p = prob;
    let mut first = Vec::with_capacity(n);
    let mut second = Vec::with_capacity(n);
    loop {
        first.clear();
        second.clear();
        let mut crossed = false;
        for (i, v) in vars.iter().enumerate() {
            let mother_value = mother.values[i];
            let father_value = father.values[i];
            if !rng.bool(p) {
                first.push(mother_value);
                second.push(father_value);
                continue;
            }
            crossed = true;
            let (a, b) = match options.crossover {
                Crossover::Uniform => match rng.usize(3) {
                    0 => (father_value, mother_value),
                    1 => (father_value, father_value),
                    _ => (mother_value, mother_value),
                },
                Crossover::Blending => {
                    if let (Some(m), Some(f)) =
                        (v.grid_index(mother_value), v.grid_index(father_value))
                    {
                        let distance = m.abs_diff(f);
                        let movement = rng.usize(distance + 1);
                        let a = if m > f { f + movement } else { f - movement };
                        let b = if f > m { m + movement } else { m - movement };
                        (
                            v.grid_point(a).unwrap_or(mother_value),
                            v.grid_point(b).unwrap_or(father_value),
                        )
                    } else {
                        let alpha = rng.unit();
                        (
                            lerp(mother_value, father_value, alpha),
                            lerp(father_value, mother_value, alpha),
                        )
                    }
                }
                Crossover::Blx => {
                    let extension =
                        options.crossover_blx_alpha * (mother_value - father_value).abs();
                    // kept finite, so that a huge extension cannot make a NaN
                    let low = (mother_value.min(father_value) - extension).max(f64::MIN);
                    let high = (mother_value.max(father_value) + extension).min(f64::MAX);
                    let mut draw = || {
                        let u = rng.unit();
                        (1.0 - u) * low + u * high
                    };
                    (draw(), draw())
                }
                Crossover::Differential => unreachable!(),
            };
            first.push(snap(a, v));
            second.push(snap(b, v));
        }
        if crossed {
            return (first, second);
        }
        p = (p + 0.1).min(1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_sampler_selects_without_replacement() {
        use crate::Sampling;
        let mut rng = Rng::new(42);
        for method in [
            Sampling::TopToBottom,
            Sampling::Random,
            Sampling::Roulette,
            Sampling::Tournament(0),
            Sampling::Tournament(3),
        ] {
            for (count, take) in [(1, 1), (7, 7), (7, 3), (31, 12)] {
                let order = sample_order(count, take, method, &mut rng);
                assert_eq!(order.len(), take);
                assert!(order.iter().all(|&i| i < count));
                if method == Sampling::TopToBottom {
                    assert_eq!(order, (0..take).collect::<Vec<_>>());
                }
                let mut distinct = order;
                distinct.sort_unstable();
                distinct.dedup();
                assert_eq!(distinct.len(), take);
            }
        }
    }

    #[test]
    fn extreme_differential_reflects_instead_of_clipping() {
        let variable = Variable::new(-1e308, 1e308, None).unwrap();
        assert!(
            (fit_differential(1e308, 1e308, -1e308, 0.75, &variable) / 1e308 + 0.5).abs() < 1e-14
        );
    }

    #[test]
    fn uniform_respects_bounds() {
        let var = Variable::new(-1e308, 1e308, None).unwrap();
        let mut rng = Rng::new(3);
        for _ in 0..1000 {
            let x = sample(&var, &mut rng);
            assert!(x >= var.min && x <= var.max && x.is_finite());
        }
    }
}

#[cfg(test)]
mod paired_crossover_tests {
    use super::*;
    #[test]
    fn two_blending_offspring_share_alpha() {
        let vars = [Variable::new(-2.0, 2.0, None).unwrap()];
        let m = Candidate::new(vec![-1.0]);
        let f = Candidate::new(vec![1.0]);
        let opts = Options::default();
        let mut rng = Rng::new(25);
        for _ in 0..100 {
            let (a, b) = cross_pair(&m, &f, &[], &vars, &opts, 1.0, &mut rng);
            assert!(a[0] >= -1.0 && a[0] <= 1.0);
            assert!((a[0] + b[0]).abs() < 1e-12);
        }
    }
    #[test]
    fn blx_draws_independently_from_the_extended_interval() {
        let vars = [Variable::new(-2.0, 2.0, None).unwrap()];
        let m = Candidate::new(vec![-0.5]);
        let f = Candidate::new(vec![0.5]);
        for (alpha, reach) in [(0.0, 0.5), (0.5, 1.0), (10.0, 2.0), (f64::MAX, 2.0)] {
            let opts = Options {
                crossover: Crossover::Blx,
                crossover_blx_alpha: alpha,
                ..Options::default()
            };
            let mut rng = Rng::new(7);
            let (mut least, mut most, mut at_bound, mut same_sum) = (0.0_f64, 0.0_f64, 0, 0);
            for _ in 0..4000 {
                let (a, b) = cross_pair(&m, &f, &[], &vars, &opts, 1.0, &mut rng);
                for x in [a[0], b[0]] {
                    assert!(x.abs() <= reach, "{alpha} {x}");
                    least = least.min(x);
                    most = most.max(x);
                    at_bound += i32::from(x.abs() == 2.0);
                }
                same_sum += i32::from((a[0] + b[0]).abs() < 1e-12);
            }
            assert!(
                least < -0.99 * reach && most > 0.99 * reach,
                "{alpha} {least} {most}"
            );
            // independent draws; shared ones would mirror each other every time
            assert!(alpha > 1.0 || same_sum < 10, "{alpha} {same_sum}");
            // values past a bound are clamped to it: (10.5 - 2) / 10.5 of them
            if alpha == 10.0 {
                assert!((6200..6750).contains(&at_bound), "{at_bound}");
            }
        }
    }
    #[test]
    fn blx_stays_in_bounds_when_the_extension_overflows() {
        let vars = [Variable::new(-2.0, 2.0, None).unwrap()];
        let m = Candidate::new(vec![-1.5]);
        let f = Candidate::new(vec![1.5]);
        let opts = Options {
            crossover: Crossover::Blx,
            crossover_blx_alpha: f64::MAX,
            ..Options::default()
        };
        let mut rng = Rng::new(3);
        let mut above = 0;
        for _ in 0..100 {
            let (a, b) = cross_pair(&m, &f, &[], &vars, &opts, 1.0, &mut rng);
            assert!(a[0].abs() <= 2.0 && b[0].abs() <= 2.0, "{a:?} {b:?}");
            above += i32::from(a[0] == 2.0);
        }
        // an infinite end of the interval would send every value to one bound
        assert!((25..75).contains(&above), "{above}");
    }
    #[test]
    fn blx_keeps_a_stepped_variable_on_its_grid() {
        let vars = [Variable::new(0.0, 1.0, Some(0.25)).unwrap()];
        let m = Candidate::new(vec![0.25]);
        let f = Candidate::new(vec![0.75]);
        let opts = Options {
            crossover: Crossover::Blx,
            ..Options::default()
        };
        let mut rng = Rng::new(11);
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..500 {
            let (a, b) = cross_pair(&m, &f, &[], &vars, &opts, 1.0, &mut rng);
            for x in [a[0], b[0]] {
                assert_eq!(x * 4.0, (x * 4.0).round());
                seen.insert((x * 4.0) as i64);
            }
        }
        assert_eq!(seen.into_iter().collect::<Vec<_>>(), [0, 1, 2, 3, 4]);
    }
    #[test]
    fn differential_pair_disabled_copies_both_parents() {
        let vars = [Variable::new(-2.0, 2.0, None).unwrap()];
        let m = Candidate::new(vec![-1.0]);
        let f = Candidate::new(vec![1.0]);
        let opts = Options {
            crossover: Crossover::Differential,
            ..Options::default()
        };
        let (a, b) = cross_pair(&m, &f, &[], &vars, &opts, 0.0, &mut Rng::new(25));
        assert_eq!(a, m.values);
        assert_eq!(b, f.values);
    }
}
