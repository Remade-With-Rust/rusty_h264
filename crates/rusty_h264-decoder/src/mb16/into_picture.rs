//! Inter prediction and residual, straight in the picture being decoded.
//!
//! A predicted macroblock used to live in a 384-byte scratch block: every partition was
//! motion-compensated into a packed staging buffer, copied to its rows of the scratch
//! block, and the scratch block was copied to the picture block by block with the
//! residual added on the way. Here the last instruction of the motion compensation
//! stores a row where it belongs in the picture, the second reference of a bi-predicted
//! block is averaged onto the first in the same store, weights are applied in place, and
//! only blocks that carry coefficients are touched again.
//!
//! The parse thread ([`super::FrameDecoder`]) and the reconstruction worker
//! ([`super::PixelCtx`]) both call these functions.

use super::{WeightTable, DQ8_FLAT, DQ_FLAT_SCAN, ZERO_CAC, ZERO_LUMA_SCAN};
use crate::{Ref, RefFrame, LPAD};
use rusty_h264_common::geom::Ix;
use rusty_h264_common::inter::{bi_weight_onto, mc_into, weight_rows, PlanesMut, RefPlanes};
use rusty_h264_common::predict::{add_4x4_dc_at, add_4x4_scan_at, add_8x8_at, add_8x8_dc4_at, LUMA_4X4_SCAN_XY};
use rusty_h264_common::transform::{
    dequantize_8x8_dq, inverse_quant_chroma_dc, inverse_quant_chroma_dc_weighted, Dequant8Qp, DequantQp,
};

/// The picture under reconstruction of a `FrameDecoder` or `PixelCtx`, borrowed field by
/// field so its reference lists stay readable.
macro_rules! picture {
    ($s:expr) => {
        rusty_h264_common::inter::PlanesMut {
            y: &mut $s.rec_y,
            u: &mut $s.rec_u,
            v: &mut $s.rec_v,
            ls: $s.cw,
            cs: $s.ccw,
        }
    };
}
pub(super) use picture;

/// Runs `f` on the padded planes of a reference: at once for a finished picture, after
/// waiting for its rows (and under its locks) for one another thread is still decoding.
#[inline(always)]
fn with_planes(rf: &RefFrame, f: impl FnOnce(&RefPlanes)) {
    let of = |y, u, v| RefPlanes { y, u, v, pad: LPAD, w: rf.cw, h: rf.ch };
    if rf.live.is_none() {
        match rf.frozen.get() {
            Some(p) => f(&of(&p.py, &p.pu, &p.pv)),
            None => f(&of(&rf.py, &rf.pu, &rf.pv)),
        }
    } else {
        let (y, u, v) = (rf.luma_guard(rf.ch), rf.chroma_guard(0, rf.ch), rf.chroma_guard(1, rf.ch));
        f(&of(&y, &u, &v));
    }
}

/// Predicts the `w * h` luma block at picture position `(x, y)`, and its chroma, from
/// `rf` into `pic`; with `avg`, averaged onto the prediction already there.
#[inline(never)]
fn block(rf: &RefFrame, pic: &mut PlanesMut, x: usize, y: usize, w: usize, h: usize, mv: (i32, i32), avg: bool) {
    let (at_y, at_c) = ((Ix(y) * pic.ls + x).0, (Ix(y / 2) * pic.cs + x / 2).0);
    with_planes(rf, |r| mc_into(r, pic, x, y, at_y, at_c, w, h, mv, avg));
}

/// [`block`] from `rf` into a staging block, then blended onto `pic` with the implicit
/// weights `(w0, w1)` of a bi-predicted block: `pic` holds the list 0 prediction.
#[inline(never)]
fn block_weighted(rf: &RefFrame, pic: &mut PlanesMut, x: usize, y: usize, w: usize, h: usize, mv: (i32, i32), (w0, w1): (i32, i32)) {
    let (mut sy, mut su, mut sv) = ([0u8; 256], [0u8; 64], [0u8; 64]);
    let mut stage = PlanesMut { y: &mut sy, u: &mut su, v: &mut sv, ls: 16, cs: 8 };
    with_planes(rf, |r| mc_into(r, &mut stage, x, y, 0, 0, w, h, mv, false));
    let (at_y, at_c) = ((Ix(y) * pic.ls + x).0, (Ix(y / 2) * pic.cs + x / 2).0);
    bi_weight_onto(&mut pic.y[at_y..], pic.ls, &sy, 16, w, h, w0, w1);
    bi_weight_onto(&mut pic.u[at_c..], pic.cs, &su, 8, w / 2, h / 2, w0, w1);
    bi_weight_onto(&mut pic.v[at_c..], pic.cs, &sv, 8, w / 2, h / 2, w0, w1);
}

