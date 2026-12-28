//! Rust-native operator factories with centrally metered fitness.
use crate::model::{Candidate, Variable};
use crate::{GAError, Options, Rng};

/// A borrowed snapshot of a complete evaluation, ranking surrogate, or invalid candidate.
#[derive(Clone, Copy, Debug)]
pub struct CandidateView<'a> {
    /// Decision-variable values of the candidate, in registration order.
    pub values: &'a [f64],
    /// True for a valid complete evaluation, including a cached complete result.
    pub evaluation_complete: bool,
    /// Original objective, available only after a complete valid evaluation.
    pub objective: Option<f64>,
    /// A measured aggregate for complete evaluations, or a lower bound from
    /// observed violations for an incomplete scenario evaluation.
    pub violation: Option<f64>,
    /// Adaptation score; may be based on an incomplete ranking surrogate.
    pub score: Option<f64>,
    /// Structural (value-space) distance between the candidate's two parents
    /// (per-variable difference normalized by the variable span, averaged,
    /// capped at 1.0); 1.0 for initial or immigrant candidates, which have no
    /// parents. Rounded to 8 decimal places (`round(x, 8)`, Python parity), so
    /// distances below 5e-9 are reported as exactly `0.0` — which also makes
    /// near-identical parents count as "identical" for
    /// [`Options::must_mutate_for_same_parents`].
    pub parent_distance: f64,
}

impl<'a> From<&'a Candidate> for CandidateView<'a> {
    fn from(candidate: &'a Candidate) -> Self {
        Self {
            values: &candidate.values,
            evaluation_complete: candidate.evaluation_complete,
            objective: candidate.evaluation_complete.then_some(candidate.objective),
            violation: candidate.valid.then_some(candidate.violation),
            score: candidate.valid.then_some(candidate.score),
            parent_distance: candidate.parent_distance,
        }
    }
}

/// Information available to population mutation selectors before evaluation.
#[derive(Clone, Copy, Debug)]
pub struct OffspringView<'a> {
    /// Decision-variable values of the offspring before mutation.
    pub values: &'a [f64],
    /// Structural (value-space) distance between the offspring's two parents.
    pub parent_distance: f64,
    /// Cost-space distance between the offspring's two parents.
    pub parent_cost_distance: f64,
}

/// State of the selected decision coordinate before mutation.
#[derive(Clone, Copy, Debug)]
pub struct GeneMutationView<'a> {
    /// Index of the decision variable being mutated.
    pub index: usize,
    /// Current value of that variable.
    pub value: f64,
    /// Domain of that variable (bounds, optional step, precision).
    pub variable: &'a Variable,
    /// Columnar (per-coordinate) diversity coefficient of this variable.
    pub column_diversity: f64,
    /// Cost diversity coefficient of this variable.
    pub cost_diversity: f64,
    /// Generations since the best population score last improved: one global
    /// stagnation counter shared by all coordinates, **not** per-coordinate
    /// changes of the best candidate.
    pub stagnant_generations: usize,
}

/// A generation boundary, with all completed calls charged.
#[derive(Clone, Copy, Debug)]
pub struct GenerationView<'a> {
    /// Generations completed so far (the initial population is generation 0).
    pub completed_generations: usize,
    /// Objective calls charged so far, including boundary probes.
    pub objective_evaluations: usize,
    /// The elite cohort of the current population, ranked from best to worst:
    /// only the `Options::keep_count()` survivors (default half the population),
    /// not the whole population. The same elite-only slice is passed as `_ranked`
    /// to [`GeneticHooks::immigration_count`], [`GeneticHooks::update_diversity`]
    /// and [`GeneticHooks::select_parent`].
    pub ranked: &'a [CandidateView<'a>],
}

/// Build fresh operator state once per execution, after configuration validation.
pub trait GeneticFactory<'a> {
    /// Build the operator set for one execution. Called once per
    /// [`GA::execute`](crate::GA::execute), after configuration validation and after
    /// the two boundary probes (`Options::probe_cost_function`, charged to the
    /// budget when enabled), but before the initial population and every
    /// generation.
    ///
    /// # Errors
    /// Returns [`GAError::Configuration`] to abort the run when the factory cannot
    /// honor the given `options` and `variables`. With `probe_cost_function = true`
    /// (the default) the two probe calls have already been charged when the factory
    /// runs, so a failing factory aborts after those two objective calls, not
    /// strictly before the first one (the Python reference builds its operator
    /// objects in the executor constructor, before any objective call).
    fn build(
        &mut self,
        options: &Options,
        variables: &[Variable],
    ) -> Result<Box<dyn GeneticHooks + 'a>, GAError>;
}

/// Override the native operator pipeline. Optional methods fall back to the
/// built-in algorithms. The engine owns objective calls and verified evidence.
/// Custom genomes must respect every variable's bounds and effective grid;
/// invalid output is rejected before calling the objective.
pub trait GeneticHooks {
    /// Produce one initial-population candidate, or `None` for the built-in
    /// uniform sampler. Values must respect every variable's bounds and grid.
    fn initial_candidate(&mut self, _variables: &[Variable], _rng: &mut Rng) -> Option<Vec<f64>> {
        None
    }

