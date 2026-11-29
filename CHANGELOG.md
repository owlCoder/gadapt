# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). The version in `Cargo.toml` is `0.1.0` and has not been published yet, so everything below is unreleased.

## [Unreleased]

### Added

#### Native Rust port and parity with the Python reference

- Native Rust reimplementation of the GAdapt library as a dependency-free crate (`src/`, `Cargo.toml`). Typed public API: `GA` (`new`, `try_new`, `constrained`, `with_scenarios`, `execute`), `Options` (68 public fields), `Variable`, `RunResult`, `GAError`, `ExitCriterion`, and the `GeneticFactory` / `GeneticHooks` extension model covering initialization, immigration, ranking, diversity, parent/offspring/gene selection, crossover, mutation, compensatory mutation, operator credit, and stopping.
- Strict accounting of physical objective calls: the evaluation budget (`max_evaluations`), timeout, cache, probes, failed attempts, and paired evaluations are charged exactly; replacement admission requires a started evaluation or a full cache hit.
- Reliability options matching the Python reference: `reliability_mode`, `acceptable_cost`, `reliability_refresh_patience` / `reliability_refresh_percentage`, `reliability_restart_after_refreshes`, `stagnation_restart_patience`, `discrete_certification`, `cache_evaluations` (`src/model.rs`).
- Scenario objective evaluation via `ScenarioObjective` / `GA::with_scenarios` with full, fixed, and adaptive early-stop orders, an exclusive per-scenario attempt counter, and `ScenarioViolationAggregation` (default max, opt-in sum).
- Explicit discrete-grid precision: `GridPrecision` (`Step`, `DecimalPlaces(n)`), `Variable::precision`, `GA::add_with_precision`, reproducing both the Python integer-step and real-step rounding.
- Python-reference parity harness: frozen reference revision `f3126d47d405068ef8dd6a6163a7c285946faddd` with pinned NumPy in `parity/python-reference.json`, the runner `parity/verify_python_parity.py` (234 original Python tests plus 150 differential cases), and the differential test `tests/python_parity.rs`.
- Seeded RNG (`Options::seed`, `Rng`) and structured `RunEvent` telemetry; `capture_initial_population` for the admitted initial population.

#### Opt-in portfolio of GAdapt and CMA-ES

- New modules `src/portfolio.rs` and `src/cma.rs`, re-exported from `src/lib.rs`: `run_portfolio`, `PortfolioParams`, `PortfolioResult`, `PortfolioError`, and the step-wise `CmaState` (ask/tell CMA-ES on the unit cube with IPOP restarts). The two arms share one exact budget of `max_evaluations` physical objective calls; the objective is invoked only on the calling thread; arm panics surface as typed `PortfolioError::ArmPanic` / `PortfolioError::Panic`. `examples/portfolio.rs` and edge tests included. `PortfolioParams::s1_preset(seed, max_evaluations)` exposes a ready-made scheduler preset; `Default` is unchanged.

#### Opt-in selection and diversity options

- `Options::mixed_random_share: Option<f64>`: fixed share of the random branch at each of the five `Mixed` resolution steps; `None` (default) keeps the historical draws.
- `DiversityMetric::LogStd` as `cost_diversity_metric`: sample standard deviation of log-transformed costs instead of the mean adjacent log-gap.
- `Options::gene_count_bound: GeneCountBound` with `GeneCountBound::UncappedProportional`: a proportional upper bound on the mutated gene count; default `Code` keeps the code rule.
- `Options::columnar_selection_random: bool` (default `false`): in `Mixed` resolutions of the columnar components, replaces only the guided `ColumnarDiversity` outcome with `Random` while preserving the two-phase structure and every RNG draw.

#### Budget semantics of the original Python library, ported 2026-11-25 (`max_evaluations` / `ExitCriterion::Evaluations`)

- `ExitCriterion::Evaluations` (upstream `exit_check="evaluations"`): exit only on budget, timeout, exit callback, or a finite generation limit; requires `max_evaluations > 0`, otherwise `GAError::Configuration` before the first objective call.
- `RunResult::number_of_evaluations` and `RunResult::number_of_evaluations_per_generation` (cumulative per generation, aligned with the cost history).
- `Options::upstream_budget_semantics: bool` (default `false`, opt-in): rejects `max_evaluations < population_size` and skips the two probe calls when a budget is set, matching upstream.

