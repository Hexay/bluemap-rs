//! Buried runs, 64 blocks of a volume column per word: a [`Hidden::Cullfaces`](crate::flags::Hidden) block whose
//! six face neighbours all have `culling` is hidden whatever its cullfaces are, so a column walk can jump the run.

use bm_world::StateId;

use crate::flags::Flags;

/// Words a column may take; taller volumes walk block by block.
pub(crate) const MAX_WORDS: usize = 64;

#[derive(Default)]
pub(crate) struct Occupancy {
    words: usize,
    /// Volume columns along z: the step between x neighbours.
    depth: usize,
    culling: Vec<u64>,
    buriable: Vec<u64>,
}

impl Occupancy {
    pub fn reset(&mut self, depth: usize, height: usize) {
        self.words = height.div_ceil(64);
        self.depth = depth;
        self.culling.clear();
        self.buriable.clear();
    }

    /// Appends the next volume column, bottom up.
    pub fn push_column(&mut self, states: &[StateId], flags: impl Fn(StateId) -> Flags) {
        for chunk in states.chunks(64) {
            let (mut c, mut b) = (0u64, 0u64);
            for (k, &s) in chunk.iter().enumerate() {
                let f = flags(s);
                c |= u64::from(f.culling()) << k;
                b |= u64::from(f.buriable()) << k;
            }
            self.culling.push(c);
            self.buriable.push(b);
        }
    }

    /// The buried blocks of volume column `col` (`x * depth + z`, interior in x and z), bit k = k blocks above the
    /// volume floor; `None` for a column too tall for `out`.
    pub fn buried<'o>(&self, col: usize, out: &'o mut [u64; MAX_WORDS]) -> Option<&'o [u64]> {
        let w = self.words;
        if w > MAX_WORDS {
            return None;
        }
        let column = |c: usize| &self.culling[c * w..c * w + w];
        let own = column(col);
        let sides = [col - self.depth, col + self.depth, col - 1, col + 1].map(column);
        let buriable = &self.buriable[col * w..col * w + w];
        for k in 0..w {
            // the block above is bit k + 1, the one below bit k - 1; nothing culls past the volume
            let above = (own[k] >> 1) | own.get(k + 1).map_or(0, |v| v << 63);
            let below = (own[k] << 1) | k.checked_sub(1).map_or(0, |j| own[j] >> 63);
            out[k] = buriable[k] & above & below & sides.iter().fold(u64::MAX, |m, s| m & s[k]);
        }
        Some(&out[..w])
    }
}

/// The lowest bit of the run of set bits in `bits` that holds bit `k` (which must be set).
pub(crate) fn run_bottom(bits: &[u64], k: usize) -> usize {
    let (mut word, mut bit) = (k / 64, k % 64);
    loop {
        // ones from `bit` down: the leading ones of the word shifted so `bit` is the top
        let ones = (!(bits[word] << (63 - bit))).leading_zeros() as usize;
        if ones <= bit || word == 0 {
            return word * 64 + bit + 1 - ones.min(bit + 1);
        }
        (word, bit) = (word - 1, 63);
    }
}

#[cfg(test)]
mod tests {
    use super::run_bottom;

    #[test]
    fn runs() {
        assert_eq!(run_bottom(&[0b0111_0000], 6), 4);
        assert_eq!(run_bottom(&[0b0111_0000], 4), 4);
        assert_eq!(run_bottom(&[u64::MAX], 63), 0);
        assert_eq!(run_bottom(&[u64::MAX << 60, 0b11], 65), 60);
        assert_eq!(run_bottom(&[u64::MAX, u64::MAX], 100), 0);
        assert_eq!(run_bottom(&[1, 1], 64), 64);
    }
}
