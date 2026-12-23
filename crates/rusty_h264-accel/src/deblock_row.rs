//! The loop filter (spec 8.7) for a whole ROW of macroblocks, in one AVX2 function.
//!
//! The filter runs up to twelve edges per macroblock, and setting an edge up used to
//! cost about as much as filtering it: a clamp and two table reads for the thresholds,
//! one table read per segment for the clipping values, a slice, a call. Here the
//! clipping values of all eight luma edges are ONE byte shuffle of the macroblock's
//! strengths (the chroma ones are a second), which edges need work is one compare, and
//! the filters are inlined.
//!
//! The filters work on bytes. An edge's two sides are mirror images of each other, so
//! they sit in the two lanes of one register, `[p | q]`, and most of the arithmetic is
//! done once for both.

/// What the filter looks up by `indexA`: alpha less one, and the clipping value per
/// boundary strength.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct IndexA {
    /// `alpha - 1`; unused when alpha is 0, see `off`.
    pub alpha_less_1: u8,
    /// alpha is 0: no sample passes, and the edge is skipped.
    pub off: bool,
    /// `tc0` by strength 0..=7; -1 = segment not filtered.
    pub luma: [i8; 8],
    /// `tc0 + 1` by strength 0..=7; 0 = segment not filtered.
    pub chroma: [i8; 8],
}

/// One row's parameters. The three tables are indexed by a QP of 0..=51 and already
/// include the slice's offsets.
pub struct RowFilter<'a> {
    pub mb_w: usize,
    /// Macroblock row.
    pub row: usize,
    /// Luma QP of this row's macroblocks, and of the row above (unread on row 0).
    pub qp: &'a [u8],
    pub qp_above: &'a [u8],
    pub index_a: &'a [IndexA; 64],
    /// beta by `indexB`.
    pub beta: &'a [u8; 64],
    /// Chroma QP by luma QP.
    pub chroma_qp: &'a [u8; 64],
}

/// The row lies inside planes `16 * mb_w` and `8 * mb_w` samples wide.
#[cfg(target_arch = "x86_64")]
fn fits(y: &[u8], u: &[u8], v: &[u8], f: &RowFilter) -> bool {
    let Some(mbs) = f.row.checked_add(1).and_then(|r| r.checked_mul(f.mb_w)) else {
        return false;
    };
    let (Some(luma), Some(chroma)) = (mbs.checked_mul(256), mbs.checked_mul(64)) else {
        return false;
    };
    let planes = y.len() >= luma && u.len() >= chroma && v.len() >= chroma;
    planes && f.qp.len() >= f.mb_w && (f.row == 0 || f.qp_above.len() >= f.mb_w)
}

