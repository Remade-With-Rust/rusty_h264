//! Intra prediction + shared block reconstruction for I_16x16 macroblocks.
//!
//! These routines are used identically by the encoder (to reconstruct each
//! macroblock so the next one can predict from it) and the decoder. Keeping
//! them in one place guarantees the two stay bit-for-bit in agreement, which is
//! what intra prediction requires.

use crate::exact::Ex;
use crate::transform::inverse_core;

/// 4×4 luma block scan order → (block-x, block-y) within a macroblock, in units
/// of 4 samples. This is the order luma residual blocks are coded and the order
/// neighbor `nnz` values are indexed by.
pub const LUMA_4X4_SCAN_XY: [(usize, usize); 16] = [
    (0, 0),
    (1, 0),
    (0, 1),
    (1, 1),
    (2, 0),
    (3, 0),
    (2, 1),
    (3, 1),
    (0, 2),
    (1, 2),
    (0, 3),
    (1, 3),
    (2, 2),
    (3, 2),
    (2, 3),
    (3, 3),
];

/// Chroma 4×4 block scan order → (block-x, block-y) within the 8×8, in units of
/// 4 samples (simple raster for 4:2:0).
pub const CHROMA_4X4_SCAN_XY: [(usize, usize); 4] = [(0, 0), (1, 0), (0, 1), (1, 1)];

/// Maps a luma QP to its chroma QP (with `chroma_qp_index_offset == 0`).
/// MEASUREMENT KNOBS — ablation switches for pricing stages the scope profiler cannot
/// read (its per-call rdtsc tax at ~20M calls exceeds the thing being measured).
///
/// `RFF_ABL_INTRA=1` makes every intra predictor return a flat block; `RFF_ABL_RECON=1`
/// makes reconstruction return the prediction unchanged (residual discarded). Both leave
/// PARSING and every call count untouched — what is priced is the pixel work alone, so
/// the frame count is unaffected and the work-parity check still holds. Output pixels
/// are wrong while either is set, by design; these are never a shipping path.
/// Read once; the branch predicts perfectly.
#[inline]
pub(crate) fn abl_intra() -> bool {
    // ROUTED AT BUILD TIME (routing round 2026-09-05): the shipped arm is the
    // constant below; the env arm exists only under `--features knobs`.
    #[cfg(not(feature = "knobs"))]
    {
        false
    }
    #[cfg(feature = "knobs")]
    {
        use core::sync::atomic::{AtomicU8, Ordering};
        static ON: AtomicU8 = AtomicU8::new(0);
        match ON.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let on = crate::knob("RFF_ABL_INTRA").is_some_and(|v| v != "0");
                ON.store(if on { 1 } else { 2 }, Ordering::Relaxed);
                on
            }
        }
    }
}

#[inline]
pub(crate) fn abl_recon() -> bool {
    // ROUTED AT BUILD TIME (routing round 2026-09-05): the shipped arm is the
    // constant below; the env arm exists only under `--features knobs`.
    #[cfg(not(feature = "knobs"))]
    {
        false
    }
    #[cfg(feature = "knobs")]
    {
        use core::sync::atomic::{AtomicU8, Ordering};
        static ON: AtomicU8 = AtomicU8::new(0);
        match ON.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let on = crate::knob("RFF_ABL_RECON").is_some_and(|v| v != "0");
                ON.store(if on { 1 } else { 2 }, Ordering::Relaxed);
                on
            }
        }
    }
}

pub const fn chroma_qp(qp: u8) -> u8 {
    const QPC: [u8; 22] = [
        29, 30, 31, 32, 32, 33, 34, 34, 35, 35, 36, 36, 37, 37, 37, 38, 38, 38, 39, 39, 39, 39,
    ];
    if qp < 30 {
        qp
    } else {
        // QP is 0..=51 by construction on both codec sides (encoder clamps,
        // decoder wraps `rem_euclid(52)`), so `qp - 30 <= 21` always — but the
        // TYPE admits 255 and LLVM cannot see the construction, so this
        // per-macroblock helper carried a panic path. `.min(21)` retires it
        // exactly (the clamp is inert for every reachable input) — the same
        // move as the quantizer's `.max(1)` in the panic round.
        let i = (qp - 30) as usize;
        QPC[if i < 21 { i } else { 21 }]
    }
}

/// CAVLC `nC` context from the left (`a`) and top (`b`) neighbor block `nnz`
/// counts (`None` = neighbor unavailable).
pub fn nc_from_neighbors(a: Option<u8>, b: Option<u8>) -> i32 {
    match (a, b) {
        (Some(na), Some(nb)) => (na as i32 + nb as i32 + 1) >> 1,
        (Some(na), None) => na as i32,
        (None, Some(nb)) => nb as i32,
        (None, None) => 0,
    }
}

fn sum(s: &[u8]) -> i32 {
    // bytes of at most one macroblock edge
    s.iter().fold(0i32, |a, &x| a.wrapping_add(x as i32))
}

/// Intra_16x16 DC luma prediction: a single value used for all 256 samples.
pub fn luma16x16_dc(avail_top: bool, avail_left: bool, top: &[u8; 16], left: &[u8; 16]) -> u8 {
    luma16x16_dc_inline(avail_top, avail_left, top, left)
}

/// [`luma16x16_dc`], inlined into every caller (see [`luma16x16_pred_inline`]).
#[inline(always)]
pub fn luma16x16_dc_inline(avail_top: bool, avail_left: bool, top: &[u8; 16], left: &[u8; 16]) -> u8 {
    let v = if avail_top && avail_left {
        (sum(top) + sum(left) + 16) >> 5
    } else if avail_top {
        (sum(top) + 8) >> 4
    } else if avail_left {
        (sum(left) + 8) >> 4
    } else {
        128
    };
    v as u8
}

/// The four `Intra_16x16` prediction modes (spec §8.3.3). The discriminant is
/// the `intra16x16_pred_mode` value carried in `mb_type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum I16Mode {
    Vertical = 0,
    Horizontal = 1,
    Dc = 2,
    Plane = 3,
}

impl I16Mode {
    /// Parses a mode number (0..=3).
    pub fn from_id(v: u32) -> Self {
        match v & 3 {
            0 => I16Mode::Vertical,
            1 => I16Mode::Horizontal,
            2 => I16Mode::Dc,
            _ => I16Mode::Plane,
        }
    }

    /// Whether this mode is usable given neighbor availability.
    pub fn available(self, avail_top: bool, avail_left: bool) -> bool {
        match self {
            I16Mode::Vertical => avail_top,
            I16Mode::Horizontal => avail_left,
            I16Mode::Dc => true,
            I16Mode::Plane => avail_top && avail_left,
        }
    }
}

/// Computes the 16×16 luma prediction for an `Intra_16x16` macroblock, returning
/// 256 raster samples. `corner` is the above-left neighbor (used by Plane).
pub fn luma16x16_pred(
    mode: I16Mode,
    avail_top: bool,
    avail_left: bool,
    top: &[u8; 16],
    left: &[u8; 16],
    corner: u8,
) -> [u8; 256] {
    luma16x16_pred_inline(mode, avail_top, avail_left, top, left, corner)
}

