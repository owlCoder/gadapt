//! Noisy objective and the opt-in final re-evaluation (`final_reevaluation`).
//!
//! The same task is solved three times under one exact budget of real
//! objective calls: a plain [`GA`], a [`GA`] with [`Options::final_reevaluation`],
//! and [`run_portfolio`] with [`PortfolioParams::final_reevaluation`]. The
//! objective is noisy: every call adds a deterministic Gaussian noise drawn
//! from a small splitmix64 PRNG implemented in this example (no dependencies),
//! so re-evaluating the same point yields fresh noise. For each run the *true*
//! (noise-free) value of the returned point is printed, next to the report of
//! the re-evaluation phase when the option is enabled. `max_evaluations` is
//! never exceeded.
//!
//! Run with: `cargo run --release --example noisy_objective`
use gadapt::{
    run_portfolio, ExitCriterion, FinalReevaluation, FinalReevaluationReport,
    FinalReevaluationSamples, GAError, PortfolioParams, RunResult, Variable, GA,
};
use std::f64::consts::PI;

const D: usize = 5;
const BUDGET: usize = 4_000;
const SEED: u64 = 20261128;
const NOISE_SCALE: f64 = 1.0;

/// Noise-free task: D-dimensional sphere on [-5.12, 5.12]^D.
fn sphere(x: &[f64]) -> f64 {
    x.iter().map(|v| v * v).sum()
}

/// splitmix64 PRNG for the deterministic noise; no dependencies.
struct SplitMix64 {
    state: u64,
}
impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// Uniform in [0, 1).
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    /// Standard normal via Box-Muller.
    fn normal(&mut self) -> f64 {
        let u1 = 1.0 - self.next_f64(); // (0, 1], avoids ln(0)
        let u2 = self.next_f64();
        (-2.0 * u1.ln()).sqrt() * (2.0 * PI * u2).cos()
    }
}

/// Noisy objective: sphere plus one fresh noise draw per call.
struct NoisyObjective {
    rng: SplitMix64,
}
impl NoisyObjective {
    fn new(seed: u64) -> Self {
        Self {
            rng: SplitMix64::new(seed),
        }
    }
    fn eval(&mut self, x: &[f64]) -> f64 {
        sphere(x) + NOISE_SCALE * self.rng.normal()
    }
}

/// A typical shape: reserve 10% of the budget, re-evaluate the top 8
/// distinct candidates, splitting the reserve evenly over them.
fn reevaluation() -> FinalReevaluation {
    FinalReevaluation {
        reserve_fraction: 0.1,
        top_k: 8,
        samples: FinalReevaluationSamples::SplitReserve,
    }
}

fn run_ga(with_reevaluation: bool) -> Result<RunResult, GAError> {
    let mut noisy = NoisyObjective::new(SEED);
    let mut ga = GA::new(move |x: &[f64]| noisy.eval(x));
    for _ in 0..D {
        ga.add(-5.12, 5.12, None)?;
    }
    ga.options.seed = SEED;
    ga.options.exit_criterion = ExitCriterion::Evaluations;
    ga.options.max_evaluations = Some(BUDGET);
    ga.options.timeout = None; // deterministic run
    if with_reevaluation {
        ga.options.final_reevaluation = Some(reevaluation());
    }
    ga.execute()
}

fn print_reevaluation_report(report: &FinalReevaluationReport) {
    println!("    reserve:             {}", report.reserve);
    println!("    candidates:          {}", report.candidates);
    println!(
        "    samples/candidate:   {:?}",
        report.samples_per_candidate
    );
    println!("    charged evaluations: {}", report.evaluations);
    let means: Vec<String> = report.means.iter().map(|m| format!("{m:.4}")).collect();
    println!("    means:               [{}]", means.join(", "));
    println!("    winner:              {:?}", report.winner);
    println!("    winner mean:         {:?}", report.winner_mean);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("task: {D}-D sphere on [-5.12, 5.12]^{D} plus deterministic N(0, {NOISE_SCALE}) noise per call");
    println!("budget: {BUDGET} real objective calls, seed {SEED}");
    println!();

    // [1] Plain GA: the returned best is a single noisy observation.
    let plain = run_ga(false)?;
    assert!(plain.objective_evaluations <= BUDGET);
    assert!(plain.final_reevaluation.is_none());
    println!("[1] GA without final_reevaluation");
    println!("    evaluations:        {}", plain.objective_evaluations);
    println!(
        "    returned objective: {:.6} (one noisy observation)",
        plain.best_objective.unwrap_or(f64::NAN)
    );
    println!(
        "    true value of the returned point: {:.6}",
        sphere(&plain.result_values)
    );
    println!();

    // [2] GA with final_reevaluation: the returned best is the winner's mean
    // over the reserved re-evaluation samples.
    let ga_re = run_ga(true)?;
    assert!(ga_re.objective_evaluations <= BUDGET);
    let report = ga_re.final_reevaluation.clone().expect("report present");
    println!("[2] GA with final_reevaluation (reserve_fraction 0.1, top_k 8, SplitReserve)");
    println!("    evaluations:        {}", ga_re.objective_evaluations);
    println!(
        "    returned objective: {:.6} (winner mean over re-evaluation samples)",
        ga_re.best_objective.unwrap_or(f64::NAN)
    );
    println!(
        "    true value of the returned point: {:.6}",
        sphere(&ga_re.result_values)
    );
    print_reevaluation_report(&report);
    assert_eq!(
        report.samples_per_candidate.iter().sum::<usize>(),
        report.evaluations
    );
    assert!(report.evaluations <= report.reserve);
    assert_eq!(report.winner_mean, report.winner.map(|w| report.means[w]));
    println!();

    // [3] Portfolio with final_reevaluation over the same exact budget.
    let mut noisy = NoisyObjective::new(SEED);
    let variables: Vec<Variable> = (0..D)
        .map(|_| Variable::new(-5.12, 5.12, None).unwrap())
        .collect();
    let mut params = PortfolioParams {
        seed: SEED,
        max_evaluations: BUDGET,
        final_reevaluation: Some(reevaluation()),
        ..PortfolioParams::default()
    };
    params.ga_options.timeout = None; // deterministic run
    let pf = run_portfolio(&mut |x: &[f64]| noisy.eval(x), &variables, &params)?;
    assert!(pf.evaluations <= BUDGET);
    let report = pf.final_reevaluation.clone().expect("report present");
    println!(
        "[3] run_portfolio with final_reevaluation (reserve_fraction 0.1, top_k 8, SplitReserve)"
    );
    println!(
        "    evaluations:        {} (GA {} + CMA-ES {})",
        pf.evaluations, pf.ga_calls, pf.cma_calls
    );
    println!(
        "    best:               {:.6} (winner mean over re-evaluation samples)",
        pf.best
    );
    let true_best = pf
        .best_point
        .as_ref()
        .map(|p| sphere(p))
        .unwrap_or(f64::NAN);
    println!("    true value of the returned point: {:.6}", true_best);
    print_reevaluation_report(&report);
    assert_eq!(
        report.samples_per_candidate.iter().sum::<usize>(),
        report.evaluations
    );
    assert!(report.evaluations <= report.reserve);
    assert_eq!(report.winner_mean, report.winner.map(|w| report.means[w]));

    Ok(())
}
