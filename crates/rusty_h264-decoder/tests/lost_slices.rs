// Dev/test target, not shipped: a panic here IS the diagnostic.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Slices that are lost, sent twice or cut short, and B slices where the profile has none.
//!
//! The motion grids of a picture are not cleared before it is decoded: what each slice
//! covers decides which cells may be read. These streams are the ones where a slice does
//! not start where the last one ended.

use rusty_h264_decoder::{split_access_units, Decoder};

const STREAMS: [&[u8]; 4] = [
    include_bytes!("../../../tests/conformance_data/midrow_slices.264"),
    include_bytes!("../../../tests/conformance_data/filter_per_slice.264"),
    include_bytes!("../../../tests/cabac_data/cabac_mslice_idc2.264"),
    include_bytes!("../../../tests/fuzz_seeds/cabac_b.264"),
];

/// Start offsets of the NAL units (at their start codes), and the end of the stream.
fn nals(d: &[u8]) -> Vec<usize> {
    let mut at: Vec<usize> = (0..d.len().saturating_sub(3)).filter(|&i| d[i..i + 3] == [0, 0, 1]).collect();
    at.push(d.len());
    at
}

/// Every picture of `d` that decodes, as one value per picture; errors as 0.
fn decode(d: &[u8], recycle: bool) -> Vec<u64> {
    let mut dec = Decoder::new();
    let mut out = Vec::new();
    for au in split_access_units(d) {
        match dec.decode(au) {
            Ok(Some(f)) => {
                let all = f.y.iter().chain(&f.u).chain(&f.v);
                out.push(all.fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)));
                if recycle {
                    dec.recycle_frame(f);
                }
            }
            Ok(None) => {}
            Err(_) => out.push(0),
        }
    }
    out
}

#[test]
fn recycled_planes_do_not_change_an_intact_stream() {
    for s in STREAMS {
        let a = decode(s, false);
        assert!(!a.is_empty() && a.iter().all(|&h| h != 0));
        assert_eq!(a, decode(s, true));
    }
}

#[test]
fn lost_repeated_and_cut_slices_do_not_panic() {
    for s in STREAMS {
        let at = nals(s);
        for w in at.windows(2) {
            let (a, b) = (w[0], w[1]);
            // Slices only: without its parameter sets a stream is one long error.
            if !matches!(s[a + 3] & 31, 1 | 5) {
                continue;
            }
            let half = a + 4 + (b - a - 4) / 2;
            for damaged in [
                [&s[..a], &s[b..]].concat(),
                [&s[..b], &s[a..]].concat(),
                [&s[..half], &s[b..]].concat(),
                [&s[..half], &s[a..]].concat(),
            ] {
                decode(&damaged, false);
                decode(&damaged, true);
            }
        }
    }
}

#[test]
fn b_slices_in_a_baseline_stream_do_not_panic() {
    // A Main profile stream with B slices, relabelled Baseline in its parameter set.
    let mut s = STREAMS[3].to_vec();
    let sps = nals(&s).into_iter().find(|&i| s[i + 3] & 31 == 7).unwrap();
    assert_eq!(s[sps + 4], 77);
    let want = decode(&s, false).len();
    s[sps + 4] = 66;
    let got = decode(&s, false);
    assert_eq!(got.len(), want);
    assert!(got.iter().all(|&h| h != 0), "a relabelled stream still decodes");
}
