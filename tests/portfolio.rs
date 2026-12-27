//! Integration tests for the opt-in native portfolio (`gadapt::portfolio`).
//!
//! The `proto` module is a verbatim copy of the original portfolio prototype (unit-cube tasks
//! with lo=0, hi=1), used as the reference for the bit-exact equivalence test of the library
//! portfolio against the prototype configuration `pf:smin=0.4,chunk=400,lm=4`.
use gadapt::{run_portfolio, ExitCriterion, PortfolioError, PortfolioParams, Variable};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Verbatim prototype reference (S1 tool): scheduler, arms, CMA-ES, reference GA options, seed mixing.
#[allow(dead_code)]
mod proto {
    use gadapt::{
        ExitCriterion, GeneMutationRate, GeneMutationSelection, Mutation,
        OffspringMutationSelection, Options, PopulationMutationRate, Rng, GA,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Copy, Debug)]
    pub struct PfParams {
        pub chunk: usize,
        pub share_min: f64,
        pub warm: usize,
        pub sigma0: f64,
        pub inc: f64,
        pub from_best: bool,
        pub s0: f64,
        pub seed_ga: bool,
        pub lambda_mult: f64,
        pub restart_cap: usize,
        pub progress_rate: bool,
    }

    pub fn mix(seed: u64, k: u64) -> u64 {
        let mut z = seed
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(k.wrapping_mul(0xBF58_476D_1CE4_E5B9))
            .wrapping_add(0x94D0_49BB_1331_11EB);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn reference_options(seed: u64, remaining: usize) -> Options {
        Options {
            population_size: 64,
            population_mutation_rates: vec![
                PopulationMutationRate::Random,
                PopulationMutationRate::ColumnarDiversity,
                PopulationMutationRate::CostDiversity,
            ],
            offspring_mutation_selection: OffspringMutationSelection::Mixed,
            gene_mutation_rate: GeneMutationRate::Mixed,
            gene_mutation_selection: GeneMutationSelection::Mixed,
            mutation_operators: Some(vec![
                Mutation::Random,
                Mutation::Normal,
                Mutation::CostDiversityNormal,
            ]),
            population_mutation_fraction: 0.6,
            decision_variable_mutation_fraction: 0.6,
            keep_elitism_percentage: 50.0,
            crossover_probability: 0.5,
            immigration_number: 0,
            ensure_unique_individuals: false,
            exit_criterion: ExitCriterion::Generations,
            number_of_generations: Some(1_000_000 - 1),
            timeout: None,
            max_evaluations: Some(remaining),
            seed,
            ..Options::default()
        }
    }

    // ---- CMA-ES (verbatim copy of the original prototype) ----
    pub struct CmaState {
        pub d: usize,
        pub lambda: usize,
        mu: usize,
        w: Vec<f64>,
        mueff: f64,
        cc: f64,
        cs: f64,
        c1: f64,
        cmu: f64,
        damps: f64,
        chin: f64,
        pub mean: Vec<f64>,
        pub sigma: f64,
        pc: Vec<f64>,
        ps: Vec<f64>,
        pub c: Vec<f64>,
        b: Vec<f64>,
        dvals: Vec<f64>,
        eigen_age: usize,
        pub gen: usize,
        hist: Vec<f64>,
        pub best_f: f64,
    }

    pub fn reflect(v: f64) -> f64 {
        let mut y = v.abs() % 2.0;
        if y > 1.0 {
            y = 2.0 - y;
        }
        y
    }

    pub fn jacobi(a: &mut [f64], d: usize) -> (Vec<f64>, Vec<f64>) {
        assert_eq!(a.len(), d * d);
        assert!(
            d > 0 && a.iter().all(|x| x.is_finite()),
            "invalid Jacobi input"
        );
        let scale = a.iter().map(|x| x.abs()).fold(0.0, f64::max);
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

    impl CmaState {
        pub fn new(mean: Vec<f64>, sigma: f64, lambda: usize, cov: Option<Vec<f64>>) -> Self {
            let d = mean.len();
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
            let cmu =
                (1.0 - c1).min(2.0 * (mueff - 2.0 + 1.0 / mueff) / ((n + 2.0).powi(2) + mueff));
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

        pub fn tell(&mut self, xs: &[Vec<f64>], fs: &[f64]) -> bool {
            let d = self.d;
            let mut idx: Vec<usize> = (0..xs.len()).collect();
            idx.sort_by(|&a, &b| fs[a].total_cmp(&fs[b]));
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
                    self.c[i * d + j] = (1.0 - self.c1 - self.cmu + self.c1 * dh)
                        * self.c[i * d + j]
                        + self.c1 * self.pc[i] * self.pc[j]
                        + self.cmu * rmu;
                }
            }
            self.sigma *= ((self.cs / self.damps) * (psn / self.chin - 1.0))
                .min(1.0)
                .exp();
            self.eigen_age += 1;
            if d <= 20 || (self.c1 + self.cmu) * d as f64 * self.eigen_age as f64 > 1.0 {
                self.decompose();
            }
            let fbest = fs[idx[0]];
            self.best_f = self.best_f.min(fbest);
            self.hist.push(fbest);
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

    // ---- portfolio (verbatim copy of the original prototype, unit-cube cell) ----
    struct Arm {
        req: Receiver<Vec<f64>>,
        resp: Sender<f64>,
        calls: usize,
        best: f64,
        alive: bool,
        pending: Option<Vec<f64>>,
        handle: std::thread::JoinHandle<()>,
    }

    impl Arm {
        fn next(&mut self) -> bool {
            if self.pending.is_some() {
                return true;
            }
            match self.req.recv() {
                Ok(y) => {
                    self.pending = Some(y);
                    true
                }
                Err(_) => {
                    self.alive = false;
                    false
                }
            }
        }
    }

    type Shared = Arc<Mutex<(f64, Option<Vec<f64>>)>>;

    struct SeedHooks {
        x: Option<Vec<f64>>,
    }
    impl gadapt::GeneticHooks for SeedHooks {
        fn initial_candidate(&mut self, _v: &[gadapt::Variable], _r: &mut Rng) -> Option<Vec<f64>> {
            self.x.take()
        }
    }

    fn spawn_ga(
        d: usize,
        seed: u64,
        budget: usize,
        stop: Arc<AtomicBool>,
        shared: Shared,
        seed_ga: bool,
    ) -> Arm {
        let (lo, hi) = (0.0f64, 1.0f64);
        let w = hi - lo;
        let (req_tx, req_rx) = channel::<Vec<f64>>();
        let (resp_tx, resp_rx) = channel::<f64>();
        let handle = std::thread::spawn(move || {
            let mut k = 0u64;
            while !stop.load(Ordering::SeqCst) {
                let mut ga = GA::new(|x: &[f64]| {
                    if stop.load(Ordering::SeqCst) {
                        return f64::INFINITY;
                    }
                    let y: Vec<f64> = x.iter().map(|v| (v - lo) / w).collect();
                    if req_tx.send(y).is_err() {
                        return f64::INFINITY;
                    }
                    resp_rx.recv().unwrap_or(f64::INFINITY)
                });
                ga.options = reference_options(mix(seed, 200 + k), budget);
                let st = stop.clone();
                ga.set_exit_callback(move || st.load(Ordering::SeqCst));
                if seed_ga && k > 0 {
                    if let Some(b) = shared.lock().unwrap().1.clone() {
                        let x: Vec<f64> = b.iter().map(|v| lo + w * v).collect();
                        ga.set_hooks(SeedHooks { x: Some(x) });
                    }
                }
                for _ in 0..d {
                    ga.add(lo, hi, None).expect("variable");
                }
                let _ = ga.execute();
                k += 1;
            }
        });
        Arm {
            req: req_rx,
            resp: resp_tx,
            calls: 0,
            best: f64::INFINITY,
            alive: true,
            pending: None,
            handle,
        }
    }

    fn spawn_cma(d: usize, seed: u64, stop: Arc<AtomicBool>, shared: Shared, p: PfParams) -> Arm {
        let (req_tx, req_rx) = channel::<Vec<f64>>();
        let (resp_tx, resp_rx) = channel::<f64>();
        let handle = std::thread::spawn(move || {
            let mut rng = Rng::new(mix(seed, 300));
            let base =
                ((4 + (3.0 * (d as f64).ln()) as usize) as f64 * p.lambda_mult).round() as usize;
            let mut k = 0i32;
            let mut r = 0usize;
            while !stop.load(Ordering::SeqCst) {
                let use_best = p.from_best && r % 2 == 1;
                let best = shared.lock().unwrap().1.clone();
                let mut st = match (use_best, best) {
                    (true, Some(b)) => CmaState::new(b, p.s0, base, None),
                    _ => {
                        let lam = ((base as f64) * p.inc.powi(k)).round() as usize;
                        k += 1;
                        let x0: Vec<f64> = (0..d).map(|_| rng.unit()).collect();
                        CmaState::new(x0, p.sigma0, lam.max(4), None)
                    }
                };
                r += 1;
                let mut restart_calls = 0;
                loop {
                    let (xs, _) = st.ask(&mut rng);
                    let mut fs = Vec::with_capacity(xs.len());
                    for x in &xs {
                        if stop.load(Ordering::SeqCst) || req_tx.send(x.clone()).is_err() {
                            return;
                        }
                        match resp_rx.recv() {
                            Ok(f) => fs.push(f),
                            Err(_) => return,
                        }
                    }
                    restart_calls += fs.len();
                    if restart_done(st.tell(&xs, &fs), restart_calls, p.restart_cap) {
                        break;
                    }
                }
            }
        });
        Arm {
            req: req_rx,
            resp: resp_tx,
            calls: 0,
            best: f64::INFINITY,
            alive: true,
            pending: None,
            handle,
        }
    }

    pub struct Rec {
        pub n: usize,
        pub best: f64,
        pub best_y: Option<Vec<f64>>,
        pub events: Vec<(usize, f64)>,
        pub budget: usize,
    }
    impl Rec {
        fn remaining(&self) -> usize {
            self.budget - self.n
        }
        fn call<F: FnMut(&[f64]) -> f64>(&mut self, g: &mut F, y: &[f64]) -> f64 {
            assert!(self.n < self.budget, "call beyond budget");
            let v = g(y);
            self.n += 1;
            if v.is_finite() && v < self.best {
                self.best = v;
                self.best_y = Some(y.to_vec());
                self.events.push((self.n, v));
            }
            v
        }
    }

    fn schedule<F: FnMut(&[f64]) -> f64>(
        g: &mut F,
        rec: &mut Rec,
        p: PfParams,
        shared: &Shared,
        arms: &mut [Arm; 2],
    ) {
        let mut slice_arm = 0usize;
        let mut slice_left = 0usize;
        let mut warm_turn = 0usize;
        let mut rates = [0.0; 2];
        let mut slice_start_best = f64::INFINITY;
        let mut slice_start_calls = 0;
        while rec.remaining() > 0 {
            if slice_left == 0 {
                let total = arms[0].calls + arms[1].calls;
                slice_arm = if total < 2 * p.warm {
                    warm_turn ^= 1;
                    warm_turn
                } else {
                    let leader = if p.progress_rate && rates[0] != rates[1] {
                        usize::from(rates[1] > rates[0])
                    } else if arms[0].best <= arms[1].best {
                        0
                    } else {
                        1
                    };
                    let trail = 1 - leader;
                    if (arms[trail].calls as f64) < p.share_min * total as f64 {
                        trail
                    } else {
                        leader
                    }
                };
                if !arms[slice_arm].alive {
                    slice_arm = 1 - slice_arm;
                }
                slice_left = if total < 2 * p.warm {
                    p.warm.min(p.chunk)
                } else {
                    p.chunk
                };
                slice_start_best = arms[slice_arm].best;
                slice_start_calls = arms[slice_arm].calls;
            }
            let a = &mut arms[slice_arm];
            if !a.next() {
                slice_left = 0;
                if !arms[0].alive && !arms[1].alive {
                    break;
                }
                continue;
            }
            let y = a.pending.take().unwrap();
            let f = rec.call(g, &y);
            a.calls += 1;
            if f < a.best {
                a.best = f;
            }
            {
                let mut s = shared.lock().unwrap();
                if f < s.0 {
                    *s = (f, Some(y));
                }
            }
            let _ = a.resp.send(f);
            slice_left -= 1;
            if slice_left == 0 && p.progress_rate {
                let gain = log_progress(slice_start_best, a.best, a.calls - slice_start_calls);
                rates[slice_arm] = 0.5 * rates[slice_arm] + 0.5 * gain;
            }
        }
    }

    fn restart_done(natural_stop: bool, calls: usize, cap: usize) -> bool {
        natural_stop || (cap > 0 && calls >= cap)
    }

    fn log_progress(before: f64, after: f64, calls: usize) -> f64 {
        if !before.is_finite() || !after.is_finite() || calls == 0 || after >= before {
            return 0.0;
        }
        let scale = before.abs().max(after.abs()).max(1e-12);
        (before / scale - after / scale).ln_1p() / calls as f64
    }

    fn finish_arms(stop: &AtomicBool, arms: [Arm; 2]) -> Result<(usize, usize), String> {
        stop.store(true, Ordering::SeqCst);
        let counts = (arms[0].calls, arms[1].calls);
        let mut handles = Vec::new();
        for arm in arms {
            drop(arm.resp);
            drop(arm.req);
            handles.push(arm.handle);
        }
        let mut panics = 0;
        for handle in handles {
            if handle.join().is_err() {
                panics += 1;
            }
        }
        if panics > 0 {
            Err(format!("{panics} portfolio arm(s) panicked"))
        } else {
            Ok(counts)
        }
    }

    pub struct Outcome {
        pub rec: Rec,
        pub ga_calls: usize,
        pub cma_calls: usize,
    }

    pub fn run<F: FnMut(&[f64]) -> f64>(
        g: &mut F,
        d: usize,
        seed: u64,
        budget: usize,
        p: PfParams,
    ) -> Outcome {
        let stop = Arc::new(AtomicBool::new(false));
        let shared: Shared = Arc::new(Mutex::new((f64::INFINITY, None)));
        let mut arms = [
            spawn_ga(d, seed, budget, stop.clone(), shared.clone(), p.seed_ga),
            spawn_cma(d, seed, stop.clone(), shared.clone(), p),
        ];
        let mut rec = Rec {
            n: 0,
            best: f64::INFINITY,
            best_y: None,
            events: Vec::new(),
            budget,
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            schedule(g, &mut rec, p, &shared, &mut arms);
        }));
        let joined = finish_arms(&stop, arms);
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
        let (c0, c1) = joined.unwrap_or_else(|e| panic!("{e}"));
        Outcome {
            rec,
            ga_calls: c0,
            cma_calls: c1,
        }
    }
}

