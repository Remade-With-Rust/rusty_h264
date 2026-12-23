//! Intra 4x4 luma prediction (spec 8.3.1.2) from ONE edge register.
//!
//! Every directional mode is `(a + b + 1) >> 1` or `(a + 2b + c + 2) >> 2` over the
//! run of neighbours that starts at the bottom of the left column, passes the corner
//! and ends at the above-right sample, so a mode is nothing but a choice of sixteen
//! entries out of those two filtered runs. With the run in one register the two
//! filters are byte averages and the choice is a byte shuffle; Vertical and
//! Horizontal are shuffles of the run itself, and DC is a sum of absolute differences
//! against zero. One straight line of code for all nine modes.

/// The neighbour run: `[l3, l3, l2, l1, l0, corner, t0 .. t7, t7, 0]`. The two
/// outermost samples are doubled because the spec's end cases ("l2 + 3 l3",
/// "t6 + 3 t7") are the ordinary filter over a repeated last sample.
pub type I4Edges = [u8; 16];

/// Builds the run from the eight samples above (`t0` in the low byte), the left
/// column with its BOTTOM sample in the low byte, and the corner.
#[inline(always)]
pub fn i4_edges(top: u64, left_up: u32, corner: u8) -> I4Edges {
    let lo = (left_up & 0xFF) as u64 | (left_up as u64) << 8 | (corner as u64) << 40 | top << 48;
    let hi = top >> 16 | (top >> 56) << 48;
    let mut e = [0u8; 16];
    e[..8].copy_from_slice(&lo.to_le_bytes());
    e[8..].copy_from_slice(&hi.to_le_bytes());
    e
}

/// Shuffles per mode: `[from the run, from the 2-tap run, from the 3-tap run]`;
/// 0x80 selects nothing. Row 2 (DC) is unused; rows 9.. repeat mode 8, as the
/// scalar form's catch-all arm does.
#[repr(C, align(16))]
struct Picks([[[u8; 16]; 3]; 16]);
static PICKS: Picks = Picks(build_picks());

const fn build_picks() -> [[[u8; 16]; 3]; 16] {
    let mut t = [[[0x80u8; 16]; 3]; 16];
    let mut mode = 0;
    while mode < 16 {
        let mut i = 0;
        while i < 16 {
            let (x, y) = ((i & 3) as i32, (i >> 2) as i32);
            // (which run, index). Index k of a filtered run starts at run entry k.
            let (r, k) = match mode {
                0 => (0, 6 + x),
                1 => (0, 4 - y),
                2 => (0, 0),
                3 => (2, 6 + x + y),
                4 => (2, 4 + x - y),
                5 => {
                    let (z, k) = (2 * x - y, x - (y >> 1));
                    if z >= 0 && z % 2 == 0 {
                        (1, 5 + k)
                    } else if z >= 0 {
                        (2, 4 + k)
                    } else if z == -1 {
                        (2, 4)
                    } else {
                        (2, 5 - y)
                    }
                }
                6 => {
                    let (z, k) = (2 * y - x, y - (x >> 1));
                    if z >= 0 && z % 2 == 0 {
                        (1, 4 - k)
                    } else if z >= 0 {
                        (2, 4 - k)
                    } else if z == -1 {
                        (2, 4)
                    } else {
                        (2, 3 + x)
                    }
                }
                7 => (1 + (y & 1), 6 + x + (y >> 1)),
                _ => {
                    let (z, k) = (x + 2 * y, y + (x >> 1));
                    if z > 5 {
                        (0, 0)
                    } else if z % 2 == 0 {
                        (1, 3 - k)
                    } else {
                        // z == 5 gives entry 0, the repeated last sample.
                        (2, 2 - k)
                    }
                }
            };
            t[mode][r as usize][i] = k as u8;
            i += 1;
        }
        mode += 1;
    }
    t
}

/// DC by availability (`top | left << 1`): `[mask lo, mask hi, rounding, shift]`.
static DC: [[u64; 4]; 4] = {
    const TOP_LO: u64 = 0xFFFF << 48;
    const TOP_HI: u64 = 0xFFFF;
    const LEFT: u64 = 0xFFFF_FFFF << 8;
    [
        [0, 0, 128, 0],
        [TOP_LO, TOP_HI, 2, 2],
        [LEFT, 0, 2, 2],
        [LEFT | TOP_LO, TOP_HI, 4, 3],
    ]
};

