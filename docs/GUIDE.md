# GAdapt user guide

Practical guidance for using this crate as a library: which configuration to
reach for, what the library guarantees, and minimal examples that compile
against the public API. Companion to [README.md](../README.md); the API
reference is the rustdoc (`cargo doc --no-deps --open`, crate overview at the
top of [src/lib.rs](../src/lib.rs)). Runnable versions of several examples
below live in [`examples/`](../examples/).

Everything in this guide that is a *guarantee* holds on every run by
construction (code contract, covered by `tests/`). Everything that is *advice*
("reach for X when Y") is general engineering guidance, not a measured claim.

## 1. Which configuration when

| Your situation | Reach for |
| --- | --- |
| Deterministic bounded objective, axis-aligned or mildly coupled; you want full control over every operator | Plain `GA` with your own `Options` (the defaults preserve the historical behavior; see the options table in [README.md](../README.md)) |
| Rotated or ill-conditioned objective (the landscape is squeezed along rotated axes), or you care about the **tail stability of the result** — how bad the returned solution can get across seeds or restarts — more than raw convergence speed | The opt-in two-arm portfolio `gadapt::run_portfolio` (a GAdapt arm with restarts + an IPOP-CMA-ES arm sharing **one exact budget**). The CMA arm adapts a full covariance, which is what closes the gap on rotated landscapes; the scheduler keeps a minimum call share (`share_min`) for the trailing arm so neither arm starves |
| Correlated or rotated continuous variables, staying with plain `GA` | `options.learned_coordinates_probability` (for example `0.5` to `0.8`): part of the mutated children is made along axes learned from successful steps. The axes take many calls to learn, so give it a budget of thousands of calls, and compare it against `0.0` on your objective: on separable multimodal objectives it can be worse |
| Very small evaluation budget (expensive simulator, few calls) | Plain `GA`, or a portfolio with a **shrunk warm-up**: the portfolio's round-robin warm-up (`2 * warm` calls) and chunk size are sized for larger budgets; at a few hundred calls a large share would go to warm-up. Reduce `warm`, `chunk`, and the GA-arm `population_size` before using `run_portfolio` at small budgets |
| Noisy / stochastic objective (measurements, simulators with noise) | Any configuration plus the opt-in `final_reevaluation` (section 3) — the single best *observed* value is a biased selection under noise, so re-evaluate the finalists and return the one with the lowest mean |
| Comparing against a modern DE variant (e.g. L-SHADE) | Run it externally — this crate does not ship one; the portfolio already contains a CMA-ES arm |
| Constrained problem | `GA::constrained` (section 5) or a penalty via `Options::constraint_handling` |

Rule of thumb: start with plain `GA` and an exact budget; switch to
`run_portfolio` when the objective is rotated/ill-conditioned or when you
specifically need a stable tail rather than the fastest average convergence.

## 2. Guarantees (code contract, every run)

- **Exact evaluation budget.** With `options.max_evaluations = Some(B)` the
  objective is never called more than `B` times; *every* call is charged,
  including calls that return an error, panic, or a non-finite value (those are
  rejected as invalid evaluations). `None` (default) means no limit. Invalid
  configurations are rejected with `Err(GAError::Configuration)` **before the
  first objective call**.
- **Determinism per seed.** For a fixed `options.seed`, a deterministic
  objective, and `timeout = None`, a run is reproducible: same seed → same
  sequence of objective calls and the same `RunResult`. A wall-clock `timeout`
  is inherently non-deterministic.
- **Typed errors.** All failures are `GAError` (`Configuration`, `Evaluation`,
  `ObjectivePanic`). With the opt-in `options.catch_objective_panics = true`,
  an objective panic becomes `GAError::ObjectivePanic { message, evaluations }`;
  the panicking call is still charged to the budget and no further call is made.
