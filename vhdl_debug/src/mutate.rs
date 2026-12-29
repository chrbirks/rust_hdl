// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Small source edits ("candidate fixes") at given lines.
//!
//! Each edit replaces byte ranges of the original text, so layout and
//! comments stay as they are. Edits that do not compile are filtered later.

use crate::tokens::{tokenize, Tok};
use std::collections::{BTreeMap, BTreeSet};
use vhdl_syntax::syntax::NodeKind;
use vhdl_syntax::tokens::{Keyword as K, TokenKind as T};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct Mutant {
    /// Line the edit is about (1-based).
    pub line: u32,
    pub edits: Vec<Edit>,
    /// Human readable, e.g. "`<` -> `<=`".
    pub what: String,
    /// Template family, for ranking and statistics.
    pub family: &'static str,
}

impl Mutant {
    pub fn apply(&self, src: &[u8]) -> Vec<u8> {
        let mut edits = self.edits.clone();
        edits.sort_by_key(|e| e.start);
        let mut out = Vec::with_capacity(src.len() + 64);
        let mut pos = 0;
        for e in &edits {
            out.extend_from_slice(&src[pos..e.start]);
            out.extend_from_slice(e.text.as_bytes());
            pos = e.end;
        }
        out.extend_from_slice(&src[pos..]);
        out
    }
}

/// A dotted name such as `r.cnt` (token index range, inclusive start, exclusive end).
#[derive(Debug, Clone)]
struct Name {
    first: usize,
    last: usize,
    text: String,
}

struct Ctx<'a> {
    src: &'a [u8],
    toks: &'a [Tok],
    /// Token index of `<=` that is a signal assignment.
    assign: BTreeSet<usize>,
    /// Simple statements: (first token, index of `;`).
    stmts: Vec<(usize, usize)>,
    /// Conditions of if/elsif: (first token, last token) inclusive.
    conds: Vec<(usize, usize)>,
    names: Vec<Name>,
    /// Names used like single bits (compared with or assigned '0'/'1').
    bits: BTreeSet<String>,
}

fn starts_stmt(t: &Tok) -> bool {
    matches!(t.kind, T::SemiColon | T::RightArrow)
        || t.is_kw(K::Then)
        || t.is_kw(K::Else)
        || t.is_kw(K::Begin)
        || t.is_kw(K::Loop)
        || t.is_kw(K::Generate)
}

impl<'a> Ctx<'a> {
    fn new(src: &'a [u8], toks: &'a [Tok]) -> Ctx<'a> {
        let n = toks.len();
        let mut in_cond = vec![false; n];
        let mut assign = BTreeSet::new();
        let mut stmts = Vec::new();
        let mut conds = Vec::new();
        let mut cond_start: Option<usize> = None;
        let mut depth = 0i32;
        let mut stmt_start = 0usize;
        let mut stmt_has_assign = false;
        let mut stmt_kw = false;
        for i in 0..n {
            let t = &toks[i];
            match t.kind {
                T::LeftPar => depth += 1,
                T::RightPar => depth -= 1,
                _ => {}
            }
            if t.is_kw(K::If) || t.is_kw(K::Elsif) {
                cond_start = Some(i + 1);
            } else if t.is_kw(K::When) && stmt_has_assign {
                // Conditional assignment: `x <= a when c else b;`
                cond_start = Some(i + 1);
            } else if let Some(cs) = cond_start {
                if depth == 0 && (t.is_kw(K::Then) || t.is_kw(K::Else) || t.kind == T::SemiColon) {
                    if t.is_kw(K::Then) && i > cs {
                        conds.push((cs, i - 1));
                    }
                    cond_start = None;
                } else {
                    in_cond[i] = true;
                }
            }
            if t.kind == T::LTE && depth == 0 && !in_cond[i] && !stmt_has_assign && !stmt_kw {
                assign.insert(i);
                stmt_has_assign = true;
            }
            if t.kind == T::ColonEq && depth == 0 && !stmt_kw {
                stmt_has_assign = true;
            }
            if i == stmt_start && matches!(t.kind, T::Keyword(_)) && !t.is_kw(K::Null) {
                stmt_kw = true;
            }
            if t.kind == T::SemiColon && stmt_has_assign && !stmt_kw {
                stmts.push((stmt_start, i));
            }
            if starts_stmt(t) {
                stmt_start = i + 1;
                stmt_has_assign = false;
                stmt_kw = false;
            } else if t.kind == T::Colon && i == stmt_start + 1 {
                // label
                stmt_start = i + 1;
            }
        }
        let names = find_names(toks);
        let mut ctx = Ctx {
            src,
            toks,
            assign,
            stmts,
            conds,
            names,
            bits: BTreeSet::new(),
        };
        ctx.bits = ctx.find_bits();
        ctx
    }

    fn find_bits(&self) -> BTreeSet<String> {
        let mut bits = BTreeSet::new();
        for nm in &self.names {
            let next = self.toks.get(nm.last);
            let lit = self.toks.get(nm.last + 1);
            if let (Some(op), Some(lit)) = (next, lit) {
                let is_op = matches!(op.kind, T::EQ | T::NE | T::LTE | T::ColonEq);
                let is_bit =
                    lit.kind == T::CharacterLiteral && (lit.text == "'0'" || lit.text == "'1'");
                if is_op && is_bit {
                    bits.insert(nm.text.clone());
                }
            }
        }
        bits
    }

    fn text(&self, a: usize, b: usize) -> String {
        String::from_utf8_lossy(&self.src[self.toks[a].start..self.toks[b].end]).into_owned()
    }

    fn orig(&self, i: usize) -> &str {
        std::str::from_utf8(&self.src[self.toks[i].start..self.toks[i].end]).unwrap_or("")
    }
}

