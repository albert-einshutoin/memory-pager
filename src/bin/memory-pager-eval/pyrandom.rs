// Copied from albert-einshutoin/qzt, examples/onecomp-comparable/pyrandom.rs at
// commit 169e21ae77070f8f0f3b382137794e1ee826cb76 (qzt PR #353).
// qzt is licensed MIT OR Apache-2.0; this copy is used under the MIT license.
// Copyright (c) the qzt authors. Local changes are marked "memory-pager:".

//! CPython-compatible `random.Random` subset (MT19937).
//!
//! The comparison only holds if qzt sees the same generated bodies and the same
//! sampled needles as the reference benchmark, which draws both from Python's
//! `random.Random(seed)`. This reproduces `seed(int)`, `getrandbits(k <= 32)`
//! and `choice` bit-for-bit.

const N: usize = 624;
const M: usize = 397;
const MATRIX_A: u32 = 0x9908_b0df;
const UPPER_MASK: u32 = 0x8000_0000;
const LOWER_MASK: u32 = 0x7fff_ffff;

pub struct PyRandom {
    state: [u32; N],
    index: usize,
}

impl PyRandom {
    /// Equivalent to `random.Random(seed)` for a non-negative integer seed.
    pub fn new(seed: u64) -> Self {
        // CPython splits abs(seed) into little-endian 32-bit words; zero is [0].
        let low = u32::try_from(seed & 0xffff_ffff).unwrap_or(0);
        let high = u32::try_from(seed >> 32).unwrap_or(0);
        let key: Vec<u32> = if high == 0 {
            vec![low]
        } else {
            vec![low, high]
        };
        let mut rng = Self {
            state: [0; N],
            index: N,
        };
        rng.init_by_array(&key);
        rng
    }

    fn init_genrand(&mut self, seed: u32) {
        self.state[0] = seed;
        for i in 1..N {
            let previous = self.state[i - 1];
            self.state[i] = 1_812_433_253_u32
                .wrapping_mul(previous ^ (previous >> 30))
                .wrapping_add(u32::try_from(i).unwrap_or(0));
        }
        self.index = N;
    }

    fn init_by_array(&mut self, key: &[u32]) {
        self.init_genrand(19_650_218);
        let mut i = 1;
        let mut j = 0;
        for _ in 0..N.max(key.len()) {
            let previous = self.state[i - 1];
            self.state[i] = (self.state[i] ^ (previous ^ (previous >> 30)).wrapping_mul(1_664_525))
                .wrapping_add(key[j])
                .wrapping_add(u32::try_from(j).unwrap_or(0));
            i += 1;
            j += 1;
            if i >= N {
                self.state[0] = self.state[N - 1];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
        }
        for _ in 0..N - 1 {
            let previous = self.state[i - 1];
            self.state[i] = (self.state[i]
                ^ (previous ^ (previous >> 30)).wrapping_mul(1_566_083_941))
            .wrapping_sub(u32::try_from(i).unwrap_or(0));
            i += 1;
            if i >= N {
                self.state[0] = self.state[N - 1];
                i = 1;
            }
        }
        self.state[0] = 0x8000_0000;
    }

    fn twist(&mut self) {
        for k in 0..N {
            let y = (self.state[k] & UPPER_MASK) | (self.state[(k + 1) % N] & LOWER_MASK);
            let mag = if y & 1 == 0 { 0 } else { MATRIX_A };
            self.state[k] = self.state[(k + M) % N] ^ (y >> 1) ^ mag;
        }
        self.index = 0;
    }

    fn next_u32(&mut self) -> u32 {
        if self.index >= N {
            self.twist();
        }
        let mut y = self.state[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }

    /// `getrandbits(k)` for `1 <= k <= 32`.
    pub fn getrandbits(&mut self, k: u32) -> u32 {
        debug_assert!((1..=32).contains(&k));
        self.next_u32() >> (32 - k)
    }

    /// `_randbelow(n)` via rejection sampling on `n.bit_length()` bits.
    pub fn randbelow(&mut self, n: usize) -> usize {
        let n = u32::try_from(n).expect("choice population must fit in 32 bits");
        assert!(n > 0, "cannot choose from an empty sequence");
        let k = u32::BITS - n.leading_zeros();
        loop {
            let r = self.getrandbits(k);
            if r < n {
                return r as usize;
            }
        }
    }

    /// `choice(seq)`.
    pub fn choice<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.randbelow(items.len())]
    }
}

#[cfg(test)]
mod tests {
    use super::PyRandom;

    // Expected values were produced by CPython 3.13 `random.Random`.
    #[test]
    fn matches_cpython_getrandbits_for_the_reference_seed() {
        let mut rng = PyRandom::new(20_260_829);
        let values: Vec<u32> = (0..3).map(|_| rng.getrandbits(32)).collect();
        assert_eq!(values, [2_590_901_963, 1_770_195_935, 1_464_002_830]);
    }

    #[test]
    fn matches_cpython_randrange_sequences() {
        let mut rng = PyRandom::new(20_260_829);
        let small: Vec<usize> = (0..5).map(|_| rng.randbelow(45)).collect();
        let large: Vec<usize> = (0..3).map(|_| rng.randbelow(2000)).collect();
        assert_eq!(small, [38, 26, 21, 42, 41]);
        assert_eq!(large, [1962, 143, 85]);
    }

    #[test]
    fn matches_cpython_zero_and_multiword_seeds() {
        assert_eq!(PyRandom::new(0).getrandbits(32), 3_626_764_237);
        assert_eq!(PyRandom::new((1 << 40) + 5).getrandbits(32), 2_166_296_868);
    }
}