/// [`luma16x16_pred`], inlined into every caller. The decoder's hot loops use this form:
/// left to itself the compiler inlines only a function with a single caller.
#[inline(always)]
pub fn luma16x16_pred_inline(
    mode: I16Mode,
    avail_top: bool,
    avail_left: bool,
    top: &[u8; 16],
    left: &[u8; 16],
    corner: u8,
) -> [u8; 256] {
    if abl_intra() {
        return [128; 256];
    }
    // REFUTED, do not retry: rewriting the per-pixel stores in these predictors
    // as `chunks_exact_mut` + `copy_from_slice`/`fill` measured NET ZERO across
    // the five predictors (intra4x4 -3, intra8x8 -8, luma16x16 0, chroma8x8_dc 0,
    // and chroma8x8_pred +11 = +4.5% WORSE). LLVM already recognises
    // `out[y * W + x] = top[x]` as a row copy and `= left[y]` as a fill, and
    // emits the same memcpy/memset either way. Same class as `sqrt`/`min`/`max`
    // in the fast-transcendentals targeting rule: do not hand-write what the
    // compiler already does.
    let _g = crate::prof::scope(crate::prof::Stage::IntraPred);
    let mut out = [0u8; 256];
    match mode {
        // Row copy / row fill (the shape the accel twin uses). NOTE: the accel
        // `i16x16_luma_pred` is plane-addressed and reads the top row from the
        // reconstruction plane; this decoder feeds the top row from `bak_y` (the
        // UNFILTERED copy) once the row above has been deblocked, so that kernel
        // cannot be wired here -- this function is the decoder's vector form.
        I16Mode::Vertical => {
            for row in out.chunks_exact_mut(16) {
                row.copy_from_slice(top);
            }
        }
        I16Mode::Horizontal => {
            for (row, &l) in out.chunks_exact_mut(16).zip(left.iter()) {
                row.fill(l);
            }
        }
        I16Mode::Dc => {
            let v = luma16x16_dc_inline(avail_top, avail_left, top, left);
            out.fill(v);
        }
        I16Mode::Plane => {
            // p[x,-1] = top[x] (x 0..15), p[-1,y] = left[y], p[-1,-1] = corner.
            let tp = |i: isize| -> i32 {
                if i < 0 {
                    corner as i32
                } else {
                    top[i as usize] as i32
                }
            };
            let lf = |i: isize| -> i32 {
                if i < 0 {
                    corner as i32
                } else {
                    left[i as usize] as i32
                }
            };
            // OVERFLOW (H-05): samples are 0..=255, so |h|, |v| <= 255 * 36 =
            // 9180, |b|, |c| <= 717, 0 <= a <= 8160 and every ramp value lies
            // within -11_456..=19_648: the wrapping ops never wrap. They keep
            // the overflow-checked build's branches out of the 256-sample ramp.
            let mut h = 0i32;
            let mut v = 0i32;
            for xp in 0..8i32 {
                h = h.wrapping_add((xp + 1).wrapping_mul(tp(8 + xp as isize) - tp(6 - xp as isize)));
            }
            for yp in 0..8i32 {
                v = v.wrapping_add((yp + 1).wrapping_mul(lf(8 + yp as isize) - lf(6 - yp as isize)));
            }
            let a = 16 * (left[15] as i32 + top[15] as i32);
            let b = (5 * h + 32) >> 6;
            let c = (5 * v + 32) >> 6;
            debug_assert!(b.abs() <= 717 && c.abs() <= 717);
            for y in 0..16i32 {
                let row = a.wrapping_add(c.wrapping_mul(y - 7)).wrapping_add(16);
                for x in 0..16i32 {
                    let val = row.wrapping_add(b.wrapping_mul(x - 7)) >> 5;
                    out[(y * 16 + x) as usize] = clip_u8(val);
                }
            }
        }
    }
    out
}

/// Intra 4×4 luma prediction (spec §8.3.1.2), all 9 modes. Returns 16 raster
/// samples. Neighbors: `top[0..4]` above, `top[4..8]` above-right (the caller
/// substitutes `top[3]` when the above-right block is unavailable), `left[0..4]`
/// to the left, `corner` above-left. `avail_top`/`avail_left` gate DC only;
/// callers must not select a mode whose neighbors are unavailable.
pub fn intra4x4_pred(
    mode: u8,
    avail_top: bool,
    avail_left: bool,
    top: &[u8; 8],
    left: &[u8; 4],
    corner: u8,
) -> [u8; 16] {
    intra4x4_pred_inline(mode, avail_top, avail_left, top, left, corner)
}

/// [`intra4x4_pred`], inlined into every caller. The decoder's hot loops use this form:
/// left to itself the compiler inlines only a function with a single caller.
#[inline(always)]
pub fn intra4x4_pred_inline(
    mode: u8,
    avail_top: bool,
    avail_left: bool,
    top: &[u8; 8],
    left: &[u8; 4],
    corner: u8,
) -> [u8; 16] {
    if abl_intra() {
        return [128; 16];
    }
    let _g = crate::prof::scope(crate::prof::Stage::IntraPred);
    // ONE EDGE ARRAY, TWO FILTERED ARRAYS, SIXTEEN PICKS (SIMD census
    // 2026-09-05, finding #7). The six directional modes are all `(a + b + 1) >> 1`
    // or `(a + 2b + c + 2) >> 2` over the neighbour run
    //   e = [l3, l2, l1, l0, corner, t0, t1, ..., t7]
    // so the whole mode is: filter the run ONCE (straight-line, 12/11 lanes,
    // vectorisable) and gather 16 values by a fixed index. The per-pixel form it
    // replaces recomputed the filter at every sample behind a data-dependent
    // branch, in i32, then clipped -- and the clip was a no-op (averages of u8
    // stay in 0..=255). Every formula below is the spec (8.3.1.2) one rewritten
    // in `e`-indices; the corpus gate is the oracle for the rewrite.
    let mut e = [0i32; 13];
    for k in 0..4 {
        e[3 - k] = left[k] as i32;
    }
    e[4] = corner as i32;
    for k in 0..8 {
        e[5 + k] = top[k] as i32;
    }
    // f2[i] = avg(e[i], e[i+1]);  f3[i] = (e[i] + 2 e[i+1] + e[i+2] + 2) >> 2
    let mut f2 = [0i32; 16];
    let mut f3 = [0i32; 16];
    for i in 0..12 {
        f2[i] = (e[i] + e[i + 1] + 1) >> 1;
    }
    for i in 0..11 {
        f3[i] = (e[i] + 2 * e[i + 1] + e[i + 2] + 2) >> 2;
    }
    let mut out = [0u8; 16];
    match mode {
        0 => {
            for row in out.chunks_exact_mut(4) {
                row.copy_from_slice(&top[..4]);
            }
        }
        1 => {
            for (row, &l) in out.chunks_exact_mut(4).zip(left.iter()) {
                row.fill(l);
            }
        }
        2 => {
            let (ts, ls) = (e[5] + e[6] + e[7] + e[8], e[0] + e[1] + e[2] + e[3]);
            let v = if avail_top && avail_left {
                (ts + ls + 4) >> 3
            } else if avail_top {
                (ts + 2) >> 2
            } else if avail_left {
                (ls + 2) >> 2
            } else {
                128
            };
            out.fill(v as u8);
        }
        3 => {
            // Diagonal down-left: f3 over the top run at k = x + y; (3,3) is
            // (t6 + 3 t7 + 2) >> 2.
            for y in 0..4 {
                for x in 0..4 {
                    out[y * 4 + x] = if x == 3 && y == 3 {
                        ((e[11] + 3 * e[12] + 2) >> 2) as u8
                    } else {
                        f3[(5 + x + y) & 15] as u8
                    };
                }
            }
        }
        4 => {
            // Diagonal down-right: f3 centred on the corner, index 3 + x - y.
            for y in 0..4 {
                for x in 0..4 {
                    out[y * 4 + x] = f3[(3 + x + 16 - y) & 15] as u8;
                }
            }
        }
        5 => {
            // Vertical-right.
            for y in 0..4i32 {
                for x in 0..4i32 {
                    let zvr = 2 * x - y;
                    let k = x - (y >> 1);
                    let v = if zvr >= 0 && zvr % 2 == 0 {
                        f2[(4 + k) as usize & 15]
                    } else if zvr >= 0 {
                        f3[(3 + k) as usize & 15]
                    } else if zvr == -1 {
                        f3[3]
                    } else {
                        f3[(4 - y) as usize & 15]
                    };
                    out[(y * 4 + x) as usize] = v as u8;
                }
            }
        }
        6 => {
            // Horizontal-down.
            for y in 0..4i32 {
                for x in 0..4i32 {
                    let zhd = 2 * y - x;
                    let k = y - (x >> 1);
                    let v = if zhd >= 0 && zhd % 2 == 0 {
                        f2[(3 - k) as usize & 15]
                    } else if zhd >= 0 {
                        f3[(3 - k) as usize & 15]
                    } else if zhd == -1 {
                        f3[3]
                    } else {
                        f3[(2 + x) as usize & 15]
                    };
                    out[(y * 4 + x) as usize] = v as u8;
                }
            }
        }
        7 => {
            // Vertical-left.
            for y in 0..4 {
                for x in 0..4 {
                    let k = x + (y >> 1);
                    out[y * 4 + x] = if y % 2 == 0 {
                        f2[(5 + k) & 15]
                    } else {
                        f3[(5 + k) & 15]
                    } as u8;
                }
            }
        }
        _ => {
            // Horizontal-up.
            for y in 0..4 {
                for x in 0..4 {
                    let zhu = x + 2 * y;
                    let k = y + (x >> 1);
                    let v = if zhu <= 4 && zhu % 2 == 0 {
                        f2[(2 + 16 - k) & 15]
                    } else if zhu < 5 {
                        f3[(1 + 16 - k) & 15]
                    } else if zhu == 5 {
                        (e[1] + 3 * e[0] + 2) >> 2
                    } else {
                        e[0]
                    };
                    out[y * 4 + x] = v as u8;
                }
            }
        }
    }
    out
}

