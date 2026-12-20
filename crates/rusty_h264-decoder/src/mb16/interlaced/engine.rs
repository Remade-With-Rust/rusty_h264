//! Pictures, reference lists and reference marking for the interlaced path: the
//! field-aware counterpart of what `lib.rs` does for progressive streams.

use super::*;
use crate::params::{ActiveSps, Pps};
use crate::{
    parse_mmco, parse_pred_weight_table, parse_ref_pic_list_modification, resolve_scaling,
    DecodeError, Decoder, Mmco, PocState,
};
use rusty_h264_common::YuvFrame;

/// A picture in the decoded picture buffer with at least one field marked as a
/// reference.
struct Entry<S> {
    pic: Arc<Pic<S>>,
    frame_num: u32,
    /// Order counts of the fields; `i32::MAX` for one not decoded.
    pocs: [i32; 2],
    /// Fields marked "used for short-term / long-term reference": bit 0 = top,
    /// bit 1 = bottom.
    short: u8,
    long: u8,
    long_idx: u32,
}

impl<S: Sample> Entry<S> {
    fn poc(&self) -> i32 {
        poc_of(self.pocs, FRM)
    }

    /// `FrameNumWrap` (8-27).
    fn wrap(&self, cur: u32, max: u32) -> i64 {
        let n = i64::from(self.frame_num);
        if self.frame_num > cur {
            n - i64::from(max)
        } else {
            n
        }
    }

    fn entry(&self, st: usize, long: bool) -> RefEnt<S> {
        RefEnt::new(&self.pic, st, self.pocs, long)
    }
}

/// Bits of the fields a picture structure covers.
fn bits(st: usize) -> u8 {
    [1, 2, 3][st]
}

/// The frame being decoded: one frame picture, or one or two field pictures.
struct Cur<S> {
    pic: Arc<Pic<S>>,
    planes: [Vec<S>; 3],
    grid: Vec<Mb>,
    slices: Vec<SliceDb>,
    /// Macroblock rows the loop filter has been over.
    filtered: usize,
    /// The picture being decoded.
    st: usize,
    /// Fields decoded completely.
    done: u8,
    pocs: [i32; 2],
    frame_num: u32,
    /// Macroblock address to go on from.
    next: usize,
    total: usize,
    mbaff: bool,
    /// Width in macroblocks.
    w: usize,
    is_ref: bool,
    is_idr: bool,
    /// The first picture of the frame was an IDR picture.
    idr_frame: bool,
    idr_long: bool,
    /// Carried memory-management operation 5.
    reset: bool,
    mmco: Vec<Mmco>,
    delta_bottom: i32,
    max_refs: usize,
    max_frame_num: u32,
    crop: Crop,
}

/// A finished frame on its way to the caller.
pub(crate) struct Finished<F> {
    pub poc: i32,
    /// Counts IDR periods, see `Decoder::period`.
    pub period: u32,
    pub frame: F,
}

/// A finished, cropped frame.
pub(crate) struct Planar<S> {
    pub width: usize,
    pub height: usize,
    pub depth: [u8; 2],
    pub planes: [Vec<S>; 3],
}

/// What an [`Engine`] needs from the decoder that owns it: the state that outlives
/// a switch between the two paths, and a place to put frames.
pub(crate) trait Host<S> {
    fn poc(&mut self) -> &mut PocState;
    fn prev_ref_frame_num(&mut self) -> &mut u32;
    fn period(&mut self) -> &mut u32;
    /// Planes to decode into, from a frame the caller handed back.
    fn spare(&mut self) -> Option<[Vec<S>; 3]>;
    /// Takes a finished frame with its order count. `reset`: it carried operation 5.
    fn output(&mut self, poc: i32, idr: bool, reset: bool, frame: Planar<S>);
}

pub(crate) struct Engine<S> {
    dpb: Vec<Entry<S>>,
    cur: Option<Box<Cur<S>>>,
    next_id: i32,
    /// Macroblock records and padded planes of pictures no longer needed.
    grids: Vec<Vec<Mb>>,
    planes: Vec<Vec<S>>,
}

impl<S> Default for Engine<S> {
    fn default() -> Self {
        Self {
            dpb: Vec::new(),
            cur: None,
            next_id: 0,
            grids: Vec::new(),
            planes: Vec::new(),
        }
    }
}

/// Slice header fields used here (§7.3.3).
struct Head {
    first_mb: usize,
    frame_num: u32,
    /// `TOP`, `BOT` or `FRM`.
    st: usize,
    mbaff: bool,
    is_idr: bool,
    nal_ref_idc: u8,
    poc_lsb: u32,
    delta_poc: [i32; 2],
    mods: [Vec<(u32, u32)>; 2],
    idr_long: bool,
    mmco: Vec<Mmco>,
    cabac_init_idc: u32,
    qp: u8,
    db: SliceDb,
    mb: Hdr,
}

