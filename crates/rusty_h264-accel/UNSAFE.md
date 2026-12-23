# `unsafe` inventory — rusty_h264-accel

**Last audited**: 2026-12-04 (1.0.0 hardening pass; first Miri run of this crate).
**Next review**: 2027-03-04, or whenever a kernel is added, which is the only way
this file goes stale.

Generated from the tree, not written from memory: the counts below are what the
source contains today. Regenerate rather than edit.

## Why all of it is in one crate

`rusty_h264-accel` is the workspace's **only** crate that may use `unsafe`, and
that is enforced rather than agreed: `[workspace.lints.rust] unsafe_code =
"forbid"` is the default, and exactly two manifests opt out — this one and
`rusty_h264-memprobe` (a test-only allocator probe). So "which code may use
`unsafe`?" is a two-line grep, and the crate that eats attacker-controlled
bytes — `rusty_h264-decoder` — cannot contain any.

That isolation is the single most valuable structural control in the codebase
(see [`docs/threat-model.md`](docs/threat-model.md) §5), and it only holds while
nothing else opts out.

## What the `unsafe` is FOR

One thing only: **calling SIMD intrinsics behind a runtime feature check.**
Every `unsafe fn` here is a `#[target_feature]` kernel; every `unsafe` block is
either a call to one of those or an intrinsic call inside one. There is no
`transmute` of a lifetime, no manual `Send`/`Sync` (0 across the whole
workspace), and no `static mut` (also 0).

**Correction (2026-12-04).** This section used to say there was "no raw pointer
arithmetic on heap data". That was wrong: the strided kernels (`avg2d`,
`luma_mc`, `chroma_mc`, `hpel`, ...) walk caller-owned planes with `ptr.add`,
and the first Miri run found one of them stepping a row pointer one stride past
the end of its plane after the last row (`avg_2d_avx2`; out-of-bounds pointer
arithmetic is UB even when nothing is read there). Fixed by computing each row
base from the block origin; regression test `avg2d::tests::avg_2d_last_row_tight`.
No out-of-bounds load or store was involved, and the kernel's output never
changed. The rule now written into that kernel holds for all of them: **a
pointer may only ever be formed inside its allocation**, so row bases are
`origin.add(r * stride)` for `r < h`, never a running `p = p.add(stride)` that
outlives the loop.

**Second correction (2026-12-04): the ISA obligation.** Obligation 1 below says
the target feature is "established by `is_x86_feature_detected!`". For the
`sse2` deblock module, chroma MC and the luma-MC rounding helper it was not:
they are dispatched unconditionally because SSE2 is the x86-64 baseline, but a
later kernel round put SSSE3 (`pabsw`, `pmaddubsw`, `pmulhrsw`) and SSE4.1
(`pblendvb`, `pmovsxbw`) ops in them, justified as "the build is x86-64-v3".
That is true only inside this workspace (`.cargo/config.toml`); the published
crate built for plain x86-64 executed them unchecked -- UB, and SIGILL on a CPU
without those extensions. Miri found it on the baseline build. Each op is now
behind `cfg(target_feature = ...)` with an exact SSE2 equivalent, so the rule
is: **an unconditionally dispatched kernel may use only what the build's own
target features guarantee** -- `cfg(target_feature)`, never an assumption about
how someone else compiles the crate. CI's Miri matrix runs the baseline build
to keep it that way.

The safety obligation is therefore always the same two-part one:

1. **The target feature is present.** Established by `is_x86_feature_detected!`
   in the safe dispatcher immediately above the call, never assumed.
2. **Every load and store is in bounds.** The kernels take fixed-size arrays
   (`&[i16; 16]`, `&[u8; 16]`) or slices whose extents the dispatcher asserts
   before the call. The caller proves it in safe code; the kernel relies on it.

Each block states which of these it is relying on. As of this audit **every**
`unsafe` block carries a `// SAFETY:` comment, and
`clippy::undocumented_unsafe_blocks` is wired into the workspace lint policy so
a new one without a comment fails the build.

## Inventory

| file | `unsafe fn` | `unsafe {}` | `// SAFETY:` | `#[target_feature]` |
|---|--:|--:|--:|--:|
| `avg2d.rs` | 1 | 1 | 1 | 0 |
| `chroma_mc.rs` | 4 | 4 | 4 | 2 |
| `deblock_simd.rs` | 49 | 2 | 2 | 4 |
| `hpel.rs` | 2 | 2 | 2 | 2 |
| `idct4x4.rs` | 16 | 7 | 7 | 2 |
| `idct8x8.rs` | 3 | 1 | 1 | 0 |
| `luma_mc.rs` | 42 | 26 | 26 | 26 |
| `mectx.rs` | 1 | 1 | 1 | 0 |
| `satd_avg.rs` | 13 | 5 | 5 | 13 |
| `satd_sad.rs` | 22 | 13 | 13 | 10 |
| `transform_quant.rs` | 19 | 12 | 12 | 0 |
| `x86_asm.rs` | 6 | 12 | 12 | 6 |
| **total** | **178** | **86** | **86** | **65** |

Regenerated 2026-12-04 (regex count over `src/*.rs`). Since 2026-09-07: +17
`unsafe fn`, +11 blocks, from kernels added in 0.17 (`avg2d`, `idct8x8`, the
`satd_sad` dispatch family) -- every new block was already SAFETY-commented. The
three blocks without a comment were aarch64-only tests in `transform_quant.rs`
(x86 clippy never compiles them, so the lint could not see them); commented in
this pass, so the count is now 86/86.

`cargo geiger` (2026-09-07): **160/160** unsafe functions and **5,609/5,611**
unsafe expressions, i.e. essentially the whole crate — which is the intended
shape. A geiger report that shrank would mean kernels had been deleted, not that
the codebase got safer.

## How each kernel is gated

Every kernel has a **scalar twin that is the oracle**, and a test asserting they
agree over randomised input — e.g. `mb_uniform_sse2_matches_avx2` runs 50,000
rounds, including inputs that differ in exactly one lane so an off-by-one in a
mask cannot hide. Above that sits the decoder's own differential gate: 68
x264-encoded streams required byte-identical to ffmpeg on every run.

A memory-safety bug in a kernel would have to survive both the scalar oracle and
byte-identity on 68 real streams. That is not a proof — see the open item below.

## Miri (H-23)

Since 2026-12-04 the whole suite runs under Miri (`-Zmiri-strict-provenance`),
per PR in `hardening.yml`, twice: once on the SSE2 / runtime-dispatch build and
once with `-C target-cpu=x86-64-v3` so the compile-time AVX2 arms are
interpreted too. Miri interprets each intrinsic at roughly 40,000x native, so
the randomised loops run a 1/250 sample under `cfg(miri)` (`test_rounds` in
`lib.rs`, at least 8 rounds); every test, and so every kernel, still runs. The
oracle tests catch a wrong answer; Miri catches what an oracle cannot see: the
`avg2d` pointer that left its allocation without ever being read.

## Open items

* **`unsafe_op_in_unsafe_fn` is `allow` in this crate** (`deny` everywhere
  else). Every one of the 178 `unsafe fn` bodies is a sequence of intrinsic
  calls, so denying it asks for ~5,600 blocks that each restate the signature.
  Promoting it means wrapping the bodies first. Tracked in the crate's H-16 row.
* **No formal proof (H-30).** No Kani harness exists for any kernel. The
  argument today is the scalar oracle plus byte-identity, which is evidence,
  not verification.