/// Explicit list 0 weighting (spec 8.4.2.3) of a predicted block, in place. A plane whose
/// weight is the identity, `1 << denom` with offset 0, is left alone: the formula then
/// returns every sample unchanged. x264 sends a weight table with every P slice, and
/// outside fades most of its entries are that.
fn weight(wt: &WeightTable, refi: usize, pic: &mut PlanesMut, x: usize, y: usize, w: usize, h: usize) {
    let (lw, lo) = wt.luma_wo(0, refi);
    if (lw, lo) != (1 << wt.luma_log2_denom, 0) {
        weight_rows(&mut pic.y[(Ix(y) * pic.ls + x).0..], pic.ls, w, h, lw, lo, wt.luma_log2_denom);
    }
    let at = (Ix(y / 2) * pic.cs + x / 2).0;
    for cc in 0..2 {
        let (cw, co) = wt.chroma_wo(0, refi, cc);
        if (cw, co) != (1 << wt.chroma_log2_denom, 0) {
            let plane = if cc == 0 { &mut *pic.u } else { &mut *pic.v };
            weight_rows(&mut plane[at..], pic.cs, w / 2, h / 2, cw, co, wt.chroma_log2_denom);
        }
    }
}

/// The prediction from a reference its list does not have, which only a damaged stream
/// asks for: zeros. The picture's planes are recycled, so leaving the block alone would
/// show samples of some earlier picture.
#[cold]
#[inline(never)]
fn blank(pic: &mut PlanesMut, x: usize, y: usize, w: usize, h: usize) {
    let (at_y, at_c) = (y * pic.ls + x, y / 2 * pic.cs + x / 2);
    for (plane, at, stride, w, h) in [
        (&mut *pic.y, at_y, pic.ls, w, h),
        (&mut *pic.u, at_c, pic.cs, w / 2, h / 2),
        (&mut *pic.v, at_c, pic.cs, w / 2, h / 2),
    ] {
        for r in 0..h {
            if let Some(row) = plane.get_mut(at + r * stride..at + r * stride + w) {
                row.fill(0);
            }
        }
    }
}

/// One list 0 partition: prediction, then its explicit weight if the slice has a table.
pub(super) fn p_part(refs: &[Ref], wt: Option<&WeightTable>, pic: &mut PlanesMut, refi: usize, x: usize, y: usize, w: usize, h: usize, mv: (i32, i32)) {
    let Some(rf) = refs.get(refi) else {
        return blank(pic, x, y, w, h);
    };
    block(rf, pic, x, y, w, h, mv, false);
    if let Some(wt) = wt {
        weight(wt, refi, pic, x, y, w, h);
    }
}

/// One 4x4 block's motion as a single comparable word: reference slot, then vector.
#[inline(always)]
pub(super) fn motion_key(mv: (i16, i16), refi: usize) -> u64 {
    (refi as u64) << 32 | (mv.1 as u16 as u64) << 16 | mv.0 as u16 as u64
}

/// A P macroblock from the motion of its sixteen 4x4 blocks (raster order).
///
/// MC-CALL COALESCING: the interpolation filters work per output sample, so blocks with
/// equal motion may be predicted in one wider call. The rectangles tried are the
/// partition shapes of the standard: whole macroblock, halves, then each quadrant whole,
/// halved or in four.
pub(super) fn p_macroblock(refs: &[Ref], wt: Option<&WeightTable>, pic: &mut PlanesMut, mbx: usize, mby: usize, k: &[u64; 16]) {
    let _ms = rusty_h264_common::prof::scope(rusty_h264_common::prof::Stage::DecMcStage);
    let mut rect = |x4: usize, y4: usize, w: usize, h: usize| {
        let m = k[(Ix(y4) * 4 + x4).0 & 15];
        let mv = (m as i16 as i32, (m >> 16) as i16 as i32);
        p_part(refs, wt, pic, (m >> 32) as usize, (Ix(mbx) * 16 + Ix(x4) * 4).0, (Ix(mby) * 16 + Ix(y4) * 4).0, w, h, mv);
    };
    // A half or the whole can only be uniform if its quadrants are: decide those first,
    // then compare the four quadrants by their first block.
    let quad = |q: usize| [k[q], k[q + 1], k[q + 4], k[q + 5]];
    let same = |q: usize| {
        let [a, b, c, d] = quad(q);
        (a ^ b) | (a ^ c) | (a ^ d) == 0
    };
    if same(0) && same(2) && same(8) && same(10) {
        let (a, b, c, d) = (k[0], k[2], k[8], k[10]);
        if (a ^ b) | (a ^ c) | (a ^ d) == 0 {
            return rect(0, 0, 16, 16);
        }
        if a == b && c == d {
            rect(0, 0, 16, 8);
            return rect(0, 2, 16, 8);
        }
        if a == c && b == d {
            rect(0, 0, 8, 16);
            return rect(2, 0, 8, 16);
        }
    }
    for (x, y) in [(0, 0), (2, 0), (0, 2), (2, 2)] {
        let [a, b, c, d] = quad((Ix(y) * 4 + x).0);
        if (a ^ b) | (a ^ c) | (a ^ d) == 0 {
            rect(x, y, 8, 8);
        } else if a == b && c == d {
            rect(x, y, 8, 4);
            rect(x, y + 1, 8, 4);
        } else if a == c && b == d {
            rect(x, y, 4, 8);
            rect(x + 1, y, 4, 8);
        } else {
            for j in 0..4 {
                rect(x + (j & 1), y + (j >> 1), 4, 4);
            }
        }
    }
}

