// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Netlist and name extraction with GHDL and Yosys, run as separate
//! programs (GHDL is GPL and never linked).

use super::names::{read_rti, Names};
use super::netlist::Netlist;
use crate::case::{Case, Replay, Role};
use anyhow::{bail, Context, Result};
use std::path::Path;
use std::process::{Command, Output, Stdio};

pub fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg(if tool == "yosys" { "-V" } else { "--version" })
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn ghdl_std(standard: &str) -> &'static str {
    match standard {
        "87" | "1987" => "87",
        "93" | "1993" => "93c",
        "02" | "2002" => "02",
        "19" | "2019" => "19",
        _ => "08",
    }
}

fn run(cmd: &mut Command, what: &str) -> Result<Output> {
    let out = cmd
        .output()
        .with_context(|| format!("cannot run {what} (is it installed?)"))?;
    Ok(out)
}

fn ghdl_common(case: &Case, work: &Path, lib: &str) -> Vec<String> {
    vec![
        format!("--std={}", ghdl_std(&case.standard)),
        "-frelaxed".into(),
        format!("--workdir={}", work.display()),
        format!("-P{}", work.display()),
        format!("--work={}", lib.to_lowercase()),
    ]
}

pub struct Model {
    pub netlist: Netlist,
    pub names: Names,
}

pub fn build(case: &Case, rp: &Replay, work: &Path) -> Result<Model> {
    std::fs::create_dir_all(work)?;
    for f in case.files.iter().filter(|f| f.role != Role::Testbench) {
        let out = run(
            Command::new("ghdl")
                .arg("-a")
                .args(ghdl_common(case, work, &f.library))
                .arg(&f.path),
            "ghdl",
        )?;
        if !out.status.success() {
            bail!(
                "ghdl cannot analyse {}:\n{}",
                case.rel(&f.path).display(),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
    let generics: Vec<String> = rp
        .generics
        .iter()
        .map(|(k, v)| format!("-g{k}={v}"))
        .collect();
    let out = run(
        Command::new("ghdl")
            .arg("--synth")
            .args(ghdl_common(case, work, &rp.library))
            .args(&generics)
            .arg("--out=verilog")
            .arg(&rp.top),
        "ghdl",
    )?;
    if !out.status.success() {
        bail!(
            "ghdl --synth of {} failed:\n{}",
            rp.top,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let verilog = work.join("netlist.v");
    std::fs::write(&verilog, &out.stdout)?;
    let json = work.join("netlist.json");
    let script = format!(
        "read_verilog {}\nhierarchy -auto-top\nproc\nflatten\nmemory_collect\nwrite_json {}\n",
        verilog.display(),
        json.display()
    );
    let ys = work.join("netlist.ys");
    std::fs::write(&ys, script)?;
    let out = run(Command::new("yosys").arg("-q").arg("-s").arg(&ys), "yosys")?;
    if !out.status.success() {
        bail!(
            "yosys failed:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let netlist = Netlist::from_json(&std::fs::read_to_string(&json)?)?;
    // Hierarchy and types, from the elaborated design.
    let out = run(
        Command::new("ghdl")
            .arg("-r")
            .args(ghdl_common(case, work, &rp.library))
            .arg(&rp.top)
            .args(&generics)
            .arg("--dump-rti")
            .arg("--stop-time=0fs")
            .current_dir(work),
        "ghdl",
    )?;
    let rti = String::from_utf8_lossy(&out.stdout);
    let rti = read_rti(&rti);
    if rti.signals.is_empty() {
        bail!(
            "ghdl could not elaborate {} for names:\n{}",
            rp.top,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let names = Names::build(rti, &netlist);
    Ok(Model { netlist, names })
}
