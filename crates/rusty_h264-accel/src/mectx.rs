//! H-14 R3: `MeCtx` — the per-search motion-estimation evaluation context.
//!
//! The reconciliation (WHYS H-14 R2) measured ~23 ns/eval of GLUE around a
//! 16-18 ns SATD kernel: per-candidate slice re-derivation, bounds asserts,
//! phase match ladder, wrapper hops. This context collects that chain: the
//! plane geometry is validated ONCE at construction, the source block's share of
//! the transform is done ONCE ([`SatdSource`]), and `eval` does only integer bounds,
//! a phase pick, one offset multiply, and the kernel call.
//!
//! The `unsafe` stays quarantined in this crate; the encoder remains
//! `#![forbid(unsafe_code)]`. Every value returned is EXACTLY what the safe
//! path computes (`Σ|H·d|`, against one plane for full/half phases and against
//! the rounded average of two for quarter phases), so an eval served here instead of there cannot change
//! the bitstream — pinned by `mectx_matches_safe_path`.

use crate::SatdSource;

/// Plane indices into [`MeCtx::planes`].
const PF: usize = 0;
const PH: usize = 1;
const PV: usize = 2;
const PC: usize = 3;

pub struct MeCtx<'a> {
    planes: [&'a [u8]; 4], // f, h, v, c — each pw×ph, stride == pw
    /// What an operand's displacement code adds to a plane offset: nothing, one
    /// sample right, one row down.
    shift: [usize; 4],
    stride: usize,
    /// Valid top-left range for a candidate's padded plane position, precomputed
    /// with the same `+1` slack the safe `hpel_ref`/`hpel_qpel_refs` guards use
    /// (the quarter phases read one sample past the block on either axis).
    px_max: u32,
    py_max: u32,
    /// The block's own position in the padded planes, in quarter samples.
    qx: i32,
    qy: i32,
    /// The source block. INVARIANT: loaded.
    tr: &'a SatdSource,
}

/// The two operands of every phase, at `(mvx & 3) | (mvy & 3) << 2`: plane A, plane B,
/// and each one's index into [`MeCtx::shift`]. One plane twice: a full- or half-pel
/// phase, read in place. The rest is the spec's `(a+b+1)>>1` of two planes, the
/// operand table of `hpel_qpel_refs`.
const PHASES: [[u8; 4]; 16] = {
    let (f, h, v, c) = (PF as u8, PH as u8, PV as u8, PC as u8);
    [
        [f, f, 0, 0], [f, h, 0, 0], [h, h, 0, 0], [f, h, 1, 0],
        [f, v, 0, 0], [h, v, 0, 0], [h, c, 0, 0], [h, v, 0, 1],
        [v, v, 0, 0], [v, c, 0, 0], [c, c, 0, 0], [v, c, 1, 0],
        [f, v, 2, 0], [h, v, 2, 0], [h, c, 2, 0], [h, v, 2, 1],
    ]
};

impl<'a> MeCtx<'a> {
    /// Validates the whole search geometry once. Returns `None` when `tr` is not
    /// loaded (no AVX2, an uncovered shape) or any slice is short — the caller
    /// then uses the safe per-eval path for the entire search.
    pub fn new(
        tr: &'a SatdSource,
        f: &'a [u8],
        h_pl: &'a [u8],
        v: &'a [u8],
        c: &'a [u8],
        stride: usize,
        pad: usize,
        pw: usize,
        ph: usize,
        lx: usize,
        ly: usize,
    ) -> Option<Self> {
        let (w, h) = tr.shape()?;
        if stride != pw {
            return None;
        }
        let need = pw.checked_mul(ph)?;
        if f.len() < need || h_pl.len() < need || v.len() < need || c.len() < need {
            return None;
        }
        // px/py are padded-plane coordinates of the candidate's top-left sample;
        // the +1 covers the quarter phases' shifted operand (offset 1 or stride).
        // Every length is tested below against 2^24 before a result is used, so
        // neither these nor the quarter-sample positions wrap.
        let px_max = (pw as isize).wrapping_sub(w as isize).wrapping_sub(1);
        let py_max = (ph as isize).wrapping_sub(h as isize).wrapping_sub(1);
        if px_max < 0 || py_max < 0 || pw.max(ph).max(lx).max(ly).max(pad) > 1 << 24 {
            return None;
        }
        Some(MeCtx {
            planes: [f, h_pl, v, c],
            shift: [0, 1, stride, 0],
            stride,
            px_max: px_max as u32,
            py_max: py_max as u32,
            qx: (lx.wrapping_add(pad) as i32) << 2,
            qy: (ly.wrapping_add(pad) as i32) << 2,
            tr,
        })
    }

