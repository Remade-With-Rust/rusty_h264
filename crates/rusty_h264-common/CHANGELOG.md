# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.0.0](https://github.com/Remade-With-Rust/rusty_h264/compare/rusty_h264-common-v0.19.0...rusty_h264-common-v1.0.0) - 2026-12-23

### Breaking

- **`global-alloc` is no longer a default feature** of `rusty_h264`,
  `rusty_h264-common`, `rusty_h264-encoder` or `rusty_h264-decoder`. A library
  must not choose the allocator of the program that uses it. Defaults are now
  `["std", "asm"]`. To keep rusty_alloc as your process allocator (the one
  the codec is measured under), enable it from your binary:
  `rusty_h264 = { version = "1", features = ["global-alloc"] }`.

### Performance

- Shared kernels and tables behind the decoder's 30% to 41% and the encoder's 30% to
  48% cut in instructions against 0.19.0.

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

### Changed

- The `global-alloc` feature no longer installs rusty_alloc under `cfg(miri)`,
  so suites that inherit the feature can run under Miri (native builds are
  unchanged).

## [0.17.4](https://github.com/Remade-With-Rust/rusty_h264/compare/rusty_h264-common-v0.17.3...rusty_h264-common-v0.17.4) - 2026-11-23

### Other

- bump rusty_alloc-api to 2.6.0 ([#38](https://github.com/Remade-With-Rust/rusty_h264/pull/38))

## [0.17.2](https://github.com/Remade-With-Rust/rusty_h264/compare/rusty_h264-common-v0.17.1...rusty_h264-common-v0.17.2) - 2026-11-09

### Other

- *(common)* keep the 8x8 reconstruct oracle light under Miri
- *(decoder)* 44 byte-identical instruction-count wins across 15 veins

## [0.17.1](https://github.com/Remade-With-Rust/rusty_h264/compare/rusty_h264-common-v0.17.0...rusty_h264-common-v0.17.1) - 2026-11-09

### Other

- nz_map without expect() (the crate's clippy policy)
- Merge origin/main (v0.17.0, decoder fixes #24-#26) into perf/encoder-ir-veins
- common V14-3: CAVLC block scan over the nonzero map (the intra trial's rate)
- enc V13-3: half-pel planes rebuilt into a retired picture's planes
- common V13-1: MC edge windows -- constant-width rows, no zero-length fills
- common V4-3: mc_chroma builds an edge tile row-wise
- common V4-2: luma_tile_into builds an edge halo row-wise
- common V4-1: mc_luma's edge full-pel copy is row-wise, not per-pixel
- common V8-3: interior sub-pel luma MC runs on the reference in place
- common V8-2: const-width full-pel luma copies for every partition width
- common V8-1: interior sub-pel chroma MC reads the reference in place

## [0.17.0](https://github.com/Remade-With-Rust/rusty_h264/compare/rusty_h264-common-v0.16.0...rusty_h264-common-v0.17.0) - 2026-10-28

### Other

- *(miri)* make the H-23 gate finish — fix one real test bug, skip the sweeps
- make main green — fix the root cause behind each failing gate
- bump rusty_alloc-api to =2.2.6 ([#19](https://github.com/Remade-With-Rust/rusty_h264/pull/19))
- bump rusty_alloc-api to =2.2.5 ([#17](https://github.com/Remade-With-Rust/rusty_h264/pull/17))
- 87% of every allocation was one Box::new that skipped its own pool
- narrow the motion grids to (i16,i16) - 2.90 GB of pool clear removed
- narrow the reference-index grids i32 -> i8 (-103 MB of memset)
- overflow-checks cost 22.5% of decode — moved to release-checked
- audit pass 2 — 6% to 89% of in-scope gates, every unit >=85%
- close H-03/04/05/07/13/14/15/16/31/39 + threat model
- use-protection-please first pass — 41 gates x 8 units, depth=deep
- put the 8x8-transform flag in the intra table, so the filter stops asking
- record one more refutation on the derivation's argument list
- move the derivation's output pointer into a register argument
- build the packed record where it lives (spills -72%)
- add a spill column to the row-hook census, and record what it settled
- outline the per-lane edge arms, now the minority case
- the filter keeps boundary strengths at byte width
- an intra record is one boolean, and the filter stops touching a TLS
- coded flags a word at a time, and a provable kind row
- pack a uniform macroblock from one block, not sixteen
- one motion test per macroblock edge when both sides are uniform
- take the uniformity answer from mb_kind instead of recomputing it
- fold the paired motion tests, share the edge nnz mask, split the hot prefix
- derive boundary strengths at u8, not i32 (-223 instrs on the decoder's derivation path)
