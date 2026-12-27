//! Minimal CMA-ES state machine (Hansen 2016 tutorial, arXiv:1604.00772): weighted recombination,
//! CSA step size, rank-one + rank-`mu` covariance update, eigen decomposition by cyclic Jacobi.
//!
//! The search space is the unit cube `[0, 1]^d`; candidates are repaired by reflection before
//! evaluation and the repaired point is used in the update (Lamarckian). This is the same
//! algorithm as the original development prototype;
//! it is exposed as an opt-in building block of the native portfolio
//! ([crate::portfolio]). IPOP-style restarts (increasing population, Hansen et al. 2005,
//! doi:10.1109/CEC.2005.1554902) are driven by the caller, not by this type.
//!
//! The type is a plain step-wise state machine (`ask` -> evaluate -> `tell`) and performs no
//! I/O and no threading; panics on numerically invalid covariance (not silently clipped).
//!
//! # Public contract (enforced immediately, signatures unchanged)
//!
//! - [`CmaState::new`] panics unless `mean` is non-empty, finite, and at most
//!   [`MAX_CMA_DIMENSION`] long; `sigma` is finite and `> 0`; `lambda >= 2` (so `mu = lambda/2
//!   >= 1` and the recombination weights are normalizable); an explicit `cov` must be a finite
//!   row-major `d x d` matrix. A non-SPD covariance panics in the eigen decomposition.
//! - [`CmaState::ask`] always returns exactly `lambda` candidates, already reflected into
//!   `[0, 1]^d`.
//! - [`CmaState::tell`] requires the **complete** generation returned by the last `ask`, in the
//!   same order (`xs.len() == fs.len() == lambda`, every point of dimension `d` and finite);
//!   a partial `tell` panics instead of silently corrupting the state. Fitness values may be
//!   any `f64`, but every **non-finite** value (`-inf`, `+inf`, NaN of either sign) counts as
//!   a failure: it is mapped to `+inf` for ranking, [`CmaState::best_f`] and the generation
//!   history, while finite values keep their exact `f64::total_cmp` order (so `-0.0 < +0.0`).
//!   `best_f` is therefore the best *final* value seen and stays `+inf` until a finite
//!   fitness arrives (also when a whole generation is non-finite).
use crate::Rng;

/// Hard upper bound on the supported CMA dimension. `CmaState` allocates several `d x d`
/// matrices, so larger dimensions are rejected up front instead of risking a huge
/// allocation (`d = 2048` already means ~32 MiB per matrix).
pub const MAX_CMA_DIMENSION: usize = 2048;

/// Ranking key for fitness values: every non-finite value (`-inf`, `+inf`, any NaN) counts
/// as a failure and maps to `+inf`; finite values pass through unchanged, so their
/// `f64::total_cmp` order (including `-0.0 < +0.0`) is preserved exactly.
fn fail_key(f: f64) -> f64 {
    if f.is_finite() {
        f
    } else {
        f64::INFINITY
    }
}

/// Fold a point coordinate back into `[0, 1]` by reflection.
pub fn reflect(v: f64) -> f64 {
    let mut y = v.abs() % 2.0;
    if y > 1.0 {
        y = 2.0 - y;
    }
    y
}

