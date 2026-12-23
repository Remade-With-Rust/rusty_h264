# Changelog

All notable changes to this project are documented here. The format is loosely
based on [Keep a Changelog](https://keepachangelog.com/); this project uses
[Semantic Versioning](https://semver.org/).

## [1.0.0] - unreleased (publishes when the 1.0 release PR merges)

All five published crates (`rusty_h264`, `-common`, `-decoder`, `-encoder`,
`-accel`) move to 1.0.0 together. Decoding takes 30% to 41% fewer instructions than
0.19.0 and encoding 30% to 48% fewer, for the same bytes. One breaking change for users
of the codec: `global-alloc` is no longer a default feature (below). One tightening:
`Encoder::new` refuses frames above the decoder's frame-size ceiling (below).

### Breaking

- **`global-alloc` is no longer a default feature** of `rusty_h264`,
  `rusty_h264-common`, `rusty_h264-encoder` or `rusty_h264-decoder`. A library
  must not choose the allocator of the program that uses it. Defaults are now
  `["std", "asm"]`. To keep rusty_alloc as your process allocator (the one
  the codec is measured under), enable it from your binary:
  `rusty_h264 = { version = "1", features = ["global-alloc"] }`.
- **`rusty_h264-accel` only:** `MeCtx::new` and `SatdGrid::new` take a prepared
  `&SatdSource`. This is the kernel crate; the encoder, decoder and facade keep their API.

### Performance

Instructions executed against 0.19.0 (callgrind, one thread, x86-64-v3, output
byte-identical), three clips each unless noted:

| | |
|---|---|
| Decode, CAVLC | -30% to -36% |
| Decode, CABAC Main | -37% to -40% |
| Decode, High | -38% to -41% |
| Encode, `fast` | -39% to -46% |
| Encode, `balanced` (two clips) | -30%, -33% |
| Encode, `quality` (one clip) | -48% |

On the clock, on a machine that was also doing other work, decoding took 0.68 to 0.78 of
0.19.0's time and encoding 0.71 to 0.88. ARM was tested but not timed.

### Security

- **The 1.0.0 hardening pass** (use-protection-please, deep re-audit of all
  eight units). Per-unit status lives in each `docs/plans/use-protection-please.md`
  and the README tables rendered from them.
  - **`cargo vet`: 20/20 certified, 0 exemptions** (was 15 audited, 88
    exempted). The headful viewers and their `minifb` dev-dependency moved to
    the separate `bench/` workspace, so the codec workspace's lock is exactly
    the shipped closure; every remaining crate is covered by an audit or a
    trust entry, and a `vet` job enforces it per PR. Four trust entries without
    an owner precedent are marked PROPOSED.
  - **Miri on every published crate**, per PR (was `-common` only). The first
    run of `rusty_h264-accel` found real UB, fixed below.
  - **Continuous fuzzing**: `fuzz-campaign.yml` runs each decoder entry point
    for 30 minutes daily under ASan with overflow checks, carrying the corpus
    between runs.
  - `cargo deny` and `cargo audit` clean with **empty ignore lists**
    (RUSTSEC-2024-0384 left with `minifb`); `pin-project-lite` 0.2.17, yanked
    upstream, left the lock the same way.
  - Every GitHub Action pinned to a commit SHA (was tags).
  - **Overflow checks are on in the release profile.** They cost +0.3% to +1.1% of the
    instructions of a decode and +0.2% to +0.4% of an encode; a month ago it was 10%, and 17%
    to 24%. Indices, proved ranges and values out of the bitstream are now spelled as
    such in the hot paths (`geom::Ix`, `exact::Ex`, `wrapping_*`), and everything else
    is tested. The profile covers this workspace's builds. Your program sets its own, and
    can now turn the checks on for far less than before.

### Changed

- **`rusty_h264-encoder`: `Encoder::new` refuses frames above 147,456
  macroblocks** (`EncodeError::Unsupported("frame too large")`) -- the same
  ceiling the decoder has always enforced on an SPS (about 4x Level 5.2's
  MaxFS), so the encoder no longer emits streams its own decoder rejects. It
  also bounds every whole-frame pixel sum the encoder's analysis passes take.

### Fixed

- **`rusty_h264-decoder`: a damaged stream could panic the decoder.** A B slice in a
  stream whose profile has none read grids that did not exist. This is in the published
  0.19.0; conforming streams are not affected.
- **`rusty_h264-decoder`: damaged input no longer overflows in builds with overflow
  checks.** Vectors, QP steps, picture distances and levels from a damaged stream wrap in
  every build, as they always did without the checks.
- **`rusty_h264-decoder`:** a slice that fails part way no longer leaves its modes for the
  next one, and a block whose reference picture is missing is zero instead of whatever
  the recycled buffer held. Only damaged streams are affected.
- **`rusty_h264-decoder`: B-direct colocated-zero test on an `i16::MIN`
  motion vector.** `mv.abs() <= 1` wrapped (release) or panicked
  (overflow-checked) on a vector of -32768; it is now a range test. No
  conforming stream can carry such a vector, so decoded output is unchanged.
- **`rusty_h264-accel`: out-of-bounds pointer arithmetic in `avg_2d` (AVX2).**
  After the last row the kernel advanced each plane pointer by a full stride,
  past the end of any plane whose final row is shorter than the stride. That is
  undefined behaviour even though nothing was read there; no out-of-bounds
  load or store occurred and output never changed. Found by Miri; regression
  test `avg2d::tests::avg_2d_last_row_tight`.
- **`rusty_h264-accel`: SSSE3/SSE4.1 instructions behind an SSE2-only
  dispatch.** Chroma MC (`pmaddubsw`/`pmulhrsw`), luma MC rounding
  (`pmulhrsw`) and three deblocking helpers (`pabsw`, `pblendvb`, `pmovsxbw`)
  ran unconditionally on x86-64 because "the build is x86-64-v3" -- true only
  inside this workspace. Anyone building the published crate for plain x86-64
  got undefined behaviour and, on a CPU without SSSE3/SSE4.1, an
  illegal-instruction crash on the first P-frame or deblocked edge. Each op is
  now behind `cfg(target_feature)` with an exact SSE2 equivalent; this
  workspace's v3 build is unchanged. Found by Miri on the baseline build.

## [0.19.0] - 2026-12-20

The decoder reads **more than 8 bits per sample**: High 10 and the rest of the 4:2:0
formats up to 14 bits.

### Added

- **`Decoder16`** decodes 4:2:0 streams of 8 to 14 bits into a `YuvFrame16`, which has
  16-bit samples. It supports what `Decoder` does, including B slices, the 8x8
  transform, scaling matrices, explicit weighted prediction, field pictures and MBAFF.
  Both 10-bit 4:2:0 streams of the JVT-FR-EXT suite match, and so do 17 others compared
  with FFmpeg picture by picture.

  Rickey Visinski opened the request with a working decoder and test streams (#23).
  This is a separate implementation, and three of those streams are now in our tests.

`Decoder` still refuses these streams with `DecodeError::Unsupported`, so nothing
changes for code that uses it.

### Performance

- 8-bit streams are as fast as before: -0.34% to +0.02% executed instructions on six x264
  streams against 0.18 (callgrind, the workspace's x86-64-v3 build).
- `Decoder16` uses one thread and portable code. Against FFmpeg on one thread it takes
  0.9 to 1.3 times as long on three x264 10-bit streams, and 2.3 and 2.7 times on the two
  1080i streams of the JVT-FR-EXT suite.

## [0.18.1] - 2026-12-20

### Fixed

- **Crash on x86-64 CPUs without SSSE3 or SSE4.1** (AMD before 2011, and the default CPU
  of some virtual machines). The chroma motion, luma rounding and loop-filter kernels used
  instructions from those sets without checking for them. Chroma motion now picks its
  kernel at run time; the others use SSE2 unless the build targets more. Pictures are the
  same on every path.
- The AVX2 averaging kernel computed a pointer one row past its plane after the last row.
  It was never read or written through. Both were found by Miri.

### Performance

- **Builds that do not target AVX2 run 9% to 13% fewer instructions** (decoding, callgrind,
  six x264 streams). Those unchecked instructions could not be inlined there, so each one
  was a function call. This is how a user of the published crate normally builds. Builds
  for x86-64-v3 are unchanged.

## [0.18.0] - 2026-12-20

The decoder reads **interlaced video**: field pictures, MBAFF, and streams that mix
them with progressive frames, as broadcast TV, Blu-ray, camcorders and CCTV produce.
The official JVT-AVC_V1 suite goes from 77 to **130 of 135** streams matching, still
with none decoded wrongly; the five left use FMO (3) or SP/SI slices (2) and are
refused. Of the High-profile suite (JVT-FR-EXT, 69 streams) all 44 that are 8-bit
4:2:0 match.

### Added

- **Interlaced decoding**: field pictures (PAFF) and macroblock-adaptive frame/field
  coding (MBAFF), CAVLC and CABAC, Main and High profile. Both fields come back in one
  `YuvFrame`.
- **Explicit weighted prediction in B slices.**
- **`Decoder::flush`** returns a frame whose second field never came; call it after the
  last access unit until it returns `None`. Progressive streams never need it, and
  `decode_stream` does it for you.

### Fixed

- **A Cr QP offset that differs from the Cb one** (`second_chroma_qp_index_offset`) was
  ignored: wrong colours, no error. Streams that use it decode correctly now.

### Performance

- Progressive streams keep their own path. Executed instructions on eight x264 streams
  (callgrind, the workspace's x86-64-v3 build) against 0.17.5: -0.24% to +0.004%.
- Interlaced streams decode on one thread for now, also when more are asked for.

## [0.17.5] - 2026-12-19

A decoder correctness release, and a faster one. The official JVT-AVC_V1 suite (135 streams, Fluster's
list and MD5s) goes from 67 matching and **8 wrong** to **77 matching and none wrong**;
the remaining 58 use features the decoder refuses (interlaced coding, FMO, SP/SI,
explicit weighted B). Thanks to @virzak for running the suite and reporting it (#44).

### Fixed

- **Slices that start in the middle of a macroblock row** (`slice-max-size`,
  `slice-max-mbs`: the usual layout for streaming) decoded 8x8-transform intra blocks
  from a sample of another slice. Wrong pictures, no error.
- **Cropping** applied only the right and bottom offsets; left and top are honoured now
  (CVFC1). Offsets whose 32-bit sum wraps are refused.
- **I_PCM macroblocks** are deblocked as QP 0 (CAPCM1, CAPM3).
- **Reference marking** repeated in every slice of a picture is carried out once. Run
  again, "assign long-term" dropped the picture it had just marked, and the stream ended
  in `bitstream truncated` (MR1, MR3, MR4, MR5).
- **Memory-management operation 5** restarts the picture order count, so later pictures
  come out in the right place. `Decoder::last_poc` keeps rising across such a restart:
  callers that sort by it need no change.
- **List 1** starts with its second entry when both lists are the same, also when only one
  entry is active (HCMP1, last frame).
- **Pictures that mix slice types**: an I or P slice after a B slice was read as a B slice
  (CABAST3, CABASTBR3, refused before), and edge strengths used the reference lists of
  whichever slice came last.
- **Loop-filter settings that differ between slices of one picture** apply per slice, not
  the last slice's to the whole picture.
- **Temporal direct** uses the co-located block's List 1 motion when it has no List 0.
- **`pic_order_cnt_type` 1** is computed as specified; it was approximated by frame order.
- **A gap in `frame_num`** no longer pushes a long-term reference out.
- **Threaded decoding** keeps the parameter sets each picture started with. A stream that
  redefines an id half way failed or decoded wrongly with more than one thread (six more
  suite streams: CABA3, CACQP3, CAWP1, CVWP1, CVWP2, CVWP3).

### Changed

- Pictures cropped only at the bottom (every 1080p stream: 1088 coded rows) move out of
  the decoder instead of being copied, and `recycle_frame` reuses their planes.
- I_PCM samples are copied a row at a time.
- **Builds that do not target AVX2 get three more AVX2 kernels**, found at run time: the
  8x8 inverse transform, the bi-prediction average over a skipped run, and the horizontal
  luma edge of the loop filter. They were compiled only under `-C target-cpu=x86-64-v3`,
  which this workspace sets and a user of the published crate normally does not.
- Temporal direct looks references up in the slice's flat table.

Executed instructions per stream against 0.17.4, for a default (baseline x86-64) build,
counted with callgrind, 12 to 30 frames each, x264 streams at QP 26:

| Stream | 0.17.4 | 0.17.5 | Change |
|---|--:|--:|--:|
| 1080p Main | 455.2 M | 415.5 M | **-8.7%** |
| 720p High, 4 slices | 364.0 M | 345.1 M | **-5.2%** |
| CIF High | 159.7 M | 153.6 M | **-3.8%** |
| 720p Main | 354.5 M | 344.0 M | **-3.0%** |
| 720p High | 541.6 M | 525.9 M | **-2.9%** |
| CIF Baseline (CAVLC) | 123.0 M | 119.6 M | **-2.8%** |
| 720p Baseline (CAVLC) | 227.0 M | 221.5 M | **-2.4%** |
| CIF Main | 155.4 M | 152.6 M | **-1.8%** |

## [0.17.3] - 2026-11-19

### Fixed

- **Encoder: scrolling screen content is found by the fast preset's motion
  search.** A page of text scrolling a few rows per frame defeated the
  predictor-local diamond (it settles on a one-glyph sideways step), so every
  P-frame coded at intra cost. The fast preset now seeds each 16x16 search with
  a per-picture shift hint (row/column luma projections, whole-picture and per
  256-px strip, ±64 px), the co-located vector of the previous picture and the
  three neighbour vectors individually. Desktop configuration
  (`EncoderConfig::baseline`, constant QP 26), 1080p page scrolling 3 rows per
  frame: **515,044 → 7,338 bytes per P-frame, 20.6 → 4.2 ms**, mean luma error
  2.24 → 1.00; 1440p 891,402 → 7,219 bytes. Static and typing frames are no
  slower (typing −21% bytes). Real clips (foreman, FourPeople, shields; desktop
  and default configurations) code 0.03–2.8% fewer P-frame bytes at the same
  Y-PSNR (worst −0.001 dB) or better.
  Bitstream-changing for `Preset::Fast` P-frames; every stream decodes
  identically under ffmpeg.
- **Encoder: Baseline and Constrained Baseline no longer signal weighted
  prediction.** `weightp` defaults on and `EncoderConfig::baseline()` inherited
  it, so every Constrained Baseline stream set `weighted_pred_flag = 1` in the
  PPS and carried a `pred_weight_table` in each P slice, which those profiles
  forbid (H.264 A.2.1). `baseline()` now turns it off, `Encoder::new` clamps it
  for both Baseline profiles, and the PPS gates `weighted_pred_flag` /
  `weighted_bipred_idc` on the profile.

## [0.17.2] - 2026-11-09

A decoder speed release. **Every change is byte-identical**: each of the 44 changes
below was gated on 26 streams decoding to the same bytes as ffmpeg (three x264
presets on three clips, plus 19 feature streams: multiple slices, temporal direct,
constrained intra, scaling matrices, eight references, CAVLC B-frames, cropping,
deblocking off and offset, all-intra and both QP extremes), the no-`asm` build
included, and each was measured by an exact instruction count (callgrind) rather
than a clock. No public API was removed or changed.

**The decoder executes 21–31% fewer instructions and uses 1.16–1.25× less CPU
time:**

| `decode_bench` | instructions, 0.17.1 | this release | change | CPU time |
|---|---:|---:|---:|---:|
| foreman CIF x120, Baseline (CAVLC) | 507,668,840 | 392,753,906 | **−22.6%** | |
| foreman CIF x120, Main | 615,165,341 | 483,453,499 | **−21.4%** | **1.17× faster** |
| FourPeople 720p x60, Main | 1,160,749,414 | 797,669,632 | **−31.3%** | **1.22× faster** |
| FourPeople 720p x60, High | 1,681,077,750 | 1,240,291,729 | **−26.2%** | |
| shields 720p x60, Baseline (CAVLC) | 2,318,032,390 | 1,805,352,438 | **−22.1%** | **1.25× faster** |
| shields 720p x60, Main | 2,631,821,994 | 2,058,426,970 | **−21.8%** | |
| shields 720p x60, High | 2,969,331,440 | 2,332,722,099 | **−21.4%** | **1.16× faster** |

<sub>Streams: x264 at QP 26; Baseline is `veryfast` CAVLC, Main `medium`, High
`slower` (`bench/make_ir_corpus.sh`). Instructions: callgrind, single thread,
exact, this workspace's release build. CPU time: one pinned core, 0.17.1 and this
release alternated in 15 ABBA pairs per stream, same output in every pair; the new
decoder was faster in 59 of 60 pairs. Two parts of the drop depend on the caller or
the build. `Decoder::recycle_frame` (new, below) skips the plane zero-fill when
frames are handed back: about 89M instructions per 720p stream here, because the
bench recycles. And this workspace's release profile (fat LTO,
`-tail-dup-size=4`) is about 11% of the drop; it applies to builds of this
workspace, not to a dependent that builds these crates with its own profile. The
full per-change record is `docs/plans/ir-wins-ledger.md`.</sub>

### Performance

- **Deblocking.** Per-edge `tc` values come from static per-index rows instead of
  two range tests per lane; the edge mask and the internal-edge thresholds are no
  longer rebuilt per edge; the two-list boundary-strength rule exits early on
  identical motion. The vertical-edge luma kernel loads its rows off one base
  pointer and both halves' `tc` lanes from one load, and the horizontal-edge luma
  kernel filters all 16 columns in one AVX2 pass.
- **8x8 residual.** A fused AVX2 8x8 inverse transform adds straight into the
  picture (`rusty_h264_accel::idct8x8_add`), replacing the scalar transform, the
  prediction gather, the add-and-clip block and the row copies; the parser stores
  8x8 coefficients in raster order, so no un-scan pass runs.
- **Prediction.** Explicit weighted prediction runs once per macroblock, or per
  uniform 8x8 quadrant, instead of per 4x4 block; B_Skip zero-motion bands average
  one strided block per plane (`rusty_h264_accel::avg_2d`); implicit bi-weights come
  from a per-slice table and blend in exact 16-bit lanes.
- **Residual ladder and slice loop.** All-zero 8x8 quadrants and cbp-0 chroma copy
  the prediction directly; the CABAC loop fills B neighbour caches only for the
  lists the macroblock type reads; deferred CAVLC inter macroblocks no longer build
  prediction buffers they never read.
- **Plumbing.** Grid fills run at constant widths, removing about a million libc
  `memset` calls per run; per-picture grids and output planes are reused;
  start-code and emulation-prevention scans skip zero-free 8-byte words; the
  Exp-Golomb fast path is inlined.
- **Build (this workspace).** Fat LTO with the deblock kernels kept out of line,
  and an LLVM tail-duplication budget of 4. The same profile lowers the encoder's
  instructions too, with identical output bytes on its nine gate encodes: −1.27%
  on `Fast`, −1.08% on `Balanced` and −0.22% on `Quality` (foreman CIF x30,
  callgrind).

### Added

- `Decoder::recycle_frame`: hand a decoded frame back so the next picture reuses
  its planes without zeroing them.
- `rusty_h264_accel::idct8x8_add` and `avg_2d`, each with a scalar twin;
  `rusty_h264_common::predict::reconstruct_8x8_into`,
  `rusty_h264_common::inter::avg_block_into` and
  `rusty_h264_common::nal::find_start_code`.

### Fixed

- `bench/pgo.sh` built its PGO binaries without the workspace's target CPU,
  frame-pointer and Control Flow Guard flags, so its earlier 3–5% figure compared
  two different builds. A correctly flagged PGO build of this release executes a
  further 5.1% fewer instructions (`bench/ir_step_pgo.sh`); the published crates
  are not built with PGO.
- Shell scripts are checked out with LF line endings on Windows (`.gitattributes`),
  so `bash bench/*.sh` works from a Windows checkout.

## [0.17.1] - 2026-11-09

An encoder speed release. **Every change is byte-identical**: each of the 45
changes below was gated on nine encodes (fast, balanced and quality presets,
CABAC and CAVLC, B-frames on and off, all-intra, CIF and 720p) producing the
same bytes as before, and each was measured by an exact instruction count
(callgrind) rather than a clock. No public API was removed or changed.

**The encoder executes 31–43% fewer instructions at CIF and 48–59% fewer at 720p,
and runs 1.37–1.63× faster, on every preset:**

| `encode --qp 26` | instructions, 0.17.0 | this release | change | CPU time |
|---|---:|---:|---:|---:|
| foreman CIF x30, `Fast` (the CLI default) | 1,364,048,927 | 780,856,525 | **−42.75%** | **1.63× faster** |
| foreman CIF x30, `Balanced` (the `Preset` default) | 2,573,724,283 | 1,785,491,533 | **−30.63%** | **1.37× faster** |
| foreman CIF x30, `Quality` | 5,835,366,013 | 3,992,943,047 | **−31.57%** | **1.41× faster** |
| FourPeople 720p x20, `Fast` | 5,058,945,802 | 2,077,420,435 | **−58.94%** | |
| FourPeople 720p x20, `Quality` | 6,919,016,470 | 3,594,289,756 | **−48.05%** | |

<sub>Instructions: callgrind, single thread, exact. CPU time: one pinned core,
0.17.0 and this release alternated in ABBA pairs (15 `Fast`, 11 `Balanced`, 9
`Quality`), same output in every pair; the new encoder was faster in every pair
(ranges 1.51–1.75×, 1.31–1.47×, 1.37–1.45×).</sub>

### Performance

- **CABAC engine.** The interval coder is byte-wise (x264's low/queue form):
  renormalisation is one table-driven shift instead of a bit loop, the slow path
  writes four bytes at a time and settles carries in the bytes already written.
  Each context is one packed byte indexing two 256-row tables, so a bin needs no
  bounds check and no saved registers.
- **Residual coding.** CABAC and CAVLC residual blocks build their nonzero map
  once with packed compares; counts, last positions, level walks and zero runs
  come from its bits.
- **SATD / SAD / SSD kernels.** A SIMD single-block 4x4 SATD (was scalar); band
  SATD carries one accumulator and replaces the last butterfly stage with the
  exact `|a+b| + |a-b| = 2·max(|a|,|b|)` identity; an 8x8 SAD arm, a fused
  `pavgb`+`psadbw` quarter-pel SAD, exact SSD kernels, and every hand-rolled twin
  of these (frame probes, mb-tree intra cost, RD distortion) now on the kernels.
- **Motion search.** The `me_wide` rescue grid computes a whole row of candidate
  SATDs per kernel call; mv costs come from one bounds-free table; interior
  candidates of every partition shape price through the SAD kernels.
- **B-frames.** Spatial direct does one motion compensation per 8x8 quadrant —
  one per macroblock when its motion is uniform — instead of per 4x4, and is no
  longer predicted twice per direct macroblock; the implicit bi-average is `pavgb`.
- **Motion compensation.** Interior sub-pel luma and chroma read the reference in
  place; edge blocks are built row-wise with constant-width copies.
- **Frame analysis.** The global-motion probes abandon a losing shift as soon as
  it is beaten; macroblock variance comes from an SSE2/NEON kernel; environment
  knobs are read once per process.
- **Memory traffic.** Reconstruction and half-pel planes are recycled from
  retired pictures (released when an encode finishes) instead of zero-filled per
  frame; the RD snapshot is fixed arrays instead of eleven growable vectors.

### Added

- `rusty_h264-accel`: `ssd_16x16`, `ssd_8x8`, `ssd_scalar`, `sad_8x8`, `sad_avg`,
  `sad_avg_scalar`, `SatdGrid`, `sum_sq_16x16`, `sum_sq_16x16_scalar` — each with
  an x86 SIMD arm, a NEON twin and a scalar oracle; `satd_4x4` now dispatches to
  SIMD.
- `rusty_h264-common`: `inter::build_hpel_planes_reusing`.

Per-change numbers and the refuted attempts: section 7 of
[docs/plans/ir-veins-encoder-2026-11-08.md](docs/plans/ir-veins-encoder-2026-11-08.md).

## [0.17.0] - 2026-10-28

### Security

Security-relevant changes are called out under this heading in every release, so
a consumer deciding whether an upgrade is urgent does not have to read a diff.

- **The decoder carries no production panic path.** All 47 `.unwrap()`/`.expect()`
  sites in `rusty_h264-decoder` were removed. None was on the bitstream parse
  path -- they were lock poisoning, worker channels and internal invariants --
  but a decoder eating attacker-controlled bytes should have no unwind primitive
  at all. Adds `DecodeError::Internal` (a **breaking** addition to a public
  enum). `clippy::unwrap_used` is now denied on every crate that reads untrusted
  input, so this cannot regress.
- **Release builds enable `overflow-checks`.** A silent wraparound on an offset
  derived from a hostile bitstream is now an abort rather than a wrong read.
- **Windows binaries enable Control Flow Guard.** The shipped PE goes
  `DllCharacteristics` 0x8160 -> 0xc160: ASLR, high-entropy ASLR, DEP and CFG.
- **Two `unwrap()`s removed from `rusty_h264-common`'s deblock path**, found by
  the new lint policy.
- **`rust-version` corrected from 1.80 to 1.85.** The declared MSRV was wrong --
  the code uses `Option::is_none_or` (1.82+), so consumers on 1.80/1.81 hit a
  compile error instead of cargo's clear "requires rustc 1.85" message.
- **First full hardening audit** (41 gates x 8 units): `SECURITY.md`,
  `docs/threat-model.md`, `deny.toml`, `Cargo.lock` now tracked, an SBOM, a
  coverage-guided fuzz suite, and a per-crate status table in every README.

### Fixed

- **P pictures with the loop filter off no longer lose their bottom macroblock
  row** ([#15](https://github.com/remade-with-rust/rusty_h264/issues/15)). A
  slice ending in a run of P_Skip macroblocks leaves the run pending as a
  deferred span, and only `deblock` flushed it; with
  `disable_deblocking_filter_idc == 1` (which x264 also writes on its own at low
  QP) the span was never reconstructed, leaving zero samples that later P
  pictures copied forward. Finalization now flushes deferred work when the
  filter is off. Gated by `tests/nodeblock_skip_tail.rs` against ffmpeg.

## [0.16.0] - 2026-09-06

A decoder size-and-speed release, and one API addition. Every change is
byte-identical: the 68-stream ffmpeg identity gate passes on each commit, and
each cut was measured in emitted assembly rather than on a clock.

**The decode binary went 289,433 -> 276,786 instructions (-4.4%).** Most of that
is code the decoder never executed and never could.

### Fixed — the decoder shipped code it could not run

- **A build-time knob read through a struct FIELD stops being a constant.**
  `kind_loads()` is `false` under `cfg(not(knobs))`, but the value was cached in
  a field and the field tested, so the arm it guards stayed live and kept
  `derive_mb_kind` -- 1,543 instructions of gathering the decoder never runs --
  linked in. The knob functions are now read at the use site. Same for
  `rowdb_on`, `rowhook_eager`, `no_runmv`, `no_bskipfast`.
- **`filter_frame_rows` decided "are the strengths precomputed?" at runtime**,
  so its blind derivation subtree stayed linked even though the decoder always
  precomputes. Split on a const: `deblock::filter_frame_rows_pre`. That removed
  `derive_mb_kind_into`, `gather_tile`, `derive_mb_general`, `derive_mb_bs`,
  `bs1_tile`, `scan_uniform_flat`, `pack_frame_into`, `precompute_bs_frame` and
  `derive_mb_packed` from the decode binary entirely -- 21 symbols in all.
- **Debug and measurement knobs were still reading the environment at runtime.**
  `RH264_DUMP_MB` cost an `env::var` plus a String allocation per slice and kept
  its `eprintln!` machinery compiled in: `FrameDecoder::deblock` carried four
  `Stderr::write_fmt`, four `panic_fmt` and thirteen alloc/free calls for a dump
  nobody enables (813 -> 124 instructions). `RH_CABAC_TRACE` did the same per
  slice inside the hottest function in the decoder. Ten knobs are now routed at
  build time -- all still reachable with `--features knobs`.
- The last three `panic_bounds_check` sites on the decoder hot path are folded
  (`inter_finish`, `decode_chroma`). **The hot path now emits none.**

### Changed — deblock and B-reconstruction

- Seven hand-rolled `(a + b + 1) >> 1` byte loops in the B path now go through
  the `pixel_avg` kernel, which computes exactly that with `pavgb` and already
  took both source strides. Only the STRIDED-destination sites: the contiguous
  ones already emit `vpavgb` and are left alone.
  `bz_flush_slow` 2,663 -> 1,360, `decode_b_skip` 1,848 -> 1,295.
- Deblock kernels: the redundant `tcv > 0` mask dropped from the chroma lt4
  filters (`clip3v` already zeroes those lanes); chroma eq4 shares `(p1+q1+2)`
  between its outputs; the twin beta compares fold to one `max`; the horizontal
  chroma filters write only the two columns they modify, and `luma_h` lt4 only
  the four it modifies.
- `|d| >= 4` without the `abs` on every motion-difference predicate:
  `(d + 3) as unsigned >= 7` is the same test. `derive_mb_records` 957 -> 917.
- `idct4x4_deq_add`'s fallback hands the inverse transform to `idct4x4_add`
  instead of going fully scalar, so **aarch64 and pre-SSE4.1 x86-64 reach the
  NEON/SSE2 kernel again** on every 4x4 residual block. ARM's scalar share of
  kernel-dispatcher calls drops 14.96% -> 3.87%.

### Added

- `deblock::filter_frame_rows_pre`, `deblock::intra_mb_bs`,
  `inter::avg_row_into`.
- A `census` cargo feature: per-twin call counts (kernel vs scalar) for every
  dispatcher, printed by `decode_bench`. Over five clips it counts 315,346,106
  dispatcher calls at **100.00% kernel, 0 scalar** on x86-64.
- `bench/deblock_instr_census.sh`, `bench/decb_instr_census.sh`,
  `bench/rowhook_instr_census.sh` -- deterministic per-symbol instruction counts
  from emitted assembly, valid on a loaded box.

### Benchmark

Rerun 2026-09-06 on a LOADED box: CAVLC 1.660x, Main 1.628x, High 1.766x vs
ffmpeg (7/7 pairs each). **No resolved change against 0.15.0** -- both arms are
2-11% slower in absolute CPU than that run, so the machine was busier rather
than the code slower, and the ratio deltas sit inside this box's drift. That is
the expected result: this release is dominated by dead-code removal, which cuts
footprint rather than work the decoder was executing.

## [0.15.0] - 2026-09-05

A decoder speed release. Every change is byte-identical: the 68-stream
ffmpeg identity gate and the x264 corpus hash gate pass on every commit, and
each round landed behind a pinned CPU-time ABBA clock. No public signature
moved except the removals listed below.

### Changed — decoder speed (`rusty_h264-decoder`, `rusty_h264-common`, `rusty_h264-accel`)

- **Entropy decode.** The CAVLC residual decoder was reshaped (ten instruction
  cuts), the CABAC engine is register-resident, the CABAC residual parser is
  one call per macroblock over a significance bitmask with bypass-coded signs,
  and the significance map walks a reversed bitmask with `tzcnt`/`blsr`. The
  CAVLC syntax layer parses straight into the pooled per-macroblock job with
  an N-generic residual output (`cavlc::decode_residual_block_into`). Clocked
  per round on the dense CABAC stream: +5% CAVLC, +10-11% CABAC bins.
- **SIMD reachability.** A post-LTO census of the whole decode binary found
  ten functions still running scalar behind a kernel that existed: the 4×4
  IDCT+add, 4-wide and 2-wide motion compensation, intra 4×4 prediction, the
  chroma MC rounding, and two kernels with no caller. All are now reached
  (`accel::idct4x4_add`, `w4_via_w8` composition, `mc_chroma_w4` for the
  2-wide case, an intra 4×4 rewrite on an edge run). The batched multi-block
  IDCT that the first fix introduced measured as a loss (its gather/scatter
  was scalar) and was replaced by the per-block kernel.
- **Kernel round.** Ten instruction cuts inside the kernels themselves:
  `pmulhrsw` rounding in luma and chroma MC, `pmaddubsw` chroma MC with row
  reuse, `pabsw`/`pblendvb` in the deblock filter, register-resident
  vertical-edge filtering through an in-register 8×8 transpose, and the
  in-register 4×4 IDCT transpose.
- **Routing round.** Ten reroutes of content gates, priced with a scatter cost
  model (`37 + 6·L + 9·nnz` vs a flat ~60 for the dense AVX2 dequant): the
  `nnz <= 6` sparse-dequant gate had routed the wrong way, so every coded
  block now takes the dense dequant; I16 and chroma reconstruction take coded
  masks from the parse side; intra 4×4 availability is a z-order table; the
  intra boundary-strength table is a constant. Clock vs the entropy rounds:
  crowd CABAC +7.4% (13/13, z=3.61), all-intra +2.4%, shields CAVLC +6.9%.
- **Dense-over-scatter round.** A fused scan-order dequant + IDCT + add kernel
  (`accel::idct4x4_deq_add`) on every 4×4 route, driven by a precomputed
  `transform::DequantQp` (flat and weighted) and `predict::reconstruct_4x4_scan_into`;
  a fused I16 luma DC path (`accel::luma_dc_from_scan`); prebuilt 8×8 dequant
  constants (`Dequant8Qp`, `DQ8_FLAT`); the nnz raster as lane shuffles
  (`nnz_raster_from_z`). The 42-instruction `dequantize` pass and the
  scan/scatter helpers have no caller left on the decode path (they stay
  exported). Clock on top of the routing round: crowd +1.8% (11/13), all-intra
  +1.1%.
- The decoder's static text shrank from 174,748 to 169,427 instructions
  across the last two rounds (post-LTO census of the decode binary).

### Added

- **`knobs` cargo feature** on `rusty_h264-accel`, `rusty_h264-common` and
  `rusty_h264-decoder`. The `RUSTY_H264_*` environment A/B knobs (scalar
  arms, dequant routing, MC composition, deblock kernels) are read at run time
  only with it on; a default build compiles them as constants, so the
  shipping binary carries no `knob()` lookups on the hot path. `profile`
  implies `knobs`. Byte-identical either way.
- `transform::DequantQp` / `DQ_FLAT` / `Dequant8Qp` / `DQ8_FLAT`,
  `transform::inverse_quant_luma_dc_scan`, `predict::reconstruct_4x4_scan_into`,
  `predict::add_residual_4x4_into`, `cavlc::decode_residual_block_into`;
  in the accel crate `idct4x4_add`, `flat_add_4x4`, `idct4x4_deq_add`,
  `luma_dc_from_scan`, `nnz_raster_from_z`, each with a scalar oracle test
  (x86-64 SSE2/SSE4.1/AVX2 and aarch64 NEON where the shape has a twin).

### Removed

- `cavlc::VlcTables`, `cavlc::vlc_tables` and `cavlc::decode_residual_block_with`
  (the table-driven residual reader). `cavlc::decode_residual_block` is
  unchanged and is the supported entry point.

## [0.14.0] - 2026-09-03

### Changed — the legacy knob is the constructor

This is why 0.14.0 and not 0.13.1: no public signature moved, but a stream
coded with `RUSTY_H264_LEGACY_CAVLC` set changes, so consumers opt in.

- `RUSTY_H264_LEGACY_CAVLC` now makes `EncoderConfig::new` return
  `EncoderConfig::baseline` — the chip configuration, byte-identical (pinned by
  `tests/legacy_knob.rs`, its own binary because a knob is read once per
  process). It used to flip only `profile`, `cabac` and `transform_8x8` on top
  of the current defaults, which was neither the 0.2.x stream its doc promised
  (every other default had moved since) nor the chip's; a caller that wants a
  Baseline-compatible stream without touching a field now gets exactly the one
  `rff -profile baseline -preset fast` and `rusty_esp_video` produce.

### Added — gates the chip plan named

- `examples/conf_planes.rs` (encoder): on the conformance clips, `encode_all`,
  per-frame `encode_planes` over borrowed views and `encode_into` into a caller
  buffer produce the same bytes, on `baseline()` and on the default
  configuration, and ffmpeg's reconstruction of that stream is pixel-identical
  to ours — the borrowed-frame gate as the plan wrote it, on real content.
- The half-pel plane cache is never built under `Preset::Fast` (a unit test,
  not a comment): `baseline()` codes P-frames with every reference's cache
  empty; `Preset::Balanced` fills it.

## [0.13.0] - 2026-09-02

### Added — the chip API (what `rusty_esp_video` needs on an ESP32)

- **`YuvPlanes<'a>`**, a borrowed planar 4:2:0 frame with row strides, and
  **`Encoder::encode_planes`**: the camera's DMA buffer feeds the coder without
  the 115 KB-per-QVGA-frame copy into three `Vec`s. A tight view (stride ==
  width) is read in place; a padded one is gathered once into an encoder-owned
  scratch frame that is reused. `YuvFrame::as_planes` gives the same view of an
  owned frame, so `encode(&frame)` and `encode_planes(&frame.as_planes())` are
  the same path — gated byte-identical in `tests/chip_api.rs` on the chip and
  the default (lookahead) configurations, tight and padded. The lookahead queue,
  the scene-cut detector's previous frame and the AQ grain probe still keep
  owned copies when those features are on; with `baseline()` none is.
- **`Encoder::encode_into`** / **`flush_into`**: the access unit goes into a
  caller-owned buffer (the packetizer's) and the call returns its length;
  `EncodeError::BufferTooSmall { needed }` when it does not fit — `needed` is
  exact, the encoder is still in step (the picture is lost, the next call
  works). On a configuration that neither buffers nor looks at frame pairs
  (`baseline()`) the NAL bytes are written **in place**: no access-unit `Vec`,
  no second copy, the SPS/PPS NALs built once, the slice bit-writer's buffer
  allocated once and reused. Buffering configurations take the `Vec` path and
  copy.
- **`Encoder::request_keyframe`**: the next picture is an IDR now, not at the
  GOP boundary. Rate control, the frame counter and the scene-cut history
  survive (a fresh encoder was the only way before). With a lookahead active
  the buffered pictures are coded first and the IDR lands on the frame
  submitted with the request.
- **`EncoderConfig::baseline(width, height)`**: the chip configuration as one
  constructor — Constrained Baseline, CAVLC, no 8×8 transform, no B-frames, one
  reference, `Preset::Fast`, no lookahead, no scene cut, no mb-tree (with no
  future frames its window is one frame and every offset is zero, yet the
  streaming path copied each frame into the lookahead queue; off, the bytes
  are the same and the copy is gone — pinned by a test). It is what
  `rusty_esp_video` sets by hand today and what `rff -profile baseline -preset
  fast` selects, so host and device produce the same bytes. The
  `RUSTY_H264_LEGACY_CAVLC` knob is unchanged: it restores the 0.2.x
  *defaults* (three references, lookahead, scene cuts) for bisection and stays
  a host-only convenience.
- **`EncoderConfig::memory_estimate() -> MemoryEstimate`**: bytes per
  reference frame, per-picture coder arrays, the half-pel cache (only when the
  search is not `Fast`) and per-call scratch, as a function of width and
  height, so a firmware can pick a size before it is flashed.
  The dev-only `rusty_h264-memprobe` crate holds the formula to ±25% of what
  a counting allocator measures on the host (x86-64, 2026-09-02: QVGA
  `baseline()` 683 KB measured vs 641 KB modelled; QVGA `Preset::Balanced`
  1062 KB vs 1089 KB; 100×60 69 KB vs 74 KB).

### Added — the decoder without `std`

`rusty_h264-decoder` gains the same `std` / `libm` ladder as the encoder:
without `std` it is the serial decoder, `no_std` + `alloc`, one thread, every
`RS_H264_*` knob at its default. Frame-level multithreading
(`decode_stream_threaded*`, the EDC worker) and the debug dumps sit behind
`std`; the cross-thread progress machinery (`RwLock`/`Mutex`/`Condvar` around
the padded reference planes) becomes single-thread cells there, and the
parameter-set maps are `BTreeMap`s on both sides. The facade carries the
decoder on every arm now (`Decoder` is no longer `std`-gated), so an ESP32-P4
can decode a peer's stream for a conformance check or a display, and the CI
`no_std` job checks it on both riscv32 targets.

### Changed — `libm` means every float, not just `sqrt`

With `std` and `libm` both on, only `sqrt` had been routed to the pure-Rust
`libm`; every other call (`log2`, `powf`, `round`, …) resolved to the inherent
method and read the platform libm, so the "host and chip make the same
float-derived decisions" promise held for `sqrt` alone. The coding-path call
sites now go through free functions in `rusty_h264_common::fmath` that route
to `libm` whenever the feature is on. Without the feature they call the
inherent methods as before (byte-identical). The encoder's signal-vector
golden (`signal_probes_golden`) now runs on the `libm` arm too, pinned to the
same values as the platform arm: on this host the pure-Rust `libm` reproduces
the platform libm bit for bit, and CI's three hosts must keep agreeing.

### Added — `no_std` + `alloc` for `rusty_h264-common` and `rusty_h264-encoder`

The encoder now builds for bare-metal targets (checked on
`riscv32imac-unknown-none-elf`, the ESP32-C6 class, and `thumbv7em-none-eabihf`
in CI). The ladder is the `rusty_zstd` / `rusty_flac` one:

- `std` (default) — parallel GOP encoding (`encode_all`, `RUSTY_THREADS`), the
  `RS_H264_*` / `RFF_*` environment knobs, the stderr censuses and CSV/file
  harvest sinks, the stage profiler, per-thread recycled scratch.
- without `std` — `no_std` + `alloc`. A knob reads as unset (the shipped
  default), a print is a no-op, `encode_all` runs the GOPs in order, and the
  per-frame scratch is allocated per frame instead of recycled. **`libm` is
  required** without `std`: `f64::sqrt`, `powf`, `log2`, `exp2`, `floor`,
  `round` and friends are `std`-only inherent methods, and
  `rusty_h264_common::fmath::{F64Ext, F32Ext}` supplies them from the
  pure-Rust `libm` crate. With `std`, enabling `libm` too makes float-derived
  decisions bit-identical between a host and a chip (the platform libm is not
  guaranteed to agree with itself across machines).

New (optional / target-gated) dependencies on `rusty_h264-common`: `libm`
(feature `libm`), `once_cell` with only `race` + `alloc` (a `Sync` once-cell
for the lazily built tables and cached knobs without `std`), and
`portable-atomic` **only on targets without native 64-bit atomics** (the
diagnostic counters are `AtomicU64`). Public surface: `VlcTables::build()`;
`cavlc::vlc_tables()` and `decode_residual_block()` are now `std`-only
(without `std`, build the tables and use `decode_residual_block_with`).
`prof` and `prometheus-telemetry` imply `std`. The decoder is unchanged and
still `std`-only: on the facade it is an optional dependency behind `std`, so
`rusty_h264` itself builds `no_std` (`--no-default-features --features libm`)
with the encoder and without `Decoder`; the facade forwards `std` (default)
and `libm`.

### Changed — `--no-default-features` no longer implies `std`

`default` on the codec crates and the facade is now `["std", "global-alloc",
"asm"]`. The pure-scalar arm is spelled `--no-default-features --features std`
(CI's `pure` job does); a plain `--no-default-features` is the `no_std`
configuration and needs `libm`. `signals::signal_probes_golden` is checked
only without `libm`: its golden hash was taken against the platform libm and
`libm` differs in the last bits by design.

### Changed — dense-over-scatter round: fused scan-order dequant+IDCT+add kernel on every 4x4 route, fused I16 DC, prebuilt 8x8 dequant constants, nnz raster shuffles (byte-identical)

The per-block un-scan and `dequantize` passes are gone (0 callers): `reconstruct_4x4_scan_into` /
`accel::idct4x4_deq_add` un-scans in registers and dequantises from per-qp constants inside the IDCT
kernel. New skill `codec-dense-over-scatter`. See docs/big-oppy-decoder.md "Dense-over-scatter round".

### Changed — routing round: env knobs routed at build time (`knobs` feature), stats taps out of release, coded-mask routes, all-dense dequant with the AVX2 twin (byte-identical)

Ten deterministic reroutes of the decoder's content gates, each priced from the asm census against
the measured populations; the sparse-dequant gate was found to route the wrong way on inter content.
See docs/big-oppy-decoder.md "Routing round".

### Changed — kernel round: per-block SIMD IDCT+add (replaces the batched form, which measured as a loss), pmaddubsw chroma MC, register-resident deblock edges (byte-identical)

New accel `idct4x4_add` / `flat_add_4x4` (i32-exact, SSE2 + NEON) behind `reconstruct_4x4_into`;
MC rounding via `pmulhrsw`, multiply taps; chroma bilinear on `pmaddubsw` with row reuse; deblock
`pabsw`/`pblendvb`, in-register `tc_lanes` and register-resident luma vertical-edge transposes.
See docs/big-oppy-decoder.md "Kernel round".

### Changed — SIMD reachability fixes: batched 4x4 IDCT, 4-wide/2-wide MC on kernels, intra4x4 rewrite (byte-identical)

Every 4x4 inverse transform in the decoder runs through the batched SIMD `inverse_dct_blocks`
(inter luma+chroma, I16, I4x4, chroma intra); 4-wide luma and 2-wide chroma MC compose the
8-/4-wide accel kernels instead of scalar loops; `intra4x4_pred` is one filtered edge run with
fixed picks; weighted prediction is one const-width vector loop; the deblock MB-kind census
counters are repaired. Output byte-identical. See docs/big-oppy-decoder.md "SIMD census follow-through".

### Changed — CAVLC syntax layer: parse into the pooled job, N-generic residual output (byte-identical)

The CAVLC inter arm decodes straight into the pooled `PInterJob` / scratch planes (zeroing
only coded blocks), chroma DC decodes into its 4-word slot (`decode_residual_block_into::<MAX, N>`),
the intra 8x8 arm builds an nnz raster, `read_ref_idx` is inline. Reversed CABAC significance
bitmask (tzcnt+blsr level walk). Ten changes, output byte-identical; exp-Golomb reader inlining
tried and REVERTED (hot-loop growth lost on the clock). See docs/big-oppy-decoder.md "round 6".

### Changed — CABAC residual parser: one call per macroblock, significance bitmask (byte-identical)

The CABAC residual is parsed per MACROBLOCK on one engine view (`parse_mb_residual_cabac`)
with the block body inlined; significant positions are a bitmask; the sign bypass
skips its refill test; B and intra arms zero coefficient planes per coded block.
Ten changes, output byte-identical. See docs/big-oppy-decoder.md "round 4".

### Changed — CABAC macroblock glue: pooled in-place PInterJob, view-based syntax parsers (byte-identical)

Deferred P inter jobs are pooled boxes built in place (no per-macroblock
malloc/free or 2.8 KB copy; only the coded blocks are zeroed); every remaining
CABAC syntax parser decodes on an engine view. Ten changes, output byte-identical.
See docs/big-oppy-decoder.md "entropy decode -- CABAC, round 3".

### Changed — CABAC entropy decode: register-resident engine, const-generic residual parser (byte-identical)

`rusty_h264_decoder::cabac` gains a by-value `Engine` (`Cabac::view()` / `commit()`),
the VLC-style `FUSED` table is 256-stride, contexts live in a 512-entry array, the
bypass bin is branchless, and the bring-up symbol trace moves behind the new
`cabac-trace` feature (off by default). `parse_residual_cabac` is const-generic
over block category and length. Ten instruction cuts, output byte-identical
(68/68 corpus vs ffmpeg). See docs/big-oppy-decoder.md "entropy decode -- CABAC".

### Changed — CAVLC residual decoder reshaped (byte-identical)

`decode_residual_block_with` / `VlcTables` / `vlc_tables()` are replaced by
`rusty_h264_common::cavlc::decode_residual_block_into::<MAX>(r, nc, &mut [i32; 16])`
(MAX = 16 / 15 / 4) writing into a caller-supplied zeroed block, with the VLC
tables built at compile time into `static`s and a by-value `BitReader::Cursor`
(`cursor()` / `commit()`) for register-resident symbol decoding. Ten
instruction-reducing changes landed as one batch; output is byte-identical
(68/68 corpus vs ffmpeg). `decode_residual_block(r, max_coeff, nc)` is kept as
the convenience form. See docs/big-oppy-decoder.md "entropy decode".

## [0.12.0] - 2026-08-27

### Changed — `asm` (portable SIMD) is now a DEFAULT feature on the codec crates

`rusty_h264-common`, `rusty_h264-encoder` and `rusty_h264-decoder` now enable
`asm` by default, matching the facade and CLI. A plain per-crate build, test
or bench measures the shipping SIMD arm; the pure-scalar arm is explicit:
`--no-default-features` (re-add `global-alloc` as needed). Downstream crates
that depended with `default-features = false` are unaffected. The workspace
manifest now declares the codec crates `default-features = false` in
`[workspace.dependencies]` — required, because Cargo ignores a member's
`default-features = false` on `workspace = true` dependencies.

### Added

- `rusty_h264_common::arms`: `simd_arms()` names the compiled+detected kernel
  arm at runtime; `active_knobs()` lists every live `RS_H264_*`/`RFF_*`
  measurement knob with its effect class. The CLI, the bench harness and
  `decode_bench` print them, so every log records which codec actually ran
  (a scalar build and an accel build are byte-identical — only this line
  tells them apart).
- SSE2 twins for the boundary-strength helpers `mb_uniform` and
  `bs_motion_masks`: on x86-64 the packed-bS fast arm no longer silently
  falls back to the scalar walk when AVX2 is absent (masked-AVX2 VMs,
  pre-Haswell CPUs). Gated by 50k-round AVX2==SSE2 differentials.
- CI: an arm64 job that EXECUTES the NEON differential suites on real
  hardware (previously aarch64 was compile-checked only).

### Fixed

- **Scalar (non-`asm`) builds decoded packed-bS-routed streams with chroma
  deblocking silently OFF** (bug present in 0.11.0; accel builds — including
  the CLI — were never affected). The scalar chroma loops in
  `filter_frame_rows` lacked the `pre_bs` branch the luma loops carry and
  read never-populated zero-init strength arrays. The scalar arm is now
  pixel-exact against ffmpeg on all presets and has its own standing
  conformance probe (`--no-default-features --example dectest`). This closes
  the long-filed "Main-profile chroma-deblock divergence" — the encoder was
  never at fault.
- `RS_H264_DOUBLE_RECON` (an ablation knob) triggered on the variable's mere
  presence, so `RS_H264_DOUBLE_RECON=0` doubled the reconstruction work.
  Now only `=1` enables it.
- The decoder crate carried an unused direct `rusty_h264-accel` dependency
  and cfg-emitting build script (all decoder kernel dispatch routes through
  `rusty_h264-common`); both removed.
- Facade/encoder doc examples and round-trip tests now call `flush()` — with
  the keyint-250 + mb-tree defaults, a single `encode()` legitimately buffers
  and returns no bytes until flushed.

### Changed — encoder: 20 byte-identical instruction wins

Across the five x264-parity areas (bframes / keyint / weightp / trellis /
b-pyramid), all output-identical: RDOQ float-divides 8→0 (qstep table + rate
LUT), `encode_all_bframes` integer divides removed, B-frame detector
preparation halved with a rolling lazy cursor, weighted-prediction estimator
6→1 passes over the current plane, mb-tree anchor-window deep clones replaced
by borrowed refs, flash-veto mean memoization, refine-centre SAD skip, and
scratch pooling in the reference-B tail.

## [0.11.0] - 2026-08-22

The **bounds-check** release. Every `panic_bounds_check` the decoder and the
shared kernels emit in their own code is gone -- 765 sites to **zero** -- and the
decode path got measurably faster doing it. Decode output is byte-identical to
ffmpeg on all 68 corpus streams at every step.

### Changed -- decode speed, from removing bounds checks

Against the previous tag, pinned CPU time, ABBA-alternated, both arms verified
byte-identical, cores-busy 0.91-0.99:

| stream                | ratio  | pairs | z     |
| --------------------- | ------ | ----- | ----- |
| all-intra CAVLC 720p   | 0.897x | 13/13 | -3.61 |
| crowd_run 1080p CAVLC  | 0.917x | 11/11 | -3.32 |
| crowd_run 1080p High   | 0.957x | 11/11 | -3.32 |
| crowd_run 1080p Main   | 0.962x | 11/11 | -3.32 |

46 of 46 paired wins. Against ffmpeg on the x264 720p corpus (9 pairs, 9/9,
z=3.00) the standing gap moves **2.10 / 1.99 / 1.91 -> 1.81 / 1.84 / 1.84** for
CAVLC / Main / High. All three now sit below the historical cross-run band
floor, which is what separates this from box state; ffmpeg's own absolute
numbers rose in the same run, so only the RATIO is comparable across sessions.

The tier ordering inverted: CAVLC was the worst tier and is now the best, which
is where the work landed (`Vlc::read`, `BitReader::read_bit`,
`decode_residual_block_with`, `reconstruct_4x4_*`). The remaining gap is now
uniform across tool tiers.

### Changed -- `rusty_alloc` 1.0.0 — `rusty_alloc` 1.0.0

The process-wide allocator dependency (`rusty_alloc-api`, installed by
`rusty_h264-common`'s default `global-alloc` feature) moves **0.3.2 -> 1.0.1**.
The safe surface we use is unchanged — `rusty_alloc_api::RustyAlloc` still
installs as the `#[global_allocator]` with no code change on our side. Verified:
workspace builds clean, all 22 test binaries pass, and a CLI encode/decode
round-trip decodes **byte-identically** in ffmpeg.

### Added -- `sim_sxs`, a headful side-by-side viewer

`cargo run -p rusty_h264-decoder --features asm --example sim_sxs -- main|high`
opens one window with our decode, ffmpeg's decode of the same stream, and a
third panel showing the pixel difference; `nowin` runs it headless and exits
non-zero on any mismatch. Reports PIXEL-IDENTICAL on 1260 frames of 720p50 at
both Main and High. `minifb` is a **dev-dependency**, so the published crate and
every consumer build are unaffected.

### Fixed -- two profiling harnesses that returned empty tables

`bench/route_shares.py` and `bench/glue_shares.py` both grepped STDOUT for a
`prof `-prefixed row format the binary has not emitted for some time (the
profiler writes to STDERR), and `glue_shares` additionally parsed a throughput
header that no longer exists, so every `calls/MB` read zero. Neither errored --
they produced EMPTY tables, which is the expensive shape of a stale instrument.
Both now parse the shipped format and take macroblock counts from the exact
`px=` counter. Added `bench/entropy_shares.py`, the entropy-side twin.

## [0.10.0] - 2026-08-13

The **pure-Rust** release: the codec no longer contains or requires assembly,
and every SIMD kernel family now covers x86-64 **and** aarch64. Also carries a
run of H.264 conformance fixes found by a syntax-layer audit — most notably
multi-slice CABAC decode, which was broken for every slice after the first.

### Removed — the last assembly, and the `nasm` build dependency

The rip-ASM campaign is **complete**: `crates/rusty_h264-accel/vendor/` (the
final 6 `.asm` files), `build.rs`, the `cc` build-dependency and every
`extern "C"` declaration are gone. Building the codec no longer requires
`nasm`, or any assembler, on any platform. `LICENSE.openh264` stays at the
accel crate root — the algorithms and tables remain openh264-derived (BSD-2);
only the assembly is gone. The `asm` feature keeps its (now historical) name
and gates the pure-Rust SIMD kernels.

Measured: the pure-Rust decoder vs the last asm-linked build is **1.004x
(z=-0.26, 15 interleaved pairs)** — no measurable decode cost. Encoder output
is byte-identical across CABAC / CAVLC / B-frame configurations.

### Added — SIMD on both ISAs for every kernel family

- **NEON** twins for deblocking (lt4/eq4 x luma/chroma x V/H incl. transposes),
  SATD (hadamard bands, 16x16/16x8/8x16/8x8) and the transform/quant trio.
  aarch64 previously compiled the accel crate to an empty lib and ran fully
  scalar; it now has SIMD for MC, SAD, SATD, deblock and transform/quant.
- **SSE2** twins for the transform/quant trio and the 16x16/8x8 intra
  predictors (the families that were still assembly).
- Every kernel keeps its scalar twin as a permanent oracle, pinned by
  differential tests over full-range inputs. x86-64 paths are test-executed;
  the aarch64 paths are compile-verified (zero warnings) and their tests run on
  the first ARM build.
- `bench/pgo.sh` — reproducible profile-guided-optimization build. Measured
  **-3.1% (high) / -5.3% (CAVLC)** whole-decoder, zero code changes.

### Fixed — conformance

- **Multi-slice CABAC decode.** `slice_first_mb` was never set on the CABAC
  path (the CAVLC twin set it), and context-neighbour availability ignored
  slice membership — so every slice after the first desynced. x264
  `--slices 4` streams are now byte-identical to ffmpeg.
- **CABAC I_PCM.** `decode_ipcm` existed but all three CABAC entry points
  refused with `Unsupported`; the engine byte-realign (`pcm_start_byte` /
  `reinit_at`, spec §9.3.1.2) is now wired and gated against ffmpeg.
- **`qpprime_y_zero_transform_bypass_flag`** was parsed and discarded —
  lossless-bypass macroblocks decoded silently wrong. Now a targeted refusal
  at the `step_qp` chokepoint (all-PCM lossless streams still decode).
- **`direct_8x8_inference_flag`** is now 1, as the spec requires at
  level >= 3.0 (every 720p+ stream we emit was formally non-conformant), with
  the encoder's direct derivation switched to corner-colZero in lockstep.
- **`disable_deblocking_filter_idc == 2`** (no filtering across slice
  boundaries) is implemented rather than collapsed to "on".
- **Intra macroblocks in CABAC B slices** (the `m4 == 13` escape) can now be
  emitted — and fixing it exposed a latent bug where `B_Skip` committed motion
  but never reconstruction pixels, drifting the encoder's recon from the
  decoder's.
- CAVLC hardening: out-of-table `coded_block_pattern`, over-long
  `mb_skip_run` and unbounded `mvd` now error instead of silently
  zero-filling or overflowing.

## [0.9.1] - 2026-08-12

### Changed — `rusty_alloc` is default-on

[`rusty_alloc`](https://crates.io/crates/rusty_alloc-api) is now the default
process allocator for the codec:

- `rusty_h264-common` default features = `["global-alloc"]`
- `rusty_h264` (facade) default features = `["asm", "global-alloc"]`

Measured and shipped routes share one allocator. Downstream apps that install
their own `#[global_allocator]` should depend with `default-features = false`
(and re-enable `asm` / other features as needed).

Also includes the decoder glue / frame-MT work from the 0.9.0→0.9.1 window
(byte-identical; picture-thread owns parse+recon; EDC nest default-off).

## [0.9.0] - 2026-08-10

The **rip-ASM** release: ~13,600 lines of vendored NASM removed and replaced with
portable SIMD in safe Rust, plus the Great Gate encoder campaign. Gated throughout —
encoder conformance matrix **304/304** (19 tool configs × 4 QPs × 4 clips, both
reconstructions byte-identical to ffmpeg), decoder conformance **160/160** on x264
streams, full workspace suite green.

### ⚠️ Default encoder output has changed

Same config, different bitstream than 0.8.0. Nothing is broken by this — every
combination is conformant and gated — but a consumer diffing bytes across the upgrade
will see them move:

- **High profile + the 8×8 transform are default-ON**, matching x264's own default.
  Inter-8×8 is default-**OFF**: it owned the two worst BD-rate cells, so it ships as an
  opt-in rather than as part of the flip.
- **B-slice RDOQ is default-on** at 16 (−0.66% to −5.40% BD-SSIM, no losing clip, +1.6%
  CPU). P-slice RDOQ ships as a content dispatch, restricted to grain and screen content.
- **Content-adaptive veto gates** from the Great Gate campaign are live across the mode
  decision. Each is audited on the content it actually acts on; the sub-pel grain veto
  is worth −37.45% BD-SSIM on `grain_akiyo` and abstains cleanly elsewhere.

To pin the old behaviour, set `--transform-8x8 0` and `--profile main`.

### Added — 8×8 transform, end to end

- **CABAC 8×8**: `transform_size_8x8_flag` at both syntax positions plus the
  `ctxBlockCat`-5 residual, so the encoder now emits what the decoder could already read.
- **8×8 with B-frames**: the flag is gated at PLAN time rather than emit time. The
  earlier "8×8 + B emits an invalid slice" guard turned out to be a two-line
  flag-presence bug, not a missing feature.
- **Sub-8×8 partitions and the intra-vs-inter RD trial** are reachable: both sat behind
  the same `fast` flag, which also made the `balanced` preset unreachable in practice.

### Fixed — decoder correctness

- **CAVLC 8×8 residual decoded wrong.** The per-4×4 nnz was written as one aggregate
  value broadcast over all four cells, so any CAVLC stream carrying the 8×8 transform
  mis-predicted downstream coefficient counts. Now per-4×4. This affects real
  third-party streams, not just our own output.
- **Chroma boundary-strength deblock fix**, latent, surfaced by the slice-worker
  threading work.
- The parse/pixel skip bug is now **structurally unavailable** in `decode_p8x8`, with a
  mutation-proven guard rather than a comment.

### Changed — the vendored assembly is gone

The decoder is now **assembly-free**, and the encoder's remaining kernels are our own:

- **Phase 0** — 6,380 LOC of NASM deleted that nothing linked against.
- **Phase 1/2** — chroma and luma motion compensation rewritten as portable SIMD
  (SSE2 + AVX2 + **NEON**), retiring 4,490 more lines and lifting the x86-only gate.
  aarch64 now gets real SIMD instead of the scalar fallback.
- **Phase 3** — deblocking ported at parity (1.000×). A first attempt was byte-identical
  but 1.30–1.37× *slower* and was reverted; the cost turned out to be dispatch, not
  arithmetic.
- **Phase 5a** — SATD/SAD composed from our own Hadamard kernel, 2,734 LOC gone.

Every phase gated byte-identical. SSE2 is de-gated everywhere and `mb_copy.asm` is
dropped.

### Added — `global-alloc` (then defaulted in 0.9.1)

`rusty_h264-common` can install [`rusty_alloc`] as the process-wide allocator behind
the `global-alloc` feature. In 0.9.0 it shipped **opt-in** (library hazard:
`#[global_allocator]` is process-wide and Cargo features unify). **0.9.1 flips the
default on** for measured/shipped routes; escape hatch remains
`default-features = false` on the facade. The CLI and bench harness always ran on
`rusty_alloc`.

Also: an allocation audit by call frequency removed the two per-block offenders.

### Added — decoder threading

E2/E3 slice-worker threading, with a content-adaptive dispatch deciding when the seam is
worth taking (default-on). The previously unnamed decode residue is now named and
measurable: `dec-nal-split`, `dec-rbsp-unescape`, `dec-slice-alloc`, `dec-mb-loop`,
`dec-row-hook`.

### Tooling

- **`bench/ffmpeg_race.ps1`** — the decode-vs-ffmpeg race is now a committed script. The
  previous headline number had been produced ad-hoc with no script, so it could not be
  reproduced; four defects were then found in that harness (disk-bound output, a zeroed
  CPU-time read, ffmpeg running multi-threaded against our pinned single thread) and every
  one of them flattered us.
- The gate ledger, signal truth table and gate baseline are committed under `docs/`.

### Where this leaves us, honestly

All-intra BD-rate vs x264 `medium` improved this cycle (akiyo 12.1% → 9.6%, FourPeople
11.9% → 10.6%, harbour 13.9% → 13.4%). Against x264 `veryfast` at defaults we are still
**behind on 7 of 7 clips** — `balanced` narrows the gap to +8.6…+33% on natural content
from +85…+234%, but it is a narrowing, not a win. **Decode speed did not change in this
release**, and the performance table in the README is unchanged for that reason.

## [0.8.0] - 2026-08-05

*(Entry backfilled 2026-08-10 — 0.8.0 shipped without one.)*

The fusion campaign: a ~25–30% decode-runtime reduction across all x264 tool tiers, in
safe Rust, byte-identical to ffmpeg on every gate throughout.

### ⚠️ Breaking: `deblock::BlockInfo` gained `poc0` / `poc1`

The decoder now passes raw `ref_idx` grids plus small POC tables instead of pre-mapped
per-frame `Vec` shims. Empty maps preserve the old contract for encoder and test callers.

### Decoder — performance

- **Sampled scope profiler** (`RS_H264_PROF_SAMPLE`, golden-ratio-hashed 1-in-N with an
  exact prefix for rare stages) — the instrument whose own tax had blinded every prior
  per-macroblock measurement. Validated against ablation.
- **Per-frame materialization removed**: `GridPool`, a DPB plane pool, `pack_frame`
  recycling, and the deletion of the POC-map shims.
- **Stage-boundary fusion**: parsed-nnz threading, MC direct-to-pred, a DC-only residual
  fast path, sparse CABAC level decode, a dequant-scatter hybrid, reconstruct-into-plane.
- **Motion compensation**: quarter-pel `pixel_avg` on the `pavgb` kernel, the scratch
  borrow hoisted to region scope, `b_mc` full-width direct writes with in-place bi-pred
  blending.
- **Deblocking**: input side de-materialized, a two-list AVX2 set-matching kernel, and a
  fused rolling-window bS precompute → derive-at-decode → row-interleaved filtering,
  reaching x264's single-pass shape.
- **CABAC engine driven to its measured floor**: offset and bit-window fused into one
  `u64` with a single-shift renorm, and a fused LPS+transition entry table. The LPS closed
  form was refuted at domain level (the spec's own generative law mismatches 86/256
  entries) and the renorm-skip branch refuted by counter.
- **Entropy-decouple E1 seam** (default-on): defer-and-flush parse/recon loop fission.

New opt-out knobs, all defaulting to the shipped fast path: `RS_H264_ROWDB`,
`RS_H264_EDC`, `RS_H264_BS_PRE`, `RS_H264_NO_POOL`.

## [0.7.0] - 2026-08-02

### ⚠️ Breaking: `deblock::BlockInfo` gained a field

`BlockInfo` is a public struct with public fields, and it gained `pub kind: &'a [u8]`
(plus the packed-path additions). Code that constructs it literally must add `kind: &[]`
to opt out of the kind-aware fast path. Minor rather than patch for that reason, and
because the decoder's boundary-strength path is now **default-on** (below).

### Decoder — boundary-strength pipeline rebuilt, default-on

- **Packed per-macroblock bS records** (`MbPack`): nnz as a 16-bit mask, motion split
  into `mvx`/`mvy` planes, full two-list (B-slice) support. Built in ONE streaming pass
  per frame instead of ~3600 scattered 24-block gathers.
- **Two AVX2 kernels** in `rusty_h264-accel`: `bs_motion_masks_avx2` (the per-edge
  motion test as two 16-bit masks) and `mb_uniform_avx2` (uniform-motion broadcast
  compare). Both keep scalar twins as permanent oracles and as the non-AVX2 path.
- **Byte-identical** throughout: gated by a per-macroblock oracle comparing packed vs
  blind derivation on real streams, a 4000-case and a 6000-case `*_matches_scalar` test,
  and decoded-YUV `cmp` against ffmpeg on 9 x264 streams across three tool tiers.
- Default-on; `RS_H264_BS_PACKED=0` restores the previous path. Promoted on three
  independent interleaved runs (pinned, CPU time, ABBA) — **12/15 paired, z = 2.32** on
  the deciding run, with a null arm of 1.000 taken in the same session.

### Build — the workspace now targets `x86-64-v3` (AVX2)

`.cargo/config.toml` sets `-C target-cpu=x86-64-v3`. Without it the safe core emitted
**zero AVX2** (0 `ymm` vs 1,463 measured by counting instructions). This costs no
safety — it is a codegen flag, the core remains `#![forbid(unsafe_code)]` — but it does
impose an AVX2 hardware floor on builds made *from this workspace*. It is **not**
propagated to consumers of the published crates.

### Corrected: the published decode benchmark was wrong

Releases up to 0.6.0 quoted decode as "145 Mpx/s vs ffmpeg ~590 · 0.25×". Two defects:
the harness took a *differential* of two same-sized numbers (five runs of identical work
gave 202 / 391 / 176 / **negative** / 330 Mpx/s), and the benchmark's own arm decoded
each stream **twice** while reporting one pass's frame count, inflating the gap ~2×.
Both are fixed, and the standing figures are now paired measurements: **2.34× / 2.70× /
2.49×** behind ffmpeg's native `h264` at x264 `veryfast` / `medium` / `slower`, 9/9 with
z = 3.00. Full campaign log, including the refuted ideas, in `docs/WHYS-decoder-perf.md`.

## [0.6.0] - 2026-08-01

### ⚠️ The default encoder output changed (B-frames only)

Minor rather than patch, for the same reason 0.3.0 was: encoding with stock settings
produces a **different bitstream** than 0.5.x, with no change on your side. B-frame
macroblocks may now use **16x8 / 8x16 partitions** (`tune_b_split`, default ON). Set
`EncoderConfig::tune_b_split = false` for the old bytes. P-only and all-intra output is
unchanged.

`EncoderConfig` gained the public field `tune_b_split`, and `rusty_h264_decoder`
exports `split_access_units` — `Decoder::decode` takes ONE access unit, so a caller that
wants decode-order pictures, or wants to drop each picture instead of accumulating the
stream, now has a supported way to feed it.

> **Note on 0.4.x / 0.5.x:** those releases shipped without changelog entries. This entry
> covers only the work since 0.5.1; the gap is acknowledged rather than reconstructed.

### Fixed — decoder conformance

- **Spatial direct ignored `direct_8x8_inference_flag`.** It read the co-located block at
  its own 4x4 coordinates while the temporal path correctly mapped the 8x8 corner
  (spec 8.4.1.2.1 defines the co-located block once, for both direct modes). Invisible on
  every stream the gate had ever produced, because x264's default partition set has an
  8x8 minimum, so all four 4x4s of a co-located 8x8 carry identical motion. Turn on
  sub-8x8 P partitions (`--partitions all`) and they differ, and B direct mode
  reconstructed from the wrong vector. Found by benchmarking decode of x264
  `--preset slower` streams — a configuration no conformance arm had ever generated.
- The decoder conformance gate gained crossed `sub8` / `sub8pyr` arms: **120 -> 160
  configs**. Both were verified to go RED without the fix.

### Added — encoder: B 16x8 / 8x16 partitions, default ON

x264 spends 13.5% of its B macroblocks on these; we had none. Each half reuses the
existing 16x16 motion search for L0/L1 and prices Bi through a rect-shaped `bi_dist_rect`;
the 9 (p0,p1) pairings are compared against the 16x16 winner. 4-QP per-clip BD (SSIM):
akiyo -0.17%, FourPeople -0.80%, tempete -1.66%, mobile -3.36%, foreman -3.49%,
bus -4.56%, football -7.09%. **Every clip wins on both metrics with no sign flip**, so
there is nothing to dispatch on. Cost ~+17% encode wall on B-heavy content; dominant
(fewer bytes AND higher PSNR at matched QP) on the Fast preset too.

### Changed — decoder speed on real bitstreams

Three byte-identical bricks, all sibling-path parity gaps where the encoder had the fix
and the decoder did not:

- the vendored openh264 `PixelAvgWidthEq16/8/4` asm is now wired into the QUARTER-pel
  average (it was in the objects, never declared, never called) — 16x16 quarter-pel
  1432 -> 762 cycles/call;
- const-width re-stride of motion-compensated output, 4 sites — that stage fell 84%;
- const-width full-pel MC copy — total MC cycles -29%.

Measured against ffmpeg on x264 streams (1800 frames 720p, pinned CPU time, frame-count
parity, arms interleaved): CAVLC **6.12x -> ~4.8x**, CABAC **6.03x -> 5.67x**.

### Added — benchmarks and instruments

- `bench/decode_x264_speedtest.sh` — decode speed on x264-ENCODED streams. Every prior
  decode number was taken on our OWN encoder's bitstreams, which a new MC census showed
  are **100.0% full-pel** (our fast preset is integer-pel only) — so every decode
  benchmark ever run had skipped the entire interpolation path. The gap read 1.65-3.69x
  on our streams and 6.03-6.12x on x264's.
- `bench/x264_headtohead.ps1` — encoder rate/quality/speed Pareto vs x264.
- `bench/decode_speedtest.sh` rebuilt on CPU time, long streams and a frame-count parity
  check that VOIDS the comparison on mismatch. The old differential subtracted two
  numbers of the same size and returned 202, 391, 176, NEGATIVE and 330 Mpx/s for
  identical work.
- `examples/decode_bench.rs` — output-free in-process decode harness (the CLI's output
  path was 38% of what the old benchmark called "decode"), printing the frame count, the
  rep spread, the full stage table and the MC size x phase census.
- Decoder profiler fixes: `InterMc` was scoped on `mc_luma`/`mc_chroma` while the decoder
  calls the `_padded` twins, so motion compensation read **0.0 ms / 0 calls**;
  `DecSetup` and `Dequant` were declared in the `Stage` enum and scoped nowhere.
- `RFF_ABL_DEBLOCK` / `RFF_ABL_DBKERNEL` ablation knobs: deblocking is 31.1% of decode
  and only **5.6%** of that is the SIMD kernels — 25.5% is boundary-strength derivation.


## [0.3.0] - 2026-07-29

### ⚠️ The default encoder output changed

This is why the minor version moves rather than the patch. Encoding with stock
settings now produces a **different bitstream** than 0.2.x did, without any code
change on your side: **CABAC is default-on**, so the **profile default moves from
Constrained Baseline to Main**, and **adaptive quantization is default-on**. If you
need the old bytes — a Baseline-only downstream decoder, or a bisection anchor — set
`RUSTY_H264_LEGACY_CAVLC=1`, which restores the 0.2.x defaults byte-for-byte.

`EncoderConfig` also gained a large number of public fields and `Preset` gained the
`Balanced` variant (now the `Preset` default).

The encoder grew the tools Constrained Baseline forbids. Everything below is gated the
same way: bitstream-changing work on **4-QP BD-rate per clip, worst clip ≤ 0** (never a
mean, never a single QP), speed work **byte-identical**, and all of it round-tripped
through our own decoder plus decoded pixel-exact by ffmpeg.

### Added — CABAC entropy *encoding* (Main profile), default-on

I, P and B slices, sharing the context tables with the decoder via `rusty_h264-common`
and round-trip-validated against the decoder's own arithmetic engine. Measured
**−8.8…−9.0% BD-rate for 1.10–1.22× the time** on the 4-QP corpus — better value than
any preset step in either encoder — so it ships on by default, and the profile default
moves to Main with it. `RUSTY_H264_LEGACY_CAVLC=1` restores the exact prior defaults
(Constrained Baseline + CAVLC) byte-for-byte as an escape hatch and bisection anchor.
Trellis RDOQ is default-on for all-intra (−0.5…−1.3%), including on the asm path.
Multi-reference P coding (`ref_idx_l0`) lifts the former 1-ref cap on both sides.

### Added — B-frames, content-adaptively enabled

A conformant B pipeline: frame reorder, bi-directional ME, per-list MV prediction,
`B_L0`/`B_L1`/`B_Bi` partitions, `B_Direct_16x16` and `B_Skip` via spatial direct, and
implicit weighted bi-prediction. B-frames are strongly content-dependent (−19.6% on
smooth motion, +3.6% on busy content), so `--bframes auto` measures the clip's temporal
predictability per GOP and codes them **only** where they help — capturing the win with
no regression. The per-GOP B-frame QP offset is adaptive on the same signal.

### Added — adaptive quantization (default-on) and mb-tree temporal AQ (opt-in)

**Spatial AQ** modulates per-macroblock QP by content — finer on flat regions where
blocking and banding show, coarser where the eye masks error — relative to the frame's
mean log-variance, rate-compensated. Its effective strength backs off automatically
where the log-variance spread is pathological, which is what took it from opt-in to
regressing nowhere, hence default-on.

**mb-tree** is the temporal complement: a lookahead pass propagates future-reference
importance backward along motion vectors and lowers the QP of heavily-referenced
macroblocks. A predictability back-off keeps it from regressing (−1.8% on one clip,
−0.2% on another, neutral on a third). Three lookahead resolutions trade speed for
accuracy: `FullRes`, `Hybrid` (half-res search, full-res score — ~1.7× for no measured
loss) and `HalfRes` (~4×, the default).

### Added — the 8×8 transform in the encoder (High profile, opt-in)

`I_8x8` intra and the inter `transform_size_8x8_flag`, as a 3-way per-macroblock RD
choice. A level-aware rate estimate plus a penalty term makes the content-adaptive
dispatch a win on every corpus clip. Scalar and asm paths are byte-identical.

### Added — `P_8x8` sub-partition motion and the adaptive wide search

Both default-on for the `Quality` preset, both content-adaptively gated:

- **`P_8x8`** — four 8×8 partitions with their own MVs, a per-MB RD choice against
  16×16/16×8/8×16. Net win on real content (12-clip Derf corpus: −0.23% mean BD, large
  wins on bus/mobile/flower); a 6-channel discovery harvest proved no cheap gate beats
  default-on, with only 0.18% oracle headroom left.
- **`me_wide`** — the gradient-descent diamond *stalls on flat cost surfaces* and misses
  the true MV, which was the root cause of the ~22% P-16×16 inefficiency on smooth
  content. Flat blocks now get a ±16 grid search instead; a per-frame coherence gate
  and an online rescue-payoff gate keep it from regressing even on pure pans.

### Performance — the motion-estimation campaign

Motion estimation was measured at **81% of the wall-clock gap vs x264**, and as a
**per-call** problem (1.68 µs/search vs 0.16 µs) rather than a call-count one. Landed
byte-identical: a fused avg+SATD custom kernel, a fused single-pass half-pel builder,
sub-pel ring memoization (−27% cost evaluations), edge full-pel served from the padded
plane, const-specialized full-pel copies (skip-MC 3.4×), AVX2 dispatch for the
DCT/quant/IDCT/SATD kernels (+12% quality core), and a streaming per-GOP CLI pipeline.
Bitstream-changing motion work (fixed-centre diamond, `sad_16x16_x4`/`satd_16x16_x4`
batch kernels, sub-pel iteration budget) ships behind a content dispatcher tuned so
every corpus loss is zeroed.

### Changed

- The CLI defaults to a 1-second P-frame GOP instead of all-intra, and encodes fully
  streaming (no whole-file buffers).
- New CLI flags: `--cabac`, `--cabac-init`/`--cabac-lambda`/`--cabac-dz`/`--cabac-rdoq`,
  `--bframes N|auto`, `--iqp-offset`, `--bqp-offset`, `--aq`, `--transform-8x8`,
  `--sub8x8`, `--me-wide`, `--mbtree`/`--mbtree-strength`/`--mbtree-lookahead`.
  Note the CLI defaults CABAC **off** (a bare `encode` stays Baseline+CAVLC) while
  `EncoderConfig` defaults it **on**.

### Documentation

Every crate now ships its own README — the crates.io and docs.rs profiles were bare —
and the `-common`, `-encoder` and `-decoder` crates gained the keywords, categories and
accurate descriptions they were published without.

## [0.2.1] - 2026-07-01

### Added — CABAC entropy decode (Main profile)

The CABAC arithmetic decoder (whose engine landed in 0.2.0) now drives a full per-syntax
macroblock parse, brought up symbol-by-symbol against an instrumented openh264 oracle and
gated **pixel-exact vs ffmpeg**:

- **I slices** — I_4x4 and I_16x16 (all four 16×16 intra modes, luma DC + AC).
- **P slices** — `P_Skip`, all partition types (16×16 / 16×8 / 8×16 / 8×8 + sub-types),
  mvd, motion compensation, residual.
- **B slices** — `B_Skip`, `B_Direct_16x16`, L0/L1/Bi 16×16/16×8/8×16, `B_8x8` with
  per-sub-partition direction, spatial + temporal direct.

Baseline/Main-profile I + P + B streams decode fully pixel-exact end to end. (Not yet:
CABAC I_PCM — errors gracefully today; High-profile 8×8 CABAC residual.)

### Security — decoder is panic- and hang-proof on hostile input

Fuzzing the CABAC paths (unreachable from our CAVLC-only encoder, so previously unfuzzed)
fixed three DoS-class bugs on malformed input, all regression-gated:

- an **infinite `cabac_unary` loop** (the arithmetic engine zero-fills past EOF and keeps
  yielding 1-bins → no terminator),
- a **`cabac_init_idc` out-of-bounds** context-table index (panic on a spec-out-of-range
  value parsed as unbounded `ue`),
- an **unbounded frame-num-gap allocation** (one full frame per missing `frame_num`; also
  bounded `log2_max_frame_num` / `log2_max_pic_order_cnt_lsb`).

The mutation fuzzer now carries committed CABAC seeds covering every MB type and runs
thousands of mutations per seed with **zero panics and zero hangs**.

### Fixed

- **Builds on non-x86_64 targets (e.g. arm64 macOS) with the default `asm` feature.**
  The optional openh264 SIMD kernels (`rusty_h264-accel`) are x86-64-only. They are now
  gated on `target_arch = "x86_64"`: the accel crate compiles to an empty lib and its
  build script never invokes `nasm` (nor links x86 objects) off x86-64, and the
  encoder/decoder/common crates fall back to their pure-Rust scalar path via a new
  internal `accel` cfg (= `asm` feature **and** x86-64). Downstream crates that enable
  `asm` by default (e.g. `rff`'s `h264-asm`) now build unchanged on Apple Silicon. SIMD
  on x86-64 is unaffected — `accel` there is exactly the old `asm`-feature path.

### Performance — decoder + encoder speed upgrade (bit-exact; no API or bitstream change)

A profiling-driven pass built accurate instrumentation and then a series of wins, every
one gated **byte-identical** against the reference (decode) / prior output (encode):

- **Decoder ~1.5× faster** (1080p, single core): **~94 → ~145 Mpx/s** with the asm
  kernels; **~109 Mpx/s** in 100%-safe pure Rust. Wins are redundancy elimination in the
  pure-Rust glue, not new asm: skip B-only motion/ref work on Baseline streams
  (`+12%`), move-not-clone the DPB reference frame + drop a redundant second plane clone
  (`finalize 9.6 → 6.1 ms`), pass the deblock filter the empty grids it doesn't use.
- **Encoder — asm SATD wired into the quality-preset mode decision**: openh264's
  `WelsSampleSatd` kernels now drive the SATD cost (`2·WelsSampleSatd`, **byte-identical**
  — `Σ|H·d|` is always even so the kernel's `(Σ+1)>>1` × 2 recovers it exactly), taking
  **quality inter encode 1.7×** faster and quality intra ~1.1×. The default *fast* preset
  is unchanged (it uses SAD, which already auto-vectorizes to `psadbw`).

### Added (tooling)

- `bench/decode_speedtest.sh` — reproducible decode throughput vs ffmpeg's native
  `h264` software decoder (differential, best-of-3, single core).
- An `rdtsc`-based stage profiler + `profile_decode_meticulous` / dual-preset
  `profile_encode` benchmarks (behind the `profile` feature; zero cost when off).

## [0.2.0]

First public release on [crates.io](https://crates.io/crates/rusty_h264).

### Added

- **Decoder**: Constrained Baseline + B-slices (temporal/spatial direct, implicit
  & explicit weighted prediction) + most of High profile over CAVLC (8×8 transform
  & intra, scaling lists). Bit-exact vs Cisco `h264dec` on the clean corpus.
- **Encoder**: Constrained Baseline — intra, P-frames (`P_Skip`/16×16/16×8/8×16),
  quarter-pel motion compensation, rate-aware motion estimation, multi-reference
  DPB, ABR rate control. Bit-exact vs ffmpeg across QP 0–51.
- **CABAC** arithmetic-decoding engine + 460-context initialization (round-trip
  verified); per-syntax parsing is the next milestone.
- **`asm` feature (on by default)**: openh264's BSD-2 SIMD kernels (motion
  compensation, deblocking, transforms), **vendored** into `rusty_h264-accel` so
  the build is self-contained — only `nasm` is required. The `build.rs` is
  target-aware (win64 / macho64 / elf64) and degrades gracefully when `nasm` is
  absent. Build `--no-default-features` for 100%-safe, portable, nasm-free Rust.

### Notes

- The codec crates (`-common`, `-encoder`, `-decoder`, and the `rusty_h264`
  facade) are `#![forbid(unsafe_code)]`. All `unsafe` is quarantined in the
  optional `rusty_h264-accel` crate (asm FFI).
- Bitstream format is Annex-B (start codes).
