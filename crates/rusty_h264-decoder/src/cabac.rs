//! CABAC arithmetic decoding engine (spec §9.3.3.2) + context initialization
//! (§9.3.1.1). The literal-spec engine (codIRange/codIOffset, RenormD), which is
//! bit-exact to openh264's optimized variant. Tables in [`crate::cabac_tables`].

#[allow(unused_imports)]
use alloc::borrow::ToOwned;
#[allow(unused_imports)]
use alloc::boxed::Box;
#[allow(unused_imports)]
use alloc::format;
#[allow(unused_imports)]
use alloc::string::{String, ToString};
#[allow(unused_imports)]
use alloc::vec;
#[allow(unused_imports)]
use alloc::vec::Vec;
use rusty_h264_common::cabac_tables::{CTX_INIT, LAST8X8, RANGE_LPS, SIG8X8, STATE_TRANS};

/// Profile-only bin census: how many bins of each class the engine decodes.
/// The entropy stage's time divided by these counts gives ns/bin — the number
/// that decides whether the engine or the syntax around it is the target.
#[cfg(feature = "profile")]
pub mod bin_census {
    use core::sync::atomic::Ordering::Relaxed;
    use rusty_h264_common::atomic::AtomicU64;
    pub static DECISIONS: AtomicU64 = AtomicU64::new(0);
    pub static BYPASSES: AtomicU64 = AtomicU64::new(0);
    pub static TERMINATES: AtomicU64 = AtomicU64::new(0);
    /// Decision bins whose renormalization shift was nonzero.
    pub static RENORMS: AtomicU64 = AtomicU64::new(0);
    pub fn reset() {
        DECISIONS.store(0, Relaxed);
        BYPASSES.store(0, Relaxed);
        TERMINATES.store(0, Relaxed);
    }
    pub fn snapshot() -> (u64, u64, u64) {
        (
            DECISIONS.load(Relaxed),
            BYPASSES.load(Relaxed),
            TERMINATES.load(Relaxed),
        )
    }
    pub fn renorms() -> u64 {
        RENORMS.load(Relaxed)
    }
}

/// Per-(packed-state, quartile) LPS range and per-state transitions.
///
/// A context model is ONE byte: `state * 2 + mps` (0..=127) — ffmpeg/openh264's
/// packing (H-35). The literal two-field form cost two loads and two stores per
/// bin plus `1 - mps` arithmetic; packed, a bin is one byte load, one table
/// lookup, one byte store, and `s & 1` for the value. This table folds the state
/// transition AND the state-0 MPS flip (spec §9.3.3.2.1.1) into the lookup, so
/// the decoded bins are identical by construction. Built at compile time from
/// the spec tables: no init cost, no `OnceLock` check on the hot path.
///
/// Why: the serial chain of a decision bin ended with a LATE load — the
/// transition table's address needs the LPS/MPS MASK, which exists only after
/// the compare, so the context write-back (and every same-context successor
/// bin: all unary and level-prefix loops re-read the context they just wrote)
/// waited on a ~5-cycle L1 load issued at the chain's end. Folding both
/// transition bytes into the SAME u32 the LPS quantity comes from makes them
/// arrive EARLY (with the lps load, whose address needs only `s` and `q`),
/// and the post-compare step becomes a 1-cycle shift-select:
/// `(entry >> (8 + (mask & 8))) & 0xFF`. 2 KB, L1-resident like the tables it
/// replaces on this path.
///
/// ONE 8-BYTE ROW per packed state (veins D1/D2): `[next_lps, next_mps, 0, 0,
/// lps(q0), lps(q1), lps(q2), lps(q3)]`. Everything a bin needs from its state is
/// then `row + small index`: the scaled range always has bit 63 set, so its top
/// three bits read `4 + quartile` and select the LPS range with no mask, and the
/// MPS flag itself selects the transition. One address per bin, one table base
/// for the whole parser, and 1 KB live where the wide form took 4.5 KB. 256 rows
/// cover every `u8` state by type; only `s < 128` is populated or read.
struct BinTables {
    row: [[u8; 8]; 256],
    /// ctxIdxInc of `[significant_coeff_flag, last_significant_coeff_flag]` per
    /// scan position of an 8x8 block (spec Table 9-43, the exact data the encoder
    /// writes with). Beside the rows, so the bin loop keeps one table base.
    map8: [[u8; 2]; 64],
}
static BIN: BinTables = BinTables {
    row: build_rows(),
    map8: build_map8(),
};

