"""Emit deterministic reference cases from the checked-out Python baseline."""
import math
import random
import struct
from fractions import Fraction
from types import SimpleNamespace
from unittest.mock import patch

import numpy

from gadapt.ga import GA
from gadapt.ga_model.decision_variable import DecisionVariable
from gadapt.ga_model.variable_value import VariableValue
from gadapt.operations.cost_finding.sequential_scenario_budget_cost import (
    SequentialScenarioBudgetCost,
)
from gadapt.operations.decision_variable_update.variable_columnar_diversity_decision_variable_updater import (
    ColumnarDiversityDecisionVariableUpdater,
)
from gadapt.operations.candidate_solution_update.parent_diversity_candidate_solution_updater import (
    ParentDiversityCandidateSolutionUpdater,
)
from gadapt.utils import ga_utils


def bits(value):
    return struct.pack(">d", value).hex()


# Preserve the Python underflow artifact separately from the exact ratio.
# The scaled rows check source equivalence in the normal arithmetic domain;
# the tiny rows explicitly check Rust's documented numerical stabilization.
for units, parents in [
    ([0, 1, 1, 1], (0, 1)),
    ([0, 1, 3], (0, 1)),
    ([0, 1, 5, 5], (0, 1)),
    ([7, 8, 10], (0, 1)),
    ([-7, -6, -4], (0, 1)),
    ([-5, -1, 0, 0], (1, 2)),
]:
    for exponent in [0, 128]:
        quantum = math.ldexp(math.ulp(0.0), exponent)
        costs = [value * quantum for value in units]
        updater = ParentDiversityCandidateSolutionUpdater()
        updater.cost_diversity_in_initial_population = ga_utils.average_difference(costs.copy())
        raw = updater.calculate_parent_cost_diversity_coefficient(*[
            SimpleNamespace(cost_value=costs[index]) for index in parents
        ])
        exact = list(map(Fraction.from_float, costs))
        mean = (max(exact) - min(exact)) / (len(exact) - 1)
        expected = float(min(abs(exact[parents[0]] - exact[parents[1]]) / mean, 1))
        assert (raw != expected) if exponent == 0 else (raw == expected)
        print("parent-spread", exponent, ",".join(map(repr, costs)), *parents,
              bits(raw), bits(expected))


for low, high, step, budget, target, constrained in [
    (0.0, 0.3, 0.1, 4, 0.0, False),
    (-0.3, 0.31, 0.1, 7, -1.0, False),
    (0.0, 3e-6, 1e-6, 4, -1.0, True),
    (0.0, 0.3, 0.1, 4, -1.0, True),
]:
    calls = []

    def objective(x):
        value = x[0]
        calls.append(value)
        if constrained:
            if value == high:
                raise ValueError("invalid endpoint")
            return 1.0, float(value > low)
        return float(value != high)

    result = GA(
        cost_function=objective, reliability_mode=True,
        max_evaluations=budget, acceptable_cost=target,
        reliability_discrete_certify=True,
        constraint_handling="feasibility_rules" if constrained else None,
    )
    result.add(low, high, step)
    out = result.execute()
    assert out.discrete_search_applied
    print(" ".join([
        repr(low), repr(high), repr(step), str(budget), repr(target), str(int(constrained)),
        str(out.objective_evaluations), str(out.valid_objective_evaluations),
        str(int(out.discrete_absence_certified)), str(int(out.acceptable)),
        bits(out.result_values[0]), ",".join(map(bits, calls)),
        str(out.invalid_objective_evaluations), str(out.discrete_points_checked),
        str(out.discrete_space_size), str(int(out.discrete_space_exhausted)),
        out.termination_reason, bits(out.best_objective), bits(out.best_violation),
    ]))

