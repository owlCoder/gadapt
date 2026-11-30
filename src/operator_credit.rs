//! Opt-in objective-reward UCB selection of mutation operators.
//! Offspring attribution is heuristic, not a causal effect of a single mutation.
use crate::credit::{PhysicalArmSummary, VerifiedCallRateBandit};
use crate::model::{Mutation, MutationOperatorPolicy, OperatorCreditSummary};
use crate::rng::Rng;
use crate::scenario::{ScenarioAssessment, ScenarioOutcome};
use crate::{GAError, MutationCredit, PhysicalStatus};
use std::collections::VecDeque;

struct Arm {
    kind: Mutation,
    selections: usize,
    observations: usize,
    rewarded: usize,
    withheld: usize,
    history: VecDeque<f64>,
}
impl Arm {
    fn mean(&self) -> f64 {
        if self.history.is_empty() {
            0.0
        } else {
            self.history.iter().sum::<f64>() / self.history.len() as f64
        }
    }
}
pub(crate) struct CreditBook {
    policy: MutationOperatorPolicy,
    arms: Vec<Arm>,
    window: usize,
    physical: Option<VerifiedCallRateBandit>,
    generation_means: Vec<f64>,
    generation_physical: Option<VerifiedCallRateBandit>,
    pub(crate) paired_baselines: usize,
    pub(crate) paired_incomplete: usize,
}
impl CreditBook {
    pub(crate) fn new(
        policy: MutationOperatorPolicy,
        window: usize,
        operators: &[Mutation],
    ) -> Self {
        Self {
            policy,
            window,
            physical: None,
            generation_means: Vec::new(),
            generation_physical: None,
            paired_baselines: 0,
            paired_incomplete: 0,
            arms: operators
                .iter()
                .copied()
                .map(|kind| Arm {
                    kind,
                    selections: 0,
                    observations: 0,
                    rewarded: 0,
                    withheld: 0,
                    history: VecDeque::with_capacity(window.min(1024)),
                })
                .collect(),
        }
    }
    pub(crate) fn use_call_rate(&mut self, scenario_count: usize) -> Result<(), GAError> {
        let mut bandit = VerifiedCallRateBandit::new(scenario_count, 0.05)?;
        for _ in &self.arms {
            bandit.add_operator();
        }
        self.physical = Some(bandit);
        Ok(())
    }

    pub(crate) fn physical_summary(&self) -> Option<Vec<PhysicalArmSummary>> {
        self.physical.as_ref().map(VerifiedCallRateBandit::summary)
    }

    /// Python selects all operators in a cohort before observing their
    /// evaluated offspring. Keep that feedback boundary while the native
    /// executor evaluates each offspring immediately for strict stopping.
    pub(crate) fn begin_generation(&mut self) {
        if self.policy == MutationOperatorPolicy::Ucb {
            self.generation_means.clear();
            self.generation_means
                .extend(self.arms.iter().map(Arm::mean));
        }
        self.generation_physical.clone_from(&self.physical);
    }

