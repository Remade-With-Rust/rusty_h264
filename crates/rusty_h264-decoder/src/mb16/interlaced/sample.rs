//! What the decoder in [`super`] does to samples, for 8-bit and for deeper ones.
//!
//! The macroblock layer is written once, over [`Sample`]. For `u8` every operation
//! is the shared kernel (SIMD where there is one), so 8-bit streams compile to what
//! they were before. For `u16`, samples of 8 to 14 bits, they are the equations of
//! ITU-T H.264, clauses 8.3, 8.4, 8.5 and 8.7, written out in portable Rust. A test
//! holds the two against each other at 8 bits.

use super::*;
use rusty_h264_common::deblock::{
    edge_thresholds, filter_chroma_edge, filter_chroma_line_at, filter_luma_edge,
    filter_luma_line_at,
};
use rusty_h264_common::inter::{mc_chroma_padded_pair, mc_luma_padded_pre, with_mc_scratch};

/// Dequantisation constants of a 4x4 block.
pub(crate) type Dq4 = DequantQp;
/// Where a block lies in a buffer: offset and row distance.
pub(crate) type Spot = (usize, usize);

/// One picture sample.
pub(crate) trait Sample: Copy + Default + PartialEq + Send + Sync + 'static {
    /// Samples deeper than 8 bits can occur: levels exceed 16 bits, and QPs run
    /// past 51.
    const DEEP: bool;

    fn from_i32(v: i32) -> Self;
    fn i32(self) -> i32;

    /// Reads the samples of an `I_PCM` macroblock.
    fn pcm(r: &mut BitReader, depth: [u8; 2], out: &mut [Self; 384]) -> Result<(), OutOfData>;

    fn mc_luma(w: &Window, p: &[Self], stride: usize, out: &mut [Self]);
    fn mc_chroma(w: &Window, p: [&[Self]; 2], stride: usize, out: [&mut [Self]; 2]);
    /// Averages `b` into `a`, weighted if `k` is given.
    fn blend(a: &mut [Self], b: &[Self], k: Option<BiW>, depth: u8);
    /// Explicit weighting of a single-list prediction (8-298).
    fn weigh(p: &mut [Self], wo: (i32, i32), d: i32, depth: u8);

    fn pred4(mode: u8, n: &Near<Self, 8, 4>, depth: u8) -> [Self; 16];
    fn pred8(mode: u8, n: &Near<Self, 16, 8>, depth: u8) -> [Self; 64];
    fn pred16(mode: I16Mode, n: &Near<Self, 16, 16>, depth: u8) -> [Self; 256];
    fn pred_chroma(mode: u8, n: &Near<Self, 8, 8>, depth: u8) -> [Self; 64];

    /// Adds a 4x4 block of frame-scan coefficients to its prediction. With `AC`,
    /// entry 0 is scan position 1 and `dc` is the finished DC coefficient.
    #[allow(clippy::too_many_arguments)]
    fn add4<const AC: bool>(
        scan: &[i32; 16],
        q: &Dq4,
        dc: i32,
        pred: &[Self],
        ps: Spot,
        rec: &mut [Self],
        rs: Spot,
        depth: u8,
    );
    /// Adds one value to a 4x4 block.
    fn add_flat(v: i32, pred: &[Self], ps: Spot, rec: &mut [Self], rs: Spot, depth: u8);
    /// Adds an 8x8 block of raster coefficients to its prediction.
    fn add8(
        levels: &[i32; 64],
        q: &Dequant8Qp,
        pred: &[Self],
        ps: Spot,
        rec: &mut [Self],
        rs: Spot,
        depth: u8,
    );

    fn luma_edge(p: &mut [Self], at: Spot, dir: EdgeDir, bs: [u8; 4], e: EdgeQp, depth: u8);
    fn chroma_edge(
        p: [&mut [Self]; 2],
        at: Spot,
        dir: EdgeDir,
        bs: [u8; 4],
        e: [EdgeQp; 2],
        depth: u8,
    );
    fn luma_line(p: &mut [Self], q0: usize, bs: u8, e: EdgeQp, depth: u8);
    fn chroma_line(p: &mut [Self], q0: usize, bs: u8, e: EdgeQp, depth: u8);
}

/// Average QP of an edge (without the bit-depth offset) and the slice's filter
/// offsets.
#[derive(Clone, Copy)]
pub(crate) struct EdgeQp {
    pub qp: i32,
    pub oa: i32,
    pub ob: i32,
}

/// The samples around a block that intra prediction reads. Absent ones are 0.
pub(crate) struct Near<S, const T: usize, const L: usize> {
    pub top_ok: bool,
    pub left_ok: bool,
    pub corner_ok: bool,
    pub top: [S; T],
    pub left: [S; L],
    pub corner: S,
}

/// A block to predict: the reference picture's size and padding, the block's
/// position and size, and its vector.
#[derive(Clone, Copy)]
pub(crate) struct Window {
    pub size: (usize, usize, usize),
    pub at: (usize, usize),
    pub block: (usize, usize),
    pub mv: (i32, i32),
    pub depth: u8,
}

/// `((a * w0 + b * w1 + 2^d) >> (d + 1)) + ((o + 1) >> 1)` (8-299), with `o` the sum
/// of both offsets, for 8-bit samples. Deeper ones scale it before it is halved.
#[derive(Clone, Copy)]
pub(crate) struct BiW {
    pub w0: i32,
    pub w1: i32,
    pub o: i32,
    pub d: i32,
}

/// The middle of the range: prediction without neighbours, missing pictures.
pub(crate) fn grey<S: Sample>(depth: u8) -> S {
    S::from_i32(1 << (depth - 1))
}

// ===========================================================================
// 8-bit samples: the shared kernels
// ===========================================================================

impl Sample for u8 {
    const DEEP: bool = false;

    #[inline(always)]
    fn from_i32(v: i32) -> Self {
        v.clamp(0, 255) as u8
    }
    #[inline(always)]
    fn i32(self) -> i32 {
        self as i32
    }

    fn pcm(r: &mut BitReader, _: [u8; 2], out: &mut [Self; 384]) -> Result<(), OutOfData> {
        out.copy_from_slice(r.read_aligned_bytes(384)?);
        Ok(())
    }

    // `mc_luma` and `mc_chroma` name the padding as constants instead of passing
    // `size`'s: the motion kernels are compiled for the one value every caller in the
    // program passes, and a variable here costs progressive streams 0.3% of their
    // instructions. The stride's range is spelled out for the same reason: the kernels
    // skip a check that no stride below the padding can fail.
    #[inline]
    fn mc_luma(win: &Window, p: &[u8], stride: usize, out: &mut [u8]) {
        let stride = stride.clamp(2 * crate::LPAD, MAX_STRIDE);
        let ((pw, ph, _), (x, y), (w, h)) = (win.size, win.at, win.block);
        with_mc_scratch(|scr| {
            let (mx, my) = win.mv;
            mc_luma_padded_pre(scr, p, stride, crate::LPAD, pw, ph, x, y, w, h, mx, my, out)
        });
    }