const fn build_map8() -> [[u8; 2]; 64] {
    let mut t = [[0u8; 2]; 64];
    let mut i = 0;
    while i < 64 {
        t[i] = [SIG8X8[i], LAST8X8[i]];
        i += 1;
    }
    t
}

/// ctxIdxInc of the significance (`which` 0) or last (`which` 1) flag at scan
/// position `i` of an 8x8 block.
#[inline(always)]
pub(crate) fn map8(i: usize, which: usize) -> usize {
    BIN.map8[i & 63][which & 1] as usize
}

const fn build_rows() -> [[u8; 8]; 256] {
    let mut t = [[0u8; 8]; 256];
    let mut s = 0;
    while s < 128 {
        let mps = s as u8 & 1;
        let new_mps = if s >> 1 == 0 { 1 - mps } else { mps };
        t[s][0] = (STATE_TRANS[s >> 1][0] << 1) | new_mps;
        t[s][1] = (STATE_TRANS[s >> 1][1] << 1) | mps;
        let mut q = 0;
        while q < 4 {
            t[s][4 + q] = RANGE_LPS[s >> 1][q];
            q += 1;
        }
        s += 1;
    }
    t
}

/// Bit position of the arithmetic offset field inside [`Engine::low`], and of
/// `codIRange` inside [`Engine::range`]: the field is the top nine bits.
const OFF: u32 = 55;

#[cfg(feature = "cabac-trace")]
mod trace {
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    pub static ON: AtomicBool = AtomicBool::new(false);
    pub static SYM: AtomicU64 = AtomicU64::new(0);
    #[inline(never)]
    pub fn emit(kind: &str, range: u32, offset: u64) {
        let n = SYM.fetch_add(1, Relaxed);
        eprintln!("{} {} r={} o={}", n, kind, range, offset);
    }
}

/// Bring-up symbol trace hook. Compiled OUT unless the `cabac-trace` feature is
/// on: the `if self.trace` test was a load + branch on EVERY bin (~154M per
/// 1080p clip) and its cold `eprintln!` arm was inlined at every decode site --
/// 54 print arms across the residual parser and the slice loop -- and the
/// escaping call kept the engine state pinned to memory.
#[inline(always)]
fn tr(kind: &str, eng: &Engine) {
    #[cfg(feature = "cabac-trace")]
    if trace::ON.load(core::sync::atomic::Ordering::Relaxed) {
        trace::emit(kind, (eng.range >> OFF) as u32, eng.low >> OFF);
    }
    #[cfg(not(feature = "cabac-trace"))]
    let _ = (kind, eng);
}

/// Zero-filled 4-byte window at the end of the buffer -- cold by construction.
#[cold]
#[inline(never)]
fn refill_tail(data: &[u8], p: usize) -> u32 {
    let b = |i: usize| data.get(p + i).copied().unwrap_or(0) as u32;
    (b(0) << 24) | (b(1) << 16) | (b(2) << 8) | b(3)
}

/// Puts 32 fresh stream bits where the marker stands and a new marker below
/// them (zero-filled past the end of the data). Only called with the marker
/// at bit 32 or above, so the insert shift is in `[0..=31]`.
///
/// OUT OF LINE and BY VALUE (vein D1): one call per 32 stream bits. Inlined, its
/// fifteen instructions sat in the middle of every bin and its operands (data
/// pointer, length, byte position) competed with the bin loop for registers;
/// by value there is no engine address to escape.
#[cold]
#[inline(never)]
fn refill_window(low: u64, data: &[u8], p: usize) -> u64 {
    // REFUTED (2026-09-04): `if p + 4 <= len { data[p..=p+3] }` does NOT fold
    // the four index checks -- `p + 4` may wrap in release, so LLVM cannot
    // derive `p + 3 < len` from it. The range `get` is two compares and zero
    // panic paths; keep it.
    let v = match data.get(p..p.wrapping_add(4)) {
        Some(c) => u32::from_be_bytes([c[0], c[1], c[2], c[3]]),
        None => refill_tail(data, p),
    };
    let at = low.trailing_zeros().wrapping_sub(32) & 31;
    (low & low.wrapping_sub(1)) | ((((v as u64) << 1) | 1) << at)
}

