//! Fuzz-style robustness test over random combinations of the public
//! `Options` fields (fixed seeds, own splitmix64 PRNG, no new dependencies).
//!
//! For thousands of pseudo-random `Options` combinations — including edge and
//! nonsense values (0, negative, NaN, +-inf, empty operator lists, huge
//! populations and budgets) — this file checks the industrial guarantees from
//! README.md and the rustdoc of `gadapt`:
//!
//! 1. an invalid configuration makes `GA::execute` return
//!    `Err(GAError::Configuration)` before any objective call, never a panic
//!    (the single exception is the fitness-kind / `constraint_handling`
//!    mismatch, detected at the first charged call — see
//!    `is_fitness_kind_mismatch`);
//! 2. a valid configuration runs under a small `max_evaluations` budget without
//!    panicking, never calls the objective more than the budget (and exactly the
//!    budget when the run ends on `Termination::EvaluationBudget`), and returns
//!    final values inside the declared variable domains;
//! 3. the same seed reproduces the same run bit-for-bit;
//! 4. objectives returning NaN/+-inf and panicking objectives behave as
//!    documented, with and without `Options::catch_objective_panics`.
//!
//! `tests/robustness_api.rs` covers fixed scenarios (budgets, domains, exit
//! criteria, portfolio); `tests/objective_panic_opt_in.rs` covers the panic
//! opt-in in depth. This file covers the *combinatorial* `Options` space. All
//! arithmetic avoids libm, so results do not depend on platform math; bit
//! comparisons are always between two runs in the same test process.
use gadapt::{
    CompensatoryMode, ConstraintMethod, Crossover, CrossoverProbabilityPolicy, DiversityMetric,
    ExitCriterion, Fitness, GAError, GeneCountBound, GeneMutationRate, GeneMutationSelection,
    Mutation, MutationCredit, MutationCreditAssignment, MutationOperatorPolicy,
    OffspringMutationSelection, Options, ParentSelection, PopulationMutationRate, RunResult,
    Sampling, SolutionStatus, Termination, Variable, GA,
};
use std::cell::{Cell, RefCell};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Deterministic PRNG (splitmix64), no external crates
// ---------------------------------------------------------------------------

struct SplitMix64(u64);
impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }
}

fn pick<'a, T>(rng: &mut SplitMix64, items: &'a [T]) -> &'a T {
    &items[rng.below(items.len() as u64) as usize]
}

// ---------------------------------------------------------------------------
// Value pools: defaults, edge cases, nonsense values
// ---------------------------------------------------------------------------

const POP: &[usize] = &[
    4,
    5,
    8,
    16,
    32,
    64,
    100,
    1_000,
    65_536,
    0,
    1,
    3,
    65_537,
    usize::MAX,
];
const PCT: &[f64] = &[
    0.0,
    25.0,
    50.0,
    75.0,
    100.0,
    0.0001,
    99.9999,
    -1.0,
    100.1,
    f64::NAN,
    f64::INFINITY,
    f64::NEG_INFINITY,
];
const PROB: &[f64] = &[
    0.0,
    0.1,
    0.5,
    0.9,
    1.0,
    -0.1,
    1.1,
    f64::NAN,
    f64::INFINITY,
    f64::NEG_INFINITY,
];
const FRAC: &[f64] = &[0.0, 0.2, 0.5, 1.0, -0.5, 1.5, f64::NAN, f64::INFINITY];
const STD: &[f64] = &[
    0.0,
    0.001,
    0.1,
    0.6,
    1.0,
    -0.1,
    1.1,
    f64::NAN,
    f64::INFINITY,
    f64::NEG_INFINITY,
];
const COST: &[f64] = &[
    f64::MAX,
    0.0,
    -1.0,
    1.0,
    1e9,
    -1e9,
    f64::NAN,
    f64::INFINITY,
    f64::NEG_INFINITY,
];
const PENALTY: &[f64] = &[
    1.0,
    1000.0,
    1e100,
    0.0,
    -5.0,
    1e101,
    f64::NAN,
    f64::INFINITY,
];
const OPT_USIZE: &[Option<usize>] = &[
    None,
    Some(0),
    Some(1),
    Some(2),
    Some(3),
    Some(4),
    Some(8),
    Some(64),
    Some(65_536),
    Some(usize::MAX),
];
const WINDOW: &[usize] = &[1, 2, 64, 1_000, 0, usize::MAX];
const GENS: &[Option<usize>] = &[
    None,
    Some(0),
    Some(1),
    Some(2),
    Some(5),
    Some(200),
    Some(1_000),
    Some(usize::MAX),
];
const ACCEPT: &[Option<f64>] = &[
    None,
    Some(0.0),
    Some(1.0),
    Some(-1.0),
    Some(1e9),
    Some(f64::NAN),
    Some(f64::INFINITY),
];
const POS_GEN: &[Option<f64>] = &[
    None,
    Some(1.0),
    Some(10.0),
    Some(1e9),
    Some(0.0),
    Some(-1.0),
    Some(f64::NAN),
    Some(f64::INFINITY),
];
const PATIENCE: &[Option<usize>] = &[None, Some(1), Some(5), Some(0), Some(usize::MAX)];
const ATTEMPT: &[usize] = &[1, 2, 3, 100, 65_536, 0, 65_537, usize::MAX];
const IMMIG: &[usize] = &[0, 1, 2, 8, 100, usize::MAX];
const SHARE: &[Option<f64>] = &[
    None,
    Some(0.0),
    Some(0.33),
    Some(0.5),
    Some(1.0),
    Some(-0.1),
    Some(1.5),
    Some(f64::NAN),
];
const TIMEOUTS: &[Option<Duration>] = &[
    None,
    Some(Duration::ZERO),
    Some(Duration::from_millis(1)),
    Some(Duration::from_secs(600)),
];

