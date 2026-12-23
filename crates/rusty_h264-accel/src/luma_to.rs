//! Quarter-pel **luma** motion compensation written straight to a strided destination.
//!
//! One entry, [`mc_luma_to`], covers the sixteen fractional positions at widths 4, 8 and
//! 16. The older kernels in `luma_mc` write a packed `w * h` block, one function per
//! filter shape, each with its own bounds checks and CPU test; a caller whose
//! destination is a picture then copies the block out row by row. Here the window and
//! the destination are checked once and the last instruction of a row stores it where it
//! belongs.
//!
//! Three things make the kernels short:
//!
//! - **A narrow block fills a register.** Blocks 4 and 8 wide keep row `r` in the low lane
//!   and row `r + 1` in the high lane, so one 256-bit pass makes two rows.
//! - **A row is filtered once.** The vertical taps slide over rows (or row pairs) that are
//!   already in registers. Four rows go by per loop pass, which is what the smallest
//!   H.264 block has.
//! - **The centre filter stays in 16 bits.** Applying the 6-tap twice needs 20 bits, but the
//!   result is wanted as `(a - 5b + 20c + 512) >> 10`, with `a`, `b`, `c` the outer, middle
//!   and inner pair sums of the first pass. Floors nest, so
//!   `((((a - b) >> 2) - b + c) >> 2) + c` is exactly `(a - 5b + 20c) >> 4`, and
//!   `(x + 32) >> 6` of that is the wanted value. Only `+ c` can leave `i16` (by at most
//!   382, at sums that clip to 0 or 255 either way), so it is a saturating add.
//!
//! The scalar twin is `scalar_to`, written from the standard's formulas.

/// The four positions of the 6-tap `(1, -5, 20, 20, -5, 1)` this file is tested against.
#[cfg(any(test, not(target_arch = "x86_64")))]
#[allow(dead_code)]
fn scalar_to(t: &[u8], ts: usize, dst: &mut [u8], ds: usize, w: usize, h: usize, fx: u8, fy: u8) {
    let at = |r: usize, c: usize| t[r * ts + c] as i32;
    let tap = |v: [i32; 6]| v[0] - 5 * v[1] + 20 * v[2] + 20 * v[3] - 5 * v[4] + v[5];
    let clip = |v: i32| v.clamp(0, 255);
    // Raw taps with the block's sample (r, c) at window (r + 2, c + 2).
    let hr = |r: usize, c: usize| tap(core::array::from_fn(|k| at(r, c + k)));
    let vr = |r: usize, c: usize| tap(core::array::from_fn(|k| at(r + k, c)));
    for r in 0..h {
        for c in 0..w {
            let full = |dr: usize, dc: usize| at(r + 2 + dr, c + 2 + dc);
            let b = |dr: usize| clip((hr(r + 2 + dr, c) + 16) >> 5);
            let v = |dc: usize| clip((vr(r, c + 2 + dc) + 16) >> 5);
            let j = || clip((tap(core::array::from_fn(|k| hr(r + k, c))) + 512) >> 10);
            let avg = |x: i32, y: i32| (x + y + 1) >> 1;
            dst[r * ds + c] = match (fx, fy) {
                (0, 0) => full(0, 0),
                (2, 0) => b(0),
                (0, 2) => v(0),
                (2, 2) => j(),
                (1, 0) => avg(b(0), full(0, 0)),
                (3, 0) => avg(b(0), full(0, 1)),
                (0, 1) => avg(v(0), full(0, 0)),
                (0, 3) => avg(v(0), full(1, 0)),
                (1, 1) => avg(b(0), v(0)),
                (3, 1) => avg(b(0), v(1)),
                (1, 3) => avg(b(1), v(0)),
                (3, 3) => avg(b(1), v(1)),
                (2, 1) => avg(j(), b(0)),
                (2, 3) => avg(j(), b(1)),
                (1, 2) => avg(j(), v(0)),
                _ => avg(j(), v(1)),
            } as u8;
        }
    }
}

