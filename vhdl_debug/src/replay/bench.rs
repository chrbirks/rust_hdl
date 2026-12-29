// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Derived simulation case: a testbench drives the recorded inputs into the
//! design clock by clock and fails at the symptom cycle if the output is not
//! the expected value. Only bits the four-state replay knows are checked.

use super::logic::{parse_msb, L};
use super::names::{Base, LeafKind, Names};
use super::netlist::{Bit, Dir, Netlist};
use super::{value_for, Summary, Table};
use crate::case::{Case, Expect, Replay, Role, SourceFile, Test};
use anyhow::{anyhow, bail, Result};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const TB: &str = "replay_tb";

/// VHDL literal for a generic value given its type.
fn literal(ty: &str, v: &str) -> String {
    let t = ty.to_lowercase();
    let quoted = v.starts_with('"') || v.starts_with('\'');
    if quoted {
        v.to_string()
    } else if t.starts_with("string")
        || t.contains('(')
        || t.contains("vector")
        || t.contains("unsigned")
        || t.contains("signed")
    {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else if (t.starts_with("std_") || t.starts_with("bit") || t.starts_with("character"))
        && v.chars().count() == 1
    {
        format!("'{v}'")
    } else {
        v.to_string()
    }
}

fn conv(base: Base, bit: &str) -> String {
    match base {
        Base::StdULogic => bit.to_string(),
        Base::Bit => format!("to_bit({bit})"),
        Base::Boolean => format!("({bit} = '1')"),
    }
}

/// Assignments driving `bits` of a leaf from `row(off..)`.
fn drive(names: &Names, leaf: usize, bits: &[Bit], off: usize, out: &mut String) -> Result<()> {
    let l = &names.leaves[leaf];
    let w = bits.len();
    let row = |k: usize| format!("row({})", off + k);
    let slice = format!("row({} downto {})", off + w - 1, off);
    let n = &l.name;
    let whole = w == l.bits.len();
    match &l.kind {
        LeafKind::Bit(b) => writeln!(out, "            {n} <= {};", conv(*b, &row(0)))?,
        LeafKind::Vector(r, b) => {
            let idx = r.indices();
            for (k, bit) in bits.iter().enumerate() {
                let p = l.bits.iter().position(|x| x == bit).unwrap();
                let i = idx[idx.len() - 1 - p];
                writeln!(out, "            {n}({i}) <= {};", conv(*b, &row(k)))?;
            }
        }
        LeafKind::Enum(t, _) if whole => writeln!(
            out,
            "            {n} <= {t}'val(to_integer(unsigned({slice})));"
        )?,
        LeafKind::Int { signed } if whole => writeln!(
            out,
            "            {n} <= to_integer({}({slice}));",
            if *signed { "signed" } else { "unsigned" }
        )?,
        _ => bail!("cannot drive input {n} from a testbench"),
    }
    Ok(())
}

/// Condition that bit `k` (LSB first) of a leaf has value `v`.
fn bit_is(names: &Names, leaf: usize, k: usize, v: L) -> Result<String> {
    let l = &names.leaves[leaf];
    let c = v.to_char();
    let w = l.bits.len();
    Ok(match &l.kind {
        LeafKind::Bit(Base::StdULogic) => format!("{} = '{c}'", l.name),
        LeafKind::Bit(Base::Bit) => format!("{} = '{c}'", l.name),
        LeafKind::Bit(Base::Boolean) => format!("{} = {}", l.name, v == L::One),
        LeafKind::Vector(r, b) => {
            let idx = r.indices();
            let e = format!("{}({})", l.name, idx[idx.len() - 1 - k]);
            match b {
                Base::Boolean => format!("{e} = {}", v == L::One),
                _ => format!("{e} = '{c}'"),
            }
        }
        LeafKind::Int { signed } => format!(
            "std_ulogic_vector(to_{}({}, {w}))({k}) = '{c}'",
            if *signed { "signed" } else { "unsigned" },
            l.name
        ),
        _ => bail!("cannot check output {} in a testbench", l.name),
    })
}

/// `(library, package)` declared in the design files.
fn packages(case: &Case) -> Vec<(String, String)> {
    let re = regex::Regex::new(r"(?im)^\s*package\s+(\w+)\s+is\s+(\w+)?").unwrap();
    let mut out = Vec::new();
    for f in case.files.iter().filter(|f| f.role != Role::Testbench) {
        let Ok(text) = std::fs::read_to_string(&f.path) else {
            continue;
        };
        for c in re.captures_iter(&text) {
            let next = c.get(2).map(|m| m.as_str().to_lowercase());
            if matches!(next.as_deref(), Some("generic") | Some("new")) {
                continue;
            }
            let p = (f.library.to_lowercase(), c[1].to_lowercase());
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

pub struct Generated {
    /// Whether the derived case fails as it should (None: not checked).
    pub fails: Option<bool>,
    pub note: String,
}

pub fn make(
    case: &Case,
    rp: &Replay,
    nl: &Netlist,
    names: &Names,
    rec: &Table,
    s: &Summary,
    dir: &Path,
) -> Result<Generated> {
    let sym = rp
        .symptom
        .as_ref()
        .ok_or_else(|| anyhow!("--make-bench needs [replay].symptom in the case"))?;
    let rep = s
        .symptom
        .as_ref()
        .ok_or_else(|| anyhow!("symptom cycle {} is not in the recording", sym.cycle))?;
    let in_bits: HashSet<Bit> = nl
        .ports
        .iter()
        .filter(|p| p.dir == Dir::In)
        .flat_map(|p| p.bits.iter().copied())
        .collect();
    let (clock_leaf, _) = names
        .resolve(&rp.clock)
        .ok_or_else(|| anyhow!("no clock"))?;

    // Columns of the row vector: recorded inputs in header order.
    let mut cols: Vec<(usize, usize, Vec<Bit>)> = Vec::new();
    for (ci, h) in rec.header.iter().enumerate() {
        if let Some((leaf, bits)) = names.resolve(h) {
            if leaf != clock_leaf && bits.iter().all(|b| in_bits.contains(b)) {
                cols.push((ci, leaf, bits));
            }
        }
    }
    let width: usize = cols.iter().map(|c| c.2.len()).sum();
    if width == 0 {
        bail!("the recording has no input columns");
    }
    let mut offs = Vec::new();
    let mut off = width;
    for c in &cols {
        off -= c.2.len();
        offs.push(off);
    }

    let mut v = String::new();
    writeln!(
        v,
        "-- Generated by `vhdl-debug replay --make-bench` from case {}.",
        case.id
    )?;
    writeln!(
        v,
        "-- Drives the recorded inputs of {} clock by clock; fails at cycle {}",
        rp.top, sym.cycle
    )?;
    writeln!(
        v,
        "-- if {} differs from the expected value on bits the replay knows.\n",
        sym.signal
    )?;
    writeln!(
        v,
        "library ieee;\nuse ieee.std_logic_1164.all;\nuse ieee.numeric_std.all;\n"
    )?;
    let pk = packages(case);
    let libs: BTreeMap<&str, ()> = pk.iter().map(|(l, _)| (l.as_str(), ())).collect();
    for l in libs.keys().filter(|l| **l != "work") {
        writeln!(v, "library {l};")?;
    }
    for (l, p) in &pk {
        let l = if *l == rp.library.to_lowercase() {
            "work"
        } else {
            l
        };
        writeln!(v, "use {l}.{p}.all;")?;
    }
    writeln!(v, "\nentity {TB} is\nend entity;\n")?;
    writeln!(v, "architecture sim of {TB} is")?;
    writeln!(
        v,
        "    type replay_rows_t is array (natural range <>) of std_ulogic_vector({} downto 0);",
        width - 1
    )?;
    writeln!(
        v,
        "    constant replay_rows_c : replay_rows_t(0 to {}) := (",
        rec.rows.len().max(1) - 1
    )?;
    for (t, row) in rec.rows.iter().enumerate() {
        let mut bits = String::new();
        for (ci, leaf, b) in &cols {
            let val = row
                .get(*ci)
                .and_then(|x| value_for(&names.leaves[*leaf].kind, x, b.len()))
                .unwrap_or_else(|| vec![L::X; b.len()]);
            bits.extend(val.iter().rev().map(|x| x.to_char()));
        }
        let sep = if t + 1 == rec.rows.len() { "" } else { "," };
        writeln!(v, "        {t} => \"{bits}\"{sep}")?;
    }
    writeln!(v, "    );")?;
    let ports: Vec<&super::names::Signal> = names.signals.iter().filter(|x| x.top_port).collect();
    for p in &ports {
        writeln!(v, "    signal {} : {};", p.path, p.type_text)?;
    }
    writeln!(v, "begin")?;
    writeln!(v, "    i_dut : entity work.{}", rp.top.to_lowercase())?;
    if !rp.generics.is_empty() {
        let gs: Vec<String> = rp
            .generics
            .iter()
            .map(|(k, val)| {
                let ty = names
                    .generics
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(k))
                    .map(|(_, t)| t.as_str())
                    .unwrap_or("");
                format!("            {k} => {}", literal(ty, val))
            })
            .collect();
        writeln!(v, "        generic map (\n{}\n        )", gs.join(",\n"))?;
    }
    let pm: Vec<String> = ports
        .iter()
        .map(|p| format!("            {0} => {0}", p.path))
        .collect();
    writeln!(v, "        port map (\n{}\n        );\n", pm.join(",\n"))?;
    let clk = &names.leaves[clock_leaf].name;
    writeln!(v, "    p_replay : process is")?;
    writeln!(
        v,
        "        variable row : std_ulogic_vector({} downto 0);",
        width - 1
    )?;
    writeln!(v, "        variable ok  : boolean;\n    begin")?;
    writeln!(v, "        {clk} <= '0';")?;
    for (k, val) in &rp.constants {
        let (leaf, bits) = names
            .resolve(k)
            .ok_or_else(|| anyhow!("constant {k} names no signal"))?;
        let x = value_for(&names.leaves[leaf].kind, val, bits.len())
            .ok_or_else(|| anyhow!("bad value for {k}"))?;
        let lit: String = x.iter().rev().map(|b| b.to_char()).collect();
        writeln!(v, "        row({} downto 0) := \"{lit}\";", bits.len() - 1)?;
        let mut d = String::new();
        drive(names, leaf, &bits, 0, &mut d)?;
        v.push_str(&d.replace("            ", "        "));
    }
    writeln!(v, "        for t in replay_rows_c'range loop")?;
    writeln!(v, "            row := replay_rows_c(t);")?;
    for ((_, leaf, bits), off) in cols.iter().zip(&offs) {
        drive(names, *leaf, bits, *off, &mut v)?;
    }
    writeln!(v, "            wait for 5 ns;")?;
    // Check the bits the replay knows, against the expected value.
    let (sleaf, sbits) = names
        .resolve(&sym.signal)
        .ok_or_else(|| anyhow!("symptom signal {} not found", sym.signal))?;
    let replay = parse_msb(&rep.replay).unwrap_or_default();
    let expected = super::logic::ext(
        &parse_msb(sym.expected.trim()).unwrap_or_default(),
        sbits.len(),
        false,
    );
    let leaf_bits = &names.leaves[sleaf].bits;
    let mut conds = Vec::new();
    for (k, bit) in sbits.iter().enumerate() {
        if replay.get(k).is_some_and(|b| b.known()) && expected[k].known() {
            let p = leaf_bits.iter().position(|x| x == bit).unwrap();
            conds.push(bit_is(names, sleaf, p, expected[k])?);
        }
    }
    writeln!(v, "            if t = {} then", sym.cycle)?;
    writeln!(v, "                ok := true;")?;
    for c in &conds {
        writeln!(v, "                ok := ok and ({c});")?;
    }
    writeln!(
        v,
        "                assert ok report \"replay: {} at cycle {} is not the expected {}\" severity error;",
        sym.signal, sym.cycle, sym.expected
    )?;
    writeln!(v, "            end if;")?;
    writeln!(
        v,
        "            {clk} <= '1';\n            wait for 5 ns;\n            {clk} <= '0';"
    )?;
    writeln!(
        v,
        "        end loop;\n        std.env.finish;\n        wait;"
    )?;
    writeln!(v, "    end process;\nend architecture;")?;

    // The derived case.
    std::fs::create_dir_all(dir)?;
    let mut files = Vec::new();
    for f in case.files.iter().filter(|f| f.role != Role::Testbench) {
        let rel = case.rel(&f.path);
        let rel: PathBuf = if rel.is_absolute() {
            Path::new("ext").join(rel.file_name().unwrap())
        } else {
            rel.to_path_buf()
        };
        let dst = dir.join(&rel);
        std::fs::create_dir_all(dst.parent().unwrap())?;
        std::fs::copy(&f.path, &dst)?;
        files.push(SourceFile {
            library: f.library.clone(),
            path: rel,
            role: Role::Design,
        });
    }
    std::fs::write(dir.join(format!("{TB}.vhd")), v)?;
    files.push(SourceFile {
        library: rp.library.clone(),
        path: format!("{TB}.vhd").into(),
        role: Role::Testbench,
    });
    let derived = Case {
        id: format!("{}-bench", case.id),
        simulator: crate::case::Simulator::Nvc,
        standard: case.standard.clone(),
        description: Some(format!(
            "Replay of the recording of {} as a testbench: {} at cycle {} should be {}.",
            rp.top, sym.signal, sym.cycle, sym.expected
        )),
        files,
        tests: vec![Test {
            name: "replay".into(),
            library: rp.library.clone(),
            top: TB.into(),
            generics: BTreeMap::new(),
            vunit: None,
            expect: Expect::Fail,
            timeout_s: Some(600),
        }],
        replay: None,
        root: PathBuf::new(),
    };
    std::fs::write(dir.join("case.toml"), toml::to_string(&derived)?)?;

    let mut note = String::new();
    if conds.is_empty() {
        note = "no bit of the symptom is known in the replay: the bench checks nothing".into();
    }
    let fails = check(dir).map_err(|e| note = format!("could not run the bench: {e}"));
    let fails = fails.ok();
    if fails == Some(false) && note.is_empty() {
        note =
            "the bench passes: the logic gives the expected value (see the replay verdict)".into();
    }
    Ok(Generated { fails, note })
}

/// Runs the derived case once; true if its test fails as it should.
fn check(dir: &Path) -> Result<bool> {
    let case = Case::load(dir)?;
    let tmp = tempfile::tempdir()?;
    let ws = crate::sim::Workspace::create(&case, tmp.path())?;
    let r = ws.run(&case.tests[0], &crate::sim::RunOptions::default())?;
    Ok(!r.passed && !r.timed_out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_literals() {
        assert_eq!(literal("string", "(1,0,15)"), "\"(1,0,15)\"");
        assert_eq!(literal("natural", "4"), "4");
        assert_eq!(literal("boolean", "true"), "true");
        assert_eq!(literal("std_logic", "1"), "'1'");
        assert_eq!(
            literal("std_ulogic_vector (3 downto 0)", "1010"),
            "\"1010\""
        );
    }
}
