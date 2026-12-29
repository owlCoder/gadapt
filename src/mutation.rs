use crate::adaptive::AdaptiveSteps;
use crate::mating::Offspring;
use crate::model::{
    round_ties_even, GeneCountBound, GeneMutationRate, GeneMutationSelection, Mutation,
    OffspringMutationSelection, Options, PopulationMutationRate, Sampling, Variable,
};
use crate::operator_credit::CreditBook;
use crate::operators::{lerp, sample, sample_order, snap, unit_position};
use crate::rng::Rng;
use crate::{GAError, GeneMutationView, GeneticHooks};

#[derive(Clone, Copy)]
pub(crate) struct ParentDiversity {
    pub structural: f64,
    pub cost: f64,
}

/// factor ρ at a mixing list: with `Some(ρ)` pick a `random` entry
/// with probability ρ and a guided entry otherwise; with `None` the draw
/// stays uniform over the whole list (historical behavior).
fn list_pick<T: Copy + PartialEq>(list: &[T], random: T, share: Option<f64>, rng: &mut Rng) -> T {
    let Some(rho) = share else {
        return list[rng.usize(list.len())];
    };
    let random_count = list.iter().filter(|item| **item == random).count();
    if random_count == 0 || random_count == list.len() {
        list[rng.usize(list.len())]
    } else if rng.bool(rho) {
        list.iter()
            .filter(|item| **item == random)
            .nth(rng.usize(random_count))
            .copied()
            .expect("random_count > 0")
    } else {
        list.iter()
            .filter(|item| **item != random)
            .nth(rng.usize(list.len() - random_count))
            .copied()
            .expect("a guided entry exists")
    }
}

/// factor ρ at the `OffspringMutationSelection::Mixed` step.
/// `None` keeps the historical `rng.usize(3) == 0` draw (share 1/3).
fn mixed_random_branch(options: &Options, rng: &mut Rng) -> bool {
    match options.mixed_random_share {
        Some(rho) => rng.bool(rho),
        None => rng.usize(3) == 0,
    }
}

/// Opt-in: the guided `ColumnarDiversity` outcome of a columnar
/// `Mixed` resolution, replaced by `Random` when `Options::columnar_selection_random`
/// is set. Only the outcome is ablated — every RNG draw of the `Mixed` resolution
/// (branch shares, phase order, per-stage counts) is unchanged.
fn guided_columnar_selection(options: &Options) -> GeneMutationSelection {
    if options.columnar_selection_random {
        GeneMutationSelection::Random
    } else {
        GeneMutationSelection::ColumnarDiversity
    }
}

/// See [`guided_columnar_selection`]; same rule for the `GeneMutationRate::Mixed`
/// policy draw.
fn guided_columnar_rate(options: &Options) -> GeneMutationRate {
    if options.columnar_selection_random {
        GeneMutationRate::Random
    } else {
        GeneMutationRate::ColumnarDiversity
    }
}

/// The two gene-selection stages of `GeneMutationSelection::Mixed`, with
/// factor ρ applied per stage when set.
fn gene_selectors(options: &Options, rng: &mut Rng) -> [GeneMutationSelection; 2] {
    let guided = guided_columnar_selection(options);
    match options.gene_mutation_selection {
        GeneMutationSelection::Mixed => match options.mixed_random_share {
            Some(rho) => [
                if rng.bool(rho) {
                    GeneMutationSelection::Random
                } else {
                    guided
                },
                if rng.bool(rho) {
                    GeneMutationSelection::Random
                } else {
                    guided
                },
            ],
            None => {
                if rng.bool(0.5) {
                    [GeneMutationSelection::Random, guided]
                } else {
                    [guided, GeneMutationSelection::Random]
                }
            }
        },
        selector => [selector, selector],
    }
}

/// Shuffle every run of equal columnar diversity in an already sorted list,
/// so that the position among tied variables does not depend on the order in
/// which they were defined. Without ties no random number is drawn.
fn shuffle_ties(sorted: &mut [usize], columns: &[f64], rng: &mut Rng) {
    let mut start = 0;
    while start < sorted.len() {
        let key = columns[sorted[start]];
        let mut end = start + 1;
        while end < sorted.len() && columns[sorted[end]].total_cmp(&key).is_eq() {
            end += 1;
        }
        for i in start..end - 1 {
            sorted.swap(i, i + rng.usize(end - i));
        }
        start = end;
    }
}

/// Resolve a `GeneMutationRate::Mixed` draw, with factor ρ applied
/// when set (`None` keeps the historical `rng.bool(0.5)` draw, share 1/2).
fn gene_rate_policy(
    configured: GeneMutationRate,
    options: &Options,
    rng: &mut Rng,
) -> GeneMutationRate {
    match configured {
        GeneMutationRate::Mixed => {
            let guided = guided_columnar_rate(options);
            match options.mixed_random_share {
                Some(rho) => {
                    if rng.bool(rho) {
                        GeneMutationRate::Random
                    } else {
                        guided
                    }
                }
                None => {
                    if rng.bool(0.5) {
                        guided
                    } else {
                        GeneMutationRate::Random
                    }
                }
            }
        }
        concrete => concrete,
    }
}

pub(crate) struct MutationContext<'a> {
    pub vars: &'a [Variable],
    pub options: &'a Options,
    pub columns: &'a [f64],
    pub average_column: f64,
    pub cost_diversity: f64,
    pub stalled: usize,
    /// Set only when [`Mutation::AdaptiveStep`] is one of the operators.
    pub adaptive: Option<&'a AdaptiveSteps>,
}

