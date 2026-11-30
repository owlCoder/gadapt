//! Sequential scenario evaluation. Each source evaluation is synchronous and
//! must advance an independent counter exactly once.
use crate::{Fitness, GAError, PhysicalStatus};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// How a candidate is evaluated across the registered scenario suite.
pub enum ScenarioMode {
    /// Measure every scenario of the suite for every candidate.
    Full,
    /// Stop at the first measured infeasible (or unknown) scenario, in
    /// registration order.
    StopFixed,
    /// Stop at the first infeasible (or unknown) scenario, visiting scenarios in
    /// an adaptive order that prioritizes historically infeasible ones.
    StopAdaptive,
}

/// Reduction of the measured nonnegative violations. Both aggregations
/// yield zero only when every measured violation is zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScenarioViolationAggregation {
    /// Maximum violation over the measured scenarios (the default).
    #[default]
    Maximum,
    /// Sum of the measured violations; reproduces the violation term of the
    /// Python sequential scenario penalty.
    Sum,
}

/// The source evaluator reports measured objective and violation after a
/// numerically valid solve. Return Unknown when the solve cannot classify the
/// scenario. An attempted unknown evaluation still advances the counter.
#[derive(Clone, Copy, Debug)]
pub enum ScenarioOutcome {
    /// Native par zahteva |objective| <= 1e150 i violation u [0, 1e150].
    /// Vrednosti izvan tog domena beleže se kao plaćen Unknown pokušaj.
    Measured {
        /// Measured source objective; the native contract requires
        /// `|objective| <= 1e150`.
        objective: f64,
        /// Measured nonnegative violation; must lie in `[0, 1e150]`. Values
        /// outside that domain are recorded as a paid `Unknown` attempt.
        violation: f64,
    },
    /// The solve could not classify the scenario; the attempt is still paid.
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
/// Per-scenario attempt counters of a [`ScenarioRunSummary`].
pub struct ScenarioCounts {
    /// Total paid evaluations of this scenario.
    pub attempts: usize,
    /// Evaluations measured with zero violation.
    pub feasible: usize,
    /// Evaluations measured with a positive violation.
    pub infeasible: usize,
    /// Paid evaluations the solver could not classify.
    pub unknown: usize,
}

#[derive(Clone, Debug)]
/// Cumulative evidence for all evaluations performed by a [`ScenarioObjective`].
pub struct ScenarioRunSummary {
    /// Total physical calls paid by this adapter.
    pub actual_calls: usize,
    /// Physical budget configured at construction.
    pub configured_budget: usize,
    /// Violation aggregation in effect (see
    /// [`ScenarioObjective::with_violation_aggregation`]).
    pub violation_aggregation: ScenarioViolationAggregation,
    /// Candidate evaluations requested.
    pub candidate_requests: usize,
    /// Requests refused because the remaining budget cannot fit a full batch.
    pub refused_requests: usize,
    /// Cumulative call index at which the first verified-feasible candidate
    /// completed, if any.
    pub first_verified_feasible_call: Option<usize>,
    /// Candidates measured over the complete suite (feasible or measured
    /// infeasible alike).
    pub complete_candidates: usize,
    /// Complete candidates with zero violation in every scenario.
    pub verified_feasible_candidates: usize,
    /// Candidates whose suite did not complete but that have a measured
    /// infeasible scenario. In [`ScenarioMode::StopFixed`] /
    /// [`ScenarioMode::StopAdaptive`] these are screened at the first measured
    /// infeasible scenario, before the rest of the suite is measured; in
    /// [`ScenarioMode::Full`] the whole suite is always paid for, so this
    /// counts candidates that additionally ended with an unknown outcome (or
    /// an external stop) — fully measured, but not a complete evaluation.
    pub screened_infeasible_candidates: usize,
    /// Candidates whose suite did not complete and that have no measured
    /// infeasibility (all measured violations zero, at least one unknown
    /// outcome or an external stop).
    pub unknown_candidates: usize,
    /// Scenario evaluations never started because screening or budget stopped
    /// the candidate early.
    pub unobserved_scenarios: usize,
    /// Per-scenario counters, in registered identifier order.
    pub scenarios: Vec<(String, ScenarioCounts)>,
}

type Evaluator<'a> = dyn FnMut(&[f64], &str) -> ScenarioOutcome + 'a;

/// Registers the finite scenario suite and the independent counter used to
/// audit solver attempts. The evaluator must perform exactly one solve per
/// invocation — the counter must advance by exactly one; a memoized/cached
/// solve that does not advance it aborts the run with [`GAError::Evaluation`] —
/// and the counter must be exclusive to this evaluator during each
/// synchronous execution.
pub struct ScenarioObjective<'a> {
    ids: Vec<String>,
    evaluate: Box<Evaluator<'a>>,
    counter: Box<dyn Fn() -> usize + 'a>,
    mode: ScenarioMode,
    origin: usize,
    accounting_failed: bool,
    pub(crate) summary: ScenarioRunSummary,
}

