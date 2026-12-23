//! Kernels of the encoder's Intra_4x4 / Intra_8x8 mode search: every prediction of
//! a 4x4 block from one filtered edge, and one source block's SATD against all
//! nine predictions at once.
//!
//! The per-mode form paid a call, an edge load and a whole Hadamard for each mode.
//! Here the edge is filtered once, a mode is one or two byte shuffles of the
//! filtered runs, the source block is loaded and widened once, and four 4x4
//! predictions share the lanes of one Hadamard.

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn avx2() -> bool {
    cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2")
}

/// All nine Intra_4x4 predictions of one block (raster rows, `out[mode]`), or
/// `false` with `out` untouched where there is no SIMD form (the caller then
/// predicts mode by mode). `top` is the row above and above-right, `left` the
/// column to the left, `dc` the value of the DC mode. A mode whose neighbours are
/// unavailable gets defined but meaningless samples.
#[inline]
pub fn intra4x4_pred_all(
    top: &[u8; 8],
    left: &[u8; 4],
    corner: u8,
    dc: u8,
    out: &mut [[u8; 16]; 9],
) -> bool {
    #[cfg(target_arch = "x86_64")]
    if avx2() {
        // SAFETY: AVX2 (and with it SSSE3) is present; every access is to a
        // fixed-size array of exactly the width loaded or stored.
        unsafe { x86::pred4_all(top, left, corner, dc, out) };
        return true;
    }
    let _ = (top, left, corner, dc, out);
    false
}

/// Scalar twin of [`satd_4x4_x9`].
pub fn satd_4x4_x9_scalar(src: &[u8], ss: usize, preds: &[[u8; 16]; 9]) -> [i32; 9] {
    core::array::from_fn(|m| crate::satd_4x4(src, ss, &preds[m], 4))
}

/// [`crate::satd_4x4`] of one 4x4 source block against nine packed predictions.
#[inline]
pub fn satd_4x4_x9(src: &[u8], ss: usize, preds: &[[u8; 16]; 9]) -> [i32; 9] {
    assert!(ss <= src.len() && src.len() >= 3 * ss + 4);
    #[cfg(target_arch = "x86_64")]
    if avx2() {
        // SAFETY: AVX2 is present; four rows of four source bytes at stride `ss`
        // are inside `src` (asserted above, `ss` bounded so the product is exact).
        return unsafe { x86::satd4_x9(src.as_ptr(), ss, preds) };
    }
    satd_4x4_x9_scalar(src, ss, preds)
}

/// Scalar twin of [`satd_8x8_x9`].
pub fn satd_8x8_x9_scalar(src: &[u8], ss: usize, preds: &[[u8; 64]; 9]) -> [i32; 9] {
    core::array::from_fn(|m| crate::satd_8x8(src, ss, &preds[m], 8))
}

