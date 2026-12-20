// Dev/test target, not shipped: a panic here IS the diagnostic (that is what an
// assertion is). The workspace's unwrap/expect/panic denials exist to keep them
// off the decoder's untrusted-input path, so they are relaxed for this file.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! One small stream per defect found by running the JVT-AVC_V1 suite (issue #44)
//! and x264 streams around it, and one per tool added since. 0.17.4 fails every
//! vector here, `params_change` only with threads.
//!
//! `yuv` is the FNV-1a of ffmpeg's decode (display order, I420). The exception is
//! `order_reset`: its pictures match ffmpeg's, but ffmpeg guesses the reorder
//! depth and drops two of them, so its order is the one §8.2.1 and C.4.4 ask for
//! (the suite's MR3/MR4/MR5_TANDBERG streams check the same rule officially).
//!
//! x264 made the streams; what no encoder emits (per-slice filter parameters,
//! List 1 co-located motion, the marking operations) was edited into the CAVLC
//! slice headers. The last six are x264 streams too, four of them with headers
//! rewritten by `bench/rewrite_headers.py`: nothing at hand encodes field pictures.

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
    // From here on: what 0.17 refused, and `cr_qp`, which it decoded wrongly.
    Vector {
        name: "mbaff_cabac", // frame/field macroblock pairs, CABAC, 8x8 transform, temporal direct, B references
        stream: include_bytes!("../../../tests/conformance_data/mbaff_cabac.264"),
        yuv: 0x18df5b3bd640db4c,
    },
    Vector {
        name: "mbaff_cavlc", // the same choice per pair, CAVLC, bottom field first, spatial direct, three slices
        stream: include_bytes!("../../../tests/conformance_data/mbaff_cavlc.264"),
        yuv: 0x51daab3b1faa5abe,
    },
    Vector {
        name: "fields", // every picture a field
        stream: include_bytes!("../../../tests/conformance_data/fields.264"),
        yuv: 0x055e323d4d69d3ad,
    },
    Vector {
        name: "paff", // frames, then fields that refer to them
        stream: include_bytes!("../../../tests/conformance_data/paff.264"),
        yuv: 0x4968e520bc5ce1c9,
    },
    Vector {
        name: "weighted_b", // explicit weighted bi-prediction
        stream: include_bytes!("../../../tests/conformance_data/weighted_b.264"),
        yuv: 0x1067aeaac681b451,
    },
    Vector {
        name: "cr_qp", // a Cr QP offset that differs from the Cb one
        stream: include_bytes!("../../../tests/conformance_data/cr_qp.264"),
        yuv: 0x3fcf85517478cc0b,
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
        while let Some(f) = dec.flush() {
            period.push((dec.last_poc(), f));
        }
        flush(&mut period, &mut out);
        out
    });
}

/// A field whose other half never comes is output by the next frame or `flush`.
#[test]
fn single_field_at_the_end() {
    let s = include_bytes!("../../../tests/conformance_data/fields.264");
    let aus = split_access_units(s);
    let mut dec = Decoder::new();
    let mut got = Vec::new();
    for au in &aus[..aus.len() - 1] {
        if let Some(f) = dec.decode(au).expect("decode") {
            // Its old samples must not show through the missing lines.
            got.push(f.clone());
            dec.recycle_frame(f);
        }
    }
    assert_eq!(got.len(), aus.len() / 2 - 1);
    let half = dec.flush().expect("the single field");
    assert!(dec.flush().is_none());
    let rows: Vec<&[u8]> = half.y.chunks(half.width).collect();
    assert!(rows.iter().skip(1).step_by(2).all(|r| r.iter().all(|&v| v == 128)));
    let whole = Decoder::new().decode_stream(s).expect("decode");
    let last: Vec<&[u8]> = whole[got.len()].y.chunks(half.width).collect();
    assert!((0..rows.len()).step_by(2).all(|y| rows[y] == last[y]));
}

/// Damaged input: one more slice for a field that is already complete. It once
/// reached records the field had handed on, and panicked.
#[test]
fn slice_for_a_finished_field() {
    let s = include_bytes!("../../../tests/fuzz_seeds/late_field_slice.264");
    let mut dec = Decoder::new();
    let failed = split_access_units(s).into_iter().any(|au| dec.decode(au).is_err());
    assert!(failed);
    while dec.flush().is_some() {}
}
