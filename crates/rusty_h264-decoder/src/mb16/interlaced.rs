//! Interlaced pictures: field pictures (PAFF) and macroblock-adaptive
//! frame/field frames (MBAFF), plus the few progressive tools the main path does
//! not carry (explicit weighted bi-prediction, separate Cb/Cr QP offsets).
//!
//! This is a second, self-contained macroblock decoder. Interlacing changes
//! nearly every rule the progressive one is built around (neighbours, motion
//! scaling, reference lists, scans, the loop filter), so teaching the
//! progressive loop about it would cost every progressive stream a test per
//! macroblock. Instead [`crate::Decoder`] hands a picture here only when it needs
//! it, and keeps doing so until the next IDR picture. The pixel kernels (motion
//! compensation, inverse transforms, loop filter) are the shared SIMD ones.
//!
//! Section and table numbers are those of ITU-T H.264. This file decodes
//! macroblocks; [`engine`] holds the pictures, reference lists and marking.

use super::*;
use rusty_h264_common::cabac_tables::{LAST8X8, SIG8X8};
use crate::cabac::Cabac;
use crate::sync::{Arc, Once};
use rusty_h264_common::cavlc::decode_residual_block_deep;
use rusty_h264_common::deblock::EdgeDir;
use rusty_h264_common::transform::ZIG4;
use sample::{grey, BiW, EdgeQp, Near, Sample, Window};

pub(crate) mod deep;
pub(crate) mod engine;
pub(crate) mod sample;

const TOP: usize = 0;
const BOT: usize = 1;
/// A whole frame, where `TOP` / `BOT` would name one field.
const FRM: usize = 2;
/// More than twice the widest padded plane `Sps::parse` lets through.
const MAX_STRIDE: usize = 1 << 24;
/// "No such macroblock".
const NONE: usize = usize::MAX;

/// 4x4 field scan -> raster position (Table 8-2).
const FIELD4: [usize; 16] = [0, 4, 1, 8, 12, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15];
/// 8x8 field scan -> raster position (Table 8-3).
const FIELD8: [usize; 64] = [
    0, 8, 16, 1, 9, 24, 32, 17, 2, 25, 40, 48, 56, 33, 10, 3, 18, 41, 49, 57, 26, 11, 4, 19, 34,
    42, 50, 58, 27, 12, 5, 20, 35, 43, 51, 59, 28, 13, 6, 21, 36, 44, 52, 60, 29, 14, 22, 37, 45,
    53, 61, 30, 7, 15, 38, 46, 54, 62, 23, 31, 39, 47, 55, 63,
];
/// Field scan position -> the FRAME scan position of the same coefficient: the
/// reconstruction kernels take frame-scan blocks.
const F2Z: [usize; 16] = {
    let mut t = [0usize; 16];
    let mut k = 0;
    while k < 16 {
        let mut z = 0;
        while ZIG4[z] != FIELD4[k] {
            z += 1;
        }
        t[k] = z;
        k += 1;
    }
    t
};
/// `significant_coeff_flag` ctxIdxInc of a field-coded 8x8 block (Table 9-43).
const SIG8X8_FIELD: [u8; 64] = [
    0, 1, 1, 2, 2, 3, 3, 4, 5, 6, 7, 7, 7, 8, 4, 5, 6, 9, 10, 10, 8, 11, 12, 11, 9, 9, 10, 10, 8,
    11, 12, 11, 9, 9, 10, 10, 8, 11, 12, 11, 9, 9, 10, 10, 8, 13, 13, 9, 9, 10, 10, 8, 13, 13, 9,
    9, 10, 10, 14, 14, 14, 14, 14, 14,
];
/// The 4x4 blocks (raster bits) of each 8x8 block.
const QUADS: [u16; 4] = [0x0033, 0x00CC, 0x3300, 0xCC00];

// ===========================================================================
// Pictures
// ===========================================================================

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Kind {
    #[default]
    Inter,
    I4,
    I8,
    I16,
    Pcm,
}

/// Everything later macroblocks, the loop filter and later pictures read about a
/// decoded macroblock.
#[derive(Clone, Copy)]
pub(crate) struct Mb {
    /// Number of the slice it belongs to, from 1; 0 = not decoded.
    slice: u32,
    kind: Kind,
    skip: bool,
    /// `B_Skip` or `B_Direct_16x16`.
    direct: bool,
    /// Decoded in field mode: in an MBAFF frame, or any of a field picture.
    field: bool,
    t8: bool,
    /// One motion vector and reference for the whole macroblock.
    uniform: bool,
    /// No 8x8 block is split: motion changes only between them.
    whole8: bool,
    /// Luma and chroma QP as the loop filter sees them (QP 0 for I_PCM), plus the
    /// bit-depth offset `6 * (depth - 8)`, which keeps them from going negative.
    qp: u8,
    qpc: [u8; 2],
    /// Luma bits 0..4, chroma value in bits 4..6.
    cbp: u8,
    chroma_mode: u8,
    /// Bit per 8x8 block predicted in direct mode.
    direct8: u8,
    /// Coded DC blocks: bit 1 = Intra16x16 luma, bits 7 / 8 = Cb / Cr.
    cbf_dc: u16,
    /// 4x4 luma blocks whose transform block has a coefficient (raster).
    nz: u16,
    /// Coefficient counts: luma in raster order, then Cb, then Cr.
    nnz: [u8; 24],
    /// Intra 4x4 prediction modes, raster.
    i4: [u8; 16],
    ref_idx: [[i8; 4]; 2],
    /// Identity of the picture each 8x8 block refers to (see `RefEnt::rid`).
    rid: [[i32; 4]; 2],
    mv: [[[i16; 2]; 16]; 2],
    mvd: [[[u8; 2]; 16]; 2],
}

impl Mb {
    const NEW: Mb = Mb {
        slice: 0,
        kind: Kind::Inter,
        skip: false,
        direct: false,
        field: false,
        t8: false,
        uniform: false,
        whole8: false,
        qp: 0,
        qpc: [0; 2],
        cbp: 0,
        chroma_mode: 0,
        direct8: 0,
        cbf_dc: 0,
        nz: 0,
        nnz: [0; 24],
        i4: [2; 16],
        ref_idx: [[-1; 4]; 2],
        rid: [[-1; 4]; 2],
        mv: [[[0; 2]; 16]; 2],
        mvd: [[[0; 2]; 16]; 2],
    };

    #[inline]
    fn intra(&self) -> bool {
        self.kind != Kind::Inter
    }
}

/// Edge-padded planes of a frame or a field, ready for motion compensation.
#[derive(Default)]
struct Planes<S>([Vec<S>; 3]);

/// `h` rows of `w` samples with `pad` replicated samples on every side.
/// The buffer comes from `pool` if that has one big enough.
fn pad_rows<'a, S: Sample>(
    pool: &mut Vec<Vec<S>>,
    (w, h, pad): (usize, usize, usize),
    row: impl Fn(usize) -> &'a [S],
) -> Vec<S> {
    let pw = w + 2 * pad;
    let n = pw * (h + 2 * pad);
    let spare = pool
        .iter()
        .position(|v| v.capacity() >= n && v.capacity() <= 2 * n);
    let mut out = spare.map_or_else(Vec::new, |i| pool.swap_remove(i));
    out.clear();
    out.reserve_exact(n);
    for y in 0..h + 2 * pad {
        let r = row(y.saturating_sub(pad).min(h - 1));
        let (l, e) = (
            r.first().copied().unwrap_or_default(),
            r.last().copied().unwrap_or_default(),
        );
        let n = out.len();
        out.resize(n + pad, l);
        out.extend_from_slice(r);
        out.resize(n + pw, e);
    }
    out
}

/// A decoded reference picture: a frame, or two fields sharing a frame.
pub(crate) struct Pic<S> {
    id: i32,
    /// Coded size of the frame in samples.
    cw: usize,
    ch: usize,
    /// Bits per luma and chroma sample.
    depth: [u8; 2],
    /// Padded planes of the top field, the bottom field and the frame. What was
    /// decoded is stored; the other forms are made when a slice first needs them.
    views: [Once<Planes<S>>; 3],
    /// Macroblock records, for direct prediction: of the two fields, or of the
    /// frame, as the picture was coded.
    grids: [Once<Vec<Mb>>; 3],
}

impl<S: Sample> Pic<S> {
    fn new(id: i32, cw: usize, ch: usize, depth: [u8; 2]) -> Self {
        Self {
            id,
            cw,
            ch,
            depth,
            views: [Once::new(), Once::new(), Once::new()],
            grids: [Once::new(), Once::new(), Once::new()],
        }
    }

    /// Width, height (of a frame) and padding of plane `c`.
    fn dims(&self, c: usize) -> (usize, usize, usize) {
        if c == 0 {
            (self.cw, self.ch, crate::LPAD)
        } else {
            (self.cw / 2, self.ch / 2, crate::CPAD)
        }
    }

    /// Stores the padded planes of `st`, taken from unpadded frame buffers.
    fn store(&self, st: usize, planes: [&[S]; 3], pool: &mut Vec<Vec<S>>) {
        let (step, first) = if st == FRM { (1, 0) } else { (2, st) };
        let _ = self.views[st].set(Planes(core::array::from_fn(|c| {
            let (w, h, pad) = self.dims(c);
            pad_rows(pool, (w, h / step, pad), |r| {
                &planes[c][(r * step + first) * w..][..w]
            })
        })));
    }

    /// Makes sure `st` can be read. A field of a frame needs nothing: see
    /// [`Self::source`]. A frame made of two fields is woven here.
    fn prepare(&self, st: usize, pool: &mut Vec<Vec<S>>) {
        let have = |s: usize| self.views[s].get();
        if have(st).is_some() || have(FRM).is_some() {
            return;
        }
        // A field that is missing is stood in for by the other one; a placeholder
        // for a lost frame has neither and is grey.
        let fields = [have(TOP).or(have(BOT)), have(BOT).or(have(TOP))];
        let planes = core::array::from_fn(|c| {
            let (w, h, pad) = self.dims(c);
            let stride = w + 2 * pad;
            let [Some(t), Some(b)] = fields else {
                return vec![grey(self.depth[(c > 0) as usize]); stride * (h + 2 * pad)];
            };
            let of = [t, b];
            pad_rows(pool, (w, h, pad), |r| {
                let at = (r / 2 + pad) * stride + pad;
                of[r & 1].0[c].get(at..at + w).unwrap_or(&[])
            })
        });
        let _ = self.views[FRM].set(Planes(planes));
    }

    /// Where to read `st` from: the planes, and `Some(parity)` if they are a
    /// frame's and only every other line counts.
    fn source(&self, st: usize) -> Option<(&Planes<S>, Option<usize>)> {
        match self.views[st].get() {
            Some(p) => Some((p, None)),
            None => self.views[FRM].get().map(|p| (p, Some(st & 1))),
        }
    }
}

/// One entry of a reference list: a frame or a field of one.
#[derive(Clone)]
struct RefEnt<S> {
    pic: Arc<Pic<S>>,
    /// `TOP`, `BOT` or `FRM`.
    st: usize,
    /// Picture number in the decoder's own count, times 4, plus 1 / 2 / 3 for top
    /// field / bottom field / frame.
    rid: i32,
    /// Order counts of the two fields.
    pocs: [i32; 2],
    long: bool,
}

impl<S: Sample> RefEnt<S> {
    fn new(pic: &Arc<Pic<S>>, st: usize, pocs: [i32; 2], long: bool) -> Self {
        Self {
            pic: pic.clone(),
            st,
            rid: pic.id.wrapping_mul(4).wrapping_add(st as i32 + 1),
            pocs,
            long,
        }
    }
    fn poc(&self) -> i32 {
        poc_of(self.pocs, self.st)
    }
    fn field(&self, st: usize) -> Self {
        Self::new(&self.pic, st, self.pocs, self.long)
    }
}

/// `PicOrderCnt` of a field, or of a frame (§8.2.1).
fn poc_of(p: [i32; 2], st: usize) -> i32 {
    match st {
        FRM => p[0].min(p[1]),
        _ => p[st & 1],
    }
}

// ===========================================================================
// Slice decoding
// ===========================================================================

/// The slice header, as far as the macroblock layer needs it.
struct Hdr {
    is_p: bool,
    is_b: bool,
    num_ref: [usize; 2],
    direct_spatial: bool,
    direct_8x8_inference: bool,
    t8_mode: bool,
    constrained_intra: bool,
    chroma_off: [i32; 2],
    transform_bypass: bool,
    /// 0 = default, 1 = explicit, 2 = implicit.
    weight_mode: u8,
    weights: WeightTable,
    scaling: Option<([[i32; 16]; 6], [[i32; 64]; 2])>,
    /// Bits per luma and chroma sample.
    depth: [u8; 2],
}

/// Loop-filter parameters of a slice.
#[derive(Clone, Copy)]
struct SliceDb {
    idc: u32,
    oa: i32,
    ob: i32,
}

/// Neighbours of the current macroblock (§6.4.12).
#[derive(Clone, Copy)]
struct Nb {
    /// Macroblock and 4x4 row to the left of each 4x4 row.
    left: [(usize, usize); 4],
    top: usize,
    c: usize,
    d: usize,
    d_row: usize,
    /// The left macroblock, or the top one of the left pair (MBAFF).
    a: usize,
}

impl Nb {
    const NEW: Nb = Nb {
        left: [(NONE, 0); 4],
        top: NONE,
        c: NONE,
        d: NONE,
        d_row: 3,
        a: NONE,
    };
}

/// Coefficients of one macroblock. Uncoded blocks keep stale values; `Mb::nnz`
/// says which ones count.
struct Coef {
    luma: [[i32; 16]; 16],
    luma8: [[i32; 64]; 4],
    dc: [i32; 16],
    cdc: [[i32; 4]; 2],
    cac: [[[i32; 16]; 4]; 2],
}