# A Python generation cap includes the boundary check. N=2 runs one
# evolutionary generation after initialization.
for parents in [2, 3, 6, 9]:
    random.seed(42)
    numpy.random.seed(42)
    seen = []

    def bounded_objective(values):
        seen.append(tuple(values))
        return 1.0

    ga = GA(
        cost_function=bounded_objective, population_size=12,
        parent_selection="from_top_to_bottom", number_of_crossover_parents=parents,
        exit_check="generations", number_of_generations=2,
        crossover="differential", probe_cost_function=False,
    )
    ga.add(0.0, 1.0)
    ga.add(0.25, 0.25)
    result = ga.execute()
    assert result.success, result.messages
    assert all(0.0 <= x <= 1.0 and y == 0.25 for x, y in seen)
    print(f"mating {parents} {len(seen)} {bits(result.min_cost)}")

# The bounded uniqueness search falls back to a repeated genome when the
# domain contains exactly one point. A repeated live call can still improve.
calls = []


def one_point_objective(values):
    calls.append(values[0])
    return 0.0 if len(calls) == 5 else 1.0


ga = GA(
    cost_function=one_point_objective, population_size=4,
    ensure_unique_individuals=True, must_mutate_for_same_parents=False,
    exit_check="generations", number_of_generations=2,
    probe_cost_function=False, reliability_mode=True,
    max_evaluations=5, acceptable_cost=0.0,
)
ga.add(0.25, 0.25)
result = ga.execute()
assert result.acceptable
assert calls == [0.25] * 5
print(f"duplicates {result.objective_evaluations} {bits(result.best_objective)}")


class Member(list):
    is_immigrant = False


class Cohort(list):
    options = SimpleNamespace(reliability_monitor=object())


# Compare coefficients for independent fixtures without sharing a random stream.
ulp = math.ulp(0.0)
for metric, low, high, initial, subsequent in [
    ("linear", 0.0, 1.0, [0.0, 0.25, 0.75, 1.0], [0.25, 0.375, 0.625, 0.75]),
    ("linear", -1e308, 1e308, [-1e308, -5e307, 5e307, 1e308], [-5e307, -2.5e307, 2.5e307, 5e307]),
    ("log_relative", 0.0, 2.0, [0.0, 1.0, 1.0, 2.0], [0.0, 0.5, 0.5, 0.7]),
    ("log_relative", 0.0, 2 * ulp, [0.0, ulp, ulp, ulp], [ulp] * 4),
]:
    variable = DecisionVariable(0)
    variable.min_value = low
    variable.max_value = high
    updater = ColumnarDiversityDecisionVariableUpdater(metric)
    coefficients = []
    for values in [initial, subsequent]:
        updater.update_decision_variables(
            Cohort(Member([VariableValue(variable, x)]) for x in values)
        )
        coefficients.append(variable.columnar_diversity_coefficient)
    print("columnar", metric, repr(low), repr(high),
          ",".join(map(repr, initial)), ",".join(map(repr, subsequent)),
          *map(repr, coefficients))

calls = []


def constrained_cost(values):
    calls.append(values[0])
    return (-10.0, 1.0)


ga = GA(
    cost_function=constrained_cost, population_size=4, probe_cost_function=False,
    constraint_handling="penalty", constraint_penalty_weight=1.0,
    exit_check="requested", requested_cost=0.0,
)
ga.add(0.0, 1.0)
result = ga.execute()
assert result.success and not result.feasible
print("requested", len(calls), bits(result.min_cost), len(result.initial_population.candidate_solutions))

calls = []
ga = GA(
    cost_function=one_point_objective, population_size=4, probe_cost_function=False,
    exit_check="generations", number_of_generations=1,
)
ga.add(0.25, 0.25)
result = ga.execute()
assert result.success
print("initial-only", len(calls), bits(result.min_cost), len(result.initial_population.candidate_solutions))

calls = []


def synthetic_scenario(_, case):
    calls.append(case)
    cost, violation = {"a": (2.0, 0.25), "b": (6.0, 0.75)}[case]
    return {
        "converged": True,
        "feasible": violation == 0.0,
        "original_economic_cost": cost,
        "normalized_violation": violation,
    }


