use std::collections::{HashMap, HashSet};
use std::time::Instant;

use crate::adaptive::AdaptiveSteps;
use crate::constraints::Ranker;
use crate::coordinates::LearnedCoordinates;
use crate::discrete;
use crate::diversity;
use crate::hooks::{CandidateView, GenerationView, GeneticFactory, GeneticHooks, OffspringView};
use crate::linkage::Linkage;
use crate::mating::{Lesson, Mating, Offspring, ParentCostSpread, MUTATE_AFTER, UNIQUE_ATTEMPTS};
use crate::model::{
    finite_mean, finite_median, mean_violation, numeric_cmp, validate_operator_genome, Candidate,
    ConstraintMethod, EvaluationThreadsFallback, ExitCriterion, FinalReevaluation,
    FinalReevaluationReport, FinalReevaluationSamples, Fitness, GAError, Options, RunResult,
    RunWarning, SolutionStatus, Termination, Variable,
};
use crate::mutation::MutationContext;
use crate::operator_credit::{improvement, CreditBook};
use crate::operators;
use crate::rng::Rng;
use crate::saturation::SaturationReset;
use crate::scenario::{ScenarioAssessment, ScenarioObjective};
use crate::{MutationCredit, MutationCreditAssignment, MutationOperatorPolicy, RunEvent};

type Objective<'a> = dyn FnMut(&[f64]) -> Result<Fitness, String> + 'a;

/// Shareable objective (`Fn + Sync`), registered by `GA::new_shared` /
/// `GA::try_new_shared`; the only kind that can use the parallel batch path.
type SharedObjective<'a> = dyn Fn(&[f64]) -> Result<Fitness, String> + Sync + 'a;

type EventListener<'a> = dyn for<'event> FnMut(RunEvent<'event>) + 'a;
struct EvaluationCounter<'a> {
    read: Box<dyn Fn() -> usize + 'a>,
    failed: bool,
}

enum ObjectiveSource<'a> {
    Callback {
        callback: Box<Objective<'a>>,
        counter: Option<EvaluationCounter<'a>>,
    },
    /// Shareable callback (`Fn + Sync`), registered by [`GA::new_shared`] /
    /// [`GA::try_new_shared`]; the only source that can use the opt-in
    /// parallel batch path (`Options::evaluation_threads` > 1).
    SharedCallback {
        callback: Box<SharedObjective<'a>>,
    },
    Scenarios(ScenarioObjective<'a>),
}

impl<'a> ObjectiveSource<'a> {
    fn scenarios(&self) -> Option<&ScenarioObjective<'a>> {
        match self {
            Self::Scenarios(scenarios) => Some(scenarios),
            _ => None,
        }
    }

    /// What objective evidence a run has, for call-free pre-run validation.
    pub(crate) fn evidence(&self) -> ObjectiveEvidence {
        match self {
            Self::Callback {
                counter: Some(_), ..
            } => ObjectiveEvidence::CountedCallback,
            Self::Callback { .. } | Self::SharedCallback { .. } => ObjectiveEvidence::Callback,
            Self::Scenarios(_) => ObjectiveEvidence::Scenarios,
        }
    }
}

/// Kind of objective evidence available to a run. Used by [resolve_options] so that
/// configurations which the engine would reject can be rejected **before any objective
/// call** (e.g. by the portfolio arm), not only inside [`GA::execute`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObjectiveEvidence {
    /// Plain callback without an independent physical evaluation counter.
    Callback,
    /// Callback with an independent physical evaluation counter.
    CountedCallback,
    /// Registered scenario suite.
    Scenarios,
}

/// Validate `options` against `variables` and the available objective `evidence`, and return
/// the resolved options (run defaults applied, e.g. `number_of_generations` for the
/// generations criterion and the one-gene limit for paired/true-call credit).
///
/// This performs **no objective calls** and no I/O; it is shared by [`GA::execute`] and by
/// callers that must reject an invalid configuration before a single evaluation happens.
pub(crate) fn resolve_options(
    options: &Options,
    variables: &[Variable],
    evidence: ObjectiveEvidence,
) -> Result<Options, GAError> {
    options.validate()?;
    if options.learned_coordinates_probability > 0.0 {
        LearnedCoordinates::check(variables)?;
    }
    if variables.is_empty() {
        return Err(GAError::Configuration(
            "add at least one decision variable".into(),
        ));
    }
    for variable in variables {
        variable.validate()?;
    }
    if matches!(options.gene_mutation_sampling, crate::Sampling::Tournament(size) if size > variables.len())
    {
        return Err(GAError::Configuration(
            "gene tournament group exceeds the declared decision-variable count".into(),
        ));
    }
    let mut options = options.clone();
    if options.number_of_generations.is_none()
        && options.exit_criterion == ExitCriterion::Generations
    {
        options.number_of_generations = Some(200);
    }
    if options.upstream_budget_semantics && options.max_evaluations.is_some() {
        // Upstream skips the two validation probe calls when a budget is set,
        // because they would not be counted in the budget.
        options.probe_cost_function = false;
    }
    if options.auto_unique_for_discrete && variables.iter().all(|v| v.grid_len().is_some()) {
        options.ensure_unique_individuals = true;
    }
    let has_counter = evidence == ObjectiveEvidence::CountedCallback;
    let has_scenarios = evidence == ObjectiveEvidence::Scenarios;
    let scenario_credit = matches!(
        options.mutation_operator_credit,
        MutationCredit::ScenarioFeasibility | MutationCredit::CensoredVerifiedPerCost
    );
    let paired = options.mutation_credit_assignment == MutationCreditAssignment::Paired;
    let true_call_rate =
        options.mutation_operator_policy == MutationOperatorPolicy::UcbTrueCallRate;
    if paired && !has_counter {
        return Err(GAError::Configuration(
            "paired credit requires an independent physical evaluation counter".into(),
        ));
    }
    if paired && options.ensure_unique_individuals {
        return Err(GAError::Configuration(
            "paired credit requires uniqueness retries to be disabled, including automatic discrete uniqueness".into(),
        ));
    }
    if options.mutation_operator_policy == MutationOperatorPolicy::Legacy
        && (paired || options.mutation_operator_credit != MutationCredit::Objective)
    {
        return Err(GAError::Configuration(
            "mutation credit settings require an active operator policy".into(),
        ));
    }
    if (scenario_credit && !has_scenarios)
        || (options.mutation_operator_credit == MutationCredit::Feasibility
            && options.constraint_handling.is_none())
        || (paired && has_scenarios)
        || (true_call_rate
            && options.mutation_operator_credit != MutationCredit::CensoredVerifiedPerCost)
    {
        return Err(GAError::Configuration(
            "mutation credit assignment and objective evidence are incompatible".into(),
        ));
    }
    if (paired || true_call_rate)
        && options
            .max_mutated_variables
            .is_some_and(|limit| limit != 1)
    {
        return Err(GAError::Configuration(
            "paired and true-call credit require a one-gene mutation limit".into(),
        ));
    }
    if paired || true_call_rate {
        options.max_mutated_variables = Some(1);
        options.strict_mutation_decision_variable_limit = true;
    }
    Ok(options)
}

/// Complete native-Rust GA execution entry point. No Python runtime is needed.
///
/// The objective receives decision variables in registration order.
/// For fallible objectives use [GA::try_new]. For constrained objectives,
/// use [GA::constrained], or [GA::try_new] with Fitness::Constrained.
pub struct GA<'a> {
    /// Run configuration. Validated at the start of every [`GA::execute`];
    /// edits between runs take effect on the next run. See [`Options`] for the
    /// defaults of each field.
    pub options: Options,
    /// Registered decision variables, in registration order; the objective
    /// receives their values in this order. Register with [`GA::add`] or
    /// [`GA::add_with_precision`]; at least one variable is required.
    pub variables: Vec<Variable>,
    objective: ObjectiveSource<'a>,
    factory: Option<Box<dyn GeneticFactory<'a> + 'a>>,
    operator_hooks: Option<Box<dyn GeneticHooks + 'a>>,
    exit_callback: Option<Box<dyn FnMut() -> bool + 'a>>,
    event_listener: Option<Box<EventListener<'a>>>,
}
/// Shows the options, the variables and which callbacks are registered; the
/// objective and callbacks themselves are closures and are not printed.
impl std::fmt::Debug for GA<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let objective = match &self.objective {
            ObjectiveSource::Callback { counter, .. } => {
                if counter.is_some() {
                    "callback with evaluation counter"
                } else {
                    "callback"
                }
            }
            ObjectiveSource::SharedCallback { .. } => "shared callback",
            ObjectiveSource::Scenarios(_) => "scenarios",
        };
        f.debug_struct("GA")
            .field("options", &self.options)
            .field("variables", &self.variables)
            .field("objective", &objective)
            .field("factory", &self.factory.is_some())
            .field("hooks", &self.operator_hooks.is_some())
            .field("exit_callback", &self.exit_callback.is_some())
            .field("event_listener", &self.event_listener.is_some())
            .finish()
    }
}

impl<'a> GA<'a> {
    /// Create a run over a scalar objective `FnMut(&[f64]) -> f64` (minimized).
    /// The callback receives the decision variables in registration order and is
    /// called only on the thread running [`GA::execute`].
    ///
    /// # Example
    ///
    /// ```
    /// use gadapt::GA;
    /// let mut ga = GA::new(|xs: &[f64]| (xs[0] - 2.0).powi(2));
    /// ga.add(-5.0, 5.0, None).unwrap();
    /// ga.options.number_of_generations = Some(20);
    /// ga.options.max_evaluations = Some(2_000);
    /// let result = ga.execute().unwrap();
    /// assert!(result.best_objective.is_some());
    /// ```
    pub fn new<F>(mut objective: F) -> Self
    where
        F: FnMut(&[f64]) -> f64 + 'a,
    {
        Self::try_new(move |xs| Ok(Fitness::Scalar(objective(xs))))
    }
    /// Create a run over a constrained objective returning
    /// `(objective, violation)`, where the violation is nonnegative and zero
    /// exactly when the candidate is feasible. Sets
    /// [`Options::constraint_handling`] to [`ConstraintMethod::FeasibilityRules`].
    /// If you replace `ga.options` wholesale afterwards, keep
    /// `constraint_handling` set: a `Fitness::Constrained` objective with
    /// `constraint_handling = None` is a configuration error at the first
    /// objective call (see [`GA::execute`]).
    ///
    /// # Example
    ///
    /// ```
    /// use gadapt::GA;
    /// let mut ga = GA::constrained(|xs: &[f64]| {
    ///     ((xs[0] - 2.0).powi(2), (xs[0] - 1.0).max(0.0))
    /// });
    /// ga.add(-2.0, 3.0, None).unwrap();
    /// ga.options.max_evaluations = Some(1_000);
    /// let result = ga.execute().unwrap();
    /// assert!(result.success);
    /// ```
    pub fn constrained<F>(mut objective: F) -> Self
    where
        F: FnMut(&[f64]) -> (f64, f64) + 'a,
    {
        let mut ga = Self::try_new(move |xs| {
            let (objective, violation) = objective(xs);
            Ok(Fitness::Constrained {
                objective,
                violation,
            })
        });
        ga.options.constraint_handling = Some(ConstraintMethod::FeasibilityRules);
        ga
    }
    /// Create a run over a fallible objective. An `Err` message counts as an
    /// invalid evaluation: the call is charged to [`Options::max_evaluations`]
    /// and the candidate is discarded, it is not a run failure. Return
    /// [`Fitness::Scalar`] or [`Fitness::Constrained`] on success.
    ///
    /// # Example
    ///
    /// ```
    /// use gadapt::{Fitness, GA};
    /// let mut ga = GA::try_new(|xs: &[f64]| {
    ///     if xs[0].is_finite() {
    ///         Ok(Fitness::Scalar(xs[0] * xs[0]))
    ///     } else {
    ///         Err("non-finite input".to_string())
    ///     }
    /// });
    /// ga.add(-1.0, 1.0, None).unwrap();
    /// ga.options.max_evaluations = Some(500);
    /// assert!(ga.execute().is_ok());
    /// ```
    pub fn try_new<F>(objective: F) -> Self
    where
        F: FnMut(&[f64]) -> Result<Fitness, String> + 'a,
    {
        Self::from_objective(ObjectiveSource::Callback {
            callback: Box::new(objective),
            counter: None,
        })
    }

    /// Create a run over a shareable scalar objective `Fn(&[f64]) -> f64`
    /// (minimized). Unlike [`GA::new`], the callback must be `Fn + Sync` (not
    /// `FnMut`), so a `&F` can be shared across threads: this is the only
    /// objective kind that can use the opt-in parallel batch evaluation
    /// ([`Options::evaluation_threads`] > 1). With
    /// `evaluation_threads = None`/`Some(1)` (the default) the run is
    /// sequential and bit-identical to the same objective registered with
    /// [`GA::new`].
    ///
    /// # Example
    ///
    /// ```
    /// use gadapt::GA;
    /// let mut ga = GA::new_shared(|xs: &[f64]| (xs[0] - 2.0).powi(2));
    /// ga.add(-5.0, 5.0, None).unwrap();
    /// ga.options.max_evaluations = Some(2_000);
    /// ga.options.evaluation_threads = Some(4);
    /// let result = ga.execute().unwrap();
    /// assert!(result.objective_evaluations <= 2_000);
    /// ```
    pub fn new_shared<F>(objective: F) -> Self
    where
        F: Fn(&[f64]) -> f64 + Sync + 'a,
    {
        Self::try_new_shared(move |xs| Ok(Fitness::Scalar(objective(xs))))
    }

    /// Create a run over a shareable fallible objective. As [`GA::try_new`]
    /// (an `Err` is an invalid, charged evaluation), but the callback must be
    /// `Fn + Sync`, which is what enables the opt-in parallel batch evaluation
    /// ([`Options::evaluation_threads`] > 1). With one thread (the default)
    /// the behavior is identical to [`GA::try_new`].
    ///
    /// # Example
    ///
    /// ```
    /// use gadapt::{Fitness, GA};
    /// let mut ga = GA::try_new_shared(|xs: &[f64]| {
    ///     if xs[0].is_finite() {
    ///         Ok(Fitness::Scalar(xs[0] * xs[0]))
    ///     } else {
    ///         Err("non-finite input".to_string())
    ///     }
    /// });
    /// ga.add(-1.0, 1.0, None).unwrap();
    /// ga.options.max_evaluations = Some(500);
    /// ga.options.evaluation_threads = Some(2);
    /// assert!(ga.execute().is_ok());
    /// ```
    pub fn try_new_shared<F>(objective: F) -> Self
    where
        F: Fn(&[f64]) -> Result<Fitness, String> + Sync + 'a,
    {
        Self::from_objective(ObjectiveSource::SharedCallback {
            callback: Box::new(objective),
        })
    }

    fn from_objective(objective: ObjectiveSource<'a>) -> Self {
        Self {
            options: Options::default(),
            variables: Vec::new(),
            objective,
            factory: None,
            operator_hooks: None,
            exit_callback: None,
            event_listener: None,
        }
    }

    /// Optimize a mean objective over a registered finite scenario suite.
    /// Feasibility requires measured zero violation in every scenario.
    ///
    /// # Example
    ///
    /// ```
    /// use std::cell::Cell;
    /// use gadapt::{GA, ScenarioMode, ScenarioObjective, ScenarioOutcome};
    /// // An independent physical call counter: the evaluator advances it once
    /// // per solve, and the adapter audits that exactly.
    /// let calls = Cell::new(0usize);
    /// let suite = ScenarioObjective::new(
    ///     vec!["summer".to_string(), "winter".to_string()],
    ///     1_000, // physical call budget of the suite
    ///     ScenarioMode::Full,
    ///     |xs: &[f64], _scenario: &str| {
    ///         calls.set(calls.get() + 1);
    ///         ScenarioOutcome::Measured {
    ///             objective: xs[0] * xs[0],
    ///             violation: 0.0,
    ///         }
    ///     },
    ///     || calls.get(),
    /// )
    /// .unwrap();
    /// let mut ga = GA::with_scenarios(suite);
    /// ga.add(-2.0, 2.0, None).unwrap();
    /// ga.options.max_evaluations = Some(400);
    /// let result = ga.execute().unwrap();
    /// assert!(result.success);
    /// assert!(result.scenario_summary.is_some());
    /// assert!(calls.get() <= 1_000);
    /// ```
    pub fn with_scenarios(objective: ScenarioObjective<'a>) -> Self {
        let mut ga = Self::from_objective(ObjectiveSource::Scenarios(objective));
        ga.options.constraint_handling = Some(ConstraintMethod::FeasibilityRules);
        ga
    }