    #[inline]
    fn mc_chroma(win: &Window, [u, v]: [&[u8]; 2], stride: usize, [cu, cv]: [&mut [u8]; 2]) {
        let stride = stride.clamp(2 * crate::CPAD, MAX_STRIDE);
        let ((pw, ph, _), (x, y), (w, h)) = (win.size, win.at, win.block);
        let (mx, my) = win.mv;
        mc_chroma_padded_pair(
            u,
            v,
            stride,
            crate::CPAD,
            pw,
            ph,
            x,
            y,
            w,
            h,
            mx,
            my,
            cu,
            cv,
        );
    }

    #[inline]
    fn blend(a: &mut [u8], b: &[u8], k: Option<BiW>, _: u8) {
        match k {
            Some(k)
                if k.o == 0
                    && k.d == 5
                    && k.w0.wrapping_add(k.w1) == 64
                    && (-64..=128).contains(&k.w1) =>
            {
                // Implicit weights: every step fits 16 bits (see `wavg`).
                for (p, &q) in a.iter_mut().zip(b) {
                    *p = wavg(*p, q, k.w0, k.w1);
                }
            }
            _ => blend_any(a, b, k, 8),
        }
    }
    #[inline]
    fn weigh(p: &mut [u8], wo: (i32, i32), d: i32, _: u8) {
        weigh_any(p, wo, d, 8);
    }

    #[inline]
    fn pred4(mode: u8, n: &Near<u8, 8, 4>, _: u8) -> [u8; 16] {
        intra4x4_pred(mode, n.top_ok, n.left_ok, &n.top, &n.left, n.corner)
    }
    #[inline]
    fn pred8(mode: u8, n: &Near<u8, 16, 8>, _: u8) -> [u8; 64] {
        intra8x8_pred(
            mode,
            n.top_ok,
            n.left_ok,
            n.corner_ok,
            &n.top,
            &n.left,
            n.corner,
        )
    }
    #[inline]
    fn pred16(mode: I16Mode, n: &Near<u8, 16, 16>, _: u8) -> [u8; 256] {
        luma16x16_pred(mode, n.top_ok, n.left_ok, &n.top, &n.left, n.corner)
    }
    #[inline]
    fn pred_chroma(mode: u8, n: &Near<u8, 8, 8>, _: u8) -> [u8; 64] {
        chroma8x8_pred(mode, n.top_ok, n.left_ok, &n.top, &n.left, n.corner)
    }

    #[inline]
    fn add4<const AC: bool>(
        scan: &[i32; 16],
        q: &Dq4,
        dc: i32,
        pred: &[u8],
        (po, ps): Spot,
        rec: &mut [u8],
        (ro, rs): Spot,
        _: u8,
    ) {
        reconstruct_4x4_scan_into::<AC>(scan, q, dc, pred, po, ps, rec, ro, rs);
    }
    #[inline]
    fn add_flat(v: i32, pred: &[u8], (po, ps): Spot, rec: &mut [u8], (ro, rs): Spot, _: u8) {
        reconstruct_4x4_dc_into(v, pred, po, ps, rec, ro, rs);
    }
    #[inline]
    fn add8(
        levels: &[i32; 64],
        q: &Dequant8Qp,
        pred: &[u8],
        (po, ps): Spot,
        rec: &mut [u8],
        (ro, rs): Spot,
        _: u8,
    ) {
        reconstruct_8x8_into(&dequantize_8x8_dq(levels, q), pred, po, ps, rec, ro, rs);
    }

    #[inline]
    fn luma_edge(p: &mut [u8], at: Spot, dir: EdgeDir, bs: [u8; 4], e: EdgeQp, _: u8) {
        filter_luma_edge(p, at.0, at.1, dir, bs, e.qp, e.oa, e.ob);
    }
    #[inline]
    fn chroma_edge(
        [u, v]: [&mut [u8]; 2],
        at: Spot,
        dir: EdgeDir,
        bs: [u8; 4],
        e: [EdgeQp; 2],
        _: u8,
    ) {
        let qp = [e[0].qp, e[1].qp];
        filter_chroma_edge(u, v, at.0, at.1, dir, bs, qp, e[0].oa, e[0].ob);
    }
    #[inline]
    fn luma_line(p: &mut [u8], q0: usize, bs: u8, e: EdgeQp, _: u8) {
        filter_luma_line_at(p, q0, 1, bs, e.qp, e.oa, e.ob);
    }
    #[inline]
    fn chroma_line(p: &mut [u8], q0: usize, bs: u8, e: EdgeQp, _: u8) {
        filter_chroma_line_at(p, q0, 1, bs, e.qp, e.oa, e.ob);
    }
}

// ===========================================================================
// Any depth
// ===========================================================================

/// Stores `v` clipped to the sample range.
#[inline(always)]
fn clip<S: Sample>(v: i32, depth: u8) -> S {
    S::from_i32(v.clamp(0, (1 << depth) - 1))
}

fn blend_any<S: Sample>(a: &mut [S], b: &[S], k: Option<BiW>, depth: u8) {
    let Some(BiW { w0, w1, o, d }) = k else {
        for (p, &q) in a.iter_mut().zip(b) {
            *p = S::from_i32((p.i32() + q.i32() + 1) >> 1);
        }
        return;
    };
    let o = o.wrapping_shl(depth as u32 - 8).wrapping_add(1) >> 1;
    for (p, &q) in a.iter_mut().zip(b) {
        let s = p
            .i32()
            .wrapping_mul(w0)
            .wrapping_add(q.i32().wrapping_mul(w1));
        *p = clip((s.wrapping_add(1 << d) >> (d + 1)).wrapping_add(o), depth);
    }
}

fn weigh_any<S: Sample>(p: &mut [S], (w, o): (i32, i32), d: i32, depth: u8) {
    if (w, o) == (1 << d, 0) {
        return;
    }
    let o = o.wrapping_shl(depth as u32 - 8);
    let round = if d > 0 { 1 << (d - 1) } else { 0 };
    for s in p {
        let v = s.i32().wrapping_mul(w).wrapping_add(round) >> d;
        *s = clip(v.wrapping_add(o), depth);
    }
}

