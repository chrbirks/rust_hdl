// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Replay of a recorded-input capture: rebuilds every internal signal clock
//! by clock in a four-state simulation of the synthesised netlist. A bit
//! that cannot be known from the recording stays X.

pub mod bench;
mod cells;
mod logic;
pub mod names;
pub mod netlist;
mod sim;
mod synth;
mod vcd;

use crate::case::{Case, Replay};
use anyhow::{anyhow, bail, Context, Result};
use logic::{fmt_msb, parse_msb, L};
use names::{LeafKind, Names};
use netlist::{Bit, Dir};
use serde::Serialize;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Debug, Default, Clone)]
pub struct Options {
    pub probes: Option<PathBuf>,
    pub vcd: Option<PathBuf>,
    pub csv: Option<PathBuf>,
    pub json: bool,
    pub make_bench: Option<PathBuf>,
    /// Keep intermediate files (netlist, GHDL libraries) here.
    pub work: Option<PathBuf>,
}

/// A CSV with one row per clock: header names, binary MSB-first values.
#[derive(Debug, Clone)]
pub struct Table {
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    pub fn read(path: &Path) -> Result<Table> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let header: Vec<String> = lines
            .next()
            .ok_or_else(|| anyhow!("{} is empty", path.display()))?
            .split(',')
            .map(|s| s.trim().to_string())
            .collect();
        let rows = lines
            .map(|l| l.split(',').map(|s| s.trim().to_string()).collect())
            .collect();
        Ok(Table { header, rows })
    }
}

#[derive(Debug, Default, Serialize, Clone)]
pub struct Tally {
    pub name: String,
    pub matched: usize,
    pub mismatched: usize,
    pub unknown_in_replay: usize,
    pub unknown_in_probe: usize,
}

impl Tally {
    fn add(&mut self, o: &Tally) {
        self.matched += o.matched;
        self.mismatched += o.mismatched;
        self.unknown_in_replay += o.unknown_in_replay;
        self.unknown_in_probe += o.unknown_in_probe;
    }
}

#[derive(Debug, Serialize, Clone)]
pub struct Mismatch {
    pub cycle: usize,
    pub signal: String,
    pub replay: String,
    pub observed: String,
}

#[derive(Debug, Default, Serialize, Clone)]
pub struct Comparison {
    pub total: Tally,
    pub per_signal: Vec<Tally>,
    /// First mismatches on bits the replay claims to know.
    pub mismatches: Vec<Mismatch>,
    pub unknown_columns: Vec<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct SymptomReport {
    pub signal: String,
    pub cycle: usize,
    pub expected: String,
    pub replay: String,
    pub recorded: Option<String>,
    pub verdict: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub case: String,
    pub cycles: usize,
    /// Bits of named signals other than the recorded inputs.
    pub internal_bits: usize,
    pub known_at_start: usize,
    /// Cycle where the reset is first asserted and the known bits then.
    pub reset_cycle: Option<usize>,
    pub known_before_reset: Option<usize>,
    pub known_two_after_reset: Option<usize>,
    pub first_all_known: Option<usize>,
    pub known_at_end: usize,
    pub memory_bits: usize,
    pub memory_known_at_end: usize,
    /// Edges where one RAM port reads a word another may write.
    pub ram_collisions: usize,
    pub signals: usize,
    pub unmapped_signals: Vec<String>,
    pub warnings: Vec<String>,
    pub probes: Option<Comparison>,
    pub outputs: Option<Comparison>,
    /// First cycle where a recorded output differs from the replay.
    pub first_divergence: Option<Mismatch>,
    pub symptom: Option<SymptomReport>,
    pub known_per_cycle: Vec<usize>,
    pub runtime_s: f64,
}

/// Inputs of one row: bits to set and their values.
struct Stimulus {
    columns: Vec<(usize, Vec<Bit>)>,
    fixed: Vec<(Vec<Bit>, Vec<L>)>,
}

/// Parses a value for a leaf: binary, or an enumeration literal.
fn value_for(kind: &LeafKind, text: &str, width: usize) -> Option<Vec<L>> {
    let t = text.trim().trim_matches('"');
    if let Some(v) = parse_msb(t) {
        if v.len() == width {
            return Some(v);
        }
        if v.len() < width && !v.is_empty() {
            return Some(logic::ext(&v, width, false));
        }
        // An integer dumped wider than its range: drop the extension bits.
        if v.len() > width && width > 0 {
            let top = v[width - 1];
            if v[width..].iter().all(|b| *b == top || *b == L::Zero) {
                return Some(v[..width].to_vec());
            }
        }
    }
    if let LeafKind::Enum(_, lits) = kind {
        let p = lits.iter().position(|l| l.eq_ignore_ascii_case(t))?;
        return Some((0..width).map(|i| L::from_bool(p >> i & 1 == 1)).collect());
    }
    None
}

struct Compare {
    cols: Vec<(usize, usize, Vec<Bit>)>,
    tallies: Vec<Tally>,
    cmp: Comparison,
}

impl Compare {
    fn new(table: &Table, names: &Names, keep: &dyn Fn(&[Bit]) -> bool) -> Compare {
        let mut cols = Vec::new();
        let mut cmp = Comparison::default();
        let mut tallies = Vec::new();
        for (ci, h) in table.header.iter().enumerate() {
            if h.eq_ignore_ascii_case("cycle") {
                continue;
            }
            match names.resolve(h) {
                Some((leaf, bits)) if keep(&bits) => {
                    cols.push((ci, leaf, bits));
                    tallies.push(Tally {
                        name: h.clone(),
                        ..Default::default()
                    });
                }
                Some(_) => {}
                None => cmp.unknown_columns.push(h.clone()),
            }
        }
        Compare { cols, tallies, cmp }
    }