/// The intra 4x4 neighbour run in one 16-byte register, and the prediction from it:
/// see `rusty_h264_accel::intra4x4`. Same samples as [`intra4x4_pred`].
#[cfg(accel)]
pub use rusty_h264_accel::{i4_edges, I4Add, I4Edges};

/// `[l3, l3, l2, l1, l0, corner, t0 .. t7, t7, 0]` (non-accel twin).
#[cfg(not(accel))]
pub type I4Edges = [u8; 16];

/// Builds the run from the eight samples above (`t0` in the low byte), the left
/// column with its BOTTOM sample in the low byte, and the corner.
#[cfg(not(accel))]
pub fn i4_edges(top: u64, left_up: u32, corner: u8) -> I4Edges {
    let mut e = [0u8; 16];
    e[1..5].copy_from_slice(&left_up.to_le_bytes());
    e[0] = e[1];
    e[5] = corner;
    e[6..14].copy_from_slice(&top.to_le_bytes());
    e[14] = e[13];
    e
}

/// What a predicted 4x4 block is completed with (non-accel twin, never consumed).
#[cfg(not(accel))]
#[derive(Clone, Copy)]
pub enum I4Add<'a> {
    None,
    Flat(i32),
    Scan { scan: &'a [i32; 16], ls: &'a [i32; 16], add: i32, sr: i32 },
}

/// An intra 4x4 block start to finish, straight in the picture: see
/// `rusty_h264_accel::intra4x4_block`. `false` means nothing was done and the caller
/// has to gather, predict and add by itself.
#[inline(always)]
pub fn intra4x4_block(mode: u8, plane: &mut [u8], o: usize, stride: usize, above: Option<&[u8]>, right: bool, add: I4Add) -> bool {
    #[cfg(accel)]
    if !abl_intra() && !abl_recon() {
        let _g = crate::prof::scope(crate::prof::Stage::IntraPred);
        return rusty_h264_accel::intra4x4_block(mode, plane, o, stride, above, right, add);
    }
    let _ = (mode, plane, o, stride, above, right, add);
    false
}

/// [`intra4x4_pred`] from an [`I4Edges`] run.
#[inline(always)]
pub fn intra4x4_pred_edges(mode: u8, avail_top: bool, avail_left: bool, e: &I4Edges) -> [u8; 16] {
    #[cfg(accel)]
    {
        if abl_intra() {
            return [128; 16];
        }
        let _g = crate::prof::scope(crate::prof::Stage::IntraPred);
        rusty_h264_accel::intra4x4(mode, avail_top as usize | (avail_left as usize) << 1, e)
    }
    #[cfg(not(accel))]
    {
        let (mut top, mut left) = ([0u8; 8], [0u8; 4]);
        top.copy_from_slice(&e[6..14]);
        for (y, l) in left.iter_mut().enumerate() {
            *l = e[4 - y];
        }
        intra4x4_pred_inline(mode, avail_top, avail_left, &top, &left, e[5])
    }
}

/// Intra chroma 8×8 DC prediction (spec §8.3.4): the 8×8 is split into four 4×4
/// regions, each predicted from its available neighbor run. Returns the 64
/// predicted samples in raster order. `top`/`left` are the 8 neighbor samples.
pub fn chroma8x8_dc(avail_top: bool, avail_left: bool, top: &[u8; 8], left: &[u8; 8]) -> [u8; 64] {
    let mut out = [128u8; 64];
    for &(bx, by) in &CHROMA_4X4_SCAN_XY {
        let (x0, y0) = (bx * 4, by * 4);
        let top4 = &top[x0..x0 + 4];
        let left4 = &left[y0..y0 + 4];
        // Which neighbor each region prefers (spec §8.3.4.1).
        let prefer_top = (x0, y0) == (4, 0);
        let prefer_left = (x0, y0) == (0, 4);
        let dc: i32 = if prefer_top {
            if avail_top {
                (sum(top4) + 2) >> 2
            } else if avail_left {
                (sum(left4) + 2) >> 2
            } else {
                128
            }
        } else if prefer_left {
            if avail_left {
                (sum(left4) + 2) >> 2
            } else if avail_top {
                (sum(top4) + 2) >> 2
            } else {
                128
            }
        } else {
            // (0,0) and (4,4): use both when available.
            if avail_top && avail_left {
                (sum(top4) + sum(left4) + 4) >> 3
            } else if avail_top {
                (sum(top4) + 2) >> 2
            } else if avail_left {
                (sum(left4) + 2) >> 2
            } else {
                128
            }
        };
        for dy in 0..4 {
            for dx in 0..4 {
                out[(y0 + dy) * 8 + (x0 + dx)] = dc as u8;
            }
        }
    }
    out
}

/// Intra chroma 8×8 prediction (spec §8.3.4), all four modes. `mode`:
/// 0 = DC, 1 = Horizontal, 2 = Vertical, 3 = Plane. `top`/`left` are the 8
/// neighbor samples; `corner` is the above-left (Plane only).
pub fn chroma8x8_pred(
    mode: u8,
    avail_top: bool,
    avail_left: bool,
    top: &[u8; 8],
    left: &[u8; 8],
    corner: u8,
) -> [u8; 64] {
    chroma8x8_pred_inline(mode, avail_top, avail_left, top, left, corner)
}

/// [`chroma8x8_pred`], inlined into every caller. The decoder's hot loops use this form:
/// left to itself the compiler inlines only a function with a single caller.
#[inline(always)]
pub fn chroma8x8_pred_inline(
    mode: u8,
    avail_top: bool,
    avail_left: bool,
    top: &[u8; 8],
    left: &[u8; 8],
    corner: u8,
) -> [u8; 64] {
    if abl_intra() {
        return [128; 64];
    }
    let _g = crate::prof::scope(crate::prof::Stage::IntraPred);
    match mode {
        1 => {
            // Horizontal
            let mut out = [0u8; 64];
            for y in 0..8 {
                for x in 0..8 {
                    out[y * 8 + x] = left[y];
                }
            }
            out
        }
        2 => {
            // Vertical
            let mut out = [0u8; 64];
            for y in 0..8 {
                for x in 0..8 {
                    out[y * 8 + x] = top[x];
                }
            }
            out
        }
        3 => {
            // Plane
            let tt = |k: i32| {
                if k < 0 {
                    corner as i32
                } else {
                    top[k as usize] as i32
                }
            };
            let ll = |k: i32| {
                if k < 0 {
                    corner as i32
                } else {
                    left[k as usize] as i32
                }
            };
            // OVERFLOW (H-05): |h|, |v| <= 2550, |b|, |c| <= 1355, 0 <= a <=
            // 8160: every ramp value lies within -10_840..=19_016, so the
            // wrapping ops never wrap.
            let mut h = 0i32;
            let mut v = 0i32;
            for xp in 0..4i32 {
                h = h.wrapping_add((xp + 1).wrapping_mul(top[(4 + xp) as usize] as i32 - tt(2 - xp)));
            }
            for yp in 0..4i32 {
                v = v.wrapping_add((yp + 1).wrapping_mul(left[(4 + yp) as usize] as i32 - ll(2 - yp)));
            }
            let a = 16 * (left[7] as i32 + top[7] as i32);
            let b = (17 * h + 16) >> 5;
            let c = (17 * v + 16) >> 5;
            debug_assert!(b.abs() <= 1355 && c.abs() <= 1355);
            let mut out = [0u8; 64];
            for y in 0..8i32 {
                let row = a.wrapping_add(c.wrapping_mul(y - 3)).wrapping_add(16);
                for x in 0..8i32 {
                    out[(y * 8 + x) as usize] = clip_u8(row.wrapping_add(b.wrapping_mul(x - 3)) >> 5);
                }
            }
            out
        }
        _ => chroma8x8_dc(avail_top, avail_left, top, left),
    }
}