/// The arithmetic-decoder REGISTERS, by value. Three words. A parser pulls a copy
/// out of the [`Cabac`] (`view`), decodes a whole block or syntax element against
/// it -- LLVM keeps the words in registers because nothing they alias is
/// written -- and `commit`s once. Through `&mut Cabac` the same bins did 4 loads
/// + 4 stores EACH: the context-byte store `ctx[idx]` lands in the same struct
/// and LLVM will not prove it disjoint from `low`/`range`/`cnt`.
#[derive(Clone, Copy, Debug)]
pub struct Engine {
    /// Next byte to load into the bit window.
    byte_pos: usize,
    /// FUSED offset + window + FILL MARKER: `codIOffset << 55`, then the next
    /// stream bits left-aligned from bit 54 down, then a single 1 bit, then
    /// zeros. Renorm is ONE shift `low <<= n`: the next bits enter the offset
    /// field and the marker climbs with them, so no separate bit count exists
    /// to be decremented, compared, or kept in a register. Exact by invariant:
    /// `offset >= range <=> low >= range << 55` (window and marker are below
    /// bit 55 and can never flip the comparison), and the LPS subtraction
    /// cannot borrow into them. Zero-fill past the buffer end is preserved
    /// exactly (the fuzzer relies on it).
    low: u64,
    /// `codIRange << 55`. `range >= 256` puts its top bit at bit 63, so the
    /// renormalization count is `leading_zeros()` with no bias.
    range: u64,
}

/// Bits an [`Engine`] is GUARANTEED to hold after [`Engine::top_up`]: the marker
/// is at bit 31 or below, so bits 54..=32 are stream bits. A decision consumes
/// at most 6 (7 for the terminate-only state), a bypass bin 1.
#[cfg(test)]
const MIN_BITS: u32 = 23;

/// The 460 context models, each packed as `state * 2 + mps`. 1024 entries, so
/// `ctx_idx & 1023` is an index proof that costs nothing: a context index is a
/// base below 460 plus an offset that comes out of a byte, and that sum can never
/// reach 1024, so the mask folds away. Entries 460.. are never read.
pub type Ctx = [u8; 1024];

// OVERFLOW-CHECKED BUILDS (hardening gate H-05). The register arithmetic below
// is spelled `wrapping_*` and its shift counts masked, because every one of
// these operations is exact by the invariants documented on the fields and
// the overflow test the checked profile would add to each bin (several per
// bin, ~150M bins per 1080p clip) proved nothing the invariants do not:
//
// (Shifts use `wrapping_shl`, whose amount masking is exactly what the
// unchecked build does anyway: zero cost there, no shift test when checked.)
//
// * `range` is in `256..=510` between bins (renorm restores it), so
//   `range - lps` (`lps <= 240`) and `range - 2` cannot borrow, and
//   `leading_zeros(range) - 23` (range in `2..=510` after the subtraction) is
//   the renorm count in `0..=7`;
// * `cnt` stays in `REFILL_AT - 8 ..= 40` (refill when below `REFILL_AT`,
//   each bin consumes at most 7), so `cnt - n` and `cnt + 32` stay tiny, and
//   the refill insert shift `OFF - 32 - cnt` is in `2..=9`;
// * on a conforming stream `codIOffset < codIRange <= 510`, so `low < 2^50`
//   and the sign-trick subtraction `scaled - low - 1` stays far inside i64;
//   `low -= scaled & mask` subtracts only on the LPS path, where
//   `low >= scaled` is exactly what selected it.
//
// A NON-conforming stream can break the offset invariant (a 9-bit initial
// offset of 510/511 is forbidden by 9.3.1.2 but representable), after which
// these registers are garbage whatever the arithmetic does; the wrapping
// forms keep that garbage a wrong picture, which is the decoder's contract on
// hostile input (fuzzed panic-free), instead of a panic.

impl Engine {
    /// The registers of a slice (or post-I_PCM) start at `byte`: range 510, an
    /// empty window with the marker at bit 63, so the first refill drops the
    /// nine offset bits straight into the offset field.
    #[inline(always)]
    fn start(data: &[u8], byte: usize) -> Self {
        Engine {
            byte_pos: byte + 4,
            low: refill_window(1 << 63, data, byte),
            range: 510 << OFF,
        }
    }

    /// Buffered bits below the offset field (cold: I_PCM realignment only).
    fn buffered(&self) -> isize {
        OFF as isize - 1 - self.low.trailing_zeros() as isize
    }

    /// Refill if the window's low word has run dry -- the marker left it.
    #[inline(always)]
    pub fn top_up(&mut self, data: &[u8]) {
        if self.low as u32 == 0 {
            self.low = refill_window(self.low, data, self.byte_pos);
            self.byte_pos = self.byte_pos.wrapping_add(4);
        }
    }