impl MutationContext<'_> {
    pub fn select_offspring(&self, children: &[Offspring], rng: &mut Rng) -> Vec<bool> {
        if children.is_empty() {
            return Vec::new();
        }
        let options = self.options;
        let maximum = options.max_mutated_candidates.unwrap_or_else(|| {
            // Same formula as the Python reference: the quota is bounded
            // by round(pop*pct/100) - immigration - 1,
            // not by the elite count Options::keep_count(). Ties round to
            // even, and the float-to-int cast saturates at 0, so odd
            // population sizes with immigration can yield a quota of 0 —
            // then no offspring is mutated at all (same in Python).
            let requested = round_ties_even(
                options.population_size as f64 * 0.5 * options.population_mutation_fraction,
            );
            let keep = round_ties_even(
                options.population_size as f64 * options.keep_elitism_percentage / 100.0,
            );
            requested.min(keep - options.immigration_number as f64 - 1.0) as usize
        });
        let rate = list_pick(
            &options.population_mutation_rates,
            PopulationMutationRate::Random,
            options.mixed_random_share,
            rng,
        );
        let desired = match rate {
            _ if maximum == 0 => 0,
            PopulationMutationRate::Random => 1 + rng.usize(maximum),
            PopulationMutationRate::Strict => maximum,
            PopulationMutationRate::CostDiversity => {
                round_ties_even(maximum as f64 * (1.0 - self.cost_diversity)) as usize
            }
            PopulationMutationRate::ColumnarDiversity => {
                round_ties_even(maximum as f64 * (1.0 - self.average_column)) as usize
            }
        };
        let selector = options.offspring_mutation_selection;
        let composed = matches!(
            selector,
            OffspringMutationSelection::ParentDiversity | OffspringMutationSelection::Mixed
        );
        if composed && desired == 0 {
            return vec![false; children.len()];
        }
        let same = |child: &Offspring| child.parents.structural <= options.same_parents_tolerance;
        if selector == OffspringMutationSelection::SameParents {
            let mut selected = vec![false; children.len()];
            if desired == 0 {
                return selected;
            }
            let mut order: Vec<_> = (0..children.len())
                .filter(|&i| !children[i].repaired)
                .collect();
            for i in (1..order.len()).rev() {
                order.swap(i, rng.usize(i + 1));
            }
            order.sort_by_key(|&i| !same(&children[i]));
            let quota = if options.must_mutate_for_same_parents {
                desired.max(order.iter().filter(|&&i| same(&children[i])).count())
            } else {
                desired
            };
            for &i in order.iter().take(quota) {
                selected[i] = true;
            }
            return selected;
        }
        let metric = match selector {
            OffspringMutationSelection::Random => None,
            OffspringMutationSelection::Mixed if mixed_random_branch(options, rng) => None,
            OffspringMutationSelection::ParentCostDiversity => Some(false),
            OffspringMutationSelection::ParentStructuralDiversity => Some(true),
            _ => Some(rng.bool(0.5)),
        };
        let mut selected: Vec<_> = children
            .iter()
            .map(|child| {
                !child.repaired
                    && metric.is_some()
                    && options.must_mutate_for_same_parents
                    && same(child)
            })
            .collect();
        let remaining = desired.saturating_sub(selected.iter().filter(|&&picked| picked).count());
        if remaining == 0 {
            return selected;
        }
        let sampling = if metric.is_some() {
            options.offspring_mutation_sampling
        } else {
            Sampling::Random
        };
        let mut eligible = Vec::with_capacity(children.len());
        eligible.extend((0..children.len()).filter(|&i| !children[i].repaired && !selected[i]));
        if let Some(structural) = metric {
            let score = |i: usize| {
                if structural {
                    children[i].parents.structural
                } else {
                    children[i].parents.cost
                }
            };
            eligible.sort_by(|&a, &b| score(a).total_cmp(&score(b)));
        }
        for i in sample_order(eligible.len(), remaining, sampling, rng) {
            selected[eligible[i]] = true;
        }
        selected
    }

    pub fn mutate(
        &self,
        values: &mut [f64],
        repair_limit: Option<usize>,
        rng: &mut Rng,
        mut credit: Option<&mut CreditBook>,
        trace: &mut Vec<(usize, usize)>,
        mut hooks: Option<&mut (dyn GeneticHooks + '_)>,
    ) -> Result<bool, GAError> {
        let options = self.options;
        let mut eligible = Vec::with_capacity(self.vars.len());
        eligible.extend(
            self.vars
                .iter()
                .enumerate()
                .filter_map(|(i, variable)| (variable.min < variable.max).then_some(i)),
        );
        if eligible.is_empty() {
            return Ok(false);
        }
        let maximum = repair_limit
            .or(options.max_mutated_variables)
            .unwrap_or_else(|| {
                round_ties_even(
                    self.vars.len() as f64 * options.decision_variable_mutation_fraction,
                ) as usize
            });
        if options.max_mutated_variables == Some(0) && repair_limit.is_none() {
            return Ok(false);
        }
        let maximum = maximum.clamp(1, eligible.len());
        let focus = options
            .mutation_focus_generations
            .filter(|_| !rng.bool(options.mutation_focus_exploration_probability))
            .map_or(1.0, |period| 0.5_f64.powf(self.stalled as f64 / period));
        let selectors = gene_selectors(options, rng);
        let stages = if options.gene_mutation_selection == GeneMutationSelection::Mixed {
            2
        } else {
            1
        };
        let total = if stages == 2 {
            self.gene_count(maximum, maximum, focus, rng)
        } else {
            usize::MAX
        };
        let mut consumed = 0;
        let operators = options.resolved_mutations();
        let mut custom_mutation = false;
        for selector in &selectors[..stages] {
            if consumed >= total {
                break;
            }
            let limit = if stages == 2 {
                total - consumed
            } else {
                maximum
            };
            let count = self.gene_count(limit, maximum, focus, rng);
            let desired = (1 + rng.usize(count)).min(eligible.len());
            let sampling = if *selector == GeneMutationSelection::ColumnarDiversity {
                eligible.sort_by(|&a, &b| self.columns[a].total_cmp(&self.columns[b]));
                if options.columnar_random_ties {
                    shuffle_ties(&mut eligible, self.columns, rng);
                }
                options.gene_mutation_sampling
            } else if *selector == GeneMutationSelection::StepWidth {
                // shuffled first: variables not stepped yet all have the same width
                for i in (1..eligible.len()).rev() {
                    eligible.swap(i, rng.usize(i + 1));
                }
                if let Some(steps) = self.adaptive {
                    eligible.sort_by(|&a, &b| steps.width(b).total_cmp(&steps.width(a)));
                }
                options.gene_mutation_sampling
            } else {
                Sampling::Random
            };
            let mut selected = sample_order(eligible.len(), desired, sampling, rng);
            for index in &mut selected {
                *index = eligible[*index];
            }
            if let Some(hook) = hooks.as_mut() {
                hook.select_genes(values, self.vars, &mut selected, rng);
                let mut seen = std::collections::HashSet::with_capacity(selected.len());
                if !selected
                    .iter()
                    .all(|&i| self.vars.get(i).is_some_and(|v| v.min < v.max) && seen.insert(i))
                {
                    return Err(GAError::Configuration(
                        "custom gene selector must choose distinct, in-range mutable coordinates"
                            .into(),
                    ));
                }
            }
            consumed += selected.len();
            for i in selected {
                let old = values[i];
                if let Some(value) = hooks.as_mut().and_then(|hook| {
                    hook.mutate_gene(
                        GeneMutationView {
                            index: i,
                            value: old,
                            variable: &self.vars[i],
                            column_diversity: self.columns[i],
                            cost_diversity: self.cost_diversity,
                            stagnant_generations: self.stalled,
                        },
                        rng,
                    )
                }) {
                    values[i] = value;
                    custom_mutation = true;
                    continue;
                }
                let (operator, arm) = if let Some(book) = credit.as_deref_mut() {
                    let (i, operator) = book.choose(rng);
                    (operator, Some(i))
                } else {
                    (
                        choose_operator(operators, focus, options.mixed_random_share, rng),
                        None,
                    )
                };
                values[i] = self.mutate_gene(old, i, operator, rng);
                if let Some(arm) = arm {
                    if let Some(entry) = trace.iter_mut().find(|(index, _)| *index == i) {
                        *entry = (i, arm);
                    } else {
                        trace.push((i, arm));
                    }
                }
            }
        }
        Ok(custom_mutation)
    }

    fn gene_count(&self, maximum: usize, mgmax: usize, focus: f64, rng: &mut Rng) -> usize {
        let options = self.options;
        let configured =
            options
                .gene_mutation_rates
                .as_ref()
                .map_or(options.gene_mutation_rate, |rates| {
                    list_pick(
                        rates,
                        GeneMutationRate::Random,
                        options.mixed_random_share,
                        rng,
                    )
                });
        let policy = gene_rate_policy(configured, options, rng);
        let upper = if policy == GeneMutationRate::ColumnarDiversity {
            match options.gene_count_bound {
                // Uncapped proportional rule: lnmg = max(1, round(gcdcp * mgmax)).
                GeneCountBound::UncappedProportional => {
                    (round_ties_even(self.average_column * mgmax.max(1) as f64) as usize).max(1)
                }
                GeneCountBound::Code => {
                    let dimensions = self.vars.len() as f64;
                    let upper = (round_ties_even(self.average_column * dimensions) as usize)
                        .max(round_ties_even(dimensions / 5.0) as usize)
                        .max(1);
                    if options.strict_mutation_decision_variable_limit {
                        upper.min(maximum.max(1))
                    } else {
                        upper
                    }
                }
            }
        } else {
            maximum.max(1)
        };
        let count = if policy == GeneMutationRate::Strict {
            upper
        } else {
            1 + rng.usize(upper)
        };
        ((count as f64 * focus).ceil() as usize).max(1)
    }

    fn mutate_gene(&self, value: f64, index: usize, operator: Mutation, rng: &mut Rng) -> f64 {
        let variable = &self.vars[index];
        if operator == Mutation::Random {
            // Python accepts a repeated random draw. Retrying would bias
            // the transition distribution against the current grid point.
            return sample(variable, rng);
        }
        if operator == Mutation::ExtremePointed {
            if let Some(n) = variable.grid_len() {
                if !rng.bool(self.columns[index]) {
                    let position = variable.grid_index(value).unwrap();
                    let above = rng.bool(0.5);
                    let (from, to) = if above {
                        (position, n - 1)
                    } else {
                        (0, position)
                    };
                    if from != to {
                        return variable
                            .grid_point(from + rng.usize(to - from + 1))
                            .map_or(value, |point| snap(point, variable));
                    }
                }
            }
            return sample(variable, rng);
        }

        if operator == Mutation::AdaptiveStep {
            let chance = self.options.adaptive_step_random_probability;
            return match self.adaptive {
                Some(steps) => steps.mutate(value, index, variable, chance, rng),
                None => sample(variable, rng),
            };
        }

        let mut next = value;
        for _ in 0..5 {
            next = match operator {
                Mutation::FixedNormal | Mutation::CostDiversityNormal | Mutation::Normal => {
                    let coefficient = if operator == Mutation::CostDiversityNormal {
                        self.cost_diversity
                    } else {
                        self.columns[index]
                    };
                    let options = self.options;
                    let max = options.normal_mutation_max_std_dev;
                    let mut min = options.normal_mutation_min_std_dev;
                    if let Some(period) = options.min_std_dev_decay_generations {
                        min = (min * 0.1_f64.powf(self.stalled as f64 / period)).max(min.min(1e-9));
                        if variable.grid_len().is_some() {
                            min = min.max(variable.step.unwrap() / (variable.max - variable.min));
                        }
                        min = min.min(max);
                    }
                    let std = if operator == Mutation::FixedNormal {
                        0.05
                    } else {
                        min + (max - min) * coefficient
                    };
                    normal_value(value, variable, std, rng)
                }
                Mutation::Random
                | Mutation::Mixed
                | Mutation::ExtremePointed
                | Mutation::AdaptiveStep => {
                    unreachable!("resolved primitive mutation")
                }
            };
            if next != value {
                break;
            }
        }
        next
    }
}