    /// Audit a single-solve objective with an independent, exclusive counter.
    /// Each callback must advance it exactly once, including a failed solve.
    /// Once the audit fails, the counter is marked failed for the rest of this
    /// `GA` instance's lifetime: every later `execute()` returns
    /// [`GAError::Evaluation`] before any objective call, even after the user
    /// fixes the counter — create a new `GA` to run again.
    pub fn set_evaluation_counter<C: Fn() -> usize + 'a>(
        &mut self,
        audit: C,
    ) -> Result<&mut Self, GAError> {
        let ObjectiveSource::Callback { counter, .. } = &mut self.objective else {
            return Err(GAError::Configuration(
                "an independent evaluation counter requires a plain callback objective \
                 (GA::new / GA::try_new / GA::constrained)"
                    .into(),
            ));
        };
        *counter = Some(EvaluationCounter {
            read: Box::new(audit),
            failed: false,
        });
        Ok(self)
    }

    /// Install a persistent custom operator set.
    pub fn set_hooks<H: GeneticHooks + 'a>(&mut self, hooks: H) -> &mut Self {
        self.factory = None;
        self.operator_hooks = Some(Box::new(hooks));
        self
    }

    /// Install a factory that creates a fresh operator set for each execution.
    pub fn set_factory<F: GeneticFactory<'a> + 'a>(&mut self, factory: F) -> &mut Self {
        self.operator_hooks = None;
        self.factory = Some(Box::new(factory));
        self
    }
    /// Register an external early-stop callback, checked between generations.
    pub fn set_exit_callback<F: FnMut() -> bool + 'a>(&mut self, callback: F) -> &mut Self {
        self.exit_callback = Some(Box::new(callback));
        self
    }
    /// Remove the external early-stop callback registered with
    /// [`GA::set_exit_callback`].
    pub fn clear_exit_callback(&mut self) -> &mut Self {
        self.exit_callback = None;
        self
    }
    /// Receive structured progress events, for logging or monitoring.
    pub fn set_event_listener<F>(&mut self, listener: F) -> &mut Self
    where
        F: for<'event> FnMut(RunEvent<'event>) + 'a,
    {
        self.event_listener = Some(Box::new(listener));
        self
    }

    /// Remove the progress listener registered with [`GA::set_event_listener`].
    pub fn clear_event_listener(&mut self) -> &mut Self {
        self.event_listener = None;
        self
    }

    /// Restore all built-in operators.
    pub fn clear_hooks(&mut self) -> &mut Self {
        self.operator_hooks = None;
        self.factory = None;
        self
    }
    /// Register one decision variable on `[min, max]` with an optional discrete
    /// `step` (`None` = continuous). Variables are passed to the objective in
    /// registration order. With [`Options::discrete_certification`] (reliability
    /// mode only), a finite stepped grid is inspected exhaustively when it fits
    /// the budget — but the certified grid is capped at 100_000 points
    /// (`min(max_evaluations, 100_000)`, the same cap as the Python reference), so
    /// a larger grid is not certified and reports
    /// [`RunWarning::DiscreteCertificationUnavailable`].
    ///
    /// # Example
    ///
    /// ```
    /// use gadapt::GA;
    /// let mut ga = GA::new(|xs: &[f64]| (xs[0] - 0.7).powi(2));
    /// // A discrete variable, as in ORPD control grids: the effective domain
    /// // is the nominal grid {0.0, 0.1, ..., 1.0}.
    /// ga.add(0.0, 1.0, Some(0.1)).unwrap();
    /// ga.options.max_evaluations = Some(500);
    /// // With reliability mode + discrete certification the whole grid is
    /// // inspected exhaustively when it fits the budget (grids above 100_000
    /// // points are not certified).
    /// ga.options.reliability_mode = true;
    /// ga.options.discrete_certification = true;
    /// ga.options.acceptable_cost = Some(-1.0); // unreachable target: inspect all 11 points
    /// let result = ga.execute().unwrap();
    /// assert!(result.success);
    /// assert_eq!(result.discrete_space_size, Some(11));
    /// assert_eq!(result.discrete_points_checked, Some(11));
    /// assert!(ga.variables[0].contains(result.result_values[0]));
    /// ```
    ///
    /// # Errors
    /// Returns [`GAError::Configuration`] unless the bounds are finite with
    /// `min <= max` and the step (when given) is finite, positive, fits within
    /// the bounds, and leaves at least one grid point.
    pub fn add(&mut self, min: f64, max: f64, step: Option<f64>) -> Result<&mut Self, GAError> {
        self.variables.push(Variable::new(min, max, step)?);
        Ok(self)
    }
    /// Add a variable with an explicit nominal-grid rounding policy.
    pub fn add_with_precision(
        &mut self,
        min: f64,
        max: f64,
        step: Option<f64>,
        precision: crate::GridPrecision,
    ) -> Result<&mut Self, GAError> {
        self.variables
            .push(Variable::new_with_precision(min, max, step, precision)?);
        Ok(self)
    }
    /// Run the optimization to completion and return the full [`RunResult`].
    ///
    /// The objective is called only on the calling thread. When
    /// [`Options::max_evaluations`] is `Some(budget)`, the objective is never
    /// called more than `budget` times (every call is charged, including failed
    /// ones and the two boundary probes when
    /// [`Options::probe_cost_function`] is enabled). For a given
    /// [`Options::seed`] and a deterministic objective the run is reproducible.
    ///
    /// # Errors
    /// Returns [`GAError::Configuration`] before any objective call when the
    /// options or variables are invalid, and [`GAError::Evaluation`] when the
    /// objective accounting fails (e.g. an evaluation counter that does not
    /// advance exactly once per call). One configuration error can only be
    /// detected at the first objective call, because the fitness kind is known
    /// only then: if the objective returns [`Fitness::Constrained`] while
    /// [`Options::constraint_handling`] is `None`, or [`Fitness::Scalar`] while
    /// it is `Some(..)`, the run aborts with [`GAError::Configuration`] and a
    /// message saying which side to fix — that first call is charged to
    /// [`Options::max_evaluations`] as usual, and no further objective call is
    /// made after the error; this applies to the sequential path and the opt-in
    /// `final_reevaluation` alike. On the parallel batch path
    /// ([`Options::evaluation_threads`]) the calls of the batch that was already
    /// dispatched when the mismatch is detected are completed (all of them are
    /// pre-charged and within the budget), and no call of a later batch is
    /// made. With
    /// [`Options::catch_objective_panics`]
    /// enabled, a panic of the objective returns [`GAError::ObjectivePanic`]
    /// (message and charged evaluation count); the panicking call is charged to
    /// [`Options::max_evaluations`], no further call is made, and the budget is
    /// never exceeded. With the option disabled (the default) an objective panic
    /// propagates out of `execute` unchanged.
    ///
    /// # Example
    ///
    /// ```
    /// use gadapt::GA;
    /// let mut ga = GA::new(|xs: &[f64]| xs.iter().map(|v| v * v).sum::<f64>());
    /// ga.add(-5.0, 5.0, None).unwrap();
    /// ga.options.max_evaluations = Some(500);
    /// let result = ga.execute().unwrap();
    /// assert!(result.objective_evaluations <= 500);
    /// assert!(result.success);
    /// ```
    pub fn execute(&mut self) -> Result<RunResult, GAError> {
        self.execute_with_initial_stop(None)
    }

    /// Crate-private variant of [`GA::execute`] with an additional stop check
    /// `initial_stop`, evaluated at the end of each resampling pass of an all-invalid
    /// initial cohort in reliability mode. The public [`GA::execute`] passes `None` and
    /// keeps the documented [`GA::set_exit_callback`] contract: the public callback is only
    /// checked between generations (and during discrete certification), never while
    /// (re)sampling the initial population. Internal callers that own a worker thread
    /// (the portfolio arm) pass their own stop flag here so a cancelled worker cannot
    /// resample an all-invalid cohort forever.
    pub(crate) fn execute_with_initial_stop(
        &mut self,
        initial_stop: Option<&dyn Fn() -> bool>,
    ) -> Result<RunResult, GAError> {
        let mut options =
            resolve_options(&self.options, &self.variables, self.objective.evidence())?;
        // Opt-in final re-evaluation: carve the reserve out of the evaluation budget
        // up front. The search phase (probes, initial population, generations) runs
        // on `budget - reserve` and stops there; the reserve is spent afterwards on
        // re-evaluating the top-k of the last population. The default (`None`) leaves
        // `options` untouched, so the default flow stays bit-identical.
        let full_budget = options.max_evaluations;
        let reeval = options.final_reevaluation.clone();
        if let (Some(cfg), Some(budget)) = (&reeval, full_budget) {
            options.max_evaluations = Some(budget - cfg.reserve(budget));
        }
        let vars = self.variables.clone();
        let start = Instant::now();
        let mut rng = Rng::new(options.seed);
        let mut record = Tracker::new(options.max_evaluations, start);
        self.objective.audit(&mut record)?;
        let paired = options.mutation_credit_assignment == MutationCreditAssignment::Paired;
        let true_call_rate =
            options.mutation_operator_policy == MutationOperatorPolicy::UcbTrueCallRate;
        let mut scenario_calls_before = None;
        if let ObjectiveSource::Scenarios(scenarios) = &mut self.objective {
            if options.elite_reevaluation > 0 {
                return Err(GAError::Configuration(
                    "elite_reevaluation is not supported with a scenario objective".into(),
                ));
            }
            if options.constraint_handling.is_none()
                || (options.mutation_operator_credit == MutationCredit::ScenarioFeasibility
                    && !scenarios.is_full())
            {
                return Err(GAError::Configuration(
                    "scenario objectives require constraint handling and full mode for complete-scenario credit".into(),
                ));
            }
            scenarios.audit_counter()?;
            scenario_calls_before = Some(scenarios.summary.actual_calls);
            record.physical_budget_exhausted = !scenarios.has_budget();
        }
        let mut credit =
            (options.mutation_operator_policy != MutationOperatorPolicy::Legacy).then(|| {
                CreditBook::new(
                    options.mutation_operator_policy,
                    options.mutation_credit_window,
                    options.resolved_mutations(),
                )
            });
        // Opt-in parallel batch path: only a shared callback (`Fn + Sync`) can be
        // evaluated on worker threads, and only while every accuracy condition
        // holds. In all other cases `batch_threads` stays `None` and the run uses
        // the untouched sequential path; the reason is reported in
        // `RunResult::evaluation_threads_fallback` (see
        // `Options::evaluation_threads`). Paired/true-call credit needs an
        // independent counter or scenarios, which a shared callback never has, so
        // those combinations are already rejected by `resolve_options` above.
        let (batch_threads, threads_fallback) = match options.evaluation_threads {
            Some(n) if n > 1 => match &self.objective {
                ObjectiveSource::SharedCallback { .. }
                    if options.mutation_operator_policy == MutationOperatorPolicy::Legacy
                        && options.acceptable_cost.is_none() =>
                {
                    (Some(n), None)
                }
                ObjectiveSource::SharedCallback { .. }
                    if options.mutation_operator_policy != MutationOperatorPolicy::Legacy =>
                {
                    (None, Some(EvaluationThreadsFallback::OperatorPolicyActive))
                }
                ObjectiveSource::SharedCallback { .. } => {
                    (None, Some(EvaluationThreadsFallback::AcceptableCostSet))
                }
                _ => (None, Some(EvaluationThreadsFallback::ObjectiveNotShareable)),
            },
            _ => (None, None),
        };
        // Set when at least one batch was actually dispatched to worker threads;
        // reported as `RunResult::evaluation_threads_used`.
        let mut batch_dispatched = false;
        if true_call_rate {
            credit
                .as_mut()
                .unwrap()
                .use_call_rate(self.objective.scenarios().unwrap().count())?;
        }
        // The paired/true-call one-gene limit was already validated and applied by
        // `resolve_options` above.
        if options.reliability_mode && options.discrete_certification {
            let objective_budget = options.max_evaluations.unwrap_or(0);
            let coverage_budget = self
                .objective
                .scenarios()
                .map_or(objective_budget, |scenarios| {
                    objective_budget.min(scenarios.affordable_batches())
                });
            if let Some(axes) = discrete::axes(&vars, coverage_budget) {
                let size = axes.iter().map(Vec::len).product::<usize>();
                let mut checked = 0usize;
                let mut reason = Termination::EvaluationBudget;
                for i in 0..size {
                    if options
                        .timeout
                        .is_some_and(|limit| start.elapsed() >= limit)
                    {
                        reason = Termination::Timeout;
                        break;
                    }
                    if self.exit_callback.as_mut().is_some_and(|f| f()) {
                        reason = Termination::ExternalStop;
                        break;
                    }
                    let mut c = Candidate::new(discrete::point(&axes, i));
                    let before = record.evaluations;
                    let trial = self.objective.evaluate(
                        &mut c,
                        &mut record,
                        &options,
                        &vars,
                        EvaluationRole::Search,
                    )?;
                    // A deadline can expire in the exit callback or while
                    // preparing a point. Refused work is not a checked point.
                    let attempted = trial
                        .as_ref()
                        .map_or(record.evaluations > before, |trial| trial.actual_calls > 0);
                    if !attempted {
                        reason = if start_expired(start, &options) {
                            Termination::Timeout
                        } else if record.physical_budget_exhausted {
                            Termination::PhysicalBudget
                        } else {
                            Termination::EvaluationBudget
                        };
                        break;
                    }
                    checked += 1;
                    if record.accepted(options.acceptable_cost) {
                        reason = Termination::AcceptableTarget;
                        break;
                    }
                    if trial
                        .as_ref()
                        .is_some_and(|trial| trial.actual_calls < trial.observations.len())
                        && start_expired(start, &options)
                    {
                        reason = Termination::Timeout;
                        break;
                    }
                }
                let exhausted = checked == size;
                if exhausted && reason == Termination::EvaluationBudget {
                    reason = Termination::DiscreteSpaceExhausted;
                }
                let certified = exhausted
                    && !record.accepted(options.acceptable_cost)
                    && record.valid == size
                    && record.invalid == 0
                    && record.evaluations == size;
                self.objective.audit(&mut record)?;
                let mut result =
                    record.finish(reason, &[], GenerationStats::default(), &options, None);
                // The discrete-certification path evaluates sequentially.
                result.evaluation_threads_used = 1;
                result.evaluation_threads_fallback = threads_fallback;
                if let Some(scenarios) = self.objective.scenarios() {
                    result.scenario_summary = Some(scenarios.summary.clone());
                    result.physical_evaluations = Some(
                        scenarios.summary.actual_calls
                            - scenario_calls_before.expect("scenario counter captured"),
                    );
                }
                result.discrete_search_applied = true;
                result.discrete_space_size = Some(size);
                result.discrete_points_checked = Some(checked);
                result.discrete_space_exhausted = Some(exhausted);
                result.discrete_absence_certified = Some(certified);
                if let Some(listener) = self.event_listener.as_mut() {
                    listener(RunEvent::Finished(&result));
                    self.objective.audit(&mut record)?;
                }
                return Ok(result);
            }
        }
        if options.discrete_certification {
            record
                .warnings
                .push(RunWarning::DiscreteCertificationUnavailable);
        }
        if options.probe_cost_function {
            let invalid_before = record.invalid;
            // As in the legacy API, probe both extreme decision vectors.
            // These are real objective callbacks and are charged against
            // the same hard evaluation budget; probes do not join the population.
            for values in [
                vars.iter().map(|v| v.min).collect(),
                vars.iter()
                    .map(|v| {
                        if options.reliability_mode {
                            if let Some(last) = v
                                .grid_len()
                                .and_then(|count| v.grid_point(count - 1))
                                .filter(|&x| v.contains(x))
                            {
                                return last;
                            }
                        }
                        v.max
                    })
                    .collect(),
            ] {
                if record.at_budget() || start_expired(start, &options) {
                    break;
                }
                let mut candidate = Candidate::new(values);
                self.objective.evaluate(
                    &mut candidate,
                    &mut record,
                    &options,
                    &vars,
                    EvaluationRole::Auxiliary,
                )?;
                if options.reliability_mode && record.last_callback_error {
                    break;
                }
                if options.reliability_mode && record.accepted(options.acceptable_cost) {
                    break;
                }
            }
            if record.invalid > invalid_before {
                record.warnings.push(RunWarning::InvalidBoundaryProbe);
            }
        }
        let mut made_hooks = self
            .factory
            .as_mut()
            .map(|f| f.build(&options, &vars))
            .transpose()?;
        let hooks = if self.factory.is_some() {
            &mut made_hooks
        } else {
            &mut self.operator_hooks
        };
        let mut ranker = Ranker::new(
            options.constraint_handling,
            options.constraint_penalty_weight,
        );
        let mut generations = 0usize;
        let mut diversity_initial: Option<f64> = None;
        let mut initial_parent_cost_spread: Option<ParentCostSpread> = None;
        let mut column_initial = vec![None; vars.len()];
        // The bounds that breeding uses; they differ from `vars` only while
        // `saturation_reset` has them narrowed.
        let mut active = vars.clone();
        let mut saturation = options.saturation_reset.map(SaturationReset::new);
        let mut spans: Vec<(f64, f64)> = Vec::new();
        let mut history: Vec<f64> = Vec::new();
        let mut evaluations_history: Vec<usize> = Vec::new();
        let mut population = Vec::with_capacity(options.population_size);
        let mut spare = Vec::with_capacity(options.population_size);
        let mut global_seen: HashSet<Vec<u64>> = HashSet::new();
        let mut coordinates =
            (options.learned_coordinates_probability > 0.0).then(|| LearnedCoordinates::new(&vars));
        let mut adaptive = options
            .resolved_mutations()
            .contains(&crate::Mutation::AdaptiveStep)
            .then(|| AdaptiveSteps::new(vars.len(), options.normal_mutation_max_std_dev));

        let mut initial_population = options.capture_initial_population.then(Vec::new);
        let mut invalid_population_resamples = 0;
        loop {
            while population.len() < options.population_size {
                if record.at_budget()
                    || record.accepted(options.acceptable_cost)
                    || start_expired(start, &options)
                {
                    break;
                }
                if let Some(threads) = batch_threads {
                    // Batch path: collect the whole wave of genomes on this
                    // thread (same RNG order as the sequential loop), charge
                    // every non-cached call upfront, evaluate the wave in
                    // parallel, then apply the outcomes in index order.
                    let want = options.population_size - population.len();
                    let mut pending: Vec<PendingEval> = Vec::with_capacity(want);
                    let mut dispatched: HashSet<Vec<u64>> = HashSet::new();
                    while pending.len() < want {
                        if record.at_budget()
                            || record.accepted(options.acceptable_cost)
                            || start_expired(start, &options)
                        {
                            break;
                        }
                        let initial = hooks
                            .as_mut()
                            .and_then(|h| h.initial_candidate(&vars, &mut rng));
                        let c = Candidate::new(checked_genome(initial, &vars, &mut rng)?);
                        let request = options.cache_evaluations.then(|| key(&c.values));
                        let kind = classify_pending(&request, &mut record, &mut dispatched);
                        pending.push(PendingEval {
                            candidate: c,
                            request,
                            kind,
                            refused: false,
                            unique: Vec::new(),
                        });
                    }
                    if pending.is_empty() {
                        break;
                    }
                    batch_dispatched |= self.objective.run_batch(
                        &mut pending,
                        &mut record,
                        &options,
                        &vars,
                        threads,
                        start,
                        true,
                    )?;
                    for p in pending {
                        // A slow initializer may consume the deadline before the
                        // evaluator starts. Paid failures and complete cache hits
                        // still belong to the initial cohort and its snapshot.
                        if p.refused && !p.candidate.evaluation_complete {
                            break;
                        }
                        if options.ensure_unique_individuals {
                            global_seen.insert(unique_key(&p.candidate.values));
                        }
                        if let Some(initial) = &mut initial_population {
                            if invalid_population_resamples == 0 {
                                initial.push(p.candidate.values.clone());
                            }
                        }
                        population.push(p.candidate);
                        if record.accepted(options.acceptable_cost) {
                            break;
                        }
                    }
                    continue;
                }
                let initial = hooks
                    .as_mut()
                    .and_then(|h| h.initial_candidate(&vars, &mut rng));
                let mut c = Candidate::new(checked_genome(initial, &vars, &mut rng)?);
                let evaluations_before = record.evaluations;
                self.objective.evaluate(
                    &mut c,
                    &mut record,
                    &options,
                    &vars,
                    EvaluationRole::Search,
                )?;
                // A slow initializer may consume the deadline before the
                // evaluator starts. Paid failures and complete cache hits
                // still belong to the initial cohort and its snapshot.
                if record.evaluations == evaluations_before && !c.evaluation_complete {
                    break;
                }
                if options.ensure_unique_individuals {
                    global_seen.insert(unique_key(&c.values));
                }
                if let Some(initial) = &mut initial_population {
                    if invalid_population_resamples == 0 {
                        initial.push(c.values.clone());
                    }
                }
                population.push(c);
                if record.accepted(options.acceptable_cost) {
                    break;
                }
            }

            if !options.reliability_mode
                || record.at_budget()
                || start_expired(start, &options)
                || record.accepted(options.acceptable_cost)
                || population.iter().any(|c| c.valid)
                // Only the crate-private `initial_stop` (used by the portfolio arm) breaks
                // the resampling of an all-invalid cohort; the public exit callback keeps
                // its between-generations-only contract here.
                || initial_stop.is_some_and(|f| f())
            {
                break;
            }
            if let (Some(best), Some(last)) = (record.best.as_ref(), population.last_mut()) {
                *last = best.clone();
                break;
            }
            population.clear();
            invalid_population_resamples += 1;
        }
        ranker.update(&population, 0, options.number_of_generations);
        retain_survivors(
            &mut population,
            &mut ranker,
            &options,
            record.best.as_ref(),
            hooks,
        )?;
        if let Some(c) = population.first() {
            history.push(c.score);
            evaluations_history.push(record.evaluations);
        }
        let mut best_previous = population.first().map(|c| c.score).unwrap_or(f64::INFINITY);
        let mut average_previous = mean_best(
            &population,
            options.keep_count() - options.immigration_number,
        );
        let mut stalled = 0usize;
        let mut min_stalled = 0usize;
        let mut idle = 0usize;
        let mut restarts = 0usize;
        let mut refreshes = 0usize;
        let mut refreshes_since_improvement = 0usize;
        let mut verified_stagnant = 0usize;
        let mut immigration_events = 0usize;
        let mut duplicate_fallbacks = 0usize;

        let reason = 'run: loop {
            if record.accepted(options.acceptable_cost) {
                break 'run Termination::AcceptableTarget;
            }
            if record.at_budget() {
                break 'run if record.physical_budget_exhausted {
                    Termination::PhysicalBudget
                } else {
                    Termination::EvaluationBudget
                };
            }
            if let Some(limit) = options.timeout {
                if start.elapsed() >= limit {
                    break 'run Termination::Timeout;
                }
            }
            if self.exit_callback.as_mut().is_some_and(|f| f()) {
                break 'run Termination::ExternalStop;
            }
            if options
                .number_of_generations
                .is_some_and(|n| generations >= n)
            {
                break 'run Termination::GenerationLimit;
            }
            if !population.iter().any(|c| c.valid) {
                break 'run Termination::NoValidEvaluations;
            }

            let stop = match options.exit_criterion {
                ExitCriterion::AverageCost | ExitCriterion::MinimumCost
                    if !options.reliability_mode && stalled >= options.max_attempt_no =>
                {
                    Some(Termination::Stagnation)
                }
                ExitCriterion::RequestedCost
                    if record.best.as_ref().is_some_and(|candidate| {
                        candidate.feasible() && candidate.objective <= options.requested_cost
                    }) =>
                {
                    Some(Termination::RequestedCost)
                }
                ExitCriterion::RequestedRankingCost
                    if population.first().is_some_and(|candidate| {
                        candidate.valid && candidate.score <= options.requested_cost
                    }) =>
                {
                    Some(Termination::RequestedRankingCost)
                }
                _ => None,
            };
            if let Some(reason) = stop {
                break 'run reason;
            }
            // A streak of generations without a single charged evaluation means
            // the budget can no longer be spent: with the cache on those are
            // cache-hit-only generations, with the cache off a generation that
            // produces no offspring to evaluate at all (e.g. 100% elitism with
            // zero immigration). Either way the run terminates here instead of
            // spinning (the Python reference exits "no_new_evaluations" in the
            // same situation).
            if idle >= 20 {
                break 'run Termination::NoProgress;
            }

            generations += 1;
            if let Some(hook) = hooks.as_mut() {
                hook.generation_start(generations);
            }
            if options.elite_reevaluation > 0 {
                self.objective
                    .reevaluate_elites(&mut population, &mut record, &options, &vars)?;
                // The callers' diversity and breeding read the order of the elites.
                prepare(&mut population, &ranker, hooks.as_deref_mut())?;
            }
            let keep_count = options.keep_count().min(population.len());
            let elites = &population[..keep_count];
            let views: Vec<_> = if hooks.is_some() {
                elites.iter().map(CandidateView::from).collect()
            } else {
                Vec::new()
            };
            let mut cost_diversity = diversity::cost(
                elites,
                options.cost_diversity_metric,
                &mut diversity_initial,
            );
            let mut column_diversity = diversity::columns(
                elites,
                &active,
                options.columnar_diversity_metric,
                &mut column_initial,
            );
            if let Some(hook) = hooks.as_mut() {
                if hook.exit(GenerationView {
                    completed_generations: generations - 1,
                    objective_evaluations: record.evaluations,
                    ranked: &views,
                }) {
                    generations -= 1;
                    break 'run Termination::ExternalStop;
                }
                hook.update_diversity(&views, &mut cost_diversity, &mut column_diversity);
                if !std::iter::once(&cost_diversity)
                    .chain(&column_diversity)
                    .all(|x| (0.0..=1.0).contains(x))
                {
                    return Err(GAError::Configuration(
                        "custom diversity must be in [0, 1]".into(),
                    ));
                }
            }
            let mut linkage = options
                .compensatory_mutation
                .and_then(|mode| Linkage::build(elites, &active, mode));
            let reference_score = if credit.is_some() {
                let mut values: Vec<_> = elites
                    .iter()
                    .filter(|c| c.valid)
                    .map(|c| c.score)
                    .filter(|s| s.is_finite())
                    .collect();
                values.sort_by(f64::total_cmp);
                values.get(values.len() / 2).copied()
            } else {
                None
            };
            let column_rate = if column_diversity.is_empty() {
                0.0
            } else {
                column_diversity.iter().sum::<f64>() / column_diversity.len() as f64
            }
            .clamp(0.0, 1.0);
            let rate_span = options.crossover_max_probability - options.crossover_min_probability;
            let crossover_cost_probability =
                options.crossover_min_probability + rate_span * cost_diversity.clamp(0.0, 1.0);
            let crossover_column_probability =
                options.crossover_min_probability + rate_span * column_rate;
            let refresh_due = options.reliability_mode
                && options.reliability_refresh_percentage > 0.0
                && options
                    .reliability_refresh_patience
                    .is_some_and(|n| n > 0 && verified_stagnant >= n && verified_stagnant % n == 0);
            let calls_remaining = options
                .max_evaluations
                .unwrap_or(usize::MAX)
                .saturating_sub(record.evaluations);
            let restart_due = refresh_due
                && options
                    .reliability_restart_after_refreshes
                    .is_some_and(|n| refreshes_since_improvement >= n);
            let legacy_restart = options.reliability_mode
                && options
                    .stagnation_restart_patience
                    .is_some_and(|n| n > 0 && stalled >= n);
            // All replacement evaluations must fit before committing a restart.
            let restart = (restart_due || legacy_restart)
                && record.best.is_some()
                && calls_remaining >= options.population_size - 1
                && self.objective.scenarios().map_or(true, |scenarios| {
                    scenarios.affordable_batches() >= options.population_size - 1
                });
            let adaptive_due = options.adaptive_immigration_percentage > 0.0
                && options
                    .adaptive_immigration_patience
                    .is_some_and(|n| min_stalled >= n && min_stalled % n == 0)
                && cost_diversity < options.adaptive_immigration_diversity_threshold;
            let extra_immigrants = if adaptive_due {
                ((keep_count as f64 * options.adaptive_immigration_percentage / 100.0).ceil()
                    as usize)
                    .max(1)
            } else {
                0
            };
            let refresh_immigrants = if refresh_due {
                ((keep_count as f64 * options.reliability_refresh_percentage / 100.0).ceil()
                    as usize)
                    .max(1)
            } else {
                0
            };
            let mut immigration = options
                .immigration_number
                .max(extra_immigrants)
                .max(refresh_immigrants)
                .min(keep_count.saturating_sub(1));

            if !restart {
                if let Some(count) = hooks
                    .as_mut()
                    .and_then(|h| h.immigration_count(&views, immigration))
                {
                    if count >= keep_count {
                        return Err(GAError::Configuration(
                            "custom immigration must leave at least one elite".into(),
                        ));
                    }
                    immigration = count;
                }
            }

            let verified_before = record.best.as_ref().map(|c| (c.objective, c.violation));
            let mut next = std::mem::take(&mut spare);
            let mut restored = false;
            if restart {
                next.push(
                    record
                        .best
                        .as_ref()
                        .expect("restart has a verified incumbent")
                        .clone(),
                );
            } else {
                next.extend(elites.iter().take(keep_count - immigration).cloned());
                if options.reliability_mode {
                    restored = preserve_incumbent(&mut next, record.best.as_ref());
                }
            }
            let prev_evals = record.evaluations;
            if options.ensure_unique_individuals {
                for elite in &next {
                    global_seen.insert(unique_key(&elite.values));
                }
            }
            // A restart searches the whole domain again.
            if let Some(state) = saturation.as_mut().filter(|_| restart) {
                state.restore(
                    &vars,
                    &mut active,
                    &mut diversity_initial,
                    &mut column_initial,
                );
            }
            // Periodic and diversity-triggered immigration are distinct from restart.
            let immigrant_count = if restart {
                options.population_size - 1
            } else {
                immigration
            };
            for _ in 0..immigrant_count {
                if record.at_budget() || record.accepted(options.acceptable_cost) {
                    break;
                }
                if options
                    .timeout
                    .is_some_and(|limit| start.elapsed() >= limit)
                {
                    break;
                }
                if let Some(threads) = batch_threads {
                    // Batch path: collect the whole immigrant wave on this thread
                    // (same RNG order), charge upfront, evaluate in parallel, then
                    // apply the outcomes in index order. Restarts never reach
                    // here: they require `reliability_mode`, hence `acceptable_cost`,
                    // which disables the batch path.
                    let mut pending: Vec<PendingEval> = Vec::new();
                    let mut dispatched: HashSet<Vec<u64>> = HashSet::new();
                    let mut stopped_by_refusal = false;
                    for _ in 0..immigrant_count {
                        if record.at_budget()
                            && !start_expired(start, &options)
                            && has_provisional_duplicates(&pending)
                        {
                            // Same as for offspring: resolve provisional duplicate
                            // charges before deciding that the budget is spent.
                            batch_dispatched |= self.objective.run_batch(
                                &mut pending,
                                &mut record,
                                &options,
                                &vars,
                                threads,
                                start,
                                true,
                            )?;
                            for p in pending.drain(..) {
                                if p.refused && !p.candidate.evaluation_complete {
                                    stopped_by_refusal = true;
                                    break;
                                }
                                if options.ensure_unique_individuals {
                                    global_seen.insert(p.unique);
                                }
                                next.push(p.candidate);
                                if !restart {
                                    immigration_events += 1;
                                }
                            }
                            dispatched.clear();
                            if stopped_by_refusal {
                                break;
                            }
                        }
                        if record.at_budget() || record.accepted(options.acceptable_cost) {
                            break;
                        }
                        if options
                            .timeout
                            .is_some_and(|limit| start.elapsed() >= limit)
                        {
                            break;
                        }
                        let immigrant = hooks.as_mut().and_then(|h| h.immigrant(&vars, &mut rng));
                        let domain = if immigrant.is_some() { &vars } else { &active };
                        let vals = checked_genome(immigrant, domain, &mut rng)?;
                        let k = if options.ensure_unique_individuals {
                            unique_key(&vals)
                        } else {
                            Vec::new()
                        };
                        // Restarts and immigration may revisit prior points.
                        // Stationary objectives can use the evaluation cache.
                        let mut immigrant = Candidate::new(vals);
                        immigrant.immigrant = !restart;
                        let request = options.cache_evaluations.then(|| key(&immigrant.values));
                        let kind = classify_pending(&request, &mut record, &mut dispatched);
                        pending.push(PendingEval {
                            candidate: immigrant,
                            request,
                            kind,
                            refused: false,
                            unique: k,
                        });
                    }
                    if stopped_by_refusal {
                        pending.clear();
                    }
                    batch_dispatched |= self.objective.run_batch(
                        &mut pending,
                        &mut record,
                        &options,
                        &vars,
                        threads,
                        start,
                        true,
                    )?;
                    for p in pending {
                        // Do not report admission, refresh, or a completed restart
                        // when the evaluator refused to start after a slow hook.
                        if p.refused && !p.candidate.evaluation_complete {
                            break;
                        }
                        if options.ensure_unique_individuals {
                            global_seen.insert(p.unique);
                        }
                        next.push(p.candidate);
                        if !restart {
                            immigration_events += 1;
                        }
                    }
                    break;
                }
                let immigrant = hooks.as_mut().and_then(|h| h.immigrant(&vars, &mut rng));
                let domain = if immigrant.is_some() { &vars } else { &active };
                let vals = checked_genome(immigrant, domain, &mut rng)?;
                let k = if options.ensure_unique_individuals {
                    unique_key(&vals)
                } else {
                    Vec::new()
                };
                // Restarts and immigration may revisit prior points.
                // Stationary objectives can use the evaluation cache.
                let mut immigrant = Candidate::new(vals);
                immigrant.immigrant = !restart;
                let evaluations_before = record.evaluations;
                self.objective.evaluate(
                    &mut immigrant,
                    &mut record,
                    &options,
                    &vars,
                    EvaluationRole::Search,
                )?;
                // Do not report admission, refresh, or a completed restart
                // when the evaluator refused to start after a slow hook.
                if record.evaluations == evaluations_before && !immigrant.evaluation_complete {
                    break;
                }
                if options.ensure_unique_individuals {
                    global_seen.insert(k);
                }
                next.push(immigrant);
                if !restart {
                    immigration_events += 1;
                }
            }

            let admitted_immigrants =
                next.len()
                    .saturating_sub(if restart { 1 } else { keep_count - immigration });
            if restart && admitted_immigrants == immigrant_count {
                restarts += 1;
                refreshes_since_improvement = 0;
            } else if refresh_due && !restart && admitted_immigrants > 0 {
                refreshes += 1;
                refreshes_since_improvement += 1;
            }
            let offspring_target = if restart || record.accepted(options.acceptable_cost) {
                next.len()
            } else {
                options.population_size - (immigrant_count - admitted_immigrants)
            };
            if !restart && (restored || admitted_immigrants > 0) {
                // Use the fresh measured scores of immigrants for parent
                // selection without advancing the constraint schedule.
                prepare(&mut next, &ranker, hooks.as_deref_mut())?;
            }
            let mating_pool = &next[..keep_count.min(next.len())];
            let selected_count = options
                .number_of_crossover_parents
                .filter(|&n| n > 1)
                .unwrap_or(keep_count)
                .min(mating_pool.len());
            let mates = if restart
                || offspring_target == next.len()
                || record.at_budget()
                || start_expired(start, &options)
            {
                Vec::new()
            } else {
                let mut pool = operators::sample_order(
                    mating_pool.len(),
                    selected_count,
                    options.parent_selection.into(),
                    &mut rng,
                );
                if let Some(hooks) = hooks.as_mut() {
                    let views: Vec<_> = mating_pool.iter().map(CandidateView::from).collect();
                    for index in &mut pool {
                        if let Some(picked) = hooks.select_parent(&views, &mut rng) {
                            if picked >= mating_pool.len() {
                                return Err(GAError::Configuration(
                                    "custom parent selector returned an out-of-range index".into(),
                                ));
                            }
                            *index = picked;
                        }
                    }
                }
                operators::parent_pairs(&pool, &mut rng)
            };
            let vacant = offspring_target.saturating_sub(next.len());
            let mut raw_children = Vec::with_capacity(vacant.min(mates.len() * 2));
            if let Some(book) = credit.as_mut() {
                book.begin_generation();
            }
            let mutation = MutationContext {
                vars: &active,
                options: &options,
                columns: &column_diversity,
                average_column: column_rate,
                cost_diversity,
                stalled: min_stalled,
                adaptive: adaptive.as_ref(),
            };
            let mating = Mating {
                elites: mating_pool,
                vars: &active,
                options: &options,
                cost_probability: crossover_cost_probability,
                column_probability: crossover_column_probability,
            };
            let spread = *initial_parent_cost_spread
                .get_or_insert_with(|| ParentCostSpread::from_population(elites));
            for pair in mates {
                if raw_children.len() == vacant
                    || record.at_budget()
                    || start_expired(start, &options)
                {
                    break;
                }
                let parents = mating.parent_diversity(pair, spread);
                let genes = coordinates.as_ref().map(|_| mating.genes(pair));
                let rank = mating.rank(pair);
                let child_of = |values| {
                    let mut child = Offspring::new(values, parents);
                    child.rank = rank;
                    child.genes.clone_from(&genes);
                    child
                };
                let first_slot = raw_children.len();
                let pair_target = (first_slot + 2).min(vacant);
                if !options.ensure_unique_individuals {
                    let values = mating.combine(pair, hooks.as_deref_mut(), &mut rng)?;
                    raw_children.extend(
                        values
                            .into_iter()
                            .take(pair_target - first_slot)
                            .map(child_of),
                    );
                    continue;
                }

                let mut pending = Vec::with_capacity(2);
                for attempt in 1..=UNIQUE_ATTEMPTS {
                    if raw_children.len() == pair_target || start_expired(start, &options) {
                        break;
                    }
                    if pending.is_empty() {
                        pending.extend(mating.combine(pair, hooks.as_deref_mut(), &mut rng)?);
                    }
                    let remaining = pair_target - raw_children.len();
                    for _ in 0..remaining.min(pending.len()) {
                        let values = if raw_children.len() == first_slot && remaining == 2 {
                            pending.remove(0)
                        } else {
                            pending.pop().expect("untried crossover child")
                        };
                        let mut child = child_of(values);
                        if attempt > MUTATE_AFTER {
                            let limit = if paired || true_call_rate {
                                1
                            } else {
                                attempt - MUTATE_AFTER
                            };
                            mutate_offspring(
                                &mut child,
                                &mutation,
                                Some(limit),
                                None,
                                hooks.as_deref_mut(),
                                credit.as_mut(),
                                coordinates.as_mut(),
                                &mut rng,
                            )?;
                            child.repaired = true;
                        }
                        if global_seen.insert(unique_key(&child.values)) {
                            raw_children.push(child);
                        } else if let Some(book) = credit.as_mut() {
                            book.record_reward(&child.trace, None);
                        }
                    }
                }
                if raw_children.len() < pair_target && !start_expired(start, &options) {
                    let admitted = raw_children.len() - first_slot;
                    let fresh = mating.combine(pair, hooks.as_deref_mut(), &mut rng)?;
                    for values in fresh
                        .into_iter()
                        .skip(admitted)
                        .take(pair_target - raw_children.len())
                    {
                        if !global_seen.insert(unique_key(&values)) {
                            duplicate_fallbacks += 1;
                        }
                        raw_children.push(child_of(values));
                    }
                }
            }
            let mut chosen = mutation.select_offspring(&raw_children, &mut rng);
            if let Some(hook) = hooks.as_mut() {
                let views: Vec<_> = raw_children
                    .iter()
                    .map(|child| OffspringView {
                        values: &child.values,
                        parent_distance: child.parents.structural,
                        parent_cost_distance: child.parents.cost,
                    })
                    .collect();
                hook.select_mutations(&views, &mut chosen, &mut rng);
            }
            if let Some(threads) = batch_threads {
                // Batch path: paired and operator credit are impossible here
                // (both need a counter/scenarios or a non-Legacy policy, which
                // disable the batch path), so the per-child mutation runs
                // exactly as in the sequential loop — same RNG order, same
                // uniqueness retries — and only the evaluations are batched.
                let mut pending: Vec<PendingEval> = Vec::new();
                let mut dispatched: HashSet<Vec<u64>> = HashSet::new();
                for (mut offspring, selected) in raw_children.into_iter().zip(chosen) {
                    if record.at_budget()
                        && !start_expired(start, &options)
                        && has_provisional_duplicates(&pending)
                    {
                        // The budget looks spent only because in-batch duplicates
                        // are charged provisionally; the sequential flow would
                        // serve a duplicate of a valid entry from the cache for
                        // free and keep going. Resolve the batch so far, then
                        // continue collecting with the exact charge count.
                        batch_dispatched |= self.objective.run_batch(
                            &mut pending,
                            &mut record,
                            &options,
                            &vars,
                            threads,
                            start,
                            true,
                        )?;
                        next.extend(pending.drain(..).map(|p| p.candidate));
                        dispatched.clear();
                    }
                    if record.at_budget() || start_expired(start, &options) {
                        break;
                    }
                    let regular_mutation = selected && !offspring.repaired;
                    if regular_mutation {
                        let attempts = if options.ensure_unique_individuals {
                            10
                        } else {
                            1
                        };
                        for attempt in 1..=attempts {
                            mutate_offspring(
                                &mut offspring,
                                &mutation,
                                None,
                                linkage.as_mut(),
                                hooks.as_deref_mut(),
                                credit.as_mut(),
                                coordinates.as_mut(),
                                &mut rng,
                            )?;
                            if !options.ensure_unique_individuals
                                || global_seen.insert(unique_key(&offspring.values))
                            {
                                break;
                            }
                            if attempt == attempts {
                                duplicate_fallbacks += 1;
                            }
                        }
                    }
                    let Offspring {
                        values,
                        parents,
                        rank,
                        step,
                        adapted,
                        ..
                    } = offspring;
                    let mut child = Candidate::new(values);
                    child.parent_distance = parents.structural;
                    child.learned = Lesson::of(rank, step, adapted);
                    let request = options.cache_evaluations.then(|| key(&child.values));
                    let kind = classify_pending(&request, &mut record, &mut dispatched);
                    pending.push(PendingEval {
                        candidate: child,
                        request,
                        kind,
                        refused: false,
                        unique: Vec::new(),
                    });
                }
                batch_dispatched |= self.objective.run_batch(
                    &mut pending,
                    &mut record,
                    &options,
                    &vars,
                    threads,
                    start,
                    true,
                )?;
                for p in pending {
                    next.push(p.candidate);
                    if record.accepted(options.acceptable_cost) {
                        break;
                    }
                }
            } else {
                for (mut offspring, selected) in raw_children.into_iter().zip(chosen) {
                    if record.at_budget() || start_expired(start, &options) {
                        break;
                    }
                    let regular_mutation = selected && !offspring.repaired;
                    let mut paired_baseline = None;
                    if paired && regular_mutation && record.remaining() >= 2 {
                        let mut baseline = Candidate::new(offspring.values.clone());
                        let before_calls = record.evaluations;
                        self.objective.evaluate(
                            &mut baseline,
                            &mut record,
                            &options,
                            &vars,
                            EvaluationRole::Auxiliary,
                        )?;
                        if baseline.valid && record.evaluations > before_calls {
                            if let Some(book) = credit.as_mut() {
                                book.paired_baselines += 1;
                            }
                            paired_baseline = Some(baseline);
                        }
                        if record.accepted(options.acceptable_cost)
                            || start_expired(start, &options)
                        {
                            if let Some(book) = credit.as_mut() {
                                book.paired_incomplete += 1;
                            }
                            break;
                        }
                    }
                    if regular_mutation {
                        let attempts = if options.ensure_unique_individuals {
                            10
                        } else {
                            1
                        };
                        for attempt in 1..=attempts {
                            mutate_offspring(
                                &mut offspring,
                                &mutation,
                                None,
                                linkage.as_mut(),
                                hooks.as_deref_mut(),
                                credit.as_mut(),
                                coordinates.as_mut(),
                                &mut rng,
                            )?;
                            if !options.ensure_unique_individuals
                                || global_seen.insert(unique_key(&offspring.values))
                            {
                                break;
                            }
                            if attempt == attempts {
                                duplicate_fallbacks += 1;
                            }
                        }
                    }
                    let Offspring {
                        values,
                        parents,
                        trace,
                        rank,
                        step,
                        adapted,
                        ..
                    } = offspring;
                    let mut child = Candidate::new(values);
                    child.parent_distance = parents.structural;
                    child.learned = Lesson::of(rank, step, adapted);
                    let before_valid = record.valid;
                    let scenario_trial = self.objective.evaluate(
                        &mut child,
                        &mut record,
                        &options,
                        &vars,
                        EvaluationRole::Search,
                    )?;
                    if let Some(book) = credit.as_mut() {
                        let score = if record.valid > before_valid {
                            Some(ranker.score(&child))
                        } else {
                            None
                        };
                        let reference = if paired {
                            paired_baseline.as_ref().map(|c| ranker.score(c))
                        } else {
                            reference_score
                        };
                        let gain = if paired && trace.len() != 1 {
                            None
                        } else {
                            improvement(score, reference)
                        };
                        if paired && !trace.is_empty() && gain.is_none() {
                            book.paired_incomplete += 1;
                        }
                        match options.mutation_operator_credit {
                            MutationCredit::Objective if paired => book.record_reward(&trace, gain),
                            MutationCredit::Objective => book.observe(&trace, score, reference),
                            MutationCredit::Feasibility if paired && trace.len() != 1 => {
                                book.record_reward(&trace, None)
                            }
                            MutationCredit::Feasibility => {
                                let reward = match (score, paired_baseline.as_ref()) {
                                    (Some(_), Some(baseline)) if baseline.violation > 0.0 => Some(
                                        ((baseline.violation - child.violation)
                                            / (1.0 + baseline.violation))
                                            .max(0.0),
                                    ),
                                    (Some(_), Some(_)) => {
                                        gain.map(|delta| if child.feasible() { delta } else { 0.0 })
                                    }
                                    (Some(_), None) if !paired => Some(if child.feasible() {
                                        0.5 + 0.5 * gain.unwrap_or(0.0)
                                    } else {
                                        0.5 / (1.0 + child.violation)
                                    }),
                                    _ => None,
                                };
                                book.record_reward(&trace, reward);
                            }
                            _ => book.observe_scenario(
                                &trace,
                                scenario_trial.as_ref(),
                                options.mutation_operator_credit,
                                gain,
                            )?,
                        }
                    }
                    next.push(child);
                    if record.accepted(options.acceptable_cost) {
                        break;
                    }
                }
            }
            for child in &mut next {
                let Some(lesson) = child.learned.take() else {
                    continue;
                };
                if !child.valid {
                    continue;
                }
                let success = (child.violation, child.objective) < lesson.rank;
                if let (Some(state), Some(step)) = (coordinates.as_mut(), &lesson.step) {
                    state.learn(step, success);
                }
                if let Some(state) = adaptive.as_mut() {
                    let target = AdaptiveSteps::target(
                        options.adaptive_step_min_success_rate,
                        cost_diversity,
                    );
                    state.learn(&lesson.adapted, &vars, success, target);
                }
            }
            if next.is_empty() {
                break 'run Termination::NoValidEvaluations;
            }
            if record.evaluations == prev_evals {
                idle += 1;
            } else {
                idle = 0;
            }
            ranker.update(&next, generations, options.number_of_generations);
            if matches!(
                options.constraint_handling,
                Some(ConstraintMethod::AdaptivePenalty | ConstraintMethod::Epsilon)
            ) && hooks.is_none()
                && !restart
                && keep_count > immigration
            {
                let mut previous: Vec<_> = elites[..keep_count - immigration]
                    .iter()
                    .filter(|c| c.valid)
                    .collect();
                previous.sort_by(|a, b| ranker.compare(a, b));
                let count = (options.keep_count() - options.immigration_number).min(previous.len());
                if count > 0 {
                    best_previous = ranker.score(previous[0]);
                    average_previous = previous[..count]
                        .iter()
                        .map(|c| ranker.score(c))
                        .sum::<f64>()
                        / count as f64;
                }
            }
            retain_survivors(
                &mut next,
                &mut ranker,
                &options,
                record.best.as_ref(),
                hooks,
            )?;
            std::mem::swap(&mut population, &mut next);
            next.clear();
            spare = next;

            let min = population.first().map(|c| c.score).unwrap_or(f64::INFINITY);
            history.push(min);
            evaluations_history.push(record.evaluations);
            if let Some(listener) = self.event_listener.as_mut() {
                listener(RunEvent::Generation {
                    number: generations,
                    objective_evaluations: record.evaluations,
                    best_score: population.iter().find(|c| c.valid).map(|c| c.score),
                });
            }
            let average = mean_best(
                &population,
                options.keep_count() - options.immigration_number,
            );
            let improved = match options.exit_criterion {
                ExitCriterion::AverageCost => average < average_previous,
                _ => min < best_previous,
            };
            if improved {
                stalled = 0;
            } else {
                stalled += 1;
            }
            let verified_after = record.best.as_ref().map(|c| (c.objective, c.violation));
            if verified_after != verified_before {
                verified_stagnant = 0;
                refreshes_since_improvement = 0;
            } else {
                verified_stagnant += 1;
            }
            if let Some(state) = saturation.as_mut() {
                // the population now holds the survivors only
                spans.clear();
                spans.resize(vars.len(), (f64::INFINITY, f64::NEG_INFINITY));
                widen_spans(&mut spans, &population);
                state.update(
                    min < best_previous,
                    &spans,
                    &vars,
                    &mut active,
                    &mut diversity_initial,
                    &mut column_initial,
                );
            }
            min_stalled = if min < best_previous {
                0
            } else {
                min_stalled + 1
            };
            best_previous = min;
            average_previous = average;
            // When no acceptable result exists, a restart preserves the exact
            // evaluated incumbent in Tracker, independent of scalar penalty ordering.
            if restart {
                stalled = 0;
            }
        };
        // Opt-in final re-evaluation phase: restore the full budget (the reserve was
        // carved out of `options`/`record` above) and re-evaluate the top-k distinct
        // individuals of the final population (the survivors after the last
        // completed generation, in ranking order) through the objective. Every
        // re-evaluation call is charged, so `max_evaluations` is never exceeded.
        let mut reeval_report: Option<FinalReevaluationReport> = None;
        let mut reeval_winner: Option<Candidate> = None;
        if let (Some(cfg), Some(budget)) = (&reeval, full_budget) {
            options.max_evaluations = Some(budget);
            record.max_evaluations = Some(budget);
            let reserve = cfg.reserve(budget);
            let pool = population.clone();
            if let Some(hook) = hooks.as_mut() {
                hook.final_reevaluation_start();
            }
            let (report, winner, all_cache_hits) = self.run_final_reevaluation(
                &mut record,
                &options,
                &vars,
                &pool,
                cfg,
                reserve,
                batch_threads,
                &mut batch_dispatched,
            )?;
            if let Some(mut winner) = winner {
                winner.score = ranker.score(&winner);
                winner.selection_key = winner.score;
                record.best = Some(winner.clone());
                reeval_winner = Some(winner);
            }
            if all_cache_hits {
                // Every planned re-evaluation sample was served from the evaluation
                // cache: the phase measured no new objective calls on (possibly
                // noisy) objectives. Samples refused by the deadline or the budget
                // do not count as cache hits.
                record
                    .warnings
                    .push(RunWarning::FinalReevaluationAllCacheHits);
            }
            reeval_report = Some(report);
        }
        let stats = GenerationStats {
            generations,
            history,
            evaluations_history,
            restarts,
            refreshes,
            immigration_events,
            duplicate_fallbacks,
            invalid_population_resamples,
            initial_population,
        };
        self.objective.audit(&mut record)?;
        let mut result =
            record.finish(reason, &population, stats, &options, reeval_winner.as_ref());
        result.evaluation_threads_used = if batch_dispatched {
            batch_threads.unwrap_or(1)
        } else {
            1
        };
        result.evaluation_threads_fallback = threads_fallback;
        if let Some(book) = credit {
            result.paired_baseline_evaluations = book.paired_baselines;
            result.paired_incomplete_trials = book.paired_incomplete;
            result.physical_operator_credit = book.physical_summary();
            result.operator_credit_summary = Some(book.summary());
        }
        result.scenario_summary = self.objective.scenarios().map(|s| s.summary.clone());
        if let Some(before) = scenario_calls_before {
            result.physical_evaluations = self
                .objective
                .scenarios()
                .map(|s| s.summary.actual_calls - before);
        }
        result.final_reevaluation = reeval_report;
        if let Some(listener) = self.event_listener.as_mut() {
            listener(RunEvent::Finished(&result));
            self.objective.audit(&mut record)?;
        }
        Ok(result)
    }

    /// Opt-in final re-evaluation phase; see [`Options::final_reevaluation`].
    ///
    /// `pool` holds the final population (survivors of the last completed
    /// generation, in ranking order). The `top_k` distinct individuals (by value
    /// bits) are re-evaluated through the objective — every call charged to
    /// `record`, whose budget was restored to the full `max_evaluations` — and the
    /// candidate with the smallest mean objective (feasible candidates first, first
    /// on ties) is returned as the winner. Returns whether every planned sample was
    /// served from the evaluation cache (all cache hits, none refused).
    #[allow(clippy::too_many_arguments)]
    fn run_final_reevaluation(
        &mut self,
        record: &mut Tracker,
        options: &Options,
        vars: &[Variable],
        pool: &[Candidate],
        cfg: &FinalReevaluation,
        reserve: usize,
        batch_threads: Option<usize>,
        batch_dispatched: &mut bool,
    ) -> Result<(FinalReevaluationReport, Option<Candidate>, bool), GAError> {
        let mut seen = HashSet::new();
        let mut cands: Vec<Vec<f64>> = Vec::with_capacity(cfg.top_k.min(pool.len()));
        for c in pool {
            if seen.insert(unique_key(&c.values)) {
                cands.push(c.values.clone());
                if cands.len() == cfg.top_k {
                    break;
                }
            }
        }
        let k = cands.len();
        let mut samples = vec![0usize; k];
        match cfg.samples {
            FinalReevaluationSamples::Fixed(r) => samples.fill(r),
            FinalReevaluationSamples::SplitReserve => {
                let r0 = reserve.checked_div(k).unwrap_or(0);
                let rem = reserve.checked_rem(k).unwrap_or(0);
                for (i, s) in samples.iter_mut().enumerate() {
                    *s = r0 + usize::from(i < rem);
                }
            }
        }
        let mut means = vec![f64::NAN; k];
        let mut mean_violations = vec![f64::NAN; k];
        let mut evaluations = 0usize;
        // Samples that passed the budget/deadline pre-check (`attempted`) and
        // samples actually served (`served`; cache hits included). A sample is a
        // cache hit exactly when it was served without being charged.
        let planned: usize = samples.iter().sum();
        let mut attempted = 0usize;
        let mut served = 0usize;
        if let Some(threads) = batch_threads {
            // Batch path: the re-evaluation is a pure batch meta over the
            // (candidate, sample) pairs — collect them in the fixed order,
            // charge upfront, evaluate in parallel, apply in index order.
            // `preserve` is false here exactly as in the sequential flow below:
            // the role is Auxiliary and the batch path requires
            // `acceptable_cost == None` (hence no reliability mode).
            let before = record.evaluations;
            let mut pending: Vec<PendingEval> = Vec::new();
            let mut dispatched: HashSet<Vec<u64>> = HashSet::new();
            'pairs: for (i, values) in cands.iter().enumerate() {
                for _ in 0..samples[i] {
                    if record.at_budget() || start_expired(record.start, options) {
                        break 'pairs;
                    }
                    let c = Candidate::new(values.clone());
                    let request = options.cache_evaluations.then(|| key(&c.values));
                    let kind = classify_pending(&request, record, &mut dispatched);
                    pending.push(PendingEval {
                        candidate: c,
                        request,
                        kind,
                        refused: false,
                        unique: Vec::new(),
                    });
                }
            }
            *batch_dispatched |= self.objective.run_batch(
                &mut pending,
                record,
                options,
                vars,
                threads,
                record.start,
                false,
            )?;
            evaluations = record.evaluations - before;
            attempted = pending.len();
            served = pending
                .iter()
                .filter(|p| p.candidate.evaluation_complete)
                .count();
            let mut idx = 0usize;
            for (i, _) in cands.iter().enumerate() {
                let mut objectives: Vec<f64> = Vec::new();
                let mut violations: Vec<f64> = Vec::new();
                for _ in 0..samples[i] {
                    if idx >= pending.len() {
                        break;
                    }
                    let p = &pending[idx];
                    idx += 1;
                    if p.candidate.valid && p.candidate.evaluation_complete {
                        objectives.push(p.candidate.objective);
                        violations.push(p.candidate.violation);
                    }
                }
                if !objectives.is_empty() {
                    (means[i], mean_violations[i]) =
                        combine_repeats(&objectives, &violations, options.median_of_repeats);
                }
            }
        } else {
            for (i, values) in cands.iter().enumerate() {
                let mut objectives: Vec<f64> = Vec::new();
                let mut violations: Vec<f64> = Vec::new();
                for _ in 0..samples[i] {
                    if record.at_budget() || start_expired(record.start, options) {
                        break;
                    }
                    attempted += 1;
                    let mut c = Candidate::new(values.clone());
                    let before = record.evaluations;
                    self.objective.evaluate(
                        &mut c,
                        record,
                        options,
                        vars,
                        EvaluationRole::Auxiliary,
                    )?;
                    evaluations += record.evaluations - before;
                    if c.evaluation_complete {
                        served += 1;
                    }
                    if c.valid && c.evaluation_complete {
                        objectives.push(c.objective);
                        violations.push(c.violation);
                    }
                }
                if !objectives.is_empty() {
                    (means[i], mean_violations[i]) =
                        combine_repeats(&objectives, &violations, options.median_of_repeats);
                }
            }
        }
        let winner = (0..k).filter(|&i| !means[i].is_nan()).min_by(|&a, &b| {
            match (mean_violations[a] > 0.0, mean_violations[b] > 0.0) {
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                _ => means[a].total_cmp(&means[b]),
            }
        });
        let winner_mean = winner.map(|wi| means[wi]);
        let winner_candidate = winner.map(|wi| {
            let mut c = Candidate::new(cands[wi].clone());
            c.objective = means[wi];
            c.violation = mean_violations[wi];
            c.valid = true;
            c.evaluation_complete = true;
            c
        });
        let report = FinalReevaluationReport {
            reserve,
            candidates: k,
            samples_per_candidate: samples,
            evaluations,
            means,
            winner,
            winner_mean,
        };
        // All planned samples attempted, all served, none charged: every sample
        // was a cache hit (a deadline/budget refusal would leave a sample
        // unserved or unattempted).
        let all_cache_hits = options.cache_evaluations
            && planned > 0
            && attempted == planned
            && served == attempted
            && evaluations == 0;
        Ok((report, winner_candidate, all_cache_hits))
    }
}

