#!/usr/bin/env bash
# Render (or, with --check, verify) every README's hardening block from its
# plan file. One script for developers and CI, so the two cannot disagree.
#
# The PUBLISHED crates' READMEs are also their crates.io pages (the "mirror" in
# each plan header), and relative links do not resolve on crates.io, so those
# blocks link to the plan on GitHub by absolute URL. The root and video-tests
# READMEs are only read on GitHub and keep relative links.
#
#     tools/render_hardening_all.sh          # write
#     tools/render_hardening_all.sh --check  # exit 1 if any block is stale
set -euo pipefail
cd "$(dirname "$0")/.."
check="${1:-}"
r() { python3 tools/render_hardening_table.py "$@" ${check:+--check}; }
base="https://github.com/Remade-With-Rust/rusty_h264/blob/main"
r --plan docs/plans/use-protection-please.md --readme README.md
r --plan video-tests/docs/plans/use-protection-please.md --readme video-tests/README.md
for c in rusty_h264 rusty_h264-common rusty_h264-decoder rusty_h264-encoder rusty_h264-accel rusty_h264-cli; do
  r --plan "crates/$c/docs/plans/use-protection-please.md" --readme "crates/$c/README.md" \
    --link "$base/crates/$c/docs/plans/use-protection-please.md"
done
