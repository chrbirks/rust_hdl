// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Sound three-valued evaluation of yosys combinational cells.

use super::logic::*;
use super::netlist::{Bit, Cell};

/// Unknown input bits up to which a cell is evaluated exactly, by trying
/// every value they could have.
const ENUM_LIMIT: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Not,
    Pos,
    Neg,
    And,
    Or,
    Xor,
    Xnor,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    DivFloor,
    ModFloor,
    Shl,
    Shr,
    Sshr,
    Shift,
    Shiftx,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    LogicNot,
    LogicAnd,
    LogicOr,
    ReduceAnd,
    ReduceOr,
    ReduceXor,
    ReduceXnor,
    Mux,
    Pmux,
    Bmux,
    Demux,
    Bwmux,
    Tribuf,
    Lut,
    /// Anything we cannot evaluate: outputs stay unknown.
    Unknown,
}

impl Op {
    pub fn of(kind: &str) -> Option<Op> {
        use Op::*;
        Some(match kind {
            "$not" => Not,
            "$pos" | "$buf" => Pos,
            "$neg" => Neg,
            "$and" => And,
            "$or" => Or,
            "$xor" => Xor,
            "$xnor" => Xnor,
            "$add" => Add,
            "$sub" => Sub,
            "$mul" => Mul,
            "$div" => Div,
            "$mod" => Mod,
            "$divfloor" => DivFloor,
            "$modfloor" => ModFloor,
            "$shl" | "$sshl" => Shl,
            "$shr" => Shr,
            "$sshr" => Sshr,
            "$shift" => Shift,
            "$shiftx" => Shiftx,
            "$lt" => Lt,
            "$le" => Le,
            "$gt" => Gt,
            "$ge" => Ge,
            "$eq" | "$eqx" => Eq,
            "$ne" | "$nex" => Ne,
            "$logic_not" => LogicNot,
            "$logic_and" => LogicAnd,
            "$logic_or" => LogicOr,
            "$reduce_and" => ReduceAnd,
            "$reduce_or" | "$reduce_bool" => ReduceOr,
            "$reduce_xor" => ReduceXor,
            "$reduce_xnor" => ReduceXnor,
            "$mux" => Mux,
            "$pmux" => Pmux,
            "$bmux" => Bmux,
            "$demux" => Demux,
            "$bwmux" => Bwmux,
            "$tribuf" => Tribuf,
            "$lut" => Lut,
            "$pow" | "$sop" | "$anyconst" | "$anyseq" | "$anyinit" | "$allconst" | "$allseq"
            | "$initstate" => Unknown,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct CombCell {
    pub op: Op,
    pub a: Vec<Bit>,
    pub b: Vec<Bit>,
    pub s: Vec<Bit>,
    pub y: Vec<Bit>,
    pub a_signed: bool,
    pub b_signed: bool,
    pub width: usize,
    pub lut: Vec<L>,
}

impl CombCell {
    pub fn new(op: Op, c: &Cell) -> CombCell {
        let s = if op == Op::Tribuf {
            c.port("EN").to_vec()
        } else {
            c.port("S").to_vec()
        };
        let (a, b) = if op == Op::Unknown {
            (Vec::new(), Vec::new())
        } else {
            (c.port("A").to_vec(), c.port("B").to_vec())
        };
        CombCell {
            op,
            a,
            b,
            s,
            y: c.outputs.iter().flat_map(|p| c.port(p).to_vec()).collect(),
            a_signed: c.flag("A_SIGNED"),
            b_signed: c.flag("B_SIGNED"),
            width: c.int("WIDTH").max(0) as usize,
            lut: c.bits("LUT"),
        }
    }

    pub fn inputs(&self) -> impl Iterator<Item = &Bit> {
        self.a.iter().chain(&self.b).chain(&self.s)
    }

    pub fn eval(&self, vals: &[L]) -> Vec<L> {
        let get = |bits: &[Bit]| -> Vec<L> { bits.iter().map(|b| vals[*b]).collect() };
        let yw = self.y.len();
        let mut y = eval_op(self, &get(&self.a), &get(&self.b), &get(&self.s), yw);
        y.resize(yw, L::X);
        y
    }
}

fn arith_width(c: &CombCell, a: &[L], b: &[L], yw: usize) -> (usize, bool) {
    (a.len().max(b.len()).max(yw), c.a_signed && c.b_signed)
}

fn bool_out(r: L, yw: usize) -> Vec<L> {
    let mut v = vec![L::Zero; yw];
    if yw > 0 {
        v[0] = r;
    }
    v
}

/// Exact evaluation, by enumeration when few bits are unknown.
fn exact(ins: &[&[L]], f: &mut dyn FnMut(&[Vec<bool>]) -> Vec<L>) -> Option<Vec<L>> {
    if ins.iter().all(|v| all_known(v)) {
        let b: Vec<Vec<bool>> = ins.iter().map(|v| to_bools(v)).collect();
        return Some(f(&b));
    }
    enumerate(ins, ENUM_LIMIT, f)
}

/// `y[i] = a[i + amount]` (right) or `a[i - amount]` (left).
fn shift_bits(a: &[L], amount: i64, yw: usize, fill_lo: L, fill_hi: L, left: bool) -> Vec<L> {
    (0..yw)
        .map(|i| {
            let src = if left {
                i as i64 - amount
            } else {
                i as i64 + amount
            };
            if src < 0 {
                fill_lo
            } else if (src as usize) < a.len() {
                a[src as usize]
            } else {
                fill_hi
            }
        })
        .collect()
}

/// Integer from concrete bits, saturating far beyond any vector width.
fn amount(b: &[bool], signed: bool) -> i64 {
    let n = b.len();
    let neg = signed && n > 0 && b[n - 1];
    let mut v: i64 = 0;
    for (i, x) in b.iter().enumerate() {
        if *x != neg {
            if i >= 40 {
                return if neg { -(1 << 40) } else { 1 << 40 };
            }
            v |= 1 << i;
        }
    }
    if neg {
        -v - 1
    } else {
        v
    }
}

fn eval_op(c: &CombCell, a: &[L], b: &[L], s: &[L], yw: usize) -> Vec<L> {
    use Op::*;
    match c.op {
        Not => tnot(&ext(a, yw, c.a_signed)),
        Pos => ext(a, yw, c.a_signed),
        Neg => tsub(&vec![L::Zero; yw], &ext(a, yw, c.a_signed)),
        And | Or | Xor | Xnor => {
            let (w, sg) = arith_width(c, a, b, yw);
            let (x, y) = (ext(a, w, sg), ext(b, w, sg));
            x.iter()
                .zip(&y)
                .take(yw)
                .map(|(p, q)| match c.op {
                    And => p.and(*q),
                    Or => p.or(*q),
                    Xor => p.xor(*q),
                    _ => p.xor(*q).not(),
                })
                .collect()
        }
        Add | Sub => {
            let (w, sg) = arith_width(c, a, b, yw);
            let (x, y) = (ext(a, w, sg), ext(b, w, sg));
            let r = exact(&[&x, &y], &mut |v| {
                from_bools(&if c.op == Add {
                    badd(&v[0], &v[1], false)
                } else {
                    bsub(&v[0], &v[1])
                })
            })
            .unwrap_or_else(|| {
                if c.op == Add {
                    tadd(&x, &y, L::Zero)
                } else {
                    tsub(&x, &y)
                }
            });
            r[..yw].to_vec()
        }
        Mul => {
            let (w, sg) = arith_width(c, a, b, yw);
            let (x, y) = (ext(a, w, sg), ext(b, w, sg));
            let r = exact(&[&x, &y], &mut |v| from_bools(&bmul(&v[0], &v[1])))
                .unwrap_or_else(|| tmul(&x, &y));
            r[..yw].to_vec()
        }
        Div | Mod | DivFloor | ModFloor => {
            let (w, sg) = arith_width(c, a, b, yw);
            let (x, y) = (ext(a, w, sg), ext(b, w, sg));
            let op = c.op;
            exact(&[&x, &y], &mut |v| {
                let qr = if sg {
                    bdivmod_s(&v[0], &v[1])
                } else {
                    bdivmod_u(&v[0], &v[1])
                };
                let Some((q, r)) = qr else {
                    return vec![L::X; w];
                };
                // Floor variants differ when the signs differ and r != 0.
                let adjust = sg
                    && matches!(op, DivFloor | ModFloor)
                    && !bzero(&r)
                    && (v[0][w - 1] != v[1][w - 1]);
                let one: Vec<bool> = (0..w).map(|i| i == 0).collect();
                from_bools(&match op {
                    Div => q,
                    DivFloor if adjust => bsub(&q, &one),
                    DivFloor => q,
                    ModFloor if adjust => badd(&r, &v[1], false),
                    _ => r,
                })
            })
            .map(|r| r[..yw].to_vec())
            .unwrap_or_else(|| vec![L::X; yw])
        }
        Shl | Shr | Sshr | Shift => {
            let w = a.len().max(yw);
            let x = ext(a, w, c.a_signed);
            let fill = if c.op == Sshr && c.a_signed {
                x.last().copied().unwrap_or(L::Zero)
            } else {
                L::Zero
            };
            let bs = c.b_signed && c.op == Shift;
            enumerate(&[b], ENUM_LIMIT, &mut |v| {
                let n = amount(&v[0], bs);
                if c.op == Shl {
                    shift_bits(&x, n, yw, L::Zero, fill, true)
                } else if n < 0 {
                    shift_bits(&x, -n, yw, L::Zero, fill, true)
                } else {
                    shift_bits(&x, n, yw, L::Zero, fill, false)
                }
            })
            .unwrap_or_else(|| vec![L::X; yw])
        }
        Shiftx => enumerate(&[b], ENUM_LIMIT, &mut |v| {
            let n = amount(&v[0], c.b_signed);
            shift_bits(a, n, yw, L::X, L::X, false)
        })
        .unwrap_or_else(|| vec![L::X; yw]),
        Lt | Le | Gt | Ge => {
            let w = a.len().max(b.len());
            let sg = c.a_signed && c.b_signed;
            let (x, y) = (ext(a, w, sg), ext(b, w, sg));
            let r = match c.op {
                Lt => tlt(&x, &y, sg),
                Gt => tlt(&y, &x, sg),
                Le => tlt(&y, &x, sg).not(),
                _ => tlt(&x, &y, sg).not(),
            };
            bool_out(r, yw)
        }
        Eq | Ne => {
            let w = a.len().max(b.len());
            let sg = c.a_signed && c.b_signed;
            let r = teq(&ext(a, w, sg), &ext(b, w, sg));
            bool_out(if c.op == Eq { r } else { r.not() }, yw)
        }
        LogicNot => bool_out(reduce_or(a).not(), yw),
        LogicAnd => bool_out(reduce_or(a).and(reduce_or(b)), yw),
        LogicOr => bool_out(reduce_or(a).or(reduce_or(b)), yw),
        ReduceAnd => bool_out(reduce_and(a), yw),
        ReduceOr => bool_out(reduce_or(a), yw),
        ReduceXor => bool_out(reduce_xor(a), yw),
        ReduceXnor => bool_out(reduce_xor(a).not(), yw),
        Mux => {
            let sel = s.first().copied().unwrap_or(L::X);
            (0..yw).map(|i| L::mux(sel, a[i], b[i])).collect()
        }
        Bwmux => (0..yw).map(|i| L::mux(s[i], a[i], b[i])).collect(),
        Pmux => pmux(a, b, s, yw),
        Bmux => {
            let w = c.width;
            enumerate(&[s], ENUM_LIMIT, &mut |v| {
                let i = amount(&v[0], false) as usize;
                a.get(i * w..(i + 1) * w)
                    .map(|x| x.to_vec())
                    .unwrap_or_else(|| vec![L::X; w])
            })
            .unwrap_or_else(|| vec![L::X; yw])
        }
        Demux => {
            let w = c.width;
            enumerate(&[s], ENUM_LIMIT, &mut |v| {
                let i = amount(&v[0], false) as usize;
                let mut y = vec![L::Zero; yw];
                if (i + 1) * w <= yw {
                    y[i * w..(i + 1) * w].copy_from_slice(&a[..w]);
                }
                y
            })
            .unwrap_or_else(|| vec![L::X; yw])
        }
        Tribuf => {
            let en = s.first().copied().unwrap_or(L::X);
            (0..yw)
                .map(|i| if en == L::One { a[i] } else { L::X })
                .collect()
        }
        Lut => enumerate(&[a], ENUM_LIMIT, &mut |v| {
            let i = amount(&v[0], false) as usize;
            vec![c.lut.get(i).copied().unwrap_or(L::X)]
        })
        .map(|r| ext(&r, yw, false))
        .unwrap_or_else(|| vec![L::X; yw]),
        Unknown => vec![L::X; yw],
    }
}

/// Parallel mux: `A` when no select bit is set, `B[i]` when only bit i is,
/// undefined (X) when several are.
fn pmux(a: &[L], b: &[L], s: &[L], w: usize) -> Vec<L> {
    let ones: Vec<usize> = (0..s.len()).filter(|i| s[*i] == L::One).collect();
    let xs: Vec<usize> = (0..s.len()).filter(|i| s[*i] == L::X).collect();
    let word = |i: usize| b[i * w..(i + 1) * w].to_vec();
    match (ones.len(), xs.len()) {
        (0, 0) => a[..w].to_vec(),
        (1, 0) => word(ones[0]),
        (0, 1) => {
            let mut r = a[..w].to_vec();
            merge_into(&mut r, &word(xs[0]));
            r
        }
        _ => vec![L::X; w],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(op: Op, aw: usize, bw: usize, yw: usize, signed: bool) -> CombCell {
        CombCell {
            op,
            a: (3..3 + aw).collect(),
            b: (3 + aw..3 + aw + bw).collect(),
            s: Vec::new(),
            y: (0..yw).collect(),
            a_signed: signed,
            b_signed: signed,
            width: 0,
            lut: Vec::new(),
        }
    }

    fn run(c: &CombCell, a: &str, b: &str) -> String {
        let mut vals = vec![L::Zero, L::One, L::X];
        vals.extend(parse_msb(a).unwrap());
        vals.extend(parse_msb(b).unwrap());
        fmt_msb(&c.eval(&vals))
    }

    #[test]
    fn signed_extension() {
        assert_eq!(run(&cell(Op::Add, 2, 2, 4, true), "11", "01"), "0000");
        assert_eq!(run(&cell(Op::Add, 2, 2, 4, false), "11", "01"), "0100");
    }

    #[test]
    fn exact_mul_with_few_unknowns() {
        assert_eq!(run(&cell(Op::Mul, 2, 2, 4, false), "X1", "00"), "0000");
        assert_eq!(run(&cell(Op::Mul, 2, 2, 4, false), "X1", "10"), "0X10");
    }

    #[test]
    fn shifts() {
        assert_eq!(run(&cell(Op::Shl, 4, 2, 4, false), "0011", "01"), "0110");
        assert_eq!(run(&cell(Op::Shr, 4, 2, 4, false), "1000", "X0"), "X0X0");
        let mut c = cell(Op::Sshr, 4, 2, 4, true);
        c.b_signed = false;
        assert_eq!(run(&c, "1000", "10"), "1110");
        assert_eq!(run(&cell(Op::Shiftx, 4, 2, 2, false), "1010", "11"), "X1");
    }

    #[test]
    fn compare_and_div() {
        assert_eq!(run(&cell(Op::Lt, 3, 3, 1, true), "111", "000"), "1");
        assert_eq!(run(&cell(Op::Ge, 3, 3, 1, false), "111", "000"), "1");
        assert_eq!(run(&cell(Op::Div, 4, 4, 4, false), "1101", "0011"), "0100");
        assert_eq!(run(&cell(Op::Mod, 4, 4, 4, true), "1001", "0010"), "1111");
        assert_eq!(run(&cell(Op::Div, 4, 4, 4, false), "1101", "0000"), "XXXX");
    }

    #[test]
    fn pmux_select() {
        let a = parse_msb("00").unwrap();
        let b = parse_msb("1101").unwrap();
        assert_eq!(fmt_msb(&pmux(&a, &b, &parse_msb("10").unwrap(), 2)), "11");
        assert_eq!(fmt_msb(&pmux(&a, &b, &parse_msb("0X").unwrap(), 2)), "0X");
        assert_eq!(fmt_msb(&pmux(&a, &b, &parse_msb("11").unwrap(), 2)), "XX");
    }
}
