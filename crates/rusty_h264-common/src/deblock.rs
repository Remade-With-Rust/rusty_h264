//! In-loop deblocking filter (spec §8.7), all-intra case.
//!
//! Smooths block-edge discontinuities on the reconstructed frame. Because intra
//! prediction uses *pre*-deblocking samples, this runs as a post-pass over the
//! fully-reconstructed frame: macroblocks in raster order, vertical edges then
//! horizontal, filtered in place. For an all-intra picture the boundary
//! strength is positional — 4 on macroblock edges, 3 on internal 4×4 edges.

#[allow(unused_imports)]
use alloc::vec;
use alloc::vec::Vec;

use crate::exact::Ex;
use crate::geom::Ix;

/// `α` threshold indexed by `indexA` (= clipped QP), spec Table 8-16.
#[rustfmt::skip]
const ALPHA: [i32; 52] = [
    0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,
    4,4,5,6,7,8,9,10,12,13,15,17,20,22,25,28,
    32,36,40,45,50,56,63,71,80,90,101,113,127,144,162,182,203,226,255,255,
];

/// `β` threshold indexed by `indexB`.
#[rustfmt::skip]
const BETA: [i32; 52] = [
    0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,
    2,2,2,3,3,3,3,4,4,4,6,6,7,7,8,8,
    9,9,10,10,11,11,12,12,13,13,14,14,15,15,16,16,17,17,18,18,
];

/// `tc0` indexed by `[indexA][bS-1]` for bS ∈ {1,2,3}.
#[rustfmt::skip]
const TC0: [[i32; 3]; 52] = [
    [0,0,0],[0,0,0],[0,0,0],[0,0,0],[0,0,0],[0,0,0],[0,0,0],[0,0,0],
    [0,0,0],[0,0,0],[0,0,0],[0,0,0],[0,0,0],[0,0,0],[0,0,0],[0,0,0],
    [0,0,0],[0,0,1],[0,0,1],[0,0,1],[0,0,1],[0,1,1],[0,1,1],[1,1,1],
    [1,1,1],[1,1,1],[1,1,1],[1,1,2],[1,1,2],[1,1,2],[1,1,2],[1,2,3],
    [1,2,3],[2,2,3],[2,2,4],[2,3,4],[2,3,4],[3,3,5],[3,4,6],[3,4,6],
    [4,5,7],[4,5,8],[4,6,9],[5,7,10],[6,8,11],[6,8,13],[7,10,14],[8,11,16],
    [9,12,18],[10,13,20],[11,15,23],[13,17,25],
];

// The scalar per-line filters below are the `#[cfg(not(accel))]` production
// path in `filter_frame_rows` (default-features build — no SIMD crate). Under
// the accel cfg they compile out entirely, so don't let an --all-features
// dead-code pass fool you into deleting them (it did, once).
#[cfg(not(accel))]
#[inline]
fn clip1(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[cfg(not(accel))]
#[inline]
fn clip3(lo: i32, hi: i32, v: i32) -> i32 {
    v.clamp(lo, hi)
}

/// One sample line crossing an edge: `p3..p0 | q0..q3` (indices 0..3 from the
/// edge outward). Reads/writes a plane along `stride`-spaced positions.
#[cfg(not(accel))]
struct Line {
    /// Byte offset of q0 (the first sample on the "right"/"below" side).
    base: usize,
    /// Step between adjacent samples across the edge (1 horizontally, `stride`
    /// vertically).
    step: isize,
}

/// Filters luma samples across one edge line. `bs` is 3 (internal) or 4 (MB edge).
#[cfg(not(accel))]
fn filter_luma_line(plane: &mut [u8], line: &Line, bs: i32, alpha: i32, beta: i32, tc0: i32) {
    let at = |i: isize| -> i32 { plane[(line.base as isize + i * line.step) as usize] as i32 };
    let (p0, p1, p2, p3) = (at(-1), at(-2), at(-3), at(-4));
    let (q0, q1, q2, q3) = (at(0), at(1), at(2), at(3));

    if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
        return;
    }
    let set = |plane: &mut [u8], i: isize, v: u8| {
        plane[(line.base as isize + i * line.step) as usize] = v;
    };
    let ap = (p2 - p0).abs();
    let aq = (q2 - q0).abs();

    if bs < 4 {
        let tc = tc0 + (ap < beta) as i32 + (aq < beta) as i32;
        let delta = clip3(-tc, tc, (((q0 - p0) << 2) + (p1 - q1) + 4) >> 3);
        set(plane, -1, clip1(p0 + delta));
        set(plane, 0, clip1(q0 - delta));
        if ap < beta {
            let d = clip3(-tc0, tc0, (p2 + ((p0 + q0 + 1) >> 1) - (p1 << 1)) >> 1);
            set(plane, -2, clip1(p1 + d));
        }
        if aq < beta {
            let d = clip3(-tc0, tc0, (q2 + ((p0 + q0 + 1) >> 1) - (q1 << 1)) >> 1);
            set(plane, 1, clip1(q1 + d));
        }
    } else {
        let strong = (p0 - q0).abs() < (alpha >> 2) + 2;
        if strong && ap < beta {
            set(
                plane,
                -1,
                clip1((p2 + 2 * p1 + 2 * p0 + 2 * q0 + q1 + 4) >> 3),
            );
            set(plane, -2, clip1((p2 + p1 + p0 + q0 + 2) >> 2));
            set(plane, -3, clip1((2 * p3 + 3 * p2 + p1 + p0 + q0 + 4) >> 3));
        } else {
            set(plane, -1, clip1((2 * p1 + p0 + q1 + 2) >> 2));
        }
        if strong && aq < beta {
            set(
                plane,
                0,
                clip1((q2 + 2 * q1 + 2 * q0 + 2 * p0 + p1 + 4) >> 3),
            );
            set(plane, 1, clip1((q2 + q1 + q0 + p0 + 2) >> 2));
            set(plane, 2, clip1((2 * q3 + 3 * q2 + q1 + q0 + p0 + 4) >> 3));
        } else {
            set(plane, 0, clip1((2 * q1 + q0 + p1 + 2) >> 2));
        }
    }
}

/// [`filter_luma_line`] specialized for VERTICAL edges (`step == 1`): the
/// eight samples `p3..p0|q0..q3` are the CONSECUTIVE bytes around `base`, so
/// one fixed-extent window (`&mut x[a..][..8]` — the shape whose length LLVM
/// keeps literal) replaces eight checked strided indexings. Bit-identical to
/// the strided form by `contig_line_filters_match_strided`, which keeps the
/// strided original (still the horizontal-path production code) as the oracle.
#[cfg(not(accel))]
fn filter_luma_line_contig(
    plane: &mut [u8],
    base: usize,
    bs: i32,
    alpha: i32,
    beta: i32,
    tc0: i32,
) {
    let w = &mut plane[base - 4..][..8];
    let (p0, p1, p2, p3) = (w[3] as i32, w[2] as i32, w[1] as i32, w[0] as i32);
    let (q0, q1, q2, q3) = (w[4] as i32, w[5] as i32, w[6] as i32, w[7] as i32);
    if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
        return;
    }
    let ap = (p2 - p0).abs();
    let aq = (q2 - q0).abs();
    if bs < 4 {
        let tc = tc0 + (ap < beta) as i32 + (aq < beta) as i32;
        let delta = clip3(-tc, tc, (((q0 - p0) << 2) + (p1 - q1) + 4) >> 3);
        w[3] = clip1(p0 + delta);
        w[4] = clip1(q0 - delta);
        if ap < beta {
            let d = clip3(-tc0, tc0, (p2 + ((p0 + q0 + 1) >> 1) - (p1 << 1)) >> 1);
            w[2] = clip1(p1 + d);
        }
        if aq < beta {
            let d = clip3(-tc0, tc0, (q2 + ((p0 + q0 + 1) >> 1) - (q1 << 1)) >> 1);
            w[5] = clip1(q1 + d);
        }
    } else {
        let strong = (p0 - q0).abs() < (alpha >> 2) + 2;
        if strong && ap < beta {
            w[3] = clip1((p2 + 2 * p1 + 2 * p0 + 2 * q0 + q1 + 4) >> 3);
            w[2] = clip1((p2 + p1 + p0 + q0 + 2) >> 2);
            w[1] = clip1((2 * p3 + 3 * p2 + p1 + p0 + q0 + 4) >> 3);
        } else {
            w[3] = clip1((2 * p1 + p0 + q1 + 2) >> 2);
        }
        if strong && aq < beta {
            w[4] = clip1((q2 + 2 * q1 + 2 * q0 + 2 * p0 + p1 + 4) >> 3);
            w[5] = clip1((q2 + q1 + q0 + p0 + 2) >> 2);
            w[6] = clip1((2 * q3 + 3 * q2 + q1 + q0 + p0 + 4) >> 3);
        } else {
            w[4] = clip1((2 * q1 + q0 + p1 + 2) >> 2);
        }
    }
}

/// [`filter_chroma_line`] specialized for VERTICAL edges — the 4-byte twin of
/// [`filter_luma_line_contig`], same oracle test.
#[cfg(not(accel))]
fn filter_chroma_line_contig(
    plane: &mut [u8],
    base: usize,
    bs: i32,
    alpha: i32,
    beta: i32,
    tc0: i32,
) {
    let w = &mut plane[base - 2..][..4];
    let (p0, p1) = (w[1] as i32, w[0] as i32);
    let (q0, q1) = (w[2] as i32, w[3] as i32);
    if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
        return;
    }
    if bs < 4 {
        let tc = tc0 + 1;
        let delta = clip3(-tc, tc, (((q0 - p0) << 2) + (p1 - q1) + 4) >> 3);
        w[1] = clip1(p0 + delta);
        w[2] = clip1(q0 - delta);
    } else {
        w[1] = clip1((2 * p1 + p0 + q1 + 2) >> 2);
        w[2] = clip1((2 * q1 + q0 + p1 + 2) >> 2);
    }
}

/// Filters chroma samples across one edge line (only p0/q0 are modified).
#[cfg(not(accel))]
fn filter_chroma_line(plane: &mut [u8], line: &Line, bs: i32, alpha: i32, beta: i32, tc0: i32) {
    let at = |i: isize| -> i32 { plane[(line.base as isize + i * line.step) as usize] as i32 };
    let (p0, p1) = (at(-1), at(-2));
    let (q0, q1) = (at(0), at(1));
    if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
        return;
    }
    let set = |plane: &mut [u8], i: isize, v: u8| {
        plane[(line.base as isize + i * line.step) as usize] = v;
    };
    if bs < 4 {
        let tc = tc0 + 1;
        let delta = clip3(-tc, tc, (((q0 - p0) << 2) + (p1 - q1) + 4) >> 3);
        set(plane, -1, clip1(p0 + delta));
        set(plane, 0, clip1(q0 - delta));
    } else {
        set(plane, -1, clip1((2 * p1 + p0 + q1 + 2) >> 2));
        set(plane, 0, clip1((2 * q1 + q0 + p1 + 2) >> 2));
    }
}

/// Per-4×4-block macroblock info driving boundary-strength derivation.
pub struct BlockInfo<'a> {
    /// `true` if the block is **inter**-coded (an intra block is `!inter`). Taking
    /// the caller's existing inter mask avoids allocating an inverted intra mask
    /// per frame in both the decoder and encoder.
    pub inter: &'a [bool],
    /// Non-zero coefficient count of the block.
    pub nnz: &'a [u8],
    /// List-0 block motion vector (quarter-pel); ignored for intra.
    /// Quarter-pel motion at the GRID's width (see `FrameDecoder::mv_y`).
    pub mv: &'a [(i16, i16)],
    /// List-0 reference *picture identity* (a stable per-picture id — PicOrderCnt
    /// for the decoder, ref index for the encoder; `i32::MIN` = unused/intra).
    /// Boundary strength compares the *set* of reference pictures, so the same
    /// picture used via different lists matches (spec §8.7.2.1).
    /// NARROWED i32 -> i8 (2026-09-07). A `ref_idx` is -1..31 by the spec
    /// (7.4.5.1: `num_ref_idx_active` is at most 32), so three of every four
    /// bytes were padding on a grid the decoder re-arms for EVERY picture -- the
    /// copy census priced the two reference grids at 138 MB of `memset` over a
    /// 60-frame 720p decode, out of 734 MB for the whole per-picture re-arm.
    pub ref_id: &'a [i8],
    /// List-1 motion + reference identity for B blocks (`ref_id1 = i32::MIN`
    /// everywhere for P/I, so the extra slot is a no-op there).
    pub mv1: &'a [(i16, i16)],
    pub ref_id1: &'a [i8],
    /// Block-grid width (`mb_w * 4`).
    pub w4: usize,
    /// Per-macroblock `transform_size_8x8_flag` (length `mb_w * mb_h`). When set,
    /// the macroblock's internal 4×4 luma edges (sample columns/rows 4 and 12)
    /// are *not* transform boundaries and must not be filtered (spec §8.7).
    pub t8x8: &'a [bool],
    /// Boundary strengths already derived by the caller, one entry per macroblock
    /// in raster order. Empty = derive them here (the decoder path).
    pub bs: &'a [MbBs],
    /// OPTIONAL reference→identity maps (Brick: WHYS Part 15 item 2). When
    /// non-empty, `ref_id`/`ref_id1` hold RAW per-block reference INDICES
    /// (negative = none) and these ≤16-entry tables map index → picture
    /// identity (POC). This lets the decoder pass its `ref_idx` grids directly
    /// instead of materializing two frame-wide pre-mapped `Vec<i32>` shims
    /// (230-460 KB + 57,600 mapped elements per frame). Empty = `ref_id`
    /// already carries identities (the encoder path and all older callers).
    pub poc0: &'a [i32],
    pub poc1: &'a [i32],
    /// Per-macroblock derivation CLASS (`MB_KIND_*`), one entry per macroblock in
    /// raster order. Empty, or `MB_KIND_UNSET`, means "not classified" and the
    /// blind gather+derive runs for that macroblock.
    ///
    /// SAFETY-BY-DESIGN: an unclassified macroblock costs SPEED, never
    /// correctness. That inversion is deliberate — the alternative design, where
    /// the producer must hit every macroblock exit point or strengths silently go
    /// wrong, is exactly the failure `MbBs::UNSET` exists to guard against.
    ///
    /// The producer must be CONSERVATIVE. In particular `B_Skip` and
    /// `B_Direct_16x16` are NOT `MB_KIND_SKIP`: their motion comes from direct
    /// prediction and may differ per 4x4 sub-block, so internal edges can legally
    /// reach strength 1. Only classify what is uniform BY SYNTAX.
    pub kind: &'a [u8],
}

/// Not classified — take the blind path. Any value outside `0..=3` behaves this way.
pub const MB_KIND_UNSET: u8 = 255;
pub const MB_KIND_INTRA: u8 = 0;
pub const MB_KIND_SKIP: u8 = 1;
pub const MB_KIND_INTER_UNIFORM: u8 = 2;
pub const MB_KIND_INTER: u8 = 3;

impl MbKind {
    /// Decode a producer-supplied class byte. `None` = derive blindly.
    #[inline]
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            MB_KIND_INTRA => Some(MbKind::Intra),
            MB_KIND_SKIP => Some(MbKind::Skip),
            MB_KIND_INTER_UNIFORM => Some(MbKind::InterUniform),
            MB_KIND_INTER => Some(MbKind::Inter),
            _ => None,
        }
    }
}

/// One macroblock's boundary strengths: `[edge group][segment]` per direction.
///
/// 32 bytes, mirroring x264's `uint8_t bs[2][8][4]`. Deriving these during ENCODE
/// lets the deblocking pass skip the neighbourhood gather and the derivation.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct MbBs {
    /// Vertical edges (block columns 0..4); index 0 is the macroblock edge.
    pub v: [[u8; 4]; 4],
    /// Horizontal edges (block rows 0..4); index 0 is the macroblock edge.
    pub h: [[u8; 4]; 4],
}

impl MbBs {
    /// "Not yet derived". The macroblock loop has several exits (free skip,
    /// greedy skip, coded) and every one must store its strengths; missing one
    /// leaves zeros, silently disabling deblocking for that macroblock — which is
    /// exactly the bug the byte-identical gate caught during bring-up.
    pub const UNSET: MbBs = MbBs {
        v: [[0xFF; 4]; 4],
        h: [[0xFF; 4]; 4],
    };
}

/// Sentinel for an unused reference slot.
const NO_REF: i32 = i32::MIN;

/// Reference index to picture number for [`row_strengths`], per list: entries with the
/// same picture order count get the same number, whichever list they are in. 0 = no
/// picture. `None` when a list is longer than sixteen entries.
pub fn picture_numbers(poc0: &[i32], poc1: &[i32]) -> Option<[[u8; 16]; 2]> {
    let mut ids = [[0u8; 16]; 2];
    for (ids, list) in ids.iter_mut().zip([poc0, poc1]) {
        if list.len() > ids.len() {
            return None;
        }
        for (id, poc) in ids.iter_mut().zip(list).filter(|(_, &poc)| poc != NO_REF) {
            let first = poc0.iter().chain(poc1).position(|p| p == poc);
            *id = first.map_or(0, |i| i as u8 + 1);
        }
    }
    Some(ids)
}

/// Boundary strengths of macroblock row `r`, one entry of `out` per macroblock, straight
/// from the block grids. `info` holds raw coefficient counts and raw reference indexes,
/// which `ids` resolves; its List-1 grids are empty for a picture without List 1. `above`
/// is as long as `out` and is passed on unchanged from row to row.
///
/// `false`: nothing was written, because this build or CPU has no kernel for it.
#[inline]
pub fn row_strengths(
    info: &BlockInfo,
    ids: &[[u8; 16]; 2],
    r: usize,
    above: &mut [u32],
    out: &mut [MbBs],
) -> bool {
    #[cfg(accel)]
    {
        let first = r * out.len();
        let (Some(t8), Some(kind)) = (info.t8x8.get(first..), info.kind.get(first..)) else {
            return false;
        };
        let g = rusty_h264_accel::BsRow {
            nnz: info.nnz,
            inter: info.inter,
            mv0: info.mv,
            ref0: info.ref_id,
            mv1: info.mv1,
            ref1: info.ref_id1,
            w4: info.w4,
            row: r,
            t8,
            kind,
            intra: MB_KIND_INTRA,
            ids,
        };
        above.len() == out.len()
            && rusty_h264_accel::bs_row(&g, above, |x, s| {
                if let Some(o) = out.get_mut(x) {
                    *o = MbBs { v: s[0], h: s[1] };
                }
            })
    }
    #[cfg(not(accel))]
    {
        let _ = (info, ids, r, above, out);
        false
    }
}

/// The `NO_REF` sentinel in the GRID's width. `BlockInfo::ref_id`/`ref_id1` are
/// `i8` (a `ref_idx` is -1..31), so a scan that compares grid entries to each
/// other needs the sentinel at that width rather than widening every element.
const NO_REF_I8: i8 = i8::MIN;

/// One 4×4 block's deblocking state, gathered into a per-macroblock tile.
///
/// The frame-wide `inter`/`nnz`/`mv`/`ref_id` arrays are indexed `by * w4 + bx`,
/// so deriving boundary strengths straight from them costs ~290 scattered loads
/// per macroblock (each block is re-read by up to four edges, and vertical edge
/// groups stride by `w4`). Gathering the 24 blocks an MB can touch into this
/// contiguous tile once turns all 48 edge decisions into stack/L1 reads. x264
/// gets the same effect from its `scan8` cache, which is what lets its
/// `deblock_strength` kernel be SIMD at ~15 ns/MB.
#[derive(Clone, Copy, Default)]
struct Blk {
    inter: bool,
    /// `nnz != 0` — the count itself never matters, only whether it is non-zero.
    nz: bool,
    ref_id: i32,
    mvx: i32,
    mvy: i32,
    /// List-1 slot (B slices). `NO_REF` on P/I tiles and on uni-L0 blocks, which
    /// keeps every comparison below on its single-list fast path there.
    ref1: i32,
    mv1x: i32,
    mv1y: i32,
}

impl Blk {
    /// REFUTED THREE WAYS — do NOT try to fold these checks again. The six
    /// grids below are separate slices at one index, 33 panic paths, the densest
    /// cluster in either crate. Every technique that removes them costs MORE than
    /// they do, because `gather_tile` calls this 24 times per macroblock and any
    /// per-field fallback is paid 144 times:
    ///
    /// | technique                              | panics | instrs (gather_tile) |
    /// | -------------------------------------- | ------ | -------------------- |
    /// | baseline (this code)                   |   33   |   983                |
    /// | caller-side window slice of all 6 grids |   26   |  1431  (+57.6%)      |
    /// | `.get` + `let ... else { return }`      |    0   |  2410  (+145%)       |
    /// | `.get` + branchless `unwrap_or`         |    0   |  1521  (+54.7%)      |
    ///
    /// Three independent shapes converging on the same answer is the finding:
    /// these checks are cheap, perfectly predicted, and at their floor. Only an
    /// AoS layout (one array of block records instead of six parallel grids)
    /// could change it, and that is a data-structure change, not a fold.
    #[inline]
    fn load(info: &BlockInfo, i: usize) -> Self {
        #[cfg(feature = "profile")]
        census::BLK_LOADS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        // BRANCHLESS fallible reads. Six parallel grids at one index, and no slice
        // can prove anything about the others, so this was 39 panic paths — the
        // last cluster in either crate. `unwrap_or` is a conditional MOVE per
        // field (the `let ... else` form costs +145% here; a caller-side window
        // +57.6%). Keeping it is a measured decision, not an assumption: see the
        // clock note in docs/big-oppy-decoder.md.
        let (mvx, mvy) = info.mv_at(i);
        let (ref1, (mv1x, mv1y)) = if info.ref_id1.is_empty() {
            (NO_REF, (0, 0))
        } else {
            (info.rid1_at(i), info.mv1_at(i))
        };
        Blk {
            inter: info.inter.get(i).copied().unwrap_or(false),
            nz: info.nnz.get(i).copied().unwrap_or(0) != 0,
            ref_id: info.rid_at(i),
            mvx,
            mvy,
            ref1,
            mv1x,
            mv1y,
        }
    }

    /// Whether two blocks are identical for flat-inter purposes (both lists —
    /// on P tiles the list-1 fields are uniformly `NO_REF`/0, so the extra
    /// compares are always-true and the P behaviour is unchanged).
    #[inline]
    fn same_motion(&self, o: &Blk) -> bool {
        self.ref_id == o.ref_id
            && self.mvx == o.mvx
            && self.mvy == o.mvy
            && self.ref1 == o.ref1
            && self.mv1x == o.mv1x
            && self.mv1y == o.mv1y
    }
}

/// The bS==1 motion test on tile entries — mirrors [`BlockInfo::inter_bs1`]
/// exactly (its oracle), including the two-slot B rule, but reads registers
/// instead of strided frame arrays. The single-list fast path fires whenever
/// neither side carries a List-1 slot: all of P, and B edges between uni-L0
/// blocks (equivalent to the general rule at n<=1 — a differing ref covers the
/// differing-slot-count case, two unused slots give false).
#[inline]
fn bs1_tile(p: &Blk, q: &Blk) -> bool {
    if (p.ref1 == NO_REF) & (q.ref1 == NO_REF) {
        // WIN: same |d| >= 4 identity as `pk_differs`, of which this is the per-block
        // twin. `Blk` holds i32 motion, hence the wider cast here.
        let far4 = |d: i32| (d.wrapping_add(3) as u32) >= 7;
        let far = far4(p.mvx - q.mvx) | far4(p.mvy - q.mvy);
        return (p.ref_id != q.ref_id) | ((p.ref_id != NO_REF) & far);
    }
    let used = |b: &Blk| {
        let mut v = [(0i32, (0i32, 0i32)); 2];
        let mut n = 0usize;
        if b.ref_id != NO_REF {
            v[n] = (b.ref_id, (b.mvx, b.mvy));
            n += 1;
        }
        if b.ref1 != NO_REF {
            v[n] = (b.ref1, (b.mv1x, b.mv1y));
            n += 1;
        }
        (v, n)
    };
    let (pv, pn) = used(p);
    let (qv, qn) = used(q);
    if pn != qn {
        return true;
    }
    // WIN: same |d| >= 4 identity, and `|` rather than `||` so the second component
    // carries no branch of its own.
    let far = |a: (i32, i32), b: (i32, i32)| {
        let f = |d: i32| (d.wrapping_add(3) as u32) >= 7;
        f(a.0 - b.0) | f(a.1 - b.1)
    };
    match pn {
        0 => false,
        1 => pv[0].0 != qv[0].0 || far(pv[0].1, qv[0].1),
        _ => {
            let direct = !far(pv[0].1, qv[0].1) && !far(pv[1].1, qv[1].1);
            let swap = !far(pv[0].1, qv[1].1) && !far(pv[1].1, qv[0].1);
            if pv[0].0 == pv[1].0 {
                qv[0].0 != pv[0].0 || qv[1].0 != pv[0].0 || !(direct || swap)
            } else if pv[0].0 == qv[0].0 && pv[1].0 == qv[1].0 {
                !direct
            } else if pv[0].0 == qv[1].0 && pv[1].0 == qv[0].0 {
                !swap
            } else {
                true
            }
        }
    }
}

/// Boundary strength from tile entries (spec §8.7.2.1).
/// Branchless for the same reason as [`BlockInfo::bs_branchless`], but now with
/// every operand already in a register rather than behind a strided load.
/// Production derives intra strengths separately and calls [`bs_inter`]; this
/// full form is kept as the oracle the fast path is pinned against in tests.
#[cfg(test)]
#[inline]
fn bs_tile(p: &Blk, q: &Blk, mb_edge: bool) -> i32 {
    let intra = !(p.inter & q.inter);
    let nz = p.nz | q.nz;
    let moved = bs1_tile(p, q);
    let intra_bs = if mb_edge { 4 } else { 3 };
    let non_intra = if nz { 2 } else { moved as i32 };
    if intra {
        intra_bs
    } else {
        non_intra
    }
}

/// Boundary strength for an edge where BOTH sides are inter — the only case left
/// once the per-macroblock intra fills in [`derive_mb_bs`] have run. It can never
/// return 3 or 4, which is precisely why x264's `deblock_strength` kernel is
/// branch-light enough to vectorise: the intra strengths are not its job.
#[inline]
fn bs_inter(p: &Blk, q: &Blk) -> i32 {
    let nz = p.nz | q.nz;
    let moved = bs1_tile(p, q);
    if nz {
        2
    } else {
        moved as i32
    }
}

/// FILTER-LOOP CENSUS -- runtime-gated (`RS_H264_EDC_STATS=1`), so it measures
/// the SHIPPED accel build. The `census` module below is `--features profile`
/// only, which cannot answer questions about the binary that actually runs.
///
/// Sizes the per-edge glue in `filter_frame_rows`: how many edge groups are
/// tested for all-zero versus how many actually reach a filter kernel, and how
/// many threshold derivations that costs.
pub mod filtstat {
    use crate::atomic::AtomicU64;
    #[cfg_attr(not(feature = "profile"), allow(unused_imports))]
    use core::sync::atomic::{AtomicU8, Ordering::Relaxed};
    /// Macroblocks reaching the edge loops (i.e. past the all-zero early-out).
    pub static FR_MB: AtomicU64 = AtomicU64::new(0);
    /// Macroblocks the all-zero early-out skipped entirely.
    pub static FR_MB_ZERO: AtomicU64 = AtomicU64::new(0);
    /// Luma edge groups: reached the all-zero test / passed it and filtered.
    pub static FR_LUMA_TESTED: AtomicU64 = AtomicU64::new(0);
    pub static FR_LUMA_FILTERED: AtomicU64 = AtomicU64::new(0);
    /// Chroma edge groups: same two counts. Chroma re-tests the SAME `bs_v` /
    /// `bs_h` entries the luma loops already tested.
    pub static FR_CHROMA_TESTED: AtomicU64 = AtomicU64::new(0);
    pub static FR_CHROMA_FILTERED: AtomicU64 = AtomicU64::new(0);
    /// `thresholds()` invocations (2 clamps + 3 table loads each).
    pub static FR_THRESH: AtomicU64 = AtomicU64::new(0);
    /// Edge groups skipped by the transform-8x8 rule.
    pub static FR_T8SKIP: AtomicU64 = AtomicU64::new(0);
    /// Macroblocks that ran the 32-entry u8->i32 widening copy.
    pub static FR_WIDEN: AtomicU64 = AtomicU64::new(0);

