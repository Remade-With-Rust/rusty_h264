//! **2-D rounding average** `dst = (a + b + 1) >> 1` over a `w x h` block whose
//! three planes each have their own stride: the decoder's B_Skip zero-motion band
//! (`bz_recon_band_bi`), which averages a whole luma or chroma rectangle of a run
//! of macroblocks straight from the two padded reference planes into the frame.
//!
//! The safe per-row form (`common::inter::avg_row_into`) already vectorises its
//! row to `vpavgb ymm`, but each row paid ~40 instructions of glue around that:
//! three slice bases recomputed with an `imul` each, six bounds checks, and loop
//! state spilled across the call boundary. Here the extents are asserted once per
//! plane and each row is three pointer increments. Bit-identical: `vpavgb` is the
//! exact `(a + b + 1) >> 1` of unsigned bytes, and the scalar tail and the scalar
//! twin compute the same expression.
//!
//! AVX2 is found at RUN TIME unless the build already targets it: users of the
//! published crate build for baseline x86-64. Without it the scalar twin runs (the
//! per-row form it replaces), which LLVM already turns into SSE2 `pavgb`; a hand
//! SSE2 form was measured and is no better. A NEON twin is not written yet.

/// Scalar twin and oracle.
pub fn avg_2d_scalar(
    dst: &mut [u8],
    d_stride: usize,
    a: &[u8],
    a_stride: usize,
    b: &[u8],
    b_stride: usize,
    w: usize,
    h: usize,
) {
    for r in 0..h {
        let (ar, br) = (&a[r * a_stride..][..w], &b[r * b_stride..][..w]);
        let dr = &mut dst[r * d_stride..][..w];
        for (d, (&x, &y)) in dr.iter_mut().zip(ar.iter().zip(br)) {
            *d = ((x as u16 + y as u16 + 1) >> 1) as u8;
        }
    }
}