// ---- fixed tasks on the unit cube ----

fn sphere(y: &[f64]) -> f64 {
    y.iter().map(|v| (v - 0.3).powi(2)).sum()
}

fn rastrigin(y: &[f64]) -> f64 {
    10.0 * y.len() as f64
        + y.iter()
            .map(|v| v * v - 10.0 * (2.0 * std::f64::consts::PI * v).cos())
            .sum::<f64>()
}

fn rosenbrock(y: &[f64]) -> f64 {
    (0..y.len() - 1)
        .map(|i| 100.0 * (y[i + 1] - y[i] * y[i]).powi(2) + (1.0 - y[i]).powi(2))
        .sum()
}

/// Prototype config `pf:smin=0.4,chunk=400,lm=4` (dev-selected);
/// remaining fields are the prototype defaults.
fn proto_params() -> proto::PfParams {
    proto::PfParams {
        chunk: 400,
        share_min: 0.4,
        warm: 600,
        sigma0: 0.3,
        inc: 2.0,
        from_best: false,
        s0: 0.05,
        seed_ga: false,
        lambda_mult: 4.0,
        restart_cap: 0,
        progress_rate: false,
    }
}

fn lib_params(seed: u64, budget: usize) -> PortfolioParams {
    PortfolioParams {
        seed,
        max_evaluations: budget,
        ga_options: proto::reference_options(seed, budget),
        chunk: 400,
        share_min: 0.4,
        warm: 600,
        sigma0: 0.3,
        inc: 2.0,
        from_best: false,
        s0: 0.05,
        seed_ga: false,
        lambda_mult: 4.0,
        restart_cap: 0,
        progress_rate: false,
        final_reevaluation: None,
        final_reevaluation_cma_means: 0,
        final_reevaluation_median: false,
        evaluation_threads: None,
    }
}