/// Symmetric eigen decomposition (cyclic Jacobi). `a`: row-major d×d (destroyed).
/// Returns (eigenvalues, eigenvectors as columns, row-major).
///
/// # Panics
/// Panics unless `d > 0`, `a.len() == d * d`, and every entry of `a` is finite
/// (the `d * d` product itself overflows and panics for absurd `d` in debug
/// builds). Also panics when the iteration does not converge within 100
/// sweeps; for finite symmetric input convergence is expected, and the assert
/// is kept so a numerical failure is loud instead of returning garbage.
pub fn jacobi(a: &mut [f64], d: usize) -> (Vec<f64>, Vec<f64>) {
    assert_eq!(a.len(), d * d);
    assert!(
        d > 0 && a.iter().all(|x| x.is_finite()),
        "invalid Jacobi input"
    );
    let scale = a.iter().map(|x| x.abs()).fold(0.0, f64::max);
    // Normalize before squaring: both subnormal and very large covariance scales occur.
    if scale > 0.0 {
        for x in a.iter_mut() {
            *x /= scale;
        }
    }
    let norm = a.iter().map(|x| x * x).sum::<f64>().sqrt();
    let tolerance = 8.0 * f64::EPSILON * d as f64 * norm;
    let mut converged = false;
    let mut v = vec![0.0; d * d];
    for i in 0..d {
        v[i * d + i] = 1.0;
    }
    for _sweep in 0..100 {
        let mut off = 0.0;
        for i in 0..d {
            for j in i + 1..d {
                off += a[i * d + j] * a[i * d + j];
            }
        }
        if off.sqrt() <= tolerance {
            converged = true;
            break;
        }
        for p in 0..d {
            for q in p + 1..d {
                let apq = a[p * d + q];
                if apq == 0.0 {
                    continue;
                }
                let theta = (a[q * d + q] - a[p * d + p]) / (2.0 * apq);
                let t = theta.signum() / (theta.abs() + theta.hypot(1.0));
                let t = if theta == 0.0 { 1.0 } else { t };
                let c = 1.0 / (t * t + 1.0).sqrt();
                let s = t * c;
                for k in 0..d {
                    let akp = a[k * d + p];
                    let akq = a[k * d + q];
                    a[k * d + p] = c * akp - s * akq;
                    a[k * d + q] = s * akp + c * akq;
                }
                for k in 0..d {
                    let apk = a[p * d + k];
                    let aqk = a[q * d + k];
                    a[p * d + k] = c * apk - s * aqk;
                    a[q * d + k] = s * apk + c * aqk;
                }
                for k in 0..d {
                    let vkp = v[k * d + p];
                    let vkq = v[k * d + q];
                    v[k * d + p] = c * vkp - s * vkq;
                    v[k * d + q] = s * vkp + c * vkq;
                }
            }
        }
    }
    assert!(converged, "Jacobi failed to converge in 100 sweeps");
    ((0..d).map(|i| a[i * d + i] * scale).collect(), v)
}

/// One CMA-ES run in the unit cube, advanced generation by generation.
///
/// # Examples
///
/// ```
/// use gadapt::{CmaState, Rng};
/// let mut cma = CmaState::new(vec![0.5, 0.5], 0.3, 4, None); // d = 2, lambda = 4
/// let mut rng = Rng::new(42);
/// for _ in 0..10 {
///     let (xs, _zs) = cma.ask(&mut rng);
///     assert_eq!(xs.len(), 4); // lambda candidates, already reflected into [0, 1]^d
///     let fs: Vec<f64> = xs
///         .iter()
///         .map(|x| x.iter().map(|v| (v - 0.5).powi(2)).sum())
///         .collect();
///     cma.tell(&xs, &fs);
/// }
/// assert_eq!(cma.dimension(), 2);
/// assert_eq!(cma.lambda(), 4);
/// assert_eq!(cma.generation(), 10);
/// assert!(cma.best_f().is_finite());
/// ```
#[derive(Clone, Debug)]
pub struct CmaState {
    d: usize,
    lambda: usize,
    mu: usize,
    w: Vec<f64>,
    mueff: f64,
    cc: f64,
    cs: f64,
    c1: f64,
    cmu: f64,
    damps: f64,
    chin: f64,
    mean: Vec<f64>,
    sigma: f64,
    pc: Vec<f64>,
    ps: Vec<f64>,
    c: Vec<f64>,
    b: Vec<f64>,
    dvals: Vec<f64>,
    eigen_age: usize,
    gen: usize,
    hist: Vec<f64>,
    best_f: f64,
}