fn choose_operator(
    operators: &[Mutation],
    focus: f64,
    share: Option<f64>,
    rng: &mut Rng,
) -> Mutation {
    if operators.len() == 1 {
        return operators[0];
    }
    if let Some(rho) = share {
        // factor ρ: take the Random operator with probability ρ,
        // otherwise choose among the guided operators only.
        let random_count = operators
            .iter()
            .filter(|op| **op == Mutation::Random)
            .count();
        if random_count == operators.len() {
            return Mutation::Random;
        }
        if random_count > 0 {
            if rng.bool(rho) {
                return Mutation::Random;
            }
            let guided: Vec<Mutation> = operators
                .iter()
                .copied()
                .filter(|op| *op != Mutation::Random)
                .collect();
            return choose_operator(&guided, focus, None, rng);
        }
    }
    if focus == 1.0
        || operators
            .iter()
            .all(|op| matches!(op, Mutation::Random | Mutation::ExtremePointed))
    {
        // A common focus factor cancels in the normalized probabilities.
        // Sampling directly also avoids quantized or zero subnormal weights.
        return operators[rng.usize(operators.len())];
    }
    let weight = |op| {
        if matches!(op, Mutation::Random | Mutation::ExtremePointed) {
            focus
        } else {
            1.0
        }
    };
    let total = operators.iter().copied().map(weight).sum::<f64>();
    let mut ticket = rng.unit() * total;
    for &op in operators {
        ticket -= weight(op);
        if ticket < 0.0 {
            return op;
        }
    }
    operators[operators.len() - 1]
}

