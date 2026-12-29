// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! VHDL names for netlist bits.
//!
//! The design hierarchy and the types of all signals come from
//! `ghdl -r TOP --dump-rti`. GHDL synthesis packs a composite signal into one
//! vector: record fields from the LSB up in declaration order, array elements
//! from the MSB down starting at the left index.

use super::netlist::{Bit, Netlist};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    Logic(Base),
    /// Type name and literals.
    Enum(String, Vec<String>),
    Int {
        lo: i64,
        hi: i64,
    },
    Real,
    Array {
        dims: Vec<Range>,
        elem: Box<Ty>,
    },
    Record(Vec<(String, Ty)>),
    Unknown,
}

/// One-bit scalar types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base {
    StdULogic,
    Bit,
    Boolean,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Range {
    pub left: i64,
    pub right: i64,
    /// Literal names when the index type is an enumeration.
    pub lits: Option<Vec<String>>,
}

impl Range {
    pub fn len(&self) -> usize {
        ((self.left - self.right).unsigned_abs() + 1) as usize
    }

    pub fn downto(&self) -> bool {
        self.left > self.right
    }

    /// Index values from left to right.
    pub fn indices(&self) -> Vec<i64> {
        let n = self.len() as i64;
        let step = if self.downto() { -1 } else { 1 };
        (0..n).map(|k| self.left + k * step).collect()
    }

    fn show(&self, i: i64) -> String {
        match &self.lits {
            Some(l) => l.get(i as usize).cloned().unwrap_or_else(|| i.to_string()),
            None => i.to_string(),
        }
    }
}

fn clog2(n: u64) -> usize {
    let mut b = 0;
    while (1u64 << b) < n {
        b += 1;
    }
    b
}

impl Ty {
    pub fn width(&self) -> usize {
        match self {
            Ty::Logic(_) => 1,
            Ty::Enum(_, l) => clog2(l.len() as u64),
            Ty::Int { lo, hi } => int_width(*lo, *hi),
            Ty::Real => 64,
            Ty::Array { dims, elem } => {
                dims.iter().map(|d| d.len()).product::<usize>() * elem.width()
            }
            Ty::Record(f) => f.iter().map(|(_, t)| t.width()).sum(),
            Ty::Unknown => 0,
        }
    }
}

