#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this file,
# You can obtain one at http://mozilla.org/MPL/2.0/.
#
# Copyright (c) 2026, chrbirks
"""Turns an NVC VCD (--format=vcd --dump-arrays) into a probe CSV.

One row per rising edge of the clock with every signal below a scope as it
was just before the edge, named as `vhdl-debug replay` names them
(`r.cnt`, `g_mac(3).i_coef.x`, `mem(2)`).
"""

import argparse
import re
import sys


def vhdl_name(scopes, var):
    # "chcnt[3][0:0]" -> "chcnt(3)"; a trailing [a:b] is the bit range.
    var = re.sub(r"\[\d+:\d+\]$", "", var)
    var = re.sub(r"\[([^\]:]+)\]", r"(\1)", var)
    return ".".join(scopes + [var])


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("vcd")
    ap.add_argument("--scope", required=True, help="e.g. tb.i_dut")
    ap.add_argument("--clock", required=True, help="e.g. tb.clk")
    ap.add_argument("-o", "--out", required=True)
    args = ap.parse_args()

    want = args.scope.lower().split(".")
    clk_path = args.clock.lower().split(".")
    stack = []
    cols = {}  # id -> list of names
    widths = {}
    clock_id = None
    f = open(args.vcd)
    for line in f:
        t = line.split()
        if not t:
            continue
        if t[0] == "$scope":
            stack.append(t[2].lower())
        elif t[0] == "$upscope":
            stack.pop()
        elif t[0] == "$var":
            kind, width, ident, name = t[1], int(t[2]), t[3], t[4].lower()
            path = stack + [re.sub(r"\[.*$", "", name)]
            if path == clk_path:
                clock_id = ident
            # NVC gives a scalar port connected to one element of a vector
            # the identifier and width of the whole vector: skip it.
            if kind == "logic" and width > 1 and not name.endswith("]"):
                continue
            if stack[: len(want)] == want:
                cols.setdefault(ident, []).append(vhdl_name(stack[len(want):], name))
                widths[ident] = (kind, width)
        elif t[0] == "$enddefinitions":
            break
    if clock_id is None:
        sys.exit(f"clock {args.clock} not in {args.vcd}")
    names = [(n, i) for i, ns in cols.items() for n in ns]
    names.sort()
    val = {i: "X" for i in cols}
    clk = "0"
    rows = []
    pending = []

    def flush():
        nonlocal clk
        rise = any(i == clock_id and v == "1" for i, v in pending) and clk == "0"
        if rise:
            rows.append([val[i] for _, i in names])
        for i, v in pending:
            if i == clock_id:
                clk = v
            if i in val:
                val[i] = v
        pending.clear()

    for line in f:
        line = line.strip()
        if not line or line.startswith("$"):
            continue
        c = line[0]
        if c == "#":
            flush()
        elif c in "bBrR":
            v, i = line[1:].split()
            pending.append((i, v))
        elif c in "sS":
            v, i = line[1:].split()
            pending.append((i, v))
        else:
            pending.append((line[1:], c))
    flush()

    def fmt(i, v):
        kind, width = widths[i]
        if kind in ("logic", "wire", "reg", "integer") and width > 0:
            return v.upper().rjust(width, "0" if v[0] in "01" else v[0].upper())
        return v

    with open(args.out, "w") as o:
        o.write(",".join(n for n, _ in names) + "\n")
        for r in rows:
            o.write(",".join(fmt(i, v) for (n, i), v in zip(names, r)) + "\n")


if __name__ == "__main__":
    main()