/// A copy of `w` x `h` samples at (`x`, `y`) of a padded picture. Positions past the
/// padding, which repeats the picture's edge, read its last sample. The padding is
/// read as it is: a field window (see `Window::in_frame`) keeps real lines there.
fn patch<const W: usize>(
    (pw, ph, pad): (usize, usize, usize),
    p: &[u16],
    stride: usize,
    (x, y): (i32, i32),
    (w, h): (usize, usize),
    out: &mut [[i32; W]],
) {
    let (x, y) = (x.saturating_add(pad as i32), y.saturating_add(pad as i32));
    let (wide, tall) = ((pw + 2 * pad) as i32, (ph + 2 * pad) as i32);
    for (r, row) in out.iter_mut().enumerate().take(h) {
        let yy = y.saturating_add(r as i32).clamp(0, tall - 1) as usize;
        let line = p.get(yy * stride..).unwrap_or(&[]);
        if x >= 0 && x + w as i32 <= wide {
            if let Some(src) = line.get(x as usize..x as usize + w) {
                for (d, &s) in row.iter_mut().zip(src) {
                    *d = s as i32;
                }
                continue;
            }
        }
        for (k, d) in row.iter_mut().enumerate().take(w) {
            let xx = x.saturating_add(k as i32).clamp(0, wide - 1) as usize;
            *d = line.get(xx).map_or(0, |&s| s as i32);
        }
    }
}

/// The six-tap half-sample filter (8-241), unrounded, over six rows or columns.
#[inline(always)]
fn tap6<const W: usize>(v: [&[i32]; 6]) -> [i32; W] {
    let v = v.map(|r| &r[..W]);
    core::array::from_fn(|x| {
        let far = v[0][x] + v[5][x];
        let mid = v[1][x] + v[4][x];
        let near = v[2][x] + v[3][x];
        far - 5 * mid + 20 * near
    })
}

/// Quarter-sample luma (8.4.2.2.1) of a block `W` samples wide.
fn luma_block<const W: usize>(win: &Window, p: &[u16], stride: usize, out: &mut [u16]) {
    let h = win.block.1;
    let (mx, my) = win.mv;
    let (fx, fy) = (mx & 3, my & 3);
    let at = (
        win.at.0 as i32 + (mx >> 2) - 2,
        win.at.1 as i32 + (my >> 2) - 2,
    );
    let mut t = [[0i32; 21]; 21];
    patch(win.size, p, stride, at, (W + 5, h + 5), &mut t);
    let max = (1 << win.depth) - 1;
    let half = |v: [i32; W]| v.map(|v| ((v + 16) >> 5).clamp(0, max));
    let mean =
        |a: [i32; W], b: [i32; W]| -> [i32; W] { core::array::from_fn(|x| (a[x] + b[x] + 1) >> 1) };
    // For row `y` of the block: full samples, the half samples between them, those
    // below them, and the ones in the middle. `dx`, `dy` pick a neighbour.
    let full = |y: usize, dx: usize| -> [i32; W] {
        let r = &t[y + 2][2 + dx..][..W];
        core::array::from_fn(|x| r[x])
    };
    let raw_across = |r: &[i32; 21]| tap6::<W>(core::array::from_fn(|k| &r[k..]));
    let across = |y: usize| half(raw_across(&t[y + 2]));
    let down = |y: usize, dx: usize| half(tap6::<W>(core::array::from_fn(|k| &t[y + k][2 + dx..])));
    let mut mid = [[0i32; W]; 21];
    if (fx == 2 && fy != 0) || (fy == 2 && fx != 0) {
        for (m, r) in mid.iter_mut().zip(&t).take(h + 5) {
            *m = raw_across(r);
        }
    }
    let middle = |y: usize| {
        tap6::<W>(core::array::from_fn(|k| &mid[y + k][..]))
            .map(|v| ((v + 512) >> 10).clamp(0, max))
    };
    let (right, below) = ((fx == 3) as usize, (fy == 3) as usize);
    for (y, row) in out.chunks_exact_mut(W).enumerate().take(h) {
        let v = match (fx, fy) {
            (0, 0) => full(y, 0),
            (2, 0) => across(y),
            (0, 2) => down(y, 0),
            (2, 2) => middle(y),
            (_, 0) => mean(full(y, right), across(y)),
            (0, _) => mean(full(y + below, 0), down(y, 0)),
            (2, _) => mean(middle(y), across(y + below)),
            (_, 2) => mean(middle(y), down(y, right)),
            _ => mean(across(y + below), down(y, right)),
        };
        for (o, v) in row.iter_mut().zip(v) {
            *o = v as u16;
        }
    }
}

/// Eighth-sample chroma (8.4.2.2.2) of a block `W` samples wide.
fn chroma_block<const W: usize>(win: &Window, p: &[u16], stride: usize, out: &mut [u16]) {
    let h = win.block.1;
    let (mx, my) = win.mv;
    let (fx, fy) = (mx & 7, my & 7);
    let at = (win.at.0 as i32 + (mx >> 3), win.at.1 as i32 + (my >> 3));
    let mut t = [[0i32; 9]; 9];
    patch(win.size, p, stride, at, (W + 1, h + 1), &mut t);
    let across = |r: &[i32; 9]| -> [i32; W] {
        let (a, b) = (&r[..W], &r[1..][..W]);
        core::array::from_fn(|x| (8 - fx) * a[x] + fx * b[x])
    };
    let mut top = across(&t[0]);
    for (row, next) in out.chunks_exact_mut(W).zip(&t[1..]).take(h) {
        let low = across(next);
        for ((o, a), b) in row.iter_mut().zip(top).zip(low) {
            *o = (((8 - fy) * a + fy * b + 32) >> 6) as u16;
        }
        top = low;
    }
}

/// 4x4 and 8x8 directional prediction (8.3.1.2, 8.3.2.2) over one run of
/// neighbours: left column bottom to top, corner, top row. `N` is the block size.
fn directional<const N: usize>(mode: u8, top: &[i32], left: &[i32], corner: i32, out: &mut [i32]) {
    // Position 0 is the corner, -1.. the left column downwards, 1.. the top row.
    let at = |i: i32| -> i32 {
        match i {
            0 => corner,
            i if i > 0 => top[(i as usize - 1).min(2 * N - 1)],
            i => left[(-i as usize - 1).min(N - 1)],
        }
    };
    let two = |i: i32| (at(i) + at(i + 1) + 1) >> 1;
    let three = |i: i32| (at(i - 1) + 2 * at(i) + at(i + 1) + 2) >> 2;
    for y in 0..N as i32 {
        for x in 0..N as i32 {
            out[(y * N as i32 + x) as usize] = match mode {
                // Diagonal down-left.
                3 => {
                    // The last sample repeats past the end of the row.
                    three(x + y + 2)
                }
                // Diagonal down-right.
                4 => three(x - y),
                // Vertical-right.
                5 => match 2 * x - y {
                    z if z >= 0 && z & 1 == 0 => two(x - (y >> 1)),
                    z if z >= 0 => three(x - (y >> 1)),
                    -1 => three(0),
                    _ => three(-(y - 2 * x - 1)),
                },
                // Horizontal-down.
                6 => match 2 * y - x {
                    z if z >= 0 && z & 1 == 0 => two(-(y - (x >> 1)) - 1),
                    z if z >= 0 => three(-(y - (x >> 1))),
                    -1 => three(0),
                    _ => three(x - 2 * y - 1),
                },
                // Vertical-left.
                7 if y & 1 == 0 => two(x + (y >> 1) + 1),
                7 => three(x + (y >> 1) + 2),
                // Horizontal-up.
                _ => {
                    let z = x + 2 * y;
                    let last = 2 * N as i32 - 3;
                    let l = |i: i32| left[(i as usize).min(N - 1)];
                    let k = y + (x >> 1);
                    match z {
                        z if z > last => l(N as i32 - 1),
                        z if z == last => (l(N as i32 - 2) + 3 * l(N as i32 - 1) + 2) >> 2,
                        z if z & 1 == 0 => (l(k) + l(k + 1) + 1) >> 1,
                        _ => (l(k) + 2 * l(k + 1) + l(k + 2) + 2) >> 2,
                    }
                }
            };
        }
    }
}