/// Whether a chroma prediction mode is usable given neighbor availability.
pub fn chroma_mode_available(mode: u8, avail_top: bool, avail_left: bool) -> bool {
    match mode {
        0 => true,                    // DC
        1 => avail_left,              // Horizontal
        2 => avail_top,               // Vertical
        _ => avail_top && avail_left, // Plane
    }
}

/// Clips a value to the 8-bit pixel range.
#[inline]
pub fn clip_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// Reconstructs a 4×4 block: inverse-transform the dequantized coefficients and
/// add the prediction, clipping to 8-bit. `dequant` and `pred` are raster 4×4.
pub fn reconstruct_4x4(dequant: &[i32; 16], pred: &[i32; 16]) -> [u8; 16] {
    if abl_recon() {
        return core::array::from_fn(|i| clip_u8(pred[i]));
    }
    let _g = crate::prof::scope(crate::prof::Stage::Reconstruct);
    add_residual_4x4(&inverse_core(dequant), pred)
}

/// Reconstructs a 4×4 block DIRECTLY into the frame plane: IDCT + add + clip +
/// store in one pass, with the prediction read strided from its buffer. Kills
/// the per-block `predb` i32 gather, the `[u8; 16]` result array, and the
/// separate `store` call — the resid-add boundary the WHYS Part 8/9 descent
/// priced. Honors the same ablation knob as `reconstruct_4x4`.
#[allow(unreachable_code)]
#[inline]
pub fn reconstruct_4x4_into(
    deq: &[i32; 16],
    pred: &[u8],
    p_off: usize,
    p_stride: usize,
    rec: &mut [u8],
    r_off: usize,
    r_stride: usize,
) {
    if abl_recon() {
        for r in 0..4 {
            let src = &pred[p_off + r * p_stride..][..4];
            rec[r_off + r * r_stride..][..4].copy_from_slice(src);
        }
        return;
    }
    let _g = crate::prof::scope(crate::prof::Stage::Reconstruct);
    // SIMD twin (SIMD census 2026-09-05, kernel round): in-register 4x4 IDCT + add,
    // exact on i32 input; the scalar body below is the oracle and the non-accel arm.
    #[cfg(accel)]
    {
        rusty_h264_accel::idct4x4_add(deq, pred, p_off, p_stride, rec, r_off, r_stride);
        return;
    }
    let res = crate::transform::inverse_core(deq);
    // ROW SLICES, as in `reconstruct_4x4_dc_into` — and the residual row too, so
    // `res[r * 4 + c]` stops being a computed index into a 16-entry array.
    for r in 0..4 {
        let src = &pred[p_off + r * p_stride..][..4];
        let dst = &mut rec[r_off + r * r_stride..][..4];
        let row = &res[r * 4..][..4];
        for c in 0..4 {
            dst[c] = clip_u8(src[c] as i32 + row[c]);
        }
    }
}

/// `rec[8x8] = clip(pred[8x8] + inverse_core_8x8(deq))` into strided planes: the
/// 8x8 twin of [`reconstruct_4x4_into`], for the High-profile 8x8 residual.
///
/// WIN (callgrind): the decoder's 8x8 arm ran `inverse_core_8x8` (scalar, 324
/// instructions a block), gathered the prediction into an `[i32; 64]`, added and
/// clipped into an `[u8; 64]` and copied eight rows into the plane. Under `accel`
/// this is one in-register kernel (`rusty_h264_accel::idct8x8_add`, AVX2); the
/// scalar body below is the oracle and the non-accel arm.
#[allow(unreachable_code)]
#[inline]
pub fn reconstruct_8x8_into(
    deq: &[i32; 64],
    pred: &[u8],
    p_off: usize,
    p_stride: usize,
    rec: &mut [u8],
    r_off: usize,
    r_stride: usize,
) {
    let _g = crate::prof::scope(crate::prof::Stage::Reconstruct);
    #[cfg(accel)]
    {
        rusty_h264_accel::idct8x8_add(deq, pred, p_off, p_stride, rec, r_off, r_stride);
        return;
    }
    let res = crate::transform::inverse_core_8x8(deq);
    for r in 0..8 {
        let src = &pred[p_off + r * p_stride..][..8];
        let dst = &mut rec[r_off + r * r_stride..][..8];
        let row = &res[r * 8..][..8];
        for c in 0..8 {
            dst[c] = clip_u8(src[c] as i32 + row[c]);
        }
    }
}

/// FUSED scan-order reconstruct (dense-over-scatter round, 2026-09-05):
/// `rec = clip(pred + idct(dequant(unscan(scan))))` in ONE kernel call. `q` is the
/// per-qp dequant constant (`DQ_FLAT[qp]` or `DequantQp::weighted`); `AC` = the
/// 15-coefficient AC form whose position 0 is the caller's already-dequantised
/// `dc` (I16 luma AC, chroma AC). Retires the per-block `un_scan_4x4_*` and
/// `dequantize` passes. The scalar body below is the oracle and the non-accel arm.
#[allow(unreachable_code)]
#[inline]
pub fn reconstruct_4x4_scan_into<const AC: bool>(
    scan: &[i32; 16],
    q: &crate::transform::DequantQp,
    dc: i32,
    pred: &[u8],
    p_off: usize,
    p_stride: usize,
    rec: &mut [u8],
    r_off: usize,
    r_stride: usize,
) {
    if abl_recon() {
        for r in 0..4 {
            let src = &pred[p_off + r * p_stride..][..4];
            rec[r_off + r * r_stride..][..4].copy_from_slice(src);
        }
        return;
    }
    let _g = crate::prof::scope(crate::prof::Stage::Reconstruct);
    #[cfg(accel)]
    {
        rusty_h264_accel::idct4x4_deq_add::<AC>(
            scan, &q.ls, q.add, q.sr, dc, pred, p_off, p_stride, rec, r_off, r_stride,
        );
        return;
    }
    let raster = if AC {
        let mut d = [0i32; 16];
        crate::cavlc::un_scan_4x4_ac_into(&scan[..15], &mut d);
        d
    } else {
        crate::cavlc::un_scan_4x4_dcac(scan)
    };
    let mut deq = q.apply(&raster);
    if AC {
        deq[0] = dc;
    }
    reconstruct_4x4_into(&deq, pred, p_off, p_stride, rec, r_off, r_stride);
}

/// Flat-residual twin of [`reconstruct_4x4_into`] (the DC-only fast path).
#[allow(unreachable_code)]
#[inline]
pub fn reconstruct_4x4_dc_into(
    rval: i32,
    pred: &[u8],
    p_off: usize,
    p_stride: usize,
    rec: &mut [u8],
    r_off: usize,
    r_stride: usize,
) {
    if abl_recon() {
        for r in 0..4 {
            let src = &pred[p_off + r * p_stride..][..4];
            rec[r_off + r * r_stride..][..4].copy_from_slice(src);
        }
        return;
    }
    let _g = crate::prof::scope(crate::prof::Stage::Reconstruct);
    #[cfg(accel)]
    {
        rusty_h264_accel::flat_add_4x4(rval, pred, p_off, p_stride, rec, r_off, r_stride);
        return;
    }
    // ROW SLICES. Sixteen reads and sixteen writes, each separately bounds
    // checked against a whole plane, for a 4x4 block whose rows are contiguous:
    // four slice pairs make every `[c]` provable from `c < 4`.
    for r in 0..4 {
        let src = &pred[p_off + r * p_stride..][..4];
        let dst = &mut rec[r_off + r * r_stride..][..4];
        for c in 0..4 {
            dst[c] = clip_u8(src[c] as i32 + rval);
        }
    }
}

