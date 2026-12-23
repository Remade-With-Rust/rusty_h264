//! Eighth-pel **chroma** bilinear motion compensation — portable SIMD.
//!
//! First kernel of the rip-ASM campaign (`docs/add_SIMD_rip_ASM.md`, Phase 1). It
//! replaces openh264's `McChromaWidthEq8_sse2` / `McChromaWidthEq4_mmx` with Rust
//! intrinsics, and is the proving ground for the portable layer: one scalar reference,
//! one x86-64 SSE2 path, one aarch64 NEON path, all three bit-identical by test.
//!
//! ## The operation
//!
//! H.264 §8.4.2.2.2. With fractional position `(fx, fy)` in eighth-pels, the weights
//! are `wa=(8-fx)(8-fy)`, `wb=fx(8-fy)`, `wc=(8-fx)fy`, `wd=fx*fy`, and
//!
//! ```text
//! dst[y][x] = (wa*S[y][x] + wb*S[y][x+1] + wc*S[y+1][x] + wd*S[y+1][x+1] + 32) >> 6
//! ```
//!
//! **The weights sum to exactly 64**, so the accumulator maxes at `64*255 + 32 = 16352`
//! — comfortably inside `u16`. That is what makes the whole kernel 16-bit and is why no
//! widening to 32-bit is needed anywhere.
//!
//! On NEON the `+32 >> 6` is a single rounding-narrow (`vrshrn_n_u16::<6>`), which both
//! rounds and narrows to `u8`; the maximum result is exactly 255 so the truncating
//! narrow cannot lose a value. x86 has no rounding shift, so it adds 32 explicitly.
//!
//! ## Why width 4 does not reuse the width-8 code
//!
//! The 4-wide caller only guarantees **5** readable bytes per row (`src_stride >= 5`),
//! so an 8-byte vector load would read up to 3 bytes past the tile on the final row.
//! The 4-wide path therefore loads exactly 4 bytes at a time via unaligned `u32` reads.
//! This is a real constraint from the call site, not caution: `mc_chroma_w4` is fed a
//! `(bw+1)`-wide clamped halo.

/// Scalar reference. The oracle every SIMD path is tested against, and the fallback on
/// architectures with no specialised path. Kept forever, not temporarily.
#[cfg(any(test, not(target_arch = "x86_64")))]
#[inline]
fn mc_chroma_scalar(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    abcd: &[u8; 4],
    width: usize,
    height: usize,
) {
    let (wa, wb, wc, wd) = (
        abcd[0] as u32,
        abcd[1] as u32,
        abcd[2] as u32,
        abcd[3] as u32,
    );
    for y in 0..height {
        let s0 = y * src_stride;
        let s1 = s0 + src_stride;
        for x in 0..width {
            let v = wa * src[s0 + x] as u32
                + wb * src[s0 + x + 1] as u32
                + wc * src[s1 + x] as u32
                + wd * src[s1 + x + 1] as u32;
            dst[y * dst_stride + x] = ((v + 32) >> 6) as u8;
        }
    }
}

/// # Safety
/// The CPU has SSSE3, and the bounds `mc_chroma_w8` asserts hold.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "ssse3")]
unsafe fn mc_chroma_w8_ssse3(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    abcd: &[u8; 4],
    height: usize,
) {
    use std::arch::x86_64::*;
    use crate::pack::packus128;
    // `pmaddubsw` form (kernel round 2026-09-05): the two source rows of the
    // bilinear tap are INTERLEAVED as byte pairs (x[i], x[i+1]) and multiplied
    // by the (wa, wb) / (wc, wd) weight pairs in one op each -- 2 madds + 1 add
    // replace 4 `pmullw` + 3 adds and the four zero-extensions. Exact: every
    // pair sum is <= 255 * 64 = 16320 (weights sum to 64), so the i16 result
    // never saturates. ROW REUSE: row y+1 is loaded once and carried as next
    // iteration's top row. `(v + 32) >> 6` is `pmulhrsw(v, 512)` exactly for
    // v in 0..=16320.
    let wab = _mm_set1_epi16(abcd[0] as i16 | ((abcd[1] as i16) << 8));
    let wcd = _mm_set1_epi16(abcd[2] as i16 | ((abcd[3] as i16) << 8));
    let k512 = _mm_set1_epi16(512);
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();
    let pair = |r: *const u8| -> __m128i {
        _mm_unpacklo_epi8(_mm_loadl_epi64(r as *const __m128i), _mm_loadl_epi64(r.add(1) as *const __m128i))
    };
    let mut ab = pair(sp);
    for y in 0..height {
        let cd = pair(crate::rows::at(sp, y + 1, src_stride));
        let v = _mm_add_epi16(_mm_maddubs_epi16(ab, wab), _mm_maddubs_epi16(cd, wcd));
        let r = _mm_mulhrs_epi16(v, k512);
        _mm_storel_epi64(crate::rows::at(dp, y, dst_stride) as *mut __m128i, packus128(r, r));
        ab = cd;
    }
}