#### Opt-in catching of objective panics

- `Options::catch_objective_panics: bool` (default `false`) and the new variant `GAError::ObjectivePanic { message, evaluations }`: when enabled, a panicking objective aborts the run with a typed error instead of propagating; the panicking call is charged to the budget and no further calls are made.

#### Opt-in final re-evaluation for noisy objectives

- `Options::final_reevaluation` and `PortfolioParams::final_reevaluation: Option<FinalReevaluation>` (`reserve_fraction`, `top_k`, `samples: Fixed(r) | SplitReserve`; default `None`) with the report `FinalReevaluationReport` in `RunResult::final_reevaluation` / `PortfolioResult::final_reevaluation`: the search stops at (1 − reserve)·B, the top-k unique individuals of the last generation (portfolio: top-k of all seen points) are re-evaluated inside the reserve, and the lowest mean wins; `max_evaluations` is never exceeded; rejected together with `discrete_certification`.

#### Opt-in parallel (batch) evaluation of expensive objectives (phase 1)

- `Options::evaluation_threads: Option<usize>` (default `None` = one thread = the historical sequential flow; `Some(1)` identical; `Some(0)` rejected before any objective call) and the shareable objective constructors `GA::new_shared` (`Fn(&[f64]) -> f64 + Sync`) / `GA::try_new_shared` (`Fn(&[f64]) -> Result<Fitness, String> + Sync`). With `Some(n)`, `n > 1`, and a shared callback, the initial population, the immigrants, each generation's offspring, and the opt-in `final_reevaluation` are evaluated in one `std::thread::scope` batch over at most `n` threads: contiguous index slices per thread, fixed result slots, results applied on the calling thread in index order. No new dependencies; MSRV 1.70 (`std::thread::scope` is stable since 1.63). For a fixed `seed` the `RunResult` is bit-identical for any `n`, and `max_evaluations` stays exact (each batch is cut to the remaining budget, every call charged upfront). Configurations where bit-identity is not guaranteed — a plain `FnMut` objective, scenario objectives, an independent evaluation counter, `mutation_operator_policy != Legacy`, `acceptable_cost` set — silently use the untouched sequential path. With `catch_objective_panics`, a worker panic returns the same `GAError::ObjectivePanic` as sequentially, with one documented difference: `evaluations` then counts the whole batch; without the opt-in the panic propagates out of `execute` after all scoped threads are joined. Tests: `tests/parallel_eval.rs`; example: `examples/parallel_objective.rs`. The portfolio is untouched (phase 2).

#### Opt-in parallel (batch) evaluation in the portfolio (phase 2)

- `run_portfolio_shared` (`Fn(&[f64]) -> f64 + Sync` objective), the parallel counterpart of `run_portfolio`, plus `PortfolioParams::evaluation_threads: Option<usize>` (default `None` = one thread = the historical sequential flow; `Some(1)` identical; `Some(0)` rejected before any objective call) and `PortfolioResult::evaluation_threads_used: usize`. With `Some(n)`, `n > 1`, and `run_portfolio_shared`, each CMA generation pending in the current scheduler slice is evaluated in one `std::thread::scope` batch over at most `n` threads (contiguous index slices per thread, fixed result slots, results applied on the calling thread in call order), and the opt-in `PortfolioParams::final_reevaluation` is batched the same way. A batch is cut at the scheduler slice and at the remaining budget exactly like the sequential loop, so the scheduler sees the same arm counters (`ga_calls`/`cma_calls`) and `max_evaluations` stays exact; `tell` still receives the complete generation. The GA arm keeps its sequential one-point-per-message channel. For a fixed `seed` the `PortfolioResult` is bit-identical for any `n` (tested for 1/2/4/8 threads, with and without `final_reevaluation`); a worker-thread panic becomes the same `PortfolioError::Panic` as sequentially. Plain `run_portfolio` (`FnMut` objective) ignores the option and reports `evaluation_threads_used = 1`. No new dependencies; MSRV 1.70. Tests: `tests/parallel_portfolio.rs`; example: `examples/parallel_portfolio.rs`. Adding the two public fields is source-breaking for struct literals without `..Default::default()`.

