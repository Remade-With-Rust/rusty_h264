#!/usr/bin/env python3
"""Rewrite the headers of an x264 CAVLC stream to use tools x264 does not emit.

    python bench/rewrite_headers.py fields    in.264 out.264
    python bench/rewrite_headers.py paff      frames.264 fields.264 out.264
    python bench/rewrite_headers.py weightedb in.264 out.264
    python bench/rewrite_headers.py crqp      in.264 out.264

fields     Every picture becomes one field, in pairs: twice the height, half the
           frame_num. Needs `keyint=infinite:bframes=0:cabac=0:weightp=0`.
paff       A stream of frames, then one like for `fields` of half the height whose
           pictures become fields that go on referring to those frames. Both as for
           `fields`, the first with `fake-interlaced=1`, equal otherwise.
weightedb  Explicit weighted bi-prediction, with a different weight and offset per
           reference and slice. Needs `cabac=0:weightb=0:weightp=0`.
crqp       A Cr QP offset that differs from the Cb one. Needs the High profile.

CAVLC macroblock data does not depend on any of this, so the result is a legal
stream. Its pictures look wrong (the encoder predicted something else) but every
decoder must get the same wrong pictures, which is all a test vector needs. The
vectors in crates/rusty_h264-decoder/tests/conformance.rs were made with it.
"""
import sys


class Bits:
    def __init__(self, data):
        self.s = "".join(f"{b:08b}" for b in data)
        self.p = 0
        self.out = []

    def u(self, n):
        v = self.s[self.p : self.p + n]
        self.p += n
        return int(v, 2) if n else 0

    def ue(self):
        z = self.s.index("1", self.p) - self.p
        self.p += z
        return self.u(z + 1) - 1

    def se(self):
        k = self.ue()
        return (k + 1) // 2 if k & 1 else -(k // 2)

    # copying forms: read, emit unchanged, return the value
    def cu(self, n):
        v = self.u(n)
        self.put(v, n)
        return v

    def cue(self):
        v = self.ue()
        self.pue(v)
        return v

    def cse(self):
        v = self.se()
        self.pse(v)
        return v

    def put(self, v, n):
        if n:
            self.out.append(f"{v:0{n}b}")

    def pue(self, v):
        b = f"{v + 1:b}"
        self.out.append("0" * (len(b) - 1) + b)

    def pse(self, v):
        self.pue(2 * v - 1 if v > 0 else -2 * v)

    def rest(self):
        """The output followed by everything not read yet, without its stop bit."""
        body = "".join(self.out) + self.s[self.p : self.s.rindex("1")]
        body += "1"
        body += "0" * (-len(body) % 8)
        return bytes(int(body[i : i + 8], 2) for i in range(0, len(body), 8))


def unescape(b):
    out, z = bytearray(), 0
    for x in b:
        if z >= 2 and x == 3:
            z = 0
            continue
        out.append(x)
        z = z + 1 if x == 0 else 0
    return bytes(out)


def escape(b):
    out, z = bytearray(), 0
    for x in b:
        if z >= 2 and x <= 3:
            out.append(3)
            z = 0
        out.append(x)
        z = z + 1 if x == 0 else 0
    return bytes(out)


def nals(s):
    at, i = [], s.find(b"\0\0\1")
    while i >= 0:
        at.append(i + 3)
        i = s.find(b"\0\0\1", i + 3)
    for a, b in zip(at, at[1:] + [len(s) + 3]):
        yield s[a : b - 3].rstrip(b"\0") if b <= len(s) else s[a:]


def main():
    mode, *src, dst = sys.argv[1:]
    sps, pps, out, pics = {}, {}, bytearray(), -1
    if mode == "paff":
        # Frames pass through; fields continue their count in pairs.
        for n in nals(open(src[0], "rb").read()):
            if n[0] & 31 != 6:
                out += b"\0\0\0\1" + n
                pics += 2 * (n[0] & 31 in (1, 5))
    for n in nals(open(src[-1], "rb").read()):
        kind = n[0] & 31
        b = Bits(unescape(n[1:]))
        if kind == 7:
            profile = b.cu(8)
            b.cu(16), b.cue()
            if profile >= 100:
                assert b.cue() == 1
                b.cue(), b.cue(), b.cu(1)
                assert not b.cu(1), "scaling lists"
            sps["fn"] = b.cue() + 4
            sps["poc"] = b.cue()
            assert sps["poc"] != 1
            if sps["poc"] == 0:
                sps["lsb"] = b.cue() + 4
            b.cue(), b.cu(1), b.cue()
            b.cue()  # height in map units: of a field, once frame_mbs_only is 0
            assert b.u(1) == 1, "already interlaced"
            if mode in ("fields", "paff"):
                b.put(0, 1), b.put(0, 1)
                b.u(1), b.put(1, 1)  # direct_8x8_inference
            else:
                b.put(1, 1)
            if mode != "paff":
                out += b"\0\0\0\1" + n[:1] + escape(b.rest())
        elif kind == 8:
            b.cue(), b.cue()
            assert not b.cu(1), "needs CAVLC"
            pps["order"] = b.cu(1)
            b.cue()
            pps["l0"], pps["l1"] = b.cue() + 1, b.cue() + 1
            assert not b.cu(1), "weightp"
            assert b.u(2) == 0, "weightb"
            b.put(1 if mode == "weightedb" else 0, 2)
            b.cse(), b.cse()
            cb = b.cse()
            b.cu(3)
            if mode == "crqp":
                b.cu(1)
                assert not b.cu(1), "scaling lists"
                b.se(), b.pse(cb + 5)
            if mode != "paff":
                out += b"\0\0\0\1" + n[:1] + escape(b.rest())
        elif kind in (1, 5):
            head = n[0]
            first = b.cue() == 0
            pics += first
            typ = b.cue() % 5
            b.cue()
            fn = b.u(sps["fn"])
            if mode in ("fields", "paff"):
                b.put(pics // 2 % (1 << sps["fn"]), sps["fn"])
                b.put(1, 1), b.put(pics & 1, 1)
            else:
                b.put(fn, sps["fn"])
            if kind == 5 and mode == "paff":
                # An ordinary I field: it must not empty the reference buffer.
                assert sps["poc"] == 2
                b.ue(), b.u(2), b.put(0, 1)
                head = head & 0xE0 | 1
            elif kind == 5:
                b.cue()
            if sps["poc"] == 0:
                b.cu(sps["lsb"])
                assert not pps["order"]
            if typ == 1 and mode == "weightedb":
                b.cu(1)
                l = [pps["l0"], pps["l1"]]
                if b.cu(1):
                    l = [b.cue() + 1, b.cue() + 1]
                for _ in l:
                    if b.cu(1):
                        while b.cue() != 3:
                            b.cue()
                b.pue(5), b.pue(4)
                for k, count in enumerate(l):
                    for i in range(count):
                        b.put(1, 1), b.pse(32 + 5 * i - 9 * k + pics % 7), b.pse(3 * k - 2 * i)
                        b.put(i + k & 1, 1)
                        if i + k & 1:
                            b.pse(13), b.pse(-4), b.pse(20), b.pse(6)
            out += b"\0\0\0\1" + bytes([head]) + escape(b.rest())
    open(dst, "wb").write(out)


if __name__ == "__main__":
    main()
