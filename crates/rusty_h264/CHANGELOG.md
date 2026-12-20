# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.19.0](https://github.com/Remade-With-Rust/rusty_h264/compare/rusty_h264-v0.18.1...rusty_h264-v0.19.0) - 2026-12-20

### Other

- Decoder16; version 0.19.0
- *(decoder)* fuzz both decoders on four threads; export Decoder16 from rusty_h264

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