#### API reliability: fitness-kind/constraint consistency and evaluation-thread reporting

- New `RunResult` fields `evaluation_threads_used: usize` (the number of threads that actually evaluated objective calls in the run; `1` = the sequential path) and `evaluation_threads_fallback: Option<EvaluationThreadsFallback>` (new exported enum with variants `ObjectiveNotShareable`, `OperatorPolicyActive`, `AcceptableCostSet`): when `Options::evaluation_threads` requests more than one thread but the parallel batch path cannot be used, the sequential fallback is no longer silent — the run reports `evaluation_threads_used = 1` plus the reason. Evaluation behavior is unchanged (same code path, same bit-identical results).

### Changed

- **Behavior change at a fitness-kind mismatch:** an objective returning `Fitness::Constrained` while `Options::constraint_handling` is `None` (e.g. after `GA::constrained(...)` the whole `ga.options` was replaced with a struct that has `constraint_handling = None`), or returning `Fitness::Scalar` while `constraint_handling` is `Some(..)`, now aborts the run with `GAError::Configuration` and a message naming the mismatch and how to fix it. The mismatch is detected at the first objective call (the fitness kind is only known then); that call is charged to `max_evaluations` exactly as before and no further objective call is made after the error (on the parallel batch path of `evaluation_threads` the already dispatched batch completes, within the budget, and no later batch is sent). Previously every such evaluation was silently counted as invalid and the GA degenerated into a random search with `SolutionStatus::NoValidEvaluation` and no error. This applies to the sequential path, the parallel batch path (`evaluation_threads`) and the opt-in `final_reevaluation` alike; the default flow (`Fitness::Scalar` + `None`) is unchanged and bit-identical (hash tests unchanged). Tests: `tests/api_reliability_fixes.rs`; the one existing test that relied on the old silent behavior (`tests/integration.rs::scalar_fitness_cannot_falsely_certify_constrained_feasibility`) now asserts the configuration error.

- Configuration validation now runs before the first objective call through a shared `resolve_options` used by both `GA::execute` and `run_portfolio`; invalid effective options (e.g. `crossover_probability = 2.0`, tournament size larger than the dimension, paired credit without a counter) return `GAError::Configuration` with zero objective calls.
- The upstream package version bump (`setup.py` 0.5.5 to 0.5.6, upstream `436ade5`) is deliberately **not** ported; the Rust package stays at `0.1.0`.
- No default behavior of the existing GA flow was changed by any of the additions above; see Compatibility notes for the bit-identity guarantee.
- Portfolio overhead per evaluation reduced about 5–26× (d = 20 … 2) by a bounded `try_recv` spin before the blocking receive on the GA-arm channel, a lock-free shared best and reused buffers; the objective call sequence and results are bit-identical (`tests/portfolio_perf_hash.rs`).

### Fixed

