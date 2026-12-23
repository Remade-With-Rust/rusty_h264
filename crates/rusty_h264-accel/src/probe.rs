//! **Whole-frame probe kernels** for the encoder's per-frame decisions: the
//! global-motion probes, which compare one luma sample in 64 (every 8th column of
//! every 8th row) between two pictures at ~100 shifts, and the frame statistics.
//!
//! The samples sit 8 bytes apart, so a plain vector load carries one useful byte in
//! every 64-bit lane. That is exactly the shape `psadbw` reduces: with the other
//! seven bytes masked to zero, one instruction returns `|cur - ref|` per lane. Three
//! forms, all the same integer sums as the scalar loops (so bit-identical):
//!
//! * [`sad_step8`] - one shift, abandoned once it reaches a bound;
//! * [`sad_step8_x8`] - eight ADJACENT shifts at once. The seven bytes the first
//!   form masks away are the reference samples of the next seven shifts;
//! * [`Coarse7x7`] - the 49 shifts of a +-12 step-4 grid. Those only ever read
//!   samples of two column phases, so each phase is packed to dense bytes once and
//!   `psadbw` then compares 32 samples per instruction.
//!
//! AVX2 is found at RUN TIME unless the build already targets it (users of the
//! published crate build for baseline x86-64); every other machine runs the scalar
//! twin. A NEON twin is not written yet.

/// True when the AVX2 forms may run.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
#[inline]
fn wide() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// Bytes a kernel may touch from the first sample of an `nx` x `ny` step-8 grid:
/// the last row's `nx` whole 8-byte lanes.
#[inline]
fn grid_span(stride: usize, nx: usize, ny: usize) -> usize {
    (ny - 1) * 8 * stride + nx * 8
}

/// Scalar twin and oracle of [`sad_step8`].
pub fn sad_step8_scalar(
    cur: &[u8],
    rf: &[u8],
    stride: usize,
    nx: usize,
    ny: usize,
    bound: u64,
) -> u64 {
    let mut s = 0u64;
    for r in 0..ny {
        let base = r * 8 * stride;
        for c in 0..nx {
            s += cur[base + c * 8].abs_diff(rf[base + c * 8]) as u64;
        }
        if s >= bound {
            return u64::MAX;
        }
    }
    s
}

/// `Σ |cur - rf|` over the samples at `(8r * stride + 8c)`, `r < ny`, `c < nx`, or
/// `u64::MAX` once the sum of the rows so far reaches `bound`.
#[inline]
pub fn sad_step8(cur: &[u8], rf: &[u8], stride: usize, nx: usize, ny: usize, bound: u64) -> u64 {
    if nx == 0 || ny == 0 {
        return 0;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let need = grid_span(stride, nx, ny);
        if wide() && cur.len() >= need && rf.len() >= need {
            // SAFETY: AVX2 is present, and both slices hold every 8-byte lane of the grid.
            return unsafe {
                x86::sad_step8(cur.as_ptr(), rf.as_ptr(), stride, nx, ny, bound)
            };
        }
    }
    sad_step8_scalar(cur, rf, stride, nx, ny, bound)
}

/// `out[k] = sad_step8(cur, &rf[k..], ..)` for `k < 8`, unbounded: eight shifts one
/// column apart. `rf` must hold seven bytes past its last sample.
#[inline]
pub fn sad_step8_x8(
    cur: &[u8],
    rf: &[u8],
    stride: usize,
    nx: usize,
    ny: usize,
    out: &mut [u32; 8],
) {
    *out = [0; 8];
    if nx == 0 || ny == 0 {
        return;
    }
    let need = grid_span(stride, nx, ny);
    #[cfg(target_arch = "x86_64")]
    if wide() && cur.len() >= need && rf.len() >= need {
        // SAFETY: AVX2 is present, and both slices hold every 8-byte lane of the grid.
        unsafe { x86::sad_step8_x8(cur.as_ptr(), rf.as_ptr(), stride, nx, ny, out) };
        return;
    }
    assert!(rf.len() >= need);
    for (k, o) in out.iter_mut().enumerate() {
        *o = sad_step8_scalar(cur, &rf[k..], stride, nx, ny, u64::MAX) as u32;
    }
}

