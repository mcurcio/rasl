//! numpy-compatible random numbers: `SeedSequence`, the `PCG64` bit generator and the
//! `Generator` methods rasl's nodes call, bit for bit.
//!
//! rasl's random nodes (`Twinkle`, `SeededRandom`, `RandomMap`, `Allocate`) seed numpy's
//! `Generator(PCG64(seed))` or `default_rng(seed)` (the same thing) and must draw the same
//! numbers in Rust for parity. This follows numpy 2.x's C sources: `bit_generator.pyx`
//! (SeedSequence), `pcg64.h` (XSL-RR 128/64), `distributions.c` (bounded integers, Lemire's
//! method, buffered 32-bit draws) and `_generator.pyx` (shuffle, Floyd's sampling).
//! `v2/parity/fixtures/rng.json` holds numpy's own draws, and the tests replay them; it is
//! written by `tools/parity/rng_fixture.py`, which lands with the parity harness (PR 34).

/// A draw numpy refuses with `ValueError`; the message is numpy's.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct RngError(pub String);

const INIT_A: u32 = 0x43b0_d7e5;
const MULT_A: u32 = 0x931e_8875;
const INIT_B: u32 = 0x8b51_f9dd;
const MULT_B: u32 = 0x58f3_8ded;
const MIX_MULT_L: u32 = 0xca01_f9dd;
const MIX_MULT_R: u32 = 0x4973_f715;
const XSHIFT: u32 = 16;
const POOL_SIZE: usize = 4;

/// numpy's `SeedSequence` for an integer seed with no spawn key: mixes the seed's 32-bit
/// words into a pool of four words, from which [`SeedSequence::generate_state`] draws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedSequence {
    pool: [u32; POOL_SIZE],
}

fn hashmix(value: u32, hash_const: &mut u32) -> u32 {
    let mut value = value ^ *hash_const;
    *hash_const = hash_const.wrapping_mul(MULT_A);
    value = value.wrapping_mul(*hash_const);
    value ^ (value >> XSHIFT)
}

fn mix(x: u32, y: u32) -> u32 {
    let result = MIX_MULT_L
        .wrapping_mul(x)
        .wrapping_sub(MIX_MULT_R.wrapping_mul(y));
    result ^ (result >> XSHIFT)
}

impl SeedSequence {
    /// The sequence for a non-negative integer seed of any size (numpy accepts big ints;
    /// `u128` covers every seed rasl and its tests use).
    pub fn new(seed: u128) -> Self {
        let mut entropy = Vec::new();
        let mut n = seed;
        if n == 0 {
            entropy.push(0);
        }
        while n > 0 {
            entropy.push((n & 0xffff_ffff) as u32);
            n >>= 32;
        }
        Self::from_words(&entropy)
    }

    /// The sequence for a seed given as its 32-bit words, least significant first (how
    /// numpy splits an integer of any size; zero is `[0]`).
    pub fn from_words(entropy: &[u32]) -> Self {
        let mut pool = [0u32; POOL_SIZE];
        let mut hash_const = INIT_A;
        for (i, slot) in pool.iter_mut().enumerate() {
            *slot = hashmix(entropy.get(i).copied().unwrap_or(0), &mut hash_const);
        }
        for i_src in 0..POOL_SIZE {
            for i_dst in 0..POOL_SIZE {
                if i_src != i_dst {
                    let h = hashmix(pool[i_src], &mut hash_const);
                    pool[i_dst] = mix(pool[i_dst], h);
                }
            }
        }
        for &word in entropy.iter().skip(POOL_SIZE) {
            for slot in pool.iter_mut() {
                let h = hashmix(word, &mut hash_const);
                *slot = mix(*slot, h);
            }
        }
        Self { pool }
    }

    /// The mixed pool of four words.
    pub fn pool(&self) -> [u32; POOL_SIZE] {
        self.pool
    }

