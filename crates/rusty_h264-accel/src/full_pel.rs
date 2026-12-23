//! The fast preset's motion-search distortion: one block of the source against
//! full-pel positions of one plane, in SAD or SATD.
//!
//! The geometry is validated once per search; after that a candidate is two
//! compares, one offset and a kernel, and the four points around a centre share one
//! pass over the source block. Values are exactly those of `sad_16x16` .. `sad_8x8`
//! and of twice `satd_16x16` .. `satd_8x8`.

use crate::satd_src::SatdSource;

/// One `w`x`h` block (16x16, 16x8, 8x16 or 8x8) at `(lx, ly)` against a
/// `pw`x`ph` plane. `SAD` picks the metric.
// Off x86-64 `new` always declines, so the fields are never read there.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub struct FullPel<'a, const SAD: bool> {
    src: &'a [u8],
    ss: usize,
    rf: &'a [u8],
    rs: usize,
    w: usize,
    h: usize,
    /// The block's own position in quarter samples.
    qx: i32,
    qy: i32,
    /// Largest valid top-left sample position on each axis.
    xmax: u32,
    ymax: u32,
    pw: usize,
    ph: usize,
    /// The source's share of the transform. INVARIANT: loaded and `w`x`h` unless `SAD`.
    tr: &'a SatdSource,
}