- **No hidden I/O, no dependencies, no `unsafe`.** Zero crate dependencies, no
  `unsafe` blocks, no I/O. On the default path the objective runs only on the
  thread calling `GA::execute`; the single opt-in exception is
  `evaluation_threads` (section 4).
- **No silent API traps.** A fitness kind that mismatches
  `options.constraint_handling` (e.g. `Fitness::Constrained` with
  `constraint_handling = None`, or `Fitness::Scalar` with `Some(..)`) aborts
  the run with `GAError::Configuration` at the first objective call: that call
  is charged to `max_evaluations` and no further call is made.

## 3. Final re-evaluation for noisy objectives (`final_reevaluation`)

Opt-in, for stochastic objectives where the best *observed* value overestimates
the true quality of the selected point.

```rust
use gadapt::{FinalReevaluation, FinalReevaluationSamples};

// Options::final_reevaluation, or PortfolioParams::final_reevaluation for the portfolio
let fr = FinalReevaluation {
    reserve_fraction: 0.10,               // share of the budget reserved (must be in (0, 1))
    top_k: 8,                             // distinct final candidates re-evaluated (>= 1)
    samples: FinalReevaluationSamples::SplitReserve, // or Fixed(r): exactly r samples each
};
assert!(fr.reserve_fraction > 0.0 && fr.reserve_fraction < 1.0 && fr.top_k >= 1);
```

**Contract** (both `GA` and `run_portfolio`):

- Requires `max_evaluations = Some(B)`. The reserve is
  `floor(reserve_fraction * B)`; the search phase runs on the remaining
  `B - reserve` calls and stops there.
- The `top_k` distinct best candidates of the final pool (plain GA: the final
  population after the last completed generation; portfolio: all points seen
  during the run) are re-evaluated through the objective inside the reserve;
  every call is charged — unless `cache_evaluations` is on and the point is
  already cached, in which case the sample is served from the cache for free
  (if every sample is a cache hit, the phase charges nothing and
  `RunWarning::FinalReevaluationAllCacheHits` is reported).
- `Fixed(r)` requires `top_k * r <= reserve`; `SplitReserve` splits the reserve
  evenly over the candidates actually re-evaluated (requires
  `reserve >= top_k`). Invalid combinations are rejected with
  `GAError::Configuration` before any objective call.
- The candidate with the **smallest mean** wins and is returned;
  `max_evaluations` is never exceeded. Cannot be combined with
  `discrete_certification`.
- The report is in `RunResult::final_reevaluation` /
  `PortfolioResult::final_reevaluation` (`FinalReevaluationReport`: `reserve`,
  `candidates`, `samples_per_candidate`, `evaluations`, `means`, `winner`,
  `winner_mean`). For the portfolio, when a winner exists, `best` /
  `best_point` describe the winner and `best` is its re-evaluated mean.
- Portfolio only: `PortfolioParams::final_reevaluation_cma_means = n` (default
  `0`) makes the distribution means of up to `n` latest CMA restarts candidates
  too. A mean averages over a whole generation but is never evaluated by the
  search, so without this option it cannot be returned. The means are listed
  first in the report and take places from the observed points: `top_k`, the
  samples per candidate, the budget and the search phase stay the same.
  For an objective with additive noise, `n = 4` is the recommended setting when
  the portfolio is used with `final_reevaluation`.
- Portfolio only: `PortfolioParams::final_reevaluation_median = true` (default
  `false`) scores each candidate by the median of its samples instead of their
  mean; the report's `means` and `winner_mean` then hold medians. Use it when
  the objective occasionally returns grossly wrong values. Candidates, samples,
  budget and search phase stay the same.
- With the option `None` (default) the run is bit-identical to the historical
  behavior.

Parameter guidance: keep `reserve_fraction` small (a few percent to ~10%);
larger reserves directly reduce the search budget. `top_k` in the single
digits to low teens is typical. With `SplitReserve` the per-candidate sample
count adapts to the reserve; with `Fixed(r)` you control it exactly.

