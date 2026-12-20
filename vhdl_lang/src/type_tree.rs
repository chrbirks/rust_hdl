// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, Christian Birk Sørensen

//! The expanded type of an object or type: record elements, array elements,
//! subtype chains and widths, rendered as a tree.
//!
//! Structure comes from the entity model and the text of constraints from the
//! declaration index of the lints. Anything that cannot be resolved degrades to
//! the name as written.

use crate::analysis::DesignRoot;
use crate::ast::{
    AttributeDesignator, Designator, ElementMode, EnumerationLiteral, Mode, Name,
    SubtypeConstraint, SubtypeIndication,
};
use crate::lint::static_eval::{DeclCache, DeclInfo, Model, Poly};
use crate::named_entity::{AnyEntKind, Type, TypeEnt};
use crate::{EntRef, EntityId};
use serde::Serialize;
use std::fmt::Write;

const MAX_DEPTH: usize = 32;
const MAX_CHAIN: usize = 32;
const MAX_NODES: usize = 10_000;
const MAX_LITERALS: usize = 8;
/// Annotations of lines up to this width are aligned in one column.
const ALIGN_LIMIT: usize = 60;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TypeTree {
    pub root: TypeNode,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TypeNode {
    /// Object or element name, `element` for array elements, or the type name
    pub label: String,
    /// Mode of a port or element with a mode view: `out`, `view v of`, …
    pub mode: Option<String>,
    /// The subtype indication as written; empty when the root is a type
    pub subtype: String,
    /// What the subtype resolves to, one entry per `=`
    pub resolved: Vec<String>,
    /// Formatted width or total
    pub bits: Option<String>,
    pub children: Vec<TypeNode>,
}

impl TypeNode {
    fn new(label: String, subtype: String) -> TypeNode {
        TypeNode {
            label,
            mode: None,
            subtype,
            resolved: Vec::new(),
            bits: None,
            children: Vec::new(),
        }
    }

    fn text(&self, label_width: usize) -> String {
        let mut text = match &self.mode {
            _ if self.subtype.is_empty() => self.label.clone(),
            Some(mode) => format!("{:<label_width$} : {mode} {}", self.label, self.subtype),
            None => format!("{:<label_width$} : {}", self.label, self.subtype),
        };
        for resolved in self.resolved.iter() {
            text.push_str(" = ");
            text.push_str(resolved);
        }
        text
    }
}

impl TypeTree {
    /// True if the tree tells more than the declaration itself: elements,
    /// a resolved subtype or a width.
    pub fn has_details(&self) -> bool {
        !self.root.children.is_empty() || !self.root.resolved.is_empty() || self.root.bits.is_some()
    }

    /// Render with box drawing. With `max_lines`, the output has at most that many
    /// lines, the last one telling how many were left out.
    pub fn render(&self, max_lines: Option<usize>) -> String {
        let mut lines = vec![(self.root.text(0), self.root.bits.as_deref())];
        render_children(&self.root, "", &mut lines);

        let width = |text: &str| text.chars().count();
        let column = lines
            .iter()
            .filter(|(text, bits)| bits.is_some() && width(text) <= ALIGN_LIMIT)
            .map(|(text, _)| width(text))
            .max()
            .unwrap_or(0);

        let mut rendered: Vec<String> = lines
            .into_iter()
            .map(|(mut text, bits)| {
                if let Some(bits) = bits {
                    let padding = column.saturating_sub(width(&text));
                    text.push_str(&" ".repeat(padding));
                    let _ = write!(text, "  -- {bits}");
                }
                text
            })
            .collect();

        if let Some(max_lines) = max_lines {
            if rendered.len() > max_lines {
                let keep = max_lines.saturating_sub(1);
                let left_out = rendered.len() - keep;
                rendered.truncate(keep);
                rendered.push(format!("… {left_out} more lines"));
            }
        }
        rendered.join("\n")
    }
}

fn render_children<'n>(
    node: &'n TypeNode,
    prefix: &str,
    lines: &mut Vec<(String, Option<&'n str>)>,
) {
    let label_width = node
        .children
        .iter()
        .map(|child| child.label.chars().count())
        .max()
        .unwrap_or(0);
    for (idx, child) in node.children.iter().enumerate() {
        let last = idx + 1 == node.children.len();
        let branch = if last { "└─ " } else { "├─ " };
        lines.push((
            format!("{prefix}{branch}{}", child.text(label_width)),
            child.bits.as_deref(),
        ));
        let continuation = if last { "   " } else { "│  " };
        render_children(child, &format!("{prefix}{continuation}"), lines);
    }
}

/// The type tree of an object, record element, object alias, mode view, type or subtype.
pub(crate) fn type_tree(root: &DesignRoot, ent: EntRef<'_>) -> Option<TypeTree> {
    let mut cache = DeclCache::default();
    let model = Model::new(root, &mut cache);
    let mut builder = Builder {
        model: &model,
        path: Vec::new(),
        nodes: 0,
        root_length: None,
    };
    builder.root(ent).map(|built| TypeTree { root: built.node })
}

/// Width in bits plus the number of scalars without a defined width (integers,
/// enumerations, …) and of parts whose width could not be determined.
#[derive(Clone, PartialEq, Eq)]
struct Size {
    bits: Poly,
    no_width: Poly,
    unknown: usize,
}

impl Size {
    fn zero() -> Size {
        Size {
            bits: Poly::constant(0),
            no_width: Poly::constant(0),
            unknown: 0,
        }
    }

    fn bit() -> Size {
        Size {
            bits: Poly::constant(1),
            ..Size::zero()
        }
    }

    fn no_width() -> Size {
        Size {
            no_width: Poly::constant(1),
            ..Size::zero()
        }
    }

    fn unknown() -> Size {
        Size {
            unknown: 1,
            ..Size::zero()
        }
    }

    fn add(&self, other: &Size) -> Size {
        match (
            self.bits.add(&other.bits),
            self.no_width.add(&other.no_width),
        ) {
            (Some(bits), Some(no_width)) => Size {
                bits,
                no_width,
                unknown: self.unknown + other.unknown,
            },
            _ => Size::unknown(),
        }
    }

    fn times(&self, count: &Poly) -> Size {
        match (self.bits.mul(count), self.no_width.mul(count)) {
            (Some(bits), Some(no_width)) => Size {
                bits,
                no_width,
                unknown: self.unknown,
            },
            _ => Size::unknown(),
        }
    }
}

struct Built {
    node: TypeNode,
    size: Size,
}

impl Built {
    fn name_only(node: TypeNode) -> Built {
        Built {
            node,
            size: Size::unknown(),
        }
    }
}

/// The mode view that gives the modes of the elements of a record
#[derive(Clone, Copy)]
struct ViewRef {
    id: EntityId,
    converse: bool,
}

struct Builder<'m, 'a> {
    model: &'m Model<'a>,
    /// Types being expanded, to stop recursive types
    path: Vec<EntityId>,
    nodes: usize,
    /// Length of the root object when its subtype does not tell, e.g. from the
    /// initial value of a constant
    root_length: Option<Poly>,
}

impl<'a> Builder<'_, 'a> {
    fn root(&mut self, ent: EntRef<'a>) -> Option<Built> {
        let label = ent.designator().to_string();
        let type_mark = match ent.kind() {
            AnyEntKind::Object(object) => object.subtype.type_mark(),
            AnyEntKind::DeferredConstant(subtype)
            | AnyEntKind::ElementDeclaration(subtype)
            | AnyEntKind::File(subtype)
            | AnyEntKind::View(subtype) => subtype.type_mark(),
            AnyEntKind::InterfaceFile(typ) => *typ,
            AnyEntKind::ObjectAlias { type_mark, .. }
            | AnyEntKind::ExternalAlias { type_mark, .. } => *type_mark,
            AnyEntKind::Type(_) => {
                let typ = TypeEnt::from_any(ent)?;
                return Some(self.subtype_node(
                    label,
                    String::new(),
                    Some(typ),
                    Vec::new(),
                    None,
                    0,
                ));
            }
            _ => return None,
        };

        self.root_length = self.model.length_of_object(ent.id());
        let decl = self.model.decl(ent.id());
        let written = match decl.as_deref() {
            Some(
                DeclInfo::Object { subtype, .. }
                | DeclInfo::Interface { subtype, .. }
                | DeclInfo::RecordElement { subtype }
                | DeclInfo::View { subtype, .. }
                | DeclInfo::Alias {
                    subtype: Some(subtype),
                    ..
                }
                | DeclInfo::ViewInterface {
                    subtype: Some(subtype),
                    ..
                },
            ) => Some(subtype),
            _ => None,
        };
        let (mode, view) = match (ent.kind(), decl.as_deref()) {
            (AnyEntKind::View(_), _) => (None, self.view_of_ent(ent, false, 0)),
            (_, Some(DeclInfo::ViewInterface { view, array, .. })) => (
                Some(view_mode(view, *array, false)),
                self.view_of_name(view, false, 0),
            ),
            _ => (None, None),
        };
        let mut built = match written {
            Some(subtype) => {
                let typ = self.type_of(subtype).unwrap_or(type_mark);
                self.subtype_node(
                    label,
                    subtype.to_string(),
                    Some(typ),
                    own_constraint(subtype),
                    view,
                    0,
                )
            }
            None => self.subtype_node(
                label,
                type_mark.designator().to_string(),
                Some(type_mark),
                Vec::new(),
                view,
                0,
            ),
        };
        built.node.mode = mode;
        Some(built)
    }

    /// The view that `name` denotes, through aliases and `'converse`.
    fn view_of_name(&self, name: &Name, converse: bool, chain: usize) -> Option<ViewRef> {
        if chain > MAX_CHAIN {
            return None;
        }
        match name {
            Name::Attribute(attr) => match attr.attr.item {
                AttributeDesignator::Converse => {
                    self.view_of_name(&attr.name.item, !converse, chain + 1)
                }
                _ => None,
            },
            _ => self.view_of_ent(self.model.ent_of_name(name)?, converse, chain + 1),
        }
    }

    fn view_of_ent(&self, ent: EntRef<'a>, converse: bool, chain: usize) -> Option<ViewRef> {
        match self.model.decl(ent.id()).as_deref()? {
            DeclInfo::View { .. } => Some(ViewRef {
                id: ent.id(),
                converse,
            }),
            DeclInfo::Alias { name, .. } => self.view_of_name(name, converse, chain),
            _ => None,
        }
    }

    /// The mode that `view` gives the record element `elem`, and the view of its own elements.
    fn element_mode(
        &self,
        view: Option<ViewRef>,
        elem: &Designator,
    ) -> (Option<String>, Option<ViewRef>) {
        let Some(view) = view else {
            return (None, None);
        };
        let decl = self.model.decl(view.id);
        let Some(DeclInfo::View { elements, .. }) = decl.as_deref() else {
            return (None, None);
        };
        let mode = elements.iter().find_map(|(name, mode)| {
            matches!(elem, Designator::Identifier(elem) if elem == name).then_some(mode)
        });
        match mode {
            Some(ElementMode::Simple(mode)) => {
                let mode = match (mode.item, view.converse) {
                    (Mode::In, true) => Mode::Out,
                    (Mode::Out | Mode::Buffer, true) => Mode::In,
                    (mode, _) => mode,
                };
                (Some(mode.to_string()), None)
            }
            Some(ElementMode::Record(name)) => (
                Some(view_mode(&name.item, false, view.converse)),
                self.view_of_name(&name.item, view.converse, 0),
            ),
            Some(ElementMode::Array(name)) => (
                Some(view_mode(&name.item, true, view.converse)),
                self.view_of_name(&name.item, view.converse, 0),
            ),
            None => (None, None),
        }
    }

    fn type_of(&self, subtype: &SubtypeIndication) -> Option<TypeEnt<'a>> {
        TypeEnt::from_any(self.model.ent_of_name(&subtype.type_mark.item)?)
    }

    /// `constraints` apply to `typ`, outermost first.
    fn subtype_node(
        &mut self,
        label: String,
        written: String,
        typ: Option<TypeEnt<'a>>,
        constraints: Vec<SubtypeConstraint>,
        view: Option<ViewRef>,
        depth: usize,
    ) -> Built {
        let node = TypeNode::new(label, written);
        self.nodes += 1;
        let Some(typ) = typ else {
            return Built::name_only(node);
        };
        if depth > MAX_DEPTH || self.nodes > MAX_NODES || self.path.contains(&typ.id()) {
            return Built::name_only(node);
        }
        self.path.push(typ.id());
        let built = self.walk(node, typ, constraints, view, depth);
        self.path.pop();
        built
    }

    /// Follow subtypes and aliases to the base type, then expand it.
    fn walk(
        &mut self,
        mut node: TypeNode,
        typ: TypeEnt<'a>,
        mut constraints: Vec<SubtypeConstraint>,
        view: Option<ViewRef>,
        depth: usize,
    ) -> Built {
        let mut show = !is_library_type(typ);
        let mut current = typ;
        for _ in 0..MAX_CHAIN {
            let next = match current.kind() {
                Type::Alias(aliased) => {
                    if show {
                        node.resolved.push(aliased.designator().to_string());
                    }
                    *aliased
                }
                Type::Subtype(subtype) => {
                    match self.model.decl(current.id()).as_deref() {
                        Some(DeclInfo::Subtype(indication)) => {
                            if show {
                                node.resolved.push(indication.to_string());
                            }
                            constraints.extend(own_constraint(indication));
                        }
                        _ => {
                            if show {
                                node.resolved
                                    .push(subtype.type_mark().designator().to_string());
                            }
                        }
                    }
                    subtype.type_mark()
                }
                Type::Array { indexes, elem_type } => {
                    return self.array(
                        node,
                        current,
                        indexes.len(),
                        *elem_type,
                        &constraints,
                        view,
                        show,
                        depth,
                    );
                }
                Type::Record(region) => {
                    let constraints: Vec<_> = constraints
                        .iter()
                        .filter_map(|constraint| match constraint {
                            SubtypeConstraint::Record(elements) => Some(elements),
                            _ => None,
                        })
                        .flatten()
                        .collect();
                    let mut size = Size::zero();
                    for elem in region.iter() {
                        let inherited = constraints
                            .iter()
                            .find(|constraint| {
                                matches!(elem.designator(),
                                    Designator::Identifier(name) if *name == constraint.ident.item)
                            })
                            .map(|constraint| constraint.constraint.item.clone());
                        let decl = self.model.decl(elem.id());
                        let indication = match decl.as_deref() {
                            Some(DeclInfo::RecordElement { subtype }) => Some(subtype),
                            _ => None,
                        };
                        let (mode, elem_view) = self.element_mode(view, elem.designator());
                        let mut child = self.element(
                            elem.designator().to_string(),
                            indication,
                            elem.type_mark(),
                            inherited,
                            elem_view,
                            depth,
                        );
                        child.node.mode = mode;
                        size = size.add(&child.size);
                        if show {
                            node.children.push(child.node);
                        }
                    }
                    node.bits = self.format_size(&size);
                    return Built { node, size };
                }
                Type::Enum(_) => {
                    if show {
                        if let Some(DeclInfo::EnumType(literals)) =
                            self.model.decl(current.id()).as_deref()
                        {
                            node.resolved.push(format_literals(literals));
                        }
                    }
                    let size = if is_bit_like(current) {
                        Size::bit()
                    } else {
                        Size::no_width()
                    };
                    return Built { node, size };
                }
                kind => {
                    if show {
                        let definition = match (kind, self.model.decl(current.id()).as_deref()) {
                            (Type::Integer | Type::Real, Some(DeclInfo::IntegerType(range)))
                            | (Type::Physical, Some(DeclInfo::PhysicalType(range))) => {
                                Some(format!("range {range}"))
                            }
                            (Type::Access(_), Some(DeclInfo::AccessType(subtype))) => {
                                Some(format!("access {subtype}"))
                            }
                            (Type::Access(subtype), _) => {
                                Some(format!("access {}", subtype.type_mark().designator()))
                            }
                            (Type::File, Some(DeclInfo::FileType(name))) => {
                                Some(format!("file of {name}"))
                            }
                            _ => None,
                        };
                        node.resolved.extend(definition);
                    }
                    return Built {
                        node,
                        size: Size::no_width(),
                    };
                }
            };
            current = next;
            show = show && !is_library_type(current);
        }
        Built::name_only(node)
    }

    #[allow(clippy::too_many_arguments)]
    fn array(
        &mut self,
        mut node: TypeNode,
        typ: TypeEnt<'a>,
        dimensions: usize,
        elem_type: TypeEnt<'a>,
        constraints: &[SubtypeConstraint],
        view: Option<ViewRef>,
        show: bool,
        depth: usize,
    ) -> Built {
        let decl = self.model.decl(typ.id());
        let (index, indexes, element) = match decl.as_deref() {
            Some(DeclInfo::ArrayType {
                index,
                indexes,
                element,
            }) => (index.as_ref(), Some(indexes), Some(element)),
            _ => (None, None, None),
        };
        if show {
            if let (Some(indexes), Some(element)) = (indexes, element) {
                let indexes: Vec<String> = indexes.iter().map(|index| index.to_string()).collect();
                node.resolved
                    .push(format!("array ({}) of {element}", indexes.join(", ")));
            }
        }

        let root_length = if depth == 0 {
            self.root_length.take()
        } else {
            None
        };
        let length = if dimensions == 1 {
            let constrained = constraints.iter().find_map(|constraint| match constraint {
                SubtypeConstraint::Array(ranges, _) if !ranges.is_empty() => Some(ranges),
                _ => None,
            });
            match constrained {
                Some(ranges) => match ranges.as_slice() {
                    [range] => self.model.length_of_discrete_range(&range.item),
                    _ => None,
                },
                None => index.and_then(|index| self.model.length_of_discrete_range(index)),
            }
            .or(root_length)
        } else {
            None
        };

        let inherited = constraints.iter().find_map(|constraint| match constraint {
            SubtypeConstraint::Array(_, Some(element)) => Some(element.item.clone()),
            _ => None,
        });
        let child = self.element(
            "element".to_owned(),
            element,
            elem_type,
            inherited,
            view,
            depth,
        );

        let size = match &length {
            Some(length) => child.size.times(length),
            None => Size::unknown(),
        };
        node.bits = match &length {
            Some(length) if child.size == Size::no_width() => {
                Some(format!("{} elements", self.model.format_poly(length)))
            }
            _ => self.format_size(&size),
        };
        // Elements of std/ieee types add nothing to the array line
        if show && (!child.node.resolved.is_empty() || !child.node.children.is_empty()) {
            node.children.push(child.node);
        }
        Built { node, size }
    }

    /// A record or array element; `inherited` is a constraint from the enclosing subtype.
    fn element(
        &mut self,
        label: String,
        indication: Option<&SubtypeIndication>,
        type_mark: TypeEnt<'a>,
        inherited: Option<SubtypeConstraint>,
        view: Option<ViewRef>,
        depth: usize,
    ) -> Built {
        let (mut written, typ, own) = match indication {
            Some(indication) => (
                indication.to_string(),
                self.type_of(indication).unwrap_or(type_mark),
                own_constraint(indication),
            ),
            None => (type_mark.designator().to_string(), type_mark, Vec::new()),
        };
        let mut constraints = Vec::new();
        if let Some(inherited) = inherited {
            written.push_str(&inherited.to_string());
            constraints.push(inherited);
        }
        constraints.extend(own);
        self.subtype_node(label, written, Some(typ), constraints, view, depth + 1)
    }

    fn format_size(&self, size: &Size) -> Option<String> {
        let mut parts = Vec::new();
        match size.bits.as_constant() {
            Some(0) => {}
            Some(1) => parts.push("1 bit".to_owned()),
            _ => parts.push(format!("{} bits", self.model.format_poly(&size.bits))),
        }
        if size.no_width.as_constant() != Some(0) {
            parts.push(format!(
                "{} unsized",
                self.model.format_poly(&size.no_width)
            ));
        }
        if parts.is_empty() {
            return None;
        }
        if size.unknown > 0 {
            parts.push(format!("{} unknown", size.unknown));
        }
        Some(parts.join(" + "))
    }
}