/// Shows the suite, mode and accounting state; the evaluator and counter
/// closures are not printed.
impl std::fmt::Debug for ScenarioObjective<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScenarioObjective")
            .field("ids", &self.ids)
            .field("mode", &self.mode)
            .field("origin", &self.origin)
            .field("accounting_failed", &self.accounting_failed)
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

/// Measured evidence for one candidate in registered scenario order.
#[derive(Clone, Debug)]
pub struct ScenarioAssessment {
    /// Overall classification of the candidate.
    pub status: PhysicalStatus,
    /// Physical calls paid for this candidate.
    pub actual_calls: usize,
    /// None denotes an unobserved scenario. Some(Unknown) denotes a paid
    /// attempt for which the evaluator could not classify the result.
    pub observations: Vec<Option<ScenarioOutcome>>,
    /// Original mean source objective and configured violation aggregate after full measurement.
    pub fitness: Option<Fitness>,
    /// Search ranking derived from a measured failure with incomplete coverage.
    pub ranking_surrogate: Option<Fitness>,
}

impl<'a> ScenarioObjective<'a> {
    /// Register the scenario suite `ids`, the physical `budget` (in calls), the
    /// evaluation `mode`, the synchronous `evaluate` callback, and the
    /// independent `counter` that must read the total number of physical calls.
    ///
    /// The physical `budget` is **cumulative over the adapter's lifetime, not per
    /// run**: it is not reset between `GA::execute()` calls on the same
    /// `GA::with_scenarios(..)` instance, so a second run starts with whatever
    /// budget remains (possibly none, in which case it terminates with
    /// `Termination::PhysicalBudget` without any new call).
    ///
    /// The per-scenario counters behind the [`ScenarioMode::StopAdaptive`] visit
    /// order are cumulative the same way: the order is derived from the
    /// lifetime infeasibility rates, so a second `execute()` on the same
    /// instance can visit scenarios in a different order than the first run
    /// even with the same [`crate::Options::seed`]. Per-seed determinism (see the
    /// crate-level docs) therefore applies to a fresh adapter or to a single
    /// run, not to a rerun on a reused adapter. The Python wrapper behaves
    /// the same way: its adaptive order sorts by the cumulative failure
    /// rates, which are never reset.
    ///
    /// # Errors
    /// Returns [`GAError::Configuration`] unless `ids` contains at least two
    /// distinct nonempty identifiers and `budget` covers at least one complete
    /// batch (`budget >= ids.len()`).
    pub fn new<E, C>(
        ids: Vec<String>,
        budget: usize,
        mode: ScenarioMode,
        evaluate: E,
        counter: C,
    ) -> Result<Self, GAError>
    where
        E: FnMut(&[f64], &str) -> ScenarioOutcome + 'a,
        C: Fn() -> usize + 'a,
    {
        let distinct: std::collections::HashSet<_> = ids.iter().collect();
        if ids.len() < 2 || ids.len() != distinct.len() || ids.iter().any(String::is_empty) {
            return Err(GAError::Configuration(
                "scenario suite requires at least two distinct nonempty identifiers".into(),
            ));
        }
        if budget < ids.len() {
            return Err(GAError::Configuration(
                "physical budget must cover at least one complete scenario batch".into(),
            ));
        }
        let origin = counter();
        let summary = Self::empty_summary(&ids, budget);
        Ok(Self {
            ids,
            evaluate: Box::new(evaluate),
            counter: Box::new(counter),
            mode,
            origin,
            accounting_failed: false,
            summary,
        })
    }