impl Coef {
    const NEW: Coef = Coef {
        luma: [[0; 16]; 16],
        luma8: [[0; 64]; 4],
        dc: [0; 16],
        cdc: [[0; 4]; 2],
        cac: [[[0; 16]; 4]; 2],
    };
}

struct Pred<S> {
    y: [S; 256],
    c: [[S; 64]; 2],
}

impl<S: Sample> Pred<S> {
    fn boxed() -> Box<Self> {
        Box::new(Self {
            y: [S::default(); 256],
            c: [[S::default(); 64]; 2],
        })
    }
}

struct SliceDec<'a, S: Sample> {
    h: &'a Hdr,
    /// Picture width in macroblocks, and rows of macroblocks in this picture (of
    /// one field for a field picture).
    w: usize,
    rows: usize,
    mbs: &'a mut [Mb],
    y: &'a mut [S],
    u: &'a mut [S],
    v: &'a mut [S],
    field_pic: bool,
    bottom: bool,
    mbaff: bool,
    poc: [i32; 2],
    slice: u32,
    /// Loop-filter parameters of the picture's slices so far, and the macroblock
    /// rows already filtered.
    dbs: &'a [SliceDb],
    filtered: usize,
    /// Reference lists for field macroblocks of the top / bottom field (MBAFF
    /// only) and for everything else.
    lists: [[Vec<RefEnt<S>>; 2]; 3],

    // Current macroblock.
    mx: usize,
    my: usize,
    idx: usize,
    field: bool,
    nb: Nb,
    m: Mb,
    qp: u8,
    last_dqp: i32,
    co: Box<Coef>,
    pred: Box<Pred<S>>,
    /// Work space of [`Self::mc`], one per list; absent only inside it.
    tmp: Option<[Box<Pred<S>>; 2]>,
    /// Macroblock and field mode `nb` was found for.
    nb_of: (usize, bool),
}

#[inline]
fn raster(bx: usize, by: usize) -> usize {
    (by & 3) * 4 + (bx & 3)
}

/// The 8x8 block holding a 4x4 block (raster).
#[inline]
fn quad(blk: usize) -> usize {
    (blk >> 2 & 2) + (blk >> 1 & 1)
}

type MbResult<T> = Result<T, MbError>;

const NO_REF: MbError = MbError::Unsupported("inter without reference");