/// Vertical, horizontal and DC prediction of an `N` x `N` block, else
/// [`directional`].
fn pred_square<const N: usize>(
    mode: u8,
    (top_ok, left_ok): (bool, bool),
    top: &[i32],
    left: &[i32],
    corner: i32,
    depth: u8,
    out: &mut [i32],
) {
    match mode {
        0 => out
            .chunks_exact_mut(N)
            .for_each(|r| r.copy_from_slice(&top[..N])),
        1 => out
            .chunks_exact_mut(N)
            .zip(left)
            .for_each(|(r, &l)| r.fill(l)),
        2 => {
            let n = N as i32;
            let sum = |v: &[i32]| v[..N].iter().sum::<i32>();
            out.fill(match (top_ok, left_ok) {
                (true, true) => (sum(top) + sum(left) + n) / (2 * n),
                (true, false) => (sum(top) + n / 2) / n,
                (false, true) => (sum(left) + n / 2) / n,
                _ => 1 << (depth - 1),
            });
        }
        _ => directional::<N>(mode, top, left, corner, out),
    }
}

/// Plane prediction (8.3.3.4, 8.3.4.4) of an `N` x `N` block.
fn plane<const N: usize>(top: &[i32], left: &[i32], corner: i32, depth: u8, out: &mut [u16]) {
    let half = N / 2;
    let edge = |v: &[i32]| -> i32 {
        (1..=half)
            .map(|k| {
                let far = if k == half { corner } else { v[half - 1 - k] };
                k as i32 * (v[half - 1 + k] - far)
            })
            .sum()
    };
    let slope = |s: i32| {
        if N == 16 {
            (5 * s + 32) >> 6
        } else {
            (34 * s + 32) >> 6
        }
    };
    let (b, c) = (slope(edge(top)), slope(edge(left)));
    let a = 16 * (left[N - 1] + top[N - 1]);
    let mid = half as i32 - 1;
    for (i, o) in out.iter_mut().enumerate() {
        let (x, y) = ((i % N) as i32, (i / N) as i32);
        *o = clip((a + b * (x - mid) + c * (y - mid) + 16) >> 5, depth);
    }
}

/// One pass of the 4x4 inverse transform (8.5.12.2). Sums wrap: only a damaged
/// stream gets there.
#[inline(always)]
fn idct4(v: [i32; 4]) -> [i32; 4] {
    let (e, f) = (v[0].wrapping_add(v[2]), v[0].wrapping_sub(v[2]));
    let g = (v[1] >> 1).wrapping_sub(v[3]);
    let h = v[1].wrapping_add(v[3] >> 1);
    [
        e.wrapping_add(h),
        f.wrapping_add(g),
        f.wrapping_sub(g),
        e.wrapping_sub(h),
    ]
}

/// One pass of the 8x8 inverse transform (8.5.13.2).
#[inline(always)]
fn idct8(v: [i32; 8]) -> [i32; 8] {
    let add = i32::wrapping_add;
    let sub = i32::wrapping_sub;
    let a = [
        add(v[0], v[4]),
        sub(sub(sub(v[5], v[3]), v[7]), v[7] >> 1),
        sub(v[0], v[4]),
        sub(sub(add(v[1], v[7]), v[3]), v[3] >> 1),
        sub(v[2] >> 1, v[6]),
        add(add(sub(v[7], v[1]), v[5]), v[5] >> 1),
        add(v[2], v[6] >> 1),
        add(add(add(v[3], v[5]), v[1]), v[1] >> 1),
    ];
    let b = [
        add(a[0], a[6]),
        add(a[1], a[7] >> 2),
        add(a[2], a[4]),
        add(a[3], a[5] >> 2),
        sub(a[2], a[4]),
        sub(a[3] >> 2, a[5]),
        sub(a[0], a[6]),
        sub(a[7], a[1] >> 2),
    ];
    [
        add(b[0], b[7]),
        add(b[2], b[5]),
        add(b[4], b[3]),
        add(b[6], b[1]),
        sub(b[6], b[1]),
        sub(b[4], b[3]),
        sub(b[2], b[5]),
        sub(b[0], b[7]),
    ]
}

/// Adds an `N` x `N` residual to the prediction.
fn add_block<const N: usize>(
    res: &[i32],
    pred: &[u16],
    (po, ps): Spot,
    rec: &mut [u16],
    (ro, rs): Spot,
    depth: u8,
) {
    for (r, row) in res.chunks_exact(N).enumerate() {
        let p = &pred[po + r * ps..][..N];
        let d = &mut rec[ro + r * rs..][..N];
        for ((d, &p), &v) in d.iter_mut().zip(p).zip(row) {
            *d = clip((v.wrapping_add(32) >> 6).wrapping_add(p as i32), depth);
        }
    }
}