fn normal_value(value: f64, variable: &Variable, std: f64, rng: &mut Rng) -> f64 {
    let normalized = unit_position(value, variable);
    let u = (normalized + rng.normal() * std).clamp(0.0, 1.0);
    let raw = lerp(variable.min, variable.max, u);
    let next = snap(raw, variable);
    if next == value {
        if let (Some(index), Some(count)) = (variable.grid_index(next), variable.grid_len()) {
            let above = rng.bool(0.5);
            let neighbor = |i: usize| {
                (i < count)
                    .then(|| variable.grid_point_at_index(i))
                    .filter(|point| (variable.min..=variable.max).contains(point))
            };
            let lower = index.checked_sub(1).and_then(neighbor);
            let upper = neighbor(index + 1);
            return if above {
                upper.or(lower)
            } else {
                lower.or(upper)
            }
            .unwrap_or(next);
        }
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_candidate_count_applies_parent_rank_sampling() {
        let options = Options {
            population_mutation_rates: vec![PopulationMutationRate::Strict],
            max_mutated_candidates: Some(1),
            offspring_mutation_selection: OffspringMutationSelection::ParentCostDiversity,
            offspring_mutation_sampling: Sampling::TopToBottom,
            ..Options::default()
        };
        let context = MutationContext {
            vars: &[],
            options: &options,
            columns: &[],
            average_column: 0.5,
            cost_diversity: 0.5,
            stalled: 0,
            adaptive: None,
        };
        let parents = [
            ParentDiversity {
                structural: 0.1,
                cost: 0.9,
            },
            ParentDiversity {
                structural: 0.9,
                cost: 0.1,
            },
        ];
        assert_eq!(
            context.select_offspring(
                &parents.map(|p| Offspring::new(Vec::new(), p)),
                &mut Rng::new(2)
            ),
            [false, true]
        );
    }

    #[test]
    fn default_mutation_quota_uses_the_python_bound_and_can_be_zero() {
        // The default maximum number of mutated offspring is
        // min(round(pop * 0.5 * fraction), round(pop * keep_pct / 100) - imm - 1)
        // with ties to even — the Python reference's formula, bounded by the
        // elitist count round(pop*pct/100), not by Options::keep_count().
        // pop=5, 50% elitism, 1 immigrant -> quota 0 (mutation silently off);
        // pop=5 without immigration -> 1; pop=6 with 1 immigrant -> 1.
        let selected_count = |pop: usize, immigration: usize| {
            let options = Options {
                population_size: pop,
                immigration_number: immigration,
                population_mutation_rates: vec![PopulationMutationRate::Strict],
                offspring_mutation_selection: OffspringMutationSelection::Random,
                ..Options::default()
            };
            let context = MutationContext {
                vars: &[],
                options: &options,
                columns: &[],
                average_column: 0.5,
                cost_diversity: 0.5,
                stalled: 0,
                adaptive: None,
            };
            let children: Vec<Offspring> = (0..pop)
                .map(|_| {
                    Offspring::new(
                        Vec::new(),
                        ParentDiversity {
                            structural: 0.5,
                            cost: 0.5,
                        },
                    )
                })
                .collect();
            context
                .select_offspring(&children, &mut Rng::new(7))
                .iter()
                .filter(|&&s| s)
                .count()
        };
        assert_eq!(selected_count(5, 1), 0, "quota 0: no offspring mutated");
        assert_eq!(selected_count(5, 0), 1);
        assert_eq!(selected_count(6, 1), 1);
    }

    #[test]
    fn same_parents_come_first_and_all_of_them_with_must_mutate() {
        let select = |quota: usize, must: bool| {
            let options = Options {
                population_mutation_rates: vec![PopulationMutationRate::Strict],
                max_mutated_candidates: Some(quota),
                offspring_mutation_selection: OffspringMutationSelection::SameParents,
                must_mutate_for_same_parents: must,
                same_parents_tolerance: 0.01,
                ..Options::default()
            };
            let context = MutationContext {
                vars: &[],
                options: &options,
                columns: &[],
                average_column: 0.5,
                cost_diversity: 0.5,
                stalled: 0,
                adaptive: None,
            };
            let children = [0.5, 0.0, 0.5, 0.01, 0.02].map(|structural| {
                Offspring::new(
                    Vec::new(),
                    ParentDiversity {
                        structural,
                        cost: 0.5,
                    },
                )
            });
            context.select_offspring(&children, &mut Rng::new(3))
        };
        // children 1 and 3 have parents within the tolerance
        assert_eq!(select(2, false), [false, true, false, true, false]);
        assert_eq!(select(1, true), [false, true, false, true, false]);
        let one = select(1, false);
        assert_eq!(one.iter().filter(|&&s| s).count(), 1);
        assert!(one[1] || one[3]);
        let three = select(3, false);
        assert_eq!(three.iter().filter(|&&s| s).count(), 3);
        assert!(three[1] && three[3]);
        assert_eq!(select(0, true), [false; 5]);
    }

    #[test]
    fn step_width_selection_prefers_the_wide_variables() {
        let options = Options {
            mutation_operators: Some(vec![Mutation::AdaptiveStep]),
            gene_mutation_rate: GeneMutationRate::Strict,
            gene_mutation_selection: GeneMutationSelection::StepWidth,
            gene_mutation_sampling: Sampling::TopToBottom,
            max_mutated_variables: Some(1),
            adaptive_step_random_probability: 0.0,
            ..Options::default()
        };
        let vars = [Variable::new(0.0, 1.0, None).unwrap(); 4];
        let mut steps = AdaptiveSteps::new(4, 0.5);
        // failures narrow every variable but the third
        steps.learn(&[0, 1, 3], &vars, false, 0.2);
        let context = MutationContext {
            vars: &vars,
            options: &options,
            columns: &[0.5; 4],
            average_column: 0.5,
            cost_diversity: 0.5,
            stalled: 0,
            adaptive: Some(&steps),
        };
        let mut rng = Rng::new(11);
        for _ in 0..50 {
            let mut values = [0.5; 4];
            context
                .mutate(&mut values, None, &mut rng, None, &mut Vec::new(), None)
                .unwrap();
            assert_eq!(values[0..2], [0.5, 0.5]);
            assert_eq!(values[3], 0.5);
        }
    }

    #[test]
    fn strict_gene_limit_and_fixed_coordinate_are_respected() {
        let options = Options {
            mutation: Mutation::Random,
            gene_mutation_rate: GeneMutationRate::Strict,
            gene_mutation_selection: GeneMutationSelection::Random,
            max_mutated_variables: Some(2),
            ..Options::default()
        };
        let flexible = Variable::new(0.0, 1.0, None).unwrap();
        let fixed = Variable::new(0.5, 0.5, None).unwrap();
        let context = MutationContext {
            vars: &[flexible, flexible, fixed, flexible],
            options: &options,
            columns: &[0.0; 4],
            average_column: 0.0,
            cost_diversity: 0.0,
            stalled: 0,
            adaptive: None,
        };
        let mut values = [0.5; 4];
        context
            .mutate(
                &mut values,
                None,
                &mut Rng::new(1),
                None,
                &mut Vec::new(),
                None,
            )
            .unwrap();
        assert_eq!(values[2], 0.5);
        assert!((1..=2).contains(&values.iter().filter(|&&x| x != 0.5).count()));
        assert_eq!(context.gene_count(2, 2, 1.0, &mut Rng::new(42)), 2);
    }

    #[test]
    fn duplicate_repair_limit_overrides_the_max_mutated_variables_cap() {
        // Documented behavior (identical in the Python reference, whose repair
        // mutation receives number_of_attempts - MUTATE_AFTER_ATTEMPT as its
        // maximum and ignores number_of_mutation_decision_variables there): the
        // repair path passes its own limit, so max_mutated_variables = Some(1)
        // is not a hard cap for repaired offspring, even with
        // strict_mutation_decision_variable_limit = true.
        let vars = [Variable::new(0.0, 1.0, None).unwrap(); 4];
        let options = Options {
            mutation: Mutation::Random,
            gene_mutation_rate: GeneMutationRate::Strict,
            gene_mutation_selection: GeneMutationSelection::Random,
            max_mutated_variables: Some(1),
            strict_mutation_decision_variable_limit: true,
            ..Options::default()
        };
        let context = MutationContext {
            vars: &vars,
            options: &options,
            columns: &[0.5; 4],
            average_column: 0.5,
            cost_diversity: 0.0,
            stalled: 0,
            adaptive: None,
        };
        let mut book = CreditBook::new(
            crate::model::MutationOperatorPolicy::Uniform,
            64,
            &[Mutation::Random],
        );
        let mut repair_max = 0;
        let mut regular_max = 0;
        for seed in 0..64 {
            let mut values = [0.5; 4];
            let mut trace = Vec::new();
            context
                .mutate(
                    &mut values,
                    Some(3),
                    &mut Rng::new(seed),
                    Some(&mut book),
                    &mut trace,
                    None,
                )
                .unwrap();
            repair_max = repair_max.max(trace.len());
            let mut values = [0.5; 4];
            let mut trace = Vec::new();
            context
                .mutate(
                    &mut values,
                    None,
                    &mut Rng::new(seed),
                    Some(&mut book),
                    &mut trace,
                    None,
                )
                .unwrap();
            regular_max = regular_max.max(trace.len());
        }
        assert_eq!(regular_max, 1, "regular path honours the cap of 1 gene");
        assert!(
            repair_max > 1,
            "repair path may exceed the cap: the repair limit wins"
        );
    }

    #[test]
    fn discrete_normal_nudges_to_valid_adjacent_grid_point() {
        let grid = Variable::new(0.0, 1.0, Some(0.6)).unwrap();
        let mut rng = Rng::new(12);
        assert_eq!(normal_value(0.0, &grid, 0.0, &mut rng), 0.6);
        assert_eq!(normal_value(0.6, &grid, 0.0, &mut rng), 0.0);
    }

    #[test]
    fn random_mutation_accepts_an_unchanged_first_draw_without_spending_more_randomness() {
        let options = Options::default();
        let vars = [Variable::new(0.0, 1.0, Some(0.25)).unwrap()];
        let context = MutationContext {
            vars: &vars,
            options: &options,
            columns: &[0.4],
            average_column: 0.4,
            cost_diversity: 0.2,
            stalled: 0,
            adaptive: None,
        };
        let mut actual = Rng::new(2);
        let mut reference = Rng::new(2);
        assert_eq!(sample(&vars[0], &mut reference), 0.5);
        assert_eq!(
            context.mutate_gene(0.5, 0, Mutation::Random, &mut actual),
            0.5
        );
        assert_eq!(actual.next_u64(), reference.next_u64());
    }

    #[test]
    fn focusing_only_random_operators_preserves_their_relative_weights_even_at_underflow() {
        let operators = [Mutation::Random, Mutation::ExtremePointed];
        for focus in [0.0, f64::from_bits(1), 1e-300, 0.5, 1.0] {
            for seed in 0..32 {
                let mut actual = Rng::new(seed);
                let mut reference = Rng::new(seed);
                assert_eq!(
                    choose_operator(&operators, focus, None, &mut actual),
                    operators[reference.usize(2)]
                );
                assert_eq!(actual.next_u64(), reference.next_u64());
            }
        }
    }
}

#[cfg(test)]
mod composed_population_tests {
    use super::*;

    fn context(options: &Options) -> MutationContext<'_> {
        MutationContext {
            vars: &[],
            options,
            columns: &[],
            average_column: 1.0,
            cost_diversity: 1.0,
            stalled: 0,
            adaptive: None,
        }
    }

    #[test]
    fn composed_zero_rate_stops_before_forced_parent_mutations() {
        let options = Options {
            population_mutation_rates: vec![PopulationMutationRate::CostDiversity],
            offspring_mutation_selection: OffspringMutationSelection::ParentDiversity,
            ..Options::default()
        };
        let same = ParentDiversity {
            structural: 0.0,
            cost: 0.0,
        };
        let children = [Offspring::new(vec![], same), Offspring::new(vec![], same)];
        assert_eq!(
            context(&options).select_offspring(&children, &mut Rng::new(5)),
            [false, false]
        );

        let single = Options {
            offspring_mutation_selection: OffspringMutationSelection::ParentStructuralDiversity,
            ..options.clone()
        };
        assert_eq!(
            context(&single).select_offspring(&children, &mut Rng::new(5)),
            [true, true]
        );

        // An explicit Some(0) cap has the same selector-dependent meaning:
        // a hard 0 for the composed selectors, but the single parent
        // selectors still force-mutate identical-parent offspring.
        let zero_cap = Options {
            max_mutated_candidates: Some(0),
            ..options.clone()
        };
        assert_eq!(
            context(&zero_cap).select_offspring(&children, &mut Rng::new(5)),
            [false, false]
        );
        let zero_cap_single = Options {
            offspring_mutation_selection: OffspringMutationSelection::ParentCostDiversity,
            ..zero_cap
        };
        assert_eq!(
            context(&zero_cap_single).select_offspring(&children, &mut Rng::new(5)),
            [true, true]
        );

        let random = Options {
            offspring_mutation_selection: OffspringMutationSelection::Random,
            ..options
        };
        assert_eq!(
            context(&random).select_offspring(&children, &mut Rng::new(5)),
            [false, false]
        );
    }

    #[test]
    fn repaired_children_are_excluded_from_regular_mutation() {
        let options = Options {
            population_mutation_rates: vec![PopulationMutationRate::Strict],
            max_mutated_candidates: Some(2),
            ..Options::default()
        };
        let parents = ParentDiversity {
            structural: 0.0,
            cost: 0.0,
        };
        let mut repaired = Offspring::new(vec![], parents);
        repaired.repaired = true;
        let children = [repaired, Offspring::new(vec![], parents)];
        assert_eq!(
            context(&options).select_offspring(&children, &mut Rng::new(3)),
            [false, true]
        );
    }
}