    #[inline(always)]
    pub fn on() -> bool {
        #[cfg(not(feature = "profile"))]
        {
            false
        }
        #[cfg(feature = "profile")]
        {
            static V: AtomicU8 = AtomicU8::new(0);
            match V.load(Relaxed) {
                1 => true,
                2 => false,
                _ => {
                    let b = crate::knob("RS_H264_EDC_STATS").is_some();
                    V.store(if b { 1 } else { 2 }, Relaxed);
                    b
                }
            }
        }
    }
    #[inline(always)]
    pub fn bump(c: &AtomicU64, n: u64) {
        #[cfg(feature = "profile")]
        if on() {
            c.fetch_add(n, Relaxed);
        }
        #[cfg(not(feature = "profile"))]
        let _ = (c, n);
    }
    pub fn report() {
        if !on() {
            return;
        }
        let (mb, mbz) = (FR_MB.load(Relaxed), FR_MB_ZERO.load(Relaxed));
        let (lt, lf) = (FR_LUMA_TESTED.load(Relaxed), FR_LUMA_FILTERED.load(Relaxed));
        let (ct, cf) = (
            FR_CHROMA_TESTED.load(Relaxed),
            FR_CHROMA_FILTERED.load(Relaxed),
        );
        eprintln!(
            "FILTROW mb={mb} mb_allzero={mbz} ({:.1}%) luma_tested={lt} luma_filtered={lf} ({:.1}%) chroma_tested={ct} chroma_filtered={cf} ({:.1}%) thresh={} t8skip={} widen={}",
            100.0 * mbz as f64 / (mb + mbz).max(1) as f64,
            100.0 * lf as f64 / lt.max(1) as f64,
            100.0 * cf as f64 / ct.max(1) as f64,
            FR_THRESH.load(Relaxed),
            FR_T8SKIP.load(Relaxed),
            FR_WIDEN.load(Relaxed),
        );
    }
}

/// MB-kind census taps. The four kind counters had NO bump site left after the
/// kind-routing refactor (the census printed `1 macroblocks / PACKED 0` on every
/// run -- a dead instrument, SIMD census 2026-09-05 finding #10), so the
/// packed-vs-general bS derivation share was unmeasurable. No-ops off `profile`.
#[inline(always)]
pub fn census_note_kind(kind: MbKind) {
    #[cfg(feature = "profile")]
    {
        let c = match kind {
            MbKind::Intra => &census::INTRA,
            MbKind::Skip => &census::SKIP,
            MbKind::InterUniform => &census::UNIFORM,
            MbKind::Inter => &census::INTER,
        };
        c.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
    let _ = kind;
}

/// Packed-path tap for the decoder's direct `derive_mb_records` route.
#[inline(always)]
pub fn census_note_packed() {
    #[cfg(feature = "profile")]
    census::PACKED_MB.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

/// MB-KIND CENSUS — measurement only, `--features profile`, so the shipped and
/// benchmarked binaries carry no counter at all (atomics in a 6.5M-call loop have
/// measured ~15% wall inflation elsewhere in this workspace).
///
/// Exists to size the prize of a KIND-AWARE derivation arithmetically before one
/// is built. `derive_mb_kind` already reads nothing for Intra, 9 blocks for Skip
/// and 16 nnz bytes for InterUniform, against 24 blocks across 5-7 grids for the
/// blind `derive_mb` the decoder currently calls — but that only pays if the
/// cheap kinds actually dominate real content. Count first.
#[cfg(feature = "profile")]
pub mod census {
    use crate::atomic::AtomicU64;
    use core::sync::atomic::Ordering;
    pub static INTRA: AtomicU64 = AtomicU64::new(0);
    pub static SKIP: AtomicU64 = AtomicU64::new(0);
    pub static UNIFORM: AtomicU64 = AtomicU64::new(0);
    pub static INTER: AtomicU64 = AtomicU64::new(0);
    /// Block VISITS made by the predicate walk(s). The timing instruments on this
    /// box cannot resolve the fusion (two whole-decode runs disagreed in sign; the
    /// anatomy bench's within-arm spread reached 45%), so the bankable evidence is
    /// the work actually removed, which no amount of drift can move.
    pub static PRED_VISITS: AtomicU64 = AtomicU64::new(0);
    /// Every `Blk::load` — the per-block, multi-array gather that Brick 2 exists to
    /// avoid. This is the PRIMARY evidence for the brick (codec-measurement §15):
    /// one run, drift-immune, and it sizes the win as well as proving it.
    pub static BLK_LOADS: AtomicU64 = AtomicU64::new(0);
    /// Macroblocks that took the PACKED derivation. Coverage matters: a
    /// byte-identical result proves nothing if the path never engaged.
    pub static PACKED_MB: AtomicU64 = AtomicU64::new(0);
    /// Macroblocks that actually REACH the motion-mask derivation (not intra, not
    /// uniform) — the denominator for any kernel prize.
    pub static MASKS_CALLS: AtomicU64 = AtomicU64::new(0);
    /// ...of those, served by the AVX2 single-list kernel (`l1_used == 0`).
    pub static MASKS_KERNEL: AtomicU64 = AtomicU64::new(0);
    /// ...of those, forced to the scalar two-list set-match (`l1_used != 0`).
    /// THIS is the population a two-list kernel would win, and nothing else.
    pub static MASKS_L1: AtomicU64 = AtomicU64::new(0);

    pub fn reset() {
        for c in [
            &INTRA,
            &SKIP,
            &UNIFORM,
            &INTER,
            &PRED_VISITS,
            &BLK_LOADS,
            &PACKED_MB,
            &MASKS_CALLS,
            &MASKS_KERNEL,
            &MASKS_L1,
        ] {
            c.store(0, Ordering::Relaxed);
        }
    }

    /// Per-kind gather cost in BLOCK LOADS, from `derive_mb_kind`'s own structure.
    /// The projection below is a load-count model, not a timing — it says what is
    /// worth measuring, and the measurement still has to happen.
    pub fn dump() {
        let (i, s, u, n) = (
            INTRA.load(Ordering::Relaxed),
            SKIP.load(Ordering::Relaxed),
            UNIFORM.load(Ordering::Relaxed),
            INTER.load(Ordering::Relaxed),
        );
        let tot = (i + s + u + n).max(1);
        eprintln!("--- MB-kind census (deblock bS derivation) — {tot} macroblocks ---");
        for (name, n_mb, blocks) in [
            ("Intra", i, 0u64),
            ("Skip", s, 9),
            ("InterUniform", u, 16),
            ("Inter", n, 24),
        ] {
            eprintln!(
                "  {name:<13} {n_mb:>10} MB  {:>5.1}%   kind-aware gather: {blocks:>2} blocks vs 24 blind",
                100.0 * n_mb as f64 / tot as f64
            );
        }
        eprintln!(
            "  Blk::load GATHER loads:      {}  ({:.2} per MB)",
            BLK_LOADS.load(Ordering::Relaxed),
            BLK_LOADS.load(Ordering::Relaxed) as f64 / tot as f64
        );
        eprintln!(
            "  predicate-walk block VISITS: {}  ({:.2} per MB)",
            PRED_VISITS.load(Ordering::Relaxed),
            PRED_VISITS.load(Ordering::Relaxed) as f64 / tot as f64
        );
        eprintln!(
            "  PACKED-path macroblocks:     {}",
            PACKED_MB.load(Ordering::Relaxed)
        );
        let mc = MASKS_CALLS.load(Ordering::Relaxed).max(1);
        eprintln!(
            "  mask derivations:            {}  (single-list AVX2 kernel {} = {:.1}%, two-list AVX2 kernel {} = {:.1}%; both decline only without AVX2)",
            MASKS_CALLS.load(Ordering::Relaxed),
            MASKS_KERNEL.load(Ordering::Relaxed),
            100.0 * MASKS_KERNEL.load(Ordering::Relaxed) as f64 / mc as f64,
            MASKS_L1.load(Ordering::Relaxed),
            100.0 * MASKS_L1.load(Ordering::Relaxed) as f64 / mc as f64,
        );
        let blind = 24.0 * tot as f64;
        let aware = (0 * i + 9 * s + 16 * u + 24 * n) as f64;
        eprintln!(
            "  => block loads {:.0} -> {:.0}  ({:.1}% of the gather removed)",
            blind,
            aware,
            100.0 * (1.0 - aware / blind)
        );
    }
}

/// Derive one macroblock's 32 boundary strengths (2 directions × 4 edge groups ×
/// 4 segments), x264-style.
///
/// The structural point: `mb_type` is a per-MACROBLOCK syntax element, so a
/// macroblock is wholly intra or wholly inter and intra-ness is not a per-edge
/// property. That turns the two expensive cases into constant fills —
///   * intra macroblock → internal edges are the constant 3, its own macroblock
///     edges the constant 4;
///   * flat inter (skip) macroblock → every internal strength is 0;
/// — and leaves [`bs_inter`] for the rest. Pinned by `derive_matches_per_edge`.
#[inline]
fn derive_mb_bs(
    tile: &Tile,
    mb_x: usize,
    mb_y: usize,
    flat_inter: bool,
    uniform_motion: bool,
    mb_t8: bool,
    bs_v: &mut [[i32; 4]; 4],
    bs_h: &mut [[i32; 4]; 4],
) {
    #[cfg(accel)]
    rusty_h264_accel::census::DRV_MB_BS.base();
    let cur_intra = !tile[1][1].inter;

    #[cfg(feature = "profile")]
    {
        use core::sync::atomic::Ordering::Relaxed;
        let c = if cur_intra {
            &census::INTRA
        } else if flat_inter {
            &census::SKIP
        } else if uniform_motion {
            &census::UNIFORM
        } else {
            &census::INTER
        };
        c.fetch_add(1, Relaxed);
    }

    // ---- macroblock edges: 4 if EITHER side is intra, else an inter compare ----
    if mb_x > 0 {
        bs_v[0] = if cur_intra || !tile[1][0].inter {
            [4; 4]
        } else {
            core::array::from_fn(|seg| bs_inter(&tile[seg + 1][0], &tile[seg + 1][1]))
        };
    }
    if mb_y > 0 {
        bs_h[0] = if cur_intra || !tile[0][1].inter {
            [4; 4]
        } else {
            core::array::from_fn(|seg| bs_inter(&tile[0][seg + 1], &tile[1][seg + 1]))
        };
    }

    // ---- internal edges ----
    if flat_inter {
        return; // all zero by construction (no coefficients, one shared ref+mv)
    }
    for be in 1..4usize {
        // An 8×8-transform macroblock has no transform boundary at 4×4 edges 1/3.
        if mb_t8 && (be == 1 || be == 3) {
            continue;
        }
        if cur_intra {
            bs_v[be] = [3; 4];
            bs_h[be] = [3; 4];
        } else if uniform_motion {
            // Coefficients alone; 0 or 2, no motion compare.
            bs_v[be] = core::array::from_fn(|seg| {
                2 * (tile[seg + 1][be].nz | tile[seg + 1][be + 1].nz) as i32
            });
            bs_h[be] = core::array::from_fn(|seg| {
                2 * (tile[be][seg + 1].nz | tile[be + 1][seg + 1].nz) as i32
            });
        } else {
            // Both sides are inside this macroblock, so no neighbour read at all.
            bs_v[be] =
                core::array::from_fn(|seg| bs_inter(&tile[seg + 1][be], &tile[seg + 1][be + 1]));
            bs_h[be] =
                core::array::from_fn(|seg| bs_inter(&tile[be][seg + 1], &tile[be + 1][seg + 1]));
        }
    }
}

/// What the encoder already knows about a macroblock the moment it finishes
/// coding it. Passing it in turns most macroblocks into constant fills and
/// removes the neighbourhood gather that made deriving in the encode loop cost
/// MORE than deriving in the deblocking pass (the loop's working set is far more
/// contended, so a 24-block gather there evicts live encoder data).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MbKind {
    /// Intra: internal strengths are the constant 3, its own macroblock edges 4.
    /// Needs NO block reads at all.
    Intra,
    /// Skip — no coefficients, one shared reference and motion vector — so every
    /// internal strength is 0 and only the two macroblock edges are derived.
    Skip,
    /// Coded inter with a SINGLE partition (P_L0_16x16 — the fast preset's only
    /// inter mode). All 16 blocks share one reference and motion vector, so no
    /// internal edge can reach strength 1: internal strengths depend on
    /// coefficients alone, and the derivation reads 16 nnz bytes instead of
    /// gathering 24 blocks across four grids.
    InterUniform,
    /// Coded inter, multiple partitions: the full derivation.
    Inter,
}

/// Boundary strengths of an INTRA macroblock, which follow from availability
/// alone -- no grids are read at all.
///
/// Split out of `derive_mb_kind` because it is the ONLY kind the decoder's row
/// derivation asks for: Skip and InterUniform route to the packed
/// `derive_mb_records` arm, and the kind-loads arm that would ask for them is a
/// build-time `false`. With this call site taking the constant directly, nothing
/// in the decoder references `derive_mb_kind` and LTO drops the whole gathering
/// function out of the decode binary.
/// `mb_t8` IS PART OF THE KEY, and that is what lets the consumer stop asking.
///
/// An 8x8-transform macroblock does not filter its internal 4x4 edges (groups 1
/// and 3), and every OTHER producer of stored strengths already encodes that by
/// leaving those groups at zero. This table did not -- it returned 3 there
/// regardless -- so the filter had to re-read the t8x8 grid per macroblock and
/// re-test the edge index to suppress them. Keying the table on t8 as well moves
/// that knowledge to where it is already known, and the constant is still one
/// 32-byte copy: eight entries instead of four.
#[inline]
pub fn intra_mb_bs(mb_x: usize, mb_y: usize, mb_t8: bool) -> MbBs {
    // Constant per (left available, top available, 8x8 transform): one 32-byte
    // copy instead of a zeroed default + two conditional fills + a loop.
    const fn intra_bs(left: bool, top: bool, t8: bool) -> MbBs {
        // Internal 4x4 edge groups are not filtered under the 8x8 transform.
        let i13 = if t8 { [0; 4] } else { [3; 4] };
        MbBs {
            v: [if left { [4; 4] } else { [0; 4] }, i13, [3; 4], i13],
            h: [if top { [4; 4] } else { [0; 4] }, i13, [3; 4], i13],
        }
    }
    const INTRA_BS: [[[MbBs; 2]; 2]; 2] = [
        [
            [intra_bs(false, false, false), intra_bs(false, true, false)],
            [intra_bs(true, false, false), intra_bs(true, true, false)],
        ],
        [
            [intra_bs(false, false, true), intra_bs(false, true, true)],
            [intra_bs(true, false, true), intra_bs(true, true, true)],
        ],
    ];
    INTRA_BS[mb_t8 as usize][(mb_x > 0) as usize][(mb_y > 0) as usize]
}

/// Boundary strengths for a macroblock whose kind the caller already knows.
///
/// `Intra` reads nothing; `Skip` reads one of its own blocks plus the neighbour
/// column/row (9 instead of 24); only `Inter` pays the full gather.
/// `derive_mb_kind_into` writes the deblock loop's `i32` arrays directly.
pub fn derive_mb_kind_into(
    info: &BlockInfo,
    mb_x: usize,
    mb_y: usize,
    kind: MbKind,
    bs_v: &mut [[i32; 4]; 4],
    bs_h: &mut [[i32; 4]; 4],
) {
    #[cfg(accel)]
    rusty_h264_accel::census::DRV_MB_KIND_INTO.base();
    // Direct i32 writes — no MbBs staging + 32 u8→i32 casts.
    *bs_v = [[0; 4]; 4];
    *bs_h = [[0; 4]; 4];
    let (bx0, by0) = (mb_x * 4, mb_y * 4);
    let w4 = info.w4;
    match kind {
        MbKind::Intra => {
            if mb_x > 0 {
                bs_v[0] = [4; 4];
            }
            if mb_y > 0 {
                bs_h[0] = [4; 4];
            }
            for e in 1..4 {
                bs_v[e] = [3; 4];
                bs_h[e] = [3; 4];
            }
        }
        MbKind::Skip => {
            let me = Blk::load(info, by0 * w4 + bx0);
            if mb_x > 0 {
                bs_v[0] = core::array::from_fn(|seg| {
                    let p = Blk::load(info, (by0 + seg) * w4 + bx0 - 1);
                    if p.inter {
                        bs_inter(&p, &me)
                    } else {
                        4
                    }
                });
            }
            if mb_y > 0 {
                bs_h[0] = core::array::from_fn(|seg| {
                    let p = Blk::load(info, (by0 - 1) * w4 + bx0 + seg);
                    if p.inter {
                        bs_inter(&p, &me)
                    } else {
                        4
                    }
                });
            }
        }
        MbKind::InterUniform => {
            // FOUR ROW SLICES. The internal edges read only this macroblock's
            // own sixteen nnz cells, but did it as FORTY-EIGHT separately
            // bounds-checked whole-grid loads (two per edge per segment, for
            // three edges in each orientation). The cells are four contiguous
            // runs of four, so four slices cover every read and `[e]`/`[e-1]`
            // are then provably in range.
            let nz: [&[u8]; 4] = core::array::from_fn(|r| &info.nnz[(by0 + r) * w4 + bx0..][..4]);
            for e in 1..4usize {
                bs_v[e] = core::array::from_fn(|seg| {
                    2 * ((nz[seg][e] != 0) | (nz[seg][e - 1] != 0)) as i32
                });
                bs_h[e] = core::array::from_fn(|seg| {
                    2 * ((nz[e][seg] != 0) | (nz[e - 1][seg] != 0)) as i32
                });
            }
            if mb_x > 0 {
                bs_v[0] = core::array::from_fn(|seg| {
                    let qi = (by0 + seg) * w4 + bx0;
                    let p = Blk::load(info, qi - 1);
                    if p.inter {
                        bs_inter(&p, &Blk::load(info, qi))
                    } else {
                        4
                    }
                });
            }
            if mb_y > 0 {
                bs_h[0] = core::array::from_fn(|seg| {
                    let qi = by0 * w4 + bx0 + seg;
                    let p = Blk::load(info, qi - w4);
                    if p.inter {
                        bs_inter(&p, &Blk::load(info, qi))
                    } else {
                        4
                    }
                });
            }
        }
        MbKind::Inter => {
            let m = derive_mb(info, mb_x, mb_y, false);
            for e in 0..4 {
                for sg in 0..4 {
                    bs_v[e][sg] = m.v[e][sg] as i32;
                    bs_h[e][sg] = m.h[e][sg] as i32;
                }
            }
        }
    }
}

pub fn derive_mb_kind(info: &BlockInfo, mb_x: usize, mb_y: usize, kind: MbKind) -> MbBs {
    #[cfg(accel)]
    rusty_h264_accel::census::DRV_MB_KIND.base();
    census_note_kind(kind);
    let (bx0, by0) = (mb_x * 4, mb_y * 4);
    let w4 = info.w4;
    match kind {
        // `false`: this arm has no `mb_t8` and is the ENCODER's path, whose
        // filter still does its own t8 test. Passing false keeps it byte-exact.
        MbKind::Intra => intra_mb_bs(mb_x, mb_y, false),
        MbKind::Skip => {
            // Internal strengths stay 0: no coefficients and one shared (ref, mv)
            // means no internal edge can reach strength 1 or 2.
            let mut m = MbBs::default();
            let me = Blk::load(info, by0 * w4 + bx0); // all 16 blocks are identical
            if mb_x > 0 {
                m.v[0] = core::array::from_fn(|seg| {
                    let p = Blk::load(info, (by0 + seg) * w4 + bx0 - 1);
                    if p.inter {
                        bs_inter(&p, &me) as u8
                    } else {
                        4
                    }
                });
            }
            if mb_y > 0 {
                m.h[0] = core::array::from_fn(|seg| {
                    let p = Blk::load(info, (by0 - 1) * w4 + bx0 + seg);
                    if p.inter {
                        bs_inter(&p, &me) as u8
                    } else {
                        4
                    }
                });
            }
            m
        }
        MbKind::InterUniform => {
            let mut m = MbBs::default();
            // Internal edges: uniform motion means only coefficients can raise a
            // strength, and then only to 2.
            // FOUR ROW SLICES — the exact twin of `derive_mb_kind_into`'s
            // InterUniform arm (16 panics to 0, -22% instructions there). The
            // internal edges read only this macroblock's own sixteen nnz cells,
            // as four contiguous runs of four, but did it as forty-eight
            // separately checked whole-grid loads.
            let nz: [&[u8]; 4] = core::array::from_fn(|r| &info.nnz[(by0 + r) * w4 + bx0..][..4]);
            for e in 1..4usize {
                m.v[e] = core::array::from_fn(|seg| {
                    2 * ((nz[seg][e] != 0) | (nz[seg][e - 1] != 0)) as u8
                });
                m.h[e] = core::array::from_fn(|seg| {
                    2 * ((nz[e][seg] != 0) | (nz[e - 1][seg] != 0)) as u8
                });
            }
            // Macroblock edges still cross into the neighbour, and our own
            // coefficients vary per block, so both sides are read per segment.
            if mb_x > 0 {
                m.v[0] = core::array::from_fn(|seg| {
                    let qi = (by0 + seg) * w4 + bx0;
                    let p = Blk::load(info, qi - 1);
                    if p.inter {
                        bs_inter(&p, &Blk::load(info, qi)) as u8
                    } else {
                        4
                    }
                });
            }
            if mb_y > 0 {
                m.h[0] = core::array::from_fn(|seg| {
                    let qi = by0 * w4 + bx0 + seg;
                    let p = Blk::load(info, qi - w4);
                    if p.inter {
                        bs_inter(&p, &Blk::load(info, qi)) as u8
                    } else {
                        4
                    }
                });
            }
            m
        }
        MbKind::Inter => derive_mb(info, mb_x, mb_y, false),
    }
}

/// Derive one macroblock's boundary strengths from the block grids — the entry
/// point for computing them during ENCODE.
///
/// `info.ref_id` may carry the encoder's raw reference indices (negative for
/// intra) rather than the `NO_REF` sentinel: reference identity is only ever
/// compared between two INTER blocks, which always hold a valid index.
/// PACKED per-macroblock boundary-strength inputs — the x264-shaped layout.
///
/// Everything one macroblock's derivation needs for its own 16 blocks, contiguous,
/// in raster order (`k = row * 4 + col`). This is the layout `deblock_strength_avx2`
/// works from, and the reason x264 can vectorise a job we currently do 32 times
/// scalar and branchy.
///
/// Sized by the CEILING PROBE (`examples/bs_layout_ceiling.rs`), which measured, at
/// 720p on synthetic-but-representative content:
///
/// * cache lines touched per macroblock: **16-20 strided vs 2 packed**
/// * gather cost (cache-warm): **31.1 ns/MB strided vs 12.5 ns/MB packed** (2.49x)
///
/// Read that second row carefully, because it REFUTED the original justification for
/// this work. The whole derivation costs ~400 ns/MB in context, so eliminating the
/// gather buys only ~19 ns/MB — about 5% of the derivation, ~1% of decode. **The
/// derivation is COMPUTE-bound, not gather-bound**: ~370 ns/MB is the 32 per-edge
/// `bs_inter` evaluations themselves (32 edges x ~20-30 cycles ~= 210-320 ns @ 3 GHz,
/// which matches). So this layout does NOT pay for itself as a memory optimisation.
/// It exists to make the ARITHMETIC vectorisable — `nnz` collapses to shift-and-or on
/// a 16-bit mask, and the motion test becomes i16 subtract/abs/compare across 16
/// lanes. That distinction decides whether the SIMD stage is worth building, and it
/// is the good case: this codebase's flat SIMD results were all memory-bound kernels,
/// its wins (DCT/SATD) were compute-bound.
///
/// SINGLE-LIST ONLY. B macroblocks carrying a List-1 slot fall back to the blind
/// path; the two-list rule in `bs1_tile` is not reproduced here.
#[derive(Clone, Copy)]
#[repr(C, align(32))]
pub struct MbPack {
    /// Bit `k` set = block `k` has coefficients. The derivation only ever asks
    /// "is this block coded", never for the count.
    pub nnz_mask: u16,
    /// `mb_type` is a per-MACROBLOCK syntax element, so intra-ness is not per-block.
    pub inter: bool,
    /// All sixteen blocks agree on every motion field -- what `mb_uniform`
    /// answers. Carried ON the record so a macroblock can see its NEIGHBOURS
    /// uniformity and not only its own: when both sides of a macroblock edge are
    /// uniform, that edge's four lanes share ONE motion test.
    ///
    /// A pure hint, and safe to leave false: `false` routes to the per-lane form,
    /// which computes the same strengths the longer way. A caller that forgets to
    /// set it loses speed, never correctness. It occupies the byte that was
    /// explicit padding, so `MbPack` did not grow.
    pub uniform: bool,
    /// Quarter-pel motion, per block, SPLIT into x and y planes.
    ///
    /// Structure-of-arrays on purpose: interleaved `(x,y)` pairs would force the SIMD
    /// twin to OR adjacent lanes together (a pairwise reduction), whereas split planes
    /// let the x and y compares live in separate registers and OR whole-register.
    /// 16 x i16 is exactly one 256-bit load each.
    pub mvx: [i16; 16],
    pub mvy: [i16; 16],
    /// Bit k set = block k carries a List-1 slot. When this is 0 for a macroblock,
    /// every internal edge takes the single-list rule and the AVX2 kernel applies;
    /// otherwise the two-list set-matching rule runs scalar for that macroblock.
    pub l1_used: u16,
    pub mvx1: [i16; 16],
    pub mvy1: [i16; 16],
    pub ref1: [i32; 16],
    /// Reference PICTURE IDENTITY per block (`NO_REF` = intra/unused). Kept i32
    /// because the decoder supplies a POC, which must stay comparable across slices
    /// whose reference lists differ — a `ref_idx` would compare equal across slices
    /// that mean different pictures.
    pub ref_id: [i32; 16],
}

impl BlockInfo<'_> {
    /// Block `i`'s List-0 reference identity, applying the optional index map.
    /// Fallible grid accessors for the BLIND (non-tile) derivation arm. The
    /// decoder never enters it — the packed tile path owns every frame — so the
    /// cost of a conditional move here is irrelevant, while the panic paths were
    /// not. A missing block reads as intra with no motion, which is the maximum
    /// boundary strength and therefore the conservative answer.
    #[inline]
    fn inter_at(&self, i: usize) -> bool {
        self.inter.get(i).copied().unwrap_or(false)
    }
    #[inline]
    fn nnz_at(&self, i: usize) -> u8 {
        self.nnz.get(i).copied().unwrap_or(0)
    }
    #[inline]
    fn ref_at(&self, i: usize) -> i32 {
        self.ref_id.get(i).copied().map_or(NO_REF, i32::from)
    }
    #[inline]
    fn ref1_at(&self, i: usize) -> i32 {
        self.ref_id1.get(i).copied().map_or(NO_REF, i32::from)
    }
    #[inline]
    fn mv_at(&self, i: usize) -> (i32, i32) {
        // The grid is (i16,i16); widening is a sign-extend the load does for
        // free, and keeps every caller's arithmetic in i32.
        self.mv
            .get(i)
            .map_or((0, 0), |&(x, y)| (i32::from(x), i32::from(y)))
    }
    #[inline]
    fn mv1_at(&self, i: usize) -> (i32, i32) {
        self.mv1
            .get(i)
            .map_or((0, 0), |&(x, y)| (i32::from(x), i32::from(y)))
    }

    /// [`Self::rid`] with a fallible grid read (see `Blk::load`).
    #[inline]
    fn rid_at(&self, i: usize) -> i32 {
        let r = self.ref_id.get(i).copied().map_or(NO_REF, i32::from);
        if self.poc0.is_empty() {
            r
        } else if r >= 0 {
            self.poc0.get(r as usize).copied().unwrap_or(NO_REF)
        } else {
            NO_REF
        }
    }

    /// [`Self::rid1`] with a fallible grid read.
    #[inline]
    fn rid1_at(&self, i: usize) -> i32 {
        let r = self.ref_id1.get(i).copied().map_or(NO_REF, i32::from);
        if self.poc1.is_empty() {
            r
        } else if r >= 0 {
            self.poc1.get(r as usize).copied().unwrap_or(NO_REF)
        } else {
            NO_REF
        }
    }
}

impl Default for MbPack {
    fn default() -> Self {
        Self {
            nnz_mask: 0,
            inter: false,
            uniform: false,
            mvx: [0; 16],
            mvy: [0; 16],
            l1_used: 0,
            mvx1: [0; 16],
            mvy1: [0; 16],
            ref1: [NO_REF; 16],
            ref_id: [NO_REF; 16],
        }
    }
}

/// Build the packed records for a whole frame in ONE streaming pass.
///
/// Each frame-wide array is read once, sequentially and prefetch-friendly, instead of
/// being hit 3600 times at scattered per-macroblock offsets. Returns `None` when the
/// frame carries List-1 data (B slices), which this layout does not model.
pub fn pack_frame(info: &BlockInfo, mb_w: usize, mb_h: usize) -> Option<Vec<MbPack>> {
    let mut out = Vec::new();
    pack_frame_into(info, mb_w, mb_h, &mut out);
    Some(out)
}