fn find_names(toks: &[Tok]) -> Vec<Name> {
    let mut names = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        if toks[i].kind == T::Identifier && (i == 0 || toks[i - 1].kind != T::Dot) {
            let first = i;
            let mut j = i + 1;
            while j + 1 < toks.len() && toks[j].kind == T::Dot && toks[j + 1].kind == T::Identifier
            {
                j += 2;
            }
            let text = toks[first..j]
                .iter()
                .map(|t| t.text.as_str())
                .collect::<String>();
            names.push(Name {
                first,
                last: j,
                text,
            });
            i = j;
        } else {
            i += 1;
        }
    }
    names
}

fn swap_op(kind: T) -> &'static [&'static str] {
    match kind {
        T::LT => &["<=", ">", ">="],
        T::LTE => &["<", ">=", ">"],
        T::GT => &[">=", "<", "<="],
        T::GTE => &[">", "<=", "<"],
        T::EQ => &["/="],
        T::NE => &["="],
        T::Plus => &["-"],
        T::Minus => &["+"],
        _ => &[],
    }
}

fn swap_kw(kw: K) -> &'static [&'static str] {
    match kw {
        K::And => &["or"],
        K::Or => &["and", "xor"],
        K::Xor => &["or", "xnor"],
        K::Nand => &["and"],
        K::Nor => &["or"],
        K::Xnor => &["xor"],
        K::Downto => &["to"],
        _ => &[],
    }
}

