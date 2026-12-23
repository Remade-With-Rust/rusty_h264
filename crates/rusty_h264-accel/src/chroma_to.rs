//! Eighth-pel **chroma** motion compensation of both planes, written straight to strided
//! destinations.
//!
//! The chroma half of [`crate::mc_luma_to`]. The two planes share the vector, the
//! weights and both strides, so one register carries both: Cb and Cr rows 8 wide take a
//! lane each, narrower ones half an `xmm` each. A vector with a whole-sample component
//! uses the one-dimensional form of the filter, which the full weights reduce to.
//!
//! `(wa*a + wb*b + wc*c + wd*d + 32) >> 6` with weights summing to 64 never leaves
//! `i16`, and `pmulhrsw` by 512 is exactly its rounding shift.

/// The formula of the standard, one plane.
#[cfg(any(test, not(target_arch = "x86_64")))]
#[allow(dead_code)]
fn scalar_to(s: &[u8], ss: usize, d: &mut [u8], ds: usize, w: usize, h: usize, fx: u8, fy: u8, avg: bool) {
    let (fx, fy) = (fx as u32, fy as u32);
    for y in 0..h {
        for x in 0..w {
            let at = |r: usize, c: usize| s[r * ss + c] as u32;
            let v = (8 - fx) * (8 - fy) * at(y, x)
                + fx * (8 - fy) * at(y, x + 1)
                + (8 - fx) * fy * at(y + 1, x)
                + fx * fy * at(y + 1, x + 1);
            let (v, o) = ((v + 32) >> 6, &mut d[y * ds + x]);
            *o = if avg { (*o as u32 + v + 1) >> 1 } else { v } as u8;
        }
    }
}