/// [`pack_frame`] into a RECYCLED buffer (Brick: WHYS Part 15 item 1). A fresh
/// `Vec<MbPack>` was ~1.1 MB allocated + first-touch-faulted EVERY frame — the
/// same per-frame-materialization mechanism the banked GridPool brick removed.
/// Each record is built in a local and pushed, so a reused allocation is never
/// pre-filled: one write per byte, no defaults pass, no page faults.
pub fn pack_frame_into(info: &BlockInfo, mb_w: usize, mb_h: usize, out: &mut Vec<MbPack>) {
    let has1 = !info.ref_id1.is_empty();
    out.clear();
    out.reserve(mb_w * mb_h);
    for mb_y in 0..mb_h {
        for mb_x in 0..mb_w {
            out.push(pack_mb(info, has1, mb_x, mb_y, false));
            if let Some(rec) = out.last_mut() {
                rec.uniform = mb_uniform(rec);
            }
        }
    }
}

/// One macroblock's packed record — the unit of both `pack_frame_into` and the
/// rolling-window precompute pass.
/// Reference index -> picture identity, with the map presence hoisted OUT.
/// `BlockInfo::rid`/`rid1` re-ask `poc.is_empty()` on every call, i.e. 16 times
/// per macroblock for a slice-invariant answer; `mapped` is that answer,
/// resolved once by the caller. Byte-identical to `rid`/`rid1`.
#[inline]
fn map_ref(mapped: bool, poc: &[i32], r: i32) -> i32 {
    if !mapped {
        r
    } else if r >= 0 {
        poc.get(r as usize).copied().unwrap_or(NO_REF)
    } else {
        NO_REF
    }
}

/// The four "is this block coded" flags of ONE macroblock row, as a nibble.
///
/// The row is four CONTIGUOUS `nnz` bytes, and the derivation only ever asks
/// whether each is nonzero -- never for the count. Done a byte at a time that is
/// four loads, four compares, four `setne`, four shifts and four ors per row.
/// As one word it is:
///
/// * `v | ((v & 0x7f7f7f7f) + 0x7f7f7f7f)` sets bit 7 of every byte that was
///   nonzero (the classic has-nonzero-byte form), and
/// * one multiply gathers bits 7, 15, 23 and 31 into bits 28..31. The four
///   shifts it encodes are +21, +14, +7 and 0; every other cross term lands on a
///   distinct bit below 28, so nothing carries into the result.
///
/// Little-endian byte 0 is the row's first block and becomes the nibble's bit 0,
/// which is the order `nnz_mask` wants.
///
/// CONFIRMED AGAINST THE OBVIOUS FORM rather than assumed: writing the four
/// flags as four compares and three shift-ors measured `derive_bs_row`
/// 1,383 -> 1,423 and the binary +36. The word form earns its cleverness.
#[inline(always)]
fn nz_nibble(row: &[u8]) -> u16 {
    let v = u32::from_le_bytes([row[0], row[1], row[2], row[3]]);
    let t = v | ((v & 0x7f7f_7f7f) + 0x7f7f_7f7f);
    (((t & 0x8080_8080).wrapping_mul(0x0020_4081) >> 28) & 0xF) as u16
}

#[inline]
pub fn pack_mb(
    info: &BlockInfo,
    has1: bool,
    mb_x: usize,
    mb_y: usize,
    uniform_known: bool,
) -> MbPack {
    let mut rec = MbPack::default();
    pack_mb_into(info, has1, mb_x, mb_y, uniform_known, &mut rec);
    rec
}

/// [`pack_mb`] writing THROUGH a reference, so the record is built where it
/// lives.
///
/// The decoder keeps two rows of records and used to `push` each one, which
/// means every 288-byte record was built in a stack temporary and then memcpy'd
/// into the vector -- 207 MB of copying across 40 frames at 720p -- plus a
/// capacity test and a `grow_one` edge on every push.
///
/// (Priced once BEFORE the splat and intra fast paths existed, as
/// `*slot = pack_mb(..)`, and it lost: the by-value return kept the temporary and
/// the resize added more than the copy saved. Re-priced here because the packer
/// changed underneath it -- most records are now a splat, so the copy is a larger
/// share of what is left.)
///
/// `inline(always)`: the decoder's rare "slices with different lists" path calls
/// this too, and a second caller was enough for LLVM to outline both -- the hot
/// loop then built every record in a temporary and copied it, +5% instructions
/// on CAVLC 720p. The rare path is `#[cold]`, so its copy costs nothing.
#[inline(always)]
pub fn pack_mb_into(
    info: &BlockInfo,
    has1: bool,
    mb_x: usize,
    mb_y: usize,
    uniform_known: bool,
    rec: &mut MbPack,
) {
    #[cfg(accel)]
    rusty_h264_accel::census::DRV_PACK_MB.base();
    *rec = MbPack::default();
    let (bx0, by0) = (mb_x * 4, mb_y * 4);
    let w4 = info.w4;
    let base = (Ix(by0) * w4 + bx0).0;
    rec.inter = info.inter.get(base).copied().unwrap_or(false);
    // AN INTRA MACROBLOCK'S RECORD IS ONE BOOLEAN.
    //
    // Nothing ever reads an intra record's motion or coefficients. The derivation
    // asks a neighbour exactly one question -- `!l.inter` -- and answers strength
    // 4 without looking further; for the macroblock ITSELF every arm is a
    // constant (4 on its own edges, 3 internally), so `nnz_mask` is not read
    // either. `mb_uniform` short-circuits on `inter` before touching a plane.
    //
    // So gathering forty-eight grid values here produced a record whose only
    // consulted field is the one already set on the line above. Returning here
    // covers BOTH the classified intra macroblock and the UNSET-kind one that
    // happens to be intra, because it keys off the data rather than the kind --
    // and on all-intra content it is every macroblock in the picture.
    if !rec.inter {
        #[cfg(accel)]
        rusty_h264_accel::census::PACK_MB_INTRA.base();
        return;
    }
    // Map presence is a property of the SLICE, not the block (see `map_ref`).
    let map0 = !info.poc0.is_empty();
    let map1 = !info.poc1.is_empty();

    // UNIFORM MACROBLOCK: ONE BLOCK DESCRIBES SIXTEEN.
    //
    // When the caller already knows every block shares one motion set -- from
    // `mb_kind`, or from the B paths that mark it -- gathering all sixteen is
    // reading the same values sixteen times. Block 0 is read once and splatted,
    // which is two stores per plane rather than sixteen strided loads and
    // sixteen narrowing stores. Coefficients are NOT covered by uniformity, so
    // `nnz` is still walked per block.
    //
    // The claim is checked, not assumed: `RS_H264_VERIFY_UNIFORM_HINT=1` forces
    // the full gather below and then asserts `mb_uniform` on the gathered
    // record, so the hint is verified against the data it is standing in for.
    // With that assertion holding, splatting block 0 is not an approximation --
    // it reproduces the gathered record exactly.
    if uniform_known && !verify_uniform_hint() {
        #[cfg(accel)]
        rusty_h264_accel::census::PACK_MB_SPLAT.base();
        let mv0 = info.mv.get(base).copied().unwrap_or((0, 0));
        let r0 = map_ref(map0, info.poc0, info.ref_id.get(base).copied().map_or(NO_REF, i32::from));
        rec.mvx = [mv0.0; 16];
        rec.mvy = [mv0.1; 16];
        rec.ref_id = [r0; 16];
        if has1 {
            let m1 = info.mv1.get(base).copied().unwrap_or((0, 0));
            let r1 = map_ref(
                map1,
                info.poc1,
                info.ref_id1.get(base).copied().map_or(NO_REF, i32::from),
            );
            rec.mvx1 = [m1.0; 16];
            rec.mvy1 = [m1.1; 16];
            rec.ref1 = [r1; 16];
            // Every block carries the same List-1 slot, so the mask is all or
            // nothing.
            rec.l1_used = if r1 != NO_REF { 0xFFFF } else { 0 };
        }
        // ONE SPAN, CHECKED ONCE. The four rows are `base + r * w4`, four long,
        // so the LAST is the only slice that can fail: proving
        // `base + 3 * w4 + 4 <= len` proves all four, and every inner
        // `[r * w4..][..4]` is then provably inside a slice of known length.
        // (Probed and REFUTED once, on the gather arm before this splat arm and
        // `nz_nibble` existed -- re-priced because the path changed under it.)
        // (CEILING-PROBED, and the answer was "leave it": deleting this walk
        // outright -- wrong, but it bounds the payoff -- moved derive_bs_row 1,293
        // -> 1,272 and the binary by 10. A hinted "this macroblock has no
        // coefficients" skip would capture part of 21 instructions, at the cost of
        // a new bitmap, four marking sites, and a failure direction that CORRUPTS
        // output rather than merely losing speed the way the uniformity hint does.
        // One build priced it; it does not pay.)
        let nnz4 = &info.nnz[base..][..3 * w4 + 4];
        for r in 0..4 {
            rec.nnz_mask |= nz_nibble(&nnz4[r * w4..][..4]) << (r * 4);
        }
        return;
    }

    // AND NOT OUTLINED, measured three ways. Moving this whole gather behind an
    // `#[inline(never)]` looked like the twin of the per-lane edge arms that won
    // 58% off the derivation's hot symbol: it is the minority arm now (82-93% of
    // macroblocks splat instead), and it did shrink `derive_bs_row` 1,293 ->
    // 1,089. But the binary grew 105 and SPILLS in `derive_bs_row` went 198 ->
    // 211, so the shrink was code RELOCATED, not work removed.
    //
    // The obvious repair was tried and priced. The first attempt passed SEVEN
    // arguments (info, has1, base, w4, map0, map1, rec); Win64 puts four in
    // registers, so three became stack stores at the call site. Cutting to FOUR
    // -- recomputing w4/map0/map1 inside, each one load off `info` -- recovered
    // only 15 of the 105 (binary 286,065 -> 286,050, spills 211 -> 210).
    //
    // Which localises the real cost: not argument setup, but the CALL ITSELF
    // acting as a clobber barrier inside a register-pressured loop. Every
    // caller-saved value live across it goes to the stack, and this loop has many
    // (four row slices, both record rows, the kind and uniformity state). That is
    // inherent to outlining into this loop and cannot be fixed at the call site.
    //
    // The contrast with the winning case is the lesson: outlining the per-lane
    // arms replaced FOUR inlined copies with two shared ones -- real
    // deduplication, which is why the total fell too. This arm has ONE copy, so
    // outlining can only add a call. "Outline the rare arm" is not a rule; it
    // pays when it DEDUPLICATES, and the spill column now in
    // bench/rowhook_instr_census.sh is what tells the two apart.
    //
    // NOT SPANNED, and measured twice. The splat arm above takes one four-row
    // span and the binary shrank 16 instructions; doing the same for this arm's
    // THREE grids grew it 84 (pack_mb 332 -> 365, derive_bs_row 1293 -> 1379).
    // The asymmetry is the point: one span replaces checks the compiler was
    // paying, three spans add more address arithmetic than the checks cost. The
    // same hoist was refuted here once before, on an earlier shape of this
    // function, so this is its second independent refutation.
    for r in 0..4 {
        let row = (Ix(base) + Ix(r) * w4).0;
        // ROW SLICES, NOT STRIDED INDEXES. One bounds check per grid per ROW
        // instead of one per BLOCK - the same shape the batch-10 motion-grid
        // gathers used. It took `pack_mb` from six `panic_bounds_check` edges
        // to one, which is also what lets LLVM dead-store-eliminate the parts
        // of `MbPack::default()` that the loop fully overwrites (`mvx`, `mvy`,
        // `ref_id`). The List-1 arrays are NOT dead when `has1` is false -
        // `mb_uniform` hands `mvx1`/`mvy1`/`ref1` to the AVX2 kernel
        // unconditionally - so their defaults must stand.
        let nnz = &info.nnz[row..(Ix(row) + 4).0];
        let mvr = &info.mv[row..(Ix(row) + 4).0];
        let rid = &info.ref_id[row..(Ix(row) + 4).0];
        // `map0` is a property of the SLICE, so it is invariant across all 16
        // blocks -- hand-unswitched here so the identity case carries no test at
        // all and the mapped case tests nothing per block either.
        // The row's four coded flags in one word (see `nz_nibble`), rather than
        // four compares and four shift-ors.
        rec.nnz_mask |= nz_nibble(nnz) << (r * 4);
        for c in 0..4 {
            let k = r * 4 + c;
            rec.mvx[k] = mvr[c].0;
            rec.mvy[k] = mvr[c].1;
        }
        if map0 {
            for c in 0..4 {
                let r0 = rid[c];
                rec.ref_id[r * 4 + c] = if r0 >= 0 {
                    info.poc0.get(r0 as usize).copied().unwrap_or(NO_REF)
                } else {
                    NO_REF
                };
            }
        } else {
            for c in 0..4 {
                rec.ref_id[r * 4 + c] = i32::from(rid[c]);
            }
        }
        if has1 {
            let mv1r = &info.mv1[row..row + 4];
            let rid1 = &info.ref_id1[row..row + 4];
            for c in 0..4 {
                let k = r * 4 + c;
                let r1 = map_ref(map1, info.poc1, i32::from(rid1[c]));
                rec.ref1[k] = r1;
                rec.mvx1[k] = mv1r[c].0;
                rec.mvy1[k] = mv1r[c].1;
                rec.l1_used |= ((r1 != NO_REF) as u16) << k;
            }
        }
    }
}

/// FUSED pack+derive over the whole frame, with a TWO-ROW ROLLING WINDOW of
/// packed records (WHYS Part 16 root-cause lever, bounded form).
///
/// The frame-buffer pipeline was: pack ALL 3600 records into a ~1.1 MB Vec,
/// then a second interleaved loop re-reads them (plus a per-MB gate ladder) to
/// derive strengths. Here each record is DERIVED the moment it is built —
/// while it and its left/top neighbours are L1-hot — and only `2 × mb_w`
/// records (~50 KB at 720p) ever exist. Output is one `MbBs` (32 B) per
/// macroblock, which `filter_frame` consumes over its existing PRECOMPUTED
/// path, collapsing the per-MB derivation machinery in the hot loop entirely.
///
/// Byte-identical by the existing oracle chain: `derive_mb_records` is
/// `derive_mb_packed`'s own core (pinned to the tile twin by
/// `packed_matches_tile`), and the precomputed consumer path is pinned by the
/// encoder's use of it. `flat_inter` loop-skips are subsumed by the stored
/// zeros + the consuming loops' all-zero early-outs (documented there).
pub fn precompute_bs_frame(info: &BlockInfo, mb_w: usize, mb_h: usize, out: &mut Vec<MbBs>) {
    let has1 = !info.ref_id1.is_empty();
    out.clear();
    out.reserve(mb_w * mb_h);
    let mut prev_row: Vec<MbPack> = Vec::with_capacity(mb_w);
    let mut cur_row: Vec<MbPack> = Vec::with_capacity(mb_w);
    for mb_y in 0..mb_h {
        cur_row.clear();
        for mb_x in 0..mb_w {
            cur_row.push(pack_mb(info, has1, mb_x, mb_y, false));
            // This path has no `mb_kind`, so it asks the kernel -- the same call
            // the derivation used to make internally, moved to where the record
            // is built so neighbours can read the answer too.
            if let Some(rec) = cur_row.last_mut() {
                rec.uniform = mb_uniform(rec);
            }
            // `split_last` names the just-pushed record AND everything before it,
            // so `cur` and `left` both come from the same proven split.
            let Some((cur, before)) = cur_row.split_last() else {
                continue;
            };
            let left = if mb_x > 0 { before.last() } else { None };
            let top = if mb_y > 0 { prev_row.get(mb_x) } else { None };
            let mb_t8 = info.t8x8.get(mb_y * mb_w + mb_x).copied().unwrap_or(false);
            // Same removal as the decoder's row hook: derive straight into the
            // record. The i32 scratch pair and the 32-lane narrowing walk below
            // it existed only because the core was fixed at i32; it is generic
            // over the width now. This is also what takes the i32
            // monomorphization out of the DECODE binary -- its only other
            // reachable caller is `derive_mb_general`, the blind arm the decoder
            // never enters, so with both hot consumers on u8 the linker drops it.
            let mut m = MbBs::default();
            derive_mb_records_bs(cur, left, top, &mut m, mb_t8);
            out.push(m);
        }
        core::mem::swap(&mut prev_row, &mut cur_row);
    }
}

#[cfg(feature = "std")]
thread_local! {
    /// Recycled `pack_frame` buffer (~1.1 MB at 720p), `Cell` so `filter_frame`
    /// can `take`/`set` without holding a borrow across its whole MB loop.
    static PACK_SCRATCH: core::cell::Cell<Vec<MbPack>> = const { core::cell::Cell::new(Vec::new()) };
}

/// Without `std` there are no threads and no thread-locals: the pack buffer
/// is allocated per frame instead of recycled. Same `take`/`set` shape so
/// the call sites do not change.
#[cfg(not(feature = "std"))]
struct PackScratch;
#[cfg(not(feature = "std"))]
impl PackScratch {
    fn take(&self) -> Vec<MbPack> {
        Vec::new()
    }
    fn set(&self, _buf: Vec<MbPack>) {}
}
#[cfg(not(feature = "std"))]
static PACK_SCRATCH: PackScratch = PackScratch;

/// THE KERNEL INTERFACE — the whole motion half of the derivation as two bitmasks.
///
/// `bit k` of the returned pair answers "does block `k` differ in motion from its
/// LEFT neighbour block `k-1`" and "...from its ABOVE neighbour block `k-4`", using
/// the §8.7.2.1 rule that `bs_inter` applies per edge:
///
/// ```text
///   differs(a,b) = ref[a] != ref[b]  ||  (ref[a] != NO_REF && (|dmvx| >= 4 || |dmvy| >= 4))
/// ```
///
/// Bits at `k % 4 == 0` (left) and `k < 4` (up) are DON'T-CARE: those edges are
/// macroblock edges, derived separately against the neighbouring record. That is not
/// an accident of convenience — it is what makes the SIMD twin cheap, because the
/// lane positions a within-128-bit-lane shift corrupts are exactly those positions.
///
/// Collapsing the derivation to masks is the point of the packed layout: the 24
/// internal edges stop being 24 branchy `bs_inter` calls and become bit tests against
/// these masks OR'd with `nnz_mask`, which is the form `deblock_strength_avx2` works in.
/// Scalar twin of the uniform-motion test — the oracle, and the path on any CPU
/// without AVX2. Short-circuits, which is why the SIMD twin's win concentrates on
/// UNIFORM macroblocks (where this walks all 15 comparisons).
#[inline]
pub fn mb_uniform_scalar(p: &MbPack) -> bool {
    p.inter
        && (1..16).all(|k| {
            p.ref_id[k] == p.ref_id[0]
                && p.mvx[k] == p.mvx[0]
                && p.mvy[k] == p.mvy[0]
                && p.ref1[k] == p.ref1[0]
                && p.mvx1[k] == p.mvx1[0]
                && p.mvy1[k] == p.mvy1[0]
        })
}

/// Dispatcher: AVX2 when present, scalar otherwise. `p.inter` is a per-macroblock
/// flag and is checked here, so the kernel only ever answers the 16-lane question.
#[inline]
pub fn mb_uniform(p: &MbPack) -> bool {
    #[cfg(all(target_arch = "x86_64", feature = "asm"))]
    if p.inter {
        if let Some(u) =
            rusty_h264_accel::mb_uniform(&p.mvx, &p.mvy, &p.ref_id, &p.mvx1, &p.mvy1, &p.ref1)
        {
            rusty_h264_accel::census::MB_UNIFORM.base();
            return u;
        }
        rusty_h264_accel::census::MB_UNIFORM.scalar();
    }
    mb_uniform_scalar(p)
}

#[inline]
pub fn bs_motion_masks_scalar(p: &MbPack) -> (u16, u16) {
    let differs = |a: usize, b: usize| -> bool { pk_differs(p, a, p, b) };
    let (mut left, mut up) = (0u16, 0u16);
    for k in 0..16usize {
        if k % 4 != 0 && differs(k, k - 1) {
            left |= 1 << k;
        }
        if k >= 4 && differs(k, k - 4) {
            up |= 1 << k;
        }
    }
    // Don't-care bits are already zero here by construction; the masks are spelled out
    // so the SIMD twin (which must clear them explicitly) is comparable on the FULL u16.
    (left & 0xEEEE, up & 0xFFF0)
}

/// Dispatcher: the AVX2 twin when the CPU has it, the scalar oracle otherwise.
///
/// The scalar version stays the default on any non-AVX2 CPU and remains the
/// reference the SIMD twin is gated against — it is never deleted.
#[inline]
pub fn bs_motion_masks(p: &MbPack) -> (u16, u16) {
    #[cfg(feature = "profile")]
    {
        use core::sync::atomic::Ordering::Relaxed;
        census::MASKS_CALLS.fetch_add(1, Relaxed);
        if p.l1_used == 0 {
            census::MASKS_KERNEL.fetch_add(1, Relaxed);
        } else {
            census::MASKS_L1.fetch_add(1, Relaxed);
        }
    }
    #[cfg(all(target_arch = "x86_64", feature = "asm"))]
    if p.l1_used == 0 {
        // Single-list fast kernel: all of P and uni-L0 B macroblocks.
        if let Some(m) = rusty_h264_accel::bs_motion_masks(&p.mvx, &p.mvy, &p.ref_id, NO_REF) {
            rusty_h264_accel::census::BS_MASKS.base();
            return m;
        }
        rusty_h264_accel::census::BS_MASKS.scalar();
    } else {
        // TWO-LIST kernel (WHYS Part 16's named lever): the §8.7.2.1
        // set-matching rule vectorized, so B macroblocks with List-1 slots no
        // longer fall to the scalar per-edge walk. Gated bit-exact against the
        // scalar twin by `bs_motion_masks_two_list_matches_scalar` (accel) and
        // the unmasked runtime oracle (`RS_H264_VERIFY_PACKED=1`).
        if let Some(m) = rusty_h264_accel::bs_motion_masks_two_list(
            &p.mvx, &p.mvy, &p.ref_id, &p.mvx1, &p.mvy1, &p.ref1, NO_REF,
        ) {
            rusty_h264_accel::census::BS_MASKS_2L.base();
            return m;
        }
        rusty_h264_accel::census::BS_MASKS_2L.scalar();
    }
    bs_motion_masks_scalar(p)
}

/// The §8.7.2.1 motion test over packed operands — the EXACT twin of `bs1_tile`,
/// including the two-list set-matching rule (which is order-independent: a block pair
/// whose two reference pictures match after a SWAP is not "different motion").
///
/// The single-list fast path fires whenever neither side carries a List-1 slot, which
/// is all of P and most uni-predicted B blocks; only the remainder pays the set match.
/// HOT-PREFIX SPLIT. `derive_mb_records` carries THIRTY-TWO call sites to this
/// predicate, and every one of them was an out-of-line `call`: the function is
/// marked `#[inline]`, but its two-list set-matching tail is far too large for
/// LLVM to inline at that many sites, so the SINGLE-LIST fast path -- a handful
/// of compares, and 100% of P content -- paid a call, a spill and a return.
///
/// The prefix is now `#[inline(always)]` and the two-list tail is outlined
/// behind `#[inline(never)]`, so the common case folds into the caller and the
/// rare case costs exactly the call it always cost. Same shape as the
/// `b_skip_hot` hot-prefix split. Pure refactor: identical predicate, identical
/// operand order, no arithmetic touched.
#[inline(always)]
fn pk_differs(p: &MbPack, pk: usize, q: &MbPack, qk: usize) -> bool {
    #[cfg(accel)]
    rusty_h264_accel::census::PK_DIFFERS.base();
    let p_has1 = p.ref1[pk] != NO_REF;
    let q_has1 = q.ref1[qk] != NO_REF;
    if !p_has1 && !q_has1 {
        // WIN: |d| >= 4 without the abs. For i16 d, `(d + 3) as u16 >= 7` is the same
        // predicate -- d in -3..=3 maps to 0..=6, d >= 4 maps to >= 7, and any d <= -4
        // wraps to a large unsigned. Two `abs` (sign-mask, xor, subtract each) become
        // an add and a compare, on the hottest per-edge predicate in the derivation.
        // AND THE COMPARE FOLDS TOO: `(a >= 7) | (b >= 7)` is `max(a, b) >= 7`.
        // Both operands are already the shifted UNSIGNED form above, so an
        // unsigned max is exact. Two compares, two `setb` and an `or` become one
        // max and one compare -- the same identity that folded the paired beta
        // tests in the deblock kernels, on the predicate the flat prefix
        // evaluates eight times per macroblock.
        // The difference of two vectors fits `i16` in a conforming stream; a damaged one
        // wraps, in every build.
        let far4 = |d: i16| d.wrapping_add(3) as u16;
        let far = far4(p.mvx[pk].wrapping_sub(q.mvx[qk])).max(far4(p.mvy[pk].wrapping_sub(q.mvy[qk]))) >= 7;
        return (p.ref_id[pk] != q.ref_id[qk]) | ((p.ref_id[pk] != NO_REF) & far);
    }
    // IDENTICAL TWO-LIST MOTION, ANSWERED WITHOUT THE CALL (Ir vein V11): the
    // same exact early-out `pk_differs_two_list` opens with (see there for why
    // every arm of the set rule answers `false`), hoisted ahead of the outlined
    // call because about three quarters of two-list pairs take it. Reached only
    // when a List-1 slot is present, so P content never executes it.
    let (a, b) = (pk & 15, qk & 15);
    if p.ref_id[a] == q.ref_id[b]
        && p.ref1[a] == q.ref1[b]
        && p.mvx[a] == q.mvx[b]
        && p.mvy[a] == q.mvy[b]
        && p.mvx1[a] == q.mvx1[b]
        && p.mvy1[a] == q.mvy1[b]
    {
        return false;
    }
    pk_differs_two_list(p, pk, q, qk)
}

/// The two-list tail of [`pk_differs`], outlined so it cannot bloat the 32
/// inlined fast paths. Reached only when a block on either side carries a
/// List-1 slot.
#[inline(never)]
fn pk_differs_two_list(p: &MbPack, pk: usize, q: &MbPack, qk: usize) -> bool {
    // IDENTICAL MOTION ANSWERS FIRST (Ir vein V11, 2026-11-08). If both blocks
    // carry the same reference in each list and the same vectors in each list,
    // every arm below answers `false`: the used-slot counts agree, a single slot
    // matches itself, and two slots match `direct` (with `far` false throughout).
    // On B content most compared pairs are identical (the two sides of an
    // internal edge of one partition), and this exits before building the two
    // slot arrays. Conservative: ANY difference, even in a slot that is unused,
    // takes the exact rule below. (327k calls at 120 Ir on the static 720p Main
    // corpus stream.)
    let (a, b) = (pk & 15, qk & 15);
    if p.ref_id[a] == q.ref_id[b]
        && p.ref1[a] == q.ref1[b]
        && p.mvx[a] == q.mvx[b]
        && p.mvy[a] == q.mvy[b]
        && p.mvx1[a] == q.mvx1[b]
        && p.mvy1[a] == q.mvy1[b]
    {
        return false;
    }
    // The USED reference slots, exactly as `bs1_tile::used` collects them: the
    // List-0 slot if present, then the List-1 slot if present. Read straight off
    // the record (Ir vein V11) rather than gathered into zeroed two-slot arrays
    // through a closure; `pv[k]`/`qv[k]` below name the same values in the same
    // order, so the rule is unchanged. Vectors widen to i32 as before, so the
    // differences cannot wrap.
    let slot = |r: i32, x: i16, y: i16| (r, (x as i32, y as i32));
    let (p0, p1) = (p.ref_id[a] != NO_REF, p.ref1[a] != NO_REF);
    let (q0, q1) = (q.ref_id[b] != NO_REF, q.ref1[b] != NO_REF);
    let (pn, qn) = (p0 as usize + p1 as usize, q0 as usize + q1 as usize);
    if pn != qn {
        return true;
    }
    // WIN: same |d| >= 4 identity, and `|` rather than `||` so the second component
    // carries no branch of its own.
    let far = |a: (i32, i32), b: (i32, i32)| {
        let f = |d: i32| (d.wrapping_add(3) as u32) >= 7;
        f(a.0 - b.0) | f(a.1 - b.1)
    };
    let p_l0 = slot(p.ref_id[a], p.mvx[a], p.mvy[a]);
    let p_l1 = slot(p.ref1[a], p.mvx1[a], p.mvy1[a]);
    let q_l0 = slot(q.ref_id[b], q.mvx[b], q.mvy[b]);
    let q_l1 = slot(q.ref1[b], q.mvx1[b], q.mvy1[b]);
    match pn {
        0 => false,
        1 => {
            // The single used slot of each side.
            let pv0 = if p0 { p_l0 } else { p_l1 };
            let qv0 = if q0 { q_l0 } else { q_l1 };
            pv0.0 != qv0.0 || far(pv0.1, qv0.1)
        }
        _ => {
            // Both slots used on both sides: slot 0 is List 0, slot 1 is List 1.
            let (pv, qv) = ([p_l0, p_l1], [q_l0, q_l1]);
            let direct = !far(pv[0].1, qv[0].1) && !far(pv[1].1, qv[1].1);
            let swap = !far(pv[0].1, qv[1].1) && !far(pv[1].1, qv[0].1);
            if pv[0].0 == pv[1].0 {
                qv[0].0 != pv[0].0 || qv[1].0 != pv[0].0 || !(direct || swap)
            } else if pv[0].0 == qv[0].0 && pv[1].0 == qv[1].0 {
                !direct
            } else if pv[0].0 == qv[1].0 && pv[1].0 == qv[0].0 {
                !swap
            } else {
                true
            }
        }
    }
}

