//! Deblocking boundary strengths (spec 8.7.2.1) for a whole ROW of macroblocks,
//! straight from the decoder's per-4x4-block grids.
//!
//! A strength asks two things of a pair of neighbouring blocks: does either carry
//! coefficients, and do they predict from different pictures or from vectors at least
//! one sample apart. The sixteen blocks of a macroblock against the sixteen to their
//! left and the sixteen above them are 32 such pairs, and the grids already hold them
//! in raster order, so one 32-byte register holds one answer per pair and no
//! per-macroblock record is needed.
//!
//! References are compared as small PICTURE numbers: `ids` turns a reference index of
//! either list into the number of the picture it names (0 = no picture), so the same
//! picture reached through the other list compares equal, as the spec wants.

/// The grids one macroblock row is derived from. Every grid covers the picture, `w4`
/// blocks to a row; `row` is the macroblock row.
pub struct BsRow<'a> {
    /// Coefficient count per block.
    pub nnz: &'a [u8],
    /// Per block: predicted from a reference picture.
    pub inter: &'a [bool],
    pub mv0: &'a [(i16, i16)],
    pub ref0: &'a [i8],
    /// List 1; both empty for a picture without it.
    pub mv1: &'a [(i16, i16)],
    pub ref1: &'a [i8],
    pub w4: usize,
    pub row: usize,
    /// `transform_size_8x8_flag` of this row's macroblocks.
    pub t8: &'a [bool],
    /// Per macroblock of this row: intra by its type (see `intra`).
    pub kind: &'a [u8],
    /// The `kind` value that means intra.
    pub intra: u8,
    /// Reference index to picture number, per list. 0 = no picture.
    pub ids: &'a [[u8; 16]; 2],
}

/// `[vertical edges, horizontal edges][edge][segment]`, edge 0 being the macroblock's own.
pub type Strengths = [[[u8; 4]; 4]; 2];

/// What a row leaves for the row below, one entry per macroblock: the coded flags of
/// its bottom four blocks, or [`INTRA_ABOVE`].
pub const INTRA_ABOVE: u32 = u32::MAX;

/// The strengths of an intra macroblock: 4 on its own edges, 3 inside, nothing at a
/// picture edge or on an edge the 8x8 transform does not have.
#[inline(always)]
fn intra_strengths(left: bool, top: bool, t8: bool) -> &'static Strengths {
    const fn one(left: bool, top: bool, t8: bool) -> Strengths {
        let odd = if t8 { [0; 4] } else { [3; 4] };
        [
            [if left { [4; 4] } else { [0; 4] }, odd, [3; 4], odd],
            [if top { [4; 4] } else { [0; 4] }, odd, [3; 4], odd],
        ]
    }
    static T: [[[Strengths; 2]; 2]; 2] = [
        [
            [one(false, false, false), one(false, false, true)],
            [one(false, true, false), one(false, true, true)],
        ],
        [
            [one(true, false, false), one(true, false, true)],
            [one(true, true, false), one(true, true, true)],
        ],
    ];
    &T[left as usize][top as usize][t8 as usize]
}

/// The grids are long enough for the row, and the per-macroblock inputs match.
#[inline(always)]
fn fits(g: &BsRow, n: usize) -> bool {
    let Some(end) = (g.row * 4 + 3).checked_mul(g.w4).and_then(|v| v.checked_add(n * 4)) else {
        return false;
    };
    let l1 = g.mv1.is_empty() && g.ref1.is_empty() || g.mv1.len() >= end && g.ref1.len() >= end;
    let grids = g.nnz.len() >= end && g.inter.len() >= end && g.mv0.len() >= end && g.ref0.len() >= end;
    n * 4 <= g.w4 && grids && l1 && g.t8.len() >= n && g.kind.len() >= n
}

/// Derives the strengths of macroblock row `g.row`, `above.len()` macroblocks wide, and
/// hands each to `out`. `above` carries state from one row to the next; row 0 resets it.
///
/// `false`: nothing was done, because this CPU lacks AVX2 or a grid is too short.
#[inline]
pub fn bs_row(g: &BsRow, above: &mut [u32], out: impl FnMut(usize, &Strengths)) -> bool {
    #[cfg(target_arch = "x86_64")]
    if (cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2")) && fits(g, above.len()) {
        // SAFETY: AVX2 is present and `fits` holds.
        unsafe {
            if g.mv1.is_empty() {
                x86::row::<false>(g, above, out)
            } else {
                x86::row::<true>(g, above, out)
            }
        }
        return true;
    }
    let _ = (g, above, out);
    false
}