scenario_cost = SequentialScenarioBudgetCost(
    ["a", "b"], synthetic_scenario, lambda: len(calls), budget=2, penalty=4.0,
)
score = scenario_cost([0.0])
print("scenario-penalty", len(calls), bits(score))

from gadapt.ga_model.candidate_solution import CandidateSolution
from gadapt.operations.mutation.candidate_solution_mutation.composed_decision_variable_mutation_selector import (
    ComposedDecisionVariableMutationSelector,
)
from gadapt.operations.mutation.candidate_solution_mutation.random_decision_variable_mutation_selector import (
    RandomDecisionVariableMutationSelector,
)
from gadapt.operations.mutation.candidate_solution_mutation.strict_decision_variable_mutation_rate_determinator import (
    StrictDecisionVariableMutationRateDeterminator,
)
from gadapt.operations.mutation.candidate_solution_mutation.variable_columnar_diversity_decision_variable_mutation_selector import (
    VariableColumnarDiversityDecisionVariableMutationSelector,
)
from gadapt.operations.sampling.from_top_to_bottom_sampling import FromTopToBottomSampling


class CountingMutator:
    calls = 0

    def mutate(self, value):
        self.calls += 1
        value.value += 0.01


for kind in ["random", "columnar", "mixed"]:
    observed = []
    for seed in range(128):
        random.seed(seed)
        rate = StrictDecisionVariableMutationRateDeterminator()
        mutator = CountingMutator()
        random_selector = RandomDecisionVariableMutationSelector(rate, mutator)
        columnar_selector = VariableColumnarDiversityDecisionVariableMutationSelector(
            rate, mutator, FromTopToBottomSampling(),
        )
        if kind == "mixed":
            selector = ComposedDecisionVariableMutationSelector(rate, mutator)
            selector.append(random_selector)
            selector.append(columnar_selector)
        else:
            selector = random_selector if kind == "random" else columnar_selector
        candidate = CandidateSolution(1)
        for i in range(3):
            variable = DecisionVariable(i)
            variable.min_value = 0.0
            variable.max_value = 1.0
            variable.columnar_diversity_coefficient = 0.4
            candidate.append(VariableValue(variable, 0.25))
        selector.mutate(candidate, 3)
        observed.append(mutator.calls)
    print("gene-selectors", kind, min(observed), max(observed))

from gadapt.utils.affine_cost_diversity import affine_cost_diversity

initial = None
coefficients = []
for values in [[0.0, 0.0], [0.0, 100.0], [0.0, 1.0], [0.0, 0.0]]:
    coefficient, initial = affine_cost_diversity(values, initial)
    coefficients.append(coefficient)
print("affine-zero", *map(repr, coefficients), repr(initial))

calls = []


def failed_boundary(values):
    calls.append(values[0])
    if values[0] == 0.0:
        raise ValueError("lower boundary failed")
    return 1.0


ga = GA(
    cost_function=failed_boundary, population_size=4, reliability_mode=True,
    max_evaluations=8, acceptable_cost=0.0,
    exit_check="generations", number_of_generations=1,
)
ga.add(0.0, 1.0)
with patch.object(DecisionVariable, "make_random_value", return_value=0.5):
    result = ga.execute()
assert result.success
print("failed-probe", result.objective_evaluations, ",".join(map(bits, calls)))

from gadapt.operations.candidate_solution_update.base_candidate_solution_updater import (
    BaseCandidateSolutionUpdater,
)

# Paired trials need independently metered probes and no uniqueness retries.
for kind in ["missing-counter", "uniqueness"]:
    kwargs = dict(
        cost_function=lambda _: 1.0,
        mutation_operator_policy="uniform", mutation_credit_assignment="paired",
        ensure_unique_individuals=False, number_of_mutation_decision_variables=1,
        candidate_solution_mutation="random",
    )
    if kind == "uniqueness":
        kwargs.update(mutation_evaluation_counter=lambda: 0, ensure_unique_individuals=True)
    try:
        GA(**kwargs)
    except ValueError:
        print("paired-configuration", kind, "rejected")
    else:
        raise AssertionError("unsafe paired configuration accepted")