/// Generates candidate edits touching the given lines.
pub fn mutants(src: &[u8], lines: &BTreeSet<u32>) -> Vec<Mutant> {
    let toks = tokenize(src);
    let ctx = Ctx::new(src, &toks);
    let mut out = Vec::new();
    let on = |i: usize| lines.contains(&toks[i].line);
    let mk = |i: usize, text: String, what: String, family| Mutant {
        line: toks[i].line,
        edits: vec![Edit {
            start: toks[i].start,
            end: toks[i].end,
            text,
        }],
        what,
        family,
    };

    for (i, t) in toks.iter().enumerate() {
        if !on(i) {
            continue;
        }
        // Operators.
        let relational = matches!(t.kind, T::LT | T::GT | T::GTE | T::EQ | T::NE)
            || (t.kind == T::LTE && !ctx.assign.contains(&i));
        if relational || matches!(t.kind, T::Plus | T::Minus) {
            for r in swap_op(t.kind) {
                out.push(mk(
                    i,
                    r.to_string(),
                    format!("`{}` -> `{r}`", ctx.orig(i)),
                    "operator",
                ));
            }
        }
        if let T::Keyword(kw) = t.kind {
            for r in swap_kw(kw) {
                out.push(mk(
                    i,
                    r.to_string(),
                    format!("`{}` -> `{r}`", ctx.orig(i)),
                    "operator",
                ));
            }
            if kw == K::Not {
                out.push(Mutant {
                    line: t.line,
                    edits: vec![Edit {
                        start: t.start,
                        end: toks.get(i + 1).map_or(t.end, |n| n.start),
                        text: String::new(),
                    }],
                    what: "remove `not`".into(),
                    family: "negation",
                });
            }
        }
        // Literals.
        if t.kind == T::CharacterLiteral {
            let flip = match t.text.as_str() {
                "'0'" => Some("'1'"),
                "'1'" => Some("'0'"),
                _ => None,
            };
            if let Some(f) = flip {
                out.push(mk(
                    i,
                    f.into(),
                    format!("`{}` -> `{f}`", t.text),
                    "constant",
                ));
            }
        }
        if t.kind == T::AbstractLiteral && t.text.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(v) = t.text.parse::<i64>() {
                for d in [-1i64, 1] {
                    let nv = v + d;
                    if nv >= 0 {
                        out.push(mk(
                            i,
                            nv.to_string(),
                            format!("`{v}` -> `{nv}`"),
                            "constant",
                        ));
                    }
                }
            }
        }
        if t.kind == T::Identifier {
            let swap = match t.text.as_str() {
                "rising_edge" => Some("falling_edge"),
                "falling_edge" => Some("rising_edge"),
                "true" => Some("false"),
                "false" => Some("true"),
                _ => None,
            };
            if let Some(s) = swap {
                out.push(mk(
                    i,
                    s.into(),
                    format!("`{}` -> `{s}`", ctx.orig(i)),
                    "constant",
                ));
            }
        }
    }

    // Names: swap with a related name (e.g. `r.x` <-> `v.x`, `a_rd` <-> `a_wr`).
    let families = name_families(&ctx);
    for nm in &ctx.names {
        if !on(nm.first) {
            continue;
        }
        if let Some(alts) = families.get(&nm.text) {
            for alt in alts {
                out.push(Mutant {
                    line: toks[nm.first].line,
                    edits: vec![Edit {
                        start: toks[nm.first].start,
                        end: toks[nm.last - 1].end,
                        text: alt.clone(),
                    }],
                    what: format!("`{}` -> `{alt}`", ctx.text(nm.first, nm.last - 1)),
                    family: "name",
                });
            }
        }
    }

    // Conditions: negate, or add a single-bit term.
    for &(a, b) in &ctx.conds {
        if !(a..=b).any(on) {
            continue;
        }
        let cond = ctx.text(a, b);
        let line = toks[a].line;
        let span = |text: String| Edit {
            start: toks[a].start,
            end: toks[b].end,
            text,
        };
        out.push(Mutant {
            line,
            edits: vec![span(format!("not ({cond})"))],
            what: "negate condition".into(),
            family: "condition",
        });
        for bit in &ctx.bits {
            if cond.to_lowercase().contains(bit.as_str()) {
                continue;
            }
            for (op, val) in [("and", "'0'"), ("and", "'1'"), ("or", "'1'")] {
                out.push(Mutant {
                    line,
                    edits: vec![span(format!("({cond}) {op} {bit} = {val}"))],
                    what: format!("add `{op} {bit} = {val}` to condition"),
                    family: "condition",
                });
            }
        }
    }

    // Statements: remove, or guard with a single-bit condition.
    for &(a, semi) in &ctx.stmts {
        if !(a..=semi).any(on) {
            continue;
        }
        let line = toks[a].line;
        let stmt = ctx.text(a, semi);
        let whole = Edit {
            start: toks[a].start,
            end: toks[semi].end,
            text: "null;".into(),
        };
        out.push(Mutant {
            line,
            edits: vec![whole],
            what: format!("remove `{}`", one_line(&stmt)),
            family: "statement",
        });
        let target = ctx.text(a, a);
        for bit in &ctx.bits {
            if stmt.to_lowercase().starts_with(bit.as_str()) || bit.starts_with(&target) {
                continue;
            }
            for val in ["'0'", "'1'"] {
                out.push(Mutant {
                    line,
                    edits: vec![
                        Edit {
                            start: toks[a].start,
                            end: toks[a].start,
                            text: format!("if {bit} = {val} then "),
                        },
                        Edit {
                            start: toks[semi].end,
                            end: toks[semi].end,
                            text: " end if;".into(),
                        },
                    ],
                    what: format!("only when `{bit} = {val}`: `{}`", one_line(&stmt)),
                    family: "guard",
                });
            }
        }
    }
    out.extend(moves(src, lines));
    let mut seen = BTreeSet::new();
    out.retain(|m| {
        let key: Vec<_> = m
            .edits
            .iter()
            .map(|e| (e.start, e.end, e.text.clone()))
            .collect();
        seen.insert(key)
    });
    out
}

