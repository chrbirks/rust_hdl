// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Static data flow: which lines drive which signals, and the baseline
//! ranking for fault localisation (lines driving the wrong signal, nearest
//! first).
//!
//! The graph is flow-insensitive and context-insensitive. Reading a name in
//! an enclosing condition counts as a read (control dependence). Names are
//! lower case with record fields kept and indices dropped (`r.cnt`).

use crate::case::{Case, Role};
use crate::sim::{RunOptions, Workspace};
use anyhow::{Context, Result};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use vhdl_lang::ast::token_range::WithTokenSpan;
use vhdl_lang::ast::*;
use vhdl_lang::{
    HasTokenSpan, NullDiagnostics, Source, Token, TokenAccess, TokenId, VHDLParser, VHDLStandard,
};

/// A name as written, in the scope where it was written.
type Raw = (usize, String);
/// A name resolved to the scope that declares its root.
type Key = (usize, String);
/// Names a statement reads: (its own, with enclosing conditions).
type Reads = (Vec<Key>, Vec<Key>);

const GLOBAL: usize = 0;
/// Longest record path followed through copies (stops runaway suffixes).
const MAX_SEGMENTS: usize = 8;

#[derive(Debug, Default)]
struct Scope {
    name: String,
    parent: Option<usize>,
    decls: HashSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dir {
    In,
    Out,
    Both,
}

#[derive(Debug, Default)]
struct EntityInfo {
    scope: usize,
    ports: Vec<(String, Option<Dir>)>,
    file: usize,
}

/// One assignment of `target`, raw or resolved.
#[derive(Debug, Clone)]
struct Assign<N> {
    file: usize,
    lines: Vec<u32>,
    ctrl_lines: Vec<u32>,
    target: N,
    data: Vec<N>,
    ctrl: Vec<N>,
    /// The right-hand side is exactly this name: `x.f` then depends on `copy.f` only.
    copy: Option<N>,
}

#[derive(Debug)]
struct Assoc {
    formal: Option<String>,
    names: Vec<String>,
    plain: Option<String>,
    lines: Vec<u32>,
}

/// A procedure call; actuals of `out` parameters become assignments once
/// every procedure is known.
#[derive(Debug)]
struct Call {
    file: usize,
    lines: Vec<u32>,
    ctrl: Vec<Raw>,
    ctrl_lines: Vec<u32>,
    proc_name: Raw,
    args: Vec<(Option<String>, Option<Raw>)>,
    reads: Vec<Raw>,
}

#[derive(Debug)]
struct Inst {
    file: usize,
    scope: usize,
    entity: String,
    label: String,
    assocs: Vec<Assoc>,
    ctrl: Vec<Raw>,
    ctrl_lines: Vec<u32>,
}

/// A statement and every name it reads (conditions included), to map a
/// failing check to names.
#[derive(Debug)]
struct Stmt {
    file: usize,
    lo: u32,
    hi: u32,
    reads: Vec<Raw>,
    /// Names the statement itself reads (without enclosing conditions).
    own: Vec<Raw>,
}

#[derive(Debug)]
struct Graph {
    files: Vec<(PathBuf, Role)>,
    scopes: Vec<Scope>,
    entities: HashMap<String, EntityInfo>,
    assigns: Vec<Assign<Key>>,
    /// Statements with resolved (own, all) reads.
    stmts: Vec<(Stmt, Reads)>,
    /// (scope, root) -> assignments.
    drivers: HashMap<(usize, String), Vec<usize>>,
    /// Entities instantiated by each scope.
    instances: Vec<(usize, String)>,
    /// Scope is (inside) an entity of a design file.
    in_design: Vec<bool>,
}

fn root(name: &str) -> &str {
    name.split('.').next().unwrap_or(name)
}

/// One name is the other or a record field of it.
fn compatible(a: &str, b: &str) -> bool {
    let (s, l) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    l == s || (l.starts_with(s) && l.as_bytes()[s.len()] == b'.')
}

#[derive(Default)]
struct Builder {
    files: Vec<(PathBuf, Role)>,
    scopes: Vec<Scope>,
    entities: HashMap<String, EntityInfo>,
    entity_scopes: HashMap<String, usize>,
    assigns: Vec<Assign<Raw>>,
    insts: Vec<Inst>,
    stmts: Vec<Stmt>,
    calls: Vec<Call>,
    /// Parameters of each procedure, per overload.
    procs: HashMap<String, Vec<Vec<(String, Dir)>>>,
}

/// The subprogram whose body is walked: assignments to its parameters and
/// return statements drive the subprogram's name.
#[derive(Clone)]
struct Sub {
    scope: usize,
    name: String,
    params: HashSet<String>,
}

struct Walker<'a> {
    b: &'a mut Builder,
    toks: &'a [Token],
    file: usize,
    ctrl: Vec<(Vec<Raw>, Vec<u32>)>,
    sub: Option<Sub>,
}

fn sym(s: &impl std::fmt::Display) -> String {
    s.to_string().to_lowercase()
}

fn dir_of(m: &ModeIndication) -> Dir {
    match m {
        ModeIndication::Simple(m) => match m.mode.as_ref().map(|m| &m.item) {
            None | Some(Mode::In) => Dir::In,
            Some(Mode::Out) | Some(Mode::Buffer) => Dir::Out,
            _ => Dir::Both,
        },
        ModeIndication::View(_) => Dir::Both,
    }
}

/// Name and parameters of a procedure (`None` for functions).
fn proc_signature(spec: &SubprogramSpecification) -> Option<(String, Vec<(String, Dir)>)> {
    let SubprogramSpecification::Procedure(p) = spec else {
        return None;
    };
    let SubprogramDesignator::Identifier(name) = &p.designator.tree.item else {
        return None;
    };
    let mut params = Vec::new();
    for item in p.parameter_list.iter().flat_map(|l| &l.items) {
        if let InterfaceDeclaration::Object(o) = item {
            for id in &o.idents {
                params.push((sym(id.tree.item.name()), dir_of(&o.mode)));
            }
        }
    }
    Some((sym(name.name()), params))
}

fn designator(d: &Designator) -> Option<String> {
    match d {
        Designator::Identifier(s) => Some(sym(s.name())),
        _ => None,
    }
}

impl Builder {
    fn new() -> Builder {
        Builder {
            scopes: vec![Scope::default()],
            ..Default::default()
        }
    }

    fn scope(&mut self, name: String, parent: Option<usize>) -> usize {
        self.scopes.push(Scope {
            name,
            parent,
            decls: HashSet::new(),
        });
        self.scopes.len() - 1
    }

    fn entity_scope(&mut self, name: &str) -> usize {
        if let Some(s) = self.entity_scopes.get(name) {
            return *s;
        }
        let s = self.scope(name.to_string(), Some(GLOBAL));
        self.entity_scopes.insert(name.to_string(), s);
        s
    }

    fn add_file(&mut self, path: &Path, role: Role, source: &Source, std: VHDLStandard) {
        let file = self.files.len();
        self.files.push((path.to_path_buf(), role));
        let parser = VHDLParser::new(std);
        let design = parser.parse_design_source(source, &mut NullDiagnostics);
        for (toks, unit) in &design.design_units {
            let mut w = Walker {
                b: self,
                toks,
                file,
                ctrl: Vec::new(),
                sub: None,
            };
            w.unit(unit);
        }
    }

