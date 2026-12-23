//! Exact pruning of a full-pel SATD grid: a lower bound for every point, sixteen
//! points a vector, so that the real kernel runs only where a point can still win.
//!
//! Four of the sixteen Hadamard coefficients of a 4x4 block depend only on the sums
//! of its four 2x2 cells. With `a b / c d` the cell sums of the difference block,
//! they are `a+b+c+d`, `a-b+c-d`, `a+b-c-d` and `a-b-c+d`, and their magnitudes add
//! up to `2 max(|a+c|, |b+d|) + 2 max(|a-c|, |b-d|)`. Dropping the other twelve
//! terms of `sum |H d|` leaves a lower bound, and it is a tight one: the four are the
//! lowest frequencies. On a grid of step 2 every point's cells lie on ONE lattice of
//! 2x2 sums, so the window is summed once and a point costs four subtractions a block.

use crate::satd_sad::SatdGrid;
use core::mem::MaybeUninit;

/// Points per axis the table holds.
const N: usize = 32;

/// Lower bounds of a [`SatdGrid`]'s points, in the units of [`SatdGrid::at`].
pub struct GridBounds {
    /// Row `j` is `lb[j]`. INVARIANT: rows `0..n` are initialised, all 32 lanes.
    /// One `MaybeUninit`, not an array of them: the repeat expression was a `memset`.
    lb: MaybeUninit<[[u16; N]; N]>,
    n: usize,
    min: (usize, usize),
}

impl GridBounds {
    /// An empty table for `grid`, to be filled by [`SatdGrid::bounds`].
    #[inline]
    pub fn new(grid: &SatdGrid) -> Self {
        // `min` holds a run-time value on purpose: a wholly constant initialiser made
        // the compiler write the 2 KiB it was told to leave alone.
        GridBounds { lb: MaybeUninit::uninit(), n: 0, min: (grid.n, grid.n) }
    }

    #[inline]
    fn row(&self, j: usize) -> &[u16; N] {
        assert!(j < self.n && self.n <= N);
        // SAFETY: row `j < n <= N` lies inside the table and is initialised (the field's
        // invariant).
        unsafe { &*(self.lb.as_ptr() as *const [u16; N]).add(j) }
    }

    /// `(i, j)` of a point with the smallest bound.
    #[inline]
    pub fn argmin(&self) -> (usize, usize) {
        self.min
    }

    /// The bound of point `(i, j)`.
    pub fn get(&self, i: usize, j: usize) -> u16 {
        assert!(i < self.n);
        self.row(j)[i]
    }

    /// Bit `i` set for every point `i` of row `j` whose bound is at most `limit`: a
    /// point without its bit has a value above `limit`.
    #[inline]
    pub fn row_mask(&self, j: usize, limit: u16) -> u32 {
        let row = self.row(j);
        let keep = u32::MAX >> ((N - self.n) & 31);
        #[cfg(target_arch = "x86_64")]
        if cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 is present; `row` is 64 bytes, exactly the two vectors read.
            return unsafe { x86::row_mask(row, limit) } & keep;
        }
        row.iter().enumerate().fold(0, |m, (i, &v)| m | ((v <= limit) as u32) << i) & keep
    }
}