const PARENT_SEL: &[ParentSelection] = &[
    ParentSelection::Roulette,
    ParentSelection::Tournament(0),
    ParentSelection::Tournament(1),
    ParentSelection::Tournament(2),
    ParentSelection::Tournament(8),
    ParentSelection::Tournament(usize::MAX),
    ParentSelection::Random,
    ParentSelection::TopToBottom,
];
const SAMPLING: &[Sampling] = &[
    Sampling::Roulette,
    Sampling::Tournament(0),
    Sampling::Tournament(1),
    Sampling::Tournament(2),
    Sampling::Tournament(8),
    Sampling::Tournament(usize::MAX),
    Sampling::Random,
    Sampling::TopToBottom,
];
const CROSSOVER: &[Crossover] = &[
    Crossover::Blending,
    Crossover::Uniform,
    Crossover::Differential,
];
const XPROB_POLICY: &[CrossoverProbabilityPolicy] = &[
    CrossoverProbabilityPolicy::Fixed,
    CrossoverProbabilityPolicy::CostDiversity,
    CrossoverProbabilityPolicy::ColumnarDiversity,
    CrossoverProbabilityPolicy::Mixed,
    CrossoverProbabilityPolicy::FixedAndCostDiversity,
    CrossoverProbabilityPolicy::FixedAndColumnarDiversity,
    CrossoverProbabilityPolicy::All,
];
const MUTATION: &[Mutation] = &[
    Mutation::Random,
    Mutation::Normal,
    Mutation::Mixed,
    Mutation::FixedNormal,
    Mutation::CostDiversityNormal,
    Mutation::ExtremePointed,
];
const MUT_OPS: &[&[Mutation]] = &[
    &[],
    &[Mutation::Random],
    &[Mutation::Normal],
    &[Mutation::Mixed],
    &[Mutation::Random, Mutation::Normal],
    &[
        Mutation::Random,
        Mutation::Normal,
        Mutation::FixedNormal,
        Mutation::CostDiversityNormal,
        Mutation::ExtremePointed,
    ],
];
const PMR: &[&[PopulationMutationRate]] = &[
    &[],
    &[PopulationMutationRate::Random],
    &[PopulationMutationRate::Strict],
    &[PopulationMutationRate::CostDiversity],
    &[PopulationMutationRate::ColumnarDiversity],
    &[
        PopulationMutationRate::Random,
        PopulationMutationRate::Strict,
        PopulationMutationRate::CostDiversity,
        PopulationMutationRate::ColumnarDiversity,
    ],
];
const OFFSPRING_SEL: &[OffspringMutationSelection] = &[
    OffspringMutationSelection::Random,
    OffspringMutationSelection::ParentStructuralDiversity,
    OffspringMutationSelection::ParentCostDiversity,
    OffspringMutationSelection::ParentDiversity,
    OffspringMutationSelection::Mixed,
];
const GENE_RATE: &[GeneMutationRate] = &[
    GeneMutationRate::Random,
    GeneMutationRate::Strict,
    GeneMutationRate::ColumnarDiversity,
    GeneMutationRate::Mixed,
];
const GENE_RATES: &[&[GeneMutationRate]] = &[
    &[],
    &[GeneMutationRate::Random],
    &[
        GeneMutationRate::Strict,
        GeneMutationRate::ColumnarDiversity,
    ],
    &[GeneMutationRate::Mixed],
    &[GeneMutationRate::Random, GeneMutationRate::Mixed],
];
const GENE_SEL: &[GeneMutationSelection] = &[
    GeneMutationSelection::Random,
    GeneMutationSelection::ColumnarDiversity,
    GeneMutationSelection::Mixed,
];
const OP_POLICY: &[MutationOperatorPolicy] = &[
    MutationOperatorPolicy::Legacy,
    MutationOperatorPolicy::Uniform,
    MutationOperatorPolicy::Ucb,
    MutationOperatorPolicy::UcbTrueCallRate,
];
const CREDIT: &[MutationCredit] = &[
    MutationCredit::Objective,
    MutationCredit::Feasibility,
    MutationCredit::ScenarioFeasibility,
    MutationCredit::CensoredVerifiedPerCost,
];
const ASSIGN: &[MutationCreditAssignment] = &[
    MutationCreditAssignment::Offspring,
    MutationCreditAssignment::Paired,
];
const COMP: &[Option<CompensatoryMode>] = &[
    None,
    Some(CompensatoryMode::Gated),
    Some(CompensatoryMode::Ungated),
    Some(CompensatoryMode::Permuted),
    Some(CompensatoryMode::Resample),
];
const METRIC: &[DiversityMetric] = &[
    DiversityMetric::LogRelative,
    DiversityMetric::Linear,
    DiversityMetric::AffineInvariant,
    DiversityMetric::LogStd,
];
const GBOUND: &[GeneCountBound] = &[GeneCountBound::Code, GeneCountBound::UncappedProportional];
const EXIT: &[ExitCriterion] = &[
    ExitCriterion::AverageCost,
    ExitCriterion::MinimumCost,
    ExitCriterion::RequestedCost,
    ExitCriterion::RequestedRankingCost,
    ExitCriterion::Generations,
    ExitCriterion::Evaluations,
];
const CMETHOD: &[Option<ConstraintMethod>] = &[
    None,
    Some(ConstraintMethod::Penalty),
    Some(ConstraintMethod::AdaptivePenalty),
    Some(ConstraintMethod::FeasibilityRules),
    Some(ConstraintMethod::Epsilon),
];

/// Decision-variable specs: valid continuous/discrete/fixed/extreme domains and
/// deliberately invalid ones (registration must return `Err`, not panic).
const VAR_SPECS: &[(f64, f64, Option<f64>)] = &[
    (-5.0, 5.0, None),
    (0.0, 1.0, None),
    (-1.0, 0.0, None),
    (-1e6, 1e6, None),
    (-1e300, 1e300, None),
    (0.0, f64::MAX, None),
    (5e-324, 1e-323, None),
    (2.0, 2.0, None),
    (0.0, 1.0, Some(0.5)),
    (0.0, 10.0, Some(3.0)),
    (-1.0, 1.0, Some(0.25)),
    (0.0, 1.0, Some(0.1)),
    (1.0, -1.0, None),
    (f64::NAN, 1.0, None),
    (0.0, f64::INFINITY, None),
    (0.0, 1.0, Some(0.0)),
    (0.0, 1.0, Some(-0.5)),
    (0.0, 1.0, Some(f64::NAN)),
    (0.0, 1.0, Some(2.0)),
];

/// Fresh default options. Routed through a function so that the field-by-field
/// construction below is not a `Default::default()` initializer (clippy
/// `field_reassign_with_default`).
fn default_options() -> Options {
    Options::default()
}