fn parse_head(
    r: &mut BitReader,
    sps: &ActiveSps,
    pps: &Pps,
    is_idr: bool,
    nal_ref_idc: u8,
    first_mb: usize,
    slice_type: u32,
) -> Result<Option<Head>, DecodeError> {
    let (is_p, is_b) = (slice_type % 5 == 0, slice_type % 5 == 1);
    let frame_num = r.read_bits(sps.log2_max_frame_num)?;
    let mut st = FRM;
    if !sps.frame_mbs_only && r.read_bit()? {
        st = r.read_bit()? as usize;
    }
    let frame = st == FRM;
    if is_idr {
        r.read_ue()?;
    }
    let mut poc_lsb = 0;
    let mut delta_poc = [0i32; 2];
    let both = frame && pps.bottom_field_pic_order_present;
    if sps.pic_order_cnt_type == 0 {
        poc_lsb = r.read_bits(sps.log2_max_pic_order_cnt_lsb)?;
        if both {
            delta_poc[1] = r.read_se()?;
        }
    } else if sps.pic_order_cnt_type == 1 && !sps.delta_pic_order_always_zero {
        delta_poc[0] = r.read_se()?;
        if both {
            delta_poc[1] = r.read_se()?;
        }
    }
    // Redundant pictures are dropped, as on the progressive path.
    if pps.redundant_pic_cnt_present_flag && r.read_ue()? != 0 {
        return Ok(None);
    }
    let direct_spatial = is_b && r.read_bit()?;
    let mut num_ref = [0usize; 2];
    let mut mods = [Vec::new(), Vec::new()];
    if is_p || is_b {
        num_ref = [pps.num_ref_idx_l0_default as usize, 0];
        if is_b {
            num_ref[1] = pps.num_ref_idx_l1_default as usize;
        }
        let lists = 1 + is_b as usize;
        if r.read_bit()? {
            for n in num_ref.iter_mut().take(lists) {
                *n = (r.read_ue()? as usize).saturating_add(1);
            }
        }
        if num_ref.iter().any(|&n| n > 32) {
            return Err(DecodeError::Unsupported("num_ref_idx_active out of range"));
        }
        for m in mods.iter_mut().take(lists) {
            if r.read_bit()? {
                parse_ref_pic_list_modification(r, m)?;
            }
        }
    }
    let weight_mode = if is_p {
        pps.weighted_pred as u8
    } else if is_b {
        pps.weighted_bipred_idc
    } else {
        0
    };
    let weights = if weight_mode == 1 {
        parse_pred_weight_table(r, num_ref[0], num_ref[1], is_b)?
    } else {
        WeightTable::default()
    };
    let mut idr_long = false;
    let mut mmco = Vec::new();
    if nal_ref_idc != 0 {
        if is_idr {
            r.read_bit()?;
            idr_long = r.read_bit()?;
        } else {
            parse_mmco(r, &mut mmco)?;
        }
    }
    let mut cabac_init_idc = 0;
    if pps.entropy_coding_mode_flag && (is_p || is_b) {
        cabac_init_idc = r.read_ue()?;
        if cabac_init_idc > 2 {
            return Err(DecodeError::Unsupported("invalid cabac_init_idc"));
        }
    }
    // QPs carry the bit-depth offset from here on, so they start at 0.
    let off = 6 * (sps.depth[0] as i32 - 8);
    let qp = pps.pic_init_qp.saturating_add(r.read_se()?);
    let qp = (qp.clamp(-off, 51) + off) as u8;
    let mut db = SliceDb {
        idc: 0,
        oa: 0,
        ob: 0,
    };
    if pps.deblocking_filter_control_present_flag {
        db.idc = r.read_ue()?;
        if db.idc != 1 {
            db.oa = r.read_se()?.clamp(-6, 6) * 2;
            db.ob = r.read_se()?.clamp(-6, 6) * 2;
        }
    }
    Ok(Some(Head {
        first_mb,
        frame_num,
        st,
        mbaff: sps.mbaff && frame,
        is_idr,
        nal_ref_idc,
        poc_lsb,
        delta_poc,
        mods,
        idr_long,
        mmco,
        cabac_init_idc,
        qp,
        db,
        mb: Hdr {
            is_p,
            is_b,
            num_ref,
            direct_spatial,
            direct_8x8_inference: sps.direct_8x8_inference,
            t8_mode: pps.transform_8x8_mode_flag,
            constrained_intra: pps.constrained_intra_pred_flag,
            chroma_off: [
                pps.chroma_qp_index_offset,
                pps.second_chroma_qp_index_offset,
            ],
            transform_bypass: sps.transform_bypass,
            weight_mode,
            weights,
            depth: sps.depth,
            scaling: (sps.has_scaling || pps.pic_scaling_matrix_present)
                .then(|| resolve_scaling(sps, pps)),
        },
    }))
}

impl Engine<u8> {
    /// Takes over the references of the progressive path. `field_pocs` maps a
    /// picture's `frame_num` and order count to the counts of its two fields.
    pub(crate) fn adopt(refs: &[crate::Ref], field_pocs: &[(u32, i32, [i32; 2])]) -> Self {
        let mut e = Self::default();
        for (id, r) in refs.iter().enumerate() {
            let id = id as i32;
            let pic = Pic::new(id, r.cw, r.ch, [8; 2]);
            let planes = match r.frozen.get() {
                Some(f) => [f.py.clone(), f.pu.clone(), f.pv.clone()],
                None => [r.py.clone(), r.pu.clone(), r.pv.clone()],
            };
            let _ = pic.views[FRM].set(Planes(planes));
            let _ = pic.grids[FRM].set(adopt_grid(r, refs));
            let poc = r.pic_poc();
            let pocs = field_pocs
                .iter()
                .rev()
                .find(|(n, p, _)| *n == r.fn_num() && *p == poc)
                .map_or([poc; 2], |f| f.2);
            let long = r.is_long_term();
            e.dpb.push(Entry {
                pic: Arc::new(pic),
                frame_num: r.fn_num(),
                pocs,
                short: if long { 0 } else { 3 },
                long: if long { 3 } else { 0 },
                long_idx: r.lt_idx(),
            });
        }
        e.next_id = refs.len() as i32;
        e
    }
}

