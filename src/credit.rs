//! Verified physical-call-cost bandit for multi-scenario optimizer studies.
//! Pure accounting: never calls a physical solver and never treats unknowns as success.
use crate::model::GAError;
use crate::rng::Rng;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Classification of one physical (solver) observation of a candidate.
///
/// Only [`PhysicalStatus::VerifiedFeasible`] certifies success, and it requires
/// a measured zero violation in every registered scenario; unknown outcomes are
/// never treated as success.
pub enum PhysicalStatus {
    /// Every scenario was measured with zero violation: verified feasible for
    /// the whole registered suite. The library checks the call count against the
    /// registered suite size and every measured violation (see
    /// [`PhysicalObservation::validate`]); it does not match the reported
    /// scenario ids against the registered suite by name — an adapter that
    /// reports each registered scenario exactly once (with zero violation) gets
    /// the full-suite certification, anything else is a caller-side contract.
    VerifiedFeasible,
    /// At least one scenario was measured with a positive violation.
    MeasuredInfeasible,
    /// The solve could not classify the scenario numerically (still a paid call).
    NumericallyUnknown,
}
#[derive(Clone, Debug)]
/// One recorded physical feedback event: the outcome class, how many calls were
/// paid, which scenarios were solved, and their measured violations.
pub struct PhysicalObservation {
    /// Outcome class of the observation.
    pub status: PhysicalStatus,
    /// Number of physical calls paid; must be in `1..=scenario_count` and equal
    /// to the lengths of `scenario_ids` and `measured_violations`.
    pub actual_calls: usize,
    /// Scenarios actually solved; must be nonempty and distinct.
    pub scenario_ids: Vec<String>,
    /// Measured violation per solved scenario; finite and nonnegative.
    pub measured_violations: Vec<f64>,
}
impl PhysicalObservation {
    /// Check the observation against `scenario_count` registered scenarios.
    ///
    /// # Errors
    /// Returns [`GAError::Configuration`] when the call count or vector lengths
    /// mismatch, identifiers are empty or duplicated, violations are non-finite
    /// or negative, or the status contradicts the violations (verified feasible
    /// requires a full batch with all-zero violations; measured infeasible
    /// requires at least one positive violation).
    pub fn validate(&self, scenario_count: usize) -> Result<(), GAError> {
        if self.actual_calls == 0
            || self.actual_calls > scenario_count
            || self.scenario_ids.len() != self.actual_calls
            || self.measured_violations.len() != self.actual_calls
        {
            return Err(GAError::Configuration(
                "physical feedback count or length mismatch".into(),
            ));
        }
        let mut distinct = std::collections::HashSet::new();
        if self
            .scenario_ids
            .iter()
            .any(|s| s.is_empty() || !distinct.insert(s.as_str()))
        {
            return Err(GAError::Configuration(
                "scenario identifiers must be nonempty and distinct".into(),
            ));
        }
        if self
            .measured_violations
            .iter()
            .any(|x| !x.is_finite() || *x < 0.0)
        {
            return Err(GAError::Configuration(
                "physical violations must be finite and nonnegative".into(),
            ));
        }
        match self.status {
            PhysicalStatus::VerifiedFeasible => {
                if self.actual_calls != scenario_count
                    || self.measured_violations.iter().any(|x| *x != 0.0)
                {
                    return Err(GAError::Configuration(
                        "verified feasibility requires every scenario with zero violation".into(),
                    ));
                }
            }
            PhysicalStatus::MeasuredInfeasible => {
                if self.measured_violations.iter().all(|x| *x == 0.0) {
                    return Err(GAError::Configuration(
                        "measured infeasibility needs a positive physical violation".into(),
                    ));
                }
            }
            PhysicalStatus::NumericallyUnknown => {}
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
/// Cumulative counters of one bandit arm (one candidate operator).
pub struct PhysicalArm {
    /// Observations recorded for this arm.
    pub trials: u64,
    /// Observations classified as verified feasible.
    pub verified_successes: u64,
    /// Observations classified as numerically unknown (counted optimistically
    /// by the selection score, never as certified successes).
    pub unknown: u64,
    /// Total physical scenario calls paid across all observations.
    pub actual_calls: u64,
}
#[derive(Clone, Debug)]
/// Per-arm report produced by [`VerifiedCallRateBandit::summary`].
pub struct PhysicalArmSummary {
    /// Arm index, in registration order.
    pub arm: usize,
    /// Cumulative counters of the arm.
    pub stats: PhysicalArm,
    /// Verified successes per paid true call (`verified_successes / actual_calls`);
    /// `None` when no physical call was paid.
    pub certified_success_per_true_call: Option<f64>,
    /// Optimistic selection score of the arm; `None` when the arm was never tried.
    pub optimistic_score: Option<f64>,
}
/// Optimistic verified-feasible successes per *paid* true scenario call.
///
/// These are heuristic arm-selection bounds for a nonstationary optimizer,
/// not a proof of superior search quality or a certificate of feasibility.
///
/// # Examples
///
/// ```
/// use gadapt::{PhysicalObservation, PhysicalStatus, Rng, VerifiedCallRateBandit};
/// let mut bandit = VerifiedCallRateBandit::new(2, 0.05).unwrap();
/// let a = bandit.add_operator();
/// let b = bandit.add_operator();
/// bandit
///     .observe(
///         a,
///         &PhysicalObservation {
///             status: PhysicalStatus::VerifiedFeasible,
///             actual_calls: 2,
///             scenario_ids: vec!["summer".to_string(), "winter".to_string()],
///             measured_violations: vec![0.0, 0.0],
///         },
///     )
///     .unwrap();
/// bandit
///     .observe(
///         b,
///         &PhysicalObservation {
///             status: PhysicalStatus::MeasuredInfeasible,
///             actual_calls: 1,
///             scenario_ids: vec!["summer".to_string()],
///             measured_violations: vec![0.3],
///         },
///     )
///     .unwrap();
/// let mut rng = Rng::new(1);
/// assert!(matches!(bandit.choose(&mut rng), Some(0) | Some(1))); // both arms tried
/// let summary = bandit.summary();
/// assert_eq!(summary[a].certified_success_per_true_call, Some(0.5));
/// assert_eq!(summary[b].certified_success_per_true_call, Some(0.0));
/// ```
#[derive(Clone, Debug)]
pub struct VerifiedCallRateBandit {
    scenario_count: usize,
    delta: f64,
    arms: Vec<PhysicalArm>,
}
impl VerifiedCallRateBandit {
    /// Create an empty bandit over `scenario_count` scenarios with confidence
    /// level `delta` (used in the logarithmic exploration bound of the
    /// optimistic score).
    ///
    /// # Errors
    /// Returns [`GAError::Configuration`] unless `scenario_count >= 2` and
    /// `delta` is finite with `0 < delta < 1`.
    pub fn new(scenario_count: usize, delta: f64) -> Result<Self, GAError> {
        if scenario_count < 2 || !(0.0..1.0).contains(&delta) || delta == 0.0 || !delta.is_finite()
        {
            return Err(GAError::Configuration(
                "scenario count must be >=2 and 0<delta<1".into(),
            ));
        }
        Ok(Self {
            scenario_count,
            delta,
            arms: Vec::new(),
        })
    }
    /// Register a new arm (e.g. one mutation operator) and return its index.
    /// Arms are numbered in registration order starting at `0`.
    pub fn add_operator(&mut self) -> usize {
        let arm = self.arms.len();
        self.arms.push(PhysicalArm::default());
        arm
    }
    /// Record one observation for `arm`, validated against the scenario count.
    ///
    /// # Errors
    /// Returns [`GAError::Configuration`] for an unknown arm or invalid feedback
    /// (see [`PhysicalObservation::validate`] — that validation already rejects
    /// an inconsistent paid call count, wrong lengths, duplicate/empty ids or
    /// non-finite violations, so those cases never reach the bandit's own
    /// `GAError::Evaluation` branch, which is reachable only through the
    /// crate-private `observe_classified`). Returns `GAError::Evaluation` only
    /// for the internal counter inconsistency of that private path.
    pub fn observe(&mut self, arm: usize, feedback: &PhysicalObservation) -> Result<(), GAError> {
        feedback.validate(self.scenario_count)?;
        self.observe_classified(arm, feedback.status, feedback.actual_calls)
    }

    // Only source observations or the independently metered scenario
    // adapter may enter this path.
    pub(crate) fn observe_classified(
        &mut self,
        arm: usize,
        status: PhysicalStatus,
        actual_calls: usize,
    ) -> Result<(), GAError> {
        if actual_calls == 0
            || actual_calls > self.scenario_count
            || (status == PhysicalStatus::VerifiedFeasible && actual_calls != self.scenario_count)
        {
            return Err(GAError::Evaluation(
                "invalid verified scenario call count".into(),
            ));
        }
        let stats = self
            .arms
            .get_mut(arm)
            .ok_or_else(|| GAError::Configuration("unknown physical operator arm".into()))?;
        let calls = actual_calls as u64;
        let trials = stats.trials.checked_add(1);
        let total_calls = stats.actual_calls.checked_add(calls);
        if trials.is_none() || total_calls.is_none() {
            return Err(GAError::Configuration(
                "physical statistics overflow".into(),
            ));
        }
        stats.trials = trials.unwrap();
        stats.actual_calls = total_calls.unwrap();
        match status {
            PhysicalStatus::VerifiedFeasible => stats.verified_successes += 1,
            PhysicalStatus::NumericallyUnknown => stats.unknown += 1,
            PhysicalStatus::MeasuredInfeasible => {}
        }
        Ok(())
    }
    /// Cumulative counters of arm `index`, or `None` for an unknown arm.
    pub fn arm(&self, index: usize) -> Option<PhysicalArm> {
        self.arms.get(index).copied()
    }
    /// Optimistic upper-bound score of arm `index`: `+inf` while the arm is
    /// untried, otherwise the ratio of the optimistic success rate to the
    /// optimistic per-trial call cost; `None` for an unknown arm.
    pub fn optimistic_score(&self, index: usize) -> Option<f64> {
        let a = self.arms.get(index)?;
        if a.trials == 0 {
            return Some(f64::INFINITY);
        }
        Some(self.score(a, self.log_bound()))
    }

    fn log_bound(&self) -> f64 {
        let t = self.arms.iter().map(|a| a.trials as f64).sum::<f64>();
        let k = self.arms.len() as f64;
        // Form the logarithm without overflowing the division by a small
        // but valid delta. An infinite radius would keep every arm maximally
        // optimistic regardless of how much paid evidence it accumulates.
        8.0_f64.ln() + k.ln() + 2.0 * (t + 1.0).ln() - self.delta.ln()
    }

    fn score(&self, a: &PhysicalArm, log_bound: f64) -> f64 {
        let n = a.trials as f64;
        let radius = (log_bound / (2.0 * n)).sqrt();
        let upper = ((a.verified_successes + a.unknown) as f64 / n + radius).min(1.0);
        let lower =
            ((a.actual_calls as f64 / n) - (self.scenario_count as f64 - 1.0) * radius).max(1.0);
        upper / lower
    }
    /// Pick the next arm to try: uniformly at random among the untried arms if
    /// any remain, otherwise uniformly at random among the arms with the maximal
    /// optimistic score (a single RNG draw, ties resolved in ascending index
    /// order). Returns `None` when no arms are registered.
    pub fn choose(&self, rng: &mut Rng) -> Option<usize> {
        if self.arms.is_empty() {
            return None;
        }
        let cold = self.arms.iter().filter(|a| a.trials == 0).count();
        if cold > 0 {
            let ticket = rng.usize(cold);
            return self
                .arms
                .iter()
                .enumerate()
                .filter(|(_, a)| a.trials == 0)
                .nth(ticket)
                .map(|(i, _)| i);
        }
        // The common bound is identical for every arm in this snapshot.
        // Count ties before drawing, preserving the old single RNG draw
        // and ascending winner order without allocating a winner vector.
        let log_bound = self.log_bound();
        let mut best = f64::NEG_INFINITY;
        let mut winners = 0;
        let mut first = 0;
        for (i, arm) in self.arms.iter().enumerate() {
            let score = self.score(arm, log_bound);
            if score > best {
                best = score;
                winners = 1;
                first = i;
            } else if score == best {
                winners += 1;
            }
        }
        let ticket = rng.usize(winners);
        if ticket == 0 {
            return Some(first);
        }
        self.arms
            .iter()
            .enumerate()
            .skip(first + 1)
            .filter(|(_, arm)| self.score(arm, log_bound) == best)
            .nth(ticket - 1)
            .map(|(i, _)| i)
    }
    /// Snapshot of every arm as a [`PhysicalArmSummary`], in registration order.
    pub fn summary(&self) -> Vec<PhysicalArmSummary> {
        self.arms
            .iter()
            .enumerate()
            .map(|(i, a)| PhysicalArmSummary {
                arm: i,
                stats: *a,
                certified_success_per_true_call: if a.actual_calls == 0 {
                    None
                } else {
                    Some(a.verified_successes as f64 / a.actual_calls as f64)
                },
                optimistic_score: if a.trials == 0 {
                    None
                } else {
                    self.optimistic_score(i)
                },
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(status: PhysicalStatus, n: usize, values: &[f64]) -> PhysicalObservation {
        PhysicalObservation {
            status,
            actual_calls: n,
            scenario_ids: (0..n).map(|i| format!("case{i}")).collect(),
            measured_violations: values.to_vec(),
        }
    }
    #[test]
    fn no_false_verified_success() {
        let mut bandit = VerifiedCallRateBandit::new(3, 0.05).unwrap();
        let i = bandit.add_operator();
        bandit
            .observe(i, &event(PhysicalStatus::NumericallyUnknown, 1, &[0.0]))
            .unwrap();
        bandit
            .observe(
                i,
                &event(PhysicalStatus::MeasuredInfeasible, 2, &[0.0, 2.0]),
            )
            .unwrap();
        let a = bandit.arm(i).unwrap();
        assert_eq!(a.actual_calls, 3);
        assert_eq!(a.verified_successes, 0);
        assert_eq!(a.unknown, 1);
        assert_eq!(
            bandit.summary()[0].certified_success_per_true_call,
            Some(0.0)
        );
        assert!(bandit
            .observe(i, &event(PhysicalStatus::VerifiedFeasible, 2, &[0.0, 0.0]))
            .is_err());
        assert_eq!(bandit.arm(i).unwrap(), a);
        bandit
            .observe(
                i,
                &event(PhysicalStatus::VerifiedFeasible, 3, &[0.0, 0.0, 0.0]),
            )
            .unwrap();
        assert_eq!(
            bandit.summary()[0].certified_success_per_true_call,
            Some(1.0 / 6.0)
        );
    }
    #[test]
    fn cold_arms_get_a_chance() {
        let mut bandit = VerifiedCallRateBandit::new(3, 0.05).unwrap();
        let a = bandit.add_operator();
        let b = bandit.add_operator();
        bandit
            .observe(a, &event(PhysicalStatus::MeasuredInfeasible, 1, &[1.0]))
            .unwrap();
        assert_eq!(bandit.choose(&mut Rng::new(5)), Some(b));
    }
    #[test]
    fn invalid_feedback_is_rejected() {
        let mut b = VerifiedCallRateBandit::new(3, 0.05).unwrap();
        let a = b.add_operator();
        let mut event = event(PhysicalStatus::VerifiedFeasible, 3, &[0.0, 0.0, 0.0]);
        event.scenario_ids[1] = event.scenario_ids[0].clone();
        assert!(b.observe(a, &event).is_err());
    }

    #[test]
    fn a_representable_tiny_confidence_level_still_learns_a_finite_call_rate() {
        let mut bandit = VerifiedCallRateBandit::new(3, f64::from_bits(1)).unwrap();
        let arm = bandit.add_operator();
        for _ in 0..10_000 {
            bandit
                .observe_classified(arm, PhysicalStatus::VerifiedFeasible, 3)
                .unwrap();
        }
        let optimistic = bandit.optimistic_score(arm).unwrap();
        assert!(optimistic > 1.0 / 3.0 && optimistic < 0.5, "{optimistic}");
        assert_eq!(
            bandit.summary()[0].certified_success_per_true_call,
            Some(1.0 / 3.0)
        );
    }

    // Independent copies of the pre-optimization arithmetic and vector
    // selection, retained as a regression oracle rather than production code.
    fn legacy_score(bandit: &VerifiedCallRateBandit, index: usize) -> Option<f64> {
        let a = bandit.arms.get(index)?;
        if a.trials == 0 {
            return Some(f64::INFINITY);
        }
        let n = a.trials as f64;
        let t = bandit.arms.iter().map(|a| a.trials as f64).sum::<f64>();
        let k = bandit.arms.len() as f64;
        let log_bound = 8.0_f64.ln() + k.ln() + 2.0 * (t + 1.0).ln() - bandit.delta.ln();
        let radius = (log_bound / (2.0 * n)).sqrt();
        let upper = ((a.verified_successes + a.unknown) as f64 / n + radius).min(1.0);
        let lower =
            ((a.actual_calls as f64 / n) - (bandit.scenario_count as f64 - 1.0) * radius).max(1.0);
        Some(upper / lower)
    }

    fn legacy_choose(bandit: &VerifiedCallRateBandit, rng: &mut Rng) -> Option<usize> {
        if bandit.arms.is_empty() {
            return None;
        }
        let cold: Vec<_> = bandit
            .arms
            .iter()
            .enumerate()
            .filter(|(_, a)| a.trials == 0)
            .map(|(i, _)| i)
            .collect();
        if !cold.is_empty() {
            return Some(cold[rng.usize(cold.len())]);
        }
        let mut best = f64::NEG_INFINITY;
        let mut winners = Vec::new();
        for i in 0..bandit.arms.len() {
            let score = legacy_score(bandit, i)?;
            if score > best {
                best = score;
                winners.clear();
                winners.push(i);
            } else if score == best {
                winners.push(i);
            }
        }
        Some(winners[rng.usize(winners.len())])
    }

    #[test]
    fn choice_preserves_legacy_decisions_and_rng_words_through_paid_feedback() {
        for arms in [0, 1, 2, 7, 32] {
            for delta in [
                f64::from_bits(1),
                0.05,
                0.25,
                f64::from_bits(1.0_f64.to_bits() - 1),
            ] {
                for seed in [11, 29, 47, 63, 87, 109] {
                    for phase in 0..3 {
                        let mut bandit = VerifiedCallRateBandit::new(3, delta).unwrap();
                        for arm in 0..arms {
                            bandit.add_operator();
                            if phase == 0 {
                                continue;
                            }
                            for sample in 0..256 {
                                let divisor = if phase == 2 { 4 } else { 4 + arm % 4 };
                                let (status, cost) = if sample % divisor == 0 {
                                    (PhysicalStatus::VerifiedFeasible, 3)
                                } else if sample % 7 == 0 {
                                    (PhysicalStatus::NumericallyUnknown, 2)
                                } else {
                                    (PhysicalStatus::MeasuredInfeasible, 1)
                                };
                                bandit.observe_classified(arm, status, cost).unwrap();
                            }
                        }
                        let (mut actual, mut reference) = (Rng::new(seed), Rng::new(seed));
                        for sample in 0..2 * arms + 12 {
                            let expected = legacy_choose(&bandit, &mut reference);
                            let selected = bandit.choose(&mut actual);
                            assert_eq!(selected, expected, "arms={arms}, delta={delta}, seed={seed}, phase={phase}, sample={sample}");
                            assert_eq!(
                                actual.next_u64(),
                                reference.next_u64(),
                                "RNG consumption changed"
                            );
                            if let Some(arm) = selected {
                                let status = [
                                    PhysicalStatus::VerifiedFeasible,
                                    PhysicalStatus::MeasuredInfeasible,
                                    PhysicalStatus::NumericallyUnknown,
                                ][sample % 3];
                                let cost = if status == PhysicalStatus::VerifiedFeasible {
                                    3
                                } else {
                                    1 + sample % 3
                                };
                                bandit.observe_classified(arm, status, cost).unwrap();
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn optimistic_score_keeps_legacy_bits_at_confidence_and_counter_boundaries() {
        for count in [2, 3, 17] {
            for delta in [
                f64::from_bits(1),
                0.05,
                0.25,
                f64::from_bits(1.0_f64.to_bits() - 1),
            ] {
                let mut bandit = VerifiedCallRateBandit::new(count, delta).unwrap();
                let large = u64::MAX / count as u64;
                bandit.arms = vec![
                    PhysicalArm::default(),
                    PhysicalArm {
                        trials: 100,
                        verified_successes: 25,
                        unknown: 25,
                        actual_calls: 100 * count as u64,
                    },
                    PhysicalArm {
                        trials: large,
                        verified_successes: large / 4,
                        unknown: large / 5,
                        actual_calls: large * count as u64,
                    },
                    PhysicalArm {
                        trials: 1,
                        verified_successes: 0,
                        unknown: 1,
                        actual_calls: 1,
                    },
                    PhysicalArm {
                        trials: 200,
                        verified_successes: 1,
                        unknown: 0,
                        actual_calls: 199 + count as u64,
                    },
                ];
                for arm in 0..=bandit.arms.len() {
                    assert_eq!(
                        bandit.optimistic_score(arm).map(f64::to_bits),
                        legacy_score(&bandit, arm).map(f64::to_bits)
                    );
                }
            }
        }
    }
}