/// Scalar twin and oracle of [`sad_bi_step8`].
pub fn sad_bi_step8_scalar(
    cur: &[u8],
    p: &[u8],
    f: &[u8],
    stride: usize,
    nx: usize,
    ny: usize,
) -> u64 {
    let mut s = 0u64;
    for r in 0..ny {
        for c in 0..nx {
            let at = (r * stride + c) * 8;
            let avg = (p[at] as u32 + f[at] as u32 + 1) >> 1;
            s += (cur[at] as u32).abs_diff(avg) as u64;
        }
    }
    s
}

/// `Σ |cur - ((p + f + 1) >> 1)|` over the same step-8 grid.
#[inline]
pub fn sad_bi_step8(cur: &[u8], p: &[u8], f: &[u8], stride: usize, nx: usize, ny: usize) -> u64 {
    if nx == 0 || ny == 0 {
        return 0;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let need = grid_span(stride, nx, ny);
        if wide() && cur.len() >= need && p.len() >= need && f.len() >= need {
            // SAFETY: AVX2 is present, and all three slices hold every lane of the grid.
            return unsafe {
                x86::sad_bi_step8(cur.as_ptr(), p.as_ptr(), f.as_ptr(), stride, nx, ny)
            };
        }
    }
    sad_bi_step8_scalar(cur, p, f, stride, nx, ny)
}

/// The 49 step-8 SADs of the shifts `dx, dy` in `{-12, -8, .., 12}`; owns the
/// packed planes so that a run of picture pairs allocates once.
#[derive(Default)]
pub struct Coarse7x7 {
    cur: Vec<u8>,
    rf: Vec<u8>,
}

impl Coarse7x7 {
    /// `out[7 * j + i]` = the sum at shift `(4i - 12, 4j - 12)` for the grid whose
    /// first sample is `(x0, y0)` in both `stride`-wide planes. Returns `false`
    /// (and leaves `out` alone) where the fast form cannot run; use [`sad_step8`].
    pub fn run(
        &mut self,
        cur: &[u8],
        rf: &[u8],
        stride: usize,
        x0: usize,
        y0: usize,
        nx: usize,
        ny: usize,
        out: &mut [u32; 49],
    ) -> bool {
        #[cfg(target_arch = "x86_64")]
        {
            // Sums stay in u32: 255 per sample.
            if !wide() || nx == 0 || ny == 0 || x0 < 12 || y0 < 12 || nx * ny > (1 << 24) {
                return false;
            }
            // The last reference row is `y0 + 8(ny - 1) + 12`; the packer reads whole
            // 8-byte lanes of `nx + 3` samples from `x0 - 12`.
            let last = (y0 + 8 * (ny - 1) + 12) * stride + x0 - 12 + (nx + 3) * 8;
            if rf.len() < last || cur.len() < (y0 + 8 * (ny - 1)) * stride + x0 + nx * 8 {
                return false;
            }
            // One packed row: `nx + 3` samples rounded up to whole vectors, plus one
            // vector of slack for the loads at sample offsets 1..=3.
            let row = (nx + 3).div_ceil(32) * 32 + 32;
            let rows = 2 * (ny - 1) + 7;
            self.cur.resize(ny * row, 0);
            self.rf.resize(rows * 2 * row, 0);
            for r in 0..ny {
                let src = &cur[(y0 + 8 * r) * stride + x0..];
                pack8(src, nx, &mut self.cur[r * row..][..row]);
            }
            for r in 0..rows {
                let src = &rf[(y0 + 4 * r - 12) * stride + x0 - 12..];
                let (a, b) = self.rf[r * 2 * row..][..2 * row].split_at_mut(row);
                pack8(src, nx + 3, a); // shifts -12, -4, 4, 12
                pack8(&src[4..], nx + 2, b); // shifts -8, 0, 8
            }
            // SAFETY: AVX2 is present; `cur` holds `ny` and `rf` holds
            // `2(ny - 1) + 7` pairs of rows of `row` bytes, where `row` covers the
            // `nx.div_ceil(32)` vectors of a row at sample offsets 0..=3.
            unsafe { x86::coarse_7x7(self.cur.as_ptr(), self.rf.as_ptr(), row, nx, ny, out) };
            true
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let _ = (cur, rf, stride, x0, y0, nx, ny, out, &self.cur, &self.rf);
            false
        }
    }
}