#[derive(Clone, Copy)]
enum EvaluationRole {
    Search,
    Auxiliary,
}

impl ObjectiveSource<'_> {
    fn audit(&mut self, record: &mut Tracker) -> Result<(), GAError> {
        match self {
            Self::Scenarios(scenarios) => scenarios.audit_counter(),
            Self::Callback {
                counter: Some(counter),
                ..
            } => {
                let before = (counter.read)();
                let origin = *record.counter_origin.get_or_insert(before);
                if counter.failed
                    || before.checked_sub(origin) != Some(record.verified_callback_calls)
                {
                    counter.failed = true;
                    Err(GAError::Evaluation(
                        "physical counter is inconsistent with accounted objective calls".into(),
                    ))
                } else {
                    Ok(())
                }
            }
            _ => Ok(()),
        }
    }

    /// Opt-in [`Options::elite_reevaluation`]: measure the first individuals of
    /// the ranked population once more and give each the combination of all its
    /// complete measurements. Stops at the budget or the deadline.
    fn reevaluate_elites(
        &mut self,
        population: &mut [Candidate],
        record: &mut Tracker,
        options: &Options,
        vars: &[Variable],
    ) -> Result<(), GAError> {
        let mut n = options.elite_reevaluation.min(population.len());
        if options.elite_reevaluation_on_noise && !record.repeat_differed {
            n = n.min(1);
        }
        for elite in &mut population[..n] {
            if record.at_budget() || start_expired(record.start, options) {
                break;
            }
            if !(elite.valid && elite.evaluation_complete) {
                continue;
            }
            let mut again = Candidate::new(elite.values.clone());
            self.evaluate(&mut again, record, options, vars, EvaluationRole::Auxiliary)?;
            if !(again.valid && again.evaluation_complete) {
                continue;
            }
            if elite.repeats.is_empty() {
                elite.repeats.push((elite.objective, elite.violation));
            }
            let first = elite.repeats[0];
            record.repeat_differed |= (again.objective, again.violation) != first;
            elite.repeats.push((again.objective, again.violation));
            let (objectives, violations): (Vec<f64>, Vec<f64>) =
                elite.repeats.iter().copied().unzip();
            // The mean of equal values can differ from them in the last bit; an
            // objective that repeats itself must keep its ranking.
            let steady = |values: &[f64]| values.iter().all(|v| *v == values[0]);
            let (objective, violation) =
                combine_repeats(&objectives, &violations, options.median_of_repeats);
            elite.objective = if steady(&objectives) {
                objectives[0]
            } else {
                objective
            };
            elite.violation = if steady(&violations) {
                violations[0]
            } else {
                violation
            };
        }
        Ok(())
    }

    fn evaluate(
        &mut self,
        candidate: &mut Candidate,
        record: &mut Tracker,
        options: &Options,
        vars: &[Variable],
        role: EvaluationRole,
    ) -> Result<Option<ScenarioAssessment>, GAError> {
        if options.catch_objective_panics {
            // Opt-in: a panic of the user objective aborts the run with a typed error
            // instead of propagating (the pattern of `run_portfolio`, which converts a
            // calling-thread panic into `PortfolioError::Panic`). `evaluate_inner`
            // charges the call to `record.evaluations` before entering the callback,
            // so the reported count includes the panicking call; the error propagates
            // through `GA::execute` before any further call, so the budget is never
            // exceeded, and the partially updated state is never used afterwards.
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.evaluate_inner(candidate, record, options, vars, role)
            })) {
                Ok(result) => result,
                Err(payload) => Err(GAError::ObjectivePanic {
                    message: panic_message(payload),
                    evaluations: record.evaluations,
                }),
            }
        } else {
            self.evaluate_inner(candidate, record, options, vars, role)
        }
    }

    fn evaluate_inner(
        &mut self,
        candidate: &mut Candidate,
        record: &mut Tracker,
        options: &Options,
        vars: &[Variable],
        role: EvaluationRole,
    ) -> Result<Option<ScenarioAssessment>, GAError> {
        self.audit(record)?;
        record.last_callback_error = false;
        let preserve = matches!(role, EvaluationRole::Search)
            || options.reliability_mode
            || options.acceptable_cost.is_some();
        // Avoid per-callback key allocations and hash lookups when caching is off.
        let request = options.cache_evaluations.then(|| key(&candidate.values));
        if let Some(request) = request.as_ref() {
            if let Some(&(objective, violation)) = record.cache.get(request) {
                apply_cache_hit(
                    candidate,
                    record,
                    objective,
                    violation,
                    preserve,
                    options.reliability_mode,
                );
                return Ok(None);
            }
        }
        if record.at_budget() || start_expired(record.start, options) {
            return Ok(None);
        }
        // Count before entering the user callback, including every failure.
        record.evaluations += 1;
        let domain_valid = candidate.values.len() == vars.len()
            && candidate
                .values
                .iter()
                .zip(vars)
                .all(|(&x, var)| var.contains(x));
        let mut scenario_trial = None;
        let evaluation = match self {
            Self::Scenarios(scenarios) => {
                if !domain_valid {
                    record.invalid += 1;
                    return Ok(None);
                }
                let trial = scenarios
                    .evaluate_until(&candidate.values, || start_expired(record.start, options))?
                    .ok_or_else(|| {
                        GAError::Evaluation(
                            "physical budget changed before a candidate evaluation".into(),
                        )
                    })?;
                record.physical_budget_exhausted = !scenarios.has_budget();
                if trial.actual_calls == 0 {
                    // The adapter rechecks the deadline before its first
                    // physical call. Release the reserved objective attempt
                    // if no evaluation started, so admission stays truthful.
                    record.evaluations -= 1;
                    return Ok(Some(trial));
                }
                let fitness = trial.fitness;
                scenario_trial = Some(trial);
                fitness
            }
            Self::Callback { callback, counter } => {
                let before = counter.as_ref().map(|counter| (counter.read)());
                let response = callback(&candidate.values);
                record.last_callback_error = response.is_err();
                let fitness = response.ok();
                if let Some((before, counter)) = before.zip(counter.as_mut()) {
                    if (counter.read)().checked_sub(before) != Some(1) {
                        counter.failed = true;
                        return Err(GAError::Evaluation(
                            "objective must account for exactly one physical call".into(),
                        ));
                    }
                    record.verified_callback_calls += 1;
                }
                fitness
            }
            Self::SharedCallback { callback } => {
                let response = callback(&candidate.values);
                record.last_callback_error = response.is_err();
                response.ok()
            }
        };
        record_response(
            evaluation,
            scenario_trial.as_ref(),
            candidate,
            record,
            options,
            request,
            preserve,
            domain_valid,
        )?;
        Ok(scenario_trial)
    }
}

