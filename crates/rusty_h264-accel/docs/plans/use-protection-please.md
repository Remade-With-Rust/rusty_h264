# rusty_h264-accel — hardening audit

**Standard**: rs_h264 recursive hardening process — see the skill's `STANDARD.md`
**Registry**: 41 gates / 12 phases (`use-protection-please` v1)
**Unit**: `crates/rusty_h264-accel` — library (SIMD kernels)
**Tier**: critical-path — the ONLY crate in the workspace carrying `unsafe`; its kernels run over decoder-controlled buffer lengths
**Mirrors**: the crates.io page for `rusty_h264-accel` (re-rendered at the next publish -- its link must be absolute) — every one of these carries the generated block and **must be
re-rendered in the same pass as this file**; a stale mirror reports a posture the unit no
longer has (SKILL.md §3.1)
**Compliance**: none -- an offline video codec: no personal data, no network egress, no persistence of user data — in-scope framework ids, or `none` with the reason
(scope triage: the skill's `COMPLIANCE.md` §1)
**Architect**: [Tim Almond](https://github.com/Remade-With-Rust) — accountable for this unit's security design; rendered
at the foot of the block in every README and mirror
**Audit depth**: deep (2026-12-04 tools executed: cargo deny 0.19.9, cargo audit 0.22.2, cargo vet 0.10.2, Miri nightly-2026-11-10 on every published crate, cargo-fuzz 0.13.2 campaign on GitHub Actions, release vs release-checked A/B; 2026-09-07: clippy -D warnings, geiger, careful, cyclonedx, auditable, PE header read)
**Audited**: 2026-12-04 by Claude (use-protection-please v1, depth=deep; re-audit in place for 1.0.0) · **Next review**: 2027-03-04

> Source of truth for this unit's hardening status. The README's status table is
> **generated from this file** — edit here, then run:
> `python <skills>/use-protection-please/scripts/render_readme_table.py --plan docs/plans/use-protection-please.md --readme README.md`

**Status tokens**: `Completed` (evidenced pass) · `Scheduled` (owner + date in Target) ·
`Incomplete` (not done, or not evidenced) · `N/A` (out of tier — reason required in
Evidence; excluded from the totals).

---

## Threat sketch

*Assets* — the decoding process itself (its availability and memory safety), and the integrity of the pixels it returns
*Adversaries* — anyone who can hand the decoder a byte string -- a media file, a network stream, a web upload
*Highest-value attack path* — a malformed H.264 bitstream reaching `Decoder::decode` and causing a panic (denial of service), an unbounded allocation, or -- in `rusty_h264-accel`, the only crate carrying `unsafe` -- an out-of-bounds kernel access
*Full model* — [`docs/threat-model.md`](../../docs/threat-model.md)

---

## Checklist

`★` = v1.0.0-blocking. Full probe and pass criteria per gate: the skill's `CHECKLIST.md`.

### Phase 0 — Threat modeling

| ID | Gate | Status | Evidence | Target |
|---|---|---|---|---|
| H-01 | ★ Threat model documented and linked from README | Completed | `docs/threat-model.md`: a STRIDE pass naming assets, four adversary classes, the highest-value attack path and what is deliberately NOT defended. Linked from the root README's Security paragraph. | |
| H-02 | Threat model revisited after last major change | Completed | Model dated 2026-09-07, i.e. after the last major change (the panic-elimination commit 8335d92 of the same day). Carries an explicit review trigger list. | |

### Phase 1 — Toolchain

| ID | Gate | Status | Evidence | Target |
|---|---|---|---|---|
| H-03 | Toolchain pinned (`rust-toolchain.toml`) | Completed | `rust-toolchain.toml` pins channel 1.98.0 with rustfmt, clippy and llvm-tools, profile minimal. Previously the build took whatever the developer defaulted to (this box has 1.73/1.85/1.98 + two nightlies). | |
| H-04 | Committed `.cargo/config.toml` hardening defaults | Completed | `.cargo/config.toml` now carries `force-frame-pointers=yes` on every target, `control-flow-guard` on Windows, and RELRO/now + noexecstack + PIC on Linux x86-64 and aarch64. COST MEASURED, not assumed: 285,897 -> 310,230 instrs for CFG (+8.5%) and -> 311,457 for frame pointers (+0.4%); the split is recorded in the file. | |
| H-05 | ★ Release profile hardened (overflow-checks, LTO, panic policy) | Incomplete | **WAIVED -- PROPOSED 2026-12-04, awaiting acceptance (see Waivers).** LTO (fat), codegen-units = 1 and an explicit `panic = "unwind"` are set deliberately (unwind: the EDC worker's `catch_unwind` cleanup needs it). `overflow-checks` stays OFF in the shipped `release` profile because it is still measured costly. **Re-measured 2026-12-04**: CLI `release` vs `release-checked` (identical but checks on), both under rusty_alloc, synthetic 1280x720 90-frame clip, CPU time, ABBA, 1-core pin (`bench/pinvs.ps1`): **decode 1.105x slower (15/15 paired, z=3.87), encode 1.281x slower (11/11, z=3.32)**; output byte-identical between the two builds (stream and decoded-YUV hashes equal). (2026-09-07: decode 1.225x, 9/9, z=3.00, on a 1800-frame 720p workload.) Compensating controls: every bitstream-touching crate is `forbid(unsafe_code)`, so a wrapped value becomes a bounds-checked error, never an out-of-bounds access; CI's `overflow-checked` job runs the full suite under `release-checked` on every PR (green); the fuzz campaign builds with overflow checks on. | waiver proposed to 2027-06-04 |
| H-06 | Security toolchain available to CI and developers | Completed | `.github/workflows/hardening.yml` installs and runs cargo-deny (action), cargo-audit (pinned `^0.22`), cargo-cyclonedx (`^0.5`), cargo-fuzz, semgrep and miri. The toolchain itself comes from `rust-toolchain.toml`, so there is nothing else to pin. | |

### Phase 2 — Supply chain

| ID | Gate | Status | Evidence | Target |
|---|---|---|---|---|
| H-07 | ★ `Cargo.lock` committed | Completed | `git ls-files --error-unmatch Cargo.lock` succeeds. It was in `.gitignore`; that line is replaced by a comment explaining why a workspace with a shipped binary tracks it -- without it, `cargo audit`/`cargo vet` describe a moving target. | |
| H-08 | ★ `deny.toml` policy present and enforced | Completed | **Re-run 2026-12-04: `cargo deny check` -> advisories ok, bans ok, licenses ok, sources ok**, with the advisory ignore list now EMPTY. Found and fixed on the way: `pin-project-lite` 0.2.17 had been yanked (advisories FAILED) -- it, and RUSTSEC-2024-0384's `instant`, arrived only via the viewer examples' `minifb`, which left the workspace (moved to `bench/`). Policy unchanged: advisories + licenses + bans + sources; `allow-wildcard-paths` stays on for the version-less path dev-dependency that breaks the decoder/encoder publish cycle. CI: `supply-chain` job in `hardening.yml`. |  |
| H-09 | ★ Vulnerability scan clean (`cargo audit`) | Completed | **Re-run 2026-12-04: `cargo audit --deny warnings` exit 0 over the 27-package lock, ignore list EMPTY** (`.cargo/audit.toml`). The one accepted advisory of 2026-09-07 (RUSTSEC-2024-0384, `instant`, dev-only via `minifb`) is gone with `minifb`. CI: `supply-chain` job per PR plus the weekly cron. |  |
| H-10 | ★ `cargo vet` coverage complete | Completed | **`cargo vet --locked` (2026-12-04): Vetting Succeeded, 20 fully audited, 0 exemptions** (was 15 audited / 88 exempted, with all 9 production dependencies exempted). Two moves: (1) the viewer examples and their `minifb` dev-dependency moved to the separate `bench/` workspace, so this lock is now exactly the shipped closure -- 20 third-party crates plus the 7 workspace members; (2) every exemption replaced by a certification in `supply-chain/audits.toml`: a safe-to-deploy delta audit of `bytemuck` 1.22.0 -> 1.25.0 (its new unsafe impls reviewed; machine review, owner countersign pending) and trust entries -- rust-lang-owner (`libc`, `libm`), kennykerr (`windows-sys`, `windows-targets`, 8 `windows_*`), first-party Ttimmahlax (`rusty_alloc`, `rusty_alloc-api`), the existing owner-decided `portable-atomic` trusted publisher, matklad (`once_cell`), Lokathor (`wide`, `safe_arch`). Workspace members are `audit-as-crates-io = false` (first-party source). The trusts with no owner precedent (`libm`, `once_cell`, `wide`, `safe_arch`) say PROPOSED in their notes and are risk R-007. Enforced per PR by the new `vet` job in `hardening.yml`. |  |
| H-11 | Unsafe inventory measured and trending down (geiger) | Completed | `cargo geiger` archived at `docs/evidence/geiger-2026-09-07.txt` as the baseline. rusty_h264-accel: 160/160 unsafe fns, **5,607/5,609** unsafe expressions -- down from 5,609/5,611 measured earlier the same day (two strided copies became slice copies), so the trend is DOWNWARD as the gate requires. | |
| H-12 | ★ SBOM generated and published with releases | Completed | **2026-12-04:** `release-plz.yml` now attaches each crate's CycloneDX SBOM (`cargo cyclonedx`) to the GitHub release it creates, first at 1.0.0, so the SBOM ships with the release and not only as a CI artifact. Earlier: `cargo cyclonedx --format json --all` generates a CycloneDX SBOM per crate (verified locally, 7 files). The `sbom` job in `hardening.yml` regenerates and uploads them as a build artifact with `if-no-files-found: error`, so a silent failure cannot pass. | |
| H-13 | Git deps pinned; no unknown registries or sources | Completed | No `git =` deps and no alternate registries in any manifest. `deny.toml [sources]` sets `unknown-registry = "deny"`, `unknown-git = "deny"` and an allow-list of crates.io alone, so adding one FAILS the build rather than passing quietly. `cargo deny check`: sources ok. | |
| H-14 | Dependency freshness reviewed, human-in-the-loop updates | Completed | `.github/dependabot.yml`: cargo + github-actions, monthly, grouped for minor/patch with `needs-review` labels, security updates deliberately ungrouped and undelayed. Nothing auto-merges. | |

### Phase 3 — Code level

| ID | Gate | Status | Evidence | Target |
|---|---|---|---|---|
| H-15 | ★ Workspace lint policy set and clean | Completed | `[workspace.lints]` + `clippy.toml`, and `cargo clippy --workspace --all-targets --features asm -- -D warnings` exits **0 warnings, 0 errors** (2026-09-07). The policy is security-focused rather than pedantic: it MECHANICALLY ENFORCES the other gates (`unwrap_used`/`expect_used`/`panic` denied on every crate that reads untrusted input; `undocumented_unsafe_blocks` keeps H-16 from regressing). Every `allow` carries its reason inline. 87 now-redundant local `#[allow]` attributes were deleted so the workspace policy is the single source. | |
| H-16 | ★ `unsafe` isolated, SAFETY-commented, inventoried | Completed | `UNSAFE.md` regenerated from the tree 2026-12-04: 178 `unsafe fn`, 86 `unsafe {}` blocks, **86 `SAFETY:` comments** (the 3 missing were aarch64-only tests x86 clippy never compiles; now commented), 65 `#[target_feature]`. It now corrects its own earlier claim of 'no raw pointer arithmetic on heap data' (the strided kernels walk planes with `ptr.add`; Miri caught one leaving its allocation) and its claim that every kernel's target feature is runtime-detected (the SSE2-dispatched kernels had SSSE3/SSE4.1 ops), and states both rules: a pointer is only ever formed inside its allocation; an unconditionally dispatched kernel uses only what `cfg(target_feature)` guarantees. `UNSAFE.md` is now generated from the tree (161 `unsafe fn`, 75 `unsafe {}` blocks, 73 `SAFETY:` comments, 62 `#[target_feature]`), states the single obligation every block carries (feature present + extents proven by the safe dispatcher), and records the geiger baseline. **All 17 previously undocumented blocks now carry a SAFETY comment** -- several already had one, but a census bump sat between the comment and the block, so neither clippy nor a reader could tell what it covered; those were moved rather than duplicated. `clippy::undocumented_unsafe_blocks` is wired in, so a new one fails the build. Open sub-item, written down in UNSAFE.md: `unsafe_op_in_unsafe_fn` is `allow` here alone. |  |
| H-17 | Arithmetic safety explicit | Completed | This crate's arithmetic surface is much narrower than the workspace's and was reviewed directly: **zero** casts on a length or stride. Its 179 casts are all on pixel/coefficient VALUES (`as u8`, `as i16` -- the spec's saturation to bit depth), and its kernels take fixed-size arrays or `usize` strides that are never narrowed. The public API carries its dimensions in the type (`i16x16_luma_pred`, `chroma8x8_pred`), so there is no attacker-controlled length to truncate. | |
| H-18 | ★ No `unwrap`/`expect`/panic on untrusted paths; typed errors | Completed | This crate contains no `.unwrap()`/`.expect()` at all (grep: 0), and `clippy::unwrap_used`/`expect_used`/`panic` are denied for it. Its kernels return values, never Results. | |
| H-19 | Input validation — external bytes treated as hostile | Completed | The trust boundary is now written down (`UNSAFE.md`, 'What the unsafe is FOR'): kernels take fixed-size arrays or slices whose extents the SAFE dispatcher asserts before the call, and the target feature is established by `is_x86_feature_detected!` immediately above, never assumed. Previously true but undocumented, which for an `unsafe` crate is the part that matters. | |
| H-20 | ★ Secrets zeroized; never logged | N/A | The unit handles no secrets: zero crypto dependencies, zero key material, zero network sockets. A video codec's inputs and outputs are pixels and bitstreams. | |
| H-21 | Concurrency discipline | Completed | 0 `static mut`, 0 `unsafe impl Send`, 0 `unsafe impl Sync` across the whole workspace (grep 2026-09-07). Shared state is `Arc<RwLock<..>>` and channels; since 8335d92 every lock is poison-tolerant rather than `.unwrap()`, so one worker's failure cannot cascade into a panic in a thread that did nothing wrong. TSan (H-24) is the missing dynamic half. | |

### Phase 4 — Static analysis

| ID | Gate | Status | Evidence | Target |
|---|---|---|---|---|
| H-22 | Static analysis beyond the default linter runs on every PR | Completed | `static-analysis` job in `hardening.yml` runs semgrep with `p/rust` and `p/secrets` under `--error` on every PR. `p/secrets` is there because a committed key is the one finding class this repo could plausibly acquire despite handling no secrets itself. | |

### Phase 5 — Dynamic analysis

| ID | Gate | Status | Evidence | Target |
|---|---|---|---|---|
| H-23 | ★ Tests pass under Miri | Completed | **54 passed / 0 failed / 0 ignored** under `cargo +nightly miri test -p rusty_h264-accel` (`-Zmiri-strict-provenance`, 2026-12-04, Windows host: once with the AVX2 arms compiled in, once as a plain x86-64 / SSE2 build after the ISA fix -- 54/54 both times) -- every kernel's scalar-twin test, with the randomised loops sampled 1/250 under `cfg(miri)` (`test_rounds`, >= 8 rounds) because Miri runs intrinsics ~40,000x slower; no test is skipped. **Miri found two real UB classes**: (1) `avg_2d_avx2` advanced each plane pointer a full stride past the last row (out-of-bounds pointer arithmetic, no access made) -- fixed, regression test `avg_2d_last_row_tight`; (2) on the plain x86-64 (SSE2) build, `chroma_mc`, the luma-MC rounding helper and three deblock helpers called SSSE3/SSE4.1 intrinsics from the unconditional SSE2 dispatch -- UB, and SIGILL on a CPU without those extensions -- fixed with `cfg(target_feature)` and exact SSE2 equivalents, gated by the CI Miri SSE2 row and native baseline-build tests. Per PR twice in the `miri` matrix: SSE2 / runtime-dispatch arms, and `target-cpu=x86-64-v3` AVX2 arms. |  |
| H-24 | Critical paths pass the sanitizers (ASan/MSan/TSan) | Incomplete | No ASan/MSan/TSan run. On this host the sanitizer path is blocked the same way cargo-fuzz is: the system LLVM 22 runtime does not match the one Rust nightly expects (STATUS_ENTRYPOINT_NOT_FOUND). TSan over the frame-MT and EDC worker paths is the version with real value here and needs a Linux runner. | |
| H-25 | `cargo careful test` green | Completed | `cargo +nightly careful test` run 2026-09-07 on both critical crates: rusty_h264-common **87 passed / 0 failed**, rusty_h264-decoder **12 passed / 0 failed**. Exit 0. | |

### Phase 6 — Fuzzing and properties

| ID | Gate | Status | Evidence | Target |
|---|---|---|---|---|
| H-26 | ★ Fuzz target per public parser, decoder, or message handler | Completed | **Three targets, one per untrusted entry point, each with a seeded corpus** (`fuzz/fuzz_targets/`): `decode` (single call), `decode_stream` (multi-picture -- reference lists, MMCO, POC across IDR, multi-slice pictures with differing ref lists), and `nal_split` (Annex-B framing + emulation prevention, the byte layer below the decoder). Corpora seeded from the real x264 stream corpus (12/6/6 inputs). All three verified to build with `cargo +nightly fuzz build`. Execution is in CI on Linux: cargo-fuzz cannot run on this Windows host (ASan runtime mismatch with the sanitizer on; unresolved sancov symbols with it off) -- a toolchain limitation, not a defect in the targets. The continuous-campaign half is H-27. | |
| H-27 | ★ Continuous fuzzing with no open crashes | Incomplete | **WAIVED -- PROPOSED 2026-12-04, awaiting acceptance (see Waivers).** 30 days cannot exist on the day the campaign starts. Campaign 2026-12-04, [fuzz-campaign run 47461584807](https://github.com/Remade-With-Rust/rusty_h264/actions/runs/47461584807): 30 minutes per target on ubuntu-latest, libFuzzer + ASan, built with `-a` (overflow checks on), decoder in its shipped configuration (SIMD kernels on): `decode` 16,745 execs (cov 8,925, corpus 6 -> 1,187), `decode_stream` 23,470 execs (cov 5,977, corpus 6 -> 1,243), `nal_split` 30,393,342 execs (cov 570, corpus 6 -> 569); **0 crashes, 0 leaks, 0 timeouts**. From merge, `.github/workflows/fuzz-campaign.yml` repeats this daily with the corpus carried in the Actions cache; any crash fails the job and uploads the reproducer. `hardening.yml`'s per-PR `fuzz` job stays as the 120 s regression run. Every past crasher is a regression test (none found by fuzzing to date). | waiver proposed to 2027-01-15 |
| H-28 | Property tests cover the documented invariants | Completed | `crates/rusty_h264-common/tests/properties.rs`: four properties over the bitstream layer's documented invariants -- a reader never reads past its end (20k rounds), unprevention only ever shrinks (20k), a split yields only sub-slices and terminates (20k), plus the degenerate inputs enumerated explicitly. Dependency-free deterministic PRNG in the house style. **The first run failed and the TEST was wrong, not the code** (a wide read failing does not mean the reader is empty); corrected and recorded in the file. | |
| H-29 | Mutation and/or differential testing on critical modules | Completed | Every kernel is pinned to a scalar twin by a `*_matches_scalar`/`*_matches_avx2` oracle -- e.g. `mb_uniform_sse2_matches_avx2` runs 50,000 randomised rounds INCLUDING inputs differing in exactly one lane, so an off-by-one in a mask cannot hide. Above that sits the decoder's 68-stream byte-identity gate. No mutation score recorded, which is the open half. | |

### Phase 7 — Formal verification

| ID | Gate | Status | Evidence | Target |
|---|---|---|---|---|
| H-30 | Proof of panic-freedom / UB-freedom per `unsafe` module | Incomplete | No Kani harness for any kernel. This is the one crate where the gate genuinely applies -- everything else forbids `unsafe` -- so it stays open and is named as such in `UNSAFE.md`'s Open items. | |

### Phase 8 — Build and binary

| ID | Gate | Status | Evidence | Target |
|---|---|---|---|---|
| H-31 | ★ Binary hardening applied and verified | N/A | Out of tier: gate applies to units producing a shipped binary; this one does not. | |
| H-32 | Build is reproducible or fully auditable | N/A | Out of tier: gate applies to units producing a shipped binary; this one does not. | |

### Phase 9 — Runtime privilege

| ID | Gate | Status | Evidence | Target |
|---|---|---|---|---|
| H-33 | Least privilege documented and tested | N/A | Out of tier: gate applies to units producing a shipped binary; this one does not. | |

### Phase 10 — Cryptography

| ID | Gate | Status | Evidence | Target |
|---|---|---|---|---|
| H-34 | Vetted crypto only; no bespoke primitives | N/A | No cryptography: the unit implements no primitive and depends on no crypto library. | |
| H-35 | Side-channel discipline (constant-time, no secret branches) | N/A | No secret-dependent code path exists -- there are no secrets (H-20). | |
| H-36 | Post-quantum migration plan for long-lived keys | N/A | No long-lived keys, so there is no post-quantum horizon to plan for. | |

### Phase 11 — CI/CD, release, and operations

| ID | Gate | Status | Evidence | Target |
|---|---|---|---|---|
| H-37 | CI runs the hardening gate on every PR | Completed | **2026-12-04:** every action in every workflow is now pinned to a resolved commit SHA (tag kept in a comment; R-006 closed), and the gate grew three jobs: `vet` (cargo vet --locked, H-10), a `miri` matrix over every published crate (H-23), and `fuzz-campaign.yml` (daily 30-minute campaign, H-27). The README check renders the published crates with absolute links (`tools/render_hardening_all.sh`). Earlier: `.github/workflows/hardening.yml` runs clippy (`-D warnings`), cargo-deny, cargo-audit, semgrep, miri, the fuzz regression, the SBOM build and a README-table freshness check, on every push and PR plus a weekly cron. `permissions: contents: read` by default. TWO honest exceptions, both written into the workflow: **rustfmt is advisory (`continue-on-error`)** because the codebase is hand-formatted -- measured at 686 diffs at rustfmt's default width, 1,121 at 110 and 1,461 at 140, so no width matches it and reformatting would expand DSP butterflies across five lines; and **actions are pinned to tags, not SHAs**, because the SHAs could not be verified from this machine and an invented digest is worse than an honest tag. The resolving command is in the file. |  |
| H-38 | Releases signed, attested, and changelogged for security | Completed | Tags are signed (`git tag -v v0.16.0` finds an SSH signature; it is unverifiable locally only because `gpg.ssh.allowedSignersFile` is unset). `CHANGELOG.md` now opens with an `Unreleased` -> `Security` section stating the convention and listing this pass's security-relevant changes, including the breaking `DecodeError::Internal` addition. Provenance ships as the CycloneDX SBOM artifact (H-12) plus `cargo auditable` (H-32). | |
| H-39 | ★ `SECURITY.md` with a coordinated disclosure process | Completed | `SECURITY.md` at the repo root: private reporting channel, a fallback contact, response windows (3 days ack / 10 days assessment / 30 days fix for High+), a 90-day coordinated-disclosure policy, and an explicit in/out-of-scope list that names decoder panics and `-accel` memory safety as in scope and dev-only dependencies as out. | |
| H-40 | Advisory monitoring and scheduled re-audit | Completed | Three cadences, all written down in `docs/security-operations.md` §3: **weekly** cron in `hardening.yml` re-runs deny+audit against a tree nobody touched (the advisory DB moves even when the repo does not); **monthly** grouped Dependabot with review required; **quarterly** full 41-gate re-audit in place. The one accepted advisory carries a 2026-12-07 review date in both config files. | |
| H-41 | ★ Residual risks listed and accepted; waivers time-bounded | Incomplete | **Register complete, acceptance PENDING (2026-12-04).** Every risk below and both waivers now carry an owner (Tim Almond) and a review or expiry date, and every open gate above appears there or in its own Evidence cell. But the two waivers (H-05, H-27) and the new R-007 were written by this audit and are PROPOSED: nobody has accepted them, and the older rows' acceptance was recorded only as 'Architect'. This row turns Completed when Tim Almond records acceptance in the register (one edit). | on owner acceptance |

### Phase 12 — Compliance controls

Only in play when a framework is declared in scope above. With none in scope, every row is
`N/A` — reason: "no compliance framework in scope". Mapping: the skill's `COMPLIANCE.md`.

| ID | Gate | Status | Evidence | Target |
|---|---|---|---|---|
| C-01 | Data inventory — personal/health/card data touched | N/A | No compliance framework in scope for this unit. | |
| C-02 | Data-flow map including third-party egress | N/A | No compliance framework in scope for this unit. | |
| C-03 | Encryption in transit for all egress | N/A | No compliance framework in scope for this unit. | |
| C-04 | Encryption at rest for stored sensitive data | N/A | No compliance framework in scope for this unit. | |
| C-05 | Key management — generation, storage, rotation, destruction | N/A | No compliance framework in scope for this unit. | |
| C-06 | Retention limits and honoured deletion | N/A | No compliance framework in scope for this unit. | |
| C-07 | Audit logging of security-relevant events | N/A | No compliance framework in scope for this unit. | |
| C-08 | Log hygiene — no PII, secrets, or card data in logs | N/A | No compliance framework in scope for this unit. | |
| C-09 | Least-privilege access to sensitive data | N/A | No compliance framework in scope for this unit. | |
| C-10 | Subprocessor and third-party inventory | N/A | No compliance framework in scope for this unit. | |
| C-11 | Incident response and breach notification path | N/A | No compliance framework in scope for this unit. | |
| C-12 | Change management — reviewed, approved, traceable | N/A | No compliance framework in scope for this unit. | |
| C-13 | Availability commitments and their evidence | N/A | No compliance framework in scope for this unit. | |
| C-14 | Machine-readable SBOM + provenance for regulators | N/A | No compliance framework in scope for this unit. | |

---

## Scheduled work

Remaining work, in proposed order. Owner and Target are proposals of the 2026-12-04 audit
until the project lead accepts them.

| # | Gates | Work | Owner | Target | Notes |
|---|---|---|---|---|---|
| 1 | H-41 | Accept (or amend) the two proposed waivers and the residual-risk register, including R-007's trust entries | Tim Almond (proposed) | 2026-12-11 (proposed) | one edit to this file in each unit; flips H-41 to Completed |
| 2 | H-27 | Daily `fuzz-campaign.yml` accrues 30 days with zero open crashers; retire the waiver | Tim Almond (proposed) | 2027-01-15 (proposed) | automatic once merged; the schedule only fires from the default branch |
| 3 | H-05 | Spell the hot loops' deliberate modular arithmetic `wrapping_*`, re-measure `release-checked`, re-enable `overflow-checks` if the cost falls to noise | Tim Almond (proposed) | 2027-06-04 (proposed) | waiver expiry |
| 4 | H-24 | ASan/TSan over the critical-path test suites on a Linux runner | | | not v1.0-blocking; the fuzz campaign already runs under ASan |
| 5 | H-30 | Kani harnesses for the `-accel` kernels' bounds | | | not v1.0-blocking |

---

## Residual risk register

Every open risk carries an owner, an acceptance, and a review date (H-41). Rows re-reviewed
2026-12-04; acceptance of the re-reviewed register is PROPOSED, pending the owner.

| ID | Risk | Likelihood | Impact | Mitigation status | Accepted by | Review date |
|---|---|---|---|---|---|---|
| R-001 | A memory-safety bug in a `rusty_h264-accel` SIMD kernel, driven by crafted input | Low | **High** -- it is the only `unsafe` in the workspace, so it is the only path to memory corruption | Stronger: every kernel's scalar-twin suite now runs under Miri per PR, on both the SSE2 and AVX2 arms, and the first runs found and fixed two real UB classes (`avg_2d` pointer formed past its plane; SSSE3/SSE4.1 ops behind the SSE2-only dispatch on plain x86-64 builds); 86/86 `unsafe` blocks SAFETY-commented; 68-stream byte-identity; the fuzz campaign drives the kernels under ASan. Still no formal proof (H-30) | Owner Tim Almond; acceptance PROPOSED 2026-12-04, pending (was 'Architect') | 2027-03-04 |
| R-002 | A malformed bitstream reaches a code path that panics | Low | Medium -- denial of service in the host process | Strong: decoder `forbid(unsafe_code)` with zero production panic sites (clippy-enforced); per-PR mutation fuzzer; coverage-guided campaign 2026-12-04 (see H-27), daily from merge | Owner Tim Almond; acceptance PROPOSED 2026-12-04, pending (was 'Architect') | 2027-03-04 |
| R-003 | A narrowing `as` cast truncates an attacker-influenced length | Low | Medium | Partial: the 10 casts on bitstream-read values were reviewed (one real defect fixed 2026-09-07); overflow checks are off in `release` (H-05 waiver) but on in CI and in the fuzz campaign; `forbid(unsafe_code)` turns a bad index into a bounds check, not an OOB access | Owner Tim Almond; acceptance PROPOSED 2026-12-04, pending (was 'Architect') | 2027-03-04 |
| R-004 | A compromised or malicious dependency version | Low | **High** -- code execution in every consumer | Strong: the lock is the 20-crate shipped closure, `cargo vet` 20/20 certified with 0 exemptions and enforced per PR, sources restricted to crates.io, `cargo audit`/`deny` per PR + weekly. Residue: trust entries are certification by proxy (see R-007) | Owner Tim Almond; acceptance PROPOSED 2026-12-04, pending (was 'Architect') | 2027-03-04 |
| R-005 | Deep decoder state (multi-slice, MMCO, B-pyramid) holds a bug that random mutation never reaches | Medium | Medium | Partial: three coverage-guided targets with seeded corpora; first 30-minute campaign run 2026-12-04, 0 crashes; daily accrual starts at merge (H-27 waiver) | Owner Tim Almond; acceptance PROPOSED 2026-12-04, pending (was 'Architect') | 2027-01-15 |
| R-006 | A GitHub Action tag is moved by an attacker, compromising CI | Low | **High** -- CI has repo write via the default token | **Closed 2026-12-04**: every `uses:` in every workflow is pinned to a resolved commit SHA. The one exception is the org's own reusable `portfolio-test.yml@main` (first-party) | Owner Tim Almond; closure PROPOSED 2026-12-04, pending | 2027-03-04 |
| R-007 | A trusted publisher ships a malicious release that `cargo vet` accepts without review | Low | **High** | Proposed acceptance: trust entries for `libm` (rust-lang-owner), `once_cell` (matklad), `wide` and `safe_arch` (Lokathor) have no owner precedent and are marked PROPOSED in `supply-chain/audits.toml`; the rest mirror entries the owner already accepted for the sibling rusty_mp3 store. All expire 2027-12-05. Mitigated by the lock (an update is a reviewed PR), Dependabot review, and `cargo audit` | Owner Tim Almond; acceptance PROPOSED 2026-12-04, pending | 2027-03-04 |

---

## Waivers

Time-bounded only. An expired waiver is an `Incomplete` gate, not a `Completed` one.

| Gate | Reason | Granted by | Expires |
|---|---|---|---|
| H-05 | `overflow-checks` stays off in the shipped `release` profile. MEASURED 2026-12-04 (`release` vs `release-checked`, under rusty_alloc, CPU time, ABBA): **decode 1.105x slower (15/15, z=3.87), encode 1.281x slower (11/11, z=3.32)**, output byte-identical. Compensating controls: (a) `forbid(unsafe_code)` on every bitstream-touching crate, so a wrapped value is a bounds-checked error, not an OOB access; (b) CI runs the full suite under `release-checked` (checks on) every PR; (c) the fuzz campaign builds with overflow checks on. Follow-up that removes the trade: spell the hot loops' modular arithmetic `wrapping_*`, then re-enable | **PROPOSED 2026-12-04 -- awaiting acceptance by Tim Almond (owner)** | 2027-06-04 (proposed) |
| H-27 | >= 30 days of continuous fuzzing cannot exist on the day the campaign starts. First campaign 2026-12-04: 30 minutes per target under ASan with overflow checks, 0 crashes (see H-27). Interim controls: the daily `fuzz-campaign.yml` from merge (corpus carried between runs), the per-PR 120 s regression run, and the in-tree mutation fuzzer. The previous H-27 waiver (to 2026-10-07) had lapsed | **PROPOSED 2026-12-04 -- awaiting acceptance by Tim Almond (owner)** | 2027-01-15 (proposed) |

---

## Audit log

Append one line per pass; never rewrite history. The trend is the point.

| Date | Depth | Auditor | Completed / Scheduled / Incomplete | ★ met | Note |
|---|---|---|---|---|---|
| 2026-09-07 | deep | Claude (use-protection-please v1, depth=deep) | 2 / 0 / 32 | 0 of 15 | Pass 1: measured only. |
| 2026-09-07 | deep | Claude (use-protection-please v1, depth=deep) | 29 / 0 / 5 | 12 of 15 | Pass 2: the hardening work. 85% of in-scope gates closed. |
|---|---|---|---|---|---|
| 2026-09-07 | deep (tools executed: cargo audit, cargo deny, clippy -D warnings, geiger, careful, cyclonedx, auditable, vet, fuzz build, miri attempt, PE header read) | Claude (use-protection-please v1, depth=deep) | | | first pass |
| 2026-12-04 | deep | Claude (use-protection-please v1, depth=deep) | 29 / 0 / 5 (7 N/A) | 12 of 15 (+ 2 waived, PROPOSED) | 1.0 pass: Miri found two UB classes (avg_2d pointer past its plane; SSSE3/SSE4.1 ops behind the SSE2-only dispatch), both fixed; H-10 and H-23 closed; UNSAFE.md regenerated (86/86 SAFETY); H-05/H-27 waivers PROPOSED; H-41 reopened pending acceptance |
