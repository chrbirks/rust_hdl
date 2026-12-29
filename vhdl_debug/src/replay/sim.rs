// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Four-state cycle simulation of a netlist with one clock.
//!
//! Each cycle: inputs are set to the values sampled at a rising edge, the
//! logic settles, the caller looks at it, then `tick` updates registers and
//! memories as that edge does.

use super::cells::{CombCell, Op};
use super::logic::*;
use super::netlist::{Bit, Cell, Netlist, C0, C1};
use std::collections::{BTreeMap, HashMap};

const MEM_ENUM_LIMIT: usize = 10;

/// Control input of a register: its bits and the level that activates it.
#[derive(Debug, Clone, Default)]
struct Ctrl {
    bits: Vec<Bit>,
    active: Vec<L>,
}

impl Ctrl {
    fn new(c: &Cell, port: &str, pol: &str) -> Ctrl {
        let bits = c.port(port).to_vec();
        let n = bits.len();
        let pols = c.bits(pol);
        let active = (0..n)
            .map(|i| {
                // One polarity bit for the whole port, or one per bit.
                let p = if pols.len() == n {
                    pols[i]
                } else {
                    pols.first().copied().unwrap_or(L::One)
                };
                if p == L::One {
                    L::One
                } else {
                    L::Zero
                }
            })
            .collect();
        Ctrl { bits, active }
    }

    fn present(&self) -> bool {
        !self.bits.is_empty()
    }

    /// Whether bit `i` (or the single control bit) is active.
    fn on(&self, vals: &[L], i: usize) -> L {
        let k = if self.bits.len() == 1 { 0 } else { i };
        match vals[self.bits[k]] {
            L::X => L::X,
            v => L::from_bool(v == self.active[k]),
        }
    }
}

#[derive(Debug, Clone)]
struct Ff {
    q: Vec<Bit>,
    d: Vec<Bit>,
    state: Vec<L>,
    /// Clocked by the recorded clock (or a latch / pure async element).
    clocked: bool,
    latch: bool,
    en: Ctrl,
    srst: Ctrl,
    srst_val: Vec<L>,
    ce_over_srst: bool,
    arst: Ctrl,
    arst_val: Vec<L>,
    aload: Ctrl,
    ad: Vec<Bit>,
    set: Ctrl,
    clr: Ctrl,
    /// Latch only: whether it was open at the last sample.
    was_open: L,
}

impl Ff {
    /// Output given the stored value and the asynchronous controls.
    fn output(&self, vals: &[L]) -> Vec<L> {
        (0..self.q.len())
            .map(|i| {
                let mut v = self.state[i];
                if self.latch {
                    let open = self.en.on(vals, 0);
                    let held = if self.was_open == L::Zero {
                        v
                    } else {
                        v.merge(vals[self.d[i]])
                    };
                    v = L::mux(open, held, vals[self.d[i]]);
                }
                if self.aload.present() {
                    v = L::mux(self.aload.on(vals, 0), v, vals[self.ad[i]]);
                }
                if self.arst.present() {
                    v = L::mux(self.arst.on(vals, 0), v, self.arst_val[i]);
                }
                if self.set.present() {
                    v = L::mux(self.set.on(vals, i), v, L::One);
                }
                if self.clr.present() {
                    v = L::mux(self.clr.on(vals, i), v, L::Zero);
                }
                v
            })
            .collect()
    }

    fn next(&self, vals: &[L]) -> Vec<L> {
        if self.latch || self.d.is_empty() {
            return self.output(vals);
        }
        let next: Vec<L> = (0..self.q.len())
            .map(|i| {
                let d = vals[self.d[i]];
                let q = self.state[i];
                let en = if self.en.present() {
                    self.en.on(vals, 0)
                } else {
                    L::One
                };
                if self.srst.present() {
                    let rst = self.srst.on(vals, 0);
                    let rv = self.srst_val[i];
                    if self.ce_over_srst {
                        L::mux(en, q, L::mux(rst, d, rv))
                    } else {
                        L::mux(rst, L::mux(en, q, d), rv)
                    }
                } else {
                    L::mux(en, q, d)
                }
            })
            .collect();
        // Asynchronous controls active at the edge win.
        let tmp = Ff {
            state: next,
            ..self.clone()
        };
        tmp.output(vals)
    }
}

