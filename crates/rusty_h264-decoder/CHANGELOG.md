# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.0.0](https://github.com/Remade-With-Rust/rusty_h264/compare/rusty_h264-decoder-v0.19.0...rusty_h264-decoder-v1.0.0) - 2026-12-23

### Breaking

- **`global-alloc` is no longer a default feature** of `rusty_h264`,
  `rusty_h264-common`, `rusty_h264-encoder` or `rusty_h264-decoder`. A library
  must not choose the allocator of the program that uses it. Defaults are now
  `["std", "asm"]`. To keep rusty_alloc as your process allocator (the one
  the codec is measured under), enable it from your binary:
  `rusty_h264 = { version = "1", features = ["global-alloc"] }`.

### Performance

- 30% to 41% fewer instructions than 0.19.0 (callgrind, nine streams, x86-64-v3), for
  the same pictures.

### Security

- 1.0.0 hardening pass (use-protection-please, deep re-audit; see
  `docs/plans/use-protection-please.md`). The v1.0 gates are closed with
  evidence except two that cannot close on day one: 30 days of continuous
  fuzzing (H-27), a time-bounded waiver, and the residual-risk register (H-41),
  both PROPOSED and awaiting the owner's acceptance:
  - Overflow checks are on in the workspace's release profile, for about 1% or less.
  - `cargo vet`: 20/20 crates of the shipped closure certified, 0 exemptions
    (was 15 audited / 88 exempted); enforced per PR.
  - Miri on every published crate's suite, per PR.
  - A daily 30-minute coverage-guided fuzz campaign per decoder entry point,
    corpus carried between runs.
  - `cargo deny` / `cargo audit` clean with empty ignore lists; every GitHub
    Action pinned to a commit SHA.

### Fixed

- A B slice in a stream whose profile has none panicked the decoder. This is in the
  published 0.19.0; it takes a damaged stream.
- Vectors, QP steps, picture distances and levels from a damaged stream wrap in every
  build instead of panicking one with overflow checks on.
- A panic in one worker of `decode_stream_threaded` reaches the caller. It used to leave
  the call waiting for ever.
- A slice that fails part way no longer leaves its modes for the next one, and a block
  whose reference picture is missing is zero.
- Macroblocks that a damaged stream decodes a second time are deblocked by their new
  motion, the same in every build.

### Changed

- The headful viewer examples (`sim_sxs`, `sim_oppy`) and their `minifb`
  dev-dependency moved to the separate `bench/` workspace. No library change.

## [0.17.2](https://github.com/Remade-With-Rust/rusty_h264/compare/rusty_h264-decoder-v0.17.1...rusty_h264-decoder-v0.17.2) - 2026-11-09

### Other

- decoder speed against 0.17.1 in the READMEs
- *(decoder)* 44 byte-identical instruction-count wins across 15 veins

## [0.17.0](https://github.com/Remade-With-Rust/rusty_h264/compare/rusty_h264-decoder-v0.16.0...rusty_h264-decoder-v0.17.0) - 2026-10-28

### Fixed

- the profile census compiles again, and the decoder builds no_std ([#20](https://github.com/Remade-With-Rust/rusty_h264/pull/20))

### Other

- Merge remote-tracking branch 'origin/main' into fix16
- gate the field-picture refusal too ([#16](https://github.com/Remade-With-Rust/rusty_h264/pull/16))
- Decode frame pictures of streams that permit field coding
- 87% of every allocation was one Box::new that skipped its own pool
- the plane recycle pool was never fed - 4.34 GB of wasted zeroing
- narrow the motion grids to (i16,i16) - 2.90 GB of pool clear removed
- the List-1 grids are B-only, so stop clearing them without B (-36%)
- four more, from the encoder and the PPS-gated grids
- the mvd cache stores what the context can read, not what was parsed
- second pass of the copy hunt — the census's own two blind spots
- carry the POC lookup table, not its per-block expansion (-37 MB)
- narrow the reference-index grids i32 -> i8 (-103 MB of memset)
- overflow-checks cost 22.5% of decode — moved to release-checked
- audit pass 2 — 6% to 89% of in-scope gates, every unit >=85%
- close H-03/04/05/07/13/14/15/16/31/39 + threat model
- use-protection-please first pass — 41 gates x 8 units, depth=deep
- no production panic sites — 47 to 0 (H-18)
- put the 8x8-transform flag in the intra table, so the filter stops asking
- move the derivation's output pointer into a register argument
- build the packed record where it lives (spills -72%)
- mark single-partition B macroblocks uniform (mb_uniform now -86..-96%)
- coded flags a word at a time, and a provable kind row
- pack a uniform macroblock from one block, not sixteen
- mark the B classes whose motion the decoder already knows is uniform
- one motion test per macroblock edge when both sides are uniform
- take the uniformity answer from mb_kind instead of recomputing it
- derive boundary strengths at u8, not i32 (-223 instrs on the decoder's derivation path)