/// Filters one line of samples across an edge (8.7.2.3, 8.7.2.4). `step` is the
/// distance between them.
#[inline]
fn filter_line<const LUMA: bool>(
    p: &mut [u16],
    q0: usize,
    step: usize,
    bs: u8,
    e: EdgeQp,
    depth: u8,
) {
    let (alpha, beta, tc) = edge_thresholds(e.qp, e.oa, e.ob);
    let scale = depth - 8;
    let (alpha, beta) = (alpha << scale, beta << scale);
    let reach = if LUMA { 4 } else { 2 };
    if bs == 0 || q0 < reach * step || q0 + (reach - 1) * step >= p.len() {
        return;
    }
    let at = |i: i32| p[(q0 as i32 + i * step as i32) as usize] as i32;
    let (p1, p0, s0, s1) = (at(-2), at(-1), at(0), at(1));
    if (p0 - s0).abs() >= alpha || (p1 - p0).abs() >= beta || (s1 - s0).abs() >= beta {
        return;
    }
    // New values from 3 samples before the edge to 3 after it.
    let mut new = [None; 6];
    if LUMA {
        let (p2, s2) = (at(-3), at(2));
        let (near_p, near_q) = ((p2 - p0).abs() < beta, (s2 - s0).abs() < beta);
        if bs < 4 {
            let tc0 = tc[bs as usize - 1] << scale;
            let t = tc0 + near_p as i32 + near_q as i32;
            let d = (((s0 - p0) * 4 + (p1 - s1) + 4) >> 3).clamp(-t, t);
            (new[2], new[3]) = (Some(p0 + d), Some(s0 - d));
            let mid = (p0 + s0 + 1) >> 1;
            if near_p {
                new[1] = Some(p1 + ((p2 + mid - 2 * p1) >> 1).clamp(-tc0, tc0));
            }
            if near_q {
                new[4] = Some(s1 + ((s2 + mid - 2 * s1) >> 1).clamp(-tc0, tc0));
            }
        } else {
            let flat = (p0 - s0).abs() < (alpha >> 2) + 2;
            if flat && near_p {
                new[2] = Some((p2 + 2 * p1 + 2 * p0 + 2 * s0 + s1 + 4) >> 3);
                new[1] = Some((p2 + p1 + p0 + s0 + 2) >> 2);
                new[0] = Some((2 * at(-4) + 3 * p2 + p1 + p0 + s0 + 4) >> 3);
            } else {
                new[2] = Some((2 * p1 + p0 + s1 + 2) >> 2);
            }
            if flat && near_q {
                new[3] = Some((p1 + 2 * p0 + 2 * s0 + 2 * s1 + s2 + 4) >> 3);
                new[4] = Some((p0 + s0 + s1 + s2 + 2) >> 2);
                new[5] = Some((2 * at(3) + 3 * s2 + s1 + s0 + p0 + 4) >> 3);
            } else {
                new[3] = Some((2 * s1 + s0 + p1 + 2) >> 2);
            }
        }
    } else if bs < 4 {
        let t = (tc[bs as usize - 1] << scale) + 1;
        let d = (((s0 - p0) * 4 + (p1 - s1) + 4) >> 3).clamp(-t, t);
        (new[2], new[3]) = (Some(p0 + d), Some(s0 - d));
    } else {
        new[2] = Some((2 * p1 + p0 + s1 + 2) >> 2);
        new[3] = Some((2 * s1 + s0 + p1 + 2) >> 2);
    }
    for (i, v) in new.into_iter().enumerate() {
        if let Some(v) = v {
            p[q0 + i * step - 3 * step] = clip(v, depth);
        }
    }
}

/// [`filter_line`] for all `N` lines of an edge at once: 16 of luma or 8 of chroma.
/// Every line computes every case and keeps the one that applies, which makes the
/// edge a few vector operations per step. `N / 4` lines share a strength.
#[inline]
fn filter_edge<const N: usize, const LUMA: bool>(
    p: &mut [u16],
    (q0, stride): Spot,
    dir: EdgeDir,
    bs: [u8; 4],
    e: EdgeQp,
    depth: u8,
) {
    let (across, along) = match dir {
        EdgeDir::Vertical => (1, stride),
        EdgeDir::Horizontal => (stride, 1),
    };
    let (alpha, beta, tc) = edge_thresholds(e.qp, e.oa, e.ob);
    let scale = depth - 8;
    let (alpha, beta, max) = (alpha << scale, beta << scale, (1 << depth) - 1);
    // Samples read on each side of the edge.
    let reach = if LUMA { 4 } else { 2 };
    let Some(first) = q0.checked_sub(reach * across) else {
        return;
    };
    let end = first + (2 * reach - 1) * across + (N - 1) * along;
    if alpha == 0 || beta == 0 || end >= p.len() {
        return;
    }
    // `v[k]` is the k-th sample across the edge, of every line. The edge lies
    // between `reach - 1` and `reach`.
    let mut v = [[0i32; N]; 8];
    for (k, v) in v.iter_mut().enumerate().take(2 * reach) {
        let at = first + k * across;
        if along == 1 {
            for (v, &s) in v.iter_mut().zip(&p[at..][..N]) {
                *v = s as i32;
            }
        } else {
            for (v, &s) in v.iter_mut().zip(p[at..].iter().step_by(along)) {
                *v = s as i32;
            }
        }
    }
    let [p1, p0, s0, s1] = [v[reach - 2], v[reach - 1], v[reach], v[reach + 1]];
    let on: [bool; N] = core::array::from_fn(|i| {
        (bs[i * 4 / N] != 0)
            & ((p0[i] - s0[i]).abs() < alpha)
            & ((p1[i] - p0[i]).abs() < beta)
            & ((s1[i] - s0[i]).abs() < beta)
    });
    if !on.contains(&true) {
        return;
    }
    let pick = |c: bool, a: i32, b: i32| if c { a } else { b };
    let tc0: [i32; N] = core::array::from_fn(|i| match bs[i * 4 / N] {
        b @ 1..=3 => tc[b as usize - 1] << scale,
        _ => 0,
    });
    let strong = bs[0] == 4;
    if !LUMA {
        for i in 0..N {
            let t = tc0[i] + 1;
            let d = (((s0[i] - p0[i]) * 4 + (p1[i] - s1[i]) + 4) >> 3).clamp(-t, t);
            let a = pick(strong, (2 * p1[i] + p0[i] + s1[i] + 2) >> 2, p0[i] + d);
            let b = pick(strong, (2 * s1[i] + s0[i] + p1[i] + 2) >> 2, s0[i] - d);
            v[1][i] = pick(on[i], a, p0[i]).clamp(0, max);
            v[2][i] = pick(on[i], b, s0[i]).clamp(0, max);
        }
    } else {
        let [p3, p2, _, _, _, _, s2, s3] = v;
        for i in 0..N {
            let (p3, p2, p1, p0) = (p3[i], p2[i], p1[i], p0[i]);
            let (s0, s1, s2, s3) = (s0[i], s1[i], s2[i], s3[i]);
            let (near_p, near_s) = ((p2 - p0).abs() < beta, (s2 - s0).abs() < beta);
            let c = tc0[i];
            let t = c + near_p as i32 + near_s as i32;
            let d = (((s0 - p0) * 4 + (p1 - s1) + 4) >> 3).clamp(-t, t);
            let mid = (p0 + s0 + 1) >> 1;
            let weak = [
                p2,
                p1 + pick(near_p, ((p2 + mid - 2 * p1) >> 1).clamp(-c, c), 0),
                p0 + d,
                s0 - d,
                s1 + pick(near_s, ((s2 + mid - 2 * s1) >> 1).clamp(-c, c), 0),
                s2,
            ];
            let flat = (p0 - s0).abs() < (alpha >> 2) + 2;
            let (fp, fs) = (flat & near_p, flat & near_s);
            let hard = [
                pick(fp, (2 * p3 + 3 * p2 + p1 + p0 + s0 + 4) >> 3, p2),
                pick(fp, (p2 + p1 + p0 + s0 + 2) >> 2, p1),
                pick(
                    fp,
                    (p2 + 2 * p1 + 2 * p0 + 2 * s0 + s1 + 4) >> 3,
                    (2 * p1 + p0 + s1 + 2) >> 2,
                ),
                pick(
                    fs,
                    (p1 + 2 * p0 + 2 * s0 + 2 * s1 + s2 + 4) >> 3,
                    (2 * s1 + s0 + p1 + 2) >> 2,
                ),
                pick(fs, (p0 + s0 + s1 + s2 + 2) >> 2, s1),
                pick(fs, (2 * s3 + 3 * s2 + s1 + s0 + p0 + 4) >> 3, s2),
            ];
            let old = [p2, p1, p0, s0, s1, s2];
            for k in 0..6 {
                let new = pick(strong, hard[k], weak[k]);
                v[k + 1][i] = pick(on[i], new, old[k]).clamp(0, max);
            }
        }
    }
    for (k, v) in v.iter().enumerate().take(2 * reach - 1).skip(1) {
        let at = first + k * across;
        if along == 1 {
            for (s, &v) in p[at..][..N].iter_mut().zip(v) {
                *s = v as u16;
            }
        } else {
            for (s, &v) in p[at..].iter_mut().step_by(along).zip(v) {
                *s = v as u16;
            }
        }
    }
}

