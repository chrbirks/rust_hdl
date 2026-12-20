// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, Christian Birk Sørensen

//! Lint for one-dimensional arrays whose lengths provably differ, e.g. assigning a
//! 4-element vector to an 8-element signal or comparing vectors of different lengths.
//!
//! The analysis only type checks base types, so this runs after analysis on the
//! resolved AST. Lengths are [Poly]s; a diagnostic is only emitted when both lengths
//! are known and their difference is a non-zero constant. Anything unknown is silent.

mod index_checks;

use super::static_eval::{DeclCache, DeclInfo, Model, Poly};
use crate::analysis::static_expression::bit_string_to_string;
use crate::analysis::{DesignRoot, LockedUnit};
use crate::ast::search::{DeclarationItem, FoundDeclaration, Search, SearchState, Searcher};
use crate::ast::token_range::WithToken;
use crate::ast::token_range::WithTokenSpan;
use crate::ast::{
    AbstractLiteral, ActualPart, Allocator, AssignmentRightHand, AssociationElement,
    AttributeDesignator, AttributeName, CallOrIndexed, Choice, ConcurrentStatement,
    ConditionalExpression, Conditionals, DelayMechanism, Designator, Direction, DiscreteRange,
    ElementAssociation, Expression, HasUnitId, InterfaceTypeIndication, IterationScheme,
    LabeledSequentialStatement, Literal, MapAspect, ModeIndication, Name, Operator, Range,
    RangeAttribute, SequentialStatement, SignalAssignment, SubprogramSpecification,
    SubtypeConstraint, SubtypeIndication, Target, TypeAttribute, TypeDefinition, UnitId, UnitKey,
    Waveform, WithDecl, WithRef,
};
use crate::ast::{Alternative, GenerateBody};
use crate::ast::{
    BlockHeader, InstantiatedUnit, InstantiationStatement, InterfaceDeclaration, InterfaceList,
    Mode, PackageInstantiation,
};
use crate::data::{DiagnosticHandler, ErrorCode, Symbol};
use crate::named_entity::{
    AnyEntKind, Design, InterfaceMode, ObjectInterface, Overloaded, OverloadedEnt, Reference, Type,
    TypeEnt,
};
use crate::{Config, Diagnostic, EntRef, EntityId, SrcPos, TokenAccess, TokenSpan};
use fnv::{FnvHashMap, FnvHashSet};
use std::collections::hash_map::Entry;

/// A range with statically known bounds.
pub(crate) struct RangeVal {
    pub left: Poly,
    pub right: Poly,
    pub direction: Direction,
}

impl RangeVal {
    pub fn high(self) -> Poly {
        match self.direction {
            Direction::Ascending => self.right,
            Direction::Descending => self.left,
        }
    }

    pub fn low(self) -> Poly {
        match self.direction {
            Direction::Ascending => self.left,
            Direction::Descending => self.right,
        }
    }

    fn reversed(self) -> RangeVal {
        RangeVal {
            left: self.right,
            right: self.left,
            direction: match self.direction {
                Direction::Ascending => Direction::Descending,
                Direction::Descending => Direction::Ascending,
            },
        }
    }

    /// The number of elements. A symbolic range is assumed not to be null.
    fn length(&self) -> Option<Poly> {
        let span = match self.direction {
            Direction::Ascending => self.right.sub(&self.left)?,
            Direction::Descending => self.left.sub(&self.right)?,
        };
        let length = span.add(&Poly::constant(1))?;
        match length.as_constant() {
            Some(value) if value < 0 => Some(Poly::constant(0)),
            _ => Some(length),
        }
    }
}

/// Function or operator identity needed by the length model.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Origin {
    Predefined,
    StdLogic1164,
    NumericStd,
    Other,
}

impl<'a> Model<'a> {
    fn is_type(&self, ent: EntRef<'_>) -> bool {
        matches!(ent.kind(), AnyEntKind::Type(_))
    }

    /// `'length` of an attribute prefix, which may be a type or an object.
    pub fn length_of_prefix(&self, prefix: &Name) -> Option<Poly> {
        if let Some(ent) = self.ent_of_name(prefix) {
            if self.is_type(ent) {
                return self.length_of_type(ent.id());
            }
        }
        self.length_of_name(prefix)
    }

    /// The index range of an attribute prefix, which may be a type or an object.
    pub fn range_of_prefix(&self, prefix: &Name) -> Option<RangeVal> {
        if let Some(ent) = self.ent_of_name(prefix) {
            if self.is_type(ent) {
                return if self.is_array_type(TypeEnt::from_any(ent)?) {
                    self.range_of_array_type(ent.id())
                } else {
                    self.range_of_scalar_type(ent.id())
                };
            }
        }
        self.range_of_name(prefix)
    }

    fn range_of_name(&self, name: &Name) -> Option<RangeVal> {
        match name {
            Name::Designator(_) | Name::Selected(..) => {
                let id = name.get_suffix_reference()?;
                self.nested(|| self.range_of_object(id))
            }
            Name::Slice(prefix, range) => {
                prefix.item.get_suffix_reference_disregard_index()?;
                self.range_of_discrete_range(range)
            }
            _ => None,
        }
    }

    fn range_of_object(&self, id: EntityId) -> Option<RangeVal> {
        if !is_object_like(self.ent(id)?) {
            return None;
        }
        match self.decl(id)?.as_ref() {
            DeclInfo::Object { subtype, .. }
            | DeclInfo::Interface { subtype, .. }
            | DeclInfo::RecordElement { subtype } => self.range_of_subtype(subtype),
            DeclInfo::Alias { subtype, name } => match subtype {
                Some(subtype) => self.range_of_subtype(subtype),
                None => self.range_of_name(name),
            },
            _ => None,
        }
    }

    /// The index range of an array subtype indication.
    fn range_of_subtype(&self, subtype: &SubtypeIndication) -> Option<RangeVal> {
        match &subtype.constraint {
            Some(constraint) => match &constraint.item {
                SubtypeConstraint::Array(ranges, _) => match ranges.as_slice() {
                    [range] => self.range_of_discrete_range(&range.item),
                    _ => None,
                },
                _ => None,
            },
            None => match &subtype.type_mark.item {
                Name::Attribute(attr) => match attr.attr.item {
                    AttributeDesignator::Type(TypeAttribute::Subtype) => {
                        self.nested(|| self.range_of_name(&attr.name.item))
                    }
                    _ => None,
                },
                type_mark => {
                    let id = type_mark.get_suffix_reference()?;
                    self.range_of_array_type(id)
                }
            },
        }
    }

    fn range_of_array_type(&self, id: EntityId) -> Option<RangeVal> {
        self.nested(|| {
            let ent = self.ent(id)?;
            if let AnyEntKind::Type(Type::Alias(aliased)) = ent.kind() {
                return self.range_of_array_type(aliased.id());
            }
            match self.decl(id)?.as_ref() {
                DeclInfo::Subtype(subtype) => self.range_of_subtype(subtype),
                DeclInfo::ArrayType {
                    index: Some(index), ..
                } => self.range_of_discrete_range(index),
                _ => None,
            }
        })
    }

    fn range_of_scalar_type(&self, id: EntityId) -> Option<RangeVal> {
        self.nested(|| {
            let ent = self.ent(id)?;
            if let AnyEntKind::Type(Type::Alias(aliased)) = ent.kind() {
                return self.range_of_scalar_type(aliased.id());
            }
            match self.decl(id)?.as_ref() {
                DeclInfo::Subtype(subtype) => match &subtype.constraint {
                    Some(constraint) => match &constraint.item {
                        SubtypeConstraint::Range(range) => self.range_of_range(range),
                        _ => None,
                    },
                    None => {
                        self.range_of_scalar_type(subtype.type_mark.item.get_suffix_reference()?)
                    }
                },
                DeclInfo::IntegerType(range) => self.range_of_range(range),
                _ => None,
            }
        })
    }

    fn range_of_discrete_range(&self, range: &DiscreteRange) -> Option<RangeVal> {
        match range {
            DiscreteRange::Range(range) | DiscreteRange::Discrete(_, Some(range)) => {
                self.range_of_range(range)
            }
            DiscreteRange::Discrete(type_mark, None) => {
                self.range_of_scalar_type(type_mark.item.get_suffix_reference()?)
            }
        }
    }

    fn range_of_range(&self, range: &Range) -> Option<RangeVal> {
        match range {
            Range::Range(constraint) => Some(RangeVal {
                left: self.eval(&constraint.left_expr.item)?,
                right: self.eval(&constraint.right_expr.item)?,
                direction: constraint.direction,
            }),
            Range::Attribute(attr) => {
                let reverse = range_attribute(attr)?;
                let range = self.nested(|| self.range_of_prefix(&attr.name.item))?;
                Some(if reverse { range.reversed() } else { range })
            }
        }
    }

    fn length_of_range(&self, range: &Range) -> Option<Poly> {
        if let Some(length) = self.range_of_range(range).and_then(|range| range.length()) {
            return Some(length);
        }
        // `x'range` where only the length of x is known
        match range {
            Range::Attribute(attr) => {
                range_attribute(attr)?;
                self.nested(|| self.length_of_prefix(&attr.name.item))
            }
            _ => None,
        }
    }

    pub(crate) fn length_of_discrete_range(&self, range: &DiscreteRange) -> Option<Poly> {
        match range {
            DiscreteRange::Range(range) | DiscreteRange::Discrete(_, Some(range)) => {
                self.length_of_range(range)
            }
            DiscreteRange::Discrete(type_mark, None) => {
                self.length_of_scalar_type(type_mark.item.get_suffix_reference()?)
            }
        }
    }

    fn length_of_scalar_type(&self, id: EntityId) -> Option<Poly> {
        self.nested(|| {
            let ent = self.ent(id)?;
            if let AnyEntKind::Type(Type::Alias(aliased)) = ent.kind() {
                return self.length_of_scalar_type(aliased.id());
            }
            match self.decl(id)?.as_ref() {
                DeclInfo::EnumType(literals) => {
                    Some(Poly::constant(i64::try_from(literals.len()).ok()?))
                }
                DeclInfo::Subtype(subtype) if subtype.constraint.is_none() => {
                    self.length_of_scalar_type(subtype.type_mark.item.get_suffix_reference()?)
                }
                _ => self.range_of_scalar_type(id)?.length(),
            }
        })
    }

    /// The length of an array subtype indication.
    pub(crate) fn length_of_subtype(&self, subtype: &SubtypeIndication) -> Option<Poly> {
        match &subtype.constraint {
            Some(constraint) => match &constraint.item {
                SubtypeConstraint::Array(ranges, _) => match ranges.as_slice() {
                    [range] => self.length_of_discrete_range(&range.item),
                    _ => None,
                },
                _ => None,
            },
            None => match &subtype.type_mark.item {
                Name::Attribute(attr) => match attr.attr.item {
                    AttributeDesignator::Type(TypeAttribute::Subtype) => {
                        self.nested(|| self.length_of_name(&attr.name.item))
                    }
                    AttributeDesignator::Type(TypeAttribute::Element) => {
                        self.nested(|| self.element_length_of_name(&attr.name.item))
                    }
                    _ => None,
                },
                type_mark => self.length_of_type(type_mark.get_suffix_reference()?),
            },
        }
    }

    /// The length of a constrained array type or subtype.
    pub fn length_of_type(&self, id: EntityId) -> Option<Poly> {
        self.nested(|| {
            let ent = self.ent(id)?;
            match ent.kind() {
                AnyEntKind::Type(Type::Alias(aliased)) => self.length_of_type(aliased.id()),
                AnyEntKind::Type(_) => match self.decl(id)?.as_ref() {
                    DeclInfo::Subtype(subtype) => self.length_of_subtype(subtype),
                    DeclInfo::ArrayType {
                        index: Some(index), ..
                    } => self.length_of_discrete_range(index),
                    _ => None,
                },
                _ => None,
            }
        })
    }

    fn element_length_of_subtype(&self, subtype: &SubtypeIndication) -> Option<Poly> {
        if let Some(constraint) = &subtype.constraint {
            match &constraint.item {
                SubtypeConstraint::Array(_, Some(element)) => {
                    return match &element.item {
                        SubtypeConstraint::Array(ranges, _) => match ranges.as_slice() {
                            [range] => self.length_of_discrete_range(&range.item),
                            _ => None,
                        },
                        _ => None,
                    };
                }
                SubtypeConstraint::Array(_, None) => {}
                _ => return None,
            }
        }
        match &subtype.type_mark.item {
            Name::Attribute(attr) => match attr.attr.item {
                AttributeDesignator::Type(TypeAttribute::Subtype) => {
                    self.nested(|| self.element_length_of_name(&attr.name.item))
                }
                _ => None,
            },
            type_mark => self.element_length_of_type(type_mark.get_suffix_reference()?),
        }
    }

    fn element_length_of_type(&self, id: EntityId) -> Option<Poly> {
        self.nested(|| {
            let ent = self.ent(id)?;
            match ent.kind() {
                AnyEntKind::Type(Type::Alias(aliased)) => self.element_length_of_type(aliased.id()),
                AnyEntKind::Type(_) => match self.decl(id)?.as_ref() {
                    DeclInfo::Subtype(subtype) => self.element_length_of_subtype(subtype),
                    DeclInfo::ArrayType { element, .. } => self.length_of_subtype(element),
                    _ => None,
                },
                _ => None,
            }
        })
    }

    /// The length of the elements of an array object.
    fn element_length_of_name(&self, name: &Name) -> Option<Poly> {
        match name {
            Name::Designator(_) | Name::Selected(..) => {
                let id = name.get_suffix_reference()?;
                if !is_object_like(self.ent(id)?) {
                    return None;
                }
                self.nested(|| match self.decl(id)?.as_ref() {
                    DeclInfo::Object { subtype, .. }
                    | DeclInfo::Interface { subtype, .. }
                    | DeclInfo::RecordElement { subtype } => {
                        self.element_length_of_subtype(subtype)
                    }
                    DeclInfo::Alias { subtype, name } => match subtype {
                        Some(subtype) => self.element_length_of_subtype(subtype),
                        None => self.element_length_of_name(name),
                    },
                    _ => None,
                })
            }
            Name::Slice(prefix, _) => self.element_length_of_name(&prefix.item),
            _ => None,
        }
    }

    pub(crate) fn length_of_object(&self, id: EntityId) -> Option<Poly> {
        self.nested(|| match self.decl(id)?.as_ref() {
            DeclInfo::Object { subtype, init } => self.length_of_subtype(subtype).or_else(|| {
                // `init` is only kept for constants
                self.length_of_cond(init.as_ref()?)
            }),
            DeclInfo::Interface { subtype, .. } | DeclInfo::RecordElement { subtype } => {
                self.length_of_subtype(subtype)
            }
            DeclInfo::Alias { subtype, name } => match subtype {
                Some(subtype) => self.length_of_subtype(subtype),
                None => self.length_of_name(name),
            },
            _ => None,
        })
    }