/// One pseudo-random `Options` combination over the pools above. About one in
/// twenty cases stays near-default (only seed and budget change) as a sanity
/// anchor for the historical behavior.
fn random_options(rng: &mut SplitMix64) -> Options {
    let mut o = default_options();
    if rng.below(20) == 0 {
        o.seed = rng.next_u64();
        o.max_evaluations = Some(1 + rng.below(200) as usize);
        return o;
    }
    o.population_size = *pick(rng, POP);
    o.capture_initial_population = rng.below(2) == 0;
    o.keep_elitism_percentage = *pick(rng, PCT);
    o.number_of_crossover_parents = *pick(rng, OPT_USIZE);
    o.parent_selection = *pick(rng, PARENT_SEL);
    o.crossover = *pick(rng, CROSSOVER);
    o.crossover_probability_policy = *pick(rng, XPROB_POLICY);
    o.crossover_probability = *pick(rng, PROB);
    o.crossover_min_probability = *pick(rng, PROB);
    o.crossover_max_probability = *pick(rng, PROB);
    o.mutation = *pick(rng, MUTATION);
    o.mutation_operators = match rng.below(3) {
        0 => None,
        _ => Some(pick(rng, MUT_OPS).to_vec()),
    };
    o.population_mutation_rates = pick(rng, PMR).to_vec();
    o.offspring_mutation_selection = *pick(rng, OFFSPRING_SEL);
    o.offspring_mutation_sampling = *pick(rng, SAMPLING);
    o.gene_mutation_rate = *pick(rng, GENE_RATE);
    o.gene_mutation_rates = match rng.below(3) {
        0 => None,
        _ => Some(pick(rng, GENE_RATES).to_vec()),
    };
    o.gene_mutation_selection = *pick(rng, GENE_SEL);
    o.gene_mutation_sampling = *pick(rng, SAMPLING);
    o.mutation_operator_policy = *pick(rng, OP_POLICY);
    o.mutation_credit_window = *pick(rng, WINDOW);
    o.mutation_operator_credit = *pick(rng, CREDIT);
    o.mutation_credit_assignment = *pick(rng, ASSIGN);
    o.population_mutation_fraction = *pick(rng, FRAC);
    o.decision_variable_mutation_fraction = *pick(rng, FRAC);
    o.max_mutated_candidates = *pick(rng, OPT_USIZE);
    o.max_mutated_variables = *pick(rng, OPT_USIZE);
    o.strict_mutation_decision_variable_limit = rng.below(2) == 0;
    o.compensatory_mutation = *pick(rng, COMP);
    o.mutation_focus_generations = *pick(rng, POS_GEN);
    o.mutation_focus_exploration_probability = *pick(rng, PROB);
    o.must_mutate_for_same_parents = rng.below(2) == 0;
    o.ensure_unique_individuals = rng.below(2) == 0;
    o.auto_unique_for_discrete = rng.below(2) == 0;
    o.columnar_diversity_metric = *pick(rng, METRIC);
    o.cost_diversity_metric = *pick(rng, METRIC);
    o.normal_mutation_min_std_dev = *pick(rng, STD);
    o.normal_mutation_max_std_dev = *pick(rng, STD);
    o.min_std_dev_decay_generations = *pick(rng, POS_GEN);
    o.immigration_number = *pick(rng, IMMIG);
    o.adaptive_immigration_patience = *pick(rng, PATIENCE);
    o.adaptive_immigration_percentage = *pick(rng, PCT);
    o.adaptive_immigration_diversity_threshold = *pick(rng, PROB);
    o.exit_criterion = *pick(rng, EXIT);
    o.max_attempt_no = *pick(rng, ATTEMPT);
    o.number_of_generations = *pick(rng, GENS);
    o.requested_cost = *pick(rng, COST);
    o.timeout = *pick(rng, TIMEOUTS);
    o.constraint_handling = *pick(rng, CMETHOD);
    o.constraint_penalty_weight = *pick(rng, PENALTY);
    o.reliability_mode = rng.below(4) == 0;
    o.probe_cost_function = rng.below(2) == 0;
    o.max_evaluations = match rng.below(8) {
        0 => None,
        1 => Some(0),
        _ => Some(1 + rng.below(400) as usize),
    };
    o.acceptable_cost = *pick(rng, ACCEPT);
    o.cache_evaluations = rng.below(2) == 0;
    o.discrete_certification = rng.below(4) == 0;
    o.reliability_refresh_patience = *pick(rng, PATIENCE);
    o.reliability_refresh_percentage = *pick(rng, PCT);
    o.reliability_restart_after_refreshes = *pick(rng, PATIENCE);
    o.stagnation_restart_patience = *pick(rng, PATIENCE);
    o.mixed_random_share = *pick(rng, SHARE);
    o.columnar_selection_random = rng.below(2) == 0;
    o.gene_count_bound = *pick(rng, GBOUND);
    o.seed = rng.next_u64();
    o.upstream_budget_semantics = rng.below(4) == 0;
    o.catch_objective_panics = rng.below(2) == 0;
    o
}

// ---------------------------------------------------------------------------
// Sanitizer: repair a random combination into (almost always) valid options
// ---------------------------------------------------------------------------

// Same tie-to-even rounding as the engine (crate-private there).
fn round_ties_even(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor == 0.5 && floor % 2.0 == 0.0 {
        floor
    } else {
        value.round()
    }
}

fn keep_count_of(population_size: usize, keep_elitism_percentage: f64) -> usize {
    let abandoned =
        round_ties_even(population_size as f64 * (1.0 - keep_elitism_percentage / 100.0));
    population_size - abandoned as usize
}

/// Repair the cross-field constraints of `Options::validate` /
/// `resolve_options` (for a plain callback without an independent counter and
/// `dims` decision variables) so that a randomly drawn combination becomes a
/// valid configuration. Individually valid values are kept; only inconsistent
/// combinations are reset to defaults.
/// The fitness-kind / `constraint_handling` mismatch is the one configuration
/// error that is detected at the first (charged) objective call instead of
/// before any call (the fitness kind is only known once the objective runs).
fn is_fitness_kind_mismatch(msg: &str) -> bool {
    msg.contains("constraint_handling") && msg.contains("Fitness::")
}

