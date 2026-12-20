// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, Christian Birk Sørensen

//! Static evaluation of integer expressions for lints.
//!
//! Expressions evaluate to a [Poly]: a polynomial with integer coefficients over opaque
//! symbols (generics and loop/generate parameters). Anything that cannot be evaluated
//! yields `None`. [Model] also holds an index from entities to (a copy of) their
//! declaration, which is needed to follow constants and subtypes across units.

use crate::analysis::DesignRoot;
use crate::ast::search::{DeclarationItem, FoundDeclaration, Search, SearchState, Searcher};
use crate::ast::{
    AbstractLiteral, AliasDeclaration, ArrayIndex, AttributeDesignator, AttributeName,
    ConditionalExpression, DiscreteRange, ElementAssociation, EnumerationLiteral, Expression,
    HasUnitId, InterfaceTypeIndication, Literal, ModeIndication, Name, ObjectClass, Operator,
    Range, SubprogramSpecification, SubtypeIndication, TypeDefinition, UnitKey,
};
use crate::ast::{
    ConcurrentStatement, ElementMode, InterfaceDeclaration, InterfaceObjectDeclaration,
    InterfaceType, ModeViewIndicationKind,
};
use crate::data::{HasSource, Source, Symbol};
use crate::named_entity::{AnyEntKind, ObjectInterface, Overloaded, OverloadedEnt, Type, TypeEnt};
use crate::{EntRef, EntityId, TokenAccess};
use fnv::FnvHashMap;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::sync::Arc;

const MAX_TERMS: usize = 32;
const MAX_DEGREE: usize = 8;
const MAX_DEPTH: u32 = 64;

/// A polynomial over opaque symbols (entity ids) with integer coefficients.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Poly {
    // Sorted raw entity ids of a monomial => coefficient. Never contains zero coefficients.
    terms: BTreeMap<Vec<usize>, i64>,
}

impl Poly {
    pub fn constant(value: i64) -> Poly {
        let mut terms = BTreeMap::new();
        if value != 0 {
            terms.insert(Vec::new(), value);
        }
        Poly { terms }
    }

    pub fn symbol(id: EntityId) -> Poly {
        let mut terms = BTreeMap::new();
        terms.insert(vec![id.to_raw()], 1);
        Poly { terms }
    }

    pub fn as_constant(&self) -> Option<i64> {
        match self.terms.len() {
            0 => Some(0),
            1 => self.terms.get(&Vec::new()).copied(),
            _ => None,
        }
    }

    fn checked(terms: BTreeMap<Vec<usize>, i64>) -> Option<Poly> {
        if terms.len() > MAX_TERMS || terms.keys().any(|mono| mono.len() > MAX_DEGREE) {
            None
        } else {
            Some(Poly { terms })
        }
    }

    pub fn add(&self, other: &Poly) -> Option<Poly> {
        let mut terms = self.terms.clone();
        for (mono, coeff) in other.terms.iter() {
            let sum = terms.get(mono).copied().unwrap_or(0).checked_add(*coeff)?;
            if sum == 0 {
                terms.remove(mono);
            } else {
                terms.insert(mono.clone(), sum);
            }
        }
        Poly::checked(terms)
    }

    pub fn neg(&self) -> Option<Poly> {
        let mut terms = BTreeMap::new();
        for (mono, coeff) in self.terms.iter() {
            terms.insert(mono.clone(), coeff.checked_neg()?);
        }
        Some(Poly { terms })
    }

    pub fn sub(&self, other: &Poly) -> Option<Poly> {
        self.add(&other.neg()?)
    }

    pub fn mul(&self, other: &Poly) -> Option<Poly> {
        let mut result = Poly::constant(0);
        for (m1, c1) in self.terms.iter() {
            for (m2, c2) in other.terms.iter() {
                let mut mono = m1.clone();
                mono.extend(m2.iter().copied());
                mono.sort_unstable();
                if mono.len() > MAX_DEGREE {
                    return None;
                }
                let mut term = BTreeMap::new();
                term.insert(mono, c1.checked_mul(*c2)?);
                result = result.add(&Poly { terms: term })?;
            }
        }
        Some(result)
    }

    /// Division that is only defined when it is exact for every value of the symbols.
    /// Constant division truncates towards zero like VHDL integer division.
    pub fn div(&self, other: &Poly) -> Option<Poly> {
        let divisor = other.as_constant()?;
        if divisor == 0 {
            return None;
        }
        if let Some(value) = self.as_constant() {
            return Some(Poly::constant(value.checked_div(divisor)?));
        }
        let mut terms = BTreeMap::new();
        for (mono, coeff) in self.terms.iter() {
            if coeff.checked_rem(divisor)? != 0 {
                return None;
            }
            terms.insert(mono.clone(), coeff.checked_div(divisor)?);
        }
        Some(Poly { terms })
    }

    pub fn pow(&self, exponent: &Poly) -> Option<Poly> {
        let exponent = exponent.as_constant()?;
        if !(0..=64).contains(&exponent) {
            return None;
        }
        let mut result = Poly::constant(1);
        for _ in 0..exponent {
            result = result.mul(self)?;
        }
        Some(result)
    }

    /// VHDL `rem`: the sign follows the left operand. Constants only.
    pub fn rem(&self, other: &Poly) -> Option<Poly> {
        let (l, r) = (self.as_constant()?, other.as_constant()?);
        Some(Poly::constant(l.checked_rem(r)?))
    }