#[derive(Debug, Clone)]
struct RdPort {
    addr: Vec<Bit>,
    data: Vec<Bit>,
    en: Vec<Bit>,
    sync: bool,
    transparent: bool,
    state: Vec<L>,
}

#[derive(Debug, Clone)]
struct WrPort {
    addr: Vec<Bit>,
    /// The address before the enable muxes `proc` adds: equal to a read
    /// port's address when both come from one VHDL access.
    base_addr: Vec<Bit>,
    data: Vec<Bit>,
    en: Vec<Bit>,
    clocked: bool,
}

#[derive(Debug, Clone)]
pub struct Mem {
    pub name: String,
    pub width: usize,
    pub size: usize,
    offset: i64,
    pub data: Vec<L>,
    rd: Vec<RdPort>,
    wr: Vec<WrPort>,
}

impl Mem {
    /// Word indices an address could select, and whether it could also
    /// fall outside the memory. `None` if too many address bits are unknown.
    fn candidates(&self, addr: &[L]) -> Option<(Vec<usize>, bool)> {
        let xs: Vec<usize> = (0..addr.len()).filter(|i| addr[*i] == L::X).collect();
        if xs.len() > MEM_ENUM_LIMIT {
            return None;
        }
        let mut out = Vec::new();
        let mut outside = false;
        for m in 0u64..(1u64 << xs.len()) {
            let mut a: i64 = 0;
            let mut huge = false;
            for (i, b) in addr.iter().enumerate() {
                let one = match b {
                    L::One => true,
                    L::Zero => false,
                    L::X => m >> xs.iter().position(|x| *x == i).unwrap() & 1 == 1,
                };
                if one {
                    if i >= 62 {
                        huge = true;
                    } else {
                        a |= 1 << i;
                    }
                }
            }
            let a = a - self.offset;
            if huge || a < 0 || a as usize >= self.size {
                outside = true;
            } else {
                out.push(a as usize);
            }
        }
        Some((out, outside))
    }

    fn read(&self, addr: &[L]) -> Vec<L> {
        let w = self.width;
        match self.candidates(addr) {
            Some((c, false)) if !c.is_empty() => {
                let mut r = self.data[c[0] * w..(c[0] + 1) * w].to_vec();
                for i in &c[1..] {
                    merge_into(&mut r, &self.data[i * w..(i + 1) * w]);
                }
                r
            }
            _ => vec![L::X; w],
        }
    }
}

enum Node {
    Comb(CombCell),
    /// Output of a register or latch (state plus asynchronous controls).
    FfOut(usize),
    /// Read port of a memory.
    MemRead(usize, usize),
}

pub struct Sim {
    pub vals: Vec<L>,
    nodes: Vec<Node>,
    order: Vec<usize>,
    /// Some nodes are in combinational loops: iterate to a fixpoint.
    cyclic: bool,
    ffs: Vec<Ff>,
    pub mems: Vec<Mem>,
    pub warnings: Vec<String>,
    /// Read data at this edge when another port writes the same word.
    collide: HashMap<Bit, L>,
    pub collision: Collision,
    /// Edges where a read and a write on different ports may hit one word.
    pub collision_count: usize,
}

/// What a read gets while another port of the memory writes the same word
/// at the same edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Collision {
    /// Either (default: depends on the RAM primitive and its mode).
    #[default]
    Unknown,
    Old,
    New,
}

fn ff_kind(kind: &str) -> bool {
    matches!(
        kind,
        "$dff"
            | "$dffe"
            | "$adff"
            | "$adffe"
            | "$sdff"
            | "$sdffe"
            | "$sdffce"
            | "$aldff"
            | "$aldffe"
            | "$dffsr"
            | "$dffsre"
            | "$dlatch"
            | "$adlatch"
            | "$dlatchsr"
            | "$sr"
            | "$ff"
    )
}