fn unit_vars(d: usize) -> Vec<Variable> {
    (0..d)
        .map(|_| Variable::new(0.0, 1.0, None).unwrap())
        .collect()
}

fn assert_equivalent(
    name: &str,
    d: usize,
    seed: u64,
    budget: usize,
    g: impl Fn(&[f64]) -> f64 + Copy,
) {
    let mut g1 = g;
    let mut g2 = g;
    let reference = proto::run(&mut g1, d, seed, budget, proto_params());
    let vars = unit_vars(d);
    let result = run_portfolio(&mut g2, &vars, &lib_params(seed, budget)).unwrap();
    assert_eq!(reference.rec.n, budget, "{name}: prototype budget");
    assert_eq!(result.evaluations, budget, "{name}: library budget");
    assert_eq!(result.ga_calls, reference.ga_calls, "{name}: ga_calls");
    assert_eq!(result.cma_calls, reference.cma_calls, "{name}: cma_calls");
    assert_eq!(
        result.best.to_bits(),
        reference.rec.best.to_bits(),
        "{name}: best"
    );
    assert_eq!(
        result.best_point, reference.rec.best_y,
        "{name}: best point"
    );
    assert_eq!(
        result.best_trace.len(),
        reference.rec.events.len(),
        "{name}: trace length"
    );
    for (a, b) in result.best_trace.iter().zip(&reference.rec.events) {
        assert_eq!(a.0, b.0, "{name}: trace call index");
        assert_eq!(a.1.to_bits(), b.1.to_bits(), "{name}: trace value");
    }
}