#[inline]
fn pk_nz(p: &MbPack, k: usize) -> bool {
    (p.nnz_mask >> k) & 1 != 0
}

/// The element type a boundary-strength derivation writes into.
///
/// WHY this exists: every value the derivation produces is a bS in `0..=4`, so
/// it fits in a `u8` -- and `MbBs`, the form BOTH hot callers store, IS `u8`.
/// The core used to write `[[i32; 4]; 4]` unconditionally, which cost the
/// decoder a 128-byte zero-init and 32 `i32` stores per macroblock, immediately
/// followed by 32 narrowing loads and 32 `u8` stores to build the 32-byte record
/// it actually keeps. Four times the intermediate traffic for a value that never
/// leaves `0..=4`.
///
/// Generic instead of a second hand-written body so the two forms cannot drift:
/// there is one derivation, and `derive_mb_records_bs` / `derive_mb_records` are
/// the same code at two widths. The `i32` monomorphization is reached only by
/// `derive_mb_packed` (the encoder / blind-tile arm), so the decode binary links
/// the `u8` one alone and DCE drops the other.
pub trait BsElem: Copy {
    /// Coefficient-driven strength.
    const S2: Self;
    /// Intra internal-edge strength.
    const S3: Self;
    /// Intra macroblock-edge strength.
    const S4: Self;
    /// `0` or `1` -- the motion-mask bit.
    fn bit(b: bool) -> Self;
    /// `0` or `2` -- the coefficient test.
    fn twice(b: bool) -> Self;
}

impl BsElem for i32 {
    const S2: i32 = 2;
    const S3: i32 = 3;
    const S4: i32 = 4;
    #[inline(always)]
    fn bit(b: bool) -> i32 {
        b as i32
    }
    #[inline(always)]
    fn twice(b: bool) -> i32 {
        2 * b as i32
    }
}

impl BsElem for u8 {
    const S2: u8 = 2;
    const S3: u8 = 3;
    const S4: u8 = 4;
    #[inline(always)]
    fn bit(b: bool) -> u8 {
        b as u8
    }
    #[inline(always)]
    fn twice(b: bool) -> u8 {
        2 * b as u8
    }
}

// (removed: `pk_bs_inter`, the per-lane "both sides inter" strength. Its two
// call sites were the two macroblock edges, and both now take the shared
// shifted-nnz form above, which folds the coefficient short-circuit into one
// mask test per edge and calls `pk_differs` directly. Nothing else reached it.)

/// Derive one macroblock's strengths from PACKED records — the byte-identical twin of
/// `derive_mb_bs`, pinned against it by `packed_matches_tile`.
pub fn derive_mb_packed(
    packs: &[MbPack],
    mb_w: usize,
    mb_x: usize,
    mb_y: usize,
    mb_t8: bool,
    bs_v: &mut [[i32; 4]; 4],
    bs_h: &mut [[i32; 4]; 4],
) -> bool {
    #[cfg(accel)]
    rusty_h264_accel::census::DRV_MB_PACKED.base();
    // Row slices: `[mb_x]` and `[mb_x - 1]` are then provably inside a slice of
    // length `mb_w`, instead of three unprovable whole-frame indexings.
    let row = &packs[mb_y * mb_w..][..mb_w];
    let Some(cur) = row.get(mb_x) else {
        return false;
    };
    let left = if mb_x > 0 { row.get(mb_x - 1) } else { None };
    let top = if mb_y > 0 {
        packs[(mb_y - 1) * mb_w..][..mb_w].get(mb_x)
    } else {
        None
    };
    derive_mb_records(cur, left, top, mb_t8, bs_v, bs_h)
}

/// The derivation writing STRAIGHT INTO the 32-byte record the caller keeps.
///
/// This is `derive_mb_records` at `T = u8`, which is the width every shipping
/// consumer stores. The decoder used to hand the core a `[[i32; 4]; 4]` pair,
/// zero it, let the core write `i32`s into it, then walk all 32 entries casting
/// each down into a fresh `MbBs` -- 128 bytes of scratch and a full narrowing
/// pass per macroblock to carry values that are never outside `0..=4`.
///
/// Identical output by construction: `out` arrives zeroed, the core writes the
/// same lanes it always wrote (edge 0 only when the neighbour exists, edges 1..4
/// only when the macroblock is not flat-inter), and every unwritten lane keeps
/// the zero the narrowing pass used to copy onto it.
/// `#[inline(never)]` ON PURPOSE, and measured: letting this fold into
/// `derive_bs_row` put the whole derivation body inside the per-macroblock loop
/// and cost the decode binary +85 instructions against +14 for the outlined
/// form. Keeping it out of line also holds this change to ONE variable -- the
/// width -- rather than confounding it with an inlining-shape change the loaded
/// box cannot arbitrate.
#[inline(never)]
pub fn derive_mb_records_bs(
    cur: &MbPack,
    left: Option<&MbPack>,
    top: Option<&MbPack>,
    // `out` BEFORE `mb_t8`: Win64 passes the first four arguments in registers
    // and this function takes five, so whichever comes last is a stack store at
    // every call site. `out` is dereferenced immediately; `mb_t8` is read only on
    // the internal-edge path most macroblocks never reach. Measured -5 in the
    // binary. (The same reordering applied to `derive_internal_edges`, moving its
    // two output pointers into registers, measured +5 and was NOT kept -- that
    // one is called rarely enough that its prologue dominates.)
    out: &mut MbBs,
    mb_t8: bool,
) -> bool {
    derive_mb_records(cur, left, top, mb_t8, &mut out.v, &mut out.h)
}

/// The record-based core of [`derive_mb_packed`]: derive one macroblock's
/// strengths from ITS OWN record plus the left/top neighbours' — the shape the
/// rolling-window precompute pass ([`precompute_bs_frame`]) needs, where only
/// two rows of records exist at a time.
pub fn derive_mb_records<T: BsElem>(
    cur: &MbPack,
    left: Option<&MbPack>,
    top: Option<&MbPack>,
    mb_t8: bool,
    bs_v: &mut [[T; 4]; 4],
    bs_h: &mut [[T; 4]; 4],
) -> bool {
    #[cfg(accel)]
    rusty_h264_accel::census::DRV_MB_RECORDS.base();
    let cur_intra = !cur.inter;

    // Both predicates from the packed record: uniform motion needs no neighbour, and
    // "no coefficients" is `nnz_mask == 0` — a single register test replacing a
    // 16-block walk.
    //
    // REFUTED (WHYS Part 16, z=-2.11 REGRESSION, reverted): deriving uniformity
    // from `bs_motion_masks` to save "the second kernel call". The two calls are
    // ASYMMETRIC: this one is a cheap AVX2 compare-to-block-0 that handles
    // two-list B data in vector code, while the masks kernel falls to the SCALAR
    // set-matching walk whenever `l1_used != 0` — most B inter MBs. The
    // population reaching this function on B frames is uniform-heavy, so the
    // "fusion" replaced their one cheap vector call with an expensive scalar
    // walk. Do not retry without making the masks kernel two-list-capable first.
    // THE KIND ALREADY ANSWERED THIS. `mb_uniform` is a kernel that loads all six
    // motion planes of the record -- 256 bytes, eight ymm loads -- to ask whether
    // the sixteen blocks agree. For two macroblock kinds the bitstream has already said so:
    // `Skip` is P_Skip (one reference, one motion vector, no coefficients) and
    // `InterUniform` is P_L0_16x16 (a SINGLE partition, so all sixteen blocks
    // share that partition's reference and motion vector). Both are set only on
    // P paths, where the List-1 planes are at their uniform defaults.
    //
    // On an x264 P stream this is not a minority: the DBSDERIVE census reads
    // kindguard == packed, i.e. 100% of the 446,360 macroblocks reaching this
    // function carried a kind that implies the answer, and every one of them paid
    // the kernel to recompute it.
    //
    // `RS_H264_VERIFY_UNIFORM_HINT=1` (knobs builds) runs the kernel anyway and
    // asserts it agrees, so the implication is checkable on real bitstreams
    // rather than argued from the decoder's control flow.
    // Uniformity is carried ON the record, decided where the record is built:
    // from `mb_kind` in the decoder's row hook, from the kernel on the paths that
    // have no kind. Reading it here rather than recomputing it is what lets the
    // macroblock edges below consult the NEIGHBOUR's uniformity too.
    let uniform = cur.uniform;
    let flat_inter = uniform && cur.nnz_mask == 0;

    // ONE SHIFTED OR PER MACROBLOCK EDGE, not two bit-extractions per lane.
    //
    // `pk_bs_inter` short-circuits to strength 2 when EITHER side of the edge is
    // coded, and on these two edges the block indices are regular: the vertical
    // edge pairs the neighbour's block `seg*4+3` with ours at `seg*4`, and the
    // horizontal edge pairs `12+seg` with `seg`. So
    //
    //     bit_{seg*4+3}(l.nnz) | bit_{seg*4}(cur.nnz) == bit_{seg*4}((l.nnz >> 3) | cur.nnz)
    //     bit_{12+seg}(t.nnz)  | bit_{seg}(cur.nnz)   == bit_{seg}  ((t.nnz >> 12) | cur.nnz)
    //
    // and the aligning shift is the SAME for all four lanes. Eight shift-and-test
    // pairs become one shift, one or, and four tests, on the edges every flat
    // macroblock pays for.
    if let Some(l) = left {
        bs_v[0] = if cur_intra || !l.inter {
            [T::S4; 4]
        } else {
            let nzv = (l.nnz_mask >> 3) | cur.nnz_mask;
            if uniform && l.uniform {
                // BOTH SIDES UNIFORM: every block of `l` carries the same motion
                // and so does every block of `cur`, so the motion half of this
                // edge has ONE answer rather than four. Only the coefficient half
                // still varies per lane, and that is already a bit of `nzv`.
                //
                // EVALUATED LAZILY, and that is not a detail. Hoisting the shared
                // test above the loop makes it UNCONDITIONAL, which on content
                // where every lane short-circuits on coefficients turned a
                // predicate that ran 30 times into one that ran 858,045 --
                // measured, on the first attempt at this. The four lanes read
                // bits 0, 4, 8 and 12 of `nzv`, so `nzv & 0x1111 == 0x1111` is
                // exactly "every lane has already answered", and nothing is asked.
                let d = if nzv & 0x1111 == 0x1111 {
                    T::S2
                } else {
                    T::bit(pk_differs(l, 3, cur, 0))
                };
                core::array::from_fn(|seg| if (nzv >> (seg * 4)) & 1 != 0 { T::S2 } else { d })
            } else {
                edge0_v_per_lane(l, cur, nzv)
            }
        };
    }
    if let Some(t) = top {
        bs_h[0] = if cur_intra || !t.inter {
            [T::S4; 4]
        } else {
            let nzh = (t.nnz_mask >> 12) | cur.nnz_mask;
            if uniform && t.uniform {
                // Same collapse, same laziness: these four lanes are bits 0..3.
                let d = if nzh & 0xF == 0xF {
                    T::S2
                } else {
                    T::bit(pk_differs(t, 12, cur, 0))
                };
                core::array::from_fn(|seg| if (nzh >> seg) & 1 != 0 { T::S2 } else { d })
            } else {
                edge0_h_per_lane(t, cur, nzh)
            }
        };
    }

    if flat_inter {
        return true; // internal strengths are 0 by construction
    }
    derive_internal_edges(cur, cur_intra, uniform, mb_t8, bs_v, bs_h);
    false
}

/// The per-lane form of a macroblock edge -- the arm taken when the two sides do
/// NOT share one motion set, so each of the four lanes needs its own test.
///
/// Outlined because it is now the MINORITY case and was sitting in the body every
/// macroblock executes. With uniformity carried on the record and marked from the
/// syntax, ~93% of macroblocks are uniform, so ~87% of macroblock edges take the
/// collapsed form above and never reach this. Four inlined copies of the
/// derivation's hottest predicate, twice (once per orientation), is a lot of code
/// for the flat path to carry past.
#[inline(never)]
fn edge0_v_per_lane<T: BsElem>(l: &MbPack, cur: &MbPack, nzv: u16) -> [T; 4] {
    core::array::from_fn(|seg| {
        if (nzv >> (seg * 4)) & 1 != 0 {
            T::S2
        } else {
            T::bit(pk_differs(l, seg * 4 + 3, cur, seg * 4))
        }
    })
}

/// The horizontal twin of [`edge0_v_per_lane`].
#[inline(never)]
fn edge0_h_per_lane<T: BsElem>(t: &MbPack, cur: &MbPack, nzh: u16) -> [T; 4] {
    core::array::from_fn(|seg| {
        if (nzh >> seg) & 1 != 0 {
            T::S2
        } else {
            T::bit(pk_differs(t, 12 + seg, cur, seg))
        }
    })
}

/// The INTERNAL edges (1..4), outlined from [`derive_mb_records`].
///
/// HOT-PREFIX SPLIT, the same shape as `pk_differs` / `pk_differs_two_list` and
/// `b_skip_hot`. A flat-inter macroblock -- 96.8% of screen_text, 90.2% of
/// FourPeople, 82.1% of akiyo by the DBSDERIVE census -- returns above having
/// touched nothing but the two macroblock edges. Everything below is the
/// minority path: three edge groups, the motion-mask kernel, and the intra and
/// general arms.
///
/// Neutral on static instruction count (+3 in the linked binary), kept for two
/// reasons that count is the wrong instrument for. It takes the minority arms'
/// code and register pressure out of the body the dominant path executes. And it
/// makes the two paths separately MEASURABLE: while this was one function the
/// census averaged the hot prefix's cost into arms it never enters, and a probe
/// worth five instructions on the prefix could not be told from noise in the
/// rest. Two candidates were correctly refuted only after this split existed.
#[inline(never)]
// (REFUTED: reading `cur_intra`/`uniform` off the record here instead of taking
// them as arguments five and six. It shrank the HOT prefix -- derive_mb_records_bs
// 243 -> 237, since both were stack stores at the call site -- but the DCE-aware
// binary total went +13, and with spills 0 on both sides there was no tie-breaker
// to overrule it. Same verdict as the packer's gather outlining: a hot-symbol win
// the whole-binary count does not confirm is not banked.)
fn derive_internal_edges<T: BsElem>(
    cur: &MbPack,
    cur_intra: bool,
    uniform: bool,
    mb_t8: bool,
    bs_v: &mut [[T; 4]; 4],
    bs_h: &mut [[T; 4]; 4],
) {
    // Only the general path consumes these; intra fills constants and uniform motion
    // reads coefficients alone.
    let masks = if cur_intra || uniform {
        (0, 0)
    } else {
        bs_motion_masks(cur)
    };
    for be in 1..4usize {
        if mb_t8 && (be == 1 || be == 3) {
            continue;
        }
        if cur_intra {
            bs_v[be] = [T::S3; 4];
            bs_h[be] = [T::S3; 4];
        } else if uniform {
            // Coefficients alone; the whole edge group is a shift-and-or on the mask.
            bs_v[be] = core::array::from_fn(|seg| {
                T::twice(pk_nz(cur, seg * 4 + be) | pk_nz(cur, seg * 4 + be - 1))
            });
            bs_h[be] = core::array::from_fn(|seg| {
                T::twice(pk_nz(cur, be * 4 + seg) | pk_nz(cur, (be - 1) * 4 + seg))
            });
        } else {
            // The general path, now pure bit tests: coefficients from `nnz_mask`,
            // motion from the precomputed masks. No per-edge branching at all.
            let (left, up) = masks;
            bs_v[be] = core::array::from_fn(|seg| {
                let k = seg * 4 + be;
                if pk_nz(cur, k) | pk_nz(cur, k - 1) {
                    T::S2
                } else {
                    T::bit((left >> k) & 1 != 0)
                }
            });
            bs_h[be] = core::array::from_fn(|seg| {
                let k = be * 4 + seg;
                if pk_nz(cur, k) | pk_nz(cur, k - 4) {
                    T::S2
                } else {
                    T::bit((up >> k) & 1 != 0)
                }
            });
        }
    }
}

/// ONE walk of the macroblock's own 16 blocks yielding BOTH predicates the
/// derivation needs: `(uniform_motion, flat_inter)`.
///
/// They are the same walk, by construction:
/// ```text
///   uniform_motion = b0.inter AND every block { inter AND same_motion(b0) }
///   flat_inter     = uniform_motion AND no block carries coefficients
/// ```
/// They used to be two independent 16-block scans — and the `uniform_motion` one
/// ran BEFORE `derive_mb_bs`'s `if flat_inter { return }` early-out, so every Skip
/// macroblock paid a full 16-block × 6-compare motion scan whose result was then
/// discarded. The MB-kind census measures Skip at 36.4% (CAVLC) / 65.0% (main) /
/// 57.8% (high) of macroblocks, so that dead scan ran on most of the corpus.
///
/// Byte-identical to the two-scan form: when the walk breaks early both
/// predicates are false, exactly as both original `.all()` chains would be.
#[inline]
fn scan_uniform_flat(tile: &Tile) -> (bool, bool) {
    let b0 = &tile[1][1];
    if !b0.inter {
        return (false, false); // intra MB — neither predicate applies
    }
    let mut any_nz = false;
    for r in 1..5 {
        for c in 1..5 {
            let b = &tile[r][c];
            #[cfg(feature = "profile")]
            census::PRED_VISITS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            if !b.inter || !b.same_motion(b0) {
                return (false, false);
            }
            any_nz |= b.nz;
        }
    }
    (true, !any_nz)
}

/// The pre-fusion arm, kept verbatim as the measurement baseline AND the oracle.
#[inline]
fn scan_two_pass(tile: &Tile) -> (bool, bool) {
    let b0 = &tile[1][1];
    let flat = b0.inter
        && (1..5).all(|r| {
            (1..5).all(|c| {
                let b = &tile[r][c];
                #[cfg(feature = "profile")]
                census::PRED_VISITS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                b.inter && !b.nz && b.same_motion(b0)
            })
        });
    let uniform = b0.inter
        && (1..5).all(|r| {
            (1..5).all(|c| {
                #[cfg(feature = "profile")]
                census::PRED_VISITS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                tile[r][c].inter && tile[r][c].same_motion(b0)
            })
        });
    (uniform, flat)
}

/// MEASUREMENT SWITCH — `RS_H264_BS_TWOPASS=1` restores the two independent
/// scans. Both arms live in ONE binary so a bench can alternate them under one
/// thermal state; separate builds on this box drift ~20% run-to-run, which cannot
/// resolve an effect this size. Read once; the branch predicts perfectly.
#[cfg(feature = "knobs")]
static BS_TWOPASS: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Resolve the arm ONCE — hoist this out of any per-macroblock path.
///
/// It used to be read inside `scan_predicates`, i.e. an atomic load plus a branch
/// on every one of 6.48M macroblocks, present in BOTH arms. That is measurement
/// overhead added in order to take a ~2% measurement, and it is the same mistake
/// this workspace has recorded before (a dedup that replaced cheap work with a
/// dependent load + branch and went backwards). Resolve per frame, pass the bool.
fn bs_twopass() -> bool {
    // ROUTED AT BUILD TIME (routing round 2026-09-05): the shipped arm is the
    // constant below; the env A/B arm exists only under `--features knobs`.
    #[cfg(not(feature = "knobs"))]
    {
        false
    }
    #[cfg(feature = "knobs")]
    {
        use core::sync::atomic::Ordering;
        match BS_TWOPASS.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let on = crate::knob("RS_H264_BS_TWOPASS").is_some_and(|v| v != "0");
                BS_TWOPASS.store(if on { 1 } else { 2 }, Ordering::Relaxed);
                on
            }
        }
    }
}

/// MEASUREMENT SWITCH — `RS_H264_NO_MBKIND=1` ignores producer-supplied classes and
/// forces the blind gather for every macroblock, so the kind-aware brick can be
/// alternated against its own baseline inside ONE binary. Resolved ONCE per frame by
/// the caller and passed down: reading it per macroblock would put an atomic load and
/// a branch in both arms of the very thing being measured (see `bs_twopass`).
#[cfg(feature = "knobs")]
static NO_MBKIND: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// CORRECTNESS GATE — `RS_H264_VERIFY_MBKIND=1` derives EVERY kind-classified
/// macroblock BOTH ways and asserts they agree. This is the oracle for the whole
/// brick: a producer that mislabels a macroblock (say, calling a `B_Skip` a `Skip`
/// when direct-derived motion differs per 4x4) changes strengths silently, and the
/// byte-identical corpus gate can only tell you THAT something broke, not where.
/// Run it over the corpus once per producer change; it is far too slow to ship.
fn verify_kind() -> bool {
    // ROUTED AT BUILD TIME (routing round 2026-09-05): the shipped arm is the
    // constant below; the env A/B arm exists only under `--features knobs`.
    #[cfg(not(feature = "knobs"))]
    {
        false
    }
    #[cfg(feature = "knobs")]
    {
        use core::sync::atomic::Ordering;
        static V: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
        match V.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let on = crate::knob("RS_H264_VERIFY_MBKIND").is_some_and(|v| v != "0");
                V.store(if on { 1 } else { 2 }, Ordering::Relaxed);
                on
            }
        }
    }
}

/// Compare kind-derived against blind-derived strengths, looking ONLY at the edges
/// the consuming loops actually read. `derive_mb_kind` fills internal groups 1 and 3
/// even for an 8x8-transform macroblock (whose consumers skip them), so a raw
/// array compare would report a difference that cannot reach a pixel.
fn verify_kind_matches_blind(
    info: &BlockInfo,
    mb_x: usize,
    mb_y: usize,
    mb_t8: bool,
    kind: MbKind,
    flat_inter: bool,
    bs_v: &[[i32; 4]; 4],
    bs_h: &[[i32; 4]; 4],
) {
    let tile = gather_tile(info, mb_x, mb_y);
    let (u, f) = scan_uniform_flat(&tile);
    let (mut vv, mut vh) = ([[0i32; 4]; 4], [[0i32; 4]; 4]);
    derive_mb_bs(&tile, mb_x, mb_y, f, u, mb_t8, &mut vv, &mut vh);
    assert_eq!(
        flat_inter, f,
        "MB ({mb_x},{mb_y}) kind {kind:?}: flat_inter {flat_inter} but blind derived {f}"
    );
    for be in 0..4usize {
        if be == 0 {
            if mb_x > 0 {
                assert_eq!(
                    bs_v[0], vv[0],
                    "MB ({mb_x},{mb_y}) kind {kind:?}: left MB edge"
                );
            }
            if mb_y > 0 {
                assert_eq!(
                    bs_h[0], vh[0],
                    "MB ({mb_x},{mb_y}) kind {kind:?}: top MB edge"
                );
            }
            continue;
        }
        if flat_inter || (mb_t8 && (be == 1 || be == 3)) {
            continue; // consumers skip these entirely
        }
        assert_eq!(
            bs_v[be], vv[be],
            "MB ({mb_x},{mb_y}) kind {kind:?}: v internal edge {be}"
        );
        assert_eq!(
            bs_h[be], vh[be],
            "MB ({mb_x},{mb_y}) kind {kind:?}: h internal edge {be}"
        );
    }
}

/// OPT-IN — `RS_H264_BS_PACKED=1` derives strengths from the packed per-macroblock
/// records instead of the strided gather. Default OFF: the ceiling probe measured the
/// direct memory saving at only ~19 ns/MB of a ~400 ns/MB derivation, so this exists
/// as the ENABLER for a vectorised kernel, not as a memory win in its own right.
/// Resolved once per frame and passed down, never read per macroblock.
/// CORRECTNESS PROBE — `RS_H264_VERIFY_PACKED=1` derives every packed macroblock BOTH
/// ways on real bitstreams and reports the first divergence with its coordinates. The
/// unit oracle passes on a synthetic grid; the corpus does not. This names WHERE.
/// CORRECTNESS PROBE for the `hint_uniform` fast path in [`derive_mb_records`]:
/// with `RS_H264_VERIFY_UNIFORM_HINT=1` every hinted macroblock also runs
/// `mb_uniform` and asserts the two agree. Same shape and same reasoning as
/// [`verify_packed`] -- the implication "this kind implies uniform motion" is a
/// claim about the DECODER's control flow, and control flow is exactly what a
/// unit oracle on a synthetic record cannot check.
/// Assert the kind-derived uniformity hint against the kernel, when
/// `RS_H264_VERIFY_UNIFORM_HINT=1` on a knobs build. See [`verify_uniform_hint`].
pub fn verify_uniform_hint_check(rec: &MbPack) {
    if verify_uniform_hint() {
        assert!(
            mb_uniform(rec),
            "kind hint claimed uniform motion, mb_uniform disagrees"
        );
    }
}

pub fn verify_uniform_hint() -> bool {
    #[cfg(not(feature = "knobs"))]
    {
        false
    }
    #[cfg(feature = "knobs")]
    {
        use core::sync::atomic::Ordering;
        static V: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
        match V.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let b = crate::knob("RS_H264_VERIFY_UNIFORM_HINT").is_some();
                V.store(if b { 1 } else { 2 }, Ordering::Relaxed);
                b
            }
        }
    }
}

fn verify_packed() -> bool {
    // ROUTED AT BUILD TIME (routing round 2026-09-05): the shipped arm is the
    // constant below; the env A/B arm exists only under `--features knobs`.
    #[cfg(not(feature = "knobs"))]
    {
        false
    }
    #[cfg(feature = "knobs")]
    {
        use core::sync::atomic::Ordering;
        static V: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
        match V.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let on = crate::knob("RS_H264_VERIFY_PACKED").is_some_and(|v| v != "0");
                V.store(if on { 1 } else { 2 }, Ordering::Relaxed);
                on
            }
        }
    }
}

fn bs_packed_on() -> bool {
    // ROUTED AT BUILD TIME (routing round 2026-09-05): the shipped arm is the
    // constant below; the env A/B arm exists only under `--features knobs`.
    #[cfg(not(feature = "knobs"))]
    {
        true
    }
    #[cfg(feature = "knobs")]
    {
        use core::sync::atomic::Ordering;
        static ON: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
        match ON.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                // DEFAULT ON since 2026-08-02. Polarity written as an explicit opt-OUT so
                // it is a decision, not a flag accident: an ABSENT variable means the fast
                // path, and only the literal "0" restores the blind gather.
                //
                // Promoted on three independent interleaved runs (main corpus, 1800 frames
                // 720p, pinned, CPU time, ABBA), each with a null arm in the same session:
                //   packed layout alone   median +1.7%    8/9,  z = 2.33
                //   + both AVX2 kernels   median +6.7%   11/15, z = 1.81
                //   + both AVX2 kernels   median +3.3%   12/15, z = 2.32  <- deciding run
                //   null arms             1.000 / 1.039         z = -1.13 / 0.38
                // The two full-stack runs pool to 23/30, z = 2.92.
                //
                // Honest shape: single-run medians ranged 1.7-6.7% because this box drifts,
                // so the WIN RATE carries the verdict; the median is the effect-size
                // estimate, not the proof.
                let off = crate::knob("RS_H264_BS_PACKED").is_some_and(|v| v == "0");
                ON.store(if off { 2 } else { 1 }, Ordering::Relaxed);
                !off
            }
        }
    }
}