    /// `generate_state(n, np.uint32)`: `n` words drawn from the pool.
    pub fn generate_state_u32(&self, n: usize) -> Vec<u32> {
        let mut hash_const = INIT_B;
        (0..n)
            .map(|i| {
                let mut value = self.pool[i % POOL_SIZE] ^ hash_const;
                hash_const = hash_const.wrapping_mul(MULT_B);
                value = value.wrapping_mul(hash_const);
                value ^ (value >> XSHIFT)
            })
            .collect()
    }

    /// `generate_state(n, np.uint64)`: pairs of words, low word first.
    pub fn generate_state_u64(&self, n: usize) -> Vec<u64> {
        self.generate_state_u32(n * 2)
            .chunks(2)
            .map(|pair| u64::from(pair[0]) | (u64::from(pair[1]) << 32))
            .collect()
    }
}

const PCG_MULTIPLIER: u128 = 0x2360_ed05_1fc6_5da4_4385_df64_9fcc_f645;

/// numpy's `PCG64` bit generator (XSL-RR 128/64), with its buffered 32-bit half word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pcg64 {
    state: u128,
    inc: u128,
    /// The high half of the last 64-bit draw, held for the next 32-bit draw.
    buffered: Option<u32>,
}

impl Pcg64 {
    /// `PCG64(seed)`: seeded through [`SeedSequence`].
    pub fn new(seed: u128) -> Self {
        Self::from_seed_sequence(&SeedSequence::new(seed))
    }

    /// `PCG64(seed_sequence)`.
    pub fn from_seed_sequence(seq: &SeedSequence) -> Self {
        let words = seq.generate_state_u64(4);
        let initstate = (u128::from(words[0]) << 64) | u128::from(words[1]);
        let initseq = (u128::from(words[2]) << 64) | u128::from(words[3]);
        let mut rng = Self {
            state: 0,
            inc: (initseq << 1) | 1,
            buffered: None,
        };
        rng.step();
        rng.state = rng.state.wrapping_add(initstate);
        rng.step();
        rng
    }

    /// The 128-bit state and increment (numpy's `bit_generator.state`).
    pub fn state(&self) -> (u128, u128) {
        (self.state, self.inc)
    }

    fn step(&mut self) {
        self.state = self
            .state
            .wrapping_mul(PCG_MULTIPLIER)
            .wrapping_add(self.inc);
    }

    /// The next 64 raw bits (`random_raw`); leaves the 32-bit buffer as it is.
    pub fn next_u64(&mut self) -> u64 {
        self.step();
        let hi = (self.state >> 64) as u64;
        let lo = self.state as u64;
        let rot = (self.state >> 122) as u32;
        (hi ^ lo).rotate_right(rot)
    }

    /// The next 32 bits: the buffered high half if there is one, else the low half of a new
    /// 64-bit draw, keeping its high half.
    pub fn next_u32(&mut self) -> u32 {
        if let Some(high) = self.buffered.take() {
            return high;
        }
        let next = self.next_u64();
        self.buffered = Some((next >> 32) as u32);
        next as u32
    }
}

/// numpy's `Generator` over [`Pcg64`]: the methods rasl calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generator {
    bits: Pcg64,
}

impl Generator {
    /// `Generator(PCG64(seed))`, which is also `default_rng(seed)`.
    pub fn new(seed: u128) -> Self {
        Self {
            bits: Pcg64::new(seed),
        }
    }

    /// A generator over a given bit generator.
    pub fn from_bits(bits: Pcg64) -> Self {
        Self { bits }
    }

    /// The bit generator.
    pub fn bit_generator(&mut self) -> &mut Pcg64 {
        &mut self.bits
    }

    /// `random()`: a float64 in [0, 1) from 53 bits.
    pub fn random_f64(&mut self) -> f64 {
        (self.bits.next_u64() >> 11) as f64 * (1.0 / 9_007_199_254_740_992.0)
    }

    /// `random(dtype=np.float32)`: a float32 in [0, 1) from 24 bits of a 32-bit draw.
    pub fn random_f32(&mut self) -> f32 {
        (self.bits.next_u32() >> 8) as f32 * (1.0 / 16_777_216.0)
    }