fn sanitize(o: &mut Options, dims: usize) {
    if !(4..=65_536).contains(&o.population_size) {
        o.population_size = 16;
    }
    if !o.keep_elitism_percentage.is_finite()
        || !(0.0..=100.0).contains(&o.keep_elitism_percentage)
        || keep_count_of(o.population_size, o.keep_elitism_percentage) == 0
    {
        o.keep_elitism_percentage = 50.0;
    }
    if o.immigration_number >= keep_count_of(o.population_size, o.keep_elitism_percentage) {
        o.immigration_number = 0;
    }
    let probability_fields = [
        &mut o.crossover_probability,
        &mut o.crossover_min_probability,
        &mut o.crossover_max_probability,
        &mut o.population_mutation_fraction,
        &mut o.decision_variable_mutation_fraction,
        &mut o.mutation_focus_exploration_probability,
        &mut o.adaptive_immigration_diversity_threshold,
    ];
    for p in probability_fields {
        if !p.is_finite() || !(0.0..=1.0).contains(p) {
            *p = 0.5;
        }
    }
    if o.crossover_min_probability > o.crossover_max_probability {
        std::mem::swap(
            &mut o.crossover_min_probability,
            &mut o.crossover_max_probability,
        );
    }
    if o.mutation_credit_window == 0 {
        o.mutation_credit_window = 64;
    }
    if o.population_mutation_rates.is_empty() {
        o.population_mutation_rates = vec![
            PopulationMutationRate::CostDiversity,
            PopulationMutationRate::ColumnarDiversity,
        ];
    }
    if o.gene_mutation_rates
        .as_ref()
        .is_some_and(|rates| rates.is_empty() || rates.contains(&GeneMutationRate::Mixed))
    {
        o.gene_mutation_rates = None;
    }
    if o.mutation_operators
        .as_ref()
        .is_some_and(|ops| ops.is_empty() || ops.contains(&Mutation::Mixed))
    {
        o.mutation_operators = None;
    }
    if !(1..=65_536).contains(&o.max_attempt_no) {
        o.max_attempt_no = 2;
    }
    if o.mutation_focus_generations
        .is_some_and(|x| !x.is_finite() || x <= 0.0)
    {
        o.mutation_focus_generations = None;
    }
    if !o.adaptive_immigration_percentage.is_finite()
        || !(0.0..=100.0).contains(&o.adaptive_immigration_percentage)
    {
        o.adaptive_immigration_percentage = 20.0;
    }
    if o.reliability_refresh_patience == Some(0) {
        o.reliability_refresh_patience = None;
    }
    if o.reliability_restart_after_refreshes == Some(0) {
        o.reliability_restart_after_refreshes = None;
    }
    if o.max_evaluations == Some(0) {
        o.max_evaluations = Some(1);
    }
    if o.exit_criterion == ExitCriterion::Evaluations && o.max_evaluations.is_none() {
        o.exit_criterion = ExitCriterion::Generations;
    }
    if o.upstream_budget_semantics
        && o.max_evaluations
            .is_some_and(|budget| budget < o.population_size)
    {
        o.upstream_budget_semantics = false;
    }
    let available_parents =
        keep_count_of(o.population_size, o.keep_elitism_percentage) - o.immigration_number;
    if let ParentSelection::Tournament(size) = o.parent_selection {
        if size != 0 && (size < 2 || size > available_parents) {
            o.parent_selection = ParentSelection::Tournament(0);
        }
    }
    if let Sampling::Tournament(size) = o.offspring_mutation_sampling {
        if size != 0 && (size < 2 || size > o.population_size) {
            o.offspring_mutation_sampling = Sampling::Tournament(0);
        }
    }
    if let Sampling::Tournament(size) = o.gene_mutation_sampling {
        if size != 0 && (size < 2 || size > dims) {
            o.gene_mutation_sampling = Sampling::Tournament(0);
        }
    }
    if matches!(
        o.exit_criterion,
        ExitCriterion::RequestedCost | ExitCriterion::RequestedRankingCost
    ) && !o.requested_cost.is_finite()
    {
        o.requested_cost = 0.0;
    }
    if o.adaptive_immigration_patience == Some(0) || o.stagnation_restart_patience == Some(0) {
        o.adaptive_immigration_patience = None;
        o.stagnation_restart_patience = None;
    }
    if o.min_std_dev_decay_generations
        .is_some_and(|x| !x.is_finite() || x <= 0.0)
    {
        o.min_std_dev_decay_generations = None;
    }
    if !o.constraint_penalty_weight.is_finite()
        || o.constraint_penalty_weight <= 0.0
        || o.constraint_penalty_weight > 1e100
    {
        o.constraint_penalty_weight = 1000.0;
    }
    if !o.normal_mutation_min_std_dev.is_finite()
        || !o.normal_mutation_max_std_dev.is_finite()
        || o.normal_mutation_min_std_dev < 0.0
        || o.normal_mutation_max_std_dev > 1.0
        || o.normal_mutation_max_std_dev <= o.normal_mutation_min_std_dev
    {
        o.normal_mutation_min_std_dev = 0.001;
        o.normal_mutation_max_std_dev = 0.6;
    }
    if o.acceptable_cost.is_some_and(|x| !x.is_finite()) {
        o.acceptable_cost = None;
    }
    if o.mixed_random_share
        .is_some_and(|rho| !rho.is_finite() || !(0.0..=1.0).contains(&rho))
    {
        o.mixed_random_share = None;
    }
    if o.constraint_handling == Some(ConstraintMethod::Epsilon) && o.number_of_generations.is_none()
    {
        o.number_of_generations = Some(200);
    }
    if !o.reliability_mode {
        o.discrete_certification = false;
        o.reliability_refresh_patience = None;
        o.reliability_restart_after_refreshes = None;
        o.stagnation_restart_patience = None;
    }
    if o.reliability_restart_after_refreshes.is_some()
        && (o.reliability_refresh_patience.is_none() || o.reliability_refresh_percentage == 0.0)
    {
        o.reliability_restart_after_refreshes = None;
    }
    if o.reliability_mode {
        if o.max_evaluations.is_none() {
            o.max_evaluations = Some(1_000);
        }
        if o.acceptable_cost.is_none() {
            o.acceptable_cost = Some(0.0);
        }
    }
    // Plain callback: no independent counter, no scenario suite.
    if o.mutation_credit_assignment == MutationCreditAssignment::Paired {
        o.mutation_credit_assignment = MutationCreditAssignment::Offspring;
    }
    if o.mutation_operator_policy == MutationOperatorPolicy::Legacy {
        o.mutation_operator_credit = MutationCredit::Objective;
    }
    if o.mutation_operator_policy == MutationOperatorPolicy::UcbTrueCallRate {
        o.mutation_operator_policy = MutationOperatorPolicy::Ucb;
        o.mutation_operator_credit = MutationCredit::Objective;
    }
    if matches!(
        o.mutation_operator_credit,
        MutationCredit::ScenarioFeasibility | MutationCredit::CensoredVerifiedPerCost
    ) {
        o.mutation_operator_credit = MutationCredit::Objective;
    }
    if o.mutation_operator_credit == MutationCredit::Feasibility && o.constraint_handling.is_none()
    {
        o.constraint_handling = Some(ConstraintMethod::FeasibilityRules);
    }
}

// ---------------------------------------------------------------------------
// Objectives
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Sphere,
    Scaled,
    AlwaysNan,
    NonfiniteCycle,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ctor {
    Plain,
    Fallible,
    Constrained,
}

/// Deterministic objective value for the non-panicking kinds. `Scaled` stays
/// finite even for |x| up to `f64::MAX`; `Sphere` may overflow to +inf on huge
/// bounds, which is a legitimate invalid evaluation.
fn value(kind: Kind, x: &[f64], n: usize) -> f64 {
    match kind {
        Kind::Sphere => x.iter().map(|v| v * v).sum(),
        Kind::Scaled => x.iter().map(|v| v * 1e-308).sum(),
        Kind::AlwaysNan => f64::NAN,
        Kind::NonfiniteCycle => match n % 3 {
            0 => f64::NAN,
            1 => f64::INFINITY,
            _ => f64::NEG_INFINITY,
        },
    }
}

type Seen = Rc<RefCell<Vec<Vec<f64>>>>;

fn make_ga<'a>(
    ctor: Ctor,
    kind: Kind,
    panic_at: Option<usize>,
    calls: &'a Cell<usize>,
    seen: &'a Seen,
    panicked: &'a Cell<bool>,
) -> GA<'a> {
    let fire = move |n: usize| {
        if let Some(p) = panic_at {
            if n == p {
                panicked.set(true);
                panic!("injected objective panic #{n}");
            }
        }
    };
    match ctor {
        Ctor::Plain => GA::new(move |x: &[f64]| {
            let n = calls.get() + 1;
            calls.set(n);
            seen.borrow_mut().push(x.to_vec());
            fire(n);
            value(kind, x, n)
        }),
        Ctor::Fallible => GA::try_new(move |x: &[f64]| {
            let n = calls.get() + 1;
            calls.set(n);
            seen.borrow_mut().push(x.to_vec());
            fire(n);
            if n % 4 == 0 {
                return Err("injected solve failure".to_string());
            }
            Ok(Fitness::Scalar(value(kind, x, n)))
        }),
        Ctor::Constrained => GA::constrained(move |x: &[f64]| {
            let n = calls.get() + 1;
            calls.set(n);
            seen.borrow_mut().push(x.to_vec());
            fire(n);
            let violation = if n % 3 == 0 {
                -1.0 // negative violation is invalid
            } else {
                (x[0] - 1.0).max(0.0)
            };
            (value(kind, x, n), violation)
        }),
    }
}

/// Draw valid variable specs only; returns the admitted variables.
fn draw_variables(rng: &mut SplitMix64) -> Vec<(f64, f64, Option<f64>)> {
    let n = 1 + rng.below(3) as usize;
    let mut specs = Vec::with_capacity(n);
    for _ in 0..n {
        loop {
            let &(min, max, step) = pick(rng, VAR_SPECS);
            if Variable::new(min, max, step).is_ok() {
                specs.push((min, max, step));
                break;
            }
        }
    }
    specs
}