fn kind_gate_off() -> bool {
    // ROUTED AT BUILD TIME (routing round 2026-09-05): the shipped arm is the
    // constant below; the env A/B arm exists only under `--features knobs`.
    #[cfg(not(feature = "knobs"))]
    {
        false
    }
    #[cfg(feature = "knobs")]
    {
        use core::sync::atomic::Ordering;
        match NO_MBKIND.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let off = crate::knob("RS_H264_NO_MBKIND").is_some_and(|v| v != "0");
                NO_MBKIND.store(if off { 1 } else { 2 }, Ordering::Relaxed);
                off
            }
        }
    }
}

#[inline]
fn scan_predicates(tile: &Tile, two_pass: bool) -> (bool, bool) {
    if two_pass {
        scan_two_pass(tile)
    } else {
        scan_uniform_flat(tile)
    }
}

pub fn derive_mb(info: &BlockInfo, mb_x: usize, mb_y: usize, mb_t8: bool) -> MbBs {
    let tile = gather_tile(info, mb_x, mb_y);
    let (uniform_motion, flat_inter) = scan_predicates(&tile, bs_twopass());
    let (mut bs_v, mut bs_h) = ([[0i32; 4]; 4], [[0i32; 4]; 4]);
    derive_mb_bs(
        &tile,
        mb_x,
        mb_y,
        flat_inter,
        uniform_motion,
        mb_t8,
        &mut bs_v,
        &mut bs_h,
    );
    let pack = |a: [[i32; 4]; 4]| a.map(|e| e.map(|x| x as u8));
    MbBs {
        v: pack(bs_v),
        h: pack(bs_h),
    }
}

/// The 5×5 neighbourhood an MB's edges can reach: row/col 0 are the top and left
/// neighbour blocks, rows/cols 1..=4 the MB's own 4×4 grid. Entries outside the
/// picture stay `Default` and are never read (the frame-edge groups are skipped).
type Tile = [[Blk; 5]; 5];

/// Gather the tile for macroblock (`mb_x`, `mb_y`).
fn gather_tile(info: &BlockInfo, mb_x: usize, mb_y: usize) -> Tile {
    #[cfg(accel)]
    rusty_h264_accel::census::DRV_GATHER_TILE.base();
    let mut t: Tile = Default::default();
    let (bx0, by0) = (mb_x * 4, mb_y * 4);
    // REFUTED AND REVERTED: window-slicing all six grids so the twenty-four
    // `Blk::load`s share one bound per grid removed 7 of 33 panics and cost
    // +57.6% instructions (908 -> 1431) - the closure, the conditional List-1
    // slices and the inlined ref mapping are far more code than the checks they
    // fold. The per-load checks here are cheap and well predicted.
    // The MB's own blocks: four contiguous runs of four.
    for r in 0..4 {
        let row = (by0 + r) * info.w4 + bx0;
        for c in 0..4 {
            t[r + 1][c + 1] = Blk::load(info, row + c);
        }
    }
    if mb_x > 0 {
        for r in 0..4 {
            t[r + 1][0] = Blk::load(info, (by0 + r) * info.w4 + bx0 - 1);
        }
    }
    if mb_y > 0 {
        let row = (by0 - 1) * info.w4 + bx0;
        for c in 0..4 {
            t[0][c + 1] = Blk::load(info, row + c);
        }
    }
    // `mb_type` is a per-macroblock syntax element, so every 4×4 block of a
    // macroblock shares its intra/inter status. `derive_mb_bs` depends on this to
    // replace per-edge intra tests with per-macroblock constant fills.
    debug_assert!(
        (1..5).all(|r| (1..5).all(|c| t[r][c].inter == t[1][1].inter)),
        "macroblock ({mb_x},{mb_y}) mixes intra and inter 4x4 blocks"
    );
    t
}

/// Selects the boundary-strength derivation. Default (and shipped path) is the
/// per-MB TILE; `RS_H264_DEBLOCK_BRANCHY=1` restores the original per-edge
/// derivation straight off the frame arrays.
///
/// This exists so both arms live in ONE binary and a benchmark can alternate
/// them under the same thermal state — comparing separate builds on this machine
/// has ~20% run-to-run drift, which cannot resolve the effect being measured.
/// It doubles as the fallback switch. Read once; the branch predicts perfectly.
static BS_MODE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

fn branchless_bs() -> bool {
    // ROUTED AT BUILD TIME (routing round 2026-09-05): the shipped arm is the
    // constant below; the env A/B arm exists only under `--features knobs`.
    #[cfg(not(feature = "knobs"))]
    {
        true
    }
    #[cfg(feature = "knobs")]
    {
        use core::sync::atomic::Ordering;
        match BS_MODE.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let branchy = crate::knob("RS_H264_DEBLOCK_BRANCHY").is_some_and(|v| v != "0");
                BS_MODE.store(if branchy { 2 } else { 1 }, Ordering::Relaxed);
                !branchy
            }
        }
    }
}

/// Whether the per-MB tile path is active.
fn deblock_tile() -> bool {
    branchless_bs()
}

/// DEFAULT OFF. Deriving boundary strengths in the encode loop makes the
/// deblocking stage 1.4-1.7x faster but does NOT reduce total encode time: the
/// block grids were never cold (~90 KB at CIF, L2-resident), so the derivation
/// costs the same in a streaming pass, and the encode loop's contended working
/// set makes it cost MORE there — measured, the loop grew about twice the
/// derivation's own cost. Kept behind this switch with its tests, because the
/// machinery is what a future commit-time derivation (values still in registers,
/// no grid re-read) would build on.
static BS_PRECOMP: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Whether callers may supply precomputed boundary strengths (the encoder path).
pub fn precomputed_bs_enabled() -> bool {
    BS_PRECOMP.load(core::sync::atomic::Ordering::Relaxed) != 0
}

/// Toggle the precomputed-strength path so a benchmark can ALTERNATE the two
/// designs inside ONE process.
#[doc(hidden)]
pub fn set_precomputed_bs(on: bool) {
    BS_PRECOMP.store(on as u8, core::sync::atomic::Ordering::Relaxed);
}

/// Force the deblocking boundary-strength arm at runtime. Exists so a benchmark
/// can ALTERNATE the arms inside one process under one thermal state; comparing
/// separate builds cannot resolve the effect on this machine.
#[doc(hidden)]
pub fn set_branchless_bs(on: bool) {
    BS_MODE.store(
        if on { 1 } else { 2 },
        core::sync::atomic::Ordering::Relaxed,
    );
}

impl BlockInfo<'_> {
    #[inline]
    fn at(&self, bx: usize, by: usize) -> usize {
        by * self.w4 + bx
    }

    /// Boundary strength between left/above block `p` and current block `q`
    /// (spec §8.7.2.1). `mb_edge` is true on macroblock boundaries.
    ///
    /// Written branchlessly on purpose. Real content mixes intra/inter, coded and
    /// uncoded blocks, and per-block motion, so the natural short-circuit form
    /// (`if intra … else if nnz … else if motion …`) mispredicts on nearly every
    /// 4×4 edge: the anatomy bench measures the identical code at ~240 ns/MB on
    /// uniform data and ~515 ns/MB once the block state varies, which is the
    /// whole of our gap to x264 here (x264 derives bS with a branchless SIMD
    /// kernel). Evaluating all three candidates costs a few extra loads and beats
    /// paying a ~15-cycle mispredict per edge.
    #[inline]
    fn bs(&self, p: usize, q: usize, mb_edge: bool) -> i32 {
        if branchless_bs() {
            self.bs_branchless(p, q, mb_edge)
        } else {
            self.bs_branchy(p, q, mb_edge)
        }
    }

    /// The original short-circuit form, kept as the A/B arm and the fallback.
    /// Identical output to [`Self::bs_branchless`] by construction.
    fn bs_branchy(&self, p: usize, q: usize, mb_edge: bool) -> i32 {
        if !self.inter_at(p) || !self.inter_at(q) {
            if mb_edge {
                4
            } else {
                3
            }
        } else if self.nnz_at(p) > 0 || self.nnz_at(q) > 0 {
            2
        } else if self.inter_bs1(p, q) {
            1
        } else {
            0
        }
    }

    #[inline]
    fn bs_branchless(&self, p: usize, q: usize, mb_edge: bool) -> i32 {
        let intra = !(self.inter_at(p) & self.inter_at(q));
        let nz = (self.nnz_at(p) | self.nnz_at(q)) != 0;
        let moved = self.inter_bs1(p, q);
        let intra_bs = if mb_edge { 4 } else { 3 };
        // Priority intra > coefficients > motion, as selects rather than branches.
        let motion_bs = moved as i32; // 1 or 0
        let non_intra = if nz { 2 } else { motion_bs };
        if intra {
            intra_bs
        } else {
            non_intra
        }
    }

    /// Whether two residual-free inter blocks get boundary strength 1: they use
    /// different reference pictures, a different number of motion vectors, or a
    /// motion vector differs by ≥ 1 full sample (matched by reference picture, so
    /// the same picture in different lists is recognised). Spec §8.7.2.1.
    fn inter_bs1(&self, p: usize, q: usize) -> bool {
        // Single-list fast path (P and I slices — `ref_id1` empty). This is the
        // overwhelmingly common case, and it collapses to two comparisons: the
        // general path below builds a two-slot [(ref, mv); 2] array per side and
        // matches on the slot count, which the anatomy bench showed dominates
        // deblocking. Exactly equivalent here: with one list, `pn`/`qn` are just
        // "is the slot used", so a differing ref_id covers both the
        // different-count and different-picture cases, and two unused slots give
        // pn == qn == 0 => false.
        if self.ref_id1.is_empty() {
            // Branchless (see `bs`): `|`/`&` rather than `||`/`&&` so there is no
            // data-dependent branch here either. The single `is_empty` test above
            // is uniform across a whole frame and predicts perfectly.
            let (rp, rq) = (self.ref_at(p), self.ref_at(q));
            let (a, b) = (self.mv_at(p), self.mv_at(q));
            let f4 = |d: i32| (d.wrapping_add(3) as u32) >= 7;
            let far = f4(a.0 - b.0) | f4(a.1 - b.1);
            // Differing refs ⇒ bS 1 (this also covers "one slot used, one not",
            // the general path's differing-count case). Both unused ⇒ 0.
            return (rp != rq) | ((rp != NO_REF) & far);
        }
        // (reference id, motion vector) for each used prediction slot.
        let used = |i: usize| {
            let mut v = [(0i32, (0i32, 0i32)); 2];
            let mut n = 0;
            if self.ref_at(i) != NO_REF {
                v[n] = (self.ref_at(i), self.mv_at(i));
                n += 1;
            }
            // `ref_id1` may be empty (P frames have no List-1 — the caller skips
            // building it, since every entry would be NO_REF anyway).
            if !self.ref_id1.is_empty() && self.ref1_at(i) != NO_REF {
                v[n] = (self.ref1_at(i), self.mv1_at(i));
                n += 1;
            }
            (v, n)
        };
        let (pv, pn) = used(p);
        let (qv, qn) = used(q);
        if pn != qn {
            return true; // different number of motion vectors
        }
        // WIN: same |d| >= 4 identity, and `|` rather than `||` so the second component
    // carries no branch of its own.
    let far = |a: (i32, i32), b: (i32, i32)| {
        let f = |d: i32| (d.wrapping_add(3) as u32) >= 7;
        f(a.0 - b.0) | f(a.1 - b.1)
    };
        match pn {
            0 => false,
            1 => pv[0].0 != qv[0].0 || far(pv[0].1, qv[0].1),
            _ => {
                // Two references each: the picture *sets* must match, and the
                // motion vectors for corresponding pictures must be close. If both
                // slots are the same picture, either pairing is acceptable.
                let direct = !far(pv[0].1, qv[0].1) && !far(pv[1].1, qv[1].1);
                let swap = !far(pv[0].1, qv[1].1) && !far(pv[1].1, qv[0].1);
                if pv[0].0 == pv[1].0 {
                    qv[0].0 != pv[0].0 || qv[1].0 != pv[0].0 || !(direct || swap)
                } else if pv[0].0 == qv[0].0 && pv[1].0 == qv[1].0 {
                    !direct
                } else if pv[0].0 == qv[1].0 && pv[1].0 == qv[0].0 {
                    !swap
                } else {
                    true // different picture sets
                }
            }
        }
    }
}

/// Applies the deblocking filter in place to a fully-reconstructed frame. `qp`
/// is the (constant) luma QP, `qpc` the chroma QP, and `info` supplies the
/// per-block state used to derive boundary strengths (for an all-intra frame
/// this reduces to the fixed 4/3 strengths).
/// Edge thresholds `(α, β, tc0[bS-1])` for a given averaged QP and the slice's
/// filter offsets (spec §8.7.2.2): α/tc0 indexed by `indexA`, β by `indexB`.
// Scalar-chroma only since the vector arms read lane rows (`thresholds_lanes`).
#[cfg(not(accel))]
#[inline]
fn thresholds(qpav: i32, offset_a: i32, offset_b: i32) -> (i32, i32, [i32; 3]) {
    // MEASUREMENT ONLY (env-gated): counts REAL invocations, so the per-MB
    // caching of the internal-edge set is directly visible.
    filtstat::bump(&filtstat::FR_THRESH, 1);
    let ia = (qpav + offset_a).clamp(0, 51) as usize;
    let ib = (qpav + offset_b).clamp(0, 51) as usize;
    (ALPHA[ia], BETA[ib], TC0[ia])
}

/// Per-indexA `tc` LANE values for the vector kernels, indexed by bS. Luma: bS
/// 1..=3 -> tc0, anything else -> -1 (the kernels' "skip this group" marker).
/// Chroma: bS 1..=3 -> tc0 + 1, anything else -> 0. Rows are 8 wide so the index
/// is `bS & 7`: stored strengths are 0..=4 by construction (the derivation writes
/// them, the stream never does), and entries 4..=7 hold the same "else" value the
/// range test gave, so the lookup is the old per-lane result exactly.
///
/// WIN (callgrind): the old per-lane build ran `(1..4).contains(&bs)` and then,
/// inside `tc0_luma`, the same range test again before a 3-entry index. Its glue
/// was the largest single item in `filter_frame_rows_pre`'s self cost (range.rs,
/// cmp.rs and array/mod.rs lines, ~38M Ir on shields CAVLC). A STATIC table
/// costs no build at all. That is the difference from the refuted note above,
/// which built an 8-entry table per macroblock and was priced statically.
const fn tc_lane_rows(chroma: bool) -> [[i8; 8]; 52] {
    let mut t = [[0i8; 8]; 52];
    let mut ia = 0;
    while ia < 52 {
        let mut b = 0;
        while b < 8 {
            t[ia][b] = if b >= 1 && b <= 3 {
                if chroma {
                    TC0[ia][b - 1] as i8 + 1
                } else {
                    TC0[ia][b - 1] as i8
                }
            } else if chroma {
                0
            } else {
                -1
            };
            b += 1;
        }
        ia += 1;
    }
    t
}
// (NULL ARM, measured: writing the four lookups out as an array literal instead
// of `bs4.map(..)` moved the 7-stream total by -86 Ir. The census charged the
// lane loads to `core::array` lines because that is where `map` inlines them;
// LLVM emits the same four loads either way.)
static TC_LUMA_LANES: [[i8; 8]; 52] = tc_lane_rows(false);
#[cfg(accel)]
static TC_CHROMA_LANES: [[i8; 8]; 52] = tc_lane_rows(true);

/// `thresholds()` with the tc0 triple replaced by its lane row (see
/// `tc_lane_rows`). The clamp that makes `ia` a valid index is visible here, so
/// the row reference costs no bounds check.
#[inline]
fn thresholds_lanes(
    qpav: i32,
    offset_a: i32,
    offset_b: i32,
    rows: &'static [[i8; 8]; 52],
) -> (i32, i32, &'static [i8; 8]) {
    filtstat::bump(&filtstat::FR_THRESH, 1);
    let ia = (qpav + offset_a).clamp(0, 51) as usize;
    let ib = (qpav + offset_b).clamp(0, 51) as usize;
    (ALPHA[ia], BETA[ib], &rows[ia])
}

// (REFUTED: a tc0 LOOKUP TABLE for the per-lane `tc` build. Replacing the
// range test `(1..4).contains(&bs)` plus the 3-element index with an 8-entry
// `[i8; 8]` indexed by `bs & 7` -- no branch, no guard, built at most twice per
// macroblock -- measured filter_frame_rows_pre 1,328 -> 1,336 and the binary
// +11. LLVM had already turned the range test into something at least as good,
// and the table build cost more than the branch it removed.)

pub fn filter_frame(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    mb_w: usize,
    mb_h: usize,
    mb_qp: &[u8],
    chroma_qp_offset: i32,
    offset_a: i32,
    offset_b: i32,
    info: &BlockInfo,
) {
    filter_frame_rows(
        y,
        u,
        v,
        mb_w,
        mb_h,
        0..mb_h,
        mb_qp,
        chroma_qp_offset,
        offset_a,
        offset_b,
        info,
    )
}

/// The NON-PRECOMPUTED derivation, outlined.
///
/// The decoder always supplies precomputed strengths (`info.bs` non-empty), so
/// every line of this - the kind fast path, the packed records, the 5x5 `Tile`
/// gather and the blind 16-block `flat_inter` scan - is dead on the shipped
/// decode path. It was nonetheless inlined into `filter_frame_rows`, where the
/// line-attributed assembly put THIRTEEN of the function's twenty-six
/// `panic_bounds_check` edges inside it, along with the 800-byte `Tile` that
/// drives the stack frame. Outlining leaves the hot loop with the precomputed
/// arm only; the encoder and the tile/packed A/B arms reach it through one
/// call, exactly as before.
///
/// Returns `flat_inter`; writes the strengths through `bs_v` / `bs_h`.
#[inline(never)]
fn derive_mb_general(
    info: &BlockInfo,
    mb_x: usize,
    mb_y: usize,
    mb_w: usize,
    mb_t8: bool,
    use_tile: bool,
    kind_off: bool,
    two_pass: bool,
    verify_kinds: bool,
    packs: Option<&Vec<MbPack>>,
    bs_v: &mut [[i32; 4]; 4],
    bs_h: &mut [[i32; 4]; 4],
) -> bool {
    #[cfg(accel)]
    rusty_h264_accel::census::DRV_MB_GENERAL.base();
    let fast_kind = if use_tile && !kind_off {
        match info
            .kind
            .get((Ix(mb_y) * mb_w + mb_x).0)
            .copied()
            .and_then(MbKind::from_u8)
        {
            Some(k) if k != MbKind::Inter => Some(k),
            _ => None,
        }
    } else {
        None
    };

    let blind_tile = use_tile && fast_kind.is_none() && packs.is_none();
    // Declared before the predicate chain: the packed derivation produces
    // `flat_inter` and the strengths in ONE traversal, so it cannot be split
    // across the two chains the way the tile path is.
    let packed_mb = packs.filter(|_| use_tile && fast_kind.is_none());
    // MATERIALISE THE TILE ONLY ON THE BLIND PATH. Writing
    // `else { Default::default() }` here cost an 800-byte zero-init of the
    // 5x5 `Tile` on every CLASSIFIED macroblock — i.e. this brick removed a
    // gather and added ~4 GB of memset, and measured 1.2-17.0% SLOWER in
    // 4/4 pairs. `Option` keeps the fast path free of it entirely.
    let tile = if blind_tile {
        Some(gather_tile(info, mb_x, mb_y))
    } else {
        None
    };

    // ONE walk yields both predicates — see `scan_uniform_flat`. The
    // non-tile arm has no `uniform_motion` consumer (it derives per-edge
    // off the frame arrays), so it keeps returning `flat_inter` alone.
    let mut uniform_motion = false;
    let flat_inter = if let Some(k) = fast_kind {
        match k {
            // No coefficients and one shared (ref, mv): every internal
            // strength is 0 by construction.
            MbKind::Skip => true,
            // CAUGHT BY THE ORACLE: a single-partition inter macroblock
            // with NO coefficients is flat too — uniform motion means the
            // blind predicate reduces to exactly "no block has nnz".
            // Hardcoding `false` here was pixel-identical (the strengths
            // are all 0 either way) but made the consuming loops walk the
            // internal edge groups instead of skipping them, throwing away
            // part of the win. 16 contiguous nnz bytes — the same data
            // `derive_mb_kind` already reads for this class.
            MbKind::InterUniform => {
                // Row slices: one range check per ROW instead of one per block.
                let (bx0, by0) = (mb_x * 4, mb_y * 4);
                (0..4).all(|r| {
                    info.nnz[(by0 + r) * info.w4 + bx0..][..4]
                        .iter()
                        .all(|&n| n == 0)
                })
            }
            _ => false,
        }
    } else if let Some(pk) = packed_mb {
        #[cfg(feature = "profile")]
        census::PACKED_MB.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        let pflat = derive_mb_packed(pk, mb_w, mb_x, mb_y, mb_t8, bs_v, bs_h);
        if verify_packed() {
            // UNMASKED: all 32 strengths, not just the ones the consuming
            // loops read. A masked oracle can pass while the corpus diverges.
            let t = gather_tile(info, mb_x, mb_y);
            let (u, f) = scan_uniform_flat(&t);
            let (mut tv, mut th) = ([[0i32; 4]; 4], [[0i32; 4]; 4]);
            derive_mb_bs(&t, mb_x, mb_y, f, u, mb_t8, &mut tv, &mut th);
            assert_eq!(pflat, f, "MB ({mb_x},{mb_y}) t8={mb_t8}: flat_inter");
            assert_eq!(*bs_v, tv, "MB ({mb_x},{mb_y}) t8={mb_t8} flat={f}: bs_v");
            assert_eq!(*bs_h, th, "MB ({mb_x},{mb_y}) t8={mb_t8} flat={f}: bs_h");
        }
        pflat
    // `blind_tile` implies `tile` is Some, but that is an argument rather than a
    // type -- so bind it instead of asserting it. If the two ever disagreed, the
    // general path below is the conservative answer; a panic is not.
    } else if let Some(t) = tile.as_ref().filter(|_| blind_tile) {
        let (u, f) = scan_predicates(t, two_pass);
        uniform_motion = u;
        f
    } else {
        // ROW SLICES for every grid, INCLUDING block 0. The scan walks a
        // contiguous 4-block row at a time, so one range check per row per grid
        // replaces one per block per grid - and taking block 0's values out of
        // row 0's slice keeps them on the same proof, instead of four more
        // whole-grid indexings at `b0`.
        let has1 = !info.ref_id1.is_empty();
        let mut ok = true;
        // Reference ids stay at the GRID width (i8) here: this scan only ever
        // compares them to each other, so widening every element to i32 would be
        // work with no reader.
        // Grid-width tuples: this scan only compares entries to each other.
        let mut anchor: Option<(i8, (i16, i16), i8, (i16, i16))> = None;
        'scan: for by in 0..4 {
            let row = (mb_y * 4 + by) * info.w4 + mb_x * 4;
            let inter = &info.inter[row..][..4];
            let nnz = &info.nnz[row..][..4];
            let rid = &info.ref_id[row..][..4];
            let mvr = &info.mv[row..][..4];
            let (rid1, mv1r): (&[i8], &[(i16, i16)]) = if has1 {
                (&info.ref_id1[row..][..4], &info.mv1[row..][..4])
            } else {
                (&[], &[])
            };
            // Block 0 seeds the reference values; the original read them through
            // `b0` before the loop and then compared block 0 to itself, which is
            // trivially true. Resolved once per ROW (it only ever fires on the
            // first), not once per block.
            let (r0, m0, r10, m10) = *anchor.get_or_insert_with(|| {
                (
                    rid[0],
                    mvr[0],
                    if has1 { rid1[0] } else { NO_REF_I8 },
                    if has1 { mv1r[0] } else { (0, 0) },
                )
            });
            for bx in 0..4 {
                if !inter[bx] || nnz[bx] != 0 || rid[bx] != r0 || mvr[bx] != m0 {
                    ok = false;
                    break 'scan;
                }
                if has1 && (rid1[bx] != r10 || mv1r[bx] != m10) {
                    ok = false;
                    break 'scan;
                }
            }
        }
        ok
    };
    // ---- boundary strengths for the whole macroblock, derived ONCE ----
    // The chroma edge groups are CO-LOCATED with luma edges 0 and 2 and
    // derive identical strengths (pinned by `chroma_bs_matches_luma`), so
    // deriving them in the chroma loops recomputed 16 of the 48 per-MB
    // strengths. Guards mirror the consuming loops exactly, so nothing is
    // derived that was not derived before; edges left at zero are exactly
    // the edges those loops skip.
    if packed_mb.is_some() {
        // Already written by `derive_mb_packed` above: unlike the tile path,
        // the packed derivation produces `flat_inter` AND the strengths in one
        // traversal, so it cannot be split across the two chains.
    } else if let Some(k) = fast_kind {
        // Write i32 strengths straight into the consuming arrays. Going via
        // `derive_mb_kind`'s packed `MbBs` cost 32 u8->i32 stores per
        // classified macroblock that the blind path never pays — pure
        // addition on the path that is supposed to be cheaper.
        derive_mb_kind_into(info, mb_x, mb_y, k, bs_v, bs_h);
        if verify_kinds {
            verify_kind_matches_blind(info, mb_x, mb_y, mb_t8, k, flat_inter, &*bs_v, &*bs_h);
        }
    } else if let Some(t) = tile.as_ref().filter(|_| blind_tile) {
        derive_mb_bs(
            t,
            mb_x,
            mb_y,
            flat_inter,
            uniform_motion,
            mb_t8,
            bs_v,
            bs_h,
        );
    }
    flat_inter
}

/// [`filter_frame`] restricted to macroblock rows `rows` — the row-interleave
/// campaign's unit (docs/row-interleave-plan.md R3): the decoder filters row
/// `r` the moment it finishes decoding, spec raster order preserved exactly.
/// Filter rows with the boundary strengths ALREADY PRECOMPUTED in `info.bs`.
///
/// Identical to [`filter_frame_rows`] except that "precomputed" is a CONSTANT
/// rather than `!info.bs.is_empty()`. That single fact makes the entire blind
/// derivation subtree -- `derive_mb_general`, `gather_tile`, `derive_mb_bs`,
/// `derive_mb_kind_into` -- statically unreachable, so LTO drops ~4.3k
/// instructions of it out of a decoder that never executed any of it. The
/// decoder always precomputes (`bs_pre_on()` is a build-time `true`, and the
/// row-deblock path fills `bs_frame`), it just had no way to say so.
pub fn filter_frame_rows_pre(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    mb_w: usize,
    mb_h: usize,
    rows: core::ops::Range<usize>,
    mb_qp: &[u8],
    chroma_qp_offset: i32,
    offset_a: i32,
    offset_b: i32,
    info: &BlockInfo,
) {
    #[cfg_attr(not(accel), allow(unused_mut))]
    let mut rows = rows;
    #[cfg(accel)]
    while !rows.is_empty() {
        let at = (rows.start, chroma_qp_offset, offset_a, offset_b);
        if !filter_row_direct(y, u, v, mb_w, mb_qp, info.bs, at) {
            break;
        }
        rows.start += 1;
    }
    if rows.is_empty() {
        return;
    }
    filter_frame_rows_impl::<true>(
        y, u, v, mb_w, mb_h, rows, mb_qp, chroma_qp_offset, offset_a, offset_b, info,
    )
}

/// The thresholds of [`edge_thresholds`] as the row filter reads them. Entry `i` is
/// `indexA` (or `indexB`) `i - 12`, clamped, so a slice's offset in -12..=12 is a
/// position in the table and a QP of 0..=63 needs no clamp after it.
#[cfg(accel)]
static INDEX_A: [rusty_h264_accel::IndexA; 88] = {
    let (luma, chroma) = (tc_lane_rows(false), tc_lane_rows(true));
    let none = rusty_h264_accel::IndexA {
        alpha_less_1: 0,
        off: true,
        luma: [0; 8],
        chroma: [0; 8],
    };
    let mut t = [none; 88];
    let mut i = 0;
    while i < 88 {
        let ia = clamped_index(i);
        t[i].off = ALPHA[ia] == 0;
        t[i].alpha_less_1 = if ALPHA[ia] == 0 { 0 } else { ALPHA[ia] as u8 - 1 };
        t[i].luma = luma[ia];
        t[i].chroma = chroma[ia];
        i += 1;
    }
    t
};
/// Beta, laid out as [`INDEX_A`].
#[cfg(accel)]
static INDEX_B: [u8; 88] = {
    let mut t = [0; 88];
    let mut i = 0;
    while i < 88 {
        t[i] = BETA[clamped_index(i)] as u8;
        i += 1;
    }
    t
};
/// Chroma QP by luma QP plus `chroma_qp_index_offset`, laid out as [`INDEX_A`].
#[cfg(accel)]
static CHROMA_QP: [u8; 88] = {
    let mut t = [0; 88];
    let mut i = 0;
    while i < 88 {
        t[i] = crate::predict::chroma_qp(clamped_index(i) as u8);
        i += 1;
    }
    t
};
#[cfg(accel)]
const fn clamped_index(i: usize) -> usize {
    let i = i.saturating_sub(12);
    if i > 51 {
        51
    } else {
        i
    }
}