    /// Compares one row; returns the first new mismatch.
    fn row(&mut self, t: usize, row: &[String], vals: &[L], names: &Names) -> Option<Mismatch> {
        let mut first = None;
        for (k, (ci, leaf, bits)) in self.cols.iter().enumerate() {
            let Some(text) = row.get(*ci) else { continue };
            let kind = &names.leaves[*leaf].kind;
            let Some(obs) = value_for(kind, text, bits.len()) else {
                continue;
            };
            let rep: Vec<L> = bits.iter().map(|b| vals[*b]).collect();
            let tl = &mut self.tallies[k];
            let mut bad = false;
            for (r, o) in rep.iter().zip(&obs) {
                match (r, o) {
                    (_, L::X) => tl.unknown_in_probe += 1,
                    (L::X, _) => tl.unknown_in_replay += 1,
                    _ if r == o => tl.matched += 1,
                    _ => {
                        tl.mismatched += 1;
                        bad = true;
                    }
                }
            }
            if bad {
                let m = Mismatch {
                    cycle: t,
                    signal: tl.name.clone(),
                    replay: fmt_msb(&rep),
                    observed: fmt_msb(&obs),
                };
                if self.cmp.mismatches.len() < 50 {
                    self.cmp.mismatches.push(m.clone());
                }
                first.get_or_insert(m);
            }
        }
        first
    }

    fn finish(mut self) -> Comparison {
        for t in &self.tallies {
            self.cmp.total.add(t);
        }
        self.cmp.total.name = "total".into();
        self.cmp.per_signal = self.tallies;
        self.cmp
    }
}

pub fn run(case_dir: &Path, opts: &Options) -> Result<bool> {
    let start = Instant::now();
    let case = Case::load(case_dir)?;
    let rp = case
        .replay
        .clone()
        .ok_or_else(|| anyhow!("{}: no [replay] section", case.id))?;
    for tool in ["ghdl", "yosys"] {
        if !synth::have(tool) {
            bail!("{tool} is not installed; replay needs ghdl and yosys");
        }
    }
    let tmp = tempfile::tempdir()?;
    let work = opts
        .work
        .clone()
        .unwrap_or_else(|| tmp.path().to_path_buf());
    let model = synth::build(&case, &rp, &work)?;
    let rec = Table::read(&case.root.join(&rp.recording))?;
    let summary = replay(&case, &rp, &model, &rec, opts, start)?;
    if let Some(dir) = &opts.make_bench {
        let g = bench::make(
            &case,
            &rp,
            &model.netlist,
            &model.names,
            &rec,
            &summary,
            dir,
        )?;
        if !opts.json {
            println!("wrote bench case to {}", dir.display());
            match g.fails {
                Some(true) => println!("  checked: its test fails at the symptom as it should"),
                Some(false) => println!("  checked: its test does NOT fail"),
                None => {}
            }
            if !g.note.is_empty() {
                println!("  note: {}", g.note);
            }
        }
    }
    let ok = summary
        .probes
        .as_ref()
        .is_none_or(|p| p.total.mismatched == 0);
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        print_summary(&summary);
    }
    Ok(ok)
}