/// The design unit holding every edit, if it is an architecture or package
/// body, as text with the lines before it blanked.
///
/// Analysing only that unit keeps the entity or package (and everything
/// depending on it) valid, so nothing else needs analysing again.
pub fn secondary_unit(src: &[u8], edits: &[Edit]) -> Option<(Vec<u8>, Vec<u8>)> {
    let (file, _) = vhdl_syntax::parser::parse(src);
    let lo = edits.iter().map(|e| e.start).min()?;
    let hi = edits.iter().map(|e| e.end).max()?;
    let unit = file.children().find(|u| {
        let r = u.range();
        u.kind() == NodeKind::DesignUnit && r.start <= lo && hi <= r.end
    })?;
    let secondary = unit.children().any(|c| {
        c.kind() == NodeKind::ArchitectureBody
            || c.kind() == NodeKind::PackageBody
            || c.descendants()
                .take(2)
                .any(|d| matches!(d.kind(), NodeKind::ArchitectureBody | NodeKind::PackageBody))
    });
    if !secondary {
        return None;
    }
    let r = unit.range();
    let delta: isize = edits
        .iter()
        .map(|e| e.text.len() as isize - (e.end - e.start) as isize)
        .sum();
    let blank = |upto: usize| -> Vec<u8> {
        src[..upto]
            .iter()
            .filter(|b| **b == b'\n')
            .map(|_| b'\n')
            .collect()
    };
    let m = Mutant {
        line: 0,
        edits: edits.to_vec(),
        what: String::new(),
        family: "",
    };
    let mutated = m.apply(src);
    let end = (r.end as isize + delta) as usize;
    let mut new = blank(r.start);
    new.extend_from_slice(&mutated[r.start..end]);
    let mut orig = blank(r.start);
    orig.extend_from_slice(&src[r.clone()]);
    Some((new, orig))
}

/// Moves a sequential statement to another place in the same list.
///
/// Fixes of the kind "this check must come after that update" are common in
/// two-process code, and no token edit can express them.
fn moves(src: &[u8], lines: &BTreeSet<u32>) -> Vec<Mutant> {
    let (file, _) = vhdl_syntax::parser::parse(src);
    let line_of = |off: usize| 1 + src[..off].iter().filter(|b| **b == b'\n').count() as u32;
    let mut out = Vec::new();
    for list in file.descendants() {
        if !matches!(
            list.kind(),
            NodeKind::SequenceOfStatements | NodeKind::ProcessStatementPart
        ) {
            continue;
        }
        let stmts: Vec<_> = list
            .children()
            .map(|c| (c.range(), c.text_range()))
            .collect();
        if stmts.len() < 2 || stmts.len() > 12 {
            continue;
        }
        for (j, (rj, tj)) in stmts.iter().enumerate() {
            let touched =
                (line_of(tj.start)..=line_of(tj.end.saturating_sub(1))).any(|l| lines.contains(&l));
            if !touched {
                continue;
            }
            let moved = String::from_utf8_lossy(&src[rj.clone()]).into_owned();
            for (i, (ri, _)) in stmts.iter().enumerate() {
                if i == j || i == j + 1 {
                    continue;
                }
                // Insert before statement i (or at the end of the list).
                let at = if i < stmts.len() {
                    ri.start
                } else {
                    unreachable!()
                };
                let mut edits = vec![
                    Edit {
                        start: rj.start,
                        end: rj.end,
                        text: String::new(),
                    },
                    Edit {
                        start: at,
                        end: at,
                        text: moved.clone(),
                    },
                ];
                edits.sort_by_key(|e| e.start);
                out.push(Mutant {
                    line: line_of(tj.start),
                    edits,
                    what: format!(
                        "move `{}` before line {}",
                        one_line(&String::from_utf8_lossy(&src[tj.clone()])),
                        line_of(stmts[i].1.start)
                    ),
                    family: "move",
                });
            }
            // To the end of the list.
            if j + 1 < stmts.len() {
                let end = stmts.last().unwrap().0.end;
                out.push(Mutant {
                    line: line_of(tj.start),
                    edits: vec![
                        Edit {
                            start: rj.start,
                            end: rj.end,
                            text: String::new(),
                        },
                        Edit {
                            start: end,
                            end,
                            text: moved.clone(),
                        },
                    ],
                    what: format!(
                        "move `{}` to the end of its block",
                        one_line(&String::from_utf8_lossy(&src[tj.clone()]))
                    ),
                    family: "move",
                });
            }
        }
    }
    out
}