    /// Renormalization (spec 9.3.3.2.2): keep `range >= 256`. BRANCHLESS shift
    /// count (the scaled range's `leading_zeros()` is exactly the iteration
    /// count of the spec loop; 54-62% of decisions renormalize, a coin flip, so
    /// a branch would mispredict); the refill is ONE shift of the fused register.
    #[inline(always)]
    fn renorm(&mut self) {
        let n = self.range.leading_zeros();
        self.range = self.range.wrapping_shl(n);
        self.low = self.low.wrapping_shl(n);
    }

    /// Decodes a context-coded bin (spec 9.3.3.2.1), updating the context model.
    #[inline(always)]
    pub fn decode_decision(&mut self, data: &[u8], ctx: &mut Ctx, ctx_idx: usize) -> u32 {
        let bin = self.decision_held(ctx, ctx_idx);
        self.top_up(data);
        bin
    }

    /// [`Engine::decode_decision`] WITHOUT the refill test: the caller knows the
    /// window still holds this bin's bits (see `MIN_BITS`).
    #[inline(always)]
    pub fn decision_held(&mut self, ctx: &mut Ctx, ctx_idx: usize) -> u32 {
        #[cfg(feature = "profile")]
        bin_census::DECISIONS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        tr("D", self);
        // BRANCHLESS bin decode (H-35, the `get_cabac_inline` shape of ffmpeg).
        // The LPS/MPS test is ~coin-flip on a well-adapted context, so a branch
        // mispredicts constantly; derive an all-ones/zero MASK and select.
        let ctx_idx = ctx_idx & 1023;
        let s = ctx[ctx_idx];
        // PRECONDITION: `range >= 256` on entry, so its scaled top bit is set.
        debug_assert!(
            self.range >> 63 == 1,
            "renorm invariant broken: range={}",
            self.range >> OFF
        );
        // Both loads are early: neither address needs the compare's outcome.
        let row = &BIN.row[s as usize];
        let lps = (row[(self.range >> 61) as usize] as u64) << OFF;
        let r = self.range.wrapping_sub(lps);
        // ONE subtraction is the compare AND the LPS offset; its borrow is
        // "offset < range", the MPS path.
        let (d, mps) = self.low.overflowing_sub(r);
        self.low = if mps { self.low } else { d };
        self.range = if mps { r } else { lps };
        ctx[ctx_idx] = row[mps as usize];
        // MPS -> s&1; LPS -> (s&1)^1.
        let bin = (s as u32 ^ mps as u32 ^ 1) & 1;
        #[cfg(feature = "profile")]
        if self.range >> 63 == 0 {
            bin_census::RENORMS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        self.renorm();
        bin
    }

    /// Decodes a bypass (equiprobable) bin (spec 9.3.3.2.3).
    #[inline(always)]
    pub fn decode_bypass(&mut self, data: &[u8]) -> u32 {
        #[cfg(feature = "profile")]
        bin_census::BYPASSES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        tr("B", self);
        let bin = self.bypass_held();
        self.top_up(data);
        bin
    }

    /// The bypass arithmetic. `2 * offset + bit >= range` is compared BEFORE the
    /// doubling, against half the scaled range: the offset field is already the
    /// top nine bits, so the doubled offset would not fit. BRANCHLESS: a bypass
    /// bin is a coin flip by definition (signs, EG suffix bits).
    #[inline(always)]
    fn bypass_held(&mut self) -> u32 {
        let (d, below) = self.low.overflowing_sub(self.range >> 1);
        let v = if below { self.low } else { d };
        self.low = v << 1;
        !below as u32
    }

    /// A bypass bin that FOLLOWS another bin of this engine with no refill in
    /// between -- the coefficient SIGN. The window holds `MIN_BITS` after every
    /// refill test, so one more bit cannot exhaust it, and whatever comes next
    /// is exact. Saves the refill test per sign.
    #[inline(always)]
    pub fn decode_bypass_sign(&mut self) -> u32 {
        #[cfg(feature = "profile")]
        bin_census::BYPASSES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        tr("B", self);
        self.bypass_held()
    }

    /// Decodes the terminate bin (spec 9.3.3.2.4); `true` ends the slice (or
    /// marks I_PCM). No renormalization on terminate.
    #[inline(always)]
    pub fn decode_terminate(&mut self, data: &[u8]) -> bool {
        #[cfg(feature = "profile")]
        bin_census::TERMINATES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        tr("T", self);
        // `range` holds at least 256 << OFF here, so this cannot borrow.
        self.range = self.range.wrapping_sub(2 << OFF);
        if self.low >= self.range {
            true
        } else {
            self.renorm();
            self.top_up(data);
            false
        }
    }
}

/// The CABAC decoder: arithmetic engine reading MSB-first from the RBSP plus the
/// 460 adaptive context models.
pub struct Cabac<'a> {
    data: &'a [u8],
    eng: Engine,
    ctx: Ctx,
}

