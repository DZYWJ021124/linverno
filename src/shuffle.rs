use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

/// OS-entropy-seeded SplitMix64 PRNG + unbiased Fisher-Yates shuffler.
/// Uses `std::collections::hash_map::RandomState` (Windows BCryptGenRandom CSPRNG) mixed with
/// nanosecond wall clock & PID so every launch starts with genuinely unpredictable entropy.
pub struct ShuffleRng {
    state: u64,
}

impl ShuffleRng {
    pub fn from_os_entropy() -> Self {
        let mut h1 = RandomState::new().build_hasher();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        h1.write_u128(nanos);
        h1.write_u32(std::process::id());
        let a = h1.finish();

        let mut h2 = RandomState::new().build_hasher();
        h2.write_u64(a.rotate_left(27));
        let b = h2.finish();

        let mut rng = Self {
            state: a ^ b ^ 0x9e37_79b9_7f4a_7c15,
        };
        let _ = rng.next_u64();
        let _ = rng.next_u64();
        rng
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Unbiased uniform integer in `0..upper` (Lemire's rejection-free/near-divisionless method).
    #[inline]
    pub fn gen_range(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        let u = upper as u64;
        let threshold = u.wrapping_neg() % u;
        loop {
            let r = self.next_u64();
            if r >= threshold {
                return (r % u) as usize;
            }
        }
    }

    /// Classic Knuth / Fisher-Yates uniform in-place shuffle.
    pub fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = self.gen_range(i + 1);
            slice.swap(i, j);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_entropy_rng_produces_distinct_fisher_yates_decks() {
        let mut r1 = ShuffleRng::from_os_entropy();
        let mut r2 = ShuffleRng::from_os_entropy();
        let mut d1: Vec<usize> = (0..50).collect();
        let mut d2: Vec<usize> = (0..50).collect();
        r1.shuffle(&mut d1);
        r2.shuffle(&mut d2);
        assert_ne!(d1, d2, "two OS-seeded shuffles must not repeat the same order");
        let mut sorted = d1.clone();
        sorted.sort();
        assert_eq!(sorted, (0..50).collect::<Vec<_>>());
    }
}
