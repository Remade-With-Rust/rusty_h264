// Dev/test target, not shipped: a panic here IS the diagnostic (that is what an
// assertion is). The workspace's unwrap/expect/panic denials exist to keep them
// off the decoder's untrusted-input path, so they are relaxed for this file.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! One small stream per defect found by running the JVT-AVC_V1 suite (issue #44)
//! and x264 streams around it. 0.17.4 fails every vector here, `params_change`
//! only with threads.
//!
//! `yuv` is the FNV-1a of ffmpeg's decode (display order, I420). The exception is
//! `order_reset`: its pictures match ffmpeg's, but ffmpeg guesses the reorder
//! depth and drops two of them, so its order is the one §8.2.1 and C.4.4 ask for
//! (the suite's MR3/MR4/MR5_TANDBERG streams check the same rule officially).
//!
//! x264 made the streams; what no encoder emits (per-slice filter parameters,
//! List 1 co-located motion, the marking operations) was edited into the CAVLC
//! slice headers.

use rusty_h264_common::YuvFrame;
use rusty_h264_decoder::{au_is_idr, split_access_units, Decoder};

struct Vector {
    name: &'static str,
    stream: &'static [u8],
    yuv: u64,
}

const VECTORS: &[Vector] = &[
    Vector {
        name: "crop", // a window with left, right, top and bottom offsets
        stream: include_bytes!("../../../tests/conformance_data/crop.264"),
        yuv: 0x605e62511c29a7b0,
    },
    Vector {
        name: "pcm_cabac0", // I_PCM next to high-QP macroblocks, CAVLC: PCM filters as qP 0
        stream: include_bytes!("../../../tests/conformance_data/pcm_cabac0.264"),
        yuv: 0x6c2012a934485e36,
    },
    Vector {
        name: "pcm_cabac1", // the same under CABAC
        stream: include_bytes!("../../../tests/conformance_data/pcm_cabac1.264"),
        yuv: 0x65763c819303c081,
    },
    Vector {
        name: "midrow_slices", // slices that start mid-row, CABAC, 8x8 transform, B pictures
        stream: include_bytes!("../../../tests/conformance_data/midrow_slices.264"),
        yuv: 0x1c98b61092d54e71,
    },
    Vector {
        name: "midrow_constrained_intra", // slices that start mid-row under constrained intra, CAVLC
        stream: include_bytes!("../../../tests/conformance_data/midrow_constrained_intra.264"),
        yuv: 0xff1b5d7ee259c846,
    },
    Vector {
        name: "filter_per_slice", // every slice with its own filter on/off/idc 2 and offsets
        stream: include_bytes!("../../../tests/conformance_data/filter_per_slice.264"),
        yuv: 0xa22e741b7050b0ba,
    },
    Vector {
        name: "direct_from_list1", // temporal direct whose co-located block has only List 1 motion
        stream: include_bytes!("../../../tests/conformance_data/direct_from_list1.264"),
        yuv: 0x3154b56e5f38b16b,
    },
    Vector {
        name: "long_term_multislice", // a long-term assignment repeated in each of three slices
        stream: include_bytes!("../../../tests/conformance_data/long_term_multislice.264"),
        yuv: 0x291808d771accb0c,
    },
    Vector {
        name: "order_reset", // operation 5 in the middle of a B-picture stream
        stream: include_bytes!("../../../tests/conformance_data/order_reset.264"),
        yuv: 0x19af463467259e16,
    },
    Vector {
        name: "params_change", // SPS and PPS ids redefined half way
        stream: include_bytes!("../../../tests/conformance_data/params_change.264"),
        yuv: 0x8e552cb4ad466598,
    },
];

fn fnv1a(frames: &[YuvFrame]) -> u64 {
    let planes = frames.iter().flat_map(|f| [&f.y, &f.u, &f.v]);
    planes.flatten().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn check(how: &str, decode: impl Fn(&[u8]) -> Vec<YuvFrame>) {
    let wrong: Vec<_> = VECTORS
        .iter()
        .filter(|v| fnv1a(&decode(v.stream)) != v.yuv)
        .map(|v| v.name)
        .collect();
    assert!(wrong.is_empty(), "{how}: wrong pictures from {wrong:?}");
}

#[test]
fn whole_stream() {
    check("decode_stream", |s| {
        Decoder::new().decode_stream(s).expect("decode")
    });
}

#[cfg(feature = "std")]
#[test]
fn whole_stream_threaded() {
    check("4 threads", |s| {
        Decoder::new().decode_stream_threaded(s, 4).expect("decode")
    });
}

/// The way an application drives the decoder: one access unit at a time, every
/// frame handed back for reuse, ordered by `last_poc` within an IDR period.
#[test]
fn one_access_unit_at_a_time() {
    fn flush(period: &mut Vec<(i32, YuvFrame)>, out: &mut Vec<YuvFrame>) {
        period.sort_by_key(|p| p.0);
        out.extend(period.drain(..).map(|p| p.1));
    }
    check("access units", |s| {
        let mut dec = Decoder::new();
        let (mut period, mut out) = (Vec::new(), Vec::new());
        for au in split_access_units(s) {
            if au_is_idr(au) {
                flush(&mut period, &mut out);
            }
            if let Some(f) = dec.decode(au).expect("decode") {
                period.push((dec.last_poc(), f.clone()));
                dec.recycle_frame(f);
            }
        }
        flush(&mut period, &mut out);
        out
    });
}