impl<'a, const SAD: bool> FullPel<'a, SAD> {
    /// `None` off x86-64, without AVX2, for another shape, or where the source block
    /// or the plane is short: the caller keeps its per-candidate path. `tr` is the same
    /// source block, loaded; a SAD search does not look at it.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn new(
        tr: &'a SatdSource,
        src: &'a [u8],
        ss: usize,
        rf: &'a [u8],
        rs: usize,
        pw: usize,
        ph: usize,
        lx: usize,
        ly: usize,
        w: usize,
        h: usize,
    ) -> Option<Self> {
        #[cfg(target_arch = "x86_64")]
        if (cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2"))
            && (SAD || tr.is(w, h))
            && (w == 16 || w == 8)
            && (h == 16 || h == 8)
            && pw >= 16
            && ph >= h
            && rs >= pw
            // Quarter-sample positions stay far inside i32, and `y * rs` in usize.
            && pw.max(ph).max(lx).max(ly) <= 1 << 24
            && rs <= 1 << 24
            && ss <= 1 << 24
            && src.len() >= (h - 1) * ss + w
            && rf.len() >= (ph - 1) * rs + pw
        {
            return Some(FullPel {
                tr,
                src,
                ss,
                rf,
                rs,
                w,
                h,
                qx: 4 * lx as i32,
                qy: 4 * ly as i32,
                xmax: (pw - w) as u32,
                ymax: (ph - h) as u32,
                pw,
                ph,
            });
        }
        let _ = (tr, src, ss, rf, rs, pw, ph, lx, ly, w, h);
        None
    }

    /// The offset of the block at motion vector `mv` (quarter samples) in the plane,
    /// or `None` for a fractional vector or a block that leaves the plane. Rotating
    /// the two fraction bits to the top makes both, like a negative position, one
    /// unsigned compare.
    #[inline(always)]
    fn offset(&self, mv: (i32, i32)) -> Option<usize> {
        let x = (self.qx.wrapping_add(mv.0) as u32).rotate_right(2);
        let y = (self.qy.wrapping_add(mv.1) as u32).rotate_right(2);
        if x > self.xmax || y > self.ymax {
            return None;
        }
        Some(y as usize * self.rs + x as usize)
    }

    /// The distortion at `mv`, whose block may lie partly or wholly outside the plane
    /// (samples there repeat the nearest edge sample). `None` for a fractional vector.
    #[inline]
    pub fn eval(&self, mv: (i32, i32)) -> Option<u32> {
        let Some(at) = self.offset(mv) else {
            return self.eval_edge(mv);
        };
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `new` proved AVX2 and the source block (loaded in `tr` unless `SAD`);
        // `offset` keeps the block's
        // last row and column inside `(ph - 1) * rs + pw <= rf.len()`.
        return Some(unsafe {
            let r = self.rf.as_ptr().add(at);
            if SAD {
                x86::sad(self.src.as_ptr(), self.ss, r, self.rs, self.w, self.h)
            } else {
                self.tr.one(r, self.rs)
            }
        });
        #[cfg(not(target_arch = "x86_64"))]
        {
            let _ = at;
            None
        }
    }

    /// [`Self::eval`] for a block that leaves the plane: gather it, then score it.
    #[cold]
    #[inline(never)]
    fn eval_edge(&self, mv: (i32, i32)) -> Option<u32> {
        if (mv.0 | mv.1) & 3 != 0 {
            return None;
        }
        #[cfg(target_arch = "x86_64")]
        {
            let x = (self.qx >> 2).saturating_add(mv.0 >> 2) as isize;
            let y = (self.qy >> 2).saturating_add(mv.1 >> 2) as isize;
            // Every row is one 16-byte load from inside the plane, its samples then
            // picked by an index vector clamped to the plane's columns.
            let x0 = x.clamp(0, self.pw as isize - 16);
            let shift = (x - x0).clamp(-16, 16) as i8;
            let mut block = [0u8; 256];
            // SAFETY: `new` proved AVX2, the source block, `pw >= 16` and
            // `rf.len() >= (ph - 1) * rs + pw`; the rows read are clamped to `0..ph` and
            // start at `x0 <= pw - 16`; `block` holds 16 rows of 16 and `h <= 16`.
            Some(unsafe {
                let r = self.rf.as_ptr().add(x0 as usize);
                x86::gather(r, self.rs, y, self.ph as isize, shift, self.h, &mut block);
                if SAD {
                    x86::sad(self.src.as_ptr(), self.ss, block.as_ptr(), 16, self.w, self.h)
                } else {
                    self.tr.one(block.as_ptr(), 16)
                }
            })
        }
        #[cfg(not(target_arch = "x86_64"))]
        None
    }

    /// The distortions at `mv + (step, 0)`, `(-step, 0)`, `(0, step)`, `(0, -step)`, in
    /// that order: exact wherever below `limit`, otherwise only some value that is at
    /// least `limit` too. `None` unless all four lie full-pel inside the plane.
    #[inline]
    pub fn ring(&self, mv: (i32, i32), step: i32, limit: u32) -> Option<[u32; 4]> {
        if step < 0 || step & 3 != 0 {
            return None;
        }
        // The four centres span this box; its corners being inside puts all four in.
        let lo = self.offset((mv.0.wrapping_sub(step), mv.1.wrapping_sub(step)))?;
        self.offset((mv.0.wrapping_add(step), mv.1.wrapping_add(step)))?;
        #[cfg(target_arch = "x86_64")]
        {
            let s = (step >> 2) as usize;
            let mid = lo + s * self.rs;
            let at = [mid + 2 * s, mid, lo + s + 2 * s * self.rs, lo + s];
            // SAFETY: AVX2 and the source block as in `eval`; `step` is a non-negative
            // whole number of samples and both corners of the box are valid positions,
            // so the four positions on its sides are too.
            Some(unsafe {
                let r = self.rf.as_ptr();
                let r = [r.add(at[0]), r.add(at[1]), r.add(at[2]), r.add(at[3])];
                if SAD {
                    x86::sad_x4(self.src.as_ptr(), self.ss, r, self.rs, self.w, self.h)
                } else {
                    self.tr.four(r, self.rs, limit)
                }
            })
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let _ = (lo, limit);
            None
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use core::arch::x86_64::*;

    /// Rows `p` and `q` of an 8-wide block in one register.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn l8x2(p: *const u8, q: *const u8) -> __m128i {
        _mm_unpacklo_epi64(_mm_loadl_epi64(p as *const __m128i), _mm_loadl_epi64(q as *const __m128i))
    }

    /// `h` rows of 16 samples from row `y` (clamped to `0..ph`) of the plane column
    /// starting at `r`, each sample's column moved by `shift` and clamped to the row.
    #[inline]
    #[target_feature(enable = "avx2")]
    pub unsafe fn gather(
        r: *const u8,
        rs: usize,
        y: isize,
        ph: isize,
        shift: i8,
        h: usize,
        out: &mut [u8; 256],
    ) {
        let iota = _mm_setr_epi8(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
        let at = _mm_add_epi8(iota, _mm_set1_epi8(shift));
        let at = _mm_min_epi8(_mm_max_epi8(at, _mm_setzero_si128()), _mm_set1_epi8(15));
        for (k, row) in out.chunks_exact_mut(16).take(h).enumerate() {
            let line = (y + k as isize).clamp(0, ph - 1) as usize;
            let v = _mm_loadu_si128(r.add(line * rs) as *const __m128i);
            _mm_storeu_si128(row.as_mut_ptr() as *mut __m128i, _mm_shuffle_epi8(v, at));
        }
    }

    #[target_feature(enable = "avx2")]
    pub unsafe fn sad(s: *const u8, ss: usize, r: *const u8, rs: usize, w: usize, h: usize) -> u32 {
        let mut acc = _mm_setzero_si128();
        let (mut s, mut r) = (s, r);
        // Both forms take 16 samples of each block at a time.
        for _ in 0..(if w == 16 { h } else { h / 2 }) / 4 {
            for k in 0..4 {
                let (a, b) = if w == 16 {
                    let (a, b) = (s.add(k * ss), r.add(k * rs));
                    (_mm_loadu_si128(a as *const __m128i), _mm_loadu_si128(b as *const __m128i))
                } else {
                    let (a, b) = (s.add(2 * k * ss), r.add(2 * k * rs));
                    (l8x2(a, a.add(ss)), l8x2(b, b.add(rs)))
                };
                acc = _mm_add_epi64(acc, _mm_sad_epu8(a, b));
            }
            let rows = if w == 16 { 4 } else { 8 };
            s = s.add(rows * ss);
            r = r.add(rows * rs);
        }
        (_mm_cvtsi128_si32(acc) + _mm_extract_epi16::<4>(acc)) as u32
    }

    /// [`sad`] of one source block against four positions.
    #[target_feature(enable = "avx2")]
    pub unsafe fn sad_x4(
        s: *const u8,
        ss: usize,
        r: [*const u8; 4],
        rs: usize,
        w: usize,
        h: usize,
    ) -> [u32; 4] {
        let (mut a01, mut a23) = (_mm256_setzero_si256(), _mm256_setzero_si256());
        let two = |a: __m128i, b: __m128i| _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(a), b);
        let (mut s, [mut r0, mut r1, mut r2, mut r3]) = (s, r);
        let ld = |p: *const u8| _mm_loadu_si128(p as *const __m128i);
        if w == 16 {
            for _ in 0..h {
                let v = _mm256_broadcastsi128_si256(ld(s));
                a01 = _mm256_add_epi64(a01, _mm256_sad_epu8(v, two(ld(r0), ld(r1))));
                a23 = _mm256_add_epi64(a23, _mm256_sad_epu8(v, two(ld(r2), ld(r3))));
                s = s.add(ss);
                (r0, r1, r2, r3) = (r0.add(rs), r1.add(rs), r2.add(rs), r3.add(rs));
            }
        } else {
            for _ in 0..h / 2 {
                let v = _mm256_broadcastsi128_si256(l8x2(s, s.add(ss)));
                let p = |r: *const u8| l8x2(r, r.add(rs));
                a01 = _mm256_add_epi64(a01, _mm256_sad_epu8(v, two(p(r0), p(r1))));
                a23 = _mm256_add_epi64(a23, _mm256_sad_epu8(v, two(p(r2), p(r3))));
                s = s.add(2 * ss);
                (r0, r1) = (r0.add(2 * rs), r1.add(2 * rs));
                (r2, r3) = (r2.add(2 * rs), r3.add(2 * rs));
            }
        }
        // [0a 0b | 1a 1b] and [2a 2b | 3a 3b], each half below 2^16: narrow the 64-bit
        // halves to dwords and add the neighbours.
        let t = _mm256_or_si256(a01, _mm256_slli_epi64::<32>(a23)); // 0a 2a 0b 2b | 1a 3a 1b 3b
        let t = _mm256_add_epi32(t, _mm256_shuffle_epi32::<0b01_00_11_10>(t)); // 0 2 . . | 1 3 . .
        let t = _mm_unpacklo_epi32(_mm256_castsi256_si128(t), _mm256_extracti128_si256::<1>(t));
        let mut out = [0u32; 4];
        _mm_storeu_si128(out.as_mut_ptr() as *mut __m128i, t);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check<const SAD: bool>(src: &[u8], ss: usize, rf: &[u8], rs: usize, pw: usize, ph: usize) -> usize {
        let mut seen = 0;
        for (w, h) in [(16, 16), (16, 8), (8, 16), (8, 8)] {
            let (lx, ly) = (16, 8);
            let mut tr = SatdSource::new(w, h);
            tr.load(src, ss);
            let Some(c) = FullPel::<SAD>::new(&tr, src, ss, rf, rs, pw, ph, lx, ly, w, h) else {
                return 0;
            };
            let want = |mv: (i32, i32)| -> Option<u32> {
                let (x, y) = (lx as i32 + (mv.0 >> 2), ly as i32 + (mv.1 >> 2));
                (mv.0 & 3 == 0 && mv.1 & 3 == 0).then(|| {
                    // The block with every coordinate clamped to the plane.
                    let block: Vec<u8> = (0..16 * rs)
                        .map(|i| {
                            let cx = (x + (i % rs) as i32).clamp(0, pw as i32 - 1) as usize;
                            let cy = (y + (i / rs) as i32).clamp(0, ph as i32 - 1) as usize;
                            rf[cy * rs + cx]
                        })
                        .collect();
                    let r = &block[..];
                    let v = match (SAD, w, h) {
                        (true, 16, 16) => crate::sad_16x16(src, ss, r, rs),
                        (true, 16, _) => crate::sad_16x8(src, ss, r, rs),
                        (true, _, 16) => crate::sad_8x16(src, ss, r, rs),
                        (true, _, _) => crate::sad_8x8(src, ss, r, rs),
                        (false, 16, 16) => 2 * crate::satd_16x16(src, ss, r, rs),
                        (false, 16, _) => 2 * crate::satd_16x8(src, ss, r, rs),
                        (false, _, 16) => 2 * crate::satd_8x16(src, ss, r, rs),
                        (false, _, _) => 2 * crate::satd_8x8(src, ss, r, rs),
                    };
                    v as u32
                })
            };
            for y in (-88..=(4 * ph as i32 + 20)).step_by(2).chain([-4000, 4000, 1]) {
                for x in [-4000, -132, -68, -65, -64, -60, -4, -1, 0, 1, 2, 4, 64, 68, 72, 124, 128, 132, 9000] {
                    let mv = (x, y);
                    assert_eq!(c.eval(mv), want(mv), "{w}x{h} {mv:?}");
                    for step in [4, 16] {
                        let four = [(step, 0), (-step, 0), (0, step), (0, -step)]
                            .map(|(dx, dy)| want((x + dx, y + dy)));
                        let base = want(mv).unwrap_or(0);
                        for limit in [u32::MAX, base, base / 2, 0] {
                            // A ring declines when any point leaves the plane.
                            if let Some(got) = c.ring(mv, step, limit) {
                                seen += 1;
                                for k in 0..4 {
                                    let v = four[k].expect("an inside ring");
                                    if v < limit {
                                        assert_eq!(got[k], v, "{w}x{h} {mv:?} {step} {k}");
                                    } else {
                                        assert!(got[k] >= limit && got[k] <= v);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        seen
    }

    #[test]
    fn full_pel_matches_the_single_block_kernels() {
        let mut s = 88172645463325252u64;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 24) as u8
        };
        let (pw, ph, rs, ss) = (48usize, 32usize, 53usize, 21usize);
        for kind in 0..3 {
            let mut px = |x: usize| match kind {
                0 => next(),
                1 => 255 * (next() & 1),
                _ => 4 * x as u8 + (next() & 3),
            };
            let rf: Vec<u8> = (0..rs * ph).map(|i| px(i % rs)).collect();
            let src: Vec<u8> = (0..15 * ss + 16).map(|i| px(i % ss)).collect();
            let a = check::<true>(&src, ss, &rf, rs, pw, ph);
            let b = check::<false>(&src, ss, &rf, rs, pw, ph);
            assert_eq!(a, b);
            #[cfg(target_arch = "x86_64")]
            if std::is_x86_feature_detected!("avx2") {
                assert!(a > 100);
            }
        }
    }
}