/// One macroblock row through the row filter; `at` is the row and the chroma QP, alpha
/// and beta offsets. `false`: nothing was done.
#[cfg(accel)]
fn filter_row_direct(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    mb_w: usize,
    mb_qp: &[u8],
    bs: &[MbBs],
    at: (usize, i32, i32, i32),
) -> bool {
    fn from<T>(table: &'static [T; 88], offset: i32) -> Option<&'static [T; 64]> {
        let first = usize::try_from(offset.checked_add(12)?).ok()?;
        table.get(first..)?.first_chunk()
    }
    let (row, chroma, a, b) = at;
    let first = row * mb_w;
    let own = first..first + mb_w;
    let (Some(chroma_qp), Some(index_a), Some(beta)) =
        (from(&CHROMA_QP, chroma), from(&INDEX_A, a), from(&INDEX_B, b))
    else {
        return false;
    };
    let (Some(qp), Some(bs)) = (mb_qp.get(own.clone()), bs.get(own)) else {
        return false;
    };
    let f = rusty_h264_accel::RowFilter {
        mb_w,
        row,
        qp,
        qp_above: &mb_qp[first.saturating_sub(mb_w)..first],
        index_a,
        beta,
        chroma_qp,
    };
    rusty_h264_accel::deblock_row(y, u, v, &f, |x| {
        let b = &bs[x];
        let e = |k: usize| u32::from_ne_bytes(if k < 4 { b.v[k] } else { b.h[k - 4] });
        [e(0), e(1), e(2), e(3), e(4), e(5), e(6), e(7)]
    })
}

pub fn filter_frame_rows(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    mb_w: usize,
    mb_h: usize,
    rows: core::ops::Range<usize>,
    mb_qp: &[u8],
    chroma_qp_offset: i32,
    offset_a: i32,
    offset_b: i32,
    info: &BlockInfo,
) {
    filter_frame_rows_impl::<false>(
        y, u, v, mb_w, mb_h, rows, mb_qp, chroma_qp_offset, offset_a, offset_b, info,
    )
}

fn filter_frame_rows_impl<const PRE: bool>(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    mb_w: usize,
    mb_h: usize,
    rows: core::ops::Range<usize>,
    mb_qp: &[u8],
    chroma_qp_offset: i32,
    offset_a: i32,
    offset_b: i32,
    info: &BlockInfo,
) {
    let _g = crate::prof::scope(crate::prof::Stage::Deblock);
    let cw = mb_w * 16;
    let ccw = mb_w * 8;
    // Per-edge QP: deblock strength uses the average of the two adjacent
    // macroblocks' QPy (spec §8.7.2). For an internal edge both sides share the
    // current MB's QP. Chroma averages the two MBs' QPc.
    let qpc = |qpy_val: i32| {
        crate::predict::chroma_qp((qpy_val + chroma_qp_offset).clamp(0, 51) as u8) as i32
    };
    // Arms resolved ONCE per frame, never per macroblock (see `bs_twopass`).
    let fs = filtstat::on();
    let two_pass = bs_twopass();
    let kind_off = kind_gate_off();
    let verify_kinds = verify_kind();
    // ONE streaming pass over the frame arrays, not 3600 scattered gathers. `None`
    // when the frame carries List-1 data (B slices), which MbPack does not model —
    // those macroblocks keep the blind path.
    // PRE already means the strengths are precomputed, i.e. `info.bs` is NOT
    // empty -- but the compiler cannot see that through the slice, so stating it
    // as a const generic is what folds the whole pack path away in the decoder
    // instantiation: the MbPack buffer and `pack_frame_into` with it.
    //
    // THE `take()` HAS TO BE INSIDE THE BRANCH, and the note that used to sit here
    // claimed the fold covered it when the emitted asm said otherwise. `take()`
    // is a WRITE -- it swaps the cell to an empty Vec -- so hoisting it above the
    // condition gives it a side effect the compiler must keep, and the decoder's
    // instantiation carried the thread-local, its lazy-init check and its
    // destructor registration for a value it then handed straight back. A dead
    // branch does not fold if the value feeding it was produced by a side effect.
    let packs: Option<Vec<MbPack>> = if !PRE && bs_packed_on() && info.bs.is_empty() && deblock_tile() {
        let mut buf = PACK_SCRATCH.take();
        {
            let _pg = crate::prof::scope(crate::prof::Stage::DebPack);
            pack_frame_into(info, mb_w, mb_h, &mut buf);
        }
        Some(buf)
    } else {
        None
    };

    for mb_y in rows {
        // ROW SLICES. Every one of these grids is indexed `mb_y * mb_w + mb_x`
        // inside the macroblock loop, and the compiler cannot prove that in
        // range against the whole-frame length - it emitted a
        // `panic_bounds_check` for each. Sliced to THIS row, `[mb_x]` is
        // provably `< mb_w` and the checks fold away. Same shape that took
        // `pack_mb` from six panic edges to one.
        let row0 = mb_y * mb_w;
        // `&x[a..][..n]` and NOT `&x[a..a+n]`: the second form leaves the length
        // as an expression LLVM has to reassociate, and it then failed to prove
        // `mb_x < len` for the macroblock loop - the checks merely MOVED. The
        // re-slice makes the length literally `mb_w`.
        let qp_row = &mb_qp[row0..][..mb_w];
        let qp_up_row = if mb_y > 0 {
            Some(&mb_qp[row0 - mb_w..][..mb_w])
        } else {
            None
        };
        // WIN: PRE means the strengths ARE present, so the None arm is dead in the
        // decoder instantiation and every later `bs_row` test folds with it.
        let bs_row = if !PRE && info.bs.is_empty() {
            None
        } else {
            Some(&info.bs[row0..][..mb_w])
        };
        let t8_row = if info.t8x8.is_empty() {
            None
        } else {
            Some(&info.t8x8[row0..][..mb_w])
        };
        for mb_x in 0..mb_w {
            // `t8x8` may be empty (no MB uses the 8×8 transform — Baseline); treat
            // an empty grid as all-false so the caller can skip allocating it.
            // A "flat inter MB" — every 4x4 inter, zero nnz, one (ref, mv) pair (e.g.
            // any skip MB) — has bs = 0 on ALL its internal edges by §8.7.2.1 (no
            // coefficients, same reference, identical motion), so the six internal
            // edge groups can be skipped wholesale. Byte-identical control flow.
            // Gather the MB's 4×4 block state once (see `Blk`). Every boundary
            // strength below then reads the tile instead of the strided frame
            // arrays. Only valid for a single reference list; B slices keep the
            // original per-edge path untouched.
            // `deblock_tile()` selects the arm so a bench can alternate the whole
            // brick (tile vs the original per-edge derivation) in one process.
            // Precomputed strengths short-circuit the gather AND the derivation;
            // flat_inter and the t8x8 skips are already baked into the stored
            // zeros, which the all-zero early-out below handles identically.
            let _dg = crate::prof::scope(crate::prof::Stage::DebDerive);
            // PRE makes this a CONSTANT, which is what folds the blind subtree away.
            let precomputed = PRE || !info.bs.is_empty();
            // ALL-ZERO MACROBLOCK, DECIDED FIRST. Every edge group below opens
            // with an all-zero early-out, so a macroblock whose stored strengths
            // are all 0 filters nothing. On the decoder's PRECOMPUTED path that
            // is the dominant class - census DBSDERIVE allzero: 88.9%
            // screen_text, 78.1% akiyo, 63.5% FourPeople - and the check used to
            // sit AFTER a 128-byte bs_v/bs_h stack zero-init and a
            // bounds-checked t8x8 load, both of which it then discarded.
            // Byte-identical: same predicate, same `continue`, simply reached
            // before the work it throws away.
            // PRECOMPUTED EDGE MASK. The stored strengths are u8, so "is this
            // edge group all zero" is ONE u32 compare on the bytes - against a
            // 4-element i32 `.all()` scan over a widened copy. Computing all
            // eight here, once, serves BOTH the luma loops and the chroma loops
            // (which read the very same `bs_v[cxe/2]` / `bs_h[cye/2]` entries
            // and were re-testing them). Census FILTROW: 8 luma + 4 chroma
            // tests per macroblock, of which only 32.6-66.5% ever filter.
            let pre_bs = bs_row.map(|r| &r[mb_x]);
            // The all-zero macroblock is the DOMINANT class (63.5-88.9% on LIGHT
            // content), and two 16-byte compares settle it. Deciding it from the
            // eight per-group compares below instead would make the common case
            // pay for the mask it is about to throw away.
            if let Some(m) = pre_bs {
                if m.v == [[0u8; 4]; 4] && m.h == [[0u8; 4]; 4] {
                    if fs {
                        filtstat::bump(&filtstat::FR_MB_ZERO, 1);
                    }
                    continue;
                }
            }
            // NO PRECOMPUTED EDGE MASK any more (WIN, callgrind). Eight
            // `[bool; 4]` entries were built here per macroblock - eight
            // compares, eight setne, packed and stored to the stack, ~45
            // instructions - and every edge group then re-read its byte with a
            // memory compare, immediately before loading the very same four
            // strength bytes. Each group now tests the u32 it loads, which is
            // the same predicate (`u32::from_ne_bytes(b) != 0`) on the same
            // bytes, one register test, and nothing per macroblock. (Earlier
            // note, still true: packing the mask into bitmasks measured worse.)
            if fs {
                filtstat::bump(&filtstat::FR_MB, 1);
            }
            // H-33: the tile arm now carries the two-list B rule (`bs1_tile`), so
            // real-world B frames no longer fall back to the strided per-edge path.
            let use_tile = !precomputed && deblock_tile();
            let have_bs = precomputed || use_tile;

            // KIND-AWARE FAST PATH. When the producer has classified this
            // macroblock, its strengths follow from syntax and the 24-block
            // neighbourhood gather is not needed at all: Intra reads NOTHING, Skip
            // reads 9 blocks, InterUniform reads 16 nnz bytes. `Inter` and UNSET
            // fall through to the blind path below, so an unclassified macroblock
            // costs speed and never correctness.
            //
            // The gather is skipped by CONSTRUCTION here rather than by an early-out
            // inside it — building the 5x5 `Tile` at all is an 800-byte
            // default-initialisation before 24 of its 25 entries are overwritten.
            // Read HERE, not at the top of the body: the all-zero early-out
            // above discards it, and it is a bounds-checked grid load per MB.
            let mb_t8 = t8_row.is_some_and(|r| r[mb_x]);
            let mut bs_v = [[0i32; 4]; 4];
            let mut bs_h = [[0i32; 4]; 4];
            // OUTLINED: the decoder never takes this path (see `derive_mb_general`).
            let flat_inter = if precomputed {
                false // the stored zeros already encode it
            } else {
                derive_mb_general(
                    info,
                    mb_x,
                    mb_y,
                    mb_w,
                    mb_t8,
                    use_tile,
                    kind_off,
                    two_pass,
                    verify_kinds,
                    packs.as_ref(),
                    &mut bs_v,
                    &mut bs_h,
                )
            };
            drop(_dg);
            // PER-MACROBLOCK QP AND INTERNAL THRESHOLDS. Every INTERNAL edge
            // group averages to this macroblock's own QP, so alpha/beta/tc0 are
            // identical across all six of them (three vertical + three
            // horizontal) - yet `thresholds()` (two clamps + three table loads)
            // was called per FILTERING edge: census FILTROW thresh == exactly
            // luma_filtered + chroma_filtered. Derived ONCE per macroblock here.
            //
            // EAGERLY, not behind an `Option` memo (WIN, callgrind). The memo
            // was lazy in the source only: LLVM hoisted both clamps and the
            // lane-row address to the top of the macroblock anyway, so every
            // internal edge paid the memo's discriminant test, two reloads and a
            // jump for a derivation that had already happened. Every macroblock
            // that reaches this point has a non-zero group (the all-zero test
            // above), and the internal groups are the common ones.
            let qp_cur = qp_row[mb_x] as i32;
            // Neighbour QPs are only read on a MACROBLOCK edge, and both the
            // luma and the chroma loops want the same two values - previously
            // each re-entered the `qpy` closure (five inlined bounds checks).
            let mut qp_left: Option<i32> = None;
            let mut qp_up: Option<i32> = None;
            let int_y = thresholds_lanes(qp_cur, offset_a, offset_b, &TC_LUMA_LANES);
            // ---- luma vertical edges (block columns 0..4) ----
            for be in 0..4usize {
                if be == 0 && mb_x == 0 {
                    continue;
                }
                if flat_inter && be != 0 {
                    continue; // internal bs all 0 (flat inter MB)
                }
                // 8x8-transform MBs: internal 4x4 edges (be 1, 3) are not
                // filtered -- and on the PRECOMPUTED path every producer of
                // stored strengths already encodes that by leaving those groups
                // at zero, so the zero-group test below has already skipped them. `!PRE`
                // folds this test, its edge-index compares AND the per-macroblock
                // t8x8 grid read that feeds it out of the decoder entirely.
                if !PRE && mb_t8 && (be == 1 || be == 3) {
                    if fs {
                        filtstat::bump(&filtstat::FR_T8SKIP, 1);
                    }
                    continue;
                }
                let mb_edge = be == 0;
                if fs {
                    filtstat::bump(&filtstat::FR_LUMA_TESTED, 1);
                }
                // MASK FIRST. On the precomputed path the all-zero decision was
                // already made up front (one u32 compare per edge group), so a
                // zero group costs one bool here and never widens.
                //
                // AND IT STAYS u8. `bs4` never reaches a kernel: it feeds an
                // equality test against [4; 4] and a three-entry tc0 lookup, both
                // happy at byte width. Widening the four stored bytes to i32 on
                // every filtering edge group -- eight groups per macroblock --
                // was the mirror of the intermediate the derivation side already
                // shed. The i32 arms below are dead in the decoder's PRE
                // instantiation, so their narrowing costs it nothing.
                let bs4: [u8; 4] = if let Some(m) = pre_bs {
                    let b = m.v[be];
                    if u32::from_ne_bytes(b) == 0 {
                        continue;
                    }
                    b
                } else if have_bs {
                    let b = bs_v[be];
                    if b == [0i32; 4] {
                        continue;
                    }
                    b.map(|x| x as u8)
                } else {
                    let abx = mb_x * 4 + be;
                    let mut b = [0i32; 4];
                    for (seg, t) in b.iter_mut().enumerate() {
                        let aby = mb_y * 4 + seg;
                        *t = info.bs(info.at(abx - 1, aby), info.at(abx, aby), mb_edge);
                    }
                    if b == [0i32; 4] {
                        continue;
                    }
                    b.map(|x| x as u8)
                };
                if fs {
                    filtstat::bump(&filtstat::FR_LUMA_FILTERED, 1);
                }
                // Thresholds AFTER the all-zero early-out: on real content most
                // edges filter nothing, and computing α/β/tc0 (two clamps plus
                // three table loads, and a neighbour QP read on MB edges) for an
                // edge we are about to skip is pure waste.
                let (alpha_y, beta_y, tcl) = if mb_edge {
                    let ql = *qp_left.get_or_insert_with(|| {
                        // `mb_x > 0` here, not just at the `continue` guard
                        // above: the closure hides that fact from LLVM and it
                        // emitted a bounds check for `mb_x - 1`.
                        if mb_x > 0 {
                            qp_row[mb_x - 1] as i32
                        } else {
                            qp_cur
                        }
                    });
                    let qpav = (Ex(ql) + qp_cur + 1).0 >> 1; // QPs, below 2^7
                    thresholds_lanes(qpav, offset_a, offset_b, &TC_LUMA_LANES)
                } else {
                    int_y
                };
                let x = (Ix(mb_x) * 16 + Ix(be) * 4).0;
                // Vertical edge via openh264's transpose → V-filter → transpose-back
                // (the `DeblockLumaLt4H` wrapper). tc per 4-row segment (−1 = skip).
                #[cfg(accel)]
                {
                    let base = (Ix(mb_y) * 16 * cw + (Ix(x) - 4)).0; // p3 column, top row
                    if bs4 == [4u8; 4] {
                        rusty_h264_accel::deblock_luma_eq4_h(&mut y[base..], cw, alpha_y, beta_y);
                    } else {
                        let tc: [i8; 4] = bs4.map(|b| tcl[(b & 7) as usize]);
                        rusty_h264_accel::deblock_luma_lt4_h(
                            &mut y[base..],
                            cw,
                            alpha_y,
                            beta_y,
                            &tc,
                        );
                    }
                }
                #[cfg(not(accel))]
                for (seg, &bs) in bs4.iter().enumerate() {
                    if bs == 0 {
                        continue;
                    }
                    let bs = bs as i32;
                    let tc0 = if (1..4).contains(&bs) { tcl[bs as usize] as i32 } else { 0 };
                    for row in 0..4 {
                        let yy = mb_y * 16 + seg * 4 + row;
                        // Vertical edge → the line is CONTIGUOUS: the window
                        // variant folds the per-sample bounds checks. `x >= 4`
                        // here (the `be == 0 && mb_x == 0` edge is skipped
                        // above), so `base - 4` cannot underflow.
                        filter_luma_line_contig(y, yy * cw + x, bs, alpha_y, beta_y, tc0);
                    }
                }
            }
            // ---- luma horizontal edges (block rows 0..4) ----
            for be in 0..4usize {
                if be == 0 && mb_y == 0 {
                    continue;
                }
                if flat_inter && be != 0 {
                    continue; // internal bs all 0 (flat inter MB)
                }
                // Same as the vertical twin above: redundant once every producer
                // encodes it in the stored zeros.
                if !PRE && mb_t8 && (be == 1 || be == 3) {
                    if fs {
                        filtstat::bump(&filtstat::FR_T8SKIP, 1);
                    }
                    continue;
                }
                let mb_edge = be == 0;
                if fs {
                    filtstat::bump(&filtstat::FR_LUMA_TESTED, 1);
                }
                // MASK FIRST. On the precomputed path the all-zero decision was
                // already made up front (one u32 compare per edge group), so a
                // zero group costs one bool here and never widens.
                let bs4: [u8; 4] = if let Some(m) = pre_bs {
                    let b = m.h[be];
                    if u32::from_ne_bytes(b) == 0 {
                        continue;
                    }
                    b
                } else if have_bs {
                    let b = bs_h[be];
                    if b == [0i32; 4] {
                        continue;
                    }
                    b.map(|x| x as u8)
                } else {
                    let aby = mb_y * 4 + be;
                    let mut b = [0i32; 4];
                    for (seg, t) in b.iter_mut().enumerate() {
                        let abx = mb_x * 4 + seg;
                        *t = info.bs(info.at(abx, aby - 1), info.at(abx, aby), mb_edge);
                    }
                    if b == [0i32; 4] {
                        continue;
                    }
                    b.map(|x| x as u8)
                };
                if fs {
                    filtstat::bump(&filtstat::FR_LUMA_FILTERED, 1);
                }
                // Thresholds after the early-out — see the vertical-edge note.
                let (alpha_y, beta_y, tcl) = if mb_edge {
                    let qu =
                        *qp_up.get_or_insert_with(|| qp_up_row.map_or(qp_cur, |r| r[mb_x] as i32));
                    let qpav = (Ex(qu) + qp_cur + 1).0 >> 1;
                    thresholds_lanes(qpav, offset_a, offset_b, &TC_LUMA_LANES)
                } else {
                    int_y
                };
                let yy = (Ix(mb_y) * 16 + Ix(be) * 4).0;
                // openh264's DeblockLumaLt4V/Eq4V filter the whole 16-column horizontal
                // edge at once (p/q vertical; plane 16-aligned via AlignedBytes).
                // bit-identical spec filter; tc per 4-column segment (−1 = skip).
                #[cfg(accel)]
                {
                    let base = ((Ix(yy) - 4) * cw + Ix(mb_x) * 16).0; // p3 row (4 rows above q0)
                    if bs4 == [4u8; 4] {
                        rusty_h264_accel::deblock_luma_eq4_v(&mut y[base..], cw, alpha_y, beta_y);
                    } else {
                        let tc: [i8; 4] = bs4.map(|b| tcl[(b & 7) as usize]);
                        rusty_h264_accel::deblock_luma_lt4_v(
                            &mut y[base..],
                            cw,
                            alpha_y,
                            beta_y,
                            &tc,
                        );
                    }
                }
                #[cfg(not(accel))]
                for (seg, &bs) in bs4.iter().enumerate() {
                    if bs == 0 {
                        continue;
                    }
                    let bs = bs as i32;
                    let tc0 = if (1..4).contains(&bs) { tcl[bs as usize] as i32 } else { 0 };
                    for col in 0..4 {
                        let x = mb_x * 16 + seg * 4 + col;
                        let line = Line {
                            base: yy * cw + x,
                            step: cw as isize,
                        };
                        filter_luma_line(y, &line, bs, alpha_y, beta_y, tc0);
                    }
                }
            }
            // ---- chroma edges (8×8): bS taken from the co-located luma edge ----
            // The chroma `tc` is the spec `tc0+1` (no ap/aq adjustment); bS varies per
            // 2-chroma-sample segment (= one co-located luma 4×4 block).
            #[cfg(accel)]
            {
                // Chroma thresholds are derived per edge, AFTER that edge is known
                // to filter. Deriving all three sets up front cost three
                // `chroma_qp` lookups and three table lookups on every macroblock,
                // including the majority whose chroma edges are all bS 0.
                // `cur` is the macroblock's own chroma QP - a clamp plus a
                // `chroma_qp` table lookup that was redone on EVERY chroma edge.
                // NOT MADE LAZY, measured. `qpc` is a clamp plus a chroma-QP
                // table lookup run on every macroblock past the all-zero test,
                // including those whose chroma edge groups (0 and 2 only) are all
                // zero while an internal luma 4x4 edge is not -- so deferring it
                // behind an `Option` memo, the way the thresholds below are
                // deferred, looked free. It measured filter_frame_rows_pre 1,328
                // -> 1,381, binary +36, and spills 142 -> 147: the memo has to
                // stay live across the whole chroma block, and two ops are
                // cheaper than remembering whether you did them.
                let qpc_cur = qpc(qp_cur);
                // Internal chroma thresholds: eager, like `int_y` above.
                let int_c = thresholds_lanes(qpc_cur, offset_a, offset_b, &TC_CHROMA_LANES);
                // vertical chroma edges → DeblockChromaLt4H/Eq4H (Cb+Cr together).
                // CARRY THE EDGE INDEX, don't recompute `cxe / 2`. The divisor
                // is a loop constant and the result is always 0 or 2, yet LLVM
                // still emitted a bounds check for `m.v[ce & 3]`. A literal
                // index folds it away.
                // `ce` is 0 or 2 by construction, but LLVM would not const-fold
                // it out of the two-element loop and kept a bounds check on every
                // `[ce]`. `& 3` states the range it could not infer; the values
                // are unchanged.
                for (cxe, ce) in [(0usize, 0usize), (4usize, 2usize)] {
                    if cxe == 0 && mb_x == 0 {
                        continue;
                    }
                    if flat_inter && cxe != 0 {
                        continue; // internal bs all 0 (flat inter MB)
                    }
                    let mb_edge = cxe == 0;
                    let x = mb_x * 8 + cxe;
                    if fs {
                        filtstat::bump(&filtstat::FR_CHROMA_TESTED, 1);
                    }
                    // MASK FIRST - and note the chroma edge groups are the SAME
                    // stored entries the luma loops just tested (co-located luma
                    // edges 0 and 2), so this reuses that decision instead of
                    // re-scanning them. Census FILTROW: 4 chroma tests per MB.
                    let bs4: [u8; 4] = if let Some(m) = pre_bs {
                        let b = m.v[ce & 3];
                        if u32::from_ne_bytes(b) == 0 {
                            continue;
                        }
                        b
                    } else if have_bs {
                        let b = bs_v[ce & 3]; // co-located luma edge, already derived
                        if b == [0i32; 4] {
                            continue;
                        }
                        b.map(|x| x as u8)
                    } else {
                        let abx = mb_x * 4 + ce;
                        let mut b = [0i32; 4];
                        for (seg, t) in b.iter_mut().enumerate() {
                            let aby = mb_y * 4 + seg;
                            *t = info.bs(info.at(abx - 1, aby), info.at(abx, aby), mb_edge);
                        }
                        if b == [0i32; 4] {
                            continue;
                        }
                        b.map(|x| x as u8)
                    };
                    if fs {
                        filtstat::bump(&filtstat::FR_CHROMA_FILTERED, 1);
                    }
                    // MB edge: average with the LEFT neighbour's chroma QP,
                    // taken from the same cached luma QP the luma loop resolved.
                    let (alpha_c, beta_c, tcc) = if mb_edge {
                        let ql = *qp_left.get_or_insert_with(|| {
                            // `mb_x > 0` here, not just at the `continue` guard
                            // above: the closure hides that fact from LLVM and it
                            // emitted a bounds check for `mb_x - 1`.
                            if mb_x > 0 {
                                qp_row[mb_x - 1] as i32
                            } else {
                                qp_cur
                            }
                        });
                        thresholds_lanes((qpc(ql) + qpc_cur + 1) >> 1, offset_a, offset_b, &TC_CHROMA_LANES)
                    } else {
                        int_c
                    };
                    let base = ((Ix(mb_y) * 8) * ccw + (Ix(x) - 2)).0; // p1 (2 cols left of q0)
                    if bs4 == [4u8; 4] {
                        rusty_h264_accel::deblock_chroma_eq4_h(
                            &mut u[base..],
                            &mut v[base..],
                            ccw,
                            alpha_c,
                            beta_c,
                        );
                    } else {
                        let tc: [i8; 4] = bs4.map(|b| tcc[(b & 7) as usize]);
                        rusty_h264_accel::deblock_chroma_lt4_h(
                            &mut u[base..],
                            &mut v[base..],
                            ccw,
                            alpha_c,
                            beta_c,
                            &tc,
                        );
                    }
                }
                // horizontal chroma edges → DeblockChromaLt4V/Eq4V.
                for (cye, ce) in [(0usize, 0usize), (4usize, 2usize)] {
                    if cye == 0 && mb_y == 0 {
                        continue;
                    }
                    if flat_inter && cye != 0 {
                        continue; // internal bs all 0 (flat inter MB)
                    }
                    let mb_edge = cye == 0;
                    let yy = (Ix(mb_y) * 8 + cye).0;
                    if fs {
                        filtstat::bump(&filtstat::FR_CHROMA_TESTED, 1);
                    }
                    // MASK FIRST - and note the chroma edge groups are the SAME
                    // stored entries the luma loops just tested (co-located luma
                    // edges 0 and 2), so this reuses that decision instead of
                    // re-scanning them. Census FILTROW: 4 chroma tests per MB.
                    let bs4: [u8; 4] = if let Some(m) = pre_bs {
                        let b = m.h[ce & 3];
                        if u32::from_ne_bytes(b) == 0 {
                            continue;
                        }
                        b
                    } else if have_bs {
                        let b = bs_h[ce & 3]; // co-located luma edge, already derived
                        if b == [0i32; 4] {
                            continue;
                        }
                        b.map(|x| x as u8)
                    } else {
                        let aby = mb_y * 4 + ce;
                        let mut b = [0i32; 4];
                        for (seg, t) in b.iter_mut().enumerate() {
                            let abx = mb_x * 4 + seg;
                            *t = info.bs(info.at(abx, aby - 1), info.at(abx, aby), mb_edge);
                        }
                        if b == [0i32; 4] {
                            continue;
                        }
                        b.map(|x| x as u8)
                    };
                    if fs {
                        filtstat::bump(&filtstat::FR_CHROMA_FILTERED, 1);
                    }
                    let (alpha_c, beta_c, tcc) = if mb_edge {
                        let qu = *qp_up
                            .get_or_insert_with(|| qp_up_row.map_or(qp_cur, |r| r[mb_x] as i32));
                        thresholds_lanes((qpc(qu) + qpc_cur + 1) >> 1, offset_a, offset_b, &TC_CHROMA_LANES)
                    } else {
                        int_c
                    };
                    let base = ((Ix(yy) - 2) * ccw + Ix(mb_x) * 8).0; // p1 (2 rows above q0)
                    if bs4 == [4u8; 4] {
                        rusty_h264_accel::deblock_chroma_eq4_v(
                            &mut u[base..],
                            &mut v[base..],
                            ccw,
                            alpha_c,
                            beta_c,
                        );
                    } else {
                        let tc: [i8; 4] = bs4.map(|b| tcc[(b & 7) as usize]);
                        rusty_h264_accel::deblock_chroma_lt4_v(
                            &mut u[base..],
                            &mut v[base..],
                            ccw,
                            alpha_c,
                            beta_c,
                            &tc,
                        );
                    }
                }
            }
            #[cfg(not(accel))]
            {
                // Chroma edge thresholds use the average of the two MBs' QPc.
                let cur_qpc = qpc(qp_cur);
                let (alpha_cv, beta_cv, tc0cv) = if mb_x > 0 {
                    let ql = qp_row[mb_x - 1] as i32;
                    thresholds((qpc(ql) + cur_qpc + 1) >> 1, offset_a, offset_b)
                } else {
                    (0, 0, [0; 3]) // unused (cxe==0 skipped at frame edge)
                };
                let (alpha_ch, beta_ch, tc0ch) = if mb_y > 0 {
                    let qu = qp_up_row.map_or(qp_cur, |r| r[mb_x] as i32);
                    thresholds((qpc(qu) + cur_qpc + 1) >> 1, offset_a, offset_b)
                } else {
                    (0, 0, [0; 3])
                };
                let (alpha_ci, beta_ci, tc0ci) = thresholds(cur_qpc, offset_a, offset_b);
                let tc0_of = |arr: [i32; 3], bs: i32| {
                    if (1..4).contains(&bs) {
                        arr[bs as usize - 1]
                    } else {
                        0
                    }
                };
                // bS from the co-located luma edge — the STORED strengths when
                // available, exactly like the accel arm and the luma loops above.
                // This is not just the shared-derivation saving: on the precomputed
                // path the caller's view may carry NO syntax grids at all (the E2
                // worker's `PixelCtx::filter_row` passes `inter: &[]`), so live
                // derivation here is an out-of-bounds panic, not a slow path.
                let chroma_bs = |stored: &[[i32; 4]; 4],
                                 edge: usize,
                                 vertical: bool,
                                 mb_edge: bool|
                 -> [i32; 4] {
                    // PRECOMPUTED strengths first — exactly like the luma loops and
                    // the accel arm above. On this path `bs_v`/`bs_h` are never
                    // populated (derivation is skipped by construction), so the
                    // `have_bs` fallback below would read their zero-init and skip
                    // every chroma edge: scalar builds decoded packed-bS streams
                    // with chroma deblock silently OFF (the shipped-0.11.0 scalar
                    // chroma divergence, and the previously filed "Main-profile
                    // chroma-deblock divergence" — the decoder-exoneration arm of
                    // that hunt was an accel build and never executed this closure).
                    if let Some(m) = pre_bs {
                        return (if vertical {
                            m.v[edge / 2]
                        } else {
                            m.h[edge / 2]
                        })
                        .map(|b| b as i32);
                    }
                    if have_bs {
                        return stored[edge / 2]; // co-located luma edge, already derived
                    }
                    let mut bs4 = [0i32; 4];
                    for (seg, b) in bs4.iter_mut().enumerate() {
                        let (abx, aby) = if vertical {
                            (mb_x * 4 + edge / 2, mb_y * 4 + seg)
                        } else {
                            (mb_x * 4 + seg, mb_y * 4 + edge / 2)
                        };
                        let (p, q) = if vertical {
                            (info.at(abx - 1, aby), info.at(abx, aby))
                        } else {
                            (info.at(abx, aby - 1), info.at(abx, aby))
                        };
                        *b = info.bs(p, q, mb_edge);
                    }
                    bs4
                };
                for plane in [&mut *u, &mut *v] {
                    for cxe in [0usize, 4] {
                        if cxe == 0 && mb_x == 0 {
                            continue;
                        }
                        if flat_inter && cxe != 0 {
                            continue;
                        }
                        let mb_edge = cxe == 0;
                        // MB-left edge uses the cross-MB chroma avg; internal uses the MB's own.
                        let (alpha_c, beta_c, tc0c) = if mb_edge {
                            (alpha_cv, beta_cv, tc0cv)
                        } else {
                            (alpha_ci, beta_ci, tc0ci)
                        };
                        let bs4 = chroma_bs(&bs_v, cxe, true, mb_edge);
                        let x = mb_x * 8 + cxe;
                        for row in 0..8 {
                            // Segment = the co-located luma block row (2 chroma rows each).
                            let bs = bs4[(row * 2) / 4];
                            if bs == 0 {
                                continue;
                            }
                            let yy = mb_y * 8 + row;
                            // Vertical edge → contiguous window (x >= 2: the
                            // left-border MB edge is skipped above).
                            filter_chroma_line_contig(
                                plane,
                                yy * ccw + x,
                                bs,
                                alpha_c,
                                beta_c,
                                tc0_of(tc0c, bs),
                            );
                        }
                    }
                    for cye in [0usize, 4] {
                        if cye == 0 && mb_y == 0 {
                            continue;
                        }
                        if flat_inter && cye != 0 {
                            continue;
                        }
                        let mb_edge = cye == 0;
                        let (alpha_c, beta_c, tc0c) = if mb_edge {
                            (alpha_ch, beta_ch, tc0ch)
                        } else {
                            (alpha_ci, beta_ci, tc0ci)
                        };
                        let bs4 = chroma_bs(&bs_h, cye, false, mb_edge);
                        let yy = mb_y * 8 + cye;
                        for col in 0..8 {
                            // Segment = the co-located luma block column.
                            let bs = bs4[(col * 2) / 4];
                            if bs == 0 {
                                continue;
                            }
                            let line = Line {
                                base: yy * ccw + (mb_x * 8 + col),
                                step: ccw as isize,
                            };
                            filter_chroma_line(plane, &line, bs, alpha_c, beta_c, tc0_of(tc0c, bs));
                        }
                    }
                }
            }
        }
    }
    if let Some(buf) = packs {
        PACK_SCRATCH.set(buf);
    }
}

// ===========================================================================
// Single edges, for callers that walk the picture themselves
// ===========================================================================
//
// `filter_frame_rows` filters whole frames of frame macroblocks. The decoder's
// interlaced path decides each edge (and its line distance) on its own, and asks
// for one edge at a time through these.

/// Which way an edge runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EdgeDir {
    /// A vertical edge: samples are filtered along the rows.
    Vertical,
    /// A horizontal edge: samples are filtered along the columns.
    Horizontal,
}