impl Sim {
    pub fn new(nl: &Netlist, clock: Option<Bit>) -> Sim {
        let mut warnings = Vec::new();
        let mut unsupported: BTreeMap<String, usize> = BTreeMap::new();
        let mut foreign = 0;
        let mut vals = vec![L::X; nl.nslots];
        vals[C0] = L::Zero;
        vals[C1] = L::One;
        let mut nodes = Vec::new();
        let mut ffs = Vec::new();
        let mut mems = Vec::new();
        for c in &nl.cells {
            if let Some(op) = Op::of(&c.kind) {
                if op == Op::Unknown {
                    *unsupported.entry(c.kind.clone()).or_default() += 1;
                }
                nodes.push(Node::Comb(CombCell::new(op, c)));
            } else if ff_kind(&c.kind) {
                let ff = make_ff(c, clock, nl);
                if !ff.clocked {
                    foreign += 1;
                }
                nodes.push(Node::FfOut(ffs.len()));
                ffs.push(ff);
            } else if c.kind == "$mem_v2" || c.kind == "$mem" {
                let mut m = make_mem(c, clock);
                for w in &mut m.wr {
                    for b in &mut w.base_addr {
                        *b = through_x_mux(nl, *b);
                    }
                }
                if m.wr.iter().any(|w| !w.clocked)
                    || m.rd.iter().any(|r| r.sync && r.addr.is_empty())
                {
                    foreign += 1;
                }
                for p in 0..m.rd.len() {
                    nodes.push(Node::MemRead(mems.len(), p));
                }
                mems.push(m);
            } else if c.kind.starts_with("$assert")
                || c.kind.starts_with("$assume")
                || c.kind.starts_with("$cover")
                || c.kind == "$check"
                || c.kind == "$print"
                || c.kind == "$scopeinfo"
            {
            } else {
                *unsupported.entry(c.kind.clone()).or_default() += 1;
                let mut cc = CombCell::new(Op::Unknown, c);
                cc.y = c.outputs.iter().flat_map(|p| c.port(p).to_vec()).collect();
                nodes.push(Node::Comb(cc));
            }
        }
        for (k, n) in &unsupported {
            warnings.push(format!(
                "{n} cell(s) of type {k} not simulated: outputs unknown"
            ));
        }
        if foreign > 0 {
            warnings.push(format!(
                "{foreign} register(s) or memories not clocked by the recorded clock edge: kept unknown"
            ));
        }
        for f in &mut ffs {
            if f.clocked {
                for (i, q) in f.q.iter().enumerate() {
                    if let Some(v) = nl.init.get(q) {
                        f.state[i] = *v;
                    }
                }
            }
        }
        let mut sim = Sim {
            vals,
            nodes,
            order: Vec::new(),
            cyclic: false,
            ffs,
            mems,
            warnings,
            collide: HashMap::new(),
            collision: Collision::Unknown,
            collision_count: 0,
        };
        sim.schedule();
        sim
    }

    fn node_io(&self, n: &Node) -> (Vec<Bit>, Vec<Bit>) {
        match n {
            Node::Comb(c) => (c.inputs().copied().collect(), c.y.clone()),
            Node::FfOut(i) => {
                let f = &self.ffs[*i];
                let mut ins: Vec<Bit> = Vec::new();
                for c in [&f.arst, &f.aload, &f.set, &f.clr] {
                    ins.extend(&c.bits);
                }
                if f.latch {
                    ins.extend(&f.en.bits);
                    ins.extend(&f.d);
                }
                if f.aload.present() {
                    ins.extend(&f.ad);
                }
                (ins, f.q.clone())
            }
            Node::MemRead(m, p) => {
                let r = &self.mems[*m].rd[*p];
                let ins = if r.sync { Vec::new() } else { r.addr.clone() };
                (ins, r.data.clone())
            }
        }
    }