    /// `random(n)` as float64.
    pub fn random_f64_n(&mut self, n: usize) -> Vec<f64> {
        (0..n).map(|_| self.random_f64()).collect()
    }

    /// `random(n, dtype=np.float32)`.
    pub fn random_f32_n(&mut self, n: usize) -> Vec<f32> {
        (0..n).map(|_| self.random_f32()).collect()
    }

    /// One integer in `0..=range` (numpy's `random_bounded_uint64` with Lemire's method).
    fn bounded(&mut self, range: u64) -> u64 {
        if range == 0 {
            0
        } else if range <= 0xffff_ffff {
            if range == 0xffff_ffff {
                return u64::from(self.bits.next_u32());
            }
            let excl = range as u32 + 1;
            let mut m = u64::from(self.bits.next_u32()) * u64::from(excl);
            let mut leftover = m as u32;
            if leftover < excl {
                let threshold = (u32::MAX - range as u32) % excl;
                while leftover < threshold {
                    m = u64::from(self.bits.next_u32()) * u64::from(excl);
                    leftover = m as u32;
                }
            }
            m >> 32
        } else if range == u64::MAX {
            self.bits.next_u64()
        } else {
            let excl = range + 1;
            let mut m = u128::from(self.bits.next_u64()) * u128::from(excl);
            let mut leftover = m as u64;
            if leftover < excl {
                let threshold = (u64::MAX - range) % excl;
                while leftover < threshold {
                    m = u128::from(self.bits.next_u64()) * u128::from(excl);
                    leftover = m as u64;
                }
            }
            (m >> 64) as u64
        }
    }

    /// `integers(low, high, size=n, endpoint=False, dtype=np.int64)`.
    ///
    /// # Errors
    /// numpy's message if `high <= low` (numpy raises `ValueError`); nothing is drawn.
    pub fn integers(&mut self, low: i64, high: i64, n: usize) -> Result<Vec<i64>, RngError> {
        if high <= low {
            return Err(RngError("high <= low".into()));
        }
        let range = (high as i128 - 1 - low as i128) as u64;
        Ok((0..n)
            .map(|_| (low as i128 + self.bounded(range) as i128) as i64)
            .collect())
    }

    /// One integer in `0..=max` by masked rejection (numpy's `random_interval`, which
    /// `shuffle` and `permutation` use).
    fn interval(&mut self, max: u64) -> u64 {
        if max == 0 {
            return 0;
        }
        let mask = gen_mask(max);
        if max <= 0xffff_ffff {
            loop {
                let value = u64::from(self.bits.next_u32()) & mask;
                if value <= max {
                    return value;
                }
            }
        }
        loop {
            let value = self.bits.next_u64() & mask;
            if value <= max {
                return value;
            }
        }
    }

    /// Shuffle `data[first..]` in place as numpy's `_shuffle_int` does for `choice`: from the
    /// end down to `first`, swap each with a bounded draw from `0..=i`.
    fn shuffle_int<T>(&mut self, data: &mut [T], first: usize) {
        let n = data.len();
        for i in (first.max(1)..n).rev() {
            let j = self.bounded(i as u64) as usize;
            data.swap(i, j);
        }
    }

    /// `shuffle(x)` of a 1-D array (numpy's `_shuffle_raw`: draws by [`Generator::interval`]).
    pub fn shuffle<T>(&mut self, data: &mut [T]) {
        for i in (1..data.len()).rev() {
            let j = self.interval(i as u64) as usize;
            data.swap(i, j);
        }
    }

    /// `permutation(n)`: `0..n` shuffled.
    pub fn permutation(&mut self, n: usize) -> Vec<i64> {
        let mut values: Vec<i64> = (0..n as i64).collect();
        self.shuffle(&mut values);
        values
    }

    /// `permutation(x)` of a 1-D array into `out` (replaced): the same draws as
    /// [`Generator::permutation_of`], allocating nothing once `out` has grown.
    pub fn permutation_of_into<T: Clone>(&mut self, values: &[T], out: &mut Vec<T>) {
        out.clear();
        out.extend_from_slice(values);
        self.shuffle(out);
    }

