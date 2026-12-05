//! Frame-geometry ceilings shared by the encoder and the decoder, and the
//! range hint built on them (hardening gate H-05).
//!
//! Both codecs refuse a frame of more than [`MAX_FRAME_MBS`] macroblocks: the
//! decoder in `Sps::parse` (a hostile SPS must not demand a multi-gigabyte
//! allocation), the encoder in `Encoder::new` (a stream our own decoder would
//! refuse). Every macroblock coordinate, block coordinate and plane width a
//! codec handles is therefore bounded, and [`geom`] hands that bound to the
//! optimiser at the point of use: with bounded factors, a sample index such
//! as `(mb_y * 16 + r) * stride + mb_x * 16 + c` is provably below 2^44, so the
//! overflow-checked build folds the per-index overflow tests away instead of
//! re-testing the frame-size check on every row of every block.

/// Largest frame either codec accepts, in macroblocks (≈ 4x H.264 Level 5.2's
/// MaxFS of 36,864: generous but finite).
pub const MAX_FRAME_MBS: usize = 36_864 * 4;
/// Largest macroblock count along either picture axis (a frame one macroblock
/// tall may be `MAX_FRAME_MBS` wide).
pub const MAX_MB_DIM: usize = MAX_FRAME_MBS;
/// The same ceiling in luma samples (< 2^22). Padded strides add at most a
/// few hundred samples, so [`MAX_STRIDE`] bounds those.
pub const MAX_SAMPLE_DIM: usize = MAX_MB_DIM * 16;
/// Ceiling for a padded plane stride or row count (`MAX_SAMPLE_DIM` plus any
/// realistic padding; < 2^22).
pub const MAX_STRIDE: usize = MAX_SAMPLE_DIM + 1024;

/// `v & mask`, `mask` the all-ones value just covering `max`: a no-op for every
/// geometry value it is applied to (each is `<= max`), which makes the value's
/// range visible to the optimiser. The `debug_assert!` keeps the claim that it
/// is a no-op tested.
///
/// A mask, not `v.min(max)`: callers pass a constant `max`, so this is ONE
/// `and` -- the `min` form's compare + `cmov` measured as a small cost in the
/// unchecked build on the per-neighbour lookups, where it buys nothing.
#[inline(always)]
pub fn geom(v: usize, max: usize) -> usize {
    debug_assert!(v <= max, "geometry value {v} above its ceiling {max}");
    v & ((max + 1).next_power_of_two() - 1)
}