    pub fn length_of_name(&self, name: &Name) -> Option<Poly> {
        match name {
            Name::Designator(_) | Name::Selected(..) => {
                let ent = self.ent(name.get_suffix_reference()?)?;
                if is_object_like(ent) {
                    return self.length_of_object(ent.id());
                }
                // A function called without parentheses
                let function = OverloadedEnt::from_any(ent)?;
                if function.is_function() && function.signature().can_be_called_without_actuals() {
                    self.length_of_type(function.return_type()?.id())
                } else {
                    None
                }
            }
            Name::Slice(prefix, range) => {
                prefix.item.get_suffix_reference_disregard_index()?;
                self.length_of_discrete_range(range)
            }
            Name::CallOrIndexed(call) => {
                let ent = self.ent_of_name(&call.name.item)?;
                match ent.kind() {
                    AnyEntKind::Type(_) => {
                        // Type conversion
                        let [actual] = call.parameters.items.as_slice() else {
                            return None;
                        };
                        if actual.formal.is_some() {
                            return None;
                        }
                        let ActualPart::Expression(expr) = &actual.actual.item else {
                            return None;
                        };
                        self.length_of_type(ent.id())
                            .or_else(|| self.length_of_cond(expr))
                    }
                    AnyEntKind::Overloaded(_) => self.length_of_call(ent, call),
                    _ if is_object_like(ent) => {
                        let [actual] = call.parameters.items.as_slice() else {
                            return None;
                        };
                        let ActualPart::Expression(ConditionalExpression::Simple(expr)) =
                            &actual.actual.item
                        else {
                            return None;
                        };
                        if actual.formal.is_some() {
                            return None;
                        }
                        match expr {
                            // Slice with a discrete subtype or a range attribute
                            Expression::Name(index) => match index.as_ref() {
                                Name::Attribute(attr) if range_attribute(attr).is_some() => {
                                    self.length_of_prefix(&attr.name.item)
                                }
                                Name::Attribute(attr)
                                    if matches!(attr.attr.item, AttributeDesignator::Range(_)) =>
                                {
                                    None
                                }
                                index => {
                                    match index.get_suffix_reference().and_then(|id| self.ent(id)) {
                                        Some(index_ent) if self.is_type(index_ent) => {
                                            self.length_of_scalar_type(index_ent.id())
                                        }
                                        _ => self.element_length_of_name(&call.name.item),
                                    }
                                }
                            },
                            _ => self.element_length_of_name(&call.name.item),
                        }
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn origin(&self, ent: EntRef<'_>) -> Origin {
        if ent.is_implicit() {
            return Origin::Predefined;
        }
        let mut parent = ent.parent;
        while let Some(ent) = parent {
            if let AnyEntKind::Design(design) = ent.kind() {
                if !matches!(design, Design::Package(..) | Design::PackageBody(..)) {
                    return Origin::Other;
                }
                let is_ieee = ent
                    .library_name()
                    .is_some_and(|lib| lib.name_utf8().eq_ignore_ascii_case("ieee"));
                if !is_ieee {
                    return Origin::Other;
                }
                let name = ent.designator().to_string().to_ascii_lowercase();
                return match name.as_str() {
                    "std_logic_1164" => Origin::StdLogic1164,
                    "numeric_std" | "numeric_bit" => Origin::NumericStd,
                    _ => Origin::Other,
                };
            }
            parent = ent.parent;
        }
        Origin::Other
    }

    /// The actual associated with formal number `idx` of a call, if it is an expression.
    fn actual_of<'b>(
        &self,
        call: &'b CallOrIndexed,
        function: &OverloadedEnt<'_>,
        idx: usize,
    ) -> Option<&'b ConditionalExpression> {
        let formal = function.formals().nth(idx)?;
        let named = call.parameters.items.iter().find(|item| {
            item.formal.as_ref().is_some_and(|name| match &name.item {
                Name::Designator(designator) => {
                    designator.reference.get() == Some(formal.id())
                        || designator.item == *formal.designator()
                }
                _ => false,
            })
        });
        let item = match named {
            Some(item) => item,
            None => {
                let item = call.parameters.items.get(idx)?;
                if call.parameters.items[..=idx]
                    .iter()
                    .any(|item| item.formal.is_some())
                {
                    return None;
                }
                item
            }
        };
        match &item.actual.item {
            ActualPart::Expression(expr) => Some(expr),
            _ => None,
        }
    }

    /// The symbols in the interface subtypes of `ents` that are not in `own`.
    fn outer_symbols(&self, ents: &[EntRef<'_>], own: &FnvHashSet<usize>) -> Vec<usize> {
        let mut symbols = Vec::new();
        for ent in ents.iter() {
            let Some(decl) = self.decl(ent.id()) else {
                continue;
            };
            let DeclInfo::Interface { subtype, .. } = decl.as_ref() else {
                continue;
            };
            let Some(length) = self.length_of_subtype(subtype) else {
                continue;
            };
            symbols.extend(length.symbols().filter(|symbol| !own.contains(symbol)));
        }
        symbols
    }

    fn formal_is_array(&self, function: &OverloadedEnt<'_>, idx: usize) -> Option<bool> {
        Some(self.is_array_type(function.formals().nth(idx)?.type_mark()))
    }

    /// True if formal `idx` has the same base type as the return value.
    fn formal_is_result(&self, function: &OverloadedEnt<'_>, idx: usize) -> Option<bool> {
        let return_type = function.return_type()?;
        Some(function.formals().nth(idx)?.base_type() == return_type.base_type())
    }

    fn length_of_call(&self, ent: EntRef<'_>, call: &CallOrIndexed) -> Option<Poly> {
        let function = OverloadedEnt::from_any(ent)?;
        if !function.is_function()
            || !matches!(
                function.kind(),
                Overloaded::SubprogramDecl(_)
                    | Overloaded::Subprogram(_)
                    | Overloaded::InterfaceSubprogram(_)
                    | Overloaded::Alias(_)
            )
        {
            return None;
        }
        // Without required formals, `f(x)` might index the result
        if function.formals().len() == 0 || function.signature().can_be_called_without_actuals() {
            return None;
        }
        let return_type = function.return_type()?;
        if !self.is_array_type(return_type) {
            return None;
        }
        let actual_length = |idx: usize| -> Option<Poly> {
            self.length_of_cond(self.actual_of(call, &function, idx)?)
        };
        let name = match function.designator() {
            Designator::Identifier(name) => name.name_utf8().to_ascii_lowercase(),
            _ => String::new(),
        };
        match (self.origin(ent), name.as_str()) {
            (Origin::NumericStd, "resize" | "to_unsigned" | "to_signed") => {
                let size = self.actual_of(call, &function, 1)?;
                let formal = function.formals().nth(1)?;
                let length = if formal.base().is_any_integer() {
                    self.eval_cond(size)?
                } else {
                    self.length_of_cond(size)?
                };
                match length.as_constant() {
                    Some(value) if value < 0 => None,
                    _ => Some(length),
                }
            }
            (
                Origin::NumericStd,
                "shift_left" | "shift_right" | "rotate_left" | "rotate_right" | "to_01",
            ) => {
                if self.formal_is_result(&function, 0)? {
                    actual_length(0)
                } else {
                    None
                }
            }
            (
                Origin::StdLogic1164,
                "to_bitvector" | "to_bv" | "to_stdulogicvector" | "to_sulv" | "to_stdlogicvector"
                | "to_slv" | "to_x01" | "to_x01z" | "to_ux01",
            ) => {
                if self.formal_is_array(&function, 0)? {
                    actual_length(0)
                } else {
                    None
                }
            }
            (Origin::NumericStd | Origin::StdLogic1164 | Origin::Predefined, _) => None,
            (Origin::Other, _) => self.length_of_type(return_type.id()),
        }
    }

    fn length_of_binary(
        &self,
        op: &WithRef<Operator>,
        lhs: &Expression,
        rhs: &Expression,
    ) -> Option<Poly> {
        let ent = self.ent(op.reference.get()?)?;
        let function = OverloadedEnt::from_any(ent)?;
        let return_type = function.return_type()?;
        if !self.is_array_type(return_type) || function.formals().len() != 2 {
            return None;
        }
        let origin = self.origin(ent);
        if origin == Origin::Other {
            return self.length_of_type(return_type.id());
        }
        let l_array = self.formal_is_result(&function, 0)?;
        let r_array = self.formal_is_result(&function, 1)?;
        let one = Poly::constant(1);
        match op.item {
            Operator::Concat if origin == Origin::Predefined => {
                let l = if l_array {
                    self.length_of(lhs)?
                } else {
                    one.clone()
                };
                let r = if r_array { self.length_of(rhs)? } else { one };
                l.add(&r)
            }
            Operator::And
            | Operator::Or
            | Operator::Nand
            | Operator::Nor
            | Operator::Xor
            | Operator::Xnor => match (l_array, r_array) {
                (true, true) => same_length(self.length_of(lhs), self.length_of(rhs)),
                (true, false) => self.length_of(lhs),
                (false, true) => self.length_of(rhs),
                (false, false) => None,
            },
            Operator::SLL
            | Operator::SRL
            | Operator::SLA
            | Operator::SRA
            | Operator::ROL
            | Operator::ROR
                if l_array =>
            {
                self.length_of(lhs)
            }
            Operator::Plus | Operator::Minus if origin == Origin::NumericStd => {
                match (l_array, r_array) {
                    (true, true) => {
                        let l = self.length_of(lhs)?;
                        let r = self.length_of(rhs)?;
                        if l == r {
                            Some(l)
                        } else {
                            l.max(&r)
                        }
                    }
                    (true, false) => self.length_of(lhs),
                    (false, true) => self.length_of(rhs),
                    (false, false) => None,
                }
            }
            Operator::Times if origin == Origin::NumericStd => match (l_array, r_array) {
                (true, true) => self.length_of(lhs)?.add(&self.length_of(rhs)?),
                (true, false) => self.length_of(lhs)?.mul(&Poly::constant(2)),
                (false, true) => self.length_of(rhs)?.mul(&Poly::constant(2)),
                (false, false) => None,
            },
            _ => None,
        }
    }

    fn length_of_unary(&self, op: &WithRef<Operator>, operand: &Expression) -> Option<Poly> {
        let ent = self.ent(op.reference.get()?)?;
        let function = OverloadedEnt::from_any(ent)?;
        let return_type = function.return_type()?;
        if !self.is_array_type(return_type) || function.formals().len() != 1 {
            return None;
        }
        match self.origin(ent) {
            Origin::Other => self.length_of_type(return_type.id()),
            _ => match op.item {
                Operator::Not | Operator::Minus | Operator::Plus | Operator::Abs
                    if self.formal_is_result(&function, 0)? =>
                {
                    self.length_of(operand)
                }
                _ => None,
            },
        }
    }

    /// True if the expression certainly denotes a single scalar value.
    fn is_scalar(&self, expr: &Expression) -> bool {
        match expr {
            Expression::Literal(Literal::Character(_)) => true,
            Expression::Name(name) => match name.as_ref() {
                Name::Designator(_) | Name::Selected(..) => {
                    let Some(ent) = name.get_suffix_reference().and_then(|id| self.ent(id)) else {
                        return false;
                    };
                    match ent.kind() {
                        AnyEntKind::Object(object) => matches!(
                            object.subtype.base().kind(),
                            Type::Enum(_) | Type::Integer | Type::Real | Type::Physical
                        ),
                        AnyEntKind::Overloaded(Overloaded::EnumLiteral(_)) => true,
                        _ => false,
                    }
                }
                _ => false,
            },
            _ => false,
        }
    }

    pub fn length_of_cond(&self, expr: &ConditionalExpression) -> Option<Poly> {
        match expr {
            ConditionalExpression::Simple(expr) => self.length_of(expr),
            ConditionalExpression::Conditional(conditionals) => {
                let (else_item, _) = conditionals.else_item.as_ref()?;
                let mut length = self.length_of(&else_item.item)?;
                for conditional in conditionals.conditionals.iter() {
                    length = same_length(Some(length), self.length_of(&conditional.item.item))?;
                }
                Some(length)
            }
        }
    }

    /// The length of a one-dimensional array value.
    pub fn length_of(&self, expr: &Expression) -> Option<Poly> {
        match expr {
            Expression::Name(name) => self.nested(|| self.length_of_name(name)),
            Expression::Literal(Literal::String(value)) => {
                Some(Poly::constant(i64::try_from(value.len()).ok()?))
            }
            Expression::Literal(Literal::BitString(bit_string)) => {
                let value = bit_string_to_string(bit_string).ok()?;
                Some(Poly::constant(i64::try_from(value.len()).ok()?))
            }
            Expression::Binary(op, lhs, rhs) => {
                self.nested(|| self.length_of_binary(&op.item, &lhs.item, &rhs.item))
            }
            Expression::Unary(op, operand) => {
                self.nested(|| self.length_of_unary(&op.item, &operand.item))
            }
            Expression::Parenthesized(expr) => self.length_of_cond(&expr.item),
            Expression::Qualified(qualified) => {
                let type_mark = self.ent_of_name(&qualified.type_mark.item)?;
                self.length_of_type(type_mark.id())
                    .or_else(|| self.length_of(&qualified.expr.item))
            }
            Expression::Aggregate(assocs) => {
                // Positional aggregates of scalars only
                let mut count: i64 = 0;
                for assoc in assocs.iter() {
                    match &assoc.item {
                        ElementAssociation::Positional(expr) if self.is_scalar(&expr.item) => {
                            count += 1
                        }
                        _ => return None,
                    }
                }
                if count < 2 {
                    return None;
                }
                Some(Poly::constant(count))
            }
            _ => None,
        }
    }
}

fn is_object_like(ent: EntRef<'_>) -> bool {
    matches!(
        ent.kind(),
        AnyEntKind::Object(_)
            | AnyEntKind::ObjectAlias { .. }
            | AnyEntKind::DeferredConstant(_)
            | AnyEntKind::ElementDeclaration(_)
    )
}

/// Returns `Some(reversed)` for `'range`/`'reverse_range` of the first dimension.
fn range_attribute(attr: &AttributeName) -> Option<bool> {
    if attr.signature.is_some() {
        return None;
    }
    if let Some(expr) = &attr.expr {
        match &expr.item {
            Expression::Literal(Literal::AbstractLiteral(AbstractLiteral::Integer(1))) => {}
            _ => return None,
        }
    }
    match attr.attr.item {
        AttributeDesignator::Range(RangeAttribute::Range) => Some(false),
        AttributeDesignator::Range(RangeAttribute::ReverseRange) => Some(true),
        _ => None,
    }
}

/// The common length of two values that must have the same length.
fn same_length(l: Option<Poly>, r: Option<Poly>) -> Option<Poly> {
    match (l, r) {
        (Some(l), Some(r)) => (l == r).then_some(l),
        (Some(length), None) | (None, Some(length)) => Some(length),
        (None, None) => None,
    }
}

/// Linter for length mismatches. Diagnostics and declaration copies are cached per unit.
#[derive(Default)]
pub(crate) struct LengthMismatchLinter {
    diagnostics: FnvHashMap<(Symbol, UnitKey), Vec<Diagnostic>>,
    decls: DeclCache,
}

impl LengthMismatchLinter {
    pub fn lint(
        &mut self,
        root: &DesignRoot,
        config: &Config,
        analyzed_units: &[UnitId],
        diagnostics: &mut dyn DiagnosticHandler,
    ) {
        // A unit is re-analyzed whenever a unit it depends on changes, so the
        // diagnostics of other units remain valid.
        for unit in analyzed_units {
            self.diagnostics
                .remove(&(unit.library_name().clone(), unit.key().clone()));
        }
        self.diagnostics.retain(|(library_name, unit_key), _| {
            root.get_lib(library_name)
                .is_some_and(|library| library.get_unit(unit_key).is_some())
        });
        self.decls.invalidate(root, analyzed_units);

        let model = Model::new(root, &mut self.decls);
        for unit in analyzed_units {
            let Some(library) = root.get_lib(unit.library_name()) else {
                continue;
            };
            // Diagnostics of third-party libraries are never shown. A config change
            // creates a new design root, which re-analyzes and thus re-lints every unit.
            let library_name = library.name().name_utf8();
            if config
                .get_library(&library_name)
                .is_some_and(|library| library.is_third_party)
            {
                continue;
            }
            if let Entry::Vacant(entry) = self
                .diagnostics
                .entry((unit.library_name().clone(), unit.key().clone()))
            {
                if let Some(unit) = library.get_unit(&entry.key().1) {
                    entry.insert(lint_unit(&model, library.name(), unit));
                }
            }
        }

        for ((library_name, _), unit_diagnostics) in self.diagnostics.iter() {
            if let Some(library_config) = config.get_library(&library_name.name_utf8()) {
                if !library_config.is_third_party {
                    diagnostics.append(unit_diagnostics.iter().cloned());
                }
            }
        }
    }
}

fn lint_unit(model: &Model<'_>, library_name: &Symbol, unit: &LockedUnit) -> Vec<Diagnostic> {
    let Some(guard) = unit.unit.get() else {
        return Vec::new();
    };
    model.seed(library_name, unit.key(), &*guard, &unit.tokens);
    let mut checker = Checker {
        model,
        diagnostics: Vec::new(),
        checked_operators: FnvHashSet::default(),
        checked_names: FnvHashSet::default(),
        dead: Vec::new(),
    };
    let _ = guard.search(&unit.tokens, &mut checker);
    let Checker {
        mut diagnostics,
        dead,
        ..
    } = checker;
    diagnostics.retain(|diagnostic| !dead.iter().any(|span| contains(span, &diagnostic.pos)));
    diagnostics
}

fn contains(outer: &SrcPos, inner: &SrcPos) -> bool {
    outer.source == inner.source && outer.start() <= inner.start() && inner.end() <= outer.end()
}

/// What is being checked, for the diagnostic message.
#[derive(Clone, Copy)]
enum Site {
    Assignment,
    InitialValue,
    Return,
}

impl Site {
    fn nouns(self) -> (&'static str, &'static str) {
        match self {
            Site::Assignment => ("target", "expression"),
            Site::InitialValue => ("object", "initial value"),
            Site::Return => ("return type", "return value"),
        }
    }
}

struct Checker<'m, 'a> {
    model: &'m Model<'a>,
    diagnostics: Vec<Diagnostic>,
    /// Addresses of the operators already checked, so that each is reported at most once.
    checked_operators: FnvHashSet<usize>,
    /// Addresses of the indexed and sliced names already checked.
    checked_names: FnvHashSet<usize>,
    /// Code that is not or maybe not elaborated or executed; diagnostics inside are dropped.
    dead: Vec<SrcPos>,
}

impl Checker<'_, '_> {
    fn check(
        &mut self,
        ctx: &dyn TokenAccess,
        site: Site,
        target: &Poly,
        expr: &Expression,
        span: TokenSpan,
        related: Option<&(SrcPos, String)>,
    ) {
        let Some(length) = self.model.length_of(expr) else {
            return;
        };
        let Some(difference) = target.sub(&length) else {
            return;
        };
        if difference
            .as_constant()
            .is_none_or(|difference| difference == 0)
        {
            return;
        }
        let (target_noun, value_noun) = site.nouns();
        let elements = if target.as_constant() == Some(1) {
            "element"
        } else {
            "elements"
        };
        let mut diagnostic = Diagnostic::new(
            span.pos(ctx),
            format!(
                "Length mismatch: {target_noun} has {} {elements}, {value_noun} has {}",
                self.model.format_poly(target),
                self.model.format_poly(&length),
            ),
            ErrorCode::LengthMismatch,
        );
        if let Some((pos, message)) = related {
            diagnostic.add_related(pos, message.clone());
        }
        self.diagnostics.push(diagnostic);
    }

    fn check_cond(
        &mut self,
        ctx: &dyn TokenAccess,
        site: Site,
        target: &Poly,
        expr: &WithTokenSpan<ConditionalExpression>,
        related: Option<&(SrcPos, String)>,
    ) {
        match &expr.item {
            ConditionalExpression::Simple(simple) => {
                self.check(ctx, site, target, simple, expr.span, related)
            }
            ConditionalExpression::Conditional(conditionals) => {
                for conditional in conditionals.conditionals.iter() {
                    let item = &conditional.item;
                    self.check(ctx, site, target, &item.item, item.span, related);
                }
                if let Some((else_item, _)) = &conditionals.else_item {
                    self.check(ctx, site, target, &else_item.item, else_item.span, related);
                }
            }
        }
    }

    /// The length of an assignment target and the declaration that defines it.
    fn target_length(&self, target: &Target) -> Option<(Poly, Option<(SrcPos, String)>)> {
        let Target::Name(name) = target else {
            return None;
        };
        let length = self.model.length_of_name(name)?;
        let related = match name {
            Name::Designator(_) | Name::Selected(..) => name
                .get_suffix_reference()
                .and_then(|id| self.model.ent(id))
                .and_then(|ent| {
                    Some((
                        ent.decl_pos()?.clone(),
                        format!("'{}' declared here", ent.designator()),
                    ))
                }),
            _ => None,
        };
        Some((length, related))
    }

    fn check_waveform(
        &mut self,
        ctx: &dyn TokenAccess,
        target: &(Poly, Option<(SrcPos, String)>),
        waveform: &Waveform,
    ) {
        if let Waveform::Elements(elements) = waveform {
            for element in elements.iter() {
                self.check(
                    ctx,
                    Site::Assignment,
                    &target.0,
                    &element.value.item,
                    element.value.span,
                    target.1.as_ref(),
                );
            }
        }
    }

    fn check_signal_assignment(&mut self, ctx: &dyn TokenAccess, assignment: &SignalAssignment) {
        let Some(target) = self.target_length(&assignment.target.item) else {
            return;
        };
        match &assignment.rhs {
            AssignmentRightHand::Simple(waveform) => self.check_waveform(ctx, &target, waveform),
            AssignmentRightHand::Conditional(conditionals) => {
                for conditional in conditionals.conditionals.iter() {
                    self.check_waveform(ctx, &target, &conditional.item);
                }
                if let Some((else_item, _)) = &conditionals.else_item {
                    self.check_waveform(ctx, &target, else_item);
                }
            }
            AssignmentRightHand::Selected(selection) => {
                for alternative in selection.alternatives.iter() {
                    self.check_waveform(ctx, &target, &alternative.item);
                }
            }
        }
    }

    fn check_expression_assignment(
        &mut self,
        ctx: &dyn TokenAccess,
        target: &Target,
        rhs: &AssignmentRightHand<WithTokenSpan<Expression>>,
    ) {
        let Some((length, related)) = self.target_length(target) else {
            return;
        };
        let related = related.as_ref();
        match rhs {
            AssignmentRightHand::Simple(expr) => self.check(
                ctx,
                Site::Assignment,
                &length,
                &expr.item,
                expr.span,
                related,
            ),
            AssignmentRightHand::Conditional(conditionals) => {
                for conditional in conditionals.conditionals.iter() {
                    let expr = &conditional.item;
                    self.check(
                        ctx,
                        Site::Assignment,
                        &length,
                        &expr.item,
                        expr.span,
                        related,
                    );
                }
                if let Some((expr, _)) = &conditionals.else_item {
                    self.check(
                        ctx,
                        Site::Assignment,
                        &length,
                        &expr.item,
                        expr.span,
                        related,
                    );
                }
            }
            AssignmentRightHand::Selected(selection) => {
                for alternative in selection.alternatives.iter() {
                    let expr = &alternative.item;
                    self.check(
                        ctx,
                        Site::Assignment,
                        &length,
                        &expr.item,
                        expr.span,
                        related,
                    );
                }
            }
        }
    }

    fn check_initial_value(
        &mut self,
        ctx: &dyn TokenAccess,
        subtype: &SubtypeIndication,
        expr: &WithTokenSpan<ConditionalExpression>,
    ) {
        if let Some(length) = self.model.length_of_subtype(subtype) {
            self.check_cond(ctx, Site::InitialValue, &length, expr, None);
        }
    }

    fn check_returns(
        &mut self,
        ctx: &dyn TokenAccess,
        target: &(Poly, Option<(SrcPos, String)>),
        statements: &[LabeledSequentialStatement],
    ) {
        for statement in statements.iter() {
            match &statement.statement.item {
                SequentialStatement::Return(stmt) => {
                    if let Some(expr) = &stmt.expression {
                        let related = target.1.as_ref();
                        self.check(ctx, Site::Return, &target.0, &expr.item, expr.span, related);
                    }
                }
                SequentialStatement::If(stmt) => {
                    for conditional in stmt.conds.conditionals.iter() {
                        self.check_returns(ctx, target, &conditional.item);
                    }
                    if let Some((else_item, _)) = &stmt.conds.else_item {
                        self.check_returns(ctx, target, else_item);
                    }
                }
                SequentialStatement::Case(stmt) => {
                    for alternative in stmt.alternatives.iter() {
                        self.check_returns(ctx, target, &alternative.item);
                    }
                }
                SequentialStatement::Loop(stmt) => {
                    self.check_returns(ctx, target, &stmt.statements);
                }
                _ => {}
            }
        }
    }
}

/// How a guard selects the code it controls.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Guard {
    True,
    False,
    /// Static, so that it may be false in every instance, but not evaluated
    Undecided,
    /// Depends on generics, signals, variables, ports, parameters or loop indexes
    Dynamic,
}

/// Code that is not elaborated or executed. A mismatch there is not reported, and neither
/// is one in code whose guard is static but could not be evaluated.
impl Checker<'_, '_> {
    fn guard(&self, condition: &Expression) -> Guard {
        match self.model.eval_bool(condition) {
            Some(true) => Guard::True,
            Some(false) => Guard::False,
            None if self.model.is_static(condition) => Guard::Undecided,
            None => Guard::Dynamic,
        }
    }

    /// For each branch of an if chain, and the else branch last, whether it is live.
    fn chain_liveness<'e>(&self, conditions: impl Iterator<Item = &'e Expression>) -> Vec<bool> {
        let mut live = Vec::new();
        // A previous branch is or may be taken in every instance
        let mut shadowed = false;
        for condition in conditions {
            let guard = self.guard(condition);
            live.push(!shadowed && matches!(guard, Guard::True | Guard::Dynamic));
            shadowed |= matches!(guard, Guard::True | Guard::Undecided);
        }
        live.push(!shadowed);
        live
    }

    /// For each alternative of a case or selection, whether it is live.
    fn case_liveness<T>(
        &self,
        selector: &Expression,
        alternatives: &[Alternative<T>],
    ) -> Vec<bool> {
        if !self.model.is_static(selector) {
            return vec![true; alternatives.len()];
        }
        let value = self
            .model
            .eval(selector)
            .and_then(|value| value.as_constant());
        let mut matched = false;
        let mut undecided = false;
        let mut live = Vec::new();
        for alternative in alternatives.iter() {
            let selected = value.and_then(|value| {
                let mut result = Some(false);
                for choice in alternative.choices.iter() {
                    let choice_matches = match &choice.item {
                        Choice::Expression(expr) => self
                            .model
                            .eval(expr)
                            .and_then(|choice| choice.as_constant())
                            .map(|choice| choice == value),
                        Choice::DiscreteRange(range) => {
                            self.model.range_of_discrete_range(range).and_then(|range| {
                                let (low, high) = match range.direction {
                                    Direction::Ascending => (range.left, range.right),
                                    Direction::Descending => (range.right, range.left),
                                };
                                let (low, high) = (low.as_constant()?, high.as_constant()?);
                                Some(low <= value && value <= high)
                            })
                        }
                        Choice::Others => (!undecided).then_some(!matched),
                    };
                    result = match (result, choice_matches) {
                        (_, Some(true)) | (Some(true), _) => Some(true),
                        (Some(false), Some(false)) => Some(false),
                        _ => None,
                    };
                }
                result
            });
            live.push(selected == Some(true) && !matched);
            match selected {
                Some(true) => matched = true,
                Some(false) => {}
                None => undecided = true,
            }
        }
        // An undecided alternative may be the one that is selected
        if undecided {
            return vec![false; alternatives.len()];
        }
        live
    }

    fn mark_conditionals<T>(
        &mut self,
        ctx: &dyn TokenAccess,
        conditionals: &Conditionals<T>,
        mut mark: impl FnMut(&mut Self, &dyn TokenAccess, &T),
    ) {
        let live = self.chain_liveness(
            conditionals
                .conditionals
                .iter()
                .map(|conditional| &conditional.condition.item),
        );
        for (conditional, live) in conditionals.conditionals.iter().zip(live.iter()) {
            if !live {
                mark(self, ctx, &conditional.item);
            }
        }
        if let (Some((else_item, _)), Some(false)) = (&conditionals.else_item, live.last()) {
            mark(self, ctx, else_item);
        }
    }

    /// Only the items are marked: the choices must be legal in every alternative.
    fn mark_alternatives<T>(
        &mut self,
        ctx: &dyn TokenAccess,
        selector: &Expression,
        alternatives: &[Alternative<T>],
        mut mark: impl FnMut(&mut Self, &dyn TokenAccess, &T),
    ) {
        let live = self.case_liveness(selector, alternatives);
        for (alternative, live) in alternatives.iter().zip(live) {
            if !live {
                mark(self, ctx, &alternative.item);
            }
        }
    }

    /// The right operand of `and`, `or`, `nand` and `nor` on booleans is not evaluated
    /// when the left operand decides the result.
    fn mark_short_circuit(
        &mut self,
        ctx: &dyn TokenAccess,
        op: &WithToken<WithRef<Operator>>,
        lhs: &Expression,
        rhs: &WithTokenSpan<Expression>,
    ) {
        let skipped_when = match op.item.item {
            Operator::And | Operator::Nand => false,
            Operator::Or | Operator::Nor => true,
            _ => return,
        };
        if self.model.is_boolean_operator(op.item.reference.get())
            && self.model.eval_bool(lhs) == Some(skipped_when)
        {
            self.dead.push(rhs.span.pos(ctx));
        }
    }

    fn is_null_range(&self, range: &DiscreteRange) -> bool {
        self.model
            .length_of_discrete_range(range)
            .and_then(|length| length.as_constant())
            == Some(0)
    }

    fn mark_statements(
        &mut self,
        ctx: &dyn TokenAccess,
        statements: &[LabeledSequentialStatement],
    ) {
        for statement in statements.iter() {
            self.dead.push(statement.statement.span.pos(ctx));
        }
    }

    fn mark_generate_body(&mut self, ctx: &dyn TokenAccess, body: &GenerateBody) {
        if let Some((decls, _)) = &body.decl {
            for decl in decls.iter() {
                self.dead.push(decl.span.pos(ctx));
            }
        }
        for statement in body.statements.iter() {
            self.dead.push(statement.statement.span.pos(ctx));
        }
    }

    fn mark_waveform(&mut self, ctx: &dyn TokenAccess, waveform: &Waveform) {
        if let Waveform::Elements(elements) = waveform {
            for element in elements.iter() {
                self.dead.push(element.value.span.pos(ctx));
                if let Some(after) = &element.after {
                    self.dead.push(after.span.pos(ctx));
                }
            }
        }
    }

    fn mark_expression(&mut self, ctx: &dyn TokenAccess, expr: &WithTokenSpan<Expression>) {
        self.dead.push(expr.span.pos(ctx));
    }
}

/// The operator checks, see [Checker::check_operator].
enum OperatorCheck {
    /// Both operands must have the same length
    SameLength,
    /// The comparison has a constant result if the lengths differ
    Equality { always: &'static str },
}

/// Walk all expressions of a declaration or statement. Nested statements and
/// declarations are delivered separately by the [Searcher], so they are not entered here.
impl Checker<'_, '_> {
    fn walk_item(&mut self, ctx: &dyn TokenAccess, decl: &FoundDeclaration<'_>) {
        match &decl.ast {
            DeclarationItem::Object(object) if is_first(decl.reference, &object.idents) => {
                self.walk_subtype(ctx, &object.subtype_indication);
                if let Some(expr) = &object.expression {
                    self.walk_cond(ctx, &expr.item);
                }
            }
            DeclarationItem::InterfaceObject(object)
                if is_first(decl.reference, &object.idents) =>
            {
                if let ModeIndication::Simple(simple) = &object.mode {
                    if let InterfaceTypeIndication::Subtype(subtype) = &simple.type_indication {
                        self.walk_subtype(ctx, subtype);
                    }
                    if let Some(expr) = &simple.expression {
                        self.walk_cond(ctx, &expr.item);
                    }
                }
            }
            DeclarationItem::File(file) if is_first(decl.reference, &file.idents) => {
                self.walk_subtype(ctx, &file.subtype_indication);
                if let Some((_, expr)) = &file.open_info {
                    self.walk_expr(ctx, &expr.item);
                }
                if let Some((_, expr)) = &file.file_name {
                    self.walk_expr(ctx, &expr.item);
                }
            }
            DeclarationItem::ElementDeclaration(elem) => self.walk_subtype(ctx, &elem.subtype),
            DeclarationItem::Alias(alias) => {
                if let Some(subtype) = &alias.subtype_indication {
                    self.walk_subtype(ctx, subtype);
                }
                self.walk_name(ctx, &alias.name.item);
            }
            DeclarationItem::Type(type_decl) => match &type_decl.def {
                TypeDefinition::Array(indexes, _, element) => {
                    for index in indexes.iter() {
                        if let crate::ast::ArrayIndex::Discrete(range) = index {
                            self.walk_discrete_range(ctx, &range.item);
                        }
                    }
                    self.walk_subtype(ctx, element);
                }
                TypeDefinition::Numeric(range) => self.walk_range(ctx, range),
                TypeDefinition::Subtype(subtype) | TypeDefinition::Access(subtype) => {
                    self.walk_subtype(ctx, subtype)
                }
                _ => {}
            },
            DeclarationItem::PackageInstance(instance) => {
                self.check_package_instance(ctx, instance);
                self.walk_map(ctx, instance.generic_map.as_ref())
            }
            DeclarationItem::SequentialStatement(statement) => {
                self.walk_sequential(ctx, &statement.statement.item)
            }
            DeclarationItem::ConcurrentStatement(statement) => {
                self.walk_concurrent(ctx, &statement.statement.item)
            }
            _ => {}
        }
    }

    fn walk_sequential(&mut self, ctx: &dyn TokenAccess, statement: &SequentialStatement) {
        match statement {
            SequentialStatement::Wait(stmt) => {
                for name in stmt.sensitivity_clause.iter().flatten() {
                    self.walk_name(ctx, &name.item);
                }
                self.walk_opt_expr(ctx, stmt.condition_clause.as_ref());
                self.walk_opt_expr(ctx, stmt.timeout_clause.as_ref());
            }
            SequentialStatement::Assert(stmt) => self.walk_assert(ctx, stmt),
            SequentialStatement::Report(stmt) => {
                self.walk_expr(ctx, &stmt.report.item);
                self.walk_opt_expr(ctx, stmt.severity.as_ref());
            }
            SequentialStatement::VariableAssignment(stmt) => {
                self.walk_target(ctx, &stmt.target.item);
                self.walk_expression_rhs(ctx, &stmt.rhs);
            }
            SequentialStatement::SignalAssignment(stmt) => self.walk_signal_assignment(ctx, stmt),
            SequentialStatement::SignalForceAssignment(stmt) => {
                self.walk_target(ctx, &stmt.target.item);
                self.walk_expression_rhs(ctx, &stmt.rhs);
            }
            SequentialStatement::SignalReleaseAssignment(stmt) => {
                self.walk_target(ctx, &stmt.target.item)
            }
            SequentialStatement::ProcedureCall(call) => self.walk_call(ctx, &call.item),
            SequentialStatement::If(stmt) => {
                for conditional in stmt.conds.conditionals.iter() {
                    self.walk_expr(ctx, &conditional.condition.item);
                }
                self.mark_conditionals(ctx, &stmt.conds, |checker, ctx, statements| {
                    checker.mark_statements(ctx, statements)
                });
            }
            SequentialStatement::Case(stmt) => {
                self.walk_expr(ctx, &stmt.expression.item);
                for alternative in stmt.alternatives.iter() {
                    self.walk_choices(ctx, &alternative.choices);
                }
                self.mark_alternatives(
                    ctx,
                    &stmt.expression.item,
                    &stmt.alternatives,
                    |checker, ctx, statements| checker.mark_statements(ctx, statements),
                );
                self.check_case_choices(ctx, &stmt.expression.item, &stmt.alternatives);
            }
            SequentialStatement::Loop(stmt) => match &stmt.iteration_scheme {
                Some(IterationScheme::While(expr)) => {
                    self.walk_expr(ctx, &expr.item);
                    if self.model.eval_bool(&expr.item) == Some(false) {
                        self.mark_statements(ctx, &stmt.statements);
                    }
                }
                Some(IterationScheme::For(_, range)) => {
                    self.walk_discrete_range(ctx, range);
                    if self.is_null_range(range) {
                        self.mark_statements(ctx, &stmt.statements);
                    }
                }
                None => {}
            },
            SequentialStatement::Next(stmt) => self.walk_opt_expr(ctx, stmt.condition.as_ref()),
            SequentialStatement::Exit(stmt) => self.walk_opt_expr(ctx, stmt.condition.as_ref()),
            SequentialStatement::Return(stmt) => self.walk_opt_expr(ctx, stmt.expression.as_ref()),
            _ => {}
        }
    }

    fn walk_concurrent(&mut self, ctx: &dyn TokenAccess, statement: &ConcurrentStatement) {
        match statement {
            ConcurrentStatement::ProcedureCall(call) => self.walk_call(ctx, &call.call.item),
            ConcurrentStatement::Block(block) => {
                self.check_block(ctx, &block.header);
                self.walk_opt_expr(ctx, block.guard_condition.as_ref());
                self.walk_map(ctx, block.header.generic_map.as_ref());
                self.walk_port_map(ctx, block.header.port_map.as_ref());
            }
            ConcurrentStatement::Process(process) => {
                if let Some(list) = &process.sensitivity_list {
                    if let crate::ast::SensitivityList::Names(names) = &list.item {
                        for name in names.iter() {
                            self.walk_name(ctx, &name.item);
                        }
                    }
                }
            }
            ConcurrentStatement::Assert(stmt) => self.walk_assert(ctx, &stmt.statement),
            ConcurrentStatement::Assignment(stmt) => {
                self.walk_signal_assignment(ctx, &stmt.assignment)
            }
            ConcurrentStatement::Instance(instance) => {
                self.check_instance(ctx, instance);
                self.walk_map(ctx, instance.generic_map.as_ref());
                self.walk_port_map(ctx, instance.port_map.as_ref());
            }
            ConcurrentStatement::ForGenerate(generate) => {
                self.walk_discrete_range(ctx, &generate.discrete_range);
                if self.is_null_range(&generate.discrete_range) {
                    self.mark_generate_body(ctx, &generate.body);
                }
            }
            ConcurrentStatement::IfGenerate(generate) => {
                for conditional in generate.conds.conditionals.iter() {
                    self.walk_expr(ctx, &conditional.condition.item);
                }
                self.mark_conditionals(ctx, &generate.conds, Self::mark_generate_body);
            }
            ConcurrentStatement::CaseGenerate(generate) => {
                self.walk_expr(ctx, &generate.sels.expression.item);
                for alternative in generate.sels.alternatives.iter() {
                    self.walk_choices(ctx, &alternative.choices);
                }
                self.mark_alternatives(
                    ctx,
                    &generate.sels.expression.item,
                    &generate.sels.alternatives,
                    Self::mark_generate_body,
                );
                self.check_case_choices(
                    ctx,
                    &generate.sels.expression.item,
                    &generate.sels.alternatives,
                );
            }
            #[allow(unreachable_patterns)]
            _ => {}
        }
    }

    fn walk_assert(&mut self, ctx: &dyn TokenAccess, stmt: &crate::ast::AssertStatement) {
        self.walk_expr(ctx, &stmt.condition.item);
        self.walk_opt_expr(ctx, stmt.report.as_ref());
        self.walk_opt_expr(ctx, stmt.severity.as_ref());
    }

    fn walk_signal_assignment(&mut self, ctx: &dyn TokenAccess, assignment: &SignalAssignment) {
        self.walk_target(ctx, &assignment.target.item);
        if let Some(delay) = &assignment.delay_mechanism {
            if let DelayMechanism::Inertial {
                reject: Some(reject),
            } = &delay.item
            {
                self.walk_expr(ctx, &reject.item);
            }
        }
        match &assignment.rhs {
            AssignmentRightHand::Simple(waveform) => self.walk_waveform(ctx, waveform),
            AssignmentRightHand::Conditional(conditionals) => {
                self.walk_conditionals(ctx, conditionals, Self::walk_waveform);
                self.mark_conditionals(ctx, conditionals, Self::mark_waveform);
            }
            AssignmentRightHand::Selected(selection) => {
                self.walk_expr(ctx, &selection.expression.item);
                for alternative in selection.alternatives.iter() {
                    self.walk_choices(ctx, &alternative.choices);
                    self.walk_waveform(ctx, &alternative.item);
                }
                self.mark_alternatives(
                    ctx,
                    &selection.expression.item,
                    &selection.alternatives,
                    Self::mark_waveform,
                );
                self.check_case_choices(ctx, &selection.expression.item, &selection.alternatives);
            }
        }
    }

    fn walk_expression_rhs(
        &mut self,
        ctx: &dyn TokenAccess,
        rhs: &AssignmentRightHand<WithTokenSpan<Expression>>,
    ) {
        match rhs {
            AssignmentRightHand::Simple(expr) => self.walk_expr(ctx, &expr.item),
            AssignmentRightHand::Conditional(conditionals) => {
                self.walk_conditionals(ctx, conditionals, |checker, ctx, expr| {
                    checker.walk_expr(ctx, &expr.item)
                });
                self.mark_conditionals(ctx, conditionals, Self::mark_expression);
            }
            AssignmentRightHand::Selected(selection) => {
                self.walk_expr(ctx, &selection.expression.item);
                for alternative in selection.alternatives.iter() {
                    self.walk_choices(ctx, &alternative.choices);
                    self.walk_expr(ctx, &alternative.item.item);
                }
                self.mark_alternatives(
                    ctx,
                    &selection.expression.item,
                    &selection.alternatives,
                    Self::mark_expression,
                );
                self.check_case_choices(ctx, &selection.expression.item, &selection.alternatives);
            }
        }
    }

    fn walk_conditionals<T>(
        &mut self,
        ctx: &dyn TokenAccess,
        conditionals: &Conditionals<T>,
        mut walk_item: impl FnMut(&mut Self, &dyn TokenAccess, &T),
    ) {
        for conditional in conditionals.conditionals.iter() {
            walk_item(self, ctx, &conditional.item);
            self.walk_expr(ctx, &conditional.condition.item);
        }
        if let Some((else_item, _)) = &conditionals.else_item {
            walk_item(self, ctx, else_item);
        }
    }

    fn walk_waveform(&mut self, ctx: &dyn TokenAccess, waveform: &Waveform) {
        if let Waveform::Elements(elements) = waveform {
            for element in elements.iter() {
                self.walk_expr(ctx, &element.value.item);
                self.walk_opt_expr(ctx, element.after.as_ref());
            }
        }
    }

    fn walk_target(&mut self, ctx: &dyn TokenAccess, target: &Target) {
        match target {
            Target::Name(name) => self.walk_name(ctx, name),
            Target::Aggregate(assocs) => self.walk_aggregate(ctx, assocs),
        }
    }

    fn walk_map(&mut self, ctx: &dyn TokenAccess, map: Option<&MapAspect>) {
        if let Some(map) = map {
            self.walk_associations(ctx, &map.list.items);
        }
    }

    /// Formal parts are not walked: they only contain the formal itself, conversion
    /// functions applied to it and locally static index expressions.
    fn walk_associations(&mut self, ctx: &dyn TokenAccess, assocs: &[AssociationElement]) {
        for assoc in assocs.iter() {
            if let ActualPart::Expression(expr) = &assoc.actual.item {
                self.walk_cond(ctx, expr);
            }
        }
    }

    /// A function call at the top of a port map actual may be a conversion that is
    /// applied to the port, so its parameters are not checked against the actual.
    fn walk_port_map(&mut self, ctx: &dyn TokenAccess, map: Option<&MapAspect>) {
        let Some(map) = map else {
            return;
        };
        for assoc in map.list.items.iter() {
            match &assoc.actual.item {
                ActualPart::Expression(ConditionalExpression::Simple(Expression::Name(name))) => {
                    match name.as_ref() {
                        Name::CallOrIndexed(call) => {
                            self.walk_name(ctx, &call.name.item);
                            self.walk_associations(ctx, &call.parameters.items);
                        }
                        name => self.walk_name(ctx, name),
                    }
                }
                ActualPart::Expression(expr) => self.walk_cond(ctx, expr),
                ActualPart::Open => {}
            }
        }
    }

    fn walk_call(&mut self, ctx: &dyn TokenAccess, call: &CallOrIndexed) {
        self.check_call(ctx, call);
        self.check_indexed(ctx, call);
        self.walk_name(ctx, &call.name.item);
        self.walk_associations(ctx, &call.parameters.items);
    }

    fn walk_choices(&mut self, ctx: &dyn TokenAccess, choices: &[WithTokenSpan<Choice>]) {
        for choice in choices.iter() {
            match &choice.item {
                Choice::Expression(expr) => self.walk_expr(ctx, expr),
                Choice::DiscreteRange(range) => self.walk_discrete_range(ctx, range),
                Choice::Others => {}
            }
        }
    }

    fn walk_aggregate(
        &mut self,
        ctx: &dyn TokenAccess,
        assocs: &[WithTokenSpan<ElementAssociation>],
    ) {
        for assoc in assocs.iter() {
            match &assoc.item {
                ElementAssociation::Positional(expr) => self.walk_expr(ctx, &expr.item),
                ElementAssociation::Named(choices, expr) => {
                    self.walk_choices(ctx, choices);
                    self.walk_expr(ctx, &expr.item);
                }
            }
        }
    }

    fn walk_subtype(&mut self, ctx: &dyn TokenAccess, subtype: &SubtypeIndication) {
        if let Some(constraint) = &subtype.constraint {
            self.walk_constraint(ctx, &constraint.item);
        }
    }

    fn walk_constraint(&mut self, ctx: &dyn TokenAccess, constraint: &SubtypeConstraint) {
        match constraint {
            SubtypeConstraint::Range(range) => self.walk_range(ctx, range),
            SubtypeConstraint::Array(ranges, element) => {
                for range in ranges.iter() {
                    self.walk_discrete_range(ctx, &range.item);
                }
                if let Some(element) = element {
                    self.walk_constraint(ctx, &element.item);
                }
            }
            SubtypeConstraint::Record(elements) => {
                for element in elements.iter() {
                    self.walk_constraint(ctx, &element.constraint.item);
                }
            }
        }
    }

    fn walk_discrete_range(&mut self, ctx: &dyn TokenAccess, range: &DiscreteRange) {
        match range {
            DiscreteRange::Range(range) | DiscreteRange::Discrete(_, Some(range)) => {
                self.walk_range(ctx, range)
            }
            DiscreteRange::Discrete(_, None) => {}
        }
    }

    fn walk_range(&mut self, ctx: &dyn TokenAccess, range: &Range) {
        match range {
            Range::Range(constraint) => {
                self.walk_expr(ctx, &constraint.left_expr.item);
                self.walk_expr(ctx, &constraint.right_expr.item);
            }
            Range::Attribute(attr) => self.walk_attribute(ctx, attr),
        }
    }

    fn walk_attribute(&mut self, ctx: &dyn TokenAccess, attr: &AttributeName) {
        self.walk_name(ctx, &attr.name.item);
        if let Some(expr) = &attr.expr {
            self.walk_expr(ctx, &expr.item);
        }
    }

    fn walk_name(&mut self, ctx: &dyn TokenAccess, name: &Name) {
        match name {
            Name::Selected(prefix, _) | Name::SelectedAll(prefix) => {
                self.walk_name(ctx, &prefix.item)
            }
            Name::Slice(prefix, range) => {
                self.check_slice(ctx, prefix, range);
                self.walk_name(ctx, &prefix.item);
                self.walk_discrete_range(ctx, range);
            }
            Name::Attribute(attr) => self.walk_attribute(ctx, attr),
            Name::CallOrIndexed(call) => self.walk_call(ctx, call),
            _ => {}
        }
    }

    fn walk_opt_expr(&mut self, ctx: &dyn TokenAccess, expr: Option<&WithTokenSpan<Expression>>) {
        if let Some(expr) = expr {
            self.walk_expr(ctx, &expr.item);
        }
    }

    fn walk_cond(&mut self, ctx: &dyn TokenAccess, expr: &ConditionalExpression) {
        match expr {
            ConditionalExpression::Simple(expr) => self.walk_expr(ctx, expr),
            ConditionalExpression::Conditional(conditionals) => {
                self.walk_conditionals(ctx, conditionals, |checker, ctx, expr| {
                    checker.walk_expr(ctx, &expr.item)
                });
                self.mark_conditionals(ctx, conditionals, Self::mark_expression);
            }
        }
    }

    fn walk_expr(&mut self, ctx: &dyn TokenAccess, expr: &Expression) {
        match expr {
            Expression::Binary(op, lhs, rhs) => {
                self.check_operator(ctx, op, &lhs.item, &rhs.item);
                self.walk_expr(ctx, &lhs.item);
                self.walk_expr(ctx, &rhs.item);
                self.mark_short_circuit(ctx, op, &lhs.item, rhs);
            }
            Expression::Unary(_, operand) => self.walk_expr(ctx, &operand.item),
            Expression::Aggregate(assocs) => self.walk_aggregate(ctx, assocs),
            Expression::Qualified(qualified) => self.walk_expr(ctx, &qualified.expr.item),
            Expression::Name(name) => self.walk_name(ctx, name),
            Expression::New(allocator) => match &allocator.item {
                Allocator::Qualified(qualified) => self.walk_expr(ctx, &qualified.expr.item),
                Allocator::Subtype(subtype) => self.walk_subtype(ctx, subtype),
            },
            Expression::Parenthesized(expr) => self.walk_cond(ctx, &expr.item),
            _ => {}
        }
    }

    /// Check the operands of a predefined or IEEE operator that requires equal lengths,
    /// or whose result is constant when the lengths differ.
    fn check_operator(
        &mut self,
        ctx: &dyn TokenAccess,
        op: &WithToken<WithRef<Operator>>,
        lhs: &Expression,
        rhs: &Expression,
    ) {
        if !self.checked_operators.insert(op as *const _ as usize) {
            return;
        }
        let Some(check) = self.operator_check(&op.item) else {
            return;
        };
        let (Some(l), Some(r)) = (self.model.length_of(lhs), self.model.length_of(rhs)) else {
            return;
        };
        let Some(difference) = l.sub(&r) else {
            return;
        };
        if difference
            .as_constant()
            .is_none_or(|difference| difference == 0)
        {
            return;
        }
        let elements = if l.as_constant() == Some(1) {
            "element"
        } else {
            "elements"
        };
        let (l, r) = (self.model.format_poly(&l), self.model.format_poly(&r));
        let message = match check {
            OperatorCheck::SameLength => format!(
                "Length mismatch: left operand of '{}' has {l} {elements}, right operand has {r}",
                op.item.item
            ),
            OperatorCheck::Equality { always } => format!(
                "Comparison is always {always}: left operand has {l} {elements}, right operand has {r}"
            ),
        };
        self.diagnostics.push(Diagnostic::new(
            op.pos(ctx),
            message,
            ErrorCode::LengthMismatch,
        ));
    }

    fn operator_check(&self, op: &WithRef<Operator>) -> Option<OperatorCheck> {
        let ent = self.model.ent(op.reference.get()?)?;
        let function = OverloadedEnt::from_any(ent)?;
        if function.formals().len() != 2 {
            return None;
        }
        let both_arrays = self.model.formal_is_array(&function, 0)?
            && self.model.formal_is_array(&function, 1)?;
        if !both_arrays {
            return None;
        }
        let origin = self.model.origin(ent);
        match op.item {
            Operator::And
            | Operator::Or
            | Operator::Nand
            | Operator::Nor
            | Operator::Xor
            | Operator::Xnor
                if origin != Origin::Other =>
            {
                Some(OperatorCheck::SameLength)
            }
            // Predefined matching equality on arrays requires equal lengths (LRM 9.2.3)
            Operator::QueEQ | Operator::QueNE if origin == Origin::Predefined => {
                Some(OperatorCheck::SameLength)
            }
            Operator::EQ if origin == Origin::Predefined => {
                Some(OperatorCheck::Equality { always: "false" })
            }
            Operator::NE if origin == Origin::Predefined => {
                Some(OperatorCheck::Equality { always: "true" })
            }
            _ => None,
        }
    }
}

/// The part of a formal that an association element denotes.
enum FormalPart<'b> {
    Whole,
    Slice(&'b DiscreteRange),
    Element,
}

/// Generic and port associations of instances, blocks and package instances, and
/// parameter associations of subprogram calls.
impl<'m> Checker<'m, '_> {
    fn check_instance(&mut self, ctx: &dyn TokenAccess, instance: &InstantiationStatement) {
        let entity = match &instance.unit {
            InstantiatedUnit::Entity(name, _) => self.model.ent_of_name(&name.item),
            InstantiatedUnit::Component(name) => self.model.ent_of_name(&name.item),
            InstantiatedUnit::Configuration(name) => {
                self.model.ent_of_name(&name.item).and_then(|config| {
                    match self.model.decl(config.id())?.as_ref() {
                        DeclInfo::Configuration(entity) => self.model.ent(*entity),
                        _ => None,
                    }
                })
            }
        };
        let Some(entity) = entity else {
            return;
        };
        let region = match entity.kind() {
            AnyEntKind::Design(Design::Entity(_, region)) => region,
            AnyEntKind::Component(region) => region,
            _ => return,
        };
        let (ports, generics) = region.ports_and_generics();
        let generics: Vec<EntRef<'_>> = generics.iter().map(|ent| ent.inner()).collect();
        let ports: Vec<EntRef<'_>> = ports.iter().map(|ent| ent.inner()).collect();
        self.check_maps(
            ctx,
            &generics,
            instance.generic_map.as_ref(),
            &ports,
            instance.port_map.as_ref(),
        );
    }

    fn check_block(&mut self, ctx: &dyn TokenAccess, header: &BlockHeader) {
        let (Some(generics), Some(ports)) = (
            self.interface_ents(header.generic_clause.as_ref()),
            self.interface_ents(header.port_clause.as_ref()),
        ) else {
            return;
        };
        self.check_maps_in(
            ctx,
            &generics,
            header.generic_map.as_ref(),
            &ports,
            header.port_map.as_ref(),
            true,
        );
    }

    fn check_package_instance(&mut self, ctx: &dyn TokenAccess, instance: &PackageInstantiation) {
        let Some(package) = self.model.ent_of_name(&instance.package_name.item) else {
            return;
        };
        let AnyEntKind::Design(Design::UninstPackage(_, region)) = package.kind() else {
            return;
        };
        let (_, generics) = region.ports_and_generics();
        let generics: Vec<EntRef<'_>> = generics.iter().map(|ent| ent.inner()).collect();
        self.check_maps(ctx, &generics, instance.generic_map.as_ref(), &[], None);
    }

    /// The entities of an interface list, if all of them are known objects.
    fn interface_ents(&self, list: Option<&InterfaceList>) -> Option<Vec<EntRef<'m>>> {
        let mut ents = Vec::new();
        let Some(list) = list else {
            return Some(ents);
        };
        for decl in list.items.iter() {
            let InterfaceDeclaration::Object(object) = decl else {
                return None;
            };
            for ident in object.idents.iter() {
                ents.push(self.model.ent(ident.decl.get()?)?);
            }
        }
        Some(ents)
    }

    fn check_maps(
        &mut self,
        ctx: &dyn TokenAccess,
        generics: &[EntRef<'_>],
        generic_map: Option<&MapAspect>,
        ports: &[EntRef<'_>],
        port_map: Option<&MapAspect>,
    ) {
        self.check_maps_in(ctx, generics, generic_map, ports, port_map, false);
    }

    /// With `nested`, the interface may also refer to the generics of the enclosing scope,
    /// which keep their meaning (blocks).
    fn check_maps_in(
        &mut self,
        ctx: &dyn TokenAccess,
        generics: &[EntRef<'_>],
        generic_map: Option<&MapAspect>,
        ports: &[EntRef<'_>],
        port_map: Option<&MapAspect>,
        nested: bool,
    ) {
        let generic_assocs = generic_map.map_or(&[][..], |map| map.list.items.as_slice());
        let port_assocs = port_map.map_or(&[][..], |map| map.list.items.as_slice());
        let mut substitution = self.generic_substitution(generics, generic_assocs);
        if nested {
            let own: FnvHashSet<usize> = generics.iter().map(|ent| ent.id().to_raw()).collect();
            for symbol in self.model.outer_symbols(ports, &own) {
                substitution
                    .entry(symbol)
                    .or_insert_with(|| Poly::symbol(EntityId::from_raw(symbol)));
            }
        }
        for (idx, part, assoc) in associate(self.model, generic_assocs, generics) {
            self.check_association(ctx, generics[idx], part, assoc, Some(&substitution));
        }
        for (idx, part, assoc) in associate(self.model, port_assocs, ports) {
            self.check_association(ctx, ports[idx], part, assoc, Some(&substitution));
        }
    }

    /// The value of each integer generic in terms of the instantiating scope. Generics
    /// that are open, unassociated without default, or not static are left out.
    fn generic_substitution(
        &self,
        generics: &[EntRef<'_>],
        assocs: &[AssociationElement],
    ) -> FnvHashMap<usize, Poly> {
        let associated = associate(self.model, assocs, generics);
        let mut substitution = FnvHashMap::default();
        for (idx, generic) in generics.iter().enumerate() {
            let mut assoc_of_generic = associated
                .iter()
                .filter(|(formal, _, _)| *formal == idx)
                .map(|(_, part, assoc)| (part, assoc));
            let value = match assoc_of_generic.next() {
                Some((FormalPart::Whole, assoc)) => match &assoc.actual.item {
                    ActualPart::Expression(expr) => self.model.eval_cond(expr),
                    ActualPart::Open => None,
                },
                Some(_) => None,
                // The default may refer to earlier generics, which are already substituted
                None => match self.model.decl(generic.id()).as_deref() {
                    Some(DeclInfo::Interface {
                        default: Some(default),
                        ..
                    }) => self
                        .model
                        .eval_cond(default)
                        .and_then(|value| value.substitute(&substitution)),
                    _ => None,
                },
            };
            if let Some(value) = value {
                substitution.insert(generic.id().to_raw(), value);
            }
        }
        substitution
    }

    fn check_call(&mut self, ctx: &dyn TokenAccess, call: &CallOrIndexed) {
        let Some(ent) = self.model.ent_of_name(&call.name.item) else {
            return;
        };
        let Some(subprogram) = OverloadedEnt::from_any(ent) else {
            return;
        };
        if !matches!(
            subprogram.kind(),
            Overloaded::SubprogramDecl(_)
                | Overloaded::Subprogram(_)
                | Overloaded::InterfaceSubprogram(_)
        ) {
            return;
        }
        // `f(x)` might index the result of a call without actuals
        if subprogram.is_function() && subprogram.signature().can_be_called_without_actuals() {
            return;
        }
        let formals: Vec<EntRef<'_>> = subprogram
            .formals()
            .iter()
            .map(|formal| formal.into_inner())
            .collect();
        for (idx, part, assoc) in associate(self.model, &call.parameters.items, &formals) {
            let formal = formals[idx];
            // Formals that depend on generics of the subprogram are unknown
            let model = self.model;
            self.check_association_with(ctx, formal, part, assoc, |length| {
                let depends_on_callee = length
                    .symbols()
                    .any(|symbol| model.is_declared_in(symbol, ent.id()));
                (!depends_on_callee).then_some(length)
            });
        }
    }

    fn check_association(
        &mut self,
        ctx: &dyn TokenAccess,
        formal: EntRef<'_>,
        part: FormalPart<'_>,
        assoc: &AssociationElement,
        substitution: Option<&FnvHashMap<usize, Poly>>,
    ) {
        let substitute = matches!(part, FormalPart::Whole | FormalPart::Element);
        self.check_association_with(ctx, formal, part, assoc, |length| match substitution {
            Some(substitution) if substitute => length.substitute(substitution),
            _ => Some(length),
        })
    }

    /// Check one association; `adjust` maps the formal's length into the scope of the actual.
    fn check_association_with(
        &mut self,
        ctx: &dyn TokenAccess,
        formal: EntRef<'_>,
        part: FormalPart<'_>,
        assoc: &AssociationElement,
        adjust: impl FnOnce(Poly) -> Option<Poly>,
    ) {
        let ActualPart::Expression(actual) = &assoc.actual.item else {
            return;
        };
        let AnyEntKind::Object(object) = formal.kind() else {
            return;
        };
        if !self.model.is_array_type(object.subtype.type_mark()) {
            return;
        }
        let expected_type = match part {
            FormalPart::Element => match object.subtype.base_type().kind() {
                Type::Array { elem_type, .. } => elem_type.base_type(),
                _ => return,
            },
            _ => object.subtype.base_type(),
        };
        if !actual_type_may_match(self.model, actual, expected_type) {
            return;
        }
        let kind = match &object.iface {
            Some(ObjectInterface::Generic) => "generic",
            Some(ObjectInterface::Port(mode)) => {
                if !is_in_mode(mode) && is_call(self.model, actual) {
                    // A conversion function applied to the port
                    return;
                }
                "port"
            }
            Some(ObjectInterface::Parameter(_)) => "parameter",
            _ => return,
        };
        let Some(decl) = self.model.decl(formal.id()) else {
            return;
        };
        let DeclInfo::Interface { subtype, .. } = decl.as_ref() else {
            return;
        };
        let (length, described) = match part {
            FormalPart::Whole => (
                self.model.length_of_subtype(subtype),
                format!("{kind} '{}'", formal.designator()),
            ),
            FormalPart::Slice(range) => (
                self.model.length_of_discrete_range(range),
                format!("slice of {kind} '{}'", formal.designator()),
            ),
            FormalPart::Element => (
                self.model.element_length_of_subtype(subtype),
                format!("element of {kind} '{}'", formal.designator()),
            ),
        };
        let Some(formal_length) = length.and_then(adjust) else {
            return;
        };
        let Some(actual_length) = self.model.length_of_cond(actual) else {
            return;
        };
        let Some(difference) = formal_length.sub(&actual_length) else {
            return;
        };
        if difference
            .as_constant()
            .is_none_or(|difference| difference == 0)
        {
            return;
        }
        let elements = if formal_length.as_constant() == Some(1) {
            "element"
        } else {
            "elements"
        };
        let mut diagnostic = Diagnostic::new(
            assoc.actual.span.pos(ctx),
            format!(
                "Length mismatch: {described} has {} {elements}, actual has {}",
                self.model.format_poly(&formal_length),
                self.model.format_poly(&actual_length),
            ),
            ErrorCode::LengthMismatch,
        );
        if let Some(pos) = formal.decl_pos() {
            diagnostic.add_related(pos, format!("'{}' declared here", formal.designator()));
        }
        self.diagnostics.push(diagnostic);
    }
}

/// False if the actual is an object of another type, which analysis reports.
fn actual_type_may_match(
    model: &Model<'_>,
    actual: &ConditionalExpression,
    formal_type: TypeEnt<'_>,
) -> bool {
    let ConditionalExpression::Simple(Expression::Name(name)) = actual else {
        return true;
    };
    if !matches!(name.as_ref(), Name::Designator(_) | Name::Selected(..)) {
        return true;
    }
    match model.ent_of_name(name).map(|ent| ent.kind()) {
        Some(AnyEntKind::Object(object)) => object.subtype.base_type().id() == formal_type.id(),
        _ => true,
    }
}

fn is_in_mode(mode: &InterfaceMode<'_>) -> bool {
    matches!(mode, InterfaceMode::Simple(Mode::In))
}

/// True if the expression is a function call or type conversion.
fn is_call(model: &Model<'_>, expr: &ConditionalExpression) -> bool {
    let ConditionalExpression::Simple(Expression::Name(name)) = expr else {
        return true;
    };
    match name.as_ref() {
        Name::CallOrIndexed(call) => model
            .ent_of_name(&call.name.item)
            .is_none_or(|ent| !is_object_like(ent)),
        _ => false,
    }
}

/// Match the association elements to `formals`. Elements that cannot be matched
/// (unknown formal, conversion functions, too many positional actuals) are left out.
fn associate<'b>(
    model: &Model<'_>,
    assocs: &'b [AssociationElement],
    formals: &[EntRef<'_>],
) -> Vec<(usize, FormalPart<'b>, &'b AssociationElement)> {
    let find = |designator: &WithRef<Designator>| -> Option<usize> {
        let id = designator.reference.get()?;
        formals.iter().position(|formal| formal.id() == id)
    };
    // Formals of configuration instances are not resolved by analysis
    let find_by_name = |designator: &WithRef<Designator>| -> Option<usize> {
        match designator.reference.get() {
            Some(_) => find(designator),
            None => formals
                .iter()
                .position(|formal| *formal.designator() == designator.item),
        }
    };
    let mut result = Vec::new();
    let mut positional = true;
    for (idx, assoc) in assocs.iter().enumerate() {
        let Some(formal) = &assoc.formal else {
            if positional && idx < formals.len() {
                result.push((idx, FormalPart::Whole, assoc));
            }
            continue;
        };
        positional = false;
        let matched = match &formal.item {
            Name::Designator(designator) => {
                find_by_name(designator).map(|idx| (idx, FormalPart::Whole))
            }
            Name::Slice(prefix, range) => match &prefix.item {
                Name::Designator(designator) => {
                    find(designator).map(|idx| (idx, FormalPart::Slice(range.as_ref())))
                }
                _ => None,
            },
            Name::CallOrIndexed(call) => {
                match (&call.name.item, call.parameters.items.as_slice()) {
                    (Name::Designator(designator), [index])
                        if index.formal.is_none() && is_index(model, &index.actual.item) =>
                    {
                        find(designator).map(|idx| (idx, FormalPart::Element))
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some((idx, part)) = matched {
            result.push((idx, part, assoc));
        }
    }
    result
}

/// True if an index actual denotes a single index and not a discrete range.
fn is_index(model: &Model<'_>, actual: &ActualPart) -> bool {
    let ActualPart::Expression(ConditionalExpression::Simple(expr)) = actual else {
        return false;
    };
    match expr {
        Expression::Name(name) => match name.as_ref() {
            Name::Attribute(_) => false,
            name => name
                .get_suffix_reference()
                .and_then(|id| model.ent(id))
                .is_some_and(|ent| !matches!(ent.kind(), AnyEntKind::Type(_))),
        },
        Expression::Literal(_) | Expression::Binary(..) | Expression::Unary(..) => true,
        _ => false,
    }
}

/// Object declarations are found once per identifier; check them only once.
fn is_first<T>(reference: &Reference, idents: &[WithDecl<T>]) -> bool {
    idents
        .first()
        .is_some_and(|ident| std::ptr::eq(&ident.decl, reference))
}

impl Searcher for Checker<'_, '_> {
    fn search_decl(&mut self, ctx: &dyn TokenAccess, decl: FoundDeclaration<'_>) -> SearchState {
        match &decl.ast {
            DeclarationItem::Object(object) if is_first(decl.reference, &object.idents) => {
                if let Some(expr) = &object.expression {
                    self.check_initial_value(ctx, &object.subtype_indication, expr);
                }
            }
            DeclarationItem::InterfaceObject(object)
                if is_first(decl.reference, &object.idents) =>
            {
                if let ModeIndication::Simple(simple) = &object.mode {
                    if let (InterfaceTypeIndication::Subtype(subtype), Some(expr)) =
                        (&simple.type_indication, &simple.expression)
                    {
                        self.check_initial_value(ctx, subtype, expr);
                    }
                }
            }
            DeclarationItem::SequentialStatement(statement) => {
                match &statement.statement.item {
                    SequentialStatement::SignalAssignment(assignment) => {
                        self.check_signal_assignment(ctx, assignment)
                    }
                    SequentialStatement::VariableAssignment(assignment) => self
                        .check_expression_assignment(ctx, &assignment.target.item, &assignment.rhs),
                    SequentialStatement::SignalForceAssignment(assignment) => self
                        .check_expression_assignment(ctx, &assignment.target.item, &assignment.rhs),
                    _ => {}
                }
            }
            DeclarationItem::ConcurrentStatement(statement) => {
                if let ConcurrentStatement::Assignment(assignment) = &statement.statement.item {
                    self.check_signal_assignment(ctx, &assignment.assignment);
                }
            }
            DeclarationItem::Subprogram(body) => {
                if let SubprogramSpecification::Function(function) = &body.specification {
                    let target = function
                        .return_type
                        .item
                        .get_suffix_reference()
                        .and_then(|id| self.model.ent(id))
                        .and_then(|ent| {
                            let length = self.model.length_of_type(ent.id())?;
                            let related = ent.decl_pos().map(|pos| {
                                (pos.clone(), format!("'{}' declared here", ent.designator()))
                            });
                            Some((length, related))
                        });
                    if let Some(target) = target {
                        self.check_returns(ctx, &target, &body.statements);
                    }
                }
            }
            _ => {}
        }
        self.walk_item(ctx, &decl);
        SearchState::NotFinished
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::tests::{check_no_diagnostics, LibraryBuilder};
    use crate::syntax::test::check_diagnostics;

    fn lint_root(root: &DesignRoot) -> Vec<Diagnostic> {
        let mut cache = DeclCache::default();
        let model = Model::new(root, &mut cache);
        let mut result = Vec::new();
        for library in root.libraries() {
            for unit in library.units() {
                result.extend(lint_unit(&model, library.name(), unit));
            }
        }
        result.sort_by_key(|diag| {
            let start = diag.pos.start();
            (
                diag.pos.source.file_name().to_owned(),
                start.line,
                start.character,
            )
        });
        result
    }

    /// Lint code that must analyze without errors.
    fn lint(builder: &LibraryBuilder) -> Vec<Diagnostic> {
        let (root, diagnostics) = builder.get_analyzed_root();
        check_no_diagnostics(&diagnostics);
        lint_root(&root)
    }

    /// Lint code that has analysis errors.
    fn lint_broken(builder: &LibraryBuilder) -> Vec<Diagnostic> {
        let (root, diagnostics) = builder.get_analyzed_root();
        assert!(!diagnostics.is_empty(), "Expected analysis errors");
        lint_root(&root)
    }

    fn messages(diagnostics: &[Diagnostic]) -> Vec<String> {
        diagnostics
            .iter()
            .map(|diag| diag.message.clone())
            .collect()
    }

    fn assignment(target: &str, expr: &str) -> String {
        format!("Length mismatch: target has {target}, expression has {expr}")
    }

    fn arch(decls: &str, statements: &str) -> String {
        format!(
            "
entity ent is
end entity;

architecture a of ent is
    signal s8, s8b : bit_vector(7 downto 0);
    signal s4 : bit_vector(3 downto 0);
    signal s32 : bit_vector(31 downto 0);
    signal cond : boolean;
    signal sel : bit;
{decls}
begin
{statements}
end architecture;"
        )
    }

    fn check_arch(decls: &str, statements: &str, expected: &[String]) {
        let mut builder = LibraryBuilder::new();
        builder.code("libname", &arch(decls, statements));
        assert_eq!(messages(&lint(&builder)), expected);
    }

    fn ieee_builder() -> LibraryBuilder {
        let mut builder = LibraryBuilder::new();
        builder.add_std_logic_1164();
        builder.code(
            "ieee",
            include_str!("../../../vhdl_libraries/ieee2008/numeric_std.vhdl"),
        );
        builder
    }

    fn check_numeric(statements: &str, expected: &[String]) {
        let mut builder = ieee_builder();
        builder.code(
            "libname",
            &format!(
                "
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

entity ent is
end entity;

architecture a of ent is
    signal u8, u8b : unsigned(7 downto 0);
    signal u4 : unsigned(3 downto 0);
    signal sg8 : signed(7 downto 0);
    signal u9 : unsigned(8 downto 0);
    signal sl : std_ulogic;
    signal flag : boolean;
    signal slv8 : std_logic_vector(7 downto 0);
    signal slv4 : std_logic_vector(3 downto 0);
    signal b4 : bit_vector(3 downto 0);
begin
{statements}
end architecture;"
            ),
        );
        assert_eq!(messages(&lint(&builder)), expected);
    }

    #[test]
    fn simple_assignment() {
        let mut builder = LibraryBuilder::new();
        let code = builder.code("libname", &arch("", "s8 <= s4;\ns8 <= s8b;"));
        check_diagnostics(
            lint(&builder),
            vec![Diagnostic::new(
                code.s("s4", 2),
                assignment("8 elements", "4"),
                ErrorCode::LengthMismatch,
            )
            .related(code.s1("s8"), "'s8' declared here")],
        );
    }

    #[test]
    fn ascending_and_descending_ranges() {
        check_arch(
            "signal up8 : bit_vector(0 to 7);\nsignal up4 : bit_vector(1 to 4);",
            "up8 <= s8;\ns8 <= up8;\ns8 <= up4;",
            &[assignment("8 elements", "4")],
        );
    }

    #[test]
    fn range_attributes() {
        check_arch(
            "signal same : bit_vector(s8'range);
             signal rev : bit_vector(s8'reverse_range);
             signal sized : bit_vector(s8'length - 1 downto 0);
             signal high : bit_vector(s4'high downto s4'low);
             signal left : bit_vector(s4'left downto s4'right);",
            "same <= s8;\nrev <= s8;\nsized <= s8;\nhigh <= s4;\nleft <= s4;
             same <= s4;\nhigh <= s8;",
            &[assignment("8 elements", "4"), assignment("4 elements", "8")],
        );
    }

    #[test]
    fn named_subtypes_and_array_types() {
        check_arch(
            "subtype byte_t is bit_vector(7 downto 0);
             subtype also_byte_t is byte_t;
             signal byte : also_byte_t;
             type word_t is array (15 downto 0) of bit;
             signal word : word_t;
             subtype idx_t is integer range 0 to 2;
             type tri_t is array (idx_t) of bit;
             signal tri : tri_t;
             type color_t is (red, green, blue, black);
             type per_color_t is array (color_t) of bit;
             signal per_color : per_color_t;",
            "byte <= s8;\nbyte <= s4;\nword <= x\"FFFF\";\nword <= x\"FF\";
             tri <= \"101\";\ntri <= \"10\";\nper_color <= \"1010\";\nper_color <= \"10\";",
            &[
                assignment("8 elements", "4"),
                assignment("16 elements", "8"),
                assignment("3 elements", "2"),
                assignment("4 elements", "2"),
            ],
        );
    }

    #[test]
    fn subtype_attribute() {
        check_arch(
            "signal copy : s8'subtype;",
            "copy <= s8;\ncopy <= s4;",
            &[assignment("8 elements", "4")],
        );
    }

    #[test]
    fn aliases() {
        check_arch(
            "alias hi : bit_vector(3 downto 0) is s8(7 downto 4);
             alias lo is s8(3 downto 0);
             alias whole is s8;",
            "hi <= s4;\nlo <= s4;\nwhole <= s8;\nhi <= s8;\ns8 <= lo;\nwhole <= s4;",
            &[
                assignment("4 elements", "8"),
                assignment("8 elements", "4"),
                assignment("8 elements", "4"),
            ],
        );
    }

    #[test]
    fn unconstrained_constant_with_initial_value() {
        check_arch(
            "constant c4 : bit_vector := \"0101\";",
            "s4 <= c4;\ns8 <= c4;",
            &[assignment("8 elements", "4")],
        );
    }

    #[test]
    fn slices() {
        check_arch(
            "",
            "s8(3 downto 0) <= s4;\ns8(7 downto 4) <= s8(3 downto 0);
             s8(4 downto 0) <= s4;\ns8 <= s8(0 downto 1);\ns4 <= s32(31 downto 24);",
            &[
                assignment("5 elements", "4"),
                assignment("8 elements", "0"),
                assignment("4 elements", "8"),
            ],
        );
    }

    #[test]
    fn indexed_elements_of_array_of_vectors() {
        check_arch(
            "type mem_t is array (0 to 3) of bit_vector(7 downto 0);
             signal mem : mem_t;
             type vectors_t is array (natural range <>) of bit_vector;
             signal vectors : vectors_t(0 to 3)(3 downto 0);
             signal pair : vectors_t(0 to 1)(3 downto 0);
             subtype pair_t is natural range 0 to 1;
             signal i : natural;",
            "s8 <= mem(1);\nmem(2) <= s8;\ns4 <= vectors(0);\ns4 <= vectors(i);
             pair <= vectors(pair_t);\npair <= vectors(pair'range);
             s4 <= mem(1);\nmem(0) <= s4;\ns8 <= vectors(0);\nvectors <= vectors(pair_t);",
            &[
                assignment("4 elements", "8"),
                assignment("8 elements", "4"),
                assignment("8 elements", "4"),
                assignment("4 elements", "2"),
            ],
        );
    }

    #[test]
    fn record_elements() {
        check_arch(
            "type rec_t is record
                 field : bit_vector(7 downto 0);
             end record;
             signal rec : rec_t;",
            "rec.field <= s8;\nrec.field <= s4;",
            &[assignment("8 elements", "4")],
        );
    }

    #[test]
    fn string_and_bit_string_literals() {
        check_arch(
            "",
            "s4 <= \"0101\";\ns8 <= x\"FF\";\ns8 <= 8x\"F\";\ns8 <= o\"37\" & '0' & '0';
             s4 <= \"01010\";\ns8 <= x\"F\";",
            &[assignment("4 elements", "5"), assignment("8 elements", "4")],
        );
    }

    #[test]
    fn concatenation() {
        check_arch(
            "type mem_t is array (natural range <>) of bit_vector(7 downto 0);
             signal mem2 : mem_t(0 to 1);
             signal mem3 : mem_t(0 to 2);",
            "s8 <= s4 & s4;\ns8 <= '0' & s4 & \"000\";\nmem3 <= mem2 & s8;
             s8 <= s4 & '0';\nmem2 <= mem2 & s8;",
            &[assignment("8 elements", "5"), assignment("2 elements", "3")],
        );
    }

    #[test]
    fn type_conversions_and_qualified_expressions() {
        check_arch(
            "type other_t is array (natural range <>) of bit;
             signal other4 : other_t(3 downto 0);
             subtype byte_t is bit_vector(7 downto 0);",
            "s4 <= bit_vector(other4);\ns8 <= byte_t'(others => '0');\ns4 <= bit_vector'(s4);
             s8 <= bit_vector(other4);\ns4 <= byte_t'(others => '0');\ns8 <= bit_vector'(s4);",
            &[
                assignment("8 elements", "4"),
                assignment("4 elements", "8"),
                assignment("8 elements", "4"),
            ],
        );
    }

    #[test]
    fn logical_and_shift_operators() {
        check_arch(
            "",
            "s8 <= not s8;\ns8 <= s8 and s8b;\ns8 <= s8 sll 1;\ns4 <= s4 xor '1';
             s8 <= not s4;\ns8 <= s4 or s4;\ns4 <= s8 ror 2;",
            &[
                assignment("8 elements", "4"),
                assignment("8 elements", "4"),
                assignment("4 elements", "8"),
            ],
        );
    }

    #[test]
    fn aggregates() {
        check_arch(
            "",
            "s8 <= (others => '0');\ns4 <= ('0', '1', sel, '1');\ns8 <= (s4, s4);
             s4 <= ('0', '1', sel);",
            &[assignment("4 elements", "3")],
        );
    }

    #[test]
    fn user_functions() {
        check_arch(
            "subtype byte_t is bit_vector(7 downto 0);
             function to_byte(value : bit) return byte_t is
             begin
                 return (others => value);
             end function;
             function to_vector(value : bit) return bit_vector is
             begin
                 return (0 => value);
             end function;
             function constant_byte return byte_t is
             begin
                 return x\"00\";
             end function;",
            "s8 <= to_byte('0');\ns4 <= to_vector('0');\ns8 <= constant_byte;
             s4 <= to_byte('0');\ns4 <= constant_byte;",
            &[assignment("4 elements", "8"), assignment("4 elements", "8")],
        );
    }

    #[test]
    fn numeric_std_functions() {
        check_numeric(
            "u8 <= resize(u4, 8);
             u8 <= resize(u4, u8);
             u8 <= to_unsigned(5, 8);
             sg8 <= to_signed(-1, size => 8);
             u8 <= shift_left(u8, 1);
             u4 <= rotate_right(u4, 1);
             u4 <= resize(u8, 8);
             u4 <= to_unsigned(5, u8'length);
             u8 <= shift_left(u4, 1);",
            &[
                assignment("4 elements", "8"),
                assignment("4 elements", "8"),
                assignment("8 elements", "4"),
            ],
        );
    }

    #[test]
    fn numeric_std_operators() {
        check_numeric(
            "u8 <= u8 + 1;
             u8 <= u4 + u8;
             u8 <= u4 * u4;
             u8 <= u4 * 3;
             u8 <= u8 - u8b;
             sg8 <= -sg8;
             slv8 <= std_logic_vector(u8);
             u8 <= u4 + u4;
             u4 <= u4 * u4;
             slv8 <= std_logic_vector(u4);
             u8 <= unsigned(slv4);
             sg8 <= abs sg8(3 downto 0);",
            &[
                assignment("8 elements", "4"),
                assignment("4 elements", "8"),
                assignment("8 elements", "4"),
                assignment("8 elements", "4"),
                assignment("8 elements", "4"),
            ],
        );
    }

    #[test]
    fn std_logic_1164_conversions() {
        check_numeric(
            "b4 <= to_bitvector(slv4);
             slv4 <= to_stdlogicvector(b4);
             slv8 <= to_stdlogicvector(b4);
             slv8 <= to_x01(slv4);",
            &[assignment("8 elements", "4"), assignment("8 elements", "4")],
        );
    }

    #[test]
    fn conditional_and_selected_signal_assignments() {
        check_arch(
            "",
            "s8 <= s4 when cond else s8;
             with sel select s8 <= s8b when '0', s4 when others;
             s8 <= s8b after 1 ns, s4 after 2 ns;",
            &[
                assignment("8 elements", "4"),
                assignment("8 elements", "4"),
                assignment("8 elements", "4"),
            ],
        );
    }

    #[test]
    fn sequential_assignments() {
        check_arch(
            "",
            "process is
                 variable v8 : bit_vector(7 downto 0);
             begin
                 v8 := s8;
                 s8 <= v8;
                 v8 := s4;
                 v8 := s4 when cond else s8;
                 s8 <= s4;
                 s8 <= force s4;
                 if cond then
                     v8(3 downto 0) := s8;
                 end if;
                 wait;
             end process;",
            &[
                assignment("8 elements", "4"),
                assignment("8 elements", "4"),
                assignment("8 elements", "4"),
                assignment("8 elements", "4"),
                assignment("4 elements", "8"),
            ],
        );
    }

    #[test]
    fn initial_values() {
        let initial = |target: &str, value: &str| {
            format!("Length mismatch: object has {target}, initial value has {value}")
        };
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
entity ent is
    generic (
        g_ok : bit_vector(3 downto 0) := \"0000\";
        g_bad : bit_vector(3 downto 0) := \"000\"
    );
    port (
        p_ok : in bit_vector(1 downto 0) := \"00\";
        p_bad : in bit_vector(1 downto 0) := \"000\"
    );
end entity;

architecture a of ent is
    signal ok1, ok2 : bit_vector(3 downto 0) := \"0000\";
    signal bad1, bad2 : bit_vector(3 downto 0) := x\"FF\";
    constant c_bad : bit_vector(7 downto 0) := \"0\";
    constant c_unconstrained : bit_vector := \"0\";
    shared variable v_bad : bit_vector(0 to 1) := \"111\";
begin
end architecture;",
        );
        assert_eq!(
            messages(&lint(&builder)),
            vec![
                initial("4 elements", "3"),
                initial("2 elements", "3"),
                initial("4 elements", "8"),
                initial("8 elements", "1"),
                initial("2 elements", "3"),
            ]
        );
    }

    #[test]
    fn return_values() {
        let mut builder = LibraryBuilder::new();
        let code = builder.code(
            "libname",
            "
package pkg is
    subtype byte_t is bit_vector(7 downto 0);
    function f(value : bit_vector(3 downto 0); sel : boolean) return byte_t;
end package;

package body pkg is
    function f(value : bit_vector(3 downto 0); sel : boolean) return byte_t is
    begin
        if sel then
            return value & value;
        end if;
        for i in 0 to 1 loop
            return value;
        end loop;
        return x\"00\";
    end function;
end package body;",
        );
        check_diagnostics(
            lint(&builder),
            vec![Diagnostic::new(
                code.s1("return value;").s1("value"),
                "Length mismatch: return type has 8 elements, return value has 4",
                ErrorCode::LengthMismatch,
            )
            .related(code.s1("byte_t"), "'byte_t' declared here")],
        );
    }

    #[test]
    fn generics() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
entity ent is
    generic (G_W, G_A, G_B : natural);
end entity;

architecture a of ent is
    signal wide : bit_vector(G_W downto 0);
    signal narrow, narrow2 : bit_vector(G_W - 1 downto 0);
    signal up : bit_vector(0 to G_W - 1);
    signal a_sig : bit_vector(G_A - 1 downto 0);
    signal b_sig : bit_vector(G_B - 1 downto 0);
    signal twice : bit_vector(2 * G_W - 1 downto 0);
begin
    wide <= narrow;
    narrow <= narrow2;
    up <= narrow;
    a_sig <= b_sig;
    twice <= narrow & narrow;
    twice <= narrow & up & '0';
end architecture;",
        );
        assert_eq!(
            messages(&lint(&builder)),
            vec![
                assignment("G_W + 1 elements", "G_W"),
                assignment("2*G_W elements", "2*G_W + 1"),
            ]
        );
    }

    #[test]
    fn for_generate_slices() {
        check_arch(
            "",
            "gen: for i in 0 to 3 generate
                 s32((i + 1) * 8 - 1 downto i * 8) <= s8;
                 s32(i * 8 + 3 downto i * 8) <= s4;
                 s32((i + 1) * 8 - 1 downto i * 8) <= s4;
             end generate;
             process is
             begin
                 for j in 0 to 1 loop
                     s8(j * 4 + 3 downto j * 4) <= s4;
                     s8(j * 4 + 3 downto j * 4) <= s8;
                 end loop;
                 wait;
             end process;",
            &[assignment("8 elements", "4"), assignment("4 elements", "8")],
        );
    }

    #[test]
    fn package_constants_and_subtypes_across_units() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
package widths is
    constant WIDTH : natural := 4;
    constant DOUBLE : natural := 2 * WIDTH;
end package;",
        );
        builder.code(
            "libname",
            "
use work.widths.all;
package types is
    subtype word_t is bit_vector(DOUBLE - 1 downto 0);
    constant ZERO : bit_vector(WIDTH - 1 downto 0) := (others => '0');
end package;",
        );
        builder.code(
            "libname",
            "
use work.widths.all;
use work.types.all;

entity ent is
end entity;

architecture a of ent is
    signal word : word_t;
    signal half : bit_vector(WIDTH - 1 downto 0);
begin
    word <= half & ZERO;
    half <= ZERO;
    word <= ZERO;
    half <= word(work.widths.WIDTH * 2 - 1 downto 0);
end architecture;",
        );
        assert_eq!(
            messages(&lint(&builder)),
            vec![assignment("8 elements", "4"), assignment("4 elements", "8"),]
        );
    }

    #[test]
    fn silent_on_unresolved_names() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            &arch(
                "signal unknown_type : unknown_t;
                 signal unknown_width : bit_vector(UNKNOWN downto 0);
                 signal bad_init : bit_vector(3 downto 0) := missing;",
                "s8 <= missing;
                 missing <= s4;
                 s8 <= missing(3 downto 0);
                 s8 <= missing(1);
                 unknown_type <= s4;
                 unknown_width <= s4;
                 s8 <= s4 & missing;
                 s8 <= missing_fn(s4);
                 s8 <= s4 + s4;",
            ),
        );
        assert_eq!(messages(&lint_broken(&builder)), Vec::<String>::new());
    }

    #[test]
    fn silent_on_unknown_widths() {
        check_arch(
            "function clog2(value : natural) return natural is
             begin
                 return 3;
             end function;
             signal computed : bit_vector(clog2(8) - 1 downto 0);
             signal variable_width : bit_vector(clog2(8) * 2 downto 0);
             constant c_real : real := 3.0;
             constant c_deferred_like : natural := natural(c_real);
             signal from_conversion : bit_vector(c_deferred_like downto 0);",
            "computed <= s8;
             computed <= s4;
             variable_width <= s4;
             from_conversion <= s8;
             process is
                 variable v : natural;
             begin
                 s8(v downto 0) <= s4;
                 wait;
             end process;",
            &[],
        );
    }

    #[test]
    fn silent_on_unconstrained_ports_and_parameters() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
entity ent is
    port (d : in bit_vector; q : out bit_vector);
end entity;

architecture a of ent is
    signal s8 : bit_vector(7 downto 0);
    function pass(value : bit_vector) return bit_vector is
        variable result : bit_vector(value'range);
    begin
        result := value;
        return value;
    end function;
begin
    s8 <= d;
    q <= s8;
    q <= \"0\";
    s8 <= pass(d);
    s8 <= d(d'range);
end architecture;",
        );
        assert_eq!(messages(&lint(&builder)), Vec::<String>::new());
    }

    #[test]
    fn silent_on_deferred_constants_and_generic_packages() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
package pkg is
    constant DEFERRED : natural;
    constant FULL : bit_vector;
end package;

package body pkg is
    constant DEFERRED : natural := 4;
    constant FULL : bit_vector := \"0000\";
end package body;

package gen_pkg is
    generic (W : natural);
    subtype word_t is bit_vector(W - 1 downto 0);
    constant ZERO : word_t := (others => '0');
end package;

package inst_pkg is new work.gen_pkg generic map (W => 4);

use work.pkg.all;
entity ent is
end entity;

architecture a of ent is
    signal s8 : bit_vector(7 downto 0);
    signal deferred_width : bit_vector(DEFERRED - 1 downto 0);
    signal word : work.inst_pkg.word_t;
begin
    deferred_width <= s8;
    s8 <= FULL;
    s8 <= work.inst_pkg.ZERO;
    word <= s8;
end architecture;",
        );
        assert_eq!(messages(&lint(&builder)), Vec::<String>::new());
    }

    fn operand(op: &str, l: &str, r: &str) -> String {
        format!("Length mismatch: left operand of '{op}' has {l}, right operand has {r}")
    }

    fn always(result: &str, l: &str, r: &str) -> String {
        format!("Comparison is always {result}: left operand has {l}, right operand has {r}")
    }

    #[test]
    fn logical_operators() {
        let mut builder = LibraryBuilder::new();
        let code = builder.code(
            "libname",
            &arch(
                "",
                "s8 <= s8 and s8b;\ns8 <= (s4 & s4) or s8;\ns4 <= s4 nand '1';
                 s8 <= s8 xor s4;",
            ),
        );
        check_diagnostics(
            lint(&builder),
            vec![Diagnostic::new(
                code.s1("xor"),
                operand("xor", "8 elements", "4"),
                ErrorCode::LengthMismatch,
            )],
        );
    }

    #[test]
    fn nested_operator_is_reported_once() {
        check_arch(
            "",
            "s8 <= not (s8b or (s8 and s4));\ncond <= (s8 nor s4) = s8b;",
            &[
                operand("and", "8 elements", "4"),
                operand("nor", "8 elements", "4"),
            ],
        );
    }

    #[test]
    fn ieee_logical_operators() {
        check_numeric(
            "slv8 <= slv8 and slv8;
             u8 <= u8 or u8b;
             slv4 <= slv4 xnor '1';
             slv8 <= slv8 and slv4;
             u8 <= u8 or u4;",
            &[
                operand("and", "8 elements", "4"),
                operand("or", "8 elements", "4"),
            ],
        );
    }

    #[test]
    fn equality_operators() {
        check_arch(
            "",
            "cond <= s8 = s8b;\ncond <= s8 < s4;\ncond <= s8 >= s4;
             cond <= s8 = s4;\ncond <= s8 /= s4;",
            &[
                always("false", "8 elements", "4"),
                always("true", "8 elements", "4"),
            ],
        );
    }

    #[test]
    fn ieee_relational_operators() {
        check_numeric(
            "flag <= slv8 = slv8;
             flag <= u8 = u9;
             flag <= u8 /= u4;
             flag <= u8 < u4;
             u8 <= u4 + u8;
             sl <= u8 ?= u9;
             flag <= slv8 < slv4;
             flag <= slv8 = slv4;
             sl <= slv8 ?/= slv4;",
            &[
                always("false", "8 elements", "4"),
                operand("?/=", "8 elements", "4"),
            ],
        );
    }

    #[test]
    fn matching_operators() {
        check_arch(
            "",
            "sel <= s8 ?= s8b;\nsel <= s8 ?= s4;",
            &[operand("?=", "8 elements", "4")],
        );
    }

    #[test]
    fn operators_in_conditions_and_bodies() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
entity child is
    port (b : in boolean);
end entity;

architecture a of child is
begin
end architecture;

entity ent is
end entity;

architecture a of ent is
    constant k8 : bit_vector(7 downto 0) := x\"00\";
    constant k4 : bit_vector(3 downto 0) := x\"0\";
    signal s8 : bit_vector(7 downto 0);
    signal s4 : bit_vector(3 downto 0);

    function f(l : bit_vector(7 downto 0); r : bit_vector(3 downto 0)) return boolean is
    begin
        return l = r;
    end function;
begin
    process is
    begin
        if s8 = s4 then
        end if;
        wait;
    end process;

    s8 <= k8 when s8 /= s4 else s8;

    gen: if k8 = k4 generate
    end generate;

    inst: entity work.child port map (b => s8 = s4);
end architecture;",
        );
        assert_eq!(
            messages(&lint(&builder)),
            vec![
                always("false", "8 elements", "4"),
                always("false", "8 elements", "4"),
                always("true", "8 elements", "4"),
                always("false", "8 elements", "4"),
                always("false", "8 elements", "4"),
            ]
        );
    }

    #[test]
    fn symbolic_operand_lengths() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
entity ent is
    generic (G_W, G_A, G_B : natural);
end entity;

architecture a of ent is
    signal wide : bit_vector(G_W downto 0);
    signal narrow : bit_vector(G_W - 1 downto 0);
    signal a_sig : bit_vector(G_A - 1 downto 0);
    signal b_sig : bit_vector(G_B - 1 downto 0);
    signal cond : boolean;
begin
    cond <= a_sig = b_sig;
    cond <= (narrow & '0') = wide;
    cond <= wide = narrow;
    a_sig <= a_sig and b_sig;
end architecture;",
        );
        assert_eq!(
            messages(&lint(&builder)),
            vec![always("false", "G_W + 1 elements", "G_W")]
        );
    }

    #[test]
    fn silent_on_unresolved_operands() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            &arch(
                "",
                "cond <= s8 = missing;
                 s8 <= missing and s4;
                 cond <= missing_fn(s4) = s8;
                 sel <= s8 ?= missing;",
            ),
        );
        assert_eq!(messages(&lint_broken(&builder)), Vec::<String>::new());
    }