/// # Safety
/// The bounds `mc_chroma_w8` asserts hold. SSE2 is the x86-64 baseline.
#[cfg(target_arch = "x86_64")]
unsafe fn mc_chroma_w8_sse2(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    abcd: &[u8; 4],
    height: usize,
) {
    use std::arch::x86_64::*;
    use crate::pack::packus128;
    // SSE2: zero-extend the four taps and `pmullw` them. Same arithmetic,
    // same result (every product and sum is exact in i16; see above).
    let z = _mm_setzero_si128();
    let (wa, wb) = (_mm_set1_epi16(abcd[0] as i16), _mm_set1_epi16(abcd[1] as i16));
    let (wc, wd) = (_mm_set1_epi16(abcd[2] as i16), _mm_set1_epi16(abcd[3] as i16));
    let k32 = _mm_set1_epi16(32);
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();
    let ld = |r: *const u8| -> __m128i { _mm_unpacklo_epi8(_mm_loadl_epi64(r as *const __m128i), z) };
    for y in 0..height {
        let r0 = crate::rows::at(sp, y, src_stride);
        let r1 = crate::rows::at(sp, y + 1, src_stride);
        let v = _mm_add_epi16(
            _mm_add_epi16(_mm_mullo_epi16(ld(r0), wa), _mm_mullo_epi16(ld(r0.add(1)), wb)),
            _mm_add_epi16(_mm_mullo_epi16(ld(r1), wc), _mm_mullo_epi16(ld(r1.add(1)), wd)),
        );
        let r = _mm_srli_epi16::<6>(_mm_add_epi16(v, k32));
        _mm_storel_epi64(crate::rows::at(dp, y, dst_stride) as *mut __m128i, packus128(r, r));
    }
}

/// # Safety
/// The CPU has SSSE3, and the bounds `mc_chroma_w4` asserts hold.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "ssse3")]
unsafe fn mc_chroma_w4_ssse3(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    abcd: &[u8; 4],
    height: usize,
) {
    use std::arch::x86_64::*;
    use crate::pack::packus128;
    // Same `pmaddubsw` + row-reuse shape as w8; 4-byte loads keep the read
    // inside the 5-byte-per-row guarantee.
    let wab = _mm_set1_epi16(abcd[0] as i16 | ((abcd[1] as i16) << 8));
    let wcd = _mm_set1_epi16(abcd[2] as i16 | ((abcd[3] as i16) << 8));
    let k512 = _mm_set1_epi16(512);
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();
    let pair = |r: *const u8| -> __m128i {
        _mm_unpacklo_epi8(
            _mm_cvtsi32_si128(r.cast::<u32>().read_unaligned() as i32),
            _mm_cvtsi32_si128(r.add(1).cast::<u32>().read_unaligned() as i32),
        )
    };
    let mut ab = pair(sp);
    for y in 0..height {
        let cd = pair(crate::rows::at(sp, y + 1, src_stride));
        let v = _mm_add_epi16(_mm_maddubs_epi16(ab, wab), _mm_maddubs_epi16(cd, wcd));
        let r = _mm_mulhrs_epi16(v, k512);
        let packed = packus128(r, r);
        crate::rows::at(dp, y, dst_stride).cast::<u32>().write_unaligned(_mm_cvtsi128_si32(packed) as u32);
        ab = cd;
    }
}

