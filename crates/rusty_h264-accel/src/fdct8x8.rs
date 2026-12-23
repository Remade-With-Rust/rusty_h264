//! The encoder's 8x8 luma residual path up to the levels: difference, forward 8x8
//! transform and dead-zone quantiser in one pass over registers.
//!
//! **Widths.** One pass of the transform grows a residual by at most 8.75 (row 1 of
//! the matrix: `|y1| <= 3.5 A + 3.5 A / 4` with `A <= 2 max|x|`), so two passes over
//! `|d| <= 255` stay within 19,523 and every intermediate within i16. A level is
//! `(|c| mf + f) >> qbits` with `mf < 2^15`: below 2^30 before the shift, and with
//! `qbits >= 16` back within i16 after it.

/// Scalar twin of [`fwd_quant_8x8`].
#[allow(clippy::too_many_arguments)]
pub fn fwd_quant_8x8_scalar(
    src: &[u8],
    ss: usize,
    pred: &[u8],
    ps: usize,
    mf: &[i16; 64],
    f: i32,
    qbits: u32,
    out: &mut [i32; 64],
) -> u32 {
    let mut m = [0i32; 64];
    for r in 0..8 {
        let d: [i32; 8] =
            core::array::from_fn(|c| src[r * ss + c] as i32 - pred[r * ps + c] as i32);
        m[r * 8..r * 8 + 8].copy_from_slice(&fwd_1d(d));
    }
    for c in 0..8 {
        let o = fwd_1d(core::array::from_fn(|k| m[k * 8 + c]));
        for k in 0..8 {
            m[k * 8 + c] = o[k];
        }
    }
    let mut nz = 0;
    for i in 0..64 {
        let l = (m[i].abs() * mf[i] as i32 + f) >> qbits;
        out[i] = if m[i] < 0 { -l } else { l };
        nz += (l != 0) as u32;
    }
    nz
}

fn fwd_1d(s: [i32; 8]) -> [i32; 8] {
    let a: [i32; 8] = core::array::from_fn(|k| if k < 4 { s[k] + s[7 - k] } else { s[k - 4] - s[11 - k] });
    let (b0, b1, b2, b3) = (a[0] + a[3], a[1] + a[2], a[0] - a[3], a[1] - a[2]);
    let b4 = a[5] + a[6] + (a[4] >> 1) + a[4];
    let b5 = a[4] - a[7] - (a[6] >> 1) - a[6];
    let b6 = a[4] + a[7] - (a[5] >> 1) - a[5];
    let b7 = a[5] - a[6] + (a[7] >> 1) + a[7];
    [
        b0 + b1,
        b4 + (b7 >> 2),
        b2 + (b3 >> 1),
        b5 + (b6 >> 2),
        b0 - b1,
        b6 - (b5 >> 2),
        (b2 >> 1) - b3,
        (b4 >> 2) - b7,
    ]
}

