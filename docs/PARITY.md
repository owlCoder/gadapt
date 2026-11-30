# Python reference parity

This document describes how the native Rust implementation of GAdapt relates to
the original Python implementation, what is guaranteed, which differences are
intentional, and how to run the parity check yourself. Companion to
[README.md](../README.md); the API reference is the rustdoc (crate overview at
the top of [src/lib.rs](../src/lib.rs)).

## 1. The reference

The reference is the original Python library
[bpzoran/gadapt](https://github.com/bpzoran/gadapt), frozen at commit
`f3126d47d405068ef8dd6a6163a7c285946faddd`. The pin — repository, commit, NumPy
version (`1.26.4`) and the expected number of original tests (`234`) — is
recorded in [parity/python-reference.json](../parity/python-reference.json).
The Rust port mirrors the public options and behavioral contracts of that
Python source; the mapping from Python constructor parameters to Rust `Options`
fields and types (`ParentSelection`, `Crossover`, `CrossoverProbabilityPolicy`,
`DiversityMetric`, `ExitCriterion`, `ConstraintMethod`, `CompensatoryMode`, …)
is one-to-one for the default flow.

## 2. What is guaranteed — and what is not

**Guaranteed: default call semantics.** With the default `Options`, the Rust
engine reproduces the Python reference's default behavior: the same default
values (`population_size = 32`, `keep_elitism_percentage = 50`,
`crossover_probability = 0.5` with the diversity-adapted probabilities clamped to
`[crossover_min_probability, crossover_max_probability] = [0.5, 1.0]`,
`exit_criterion = AverageCost` with `max_attempt_no = 2`, `timeout = 600 s`,
`constraint_penalty_weight = 1000.0`, and so on) and the same semantics for
parent selection, crossover, mutation, diversity tracking, constraint
handling, immigration/recovery, stopping, evaluation budgeting and caching.
This is checked directly, not only by test outcomes: the differential suite
(see section 4) compares Rust against the Python source on identical explicit
inputs across grids, selection pools, operators, stopping criteria and
constraint modes, and bit-level call-trace regression tests pin the default
objective-call sequence. Per-seed determinism also holds within Rust: a fixed
`options.seed` with a deterministic objective (and `timeout = None`) gives
the same sequence of objective calls and the same `RunResult` on every run.

**Not guaranteed:**

- **RNG stream identity with Python.** The Rust PRNG and its Box–Muller normal
  stream are *not* the same as Python's `random` module or NumPy's generators.
  No claim is made that identically seeded Rust and Python runs produce the
  same random draws or the same trajectory. Parity comparisons always use the
  same explicit random values on both sides instead.
- **Bit-identical arithmetic in every extreme case.** `f64` cannot represent
  arbitrary Python integers/floats or extended precision, and for extreme
  ranges Rust may use normalized arithmetic whose last bits differ (details in
  section 3).
- **Empirical equivalence.** Series of evaluation results and the optimization
  quality over classes of problems are a separate question; the parity harness
  uses small deterministic inputs and synthetic scenario sources, and makes no
  claim about search quality or speed.

In short: parity here means the *functional contract* of the default call
flow, not RNG-sequence identity and not a 100%-parity claim over all possible
inputs.

## 3. Intentional differences from Python

Each item below is a deliberate, documented deviation of the native port.

1. **Public API shape.** Rust uses a typed `Options` struct, `&[f64]` slices
   and `Result<_, GAError>`; Python's stringly-typed constructor arguments,
   deprecated aliases and dynamic subclassing of factory components belong to
   the Python API. Python's file logging corresponds to typed `RunEvent`
   listener callbacks in Rust, and `capture_initial_population` records the
   *admitted* initial requests (evaluated attempts or full cache hits), not
   the generated pre-cost population.
2. **Numeric contract.** `f64` does not represent all Python numbers. Python
   distinguishes an integer step `1` (zero decimal places) from a real step
   `1.0` (one decimal place); `GridPrecision::Step` (default) keeps the
   integral-step precision, while `GridPrecision::DecimalPlaces(n)`,
   `Variable::precision` and `GA::add_with_precision` express the real-step
   case. For extreme ranges the last bits may differ from Python due to
   normalized arithmetic. One deliberate numerical fix: a positive subnormal
   initial average parent-cost spread is scaled (by 2^128) so the exact ratio
   is preserved where Python's rounding collapses it to zero.
3. **Generation counting and decision order.** Rust counts completed
   generations *after* initialization, so Python's `exit_check="generations"`
   with a positive limit `n` maps to `number_of_generations = Some(n - 1)`
   (`Some(0)` evaluates only the initial population). Rust re-ranks the
   population stably and computes diversity over valid candidates only, while
   some Python coefficients also include scalar costs of failed evaluations.
   Tie-breaking at equal rank, the number of draws in composite selectors and
   the evaluation order of immigrants may differ. The epsilon-constraint
   schedule maps a Rust horizon `n` to progress `g / (n + 1)`.
4. **Validation and interruption.** Rust permits partial initialization when
   the budget is smaller than `population_size` and returns a typed status;
   Python's reliability mode requires a budget for full initialization. Rust
   reports failures as `Err(GAError)` (configuration is rejected before the
   first objective call); panics keep standard Rust semantics unless the
   opt-in `catch_objective_panics` converts them. An explicit zero gene-count
   disables regular gene mutation in Rust, where some Python selectors raise
   it to one. `ExitCriterion::RequestedCost` tracks a confirmed feasible
   objective, while `RequestedRankingCost` tracks the current scalar ranking
   cost like Python and reports feasibility separately.
5. **Scenario output.** The default violation aggregation is
   `ScenarioViolationAggregation::Maximum`; for a penalized scalar Python wrapper
   use `Sum` with the same penalty weight. An incomplete evaluation carries a
   separate ranking-surrogate field and never becomes a confirmed objective
   value. The counter split also differs in `Full` mode: the Python wrapper
   sets its screened-infeasible verdict only when the mode actually stops
   early, so a candidate with both a measured infeasibility and an unknown
   outcome is counted as numerically unknown there
   (`incomplete_numerically_unknown`), while the native summary counts it as
   `screened_infeasible_candidates`. Physical budget accounting requires the
   scenario evaluator to perform exactly one synchronous attempt per scenario
   behind an exclusive counter (a cached solve that does not advance the
   counter is rejected, as in the Python wrapper's "must charge exactly ONE
   true physical solve"); violating that contract stops the run as soon as
   it is detected.
6. **Budget and probe semantics.** By default the two legacy boundary probes
   (`probe_cost_function = true`) are charged to `max_evaluations`, and a
   budget below `population_size` is allowed (partial initialization). The
   opt-in `upstream_budget_semantics = true` switches to the exact upstream
   semantics: a budget below `population_size` is rejected and probes are
   skipped when a budget is set. `max_evaluations = None` means unlimited;
   `Some(0)` is rejected, whereas Python's `<= 0` means unlimited. In Python the
   evaluation cache exists only in reliability mode (`reliability_cache_evaluations`),
   where 20 consecutive generations without a new charged evaluation already exit the
   run (`no_new_evaluations`); the native `cache_evaluations` can also be combined with
   `ExitCriterion::Evaluations`, so there the same 20-generation streak without a
   charged evaluation terminates the run with `Termination::NoProgress` — with the
   cache on via cache hits, with the cache off when a generation attempts no
   evaluation at all (e.g. `keep_elitism_percentage = 100` with zero immigration,
   where no offspring is produced), which would otherwise never spend the budget.
   Cache keys are the raw `f64` bit patterns on both sides, so `+0.0` and `-0.0`
   are distinct cache entries (the Python reliability cache keys floats by
   `float.hex()`, which preserves signed zero); the duplicate-admission check
   inside a generation treats them as the same point.
8. **Mutation quota.** When `max_mutated_candidates` is `None`, the maximum number of
   mutated offspring per generation is
   `min(round(population_size * 0.5 * population_mutation_fraction), round(population_size * keep_elitism_percentage / 100) - immigration_number - 1)`
   with round-half-to-even and saturation at 0 — the same formula as the Python
   reference. The bound is `round(pop * pct / 100) - immigration - 1`, not
   `Options::keep_count()` (the elite count used for survival,
   `pop - round(pop * (1 - pct/100))`). Consequently, odd population sizes
   combined with immigration can make the quota 0 (`max_mutated_candidates =
   Some(0)` sets it explicitly). At quota 0 the composed offspring selectors
   (`ParentDiversity`/`Mixed`) mutate nothing, while the single parent
   selectors (`ParentStructuralDiversity`/`ParentCostDiversity`) still
   force-mutate offspring of identical parents under
   `must_mutate_for_same_parents` — the same selector-dependent rule as in
   Python (its composed selector returns an empty list at quota 0; its single
   parent-diversity selectors keep the identical-parents list), where the same
   degenerate quota is accepted silently. The per-offspring gene cap (`max_mutated_variables`,
   Python's `number_of_mutation_decision_variables`) is likewise not a hard
   bound in the duplicate-repair path of `ensure_unique_individuals`: both
   implementations replace it there with the repair limit (`attempt - 5` in
   Rust, `number_of_attempts - MUTATE_AFTER_ATTEMPT` in Python), so a repaired
   duplicate offspring can mutate more genes than the configured cap.
7. **Opt-in options without a Python counterpart.** These change behavior only
   when explicitly enabled; every default preserves the Python-compatible
   flow: `mixed_random_share` (fixed probability of taking the random branch
   at each `Mixed` resolution step), `columnar_selection_random` (in `Mixed`
   resolutions, replace only the guided columnar outcome with `Random` while
   keeping every RNG draw), `gene_count_bound = GeneCountBound::UncappedProportional`
   (proportional cap on the mutated gene count without the code bound),
   `cost_diversity_metric = DiversityMetric::LogStd` (sample standard
   deviation of log-transformed costs instead of the mean neighboring
   log-gap). Note that the default `LogRelative` cost diversity keeps a zero
   first-generation baseline at 0 for the rest of the run — the same rule as
   the Python reference's `log_relative` metric — while `AffineInvariant` and
   the native `LogStd` recover to 1.0 when a positive spread appears after a
   degenerate first generation. Native-only extensions include `evaluation_threads` (opt-in
   parallel batch evaluation with a bit-identical result for any thread
   count), `final_reevaluation`, and the `run_portfolio` two-arm portfolio. The
   portfolio treats non-finite objective values as failures everywhere — best
   tracking, CMA ranking, and final re-evaluation candidate selection — like the
   Python cost finder, which rejects a non-finite return as a failed evaluation
   (the candidate is marked unsuccessful with a maximal cost, never the best).

## 4. Running the parity check

From the repository root, with a Python interpreter that has the pinned NumPy
installed. The reference revision belongs to the maintainers' development history
and is not part of this repository; pass `--reference-remote` with a repository that
contains it. CI runs the Rust test suites only.

```sh
python parity/verify_python_parity.py --fetch-reference --reference-remote <remote-with-reference> \
  --report parity-report.json
```

What the script does:

- reads the pin from `parity/python-reference.json` and extracts the frozen
  Python commit into a temporary directory (`git archive`); `--fetch-reference`
  downloads the commit first if it is not present in the local Git database;
- refuses to run unless the installed NumPy equals the pinned `1.26.4`
  (`--numpy-version` checks an additional version explicitly without changing
  the pin);
- runs the **234 original unittest tests** of the frozen Python reference and
  expects exactly that count;
- runs the Rust differential suite
  (`cargo test --locked --test python_parity -- --ignored`), which executes
  **150 differential cases** against the exported Python source: discrete
  grids and rounding (48 points), mating-pool sizes, duplicate admission,
  columnar-diversity coefficients, stopping criteria, the epsilon schedule,
  crossover and mutation operators on continuous and discrete domains across
  seeds, constraint-handling reporting in standard and reliability mode, and
  scenario statistics (operator comparisons use identical explicit random
  values with a 2e-14 numerical tolerance — not RNG identity);
- writes a JSON report with the full commit SHA, platform, tool versions,
  SHA-256 hashes of all checked Rust/Python sources, working-tree state and
  complete outputs. An existing report file is never overwritten.

Python is needed only for this check; the library itself has no Python, NumPy
or interpreter dependency. If you already maintain an exported copy of the
reference, the narrower differential invocation is:

```sh
GADAPT_PYTHON=/path/to/python-with-numpy \
GADAPT_PYTHON_SOURCE=/path/to/exported-reference \
cargo test --locked --test python_parity -- --ignored
```

## 5. MSRV and test commands

The minimum supported Rust version is **1.70** (`rust-version` in
[Cargo.toml](../Cargo.toml)). Local checks:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --locked --release --all-targets
cargo test --locked --doc
RUSTDOCFLAGS='-D warnings' cargo doc --locked --no-deps
# MSRV 1.70 (e.g. via rustup or the official rust:1.70.0 image):
RUSTFLAGS='-D warnings' cargo +1.70.0 test --locked --all-targets
```