/// Apply a cache hit to `candidate`/`record`, exactly as the sequential
/// evaluator does; shared with the parallel batch path so both flows produce
/// identical state.
fn apply_cache_hit(
    candidate: &mut Candidate,
    record: &mut Tracker,
    objective: f64,
    violation: f64,
    preserve: bool,
    break_infeasible_ties: bool,
) {
    record.cached += 1;
    candidate.objective = objective;
    candidate.violation = violation;
    candidate.valid = true;
    candidate.evaluation_complete = true;
    if preserve {
        record.observe(candidate, break_infeasible_ties);
    }
}

/// A fitness kind that does not match [`Options::constraint_handling`] is a
/// configuration error, not an invalid evaluation: with `None` the objective
/// must return [`Fitness::Scalar`], with `Some(method)` it must return
/// [`Fitness::Constrained`]. Returns the error message when the pair
/// `handling`/`fitness` is inconsistent.
fn fitness_kind_mismatch(handling: Option<ConstraintMethod>, fitness: &Fitness) -> Option<String> {
    match (handling, fitness) {
        (None, Fitness::Constrained { .. }) => Some(
            "the objective returned Fitness::Constrained but Options::constraint_handling is None; \
             either set options.constraint_handling to Some(..) (GA::constrained sets \
             Some(ConstraintMethod::FeasibilityRules)) or return Fitness::Scalar from the objective \
             (as GA::new does); the offending call was charged to max_evaluations and the run aborted"
                .into(),
        ),
        (Some(method), Fitness::Scalar(_)) => Some(format!(
            "the objective returned Fitness::Scalar but Options::constraint_handling is Some({method:?}); \
             either set options.constraint_handling = None for a scalar objective (as GA::new leaves it) \
             or return Fitness::Constrained {{ objective, violation }} from the objective (as \
             GA::constrained does); the offending call was charged to max_evaluations and the run aborted"
        )),
        _ => None,
    }
}

