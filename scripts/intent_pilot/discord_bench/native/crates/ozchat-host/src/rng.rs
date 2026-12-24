//! Exact port of shared/prng.mjs mulberry32 Rng (same sequence as JS hosts).

pub struct Rng {
    a: u32,
}

impl Rng {
    pub fn new(seed: u32) -> Self {
        Self { a: seed }
    }
    pub fn next_f64(&mut self) -> f64 {
        self.a = self.a.wrapping_add(0x6d2b_79f5);
        let mut t = self.a;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        let im = (t ^ (t >> 7)).wrapping_mul(t | 61);
        t ^= t.wrapping_add(im);
        ((t ^ (t >> 14)) as f64) / 4_294_967_296.0
    }
    pub fn int(&mut self, n: usize) -> usize {
        ((self.next_f64() * n as f64).floor()) as usize
    }
}
