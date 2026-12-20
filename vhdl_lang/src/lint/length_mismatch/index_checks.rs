// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, Christian Birk Sørensen

//! Index and slice bounds, slice directions and case choice lengths.
//! These share the model and the single walk of [Checker].

use super::{is_index, is_object_like, Checker, RangeVal};
use crate::ast::token_range::WithTokenSpan;
use crate::ast::{
    ActualPart, Alternative, CallOrIndexed, Choice, ConditionalExpression, Direction,
    DiscreteRange, Expression, Name, Range, SubtypeConstraint, SubtypeIndication,
};
use crate::data::ErrorCode;
use crate::lint::static_eval::{DeclInfo, Model, Poly};
use crate::named_entity::{AnyEntKind, Type};
use crate::{Diagnostic, EntRef, EntityId, SrcPos, TokenAccess, TokenSpan};

impl Model<'_> {
    /// The index range of a name that denotes an array object, an element of an array of
    /// arrays or a slice of either. `None` for anything else, such as function results.
    fn range_of_array_object(&self, name: &Name) -> Option<RangeVal> {
        match name {
            Name::Designator(_) | Name::Selected(..) => {
                if !is_object_like(self.ent_of_name(name)?) {
                    return None;
                }
                self.range_of_name(name)
            }
            Name::CallOrIndexed(call) => {
                single_index(self, call)?;
                self.nested(|| self.element_range_of_name(&call.name.item))
            }
            Name::Slice(prefix, range) => {
                self.nested(|| self.range_of_array_object(&prefix.item))?;
                self.range_of_discrete_range(range)
            }
            _ => None,
        }
    }

    /// The index range of the elements of an array object.
    fn element_range_of_name(&self, name: &Name) -> Option<RangeVal> {
        match name {
            Name::Designator(_) | Name::Selected(..) => {
                let id = name.get_suffix_reference()?;
                if !is_object_like(self.ent(id)?) {
                    return None;
                }
                match self.decl(id)?.as_ref() {
                    DeclInfo::Object { subtype, .. }
                    | DeclInfo::Interface { subtype, .. }
                    | DeclInfo::RecordElement { subtype } => self.element_range_of_subtype(subtype),
                    DeclInfo::Alias { subtype, name } => match subtype {
                        Some(subtype) => self.element_range_of_subtype(subtype),
                        None => self.nested(|| self.element_range_of_name(name)),
                    },
                    _ => None,
                }
            }
            Name::Slice(prefix, _) => self.nested(|| self.element_range_of_name(&prefix.item)),
            _ => None,
        }
    }

    fn element_range_of_subtype(&self, subtype: &SubtypeIndication) -> Option<RangeVal> {
        if let Some(constraint) = &subtype.constraint {
            match &constraint.item {
                SubtypeConstraint::Array(_, Some(element)) => {
                    return match &element.item {
                        SubtypeConstraint::Array(ranges, _) => match ranges.as_slice() {
                            [range] => self.range_of_discrete_range(&range.item),
                            _ => None,
                        },
                        _ => None,
                    };
                }
                SubtypeConstraint::Array(_, None) => {}
                _ => return None,
            }
        }
        self.element_range_of_type(subtype.type_mark.item.get_suffix_reference()?)
    }

    fn element_range_of_type(&self, id: EntityId) -> Option<RangeVal> {
        self.nested(|| {
            let ent = self.ent(id)?;
            match ent.kind() {
                AnyEntKind::Type(Type::Alias(aliased)) => self.element_range_of_type(aliased.id()),
                AnyEntKind::Type(_) => match self.decl(id)?.as_ref() {
                    DeclInfo::Subtype(subtype) => self.element_range_of_subtype(subtype),
                    DeclInfo::ArrayType { element, .. } => self.range_of_subtype(element),
                    _ => None,
                },
                _ => None,
            }
        })
    }

    /// The object at the root of an indexed or sliced name.
    fn root_object(&self, name: &Name) -> Option<EntRef<'_>> {
        match name {
            Name::Designator(_) | Name::Selected(..) => self.ent_of_name(name),
            Name::CallOrIndexed(call) => self.nested(|| self.root_object(&call.name.item)),
            Name::Slice(prefix, _) => self.nested(|| self.root_object(&prefix.item)),
            _ => None,
        }
    }

    fn format_range(&self, range: &RangeVal) -> String {
        let direction = match range.direction {
            Direction::Ascending => "to",
            Direction::Descending => "downto",
        };
        format!(
            "{} {direction} {}",
            self.format_poly(&range.left),
            self.format_poly(&range.right)
        )
    }
}

/// The single index expression of an indexed name, if it is one.
fn single_index<'c>(model: &Model<'_>, call: &'c CallOrIndexed) -> Option<&'c Expression> {
    let [index] = call.parameters.items.as_slice() else {
        return None;
    };
    if index.formal.is_some() || !is_index(model, &index.actual.item) {
        return None;
    }
    match &index.actual.item {
        ActualPart::Expression(ConditionalExpression::Simple(expr)) => Some(expr),
        _ => None,
    }
}

/// `value` is provably greater than `limit`.
fn above(value: &Poly, limit: &Poly) -> bool {
    value
        .sub(limit)
        .and_then(|difference| difference.as_constant())
        .is_some_and(|difference| difference > 0)
}

fn outside(value: &Poly, range: &RangeVal) -> bool {
    let (low, high) = low_high(range);
    above(value, high) || above(low, value)
}

fn low_high(range: &RangeVal) -> (&Poly, &Poly) {
    match range.direction {
        Direction::Ascending => (&range.left, &range.right),
        Direction::Descending => (&range.right, &range.left),
    }
}

