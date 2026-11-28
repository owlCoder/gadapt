//! Bit-identity regression test for the portfolio (`run_portfolio`) performance fix:
//! the complete objective call trace — every evaluated point (f64 bits,
//! in call order) and its value, plus the result summary — is hashed with FNV-1a 64 and
//! compared against constants measured on the pre-fix code (`src/portfolio.rs` before the
//! handoff-buffer change; release build, Rust 1.99.1 on Linux).
//!
//! The fix (bounded `try_recv` spin on the arm channels, calling-thread-only shared best
//! without a lock, reused per-call scratch buffers) changes timing only, never the message
//! sequence, so these hashes must be bit-identical. Existing `portfolio*`/`engine`/`v2_trace`
//! hash constants are untouched.
//!
//! Like the `v2_trace` hash test, this test is `#[ignore]`d by default: the bit-level trace
//! depends on the toolchain's libm (e.g. the engine/CMA `ln`/`cos` paths differ between
//! Rust 1.70 and 1.99 — a pre-existing property, identical on the pre-fix code), so the
//! constants below were recorded with the reference Docker toolchain
//! Rust 1.99.1 on Linux. Run explicitly with:
//! `cargo test --locked --test portfolio_perf_hash -- --ignored`.
use gadapt::{run_portfolio, PortfolioParams, Variable};

// ---- fixed tasks on the unit cube (same definitions as tests/portfolio.rs) ----

fn sphere(y: &[f64]) -> f64 {
    y.iter().map(|v| (v - 0.3).powi(2)).sum()
}

/// Elliptic (weighted sphere): pure +/* arithmetic, so its bits are identical across Rust
/// versions (unlike `cos`-based tasks); keeps this hash test valid on MSRV 1.70 as well.
fn elliptic(y: &[f64]) -> f64 {
    y.iter()
        .enumerate()
        .map(|(i, v)| (i + 1) as f64 * v * v)
        .sum()
}

fn rosenbrock(y: &[f64]) -> f64 {
    (0..y.len() - 1)
        .map(|i| 100.0 * (y[i + 1] - y[i] * y[i]).powi(2) + (1.0 - y[i]).powi(2))
        .sum()
}

fn task_fn(name: &str) -> fn(&[f64]) -> f64 {
    match name {
        "sphere" => sphere,
        "elliptic" => elliptic,
        "rosenbrock" => rosenbrock,
        other => panic!("unknown task {other}"),
    }
}

/// FNV-1a 64-bit over the bits of one u64 (same scheme as `src/v2_trace.rs`).
struct Fnv(u64);
impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    fn u64(&mut self, v: u64) {
        self.0 = (self.0 ^ v).wrapping_mul(0x100_0000_01b3);
    }
    fn f64(&mut self, v: f64) {
        self.u64(v.to_bits());
    }
}

fn variant_params(seed: u64, budget: usize, variant: &str) -> PortfolioParams {
    match variant {
        "s1" => PortfolioParams::s1_preset(seed, budget),
        "default" => PortfolioParams {
            seed,
            max_evaluations: budget,
            ..PortfolioParams::default()
        },
        "progress" => PortfolioParams {
            seed,
            max_evaluations: budget,
            progress_rate: true,
            ..PortfolioParams::default()
        },
        "seedga" => PortfolioParams {
            seed,
            max_evaluations: budget,
            seed_ga: true,
            ..PortfolioParams::default()
        },
        other => panic!("unknown variant {other}"),
    }
}

struct Case {
    task: &'static str,
    d: usize,
    seed: u64,
    budget: usize,
    variant: &'static str,
    lo: f64,
    hi: f64,
    /// (evaluations, ga_calls, cma_calls, ga_restarts, cma_restarts, best bits, trace hash)
    /// measured on the pre-fix code.
    expected: (usize, usize, usize, usize, usize, u64, u64),
}