# Python starts at generation zero and includes the initial exit boundary in
# the declared generation limit. Compare both initialization and the next step.
for limit in [1, 4, 10]:
    for phase in ([0] if limit == 1 else [0, 1]):
        checks = []

        def stop_epsilon():
            checks.append(True)
            return len(checks) > phase

        ga = GA(
            cost_function=lambda values: (-values[0], values[0]),
            population_size=4, probe_cost_function=False,
            constraint_handling="epsilon", number_of_generations=limit,
            exit_function=stop_epsilon, number_of_mutation_candidate_solutions=0,
            must_mutate_for_same_parents=False, crossover="differential",
            crossover_probability=0.0, parent_selection="from_top_to_bottom",
        )
        ga.add(0.0, 2.0)
        with patch.object(DecisionVariable, "make_random_value", side_effect=[0.05, 0.25, 1.0, 2.0]):
            result = ga.execute()
        assert result.success, result.messages
        print("epsilon-initial", limit, phase, repr(result.min_cost), repr(result.best_violation))

for method in ["penalty", "adaptive_penalty", "feasibility_rules", "epsilon"]:
    for reliability in [False, True]:
        pairs = [(10.0, 1.0), (-10.0, 1.0), (20.0, 2.0), (30.0, 3.0)]
        ga = GA(
            cost_function=lambda values: pairs[int(values[0])], population_size=4,
            probe_cost_function=False, constraint_handling=method, constraint_penalty_weight=2.0,
            number_of_generations=4, exit_function=lambda: True,
            reliability_mode=reliability, max_evaluations=8 if reliability else None,
            acceptable_cost=-1000.0 if reliability else None,
        )
        ga.add(0.0, 3.0, 1.0)
        with patch.object(DecisionVariable, "make_random_value", side_effect=[0.0, 1.0, 2.0, 3.0]):
            result = ga.execute()
        assert result.success and not result.feasible, result.messages
        print("constraint-tie", method, int(reliability), repr(result.min_cost), repr(result.best_objective),
              repr(result.best_violation), repr(result.result_values[0]))
from gadapt.operations.crossover.blending_crossover import BlendingCrossover
from gadapt.operations.crossover.uniform_crossover import UniformCrossover
from gadapt.operations.crossover.differential_crossover import DifferentialCrossover
from gadapt.operations.crossover.fixed_crossover_probability_determinator import (
    FixedCrossoverProbabilityDeterminator,
)


class ExplicitDraws:
    """Shared deterministic inputs for individual operator comparisons."""

    def __init__(self, seed):
        self.state = seed
        self.normal_spare = None

    def next_u64(self):
        mask = (1 << 64) - 1
        self.state ^= self.state >> 12
        self.state ^= (self.state << 25) & mask
        self.state ^= self.state >> 27
        return (self.state * 0x2545F4914F6CDD1D) & mask

    def unit(self):
        return (self.next_u64() >> 11) / (1 << 53)

    def randint(self, low, high):
        return low + ((self.next_u64() * (high - low + 1)) >> 64)

    def choice(self, sequence):
        bound = len(sequence)
        threshold = ((1 << 64) - bound) % bound
        while True:
            product = self.next_u64() * bound
            if (product & ((1 << 64) - 1)) >= threshold:
                return sequence[product >> 64]

    def normal(self):
        if self.normal_spare is not None:
            value, self.normal_spare = self.normal_spare, None
            return value
        u = max(1.0 - self.unit(), float.fromhex("0x1p-1022"))
        theta = 2.0 * math.pi * self.unit()
        radius = math.sqrt(-2.0 * math.log(u))
        self.normal_spare = radius * math.sin(theta)
        return radius * math.cos(theta)