// ---- the same residuals onto a prediction that is already in the picture ----

/// Row windows of an `N * N` block in a plane, for the scalar arms below.
#[cfg(not(accel))]
fn add_in_place<const N: usize>(rec: &mut [u8], off: usize, stride: usize, res: impl Fn(usize, usize) -> i32) {
    for r in 0..N {
        for (c, o) in rec[off + r * stride..][..N].iter_mut().enumerate() {
            *o = clip_u8(*o as i32 + res(r, c));
        }
    }
}

/// [`reconstruct_4x4_scan_into`] with the prediction in `rec` itself, and with the
/// factors of `q` in SCAN order ([`crate::transform::DequantQp::in_scan_order`]).
#[inline]
pub fn add_4x4_scan_at<const AC: bool>(
    scan: &[i32; 16],
    q: &crate::transform::DequantQp,
    dc: i32,
    rec: &mut [u8],
    off: usize,
    stride: usize,
) {
    if abl_recon() {
        return;
    }
    let _g = crate::prof::scope(crate::prof::Stage::Reconstruct);
    #[cfg(accel)]
    rusty_h264_accel::idct4x4_deq_add_at::<AC>(scan, &q.ls, q.add, q.sr, dc, rec, off, stride);
    #[cfg(not(accel))]
    {
        let first = AC as usize;
        let mut lv = [0i32; 16];
        for ((o, &level), &l) in lv.iter_mut().zip(scan).zip(&q.ls[first..]) {
            *o = level.wrapping_mul(l).wrapping_add(q.add) >> q.sr;
        }
        let deq = if AC {
            let mut d = [0i32; 16];
            crate::cavlc::un_scan_4x4_ac_into(&lv[..15], &mut d);
            d[0] = dc;
            d
        } else {
            crate::cavlc::un_scan_4x4_dcac(&lv)
        };
        let res = crate::transform::inverse_core(&deq);
        add_in_place::<4>(rec, off, stride, |r, c| res[r * 4 + c]);
    }
}

/// `N` samples of one column of a plane, top to bottom, from `off`.
#[inline(always)]
pub fn column<const N: usize>(plane: &[u8], off: usize, stride: usize) -> [u8; N] {
    #[cfg(accel)]
    return rusty_h264_accel::column(plane, off, stride);
    #[cfg(not(accel))]
    core::array::from_fn(|r| plane[off + r * stride])
}

/// Stores a packed `N * N` block, a whole prediction for instance, at `off`.
#[inline(always)]
pub fn put_block<const N: usize>(src: &[u8], plane: &mut [u8], off: usize, stride: usize) {
    #[cfg(accel)]
    rusty_h264_accel::put_block::<N>(src, plane, off, stride);
    #[cfg(not(accel))]
    for (r, row) in src.chunks_exact(N).take(N).enumerate() {
        plane[off + r * stride..][..N].copy_from_slice(row);
    }
}

/// [`reconstruct_4x4_dc_into`] with the prediction in `rec` itself.
#[inline]
pub fn add_4x4_dc_at(rval: i32, rec: &mut [u8], off: usize, stride: usize) {
    if abl_recon() {
        return;
    }
    let _g = crate::prof::scope(crate::prof::Stage::Reconstruct);
    #[cfg(accel)]
    rusty_h264_accel::flat_add_4x4_at(rval, rec, off, stride);
    #[cfg(not(accel))]
    add_in_place::<4>(rec, off, stride, |_, _| rval);
}

/// Four DC-only 4x4 residuals of an 8x8 block, `rval` in raster order.
#[inline]
pub fn add_8x8_dc4_at(rval: [i32; 4], rec: &mut [u8], off: usize, stride: usize) {
    if abl_recon() {
        return;
    }
    let _g = crate::prof::scope(crate::prof::Stage::Reconstruct);
    #[cfg(accel)]
    rusty_h264_accel::flat_add_8x8_at(rval, rec, off, stride);
    #[cfg(not(accel))]
    add_in_place::<8>(rec, off, stride, |r, c| rval[(r >> 2) * 2 + (c >> 2)]);
}

/// [`reconstruct_8x8_into`] with the prediction in `rec` itself.
#[inline]
pub fn add_8x8_at(deq: &[i32; 64], rec: &mut [u8], off: usize, stride: usize) {
    let _g = crate::prof::scope(crate::prof::Stage::Reconstruct);
    #[cfg(accel)]
    rusty_h264_accel::idct8x8_add_at(deq, rec, off, stride);
    #[cfg(not(accel))]
    {
        let res = crate::transform::inverse_core_8x8(deq);
        add_in_place::<8>(rec, off, stride, |r, c| res[r * 8 + c]);
    }
}

/// Add+clip tail of [`reconstruct_4x4_into`] for a residual that was ALREADY
/// inverse-transformed: the per-block half of a BATCHED IDCT. The decoder's
/// recon drivers collect the dequantised blocks of a macroblock, run
/// [`crate::transform::inverse_dct_blocks`] once (8 blocks per `i32x8` pass,
/// bit-identical to [`crate::transform::inverse_core`] per block) and finish
/// each block here. Before this the 4x4 IDCT ran as scalar butterflies inside
/// `reconstruct_4x4_into`, 2.4-3.2M times per 60 frames, while the batched
/// SIMD form was reachable only from the ENCODER.
#[inline]
pub fn add_residual_4x4_into(
    res: &[i32; 16],
    pred: &[u8],
    p_off: usize,
    p_stride: usize,
    rec: &mut [u8],
    r_off: usize,
    r_stride: usize,
) {
    if abl_recon() {
        for r in 0..4 {
            let src = &pred[p_off + r * p_stride..][..4];
            rec[r_off + r * r_stride..][..4].copy_from_slice(src);
        }
        return;
    }
    let _g = crate::prof::scope(crate::prof::Stage::Reconstruct);
    for r in 0..4 {
        let src = &pred[p_off + r * p_stride..][..4];
        let dst = &mut rec[r_off + r * r_stride..][..4];
        let row = &res[r * 4..][..4];
        for c in 0..4 {
            dst[c] = clip_u8(src[c] as i32 + row[c]);
        }
    }
}

/// Adds an already-inverse-transformed residual block to its prediction and clips
/// to `u8`. Split out of [`reconstruct_4x4`] so callers that batch the inverse DCT
/// ([`crate::transform::inverse_dct_blocks`]) can share the add+clip tail.
#[inline]
pub fn add_residual_4x4(res: &[i32; 16], pred: &[i32; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = clip_u8(pred[i] + res[i]);
    }
    out
}

/// Intra_8x8 luma prediction (spec §8.3.2.2), all nine modes. Reference samples
/// are first low-pass filtered (§8.3.2.2.1) then the per-mode formulas — which
/// mirror the 4×4 ones over the 8-wide block — are applied. `top` holds the 16
/// samples p[0..15,-1] (8..15 substituted by the caller when no top-right),
/// `left` the 8 samples p[-1,0..7], `corner` is p[-1,-1]; `avail_corner` is the
/// above-left neighbor's availability. Returns 64 predicted samples (raster).
pub fn intra8x8_pred(
    mode: u8,
    avail_top: bool,
    avail_left: bool,
    avail_corner: bool,
    top: &[u8; 16],
    left: &[u8; 8],
    corner: u8,
) -> [u8; 64] {
    let _g = crate::prof::scope(crate::prof::Stage::IntraPred);
    #[cfg(accel)]
    if let Some(p) = rusty_h264_accel::intra8x8(mode, avail_top, avail_left, avail_corner, top, left, corner) {
        return p;
    }
    intra8x8_scalar(mode, avail_top, avail_left, avail_corner, top, left, corner)
}

