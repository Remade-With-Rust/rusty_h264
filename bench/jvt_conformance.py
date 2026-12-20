#!/usr/bin/env python3
"""Run the decoder over the official JVT-AVC_V1 conformance suite.

Uses Fluster's stream list and reference MD5s (the MD5 of the decoded I420 output
in display order). Streams are downloaded once, checked against the list's
checksums and kept.

    cargo build --release -p rusty_h264-decoder --example decode_bench
    python bench/jvt_conformance.py target/release/examples/decode_bench [streams-dir]

Every stream must match or be REFUSED (`Unsupported`): wrong pictures, any other
error or a panic fail the run. `UNSUPPORTED` below is the list of refused
features, so a stream that starts being refused for a new reason shows up too.
"""
import collections
import concurrent.futures as cf
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import urllib.request
import zipfile

LIST = (
    "https://raw.githubusercontent.com/fluendo/fluster/"
    "4deabd8d4c7dbce0d02c0995bda4597211c1b8aa/test_suites/h.264/JVT-AVC_V1.json"
)
UNSUPPORTED = (
    "interlace / field coding (MBAFF)",
    "interlace / field coding (field picture)",
    "slice groups (FMO)",
    "SP/SI slices",
    "explicit B weighted prediction",
)


def get(url):
    with urllib.request.urlopen(url, timeout=120) as r:
        return r.read()


def fetch(v, where):
    path = os.path.join(where, v["name"] + ".264")
    if not os.path.exists(path):
        z = get(v["source"])
        if hashlib.md5(z).hexdigest() != v["source_checksum"]:
            raise SystemExit(f"{v['name']}: checksum of the download differs")
        data = zipfile.ZipFile(io.BytesIO(z)).read(v["input_file"])
        with open(path + ".part", "wb") as f:
            f.write(data)
        os.replace(path + ".part", path)
    return path


def check(exe, v, stream):
    with tempfile.TemporaryDirectory() as tmp:
        out = os.path.join(tmp, "out.yuv")
        p = subprocess.run([exe, stream, "1", "out=" + out], capture_output=True, text=True)
        if p.returncode:
            m = re.search(r'Unsupported\("([^"]*)"\)', p.stderr)
            if m and m.group(1) in UNSUPPORTED:
                return "unsupported", m.group(1)
            return "FAILED", (p.stderr.strip().splitlines() or ["no output"])[-1]
        h = hashlib.md5()
        with open(out, "rb") as f:
            while chunk := f.read(1 << 20):
                h.update(chunk)
    return ("match", "") if h.hexdigest() == v["result"] else ("WRONG", h.hexdigest())


def main():
    if len(sys.argv) < 2:
        raise SystemExit(__doc__)
    exe = os.path.abspath(sys.argv[1])
    where = sys.argv[2] if len(sys.argv) > 2 else "_jvt"
    os.makedirs(where, exist_ok=True)
    vectors = json.loads(get(LIST))["test_vectors"]
    with cf.ThreadPoolExecutor(4) as pool:
        streams = list(pool.map(lambda v: fetch(v, where), vectors))
        results = list(pool.map(lambda a: check(exe, *a), zip(vectors, streams)))
    for v, (kind, detail) in zip(vectors, results):
        if kind in ("WRONG", "FAILED"):
            print(f"{kind:8} {v['name']}: {detail}")
    for why, n in collections.Counter(d for k, d in results if k == "unsupported").most_common():
        print(f"unsupported {n:3}  {why}")
    n = collections.Counter(k for k, _ in results)
    print(f"{n['match']} match, {n['unsupported']} unsupported, {n['WRONG']} wrong, "
          f"{n['FAILED']} failed, of {len(results)}")
    sys.exit(1 if n["WRONG"] or n["FAILED"] else 0)


if __name__ == "__main__":
    main()