#[test]
fn library_portfolio_matches_prototype_pf_smin04_chunk400_lm4() {
    const B: usize = 12_000;
    assert_equivalent("sphere-d2-seed1", 2, 64_001_001, B, sphere);
    assert_equivalent("sphere-d2-seed2", 2, 64_001_002, B, sphere);
    assert_equivalent("rastrigin-d7-seed1", 7, 64_007_001, B, rastrigin);
    assert_equivalent("rosenbrock-d20-seed1", 20, 64_020_001, B, rosenbrock);
}

#[test]
fn exact_budget_is_never_exceeded_and_call_split_is_recorded() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut objective = move |x: &[f64]| {
        c.fetch_add(1, Ordering::SeqCst);
        sphere(x)
    };
    let params = PortfolioParams {
        seed: 11,
        max_evaluations: 2_500,
        chunk: 100,
        warm: 50,
        share_min: 0.3,
        ..PortfolioParams::default()
    };
    let result = run_portfolio(&mut objective, &unit_vars(3), &params).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2_500);
    assert_eq!(result.evaluations, 2_500);
    assert_eq!(result.ga_calls + result.cma_calls, 2_500);
    assert!(result.ga_calls > 0 && result.cma_calls > 0);
    assert!(result.cma_restarts >= 1, "CMA must have started a run");
    assert!(!result.best_trace.is_empty());
    assert_eq!(result.best_trace.last().map(|(_, f)| *f), Some(result.best));
    // trace indices are strictly increasing and within the budget
    let mut prev = 0;
    for (n, _) in &result.best_trace {
        assert!(*n > prev && *n <= 2_500);
        prev = *n;
    }
}

