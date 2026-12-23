//! `packuswb` as ONE instruction.
//!
//! The standard library no longer binds `_mm_packus_epi16` and `_mm256_packus_epi16`
//! to the instruction: they are written as a clamp to `0..=255` plus a truncation, for
//! LLVM to recognise. As of Rust 1.98 it recognises the truncation, emits the
//! saturating pack for it, and keeps the clamp in front: `pmaxsw`, `pminsw`,
//! `packuswb`, twice per pack of two registers. The pack saturates by itself, so those
//! instructions do nothing. Counted in the decoder: 1.2 to 1.4 % of everything it
//! executes on 720p streams, spread over every kernel that ends in a pack.
//!
//! These helpers name the instruction. Same result as the intrinsics on every input,
//! which `matches_intrinsics` checks for all 65536 values of a lane.

use std::arch::x86_64::*;

/// `_mm256_packus_epi16`.
///
/// # Safety
/// AVX2.
#[inline]
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn packus256(a: __m256i, b: __m256i) -> __m256i {
    #[cfg(miri)]
    return _mm256_packus_epi16(a, b);
    #[cfg(not(miri))]
    {
        let r: __m256i;
        core::arch::asm!(
            "vpackuswb {r}, {a}, {b}",
            r = lateout(ymm_reg) r, a = in(ymm_reg) a, b = in(ymm_reg) b,
            options(pure, nomem, nostack, preserves_flags)
        );
        r
    }
}

/// `_mm256_packs_epi16`: the signed pack is written, and emitted, the same way.
///
/// # Safety
/// AVX2.
#[inline]
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn packs256(a: __m256i, b: __m256i) -> __m256i {
    #[cfg(miri)]
    return _mm256_packs_epi16(a, b);
    #[cfg(not(miri))]
    {
        let r: __m256i;
        core::arch::asm!(
            "vpacksswb {r}, {a}, {b}",
            r = lateout(ymm_reg) r, a = in(ymm_reg) a, b = in(ymm_reg) b,
            options(pure, nomem, nostack, preserves_flags)
        );
        r
    }
}

/// `_mm_packus_epi16` inside a function compiled for AVX or above.
///
/// # Safety
/// AVX.
#[inline]
#[target_feature(enable = "avx")]
pub(crate) unsafe fn packus128_vex(a: __m128i, b: __m128i) -> __m128i {
    #[cfg(miri)]
    return _mm_packus_epi16(a, b);
    #[cfg(not(miri))]
    {
        let r: __m128i;
        core::arch::asm!(
            "vpackuswb {r}, {a}, {b}",
            r = lateout(xmm_reg) r, a = in(xmm_reg) a, b = in(xmm_reg) b,
            options(pure, nomem, nostack, preserves_flags)
        );
        r
    }
}

/// `_mm_packus_epi16` inside a function compiled below AVX: the encoding follows the
/// build, so a legacy form never lands between VEX instructions.
#[inline(always)]
pub(crate) fn packus128(a: __m128i, b: __m128i) -> __m128i {
    #[cfg(target_feature = "avx")]
    // SAFETY: AVX is part of this build's baseline.
    return unsafe { packus128_vex(a, b) };
    #[cfg(all(miri, not(target_feature = "avx")))]
    // SAFETY: SSE2 is part of x86-64.
    return unsafe { _mm_packus_epi16(a, b) };
    #[cfg(all(not(miri), not(target_feature = "avx")))]
    {
        let r: __m128i;
        // SAFETY: SSE2 is part of x86-64; the instruction touches these registers only.
        unsafe {
            core::arch::asm!(
                "packuswb {r}, {b}",
                r = inlateout(xmm_reg) a => r, b = in(xmm_reg) b,
                options(pure, nomem, nostack, preserves_flags)
            )
        };
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_intrinsics() {
        let avx2 = std::is_x86_feature_detected!("avx2");
        for base in (0..=u16::MAX).step_by(8) {
            let v: [i16; 16] = core::array::from_fn(|i| base.wrapping_add(i as u16) as i16);
            let w: [i16; 16] = core::array::from_fn(|i| v[15 - i].wrapping_mul(-7));
            // SAFETY: fixed-size arrays of 32 bytes; AVX2 is tested before its use.
            unsafe {
                let (a, b) = (_mm_loadu_si128(v.as_ptr().cast()), _mm_loadu_si128(w.as_ptr().cast()));
                let eq = |x: __m128i, y: __m128i| _mm_movemask_epi8(_mm_cmpeq_epi8(x, y)) == 0xFFFF;
                let want = _mm_packus_epi16(a, b);
                assert!(eq(packus128(a, b), want), "{base}");
                if avx2 {
                    assert!(eq(packus128_vex(a, b), want), "{base}");
                    let (a, b) = (_mm256_loadu_si256(v.as_ptr().cast()), _mm256_loadu_si256(w.as_ptr().cast()));
                    for (x, y) in [
                        (packus256(a, b), _mm256_packus_epi16(a, b)),
                        (packs256(a, b), _mm256_packs_epi16(a, b)),
                    ] {
                        assert!(eq(_mm256_castsi256_si128(x), _mm256_castsi256_si128(y)), "{base}");
                        assert!(eq(_mm256_extracti128_si256::<1>(x), _mm256_extracti128_si256::<1>(y)), "{base}");
                    }
                }
            }
        }
    }
}

// Halves of a register to and from memory of ANY alignment. `_mm_load_sd` and its kin
// take a pointer to an ALIGNED `f64` and dereference it, which is undefined behaviour on
// a row of samples, although the instructions they name accept any address (found by
// Miri). These are the same operations through unaligned reads and writes, and compile
// to the same instructions.

/// `[*p, 0]`.
///
/// # Safety
/// `p` is valid for a read of 8 bytes.
#[inline(always)]
pub(crate) unsafe fn load_sd(p: *const f64) -> __m128d {
    // SAFETY: the caller's contract; SSE2 is baseline on x86-64.
    unsafe { _mm_set_sd(p.read_unaligned()) }
}

/// `v` with its upper half replaced by `*p`.
///
/// # Safety
/// `p` is valid for a read of 8 bytes.
#[inline(always)]
pub(crate) unsafe fn loadh_pd(v: __m128d, p: *const f64) -> __m128d {
    // SAFETY: the caller's contract; SSE2 is baseline on x86-64.
    unsafe {
        let hi = p.read_unaligned();
        _mm_loadh_pd(v, &hi)
    }
}

/// Stores the lower half of `v`.
///
/// # Safety
/// `p` is valid for a write of 8 bytes.
#[inline(always)]
pub(crate) unsafe fn storel_pd(p: *mut f64, v: __m128d) {
    // SAFETY: the caller's contract; SSE2 is baseline on x86-64.
    unsafe { p.write_unaligned(_mm_cvtsd_f64(v)) }
}

/// Stores the upper half of `v`.
///
/// # Safety
/// `p` is valid for a write of 8 bytes.
#[inline(always)]
pub(crate) unsafe fn storeh_pd(p: *mut f64, v: __m128d) {
    // SAFETY: the caller's contract; SSE2 is baseline on x86-64.
    unsafe { p.write_unaligned(_mm_cvtsd_f64(_mm_unpackhi_pd(v, v))) }
}