fn pred_scalar(mode: u8, avail: usize, e: &I4Edges) -> [u8; 16] {
    if mode == 2 {
        let d = &DC[avail & 3];
        let (mut sum, m) = (d[2] as u32, [d[0].to_le_bytes(), d[1].to_le_bytes()]);
        for i in 0..16 {
            sum += (e[i] & m[i >> 3][i & 7]) as u32;
        }
        return [(sum >> d[3]) as u8; 16];
    }
    let at = |i: usize| *e.get(i).unwrap_or(&0) as u32;
    let mut run = [[0u8; 16]; 3];
    for i in 0..16 {
        run[0][i] = e[i];
        run[1][i] = ((at(i) + at(i + 1) + 1) >> 1) as u8;
        run[2][i] = ((at(i) + 2 * at(i + 1) + at(i + 2) + 2) >> 2) as u8;
    }
    let mut out = [0u8; 16];
    for (r, picks) in run.iter().zip(&PICKS.0[mode as usize & 15]) {
        for (o, &k) in out.iter_mut().zip(picks) {
            if k < 0x80 {
                *o = r[k as usize & 15];
            }
        }
    }
    out
}

/// The sixteen predicted samples, raster order. `avail` is `top | left << 1` and
/// only DC reads it.
#[inline(always)]
pub fn intra4x4(mode: u8, avail: usize, e: &I4Edges) -> [u8; 16] {
    #[cfg(target_arch = "x86_64")]
    if cfg!(target_feature = "ssse3") || std::is_x86_feature_detected!("ssse3") {
        // SAFETY: SSSE3 is present; every access is to a fixed-size array.
        return unsafe { pred_ssse3(mode, avail, e) };
    }
    pred_scalar(mode, avail, e)
}

/// # Safety
/// SSSE3.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "ssse3")]
unsafe fn pred_ssse3(mode: u8, avail: usize, e: &I4Edges) -> [u8; 16] {
    use std::arch::x86_64::*;
    let v = pred_run(mode, avail, _mm_loadu_si128(e.as_ptr() as *const __m128i));
    core::mem::transmute::<__m128i, [u8; 16]>(v)
}

/// The predicted samples from the neighbour run `a`.
///
/// # Safety
/// SSSE3.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "ssse3")]
unsafe fn pred_run(mode: u8, avail: usize, a: std::arch::x86_64::__m128i) -> std::arch::x86_64::__m128i {
    use std::arch::x86_64::*;
    if mode == 2 {
        let d = &DC[avail & 3];
        let s = _mm_sad_epu8(_mm_and_si128(a, _mm_loadu_si128(d.as_ptr() as *const __m128i)), _mm_setzero_si128());
        let sum = _mm_cvtsi128_si32(s) as u32 + _mm_extract_epi16::<4>(s) as u32 + d[2] as u32;
        _mm_shuffle_epi8(_mm_cvtsi32_si128((sum >> d[3]) as i32), _mm_setzero_si128())
    } else {
        let (b, c) = (_mm_srli_si128::<1>(a), _mm_srli_si128::<2>(a));
        let two = _mm_avg_epu8(a, b);
        // floor((a + c) / 2), then the rounding average with b: (a + 2b + c + 2) >> 2.
        let half = _mm_sub_epi8(_mm_avg_epu8(a, c), _mm_and_si128(_mm_xor_si128(a, c), _mm_set1_epi8(1)));
        let three = _mm_avg_epu8(half, b);
        let p = &PICKS.0[mode as usize & 15];
        let m = |k: usize| _mm_load_si128(p.as_ptr().add(k) as *const __m128i);
        _mm_or_si128(
            _mm_or_si128(_mm_shuffle_epi8(two, m(1)), _mm_shuffle_epi8(three, m(2))),
            _mm_shuffle_epi8(a, m(0)),
        )
    }
}

/// What a predicted 4x4 block is completed with.
#[derive(Clone, Copy)]
pub enum I4Add<'a> {
    /// No coefficients: the prediction is the block.
    None,
    /// One value for all sixteen samples (a DC coefficient alone).
    Flat(i32),
    /// Levels in zig-zag scan order. `ls` is in the SAME order, so the dequant
    /// `(level * ls + add) >> sr` runs before the un-scan, on whole registers.
    Scan { scan: &'a [i32; 16], ls: &'a [i32; 16], add: i32, sr: i32 },
}