impl<S: Sample> Engine<S> {
    /// Whether a picture with this header is the second field of the current
    /// frame (§7.4.1.2.4).
    fn is_second_field(&self, h: &Head) -> bool {
        self.cur.as_ref().is_some_and(|c| {
            h.st != FRM
                && c.st == 1 - h.st
                && c.done == bits(c.st)
                && c.frame_num == h.frame_num
                && (!h.is_idr || c.idr_frame)
        })
    }

    /// Planes for a new frame. Every sample is written before the frame is output;
    /// see `flush` for the lines of a missing field.
    fn alloc(w: usize, h: usize, spare: Option<[Vec<S>; 3]>) -> [Vec<S>; 3] {
        let n = w * h * 256;
        let [y, u, v] = spare.filter(|p| p[0].capacity() >= n).unwrap_or_default();
        [(y, n), (u, n / 4), (v, n / 4)].map(|(mut p, n)| {
            p.resize(n, S::default());
            p
        })
    }

    fn fresh_grid(&mut self, n: usize) -> Vec<Mb> {
        let mut g = self.grids.pop().unwrap_or_default();
        if g.len() == n {
            // Only the slice number decides whether a record counts.
            g.iter_mut().for_each(|m| m.slice = 0);
        } else {
            g.clear();
            g.resize(n, Mb::NEW);
        }
        g
    }

    /// Drops entries without a marked field.
    fn prune(&mut self) {
        let mut i = 0;
        while i < self.dpb.len() {
            if self.dpb[i].short | self.dpb[i].long == 0 {
                let e = self.dpb.swap_remove(i);
                self.recycle(e.pic);
            } else {
                i += 1;
            }
        }
    }

    fn recycle(&mut self, pic: Arc<Pic<S>>) {
        let Ok(mut p) = Arc::try_unwrap(pic) else {
            return;
        };
        if self.grids.len() < 4 {
            self.grids.extend(p.grids.iter_mut().filter_map(Once::take));
        }
        if self.planes.len() < 18 {
            let views = p.views.iter_mut().filter_map(Once::take);
            self.planes.extend(views.flat_map(|v| v.0));
        }
    }

    // ---- reference lists (§8.2.4) -----------------------------------------

    fn ref_lists(
        &self,
        h: &Head,
        pocs: [i32; 2],
        max_fn: u32,
    ) -> Result<[Vec<RefEnt<S>>; 2], DecodeError> {
        let mut out = [Vec::new(), Vec::new()];
        if !h.mb.is_p && !h.mb.is_b {
            return Ok(out);
        }
        let cur = h.frame_num;
        let frame = h.st == FRM;
        // A frame needs both fields marked, a field either.
        let has = |marks: u8| if frame { marks == 3 } else { marks != 0 };
        let mut short: Vec<&Entry<S>> = self.dpb.iter().filter(|e| has(e.short)).collect();
        let mut long: Vec<&Entry<S>> = self.dpb.iter().filter(|e| has(e.long)).collect();
        long.sort_by_key(|e| e.long_idx);
        let list = |s: &[&Entry<S>], l: &[&Entry<S>]| -> Vec<RefEnt<S>> {
            if frame {
                let s = s.iter().map(|e| e.entry(FRM, false));
                s.chain(l.iter().map(|e| e.entry(FRM, true))).collect()
            } else {
                let mut v = alternate(s, h.st, false);
                v.extend(alternate(l, h.st, true));
                v
            }
        };
        let mut init = [Vec::new(), Vec::new()];
        if h.mb.is_p {
            short.sort_by_key(|e| core::cmp::Reverse(e.wrap(cur, max_fn)));
            init[0] = list(&short, &long);
        } else {
            let now = poc_of(pocs, h.st);
            // The first field of the current frame may share its order count.
            let (mut past, mut future): (Vec<&Entry<S>>, Vec<&Entry<S>>) = short
                .iter()
                .partition(|e| e.poc() < now || (!frame && e.poc() == now));
            past.sort_by_key(|e| core::cmp::Reverse(e.poc()));
            future.sort_by_key(|e| e.poc());
            let (a, b) = (
                [&past[..], &future[..]].concat(),
                [&future[..], &past[..]].concat(),
            );
            init = [list(&a, &long), list(&b, &long)];
            let same = init[0]
                .iter()
                .map(|e| e.rid)
                .eq(init[1].iter().map(|e| e.rid));
            if same && init[1].len() > 1 {
                init[1].swap(0, 1);
            }
        }
        let lists = 1 + h.mb.is_b as usize;
        for (i, l) in init.into_iter().enumerate().take(lists) {
            out[i] = self.modify(l, h, i, max_fn)?;
        }
        Ok(out)
    }

