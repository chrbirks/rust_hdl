// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Flat netlist read from `yosys write_json`.

use super::logic::L;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use std::collections::HashMap;

/// Slot of a net bit in the value array. Slots 0, 1 and 2 hold the
/// constants 0, 1 and X.
pub type Bit = usize;

pub const C0: Bit = 0;
pub const C1: Bit = 1;
pub const CX: Bit = 2;

#[derive(Debug, Clone)]
pub enum Param {
    /// LSB first.
    Bits(Vec<L>),
    Str(String),
}

#[derive(Debug, Clone)]
pub struct Cell {
    pub name: String,
    pub kind: String,
    pub params: HashMap<String, Param>,
    pub conns: HashMap<String, Vec<Bit>>,
    pub outputs: Vec<String>,
}

impl Cell {
    pub fn port(&self, p: &str) -> &[Bit] {
        self.conns.get(p).map(|v| v.as_slice()).unwrap_or(&[])
    }

    pub fn has_port(&self, p: &str) -> bool {
        self.conns.contains_key(p)
    }

    pub fn bits(&self, p: &str) -> Vec<L> {
        match self.params.get(p) {
            Some(Param::Bits(b)) => b.clone(),
            _ => Vec::new(),
        }
    }

    pub fn int(&self, p: &str) -> i64 {
        match self.params.get(p) {
            Some(Param::Bits(b)) => {
                let signed = b.len() >= 32 && b.last() == Some(&L::One) && b.len() <= 64;
                let mut v: i64 = 0;
                for (i, x) in b.iter().enumerate().take(64) {
                    if *x == L::One {
                        v |= 1 << i;
                    }
                }
                if signed && b.len() < 64 {
                    v -= 1 << b.len();
                }
                v
            }
            Some(Param::Str(s)) => s.trim().parse().unwrap_or(0),
            None => 0,
        }
    }

    pub fn flag(&self, p: &str) -> bool {
        self.int(p) != 0
    }

