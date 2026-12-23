//! SIMD acceleration for rusty_h264 — **pure Rust, no assembly**. The vendored
//! openh264 NASM this crate grew around was fully ripped on 2026-08-12; every
//! kernel is now portable Rust (x86-64 SSE2/AVX2 intrinsics + aarch64 NEON +
//! scalar oracles), no `nasm`, no build script, no FFI.
//!
//! This crate is deliberately **not** `#![forbid(unsafe_code)]`: it is the one place
//! `unsafe` lives, behind safe wrappers, so the codec core stays `forbid(unsafe)`.
//!
//! ## Structure, and where it is going
//!
//! `docs/add_SIMD_rip_ASM.md` is ripping the assembly out kernel by kernel. Two things
//! follow from that, and this file is arranged around them:
//!
//! * **`x86_asm`** holds everything still backed by openh264 NASM. It is gated on
//!   `target_arch = "x86_64"` and shrinks with every phase of the campaign.
//! * **Portable modules** (`chroma_mc`, …) hold Rust intrinsics with an x86-64 path, an
//!   aarch64 NEON path, and a scalar reference that all three are tested bit-identical
//!   against. These compile and run on **every** architecture.
//!
//! Until the campaign finishes, the crate is a mix. The whole crate used to be
//! `#![cfg(target_arch = "x86_64")]` — compiled to nothing on ARM, which is why aarch64
//! ran fully scalar. That gate now sits on the `x86_asm` module alone, so portable
//! kernels reach ARM as they land.
//!
//! **Order matters: replace, then rip.** The vendored assembly measures ~1.94x on decode
//! (paired, N=5, 34/35 reps above 1.0), so deleting a kernel before its portable
//! replacement is bit-identical and no slower would ship a real regression.
//!
//! openh264 asm is BSD-2 licensed; attribution lives in `vendor/LICENSE.openh264`.
#![allow(non_snake_case)]

/// Iteration budget for the randomised kernel-vs-scalar-twin tests: the full
/// count natively, a sample under Miri (H-23).
///
/// Miri interprets every SIMD intrinsic, and on this crate that is roughly
/// 40,000x native: the whole suite at full counts would take ~11 hours, so it
/// would never run. A 1/250 sample (at least 8 rounds) keeps EVERY test and so
/// every kernel and every dispatch arm under the interpreter, which is what
/// Miri is for -- out-of-bounds pointer arithmetic, uninitialised reads,
/// misaligned loads -- while the full randomised counts keep running natively
/// on every PR. The first Miri run of this crate (2026-12-04) found real UB in
/// `avg2d` this way.
#[cfg(test)]
pub(crate) const fn test_rounds(native: usize) -> usize {
    if cfg!(miri) {
        let r = native / 250;
        if r < 8 { 8 } else { r }
    } else {
        native
    }
}