    fn assoc(formal: &str, formal_length: &str, actual: &str) -> String {
        format!("Length mismatch: {formal} has {formal_length} elements, actual has {actual}")
    }

    const SUB: &str = "
package types is
    type mem_t is array (natural range <>) of bit_vector(7 downto 0);
end package;

use work.types.all;

entity sub is
    generic (
        G_W : natural := 4;
        G_D : natural := G_W * 2;
        G_INIT : bit_vector(G_W - 1 downto 0) := (others => '0')
    );
    port (
        d : in bit_vector(G_W - 1 downto 0);
        q : out bit_vector(G_D - 1 downto 0);
        x : in bit_vector;
        m : in mem_t(0 to 1) := (others => (others => '0'))
    );
end entity;

architecture a of sub is
begin
    q <= (others => '0');
end architecture;
";

    /// Instances of `sub` in an architecture with the usual signals.
    fn check_instances(decls: &str, statements: &str, expected: &[String]) {
        let mut builder = LibraryBuilder::new();
        builder.code("libname", SUB);
        builder.code(
            "libname",
            &format!("use work.types.all;\n{}", arch(decls, statements)),
        );
        assert_eq!(messages(&lint(&builder)), expected);
    }

    #[test]
    fn entity_instance_port_maps() {
        check_instances(
            "",
            "u1: entity work.sub generic map (G_W => 8) port map (d => s8, q => s32(15 downto 0), x => s4);
             u2: entity work.sub generic map (G_W => 8) port map (d => s4, q => s8, x => s8);
             u3: entity work.sub port map (d => s4, q => s8, x => s4);
             u4: entity work.sub port map (d => s8, q => s4, x => s4);",
            &[
                assoc("port 'd'", "8", "4"),
                assoc("port 'q'", "16", "8"),
                assoc("port 'd'", "4", "8"),
                assoc("port 'q'", "8", "4"),
            ],
        );
    }

