// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Three-valued logic (0, 1, X) and sound operators on bit vectors.
//!
//! Vectors are LSB first. A result bit is known only if it is the same for
//! every value the unknown input bits could take.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum L {
    Zero = 0,
    One = 1,
    X = 2,
}

use L::*;

impl L {
    pub fn from_bool(b: bool) -> L {
        if b {
            One
        } else {
            Zero
        }
    }

    pub fn from_char(c: char) -> Option<L> {
        match c {
            '0' | 'L' | 'l' => Some(Zero),
            '1' | 'H' | 'h' => Some(One),
            'X' | 'x' | 'U' | 'u' | 'Z' | 'z' | 'W' | 'w' | '-' => Some(X),
            _ => None,
        }
    }

    pub fn to_char(self) -> char {
        match self {
            Zero => '0',
            One => '1',
            X => 'X',
        }
    }

    pub fn known(self) -> bool {
        self != X
    }

    pub fn not(self) -> L {
        match self {
            Zero => One,
            One => Zero,
            X => X,
        }
    }

    pub fn and(self, o: L) -> L {
        match (self, o) {
            (Zero, _) | (_, Zero) => Zero,
            (One, One) => One,
            _ => X,
        }
    }

    pub fn or(self, o: L) -> L {
        match (self, o) {
            (One, _) | (_, One) => One,
            (Zero, Zero) => Zero,
            _ => X,
        }
    }

    pub fn xor(self, o: L) -> L {
        match (self, o) {
            (X, _) | (_, X) => X,
            (a, b) => L::from_bool(a != b),
        }
    }

    /// The value that covers both: equal values stay, different become X.
    pub fn merge(self, o: L) -> L {
        if self == o {
            self
        } else {
            X
        }
    }

    /// `s ? b : a`
    pub fn mux(s: L, a: L, b: L) -> L {
        match s {
            Zero => a,
            One => b,
            X => a.merge(b),
        }
    }
}

/// Parses an MSB-first string into an LSB-first vector.
pub fn parse_msb(s: &str) -> Option<Vec<L>> {
    s.chars().rev().map(L::from_char).collect()
}

/// Formats an LSB-first vector MSB first.
pub fn fmt_msb(v: &[L]) -> String {
    v.iter().rev().map(|b| b.to_char()).collect()
}

pub fn merge_into(acc: &mut [L], v: &[L]) {
    for (a, b) in acc.iter_mut().zip(v) {
        *a = a.merge(*b);
    }
}

pub fn ext(v: &[L], w: usize, signed: bool) -> Vec<L> {
    let fill = if signed {
        v.last().copied().unwrap_or(Zero)
    } else {
        Zero
    };
    (0..w).map(|i| v.get(i).copied().unwrap_or(fill)).collect()
}

pub fn count_x(v: &[L]) -> usize {
    v.iter().filter(|b| **b == X).count()
}

pub fn all_known(v: &[L]) -> bool {
    v.iter().all(|b| b.known())
}

pub fn to_bools(v: &[L]) -> Vec<bool> {
    v.iter().map(|b| *b == One).collect()
}

pub fn from_bools(v: &[bool]) -> Vec<L> {
    v.iter().map(|b| L::from_bool(*b)).collect()
}

/// Evaluates `f` for every assignment of the unknown bits of `ins` and
/// merges the results. `None` if there are more than `limit` unknown bits.
pub fn enumerate(
    ins: &[&[L]],
    limit: usize,
    f: &mut dyn FnMut(&[Vec<bool>]) -> Vec<L>,
) -> Option<Vec<L>> {
    let xs: Vec<(usize, usize)> = ins
        .iter()
        .enumerate()
        .flat_map(|(k, v)| {
            v.iter()
                .enumerate()
                .filter(|(_, b)| **b == X)
                .map(move |(i, _)| (k, i))
        })
        .collect();
    if xs.len() > limit {
        return None;
    }
    let mut cur: Vec<Vec<bool>> = ins.iter().map(|v| to_bools(v)).collect();
    let mut acc: Option<Vec<L>> = None;
    for m in 0u64..(1u64 << xs.len()) {
        for (j, (k, i)) in xs.iter().enumerate() {
            cur[*k][*i] = m >> j & 1 == 1;
        }
        let r = f(&cur);
        match &mut acc {
            None => acc = Some(r),
            Some(a) => {
                merge_into(a, &r);
                if a.iter().all(|b| *b == X) {
                    break;
                }
            }
        }
    }
    acc
}

