//! Small deterministic PRNG, independent of platform and global mutable state.
//! No claim is made that sequences match Python's random/NumPy.
/// Deterministic pseudo-random number generator (xorshift64*), seeded explicitly.
///
/// The whole state is held by value: two generators created with the same seed
/// produce the same stream of draws. Seed `0` is mapped to a fixed nonzero
/// constant, so every `u64` seed yields a stream. The generator uses no global
/// mutable state and performs no I/O; integer draws are identical on every
/// platform. No claim is made that the sequences match Python's `random`/NumPy.
///
/// `Clone` copies the whole state, so a clone continues with exactly the same draws.
#[derive(Clone, Debug)]
pub struct Rng {
    state: u64,
    normal_spare: Option<f64>,
}
impl Rng {
    /// Create a generator from `seed`. The same seed always reproduces the same
    /// stream; `0` is treated as the nonzero constant `0x9e3779b97f4a7c15`.
    ///
    /// # Example
    ///
    /// ```
    /// use gadapt::Rng;
    /// assert_eq!(Rng::new(42).next_u64(), Rng::new(42).next_u64());
    /// ```
    pub fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 { 0x9e3779b97f4a7c15 } else { seed },
            normal_spare: None,
        }
    }
    /// Draw the next raw 64-bit word of the xorshift64* stream.
    pub fn next_u64(&mut self) -> u64 {
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        self.state.wrapping_mul(0x2545f4914f6cdd1d)
    }
    /// Draw a uniform `f64` in `[0, 1)` with 53-bit resolution.
    pub fn unit(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / 9007199254740992.0)
    }
    /// Draw an index in `0..stop` without bias from reducing a uniform word.
    /// Panics if `stop` is zero.
    pub fn usize(&mut self, stop: usize) -> usize {
        assert!(stop > 0);
        let bound = stop as u64;
        let mut product = self.next_u64() as u128 * bound as u128;
        if (product as u64) < bound {
            let threshold = bound.wrapping_neg() % bound;
            while (product as u64) < threshold {
                product = self.next_u64() as u128 * bound as u128;
            }
        }
        (product >> 64) as usize
    }
    /// Draw `true` with probability `probability` (a single `unit() < probability`
    /// comparison; `p <= 0.0` and NaN are always false, `p >= 1.0` always true).
    pub fn bool(&mut self, probability: f64) -> bool {
        self.unit() < probability
    }
    /// Draw a standard normal value (Box–Muller); one spare value is cached, so
    /// consecutive draws stay deterministic for a given seed and build.
    pub fn normal(&mut self) -> f64 {
        if let Some(spare) = self.normal_spare.take() {
            return spare;
        }
        let u1 = (1.0 - self.unit()).max(f64::MIN_POSITIVE);
        let theta = 2.0 * std::f64::consts::PI * self.unit();
        let radius = (-2.0 * u1.ln()).sqrt();
        let (sin, cos) = theta.sin_cos();
        self.normal_spare = Some(radius * sin);
        radius * cos
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seeded_normal_stream_is_finite_and_reproducible() {
        let mut a = Rng::new(17);
        let mut b = Rng::new(17);
        for _ in 0..5000 {
            let x = a.normal();
            let y = b.normal();
            assert!(x.is_finite());
            assert_eq!(x, y);
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn wide_integer_draws_reject_the_excess_word_region() {
        let bound = (1usize << 63) + 1;
        // The first seed-3 product falls in the excess region. The second
        // accepted product maps to this independently calculated index.
        assert_eq!(Rng::new(3).usize(bound), 123_701_643_663_775_659);
        assert_eq!(Rng::new(11).usize(bound), 2_515_020_600_359_596_010);
    }

    #[test]
    fn bounded_draws_cover_integer_boundaries_and_repeat_for_the_same_seed() {
        let mut a = Rng::new(71);
        let mut b = Rng::new(71);
        for bound in [1, 2, 3, 17, 1_000_000_001, usize::MAX] {
            for _ in 0..64 {
                let index = a.usize(bound);
                assert!(index < bound);
                assert_eq!(index, b.usize(bound));
            }
        }
    }
}