    pub fn flag_bit(&self, p: &str, i: usize) -> bool {
        self.bits(p).get(i) == Some(&L::One)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    In,
    Out,
    InOut,
}

#[derive(Debug, Clone)]
pub struct Port {
    pub dir: Dir,
    pub bits: Vec<Bit>,
}

#[derive(Debug, Clone)]
pub struct Wire {
    pub name: String,
    pub bits: Vec<Bit>,
}

#[derive(Debug, Default)]
pub struct Netlist {
    pub nslots: usize,
    pub ports: Vec<Port>,
    pub wires: Vec<Wire>,
    pub cells: Vec<Cell>,
    /// Initial value of register bits (yosys `init` attribute).
    pub init: HashMap<Bit, L>,
}

fn bit_of(v: &Value) -> Result<Bit> {
    match v {
        Value::Number(n) => {
            let n = n.as_u64().ok_or_else(|| anyhow!("bad bit {n}"))? as usize;
            Ok(n + 1)
        }
        Value::String(s) => Ok(match s.as_str() {
            "0" => C0,
            "1" => C1,
            _ => CX,
        }),
        _ => bail!("bad bit {v}"),
    }
}

fn bits_of(v: &Value) -> Result<Vec<Bit>> {
    v.as_array()
        .ok_or_else(|| anyhow!("expected bit list"))?
        .iter()
        .map(bit_of)
        .collect()
}

fn param_of(v: &Value) -> Param {
    match v {
        Value::String(s) => {
            if !s.is_empty() && s.chars().all(|c| "01xz".contains(c)) {
                Param::Bits(super::logic::parse_msb(s).unwrap_or_default())
            } else {
                Param::Str(s.trim_end().to_string())
            }
        }
        Value::Number(n) => {
            let n = n.as_i64().unwrap_or(0);
            Param::Bits((0..64).map(|i| L::from_bool(n >> i & 1 == 1)).collect())
        }
        _ => Param::Str(v.to_string()),
    }
}

/// Strips the leading backslash yosys keeps on public names.
fn public(name: &str) -> &str {
    name.strip_prefix('\\').unwrap_or(name)
}

impl Netlist {
    pub fn from_json(text: &str) -> Result<Netlist> {
        let root: Value = serde_json::from_str(text).context("yosys json")?;
        let modules = root["modules"]
            .as_object()
            .ok_or_else(|| anyhow!("no modules in yosys json"))?;
        let (_, module) = modules
            .iter()
            .find(|(_, m)| {
                m["attributes"]["top"]
                    .as_str()
                    .map(|t| t.trim_start_matches('0') == "1")
                    .unwrap_or(false)
            })
            .or_else(|| modules.iter().next())
            .ok_or_else(|| anyhow!("empty netlist"))?;
        let mut nl = Netlist::default();
        let mut max = CX;
        let mut see = |b: &[Bit]| {
            for x in b {
                max = max.max(*x);
            }
        };
        if let Some(ports) = module["ports"].as_object() {
            for p in ports.values() {
                let bits = bits_of(&p["bits"])?;
                see(&bits);
                let dir = match p["direction"].as_str() {
                    Some("input") => Dir::In,
                    Some("output") => Dir::Out,
                    _ => Dir::InOut,
                };
                nl.ports.push(Port { dir, bits });
            }
        }
        if let Some(nets) = module["netnames"].as_object() {
            for (name, n) in nets {
                let bits = bits_of(&n["bits"])?;
                see(&bits);
                if let Some(init) = n["attributes"]["init"].as_str() {
                    if let Some(v) = super::logic::parse_msb(init) {
                        for (b, x) in bits.iter().zip(v) {
                            if *b > CX && x.known() {
                                nl.init.insert(*b, x);
                            }
                        }
                    }
                }
                if n["hide_name"].as_u64() == Some(1) {
                    continue;
                }
                nl.wires.push(Wire {
                    name: public(name).to_string(),
                    bits,
                });
            }
        }
        if let Some(cells) = module["cells"].as_object() {
            for (name, c) in cells {
                let mut conns = HashMap::new();
                if let Some(cs) = c["connections"].as_object() {
                    for (p, b) in cs {
                        let bits = bits_of(b)?;
                        see(&bits);
                        conns.insert(p.clone(), bits);
                    }
                }
                let mut params = HashMap::new();
                if let Some(ps) = c["parameters"].as_object() {
                    for (p, v) in ps {
                        params.insert(p.clone(), param_of(v));
                    }
                }
                let outputs = c["port_directions"]
                    .as_object()
                    .map(|d| {
                        d.iter()
                            .filter(|(_, v)| v.as_str() == Some("output"))
                            .map(|(k, _)| k.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                nl.cells.push(Cell {
                    name: public(name).to_string(),
                    kind: c["type"].as_str().unwrap_or("?").to_string(),
                    params,
                    conns,
                    outputs,
                });
            }
        }
        nl.nslots = max + 1;
        Ok(nl)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_json() {
        let j = r#"{"modules":{"t":{"attributes":{"top":"00000000000000000000000000000001"},
          "ports":{"a":{"direction":"input","bits":[2,3]},"y":{"direction":"output","bits":[4]}},
          "cells":{"$and$1":{"type":"$and","parameters":{"A_WIDTH":"00000000000000000000000000000001","Y_WIDTH":1},
             "port_directions":{"A":"input","B":"input","Y":"output"},
             "connections":{"A":[2],"B":["1"],"Y":[4]}}},
          "netnames":{"a":{"hide_name":0,"bits":[2,3],"attributes":{}},
                      "r":{"hide_name":0,"bits":[4],"attributes":{"init":"1"}}}}}}"#;
        let nl = Netlist::from_json(j).unwrap();
        assert_eq!(nl.ports[0].bits, vec![3, 4]);
        assert_eq!(nl.cells[0].int("A_WIDTH"), 1);
        assert_eq!(nl.cells[0].int("Y_WIDTH"), 1);
        assert_eq!(nl.cells[0].port("B"), &[C1]);
        assert_eq!(nl.init.get(&5), Some(&L::One));
        assert_eq!(nl.nslots, 6);
    }
}