    /// `permutation(x)` of a 1-D array: a shuffled copy.
    pub fn permutation_of<T: Clone>(&mut self, values: &[T]) -> Vec<T> {
        let mut out = values.to_vec();
        self.shuffle(&mut out);
        out
    }

    /// The indices `choice(pop, size, replace=False)` picks (numpy's tail shuffle for a
    /// large population and sample, else Floyd's algorithm, then a shuffle).
    ///
    /// # Errors
    /// numpy's message if `size > pop` (numpy raises `ValueError`); nothing is drawn.
    pub fn choice_indices(&mut self, pop: usize, size: usize) -> Result<Vec<i64>, RngError> {
        if size > pop {
            return Err(RngError(
                "Cannot take a larger sample than population when replace is False".into(),
            ));
        }
        Ok(self.sample_indices(pop, size))
    }

    fn sample_indices(&mut self, pop: usize, size: usize) -> Vec<i64> {
        let mut idx = Vec::new();
        self.sample_indices_into(pop, size, &mut idx, &mut Vec::new());
        idx
    }

    /// [`Generator::choice_indices`] into `idx`, its hash set in `hash`: both reused, so a
    /// draw allocates nothing once they have grown. The same draws.
    ///
    /// # Errors
    /// As [`Generator::choice_indices`]; nothing is drawn.
    pub fn choice_indices_into(
        &mut self,
        pop: usize,
        size: usize,
        idx: &mut Vec<i64>,
        hash: &mut Vec<u64>,
    ) -> Result<(), RngError> {
        if size > pop {
            return Err(RngError(
                "Cannot take a larger sample than population when replace is False".into(),
            ));
        }
        self.sample_indices_into(pop, size, idx, hash);
        Ok(())
    }

    fn sample_indices_into(
        &mut self,
        pop: usize,
        size: usize,
        idx: &mut Vec<i64>,
        hash_set: &mut Vec<u64>,
    ) {
        idx.clear();
        if size == 0 {
            return;
        }
        if pop > 10_000 && size > pop / 50 {
            idx.extend(0..pop as i64);
            self.shuffle_int(idx, (pop - size).max(1));
            idx.drain(..pop - size);
            return;
        }
        let set_size = (1.2 * size as f64) as u64;
        let mask = gen_mask(set_size);
        hash_set.clear();
        hash_set.resize((mask + 1) as usize, u64::MAX);
        idx.resize(size, 0);
        for j in (pop - size) as u64..pop as u64 {
            let val = self.bounded(j);
            let mut loc = (val & mask) as usize;
            while hash_set[loc] != u64::MAX && hash_set[loc] != val {
                loc = (loc + 1) & mask as usize;
            }
            let slot = (j - (pop - size) as u64) as usize;
            if hash_set[loc] == u64::MAX {
                hash_set[loc] = val;
                idx[slot] = val as i64;
            } else {
                loc = (j & mask) as usize;
                while hash_set[loc] != u64::MAX {
                    loc = (loc + 1) & mask as usize;
                }
                hash_set[loc] = j;
                idx[slot] = j as i64;
            }
        }
        self.shuffle_int(idx, 1);
    }

    /// `choice(values, size, replace=False)`: the values at [`Generator::choice_indices`].
    ///
    /// # Errors
    /// As [`Generator::choice_indices`].
    pub fn choice<T: Clone>(&mut self, values: &[T], size: usize) -> Result<Vec<T>, RngError> {
        Ok(self
            .choice_indices(values.len(), size)?
            .into_iter()
            .map(|i| values[i as usize].clone())
            .collect())
    }
}

/// The smallest all-ones mask covering `max` (numpy's `_gen_mask`).
fn gen_mask(max: u64) -> u64 {
    let mut mask = max;
    mask |= mask >> 1;
    mask |= mask >> 2;
    mask |= mask >> 4;
    mask |= mask >> 8;
    mask |= mask >> 16;
    mask |= mask >> 32;
    mask
}

#[cfg(test)]
mod tests;
