//! GAdapt: a native Rust self-adaptive genetic algorithm.
//!
//! GAdapt minimizes a user objective over bounded decision variables with a
//! self-adaptive genetic algorithm (diversity-guided parent selection,
//! crossover, and mutation, with optional operator credit). The crate is pure
//! Rust: no Python, NumPy, or PyO3 runtime is involved at any point.
//!
//! # Quick start
//!
//! ```
//! use gadapt::{GA, Options};
//! let mut ga = GA::new(|xs: &[f64]| (xs[0] - 2.0).powi(2));
//! ga.add(-5.0, 5.0, None).unwrap();
//! ga.options.max_evaluations = Some(1000);
//! ga.options.acceptable_cost = Some(0.01);
//! let result = ga.execute().unwrap();
//! assert!(result.best_objective.is_some());
//! assert!(result.objective_evaluations <= 1000);
//! ```
//!
//! Constrained problems return `(objective, violation)` from
//! [`GA::constrained`]; fallible objectives returning `Result<Fitness, String>`
//! use [`GA::try_new`]; a finite scenario suite with an independent physical
//! call counter uses [`GA::with_scenarios`] with [`ScenarioObjective`].
//!
//! # Module map
//!
//! - [`GA`] (re-exported from a private module) is the execution entry point;
//!   [`Options`] holds the whole run configuration and [`RunResult`] the full
//!   outcome. [`Variable`], [`Fitness`], [`GAError`], [`Rng`], the policy enums
//!   (`ParentSelection`, `Sampling`, `Crossover`, `Mutation`, ...), the hooks
//!   traits ([`GeneticHooks`], [`GeneticFactory`]) and the scenario/credit
//!   adapters are re-exported at the crate root.
//! - [`cma`]: opt-in CMA-ES building block ([`CmaState`]) used by the
//!   portfolio.
//! - [`portfolio`]: opt-in two-arm stability portfolio ([`run_portfolio`],
//!   [`run_portfolio_shared`], [`PortfolioParams`], [`PortfolioResult`]) running a
//!   GAdapt arm and an IPOP-CMA-ES arm over one exact shared budget.
//!
//! # Opt-in extensions
//!
//! The default configuration is the historical behavior. Opt-in switches
//! include: reliability mode with discrete certification
//! ([`Options::reliability_mode`], [`Options::discrete_certification`]);
//! mutation operator credit policies ([`Options::mutation_operator_policy`],
//! [`Options::mutation_operator_credit`]); custom operator pipelines
//! ([`GA::set_hooks`], [`GA::set_factory`]); scenario objectives
//! ([`ScenarioObjective`], [`GA::with_scenarios`]); the verified-call-rate
//! bandit ([`VerifiedCallRateBandit`]); mutation-mixture and diversity controls
//! ([`Options::mixed_random_share`], [`Options::columnar_selection_random`],
//! [`Options::columnar_random_ties`], [`Options::gene_count_bound`],
//! [`DiversityMetric::LogStd`]);
//! upstream budget semantics ([`Options::upstream_budget_semantics`]); objective
//! panic catching ([`Options::catch_objective_panics`], converting an objective
//! panic into [`GAError::ObjectivePanic`]); final re-evaluation of the top-k
//! candidates for noisy objectives ([`Options::final_reevaluation`],
//! [`PortfolioParams::final_reevaluation`], report in
//! [`RunResult::final_reevaluation`]); parallel batch evaluation of expensive
//! objectives ([`Options::evaluation_threads`] with [`GA::new_shared`] /
//! [`GA::try_new_shared`], and in the portfolio [`run_portfolio_shared`] with
//! [`PortfolioParams::evaluation_threads`], see the guarantees below); and the
//! ready-made portfolio scheduler preset ([`PortfolioParams::s1_preset`]).
//!
//! # Guarantees
//!
//! - **Evaluation budget.** With [`Options::max_evaluations`] set to
//!   `Some(budget)`, the objective is never called more than `budget` times;
//!   every call is charged, including calls that return an error. Without a
//!   budget there is no limit (the wall-clock [`Options::timeout`] still
//!   applies, by default 600 s).
//! - **Determinism per seed.** For a fixed [`Options::seed`] and a
//!   deterministic objective (and no wall-clock timeout), a run is
//!   reproducible: the same seed produces the same sequence of objective calls
//!   and the same result. The [`Rng`] stream is platform-independent for
//!   integer draws; no claim is made that it matches Python's `random`/NumPy.
//! - **No hidden I/O.** By default the objective runs only on the thread calling
//!   [`GA::execute`]; the crate performs no I/O and no threading on that path.
//!   The single opt-in exception is [`Options::evaluation_threads`] > 1 with a
//!   shared objective ([`GA::new_shared`], [`GA::try_new_shared`]): then the
//!   objective may run on up to that many threads inside one `execute`, always
//!   with the results applied on the calling thread in a fixed index order, so a
//!   fixed [`Options::seed`] (deterministic objective, `timeout = None`) still
//!   gives a bit-identical [`RunResult`] for any thread count. See [`Options::evaluation_threads`] for the exact conditions
//!   and the automatic sequential fallback (reported in
//!   [`RunResult::evaluation_threads_used`] and
//!   [`RunResult::evaluation_threads_fallback`]). The same opt-in extends to the
//!   portfolio: [`run_portfolio_shared`] with
//!   [`PortfolioParams::evaluation_threads`] set to `Some(n)`, `n > 1`,
//!   evaluates each pending CMA generation and the opt-in final
//!   re-evaluation in batches on up to `n` threads (the GA arm keeps its
//!   sequential channel), with a bit-identical [`PortfolioResult`] for any thread
//!   count, reported in [`PortfolioResult::evaluation_threads_used`].
//! - **Configuration consistency.** The fitness kind returned by the objective
//!   must match [`Options::constraint_handling`]: [`Fitness::Scalar`] with
//!   `None`, [`Fitness::Constrained`] with `Some(..)`. A mismatch (e.g. after
//!   `GA::constrained` the whole `options` field was replaced with one that has
//!   `constraint_handling = None`) aborts [`GA::execute`] with
//!   [`GAError::Configuration`] at the first objective call — that call is
//!   charged to the budget as usual and no further call is made (on the
//!   parallel batch path the already dispatched batch completes, within the
//!   budget) — instead of
//!   silently discarding every evaluation as invalid.
//!
//! # Minimum supported Rust version
//!
//! The MSRV is **1.70** (`rust-version` in `Cargo.toml`); the crate builds and
//! its library tests pass on `rust:1.70.0`.