/// Strided row addressing for the SIMD kernels (hardening gate H-05).
///
/// Every kernel in this crate is an `unsafe fn` whose contract is that each
/// address it forms lies inside one live allocation, and every safe entry point
/// establishes that before calling in with an overflow-CHECKED bound such as
/// `assert!(src.len() >= off + (h - 1) * ts + w)`. A row offset `k * stride`
/// (plus the in-row terms) is therefore at most that bound minus one, which is
/// below `isize::MAX` because it indexes a real allocation: the product cannot
/// wrap, and testing it again for every row of every block re-tests a fact the
/// wrapper already proved. Measured, that re-test was most of what
/// `overflow-checks = true` cost the encoder's SATD/SAD/MC kernels. `at` forms
/// the row pointer with the product computed once, unchecked; the debug build
/// keeps the overflow test as a `debug_assert!` so the proof stays exercised.
pub(crate) mod rows {
    /// A raw pointer that can be offset by an element count.
    pub(crate) trait Ptr: Copy {
        /// `self.add(n)`.
        ///
        /// # Safety
        /// As [`pointer::add`]: the result must stay inside the allocation.
        unsafe fn plus(self, n: usize) -> Self;
        /// `self.sub(n)`.
        ///
        /// # Safety
        /// As [`pointer::sub`]: the result must stay inside the allocation.
        unsafe fn minus(self, n: usize) -> Self;
        /// `self.wrapping_add(n)`: the result may lie anywhere.
        fn step(self, n: usize) -> Self;
    }
    impl<T> Ptr for *const T {
        #[inline(always)]
        fn step(self, n: usize) -> Self {
            self.wrapping_add(n)
        }
        #[inline(always)]
        unsafe fn plus(self, n: usize) -> Self {
            // SAFETY: forwarded contract of `pointer::add`.
            unsafe { self.add(n) }
        }
        #[inline(always)]
        unsafe fn minus(self, n: usize) -> Self {
            // SAFETY: forwarded contract of `pointer::sub`.
            unsafe { self.sub(n) }
        }
    }
    impl<T> Ptr for *mut T {
        #[inline(always)]
        fn step(self, n: usize) -> Self {
            self.wrapping_add(n)
        }
        #[inline(always)]
        unsafe fn plus(self, n: usize) -> Self {
            // SAFETY: forwarded contract of `pointer::add`.
            unsafe { self.add(n) }
        }
        #[inline(always)]
        unsafe fn minus(self, n: usize) -> Self {
            // SAFETY: forwarded contract of `pointer::sub`.
            unsafe { self.sub(n) }
        }
    }

    /// `p + k * stride` elements: row `k` of a buffer whose rows are `stride`
    /// apart. See the module docs for why the product cannot wrap.
    ///
    /// # Safety
    /// The result must lie inside the allocation `p` points into (the
    /// caller's existing kernel contract; this adds no new requirement).
    #[inline(always)]
    pub(crate) unsafe fn at<P: Ptr>(p: P, k: usize, stride: usize) -> P {
        debug_assert!(
            k.checked_mul(stride).is_some_and(|o| o <= isize::MAX as usize),
            "row offset {k} * {stride} overflows: the safe wrapper's bound check is missing"
        );
        // SAFETY: in-allocation by the caller's contract (module docs).
        unsafe { p.plus(k.wrapping_mul(stride)) }
    }

    /// `p` moved down `k` rows for the next turn of a loop. After the last turn that is
    /// below the block, and in the last rows of a plane outside its allocation, which
    /// [`at`] may not form even if nothing is read there.
    #[inline(always)]
    #[allow(dead_code)] // which kernels exist depends on the target
    pub(crate) fn step<P: Ptr>(p: P, k: usize, stride: usize) -> P {
        p.step(k.wrapping_mul(stride))
    }

    /// `p - k * stride` elements: [`at`], upwards.
    ///
    /// # Safety
    /// The result must lie inside the allocation `p` points into.
    #[inline(always)]
    pub(crate) unsafe fn before<P: Ptr>(p: P, k: usize, stride: usize) -> P {
        debug_assert!(k.checked_mul(stride).is_some_and(|o| o <= isize::MAX as usize));
        // SAFETY: in-allocation by the caller's contract.
        unsafe { p.minus(k.wrapping_mul(stride)) }
    }

    /// The widest stride [`stride`] passes on: 134 million samples, a thousand times
    /// the widest picture H.264 allows. Twenty such rows still fit a 32-bit `usize`.
    const MAX_STRIDE: usize = (1 << 27) - 1;

    /// `s`, bounded for the compiler. The entry points whose row counts are at most 16
    /// use the result for the bounds test AND for the kernel, so the test's products
    /// cannot wrap into a false "fits" in any build, and no overflow test is left in
    /// one that asks for them. A larger stride is a caller's mistake: it panics in a
    /// debug build and addresses other rows of the same buffers, still inside them,
    /// otherwise.
    #[inline(always)]
    pub(crate) fn stride(s: usize) -> usize {
        debug_assert!(s <= MAX_STRIDE, "stride {s}");
        s & MAX_STRIDE
    }

    /// `k * stride`, for a product the caller has bounded (each use says how).
    #[inline(always)]
    #[allow(dead_code)] // which kernels exist depends on the target
    pub(crate) fn off(k: usize, stride: usize) -> usize {
        debug_assert!(k.checked_mul(stride).is_some(), "offset {k} * {stride} wraps");
        k.wrapping_mul(stride)
    }