/// `dst[i] = src[8 * i]` for `i < n`; bytes of `dst` past `n` are unspecified.
#[cfg(target_arch = "x86_64")]
fn pack8(src: &[u8], n: usize, dst: &mut [u8]) {
    let mut i = 0;
    // A whole vector while the source holds its 256 bytes, even past `n`.
    while i < n && src.len() >= (i + 32) * 8 && dst.len() >= i + 32 {
        // SAFETY: the 256 source bytes and 32 destination bytes were checked above;
        // the only caller runs behind the AVX2 test.
        unsafe { x86::pack8x32(src.as_ptr().add(i * 8), dst.as_mut_ptr().add(i)) };
        i += 32;
    }
    while i < n {
        dst[i] = src[i * 8];
        i += 1;
    }
}

/// Scalar twin and oracle of [`sum_sq_sub2_16x16`].
pub fn sum_sq_sub2_16x16_scalar(a: &[u8], stride: usize) -> (u32, u32) {
    let (mut s, mut q) = (0u32, 0u32);
    for r in (0..16).step_by(2) {
        for c in (0..16).step_by(2) {
            let v = a[r * stride + c] as u32;
            s += v;
            q += v * v;
        }
    }
    (s, q)
}

/// `(sum, sum of squares)` of the 64 even-row, even-column samples of a 16x16 block.
#[inline]
pub fn sum_sq_sub2_16x16(a: &[u8], stride: usize) -> (u32, u32) {
    #[cfg(target_arch = "x86_64")]
    {
        assert!(a.len() >= 14 * stride + 16);
        // SAFETY: rows 0, 2, .., 14 hold 16 bytes each; SSE2 is the x86-64 baseline.
        return unsafe { x86::sum_sq_sub2(a.as_ptr(), stride) };
    }
    #[allow(unreachable_code)]
    sum_sq_sub2_16x16_scalar(a, stride)
}

/// Scalar twin and oracle of [`count_runs`].
pub fn count_runs_scalar(row: &[u8]) -> u64 {
    if row.is_empty() {
        return 0;
    }
    1 + row.windows(2).filter(|p| p[0] != p[1]).count() as u64
}

