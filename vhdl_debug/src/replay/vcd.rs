// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Value change dump of a replay. Row `t` of the recording is shown from
//! time 10t; the clock rises at 10t + 5, after the values have settled.

use super::logic::{fmt_msb, L};
use std::collections::BTreeMap;
use std::io::{self, Write};

pub struct Var {
    pub scope: Vec<String>,
    pub name: String,
    pub width: usize,
}

pub struct Vcd<W: Write> {
    out: W,
    ids: Vec<String>,
    last: Vec<Option<Vec<L>>>,
    clock_id: String,
}

fn id(mut n: usize) -> String {
    let mut s = String::new();
    loop {
        s.push((b'!' + (n % 94) as u8) as char);
        n /= 94;
        if n == 0 {
            return s;
        }
    }
}

#[derive(Default)]
struct Tree {
    vars: Vec<usize>,
    kids: BTreeMap<String, Tree>,
}

impl<W: Write> Vcd<W> {
    pub fn new(mut out: W, top: &str, clock: &str, vars: &[Var]) -> io::Result<Self> {
        writeln!(out, "$version vhdl-debug replay $end")?;
        writeln!(out, "$timescale 1ns $end")?;
        let mut tree = Tree::default();
        for (i, v) in vars.iter().enumerate() {
            let mut t = &mut tree;
            for s in &v.scope {
                t = t.kids.entry(s.clone()).or_default();
            }
            t.vars.push(i);
        }
        let ids: Vec<String> = (0..vars.len()).map(|i| id(i + 1)).collect();
        let clock_id = id(0);
        writeln!(out, "$scope module {top} $end")?;
        writeln!(out, "$var wire 1 {clock_id} {clock} $end")?;
        fn emit<W: Write>(o: &mut W, t: &Tree, vars: &[Var], ids: &[String]) -> io::Result<()> {
            for i in &t.vars {
                let v = &vars[*i];
                let name = v.name.replace(' ', "_");
                writeln!(o, "$var wire {} {} {} $end", v.width, ids[*i], name)?;
            }
            for (k, c) in &t.kids {
                writeln!(o, "$scope module {} $end", k.replace(' ', "_"))?;
                emit(o, c, vars, ids)?;
                writeln!(o, "$upscope $end")?;
            }
            Ok(())
        }
        emit(&mut out, &tree, vars, &ids)?;
        writeln!(out, "$upscope $end")?;
        writeln!(out, "$enddefinitions $end")?;
        Ok(Vcd {
            out,
            last: vec![None; ids.len()],
            ids,
            clock_id,
        })
    }

    /// Values of all variables (LSB first) for one recorded row.
    pub fn cycle(&mut self, t: usize, vals: &[Vec<L>]) -> io::Result<()> {
        writeln!(self.out, "#{}", t * 10)?;
        writeln!(self.out, "0{}", self.clock_id)?;
        for (i, v) in vals.iter().enumerate() {
            if self.last[i].as_ref() == Some(v) {
                continue;
            }
            let s = fmt_msb(v).to_lowercase();
            if v.len() == 1 {
                writeln!(self.out, "{}{}", s, self.ids[i])?;
            } else {
                writeln!(self.out, "b{} {}", s, self.ids[i])?;
            }
            self.last[i] = Some(v.clone());
        }
        writeln!(self.out, "#{}", t * 10 + 5)?;
        writeln!(self.out, "1{}", self.clock_id)
    }

    pub fn finish(mut self, t: usize) -> io::Result<()> {
        writeln!(self.out, "#{}", t * 10)?;
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_changes_only() {
        let vars = vec![
            Var {
                scope: vec![],
                name: "a".into(),
                width: 2,
            },
            Var {
                scope: vec!["u".into()],
                name: "r.b".into(),
                width: 1,
            },
        ];
        let mut buf = Vec::new();
        let mut v = Vcd::new(&mut buf, "top", "clk", &vars).unwrap();
        v.cycle(0, &[vec![L::One, L::X], vec![L::Zero]]).unwrap();
        v.cycle(1, &[vec![L::One, L::X], vec![L::One]]).unwrap();
        v.finish(2).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(s.contains("$scope module u $end\n$var wire 1 # r.b $end"));
        assert!(s.contains("#0\n0!\nbx1 \"\n0#\n#5\n1!\n#10\n0!\n1#\n"));
    }
}