/// The per-sample formulas of the spec: [`intra8x8_pred`] where there is no kernel, and
/// the kernel's oracle.
#[allow(clippy::needless_range_loop)] // filter loops read neighbors p[k-1..k+1]
fn intra8x8_scalar(
    mode: u8,
    avail_top: bool,
    avail_left: bool,
    avail_corner: bool,
    top: &[u8; 16],
    left: &[u8; 8],
    corner: u8,
) -> [u8; 64] {
    // ---- reference sample filtering (§8.3.2.2.1) ----
    let t = |k: usize| top[k] as i32;
    let l = |k: usize| left[k] as i32;
    let cc = corner as i32;
    let mut ft = [0i32; 16];
    ft[0] = if avail_corner {
        (cc + 2 * t(0) + t(1) + 2) >> 2
    } else {
        (3 * t(0) + t(1) + 2) >> 2
    };
    for k in 1..15 {
        ft[k] = (t(k - 1) + 2 * t(k) + t(k + 1) + 2) >> 2;
    }
    ft[15] = (t(14) + 3 * t(15) + 2) >> 2;
    let mut fl = [0i32; 8];
    fl[0] = if avail_corner {
        (cc + 2 * l(0) + l(1) + 2) >> 2
    } else {
        (3 * l(0) + l(1) + 2) >> 2
    };
    for k in 1..7 {
        fl[k] = (l(k - 1) + 2 * l(k) + l(k + 1) + 2) >> 2;
    }
    fl[7] = (l(6) + 3 * l(7) + 2) >> 2;
    let fc = if avail_corner {
        if avail_top && avail_left {
            (t(0) + 2 * cc + l(0) + 2) >> 2
        } else if avail_top {
            (3 * cc + t(0) + 2) >> 2
        } else if avail_left {
            (3 * cc + l(0) + 2) >> 2
        } else {
            cc
        }
    } else {
        cc
    };
    // Indexers with -1 → filtered corner (for the diagonal modes).
    let ttf = |k: i32| -> i32 {
        if k < 0 {
            fc
        } else {
            ft[k as usize]
        }
    };
    let llf = |k: i32| -> i32 {
        if k < 0 {
            fc
        } else {
            fl[k as usize]
        }
    };

    // The two filters of every directional mode, over samples of at most 14 bits: a
    // sum of four such and a rounding term is nowhere near wrapping an `i32`.
    let three = |a: i32, b: i32, c: i32| a.wrapping_add(b.wrapping_mul(2)).wrapping_add(c).wrapping_add(2) >> 2;
    let two = |a: i32, b: i32| a.wrapping_add(b).wrapping_add(1) >> 1;

    let mut p = [0i32; 64];
    match mode {
        0 => {
            for y in 0..8 {
                for x in 0..8 {
                    p[y * 8 + x] = ft[x];
                }
            }
        }
        1 => {
            for y in 0..8 {
                for x in 0..8 {
                    p[y * 8 + x] = fl[y];
                }
            }
        }
        2 => {
            // Sixteen samples at most: nowhere near an `i32`.
            let sum = |s: &[i32]| s.iter().fold(0i32, |a, &b| a.wrapping_add(b));
            let (st, sl) = (sum(&ft[0..8]), sum(&fl));
            let v = if avail_top && avail_left {
                st.wrapping_add(sl).wrapping_add(8) >> 4
            } else if avail_top {
                st.wrapping_add(4) >> 3
            } else if avail_left {
                sl.wrapping_add(4) >> 3
            } else {
                128
            };
            p.fill(v);
        }
        3 => {
            for y in 0..8 {
                for x in 0..8 {
                    p[y * 8 + x] = if x == 7 && y == 7 {
                        three(ft[14], ft[15], ft[15])
                    } else {
                        three(ft[x + y], ft[x + y + 1], ft[x + y + 2])
                    };
                }
            }
        }
        4 => {
            for y in 0..8i32 {
                for x in 0..8i32 {
                    p[(y * 8 + x) as usize] = if x > y {
                        three(ttf(x - y - 2), ttf(x - y - 1), ttf(x - y))
                    } else if x < y {
                        three(llf(y - x - 2), llf(y - x - 1), llf(y - x))
                    } else {
                        three(ft[0], fc, fl[0])
                    };
                }
            }
        }
        5 => {
            for y in 0..8i32 {
                for x in 0..8i32 {
                    let zvr = 2 * x - y;
                    let k = x - (y >> 1);
                    p[(y * 8 + x) as usize] = if zvr >= 0 && zvr % 2 == 0 {
                        two(ttf(k - 1), ttf(k))
                    } else if zvr >= 0 {
                        three(ttf(k - 2), ttf(k - 1), ttf(k))
                    } else if zvr == -1 {
                        three(fl[0], fc, ft[0])
                    } else {
                        let j = y - 2 * x;
                        three(llf(j - 1), llf(j - 2), llf(j - 3))
                    };
                }
            }
        }
        6 => {
            for y in 0..8i32 {
                for x in 0..8i32 {
                    let zhd = 2 * y - x;
                    let k = y - (x >> 1);
                    p[(y * 8 + x) as usize] = if zhd >= 0 && zhd % 2 == 0 {
                        two(llf(k - 1), llf(k))
                    } else if zhd >= 0 {
                        three(llf(k - 2), llf(k - 1), llf(k))
                    } else if zhd == -1 {
                        three(fl[0], fc, ft[0])
                    } else {
                        let j = x - 2 * y;
                        three(ttf(j - 1), ttf(j - 2), ttf(j - 3))
                    };
                }
            }
        }
        7 => {
            for y in 0..8 {
                for x in 0..8 {
                    let k = x + (y >> 1);
                    p[y * 8 + x] = if y % 2 == 0 {
                        two(ft[k], ft[k + 1])
                    } else {
                        three(ft[k], ft[k + 1], ft[k + 2])
                    };
                }
            }
        }
        _ => {
            // Horizontal-up (mode 8) — 8×8 thresholds (zHU up to 13 special).
            for y in 0..8 {
                for x in 0..8 {
                    let zhu = x + 2 * y;
                    let k = y + (x >> 1);
                    p[y * 8 + x] = if zhu < 13 && zhu % 2 == 0 {
                        two(fl[k], fl[k + 1])
                    } else if zhu < 13 {
                        three(fl[k], fl[k + 1], fl[k + 2])
                    } else if zhu == 13 {
                        three(fl[6], fl[7], fl[7])
                    } else {
                        fl[7]
                    };
                }
            }
        }
    }
    let mut out = [0u8; 64];
    for i in 0..64 {
        out[i] = clip_u8(p[i]);
    }
    out
}

/// ALL NINE Intra_4x4 predictions of one block, `out[mode]` equal to
/// [`intra4x4_pred`]`(mode, ..)` for every mode whose neighbours are available
/// (the others get defined but meaningless samples): the encoder's mode search.
#[inline]
pub fn intra4x4_pred_all(
    avail_top: bool,
    avail_left: bool,
    top: &[u8; 8],
    left: &[u8; 4],
    corner: u8,
) -> [[u8; 16]; 9] {
    if abl_intra() {
        return [[128; 16]; 9];
    }
    let mut out = [[0u8; 16]; 9];
    #[cfg(accel)]
    {
        let _g = crate::prof::scope(crate::prof::Stage::IntraPred);
        let sum = |s: &[u8]| s.iter().fold(0u32, |a, &v| a.wrapping_add(v as u32)); // one block edge
        let (ts, ls) = (sum(&top[..4]), sum(left));
        let dc = match (avail_top, avail_left) {
            (true, true) => (ts + ls + 4) >> 3,
            (true, false) => (ts + 2) >> 2,
            (false, true) => (ls + 2) >> 2,
            (false, false) => 128,
        };
        if rusty_h264_accel::intra4x4_pred_all(top, left, corner, dc as u8, &mut out) {
            return out;
        }
    }
    for (m, p) in out.iter_mut().enumerate() {
        *p = intra4x4_pred(m as u8, avail_top, avail_left, top, left, corner);
    }
    out
}