### Noise during the search (`elite_reevaluation`, `median_of_repeats`)

The final re-evaluation can only choose among the finalists the search kept.
With elitism, an individual that once received a lucky measurement keeps its
place for the rest of the run, so under strong noise, and especially when some
measurements are grossly wrong, the final population can consist of such
points. `Options::elite_reevaluation = n` measures the best `n` individuals
again at the start of every generation and ranks each by all of its
measurements; `Options::median_of_repeats = true` combines them by the median
instead of the mean.

```rust
use gadapt::{ExitCriterion, FinalReevaluation, FinalReevaluationSamples, GA};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut ga = GA::new(|x: &[f64]| x.iter().map(|v| v * v).sum::<f64>());
    ga.add(-5.0, 5.0, None)?;
    ga.add(-5.0, 5.0, None)?;
    ga.options.max_evaluations = Some(5_000);
    ga.options.exit_criterion = ExitCriterion::Evaluations; // use the whole budget
    ga.options.elite_reevaluation = 16; // all elites of the default population
    ga.options.median_of_repeats = true; // for grossly wrong measurements
    ga.options.final_reevaluation = Some(FinalReevaluation {
        reserve_fraction: 0.10,
        top_k: 8,
        samples: FinalReevaluationSamples::SplitReserve,
    });
    let result = ga.execute()?;
    assert!(result.success);
    Ok(())
}
```

- The repeated calls come out of the same budget. On an objective without noise
  they are wasted, so leave the option off there.
- Use `final_reevaluation` as well: without it the returned point is still the
  best single measurement.
- The default stopping rule ends a run whose cost stops falling, which noise can
  trigger early; choose `exit_criterion` accordingly.
- `median_of_repeats` is the choice when some measurements can be grossly wrong
  (sensor faults, failed simulations). Under Gaussian noise alone the mean is
  the slightly more accurate estimate.
- Not supported with `cache_evaluations`, `reliability_mode` or a scenario
  objective. In the portfolio, `PortfolioParams::ga_options` carries both
  options to the genetic arm; `final_reevaluation_median` sets the final choice.

### Common random numbers for a simulation objective

If the objective is a stochastic simulation that takes a seed, the points that
are compared can be run on the same random numbers, so that their differences
are not drowned by the noise. `GeneticHooks::generation_start` is called before
any call of a generation, the repeated measurements of the elite included, and
`GeneticHooks::final_reevaluation_start` before the first call of the final
re-evaluation, where the samples of one finalist need different seeds:

```rust
use gadapt::{ExitCriterion, FinalReevaluation, FinalReevaluationSamples, GeneticHooks, GA};
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

/// The generation being made, and whether the final re-evaluation has begun.
#[derive(Default)]
struct Stage {
    generation: Cell<u64>,
    finals: Cell<bool>,
}

struct Announce(Rc<Stage>);

impl GeneticHooks for Announce {
    fn generation_start(&mut self, generation: usize) {
        self.0.generation.set(generation as u64);
    }

    fn final_reevaluation_start(&mut self) {
        self.0.finals.set(true);
    }
}

/// Stand-in for a simulator: one noisy replication of the cost of `x`.
fn simulate(x: &[f64], seed: u64) -> f64 {
    let shared = (seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 54) as f64 / 1024.0;
    x.iter().map(|v| v * v).sum::<f64>() + shared
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let stage = Rc::new(Stage::default());
    let inner = stage.clone();
    // Samples each finalist has had; the j-th sample of every finalist shares a seed.
    let mut samples: HashMap<Vec<u64>, u64> = HashMap::new();
    let mut ga = GA::new(move |x: &[f64]| {
        let seed = if inner.finals.get() {
            let key = x.iter().map(|v| v.to_bits()).collect();
            let j = samples.entry(key).or_insert(0);
            *j += 1;
            (1 << 32) + *j
        } else {
            inner.generation.get()
        };
        simulate(x, seed)
    });
    ga.set_hooks(Announce(stage.clone()));
    ga.add(-5.0, 5.0, None)?;
    ga.add(-5.0, 5.0, None)?;
    ga.options.max_evaluations = Some(5_000);
    ga.options.exit_criterion = ExitCriterion::Evaluations;
    ga.options.elite_reevaluation = 16;
    ga.options.elite_reevaluation_on_noise = true;
    ga.options.final_reevaluation = Some(FinalReevaluation {
        reserve_fraction: 0.10,
        top_k: 8,
        samples: FinalReevaluationSamples::SplitReserve,
    });
    let result = ga.execute()?;
    assert!(result.success);
    Ok(())
}
```