/// Register specs on `ga` (all pre-filtered valid) and return the variables.
fn add_specs(ga: &mut GA<'_>, specs: &[(f64, f64, Option<f64>)]) -> Vec<Variable> {
    specs
        .iter()
        .map(|&(min, max, step)| {
            ga.add(min, max, step).expect("pre-filtered valid spec");
            Variable::new(min, max, step).expect("pre-filtered valid spec")
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Shared checks
// ---------------------------------------------------------------------------

fn bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|v| v.to_bits()).collect()
}

fn opt_bits(value: Option<f64>) -> Option<u64> {
    value.map(|v| v.to_bits())
}

fn assert_same_run(case: usize, a: &RunResult, b: &RunResult) {
    assert_eq!(
        bits(&a.result_values),
        bits(&b.result_values),
        "case {case}"
    );
    assert_eq!(
        opt_bits(a.best_objective),
        opt_bits(b.best_objective),
        "case {case}"
    );
    assert_eq!(
        opt_bits(a.best_violation),
        opt_bits(b.best_violation),
        "case {case}"
    );
    assert_eq!(opt_bits(a.min_cost), opt_bits(b.min_cost), "case {case}");
    assert_eq!(
        bits(&a.min_cost_per_generation),
        bits(&b.min_cost_per_generation),
        "case {case}"
    );
    assert_eq!(
        a.number_of_evaluations_per_generation, b.number_of_evaluations_per_generation,
        "case {case}"
    );
    assert_eq!(
        a.objective_evaluations, b.objective_evaluations,
        "case {case}"
    );
    assert_eq!(
        a.valid_objective_evaluations, b.valid_objective_evaluations,
        "case {case}"
    );
    assert_eq!(
        a.invalid_objective_evaluations, b.invalid_objective_evaluations,
        "case {case}"
    );
    assert_eq!(
        a.number_of_iterations, b.number_of_iterations,
        "case {case}"
    );
    assert_eq!(a.termination_reason, b.termination_reason, "case {case}");
    assert_eq!(a.solution_status, b.solution_status, "case {case}");
    assert_eq!(a.warnings, b.warnings, "case {case}");
    assert_eq!(a.seed, b.seed, "case {case}");
}

/// Domain check for one recorded objective call. The legacy boundary probes
/// (enabled by default) deliberately evaluate the two extreme corner vectors
/// and may lie off a discrete grid; every other call must satisfy
/// `Variable::contains` exactly.
fn check_point(point: &[f64], variables: &[Variable], probes: bool, case: usize) {
    let lower: Vec<f64> = variables.iter().map(|v| v.min).collect();
    let upper: Vec<f64> = variables.iter().map(|v| v.max).collect();
    let is_probe_corner = probes && (point == lower.as_slice() || point == upper.as_slice());
    for (x, var) in point.iter().zip(variables) {
        assert!(x.is_finite(), "case {case}: non-finite coordinate {x}");
        assert!(
            var.min <= *x && *x <= var.max,
            "case {case}: {x} outside [{}, {}]",
            var.min,
            var.max
        );
        if !is_probe_corner {
            assert!(
                var.contains(*x),
                "case {case}: point {point:?} not in the domain of {var:?}"
            );
        }
    }
}

/// Context for the invariants of one completed (`Ok`) run.
struct RunCheck<'a> {
    case: usize,
    budget: Option<usize>,
    variables: &'a [Variable],
    seen: &'a Seen,
    probes: bool,
    seed: u64,
}

/// Invariants of a completed (`Ok`) run: budget (exact when the run ends on the
/// budget), accounting, per-generation monotonicity, and domain of the
/// returned values.
fn check_ok_run(ctx: &RunCheck, result: &RunResult, calls: usize) {
    let case = ctx.case;
    let budget = ctx.budget;
    let variables = ctx.variables;
    let dims = variables.len();
    let seen = ctx.seen;
    let probes = ctx.probes;
    let seed = ctx.seed;
    if let Some(b) = budget {
        assert!(
            calls <= b,
            "case {case}: {calls} objective calls exceed budget {b}"
        );
        if result.termination_reason == Termination::EvaluationBudget {
            assert_eq!(
                calls, b,
                "case {case}: budget termination must consume the budget exactly"
            );
        }
    }
    assert_eq!(result.objective_evaluations, calls, "case {case}");
    assert_eq!(result.number_of_evaluations, calls, "case {case}");
    assert_eq!(
        result.valid_objective_evaluations + result.invalid_objective_evaluations,
        calls,
        "case {case}: every charged call must be valid or invalid"
    );
    assert_eq!(result.seed, seed, "case {case}");
    assert_eq!(seen.borrow().len(), calls, "case {case}");
    for point in seen.borrow().iter() {
        assert_eq!(point.len(), dims, "case {case}");
        check_point(point, variables, probes, case);
    }
    assert_eq!(
        result.min_cost_per_generation.len(),
        result.number_of_evaluations_per_generation.len(),
        "case {case}"
    );
    if let Some(b) = budget {
        assert!(
            result
                .number_of_evaluations_per_generation
                .iter()
                .all(|&n| n <= b),
            "case {case}: per-generation count above budget"
        );
    }
    assert!(
        result
            .number_of_evaluations_per_generation
            .windows(2)
            .all(|w| w[0] <= w[1]),
        "case {case}: per-generation count not monotone"
    );
    if result.success {
        assert_eq!(result.result_values.len(), dims, "case {case}");
        assert!(
            result.best_objective.is_some_and(|v| v.is_finite()),
            "case {case}: best objective must be finite"
        );
        for (x, var) in result.result_values.iter().zip(variables) {
            assert!(
                var.contains(*x),
                "case {case}: returned value {x} outside the domain of {var:?}"
            );
        }
    } else {
        assert!(result.result_values.is_empty(), "case {case}");
        assert_eq!(
            result.solution_status,
            SolutionStatus::NoValidEvaluation,
            "case {case}"
        );
    }
}

// ---------------------------------------------------------------------------
// (1) + (2): random Options combinations — no panic, validation as Err, budget
// ---------------------------------------------------------------------------