- `ExitCriterion::Evaluations` combined with `cache_evaluations = true` now terminates with `Termination::NoProgress` after 20 consecutive generations in which every evaluation request was a cache hit, i.e. when the budget can no longer be spent; previously such a run with `timeout = None` and no finite `number_of_generations` never terminated (the only exits were the budget, which cache hits never charge, the timeout, the exit callback, or a generation limit). With the cache off (the default) the criterion is unchanged and the default flow stays bit-identical (trace-hash tests unchanged). Documented in the rustdoc of `ExitCriterion::Evaluations` and `Options::cache_evaluations` and in `docs/PARITY.md`; regression tests in `tests/code_review_findings.rs` (including the unchanged no-cache control case).
- Crate-internal `round_ties_even` (the MSRV-safe stand-in for `f64::round_ties_even`) now rounds exact negative halves to the even neighbor (`-0.5 -> -0.0`, `-1.5 -> -2.0`, `-2.5 -> -2.0`) instead of away from zero like `f64::round`. All current callers pass non-negative values, so no run behavior changes; unit tests pin both sides of zero.
- Four core bugs found by an independent audit: large-grid point counting now uses round-half-to-even, `+0.0`/`-0.0` are treated as a numeric tie in ranking, restart after refresh requires a non-zero refresh percentage, and a scenario request aborted before its first physical call is neither charged nor recorded.
- Parent structural diversity is now rounded with the same format/parse decimal rounding as Python `round(x, 8)` (round-half-to-even) instead of binary scaling, with unit and GA-level regression tests.
- Subnormal positive parent cost diversity no longer loses the ratio to a zeroed average (scaling by `2^128`), while genuinely constant costs keep the fallback rule.
- Discrete certification: point counting and the termination reason for an incomplete last scenario evaluation; replacements whose evaluation never started are no longer recorded; invalid tournament groups and stagnation limits are rejected before evaluations; invalid adapted genomes are rejected before objective calls.
- Public `GA::set_exit_callback` contract regression and phantom restart after shutdown fixed test-first.
- Portfolio fixes closing an independent code review (test-first): shutdown of the GA worker between reliability resamples, deterministic `seed_ga` snapshot through the scheduler channel, restart counting after join, CMA population/dimension caps, and richer `CmaState` input validation.
- `CmaState` non-finite fitness policy: all non-finite values (`-inf`, `+inf`, NaN of either sign) count as failure for ranking, `best_f`, and the generation history, mapped to `+inf`; ordering of finite values is unchanged.
- IPOP-CMA-ES reference authors corrected.
- Panic audit of the public API (new `tests/panic_audit.rs`, 21 probes): extreme and invalid `Options`/`Variable`/`PortfolioParams`/scenario/bandit/hook inputs are verified to surface as typed `GAError`/`PortfolioError` (none panicked; the tests guard against regressions), and `cma::jacobi` (public via `gadapt::cma`) gained the previously missing `# Panics` rustdoc for its invalid-input asserts; no default, signature, or valid-input behavior changed.

### Documentation

- Documented the zero-baseline rule of the default `DiversityMetric::LogRelative` cost diversity: a degenerate (all-equal) first generation keeps the coefficient at 0 for the whole run, exactly like the Python reference's `log_relative` metric, while `LogStd`/`AffineInvariant` recover to 1.0 when a spread appears later. Rustdoc of `DiversityMetric::LogRelative`, a comment at the guard in `src/diversity.rs`, a pinning unit test, and a note in `docs/PARITY.md`.
- Corrected the rustdoc of `Options::max_attempt_no` and `Options::ensure_unique_individuals`: `max_attempt_no` is only the stagnation patience of the `AverageCost`/`MinimumCost` exit criteria (the run ends with `Termination::Stagnation` after that many consecutive generations without improvement, non-reliability mode); the offspring-uniqueness retry count is fixed (15 mating / 10 mutation attempts) and not configurable, matching the Python reference where `max_attempt_no` is only read by the exit checkers. No behavior change.
- Documented the default population-mutation quota and its degenerate case: when `max_mutated_candidates` is `None` the effective maximum is `min(round(pop*0.5*fraction), round(pop*keep_elitism_percentage/100) - immigration_number - 1)` (ties to even, saturating at 0), the same formula as the Python reference — bounded by the elitist count `round(pop*pct/100)`, not by `Options::keep_count()`. With odd population sizes and immigration the quota is 0 and mutation is silently off for the whole run (parity, not a bug). Rustdoc of `Options::max_mutated_candidates`, a comment at the computation in `src/mutation.rs`, a pinning unit test, and a note in `docs/PARITY.md`.
- All public items are documented; `missing_docs` lint enabled.
- Rustdoc for the whole public API: crate-level overview (quick start, module map, opt-in options, budget and per-seed determinism guarantees, MSRV 1.70), doc comments on all public items, and 5 new doctests (`Rng::new`, `GA::new`/`constrained`/`try_new`/`execute`).
- Documentation: runnable examples for the main public types (`Options`, `RunResult`, `ExitCriterion`, `Fitness`, `ConstraintMethod`, `FinalReevaluation`, `Variable`, `GAError`, `GA::add`/`GA::with_scenarios`, `PortfolioParams`/`PortfolioResult`/`PortfolioError`/`PortfolioParams::s1_preset`, `CmaState`, `VerifiedCallRateBandit`).
- README sections (English) for building, the rustdoc workflow, evaluation budget, opt-in panic catching, and the opt-in stability portfolio.
- `docs/PARITY.md` documents the parity contract with the original Python library and the remaining intentional differences.
- The `rust` code blocks of `README.md` and `docs/GUIDE.md` are compiled and run as doctests (`#[cfg(doctest)]` `include_str!` includes in `src/lib.rs`; `cargo test --doc`), and the factual claims in the Markdown docs were audited against `src/` (`Options` has 68 public fields; `ScenarioViolationAggregation::Maximum`; rustdoc-coverage wording; hook-output validation timing).
- The `examples/microbench.rs` doc comment documents its optional CLI arguments: `cargo run --release --example microbench -- <reps> [--raw]` (`<reps>` timed repetitions per workload and seed, default `7`, median reported; `--raw` prints one CSV row per repetition). All 11 examples were run in Docker (`cargo run --locked --release --example <name>`, each twice) and their printed output was checked against their doc comments, `README.md`, and `docs/GUIDE.md`; no other documentation mismatch was found.