fn replay(
    case: &Case,
    rp: &Replay,
    model: &synth::Model,
    rec: &Table,
    opts: &Options,
    start: Instant,
) -> Result<Summary> {
    let nl = &model.netlist;
    let names = &model.names;
    let mut s = Summary {
        case: case.id.clone(),
        cycles: rec.rows.len(),
        ..Default::default()
    };
    let in_bits: HashSet<Bit> = nl
        .ports
        .iter()
        .filter(|p| p.dir == Dir::In)
        .flat_map(|p| p.bits.iter().copied())
        .collect();
    let out_bits: HashSet<Bit> = nl
        .ports
        .iter()
        .filter(|p| p.dir == Dir::Out)
        .flat_map(|p| p.bits.iter().copied())
        .collect();
    let clock = names
        .resolve(&rp.clock)
        .map(|(_, b)| b)
        .filter(|b| b.len() == 1 && in_bits.contains(&b[0]))
        .ok_or_else(|| anyhow!("clock {} is not a one-bit input of {}", rp.clock, rp.top))?[0];
    let mut sim = sim::Sim::new(nl, Some(clock));
    sim.collision = match rp
        .ram_collisions
        .as_deref()
        .map(str::to_lowercase)
        .as_deref()
    {
        None | Some("x") => sim::Collision::Unknown,
        Some("old") => sim::Collision::Old,
        Some("new") => sim::Collision::New,
        Some(o) => bail!("ram_collisions = {o}: use \"x\", \"old\" or \"new\""),
    };
    match rp.power_up.as_deref().map(str::to_lowercase).as_deref() {
        None | Some("x") => {}
        Some("zero") => sim.power_up_zero(),
        Some(o) => bail!("power_up = {o}: use \"x\" or \"zero\""),
    }
    s.warnings.append(&mut sim.warnings);

    // Inputs from the recording, constants, or unknown.
    let mut stim = Stimulus {
        columns: Vec::new(),
        fixed: vec![(vec![clock], vec![L::X])],
    };
    let mut covered: HashSet<Bit> = HashSet::from([clock]);
    let mut out_cols = false;
    for (ci, h) in rec.header.iter().enumerate() {
        match names.resolve(h) {
            Some((_, bits)) if bits.iter().all(|b| in_bits.contains(b)) => {
                covered.extend(bits.iter().copied());
                stim.columns.push((ci, bits));
            }
            Some((_, bits)) if bits.iter().all(|b| out_bits.contains(b)) => out_cols = true,
            Some(_) => s.warnings.push(format!(
                "recording column {h} is not a port of {}: ignored",
                rp.top
            )),
            None if h.eq_ignore_ascii_case("cycle") => {}
            None => s.warnings.push(format!(
                "recording column {h} names no signal of {}: ignored",
                rp.top
            )),
        }
    }
    for (k, v) in &rp.constants {
        let (leaf, bits) = names
            .resolve(k)
            .ok_or_else(|| anyhow!("constant {k} names no signal of {}", rp.top))?;
        let val = value_for(&names.leaves[leaf].kind, v, bits.len())
            .ok_or_else(|| anyhow!("bad value {v} for constant {k}"))?;
        covered.extend(bits.iter().copied());
        stim.fixed.push((bits, val));
    }
    for leaf in &names.leaves {
        let sig = &names.signals[leaf.signal];
        if sig.top_port
            && leaf
                .bits
                .iter()
                .any(|b| in_bits.contains(b) && !covered.contains(b))
        {
            s.warnings.push(format!(
                "input {} is not in the recording: unknown (X)",
                leaf.name
            ));
        }
    }

    // Leaves counted as internal: everything but the inputs and the clock.
    let internal: Vec<usize> = (0..names.leaves.len())
        .filter(|i| {
            let l = &names.leaves[*i];
            !(names.signals[l.signal].top_port && l.bits.iter().all(|b| in_bits.contains(b)))
                && !l.bits.iter().all(|b| *b == clock)
        })
        .collect();
    s.internal_bits = internal.iter().map(|i| names.leaves[*i].bits.len()).sum();
    s.signals = names.signals.iter().filter(|x| x.mapped).count();
    // A signal that became a memory is shown with the memories.
    let mem_names: Vec<String> = sim
        .mems
        .iter()
        .map(|m| {
            names
                .signals
                .iter()
                .find(|x| x.net == m.name.to_lowercase())
                .map(|x| x.path.clone())
                .unwrap_or_else(|| m.name.clone())
        })
        .collect();
    s.unmapped_signals = names
        .signals
        .iter()
        .filter(|x| !x.mapped && !mem_names.contains(&x.path))
        .map(|x| x.path.clone())
        .collect();

    if let Some(r) = &rp.reset {
        names
            .resolve(r)
            .ok_or_else(|| anyhow!("reset {r} names no signal of {}", rp.top))?;
    }
    let reset_col = rp.reset.as_ref().and_then(|r| {
        rec.header
            .iter()
            .position(|h| names::normalise(h) == names::normalise(r))
    });
    let active_low = rp
        .reset
        .as_ref()
        .is_some_and(|r| r.to_lowercase().ends_with('n') && !r.to_lowercase().ends_with("rst"));

    let probes = match &opts.probes {
        Some(p) => Some(Table::read(p)?),
        None => None,
    };
    let mut probe_cmp = probes
        .as_ref()
        .map(|t| Compare::new(t, names, &|b: &[Bit]| !b.iter().all(|x| *x == clock)));
    let mut out_cmp = out_cols.then(|| {
        Compare::new(rec, names, &|b: &[Bit]| {
            b.iter().all(|x| out_bits.contains(x))
        })
    });

    // Outputs to files.
    let mut vcd = match &opts.vcd {
        Some(p) => {
            let mut vars: Vec<vcd::Var> = names
                .leaves
                .iter()
                .map(|l| {
                    let path = &names.signals[l.signal].path;
                    let scope: Vec<String> = path
                        .rsplit_once('.')
                        .map(|(a, _)| split_scope(a))
                        .unwrap_or_default();
                    let prefix = path.rsplit_once('.').map(|(a, _)| a.len() + 1).unwrap_or(0);
                    vcd::Var {
                        scope,
                        name: l.name[prefix..].to_string(),
                        width: l.bits.len(),
                    }
                })
                .collect();
            for (m, n) in sim.mems.iter().zip(&mem_names) {
                for w in 0..m.size {
                    vars.push(vcd::Var {
                        scope: vec!["memories".into(), n.clone()],
                        name: format!("[{w}]"),
                        width: m.width,
                    });
                }
            }
            let f = std::io::BufWriter::new(std::fs::File::create(p)?);
            Some(vcd::Vcd::new(f, &rp.top, &rp.clock, &vars)?)
        }
        None => None,
    };
    let mut csv = match &opts.csv {
        Some(p) => {
            let mut f = std::io::BufWriter::new(std::fs::File::create(p)?);
            let header: Vec<&str> = names.leaves.iter().map(|l| l.name.as_str()).collect();
            writeln!(f, "cycle,{}", header.join(","))?;
            Some(f)
        }
        None => None,
    };

    let sym = rp.symptom.as_ref();
    let sym_leaf = match sym {
        Some(x) => Some(
            names
                .resolve(&x.signal)
                .ok_or_else(|| anyhow!("symptom signal {} not found", x.signal))?,
        ),
        None => None,
    };
    let sym_col = sym.and_then(|x| {
        rec.header
            .iter()
            .position(|h| names::normalise(h) == names::normalise(&x.signal))
    });
    let mut reset_seen = false;
    let mut reset_release: Option<usize> = None;

    for (t, row) in rec.rows.iter().enumerate() {
        for (ci, bits) in &stim.columns {
            let leaf = names.resolve(&rec.header[*ci]).unwrap().0;
            let v = row
                .get(*ci)
                .and_then(|x| value_for(&names.leaves[leaf].kind, x, bits.len()))
                .unwrap_or_else(|| vec![L::X; bits.len()]);
            sim.set(bits, &v);
        }
        for (bits, v) in &stim.fixed {
            sim.set(bits, v);
        }
        sim.settle();
        let vals = &sim.vals;
        let known: usize = internal
            .iter()
            .flat_map(|i| names.leaves[*i].bits.iter())
            .filter(|b| vals[**b].known())
            .count();
        s.known_per_cycle.push(known);
        if let Some(ci) = reset_col {
            let on = row
                .get(ci)
                .map(|v| v.trim() == if active_low { "0" } else { "1" });
            if on == Some(true) && !reset_seen {
                reset_seen = true;
                s.reset_cycle = Some(t);
                s.known_before_reset = Some(known);
            } else if on == Some(false) && reset_seen && reset_release.is_none() {
                reset_release = Some(t);
            }
        }
        if s.first_all_known.is_none() && known == s.internal_bits {
            s.first_all_known = Some(t);
        }
        if let Some(c) = &mut probe_cmp {
            if let Some(prow) = probes.as_ref().unwrap().rows.get(t) {
                c.row(t, prow, vals, names);
            }
        }
        if let Some(c) = &mut out_cmp {
            if let Some(m) = c.row(t, row, vals, names) {
                s.first_divergence.get_or_insert(m);
            }
        }
        if let (Some(x), Some((_, bits))) = (sym, &sym_leaf) {
            if x.cycle == t {
                let rep: Vec<L> = bits.iter().map(|b| vals[*b]).collect();
                let recorded = sym_col.and_then(|c| row.get(c).cloned());
                s.symptom = Some(judge(x, &rep, recorded));
            }
        }
        if let Some(v) = &mut vcd {
            let mut vs: Vec<Vec<L>> = names
                .leaves
                .iter()
                .map(|l| l.bits.iter().map(|b| vals[*b]).collect())
                .collect();
            for m in &sim.mems {
                for w in 0..m.size {
                    vs.push(m.data[w * m.width..(w + 1) * m.width].to_vec());
                }
            }
            v.cycle(t, &vs)?;
        }
        if let Some(f) = &mut csv {
            let cells: Vec<String> = names
                .leaves
                .iter()
                .map(|l| fmt_msb(&l.bits.iter().map(|b| vals[*b]).collect::<Vec<_>>()))
                .collect();
            writeln!(f, "{t},{}", cells.join(","))?;
        }
        sim.tick();
    }
    if let Some(r) = reset_release {
        s.known_two_after_reset = s.known_per_cycle.get(r + 1).copied();
    }
    s.known_at_start = s.known_per_cycle.first().copied().unwrap_or(0);
    s.known_at_end = s.known_per_cycle.last().copied().unwrap_or(0);
    s.ram_collisions = sim.collision_count;
    let (mk, mt) = sim.mem_bits();
    s.memory_bits = mt;
    s.memory_known_at_end = mk;
    if let Some(v) = vcd {
        v.finish(rec.rows.len())?;
    }
    if let Some(mut f) = csv {
        f.flush()?;
    }
    s.probes = probe_cmp.map(|c| c.finish());
    s.outputs = out_cmp.map(|c| c.finish());
    if let (Some(x), None) = (sym, &s.symptom) {
        s.warnings.push(format!(
            "symptom cycle {} is beyond the recording ({} rows)",
            x.cycle,
            rec.rows.len()
        ));
    }
    s.runtime_s = start.elapsed().as_secs_f64();
    Ok(s)
}