    /// VHDL `mod`: the sign follows the right operand. Constants only.
    pub fn modulo(&self, other: &Poly) -> Option<Poly> {
        let (l, r) = (self.as_constant()?, other.as_constant()?);
        let rem = l.checked_rem(r)?;
        if rem != 0 && ((rem < 0) != (r < 0)) {
            Some(Poly::constant(rem.checked_add(r)?))
        } else {
            Some(Poly::constant(rem))
        }
    }

    pub fn abs(&self) -> Option<Poly> {
        Some(Poly::constant(self.as_constant()?.checked_abs()?))
    }

    pub fn max(&self, other: &Poly) -> Option<Poly> {
        Some(Poly::constant(
            self.as_constant()?.max(other.as_constant()?),
        ))
    }

    /// The symbols the polynomial depends on.
    pub fn symbols(&self) -> impl Iterator<Item = usize> + '_ {
        self.terms.keys().flatten().copied()
    }

    /// Replace all symbols at once by the polynomials in `map`. Unknown if a symbol
    /// has no replacement.
    pub fn substitute(&self, map: &FnvHashMap<usize, Poly>) -> Option<Poly> {
        let mut result = Poly::constant(0);
        for (mono, coeff) in self.terms.iter() {
            let mut term = Poly::constant(*coeff);
            for symbol in mono.iter() {
                term = term.mul(map.get(symbol)?)?;
            }
            result = result.add(&term)?;
        }
        Some(result)
    }

    /// Format with `name` giving the name of a symbol, e.g. `2*G_W - 1`.
    pub fn format(&self, name: impl Fn(usize) -> String) -> String {
        let mut terms: Vec<(usize, String, i64)> = self
            .terms
            .iter()
            .map(|(mono, coeff)| {
                let mut factors: Vec<String> = Vec::new();
                let mut idx = 0;
                while idx < mono.len() {
                    let count = mono[idx..]
                        .iter()
                        .take_while(|id| **id == mono[idx])
                        .count();
                    let symbol = name(mono[idx]);
                    if count > 1 {
                        factors.push(format!("{symbol}**{count}"));
                    } else {
                        factors.push(symbol);
                    }
                    idx += count;
                }
                factors.sort();
                (mono.len(), factors.join("*"), *coeff)
            })
            .collect();
        if terms.is_empty() {
            return "0".to_owned();
        }
        // Highest degree first, constant last
        terms.sort_by(|(d1, n1, _), (d2, n2, _)| d2.cmp(d1).then(n1.cmp(n2)));

        let mut result = String::new();
        for (idx, (_, mono, coeff)) in terms.iter().enumerate() {
            let magnitude = coeff.unsigned_abs();
            let body = if mono.is_empty() {
                magnitude.to_string()
            } else if magnitude == 1 {
                mono.clone()
            } else {
                format!("{magnitude}*{mono}")
            };
            if idx == 0 {
                if *coeff < 0 {
                    result.push('-');
                }
            } else if *coeff < 0 {
                result.push_str(" - ");
            } else {
                result.push_str(" + ");
            }
            result.push_str(&body);
        }
        result
    }
}

/// An owned copy of the parts of a declaration that the lints need.
#[derive(Debug)]
pub(crate) enum DeclInfo {
    /// Signal, variable or constant. `init` is only kept for constants.
    Object {
        subtype: SubtypeIndication,
        init: Option<ConditionalExpression>,
    },
    /// Port, generic or subprogram parameter. `default` is only kept for generics.
    Interface {
        subtype: SubtypeIndication,
        default: Option<ConditionalExpression>,
    },
    /// Port with a mode view
    ViewInterface {
        view: Name,
        array: bool,
        subtype: Option<SubtypeIndication>,
    },
    RecordElement {
        subtype: SubtypeIndication,
    },
    /// Mode view with the modes of its elements
    View {
        subtype: SubtypeIndication,
        elements: Vec<(Symbol, ElementMode)>,
    },
    Alias {
        subtype: Option<SubtypeIndication>,
        name: Name,
    },
    Subtype(SubtypeIndication),
    /// Array type; `index` is set only for a one-dimensional constrained array.
    ArrayType {
        index: Option<DiscreteRange>,
        indexes: Vec<ArrayIndex>,
        element: SubtypeIndication,
    },
    /// Integer or floating-point type
    IntegerType(Range),
    PhysicalType(Range),
    EnumType(Vec<EnumerationLiteral>),
    AccessType(SubtypeIndication),
    FileType(Name),
    /// The entity of a configuration declaration
    Configuration(EntityId),
    Function {
        pure: bool,
    },
}

type UnitDecls = FnvHashMap<EntityId, Arc<DeclInfo>>;

/// Declarations per design unit, kept across lint runs.
///
/// Entity ids are only valid until their unit is re-analyzed, and re-analysis
/// always reports the unit in `analyzed_units`, so dropping those units' entries
/// (see [DeclCache::invalidate]) keeps the cache consistent. Arena ids are never
/// reused, so a stale entry could not be hit by a new entity anyway.
#[derive(Default)]
pub(crate) struct DeclCache {
    units: FnvHashMap<(Symbol, UnitKey), UnitDecls>,
}