#[test]
fn same_seed_is_bit_deterministic() {
    let run = || {
        let mut objective = |x: &[f64]| rastrigin(x);
        let params = PortfolioParams {
            seed: 77,
            max_evaluations: 1_500,
            chunk: 120,
            warm: 80,
            share_min: 0.25,
            ..PortfolioParams::default()
        };
        run_portfolio(&mut objective, &unit_vars(5), &params).unwrap()
    };
    let a = run();
    let b = run();
    assert_eq!(a.evaluations, b.evaluations);
    assert_eq!(a.ga_calls, b.ga_calls);
    assert_eq!(a.cma_calls, b.cma_calls);
    assert_eq!(a.best.to_bits(), b.best.to_bits());
    assert_eq!(a.best_point, b.best_point);
    assert_eq!(a.best_trace.len(), b.best_trace.len());
    for (x, y) in a.best_trace.iter().zip(&b.best_trace) {
        assert_eq!(x.0, y.0);
        assert_eq!(x.1.to_bits(), y.1.to_bits());
    }
    // a different seed changes the run (different arm split), same budget
    let mut objective = |x: &[f64]| rastrigin(x);
    let other = run_portfolio(
        &mut objective,
        &unit_vars(5),
        &PortfolioParams {
            seed: 78,
            max_evaluations: 1_500,
            chunk: 120,
            warm: 80,
            share_min: 0.25,
            ..PortfolioParams::default()
        },
    )
    .unwrap();
    assert_eq!(other.evaluations, 1_500);
    assert!(
        other.ga_calls != a.ga_calls || other.best_trace != a.best_trace,
        "different seed must change the deterministic run"
    );
}