/// ALL NINE Intra_8x8 predictions of one block, `out[mode]` equal to
/// [`intra8x8_pred`]`(mode, ..)`: the encoder's mode search. The per-mode form
/// re-filters the same 25 reference samples for every mode and then evaluates a
/// branch per pixel; here the reference is filtered once, the two-tap and
/// three-tap runs over it are formed once, and every row of every directional mode
/// is an 8-byte window of one of those runs (or of an interleave of the two).
/// Modes whose neighbours are unavailable get defined but meaningless samples.
pub fn intra8x8_pred_all(
    avail_top: bool,
    avail_left: bool,
    avail_corner: bool,
    top: &[u8; 16],
    left: &[u8; 8],
    corner: u8,
    out: &mut [[u8; 64]; 9],
) {
    let _g = crate::prof::scope(crate::prof::Stage::IntraPred);
    // (a + 2b + c + 2) >> 2 over a run whose two ends are repeated once.
    #[inline(always)]
    fn tap3(x: &[u16; 27]) -> [u16; 25] {
        // Samples: at most 4 * 255 + 2.
        core::array::from_fn(|i| ((Ex(x[i]) + Ex(x[i + 1]) * 2 + x[i + 2] + 2) >> 2).0)
    }
    // One run through the corner: l7..l0, corner, t0..t15.
    #[inline(always)]
    fn ends(run: &[u16; 25]) -> [u16; 27] {
        let mut x = [0u16; 27];
        x[1..26].copy_from_slice(run);
        x[0] = run[0];
        x[26] = run[24];
        x
    }
    let mut raw = [0u16; 25];
    for k in 0..8 {
        raw[7 - k] = left[k] as u16;
    }
    raw[8] = corner as u16;
    for k in 0..16 {
        raw[9 + k] = top[k] as u16;
    }
    // Reference filter (8.3.2.2.1): indices l_k = 7 - k, corner = 8, t_k = 9 + k.
    let mut r = tap3(&ends(&raw));
    if !avail_corner {
        r[7] = (3 * raw[7] + raw[6] + 2) >> 2;
        r[9] = (3 * raw[9] + raw[10] + 2) >> 2;
        r[8] = raw[8];
    } else if !(avail_top && avail_left) {
        r[8] = if avail_top {
            (3 * raw[8] + raw[9] + 2) >> 2
        } else if avail_left {
            (3 * raw[8] + raw[7] + 2) >> 2
        } else {
            raw[8]
        };
    }
    // f3[i]: three-tap centred on r[i]; f2[i]: average of r[i], r[i + 1].
    let f3w = tap3(&ends(&r));
    let f3: [u8; 25] = core::array::from_fn(|i| f3w[i] as u8);
    let f2: [u8; 24] = core::array::from_fn(|i| ((Ex(r[i]) + r[i + 1] + 1) >> 1).0 as u8);
    let rb: [u8; 25] = core::array::from_fn(|i| r[i] as u8);

    #[inline(always)]
    fn row(p: &mut [u8; 64], y: usize, run: &[u8], at: usize) {
        p[y * 8..y * 8 + 8].copy_from_slice(&run[at..at + 8]);
    }
    let dc = {
        // eight filtered samples a side
        let sum = |s: &[u16]| s.iter().fold(Ex(0u16), |a, &v| a + v);
        let (sl, st) = (sum(&r[..8]), sum(&r[9..17]));
        if avail_top && avail_left {
            (st + sl + 8).0 >> 4
        } else if avail_top {
            (st + 4).0 >> 3
        } else if avail_left {
            (sl + 4).0 >> 3
        } else {
            128
        }
    };
    out[2] = [dc as u8; 64];
    // Vertical-right: even and odd rows slide over two runs whose first three
    // entries are the samples below the diagonal.
    let mut ve = [0u8; 11];
    let mut vo = [0u8; 11];
    for i in 0..3 {
        ve[i] = f3[3 + 2 * i];
        vo[i] = f3[2 + 2 * i];
    }
    ve[3..].copy_from_slice(&f2[8..16]);
    vo[3..].copy_from_slice(&f3[8..16]);
    // Horizontal-down and horizontal-up: the runs interleaved, two entries a row.
    let mut hd = [0u8; 22];
    let mut hu = [rb[0]; 22];
    for i in 0..8 {
        hd[2 * i] = f2[i];
        hd[2 * i + 1] = f3[i + 1];
    }
    hd[16..].copy_from_slice(&f3[9..15]);
    for i in 0..7 {
        hu[2 * i] = f2[6 - i];
        hu[2 * i + 1] = f3[6 - i];
    }
    for y in 0..8 {
        let j = y >> 1;
        row(&mut out[0], y, &rb, 9);
        out[1][y * 8..y * 8 + 8].fill(rb[7 - y]);
        row(&mut out[3], y, &f3, 10 + y);
        row(&mut out[4], y, &f3, 8 - y);
        row(&mut out[6], y, &hd, 14 - 2 * y);
        row(&mut out[8], y, &hu, 2 * y);
        if y % 2 == 0 {
            row(&mut out[5], y, &ve, 3 - j);
            row(&mut out[7], y, &f2, 9 + j);
        } else {
            row(&mut out[5], y, &vo, 3 - j);
            row(&mut out[7], y, &f3, 10 + j);
        }
    }
}

/// Reconstructs an 8×8 block: inverse-transform the dequantized coefficients,
/// add the prediction, clip. (The 8×8 inverse transform lives in `transform`.)
pub fn add_residual_8x8(res: &[i32; 64], pred: &[i32; 64]) -> [u8; 64] {
    let _g = crate::prof::scope(crate::prof::Stage::Reconstruct);
    let mut out = [0u8; 64];
    for i in 0..64 {
        out[i] = clip_u8(pred[i] + res[i]);
    }
    out
}

/// z-order -> raster permutation of a macroblock's 24 nnz bytes (16 luma + 8
/// chroma). SIMD lane shuffles under `accel`; the scalar form is the oracle.
#[inline]
pub fn nnz_raster_from_z(n: &[u8; 24]) -> [u8; 24] {
    #[cfg(accel)]
    {
        return rusty_h264_accel::nnz_raster_from_z(n);
    }
    #[allow(unreachable_code)]
    [
        n[0], n[1], n[4], n[5], n[2], n[3], n[6], n[7], n[8], n[9], n[12], n[13], n[10], n[11],
        n[14], n[15], n[16], n[17], n[20], n[21], n[18], n[19], n[22], n[23],
    ]
}

#[cfg(test)]
mod reconstruct_8x8_tests {
    use super::*;