// ---- concrete arithmetic on LSB-first bool vectors of equal width ----

pub fn badd(a: &[bool], b: &[bool], cin: bool) -> Vec<bool> {
    let mut c = cin;
    a.iter()
        .zip(b)
        .map(|(x, y)| {
            let s = x ^ y ^ c;
            c = (x & y) | (x & c) | (y & c);
            s
        })
        .collect()
}

pub fn bnot(a: &[bool]) -> Vec<bool> {
    a.iter().map(|b| !b).collect()
}

pub fn bsub(a: &[bool], b: &[bool]) -> Vec<bool> {
    badd(a, &bnot(b), true)
}

pub fn bneg(a: &[bool]) -> Vec<bool> {
    badd(&vec![false; a.len()], &bnot(a), true)
}

pub fn bmul(a: &[bool], b: &[bool]) -> Vec<bool> {
    let w = a.len();
    let mut acc = vec![false; w];
    for (i, bi) in b.iter().enumerate() {
        if *bi {
            let mut sh = vec![false; w];
            sh[i..].copy_from_slice(&a[..w - i]);
            acc = badd(&acc, &sh, false);
        }
    }
    acc
}

pub fn bult(a: &[bool], b: &[bool]) -> bool {
    for i in (0..a.len()).rev() {
        if a[i] != b[i] {
            return b[i];
        }
    }
    false
}

pub fn bslt(a: &[bool], b: &[bool]) -> bool {
    let n = a.len();
    if n == 0 {
        return false;
    }
    if a[n - 1] != b[n - 1] {
        return a[n - 1];
    }
    bult(a, b)
}

pub fn bzero(a: &[bool]) -> bool {
    a.iter().all(|b| !b)
}

/// Unsigned division; `None` on division by zero.
pub fn bdivmod_u(a: &[bool], b: &[bool]) -> Option<(Vec<bool>, Vec<bool>)> {
    if bzero(b) {
        return None;
    }
    let w = a.len();
    let mut q = vec![false; w];
    let mut r = vec![false; w];
    for i in (0..w).rev() {
        r.rotate_right(1);
        r[0] = a[i];
        if !bult(&r, b) {
            r = bsub(&r, b);
            q[i] = true;
        }
    }
    Some((q, r))
}

/// Signed division truncating towards zero (Verilog `/` and `%`).
pub fn bdivmod_s(a: &[bool], b: &[bool]) -> Option<(Vec<bool>, Vec<bool>)> {
    let n = a.len();
    let na = n > 0 && a[n - 1];
    let nb = n > 0 && b[n - 1];
    let ua = if na { bneg(a) } else { a.to_vec() };
    let ub = if nb { bneg(b) } else { b.to_vec() };
    let (q, r) = bdivmod_u(&ua, &ub)?;
    let q = if na != nb { bneg(&q) } else { q };
    let r = if na { bneg(&r) } else { r };
    Some((q, r))
}

// ---- three-valued arithmetic ----

/// Ripple-carry addition; sound because each gate is.
pub fn tadd(a: &[L], b: &[L], cin: L) -> Vec<L> {
    let mut c = cin;
    a.iter()
        .zip(b)
        .map(|(x, y)| {
            let s = x.xor(*y).xor(c);
            c = x.and(*y).or(x.and(c)).or(y.and(c));
            s
        })
        .collect()
}

pub fn tnot(a: &[L]) -> Vec<L> {
    a.iter().map(|b| b.not()).collect()
}

pub fn tsub(a: &[L], b: &[L]) -> Vec<L> {
    tadd(a, &tnot(b), One)
}