    #[test]
    fn association_diagnostic_position() {
        let mut builder = LibraryBuilder::new();
        let sub = builder.code("libname", SUB);
        let code = builder.code(
            "libname",
            &arch(
                "",
                "u: entity work.sub port map (d => s8, q => open, x => s4);",
            ),
        );
        check_diagnostics(
            lint(&builder),
            vec![Diagnostic::new(
                code.s1("d => s8").s1("s8"),
                assoc("port 'd'", "4", "8"),
                ErrorCode::LengthMismatch,
            )
            .related(sub.s1("d : in").s1("d"), "'d' declared here")],
        );
    }

    #[test]
    fn positional_and_mixed_associations() {
        check_instances(
            "",
            "u1: entity work.sub generic map (8, 4) port map (s8, s4, s4);
             u2: entity work.sub generic map (8, 4) port map (s4, s8, open);
             u3: entity work.sub generic map (8) port map (s8, x => s4, q => s4);",
            &[
                assoc("port 'd'", "8", "4"),
                assoc("port 'q'", "4", "8"),
                assoc("port 'q'", "16", "4"),
            ],
        );
    }

    #[test]
    fn partial_formals_and_open_actuals() {
        check_instances(
            "",
            "u1: entity work.sub generic map (G_W => 8)
                 port map (d(3 downto 0) => s4, d(7 downto 4) => s8, q => open, x => s4,
                           m(0) => s8, m(1) => s4);
             u2: entity work.sub port map (d => open, q => open, x => open);",
            &[
                assoc("slice of port 'd'", "4", "8"),
                assoc("element of port 'm'", "8", "4"),
            ],
        );
    }