### Testing

- `tests/robustness_api.rs`: 27 integration tests over the public API — exact budget consumption (including `Some(0)` rejection and `ExitCriterion::Evaluations` spending exactly B in both budget-semantics modes), bit-per-seed determinism in-process, NaN/±inf/error/panic objectives charged without exceeding the budget, domain edges (fixed variables, discrete grids, ranges wider than `f64`), and the same guarantees for `run_portfolio`.
- `tests/objective_panic_opt_in.rs`: 11 tests for the opt-in panic catching — typed error with message and charged evaluations, propagation when disabled, panic at the first call / mid-run / in reliability mode, with and without probes, determinism before the panic.
- Portfolio tests `tests/portfolio.rs` and `tests/portfolio_edge.rs`, including a bit-identical best-so-far trace against a recorded reference trace on the unit cube.
- Bit-level trace hash tests pinning the default flow to recorded constants — `test_default_flow_call_sequence_bit_identical` (`src/engine.rs`) and `v2_default_call_trace_hashes_match_base_commit_a62bc94` (`src/v2_trace.rs`). Because the expected hashes were recorded with glibc libm, these tests are ignored on non-Linux targets (`#[cfg_attr(not(target_os = "linux"), ignore = ...)]`) and are a contract only on Linux.
- CI workflow: on ubuntu, macOS, and Windows — `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, debug/release/doc tests, and `RUSTDOCFLAGS='-D warnings' cargo doc --locked --no-deps`; a separate MSRV job on `rust 1.70.0` with `RUSTFLAGS=-D warnings`; the Python-parity harness (`parity/verify_python_parity.py`, Python 3.12, NumPy 1.26.4) is run by the maintainers against the pinned reference.
- `tests/options_fuzz.rs`: 3,671 randomized `Options` combinations (boundary values, NaN/∞, empty operator lists, huge populations) — no library panic, no budget overrun, invalid configurations rejected before the first call, per-seed determinism.

### Build

- `rust-version = "1.70"` declared in `Cargo.toml`; the library crate has no external dependencies.

### Compatibility notes

- The public enums are **not** `#[non_exhaustive]`, so the new variants added in this unreleased line are breaking changes for exhaustive `match` expressions in downstream code: `ExitCriterion::Evaluations`, `GAError::ObjectivePanic { .. }`, `DiversityMetric::LogStd`, and the new enum `GeneCountBound` (`Code` / `UncappedProportional`).
- New public fields in `Options` (`mixed_random_share`, `columnar_selection_random`, `gene_count_bound`, `upstream_budget_semantics`, `catch_objective_panics`, `evaluation_threads`, `final_reevaluation`), in `PortfolioParams` (`final_reevaluation`) and in `Variable` (`precision`) break struct-literal construction; use `..Default::default()` or the constructors, which keep their behavior.
- The default execution flow is bit-identical to the recorded baselines: the seeded trace-hash tests `test_default_flow_call_sequence_bit_identical` and `v2_default_call_trace_hashes_match_base_commit_a62bc94` (Linux, glibc libm) pass unchanged across all additions above; all new behavior is behind opt-in flags that default to the previous behavior.