Seeds that change from generation to generation keep the search from fitting one
set of scenarios. The method helps only as far as the outputs of different points
under one seed move together.

## 4. Parallel evaluation of expensive objectives (`evaluation_threads`)

Opt-in batch evaluation for objectives that cost real time (simulators,
measurements, remote calls). The default `None` (or `Some(1)`) is the
historical sequential flow; `Some(0)` is rejected before any objective call.

**Plain GA.** Register a *shareable* objective with `GA::new_shared` (or
`GA::try_new_shared` for a fallible one) — the callback must be
`Fn(&[f64]) -> f64 + Sync` — and set `options.evaluation_threads = Some(n)`:

```rust
use gadapt::GA;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut ga = GA::new_shared(|x: &[f64]| {
        // expensive call, e.g. a simulator run
        x.iter().map(|v| v * v).sum::<f64>()
    });
    ga.add(-5.0, 5.0, None)?;
    ga.options.max_evaluations = Some(1_024);
    ga.options.evaluation_threads = Some(4);
    let result = ga.execute()?;
    assert_eq!(result.evaluation_threads_used, 4); // no fallback: shared objective, legacy policy
    Ok(())
}
```

**Portfolio.** `run_portfolio_shared(&objective, &variables, &params)` with
`params.evaluation_threads = Some(n)` batches each pending CMA generation (and
the opt-in final re-evaluation) on up to `n` threads.

**Bit-identity contract.** For a fixed `seed`, the `RunResult` /
`PortfolioResult` is **bit-identical for any thread count `n`** — only the
wall-clock time changes. The initial population, immigrants, each generation's
offspring, and the final re-evaluation are evaluated in one `std::thread::scope`
batch: contiguous index slices per thread, fixed result slots, results applied
on the calling thread in index order. The budget stays exact: each batch is cut
at the remaining budget and every call is charged upfront.

**Fallback reporting.** Configurations where bit-identity cannot be guaranteed
— a plain `FnMut` objective (`GA::new`/`GA::try_new`), scenario objectives, an
independent evaluation counter, a non-legacy `mutation_operator_policy`, or
`acceptable_cost` set — use the untouched sequential path. This is no longer
silent: `RunResult::evaluation_threads_used` reports the thread count that
actually evaluated calls (`1` = sequential), and
`RunResult::evaluation_threads_fallback` carries the reason
(`EvaluationThreadsFallback::{ObjectiveNotShareable, OperatorPolicyActive,
AcceptableCostSet}`). In the portfolio, plain `run_portfolio` (`FnMut`
objective) ignores the option and `PortfolioResult::evaluation_threads_used`
reports `1`.

**Objective requirements.** With `Some(n)`, `n > 1`, the objective may run on
up to `n` threads concurrently and must be a pure function of its point: no
reliance on call order, no thread-local state, no external mutation. A worker
panic with `catch_objective_panics` becomes the same typed error as
sequentially.

## 5. Constraints