/// Widens neighbours for the prediction equations.
fn wide<const N: usize>(v: &[u16; N]) -> [i32; N] {
    v.map(i32::from)
}

impl Sample for u16 {
    const DEEP: bool = true;

    #[inline(always)]
    fn from_i32(v: i32) -> Self {
        v.clamp(0, u16::MAX as i32) as u16
    }
    #[inline(always)]
    fn i32(self) -> i32 {
        self as i32
    }

    fn pcm(r: &mut BitReader, depth: [u8; 2], out: &mut [Self; 384]) -> Result<(), OutOfData> {
        for (i, s) in out.iter_mut().enumerate() {
            *s = r.read_bits(depth[(i >= 256) as usize] as u32)? as u16;
        }
        Ok(())
    }

    fn mc_luma(win: &Window, p: &[u16], stride: usize, out: &mut [u16]) {
        // Constant widths, so that the rows are vector loops.
        match win.block.0 {
            16 => luma_block::<16>(win, p, stride, out),
            8 => luma_block::<8>(win, p, stride, out),
            _ => luma_block::<4>(win, p, stride, out),
        }
    }

    fn mc_chroma(win: &Window, p: [&[u16]; 2], stride: usize, out: [&mut [u16]; 2]) {
        for (p, out) in p.into_iter().zip(out) {
            match win.block.0 {
                8 => chroma_block::<8>(win, p, stride, out),
                4 => chroma_block::<4>(win, p, stride, out),
                _ => chroma_block::<2>(win, p, stride, out),
            }
        }
    }

    fn blend(a: &mut [u16], b: &[u16], k: Option<BiW>, depth: u8) {
        blend_any(a, b, k, depth);
    }
    fn weigh(p: &mut [u16], wo: (i32, i32), d: i32, depth: u8) {
        weigh_any(p, wo, d, depth);
    }

    fn pred4(mode: u8, n: &Near<u16, 8, 4>, depth: u8) -> [u16; 16] {
        let mut out = [0i32; 16];
        let ok = (n.top_ok, n.left_ok);
        let (top, left) = (wide(&n.top), wide(&n.left));
        pred_square::<4>(mode, ok, &top, &left, n.corner as i32, depth, &mut out);
        out.map(|v| v as u16)
    }

    /// 8x8 prediction, with the neighbours smoothed first (8.3.2.2.1).
    fn pred8(mode: u8, n: &Near<u16, 16, 8>, depth: u8) -> [u16; 64] {
        let (t, l, c) = (wide(&n.top), wide(&n.left), n.corner as i32);
        let smooth = |v: &[i32], i: usize| {
            let before = match i {
                0 if n.corner_ok => c,
                0 => v[0],
                _ => v[i - 1],
            };
            let after = v[(i + 1).min(v.len() - 1)];
            (before + 2 * v[i] + after + 2) >> 2
        };
        let top: [i32; 16] = core::array::from_fn(|i| smooth(&t, i));
        let left: [i32; 8] = core::array::from_fn(|i| smooth(&l, i));
        let corner = match (n.top_ok, n.left_ok) {
            (true, true) => (t[0] + 2 * c + l[0] + 2) >> 2,
            (true, false) => (3 * c + t[0] + 2) >> 2,
            (false, true) => (3 * c + l[0] + 2) >> 2,
            _ => c,
        };
        let mut out = [0i32; 64];
        let ok = (n.top_ok, n.left_ok);
        pred_square::<8>(mode, ok, &top, &left, corner, depth, &mut out);
        out.map(|v| v as u16)
    }

    fn pred16(mode: I16Mode, n: &Near<u16, 16, 16>, depth: u8) -> [u16; 256] {
        let (top, left) = (wide(&n.top), wide(&n.left));
        if mode == I16Mode::Plane {
            let mut out = [0u16; 256];
            plane::<16>(&top, &left, n.corner as i32, depth, &mut out);
            return out;
        }
        let mut out = [0i32; 256];
        let ok = (n.top_ok, n.left_ok);
        pred_square::<16>(mode as u8, ok, &top, &left, 0, depth, &mut out);
        out.map(|v| v as u16)
    }

    fn pred_chroma(mode: u8, n: &Near<u16, 8, 8>, depth: u8) -> [u16; 64] {
        let (top, left) = (wide(&n.top), wide(&n.left));
        let mut out = [0u16; 64];
        match mode {
            1 => {
                for (r, &l) in out.chunks_exact_mut(8).zip(&n.left) {
                    r.fill(l);
                }
            }
            2 => out
                .chunks_exact_mut(8)
                .for_each(|r| r.copy_from_slice(&n.top)),
            3 => plane::<8>(&top, &left, n.corner as i32, depth, &mut out),
            _ => {
                // Each 4x4 block has its own mean; the two off the diagonal prefer
                // one side (8.3.4.1 to 8.3.4.3).
                for k in 0..4 {
                    let (bx, by) = (k & 1, k >> 1);
                    let t = n.top_ok.then(|| top[4 * bx..][..4].iter().sum::<i32>());
                    let l = n.left_ok.then(|| left[4 * by..][..4].iter().sum::<i32>());
                    let one = |s: i32| (s + 2) >> 2;
                    let v = match (bx, by, t, l) {
                        (1, 0, Some(t), _) => one(t),
                        (0, 1, _, Some(l)) => one(l),
                        (_, _, Some(t), Some(l)) => (t + l + 4) >> 3,
                        (_, _, Some(s), None) | (_, _, None, Some(s)) => one(s),
                        _ => 1 << (depth - 1),
                    };
                    for y in 0..4 {
                        out[(4 * by + y) * 8 + 4 * bx..][..4].fill(v as u16);
                    }
                }
            }
        }
        out
    }