    fn resolve(&self, (scope, name): &Raw) -> Key {
        let r = root(name);
        let mut s = Some(*scope);
        while let Some(i) = s {
            if self.scopes[i].decls.contains(r) {
                return (i, name.clone());
            }
            s = self.scopes[i].parent;
        }
        (GLOBAL, name.clone())
    }

    fn finish(mut self) -> Graph {
        // Port maps become assignments once every entity is known.
        let insts = std::mem::take(&mut self.insts);
        let mut instances = Vec::new();
        for inst in insts {
            instances.push((inst.scope, inst.entity.clone()));
            let ent = self
                .entities
                .get(&inst.entity)
                .map(|e| (e.scope, e.ports.clone()));
            for (i, a) in inst.assocs.iter().enumerate() {
                let mk = |target: Raw, data: Vec<Raw>, copy: Option<Raw>| Assign {
                    file: inst.file,
                    lines: a.lines.clone(),
                    ctrl_lines: inst.ctrl_lines.clone(),
                    target,
                    data,
                    ctrl: inst.ctrl.clone(),
                    copy,
                };
                let actuals: Vec<Raw> = a.names.iter().map(|n| (inst.scope, n.clone())).collect();
                let (formal, dir) = match &ent {
                    Some((escope, ports)) => {
                        let f = a
                            .formal
                            .clone()
                            .or_else(|| ports.get(i).map(|p| p.0.clone()));
                        let Some(f) = f else { continue };
                        let dir = ports
                            .iter()
                            .find(|p| p.0 == root(&f))
                            .map(|p| p.1)
                            .unwrap_or(None)
                            .unwrap_or(Dir::Both);
                        ((*escope, f), dir)
                    }
                    // Unknown entity: every output depends on every input.
                    None => ((GLOBAL, format!("{}#inst", inst.label)), Dir::Both),
                };
                if matches!(dir, Dir::In | Dir::Both) {
                    let copy = a.plain.as_ref().map(|p| (inst.scope, p.clone()));
                    self.assigns.push(mk(formal.clone(), actuals.clone(), copy));
                }
                if matches!(dir, Dir::Out | Dir::Both) {
                    let targets: Vec<String> = match &a.plain {
                        Some(p) => vec![p.clone()],
                        None => a.names.clone(),
                    };
                    for t in targets {
                        self.assigns.push(mk(
                            (inst.scope, t),
                            vec![formal.clone()],
                            Some(formal.clone()),
                        ));
                    }
                }
            }
        }
        for c in std::mem::take(&mut self.calls) {
            let Some(sigs) = self.procs.get(root(&c.proc_name.1)) else {
                continue;
            };
            let n = c.args.len();
            let Some(sig) = sigs
                .iter()
                .find(|s| s.len() == n)
                .or_else(|| sigs.iter().find(|s| s.len() >= n))
            else {
                continue;
            };
            for (i, (formal, target)) in c.args.iter().enumerate() {
                let Some(target) = target else { continue };
                let dir = match formal {
                    Some(f) => sig.iter().find(|p| p.0 == *f).map(|p| p.1),
                    None => sig.get(i).map(|p| p.1),
                };
                if matches!(dir, Some(Dir::Out | Dir::Both)) {
                    let mut data = c.reads.clone();
                    data.push(c.proc_name.clone());
                    self.assigns.push(Assign {
                        file: c.file,
                        lines: c.lines.clone(),
                        ctrl_lines: c.ctrl_lines.clone(),
                        target: target.clone(),
                        data,
                        ctrl: c.ctrl.clone(),
                        copy: None,
                    });
                }
            }
        }
        let raw_stmts = std::mem::take(&mut self.stmts);
        let res = |v: &[Raw]| v.iter().map(|r| self.resolve(r)).collect::<Vec<_>>();
        let assigns: Vec<Assign<Key>> = self
            .assigns
            .iter()
            .map(|a| Assign {
                file: a.file,
                lines: a.lines.clone(),
                ctrl_lines: a.ctrl_lines.clone(),
                target: self.resolve(&a.target),
                data: res(&a.data),
                ctrl: res(&a.ctrl),
                copy: a.copy.as_ref().map(|c| self.resolve(c)),
            })
            .collect();
        let mut drivers: HashMap<(usize, String), Vec<usize>> = HashMap::new();
        for (i, a) in assigns.iter().enumerate() {
            drivers
                .entry((a.target.0, root(&a.target.1).to_string()))
                .or_default()
                .push(i);
        }
        let stmts = raw_stmts
            .into_iter()
            .map(|s| {
                let k = (res(&s.own), res(&s.reads));
                (s, k)
            })
            .collect();
        let mut in_design = vec![false; self.scopes.len()];
        for e in self.entities.values() {
            in_design[e.scope] = self.files[e.file].1 == Role::Design;
        }
        // Parents come before children.
        for i in 0..self.scopes.len() {
            if let Some(p) = self.scopes[i].parent {
                if p != GLOBAL {
                    in_design[i] = in_design[p];
                }
            }
        }
        Graph {
            in_design,
            files: self.files,
            scopes: self.scopes,
            entities: self.entities,
            assigns,
            stmts,
            drivers,
            instances,
        }
    }
}