    #[test]
    fn array_typed_generics() {
        check_instances(
            "",
            "u1: entity work.sub generic map (G_W => 8, G_INIT => x\"00\") port map (s8, open, s4);
             u2: entity work.sub generic map (G_W => 8, G_INIT => x\"0\") port map (s8, open, s4);
             u3: entity work.sub generic map (G_INIT => \"0000\") port map (s4, open, s4);
             u4: entity work.sub generic map (G_INIT => s8) port map (s4, open, s4);",
            &[
                assoc("generic 'G_INIT'", "8", "4"),
                assoc("generic 'G_INIT'", "4", "8"),
            ],
        );
    }

    #[test]
    fn generic_defaults_referring_to_other_generics() {
        check_instances(
            "",
            "u1: entity work.sub generic map (G_W => 2) port map (d => s4(1 downto 0), q => s4, x => s4);
             u2: entity work.sub generic map (G_W => 2) port map (d => s4(1 downto 0), q => s8, x => s4);
             u3: entity work.sub generic map (G_W => 2, G_D => 8) port map (s4(1 downto 0), s8, s4);",
            &[assoc("port 'q'", "4", "8")],
        );
    }

    #[test]
    fn symbolic_generic_actuals() {
        let mut builder = LibraryBuilder::new();
        builder.code("libname", SUB);
        builder.code(
            "libname",
            "
entity top is
    generic (G_W : natural);
end entity;

architecture a of top is
    signal wide : bit_vector(G_W - 1 downto 0);
    signal s4 : bit_vector(3 downto 0);
    function f(value : natural) return natural is
    begin
        return value;
    end function;
begin
    u1: entity work.sub generic map (G_W => G_W) port map (d => wide, q => open, x => s4);
    u2: entity work.sub generic map (G_W => G_W + 1) port map (d => wide, q => open, x => s4);
    u3: entity work.sub generic map (G_W => f(3)) port map (d => s4, q => open, x => s4);
    u4: entity work.sub generic map (G_W => open) port map (d => wide, q => open, x => s4);
end architecture;",
        );
        assert_eq!(
            messages(&lint(&builder)),
            vec![assoc("port 'd'", "G_W + 1", "G_W")]
        );
    }

    #[test]
    fn recursive_self_instantiation() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
entity rec is
    generic (G_W : natural);
    port (d : in bit_vector(G_W - 1 downto 0));
end entity;

architecture a of rec is
begin
    gen: if G_W > 1 generate
        ok: entity work.rec generic map (G_W => G_W - 1) port map (d => d(G_W - 2 downto 0));
        bad: entity work.rec generic map (G_W => G_W - 1) port map (d => d);
    end generate;
end architecture;",
        );
        assert_eq!(
            messages(&lint(&builder)),
            vec![assoc("port 'd'", "G_W - 1", "G_W")]
        );
    }