    /// Topological order of the nodes (Kahn); nodes left in loops go last.
    fn schedule(&mut self) {
        let n = self.nodes.len();
        let mut driver = vec![usize::MAX; self.vals.len()];
        let io: Vec<(Vec<Bit>, Vec<Bit>)> = self.nodes.iter().map(|x| self.node_io(x)).collect();
        for (i, (_, outs)) in io.iter().enumerate() {
            for b in outs {
                if *b > 2 {
                    driver[*b] = i;
                }
            }
        }
        let mut indeg = vec![0usize; n];
        let mut users: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (i, (ins, _)) in io.iter().enumerate() {
            let mut deps: Vec<usize> = ins
                .iter()
                .filter(|b| **b < driver.len())
                .map(|b| driver[*b])
                .filter(|d| *d != usize::MAX)
                .collect();
            deps.sort_unstable();
            deps.dedup();
            for d in deps {
                if d == i {
                    indeg[i] += 1;
                    continue;
                }
                indeg[i] += 1;
                users[d].push(i);
            }
        }
        let mut queue: Vec<usize> = (0..n).filter(|i| indeg[*i] == 0).collect();
        let mut order = Vec::with_capacity(n);
        while let Some(i) = queue.pop() {
            order.push(i);
            for u in &users[i] {
                indeg[*u] -= 1;
                if indeg[*u] == 0 {
                    queue.push(*u);
                }
            }
        }
        if order.len() < n {
            let left = n - order.len();
            self.warnings.push(format!(
                "{left} cell(s) in or behind combinational loops: iterated to a fixpoint"
            ));
            let mut seen = vec![false; n];
            for i in &order {
                seen[*i] = true;
            }
            order.extend((0..n).filter(|i| !seen[*i]));
            self.cyclic = true;
        }
        self.order = order;
    }

    pub fn set(&mut self, bits: &[Bit], v: &[L]) {
        for (b, x) in bits.iter().zip(v) {
            if *b > 2 {
                self.vals[*b] = *x;
            }
        }
    }

    fn eval_node(&mut self, i: usize) -> bool {
        let (outs, v) = match &self.nodes[i] {
            Node::Comb(c) => (c.y.clone(), c.eval(&self.vals)),
            Node::FfOut(f) => {
                let f = &self.ffs[*f];
                (f.q.clone(), f.output(&self.vals))
            }
            Node::MemRead(m, p) => {
                let mem = &self.mems[*m];
                let r = &mem.rd[*p];
                let v = if r.sync {
                    r.state.clone()
                } else {
                    let a: Vec<L> = r.addr.iter().map(|b| self.vals[*b]).collect();
                    mem.read(&a)
                };
                (r.data.clone(), v)
            }
        };
        let mut changed = false;
        for (b, mut x) in outs.iter().zip(v) {
            if let Some(o) = self.collide.get(b) {
                x = *o;
            }
            if *b > 2 && self.vals[*b] != x {
                self.vals[*b] = x;
                changed = true;
            }
        }
        changed
    }

    /// Settles the combinational logic for the current inputs and state.
    pub fn settle(&mut self) {
        let order = std::mem::take(&mut self.order);
        for _ in 0..if self.cyclic { 64 } else { 1 } {
            let mut changed = false;
            for i in &order {
                changed |= self.eval_node(*i);
            }
            if !changed {
                break;
            }
        }
        self.order = order;
    }

    /// A read on one port of a memory while another port writes the same
    /// word at the same edge: which data it gets is not defined (GHDL's
    /// netlist says old, a VHDL simulator may say new), so it may be either.
    fn collisions(&mut self) {
        let mut collide = HashMap::new();
        for m in &self.mems {
            for r in m.rd.iter().filter(|r| !r.sync) {
                for w in m.wr.iter().filter(|w| w.clocked && w.base_addr != r.addr) {
                    let get = |b: &[Bit]| -> Vec<L> { b.iter().map(|x| self.vals[*x]).collect() };
                    let (ra, wa) = (get(&r.addr), get(&w.addr));
                    let n = ra.len().max(wa.len());
                    if teq(&ext(&ra, n, false), &ext(&wa, n, false)) == L::Zero {
                        continue;
                    }
                    let (en, data) = (get(&w.en), get(&w.data));
                    if en.iter().all(|e| *e == L::Zero) {
                        continue;
                    }
                    self.collision_count += 1;
                    let same = teq(&ext(&ra, n, false), &ext(&wa, n, false));
                    for i in 0..r.data.len().min(data.len()) {
                        let e = en.get(i).copied().unwrap_or(L::Zero);
                        if e == L::Zero {
                            continue;
                        }
                        let old = self.vals[r.data[i]];
                        let v = match (self.collision, same.and(e)) {
                            (Collision::New, L::One) => data[i],
                            (Collision::New, _) | (Collision::Unknown, _) => old.merge(data[i]),
                            (Collision::Old, _) => old,
                        };
                        let cur = collide.get(&r.data[i]).copied().unwrap_or(v);
                        collide.insert(r.data[i], cur.merge(v));
                    }
                }
            }
        }
        if !collide.is_empty() && self.collision != Collision::Old {
            self.collide = collide;
            self.settle();
            self.collide.clear();
        }
    }