impl<'a> Cabac<'a> {
    /// Initializes from the RBSP `data` at byte offset `start_byte` (the slice
    /// data, byte-aligned past the header), the QP of the slice (clamped 0..51),
    /// `cabac_init_idc`, and whether the slice is I/SI (spec 9.3.1).
    pub fn new(data: &'a [u8], start_byte: usize, qp: i32, init_idc: u32, is_i: bool) -> Self {
        let model = if is_i {
            0
        } else {
            ((init_idc + 1) as usize).min(3)
        };
        let q = qp.clamp(0, 51);
        let mut ctx = [0u8; 1024];
        for (i, c) in ctx.iter_mut().take(460).enumerate() {
            let (m, n) = CTX_INIT[i][model];
            let pre = (((m as i32 * q) >> 4) + n as i32).clamp(1, 126);
            // Packed as state*2 + mps; same (state, mps) pair as the spec form.
            *c = if pre <= 63 {
                ((63 - pre) as u8) << 1
            } else {
                (((pre - 64) as u8) << 1) | 1
            };
        }
        #[cfg(feature = "cabac-trace")]
        trace::ON.store(
            rusty_h264_common::knob("RH_CABAC_TRACE").is_some(),
            core::sync::atomic::Ordering::Relaxed,
        );
        Cabac {
            data,
            eng: Engine::start(data, start_byte),
            ctx,
        }
    }

    /// Engine state `(codIRange, codIOffset)` -- for bring-up verification against
    /// symbol 0 of the oracle (Brick 1.1). At slice start this is `(510, first-9-bits)`.
    pub fn dbg_state(&self) -> (u32, u32) {
        ((self.eng.range >> OFF) as u32, (self.eng.low >> OFF) as u32)
    }

    /// I_PCM sample position (spec 7.3.5 + 9.3.3.2.5). The PCM marker is a
    /// terminate bin; after it decodes as 1, the flush output of the encoder is
    /// already inside the borrowed offset bits of the engine, so the raw
    /// `pcm_sample_*` bytes start at the consumed-bit position rounded up to
    /// the next byte boundary (`pcm_alignment_zero_bit`s). `byte_pos*8 - buffered`
    /// is that consumed position (offset-field bits count as read, buffered
    /// bits do not). Valid only immediately after `decode_terminate()`
    /// returned `true` (no renormalization has run since).
    pub fn pcm_start_byte(&self) -> usize {
        let consumed = self.eng.byte_pos as isize * 8 - self.eng.buffered();
        ((consumed + 7) >> 3) as usize
    }

    /// Re-initializes the arithmetic engine at absolute `byte` (spec 9.3.1.2,
    /// invoked after the I_PCM samples), KEEPING the adaptive context models --
    /// only the engine registers restart. Mirrors the tail of [`Cabac::new`].
    pub fn reinit_at(&mut self, byte: usize) {
        self.eng = Engine::start(self.data, byte);
    }

    /// Split into `(data, engine copy, contexts)` for a register-resident run
    /// over many bins; finish with [`Cabac::commit`].
    #[inline(always)]
    pub fn view(&mut self) -> (&'a [u8], Engine, &mut Ctx) {
        (self.data, self.eng, &mut self.ctx)
    }

    /// Adopt the engine registers a [`Cabac::view`] run ended with.
    #[inline(always)]
    pub fn commit(&mut self, eng: Engine) {
        self.eng = eng;
    }

    /// One context-coded bin. Single-bin convenience over [`Engine::decode_decision`];
    /// multi-bin parsers take a [`Cabac::view`] instead.
    #[inline(always)]
    pub fn decode_decision(&mut self, ctx_idx: usize) -> u32 {
        let mut e = self.eng;
        let b = e.decode_decision(self.data, &mut self.ctx, ctx_idx);
        self.eng = e;
        b
    }

    /// One bypass bin (see [`Engine::decode_bypass`]).
    #[inline(always)]
    pub fn decode_bypass(&mut self) -> u32 {
        let mut e = self.eng;
        let b = e.decode_bypass(self.data);
        self.eng = e;
        b
    }

    /// The terminate bin (see [`Engine::decode_terminate`]).
    #[inline(always)]
    pub fn decode_terminate(&mut self) -> bool {
        let mut e = self.eng;
        let b = e.decode_terminate(self.data);
        self.eng = e;
        b
    }