    /// SATD distortion of candidate `(mvx, mvy)` (quarter-pel units) — the exact
    /// value the safe dispatch computes — or `None` when the candidate leaves the
    /// validated window (caller falls back; identical value there too).
    #[inline]
    pub fn eval(&self, mvx: i32, mvy: i32) -> Option<u32> {
        let (x, y) = (self.qx.wrapping_add(mvx), self.qy.wrapping_add(mvy));
        // A negative position is a huge unsigned one.
        let (px, py) = ((x >> 2) as u32, (y >> 2) as u32);
        if px > self.px_max || py > self.py_max {
            return None;
        }
        // INVARIANT: at most `pw * ph` by the window test, which `new` formed checked.
        let base = crate::rows::off(py as usize, self.stride).wrapping_add(px as usize);
        let [pa, pb, da, db] = PHASES[(x & 3 | (y & 3) << 2) as usize];
        // SAFETY: an operand block starts at most one sample right of or one row below
        // `base`; that, `(h-1)·stride + w` and the slack are inside every plane by the
        // constructor's `pw·ph` length check together with the window test above. The
        // constructor took the block's shape from the loaded `tr`.
        Some(unsafe {
            let at = |p: u8, d: u8| {
                let plane = self.planes[p as usize & 3];
                plane.as_ptr().add(base.wrapping_add(self.shift[d as usize & 3]))
            };
            if pa == pb {
                self.tr.one(at(pa, 0), self.stride)
            } else {
                self.tr.one_avg(at(pa, da), at(pb, db), self.stride)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every phase, shape and window edge against the definition: the operands of
    /// `hpel_qpel_refs`, averaged with rounding, scored by the scalar-checked kernels.
    #[test]
    fn mectx_matches_safe_path() {
        let (cw, ch, pad) = (48usize, 32usize, 32usize);
        let (pw, ph) = (cw + 2 * pad, ch + 2 * pad);
        let mut s = 0x2545_f491u32;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            (s >> 11) as u8
        };
        let src: Vec<u8> = (0..cw * ch).map(|_| next()).collect();
        let planes: [Vec<u8>; 4] = core::array::from_fn(|_| (0..pw * ph).map(|_| next()).collect());
        let [f, h, v, c] = &planes;
        // (plane A, right, down), (plane B, right, down) by (mvx & 3, mvy & 3).
        type Op<'a> = (&'a [u8], usize, usize);
        let ops = |fx: i32, fy: i32| -> (Op<'_>, Op<'_>) {
            match (fx, fy) {
                (0, 0) => ((f, 0, 0), (f, 0, 0)),
                (2, 0) => ((h, 0, 0), (h, 0, 0)),
                (0, 2) => ((v, 0, 0), (v, 0, 0)),
                (2, 2) => ((c, 0, 0), (c, 0, 0)),
                (1, 0) => ((f, 0, 0), (h, 0, 0)),
                (3, 0) => ((f, 1, 0), (h, 0, 0)),
                (0, 1) => ((f, 0, 0), (v, 0, 0)),
                (0, 3) => ((f, 0, 1), (v, 0, 0)),
                (1, 1) => ((h, 0, 0), (v, 0, 0)),
                (3, 1) => ((h, 0, 0), (v, 1, 0)),
                (1, 3) => ((h, 0, 1), (v, 0, 0)),
                (3, 3) => ((h, 0, 1), (v, 1, 0)),
                (2, 1) => ((h, 0, 0), (c, 0, 0)),
                (2, 3) => ((h, 0, 1), (c, 0, 0)),
                (1, 2) => ((v, 0, 0), (c, 0, 0)),
                _ => ((v, 1, 0), (c, 0, 0)),
            }
        };
        let mut served = 0;
        for (w, hh) in [(16, 16), (16, 8), (8, 16), (8, 8)] {
            for (lx, ly) in [(0usize, 0usize), (16, 8), (cw - w, ch - hh)] {
                let row = &src[ly * cw + lx..];
                let mut tr = SatdSource::new(w, hh);
                tr.load(row, cw);
                let Some(ctx) = MeCtx::new(&tr, f, h, v, c, pw, pad, pw, ph, lx, ly) else {
                    return; // no AVX2
                };
                // Under Miri: a few vectors, and those that put the block on each border.
                let edge = |l: usize, n: usize, size: usize| {
                    let last = 4 * (n as i32 - 1 - size as i32 - (l + pad) as i32);
                    [-4 * (l + pad) as i32, last, last + 1, last + 2, last + 3]
                };
                let mvys: Vec<i32> = if cfg!(miri) {
                    (-140..140).step_by(71).chain(edge(ly, ph, hh)).collect()
                } else {
                    (-140..140).collect()
                };
                for mvy in mvys {
                    let mvxs: Vec<i32> = if cfg!(miri) {
                        (-140..200).step_by(97).chain(edge(lx, pw, w)).collect()
                    } else {
                        (-140 + (mvy & 1)..200).step_by(3).collect()
                    };
                    for mvx in mvxs {
                        let px = (lx + pad) as i32 + (mvx >> 2);
                        let py = (ly + pad) as i32 + (mvy >> 2);
                        let inside = px >= 0
                            && py >= 0
                            && px as usize + w < pw
                            && py as usize + hh < ph;
                        let got = ctx.eval(mvx, mvy);
                        assert_eq!(got.is_some(), inside, "{w}x{hh} {mvx},{mvy}");
                        let Some(got) = got else { continue };
                        let ((a, ax, ay), (b, bx, by)) = ops(mvx & 3, mvy & 3);
                        let at = |x: usize, y: usize| (py as usize + y) * pw + px as usize + x;
                        let mut block = [0u8; 256];
                        for y in 0..hh {
                            for x in 0..w {
                                let (p, q) = (a[at(x + ax, y + ay)], b[at(x + bx, y + by)]);
                                block[16 * y + x] = ((p as u32 + q as u32 + 1) >> 1) as u8;
                            }
                        }
                        let want = match (w, hh) {
                            (16, 16) => crate::satd_16x16(row, cw, &block, 16),
                            (16, 8) => crate::satd_16x8(row, cw, &block, 16),
                            (8, 16) => crate::satd_8x16(row, cw, &block, 16),
                            _ => crate::satd_8x8(row, cw, &block, 16),
                        };
                        assert_eq!(got, 2 * want as u32, "{w}x{hh} {mvx},{mvy}");
                        served += 1;
                    }
                }
            }
        }
        assert!(served > if cfg!(miri) { 200 } else { 50_000 }, "{served}");
        // Vectors at the ends of the range are declined, not wrapped into the window.
        let mut tr = SatdSource::new(8, 8);
        assert!(tr.load(&src, cw));
        let ctx = MeCtx::new(&tr, f, h, v, c, pw, pad, pw, ph, 0, 0).unwrap();
        for m in [i32::MIN, i32::MIN + 5, i32::MAX, i32::MAX - 700] {
            assert_eq!(ctx.eval(m, 0), None);
            assert_eq!(ctx.eval(0, m), None);
        }
    }
}