#[test]
fn fuzz_random_options_combinations_never_panic_and_keep_contracts() {
    const CASES: usize = 3_000;
    let mut rng = SplitMix64::new(0x5EED_2026_1128_0001);
    let mut valid = 0usize;
    let mut invalid = 0usize;
    let mut mismatched = 0usize;
    let mut caught_panics = 0usize;
    let mut propagated_panics = 0usize;
    for case in 0..CASES {
        let specs = draw_variables(&mut rng);
        let dims = specs.len();
        let mut options = random_options(&mut rng);
        // Modes: 40% raw random (mostly invalid: validation must be a typed
        // error before any call), 45% sanitized to a valid configuration
        // (execute must run within the budget), 15% near-default.
        match rng.below(20) {
            0..=7 => {}
            8..=16 => {
                sanitize(&mut options, dims);
                if rng.below(10) == 0 {
                    options.max_evaluations = None;
                }
            }
            _ => {}
        }
        if options.max_evaluations.is_none() {
            // No evaluation budget: keep the run wall-clock bounded (a few ms).
            options.timeout = Some(Duration::from_millis(1 + rng.below(3)));
        }
        let budget = options.max_evaluations;
        let probes = options.probe_cost_function;
        let seed = options.seed;
        let ctor = *pick(&mut rng, &[Ctor::Plain, Ctor::Fallible, Ctor::Constrained]);
        let kind = *pick(
            &mut rng,
            &[
                Kind::Sphere,
                Kind::Scaled,
                Kind::AlwaysNan,
                Kind::NonfiniteCycle,
            ],
        );
        let panic_at = (rng.below(6) == 0).then(|| 1 + rng.below(24) as usize);
        let calls = Cell::new(0usize);
        let seen: Seen = Rc::new(RefCell::new(Vec::new()));
        let panicked = Cell::new(false);
        let mut ga = make_ga(ctor, kind, panic_at, &calls, &seen, &panicked);
        let variables = add_specs(&mut ga, &specs);
        ga.options = options.clone();
        let outcome = catch_unwind(AssertUnwindSafe(|| ga.execute()));
        match outcome {
            Err(_) => {
                assert!(
                    panicked.get(),
                    "case {case}: panic outside the objective (options {options:?})"
                );
                propagated_panics += 1;
                if let Some(b) = budget {
                    assert!(
                        calls.get() <= b,
                        "case {case}: {} calls exceed budget {b} after a propagated panic",
                        calls.get()
                    );
                }
            }
            Ok(Err(e)) => match e {
                GAError::Configuration(msg) => {
                    if is_fitness_kind_mismatch(&msg) {
                        // Detected at the first (charged) objective call.
                        assert_eq!(
                            calls.get(),
                            1,
                            "case {case}: mismatch must stop after exactly the first call"
                        );
                        mismatched += 1;
                    } else {
                        assert_eq!(
                            calls.get(),
                            0,
                            "case {case}: configuration error after objective calls"
                        );
                        invalid += 1;
                    }
                }
                GAError::ObjectivePanic {
                    message,
                    evaluations,
                } => {
                    assert!(panicked.get(), "case {case}: caught a foreign panic");
                    assert!(
                        message.contains("injected objective panic"),
                        "case {case}: unexpected panic message {message}"
                    );
                    assert_eq!(evaluations, calls.get(), "case {case}");
                    if let Some(b) = budget {
                        assert!(
                            calls.get() <= b,
                            "case {case}: {} calls exceed budget {b} after a caught panic",
                            calls.get()
                        );
                    }
                    caught_panics += 1;
                }
                GAError::Evaluation(_) => {
                    panic!("case {case}: evaluation error without an independent counter: {e}");
                }
            },
            Ok(Ok(result)) => {
                valid += 1;
                let ctx = RunCheck {
                    case,
                    budget,
                    variables: &variables,
                    seen: &seen,
                    probes,
                    seed,
                };
                check_ok_run(&ctx, &result, calls.get());
            }
        }
    }
    eprintln!(
        "options_fuzz: cases={CASES} valid_runs={valid} invalid_configs={invalid} \
         fitness_kind_mismatches={mismatched} \
         caught_objective_panics={caught_panics} propagated_objective_panics={propagated_panics}"
    );
}

// ---------------------------------------------------------------------------
// (1) precise: a single defect in otherwise valid options is rejected before
// any objective call
// ---------------------------------------------------------------------------

