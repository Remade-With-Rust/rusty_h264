//! `rusty_h264` command-line tool — encode raw YUV420p to an Annex-B `.264`
//! stream and decode it back. Mirrors openh264's `codec/console` apps.
//!
//! Usage:
//!   rusty_h264 encode --width W --height H [--qp N] --in in.yuv --out out.264
//!   rusty_h264 decode --width W --height H --in in.264 --out out.yuv

use rusty_h264::{Decoder, Encoder, EncoderConfig, Preset, YuvFrame};

use std::process::ExitCode;

fn main() -> ExitCode {
    // `args` reads argv[0] as attacker-controllable; this skips argv[0] and the
    // rest are the user's own options, used only to pick files and settings.
    // nosemgrep: rust.lang.security.args.args
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Arm banner (audit sites 3/5-9): one stderr line naming the kernel arm,
    // plus a loud block iff any RS_H264_/RFF_ measurement knob is live — a
    // scalar build or a lingering knob is byte-identical, so this line is the
    // only place a log records WHICH codec actually ran.
    if matches!(args.first().map(String::as_str), Some("encode") | Some("decode")) {
        rusty_h264_common::arms::print_arm_banner("rusty_h264");
    }
    let result = match args.first().map(String::as_str) {
        Some("encode") => cmd_encode(&args[1..]),
        Some("decode") => cmd_decode(&args[1..]),
        Some("--help") | Some("-h") | None => {
            print_usage();
            return ExitCode::SUCCESS;
        }
        Some(other) => Err(format!("unknown command: {other}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    eprintln!(
        "rusty_h264 — pure-Rust H.264 codec\n\n\
         USAGE:\n  \
         rusty_h264 encode --width W --height H [--qp N] [--gop N] [--preset fast|balanced|quality] [--turbo 1] [--bitrate BPS --fps F] --in in.yuv --out out.264\n  \
         rusty_h264 decode --width W --height H --in in.264 --out out.yuv\n\n\
         Defaults (x264 parity): --qp 26  --gop 250 + --scenecut 40 (scene-cut IDRs under the keyint\n  \
         ceiling; --min-keyint 25; --scenecut 0 = fixed cadence; --gop 1 = all-intra)  --refs 3\n  \
         --bframes auto  --weightp 1  --preset fast  --cabac 1  --lookahead 40.\n  \
         --cabac 0|1: CABAC entropy coding (Main profile; ~5-17%% smaller than CAVLC). Default ON,\n  \
         matching the library; --cabac 0 (or RUSTY_H264_LEGACY_CAVLC=1) restores Baseline+CAVLC.\n  \
         --satd-q F (0..1): route the top-F fraction of highest-variance MBs to the SATD mode\n  \
         decision (0 = pure SAD/default; 0.5 ~= -2.3%% BD-rate, +6%% time; 1 ~= -4.3%%, +13%%).\n  \
         --bframes N|auto (Main profile; DEFAULT auto): N B-frames per anchor gap; `auto` decides\n  \
         PER GAP by bi-residual with screen + flash vetoes, P-only where B loses. `--bframes 0`\n  \
         restores P-only. b-pyramid (reference mid-B) is on by default with 2+ B gaps (CABAC).\n  \
         --iqp-offset D (default -3): per-GOP I-frame QP cascade base (ip_ratio) — the GOP's\n  \
         I-frame is coded finer, content-adaptively deeper on predictable GOPs. `0` opts out.\n  \
         --bqp-offset D (default 2): B-frame QP offset base; content-adaptively coarser on\n  \
         near-static GOPs (B is non-reference). Both offsets are per-GOP, driven by one signal.\n  \
         --aq S (default 1.0, on): adaptive quantization — per-MB QP finer on flat / coarser on\n  \
         busy regions (perceptual/SSIM win); strength self-limits on pathological content. `0` off.\n  \
         Input/output YUV is raw planar 4:2:0 (I420), one frame after another."
    );
}

/// Minimal `--key value` parser.
fn parse_opts(args: &[String]) -> Result<std::collections::HashMap<String, String>, String> {
    let mut map = std::collections::HashMap::new();
    let mut i = 0;
    while i < args.len() {
        let key = args[i]
            .strip_prefix("--")
            .ok_or_else(|| format!("expected --flag, got {}", args[i]))?;
        let val = args
            .get(i + 1)
            .ok_or_else(|| format!("missing value for --{key}"))?;
        map.insert(key.to_string(), val.clone());
        i += 2;
    }
    Ok(map)
}

fn req<'a>(
    opts: &'a std::collections::HashMap<String, String>,
    key: &str,
) -> Result<&'a String, String> {
    opts.get(key).ok_or_else(|| format!("missing --{key}"))
}