/// Record a callback response on `candidate`/`record` exactly as the
/// sequential evaluator does after the physical call: parse validity, count
/// valid/invalid, update the cache, and observe the incumbent. Shared with
/// the parallel batch path so both flows produce identical state.
///
/// A fitness kind that mismatches [`Options::constraint_handling`] is a
/// configuration error: the call stays charged (it was counted before the
/// callback ran) and `Err(GAError::Configuration)` propagates, so no further
/// objective call is made after it.
#[allow(clippy::too_many_arguments)]
fn record_response(
    evaluation: Option<Fitness>,
    scenario_trial: Option<&ScenarioAssessment>,
    candidate: &mut Candidate,
    record: &mut Tracker,
    options: &Options,
    request: Option<Vec<u64>>,
    preserve: bool,
    domain_valid: bool,
) -> Result<(), GAError> {
    if let Some(fitness) = evaluation.as_ref() {
        if let Some(message) = fitness_kind_mismatch(options.constraint_handling, fitness) {
            return Err(GAError::Configuration(message));
        }
    }
    let parsed = match evaluation {
        Some(fitness) => {
            let (objective, violation) = fitness.pair();
            (objective.is_finite()
                && violation.is_finite()
                && violation >= 0.0
                && (options.constraint_handling.is_none()
                    || (objective.abs() <= 1e150
                        && (violation <= 1e150 || scenario_trial.is_some())))
                && domain_valid)
                .then_some((objective, violation))
        }
        None => None,
    };
    match parsed {
        None => {
            record.invalid += 1;
            if let Some(fitness) = scenario_trial.and_then(|s| s.ranking_surrogate) {
                // A measured violation can guide search. The surrogate
                // is never stored as a verified objective or incumbent.
                let (objective, violation) = fitness.pair();
                candidate.valid = true;
                candidate.objective = objective;
                candidate.violation = violation;
            }
        }
        Some((objective, violation)) => {
            record.valid += 1;
            candidate.valid = true;
            candidate.objective = objective;
            candidate.violation = violation;
            candidate.evaluation_complete = true;
            if let Some(request) = request {
                record.cache.insert(request, (objective, violation));
            }
            if preserve {
                record.observe(candidate, options.reliability_mode);
            }
        }
    }
    Ok(())
}