impl DeclCache {
    pub fn invalidate(&mut self, root: &DesignRoot, analyzed_units: &[crate::ast::UnitId]) {
        for unit in analyzed_units {
            self.units
                .remove(&(unit.library_name().clone(), unit.key().clone()));
        }
        self.units.retain(|(library_name, key), _| {
            root.get_lib(library_name)
                .is_some_and(|library| library.get_unit(key).is_some())
        });
    }
}

struct DeclIndexer {
    decls: UnitDecls,
}

impl DeclIndexer {
    fn insert(&mut self, decl: &FoundDeclaration<'_>, info: impl FnOnce() -> Option<DeclInfo>) {
        if let Some(id) = decl.reference.get() {
            if let Some(info) = info() {
                self.decls.insert(id, Arc::new(info));
            }
        }
    }
}

impl Searcher for DeclIndexer {
    fn search_decl(&mut self, _ctx: &dyn TokenAccess, decl: FoundDeclaration<'_>) -> SearchState {
        match &decl.ast {
            DeclarationItem::Object(object) => self.insert(&decl, || {
                Some(DeclInfo::Object {
                    subtype: object.subtype_indication.clone(),
                    init: if object.class == ObjectClass::Constant {
                        object.expression.as_ref().map(|expr| expr.item.clone())
                    } else {
                        None
                    },
                })
            }),
            DeclarationItem::InterfaceObject(object) => {
                self.insert(&decl, || interface_info(object))
            }
            // The search does not visit block headers
            DeclarationItem::ConcurrentStatement(statement) => {
                if let ConcurrentStatement::Block(block) = &statement.statement.item {
                    let lists = [&block.header.generic_clause, &block.header.port_clause];
                    for list in lists.into_iter().flatten() {
                        for item in list.items.iter() {
                            if let InterfaceDeclaration::Object(object) = item {
                                for ident in object.idents.iter() {
                                    if let (Some(id), Some(info)) =
                                        (ident.decl.get(), interface_info(object))
                                    {
                                        self.decls.insert(id, Arc::new(info));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            DeclarationItem::ElementDeclaration(elem) => self.insert(&decl, || {
                Some(DeclInfo::RecordElement {
                    subtype: elem.subtype.clone(),
                })
            }),
            DeclarationItem::Alias(AliasDeclaration {
                subtype_indication,
                name,
                ..
            }) => self.insert(&decl, || {
                Some(DeclInfo::Alias {
                    subtype: subtype_indication.clone(),
                    name: name.item.clone(),
                })
            }),
            DeclarationItem::Type(type_decl) => self.insert(&decl, || match &type_decl.def {
                TypeDefinition::Subtype(subtype) => Some(DeclInfo::Subtype(subtype.clone())),
                TypeDefinition::Array(indexes, _, element) => Some(DeclInfo::ArrayType {
                    index: match indexes.as_slice() {
                        [ArrayIndex::Discrete(range)] => Some(range.item.clone()),
                        _ => None,
                    },
                    indexes: indexes.clone(),
                    element: element.clone(),
                }),
                TypeDefinition::Numeric(range) => Some(DeclInfo::IntegerType(range.clone())),
                TypeDefinition::Physical(physical) => {
                    Some(DeclInfo::PhysicalType(physical.range.clone()))
                }
                TypeDefinition::Enumeration(literals) => Some(DeclInfo::EnumType(
                    literals
                        .iter()
                        .map(|literal| literal.tree.item.clone())
                        .collect(),
                )),
                TypeDefinition::Access(subtype) => Some(DeclInfo::AccessType(subtype.clone())),
                TypeDefinition::File(name) => Some(DeclInfo::FileType(name.item.clone())),
                _ => None,
            }),
            DeclarationItem::SubprogramDecl(SubprogramSpecification::Function(function)) => self
                .insert(&decl, || {
                    Some(DeclInfo::Function {
                        pure: function.pure,
                    })
                }),
            DeclarationItem::Subprogram(body) => {
                if let SubprogramSpecification::Function(function) = &body.specification {
                    self.insert(&decl, || {
                        Some(DeclInfo::Function {
                            pure: function.pure,
                        })
                    })
                }
            }
            DeclarationItem::View(view) => self.insert(&decl, || {
                Some(DeclInfo::View {
                    subtype: view.typ.clone(),
                    elements: view
                        .elements
                        .iter()
                        .flat_map(|element| {
                            element
                                .names
                                .iter()
                                .map(|name| (name.tree.item.clone(), element.mode.clone()))
                        })
                        .collect(),
                })
            }),
            DeclarationItem::Configuration(config) => self.insert(&decl, || {
                Some(DeclInfo::Configuration(
                    config.entity_name.item.get_suffix_reference()?,
                ))
            }),
            _ => {}
        }
        SearchState::NotFinished
    }
}

/// Shared context for static evaluation and the length model during one lint run.
pub(crate) struct Model<'a> {
    pub root: &'a DesignRoot,
    cache: RefCell<&'a mut DeclCache>,
    source_units: OnceCell<FnvHashMap<Source, Vec<(Symbol, UnitKey)>>>,
    depth: Cell<u32>,
}

impl<'a> Model<'a> {
    pub fn new(root: &'a DesignRoot, cache: &'a mut DeclCache) -> Model<'a> {
        Model {
            root,
            cache: RefCell::new(cache),
            source_units: OnceCell::new(),
            depth: Cell::new(0),
        }
    }

    /// Index a unit whose analysis result the caller already holds.
    pub fn seed(
        &self,
        library_name: &Symbol,
        key: &UnitKey,
        unit: &impl Search,
        ctx: &dyn TokenAccess,
    ) {
        let key = (library_name.clone(), key.clone());
        if self.cache.borrow().units.contains_key(&key) {
            return;
        }
        let decls = index_unit(unit, ctx);
        self.cache.borrow_mut().units.insert(key, decls);
    }

    fn source_units(&self) -> &FnvHashMap<Source, Vec<(Symbol, UnitKey)>> {
        self.source_units.get_or_init(|| {
            let mut map: FnvHashMap<Source, Vec<(Symbol, UnitKey)>> = FnvHashMap::default();
            for library in self.root.libraries() {
                for unit in library.units() {
                    map.entry(unit.source().clone())
                        .or_default()
                        .push((library.name().clone(), unit.key().clone()));
                }
            }
            map
        })
    }

    fn ensure_indexed(&self, key: &(Symbol, UnitKey)) {
        if self.cache.borrow().units.contains_key(key) {
            return;
        }
        let Some(unit) = self
            .root
            .get_lib(&key.0)
            .and_then(|library| library.get_unit(&key.1))
        else {
            return;
        };
        let Some(guard) = unit.unit.get() else {
            return;
        };
        let decls = index_unit(&*guard, &unit.tokens);
        drop(guard);
        self.cache.borrow_mut().units.insert(key.clone(), decls);
    }

    /// The declaration of an entity, if it is declared in an analyzed unit.
    pub fn decl(&self, id: EntityId) -> Option<Arc<DeclInfo>> {
        let ent = self.ent(id)?;
        let source = ent.decl_pos()?.source();
        let keys = self.source_units().get(source)?;
        for key in keys {
            self.ensure_indexed(key);
            let cache = self.cache.borrow();
            if let Some(info) = cache.units.get(key).and_then(|decls| decls.get(&id)) {
                return Some(info.clone());
            }
        }
        None
    }

    /// Get an entity, checking that the id is valid.
    pub fn ent(&self, id: EntityId) -> Option<EntRef<'a>> {
        let id = self.root.entity_id_from_raw(id.to_raw())?;
        Some(self.root.get_ent(id))
    }

    pub fn ent_of_name(&self, name: &Name) -> Option<EntRef<'a>> {
        self.ent(name.get_suffix_reference()?)
    }

    /// Run `f` one level deeper; gives up beyond a fixed depth to stop cycles in broken code.
    pub fn nested<T>(&self, f: impl FnOnce() -> Option<T>) -> Option<T> {
        let depth = self.depth.get();
        if depth >= MAX_DEPTH {
            return None;
        }
        self.depth.set(depth + 1);
        let result = f();
        self.depth.set(depth);
        result
    }

    pub fn symbol_name(&self, raw: usize) -> String {
        self.root
            .entity_id_from_raw(raw)
            .map(|id| self.root.get_ent(id).designator().to_string())
            .unwrap_or_else(|| "?".to_owned())
    }

    pub fn format_poly(&self, poly: &Poly) -> String {
        poly.format(|raw| self.symbol_name(raw))
    }

    pub fn eval_cond(&self, expr: &ConditionalExpression) -> Option<Poly> {
        match expr {
            ConditionalExpression::Simple(expr) => self.eval(expr),
            _ => None,
        }
    }

    /// Evaluate an integer expression.
    pub fn eval(&self, expr: &Expression) -> Option<Poly> {
        match expr {
            Expression::Literal(Literal::AbstractLiteral(AbstractLiteral::Integer(value))) => {
                Some(Poly::constant(i64::try_from(*value).ok()?))
            }
            Expression::Parenthesized(expr) => self.eval_cond(&expr.item),
            Expression::Qualified(qualified) => self.eval(&qualified.expr.item),
            Expression::Unary(op, operand) => {
                if !self.is_integer_operator(op.item.reference.get()) {
                    return None;
                }
                let value = self.eval(&operand.item)?;
                match op.item.item {
                    Operator::Plus => Some(value),
                    Operator::Minus => value.neg(),
                    Operator::Abs => value.abs(),
                    _ => None,
                }
            }
            Expression::Binary(op, lhs, rhs) => {
                if !self.is_integer_operator(op.item.reference.get()) {
                    return None;
                }
                let l = self.eval(&lhs.item)?;
                let r = self.eval(&rhs.item)?;
                match op.item.item {
                    Operator::Plus => l.add(&r),
                    Operator::Minus => l.sub(&r),
                    Operator::Times => l.mul(&r),
                    Operator::Div => l.div(&r),
                    Operator::Pow => l.pow(&r),
                    Operator::Rem => l.rem(&r),
                    Operator::Mod => l.modulo(&r),
                    _ => None,
                }
            }
            Expression::Name(name) => self.eval_name(name),
            _ => None,
        }
    }

    /// An unresolved operator is accepted since the operands must then evaluate on their own;
    /// a resolved one must be a predefined operator returning an integer.
    fn is_integer_operator(&self, reference: Option<EntityId>) -> bool {
        let Some(id) = reference else {
            return true;
        };
        let Some(ent) = self.ent(id) else {
            return false;
        };
        ent.is_implicit()
            && OverloadedEnt::from_any(ent)
                .and_then(|ovl| ovl.return_type())
                .is_some_and(|typ| typ.base().is_any_integer())
    }

    fn eval_name(&self, name: &Name) -> Option<Poly> {
        match name {
            Name::Designator(_) | Name::Selected(..) => {
                let id = name.get_suffix_reference()?;
                self.nested(|| self.eval_entity(id))
            }
            Name::Attribute(attr) => self.nested(|| self.eval_attribute(attr)),
            _ => None,
        }
    }

    fn eval_entity(&self, id: EntityId) -> Option<Poly> {
        let ent = self.ent(id)?;
        match ent.kind() {
            AnyEntKind::Object(object) => {
                if !object.subtype.base().is_any_integer() {
                    return None;
                }
                match &object.iface {
                    Some(ObjectInterface::Generic) => Some(Poly::symbol(ent.id())),
                    None if object.class == ObjectClass::Constant => {
                        match self.decl(ent.id())?.as_ref() {
                            DeclInfo::Object {
                                init: Some(init), ..
                            } => self.eval_cond(init),
                            _ => None,
                        }
                    }
                    _ => None,
                }
            }
            AnyEntKind::LoopParameter(Some(typ)) if typ.is_any_integer() => {
                Some(Poly::symbol(ent.id()))
            }
            _ => None,
        }
    }

    fn eval_attribute(&self, attr: &AttributeName) -> Option<Poly> {
        if attr.signature.is_some() {
            return None;
        }
        // Only the first dimension is modelled
        if let Some(expr) = &attr.expr {
            if self.eval(&expr.item)?.as_constant()? != 1 {
                return None;
            }
        }
        let prefix = &attr.name.item;
        match attr.attr.item {
            AttributeDesignator::Length => self.length_of_prefix(prefix),
            AttributeDesignator::Left
            | AttributeDesignator::Right
            | AttributeDesignator::High
            | AttributeDesignator::Low => {
                let range = self.range_of_prefix(prefix)?;
                match attr.attr.item {
                    AttributeDesignator::Left => Some(range.left),
                    AttributeDesignator::Right => Some(range.right),
                    AttributeDesignator::High => Some(range.high()),
                    _ => Some(range.low()),
                }
            }
            _ => None,
        }
    }

    /// Evaluate a boolean expression; `None` if it cannot be decided.
    pub fn eval_bool(&self, expr: &Expression) -> Option<bool> {
        match expr {
            Expression::Parenthesized(expr) => match &expr.item {
                ConditionalExpression::Simple(expr) => self.eval_bool(expr),
                _ => None,
            },
            Expression::Qualified(qualified) => self.eval_bool(&qualified.expr.item),
            Expression::Unary(op, operand) => match op.item.item {
                Operator::Not if self.is_boolean_operator(op.item.reference.get()) => {
                    Some(!self.eval_bool(&operand.item)?)
                }
                _ => None,
            },
            Expression::Binary(op, lhs, rhs) => {
                let reference = op.item.reference.get();
                match op.item.item {
                    Operator::And
                    | Operator::Or
                    | Operator::Nand
                    | Operator::Nor
                    | Operator::Xor
                    | Operator::Xnor => {
                        if !self.is_boolean_operator(reference) {
                            return None;
                        }
                        let l = self.eval_bool(&lhs.item);
                        let r = self.eval_bool(&rhs.item);
                        let and = || match (l, r) {
                            (Some(false), _) | (_, Some(false)) => Some(false),
                            (Some(true), Some(true)) => Some(true),
                            _ => None,
                        };
                        let or = || match (l, r) {
                            (Some(true), _) | (_, Some(true)) => Some(true),
                            (Some(false), Some(false)) => Some(false),
                            _ => None,
                        };
                        match op.item.item {
                            Operator::And => and(),
                            Operator::Or => or(),
                            Operator::Nand => and().map(|value| !value),
                            Operator::Nor => or().map(|value| !value),
                            Operator::Xor => Some(l? != r?),
                            _ => Some(l? == r?),
                        }
                    }
                    Operator::EQ
                    | Operator::NE
                    | Operator::LT
                    | Operator::LTE
                    | Operator::GT
                    | Operator::GTE => {
                        if !self.is_predefined(reference) {
                            return None;
                        }
                        let ordering = if let (Some(l), Some(r)) =
                            (self.eval(&lhs.item), self.eval(&rhs.item))
                        {
                            l.sub(&r)?.as_constant()?.cmp(&0)
                        } else if matches!(op.item.item, Operator::EQ | Operator::NE) {
                            let l = self.eval_bool(&lhs.item)?;
                            let r = self.eval_bool(&rhs.item)?;
                            if l == r {
                                std::cmp::Ordering::Equal
                            } else {
                                std::cmp::Ordering::Less
                            }
                        } else {
                            return None;
                        };
                        Some(match op.item.item {
                            Operator::EQ => ordering.is_eq(),
                            Operator::NE => ordering.is_ne(),
                            Operator::LT => ordering.is_lt(),
                            Operator::LTE => ordering.is_le(),
                            Operator::GT => ordering.is_gt(),
                            _ => ordering.is_ge(),
                        })
                    }
                    _ => None,
                }
            }
            Expression::Name(name) => match name.as_ref() {
                Name::Designator(_) | Name::Selected(..) => {
                    let ent = self.ent_of_name(name)?;
                    self.nested(|| self.eval_bool_entity(ent))
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn eval_bool_entity(&self, ent: EntRef<'_>) -> Option<bool> {
        match ent.kind() {
            AnyEntKind::Overloaded(Overloaded::EnumLiteral(signature)) => {
                if !is_boolean(signature.return_type()?) {
                    return None;
                }
                match ent.designator().to_string().to_ascii_lowercase().as_str() {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                }
            }
            AnyEntKind::Object(object)
                if object.iface.is_none()
                    && object.class == ObjectClass::Constant
                    && is_boolean(object.subtype.type_mark()) =>
            {
                match self.decl(ent.id())?.as_ref() {
                    DeclInfo::Object {
                        init: Some(ConditionalExpression::Simple(init)),
                        ..
                    } => self.eval_bool(init),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// An unresolved operator is accepted since the operands must then evaluate on their own.
    fn is_predefined(&self, reference: Option<EntityId>) -> bool {
        reference.is_none_or(|id| self.ent(id).is_some_and(|ent| ent.is_implicit()))
    }

    pub fn is_boolean_operator(&self, reference: Option<EntityId>) -> bool {
        let Some(id) = reference else {
            return true;
        };
        self.ent(id).is_some_and(|ent| {
            ent.is_implicit()
                && OverloadedEnt::from_any(ent)
                    .and_then(|ovl| ovl.return_type())
                    .is_some_and(is_boolean)
        })
    }

    /// True if the value of the expression does not depend on generics, signals, variables,
    /// ports, parameters or loop indexes, so that it is the same in every instance.
    /// Unresolved names are not static.
    pub fn is_static(&self, expr: &Expression) -> bool {
        match expr {
            Expression::Literal(_) => true,
            Expression::Parenthesized(expr) => match &expr.item {
                ConditionalExpression::Simple(expr) => self.is_static(expr),
                _ => false,
            },
            Expression::Qualified(qualified) => self.is_static(&qualified.expr.item),
            Expression::Unary(_, operand) => self.is_static(&operand.item),
            Expression::Binary(_, lhs, rhs) => {
                self.is_static(&lhs.item) && self.is_static(&rhs.item)
            }
            Expression::Aggregate(assocs) => assocs.iter().all(|assoc| match &assoc.item {
                ElementAssociation::Positional(expr) => self.is_static(&expr.item),
                ElementAssociation::Named(_, expr) => self.is_static(&expr.item),
            }),
            Expression::Name(name) => self.nested(|| Some(self.is_static_name(name))) == Some(true),
            _ => false,
        }
    }

    fn is_static_name(&self, name: &Name) -> bool {
        match name {
            Name::Designator(_) | Name::Selected(..) => {
                let Some(ent) = self.ent_of_name(name) else {
                    return false;
                };
                match ent.kind() {
                    AnyEntKind::Overloaded(Overloaded::EnumLiteral(_)) => true,
                    // Predefined functions are pure, except for those on files, whose
                    // arguments are not static
                    AnyEntKind::Overloaded(
                        Overloaded::Subprogram(_) | Overloaded::SubprogramDecl(_),
                    ) if ent.is_implicit() => true,
                    AnyEntKind::Overloaded(
                        Overloaded::Subprogram(_) | Overloaded::SubprogramDecl(_),
                    ) => matches!(
                        self.decl(ent.id()).as_deref(),
                        Some(DeclInfo::Function { pure: true })
                    ),
                    AnyEntKind::Type(_) | AnyEntKind::DeferredConstant(_) => true,
                    AnyEntKind::Object(object)
                        if object.iface.is_none() && object.class == ObjectClass::Constant =>
                    {
                        match self.decl(ent.id()).as_deref() {
                            Some(DeclInfo::Object {
                                init: Some(ConditionalExpression::Simple(init)),
                                ..
                            }) => self.is_static(init),
                            _ => false,
                        }
                    }
                    _ => false,
                }
            }
            Name::CallOrIndexed(call) => {
                self.is_static_name(&call.name.item)
                    && call
                        .parameters
                        .items
                        .iter()
                        .all(|assoc| match &assoc.actual.item {
                            crate::ast::ActualPart::Expression(ConditionalExpression::Simple(
                                expr,
                            )) => self.is_static(expr),
                            _ => false,
                        })
            }
            Name::Attribute(attr) => {
                attr.signature.is_none()
                    && self.is_static_name(&attr.name.item)
                    && attr
                        .expr
                        .as_ref()
                        .is_none_or(|expr| self.is_static(&expr.item))
            }
            _ => false,
        }
    }

    /// True if entity `symbol` is declared inside entity `scope`.
    pub fn is_declared_in(&self, symbol: usize, scope: EntityId) -> bool {
        let mut ent = self
            .root
            .entity_id_from_raw(symbol)
            .map(|id| self.root.get_ent(id));
        for _ in 0..MAX_DEPTH {
            let Some(current) = ent else {
                return false;
            };
            if current.id() == scope {
                return true;
            }
            ent = current.parent;
        }
        // Unknown depth: assume the worst
        true
    }

    /// True if the type is an array type.
    pub fn is_array_type(&self, typ: crate::named_entity::TypeEnt<'_>) -> bool {
        matches!(typ.base_type().kind(), Type::Array { .. })
    }
}

/// True for the type BOOLEAN of package STANDARD.
fn is_boolean(typ: TypeEnt<'_>) -> bool {
    let typ = typ.base_type();
    typ.designator().to_string().eq_ignore_ascii_case("boolean")
        && typ.parent.is_some_and(|parent| {
            parent
                .designator()
                .to_string()
                .eq_ignore_ascii_case("standard")
                && matches!(parent.kind(), AnyEntKind::Design(_))
        })
}

fn interface_info(object: &InterfaceObjectDeclaration) -> Option<DeclInfo> {
    match &object.mode {
        ModeIndication::Simple(simple) => match &simple.type_indication {
            InterfaceTypeIndication::Subtype(subtype) => Some(DeclInfo::Interface {
                subtype: subtype.clone(),
                default: if object.list_type == InterfaceType::Generic {
                    simple.expression.as_ref().map(|expr| expr.item.clone())
                } else {
                    None
                },
            }),
            _ => None,
        },
        ModeIndication::View(view) => Some(DeclInfo::ViewInterface {
            view: view.name.item.clone(),
            array: view.kind == ModeViewIndicationKind::Array,
            subtype: view
                .subtype_indication
                .as_ref()
                .map(|(_, subtype)| subtype.clone()),
        }),
    }
}

fn index_unit(unit: &impl Search, ctx: &dyn TokenAccess) -> UnitDecls {
    let mut indexer = DeclIndexer {
        decls: FnvHashMap::default(),
    };
    let _ = unit.search(ctx, &mut indexer);
    indexer.decls
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::tests::LibraryBuilder;
    use crate::syntax::test::check_no_diagnostics;

    fn sym(raw: usize) -> Poly {
        Poly::symbol(EntityId::from_raw(raw))
    }

    fn c(value: i64) -> Poly {
        Poly::constant(value)
    }

    fn name(raw: usize) -> String {
        format!("S{raw}")
    }

    #[test]
    fn poly_arithmetic() {
        let g = sym(1);
        let width = g
            .sub(&c(1))
            .unwrap()
            .sub(&c(0))
            .unwrap()
            .add(&c(1))
            .unwrap();
        assert_eq!(width, g);
        assert_eq!(width.as_constant(), None);
        assert_eq!(c(4).add(&c(-4)).unwrap().as_constant(), Some(0));

        // ((i+1)*8-1) - i*8 + 1 = 8
        let i = sym(2);
        let high = i
            .add(&c(1))
            .unwrap()
            .mul(&c(8))
            .unwrap()
            .sub(&c(1))
            .unwrap();
        let low = i.mul(&c(8)).unwrap();
        assert_eq!(high.sub(&low).unwrap().add(&c(1)).unwrap(), c(8));

        // (a+b)*(a-b) = a**2 - b**2
        let (a, b) = (sym(3), sym(4));
        let product = a.add(&b).unwrap().mul(&a.sub(&b).unwrap()).unwrap();
        let expected = a.mul(&a).unwrap().sub(&b.mul(&b).unwrap()).unwrap();
        assert_eq!(product, expected);
    }

    #[test]
    fn poly_division_and_modulo() {
        assert_eq!(c(7).div(&c(2)), Some(c(3)));
        assert_eq!(c(-7).div(&c(2)), Some(c(-3)));
        assert_eq!(c(7).div(&c(0)), None);
        let g = sym(1);
        assert_eq!(
            g.mul(&c(4)).unwrap().div(&c(2)),
            Some(g.mul(&c(2)).unwrap())
        );
        // G/2 is not exact for odd G
        assert_eq!(g.div(&c(2)), None);
        assert_eq!(c(8).div(&g), None);

        assert_eq!(c(-7).rem(&c(2)), Some(c(-1)));
        assert_eq!(c(-7).modulo(&c(2)), Some(c(1)));
        assert_eq!(c(7).modulo(&c(-2)), Some(c(-1)));
        assert_eq!(c(7).modulo(&c(0)), None);
        assert_eq!(g.rem(&c(2)), None);
        assert_eq!(c(-3).abs(), Some(c(3)));
        assert_eq!(g.abs(), None);
    }

    #[test]
    fn poly_power_and_limits() {
        assert_eq!(c(2).pow(&c(10)), Some(c(1024)));
        assert_eq!(c(2).pow(&c(0)), Some(c(1)));
        assert_eq!(c(2).pow(&c(-1)), None);
        assert_eq!(c(2).pow(&c(63)), None, "overflow");
        assert_eq!(c(i64::MAX).add(&c(1)), None);
        assert_eq!(c(i64::MIN).neg(), None);
        assert_eq!(sym(1).pow(&c(MAX_DEGREE as i64 + 1)), None);
        let g = sym(1);
        assert_eq!(g.pow(&c(2)), g.mul(&g));
    }

    #[test]
    fn poly_substitution_is_simultaneous() {
        // G := G - 1 applied to G*(G + 1) gives (G - 1)*G
        let g = sym(1);
        let poly = g.mul(&g.add(&c(1)).unwrap()).unwrap();
        let mut map = FnvHashMap::default();
        map.insert(1, g.sub(&c(1)).unwrap());
        let expected = g.sub(&c(1)).unwrap().mul(&g).unwrap();
        assert_eq!(poly.substitute(&map), Some(expected));
        // Swapping two symbols
        let (a, b) = (sym(2), sym(3));
        let mut swap = FnvHashMap::default();
        swap.insert(2, b.clone());
        swap.insert(3, a.clone());
        let poly = a.mul(&c(2)).unwrap().add(&b).unwrap();
        assert_eq!(poly.substitute(&swap), b.mul(&c(2)).unwrap().add(&a));
        // A symbol without replacement is unknown
        assert_eq!(sym(4).substitute(&map), None);
        assert_eq!(c(5).substitute(&map), Some(c(5)));
    }

    #[test]
    fn poly_format() {
        assert_eq!(c(0).format(name), "0");
        assert_eq!(c(-3).format(name), "-3");
        assert_eq!(sym(1).add(&c(1)).unwrap().format(name), "S1 + 1");
        assert_eq!(
            sym(1).mul(&c(2)).unwrap().sub(&c(1)).unwrap().format(name),
            "2*S1 - 1"
        );
        assert_eq!(c(1).sub(&sym(1)).unwrap().format(name), "-S1 + 1");
        assert_eq!(sym(1).mul(&sym(1)).unwrap().format(name), "S1**2");
        assert_eq!(sym(2).mul(&sym(1)).unwrap().format(name), "S1*S2");
    }

    /// Evaluate the initial value of every constant called `C_<value>` and check that
    /// it matches the expected value encoded in the name (`n` for negative, `X` for unknown).
    fn check_constants(builder: LibraryBuilder) {
        let (root, diagnostics) = builder.get_analyzed_root();
        check_no_diagnostics(&diagnostics);
        let mut cache = DeclCache::default();
        let model = Model::new(&root, &mut cache);
        let lib = root.get_lib(&root.symbol_utf8("libname")).unwrap();
        let mut checked = 0;
        for unit in lib.units() {
            let decls = index_unit(&*unit.unit.expect_analyzed(), &unit.tokens);
            for (id, info) in decls.iter() {
                let DeclInfo::Object {
                    init: Some(init), ..
                } = info.as_ref()
                else {
                    continue;
                };
                let ent = root.get_ent(*id);
                let designator = ent.designator().to_string();
                let Some(expected) = designator.strip_prefix("C_") else {
                    continue;
                };
                let got = model.eval_cond(init).map(|poly| model.format_poly(&poly));
                let expected = if expected.starts_with(['X', 'x']) {
                    None
                } else {
                    Some(expected.replace(['n', 'N'], "-"))
                };
                let got_value = got.map(|value| value.replace(' ', ""));
                assert_eq!(got_value, expected, "constant {designator}");
                checked += 1;
            }
        }
        assert!(checked > 0);
    }

    #[test]
    fn evaluates_constants() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
package pkg is
    constant WIDTH : natural := 8;
    constant C_8 : natural := WIDTH;
    constant C_16 : natural := WIDTH * 2;
    constant C_15 : integer := 2 * WIDTH - 1;
    constant C_n7 : integer := -WIDTH + 1;
    constant C_3 : integer := (WIDTH - 1) / 2;
    constant C_1 : integer := 7 mod 3;
    constant C_n1 : integer := (-7) rem 3;
    constant C_256 : integer := 2 ** WIDTH;
    constant C_5 : integer := abs (-5);
    constant C_X1 : real := 1.0;
    constant C_X2 : time := 1 ns;
    constant RANGED : bit_vector(WIDTH - 1 downto 2) := (others => '0');
    constant C_6 : natural := RANGED'length;
    constant C_2 : natural := RANGED'low;
    constant C_7 : natural := RANGED'left;
    constant DEFERRED : natural;
    constant C_X3 : natural := DEFERRED + 1;
    function f return natural;
    constant C_X4 : natural := f;
    constant C_X5 : integer := 7 / 0;
    constant C_X6 : integer := 2 ** 70;
end package;

package body pkg is
    constant DEFERRED : natural := 1;
    function f return natural is
    begin
        return 1;
    end function;
end package body;

use work.pkg.all;
package other is
    constant C_9 : natural := WIDTH + 1;
    constant C_10 : natural := work.pkg.C_8 + 2;
end package;
",
        );
        check_constants(builder);
    }

    #[test]
    fn evaluates_generics_and_loop_parameters_as_symbols() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
entity ent is
    generic (G_W : natural; G_R : real := 1.0);
end entity;

architecture a of ent is
    constant C_G_W : natural := G_W;
    constant C_X1 : natural := natural(G_R);
begin
    gen: for i in 0 to 3 generate
        constant C_i : natural := i;
    begin
    end generate;
end architecture;
",
        );
        check_constants(builder);
    }

    #[test]
    fn circular_constants_are_unknown() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
package pkg is
    constant C_X : natural := C_X + 1;
end package;
",
        );
        let (root, _) = builder.get_analyzed_root();
        let mut cache = DeclCache::default();
        let model = Model::new(&root, &mut cache);
        let lib = root.get_lib(&root.symbol_utf8("libname")).unwrap();
        for unit in lib.units() {
            let decls = index_unit(&*unit.unit.expect_analyzed(), &unit.tokens);
            for info in decls.values() {
                if let DeclInfo::Object {
                    init: Some(init), ..
                } = info.as_ref()
                {
                    assert_eq!(model.eval_cond(init), None);
                }
            }
        }
    }
}