impl Walker<'_> {
    fn line(&self, t: TokenId) -> u32 {
        self.toks
            .get_token(t)
            .map(|t| t.pos.range.start.line + 1)
            .unwrap_or(0)
    }

    fn end_line(&self, t: TokenId) -> u32 {
        self.toks
            .get_token(t)
            .map(|t| t.pos.range.end.line + 1)
            .unwrap_or(0)
    }

    fn lines(&self, s: &impl HasTokenSpan) -> Vec<u32> {
        let (a, b) = (
            self.line(s.get_start_token()),
            self.end_line(s.get_end_token()),
        );
        (a..=b.max(a)).collect()
    }

    fn ctrl_reads(&self) -> (Vec<Raw>, Vec<u32>) {
        let mut r = Vec::new();
        let mut l = Vec::new();
        for (n, ls) in &self.ctrl {
            r.extend(n.iter().cloned());
            l.extend(ls.iter().copied());
        }
        l.sort_unstable();
        l.dedup();
        (r, l)
    }

    fn unit(&mut self, unit: &AnyDesignUnit) {
        match unit {
            AnyDesignUnit::Primary(AnyPrimaryUnit::Entity(e)) => {
                let name = sym(e.ident.tree.item.name());
                let scope = self.b.entity_scope(&name);
                let mut ports = Vec::new();
                for l in [&e.generic_clause, &e.port_clause].into_iter().flatten() {
                    for item in &l.items {
                        if let InterfaceDeclaration::Object(o) = item {
                            let dir = dir_of(&o.mode);
                            for id in &o.idents {
                                let n = sym(id.tree.item.name());
                                self.b.scopes[scope].decls.insert(n.clone());
                                if matches!(l.interface_type, InterfaceType::Port) {
                                    ports.push((n, Some(dir)));
                                }
                            }
                        }
                    }
                }
                self.b.entities.insert(
                    name,
                    EntityInfo {
                        scope,
                        ports,
                        file: self.file,
                    },
                );
                self.decls(&e.decl, scope);
                self.conc(&e.statements, scope);
            }
            AnyDesignUnit::Primary(AnyPrimaryUnit::Package(p)) => self.decls(&p.decl, GLOBAL),
            AnyDesignUnit::Secondary(AnySecondaryUnit::PackageBody(p)) => {
                self.decls(&p.decl, GLOBAL)
            }
            AnyDesignUnit::Secondary(AnySecondaryUnit::Architecture(a)) => {
                let scope = self.b.entity_scope(&sym(a.entity_name.item.item.name()));
                self.decls(&a.decl, scope);
                self.conc(&a.statements, scope);
            }
            _ => {}
        }
    }

    fn decls(&mut self, decls: &[WithTokenSpan<Declaration>], scope: usize) {
        for d in decls {
            match &d.item {
                Declaration::Object(o) => {
                    let mut data = Vec::new();
                    if let Some(e) = &o.expression {
                        self.cond_expr(&e.item, &mut data);
                    }
                    for id in &o.idents {
                        let n = sym(id.tree.item.name());
                        self.b.scopes[scope].decls.insert(n.clone());
                        if o.expression.is_some() {
                            self.push_assign(scope, n, &data, None, self.lines(d), false);
                        }
                    }
                }
                Declaration::Alias(a) => {
                    let Some(n) = designator(&a.designator.tree.item) else {
                        continue;
                    };
                    self.b.scopes[scope].decls.insert(n.clone());
                    let mut data = Vec::new();
                    if let Some(orig) = self.name(&a.name.item, &mut data) {
                        let lines = self.lines(d);
                        self.push_assign(
                            scope,
                            n.clone(),
                            std::slice::from_ref(&orig),
                            Some(orig.clone()),
                            lines.clone(),
                            false,
                        );
                        self.push_assign(
                            scope,
                            orig,
                            std::slice::from_ref(&n),
                            Some(n.clone()),
                            lines,
                            false,
                        );
                    }
                }
                Declaration::SubprogramBody(body) => {
                    self.signature(&body.specification);
                    self.subprogram(body, scope)
                }
                Declaration::SubprogramDeclaration(d) => self.signature(&d.specification),
                _ => {}
            }
        }
    }

    fn signature(&mut self, spec: &SubprogramSpecification) {
        if let Some((name, params)) = proc_signature(spec) {
            let sigs = self.b.procs.entry(name).or_default();
            if !sigs.contains(&params) {
                sigs.push(params);
            }
        }
    }

    fn subprogram(&mut self, body: &SubprogramBody, scope: usize) {
        let (des, params) = match &body.specification {
            SubprogramSpecification::Procedure(p) => (&p.designator, &p.parameter_list),
            SubprogramSpecification::Function(f) => (&f.designator, &f.parameter_list),
        };
        let name = match &des.tree.item {
            SubprogramDesignator::Identifier(s) => sym(s.name()),
            SubprogramDesignator::OperatorSymbol(_) => return,
        };
        self.b.scopes[scope].decls.insert(name.clone());
        let parent_name = self.b.scopes[scope].name.clone();
        let inner = self.b.scope(format!("{parent_name}.{name}"), Some(scope));
        let mut ps = HashSet::new();
        for item in params.iter().flat_map(|l| &l.items) {
            if let InterfaceDeclaration::Object(o) = item {
                for id in &o.idents {
                    let n = sym(id.tree.item.name());
                    self.b.scopes[inner].decls.insert(n.clone());
                    ps.insert(n);
                }
            }
        }
        let saved = self.sub.replace(Sub {
            scope,
            name,
            params: ps,
        });
        let saved_ctrl = std::mem::take(&mut self.ctrl);
        self.decls(&body.declarations, inner);
        self.seq(&body.statements, inner);
        self.ctrl = saved_ctrl;
        self.sub = saved;
    }

    /// Records an assignment of `target` (a raw name in `scope`).
    fn push_assign(
        &mut self,
        scope: usize,
        target: String,
        data: &[String],
        copy: Option<String>,
        lines: Vec<u32>,
        redirect: bool,
    ) {
        let (ctrl, ctrl_lines) = self.ctrl_reads();
        let t = if redirect {
            self.target_raw(scope, target)
        } else {
            (scope, target)
        };
        self.b.assigns.push(Assign {
            file: self.file,
            lines,
            ctrl_lines,
            target: t,
            data: data.iter().map(|n| (scope, n.clone())).collect(),
            ctrl,
            copy: copy.map(|c| (scope, c)),
        });
    }

    /// Assigning a parameter of the subprogram being walked drives the subprogram.
    fn target_raw(&self, scope: usize, target: String) -> Raw {
        match &self.sub {
            Some(sub) if sub.params.contains(root(&target)) => (sub.scope, sub.name.clone()),
            _ => (scope, target),
        }
    }

    fn push_stmt(&mut self, scope: usize, lines: &[u32], reads: &[String]) {
        let (mut r, _) = self.ctrl_reads();
        let own: Vec<Raw> = reads.iter().map(|n| (scope, n.clone())).collect();
        r.extend(own.iter().cloned());
        self.b.stmts.push(Stmt {
            file: self.file,
            lo: lines.first().copied().unwrap_or(0),
            hi: lines.last().copied().unwrap_or(0),
            reads: r,
            own,
        });
    }

    fn with_ctrl(&mut self, scope: usize, names: Vec<String>, lines: Vec<u32>) {
        let raw = names.into_iter().map(|n| (scope, n)).collect();
        self.ctrl.push((raw, lines));
    }

    /// Normalised name of `n`; names read in indices go to `reads`.
    fn name(&self, n: &Name, reads: &mut Vec<String>) -> Option<String> {
        match n {
            Name::Designator(d) => designator(&d.item),
            Name::Selected(p, s) => {
                let p = self.name(&p.item, reads)?;
                if p.split('.').count() >= MAX_SEGMENTS {
                    return Some(p);
                }
                match designator(&s.item.item) {
                    Some(s) => Some(format!("{p}.{s}")),
                    None => Some(p),
                }
            }
            Name::SelectedAll(p) => self.name(&p.item, reads),
            Name::Slice(p, r) => {
                self.discrete_range(r, reads);
                self.name(&p.item, reads)
            }
            Name::Attribute(a) => {
                if let Some(e) = &a.expr {
                    self.expr(&e.item, reads);
                }
                match a.attr.item {
                    AttributeDesignator::Signal(_)
                    | AttributeDesignator::Ident(_)
                    | AttributeDesignator::Converse => self.name(&a.name.item, reads),
                    _ => None,
                }
            }
            Name::CallOrIndexed(c) => {
                for p in &c.parameters.items {
                    self.actual(&p.actual.item, reads);
                }
                self.name(&c.name.item, reads)
            }
            Name::External(_) => None,
        }
    }

    fn actual(&self, a: &ActualPart, reads: &mut Vec<String>) {
        if let ActualPart::Expression(e) = a {
            self.cond_expr(e, reads);
        }
    }

    fn cond_expr(&self, e: &ConditionalExpression, reads: &mut Vec<String>) {
        match e {
            ConditionalExpression::Simple(e) => self.expr(e, reads),
            ConditionalExpression::Conditional(c) => {
                for c in &c.conditionals {
                    self.expr(&c.condition.item, reads);
                    self.expr(&c.item.item, reads);
                }
                if let Some((e, _)) = &c.else_item {
                    self.expr(&e.item, reads);
                }
            }
        }
    }

    fn expr(&self, e: &Expression, reads: &mut Vec<String>) {
        match e {
            Expression::Binary(_, a, b) => {
                self.expr(&a.item, reads);
                self.expr(&b.item, reads);
            }
            Expression::Unary(_, a) => self.expr(&a.item, reads),
            Expression::Aggregate(es) => {
                for a in es {
                    match &a.item {
                        ElementAssociation::Positional(e) => self.expr(&e.item, reads),
                        ElementAssociation::Named(_, e) => self.expr(&e.item, reads),
                    }
                }
            }
            Expression::Qualified(q) => self.expr(&q.expr.item, reads),
            Expression::Name(n) => {
                if let Some(s) = self.name(n, reads) {
                    reads.push(s);
                }
            }
            Expression::Parenthesized(p) => self.cond_expr(&p.item, reads),
            Expression::Literal(_) | Expression::New(_) => {}
        }
    }

    fn range(&self, r: &vhdl_lang::ast::Range, reads: &mut Vec<String>) {
        match r {
            vhdl_lang::ast::Range::Range(c) => {
                self.expr(&c.left_expr.item, reads);
                self.expr(&c.right_expr.item, reads);
            }
            vhdl_lang::ast::Range::Attribute(a) => {
                if let Some(e) = &a.expr {
                    self.expr(&e.item, reads);
                }
            }
        }
    }

    fn discrete_range(&self, r: &DiscreteRange, reads: &mut Vec<String>) {
        match r {
            DiscreteRange::Discrete(_, Some(r)) | DiscreteRange::Range(r) => self.range(r, reads),
            DiscreteRange::Discrete(_, None) => {}
        }
    }

    /// Target names and names read by indices of the target.
    fn targets(&self, t: &Target, reads: &mut Vec<String>) -> Vec<String> {
        match t {
            Target::Name(n) => self.name(n, reads).into_iter().collect(),
            Target::Aggregate(es) => {
                let mut out = Vec::new();
                for a in es {
                    let e = match &a.item {
                        ElementAssociation::Positional(e) | ElementAssociation::Named(_, e) => e,
                    };
                    let mut r = Vec::new();
                    self.expr(&e.item, &mut r);
                    out.extend(r);
                }
                out
            }
        }
    }

    fn plain(&self, e: &Expression) -> Option<String> {
        fn simple(n: &Name) -> bool {
            match n {
                Name::Designator(_) => true,
                Name::Selected(p, _) => simple(&p.item),
                _ => false,
            }
        }
        match e {
            Expression::Name(n) if simple(n) => self.name(n, &mut Vec::new()),
            _ => None,
        }
    }

    fn rhs<T>(
        &self,
        rhs: &AssignmentRightHand<T>,
        item: impl Fn(&T, &mut Vec<String>),
        plain: impl Fn(&T) -> Option<String>,
        data: &mut Vec<String>,
    ) -> Option<String> {
        match rhs {
            AssignmentRightHand::Simple(t) => {
                item(t, data);
                plain(t)
            }
            AssignmentRightHand::Conditional(c) => {
                for c in &c.conditionals {
                    self.expr(&c.condition.item, data);
                    item(&c.item, data);
                }
                if let Some((e, _)) = &c.else_item {
                    item(e, data);
                }
                None
            }
            AssignmentRightHand::Selected(s) => {
                self.expr(&s.expression.item, data);
                for a in &s.alternatives {
                    for c in &a.choices {
                        self.choice(&c.item, data);
                    }
                    item(&a.item, data);
                }
                None
            }
        }
    }

    fn choice(&self, c: &Choice, reads: &mut Vec<String>) {
        match c {
            Choice::Expression(e) => self.expr(e, reads),
            Choice::DiscreteRange(r) => self.discrete_range(r, reads),
            Choice::Others => {}
        }
    }

    fn waveform(&self, w: &Waveform, data: &mut Vec<String>) {
        if let Waveform::Elements(es) = w {
            for e in es {
                self.expr(&e.value.item, data);
            }
        }
    }

    fn waveform_plain(&self, w: &Waveform) -> Option<String> {
        match w {
            Waveform::Elements(es) if es.len() == 1 => self.plain(&es[0].value.item),
            _ => None,
        }
    }

    fn assignment(
        &mut self,
        scope: usize,
        target: &Target,
        data: Vec<String>,
        copy: Option<String>,
        lines: Vec<u32>,
    ) {
        let mut idx = Vec::new();
        let targets = self.targets(target, &mut idx);
        let mut all = data;
        all.extend(idx.iter().cloned());
        let copy = if idx.is_empty() { copy } else { None };
        let copy = if targets.len() == 1 { copy } else { None };
        self.push_stmt(scope, &lines, &all);
        for t in targets {
            self.push_assign(scope, t, &all, copy.clone(), lines.clone(), true);
        }
    }

    fn signal_assignment(&mut self, scope: usize, a: &SignalAssignment, lines: Vec<u32>) {
        let mut data = Vec::new();
        let copy = self.rhs(
            &a.rhs,
            |w, d| self.waveform(w, d),
            |w| self.waveform_plain(w),
            &mut data,
        );
        self.assignment(scope, &a.target.item, data, copy, lines);
    }

    fn expr_assignment(
        &mut self,
        scope: usize,
        target: &Target,
        rhs: &AssignmentRightHand<WithTokenSpan<Expression>>,
        lines: Vec<u32>,
    ) {
        let mut data = Vec::new();
        let copy = self.rhs(
            rhs,
            |e, d| self.expr(&e.item, d),
            |e| self.plain(&e.item),
            &mut data,
        );
        self.assignment(scope, target, data, copy, lines);
    }

    fn call(&mut self, scope: usize, c: &CallOrIndexed, lines: Vec<u32>) {
        let mut reads = Vec::new();
        let Some(proc_name) = self.name(&c.name.item, &mut reads) else {
            return;
        };
        let mut args = Vec::new();
        for p in &c.parameters.items {
            self.actual(&p.actual.item, &mut reads);
            let mut idx = Vec::new();
            let target = match &p.actual.item {
                ActualPart::Expression(ConditionalExpression::Simple(Expression::Name(n))) => {
                    self.name(n, &mut idx).map(|t| self.target_raw(scope, t))
                }
                _ => None,
            };
            let formal = p
                .formal
                .as_ref()
                .and_then(|f| self.name(&f.item, &mut Vec::new()));
            args.push((formal, target));
        }
        self.push_stmt(scope, &lines, &reads);
        let (ctrl, ctrl_lines) = self.ctrl_reads();
        self.b.calls.push(Call {
            file: self.file,
            lines,
            ctrl,
            ctrl_lines,
            proc_name: (scope, proc_name),
            args,
            reads: reads.into_iter().map(|n| (scope, n)).collect(),
        });
    }

    fn seq(&mut self, stmts: &[LabeledSequentialStatement], scope: usize) {
        for s in stmts {
            let lines = self.lines(&s.statement);
            match &s.statement.item {
                SequentialStatement::VariableAssignment(a) => {
                    self.expr_assignment(scope, &a.target.item, &a.rhs, lines)
                }
                SequentialStatement::SignalAssignment(a) => self.signal_assignment(scope, a, lines),
                SequentialStatement::SignalForceAssignment(a) => {
                    self.expr_assignment(scope, &a.target.item, &a.rhs, lines)
                }
                SequentialStatement::ProcedureCall(c) => self.call(scope, &c.item, lines),
                SequentialStatement::If(i) => {
                    let n = self.ctrl.len();
                    for c in &i.conds.conditionals {
                        let mut r = Vec::new();
                        self.expr(&c.condition.item, &mut r);
                        let cl = self.lines(&c.condition);
                        self.push_stmt(scope, &cl, &r);
                        self.with_ctrl(scope, r, cl);
                        self.seq(&c.item, scope);
                    }
                    if let Some((e, _)) = &i.conds.else_item {
                        self.seq(e, scope);
                    }
                    self.ctrl.truncate(n);
                }
                SequentialStatement::Case(c) => {
                    let mut r = Vec::new();
                    self.expr(&c.expression.item, &mut r);
                    let cl = self.lines(&c.expression);
                    self.push_stmt(scope, &cl, &r);
                    self.with_ctrl(scope, r, cl);
                    for a in &c.alternatives {
                        let mut r = Vec::new();
                        for ch in &a.choices {
                            self.choice(&ch.item, &mut r);
                        }
                        let al = a
                            .choices
                            .first()
                            .map(|ch| self.lines(ch))
                            .unwrap_or_default();
                        self.with_ctrl(scope, r, al);
                        self.seq(&a.item, scope);
                        self.ctrl.pop();
                    }
                    self.ctrl.pop();
                }
                SequentialStatement::Loop(l) => {
                    let mut r = Vec::new();
                    match &l.iteration_scheme {
                        Some(IterationScheme::While(e)) => self.expr(&e.item, &mut r),
                        Some(IterationScheme::For(_, range)) => self.discrete_range(range, &mut r),
                        None => {}
                    }
                    let first = lines.first().copied().unwrap_or(0);
                    let ll: Vec<u32> = (first..=self.line(l.loop_token)).collect();
                    self.with_ctrl(scope, r, ll);
                    self.seq(&l.statements, scope);
                    self.ctrl.pop();
                }
                SequentialStatement::Return(r) => {
                    let mut data = Vec::new();
                    if let Some(e) = &r.expression {
                        self.expr(&e.item, &mut data);
                    }
                    self.push_stmt(scope, &lines, &data);
                    if let Some(sub) = self.sub.clone() {
                        let (ctrl, ctrl_lines) = self.ctrl_reads();
                        self.b.assigns.push(Assign {
                            file: self.file,
                            lines,
                            ctrl_lines,
                            target: (sub.scope, sub.name),
                            data: data.into_iter().map(|n| (scope, n)).collect(),
                            ctrl,
                            copy: None,
                        });
                    }
                }
                SequentialStatement::Assert(a) => {
                    let mut r = Vec::new();
                    self.expr(&a.condition.item, &mut r);
                    self.push_stmt(scope, &lines, &r);
                }
                SequentialStatement::Report(a) => {
                    let mut r = Vec::new();
                    self.expr(&a.report.item, &mut r);
                    self.push_stmt(scope, &lines, &r);
                }
                SequentialStatement::Next(NextStatement { condition, .. })
                | SequentialStatement::Exit(ExitStatement { condition, .. }) => {
                    let mut r = Vec::new();
                    if let Some(c) = condition {
                        self.expr(&c.item, &mut r);
                    }
                    self.push_stmt(scope, &lines, &r);
                }
                SequentialStatement::Wait(_)
                | SequentialStatement::SignalReleaseAssignment(_)
                | SequentialStatement::Null => self.push_stmt(scope, &lines, &[]),
            }
        }
    }

    fn generate_body(&mut self, b: &GenerateBody, scope: usize) {
        if let Some((d, _)) = &b.decl {
            self.decls(d, scope);
        }
        self.conc(&b.statements, scope);
    }

    fn conc(&mut self, stmts: &[LabeledConcurrentStatement], scope: usize) {
        for s in stmts {
            let lines = self.lines(&s.statement);
            let label = s
                .label
                .tree
                .as_ref()
                .map(|l| sym(l.item.name()))
                .unwrap_or_else(|| format!("l{}", lines.first().copied().unwrap_or(0)));
            match &s.statement.item {
                ConcurrentStatement::Process(p) => {
                    let parent = self.b.scopes[scope].name.clone();
                    let inner = self.b.scope(format!("{parent}.{label}"), Some(scope));
                    self.decls(&p.decl, inner);
                    self.seq(&p.statements, inner);
                }
                ConcurrentStatement::Assignment(a) => {
                    self.signal_assignment(scope, &a.assignment, lines)
                }
                ConcurrentStatement::ProcedureCall(c) => self.call(scope, &c.call.item, lines),
                ConcurrentStatement::Assert(a) => {
                    let mut r = Vec::new();
                    self.expr(&a.statement.condition.item, &mut r);
                    self.push_stmt(scope, &lines, &r);
                }
                ConcurrentStatement::Block(b) => {
                    self.decls(&b.decl, scope);
                    self.conc(&b.statements, scope);
                }
                ConcurrentStatement::Instance(i) => self.instance(i, scope, label),
                ConcurrentStatement::ForGenerate(g) => {
                    let mut r = Vec::new();
                    self.discrete_range(&g.discrete_range, &mut r);
                    let first = lines.first().copied().unwrap_or(0);
                    self.with_ctrl(scope, r, vec![first]);
                    self.generate_body(&g.body, scope);
                    self.ctrl.pop();
                }
                ConcurrentStatement::IfGenerate(g) => {
                    let n = self.ctrl.len();
                    for c in &g.conds.conditionals {
                        let mut r = Vec::new();
                        self.expr(&c.condition.item, &mut r);
                        let cl = self.lines(&c.condition);
                        self.with_ctrl(scope, r, cl);
                        self.generate_body(&c.item, scope);
                    }
                    if let Some((b, _)) = &g.conds.else_item {
                        self.generate_body(b, scope);
                    }
                    self.ctrl.truncate(n);
                }
                ConcurrentStatement::CaseGenerate(g) => {
                    let mut r = Vec::new();
                    self.expr(&g.sels.expression.item, &mut r);
                    let cl = self.lines(&g.sels.expression);
                    self.with_ctrl(scope, r, cl);
                    for a in &g.sels.alternatives {
                        let mut r = Vec::new();
                        for ch in &a.choices {
                            self.choice(&ch.item, &mut r);
                        }
                        let al = a.choices.first().map(|c| self.lines(c)).unwrap_or_default();
                        self.with_ctrl(scope, r, al);
                        self.generate_body(&a.item, scope);
                        self.ctrl.pop();
                    }
                    self.ctrl.pop();
                }
            }
        }
    }

    fn instance(&mut self, i: &InstantiationStatement, scope: usize, label: String) {
        let unit = match &i.unit {
            InstantiatedUnit::Component(n)
            | InstantiatedUnit::Entity(n, _)
            | InstantiatedUnit::Configuration(n) => n,
        };
        let entity = match &unit.item {
            Name::Selected(_, s) => designator(&s.item.item),
            n => self.name(n, &mut Vec::new()),
        };
        let Some(entity) = entity else { return };
        let mut assocs = Vec::new();
        for a in i.port_map.iter().flat_map(|m| &m.list.items) {
            let mut names = Vec::new();
            self.actual(&a.actual.item, &mut names);
            let plain = match &a.actual.item {
                ActualPart::Expression(ConditionalExpression::Simple(e)) => self.plain(e),
                _ => None,
            };
            let formal = a.formal.as_ref().and_then(|f| {
                // `conv(port) => actual` names the port inside the call.
                let mut ignore = Vec::new();
                match &f.item {
                    Name::CallOrIndexed(c) if c.parameters.items.len() == 1 => c
                        .parameters
                        .items
                        .first()
                        .and_then(|p| match &p.actual.item {
                            ActualPart::Expression(ConditionalExpression::Simple(
                                Expression::Name(n),
                            )) => self.name(n, &mut ignore),
                            _ => None,
                        })
                        .or_else(|| self.name(&f.item, &mut ignore)),
                    n => self.name(n, &mut ignore),
                }
            });
            let mut lines = self.lines(&a.actual);
            if let Some(f) = &a.formal {
                let fl = self.line(f.get_start_token());
                lines = (fl..=lines.last().copied().unwrap_or(fl)).collect();
            }
            assocs.push(Assoc {
                formal,
                names,
                plain,
                lines,
            });
        }
        let (ctrl, ctrl_lines) = self.ctrl_reads();
        self.b.insts.push(Inst {
            file: self.file,
            scope,
            entity,
            label,
            assocs,
            ctrl,
            ctrl_lines,
        });
    }
}