    /// FPGA power-up: registers and memory words without an initial value
    /// start at 0 rather than unknown.
    pub fn power_up_zero(&mut self) {
        for f in self.ffs.iter_mut().filter(|f| f.clocked) {
            for v in &mut f.state {
                if *v == L::X {
                    *v = L::Zero;
                }
            }
        }
        for m in &mut self.mems {
            for v in &mut m.data {
                if *v == L::X {
                    *v = L::Zero;
                }
            }
        }
    }

    /// The rising clock edge.
    pub fn tick(&mut self) {
        self.collisions();
        let vals = &self.vals;
        let next: Vec<Option<Vec<L>>> = self
            .ffs
            .iter()
            .map(|f| {
                if f.clocked || f.latch {
                    Some(f.next(vals))
                } else {
                    None
                }
            })
            .collect();
        for (f, n) in self.ffs.iter_mut().zip(next) {
            if f.latch {
                f.was_open = f.en.on(vals, 0);
            }
            if let Some(n) = n {
                f.state = n;
            }
        }
        for m in &mut self.mems {
            let old = m.clone();
            for w in &old.wr {
                let addr: Vec<L> = w.addr.iter().map(|b| vals[*b]).collect();
                let data: Vec<L> = w.data.iter().map(|b| vals[*b]).collect();
                let en: Vec<L> = w.en.iter().map(|b| vals[*b]).collect();
                if en.iter().all(|e| *e == L::Zero) {
                    continue;
                }
                let exact = count_x(&addr) == 0;
                let cands = if w.clocked {
                    old.candidates(&addr)
                } else {
                    None
                };
                let cands = cands.map(|c| c.0).unwrap_or_else(|| (0..m.size).collect());
                for word in cands {
                    for i in 0..m.width {
                        let cur = &mut m.data[word * m.width + i];
                        let e = if w.clocked { en[i] } else { L::X };
                        *cur = match (e, exact) {
                            (L::Zero, _) => *cur,
                            (L::One, true) => data[i],
                            _ => cur.merge(data[i]),
                        };
                    }
                }
            }
            for p in 0..m.rd.len() {
                if !m.rd[p].sync {
                    continue;
                }
                let r = &m.rd[p];
                let en = r.en.first().map(|b| vals[*b]).unwrap_or(L::One);
                let addr: Vec<L> = r.addr.iter().map(|b| vals[*b]).collect();
                let src = if r.transparent { &*m } else { &old };
                let v = src.read(&addr);
                let st = r.state.clone();
                m.rd[p].state = (0..v.len()).map(|i| L::mux(en, st[i], v[i])).collect();
            }
        }
    }

    pub fn mem_bits(&self) -> (usize, usize) {
        let total: usize = self.mems.iter().map(|m| m.data.len()).sum();
        let known = self
            .mems
            .iter()
            .map(|m| m.data.iter().filter(|b| b.known()).count())
            .sum();
        (known, total)
    }
}

