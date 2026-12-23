//! SATD of one source block against many reference blocks, with the source's share of
//! the transform done once.
//!
//! The 4x4 Hadamard transform is linear, so its first horizontal stage can run on the
//! source and on the reference separately, straight from bytes: `pmaddubsw` with
//! `(1, 1)` and `(1, -1)` gives the sums and the differences of neighbouring samples.
//! A search meets one source block with dozens of candidates; [`SatdSource`] keeps
//! that stage of the source, and a candidate pays only for its own.
//!
//! The last stage is folded into the absolute values (`|a + b| + |a - b| =
//! 2 max(|a|, |b|)`), and a word of the accumulator stays below 2^14 over a whole
//! 16x16 block (four bands of at most 2 * 2040), so nothing is widened until the end.

use core::mem::MaybeUninit;

#[cfg(target_arch = "x86_64")]
type Rows = [core::arch::x86_64::__m256i; 16];
#[cfg(not(target_arch = "x86_64"))]
type Rows = [u8; 0];

/// The first horizontal stage of one source block (16x16, 16x8, 8x16 or 8x8), for the
/// kernels that score it against many candidates: [`crate::FullPel`],
/// [`crate::SatdGrid`] and, on x86-64, `MeCtx`. The caller owns it, so that all the
/// stages of one search share it and none copies it.
pub struct SatdSource {
    /// One register holds a row of a 16-wide block (sums low, differences high), or
    /// rows `r` and `r + 4` of an 8-wide one (one per half, sums then differences).
    /// INVARIANT: the registers of a `w`x`h` block are initialised once `kernels` is
    /// set, and `kernels` are the ones for that shape, AVX2 being present.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    rows: MaybeUninit<Rows>,
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    w: usize,
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    h: usize,
    #[cfg(target_arch = "x86_64")]
    kernels: Option<&'static x86::Kernels>,
}

impl SatdSource {
    /// Room for a `w`x`h` block, to be filled by [`Self::load`].
    #[inline]
    pub fn new(w: usize, h: usize) -> Self {
        SatdSource {
            rows: MaybeUninit::uninit(),
            w,
            h,
            #[cfg(target_arch = "x86_64")]
            kernels: None,
        }
    }

    /// Transform the block at the start of `src` (row stride `ss`). `false`, and the
    /// kernels that take this decline, without AVX2, for another shape, or when `src`
    /// is short.
    #[inline]
    pub fn load(&mut self, src: &[u8], ss: usize) -> bool {
        #[cfg(target_arch = "x86_64")]
        if (cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2"))
            && matches!((self.w, self.h), (16, 16) | (16, 8) | (8, 16) | (8, 8))
            && ss <= 1 << 24
            // (`h <= 16`, `ss <= 2^24`: the product does not wrap.)
            && src.len() >= crate::rows::off(self.h.wrapping_sub(1), ss).wrapping_add(self.w)
        {
            let out = self.rows.as_mut_ptr() as *mut core::arch::x86_64::__m256i;
            // SAFETY: AVX2, the shape and the block's extent in `src` were just checked;
            // `out` has room for the 16 registers a block takes at most.
            unsafe { x86::load(src.as_ptr(), ss, self.w, self.h, out) };
            self.kernels = Some(x86::kernels(self.w, self.h));
            return true;
        }
        let _ = (src, ss);
        false
    }

    /// Whether [`Self::load`] succeeded for a block of this shape.
    #[cfg(target_arch = "x86_64")]
    #[inline]
    pub(crate) fn is(&self, w: usize, h: usize) -> bool {
        self.shape() == Some((w, h))
    }

    /// `(w, h)` once loaded.
    #[cfg(target_arch = "x86_64")]
    #[inline]
    pub(crate) fn shape(&self) -> Option<(usize, usize)> {
        self.kernels.map(|_| (self.w, self.h))
    }

    /// # Safety
    /// `self` is loaded.
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    unsafe fn parts(&self) -> (&'static x86::Kernels, *const core::arch::x86_64::__m256i) {
        debug_assert!(self.kernels.is_some());
        (self.kernels.unwrap_unchecked(), self.rows.as_ptr() as *const _)
    }

    /// `sum |H (s - r)|` against the block at `r`.
    ///
    /// # Safety
    /// `self` is loaded; `r` is valid for `h` rows of `w` bytes at stride `rs`.
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    pub(crate) unsafe fn one(&self, r: *const u8, rs: usize) -> u32 {
        let (k, s) = self.parts();
        (k.one)(s, r, rs)
    }

    /// [`Self::one`] against the rounded average `(a + b + 1) >> 1` of two blocks.
    ///
    /// # Safety
    /// As [`Self::one`], for `a` and `b`.
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    pub(crate) unsafe fn one_avg(&self, a: *const u8, b: *const u8, rs: usize) -> u32 {
        let (k, s) = self.parts();
        (k.avg)(s, a, b, rs)
    }

    /// [`Self::one`] against four blocks. When half the block already puts all four at
    /// or above `limit`, those partial sums are returned.
    ///
    /// # Safety
    /// As [`Self::one`], for every `r[k]`.
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    pub(crate) unsafe fn four(&self, r: [*const u8; 4], rs: usize, limit: u32) -> [u32; 4] {
        let (k, s) = self.parts();
        (k.four)(s, &r, rs, limit)
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use core::arch::x86_64::*;

    /// The kernels of one block shape. Out of line and of fixed height: inlined into a
    /// search, or as loops, they came with an address computation per row that cost as
    /// much as the arithmetic.
    pub struct Kernels {
        pub one: unsafe fn(*const __m256i, *const u8, usize) -> u32,
        pub avg: unsafe fn(*const __m256i, *const u8, *const u8, usize) -> u32,
        pub four: unsafe fn(*const __m256i, &[*const u8; 4], usize, u32) -> [u32; 4],
    }

    impl Kernels {
        const fn of<const WIDE: bool, const BANDS: usize>() -> Self {
            Kernels { one: one::<WIDE, BANDS>, avg: avg::<WIDE, BANDS>, four: four::<WIDE, BANDS> }
        }
    }

    /// For sides of 8 and 16.
    #[inline]
    pub fn kernels(w: usize, h: usize) -> &'static Kernels {
        static ALL: [Kernels; 4] = [
            Kernels::of::<false, 1>(),
            Kernels::of::<false, 2>(),
            Kernels::of::<true, 2>(),
            Kernels::of::<true, 4>(),
        ];
        &ALL[2 * (w == 16) as usize + (h == 16) as usize]
    }

    /// `(1, 1)` byte pairs in the low half, `(1, -1)` in the high half.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn coef16() -> __m256i {
        let (s, d) = (0x0101_0101_0101_0101, 0xff01_ff01_ff01_ff01u64 as i64);
        _mm256_setr_epi64x(s, s, d, d)
    }