    /// Whether `a` and `b`, given as `(length, stride)`, both hold `k + 1` rows of `w`:
    /// `len >= k * stride + w`. It refuses a stride of 2^40 or more (a terabyte a row)
    /// and a `k` or `w` of 2^20 or more, so no product below can wrap, and a height
    /// of 0 passed as `h.wrapping_sub(1)` is refused too.
    #[inline(always)]
    #[allow(dead_code)] // which kernels exist depends on the target
    pub(crate) fn fit2(a: (usize, usize), b: (usize, usize), k: usize, w: usize) -> bool {
        let (sa, sb, k, w) = (a.1 as u64, b.1 as u64, k as u64, w as u64);
        let need = |s: u64| k.wrapping_mul(s).wrapping_add(w);
        ((sa | sb) >> 40) | ((k | w) >> 20) == 0 && a.0 as u64 >= need(sa) && b.0 as u64 >= need(sb)
    }

    /// `len >= K * stride + tail`, decided without forming `K * stride`: exact,
    /// because `len - tail >= K*s` iff `(len - tail) / K >= s` for integers. The
    /// entry-point bounds asserts use it, so the per-call bound has no
    /// overflow test of its own -- and, unlike the multiplied form built
    /// without overflow checks, it cannot wrap into a false "fits".
    #[inline(always)]
    pub(crate) fn fit<const K: usize>(len: usize, stride: usize, tail: usize) -> bool {
        len.checked_sub(tail).is_some_and(|r| r / K >= stride)
    }

    #[cfg(test)]
    mod tests {
        use super::{fit, fit2};

        /// `fit2` is `len >= k * stride + w` for both buffers, refuses what would wrap,
        /// and agrees with `fit`.
        #[test]
        fn fit2_is_exact_and_never_wraps() {
            for (s, k, w) in [(0usize, 7usize, 8usize), (1, 7, 8), (16, 15, 16), (4096, 16, 9), (9, 1, 8), (77, 0, 4)] {
                let need = k * s + w;
                assert!(fit2((need, s), (need, s), k, w));
                assert!(!fit2((need - 1, s), (need, s), k, w) && !fit2((need, s), (need - 1, s), k, w));
            }
            for len in 100..140 {
                for s in 0..24 {
                    assert_eq!(fit2((len, s), (len, s), 7, 8), fit::<7>(len, s, 8));
                }
            }
            let huge = [usize::MAX, usize::MAX / 7 + 1, usize::MAX / 15 + 1, 1 << (usize::BITS - 1)];
            for s in huge {
                assert!(!fit2((4096, s), (4096, 16), 7, 8) && !fit2((4096, 16), (4096, s), 15, 16));
            }
            assert!(!fit2((4096, 16), (4096, 16), 0usize.wrapping_sub(1), 8), "height 0");
        }
    }
}