#[test]
fn single_defect_in_valid_options_is_a_configuration_error_before_any_call() {
    type Defect = (&'static str, fn(&mut Options));
    let defects: Vec<Defect> = vec![
        ("population_size=0", |o| o.population_size = 0),
        ("population_size=3", |o| o.population_size = 3),
        ("population_size=65537", |o| o.population_size = 65_537),
        ("population_size=usize::MAX", |o| {
            o.population_size = usize::MAX
        }),
        ("elitism=-1", |o| o.keep_elitism_percentage = -1.0),
        ("elitism=101", |o| o.keep_elitism_percentage = 101.0),
        ("elitism=NaN", |o| o.keep_elitism_percentage = f64::NAN),
        ("elitism=0 keeps nobody", |o| {
            o.keep_elitism_percentage = 0.0
        }),
        ("crossover_probability=NaN", |o| {
            o.crossover_probability = f64::NAN
        }),
        ("crossover_probability=1.5", |o| {
            o.crossover_probability = 1.5
        }),
        ("crossover interval reversed", |o| {
            o.crossover_min_probability = 0.9;
            o.crossover_max_probability = 0.1;
        }),
        ("credit window=0", |o| o.mutation_credit_window = 0),
        ("empty population_mutation_rates", |o| {
            o.population_mutation_rates = vec![]
        }),
        ("empty mutation_operators", |o| {
            o.mutation_operators = Some(vec![])
        }),
        ("Mixed in mutation_operators", |o| {
            o.mutation_operators = Some(vec![Mutation::Mixed])
        }),
        ("Mixed in gene_mutation_rates", |o| {
            o.gene_mutation_rates = Some(vec![GeneMutationRate::Mixed])
        }),
        ("max_attempt_no=0", |o| o.max_attempt_no = 0),
        ("mutation_focus_generations=0", |o| {
            o.mutation_focus_generations = Some(0.0)
        }),
        ("adaptive_immigration_percentage=101", |o| {
            o.adaptive_immigration_percentage = 101.0
        }),
        ("Evaluations exit without budget", |o| {
            o.exit_criterion = ExitCriterion::Evaluations;
            o.max_evaluations = None;
        }),
        ("upstream budget below population", |o| {
            o.upstream_budget_semantics = true;
            o.max_evaluations = Some(4); // population is 8
        }),
        ("immigration eats all elites", |o| o.immigration_number = 4), // keep is 4 of 8
        ("parent tournament above pool", |o| {
            o.parent_selection = ParentSelection::Tournament(5)
        }),
        ("gene tournament of 1", |o| {
            o.gene_mutation_sampling = Sampling::Tournament(1)
        }),
        ("gene tournament above dims", |o| {
            o.gene_mutation_sampling = Sampling::Tournament(3) // one variable
        }),
        ("requested_cost=NaN with RequestedCost", |o| {
            o.exit_criterion = ExitCriterion::RequestedCost;
            o.requested_cost = f64::NAN;
        }),
        ("penalty weight=0", |o| o.constraint_penalty_weight = 0.0),
        ("penalty weight=NaN", |o| {
            o.constraint_penalty_weight = f64::NAN
        }),
        ("penalty weight=1e101", |o| {
            o.constraint_penalty_weight = 1e101
        }),
        ("std dev min<0", |o| o.normal_mutation_min_std_dev = -0.1),
        ("std dev max>1", |o| o.normal_mutation_max_std_dev = 1.1),
        ("std dev max<=min", |o| {
            o.normal_mutation_min_std_dev = 0.5;
            o.normal_mutation_max_std_dev = 0.5;
        }),
        ("acceptable_cost=NaN", |o| {
            o.acceptable_cost = Some(f64::NAN)
        }),
        ("mixed_random_share=1.5", |o| {
            o.mixed_random_share = Some(1.5)
        }),
        ("epsilon without generation limit", |o| {
            o.constraint_handling = Some(ConstraintMethod::Epsilon);
            o.number_of_generations = None;
        }),
        ("reliability without budget", |o| {
            o.reliability_mode = true;
            o.max_evaluations = None;
            o.acceptable_cost = Some(0.0);
        }),
        ("reliability without acceptable_cost", |o| {
            o.reliability_mode = true;
            o.max_evaluations = Some(200);
            o.acceptable_cost = None;
        }),
        ("certification without reliability", |o| {
            o.discrete_certification = true
        }),
        ("refresh patience=0", |o| {
            o.reliability_mode = true;
            o.reliability_refresh_patience = Some(0);
        }),
        ("restart without refresh", |o| {
            o.reliability_mode = true;
            o.reliability_restart_after_refreshes = Some(1);
        }),
        ("budget=Some(0)", |o| o.max_evaluations = Some(0)),
        ("paired credit without counter", |o| {
            o.mutation_credit_assignment = MutationCreditAssignment::Paired
        }),
        ("Legacy policy with Feasibility credit", |o| {
            o.mutation_operator_policy = MutationOperatorPolicy::Legacy;
            o.mutation_operator_credit = MutationCredit::Feasibility;
        }),
        ("scenario credit without scenarios", |o| {
            o.mutation_operator_credit = MutationCredit::ScenarioFeasibility;
            o.mutation_operator_policy = MutationOperatorPolicy::Ucb;
        }),
        ("true-call-rate without censored credit", |o| {
            o.mutation_operator_policy = MutationOperatorPolicy::UcbTrueCallRate;
            o.mutation_operator_credit = MutationCredit::Objective;
        }),
    ];
    // Positive control: the unmodified base is valid and runs.
    let mut ok_calls = 0usize;
    {
        let mut ga = GA::new(|x: &[f64]| {
            ok_calls += 1;
            x[0] * x[0]
        });
        ga.add(-2.0, 2.0, None).expect("valid");
        ga.options.population_size = 8;
        ga.options.max_evaluations = Some(200);
        ga.options.timeout = None;
        let r = ga.execute().expect("base options must be valid");
        assert!(r.objective_evaluations <= 200);
    }
    assert!(ok_calls > 0);
    for (name, defect) in &defects {
        let mut options = default_options();
        options.population_size = 8;
        options.max_evaluations = Some(200);
        options.timeout = None;
        defect(&mut options);
        let calls = Cell::new(0usize);
        let seen: Seen = Rc::new(RefCell::new(Vec::new()));
        let panicked = Cell::new(false);
        let mut ga = make_ga(Ctor::Plain, Kind::Scaled, None, &calls, &seen, &panicked);
        ga.add(-2.0, 2.0, None).expect("valid");
        ga.options = options;
        let outcome = catch_unwind(AssertUnwindSafe(|| ga.execute()));
        match outcome {
            Ok(Err(GAError::Configuration(_))) => {
                assert_eq!(calls.get(), 0, "defect {name}: calls before the error");
            }
            other => {
                panic!("defect {name}: expected Configuration error before any call, got {other:?}")
            }
        }
    }
    eprintln!(
        "options_fuzz single defect: {} defects rejected before any objective call; base control ran",
        defects.len()
    );
}

// ---------------------------------------------------------------------------
// (3): determinism — same seed, same options, same objective => same run
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OutcomeTag {
    Ok,
    Configuration,
    Evaluation,
    ObjectivePanic,
}

fn tag(result: &Result<RunResult, GAError>) -> OutcomeTag {
    match result {
        Ok(_) => OutcomeTag::Ok,
        Err(GAError::Configuration(_)) => OutcomeTag::Configuration,
        Err(GAError::Evaluation(_)) => OutcomeTag::Evaluation,
        Err(GAError::ObjectivePanic { .. }) => OutcomeTag::ObjectivePanic,
    }
}

fn run_once(
    options: &Options,
    specs: &[(f64, f64, Option<f64>)],
    ctor: Ctor,
    kind: Kind,
    panic_at: Option<usize>,
) -> (usize, Result<RunResult, GAError>) {
    let calls = Cell::new(0usize);
    let seen: Seen = Rc::new(RefCell::new(Vec::new()));
    let panicked = Cell::new(false);
    let mut ga = make_ga(ctor, kind, panic_at, &calls, &seen, &panicked);
    add_specs(&mut ga, specs);
    ga.options = options.clone();
    let result = ga.execute();
    (calls.get(), result)
}

#[test]
fn fuzz_same_seed_same_options_give_bit_identical_runs() {
    const CASES: usize = 500;
    let mut rng = SplitMix64::new(0x5EED_2026_1128_0002);
    let mut compared = 0usize;
    let mut both_err = 0usize;
    let mut mismatched = 0usize;
    for case in 0..CASES {
        let specs = draw_variables(&mut rng);
        let mut options = random_options(&mut rng);
        sanitize(&mut options, specs.len());
        // Documented determinism scope: no wall-clock timeout, hard budget set.
        options.timeout = None;
        options.max_evaluations = Some(1 + rng.below(200) as usize);
        if options.upstream_budget_semantics
            && options.max_evaluations.unwrap() < options.population_size
        {
            options.upstream_budget_semantics = false;
        }
        let ctor = *pick(&mut rng, &[Ctor::Plain, Ctor::Fallible, Ctor::Constrained]);
        let kind = *pick(
            &mut rng,
            &[
                Kind::Sphere,
                Kind::Scaled,
                Kind::AlwaysNan,
                Kind::NonfiniteCycle,
            ],
        );
        let (calls_a, a) = run_once(&options, &specs, ctor, kind, None);
        let (calls_b, b) = run_once(&options, &specs, ctor, kind, None);
        assert_eq!(
            calls_a, calls_b,
            "case {case}: objective call count differs"
        );
        assert_eq!(tag(&a), tag(&b), "case {case}: outcome kind differs");
        match (&a, &b) {
            (Ok(ra), Ok(rb)) => {
                assert_same_run(case, ra, rb);
                compared += 1;
            }
            (Err(GAError::Configuration(x)), Err(GAError::Configuration(y))) => {
                assert_eq!(x, y, "case {case}: different configuration error");
                if is_fitness_kind_mismatch(x) {
                    // Detected at the first (charged) objective call of each run.
                    assert_eq!(
                        calls_a, 1,
                        "case {case}: mismatch must stop after exactly the first call"
                    );
                    assert_eq!(calls_a, calls_b, "case {case}: mismatch call count differs");
                    mismatched += 1;
                } else {
                    assert_eq!(
                        calls_a, 0,
                        "case {case}: calls before a configuration error"
                    );
                    both_err += 1;
                }
            }
            _ => {}
        }
    }
    eprintln!(
        "options_fuzz determinism: cases={CASES} bit_identical_ok_runs={compared} \
         identical_config_errors={both_err} fitness_kind_mismatches={mismatched}"
    );
}

// ---------------------------------------------------------------------------
// (4): pathological objectives over random (valid) option combinations
// ---------------------------------------------------------------------------

#[test]
fn fuzz_nonfinite_objectives_are_charged_never_panic_and_never_overrun() {
    const CASES: usize = 60;
    let mut rng = SplitMix64::new(0x5EED_2026_1128_0003);
    let mut ran = 0usize;
    let mut rejected = 0usize;
    let mut mismatched = 0usize;
    for case in 0..CASES {
        let specs = draw_variables(&mut rng);
        let mut options = random_options(&mut rng);
        sanitize(&mut options, specs.len());
        options.timeout = None;
        let budget = 1 + rng.below(150) as usize;
        options.max_evaluations = Some(budget);
        if options.upstream_budget_semantics && budget < options.population_size {
            options.upstream_budget_semantics = false;
        }
        let kind = *pick(&mut rng, &[Kind::AlwaysNan, Kind::NonfiniteCycle]);
        let calls = Cell::new(0usize);
        let seen: Seen = Rc::new(RefCell::new(Vec::new()));
        let panicked = Cell::new(false);
        let mut ga = make_ga(Ctor::Plain, kind, None, &calls, &seen, &panicked);
        let variables = add_specs(&mut ga, &specs);
        ga.options = options.clone();
        match ga.execute() {
            Err(GAError::Configuration(msg)) => {
                if is_fitness_kind_mismatch(&msg) {
                    assert_eq!(
                        calls.get(),
                        1,
                        "case {case}: mismatch must stop after exactly the first call"
                    );
                    mismatched += 1;
                } else {
                    assert_eq!(calls.get(), 0, "case {case}");
                    rejected += 1;
                }
            }
            Err(e) => panic!("case {case}: nonfinite objective caused {e}"),
            Ok(result) => {
                ran += 1;
                if kind == Kind::AlwaysNan {
                    assert_eq!(
                        result.invalid_objective_evaluations,
                        calls.get(),
                        "case {case}"
                    );
                    assert!(!result.success, "case {case}");
                    assert_eq!(
                        result.solution_status,
                        SolutionStatus::NoValidEvaluation,
                        "case {case}"
                    );
                    assert!(result.result_values.is_empty(), "case {case}");
                }
                let ctx = RunCheck {
                    case,
                    budget: Some(budget),
                    variables: &variables,
                    seen: &seen,
                    probes: options.probe_cost_function,
                    seed: options.seed,
                };
                check_ok_run(&ctx, &result, calls.get());
            }
        }
    }
    eprintln!(
        "options_fuzz nonfinite objectives: cases={CASES} runs_completed={ran} configs_rejected_before_calls={rejected} fitness_kind_mismatches={mismatched}"
    );
}

/// One execution of the panicking-objective scenario: calls charged, whether
/// the objective panicked, and the (possibly caught) `execute` outcome.
type RunOutcome = (
    usize,
    bool,
    Result<Result<RunResult, GAError>, Box<dyn std::any::Any + Send>>,
);

#[test]
fn fuzz_panicking_objective_matches_catch_objective_panics_documentation() {
    const CASES: usize = 60;
    let mut rng = SplitMix64::new(0x5EED_2026_1128_0004);
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("");
        if !message.contains("injected objective panic") {
            previous(info);
        }
    }));
    let mut caught = 0usize;
    let mut propagated = 0usize;
    let mut no_panic_reached = 0usize;
    let mut rejected = 0usize;
    let mut mismatched = 0usize;
    for case in 0..CASES {
        let specs = draw_variables(&mut rng);
        let mut options = random_options(&mut rng);
        sanitize(&mut options, specs.len());
        options.timeout = None;
        let budget = 8 + rng.below(150) as usize;
        options.max_evaluations = Some(budget);
        if options.upstream_budget_semantics && budget < options.population_size {
            options.upstream_budget_semantics = false;
        }
        let catch = case % 2 == 0;
        options.catch_objective_panics = catch;
        let panic_at = 1 + rng.below(8) as usize;
        let run = |options: &Options| -> RunOutcome {
            let calls = Cell::new(0usize);
            let seen: Seen = Rc::new(RefCell::new(Vec::new()));
            let panicked = Cell::new(false);
            let mut ga = make_ga(
                Ctor::Plain,
                Kind::Scaled,
                Some(panic_at),
                &calls,
                &seen,
                &panicked,
            );
            add_specs(&mut ga, &specs);
            ga.options = options.clone();
            let outcome = catch_unwind(AssertUnwindSafe(|| ga.execute()));
            (calls.get(), panicked.get(), outcome)
        };
        let (calls, panicked, outcome) = run(&options);
        match outcome {
            Err(_) => {
                // catch_objective_panics disabled: the panic propagates out of
                // execute; the aborted call was charged, the budget holds.
                assert!(
                    !catch,
                    "case {case}: panic propagated despite catch_objective_panics"
                );
                assert!(panicked, "case {case}: foreign panic");
                assert!(calls <= budget, "case {case}: {calls} > {budget}");
                propagated += 1;
                // The abort is deterministic: a rerun charges the same calls.
                let (calls2, panicked2, outcome2) = run(&options);
                assert!(outcome2.is_err(), "case {case}: rerun did not propagate");
                assert!(panicked2, "case {case}");
                assert_eq!(calls2, calls, "case {case}: abort not deterministic");
            }
            Ok(Err(GAError::Configuration(msg))) => {
                if is_fitness_kind_mismatch(&msg) {
                    assert_eq!(
                        calls, 1,
                        "case {case}: mismatch must stop after exactly the first call"
                    );
                    mismatched += 1;
                } else {
                    assert_eq!(calls, 0, "case {case}");
                    rejected += 1;
                }
            }
            Ok(Err(GAError::ObjectivePanic {
                message,
                evaluations,
            })) => {
                assert!(
                    catch,
                    "case {case}: typed panic error despite disabled catch"
                );
                assert!(panicked, "case {case}");
                assert!(
                    message.contains("injected objective panic"),
                    "case {case}: {message}"
                );
                assert_eq!(evaluations, calls, "case {case}");
                assert!(calls <= budget, "case {case}: {calls} > {budget}");
                caught += 1;
                let (calls2, _, outcome2) = run(&options);
                match outcome2 {
                    Ok(Err(GAError::ObjectivePanic {
                        evaluations: e2, ..
                    })) => {
                        assert_eq!(e2, calls, "case {case}: abort not deterministic");
                        assert_eq!(calls2, calls, "case {case}");
                    }
                    other => panic!("case {case}: rerun gave {other:?}"),
                }
            }
            Ok(Err(GAError::Evaluation(_))) => {
                panic!("case {case}: evaluation error without a counter");
            }
            Ok(Ok(result)) => {
                // The panic point was beyond the budget: the run completed.
                assert!(!panicked, "case {case}");
                assert!(calls <= budget, "case {case}");
                assert_eq!(result.objective_evaluations, calls, "case {case}");
                no_panic_reached += 1;
            }
        }
    }
    eprintln!(
        "options_fuzz panicking objective: cases={CASES} caught_typed={caught} propagated={propagated} panic_beyond_budget={no_panic_reached} configs_rejected={rejected} fitness_kind_mismatches={mismatched}"
    );
}