#[cfg(test)]
mod v2_option_tests {
    use super::*;

    #[test]
    fn rho_zero_never_picks_random_and_rho_one_always_does() {
        let mut options = Options {
            population_mutation_rates: vec![
                PopulationMutationRate::Random,
                PopulationMutationRate::ColumnarDiversity,
                PopulationMutationRate::CostDiversity,
            ],
            ..Options::default()
        };
        for seed in 0..64 {
            let mut rng = Rng::new(seed);
            options.mixed_random_share = Some(0.0);
            assert!(!mixed_random_branch(&options, &mut rng));
            assert_eq!(
                gene_rate_policy(GeneMutationRate::Mixed, &options, &mut Rng::new(seed)),
                GeneMutationRate::ColumnarDiversity
            );
            assert_eq!(
                gene_selectors(&options, &mut Rng::new(seed)),
                [
                    GeneMutationSelection::ColumnarDiversity,
                    GeneMutationSelection::ColumnarDiversity
                ]
            );
            assert_ne!(
                list_pick(
                    &options.population_mutation_rates,
                    PopulationMutationRate::Random,
                    options.mixed_random_share,
                    &mut Rng::new(seed)
                ),
                PopulationMutationRate::Random
            );
            let ops = [
                Mutation::Random,
                Mutation::Normal,
                Mutation::CostDiversityNormal,
            ];
            assert_ne!(
                choose_operator(&ops, 1.0, options.mixed_random_share, &mut Rng::new(seed)),
                Mutation::Random
            );
            options.mixed_random_share = Some(1.0);
            assert!(mixed_random_branch(&options, &mut Rng::new(seed)));
            assert_eq!(
                gene_rate_policy(GeneMutationRate::Mixed, &options, &mut Rng::new(seed)),
                GeneMutationRate::Random
            );
            assert_eq!(
                gene_selectors(&options, &mut Rng::new(seed)),
                [GeneMutationSelection::Random, GeneMutationSelection::Random]
            );
            assert_eq!(
                list_pick(
                    &options.population_mutation_rates,
                    PopulationMutationRate::Random,
                    options.mixed_random_share,
                    &mut Rng::new(seed)
                ),
                PopulationMutationRate::Random
            );
            assert_eq!(
                choose_operator(&ops, 1.0, options.mixed_random_share, &mut Rng::new(seed)),
                Mutation::Random
            );
        }
    }