/// One B region from its per-list references (negative: list unused) and vectors, with
/// the implicit weights of the pair when the slice uses them.
///
/// The indexes are clamped to their lists: a damaged stream can code one past the end,
/// and a wrong picture is the right answer to that, not a panic.
pub(super) fn b_region(
    refs: &[Ref],
    refs1: &[Ref],
    weights: Option<(i32, i32)>,
    pic: &mut PlanesMut,
    (x, y, w, h): (usize, usize, usize, usize),
    (refi0, mv0): (i32, (i32, i32)),
    (refi1, mv1): (i32, (i32, i32)),
) {
    let _gb = rusty_h264_common::prof::scope(rusty_h264_common::prof::Stage::DecBMc);
    let slot = |l: &[Ref], i: i32| (i >= 0).then(|| (i as usize).min(l.len().saturating_sub(1)));
    let (s0, s1) = (slot(refs, refi0), slot(refs1, refi1));
    let (r0, r1) = (s0.and_then(|i| refs.get(i)), s1.and_then(|i| refs1.get(i)));
    if (s0.is_some() && r0.is_none()) || (s1.is_some() && r1.is_none()) {
        return blank(pic, x, y, w, h);
    }
    let onto = r0.is_some();
    if let Some(r) = r0 {
        block(r, pic, x, y, w, h, mv0, false);
    }
    if let Some(r) = r1 {
        match weights {
            // 32:32 is `(32p + 32q + 32) >> 6`, the plain rounded average.
            Some(ww) if onto && ww != (32, 32) => block_weighted(r, pic, x, y, w, h, mv1, ww),
            _ => block(r, pic, x, y, w, h, mv1, onto),
        }
    }
}

/// `0x80` in every byte of `v` that is not zero. Counts are at most 64, so no byte of the
/// sum carries into the next.
#[inline(always)]
fn nonzero_bytes(v: [u8; 8]) -> u64 {
    u64::from_le_bytes(v).wrapping_add(0x7f7f_7f7f_7f7f_7f7f) & 0x8080_8080_8080_8080
}