    /// `ref_pic_list_modification` (§8.2.4.3), then the cut to the active count.
    fn modify(
        &self,
        mut list: Vec<RefEnt<S>>,
        h: &Head,
        which: usize,
        max_fn: u32,
    ) -> Result<Vec<RefEnt<S>>, DecodeError> {
        let n = h.mb.num_ref[which];
        list.truncate(n);
        let frame = h.st == FRM;
        let (max, cur) = if frame {
            (i64::from(max_fn), i64::from(h.frame_num))
        } else {
            (2 * i64::from(max_fn), 2 * i64::from(h.frame_num) + 1)
        };
        let mut pred = cur;
        for (at, &(idc, v)) in h.mods[which].iter().enumerate() {
            if at >= n {
                break;
            }
            let long = idc == 2;
            let num = if long {
                i64::from(v)
            } else {
                let d = i64::from(v) + 1;
                pred = if idc == 0 { pred - d } else { pred + d };
                if pred < 0 {
                    pred += max;
                } else if pred >= max {
                    pred -= max;
                }
                if pred > cur {
                    pred - max
                } else {
                    pred
                }
            };
            let (i, st) = self
                .find(num, long, h.st, h.frame_num, max_fn)
                .ok_or(DecodeError::Truncated)?;
            let e = self.dpb[i].entry(st, long);
            let rid = e.rid;
            let at = at.min(list.len());
            list.insert(at, e);
            if let Some(d) = list.iter().skip(at + 1).position(|e| e.rid == rid) {
                list.remove(at + 1 + d);
            }
            list.truncate(n);
        }
        Ok(list)
    }

    /// The picture with a `PicNum` / `LongTermPicNum` (§8.2.4.1), as seen from a
    /// picture of structure `st`: its entry, and which field or the frame.
    fn find(
        &self,
        num: i64,
        long: bool,
        st: usize,
        cur: u32,
        max_fn: u32,
    ) -> Option<(usize, usize)> {
        let (base, target) = if st == FRM {
            (num, FRM)
        } else {
            // Odd numbers are fields of the current parity.
            (
                num.div_euclid(2),
                if num.rem_euclid(2) == 1 { st } else { 1 - st },
            )
        };
        let want = bits(target);
        self.dpb
            .iter()
            .position(|e| {
                let (marks, n) = if long {
                    (e.long, i64::from(e.long_idx))
                } else {
                    (e.short, e.wrap(cur, max_fn))
                };
                marks & want == want && n == base
            })
            .map(|i| (i, target))
    }

    // ---- marking (§8.2.5) -------------------------------------------------

    /// Removes the oldest short-term pictures until `cap` pictures remain.
    fn slide(&mut self, cap: usize, cur: u32, max_fn: u32) {
        while self.dpb.len() > cap {
            let oldest = (0..self.dpb.len())
                .filter(|&i| self.dpb[i].short != 0)
                .min_by_key(|&i| self.dpb[i].wrap(cur, max_fn));
            match oldest {
                Some(i) => {
                    self.dpb[i].short = 0;
                    self.prune();
                    // A picture with a long-term field stays after all.
                    if self.dpb.iter().all(|e| e.short == 0) {
                        break;
                    }
                }
                None => break,
            }
        }
    }

    /// Placeholder references for skipped `frame_num` values (§8.2.5.2).
    fn fill_gap(
        &mut self,
        prev: u32,
        frame_num: u32,
        max_fn: u32,
        cap: usize,
        w: usize,
        h: usize,
        depth: [u8; 2],
    ) {
        if frame_num == prev || frame_num == (prev + 1) % max_fn {
            return;
        }
        let gap = (frame_num + max_fn - (prev + 1) % max_fn) % max_fn;
        // Only the newest `cap` can survive the sliding window.
        for k in (1..=gap.min(cap as u32)).rev() {
            let n = (frame_num + max_fn - k) % max_fn;
            self.slide(cap.saturating_sub(1), n, max_fn);
            self.dpb.push(Entry {
                pic: Arc::new(Pic::new(self.next_id, w * 16, h * 16, depth)),
                frame_num: n,
                pocs: [0; 2],
                short: 3,
                long: 0,
                long_idx: 0,
            });
            self.next_id += 1;
        }
    }