/// `alpha`, `beta` and the `tc0` values of strengths 1 to 3 (Tables 8-16, 8-17),
/// for 8-bit samples.
pub fn edge_thresholds(qp: i32, offset_a: i32, offset_b: i32) -> (i32, i32, [i32; 3]) {
    let ia = qp.saturating_add(offset_a).clamp(0, 51) as usize;
    let ib = qp.saturating_add(offset_b).clamp(0, 51) as usize;
    (ALPHA[ia], BETA[ib], TC0[ia])
}

/// Filters one line of luma samples across an edge. `q0` is the first sample
/// after the edge, `step` the distance between samples along the line.
#[allow(clippy::too_many_arguments)]
pub fn filter_luma_line_at(
    plane: &mut [u8],
    q0: usize,
    step: usize,
    bs: u8,
    qp: i32,
    offset_a: i32,
    offset_b: i32,
) {
    let ia = qp.saturating_add(offset_a).clamp(0, 51) as usize;
    let ib = qp.saturating_add(offset_b).clamp(0, 51) as usize;
    let (alpha, beta) = (ALPHA[ia], BETA[ib]);
    if bs == 0 || alpha == 0 || beta == 0 || q0 < 4 * step {
        return;
    }
    let Some(line) = plane.get_mut(q0 - 4 * step..q0 + 3 * step + 1) else {
        return;
    };
    let at = |i: usize| line[i * step] as i32;
    let (p3, p2, p1, p0) = (at(0), at(1), at(2), at(3));
    let (a0, a1, a2, a3) = (at(4), at(5), at(6), at(7));
    if (p0 - a0).abs() >= alpha || (p1 - p0).abs() >= beta || (a1 - a0).abs() >= beta {
        return;
    }
    let mut set = |i: usize, v: i32| line[i * step] = v.clamp(0, 255) as u8;
    let (ap, aq) = ((p2 - p0).abs() < beta, (a2 - a0).abs() < beta);
    if bs < 4 {
        let tc0 = TC0[ia][bs as usize - 1];
        let tc = tc0 + ap as i32 + aq as i32;
        let d = (((a0 - p0) * 4 + (p1 - a1) + 4) >> 3).clamp(-tc, tc);
        set(3, p0 + d);
        set(4, a0 - d);
        let mid = (p0 + a0 + 1) >> 1;
        if ap {
            set(2, p1 + ((p2 + mid - 2 * p1) >> 1).clamp(-tc0, tc0));
        }
        if aq {
            set(5, a1 + ((a2 + mid - 2 * a1) >> 1).clamp(-tc0, tc0));
        }
        return;
    }
    let close = (p0 - a0).abs() < (alpha >> 2) + 2;
    if close && ap {
        set(3, (p2 + 2 * p1 + 2 * p0 + 2 * a0 + a1 + 4) >> 3);
        set(2, (p2 + p1 + p0 + a0 + 2) >> 2);
        set(1, (2 * p3 + 3 * p2 + p1 + p0 + a0 + 4) >> 3);
    } else {
        set(3, (2 * p1 + p0 + a1 + 2) >> 2);
    }
    if close && aq {
        set(4, (p1 + 2 * p0 + 2 * a0 + 2 * a1 + a2 + 4) >> 3);
        set(5, (p0 + a0 + a1 + a2 + 2) >> 2);
        set(6, (2 * a3 + 3 * a2 + a1 + a0 + p0 + 4) >> 3);
    } else {
        set(4, (2 * a1 + a0 + p1 + 2) >> 2);
    }
}

/// [`filter_luma_line_at`] for one chroma plane.
#[allow(clippy::too_many_arguments)]
pub fn filter_chroma_line_at(
    plane: &mut [u8],
    q0: usize,
    step: usize,
    bs: u8,
    qp: i32,
    offset_a: i32,
    offset_b: i32,
) {
    let ia = qp.saturating_add(offset_a).clamp(0, 51) as usize;
    let ib = qp.saturating_add(offset_b).clamp(0, 51) as usize;
    let (alpha, beta) = (ALPHA[ia], BETA[ib]);
    if bs == 0 || alpha == 0 || beta == 0 || q0 < 2 * step {
        return;
    }
    let Some(line) = plane.get_mut(q0 - 2 * step..q0 + step + 1) else {
        return;
    };
    let at = |i: usize| line[i * step] as i32;
    let (p1, p0, a0, a1) = (at(0), at(1), at(2), at(3));
    if (p0 - a0).abs() >= alpha || (p1 - p0).abs() >= beta || (a1 - a0).abs() >= beta {
        return;
    }
    let (p, q) = if bs < 4 {
        let tc = TC0[ia][bs as usize - 1] + 1;
        let d = (((a0 - p0) * 4 + (p1 - a1) + 4) >> 3).clamp(-tc, tc);
        (p0 + d, a0 - d)
    } else {
        ((2 * p1 + p0 + a1 + 2) >> 2, (2 * a1 + a0 + p1 + 2) >> 2)
    };
    line[step] = p.clamp(0, 255) as u8;
    line[2 * step] = q.clamp(0, 255) as u8;
}

/// Filters one 16-sample luma edge. `q0` is the first sample after the edge,
/// `stride` the distance between rows, `bs` the strength of each 4-sample piece
/// and `qp` the average QP of the two sides. Strength 4 applies to the whole edge.
#[allow(clippy::too_many_arguments)]
pub fn filter_luma_edge(
    plane: &mut [u8],
    q0: usize,
    stride: usize,
    dir: EdgeDir,
    bs: [u8; 4],
    qp: i32,
    offset_a: i32,
    offset_b: i32,
) {
    let (across, along) = match dir {
        EdgeDir::Vertical => (1, stride),
        EdgeDir::Horizontal => (stride, 1),
    };
    #[cfg(accel)]
    {
        use rusty_h264_accel as k;
        let ia = qp.saturating_add(offset_a).clamp(0, 51) as usize;
        let (alpha, tcl) = (ALPHA[ia], &TC_LUMA_LANES[ia]);
        let beta = BETA[qp.saturating_add(offset_b).clamp(0, 51) as usize];
        if alpha == 0 || beta == 0 || q0 < 4 * across {
            return;
        }
        let p = &mut plane[q0 - 4 * across..];
        let tc = bs.map(|b| tcl[(b & 7) as usize]);
        match (dir, bs[0] == 4) {
            (EdgeDir::Vertical, false) => k::deblock_luma_lt4_h(p, stride, alpha, beta, &tc),
            (EdgeDir::Vertical, true) => k::deblock_luma_eq4_h(p, stride, alpha, beta),
            (EdgeDir::Horizontal, false) => k::deblock_luma_lt4_v(p, stride, alpha, beta, &tc),
            (EdgeDir::Horizontal, true) => k::deblock_luma_eq4_v(p, stride, alpha, beta),
        }
    }
    #[cfg(not(accel))]
    for i in 0..16 {
        filter_luma_line_at(plane, q0 + i * along, across, bs[i >> 2], qp, offset_a, offset_b);
    }
    let _ = along;
}

/// [`filter_luma_edge`] for the 8-sample chroma edge, both planes. `qp` holds the
/// average chroma QP of Cb and of Cr.
#[allow(clippy::too_many_arguments)]
pub fn filter_chroma_edge(
    cb: &mut [u8],
    cr: &mut [u8],
    q0: usize,
    stride: usize,
    dir: EdgeDir,
    bs: [u8; 4],
    qp: [i32; 2],
    offset_a: i32,
    offset_b: i32,
) {
    let (across, along) = match dir {
        EdgeDir::Vertical => (1, stride),
        EdgeDir::Horizontal => (stride, 1),
    };
    #[cfg(accel)]
    if qp[0] == qp[1] {
        use rusty_h264_accel as k;
        let ia = qp[0].saturating_add(offset_a).clamp(0, 51) as usize;
        let (alpha, tcl) = (ALPHA[ia], &TC_CHROMA_LANES[ia]);
        let beta = BETA[qp[0].saturating_add(offset_b).clamp(0, 51) as usize];
        if alpha == 0 || beta == 0 || q0 < 2 * across {
            return;
        }
        let (u, v) = (&mut cb[q0 - 2 * across..], &mut cr[q0 - 2 * across..]);
        let tc = bs.map(|b| tcl[(b & 7) as usize]);
        match (dir, bs[0] == 4) {
            (EdgeDir::Vertical, false) => k::deblock_chroma_lt4_h(u, v, stride, alpha, beta, &tc),
            (EdgeDir::Vertical, true) => k::deblock_chroma_eq4_h(u, v, stride, alpha, beta),
            (EdgeDir::Horizontal, false) => k::deblock_chroma_lt4_v(u, v, stride, alpha, beta, &tc),
            (EdgeDir::Horizontal, true) => k::deblock_chroma_eq4_v(u, v, stride, alpha, beta),
        }
        return;
    }
    for (plane, qp) in [(cb, qp[0]), (cr, qp[1])] {
        for i in 0..8 {
            let at = q0 + i * along;
            filter_chroma_line_at(plane, at, across, bs[i >> 1], qp, offset_a, offset_b);
        }
    }
}

#[cfg(test)]
mod single_edge_tests {
    use super::*;