/// `dst[r * d_stride + c] = (a[r * a_stride + c] + b[r * b_stride + c] + 1) >> 1`
/// for `r < h`, `c < w`. Panics (like slice indexing) if a block does not fit its
/// plane.
#[inline]
pub fn avg_2d(
    dst: &mut [u8],
    d_stride: usize,
    a: &[u8],
    a_stride: usize,
    b: &[u8],
    b_stride: usize,
    w: usize,
    h: usize,
) {
    if w == 0 || h == 0 {
        return;
    }
    // Bounded like a stride (see `rows::stride`), and the products in 64 bits: neither
    // they nor the sums can wrap.
    let bound = crate::rows::stride;
    let (d_stride, a_stride, b_stride, w, h) = (bound(d_stride), bound(a_stride), bound(b_stride), bound(w), bound(h));
    let last = (h as u64).wrapping_sub(1) & 0xFFFF_FFFF;
    let fits = |len: usize, stride: usize| last * stride as u64 + w as u64 <= len as u64;
    assert!(fits(dst.len(), d_stride) && fits(a.len(), a_stride) && fits(b.len(), b_stride));
    #[cfg(target_arch = "x86_64")]
    if cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2") {
        crate::census::AVG_2D.wide();
        // SAFETY: the three w x h blocks are inside their planes (asserted above);
        // the CPU has AVX2 (tested on the line above).
        unsafe {
            x86::avg_2d_avx2(
                dst.as_mut_ptr(),
                d_stride,
                a.as_ptr(),
                a_stride,
                b.as_ptr(),
                b_stride,
                w,
                h,
            )
        };
        return;
    }
    crate::census::AVG_2D.scalar();
    avg_2d_scalar(dst, d_stride, a, a_stride, b, b_stride, w, h)
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use core::arch::x86_64::*;

    /// # Safety
    /// The CPU has AVX2, and rows `0..h`, columns `0..w` of all three blocks are in
    /// bounds at their strides.
    #[inline]
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn avg_2d_avx2(
        d0: *mut u8,
        ds: usize,
        a0: *const u8,
        as_: usize,
        b0: *const u8,
        bs: usize,
        w: usize,
        h: usize,
    ) {
        // Row bases are computed from the block origin, never by advancing a
        // pointer one stride past the LAST row: `ptr.add` must stay inside the
        // allocation even when the result is never dereferenced, and the old
        // `d = d.add(ds)` after row h-1 stepped past the end of a plane whose
        // final row is shorter than a full stride (UB; found by Miri, 2026-12-04;
        // regression: `avg_2d_last_row_tight` below). For r < h, r * stride <=
        // (h - 1) * stride <= len - w, so every base here is in bounds.
        for r in 0..h {
            let d = crate::rows::at(d0, r, ds);
            let a = crate::rows::at(a0, r, as_);
            let b = crate::rows::at(b0, r, bs);
            let mut x = 0;
            while x + 32 <= w {
                let va = _mm256_loadu_si256(a.add(x) as *const __m256i);
                let vb = _mm256_loadu_si256(b.add(x) as *const __m256i);
                _mm256_storeu_si256(d.add(x) as *mut __m256i, _mm256_avg_epu8(va, vb));
                x += 32;
            }
            if x + 16 <= w {
                let va = _mm_loadu_si128(a.add(x) as *const __m128i);
                let vb = _mm_loadu_si128(b.add(x) as *const __m128i);
                _mm_storeu_si128(d.add(x) as *mut __m128i, _mm_avg_epu8(va, vb));
                x += 16;
            }
            if x + 8 <= w {
                let va = _mm_loadl_epi64(a.add(x) as *const __m128i);
                let vb = _mm_loadl_epi64(b.add(x) as *const __m128i);
                _mm_storel_epi64(d.add(x) as *mut __m128i, _mm_avg_epu8(va, vb));
                x += 8;
            }
            while x < w {
                *d.add(x) = ((*a.add(x) as u16 + *b.add(x) as u16 + 1) >> 1) as u8;
                x += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(s: &mut u32) -> u32 {
        *s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        *s
    }

    #[test]
    fn avg_2d_matches_scalar() {
        let mut s = 3u32;
        for w in [
            1usize, 7, 8, 15, 16, 24, 31, 32, 40, 48, 56, 64, 80, 112, 128, 136,
        ] {
            for h in [1usize, 2, 8, 16] {
                let (ds, as_, bs) = (
                    w + (lcg(&mut s) % 9) as usize,
                    w + (lcg(&mut s) % 13) as usize,
                    w + (lcg(&mut s) % 5) as usize,
                );
                let mut a = vec![0u8; (h - 1) * as_ + w + 3];
                let mut b = vec![0u8; (h - 1) * bs + w + 1];
                for v in a.iter_mut().chain(b.iter_mut()) {
                    *v = lcg(&mut s) as u8;
                }
                let mut d1 = vec![0u8; (h - 1) * ds + w + 2];
                for v in d1.iter_mut() {
                    *v = lcg(&mut s) as u8;
                }
                let mut d2 = d1.clone();
                avg_2d(&mut d1, ds, &a, as_, &b, bs, w, h);
                avg_2d_scalar(&mut d2, ds, &a, as_, &b, bs, w, h);
                assert_eq!(d1, d2, "w={w} h={h}");
            }
        }
    }

    /// Regression for the Miri finding of 2026-12-04: every plane is exactly
    /// `(h - 1) * stride + w` bytes, so the last row ends the allocation. The old
    /// kernel advanced each row pointer by a full stride after the last row,
    /// which is out-of-bounds pointer arithmetic (UB) even though nothing is read
    /// there. Run under `cargo miri test` to see the difference; natively it
    /// asserts the result still matches the scalar twin.
    #[test]
    fn avg_2d_last_row_tight() {
        let mut s = 11u32;
        for (w, h, stride) in [(5usize, 3usize, 8usize), (16, 2, 40), (33, 4, 48), (1, 2, 64)] {
            let len = (h - 1) * stride + w;
            let a: Vec<u8> = (0..len).map(|_| lcg(&mut s) as u8).collect();
            let b: Vec<u8> = (0..len).map(|_| lcg(&mut s) as u8).collect();
            let mut d1 = vec![0u8; len];
            let mut d2 = vec![0u8; len];
            avg_2d(&mut d1, stride, &a, stride, &b, stride, w, h);
            avg_2d_scalar(&mut d2, stride, &a, stride, &b, stride, w, h);
            assert_eq!(d1, d2, "w={w} h={h} stride={stride}");
        }
    }
}