/// Adds an inter macroblock's residual to the prediction already in the picture.
///
/// `nnzs` holds the parsed coefficient counts: luma 4x4 blocks in decoding order (an 8x8
/// block's in its four slots), then the four blocks of each chroma plane. A block with
/// none is finished by its prediction and costs nothing here. A `None` coefficient plane
/// means the parse wrote nothing there.
#[allow(clippy::too_many_arguments)]
pub(super) fn add_residual(
    pic: &mut PlanesMut,
    scaling: Option<&[[i32; 16]; 6]>,
    scaling8: Option<&[[i32; 64]; 2]>,
    (qp, qpc): (u8, u8),
    (mb_x, mb_y): (usize, usize),
    luma_scan: Option<&[[i32; 16]; 16]>,
    luma8: Option<&[[i32; 64]; 4]>,
    cdc: &[[i32; 4]; 2],
    cac: Option<&[[[i32; 16]; 4]; 2]>,
    cbp_chroma: u32,
    nnzs: &[u8; 24],
) {
    let _g = rusty_h264_common::prof::scope(rusty_h264_common::prof::Stage::DecResidAdd);
    let (ls, cs) = (pic.ls, pic.cs);
    let at = ((Ix(mb_y) * ls + mb_x) * 16).0;
    let half = |k: usize| nonzero_bytes(core::array::from_fn(|i| nnzs[k + i]));
    let coded = [half(0), half(8)];
    if let Some(l8) = luma8 {
        for (b8, levels) in l8.iter().enumerate() {
            if (coded[b8 >> 1] >> ((b8 & 1) * 32)) as u32 != 0 {
                // List 1 is the inter 8x8 luma list; the parse stored raster order.
                let deq = match scaling8 {
                    Some(s) => dequantize_8x8_dq(levels, &Dequant8Qp::build(qp, &s[1])),
                    None => dequantize_8x8_dq(levels, &DQ8_FLAT[(qp as usize).min(51)]),
                };
                add_8x8_at(&deq, pic.y, (Ix(at) + (Ix(b8 >> 1) * ls + (b8 & 1)) * 8).0, ls);
            }
        }
    } else if coded != [0, 0] {
        let scans = luma_scan.unwrap_or(&ZERO_LUMA_SCAN);
        let mut own = None;
        let dq = dequant_scan(scaling, qp, 3, &mut own);
        for (first, mut left) in [(0, coded[0]), (8, coded[1])] {
            while left != 0 {
                let blk = first | (left.trailing_zeros() >> 3) as usize;
                left &= left - 1;
                let (bx, by) = LUMA_4X4_SCAN_XY[blk & 15];
                let (scan, off) = (&scans[blk & 15], (Ix(at) + (Ix(by) * ls + bx) * 4).0);
                if nnzs[blk & 15] == 1 && scan[0] != 0 {
                    // DC only: the transform of one coefficient is flat.
                    add_4x4_dc_at(round6(dequant_first(scan[0], dq)), pic.y, off, ls);
                } else {
                    add_4x4_scan_at::<false>(scan, dq, 0, pic.y, off, ls);
                }
            }
        }
    }
    if cbp_chroma == 0 {
        return;
    }
    let at = ((Ix(mb_y) * cs + mb_x) * 8).0;
    for c in 0..2 {
        let plane = if c == 0 { &mut *pic.u } else { &mut *pic.v };
        let dc = match scaling {
            Some(s) => inverse_quant_chroma_dc_weighted(&cdc[c], qpc, s[4 + c][0]),
            None => inverse_quant_chroma_dc(&cdc[c], qpc),
        };
        let n: [u8; 4] = core::array::from_fn(|k| if cbp_chroma == 2 { nnzs[16 + c * 4 + k] } else { 0 });
        let mut own = None;
        let dq = dequant_scan(scaling, qpc, 4 + c, &mut own);
        let ac = &cac.unwrap_or(&ZERO_CAC)[c];
        add_8x8_of_4x4(plane, at, cs, n, |k| &ac[k & 3], &dc, dq);
    }
}

/// A list's dequantisation constants in scan order: the flat table, or its scaling list.
#[inline]
pub(super) fn dequant_scan<'a>(scaling: Option<&[[i32; 16]; 6]>, qp: u8, list: usize, own: &'a mut Option<DequantQp>) -> &'a DequantQp {
    match scaling {
        Some(s) => own.insert(DequantQp::weighted(qp, &s[list]).in_scan_order()),
        None => &DQ_FLAT_SCAN[(qp as usize).min(51)],
    }
}

/// The inverse transform's last step on a lone DC. A damaged stream can carry any level,
/// so this wraps as the transform's own sums do.
#[inline(always)]
fn round6(d: i32) -> i32 {
    d.wrapping_add(32) >> 6
}

/// The first coefficient of a scan, dequantized.
#[inline]
pub(super) fn dequant_first(level: i32, dq: &DequantQp) -> i32 {
    level.wrapping_mul(dq.ls[0]).wrapping_add(dq.add).wrapping_shr(dq.sr as u32)
}

/// Adds the four 4x4 residuals of an 8x8 block whose first coefficients `dc` were coded
/// apart and are already dequantized (chroma, and a quarter of an Intra_16x16
/// macroblock) onto the prediction in `plane`. `n` says which blocks have levels of
/// their own, fifteen each, which `ac` finds; all three in raster order.
#[inline]
pub(super) fn add_8x8_of_4x4<'a>(
    plane: &mut [u8],
    at: usize,
    stride: usize,
    n: [u8; 4],
    ac: impl Fn(usize) -> &'a [i32; 16],
    dc: &[i32; 4],
    dq: &DequantQp,
) {
    if n == [0; 4] {
        // DC alone: four flat residuals, one pass over the 8x8 block.
        if *dc != [0; 4] {
            add_8x8_dc4_at(dc.map(round6), plane, at, stride);
        }
        return;
    }
    for k in 0..4 {
        let off = (Ix(at) + (Ix(k >> 1) * stride + (k & 1)) * 4).0;
        if n[k] != 0 {
            add_4x4_scan_at::<true>(ac(k), dq, dc[k], plane, off, stride);
        } else if dc[k] != 0 {
            add_4x4_dc_at(round6(dc[k]), plane, off, stride);
        }
    }
}