fn cmd_encode(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args)?;

    let width: usize = req(&opts, "width")?.parse().map_err(|_| "bad --width")?;
    let height: usize = req(&opts, "height")?.parse().map_err(|_| "bad --height")?;
    let qp: u8 = opts.get("qp").map_or(Ok(26), |s| s.parse()).map_err(|_| "bad --qp")?;
    // x264-parity keyframe model (its defaults: keyint 250, min-keyint 25,
    // scenecut 40): IDRs land at detected scene changes, `--gop` is only the
    // forced-refresh CEILING. The old fixed 30 spent an IDR every second that
    // x264 simply doesn't pay; scene cuts keep seeks/joins sane on real
    // content, and per-GOP threading now parallelizes over scene segments.
    // `--gop 1` still forces all-intra; `--scenecut 0` restores fixed cadence.
    let gop: u32 = opts.get("gop").map_or(Ok(250), |s| s.parse()).map_err(|_| "bad --gop")?;
    let min_keyint: u32 = opts.get("min-keyint").map_or(Ok(25), |s| s.parse()).map_err(|_| "bad --min-keyint")?;
    let scenecut: u32 = opts.get("scenecut").map_or(Ok(40), |s| s.parse()).map_err(|_| "bad --scenecut")?;
    let la_frames: u32 = opts.get("lookahead").map_or(Ok(40), |s| s.parse()).map_err(|_| "bad --lookahead")?;
    let bitrate: u32 = opts.get("bitrate").map_or(Ok(0), |s| s.parse()).map_err(|_| "bad --bitrate")?;
    let fps: f32 = opts.get("fps").map_or(Ok(30.0), |s| s.parse()).map_err(|_| "bad --fps")?;
    let refs: u32 = opts.get("refs").map_or(Ok(3), |s| s.parse()).map_err(|_| "bad --refs")?;
    let satd_q: f64 = opts.get("satd-q").map_or(Ok(0.5), |s| s.parse()).map_err(|_| "bad --satd-q")?;
    // --bframes N = fixed N B-frames; --bframes auto = content-adaptive (code
    // B-frames only where they help; P-only on busy content).
    let (bframes, bframes_adaptive): (u32, bool) = match opts.get("bframes").map(|s| s.as_str()) {
        // x264-parity default (its --bframes default is 3): AUTO — the
        // content-adaptive dispatch (per-GOP bi-residual gate + 1..3 picker),
        // which captures the B win (-19.6% on smooth motion) and codes P-only
        // on the busy content where fixed B loses (+3.6%) — strictly better
        // than x264's flat 3 on that class. `--bframes 0` restores P-only.
        None => (3, true),
        Some("auto") => (3, true), // 3 = the max; the adaptive picker chooses 1..3
        Some(s) => (s.parse().map_err(|_| "bad --bframes")?, false),
    };
    let preset = match opts.get("preset").map(String::as_str) {
        None | Some("fast") => Preset::Fast,
        // "balanced" was in the enum, documented, and NEVER PARSED -- it fell through
        // to Fast, which is why it was usable as a null arm in a speed harness.
        Some("balanced") | Some("medium") => Preset::Balanced,
        Some("quality") | Some("slow") => Preset::Quality,
        Some(o) => return Err(format!("bad --preset {o} (fast|balanced|quality)")),
    };
    // --turbo 1: the SUPERFAST-CLASS shape rung (WHYS-speed-gap H-11/H-12) —
    // the chosen preset at P16x16-only partition shape (splits gated off).
    // Measured fair-run on foreman: 1.81x faster than default quality and
    // still -0.9% BD vs x264 superfast. Composable with any --preset; the
    // further effort cuts (subme/SAD-fp) were measured and REJECTED from this
    // rung. Env twin: RFF_SPLIT_T=10000000 — a flag, not just the env knob, so
    // ARGV-driven harnesses (bench/pinvs.ps1) can differ their arms.
    if opts.get("turbo").map(|s| s == "1" || s == "true").unwrap_or(false) {
        rusty_h264::set_turbo(true);
    }
    let mut cfg = EncoderConfig::new(width, height);
    cfg.qp = qp;
    cfg.gop_size = gop.max(1);
    cfg.min_keyint = min_keyint.max(1);
    cfg.scenecut = scenecut;
    cfg.lookahead = la_frames.max(1);
    cfg.bitrate = bitrate;
    cfg.framerate = fps;
    cfg.num_ref_frames = refs.clamp(1, 16);
    cfg.preset = preset;
    cfg.tune_satd_q = satd_q.clamp(0.0, 1.0);
    cfg.bframes = bframes;
    cfg.bframes_adaptive = bframes_adaptive;
    // Absent flag keeps the calibrated library default (−3); `--iqp-offset 0` opts
    // out (byte-identical to the pre-cascade output).
    cfg.i_qp_offset = opts.get("iqp-offset").map_or(Ok(cfg.i_qp_offset), |s| s.parse()).map_err(|_| "bad --iqp-offset")?;
    cfg.bframe_qp_offset = opts.get("bqp-offset").map_or(Ok(cfg.bframe_qp_offset), |s| s.parse()).map_err(|_| "bad --bqp-offset")?;
    // Absent flag keeps the calibrated library default (1.0, self-limiting); `--aq 0`
    // opts out (uniform QP).
    cfg.aq_strength = opts.get("aq").map_or(Ok(cfg.aq_strength), |s| s.parse()).map_err(|_| "bad --aq")?;
    // --cabac 0|1: CABAC entropy coding (Main profile). Absent = the LIBRARY
    // default (on, unless RUSTY_H264_LEGACY_CAVLC=1) — the CLI silently pinning
    // this to CAVLC while the library shipped CABAC-on is exactly the
    // "CLI defaults ≠ library defaults" drift the Great Gate hygiene batch
    // exists to kill (docs/great-gate.md §3.5), and it made every CLI benchmark
    // without an explicit --cabac 1 measure the wrong entropy coder.
    cfg.cabac = opts.get("cabac").map(|s| s == "1" || s == "true").unwrap_or(cfg.cabac);
    // --transform-8x8 0|1: High-profile 8x8 transform, both entropy coders. Absent =
    // the LIBRARY default (on, like x264); `0` opts out. Forces High profile below.
    cfg.transform_8x8 = opts
        .get("transform-8x8")
        .map(|s| s == "1" || s == "true")
        .unwrap_or(cfg.transform_8x8);
    // --sub8x8 1/0: P_8x8 sub-partition motion (four 8x8 MVs per MB, per-MB RD).
    // DEFAULT-ON for --preset quality; --sub8x8 0 forces off, 1 forces on. Absent
    // (None) follows the preset.
    cfg.sub_8x8 = opts.get("sub8x8").map(|s| s == "1" || s == "true");
    // --me-wide 1/0: adaptive wide ME grid on flat blocks (fixes the diamond's
    // flat-surface stall; big win on smooth content). DEFAULT-ON for --preset
    // quality; pass --me-wide 0 to force it off, --me-wide 1 to force on. Absent
    // (None) follows the preset.
    cfg.me_wide = opts.get("me-wide").map(|s| s == "1" || s == "true");
    // --sub8 0|1 / --sub8-rd 0|1 (Great Gate P3.3, opt-in): the sub-8x8 split
    // search and its RD pricing. Flags rather than env so the ONE compliant
    // timing harness (bench/pinvs.ps1) can differ the two arms by ARGV —
    // Start-Process inherits the parent environment, so an env-only knob makes
    // both arms identical and the harness prints a confident 1.000x.
    cfg.tune_sub8x8_split = opts.get("sub8").map(|s| s == "1" || s == "true").unwrap_or(cfg.tune_sub8x8_split);
    // --sub8-minpay N: online split-payoff census (see mb16 `sub8_pay_cfg`).
    // A CLI flag, not just the env knob, so bench/pinvs.ps1 can differ the arms
    // by ARGV — Start-Process inherits the parent env, which would make both
    // arms identical and print a confident 1.000x.
    if let Some(v) = opts.get("sub8-minpay") {
        std::env::set_var("RFF_SUB8_MINPAY", v);
    }
    cfg.tune_intra_rd = opts.get("intra-rd").map(|s| s == "1" || s == "true").unwrap_or(cfg.tune_intra_rd);
    cfg.tune_sub8_rd = opts.get("sub8-rd").map(|s| s == "1" || s == "true").unwrap_or(cfg.tune_sub8_rd);
    cfg.cabac_init_idc = opts.get("cabac-init").map_or(Ok(0), |s| s.parse()).map_err(|_| "bad --cabac-init")?;
    cfg.cabac_lambda_scale = opts.get("cabac-lambda").map_or(Ok(1.0), |s| s.parse()).map_err(|_| "bad --cabac-lambda")?;
    cfg.cabac_dz_div = opts.get("cabac-dz").map_or(Ok(0), |s| s.parse()).map_err(|_| "bad --cabac-dz")?;
    cfg.cabac_rdoq = opts.get("cabac-rdoq").map_or(Ok(cfg.cabac_rdoq), |s| s.parse()).map_err(|_| "bad --cabac-rdoq")?;
    // P/B trellis strengths were reachable only by a library caller, so their
    // "BD-gate pending" note could not be discharged from the CLI at all. Exposed so
    // the gate can actually be run: B frames own 49-85% of the inter rate excess on
    // every content class measured (docs/WHYS-p-frames.md D2b).
    cfg.cabac_rdoq_p = opts.get("cabac-rdoq-p").map_or(Ok(cfg.cabac_rdoq_p), |s| s.parse()).map_err(|_| "bad --cabac-rdoq-p")?;
    cfg.cabac_rdoq_b = opts.get("cabac-rdoq-b").map_or(Ok(cfg.cabac_rdoq_b), |s| s.parse()).map_err(|_| "bad --cabac-rdoq-b")?;
    // --mbtree 1: macroblock-tree lookahead temporal AQ (CQP, CAVLC). Routes through
    // encode_all (needs the GOP's future frames). --mbtree-strength X tunes it.
    cfg.mbtree = opts.get("mbtree").map(|s| s == "1" || s == "true").unwrap_or(cfg.mbtree);
    cfg.mbtree_strength = opts.get("mbtree-strength").map_or(Ok(cfg.mbtree_strength), |s| s.parse()).map_err(|_| "bad --mbtree-strength")?;
    // --mbtree-lookahead full|hybrid|half: mb-tree lookahead ME resolution. Absent →
    // the library default (half-res = fastest); `hybrid` recovers full-res quality.
    if let Some(m) = opts.get("mbtree-lookahead") {
        cfg.mbtree_lookahead = match m.as_str() {
            "full" => rusty_h264::LookaheadMode::FullRes,
            "hybrid" => rusty_h264::LookaheadMode::Hybrid,
            "half" => rusty_h264::LookaheadMode::HalfRes,
            other => return Err(format!("bad --mbtree-lookahead {other} (full|hybrid|half)")),
        };
    }
    if bframes > 0 || cfg.cabac {
        cfg.profile = rusty_h264::Profile::Main; // B / CABAC are illegal in Baseline
    }
    if cfg.transform_8x8 {
        cfg.profile = rusty_h264::Profile::High; // 8x8 transform requires High profile
    }

    let frame_size = width * height * 3 / 2;
    let in_path = req(&opts, "in")?;
    let file_len = std::fs::metadata(in_path).map_err(|e| format!("stat input: {e}"))? .len() as usize;
    if frame_size == 0 || file_len % frame_size != 0 {
        return Err(format!(
            "input size {file_len} is not a multiple of one I420 frame ({frame_size} bytes)"
        ));
    }
    let n = file_len / frame_size;

    // Streaming GOP pipeline (constant QP): read each GOP's frames off the file and
    // hand them to a worker thread immediately, overlapping I/O with encoding — the
    // same per-GOP fresh-Encoder scheme as `encode_all`, so the output is
    // byte-identical to it (and to sequential encoding). Rate control threads QP
    // state across frames, so that path stays sequential via `encode_all`.
    let single = std::env::var("RUSTY_THREADS").ok().as_deref() == Some("1");
    let ys = width * height;
    let cs = (width / 2) * (height / 2);
    // Streaming encode, no whole-file buffer and no per-frame allocations: each
    // path reads I420 planes straight into a REUSED YuvFrame and encodes it.
    // `init_from_env` existed but NOTHING CALLED IT, so RFF_BITACCT switched on a
    // collector that was never armed and `dump` printed zeros -- an instrument that
    // was present, documented, and silently unreadable.
    rusty_h264::bitacct::init_from_env();
    let out: Vec<u8> = if bframes > 0 || cfg.mbtree {
        // B-frames AND mb-tree need the whole clip in memory: the reorder pipeline
        // codes a future anchor before its B's; mb-tree runs a per-GOP lookahead over
        // the source frames. Both go through `encode_all`. AUs come back in coding
        // order; the decoder reorders to display order by POC.
        use std::io::Read;
        let mut file = std::io::BufReader::new(
            std::fs::File::open(in_path).map_err(|e| format!("open input: {e}"))?,
        );
        let mut all = Vec::with_capacity(n);
        for _ in 0..n {
            let mut fr = YuvFrame { width, height, y: vec![0u8; ys], u: vec![0u8; cs], v: vec![0u8; cs] };
            file.read_exact(&mut fr.y).map_err(|e| format!("read: {e}"))?;
            file.read_exact(&mut fr.u).map_err(|e| format!("read: {e}"))?;
            file.read_exact(&mut fr.v).map_err(|e| format!("read: {e}"))?;
            all.push(fr);
        }
        let enc = Encoder::new(cfg.clone()).map_err(|e| e.to_string())?;
        enc.encode_all(&all).map_err(|e| e.to_string())?.concat()
    } else if bitrate == 0 && !single {
        // Parallel: one worker per GOP; each opens its own handle, seeks to its
        // GOP and streams frames. Same per-GOP fresh-Encoder scheme as
        // `encode_all` => output byte-identical to it (and to sequential).
        use std::io::{Read, Seek, SeekFrom};
        let gop_len = cfg.gop_size.max(1) as usize;
        let n_gops = n.div_ceil(gop_len);
        let cfg_ref = &cfg;
        let mut parts: Vec<Option<Vec<u8>>> = (0..n_gops).map(|_| None).collect();
        std::thread::scope(|sc| -> Result<(), String> {
            let mut handles = Vec::new();
            for g in 0..n_gops {
                handles.push(sc.spawn(move || -> Result<Vec<u8>, String> {
                    let frames_in_gop = gop_len.min(n - g * gop_len);
                    let mut file =
                        std::fs::File::open(in_path).map_err(|e| format!("open input: {e}"))?;
                    file.seek(SeekFrom::Start((g * gop_len * frame_size) as u64))
                        .map_err(|e| format!("seek: {e}"))?;
                    let mut file = std::io::BufReader::with_capacity(1 << 20, file);
                    let mut fr = YuvFrame {
                        width,
                        height,
                        y: vec![0u8; ys],
                        u: vec![0u8; cs],
                        v: vec![0u8; cs],
                    };
                    let mut enc = Encoder::new(cfg_ref.clone()).map_err(|e| e.to_string())?;
                    let mut bytes = Vec::new();
                    for _ in 0..frames_in_gop {
                        file.read_exact(&mut fr.y).map_err(|e| format!("read: {e}"))?;
                        file.read_exact(&mut fr.u).map_err(|e| format!("read: {e}"))?;
                        file.read_exact(&mut fr.v).map_err(|e| format!("read: {e}"))?;
                        bytes.extend_from_slice(&enc.encode(&fr));
                    }
                    bytes.extend_from_slice(&enc.flush()); // lookahead tail
                    Ok(bytes)
                }));
            }
            for (g, h) in handles.into_iter().enumerate() {
                parts[g] = Some(h.join().map_err(|_| "encoder thread panicked".to_string())??);
            }
            Ok(())
        })?;
        parts.into_iter().flatten().flatten().collect()
    } else if bitrate == 0 {
        // Sequential (RUSTY_THREADS=1): same streaming loop on one thread.
        use std::io::Read;
        let mut file = std::io::BufReader::with_capacity(
            1 << 20,
            std::fs::File::open(in_path).map_err(|e| format!("open input: {e}"))?,
        );
        let gop_len = cfg.gop_size.max(1) as usize;
        let mut fr = YuvFrame {
            width,
            height,
            y: vec![0u8; ys],
            u: vec![0u8; cs],
            v: vec![0u8; cs],
        };
        let mut bytes = Vec::new();
        let mut enc = Encoder::new(cfg.clone()).map_err(|e| e.to_string())?;
        for i in 0..n {
            if i % gop_len == 0 && i > 0 {
                enc = Encoder::new(cfg.clone()).map_err(|e| e.to_string())?; // fresh per GOP == encode_all
            }
            file.read_exact(&mut fr.y).map_err(|e| format!("read: {e}"))?;
            file.read_exact(&mut fr.u).map_err(|e| format!("read: {e}"))?;
            file.read_exact(&mut fr.v).map_err(|e| format!("read: {e}"))?;
            bytes.extend_from_slice(&enc.encode(&fr));
        }
        bytes.extend_from_slice(&enc.flush()); // lookahead tail
        bytes
    } else {
        // Rate control threads state across frames: sequential, streaming.
        use std::io::Read;
        let mut file = std::io::BufReader::with_capacity(
            1 << 20,
            std::fs::File::open(in_path).map_err(|e| format!("open input: {e}"))?,
        );
        let mut fr = YuvFrame {
            width,
            height,
            y: vec![0u8; ys],
            u: vec![0u8; cs],
            v: vec![0u8; cs],
        };
        let mut bytes = Vec::new();
        let mut enc = Encoder::new(cfg).map_err(|e| e.to_string())?;
        for _ in 0..n {
            file.read_exact(&mut fr.y).map_err(|e| format!("read: {e}"))?;
            file.read_exact(&mut fr.u).map_err(|e| format!("read: {e}"))?;
            file.read_exact(&mut fr.v).map_err(|e| format!("read: {e}"))?;
            bytes.extend_from_slice(&enc.encode(&fr));
        }
        bytes.extend_from_slice(&enc.flush()); // lookahead tail
        bytes
    };
    std::fs::write(req(&opts, "out")?, &out).map_err(|e| format!("write output: {e}"))?;
    eprintln!("encoded {n} frame(s) -> {} bytes", out.len());
    // BIT ACCOUNTANT tap. `RFF_BITACCT=1` already switches collection on inside the
    // encoder, but nothing called `dump`, so the buckets were counted and thrown away
    // -- the instrument was present and unreadable. Report from the CLI so the split
    // can be taken on the SAME flags a comparison is being judged on.
    // Same wiring gap as the bit accountant: `RFF_BSTATS` armed the counters but
    // `dump()` was only ever called from an example, so the census was collected and
    // discarded. Two instruments in one file, both present and both unreadable.
    if std::env::var_os("RFF_BSTATS").is_some() {
        rusty_h264::bstats_dump();
    }
    if std::env::var("RFF_BITACCT").map(|v| v != "0").unwrap_or(false) {
        let mbs = width.div_ceil(16) as u64 * height.div_ceil(16) as u64 * n as u64;
        rusty_h264::bitacct::dump("encode", mbs);
    }
    // Liveness tap for the refit harnesses: `gate,fired,seen` for this exact
    // encode, from the same process and the same flags the harness is judging.
    // No-op unless RFF_CENSUS_CSV is set.
    rusty_h264::gate_census_dump_csv();
    Ok(())
}