pub fn int_width(lo: i64, hi: i64) -> usize {
    if lo >= 0 {
        clog2(hi as u64 + 1)
    } else {
        // Smallest two's complement width holding both bounds.
        (1..=64)
            .find(|n| {
                let min = -(1i128 << (n - 1));
                let max = (1i128 << (n - 1)) - 1;
                lo as i128 >= min && hi as i128 <= max
            })
            .unwrap_or(64)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum LeafKind {
    Bit(Base),
    /// One-dimensional array of a one-bit type, with its index range.
    Vector(Range, Base),
    /// Type name and literals.
    Enum(String, Vec<String>),
    Int {
        signed: bool,
    },
    Other,
}

/// One named, displayable piece of a signal.
#[derive(Debug, Clone)]
pub struct Leaf {
    /// VHDL name with `.` hierarchy, e.g. `u_core.r.cnt`.
    pub name: String,
    /// LSB first.
    pub bits: Vec<Bit>,
    pub kind: LeafKind,
    /// Index of the declaring signal in `Names::signals`.
    pub signal: usize,
}

#[derive(Debug, Clone)]
pub struct Signal {
    /// VHDL path, e.g. `g(0).u.s`.
    pub path: String,
    /// Wire name in the flat netlist, e.g. `g_n1_u.s`.
    pub net: String,
    pub ty: Ty,
    /// Type as GHDL prints it (for generated benches).
    pub type_text: String,
    pub top_port: bool,
    pub mapped: bool,
}

#[derive(Debug, Default)]
pub struct Names {
    pub signals: Vec<Signal>,
    pub leaves: Vec<Leaf>,
    by_name: HashMap<String, usize>,
    /// Generics of the top entity: name and type.
    pub generics: Vec<(String, String)>,
}

// ---- dump-rti parsing ----

#[derive(Debug)]
struct Node {
    kind: String,
    text: String,
    children: Vec<Node>,
}

fn parse_tree(text: &str) -> Vec<Node> {
    let mut roots: Vec<Node> = Vec::new();
    let mut stack: Vec<(usize, Node)> = Vec::new();
    fn close(stack: &mut Vec<(usize, Node)>, roots: &mut Vec<Node>) {
        let (_, n) = stack.pop().unwrap();
        match stack.last_mut() {
            Some((_, p)) => p.children.push(n),
            None => roots.push(n),
        }
    }
    for line in text.lines() {
        let indent = line.len() - line.trim_start().len();
        let l = line.trim_start();
        let Some(rest) = l.strip_prefix("ghdl_rtik_") else {
            continue;
        };
        let (kind, text) = split_kind(rest);
        while stack.last().is_some_and(|(i, _)| *i >= indent) {
            close(&mut stack, &mut roots);
        }
        stack.push((
            indent,
            Node {
                kind,
                text,
                children: Vec::new(),
            },
        ));
    }
    while !stack.is_empty() {
        close(&mut stack, &mut roots);
    }
    roots
}

/// Splits `signal, D=1, sloc=6:10; r: r_t := ...` into kind and the part
/// after the attributes.
fn split_kind(rest: &str) -> (String, String) {
    let kind_end = rest.find([',', ':']).unwrap_or(rest.len());
    let kind = rest[..kind_end].to_string();
    let after = &rest[kind_end..];
    // Objects: "...; name: type := value"; scopes and types: "...: text".
    if let Some(p) = after.find("; ") {
        if !after[..p].contains(": ") {
            return (kind, after[p + 2..].to_string());
        }
    }
    let t = match after.find(": ") {
        Some(p) => &after[p + 2..],
        None => after.trim_start_matches([',', ':']),
    };
    (kind, t.to_string())
}

#[derive(Debug, Clone)]
enum Def {
    Ty(Ty),
    /// Unbounded array type: element type text.
    Array {
        elem: String,
    },
    /// Constrained array subtype.
    ArraySub {
        ranges: String,
        base: String,
        elem: Option<String>,
    },
    Record(Vec<(String, String)>),
    Alias(String),
    Scalar {
        base: String,
        lo: String,
        hi: String,
    },
}

type Scope = HashMap<String, Def>;

fn count_lits(s: &str) -> Vec<String> {
    // "(a, b, 'c', ',')" -> literals, minding character literals.
    let inner = s.trim().trim_start_matches('(').trim_end_matches(')');
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = inner.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' && i + 2 < chars.len() && chars[i + 2] == '\'' {
            cur.extend(&chars[i..i + 3]);
            i += 3;
            continue;
        }
        if c == ',' {
            out.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
        i += 1;
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn def_of(node: &Node) -> Option<(String, Def)> {
    let (name, rhs) = node.text.split_once(" is ")?;
    let name = name.trim().to_lowercase();
    let rhs = rhs.trim();
    let def = match node.kind.as_str() {
        "type_b1" | "type_b2" | "type_e8" | "type_e32" => match name.as_str() {
            "std_ulogic" => Def::Ty(Ty::Logic(Base::StdULogic)),
            "bit" => Def::Ty(Ty::Logic(Base::Bit)),
            "boolean" => Def::Ty(Ty::Logic(Base::Boolean)),
            _ => Def::Ty(Ty::Enum(name.clone(), count_lits(rhs))),
        },
        "subtype_scalar" => {
            let (base, range) = match rhs.split_once(" range ") {
                Some((b, r)) => (b.trim().to_lowercase(), r),
                None => (String::new(), rhs),
            };
            let (lo, hi) = split_range(range)?;
            Def::Scalar { base, lo, hi }
        }
        "type_array" => {
            let r = rhs.strip_prefix("array ")?;
            let (_, elem) = r.split_once(" of ")?;
            Def::Array {
                elem: elem.trim().to_string(),
            }
        }
        "subtype_array" => {
            // "base (ranges) of elem", or "base (ranges)" for a vector.
            let (head, elem) = match rhs.split_once(" of ") {
                Some((h, e)) => (h, Some(e.trim().to_string())),
                None => (rhs, None),
            };
            let p = head.find('(')?;
            Def::ArraySub {
                ranges: head[p..].trim().to_string(),
                base: head[..p].trim().to_lowercase(),
                elem,
            }
        }
        "type_record" => Def::Record(
            node.children
                .iter()
                .filter(|c| c.kind == "element")
                .filter_map(|c| {
                    let (n, t) = c.text.split_once(": ")?;
                    Some((n.trim().to_lowercase(), t.trim().to_string()))
                })
                .collect(),
        ),
        "subtype_unbounded_array" | "subtype_record" | "subtype_unbounded_record" => {
            let base = rhs.split([' ', '(']).next()?.to_lowercase();
            Def::Alias(base)
        }
        _ => return None,
    };
    Some((name, def))
}

/// `"0 to 7"` -> ("0", "7") as (left, right).
fn split_range(r: &str) -> Option<(String, String)> {
    let r = r.trim();
    for sep in [" downto ", " to "] {
        if let Some((a, b)) = r.split_once(sep) {
            return Some((a.trim().to_string(), b.trim().to_string()));
        }
    }
    None
}

/// Splits at top-level commas.
fn split_top(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut cur = String::new();
    let mut in_char = 0;
    for c in s.chars() {
        if in_char > 0 {
            in_char -= 1;
            cur.push(c);
            continue;
        }
        match c {
            '\'' => {
                in_char = 2;
                cur.push(c);
            }
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                out.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// Splits `name (a)(b)` into name and the parenthesised groups.
fn groups(s: &str) -> (String, Vec<String>) {
    let s = s.trim();
    let Some(p) = s.find('(') else {
        return (s.to_lowercase(), Vec::new());
    };
    let name = s[..p].trim().to_lowercase();
    let mut out = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    let b: Vec<char> = s[p..].chars().collect();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == '\'' && i + 2 < b.len() && b[i + 2] == '\'' {
            i += 3;
            continue;
        }
        if c == '(' {
            if depth == 0 {
                start = i + 1;
            }
            depth += 1;
        } else if c == ')' {
            depth -= 1;
            if depth == 0 {
                out.push(b[start..i].iter().collect());
            }
        }
        i += 1;
    }
    (name, out)
}

struct Resolver<'a> {
    scopes: Vec<&'a Scope>,
}

impl Resolver<'_> {
    fn lookup(&self, name: &str) -> Option<&Def> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }

    /// Value of a bound: an integer or an enumeration literal position.
    fn bound(&self, s: &str) -> Option<(i64, Option<Vec<String>>)> {
        if let Ok(v) = s.parse::<i64>() {
            return Some((v, None));
        }
        let s = s.to_lowercase();
        for scope in self.scopes.iter().rev() {
            for d in scope.values() {
                if let Def::Ty(Ty::Enum(_, l)) = d {
                    if let Some(p) = l.iter().position(|x| x.to_lowercase() == s) {
                        return Some((p as i64, Some(l.clone())));
                    }
                }
            }
        }
        // std_ulogic literals
        let ul = [
            "'u'", "'x'", "'0'", "'1'", "'z'", "'w'", "'l'", "'h'", "'-'",
        ];
        if let Some(p) = ul.iter().position(|x| *x == s) {
            return Some((p as i64, None));
        }
        None
    }

    fn range(&self, r: &str) -> Option<Range> {
        let (l, h) = split_range(r)?;
        let (left, lits) = self.bound(&l)?;
        let (right, _) = self.bound(&h)?;
        Some(Range { left, right, lits })
    }

    fn named(&self, name: &str, depth: usize) -> Option<Ty> {
        if depth > 32 {
            return None;
        }
        match self.lookup(name)? {
            Def::Ty(t) => Some(t.clone()),
            Def::Alias(b) => self.named(b, depth + 1),
            Def::Record(fields) => {
                let mut out = Vec::new();
                for (n, t) in fields {
                    out.push((n.clone(), self.expr(t, depth + 1)?));
                }
                Some(Ty::Record(out))
            }
            Def::Scalar { base, lo, hi } => self.scalar(base, lo, hi, depth),
            Def::ArraySub { ranges, base, elem } => {
                let (_, g) = groups(ranges);
                let dims = split_top(g.first()?)
                    .iter()
                    .map(|r| self.range(r))
                    .collect::<Option<Vec<_>>>()?;
                let elem = match elem {
                    Some(e) => e.clone(),
                    None => self.array_elem(base, depth + 1)?,
                };
                Some(Ty::Array {
                    dims,
                    elem: Box::new(self.expr(&elem, depth + 1)?),
                })
            }
            // Unbounded: only usable with constraints.
            Def::Array { .. } => None,
        }
    }

    fn scalar(&self, base: &str, lo: &str, hi: &str, depth: usize) -> Option<Ty> {
        if base.is_empty() {
            return match (lo.parse::<i64>(), hi.parse::<i64>()) {
                (Ok(a), Ok(b)) => Some(Ty::Int {
                    lo: a.min(b),
                    hi: a.max(b),
                }),
                _ => Some(Ty::Real),
            };
        }
        match self.named(base, depth + 1)? {
            Ty::Int { .. } => {
                let a: i64 = lo.parse().ok()?;
                let b: i64 = hi.parse().ok()?;
                Some(Ty::Int {
                    lo: a.min(b),
                    hi: a.max(b),
                })
            }
            t => Some(t),
        }
    }

    fn array_elem(&self, name: &str, depth: usize) -> Option<String> {
        match self.lookup(name)? {
            Def::Array { elem, .. } => Some(elem.clone()),
            Def::ArraySub { elem: Some(e), .. } => Some(e.clone()),
            Def::ArraySub { base, .. } if depth < 32 => self.array_elem(base, depth + 1),
            Def::Alias(b) if depth < 32 => self.array_elem(b, depth + 1),
            _ => None,
        }
    }

    fn expr(&self, text: &str, depth: usize) -> Option<Ty> {
        if depth > 32 {
            return None;
        }
        let text = text.trim();
        if let Some((base, r)) = text.split_once(" range ") {
            let (lo, hi) = split_range(r)?;
            return self.scalar(&base.trim().to_lowercase(), &lo, &hi, depth);
        }
        let (name, gs) = groups(text);
        if gs.is_empty() {
            return self.named(&name, depth + 1);
        }
        let dims = split_top(&gs[0])
            .iter()
            .map(|r| self.range(r))
            .collect::<Option<Vec<_>>>()?;
        let elem_text = self.array_elem(&name, depth + 1)?;
        let elem = if gs.len() > 1 {
            let (en, _) = groups(&elem_text);
            let mut t = en;
            for g in &gs[1..] {
                t = format!("{t} ({g})");
            }
            self.expr(&t, depth + 1)?
        } else {
            self.expr(&elem_text, depth + 1)?
        };
        Some(Ty::Array {
            dims,
            elem: Box::new(elem),
        })
    }
}

fn local_scope(node: &Node) -> Scope {
    let mut s = Scope::new();
    for c in &node.children {
        if let Some((n, d)) = def_of(c) {
            s.insert(n, d);
        }
        // Types of the entity (in ports) are listed under it.
        if c.kind == "entity" {
            for e in &c.children {
                if let Some((n, d)) = def_of(e) {
                    s.insert(n, d);
                }
            }
        }
    }
    s
}

struct Walker<'a> {
    out: Vec<Signal>,
    generics: Vec<(String, String)>,
    globals: &'a Scope,
}

impl Walker<'_> {
    fn object(&mut self, c: &Node, scopes: &[&Scope], vp: &str, np: &str, top: bool) {
        let Some((name, rest)) = c.text.split_once(": ") else {
            return;
        };
        let type_text = rest.split(" := ").next().unwrap_or(rest).trim().to_string();
        let mut chain = vec![self.globals];
        chain.extend(scopes);
        let r = Resolver { scopes: chain };
        let ty = r.expr(&type_text, 0).unwrap_or(Ty::Unknown);
        let name = name.trim().to_lowercase();
        self.out.push(Signal {
            path: format!("{vp}{name}"),
            net: format!("{np}{name}"),
            ty,
            type_text,
            top_port: top && c.kind == "port",
            mapped: false,
        });
    }

    fn walk(&mut self, node: &Node, scopes: &[&Scope], vp: &str, np: &str, top: bool) {
        let local = local_scope(node);
        let mut sc: Vec<&Scope> = scopes.to_vec();
        sc.push(&local);
        for c in &node.children {
            match c.kind.as_str() {
                "entity" => {
                    for e in &c.children {
                        if e.kind == "port" {
                            self.object(e, &sc, vp, np, top);
                        } else if e.kind == "generic" && top {
                            if let Some((n, t)) = e.text.split_once(": ") {
                                let t = t.split(" := ").next().unwrap_or(t);
                                self.generics
                                    .push((n.trim().to_lowercase(), t.trim().to_string()));
                            }
                        }
                    }
                }
                "signal" | "port" => self.object(c, &sc, vp, np, top),
                "instance" => {
                    let label = c.text.trim().to_lowercase();
                    let vp2 = format!("{vp}{label}.");
                    let np2 = format!("{np}{label}.");
                    for a in Self::archs(c) {
                        self.walk(a, &[], &vp2, &np2, false);
                    }
                }
                "for_generate" => {
                    let label = c.text.trim().to_lowercase();
                    let bodies = c.children.iter().filter(|b| b.kind == "generate_body");
                    for (k, b) in bodies.enumerate() {
                        let it = b
                            .children
                            .iter()
                            .find(|x| x.kind == "iterator")
                            .and_then(|x| x.text.rsplit(":= ").next())
                            .map(|s| s.trim().to_lowercase())
                            .unwrap_or_else(|| k.to_string());
                        let vp2 = format!("{vp}{label}({it}).");
                        let np2 = format!("{np}{label}_n{}_", k + 1);
                        self.walk(b, &sc, &vp2, &np2, false);
                    }
                }
                "if_generate" | "case_generate" | "block" => {
                    let label = c.text.trim().to_lowercase();
                    let vp2 = format!("{vp}{label}.");
                    let np2 = format!("{np}{label}_");
                    let bodies: Vec<&Node> = c
                        .children
                        .iter()
                        .filter(|b| b.kind == "generate_body")
                        .collect();
                    if bodies.is_empty() {
                        self.walk(c, &sc, &vp2, &np2, false);
                    } else {
                        for b in bodies {
                            self.walk(b, &sc, &vp2, &np2, false);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn archs(n: &Node) -> Vec<&Node> {
        let mut out = Vec::new();
        for c in &n.children {
            // With a component the architecture sits below its last port.
            if c.kind == "architecture" {
                out.push(c);
            } else if matches!(c.kind.as_str(), "component" | "instance" | "port") {
                out.extend(Self::archs(c));
            }
        }
        out
    }
}

/// What `dump-rti` tells about the elaborated design.
#[derive(Debug, Default)]
pub struct Rti {
    pub signals: Vec<Signal>,
    /// Generics of the top entity: name and type.
    pub generics: Vec<(String, String)>,
}

/// Signals of the design below the top architecture in `dump-rti` output.
pub fn read_rti(text: &str) -> Rti {
    let roots = parse_tree(text);
    let mut globals = Scope::new();
    for r in &roots {
        if r.kind == "package" {
            globals.extend(local_scope(r));
        }
    }
    let Some(top) = roots.iter().rev().find(|r| r.kind == "architecture") else {
        return Rti::default();
    };
    let mut w = Walker {
        out: Vec::new(),
        generics: Vec::new(),
        globals: &globals,
    };
    w.walk(top, &[], "", "", true);
    Rti {
        signals: w.out,
        generics: w.generics,
    }
}

fn flatten(ty: &Ty, name: &str, offset: usize, out: &mut Vec<(String, usize, usize, LeafKind)>) {
    match ty {
        Ty::Logic(b) => out.push((name.to_string(), offset, 1, LeafKind::Bit(*b))),
        Ty::Enum(n, l) => out.push((
            name.to_string(),
            offset,
            ty.width(),
            LeafKind::Enum(n.clone(), l.clone()),
        )),
        Ty::Int { lo, .. } => out.push((
            name.to_string(),
            offset,
            ty.width(),
            LeafKind::Int { signed: *lo < 0 },
        )),
        Ty::Real | Ty::Unknown => out.push((name.to_string(), offset, ty.width(), LeafKind::Other)),
        Ty::Array { dims, elem } => {
            if let (1, Ty::Logic(b)) = (dims.len(), &**elem) {
                out.push((
                    name.to_string(),
                    offset,
                    dims[0].len(),
                    LeafKind::Vector(dims[0].clone(), *b),
                ));
                return;
            }
            let ew = elem.width();
            let mut idx: Vec<Vec<String>> = vec![Vec::new()];
            for d in dims {
                let mut next = Vec::new();
                for p in &idx {
                    for i in d.indices() {
                        let mut q = p.clone();
                        q.push(d.show(i));
                        next.push(q);
                    }
                }
                idx = next;
            }
            let n = idx.len();
            for (k, ix) in idx.iter().enumerate() {
                let off = offset + (n - 1 - k) * ew;
                flatten(elem, &format!("{name}({})", ix.join(",")), off, out);
            }
        }
        Ty::Record(fields) => {
            let mut off = offset;
            for (f, t) in fields {
                flatten(t, &format!("{name}.{f}"), off, out);
                off += t.width();
            }
        }
    }
}

/// Normalises a user-written name: `r[cnt]` and `u/r:cnt` become `u.r.cnt`.
pub fn normalise(name: &str) -> String {
    let mut s = name.trim().to_lowercase();
    s = s.trim_start_matches(['.', '/', ':']).to_string();
    let re = regex::Regex::new(r"\[([a-z_][a-z0-9_]*)\]").unwrap();
    s = re.replace_all(&s, ".$1").to_string();
    s.replace(['/', ':'], ".")
}

impl Names {
    pub fn build(rti: Rti, nl: &Netlist) -> Names {
        let mut signals = rti.signals;
        let wires: HashMap<String, &[Bit]> = nl
            .wires
            .iter()
            .map(|w| (w.name.to_lowercase(), w.bits.as_slice()))
            .collect();
        let mut names = Names {
            generics: rti.generics,
            ..Default::default()
        };
        for (si, s) in signals.iter_mut().enumerate() {
            let Some(bits) = wires.get(&s.net) else {
                continue;
            };
            let mut parts = Vec::new();
            if s.ty.width() == bits.len() && s.ty != Ty::Unknown {
                flatten(&s.ty, &s.path, 0, &mut parts);
            } else {
                parts.push((s.path.clone(), 0, bits.len(), LeafKind::Other));
            }
            s.mapped = true;
            for (name, off, w, kind) in parts {
                names.add(Leaf {
                    name,
                    bits: bits[off..off + w].to_vec(),
                    kind,
                    signal: si,
                });
            }
        }
        names.signals = signals;
        names
    }

    fn add(&mut self, leaf: Leaf) {
        self.by_name
            .insert(leaf.name.to_lowercase(), self.leaves.len());
        self.leaves.push(leaf);
    }

    /// Bits (LSB first) for a name: a leaf, or one element of a vector leaf
    /// such as `r.cnt(3)`.
    pub fn resolve(&self, name: &str) -> Option<(usize, Vec<Bit>)> {
        let n = normalise(name);
        if let Some(i) = self.by_name.get(&n) {
            return Some((*i, self.leaves[*i].bits.clone()));
        }
        let (base, idx) = n.strip_suffix(')')?.rsplit_once('(')?;
        let i = *self.by_name.get(base)?;
        let LeafKind::Vector(r, _) = &self.leaves[i].kind else {
            return None;
        };
        let k: i64 = idx.trim().parse().ok()?;
        let pos = r.indices().iter().position(|x| *x == k)?;
        let lsb = r.len() - 1 - pos;
        Some((i, vec![self.leaves[i].bits[lsb]]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RTI: &str = "\
ghdl_rtik_package, D=1, sloc=2:9: p
 ghdl_rtik_type_e8: col_t is (red, green, blue, black, white)
 ghdl_rtik_type_record: rec_t is record
  ghdl_rtik_element: c: col_t
  ghdl_rtik_element: i: integer range -3 to 9
  ghdl_rtik_element: v: std_ulogic_vector (2 downto 0)
ghdl_rtik_package, D=1, sloc=1:1: standard
 ghdl_rtik_type_b1: boolean is (false, true)
 ghdl_rtik_subtype_scalar, D=0: integer is -2147483648 to 2147483647
ghdl_rtik_package, D=1, sloc=56:9: std_logic_1164
 ghdl_rtik_type_e8: std_ulogic is ('U', 'X', '0', '1', 'Z', 'W', 'L', 'H', '-')
 ghdl_rtik_type_array: std_ulogic_vector is array (natural range <>) of std_ulogic
 ghdl_rtik_subtype_scalar, D=0: std_logic is std_ulogic range 'U' to '-'
ghdl_rtik_architecture, D=1, sloc=14:14: rtl
 ghdl_rtik_entity, D=1, sloc=13:8: h
  ghdl_rtik_port, D=1, sloc=13:19; clk: std_logic := 'U'
 ghdl_rtik_subtype_array: arr_t is arr_t (0 to 1) of rec_t
 ghdl_rtik_signal, D=1, sloc=15:10; a: arr_t := ((c => blue))
 ghdl_rtik_for_generate, D=2, sloc=21:3: g
  ghdl_rtik_generate_body, D=3, sloc=22:5:
   ghdl_rtik_iterator, D=3, sloc=21:11; k: integer range 5 downto 4 := 5
   ghdl_rtik_instance, sloc=24:5: ui
    ghdl_rtik_architecture, D=1, sloc=10:14: rtl
     ghdl_rtik_signal, D=1, sloc=10:35; s: std_ulogic_vector (0 to 3) := \"UUUU\"
";

    #[test]
    fn hierarchy_and_types() {
        let rti = read_rti(RTI);
        assert!(rti.generics.is_empty());
        let sigs = rti.signals;
        let names: Vec<(&str, &str, usize)> = sigs
            .iter()
            .map(|s| (s.path.as_str(), s.net.as_str(), s.ty.width()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("clk", "clk", 1),
                ("a", "a", 22),
                ("g(5).ui.s", "g_n1_ui.s", 4)
            ]
        );
        let mut leaves = Vec::new();
        flatten(&sigs[1].ty, "a", 0, &mut leaves);
        let l: Vec<(String, usize, usize)> =
            leaves.iter().map(|x| (x.0.clone(), x.1, x.2)).collect();
        assert_eq!(
            l,
            vec![
                ("a(0).c".into(), 11, 3),
                ("a(0).i".into(), 14, 5),
                ("a(0).v".into(), 19, 3),
                ("a(1).c".into(), 0, 3),
                ("a(1).i".into(), 3, 5),
                ("a(1).v".into(), 8, 3),
            ]
        );
    }

    #[test]
    fn widths() {
        assert_eq!(int_width(-3, 9), 5);
        assert_eq!(int_width(0, 20), 5);
        assert_eq!(int_width(0, 2147483647), 31);
        assert_eq!(int_width(-2147483648, 2147483647), 32);
        assert_eq!(normalise("U_Core/R[cnt]"), "u_core.r.cnt");
    }
}