    #[test]
    fn rho_none_keeps_the_historical_mixed_shares() {
        let options = Options {
            population_mutation_rates: vec![
                PopulationMutationRate::Random,
                PopulationMutationRate::ColumnarDiversity,
                PopulationMutationRate::CostDiversity,
            ],
            ..Options::default()
        };
        let mut random_branch = 0;
        let mut random_rate = 0;
        for seed in 0..300 {
            random_branch += usize::from(mixed_random_branch(&options, &mut Rng::new(seed)));
            random_rate += usize::from(
                list_pick(
                    &options.population_mutation_rates,
                    PopulationMutationRate::Random,
                    None,
                    &mut Rng::new(seed),
                ) == PopulationMutationRate::Random,
            );
        }
        // Istorijski udeo je 1/3 na oba koraka (usize(3) == 0, uniformna lista).
        assert!((50..=150).contains(&random_branch), "{random_branch}/300");
        assert!((50..=150).contains(&random_rate), "{random_rate}/300");
    }

    fn gene_counts(
        bound: GeneCountBound,
        average_column: f64,
        maximum: usize,
        mgmax: usize,
    ) -> Vec<usize> {
        let vars: Vec<Variable> = (0..20)
            .map(|_| Variable::new(0.0, 1.0, None).unwrap())
            .collect();
        let columns = vec![0.0_f64; 20];
        let options = Options {
            gene_mutation_rate: GeneMutationRate::ColumnarDiversity,
            gene_count_bound: bound,
            ..Options::default()
        };
        let context = MutationContext {
            vars: &vars,
            options: &options,
            columns: &columns,
            average_column,
            cost_diversity: 0.0,
            stalled: 0,
            adaptive: None,
        };
        (0..200)
            .map(|seed| context.gene_count(maximum, mgmax, 1.0, &mut Rng::new(seed)))
            .collect()
    }