/// An intra 4x4 block start to finish: neighbours read from the picture, predicted,
/// completed with `add`, stored at `o`. For a block with both of its neighbours, which
/// is every block that does not touch the edge of its slice.
///
/// `above` is the row over the block, starting with the corner sample, when that row is
/// not the one in the picture (the loop filter has already been over it). `right` says
/// whether the four samples above and to the right may be used; if not, the last sample
/// above is repeated over them.
///
/// Returns `false`, having touched nothing, on a target without the kernel or if a
/// window does not fit; the caller then takes the general path.
#[inline(always)]
pub fn intra4x4_block(mode: u8, plane: &mut [u8], o: usize, stride: usize, above: Option<&[u8]>, right: bool, add: I4Add) -> bool {
    #[cfg(target_arch = "x86_64")]
    if cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2") {
        // The block's own four rows, and through `stride >= 4` the nine samples above it.
        let fits = plane.len().checked_sub(o).is_some_and(|room| stride.wrapping_sub(4) < 1 << 30 && 3 * stride + 4 <= room);
        if !fits || o <= stride {
            return false;
        }
        // SAFETY: `o > stride` keeps the row above and the column to the left inside the
        // plane, and the test above keeps the block's rows inside it. AVX2 is present.
        unsafe {
            let p = plane.as_mut_ptr().add(o);
            let a = match above {
                None => p.sub(stride + 1) as *const u8,
                Some(a) if a.len() >= 9 => a.as_ptr(),
                Some(_) => return false,
            };
            block_avx2(mode, p, stride, a, right, add);
        }
        return true;
    }
    #[allow(unreachable_code)]
    {
        let _ = (mode, plane, o, stride, above, right, add);
        false
    }
}

/// `[t0..t7, corner, l0..l3]` into the neighbour run, without and with the samples above
/// and to the right.
#[cfg(target_arch = "x86_64")]
static RUN: [[u8; 16]; 2] = [
    [12, 12, 11, 10, 9, 8, 0, 1, 2, 3, 3, 3, 3, 3, 3, 0x80],
    [12, 12, 11, 10, 9, 8, 0, 1, 2, 3, 4, 5, 6, 7, 7, 0x80],
];

/// # Safety
/// AVX2. `p` is valid for four rows of four samples at `stride` and for the sample to
/// the left of each; `a` for nine samples.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn block_avx2(mode: u8, p: *mut u8, stride: usize, a: *const u8, right: bool, add: I4Add) {
    use std::arch::x86_64::*;
    // Every load is as wide as the store that wrote it (four samples, or fewer): the
    // neighbours are the blocks just decoded, and a load across two stores still in
    // flight has to wait for both.
    let four = |p: *const u8| (p as *const i32).read_unaligned();
    let left = |r: usize| *crate::rows::at(p, r, stride).sub(1) as i32;
    let n = _mm_insert_epi32::<1>(_mm_cvtsi32_si128(four(a.add(1))), four(a.add(5)));
    let n = _mm_insert_epi8::<9>(_mm_insert_epi8::<8>(n, *a as i32), left(0));
    let n = _mm_insert_epi8::<11>(_mm_insert_epi8::<10>(n, left(1)), left(2));
    let n = _mm_insert_epi8::<12>(n, left(3));
    let e = _mm_shuffle_epi8(n, _mm_loadu_si128(RUN[right as usize].as_ptr() as *const __m128i));
    let pred = pred_run(mode, 3, e);

    let (r01, r23) = match add {
        I4Add::None => return put4(p, stride, pred),
        I4Add::Flat(v) => {
            let v = _mm_set1_epi32(v);
            let v = _mm_packs_epi32(v, v);
            (v, v)
        }
        I4Add::Scan { scan, ls, add, sr } => crate::idct4x4::residual_from_scan::<false>(scan, ls, add, sr, 0),
    };
    let lo = _mm_adds_epi16(r01, _mm_cvtepu8_epi16(pred));
    let hi = _mm_adds_epi16(r23, _mm_unpackhi_epi8(pred, _mm_setzero_si128()));
    put4(p, stride, crate::pack::packus128_vex(lo, hi));
}