    // NB: the byte offset where byte-aligned `pcm_sample` data resumes after an
    // I_PCM under CABAC IS wired: `pcm_start_byte()` + `reinit_at()` above are
    // the byte-realign/re-init pair, dispatched from the I_PCM arm of the
    // decoder in mb16 and gated by tests/ipcm_cabac.rs against ffmpeg.
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The range and transition tables written out one by one. Kept HERE (test-only)
    /// as the oracle that pins every field of the combined table the decoder reads to
    /// the spec's own tables.
    const fn build_lps_range() -> [u8; 4 * 128] {
        let mut t = [0u8; 4 * 128];
        let mut q = 0;
        while q < 4 {
            let mut s = 0;
            while s < 128 {
                t[q * 128 + s] = RANGE_LPS[s >> 1][q];
                s += 1;
            }
            q += 1;
        }
        t
    }
    /// ONE transition table covering both paths: `[0..128)` MPS (state advances,
    /// MPS unchanged), `[128..256)` LPS (state falls back; at state 0 the MPS
    /// FLIPS per spec §9.3.3.2.1.1 — baked in, never branched).
    const fn build_trans() -> [u8; 256] {
        let mut t = [0u8; 256];
        let mut s = 0;
        while s < 128 {
            let mps = s as u8 & 1;
            t[s] = (STATE_TRANS[s >> 1][1] << 1) | mps;
            let new_mps = if s >> 1 == 0 { 1 - mps } else { mps };
            t[128 + s] = (STATE_TRANS[s >> 1][0] << 1) | new_mps;
            s += 1;
        }
        t
    }
    static LPS_RANGE: [u8; 4 * 128] = build_lps_range();
    static TRANS: [u8; 256] = build_trans();

    /// Literal-spec CABAC *encoder* (§9.3.4), the inverse of [`Cabac`]. Used only
    /// to validate the decoder by round-trip — encode a bin sequence, decode it,
    /// assert equality. Encoder and decoder are independent algorithms (encode
    /// vs decode), so a shared latent bug is implausible; a clean round-trip over
    /// thousands of mixed bins exercises the full range/offset evolution, every
    /// `RANGE_LPS`/`STATE_TRANS` entry reached, and the bypass/terminate paths.
    struct Enc {
        low: u32,
        range: u32,
        outstanding: u32,
        first: bool,
        bits: Vec<u8>,
        ctx: Vec<(u8, u8)>, // (state, mps)
    }

    fn init_ctx(qp: i32, init_idc: u32, is_i: bool) -> Vec<(u8, u8)> {
        let model = if is_i {
            0
        } else {
            ((init_idc + 1) as usize).min(3)
        };
        let q = qp.clamp(0, 51);
        (0..460)
            .map(|i| {
                let (m, n) = CTX_INIT[i][model];
                let pre = (((m as i32 * q) >> 4) + n as i32).clamp(1, 126);
                if pre <= 63 {
                    ((63 - pre) as u8, 0)
                } else {
                    ((pre - 64) as u8, 1)
                }
            })
            .collect()
    }

    impl Enc {
        fn new(qp: i32, init_idc: u32, is_i: bool) -> Self {
            Enc {
                low: 0,
                range: 510,
                outstanding: 0,
                first: true,
                bits: Vec::new(),
                ctx: init_ctx(qp, init_idc, is_i),
            }
        }

        fn put_bit(&mut self, b: u32) {
            if self.first {
                self.first = false;
            } else {
                self.bits.push(b as u8);
            }
            while self.outstanding > 0 {
                self.bits.push((1 - b) as u8);
                self.outstanding -= 1;
            }
        }

        /// RenormE (§9.3.4.3.3).
        fn renorm(&mut self) {
            while self.range < 256 {
                if self.low < 256 {
                    self.put_bit(0);
                } else if self.low >= 512 {
                    self.low -= 512;
                    self.put_bit(1);
                } else {
                    self.low -= 256;
                    self.outstanding += 1;
                }
                self.range <<= 1;
                self.low <<= 1;
            }
        }

        /// EncodeDecision (§9.3.4.3.1).
        fn encode(&mut self, ctx_idx: usize, bin: u32) {
            let (state, mps) = self.ctx[ctx_idx];
            let q = ((self.range >> 6) & 3) as usize;
            let lps = RANGE_LPS[state as usize][q] as u32;
            self.range -= lps;
            if bin != mps as u32 {
                self.low += self.range;
                self.range = lps;
                let nm = if state == 0 { 1 - mps } else { mps };
                self.ctx[ctx_idx] = (STATE_TRANS[state as usize][0], nm);
            } else {
                self.ctx[ctx_idx].0 = STATE_TRANS[state as usize][1];
            }
            self.renorm();
        }

