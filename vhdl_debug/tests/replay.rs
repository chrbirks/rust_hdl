// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Replays of small designs: an NVC bench records the inputs and internal
//! probes per clock, `vhdl-debug replay` rebuilds the probes from the inputs.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn have(tool: &str, arg: &str) -> bool {
    Command::new(tool)
        .arg(arg)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn tools() -> bool {
    let ok = have("ghdl", "--version") && have("yosys", "-V") && have("nvc", "--version");
    if !ok {
        eprintln!("skipping replay test: needs ghdl, yosys and nvc");
    }
    ok
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_file() {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

/// Records a run of the design's bench into `rec/` and returns the case dir.
fn record(tmp: &Path, name: &str, sources: &[&str]) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/replay");
    copy_dir(&src.join("common"), &tmp.join("common"));
    let dir = tmp.join(name);
    copy_dir(&src.join(name), &dir);
    std::fs::create_dir_all(dir.join("rec")).unwrap();
    let tb = format!("tb_{name}");
    let out = Command::new("nvc")
        .current_dir(&dir)
        .arg("--std=2008")
        .arg("-a")
        .arg("../common/replay_tb_pkg.vhd")
        .args(sources)
        .arg(format!("{tb}.vhd"))
        .arg("-e")
        .arg(&tb)
        .arg("-r")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "nvc failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

fn replay(dir: &Path) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_vhdl-debug"))
        .arg("replay")
        .arg(dir)
        .arg("--probes")
        .arg(dir.join("rec/probes.csv"))
        .arg("--json")
        .output()
        .unwrap();
    let s: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "bad output ({e}): {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    let p = &s["probes"]["total"];
    assert_eq!(
        p["mismatched"], 0,
        "replay disagrees with a known bit: {s:#}"
    );
    assert!(p["matched"].as_u64().unwrap() > 0);
    assert!(s["probes"]["unknown_columns"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(out.status.success());
    s
}

fn signal<'a>(s: &'a Value, name: &str) -> &'a Value {
    s["probes"]["per_signal"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == name)
        .unwrap()
}

#[test]
fn counter_with_sync_reset() {
    if !tools() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let s = replay(&record(tmp.path(), "counter", &["counter.vhd"]));
    assert_eq!(s["known_at_start"], 0);
    // A load before the reset already makes everything known.
    assert!(s["first_all_known"].as_u64().unwrap() <= 52);
}

#[test]
fn two_process_record_fsm() {
    if !tools() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let s = replay(&record(tmp.path(), "fsm", &["fsm_pkg.vhd", "fsm.vhd"]));
    assert_eq!(s["reset_cycle"], 30);
    assert!(s["first_all_known"].as_u64().unwrap() <= 36);
    assert_eq!(signal(&s, "r.state")["matched"], 2 * 369);
}

#[test]
fn ram_in_generate() {
    if !tools() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let s = replay(&record(
        tmp.path(),
        "ram",
        &["ram_pkg.vhd", "ram_bank.vhd", "ram.vhd"],
    ));
    assert!(s["first_all_known"].is_u64());
    assert_eq!(s["memory_bits"], 256);
    assert_eq!(s["memory_known_at_end"], 256);
    assert_eq!(s["probes"]["total"]["unknown_in_replay"], 0);
}

#[test]
fn no_reset_keeps_bits_unknown() {
    if !tools() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let s = replay(&record(tmp.path(), "noreset", &["noreset.vhd"]));
    assert!(s["first_all_known"].is_null());
    // The register with an initial value is known from the start.
    assert_eq!(signal(&s, "tick_r")["matched"], 3 * 200);
    assert_eq!(signal(&s, "acc_r")["matched"], 0);
    assert!(signal(&s, "sr")["matched"].as_u64().unwrap() > 1000);
}

/// Adds the outputs seen in the probes to the recording, with one wrong
/// value at `bad`, and a symptom there.
fn with_outputs(dir: &Path, bad: usize, expected: &str) -> String {
    let rec = std::fs::read_to_string(dir.join("rec/inputs.csv")).unwrap();
    let probes = std::fs::read_to_string(dir.join("rec/probes.csv")).unwrap();
    let mut out = String::new();
    let mut seen = String::new();
    for (t, (r, p)) in rec.lines().zip(probes.lines()).enumerate() {
        let p: Vec<&str> = p.split(',').collect();
        let mut data = p[9].to_string();
        if t == bad + 1 {
            seen = data.clone();
            data = data.replace('0', "x").replace('1', "0").replace('x', "1");
        }
        out.push_str(&format!("{r},{},{data}\n", p[8]));
    }
    std::fs::write(dir.join("rec/inputs.csv"), out).unwrap();
    let mut case = std::fs::read_to_string(dir.join("case.toml")).unwrap();
    case.push_str(&format!(
        "symptom = {{ signal = \"Out_Data\", cycle = {bad}, expected = \"{expected}\" }}\n"
    ));
    std::fs::write(dir.join("case.toml"), case).unwrap();
    seen
}

#[test]
fn board_output_that_the_logic_does_not_explain() {
    if !tools() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = record(tmp.path(), "fsm", &["fsm_pkg.vhd", "fsm.vhd"]);
    // The board showed a wrong value at 120 where the logic gives `good`.
    let good = with_outputs(&dir, 120, "");
    let case = std::fs::read_to_string(dir.join("case.toml")).unwrap();
    std::fs::write(
        dir.join("case.toml"),
        case.replace("expected = \"\"", &format!("expected = \"{good}\"")),
    )
    .unwrap();
    let bench = tmp.path().join("bench");
    let out = Command::new(env!("CARGO_BIN_EXE_vhdl-debug"))
        .arg("replay")
        .arg(&dir)
        .arg("--json")
        .arg("--make-bench")
        .arg(&bench)
        .output()
        .unwrap();
    let s: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(s["first_divergence"]["cycle"], 120);
    assert_eq!(s["outputs"]["total"]["mismatched"], 10);
    let verdict = s["symptom"]["verdict"].as_str().unwrap();
    assert!(verdict.starts_with("logic replays correct"), "{verdict}");
    assert!(bench.join("case.toml").exists());
    assert!(bench.join("replay_tb.vhd").exists());
}

#[test]
fn bench_fails_where_the_logic_is_wrong() {
    if !tools() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = record(tmp.path(), "fsm", &["fsm_pkg.vhd", "fsm.vhd"]);
    // Expect a value the design does not produce at cycle 100.
    let mut case = std::fs::read_to_string(dir.join("case.toml")).unwrap();
    case.push_str("symptom = { signal = \"Out_Data\", cycle = 100, expected = \"1111111111\" }\n");
    std::fs::write(dir.join("case.toml"), case).unwrap();
    let bench = tmp.path().join("bench");
    let out = Command::new(env!("CARGO_BIN_EXE_vhdl-debug"))
        .arg("replay")
        .arg(&dir)
        .arg("--make-bench")
        .arg(&bench)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("replay reproduces the failure"), "{text}");
    assert!(
        text.contains("its test fails at the symptom as it should"),
        "{text}"
    );
}