fn direction_name(direction: Direction) -> &'static str {
    match direction {
        Direction::Ascending => "to",
        Direction::Descending => "downto",
    }
}

impl Checker<'_, '_> {
    fn related(&self, prefix: &Name) -> Option<(SrcPos, String)> {
        let ent = self.model.root_object(prefix)?;
        Some((
            ent.decl_pos()?.clone(),
            format!("'{}' declared here", ent.designator()),
        ))
    }

    fn push(
        &mut self,
        pos: SrcPos,
        message: String,
        code: ErrorCode,
        related: Option<(SrcPos, String)>,
    ) {
        let mut diagnostic = Diagnostic::new(pos, message, code);
        if let Some((pos, message)) = related {
            diagnostic.add_related(pos, message);
        }
        self.diagnostics.push(diagnostic);
    }

    /// `a(i)` with `i` statically outside the index range of the array object `a`.
    pub(super) fn check_indexed(&mut self, ctx: &dyn TokenAccess, call: &CallOrIndexed) {
        if !self.checked_names.insert(call as *const _ as usize) {
            return;
        }
        let Some(index) = single_index(self.model, call) else {
            return;
        };
        let Some(value) = self.model.eval(index) else {
            return;
        };
        let Some(range) = self.model.range_of_array_object(&call.name.item) else {
            return;
        };
        if !outside(&value, &range) {
            return;
        }
        let Some(index_span) = call.parameters.items.first().map(|assoc| assoc.actual.span) else {
            return;
        };
        let message = format!(
            "Index {} is outside the range {} of '{}'",
            self.model.format_poly(&value),
            self.model.format_range(&range),
            call.name.item
        );
        let related = self.related(&call.name.item);
        self.push(
            index_span.pos(ctx),
            message,
            ErrorCode::IndexOutOfRange,
            related,
        );
    }

    /// Bounds and direction of a slice of an array object.
    pub(super) fn check_slice(
        &mut self,
        ctx: &dyn TokenAccess,
        prefix: &WithTokenSpan<Name>,
        range: &DiscreteRange,
    ) {
        if !self.checked_names.insert(range as *const _ as usize) {
            return;
        }
        let Some(prefix_range) = self.model.range_of_array_object(&prefix.item) else {
            return;
        };
        let slice = self.model.range_of_discrete_range(range);
        // A null slice is legal whatever its bounds
        let is_null = slice
            .as_ref()
            .and_then(|slice| slice.length())
            .and_then(|length| length.as_constant())
            == Some(0);
        if is_null {
            return;
        }
        let (direction, span) = match range {
            DiscreteRange::Range(Range::Range(constraint)) => (
                Some(constraint.direction),
                TokenSpan::new(
                    constraint.left_expr.span.start_token,
                    constraint.right_expr.span.end_token,
                ),
            ),
            DiscreteRange::Range(Range::Attribute(attr)) => (
                slice.as_ref().map(|slice| slice.direction),
                TokenSpan::new(attr.name.span.start_token, attr.attr.token),
            ),
            DiscreteRange::Discrete(type_mark, _) => {
                (slice.as_ref().map(|slice| slice.direction), type_mark.span)
            }
        };
        if let Some(direction) = direction {
            if direction != prefix_range.direction {
                let message = format!(
                    "Slice direction '{}' does not match the '{}' range of '{}'",
                    direction_name(direction),
                    direction_name(prefix_range.direction),
                    prefix.item
                );
                let related = self.related(&prefix.item);
                self.push(
                    span.pos(ctx),
                    message,
                    ErrorCode::SliceDirectionMismatch,
                    related,
                );
            }
        }
        // Bounds given by a subtype or by 'range are not checked
        let DiscreteRange::Range(Range::Range(constraint)) = range else {
            return;
        };
        for bound in [&constraint.left_expr, &constraint.right_expr] {
            let Some(value) = self.model.eval(&bound.item) else {
                continue;
            };
            if outside(&value, &prefix_range) {
                let message = format!(
                    "Slice bound {} is outside the range {} of '{}'",
                    self.model.format_poly(&value),
                    self.model.format_range(&prefix_range),
                    prefix.item
                );
                let related = self.related(&prefix.item);
                self.push(
                    bound.span.pos(ctx),
                    message,
                    ErrorCode::IndexOutOfRange,
                    related,
                );
            }
        }
    }

    /// Every choice of a case on a one-dimensional array must have the length of the selector.
    pub(super) fn check_case_choices<T>(
        &mut self,
        ctx: &dyn TokenAccess,
        selector: &Expression,
        alternatives: &[Alternative<T>],
    ) {
        let Some(selector_length) = self.model.length_of(selector) else {
            return;
        };
        for choice in alternatives.iter().flat_map(|alt| alt.choices.iter()) {
            let Choice::Expression(expr) = &choice.item else {
                continue;
            };
            let Some(length) = self.model.length_of(expr) else {
                continue;
            };
            let Some(difference) = selector_length.sub(&length) else {
                continue;
            };
            if difference
                .as_constant()
                .is_none_or(|difference| difference == 0)
            {
                continue;
            }
            let elements = if selector_length.as_constant() == Some(1) {
                "element"
            } else {
                "elements"
            };
            let message = format!(
                "Length mismatch: case expression has {} {elements}, choice has {}",
                self.model.format_poly(&selector_length),
                self.model.format_poly(&length)
            );
            self.push(
                choice.span.pos(ctx),
                message,
                ErrorCode::LengthMismatch,
                None,
            );
        }
    }
}
