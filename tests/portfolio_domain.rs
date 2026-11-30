//! The portfolio's CMA arm works in the unit cube; mapping a point back with
//! `min + (max - min) * y` must never leave the declared domain, even when rounding
//! makes `(max - min)` collapse (here a domain whose width rounds to 1.0).
use gadapt::{run_portfolio, PortfolioParams, Variable};

#[test]
fn cma_points_stay_inside_a_degenerate_width_domain() {
    let hi = -(2.0f64.powi(-55));
    let vars = [Variable::new(-1.0, hi, None).unwrap()];
    let mut ga_options = PortfolioParams::default().ga_options;
    ga_options.timeout = None;
    let params = PortfolioParams {
        seed: 7,
        max_evaluations: 12,
        warm: 2,
        chunk: 4,
        share_min: 0.5,
        restart_cap: 1,
        from_best: true,
        s0: 1e-30,
        ga_options,
        ..PortfolioParams::default()
    };
    let mut outside = Vec::new();
    let mut f = |x: &[f64]| {
        if !(x[0] >= -1.0 && x[0] <= hi) {
            outside.push(x[0]);
        }
        -x[0]
    };
    let _: Result<_, gadapt::PortfolioError> = run_portfolio(&mut f, &vars, &params);
    assert!(outside.is_empty(), "points outside the domain: {outside:?}");
}
