//! Intra 8x8 luma prediction (spec 8.3.2.2) from ONE run of filtered neighbours.
//!
//! Put the filtered left column from its bottom, the corner and the sixteen samples
//! above in one run, and a directional mode is the two-tap or three-tap average over
//! neighbours in it. More than that: every ROW of a mode is eight consecutive entries of
//! one short sequence of those averages, a fixed step along from the row before. So a
//! block is a few shuffles and eight 8-byte copies, where the spec's formulas choose
//! per sample. The per-sample form is `rusty_h264_common::predict::intra8x8_pred`'s
//! other arm, and the oracle of the test there.

/// The 64 predicted samples of `mode`, or `None` when this CPU has no kernel for it.
/// The arguments are those of `rusty_h264_common::predict::intra8x8_pred`.
#[inline]
pub fn intra8x8(mode: u8, avail_top: bool, avail_left: bool, avail_corner: bool, top: &[u8; 16], left: &[u8; 8], corner: u8) -> Option<[u8; 64]> {
    #[cfg(target_arch = "x86_64")]
    if cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is present; every pointer inside is into a fixed-size array.
        return Some(unsafe { x86::pred(mode, avail_top, avail_left, avail_corner, top, left, corner) });
    }
    let _ = (mode, avail_top, avail_left, avail_corner, top, left, corner);
    None
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use std::arch::x86_64::*;

    /// `(a + 2 * x + b + 2) >> 2` per byte: the average of `x` and the average of `a` and
    /// `b` rounded down.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn three(a: __m128i, x: __m128i, b: __m128i) -> __m128i {
        let odd = _mm_and_si128(_mm_xor_si128(a, b), _mm_set1_epi8(1));
        _mm_avg_epu8(x, _mm_sub_epi8(_mm_avg_epu8(a, b), odd))
    }

    /// # Safety
    /// The CPU has AVX2.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn pred(mode: u8, has_top: bool, has_left: bool, has_corner: bool, top: &[u8; 16], left: &[u8; 8], corner: u8) -> [u8; 64] {
        const Z: i8 = -128;
        let mut out = core::mem::MaybeUninit::<[u8; 64]>::uninit();
        let o = out.as_mut_ptr().cast::<u8>();
        let two_rows = |k: usize, v: __m128i| _mm_storeu_si128(o.add(k * 16).cast(), v);

        // ---- reference sample filtering (8.3.2.2.1); an edge repeats its end samples ----
        let t = _mm_loadu_si128(top.as_ptr().cast());
        let near = _mm_set1_epi8(if has_corner { corner } else { top[0] } as i8);
        let after = _mm_shuffle_epi8(t, _mm_setr_epi8(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 15));
        let ft = three(_mm_alignr_epi8::<15>(t, near), t, after);
        if mode == 0 {
            let v = _mm_unpacklo_epi64(ft, ft);
            for k in 0..4 {
                two_rows(k, v);
            }
            return out.assume_init();
        }
        // The left column upwards, `[l7, l7, l6, .. l0]`; byte 8 of `l` is what lies above l0.
        let l = _mm_loadl_epi64(left.as_ptr().cast());
        let l = _mm_insert_epi8::<8>(l, if has_corner { corner } else { left[0] } as i32);
        let fl = three(
            _mm_shuffle_epi8(l, _mm_setr_epi8(7, 7, 7, 6, 5, 4, 3, 2, 1, Z, Z, Z, Z, Z, Z, Z)),
            _mm_shuffle_epi8(l, _mm_setr_epi8(7, 7, 6, 5, 4, 3, 2, 1, 0, Z, Z, Z, Z, Z, Z, Z)),
            _mm_shuffle_epi8(l, _mm_setr_epi8(6, 6, 5, 4, 3, 2, 1, 0, 8, Z, Z, Z, Z, Z, Z, Z)),
        );
        if mode == 1 {
            let rows = _mm_setr_epi8(8, 8, 8, 8, 8, 8, 8, 8, 7, 7, 7, 7, 7, 7, 7, 7);
            for k in 0..4 {
                two_rows(k, _mm_shuffle_epi8(fl, _mm_sub_epi8(rows, _mm_set1_epi8(2 * k as i8))));
            }
            return out.assume_init();
        }
        if mode == 2 {
            let zero = _mm_setzero_si128();
            let sum = |v: __m128i| _mm_cvtsi128_si32(_mm_sad_epu8(v, zero));
            let v = match (has_top, has_left) {
                (true, true) => sum(ft).wrapping_add(sum(_mm_srli_si128::<1>(fl))).wrapping_add(8) >> 4,
                (true, false) => sum(ft).wrapping_add(4) >> 3,
                (false, true) => sum(_mm_srli_si128::<1>(fl)).wrapping_add(4) >> 3,
                (false, false) => 128,
            };
            let v = _mm_set1_epi8(v as i8);
            for k in 0..4 {
                two_rows(k, v);
            }
            return out.assume_init();
        }

        // ---- the run `[l7, l7 .. l0, corner, t0 .. t15, t15 ..]` and its averages ----
        let fc = if has_corner {
            let (a, b) = (if has_top { top[0] } else { corner }, if has_left { left[0] } else { corner });
            // Both missing: four times the corner, which is the corner.
            ((a as u32 + 2 * corner as u32 + b as u32 + 2) >> 2) as i32
        } else {
            corner as i32
        };
        let lo = _mm_or_si128(_mm_insert_epi8::<9>(fl, fc), _mm_slli_si128::<10>(ft));
        let hi = _mm_shuffle_epi8(ft, _mm_setr_epi8(6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 15, 15, 15, 15, 15, 15));
        let (lo1, hi1) = (_mm_alignr_epi8::<1>(hi, lo), _mm_srli_si128::<1>(hi));
        let (lo2, hi2) = (_mm_alignr_epi8::<2>(hi, lo), _mm_srli_si128::<2>(hi));
        let (a2, b2) = (_mm_avg_epu8(lo, lo1), _mm_avg_epu8(hi, hi1));
        let (a3, b3) = (three(lo, lo1, lo2), three(hi, hi1, hi2));

        // Row `y` is the eight bytes at `from + step * y` of its sequence.
        let mut seq = [0u8; 48];
        let s = seq.as_mut_ptr();
        macro_rules! rows {
            ($($y:literal: $at:expr),*) => {$(
                o.add($y * 8).cast::<u64>().write_unaligned(s.add($at).cast::<u64>().read_unaligned());
            )*};
        }
        match mode {
            3 => {
                _mm_storeu_si128(s.cast(), _mm_alignr_epi8::<10>(b3, a3));
                rows!(0: 0, 1: 1, 2: 2, 3: 3, 4: 4, 5: 5, 6: 6, 7: 7);
            }
            4 => {
                _mm_storeu_si128(s.cast(), a3);
                rows!(0: 8, 1: 7, 2: 6, 3: 5, 4: 4, 5: 3, 6: 2, 7: 1);
            }
            5 => {
                // Three samples from down the left column, two apart, then the averages above.
                let even = _mm_shuffle_epi8(a3, _mm_setr_epi8(3, 5, 7, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z));
                let odd = _mm_shuffle_epi8(a3, _mm_setr_epi8(2, 4, 6, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z));
                let even = _mm_or_si128(even, _mm_slli_si128::<3>(_mm_alignr_epi8::<9>(b2, a2)));
                let odd = _mm_or_si128(odd, _mm_slli_si128::<3>(_mm_alignr_epi8::<8>(b3, a3)));
                _mm_storeu_si128(s.cast(), even);
                _mm_storeu_si128(s.add(16).cast(), odd);
                rows!(0: 3, 1: 19, 2: 2, 3: 18, 4: 1, 5: 17, 6: 0, 7: 16);
            }
            6 => {
                let up = _mm_unpacklo_epi8(_mm_srli_si128::<1>(a2), _mm_srli_si128::<1>(a3));
                _mm_storeu_si128(s.cast(), up);
                _mm_storeu_si128(s.add(16).cast(), _mm_alignr_epi8::<9>(b3, a3));
                rows!(0: 14, 1: 12, 2: 10, 3: 8, 4: 6, 5: 4, 6: 2, 7: 0);
            }
            7 => {
                _mm_storeu_si128(s.cast(), _mm_alignr_epi8::<10>(b2, a2));
                _mm_storeu_si128(s.add(16).cast(), _mm_alignr_epi8::<10>(b3, a3));
                rows!(0: 0, 1: 16, 2: 1, 3: 17, 4: 2, 5: 18, 6: 3, 7: 19);
            }
            _ => {
                let two = _mm_shuffle_epi8(a2, _mm_setr_epi8(7, 6, 5, 4, 3, 2, 1, 0, Z, Z, Z, Z, Z, Z, Z, Z));
                let thr = _mm_shuffle_epi8(a3, _mm_setr_epi8(6, 5, 4, 3, 2, 1, 0, 0, Z, Z, Z, Z, Z, Z, Z, Z));
                _mm_storeu_si128(s.cast(), _mm_unpacklo_epi8(two, thr));
                // Past the bottom of the column: its last sample.
                _mm_storeu_si128(s.add(14).cast(), _mm_shuffle_epi8(fl, _mm_setzero_si128()));
                rows!(0: 0, 1: 2, 2: 4, 3: 6, 4: 8, 5: 10, 6: 12, 7: 14);
            }
        }
        out.assume_init()
    }
}