/// Scalar form of [`bs_row`], written from the rule itself: the reference for the tests.
pub fn bs_row_scalar(g: &BsRow, above: &mut [u32], mut out: impl FnMut(usize, &Strengths)) -> bool {
    if !fits(g, above.len()) {
        return false;
    }
    let l1 = !g.mv1.is_empty();
    let id = |list: usize, r: i8| match usize::try_from(r) {
        Ok(r) if r < 16 => g.ids[list][r],
        _ => 0,
    };
    // One block: its two (picture, vector) slots.
    let slots = |i: usize| {
        let s1 = if l1 { (id(1, g.ref1[i]), g.mv1[i]) } else { (0, (0, 0)) };
        [(id(0, g.ref0[i]), g.mv0[i]), s1]
    };
    let near = |a: (u8, (i16, i16)), b: (u8, (i16, i16))| {
        let far = |p: i16, q: i16| (i32::from(p) - i32::from(q)).abs() >= 4;
        a.0 == b.0 && (a.0 == 0 || !far(a.1 .0, b.1 .0) && !far(a.1 .1, b.1 .1))
    };
    let moved = |i: usize, j: usize| {
        let (p, q) = (slots(i), slots(j));
        !(near(p[0], q[0]) && near(p[1], q[1]) || near(p[0], q[1]) && near(p[1], q[0]))
    };
    // Coded flags of one macroblock, a whole 8x8 sharing its flag under the 8x8 transform.
    let coded = |base: usize, t8: bool| {
        let one = |k: usize| g.nnz[base + (k >> 2) * g.w4 + (k & 3)] != 0;
        core::array::from_fn::<bool, 16, _>(|k| {
            let k8 = k & 0b1010;
            if t8 { one(k8) | one(k8 + 1) | one(k8 + 4) | one(k8 + 5) } else { one(k) }
        })
    };
    if g.row == 0 {
        above.fill(0);
    }
    let mut left: Option<[bool; 16]> = None;
    for x in 0..above.len() {
        let base = g.row * 4 * g.w4 + x * 4;
        let t8 = g.t8[x];
        let up = core::mem::replace(&mut above[x], INTRA_ABOVE);
        let inter = g.inter[base];
        let own = inter.then(|| coded(base, t8));
        if let Some(c) = &own {
            above[x] = u32::from_le_bytes([c[12] as u8, c[13] as u8, c[14] as u8, c[15] as u8]);
        }
        let s = match own {
            Some(c) if g.kind[x] != g.intra => {
                let mut s: Strengths = [[[0; 4]; 4]; 2];
                for k in 0..16usize {
                    let (bx, by) = (k & 3, k >> 2);
                    let i = base + by * g.w4 + bx;
                    let rate = |hit: bool, j: usize| if c[k] | hit { 2 } else { moved(i, j) as u8 };
                    if bx > 0 {
                        s[0][bx][by] = rate(c[k - 1], i - 1);
                    } else if x > 0 {
                        s[0][0][by] = left.map_or(4, |l| rate(l[k + 3], i - 1));
                    }
                    if by > 0 {
                        s[1][by][bx] = rate(c[k - 4], i - g.w4);
                    } else if g.row > 0 {
                        s[1][0][bx] = if up == INTRA_ABOVE { 4 } else { rate(up.to_le_bytes()[bx] != 0, i - g.w4) };
                    }
                }
                if t8 {
                    for dir in &mut s {
                        (dir[1], dir[3]) = ([0; 4], [0; 4]);
                    }
                }
                s
            }
            _ => *intra_strengths(x > 0, g.row > 0, t8),
        };
        left = own;
        out(x, &s);
    }
    true
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::*;
    use crate::pack::packs256;
    use std::arch::x86_64::*;

    /// Four rows of four bytes, `s` apart, as one raster-order register.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn four_rows(p: *const u8, s: usize) -> __m128i {
        let at = |k: usize| crate::rows::at(p, k, s).cast::<i32>().read_unaligned();
        let v = _mm_cvtsi32_si128(at(0));
        let v = _mm_insert_epi32(v, at(1), 1);
        let v = _mm_insert_epi32(v, at(2), 2);
        _mm_insert_epi32(v, at(3), 3)
    }

    /// The vectors of a macroblock (rows 0-1, rows 2-3).
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn vectors(p: *const (i16, i16), s: usize) -> [__m256i; 2] {
        let at = |k: usize| _mm_loadu_si128(crate::rows::at(p, k, s).cast());
        [
            _mm256_inserti128_si256(_mm256_castsi128_si256(at(0)), at(1), 1),
            _mm256_inserti128_si256(_mm256_castsi128_si256(at(2)), at(3), 1),
        ]
    }

    /// The vectors one block to the left and one block up of `cur`.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn around(cur: [__m256i; 2], left: [__m256i; 2], above: *const (i16, i16)) -> [[__m256i; 2]; 2] {
        let top = _mm_loadu_si128(above.cast());
        [
            [
                _mm256_alignr_epi8(cur[0], left[0], 12),
                _mm256_alignr_epi8(cur[1], left[1], 12),
            ],
            [
                _mm256_inserti128_si256(_mm256_castsi128_si256(top), _mm256_castsi256_si128(cur[0]), 1),
                _mm256_permute2x128_si256(cur[0], cur[1], 0x21),
            ],
        ]
    }

    /// Per pair, all ones where both components are less than 4 apart. The differences
    /// saturate to bytes, which cannot bring a far one near.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn near(cur: [__m256i; 2], nb: [[__m256i; 2]; 2]) -> __m256i {
        let both = |n: [__m256i; 2]| {
            let d = packs256(_mm256_subs_epi16(cur[0], n[0]), _mm256_subs_epi16(cur[1], n[1]));
            // -3..=3 becomes 0..=6, everything else is above 6.
            let over = _mm256_subs_epu8(_mm256_add_epi8(d, _mm256_set1_epi8(3)), _mm256_set1_epi8(6));
            _mm256_cmpeq_epi16(over, _mm256_setzero_si256())
        };
        let r = packs256(both(nb[0]), both(nb[1]));
        // Lanes hold rows 0, 2 and 1, 3 of each direction; put them in raster order.
        _mm256_permutevar8x32_epi32(r, _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7))
    }

    /// `[cur, cur]` and `[blocks to the left, blocks above]` of a raster-order register,
    /// given the left macroblock's and the four blocks above in every dword of `top`.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn pairs(cur: __m128i, left: __m128i, top: __m128i) -> (__m256i, __m256i) {
        let l = _mm_or_si128(_mm_slli_epi32(cur, 8), _mm_srli_epi32(left, 24));
        let u = _mm_alignr_epi8(cur, top, 12);
        (
            _mm256_broadcastsi128_si256(cur),
            _mm256_inserti128_si256(_mm256_castsi128_si256(l), u, 1),
        )
    }

    /// Picture numbers of the references at `p` and of the four above them.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn pictures(p: *const i8, s: usize, up: usize, ids: __m256i) -> (__m128i, __m128i) {
        let cur = four_rows(p.cast(), s);
        let top = _mm_set1_epi32(p.sub(up).cast::<i32>().read_unaligned());
        // An index outside 0..=15 gets its top bit set, which selects 0.
        let i = _mm256_inserti128_si256(_mm256_castsi128_si256(cur), top, 1);
        let r = _mm256_shuffle_epi8(ids, _mm256_adds_epu8(i, _mm256_set1_epi8(0x70)));
        (_mm256_castsi256_si128(r), _mm256_extracti128_si256(r, 1))
    }

    /// # Safety
    /// AVX2, and `fits(g, above.len())`. `L1` only when `g` has List-1 grids.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn row<const L1: bool>(g: &BsRow, above: &mut [u32], mut out: impl FnMut(usize, &Strengths)) {
        #[repr(C, align(32))]
        struct Out(Strengths);
        let n = above.len();
        let s = g.w4;
        let start = g.row * 4 * s;
        // Row 0 reads itself as the row above: in bounds, and the answers are masked.
        let up = if g.row > 0 { s } else { 0 };
        if g.row == 0 {
            above.fill(0);
        }
        let zero = _mm256_setzero_si256();
        let table = |t: &[u8; 16]| _mm256_broadcastsi128_si256(_mm_loadu_si128(t.as_ptr().cast()));
        let ids0 = table(&g.ids[0]);
        let ids1 = table(&g.ids[1]);
        // Raster order to [edge][segment]: transpose the vertical edges, keep the horizontal.
        let order = _mm256_setr_epi8(
            0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15, //
            0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        );
        // Edges that exist: no left edge on the first macroblock, no top edge on row 0.
        let top = if g.row > 0 { -1 } else { 0 };
        let rest = _mm256_setr_epi32(-1, -1, -1, -1, top, -1, -1, -1);
        let mut edges = _mm256_setr_epi32(0, -1, -1, -1, top, -1, -1, -1);
        let mut left_intra = false;
        let mut left_mv0 = [zero; 2];
        let mut left_mv1 = [zero; 2];
        let mut left_r0 = _mm_setzero_si128();
        let mut left_r1 = _mm_setzero_si128();
        let mut left_nz = _mm_setzero_si128();
        for (x, bottom) in above.iter_mut().enumerate() {
            debug_assert!(x < n);
            let p = start.wrapping_add(x << 2);
            let t8 = *g.t8.get_unchecked(x);
            let mut keep = edges;
            edges = rest;
            if !*g.inter.get_unchecked(p) {
                *bottom = INTRA_ABOVE;
                left_intra = true;
                out(x, intra_strengths(x > 0, g.row > 0, t8));
                continue;
            }
            let mut nz = four_rows(g.nnz.as_ptr().add(p), s);
            if t8 {
                // One transform covers an 8x8, and so does its coded flag.
                nz = _mm_or_si128(nz, _mm_shuffle_epi8(nz, _mm_setr_epi8(1, 0, 3, 2, 5, 4, 7, 6, 9, 8, 11, 10, 13, 12, 15, 14)));
                nz = _mm_or_si128(nz, _mm_shuffle_epi32(nz, 0b10_11_00_01));
                keep = _mm256_and_si256(keep, _mm256_setr_epi32(-1, 0, -1, 0, -1, 0, -1, 0));
            }
            let over = core::mem::replace(bottom, _mm_extract_epi32(nz, 3) as u32);
            let (nc, nn) = pairs(nz, left_nz, _mm_set1_epi32(over as i32));
            left_nz = nz;
            let uncoded = _mm256_cmpeq_epi8(_mm256_or_si256(nc, nn), zero);

            let mv0 = vectors(g.mv0.as_ptr().add(p), s);
            let nb0 = around(mv0, left_mv0, g.mv0.as_ptr().add(p.wrapping_sub(up)));
            left_mv0 = mv0;
            let (r0, t0) = pictures(g.ref0.as_ptr().add(p), s, up, ids0);
            let (c0, n0) = pairs(r0, left_r0, t0);
            left_r0 = r0;
            // A slot without a picture has no vector to compare.
            let none0 = _mm256_cmpeq_epi8(c0, zero);
            let mut same = _mm256_and_si256(_mm256_cmpeq_epi8(c0, n0), _mm256_or_si256(near(mv0, nb0), none0));
            if L1 {
                let mv1 = vectors(g.mv1.as_ptr().add(p), s);
                let nb1 = around(mv1, left_mv1, g.mv1.as_ptr().add(p.wrapping_sub(up)));
                left_mv1 = mv1;
                let (r1, t1) = pictures(g.ref1.as_ptr().add(p), s, up, ids1);
                let (c1, n1) = pairs(r1, left_r1, t1);
                left_r1 = r1;
                let any1 = _mm256_or_si256(c1, n1);
                if _mm256_testz_si256(any1, any1) == 0 {
                    let none1 = _mm256_cmpeq_epi8(c1, zero);
                    let same1 = _mm256_and_si256(_mm256_cmpeq_epi8(c1, n1), _mm256_or_si256(near(mv1, nb1), none1));
                    same = _mm256_and_si256(same, same1);
                    if _mm256_movemask_epi8(same) != -1 {
                        // The same two pictures the other way round.
                        let a = _mm256_and_si256(_mm256_cmpeq_epi8(c0, n1), _mm256_or_si256(near(mv0, nb1), none0));
                        let b = _mm256_and_si256(_mm256_cmpeq_epi8(c1, n0), _mm256_or_si256(near(mv1, nb0), none1));
                        same = _mm256_or_si256(same, _mm256_and_si256(a, b));
                    }
                }
            }
            // 2 where a block is coded, else 1 where the motion differs.
            let moved = _mm256_add_epi8(same, _mm256_set1_epi8(1));
            let bs = _mm256_blendv_epi8(_mm256_set1_epi8(2), moved, uncoded);
            let bs = _mm256_and_si256(_mm256_shuffle_epi8(bs, order), keep);
            let mut o = Out([[[0; 4]; 4]; 2]);
            _mm256_store_si256((&raw mut o).cast(), bs);
            if left_intra {
                o.0[0][0] = [4; 4];
                left_intra = false;
            }
            if over == INTRA_ABOVE {
                o.0[1][0] = [4; 4];
            }
            if *g.kind.get_unchecked(x) == g.intra {
                o.0 = *intra_strengths(x > 0, g.row > 0, t8);
            }
            out(x, &o.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: u32) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 33) as u32 % n
        }
    }

    /// Random pictures from still to busy, one and two lists, against the scalar form.
    #[test]
    fn row_matches_scalar() {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15);
        // How often each strength came out, so a run that never left one arm fails.
        let mut seen = [0usize; 5];
        for round in 0..400 {
            let (mb_w, mb_h) = (1 + r.below(6) as usize, 1 + r.below(4) as usize);
            let w4 = mb_w * 4;
            let blocks = w4 * mb_h * 4;
            let busy = 1 + r.below(12);
            let spread = [1, 3, 5, 9, 40_000][r.below(5) as usize];
            let mv = |r: &mut Rng| {
                (0..blocks)
                    .map(|_| {
                        let mut c = || if r.below(12) < busy { (r.below(spread) as i32 - spread as i32 / 2) as i16 } else { 0 };
                        (c(), c())
                    })
                    .collect::<Vec<_>>()
            };
            let (mv0, mv1) = (mv(&mut r), mv(&mut r));
            // -1 = unused; 16 and up name no picture.
            let refs = |r: &mut Rng| {
                (0..blocks)
                    .map(|_| if r.below(12) < busy { [-1i8, 0, 1, 2, 3, 15, 16, 31][r.below(8) as usize] } else { 0 })
                    .collect::<Vec<_>>()
            };
            let (ref0, ref1) = (refs(&mut r), refs(&mut r));
            let nnz: Vec<u8> = (0..blocks).map(|_| if r.below(16) < busy { r.below(17) as u8 } else { 0 }).collect();
            let (mut inter, mut t8, mut kind) = (vec![true; blocks], vec![], vec![]);
            for mb in 0..mb_w * mb_h {
                let intra = r.below(6) == 0;
                for k in 0..16 {
                    inter[(mb / mb_w * 4 + k / 4) * w4 + mb % mb_w * 4 + k % 4] = !intra;
                }
                t8.push(round % 3 == 0 && r.below(2) == 0);
                kind.push(if intra && r.below(2) == 0 || r.below(20) == 0 { 0 } else { 255 });
            }
            let ids: [[u8; 16]; 2] = core::array::from_fn(|_| core::array::from_fn(|_| r.below(4) as u8));
            let two = round % 2 == 0;
            let run = |f: &dyn Fn(&BsRow, &mut [u32], &mut dyn FnMut(usize, &Strengths)) -> bool| {
                let (mut above, mut all) = (vec![7u32; mb_w], vec![]);
                for row in 0..mb_h {
                    let mbs = row * mb_w..(row + 1) * mb_w;
                    let g = BsRow {
                        nnz: &nnz,
                        inter: &inter,
                        mv0: &mv0,
                        ref0: &ref0,
                        mv1: if two { &mv1 } else { &[] },
                        ref1: if two { &ref1 } else { &[] },
                        w4,
                        row,
                        t8: &t8[mbs.clone()],
                        kind: &kind[mbs],
                        intra: 0,
                        ids: &ids,
                    };
                    if !f(&g, &mut above, &mut |x, s| {
                        assert_eq!(x, all.len() % mb_w);
                        all.push(*s)
                    }) {
                        return None;
                    }
                }
                Some(all)
            };
            let want = run(&|g, a, o| bs_row_scalar(g, a, o)).unwrap();
            for v in want.iter().flatten().flatten().flatten() {
                seen[*v as usize] += 1;
            }
            if let Some(got) = run(&|g, a, o| bs_row(g, a, o)) {
                assert_eq!(got, want, "round {round}");
            }
        }
        assert!(seen.iter().all(|&n| n > 1000), "{seen:?}");
    }

    /// A grid one entry short is refused, not read past.
    #[test]
    fn short_grids_are_refused() {
        let (nnz, inter, mv, refs) = (vec![0u8; 128], vec![true; 128], vec![(0i16, 0i16); 128], vec![0i8; 128]);
        let ids = [[1u8; 16]; 2];
        let go = |cut: usize| {
            let cut_at = |i: usize| 128 - (cut == i) as usize;
            let g = BsRow {
                nnz: &nnz[..cut_at(1)],
                inter: &inter[..cut_at(2)],
                mv0: &mv[..cut_at(3)],
                ref0: &refs[..cut_at(4)],
                mv1: &mv[..cut_at(5)],
                ref1: &refs[..cut_at(6)],
                w4: 16,
                row: 1,
                t8: &[false; 4],
                kind: &[255; 4],
                intra: 0,
                ids: &ids,
            };
            bs_row(&g, &mut [0; 4], |_, _| {})
        };
        #[cfg(target_arch = "x86_64")]
        assert_eq!(go(0), std::is_x86_feature_detected!("avx2"));
        for cut in 1..=6 {
            assert!(!go(cut), "grid {cut} short");
        }
    }
}