#[test]
fn progress_rate_variant_keeps_the_exact_budget_and_is_deterministic() {
    let run = || {
        let mut objective = |x: &[f64]| rosenbrock(x);
        let params = PortfolioParams {
            seed: 5,
            max_evaluations: 1_200,
            chunk: 90,
            warm: 60,
            share_min: 0.2,
            progress_rate: true,
            ..PortfolioParams::default()
        };
        run_portfolio(&mut objective, &unit_vars(4), &params).unwrap()
    };
    let a = run();
    let b = run();
    assert_eq!(a.evaluations, 1_200);
    assert_eq!(a.ga_calls + a.cma_calls, 1_200);
    assert_eq!(a.best_trace, b.best_trace);
    assert_eq!(a.ga_calls, b.ga_calls);
}

#[test]
fn objective_is_called_only_on_the_calling_thread() {
    let main = std::thread::current().id();
    let ids: Arc<Mutex<Vec<std::thread::ThreadId>>> = Arc::new(Mutex::new(Vec::new()));
    let ids2 = ids.clone();
    let mut objective = move |x: &[f64]| {
        ids2.lock().unwrap().push(std::thread::current().id());
        sphere(x)
    };
    let params = PortfolioParams {
        seed: 3,
        max_evaluations: 800,
        chunk: 64,
        warm: 40,
        ..PortfolioParams::default()
    };
    let result = run_portfolio(&mut objective, &unit_vars(2), &params).unwrap();
    assert_eq!(result.evaluations, 800);
    let ids = ids.lock().unwrap();
    assert_eq!(ids.len(), 800);
    assert!(ids.iter().all(|id| *id == main));
}

#[test]
fn objective_panic_becomes_typed_error_and_the_worker_is_joined() {
    let mut n = 0usize;
    let mut objective = |x: &[f64]| {
        n += 1;
        if n == 50 {
            panic!("injected objective panic");
        }
        sphere(x)
    };
    let params = PortfolioParams {
        seed: 9,
        max_evaluations: 500,
        chunk: 32,
        warm: 16,
        ..PortfolioParams::default()
    };
    let result = run_portfolio(&mut objective, &unit_vars(2), &params);
    match result {
        Err(PortfolioError::Panic(msg)) => assert!(msg.contains("injected objective panic")),
        other => panic!("expected Err(Panic), got {other:?}"),
    }
    // the run is over: a fresh portfolio works normally afterwards (no leaked stop flag)
    let mut objective2 = |x: &[f64]| sphere(x);
    let params2 = PortfolioParams {
        seed: 9,
        max_evaluations: 300,
        chunk: 32,
        warm: 16,
        ..PortfolioParams::default()
    };
    let ok = run_portfolio(&mut objective2, &unit_vars(2), &params2).unwrap();
    assert_eq!(ok.evaluations, 300);
}