/// Filters macroblock row `f.row`. `strengths(x)` gives macroblock `x`'s boundary
/// strengths: four vertical edges, then four horizontal ones, a byte per segment.
/// Strength 4 is a whole macroblock edge or nothing.
///
/// `false`: nothing was done, because this CPU lacks AVX2 or a plane is too short.
#[inline]
pub fn deblock_row(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    f: &RowFilter,
    strengths: impl Fn(usize) -> [u32; 8],
) -> bool {
    #[cfg(target_arch = "x86_64")]
    if (cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2")) && fits(y, u, v, f) {
        // SAFETY: AVX2 is present and `fits` holds.
        unsafe { x86::row([y.as_mut_ptr(), u.as_mut_ptr(), v.as_mut_ptr()], f, strengths) };
        return true;
    }
    let _ = (y, u, v, f, strengths);
    false
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::*;
    use crate::deblock_simd::sse2;
    use std::arch::x86_64::*;

    const STRONG: u32 = u32::from_ne_bytes([4; 4]);

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn swap(v: __m256i) -> __m256i {
        _mm256_permute2x128_si256(v, v, 1)
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn diff256(a: __m256i, b: __m256i) -> __m256i {
        _mm256_or_si256(_mm256_subs_epu8(a, b), _mm256_subs_epu8(b, a))
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn diff128(a: __m128i, b: __m128i) -> __m128i {
        _mm_or_si128(_mm_subs_epu8(a, b), _mm_subs_epu8(b, a))
    }

    /// `((q0 - p0) * 4 + p1 - q1 + 4) >> 3` split into how far p0 rises and how far it
    /// falls (one of them is 0). Averages of complements keep it in bytes: `d` is the
    /// value plus 161, exact wherever it matters, and saturated where the clipping that
    /// follows would cut it anyway.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn step(p1: __m128i, p0: __m128i, q0: __m128i, q1: __m128i) -> (__m128i, __m128i) {
        let ones = _mm_set1_epi8(-1);
        let odd = _mm_and_si128(_mm_xor_si128(p0, q0), _mm_set1_epi8(1));
        let outer = _mm_avg_epu8(_mm_xor_si128(q1, ones), p1);
        let outer = _mm_avg_epu8(_mm_avg_epu8(outer, _mm_set1_epi8(3)), odd);
        let d = _mm_adds_epu8(outer, _mm_avg_epu8(_mm_xor_si128(p0, ones), q0));
        let mid = _mm_set1_epi8(161u8 as i8);
        (_mm_subs_epu8(d, mid), _mm_subs_epu8(mid, d))
    }

    /// Luma, strength below 4, on `[p | q]` registers. `t` is `tc0` per sample in both
    /// lanes, negative where the segment is not filtered. `None`: no sample changes.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn luma(p2: __m256i, p1: __m256i, p0: __m256i, a: __m256i, b: __m256i, t: __m256i) -> Option<(__m256i, __m256i)> {
        let zero = _mm256_setzero_si256();
        let q0 = swap(p0);
        // Nonzero where a sample's own test fails; the edge needs both sides to pass.
        let fail = _mm256_or_si256(
            _mm256_subs_epu8(diff256(p0, q0), a),
            _mm256_subs_epu8(diff256(p1, p0), b),
        );
        let fail = _mm256_or_si256(_mm256_or_si256(fail, swap(fail)), _mm256_and_si256(t, _mm256_set1_epi8(-128)));
        let m = _mm256_cmpeq_epi8(fail, zero);
        if _mm256_testz_si256(m, m) != 0 {
            return None;
        }
        // The side is smooth: its second sample moves too, and p0/q0 may move one more.
        let flat = _mm256_cmpeq_epi8(_mm256_subs_epu8(diff256(p2, p0), b), zero);
        let t0 = _mm256_and_si256(t, m);
        let t1 = _mm256_and_si256(t0, flat);
        let tc = _mm256_and_si256(_mm256_sub_epi8(_mm256_sub_epi8(t, flat), swap(flat)), m);

        // p1 towards (p2 + avg(p0, q0)) >> 1, by at most tc0.
        let avg = _mm256_avg_epu8(p0, q0);
        let odd = _mm256_and_si256(_mm256_xor_si256(p2, avg), _mm256_set1_epi8(1));
        let to = _mm256_sub_epi8(_mm256_avg_epu8(p2, avg), odd);
        let n1 = _mm256_min_epu8(_mm256_max_epu8(to, _mm256_subs_epu8(p1, t1)), _mm256_adds_epu8(p1, t1));

        let (up, down) = step(
            _mm256_castsi256_si128(p1),
            _mm256_castsi256_si128(p0),
            _mm256_castsi256_si128(q0),
            _mm256_extracti128_si256(p1, 1),
        );
        // What p0 gains, q0 loses.
        let gain = _mm256_min_epu8(_mm256_inserti128_si256(_mm256_castsi128_si256(up), down, 1), tc);
        let n0 = _mm256_adds_epu8(_mm256_subs_epu8(p0, swap(gain)), gain);
        Some((n1, n0))
    }

    /// Chroma, strength below 4: eight Cb samples, then eight Cr. `t` is `tc0 + 1` per
    /// sample, 0 where the segment is not filtered. `None`: no sample changes.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn chroma(p1: __m128i, p0: __m128i, q0: __m128i, q1: __m128i, a: __m128i, b: __m128i, t: __m128i) -> Option<(__m128i, __m128i)> {
        let side = _mm_max_epu8(diff128(p1, p0), diff128(q1, q0));
        let fail = _mm_or_si128(_mm_subs_epu8(diff128(p0, q0), a), _mm_subs_epu8(side, b));
        let tc = _mm_and_si128(_mm_cmpeq_epi8(fail, _mm_setzero_si128()), t);
        if _mm_testz_si128(tc, tc) != 0 {
            return None;
        }
        let (up, down) = step(p1, p0, q0, q1);
        let (up, down) = (_mm_min_epu8(up, tc), _mm_min_epu8(down, tc));
        Some((
            _mm_adds_epu8(_mm_subs_epu8(p0, down), up),
            _mm_adds_epu8(_mm_subs_epu8(q0, up), down),
        ))
    }

    /// The horizontal luma edge above `e`.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn luma_h_edge(e: *mut u8, s: usize, a: __m256i, b: __m256i, t: __m256i) {
        let up = |k: usize| crate::rows::before(e, k, s);
        let pair = |p: *const u8, q: *const u8| {
            _mm256_inserti128_si256(_mm256_castsi128_si256(_mm_loadu_si128(p.cast())), _mm_loadu_si128(q.cast()), 1)
        };
        let (p2, p1, p0) = (pair(up(3), crate::rows::at(e, 2, s)), pair(up(2), e.add(s)), pair(up(1), e));
        if let Some((n1, n0)) = luma(p2, p1, p0, a, b, t) {
            _mm_storeu_si128(up(2).cast(), _mm256_castsi256_si128(n1));
            _mm_storeu_si128(up(1).cast(), _mm256_castsi256_si128(n0));
            _mm_storeu_si128(e.cast(), _mm256_extracti128_si256(n0, 1));
            _mm_storeu_si128(e.add(s).cast(), _mm256_extracti128_si256(n1, 1));
        }
    }

    /// The vertical luma edge left of `e`, sixteen rows.
    ///
    /// Rows 8.. are loaded sixteen bytes wide, ending with the eight that are wanted: the
    /// eight before them belong to the plane, because eight rows lie above.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn luma_v_edge(e: *mut u8, s: usize, a: __m256i, b: __m256i, t: __m256i) {
        let base = e.sub(4);
        // [row i | row i + 8], the eight samples in the upper half of each lane.
        let r: [__m256i; 8] = core::array::from_fn(|i| {
            let lo = _mm_castpd_si128(crate::pack::loadh_pd(_mm_setzero_pd(), crate::rows::at(base, i, s).cast()));
            let hi = _mm_loadu_si128(crate::rows::at(base, i + 8, s).sub(8).cast());
            _mm256_inserti128_si256(_mm256_castsi128_si256(lo), hi, 1)
        });
        let b01 = _mm256_unpackhi_epi8(r[0], r[1]);
        let b23 = _mm256_unpackhi_epi8(r[2], r[3]);
        let b45 = _mm256_unpackhi_epi8(r[4], r[5]);
        let b67 = _mm256_unpackhi_epi8(r[6], r[7]);
        let (w0, w1) = (_mm256_unpacklo_epi16(b01, b23), _mm256_unpackhi_epi16(b01, b23));
        let (w2, w3) = (_mm256_unpacklo_epi16(b45, b67), _mm256_unpackhi_epi16(b45, b67));
        // Two columns per register, rows 0..8 in one lane and 8..16 in the other.
        let p32 = _mm256_unpacklo_epi32(w0, w2);
        let p10 = _mm256_unpackhi_epi32(w0, w2);
        let q01 = _mm256_unpacklo_epi32(w1, w3);
        let q23 = _mm256_unpackhi_epi32(w1, w3);
        // One column of each side, each in its own lane.
        macro_rules! sides {
            ($p:expr, $q:expr, $which:literal) => {
                _mm256_permute4x64_epi64::<0b11_01_10_00>(_mm256_castpd_si256(_mm256_shuffle_pd::<$which>(
                    _mm256_castsi256_pd($p),
                    _mm256_castsi256_pd($q),
                )))
            };
        }
        let p2 = sides!(p32, q23, 0b0101);
        let p1 = sides!(p10, q01, 0b1010);
        let p0 = sides!(p10, q01, 0b0101);
        if let Some((n1, n0)) = luma(p2, p1, p0, a, b, t) {
            let (p1, q1) = (_mm256_castsi256_si128(n1), _mm256_extracti128_si256(n1, 1));
            let (p0, q0) = (_mm256_castsi256_si128(n0), _mm256_extracti128_si256(n0, 1));
            let (pl, ph) = (_mm_unpacklo_epi8(p1, p0), _mm_unpackhi_epi8(p1, p0));
            let (ql, qh) = (_mm_unpacklo_epi8(q0, q1), _mm_unpackhi_epi8(q0, q1));
            let put4 = |d: *mut u8, x: __m128i| {
                d.cast::<i32>().write_unaligned(_mm_cvtsi128_si32(x));
                d.add(s).cast::<i32>().write_unaligned(_mm_extract_epi32::<1>(x));
                crate::rows::at(d, 2, s).cast::<i32>().write_unaligned(_mm_extract_epi32::<2>(x));
                crate::rows::at(d, 3, s).cast::<i32>().write_unaligned(_mm_extract_epi32::<3>(x));
            };
            let d = e.sub(2);
            put4(d, _mm_unpacklo_epi16(pl, ql));
            put4(crate::rows::at(d, 4, s), _mm_unpackhi_epi16(pl, ql));
            put4(crate::rows::at(d, 8, s), _mm_unpacklo_epi16(ph, qh));
            put4(crate::rows::at(d, 12, s), _mm_unpackhi_epi16(ph, qh));
        }
    }

    /// The horizontal chroma edges above `u` and `v`.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn chroma_h_edge(u: *mut u8, v: *mut u8, s: usize, a: __m128i, b: __m128i, t: __m128i) {
        let both = |u: *const u8, v: *const u8| {
            _mm_castpd_si128(crate::pack::loadh_pd(_mm_castsi128_pd(_mm_loadl_epi64(u.cast())), v.cast()))
        };
        let (p1, p0) = (both(crate::rows::before(u, 2, s), crate::rows::before(v, 2, s)), both(u.sub(s), v.sub(s)));
        let (q0, q1) = (both(u, v), both(u.add(s), v.add(s)));
        if let Some((p0, q0)) = chroma(p1, p0, q0, q1, a, b, t) {
            _mm_storel_epi64(u.sub(s).cast(), p0);
            crate::pack::storeh_pd(v.sub(s).cast(), _mm_castsi128_pd(p0));
            _mm_storel_epi64(u.cast(), q0);
            crate::pack::storeh_pd(v.cast(), _mm_castsi128_pd(q0));
        }
    }

    /// The vertical chroma edges left of `u` and `v`, eight rows each.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn chroma_v_edge(u: *mut u8, v: *mut u8, s: usize, a: __m128i, b: __m128i, t: __m128i) {
        // Four 4-byte rows, one per dword.
        let four = |p: *const u8| {
            let g = |k: usize| crate::rows::at(p, k, s).cast::<i32>().read_unaligned();
            let x = _mm_cvtsi32_si128(g(0));
            let x = _mm_insert_epi32::<1>(x, g(1));
            let x = _mm_insert_epi32::<2>(x, g(2));
            _mm_insert_epi32::<3>(x, g(3))
        };
        let columns = _mm256_setr_epi8(
            0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15, //
            0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15,
        );
        let rows = |k: usize| {
            let (cb, cr) = (four(u.sub(2).add(k * s)), four(v.sub(2).add(k * s)));
            _mm256_shuffle_epi8(_mm256_inserti128_si256(_mm256_castsi128_si256(cb), cr, 1), columns)
        };
        let (top, bottom) = (rows(0), rows(4));
        // [column, next column | ...] with Cb and Cr side by side.
        let p = _mm256_permute4x64_epi64::<0b11_01_10_00>(_mm256_unpacklo_epi32(top, bottom));
        let q = _mm256_permute4x64_epi64::<0b11_01_10_00>(_mm256_unpackhi_epi32(top, bottom));
        let (p1, p0) = (_mm256_castsi256_si128(p), _mm256_extracti128_si256(p, 1));
        let (q0, q1) = (_mm256_castsi256_si128(q), _mm256_extracti128_si256(q, 1));
        if let Some((p0, q0)) = chroma(p1, p0, q0, q1, a, b, t) {
            macro_rules! put {
                ($p:expr, $x:expr, $($r:literal)*) => {$(
                    crate::rows::at($p, $r, s).sub(1).cast::<u16>().write_unaligned(_mm_extract_epi16::<$r>($x) as u16);
                )*};
            }
            let (cb, cr) = (_mm_unpacklo_epi8(p0, q0), _mm_unpackhi_epi8(p0, q0));
            put!(u, cb, 0 1 2 3 4 5 6 7);
            put!(v, cr, 0 1 2 3 4 5 6 7);
        }
    }

    /// The thresholds of one edge.
    #[derive(Clone, Copy)]
    struct Limits<'a> {
        a: &'a IndexA,
        /// beta; 0 = no sample passes.
        beta: u8,
    }

    impl Limits<'_> {
        #[inline(always)]
        fn off(self) -> bool {
            self.a.off | (self.beta == 0)
        }
        #[inline(always)]
        fn alpha_beta(self) -> (i32, i32) {
            (self.a.alpha_less_1 as i32 + 1, self.beta as i32)
        }
    }

    /// # Safety
    /// AVX2, and `fits` holds for the planes starting at `planes`.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn row(planes: [*mut u8; 3], f: &RowFilter, strengths: impl Fn(usize) -> [u32; 8]) {
        let (sy, sc) = (f.mb_w * 16, f.mb_w * 8);
        let y0 = planes[0].add(f.row * 16 * sy);
        let u0 = planes[1].add(f.row * 8 * sc);
        let v0 = planes[2].add(f.row * 8 * sc);
        let limits = |qp: usize| Limits { a: &f.index_a[qp & 63], beta: f.beta[qp & 63] };
        // Clipping values of all eight edges: strengths pick from the eight in `by`.
        let clip = |by: &[i8; 8], bs: __m256i| -> [u32; 8] {
            let t = _mm256_set1_epi64x(by.as_ptr().cast::<i64>().read_unaligned());
            let mut out = [0u32; 8];
            _mm256_storeu_si256(out.as_mut_ptr().cast(), _mm256_shuffle_epi8(t, bs));
            out
        };
        let clip1 = |by: &[i8; 8], bs: u32| {
            _mm_cvtsi128_si32(_mm_shuffle_epi8(_mm_loadl_epi64(by.as_ptr().cast()), _mm_cvtsi32_si128(bs as i32))) as u32
        };
        // Bit k: edge k exists. Bits 0..4 vertical, 4..8 horizontal; the first of each is
        // missing at the picture's border.
        let rest = if f.row > 0 { 0xFF } else { 0xEF };
        let mut keep = rest & 0xFE;
        for x in 0..f.mb_w {
            let bs = strengths(x);
            let v = _mm256_loadu_si256(bs.as_ptr().cast());
            let zero = _mm256_cmpeq_epi32(v, _mm256_setzero_si256());
            let on = !_mm256_movemask_ps(_mm256_castsi256_ps(zero)) as u32 & keep;
            keep = rest;
            if on == 0 {
                continue;
            }
            let qp = *f.qp.get_unchecked(x) as usize;
            let qp_left = if on & 1 != 0 { *f.qp.get_unchecked(x.wrapping_sub(1)) as usize } else { qp };
            let qp_up = if on & 16 != 0 { *f.qp_above.get_unchecked(x) as usize } else { qp };

            // ---- luma ----
            let inner = limits(qp);
            let mut tc = clip(&inner.a.luma, v);
            let spread = _mm256_setr_epi8(
                0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, //
                0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3,
            );
            let inner_on = if inner.off() { 0 } else { on & 0xEE };
            macro_rules! luma_edges {
                ($first:literal, $qp:expr, $step:expr, $weak:ident, $strong:expr) => {{
                    let mut left = inner_on >> $first & 0b1110;
                    let mut at = inner;
                    if on >> $first & 1 != 0 {
                        let own = limits((qp + $qp + 1) >> 1);
                        if own.off() {
                        } else if bs[$first] == STRONG {
                            let (alpha, beta) = own.alpha_beta();
                            $strong(alpha, beta);
                        } else {
                            tc[$first] = clip1(&own.a.luma, bs[$first]);
                            at = own;
                            left |= 1;
                        }
                    }
                    while left != 0 {
                        let k = left.trailing_zeros() as usize;
                        left &= left - 1;
                        let a = _mm256_set1_epi8(at.a.alpha_less_1 as i8);
                        let b = _mm256_set1_epi8(at.beta.wrapping_sub(1) as i8);
                        let t = _mm256_shuffle_epi8(_mm256_set1_epi32(tc[$first + (k & 3)] as i32), spread);
                        $weak(y0.add((x << 4).wrapping_add($step.wrapping_mul(k))), sy, a, b, t);
                        at = inner;
                    }
                }};
            }
            let e = y0.add(x << 4);
            // The strong filters start at the first sample they read.
            luma_edges!(0, qp_left, 4usize, luma_v_edge, |alpha, beta| {
                sse2::luma_eq4_h_avx2(e.sub(4), sy, alpha, beta)
            });
            luma_edges!(4, qp_up, sy << 2, luma_h_edge, |alpha, beta| {
                sse2::luma_eq4_v_avx2(crate::rows::before(e, 4, sy), sy, alpha, beta)
            });

            // ---- chroma: the edges of luma edges 0 and 2 ----
            let on = on & 0x55;
            if on == 0 {
                continue;
            }
            let qpc = |qp: usize| f.chroma_qp[qp & 63] as usize;
            let qp = qpc(qp);
            let inner = limits(qp);
            let mut tc = clip(&inner.a.chroma, v);
            let inner_on = if inner.off() { 0 } else { on & 0x44 };
            let spread = _mm_setr_epi8(0, 0, 1, 1, 2, 2, 3, 3, 0, 0, 1, 1, 2, 2, 3, 3);
            macro_rules! chroma_edges {
                ($first:literal, $qp:expr, $step:expr, $weak:ident, $strong:expr) => {{
                    let mut left = inner_on >> $first & 0b0100;
                    let mut at = inner;
                    if on >> $first & 1 != 0 {
                        let own = limits((qp + qpc($qp) + 1) >> 1);
                        if own.off() {
                        } else if bs[$first] == STRONG {
                            let (alpha, beta) = own.alpha_beta();
                            $strong(alpha, beta);
                        } else {
                            tc[$first] = clip1(&own.a.chroma, bs[$first]);
                            at = own;
                            left |= 1;
                        }
                    }
                    while left != 0 {
                        let k = left.trailing_zeros() as usize;
                        left &= left - 1;
                        let a = _mm_set1_epi8(at.a.alpha_less_1 as i8);
                        let b = _mm_set1_epi8(at.beta.wrapping_sub(1) as i8);
                        let t = _mm_shuffle_epi8(_mm_cvtsi32_si128(tc[$first + (k & 3)] as i32), spread);
                        let o = (x << 3).wrapping_add($step.wrapping_mul(k));
                        $weak(u0.add(o), v0.add(o), sc, a, b, t);
                        at = inner;
                    }
                }};
            }
            let (cb, cr) = (u0.add(x << 3), v0.add(x << 3));
            // Edge 2 of the luma is sample 4 of the chroma: 2 samples per luma edge.
            chroma_edges!(0, qp_left, 2usize, chroma_v_edge, |alpha, beta| {
                sse2::chroma_h_pair::<true>(cb.sub(2), cr.sub(2), sc, alpha, beta, &[0; 4])
            });
            chroma_edges!(4, qp_up, sc << 1, chroma_h_edge, |alpha, beta| {
                sse2::chroma_v_pair::<true>(crate::rows::before(cb, 2, sc), crate::rows::before(cr, 2, sc), sc, alpha, beta, &[0; 4])
            });
        }
    }
}