impl<S: Sample> SliceDec<'_, S> {
    // ---- geometry ---------------------------------------------------------

    /// Offset of the macroblock's first sample in a plane `w` samples wide whose
    /// macroblocks are `n` samples high, and the distance between its rows.
    #[inline]
    fn place(&self, w: usize, n: usize) -> (usize, usize) {
        let x = self.mx * n;
        if self.field_pic {
            ((self.my * n * 2 + self.bottom as usize) * w + x, 2 * w)
        } else if self.field {
            (((self.my & !1) * n + (self.my & 1)) * w + x, 2 * w)
        } else {
            (self.my * n * w + x, w)
        }
    }

    /// Parity of the field the macroblock belongs to, or `FRM`.
    #[inline]
    fn parity(&self) -> usize {
        if self.field_pic {
            self.bottom as usize
        } else if self.field {
            self.my & 1
        } else {
            FRM
        }
    }

    /// Which of `lists` the macroblock uses.
    #[inline]
    fn set(&self) -> usize {
        if self.mbaff && self.field {
            self.my & 1
        } else {
            FRM
        }
    }

    #[inline]
    fn same_slice(&self, i: usize) -> bool {
        self.mbs.get(i).is_some_and(|m| m.slice == self.slice)
    }

    /// Macroblock and row left of luma row `y` (-1..16) of the current one
    /// (Table 6-4, xN < 0). `a` is the available left neighbour.
    #[inline]
    fn left_at(&self, a: usize, y: i32) -> (usize, usize) {
        if !self.mbaff {
            return (a, y as usize & 15);
        }
        let bottom = self.my & 1;
        match (self.field, self.mbs[a].field) {
            (false, true) => {
                let r = (y + 16 * bottom as i32) as usize;
                (a + (r & 1) * self.w, (r >> 1) & 15)
            }
            (true, false) => {
                let r = (2 * y) as usize + bottom;
                (a + ((r >> 4) & 1) * self.w, r & 15)
            }
            _ => (a + bottom * self.w, y as usize & 15),
        }
    }

    fn find_neighbours(&mut self) {
        // The skip flag and the macroblock itself ask for the same ones.
        if self.nb_of == (self.idx, self.field) {
            return;
        }
        self.nb_of = (self.idx, self.field);
        let (w, mx, my) = (self.w, self.mx, self.my);
        let mut nb = Nb::NEW;
        let ok = |i: usize| if self.same_slice(i) { i } else { NONE };
        if !self.mbaff {
            let i = self.idx;
            if mx > 0 {
                nb.a = ok(i - 1);
            }
            if my > 0 {
                nb.top = ok(i - w);
                if mx + 1 < w {
                    nb.c = ok(i - w + 1);
                }
                if mx > 0 {
                    nb.d = ok(i - w - 1);
                }
            }
        } else {
            let pair = (my & !1) * w + mx;
            let bottom = my & 1 == 1;
            if mx > 0 {
                nb.a = ok(pair - 1);
            }
            if !self.field && bottom {
                nb.top = pair;
                if nb.a != NONE {
                    if self.mbs[nb.a].field {
                        // The row above lies in the middle of the bottom field.
                        (nb.d, nb.d_row) = (nb.a + w, 1);
                    } else {
                        nb.d = nb.a;
                    }
                }
            } else if my >= 2 {
                // The macroblock of a pair above that holds the row just above.
                let above = |p: usize| match ok(p) {
                    NONE => NONE,
                    p if self.field && !bottom && self.mbs[p].field => p,
                    p => p + w,
                };
                nb.top = above(pair - 2 * w);
                if mx + 1 < w {
                    nb.c = above(pair - 2 * w + 1);
                }
                if mx > 0 {
                    nb.d = above(pair - 2 * w - 1);
                }
            }
        }
        if nb.a != NONE {
            for (r, l) in nb.left.iter_mut().enumerate() {
                let (i, y) = self.left_at(nb.a, 4 * r as i32);
                *l = (i, y >> 2);
            }
        }
        self.nb = nb;
    }

    fn goto(&mut self, addr: usize) {
        if self.mbaff {
            let pair = addr / 2;
            self.mx = pair % self.w;
            self.my = 2 * (pair / self.w) + (addr & 1);
        } else {
            self.mx = addr % self.w;
            self.my = addr / self.w;
        }
        self.idx = self.my * self.w + self.mx;
    }

    /// Runs the loop filter over the rows that are ready, when a row has been
    /// completed before address `addr`.
    ///
    /// Filtering a row changes it and the last lines of the row above. Intra
    /// prediction reads unfiltered samples of the row above, so the last finished
    /// row has to wait for the one below it. Staying this close behind keeps the
    /// samples and records in the cache.
    fn filter_behind(&mut self, addr: usize) {
        let step = 1 + self.mbaff as usize;
        let done = addr / (self.w * step) * step;
        if addr % (self.w * step) != 0 || done < self.filtered + 2 * step {
            return;
        }
        let rows = self.filtered..done - step;
        self.filtered = rows.end;
        if crate::abl_deblock() {
            return;
        }
        Filter {
            w: self.w,
            mbs: self.mbs,
            slices: self.dbs,
            y: self.y,
            u: self.u,
            v: self.v,
            field_pic: self.field_pic.then_some(self.bottom as usize),
            mbaff: self.mbaff,
            depth: self.h.depth,
        }
        .run(rows);
    }

    /// `mb_field_decoding_flag` of a pair that does not carry one (§7.4.4).
    fn infer_field(&self) -> bool {
        let pair = (self.my & !1) * self.w + self.mx;
        if self.mx > 0 && self.same_slice(pair - 1) {
            self.mbs[pair - 1].field
        } else if self.my >= 2 && self.same_slice(pair - 2 * self.w) {
            self.mbs[pair - 2 * self.w].field
        } else {
            false
        }
    }

    // ---- slice data -------------------------------------------------------

    /// Decodes macroblocks from address `addr` and returns the address after the
    /// last one.
    fn run_cavlc(&mut self, r: &mut BitReader, mut addr: usize) -> MbResult<usize> {
        let total = self.w * self.rows;
        // `Some(n)`: n skipped macroblocks to go, then a coded one.
        let mut run: Option<usize> = None;
        let mut prev_skipped = false;
        while addr < total {
            self.goto(addr);
            let top = addr & 1 == 0;
            if self.mbaff && top {
                self.field = self.infer_field();
                prev_skipped = false;
            }
            if self.h.is_p || self.h.is_b {
                let n = match run {
                    Some(n) => n,
                    None => r.read_ue()? as usize,
                };
                if n > total - addr {
                    return Err(MbError::Truncated);
                }
                if n > 0 {
                    if self.mbaff && top && n == 1 && r.more_rbsp_data() {
                        // The bottom macroblock is coded: its flag is the pair's.
                        self.field = r.peek_bits(1) == 1;
                    }
                    self.skip_mb()?;
                    prev_skipped = true;
                    addr += 1;
                    self.filter_behind(addr);
                    run = Some(n - 1);
                    if n == 1 && !r.more_rbsp_data() {
                        break;
                    }
                    continue;
                }
                run = None;
            }
            if self.mbaff && (top || prev_skipped) {
                self.field = r.read_bit()?;
            }
            prev_skipped = false;
            self.find_neighbours();
            self.begin_mb();
            self.mb_cavlc(r)?;
            self.mbs[self.idx] = self.m;
            addr += 1;
            self.filter_behind(addr);
            if !r.more_rbsp_data() {
                break;
            }
        }
        Ok(addr)
    }

    fn run_cabac(&mut self, cab: &mut Cabac, data: &[u8], mut addr: usize) -> MbResult<usize> {
        let total = self.w * self.rows;
        let inter = self.h.is_p || self.h.is_b;
        let mut prev_skipped = false;
        let mut field_read = false;
        // The bottom macroblock's skip flag, when it had to be read early.
        let mut early: Option<bool> = None;
        while addr < total {
            self.goto(addr);
            let top = addr & 1 == 0;
            if self.mbaff && top {
                self.field = self.infer_field();
                (prev_skipped, field_read, early) = (false, false, None);
            }
            let skip = inter
                && match early.take() {
                    Some(s) => s,
                    None => self.skip_flag(cab),
                };
            if skip {
                if self.mbaff && top {
                    // The top macroblock's motion depends on the pair's
                    // frame/field choice, which follows the bottom's skip flag.
                    self.mbs[self.idx] = Mb {
                        slice: self.slice,
                        skip: true,
                        field: self.field,
                        ..Mb::NEW
                    };
                    self.goto(addr + 1);
                    let s = self.skip_flag(cab);
                    early = Some(s);
                    self.goto(addr);
                    if !s {
                        self.field = self.field_flag(cab);
                        field_read = true;
                    }
                }
                self.skip_mb()?;
                prev_skipped = true;
            } else {
                if self.mbaff && (top || (prev_skipped && !field_read)) {
                    self.field = self.field_flag(cab);
                }
                self.find_neighbours();
                self.begin_mb();
                self.mb_cabac(cab, data)?;
                self.mbs[self.idx] = self.m;
                prev_skipped = false;
            }
            addr += 1;
            if self.mbaff && top {
                continue;
            }
            self.filter_behind(addr);
            if cab.decode_terminate() {
                break;
            }
        }
        Ok(addr)
    }

    /// How many of the left and top neighbours satisfy `f` (the usual CABAC
    /// context increment).
    #[inline]
    fn count_ab(&self, f: impl Fn(&Mb) -> bool) -> usize {
        let one = |i: usize| self.mbs.get(i).is_some_and(&f) as usize;
        one(self.nb.left[0].0) + one(self.nb.top)
    }

    fn skip_flag(&mut self, cab: &mut Cabac) -> bool {
        self.find_neighbours();
        let inc = self.count_ab(|m| !m.skip);
        cab.decode_decision(if self.h.is_b { 24 } else { 11 } + inc) != 0
    }

    fn field_flag(&mut self, cab: &mut Cabac) -> bool {
        let pair = (self.my & !1) * self.w + self.mx;
        let f = |i: usize| (self.same_slice(i) && self.mbs[i].field) as usize;
        let mut inc = 0;
        if self.mx > 0 {
            inc += f(pair - 1);
        }
        if self.my >= 2 {
            inc += f(pair - 2 * self.w);
        }
        cab.decode_decision(70 + inc) != 0
    }

    fn begin_mb(&mut self) {
        self.m = Mb {
            slice: self.slice,
            field: self.field,
            ..Mb::NEW
        };
    }

    /// `QpBdOffset` of luma (0) and chroma (1).
    #[inline(always)]
    fn qp_off(&self, c: usize) -> i32 {
        if S::DEEP {
            6 * (self.h.depth[c] as i32 - 8)
        } else {
            0
        }
    }

    /// `qp` includes the luma bit-depth offset.
    fn set_qp_fields(&mut self, qp: u8) {
        self.m.qp = qp;
        let (luma, off) = (self.qp_off(0), self.qp_off(1));
        self.m.qpc = self.h.chroma_off.map(|o| {
            let i = (qp as i32 - luma).saturating_add(o).clamp(-off, 51);
            // Below 30 chroma QP is the index itself (Table 8-15).
            let qp = if i < 0 { i } else { chroma_qp(i as u8) as i32 };
            (qp + off) as u8
        });
    }

    fn skip_mb(&mut self) -> MbResult<()> {
        self.find_neighbours();
        self.begin_mb();
        self.m.skip = true;
        self.last_dqp = 0;
        self.set_qp_fields(self.qp);
        if self.h.is_b {
            self.m.direct = true;
            self.m.direct8 = 15;
            self.direct(15)?;
        } else {
            let (a, b, c) = self.mv_neighbours(0, 0, 0, 4);
            let still = |n: MvNeighbor| !n.available || (n.ref_idx == 0 && n.mv == (0, 0));
            let mv = if still(a) || still(b) {
                (0, 0)
            } else {
                predict_mv(a, b, c, 0)
            };
            self.set_motion(0, 0, 0, 4, 4, 0, mv)?;
            self.m.uniform = true;
        }
        self.predict_inter()?;
        self.store_pred();
        self.mbs[self.idx] = self.m;
        Ok(())
    }

    // ---- macroblock syntax ------------------------------------------------

    fn step_qp(&mut self, delta: i32) -> MbResult<()> {
        let range = 52 + self.qp_off(0);
        self.qp = (self.qp as i32)
            .wrapping_add(delta)
            .wrapping_add(range)
            .rem_euclid(range) as u8;
        if self.h.transform_bypass && self.qp == 0 {
            return Err(MbError::Unsupported(
                "transform-bypass (lossless) macroblock",
            ));
        }
        Ok(())
    }

    /// Active references of `list` for the current macroblock.
    fn active(&self, list: usize) -> usize {
        self.h.num_ref[list] << (self.mbaff && self.field) as usize
    }

    fn pcm(&mut self, samples: &[S; 384]) {
        let (yo, ys) = self.place(self.w * 16, 16);
        let (co, cs) = self.place(self.w * 8, 8);
        let (luma, chroma) = samples.split_at(256);
        for (r, s) in luma.chunks_exact(16).enumerate() {
            self.y[yo + r * ys..][..16].copy_from_slice(s);
        }
        for (p, s) in [&mut *self.u, &mut *self.v]
            .into_iter()
            .zip(chroma.chunks_exact(64))
        {
            for (r, s) in s.chunks_exact(8).enumerate() {
                p[co + r * cs..][..8].copy_from_slice(s);
            }
        }
        self.m.kind = Kind::Pcm;
        self.m.nnz = [16; 24];
        self.m.cbp = 0x2F;
        self.m.cbf_dc = u16::MAX;
        self.last_dqp = 0;
        self.set_qp_fields(self.qp_off(0) as u8);
    }

    fn mb_cavlc(&mut self, r: &mut BitReader) -> MbResult<()> {
        let mut mt = r.read_ue()?;
        if self.h.is_p || self.h.is_b {
            let first_intra = if self.h.is_p { 5 } else { 23 };
            if mt < first_intra {
                return self.inter_mb(&mut Syn::Vlc(r), mt);
            }
            mt -= first_intra;
        }
        if mt > 25 {
            return Err(MbError::Unsupported("invalid mb_type"));
        }
        if mt == 25 {
            r.align_to_byte()?;
            let mut b = [S::default(); 384];
            S::pcm(r, self.h.depth, &mut b)?;
            self.pcm(&b);
            return Ok(());
        }
        self.intra_mb(&mut Syn::Vlc(r), mt)
    }

    fn mb_cabac(&mut self, cab: &mut Cabac, data: &[u8]) -> MbResult<()> {
        let mt = if self.h.is_p {
            let (d, mut e, ctx) = cab.view();
            let t = mb_type_p_eng(&mut e, d, ctx);
            cab.commit(e);
            if t < 5 {
                return self.inter_mb(&mut Syn::Bac(cab), t);
            }
            t - 5
        } else if self.h.is_b {
            let t = parse_mb_type_b_cabac(cab, self.count_ab(|m| !m.direct));
            if t < 23 {
                return self.inter_mb(&mut Syn::Bac(cab), t);
            }
            t - 23
        } else {
            let inc = self.count_ab(|m| !matches!(m.kind, Kind::I4 | Kind::I8));
            parse_mb_type_i_cabac(cab, inc)
        };
        if mt >= 25 {
            let at = cab.pcm_start_byte();
            let mut r = BitReader::new(data.get(at..).ok_or(MbError::Truncated)?);
            let mut b = [S::default(); 384];
            S::pcm(&mut r, self.h.depth, &mut b)?;
            self.pcm(&b);
            cab.reinit_at(at + r.bit_pos().div_ceil(8));
            return Ok(());
        }
        self.intra_mb(&mut Syn::Bac(cab), mt)
    }

    fn t8_flag(&mut self, s: &mut Syn) -> MbResult<bool> {
        Ok(match s {
            Syn::Vlc(r) => r.read_bit()?,
            Syn::Bac(c) => c.decode_decision(399 + self.count_ab(|m| m.t8)) != 0,
        })
    }

    fn cbp(&mut self, s: &mut Syn, intra: bool) -> MbResult<u32> {
        Ok(match s {
            Syn::Vlc(r) if intra => read_cbp_intra(r)?,
            Syn::Vlc(r) => read_cbp_inter(r)?,
            Syn::Bac(c) => {
                let top = self.mbs.get(self.nb.top).map(|m| m.cbp);
                // The two left 8x8 blocks can sit anywhere in the left pair.
                let left = (self.nb.a != NONE).then(|| {
                    let cbp = |r: usize| self.mbs[self.nb.left[r].0].cbp;
                    let bit = |r: usize| (cbp(r) >> ((self.nb.left[r].1 & 2) + 1)) & 1;
                    (cbp(0) & 0x30) | (bit(0) << 1) | (bit(2) << 3)
                });
                parse_cbp_cabac(c, top, left)
            }
        })
    }

    fn qp_delta(&mut self, s: &mut Syn) -> MbResult<()> {
        let d = match s {
            Syn::Vlc(r) => r.read_se()?,
            Syn::Bac(c) => parse_mb_qp_delta_cabac(c, &mut self.last_dqp),
        };
        self.step_qp(d)
    }

    fn intra_mb(&mut self, s: &mut Syn, mt: u32) -> MbResult<()> {
        if mt == 0 {
            self.m.t8 = self.h.t8_mode && self.t8_flag(s)?;
            self.m.kind = if self.m.t8 { Kind::I8 } else { Kind::I4 };
            self.intra_modes(s)?;
        } else {
            self.m.kind = Kind::I16;
        }
        let cm = match s {
            Syn::Vlc(r) => r.read_ue()?,
            Syn::Bac(c) => {
                parse_intra_chroma_pred_mode_cabac(c, self.count_ab(|m| m.chroma_mode != 0))
            }
        };
        if cm > 3 {
            return Err(MbError::Unsupported(
                "intra_chroma_pred_mode out of range (7.4.5: 0..=3)",
            ));
        }
        self.m.chroma_mode = cm as u8;
        let cbp = if mt == 0 {
            self.cbp(s, true)?
        } else {
            (((mt - 1) % 12) / 4) << 4 | if mt > 12 { 15 } else { 0 }
        };
        self.m.cbp = cbp as u8;
        if mt != 0 || cbp != 0 {
            self.qp_delta(s)?;
        } else {
            self.last_dqp = 0;
        }
        self.set_qp_fields(self.qp);
        self.residual(s)?;
        let ok = self.intra_avail();
        match self.m.kind {
            Kind::I4 => self.recon_i4(&ok),
            Kind::I8 => self.recon_i8(&ok),
            _ => self.recon_i16(&ok, (mt - 1) % 4),
        }
        self.recon_chroma_intra(&ok);
        Ok(())
    }

    /// Reads the luma prediction modes of an `I_NxN` macroblock (§8.3.1.1).
    fn intra_modes(&mut self, s: &mut Syn) -> MbResult<()> {
        let t8 = self.m.t8;
        // Mode of a neighbouring block; `None` makes the predicted mode DC.
        let outside = |i: usize, blk: usize| -> Option<u8> {
            let m = self.mbs.get(i)?;
            match m.kind {
                Kind::Inter if self.h.constrained_intra => None,
                _ => Some(m.i4[blk]),
            }
        };
        let mut i = 0;
        while i < 16 {
            let (bx, by) = LUMA_4X4_SCAN_XY[i];
            let a = if bx > 0 {
                Some(self.m.i4[raster(bx - 1, by)])
            } else {
                let (n, row) = self.nb.left[by];
                outside(n, raster(3, row))
            };
            let b = if by > 0 {
                Some(self.m.i4[raster(bx, by - 1)])
            } else {
                outside(self.nb.top, raster(bx, 3))
            };
            let want = match (a, b) {
                (Some(a), Some(b)) => a.min(b),
                _ => 2,
            };
            let rem = match s {
                Syn::Vlc(r) => {
                    if r.read_bit()? {
                        -1
                    } else {
                        r.read_bits(3)? as i32
                    }
                }
                Syn::Bac(c) => {
                    let (d, mut e, ctx) = c.view();
                    let m = intra4x4_pred_mode_eng(&mut e, d, ctx);
                    c.commit(e);
                    m
                }
            };
            let mode = match rem {
                -1 => want,
                m => m as u8 + (m >= want as i32) as u8,
            };
            let n = if t8 { 2 } else { 1 };
            for y in by..by + n {
                for x in bx..bx + n {
                    self.m.i4[raster(x, y)] = mode;
                }
            }
            i += n * n;
        }
        Ok(())
    }

    fn inter_mb(&mut self, s: &mut Syn, mt: u32) -> MbResult<()> {
        // Whether `transform_size_8x8_flag` may follow.
        let mut t8_ok = self.h.t8_mode;
        if self.h.is_b && mt == 0 {
            self.m.direct = true;
            self.m.direct8 = 15;
            self.direct(15)?;
            t8_ok &= self.h.direct_8x8_inference;
        } else if mt == 22 || (self.h.is_p && mt >= 3) {
            t8_ok &= self.sub_mbs(s, self.h.is_p && mt == 4)?;
        } else {
            let (parts, shape, preds) = if self.h.is_p {
                let parts = [B16X16, B16X8, B8X16][mt as usize];
                (parts, mt as u8, [BPred::L0; 2])
            } else {
                b_inter_layout(mt)
            };
            for list in 0..2 {
                for (&(x, y, w, h), p) in parts.iter().zip(preds) {
                    if p.uses(list) {
                        let r = self.ref_idx(s, list, x / 8, y / 8)?;
                        for by in (y / 8)..(y + h) / 8 {
                            for bx in (x / 8)..(x + w) / 8 {
                                self.m.ref_idx[list][by * 2 + bx] = r;
                            }
                        }
                    }
                }
            }
            for list in 0..2 {
                for (k, (&(x, y, w, h), p)) in parts.iter().zip(preds).enumerate() {
                    if !p.uses(list) {
                        continue;
                    }
                    let (bx, by, bw, bh) = (x / 4, y / 4, w / 4, h / 4);
                    let r = self.m.ref_idx[list][quad(raster(bx, by))];
                    let (a, b, c) = self.mv_neighbours(list, bx, by, bw);
                    let p = predict_partition_mv(shape, k, a, b, c, r as i32);
                    let mv = self.read_mv(s, list, (bx, by, bw, bh), p)?;
                    self.set_motion(list, bx, by, bw, bh, r, mv)?;
                }
            }
            self.m.uniform = shape == 0;
        }
        let cbp = self.cbp(s, false)?;
        self.m.cbp = cbp as u8;
        if cbp & 15 != 0 && t8_ok {
            self.m.t8 = self.t8_flag(s)?;
        }
        if cbp != 0 {
            self.qp_delta(s)?;
        } else {
            self.last_dqp = 0;
        }
        self.set_qp_fields(self.qp);
        self.residual(s)?;
        self.predict_inter()?;
        self.recon_inter();
        Ok(())
    }

    /// `P_8x8` / `B_8x8`. Returns whether every 8x8 block stays in one piece.
    fn sub_mbs(&mut self, s: &mut Syn, ref0: bool) -> MbResult<bool> {
        let b = self.h.is_b;
        let mut st = [0u32; 4];
        let mut whole = true;
        for t in st.iter_mut() {
            *t = match s {
                Syn::Vlc(r) => r.read_ue()?,
                Syn::Bac(c) if b => parse_sub_mb_type_b_cabac(c),
                Syn::Bac(c) => parse_sub_mb_type_p_cabac(c),
            };
            if *t > if b { 12 } else { 3 } {
                return Err(MbError::Unsupported("invalid sub_mb_type"));
            }
            whole &= match (b, *t) {
                (true, 0) => self.h.direct_8x8_inference,
                (true, t) => t <= 3,
                (false, t) => t == 0,
            };
        }
        if b {
            for (k, &t) in st.iter().enumerate() {
                self.m.direct8 |= ((t == 0) as u8) << k;
            }
            if self.m.direct8 != 0 {
                self.direct(self.m.direct8)?;
            }
        }
        let lists = if b { 2 } else { 1 };
        let uses = |t: u32, list: usize| !b || (t != 0 && b_sub_uses(t, list));
        for list in 0..lists {
            for (k, &t) in st.iter().enumerate() {
                if uses(t, list) {
                    self.m.ref_idx[list][k] = if ref0 {
                        0
                    } else {
                        self.ref_idx(s, list, k & 1, k >> 1)?
                    };
                }
            }
        }
        for list in 0..lists {
            for (k, &t) in st.iter().enumerate() {
                if !uses(t, list) {
                    continue;
                }
                let parts = if b {
                    b_sub_parts(t)
                } else {
                    sub_mb_partitions(t)
                };
                let r = self.m.ref_idx[list][k];
                for &(x, y, w, h) in parts {
                    let (bx, by) = ((k & 1) * 2 + x / 4, (k >> 1) * 2 + y / 4);
                    let (bw, bh) = (w / 4, h / 4);
                    let (a, b, c) = self.mv_neighbours(list, bx, by, bw);
                    let p = predict_mv(a, b, c, r as i32);
                    let mv = self.read_mv(s, list, (bx, by, bw, bh), p)?;
                    self.set_motion(list, bx, by, bw, bh, r, mv)?;
                }
            }
        }
        Ok(whole)
    }

    fn ref_idx(&mut self, s: &mut Syn, list: usize, bx8: usize, by8: usize) -> MbResult<i8> {
        let n = self.active(list);
        if n <= 1 {
            return Ok(0);
        }
        let r = match s {
            Syn::Vlc(r) => read_ref_idx(r, n)?,
            Syn::Bac(c) => {
                // "Refers past entry 0", in the current macroblock's terms.
                let far = |m: &Mb, b8: usize| {
                    let halve = self.mbaff && !self.field && m.field;
                    let r = m.ref_idx[list][b8] >> halve as u32;
                    (r > 0 && m.direct8 >> b8 & 1 == 0) as usize
                };
                let a = if bx8 > 0 {
                    far(&self.m, by8 * 2)
                } else {
                    let (i, row) = self.nb.left[by8 * 2];
                    self.mbs.get(i).map_or(0, |m| far(m, (row & 2) + 1))
                };
                let b = if by8 > 0 {
                    far(&self.m, bx8)
                } else {
                    self.mbs.get(self.nb.top).map_or(0, |m| far(m, 2 + bx8))
                };
                parse_ref_idx_cabac(c, a + 2 * b) as i32
            }
        };
        if r < 0 || r as usize >= n {
            return Err(MbError::Unsupported("ref_idx out of range"));
        }
        Ok(r as i8)
    }

    /// Reads a vector difference and returns the vector.
    fn read_mv(
        &mut self,
        s: &mut Syn,
        list: usize,
        (bx, by, bw, bh): Region,
        p: (i32, i32),
    ) -> MbResult<(i32, i32)> {
        let d = match s {
            Syn::Vlc(r) => (read_mvd(r)?, read_mvd(r)?),
            Syn::Bac(c) => {
                // Vertical differences count in the current macroblock's lines.
                let outside = |i: usize, blk: usize| -> [u32; 2] {
                    self.mbs.get(i).map_or([0; 2], |m| {
                        let [x, y] = m.mvd[list][blk].map(u32::from);
                        match (self.mbaff, self.field, m.field) {
                            (true, false, true) => [x, 2 * y],
                            (true, true, false) => [x, y / 2],
                            _ => [x, y],
                        }
                    })
                };
                let inside = |blk: usize| self.m.mvd[list][blk].map(u32::from);
                let a = if bx > 0 {
                    inside(raster(bx - 1, by))
                } else {
                    let (i, row) = self.nb.left[by & 3];
                    outside(i, raster(3, row))
                };
                let b = if by > 0 {
                    inside(raster(bx, by - 1))
                } else {
                    outside(self.nb.top, raster(bx, 3))
                };
                let inc = |k: usize| match a[k] + b[k] {
                    0..=2 => 0,
                    3..=32 => 1,
                    _ => 2,
                };
                let (ix, iy) = (inc(0), inc(1));
                let (data, mut e, ctx) = c.view();
                let x = mvd_component(&mut e, data, ctx, 0, ix);
                let y = mvd_component(&mut e, data, ctx, 1, iy);
                c.commit(e);
                let mag = [x, y].map(|v| v.unsigned_abs().min(255) as u8);
                for y in by..by + bh {
                    self.m.mvd[list][raster(bx, y)..][..bw].fill(mag);
                }
                (x as i32, y as i32)
            }
        };
        // Vectors wrap at 16 bits, which no legal stream reaches.
        let add = |a: i32, b: i32| a.wrapping_add(b) as i16 as i32;
        Ok((add(p.0, d.0), add(p.1, d.1)))
    }

    /// Records the motion of a rectangle of 4x4 blocks.
    #[allow(clippy::too_many_arguments)]
    fn set_motion(
        &mut self,
        list: usize,
        bx: usize,
        by: usize,
        bw: usize,
        bh: usize,
        r: i8,
        mv: (i32, i32),
    ) -> MbResult<()> {
        let e = self.lists[self.set()][list].get(r as usize).ok_or(NO_REF)?;
        let rid = e.rid;
        let mv = [mv.0 as i16, mv.1 as i16];
        // Constant widths: a runtime one makes every row a call.
        for row in self.m.mv[list].chunks_exact_mut(4).skip(by).take(bh) {
            match bw {
                4 => row.copy_from_slice(&[mv; 4]),
                2 => row[bx & 2..][..2].copy_from_slice(&[mv; 2]),
                _ => row[bx & 3] = mv,
            }
        }
        for y8 in by / 2..(by + bh).div_ceil(2) {
            for x8 in bx / 2..(bx + bw).div_ceil(2) {
                let b8 = (y8 * 2 + x8) & 3;
                self.m.ref_idx[list][b8] = r;
                self.m.rid[list][b8] = rid;
            }
        }
        Ok(())
    }

    // ---- motion prediction ------------------------------------------------

    /// Motion of a block of another macroblock, in the current one's lines
    /// (§8.4.1.3.2).
    #[inline]
    fn outside_mv(&self, list: usize, i: usize, blk: usize) -> MvNeighbor {
        let Some(m) = self.mbs.get(i) else {
            return MvNeighbor::NONE;
        };
        let mut r = m.ref_idx[list][quad(blk)] as i32;
        let [x, y] = m.mv[list][blk].map(i32::from);
        let mut y = y;
        if r >= 0 && self.mbaff {
            match (self.field, m.field) {
                (false, true) => {
                    r >>= 1;
                    y *= 2;
                }
                (true, false) => {
                    r <<= 1;
                    y /= 2;
                }
                _ => {}
            }
        }
        MvNeighbor {
            available: true,
            mv: (x, y),
            ref_idx: r,
        }
    }

    #[inline]
    fn inside_mv(&self, list: usize, blk: usize) -> MvNeighbor {
        let [x, y] = self.m.mv[list][blk].map(i32::from);
        MvNeighbor {
            available: true,
            mv: (x, y),
            ref_idx: self.m.ref_idx[list][quad(blk)] as i32,
        }
    }

    /// Neighbours A, B and C (or D in its place) of a partition `bw` blocks wide.
    fn mv_neighbours(
        &self,
        list: usize,
        bx: usize,
        by: usize,
        bw: usize,
    ) -> (MvNeighbor, MvNeighbor, MvNeighbor) {
        let nb = &self.nb;
        let a = if bx > 0 {
            self.inside_mv(list, raster(bx - 1, by))
        } else {
            self.outside_mv(list, nb.left[by].0, raster(3, nb.left[by].1))
        };
        let b = if by > 0 {
            self.inside_mv(list, raster(bx, by - 1))
        } else {
            self.outside_mv(list, nb.top, raster(bx, 3))
        };
        let cx = bx + bw;
        let c = if by == 0 {
            if cx < 4 {
                self.outside_mv(list, nb.top, raster(cx, 3))
            } else {
                self.outside_mv(list, nb.c, raster(0, 3))
            }
        } else if cx < 4 && I4_Z_OF_XY[by - 1][cx] < I4_Z_OF_XY[by][bx] {
            self.inside_mv(list, raster(cx, by - 1))
        } else {
            MvNeighbor::NONE
        };
        if c.available {
            return (a, b, c);
        }
        let d = match (bx, by) {
            (0, 0) => self.outside_mv(list, nb.d, raster(3, nb.d_row)),
            (_, 0) => self.outside_mv(list, nb.top, raster(bx - 1, 3)),
            (0, _) if nb.a == NONE => MvNeighbor::NONE,
            (0, _) => {
                let (i, y) = self.left_at(nb.a, 4 * by as i32 - 1);
                self.outside_mv(list, i, raster(3, y >> 2))
            }
            _ => self.inside_mv(list, raster(bx - 1, by - 1)),
        };
        (a, b, d)
    }

    // ---- direct prediction ------------------------------------------------

    /// Motion co-located with 4x4 block (bx, by) (§8.4.1.2.1), `None` if intra.
    fn colocated(&self, e: &RefEnt<S>, bx: usize, by: usize) -> Option<Col> {
        let pic = &*e.pic;
        let w = self.w;
        let par = self.parity();
        // Which field a frame macroblock reads when the other picture is made of
        // fields: the nearer one.
        let near = || {
            let cur = i64::from(poc_of(self.poc, FRM));
            let d = |p: i32| (i64::from(p) - cur).abs();
            (d(e.pocs[0]) >= d(e.pocs[1])) as usize
        };
        let frame = pic.grids[FRM].get();
        let half = 2 * (self.my & 1) + by / 2;
        let (grid, i, row, scale) = if par != FRM {
            // Row of field macroblocks.
            let r = if self.field_pic {
                self.my
            } else {
                self.my >> 1
            };
            if let Some(g) = frame {
                let pair = 2 * r * w + self.mx;
                if g.get(pair)?.field {
                    (g, pair + par * w, by, Scale::Same)
                } else {
                    (g, pair + (by >> 1) * w, (2 * by) & 3, Scale::ToField)
                }
            } else {
                let st = if self.field_pic { e.st } else { par };
                (pic.grids[st & 1].get()?, r * w + self.mx, by, Scale::Same)
            }
        } else if let Some(g) = frame {
            if g.get(self.idx)?.field {
                let pair = (self.my & !1) * w + self.mx;
                (g, pair + near() * w, half, Scale::ToFrame)
            } else {
                (g, self.idx, by, Scale::Same)
            }
        } else {
            let g = pic.grids[near()].get()?;
            (g, (self.my >> 1) * w + self.mx, half, Scale::ToFrame)
        };
        let m = grid.get(i)?;
        let blk = raster(bx, row);
        let b8 = quad(blk);
        let list = (m.ref_idx[0][b8] < 0) as usize;
        (m.ref_idx[list][b8] >= 0).then(|| Col {
            mv: m.mv[list][blk],
            ref_idx: m.ref_idx[list][b8],
            rid: m.rid[list][b8],
            scale,
        })
    }

    /// Derives the motion of the direct-predicted 8x8 blocks in `mask`.
    fn direct(&mut self, mask: u8) -> MbResult<()> {
        const NO_LIST1: MbError = MbError::Unsupported("B without references");
        let set = self.set();
        let col = self.lists[set][1].first().ok_or(NO_LIST1)?.clone();
        // With 8x8 inference an 8x8 block takes the motion of its corner 4x4.
        let corner = self.h.direct_8x8_inference;
        let blocks = (0..4usize)
            .filter(|k| mask >> k & 1 != 0)
            .flat_map(|k| (0..if corner { 1 } else { 4 }).map(move |s| (k, s)));
        let pos = |k: usize, s: usize| {
            let (x8, y8) = (k & 1, k >> 1);
            if corner {
                (3 * x8, 3 * y8)
            } else {
                (2 * x8 + (s & 1), 2 * y8 + (s >> 1))
            }
        };
        // The block's own rectangle of 4x4 blocks.
        let rect = |k: usize, s: usize| {
            let (x, y) = (2 * (k & 1), 2 * (k >> 1));
            if corner {
                (x, y, 2, 2)
            } else {
                (x + (s & 1), y + (s >> 1), 1, 1)
            }
        };
        if self.h.direct_spatial {
            let mut refs = [-1i32; 2];
            let mut mvs = [(0, 0); 2];
            for list in 0..2 {
                let (a, b, c) = self.mv_neighbours(list, 0, 0, 4);
                // The smallest index that is a reference at all: -1 is the
                // largest unsigned value.
                let r = (a.ref_idx as u32)
                    .min(b.ref_idx as u32)
                    .min(c.ref_idx as u32) as i32;
                refs[list] = r;
                if r >= 0 {
                    mvs[list] = predict_mv(a, b, c, r);
                }
            }
            let none = refs == [-1, -1];
            if none {
                refs = [0, 0];
            }
            let may_stand = !none && (refs[0] == 0 || refs[1] == 0) && !col.long;
            if !may_stand && mask == 15 {
                for list in (0..2).filter(|&l| refs[l] >= 0) {
                    self.set_motion(list, 0, 0, 4, 4, refs[list] as i8, mvs[list])?;
                }
                self.m.uniform = true;
                return Ok(());
            }
            for (k, s) in blocks {
                let (bx, by) = pos(k, s);
                let stands = may_stand
                    && self.colocated(&col, bx, by).is_some_and(|c| {
                        c.ref_idx == 0 && c.mv.iter().all(|v| (-1..=1).contains(v))
                    });
                let (x, y, w, h) = rect(k, s);
                for list in 0..2 {
                    if refs[list] < 0 {
                        continue;
                    }
                    let zero = stands && refs[list] == 0;
                    let mv = if zero { (0, 0) } else { mvs[list] };
                    self.set_motion(list, x, y, w, h, refs[list] as i8, mv)?;
                }
            }
            return Ok(());
        }
        let cur_poc = poc_of(self.poc, self.parity());
        for (k, s) in blocks {
            let (bx, by) = pos(k, s);
            let (mut r0, mut mv) = (0usize, (0, 0));
            if let Some(c) = self.colocated(&col, bx, by) {
                let [x, mut y] = c.mv.map(i32::from);
                let want = match c.scale {
                    Scale::Same => c.rid,
                    Scale::ToField => {
                        y /= 2;
                        (c.rid & !3) + self.parity() as i32 + 1
                    }
                    Scale::ToFrame => {
                        y *= 2;
                        c.rid | 3
                    }
                };
                mv = (x, y);
                let found = self.lists[set][0].iter().position(|e| e.rid == want);
                r0 = found.unwrap_or(0);
            }
            let e0 = self.lists[set][0].get(r0).ok_or(NO_LIST1)?;
            let (tb, td) = distances(cur_poc, e0.poc(), col.poc());
            let (mv0, mv1) = if e0.long || td == 0 {
                (mv, (0, 0))
            } else {
                let f = scale_factor(tb, td);
                let m = ((f * mv.0 + 128) >> 8, (f * mv.1 + 128) >> 8);
                (m, (m.0 - mv.0, m.1 - mv.1))
            };
            let (x, y, w, h) = rect(k, s);
            self.set_motion(0, x, y, w, h, r0 as i8, mv0)?;
            self.set_motion(1, x, y, w, h, 0, mv1)?;
        }
        Ok(())
    }

    // ---- inter prediction -------------------------------------------------

    /// Fills `pred` from the macroblock's motion, in as few pieces as it allows.
    fn predict_inter(&mut self) -> MbResult<()> {
        if self.m.uniform {
            self.m.whole8 = true;
            return self.mc(0, 0, 4, 4);
        }
        // Whether 4x4 blocks a and b move alike.
        let m = self.m;
        let same = |a: usize, b: usize| {
            (0..2)
                .all(|l| m.mv[l][a] == m.mv[l][b] && m.ref_idx[l][quad(a)] == m.ref_idx[l][quad(b)])
        };
        let whole: [bool; 4] = core::array::from_fn(|k| {
            let b = raster(2 * (k & 1), 2 * (k >> 1));
            same(b, b + 1) && same(b, b + 4) && same(b, b + 5)
        });
        self.m.whole8 = whole == [true; 4];
        if self.m.whole8 {
            let (across, down) = (same(0, 2) && same(8, 10), same(0, 8) && same(2, 10));
            match (across, down) {
                (true, true) => {
                    self.m.uniform = true;
                    return self.mc(0, 0, 4, 4);
                }
                (true, false) => {
                    self.mc(0, 0, 4, 2)?;
                    return self.mc(0, 2, 4, 2);
                }
                (false, true) => {
                    self.mc(0, 0, 2, 4)?;
                    return self.mc(2, 0, 2, 4);
                }
                _ => {}
            }
        }
        let halves: [(bool, bool); 4] = core::array::from_fn(|k| {
            let b = raster(2 * (k & 1), 2 * (k >> 1));
            (
                same(b, b + 1) && same(b + 4, b + 5),
                same(b, b + 4) && same(b + 1, b + 5),
            )
        });
        for k in 0..4 {
            let (x, y) = (2 * (k & 1), 2 * (k >> 1));
            match halves[k] {
                (true, true) => self.mc(x, y, 2, 2)?,
                (true, false) => {
                    self.mc(x, y, 2, 1)?;
                    self.mc(x, y + 1, 2, 1)?;
                }
                (false, true) => {
                    self.mc(x, y, 1, 2)?;
                    self.mc(x + 1, y, 1, 2)?;
                }
                _ => {
                    for s in 0..4 {
                        self.mc(x + (s & 1), y + (s >> 1), 1, 1)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Predicts one list's samples of a rectangle of 4x4 blocks, tightly packed.
    fn mc_list(
        &self,
        list: usize,
        (bx, by, bw, bh): Region,
        Pred { y, c }: &mut Pred<S>,
    ) -> MbResult<()> {
        let blk = raster(bx, by);
        let e = self.lists[self.set()][list]
            .get(self.m.ref_idx[list][quad(blk)] as usize)
            .ok_or(NO_REF)?;
        let (Planes([py, pu, pv]), lines) = e.pic.source(e.st).ok_or(NO_REF)?;
        let pw = e.pic.cw;
        if pw != self.w * 16 {
            return Err(NO_REF);
        }
        let ph = if e.st == FRM { e.pic.ch } else { e.pic.ch / 2 };
        let [mx, my] = self.m.mv[list][blk].map(i32::from);
        let par = self.parity();
        let row = if self.mbaff && self.field {
            self.my >> 1
        } else {
            self.my
        };
        let (x0, y0) = (self.mx * 16 + bx * 4, row * 16 + by * 4);
        let (w, h) = (bw * 4, bh * 4);
        let (cw, ch) = (w / 2, h / 2);
        // Fields of opposite parity sit half a line apart (Table 8-9).
        let cmy = match (par, e.st) {
            (TOP, BOT) => my - 2,
            (BOT, TOP) => my + 2,
            _ => my,
        };
        let luma = Window {
            size: (pw, ph, crate::LPAD),
            at: (x0, y0),
            block: (w, h),
            mv: (mx, my),
            depth: self.h.depth[0],
        };
        let chroma = Window {
            size: (pw / 2, ph / 2, crate::CPAD),
            at: (x0 / 2, y0 / 2),
            block: (cw, ch),
            mv: (mx, cmy),
            depth: self.h.depth[1],
        };
        // Packed rows as wide as the block; whole-width blocks so land where
        // they belong in a `Pred`.
        let (yo, co) = if bw == 4 { (by * 64, by * 16) } else { (0, 0) };
        let y = &mut y[yo..yo + w * h];
        let [cu, cv] = c;
        let (cu, cv) = (&mut cu[co..co + cw * ch], &mut cv[co..co + cw * ch]);
        match lines {
            None => {
                S::mc_luma(&luma, py, pw + 2 * crate::LPAD, y);
                S::mc_chroma(&chroma, [pu, pv], pw / 2 + 2 * crate::CPAD, [cu, cv]);
            }
            Some(par) => {
                luma.field_luma(py, par, y);
                chroma.field_chroma([pu, pv], par, [cu, cv]);
            }
        }
        Ok(())
    }

    /// Predicts a rectangle of 4x4 blocks that share their motion.
    fn mc(&mut self, bx: usize, by: usize, bw: usize, bh: usize) -> MbResult<()> {
        let mut tmp = self
            .tmp
            .take()
            .unwrap_or_else(|| [Pred::boxed(), Pred::boxed()]);
        // Whole-width blocks are predicted in place, others packed and copied.
        let wide = bw == 4;
        if wide {
            core::mem::swap(&mut self.pred, &mut tmp[0]);
        }
        let res = self.mc_into((bx, by, bw, bh), &mut tmp);
        let t = &mut tmp[0];
        if wide {
            core::mem::swap(&mut self.pred, t);
        } else {
            let (w, h) = (bw * 4, bh * 4);
            place_block(&mut self.pred.y, 16, (bx * 4, by * 4), &t.y, (w, h));
            for (d, s) in self.pred.c.iter_mut().zip(&t.c) {
                place_block(d, 8, (bx * 2, by * 2), s, (w / 2, h / 2));
            }
        }
        self.tmp = Some(tmp);
        res
    }

    /// The prediction of [`Self::mc`], left in the first work space: in its place
    /// for a whole-width block, else packed at the start.
    fn mc_into(&self, (bx, by, bw, bh): Region, [pa, pb]: &mut [Box<Pred<S>>; 2]) -> MbResult<()> {
        let b8 = quad(raster(bx, by));
        let refs = [self.m.ref_idx[0][b8], self.m.ref_idx[1][b8]];
        let first = (refs[0] < 0) as usize;
        if refs[first] < 0 {
            return Err(NO_REF);
        }
        let (w, h) = (bw * 4, bh * 4);
        let (yo, co) = if bw == 4 { (by * 64, by * 16) } else { (0, 0) };
        let (ys, cs) = (yo..yo + w * h, co..co + w * h / 4);
        let at = (bx, by, bw, bh);
        self.mc_list(first, at, pa)?;
        let wt = &self.h.weights;
        // Field macroblocks of an MBAFF frame share the weights of their frames.
        let wi = |l: usize| refs[l] as usize >> (self.set() != FRM) as usize;
        if refs[0] >= 0 && refs[1] >= 0 {
            self.mc_list(1, at, pb)?;
            let (ky, kc) = match self.h.weight_mode {
                1 => {
                    let bi = |(w0, o0): (i32, i32), (w1, o1): (i32, i32), d: i32| {
                        let o = o0.wrapping_add(o1);
                        Some(BiW { w0, w1, o, d })
                    };
                    let (a, b) = (wi(0), wi(1));
                    (
                        bi(wt.luma_wo(0, a), wt.luma_wo(1, b), wt.luma_log2_denom),
                        [0, 1].map(|c| {
                            let d = wt.chroma_log2_denom;
                            bi(wt.chroma_wo(0, a, c), wt.chroma_wo(1, b, c), d)
                        }),
                    )
                }
                2 => {
                    let k = self.implicit(refs);
                    (k, [k; 2])
                }
                _ => (None, [None; 2]),
            };
            let [dy, dc] = self.h.depth;
            S::blend(&mut pa.y[ys.clone()], &pb.y[ys], ky, dy);
            for c in 0..2 {
                S::blend(&mut pa.c[c][cs.clone()], &pb.c[c][cs.clone()], kc[c], dc);
            }
        } else if self.h.weight_mode == 1 {
            let i = wi(first);
            let [dy, dc] = self.h.depth;
            let wo = wt.luma_wo(first, i);
            S::weigh(&mut pa.y[ys], wo, wt.luma_log2_denom, dy);
            for (c, p) in pa.c.iter_mut().enumerate() {
                let wo = wt.chroma_wo(first, i, c);
                S::weigh(&mut p[cs.clone()], wo, wt.chroma_log2_denom, dc);
            }
        }
        Ok(())
    }

    /// Implicit weights from order-count distances (§8.4.2.3.1); `None` = equal.
    fn implicit(&self, refs: [i8; 2]) -> Option<BiW> {
        let [l0, l1] = &self.lists[self.set()];
        let (a, b) = (l0.get(refs[0] as usize)?, l1.get(refs[1] as usize)?);
        let (tb, td) = distances(poc_of(self.poc, self.parity()), a.poc(), b.poc());
        if td == 0 || a.long || b.long {
            return None;
        }
        let w1 = scale_factor(tb, td) >> 2;
        ((-64..=128).contains(&w1) && w1 != 32).then_some(BiW {
            w0: 64 - w1,
            w1,
            o: 0,
            d: 5,
        })
    }

    // ---- residual ---------------------------------------------------------

    /// Parses the macroblock's coefficients into `co`, and sets the counts and
    /// the loop filter's coded-block mask.
    fn residual(&mut self, s: &mut Syn) -> MbResult<()> {
        if self.m.cbp == 0 && self.m.kind != Kind::I16 {
            return Ok(());
        }
        let mut n = Counts::default();
        match self.mbs.get(self.nb.top) {
            Some(t) => {
                n.y[0][1..].copy_from_slice(&t.nnz[12..16]);
                for c in 0..2 {
                    n.c[c][0][1..].copy_from_slice(&t.nnz[18 + 4 * c..20 + 4 * c]);
                }
            }
            None => {
                n.y[0] = [0xFF; 5];
                (n.c[0][0], n.c[1][0]) = ([0xFF; 3], [0xFF; 3]);
            }
        }
        for r in 0..4 {
            let (i, row) = self.nb.left[r];
            n.y[r + 1][0] = self.mbs.get(i).map_or(0xFF, |m| m.nnz[raster(3, row)]);
        }
        for r in 0..2 {
            let (i, row) = self.nb.left[2 * r];
            for c in 0..2 {
                let at = 17 + 4 * c + (row & 2);
                n.c[c][r + 1][0] = self.mbs.get(i).map_or(0xFF, |m| m.nnz[at]);
            }
        }
        match s {
            Syn::Vlc(r) if self.field => residual_vlc::<true, S>(r, &self.m, &mut self.co, &mut n)?,
            Syn::Vlc(r) => residual_vlc::<false, S>(r, &self.m, &mut self.co, &mut n)?,
            Syn::Bac(cab) => {
                let absent = if self.m.intra() { u16::MAX } else { 0 };
                let dc = [self.nb.left[0].0, self.nb.top]
                    .map(|i| self.mbs.get(i).map_or(absent, |m| m.cbf_dc));
                if self.field {
                    residual_bac::<true, S>(cab, &mut self.m, &mut self.co, &mut n, dc);
                } else {
                    residual_bac::<false, S>(cab, &mut self.m, &mut self.co, &mut n, dc);
                }
            }
        }
        let mut nz = 0u16;
        for y in 0..4 {
            for x in 0..4 {
                let v = n.y[y + 1][x + 1];
                self.m.nnz[raster(x, y)] = v;
                nz |= ((v != 0) as u16) << raster(x, y);
            }
        }
        if self.m.t8 {
            // An 8x8 block counts as a whole.
            for q in QUADS {
                if nz & q != 0 {
                    nz |= q;
                }
            }
        }
        self.m.nz = nz;
        for c in 0..2 {
            for k in 0..4 {
                self.m.nnz[16 + 4 * c + k] = n.c[c][(k >> 1) + 1][(k & 1) + 1];
            }
        }
        Ok(())
    }

    fn dq(&self, qp: u8, list: usize) -> DequantQp {
        match &self.h.scaling {
            Some((s, _)) => DequantQp::weighted(qp, &s[list]),
            None if S::DEEP => DequantQp::flat(qp),
            None => DQ_FLAT[(qp as usize).min(51)],
        }
    }

    fn dq8(&self, list: usize) -> Dequant8Qp {
        match &self.h.scaling {
            Some((_, s)) => Dequant8Qp::build(self.m.qp, &s[list]),
            None if S::DEEP => Dequant8Qp::build(self.m.qp, &[16; 64]),
            None => DQ8_FLAT[(self.m.qp as usize).min(51)],
        }
    }

    // ---- reconstruction ---------------------------------------------------

    /// Copies the prediction to the picture.
    fn store_pred(&mut self) {
        self.store_pred_luma();
        self.store_pred_chroma();
    }

    fn store_pred_luma(&mut self) {
        let (o, s) = self.place(self.w * 16, 16);
        for (r, row) in self.pred.y.chunks_exact(16).enumerate() {
            self.y[o + r * s..][..16].copy_from_slice(row);
        }
    }

    fn store_pred_chroma(&mut self) {
        let (o, s) = self.place(self.w * 8, 8);
        for (p, c) in [&mut *self.u, &mut *self.v].into_iter().zip(&self.pred.c) {
            for (r, row) in c.chunks_exact(8).enumerate() {
                p[o + r * s..][..8].copy_from_slice(row);
            }
        }
    }

    fn recon_inter(&mut self) {
        let (o, s) = self.place(self.w * 16, 16);
        if self.m.cbp & 15 == 0 {
            self.store_pred_luma();
        } else if self.m.t8 {
            let q = self.dq8(1);
            for k in 0..4 {
                let (x, y) = (8 * (k & 1), 8 * (k >> 1));
                self.add_8x8(k, &q, o + y * s + x, s, y * 16 + x);
            }
        } else {
            let q = self.dq(self.m.qp, 3);
            for (i, &(x, y)) in LUMA_4X4_SCAN_XY.iter().enumerate() {
                let (po, ro) = (y * 64 + x * 4, o + y * 4 * s + x * 4);
                let p = &self.pred.y;
                if self.m.nnz[raster(x, y)] != 0 {
                    let b = &self.co.luma[i];
                    S::add4::<false>(b, &q, 0, p, (po, 16), self.y, (ro, s), self.h.depth[0]);
                } else {
                    for r in 0..4 {
                        self.y[ro + r * s..][..4].copy_from_slice(&p[po + r * 16..][..4]);
                    }
                }
            }
        }
        self.recon_chroma(4);
    }

    fn add_8x8(&mut self, k: usize, q: &Dequant8Qp, ro: usize, s: usize, po: usize) {
        let p = &self.pred.y;
        if self.m.nz & QUADS[k & 3] != 0 {
            let b = &self.co.luma8[k & 3];
            S::add8(b, q, p, (po, 16), self.y, (ro, s), self.h.depth[0]);
        } else {
            for r in 0..8 {
                self.y[ro + r * s..][..8].copy_from_slice(&p[po + r * 16..][..8]);
            }
        }
    }

    /// Adds the chroma residual to `pred`. `first` is the scaling list of Cb.
    fn recon_chroma(&mut self, first: usize) {
        let cbp = self.m.cbp >> 4;
        if cbp == 0 {
            return self.store_pred_chroma();
        }
        let (o, s) = self.place(self.w * 8, 8);
        for c in 0..2 {
            let qp = self.m.qpc[c];
            let dc = match &self.h.scaling {
                Some((w, _)) => {
                    inverse_quant_chroma_dc_weighted(&self.co.cdc[c], qp, w[first + c][0])
                }
                None => inverse_quant_chroma_dc(&self.co.cdc[c], qp),
            };
            let q = self.dq(qp, first + c);
            let plane = if c == 0 { &mut *self.u } else { &mut *self.v };
            let p = &self.pred.c[c];
            for k in 0..4 {
                let (x, y) = (4 * (k & 1), 4 * (k >> 1));
                let (po, ro) = (y * 8 + x, o + y * s + x);
                if cbp == 2 && self.m.nnz[16 + 4 * c + k] != 0 {
                    let b = &self.co.cac[c][k];
                    S::add4::<true>(b, &q, dc[k], p, (po, 8), plane, (ro, s), self.h.depth[1]);
                } else {
                    let d = dc[k].wrapping_add(32) >> 6;
                    S::add_flat(d, p, (po, 8), plane, (ro, s), self.h.depth[1]);
                }
            }
        }
    }

    /// Which neighbouring samples intra prediction may use.
    fn intra_avail(&self) -> IntraOk {
        let ok = |i: usize| {
            self.mbs
                .get(i)
                .is_some_and(|m| !self.h.constrained_intra || m.intra())
        };
        let nb = &self.nb;
        let left = if nb.a == NONE {
            [false; 4]
        } else if self.mbaff && !self.field && self.mbs[nb.a].field {
            // Every other row belongs to each of the two left macroblocks.
            [ok(nb.a) && ok(nb.a + self.w); 4]
        } else {
            nb.left.map(|(i, _)| ok(i))
        };
        IntraOk {
            top: ok(nb.top),
            c: ok(nb.c),
            d: ok(nb.d),
            left,
        }
    }

    fn recon_i4(&mut self, ok: &IntraOk) {
        let (o, s) = self.place(self.w * 16, 16);
        let q = self.dq(self.m.qp, 0);
        for (i, &(x, y)) in LUMA_4X4_SCAN_XY.iter().enumerate() {
            let at = o + y * 4 * s + x * 4;
            let top_ok = y > 0 || ok.top;
            let left_ok = x > 0 || ok.left[y];
            let tr = match (x, y) {
                (3, 0) => ok.c,
                (_, 0) => ok.top,
                _ => I4_TR_IN_MB >> i & 1 != 0,
            };
            let mut top = [S::default(); 8];
            let mut left = [S::default(); 4];
            if top_ok {
                let n = if tr { 8 } else { 4 };
                top[..n].copy_from_slice(&self.y[at - s..][..n]);
                if !tr {
                    let last = top[3];
                    top[4..].fill(last);
                }
            }
            if left_ok {
                for (r, l) in left.iter_mut().enumerate() {
                    *l = self.y[at + r * s - 1];
                }
            }
            // The modes that read the corner need both sides anyway.
            let corner = if top_ok && left_ok {
                self.y[at - s - 1]
            } else {
                S::default()
            };
            let mode = self.m.i4[raster(x, y)];
            let near = Near {
                top_ok,
                left_ok,
                corner_ok: top_ok && left_ok,
                top,
                left,
                corner,
            };
            let p = S::pred4(mode, &near, self.h.depth[0]);
            if self.m.nnz[raster(x, y)] != 0 {
                let b = &self.co.luma[i];
                S::add4::<false>(b, &q, 0, &p, (0, 4), self.y, (at, s), self.h.depth[0]);
            } else {
                for (r, row) in p.chunks_exact(4).enumerate() {
                    self.y[at + r * s..][..4].copy_from_slice(row);
                }
            }
        }
    }

    fn recon_i8(&mut self, ok: &IntraOk) {
        let (o, s) = self.place(self.w * 16, 16);
        let q = self.dq8(0);
        for k in 0..4 {
            let (x, y) = (k & 1, k >> 1);
            let at = o + y * 8 * s + x * 8;
            let top_ok = y > 0 || ok.top;
            let left_ok = x > 0 || ok.left[2 * y];
            let tr = [ok.top, ok.c, true, false][k];
            let d_ok = [ok.d, ok.top, ok.left[1], true][k];
            let mut top = [S::default(); 16];
            let mut left = [S::default(); 8];
            if top_ok {
                let n = if tr { 16 } else { 8 };
                top[..n].copy_from_slice(&self.y[at - s..][..n]);
                if !tr {
                    let last = top[7];
                    top[8..].fill(last);
                }
            }
            if left_ok {
                for (r, l) in left.iter_mut().enumerate() {
                    *l = self.y[at + r * s - 1];
                }
            }
            let corner = if d_ok {
                self.y[at - s - 1]
            } else {
                S::default()
            };
            let mode = self.m.i4[raster(2 * x, 2 * y)];
            let near = Near {
                top_ok,
                left_ok,
                corner_ok: d_ok,
                top,
                left,
                corner,
            };
            let p = S::pred8(mode, &near, self.h.depth[0]);
            for (r, row) in p.chunks_exact(8).enumerate() {
                self.pred.y[r * 16..][..8].copy_from_slice(row);
            }
            self.add_8x8(k, &q, at, s, 0);
        }
    }

    fn recon_i16(&mut self, ok: &IntraOk, mode: u32) {
        let (o, s) = self.place(self.w * 16, 16);
        let left_ok = ok.left == [true; 4];
        let mut top = [S::default(); 16];
        let mut left = [S::default(); 16];
        let mut corner = S::default();
        if ok.top {
            top.copy_from_slice(&self.y[o - s..][..16]);
        }
        if left_ok {
            for (r, l) in left.iter_mut().enumerate() {
                *l = self.y[o + r * s - 1];
            }
            if ok.top {
                corner = self.y[o - s - 1];
            }
        }
        let mode = I16Mode::from_id(mode);
        let near = Near {
            top_ok: ok.top,
            left_ok,
            corner_ok: ok.top && left_ok,
            top,
            left,
            corner,
        };
        let p = S::pred16(mode, &near, self.h.depth[0]);
        let qp = self.m.qp;
        let w00 = self.h.scaling.as_ref().map(|(w, _)| w[0][0]);
        let dc = inverse_quant_luma_dc_scan(&self.co.dc, qp, w00);
        let q = self.dq(qp, 0);
        for (i, &(x, y)) in LUMA_4X4_SCAN_XY.iter().enumerate() {
            let (po, ro) = (y * 64 + x * 4, o + y * 4 * s + x * 4);
            let d = dc[raster(x, y)];
            if self.m.nnz[raster(x, y)] != 0 {
                let b = &self.co.luma[i];
                S::add4::<true>(b, &q, d, &p, (po, 16), self.y, (ro, s), self.h.depth[0]);
            } else {
                let d = d.wrapping_add(32) >> 6;
                S::add_flat(d, &p, (po, 16), self.y, (ro, s), self.h.depth[0]);
            }
        }
    }

    fn recon_chroma_intra(&mut self, ok: &IntraOk) {
        let (o, s) = self.place(self.w * 8, 8);
        let halves = [ok.left[0], ok.left[2]];
        let mode = self.m.chroma_mode;
        for c in 0..2 {
            let plane = if c == 0 { &*self.u } else { &*self.v };
            let mut top = [S::default(); 8];
            let mut left = [S::default(); 8];
            let mut corner = S::default();
            if ok.top {
                top.copy_from_slice(&plane[o - s..][..8]);
            }
            for (r, l) in left.iter_mut().enumerate() {
                if halves[r >> 2] {
                    *l = plane[o + r * s - 1];
                }
            }
            if ok.top && halves[0] {
                corner = plane[o - s - 1];
            }
            let mut near = Near {
                top_ok: ok.top,
                left_ok: halves[0],
                corner_ok: ok.top && halves[0],
                top,
                left,
                corner,
            };
            self.pred.c[c] = S::pred_chroma(mode, &near, self.h.depth[1]);
            if halves[0] != halves[1] && mode == 0 {
                // Constrained intra prediction beside a frame pair: the upper
                // and lower halves see different left macroblocks.
                near.left_ok = halves[1];
                let low = S::pred_chroma(0, &near, self.h.depth[1]);
                self.pred.c[c][32..].copy_from_slice(&low[32..]);
            }
        }
        self.recon_chroma(1);
    }
}

impl Window {
    /// The same block, from every other line of a frame, as an offset into the
    /// frame's plane and a window the kernels accept. `frac` is the number of
    /// fraction bits, `before` / `after` the lines the filter reads around the
    /// block. `None` if it would read above or below the picture, where the frame's
    /// padding repeats the wrong line for one of the fields, or past the padding
    /// at the sides.
    #[inline]
    fn in_frame(&self, par: usize, frac: u32, before: i32, after: i32) -> Option<(usize, Self)> {
        let (pw, ph, pad) = self.size;
        let y = self.at.1 as i32 + (self.mv.1 >> frac);
        let x = self.at.0 as i32 + (self.mv.0 >> frac);
        let (pad_x, width) = (pad as i32, (pw + pad) as i32);
        if y < before
            || y + self.block.1 as i32 + after > ph as i32
            || x - before < -pad_x
            || x + self.block.0 as i32 + after > width
            || ph <= pad
        {
            return None;
        }
        // Line 0 of the field is frame line `pad + par`. With twice the stride the
        // kernels put line 0 at `pad` strides, `pad / 2` too far; the vector
        // takes that back.
        let lift = (pad as i32 / 2) << frac;
        Some((
            par * (pw + 2 * pad),
            Self {
                // As tall as the plane allows: the kernels check its length.
                size: (pw, ph - pad - 1, pad),
                mv: (self.mv.0, self.mv.1 - lift),
                ..*self
            },
        ))
    }

    /// Copies the samples a block needs, with the picture's edges repeated, into a
    /// small picture of its own: a 16x16 (luma, `pad` 16) or 8x8 (chroma, `pad` 8)
    /// one whose padding holds the `before` / `after` samples around the block.
    /// Returns the window that reads it.
    ///
    /// The padding is the usual one because the kernels take no other (see `luma`).
    #[cold]
    fn gather<S: Sample>(
        &self,
        p: &[S],
        par: usize,
        frac: u32,
        (before, after): (usize, usize),
        t: &mut [S],
    ) -> Self {
        let (pw, ph, pad) = self.size;
        let stride = pw + 2 * pad;
        let from = self.at.0 as i32 + (self.mv.0 >> frac) - before as i32 + pad as i32;
        let y0 = self.at.1 as i32 + (self.mv.1 >> frac) - before as i32;
        let tw = self.block.0 + before + after;
        let rows = t.chunks_exact_mut(3 * pad).skip(pad - before);
        for (r, row) in rows.take(self.block.1 + before + after).enumerate() {
            let row = &mut row[pad - before..][..tw];
            let y = (y0 + r as i32).clamp(0, ph as i32 - 1) as usize;
            // The line with its padding, which repeats the edge samples.
            let line = (pad + 2 * y + par) * stride;
            let line = p.get(line..line + stride).unwrap_or(&[]);
            let src = usize::try_from(from).ok();
            if let Some(src) = src.and_then(|f| line.get(f..f + tw)) {
                row.copy_from_slice(src);
                continue;
            }
            for (k, s) in row.iter_mut().enumerate() {
                let x = (from + k as i32).clamp(0, stride as i32 - 1);
                *s = line.get(x as usize).copied().unwrap_or_default();
            }
        }
        let mask = (1 << frac) - 1;
        Self {
            size: (pad, pad, pad),
            at: (0, 0),
            mv: (self.mv.0 & mask, self.mv.1 & mask),
            ..*self
        }
    }

    #[inline]
    fn field_luma<S: Sample>(&self, p: &[S], par: usize, out: &mut [S]) {
        if let Some((o, win)) = self.in_frame(par, 2, 2, 3) {
            let stride = 2 * (self.size.0 + 2 * self.size.2);
            return S::mc_luma(&win, p.get(o..).unwrap_or(&[]), stride, out);
        }
        let mut t = [S::default(); 48 * 48];
        let win = self.gather(p, par, 2, (2, 3), &mut t);
        S::mc_luma(&win, &t, 48, out);
    }

    #[inline]
    fn field_chroma<S: Sample>(&self, p: [&[S]; 2], par: usize, out: [&mut [S]; 2]) {
        if let Some((o, win)) = self.in_frame(par, 3, 0, 1) {
            let stride = 2 * (self.size.0 + 2 * self.size.2);
            return S::mc_chroma(&win, p.map(|p| p.get(o..).unwrap_or(&[])), stride, out);
        }
        let mut t = [[S::default(); 24 * 24]; 2];
        let [tu, tv] = &mut t;
        self.gather(p[0], par, 3, (0, 1), tu);
        let win = self.gather(p[1], par, 3, (0, 1), tv);
        S::mc_chroma(&win, [&t[0], &t[1]], 24, out);
    }
}

/// Where a macroblock's syntax elements come from.
enum Syn<'s, 'd> {
    Vlc(&'s mut BitReader<'d>),
    Bac(&'s mut Cabac<'d>),
}

struct IntraOk {
    top: bool,
    c: bool,
    d: bool,
    left: [bool; 4],
}

/// How a co-located vector converts to the current macroblock's lines.
#[derive(Clone, Copy, PartialEq)]
enum Scale {
    Same,
    ToField,
    ToFrame,
}

struct Col {
    mv: [i16; 2],
    ref_idx: i8,
    rid: i32,
    scale: Scale,
}

/// Order-count distances of the current picture and of list 1's picture from
/// list 0's.
fn distances(cur: i32, p0: i32, p1: i32) -> (i32, i32) {
    let d = |a: i32, b: i32| a.saturating_sub(b).clamp(-128, 127);
    (d(cur, p0), d(p1, p0))
}

/// `DistScaleFactor` (8-197, 8-198). `td` is not 0.
fn scale_factor(tb: i32, td: i32) -> i32 {
    let tx = (16384 + (td / 2).abs()) / td;
    ((tb * tx + 32) >> 6).clamp(-1024, 1023)
}

/// Copies a packed block into a buffer of `stride` samples a row.
#[inline]
fn place_block<S: Sample>(
    dst: &mut [S],
    stride: usize,
    (x, y): (usize, usize),
    src: &[S],
    (w, h): (usize, usize),
) {
    // Constant widths: a runtime one makes every row a call.
    macro_rules! rows {
        ($n:expr) => {
            for (r, row) in src.chunks_exact($n).enumerate().take(h) {
                dst[(y + r) * stride + x..][..$n].copy_from_slice(row);
            }
        };
    }
    match w {
        8 => rows!(8),
        4 => rows!(4),
        _ => rows!(2),
    }
}

// ===========================================================================
// Coefficient parsing
// ===========================================================================

/// Coefficient counts of the macroblock's 4x4 blocks, with the neighbours' in
/// row 0 and column 0. 0xFF = not available.
#[derive(Default)]
struct Counts {
    y: [[u8; 5]; 5],
    c: [[[u8; 3]; 3]; 2],
}

/// `nC` of a block from its left and upper neighbours (§9.2.1).
#[inline]
fn vlc_nc(a: u8, b: u8) -> i32 {
    match (a, b) {
        (0xFF, 0xFF) => 0,
        (0xFF, n) | (n, 0xFF) => n as i32,
        (a, b) => (a as i32 + b as i32 + 1) >> 1,
    }
}

/// Moves a block from field-scan to frame-scan order. `AC` = 1 when entry 0 is
/// scan position 1.
fn to_frame_scan<const AC: usize>(b: &mut [i32; 16]) {
    let f = *b;
    *b = [0; 16];
    for k in AC..16 {
        b[F2Z[k] - AC] = f[k - AC];
    }
}

/// One CAVLC block. Deep samples have levels past 16 bits.
#[inline(always)]
fn vlc_block<const MAX: usize, const N: usize, S: Sample>(
    r: &mut BitReader,
    nc: i32,
    out: &mut [i32; N],
) -> Result<u8, OutOfData> {
    if S::DEEP {
        decode_residual_block_deep::<MAX, N>(r, nc, out)
    } else {
        decode_residual_block_into::<MAX, N>(r, nc, out)
    }
}

fn residual_vlc<const FLD: bool, S: Sample>(
    r: &mut BitReader,
    m: &Mb,
    co: &mut Coef,
    n: &mut Counts,
) -> MbResult<()> {
    let i16x16 = m.kind == Kind::I16;
    let nc = |n: &Counts, x: usize, y: usize| vlc_nc(n.y[y + 1][x], n.y[y][x + 1]);
    if i16x16 {
        co.dc = [0; 16];
        vlc_block::<16, 16, S>(r, nc(n, 0, 0), &mut co.dc)?;
        if FLD {
            to_frame_scan::<0>(&mut co.dc);
        }
    }
    for i in 0..16 {
        if m.cbp >> (i >> 2) & 1 == 0 {
            continue;
        }
        let (x, y) = LUMA_4X4_SCAN_XY[i];
        let ctx = nc(n, x, y);
        let mut b = [0i32; 16];
        let count = if i16x16 {
            vlc_block::<15, 16, S>(r, ctx, &mut b)?
        } else {
            vlc_block::<16, 16, S>(r, ctx, &mut b)?
        };
        n.y[y + 1][x + 1] = count;
        if m.t8 {
            // Four interleaved 4x4 blocks make up the 8x8 block.
            let d = &mut co.luma8[i >> 2];
            if i & 3 == 0 {
                *d = [0; 64];
            }
            if count != 0 {
                let scan = if FLD { &FIELD8 } else { &ZZ8_RASTER };
                for (k, &v) in b.iter().enumerate() {
                    d[scan[(4 * k + (i & 3)) & 63] & 63] = v;
                }
            }
        } else if count != 0 {
            if FLD && i16x16 {
                to_frame_scan::<1>(&mut b);
            } else if FLD {
                to_frame_scan::<0>(&mut b);
            }
            co.luma[i] = b;
        }
    }
    if m.cbp >> 4 != 0 {
        co.cdc = [[0; 4]; 2];
        for b in co.cdc.iter_mut() {
            vlc_block::<4, 4, S>(r, -1, b)?;
        }
    }
    if m.cbp >> 4 == 2 {
        for c in 0..2 {
            for k in 0..4 {
                let (x, y) = (k & 1, k >> 1);
                let t = &mut n.c[c];
                let ctx = vlc_nc(t[y + 1][x], t[y][x + 1]);
                let mut b = [0i32; 16];
                let count = vlc_block::<15, 16, S>(r, ctx, &mut b)?;
                t[y + 1][x + 1] = count;
                if count != 0 {
                    if FLD {
                        to_frame_scan::<1>(&mut b);
                    }
                    co.cac[c][k] = b;
                }
            }
        }
    }
    Ok(())
}

/// The part of a level past 2 (9.3.2.3), with room for the levels of deep samples:
/// a unary prefix of at most 13, then an Exp-Golomb code.
fn deep_level(e: &mut Eng, data: &[u8], ctx: &mut Ctx, c: usize) -> i32 {
    let mut n = 0;
    while n < 13 && e.decode_decision(data, ctx, c) != 0 {
        n += 1;
    }
    if n < 13 {
        return n;
    }
    let mut k = 0;
    // No level of a 14-bit stream needs more; damaged data must not run on.
    while k < 22 && e.decode_bypass(data) != 0 {
        n += 1 << k;
        k += 1;
    }
    for b in (0..k).rev() {
        n += (e.decode_bypass(data) as i32) << b;
    }
    n
}

/// One CABAC coefficient block (§9.3.3.1.3). `cbf` is the coded-block-flag
/// context increment, `None` for an 8x8 block, which has no flag. Coefficients
/// land at their frame-scan index (4x4) or raster position (8x8).
#[inline(always)]
fn block_bac<const FLD: bool, const RP: usize, const N: usize, S: Sample>(
    e: &mut Eng,
    data: &[u8],
    ctx: &mut Ctx,
    cbf: Option<usize>,
    out: &mut [i32; N],
) -> u8 {
    if let Some(inc) = cbf {
        if e.decode_decision(data, ctx, 85 + RES_CBF[RP] + inc) == 0 {
            return 0;
        }
    }
    *out = [0; N];
    let is8 = N == 64;
    let (map, last) = match (is8, FLD) {
        (true, false) => (402, 417),
        (true, true) => (436, 451),
        (false, false) => (105 + RES_MAP[RP], 166 + RES_MAP[RP]),
        (false, true) => (277 + RES_MAP[RP], 338 + RES_MAP[RP]),
    };
    let max = RES_MAXPOS[RP] as usize;
    let mut sig = 0u64;
    let mut ended = false;
    for i in 0..max {
        let (a, b) = if is8 {
            let m = if FLD { &SIG8X8_FIELD } else { &SIG8X8 };
            (m[i & 63] as usize, LAST8X8[i & 63] as usize)
        } else {
            (i, i)
        };
        if e.decode_decision(data, ctx, map + a) != 0 {
            sig |= 1 << i;
            if e.decode_decision(data, ctx, last + b) != 0 {
                ended = true;
                break;
            }
        }
    }
    if !ended {
        sig |= 1 << max;
    }
    let n = sig.count_ones() as u8;
    let one = 227 + RES_ONE[RP];
    let abs = one + 5;
    let maxc2 = RES_MAXC2[RP] as usize;
    let ac = (RP == RP_I16_AC || RP == RP_CHROMA_AC) as usize;
    let (mut c1, mut c2) = (1usize, 0usize);
    while sig != 0 {
        let i = 63 - sig.leading_zeros() as usize;
        sig &= !(1 << i);
        let mut level = 1 + e.decode_decision(data, ctx, one + c1) as i32;
        if level == 2 {
            level += if S::DEEP {
                deep_level(e, data, ctx, abs + c2)
            } else {
                cabac_ueg_level(e, data, ctx, abs + c2) as i32
            };
            c2 = (c2 + 1).min(maxc2);
            c1 = 0;
        } else if c1 != 0 {
            c1 = (c1 + 1).min(4);
        }
        if e.decode_bypass_sign() != 0 {
            level = -level;
        }
        let at = match (N, FLD) {
            (64, true) => FIELD8[i & 63],
            (64, false) => ZZ8_RASTER[i & 63],
            (16, true) => F2Z[(i + ac) & 15].wrapping_sub(ac),
            _ => i,
        };
        out[at & (N - 1)] = level;
    }
    n
}

/// All coefficients of a macroblock, CABAC. `dc` holds the DC flags of the left
/// and upper macroblocks.
fn residual_bac<const FLD: bool, S: Sample>(
    cab: &mut Cabac,
    m: &mut Mb,
    co: &mut Coef,
    n: &mut Counts,
    dc: [u16; 2],
) {
    let (data, mut eng, ctx) = cab.view();
    let e = &mut eng;
    let intra = m.intra();
    let on = |n: u8| if n == 0xFF { intra } else { n != 0 } as usize;
    let inc = |a: u8, b: u8| Some(on(a) + 2 * on(b));
    let dc_inc = |bit: usize| Some((dc[0] >> bit & 1) as usize + 2 * (dc[1] >> bit & 1) as usize);
    let cbp = m.cbp;
    let i16x16 = m.kind == Kind::I16;
    if i16x16 {
        co.dc = [0; 16];
        let c = block_bac::<FLD, RP_I16_DC, 16, S>(e, data, ctx, dc_inc(RP_I16_DC), &mut co.dc);
        m.cbf_dc |= ((c != 0) as u16) << RP_I16_DC;
    }
    for k in 0..4 {
        if cbp >> k & 1 == 0 {
            continue;
        }
        if m.t8 {
            let c = block_bac::<FLD, RP_LUMA_8X8, 64, S>(e, data, ctx, None, &mut co.luma8[k]);
            let (x, y) = (2 * (k & 1), 2 * (k >> 1));
            for (dy, dx) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
                n.y[y + dy][x + dx] = c;
            }
            continue;
        }
        for i in 4 * k..4 * k + 4 {
            let (x, y) = LUMA_4X4_SCAN_XY[i];
            let c = inc(n.y[y + 1][x], n.y[y][x + 1]);
            let b = &mut co.luma[i];
            n.y[y + 1][x + 1] = if i16x16 {
                block_bac::<FLD, RP_I16_AC, 16, S>(e, data, ctx, c, b)
            } else {
                block_bac::<FLD, RP_LUMA_4X4, 16, S>(e, data, ctx, c, b)
            };
        }
    }
    if cbp >> 4 != 0 {
        for c in 0..2 {
            co.cdc[c] = [0; 4];
            let bit = RP_CHROMA_DC + c;
            let k = block_bac::<FLD, RP_CHROMA_DC, 4, S>(e, data, ctx, dc_inc(bit), &mut co.cdc[c]);
            m.cbf_dc |= ((k != 0) as u16) << bit;
        }
    }
    if cbp >> 4 == 2 {
        for c in 0..2 {
            for k in 0..4 {
                let (x, y) = (k & 1, k >> 1);
                let t = &mut n.c[c];
                let i = inc(t[y + 1][x], t[y][x + 1]);
                let b = &mut co.cac[c][k];
                t[y + 1][x + 1] = block_bac::<FLD, RP_CHROMA_AC, 16, S>(e, data, ctx, i, b);
            }
        }
    }
    cab.commit(eng);
}

// ===========================================================================
// Loop filter (§8.7)
// ===========================================================================

/// The loop filter over rows of one picture: a frame, or one field of it.
struct Filter<'a, S: Sample> {
    w: usize,
    mbs: &'a [Mb],
    slices: &'a [SliceDb],
    y: &'a mut [S],
    u: &'a mut [S],
    v: &'a mut [S],
    /// `Some(parity)` for a field picture.
    field_pic: Option<usize>,
    mbaff: bool,
    depth: [u8; 2],
}

/// Whether the motion of two blocks differs enough to filter between them.
/// `lim` is the vertical limit in quarter samples of the blocks' own lines.
#[inline]
fn motion_differs(p: &Mb, pb: usize, q: &Mb, qb: usize, lim: i32) -> bool {
    let (p8, q8) = (quad(pb), quad(qb));
    let (p0, p1) = (p.rid[0][p8], p.rid[1][p8]);
    let (q0, q1) = (q.rid[0][q8], q.rid[1][q8]);
    let far = |lp: usize, lq: usize| {
        let (a, b) = (p.mv[lp][pb], q.mv[lq][qb]);
        (a[0] as i32 - b[0] as i32).abs() >= 4 || (a[1] as i32 - b[1] as i32).abs() >= lim
    };
    let straight = p0 == q0 && p1 == q1;
    let crossed = p0 == q1 && p1 == q0;
    match (straight, crossed) {
        (false, false) => true,
        (true, false) => far(0, 0) || far(1, 1),
        (false, true) => far(0, 1) || far(1, 0),
        (true, true) => (far(0, 0) || far(1, 1)) && (far(0, 1) || far(1, 0)),
    }
}

/// One side pair of an edge: the macroblocks and the 4x4 blocks along it.
struct Sides<'m> {
    p: &'m Mb,
    pb: [usize; 4],
    q: &'m Mb,
    qb: [usize; 4],
}

impl Sides<'_> {
    /// Boundary strengths (§8.7.2.1). `intra` is the strength beside an intra
    /// macroblock, `mixed` says one side is frame coded and the other field.
    fn strengths(&self, intra: u8, lim: i32, mixed: bool) -> [u8; 4] {
        let (p, q) = (self.p, self.q);
        if p.intra() || q.intra() {
            return [intra; 4];
        }
        let (pbs, qbs) = (&self.pb, &self.qb);
        let coded = |i: usize| (p.nz >> pbs[i] | q.nz >> qbs[i]) & 1 != 0;
        if mixed || (p.uniform && q.uniform) {
            // The same answer all along the edge.
            let moved = mixed || motion_differs(p, pbs[0], q, qbs[0], lim);
            return core::array::from_fn(|i| if coded(i) { 2 } else { moved as u8 });
        }
        if p.whole8 && q.whole8 {
            // One answer per 8x8 block, and none within one.
            let inner = core::ptr::eq(p, q) && quad(pbs[0]) == quad(qbs[0]);
            let moved = [0, 2].map(|i| !inner && motion_differs(p, pbs[i], q, qbs[i], lim));
            return core::array::from_fn(|i| if coded(i) { 2 } else { moved[i >> 1] as u8 });
        }
        core::array::from_fn(|i| {
            if coded(i) {
                2
            } else {
                motion_differs(p, pbs[i], q, qbs[i], lim) as u8
            }
        })
    }
}