    #[test]
    fn uncapped_proportional_bound_is_max_1_round_gcdcp_times_mgmax() {
        // gcdcp = 0, d = 20, mgmax = 12: kod daje max(round(0), round(20/5), 1) = 4,
        // the uncapped proportional rule gives max(1, round(0*12)) = 1.
        let code = gene_counts(GeneCountBound::Code, 0.0, 12, 12);
        assert!(code.iter().all(|&c| (1..=4).contains(&c)));
        assert!(code.contains(&4));
        let proportional = gene_counts(GeneCountBound::UncappedProportional, 0.0, 12, 12);
        assert!(proportional.iter().all(|&c| c == 1));
        // gcdcp = 0.5: code rule round(0.5*20) = 10, uncapped rule round(0.5*12) = 6.
        let code = gene_counts(GeneCountBound::Code, 0.5, 12, 12);
        assert_eq!(code.iter().max(), Some(&10));
        let proportional = gene_counts(GeneCountBound::UncappedProportional, 0.5, 12, 12);
        assert_eq!(proportional.iter().max(), Some(&6));
    }

    #[test]
    fn uncapped_proportional_ignores_the_strict_cap_while_code_applies_it() {
        let vars: Vec<Variable> = (0..20)
            .map(|_| Variable::new(0.0, 1.0, None).unwrap())
            .collect();
        let columns = vec![0.0_f64; 20];
        let run = |bound: GeneCountBound| {
            let options = Options {
                gene_mutation_rate: GeneMutationRate::ColumnarDiversity,
                gene_count_bound: bound,
                strict_mutation_decision_variable_limit: true,
                ..Options::default()
            };
            let context = MutationContext {
                vars: &vars,
                options: &options,
                columns: &columns,
                average_column: 0.5,
                cost_diversity: 0.0,
                stalled: 0,
                adaptive: None,
            };
            (0..200)
                .map(|seed| context.gene_count(3, 12, 1.0, &mut Rng::new(seed)))
                .collect::<Vec<_>>()
        };
        // Code rule: min(10, max(3,1)) = 3. Uncapped rule: round(0.5*12) = 6, no strict cap.
        assert_eq!(run(GeneCountBound::Code).iter().max(), Some(&3));
        assert_eq!(
            run(GeneCountBound::UncappedProportional).iter().max(),
            Some(&6)
        );
    }

    #[test]
    fn columnar_selection_random_ablates_only_the_guided_outcome_keeping_draws() {
        // Opt-in zamenjuje samo vođeni ColumnarDiversity ishod u Mixed
        // razrešenjima; broj i redosled RNG poteza ostaju isti.
        assert!(!Options::default().columnar_selection_random);
        for rho in [None, Some(0.0), Some(0.25), Some(1.0)] {
            let base = Options {
                gene_mutation_selection: GeneMutationSelection::Mixed,
                gene_mutation_rate: GeneMutationRate::Mixed,
                mixed_random_share: rho,
                ..Options::default()
            };
            let mut on = base.clone();
            on.columnar_selection_random = true;
            for seed in 0..64 {
                let mut r_off = Rng::new(seed);
                let mut r_on = Rng::new(seed);
                let off = gene_selectors(&base, &mut r_off);
                let sel = gene_selectors(&on, &mut r_on);
                assert_eq!(
                    r_off.next_u64(),
                    r_on.next_u64(),
                    "rho={rho:?} seed={seed}: isti potezi"
                );
                assert_eq!(
                    sel,
                    [GeneMutationSelection::Random, GeneMutationSelection::Random],
                    "rho={rho:?} seed={seed}"
                );
                if rho.is_none() {
                    // istorijski: jedna nasumična i jedna vođena faza
                    assert!(off.contains(&GeneMutationSelection::Random));
                    assert!(off.contains(&GeneMutationSelection::ColumnarDiversity));
                }
                let mut r_off = Rng::new(seed);
                let mut r_on = Rng::new(seed);
                let _ = gene_rate_policy(GeneMutationRate::Mixed, &base, &mut r_off);
                assert_eq!(
                    gene_rate_policy(GeneMutationRate::Mixed, &on, &mut r_on),
                    GeneMutationRate::Random,
                    "rho={rho:?} seed={seed}"
                );
                assert_eq!(
                    r_off.next_u64(),
                    r_on.next_u64(),
                    "rho={rho:?} seed={seed}: isti potezi (rate)"
                );
            }
        }
    }