    fn add4<const AC: bool>(
        scan: &[i32; 16],
        q: &Dq4,
        dc: i32,
        pred: &[u16],
        ps: Spot,
        rec: &mut [u16],
        rs: Spot,
        depth: u8,
    ) {
        let mut m = [0i32; 16];
        let first = AC as usize;
        for k in first..16 {
            let at = ZIG4[k];
            let v = scan[k - first].wrapping_mul(q.ls[at]);
            m[at] = v.wrapping_add(q.add) >> q.sr;
        }
        if AC {
            m[0] = dc;
        }
        for r in m.chunks_exact_mut(4) {
            let o = idct4([r[0], r[1], r[2], r[3]]);
            r.copy_from_slice(&o);
        }
        for x in 0..4 {
            let o = idct4([m[x], m[4 + x], m[8 + x], m[12 + x]]);
            for (y, v) in o.into_iter().enumerate() {
                m[4 * y + x] = v;
            }
        }
        add_block::<4>(&m, pred, ps, rec, rs, depth);
    }

    fn add_flat(v: i32, pred: &[u16], ps: Spot, rec: &mut [u16], rs: Spot, depth: u8) {
        add_block::<4>(&[v.wrapping_shl(6); 16], pred, ps, rec, rs, depth);
    }

    fn add8(
        levels: &[i32; 64],
        q: &Dequant8Qp,
        pred: &[u16],
        ps: Spot,
        rec: &mut [u16],
        rs: Spot,
        depth: u8,
    ) {
        let mut m = dequantize_8x8_dq(levels, q);
        for r in m.chunks_exact_mut(8) {
            let o = idct8(core::array::from_fn(|i| r[i]));
            r.copy_from_slice(&o);
        }
        for x in 0..8 {
            let o = idct8(core::array::from_fn(|y| m[8 * y + x]));
            for (y, v) in o.into_iter().enumerate() {
                m[8 * y + x] = v;
            }
        }
        add_block::<8>(&m, pred, ps, rec, rs, depth);
    }

    fn luma_edge(p: &mut [u16], at: Spot, dir: EdgeDir, bs: [u8; 4], e: EdgeQp, depth: u8) {
        filter_edge::<16, true>(p, at, dir, bs, e, depth);
    }

    fn chroma_edge(
        p: [&mut [u16]; 2],
        at: Spot,
        dir: EdgeDir,
        bs: [u8; 4],
        e: [EdgeQp; 2],
        depth: u8,
    ) {
        for (p, e) in p.into_iter().zip(e) {
            filter_edge::<8, false>(p, at, dir, bs, e, depth);
        }
    }

    fn luma_line(p: &mut [u16], q0: usize, bs: u8, e: EdgeQp, depth: u8) {
        filter_line::<true>(p, q0, 1, bs, e, depth);
    }
    fn chroma_line(p: &mut [u16], q0: usize, bs: u8, e: EdgeQp, depth: u8) {
        filter_line::<false>(p, q0, 1, bs, e, depth);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u32);
    impl Rng {
        fn below(&mut self, n: u32) -> i32 {
            self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
            ((self.0 >> 8) % n) as i32
        }
        fn samples<const N: usize>(&mut self) -> [u8; N] {
            let (base, spread) = (self.below(200), 1 + self.below(56) as u32);
            core::array::from_fn(|_| (base + self.below(spread)) as u8)
        }
    }