// --- portable: every architecture --------------------------------------------------
pub mod census;
mod chroma_mc;
pub use chroma_mc::{mc_chroma_pair_w4, mc_chroma_pair_w8, mc_chroma_w4, mc_chroma_w8};
mod bs_row;
pub use bs_row::{bs_row, bs_row_scalar, BsRow, Strengths};
mod deblock_row;
pub use deblock_row::{deblock_row, IndexA, RowFilter};
mod deblock_simd;
pub use deblock_simd::{
    deblock_chroma_eq4_h, deblock_chroma_eq4_v, deblock_chroma_lt4_h, deblock_chroma_lt4_v,
    deblock_luma_eq4_h, deblock_luma_eq4_v, deblock_luma_lt4_h, deblock_luma_lt4_v,
};
mod luma_mc;
mod luma_to;
pub use luma_to::mc_luma_to;
mod chroma_to;
pub use chroma_to::mc_chroma_to;
mod satd_sad;
// X1 port (11.15): the fused half-pel builder is portable now — AVX2 on
// x86-64, NEON on aarch64, `false` elsewhere (caller falls back to tiles).
mod hpel;
pub use hpel::hpel_fused;
// Transform/quant: scalar oracle + hand-written SSE2 (the first scalar-only cut
// measured 1.253x vs the assembly; the SSE2 rewrite reads ~1.02x under load —
// see docs/add_SIMD_rip_ASM.md for the ledger).
// Neighbour columns and predicted blocks, one bounds check each.
mod block_io;
pub use block_io::{column, put_block};
mod idct4x4;
pub use idct4x4::{
    flat_add_4x4, flat_add_4x4_at, flat_add_8x8_at, idct4x4_add, idct4x4_deq_add, idct4x4_deq_add_at, luma_dc_from_scan,
    nnz_raster_from_z,
};
// The High-profile 8x8 residual: fused IDCT + add (AVX2; scalar twin elsewhere).
mod idct8x8;
pub use idct8x8::{idct8x8_add, idct8x8_add_at, idct8x8_add_scalar};
// 2-D rounding average at three strides (the B_Skip zero-motion band).
mod avg2d;
pub use avg2d::{avg_2d, avg_2d_scalar};
// The nonzero map the CABAC residual coder and the rate estimate start from.
mod nz_mask;
pub use nz_mask::{nonzero_mask, nonzero_mask_scalar};
// Whole-frame probes of the encoder: step-8 global-motion SADs, frame statistics.
mod probe;
pub use probe::{
    count_runs, count_runs_scalar, sad_bi_step8, sad_bi_step8_scalar, sad_step8, sad_step8_scalar,
    sad_step8_x8, sum_sq_sub2_16x16, sum_sq_sub2_16x16_scalar, Coarse7x7,
};
// The encoder's intra mode search (all modes of a block at once) and its 8x8
// residual path up to the levels.
mod intra_search;
pub use intra_search::{
    intra4x4_pred_all, satd_4x4_x9, satd_4x4_x9_scalar, satd_8x8_x9, satd_8x8_x9_scalar,
};
mod grid_bound;
pub use grid_bound::GridBounds;
mod fdct8x8;
pub use fdct8x8::{fwd_quant_8x8, fwd_quant_8x8_scalar};
mod transform_quant;
pub use transform_quant::{dct_four_t4, idct_four_t4_rec, quant_four_4x4};
// Oracle surface (H10): the scalar twins + the runtime arm knob, public so the
// out-of-process liveness gate (`tests/tq_scalar_arm.rs`) and field bisection
// can reach them. Not a kernel API — census-exempt as oracle machinery.
pub use transform_quant::{
    dct_four_t4_scalar, idct_four_t4_rec_scalar, quant_four_4x4_scalar, tq_scalar_forced,
};
#[cfg(target_arch = "x86_64")]
mod pack;
mod intra8;
pub use intra8::intra8x8;
mod intra4;
pub use intra4::{i4_edges, intra4x4, intra4x4_block, I4Add, I4Edges};
mod weight;
pub use weight::{bi_weight, bi_weight_onto, weight_rows};
mod intra_pred;
pub use intra_pred::{chroma8x8_pred, i16x16_luma_pred};
pub use satd_sad::{
    sad_16x16, sad_16x8, sad_8x16, sad_8x8, sad_avg, sad_avg_scalar, sad_stride8, sad_stride8_scalar, satd_16x16, SatdGrid, sum_sq_16x16, sum_sq_16x16_scalar, ssd_16x16, ssd_8x8, ssd_scalar, satd_16x8, satd_4x4, satd_8x16, satd_8x8,
};
pub use luma_mc::{mc_centre, mc_hor20, mc_hor_qpel, mc_ver02, mc_ver_qpel, pixel_avg, mc_centre_hq, mc_centre_vq, mc_hv_qpel};

// --- still assembly-backed: x86-64 only ---------------------------------------------
#[cfg(target_arch = "x86_64")]
mod x86_asm;
// SATD with the source's share of the transform done once per search.
mod satd_src;
pub use satd_src::SatdSource;
// The fast preset's full-pel search metric.
mod full_pel;
pub use full_pel::FullPel;
#[cfg(target_arch = "x86_64")]
pub use x86_asm::*;