fn cmd_decode(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args)?;
    let input = std::fs::read(req(&opts, "in")?).map_err(|e| format!("read input: {e}"))?;
    let mut dec = Decoder::new();
    // One call: access-unit split, multi-slice assembly, and display-order output.
    let frames = dec.decode_stream(&input).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for f in &frames {
        out.extend_from_slice(&f.y);
        out.extend_from_slice(&f.u);
        out.extend_from_slice(&f.v);
    }
    std::fs::write(req(&opts, "out")?, &out).map_err(|e| format!("write output: {e}"))?;
    eprintln!("decoded {} frame(s) -> {} bytes", frames.len(), out.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    //! The CLI's own logic is argv parsing; everything else is the library
    //! crates, whose suites run on their own (including under Miri, H-23).
    //! These tests give this binary a suite of its own: the parser's error
    //! paths (the only CLI code that handles bytes it did not produce) and one
    //! in-memory decode through the exact call `cmd_decode` makes.
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parse_opts_reads_flag_value_pairs() {
        let m = parse_opts(&s(&["--width", "16", "--in", "a.264"])).unwrap();
        assert_eq!(m.get("width").map(String::as_str), Some("16"));
        assert_eq!(req(&m, "in").unwrap(), "a.264");
        assert!(req(&m, "out").is_err());
    }

    #[test]
    fn parse_opts_rejects_a_bare_word_and_a_missing_value() {
        assert!(parse_opts(&s(&["width", "16"])).is_err());
        assert!(parse_opts(&s(&["--width"])).is_err());
        assert!(parse_opts(&[]).unwrap().is_empty());
    }

    #[test]
    fn hostile_input_is_an_error_not_a_panic() {
        // cmd_decode hands the whole file to decode_stream; garbage must come
        // back as Err/Ok, never an unwind.
        let mut dec = Decoder::new();
        let junk: Vec<u8> = (0u32..512).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let _ = dec.decode_stream(&junk);
        let _ = dec.decode_stream(&[0, 0, 0, 1, 0x67, 0xff, 0xff]);
    }

    #[test]
    fn encode_then_decode_round_trips_one_frame() {
        let (w, h) = (16usize, 16usize);
        let mut f = YuvFrame {
            width: w,
            height: h,
            y: vec![0; w * h],
            u: vec![128; w * h / 4],
            v: vec![128; w * h / 4],
        };
        for (i, p) in f.y.iter_mut().enumerate() {
            *p = (i * 7 % 251) as u8;
        }
        let mut cfg = EncoderConfig::new(w, h);
        cfg.qp = 20;
        let mut enc = Encoder::new(cfg).unwrap();
        // The default config carries a lookahead, so encode() may buffer;
        // flush() completes the stream (the facade's documented contract).
        let mut au = enc.encode(&f);
        au.extend_from_slice(&enc.flush());
        let frames = Decoder::new().decode_stream(&au).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!((frames[0].width, frames[0].height), (w, h));
    }
}