#[test]
fn invalid_inputs_are_rejected_with_zero_objective_calls() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let mut objective = move |x: &[f64]| {
        c.fetch_add(1, Ordering::SeqCst);
        sphere(x)
    };
    let base = PortfolioParams {
        seed: 1,
        max_evaluations: 200,
        ..PortfolioParams::default()
    };
    // discrete (stepped) variable
    let r = run_portfolio(
        &mut objective,
        &[Variable::new(0.0, 1.0, Some(0.25)).unwrap()],
        &base,
    );
    assert!(matches!(r, Err(PortfolioError::Configuration(_))));
    // effectively discrete grid (huge number of points is still a step here: rejected by contract)
    let r = run_portfolio(
        &mut objective,
        &[Variable::new(-5.0, 5.0, Some(1e-12)).unwrap()],
        &base,
    );
    assert!(matches!(r, Err(PortfolioError::Configuration(_))));
    // degenerate bounds
    let r = run_portfolio(
        &mut objective,
        &[Variable::new(0.5, 0.5, None).unwrap()],
        &base,
    );
    assert!(matches!(r, Err(PortfolioError::Configuration(_))));
    // empty variable set
    let r = run_portfolio(&mut objective, &[], &base);
    assert!(matches!(r, Err(PortfolioError::Configuration(_))));
    // non-continuous domain with a non-unit interval is fine, but bad params are not
    let mut bad = base.clone();
    bad.share_min = 0.6;
    let r = run_portfolio(&mut objective, &unit_vars(2), &bad);
    assert!(matches!(r, Err(PortfolioError::Configuration(_))));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn non_unit_domain_maps_cma_points_into_the_declared_bounds() {
    let mut objective = |x: &[f64]| {
        assert!(x.iter().all(|v| (-5.0..=5.0).contains(v)));
        x.iter().map(|v| (v - 1.0).powi(2)).sum::<f64>()
    };
    let vars = vec![Variable::new(-5.0, 5.0, None).unwrap(); 4];
    let params = PortfolioParams {
        seed: 21,
        max_evaluations: 900,
        chunk: 64,
        warm: 32,
        ..PortfolioParams::default()
    };
    let result = run_portfolio(&mut objective, &vars, &params).unwrap();
    assert_eq!(result.evaluations, 900);
    let best = result.best_point.expect("finite best");
    assert!(best.iter().all(|v| (-5.0..=5.0).contains(v)));
    // sphere-like task with optimum at x=1 inside the domain: the portfolio should get close
    assert!(result.best < 1.0, "best = {}", result.best);
}

// ---------------------------------------------------------------------------
// PL-02: kompletan javni S1 preset i kompletan trag poziva
// na malom skupu naspram fiksiranog prototipa (bez ponavljanja eksperimenta).
// ---------------------------------------------------------------------------