/// `out = quant(fdct8(src - pred))` for an 8x8 block, returning the number of
/// non-zero levels: `level = sign(c) ((|c| mf + f) >> qbits)`, raster order.
/// Panics if a block does not fit its plane, if `qbits` is outside 16..=24, or if
/// `mf` or `f` is negative or `f` reaches `1 << qbits`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn fwd_quant_8x8(
    src: &[u8],
    ss: usize,
    pred: &[u8],
    ps: usize,
    mf: &[i16; 64],
    f: i32,
    qbits: u32,
    out: &mut [i32; 64],
) -> u32 {
    assert!(ss <= src.len() && src.len() >= 7 * ss + 8);
    assert!(ps <= pred.len() && pred.len() >= 7 * ps + 8);
    assert!((16..=24).contains(&qbits) && f >= 0 && f < 1 << qbits);
    #[cfg(target_arch = "x86_64")]
    if cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is present; both 8x8 windows are inside their planes (asserted
        // above); `mf` and `out` are fixed 64-entry arrays.
        return unsafe { x86::fwd_quant(src.as_ptr(), ss, pred.as_ptr(), ps, mf, f, qbits, out) };
    }
    fwd_quant_8x8_scalar(src, ss, pred, ps, mf, f, qbits, out)
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use core::arch::x86_64::*;

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn transpose(r: [__m128i; 8]) -> [__m128i; 8] {
        let a0 = _mm_unpacklo_epi16(r[0], r[1]);
        let a1 = _mm_unpackhi_epi16(r[0], r[1]);
        let a2 = _mm_unpacklo_epi16(r[2], r[3]);
        let a3 = _mm_unpackhi_epi16(r[2], r[3]);
        let a4 = _mm_unpacklo_epi16(r[4], r[5]);
        let a5 = _mm_unpackhi_epi16(r[4], r[5]);
        let a6 = _mm_unpacklo_epi16(r[6], r[7]);
        let a7 = _mm_unpackhi_epi16(r[6], r[7]);
        let b0 = _mm_unpacklo_epi32(a0, a2);
        let b1 = _mm_unpackhi_epi32(a0, a2);
        let b2 = _mm_unpacklo_epi32(a1, a3);
        let b3 = _mm_unpackhi_epi32(a1, a3);
        let b4 = _mm_unpacklo_epi32(a4, a6);
        let b5 = _mm_unpackhi_epi32(a4, a6);
        let b6 = _mm_unpacklo_epi32(a5, a7);
        let b7 = _mm_unpackhi_epi32(a5, a7);
        [
            _mm_unpacklo_epi64(b0, b4),
            _mm_unpackhi_epi64(b0, b4),
            _mm_unpacklo_epi64(b1, b5),
            _mm_unpackhi_epi64(b1, b5),
            _mm_unpacklo_epi64(b2, b6),
            _mm_unpackhi_epi64(b2, b6),
            _mm_unpacklo_epi64(b3, b7),
            _mm_unpackhi_epi64(b3, b7),
        ]
    }

    /// The one-dimensional transform on eight lanes: `s[k]` holds sample `k`.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn fwd(s: [__m128i; 8]) -> [__m128i; 8] {
        let a0 = _mm_add_epi16(s[0], s[7]);
        let a1 = _mm_add_epi16(s[1], s[6]);
        let a2 = _mm_add_epi16(s[2], s[5]);
        let a3 = _mm_add_epi16(s[3], s[4]);
        let a4 = _mm_sub_epi16(s[0], s[7]);
        let a5 = _mm_sub_epi16(s[1], s[6]);
        let a6 = _mm_sub_epi16(s[2], s[5]);
        let a7 = _mm_sub_epi16(s[3], s[4]);
        let b0 = _mm_add_epi16(a0, a3);
        let b1 = _mm_add_epi16(a1, a2);
        let b2 = _mm_sub_epi16(a0, a3);
        let b3 = _mm_sub_epi16(a1, a2);
        let h = |x: __m128i| _mm_add_epi16(x, _mm_srai_epi16::<1>(x));
        let b4 = _mm_add_epi16(_mm_add_epi16(a5, a6), h(a4));
        let b5 = _mm_sub_epi16(_mm_sub_epi16(a4, a7), h(a6));
        let b6 = _mm_sub_epi16(_mm_add_epi16(a4, a7), h(a5));
        let b7 = _mm_add_epi16(_mm_sub_epi16(a5, a6), h(a7));
        [
            _mm_add_epi16(b0, b1),
            _mm_add_epi16(b4, _mm_srai_epi16::<2>(b7)),
            _mm_add_epi16(b2, _mm_srai_epi16::<1>(b3)),
            _mm_add_epi16(b5, _mm_srai_epi16::<2>(b6)),
            _mm_sub_epi16(b0, b1),
            _mm_sub_epi16(b6, _mm_srai_epi16::<2>(b5)),
            _mm_sub_epi16(_mm_srai_epi16::<1>(b2), b3),
            _mm_sub_epi16(_mm_srai_epi16::<2>(b4), b7),
        ]
    }

    /// # Safety
    /// AVX2 must be present; `src` and `pred` valid for eight rows of eight bytes at
    /// their strides.
    #[target_feature(enable = "avx2")]
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn fwd_quant(
        src: *const u8,
        ss: usize,
        pred: *const u8,
        ps: usize,
        mf: &[i16; 64],
        f: i32,
        qbits: u32,
        out: &mut [i32; 64],
    ) -> u32 {
        let d = |r: usize| {
            _mm_sub_epi16(
                _mm_cvtepu8_epi16(_mm_loadl_epi64(src.add(r * ss) as *const __m128i)),
                _mm_cvtepu8_epi16(_mm_loadl_epi64(pred.add(r * ps) as *const __m128i)),
            )
        };
        let rows = [d(0), d(1), d(2), d(3), d(4), d(5), d(6), d(7)];
        // Rows first, then columns: the shifts make the order part of the result.
        let c = fwd(transpose(fwd(transpose(rows))));
        let zero = _mm256_setzero_si256();
        let f = _mm256_set1_epi32(f);
        let sh = _mm_cvtsi32_si128(qbits as i32);
        let mut zeros = 0u64;
        for k in 0..4 {
            let v = _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(c[2 * k]), c[2 * k + 1]);
            let a = _mm256_abs_epi16(v);
            let q = _mm256_loadu_si256(mf.as_ptr().add(16 * k) as *const __m256i);
            let lo = _mm256_madd_epi16(_mm256_unpacklo_epi16(a, zero), _mm256_unpacklo_epi16(q, zero));
            let hi = _mm256_madd_epi16(_mm256_unpackhi_epi16(a, zero), _mm256_unpackhi_epi16(q, zero));
            let lo = _mm256_srl_epi32(_mm256_add_epi32(lo, f), sh);
            let hi = _mm256_srl_epi32(_mm256_add_epi32(hi, f), sh);
            let l = _mm256_sign_epi16(_mm256_packs_epi32(lo, hi), v);
            let p = out.as_mut_ptr().add(16 * k) as *mut __m256i;
            _mm256_storeu_si256(p, _mm256_cvtepi16_epi32(_mm256_castsi256_si128(l)));
            _mm256_storeu_si256(p.add(1), _mm256_cvtepi16_epi32(_mm256_extracti128_si256::<1>(l)));
            // Two mask bits a lane.
            zeros += _mm256_movemask_epi8(_mm256_cmpeq_epi16(l, zero)).count_ones() as u64;
        }
        64 - (zeros / 2) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simd_matches_scalar_over_the_whole_range() {
        let mut s = 0x1234_5678_9abc_def1u64;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 24) as u8
        };
        let mfs = [[14564i16; 64], [4520; 64], core::array::from_fn(|i| 5000 + 150 * i as i16)];
        for k in 0..6000usize {
            let (ss, ps) = (8 + k % 13, 8 + k % 5);
            let sign = k % 4;
            let mut px = |i: usize, flip: bool| match sign {
                0 => next(),
                1 => 255 * (next() & 1),
                // The sign pattern of one transform row: the largest coefficient.
                2 => 255 * (((i % 8 < 4) ^ flip) as u8),
                _ => 120 + (next() & 7),
            };
            let src: Vec<u8> = (0..7 * ss + 8).map(|i| px(i % ss, false)).collect();
            let pred: Vec<u8> = (0..7 * ps + 8).map(|i| px(i % ps, true)).collect();
            let qbits = 16 + (k % 9) as u32;
            let f = (1i32 << qbits) / [2, 3, 6, 5][k % 4];
            let (mut a, mut b) = ([9i32; 64], [9i32; 64]);
            let na = fwd_quant_8x8(&src, ss, &pred, ps, &mfs[k % 3], f, qbits, &mut a);
            let nb = fwd_quant_8x8_scalar(&src, ss, &pred, ps, &mfs[k % 3], f, qbits, &mut b);
            assert_eq!((na, a), (nb, b), "case {k}");
        }
    }
}
