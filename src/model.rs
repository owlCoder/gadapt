use std::fmt::{self, Write};

/// Decimal rounding used by the nominal discrete grid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GridPrecision {
    /// Infer precision from the step, preserving the native default contract.
    #[default]
    Step,
    /// Round to an explicit number of decimal places, from 0 through 324.
    DecimalPlaces(u16),
}

/// One decision variable: a bounded interval with an optional discrete step
/// and a nominal-grid rounding policy.
///
/// # Examples
///
/// ```
/// use gadapt::Variable;
/// // Continuous variable.
/// let x = Variable::new(-5.0, 5.0, None).unwrap();
/// assert_eq!(x.grid_len(), None);
/// assert!(x.contains(3.25));
///
/// // Discrete (stepped) variable, as used for ORPD-style control grids: the
/// // effective domain is the nominal grid `min + i * step`.
/// let tap = Variable::new(0.9, 1.1, Some(0.01)).unwrap();
/// assert_eq!(tap.grid_len(), Some(21));
/// assert_eq!(tap.grid_point(2), Some(0.92));
/// assert!(tap.contains(1.0));
/// assert!(!tap.contains(0.905));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Variable {
    /// Lower bound (inclusive); must be finite.
    pub min: f64,
    /// Upper bound (inclusive); must be finite with `min <= max`.
    pub max: f64,
    /// Discrete step, or `None` for a continuous variable. When set, the
    /// effective domain is the nominal grid `min + i * step` clipped to `max`;
    /// grids with more than 1e9 intervals are treated as continuous.
    pub step: Option<f64>,
    /// Rounding policy of the nominal grid; see [`GridPrecision`].
    pub precision: GridPrecision,
}
impl Variable {
    /// Construct a variable on `[min, max]` with an optional discrete `step`
    /// and the default [`GridPrecision::Step`] rounding.
    ///
    /// # Errors
    /// Returns [`GAError::Configuration`] unless the bounds are finite with
    /// `min <= max` and the step (when given) is finite, positive, fits within
    /// the bounds, and leaves at least one grid point in the domain.
    pub fn new(min: f64, max: f64, step: Option<f64>) -> Result<Self, GAError> {
        Self::new_with_precision(min, max, step, GridPrecision::Step)
    }

    /// Construct a grid with explicit decimal precision. For example, a step
    /// of 1.0 with DecimalPlaces(1) preserves Python's float-step precision.
    pub fn new_with_precision(
        min: f64,
        max: f64,
        step: Option<f64>,
        precision: GridPrecision,
    ) -> Result<Self, GAError> {
        let variable = Self {
            min,
            max,
            step,
            precision,
        };
        variable.validate()?;
        Ok(variable)
    }

    pub(crate) fn validate(&self) -> Result<(), GAError> {
        if !self.min.is_finite() || !self.max.is_finite() || self.min > self.max {
            return Err(GAError::Configuration(
                "variable bounds must be finite and min <= max".into(),
            ));
        }
        if self
            .step
            .is_some_and(|s| !s.is_finite() || s <= 0.0 || self.min + s > self.max)
        {
            return Err(GAError::Configuration(
                "step must be finite, positive, and fit within the bounds".into(),
            ));
        }
        if !self.precision_valid() {
            return Err(GAError::Configuration(
                "explicit grid precision requires 0..=324 decimal places and an effective discrete grid".into(),
            ));
        }
        if self
            .grid_len()
            .is_some_and(|count| self.valid_grid_range(count).is_none())
        {
            return Err(GAError::Configuration(
                "step rounding leaves no point within the declared bounds".into(),
            ));
        }
        Ok(())
    }

    /// Number of points in the effective discrete grid. Grids with over 1e9
    /// intervals are treated as continuous, as in Python.
    pub fn grid_len(&self) -> Option<usize> {
        let ratio = (self.max - self.min) / self.step?;
        if !ratio.is_finite() || !(0.0..=1e9).contains(&ratio) {
            return None;
        }
        let nearest = round_ties_even(ratio);
        let last = if (ratio - nearest).abs() <= 1e-9_f64.max(nearest.max(ratio) * 1e-9) {
            nearest
        } else {
            ratio.floor()
        };
        Some(last as usize + 1)
    }

    /// The rounded i-th nominal grid point. Use contains to check the domain.
    pub fn grid_point(&self, index: usize) -> Option<f64> {
        if !self.precision_valid() {
            return None;
        }
        (index < self.grid_len()?).then(|| self.grid_point_at_index(index))
    }

    /// For callers that already checked the index against grid_len.
    pub(crate) fn grid_point_at_index(&self, index: usize) -> f64 {
        let step = self.step.expect("checked discrete index");
        let raw = (self.min + index as f64 * step).min(self.max);
        if (raw.fract() == 0.0 && step >= 1.0)
            || (self.precision == GridPrecision::Step
                && (1e-4..1.0).contains(&step)
                && step.to_bits() & ((1 << 52) - 1) == 0
                && raw % step == 0.0)
        {
            return raw;
        }
        // A binary64 formatted with up to 324 decimal places needs at most
        // 635 bytes, including the leading sign and decimal point.
        let mut text = DecimalBuffer {
            bytes: [0; 640],
            len: 0,
        };
        let decimals = match self.precision {
            GridPrecision::DecimalPlaces(places) => usize::from(places),
            GridPrecision::Step => {
                if step < 1e-4 {
                    write!(text, "{step:e}").expect("binary64 exponent fits");
                } else {
                    write!(text, "{step}").expect("binary64 step fits");
                }
                let description = text.as_str();
                if let Some((_, exponent)) = description.split_once("e-") {
                    exponent.parse().expect("negative binary64 exponent")
                } else {
                    description
                        .split_once('.')
                        .map_or(0, |(_, fraction)| fraction.len())
                }
            }
        };
        if let Some(rounded) = guarded_decimal_round(raw, decimals) {
            return rounded;
        }
        // Decimal formatting rounds the input directly, including halfway
        // cases, without the extra rounding from multiplying by 10^decimals.
        text.len = 0;
        write!(text, "{raw:.decimals$}").expect("rounded binary64 fits");
        text.as_str()
            .parse()
            .expect("binary64 formatting is numeric")
    }

    pub(crate) fn grid_index(&self, x: f64) -> Option<usize> {
        let count = self.grid_len()?;
        let index = round_ties_even((x - self.min) / self.step?);
        Some(index.clamp(0.0, (count - 1) as f64) as usize)
    }

    pub(crate) fn valid_grid_range(&self, count: usize) -> Option<std::ops::RangeInclusive<usize>> {
        let first = if self.grid_point_at_index(0) < self.min {
            self.first_grid_index(count, |point| point >= self.min)
        } else {
            0
        };
        let after_last = if self.grid_point_at_index(count - 1) > self.max {
            self.first_grid_index(count, |point| point > self.max)
        } else {
            count
        };
        (first < after_last).then(|| first..=after_last - 1)
    }

    fn first_grid_index(&self, count: usize, predicate: impl Fn(f64) -> bool) -> usize {
        let (mut left, mut right) = (0, count);
        while left < right {
            let middle = left + (right - left) / 2;
            if predicate(self.grid_point_at_index(middle)) {
                right = middle;
            } else {
                left = middle + 1;
            }
        }
        left
    }

    /// Check whether `x` belongs to the effective domain: within `[min, max]`
    /// and, for a discrete variable, equal to a rounded nominal grid point.
    /// Non-finite `x` is never contained.
    pub fn contains(&self, x: f64) -> bool {
        if !self.precision_valid() || !x.is_finite() || x < self.min || x > self.max {
            return false;
        }
        let Some(index) = self.grid_index(x) else {
            return true;
        };
        if self.grid_point_at_index(index) == x {
            return true;
        }
        // Rounding a point near a half-step can make the inverse index
        // ambiguous. Membership is defined by the rounded forward mesh.
        let count = self.grid_len().expect("discrete grid");
        let actual_index = self.first_grid_index(count, |point| point >= x);
        actual_index < count && self.grid_point_at_index(actual_index) == x
    }

    fn precision_valid(&self) -> bool {
        match self.precision {
            GridPrecision::Step => true,
            GridPrecision::DecimalPlaces(places) => places <= 324 && self.grid_len().is_some(),
        }
    }
}

pub(crate) fn validate_operator_genome(values: &[f64], vars: &[Variable]) -> Result<(), GAError> {
    if values.len() != vars.len() {
        return Err(GAError::Configuration(
            "custom operator returned wrong genome length".into(),
        ));
    }
    if let Some(index) = values
        .iter()
        .zip(vars)
        .position(|(&value, var)| !var.contains(value))
    {
        return Err(GAError::Configuration(format!(
            "custom operator returned a value outside decision-variable domain at index {index}"
        )));
    }
    Ok(())
}

struct DecimalBuffer {
    bytes: [u8; 640],
    len: usize,
}

impl DecimalBuffer {
    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len]).expect("ASCII decimal")
    }
}

impl fmt::Write for DecimalBuffer {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let end = self.len + value.len();
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(value.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// Avoid formatting only when multiplication cannot move the value across a
/// decimal halfway boundary. The scale and rounded integer are exactly
/// representable; their division rounds the exact decimal rational to binary64.
fn guarded_decimal_round(value: f64, decimals: usize) -> Option<f64> {
    const POWERS: [f64; 16] = [
        1.0,
        10.0,
        100.0,
        1_000.0,
        10_000.0,
        100_000.0,
        1_000_000.0,
        10_000_000.0,
        100_000_000.0,
        1_000_000_000.0,
        10_000_000_000.0,
        100_000_000_000.0,
        1_000_000_000_000.0,
        10_000_000_000_000.0,
        100_000_000_000_000.0,
        1_000_000_000_000_000.0,
    ];
    let scale = *POWERS.get(decimals)?;
    let scaled = value * scale;
    if scaled.abs() >= 4_503_599_627_370_496.0 || !scaled.is_finite() {
        return None;
    }
    let integer = scaled.round();
    // One relative epsilon conservatively exceeds multiplication's half-ULP
    // error. Retain a positive bound even when that product underflows.
    let error = (scaled.abs() * f64::EPSILON).max(f64::from_bits(1));
    if 0.5 - (scaled - integer).abs() <= error {
        return None;
    }
    Some(integer / scale)
}

// f64::round_ties_even was stabilized after this crate's minimum Rust version.
/// Arithmetic mean of finite samples that stays finite: the plain sum can overflow to
/// `+-inf` (two samples of `f64::MAX`), so a non-finite sum falls back to a running
/// mean that scales each sample before adding it. Returns `NaN` for no samples.
pub(crate) fn finite_mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    let n = values.len() as f64;
    let sum: f64 = values.iter().sum();
    if sum.is_finite() {
        return sum / n;
    }
    values.iter().map(|v| v / n).sum()
}

/// Median of finite samples: the middle value, or the midpoint of the two middle values
/// (computed by [`finite_mean`], so it cannot overflow). Returns `NaN` for no samples.
pub(crate) fn finite_median(values: &[f64]) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        finite_mean(&sorted[mid - 1..=mid])
    }
}

/// Mean measured violation of re-evaluation samples. A positive violation is never
/// averaged down to zero: when the mean underflows but a sample was positive, the
/// smallest positive `f64` is returned so the winner stays infeasible.
pub(crate) fn mean_violation(values: &[f64]) -> f64 {
    let mean = finite_mean(values);
    if (mean <= 0.0 || mean.is_nan()) && values.iter().any(|v| *v > 0.0) {
        f64::from_bits(1)
    } else {
        mean
    }
}

pub(crate) fn round_ties_even(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor == 0.5 {
        // Exact tie: pick the even neighbor. `floor + 1` also handles
        // negative halves, where `f64::round` would go away from zero
        // (-0.5 -> -1, -2.5 -> -3 instead of -0.0, -2.0).
        let even = if floor % 2.0 == 0.0 {
            floor
        } else {
            floor + 1.0
        };
        even.copysign(value)
    } else {
        value.round()
    }
}

