#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this file,
# You can obtain one at http://mozilla.org/MPL/2.0/.
#
# Copyright (c) 2026, chrbirks
"""Reference runner for debugger cases (see FORMAT.md)."""

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path


def encode_dict(d):
    def esc(v):
        return v.replace(":", "::").replace(",", ",,")

    return ",".join(f"{esc(k)} : {esc(str(d[k]).lower() if isinstance(d[k], bool) else str(d[k]))}" for k in sorted(d))


def load(case_dir, extra):
    case = tomllib.loads((case_dir / "case.toml").read_text())
    files = [dict(f, path=str((case_dir / f["path"]).resolve())) for f in case.get("file", [])]
    tests = list(case.get("test", []))
    for e in extra:
        e = Path(e).resolve()
        x = tomllib.loads(e.read_text())
        files += [dict(f, path=str((e.parent / f["path"]).resolve())) for f in x.get("file", [])]
        tests += x.get("test", [])
    return case, files, tests


def compile_all(sim, std, files, work):
    libs = {}
    work.mkdir(parents=True, exist_ok=True)
    for f in files:
        libs.setdefault(f["library"], work / f["library"])
    for f in files:
        if sim == "nvc":
            cmd = ["nvc", f"--std={std}", "-M", "256m", "-L", str(work)]
            cmd += [f"--work={f['library']}:{libs[f['library']]}", "-a", "--relaxed", f["path"]]
        else:
            libs[f["library"]].mkdir(parents=True, exist_ok=True)
            cmd = ["ghdl", "-a", f"--std={std[-2:]}", "-frelaxed", f"--work={f['library']}",
                   f"--workdir={libs[f['library']]}"] + [f"-P{p}" for p in libs.values()] + [f["path"]]
        r = subprocess.run(cmd, capture_output=True, text=True)
        if r.returncode != 0:
            return False, r.stdout + r.stderr
    return True, ""


def run_test(sim, std, files, t, work, case_dir):
    libs = {f["library"]: work / f["library"] for f in files}
    out = work / "out" / t["name"].replace("/", "_")
    out.mkdir(parents=True, exist_ok=True)
    generics = dict(t.get("generics", {}))
    if "vunit" in t:
        generics["runner_cfg"] = encode_dict({
            "enabled_test_cases": t["vunit"].replace(",", ",,"),
            "use_color": False,
            "output path": str(out) + "/",
            "active python runner": True,
            "tb path": str(case_dir) + "/",
            "seed": "0123456789abcdef",
        })
    lib = t["library"]
    if sim == "nvc":
        cmd = ["nvc", f"--std={std}", "-M", "256m", "-H", "1g", "-L", str(work),
               f"--work={lib}:{libs[lib]}", "-e", "--jit", "--no-save"]
        cmd += [f"-g{k}={v}" for k, v in generics.items()] + [t["top"], "-r", "--exit-severity=error"]
    else:
        cmd = ["ghdl", "--elab-run", f"--std={std[-2:]}", "-frelaxed", f"--work={lib}",
               f"--workdir={libs[lib]}"] + [f"-P{p}" for p in libs.values()] + [t["top"]]
        cmd += [f"-g{k}={v}" for k, v in generics.items()] + ["--assert-level=error"]
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, cwd=out, timeout=t.get("timeout_s", 300))
        log = r.stdout + r.stderr
        ok = r.returncode == 0
    except subprocess.TimeoutExpired:
        return False, "timeout"
    if "vunit" in t:
        res = out / "vunit_results"
        ok = res.exists() and "test_suite_done" in res.read_text()
    return ok, log


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("case")
    ap.add_argument("--test", action="append", help="test name (default: all)")
    ap.add_argument("--overlay", help="directory whose files replace case files (same relative paths)")
    ap.add_argument("--extra", action="append", default=[], help="extra toml with [[file]]/[[test]] (hidden tests)")
    ap.add_argument("--simulator", help="override case simulator")
    ap.add_argument("-v", "--verbose", action="store_true")
    a = ap.parse_args()
    src = Path(a.case).resolve()
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        case_dir = src
        if a.overlay:
            case_dir = tmp / "case"
            shutil.copytree(src, case_dir)
            shutil.copytree(a.overlay, case_dir, dirs_exist_ok=True)
        case, files, tests = load(case_dir, a.extra)
        sim = a.simulator or case.get("simulator", "nvc")
        std = case.get("standard", "2008")
        ok, log = compile_all(sim, std, files, tmp / "work")
        if not ok:
            print("COMPILE_ERROR")
            print(log)
            return 2
        bad = 0
        for t in tests:
            if a.test and t["name"] not in a.test:
                continue
            passed, log = run_test(sim, std, files, t, tmp / "work", case_dir)
            print(f"{'PASS' if passed else 'FAIL'} {t['name']} (expect {t.get('expect', 'pass')})")
            if a.verbose or not passed:
                lines = log.splitlines()
                if len(lines) > 60:
                    lines = lines[:20] + [f"... {len(lines) - 60} lines ..."] + lines[-40:]
                sys.stdout.write("".join("    " + l + "\n" for l in lines))
            bad += (not passed) != (t.get("expect", "pass") == "fail")
        return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