fn make_ff(c: &Cell, clock: Option<Bit>, _nl: &Netlist) -> Ff {
    let q = c.port("Q").to_vec();
    let n = q.len();
    let latch = c.kind.contains("latch");
    let has_clk = c.has_port("CLK");
    let clk_ok =
        has_clk && clock.is_some() && c.port("CLK") == [clock.unwrap()] && c.flag("CLK_POLARITY");
    let clocked = clk_ok || (!has_clk && !latch && c.kind == "$sr");
    let en = if c.has_port("EN") {
        Ctrl::new(c, "EN", "EN_POLARITY")
    } else {
        Ctrl::default()
    };
    let val = |p: &str| ext(&c.bits(p), n, false);
    Ff {
        d: c.port("D").to_vec(),
        state: vec![L::X; n],
        clocked: clocked || (latch && !has_clk),
        latch,
        en,
        srst: if c.has_port("SRST") {
            Ctrl::new(c, "SRST", "SRST_POLARITY")
        } else {
            Ctrl::default()
        },
        srst_val: val("SRST_VALUE"),
        ce_over_srst: c.kind == "$sdffce",
        arst: if c.has_port("ARST") {
            Ctrl::new(c, "ARST", "ARST_POLARITY")
        } else {
            Ctrl::default()
        },
        arst_val: val("ARST_VALUE"),
        aload: if c.has_port("ALOAD") {
            Ctrl::new(c, "ALOAD", "ALOAD_POLARITY")
        } else {
            Ctrl::default()
        },
        ad: c.port("AD").to_vec(),
        set: if c.has_port("SET") {
            Ctrl::new(c, "SET", "SET_POLARITY")
        } else {
            Ctrl::default()
        },
        clr: if c.has_port("CLR") {
            Ctrl::new(c, "CLR", "CLR_POLARITY")
        } else {
            Ctrl::default()
        },
        was_open: L::X,
        q,
    }
}

/// Follows `$mux` cells whose other input is X, the way `proc` gates a
/// write address with its enable.
fn through_x_mux(nl: &Netlist, mut b: Bit) -> Bit {
    for _ in 0..8 {
        let next = nl.cells.iter().filter(|c| c.kind == "$mux").find_map(|c| {
            let i = c.port("Y").iter().position(|y| *y == b)?;
            let (a, bb) = (c.port("A")[i], c.port("B")[i]);
            match (a, bb) {
                (2, o) | (o, 2) => Some(o),
                _ => None,
            }
        });
        match next {
            Some(n) => b = n,
            None => break,
        }
    }
    b
}

fn make_mem(c: &Cell, clock: Option<Bit>) -> Mem {
    let width = c.int("WIDTH") as usize;
    let size = c.int("SIZE") as usize;
    let abits = c.int("ABITS") as usize;
    let nrd = c.int("RD_PORTS") as usize;
    let nwr = c.int("WR_PORTS") as usize;
    let mut data = ext(&c.bits("INIT"), width * size, false);
    let init = c.bits("INIT");
    for (i, v) in data.iter_mut().enumerate() {
        *v = init.get(i).copied().unwrap_or(L::X);
    }
    let chunk = |p: &str, i: usize, w: usize| -> Vec<Bit> {
        c.port(p)
            .get(i * w..(i + 1) * w)
            .map(|s| s.to_vec())
            .unwrap_or_default()
    };
    let clk_ok = |p: &str, pol: &str, i: usize| {
        clock.is_some() && chunk(p, i, 1) == [clock.unwrap()] && c.flag_bit(pol, i)
    };
    let rd = (0..nrd)
        .map(|i| {
            let sync = c.flag_bit("RD_CLK_ENABLE", i);
            RdPort {
                addr: chunk("RD_ADDR", i, abits),
                data: chunk("RD_DATA", i, width),
                en: chunk("RD_EN", i, 1),
                sync,
                transparent: (0..nwr).any(|j| c.flag_bit("RD_TRANSPARENCY_MASK", i * nwr + j))
                    || c.flag_bit("RD_TRANSPARENT", i),
                state: vec![L::X; width],
            }
        })
        .map(|mut r| {
            if r.sync && !clk_ok("RD_CLK", "RD_CLK_POLARITY", 0) {
                r.addr.clear();
            }
            r
        })
        .collect();
    let wr = (0..nwr)
        .map(|i| WrPort {
            addr: chunk("WR_ADDR", i, abits),
            base_addr: chunk("WR_ADDR", i, abits),
            data: chunk("WR_DATA", i, width),
            en: chunk("WR_EN", i, width),
            clocked: c.flag_bit("WR_CLK_ENABLE", i) && clk_ok("WR_CLK", "WR_CLK_POLARITY", i),
        })
        .collect();
    let name = match c.params.get("MEMID") {
        Some(super::netlist::Param::Str(s)) => s.trim_start_matches('\\').to_string(),
        _ => c.name.clone(),
    };
    Mem {
        name,
        width,
        size,
        offset: c.int("OFFSET"),
        data,
        rd,
        wr,
    }
}