/// Number of runs of equal bytes in `row` (0 when empty).
#[inline]
pub fn count_runs(row: &[u8]) -> u64 {
    #[cfg(target_arch = "x86_64")]
    if wide() && row.len() > 32 {
        // SAFETY: AVX2 is present and the row holds more than one vector.
        return unsafe { x86::count_runs(row) };
    }
    count_runs_scalar(row)
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use core::arch::x86_64::*;

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn ld(p: *const u8) -> __m256i {
        _mm256_loadu_si256(p as *const __m256i)
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn hsum64(v: __m256i) -> u64 {
        let s = _mm_add_epi64(_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v));
        // byte differences of one frame
        _mm_cvtsi128_si64(s).wrapping_add(_mm_cvtsi128_si64(_mm_unpackhi_epi64(s, s))) as u64
    }

    /// The last `n < 4` lanes at `p`, the rest zero.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn ld_tail(p: *const u8, n: usize) -> __m256i {
        let q = |i: usize| (p.add(i * 8) as *const i64).read_unaligned();
        _mm256_setr_epi64x(
            q(0),
            if n > 1 { q(1) } else { 0 },
            if n > 2 { q(2) } else { 0 },
            0,
        )
    }

    /// # Safety
    /// AVX2; `cur` and `rf` hold `(ny - 1) * 8 * stride + 8 * nx` bytes; `nx, ny > 0`.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn sad_step8(
        cur: *const u8,
        rf: *const u8,
        stride: usize,
        nx: usize,
        ny: usize,
        bound: u64,
    ) -> u64 {
        let m = _mm256_set1_epi64x(0xff);
        let one = |a: __m256i, b: __m256i| {
            _mm256_sad_epu8(_mm256_and_si256(a, m), _mm256_and_si256(b, m))
        };
        let (n16, n4, tail) = (nx / 16, nx % 16 / 4, nx % 4);
        let mut s = 0u64;
        for r in 0..ny {
            let (mut a, mut b) = (crate::rows::at(cur, r << 3, stride), crate::rows::at(rf, r << 3, stride));
            let mut acc = _mm256_setzero_si256();
            for _ in 0..n16 {
                let t0 = one(ld(a), ld(b));
                let t1 = one(ld(a.add(32)), ld(b.add(32)));
                let t2 = one(ld(a.add(64)), ld(b.add(64)));
                let t3 = one(ld(a.add(96)), ld(b.add(96)));
                acc = _mm256_add_epi64(acc, t0);
                acc = _mm256_add_epi64(acc, t1);
                acc = _mm256_add_epi64(acc, t2);
                acc = _mm256_add_epi64(acc, t3);
                (a, b) = (a.wrapping_add(128), b.wrapping_add(128));
            }
            for _ in 0..n4 {
                acc = _mm256_add_epi64(acc, one(ld(a), ld(b)));
                (a, b) = (a.wrapping_add(32), b.wrapping_add(32));
            }
            if tail != 0 {
                acc = _mm256_add_epi64(acc, one(ld_tail(a, tail), ld_tail(b, tail)));
            }
            s = s.wrapping_add(hsum64(acc));
            if s >= bound {
                return u64::MAX;
            }
        }
        s
    }

    /// # Safety
    /// As [`sad_step8`], for all three planes.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn sad_bi_step8(
        cur: *const u8,
        p: *const u8,
        f: *const u8,
        stride: usize,
        nx: usize,
        ny: usize,
    ) -> u64 {
        let m = _mm256_set1_epi64x(0xff);
        // `pavgb` is `(p + f + 1) >> 1` on every byte; only the masked one is used.
        let one = |a: __m256i, b: __m256i, c: __m256i| {
            _mm256_sad_epu8(_mm256_and_si256(a, m), _mm256_and_si256(_mm256_avg_epu8(b, c), m))
        };
        let (n4, tail) = (nx / 4, nx % 4);
        let mut acc = _mm256_setzero_si256();
        for r in 0..ny {
            let o = crate::rows::off(r << 3, stride);
            for c in 0..n4 {
                let at = o.wrapping_add(c << 5); // inside the plane
                acc = _mm256_add_epi64(acc, one(ld(cur.add(at)), ld(p.add(at)), ld(f.add(at))));
            }
            if tail != 0 {
                let at = o.wrapping_add(n4 << 5);
                let t = one(
                    ld_tail(cur.add(at), tail),
                    ld_tail(p.add(at), tail),
                    ld_tail(f.add(at), tail),
                );
                acc = _mm256_add_epi64(acc, t);
            }
        }
        hsum64(acc)
    }

    /// Adds the four 8-byte groups of `even`/`odd` (u16 lanes: shifts 0,2,4,6 and
    /// 1,3,5,7) into the u32 totals.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn fold(tot: __m256i, even: __m256i, odd: __m256i) -> __m256i {
        // Interleave to shifts 0..7 per group pair, then widen by unpacking with zero.
        let z = _mm256_setzero_si256();
        let lo = _mm256_unpacklo_epi16(even, odd); // group 0 | group 2, shifts 0..7
        let hi = _mm256_unpackhi_epi16(even, odd); // group 1 | group 3
        let a = _mm256_add_epi32(_mm256_unpacklo_epi16(lo, z), _mm256_unpacklo_epi16(hi, z));
        let b = _mm256_add_epi32(_mm256_unpackhi_epi16(lo, z), _mm256_unpackhi_epi16(hi, z));
        // a: shifts 0..3 in both 128-bit halves; b: shifts 4..7.
        let s = _mm256_add_epi32(
            _mm256_permute2x128_si256::<0x20>(a, b),
            _mm256_permute2x128_si256::<0x31>(a, b),
        );
        _mm256_add_epi32(tot, s)
    }

    /// # Safety
    /// As [`sad_step8`].
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn sad_step8_x8(
        cur: *const u8,
        rf: *const u8,
        stride: usize,
        nx: usize,
        ny: usize,
        out: &mut [u32; 8],
    ) {
        // Copy each lane's sample over its whole lane.
        let rep = _mm256_setr_epi8(
            0, 0, 0, 0, 0, 0, 0, 0, 8, 8, 8, 8, 8, 8, 8, 8, 0, 0, 0, 0, 0, 0, 0, 0, 8, 8, 8, 8, 8,
            8, 8, 8,
        );
        let low = _mm256_set1_epi16(0xff);
        let (n4, tail) = (nx / 4, nx % 4);
        let z = _mm256_setzero_si256();
        let (mut tot, mut even, mut odd) = (z, z, z);
        // A u16 lane takes one byte per vector: 257 of them fit.
        const ROOM: usize = 256;
        let mut room = ROOM;
        for r in 0..ny {
            let (a, b) = (crate::rows::at(cur, r << 3, stride), crate::rows::at(rf, r << 3, stride));
            let mut c = 0;
            while c < n4 {
                if room == 0 {
                    tot = fold(tot, even, odd);
                    (even, odd, room) = (z, z, ROOM);
                }
                let end = n4.min(c.wrapping_add(room)); // `room` <= 256
                room = room.wrapping_sub(end.wrapping_sub(c)); // c <= end <= c + room
                while c < end {
                    let v = _mm256_shuffle_epi8(ld(a.add(c << 5)), rep);
                    let w = ld(b.add(c << 5));
                    let d = _mm256_sub_epi8(_mm256_max_epu8(v, w), _mm256_min_epu8(v, w));
                    even = _mm256_add_epi16(even, _mm256_and_si256(d, low));
                    odd = _mm256_add_epi16(odd, _mm256_srli_epi16::<8>(d));
                    c = c.wrapping_add(1);
                }
            }
            if tail != 0 {
                if room == 0 {
                    tot = fold(tot, even, odd);
                    (even, odd, room) = (z, z, ROOM);
                }
                room -= 1;
                let v = _mm256_shuffle_epi8(ld_tail(a.add(n4 * 32), tail), rep);
                let w = ld_tail(b.add(n4 * 32), tail);
                let d = _mm256_sub_epi8(_mm256_max_epu8(v, w), _mm256_min_epu8(v, w));
                even = _mm256_add_epi16(even, _mm256_and_si256(d, low));
                odd = _mm256_add_epi16(odd, _mm256_srli_epi16::<8>(d));
            }
        }
        tot = fold(tot, even, odd);
        _mm256_storeu_si256(out.as_mut_ptr() as *mut __m256i, tot);
    }

    /// `dst[i] = src[8 * i]`, `i < 32`.
    ///
    /// # Safety
    /// AVX2; 256 readable bytes at `src`, 32 writable at `dst`.
    #[inline]
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn pack8x32(src: *const u8, dst: *mut u8) {
        let m = _mm256_set1_epi64x(0xff);
        let v = |i: usize| _mm256_and_si256(ld(src.add(i * 32)), m);
        let p = |a, b| _mm256_packus_epi32(a, b);
        let (a, b) = (p(v(0), v(1)), p(v(2), v(3)));
        let (c, d) = (p(v(4), v(5)), p(v(6), v(7)));
        // Each 128-bit half now holds two samples of every source vector, in order:
        // half 0 has samples 0,1 4,5 8,9 .. and half 1 has 2,3 6,7 10,11 ..
        let q = _mm256_packus_epi16(_mm256_packus_epi32(a, b), _mm256_packus_epi32(c, d));
        let q = _mm256_permute4x64_epi64::<0b11_01_10_00>(q);
        let zip = _mm256_setr_epi8(
            0, 1, 8, 9, 2, 3, 10, 11, 4, 5, 12, 13, 6, 7, 14, 15, 0, 1, 8, 9, 2, 3, 10, 11, 4, 5,
            12, 13, 6, 7, 14, 15,
        );
        _mm256_storeu_si256(dst as *mut __m256i, _mm256_shuffle_epi8(q, zip));
    }

    /// The 49 sums from the packed planes: `cur` is `ny` rows; `rf` is
    /// `2(ny - 1) + 7` rows of a phase-A (shifts -12, -4, 4, 12) and a phase-B
    /// (-8, 0, 8) half, `row` bytes each.
    ///
    /// # Safety
    /// AVX2; the planes hold those rows, and `row >= nx.div_ceil(32) * 32 + 3`.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn coarse_7x7(
        cur: *const u8,
        rf: *const u8,
        row: usize,
        nx: usize,
        ny: usize,
        out: &mut [u32; 49],
    ) {
        let full = nx / 32;
        let tail = nx % 32;
        // First `tail` bytes set.
        let idx = _mm256_setr_epi8(
            0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
            24, 25, 26, 27, 28, 29, 30, 31,
        );
        let keep = _mm256_cmpgt_epi8(_mm256_set1_epi8(tail as i8), idx);
        for j in 0..7 {
            let mut acc = [_mm256_setzero_si256(); 7];
            for r in 0..ny {
                let c = crate::rows::at(cur, r, row);
                let a = crate::rows::at(rf, (r << 1).wrapping_add(j) << 1, row);
                let b = a.add(row);
                for k in 0..full {
                    let v = ld(c.add(k * 32));
                    let (a, b) = (a.add(k * 32), b.add(k * 32));
                    acc[0] = _mm256_add_epi64(acc[0], _mm256_sad_epu8(v, ld(a)));
                    acc[1] = _mm256_add_epi64(acc[1], _mm256_sad_epu8(v, ld(b)));
                    acc[2] = _mm256_add_epi64(acc[2], _mm256_sad_epu8(v, ld(a.add(1))));
                    acc[3] = _mm256_add_epi64(acc[3], _mm256_sad_epu8(v, ld(b.add(1))));
                    acc[4] = _mm256_add_epi64(acc[4], _mm256_sad_epu8(v, ld(a.add(2))));
                    acc[5] = _mm256_add_epi64(acc[5], _mm256_sad_epu8(v, ld(b.add(2))));
                    acc[6] = _mm256_add_epi64(acc[6], _mm256_sad_epu8(v, ld(a.add(3))));
                }
                if tail != 0 {
                    let v = _mm256_and_si256(ld(c.add(full * 32)), keep);
                    let (a, b) = (a.add(full * 32), b.add(full * 32));
                    let ps = [a, b, a.add(1), b.add(1), a.add(2), b.add(2), a.add(3)];
                    for (acc, p) in acc.iter_mut().zip(ps) {
                        let w = _mm256_and_si256(ld(p), keep);
                        *acc = _mm256_add_epi64(*acc, _mm256_sad_epu8(v, w));
                    }
                }
            }
            for (i, &v) in acc.iter().enumerate() {
                out[7 * j + i] = hsum64(v) as u32;
            }
        }
    }

    /// # Safety
    /// 16 readable bytes at each of rows 0, 2, .., 14.
    #[inline]
    pub(super) unsafe fn sum_sq_sub2(a: *const u8, stride: usize) -> (u32, u32) {
        let low = _mm_set1_epi16(0xff);
        let (mut s, mut q) = (_mm_setzero_si128(), _mm_setzero_si128());
        for r in 0..8 {
            let v = _mm_and_si128(_mm_loadu_si128(crate::rows::at(a, 2 * r, stride) as *const __m128i), low);
            // 8 rows of 255 per lane, and two squares per i32 lane: no overflow.
            s = _mm_add_epi16(s, v);
            q = _mm_add_epi32(q, _mm_madd_epi16(v, v));
        }
        let s = _mm_madd_epi16(s, _mm_set1_epi16(1));
        // Sum and squares fold together: (s0+s1, s2+s3) | (q0+q1, q2+q3).
        let t = _mm_add_epi32(_mm_unpacklo_epi32(s, q), _mm_unpackhi_epi32(s, q));
        let t = _mm_add_epi32(t, _mm_unpackhi_epi64(t, t));
        let both = _mm_cvtsi128_si64(t) as u64;
        (both as u32, (both >> 32) as u32)
    }

    /// # Safety
    /// AVX2; `row.len() > 32`.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn count_runs(row: &[u8]) -> u64 {
        let p = row.as_ptr();
        let pairs = row.len() - 1; // (i, i + 1)
        let mut same = _mm256_setzero_si256();
        let mut i = 0;
        while i + 32 <= pairs {
            // Up to 255 vectors: a byte lane counts equal pairs without wrapping.
            let end = pairs.min(i + 32 * 255);
            let mut n = _mm256_setzero_si256();
            while i + 32 <= end {
                n = _mm256_sub_epi8(n, _mm256_cmpeq_epi8(ld(p.add(i)), ld(p.add(i + 1))));
                i += 32;
            }
            same = _mm256_add_epi64(same, _mm256_sad_epu8(n, _mm256_setzero_si256()));
        }
        let mut eq = hsum64(same);
        while i < pairs {
            eq += (*p.add(i) == *p.add(i + 1)) as u64;
            i += 1;
        }
        1 + pairs as u64 - eq
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(s: &mut u32) -> u32 {
        *s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        *s >> 8
    }

    /// Random planes, flat ones and full-range edges, at widths on both sides of
    /// every vector and tail size.
    fn planes(s: &mut u32, len: usize, round: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let mut one = |k: usize| -> Vec<u8> {
            (0..len)
                .map(|_| match (round + k) % 4 {
                    0 | 1 => lcg(s) as u8,
                    2 => 255 * (k as u8 & 1),
                    _ => 255 * (lcg(s) & 1) as u8,
                })
                .collect()
        };
        (one(0), one(1), one(2))
    }

    #[test]
    fn step8_forms_match_scalar() {
        let mut s = 5u32;
        for round in 0..crate::test_rounds(400) {
            let nx = 1 + (lcg(&mut s) % 80) as usize;
            let ny = 1 + (lcg(&mut s) % 9) as usize;
            let stride = nx * 8 + (lcg(&mut s) % 40) as usize;
            let len = (ny - 1) * 8 * stride + nx * 8 + (lcg(&mut s) % 3) as usize;
            let (a, b, c) = planes(&mut s, len, round);
            let full = sad_step8_scalar(&a, &b, stride, nx, ny, u64::MAX);
            for bound in [u64::MAX, full + 1, full, full / 2 + 1, 1] {
                assert_eq!(
                    sad_step8(&a, &b, stride, nx, ny, bound),
                    sad_step8_scalar(&a, &b, stride, nx, ny, bound),
                    "nx={nx} ny={ny} bound={bound}"
                );
            }
            assert_eq!(
                sad_bi_step8(&a, &b, &c, stride, nx, ny),
                sad_bi_step8_scalar(&a, &b, &c, stride, nx, ny)
            );
            let mut got = [7u32; 8];
            sad_step8_x8(&a, &b, stride, nx, ny, &mut got);
            for (k, g) in got.iter().enumerate() {
                let want = sad_step8_scalar(&a, &b[k..], stride, nx, ny, u64::MAX);
                assert_eq!(*g as u64, want, "shift {k} nx={nx} ny={ny}");
            }
        }
    }

    /// Every u16 lane of the eight-shift form at its maximum, over enough vectors to
    /// pass the fold point several times.
    #[test]
    fn step8_x8_does_not_wrap() {
        let (nx, ny) = (4 * 300 + 3, 3);
        let stride = nx * 8;
        let a = vec![255u8; ny * 8 * stride];
        let b = vec![0u8; ny * 8 * stride];
        let mut got = [0u32; 8];
        sad_step8_x8(&a, &b, stride, nx, ny, &mut got);
        assert_eq!(got, [(nx * ny * 255) as u32; 8]);
    }

    #[test]
    fn coarse_grid_matches_scalar() {
        let mut s = 9u32;
        let mut c = Coarse7x7::default();
        for round in 0..crate::test_rounds(120) {
            let (w, h) = (
                48 + (lcg(&mut s) % 700) as usize,
                48 + (lcg(&mut s) % 60) as usize,
            );
            let nx = (16..w - 16).step_by(8).count();
            let ny = (16..h - 16).step_by(8).count();
            let (a, b, _) = planes(&mut s, w * h, round);
            let mut out = [1u32; 49];
            if !c.run(&a, &b, w, 16, 16, nx, ny, &mut out) {
                assert!(!wide(), "declined with AVX2 at {w}x{h}");
                continue;
            }
            for j in 0..7 {
                for i in 0..7 {
                    let r = &b[(4 + 4 * j) * w + 4 + 4 * i..];
                    let want = sad_step8_scalar(&a[16 * w + 16..], r, w, nx, ny, u64::MAX);
                    assert_eq!(out[7 * j + i] as u64, want, "{w}x{h} ({i},{j})");
                }
            }
        }
        // A grid that would leave the reference is declined, not read.
        let p = vec![0u8; 64 * 40];
        assert!(!c.run(&p, &p, 64, 16, 16, 4, 3, &mut [0; 49]));
        assert!(!c.run(&p, &p, 64, 8, 16, 4, 1, &mut [0; 49]));
    }

    #[test]
    fn frame_statistics_match_scalar() {
        let mut s = 21u32;
        for round in 0..crate::test_rounds(300) {
            let stride = 16 + (lcg(&mut s) % 30) as usize;
            let (a, _, _) = planes(&mut s, 14 * stride + 16, round);
            assert_eq!(sum_sq_sub2_16x16(&a, stride), sum_sq_sub2_16x16_scalar(&a, stride));
            let n = (lcg(&mut s) % 300) as usize;
            let row: Vec<u8> = (0..n).map(|_| (lcg(&mut s) % 3) as u8).collect();
            assert_eq!(count_runs(&row), count_runs_scalar(&row), "n={n}");
        }
        for n in [32 * 255 + 1, 32 * 256 + 5, 20000] {
            assert_eq!(count_runs(&vec![9u8; n]), 1, "one run of {n}");
        }
    }
}
