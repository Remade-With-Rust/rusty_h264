//! [`Decoder16`]: streams of more than 8 bits per sample.

use super::engine::{Engine, Finished, Host, Planar};
use super::*;
use crate::params::{ActiveSps, Pps};
use crate::{split_access_units, DecodeError, PocState};
use alloc::collections::{BTreeMap, VecDeque};
use rusty_h264_common::nal::{emulation_unprevent, split_annex_b};
use rusty_h264_common::NalUnitType;

/// A decoded 4:2:0 frame with 16-bit samples, in the range `0..1 << bit_depth`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YuvFrame16 {
    pub width: usize,
    pub height: usize,
    /// Bits per luma sample, 8 to 14.
    pub bit_depth: u8,
    /// Bits per chroma sample; nearly always the same.
    pub bit_depth_chroma: u8,
    pub y: Vec<u16>,
    pub u: Vec<u16>,
    pub v: Vec<u16>,
}

/// Decodes 4:2:0 streams of 8 to 14 bits per sample (High 10 and its relatives) into
/// 16-bit frames: the counterpart of [`crate::Decoder`], which takes 8-bit streams
/// and is much faster at them.
///
/// The same tools are supported: CAVLC and CABAC, I/P/B, the 8x8 transform, scaling
/// matrices, weighted prediction, field pictures and MBAFF.
///
/// ```no_run
/// let stream = std::fs::read("high10.264").unwrap();
/// for frame in rusty_h264_decoder::Decoder16::new().decode_stream(&stream).unwrap() {
///     println!("{}x{}, {} bits", frame.width, frame.height, frame.bit_depth);
/// }
/// ```
#[derive(Default)]
pub struct Decoder16 {
    sps: BTreeMap<u32, Arc<ActiveSps>>,
    pps: BTreeMap<u32, Arc<Pps>>,
    engine: Engine<u16>,
    state: State,
}

#[derive(Default)]
struct State {
    poc: PocState,
    prev_ref_frame_num: u32,
    poc_base: i32,
    poc_high: Option<i32>,
    last_poc: i32,
    period: u32,
    last_period: u32,
    spare: Option<[Vec<u16>; 3]>,
    late: VecDeque<Finished<YuvFrame16>>,
}

impl Host<u16> for State {
    fn poc(&mut self) -> &mut PocState {
        &mut self.poc
    }
    fn prev_ref_frame_num(&mut self) -> &mut u32 {
        &mut self.prev_ref_frame_num
    }
    fn period(&mut self) -> &mut u32 {
        &mut self.period
    }
    fn spare(&mut self) -> Option<[Vec<u16>; 3]> {
        self.spare.take()
    }
    fn output(&mut self, poc: i32, idr: bool, reset: bool, frame: Planar<u16>) {
        let (base, high) = (&mut self.poc_base, &mut self.poc_high);
        let poc = crate::display_key(base, high, poc, idr, reset);
        let [y, u, v] = frame.planes;
        self.late.push_back(Finished {
            poc,
            period: self.period,
            frame: YuvFrame16 {
                width: frame.width,
                height: frame.height,
                bit_depth: frame.depth[0],
                bit_depth_chroma: frame.depth[1],
                y,
                u,
                v,
            },
        });
    }
}

impl Decoder16 {
    /// Creates a decoder with no parameter sets yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes one Annex-B access unit. Frames come back in decode order; see
    /// [`Self::last_poc`], and call [`Self::flush`] after the last access unit.
    pub fn decode(&mut self, annex_b: &[u8]) -> Result<Option<YuvFrame16>, DecodeError> {
        for nal in split_annex_b(annex_b) {
            let Some((&head, body)) = nal.split_first() else {
                continue;
            };
            let kind = NalUnitType::from_id(head);
            match kind {
                NalUnitType::Sps => {
                    let s = ActiveSps::parse_deep(&emulation_unprevent(body))?;
                    self.sps.insert(s.seq_parameter_set_id, Arc::new(s));
                }
                NalUnitType::Pps => {
                    let p = Pps::parse(&emulation_unprevent(body))?;
                    self.pps.insert(p.pic_parameter_set_id, Arc::new(p));
                }
                NalUnitType::IdrSlice | NalUnitType::NonIdrSlice => {
                    let idr = kind == NalUnitType::IdrSlice;
                    self.engine.decode_slice(
                        &mut self.state,
                        (&self.sps, &self.pps),
                        &emulation_unprevent(body),
                        idr,
                        (head >> 5) & 3,
                    )?;
                }
                _ => {}
            }
        }
        Ok(self.next_late())
    }

    fn next_late(&mut self) -> Option<YuvFrame16> {
        let f = self.state.late.pop_front()?;
        self.state.last_poc = f.poc;
        self.state.last_period = f.period;
        Some(f.frame)
    }

    /// Returns a frame that is decoded but was not returned yet: one whose second
    /// field never came. Call it after the last access unit, until it returns `None`.
    pub fn flush(&mut self) -> Option<YuvFrame16> {
        if self.state.late.is_empty() {
            self.engine.flush(&mut self.state);
        }
        self.next_late()
    }

    /// Picture order count of the frame returned last. Sorting the frames of an IDR
    /// period by it gives display order.
    pub fn last_poc(&self) -> i32 {
        self.state.last_poc
    }

    /// Hands a returned frame back, so the next picture can use its memory. Optional;
    /// the output is the same either way.
    pub fn recycle_frame(&mut self, frame: YuvFrame16) {
        self.state.spare = Some([frame.y, frame.u, frame.v]);
    }

    /// Decodes a whole Annex-B stream and returns its frames in display order.
    pub fn decode_stream(&mut self, annex_b: &[u8]) -> Result<Vec<YuvFrame16>, DecodeError> {
        // IDR period, order count within it, frame.
        let mut all: Vec<(u32, i32, YuvFrame16)> = Vec::new();
        let mut aus = split_access_units(annex_b).into_iter();
        loop {
            let (frame, more) = match aus.next() {
                Some(au) => (self.decode(au)?, true),
                None => (self.flush(), false),
            };
            match frame {
                Some(f) => all.push((self.state.last_period, self.state.last_poc, f)),
                None if !more => break,
                None => {}
            }
        }
        all.sort_by_key(|f| (f.0, f.1));
        Ok(all.into_iter().map(|f| f.2).collect())
    }
}
