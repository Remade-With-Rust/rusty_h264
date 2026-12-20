// Dev/test target, not shipped: a panic here IS the diagnostic (that is what an
// assertion is). The workspace's unwrap/expect/panic denials exist to keep them
// off the decoder's untrusted-input path, so they are relaxed for this file.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! 10-bit streams through [`Decoder16`]: every picture as ffmpeg decodes it.
//!
//! The first three streams, with ffmpeg's pictures beside them, are by Rickey Visinski
//! (#23). The rest are x264's too; `bench/rewrite_headers.py` rewrote two of them, and
//! their hash is the FNV-1a of ffmpeg's output (`yuv420p10le`, display order).

use rusty_h264_decoder::{split_access_units, Decoder, Decoder16, YuvFrame16};

/// The stream, and either ffmpeg's pictures or their hash.
type Vector = (&'static str, &'static [u8], Result<&'static [u8], u64>);

macro_rules! data {
    ($f:literal) => {
        include_bytes!(concat!("../../../tests/", $f))
    };
}

const VECTORS: &[Vector] = &[
    (
        "CABAC, B pyramid, weighted prediction",
        data!("cabac_data/high10_cabac_b.264"),
        Ok(data!("cabac_data/high10_cabac_b_ref.yuv")),
    ),
    (
        "CAVLC, temporal direct, scaling matrices",
        data!("cabac_data/high10_cavlc_temporal_cqm.264"),
        Ok(data!("cabac_data/high10_cavlc_temporal_cqm_ref.yuv")),
    ),
    (
        "two slices per picture",
        data!("cabac_data/high10_two_slices.264"),
        Ok(data!("cabac_data/high10_two_slices_ref.yuv")),
    ),
    (
        "MBAFF, CABAC, temporal direct",
        data!("conformance_data/high10_mbaff.264"),
        Err(0xb9bdd8fedb59fcfe),
    ),
    (
        "field pictures, CAVLC",
        data!("conformance_data/high10_fields.264"),
        Err(0x3cdeadd34860fd4f),
    ),
    (
        "explicit weighted B, odd offset sums",
        data!("conformance_data/high10_weighted_b.264"),
        Err(0xb158cf951d995916),
    ),
];

fn bytes(frames: &[YuvFrame16]) -> Vec<u8> {
    let planes = frames.iter().flat_map(|f| [&f.y, &f.u, &f.v]);
    planes.flatten().flat_map(|v| v.to_le_bytes()).collect()
}

fn check(decode: impl Fn(&[u8]) -> Vec<YuvFrame16>) {
    for (name, stream, want) in VECTORS {
        let frames = decode(stream);
        assert!(frames
            .iter()
            .all(|f| (f.bit_depth, f.bit_depth_chroma) == (10, 10)));
        let got = bytes(&frames);
        match want {
            Ok(pictures) => assert!(got == *pictures, "{name}"),
            Err(hash) => {
                let h = got.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
                    (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
                });
                assert_eq!(h, *hash, "{name}");
            }
        }
    }
}

#[test]
fn whole_stream() {
    check(|s| Decoder16::new().decode_stream(s).expect("decode"));
}

/// Frames handed back for reuse must not show through. Each vector is one IDR period,
/// so order count is display order.
#[test]
fn one_access_unit_at_a_time() {
    check(|s| {
        let mut dec = Decoder16::new();
        let mut out = Vec::new();
        for au in split_access_units(s) {
            if let Some(f) = dec.decode(au).expect("decode") {
                out.push((dec.last_poc(), f.clone()));
                dec.recycle_frame(f);
            }
        }
        while let Some(f) = dec.flush() {
            out.push((dec.last_poc(), f));
        }
        out.sort_by_key(|f| f.0);
        out.into_iter().map(|f| f.1).collect()
    });
}

/// `Decoder16` takes 8-bit streams as well, with the same pictures as [`Decoder`].
#[test]
fn eight_bit_streams_match_the_8_bit_decoder() {
    for s in [
        &data!("conformance_data/mbaff_cabac.264")[..],
        data!("conformance_data/paff.264"),
        data!("conformance_data/weighted_b.264"),
        data!("conformance_data/cr_qp.264"),
        data!("conformance_data/pcm_cabac0.264"),
        data!("conformance_data/pcm_cabac1.264"),
    ] {
        let a = Decoder::new().decode_stream(s).expect("decode");
        let b = Decoder16::new().decode_stream(s).expect("decode");
        assert_eq!(a.len(), b.len());
        for (a, b) in a.iter().zip(&b) {
            let same = |a: &[u8], b: &[u16]| a.iter().map(|&v| u16::from(v)).eq(b.iter().copied());
            assert!(same(&a.y, &b.y) && same(&a.u, &b.u) && same(&a.v, &b.v));
        }
    }
}

#[test]
fn the_8_bit_decoder_refuses_10_bits() {
    assert!(Decoder::new().decode_stream(VECTORS[0].1).is_err());
}