/// Motion-compensate a `w * h` luma block into `dst` at row stride `ds`.
///
/// `t` starts two rows above and two samples left of the block's integer position, rows
/// `ts` apart (the 6-tap halo, `w + 5` by `h + 5`); `fx`, `fy` are the quarter-sample
/// fractions, `(0, 0)` being a copy. With `avg` the block is averaged onto what `dst`
/// holds, `(dst + new + 1) >> 1`: the second reference of a bi-predicted block. Returns `false`, having written nothing, when the CPU
/// has no AVX2, the shape is not one of H.264's, or `t` ends less than 16 bytes into the
/// halo's last row; the caller then takes the packed kernels.
///
/// # Panics
/// If `dst` does not hold `h` rows of `w` samples at `ds`.
#[inline]
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn mc_luma_to(t: &[u8], ts: usize, dst: &mut [u8], ds: usize, w: usize, h: usize, fx: u8, fy: u8, avg: bool) -> bool {
    // Bounded strides (see `rows::stride`): no product below can wrap.
    let (ts, ds) = (crate::rows::stride(ts), crate::rows::stride(ds));
    #[cfg(target_arch = "x86_64")]
    if (cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2"))
        && matches!(w, 4 | 8 | 16)
        && matches!(h, 4 | 8 | 16)
        && ts >= w + 5
        && t.len() >= (h + 4) * ts + if w == 16 { 21 } else { 16 }
    {
        assert!(dst.len() >= (h - 1) * ds + w);
        // SAFETY: AVX2 is present. Every kernel reads rows 0..h + 5 of the window, at
        // most 21 bytes (w == 16) or 16 bytes (narrower) from the start of a row, and
        // writes `w` bytes in each of `h` rows: both just checked.
        unsafe {
            let (s, d) = (t.as_ptr(), dst.as_mut_ptr());
            match (w, avg) {
                (16, false) => avx2::run::<16, false>(s, ts, d, ds, h, fx & 3, fy & 3),
                (16, true) => avx2::run::<16, true>(s, ts, d, ds, h, fx & 3, fy & 3),
                (8, false) => avx2::run::<8, false>(s, ts, d, ds, h, fx & 3, fy & 3),
                (8, true) => avx2::run::<8, true>(s, ts, d, ds, h, fx & 3, fy & 3),
                (_, false) => avx2::run::<4, false>(s, ts, d, ds, h, fx & 3, fy & 3),
                (_, true) => avx2::run::<4, true>(s, ts, d, ds, h, fx & 3, fy & 3),
            }
        }
        return true;
    }
    let _ = (t, ts, dst, ds, w, h, fx, fy, avg);
    false
}

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use crate::pack::packus256;
    use std::arch::x86_64::*;

    /// No average; with the full-pel sample; with the vertical half-pel; with the
    /// horizontal half-pel of the same row; of the row below.
    const PLAIN: u8 = 0;
    const FULL: u8 = 1;
    const VERT: u8 = 2;
    const HOR0: u8 = 3;
    const HOR1: u8 = 4;

    /// # Safety
    /// See [`super::mc_luma_to`].
    #[inline]
    #[target_feature(enable = "avx2")]
    pub unsafe fn run<const W: usize, const A: bool>(s: *const u8, ts: usize, d: *mut u8, ds: usize, h: usize, fx: u8, fy: u8) {
        let g = crate::rows::at(s, 2, ts).add(2); // the block's integer sample
        let row = crate::rows::at(s, 2, ts); // its row, at the first horizontal tap
        let col = s.add(2); // its column, at the first vertical tap
        match fy << 2 | fx {
            0b00_00 => copy::<W, A>(g, ts, d, ds, h),
            0b00_01 => hor::<W, FULL, A>(row, g, ts, d, ds, h),
            0b00_10 => hor::<W, PLAIN, A>(row, g, ts, d, ds, h),
            0b00_11 => hor::<W, FULL, A>(row, g.add(1), ts, d, ds, h),
            0b01_00 => ver::<W, FULL, A>(col, g, ts, d, ds, h),
            0b10_00 => ver::<W, PLAIN, A>(col, g, ts, d, ds, h),
            0b11_00 => ver::<W, FULL, A>(col, g.add(ts), ts, d, ds, h),
            0b01_01 => ver::<W, HOR0, A>(col, row, ts, d, ds, h),
            0b01_11 => ver::<W, HOR0, A>(col.add(1), row, ts, d, ds, h),
            0b11_01 => ver::<W, HOR0, A>(col, row.add(ts), ts, d, ds, h),
            0b11_11 => ver::<W, HOR0, A>(col.add(1), row.add(ts), ts, d, ds, h),
            0b10_10 => centre::<W, PLAIN, A>(s, col, ts, d, ds, h),
            0b01_10 => centre::<W, HOR0, A>(s, col, ts, d, ds, h),
            0b11_10 => centre::<W, HOR1, A>(s, col, ts, d, ds, h),
            0b10_01 => centre::<W, VERT, A>(s, col, ts, d, ds, h),
            _ => centre::<W, VERT, A>(s, col.add(1), ts, d, ds, h),
        }
    }

    /// Two 16-byte loads, one per lane.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn two(a: *const u8, b: *const u8) -> __m256i {
        let x = _mm256_castsi128_si256(_mm_loadu_si128(a as *const __m128i));
        _mm256_inserti128_si256::<1>(x, _mm_loadu_si128(b as *const __m128i))
    }

    /// Store row `r` (low lane) and row `r + 1` (high lane), `W` bytes each; with `A`,
    /// averaged onto what is there.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn put2<const W: usize, const A: bool>(d: *mut u8, ds: usize, v: __m256i) {
        put1::<W, A>(d, _mm256_castsi256_si128(v));
        put1::<W, A>(d.add(ds), _mm256_extracti128_si256::<1>(v));
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn put1<const W: usize, const A: bool>(d: *mut u8, v: __m128i) {
        let v = if A { _mm_avg_epu8(v, get1::<W>(d)) } else { v };
        match W {
            16 => _mm_storeu_si128(d as *mut __m128i, v),
            8 => _mm_storel_epi64(d as *mut __m128i, v),
            _ => d.cast::<i32>().write_unaligned(_mm_cvtsi128_si32(v)),
        }
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn get1<const W: usize>(s: *const u8) -> __m128i {
        match W {
            16 => _mm_loadu_si128(s as *const __m128i),
            8 => _mm_loadl_epi64(s as *const __m128i),
            _ => _mm_cvtsi32_si128(s.cast::<i32>().read_unaligned()),
        }
    }

    /// The raw horizontal 6-tap. Narrow: 8 samples of two rows (`a`, `b` their first
    /// taps). 16 wide: one row; the high lane is loaded from its fifth byte, so the read
    /// ends exactly at the last tap.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn htap<const W: usize>(a: *const u8, b: *const u8) -> __m256i {
        let k = if W == 16 { 3 } else { 0 };
        let x = if W == 16 { two(a, a.add(5)) } else { two(a, b) };
        let pairs = |o: i8| {
            let p = |i: i8| i / 2 + (i & 1) + o;
            let q = |i: i8| p(i) + k;
            _mm256_setr_epi8(
                p(0), p(1), p(2), p(3), p(4), p(5), p(6), p(7), p(8), p(9), p(10), p(11), p(12), p(13), p(14), p(15), //
                q(0), q(1), q(2), q(3), q(4), q(5), q(6), q(7), q(8), q(9), q(10), q(11), q(12), q(13), q(14), q(15),
            )
        };
        let ab = _mm256_maddubs_epi16(_mm256_shuffle_epi8(x, pairs(0)), _mm256_set1_epi16(AB));
        let cd = _mm256_maddubs_epi16(_mm256_shuffle_epi8(x, pairs(2)), _mm256_set1_epi16(CD));
        let ef = _mm256_maddubs_epi16(_mm256_shuffle_epi8(x, pairs(4)), _mm256_set1_epi16(EF));
        _mm256_add_epi16(_mm256_add_epi16(ab, cd), ef)
    }
    /// The taps as byte pairs: (1, -5), (20, 20), (-5, 1).
    const AB: i16 = i16::from_le_bytes([1, -5i8 as u8]);
    const CD: i16 = i16::from_le_bytes([20, 20]);
    const EF: i16 = i16::from_le_bytes([-5i8 as u8, 1]);

    /// `(v + 16) >> 5` in every lane (`pmulhrsw` by 1024).
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn half(v: __m256i) -> __m256i {
        _mm256_mulhrs_epi16(v, _mm256_set1_epi16(1024))
    }

    /// Clip two rows' results to bytes. 16 wide the rows come in `r0` and `r1` and leave
    /// interleaved by lane ([`fin`] sorts them); narrow, both rows are in `r0`.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn join<const W: usize>(r0: __m256i, r1: __m256i) -> __m256i {
        if W == 16 {
            packus256(r0, r1)
        } else {
            packus256(r0, r0)
        }
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn fin<const W: usize>(v: __m256i) -> __m256i {
        if W == 16 {
            _mm256_permute4x64_epi64::<0b11_01_10_00>(v)
        } else {
            v
        }
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn copy<const W: usize, const A: bool>(g: *const u8, ts: usize, d: *mut u8, ds: usize, h: usize) {
        let (mut g, mut d) = (g, d);
        for _ in 0..h / 4 {
            for r in 0..4 {
                put1::<W, A>(crate::rows::at(d, r, ds), get1::<W>(crate::rows::at(g, r, ts)));
            }
            g = g.wrapping_add(ts << 2);
            d = d.wrapping_add(ds << 2);
        }
    }

    /// Horizontal half-pel, plain or averaged with the full-pel block at `f`.
    #[target_feature(enable = "avx2")]
    unsafe fn hor<const W: usize, const MODE: u8, const A: bool>(s: *const u8, f: *const u8, ts: usize, d: *mut u8, ds: usize, h: usize) {
        let (mut s, mut f, mut d) = (s, f, d);
        for _ in 0..h / 2 {
            let r0 = half(htap::<W>(s, s.add(ts)));
            let r1 = if W == 16 { half(htap::<W>(s.add(ts), s)) } else { r0 };
            let mut o = fin::<W>(join::<W>(r0, r1));
            if MODE == FULL {
                o = _mm256_avg_epu8(o, two(f, f.add(ts)));
            }
            put2::<W, A>(d, ds, o);
            s = s.wrapping_add(ts << 1);
            f = f.wrapping_add(ts << 1);
            d = d.wrapping_add(ds << 1);
        }
    }

    /// The raw vertical 6-tap over a column of rows, `v.next2()` giving the tap registers
    /// of the next two output rows. 16 wide: rows zero-extended to 16 bits. Narrow: rows
    /// `k` and `k + 1` interleaved bytewise, for the two output rows in the two lanes.
    struct Column<const W: usize> {
        s: *const u8,
        ts: usize,
        /// 16 wide: the five rows before the next one. Narrow: `w[0..2]` are the pair
        /// registers at rows 0 and 2; `last` is row 4.
        w: [__m256i; 5],
        last: __m128i,
    }

    impl<const W: usize> Column<W> {
        #[inline]
        #[target_feature(enable = "avx2")]
        unsafe fn wide(p: *const u8) -> __m256i {
            _mm256_cvtepu8_epi16(_mm_loadu_si128(p as *const __m128i))
        }

        #[inline]
        #[target_feature(enable = "avx2")]
        unsafe fn narrow(p: *const u8) -> __m128i {
            _mm_loadl_epi64(p as *const __m128i)
        }

        /// The pair register of rows (a, b) and (b, c).
        #[inline]
        #[target_feature(enable = "avx2")]
        unsafe fn pairs(a: __m128i, b: __m128i, c: __m128i) -> __m256i {
            let lo = _mm256_castsi128_si256(_mm_unpacklo_epi8(a, b));
            _mm256_inserti128_si256::<1>(lo, _mm_unpacklo_epi8(b, c))
        }

        #[inline]
        #[target_feature(enable = "avx2")]
        unsafe fn new(s: *const u8, ts: usize) -> Self {
            let z = _mm256_setzero_si256();
            if W == 16 {
                let w = [Self::wide(s), Self::wide(s.add(ts)), Self::wide(crate::rows::at(s, 2, ts)), Self::wide(crate::rows::at(s, 3, ts)), Self::wide(crate::rows::at(s, 4, ts))];
                Column { s: crate::rows::at(s, 5, ts), ts, w, last: _mm_setzero_si128() }
            } else {
                let r: [__m128i; 5] = [Self::narrow(s), Self::narrow(s.add(ts)), Self::narrow(crate::rows::at(s, 2, ts)), Self::narrow(crate::rows::at(s, 3, ts)), Self::narrow(crate::rows::at(s, 4, ts))];
                let w = [Self::pairs(r[0], r[1], r[2]), Self::pairs(r[2], r[3], r[4]), z, z, z];
                Column { s: crate::rows::at(s, 5, ts), ts, w, last: r[4] }
            }
        }

        /// The next two rows, rounded to half-pel samples but not clipped: one row in
        /// each result (16 wide), or both in the first.
        #[inline]
        #[target_feature(enable = "avx2")]
        unsafe fn next2(&mut self) -> (__m256i, __m256i) {
            let (p, q) = (self.s, self.s.add(self.ts));
            self.s = self.s.wrapping_add(self.ts << 1);
            if W == 16 {
                let [a, b, c, d, e] = self.w;
                let (f, g) = (Self::wide(p), Self::wide(q));
                let tap = |a, b, c, d, e, f| {
                    let five = _mm256_mullo_epi16(_mm256_add_epi16(b, e), _mm256_set1_epi16(5));
                    let twenty = _mm256_mullo_epi16(_mm256_add_epi16(c, d), _mm256_set1_epi16(20));
                    _mm256_add_epi16(_mm256_sub_epi16(_mm256_add_epi16(a, f), five), twenty)
                };
                let r = (half(tap(a, b, c, d, e, f)), half(tap(b, c, d, e, f, g)));
                self.w = [c, d, e, f, g];
                r
            } else {
                let (r5, r6) = (Self::narrow(p), Self::narrow(q));
                let (ab, cd) = (self.w[0], self.w[1]);
                let ef = Self::pairs(self.last, r5, r6);
                let v = _mm256_add_epi16(
                    _mm256_add_epi16(
                        _mm256_maddubs_epi16(ab, _mm256_set1_epi16(AB)),
                        _mm256_maddubs_epi16(cd, _mm256_set1_epi16(CD)),
                    ),
                    _mm256_maddubs_epi16(ef, _mm256_set1_epi16(EF)),
                );
                self.w[0] = cd;
                self.w[1] = ef;
                self.last = r6;
                let r = half(v);
                (r, r)
            }
        }
    }

    /// Vertical half-pel from column `s`: plain, averaged with the full-pel block at `f`,
    /// or (`HOR0`) with the horizontal half-pel of the rows at `f`.
    #[target_feature(enable = "avx2")]
    unsafe fn ver<const W: usize, const MODE: u8, const A: bool>(s: *const u8, f: *const u8, ts: usize, d: *mut u8, ds: usize, h: usize) {
        let mut col = Column::<W>::new(s, ts);
        let (mut f, mut d) = (f, d);
        // Four rows a pass: the sliding registers then move once per four rows.
        for _ in 0..h / 4 {
            for _ in 0..2 {
                let (r0, r1) = col.next2();
                let mut o = join::<W>(r0, r1);
                if MODE == HOR0 {
                    let h0 = half(htap::<W>(f, f.add(ts)));
                    let h1 = if W == 16 { half(htap::<W>(f.add(ts), f)) } else { h0 };
                    o = _mm256_avg_epu8(o, join::<W>(h0, h1));
                }
                o = fin::<W>(o);
                if MODE == FULL {
                    o = _mm256_avg_epu8(o, two(f, f.add(ts)));
                }
                put2::<W, A>(d, ds, o);
                f = f.wrapping_add(ts << 1);
                d = d.wrapping_add(ds << 1);
            }
        }
    }

    /// The second 6-tap, over raw first-pass values, rounded (see the module docs).
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn ctap(a: __m256i, b: __m256i, c: __m256i, d: __m256i, e: __m256i, f: __m256i) -> __m256i {
        let (a, b, c) = (_mm256_add_epi16(a, f), _mm256_add_epi16(b, e), _mm256_add_epi16(c, d));
        let x = _mm256_srai_epi16::<2>(_mm256_sub_epi16(a, b));
        let x = _mm256_srai_epi16::<2>(_mm256_adds_epi16(_mm256_sub_epi16(x, b), c));
        // `(x + 32) >> 6` is `pmulhrsw` by 512.
        _mm256_mulhrs_epi16(_mm256_add_epi16(x, c), _mm256_set1_epi16(512))
    }

    /// Centre half-pel from the window at `s`: plain, or averaged with the horizontal
    /// half-pel of the same row (`HOR0`) or the next (`HOR1`), both already in the first
    /// pass, or with the vertical half-pel of the column at `v` (`VERT`).
    #[target_feature(enable = "avx2")]
    unsafe fn centre<const W: usize, const MODE: u8, const A: bool>(s: *const u8, v: *const u8, ts: usize, d: *mut u8, ds: usize, h: usize) {
        // `x` holds the filtered rows before the next ones. 16 wide: x[k] is row r + k.
        // Narrow: x[k] holds rows r + k and r + k + 1 in its lanes; the odd pairs are
        // filtered, the even ones put together from their neighbours, and x[4] is unused.
        let row = |r: usize| crate::rows::at(s, r, ts);
        let between = |a: __m256i, b: __m256i| _mm256_permute2x128_si256::<0x21>(a, b);
        let mut x: [__m256i; 5];
        if W == 16 {
            x = [htap::<W>(row(0), s), htap::<W>(row(1), s), htap::<W>(row(2), s), htap::<W>(row(3), s), htap::<W>(row(4), s)];
        } else {
            let (x1, x3) = (htap::<W>(row(1), row(2)), htap::<W>(row(3), row(4)));
            x = [htap::<W>(row(0), row(1)), x1, between(x1, x3), x3, x3];
        }
        let mut col = Column::<W>::new(v, if MODE == VERT { ts } else { 0 });
        let mut n = row(5);
        let mut d = d;
        for _ in 0..h / 4 {
            for _ in 0..2 {
                let [a, b, c, e, f] = x;
                let (f, g, i) = if W == 16 {
                    (f, htap::<W>(n, n), htap::<W>(n.add(ts), n))
                } else {
                    let g = htap::<W>(n, n.add(ts));
                    (between(e, g), g, g)
                };
                n = n.wrapping_add(ts << 1);
                let r0 = ctap(a, b, c, e, f, g);
                let r1 = if W == 16 { ctap(b, c, e, f, g, i) } else { r0 };
                let mut o = join::<W>(r0, r1);
                o = match MODE {
                    HOR0 => _mm256_avg_epu8(o, join::<W>(half(c), half(e))),
                    HOR1 => _mm256_avg_epu8(o, join::<W>(half(e), half(f))),
                    VERT => {
                        let (v0, v1) = col.next2();
                        _mm256_avg_epu8(o, join::<W>(v0, v1))
                    }
                    _ => o,
                };
                o = fin::<W>(o);
                put2::<W, A>(d, ds, o);
                d = d.wrapping_add(ds << 1);
                x = [c, e, f, g, i];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(s: &mut u32) -> u32 {
        *s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        *s >> 8
    }

    /// Every position, width and height; random samples and the two extremes, which drive
    /// the centre filter past `i16` and into the saturating add.
    #[test]
    fn matches_scalar() {
        let mut seed = 5u32;
        let trials = if cfg!(miri) { 3 } else { 60 };
        let mut ran = 0;
        for trial in 0..trials {
            for (w, h) in [(4, 4), (4, 8), (8, 4), (8, 8), (8, 16), (16, 8), (16, 16)] {
                let ts = w + 5 + (trial % 4) * 7;
                // Exactly the documented window: any wider read is out of bounds.
                let n = (h + 4) * ts + if w == 16 { 21 } else { 16 };
                let t: Vec<u8> = (0..n)
                    .map(|_| match trial % 3 {
                        0 => lcg(&mut seed) as u8,
                        1 => if lcg(&mut seed) & 1 == 0 { 0 } else { 255 },
                        _ => if lcg(&mut seed) % 5 == 0 { 0 } else { 255 },
                    })
                    .collect();
                for f in 0..16u8 {
                    let ds = w + trial % 3;
                    let mut a = vec![7u8; (h - 1) * ds + w];
                    let mut b = a.clone();
                    scalar_to(&t, ts, &mut a, ds, w, h, f & 3, f >> 2);
                    if mc_luma_to(&t, ts, &mut b, ds, w, h, f & 3, f >> 2, false) {
                        assert_eq!(a, b, "{w}x{h} frac ({}, {}) trial {trial}", f & 3, f >> 2);
                        ran += 1;
                        let mut c: Vec<u8> = b.iter().map(|&x| x.wrapping_mul(37) ^ 0x5a).collect();
                        let mut want = c.clone();
                        for (r, row) in want.chunks_mut(ds).enumerate() {
                            for (x, &y) in row[..w].iter_mut().zip(&a[r * ds..]) {
                                *x = ((*x as u16 + y as u16 + 1) >> 1) as u8;
                            }
                        }
                        assert!(mc_luma_to(&t, ts, &mut c, ds, w, h, f & 3, f >> 2, true));
                        assert_eq!(want, c, "averaged {w}x{h} frac ({}, {})", f & 3, f >> 2);
                    }
                }
            }
        }
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") {
            assert_eq!(ran, trials * 7 * 16, "the kernel declined a window it must take");
        }
        let _ = ran;
    }

    /// Periodic windows of 0 and 255 matching the taps' signs: the largest and smallest
    /// values each pass can reach.
    #[test]
    fn matches_scalar_at_the_extremes() {
        let sign = [1, 0, 1, 1, 0, 1u8];
        for (w, h) in [(4, 4), (8, 8), (16, 16)] {
            let ts = 24;
            let n = (h + 4) * ts + 24;
            let step = if cfg!(miri) { 5 } else { 1 };
            for pr in (0..6).step_by(step) {
                for pc in (0..6).step_by(step) {
                    for inv in 0..2u8 {
                        for m in 0..3 {
                            let t: Vec<u8> = (0..n)
                                .map(|i| {
                                    let (r, c) = (sign[(i / ts + pr) % 6], sign[(i % ts + pc) % 6]);
                                    let v = match m { 0 => r ^ c ^ 1, 1 => r, _ => c };
                                    255 * (v ^ inv)
                                })
                                .collect();
                            for f in 0..16u8 {
                                let mut a = vec![0u8; h * w];
                                let mut b = a.clone();
                                scalar_to(&t, ts, &mut a, w, w, h, f & 3, f >> 2);
                                if mc_luma_to(&t, ts, &mut b, w, w, h, f & 3, f >> 2, false) {
                                    assert_eq!(a, b, "{w}x{h} frac ({}, {})", f & 3, f >> 2);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn declines_a_short_window() {
        let t = vec![0u8; 12 * 13 + 15];
        assert!(!mc_luma_to(&t, 13, &mut [0u8; 64], 8, 8, 8, 2, 2, false));
    }
}