fn own_constraint(subtype: &SubtypeIndication) -> Vec<SubtypeConstraint> {
    subtype
        .constraint
        .iter()
        .map(|constraint| constraint.item.clone())
        .collect()
}

/// `view v of` as in a port declaration; `converse` is that of the enclosing view.
fn view_mode(name: &Name, array: bool, converse: bool) -> String {
    let name = match name {
        Name::Attribute(attr) if converse && attr.attr.item == AttributeDesignator::Converse => {
            attr.name.item.to_string()
        }
        _ if converse => format!("{name}'converse"),
        _ => name.to_string(),
    };
    if array {
        format!("view ({name}) of")
    } else {
        format!("view {name} of")
    }
}

fn format_literals(literals: &[EnumerationLiteral]) -> String {
    let mut names: Vec<String> = literals
        .iter()
        .take(MAX_LITERALS)
        .map(|literal| literal.to_string())
        .collect();
    if literals.len() > MAX_LITERALS {
        names.push(format!("… {} literals", literals.len()));
    }
    format!("({})", names.join(", "))
}

fn is_library_type(typ: TypeEnt<'_>) -> bool {
    typ.library_name().is_some_and(|library| {
        let name = library.name_utf8();
        name.eq_ignore_ascii_case("std") || name.eq_ignore_ascii_case("ieee")
    })
}

