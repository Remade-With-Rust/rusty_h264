# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.0.0](https://github.com/Remade-With-Rust/rusty_h264/compare/rusty_h264-v0.19.0...rusty_h264-v1.0.0) - 2026-12-23

### Breaking

- **`global-alloc` is no longer a default feature** of `rusty_h264`,
  `rusty_h264-common`, `rusty_h264-encoder` or `rusty_h264-decoder`. A library
  must not choose the allocator of the program that uses it. Defaults are now
  `["std", "asm"]`. To keep rusty_alloc as your process allocator (the one
  the codec is measured under), enable it from your binary:
  `rusty_h264 = { version = "1", features = ["global-alloc"] }`.

### Performance

- Decoding takes 30% to 41% fewer instructions than 0.19.0 and encoding 30% to 48%
  fewer (callgrind, x86-64-v3), for the same bytes.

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

## [0.17.2](https://github.com/Remade-With-Rust/rusty_h264/compare/rusty_h264-v0.17.1...rusty_h264-v0.17.2) - 2026-11-09

### Other

- decoder speed against 0.17.1 in the READMEs

## [0.17.1](https://github.com/Remade-With-Rust/rusty_h264/compare/rusty_h264-v0.17.0...rusty_h264-v0.17.1) - 2026-11-09

### Other

- encoder speed against 0.17.0 -- all three presets, CPU time and Ir

## [0.17.0](https://github.com/Remade-With-Rust/rusty_h264/compare/rusty_h264-v0.16.0...rusty_h264-v0.17.0) - 2026-10-28

### Other

- overflow-checks cost 22.5% of decode — moved to release-checked
- audit pass 2 — 6% to 89% of in-scope gates, every unit >=85%
- close H-03/04/05/07/13/14/15/16/31/39 + threat model
- use-protection-please first pass — 41 gates x 8 units, depth=deep