impl Graph {
    fn build(case: &Case) -> Result<Graph> {
        let std = VHDLStandard::try_from(case.standard.as_str()).unwrap_or_default();
        let mut b = Builder::new();
        for f in case.files.iter().filter(|f| f.role != Role::Framework) {
            let src = Source::from_latin1_file(&f.path)
                .with_context(|| format!("cannot read {}", f.path.display()))?;
            b.add_file(&f.path, f.role, &src, std);
        }
        Ok(b.finish())
    }

    #[cfg(test)]
    fn from_texts(files: &[(&str, Role, &str)]) -> Graph {
        let mut b = Builder::new();
        for (name, role, text) in files {
            let path = PathBuf::from(name);
            b.add_file(
                &path,
                *role,
                &Source::inline(&path, text),
                VHDLStandard::VHDL2008,
            );
        }
        b.finish()
    }

    fn role(&self, file: usize) -> Role {
        self.files[file].1
    }

    fn design_scope(&self, scope: usize) -> bool {
        self.in_design[scope]
    }

    /// Assignments driving `x`, with the names each one makes `x` depend on.
    fn step(&self, x: &Key) -> Vec<(usize, Vec<Key>)> {
        let mut out = Vec::new();
        let Some(ds) = self.drivers.get(&(x.0, root(&x.1).to_string())) else {
            return out;
        };
        for &i in ds {
            let a = &self.assigns[i];
            if !compatible(&x.1, &a.target.1) {
                continue;
            }
            let mut next = a.ctrl.clone();
            match &a.copy {
                Some(c) if x.1.len() > a.target.1.len() => {
                    let suffix = &x.1[a.target.1.len()..];
                    if c.1.split('.').count() + suffix.split('.').count() <= MAX_SEGMENTS + 1 {
                        next.push((c.0, format!("{}{suffix}", c.1)));
                    } else {
                        next.push(c.clone());
                    }
                }
                _ => next.extend(a.data.iter().cloned()),
            }
            out.push((i, next));
        }
        out
    }