/// Multiplication: bit i of the product depends only on bits 0..=i.
pub fn tmul(a: &[L], b: &[L]) -> Vec<L> {
    let w = a.len();
    if a.iter().all(|x| *x == Zero) || b.iter().all(|x| *x == Zero) {
        return vec![Zero; w];
    }
    let first_x = |v: &[L]| v.iter().position(|x| *x == X).unwrap_or(v.len());
    let k = first_x(a).min(first_x(b));
    let p = bmul(&to_bools(&a[..k]), &to_bools(&b[..k]));
    let mut r = from_bools(&p);
    r.resize(w, X);
    r
}

/// `a < b`, from the ranges of values both could have.
pub fn tlt(a: &[L], b: &[L], signed: bool) -> L {
    let bound = |v: &[L], high: bool| -> Vec<bool> {
        let n = v.len();
        v.iter()
            .enumerate()
            .map(|(i, x)| match x {
                X => {
                    if signed && i + 1 == n {
                        !high
                    } else {
                        high
                    }
                }
                _ => *x == One,
            })
            .collect()
    };
    let lt = |x: &[bool], y: &[bool]| if signed { bslt(x, y) } else { bult(x, y) };
    let (amin, amax, bmin, bmax) = (
        bound(a, false),
        bound(a, true),
        bound(b, false),
        bound(b, true),
    );
    if lt(&amax, &bmin) {
        One
    } else if !lt(&amin, &bmax) {
        Zero
    } else {
        X
    }
}

pub fn teq(a: &[L], b: &[L]) -> L {
    let mut r = One;
    for (x, y) in a.iter().zip(b) {
        match (x, y) {
            (X, _) | (_, X) => r = X,
            _ if x != y => return Zero,
            _ => {}
        }
    }
    r
}

pub fn reduce_and(a: &[L]) -> L {
    a.iter().fold(One, |acc, b| acc.and(*b))
}

pub fn reduce_or(a: &[L]) -> L {
    a.iter().fold(Zero, |acc, b| acc.or(*b))
}

pub fn reduce_xor(a: &[L]) -> L {
    a.iter().fold(Zero, |acc, b| acc.xor(*b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Vec<L> {
        parse_msb(s).unwrap()
    }

    #[test]
    fn gates() {
        assert_eq!(Zero.and(X), Zero);
        assert_eq!(One.or(X), One);
        assert_eq!(One.and(X), X);
        assert_eq!(L::mux(X, One, One), One);
        assert_eq!(L::mux(X, One, Zero), X);
    }

    #[test]
    fn add_keeps_low_bits() {
        assert_eq!(fmt_msb(&tadd(&v("X001"), &v("0001"), Zero)), "X010");
        assert_eq!(fmt_msb(&tadd(&v("0111"), &v("0001"), Zero)), "1000");
    }

    #[test]
    fn mul_low_bits() {
        assert_eq!(fmt_msb(&tmul(&v("X011"), &v("0011"))), "X001");
        assert_eq!(fmt_msb(&tmul(&v("XXXX"), &v("0000"))), "0000");
    }

    #[test]
    fn compare_ranges() {
        assert_eq!(tlt(&v("0X1"), &v("100"), false), One);
        assert_eq!(tlt(&v("1X1"), &v("100"), false), Zero);
        assert_eq!(tlt(&v("X01"), &v("000"), true), X);
        assert_eq!(tlt(&v("X01"), &v("010"), true), One);
        assert_eq!(tlt(&v("X00"), &v("011"), true), One);
        assert_eq!(teq(&v("1X"), &v("01")), Zero);
        assert_eq!(teq(&v("1X"), &v("11")), X);
    }

    #[test]
    fn division() {
        let b = |s: &str| to_bools(&v(s));
        let (q, r) = bdivmod_s(&b("1001"), &b("0010")).unwrap(); // -7 / 2
        assert_eq!(fmt_msb(&from_bools(&q)), "1101");
        assert_eq!(fmt_msb(&from_bools(&r)), "1111");
        assert!(bdivmod_u(&b("0001"), &b("0000")).is_none());
    }

    #[test]
    fn enumeration_merges() {
        let a = v("X1");
        let r = enumerate(&[&a], 4, &mut |x| vec![L::from_bool(x[0][0])]).unwrap();
        assert_eq!(r, vec![One]);
        let r = enumerate(&[&a], 4, &mut |x| vec![L::from_bool(x[0][1])]).unwrap();
        assert_eq!(r, vec![X]);
    }
}