/// [`crate::satd_8x8`] of one 8x8 source block against nine packed predictions.
#[inline]
pub fn satd_8x8_x9(src: &[u8], ss: usize, preds: &[[u8; 64]; 9]) -> [i32; 9] {
    assert!(ss <= src.len() && src.len() >= 7 * ss + 8);
    #[cfg(target_arch = "x86_64")]
    if avx2() {
        // SAFETY: AVX2 is present; eight rows of eight source bytes at stride `ss`
        // are inside `src` (asserted above).
        return unsafe { x86::satd8_x9(src.as_ptr(), ss, preds) };
    }
    satd_8x8_x9_scalar(src, ss, preds)
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use core::arch::x86_64::*;

    /// Four 4x4 Hadamards side by side (`d0..d3` = rows 0..3 of four blocks, i16).
    /// Returns i32 lanes whose adjacent pairs sum to each block's `sum |H d| / 2`,
    /// blocks in lane order. The last stage is `|x+y| + |x-y| = 2 max(|x|, |y|)`,
    /// so the halves are exact; every lane stays within i16 (see `satd_avg`).
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn had4(d0: __m256i, d1: __m256i, d2: __m256i, d3: __m256i) -> __m256i {
        let t0 = _mm256_add_epi16(d0, d1);
        let t1 = _mm256_sub_epi16(d0, d1);
        let t2 = _mm256_add_epi16(d2, d3);
        let t3 = _mm256_sub_epi16(d2, d3);
        let m0 = _mm256_add_epi16(t0, t2);
        let m1 = _mm256_add_epi16(t1, t3);
        let m2 = _mm256_sub_epi16(t0, t2);
        let m3 = _mm256_sub_epi16(t1, t3);
        let u0 = _mm256_unpacklo_epi16(m0, m1);
        let u1 = _mm256_unpackhi_epi16(m0, m1);
        let v0 = _mm256_unpacklo_epi16(m2, m3);
        let v1 = _mm256_unpackhi_epi16(m2, m3);
        let w0 = _mm256_unpacklo_epi32(u0, v0);
        let w1 = _mm256_unpackhi_epi32(u0, v0);
        let w2 = _mm256_unpacklo_epi32(u1, v1);
        let w3 = _mm256_unpackhi_epi32(u1, v1);
        let r0 = _mm256_unpacklo_epi64(w0, w2);
        let r1 = _mm256_unpackhi_epi64(w0, w2);
        let r2 = _mm256_unpacklo_epi64(w1, w3);
        let r3 = _mm256_unpackhi_epi64(w1, w3);
        let s0 = _mm256_abs_epi16(_mm256_add_epi16(r0, r1));
        let s1 = _mm256_abs_epi16(_mm256_sub_epi16(r0, r1));
        let s2 = _mm256_abs_epi16(_mm256_add_epi16(r2, r3));
        let s3 = _mm256_abs_epi16(_mm256_sub_epi16(r2, r3));
        let m = _mm256_add_epi16(_mm256_max_epi16(s0, s2), _mm256_max_epi16(s1, s3));
        _mm256_madd_epi16(m, _mm256_set1_epi16(1))
    }

    /// # Safety
    /// AVX2 must be present.
    #[target_feature(enable = "avx2")]
    pub unsafe fn pred4_all(
        top: &[u8; 8],
        left: &[u8; 4],
        corner: u8,
        dc: u8,
        out: &mut [[u8; 16]; 9],
    ) {
        // The edge as one run, both ends repeated once:
        //   l3 l3 l2 l1 l0 corner t0 .. t7 t7 (15 bytes).
        let l = u32::from_le_bytes(*left).swap_bytes() as u64; // l3 l2 l1 l0
        let lo = (l << 8) | (l & 0xff) | ((corner as u64) << 40);
        let t = _mm_loadl_epi64(top.as_ptr() as *const __m128i);
        let t = _mm_shuffle_epi8(
            t,
            _mm_setr_epi8(-1, -1, -1, -1, -1, -1, 0, 1, 2, 3, 4, 5, 6, 7, 7, -1),
        );
        let e = _mm_or_si128(_mm_cvtsi64_si128(lo as i64), t);
        let b = _mm_srli_si128::<1>(e);
        let c = _mm_srli_si128::<2>(e);
        // f2[i] = (e[i] + e[i+1] + 1) >> 1.
        let f2 = _mm_avg_epu8(e, b);
        // f3[i] = (e[i] + 2 e[i+1] + e[i+2] + 2) >> 2, as avg(floor-avg(a, c), b).
        let ac = _mm_sub_epi8(
            _mm_avg_epu8(e, c),
            _mm_and_si128(_mm_xor_si128(e, c), _mm_set1_epi8(1)),
        );
        let f3 = _mm_avg_epu8(ac, b);
        let st = |m: &mut [u8; 16], v: __m128i| _mm_storeu_si128(m.as_mut_ptr() as *mut __m128i, v);
        let two = |m2: __m128i, m3: __m128i| {
            _mm_or_si128(_mm_shuffle_epi8(f2, m2), _mm_shuffle_epi8(f3, m3))
        };
        let [v, h, d, ddl, ddr, vr, hd, vl, hu] = out;
        // Edge indices are those of `e`: l_k = 4 - k, corner = 5, t_k = 6 + k; an
        // average is indexed by its first sample.
        st(v, _mm_shuffle_epi8(e, _mm_set1_epi32(0x09080706)));
        st(h, _mm_shuffle_epi8(e, _mm_setr_epi8(4, 4, 4, 4, 3, 3, 3, 3, 2, 2, 2, 2, 1, 1, 1, 1)));
        st(d, _mm_set1_epi8(dc as i8));
        st(
            ddl,
            _mm_shuffle_epi8(
                f3,
                _mm_setr_epi8(6, 7, 8, 9, 7, 8, 9, 10, 8, 9, 10, 11, 9, 10, 11, 12),
            ),
        );
        st(
            ddr,
            _mm_shuffle_epi8(f3, _mm_setr_epi8(4, 5, 6, 7, 3, 4, 5, 6, 2, 3, 4, 5, 1, 2, 3, 4)),
        );
        st(
            vr,
            two(
                _mm_setr_epi8(5, 6, 7, 8, -1, -1, -1, -1, -1, 5, 6, 7, -1, -1, -1, -1),
                _mm_setr_epi8(-1, -1, -1, -1, 4, 5, 6, 7, 3, -1, -1, -1, 2, 4, 5, 6),
            ),
        );
        st(
            hd,
            two(
                _mm_setr_epi8(4, -1, -1, -1, 3, -1, 4, -1, 2, -1, 3, -1, 1, -1, 2, -1),
                _mm_setr_epi8(-1, 4, 5, 6, -1, 3, -1, 4, -1, 2, -1, 3, -1, 1, -1, 2),
            ),
        );
        st(
            vl,
            two(
                _mm_setr_epi8(6, 7, 8, 9, -1, -1, -1, -1, 7, 8, 9, 10, -1, -1, -1, -1),
                _mm_setr_epi8(-1, -1, -1, -1, 6, 7, 8, 9, -1, -1, -1, -1, 7, 8, 9, 10),
            ),
        );
        st(
            hu,
            two(
                _mm_setr_epi8(3, -1, 2, -1, 2, -1, 1, -1, 1, -1, 0, 0, 0, 0, 0, 0),
                _mm_setr_epi8(-1, 2, -1, 1, -1, 1, -1, 0, -1, 0, -1, -1, -1, -1, -1, -1),
            ),
        );
    }

    /// # Safety
    /// AVX2 must be present and `src` valid for four rows of four bytes at `ss`.
    #[target_feature(enable = "avx2")]
    pub unsafe fn satd4_x9(src: *const u8, ss: usize, preds: &[[u8; 16]; 9]) -> [i32; 9] {
        // One source row in all four blocks' lanes.
        let row = |r: usize| {
            _mm256_cvtepu8_epi16(_mm_set1_epi32((crate::rows::at(src, r, ss) as *const i32).read_unaligned()))
        };
        let s = [row(0), row(1), row(2), row(3)];
        // Four packed predictions, 4x4 dword-transposed into their rows.
        let four = |a: usize| {
            let ld = |k: usize| _mm_loadu_si128(preds[a + k].as_ptr() as *const __m128i);
            let (p0, p1, p2, p3) = (ld(0), ld(1), ld(2), ld(3));
            let (x0, x1) = (_mm_unpacklo_epi32(p0, p1), _mm_unpackhi_epi32(p0, p1));
            let (y0, y1) = (_mm_unpacklo_epi32(p2, p3), _mm_unpackhi_epi32(p2, p3));
            let d = |r: usize, v: __m128i| _mm256_sub_epi16(s[r], _mm256_cvtepu8_epi16(v));
            had4(
                d(0, _mm_unpacklo_epi64(x0, y0)),
                d(1, _mm_unpackhi_epi64(x0, y0)),
                d(2, _mm_unpacklo_epi64(x1, y1)),
                d(3, _mm_unpackhi_epi64(x1, y1)),
            )
        };
        let mut out = [0i32; 9];
        // Pair sums: [0 1 4 5 | 2 3 6 7] back to mode order.
        let h = _mm256_hadd_epi32(four(0), four(4));
        let h = _mm256_permute4x64_epi64::<0b11_01_10_00>(h);
        _mm256_storeu_si256(out.as_mut_ptr() as *mut __m256i, h);
        out[8] = one(&s, preds[8].as_ptr());
        out
    }

    /// One 4x4 block against the already widened source rows: the 128-bit form.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn one(s: &[__m256i; 4], pred: *const u8) -> i32 {
        let s01 = _mm_unpacklo_epi64(_mm256_castsi256_si128(s[0]), _mm256_castsi256_si128(s[1]));
        let s23 = _mm_unpacklo_epi64(_mm256_castsi256_si128(s[2]), _mm256_castsi256_si128(s[3]));
        let p = _mm256_cvtepu8_epi16(_mm_loadu_si128(pred as *const __m128i));
        let d01 = _mm_sub_epi16(s01, _mm256_castsi256_si128(p));
        let d23 = _mm_sub_epi16(s23, _mm256_extracti128_si256::<1>(p));
        // Rows (0 +- 2 | 1 +- 3), then the second vertical stage.
        let a = _mm_add_epi16(d01, d23);
        let b = _mm_sub_epi16(d01, d23);
        let lo = _mm_unpacklo_epi64(a, b);
        let hi = _mm_unpackhi_epi64(a, b);
        let p = _mm_add_epi16(lo, hi);
        let q = _mm_sub_epi16(lo, hi);
        // Horizontal: hadd / hsub of neighbours, then max pairs.
        let y = _mm_hadd_epi16(p, q);
        let z = _mm_hsub_epi16(p, q);
        let (y, z) = (_mm_abs_epi16(y), _mm_abs_epi16(z));
        // Each row's two sums are neighbours in `y` (differences in `z`).
        let my = _mm_max_epi16(y, _mm_srli_epi32::<16>(y));
        let mz = _mm_max_epi16(z, _mm_srli_epi32::<16>(z));
        // Keep the low half of each dword, add the eight maxima.
        let t = _mm_add_epi16(my, mz);
        let t = _mm_madd_epi16(t, _mm_set1_epi32(1));
        let t = _mm_add_epi32(t, _mm_shuffle_epi32::<0b01_00_11_10>(t));
        let t = _mm_add_epi32(t, _mm_shuffle_epi32::<0b10_11_00_01>(t));
        _mm_cvtsi128_si32(t)
    }

    /// # Safety
    /// AVX2 must be present and `src` valid for eight rows of eight bytes at `ss`.
    #[target_feature(enable = "avx2")]
    pub unsafe fn satd8_x9(src: *const u8, ss: usize, preds: &[[u8; 64]; 9]) -> [i32; 9] {
        // Source rows (r | r + 4), widened once.
        let row = |r: usize| {
            let a = _mm_loadl_epi64(crate::rows::at(src, r, ss) as *const __m128i);
            let b = _mm_loadl_epi64(crate::rows::at(src, r + 4, ss) as *const __m128i);
            _mm256_cvtepu8_epi16(_mm_unpacklo_epi64(a, b))
        };
        let s = [row(0), row(1), row(2), row(3)];
        let eight = |m: usize| {
            let p = preds[m].as_ptr();
            // Rows (2k | 2k + 1) come straight out of the packed prediction.
            let ld = |k: usize| {
                _mm256_cvtepu8_epi16(_mm_loadu_si128(p.add(16 * k) as *const __m128i))
            };
            let (p0, p1, p2, p3) = (ld(0), ld(1), ld(2), ld(3));
            had4(
                _mm256_sub_epi16(s[0], _mm256_permute2x128_si256::<0x20>(p0, p2)),
                _mm256_sub_epi16(s[1], _mm256_permute2x128_si256::<0x31>(p0, p2)),
                _mm256_sub_epi16(s[2], _mm256_permute2x128_si256::<0x20>(p1, p3)),
                _mm256_sub_epi16(s[3], _mm256_permute2x128_si256::<0x31>(p1, p3)),
            )
        };
        let mut out = [0i32; 9];
        let four = |a: usize| {
            let x = _mm256_hadd_epi32(eight(a), eight(a + 1));
            let y = _mm256_hadd_epi32(eight(a + 2), eight(a + 3));
            let h = _mm256_hadd_epi32(x, y);
            _mm_add_epi32(_mm256_castsi256_si128(h), _mm256_extracti128_si256::<1>(h))
        };
        _mm_storeu_si128(out.as_mut_ptr() as *mut __m128i, four(0));
        _mm_storeu_si128(out.as_mut_ptr().add(4) as *mut __m128i, four(4));
        let t = eight(8);
        let t = _mm_add_epi32(_mm256_castsi256_si128(t), _mm256_extracti128_si256::<1>(t));
        let t = _mm_add_epi32(t, _mm_shuffle_epi32::<0b01_00_11_10>(t));
        let t = _mm_add_epi32(t, _mm_shuffle_epi32::<0b10_11_00_01>(t));
        out[8] = _mm_cvtsi128_si32(t);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lcg(u64);
    impl Lcg {
        fn byte(&mut self, k: usize) -> u8 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let v = (self.0 >> 40) as u8;
            // Every third fill is extreme, the largest differences the kernels see.
            match k % 3 {
                0 => v,
                1 => 100 + (v & 15),
                _ => 255 * (v & 1),
            }
        }
    }

    #[test]
    fn batched_satd_matches_the_single_block_kernels() {
        let mut g = Lcg(7);
        for k in 0..crate::test_rounds(3000) {
            let ss = 8 + k % 23;
            let src: Vec<u8> = (0..7 * ss + 8).map(|_| g.byte(k)).collect();
            let mut p4 = [[0u8; 16]; 9];
            let mut p8 = [[0u8; 64]; 9];
            for m in 0..9 {
                p4[m].iter_mut().for_each(|p| *p = g.byte(k / 3));
                p8[m].iter_mut().for_each(|p| *p = g.byte(k / 3));
            }
            assert_eq!(satd_4x4_x9(&src, ss, &p4), satd_4x4_x9_scalar(&src, ss, &p4), "4x4 {k}");
            assert_eq!(satd_8x8_x9(&src, ss, &p8), satd_8x8_x9_scalar(&src, ss, &p8), "8x8 {k}");
        }
    }

    #[test]
    #[should_panic]
    fn a_short_source_is_refused() {
        satd_4x4_x9(&[0u8; 27], 8, &[[0u8; 16]; 9]);
    }
}