    /// The kernels against the line filters, every strength and direction.
    #[test]
    fn edges_match_the_line_filters() {
        const S: usize = 48;
        let mut seed = 7u32;
        let mut next = |n: u32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) % n
        };
        for round in 0..4000 {
            let spread = 1 + round % 40;
            let base: Vec<u8> = (0..S * S).map(|_| (100 + next(spread)) as u8).collect();
            let dir = [EdgeDir::Vertical, EdgeDir::Horizontal][round as usize % 2];
            let bs = match next(4) {
                0 => [4; 4],
                _ => core::array::from_fn(|_| next(4) as u8),
            };
            let (qp, oa, ob) = (next(52) as i32, next(13) as i32 - 6, next(13) as i32 - 6);
            let q0 = 16 * S + 16;
            let (across, along) = match dir {
                EdgeDir::Vertical => (1, S),
                EdgeDir::Horizontal => (S, 1),
            };
            let (mut a, mut b) = (base.clone(), base.clone());
            filter_luma_edge(&mut a, q0, S, dir, bs, qp, oa, ob);
            for i in 0..16 {
                filter_luma_line_at(&mut b, q0 + i * along, across, bs[i >> 2], qp, oa, ob);
            }
            assert!(a == b, "luma {dir:?} {bs:?} qp {qp}");
            let (mut u, mut v) = (base.clone(), base.clone());
            filter_chroma_edge(&mut u, &mut v, q0, S, dir, bs, [qp; 2], oa, ob);
            let mut b = base;
            for i in 0..8 {
                filter_chroma_line_at(&mut b, q0 + i * along, across, bs[i >> 1], qp, oa, ob);
            }
            assert!(u == b && v == b, "chroma {dir:?} {bs:?} qp {qp}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contiguous-window vertical-edge filters must be BIT-IDENTICAL to
    /// the strided originals (which remain the horizontal-path production
    /// code, so the oracle is live code, not a frozen copy). Randomized planes
    /// and parameters, both `bs < 4` and `bs == 4` arms, thresholds spanning
    /// pass/fail so the early-return path is covered too.
    #[cfg(not(accel))]
    #[test]
    #[cfg_attr(miri, ignore = "exhaustive arithmetic sweep: hours under Miri; runs natively on every CI arm")]
    fn contig_line_filters_match_strided() {
        let mut st = 0xfeed_f00du32;
        let mut rnd = || {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            st
        };
        for case in 0..4000 {
            let n = 64usize;
            let mut a: Vec<u8> = (0..n).map(|_| (rnd() & 0xff) as u8).collect();
            let mut b = a.clone();
            let base = 8 + (rnd() as usize) % 48; // window stays inside [4, 60)
            let bs = 1 + (rnd() % 4) as i32; // 1..=4
            let alpha = (rnd() % 60) as i32;
            let beta = (rnd() % 20) as i32;
            let tc0 = (rnd() % 12) as i32;
            filter_luma_line(&mut a, &Line { base, step: 1 }, bs, alpha, beta, tc0);
            filter_luma_line_contig(&mut b, base, bs, alpha, beta, tc0);
            assert_eq!(a, b, "luma case {case}");
            filter_chroma_line(&mut a, &Line { base, step: 1 }, bs, alpha, beta, tc0);
            filter_chroma_line_contig(&mut b, base, bs, alpha, beta, tc0);
            assert_eq!(a, b, "chroma case {case}");
        }
    }

    /// The two-list AVX2 masks kernel vs the scalar set-matching twin, over
    /// randomized two-list inputs. Unused slots deliberately carry GARBAGE
    /// motion: the scalar twin ignores it via slot compaction, and the kernel
    /// must neutralize it — equality here proves the neutralization.
    #[cfg(all(target_arch = "x86_64", feature = "asm"))]
    #[test]
    fn two_list_masks_match_scalar() {
        if !std::is_x86_feature_detected!("avx2") {
            return; // the kernel is AVX2 only
        }
        let mut seed = 0x2545_F491u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for _ in 0..50_000 {
            let mut p = MbPack::default();
            p.inter = true;
            for k in 0..16 {
                let r = rnd();
                p.ref_id[k] = match r & 3 {
                    0 => NO_REF,
                    1 => 10,
                    2 => 20,
                    _ => 30,
                };
                p.ref1[k] = match (r >> 2) & 3 {
                    0 => NO_REF,
                    1 => 10,
                    2 => 40,
                    _ => 20,
                };
                // Motion near the ±4 threshold; unused slots get garbage on purpose.
                p.mvx[k] = ((r >> 4) % 11) as i16 - 5;
                p.mvy[k] = ((r >> 8) % 11) as i16 - 5;
                p.mvx1[k] = ((r >> 12) % 11) as i16 - 5;
                p.mvy1[k] = ((r >> 16) % 11) as i16 - 5;
                if p.ref1[k] != NO_REF {
                    p.l1_used |= 1 << k;
                }
            }
            let scalar = bs_motion_masks_scalar(&p);
            let simd = rusty_h264_accel::bs_motion_masks_two_list(
                &p.mvx, &p.mvy, &p.ref_id, &p.mvx1, &p.mvy1, &p.ref1, NO_REF,
            )
            .expect("AVX2 present on the test box");
            assert_eq!(
                simd, scalar,
                "l1_used={:04x} ref0={:?} ref1={:?}",
                p.l1_used, p.ref_id, p.ref1
            );
        }
    }

    /// The two boundary-strength arms must be the same function. `bs_branchless`
    /// is the shipped path and `bs_branchy` the fallback/A-B arm, so any
    /// divergence would silently change the filtered reconstruction — and, since
    /// the reconstruction is the inter prediction reference, the bitstream.
    #[test]
    fn bs_arms_agree() {
        let (w4, h4) = (16usize, 16usize);
        let n = w4 * h4;
        // Deterministic pseudo-random block state covering every branch: intra vs
        // inter, coded vs uncoded, matching vs differing refs, near vs far motion.
        let mut st = 0x9e3779b9u32;
        let mut rnd = || {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            st
        };
        let mut inter = vec![false; n];
        let mut nnz = vec![0u8; n];
        let mut mv = vec![(0i16, 0i16); n];
        let mut ref_id = vec![0i8; n];
        // `mb_type` is a per-macroblock syntax element: every 4x4 block of a
        // macroblock is intra or inter together, and the tile derivation
        // asserts that (debug builds). Draw the flag once per MB.
        let (mbw, mbh) = (w4 / 4, n / (w4 * 4));
        let mb_inter: Vec<bool> = (0..mbw * mbh).map(|_| rnd() & 3 != 0).collect();
        let mb_of = |i: usize| (i / (w4 * 4)) * mbw + (i % w4) / 4;
        for i in 0..n {
            let r = rnd();
            inter[i] = mb_inter[mb_of(i)];
            nnz[i] = if r & 0x30 != 0 {
                (r >> 8 & 15) as u8
            } else {
                0
            };
            // Span the |Δ| >= 4 boundary in both components.
            mv[i] = (((r >> 12) & 15) as i16 - 8, ((r >> 16) & 15) as i16 - 8);
            ref_id[i] = if inter[i] {
                ((r >> 20) & 3) as i8
            } else {
                NO_REF_I8
            };
        }
        let info = BlockInfo {
            inter: &inter,
            nnz: &nnz,
            mv: &mv,
            ref_id: &ref_id,
            mv1: &[],
            ref_id1: &[],
            w4,
            t8x8: &[],
            poc0: &[],
            poc1: &[],
            bs: &[],
            kind: &[],
        };
        let mut checked = 0;
        for q in 0..n {
            for &p in &[q.saturating_sub(1), q.saturating_sub(w4)] {
                for mb_edge in [false, true] {
                    assert_eq!(
                        info.bs_branchy(p, q, mb_edge),
                        info.bs_branchless(p, q, mb_edge),
                        "bS mismatch at p={p} q={q} mb_edge={mb_edge}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 1000, "expected broad coverage, checked {checked}");
    }
}

#[cfg(test)]
mod tile_tests {
    use super::*;

    /// The per-MB tile must reproduce the frame-array indexing exactly. This is
    /// where a transcription slip would hide: the tile's (row, col) origin is the
    /// top-left NEIGHBOUR, so every edge lookup is offset by one, and chroma edge
    /// groups index it at half the luma rate.
    #[test]
    fn tile_matches_frame_indexing() {
        let (mb_w, mb_h) = (5usize, 4usize);
        let w4 = mb_w * 4;
        let n = w4 * mb_h * 4;
        let mut st = 0xdeadbeefu32;
        let mut rnd = || {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            st
        };
        let mut inter = vec![false; n];
        let mut nnz = vec![0u8; n];
        let mut mv = vec![(0i16, 0i16); n];
        let mut ref_id = vec![0i8; n];
        // `mb_type` is a per-macroblock syntax element: every 4x4 block of a
        // macroblock is intra or inter together, and the tile derivation
        // asserts that (debug builds). Draw the flag once per MB.
        let (mbw, mbh) = (w4 / 4, n / (w4 * 4));
        let mb_inter: Vec<bool> = (0..mbw * mbh).map(|_| rnd() & 3 != 0).collect();
        let mb_of = |i: usize| (i / (w4 * 4)) * mbw + (i % w4) / 4;
        for i in 0..n {
            let r = rnd();
            inter[i] = mb_inter[mb_of(i)];
            nnz[i] = if r & 0x30 != 0 {
                (r >> 8 & 15) as u8
            } else {
                0
            };
            mv[i] = (((r >> 12) & 15) as i16 - 8, ((r >> 16) & 15) as i16 - 8);
            ref_id[i] = if inter[i] {
                ((r >> 20) & 3) as i8
            } else {
                NO_REF_I8
            };
        }
        let info = BlockInfo {
            inter: &inter,
            nnz: &nnz,
            mv: &mv,
            ref_id: &ref_id,
            poc0: &[],
            poc1: &[],
            mv1: &[],
            ref_id1: &[],
            w4,
            t8x8: &[],
            bs: &[],
            kind: &[],
        };

        let mut checked = 0;
        for mb_y in 0..mb_h {
            for mb_x in 0..mb_w {
                let tile = gather_tile(&info, mb_x, mb_y);
                for be in 0..4 {
                    let mb_edge = be == 0;
                    if mb_edge && mb_x == 0 {
                        continue;
                    }
                    // luma vertical
                    let abx = mb_x * 4 + be;
                    for seg in 0..4 {
                        let aby = mb_y * 4 + seg;
                        assert_eq!(
                            info.bs(info.at(abx - 1, aby), info.at(abx, aby), mb_edge),
                            bs_tile(&tile[seg + 1][be], &tile[seg + 1][be + 1], mb_edge),
                            "luma V mb=({mb_x},{mb_y}) be={be} seg={seg}"
                        );
                        checked += 1;
                    }
                }
                for be in 0..4 {
                    let mb_edge = be == 0;
                    if mb_edge && mb_y == 0 {
                        continue;
                    }
                    let aby = mb_y * 4 + be;
                    for seg in 0..4 {
                        let abx = mb_x * 4 + seg;
                        assert_eq!(
                            info.bs(info.at(abx, aby - 1), info.at(abx, aby), mb_edge),
                            bs_tile(&tile[be][seg + 1], &tile[be + 1][seg + 1], mb_edge),
                            "luma H mb=({mb_x},{mb_y}) be={be} seg={seg}"
                        );
                        checked += 1;
                    }
                }
                // chroma groups index the tile at half the luma rate
                for cxe in [0usize, 4] {
                    let mb_edge = cxe == 0;
                    if mb_edge && mb_x == 0 {
                        continue;
                    }
                    let abx = mb_x * 4 + cxe / 2;
                    for seg in 0..4 {
                        let aby = mb_y * 4 + seg;
                        assert_eq!(
                            info.bs(info.at(abx - 1, aby), info.at(abx, aby), mb_edge),
                            bs_tile(
                                &tile[seg + 1][cxe / 2],
                                &tile[seg + 1][cxe / 2 + 1],
                                mb_edge
                            ),
                            "chroma V mb=({mb_x},{mb_y}) cxe={cxe} seg={seg}"
                        );
                        checked += 1;
                    }
                }
                for cye in [0usize, 4] {
                    let mb_edge = cye == 0;
                    if mb_edge && mb_y == 0 {
                        continue;
                    }
                    let aby = mb_y * 4 + cye / 2;
                    for seg in 0..4 {
                        let abx = mb_x * 4 + seg;
                        assert_eq!(
                            info.bs(info.at(abx, aby - 1), info.at(abx, aby), mb_edge),
                            bs_tile(
                                &tile[cye / 2][seg + 1],
                                &tile[cye / 2 + 1][seg + 1],
                                mb_edge
                            ),
                            "chroma H mb=({mb_x},{mb_y}) cye={cye} seg={seg}"
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 800, "coverage too low: {checked}");
    }
}

#[cfg(test)]
mod chroma_bs_tests {
    use super::*;

    /// A chroma edge group is CO-LOCATED with a luma edge group — chroma edge 0
    /// with luma edge 0, chroma edge 4 with luma edge 2 — and derives the
    /// identical boundary strengths, because bS is a property of the 4×4 block
    /// pair, not of the plane. This test is the licence for the derivation to run
    /// once per luma edge and be reused by chroma; without it, 16 of the 48
    /// per-macroblock derivations are recomputes.
    #[test]
    fn chroma_bs_matches_luma() {
        let (mb_w, mb_h) = (5usize, 4usize);
        let w4 = mb_w * 4;
        let n = w4 * mb_h * 4;
        let mut st = 0x1badb002u32;
        let mut rnd = || {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            st
        };
        let (mut inter, mut nnz) = (vec![false; n], vec![0u8; n]);
        let (mut mv, mut ref_id) = (vec![(0i16, 0i16); n], vec![0i8; n]);
        // `mb_type` is a per-macroblock syntax element: every 4x4 block of a
        // macroblock is intra or inter together, and the tile derivation
        // asserts that (debug builds). Draw the flag once per MB.
        let (mbw, mbh) = (w4 / 4, n / (w4 * 4));
        let mb_inter: Vec<bool> = (0..mbw * mbh).map(|_| rnd() & 3 != 0).collect();
        let mb_of = |i: usize| (i / (w4 * 4)) * mbw + (i % w4) / 4;
        for i in 0..n {
            let r = rnd();
            inter[i] = mb_inter[mb_of(i)];
            nnz[i] = if r & 0x30 != 0 {
                (r >> 8 & 15) as u8
            } else {
                0
            };
            mv[i] = (((r >> 12) & 15) as i16 - 8, ((r >> 16) & 15) as i16 - 8);
            ref_id[i] = if inter[i] {
                ((r >> 20) & 3) as i8
            } else {
                NO_REF_I8
            };
        }
        let info = BlockInfo {
            inter: &inter,
            nnz: &nnz,
            mv: &mv,
            ref_id: &ref_id,
            poc0: &[],
            poc1: &[],
            mv1: &[],
            ref_id1: &[],
            w4,
            t8x8: &[],
            bs: &[],
            kind: &[],
        };
        let mut checked = 0;
        for mb_y in 0..mb_h {
            for mb_x in 0..mb_w {
                let tile = gather_tile(&info, mb_x, mb_y);
                for (cxe, be) in [(0usize, 0usize), (4, 2)] {
                    let mb_edge = cxe == 0;
                    for seg in 0..4 {
                        // vertical: chroma column cxe/2 == luma column `be`
                        assert_eq!(
                            bs_tile(
                                &tile[seg + 1][cxe / 2],
                                &tile[seg + 1][cxe / 2 + 1],
                                mb_edge
                            ),
                            bs_tile(&tile[seg + 1][be], &tile[seg + 1][be + 1], mb_edge),
                            "V mb=({mb_x},{mb_y}) cxe={cxe} seg={seg}"
                        );
                        // horizontal: chroma row cye/2 == luma row `be`
                        assert_eq!(
                            bs_tile(
                                &tile[cxe / 2][seg + 1],
                                &tile[cxe / 2 + 1][seg + 1],
                                mb_edge
                            ),
                            bs_tile(&tile[be][seg + 1], &tile[be + 1][seg + 1], mb_edge),
                            "H mb=({mb_x},{mb_y}) cye={cxe} seg={seg}"
                        );
                        checked += 2;
                    }
                }
            }
        }
        assert!(checked > 300, "coverage too low: {checked}");
    }
}

#[cfg(test)]
mod derive_tests {
    use super::*;

    /// `derive_mb_bs` must reproduce the per-edge derivation exactly. It replaces
    /// per-edge intra tests with per-macroblock constant fills, so the test data
    /// must respect the invariant that licences it: intra/inter is uniform across
    /// a macroblock's 16 blocks.
    /// The PACKED derivation must reproduce the tile derivation exactly — same
    /// strengths AND the same `flat_inter`. This is the oracle for the whole
    /// packed-layout brick: the packed path is a different traversal of the same
    /// rule, so a byte-identical corpus run can tell you THAT it broke but not where,
    /// and (as Brick 2 proved) a pixel-identical mistake can hide in `flat_inter`
    /// while silently costing the optimisation it was built for.
    /// The SIMD twin must equal the scalar oracle on the FULL u16, not merely on the
    /// bits the derivation reads — the don't-care lanes are masked to zero in both so
    /// a lane-boundary mistake cannot hide behind "that bit is unused anyway".
    ///
    /// Exercises the cases the kernel's shifts are sensitive to: NO_REF blocks, refs
    /// that differ, motion exactly at the |d| == 4 threshold (the `>= 4` boundary),
    /// and large opposite-signed vectors where a saturating subtract could go wrong.
    /// The uniform-motion SIMD twin must equal the scalar oracle. Cases are built to
    /// straddle the decision: genuinely uniform macroblocks, ones differing in exactly
    /// ONE lane of ONE plane (the case a broadcast-compare gets wrong if a plane is
    /// dropped), and ones differing only on List-1.
    #[test]
    fn mb_uniform_simd_matches_scalar() {
        let mut st = 0x51ed270bu32;
        let mut rnd = || {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            st
        };
        for case in 0..6000 {
            let mut p = MbPack::default();
            p.inter = case % 7 != 0; // exercise the intra short-circuit too
            for k in 0..16 {
                p.ref_id[k] = 3;
                p.mvx[k] = 7;
                p.mvy[k] = -9;
                p.ref1[k] = if case % 3 == 0 { NO_REF } else { 5 };
                p.mvx1[k] = 2;
                p.mvy1[k] = -4;
            }
            // Perturb exactly one lane of one plane, often — that is the boundary.
            if case % 2 == 0 {
                let k = 1 + (rnd() % 15) as usize;
                match rnd() % 6 {
                    0 => p.ref_id[k] += 1,
                    1 => p.mvx[k] += 1,
                    2 => p.mvy[k] += 1,
                    3 => p.ref1[k] = p.ref1[k].wrapping_add(1),
                    4 => p.mvx1[k] += 1,
                    _ => p.mvy1[k] += 1,
                }
            }
            assert_eq!(
                mb_uniform(&p),
                mb_uniform_scalar(&p),
                "case {case}: uniform SIMD != scalar"
            );
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "exhaustive arithmetic sweep: hours under Miri; runs natively on every CI arm")]
    fn bs_motion_masks_simd_matches_scalar() {
        let mut st = 0x9e3779b9u32;
        let mut rnd = || {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            st
        };
        for case in 0..4000 {
            let mut p = MbPack::default();
            p.inter = true;
            for k in 0..16 {
                let r = rnd();
                p.ref_id[k] = match case % 4 {
                    0 => (r & 1) as i32,       // two references, frequent changes
                    1 => 7,                    // all identical
                    2 if r & 7 == 0 => NO_REF, // scattered intra/unused
                    _ => (r & 3) as i32,
                };
                // Straddle the >= 4 threshold deliberately, and include extremes.
                p.mvx[k] = match case % 3 {
                    0 => ((r >> 3) & 7) as i16 - 4,
                    1 => ((r >> 3) & 0x7fff) as i16 - 16384,
                    _ => ((r >> 3) & 1) as i16 * 4,
                };
                p.mvy[k] = match case % 3 {
                    0 => ((r >> 9) & 7) as i16 - 4,
                    1 => ((r >> 9) & 0x7fff) as i16 - 16384,
                    _ => ((r >> 9) & 1) as i16 * 4,
                };
            }
            let want = bs_motion_masks_scalar(&p);
            let got = bs_motion_masks(&p);
            assert_eq!(
                got, want,
                "case {case}: SIMD (left={:#06x} up={:#06x}) != scalar (left={:#06x} up={:#06x})",
                got.0, got.1, want.0, want.1
            );
        }
    }

    #[test]
    fn packed_matches_tile() {
        let (mb_w, mb_h) = (6usize, 5usize);
        let w4 = mb_w * 4;
        let n = w4 * mb_h * 4;
        let mut st = 0x1234abcdu32;
        let mut rnd = || {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            st
        };
        let (mut inter, mut nnz) = (vec![false; n], vec![0u8; n]);
        let (mut mv, mut ref_id) = (vec![(0i16, 0i16); n], vec![0i8; n]);
        for my in 0..mb_h {
            for mx in 0..mb_w {
                // intra/inter is a per-MACROBLOCK property; the packed record stores
                // one flag per macroblock and depends on that invariant.
                let mb_inter = rnd() & 3 != 0;
                // Deliberately include macroblocks that are uniform (exercising the
                // `uniform`/`flat_inter` fast paths) as well as fully varied ones.
                let uniform_mb = rnd() & 1 == 0;
                let (ur, umv) = (
                    (rnd() & 1) as i8,
                    ((rnd() & 7) as i16 - 4, (rnd() & 7) as i16 - 4),
                );
                let zero_coeffs = rnd() & 1 == 0;
                for by in 0..4 {
                    for bx in 0..4 {
                        let i = (my * 4 + by) * w4 + mx * 4 + bx;
                        let r = rnd();
                        inter[i] = mb_inter;
                        nnz[i] = if uniform_mb && zero_coeffs {
                            0
                        } else if r & 0x30 != 0 {
                            (r >> 8 & 15) as u8
                        } else {
                            0
                        };
                        if mb_inter {
                            ref_id[i] = if uniform_mb { ur } else { (r >> 12 & 1) as i8 };
                            mv[i] = if uniform_mb {
                                umv
                            } else {
                                ((r >> 16 & 15) as i16 - 8, (r >> 20 & 15) as i16 - 8)
                            };
                        } else {
                            ref_id[i] = NO_REF_I8;
                            mv[i] = (0, 0);
                        }
                    }
                }
            }
        }
        // A List-1 plane too, so the two-slot set-matching rule is exercised — that
        // rule is order-independent (a pair matching after a SWAP is NOT different
        // motion), which a single-list grid cannot test at all.
        let (mut mv1, mut ref_id1) = (vec![(0i16, 0i16); n], vec![NO_REF_I8; n]);
        for my in 0..mb_h {
            for mx in 0..mb_w {
                let mb_bi = rnd() & 1 == 0; // some macroblocks bi-predicted
                for by in 0..4 {
                    for bx in 0..4 {
                        let i = (my * 4 + by) * w4 + mx * 4 + bx;
                        let r = rnd();
                        if inter[i] && mb_bi && r & 3 != 0 {
                            ref_id1[i] = (r >> 2 & 1) as i8;
                            mv1[i] = ((r >> 4 & 15) as i16 - 8, (r >> 8 & 15) as i16 - 8);
                        }
                    }
                }
            }
        }
        for (tag, m1, r1) in [
            ("single-list", &[][..], &[][..]),
            ("two-list", &mv1[..], &ref_id1[..]),
        ] {
            let info = BlockInfo {
                inter: &inter,
                nnz: &nnz,
                mv: &mv,
                ref_id: &ref_id,
                poc0: &[],
                poc1: &[],
                mv1: m1,
                ref_id1: r1,
                w4,
                t8x8: &[],
                bs: &[],
                kind: &[],
            };
            let packs = pack_frame(&info, mb_w, mb_h).expect("frame packs");
            let _ = tag;

            let mut checked = 0usize;
            for mb_y in 0..mb_h {
                for mb_x in 0..mb_w {
                    let tile = gather_tile(&info, mb_x, mb_y);
                    let (uniform, flat) = scan_uniform_flat(&tile);
                    for &mb_t8 in &[false, true] {
                        let (mut tv, mut th) = ([[0i32; 4]; 4], [[0i32; 4]; 4]);
                        derive_mb_bs(&tile, mb_x, mb_y, flat, uniform, mb_t8, &mut tv, &mut th);

                        let (mut pv, mut ph) = ([[0i32; 4]; 4], [[0i32; 4]; 4]);
                        let pflat =
                            derive_mb_packed(&packs, mb_w, mb_x, mb_y, mb_t8, &mut pv, &mut ph);

                        assert_eq!(
                            pflat, flat,
                            "MB ({mb_x},{mb_y}) t8={mb_t8}: flat_inter packed={pflat} tile={flat}"
                        );
                        // Compare only the edges the consuming loops actually read — the
                        // same masking the kind-vs-blind oracle uses, for the same reason.
                        for be in 0..4usize {
                            if be == 0 {
                                if mb_x > 0 {
                                    assert_eq!(pv[0], tv[0], "MB ({mb_x},{mb_y}) left MB edge");
                                }
                                if mb_y > 0 {
                                    assert_eq!(ph[0], th[0], "MB ({mb_x},{mb_y}) top MB edge");
                                }
                                continue;
                            }
                            if flat || (mb_t8 && (be == 1 || be == 3)) {
                                continue;
                            }
                            assert_eq!(pv[be], tv[be], "MB ({mb_x},{mb_y}) t8={mb_t8} v edge {be}");
                            assert_eq!(ph[be], th[be], "MB ({mb_x},{mb_y}) t8={mb_t8} h edge {be}");
                        }
                        checked += 1;
                    }
                }
            }
            assert_eq!(
                checked,
                mb_w * mb_h * 2,
                "every macroblock checked both t8 ways ({tag})"
            );
        }
    }

    #[test]
    fn derive_matches_per_edge() {
        let (mb_w, mb_h) = (6usize, 5usize);
        let w4 = mb_w * 4;
        let n = w4 * mb_h * 4;
        let mut st = 0xfeedfaceu32;
        let mut rnd = || {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            st
        };
        let (mut inter, mut nnz) = (vec![false; n], vec![0u8; n]);
        let (mut mv, mut ref_id) = (vec![(0i16, 0i16); n], vec![0i8; n]);
        for my in 0..mb_h {
            for mx in 0..mb_w {
                // one intra/inter decision per MACROBLOCK, as the bitstream has
                let mb_inter = rnd() & 3 != 0;
                for by in 0..4 {
                    for bx in 0..4 {
                        let i = (my * 4 + by) * w4 + mx * 4 + bx;
                        let r = rnd();
                        inter[i] = mb_inter;
                        nnz[i] = if r & 0x30 != 0 {
                            (r >> 8 & 15) as u8
                        } else {
                            0
                        };
                        mv[i] = (((r >> 12) & 15) as i16 - 8, ((r >> 16) & 15) as i16 - 8);
                        ref_id[i] = if mb_inter {
                            ((r >> 20) & 3) as i8
                        } else {
                            NO_REF_I8
                        };
                    }
                }
            }
        }
        let info = BlockInfo {
            inter: &inter,
            nnz: &nnz,
            mv: &mv,
            ref_id: &ref_id,
            poc0: &[],
            poc1: &[],
            mv1: &[],
            ref_id1: &[],
            w4,
            t8x8: &[],
            bs: &[],
            kind: &[],
        };

        // The fused walk must agree with the two independent scans it replaced, on
        // every macroblock of this pseudo-random grid — the reference test the
        // fusion is gated on. Checked here rather than in its own test so it rides
        // the same varied intra/inter/nnz/motion mix.
        for mb_y in 0..mb_h {
            for mb_x in 0..mb_w {
                let tile = gather_tile(&info, mb_x, mb_y);
                assert_eq!(
                    scan_uniform_flat(&tile),
                    scan_two_pass(&tile),
                    "fused predicate walk disagrees with the two-scan oracle at ({mb_x},{mb_y})"
                );
            }
        }

        let mut checked = 0;
        for mb_y in 0..mb_h {
            for mb_x in 0..mb_w {
                let tile = gather_tile(&info, mb_x, mb_y);
                // the flat-inter predicate exactly as `filter_frame` computes it
                let b0 = &tile[1][1];
                let flat = b0.inter
                    && (1..5).all(|r| {
                        (1..5).all(|c| {
                            let b = &tile[r][c];
                            b.inter && !b.nz && b.same_motion(b0)
                        })
                    });
                // …and `uniform_motion` likewise, derived here INDEPENDENTLY of
                // `scan_uniform_flat` so this stays an oracle for the fused walk
                // rather than a consumer of it.
                let uniform = b0.inter
                    && (1..5)
                        .all(|r| (1..5).all(|c| tile[r][c].inter && tile[r][c].same_motion(b0)));
                for &mb_t8 in &[false, true] {
                    let (mut bv, mut bh) = ([[0i32; 4]; 4], [[0i32; 4]; 4]);
                    derive_mb_bs(&tile, mb_x, mb_y, flat, uniform, mb_t8, &mut bv, &mut bh);
                    for be in 0..4usize {
                        let mb_edge = be == 0;
                        let skip_internal = !mb_edge && (flat || (mb_t8 && (be == 1 || be == 3)));
                        for seg in 0..4 {
                            let want_v = if skip_internal || (mb_edge && mb_x == 0) {
                                0
                            } else {
                                bs_tile(&tile[seg + 1][be], &tile[seg + 1][be + 1], mb_edge)
                            };
                            let want_h = if skip_internal || (mb_edge && mb_y == 0) {
                                0
                            } else {
                                bs_tile(&tile[be][seg + 1], &tile[be + 1][seg + 1], mb_edge)
                            };
                            assert_eq!(
                                bv[be][seg], want_v,
                                "V mb=({mb_x},{mb_y}) be={be} seg={seg} t8={mb_t8}"
                            );
                            assert_eq!(
                                bh[be][seg], want_h,
                                "H mb=({mb_x},{mb_y}) be={be} seg={seg} t8={mb_t8}"
                            );
                            checked += 2;
                        }
                    }
                }
            }
        }
        assert!(checked > 1500, "coverage too low: {checked}");
    }
}

#[cfg(test)]
mod blind_arm_tests {
    use super::*;

    /// THE MISSING ORACLE. The legacy per-edge blind arm inside
    /// `derive_mb_general` (reached only with the tile knob OFF) is never
    /// entered by the decoder - it always supplies precomputed strengths - so
    /// the 68-stream byte-identity gate cannot see it, and no existing test
    /// covered it either: `bs_arms_agree` pins the per-edge PRIMITIVES and
    /// `packed_matches_tile` pins the PACKED derivation.
    ///
    /// This filters the same frame through both arms and requires identical
    /// pixels, which is what makes the row-slicing of that scan safe to ship.
    #[test]
    fn blind_arm_matches_tile_arm() {
        let (mb_w, mb_h) = (6usize, 5usize);
        let (w4, h4) = (mb_w * 4, mb_h * 4);
        let n = w4 * h4;
        let mut st = 0x1234_5678u32;
        let mut rnd = || {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            st
        };
        let mut inter = vec![false; n];
        let mut nnz = vec![0u8; n];
        let mut mv = vec![(0i16, 0i16); n];
        let mut ref_id = vec![0i8; n];
        // MACROBLOCK-COHERENT intra/inter. `mb_type` is a per-MACROBLOCK syntax
        // element (see `MbPack`), so `inter` MUST be uniform across a
        // macroblock's sixteen blocks. Randomising it per BLOCK produces a state
        // no bitstream can express, and the two arms legitimately disagree on
        // it: `pack_mb` samples block 0 while the blind scan reads all sixteen.
        // Motion, references and coefficients still vary per block, which is
        // legal (sub-macroblock partitions).
        for mby in 0..mb_h {
            for mbx in 0..mb_w {
                let mb_is_inter = rnd() & 7 != 0;
                for by in 0..4 {
                    for bx in 0..4 {
                        let i = (mby * 4 + by) * w4 + mbx * 4 + bx;
                        let r = rnd();
                        inter[i] = mb_is_inter;
                        nnz[i] = if r & 0x30 != 0 {
                            (r >> 8 & 15) as u8
                        } else {
                            0
                        };
                        mv[i] = (((r >> 12) & 15) as i16 - 8, ((r >> 16) & 15) as i16 - 8);
                        ref_id[i] = if mb_is_inter {
                            ((r >> 20) & 3) as i8
                        } else {
                            NO_REF_I8
                        };
                    }
                }
            }
        }
        let mb_qp: Vec<u8> = (0..mb_w * mb_h).map(|_| 12 + (rnd() % 34) as u8).collect();
        let (cw, ch) = (mb_w * 16, mb_h * 16);
        let (ccw, cch) = (mb_w * 8, mb_h * 8);
        let y0: Vec<u8> = (0..cw * ch).map(|_| rnd() as u8).collect();
        let u0: Vec<u8> = (0..ccw * cch).map(|_| rnd() as u8).collect();
        let v0: Vec<u8> = (0..ccw * cch).map(|_| rnd() as u8).collect();

        let run = |tile: bool| {
            set_branchless_bs(tile);
            let (mut y, mut u, mut v) = (y0.clone(), u0.clone(), v0.clone());
            let info = BlockInfo {
                inter: &inter,
                nnz: &nnz,
                mv: &mv,
                ref_id: &ref_id,
                mv1: &[],
                ref_id1: &[],
                w4,
                t8x8: &[],
                bs: &[], // encoder shape: derive here, not precomputed
                poc0: &[],
                poc1: &[],
                kind: &[], // no kind fast path, so the arm is the blind one
            };
            filter_frame(&mut y, &mut u, &mut v, mb_w, mb_h, &mb_qp, 0, 0, 0, &info);
            (y, u, v)
        };

        let tiled = run(true);
        let blind = run(false);
        set_branchless_bs(true); // restore the default arm

        assert_eq!(tiled.0, blind.0, "luma differs between the bS arms");
        assert_eq!(tiled.1, blind.1, "Cb differs between the bS arms");
        assert_eq!(tiled.2, blind.2, "Cr differs between the bS arms");
        // The fixture must actually FILTER something, or the comparison is
        // two untouched copies agreeing with each other.
        assert_ne!(
            tiled.0, y0,
            "fixture filtered no luma pixels - it proves nothing"
        );
    }

    #[cfg(accel)]
    struct Rng(u64);
    #[cfg(accel)]
    impl Rng {
        fn below(&mut self, n: u32) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 33) as u32 % n
        }
    }

    /// The row filter against the edge-by-edge one: whole random pictures, every
    /// strength, QPs that differ between macroblocks, all slice offsets.
    #[cfg(accel)]
    #[test]
    #[cfg_attr(miri, ignore = "whole pictures: hours under Miri; runs natively on every CI arm")]
    fn row_filter_matches_edges() {
        let mut r = Rng(0x2545_F491_4F6C_DD1D);
        let (mut taken, mut changed) = (0, 0);
        for round in 0..600 {
            let (mb_w, mb_h) = (1 + r.below(5) as usize, 1 + r.below(4) as usize);
            // From flat, where every filter passes, to noise, where none does.
            let spread = [2, 5, 12, 30, 256][r.below(5) as usize];
            let mut plane = |n: usize| -> Vec<u8> {
                let base = r.below(257 - spread);
                (0..n).map(|_| (base + r.below(spread)) as u8).collect()
            };
            let start = [plane(mb_w * mb_h * 256), plane(mb_w * mb_h * 64), plane(mb_w * mb_h * 64)];
            let qp0 = r.below(52);
            let qp: Vec<u8> = (0..mb_w * mb_h)
                .map(|_| if round % 3 == 0 { qp0 as u8 } else { r.below(52) as u8 })
                .collect();
            let offset = |r: &mut Rng| r.below(25) as i32 - 12;
            let (oc, oa, ob) = (offset(&mut r), offset(&mut r), offset(&mut r));
            let bs: Vec<MbBs> = (0..mb_w * mb_h)
                .map(|i| {
                    let (x, y) = (i % mb_w, i / mb_w);
                    match r.below(4) {
                        0 => intra_mb_bs(x, y, r.below(2) == 0),
                        1 => MbBs::default(),
                        _ => {
                            let mut m = MbBs::default();
                            for e in 0..4 {
                                for group in [&mut m.v[e], &mut m.h[e]] {
                                    if r.below(3) != 0 {
                                        *group = core::array::from_fn(|_| r.below(3) as u8);
                                    }
                                    if e == 0 && r.below(4) == 0 {
                                        *group = [4; 4];
                                    }
                                }
                            }
                            m
                        }
                    }
                })
                .collect();
            let none = BlockInfo {
                inter: &[],
                nnz: &[],
                mv: &[],
                ref_id: &[],
                mv1: &[],
                ref_id1: &[],
                w4: mb_w * 4,
                t8x8: &[],
                bs: &bs,
                poc0: &[],
                poc1: &[],
                kind: &[],
            };
            let [mut y, mut u, mut v] = start.clone();
            filter_frame_rows_impl::<true>(&mut y, &mut u, &mut v, mb_w, mb_h, 0..mb_h, &qp, oc, oa, ob, &none);
            let want = [y, u, v];
            let [mut y, mut u, mut v] = start.clone();
            let rows = (0..mb_h)
                .take_while(|&row| filter_row_direct(&mut y, &mut u, &mut v, mb_w, &qp, &bs, (row, oc, oa, ob)))
                .count();
            if rows == 0 {
                continue; // no AVX2
            }
            assert_eq!(rows, mb_h);
            let got = [y, u, v];
            for p in 0..3 {
                let at = got[p].iter().zip(&want[p]).position(|(a, b)| a != b);
                assert_eq!(at, None, "round {round} plane {p}, {mb_w}x{mb_h}, offsets {oc} {oa} {ob}");
                changed += want[p].iter().zip(&start[p]).filter(|(a, b)| a != b).count();
            }
            taken += 1;
        }
        assert!(taken == 0 || changed > 100_000, "the filters hardly ran: {changed}");
    }

    /// The row derivation against the packed records, over random motion in one and two
    /// lists, with 8x8 transforms and intra macroblocks.
    #[cfg(accel)]
    #[test]
    #[cfg_attr(miri, ignore = "whole pictures: hours under Miri; runs natively on every CI arm")]
    fn row_strengths_match_records() {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15);
        let mut seen = [0usize; 5];
        for round in 0..600 {
            let (mb_w, mb_h) = (1 + r.below(5) as usize, 1 + r.below(4) as usize);
            let w4 = mb_w * 4;
            let blocks = w4 * mb_h * 4;
            let busy = 1 + r.below(10);
            // List 1 names some of List 0's pictures, in another order.
            let (poc0, poc1) = ([8, 4, 12, 0], [12, 16, 8]);
            let motion = |r: &mut Rng| -> Vec<(i16, i16)> {
                let mut c = |on| if on { r.below(9) as i16 - 4 } else { 0 };
                (0..blocks).map(|i| (c(i as u32 % 11 < busy), c(i as u32 % 7 < busy))).collect()
            };
            let refs = |r: &mut Rng, n: u32| -> Vec<i8> {
                (0..blocks).map(|_| if r.below(12) < busy { r.below(n + 1) as i8 - 1 } else { 0 }).collect()
            };
            let (mv, mv1) = (motion(&mut r), motion(&mut r));
            let (ref_id, ref_id1) = (refs(&mut r, 4), refs(&mut r, 3));
            let nnz: Vec<u8> = (0..blocks).map(|_| if r.below(14) < busy { r.below(17) as u8 } else { 0 }).collect();
            let (mut inter, mut t8x8, mut kind) = (vec![true; blocks], vec![], vec![]);
            let mut coded = nnz.clone();
            for mb in 0..mb_w * mb_h {
                let block = |k: usize| (mb / mb_w * 4 + k / 4) * w4 + mb % mb_w * 4 + k % 4;
                let intra = r.below(5) == 0;
                (0..16).for_each(|k| inter[block(k)] = !intra);
                kind.push(if intra { MB_KIND_INTRA } else { MB_KIND_UNSET });
                let t8 = round % 3 == 0 && r.below(2) == 0;
                t8x8.push(t8);
                if t8 {
                    for k in [0, 2, 8, 10] {
                        let cells = [k, k + 1, k + 4, k + 5].map(block);
                        let any = cells.iter().any(|&c| nnz[c] != 0);
                        cells.iter().for_each(|&c| coded[c] = any as u8);
                    }
                }
            }
            let two = round % 2 == 0;
            let raw = BlockInfo {
                inter: &inter,
                nnz: &nnz,
                mv: &mv,
                ref_id: &ref_id,
                mv1: if two { &mv1 } else { &[] },
                ref_id1: if two { &ref_id1 } else { &[] },
                w4,
                t8x8: &t8x8,
                bs: &[],
                poc0: &poc0,
                poc1: if two { &poc1 } else { &[] },
                kind: &kind,
            };
            let mut want = vec![];
            precompute_bs_frame(&BlockInfo { nnz: &coded, ..raw }, mb_w, mb_h, &mut want);
            let ids = picture_numbers(raw.poc0, raw.poc1).unwrap();
            let (mut above, mut got) = (vec![0; mb_w], vec![MbBs::UNSET; mb_w * mb_h]);
            let rows = (0..mb_h)
                .take_while(|&row| row_strengths(&raw, &ids, row, &mut above, &mut got[row * mb_w..][..mb_w]))
                .count();
            if rows == 0 {
                return; // no AVX2
            }
            assert_eq!(rows, mb_h);
            assert_eq!(got, want, "round {round}, {mb_w}x{mb_h}");
            for m in &want {
                m.v.iter().chain(&m.h).flatten().for_each(|&b| seen[b as usize] += 1);
            }
        }
        assert!(seen.iter().all(|&n| n > 1000), "{seen:?}");
    }

    #[test]
    fn picture_numbers_join_the_lists() {
        let ids = picture_numbers(&[8, 4, NO_REF, 8], &[4, 9]).unwrap();
        assert_eq!(ids[0][..5], [1, 2, 0, 1, 0]);
        assert_eq!(ids[1][..3], [2, 6, 0]);
        assert_eq!(picture_numbers(&[0; 17], &[]), None);
    }
}