    fn empty_summary(ids: &[String], budget: usize) -> ScenarioRunSummary {
        ScenarioRunSummary {
            actual_calls: 0,
            configured_budget: budget,
            violation_aggregation: ScenarioViolationAggregation::Maximum,
            candidate_requests: 0,
            refused_requests: 0,
            first_verified_feasible_call: None,
            complete_candidates: 0,
            verified_feasible_candidates: 0,
            screened_infeasible_candidates: 0,
            unknown_candidates: 0,
            unobserved_scenarios: 0,
            scenarios: ids
                .iter()
                .map(|id| (id.clone(), ScenarioCounts::default()))
                .collect(),
        }
    }

    pub(crate) fn audit_counter(&mut self) -> Result<(), GAError> {
        if self.accounting_failed {
            return Err(GAError::Evaluation(
                "physical accounting previously failed".into(),
            ));
        }
        if (self.counter)().checked_sub(self.origin) != Some(self.summary.actual_calls) {
            self.accounting_failed = true;
            return Err(GAError::Evaluation(
                "physical counter changed outside the scenario callback".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn count(&self) -> usize {
        self.ids.len()
    }

    pub(crate) fn is_full(&self) -> bool {
        self.mode == ScenarioMode::Full
    }

    pub(crate) fn has_budget(&self) -> bool {
        self.affordable_batches() > 0
    }

    pub(crate) fn affordable_batches(&self) -> usize {
        (self.summary.configured_budget - self.summary.actual_calls) / self.count()
    }

    /// Use the sum to reproduce the violation term of the Python
    /// sequential scenario penalty. The default is the maximum.
    pub fn with_violation_aggregation(mut self, aggregation: ScenarioViolationAggregation) -> Self {
        self.summary.violation_aggregation = aggregation;
        self
    }

    /// Cumulative evidence for evaluations performed by this adapter.
    pub fn summary(&self) -> &ScenarioRunSummary {
        &self.summary
    }

    /// Use the evaluator outside GA. None means that another complete batch
    /// cannot fit the remaining physical budget.
    pub fn evaluate_candidate(
        &mut self,
        values: &[f64],
    ) -> Result<Option<ScenarioAssessment>, GAError> {
        self.evaluate_until(values, || false)
    }

    pub(crate) fn evaluate_until(
        &mut self,
        values: &[f64],
        mut should_stop: impl FnMut() -> bool,
    ) -> Result<Option<ScenarioAssessment>, GAError> {
        self.audit_counter()?;
        self.summary.candidate_requests += 1;
        if values.iter().any(|value| !value.is_finite()) {
            return Err(GAError::Configuration(
                "scenario candidate values must be finite".into(),
            ));
        }
        if !self.has_budget() {
            self.summary.refused_requests += 1;
            return Ok(None);
        }
        let mut order: Vec<_> = (0..self.count()).collect();
        if self.mode == ScenarioMode::StopAdaptive {
            order.sort_by(|&i, &j| {
                let probability = |i: usize| {
                    let counts = &self.summary.scenarios[i].1;
                    (counts.infeasible as f64 + 1.0) / (counts.attempts as f64 + 2.0)
                };
                probability(j).total_cmp(&probability(i)).then(i.cmp(&j))
            });
        }
        let mut trial = ScenarioAssessment {
            status: PhysicalStatus::NumericallyUnknown,
            actual_calls: 0,
            observations: vec![None; self.count()],
            fitness: None,
            ranking_surrogate: None,
        };
        let mut max_violation: f64 = 0.0;
        let mut unknown = false;
        for i in order {
            if should_stop() {
                unknown = true;
                break;
            }
            self.audit_counter()?;
            let before = (self.counter)();
            let outcome = (self.evaluate)(values, &self.ids[i]);
            let after = (self.counter)();
            if after.checked_sub(before) != Some(1) {
                self.accounting_failed = true;
                return Err(GAError::Evaluation(format!(
                    "scenario {} must account for exactly one physical call",
                    self.ids[i]
                )));
            }
            self.summary.actual_calls += 1;
            trial.actual_calls += 1;
            let counts = &mut self.summary.scenarios[i].1;
            counts.attempts += 1;
            match outcome {
                ScenarioOutcome::Measured {
                    objective,
                    violation,
                } if objective.is_finite()
                    && objective.abs() <= 1e150
                    && (0.0..=1e150).contains(&violation) =>
                {
                    trial.observations[i] = Some(ScenarioOutcome::Measured {
                        objective,
                        violation,
                    });
                    if violation > 0.0 {
                        counts.infeasible += 1;
                        max_violation = max_violation.max(violation);
                        if self.mode != ScenarioMode::Full {
                            break;
                        }
                    } else {
                        counts.feasible += 1;
                    }
                }
                _ => {
                    trial.observations[i] = Some(ScenarioOutcome::Unknown);
                    counts.unknown += 1;
                    unknown = true;
                    if self.mode != ScenarioMode::Full {
                        break;
                    }
                }
            }
        }
        let complete = !unknown && trial.actual_calls == self.count();
        if max_violation > 0.0 {
            trial.status = PhysicalStatus::MeasuredInfeasible;
        } else if complete {
            trial.status = PhysicalStatus::VerifiedFeasible;
            self.summary.verified_feasible_candidates += 1;
            self.summary
                .first_verified_feasible_call
                .get_or_insert(self.summary.actual_calls);
        }
        let aggregate = match self.summary.violation_aggregation {
            ScenarioViolationAggregation::Maximum => max_violation,
            ScenarioViolationAggregation::Sum => trial
                .observations
                .iter()
                .filter_map(|sample| match sample {
                    Some(ScenarioOutcome::Measured { violation, .. }) => Some(violation),
                    _ => None,
                })
                .sum(),
        };
        if complete {
            self.summary.complete_candidates += 1;
            // Aggregate in declared order so adaptive screening order does
            // not change the floating-point score of a complete candidate.
            let (sum, min, max) = trial.observations.iter().fold(
                (0.0, f64::INFINITY, f64::NEG_INFINITY),
                |(sum, min, max), observation| {
                    let Some(ScenarioOutcome::Measured { objective, .. }) = observation else {
                        unreachable!("complete scenario observations");
                    };
                    (sum + objective, min.min(*objective), max.max(*objective))
                },
            );
            trial.fitness = Some(Fitness::Constrained {
                objective: (sum / self.count() as f64).clamp(min, max),
                violation: aggregate,
            });
        } else if trial.status == PhysicalStatus::MeasuredInfeasible {
            self.summary.screened_infeasible_candidates += 1;
            trial.ranking_surrogate = Some(Fitness::Constrained {
                objective: 1e9,
                violation: aggregate,
            });
        } else {
            self.summary.unknown_candidates += 1;
        }
        self.summary.unobserved_scenarios += self.count() - trial.actual_calls;
        Ok(Some(trial))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn stopping_between_scenarios_preserves_only_the_paid_observation() {
        let calls = Cell::new(0);
        let mut objective = ScenarioObjective::new(
            vec!["first".into(), "second".into()],
            2,
            ScenarioMode::Full,
            |_, _| {
                calls.set(calls.get() + 1);
                ScenarioOutcome::Measured {
                    objective: 0.0,
                    violation: 0.0,
                }
            },
            || calls.get(),
        )
        .unwrap();
        let trial = objective
            .evaluate_until(&[0.0], || calls.get() == 1)
            .unwrap()
            .unwrap();
        assert_eq!(trial.actual_calls, 1);
        assert!(trial.observations[0].is_some());
        assert!(trial.observations[1].is_none());
        assert!(trial.fitness.is_none());
        assert_eq!(trial.status, PhysicalStatus::NumericallyUnknown);
    }
}
