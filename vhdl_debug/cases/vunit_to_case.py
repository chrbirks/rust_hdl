#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this file,
# You can obtain one at http://mozilla.org/MPL/2.0/.
#
# Copyright (c) 2026, chrbirks
"""Turn tests of a VUnit run.py into a debugger case (see FORMAT.md).

  vunit_to_case.py RUN_PY --out CASE_DIR --fail TEST [--pass PATTERN ...] [--id ID] [-- run.py args]

TEST and PATTERN are VUnit test names (fnmatch patterns allowed for --pass).
Copies only the files the selected benches depend on into CASE_DIR/src.
"""

import argparse
import fnmatch
import os
import re
import runpy
import shutil
import sys
from pathlib import Path

FRAMEWORK_LIBS = {"vunit_lib", "osvvm", "uvvm_util", "uvvm_vvc_framework", "bitvis_vip_scoreboard"}


def role_of(path, lib):
    if lib.lower() in FRAMEWORK_LIBS or lib.lower().startswith(("uvvm", "bitvis", "osvvm")):
        return "framework"
    p = path.lower()
    if re.search(r"(^|/)(test|tests|tb|testbench|sim|verif)(/|$)", p) or re.search(r"_tb\b|tb_", Path(p).stem):
        return "testbench"
    return "design"


def project_root(run_py):
    d = run_py.parent
    while d != d.parent:
        if (d / ".git").exists():
            return d
        d = d.parent
    return run_py.parent.parent


def q(s):
    return '"' + str(s).replace("\\", "\\\\").replace('"', '\\"') + '"'


def main():
    argv = sys.argv[1:]
    rest = []
    if "--" in argv:
        i = argv.index("--")
        argv, rest = argv[:i], argv[i + 1:]
    ap = argparse.ArgumentParser()
    ap.add_argument("run_py")
    ap.add_argument("--out", required=True)
    ap.add_argument("--fail", required=True)
    ap.add_argument("--pass", dest="passing", action="append", default=[])
    ap.add_argument("--id")
    ap.add_argument("--simulator", default="nvc")
    ap.add_argument("--standard", default="2008")
    a = ap.parse_args(argv)

    import vunit.ui

    run_py = Path(a.run_py).resolve()
    out = Path(a.out).resolve()

    def export(self, _json):
        want = [a.fail] + a.passing
        selected = []
        for suite in self._create_tests(simulator_if=None):
            confs = getattr(suite, "test_configuration", None) or {n: suite._configuration for n in suite.test_names}
            for name in suite.test_names:
                if any(fnmatch.fnmatchcase(name, w) for w in want):
                    selected.append((name, confs[name], suite.file_name))
        # A pattern is fine if it names exactly one test.
        fails = [n for n, _, _ in selected if fnmatch.fnmatchcase(n, a.fail)]
        if len(fails) != 1:
            # VUnit swallows SystemExit here, so report and leave directly.
            print(f"--fail {a.fail} matches {len(fails)} tests, need exactly one", file=sys.stderr)
            os._exit(2)
        a.fail = fails[0]
        tb_files = sorted({f for _, _, f in selected})
        srcs = [s for f in tb_files for s in self.get_source_files(f)]
        order = self.get_implementation_subset(srcs)
        order = self.get_compile_order(order)
        root = project_root(run_py)
        ext = {}
        for src in order:
            p = Path(src.name).resolve()
            if not p.is_relative_to(root):
                ext.setdefault(src.library.name, []).append(str(p.parent))
        ext_root = {lib: Path(os.path.commonpath(ds)) for lib, ds in ext.items()}
        (out / "src").mkdir(parents=True, exist_ok=True)
        lines = [f"id = {q(a.id or out.name)}", f"simulator = {q(a.simulator)}", f"standard = {q(a.standard)}", ""]
        for src in order:
            p = Path(src.name).resolve()
            if p.is_relative_to(root):
                rel = Path("src") / p.relative_to(root)
            else:
                rel = Path("ext") / src.library.name / p.relative_to(ext_root[src.library.name])
            dst = out / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(p, dst)
            lines += ["[[file]]", f"library = {q(src.library.name)}", f"path = {q(str(rel))}",
                      f"role = {q(role_of(str(rel), src.library.name))}", ""]
        for name, conf, fname in selected:
            gen = {k: v for k, v in conf.generics.items() if k != "runner_cfg"}
            parts = name.split(".")
            tc = None if parts[-1] == "all" else parts[-1]
            lines += ["[[test]]", f"name = {q(name)}", f"library = {q(conf.library_name)}",
                      f"top = {q(conf.design_unit_name)}"]
            if gen:
                lines.append("generics = { " + ", ".join(f"{k} = {q(v)}" for k, v in gen.items()) + " }")
            if tc is not None or "runner_cfg" in conf.generic_names:
                lines.append(f"vunit = {q(tc or '')}")
            lines += [f"expect = {q('fail' if name == a.fail else 'pass')}", ""]
        (out / "case.toml").write_text("\n".join(lines))
        print(f"wrote {out}/case.toml: {len(order)} files, {len(selected)} tests")
        return True

    vunit.ui.VUnit._main_export_json = export
    sys.argv = [str(run_py), "--export-json", "unused.json"] + rest
    os.chdir(run_py.parent)
    sys.path.insert(0, str(run_py.parent))
    try:
        runpy.run_path(str(run_py), run_name="__main__")
    except SystemExit as e:
        if e.code not in (0, None, True):
            raise


if __name__ == "__main__":
    main()