impl CmaState {
    /// Start from `mean` with step size `sigma`, population `lambda`, and optional initial
    /// covariance (row-major, d×d). The identity is used when `cov` is `None`.
    ///
    /// # Panics
    /// Panics unless `mean` is non-empty, finite and at most [`MAX_CMA_DIMENSION`] long,
    /// `sigma` is finite and positive, `lambda >= 2`, and `cov` (when given) is a finite
    /// row-major `d x d` matrix; a non-SPD covariance also panics (in the eigen decomposition).
    pub fn new(mean: Vec<f64>, sigma: f64, lambda: usize, cov: Option<Vec<f64>>) -> Self {
        let d = mean.len();
        assert!(!mean.is_empty(), "CmaState: mean must be non-empty");
        assert!(
            mean.iter().all(|v| v.is_finite()),
            "CmaState: mean must be finite"
        );
        assert!(
            d <= MAX_CMA_DIMENSION,
            "CmaState: dimension {d} exceeds the supported maximum {MAX_CMA_DIMENSION}"
        );
        assert!(
            sigma.is_finite() && sigma > 0.0,
            "CmaState: sigma must be finite and positive, got {sigma}"
        );
        assert!(
            lambda >= 2,
            "CmaState: lambda must be at least 2 (mu = lambda/2 >= 1), got {lambda}"
        );
        if let Some(cv) = &cov {
            assert_eq!(
                cv.len(),
                d * d,
                "CmaState: covariance must be a row-major d x d matrix"
            );
            assert!(
                cv.iter().all(|x| x.is_finite()),
                "CmaState: covariance must be finite"
            );
        }
        let n = d as f64;
        let mu = lambda / 2;
        let raw: Vec<f64> = (0..mu)
            .map(|i| ((lambda as f64 + 1.0) / 2.0).ln() - ((i + 1) as f64).ln())
            .collect();
        let sum: f64 = raw.iter().sum();
        let w: Vec<f64> = raw.iter().map(|x| x / sum).collect();
        let mueff = 1.0 / w.iter().map(|x| x * x).sum::<f64>();
        let cc = (4.0 + mueff / n) / (n + 4.0 + 2.0 * mueff / n);
        let cs = (mueff + 2.0) / (n + mueff + 5.0);
        let c1 = 2.0 / ((n + 1.3).powi(2) + mueff);
        let cmu = (1.0 - c1).min(2.0 * (mueff - 2.0 + 1.0 / mueff) / ((n + 2.0).powi(2) + mueff));
        let damps = 1.0 + 2.0 * (0.0f64).max(((mueff - 1.0) / (n + 1.0)).sqrt() - 1.0) + cs;
        let chin = n.sqrt() * (1.0 - 1.0 / (4.0 * n) + 1.0 / (21.0 * n * n));
        let mut c = vec![0.0; d * d];
        for i in 0..d {
            c[i * d + i] = 1.0;
        }
        if let Some(cv) = cov {
            c = cv;
        }
        let mut s = Self {
            d,
            lambda,
            mu,
            w,
            mueff,
            cc,
            cs,
            c1,
            cmu,
            damps,
            chin,
            mean,
            sigma,
            pc: vec![0.0; d],
            ps: vec![0.0; d],
            c,
            b: vec![0.0; d * d],
            dvals: vec![1.0; d],
            eigen_age: usize::MAX,
            gen: 0,
            hist: Vec::new(),
            best_f: f64::INFINITY,
        };
        s.decompose();
        s
    }

    /// Dimension of the search space.
    pub fn dimension(&self) -> usize {
        self.d
    }

    /// Mean of the search distribution in the unit cube: the start point until the
    /// first [`CmaState::tell`], afterwards the weighted recombination of the best half
    /// of the last generation. The mean itself is never passed to the objective.
    pub fn mean(&self) -> &[f64] {
        &self.mean
    }

    /// Population size of the current run.
    pub fn lambda(&self) -> usize {
        self.lambda
    }

    /// Completed generations of the current run.
    pub fn generation(&self) -> usize {
        self.gen
    }

    /// Best final objective value seen by this run so far. Non-finite fitness values
    /// count as failures (recorded as `+inf`), so this stays `+inf` until the first
    /// finite fitness value arrives.
    pub fn best_f(&self) -> f64 {
        self.best_f
    }

    fn decompose(&mut self) {
        let d = self.d;
        let mut a = self.c.clone();
        for i in 0..d {
            for j in 0..i {
                let m = 0.5 * (a[i * d + j] + a[j * d + i]);
                a[i * d + j] = m;
                a[j * d + i] = m;
            }
        }
        let (ev, v) = jacobi(&mut a, d);
        assert!(
            ev.iter().all(|x| x.is_finite() && *x > 0.0),
            "CMA covariance is not SPD"
        );
        self.dvals = ev.iter().map(|x| x.sqrt()).collect();
        self.b = v;
        self.eigen_age = 0;
    }