/// Numeric ordering preserves ties between signed zeros, as Python does.
/// Retain total ordering for all other values, including defensive NaNs.
pub(crate) fn numeric_cmp(a: f64, b: f64) -> std::cmp::Ordering {
    if a == b {
        std::cmp::Ordering::Equal
    } else {
        a.total_cmp(&b)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
/// Objective value returned by the callback: a scalar to minimize, or a
/// constrained objective plus a nonnegative aggregate violation (zero exactly
/// when the candidate is feasible).
///
/// # Examples
///
/// ```
/// use gadapt::Fitness;
/// assert_eq!(Fitness::Scalar(2.0).pair(), (2.0, 0.0));
/// let f = Fitness::Constrained {
///     objective: 1.5,
///     violation: 0.25,
/// };
/// assert_eq!(f.pair(), (1.5, 0.25));
/// assert_eq!(Fitness::from(3.0), Fitness::Scalar(3.0));
/// ```
pub enum Fitness {
    /// Plain scalar objective.
    Scalar(f64),
    /// Objective with a constraint violation, combined according to the
    /// configured [`ConstraintMethod`].
    Constrained {
        /// Objective value to minimize, in the objective's own units; must be
        /// finite with `|objective| <= 1e150` (anything else makes the
        /// evaluation invalid, though still charged to the budget).
        objective: f64,
        /// Aggregate constraint violation; must be finite with
        /// `0.0 <= violation <= 1e150` (a negative, non-finite or larger value
        /// makes the evaluation invalid, though still charged to the budget),
        /// and is `0.0` exactly when the candidate is feasible.
        violation: f64,
    },
}
impl Fitness {
    /// Collapse to an `(objective, violation)` pair; a scalar fitness has
    /// violation `0.0`.
    pub fn pair(self) -> (f64, f64) {
        match self {
            Self::Scalar(x) => (x, 0.0),
            Self::Constrained {
                objective,
                violation,
            } => (objective, violation),
        }
    }
}
impl From<f64> for Fitness {
    fn from(value: f64) -> Self {
        Self::Scalar(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// How crossover parents are drawn from the ranked population.
pub enum ParentSelection {
    /// Linear-rank weighted (roulette) sampling without replacement, favoring
    /// better candidates; see [`Sampling::Roulette`].
    Roulette,
    /// Zero selects an automatic group size; explicit sizes must be >= 2.
    /// A valid group may shrink when the available runtime pool is smaller.
    Tournament(usize),
    /// Uniformly random draw without replacement.
    Random,
    /// The best candidates first, in strict best-to-worst order.
    TopToBottom,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// How indices are drawn from a best-to-worst ranked list (offspring mutation
/// sampling and gene mutation sampling).
pub enum Sampling {
    /// Linear-rank weighted (roulette) sampling without replacement, favoring
    /// the best-ranked entries.
    Roulette,
    /// Zero selects an automatic group size; explicit sizes must be >= 2.
    /// A valid group may shrink when the available runtime pool is smaller.
    Tournament(usize),
    /// Uniformly random draw without replacement.
    Random,
    /// The first entries in best-to-worst order (deterministic).
    TopToBottom,
}
impl From<ParentSelection> for Sampling {
    fn from(selection: ParentSelection) -> Self {
        match selection {
            ParentSelection::Roulette => Self::Roulette,
            ParentSelection::Tournament(size) => Self::Tournament(size),
            ParentSelection::Random => Self::Random,
            ParentSelection::TopToBottom => Self::TopToBottom,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Crossover (recombination) operator producing one offspring from the parents.
pub enum Crossover {
    /// Blend the parents' values per gene.
    Blending,
    /// Pick each gene from one of the parents with a uniform per-gene draw.
    Uniform,
    /// Differential recombination using a third (difference) parent.
    Differential,
    /// BLX-alpha (Eshelman and Schaffer 1993): each child value is drawn
    /// uniformly, and independently of the other child's, from the interval of
    /// the two parental values extended by
    /// [`Options::crossover_blx_alpha`] times their distance on both sides,
    /// then clamped to the bounds (and put on the grid of a stepped variable).
    /// Unlike [`Crossover::Blending`], it can leave the interval of the parents.
    Blx,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// How the per-pair crossover probability is chosen among the fixed configured
/// value (`crossover_probability`), the cost-diversity-adapted value, and the
/// columnar-diversity-adapted value (both clamped to
/// `[crossover_min_probability, crossover_max_probability]`).
pub enum CrossoverProbabilityPolicy {
    /// Always the fixed configured `crossover_probability`.
    Fixed,
    /// Always the cost-diversity-adapted probability.
    CostDiversity,
    /// Always the columnar-diversity-adapted probability.
    ColumnarDiversity,
    /// Randomly the cost-diversity- or columnar-diversity-adapted probability.
    Mixed,
    /// Randomly the fixed or the cost-diversity-adapted probability.
    FixedAndCostDiversity,
    /// Randomly the fixed or the columnar-diversity-adapted probability.
    FixedAndColumnarDiversity,
    /// Randomly any of the three probabilities.
    All,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Primitive mutation operator applied to one gene of an offspring.
pub enum Mutation {
    /// Resample the gene uniformly over its domain.
    Random,
    /// Add a normal perturbation whose standard deviation adapts to the
    /// gene's diversity (bounded by `normal_mutation_min_std_dev` and
    /// `normal_mutation_max_std_dev`).
    Normal,
    /// Randomly resolve to [`Mutation::Random`] or [`Mutation::Normal`]; the
    /// default operator composition is `[Random, Normal]`.
    Mixed,
    /// Normal perturbation with a fixed standard deviation.
    FixedNormal,
    /// Normal perturbation scaled by the cost diversity of the gene.
    CostDiversityNormal,
    /// Move the gene toward an extreme point of its domain.
    ExtremePointed,
    /// Add a normal step whose width is learned for every variable from the
    /// children it was used in: it grows when a child is better than its better
    /// parent and shrinks otherwise (a success rule with a target of one in
    /// five, see [`Options::adaptive_step_min_success_rate`]). With
    /// [`Options::adaptive_step_random_probability`] the value is instead drawn
    /// anywhere in the range. The widths start at
    /// [`Options::normal_mutation_max_std_dev`] and never exceed it.
    AdaptiveStep,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Policy for how many offspring of a generation undergo population mutation.
pub enum PopulationMutationRate {
    /// A random count in `1..=the effective maximum` — `max_mutated_candidates` when
    /// set, otherwise the default quota
    /// `min(round(population_size * 0.5 * population_mutation_fraction), round(population_size * keep_elitism_percentage / 100) - immigration_number - 1)`
    /// (see [`Options::max_mutated_candidates`]; the same quota formula as the
    /// Python reference), not `population_size`.
    Random,
    /// Exactly the effective maximum (the same quota formula as `Random` when
    /// `max_mutated_candidates` is `None`) — not the raw
    /// `population_mutation_fraction` of the population.
    Strict,
    /// A count driven by the population's cost diversity.
    CostDiversity,
    /// A count driven by the columnar diversity.
    ColumnarDiversity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Which offspring are selected for population mutation. For the parent-based
/// variants the ranking key is the distance *between the two parents* (see
/// [`CandidateView::parent_distance`](crate::CandidateView::parent_distance));
/// selection prefers the smallest key, i.e. offspring whose parents are
/// nearest, not farthest.
pub enum OffspringMutationSelection {
    /// Uniformly at random.
    Random,
    /// Those whose two parents are closest in value space.
    ParentStructuralDiversity,
    /// Those whose two parents are closest in cost space.
    ParentCostDiversity,
    /// Those closest in either space (randomly per offspring).
    ParentDiversity,
    /// Randomly structural- or cost-diversity-based per offspring.
    Mixed,
    /// Those whose two parents are the same (at most
    /// [`Options::same_parents_tolerance`] apart in value space) first, in
    /// random order; the rest at random from the others. With
    /// [`Options::must_mutate_for_same_parents`] all of the first group are
    /// selected, even above the quota.
    SameParents,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Policy for how many genes of one offspring are mutated.
pub enum GeneMutationRate {
    /// A random count in `1..=the effective maximum` (`max_mutated_variables` when
    /// set, otherwise `round(d * decision_variable_mutation_fraction)`).
    Random,
    /// Not an exact fraction: the effective maximum is determined first (as under
    /// `Random`) and the final count is then drawn uniformly in `1..=that maximum` —
    /// the same two-step draw as the Python reference (the rate determinator
    /// returns the maximum, the selector then draws a uniform count in
    /// `1..=maximum`).
    Strict,
    /// A count driven by the columnar diversity of the genes.
    ColumnarDiversity,
    /// Randomly strict or columnar-diversity-based.
    Mixed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Which genes of one offspring are selected for mutation.
pub enum GeneMutationSelection {
    /// Uniformly at random among the genes with a range.
    Random,
    /// The genes with the **smallest** columnar-diversity coefficient (the least
    /// diverse columns) are ranked first and favored by the sampling — the same
    /// direction as the Python reference, where the roulette wheel gives the
    /// smallest sort key the highest selection probability).
    ColumnarDiversity,
    /// Randomly random or columnar-diversity-based.
    Mixed,
    /// By the step width that [`Mutation::AdaptiveStep`] has learned for each
    /// variable: wide widths, where the steps keep succeeding, are preferred
    /// (sampled with [`Options::gene_mutation_sampling`]).
    StepWidth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// How the mutation operator is chosen per offspring when several operators are
/// configured (`mutation_operators`).
pub enum MutationOperatorPolicy {
    /// Historical behavior: no credit-based selection (requires
    /// `mutation_operator_credit == Objective` and offspring assignment).
    Legacy,
    /// Uniformly at random over the configured operators.
    Uniform,
    /// UCB-style bandit over the per-operator credit window.
    Ucb,
    /// UCB-style bandit over the verified successes per paid physical call;
    /// requires `MutationCredit::CensoredVerifiedPerCost`.
    UcbTrueCallRate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Reward signal attributed to a mutation operator.
pub enum MutationCredit {
    /// Objective improvement of the offspring.
    Objective,
    /// Feasibility improvement (requires a configured `constraint_handling`).
    Feasibility,
    /// Scenario feasibility (requires a scenario objective in full mode).
    ScenarioFeasibility,
    /// Censored verified successes per paid physical call (scenario objective).
    CensoredVerifiedPerCost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Which evaluations receive the mutation credit.
pub enum MutationCreditAssignment {
    /// Credit the offspring's own evaluation (default).
    Offspring,
    /// Credit a paired baseline evaluation; requires an independent physical
    /// evaluation counter, a one-gene mutation limit (enforced as
    /// `max_mutated_variables = Some(1)`), and uniqueness retries disabled:
    /// `ensure_unique_individuals = false` must hold *after*
    /// [`Options::auto_unique_for_discrete`] is applied, so a fully discrete
    /// problem additionally needs `auto_unique_for_discrete = false` —
    /// otherwise `execute()` fails with [`GAError::Configuration`] before the
    /// first objective call. The Python reference has the same requirements:
    /// it rejects `mutation_credit_assignment="paired"` unless
    /// `ensure_unique_individuals=False` is passed explicitly (its default
    /// `None` auto-enables uniqueness for all-discrete variables).
    Paired,
}
#[derive(Clone, Debug)]
/// Credit statistics of one mutation operator, reported in
/// [`RunResult::operator_credit_summary`]. `selections`, `observations`,
/// `rewarded` and `withheld` are **lifetime counters** over the whole run
/// (never decremented); only `recent_mean_reward` is windowed — it is the mean
/// of the reward deque holding the last `Options::mutation_credit_window`
/// rewards (one entry per mutated gene, not per selection, so `observations`
/// can exceed the window size).
pub struct OperatorCreditSummary {
    /// The operator.
    pub operator: Mutation,
    /// How often the operator was selected (lifetime counter).
    pub selections: usize,
    /// Credit observations recorded (lifetime counter; one per mutated gene with
    /// a reward entry, so it can exceed the window size).
    pub observations: usize,
    /// Observations with a positive reward (lifetime counter).
    pub rewarded: usize,
    /// Observations whose reward was withheld, e.g. censored (lifetime counter).
    pub withheld: usize,
    /// Mean reward over the last `Options::mutation_credit_window` entries.
    pub recent_mean_reward: f64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Optional compensatory mutation mode (`Options::compensatory_mutation`):
/// re-evaluate mutated offspring against a compensated baseline.
pub enum CompensatoryMode {
    /// Compensate only when the baseline gate fires.
    Gated,
    /// Always compensate.
    Ungated,
    /// Compensate with a permuted baseline: the compensated coordinate is a
    /// uniformly random free coordinate, while the slope is the
    /// strongest-partner regression slope of the mutated coordinate (all other
    /// modes apply the slope to the strongest partner itself).
    Permuted,
    /// Compensate with a resampled baseline.
    Resample,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Diversity metric used by the cost- and columnar-diversity guided operators.
pub enum DiversityMetric {
    /// Mean adjacent log-gap of the ranked values (default); for columnar
    /// diversity this is the sample standard deviation in log-space.
    ///
    /// For cost diversity, a zero first-generation baseline (all costs equal)
    /// keeps the coefficient at 0 for the rest of the run — the same rule as
    /// the Python reference's `log_relative` metric. [`DiversityMetric::LogStd`]
    /// and [`DiversityMetric::AffineInvariant`] instead recover to 1.0 when a
    /// positive spread appears after a degenerate first generation.
    LogRelative,
    /// Linear (absolute) differences. Code-identical to
    /// [`DiversityMetric::AffineInvariant`] in both the cost and the columnar
    /// path (span-normalized differences / half-range ratio) — there is no
    /// separate absolute-difference metric in the code; kept for configuration
    /// compatibility. Selecting `Linear` therefore gives the fractional
    /// (affine-invariant) metric, not absolute differences.
    Linear,
    /// Affine-invariant normalized differences.
    AffineInvariant,
    /// Opt-in: for cost diversity, the sample standard
    /// deviation of the log-transformed costs instead of the mean adjacent
    /// log-gap. For columnar diversity it is identical to `LogRelative`,
    /// which already uses the sample standard deviation in log-space.
    LogStd,
}
/// Opt-in rule for the upper bound of the columnar-diversity gene count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeneCountBound {
    /// Code rule: `max(round(gcdcp*d), round(d/5), 1)`; the configured
    /// maximum applies only with `strict_mutation_decision_variable_limit`.
    Code,
    /// Proportional rule without the strict cap: `max(1, round(gcdcp*mgmax))`
    /// with `mgmax` the configured maximum number of mutated genes.
    UncappedProportional,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// When the run stops (in addition to the evaluation budget, timeout, exit
/// callback, and a finite `number_of_generations`).
///
/// # Examples
///
/// ```
/// use gadapt::{ExitCriterion, GA, Termination};
/// let mut ga = GA::new(|xs: &[f64]| (xs[0] - 1.0).powi(2));
/// ga.add(-5.0, 5.0, None).unwrap();
/// // Stop exactly when the evaluation budget is used up.
/// ga.options.exit_criterion = ExitCriterion::Evaluations;
/// ga.options.max_evaluations = Some(500);
/// let result = ga.execute().unwrap();
/// assert_eq!(result.termination_reason, Termination::EvaluationBudget);
/// assert!(result.objective_evaluations <= 500);
/// ```
pub enum ExitCriterion {
    /// Stop when the average cost of the population reaches `requested_cost`.
    AverageCost,
    /// Stop when the best cost of the population reaches `requested_cost`.
    MinimumCost,
    /// Stop at the requested objective for a verified feasible candidate.
    RequestedCost,
    /// Stop at the requested scalar selection cost, as in Python.
    RequestedRankingCost,
    /// Stop after `number_of_generations` generations (default 200 when unset).
    Generations,
    /// Stop when the evaluation budget (`max_evaluations`) is used up, as in upstream
    /// `exit_check="evaluations"`. Requires `max_evaluations` to be set; the exit then
    /// happens only on the budget, timeout, or exit callback (a finite
    /// `number_of_generations` remains an additional upper limit).
    ///
    /// With [`Options::cache_evaluations`] enabled, cache hits are not charged, so a
    /// population that only produces cache hits would never spend the budget; after 20
    /// consecutive generations without a single charged evaluation the run therefore
    /// also terminates with [`Termination::NoProgress`]. The same 20-generation streak
    /// terminates the run with the cache off (the default) when a generation attempts
    /// no evaluation at all (e.g. `keep_elitism_percentage = 100` with zero immigration,
    /// where no offspring is produced) — otherwise the budget could never be spent.
    /// This matches the Python reference, where 20 generations without a new charged
    /// evaluation exit as `no_new_evaluations`.
    Evaluations,
}
/// Opt-in final re-evaluation of the best candidates, for noisy (stochastic)
/// objectives where the single best observed value is a biased selection.
///
/// When [`Options::final_reevaluation`] (or [`crate::PortfolioParams::final_reevaluation`])
/// is set and `max_evaluations` is `Some(budget)`, the reserved number of evaluations is
/// `floor(reserve_fraction * budget)`; the search phase runs on the remaining
/// `budget - reserve` evaluations and stops there, then the `top_k` distinct
/// candidates of the final pool are re-evaluated through the objective (every
/// call is charged to the budget) and the candidate with the smallest mean is
/// returned. `max_evaluations` is never exceeded. With
/// [`FinalReevaluationSamples::SplitReserve`] the reserve is split evenly over the
/// candidates actually re-evaluated (the remainder goes to the first candidates),
/// i.e. `reserve = 10 % of B`, `top_k = 8`.
///
/// The default `None` keeps the historical behavior bit-identical.
///
/// The re-evaluation runs after every search termination, including
/// `ExternalStop` and `AcceptableTarget` (the reserve is spent regardless, bounded by
/// the budget and the timeout). The winner's sample *mean* replaces the incumbent,
/// so `acceptable`, `feasible` and `solution_status` describe that mean: a run that
/// stopped at `AcceptableTarget` can end with `acceptable == false` when the mean of
/// the re-evaluated samples does not meet the target. `termination_reason` always
/// names why the search phase stopped, so `EvaluationBudget` can be reported while
/// part of the full budget was still unused by a short re-evaluation phase. Sample
/// means are computed without intermediate overflow, and a positive measured
/// violation is never averaged down to zero.
///
/// # Examples
///
/// ```
/// use gadapt::{FinalReevaluation, FinalReevaluationSamples, GA};
/// let mut ga = GA::new(|xs: &[f64]| xs.iter().map(|v| v * v).sum::<f64>());
/// ga.add(-5.0, 5.0, None).unwrap();
/// ga.options.max_evaluations = Some(1_000);
/// ga.options.final_reevaluation = Some(FinalReevaluation {
///     reserve_fraction: 0.1, // 100 of the 1_000 evaluations are reserved
///     top_k: 4,
///     samples: FinalReevaluationSamples::SplitReserve,
/// });
/// let result = ga.execute().unwrap();
/// assert!(result.objective_evaluations <= 1_000);
/// let report = result.final_reevaluation.unwrap();
/// assert_eq!(report.reserve, 100);
/// assert_eq!(report.evaluations, 100);
/// assert!(report.winner_mean.is_some_and(|m| m.is_finite()));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct FinalReevaluation {
    /// Share of `max_evaluations` reserved for the final re-evaluation; must be in
    /// `(0, 1)`. The reserve is `floor(reserve_fraction * max_evaluations)` computed
    /// in `f64` arithmetic.
    pub reserve_fraction: f64,
    /// How many distinct individuals of the final pool are re-evaluated (at least 1).
    pub top_k: usize,
    /// How many times each selected candidate is re-evaluated.
    pub samples: FinalReevaluationSamples,
}
impl FinalReevaluation {
    /// Reserved evaluations for a total budget: `floor(reserve_fraction * budget)`.
    pub(crate) fn reserve(&self, budget: usize) -> usize {
        (budget as f64 * self.reserve_fraction) as usize
    }
    /// Shared validation; returns the reserve for `budget` or an error message.
    pub(crate) fn validate(&self, budget: usize) -> Result<usize, String> {
        if !self.reserve_fraction.is_finite() || !(0.0..1.0).contains(&self.reserve_fraction) {
            return Err("final_reevaluation.reserve_fraction must be in (0, 1)".into());
        }
        let reserve = self.reserve(budget);
        if reserve == 0 {
            return Err(
                "final_reevaluation reserve rounds to zero; increase reserve_fraction or max_evaluations"
                    .into(),
            );
        }
        if self.top_k == 0 {
            return Err("final_reevaluation.top_k must be at least 1".into());
        }
        match self.samples {
            FinalReevaluationSamples::Fixed(r) => {
                if r == 0 {
                    return Err("final_reevaluation.samples must be at least 1".into());
                }
                if self
                    .top_k
                    .checked_mul(r)
                    .map_or(true, |total| total > reserve)
                {
                    return Err(
                        "final_reevaluation top_k * samples exceeds the reserved evaluations"
                            .into(),
                    );
                }
            }
            FinalReevaluationSamples::SplitReserve => {
                if reserve < self.top_k {
                    return Err(
                        "final_reevaluation reserve must hold at least one sample per candidate (top_k)"
                            .into(),
                    );
                }
            }
        }
        Ok(reserve)
    }
}
/// How many times each re-evaluated candidate is sampled; see [`FinalReevaluation`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinalReevaluationSamples {
    /// Exactly this many re-evaluations per candidate; `top_k * r` must fit in the reserve.
    Fixed(usize),
    /// Split the reserve evenly across the candidates actually re-evaluated
    /// (`reserve / k` each, the remainder going to the first candidates).
    SplitReserve,
}
/// Report of one final re-evaluation; see [`RunResult::final_reevaluation`] and
/// [`crate::PortfolioResult::final_reevaluation`].
#[derive(Clone, Debug, PartialEq)]
pub struct FinalReevaluationReport {
    /// Reserved evaluations (`floor(reserve_fraction * max_evaluations)`).
    pub reserve: usize,
    /// Number of distinct candidates selected from the final pool for
    /// re-evaluation (at most `top_k`), in ranking order.
    pub candidates: usize,
    /// Planned re-evaluations per candidate, in candidate order. Samples refused
    /// by the deadline or the budget before any call are not charged (see
    /// [`Self::evaluations`]) and leave that candidate's [`Self::means`] entry
    /// `NaN` — the vector is the plan, not the charged count.
    pub samples_per_candidate: Vec<usize>,
    /// Total objective calls actually charged to the re-evaluation phase.
    pub evaluations: usize,
    /// Mean objective per candidate (`NaN` when no sample of that candidate was valid).
    pub means: Vec<f64>,
    /// Index of the returned candidate (smallest mean; first on ties), when at
    /// least one candidate had a valid sample.
    pub winner: Option<usize>,
    /// Mean objective of the winner (`means[winner]`).
    pub winner_mean: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// How constraint violations are combined with the objective for ranking.
///
/// # Examples
///
/// ```
/// use gadapt::{ConstraintMethod, Fitness, GA};
/// // Penalty ranking: `constraint_penalty_weight * violation` is added to the
/// // objective when candidates are ranked.
/// let mut ga = GA::try_new(|xs: &[f64]| {
///     Ok(Fitness::Constrained {
///         objective: (xs[0] - 2.0).powi(2),
///         violation: (1.0 - xs[0]).max(0.0),
///     })
/// });
/// ga.add(-2.0, 3.0, None).unwrap();
/// ga.options.constraint_handling = Some(ConstraintMethod::Penalty);
/// ga.options.max_evaluations = Some(1_000);
/// let result = ga.execute().unwrap();
/// assert!(result.success);
/// assert!(result.best_objective.is_some_and(|f| f.is_finite()));
/// // `GA::constrained` instead selects `ConstraintMethod::FeasibilityRules`.
/// ```
pub enum ConstraintMethod {
    /// Add `constraint_penalty_weight * violation` to the objective.
    Penalty,
    /// Penalty whose weight adapts during the run.
    AdaptivePenalty,
    /// Feasibility rules: feasible candidates always rank before infeasible
    /// ones; violations break ties among infeasible candidates.
    FeasibilityRules,
    /// Epsilon-constraint ranking; requires a finite `number_of_generations`.
    Epsilon,
}

/// Run configuration of [`GA`](crate::GA). Every field is public and validated
/// at the start of each run; the defaults below are the values of
/// [`Options::default`] and preserve the historical behavior. Opt-in research
/// switches (`mixed_random_share`, `columnar_selection_random`,
/// `gene_count_bound`, `upstream_budget_semantics`, `DiversityMetric::LogStd`,
/// ...) are off unless set explicitly.
///
/// # Examples
///
/// ```
/// use gadapt::{ExitCriterion, GA, Options};
/// let mut ga = GA::new(|xs: &[f64]| xs.iter().map(|v| v * v).sum::<f64>());
/// ga.add(-5.0, 5.0, None).unwrap();
/// ga.options = Options {
///     population_size: 16,
///     exit_criterion: ExitCriterion::Evaluations,
///     max_evaluations: Some(500),
///     seed: 7,
///     ..Options::default() // keep every other default
/// };
/// let result = ga.execute().unwrap();
/// assert!(result.objective_evaluations <= 500);
/// assert_eq!(result.seed, 7);
/// assert!(result.best_objective.is_some_and(|f| f.is_finite()));
/// ```
#[derive(Clone, Debug)]
pub struct Options {
    /// Population size (default `32`); must be in `4..=65536` and leave at
    /// least one elite after elitism and immigration.
    pub population_size: usize,
    /// Record the admitted initial population in
    /// [`RunResult::initial_population`] (default `false`). The snapshot is taken
    /// from the first cohort: if that whole cohort turns out invalid and is
    /// discarded (reliability mode), the recorded candidates are the discarded
    /// first cohort, not the resampled one.
    pub capture_initial_population: bool,
    /// Percentage of the population kept as elites each generation (default
    /// `50.0`); must be in `[0, 100]` and retain at least one candidate.
    pub keep_elitism_percentage: f64,
    /// Number of parents per crossover (default `None` = automatic: the whole mating
    /// pool, i.e. `keep_count()` parents — the same resolution as the Python
    /// reference, where `number_of_crossover_parents <= 1` falls back to the kept
    /// count). `Some(n)` with `n > 1` uses exactly `n`
    /// parents; `Some(0)`/`Some(1)` fall back to the automatic behaviour.
    pub number_of_crossover_parents: Option<usize>,
    /// Parent selection policy (default [`ParentSelection::Roulette`]).
    pub parent_selection: ParentSelection,
    /// Crossover operator (default [`Crossover::Blending`]).
    pub crossover: Crossover,
    /// How the per-pair crossover probability is chosen (default
    /// [`CrossoverProbabilityPolicy::Fixed`]).
    pub crossover_probability_policy: CrossoverProbabilityPolicy,
    /// Fixed crossover probability (default `0.5`); must be in `[0, 1]`.
    ///
    /// With [`Crossover::Blending`], [`Crossover::Uniform`] and [`Crossover::Blx`] a pair is retried
    /// with the probability raised by 0.1 (capped at 1.0) until at least one
    /// gene actually crosses, so `0.0` still crosses every pair — as in the
    /// Python reference. [`Crossover::Differential`] makes a single Bernoulli
    /// trial per pair: at `0.0` the offspring are exact copies of the parents.
    pub crossover_probability: f64,
    /// Lower bound of the diversity-adapted crossover probability interval
    /// (default `0.5`); must be in `[0, 1]` and `<= crossover_max_probability`.
    pub crossover_min_probability: f64,
    /// Upper bound of the diversity-adapted crossover probability interval
    /// (default `1.0`); must be in `[0, 1]`.
    pub crossover_max_probability: f64,
    /// Probability that [`Mutation::AdaptiveStep`] draws a value anywhere in
    /// the range instead of taking a step (default `0.25`); must be in `[0, 1]`.
    /// Such a draw does not change the width.
    pub adaptive_step_random_probability: f64,
    /// `None` (default): the widths of [`Mutation::AdaptiveStep`] stay where one
    /// child in five is better than its better parent. `Some(r)`, with `r` in
    /// `(0, 0.2]`: that target falls with the cost diversity of the population,
    /// from one in five down to `r`, which keeps wider steps late in a run.
    pub adaptive_step_min_success_rate: Option<f64>,
    /// Extension of the parental interval in [`Crossover::Blx`], as a fraction
    /// of the distance between the two parental values (default `0.5`); must be
    /// finite and `>= 0`. With `0.0` a child value lies between them. Other
    /// crossover operators ignore it.
    pub crossover_blx_alpha: f64,
    /// Default mutation operator (default [`Mutation::Mixed`], resolved to
    /// `[Random, Normal]` unless `mutation_operators` is set).
    pub mutation: Mutation,
    /// Explicit composition of primitive mutations. When present it replaces `mutation`.
    pub mutation_operators: Option<Vec<Mutation>>,
    /// Population mutation rate policies combined over the generation
    /// (default `[CostDiversity, ColumnarDiversity]`); must be nonempty and
    /// contain only concrete policies.
    pub population_mutation_rates: Vec<PopulationMutationRate>,
    /// Offspring selection policy for population mutation (default
    /// [`OffspringMutationSelection::ParentDiversity`]).
    pub offspring_mutation_selection: OffspringMutationSelection,
    /// Sampling method for the selected offspring (default
    /// [`Sampling::Roulette`]).
    pub offspring_mutation_sampling: Sampling,
    /// Default gene mutation rate policy (default [`GeneMutationRate::Mixed`]).
    pub gene_mutation_rate: GeneMutationRate,
    /// Optional explicit composition of concrete gene-count policies.
    pub gene_mutation_rates: Option<Vec<GeneMutationRate>>,
    /// Gene selection policy (default [`GeneMutationSelection::Mixed`]).
    /// [`GeneMutationSelection::StepWidth`] needs [`Mutation::AdaptiveStep`]
    /// among the operators.
    pub gene_mutation_selection: GeneMutationSelection,
    /// Sampling method for the selected genes (default [`Sampling::Roulette`]).
    pub gene_mutation_sampling: Sampling,
    /// Operator selection policy over `mutation_operators` (default
    /// [`MutationOperatorPolicy::Legacy`]).
    pub mutation_operator_policy: MutationOperatorPolicy,
    /// Number of recent reward entries kept per operator in the credit window
    /// (default `64`); must be `> 0`. One entry is recorded per rewarded
    /// mutated gene, not per selection — one offspring mutated in several
    /// genes adds several entries — so the window bounds reward entries, not
    /// selections (see [`OperatorCreditSummary::recent_mean_reward`]). The
    /// Python reference's `window` parameter of its credit mutator has the
    /// same per-gene deque semantics (`deque(maxlen=window)`, one append per
    /// mutated gene).
    pub mutation_credit_window: usize,
    /// Reward signal attributed to operators (default
    /// [`MutationCredit::Objective`]).
    pub mutation_operator_credit: MutationCredit,
    /// Which evaluation receives the credit (default
    /// [`MutationCreditAssignment::Offspring`]).
    pub mutation_credit_assignment: MutationCreditAssignment,
    /// Fraction of offspring mutated under the `Strict` population rate
    /// (default `0.5`); must be in `[0, 1]`.
    pub population_mutation_fraction: f64,
    /// Fraction of genes mutated under the `Strict` gene rate (default `0.2`);
    /// must be in `[0, 1]`.
    pub decision_variable_mutation_fraction: f64,
    /// Cap on the number of mutated offspring per generation (default `None` =
    /// no explicit cap beyond the population size). When `None`, the effective
    /// maximum is `min(round(population_size * 0.5 * population_mutation_fraction),
    /// round(population_size * keep_elitism_percentage / 100) - immigration_number - 1)`
    /// (round-half-to-even, saturating at 0) — the same formula as the Python
    /// reference, which bounds the quota by the elitist count
    /// `round(population_size * keep_elitism_percentage / 100)`, not by the
    /// crate-internal elite count `Options::keep_count()`). For odd population sizes combined with
    /// immigration the quota can therefore be 0 (`Some(0)` sets it to 0
    /// explicitly). At quota 0 the composed selectors
    /// [`OffspringMutationSelection::ParentDiversity`] and
    /// [`OffspringMutationSelection::Mixed`] mutate no offspring at all in the
    /// whole run, while the single parent selectors
    /// [`OffspringMutationSelection::ParentStructuralDiversity`] and
    /// [`OffspringMutationSelection::ParentCostDiversity`] still force-mutate
    /// offspring of identical parents when
    /// [`Options::must_mutate_for_same_parents`] is set;
    /// [`OffspringMutationSelection::Random`] never force-mutates. The Python
    /// reference has the same selector-dependent split: its composed selector
    /// returns an empty selection at quota 0, while its single parent-diversity
    /// selectors keep the identical-parents list.
    pub max_mutated_candidates: Option<usize>,
    /// Cap on the number of mutated genes per offspring (default `None` = no
    /// explicit cap); paired and true-call credit force `Some(1)`. Under the
    /// `Random`/`Strict` gene rates the final mutated-gene count never exceeds this
    /// cap (clamped to the number of mutable coordinates); under the
    /// `ColumnarDiversity` gene rate the diversity-derived upper bound can exceed
    /// the cap unless [`Options::strict_mutation_decision_variable_limit`] is set —
    /// the same rule as the Python reference's `strict_limit` option of the
    /// columnar-diversity rate determinator).
    ///
    /// Exception: the duplicate-repair path of
    /// [`Options::ensure_unique_individuals`] passes its own limit
    /// (`attempt - 5`, i.e. `1..=10`) instead of this cap, so a repaired
    /// offspring can mutate more genes than the cap — even with
    /// [`Options::strict_mutation_decision_variable_limit`] set. The Python
    /// reference behaves identically: its repair mutation receives
    /// `number_of_attempts - MUTATE_AFTER_ATTEMPT` as the maximum and ignores
    /// `number_of_mutation_decision_variables` there.
    pub max_mutated_variables: Option<usize>,
    /// Enforce `max_mutated_variables` as a hard limit even when the diversity
    /// rules would allow more (default `false`).
    pub strict_mutation_decision_variable_limit: bool,
    /// Optional compensatory mutation mode (default `None` = disabled).
    /// Compensation is silently skipped for a generation unless there are at
    /// least 2 variables and `dimensions + 2` elites with a complete
    /// evaluation (`Gated` needs 6 such rows); a one-dimensional problem
    /// gets no compensation. The Python reference applies the same row rule
    /// (`d + 2` evaluated, non-NaN-cost elites; gated halves of at least 3
    /// rows each; for `d = 1` the covariance is scalar and nothing is
    /// compensated).
    pub compensatory_mutation: Option<CompensatoryMode>,
    /// Generations over which the mutation focus decays (default `None` =
    /// disabled); must be positive when set.
    pub mutation_focus_generations: Option<f64>,
    /// Exploration probability of the mutation focus (default `0.1`); must be
    /// in `[0, 1]`.
    pub mutation_focus_exploration_probability: f64,
    /// Force mutation when both crossover parents are identical (default
    /// `true`). Applies under the parent-based offspring selectors
    /// ([`OffspringMutationSelection::ParentStructuralDiversity`],
    /// [`OffspringMutationSelection::ParentCostDiversity`],
    /// [`OffspringMutationSelection::ParentDiversity`] and the guided branch of
    /// [`OffspringMutationSelection::Mixed`]); under
    /// [`OffspringMutationSelection::Random`] (and the random branch of `Mixed`)
    /// offspring of identical parents are admitted unmutated — the same scoping as
    /// the Python reference, where the force-mutation list is only built in the
    /// parent-diversity selectors of the Python reference).
    pub must_mutate_for_same_parents: bool,
    /// How far apart two parents may be and still count as the same: the mean
    /// difference of their values relative to the range of each variable,
    /// rounded to 8 decimals, in `[0, 1]` (default `5e-9`). Used by
    /// [`Options::must_mutate_for_same_parents`] and
    /// [`OffspringMutationSelection::SameParents`].
    pub same_parents_tolerance: f64,
    /// `None` (default): the bounds never change. `Some(n)`: after `n`
    /// generations without a better best score, the bounds of every continuous
    /// variable become the smallest and the largest value of that variable
    /// among the survivors, widened by twice that span on each side within the
    /// original bounds, and the diversities are measured again. After `n` more
    /// generations, whether the score improved or not, the original bounds are
    /// restored and the cycle repeats. Discrete variables are not affected.
    pub saturation_reset: Option<usize>,
    /// Admit only unique offspring: crossover/mutation is retried a fixed
    /// number of times per parent pair (15 attempts during mating, 10 in the
    /// mutation loop) before a duplicate fallback; the retry count is not
    /// configurable and is not `max_attempt_no` (default `false`).
    pub ensure_unique_individuals: bool,
    /// If enabled, treat a fully discrete variable set as unique-by-default.
    /// Set false to disable auto uniqueness while preserving explicit `ensure_unique_individuals`.
    /// Default `true`. Note that [`MutationCreditAssignment::Paired`] needs this
    /// flag set to `false` on a fully discrete problem as well: this flag turns
    /// `ensure_unique_individuals` on, and paired credit rejects that
    /// combination before the first objective call.
    pub auto_unique_for_discrete: bool,
    /// Metric for columnar (per-coordinate) diversity (default
    /// [`DiversityMetric::LogRelative`]).
    pub columnar_diversity_metric: DiversityMetric,
    /// Metric for cost diversity (default [`DiversityMetric::LogRelative`]).
    pub cost_diversity_metric: DiversityMetric,
    /// Lower bound of the adaptive normal-mutation standard deviation
    /// (default `0.001`); must be finite and `>= 0`.
    pub normal_mutation_min_std_dev: f64,
    /// Upper bound of the adaptive normal-mutation standard deviation
    /// (default `0.6`); must be finite, `<= 1.0`, and greater than the minimum.
    pub normal_mutation_max_std_dev: f64,
    /// Generations over which the standard-deviation bounds decay (default
    /// `None` = disabled); must be positive when set.
    pub min_std_dev_decay_generations: Option<f64>,
    /// Number of immigrants injected per generation (default `0`); must leave
    /// at least one elite.
    pub immigration_number: usize,
    /// Generations without improvement before adaptive immigration starts
    /// (default `None` = disabled); must be positive when set.
    pub adaptive_immigration_patience: Option<usize>,
    /// Percentage of the population replaced by adaptive immigration (default
    /// `20.0`); must be in `0..=100`.
    pub adaptive_immigration_percentage: f64,
    /// Diversity threshold below which adaptive immigration triggers (default
    /// `0.25`); must be in `[0, 1]`.
    pub adaptive_immigration_diversity_threshold: f64,
    /// Exit criterion (default [`ExitCriterion::AverageCost`]).
    pub exit_criterion: ExitCriterion,
    /// Stagnation patience of the [`ExitCriterion::AverageCost`] /
    /// [`ExitCriterion::MinimumCost`] exit criteria (default `2`; must be in
    /// `1..=65536`): in non-reliability mode the run terminates with
    /// [`Termination::Stagnation`] after this many consecutive generations
    /// without improvement of the average/minimum cost. It does not limit the
    /// offspring-uniqueness retries of [`Options::ensure_unique_individuals`]
    /// (fixed at 15 mating / 10 mutation attempts) — as in the Python
    /// reference, where the parameter is only read by the exit checkers.
    pub max_attempt_no: usize,
    /// Maximum number of evolutionary generations after initialization.
    /// Zero evaluates the initial population and stops before mating.
    pub number_of_generations: Option<usize>,
    /// Target cost for the `RequestedCost`/`RequestedRankingCost` exit
    /// criteria and for the `acceptable` flag (default `f64::MAX`); must be
    /// finite when those criteria are used.
    pub requested_cost: f64,
    /// Wall-clock timeout (default `Some(600 s)`); `None` disables it. A
    /// timeout is inherently non-deterministic across machines.
    pub timeout: Option<std::time::Duration>,
    /// Constraint handling method (default `None` = plain scalar ranking);
    /// set automatically to [`ConstraintMethod::FeasibilityRules`] by
    /// [`GA::constrained`](crate::GA::constrained) and scenario objectives.
    pub constraint_handling: Option<ConstraintMethod>,
    /// Penalty weight for the penalty methods (default `1000.0`); must be in
    /// `(0, 1e100]`.
    pub constraint_penalty_weight: f64,
    /// Reliability mode: preserves the best evaluated feasible candidate and
    /// enables refreshes/restarts (default `false`); requires
    /// `max_evaluations` and `acceptable_cost` to be set.
    pub reliability_mode: bool,
    /// Legacy two-endpoint validation probes; each callback consumes a real evaluation.
    /// Default `true`.
    pub probe_cost_function: bool,
    /// Exact budget of objective calls (default `None` = unlimited); every
    /// call is charged, including failed ones. `Some(0)` is invalid.
    pub max_evaluations: Option<usize>,
    /// Acceptable target cost: the run reports `acceptable`/`Termination::
    /// AcceptableTarget` once reached (default `None` = disabled); must be
    /// finite when set.
    pub acceptable_cost: Option<f64>,
    /// Cache repeated objective calls at identical points (default `false`);
    /// cache hits are not charged to `max_evaluations`. Cache keys are the raw
    /// `f64` bit patterns of the point, so `+0.0` and `-0.0` are two distinct
    /// entries (as in the Python reference, whose cache key preserves signed zero
    /// via `float.hex()`); the uniqueness check inside a generation
    /// (`ensure_unique_individuals`) treats them as the same point.
    ///
    /// Combined with [`ExitCriterion::Evaluations`], `timeout = None` and no finite
    /// `number_of_generations`, a run whose requests are all cache hits would never
    /// spend its budget; after 20 consecutive generations without a charged evaluation
    /// the run therefore terminates with [`Termination::NoProgress`] (in the Python
    /// reference, where the cache exists only in reliability mode, the same situation
    /// exits as `no_new_evaluations`). The same streak also terminates the run with
    /// the cache off when a generation attempts no evaluation at all (e.g. 100%
    /// elitism with zero immigration).
    pub cache_evaluations: bool,
    /// Certify absence of an acceptable candidate over a small discrete grid
    /// (default `false`); requires `reliability_mode`. The certified grid is
    /// capped at 100_000 points (`min(max_evaluations, 100_000)`, the same cap as
    /// the Python reference): a larger grid is not certified, the run reports
    /// [`RunWarning::DiscreteCertificationUnavailable`] and falls back to the
    /// genetic search.
    pub discrete_certification: bool,
    /// Generations between reliability refreshes of the worst cohort (default
    /// `None` = disabled); requires `reliability_mode` and must be positive.
    pub reliability_refresh_patience: Option<usize>,
    /// Percentage of the population refreshed each time (default `20.0`);
    /// must be in `0..=100`.
    pub reliability_refresh_percentage: f64,
    /// Restart the whole run after this many refreshes (default `None` =
    /// disabled); requires `reliability_mode`, a refresh patience, and a
    /// positive refresh percentage.
    pub reliability_restart_after_refreshes: Option<usize>,
    /// Legacy native-Rust alternate restart trigger. Disabled by default.
    pub stagnation_restart_patience: Option<usize>,
    /// Opt-in (factor ρ): share of the random branch at every
    /// mixing step (population mutation rate list, `OffspringMutationSelection::Mixed`,
    /// `GeneMutationRate::Mixed`, `GeneMutationSelection::Mixed`, and the
    /// `Mutation::Random` entry of the resolved operator list).
    /// `None` keeps the historical per-site draws (1/3, 1/3, 1/2, 1/2 and a
    /// uniform draw over the operator list). `Some(ρ)` takes the random
    /// branch with probability ρ at each of those steps.
    pub mixed_random_share: Option<f64>,
    /// Opt-in: in the `Mixed` resolutions of the columnar
    /// components — the two `GeneMutationSelection::Mixed` stages and the
    /// `GeneMutationRate::Mixed` policy draw — replace only the guided
    /// `ColumnarDiversity` outcome with `Random`, keeping every RNG draw:
    /// the two gene-selection phases, the shared gene quota and all random
    /// slots of `Mixed` stay intact. Default `false` keeps the historical
    /// behavior bit-identical.
    pub columnar_selection_random: bool,
    /// Opt-in: order variables of equal columnar diversity at random in the
    /// guided `ColumnarDiversity` gene selection. By default they keep the
    /// order of definition, so rank-based sampling picks variables defined
    /// earlier more often (ties are common on discrete grids, where a whole
    /// column can collapse to one value). Random numbers are drawn only when
    /// ties occur. Default `false` keeps the historical behavior.
    pub columnar_random_ties: bool,
    /// Opt-in: rule for the columnar-diversity upper
    /// bound of the mutated gene count. Default `Code` is unchanged.
    pub gene_count_bound: GeneCountBound,
    /// Seed of the run's [`Rng`](crate::Rng) (default `42`); the same seed and
    /// a deterministic objective reproduce the same run.
    pub seed: u64,
    /// Opt-in upstream (`ef23cc7`) budget semantics: reject a `max_evaluations` below
    /// `population_size` and skip the two validation probe calls when a budget is set
    /// (upstream does not count them in the budget). Default `false` keeps the native
    /// behavior that restart loops rely on (a remaining budget may
    /// be smaller than the population size, and probes are charged to the budget).
    pub upstream_budget_semantics: bool,
    /// Opt-in: convert a panic of the objective callback into the typed error
    /// [`GAError::ObjectivePanic`] instead of letting it propagate out of
    /// [`GA::execute`](crate::GA::execute) (default `false`, the historical behavior).
    /// When enabled, the panicking call is still charged to
    /// [`Options::max_evaluations`] (the budget is never exceeded, because no further
    /// objective call happens after the abort), the run returns
    /// [`GAError::ObjectivePanic`] carrying the panic message and the charged evaluation
    /// count, and no state of the aborted run is used afterwards. Applies to plain,
    /// fallible, constrained and scenario objectives alike. No combination with other
    /// options is restricted.
    pub catch_objective_panics: bool,
    /// Opt-in parallel (batch) evaluation of one generation's candidates for
    /// expensive objectives (default `None` = one thread, the historical
    /// sequential flow, bit-identical to previous versions). `Some(1)` is the
    /// same sequential flow; `Some(0)` is rejected by validation before any
    /// objective call. `Some(n)` with `n > 1` enables the batch path **only**
    /// for an objective registered with [`GA::new_shared`](crate::GA::new_shared)
    /// or [`GA::try_new_shared`](crate::GA::try_new_shared) (a `Fn + Sync`
    /// callback) and only while every accuracy condition holds:
    /// `mutation_operator_policy == Legacy`, `acceptable_cost == None`, no
    /// scenario objective and no independent evaluation counter. In every
    /// other combination the engine falls back to the sequential path — the
    /// same code as with `None`/`Some(1)`, no error, no warning; the fallback
    /// is not silent in the report: [`RunResult::evaluation_threads_used`]
    /// stays `1` and [`RunResult::evaluation_threads_fallback`] carries the
    /// reason ([`EvaluationThreadsFallback`]).
    ///
    /// On the batch path the initial population, the immigrants, the offspring
    /// of each generation and the opt-in `final_reevaluation` are evaluated
    /// with `std::thread::scope` over at most `n` threads: each thread gets a
    /// contiguous slice of the batch and writes its result into a fixed slot,
    /// and the results are then applied on the calling thread in the original
    /// index order. The evaluation RNG is never touched inside a batch, all
    /// genome/mutation draws stay on the calling thread in the original order,
    /// every call is charged to [`Options::max_evaluations`] exactly as in the
    /// sequential flow (the last batch is cut to the remaining budget), and
    /// for a fixed [`Options::seed`] the returned [`RunResult`](crate::RunResult)
    /// is bit-identical for any `n` — only the wall-clock time changes (and the
    /// `evaluation_threads_used` / `evaluation_threads_fallback` report fields,
    /// which describe the threads by design). This
    /// determinism guarantee excludes a set [`Options::timeout`]: per-slot
    /// deadline checks fire at different wall-clock instants in the batch path
    /// than in the sequential one (see [`Options::timeout`], which excludes
    /// timeouts from determinism). With
    /// [`Options::catch_objective_panics`] a panic in a worker thread becomes
    /// the same [`GAError::ObjectivePanic`] as sequentially (the run still
    /// aborts at the first panicking candidate), with one documented
    /// difference: the `evaluations` field then counts the whole batch,
    /// because every batch call is charged before the threads start. Without
    /// the opt-in, a worker panic propagates out of
    /// [`GA::execute`](crate::GA::execute) unchanged (the scoped threads are
    /// all joined, nothing hangs and no panic is lost). The objective must be
    /// a pure `Fn + Sync` function: it may now run on up to `n` threads inside
    /// one `execute`, so it must not rely on call order, thread-local state,
    /// or external mutation. No new dependencies; MSRV 1.70
    /// (`std::thread::scope` is stable since 1.63).
    ///
    /// ```
    /// use gadapt::GA;
    /// let mut ga = GA::new_shared(|xs: &[f64]| xs.iter().map(|v| v * v).sum::<f64>());
    /// ga.add(-5.0, 5.0, None).unwrap();
    /// ga.options.max_evaluations = Some(1_000);
    /// ga.options.evaluation_threads = Some(4);
    /// let result = ga.execute().unwrap();
    /// assert!(result.objective_evaluations <= 1_000);
    /// ```
    pub evaluation_threads: Option<usize>,
    /// Opt-in final re-evaluation of the `top_k` distinct individuals of the final
    /// population (the survivors after the last completed generation, in ranking
    /// order) for noisy objectives (default `None` = disabled, the historical
    /// behavior). When set, `max_evaluations` is required: the search phase runs on
    /// `(1 - reserve_fraction) * max_evaluations` evaluations and stops there, then the
    /// selected candidates are re-evaluated through the objective (every call is
    /// charged) and the one with the smallest mean is returned; `max_evaluations` is
    /// never exceeded. The report is in [`RunResult::final_reevaluation`]; when a
    /// winner exists, `result_values`/`best_objective`/`best_violation` describe the
    /// winner and `best_objective` is its mean over the re-evaluation samples. Not
    /// supported together with `discrete_certification`. With `cache_evaluations`,
    /// re-evaluations of already cached points are served from the cache and not
    /// charged (consistent with the cache semantics): if every re-evaluated point
    /// is already cached, the phase charges nothing
    /// ([`FinalReevaluationReport::evaluations`] is 0) and the winner is picked
    /// among cached values — on a noisy objective that measures no new
    /// information, and [`RunWarning::FinalReevaluationAllCacheHits`] is reported.
    /// See [`FinalReevaluation`].
    ///
    /// ```
    /// use gadapt::{FinalReevaluation, FinalReevaluationSamples, GA};
    /// let mut ga = GA::new(|xs: &[f64]| xs.iter().map(|v| v * v).sum::<f64>());
    /// ga.add(-5.0, 5.0, None).unwrap();
    /// ga.options.max_evaluations = Some(1_000);
    /// ga.options.final_reevaluation = Some(FinalReevaluation {
    ///     reserve_fraction: 0.1,
    ///     top_k: 4,
    ///     samples: FinalReevaluationSamples::SplitReserve,
    /// });
    /// let result = ga.execute().unwrap();
    /// assert!(result.objective_evaluations <= 1_000);
    /// let report = result.final_reevaluation.unwrap();
    /// assert_eq!(report.evaluations, 100);
    /// assert_eq!(report.winner_mean, Some(report.means[report.winner.unwrap()]));
    /// ```
    pub final_reevaluation: Option<FinalReevaluation>,
    /// Opt-in, for noisy objectives: at the start of every generation the best
    /// `n` individuals are evaluated once more (default `0` = never, the
    /// historical behavior). Every such call is charged to
    /// [`Options::max_evaluations`]. An individual keeps all of its complete
    /// measurements and is ranked by their mean, or by their median with
    /// [`Options::median_of_repeats`], so that one lucky measurement cannot keep
    /// it in the elite. A failed repeated measurement is counted as invalid and
    /// otherwise ignored.
    ///
    /// The repeated calls take budget from the search: on an objective without
    /// noise they are wasted. Without [`Options::final_reevaluation`] the run
    /// still returns the best single measurement, so use both.
    ///
    /// Requires `n` not above the number of elites
    /// (`population_size * keep_elitism_percentage / 100`) and is not supported
    /// with [`Options::cache_evaluations`] (a repeated call would be served from
    /// the cache), [`Options::reliability_mode`] or a scenario objective; such a
    /// run is rejected before any objective call. The repeated calls are made one
    /// at a time on the calling thread, also with
    /// [`Options::evaluation_threads`].
    ///
    /// ```
    /// use gadapt::{FinalReevaluation, FinalReevaluationSamples, GA};
    /// let mut ga = GA::new(|x: &[f64]| (x[0] - 1.0).powi(2));
    /// ga.add(-5.0, 5.0, None).unwrap();
    /// ga.options.max_evaluations = Some(2_000);
    /// ga.options.elite_reevaluation = 16;
    /// ga.options.median_of_repeats = true;
    /// ga.options.final_reevaluation = Some(FinalReevaluation {
    ///     reserve_fraction: 0.1,
    ///     top_k: 8,
    ///     samples: FinalReevaluationSamples::SplitReserve,
    /// });
    /// assert!(ga.execute().unwrap().success);
    /// ```
    pub elite_reevaluation: usize,
    /// Opt-in: combine repeated measurements of one point by their median
    /// instead of their mean, both for [`Options::elite_reevaluation`] and for
    /// [`Options::final_reevaluation`] (default `false`). The median is not
    /// moved by a few grossly wrong measurements. Under Gaussian noise it is a
    /// noisier estimate than the mean for the same number of samples. With
    /// constraint handling the aggregate violations are combined the same way.
    /// Requires at least one of the two options that repeat measurements.
    pub median_of_repeats: bool,
    /// Opt-in, for objectives that may or may not be noisy: hold
    /// [`Options::elite_reevaluation`] back until noise is seen (default
    /// `false`). Until then each generation measures only the best individual
    /// once more. As soon as a repeated measurement of a point differs from its
    /// first one, in the objective or in the aggregate violation, the best `n`
    /// are measured in every later generation of the run.
    ///
    /// On an objective that repeats itself exactly the cost is one call per
    /// generation. Any difference counts, however small, including a result
    /// that is not bit-for-bit reproducible, for example a parallel sum.
    ///
    /// Requires [`Options::elite_reevaluation`].
    ///
    /// ```
    /// use gadapt::{FinalReevaluation, FinalReevaluationSamples, GA};
    /// let mut ga = GA::new(|x: &[f64]| (x[0] - 1.0).powi(2));
    /// ga.add(-5.0, 5.0, None).unwrap();
    /// ga.options.max_evaluations = Some(2_000);
    /// ga.options.elite_reevaluation = 16;
    /// ga.options.elite_reevaluation_on_noise = true;
    /// ga.options.median_of_repeats = true;
    /// ga.options.final_reevaluation = Some(FinalReevaluation {
    ///     reserve_fraction: 0.1,
    ///     top_k: 8,
    ///     samples: FinalReevaluationSamples::SplitReserve,
    /// });
    /// assert!(ga.execute().unwrap().success);
    /// ```
    pub elite_reevaluation_on_noise: bool,
    /// Probability, in `[0, 1]`, that a child chosen for mutation is made by
    /// crossover and mutation along directions learned from successful steps,
    /// instead of by the usual gene mutation. The other operators change one
    /// gene at a time, so this helps when a good move needs several genes
    /// together (non-separable and rotated functions); on multimodal
    /// separable functions it can be worse. `0.0` (the default) turns it off
    /// and leaves the run unchanged.
    ///
    /// The directions are the principal axes of the covariance of the steps
    /// from the better parent to a child that improved on it, accumulated with
    /// an evolution path; the step size follows a success rule. It needs at
    /// least two variables, all continuous. A custom
    /// [`GeneticHooks::mutate`](crate::GeneticHooks::mutate) that handles a
    /// child takes precedence. The adaptation is known from CMA-ES, adaptive
    /// encoding and eigenvector-based crossover.
    ///
    /// # Example
    ///
    /// ```
    /// use gadapt::GA;
    /// let mut ga = GA::new(|x: &[f64]| (x[0] - x[1]).powi(2) * 100.0 + (x[0] + x[1]).powi(2));
    /// ga.add(-5.0, 5.0, None).unwrap().add(-5.0, 5.0, None).unwrap();
    /// ga.options.max_evaluations = Some(2_000);
    /// ga.options.learned_coordinates_probability = 0.5;
    /// assert!(ga.execute().unwrap().success);
    /// ```
    pub learned_coordinates_probability: f64,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            population_size: 32,
            capture_initial_population: false,
            keep_elitism_percentage: 50.0,
            number_of_crossover_parents: None,
            parent_selection: ParentSelection::Roulette,
            crossover: Crossover::Blending,
            crossover_probability_policy: CrossoverProbabilityPolicy::Fixed,
            crossover_probability: 0.5,
            crossover_min_probability: 0.5,
            crossover_blx_alpha: 0.5,
            adaptive_step_random_probability: 0.25,
            adaptive_step_min_success_rate: None,
            crossover_max_probability: 1.0,
            mutation: Mutation::Mixed,
            mutation_operators: None,
            population_mutation_rates: vec![
                PopulationMutationRate::CostDiversity,
                PopulationMutationRate::ColumnarDiversity,
            ],
            offspring_mutation_selection: OffspringMutationSelection::ParentDiversity,
            offspring_mutation_sampling: Sampling::Roulette,
            gene_mutation_rate: GeneMutationRate::Mixed,
            gene_mutation_rates: None,
            gene_mutation_selection: GeneMutationSelection::Mixed,
            gene_mutation_sampling: Sampling::Roulette,
            mutation_operator_policy: MutationOperatorPolicy::Legacy,
            mutation_credit_window: 64,
            mutation_operator_credit: MutationCredit::Objective,
            mutation_credit_assignment: MutationCreditAssignment::Offspring,
            population_mutation_fraction: 0.5,
            decision_variable_mutation_fraction: 0.2,
            max_mutated_candidates: None,
            max_mutated_variables: None,
            strict_mutation_decision_variable_limit: false,
            compensatory_mutation: None,
            mutation_focus_generations: None,
            mutation_focus_exploration_probability: 0.1,
            must_mutate_for_same_parents: true,
            same_parents_tolerance: 5e-9,
            saturation_reset: None,
            ensure_unique_individuals: false,
            auto_unique_for_discrete: true,
            columnar_diversity_metric: DiversityMetric::LogRelative,
            cost_diversity_metric: DiversityMetric::LogRelative,
            normal_mutation_min_std_dev: 0.001,
            normal_mutation_max_std_dev: 0.6,
            min_std_dev_decay_generations: None,
            immigration_number: 0,
            adaptive_immigration_patience: None,
            adaptive_immigration_percentage: 20.0,
            adaptive_immigration_diversity_threshold: 0.25,
            exit_criterion: ExitCriterion::AverageCost,
            max_attempt_no: 2,
            number_of_generations: None,
            requested_cost: f64::MAX,
            timeout: Some(std::time::Duration::from_secs(600)),
            constraint_handling: None,
            constraint_penalty_weight: 1000.0,
            reliability_mode: false,
            probe_cost_function: true,
            max_evaluations: None,
            acceptable_cost: None,
            cache_evaluations: false,
            discrete_certification: false,
            reliability_refresh_patience: None,
            reliability_refresh_percentage: 20.0,
            reliability_restart_after_refreshes: None,
            stagnation_restart_patience: None,
            mixed_random_share: None,
            columnar_selection_random: false,
            columnar_random_ties: false,
            gene_count_bound: GeneCountBound::Code,
            seed: 42,
            upstream_budget_semantics: false,
            catch_objective_panics: false,
            evaluation_threads: None,
            final_reevaluation: None,
            elite_reevaluation: 0,
            median_of_repeats: false,
            elite_reevaluation_on_noise: false,
            learned_coordinates_probability: 0.0,
        }
    }
}
impl Options {
    pub(crate) fn validate(&self) -> Result<(), GAError> {
        if !(4..=65_536).contains(&self.population_size) {
            return Err(GAError::Configuration(
                "population_size must be in 4..=65536".into(),
            ));
        }
        if !(0.0..=100.0).contains(&self.keep_elitism_percentage) {
            return Err(GAError::Configuration(
                "keep_elitism_percentage must be in [0, 100]".into(),
            ));
        }
        if self.keep_count() == 0 {
            return Err(GAError::Configuration(
                "elitism must retain at least one candidate".into(),
            ));
        }
        for (name, p) in [
            ("crossover_probability", self.crossover_probability),
            ("crossover_min_probability", self.crossover_min_probability),
            ("crossover_max_probability", self.crossover_max_probability),
            (
                "population_mutation_fraction",
                self.population_mutation_fraction,
            ),
            (
                "decision_variable_mutation_fraction",
                self.decision_variable_mutation_fraction,
            ),
            (
                "mutation_focus_exploration_probability",
                self.mutation_focus_exploration_probability,
            ),
            (
                "adaptive_immigration_diversity_threshold",
                self.adaptive_immigration_diversity_threshold,
            ),
        ] {
            if !p.is_finite() || !(0.0..=1.0).contains(&p) {
                return Err(GAError::Configuration(format!("{name} must be in [0, 1]")));
            }
        }
        if !(0.0..=1.0).contains(&self.same_parents_tolerance) {
            return Err(GAError::Configuration(
                "same_parents_tolerance must be in [0, 1]".into(),
            ));
        }
        if self.saturation_reset == Some(0) {
            return Err(GAError::Configuration(
                "saturation_reset must be at least one generation".into(),
            ));
        }
        if self.gene_mutation_selection == GeneMutationSelection::StepWidth
            && !self.resolved_mutations().contains(&Mutation::AdaptiveStep)
        {
            return Err(GAError::Configuration(
                "GeneMutationSelection::StepWidth needs Mutation::AdaptiveStep".into(),
            ));
        }
        if !(0.0..=1.0).contains(&self.adaptive_step_random_probability) {
            return Err(GAError::Configuration(
                "adaptive_step_random_probability must be in [0, 1]".into(),
            ));
        }
        if self
            .adaptive_step_min_success_rate
            .is_some_and(|rate| !(rate > 0.0 && rate <= 0.2))
        {
            return Err(GAError::Configuration(
                "adaptive_step_min_success_rate must be in (0, 0.2]".into(),
            ));
        }
        if !(self.crossover_blx_alpha.is_finite() && self.crossover_blx_alpha >= 0.0) {
            return Err(GAError::Configuration(
                "crossover_blx_alpha must be finite and not negative".into(),
            ));
        }
        if self.crossover_min_probability > self.crossover_max_probability {
            return Err(GAError::Configuration(
                "crossover probability interval is reversed".into(),
            ));
        }
        if self.mutation_credit_window == 0 {
            return Err(GAError::Configuration(
                "mutation credit window must be > 0".into(),
            ));
        }
        if self.population_mutation_rates.is_empty()
            || self
                .gene_mutation_rates
                .as_ref()
                .is_some_and(|rates| rates.is_empty() || rates.contains(&GeneMutationRate::Mixed))
            || self
                .mutation_operators
                .as_ref()
                .is_some_and(|ops| ops.is_empty() || ops.contains(&Mutation::Mixed))
        {
            return Err(GAError::Configuration(
                "mutation compositions require concrete operators".into(),
            ));
        }
        if !(1..=65_536).contains(&self.max_attempt_no) {
            return Err(GAError::Configuration(
                "max_attempt_no must be in 1..=65536".into(),
            ));
        }
        if self
            .mutation_focus_generations
            .is_some_and(|x| !x.is_finite() || x <= 0.0)
        {
            return Err(GAError::Configuration(
                "mutation_focus_generations must be positive".into(),
            ));
        }
        if !(0.0..=100.0).contains(&self.adaptive_immigration_percentage)
            || !self.adaptive_immigration_percentage.is_finite()
        {
            return Err(GAError::Configuration(
                "adaptive immigration percentage must be 0..100".into(),
            ));
        }
        if self.reliability_refresh_patience == Some(0)
            || self.reliability_restart_after_refreshes == Some(0)
        {
            return Err(GAError::Configuration(
                "reliability refresh/restart intervals must be positive".into(),
            ));
        }
        if !self.reliability_refresh_percentage.is_finite()
            || !(0.0..=100.0).contains(&self.reliability_refresh_percentage)
        {
            return Err(GAError::Configuration(
                "reliability refresh percentage must be 0..100".into(),
            ));
        }
        if self.max_evaluations == Some(0) {
            return Err(GAError::Configuration(
                "evaluation budget must be > 0".into(),
            ));
        }
        if self.evaluation_threads == Some(0) {
            return Err(GAError::Configuration(
                "evaluation_threads must be at least 1".into(),
            ));
        }
        if self.exit_criterion == ExitCriterion::Evaluations && self.max_evaluations.is_none() {
            return Err(GAError::Configuration(
                "exit criterion Evaluations requires max_evaluations > 0".into(),
            ));
        }
        if self.upstream_budget_semantics
            && self
                .max_evaluations
                .is_some_and(|budget| budget < self.population_size)
        {
            return Err(GAError::Configuration(format!(
                "max_evaluations ({}) must not be lower than the population size ({}), \
                 because the initial population alone would exceed the budget",
                self.max_evaluations.unwrap_or(0),
                self.population_size
            )));
        }
        if self.immigration_number >= self.keep_count() {
            return Err(GAError::Configuration(
                "immigration_number must leave at least one elite".into(),
            ));
        }
        for (name, method, available) in [
            (
                "parent_selection",
                self.parent_selection.into(),
                self.keep_count() - self.immigration_number,
            ),
            (
                "offspring_mutation_sampling",
                self.offspring_mutation_sampling,
                self.population_size,
            ),
        ] {
            if matches!(method, Sampling::Tournament(size) if size != 0 && (size < 2 || size > available))
            {
                return Err(GAError::Configuration(format!(
                    "{name} tournament group must be zero (automatic) or in 2..={available}"
                )));
            }
        }
        if self.gene_mutation_sampling == Sampling::Tournament(1) {
            return Err(GAError::Configuration(
                "gene tournament group must be zero (automatic) or at least two".into(),
            ));
        }
        if matches!(
            self.exit_criterion,
            ExitCriterion::RequestedCost | ExitCriterion::RequestedRankingCost
        ) && !self.requested_cost.is_finite()
        {
            return Err(GAError::Configuration(
                "requested_cost must be finite".into(),
            ));
        }
        if self.adaptive_immigration_patience == Some(0)
            || self.stagnation_restart_patience == Some(0)
            || self
                .min_std_dev_decay_generations
                .is_some_and(|x| !x.is_finite() || x <= 0.0)
        {
            return Err(GAError::Configuration(
                "patience and decay intervals must be positive".into(),
            ));
        }
        if !self.constraint_penalty_weight.is_finite()
            || self.constraint_penalty_weight <= 0.0
            || self.constraint_penalty_weight > 1e100
        {
            return Err(GAError::Configuration(
                "constraint penalty weight must be in (0, 1e100]".into(),
            ));
        }
        if !self.normal_mutation_min_std_dev.is_finite()
            || !self.normal_mutation_max_std_dev.is_finite()
            || self.normal_mutation_min_std_dev < 0.0
            || self.normal_mutation_max_std_dev > 1.0
            || self.normal_mutation_max_std_dev <= self.normal_mutation_min_std_dev
        {
            return Err(GAError::Configuration(
                "invalid normal mutation deviations".into(),
            ));
        }
        if self.acceptable_cost.is_some_and(|x| !x.is_finite()) {
            return Err(GAError::Configuration(
                "acceptable_cost must be finite".into(),
            ));
        }
        if let Some(rho) = self.mixed_random_share {
            if !rho.is_finite() || !(0.0..=1.0).contains(&rho) {
                return Err(GAError::Configuration(
                    "mixed_random_share must be in [0, 1]".into(),
                ));
            }
        }
        if self.constraint_handling == Some(ConstraintMethod::Epsilon)
            && self.number_of_generations.is_none()
        {
            return Err(GAError::Configuration(
                "epsilon constraint ranking requires a generation limit".into(),
            ));
        }
        if !self.reliability_mode
            && (self.discrete_certification
                || self.reliability_refresh_patience.is_some()
                || self.reliability_restart_after_refreshes.is_some()
                || self.stagnation_restart_patience.is_some())
        {
            return Err(GAError::Configuration(
                "certification and reliability refresh require reliability_mode".into(),
            ));
        }
        if self.reliability_restart_after_refreshes.is_some()
            && (self.reliability_refresh_patience.is_none()
                || self.reliability_refresh_percentage == 0.0)
        {
            return Err(GAError::Configuration(
                "restart after refreshes requires an enabled refresh interval and percentage"
                    .into(),
            ));
        }
        if self.reliability_mode && self.max_evaluations.is_none() {
            return Err(GAError::Configuration(
                "reliability_mode requires max_evaluations".into(),
            ));
        }
        if self.reliability_mode && self.acceptable_cost.is_none() {
            return Err(GAError::Configuration(
                "reliability_mode requires acceptable_cost".into(),
            ));
        }
        if self.elite_reevaluation > self.keep_count() {
            return Err(GAError::Configuration(format!(
                "elite_reevaluation ({}) must not exceed the number of elites ({})",
                self.elite_reevaluation,
                self.keep_count()
            )));
        }
        if self.elite_reevaluation > 0 && (self.cache_evaluations || self.reliability_mode) {
            return Err(GAError::Configuration(
                "elite_reevaluation is not supported with cache_evaluations or reliability_mode"
                    .into(),
            ));
        }
        if !(0.0..=1.0).contains(&self.learned_coordinates_probability) {
            return Err(GAError::Configuration(
                "learned_coordinates_probability must be in [0, 1]".into(),
            ));
        }
        if self.elite_reevaluation_on_noise && self.elite_reevaluation == 0 {
            return Err(GAError::Configuration(
                "elite_reevaluation_on_noise requires elite_reevaluation".into(),
            ));
        }
        if self.median_of_repeats
            && self.elite_reevaluation == 0
            && self.final_reevaluation.is_none()
        {
            return Err(GAError::Configuration(
                "median_of_repeats requires elite_reevaluation or final_reevaluation".into(),
            ));
        }
        if let Some(re) = &self.final_reevaluation {
            let budget = self.max_evaluations.ok_or_else(|| {
                GAError::Configuration("final_reevaluation requires max_evaluations".into())
            })?;
            re.validate(budget).map_err(GAError::Configuration)?;
            if self.discrete_certification {
                return Err(GAError::Configuration(
                    "final_reevaluation is not supported with discrete_certification".into(),
                ));
            }
        }
        Ok(())
    }
    pub(crate) fn resolved_mutations(&self) -> &[Mutation] {
        self.mutation_operators.as_deref().unwrap_or_else(|| {
            if self.mutation == Mutation::Mixed {
                &[Mutation::Random, Mutation::Normal]
            } else {
                std::slice::from_ref(&self.mutation)
            }
        })
    }

    pub(crate) fn keep_count(&self) -> usize {
        let abandoned = round_ties_even(
            self.population_size as f64 * (1.0 - self.keep_elitism_percentage / 100.0),
        );
        self.population_size - abandoned as usize
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub values: Vec<f64>,
    pub objective: f64,
    pub violation: f64,
    pub score: f64,
    pub selection_key: f64,
    /// A finite ranking surrogate may be valid without a complete evaluation.
    pub valid: bool,
    pub evaluation_complete: bool,
    pub parent_distance: f64,
    pub immigrant: bool,
    /// `(objective, violation)` of every complete measurement; filled from the
    /// first repeated one ([`Options::elite_reevaluation`]), empty otherwise.
    pub repeats: Vec<(f64, f64)>,
    /// Of a new child of [`Options::learned_coordinates_probability`], until it
    /// has been learned from: its step and its better parent.
    pub learned: Option<Box<crate::mating::Lesson>>,
}
impl Candidate {
    pub fn new(values: Vec<f64>) -> Self {
        Self {
            values,
            objective: f64::NAN,
            violation: f64::INFINITY,
            score: f64::INFINITY,
            selection_key: f64::INFINITY,
            valid: false,
            evaluation_complete: false,
            parent_distance: 1.0,
            immigrant: false,
            repeats: Vec::new(),
            learned: None,
        }
    }
    pub fn feasible(&self) -> bool {
        self.valid && self.evaluation_complete && self.violation == 0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Quality classification of the returned solution; see
/// [`RunResult::solution_status`].
pub enum SolutionStatus {
    /// A valid evaluation met `acceptable_cost`.
    Acceptable,
    /// A valid feasible evaluation exists, but none met `acceptable_cost`.
    Feasible,
    /// Only infeasible valid evaluations exist.
    Infeasible,
    /// No valid evaluation was retained at all.
    NoValidEvaluation,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Why the run stopped; see [`RunResult::termination_reason`].
pub enum Termination {
    /// `acceptable_cost` was reached.
    AcceptableTarget,
    /// The `max_evaluations` budget was used up.
    EvaluationBudget,
    /// The independent physical call budget was used up (scenario objectives).
    PhysicalBudget,
    /// `number_of_generations` was reached.
    GenerationLimit,
    /// `max_attempt_no` consecutive generations without improvement under the
    /// `AverageCost`/`MinimumCost` exit criterion (non-reliability mode).
    /// [`Options::stagnation_restart_patience`] triggers restarts, never this
    /// termination reason.
    Stagnation,
    /// `requested_cost` was reached by a verified feasible candidate.
    RequestedCost,
    /// `requested_cost` was reached in the selection ranking.
    RequestedRankingCost,
    /// The wall-clock `timeout` expired.
    Timeout,
    /// No valid evaluation was retained.
    NoValidEvaluations,
    /// 20 consecutive generations passed without a single charged evaluation (a
    /// cache-hit-only streak with [`Options::cache_evaluations`], or a generation
    /// that attempts no evaluation at all with the cache off — see
    /// [`ExitCriterion::Evaluations`]).
    NoProgress,
    /// The external exit callback (or a hooks `exit`) requested a stop.
    ExternalStop,
    /// The discrete grid was fully attempted under the budget.
    DiscreteSpaceExhausted,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Non-fatal warnings collected in [`RunResult::warnings`]. The enum is not
/// `#[non_exhaustive]`; new variants may be added in any release, so downstream
/// code that matches on it should include a wildcard arm.
pub enum RunWarning {
    /// A boundary probe returned a non-finite value and was discarded.
    InvalidBoundaryProbe,
    /// Discrete certification could not run (e.g. budget or timeout hit first).
    DiscreteCertificationUnavailable,
    /// The run ended because of the wall-clock timeout.
    Timeout,
    /// Every `final_reevaluation` sample was served from the evaluation cache
    /// (`cache_evaluations` was on and all top-k points were already cached):
    /// the phase charged no objective calls
    /// ([`FinalReevaluationReport::evaluations`] is 0), so on a noisy objective
    /// it measured no new information and the winner is the cached best.
    FinalReevaluationAllCacheHits,
}

/// Native telemetry. A listener runs synchronously on the optimizer thread.
#[derive(Clone, Copy, Debug)]
pub enum RunEvent<'a> {
    /// End of a generation boundary, with all calls of the generation charged.
    Generation {
        /// Completed generation number (the initial population is generation 0).
        number: usize,
        /// Objective calls charged so far, including boundary probes.
        objective_evaluations: usize,
        /// Best score of the generation, when at least one candidate is valid.
        best_score: Option<f64>,
    },
    /// The run finished; carries the final [`RunResult`].
    Finished(&'a RunResult),
}

/// Why the parallel batch evaluation path was not used although
/// [`Options::evaluation_threads`] requested more than one thread; reported in
/// [`RunResult::evaluation_threads_fallback`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvaluationThreadsFallback {
    /// The objective is not a shared callback ([`GA::new_shared`](crate::GA::new_shared) /
    /// [`GA::try_new_shared`](crate::GA::try_new_shared)); only `Fn + Sync`
    /// objectives can be evaluated on worker threads.
    ObjectiveNotShareable,
    /// A non-legacy `mutation_operator_policy` is active; the batch path
    /// requires the legacy policy to stay bit-identical.
    OperatorPolicyActive,
    /// `acceptable_cost` is set; the batch path requires it to be `None`.
    AcceptableCostSet,
}

/// Full outcome of one [`GA::execute`](crate::GA::execute) run.
///
/// # Examples
///
/// ```
/// use gadapt::{GA, SolutionStatus};
/// let mut ga = GA::new(|xs: &[f64]| (xs[0] - 2.0).powi(2));
/// ga.add(-5.0, 5.0, None).unwrap();
/// ga.options.max_evaluations = Some(1_000);
/// ga.options.acceptable_cost = Some(0.01);
/// let result = ga.execute().unwrap();
/// assert!(result.success);
/// assert!(result.objective_evaluations <= 1_000);
/// assert!(result.best_objective.is_some_and(|f| f.is_finite()));
/// assert!(matches!(
///     result.solution_status,
///     SolutionStatus::Acceptable | SolutionStatus::Feasible
/// ));
/// assert!(!result.min_cost_per_generation.is_empty());
/// ```
#[derive(Clone, Debug)]
pub struct RunResult {
    /// At least one valid evaluation was retained. See solution_status for quality.
    pub success: bool,
    /// Non-fatal warnings raised during the run.
    pub warnings: Vec<RunWarning>,
    /// Initial candidates admitted after an evaluation attempt or complete
    /// cache hit. An initializer refused at the deadline is not included.
    pub initial_population: Option<Vec<Vec<f64>>>,
    /// Times an invalid initial candidate had to be resampled.
    pub invalid_population_resamples: usize,
    /// Decision-variable values of the returned best candidate, in
    /// registration order.
    pub result_values: Vec<f64>,
    /// Best selection score among valid candidates (lower ranks first).
    pub min_cost: Option<f64>,
    /// Original objective value of the returned best candidate: the best
    /// (feasible before infeasible; among feasible the lower objective, among
    /// infeasible the smaller violation, ties broken by the objective only in
    /// reliability mode) over every
    /// complete valid search evaluation of the run, cache hits included, so a
    /// later generation never loses it. The two boundary probes
    /// ([`Options::probe_cost_function`]) take part only when
    /// [`Options::reliability_mode`] is on or [`Options::acceptable_cost`] is
    /// set. With [`Options::final_reevaluation`] it is the winner's mean over its
    /// re-evaluation samples instead.
    pub best_objective: Option<f64>,
    /// Constraint violation of the returned candidate.
    pub best_violation: Option<f64>,
    /// The returned candidate is feasible (complete evaluation, zero violation).
    pub feasible: bool,
    /// The returned candidate met `acceptable_cost`.
    pub acceptable: bool,
    /// Quality classification of the returned solution.
    pub solution_status: SolutionStatus,
    /// Why the run stopped.
    pub termination_reason: Termination,
    /// Generations completed after the initial population.
    pub number_of_iterations: usize,
    /// Best score after each generation (the initial population is the first item).
    pub min_cost_per_generation: Vec<f64>,
    /// Per-operator credit statistics, when an operator credit policy is active.
    pub operator_credit_summary: Option<Vec<OperatorCreditSummary>>,
    /// Paired baseline evaluations that were both charged to the budget and
    /// valid (paired credit assignment); a charged but invalid baseline is
    /// not counted here. The Python reference's `paired_evaluations` counter
    /// has the same rule — a non-finite or unpaid baseline is counted as
    /// `paired_abandoned` instead.
    pub paired_baseline_evaluations: usize,
    /// Paired trials that stayed incomplete.
    pub paired_incomplete_trials: usize,
    /// Physical (verified-call-rate) arm credit, when a bandit policy is active.
    pub physical_operator_credit: Option<Vec<crate::PhysicalArmSummary>>,
    /// Scenario accounting summary, for scenario objectives.
    pub scenario_summary: Option<crate::ScenarioRunSummary>,
    /// Verified objective calls counted by the independent evaluation counter.
    pub verified_callback_calls: Option<usize>,
    /// Independently counted physical calls made during this execution.
    /// None indicates that no physical counter is configured.
    pub physical_evaluations: Option<usize>,
    /// Total objective calls charged, including boundary probes (unless
    /// `upstream_budget_semantics` skips them) and failed calls.
    pub objective_evaluations: usize,
    /// Calls that produced a complete valid evaluation.
    pub valid_objective_evaluations: usize,
    /// Calls rejected as invalid (callback error or non-finite result).
    pub invalid_objective_evaluations: usize,
    /// Objective requests served from the evaluation cache.
    pub cached_objective_requests: usize,
    /// Completed replacement cohorts; a partial interrupted restart is excluded.
    pub reliability_restarts: usize,
    /// Refresh operations with at least one attempted or cached replacement.
    pub stagnation_refreshes: usize,
    /// Whether a discrete (grid) search pass was applied.
    pub discrete_search_applied: bool,
    /// Number of points in the effective discrete grid. Set only when the
    /// discrete certification search was applied (`discrete_search_applied`),
    /// which requires all variables to be discrete; `None` otherwise.
    pub discrete_space_size: Option<usize>,
    /// Grid points with at least one charged evaluation attempt. A partial
    /// scenario batch counts as an attempted point, not a complete objective.
    pub discrete_points_checked: Option<usize>,
    /// All grid points were attempted; this alone is not an absence proof.
    pub discrete_space_exhausted: Option<bool>,
    /// Every point has a distinct, complete valid evaluation and no target
    /// was found. A timeout or unknown observation cannot supply missing proof.
    /// Absence is scoped to the declared finite grid and assumes a stationary,
    /// deterministic objective; this flag cannot establish those assumptions.
    pub discrete_absence_certified: Option<bool>,
    /// Admitted non-restart immigrants, including paid failures and cache hits.
    pub immigration_events: usize,
    /// Duplicate admissions after the bounded crossover or mutation retries.
    pub duplicate_fallbacks: usize,
    /// Seed used for this run (copied from [`Options::seed`]).
    pub seed: u64,
    /// Upstream-named total number of cost-function evaluations (the same value as
    /// `objective_evaluations`; includes the two boundary probes when
    /// `probe_cost_function` is enabled, unless `upstream_budget_semantics` skips them).
    pub number_of_evaluations: usize,
    /// Cumulative number of evaluations after each generation, aligned with
    /// `min_cost_per_generation` (the initial population is the first item).
    pub number_of_evaluations_per_generation: Vec<usize>,
    /// Report of the opt-in final re-evaluation ([`Options::final_reevaluation`]);
    /// `None` when the option is disabled. When a winner exists, `result_values`,
    /// `best_objective` and `best_violation` describe the winner and
    /// `best_objective` is its mean over the re-evaluation samples (the honest
    /// estimate of a noisy objective), which can exceed the best single observed
    /// value of the search phase.
    pub final_reevaluation: Option<FinalReevaluationReport>,
    /// Number of threads that actually evaluated objective calls in this run:
    /// `1` means the sequential path. When [`Options::evaluation_threads`]
    /// requested more than one thread and the parallel batch path was eligible
    /// and at least one batch was dispatched, this is that requested thread
    /// count (an upper bound: a batch smaller than the thread count occupies
    /// fewer threads);
    /// otherwise `1` (default flow, `Some(1)`, ineligible configurations, or a
    /// run that never reached a batch, e.g. the discrete-certification path).
    pub evaluation_threads_used: usize,
    /// Why a request for more than one evaluation thread
    /// ([`Options::evaluation_threads`] > 1) fell back to the sequential path;
    /// `None` when no fallback happened.
    pub evaluation_threads_fallback: Option<EvaluationThreadsFallback>,
}

/// Error type of [`GA`](crate::GA) and of the scenario/bandit adapters.
///
/// # Examples
///
/// ```
/// use gadapt::{GA, GAError};
/// // Invalid configuration: rejected before any objective call.
/// let mut ga = GA::new(|xs: &[f64]| xs[0]);
/// ga.add(-1.0, 1.0, None).unwrap();
/// ga.options.population_size = 3; // must be in 4..=65536
/// assert!(matches!(
///     ga.execute().unwrap_err(),
///     GAError::Configuration(_)
/// ));
///
/// // An objective panic becomes a typed error with the opt-in enabled.
/// let mut ga = GA::new(|_: &[f64]| panic!("boom"));
/// ga.add(0.0, 1.0, None).unwrap();
/// ga.options.catch_objective_panics = true;
/// ga.options.max_evaluations = Some(10);
/// match ga.execute() {
///     Err(GAError::ObjectivePanic { evaluations, .. }) => assert!(evaluations <= 10),
///     other => panic!("expected GAError::ObjectivePanic, got {other:?}"),
/// }
/// ```
#[derive(Debug)]
pub enum GAError {
    /// Invalid configuration or invalid user input, rejected before any
    /// objective call (or before recording an observation).
    Configuration(String),
    /// Evaluation-time failure: broken physical accounting (a counter that does
    /// not advance exactly once per call) or an inconsistent observation.
    Evaluation(String),
    /// The objective callback panicked while [`Options::catch_objective_panics`]
    /// was enabled. The run aborted at that call: the panicking call was charged
    /// to the evaluation budget and no further objective call was made, so
    /// `evaluations` never exceeds [`Options::max_evaluations`] when one is set.
    /// Returned by [`GA::execute`](crate::GA::execute) in place of a propagating
    /// panic; with the option disabled (the default) the panic propagates instead.
    ObjectivePanic {
        /// Panic payload message; `&str` and `String` payloads are extracted,
        /// any other payload reports a generic text.
        message: String,
        /// Objective evaluations charged when the panic was caught, including
        /// the panicking call.
        evaluations: usize,
    },
}
impl fmt::Display for GAError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration(x) => write!(f, "invalid GAdapt configuration: {x}"),
            Self::Evaluation(x) => write!(f, "GAdapt evaluation error: {x}"),
            Self::ObjectivePanic {
                message,
                evaluations,
            } => {
                write!(
                    f,
                    "objective panicked after {evaluations} evaluations: {message}"
                )
            }
        }
    }
}
impl std::error::Error for GAError {}

#[cfg(test)]
mod decimal_tests {
    use super::*;

    fn compare(value: f64, decimals: usize) {
        if let Some(actual) = guarded_decimal_round(value, decimals) {
            let expected: f64 = format!("{value:.decimals$}").parse().unwrap();
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "{value:?}, {decimals}"
            );
        }
    }

    #[test]
    fn decimal_fast_path_matches_formatting_near_halfway_and_scale_boundaries() {
        for decimals in 0..=16 {
            let scale = 10.0_f64.powi(decimals as i32);
            for integer in [
                -4_503_599_627_370_496.0,
                -267.0,
                -2.0,
                -1.0,
                0.0,
                1.0,
                2.0,
                267.0,
                4_503_599_627_370_496.0,
            ] {
                for value in [integer / scale, (integer + 0.5) / scale] {
                    for bits in [
                        value.to_bits().saturating_sub(1),
                        value.to_bits(),
                        value.to_bits().saturating_add(1),
                    ] {
                        compare(f64::from_bits(bits), decimals);
                    }
                }
            }
            for value in [
                0.0,
                -0.0,
                f64::from_bits(1),
                -f64::from_bits(1),
                f64::MAX,
                -f64::MAX,
                2.675,
                -2.675,
            ] {
                compare(value, decimals);
            }
        }
        assert!(guarded_decimal_round(2.675, 2).is_none());
        assert!(guarded_decimal_round(-2.675, 2).is_none());
        assert!(guarded_decimal_round(0.5, 0).is_none());
        assert_eq!(guarded_decimal_round(0.3, 1), Some(0.3));
        assert_eq!(
            guarded_decimal_round(-0.0, 1).unwrap().to_bits(),
            (-0.0_f64).to_bits()
        );
    }

    #[test]
    fn decimal_fast_path_matches_previous_oracle_for_deterministic_float_samples() {
        let mut rng = crate::Rng::new(0x00de_c1a1);
        let mut accepted = 0;
        for _ in 0..20_000 {
            let word = rng.next_u64();
            for value in [f64::from_bits(word), (word as i64 as f64) * 1e-16] {
                for decimals in 0..=15 {
                    if guarded_decimal_round(value, decimals).is_some() {
                        accepted += 1;
                    }
                    compare(value, decimals);
                }
            }
        }
        assert!(accepted > 100_000);
    }
}

#[cfg(test)]
mod v2_option_tests {
    use super::*;

    #[test]
    fn mixed_random_share_validates_to_the_unit_interval() {
        let base = Options::default();
        assert!(base.validate().is_ok());
        assert_eq!(base.mixed_random_share, None);
        assert_eq!(base.gene_count_bound, GeneCountBound::Code);
        for ok in [0.0, 1.0 / 3.0, 1.0] {
            let options = Options {
                mixed_random_share: Some(ok),
                ..base.clone()
            };
            assert!(options.validate().is_ok(), "{ok}");
        }
        for bad in [
            -1e-9,
            1.0 + 1e-9,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            let options = Options {
                mixed_random_share: Some(bad),
                ..base.clone()
            };
            assert!(options.validate().is_err(), "{bad}");
        }
        let proportional = Options {
            gene_count_bound: GeneCountBound::UncappedProportional,
            ..base.clone()
        };
        assert!(proportional.validate().is_ok());
    }
}

#[cfg(test)]
mod round_ties_even_tests {
    use super::round_ties_even;

    #[test]
    fn exact_halves_round_to_the_even_neighbor_on_both_sides_of_zero() {
        // Positive halves (the historical, unchanged behavior).
        assert_eq!(round_ties_even(0.5), 0.0);
        assert_eq!(round_ties_even(1.5), 2.0);
        assert_eq!(round_ties_even(2.5), 2.0);
        assert_eq!(round_ties_even(3.5), 4.0);
        assert_eq!(round_ties_even(10.5), 10.0);
        // Negative halves must also go to the even neighbor, not away from
        // zero like `f64::round`: -0.5 -> -0.0, -1.5 -> -2.0, -2.5 -> -2.0.
        assert_eq!(round_ties_even(-0.5).to_bits(), (-0.0f64).to_bits());
        assert_eq!(round_ties_even(-1.5), -2.0);
        assert_eq!(round_ties_even(-2.5), -2.0);
        assert_eq!(round_ties_even(-3.5), -4.0);
        assert_eq!(round_ties_even(-10.5), -10.0);
    }

    #[test]
    fn non_half_values_keep_round_half_away_from_zero() {
        assert_eq!(round_ties_even(0.4), 0.0);
        assert_eq!(round_ties_even(0.6), 1.0);
        assert_eq!(round_ties_even(2.4), 2.0);
        assert_eq!(round_ties_even(2.6), 3.0);
        assert_eq!(round_ties_even(-0.4), 0.0);
        assert_eq!(round_ties_even(-0.6), -1.0);
        assert_eq!(round_ties_even(-2.4), -2.0);
        assert_eq!(round_ties_even(-2.6), -3.0);
        assert_eq!(round_ties_even(0.0), 0.0);
        assert_eq!(round_ties_even(-0.0).to_bits(), (-0.0f64).to_bits());
        assert_eq!(round_ties_even(7.0), 7.0);
        assert_eq!(round_ties_even(-7.0), -7.0);
    }
}

#[cfg(test)]
mod mean_tests {
    use super::{finite_mean, finite_median, mean_violation};

    #[test]
    fn finite_median_takes_the_middle_and_does_not_overflow() {
        assert!(finite_median(&[]).is_nan());
        assert_eq!(finite_median(&[5.0]), 5.0);
        assert_eq!(finite_median(&[9.0, -1e300, 2.0]), 2.0);
        assert_eq!(finite_median(&[8.0, 1.0, 1e300, 2.0]), 5.0);
        assert_eq!(finite_median(&[f64::MAX, f64::MAX]), f64::MAX);
        assert_eq!(finite_median(&[f64::MAX, -f64::MAX]), 0.0);
        // The input is not reordered.
        let values = [3.0, 1.0, 2.0];
        assert_eq!(finite_median(&values), 2.0);
        assert_eq!(values, [3.0, 1.0, 2.0]);
    }

    #[test]
    fn finite_mean_does_not_overflow() {
        assert_eq!(finite_mean(&[f64::MAX, f64::MAX]), f64::MAX);
        assert_eq!(
            finite_mean(&[f64::MAX, -f64::MAX, f64::MAX]),
            f64::MAX / 3.0
        );
        assert!(finite_mean(&[]).is_nan());
        // Ordinary case keeps the plain `sum / n` bits.
        assert_eq!(finite_mean(&[1.0, 2.0, 4.0]), 7.0 / 3.0);
    }

    #[test]
    fn mean_violation_never_hides_a_positive_sample() {
        let tiny = f64::from_bits(1);
        assert_eq!(mean_violation(&[0.0, tiny]), tiny);
        assert!(mean_violation(&[0.0, tiny]) > 0.0);
        assert_eq!(mean_violation(&[0.0, 0.0]), 0.0);
        assert_eq!(mean_violation(&[1.0, 3.0]), 2.0);
    }
}