fn one_line(s: &str) -> String {
    let s: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.len() > 60 {
        format!(
            "{}...",
            &s[..s.char_indices().nth(57).map_or(s.len(), |(i, _)| i)]
        )
    } else {
        s
    }
}

/// Related names: same fields under prefixes that both occur (`r.x`/`v.x`),
/// or names that differ in one `_`-separated part.
fn name_families(ctx: &Ctx) -> BTreeMap<String, Vec<String>> {
    let all: BTreeSet<&str> = ctx.names.iter().map(|n| n.text.as_str()).collect();
    let mut fam: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let originals: BTreeMap<&str, String> = ctx
        .names
        .iter()
        .map(|n| (n.text.as_str(), ctx.text(n.first, n.last - 1)))
        .collect();
    for a in &all {
        let pa: Vec<&str> = a.split('.').collect();
        for b in &all {
            if a == b {
                continue;
            }
            let pb: Vec<&str> = b.split('.').collect();
            let related = if pa.len() == pb.len() && pa.len() > 1 {
                // Same field path, different record: r.x <-> v.x
                pa[1..] == pb[1..]
            } else if pa.len() == 1 && pb.len() == 1 {
                differ_in_one_part(pa[0], pb[0])
            } else {
                false
            };
            if related {
                fam.entry(a.to_string())
                    .or_default()
                    .push(originals[b].clone());
            }
        }
    }
    for v in fam.values_mut() {
        v.truncate(6);
    }
    fam
}

fn differ_in_one_part(a: &str, b: &str) -> bool {
    let pa: Vec<&str> = a.split('_').collect();
    let pb: Vec<&str> = b.split('_').collect();
    if pa.len() != pb.len() || pa.len() < 2 {
        return false;
    }
    pa.iter().zip(&pb).filter(|(x, y)| x != y).count() == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_all(src: &str, line: u32) -> Vec<String> {
        let lines = [line].into_iter().collect();
        mutants(src.as_bytes(), &lines)
            .iter()
            .map(|m| String::from_utf8(m.apply(src.as_bytes())).unwrap())
            .collect()
    }

    #[test]
    fn relational_but_not_assignment() {
        let src = "architecture a of e is begin\nprocess begin\nif c < 3 then\nx <= y;\nend if;\nend process;\nend;";
        let m = apply_all(src, 3);
        assert!(m.iter().any(|s| s.contains("if c <= 3 then")));
        let m = apply_all(src, 4);
        assert!(!m.iter().any(|s| s.contains("x < y")));
        assert!(m.iter().any(|s| s.contains("null;")));
    }

    #[test]
    fn record_prefix_swap() {
        let src = "begin\nv.cnt := r.cnt + 1;\nif v.cnt = 2 then end if;\n";
        let m = apply_all(src, 2);
        assert!(m.iter().any(|s| s.contains("v.cnt := v.cnt + 1;")));
        assert!(m.iter().any(|s| s.contains("v.cnt := r.cnt - 1;")));
    }

    #[test]
    fn move_statement() {
        let src = "architecture a of e is begin\nprocess begin\n  a := 1;\n  b := 2;\n  c := 3;\nend process;\nend;";
        let m = apply_all(src, 5);
        assert!(m
            .iter()
            .any(|s| s.contains("begin\n  c := 3;\n  a := 1;\n  b := 2;\nend")));
    }

    #[test]
    fn architecture_only() {
        let src =
            "library ieee;\nentity e is end;\narchitecture a of e is begin\n  b <= c;\nend;\n";
        let at = src.find("c;").unwrap();
        let e = Edit {
            start: at,
            end: at + 1,
            text: "not c".into(),
        };
        let (new, orig) = secondary_unit(src.as_bytes(), &[e]).unwrap();
        assert_eq!(
            String::from_utf8(new).unwrap(),
            "\n\narchitecture a of e is begin\n  b <= not c;\nend;"
        );
        assert!(String::from_utf8(orig).unwrap().ends_with("b <= c;\nend;"));
        let at = src.find("e is end").unwrap();
        let e = Edit {
            start: at,
            end: at + 1,
            text: "f".into(),
        };
        assert!(secondary_unit(src.as_bytes(), &[e]).is_none());
    }

    #[test]
    fn guard_with_bit() {
        let src = "begin\nif a = '1' then\nv.wr := '1';\nend if;\nif r.drop = '1' then end if;\n";
        let m = apply_all(src, 3);
        assert!(m
            .iter()
            .any(|s| s.contains("if r.drop = '0' then v.wr := '1'; end if;")));
    }
}