/// Sixteen samples as four rows of four.
///
/// # Safety
/// SSE4.1; `p` is valid for the four rows.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "sse4.1")]
unsafe fn put4(p: *mut u8, stride: usize, v: std::arch::x86_64::__m128i) {
    use std::arch::x86_64::*;
    let at = |r: usize| crate::rows::at(p, r, stride) as *mut i32;
    at(0).write_unaligned(_mm_cvtsi128_si32(v));
    at(1).write_unaligned(_mm_extract_epi32::<1>(v));
    at(2).write_unaligned(_mm_extract_epi32::<2>(v));
    at(3).write_unaligned(_mm_extract_epi32::<3>(v));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All nine modes (and the catch-all), every availability, against the scalar
    /// form on noise and on extremes. The scalar form itself is held to the spec
    /// formulas by `intra4x4_edges_match_spec_form` in `rusty_h264-common`.
    #[test]
    fn kernel_matches_scalar() {
        let mut s = 0x1234_5678u32;
        let mut next = || {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            match s >> 30 {
                0 => 0,
                1 => 255,
                _ => (s >> 16) as u8,
            }
        };
        for _ in 0..crate::test_rounds(4000) {
            let top = u64::from_le_bytes([(); 8].map(|_| next()));
            let left = u32::from_le_bytes([(); 4].map(|_| next()));
            let e = i4_edges(top, left, next());
            for mode in 0..=9 {
                for avail in 0..4 {
                    assert_eq!(intra4x4(mode, avail, &e), pred_scalar(mode, avail, &e), "mode {mode} avail {avail} {e:?}");
                }
            }
        }
    }

    /// The whole block in the picture against gather, scalar prediction and the scalar
    /// residual: every mode, both right-hand cases, the row above in and out of the
    /// picture, all three residual kinds, dequant factors with no symmetry in them.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn block_matches_scalar() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        const ZIG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
        let mut s = 7u32;
        let mut next = || {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            s >> 8
        };
        let (stride, o) = (21usize, 21 + 1);
        for trial in 0..crate::test_rounds(6000) {
            // The block ends at the last sample of the plane.
            let plane: Vec<u8> = (0..o + 3 * stride + 4).map(|_| next() as u8).collect();
            let outside: Vec<u8> = (0..9).map(|_| next() as u8).collect();
            let mag = [2i32, 40, 700, 30_000][trial % 4];
            let scan: [i32; 16] = core::array::from_fn(|_| next() as i32 % (2 * mag + 1) - mag);
            let ls: [i32; 16] = core::array::from_fn(|_| 1 + next() as i32 % 500);
            let raster_ls = {
                let mut r = [0i32; 16];
                ZIG.iter().zip(ls).for_each(|(&z, v)| r[z] = v);
                r
            };
            let (add, sr) = [(0, 0), (8, 4), (1, 1)][trial % 3];
            for mode in 0..9u8 {
                let (right, above) = (next() & 1 != 0, (next() & 1 != 0).then_some(&outside[..]));
                let row = above.unwrap_or(&plane[o - stride - 1..][..9]);
                let mut top: [u8; 8] = row[1..9].try_into().unwrap();
                if !right {
                    top[4..].fill(row[4]);
                }
                let left = [3, 2, 1, 0].map(|r| plane[o + r * stride - 1]);
                let pred = pred_scalar(mode, 3, &i4_edges(u64::from_le_bytes(top), u32::from_le_bytes(left), row[0]));
                for kind in 0..3 {
                    let (mut got, mut want) = (plane.clone(), plane.clone());
                    let what = match kind {
                        0 => {
                            crate::idct4x4::flat_add_4x4_scalar(0, &pred, 0, 4, &mut want, o, stride);
                            I4Add::None
                        }
                        1 => {
                            crate::idct4x4::flat_add_4x4_scalar(scan[0], &pred, 0, 4, &mut want, o, stride);
                            I4Add::Flat(scan[0])
                        }
                        _ => {
                            crate::idct4x4::idct4x4_deq_add_scalar::<false>(&scan, &raster_ls, add, sr, 0, &pred, 0, 4, &mut want, o, stride);
                            I4Add::Scan { scan: &scan, ls: &ls, add, sr }
                        }
                    };
                    assert!(intra4x4_block(mode, &mut got, o, stride, above, right, what));
                    assert_eq!(got, want, "trial {trial} mode {mode} kind {kind} right {right} outside {}", above.is_some());
                }
            }
        }
    }

    /// Windows that do not fit are refused with nothing written.
    #[test]
    fn block_refuses_short_windows() {
        let (stride, o) = (21usize, 21 + 1);
        let full = vec![9u8; o + 3 * stride + 4];
        let nine = [1u8; 9];
        let try_it = |len: usize, o: usize, stride: usize, above: Option<&[u8]>| {
            let mut p = full[..len].to_vec();
            let done = intra4x4_block(0, &mut p, o, stride, above, true, I4Add::Flat(3));
            assert!(done || p.iter().all(|&v| v == 9));
            done
        };
        assert!(!try_it(full.len() - 1, o, stride, None), "one sample short");
        assert!(!try_it(full.len(), stride, stride, None), "no corner sample");
        assert!(!try_it(full.len(), o, 3, None), "rows overlap");
        assert!(!try_it(full.len(), o, usize::MAX / 2, None), "stride overflows");
        assert!(!try_it(full.len(), usize::MAX - 8, stride, None), "offset overflows");
        assert!(!try_it(full.len(), o, stride, Some(&nine[..8])), "short row above");
        #[cfg(target_arch = "x86_64")]
        assert_eq!(try_it(full.len(), o, stride, Some(&nine)), std::is_x86_feature_detected!("avx2"));
    }
}