    /// Breadth-first search backwards from `start` over assignments `keep`
    /// accepts; distance of every assignment reached.
    fn bfs(&self, start: &[Key], keep: impl Fn(&Assign<Key>) -> bool) -> BTreeMap<usize, u32> {
        let mut seen: HashSet<Key> = HashSet::new();
        let mut q = VecDeque::new();
        for s in start {
            if seen.insert(s.clone()) {
                q.push_back((s.clone(), 0u32));
            }
        }
        let mut dist = BTreeMap::new();
        while let Some((x, d)) = q.pop_front() {
            for (i, next) in self.step(&x) {
                if !keep(&self.assigns[i]) {
                    continue;
                }
                dist.entry(i).or_insert(d);
                for n in next {
                    if seen.insert(n.clone()) {
                        q.push_back((n, d + 1));
                    }
                }
            }
        }
        dist
    }

    fn line_distances(&self, wrong: &[Key]) -> BTreeMap<(PathBuf, u32), u32> {
        let dist = self.bfs(wrong, |a| self.role(a.file) == Role::Design);
        let mut out: BTreeMap<(PathBuf, u32), u32> = BTreeMap::new();
        for (i, d) in dist {
            let a = &self.assigns[i];
            for &l in a.lines.iter().chain(&a.ctrl_lines) {
                let e = out.entry((self.files[a.file].0.clone(), l)).or_insert(d);
                *e = (*e).min(d);
            }
        }
        out
    }