/// Outcome of one slot of a parallel batch evaluation.
enum BatchSlot {
    /// The call was refused before the callback (deadline expired); not charged.
    Refused,
    /// The callback returned this response.
    Done(Result<Fitness, String>),
    /// The callback panicked; payload captured (only with `catch_objective_panics`).
    Panic(Box<dyn std::any::Any + Send>),
}

/// How one collected batch entry is evaluated.
enum PendingKind {
    /// Served from `record.cache` at apply time (hit already present at collection).
    Cached,
    /// Charged upfront and dispatched to a worker thread.
    Dispatch,
    /// Duplicate of an earlier `Dispatch` entry of the same batch (same cache key):
    /// charged upfront pessimistically, resolved at apply time (cache hit → refund,
    /// cache miss → called inline on the calling thread).
    Dup,
}

/// One candidate collected for a parallel batch evaluation.
struct PendingEval {
    candidate: Candidate,
    request: Option<Vec<u64>>,
    kind: PendingKind,
    /// Set at apply time when the slot was refused (deadline) and its charge refunded.
    refused: bool,
    /// Unique key for `ensure_unique_individuals` (immigrants), empty when disabled.
    unique: Vec<u64>,
}

/// Whether `pending` holds an in-batch duplicate whose upfront charge is only
/// provisional (refunded at apply time when it turns out to be a cache hit).
fn has_provisional_duplicates(pending: &[PendingEval]) -> bool {
    pending.iter().any(|p| matches!(p.kind, PendingKind::Dup))
}

/// Classify one collected batch entry and charge it upfront exactly when the
/// sequential flow would charge it: pre-existing cache hits are free, every
/// other entry is charged (in-batch duplicates pessimistically — a duplicate
/// that turns out to be a cache hit at apply time is refunded there).
fn classify_pending(
    request: &Option<Vec<u64>>,
    record: &mut Tracker,
    dispatched: &mut HashSet<Vec<u64>>,
) -> PendingKind {
    match request {
        Some(req) if record.cache.contains_key(req) => PendingKind::Cached,
        Some(req) => {
            record.evaluations += 1;
            if dispatched.insert(req.clone()) {
                PendingKind::Dispatch
            } else {
                PendingKind::Dup
            }
        }
        None => {
            record.evaluations += 1;
            PendingKind::Dispatch
        }
    }
}

impl ObjectiveSource<'_> {
    /// Call the shared callback on each of `values` in parallel over at most
    /// `threads` scoped threads. Each thread gets a contiguous slice of the
    /// indices and writes into its own slots, so the result order is fixed and
    /// no shared mutable state is touched. Nothing is charged here (the caller
    /// charges upfront). A worker panic is always caught into its slot (the
    /// scope then never panics itself): with the panic opt-in `run_batch`
    /// converts it into [`GAError::ObjectivePanic`], without the opt-in it
    /// re-panics on the calling thread with the original payload via
    /// `resume_unwind`, so the panic propagates out of `execute` exactly as in
    /// the sequential flow — nothing hangs and no panic is lost.
    fn evaluate_shared_batch(
        &self,
        values: &[&[f64]],
        threads: usize,
        start: Instant,
        timeout: Option<std::time::Duration>,
    ) -> Vec<BatchSlot> {
        let callback = match self {
            Self::SharedCallback { callback } => &**callback,
            _ => unreachable!("batch evaluation requires a shared callback"),
        };
        let n = values.len();
        if n == 0 {
            return Vec::new();
        }
        let mut slots: Vec<Option<BatchSlot>> = (0..n).map(|_| None).collect();
        let workers = threads.min(n);
        std::thread::scope(|scope| {
            let mut rest = slots.as_mut_slice();
            let mut base = 0usize;
            for w in 0..workers {
                let len = n / workers + usize::from(w < n % workers);
                let (chunk, tail) = rest.split_at_mut(len);
                rest = tail;
                scope.spawn(move || {
                    for (j, slot) in chunk.iter_mut().enumerate() {
                        let values = values[base + j];
                        *slot = Some(if timeout.is_some_and(|limit| start.elapsed() >= limit) {
                            BatchSlot::Refused
                        } else {
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                callback(values)
                            })) {
                                Ok(response) => BatchSlot::Done(response),
                                Err(payload) => BatchSlot::Panic(payload),
                            }
                        });
                    }
                });
                base += len;
            }
        });
        slots
            .into_iter()
            .map(|slot| slot.expect("every batch slot is filled"))
            .collect()
    }

    /// Evaluate and apply one collected batch in index order. `Dispatch`
    /// entries were charged upfront at collection and are evaluated by
    /// [`ObjectiveSource::evaluate_shared_batch`]; `Cached`/`Dup` entries are
    /// resolved here from the cache (or inline, for a duplicate cache miss).
    /// Charges are refunded for refused slots and duplicate cache hits, so the
    /// accounting is exactly the sequential one and `max_evaluations` is never
    /// exceeded (the batch was already cut to the remaining budget at
    /// collection). With `catch_objective_panics`, the first panicking slot in
    /// index order aborts with [`GAError::ObjectivePanic`]; its `evaluations`
    /// field then counts the whole batch, because every batch call is charged
    /// before the threads start (the only documented difference from the
    /// sequential flow, which stops charging at the panicking call). Without
    /// the opt-in, the first panicking slot re-panics with its original payload
    /// (`resume_unwind`), exactly like the sequential call would.
    /// Returns whether at least one entry was dispatched to a worker thread
    /// (the caller reports that in [`RunResult::evaluation_threads_used`]).
    #[allow(clippy::too_many_arguments)]
    fn run_batch(
        &self,
        pending: &mut [PendingEval],
        record: &mut Tracker,
        options: &Options,
        vars: &[Variable],
        threads: usize,
        start: Instant,
        preserve: bool,
    ) -> Result<bool, GAError> {
        let dispatch: Vec<usize> = pending
            .iter()
            .enumerate()
            .filter(|(_, p)| matches!(p.kind, PendingKind::Dispatch))
            .map(|(i, _)| i)
            .collect();
        let any_dispatched = !dispatch.is_empty();
        let values: Vec<&[f64]> = dispatch
            .iter()
            .map(|&i| pending[i].candidate.values.as_slice())
            .collect();
        let mut slots = self.evaluate_shared_batch(&values, threads, start, options.timeout);
        let mut next_slot = 0usize;
        for p in pending.iter_mut() {
            let domain_valid = p.candidate.values.len() == vars.len()
                && p.candidate
                    .values
                    .iter()
                    .zip(vars)
                    .all(|(&x, var)| var.contains(x));
            match p.kind {
                PendingKind::Cached => {
                    let request = p.request.as_ref().expect("cached entry has a key");
                    let &(objective, violation) =
                        record.cache.get(request).expect("cached entry present");
                    apply_cache_hit(
                        &mut p.candidate,
                        record,
                        objective,
                        violation,
                        preserve,
                        options.reliability_mode,
                    );
                }
                PendingKind::Dispatch => {
                    let slot = std::mem::replace(&mut slots[next_slot], BatchSlot::Refused);
                    next_slot += 1;
                    match slot {
                        BatchSlot::Refused => {
                            record.evaluations -= 1;
                            p.refused = true;
                        }
                        BatchSlot::Done(response) => {
                            record.last_callback_error = response.is_err();
                            record_response(
                                response.ok(),
                                None,
                                &mut p.candidate,
                                record,
                                options,
                                p.request.clone(),
                                preserve,
                                domain_valid,
                            )?;
                        }
                        BatchSlot::Panic(payload) => {
                            if options.catch_objective_panics {
                                return Err(GAError::ObjectivePanic {
                                    message: panic_message(payload),
                                    evaluations: record.evaluations,
                                });
                            }
                            // No opt-in: propagate the original payload, exactly
                            // as the sequential call would.
                            std::panic::resume_unwind(payload);
                        }
                    }
                }
                PendingKind::Dup => {
                    let request = p.request.clone().expect("duplicate entry has a key");
                    if let Some(&(objective, violation)) = record.cache.get(&request) {
                        // The earlier identical entry was valid and cached, so the
                        // sequential flow would serve this one from the cache:
                        // refund the pessimistic upfront charge.
                        record.evaluations -= 1;
                        apply_cache_hit(
                            &mut p.candidate,
                            record,
                            objective,
                            violation,
                            preserve,
                            options.reliability_mode,
                        );
                    } else if start_expired(start, options) {
                        record.evaluations -= 1;
                        p.refused = true;
                    } else {
                        // Cache miss (the earlier identical entry was invalid):
                        // the sequential flow would call the objective, so keep
                        // the upfront charge and call it here on the calling thread.
                        let callback = match self {
                            Self::SharedCallback { callback } => &**callback,
                            _ => unreachable!("batch evaluation requires a shared callback"),
                        };
                        let outcome = if options.catch_objective_panics {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                callback(&p.candidate.values)
                            }))
                            .map_err(|payload| (panic_message(payload), record.evaluations))
                        } else {
                            Ok(callback(&p.candidate.values))
                        };
                        match outcome {
                            Ok(response) => {
                                record.last_callback_error = response.is_err();
                                record_response(
                                    response.ok(),
                                    None,
                                    &mut p.candidate,
                                    record,
                                    options,
                                    Some(request),
                                    preserve,
                                    domain_valid,
                                )?;
                            }
                            Err((message, evaluations)) => {
                                return Err(GAError::ObjectivePanic {
                                    message,
                                    evaluations,
                                });
                            }
                        }
                    }
                }
            }
        }
        Ok(any_dispatched)
    }
}

#[allow(clippy::too_many_arguments)]
fn mutate_offspring(
    child: &mut Offspring,
    mutation: &MutationContext<'_>,
    repair_limit: Option<usize>,
    linkage: Option<&mut Linkage>,
    mut hooks: Option<&mut (dyn GeneticHooks + '_)>,
    mut credit: Option<&mut CreditBook>,
    coordinates: Option<&mut LearnedCoordinates>,
    rng: &mut Rng,
) -> Result<(), GAError> {
    let custom_pipeline = hooks.is_some();
    let before = linkage.as_ref().map(|_| child.values.clone());
    let handled = hooks
        .as_mut()
        .is_some_and(|hook| hook.mutate(&mut child.values, mutation.vars, mutation.columns, rng));
    if handled {
        child.step = None;
    } else if let (Some(state), Some(genes)) = (coordinates, child.genes.as_ref()) {
        // A child it already made is made again, not mutated on top of it.
        if child.step.is_some() || rng.bool(mutation.options.learned_coordinates_probability) {
            let (values, step) = state.propose(genes, mutation.vars, rng);
            child.values = values;
            child.step = Some(step);
            child.adapted.clear();
            if let Some(book) = credit {
                book.record_reward(&child.trace, None);
            }
            child.withhold_credit = true;
            child.trace.clear();
            if custom_pipeline {
                validate_operator_genome(&child.values, mutation.vars)?;
            }
            return Ok(());
        }
    }
    // marks left by a child that was dropped
    if let Some(steps) = mutation.adaptive {
        steps.take();
    }
    let custom = if handled {
        true
    } else {
        mutation.mutate(
            &mut child.values,
            repair_limit,
            rng,
            if child.withhold_credit {
                None
            } else {
                credit.as_deref_mut()
            },
            &mut child.trace,
            hooks,
        )?
    };
    if let Some(steps) = mutation.adaptive {
        child.adapted.extend(steps.take());
    }
    if custom {
        if let Some(book) = credit {
            book.record_reward(&child.trace, None);
        }
        child.withhold_credit = true;
        child.trace.clear();
    }
    if custom_pipeline {
        validate_operator_genome(&child.values, mutation.vars)?;
    }
    if let (Some(model), Some(original)) = (linkage, before) {
        model.apply(&mut child.values, &original, mutation.vars, rng);
    }
    Ok(())
}

fn start_expired(start: Instant, options: &Options) -> bool {
    options
        .timeout
        .is_some_and(|limit| start.elapsed() >= limit)
}

/// Extract the message from a caught panic payload (`&str`/`String` payloads are
/// extracted, as in `portfolio::panic_message`); any other payload gets a
/// generic text.
fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else {
        "objective panicked".to_string()
    }
}