rows = [
    [0.0, 0.25, 1.0], [1.0, 0.75, 0.0],
    [0.5, 0.5, 0.25], [0.75, 0.0, 0.5],
    [0.25, 1.0, 0.75], [0.0, 0.0, 0.0],
]
for kind, implementation, pool_size, step in [
    ("blending-real", BlendingCrossover, 4, None),
    ("blending-grid", BlendingCrossover, 4, 0.25),
    ("uniform-real", UniformCrossover, 4, None),
    ("uniform-grid", UniformCrossover, 4, 0.25),
    ("differential-small", DifferentialCrossover, 4, None),
    ("differential-donors", DifferentialCrossover, 6, 0.25),
]:
    for seed in [11, 29, 47]:
        draws = ExplicitDraws(seed)
        variables = []
        for i in range(3):
            variable = DecisionVariable(i)
            variable.min_value = 0.0
            variable.max_value = 1.0
            variable.step = step
            variables.append(variable)
        candidates = []
        for row in rows[:pool_size]:
            candidate = CandidateSolution(1)
            candidate.candidate_solution_generation = 1
            for variable, value in zip(variables, row):
                candidate.append(VariableValue(variable, value))
            candidates.append(candidate)
        population = SimpleNamespace(
            candidate_solutions=candidates, population_generation=1,
            options=SimpleNamespace(crossover_probability=0.6),
        )

        def donors(sequence, size):
            assert size == 4 and len(sequence) == pool_size - 2
            picked = []
            while len(picked) < size:
                index = draws.randint(0, pool_size - 1)
                if index >= 2 and index not in picked:
                    picked.append(index)
            return [candidates[index] for index in picked]

        operator = implementation(
            BaseCandidateSolutionUpdater(), None, FixedCrossoverProbabilityDeterminator(),
        )
        with patch("random.random", draws.unit), patch("random.randint", draws.randint), \
                patch("random.uniform", lambda low, high: low + (high - low) * draws.unit()), \
                patch("random.sample", donors):
            offspring = operator._mate_pair(candidates[0], candidates[1], population)
        print("operator-pair", kind, seed, pool_size,
              "none" if step is None else repr(step),
              *[",".join(repr(value.value) for value in child) for child in offspring])

from gadapt.operations.mutation.decision_variable_mutation.random_decision_variable_mutator import (
    RandomDecisionVariableMutator,
)
from gadapt.operations.mutation.decision_variable_mutation.extreme_pointed_decision_variable_mutator import (
    ExtremePointedDecisionVariableMutator,
)
from gadapt.operations.mutation.decision_variable_mutation.normal_distribution_decision_variable_mutator import (
    NormalDistributionDecisionVariableMutator,
)
from gadapt.operations.mutation.decision_variable_mutation.normal_distribution_variable_columnar_diversity_decision_variable_mutator import (
    NormalDistributionVariableColumnarDiversityDecisionVariableMutator,
)
from gadapt.operations.mutation.decision_variable_mutation.normal_distribution_cost_diversity_decision_variable_mutator import (
    NormalDistributionCostDiversityDecisionVariableMutator,
)