/// `bit`, `boolean` and `std_ulogic` have a width of one bit.
fn is_bit_like(base: TypeEnt<'_>) -> bool {
    let name = base.designator().to_string().to_ascii_lowercase();
    let Some(library) = base.library_name().map(|library| library.name_utf8()) else {
        return false;
    };
    match name.as_str() {
        "bit" | "boolean" => library.eq_ignore_ascii_case("std"),
        "std_ulogic" => library.eq_ignore_ascii_case("ieee"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::tests::{check_no_diagnostics, LibraryBuilder};
    use crate::syntax::test::Code;
    use pretty_assertions::assert_eq;

    fn ieee_builder() -> LibraryBuilder {
        let mut builder = LibraryBuilder::new();
        builder.add_std_logic_1164();
        builder.code(
            "ieee",
            include_str!("../../vhdl_libraries/ieee2008/numeric_std.vhdl"),
        );
        builder
    }

    /// The tree of the declaration at the first occurrence of `name`.
    fn tree_at(builder: &LibraryBuilder, code: &Code, name: &str) -> Option<TypeTree> {
        let (root, _) = builder.get_analyzed_root();
        let ent = root.search_reference(code.source(), code.s1(name).start())?;
        type_tree(&root, ent)
    }

    fn render_at(builder: &LibraryBuilder, code: &Code, name: &str) -> String {
        tree_at(builder, code, name)
            .unwrap_or_else(|| panic!("no tree for {name}"))
            .render(None)
    }

    fn check_clean(builder: &LibraryBuilder) {
        let (_, diagnostics) = builder.get_analyzed_root();
        check_no_diagnostics(&diagnostics);
    }

    const AXI: &str = "
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

package pkg is
    constant C_LEN_W : natural := 8;
    subtype addr_t is std_logic_vector(31 downto 0);
    type aw_t is record
        addr : addr_t;
        len : unsigned(C_LEN_W-1 downto 0);
        valid : std_logic;
    end record;
    subtype word_t is std_logic_vector(7 downto 0);
    type word_array_t is array (natural range <>) of word_t;
    type state_t is (idle, busy, done);
    type axi_t is record
        aw : aw_t;
        data : word_array_t(0 to 3);
        state : state_t;
        count : natural;
        ready : boolean;
    end record;
    signal bus_s : axi_t;
end package;
";

    #[test]
    fn nested_records() {
        let mut builder = ieee_builder();
        let code = builder.code("libname", AXI);
        check_clean(&builder);
        assert_eq!(
            render_at(&builder, &code, "bus_s"),
            "\
bus_s : axi_t                                          -- 74 bits + 2 unsized
├─ aw    : aw_t                                        -- 41 bits
│  ├─ addr  : addr_t = std_logic_vector(31 downto 0)   -- 32 bits
│  ├─ len   : unsigned(C_LEN_W - 1 downto 0)           -- 8 bits
│  └─ valid : std_logic
├─ data  : word_array_t(0 to 3) = array (natural range <>) of word_t  -- 32 bits
│  └─ element : word_t = std_logic_vector(7 downto 0)  -- 8 bits
├─ state : state_t = (idle, busy, done)
├─ count : natural
└─ ready : boolean"
        );
    }

    const MISC: &str = "
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;
use work.consts.all;

entity ent is
    generic (G_W : natural := 4);
    port (p_in : in std_logic_vector(G_W-1 downto 0); p_bit : in std_logic);
end entity;

architecture a of ent is
    subtype a_t is std_logic_vector;
    subtype b_t is a_t(7 downto 0);
    alias c_t is b_t;
    signal chain_s : c_t;
    type pair_t is record
        lo : unsigned(3 downto 0);
        hi : b_t;
    end record;
    type pairs_t is array (0 to 2) of pair_t;
    signal pairs_s : pairs_t;
    type mem_t is array (0 to 15) of std_logic_vector(7 downto 0);
    signal mem_s : mem_t;
    type ints_t is array (0 to 3) of integer;
    signal ints_s : ints_t;
    type color_t is (red, green, blue);
    type big_t is (e0, e1, e2, e3, e4, e5, e6, e7, e8, e9);
    type chr_t is ('a', 'b', c);
    signal big_s : big_t;
    signal chr_s : chr_t;
    type cnt_t is range 0 to 15;
    signal cnt_s : cnt_t;
    type st_arr_t is array (0 to 3) of color_t;
    signal st_arr_s : st_arr_t;
    type cnts_t is array (0 to 1) of cnt_t;
    signal cnts_s : cnts_t;
    type sl_arr_t is array (0 to 3) of std_logic;
    signal sl_arr_s : sl_arr_t;
    type gen_t is record
        a : std_logic_vector(G_W-1 downto 0);
        b : std_logic_vector(2*G_W downto 0);
        c : std_logic_vector(C_WIDTH-1 downto 0);
        d : color_t;
    end record;
    signal gen_s : gen_t;
    type vecs_t is array (natural range <>) of std_logic_vector;
    signal vecs_s : vecs_t(0 to 3)(7 downto 0);
    subtype vec_t is std_logic_vector;
    type vecs2_t is array (natural range <>) of vec_t;
    signal vecs2_s : vecs2_t(0 to 1)(3 downto 0);
    type open_rec_t is record
        data : std_logic_vector;
        flag : boolean;
    end record;
    signal open_s : open_rec_t(data(7 downto 0));
    constant init_c : std_logic_vector := x\"00ff\";
    alias hi_a : std_logic_vector(3 downto 0) is chain_s(7 downto 4);
    alias lo_a is chain_s(3 downto 0);
    signal plain_s : std_logic;
    type tim_t is range 0 to 1000 units fs; ps = 1000 fs; end units;
    signal tim_s : tim_t;
    type real_t is range 0.0 to 1.0;
    signal real_s : real_t;
    type rq_t;
    type rq_ptr_t is access rq_t;
    type rq_t is record
        value : integer;
        next_e : rq_ptr_t;
    end record;
    signal rq_s : rq_t;
begin
    process
        variable v : pair_t;
    begin
        wait;
    end process;
end architecture;
";

    fn misc_builder() -> (LibraryBuilder, Code) {
        let mut builder = ieee_builder();
        builder.code(
            "libname",
            "package consts is constant C_WIDTH : natural := 5; end package;",
        );
        let code = builder.code("libname", MISC);
        check_clean(&builder);
        (builder, code)
    }

    fn check_trees(cases: &[(&str, &str)]) {
        let (builder, code) = misc_builder();
        for (name, expected) in cases {
            assert_eq!(
                &render_at(&builder, &code, name),
                expected,
                "tree of {name}"
            );
        }
    }

    #[test]
    fn subtype_and_alias_chains() {
        check_trees(&[
            (
                "chain_s",
                "chain_s : c_t = b_t = a_t(7 downto 0) = std_logic_vector  -- 8 bits",
            ),
            ("a_t", "a_t = std_logic_vector"),
            ("b_t", "b_t = a_t(7 downto 0) = std_logic_vector  -- 8 bits"),
        ]);
    }

    #[test]
    fn arrays() {
        check_trees(&[
            (
                "pairs_s",
                "\
pairs_s : pairs_t = array (0 to 2) of pair_t         -- 36 bits
└─ element : pair_t                                  -- 12 bits
   ├─ lo : unsigned(3 downto 0)                      -- 4 bits
   └─ hi : b_t = a_t(7 downto 0) = std_logic_vector  -- 8 bits",
            ),
            (
                "mem_s",
                "mem_s : mem_t = array (0 to 15) of std_logic_vector(7 downto 0)  -- 128 bits",
            ),
            (
                "ints_s",
                "ints_s : ints_t = array (0 to 3) of integer  -- 4 elements",
            ),
            // Elements that tell something are shown even when they are scalars
            (
                "st_arr_s",
                "\
st_arr_s : st_arr_t = array (0 to 3) of color_t  -- 4 elements
└─ element : color_t = (red, green, blue)",
            ),
            (
                "cnts_s",
                "\
cnts_s : cnts_t = array (0 to 1) of cnt_t  -- 2 elements
└─ element : cnt_t = range 0 to 15",
            ),
            (
                "sl_arr_s",
                "sl_arr_s : sl_arr_t = array (0 to 3) of std_logic  -- 4 bits",
            ),
            (
                "vecs2_t",
                "\
vecs2_t = array (natural range <>) of vec_t
└─ element : vec_t = std_logic_vector",
            ),
        ]);
    }

    #[test]
    fn scalar_types() {
        check_trees(&[
            ("color_t", "color_t = (red, green, blue)"),
            (
                "big_s",
                "big_s : big_t = (e0, e1, e2, e3, e4, e5, e6, e7, … 10 literals)",
            ),
            ("chr_s", "chr_s : chr_t = ('a', 'b', c)"),
            ("cnt_s", "cnt_s : cnt_t = range 0 to 15"),
            ("tim_s", "tim_s : tim_t = range 0 to 1000"),
            ("plain_s", "plain_s : std_logic"),
        ]);
    }

    #[test]
    fn access_to_a_recursive_record_terminates() {
        check_trees(&[
            (
                "rq_s",
                "\
rq_s : rq_t  -- 2 unsized
├─ value  : integer
└─ next_e : rq_ptr_t = access rq_t",
            ),
            ("rq_ptr_t", "rq_ptr_t = access rq_t"),
        ]);
    }

    #[test]
    fn generic_and_constant_widths() {
        check_trees(&[
            (
                "gen_s",
                "\
gen_s : gen_t                                  -- 3*G_W + 6 bits + 1 unsized
├─ a : std_logic_vector(G_W - 1 downto 0)      -- G_W bits
├─ b : std_logic_vector(2 * G_W downto 0)      -- 2*G_W + 1 bits
├─ c : std_logic_vector(C_WIDTH - 1 downto 0)  -- 5 bits
└─ d : color_t = (red, green, blue)",
            ),
            (
                "p_in",
                "p_in : std_logic_vector(G_W - 1 downto 0)  -- G_W bits",
            ),
        ]);
    }

    #[test]
    fn element_constraints() {
        check_trees(&[
            (
                "vecs_s",
                "vecs_s : vecs_t(0 to 3)(7 downto 0) = array (natural range <>) of std_logic_vector  -- 32 bits",
            ),
            (
                "vecs2_s",
                "\
vecs2_s : vecs2_t(0 to 1)(3 downto 0) = array (natural range <>) of vec_t  -- 8 bits
└─ element : vec_t(3 downto 0) = std_logic_vector  -- 4 bits",
            ),
            (
                "open_s",
                "\
open_s : open_rec_t(data(7 downto 0))   -- 9 bits
├─ data : std_logic_vector(7 downto 0)  -- 8 bits
└─ flag : boolean",
            ),
        ]);
    }

    #[test]
    fn roots_of_each_kind() {
        let pair = "\
├─ lo : unsigned(3 downto 0)                      -- 4 bits
└─ hi : b_t = a_t(7 downto 0) = std_logic_vector  -- 8 bits";
        check_trees(&[
            // Variable, type and record element
            (
                "v :",
                &format!("v : pair_t                                        -- 12 bits\n{pair}"),
            ),
            (
                "pair_t",
                &format!("pair_t                                            -- 12 bits\n{pair}"),
            ),
            ("lo :", "lo : unsigned(3 downto 0)  -- 4 bits"),
            // Constant with its length from the initial value
            ("init_c", "init_c : std_logic_vector  -- 16 bits"),
            // Object aliases, with and without a subtype
            ("hi_a", "hi_a : std_logic_vector(3 downto 0)  -- 4 bits"),
            ("lo_a", "lo_a : STD_ULOGIC_VECTOR  -- 4 bits"),
            // Port and generic
            ("p_bit", "p_bit : std_logic"),
            ("G_W", "G_W : natural"),
        ]);
    }

    #[test]
    fn details() {
        let (builder, code) = misc_builder();
        let details = |name| tree_at(&builder, &code, name).unwrap().has_details();
        assert!(details("chain_s"));
        assert!(details("cnt_s"));
        assert!(details("p_in"));
        assert!(!details("plain_s"));
        assert!(!details("G_W"));
    }

    #[test]
    fn other_entities_have_no_tree() {
        let (builder, code) = misc_builder();
        for name in ["ent", "a of", "red", "e0", "ps =", "consts"] {
            assert_eq!(tree_at(&builder, &code, name), None, "{name}");
        }
    }

    #[test]
    fn max_lines() {
        let mut builder = ieee_builder();
        let code = builder.code("libname", AXI);
        let tree = tree_at(&builder, &code, "bus_s").unwrap();
        let full = tree.render(None);
        assert_eq!(full.lines().count(), 10);
        assert_eq!(tree.render(Some(10)), full);
        assert_eq!(
            tree.render(Some(4)),
            "\
bus_s : axi_t                                          -- 74 bits + 2 unsized
├─ aw    : aw_t                                        -- 41 bits
│  ├─ addr  : addr_t = std_logic_vector(31 downto 0)   -- 32 bits
… 7 more lines"
        );
    }

    #[test]
    fn unresolved_names_are_shown_as_written() {
        let mut builder = LibraryBuilder::new();
        let code = builder.code(
            "libname",
            "
entity ent is
end entity;

architecture a of ent is
    type r_t is record
        x : missing_t;
        y : bit_vector(7 downto 0);
        z : r_t;
    end record;
    signal s : r_t;
    signal t : missing_t(3 downto 0);
    function f(x : natural) return natural is
    begin
        return x;
    end function;
    constant K : natural := f(3);
    type q_t is record
        k : bit_vector(K downto 0);
        b : bit;
    end record;
    signal q : q_t;
begin
end architecture;
",
        );
        let (root, diagnostics) = builder.get_analyzed_root();
        assert!(!diagnostics.is_empty());
        let tree = |name: &str| {
            let ent = root.search_reference(code.source(), code.s1(name).start())?;
            type_tree(&root, ent).map(|tree| tree.render(None))
        };
        // Elements with errors are not part of the record
        assert_eq!(
            tree("s :").unwrap(),
            "\
s : r_t                        -- 8 bits
└─ y : bit_vector(7 downto 0)  -- 8 bits"
        );
        assert_eq!(tree("t :"), None);
        // A width that cannot be evaluated
        assert_eq!(
            tree("q :").unwrap(),
            "\
q : q_t  -- 1 bit + 1 unknown
├─ k : bit_vector(K downto 0)
└─ b : bit"
        );
    }

    const VIEWS: &str = "
library ieee;
use ieee.std_logic_1164.all;

package pkg is
    type state_t is (idle, busy, done);
    type meta_t is record
        id : std_logic_vector(3 downto 0);
        state : state_t;
    end record;
    view meta_v of meta_t is
        id, state : out;
    end view;
    type axis_t is record
        tdata : std_logic_vector(31 downto 0);
        tvalid : std_logic;
        tready : std_logic;
        clk : std_logic;
        meta : meta_t;
    end record;
    view axis_v of axis_t is
        tdata : out;
        tvalid : buffer;
        tready : in;
        clk : inout;
        meta : view meta_v;
    end view;
    alias axis_cv is axis_v'converse;
    alias axis_ccv is axis_cv'converse;
    type axis_arr_t is array (natural range <>) of axis_t;
    type pair_t is record
        a : axis_arr_t(0 to 1);
        b : axis_t;
    end record;
    view pair_v of pair_t is
        a : view (axis_v);
        b : view axis_cv;
    end view;
end package;

library ieee;
use ieee.std_logic_1164.all;
use work.pkg.all;

entity ent is
    port (
        m_p : view axis_v of axis_t;
        n_p : view axis_v;
        s_p : view axis_v'converse of axis_t;
        arr_p : view (axis_v) of axis_arr_t(0 to 3);
        pair_p : view pair_v
    );
end entity;
";

    fn view_builder() -> (LibraryBuilder, Code) {
        let mut builder = LibraryBuilder::with_standard(crate::VHDLStandard::VHDL2019);
        builder.add_std_logic_1164();
        let code = builder.code("libname", VIEWS);
        check_clean(&builder);
        (builder, code)
    }

    /// Rendered without the alignment of the annotations.
    fn unaligned_at(builder: &LibraryBuilder, code: &Code, name: &str) -> String {
        render_at(builder, code, name)
            .lines()
            .map(|line| match line.split_once("  -- ") {
                Some((text, bits)) => format!("{}  -- {bits}", text.trim_end()),
                None => line.to_owned(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn indent(tree: &str, prefix: &str) -> String {
        tree.lines()
            .map(|line| format!("{prefix}{line}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    const AXIS_V: &str = "\
├─ tdata  : out std_logic_vector(31 downto 0)  -- 32 bits
├─ tvalid : buffer std_logic
├─ tready : in std_logic
├─ clk    : inout std_logic
└─ meta   : view meta_v of meta_t  -- 4 bits + 1 unsized
   ├─ id    : out std_logic_vector(3 downto 0)  -- 4 bits
   └─ state : out state_t = (idle, busy, done)";

    const AXIS_CV: &str = "\
├─ tdata  : in std_logic_vector(31 downto 0)  -- 32 bits
├─ tvalid : in std_logic
├─ tready : out std_logic
├─ clk    : inout std_logic
└─ meta   : view meta_v'converse of meta_t  -- 4 bits + 1 unsized
   ├─ id    : in std_logic_vector(3 downto 0)  -- 4 bits
   └─ state : in state_t = (idle, busy, done)";

    #[test]
    fn mode_views() {
        let (builder, code) = view_builder();
        let check = |name: &str, expected: String| {
            assert_eq!(unaligned_at(&builder, &code, name), expected, "{name}");
        };
        check(
            "axis_v",
            format!("axis_v : axis_t  -- 39 bits + 1 unsized\n{AXIS_V}"),
        );
        check(
            "axis_cv",
            format!("axis_cv : axis_t  -- 39 bits + 1 unsized\n{AXIS_CV}"),
        );
        // The converse of a converse
        check(
            "axis_ccv",
            format!("axis_ccv : axis_t  -- 39 bits + 1 unsized\n{AXIS_V}"),
        );
        // Annotations are aligned as in other trees
        assert_eq!(
            render_at(&builder, &code, "meta_v"),
            "\
meta_v : meta_t                              -- 4 bits + 1 unsized
├─ id    : out std_logic_vector(3 downto 0)  -- 4 bits
└─ state : out state_t = (idle, busy, done)"
        );
    }

    #[test]
    fn ports_with_a_mode_view() {
        let (builder, code) = view_builder();
        let check = |name: &str, expected: String| {
            assert_eq!(unaligned_at(&builder, &code, name), expected, "{name}");
        };
        check(
            "m_p",
            format!("m_p : view axis_v of axis_t  -- 39 bits + 1 unsized\n{AXIS_V}"),
        );
        check(
            "n_p",
            format!("n_p : view axis_v of axis_t  -- 39 bits + 1 unsized\n{AXIS_V}"),
        );
        check(
            "s_p",
            format!("s_p : view axis_v'converse of axis_t  -- 39 bits + 1 unsized\n{AXIS_CV}"),
        );
        check(
            "arr_p",
            format!(
                "\
arr_p : view (axis_v) of axis_arr_t(0 to 3) = array (natural range <>) of axis_t  -- 156 bits + 4 unsized
└─ element : axis_t  -- 39 bits + 1 unsized
{}",
                indent(AXIS_V, "   ")
            ),
        );
        check(
            "pair_p",
            format!(
                "\
pair_p : view pair_v of pair_t  -- 117 bits + 3 unsized
├─ a : view (axis_v) of axis_arr_t(0 to 1) = array (natural range <>) of axis_t  -- 78 bits + 2 unsized
│  └─ element : axis_t  -- 39 bits + 1 unsized
{}
└─ b : view axis_cv of axis_t  -- 39 bits + 1 unsized
{}",
                indent(AXIS_V, "│     "),
                indent(AXIS_CV, "   ")
            ),
        );
    }

    /// Cut the code at many places and ask for the tree at every position.
    #[test]
    fn truncated_code_does_not_panic() {
        let axi = AXI
            .replace("use ieee.numeric_std.all;", "")
            .replace("unsigned", "std_logic_vector");
        for source in [axi.as_str(), VIEWS] {
            let chars: Vec<char> = source.chars().collect();
            for cut in (0..chars.len()).step_by(37) {
                let text: String = chars[..cut].iter().collect();
                let mut builder = LibraryBuilder::with_standard(crate::VHDLStandard::VHDL2019);
                builder.add_std_logic_1164();
                let code = builder.code("libname", &text);
                let (root, _) = builder.get_analyzed_root();
                for (line, content) in text.lines().enumerate() {
                    for character in 0..=content.chars().count() {
                        let pos = crate::Position::new(line as u32, character as u32);
                        if let Some(ent) = root.search_reference(code.source(), pos) {
                            if let Some(tree) = type_tree(&root, ent) {
                                tree.render(Some(40));
                            }
                        }
                    }
                }
            }
        }
    }
}
