//! Weighted prediction kernels (spec 8.4.2.3): explicit single-list weighting and
//! the implicit two-list blend.
//!
//! Both are 16-bit throughout, and exact there. Explicit: a legal weight lies in
//! `-128..=128` (128 is the default weight of a denominator of 7), an offset in
//! `-128..=127` and a rounding term is at most 64, so `sample * w` spans
//! `-32_640..=32_640` and every later sum stays inside `i16`. A stream can carry
//! any value, so [`weight_rows`] checks the range and falls back to the 32-bit
//! scalar form outside it. Implicit: see [`bi_weight`].

/// `((s * w + round) >> denom) + o`, clipped: the oracle, and the fallback for
/// weights no conforming stream carries, on which it wraps.
#[inline(always)]
fn weight_sample(s: u8, w: i32, o: i32, denom: i32) -> u8 {
    let v = if denom >= 1 {
        ((s as i32).wrapping_mul(w).wrapping_add(1 << (denom - 1)) >> denom).wrapping_add(o)
    } else {
        (s as i32).wrapping_mul(w).wrapping_add(o)
    };
    v.clamp(0, 255) as u8
}

fn weight_rows_scalar(p: &mut [u8], stride: usize, width: usize, rows: usize, w: i32, o: i32, denom: i32) {
    for y in 0..rows {
        for s in &mut p[y * stride..][..width] {
            *s = weight_sample(*s, w, o, denom);
        }
    }
}

/// Weights `rows` rows of `width` samples in place, starting at `p[0]`.
pub fn weight_rows(p: &mut [u8], stride: usize, width: usize, rows: usize, w: i32, o: i32, denom: i32) {
    if rows == 0 {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let exact = (w.wrapping_add(128) as u32) <= 256
            && (o.wrapping_add(128) as u32) <= 255
            && (denom as u32) <= 7;
        if exact
            && rows & 1 == 0
            && matches!(width, 4 | 8 | 16)
            && p.len() >= (rows - 1) * stride + width
            && (cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2"))
        {
            // SAFETY: AVX2 is present, the rows lie inside `p`, `rows` is even and
            // `width` is one the kernel handles: all just tested.
            unsafe { weight_rows_avx2(p.as_mut_ptr(), stride, width, rows, w, o, denom) };
            return;
        }
    }
    weight_rows_scalar(p, stride, width, rows, w, o, denom);
}

/// # Safety
/// AVX2; `p` is valid for `rows` rows of `width` bytes at `stride`; `rows` is even
/// and non-zero; `width` is 4, 8 or 16; the weights are in the exact range above.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn weight_rows_avx2(mut p: *mut u8, stride: usize, width: usize, rows: usize, w: i32, o: i32, denom: i32) {
    use std::arch::x86_64::*;
    use crate::pack::{packus128_vex, packus256};
    // `(1 << denom) >> 1` is the rounding term, and 0 for a denominator of 0.
    let (vw, vr, vo) = (
        _mm256_set1_epi16(w as i16),
        _mm256_set1_epi16(((1i32 << denom) >> 1) as i16),
        _mm256_set1_epi16(o as i16),
    );
    let sh = _mm_cvtsi32_si128(denom);
    let f = |x: __m256i| -> __m256i {
        _mm256_add_epi16(_mm256_sra_epi16(_mm256_add_epi16(_mm256_mullo_epi16(x, vw), vr), sh), vo)
    };
    let mut left = rows / 2;
    // Two rows per pass.
    match width {
        16 => loop {
            let q = p.add(stride);
            let a = f(_mm256_cvtepu8_epi16(_mm_loadu_si128(p as *const __m128i)));
            let b = f(_mm256_cvtepu8_epi16(_mm_loadu_si128(q as *const __m128i)));
            let v = _mm256_permute4x64_epi64::<0xD8>(packus256(a, b));
            _mm_storeu_si128(p as *mut __m128i, _mm256_castsi256_si128(v));
            _mm_storeu_si128(q as *mut __m128i, _mm256_extracti128_si256::<1>(v));
            left -= 1;
            if left == 0 {
                break;
            }
            p = q.add(stride);
        },
        8 => loop {
            let q = p.add(stride);
            let x = _mm_castpd_si128(crate::pack::loadh_pd(crate::pack::load_sd(p as *const f64), q as *const f64));
            let v = f(_mm256_cvtepu8_epi16(x));
            let v = _mm_castsi128_pd(packus128_vex(_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v)));
            crate::pack::storel_pd(p as *mut f64, v);
            crate::pack::storeh_pd(q as *mut f64, v);
            left -= 1;
            if left == 0 {
                break;
            }
            p = q.add(stride);
        },
        _ => loop {
            let q = p.add(stride);
            let x = _mm_insert_epi32::<1>(
                _mm_cvtsi32_si128((p as *const i32).read_unaligned()),
                (q as *const i32).read_unaligned(),
            );
            let v = _mm256_castsi256_si128(f(_mm256_castsi128_si256(_mm_cvtepu8_epi16(x))));
            let v = packus128_vex(v, v);
            (p as *mut i32).write_unaligned(_mm_cvtsi128_si32(v));
            (q as *mut i32).write_unaligned(_mm_extract_epi32::<1>(v));
            left -= 1;
            if left == 0 {
                break;
            }
            p = q.add(stride);
        },
    }
}