    /// Marks references after a reference picture, and enters it.
    fn mark(&mut self, c: &mut Cur<S>) {
        let mine = bits(c.st);
        let max_fn = c.max_frame_num;
        let me =
            |dpb: &[Entry<S>], c: &Cur<S>| dpb.iter().position(|e| Arc::ptr_eq(&e.pic, &c.pic));
        let mut as_long = None;
        if c.is_idr {
            if c.idr_long {
                as_long = Some(0);
            }
        } else if c.mmco.is_empty() {
            // The second field of a frame whose first is a short-term reference
            // joins it.
            let joins = me(&self.dpb, c).is_some_and(|i| self.dpb[i].short != 0);
            if !joins {
                self.slide(c.max_refs.saturating_sub(1), c.frame_num, max_fn);
            }
        }
        let cur_num = if c.st == FRM {
            i64::from(c.frame_num)
        } else {
            2 * i64::from(c.frame_num) + 1
        };
        for op in core::mem::take(&mut c.mmco) {
            let short = |e: &Self, diff: u32| {
                e.find(
                    cur_num - i64::from(diff) - 1,
                    false,
                    c.st,
                    c.frame_num,
                    max_fn,
                )
            };
            match op {
                Mmco::Unref(diff) => {
                    if let Some((i, st)) = short(self, diff) {
                        self.dpb[i].short &= !bits(st);
                    }
                }
                Mmco::UnrefLong(n) => {
                    let f = self.find(i64::from(n), true, c.st, c.frame_num, max_fn);
                    if let Some((i, st)) = f {
                        self.dpb[i].long &= !bits(st);
                    }
                }
                Mmco::AssignLong(diff, idx) => {
                    if let Some((i, st)) = short(self, diff) {
                        self.free_long(idx, Some(i));
                        let e = &mut self.dpb[i];
                        e.short &= !bits(st);
                        e.long |= bits(st);
                        e.long_idx = idx;
                    }
                }
                Mmco::MaxLong(n) => {
                    for e in self.dpb.iter_mut().filter(|e| e.long_idx >= n) {
                        e.long = 0;
                    }
                }
                Mmco::Reset => {
                    for e in self.dpb.iter_mut() {
                        (e.short, e.long) = (0, 0);
                    }
                    c.reset = true;
                }
                Mmco::CurrentLong(idx) => {
                    let i = me(&self.dpb, c);
                    self.free_long(idx, i);
                    as_long = Some(idx);
                }
            }
        }
        if c.reset {
            // The picture counts as frame 0 with its order count restarted.
            c.frame_num = 0;
            let base = poc_of(c.pocs, c.st);
            for (st, p) in c.pocs.iter_mut().enumerate() {
                if mine & bits(st) != 0 {
                    *p = p.saturating_sub(base);
                }
            }
        }
        let i = me(&self.dpb, c).unwrap_or_else(|| {
            self.dpb.push(Entry {
                pic: c.pic.clone(),
                frame_num: c.frame_num,
                pocs: c.pocs,
                short: 0,
                long: 0,
                long_idx: 0,
            });
            self.dpb.len() - 1
        });
        let e = &mut self.dpb[i];
        e.pocs = c.pocs;
        e.frame_num = c.frame_num;
        match as_long {
            Some(idx) => {
                e.long |= mine;
                e.long_idx = idx;
            }
            None => e.short |= mine,
        }
        self.prune();
        // A malformed stream must not grow the buffer without bound.
        self.slide(c.max_refs.max(16), c.frame_num, max_fn);
        self.dpb.truncate(32);
    }

    /// Frees a long-term index held by a picture other than `keep`.
    fn free_long(&mut self, idx: u32, keep: Option<usize>) {
        for (i, e) in self.dpb.iter_mut().enumerate() {
            if e.long_idx == idx && Some(i) != keep {
                e.long = 0;
            }
        }
    }
}

/// Takes fields from `frames` in turns, starting with parity `st` (§8.2.4.2.5).
fn alternate<S: Sample>(frames: &[&Entry<S>], st: usize, long: bool) -> Vec<RefEnt<S>> {
    let mut of = [st, 1 - st].map(|p| {
        frames
            .iter()
            .filter(move |e| if long { e.long } else { e.short } & bits(p) != 0)
            .map(move |e| e.entry(p, long))
    });
    let mut out = Vec::new();
    let mut turn = 0;
    loop {
        // The other list each time round.
        let Some(e) = of[turn].next() else { break };
        out.push(e);
        turn = 1 - turn;
    }
    // One parity ran out: the rest of the other follow in order.
    out.extend(of[1 - turn].by_ref());
    out
}

/// Macroblock records of a progressive picture, for direct prediction.
fn adopt_grid(r: &crate::RefFrame, refs: &[crate::Ref]) -> Vec<Mb> {
    let (w, h) = (r.cw / 16, r.ch / 16);
    let mut grid = vec![Mb::NEW; w * h];
    if r.w4 == 0 {
        return grid;
    }
    let lists = [(&r.mv, &r.ref_idx), (&r.mv1, &r.ref_idx1)];
    for (i, m) in grid.iter_mut().enumerate() {
        let (x, y) = (i % w * 4, i / w * 4);
        for (l, (mv, idx)) in lists.into_iter().enumerate() {
            for b in 0..16 {
                let at = (y + b / 4) * r.w4 + x + b % 4;
                let (Some(v), Some(&n)) = (mv.get(at), idx.get(at)) else {
                    continue;
                };
                m.mv[l][b] = [v.0, v.1];
                m.ref_idx[l][quad(b)] = n;
                let poc = usize::try_from(n)
                    .ok()
                    .and_then(|n| r.poc_luts.at(i)?.get(l)?.get(n).copied());
                let id = poc.and_then(|p| refs.iter().position(|r| r.pic_poc() == p));
                m.rid[l][quad(b)] = id.map_or(-1, |id| id as i32 * 4 + 3);
            }
        }
    }
    grid
}

/// Parameter sets by id.
type Sets<'a> = (
    &'a alloc::collections::BTreeMap<u32, Arc<ActiveSps>>,
    &'a alloc::collections::BTreeMap<u32, Arc<Pps>>,
);

impl<S: Sample> Engine<S> {
    /// Decodes one slice. Finished frames go to `host`.
    pub(crate) fn decode_slice(
        &mut self,
        host: &mut impl Host<S>,
        (all_sps, all_pps): Sets,
        rbsp: &[u8],
        is_idr: bool,
        nal_ref_idc: u8,
    ) -> Result<(), DecodeError> {
        let mut r = BitReader::new(rbsp);
        let first_mb = r.read_ue()? as usize;
        let slice_type = r.read_ue()?;
        if slice_type > 9 || slice_type % 5 > 2 {
            return Err(DecodeError::Unsupported("SP/SI slices"));
        }
        let pps = all_pps.get(&r.read_ue()?);
        let pps = pps.ok_or(DecodeError::MissingParameterSet)?;
        let sps = all_sps.get(&pps.seq_parameter_set_id);
        let sps = sps.ok_or(DecodeError::MissingParameterSet)?;
        let head = parse_head(&mut r, sps, pps, is_idr, nal_ref_idc, first_mb, slice_type)?;
        let Some(mut h) = head else {
            return Ok(());
        };
        let res = self.slice(host, &mut r, sps, pps.entropy_coding_mode_flag, &mut h);
        if res.is_err() {
            // The picture cannot be completed.
            self.cur = None;
        }
        res
    }