/// Offset of an edge's first sample in a plane, and the plane's row distance.
type At = (usize, usize);

const COLS: [[usize; 4]; 4] = [[0, 4, 8, 12], [1, 5, 9, 13], [2, 6, 10, 14], [3, 7, 11, 15]];
const ROWS: [[usize; 4]; 4] = [[0, 1, 2, 3], [4, 5, 6, 7], [8, 9, 10, 11], [12, 13, 14, 15]];

#[inline]
fn avg(a: u8, b: u8) -> i32 {
    (a as i32 + b as i32 + 1) >> 1
}

impl<S: Sample> Filter<'_, S> {
    fn run(&mut self, rows: core::ops::Range<usize>) {
        let step = if self.mbaff { 2 } else { 1 };
        for y in rows.step_by(step) {
            for x in 0..self.w {
                for k in 0..step {
                    self.mb(x, y + k);
                }
            }
        }
    }

    fn edge(&mut self, dir: EdgeDir, y: At, c: Option<At>, bs: [u8; 4], s: &Sides, sl: SliceDb) {
        if bs == [0; 4] {
            return;
        }
        let (p, q) = (s.p, s.q);
        let e = self.edge_qp(0, p.qp, q.qp, sl);
        S::luma_edge(self.y, y, dir, bs, e, self.depth[0]);
        if let Some(at) = c {
            let e = [0, 1].map(|k| self.edge_qp(1, p.qpc[k], q.qpc[k], sl));
            S::chroma_edge([self.u, self.v], at, dir, bs, e, self.depth[1]);
        }
    }

    /// The filter's QP between two macroblocks, for luma (0) or chroma (1). The
    /// stored ones carry the bit-depth offset, and their average does too.
    #[inline(always)]
    fn edge_qp(&self, c: usize, p: u8, q: u8, sl: SliceDb) -> EdgeQp {
        let off = if S::DEEP {
            6 * (self.depth[c] as i32 - 8)
        } else {
            0
        };
        EdgeQp {
            qp: avg(p, q) - off,
            oa: sl.oa,
            ob: sl.ob,
        }
    }

    fn mb(&mut self, mx: usize, my: usize) {
        use EdgeDir::{Horizontal, Vertical};
        let w = self.w;
        let idx = my * w + mx;
        let mbs = self.mbs;
        let q = &mbs[idx];
        let Some(&sl) = self.slices.get((q.slice as usize).wrapping_sub(1)) else {
            return;
        };
        if sl.idc == 1 {
            return;
        }
        let usable = |i: usize| sl.idc != 2 || mbs[i].slice == q.slice;
        let (lw, cw) = (w * 16, w * 8);
        let place = |pw: usize, n: usize| match self.field_pic {
            Some(par) => ((my * n * 2 + par) * pw + mx * n, 2 * pw),
            None if q.field => (((my & !1) * n + (my & 1)) * pw + mx * n, 2 * pw),
            None => (my * n * pw + mx * n, pw),
        };
        let (yo, ys) = place(lw, 16);
        let (co, cs) = place(cw, 8);
        // Half as many field lines make the same distance.
        let lim = if q.field { 2 } else { 4 };
        let cur = (Some((co, cs)), (yo, ys));
        // Nothing to do inside an uncoded macroblock with one motion vector.
        let inside = q.intra() || q.nz != 0 || !q.uniform;
        let skip4 = |e: usize| q.t8 && e & 1 == 1;

        if mx > 0 {
            let pair = (my & !1) * w + mx - 1;
            if self.mbaff && mbs[pair].field != q.field {
                if usable(pair) {
                    self.mixed_left(q, pair, my & 1, (yo, ys), (co, cs), sl);
                }
            } else if usable(idx - 1) {
                let s = Sides {
                    p: &mbs[idx - 1],
                    pb: COLS[3],
                    q,
                    qb: COLS[0],
                };
                self.edge(Vertical, cur.1, cur.0, s.strengths(4, lim, false), &s, sl);
            }
        }
        for e in 1..4 {
            if inside && !skip4(e) {
                let s = Sides {
                    p: q,
                    pb: COLS[e - 1],
                    q,
                    qb: COLS[e],
                };
                let c = (e == 2).then_some((co + 4, cs));
                let bs = s.strengths(3, lim, false);
                self.edge(Vertical, (yo + 4 * e, ys), c, bs, &s, sl);
            }
        }

        let above = |i: usize| Sides {
            p: &mbs[i],
            pb: ROWS[3],
            q,
            qb: ROWS[0],
        };
        let intra = if q.field { 3 } else { 4 };
        if !self.mbaff || (!q.field && my & 1 == 1) {
            if my > 0 && usable(idx - w) {
                let s = above(idx - w);
                let bs = s.strengths(intra, lim, false);
                self.edge(Horizontal, cur.1, cur.0, bs, &s, sl);
            }
        } else if my >= 2 && usable(((my & !1) - 2) * w + mx) {
            let pair = ((my & !1) - 2) * w + mx;
            let pf = mbs[pair].field;
            if !q.field && pf {
                // A frame macroblock under a field pair: its rows are filtered
                // as two fields.
                for par in 0..2 {
                    let s = above(pair + par * w);
                    let bs = s.strengths(3, lim, true);
                    let c = Some((co + par * cw, 2 * cw));
                    self.edge(Horizontal, (yo + par * lw, 2 * lw), c, bs, &s, sl);
                }
            } else {
                let n = if q.field && pf { my & 1 } else { 1 };
                let s = above(pair + n * w);
                let bs = s.strengths(intra, lim, q.field != pf);
                self.edge(Horizontal, cur.1, cur.0, bs, &s, sl);
            }
        }
        for e in 1..4 {
            if inside && !skip4(e) {
                let s = Sides {
                    p: q,
                    pb: ROWS[e - 1],
                    q,
                    qb: ROWS[e],
                };
                let c = (e == 2).then_some((co + 4 * cs, cs));
                let bs = s.strengths(3, lim, false);
                self.edge(Horizontal, (yo + 4 * e * ys, ys), c, bs, &s, sl);
            }
        }
    }

    /// The left edge between a frame pair and a field pair: each row of the
    /// current macroblock meets its own left macroblock.
    fn mixed_left(&mut self, q: &Mb, pair: usize, bottom: usize, y: At, c: At, sl: SliceDb) {
        let mbs = self.mbs;
        let w = self.w;
        // Left macroblock and strength for luma row `l`.
        let at = |l: usize| {
            let (i, row) = if q.field {
                let r = 2 * l + bottom;
                (pair + (r >> 4) * w, r & 15)
            } else {
                let r = l + 16 * bottom;
                (pair + (r & 1) * w, r >> 1)
            };
            let p = &mbs[i];
            let coded = (p.nz >> raster(3, row >> 2) | q.nz >> raster(0, l >> 2)) & 1;
            let bs = if p.intra() || q.intra() {
                4
            } else {
                1 + coded as u8
            };
            (p, bs)
        };
        for l in 0..16 {
            let (p, bs) = at(l);
            let e = self.edge_qp(0, p.qp, q.qp, sl);
            S::luma_line(self.y, y.0 + l * y.1, bs, e, self.depth[0]);
        }
        for r in 0..8 {
            let l = if q.field {
                2 * r
            } else {
                (r >> 1) * 4 + (r & 1)
            };
            let (p, bs) = at(l);
            let e = [0, 1].map(|k| self.edge_qp(1, p.qpc[k], q.qpc[k], sl));
            S::chroma_line(self.u, c.0 + r * c.1, bs, e[0], self.depth[1]);
            S::chroma_line(self.v, c.0 + r * c.1, bs, e[1], self.depth[1]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_visit_every_position_once() {
        let mut a = FIELD4;
        a.sort_unstable();
        assert!(a.iter().copied().eq(0..16));
        let mut b = FIELD8;
        b.sort_unstable();
        assert!(b.iter().copied().eq(0..64));
        // Through the frame scan, a field-scan block lands where the field scan
        // puts it.
        assert!((0..16).all(|k| ZIG4[F2Z[k]] == FIELD4[k]));
    }

    /// Reading a field out of the frame's planes against reading its own.
    #[test]
    fn fields_read_from_the_frame() {
        fields_read::<u8>();
        fields_read::<u16>();
    }

    fn fields_read<S: Sample + core::fmt::Debug>() {
        let (w, h) = (64, 96);
        let y: Vec<S> = (0..w * h)
            .map(|i| S::from_i32((i * i * 31 % 251) as i32))
            .collect();
        let c: Vec<S> = (0..w * h / 4)
            .map(|i| S::from_i32((i * i * 17 % 251) as i32))
            .collect();
        let pool = &mut vec![vec![S::from_i32(7); 9000]; 2];
        let whole = Pic::new(0, w, h, [8; 2]);
        whole.store(FRM, [&y, &c, &c], pool);
        let split = Pic::new(1, w, h, [8; 2]);
        split.store(TOP, [&y, &c, &c], pool);
        split.store(BOT, [&y, &c, &c], pool);
        let mut seed = 5u32;
        let mut next = |n: u32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ((seed >> 8) % n) as i32
        };
        // Hours under Miri in full; the native run on every PR does them all.
        for _ in 0..if cfg!(miri) { 200 } else { 20000 } {
            let (bw, bh) = ([4, 8, 16][next(3) as usize], [4, 8, 16][next(3) as usize]);
            let at = (
                next((w - bw) as u32 / 4 + 1) as usize * 4,
                next((h / 2 - bh) as u32 / 4 + 1) as usize * 4,
            );
            let mv = (next(500) - 250, next(400) - 200);
            let par = next(2) as usize;
            let (Some((f, Some(_))), Some((s, None))) = (whole.source(par), split.source(par))
            else {
                panic!("sources");
            };
            let l = Window {
                size: (w, h / 2, crate::LPAD),
                at,
                block: (bw, bh),
                mv,
                depth: 8,
            };
            let (mut a, mut b) = ([S::default(); 256], [S::default(); 256]);
            l.field_luma(&f.0[0], par, &mut a[..bw * bh]);
            S::mc_luma(&l, &s.0[0], w + 2 * crate::LPAD, &mut b[..bw * bh]);
            assert!(a == b, "luma {at:?} {bw}x{bh} {mv:?} {par}");
            let k = Window {
                size: (w / 2, h / 4, crate::CPAD),
                at: (at.0 / 2, at.1 / 2),
                block: (bw / 2, bh / 2),
                mv,
                depth: 8,
            };
            let n = bw * bh / 4;
            let (mut a, mut b) = ([[S::default(); 64]; 2], [[S::default(); 64]; 2]);
            let [u, v] = &mut a;
            k.field_chroma([&f.0[1], &f.0[2]], par, [&mut u[..n], &mut v[..n]]);
            let [u, v] = &mut b;
            let stride = w / 2 + 2 * crate::CPAD;
            S::mc_chroma(&k, [&s.0[1], &s.0[2]], stride, [&mut u[..n], &mut v[..n]]);
            assert!(a == b, "chroma {at:?} {bw}x{bh} {mv:?} {par}");
        }
    }

    #[test]
    fn two_fields_weave_into_the_frame() {
        let (w, h) = (16, 32);
        let y: Vec<u8> = (0..w * h).map(|i| (i * 31 % 251) as u8).collect();
        let c: Vec<u8> = (0..w * h / 4).map(|i| (i * 17 % 251) as u8).collect();
        let pool = &mut vec![vec![7; 4000]; 2];
        let whole = Pic::new(0, w, h, [8; 2]);
        whole.store(FRM, [&y, &c, &c], pool);
        let split = Pic::new(1, w, h, [8; 2]);
        split.store(TOP, [&y, &c, &c], pool);
        split.store(BOT, [&y, &c, &c], pool);
        split.prepare(FRM, pool);
        let get = |p: &Pic<u8>| p.views[FRM].get().map(|p| p.0.clone());
        assert_eq!(get(&whole), get(&split));
    }
}