/// `g(1).u` -> ["g(1)", "u"], keeping dots inside parentheses.
fn split_scope(p: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut cur = String::new();
    for c in p.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            '.' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    out.push(cur);
    out
}

fn judge(x: &crate::case::Symptom, rep: &[L], recorded: Option<String>) -> SymptomReport {
    let exp = parse_msb(x.expected.trim()).unwrap_or_default();
    let exp = logic::ext(&exp, rep.len(), false);
    let rec = recorded.as_deref().and_then(parse_msb);
    let differs_known = rep
        .iter()
        .zip(&exp)
        .any(|(r, e)| r.known() && e.known() && r != e);
    let verdict = if logic::all_known(rep) && !differs_known {
        "logic replays correct: the rebuilt value is the expected one although the board showed \
         a wrong one; cause likely timing, clock crossing or analogue, not the logic"
            .to_string()
    } else if differs_known {
        match &rec {
            Some(r)
                if r.iter()
                    .zip(rep)
                    .all(|(a, b)| !a.known() || !b.known() || a == b) =>
            {
                "replay reproduces the failure: rebuilt value equals the recorded wrong value"
                    .to_string()
            }
            Some(_) => "replay shows a wrong value, but not the one recorded".to_string(),
            None => "replay reproduces the failure: rebuilt value differs from the expected one"
                .to_string(),
        }
    } else {
        "unknown: the bits that would decide are not known from the recording".to_string()
    };
    SymptomReport {
        signal: x.signal.clone(),
        cycle: x.cycle,
        expected: x.expected.clone(),
        replay: fmt_msb(rep),
        recorded,
        verdict,
    }
}

