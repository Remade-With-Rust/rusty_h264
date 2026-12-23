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
mod intra4;
pub use intra4::{i4_edges, intra4x4, intra4x4_block, I4Add, I4Edges};
mod weight;
pub use weight::{bi_weight, bi_weight_onto, weight_rows};
mod intra_pred;
pub use intra_pred::{chroma8x8_pred, i16x16_luma_pred};
pub use satd_sad::{
    sad_16x16, sad_16x8, sad_8x16, sad_8x8, sad_avg, sad_avg_scalar, satd_16x16, SatdGrid, sum_sq_16x16, sum_sq_16x16_scalar, ssd_16x16, ssd_8x8, ssd_scalar, satd_16x8, satd_4x4, satd_8x16, satd_8x8,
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