    /// How often each variable is picked by one guided gene selection, and
    /// the RNG state after every call.
    fn guided_picks(columns: &[f64], random_ties: bool) -> (Vec<usize>, Vec<u64>) {
        struct Picks(Vec<usize>);
        impl GeneticHooks for Picks {
            fn select_genes(
                &mut self,
                _values: &[f64],
                _variables: &[Variable],
                indices: &mut [usize],
                _rng: &mut Rng,
            ) {
                for &index in indices.iter() {
                    self.0[index] += 1;
                }
            }
        }
        let options = Options {
            gene_mutation_selection: GeneMutationSelection::ColumnarDiversity,
            gene_mutation_rate: GeneMutationRate::Random,
            mutation: Mutation::Random,
            max_mutated_variables: Some(1),
            columnar_random_ties: random_ties,
            ..Options::default()
        };
        let vars: Vec<Variable> = (0..columns.len())
            .map(|_| Variable::new(0.0, 1.0, None).unwrap())
            .collect();
        let context = MutationContext {
            vars: &vars,
            options: &options,
            columns,
            average_column: 0.3,
            cost_diversity: 0.0,
            stalled: 0,
            adaptive: None,
        };
        let mut hook = Picks(vec![0; columns.len()]);
        let states = (0..4000)
            .map(|seed| {
                let mut values = vec![0.5_f64; columns.len()];
                let mut rng = Rng::new(seed);
                context
                    .mutate(
                        &mut values,
                        None,
                        &mut rng,
                        None,
                        &mut Vec::new(),
                        Some(&mut hook),
                    )
                    .unwrap();
                rng.next_u64()
            })
            .collect();
        (hook.0, states)
    }

    #[test]
    fn columnar_random_ties_removes_the_definition_order_preference() {
        assert!(!Options::default().columnar_random_ties);
        // All ten tied: rank sampling by order of definition gives the first
        // variable ten times the weight of the last one (727 against 73).
        let (by_order, _) = guided_picks(&[0.0; 10], false);
        assert!(by_order[0] > 5 * by_order[9], "{by_order:?}");
        let (shuffled, _) = guided_picks(&[0.0; 10], true);
        assert!(
            shuffled.iter().all(|&n| (320..=480).contains(&n)),
            "{shuffled:?}"
        );
        // Two groups of ties: the less diverse group stays preferred as a
        // whole, and no variable is favored inside its group.
        let columns = [0.9, 0.9, 0.9, 0.9, 0.9, 0.1, 0.1, 0.1, 0.1, 0.1];
        let (groups, _) = guided_picks(&columns, true);
        assert!(
            groups[..5].iter().all(|&n| (150..=290).contains(&n)),
            "{groups:?}"
        );
        assert!(
            groups[5..].iter().all(|&n| (500..=660).contains(&n)),
            "{groups:?}"
        );
    }

    #[test]
    fn columnar_random_ties_changes_nothing_without_ties() {
        let columns = [0.7, 0.2, 0.9, 0.4, 0.1, 0.8, 0.3, 0.6, 0.5, 0.0];
        assert_eq!(guided_picks(&columns, false), guided_picks(&columns, true));
    }

    #[test]
    fn columnar_selection_random_preserves_the_two_phase_mixed_protocol() {
        // Sa uključenim opt-in-om Mixed selekcija zadržava protokol dve
        // faze sa deljenom kvotom — broj faza, dužine faza i potrošnja RNG-a
        // su identični kao bez opt-in-a (isti semen); enum Random (staro C=0)
        // uvek kolabira na jednu fazu.
        struct PhaseCounter {
            phases: Vec<usize>,
        }
        impl GeneticHooks for PhaseCounter {
            fn select_genes(
                &mut self,
                _values: &[f64],
                _variables: &[Variable],
                indices: &mut [usize],
                _rng: &mut Rng,
            ) {
                self.phases.push(indices.len());
            }
        }
        let run = |flag: bool, selection: GeneMutationSelection, seed: u64| {
            let options = Options {
                gene_mutation_selection: selection,
                // konkretna (ne-Mixed) politika broja: broj poteza nezavisan od flaga
                gene_mutation_rate: GeneMutationRate::Random,
                // isto uzorkovanje u svakoj fazi: isti potezi nezavisno od selektora
                gene_mutation_sampling: Sampling::Random,
                mutation: Mutation::Random,
                max_mutated_variables: Some(12),
                columnar_selection_random: flag,
                ..Options::default()
            };
            let vars: Vec<Variable> = (0..20)
                .map(|_| Variable::new(0.0, 1.0, None).unwrap())
                .collect();
            let columns = vec![0.3_f64; 20];
            let context = MutationContext {
                vars: &vars,
                options: &options,
                columns: &columns,
                average_column: 0.3,
                cost_diversity: 0.0,
                stalled: 0,
                adaptive: None,
            };
            let mut hook = PhaseCounter { phases: Vec::new() };
            let mut values = vec![0.5_f64; 20];
            let mut rng = Rng::new(seed);
            context
                .mutate(
                    &mut values,
                    None,
                    &mut rng,
                    None,
                    &mut Vec::new(),
                    Some(&mut hook),
                )
                .unwrap();
            (hook.phases, rng.next_u64())
        };
        let mut two_phase = 0usize;
        for seed in 0..256 {
            let (off, r_off) = run(false, GeneMutationSelection::Mixed, seed);
            let (on, r_on) = run(true, GeneMutationSelection::Mixed, seed);
            assert_eq!(
                off, on,
                "seed={seed}: struktura faza identična sa opt-in-om"
            );
            assert_eq!(
                r_off, r_on,
                "seed={seed}: ista potrošnja RNG-a sa opt-in-om"
            );
            if off.len() == 2 {
                two_phase += 1;
            }
            let (single, _) = run(false, GeneMutationSelection::Random, seed);
            assert_eq!(
                single.len(),
                1,
                "seed={seed}: enum Random uvek kolabira na jednu fazu (staro C=0)"
            );
        }
        assert!(
            two_phase > 0,
            "Mixed mora koristiti dve faze bar ponekad (opt-in čuva strukturu)"
        );
    }
}