    #[test]
    fn instances_in_for_generate() {
        check_instances(
            "",
            "gen: for i in 0 to 3 generate
                 ok: entity work.sub generic map (G_W => 8)
                     port map (d => s32((i + 1) * 8 - 1 downto i * 8), q => open, x => s4);
                 bad: entity work.sub generic map (G_W => 4)
                     port map (d => s32((i + 1) * 8 - 1 downto i * 8), q => open, x => s4);
             end generate;",
            &[assoc("port 'd'", "4", "8")],
        );
    }

    #[test]
    fn component_and_configuration_instances() {
        let mut builder = LibraryBuilder::new();
        builder.code("libname", SUB);
        builder.code(
            "libname",
            "
configuration cfg of sub is
    for a
    end for;
end configuration;",
        );
        builder.code(
            "libname",
            &arch(
                "component sub is
                     generic (G_W : natural := 4);
                     port (d : in bit_vector(G_W - 1 downto 0));
                 end component;",
                "c1: component sub generic map (G_W => 8) port map (d => s8);
                 c2: component sub port map (d => s8);
                 c3: sub port map (s4);
                 f1: configuration work.cfg generic map (G_W => 8) port map (d => s8, q => open, x => s4);
                 f2: configuration work.cfg port map (d => s8, q => open, x => s4);",
            ),
        );
        assert_eq!(
            messages(&lint(&builder)),
            vec![assoc("port 'd'", "4", "8"), assoc("port 'd'", "4", "8")]
        );
    }