```rust
use gadapt::{ConstraintMethod, GA};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // objective returns (value, violation); violation >= 0, zero only when feasible
    let mut ga = GA::constrained(|x: &[f64]| (x[0] * x[0], (1.0 - x[0]).max(0.0)));
    ga.add(-2.0, 3.0, None)?; // GA::constrained selects FeasibilityRules by default
    // ga.options.constraint_handling = Some(ConstraintMethod::Penalty); // or another method
    ga.options.max_evaluations = Some(1_000);
    let result = ga.execute()?;
    assert!(result.objective_evaluations <= 1_000);
    Ok(())
}
```

`ConstraintMethod` selects how violations combine with the objective for
ranking: `Penalty` (adds `constraint_penalty_weight * violation`),
`AdaptivePenalty`, `FeasibilityRules` (feasible always ranks first), `Epsilon`
(requires a finite `number_of_generations`). `GA::constrained` and
`GA::with_scenarios` set `FeasibilityRules` automatically. A returned fitness
kind that contradicts `options.constraint_handling` aborts the run with
`GAError::Configuration` at the first objective call (that call is charged,
no further call is made) — see the guarantees in section 2.

## 6. Minimal examples

Each snippet below is compiled and run by `cargo test --doc` (this guide is
included as doctests from `src/lib.rs`). Runnable versions
of some of them live in [`examples/`](../examples/).

**1. Plain GA under an exact budget** (runnable: [`examples/rastrigin.rs`](../examples/rastrigin.rs)):

```rust
use gadapt::{ExitCriterion, GA};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut ga = GA::new(|x: &[f64]| x.iter().map(|v| v * v).sum::<f64>()); // sphere
    for _ in 0..5 {
        ga.add(-5.12, 5.12, None)?; // min, max, step (None = continuous); repeat per dimension
    }
    ga.options.seed = 42; // same seed + deterministic objective = same run
    ga.options.exit_criterion = ExitCriterion::Evaluations;
    ga.options.max_evaluations = Some(4_096); // hard, exact cap on real objective calls
    let result = ga.execute()?;
    assert!(result.objective_evaluations <= 4_096);
    println!("best {:?} at {:?} ({} evaluations, {:?})",
        result.best_objective, result.result_values,
        result.objective_evaluations, result.termination_reason);
    Ok(())
}
```

**2. Stability portfolio under one shared exact budget** (runnable:
[`examples/portfolio.rs`](../examples/portfolio.rs),
[`examples/portfolio_budget.rs`](../examples/portfolio_budget.rs)):

```rust
use gadapt::{run_portfolio, PortfolioParams, Variable};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let d = 10;
    let mut objective = |x: &[f64]| x.iter().map(|v| v * v).sum::<f64>(); // sphere on [-5, 5]^d
    let variables: Vec<Variable> =
        (0..d).map(|_| Variable::new(-5.0, 5.0, None).unwrap()).collect();
    let mut params = PortfolioParams::default();
    params.seed = 42;
    params.max_evaluations = 4_000; // one exact budget shared by both arms
    // A ready-made scheduler preset is also available:
    // let params = PortfolioParams::s1_preset(42, 4_000);
    let result = run_portfolio(&mut objective, &variables, &params)?;
    assert!(result.evaluations <= params.max_evaluations);
    assert_eq!(result.ga_calls + result.cma_calls, result.evaluations);
    println!("best {:.6e}; GA {} calls, CMA {} calls",
        result.best, result.ga_calls, result.cma_calls);
    Ok(())
}
```

**3. Noisy objective with opt-in final re-evaluation:**

```rust
use std::cell::Cell;
use gadapt::{ExitCriterion, FinalReevaluation, FinalReevaluationSamples, GA};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let calls = Cell::new(0u64);
    let mut ga = GA::new(move |x: &[f64]| {
        calls.set(calls.get() + 1);
        let base: f64 = x.iter().map(|v| v * v).sum();
        let noise = (calls.get() as f64 * 0.618_033_988_749_895).fract() - 0.5; // stand-in for measurement noise
        base + noise
    });
    ga.add(-5.0, 5.0, None)?;
    ga.options.exit_criterion = ExitCriterion::Evaluations;
    ga.options.max_evaluations = Some(2_000);
    ga.options.final_reevaluation = Some(FinalReevaluation {
        reserve_fraction: 0.10,
        top_k: 8,
        samples: FinalReevaluationSamples::SplitReserve,
    });
    let result = ga.execute()?;
    assert!(result.objective_evaluations <= 2_000); // the budget is never exceeded
    if let Some(report) = &result.final_reevaluation {
        println!("re-evaluated {} candidates with {} calls; winner mean {:?}",
            report.candidates, report.evaluations, report.winner_mean);
    }
    Ok(())
}
```