    /// The fused 8x8 path (the accel kernel under `accel`) against the decoder's
    /// previous composition: `inverse_core_8x8`, then `add_residual_8x8`.
    #[test]
    fn reconstruct_8x8_into_matches_inverse_core_plus_add() {
        let mut s = 11u32;
        let mut next = || {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            s
        };
        // A few blocks per magnitude under Miri (the H-23 gate runs this crate's
        // lib tests there); the full 300 natively.
        let iters = if cfg!(miri) { 3 } else { 300 };
        for &mag in &[1i32, 16, 256, 4096, 1 << 14] {
            for _ in 0..iters {
                let deq: [i32; 64] = core::array::from_fn(|_| (next() as i32) % (mag + 1));
                let pred_b: [u8; 64] = core::array::from_fn(|_| next() as u8);
                let pred_i: [i32; 64] = core::array::from_fn(|i| pred_b[i] as i32);
                let want = add_residual_8x8(&crate::transform::inverse_core_8x8(&deq), &pred_i);
                let mut got = [0u8; 64];
                reconstruct_8x8_into(&deq, &pred_b, 0, 8, &mut got, 0, 8);
                assert_eq!(got, want, "mag={mag}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every mode and availability over noise and the two extremes.
    #[test]
    fn intra8x8_matches_the_spec_formulas() {
        let mut s = 0x1357_9BDFu32;
        let mut next = |round: u32| {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            match round % 3 {
                0 => (s >> 16) as u8,
                1 => ((s >> 31) * 255) as u8,
                _ => 255 - (s >> 30) as u8,
            }
        };
        for round in 0..if cfg!(miri) { 3 } else { 600 } {
            let top: [u8; 16] = core::array::from_fn(|_| next(round));
            let left: [u8; 8] = core::array::from_fn(|_| next(round));
            let corner = next(round);
            for mode in 0..=9u8 {
                for a in 0..8 {
                    let (t, l, c) = (a & 1 != 0, a & 2 != 0, a & 4 != 0);
                    assert_eq!(
                        intra8x8_pred(mode, t, l, c, &top, &left, corner),
                        intra8x8_scalar(mode, t, l, c, &top, &left, corner),
                        "mode {mode} top {t} left {l} corner {c}"
                    );
                }
            }
        }
    }

    /// The Intra_4x4 nine-at-once form against the per-mode one, over every mode
    /// whose neighbours exist.
    #[test]
    fn intra4x4_all_modes_match_the_per_mode_form() {
        let mut s = 11u32;
        let mut next = || {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (s >> 11) as u8
        };
        let iters = if cfg!(miri) { 4 } else { 4000 };
        for i in 0..iters {
            let hard = i % 3 == 0;
            let mut px = || if hard { (next() & 1) * 255 } else { next() };
            let top: [u8; 8] = core::array::from_fn(|_| px());
            let left: [u8; 4] = core::array::from_fn(|_| px());
            let corner = px();
            for (t, l) in [(true, true), (true, false), (false, true), (false, false)] {
                let all = intra4x4_pred_all(t, l, &top, &left, corner);
                for m in 0..9u8 {
                    let usable = match m {
                        0 | 3 | 7 => t,
                        1 | 8 => l,
                        2 => true,
                        _ => t && l,
                    };
                    if usable {
                        let one = intra4x4_pred(m, t, l, &top, &left, corner);
                        assert_eq!(all[m as usize], one, "mode {m} top {t} left {l}");
                    }
                }
            }
        }
    }

    /// The nine-at-once form against the per-mode one, for every availability
    /// combination and every mode, on random and extreme references.
    #[test]
    fn intra8x8_all_modes_match_the_per_mode_form() {
        let mut s = 7u32;
        let mut next = || {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (s >> 11) as u8
        };
        let iters = if cfg!(miri) { 4 } else { 600 };
        for i in 0..iters {
            let hard = i % 3 == 0;
            let mut px = || if hard { (next() & 1) * 255 } else { next() };
            let top: [u8; 16] = core::array::from_fn(|_| px());
            let left: [u8; 8] = core::array::from_fn(|_| px());
            let corner = px();
            for a in 0..8u8 {
                let (t, l, c) = (a & 1 != 0, a & 2 != 0, a & 4 != 0);
                let mut all = [[0u8; 64]; 9];
                intra8x8_pred_all(t, l, c, &top, &left, corner, &mut all);
                for m in 0..9u8 {
                    let one = intra8x8_pred(m, t, l, c, &top, &left, corner);
                    assert_eq!(all[m as usize], one, "mode {m} avail {a:03b}");
                }
            }
        }
    }

    #[test]
    fn intra8x8_dc_no_neighbors_is_128() {
        let p = intra8x8_pred(2, false, false, false, &[0; 16], &[0; 8], 0);
        assert!(p.iter().all(|&v| v == 128));
    }

    #[test]
    fn intra8x8_vertical_copies_filtered_top() {
        // Flat top → filtered top is the same flat value → every column equals it.
        let p = intra8x8_pred(0, true, false, false, &[90; 16], &[0; 8], 0);
        assert!(p.iter().all(|&v| v == 90));
    }

    #[test]
    fn intra8x8_horizontal_is_constant_per_row() {
        let mut left = [0u8; 8];
        for (i, v) in left.iter_mut().enumerate() {
            *v = (10 * i + 20) as u8;
        }
        let p = intra8x8_pred(1, false, true, false, &[0; 16], &left, 0);
        // Each row constant; filtering blurs values but row 0..7 stay monotone-ish.
        for y in 0..8 {
            for x in 1..8 {
                assert_eq!(p[y * 8 + x], p[y * 8], "row {y} not constant");
            }
        }
    }

    #[test]
    fn luma_dc_no_neighbors_is_128() {
        assert_eq!(luma16x16_dc(false, false, &[0; 16], &[0; 16]), 128);
    }

    #[test]
    fn luma_dc_averages_neighbors() {
        let top = [100u8; 16];
        let left = [200u8; 16];
        // (1600 + 3200 + 16) >> 5 = 150
        assert_eq!(luma16x16_dc(true, true, &top, &left), 150);
        assert_eq!(luma16x16_dc(true, false, &top, &left), 100);
        assert_eq!(luma16x16_dc(false, true, &top, &left), 200);
    }

    #[test]
    fn chroma_dc_unavailable_is_128() {
        let p = chroma8x8_dc(false, false, &[0; 8], &[0; 8]);
        assert!(p.iter().all(|&x| x == 128));
    }

    #[test]
    fn chroma_qp_mapping() {
        assert_eq!(chroma_qp(20), 20);
        assert_eq!(chroma_qp(30), 29);
        assert_eq!(chroma_qp(51), 39);
    }

    #[test]
    fn nc_derivation() {
        assert_eq!(nc_from_neighbors(Some(3), Some(4)), 4);
        assert_eq!(nc_from_neighbors(Some(5), None), 5);
        assert_eq!(nc_from_neighbors(None, None), 0);
    }

    #[test]
    fn intra4x4_vertical_copies_top() {
        let top = [10, 20, 30, 40, 0, 0, 0, 0];
        let p = intra4x4_pred(0, true, false, &top, &[0; 4], 0);
        for y in 0..4 {
            assert_eq!(&p[y * 4..y * 4 + 4], &[10, 20, 30, 40]);
        }
    }

    #[test]
    fn intra4x4_horizontal_copies_left() {
        let left = [11, 22, 33, 44];
        let p = intra4x4_pred(1, false, true, &[0; 8], &left, 0);
        for y in 0..4 {
            assert!(p[y * 4..y * 4 + 4].iter().all(|&v| v == left[y]));
        }
    }

    /// The one-register form against the spec-formula form: every mode, every
    /// availability, on noise and on extremes.
    #[test]
    fn intra4x4_edges_match_spec_form() {
        let mut s = 0x2545_F491u32;
        let mut next = || {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            match s >> 30 {
                0 => 0,
                1 => 255,
                _ => (s >> 16) as u8,
            }
        };
        for _ in 0..4000 {
            let (top, left) = ([(); 8].map(|_| next()), [(); 4].map(|_| next()));
            let corner = next();
            let e = i4_edges(u64::from_le_bytes(top), u32::from_be_bytes(left), corner);
            for mode in 0..=9 {
                for a in 0..4 {
                    let (at, al) = (a & 1 != 0, a & 2 != 0);
                    assert_eq!(
                        intra4x4_pred_edges(mode, at, al, &e),
                        intra4x4_pred(mode, at, al, &top, &left, corner),
                        "mode {mode} top {at} left {al}"
                    );
                }
            }
        }
    }

    #[test]
    fn intra4x4_dc_averages() {
        let top = [10, 10, 10, 10, 0, 0, 0, 0];
        let left = [30, 30, 30, 30];
        // (40 + 120 + 4) >> 3 = 20
        let p = intra4x4_pred(2, true, true, &top, &left, 0);
        assert!(p.iter().all(|&v| v == 20));
        // top only: (40 + 2) >> 2 = 10
        let p2 = intra4x4_pred(2, true, false, &top, &left, 0);
        assert!(p2.iter().all(|&v| v == 10));
        // neither: 128
        let p3 = intra4x4_pred(2, false, false, &top, &left, 0);
        assert!(p3.iter().all(|&v| v == 128));
    }
}