    /// Produce one immigrant candidate, or `None` for the built-in sampler.
    /// Values must respect every variable's bounds and grid.
    fn immigrant(&mut self, _variables: &[Variable], _rng: &mut Rng) -> Option<Vec<f64>> {
        None
    }

    /// Override the number of immigrants for the next generation, or `None` to
    /// keep `_default` (derived from `Options::immigration_number` and adaptive
    /// immigration). `_ranked` is the elite cohort, as in [`GenerationView::ranked`].
    /// The result must be **smaller than the elite count**
    /// `Options::keep_count()` (the population share kept by elitism, default half
    /// the population) — the run aborts with [`GAError::Configuration`] otherwise;
    /// the population size is not the enforced bound.
    fn immigration_count(
        &mut self,
        _ranked: &[CandidateView<'_>],
        _default: usize,
    ) -> Option<usize> {
        None
    }

    /// A lower finite key ranks first, among candidates with valid scores.
    fn ranking_key(&mut self, _candidate: CandidateView<'_>) -> Option<f64> {
        None
    }

    /// May adjust the computed diversity coefficients in [0, 1]. `_ranked` is the
    /// elite cohort, as in [`GenerationView::ranked`].
    fn update_diversity(
        &mut self,
        _ranked: &[CandidateView<'_>],
        _cost: &mut f64,
        _columns: &mut [f64],
    ) {
    }

    /// `_ranked` is the elite cohort ranked from best to worst (see
    /// [`GenerationView::ranked`]). Returned index must be in range.
    fn select_parent(&mut self, _ranked: &[CandidateView<'_>], _rng: &mut Rng) -> Option<usize> {
        None
    }

    /// Override the crossover probability for the next pair, or `None` to keep
    /// `_default` (computed from the configured probability policy). The result
    /// must lie in `[0, 1]`.
    fn crossover_probability(&mut self, _default: f64, _rng: &mut Rng) -> Option<f64> {
        None
    }

    /// Replace the complete sibling pair before the built-in crossover runs.
    fn crossover_pair(
        &mut self,
        _first: CandidateView<'_>,
        _second: CandidateView<'_>,
        _variables: &[Variable],
        _probability: f64,
        _rng: &mut Rng,
    ) -> Option<[Vec<f64>; 2]> {
        None
    }

    /// A custom genome must have exactly one value per variable.
    fn crossover(
        &mut self,
        _first: &[f64],
        _second: &[f64],
        _third: &[f64],
        _variables: &[Variable],
        _probability: f64,
        _rng: &mut Rng,
    ) -> Option<Vec<f64>> {
        None
    }

    /// Choose which offspring undergo population mutation by setting entries of
    /// `_selected`; the default implements the configured
    /// `OffspringMutationSelection` policy over `_offspring`.
    fn select_mutations(
        &mut self,
        _offspring: &[OffspringView<'_>],
        _selected: &mut [bool],
        _rng: &mut Rng,
    ) {
    }

    /// Replace or reorder the selected indices within the determined gene count.
    /// Indices must be distinct and refer to decision variables with a range.
    fn select_genes(
        &mut self,
        _values: &[f64],
        _variables: &[Variable],
        _indices: &mut [usize],
        _rng: &mut Rng,
    ) {
    }

    /// Replace mutation for one selected gene. Offspring modified by
    /// custom mutations do not attribute rewards to built-in operators.
    fn mutate_gene(&mut self, _gene: GeneMutationView<'_>, _rng: &mut Rng) -> Option<f64> {
        None
    }

    /// Return true to handle the full mutation, including gene selection.
    fn mutate(
        &mut self,
        _values: &mut [f64],
        _variables: &[Variable],
        _column_diversity: &[f64],
        _rng: &mut Rng,
    ) -> bool {
        false
    }

    /// Called when a generation starts, before any objective call made for it,
    /// including the repeated measurements of `Options::elite_reevaluation`.
    /// `_generation` counts from 1; the initial population is generation 0 and is
    /// evaluated before the first call. [`GeneticHooks::exit`] can still stop the
    /// run in the same generation, before any offspring is evaluated.
    ///
    /// A stochastic simulation can use it to give all calls of one generation the
    /// same random numbers (common random numbers).
    fn generation_start(&mut self, _generation: usize) {}

    /// Called once, after the search and before the first objective call of the
    /// opt-in `Options::final_reevaluation` phase; not called when the phase is
    /// off. An objective with common random numbers should give the samples of
    /// one finalist different numbers from here on, or they all repeat one value.
    fn final_reevaluation_start(&mut self) {}

    /// Return `true` to stop the run at this generation boundary (checked in
    /// addition to the built-in exit criterion and any exit callback).
    fn exit(&mut self, _generation: GenerationView<'_>) -> bool {
        false
    }
}