/// Motion-compensate a `w * h` block of both chroma planes into `du` and `dv` at row
/// stride `ds`.
///
/// `su` and `sv` start at the block's integer position, rows `ss` apart; `fx`, `fy` are
/// the eighth-sample fractions, `(0, 0)` being a copy. With `avg` the block is averaged
/// onto what the destinations hold (the second reference of a bi-predicted block).
/// Returns `false`, having written nothing, when the CPU has no AVX2, the shape is not
/// one of H.264's, or a source ends less than 16 bytes into row `h`; the caller then
/// takes the packed kernels.
///
/// # Panics
/// If a destination does not hold `h` rows of `w` samples at `ds`.
#[inline]
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn mc_chroma_to(
    su: &[u8],
    sv: &[u8],
    ss: usize,
    du: &mut [u8],
    dv: &mut [u8],
    ds: usize,
    w: usize,
    h: usize,
    fx: u8,
    fy: u8,
    avg: bool,
) -> bool {
    // Bounded strides (see `rows::stride`): no product below can wrap.
    let (ss, ds) = (crate::rows::stride(ss), crate::rows::stride(ds));
    #[cfg(target_arch = "x86_64")]
    if (cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2"))
        && matches!(w, 2 | 4 | 8)
        && matches!(h, 2 | 4 | 8)
        && su.len().min(sv.len()) >= h * ss + 16
    {
        assert!(du.len().min(dv.len()) >= (h - 1) * ds + w);
        // SAFETY: AVX2 is present. The kernels read at most 16 bytes from the start of
        // rows 0..=h of each source and write `w` bytes in each of `h` rows of each
        // destination: both just checked. `h` is even.
        unsafe {
            let (u, v, pu, pv) = (su.as_ptr(), sv.as_ptr(), du.as_mut_ptr(), dv.as_mut_ptr());
            let (fx, fy) = (fx & 7, fy & 7);
            match (w, avg) {
                (8, false) => avx2::run8::<false>(u, v, ss, pu, pv, ds, h, fx, fy),
                (8, true) => avx2::run8::<true>(u, v, ss, pu, pv, ds, h, fx, fy),
                (4, false) => avx2::run4::<4, false>(u, v, ss, pu, pv, ds, h, fx, fy),
                (4, true) => avx2::run4::<4, true>(u, v, ss, pu, pv, ds, h, fx, fy),
                (_, false) => avx2::run4::<2, false>(u, v, ss, pu, pv, ds, h, fx, fy),
                (_, true) => avx2::run4::<2, true>(u, v, ss, pu, pv, ds, h, fx, fy),
            }
        }
        return true;
    }
    let _ = (su, sv, ss, du, dv, ds, w, h, fx, fy, avg);
    false
}

#[cfg(target_arch = "x86_64")]
#[allow(clippy::too_many_arguments)]
mod avx2 {
    use crate::pack::{packus128_vex, packus256};
    use std::arch::x86_64::*;

    /// Weights of a sample pair as the two bytes `pmaddubsw` reads.
    #[inline(always)]
    fn pair(a: u8, b: u8) -> i16 {
        i16::from_le_bytes([a, b])
    }

    // ---- 8 wide: Cb in lane 0, Cr in lane 1 ----

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn row8(u: *const u8, v: *const u8) -> __m256i {
        let x = _mm256_castsi128_si256(_mm_loadu_si128(u as *const __m128i));
        _mm256_inserti128_si256::<1>(x, _mm_loadu_si128(v as *const __m128i))
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn two_q(a: *const u8, b: *const u8) -> __m128i {
        _mm_castpd_si128(crate::pack::loadh_pd(crate::pack::load_sd(a as *const f64), b as *const f64))
    }

    /// Store rows `y` and `y + 1` of one plane.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn put8<const A: bool>(d: *mut u8, ds: usize, o: __m128i) {
        let e = d.add(ds);
        let o = _mm_castsi128_pd(if A { _mm_avg_epu8(o, two_q(d, e)) } else { o });
        crate::pack::storel_pd(d as *mut f64, o);
        crate::pack::storeh_pd(e as *mut f64, o);
    }

    /// Two filtered rows of both planes, as 16-bit sums, rounded, packed and stored.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn out8<const A: bool>(pu: *mut u8, pv: *mut u8, ds: usize, a: __m256i, b: __m256i) {
        let k = _mm256_set1_epi16(512);
        let o = packus256(_mm256_mulhrs_epi16(a, k), _mm256_mulhrs_epi16(b, k));
        put8::<A>(pu, ds, _mm256_castsi256_si128(o));
        put8::<A>(pv, ds, _mm256_extracti128_si256::<1>(o));
    }

    /// # Safety
    /// See [`super::mc_chroma_to`]; `w` is 8.
    #[inline]
    #[target_feature(enable = "avx2")]
    pub unsafe fn run8<const A: bool>(mut u: *const u8, mut v: *const u8, ss: usize, mut pu: *mut u8, mut pv: *mut u8, ds: usize, h: usize, fx: u8, fy: u8) {
        let ab = _mm256_setr_epi8(
            0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, //
            0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8,
        );
        let mut n = h / 2;
        macro_rules! rows {
            ($body:block) => {
                loop {
                    $body
                    n -= 1;
                    if n == 0 {
                        break;
                    }
                    u = crate::rows::at(u, 2, ss);
                    v = crate::rows::at(v, 2, ss);
                    pu = crate::rows::at(pu, 2, ds);
                    pv = crate::rows::at(pv, 2, ds);
                }
            };
        }
        if fy == 0 {
            if fx == 0 {
                rows!({
                    put8::<A>(pu, ds, two_q(u, u.add(ss)));
                    put8::<A>(pv, ds, two_q(v, v.add(ss)));
                });
                return;
            }
            let w = _mm256_set1_epi16(pair((8 - fx) * 8, fx * 8));
            rows!({
                let a = _mm256_shuffle_epi8(row8(u, v), ab);
                let b = _mm256_shuffle_epi8(row8(u.add(ss), v.add(ss)), ab);
                out8::<A>(pu, pv, ds, _mm256_maddubs_epi16(a, w), _mm256_maddubs_epi16(b, w));
            });
            return;
        }
        let mut r0 = row8(u, v);
        if fx == 0 {
            let w = _mm256_set1_epi16(pair((8 - fy) * 8, fy * 8));
            rows!({
                let r1 = row8(u.add(ss), v.add(ss));
                let r2 = row8(crate::rows::at(u, 2, ss), crate::rows::at(v, 2, ss));
                let a = _mm256_maddubs_epi16(_mm256_unpacklo_epi8(r0, r1), w);
                let b = _mm256_maddubs_epi16(_mm256_unpacklo_epi8(r1, r2), w);
                r0 = r2;
                out8::<A>(pu, pv, ds, a, b);
            });
            return;
        }
        let w0 = _mm256_set1_epi16(pair((8 - fx) * (8 - fy), fx * (8 - fy)));
        let w1 = _mm256_set1_epi16(pair((8 - fx) * fy, fx * fy));
        r0 = _mm256_shuffle_epi8(r0, ab);
        rows!({
            let r1 = _mm256_shuffle_epi8(row8(u.add(ss), v.add(ss)), ab);
            let r2 = _mm256_shuffle_epi8(row8(crate::rows::at(u, 2, ss), crate::rows::at(v, 2, ss)), ab);
            let a = _mm256_add_epi16(_mm256_maddubs_epi16(r0, w0), _mm256_maddubs_epi16(r1, w1));
            let b = _mm256_add_epi16(_mm256_maddubs_epi16(r1, w0), _mm256_maddubs_epi16(r2, w1));
            r0 = r2;
            out8::<A>(pu, pv, ds, a, b);
        });
    }

    // ---- 4 and 2 wide: Cb in the low half, Cr in the high half ----

    /// The four row pieces `[Cb y | Cr y | Cb y+1 | Cr y+1]`, `W` bytes of each.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn put4<const W: usize, const A: bool>(pu: *mut u8, pv: *mut u8, ds: usize, o: __m128i) {
        let (qu, qv) = (pu.add(ds), pv.add(ds));
        if W == 4 {
            let rd = |p: *mut u8| p.cast::<i32>().read_unaligned();
            let o = if A {
                let x = _mm_insert_epi32::<1>(_mm_cvtsi32_si128(rd(pu)), rd(pv));
                _mm_avg_epu8(o, _mm_insert_epi32::<3>(_mm_insert_epi32::<2>(x, rd(qu)), rd(qv)))
            } else {
                o
            };
            pu.cast::<i32>().write_unaligned(_mm_cvtsi128_si32(o));
            pv.cast::<i32>().write_unaligned(_mm_extract_epi32::<1>(o));
            qu.cast::<i32>().write_unaligned(_mm_extract_epi32::<2>(o));
            qv.cast::<i32>().write_unaligned(_mm_extract_epi32::<3>(o));
        } else {
            let rd = |p: *mut u8| p.cast::<u16>().read_unaligned() as i32;
            let o = if A {
                let x = _mm_insert_epi16::<2>(_mm_cvtsi32_si128(rd(pu)), rd(pv));
                _mm_avg_epu8(o, _mm_insert_epi16::<6>(_mm_insert_epi16::<4>(x, rd(qu)), rd(qv)))
            } else {
                o
            };
            pu.cast::<u16>().write_unaligned(_mm_extract_epi16::<0>(o) as u16);
            pv.cast::<u16>().write_unaligned(_mm_extract_epi16::<2>(o) as u16);
            qu.cast::<u16>().write_unaligned(_mm_extract_epi16::<4>(o) as u16);
            qv.cast::<u16>().write_unaligned(_mm_extract_epi16::<6>(o) as u16);
        }
    }

    /// # Safety
    /// See [`super::mc_chroma_to`]; `w` is `W`, 4 or 2.
    #[inline]
    #[target_feature(enable = "avx2")]
    pub unsafe fn run4<const W: usize, const A: bool>(mut u: *const u8, mut v: *const u8, ss: usize, mut pu: *mut u8, mut pv: *mut u8, ds: usize, h: usize, fx: u8, fy: u8) {
        let ab = _mm_setr_epi8(0, 1, 1, 2, 2, 3, 3, 4, 8, 9, 9, 10, 10, 11, 11, 12);
        let k = _mm_set1_epi16(512);
        // One form for every fraction: these blocks are few, and a copy is the filter
        // with all the weight on the sample itself.
        let w0 = _mm_set1_epi16(pair((8 - fx) * (8 - fy), fx * (8 - fy)));
        let w1 = _mm_set1_epi16(pair((8 - fx) * fy, fx * fy));
        let row = |u: *const u8, v: *const u8| _mm_shuffle_epi8(two_q(u, v), ab);
        let tap = |a: __m128i, b: __m128i| _mm_mulhrs_epi16(_mm_add_epi16(_mm_maddubs_epi16(a, w0), _mm_maddubs_epi16(b, w1)), k);
        let mut r0 = row(u, v);
        let mut n = h / 2;
        loop {
            let r1 = row(u.add(ss), v.add(ss));
            u = crate::rows::at(u, 2, ss);
            v = crate::rows::at(v, 2, ss);
            let r2 = row(u, v);
            put4::<W, A>(pu, pv, ds, packus128_vex(tap(r0, r1), tap(r1, r2)));
            r0 = r2;
            n -= 1;
            if n == 0 {
                break;
            }
            pu = crate::rows::at(pu, 2, ds);
            pv = crate::rows::at(pv, 2, ds);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, mut s: u32) -> Vec<u8> {
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                match s >> 29 {
                    0 => 0,
                    1 => 255,
                    _ => (s >> 16) as u8,
                }
            })
            .collect()
    }

    /// Every fraction, shape and store form; the sources end exactly where the entry's
    /// contract says and the destinations at their last sample, with the bytes between
    /// the rows checked too.
    #[test]
    fn matches_scalar() {
        let mut ran = false;
        for (w, h) in [(8, 8), (8, 4), (4, 8), (4, 4), (4, 2), (2, 4), (2, 2)] {
            for (ss, ds) in [(17, 8), (40, 24)] {
                let n = h * ss + 16;
                let (su, sv) = (noise(n, 3 + w as u32), noise(n, 77 + h as u32));
                let room = (h - 1) * ds + w;
                let (bu, bv) = (noise(room, 5), noise(room, 6));
                for (fx, fy, avg) in (0..8).flat_map(|x| (0..8).flat_map(move |y| [(x, y, false), (x, y, true)])) {
                    let (mut au, mut av) = (bu.clone(), bv.clone());
                    if !mc_chroma_to(&su, &sv, ss, &mut au, &mut av, ds, w, h, fx, fy, avg) {
                        continue;
                    }
                    ran = true;
                    let (mut eu, mut ev) = (bu.clone(), bv.clone());
                    scalar_to(&su, ss, &mut eu, ds, w, h, fx, fy, avg);
                    scalar_to(&sv, ss, &mut ev, ds, w, h, fx, fy, avg);
                    assert!(au == eu && av == ev, "{w}x{h} ({fx},{fy}) avg={avg} ss={ss}");
                }
            }
        }
        #[cfg(target_arch = "x86_64")]
        assert_eq!(ran, std::is_x86_feature_detected!("avx2"));
        let _ = ran;
    }

    #[test]
    fn declines_a_short_window() {
        let s = vec![1u8; 8 * 32 + 15];
        let (mut a, mut b) = (vec![9u8; 64], vec![9u8; 64]);
        assert!(!mc_chroma_to(&s, &s, 32, &mut a, &mut b, 8, 8, 8, 3, 3, false));
        assert!(a.iter().chain(&b).all(|&x| x == 9));
    }
}