fn key(values: &[f64]) -> Vec<u64> {
    values.iter().map(|x| x.to_bits()).collect()
}
fn checked_genome(
    custom: Option<Vec<f64>>,
    vars: &[Variable],
    rng: &mut Rng,
) -> Result<Vec<f64>, GAError> {
    match custom {
        Some(values) => {
            validate_operator_genome(&values, vars)?;
            Ok(values)
        }
        None => Ok(vars.iter().map(|var| operators::sample(var, rng)).collect()),
    }
}

/// Extends the smallest and the largest value of every variable over `candidates`.
fn widen_spans(spans: &mut [(f64, f64)], candidates: &[Candidate]) {
    for candidate in candidates {
        for (span, &value) in spans.iter_mut().zip(&candidate.values) {
            span.0 = span.0.min(value);
            span.1 = span.1.max(value);
        }
    }
}

fn unique_key(values: &[f64]) -> Vec<u64> {
    values
        .iter()
        .map(|&value| if value == 0.0 { 0 } else { value.to_bits() })
        .collect()
}

/// Objective and aggregate violation of repeated measurements of one point.
fn combine_repeats(objectives: &[f64], violations: &[f64], median: bool) -> (f64, f64) {
    if median {
        (finite_median(objectives), finite_median(violations))
    } else {
        (finite_mean(objectives), mean_violation(violations))
    }
}

fn preserve_incumbent(population: &mut [Candidate], best: Option<&Candidate>) -> bool {
    let Some(best) = best else { return false };
    if let Some(candidate) = population.iter_mut().find(|c| {
        c.valid
            && c.objective == best.objective
            && c.violation == best.violation
            && c.values
                .iter()
                .map(|x| x.to_bits())
                .eq(best.values.iter().map(|x| x.to_bits()))
    }) {
        candidate.immigrant = false;
        return false;
    }
    let Some(last) = population.last_mut() else {
        return false;
    };
    *last = best.clone();
    last.immigrant = false;
    true
}

fn retain_survivors(
    population: &mut Vec<Candidate>,
    ranker: &mut Ranker,
    options: &Options,
    best: Option<&Candidate>,
    hooks: &mut Option<Box<dyn GeneticHooks + '_>>,
) -> Result<(), GAError> {
    prepare(population, ranker, hooks.as_deref_mut())?;
    population.truncate(options.keep_count());
    if options.reliability_mode && preserve_incumbent(population, best) {
        prepare(population, ranker, hooks.as_deref_mut())?;
    }
    ranker.remember_survivor(population.first());
    Ok(())
}