/// `clamp((p * w0 + q * w1 + 32) >> 6, 0, 255)`: the oracle of [`bi_weight`].
#[inline(always)]
fn bi_sample(p: u8, q: u8, w0: i32, w1: i32) -> u8 {
    ((p as i32 * w0 + q as i32 * w1 + 32) >> 6).clamp(0, 255) as u8
}

/// The implicit bi-predictive blend (logWD = 5) in place: `p` holds the list 0
/// prediction and `q` the list 1 prediction of the same samples.
///
/// The two weights sum to 64 and lie in `-64..=128`. As BYTE pairs `(p, q)` times
/// `(w0, w1)` the whole weighted sum is one `pmaddubsw`: it cannot saturate, since
/// with the weights summing to 64 it stays in `-16_320..=32_640`, and
/// `pmulhrsw(v, 512)` is exactly `(v + 32) >> 6`. The one pair a signed byte cannot
/// hold is a weight of 128, which takes the scalar loop.
pub fn bi_weight(p: &mut [u8], q: &[u8], w0: i32, w1: i32) {
    let n = p.len().min(q.len());
    let mut done = 0;
    #[cfg(target_arch = "x86_64")]
    if (w0.wrapping_add(128) as u32) <= 255
        && (w1.wrapping_add(128) as u32) <= 255
        && w0.wrapping_add(w1) == 64
        && (cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2"))
    {
        done = n & !15;
        // SAFETY: AVX2 is present; both slices hold `done` bytes, a multiple of 16.
        unsafe { bi_weight_avx2(p.as_mut_ptr(), q.as_ptr(), done, w0, w1) };
    }
    if done != n {
        for (a, b) in p[done..n].iter_mut().zip(&q[done..n]) {
            *a = bi_sample(*a, *b, w0, w1);
        }
    }
}

/// [`bi_weight`] of a `w * h` block with rows apart: `p` in place at stride `ps`, the
/// list 1 prediction in `q` at stride `qs`.
///
/// # Panics
/// If either slice does not hold `h` rows of `w` samples.
#[allow(clippy::too_many_arguments)]
pub fn bi_weight_onto(p: &mut [u8], ps: usize, q: &[u8], qs: usize, w: usize, h: usize, w0: i32, w1: i32) {
    if h == 0 {
        return;
    }
    // Bounded strides (see `rows::stride`): no product below can wrap.
    let (ps, qs) = (crate::rows::stride(ps), crate::rows::stride(qs));
    #[cfg(target_arch = "x86_64")]
    if (w0.wrapping_add(128) as u32) <= 255
        && (w1.wrapping_add(128) as u32) <= 255
        && w0.wrapping_add(w1) == 64
        && h & 1 == 0
        && h <= 16
        && matches!(w, 4 | 8 | 16)
        && (cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2"))
    {
        assert!(p.len() >= (h - 1) * ps + w && q.len() >= (h - 1) * qs + w);
        // SAFETY: AVX2 is present, both blocks lie inside their slices, `h` is even and
        // non-zero, and `w` is one the kernel handles: all just tested.
        unsafe { bi_weight_onto_avx2(p.as_mut_ptr(), ps, q.as_ptr(), qs, w, h, w0, w1) };
        return;
    }
    for y in 0..h {
        for (a, b) in p[y * ps..][..w].iter_mut().zip(&q[y * qs..][..w]) {
            *a = bi_sample(*a, *b, w0, w1);
        }
    }
}

/// # Safety
/// AVX2; `p` and `q` are valid for `h` rows of `w` bytes at their strides; `h` is even
/// and non-zero, `w` is 4, 8 or 16; both weights fit a signed byte and sum to 64.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn bi_weight_onto_avx2(mut p: *mut u8, ps: usize, mut q: *const u8, qs: usize, w: usize, h: usize, w0: i32, w1: i32) {
    use std::arch::x86_64::*;
    use crate::pack::{packus128_vex, packus256};
    let wv = _mm256_set1_epi16(((w0 & 0xFF) | (w1 << 8)) as i16);
    let k = _mm256_set1_epi16(512);
    let (wx, kx) = (_mm256_castsi256_si128(wv), _mm256_castsi256_si128(k));
    let f = |a: __m128i, b: __m128i| {
        let l = _mm_mulhrs_epi16(_mm_maddubs_epi16(_mm_unpacklo_epi8(a, b), wx), kx);
        let h = _mm_mulhrs_epi16(_mm_maddubs_epi16(_mm_unpackhi_epi8(a, b), wx), kx);
        packus128_vex(l, h)
    };
    let mut n = h / 2;
    // Two rows per pass.
    loop {
        let (p1, q1) = (p.add(ps), q.add(qs));
        match w {
            16 => {
                let two = |x: *const u8, y: *const u8| {
                    let v = _mm256_castsi128_si256(_mm_loadu_si128(x as *const __m128i));
                    _mm256_inserti128_si256::<1>(v, _mm_loadu_si128(y as *const __m128i))
                };
                let (a, b) = (two(p, p1), two(q, q1));
                let l = _mm256_mulhrs_epi16(_mm256_maddubs_epi16(_mm256_unpacklo_epi8(a, b), wv), k);
                let h = _mm256_mulhrs_epi16(_mm256_maddubs_epi16(_mm256_unpackhi_epi8(a, b), wv), k);
                let o = packus256(l, h);
                _mm_storeu_si128(p as *mut __m128i, _mm256_castsi256_si128(o));
                _mm_storeu_si128(p1 as *mut __m128i, _mm256_extracti128_si256::<1>(o));
            }
            8 => {
                let two = |x: *const u8, y: *const u8| _mm_castpd_si128(crate::pack::loadh_pd(crate::pack::load_sd(x as *const f64), y as *const f64));
                let o = _mm_castsi128_pd(f(two(p, p1), two(q, q1)));
                crate::pack::storel_pd(p as *mut f64, o);
                crate::pack::storeh_pd(p1 as *mut f64, o);
            }
            _ => {
                let two = |x: *const u8, y: *const u8| {
                    let v = _mm_cvtsi32_si128((x as *const i32).read_unaligned());
                    _mm_insert_epi32::<1>(v, (y as *const i32).read_unaligned())
                };
                let (a, b) = (two(p, p1), two(q, q1));
                let v = _mm_mulhrs_epi16(_mm_maddubs_epi16(_mm_unpacklo_epi8(a, b), wx), kx);
                let o = packus128_vex(v, v);
                (p as *mut i32).write_unaligned(_mm_cvtsi128_si32(o));
                (p1 as *mut i32).write_unaligned(_mm_extract_epi32::<1>(o));
            }
        }
        n -= 1;
        if n == 0 {
            break;
        }
        p = p1.add(ps);
        q = q1.add(qs);
    }
}

/// # Safety
/// AVX2; `p` and `q` are valid for `n` bytes, `n` a multiple of 16; both weights fit
/// a signed byte and sum to 64.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn bi_weight_avx2(p: *mut u8, q: *const u8, n: usize, w0: i32, w1: i32) {
    use std::arch::x86_64::*;
    use crate::pack::{packus128_vex, packus256};
    let w = _mm256_set1_epi16(((w0 & 0xFF) | (w1 << 8)) as i16);
    let k = _mm256_set1_epi16(512);
    let mut i = 0;
    // Interleave and pack both work within 128-bit lanes, so no lane fix-up.
    while i + 32 <= n {
        let a = _mm256_loadu_si256(p.add(i) as *const __m256i);
        let b = _mm256_loadu_si256(q.add(i) as *const __m256i);
        let l = _mm256_mulhrs_epi16(_mm256_maddubs_epi16(_mm256_unpacklo_epi8(a, b), w), k);
        let h = _mm256_mulhrs_epi16(_mm256_maddubs_epi16(_mm256_unpackhi_epi8(a, b), w), k);
        _mm256_storeu_si256(p.add(i) as *mut __m256i, packus256(l, h));
        i += 32;
    }
    if i < n {
        let (w, k) = (_mm256_castsi256_si128(w), _mm256_castsi256_si128(k));
        let a = _mm_loadu_si128(p.add(i) as *const __m128i);
        let b = _mm_loadu_si128(q.add(i) as *const __m128i);
        let l = _mm_mulhrs_epi16(_mm_maddubs_epi16(_mm_unpacklo_epi8(a, b), w), k);
        let h = _mm_mulhrs_epi16(_mm_maddubs_epi16(_mm_unpackhi_epi8(a, b), w), k);
        _mm_storeu_si128(p.add(i) as *mut __m128i, packus128_vex(l, h));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, mut s: u32) -> Vec<u8> {
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                // Extremes are where 16 bits could run out: weight them up.
                match s >> 29 {
                    0 => 0,
                    1 => 255,
                    _ => (s >> 16) as u8,
                }
            })
            .collect()
    }

    /// Every legal weight and denominator, with the extreme and a middle offset,
    /// plus weights far outside the legal range (the scalar fallback).
    #[test]
    fn weight_rows_matches_scalar() {
        for (width, stride, rows) in [(16, 16, 16), (16, 16, 8), (8, 16, 8), (8, 8, 8), (4, 16, 4), (4, 8, 4), (4, 8, 2), (2, 8, 2), (8, 8, 3)] {
            // Exact-length buffer: the last row ends at the last byte.
            let src = noise((rows - 1) * stride + width, (width * 31 + stride) as u32);
            for denom in (0..=7).step_by(if cfg!(miri) { 7 } else { 1 }) {
                for w in (-128..=128).step_by(if cfg!(miri) { 128 } else { 1 }).chain([-4000, 129, 700, 1 << 20]) {
                    for o in [-128, -3, 0, 127, 128, 9000] {
                        let (mut a, mut b) = (src.clone(), src.clone());
                        weight_rows(&mut a, stride, width, rows, w, o, denom);
                        weight_rows_scalar(&mut b, stride, width, rows, w, o, denom);
                        assert_eq!(a, b, "{width}x{rows}/{stride} w={w} o={o} d={denom}");
                    }
                }
            }
        }
    }

    /// The strided form, at every block shape; buffers end at their last sample.
    #[test]
    fn bi_weight_onto_matches_scalar() {
        for (w, h) in [(16, 16), (16, 8), (8, 16), (8, 8), (8, 4), (4, 8), (4, 4), (4, 2), (2, 4), (2, 2)] {
            for (ps, qs) in [(w, w), (37, 16)] {
                let (p, q) = (noise((h - 1) * ps + w, 7 + w as u32), noise((h - 1) * qs + w, 90 + h as u32));
                for w1 in (-64..=128).step_by(if cfg!(miri) { 64 } else { 1 }) {
                    let w0 = 64 - w1;
                    let (mut a, mut b) = (p.clone(), p.clone());
                    bi_weight_onto(&mut a, ps, &q, qs, w, h, w0, w1);
                    for y in 0..h {
                        for x in 0..w {
                            b[y * ps + x] = bi_sample(p[y * ps + x], q[y * qs + x], w0, w1);
                        }
                    }
                    assert_eq!(a, b, "{w}x{h} w1={w1} ps={ps}");
                }
            }
        }
    }

    /// Every weight pair the implicit derivation can return, at every block size.
    #[test]
    fn bi_weight_matches_scalar() {
        for n in [4usize, 8, 16, 32, 48, 64, 128, 256] {
            let (p, q) = (noise(n, 7 + n as u32), noise(n, 1000 + n as u32));
            for w1 in (-64..=128).step_by(if cfg!(miri) { 64 } else { 1 }) {
                let w0 = 64 - w1;
                let mut a = p.clone();
                bi_weight(&mut a, &q, w0, w1);
                let b: Vec<u8> = p.iter().zip(&q).map(|(&x, &y)| bi_sample(x, y, w0, w1)).collect();
                assert_eq!(a, b, "n={n} w1={w1}");
            }
        }
    }
}