    fn slice(
        &mut self,
        host: &mut impl Host<S>,
        r: &mut BitReader,
        sps: &ActiveSps,
        cabac: bool,
        h: &mut Head,
    ) -> Result<(), DecodeError> {
        let (w, rows) = (sps.pic_width_in_mbs, sps.pic_height_in_mbs);
        let max_fn = 1u32 << sps.log2_max_frame_num;
        let pic_rows = if h.st == FRM { rows } else { rows / 2 };
        if h.first_mb == 0 {
            self.begin(host, sps, h, w, rows, max_fn)?;
        }
        // A slice goes on exactly where the one before it stopped. In particular,
        // none belongs to a picture that already has all its macroblocks.
        let first = h.first_mb.saturating_mul(1 + h.mbaff as usize);
        let here = |c: &&mut Box<Cur<S>>| {
            c.st == h.st && c.mbaff == h.mbaff && c.w == w && c.next == first && first < c.total
        };
        let c = self
            .cur
            .as_mut()
            .filter(here)
            .filter(|c| c.total == w * pic_rows)
            .ok_or(DecodeError::Unsupported(
                "slice continues a missing picture",
            ))?;
        c.slices.push(h.db);
        let pocs = c.pocs;
        let slice = c.slices.len() as u32;
        let [l0, l1] = self.ref_lists(h, pocs, max_fn)?;
        let mut lists: [[Vec<RefEnt<S>>; 2]; 3] = Default::default();
        for l in l0.iter().chain(&l1) {
            l.pic.prepare(l.st, &mut self.planes);
        }
        if h.mbaff {
            for par in [TOP, BOT] {
                // Each frame gives its field of the same parity, then the other.
                for (d, s) in lists[par].iter_mut().zip([&l0, &l1]) {
                    *d = s
                        .iter()
                        .flat_map(|f| [f.field(par), f.field(1 - par)])
                        .collect();
                    for f in d.iter() {
                        f.pic.prepare(f.st, &mut self.planes);
                    }
                }
            }
        }
        lists[FRM] = [l0, l1];
        let c = self
            .cur
            .as_mut()
            .ok_or(DecodeError::Internal("no pending picture at slice decode"))?;
        let [y, u, v] = &mut c.planes;
        let mut d = SliceDec {
            h: &h.mb,
            w,
            rows: pic_rows,
            mbs: &mut c.grid,
            y,
            u,
            v,
            field_pic: h.st != FRM,
            bottom: h.st == BOT,
            mbaff: h.mbaff,
            poc: pocs,
            slice,
            dbs: &c.slices,
            filtered: c.filtered,
            lists,
            mx: 0,
            my: 0,
            idx: 0,
            field: h.st != FRM,
            nb: Nb::NEW,
            m: Mb::NEW,
            qp: h.qp,
            last_dqp: 0,
            co: Box::new(Coef::NEW),
            pred: Pred::boxed(),
            tmp: None,
            nb_of: (NONE, false),
        };
        let next = if cabac {
            r.align_to_byte()?;
            let (data, at) = (r.data(), r.bit_pos() / 8);
            let intra = !h.mb.is_p && !h.mb.is_b;
            let mut cab = Cabac::new(
                data,
                at,
                h.qp as i32 - 6 * (sps.depth[0] as i32 - 8),
                h.cabac_init_idc,
                intra,
            );
            d.run_cabac(&mut cab, data, first)
        } else {
            d.run_cavlc(r, first)
        };
        c.filtered = d.filtered;
        c.next = next.map_err(|e| match e {
            MbError::Truncated => DecodeError::Truncated,
            MbError::Unsupported(s) => DecodeError::Unsupported(s),
        })?;
        if c.next >= c.total {
            self.end(host)?;
        }
        Ok(())
    }