impl SatdGrid<'_> {
    /// Fill `out` with this grid's lower bounds. `false` (and `out` meaningless) for a
    /// step other than 2, for more than 32 points an axis, or where the vector reads
    /// would leave the reference plane; the caller then evaluates every point.
    #[inline]
    pub fn bounds(&self, out: &mut GridBounds) -> bool {
        #[cfg(target_arch = "x86_64")]
        {
            // Cells of the window: two rows and two columns of samples each.
            let (rows, cols) = (self.n + self.h / 2 - 1, self.n + self.w / 2 - 1);
            let last = (self.y0 + 2 * rows - 1) * self.rs + self.x0 + 2 * cols.next_multiple_of(16);
            if self.step != 2 || self.n > N || self.rf.len() < last {
                return false;
            }
            // SAFETY: `SatdGrid::new` proved AVX2, the source block inside `src` and the
            // window inside `rf`; the whole-vector reads past the window's right edge
            // end at `last`, inside `rf`. `rows <= 39` and `cols <= 39` (n <= 32, block
            // sides <= 16) fit the kernel's tables. The kernel initialises rows `0..n`
            // of the table, which is what setting `n` afterwards claims.
            unsafe {
                let rf = self.rf.as_ptr().add(self.offset(0, 0));
                out.min = x86::bounds(
                    self.src.as_ptr(), self.ss, rf, self.rs, self.n, self.w, self.h,
                    out.lb.as_mut_ptr() as *mut u16,
                );
            }
            out.n = self.n;
            true
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let _ = out;
            false
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::N;
    use core::arch::x86_64::*;
    use core::mem::MaybeUninit;

    /// Lanes of a cell row: 32 points, up to 7 cells of block, whole vectors.
    const L: usize = 48;
    const R: usize = 40;

    /// Filled and read through pointers only.
    #[repr(align(32))]
    struct Cells(#[allow(dead_code)] [[i16; L]; R]);

    #[target_feature(enable = "avx2")]
    pub unsafe fn row_mask(row: &[u16; N], limit: u16) -> u32 {
        let t = _mm256_set1_epi16(limit as i16);
        let v0 = _mm256_loadu_si256(row.as_ptr() as *const __m256i);
        let v1 = _mm256_loadu_si256(row.as_ptr().add(16) as *const __m256i);
        let m0 = _mm256_cmpeq_epi16(_mm256_min_epu16(v0, t), v0);
        let m1 = _mm256_cmpeq_epi16(_mm256_min_epu16(v1, t), v1);
        let m = _mm256_permute4x64_epi64::<0b11_01_10_00>(_mm256_packs_epi16(m0, m1));
        _mm256_movemask_epi8(m) as u32
    }

    /// Column pairs of two sample rows: `(sum of the 2x2 cells)` of 32 samples.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn cells(p: *const u8, stride: usize) -> __m256i {
        let one = _mm256_set1_epi8(1);
        let a = _mm256_maddubs_epi16(_mm256_loadu_si256(p as *const __m256i), one);
        let b = _mm256_maddubs_epi16(_mm256_loadu_si256(p.add(stride) as *const __m256i), one);
        _mm256_add_epi16(a, b)
    }

    /// Bounds of `n * n` points at step 2 from `rf`; returns a smallest one's `(i, j)`.
    ///
    /// # Safety
    /// AVX2; `n <= 32`, `w, h` in {8, 16}; `src` valid for `h` rows of `w` bytes; `rf`
    /// for `2 (n + h/2 - 1)` rows of `2 (n + w/2 - 1)` bytes rounded up to 32; `lb` for
    /// `N * N` entries, of which the first `n` rows are written whole.
    #[target_feature(enable = "avx2")]
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn bounds(
        src: *const u8,
        ss: usize,
        rf: *const u8,
        rs: usize,
        n: usize,
        w: usize,
        h: usize,
        lb: *mut u16,
    ) -> (usize, usize) {
        // Sum and difference of vertically adjacent cells, one row per cell row. Lanes
        // past the window are written as zeros: the last vector of a row of points may
        // read them, for points that do not exist.
        let (mut sum, mut dif) = (MaybeUninit::<Cells>::uninit(), MaybeUninit::<Cells>::uninit());
        let (sum, dif) = (sum.as_mut_ptr() as *mut i16, dif.as_mut_ptr() as *mut i16);
        let (rows, vecs) = (n + h / 2 - 1, (n + w / 2 - 1).div_ceil(16));
        for v in vecs..L / 16 {
            for r in 0..rows - 1 {
                let z = _mm256_setzero_si256();
                _mm256_store_si256(crate::rows::at(sum, r, L).add(16 * v) as *mut __m256i, z);
                _mm256_store_si256(crate::rows::at(dif, r, L).add(16 * v) as *mut __m256i, z);
            }
        }
        for v in 0..vecs {
            let p = rf.add(32 * v);
            let mut above = cells(p, rs);
            for r in 1..rows {
                let below = cells(crate::rows::at(p, r << 1, rs), rs);
                let s = crate::rows::at(sum, r - 1, L).add(16 * v) as *mut __m256i;
                let d = crate::rows::at(dif, r - 1, L).add(16 * v) as *mut __m256i;
                _mm256_store_si256(s, _mm256_add_epi16(above, below));
                _mm256_store_si256(d, _mm256_sub_epi16(above, below));
                above = below;
            }
        }
        let wide = if n > 16 { 2 } else { 1 };
        for j in 0..n {
            for v in 0..2 {
                let o = crate::rows::at(lb, j, N).add(16 * v) as *mut __m256i;
                _mm256_storeu_si256(o, _mm256_setzero_si256());
            }
        }
        let mut buf = [0u8; 64];
        for by in 0..h / 4 {
            // The source's own cells for this row of blocks.
            for r in 0..4 {
                core::ptr::copy_nonoverlapping(crate::rows::at(src, 4 * by + r, ss), buf.as_mut_ptr().add(16 * r), w);
            }
            let cell = |r: usize, c: usize| {
                let k = 32 * r + 2 * c;
                buf[k] as i16 + buf[k + 1] as i16 + buf[k + 16] as i16 + buf[k + 17] as i16
            };
            for bx in 0..w / 4 {
                let (a, b) = (cell(0, 2 * bx), cell(0, 2 * bx + 1));
                let (c, d) = (cell(1, 2 * bx), cell(1, 2 * bx + 1));
                let (s0, s1) = (_mm256_set1_epi16(a + c), _mm256_set1_epi16(b + d));
                let (d0, d1) = (_mm256_set1_epi16(a - c), _mm256_set1_epi16(b - d));
                for j in 0..n {
                    let row = j.wrapping_add(by << 1); // below `rows`, 40 at most
                    let ps = crate::rows::at(sum, row, L).add(2 * bx);
                    let pd = crate::rows::at(dif, row, L).add(2 * bx);
                    let out = crate::rows::at(lb, j, N);
                    for v in 0..wide {
                        let far = |s: __m256i, p: *const i16| {
                            _mm256_abs_epi16(_mm256_sub_epi16(
                                s,
                                _mm256_loadu_si256(p.add(16 * v) as *const __m256i),
                            ))
                        };
                        let x = _mm256_max_epi16(far(s0, ps), far(s1, ps.add(1)));
                        let y = _mm256_max_epi16(far(d0, pd), far(d1, pd.add(1)));
                        let o = out.add(16 * v) as *mut __m256i;
                        // Saturating: 65,535 is still a lower bound.
                        let t = _mm256_adds_epu16(_mm256_loadu_si256(o), _mm256_add_epi16(x, y));
                        _mm256_storeu_si256(o, t);
                    }
                }
            }
        }
        // The smallest bound, then the first row that holds it.
        let full = _mm256_set1_epi16(-1);
        let idx = _mm256_setr_epi16(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
        let tail = _mm256_cmpgt_epi16(_mm256_set1_epi16((n - 16 * (wide - 1)) as i16), idx);
        let tail = _mm256_xor_si256(tail, full); // lanes past the last point
        let mut m = full;
        for j in 0..n {
            let p = crate::rows::at(lb, j, N) as *const __m256i;
            if wide == 2 {
                m = _mm256_min_epu16(m, _mm256_loadu_si256(p));
            }
            let last = _mm256_or_si256(_mm256_loadu_si256(p.add(wide - 1)), tail);
            m = _mm256_min_epu16(m, last);
        }
        let m = _mm_min_epu16(_mm256_castsi256_si128(m), _mm256_extracti128_si256::<1>(m));
        let least = _mm_cvtsi128_si32(_mm_minpos_epu16(m)) as u16;
        let keep = u32::MAX >> (N - n);
        for j in 0..n {
            let row = &*(crate::rows::at(lb, j, N) as *const [u16; N]);
            let hit = row_mask(row, least) & keep;
            if hit != 0 {
                return (hit.trailing_zeros() as usize, j);
            }
        }
        (0, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every bound is at most the point's value, the masks are what the bounds say,
    /// and `argmin` is a minimum -- over shapes, sizes and contents including the
    /// largest differences.
    #[test]
    fn bounds_never_exceed_the_grid_values() {
        let mut s = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 24) as u8
        };
        let (rs, ss) = (128usize, 40usize);
        let mut ran = 0;
        // Seven rounds under Miri meet every shape and every grid size.
        for k in (0..240usize).step_by(if cfg!(miri) { 37 } else { 1 }) {
            let (w, h) = [(16, 16), (16, 8), (8, 16), (8, 8)][k % 4];
            let n = [17, 16, 1, 32, 9][k % 5];
            let flat = k % 3;
            let mut px = |x: usize| match flat {
                0 => next(),
                1 => 255 * (next() & 1),
                _ => (x as u8 & 0x3f) + (next() & 3),
            };
            let rf: Vec<u8> = (0..rs * 96).map(|i| px(i % rs)).collect();
            let src: Vec<u8> = (0..15 * ss + 16).map(|i| px(i % ss)).collect();
            let mut tr = crate::SatdSource::new(w, h);
            tr.load(&src, ss);
            let g = match SatdGrid::new(&tr, &src, ss, &rf, rs, w, h, 3, 5, n, 2) {
                Some(g) => g,
                None => return,
            };
            let mut b = GridBounds::new(&g);
            if !g.bounds(&mut b) {
                continue;
            }
            ran += 1;
            let mut row = [0i32; 32];
            let mut least = u16::MAX;
            for j in 0..n {
                g.row(j, &mut row[..n]);
                for i in 0..n {
                    assert_eq!(g.at(i, j), row[i]);
                    let four = [(i, j), (0, j), (n - 1, n / 2), (i / 2, j / 2)];
                    if let Some(v) = g.twice_at4(four) {
                        assert_eq!(v, four.map(|(i, j)| 2 * g.at(i, j) as u32), "{k}");
                    }
                    assert!(b.get(i, j) as i32 <= row[i], "{k}: {i},{j}");
                    least = least.min(b.get(i, j));
                }
                for limit in [0, b.get(n / 2, j), b.get(0, j).saturating_sub(1), u16::MAX] {
                    let want = (0..n).fold(0u32, |m, i| m | ((b.get(i, j) <= limit) as u32) << i);
                    assert_eq!(b.row_mask(j, limit), want);
                }
            }
            let (i, j) = b.argmin();
            assert_eq!(b.get(i, j), least);
        }
        assert!(ran > if cfg!(miri) { 4 } else { 200 }, "{ran}");
    }
}