**4. Parallel evaluation of an expensive objective (plain GA)** (runnable:
[`examples/parallel_objective.rs`](../examples/parallel_objective.rs)):

```rust
use gadapt::GA;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut ga = GA::new_shared(|x: &[f64]| {
        std::thread::sleep(std::time::Duration::from_millis(1)); // the expensive call
        x.iter().map(|v| v * v).sum::<f64>()
    });
    ga.add(-5.0, 5.0, None)?;
    ga.options.max_evaluations = Some(1_024);
    ga.options.evaluation_threads = Some(4); // opt-in; default None = sequential
    let result = ga.execute()?;
    // Same seed => bit-identical RunResult for any thread count; the budget stays exact.
    assert_eq!(result.evaluation_threads_used, 4);
    assert!(result.evaluation_threads_fallback.is_none());
    assert!(result.objective_evaluations <= 1_024);
    println!("done on {} thread(s)", result.evaluation_threads_used);
    Ok(())
}
```

**5. Parallel evaluation in the portfolio** (runnable:
[`examples/parallel_portfolio.rs`](../examples/parallel_portfolio.rs)):

```rust
use gadapt::{run_portfolio_shared, PortfolioParams, Variable};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let objective = |x: &[f64]| {
        std::thread::sleep(std::time::Duration::from_millis(1)); // the expensive call
        x.iter().map(|v| v * v).sum::<f64>()
    };
    let variables: Vec<Variable> =
        (0..5).map(|_| Variable::new(-5.0, 5.0, None).unwrap()).collect();
    let params = PortfolioParams {
        seed: 7,
        max_evaluations: 1_024,
        chunk: 64,  // small slices, so CMA generations are batched early
        warm: 32,   // short round-robin warm-up (the first 2 * warm calls alternate arms)
        evaluation_threads: Some(4),
        ..PortfolioParams::default()
    };
    let result = run_portfolio_shared(&objective, &variables, &params)?;
    assert_eq!(result.evaluation_threads_used, 4); // bit-identical result for any n
    assert!(result.evaluations <= 1_024);
    Ok(())
}
```

**6. Constrained objective:**

```rust
use gadapt::GA;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // minimize x^2 subject to x >= 1: violation = max(0, 1 - x)
    let mut ga = GA::constrained(|x: &[f64]| (x[0] * x[0], (1.0 - x[0]).max(0.0)));
    ga.add(-2.0, 3.0, None)?; // FeasibilityRules is selected automatically
    ga.options.max_evaluations = Some(1_000);
    let result = ga.execute()?;
    println!("best {:?} at {:?} ({:?})",
        result.best_objective, result.result_values, result.solution_status);
    Ok(())
}
```

## 7. Where to look next

- [README.md](../README.md): quick start, guarantees, the full opt-in options
  table, the stability portfolio, and the runnable examples table.
- The rustdoc (`cargo doc --no-deps --open`): every public item documented
  (defaults, `# Errors` / `# Panics` where applicable), runnable doctests on the
  main types and entry points, plus the doctests of [README.md](../README.md)
  and of this guide; crate overview at the top of
  [src/lib.rs](../src/lib.rs).
- [PARITY.md](PARITY.md): the native-vs-Python contract and the
  intentional differences.
- [CHANGELOG.md](../CHANGELOG.md): what changed and the compatibility notes.
