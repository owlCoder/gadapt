# GAdapt — native Rust self-adaptive genetic algorithm

GAdapt is a pure-Rust, dependency-free self-adaptive genetic algorithm library for minimizing bounded real-valued and step-quantized objectives under an exact, hard evaluation budget.

[![CI — Rust contracts](https://github.com/owlCoder/gadapt/actions/workflows/rust-tests.yml/badge.svg)](https://github.com/owlCoder/gadapt/actions/workflows/rust-tests.yml)
[![License](https://img.shields.io/badge/license-BSD--3--Clause-blue.svg)](LICENSE)
[![MSRV](https://img.shields.io/badge/MSRV-1.70-orange.svg)](Cargo.toml)

The crate is **not published on crates.io yet** (version `0.1.0`, unreleased — see [CHANGELOG.md](CHANGELOG.md)); install it as a Git dependency. It has no Python, NumPy, PyO3, or interpreter runtime dependency, no third-party crate dependencies (`Cargo.toml` has no `[dependencies]` section), and no `unsafe` code (`src/` contains none). The original Python implementation by [bpzoran/gadapt](https://github.com/bpzoran/gadapt) remains in the Git history: the frozen reference is commit `f3126d47d405068ef8dd6a6163a7c285946faddd`; see [Python reference parity](#python-reference-parity).

## Installation

Add GAdapt as a Git dependency in your `Cargo.toml`:

```toml
[dependencies]
gadapt = { git = "https://github.com/owlCoder/gadapt.git", branch = "main" }
```

The minimum supported Rust version is **1.70** (`rust-version` in [Cargo.toml](Cargo.toml)); the crate builds and its tests pass on `rust:1.70.0`.

## Quick start

Minimize the 10-D Rastrigin function under an exact budget of 4096 objective calls (this is [examples/rastrigin.rs](examples/rastrigin.rs), run it with `cargo run --example rastrigin`):

```rust
use gadapt::{ExitCriterion, GA};
use std::f64::consts::PI;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut ga = GA::new(|x: &[f64]| {
        10.0 * x.len() as f64
            + x.iter()
                .map(|v| v * v - 10.0 * (2.0 * PI * v).cos())
                .sum::<f64>()
    });
    for _ in 0..10 {
        ga.add(-5.12, 5.12, None)?; // min, max, step (None = continuous)
    }
    ga.options.seed = 20261117;
    ga.options.exit_criterion = ExitCriterion::Generations;
    ga.options.number_of_generations = Some(100);
    ga.options.max_evaluations = Some(4096);
    let result = ga.execute()?;
    println!("best objective: {:?}", result.best_objective);
    println!("best parameters: {:?}", result.result_values);
    println!("evaluations: {}", result.objective_evaluations);
    println!("status: {:?}", result.solution_status);
    Ok(())
}
```

Alternative objective shapes, all on the same `GA` type:

- **Constrained** — `GA::constrained(|x| (objective, violation))` returns an explicit nonnegative aggregate violation that is zero only when feasible; see [examples/constrained_design.rs](examples/constrained_design.rs).
- **Fallible** — `GA::try_new(|xs| -> Result<Fitness, String> { ... })`; callback errors and nonfinite evaluations are charged to the budget and rejected as invalid.
- **Scenario suites** — `GA::with_scenarios` with a finite `ScenarioObjective` and an independent physical call counter.

Every public item (`GA`, `Options`, `RunResult`, the policy enums, `cma`, `portfolio`, the scenario and credit adapters, `Rng`, the hook traits) has rustdoc (defaults, and `# Errors`/`# Panics` sections where applicable); the main types and entry points carry runnable doctests, and the `rust` code blocks in this file and in [docs/GUIDE.md](docs/GUIDE.md) are compiled and run by `cargo test --doc`. Build the docs with `cargo doc --no-deps --open`. The crate-level overview (module map, opt-in options, guarantees, MSRV) is at the top of [src/lib.rs](src/lib.rs).

## Features

- Bounded real-valued and step-quantized decision variables, with explicit grid precision (`GridPrecision::DecimalPlaces(n)`, `Variable::precision`, `GA::add_with_precision`).
- Population with selection (roulette, tournament, random, top-to-bottom), elitism, blending/uniform/differential/BLX crossover, and the random/normal/mixed/fixed-normal/cost-diversity-normal/extreme-pointed/adaptive-step mutations.
- Diversity tracking (columnar and cost metrics); mutation amount and intensity respond to population diversity.
- Constraint handling: penalty, adaptive penalty, feasibility rules, epsilon ranking.
- Controlled and adaptive immigration; optional stagnation-based restart retaining the verified incumbent.
- Deterministic seeded RNG with no ambient global RNG; optional evaluation cache (only for stationary, deterministic objectives).
- Hard actual-call budget with invalid-evaluation accounting and separate feasibility/quality status in `RunResult`.
- Reliability mode preserving the best evaluated feasible candidate, with optional exhaustive finite-grid certification (`discrete_certification`, proves absence only when all grid points were validly evaluated).
- Mutation operator credit policies (`Uniform`, `Ucb`, `UcbTrueCallRate`) and a verified-call-rate bandit.
- Scenario objectives with full / fixed-screening / adaptive-screening evaluation orders.
- Extension model `GeneticHooks` / `GeneticFactory` (`ga.set_hooks`, `ga.set_factory`), exit callback (`ga.set_exit_callback`) and structured event listener (`ga.set_event_listener`).
- Opt-in two-arm stability portfolio `gadapt::run_portfolio` (GAdapt + IPOP-CMA-ES over one shared exact budget) — see below.

## Guarantees

- **Exact evaluation budget.** With `options.max_evaluations = Some(B)`, the objective is never called more than `B` times; every call is charged, including calls that return an error or panic. `None` (default) means no limit. The budget applies regardless of `exit_criterion` — the run stops when the budget is used up or the criterion is met, whichever comes first (`result.termination_reason == Termination::EvaluationBudget`). `ExitCriterion::Evaluations` exits *only* on the budget (or timeout / exit callback / finite generation limit) and requires `max_evaluations` to be set, otherwise configuration validation fails before any objective call. By default the two legacy boundary probes (`probe_cost_function = true`) are charged as real calls; `options.upstream_budget_semantics = true` switches to the exact upstream semantics (budget below `population_size` rejected, probes skipped). Details: [docs/PARITY.md](docs/PARITY.md).
- **Determinism per seed.** For a fixed `options.seed` and a deterministic objective (and `timeout = None`), a run is reproducible: the same seed produces the same sequence of objective calls and the same `RunResult`. Integer RNG draws are platform-independent; no claim is made that the stream matches Python's `random`/NumPy. A wall-clock `timeout` is inherently non-deterministic. See [examples/reproducible_run.rs](examples/reproducible_run.rs).
- **Typed errors.** All failures are `GAError` (`Configuration`, `Evaluation`, `ObjectivePanic`), returned before or during `execute` — invalid configuration is rejected before any objective call.
- **Objective panic catching (opt-in).** `options.catch_objective_panics = true` converts an objective panic into `GAError::ObjectivePanic { message, evaluations }`: the panicking call is still charged to `max_evaluations` and no further call is made. Default `false` keeps the historical propagate-the-panic behavior; with the option enabled but no panic, the run is bit-identical to the default flow. Applies to plain, fallible, constrained, and scenario objectives.
- **No hidden I/O, no dependencies, no unsafe.** By default the objective runs only on the thread calling `GA::execute`; the crate performs no I/O and no threading on that path (the single opt-in exception is `evaluation_threads`, see the options table below), has zero crate dependencies, and contains no `unsafe` blocks.

## Examples

All examples are runnable with `cargo run --example <name>`:

| Example | What it shows | Command |
| --- | --- | --- |
| [rastrigin.rs](examples/rastrigin.rs) | 10-D Rastrigin under an exact evaluation budget — the quick start above | `cargo run --example rastrigin` |
| [constrained_design.rs](examples/constrained_design.rs) | `GA::constrained` with `(objective, violation)` and feasibility-rules vs penalty ranking | `cargo run --release --example constrained_design` |
| [early_stopping.rs](examples/early_stopping.rs) | `RequestedCost` target, external exit callback, wall-clock timeout, and reading `RunResult::termination_reason` | `cargo run --release --example early_stopping` |
| [reproducible_run.rs](examples/reproducible_run.rs) | Same seed reproduces the same call sequence and result; logging the configuration | `cargo run --release --example reproducible_run` |
| [orpd_tap_levels.rs](examples/orpd_tap_levels.rs) | Discrete control grids (transformer taps, generator set-points) modeled as step-quantized variables | `cargo run --release --example orpd_tap_levels` |
| [portfolio.rs](examples/portfolio.rs) | Opt-in stability portfolio on a rotated Rastrigin-like objective with the `PortfolioParams::s1_preset` scheduler preset | `cargo run --example portfolio` |
| [portfolio_budget.rs](examples/portfolio_budget.rs) | The two-arm portfolio under one exact shared budget, with the `ga_calls`/`cma_calls` split | `cargo run --release --example portfolio_budget` |
| [noisy_objective.rs](examples/noisy_objective.rs) | Noisy objective under one exact budget: plain GA vs GA and portfolio with opt-in `final_reevaluation`, with the true (noise-free) value of each returned point | `cargo run --release --example noisy_objective` |
| [parallel_objective.rs](examples/parallel_objective.rs) | Opt-in parallel evaluation (`GA::new_shared`, `options.evaluation_threads`) of a 1 ms objective on 1 vs 4 threads, with a bit-identical result check | `cargo run --release --example parallel_objective` |
| [parallel_portfolio.rs](examples/parallel_portfolio.rs) | Opt-in parallel evaluation in the portfolio (`run_portfolio_shared`, `PortfolioParams::evaluation_threads`): CMA generations in batches, same result for 1 and 4 threads | `cargo run --release --example parallel_portfolio` |
| [microbench.rs](examples/microbench.rs) | Local throughput measurement with a deterministic cheap objective | `cargo run --release --example microbench` |

## Opt-in options

The default configuration is the historical behavior; every public field of `Options` is documented with its default in the rustdoc of [src/model.rs](src/model.rs). The main opt-in switches:

| Option (`Options::…`) | What it does | Default |
| --- | --- | --- |
| `max_evaluations` | Exact cap on real objective calls; every call charged, including failed ones | `None` (unlimited) |
| `final_reevaluation_cma_means` | Portfolio only: distribution means of up to this many latest CMA restarts join the final re-evaluation candidates (same candidate count and budget) | `0` |
| `final_reevaluation_median` | Portfolio only: score each final re-evaluation candidate by the median of its samples instead of the mean (same candidates and budget) | `false` |
| `final_reevaluation` | Re-evaluate the `top_k` distinct final candidates within a reserved share of `max_evaluations` (for noisy objectives); report in `RunResult::final_reevaluation` / `PortfolioResult::final_reevaluation` | `None` |
| `elite_reevaluation` | For noisy objectives: evaluate the best `n` individuals once more at the start of every generation and rank each by all its measurements | `0` |
| `elite_reevaluation_on_noise` | Hold `elite_reevaluation` back until a repeated measurement differs: until then only the best individual is measured again, one call per generation | `false` |
| `median_of_repeats` | Combine repeated measurements (`elite_reevaluation`, `final_reevaluation`) by their median instead of the mean, for objectives that occasionally return grossly wrong values | `false` |
| `acceptable_cost` | Report `acceptable` / `Termination::AcceptableTarget` once a feasible candidate reaches this cost | `None` |
| `exit_criterion` | Stopping rule (`AverageCost`, `RequestedCost`, `RequestedRankingCost`, `Generations`, `Evaluations`, …) | `AverageCost` |
| `number_of_generations` | Generation cap; `Some(0)` evaluates only the initial population | `None` |
| `timeout` | Wall-clock deadline (non-deterministic across machines) | `Some(600 s)` |
| `seed` | Seed of the run's `Rng`; same seed + deterministic objective = same run | `42` |
| `reliability_mode` | Preserve the best evaluated feasible candidate; enables refresh/restart options (requires `max_evaluations` and `acceptable_cost`) | `false` |
| `discrete_certification` | Certify absence of an acceptable point over a fully classified finite grid (requires `reliability_mode`) | `false` |
| `reliability_refresh_patience` / `reliability_refresh_percentage` | Generations between refreshes of the worst cohort / percentage refreshed | `None` / `20.0` |
| `reliability_restart_after_refreshes` | Restart the run after this many refreshes | `None` |
| `stagnation_restart_patience` | Restart after this many generations without improvement | `None` |
| `cache_evaluations` | Cache repeated calls at identical points; cache hits are not charged (stationary deterministic objectives only) | `false` |
| `probe_cost_function` | Two legacy boundary probes; each consumes a real evaluation | `true` |
| `upstream_budget_semantics` | Upstream (`ef23cc7`) budget semantics: reject budget < population size, skip probes when budgeted | `false` |
| `catch_objective_panics` | Convert an objective panic into typed `GAError::ObjectivePanic` | `false` |
| `evaluation_threads` | Opt-in parallel batch evaluation with a shared objective (`GA::new_shared` / `GA::try_new_shared`, `Fn + Sync`): same seed gives a bit-identical `RunResult` for any thread count, budget stays exact; sequential fallback otherwise, reported in `RunResult::evaluation_threads_used` and `RunResult::evaluation_threads_fallback` | `None` (1 thread) |
| `capture_initial_population` | Record the admitted initial population in `RunResult::initial_population` | `false` |
| `constraint_handling` | `Penalty`, `AdaptivePenalty`, `FeasibilityRules`, `Epsilon` (auto-set to `FeasibilityRules` by `GA::constrained` and scenarios) | `None` |
| `constraint_penalty_weight` | Penalty weight for the penalty methods | `1000.0` |
| `mutation_operator_policy` | Operator selection over `mutation_operators`: `Legacy`, `Uniform`, `Ucb`, `UcbTrueCallRate` | `Legacy` |
| `mutation_operator_credit` / `mutation_credit_assignment` | Reward signal (`Objective`, scenario feasibility, censored verified-per-cost) / which evaluation gets the credit (`Offspring`, `Paired`) | `Objective` / `Offspring` |
| `compensatory_mutation` | Compensatory mutation mode (`Gated`, `Ungated`, `Permuted`, `Resample`); silently skipped unless there are at least 2 dimensions and `dimensions + 2` fully evaluated elites (`Gated` needs 6) | `None` |
| `ensure_unique_individuals` / `auto_unique_for_discrete` | Reject duplicate offspring / treat fully discrete sets as unique by default | `false` / `true` |
| `mixed_random_share` | Fixed share of the random branch at each `Mixed` resolution step | `None` (historical draws) |
| `columnar_selection_random` | In `Mixed` resolutions, replace only the guided columnar outcome with `Random`, keeping every RNG draw | `false` |
| `columnar_random_ties` | Order variables of equal columnar diversity at random in guided gene selection instead of by order of definition | `false` |
| `crossover_blx_alpha` | With `crossover = Crossover::Blx`: how far a child value can fall outside the parental values, as a fraction of their distance | `0.5` |
| `adaptive_step_random_probability` | With `Mutation::AdaptiveStep`: probability of drawing a value anywhere in the range instead of taking a step | `0.25` |
| `adaptive_step_min_success_rate` | With `Mutation::AdaptiveStep`: let the target success rate of the step widths fall from 1/5 to this value as the costs converge | `None` |
| `learned_coordinates_probability` | For correlated variables: probability that a mutated child is instead made by crossover and mutation along the principal axes of the successful steps. Continuous variables only, at least 2 | `0.0` |
| `saturation_reset` | After this many generations without a better best score, narrow the bounds of the continuous variables around the survivors, and restore them after as many generations | `None` |
| `same_parents_tolerance` | How far apart two parents may be and still count as the same (mean difference relative to the variable ranges) | `5e-9` |
| `offspring_mutation_selection` | Which children are mutated; `SameParents` takes the children of identical parents first and the rest at random | `ParentDiversity` |
| `gene_mutation_selection` | Which variables are mutated; with `Mutation::AdaptiveStep`, `StepWidth` prefers the variables with wide learned step widths | `Mixed` |
| `gene_count_bound` | Columnar-diversity upper bound for the mutated gene count: `Code` or `UncappedProportional` | `Code` |
| `cost_diversity_metric` / `columnar_diversity_metric` | Diversity metric; opt-in `DiversityMetric::LogStd` (sample standard deviation of log-transformed costs) | `LogRelative` |
| `adaptive_immigration_patience` (+ `_percentage`, `_diversity_threshold`) | Start adaptive immigration after this many stagnant generations | `None` (+ `20.0`, `0.25`) |
| `mutation_focus_generations` / `mutation_focus_exploration_probability` | Decay of the mutation focus over generations / exploration probability | `None` / `0.1` |
| `min_std_dev_decay_generations` | Decay of the normal-mutation std-dev bounds | `None` |
| `max_mutated_candidates` / `max_mutated_variables` | Caps on mutated offspring per generation / mutated genes per offspring | `None` / `None` |

Custom operator pipelines are configured through `mutation_operators`, the selection/sampling policies, and the `GeneticHooks` / `GeneticFactory` extension model; hook outputs must respect genome length, bounds, and the effective grid of each variable, otherwise the run aborts with `GAError::Configuration` (a hook used during initialization is rejected before any objective call).

## Stability portfolio (opt-in)

`gadapt::run_portfolio` is an opt-in two-arm portfolio: a GAdapt arm (with restarts) and an IPOP-CMA-ES arm share **one exact budget** of real objective calls, interleaved by a chunk scheduler that keeps a minimum call share (`share_min`) for the trailing arm. The default `GA` API is unchanged. Use it when the objective is rotated or ill-conditioned, or when tail stability of the result (how bad the returned solution can get across seeds) matters more than raw convergence speed. For noisy objectives the measure to add is `final_reevaluation`, with or without the portfolio. A ready-made scheduler preset is available as `PortfolioParams::s1_preset(seed, budget)`. Runnable examples: `cargo run --example portfolio` and `cargo run --release --example portfolio_budget`.

By default the objective receives points in the declared variable domain and is only ever called on the calling thread; both arms are always shut down and joined before returning, and panics become typed `PortfolioError`s. The same seed gives a bit-deterministic run when `ga_options.timeout` is `None`; a wall-clock timeout is inherently not bit-deterministic. Only continuous bounded variables are accepted; invalid GA options are rejected before the first call. For an expensive objective, `run_portfolio_shared` (objective `Fn + Sync`) with `PortfolioParams::evaluation_threads = Some(n)` additionally evaluates each CMA generation and the opt-in final re-evaluation in batches on `n` threads — same seed, bit-identical `PortfolioResult` for any `n`, exact budget, reported in `PortfolioResult::evaluation_threads_used` (`cargo run --release --example parallel_portfolio`). Contract details: the rustdoc of [src/portfolio.rs](src/portfolio.rs) and [docs/GUIDE.md](docs/GUIDE.md).

## Usage guide

See [docs/GUIDE.md](docs/GUIDE.md) for practical guidance: when to use a plain `GA` run and when the opt-in `run_portfolio`; small budgets and noisy objectives; `final_reevaluation` for stochastic objectives; parallel evaluation (`evaluation_threads`) for expensive objectives; constraints; the reliability guarantees (`max_evaluations`, `catch_objective_panics`, per-seed determinism); and minimal compile-checked examples.

## Python reference parity

The native port is checked against a frozen Python reference, commit `f3126d47d405068ef8dd6a6163a7c285946faddd`, with the NumPy version pinned in [parity/python-reference.json](parity/python-reference.json). Run the parity harness from the repo root with a Python that has the pinned NumPy installed. The reference revision belongs to the maintainers' development history and is not part of this repository, so the check is run by the maintainers (point `--reference-remote` at a repository that contains the commit); CI runs the Rust test suites.

```sh
python parity/verify_python_parity.py --fetch-reference --reference-remote <remote-with-reference> --report /tmp/gadapt-parity-report.json
```

The script extracts the frozen Python commit into a temporary directory, runs the 234 original tests and 150 differential cases (12 of them compare parent diversity with an exact rational ratio; six subnormal inputs intentionally deviate from Python's floating-point error, six scaled inputs match the source). The report contains tool versions, source hashes, and full outputs; an existing report is not overwritten. `--fetch-reference` allows downloading the commit if it is not available locally. Python is needed only for this check — the library itself never touches Python.

The default Rust flow is **bit-identical** to the recorded baseline: test `v2_trace::v2_default_call_trace_hashes_match_base_commit_a62bc94` ([src/v2_trace.rs](src/v2_trace.rs)) hashes (FNV-1a 64 over the bits) the full sequence of objective calls and results for five tasks and matches constants recorded before the opt-in mutation-mixture options were added (the commit named in the test predates this repository's published history); opt-in variants diverge from the default trace by design. The parity contract and the intentional numerical differences are in [docs/PARITY.md](docs/PARITY.md).

## Development

Local checks (mirrored by CI):

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --locked --release --all-targets
cargo test --locked --doc
RUSTDOCFLAGS='-D warnings' cargo doc --locked --no-deps
# MSRV, on the official image:
# docker run --rm -v "$PWD":/work -w /work rust:1.70.0 cargo test --locked --all-targets
```

The `rust` code blocks in `README.md` and `docs/GUIDE.md` are real doctests: `src/lib.rs` includes both files via `#[cfg(doctest)] #[doc = include_str!(...)]`, so `cargo test --locked --doc` compiles and runs them.

- **CI**: format + clippy + tests (debug/release/doc/rustdoc) on ubuntu, macOS and Windows; a dedicated MSRV 1.70.0 job.
- **Hash tests run only on Linux**: the bit-level trace hash tests (`src/v2_trace.rs`, `src/engine.rs`) record FNV-1a hashes of the exact objective-call sequence using glibc's libm; on macOS/Windows they are marked `ignore` (`#[cfg_attr(not(target_os = "linux"), ignore)]`) because libm can differ in the last bit of `ln`/`cos`/`exp`.

## Changelog

See [CHANGELOG.md](CHANGELOG.md) (Keep a Changelog format; everything is unreleased while the version is `0.1.0`).

## Citing

A paper describing the library is in preparation. If you use GAdapt, please cite the software itself via [CITATION.cff](CITATION.cff):

- this native Rust implementation: [github.com/owlCoder/gadapt](https://github.com/owlCoder/gadapt);
- the original Python GAdapt by bpzoran: [github.com/bpzoran/gadapt](https://github.com/bpzoran/gadapt) (BSD-3-Clause).

## License

BSD 3-Clause License, Copyright (c) 2023, bpzoran — see [LICENSE](LICENSE).