// ---------------------------------------------------------------------------
// Huge (but bounded) populations and budgets stay fast and within budget
// ---------------------------------------------------------------------------

#[test]
fn fuzz_huge_population_and_budget_combinations_stay_bounded() {
    let mut rng = SplitMix64::new(0x5EED_2026_1128_0005);
    // Maximum valid population with a small budget: the initial-population
    // loop must stop at the budget, not sample 65536 candidates.
    for &(pop, budget, generations) in &[
        (65_536usize, 500usize, Some(2usize)),
        (65_536, 120, Some(0)),
        (65_536, 1_000_000, Some(0)),
        (65_536, 1_000_000, Some(1)),
        (usize::MAX, 1_000_000, Some(1)), // invalid: rejected before any call
        (usize::MAX, 10, None),           // invalid: rejected before any call
    ] {
        let mut options = default_options();
        options.population_size = pop;
        options.max_evaluations = Some(budget);
        options.number_of_generations = generations;
        options.timeout = None;
        options.seed = rng.next_u64();
        let calls = Cell::new(0usize);
        let seen: Seen = Rc::new(RefCell::new(Vec::new()));
        let panicked = Cell::new(false);
        let mut ga = make_ga(Ctor::Plain, Kind::Scaled, None, &calls, &seen, &panicked);
        ga.add(-5.0, 5.0, None).expect("valid");
        ga.add(0.0, 1.0, Some(0.5)).expect("valid");
        ga.options = options;
        match ga.execute() {
            Err(GAError::Configuration(_)) => {
                assert_eq!(calls.get(), 0, "pop={pop} budget={budget}");
            }
            Err(e) => panic!("pop={pop} budget={budget}: {e}"),
            Ok(r) => {
                assert!(calls.get() <= budget, "pop={pop} budget={budget}");
                assert_eq!(r.objective_evaluations, calls.get());
            }
        }
    }
    eprintln!("options_fuzz huge population/budget: 6 combinations checked");
}