    fn widen<const N: usize>(v: &[u8; N]) -> [u16; N] {
        v.map(u16::from)
    }
    fn same(a: &[u8], b: &[u16]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(&a, &b)| a as u16 == b)
    }
    fn near<const T: usize, const L: usize>(
        r: &mut Rng,
        all: bool,
    ) -> (Near<u8, T, L>, Near<u16, T, L>) {
        let (top, left, corner): ([u8; T], [u8; L], _) = (r.samples(), r.samples(), r.below(256));
        let mut ok = || all || r.below(2) == 1;
        let (top_ok, left_ok) = (ok(), ok());
        // The corner only exists beside one of the sides.
        let corner_ok = all || ((top_ok || left_ok) && ok());
        let a = Near {
            top_ok,
            left_ok,
            corner_ok,
            top,
            left,
            corner: corner as u8,
        };
        let b = Near {
            top_ok,
            left_ok,
            corner_ok,
            top: widen(&top),
            left: widen(&left),
            corner: corner as u16,
        };
        (a, b)
    }

    /// At 8 bits the 16-bit kernels must do what the 8-bit ones do.
    #[test]
    fn prediction_matches_the_8_bit_kernels() {
        let r = &mut Rng(1);
        for round in 0..3000u32 {
            // DC takes any neighbours, the other modes need theirs.
            let mode = (round % 9) as u8;
            let (a, b) = near(r, mode != 2);
            assert!(
                same(&u8::pred4(mode, &a, 8), &u16::pred4(mode, &b, 8)),
                "4x4 {mode}"
            );
            let (a, b) = near(r, mode != 2);
            assert!(
                same(&u8::pred8(mode, &a, 8), &u16::pred8(mode, &b, 8)),
                "8x8 {mode}"
            );
            let mode = I16Mode::from_id(round % 4);
            let (a, b) = near(r, mode != I16Mode::Dc);
            let same16 = same(&u8::pred16(mode, &a, 8), &u16::pred16(mode, &b, 8));
            assert!(same16, "16x16 {mode:?}");
            let mode = (round % 4) as u8;
            let (a, b) = near(r, mode != 0);
            let same_c = same(
                &u8::pred_chroma(mode, &a, 8),
                &u16::pred_chroma(mode, &b, 8),
            );
            assert!(same_c, "chroma {mode}");
        }
    }

    #[test]
    fn motion_matches_the_8_bit_kernels() {
        let r = &mut Rng(2);
        let (w, h) = (48usize, 48usize);
        for pad in [crate::LPAD, crate::CPAD] {
            let src: Vec<u8> = (0..w * h).map(|_| r.below(256) as u8).collect();
            let deep: Vec<u16> = src.iter().map(|&v| v as u16).collect();
            let a = pad_rows(&mut Vec::new(), (w, h, pad), |y| &src[y * w..][..w]);
            let b = pad_rows(&mut Vec::new(), (w, h, pad), |y| &deep[y * w..][..w]);
            let stride = w + 2 * pad;
            for _ in 0..4000 {
                let k = if pad == crate::LPAD { 4 } else { 2 };
                let block = (k << r.below(3), k << r.below(3));
                let win = Window {
                    size: (w, h, pad),
                    at: (
                        r.below((w - block.0 + 1) as u32) as usize,
                        r.below((h - block.1 + 1) as u32) as usize,
                    ),
                    block,
                    mv: (r.below(600) - 300, r.below(600) - 300),
                    depth: 8,
                };
                let n = block.0 * block.1;
                let (mut x, mut y) = ([0u8; 256], [0u16; 256]);
                if pad == crate::LPAD {
                    u8::mc_luma(&win, &a, stride, &mut x[..n]);
                    u16::mc_luma(&win, &b, stride, &mut y[..n]);
                } else {
                    let (mut x2, mut y2) = ([0u8; 256], [0u16; 256]);
                    u8::mc_chroma(&win, [&a, &a], stride, [&mut x[..n], &mut x2[..n]]);
                    u16::mc_chroma(&win, [&b, &b], stride, [&mut y[..n], &mut y2[..n]]);
                }
                assert!(same(&x, &y), "{:?} {:?} {:?}", win.at, win.block, win.mv);
            }
        }
    }

    #[test]
    fn residuals_match_the_8_bit_kernels() {
        let r = &mut Rng(3);
        for _ in 0..4000 {
            let pred: [u8; 256] = r.samples();
            let deep = widen(&pred);
            let qp = r.below(52) as u8;
            let (mut a, mut b) = ([0u8; 256], [0u16; 256]);
            let scan = core::array::from_fn(|_| (r.below(8) == 0) as i32 * (r.below(61) - 30));
            let dc = r.below(4000) - 2000;
            let (q, at) = (DequantQp::flat(qp), (33, 16));
            u8::add4::<false>(&scan, &q, 0, &pred, at, &mut a, at, 8);
            u16::add4::<false>(&scan, &q, 0, &deep, at, &mut b, at, 8);
            assert!(same(&a, &b), "4x4 qp {qp}");
            u8::add4::<true>(&scan, &q, dc, &pred, at, &mut a, at, 8);
            u16::add4::<true>(&scan, &q, dc, &deep, at, &mut b, at, 8);
            assert!(same(&a, &b), "4x4 AC qp {qp}");
            u8::add_flat(dc >> 4, &pred, at, &mut a, at, 8);
            u16::add_flat(dc >> 4, &deep, at, &mut b, at, 8);
            assert!(same(&a, &b), "flat");
            let levels = core::array::from_fn(|_| (r.below(16) == 0) as i32 * (r.below(61) - 30));
            let q = Dequant8Qp::build(qp, &[16; 64]);
            u8::add8(&levels, &q, &pred, at, &mut a, at, 8);
            u16::add8(&levels, &q, &deep, at, &mut b, at, 8);
            assert!(same(&a, &b), "8x8 qp {qp}");
        }
    }

    #[test]
    fn the_loop_filter_matches_the_8_bit_kernels() {
        let r = &mut Rng(4);
        for round in 0..4000 {
            let src: [u8; 1024] = r.samples();
            let (mut a, mut b) = (src, widen(&src));
            let dir = [EdgeDir::Vertical, EdgeDir::Horizontal][round % 2];
            let bs = match r.below(4) {
                0 => [4; 4],
                _ => core::array::from_fn(|_| r.below(4) as u8),
            };
            let e = EdgeQp {
                qp: r.below(52),
                oa: r.below(13) - 6,
                ob: r.below(13) - 6,
            };
            let at = (8 * 32 + 8, 32);
            u8::luma_edge(&mut a, at, dir, bs, e, 8);
            u16::luma_edge(&mut b, at, dir, bs, e, 8);
            assert!(same(&a, &b), "luma {dir:?} {bs:?}");
            let (mut a2, mut b2) = (a, b);
            u8::chroma_edge([&mut a, &mut a2], at, dir, bs, [e; 2], 8);
            u16::chroma_edge([&mut b, &mut b2], at, dir, bs, [e; 2], 8);
            assert!(same(&a, &b) && same(&a2, &b2), "chroma {dir:?} {bs:?}");
        }
    }

    /// Beyond 8 bits, the whole-edge filter against the one-line filter.
    #[test]
    fn whole_edges_match_single_lines() {
        let r = &mut Rng(6);
        for round in 0..6000 {
            let depth = 8 + r.below(7) as u8;
            let (top, spread) = (1 << depth, 1 + r.below(40 << (depth - 8)) as u32);
            let base = r.below((top - spread as i32).max(1) as u32);
            let src: [u16; 1024] =
                core::array::from_fn(|_| (base + r.below(spread)).min(top - 1) as u16);
            let dir = [EdgeDir::Vertical, EdgeDir::Horizontal][round % 2];
            let (across, along) = [(1, 32), (32, 1)][round % 2];
            let bs = match r.below(4) {
                0 => [4; 4],
                _ => core::array::from_fn(|_| r.below(4) as u8),
            };
            let e = EdgeQp {
                qp: r.below(52),
                oa: r.below(13) - 6,
                ob: r.below(13) - 6,
            };
            let q0 = 8 * 32 + 8;
            let (mut a, mut b) = (src, src);
            u16::luma_edge(&mut a, (q0, 32), dir, bs, e, depth);
            for i in 0..16 {
                filter_line::<true>(&mut b, q0 + i * along, across, bs[i / 4], e, depth);
            }
            assert!(a == b, "luma {dir:?} {bs:?} depth {depth}");
            let mut c = a;
            u16::chroma_edge([&mut a, &mut c], (q0, 32), dir, bs, [e; 2], depth);
            for i in 0..8 {
                filter_line::<false>(&mut b, q0 + i * along, across, bs[i / 2], e, depth);
            }
            assert!(a == b, "chroma {dir:?} {bs:?} depth {depth}");
        }
    }

    #[test]
    fn weights_match_the_8_bit_kernels() {
        let r = &mut Rng(5);
        for _ in 0..4000 {
            let (x, y): ([u8; 64], [u8; 64]) = (r.samples(), r.samples());
            let d = r.below(8);
            let k = match r.below(3) {
                0 => None,
                1 => {
                    let w1 = r.below(193) - 64;
                    Some(BiW {
                        w0: 64 - w1,
                        w1,
                        o: 0,
                        d: 5,
                    })
                }
                _ => Some(BiW {
                    w0: r.below(256) - 128,
                    w1: r.below(256) - 128,
                    o: r.below(256) - 128,
                    d,
                }),
            };
            let (mut a, mut b) = (x, widen(&x));
            u8::blend(&mut a, &y, k, 8);
            u16::blend(&mut b, &widen(&y), k, 8);
            assert!(same(&a, &b));
            let wo = (r.below(256) - 128, r.below(256) - 128);
            u8::weigh(&mut a, wo, d, 8);
            u16::weigh(&mut b, wo, d, 8);
            assert!(same(&a, &b));
        }
    }
}