        /// EncodeBypass (§9.3.4.3.2).
        fn encode_bypass(&mut self, bin: u32) {
            self.low <<= 1;
            if bin != 0 {
                self.low += self.range;
            }
            if self.low >= 1024 {
                self.put_bit(1);
                self.low -= 1024;
            } else if self.low < 512 {
                self.put_bit(0);
            } else {
                self.low -= 512;
                self.outstanding += 1;
            }
        }

        /// EncodeTerminate(1) + flush (§9.3.4.5 / EncodeFlush) — ends the stream.
        fn finish(&mut self) -> Vec<u8> {
            self.range -= 2;
            self.low += self.range;
            self.range = 2;
            self.renorm();
            self.put_bit((self.low >> 9) & 1);
            let v = ((self.low >> 7) & 3) | 1;
            self.bits.push(((v >> 1) & 1) as u8);
            self.bits.push((v & 1) as u8);
            // Pack MSB-first into bytes.
            let mut out = vec![0u8; self.bits.len().div_ceil(8)];
            for (i, &b) in self.bits.iter().enumerate() {
                out[i / 8] |= b << (7 - (i % 8));
            }
            out
        }
    }

    /// Deterministic xorshift RNG so the test is reproducible.
    struct Rng(u32);
    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0
        }
    }

    /// Encode a scripted mix of context-coded, bypass, and terminate bins, then
    /// decode and assert every bin (and the terminate) round-trips exactly.
    fn roundtrip(qp: i32, init_idc: u32, is_i: bool, seed: u32, n: usize) {
        let mut rng = Rng(seed);
        // (kind, ctx, bin): kind 0 = decision, 1 = bypass.
        let mut script: Vec<(u8, usize, u32)> = Vec::with_capacity(n);
        let mut enc = Enc::new(qp, init_idc, is_i);
        for _ in 0..n {
            let r = rng.next();
            let kind = (r & 1) as u8;
            let ctx = (r >> 1) as usize % 460;
            let bin = (r >> 12) & 1;
            script.push((kind, ctx, bin));
            if kind == 0 {
                enc.encode(ctx, bin);
            } else {
                enc.encode_bypass(bin);
            }
        }
        let bytes = enc.finish();

        let mut dec = Cabac::new(&bytes, 0, qp, init_idc, is_i);
        for (i, &(kind, ctx, bin)) in script.iter().enumerate() {
            let got = if kind == 0 {
                dec.decode_decision(ctx)
            } else {
                dec.decode_bypass()
            };
            assert_eq!(got, bin, "bin {i} (kind {kind}, ctx {ctx}) mismatched");
        }
        assert!(
            dec.decode_terminate(),
            "terminate should signal end-of-stream"
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "0.19 s native: bulk engine round-trip, hours under Miri; native on every PR")]
    fn engine_roundtrip_many() {
        // Sweep QP, init model, and many random scripts: every code path
        // (LPS/MPS transitions across all 64 states, bypass, terminate, renorm).
        for &qp in &[0, 12, 26, 37, 51] {
            for &(idc, is_i) in &[(0u32, true), (0, false), (1, false), (2, false)] {
                for seed in 1..=40u32 {
                    roundtrip(
                        qp,
                        idc,
                        is_i,
                        seed.wrapping_mul(2654435761),
                        seed as usize * 53,
                    );
                }
            }
        }
    }

    #[test]
    fn engine_init_matches_spec() {
        // ctxIdx 0 (I mb_type, m=20 n=-15) at QP 26: preCtxState =
        // Clip3(1,126,(20*26>>4)-15) = 17 -> state 63-17 = 46, MPS 0.
        let dec = Cabac::new(&[0xFF, 0xFF, 0xFF], 0, 26, 0, true);
        // Packed as state*2 + mps (H-35): state 46, MPS 0 -> 92.
        assert_eq!(dec.ctx[0] >> 1, 46, "state");
        assert_eq!(dec.ctx[0] & 1, 0, "mps");
        // Engine init: range 510, offset = first 9 bits of 0xFFFF = 0x1FF.
        assert_eq!(dec.dbg_state(), (510, 0x1FF));
        // Nine of the first 32 bits are in the offset field, 23 are buffered.
        assert_eq!(dec.eng.buffered(), MIN_BITS as isize);
    }

    /// The row table against the spec-derived twins, every state and quartile.
    #[test]
    fn row_table_matches_twins() {
        for s in 0usize..128 {
            for q in 0usize..4 {
                let r = ((256 + 64 * q) as u64) << OFF;
                let l = BIN.row[s][(r >> 61) as usize];
                assert_eq!(l, LPS_RANGE[q * 128 + s], "s={s} q={q}");
            }
            assert_eq!(BIN.row[s][0], TRANS[128 + s], "lps s={s}");
            assert_eq!(BIN.row[s][1], TRANS[s], "mps s={s}");
        }
    }

    /// H-35 oracle: for EVERY packed state and range quartile, the packed tables
    /// must reproduce the literal spec derivation (RangeLPS, the bin value, and
    /// both transitions including the state-0 MPS flip) exactly. 512 cases —
    /// cheaper and stricter than trusting a corpus.
    #[test]
    fn packed_state_tables_match_spec_form() {
        for s in 0usize..128 {
            let (state, mps) = ((s >> 1) as u8, (s & 1) as u8);
            for q in 0usize..4 {
                assert_eq!(
                    LPS_RANGE[q * 128 + s],
                    RANGE_LPS[state as usize][q],
                    "lps s={s} q={q}"
                );
            }
            // MPS half: bin == mps, state advances, mps unchanged.
            let mps_t = TRANS[s];
            assert_eq!(
                mps_t >> 1,
                STATE_TRANS[state as usize][1],
                "mps-trans state s={s}"
            );
            assert_eq!(mps_t & 1, mps, "mps-trans mps s={s}");
            // LPS half: bin == 1-mps, state falls back, mps flips only at state 0.
            let lps_t = TRANS[128 + s];
            let want_mps = if state == 0 { 1 - mps } else { mps };
            assert_eq!(
                lps_t >> 1,
                STATE_TRANS[state as usize][0],
                "lps-trans state s={s}"
            );
            assert_eq!(lps_t & 1, want_mps, "lps-trans mps s={s}");
        }
    }

    /// H-35 oracle #2: the BRANCHLESS mask arithmetic must equal the literal
    /// `if offset >= range` form for every (range, offset, state) combination
    /// the engine can present — the mask, the two conditional updates, the
    /// transition-table half selection, and the bin value. This is the whole
    /// risk surface of the branchless rewrite, checked exhaustively rather than
    /// inferred from a corpus that happens to decode.
    #[test]
    fn branchless_mask_matches_conditional_form() {
        // Reachable domain only: renorm guarantees `range` in 256..=510 on entry
        // and the spec invariant `offset < range` holds throughout. (Widening
        // past this tests states the engine cannot present — and the wrapped
        // `range - lps` there makes BOTH forms meaningless, not just one.)
        for s in 0usize..128 {
            for range in [256u32, 257, 300, 383, 384, 400, 448, 509, 510] {
                for offset in [0u32, 1, 127, 128, 255, 256, 300, 383, 384, 509] {
                    if offset >= range {
                        continue;
                    }
                    let q = ((range >> 6) & 3) as usize;
                    let lps = LPS_RANGE[q * 128 + s] as u32;
                    let r1 = range.wrapping_sub(lps);
                    // literal spec form
                    let (mut lr, mut lo, lbin, lctx) = if offset >= r1 {
                        (lps, offset - r1, (s as u32 & 1) ^ 1, TRANS[128 + s])
                    } else {
                        (r1, offset, s as u32 & 1, TRANS[s])
                    };
                    // branchless form, exactly as `decode_decision` computes it
                    let mask = ((r1 as i32 - offset as i32 - 1) >> 31) as u32;
                    let bo = offset - (r1 & mask);
                    let br = r1.wrapping_add(lps.wrapping_sub(r1) & mask);
                    let bctx = TRANS[s | (mask as usize & 128)];
                    let bbin = (s as u32 ^ mask) & 1;
                    // (silence unused-mut on the literal bindings)
                    lr += 0;
                    lo += 0;
                    assert_eq!(
                        (lr, lo, lbin, lctx),
                        (br, bo, bbin, bctx),
                        "s={s} range={range} offset={offset}"
                    );
                }
            }
        }
    }

    #[test]
    fn tables_match_spec_boundaries() {
        assert_eq!(RANGE_LPS[0], [128, 176, 208, 240]);
        assert_eq!(RANGE_LPS[63], [2, 2, 2, 2]);
        assert_eq!(STATE_TRANS[0], [0, 1]);
        assert_eq!(STATE_TRANS[63], [63, 63]);
        assert_eq!(CTX_INIT[0][0], (20, -15));
    }
}