    /// Starts a frame, or the second field of one.
    fn begin(
        &mut self,
        host: &mut impl Host<S>,
        sps: &ActiveSps,
        h: &mut Head,
        w: usize,
        rows: usize,
        max_fn: u32,
    ) -> Result<(), DecodeError> {
        let second = self.is_second_field(h);
        if !second {
            self.flush(host);
            if self.cur.take().is_some() {
                // The previous picture never got all its macroblocks.
                return Err(DecodeError::Truncated);
            }
            if h.is_idr {
                for d in self.dpb.iter_mut() {
                    (d.short, d.long) = (0, 0);
                }
                self.prune();
                let p = host.period();
                *p = p.wrapping_add(1);
            } else if sps.gaps_in_frame_num_allowed {
                let cap = sps.max_num_ref_frames.max(1) as usize;
                let prev = *host.prev_ref_frame_num();
                self.fill_gap(prev, h.frame_num, max_fn, cap, w, rows, sps.depth);
            }
        }
        let pocs = host.poc().compute_fields(
            sps,
            h.is_idr,
            h.nal_ref_idc,
            h.frame_num,
            h.poc_lsb,
            h.delta_poc,
            h.st,
        );
        let pic_rows = if h.st == FRM { rows } else { rows / 2 };
        let mut c = match self.cur.take().filter(|_| second) {
            Some(mut c) => {
                c.grid = self.fresh_grid(w * pic_rows);
                c.slices.clear();
                c
            }
            None => {
                let planes = Self::alloc(w, rows, host.spare());
                let grid = self.fresh_grid(w * pic_rows);
                self.next_id += 1;
                Box::new(Cur {
                    pic: Arc::new(Pic::new(self.next_id - 1, w * 16, rows * 16, sps.depth)),
                    planes,
                    grid,
                    slices: Vec::new(),
                    filtered: 0,
                    st: h.st,
                    done: 0,
                    pocs: [i32::MAX; 2],
                    frame_num: h.frame_num,
                    next: 0,
                    total: 0,
                    mbaff: h.mbaff,
                    w,
                    is_ref: false,
                    is_idr: false,
                    idr_frame: h.is_idr,
                    idr_long: false,
                    reset: false,
                    mmco: Vec::new(),
                    delta_bottom: 0,
                    max_refs: sps.max_num_ref_frames.max(1) as usize,
                    max_frame_num: max_fn,
                    // `Crop` counts in units of 2 luma rows.
                    crop: Crop {
                        left: sps.frame_crop_left as usize,
                        right: sps.frame_crop_right as usize,
                        top: sps.frame_crop_top as usize * sps.crop_unit_y() / 2,
                        bottom: sps.frame_crop_bottom as usize * sps.crop_unit_y() / 2,
                    },
                })
            }
        };
        c.st = h.st;
        c.next = 0;
        c.filtered = 0;
        c.total = w * pic_rows;
        c.is_ref = h.nal_ref_idc != 0;
        c.is_idr = h.is_idr;
        c.idr_long = h.idr_long;
        c.mmco = core::mem::take(&mut h.mmco);
        c.delta_bottom = h.delta_poc[1];
        for st in [TOP, BOT] {
            if bits(h.st) & bits(st) != 0 {
                c.pocs[st] = pocs[st];
            }
        }
        self.cur = Some(c);
        Ok(())
    }

    /// Filters, marks and stores the finished picture, and outputs its frame if
    /// that is complete.
    fn end(&mut self, host: &mut impl Host<S>) -> Result<(), DecodeError> {
        let mut c = self
            .cur
            .take()
            .ok_or(DecodeError::Internal("no pending picture at finalize"))?;
        let frame = c.st == FRM;
        if c.slices.iter().any(|s| s.idc != 1) && !crate::abl_deblock() {
            let [y, u, v] = &mut c.planes;
            Filter {
                w: c.w,
                mbs: &c.grid,
                slices: &c.slices,
                y,
                u,
                v,
                field_pic: (!frame).then_some(c.st),
                mbaff: c.mbaff,
                depth: c.pic.depth,
            }
            .run(c.filtered..c.total / c.w.max(1));
        }
        let grid = core::mem::take(&mut c.grid);
        if c.is_ref {
            let [y, u, v] = &c.planes;
            c.pic.store(c.st, [y, u, v], &mut self.planes);
            let _ = c.pic.grids[c.st].set(grid);
            let was_reset = c.reset;
            self.mark(&mut c);
            if c.reset && !was_reset {
                // The next picture derives its order count from this one.
                host.poc().reset(if frame { c.delta_bottom } else { 0 });
            }
            *host.prev_ref_frame_num() = c.frame_num;
        } else {
            self.grids.push(grid);
        }
        c.done |= bits(c.st);
        let whole = c.done == 3;
        self.cur = Some(c);
        if whole {
            self.flush(host);
        }
        Ok(())
    }

    /// Outputs the current frame if it has a finished field, complete or not.
    pub(crate) fn flush(&mut self, host: &mut impl Host<S>) {
        let Some(c) = self.cur.take_if(|c| c.done != 0 && c.next >= c.total) else {
            return;
        };
        let mut c = *c;
        if c.done != 3 {
            // The lines of the field that never came.
            let missing = (c.done == 1) as usize;
            for (i, p) in c.planes.iter_mut().enumerate() {
                let w = if i == 0 { c.w * 16 } else { c.w * 8 };
                for row in p.chunks_mut(w).skip(missing).step_by(2) {
                    row.fill(grey(c.pic.depth[(i > 0) as usize]));
                }
            }
        }
        let (w, h) = (c.w * 16, c.pic.ch);
        let k = c.crop;
        // `Sps::parse` refuses a window that does not leave a sample.
        let width = w.saturating_sub(2 * (k.left + k.right));
        let height = h.saturating_sub(2 * (k.top + k.bottom));
        let [y, u, v] = c.planes;
        let frame = Planar {
            width,
            height,
            depth: c.pic.depth,
            planes: [
                crop_plane(y, w, 2 * k.left, 2 * k.top, width, height),
                crop_plane(u, w / 2, k.left, k.top, width / 2, height / 2),
                crop_plane(v, w / 2, k.left, k.top, width / 2, height / 2),
            ],
        };
        host.output(poc_of(c.pocs, FRM), c.idr_frame, c.reset, frame);
    }
}