#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

mod adaptive;
mod constraints;
mod coordinates;
mod credit;
mod discrete;
mod diversity;
mod engine;
mod hooks;
mod linkage;
mod mating;
mod model;
mod mutation;
mod operator_credit;
mod operators;
mod rng;
mod saturation;
mod scenario;
#[cfg(test)]
mod v2_trace;

pub mod cma;
pub mod portfolio;

pub use cma::{CmaState, MAX_CMA_DIMENSION};
pub use engine::GA;
pub use model::{
    CompensatoryMode, ConstraintMethod, Crossover, CrossoverProbabilityPolicy, DiversityMetric,
    EvaluationThreadsFallback, ExitCriterion, FinalReevaluation, FinalReevaluationReport,
    FinalReevaluationSamples, Fitness, GAError, GeneCountBound, GeneMutationRate,
    GeneMutationSelection, GridPrecision, Mutation, MutationCredit, MutationCreditAssignment,
    MutationOperatorPolicy, OffspringMutationSelection, OperatorCreditSummary, Options,
    ParentSelection, PopulationMutationRate, RunEvent, RunResult, RunWarning, Sampling,
    SolutionStatus, Termination, Variable,
};
pub use portfolio::{
    run_portfolio, run_portfolio_shared, s1_ga_options, PortfolioError, PortfolioParams,
    PortfolioResult,
};

pub use credit::{
    PhysicalArm, PhysicalArmSummary, PhysicalObservation, PhysicalStatus, VerifiedCallRateBandit,
};
pub use rng::Rng;

pub use hooks::{
    CandidateView, GeneMutationView, GenerationView, GeneticFactory, GeneticHooks, OffspringView,
};

pub use scenario::{
    ScenarioAssessment, ScenarioCounts, ScenarioMode, ScenarioObjective, ScenarioOutcome,
    ScenarioRunSummary, ScenarioViolationAggregation,
};

// The Markdown documentation is compiled and run as doctests: every `rust`
// code block in README.md and docs/GUIDE.md is executed by `cargo test --doc`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;

#[cfg(doctest)]
#[doc = include_str!("../docs/GUIDE.md")]
pub struct GuideDoctests;