fn prepare(
    population: &mut [Candidate],
    ranker: &Ranker,
    mut hooks: Option<&mut (dyn GeneticHooks + '_)>,
) -> Result<(), GAError> {
    let mut custom_order = false;
    for c in population.iter_mut() {
        c.score = ranker.score(c);
        c.selection_key = c.score;
        if c.valid {
            if let Some(key) = hooks
                .as_mut()
                .and_then(|h| h.ranking_key(CandidateView::from(&*c)))
            {
                if !key.is_finite() {
                    return Err(GAError::Configuration(
                        "custom ranking key must be finite".into(),
                    ));
                }
                c.selection_key = key;
                custom_order = true;
            }
        }
    }
    if custom_order {
        population.sort_by(|a, b| {
            b.valid
                .cmp(&a.valid)
                .then_with(|| numeric_cmp(a.selection_key, b.selection_key))
        });
    } else {
        population.sort_by(|a, b| ranker.compare(a, b));
    }
    Ok(())
}
fn mean_best(population: &[Candidate], keep: usize) -> f64 {
    let scores = population
        .iter()
        .take(keep)
        .filter(|c| c.valid)
        .map(|c| c.score);
    let (sum, count) = scores
        .clone()
        .fold((0.0, 0), |(sum, count), score| (sum + score, count + 1));
    if count == 0 {
        f64::INFINITY
    } else if sum.is_finite() {
        sum / f64::from(count)
    } else {
        let scale = scores.clone().map(f64::abs).fold(0.0, f64::max);
        let scaled_mean = scores.map(|x| x / scale).sum::<f64>() / f64::from(count);
        scaled_mean.clamp(-1.0, 1.0) * scale
    }
}
#[derive(Default)]
struct GenerationStats {
    generations: usize,
    history: Vec<f64>,
    evaluations_history: Vec<usize>,
    restarts: usize,
    refreshes: usize,
    immigration_events: usize,
    duplicate_fallbacks: usize,
    invalid_population_resamples: usize,
    initial_population: Option<Vec<Vec<f64>>>,
}

struct Tracker {
    max_evaluations: Option<usize>,
    start: Instant,
    physical_budget_exhausted: bool,
    counter_origin: Option<usize>,
    verified_callback_calls: usize,
    last_callback_error: bool,
    evaluations: usize,
    valid: usize,
    invalid: usize,
    cached: usize,
    cache: HashMap<Vec<u64>, (f64, f64)>,
    warnings: Vec<RunWarning>,
    best: Option<Candidate>,
    /// A repeated elite measurement differed from the first one of its point.
    repeat_differed: bool,
}
impl Tracker {
    fn new(limit: Option<usize>, start: Instant) -> Self {
        Self {
            max_evaluations: limit,
            start,
            physical_budget_exhausted: false,
            counter_origin: None,
            verified_callback_calls: 0,
            last_callback_error: false,
            evaluations: 0,
            valid: 0,
            invalid: 0,
            cached: 0,
            cache: HashMap::new(),
            warnings: Vec::new(),
            best: None,
            repeat_differed: false,
        }
    }
    fn at_budget(&self) -> bool {
        self.physical_budget_exhausted || self.remaining() == 0
    }

    fn remaining(&self) -> usize {
        self.max_evaluations
            .unwrap_or(usize::MAX)
            .saturating_sub(self.evaluations)
    }

    fn observe(&mut self, c: &Candidate, break_infeasible_ties: bool) {
        if !c.valid || !c.evaluation_complete {
            return;
        }
        let better = match &self.best {
            None => true,
            Some(prev) => match (c.feasible(), prev.feasible()) {
                (true, false) => true,
                (false, true) => false,
                (true, true) => c.objective < prev.objective,
                (false, false) => {
                    c.violation < prev.violation
                        || (break_infeasible_ties
                            && c.violation == prev.violation
                            && c.objective < prev.objective)
                }
            },
        };
        if better {
            self.best = Some(c.clone());
        }
    }
    fn accepted(&self, target: Option<f64>) -> bool {
        target.is_some_and(|t| {
            self.best
                .as_ref()
                .is_some_and(|c| c.feasible() && c.objective <= t)
        })
    }
    /// `best_override` replaces the tracked best in the returned result (the winner
    /// of the opt-in final re-evaluation); `None` keeps the tracked best.
    fn finish(
        &self,
        reason: Termination,
        population: &[Candidate],
        stats: GenerationStats,
        options: &Options,
        best_override: Option<&Candidate>,
    ) -> RunResult {
        let best = best_override.or(self.best.as_ref());
        let accepted = options
            .acceptable_cost
            .is_some_and(|t| best.is_some_and(|c| c.feasible() && c.objective <= t));
        let feasible = best.is_some_and(Candidate::feasible);
        let solution_status = match (best, feasible, accepted) {
            (None, _, _) => SolutionStatus::NoValidEvaluation,
            (Some(_), _, true) => SolutionStatus::Acceptable,
            (Some(_), true, false) => SolutionStatus::Feasible,
            _ => SolutionStatus::Infeasible,
        };
        let mut warnings = self.warnings.clone();
        if reason == Termination::Timeout {
            warnings.push(RunWarning::Timeout);
        }
        RunResult {
            warnings,
            result_values: best.map(|c| c.values.clone()).unwrap_or_default(),
            min_cost: if options.reliability_mode && options.constraint_handling.is_none() {
                best.map(|c| c.objective)
            } else if let Some(c) = best_override {
                Some(c.score)
            } else {
                population.iter().find(|c| c.valid).map(|c| c.score)
            },
            success: best.is_some(),
            initial_population: stats.initial_population,
            invalid_population_resamples: stats.invalid_population_resamples,
            best_objective: best.map(|c| c.objective),
            best_violation: best.map(|c| c.violation),
            feasible,
            acceptable: accepted,
            solution_status,
            termination_reason: reason,
            number_of_iterations: stats.generations,
            min_cost_per_generation: stats.history,
            operator_credit_summary: None,
            paired_baseline_evaluations: 0,
            paired_incomplete_trials: 0,
            physical_operator_credit: None,
            scenario_summary: None,
            verified_callback_calls: self.counter_origin.map(|_| self.verified_callback_calls),
            physical_evaluations: self.counter_origin.map(|_| self.verified_callback_calls),
            objective_evaluations: self.evaluations,
            valid_objective_evaluations: self.valid,
            invalid_objective_evaluations: self.invalid,
            cached_objective_requests: self.cached,
            reliability_restarts: stats.restarts,
            stagnation_refreshes: stats.refreshes,
            discrete_search_applied: false,
            discrete_space_size: None,
            discrete_points_checked: None,
            discrete_space_exhausted: None,
            discrete_absence_certified: None,
            immigration_events: stats.immigration_events,
            duplicate_fallbacks: stats.duplicate_fallbacks,
            seed: options.seed,
            number_of_evaluations: self.evaluations,
            number_of_evaluations_per_generation: stats.evaluations_history,
            final_reevaluation: None,
            evaluation_threads_used: 1,
            evaluation_threads_fallback: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_fixed_budget() {
        let mut ga = GA::new(|v| v[0] * v[0]);
        ga.add(-1.0, 1.0, None).unwrap();
        ga.options.max_evaluations = Some(7);
        let x = ga.execute().unwrap();
        assert_eq!(x.objective_evaluations, 7);
        assert_eq!(x.valid_objective_evaluations, 7);
        assert!(x.best_objective.is_some());
    }
    #[test]
    fn test_never_exceed_budget_on_error() {
        let mut ga = GA::try_new(|_| Err("simulated failure".to_owned()));
        ga.add(-1.0, 1.0, None).unwrap();
        ga.options.reliability_mode = true;
        ga.options.max_evaluations = Some(9);
        ga.options.acceptable_cost = Some(0.0);
        let x = ga.execute().unwrap();
        assert!(x.objective_evaluations <= 9);
        assert_eq!(x.valid_objective_evaluations, 0);
        assert_eq!(x.solution_status, SolutionStatus::NoValidEvaluation);
    }

    // --- upstream ef23cc7 sync: evaluation budget (max_evaluations) ---------

    fn sphere(xs: &[f64]) -> f64 {
        xs.iter().map(|x| x * x).sum()
    }
    fn rosen(xs: &[f64]) -> f64 {
        xs.windows(2)
            .map(|w| 100.0 * (w[1] - w[0] * w[0]).powi(2) + (1.0 - w[0]).powi(2))
            .sum()
    }
    fn ackley(xs: &[f64]) -> f64 {
        let n = xs.len() as f64;
        let s1: f64 = xs.iter().map(|x| x * x).sum();
        let s2: f64 = xs.iter().map(|x| x.cos()).sum();
        -20.0 * (-0.2 * s1 / n).exp() - (s2 / n).exp() + 20.0 + std::f64::consts::E
    }

    /// Deterministic hash of the objective call sequence plus the key result
    /// fields, so any change to the default flow breaks this test.
    fn task_hash(objective: fn(&[f64]) -> f64, configure: impl FnOnce(&mut GA)) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::Hasher;
        let mut hasher = DefaultHasher::new();
        let mut calls = 0usize;
        let result = {
            let obj = |xs: &[f64]| -> f64 {
                calls += 1;
                for &x in xs {
                    hasher.write_u64(x.to_bits());
                }
                let y = objective(xs);
                hasher.write_u64(y.to_bits());
                y
            };
            let mut ga = GA::new(obj);
            configure(&mut ga);
            ga.execute().expect("task must succeed")
        };
        hasher.write_u64(calls as u64);
        if let Some(c) = result.min_cost {
            hasher.write_u64(c.to_bits());
        }
        if let Some(c) = result.best_objective {
            hasher.write_u64(c.to_bits());
        }
        hasher.write_u64(result.number_of_iterations as u64);
        hasher.write_u64(result.objective_evaluations as u64);
        hasher.write_u64(result.valid_objective_evaluations as u64);
        hasher.write_u64(result.invalid_objective_evaluations as u64);
        hasher.write_u64(result.termination_reason as u64);
        hasher.write_u64(result.warnings.len() as u64);
        for v in &result.result_values {
            hasher.write_u64(v.to_bits());
        }
        hasher.finish()
    }

    #[test]
    // The expected hashes were recorded with glibc's libm (Linux). macOS and Windows libm can
    // differ from glibc in the last bit of ln/cos/exp, so the bit-level trace is only a
    // contract on Linux (CI ubuntu-latest).
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "bit-level trace hashes are recorded with glibc libm"
    )]
    fn test_default_flow_call_sequence_bit_identical() {
        // Hashes captured on commit 4d0f1c5 BEFORE the
        // upstream ef23cc7 sync (same probe program, run pre/post change):
        // the default flow must stay bit-identical.
        let a = task_hash(sphere, |ga| {
            for _ in 0..5 {
                ga.add(-5.0, 5.0, None).unwrap();
            }
            ga.options.exit_criterion = ExitCriterion::Generations;
            ga.options.number_of_generations = Some(50);
            ga.options.seed = 7;
        });
        assert_eq!(a, 3763952045345858167);
        // restart-loop-like remainder budget < population_size.
        let b = task_hash(rosen, |ga| {
            for _ in 0..3 {
                ga.add(-2.0, 2.0, None).unwrap();
            }
            ga.options.population_size = 16;
            ga.options.exit_criterion = ExitCriterion::Generations;
            ga.options.number_of_generations = Some(1_000_000 - 1);
            ga.options.max_evaluations = Some(10);
            ga.options.seed = 11;
        });
        assert_eq!(b, 2804030198960504283);
        let c = task_hash(ackley, |ga| {
            for _ in 0..2 {
                ga.add(-4.0, 4.0, None).unwrap();
            }
            ga.options.population_size = 8;
            ga.options.exit_criterion = ExitCriterion::Generations;
            ga.options.number_of_generations = Some(10);
            ga.options.max_evaluations = Some(200);
            ga.options.cache_evaluations = true;
            ga.options.seed = 3;
        });
        assert_eq!(c, 13771077390083194413);
        let d = task_hash(sphere, |ga| {
            for _ in 0..2 {
                ga.add(-3.0, 3.0, None).unwrap();
            }
            ga.options.population_size = 8;
            ga.options.reliability_mode = true;
            ga.options.acceptable_cost = Some(0.5);
            ga.options.max_evaluations = Some(150);
            ga.options.seed = 99;
        });
        assert_eq!(d, 16061518951773252790);
    }

    #[test]
    fn test_evaluations_criterion_consumes_exact_budget() {
        for upstream_semantics in [false, true] {
            let mut ga = GA::new(|v| v[0] * v[0] + v[1] * v[1]);
            ga.add(-5.0, 5.0, None).unwrap();
            ga.add(-5.0, 5.0, None).unwrap();
            ga.options.population_size = 8;
            ga.options.exit_criterion = ExitCriterion::Evaluations;
            ga.options.number_of_generations = None;
            ga.options.max_evaluations = Some(100);
            ga.options.upstream_budget_semantics = upstream_semantics;
            ga.options.seed = 5;
            let r = ga.execute().unwrap();
            assert_eq!(r.termination_reason, Termination::EvaluationBudget);
            assert_eq!(
                r.number_of_evaluations, 100,
                "upstream={upstream_semantics}"
            );
            assert_eq!(r.objective_evaluations, 100);
            let per_gen = &r.number_of_evaluations_per_generation;
            assert_eq!(per_gen.len(), r.min_cost_per_generation.len());
            assert_eq!(per_gen.last(), Some(&100));
            assert!(per_gen.iter().all(|&n| n <= 100));
            assert!(per_gen.windows(2).all(|w| w[0] <= w[1]));
        }
    }

    #[test]
    fn test_evaluations_criterion_requires_budget() {
        let mut ga = GA::new(|v| v[0] * v[0]);
        ga.add(-1.0, 1.0, None).unwrap();
        ga.options.exit_criterion = ExitCriterion::Evaluations;
        let err = ga.execute().unwrap_err();
        assert!(matches!(err, GAError::Configuration(_)));
        assert!(err.to_string().contains("max_evaluations"));
        // Some(0) stays rejected by the existing budget validation.
        ga.options.max_evaluations = Some(0);
        assert!(ga.execute().is_err());
    }

    #[test]
    fn test_evaluations_criterion_respects_generation_limit() {
        // Upstream: with exit_check="evaluations" a finite number_of_generations
        // remains an additional upper limit.
        let mut ga = GA::new(|v| v[0] * v[0]);
        ga.add(-1.0, 1.0, None).unwrap();
        ga.options.population_size = 4;
        ga.options.exit_criterion = ExitCriterion::Evaluations;
        ga.options.number_of_generations = Some(3);
        ga.options.max_evaluations = Some(10_000);
        ga.options.seed = 31;
        let r = ga.execute().unwrap();
        assert_eq!(r.termination_reason, Termination::GenerationLimit);
        assert!(r.number_of_evaluations < 10_000);
    }

    #[test]
    fn test_upstream_budget_semantics_rejects_budget_below_population() {
        let mut ga = GA::new(|v| v[0] * v[0]);
        ga.add(-1.0, 1.0, None).unwrap();
        ga.options.population_size = 64;
        ga.options.max_evaluations = Some(10);
        // Default native behavior stays permissive: restart loops pass a
        // remaining budget that can be < population_size.
        assert!(ga.execute().is_ok());
        ga.options.upstream_budget_semantics = true;
        let err = ga.execute().unwrap_err();
        assert!(matches!(err, GAError::Configuration(_)));
        assert!(err.to_string().contains("population size"));
    }

    #[test]
    fn test_upstream_budget_semantics_skips_probe_calls() {
        use std::cell::RefCell;
        use std::rc::Rc;
        let inputs = Rc::new(RefCell::new(Vec::new()));
        let make = |upstream: bool| {
            let inputs = Rc::clone(&inputs);
            let mut ga = GA::new(move |v: &[f64]| {
                inputs.borrow_mut().push(v.to_vec());
                v[0] * v[0] + v[1] * v[1]
            });
            ga.add(-5.0, 5.0, None).unwrap();
            ga.add(-5.0, 5.0, None).unwrap();
            ga.options.population_size = 8;
            ga.options.exit_criterion = ExitCriterion::Evaluations;
            ga.options.max_evaluations = Some(40);
            ga.options.upstream_budget_semantics = upstream;
            ga.options.seed = 17;
            ga.execute().unwrap()
        };
        inputs.borrow_mut().clear();
        let r_default = make(false);
        let default_first = inputs.borrow()[..2].to_vec();
        inputs.borrow_mut().clear();
        let r_upstream = make(true);
        let upstream_first = inputs.borrow()[..2].to_vec();
        // Default: the two legacy boundary probes run first and are charged to the budget.
        assert_eq!(default_first, vec![vec![-5.0, -5.0], vec![5.0, 5.0]]);
        assert_eq!(r_default.number_of_evaluations, 40);
        // Upstream semantics: with a budget set, the probe calls are skipped.
        assert_ne!(upstream_first, vec![vec![-5.0, -5.0], vec![5.0, 5.0]]);
        assert_eq!(r_upstream.number_of_evaluations, 40);
    }

    #[test]
    fn test_evaluation_counters_aligned_with_history() {
        let mut ga = GA::new(|v| v.iter().map(|x| x * x).sum::<f64>());
        ga.add(-5.0, 5.0, None).unwrap();
        ga.add(-5.0, 5.0, None).unwrap();
        ga.options.population_size = 8;
        ga.options.exit_criterion = ExitCriterion::Generations;
        ga.options.number_of_generations = Some(5);
        ga.options.seed = 23;
        let r = ga.execute().unwrap();
        assert_eq!(r.number_of_evaluations, r.objective_evaluations);
        assert_eq!(
            r.number_of_evaluations_per_generation.len(),
            r.min_cost_per_generation.len()
        );
        assert!(r.number_of_evaluations_per_generation.len() >= 2);
        // Two boundary probes plus the initial population precede the first entry.
        assert_eq!(r.number_of_evaluations_per_generation[0], 2 + 8);
        assert_eq!(
            *r.number_of_evaluations_per_generation.last().unwrap(),
            r.number_of_evaluations
        );
        assert!(r
            .number_of_evaluations_per_generation
            .windows(2)
            .all(|w| w[0] <= w[1]));
    }

    // --- opt-in final re-evaluation (Options::final_reevaluation) ------------

    fn reeval_cfg() -> FinalReevaluation {
        FinalReevaluation {
            reserve_fraction: 0.25,
            top_k: 4,
            samples: FinalReevaluationSamples::SplitReserve,
        }
    }

    #[test]
    fn repeated_elite_measurements_are_combined_and_failures_ignored() {
        for median in [false, true] {
            // Two candidates; the second repeated call of the first one fails.
            let script = [1.0, 2.0, f64::NAN, 3.0, -900.0, 4.0];
            let mut next = 0usize;
            let mut source = ObjectiveSource::Callback {
                callback: Box::new(move |_: &[f64]| {
                    next += 1;
                    Ok(Fitness::Scalar(script[next - 1]))
                }),
                counter: None,
            };
            let options = Options {
                elite_reevaluation: 2,
                median_of_repeats: median,
                ..Options::default()
            };
            let vars = [Variable::new(0.0, 1.0, None).unwrap()];
            let mut record = Tracker::new(Some(5), Instant::now());
            let mut population: Vec<Candidate> = [(0.25, 5.0), (0.75, 7.0), (0.5, 9.0)]
                .iter()
                .map(|&(x, objective)| {
                    let mut c = Candidate::new(vec![x]);
                    c.objective = objective;
                    c.violation = 0.0;
                    c.valid = true;
                    c.evaluation_complete = true;
                    c
                })
                .collect();
            for _ in 0..3 {
                source
                    .reevaluate_elites(&mut population, &mut record, &options, &vars)
                    .unwrap();
            }
            // Calls: first 1, second 2, first NaN (ignored), second 3, first -900,
            // then the budget of five calls is used up.
            assert_eq!(record.evaluations, 5);
            assert_eq!(record.invalid, 1);
            let objectives: Vec<f64> = population.iter().map(|c| c.objective).collect();
            if median {
                // {5, 1, -900} and {7, 2, 3}
                assert_eq!(objectives, [1.0, 3.0, 9.0]);
            } else {
                assert_eq!(objectives, [-298.0, 4.0, 9.0]);
            }
            assert_eq!(population[2].repeats.len(), 0);
        }
    }

    #[test]
    fn a_repeating_objective_keeps_its_exact_values() {
        let mut source = ObjectiveSource::Callback {
            callback: Box::new(|_: &[f64]| Ok(Fitness::Scalar(0.1))),
            counter: None,
        };
        let options = Options {
            elite_reevaluation: 1,
            ..Options::default()
        };
        let vars = [Variable::new(0.0, 1.0, None).unwrap()];
        let mut record = Tracker::new(Some(10), Instant::now());
        let mut elite = Candidate::new(vec![0.5]);
        (elite.objective, elite.violation) = (0.1, 0.0);
        (elite.valid, elite.evaluation_complete) = (true, true);
        let mut population = vec![elite];
        for _ in 0..2 {
            source
                .reevaluate_elites(&mut population, &mut record, &options, &vars)
                .unwrap();
        }
        assert_ne!(finite_mean(&[0.1, 0.1, 0.1]), 0.1);
        assert_eq!(population[0].repeats.len(), 3);
        assert_eq!(population[0].objective, 0.1);
    }

    #[test]
    fn repeated_violations_follow_the_chosen_combination() {
        let (objective, violation) = combine_repeats(&[1.0, 2.0, 9.0], &[0.0, 0.0, 3.0], true);
        assert_eq!((objective, violation), (2.0, 0.0));
        let (objective, violation) = combine_repeats(&[1.0, 2.0, 9.0], &[0.0, 0.0, 3.0], false);
        assert_eq!((objective, violation), (4.0, 1.0));
    }

    #[test]
    fn final_reevaluation_validation_happens_before_any_call() {
        let mut cases: Vec<Options> = Vec::new();
        let base = Options::default();
        // requires max_evaluations
        cases.push(Options {
            final_reevaluation: Some(reeval_cfg()),
            ..base.clone()
        });
        for bad_fraction in [0.0, 1.0, -0.5, f64::NAN, f64::INFINITY] {
            cases.push(Options {
                max_evaluations: Some(400),
                final_reevaluation: Some(FinalReevaluation {
                    reserve_fraction: bad_fraction,
                    ..reeval_cfg()
                }),
                ..base.clone()
            });
        }
        // reserve rounds to zero
        cases.push(Options {
            max_evaluations: Some(10),
            final_reevaluation: Some(FinalReevaluation {
                reserve_fraction: 0.01,
                top_k: 1,
                samples: FinalReevaluationSamples::SplitReserve,
            }),
            ..base.clone()
        });
        // top_k == 0
        cases.push(Options {
            max_evaluations: Some(400),
            final_reevaluation: Some(FinalReevaluation {
                top_k: 0,
                ..reeval_cfg()
            }),
            ..base.clone()
        });
        // Fixed(0)
        cases.push(Options {
            max_evaluations: Some(400),
            final_reevaluation: Some(FinalReevaluation {
                samples: FinalReevaluationSamples::Fixed(0),
                ..reeval_cfg()
            }),
            ..base.clone()
        });
        // Fixed(r) does not fit in the reserve (reserve = 100, 4 * 26 > 100)
        cases.push(Options {
            max_evaluations: Some(400),
            final_reevaluation: Some(FinalReevaluation {
                samples: FinalReevaluationSamples::Fixed(26),
                ..reeval_cfg()
            }),
            ..base.clone()
        });
        // SplitReserve with reserve < top_k (reserve = 5 < 8)
        cases.push(Options {
            max_evaluations: Some(100),
            final_reevaluation: Some(FinalReevaluation {
                reserve_fraction: 0.05,
                top_k: 8,
                samples: FinalReevaluationSamples::SplitReserve,
            }),
            ..base.clone()
        });
        // discrete_certification combination
        cases.push(Options {
            max_evaluations: Some(400),
            reliability_mode: true,
            acceptable_cost: Some(0.0),
            discrete_certification: true,
            final_reevaluation: Some(reeval_cfg()),
            ..base.clone()
        });
        for (i, options) in cases.into_iter().enumerate() {
            let calls = std::cell::Cell::new(0usize);
            let err = {
                let mut ga = GA::new(|v: &[f64]| {
                    calls.set(calls.get() + 1);
                    v[0] * v[0]
                });
                ga.add(-1.0, 1.0, None).unwrap();
                ga.options = options;
                ga.execute().unwrap_err()
            };
            assert!(
                matches!(err, GAError::Configuration(_)),
                "case {i}: {err:?}"
            );
            assert_eq!(calls.get(), 0, "case {i} must be rejected before any call");
        }
        // valid configurations pass validation
        for ok in [
            Options {
                max_evaluations: Some(400),
                final_reevaluation: Some(reeval_cfg()),
                ..base.clone()
            },
            Options {
                max_evaluations: Some(400),
                final_reevaluation: Some(FinalReevaluation {
                    samples: FinalReevaluationSamples::Fixed(25),
                    ..reeval_cfg()
                }),
                ..base.clone()
            },
        ] {
            assert!(ok.validate().is_ok());
        }
        // default: option off, validation unchanged
        assert_eq!(base.final_reevaluation, None);
        assert!(base.validate().is_ok());
    }

    #[test]
    fn final_reevaluation_spends_exact_budget_and_returns_mean_winner() {
        // Deterministic objective: every re-evaluation sample of a point returns
        // the same value, so the winner mean is exactly the objective at the
        // winner point and the winner is the best (first) unique elite.
        let mut calls = 0usize;
        let result = {
            let mut ga = GA::new(|v: &[f64]| {
                calls += 1;
                v.iter().map(|x| x * x).sum::<f64>()
            });
            for _ in 0..3 {
                ga.add(-5.0, 5.0, None).unwrap();
            }
            ga.options.population_size = 8;
            ga.options.exit_criterion = ExitCriterion::Generations;
            ga.options.number_of_generations = Some(1_000_000);
            ga.options.timeout = None;
            ga.options.max_evaluations = Some(400);
            ga.options.final_reevaluation = Some(reeval_cfg()); // reserve = 100
            ga.options.seed = 31;
            ga.execute().expect("run must succeed")
        };
        // search phase stops at (1 - 0.25) * 400 = 300, then 100 re-evaluations
        assert_eq!(result.objective_evaluations, 400);
        assert_eq!(calls, 400);
        assert_eq!(
            result.number_of_evaluations_per_generation.last(),
            Some(&300)
        );
        let report = result.final_reevaluation.clone().expect("report present");
        assert_eq!(report.reserve, 100);
        assert!(report.candidates >= 1 && report.candidates <= 4);
        assert_eq!(report.evaluations, 100);
        assert_eq!(
            report.samples_per_candidate.iter().sum::<usize>(),
            100,
            "SplitReserve spends the whole reserve"
        );
        assert_eq!(report.means.len(), report.candidates);
        let wi = report.winner.expect("deterministic objective has a winner");
        assert_eq!(wi, 0, "pool is ranked, so the first unique elite wins");
        assert_eq!(report.winner_mean, Some(report.means[wi]));
        // the returned solution is the winner, with the mean as best_objective
        assert_eq!(result.best_objective, Some(report.means[wi]));
        let f_at_best = result.result_values.iter().map(|x| x * x).sum::<f64>();
        // the mean of identical samples is f up to rounding, not bit-identical
        assert!(
            (f_at_best - report.means[wi]).abs() <= 1e-12 * f_at_best.abs().max(1.0),
            "f(result_values)={f_at_best} vs winner mean {}",
            report.means[wi]
        );
        // min_cost is the winner's score (plain ranking: score == objective)
        assert_eq!(result.min_cost, Some(report.means[wi]));
    }

    #[test]
    fn final_reevaluation_fixed_samples_and_determinism() {
        let run = |seed: u64| {
            let mut calls = 0usize;
            let result = {
                let mut ga = GA::new(|v: &[f64]| {
                    calls += 1;
                    // pseudo-noise from the call index: re-evaluation means differ
                    // per candidate, the winner is by mean, not by single sample
                    let x = v[0];
                    x * x + (calls as f64 % 7.0) * 1e-3
                });
                ga.add(-5.0, 5.0, None).unwrap();
                ga.options.population_size = 8;
                ga.options.exit_criterion = ExitCriterion::Generations;
                ga.options.number_of_generations = Some(1_000_000);
                ga.options.timeout = None;
                ga.options.max_evaluations = Some(240);
                ga.options.final_reevaluation = Some(FinalReevaluation {
                    reserve_fraction: 0.25, // reserve = 60
                    top_k: 3,
                    samples: FinalReevaluationSamples::Fixed(20), // 3 * 20 = 60
                });
                ga.options.seed = seed;
                ga.execute().unwrap()
            };
            (calls, result)
        };
        let (calls, r) = run(77);
        assert_eq!(calls, 240);
        assert_eq!(r.objective_evaluations, 240);
        let report = r.final_reevaluation.clone().unwrap();
        assert_eq!(report.reserve, 60);
        assert_eq!(report.evaluations, 60);
        assert!(report.candidates <= 3);
        assert_eq!(report.samples_per_candidate, vec![20; report.candidates]);
        let wi = report.winner.expect("winner");
        assert_eq!(report.winner_mean, Some(report.means[wi]));
        assert_eq!(r.best_objective, Some(report.means[wi]));
        // same seed reproduces the same report bit-identically
        let (calls2, r2) = run(77);
        assert_eq!(calls2, calls);
        assert_eq!(r2.final_reevaluation, r.final_reevaluation);
        assert_eq!(r2.result_values, r.result_values);
    }

    #[test]
    fn final_reevaluation_disabled_keeps_default_flow() {
        let mut ga = GA::new(|v: &[f64]| v.iter().map(|x| x * x).sum::<f64>());
        ga.add(-5.0, 5.0, None).unwrap();
        ga.options.max_evaluations = Some(200);
        ga.options.seed = 5;
        let r = ga.execute().unwrap();
        assert!(r.final_reevaluation.is_none());
        assert_eq!(r.objective_evaluations, 200);
    }
}