# Compare each primitive under shared draws, independently of gene selection.
for kind in ["random", "fixed-normal", "column-normal", "cost-normal", "extreme"]:
    for step in [None, 0.25]:
        for seed in [2, 11, 47]:
            draws = ExplicitDraws(seed)
            variable = DecisionVariable(0)
            variable.min_value = 0.0
            variable.max_value = 1.0
            variable.step = step
            variable.columnar_diversity_coefficient = 0.4
            if kind == "random":
                mutator = RandomDecisionVariableMutator()
            elif kind == "fixed-normal":
                mutator = NormalDistributionDecisionVariableMutator()
            elif kind == "column-normal":
                mutator = NormalDistributionVariableColumnarDiversityDecisionVariableMutator()
            elif kind == "cost-normal":
                mutator = NormalDistributionCostDiversityDecisionVariableMutator(lambda: lambda: 0.2)
            else:
                mutator = ExtremePointedDecisionVariableMutator()
            value = VariableValue(variable, 0.5)
            with patch("random.uniform", lambda low, high: low + (high - low) * draws.unit()), \
                    patch("random.randint", draws.randint), \
                    patch("random.getrandbits", lambda _: int(draws.unit() < 0.5)), \
                    patch("random.choice", lambda sequence: sequence[int(draws.unit() < 0.5)]), \
                    patch("numpy.random.randint", lambda low, high: draws.randint(low, high - 1)), \
                    patch("numpy.random.uniform", lambda low, high: low + (high - low) * draws.unit()), \
                    patch("numpy.random.normal", lambda mean, std: mean + draws.normal() * std):
                mutator.mutate(value)
            print("operator-mutation", kind, seed, "none" if step is None else repr(step), repr(float(value.value)))

from gadapt.operations.mutation.decision_variable_mutation.verified_call_rate_bandit import (
    VerifiedCallRateBandit,
)

for scenario_count in [2, 3, 17]:
    for delta in [0.05, 0.25]:
        bandit = VerifiedCallRateBandit(scenario_count, delta)
        for _ in range(3):
            bandit.add_operator()
        draws = ExplicitDraws(19)
        with patch("random.choice", draws.choice):
            cold_choices = [bandit.choose() for _ in range(24)]
        cold_tail = draws.next_u64()
        for i in range(600):
            status = ["verified_feasible", "measured_infeasible", "numerically_unknown"][i % 7 % 3]
            actual = scenario_count if status == "verified_feasible" else 1 + i % scenario_count
            bandit.observe(i % 3, status, actual)
        draws = ExplicitDraws(29)
        with patch("random.choice", draws.choice):
            warm_choices = [bandit.choose() for _ in range(24)]
        warm_tail = draws.next_u64()
        print("call-rate", scenario_count, repr(delta), *[
            ",".join(map(str, [arm["trials"], arm["verified_successes"], arm["unknown"], arm["actual_calls"],
                                arm["certified_success_per_true_call"], arm["optimistic_score"]]))
            for arm in bandit.summary()
        ], ",".join(map(str, cold_choices)), f"{cold_tail:016x}",
              ",".join(map(str, warm_choices)), f"{warm_tail:016x}")

# Decimal grid rounding near ties is compared bit-for-bit with Python round,
# including cases where multiplication by 10**digits would round twice.
for low, step in [
    (2.675, 0.01),
    (math.nextafter(2.675, -math.inf), 0.01),
    (math.nextafter(2.675, math.inf), 0.01),
    (-2.675, 0.01),
    (math.nextafter(-2.675, -math.inf), 0.01),
    (math.nextafter(-2.675, math.inf), 0.01),
    (0.045, 0.01), (-0.045, 0.01),
    (math.nextafter(0.5, 0.0), 1.0),
    (math.nextafter(-0.5, 0.0), 1.0),
    (0.1234567890123455, 1e-15),
    (-0.1234567890123455, 1e-15),
    (123456789012.45, 0.1), (-123456789012.45, 0.1),
    (1.25e-5, 1.2e-5), (-1.25e-5, 1.2e-5),
]:
    high = low + step * 8
    variable = DecisionVariable(0)
    variable.min_value, variable.max_value = low, high
    for index in [0, 1, 3]:
        # Rust's existing integral-step contract uses integer precision. Python
        # distinguishes int(1) from float(1.0), so retain both source results.
        variable.step = int(step) if step.is_integer() else step
        with patch("numpy.random.randint", return_value=index):
            value = variable.make_random_value()
        variable.step = step
        with patch("numpy.random.randint", return_value=index):
            float_step_value = variable.make_random_value()
        print("rounded-grid", repr(low), repr(high), repr(step), index,
              bits(float(value)), bits(float(float_step_value)), variable.decimal_places)