fn run_case(c: &Case) -> (usize, usize, usize, usize, usize, u64, u64) {
    let f = task_fn(c.task);
    let w = c.hi - c.lo;
    let vars: Vec<Variable> = (0..c.d)
        .map(|_| Variable::new(c.lo, c.hi, None).unwrap())
        .collect();
    let mut h = Fnv::new();
    let mut obj = |x: &[f64]| {
        let y: Vec<f64> = x.iter().map(|v| (v - c.lo) / w).collect();
        let v = f(&y);
        for c in x {
            h.f64(*c);
        }
        h.f64(v);
        v
    };
    let params = variant_params(c.seed, c.budget, c.variant);
    let r = run_portfolio(&mut obj, &vars, &params).expect("portfolio run");
    h.u64(r.evaluations as u64);
    h.u64(r.ga_calls as u64);
    h.u64(r.cma_calls as u64);
    h.u64(r.ga_restarts as u64);
    h.u64(r.cma_restarts as u64);
    h.f64(r.best);
    h.u64(r.best_trace.len() as u64);
    for (n, v) in &r.best_trace {
        h.u64(*n as u64);
        h.f64(*v);
    }
    if let Some(p) = &r.best_point {
        for c in p {
            h.f64(*c);
        }
    }
    (
        r.evaluations,
        r.ga_calls,
        r.cma_calls,
        r.ga_restarts,
        r.cma_restarts,
        r.best.to_bits(),
        h.0,
    )
}

#[test]
#[ignore = "bit-level trace hashes are recorded with the reference toolchain (Rust 1.99.1, Linux libm); run with --ignored"]
fn pf_call_trace_hashes_match_prefix_code() {
    // Constants frozen PRE-fix (release, Rust 1.99.1 on Linux) on the commit before the
    // overhead fix.
    let cases = [
        Case {
            task: "sphere",
            d: 2,
            seed: 64_000_002,
            budget: 2_400,
            variant: "s1",
            lo: 0.0,
            hi: 1.0,
            expected: (
                2_400,
                800,
                1_600,
                0,
                2,
                0x3cb938c6ad962ca0,
                0x67592522a64aac42,
            ),
        },
        Case {
            task: "elliptic",
            d: 7,
            seed: 64_002_007,
            budget: 2_400,
            variant: "s1",
            lo: 0.0,
            hi: 1.0,
            expected: (
                2_400,
                1_600,
                800,
                0,
                1,
                0x0000000000000000,
                0xe7de897444618cbd,
            ),
        },
        Case {
            task: "rosenbrock",
            d: 20,
            seed: 64_020_003,
            budget: 2_400,
            variant: "s1",
            lo: 0.0,
            hi: 1.0,
            expected: (
                2_400,
                1_600,
                800,
                0,
                1,
                0x0000000000000000,
                0x114bc37373674f69,
            ),
        },
        Case {
            task: "elliptic",
            d: 5,
            seed: 77,
            budget: 1_500,
            variant: "default",
            lo: 0.0,
            hi: 1.0,
            expected: (
                1_500,
                900,
                600,
                0,
                1,
                0x0000000000000000,
                0x2b6d84b12eb75c40,
            ),
        },
        Case {
            task: "sphere",
            d: 3,
            seed: 9,
            budget: 1_000,
            variant: "progress",
            lo: 0.0,
            hi: 1.0,
            expected: (
                1_000,
                400,
                600,
                0,
                1,
                0x3d2cee10b3eaf8a5,
                0xca1ffc076027fa96,
            ),
        },
        Case {
            task: "rosenbrock",
            d: 4,
            seed: 11,
            budget: 1_200,
            variant: "seedga",
            lo: 0.0,
            hi: 1.0,
            expected: (
                1_200,
                600,
                600,
                0,
                1,
                0x0000000000000000,
                0xa1492f4c5ed1aa2b,
            ),
        },
        Case {
            task: "elliptic",
            d: 7,
            seed: 64_002_007,
            budget: 2_400,
            variant: "s1",
            lo: -5.12,
            hi: 5.12,
            expected: (
                2_400,
                1_600,
                800,
                0,
                1,
                0x0000000000000000,
                0x726f4a670a313faf,
            ),
        },
    ];
    for c in &cases {
        let got = run_case(c);
        assert_eq!(
            got, c.expected,
            "call trace changed for task={} d={} seed={} variant={} lo={} hi={}",
            c.task, c.d, c.seed, c.variant, c.lo, c.hi
        );
    }
}