/// Samo preklapanje rasporedivača na `PortfolioParams::default()` (stari README primer)
/// NE reprodukuje zamrznuti S1 trag, jer zamrznuti preset koristi i referentne GA opcije.
#[test]
fn pl02_plain_default_ga_options_do_not_reproduce_the_frozen_preset_trace() {
    const B: usize = 2_400;
    let seed = 64_002_007u64;
    let d = 7;
    // README-stil: samo chunk/share_min/lambda_mult preko podrazumevanih opcija
    let pts = Arc::new(Mutex::new(Vec::<Vec<u64>>::new()));
    let p2 = pts.clone();
    let mut obj = move |x: &[f64]| {
        p2.lock()
            .unwrap()
            .push(x.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        rastrigin(x)
    };
    let readme_style = PortfolioParams {
        seed,
        max_evaluations: B,
        chunk: 400,
        share_min: 0.4,
        lambda_mult: 4.0,
        ..PortfolioParams::default()
    };
    let r_readme = run_portfolio(&mut obj, &unit_vars(d), &readme_style).unwrap();
    let lib_trace = pts.lock().unwrap().clone();
    // zamrznuti prototip (referentne GA opcije + isti raspored)
    let pts2 = Arc::new(Mutex::new(Vec::<Vec<u64>>::new()));
    let p3 = pts2.clone();
    let mut obj2 = move |y: &[f64]| {
        p3.lock()
            .unwrap()
            .push(y.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        rastrigin(y)
    };
    let reference = proto::run(&mut obj2, d, seed, B, proto_params());
    let proto_trace = pts2.lock().unwrap().clone();
    assert_eq!(r_readme.evaluations, B);
    assert_eq!(reference.rec.n, B);
    let first_diff = lib_trace.iter().zip(&proto_trace).position(|(a, b)| a != b);
    println!("PL-02 first diverging call (0-based): {first_diff:?}");
    assert!(
        first_diff.is_some(),
        "podrazumevani ga_options (bez s1_preset) NE smeju poklopiti zamrznuti S1 trag"
    );
}

/// Javni preset mora biti tačno zamrznuta S1 konfiguracija `pf:smin=0.4,chunk=400,lm=4`
/// sa referentnim GA šablonom; obični `Default` ostaje nepromenjen (opt-in).
#[test]
fn pl02_s1_preset_is_the_frozen_study_configuration() {
    let p = PortfolioParams::s1_preset(20261122, 12_000);
    assert_eq!(p.seed, 20261122);
    assert_eq!(p.max_evaluations, 12_000);
    assert_eq!(p.chunk, 400);
    assert_eq!(p.share_min, 0.4);
    assert_eq!(p.warm, 600);
    assert_eq!(p.sigma0, 0.3);
    assert_eq!(p.inc, 2.0);
    assert!(!p.from_best);
    assert_eq!(p.s0, 0.05);
    assert!(!p.seed_ga);
    assert_eq!(p.lambda_mult, 4.0);
    assert_eq!(p.restart_cap, 0);
    assert!(!p.progress_rate);
    let g = &p.ga_options;
    assert_eq!(g.population_size, 64);
    assert_eq!(g.timeout, None);
    assert_eq!(g.exit_criterion, ExitCriterion::Generations);
    assert_eq!(g.number_of_generations, Some(1_000_000 - 1));
    assert_eq!(g.population_mutation_fraction, 0.6);
    assert_eq!(g.decision_variable_mutation_fraction, 0.6);
    assert_eq!(g.crossover_probability, 0.5);
    assert_eq!(g.keep_elitism_percentage, 50.0);
    assert_eq!(g.immigration_number, 0);
    assert!(!g.ensure_unique_individuals);
    assert_eq!(g.mutation_operators.as_ref().map(Vec::len), Some(3));
    // podrazumevano ostaje nepromenjeno (opt-in preset)
    let d = PortfolioParams::default();
    assert_eq!(d.ga_options.population_size, 32);
    assert_eq!(d.chunk, 200);
    assert_eq!(d.share_min, 0.2);
    assert_eq!(d.warm, 600);
    assert_eq!(d.lambda_mult, 1.0);
}

/// Kompletan trag stvarno pozvanih tačaka (bitovi, redosled) javnog S1 preseta na malom
/// budžetu mora biti identičan fiksiranom prototipu sa istim rasporedom — bez ponavljanja S1.
#[test]
fn pl02_s1_preset_full_call_trace_matches_the_frozen_prototype_on_a_small_case() {
    const B: usize = 2_400;
    let seed = 64_002_007u64;
    let d = 7;
    let pts = Arc::new(Mutex::new(Vec::<Vec<u64>>::new()));
    let p2 = pts.clone();
    let mut obj = move |x: &[f64]| {
        p2.lock()
            .unwrap()
            .push(x.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        rastrigin(x)
    };
    let params = PortfolioParams {
        max_evaluations: B,
        ..PortfolioParams::s1_preset(seed, B)
    };
    let lib = run_portfolio(&mut obj, &unit_vars(d), &params).unwrap();
    let lib_trace = pts.lock().unwrap().clone();
    let pts2 = Arc::new(Mutex::new(Vec::<Vec<u64>>::new()));
    let p3 = pts2.clone();
    let mut obj2 = move |y: &[f64]| {
        p3.lock()
            .unwrap()
            .push(y.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        rastrigin(y)
    };
    let reference = proto::run(&mut obj2, d, seed, B, proto_params());
    let proto_trace = pts2.lock().unwrap().clone();
    assert_eq!(lib_trace.len(), B);
    assert_eq!(proto_trace.len(), B);
    assert_eq!(
        lib_trace, proto_trace,
        "kompletan trag pozvanih tačaka (bitovi) mora biti identičan prototipu"
    );
    assert_eq!(lib.ga_calls, reference.ga_calls);
    assert_eq!(lib.cma_calls, reference.cma_calls);
    assert_eq!(lib.best.to_bits(), reference.rec.best.to_bits());
    assert_eq!(lib.best_trace.len(), reference.rec.events.len());
    for (a, b) in lib.best_trace.iter().zip(&reference.rec.events) {
        assert_eq!(a.0, b.0);
        assert_eq!(a.1.to_bits(), b.1.to_bits());
    }
}