    pub(crate) fn choose(&mut self, rng: &mut Rng) -> (usize, Mutation) {
        let picked = match self.policy {
            MutationOperatorPolicy::UcbTrueCallRate => self
                .generation_physical
                .as_ref()
                .or(self.physical.as_ref())
                .and_then(|bandit| bandit.choose(rng))
                .expect("configured physical bandit"),
            MutationOperatorPolicy::Legacy | MutationOperatorPolicy::Uniform => {
                rng.usize(self.arms.len())
            }
            MutationOperatorPolicy::Ucb => {
                let mut cold_count = 0usize;
                let mut cold_choice = 0usize;
                for (i, a) in self.arms.iter().enumerate() {
                    if a.selections == 0 {
                        cold_count += 1;
                        if rng.usize(cold_count) == 0 {
                            cold_choice = i;
                        }
                    }
                }
                if cold_count > 0 {
                    cold_choice
                } else {
                    let total = self.arms.iter().map(|a| a.selections).sum::<usize>();
                    let mut top = f64::NEG_INFINITY;
                    let mut winner_count = 0usize;
                    let mut chosen = 0usize;
                    for (i, a) in self.arms.iter().enumerate() {
                        let mean = self
                            .generation_means
                            .get(i)
                            .copied()
                            .unwrap_or_else(|| a.mean());
                        let value =
                            mean + (2.0 * ((total + 1) as f64).ln() / a.selections as f64).sqrt();
                        if value > top {
                            top = value;
                            winner_count = 1;
                            chosen = i;
                        } else if value == top {
                            winner_count += 1;
                            if rng.usize(winner_count) == 0 {
                                chosen = i;
                            }
                        }
                    }
                    chosen
                }
            }
        };
        self.arms[picked].selections += 1;
        (picked, self.arms[picked].kind)
    }
    /// Each mutated variable attributes its latest operator, and the reward
    /// is split equally to avoid inflation when many genes are mutated.
    pub(crate) fn observe(
        &mut self,
        trace: &[(usize, usize)],
        actual_score: Option<f64>,
        reference_score: Option<f64>,
    ) {
        self.record_reward(trace, improvement(actual_score, reference_score));
    }

    pub(crate) fn observe_scenario(
        &mut self,
        trace: &[(usize, usize)],
        trial: Option<&ScenarioAssessment>,
        credit: MutationCredit,
        score_improvement: Option<f64>,
    ) -> Result<(), GAError> {
        let Some(trial) = trial.filter(|trial| !trace.is_empty() && trial.actual_calls > 0) else {
            self.record_reward(trace, None);
            return Ok(());
        };
        if let Some(bandit) = &mut self.physical {
            let [(_, arm)] = trace else {
                self.record_reward(trace, None);
                return Ok(());
            };
            bandit.observe_classified(*arm, trial.status, trial.actual_calls)?;
        }
        let reward = match (credit, trial.status) {
            (_, PhysicalStatus::NumericallyUnknown) => None,
            (MutationCredit::CensoredVerifiedPerCost, PhysicalStatus::VerifiedFeasible) => {
                Some(1.0 / trial.actual_calls as f64)
            }
            (MutationCredit::CensoredVerifiedPerCost, PhysicalStatus::MeasuredInfeasible) => {
                Some(0.0)
            }
            (MutationCredit::ScenarioFeasibility, PhysicalStatus::VerifiedFeasible) => {
                Some(0.75 + 0.25 * score_improvement.unwrap_or(0.0))
            }
            (MutationCredit::ScenarioFeasibility, PhysicalStatus::MeasuredInfeasible)
                if trial.fitness.is_some() =>
            {
                let mut maximum: f64 = 0.0;
                let mut sum = 0.0;
                let mut feasible = 0;
                for observation in &trial.observations {
                    if let Some(ScenarioOutcome::Measured { violation, .. }) = observation {
                        maximum = maximum.max(*violation);
                        sum += violation;
                        feasible += u32::from(*violation == 0.0);
                    }
                }
                let n = trial.actual_calls as f64;
                let coverage = f64::from(feasible) / n;
                let mean = sum / n;
                Some(0.5 * coverage + 0.125 / (1.0 + maximum) + 0.125 / (1.0 + mean))
            }
            _ => None,
        };
        self.record_reward(trace, reward);
        Ok(())
    }