    #[test]
    fn entity_in_another_library() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "otherlib",
            "
entity leaf is
    port (d : in bit_vector(7 downto 0));
end entity;",
        );
        builder.code(
            "libname",
            &format!(
                "library otherlib;\n{}",
                arch(
                    "",
                    "u1: entity otherlib.leaf port map (d => s8);
                     u2: entity otherlib.leaf port map (d => s4);"
                )
            ),
        );
        assert_eq!(messages(&lint(&builder)), vec![assoc("port 'd'", "8", "4")]);
    }

    #[test]
    fn block_and_package_instance_maps() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
package gp is
    generic (GW : natural; GI : bit_vector(GW - 1 downto 0));
end package;

package ok_pkg is new work.gp generic map (GW => 8, GI => x\"00\");
package bad_pkg is new work.gp generic map (GW => 4, GI => x\"00\");",
        );
        builder.code(
            "libname",
            &arch(
                "",
                "blk: block is
                     generic (BW : natural);
                     generic map (BW => 4);
                     port (bp : in bit_vector(BW - 1 downto 0); bq : in bit_vector(s8'range));
                     port map (bp => s8, bq => s4);
                 begin
                 end block;",
            ),
        );
        assert_eq!(
            messages(&lint(&builder)),
            vec![
                assoc("port 'bp'", "4", "8"),
                assoc("port 'bq'", "8", "4"),
                assoc("generic 'GI'", "4", "8"),
            ]
        );
    }

    #[test]
    fn subprogram_calls() {
        check_arch(
            "function f(a : bit_vector(7 downto 0); b : bit_vector(3 downto 0)) return bit is
             begin
                 return '0';
             end function;
             procedure p(a : in bit_vector(7 downto 0); signal o : out bit_vector(3 downto 0)) is
             begin
             end procedure;
             function u(a : bit_vector) return bit is
             begin
                 return '0';
             end function;",
            "sel <= f(s8, s4);
             sel <= f(s4, s4);
             sel <= f(b => s8, a => s8);
             sel <= u(s4) and u(s8);
             p(s8, s4);
             p(a => s4, o => s4);
             process is
             begin
                 p(s8, s8);
                 if f(s8, s32(3 downto 0)) = '1' then
                     p(s8(3 downto 0), o => s4);
                 end if;
                 wait;
             end process;",
            &[
                assoc("parameter 'a'", "8", "4"),
                assoc("parameter 'b'", "4", "8"),
                assoc("parameter 'a'", "8", "4"),
                assoc("parameter 'o'", "4", "8"),
                assoc("parameter 'a'", "8", "4"),
            ],
        );
    }

    #[test]
    fn silent_on_broken_associations() {
        let mut builder = LibraryBuilder::new();
        builder.code("libname", SUB);
        builder.code(
            "libname",
            &arch(
                "function f(a : bit_vector(7 downto 0)) return bit is
                 begin
                     return '0';
                 end function;",
                "u1: entity work.missing port map (d => s4);
                 u2: entity work.sub port map (nope => s8, d => s4, q => s8, x => s4);
                 u3: entity work.sub port map (s4, s8, s4, s4, s4, s4);
                 u4: entity work.sub generic map (G_W => s4) port map (d => s4, q => s8, x => s4);
                 sel <= f(s8, s4);
                 sel <= f(nope => s8);",
            ),
        );
        assert_eq!(messages(&lint_broken(&builder)), Vec::<String>::new());
    }

    const CFG: &str = "
package cfg is
    constant C_W : natural := 8;
    constant C_EN : boolean := false;
    constant C_ON : boolean := true;
    constant C_VENDOR : string := \"xilinx\";
    type arch_t is (arch_a, arch_b);
    constant C_ARCH : arch_t := arch_a;
    function is_on(value : natural) return boolean;
    constant C_COMPUTED : boolean := is_on(C_W);
    constant C_DEFERRED : boolean;
end package;

package body cfg is
    function is_on(value : natural) return boolean is
    begin
        return value > 4;
    end function;
    constant C_DEFERRED : boolean := true;
end package body;
";

    /// Statements in an architecture that uses package `cfg`, with `x` of C_W elements.
    fn check_guarded(decls: &str, statements: &str, expected: &[String]) {
        let mut builder = LibraryBuilder::new();
        builder.code("libname", SUB);
        builder.code("libname", CFG);
        builder.code(
            "libname",
            &format!(
                "use work.cfg.all;\n{}",
                arch(
                    &format!(
                        "signal x : bit_vector(C_W - 1 downto 0);
                         signal s16 : bit_vector(15 downto 0);
                         {decls}"
                    ),
                    statements
                )
            ),
        );
        assert_eq!(messages(&lint(&builder)), expected);
    }

    #[test]
    fn dead_generate_branches() {
        check_guarded(
            "",
            "g8: if C_W = 8 generate
                 s8 <= x;
             end generate;
             g16: if C_W = 16 generate
                 s16 <= x;
             end generate;
             g8_bad: if C_W = 8 generate
                 s16 <= x;
             end generate;",
            &[assignment("16 elements", "8")],
        );
    }

    #[test]
    fn dead_branches_after_true_condition() {
        check_guarded(
            "",
            "g1: if C_W = 16 generate
                 s16 <= x;
             elsif C_W > 4 generate
                 s8 <= x;
             elsif C_W = 8 generate
                 s16 <= x;
             else generate
                 s4 <= x;
             end generate;
             g2: if C_W /= 8 generate
                 s16 <= x;
             else generate
                 s4 <= x;
             end generate;",
            &[assignment("4 elements", "8")],
        );
    }

    #[test]
    fn everything_inside_dead_generate_is_silent() {
        check_guarded(
            "procedure p(a : in bit_vector(7 downto 0)) is
             begin
             end procedure;",
            "g: if C_W = 16 generate
                 signal bad : bit_vector(15 downto 0) := x;
             begin
                 u: entity work.sub generic map (G_W => 16) port map (d => x, q => open, x => x);
                 p(s16);
                 sel <= '1' when (x and s16) = s16 else '0';
                 process is
                 begin
                     s16 <= x;
                     wait;
                 end process;
             end generate;",
            &[],
        );
    }

    #[test]
    fn undecided_static_conditions_silence_both_branches() {
        check_guarded(
            "",
            "g1: if C_VENDOR = \"xilinx\" generate
                 s16 <= x;
             else generate
                 s4 <= x;
             end generate;
             g2: if C_ARCH = arch_a generate
                 s16 <= x;
             end generate;
             g3: if C_COMPUTED generate
                 s16 <= x;
             else generate
                 s4 <= x;
             end generate;
             g4: if C_DEFERRED generate
                 s16 <= x;
             end generate;",
            &[],
        );
    }

    #[test]
    fn boolean_constant_conditions() {
        check_guarded(
            "",
            "g1: if C_EN generate
                 s16 <= x;
             end generate;
             g2: if C_ON generate
                 s16 <= x;
             end generate;
             g3: if not C_EN and (C_ON or C_EN) generate
                 s4 <= x;
             end generate;
             g4: if C_EN and s8 = s8b generate
                 s4 <= x;
             end generate;",
            &[
                assignment("16 elements", "8"),
                assignment("4 elements", "8"),
            ],
        );
    }

    #[test]
    fn dynamic_conditions_stay_live() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
entity top is
    generic (G_EN : boolean; G_W : natural);
end entity;

architecture a of top is
    signal s8 : bit_vector(7 downto 0);
    signal s4 : bit_vector(3 downto 0);
    signal sel : bit;
    impure function run(name : string) return boolean is
    begin
        return sel = '1';
    end function;
begin
    g1: if G_EN generate
        s8 <= s4;
    end generate;
    g2: if G_W = 8 generate
        s8 <= s4;
    end generate;
    process is
    begin
        if sel = '1' then
            s8 <= s4;
        end if;
        if run(\"test\") then
            s8 <= s4;
        end if;
        wait;
    end process;
end architecture;",
        );
        assert_eq!(
            messages(&lint(&builder)),
            vec![assignment("8 elements", "4"); 4]
        );
    }

    #[test]
    fn dead_sequential_branches() {
        check_guarded(
            "",
            "process is
                 variable v : bit_vector(15 downto 0);
             begin
                 if C_W = 16 then
                     s16 <= x;
                     v := x;
                 elsif sel = '1' then
                     s8 <= x;
                 else
                     s4 <= x;
                 end if;
                 case C_W is
                     when 16 => s16 <= x;
                     when 0 to 7 => s4 <= x;
                     when 8 => s8 <= x;
                     when others => s4 <= x;
                 end case;
                 case C_W is
                     when 8 => s4 <= x;
                     when others => s16 <= x;
                 end case;
                 for i in 1 to 0 loop
                     s16 <= x;
                 end loop;
                 while C_EN loop
                     s16 <= x;
                 end loop;
                 wait;
             end process;",
            &[assignment("4 elements", "8"), assignment("4 elements", "8")],
        );
    }

    #[test]
    fn dead_conditional_and_selected_assignments() {
        check_guarded(
            "",
            "s16 <= x when C_W = 16 else (others => '0');
             s16 <= x when sel = '1' else (others => '0');
             with C_W select s16 <= x when 16, (others => '0') when others;
             with C_ARCH select s16 <= x when arch_a, (others => '0') when others;
             with sel select s16 <= x when '1', (others => '0') when others;",
            &[
                assignment("16 elements", "8"),
                assignment("16 elements", "8"),
            ],
        );
    }

    #[test]
    fn case_and_for_generate() {
        check_guarded(
            "",
            "g1: case C_W generate
                 when 16 => s16 <= x;
                 when 8 => s4 <= x;
                 when others => s16 <= x;
             end generate;
             g2: case C_ARCH generate
                 when arch_a => s16 <= x;
                 when others => s4 <= x;
             end generate;
             g3: for i in 0 to C_W - 9 generate
                 s16 <= x;
             end generate;
             g4: for i in 0 to C_W - 8 generate
                 s16 <= x;
             end generate;",
            &[
                assignment("4 elements", "8"),
                assignment("16 elements", "8"),
            ],
        );
    }

    #[test]
    fn short_circuit_operands() {
        check_guarded(
            "",
            "process is
             begin
                 if C_EN and s16 = x then
                 end if;
                 if C_ON or s16 = x then
                 end if;
                 if C_ON and s16 = x then
                 end if;
                 wait;
             end process;",
            &[always("false", "16 elements", "8")],
        );
    }

    fn index(value: &str, range: &str, name: &str) -> String {
        format!("Index {value} is outside the range {range} of '{name}'")
    }

    fn bound(value: &str, range: &str, name: &str) -> String {
        format!("Slice bound {value} is outside the range {range} of '{name}'")
    }

    fn direction(slice: &str, object: &str, name: &str) -> String {
        format!("Slice direction '{slice}' does not match the '{object}' range of '{name}'")
    }

    fn choice(selector: &str, choice: &str) -> String {
        format!("Length mismatch: case expression has {selector} elements, choice has {choice}")
    }

    const INDEX_DECLS: &str = "
        signal up : bit_vector(0 to 7);
        type mem_t is array (0 to 15) of bit_vector(7 downto 0);
        signal mem : mem_t;
        type rec_t is record
            f : bit_vector(3 downto 0);
        end record;
        signal rec : rec_t;
        alias lo is s8(3 downto 0);
        alias hi : bit_vector(0 to 3) is s8(7 downto 4);";

    #[test]
    fn index_out_of_range() {
        let mut builder = LibraryBuilder::new();
        let code = builder.code(
            "libname",
            &arch(
                INDEX_DECLS,
                "sel <= s8(8);
                 sel <= s8(7) and s8(0) and up(7) and up(0);
                 s8(8) <= '0';
                 sel <= up(8);
                 sel <= s8(-1);
                 sel <= mem(16)(0);
                 sel <= mem(3)(8);
                 sel <= mem(15)(7);
                 sel <= rec.f(4);
                 sel <= lo(4) xor lo(3);
                 sel <= hi(4) xor hi(0);",
            ),
        );
        let diagnostics = lint(&builder);
        assert_eq!(
            messages(&diagnostics),
            vec![
                index("8", "7 downto 0", "s8"),
                index("8", "7 downto 0", "s8"),
                index("8", "0 to 7", "up"),
                index("-1", "7 downto 0", "s8"),
                index("16", "0 to 15", "mem"),
                index("8", "7 downto 0", "mem(3)"),
                index("4", "3 downto 0", "rec.f"),
                index("4", "3 downto 0", "lo"),
                index("4", "0 to 3", "hi"),
            ]
        );
        assert_eq!(diagnostics[0].code, ErrorCode::IndexOutOfRange);
        assert_eq!(diagnostics[0].pos, code.s1("s8(8)").s("8", 2).pos());
        assert_eq!(
            diagnostics[0].related[0].0,
            code.s1("s8, s8b").s1("s8").pos()
        );
    }

    #[test]
    fn slice_bounds_out_of_range() {
        check_arch(
            INDEX_DECLS,
            "s4 <= s8(8 downto 5);
             s4 <= s8(3 downto 0);
             s8(9 downto 6) <= s4;
             s4 <= up(5 to 8);
             s4 <= mem(3)(8 downto 5);
             assert s8(9 downto 10) = s8(12 downto 13);
             s4 <= mem(1)(s4'range);",
            &[
                bound("8", "7 downto 0", "s8"),
                bound("9", "7 downto 0", "s8"),
                bound("8", "0 to 7", "up"),
                bound("8", "7 downto 0", "mem(3)"),
            ],
        );
    }

    #[test]
    fn symbolic_index_and_slice_bounds() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
entity ent is
    generic (G_W, G_N : natural);
end entity;

architecture a of ent is
    signal a : bit_vector(G_W - 1 downto 0);
    signal b : bit_vector(G_W downto 1);
    signal x : bit;
begin
    x <= a(G_W);
    x <= a(G_N);
    x <= a(G_W - 1) xor a(0);
    b <= a(G_W downto 1);
    b(G_W downto 1) <= a;
    a <= b(G_W - 1 downto 0);
end architecture;",
        );
        assert_eq!(
            messages(&lint(&builder)),
            vec![
                index("G_W", "G_W - 1 downto 0", "a"),
                bound("G_W", "G_W - 1 downto 0", "a"),
                bound("0", "G_W downto 1", "b"),
            ]
        );
    }

    #[test]
    fn never_an_index() {
        check_arch(
            "type m2_t is array (0 to 1, 0 to 1) of bit;
             signal m2 : m2_t;
             subtype hi_t is natural range 15 downto 8;
             signal wide : bit_vector(15 downto 0);
             function f(n : natural) return bit_vector is
             begin
                 return \"00000000\";
             end function;",
            "s8 <= f(16);
             s8 <= bit_vector'(f(9));
             sel <= f(9)(9);
             sel <= m2(5, 0);
             s8 <= wide(hi_t);
             sel <= s8(s8'high);
             sel <= '1' when s8'length(1) = 8 else '0';
             process is
             begin
                 for i in 0 to 15 loop
                     sel <= s8(i);
                     s8(i + 1) <= '0';
                     if i > 0 then
                         sel <= s8(i - 1);
                     end if;
                 end loop;
                 wait;
             end process;",
            &[],
        );
    }

    #[test]
    fn slice_direction() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            &arch(
                "signal up : bit_vector(0 to 7);
                 constant N : natural := 4;",
                "s4 <= s8(0 to 3);
                 s4 <= up(3 downto 0);
                 s4 <= s8(N - 1 downto 0);
                 s4 <= up(0 to N - 1);
                 s8 <= s8(up'range);
                 s8 <= up(up'reverse_range);
                 s8 <= s8(s8b'range);
                 assert s8(0 to -1) = s8(1 to 0);",
            ),
        );
        let diagnostics = lint(&builder);
        assert_eq!(
            messages(&diagnostics),
            vec![
                direction("to", "downto", "s8"),
                direction("downto", "to", "up"),
                direction("to", "downto", "s8"),
                direction("downto", "to", "up"),
            ]
        );
        assert_eq!(diagnostics[0].code, ErrorCode::SliceDirectionMismatch);
    }

    #[test]
    fn symbolic_slice_direction() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "
entity ent is
    generic (G_W : natural);
end entity;

architecture a of ent is
    signal a : bit_vector(G_W - 1 downto 0);
    signal b : bit_vector(0 to G_W - 1);
begin
    b <= a(0 to G_W - 1);
    a <= a(G_W - 1 downto 0);
end architecture;",
        );
        assert_eq!(
            messages(&lint(&builder)),
            vec![direction("to", "downto", "a")]
        );
    }

    #[test]
    fn case_choice_lengths() {
        check_arch(
            "signal sel2 : bit_vector(1 downto 0);
             constant C_2 : bit_vector(1 downto 0) := \"01\";
             constant C_3 : bit_vector(2 downto 0) := \"011\";
             constant C_SEL : bit_vector(1 downto 0) := \"01\";",
            "process is
                 variable v : bit_vector(3 downto 0);
             begin
                 case sel2 is
                     when \"00\" | \"011\" => null;
                     when C_2 => null;
                     when C_3 => null;
                     when others => null;
                 end case;
                 case? sel2 is
                     when \"01\" => null;
                     when b\"101\" => null;
                     when others => null;
                 end case?;
                 with sel2 select v := s4 when \"0\", s4 when others;
                 wait;
             end process;
             with sel2 select s4 <= s4 when x\"1\", s4 when \"11\", s4 when others;
             g: case C_SEL generate
                 when \"011\" => sel <= '1';
                 when others => sel <= '0';
             end generate;",
            &[
                choice("2", "3"),
                choice("2", "3"),
                choice("2", "3"),
                choice("2", "1"),
                choice("2", "4"),
                choice("2", "3"),
            ],
        );
    }

    #[test]
    fn index_checks_in_dead_branches_are_silent() {
        check_guarded(
            "",
            "g16: if C_W = 16 generate
                 sel <= x(15);
                 s4 <= x(0 to 3);
                 s4 <= x(11 downto 8);
             end generate;
             g8: if C_W = 8 generate
                 sel <= x(8);
             end generate;",
            &[index("8", "7 downto 0", "x")],
        );
    }

    #[test]
    fn silent_on_broken_indexes() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            &arch(
                "",
                "sel <= nope(8);
                 sel <= s8(8, 1);
                 sel <= s8(nope);
                 s4 <= nope(8 downto 5);
                 case nope is
                     when \"011\" => null;
                 end case;",
            ),
        );
        assert_eq!(messages(&lint_broken(&builder)), Vec::<String>::new());
    }

    #[test]
    fn standard_libraries_are_silent() {
        let builder = ieee_builder();
        let (root, _) = builder.get_analyzed_root();
        assert_eq!(messages(&lint_root(&root)), Vec::<String>::new());
    }

    #[test]
    fn truncated_code_does_not_panic() {
        let code = arch(
            "type mem_t is array (0 to 3) of bit_vector(7 downto 0);
             signal mem : mem_t;
             constant W : natural := 4;
             alias lo is s8(W - 1 downto 0);
             subtype byte_t is bit_vector(s8'range);
             type rec_t is record
                 field : bit_vector(W * 2 - 1 downto 0);
             end record;
             signal rec : rec_t;
             function f(value : bit_vector(3 downto 0)) return byte_t is
             begin
                 if value(0) = '1' then
                     return value & value;
                 end if;
                 return x\"00\";
             end function;
             procedure p(a : in bit_vector(7 downto 0); signal o : out bit_vector(3 downto 0)) is
             begin
             end procedure;
             component comp is
                 generic (G_W : natural := 4; G_D : natural := G_W * 2);
                 port (d : in bit_vector(G_W - 1 downto 0); q : out bit_vector(G_D - 1 downto 0));
             end component;",
            "gen: for i in 0 to 3 generate
                 s32((i + 1) * 8 - 1 downto i * 8) <= mem(i);
                 s4 <= mem(i)(8 downto 5) xor mem(4)(0 to 3);
                 sel <= s8(8) xor mem(i)(9);
                 u: comp generic map (G_W => 8, G_D => W) port map (d => mem(i), q(3 downto 0) => s4);
             end generate;
             c: component comp generic map (4) port map (s4, s8);
             p(s8, o => s4);
             gw: if W = 4 generate
                 s4 <= lo;
             elsif W > 8 generate
                 s8 <= s4;
             else generate
             end generate;
             gc: case W generate
                 when 4 => s4 <= lo;
                 when others => s8 <= s4;
             end generate;
             s8 <= s4 & lo when cond else rec.field;
             with sel select s4 <= lo when '0', s8(7 downto 4) when others;
             process is
                 variable v : byte_t := f(s4);
             begin
                 v := not (v sll 1) xor bit_vector'(x\"0F\");
                 s32(s4'length * 2 - 1 downto 0) <= v;
                 assert s8 = s4 and (s8 xor s8b) /= s4 and (s8 ?= s4) = '1' report \"x\";
                 if (s8 and s4) = s8b then
                     v := s8 or s4;
                 elsif W = 4 and not (W > 2) then
                     v := s4;
                 end if;
                 case W is
                     when 1 to 3 => v := s4;
                     when others => null;
                 end case;
                 case s4 is
                     when \"000\" | x\"1\" => v := s8(0 to 7);
                     when others => null;
                 end case;
                 wait;
             end process;",
        );
        let step = code.len() / 400 + 1;
        let mut offset = 0;
        while offset < code.len() {
            let mut builder = LibraryBuilder::new();
            builder.code("libname", &code[..offset]);
            let (root, _) = builder.get_analyzed_root();
            let _ = lint_root(&root);
            offset += step;
        }
    }

    #[test]
    fn third_party_libraries_are_not_linted() {
        let mut builder = LibraryBuilder::new();
        builder.code("libname", &arch("", "s8 <= s4;"));
        let (root, _) = builder.get_analyzed_root();
        let mut config = Config::default();
        config.append(
            &Config::from_str(
                "[libraries]\nlibname.files = []\nlibname.is_third_party = true\n",
                std::path::Path::new("."),
            )
            .unwrap(),
            &mut crate::NullMessages,
        );
        let mut linter = LengthMismatchLinter::default();
        let units: Vec<UnitId> = root
            .libraries()
            .flat_map(|lib| lib.units().map(|unit| unit.unit_id().clone()))
            .collect();
        let mut diagnostics = Vec::new();
        linter.lint(&root, &config, &units, &mut diagnostics);
        assert!(diagnostics.is_empty());
        let libname = root.symbol_utf8("libname");
        assert!(linter
            .diagnostics
            .keys()
            .all(|(library, _)| *library != libname));
    }

    #[test]
    fn linter_caches_and_invalidates() {
        let mut builder = LibraryBuilder::new();
        let code = builder.code("libname", &arch("", "s8 <= s4;"));
        let (mut root, _) = builder.get_analyzed_root();
        let mut config = Config::default();
        config.append(
            &Config::from_str(
                "[libraries]\nlibname.files = []\n",
                std::path::Path::new("."),
            )
            .unwrap(),
            &mut crate::NullMessages,
        );
        let mut linter = LengthMismatchLinter::default();
        let units: Vec<UnitId> = root
            .libraries()
            .flat_map(|lib| lib.units().map(|unit| unit.unit_id().clone()))
            .collect();
        let mut diagnostics = Vec::new();
        linter.lint(&root, &config, &units, &mut diagnostics);
        assert_eq!(messages(&diagnostics), vec![assignment("8 elements", "4")]);

        // Without re-analysis the cached result is reported again
        let mut diagnostics = Vec::new();
        linter.lint(&root, &config, &[], &mut diagnostics);
        assert_eq!(messages(&diagnostics), vec![assignment("8 elements", "4")]);

        // Removing the source drops the diagnostics
        root.remove_source(root.symbol_utf8("libname"), code.source());
        let analyzed = root.analyze(&mut Vec::new());
        let mut diagnostics = Vec::new();
        linter.lint(&root, &config, &analyzed, &mut diagnostics);
        assert_eq!(messages(&diagnostics), Vec::<String>::new());
    }
}
