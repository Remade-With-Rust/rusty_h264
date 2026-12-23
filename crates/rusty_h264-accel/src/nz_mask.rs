//! Bitmap of the nonzero coefficients of one block.

/// Scalar twin and oracle of [`nonzero_mask`].
pub fn nonzero_mask_scalar(c: &[i32]) -> u64 {
    c.iter()
        .take(64)
        .enumerate()
        .fold(0, |m, (i, &v)| m | ((v != 0) as u64) << i)
}

/// Bit `i` set iff `c[i] != 0`, for a block of `N <= 64` coefficients. Packed for the
/// four lengths a residual block has (4, 15, 16, 64), scalar for any other.
#[inline(always)]
pub fn nonzero_mask<const N: usize>(c: &[i32; N]) -> u64 {
    #[cfg(target_arch = "x86_64")]
    if N == 4 || N == 15 || N == 16 || N == 64 {
        // SAFETY: SSE2 is part of x86-64, and `N` is a length `mask` accepts.
        return unsafe { x86::mask(c) };
    }
    nonzero_mask_scalar(c)
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use core::arch::x86_64::*;

    /// Bit `i` set iff lane `i` of the sixteen at `p[0..4]`, `p[4..8]`, `p[8..12]`,
    /// `p[last..last + 4]` is zero. The packs saturate, so nonzero stays nonzero.
    ///
    /// # Safety
    /// `p[..12]` and `p[last..last + 4]` must be readable.
    #[inline(always)]
    unsafe fn zeros16(p: *const i32, last: usize) -> u32 {
        let ld = |i: usize| _mm_loadu_si128(p.add(i) as *const __m128i);
        let lo = _mm_packs_epi32(ld(0), ld(4));
        let hi = _mm_packs_epi32(ld(8), ld(last));
        let z = _mm_cmpeq_epi8(_mm_packs_epi16(lo, hi), _mm_setzero_si128());
        _mm_movemask_epi8(z) as u32
    }

    /// # Safety
    /// `N` must be 4, 15, 16 or 64.
    #[inline(always)]
    pub(super) unsafe fn mask<const N: usize>(c: &[i32; N]) -> u64 {
        let p = c.as_ptr();
        match N {
            4 => {
                let v = _mm_loadu_si128(p as *const __m128i);
                let z = _mm_cmpeq_epi32(v, _mm_setzero_si128());
                (_mm_movemask_ps(_mm_castsi128_ps(z)) ^ 15) as u64
            }
            15 => {
                // The last vector starts at lane 11, so lanes 12..15 land one bit high.
                let nz = zeros16(p, 11) ^ 0xffff;
                ((nz & 0xfff) | ((nz >> 1) & 0x7000)) as u64
            }
            16 => (zeros16(p, 12) ^ 0xffff) as u64,
            _ => {
                debug_assert_eq!(N, 64);
                let z = |i: usize| zeros16(p.add(i * 16), 12) as u64;
                !(z(0) | z(1) << 16 | z(2) << 32 | z(3) << 48)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check<const N: usize>(seed: &mut u32) {
        let mut next = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 17;
            *seed ^= *seed << 5;
            *seed
        };
        // Every single position, with values whose low half or low byte is zero.
        for i in 0..N {
            for v in [1, -1, 0x100, 0x1_0000, i32::MIN, i32::MAX, -0x1_0000] {
                let mut c = [0i32; N];
                c[i] = v;
                assert_eq!(nonzero_mask(&c), 1 << i, "n {N} lane {i} value {v}");
            }
        }
        for round in 0..crate::test_rounds(2000) as u32 {
            let c: [i32; N] = core::array::from_fn(|_| {
                let r = next();
                if r % 7 < round % 8 { 0 } else { (next() as i32) >> (r % 31) }
            });
            assert_eq!(nonzero_mask(&c), nonzero_mask_scalar(&c), "n {N} round {round}");
        }
    }

    #[test]
    fn nonzero_mask_matches_the_definition() {
        let mut seed = 0x2545_f491;
        check::<4>(&mut seed);
        check::<15>(&mut seed);
        check::<16>(&mut seed);
        check::<64>(&mut seed);
        check::<7>(&mut seed);
    }
}