    pub(crate) fn record_reward(&mut self, trace: &[(usize, usize)], reward: Option<f64>) {
        for &(_, arm) in trace {
            let a = &mut self.arms[arm];
            if let Some(value) = reward {
                let share = value / trace.len() as f64;
                if a.history.len() == self.window {
                    a.history.pop_front();
                }
                a.history.push_back(share);
                a.observations += 1;
                if share > 0.0 {
                    a.rewarded += 1;
                }
            } else {
                a.withheld += 1;
            }
        }
    }
    pub(crate) fn summary(&self) -> Vec<OperatorCreditSummary> {
        self.arms
            .iter()
            .map(|a| OperatorCreditSummary {
                operator: a.kind,
                selections: a.selections,
                observations: a.observations,
                rewarded: a.rewarded,
                withheld: a.withheld,
                recent_mean_reward: a.mean(),
            })
            .collect()
    }
}
pub(crate) fn improvement(actual: Option<f64>, reference: Option<f64>) -> Option<f64> {
    actual
        .zip(reference)
        .map(|(actual, reference)| ((reference - actual) / (1.0 + reference.abs())).clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rewards_are_not_multiplied_by_gene_count() {
        let mut book = CreditBook::new(
            MutationOperatorPolicy::Uniform,
            5,
            &[Mutation::Random, Mutation::Normal],
        );
        let (a, _) = book.choose(&mut Rng::new(9));
        book.observe(&[(0, a), (1, a)], Some(0.0), Some(1.0));
        let s = book.summary()[a].clone();
        assert_eq!(s.observations, 2);
        assert!((s.recent_mean_reward - 0.25).abs() < 1e-12);
    }
    #[test]
    fn credit_window_bounds_reward_entries_not_selections() {
        // Documented semantics of Options::mutation_credit_window: one deque
        // entry per rewarded mutated gene (not per selection), so a window of
        // 2 keeps the last two gene rewards while observations stays a
        // lifetime counter.
        let mut book = CreditBook::new(MutationOperatorPolicy::Uniform, 2, &[Mutation::Random]);
        let (a, _) = book.choose(&mut Rng::new(3));
        book.observe(&[(0, a), (1, a)], Some(0.0), Some(1.0)); // two entries of 0.25
        book.observe(&[(2, a)], Some(0.0), Some(1.0)); // one entry of 0.5, oldest dropped
        let s = book.summary()[a].clone();
        assert_eq!(s.selections, 1, "one selection ...");
        assert_eq!(s.observations, 3, "... but three per-gene entries");
        assert!((s.recent_mean_reward - 0.375).abs() < 1e-12);
    }

    #[test]
    fn unpaid_or_invalid_returns_are_withheld() {
        let mut book = CreditBook::new(
            MutationOperatorPolicy::Ucb,
            64,
            &[Mutation::Random, Mutation::Normal],
        );
        let (a, _) = book.choose(&mut Rng::new(17));
        book.observe(&[(0, a)], None, Some(1.0));
        let s = book.summary()[a].clone();
        assert_eq!(s.withheld, 1);
        assert_eq!(s.observations, 0);
    }

    #[test]
    fn ucb_uses_previous_generation_rewards_while_counting_current_choices() {
        let mut book = CreditBook::new(
            MutationOperatorPolicy::Ucb,
            1,
            &[Mutation::Random, Mutation::Normal],
        );
        for arm in &mut book.arms {
            arm.selections = 10;
        }
        book.arms[0].history.push_back(1.0);
        book.arms[1].history.push_back(0.9);
        book.begin_generation();
        assert_eq!(book.choose(&mut Rng::new(2)).0, 0);
        book.record_reward(&[(0, 0)], Some(0.0));
        assert_eq!(book.choose(&mut Rng::new(2)).0, 0);
        assert_eq!(book.summary()[0].recent_mean_reward, 0.0);
        book.begin_generation();
        assert_eq!(book.choose(&mut Rng::new(2)).0, 1);
    }

    #[test]
    fn physical_choices_use_a_generation_snapshot_without_hiding_new_paid_calls() {
        let mut book = CreditBook::new(
            MutationOperatorPolicy::UcbTrueCallRate,
            1,
            &[Mutation::Random, Mutation::Normal],
        );
        book.use_call_rate(3).unwrap();
        book.begin_generation();
        let first = book.choose(&mut Rng::new(2)).0;
        book.physical
            .as_mut()
            .unwrap()
            .observe_classified(first, PhysicalStatus::VerifiedFeasible, 3)
            .unwrap();
        assert_eq!(book.choose(&mut Rng::new(2)).0, first);
        assert_eq!(
            book.physical_summary().unwrap()[first].stats.actual_calls,
            3
        );
        book.begin_generation();
        assert_eq!(book.choose(&mut Rng::new(2)).0, 1 - first);
    }
}