    /// The same per half: `(1, 1)` in its low eight bytes, `(1, -1)` in its high eight.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn coef8() -> __m256i {
        let (s, d) = (0x0101_0101_0101_0101, 0xff01_ff01_ff01_ff01u64 as i64);
        _mm256_setr_epi64x(s, d, s, d)
    }

    /// Sixteen bytes in both halves.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn both(p: *const u8) -> __m256i {
        _mm256_broadcastsi128_si256(_mm_loadu_si128(p as *const __m128i))
    }

    /// Eight bytes of `p`, then eight of `q`.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn l8x2(p: *const u8, q: *const u8) -> __m128i {
        let lo = _mm_castsi128_pd(_mm_loadl_epi64(p as *const __m128i));
        _mm_castpd_si128(crate::pack::loadh_pd(lo, q as *const f64))
    }

    /// The low eight bytes of `v` filling the low half, the high eight the high half.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn halves(v: __m128i) -> __m256i {
        _mm256_permute4x64_epi64::<0b01_01_00_00>(_mm256_castsi128_si256(v))
    }

    /// Vertical butterflies over four rows and the folded last stage, added to `acc`.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn band(d: [__m256i; 4], acc: __m256i) -> __m256i {
        let (t0, t1) = (_mm256_add_epi16(d[0], d[1]), _mm256_sub_epi16(d[0], d[1]));
        let (t2, t3) = (_mm256_add_epi16(d[2], d[3]), _mm256_sub_epi16(d[2], d[3]));
        // Neighbouring words of `a` and `b` are the last stage's pairs.
        let fold = |a: __m256i, b: __m256i| {
            let (a, b) = (_mm256_abs_epi16(a), _mm256_abs_epi16(b));
            let even = _mm256_blend_epi16::<0xaa>(a, _mm256_slli_epi32::<16>(b));
            let odd = _mm256_blend_epi16::<0xaa>(_mm256_srli_epi32::<16>(a), b);
            _mm256_max_epi16(even, odd)
        };
        let x = fold(_mm256_add_epi16(t0, t2), _mm256_sub_epi16(t0, t2));
        let y = fold(_mm256_add_epi16(t1, t3), _mm256_sub_epi16(t1, t3));
        _mm256_add_epi16(acc, _mm256_add_epi16(x, y))
    }

    /// Twice the sum of the accumulator's words.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn total(acc: __m256i) -> u32 {
        let v = _mm256_madd_epi16(acc, _mm256_set1_epi16(2));
        let v = _mm_add_epi32(_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v));
        let v = _mm_add_epi32(v, _mm_shuffle_epi32::<0b11_10_11_10>(v));
        // At most 256 differences of 255, each counted 16 times over: below 2^21.
        _mm_cvtsi128_si32(v).wrapping_add(_mm_extract_epi32::<1>(v)) as u32
    }

    /// [`total`] of four accumulators.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn totals(a: &[__m256i; 4]) -> __m128i {
        let two = _mm256_set1_epi16(2);
        let m = |k: usize| _mm256_madd_epi16(a[k], two);
        let h = _mm256_hadd_epi32(_mm256_hadd_epi32(m(0), m(1)), _mm256_hadd_epi32(m(2), m(3)));
        _mm_add_epi32(_mm256_castsi256_si128(h), _mm256_extracti128_si256::<1>(h))
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    pub unsafe fn load(s: *const u8, ss: usize, w: usize, h: usize, out: *mut __m256i) {
        if w == 16 {
            let coef = coef16();
            for r in 0..h {
                _mm256_storeu_si256(out.add(r), _mm256_maddubs_epi16(both(crate::rows::at(s, r, ss)), coef));
            }
        } else {
            let coef = coef8();
            for b in 0..h / 8 {
                for r in 0..4 {
                    let p = crate::rows::at(s, 8 * b + r, ss);
                    let v = _mm256_maddubs_epi16(halves(l8x2(p, crate::rows::at(p, 4, ss))), coef);
                    _mm256_storeu_si256(out.add(4 * b + r), v);
                }
            }
        }
    }

    // The differences below are reference minus source: the sign does not matter to the
    // absolute values, and this way round the stored operand folds into the subtraction.

    /// Rows a band covers: four of 16 samples, or two groups of four of 8.
    const fn rows(wide: bool) -> usize {
        if wide { 4 } else { 8 }
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn coef(wide: bool) -> __m256i {
        if wide { coef16() } else { coef8() }
    }

    /// Band `b` of the block at `r` added to `acc`.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn add_one<const WIDE: bool>(
        s: *const __m256i,
        r: *const u8,
        rs: usize,
        b: usize,
        acc: __m256i,
    ) -> __m256i {
        let (s, r, coef) = (s.add(b << 2), crate::rows::at(r, crate::rows::off(b, rows(WIDE)), rs), coef(WIDE));
        let d = |i: usize| {
            let v = if WIDE {
                both(crate::rows::at(r, i, rs))
            } else {
                halves(l8x2(crate::rows::at(r, i, rs), crate::rows::at(r, 4 + i, rs)))
            };
            _mm256_sub_epi16(_mm256_maddubs_epi16(v, coef), *s.add(i))
        };
        band([d(0), d(1), d(2), d(3)], acc)
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn add_avg<const WIDE: bool>(
        s: *const __m256i,
        p: *const u8,
        q: *const u8,
        rs: usize,
        b: usize,
        acc: __m256i,
    ) -> __m256i {
        let (at, coef) = (b * rows(WIDE), coef(WIDE));
        let (s, p, q) = (s.add(4 * b), crate::rows::at(p, at, rs), crate::rows::at(q, at, rs));
        let d = |i: usize| {
            let v = if WIDE {
                _mm256_avg_epu8(both(crate::rows::at(p, i, rs)), both(crate::rows::at(q, i, rs)))
            } else {
                let x = l8x2(crate::rows::at(p, i, rs), crate::rows::at(p, 4 + i, rs));
                let y = l8x2(crate::rows::at(q, i, rs), crate::rows::at(q, 4 + i, rs));
                halves(_mm_avg_epu8(x, y))
            };
            _mm256_sub_epi16(_mm256_maddubs_epi16(v, coef), *s.add(i))
        };
        band([d(0), d(1), d(2), d(3)], acc)
    }

    #[inline(never)]
    #[target_feature(enable = "avx2")]
    unsafe fn one<const WIDE: bool, const BANDS: usize>(
        s: *const __m256i,
        r: *const u8,
        rs: usize,
    ) -> u32 {
        let mut acc = add_one::<WIDE>(s, r, rs, 0, _mm256_setzero_si256());
        if BANDS > 1 {
            acc = add_one::<WIDE>(s, r, rs, 1, acc);
        }
        if BANDS > 2 {
            acc = add_one::<WIDE>(s, r, rs, 2, acc);
            acc = add_one::<WIDE>(s, r, rs, 3, acc);
        }
        total(acc)
    }

    #[inline(never)]
    #[target_feature(enable = "avx2")]
    unsafe fn avg<const WIDE: bool, const BANDS: usize>(
        s: *const __m256i,
        p: *const u8,
        q: *const u8,
        rs: usize,
    ) -> u32 {
        let mut acc = add_avg::<WIDE>(s, p, q, rs, 0, _mm256_setzero_si256());
        if BANDS > 1 {
            acc = add_avg::<WIDE>(s, p, q, rs, 1, acc);
        }
        if BANDS > 2 {
            acc = add_avg::<WIDE>(s, p, q, rs, 2, acc);
            acc = add_avg::<WIDE>(s, p, q, rs, 3, acc);
        }
        total(acc)
    }

    #[inline(never)]
    #[target_feature(enable = "avx2")]
    unsafe fn four<const WIDE: bool, const BANDS: usize>(
        s: *const __m256i,
        r: &[*const u8; 4],
        rs: usize,
        limit: u32,
    ) -> [u32; 4] {
        let mut acc = [_mm256_setzero_si256(); 4];
        let half = BANDS.div_ceil(2);
        let mut b = 0;
        let sums = loop {
            for _ in 0..half {
                for k in 0..4 {
                    acc[k] = add_one::<WIDE>(s, r[k], rs, b, acc[k]);
                }
                b = b.wrapping_add(1); // at most `BANDS`
            }
            let t = totals(&acc);
            if b == BANDS {
                break t;
            }
            // Sums are below 2^18, so the signed minimum serves.
            let l = _mm_set1_epi32(limit.min(i32::MAX as u32) as i32);
            let far = _mm_cmpeq_epi32(_mm_min_epi32(t, l), l);
            if _mm_movemask_epi8(far) == 0xffff {
                break t;
            }
        };
        let mut out = [0u32; 4];
        _mm_storeu_si128(out.as_mut_ptr() as *mut __m128i, sums);
        out
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    /// `sum |H d|` over the 4x4 blocks, by the definition.
    fn scalar(s: &[u8], ss: usize, r: &dyn Fn(usize, usize) -> i32, w: usize, h: usize) -> u32 {
        let mut t = 0;
        for by in (0..h).step_by(4) {
            for bx in (0..w).step_by(4) {
                let mut m = [[0i32; 4]; 4];
                for y in 0..4 {
                    for x in 0..4 {
                        m[y][x] = s[(by + y) * ss + bx + x] as i32 - r(bx + x, by + y);
                    }
                }
                for _ in 0..2 {
                    // One pass of rows, then a transpose.
                    let mut n = [[0i32; 4]; 4];
                    for y in 0..4 {
                        let [a, b, c, d] = m[y];
                        let v = [a + b + c + d, a - b + c - d, a + b - c - d, a - b - c + d];
                        for x in 0..4 {
                            n[x][y] = v[x];
                        }
                    }
                    m = n;
                }
                t += m.iter().flatten().map(|v| v.unsigned_abs()).sum::<u32>();
            }
        }
        t
    }

    #[test]
    fn every_form_matches_the_definition() {
        let mut s = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 24) as u8
        };
        let (ss, rs) = (24usize, 40usize);
        for round in 0..if cfg!(miri) { 16 } else { 600 } {
            let (w, h) = [(16, 16), (16, 8), (8, 16), (8, 8)][round % 4];
            let mut px = |k: usize| match (round / 4) % 4 {
                0 => next(),
                1 => 255 * (next() & 1),
                2 => 255 * ((k / 3) & 1) as u8, // the largest coefficients
                _ => 100 + (next() & 7),
            };
            let src: Vec<u8> = (0..15 * ss + 16).map(&mut px).collect();
            let rf: Vec<u8> = (0..24 * rs).map(&mut px).collect();
            let at = [0usize, 5, 2 * rs + 1, 7 * rs + 20];
            let want = |o: usize| scalar(&src, ss, &|x, y| rf[o + y * rs + x] as i32, w, h);
            let mut t = SatdSource::new(w, h);
            assert!(!t.is(w, h) && !t.load(&src[..(h - 1) * ss + w - 1], ss));
            if !t.load(&src, ss) {
                return; // no AVX2
            }
            // SAFETY: loaded; 16 rows of 16 bytes from every offset are inside `rf`.
            unsafe {
                let p = at.map(|o| rf.as_ptr().add(o));
                for (&o, &p) in at.iter().zip(&p) {
                    assert_eq!(t.one(p, rs), want(o), "{w}x{h} {round}");
                }
                assert_eq!(t.four(p, rs, u32::MAX), at.map(want), "{w}x{h} {round}");
                for limit in [1, want(at[0]), want(at[1]) / 2, 40_000] {
                    for (got, o) in t.four(p, rs, limit).iter().zip(at) {
                        let v = want(o);
                        assert!(*got == v || (*got >= limit && v >= limit), "{limit}");
                    }
                }
                let avg = |x: usize, y: usize| {
                    let (a, b) = (rf[at[1] + y * rs + x] as i32, rf[at[2] + y * rs + x] as i32);
                    (a + b + 1) >> 1
                };
                assert_eq!(t.one_avg(p[1], p[2], rs), scalar(&src, ss, &avg, w, h));
            }
        }
    }
}