fn print_cmp(title: &str, c: &Comparison) {
    let t = &c.total;
    let compared = t.matched + t.mismatched;
    println!(
        "{title}: {} matched, {} MISMATCHED, {} unknown in replay, {} unknown in {}",
        t.matched,
        t.mismatched,
        t.unknown_in_replay,
        t.unknown_in_probe,
        title.to_lowercase()
    );
    if compared > 0 {
        println!(
            "  {:.2}% of the bits the replay knows match",
            100.0 * t.matched as f64 / compared as f64
        );
    }
    for s in &c.per_signal {
        if s.mismatched > 0 || s.unknown_in_replay > 0 {
            println!(
                "  {}: {} matched, {} mismatched, {} unknown in replay",
                s.name, s.matched, s.mismatched, s.unknown_in_replay
            );
        }
    }
    if t.mismatched > 0 {
        println!("  REPLAY MISMATCH on bits it claims to know (replay bug or bad recording):");
        for m in &c.mismatches {
            println!(
                "    cycle {}: {} replay {} observed {}",
                m.cycle, m.signal, m.replay, m.observed
            );
        }
    }
    for u in &c.unknown_columns {
        println!("  column {u}: no such signal");
    }
}

fn print_summary(s: &Summary) {
    for w in &s.warnings {
        println!("warning: {w}");
    }
    println!(
        "{}: {} cycles, {} signals, {} internal bits",
        s.case, s.cycles, s.signals, s.internal_bits
    );
    println!("  known at start: {}", s.known_at_start);
    if let (Some(c), Some(k)) = (s.reset_cycle, s.known_before_reset) {
        println!("  known at reset (cycle {c}): {k}");
    }
    if let Some(k) = s.known_two_after_reset {
        println!("  known two cycles after reset: {k}");
    }
    match s.first_all_known {
        Some(c) => println!("  all known from cycle {c}"),
        None => println!(
            "  never all known; at end {} of {} ({} stay unknown)",
            s.known_at_end,
            s.internal_bits,
            s.internal_bits - s.known_at_end
        ),
    }
    if s.memory_bits > 0 {
        println!(
            "  memory bits known at end: {} of {}",
            s.memory_known_at_end, s.memory_bits
        );
    }
    if s.ram_collisions > 0 {
        println!(
            "  {} edges where a RAM port may read a word another port writes (see ram_collisions in FORMAT.md)",
            s.ram_collisions
        );
    }
    if !s.unmapped_signals.is_empty() {
        println!(
            "  {} signals not in the netlist (optimised away)",
            s.unmapped_signals.len()
        );
    }
    if let Some(c) = &s.probes {
        print_cmp("Probes", c);
    }
    if let Some(c) = &s.outputs {
        print_cmp("Outputs", c);
    }
    if let Some(m) = &s.first_divergence {
        println!(
            "first divergence from the board at cycle {}: {} board {} replay {}",
            m.cycle, m.signal, m.observed, m.replay
        );
    } else if s.outputs.is_some() {
        println!("recorded outputs: no divergence on bits the replay knows");
    }
    if let Some(x) = &s.symptom {
        println!(
            "symptom {} at cycle {}: replay {}, expected {}{}",
            x.signal,
            x.cycle,
            x.replay,
            x.expected,
            x.recorded
                .as_ref()
                .map(|r| format!(", board {r}"))
                .unwrap_or_default()
        );
        println!("  {}", x.verdict);
    }
    println!("runtime {:.2} s", s.runtime_s);
}