    /// Sample one generation of `lambda` candidates, each already reflected into `[0, 1]^d`.
    /// Returns (candidates, latent z vectors).
    pub fn ask(&mut self, rng: &mut Rng) -> (Vec<Vec<f64>>, Vec<Vec<f64>>) {
        let d = self.d;
        let mut xs = Vec::with_capacity(self.lambda);
        let mut zs = Vec::with_capacity(self.lambda);
        for _ in 0..self.lambda {
            let z: Vec<f64> = (0..d).map(|_| rng.normal()).collect();
            let mut y = vec![0.0; d];
            for (i, yi) in y.iter_mut().enumerate() {
                let mut s = 0.0;
                for (j, zj) in z.iter().enumerate() {
                    s += self.b[i * d + j] * self.dvals[j] * zj;
                }
                *yi = s;
            }
            let x: Vec<f64> = (0..d)
                .map(|i| reflect(self.mean[i] + self.sigma * y[i]))
                .collect();
            zs.push(z);
            xs.push(x);
        }
        (xs, zs)
    }

    /// Update from evaluated (repaired) points, in the same order as returned by [`CmaState::ask`].
    /// Returns true when a stop criterion triggers.
    ///
    /// # Panics
    /// Panics unless `xs` and `fs` describe the **complete** generation of the last `ask`
    /// (`xs.len() == fs.len() == lambda`) and every point has dimension `d` with finite
    /// coordinates. Fitness values may be any `f64`; every non-finite value (`-inf`, `+inf`,
    /// NaN of either sign) counts as a failure and is mapped to `+inf` for ranking,
    /// [`CmaState::best_f`] and the history, while finite values keep their exact
    /// `f64::total_cmp` order. A partial `tell` is rejected instead of silently corrupting
    /// the state.
    pub fn tell(&mut self, xs: &[Vec<f64>], fs: &[f64]) -> bool {
        assert_eq!(
            xs.len(),
            self.lambda,
            "CmaState::tell requires the complete generation from ask ({} points), got {}",
            self.lambda,
            xs.len()
        );
        assert_eq!(
            fs.len(),
            self.lambda,
            "CmaState::tell requires one fitness value per candidate ({}), got {}",
            self.lambda,
            fs.len()
        );
        for x in xs {
            assert_eq!(
                x.len(),
                self.d,
                "CmaState::tell: point dimension {} does not match d = {}",
                x.len(),
                self.d
            );
            assert!(
                x.iter().all(|v| v.is_finite()),
                "CmaState::tell: point coordinates must be finite"
            );
        }
        let d = self.d;
        let mut idx: Vec<usize> = (0..xs.len()).collect();
        // Ne-konačne vrednosti rangiraju se kao neuspeh (+inf), ne kao najbolje;
        // stabilan sort zadržava redosled unutar istih ključeva.
        idx.sort_by(|&a, &b| fail_key(fs[a]).total_cmp(&fail_key(fs[b])));
        let old = self.mean.clone();
        let mut mean = vec![0.0; d];
        for (k, &i) in idx.iter().take(self.mu).enumerate() {
            for j in 0..d {
                mean[j] += self.w[k] * xs[i][j];
            }
        }
        self.mean = mean;
        let ys: Vec<Vec<f64>> = idx
            .iter()
            .take(self.mu)
            .map(|&i| (0..d).map(|j| (xs[i][j] - old[j]) / self.sigma).collect())
            .collect();
        let ymean: Vec<f64> = (0..d)
            .map(|j| (self.mean[j] - old[j]) / self.sigma)
            .collect();
        // C^{-1/2} ymean = B D^{-1} B^T ymean
        let mut t = vec![0.0; d];
        for (i, ti) in t.iter_mut().enumerate() {
            let mut s = 0.0;
            for (j, yj) in ymean.iter().enumerate() {
                s += self.b[j * d + i] * yj;
            }
            *ti = s / self.dvals[i];
        }
        let mut cinv = vec![0.0; d];
        for (i, ci) in cinv.iter_mut().enumerate() {
            let mut s = 0.0;
            for (j, tj) in t.iter().enumerate() {
                s += self.b[i * d + j] * tj;
            }
            *ci = s;
        }
        let csn = (self.cs * (2.0 - self.cs) * self.mueff).sqrt();
        for (pi, ci) in self.ps.iter_mut().zip(&cinv) {
            *pi = (1.0 - self.cs) * *pi + csn * ci;
        }
        self.gen += 1;
        let psn = self.ps.iter().map(|v| v * v).sum::<f64>().sqrt();
        let hsig = psn / (1.0 - (1.0 - self.cs).powi(2 * self.gen as i32)).sqrt() / self.chin
            < 1.4 + 2.0 / (d as f64 + 1.0);
        let ccn = (self.cc * (2.0 - self.cc) * self.mueff).sqrt();
        for (pi, yi) in self.pc.iter_mut().zip(&ymean) {
            *pi = (1.0 - self.cc) * *pi + if hsig { ccn * yi } else { 0.0 };
        }
        let dh = if hsig { 0.0 } else { self.cc * (2.0 - self.cc) };
        for i in 0..d {
            for j in 0..d {
                let mut rmu = 0.0;
                for (k, y) in ys.iter().enumerate() {
                    rmu += self.w[k] * y[i] * y[j];
                }
                self.c[i * d + j] = (1.0 - self.c1 - self.cmu + self.c1 * dh) * self.c[i * d + j]
                    + self.c1 * self.pc[i] * self.pc[j]
                    + self.cmu * rmu;
            }
        }
        self.sigma *= ((self.cs / self.damps) * (psn / self.chin - 1.0))
            .min(1.0)
            .exp();
        self.eigen_age += 1;
        // Age is measured in generations, not objective calls. Small dimensions
        // use an exact update each generation; larger D use a learning-rate clock.
        if d <= 20 || (self.c1 + self.cmu) * d as f64 * self.eigen_age as f64 > 1.0 {
            self.decompose();
        }
        let fbest = fail_key(fs[idx[0]]);
        self.best_f = self.best_f.min(fbest);
        self.hist.push(fbest);
        // stop criteria (subset of pycma defaults)
        let maxd = self.dvals.iter().cloned().fold(0.0, f64::max);
        let mind = self.dvals.iter().cloned().fold(f64::INFINITY, f64::min);
        if self.sigma * maxd < 1e-12 || !self.sigma.is_finite() {
            return true;
        }
        if (maxd / mind).powi(2) > 1e14 {
            return true;
        }
        let hl = 10 + (30.0 * d as f64 / self.lambda as f64).ceil() as usize;
        if self.hist.len() > hl {
            let recent = &self.hist[self.hist.len() - hl..];
            let (lo, hi) = recent
                .iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), &v| {
                    (a.min(v), b.max(v))
                });
            let (flo, fhi) = fs
                .iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), &v| {
                    (a.min(v), b.max(v))
                });
            if hi - lo < 1e-11 && fhi - flo < 1e-11 {
                return true;
            }
        }
        // stagnation: median of last 30 % not better than first 30 % over a long window
        let sl = 120 + (30.0 * d as f64 / self.lambda as f64) as usize;
        if self.hist.len() > sl {
            let h = &self.hist[self.hist.len() - sl..];
            let k = (sl as f64 * 0.3) as usize;
            let med = |s: &[f64]| {
                let mut v = s.to_vec();
                v.sort_by(|a, b| a.total_cmp(b));
                v[v.len() / 2]
            };
            if med(&h[sl - k..]) >= med(&h[..k]) {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_dimensions_decompose_each_generation() {
        for (d, lambda) in [(2, 6), (7, 9), (20, 12)] {
            let mut st = CmaState::new(vec![0.5; d], 0.3, lambda, None);
            let mut rng = Rng::new(42);
            for _ in 0..3 {
                let (xs, _) = st.ask(&mut rng);
                let fs: Vec<f64> = xs.iter().map(|x| x.iter().map(|v| v * v).sum()).collect();
                st.tell(&xs, &fs);
                assert_eq!(st.eigen_age, 0, "D={d}");
            }
        }
    }

    #[test]
    fn large_dimension_clock_is_in_generations_independent_of_lambda_units() {
        for lambda in [12, 24] {
            let mut st = CmaState::new(vec![0.5; 30], 0.3, lambda, None);
            let mut rng = Rng::new(7);
            let mut expected_age = 0;
            for _ in 0..12 {
                expected_age += 1;
                if (st.c1 + st.cmu) * 30.0 * expected_age as f64 > 1.0 {
                    expected_age = 0;
                }
                let (xs, _) = st.ask(&mut rng);
                let fs: Vec<f64> = xs.iter().map(|x| x.iter().map(|v| v * v).sum()).collect();
                st.tell(&xs, &fs);
                assert_eq!(st.eigen_age, expected_age);
            }
        }
    }

    #[test]
    #[should_panic(expected = "not SPD")]
    fn indefinite_covariance_is_not_silently_clipped() {
        CmaState::new(vec![0.5; 2], 0.3, 6, Some(vec![1.0, 2.0, 2.0, 1.0]));
    }

    #[test]
    fn dense_spd_residual_and_orthogonality() {
        let d = 20;
        let mut rng = Rng::new(19);
        let a: Vec<f64> = (0..d * d).map(|_| rng.normal()).collect();
        for scale in [1e-200, 1.0, 1e200] {
            let mut c = vec![0.0; d * d];
            for i in 0..d {
                for j in 0..d {
                    c[i * d + j] = (0..d).map(|k| a[k * d + i] * a[k * d + j]).sum::<f64>() * scale;
                }
                c[i * d + i] += scale;
            }
            let original = c.clone();
            let (ev, b) = jacobi(&mut c, d);
            assert!(ev.iter().all(|v| *v > 0.0 && v.is_finite()));
            for i in 0..d {
                for j in 0..d {
                    let residual = (0..d)
                        .map(|k| original[i * d + k] / scale * b[k * d + j])
                        .sum::<f64>()
                        - b[i * d + j] * (ev[j] / scale);
                    assert!(residual.abs() < 1e-10);
                    let dot: f64 = (0..d).map(|k| b[k * d + i] * b[k * d + j]).sum();
                    assert!((dot - if i == j { 1.0 } else { 0.0 }).abs() < 1e-12);
                }
            }
        }
    }

    #[test]
    fn jacobi_scaled_spd_residual_and_orthogonality() {
        for scale in [1e-250, 1e-16, 1.0, 1e250] {
            let original = [scale, 0.9 * scale, 0.9 * scale, scale];
            let mut a = original;
            let (ev, b) = jacobi(&mut a, 2);
            assert!(ev.iter().all(|e| e.is_finite() && *e > 0.0));
            let mut sorted = ev.clone();
            sorted.sort_by(f64::total_cmp);
            assert!((sorted[0] / scale - 0.1).abs() < 1e-12);
            assert!((sorted[1] / scale - 1.9).abs() < 1e-12);
            for i in 0..2 {
                for j in 0..2 {
                    let residual = (0..2)
                        .map(|k| original[i * 2 + k] / scale * b[k * 2 + j])
                        .sum::<f64>()
                        - b[i * 2 + j] * (ev[j] / scale);
                    assert!(residual.abs() < 1e-12);
                    let dot: f64 = (0..2).map(|k| b[k * 2 + i] * b[k * 2 + j]).sum();
                    assert!((dot - if i == j { 1.0 } else { 0.0 }).abs() < 1e-12);
                }
            }
        }
    }

    #[test]
    fn ask_reflects_into_unit_cube_and_is_seeded() {
        let mut a = CmaState::new(vec![0.5; 3], 5.0, 8, None);
        let mut b = CmaState::new(vec![0.5; 3], 5.0, 8, None);
        let mut r1 = Rng::new(9);
        let mut r2 = Rng::new(9);
        let (xa, _) = a.ask(&mut r1);
        let (xb, _) = b.ask(&mut r2);
        assert_eq!(xa.len(), 8);
        for (ra, rb) in xa.iter().zip(&xb) {
            assert!(ra.iter().all(|v| (0.0..=1.0).contains(v)));
            assert_eq!(ra, rb);
        }
    }

    #[test]
    fn nonfinite_fitness_counts_as_failure_for_rank_best_and_history() {
        let neg_nan = f64::from_bits(0xfff8_0000_0000_0000);
        let xs = [vec![0.1], vec![0.2], vec![0.3], vec![0.4]];
        // Svaka ne-konačna vrednost na istom mestu daje isti rang (kao +inf, tj. neuspeh):
        // best_f mora biti najbolja KONAČNA vrednost .25, a history beleži .25.
        for value in [f64::NEG_INFINITY, neg_nan, f64::NAN, f64::INFINITY] {
            let mut cma = CmaState::new(vec![0.5], 0.2, 4, None);
            cma.tell(&xs, &[value, 0.25, 0.5, 0.75]);
            assert_eq!(cma.best_f(), 0.25, "input={value:?}");
            assert_eq!(cma.hist, vec![0.25], "input={value:?}");
        }
        // Rang: -inf i NaN rangiraju se kao najgore, isto kao +inf — stanje posle
        // tell mora biti identično za bilo koju ne-konačnu vrednost na istom mestu.
        let mut a = CmaState::new(vec![0.5], 0.2, 4, None);
        let mut b = CmaState::new(vec![0.5], 0.2, 4, None);
        let mut c = CmaState::new(vec![0.5], 0.2, 4, None);
        a.tell(&xs, &[f64::NEG_INFINITY, 0.25, 0.5, 0.75]);
        b.tell(&xs, &[f64::INFINITY, 0.25, 0.5, 0.75]);
        c.tell(&xs, &[neg_nan, 0.25, 0.5, 0.75]);
        assert_eq!(a.mean, b.mean);
        assert_eq!(a.mean, c.mean);
        assert_eq!(a.sigma.to_bits(), b.sigma.to_bits());
        assert_eq!(a.sigma.to_bits(), c.sigma.to_bits());
        // Cela generacija nevažeća: best_f ostaje +inf (nema konačne vrednosti),
        // history beleži neuspeh kao +inf; tell ne panici.
        for fs in [
            [f64::NEG_INFINITY; 4],
            [neg_nan; 4],
            [f64::NAN; 4],
            [f64::INFINITY; 4],
            [f64::NEG_INFINITY, neg_nan, f64::NAN, f64::INFINITY],
        ] {
            let mut cma = CmaState::new(vec![0.5], 0.2, 4, None);
            cma.tell(&xs, &fs);
            assert_eq!(cma.best_f(), f64::INFINITY, "fs={fs:?}");
            assert_eq!(cma.hist, vec![f64::INFINITY], "fs={fs:?}");
        }
        // Konačni poredak ostaje tačno isti (total_cmp: -0.0 < +0.0; običan minimum).
        let mut cma = CmaState::new(vec![0.5], 0.2, 4, None);
        cma.tell(&xs, &[0.0, -0.0, 1.0, 0.5]);
        assert_eq!(cma.best_f().to_bits(), (-0.0f64).to_bits());
        assert_eq!(cma.hist, vec![-0.0]);
        let mut cma = CmaState::new(vec![0.5], 0.2, 4, None);
        cma.tell(&xs, &[0.75, 0.25, 0.5, -1.0]);
        assert_eq!(cma.best_f(), -1.0);
        // best_f je kumulativan minimum samo nad konačnim vrednostima: prethodni
        // konačni best ostaje i posle potpuno nevažeće generacije.
        let mut cma = CmaState::new(vec![0.5], 0.2, 4, None);
        cma.tell(&xs, &[0.75, 0.25, 0.5, 0.5]);
        assert_eq!(cma.best_f(), 0.25);
        cma.tell(&xs, &[f64::NEG_INFINITY, neg_nan, f64::NAN, f64::INFINITY]);
        assert_eq!(cma.best_f(), 0.25);
        assert_eq!(cma.hist, vec![0.25, f64::INFINITY]);
    }
}