    /// Display name of a key: `name` in an entity the bench instantiates,
    /// else `scope:name`.
    fn show(&self, k: &Key, dut: &BTreeSet<usize>) -> String {
        if dut.contains(&k.0) {
            k.1.clone()
        } else {
            format!("{}:{}", self.scopes[k.0].name, k.1)
        }
    }

    fn parse(&self, s: &str, dut: &BTreeSet<usize>) -> Vec<Key> {
        let s = s.to_lowercase();
        if let Some((scope, name)) = s.rsplit_once(':') {
            return self
                .scopes
                .iter()
                .enumerate()
                .filter(|(_, sc)| sc.name == scope)
                .map(|(i, _)| (i, name.to_string()))
                .collect();
        }
        let r = root(&s);
        let declared = |pick: &dyn Fn(usize) -> bool| -> Vec<Key> {
            (0..self.scopes.len())
                .filter(|&i| pick(i) && self.scopes[i].decls.contains(r))
                .map(|i| (i, s.clone()))
                .collect()
        };
        let mut found = declared(&|i| dut.contains(&i));
        if found.is_empty() {
            found = declared(&|i| self.design_scope(i));
        }
        if found.is_empty() {
            found.push((GLOBAL, s.clone()));
        }
        found
    }

    /// Design entities instantiated by a non-design scope (the bench).
    fn dut_scopes(&self, tb_top: Option<&str>) -> BTreeSet<usize> {
        let tb = tb_top.and_then(|t| self.entities.get(&t.to_lowercase()));
        let mut out = BTreeSet::new();
        for (scope, ent) in &self.instances {
            let Some(e) = self.entities.get(ent) else {
                continue;
            };
            if self.role(e.file) != Role::Design {
                continue;
            }
            let from_tb = match tb {
                Some(tb) => self.within(*scope, tb.scope),
                None => !self.design_scope(*scope),
            };
            if from_tb {
                out.insert(e.scope);
            }
        }
        out
    }

    fn within(&self, mut s: usize, outer: usize) -> bool {
        loop {
            if s == outer {
                return true;
            }
            match self.scopes[s].parent {
                Some(p) => s = p,
                None => return false,
            }
        }
    }

    /// Design names that the check at `file:line` reads, through the bench.
    fn wrong_from_check(&self, file: usize, line: u32) -> Vec<Key> {
        let Some((_, (own, all))) = self
            .stmts
            .iter()
            .filter(|(s, _)| s.file == file && s.lo <= line && line <= s.hi)
            .min_by_key(|(s, _)| s.hi - s.lo)
        else {
            return Vec::new();
        };
        if self.role(file) == Role::Design {
            return own.clone();
        }
        let w = self.reach_design(own);
        if w.is_empty() {
            self.reach_design(all)
        } else {
            w
        }
    }