/// # Safety
/// The bounds `mc_chroma_w4` asserts hold. SSE2 is the x86-64 baseline.
#[cfg(target_arch = "x86_64")]
unsafe fn mc_chroma_w4_sse2(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    abcd: &[u8; 4],
    height: usize,
) {
    use std::arch::x86_64::*;
    use crate::pack::packus128;
    let z = _mm_setzero_si128();
    let (wa, wb) = (_mm_set1_epi16(abcd[0] as i16), _mm_set1_epi16(abcd[1] as i16));
    let (wc, wd) = (_mm_set1_epi16(abcd[2] as i16), _mm_set1_epi16(abcd[3] as i16));
    let k32 = _mm_set1_epi16(32);
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();
    // 4-byte loads: the 4-wide caller guarantees only 5 readable bytes a row.
    let ld = |r: *const u8| -> __m128i {
        _mm_unpacklo_epi8(_mm_cvtsi32_si128(r.cast::<u32>().read_unaligned() as i32), z)
    };
    for y in 0..height {
        let r0 = crate::rows::at(sp, y, src_stride);
        let r1 = crate::rows::at(sp, y + 1, src_stride);
        let v = _mm_add_epi16(
            _mm_add_epi16(_mm_mullo_epi16(ld(r0), wa), _mm_mullo_epi16(ld(r0.add(1)), wb)),
            _mm_add_epi16(_mm_mullo_epi16(ld(r1), wc), _mm_mullo_epi16(ld(r1.add(1)), wd)),
        );
        let r = _mm_srli_epi16::<6>(_mm_add_epi16(v, k32));
        let packed = packus128(r, r);
        crate::rows::at(dp, y, dst_stride).cast::<u32>().write_unaligned(_mm_cvtsi128_si32(packed) as u32);
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn mc_chroma_w8_neon(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    abcd: &[u8; 4],
    height: usize,
) {
    use std::arch::aarch64::*;
    let (wa, wb) = (abcd[0] as u16, abcd[1] as u16);
    let (wc, wd) = (abcd[2] as u16, abcd[3] as u16);
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();
    for y in 0..height {
        let r0 = crate::rows::at(sp, y, src_stride);
        let r1 = r0.add(src_stride);
        let mut v = vmulq_n_u16(vmovl_u8(vld1_u8(r0)), wa);
        v = vmlaq_n_u16(v, vmovl_u8(vld1_u8(r0.add(1))), wb);
        v = vmlaq_n_u16(v, vmovl_u8(vld1_u8(r1)), wc);
        v = vmlaq_n_u16(v, vmovl_u8(vld1_u8(r1.add(1))), wd);
        // rounding shift-right by 6 AND narrow to u8 in one op: (v + 32) >> 6.
        // Max is 16352 >> 6 == 255, so the truncating narrow cannot clip.
        vst1_u8(crate::rows::at(dp, y, dst_stride), vrshrn_n_u16::<6>(v));
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn mc_chroma_w4_neon(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    abcd: &[u8; 4],
    height: usize,
) {
    use std::arch::aarch64::*;
    let (wa, wb) = (abcd[0] as u16, abcd[1] as u16);
    let (wc, wd) = (abcd[2] as u16, abcd[3] as u16);
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();
    // 4 readable bytes only (see module docs) -> load via u32 lane, not vld1_u8.
    let ld4 = |p: *const u8| -> uint16x8_t {
        let w = p.cast::<u32>().read_unaligned();
        vmovl_u8(vreinterpret_u8_u32(vdup_n_u32(w)))
    };
    for y in 0..height {
        let r0 = crate::rows::at(sp, y, src_stride);
        let r1 = r0.add(src_stride);
        let mut v = vmulq_n_u16(ld4(r0), wa);
        v = vmlaq_n_u16(v, ld4(r0.add(1)), wb);
        v = vmlaq_n_u16(v, ld4(r1), wc);
        v = vmlaq_n_u16(v, ld4(r1.add(1)), wd);
        let narrowed = vrshrn_n_u16::<6>(v);
        let out = vget_lane_u32::<0>(vreinterpret_u32_u8(narrowed));
        crate::rows::at(dp, y, dst_stride).cast::<u32>().write_unaligned(out);
    }
}

/// Both chroma planes, 8 wide, AVX2 (vein D8): Cb in lane 0, Cr in lane 1.
///
/// The planes share the weights, the stride and the height, and an 8-sample row
/// fills half a register. Each source row is one 16-byte load per plane and one
/// in-lane shuffle into (x[i], x[i+1]) pairs; the arithmetic is
/// `mc_chroma_w8_ssse3`'s; two output rows share one pack.
///
/// # Safety
/// The CPU has AVX2; `height` is even; each source holds `height` rows at
/// `ss` plus 16 bytes, each destination `height - 1` rows at `ds` plus 8.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn mc_chroma_pair_w8_avx2(
    su: &[u8],
    sv: &[u8],
    ss: usize,
    du: &mut [u8],
    dv: &mut [u8],
    ds: usize,
    abcd: &[u8; 4],
    height: usize,
) {
    use std::arch::x86_64::*;
    use crate::pack::packus256;
    let wab = _mm256_set1_epi16(abcd[0] as i16 | ((abcd[1] as i16) << 8));
    let wcd = _mm256_set1_epi16(abcd[2] as i16 | ((abcd[3] as i16) << 8));
    let k512 = _mm256_set1_epi16(512);
    let pairs = _mm256_setr_epi8(
        0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, //
        0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8,
    );
    let (mut u, mut v) = (su.as_ptr(), sv.as_ptr());
    let (mut pu, mut pv) = (du.as_mut_ptr(), dv.as_mut_ptr());
    let row = |u: *const u8, v: *const u8| -> __m256i {
        let x = _mm256_castsi128_si256(_mm_loadu_si128(u as *const __m128i));
        let x = _mm256_inserti128_si256::<1>(x, _mm_loadu_si128(v as *const __m128i));
        _mm256_shuffle_epi8(x, pairs)
    };
    let tap = |a: __m256i, b: __m256i| {
        let s = _mm256_add_epi16(_mm256_maddubs_epi16(a, wab), _mm256_maddubs_epi16(b, wcd));
        _mm256_mulhrs_epi16(s, k512)
    };
    let mut r0 = row(u, v);
    for _ in 0..height / 2 {
        let r1 = row(u.add(ss), v.add(ss));
        u = crate::rows::at(u, 2, ss);
        v = crate::rows::at(v, 2, ss);
        let r2 = row(u, v);
        let o = packus256(tap(r0, r1), tap(r1, r2));
        r0 = r2;
        let (ou, ov) = (_mm256_castsi256_si128(o), _mm256_extracti128_si256::<1>(o));
        _mm_storel_epi64(pu as *mut __m128i, ou);
        crate::pack::storeh_pd(pu.add(ds) as *mut f64, _mm_castsi128_pd(ou));
        _mm_storel_epi64(pv as *mut __m128i, ov);
        crate::pack::storeh_pd(pv.add(ds) as *mut f64, _mm_castsi128_pd(ov));
        pu = pu.wrapping_add(2 * ds);
        pv = pv.wrapping_add(2 * ds);
    }
}

/// Both chroma planes, 4 wide, SSE4.1: Cb in the low half, Cr in the high half.
///
/// # Safety
/// The CPU has SSE4.1; `height` is even; each source holds `height` rows at
/// `ss` plus 8 bytes, each destination `height - 1` rows at `ds` plus 4.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
unsafe fn mc_chroma_pair_w4_sse41(
    su: &[u8],
    sv: &[u8],
    ss: usize,
    du: &mut [u8],
    dv: &mut [u8],
    ds: usize,
    abcd: &[u8; 4],
    height: usize,
) {
    use std::arch::x86_64::*;
    use crate::pack::packus128;
    let wab = _mm_set1_epi16(abcd[0] as i16 | ((abcd[1] as i16) << 8));
    let wcd = _mm_set1_epi16(abcd[2] as i16 | ((abcd[3] as i16) << 8));
    let k512 = _mm_set1_epi16(512);
    let pairs = _mm_setr_epi8(0, 1, 1, 2, 2, 3, 3, 4, 8, 9, 9, 10, 10, 11, 11, 12);
    let (mut u, mut v) = (su.as_ptr(), sv.as_ptr());
    let (mut pu, mut pv) = (du.as_mut_ptr(), dv.as_mut_ptr());
    let row = |u: *const u8, v: *const u8| -> __m128i {
        let x = _mm_castsi128_pd(_mm_loadl_epi64(u as *const __m128i));
        _mm_shuffle_epi8(_mm_castpd_si128(crate::pack::loadh_pd(x, v as *const f64)), pairs)
    };
    let tap = |a: __m128i, b: __m128i| {
        let s = _mm_add_epi16(_mm_maddubs_epi16(a, wab), _mm_maddubs_epi16(b, wcd));
        _mm_mulhrs_epi16(s, k512)
    };
    let mut r0 = row(u, v);
    for _ in 0..height / 2 {
        let r1 = row(u.add(ss), v.add(ss));
        u = crate::rows::at(u, 2, ss);
        v = crate::rows::at(v, 2, ss);
        let r2 = row(u, v);
        // [Cb row y | Cr row y | Cb row y+1 | Cr row y+1]
        let o = packus128(tap(r0, r1), tap(r1, r2));
        r0 = r2;
        pu.cast::<i32>().write_unaligned(_mm_cvtsi128_si32(o));
        pv.cast::<i32>().write_unaligned(_mm_extract_epi32::<1>(o));
        pu.add(ds).cast::<i32>().write_unaligned(_mm_extract_epi32::<2>(o));
        pv.add(ds).cast::<i32>().write_unaligned(_mm_extract_epi32::<3>(o));
        pu = pu.wrapping_add(2 * ds);
        pv = pv.wrapping_add(2 * ds);
    }
}

/// [`mc_chroma_w8`] on both planes. One call where the CPU and the window allow
/// the paired form (its row loads are 16 bytes wide, so the last rows of a plane
/// may not); two single-plane calls otherwise. Same samples either way.
pub fn mc_chroma_pair_w8(
    su: &[u8],
    sv: &[u8],
    src_stride: usize,
    du: &mut [u8],
    dv: &mut [u8],
    dst_stride: usize,
    abcd: &[u8; 4],
    height: usize,
) {
    #[cfg(target_arch = "x86_64")]
    {
        let (need, room) = (height * src_stride + 16, (height.max(1) - 1) * dst_stride + 8);
        if (cfg!(target_feature = "avx2") || std::is_x86_feature_detected!("avx2"))
            && height & 1 == 0
            && su.len() >= need
            && sv.len() >= need
            && du.len() >= room
            && dv.len() >= room
        {
            crate::census::MC_CHROMA_W8.base();
            // SAFETY: AVX2 and every bound the kernel documents were just tested.
            unsafe { mc_chroma_pair_w8_avx2(su, sv, src_stride, du, dv, dst_stride, abcd, height) };
            return;
        }
    }
    mc_chroma_w8(su, src_stride, du, dst_stride, abcd, height);
    mc_chroma_w8(sv, src_stride, dv, dst_stride, abcd, height);
}

/// [`mc_chroma_w4`] on both planes; see [`mc_chroma_pair_w8`].
pub fn mc_chroma_pair_w4(
    su: &[u8],
    sv: &[u8],
    src_stride: usize,
    du: &mut [u8],
    dv: &mut [u8],
    dst_stride: usize,
    abcd: &[u8; 4],
    height: usize,
) {
    #[cfg(target_arch = "x86_64")]
    {
        let (need, room) = (height * src_stride + 8, (height.max(1) - 1) * dst_stride + 4);
        if (cfg!(target_feature = "sse4.1") || std::is_x86_feature_detected!("sse4.1"))
            && height & 1 == 0
            && su.len() >= need
            && sv.len() >= need
            && du.len() >= room
            && dv.len() >= room
        {
            crate::census::MC_CHROMA_W4.base();
            // SAFETY: SSE4.1 and every bound the kernel documents were just tested.
            unsafe { mc_chroma_pair_w4_sse41(su, sv, src_stride, du, dv, dst_stride, abcd, height) };
            return;
        }
    }
    mc_chroma_w4(su, src_stride, du, dst_stride, abcd, height);
    mc_chroma_w4(sv, src_stride, dv, dst_stride, abcd, height);
}

/// Eighth-pel chroma bilinear MC, **8 pixels wide**, `height` rows.
///
/// Reads a 9×(height+1) tile from `src`; writes 8×height to `dst`.
pub fn mc_chroma_w8(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    abcd: &[u8; 4],
    height: usize,
) {
    // Row `height` is read as well as the `height` rows written.
    assert!(src_stride >= 9 && crate::rows::fit2((src.len(), src_stride), (src.len(), src_stride), height, 9));
    assert!(crate::rows::fit2((dst.len(), dst_stride), (dst.len(), dst_stride), height.wrapping_sub(1), 8));
    #[cfg(target_arch = "x86_64")]
    {
        // `pmaddubsw` / `pmulhrsw` are SSSE3: checked here unless the build already
        // requires it. Before 0.18.1 they ran unchecked, an illegal instruction on a
        // CPU without them.
        if cfg!(target_feature = "ssse3") || std::is_x86_feature_detected!("ssse3") {
            // SAFETY: bounds asserted above, SSSE3 tested on the line above.
            unsafe { mc_chroma_w8_ssse3(src, src_stride, dst, dst_stride, abcd, height) };
        } else {
            // SAFETY: bounds asserted above; SSE2 is the baseline.
            unsafe { mc_chroma_w8_sse2(src, src_stride, dst, dst_stride, abcd, height) };
        }
        crate::census::MC_CHROMA_W8.base();
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            // SAFETY: as above; neon is present.
            unsafe { mc_chroma_w8_neon(src, src_stride, dst, dst_stride, abcd, height) };
            crate::census::MC_CHROMA_W8.base();
            return;
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        crate::census::MC_CHROMA_W8.scalar();
        mc_chroma_scalar(src, src_stride, dst, dst_stride, abcd, 8, height);
    }
}

/// Eighth-pel chroma bilinear MC, **4 pixels wide**, `height` rows.
///
/// Reads a 5×(height+1) tile from `src`; writes 4×height to `dst`.
pub fn mc_chroma_w4(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    abcd: &[u8; 4],
    height: usize,
) {
    assert!(src_stride >= 5 && src.len() >= height * src_stride + 5);
    assert!(dst.len() >= (height - 1) * dst_stride + 4);
    #[cfg(target_arch = "x86_64")]
    {
        // `pmaddubsw` / `pmulhrsw` are SSSE3: checked here unless the build already
        // requires it. Before 0.18.1 they ran unchecked, an illegal instruction on a
        // CPU without them.
        if cfg!(target_feature = "ssse3") || std::is_x86_feature_detected!("ssse3") {
            // SAFETY: bounds asserted above, SSSE3 tested on the line above.
            unsafe { mc_chroma_w4_ssse3(src, src_stride, dst, dst_stride, abcd, height) };
        } else {
            // SAFETY: bounds asserted above; SSE2 is the baseline.
            unsafe { mc_chroma_w4_sse2(src, src_stride, dst, dst_stride, abcd, height) };
        }
        crate::census::MC_CHROMA_W4.base();
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            // SAFETY: as above.
            unsafe { mc_chroma_w4_neon(src, src_stride, dst, dst_stride, abcd, height) };
            crate::census::MC_CHROMA_W4.base();
            return;
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        crate::census::MC_CHROMA_W4.scalar();
        mc_chroma_scalar(src, src_stride, dst, dst_stride, abcd, 4, height);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pseudo-random fill — no dev-dependency, reproducible failures.
    fn fill(buf: &mut [u8], mut seed: u32) {
        for b in buf.iter_mut() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *b = (seed >> 24) as u8;
        }
    }

    /// Every legal (fx, fy) pair, every legal height, against the scalar oracle.
    /// This is the gate that lets the assembly be deleted.
    #[test]
    fn simd_matches_scalar_w8() {
        for fx in 0..8u32 {
            for fy in 0..8u32 {
                let abcd = [
                    ((8 - fx) * (8 - fy)) as u8,
                    (fx * (8 - fy)) as u8,
                    ((8 - fx) * fy) as u8,
                    (fx * fy) as u8,
                ];
                assert_eq!(abcd.iter().map(|&x| x as u32).sum::<u32>(), 64);
                for &h in &[2usize, 4, 8, 16] {
                    let stride = 16;
                    let mut src = vec![0u8; (h + 2) * stride + 16];
                    fill(&mut src, 0xC0FFEE ^ (fx * 31 + fy));
                    let (mut a, mut b) = (vec![0u8; h * 8], vec![0u8; h * 8]);
                    mc_chroma_w8(&src, stride, &mut a, 8, &abcd, h);
                    mc_chroma_scalar(&src, stride, &mut b, 8, &abcd, 8, h);
                    assert_eq!(a, b, "w8 mismatch fx={fx} fy={fy} h={h}");
                    // The form an older CPU takes.
                    #[cfg(target_arch = "x86_64")]
                    {
                        a.fill(0);
                        // SAFETY: the same bounds as the call above, which asserted them.
                        unsafe { mc_chroma_w8_sse2(&src, stride, &mut a, 8, &abcd, h) };
                        assert_eq!(a, b, "w8 sse2 mismatch fx={fx} fy={fy} h={h}");
                    }
                }
            }
        }
    }

    #[test]
    fn simd_matches_scalar_w4() {
        for fx in 0..8u32 {
            for fy in 0..8u32 {
                let abcd = [
                    ((8 - fx) * (8 - fy)) as u8,
                    (fx * (8 - fy)) as u8,
                    ((8 - fx) * fy) as u8,
                    (fx * fy) as u8,
                ];
                for &h in &[2usize, 4, 8] {
                    let stride = 8;
                    let mut src = vec![0u8; (h + 2) * stride + 8];
                    fill(&mut src, 0xBEEF ^ (fx * 17 + fy));
                    let (mut a, mut b) = (vec![0u8; h * 4], vec![0u8; h * 4]);
                    mc_chroma_w4(&src, stride, &mut a, 4, &abcd, h);
                    mc_chroma_scalar(&src, stride, &mut b, 4, &abcd, 4, h);
                    assert_eq!(a, b, "w4 mismatch fx={fx} fy={fy} h={h}");
                    // The form an older CPU takes.
                    #[cfg(target_arch = "x86_64")]
                    {
                        a.fill(0);
                        // SAFETY: the same bounds as the call above, which asserted them.
                        unsafe { mc_chroma_w4_sse2(&src, stride, &mut a, 4, &abcd, h) };
                        assert_eq!(a, b, "w4 sse2 mismatch fx={fx} fy={fy} h={h}");
                    }
                }
            }
        }
    }

    /// Both paired forms against the scalar oracle, on windows that take the
    /// vector form and on windows one byte short of it, which must fall back.
    #[test]
    fn pairs_match_scalar() {
        for fx in 0..8u32 {
            for fy in 0..8u32 {
                let abcd = [
                    ((8 - fx) * (8 - fy)) as u8,
                    (fx * (8 - fy)) as u8,
                    ((8 - fx) * fy) as u8,
                    (fx * fy) as u8,
                ];
                for &h in &[2usize, 3, 4, 8] {
                    for (w, wide, tight) in [(8usize, 16usize, 9usize), (4, 8, 5)] {
                        for tail in [wide, wide - 1, tight] {
                            let (stride, ds) = (19usize, 11usize);
                            let (mut su, mut sv) = (vec![0u8; h * stride + tail], vec![0u8; h * stride + tail]);
                            fill(&mut su, 0xA11CE ^ (fx * 31 + fy));
                            fill(&mut sv, 0xB0B ^ (fy * 31 + fx));
                            let n = (h - 1) * ds + w;
                            let (mut au, mut av) = (vec![7u8; n], vec![7u8; n]);
                            let (mut bu, mut bv) = (au.clone(), av.clone());
                            if w == 8 {
                                mc_chroma_pair_w8(&su, &sv, stride, &mut au, &mut av, ds, &abcd, h);
                            } else {
                                mc_chroma_pair_w4(&su, &sv, stride, &mut au, &mut av, ds, &abcd, h);
                            }
                            mc_chroma_scalar(&su, stride, &mut bu, ds, &abcd, w, h);
                            mc_chroma_scalar(&sv, stride, &mut bv, ds, &abcd, w, h);
                            assert_eq!((au, av), (bu, bv), "w={w} fx={fx} fy={fy} h={h} tail={tail}");
                        }
                    }
                }
            }
        }
    }

    /// Saturating edges: all-zero and all-255 inputs at the extreme weightings.
    #[test]
    fn simd_matches_scalar_at_extremes() {
        for &v in &[0u8, 255] {
            for abcd in [[64, 0, 0, 0], [0, 64, 0, 0], [0, 0, 0, 64], [16, 16, 16, 16]] {
                let (h, stride) = (8usize, 16usize);
                let src = vec![v; (h + 2) * stride + 16];
                let (mut a, mut b) = (vec![0u8; h * 8], vec![0u8; h * 8]);
                mc_chroma_w8(&src, stride, &mut a, 8, &abcd, h);
                mc_chroma_scalar(&src, stride, &mut b, 8, &abcd, 8, h);
                assert_eq!(a, b, "extreme mismatch v={v} abcd={abcd:?}");
                assert!(a.iter().all(|&x| x == v), "bilinear of a constant must be that constant");
            }
        }
    }
}