impl Host<u8> for Decoder {
    fn poc(&mut self) -> &mut PocState {
        &mut self.poc
    }
    fn prev_ref_frame_num(&mut self) -> &mut u32 {
        &mut self.prev_ref_frame_num
    }
    fn period(&mut self) -> &mut u32 {
        &mut self.period
    }
    fn spare(&mut self) -> Option<[Vec<u8>; 3]> {
        self.out_pool.take().map(|f| [f.y, f.u, f.v])
    }
    fn output(&mut self, poc: i32, idr: bool, reset: bool, frame: Planar<u8>) {
        self.set_display_order(poc, idr, reset);
        self.last_reset = reset;
        let Planar {
            width,
            height,
            planes: [y, u, v],
            ..
        } = frame;
        self.late.push_back(Finished {
            poc: self.last_poc,
            period: self.period,
            frame: YuvFrame {
                width,
                height,
                y,
                u,
                v,
            },
        });
    }
}

impl Decoder {
    /// Whether a slice needs this module: anything interlaced, and the few
    /// progressive tools the main path lacks.
    pub(crate) fn needs_interlaced(
        sps: &ActiveSps,
        pps: &Pps,
        field_pic: bool,
        is_b: bool,
    ) -> bool {
        field_pic
            || sps.mbaff
            || (is_b && pps.weighted_bipred_idc == 1)
            || pps.second_chroma_qp_index_offset != pps.chroma_qp_index_offset
    }

    /// Decodes one slice here. Finished frames go to `self.late`.
    pub(crate) fn decode_slice_interlaced(
        &mut self,
        rbsp: &[u8],
        is_idr: bool,
        nal_ref_idc: u8,
    ) -> Result<(), DecodeError> {
        let mut e = match self.interlaced.take() {
            Some(e) => e,
            None => {
                if self.cur.take().is_some() {
                    return Err(DecodeError::Truncated);
                }
                let refs = core::mem::take(&mut self.refs);
                Box::new(Engine::adopt(&refs, &self.field_pocs))
            }
        };
        // Out of `self`, which the engine gets as its host.
        let (sps, pps) = (
            core::mem::take(&mut self.sps),
            core::mem::take(&mut self.pps),
        );
        let res = e.decode_slice(self, (&sps, &pps), rbsp, is_idr, nal_ref_idc);
        (self.sps, self.pps) = (sps, pps);
        self.interlaced = Some(e);
        res
    }

    /// Leaves this path: the next picture starts over with an IDR.
    pub(crate) fn leave_interlaced(&mut self) {
        if let Some(mut e) = self.interlaced.take() {
            e.flush(self);
        }
    }

    /// Outputs a field that will not get its other half.
    pub(crate) fn finish_interlaced(&mut self) {
        if let Some(mut e) = self.interlaced.take() {
            e.flush(self);
            self.interlaced = Some(e);
        }
    }
}

impl PocState {
    /// Order counts of the top and bottom field (§8.2.1). For a field picture
    /// only its own entry counts.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compute_fields(
        &mut self,
        sps: &ActiveSps,
        is_idr: bool,
        nal_ref_idc: u8,
        frame_num: u32,
        poc_lsb: u32,
        delta: [i32; 2],
        st: usize,
    ) -> [i32; 2] {
        let bottom = st == BOT;
        match sps.pic_order_cnt_type {
            0 => {
                let max = 1i32 << sps.log2_max_pic_order_cnt_lsb;
                let (pm, pl) = if is_idr {
                    (0, 0)
                } else {
                    (self.prev_msb, self.prev_lsb)
                };
                let lsb = poc_lsb as i32;
                let msb = if lsb < pl && pl.saturating_sub(lsb) >= max / 2 {
                    pm.saturating_add(max)
                } else if lsb > pl && lsb.saturating_sub(pl) > max / 2 {
                    pm.saturating_sub(max)
                } else {
                    pm
                };
                if nal_ref_idc != 0 {
                    (self.prev_msb, self.prev_lsb) = (msb, lsb);
                }
                let top = msb.saturating_add(lsb);
                // `delta[1]` is 0 in a field picture.
                [top, top.saturating_add(delta[1])]
            }
            t => {
                let offset = if is_idr {
                    0
                } else if self.prev_frame_num > frame_num {
                    self.prev_frame_num_offset + (1i64 << sps.log2_max_frame_num)
                } else {
                    self.prev_frame_num_offset
                };
                self.prev_frame_num_offset = offset;
                self.prev_frame_num = frame_num;
                let non_ref = nal_ref_idc == 0;
                let abs = offset + i64::from(frame_num);
                let clip = |v: i64| v.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                if t == 2 {
                    let v = if is_idr {
                        0
                    } else {
                        2 * abs - i64::from(non_ref)
                    };
                    return [clip(v); 2];
                }
                let cycle = &sps.poc_cycle;
                let offs = &cycle.offset_for_ref_frame;
                let abs = if offs.is_empty() {
                    0
                } else {
                    abs - i64::from(non_ref && abs > 0)
                };
                let mut want = 0i64;
                if abs > 0 {
                    let n = offs.len() as i64;
                    let (cycles, last) = ((abs - 1) / n, (abs - 1) % n);
                    let sum = |v: &[i32]| v.iter().map(|&o| i64::from(o)).sum::<i64>();
                    want = cycles
                        .saturating_mul(sum(offs))
                        .saturating_add(sum(&offs[..=last as usize]));
                }
                if non_ref {
                    want = want.saturating_add(i64::from(cycle.offset_for_non_ref_pic));
                }
                let t2b = i64::from(cycle.offset_for_top_to_bottom);
                let top = want.saturating_add(i64::from(delta[0]));
                let bot = if bottom { 0 } else { i64::from(delta[1]) };
                [clip(top), clip(top.saturating_add(t2b + bot))]
            }
        }
    }
}