    /// Design names that `reads` depend on through bench assignments.
    fn reach_design(&self, reads: &[Key]) -> Vec<Key> {
        let mut found = BTreeSet::new();
        let mut seen: HashSet<Key> = HashSet::new();
        let mut q: VecDeque<Key> = VecDeque::new();
        for r in reads {
            if self.design_scope(r.0) {
                found.insert(r.clone());
            } else if seen.insert(r.clone()) {
                q.push_back(r.clone());
            }
        }
        while let Some(x) = q.pop_front() {
            for (i, next) in self.step(&x) {
                if self.role(self.assigns[i].file) == Role::Design {
                    continue;
                }
                for n in next {
                    if self.design_scope(n.0) {
                        found.insert(n);
                    } else if seen.insert(n.clone()) {
                        q.push_back(n);
                    }
                }
            }
        }
        found.into_iter().collect()
    }

    fn outputs(&self, scopes: &BTreeSet<usize>) -> Vec<Key> {
        let mut out = Vec::new();
        for e in self.entities.values().filter(|e| scopes.contains(&e.scope)) {
            for (p, d) in &e.ports {
                if matches!(d, Some(Dir::Out | Dir::Both)) {
                    out.push((e.scope, p.clone()));
                }
            }
        }
        out.sort();
        out
    }

    fn file_index(&self, path: &str, root: &Path) -> Option<usize> {
        let p = Path::new(path);
        self.files.iter().position(|(f, _)| {
            f == p
                || root.join(p) == *f
                || (p.is_relative() && f.ends_with(p))
                || f.strip_prefix(root).is_ok_and(|r| p.ends_with(r))
        })
    }
}

/// Bench top entity and DUT scopes of a case.
fn dut(g: &Graph, case: &Case) -> BTreeSet<usize> {
    if let Some(r) = &case.replay {
        if let Some(e) = g.entities.get(&r.top.to_lowercase()) {
            return BTreeSet::from([e.scope]);
        }
    }
    g.dut_scopes(case.failing_test().map(|t| t.top.as_str()))
}

fn wrong_keys(g: &Graph, case: &Case, log: &str) -> Vec<Key> {
    let duts = dut(g, case);
    if let Some(s) = case.replay.as_ref().and_then(|r| r.symptom.as_ref()) {
        return g.parse(&s.signal, &duts);
    }
    for (f, line) in failure_locations(g, case, log) {
        let w = g.wrong_from_check(f, line);
        if !w.is_empty() {
            return w;
        }
    }
    g.outputs(&duts)
}

/// Places in the case's files that the failure log points to, best first:
/// the stack of the first simulator error, then checks whose message text
/// matches the reported message (VUnit logs carry no location).
fn failure_locations(g: &Graph, case: &Case, log: &str) -> Vec<(usize, u32)> {
    let loc = Regex::new(r#"([^\s:"'()\[\]]+\.vhdl?):(\d+)"#).unwrap();
    let anchor =
        Regex::new(r"(?i)\*\* (error|failure|fatal)|\((assertion|report) (error|failure)\)")
            .unwrap();
    let mut out = Vec::new();
    let start = log.lines().position(|l| anchor.is_match(l)).unwrap_or(0);
    for l in log.lines().skip(start) {
        for c in loc.captures_iter(l) {
            if let Some(f) = g.file_index(&c[1], &case.root) {
                out.push((f, c[2].parse().unwrap_or(0)));
            }
        }
    }
    let msg =
        Regex::new(r"(?i)\b(?:error|failure)\b[\s:-]+(.*?)(?: - Got .*| - Expected .*)?$").unwrap();
    let lit = Regex::new(r#""([^"]{4,})""#).unwrap();
    let msgs: Vec<String> = log
        .lines()
        .filter_map(|l| msg.captures(l).map(|c| c[1].trim().to_string()))
        .filter(|m| m.len() >= 4)
        .take(3)
        .collect();
    for m in &msgs {
        let mut best: Vec<(usize, usize, u32)> = Vec::new();
        for (fi, (path, role)) in g.files.iter().enumerate() {
            if *role == Role::Framework {
                continue;
            }
            let Ok(text) = std::fs::read(path) else {
                continue;
            };
            for (i, l) in String::from_utf8_lossy(&text).lines().enumerate() {
                for c in lit.captures_iter(l) {
                    if m.starts_with(&c[1]) || m.contains(&c[1]) {
                        best.push((c[1].len(), fi, i as u32 + 1));
                    }
                }
            }
        }
        best.sort_by_key(|b| std::cmp::Reverse(b.0));
        out.extend(best.into_iter().map(|(_, f, l)| (f, l)));
    }
    out
}

/// The signals a failure is about, from the replay symptom or the failing
/// check in `log`; else every output of the design under test.
pub fn wrong_signals(case: &Case, log: &str) -> Vec<String> {
    let Ok(g) = Graph::build(case) else {
        return Vec::new();
    };
    let duts = dut(&g, case);
    wrong_keys(&g, case, log)
        .iter()
        .map(|k| g.show(k, &duts))
        .collect()
}

/// Distance of every design line from the `wrong` signals (0 = assigns one).
pub fn distances(case: &Case, wrong: &[String]) -> Result<BTreeMap<(PathBuf, u32), u32>> {
    let g = Graph::build(case)?;
    let duts = dut(&g, case);
    let keys: Vec<Key> = wrong.iter().flat_map(|w| g.parse(w, &duts)).collect();
    Ok(g.line_distances(&keys))
}

/// Lines ordered by distance, then by file (manifest order) and line.
pub fn rank(case: &Case, dist: &BTreeMap<(PathBuf, u32), u32>) -> Vec<(PathBuf, u32, u32)> {
    let order: HashMap<&Path, usize> = case
        .files
        .iter()
        .enumerate()
        .rev()
        .map(|(i, f)| (f.path.as_path(), i))
        .collect();
    let mut v: Vec<_> = dist
        .iter()
        .map(|((f, l), d)| (*d, order.get(f.as_path()).copied(), *l, f))
        .collect();
    v.sort();
    v.into_iter()
        .map(|(d, _, l, f)| (f.clone(), l, d))
        .collect()
}

/// Log of the failing test (empty for a replay with a symptom).
pub fn failing_log(case: &Case) -> Result<String> {
    if case.replay.as_ref().is_some_and(|r| r.symptom.is_some()) {
        return Ok(String::new());
    }
    let Some(t) = case.failing_test() else {
        return Ok(String::new());
    };
    let tmp = tempfile::Builder::new().prefix("vhdl-debug-").tempdir()?;
    let ws = Workspace::create(case, tmp.path())?;
    Ok(ws.run(t, &RunOptions::default())?.log)
}

/// The simplest ranking: lines driving the wrong signal, nearest first.
#[allow(dead_code)] // feature for other rankings
pub fn baseline(case: &Case) -> Result<Vec<(PathBuf, u32)>> {
    let wrong = wrong_signals(case, &failing_log(case)?);
    let d = distances(case, &wrong)?;
    Ok(rank(case, &d).into_iter().map(|(f, l, _)| (f, l)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dist(g: &Graph, wrong: &str) -> BTreeMap<u32, u32> {
        let keys = g.parse(wrong, &BTreeSet::new());
        g.line_distances(&keys)
            .into_iter()
            .map(|((_, l), d)| (l, d))
            .collect()
    }

    const TWO_PROCESS: &str = "\
entity cnt is
  port (clk : in bit; en : in bit; o : out natural; flag : out bit);
end entity;
architecture rtl of cnt is
  type r_t is record
    cnt : natural;
    f : bit;
  end record;
  signal r, r_next : r_t;
begin
  p_comb : process (all)
    variable v : r_t;
  begin
    v := r;
    if en = '1' then
      v.cnt := r.cnt + 1;
    end if;
    v.f := '1';
    o <= r.cnt;
    flag <= r.f;
    r_next <= v;
  end process;
  p_seq : process (clk)
  begin
    if clk'event and clk = '1' then
      r <= r_next;
    end if;
  end process;
end architecture;
";

    #[test]
    fn two_process_record() {
        let g = Graph::from_texts(&[("cnt.vhd", Role::Design, TWO_PROCESS)]);
        let d = dist(&g, "o");
        assert_eq!(d[&19], 0);
        assert_eq!(d[&26], 1); // r <= r_next
        assert_eq!(d[&25], 1); // clock condition
        assert_eq!(d[&21], 2); // r_next <= v
        assert_eq!(d[&14], 3); // v := r
        assert_eq!(d[&16], 3); // v.cnt := r.cnt + 1
        assert_eq!(d[&15], 3); // if en
                               // `v.f` and `flag` do not drive `o`.
        assert!(!d.contains_key(&18));
        assert!(!d.contains_key(&20));
        let f = dist(&g, "flag");
        assert_eq!(f[&18], 3);
        assert!(!f.contains_key(&16));
    }

    #[test]
    fn port_map_crosses_entities() {
        let top = "\
entity top is
  port (a : in bit; y : out bit);
end entity;
architecture rtl of top is
  signal s, t : bit;
begin
  s <= not a;
  u : entity work.inv
    port map (
      i => s,
      o => t);
  y <= t;
end architecture;
";
        let inv = "\
entity inv is
  port (i : in bit; o : out bit);
end entity;
architecture rtl of inv is
begin
  o <= not i;
end architecture;
";
        let g = Graph::from_texts(&[
            ("inv.vhd", Role::Design, inv),
            ("top.vhd", Role::Design, top),
        ]);
        let keys = g.parse("top:y", &BTreeSet::new());
        let d: BTreeMap<(String, u32), u32> = g
            .line_distances(&keys)
            .into_iter()
            .map(|((f, l), d)| (f.display().to_string(), l, d))
            .map(|(f, l, d)| ((f, l), d))
            .collect();
        let at = |f: &str, l: u32| d.get(&(f.to_string(), l)).copied();
        assert_eq!(at("top.vhd", 12), Some(0));
        assert_eq!(at("top.vhd", 11), Some(1)); // o => t
        assert_eq!(at("inv.vhd", 6), Some(2));
        assert_eq!(at("top.vhd", 10), Some(3)); // i => s
        assert_eq!(at("top.vhd", 7), Some(4));
    }

    #[test]
    fn conditional_and_selected_assignment() {
        let src = "\
entity m is
  port (a, b, c : in bit; s : in bit_vector(1 downto 0); y, z : out bit);
end entity;
architecture rtl of m is
  signal w : bit;
begin
  y <= a when s(0) = '1' else
       w;
  with s select z <=
    b when \"00\",
    c when others;
  w <= c;
end architecture;
";
        let g = Graph::from_texts(&[("m.vhd", Role::Design, src)]);
        let d = dist(&g, "y");
        assert_eq!(d[&7], 0);
        assert_eq!(d[&8], 0);
        assert_eq!(d[&12], 1);
        assert!(!d.contains_key(&9));
        let z = dist(&g, "z");
        assert_eq!(z[&9], 0);
        assert_eq!(z[&11], 0);
        assert!(!z.contains_key(&12));
    }

    #[test]
    fn control_dependence() {
        let src = "\
entity c is
  port (clk, go, stop : in bit; q : out bit);
end entity;
architecture rtl of c is
  signal state : natural;
begin
  process (clk)
  begin
    if clk = '1' then
      case state is
        when 0 =>
          if go = '1' then
            q <= '1';
          end if;
        when others =>
          q <= '0';
      end case;
      if stop = '1' then
        state <= 0;
      end if;
    end if;
  end process;
end architecture;
";
        let g = Graph::from_texts(&[("c.vhd", Role::Design, src)]);
        let d = dist(&g, "q");
        for l in [9, 10, 11, 12, 13, 15, 16] {
            assert_eq!(d[&l], 0, "line {l}");
        }
        // `state` is read by the case selector.
        assert_eq!(d[&19], 1);
        assert_eq!(d[&18], 1);
    }

    #[test]
    fn check_in_bench_maps_to_dut_port() {
        let tb = "\
entity tb is
end entity;
architecture sim of tb is
  signal clk, en : bit;
  signal o : natural;
  signal flag : bit;
begin
  dut : entity work.cnt port map (clk => clk, en => en, o => o, flag => flag);
  p : process
    variable n : natural;
  begin
    wait until clk = '1';
    if flag = '1' then
      n := n + 1;
    end if;
    assert n = 3 report \"bad count\" severity error;
  end process;
end architecture;
";
        let g = Graph::from_texts(&[
            ("/c/cnt.vhd", Role::Design, TWO_PROCESS),
            ("/c/tb.vhd", Role::Testbench, tb),
        ]);
        let dut = g.dut_scopes(Some("tb"));
        let w = g.wrong_from_check(1, 16);
        let names: Vec<String> = w.iter().map(|k| g.show(k, &dut)).collect();
        assert_eq!(names, ["flag"]);
        assert_eq!(g.outputs(&dut).len(), 2);
        let case = Case {
            id: "t".into(),
            simulator: Default::default(),
            standard: "2008".into(),
            description: None,
            files: Vec::new(),
            tests: Vec::new(),
            replay: None,
            root: PathBuf::from("/c"),
        };
        let log = "\
** Warning: 0ms+0: NUMERIC_STD.\"=\": metavalue detected
   Process :tb:dut:p_comb at /c/cnt.vhd:16
** Error: 10ns+0: Assertion violation.
   Process :tb:p at /c/tb.vhd:16
";
        assert_eq!(failure_locations(&g, &case, log), [(1, 16)]);
    }

    #[test]
    fn subprograms_drive_their_callers() {
        let src = "\
package p is
  function inc(x : natural) return natural;
end package;
package body p is
  function inc(x : natural) return natural is
  begin
    return x + 1;
  end function;
end package body;
entity e is
  port (a : in natural; y, z : out natural);
end entity;
architecture rtl of e is
  procedure twice(i : in natural; signal o : out natural) is
  begin
    o <= 2 * i;
  end procedure;
begin
  y <= inc(a);
  twice(a, z);
end architecture;
";
        let g = Graph::from_texts(&[("e.vhd", Role::Design, src)]);
        let d = dist(&g, "y");
        assert_eq!(d[&19], 0);
        assert_eq!(d[&7], 1);
        let z = dist(&g, "z");
        assert_eq!(z[&20], 0);
        assert_eq!(z[&16], 1);
    }
}
